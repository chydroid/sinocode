//! 异步工具登记表：占位 tool_result + 后台任务完成时就地回填。
//!
//! # 为什么需要它
//!
//! OpenAI 兼容协议下，assistant 的一条 `tool_call` 只能对应**一条** `role=tool`
//! 消息，无法「边跑边给模型发多条结果」。于是长耗时工具（并行子代理批次、
//! 后台命令）此前只能**整批阻塞**：`run_subagents_parallel` 实测一次冻结主流程
//! 5 分钟（`duration_ms=299908`），期间模型拿不到任何结果。
//!
//! 本模块采用的解法是「**占位 + 回填**」：
//!
//! 1. 工具立刻返回一个带 [`AsyncPending`] 标记的占位结果，主循环马上继续
//!    （模型可以去做别的事）；
//! 2. 后台任务完成时，AgentLoop 把**同一条** tool_result 消息的内容就地替换为
//!    真实结果 —— 协议上仍然只有一条消息，但内容是「最新的」。
//!
//! 设计约束：同一 tool_call 只对应一条 tool 消息，故结果就地回填而非新增消息。

use std::future::Future;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use tokio::sync::oneshot::error::TryRecvError;

/// 异步任务的默认最长等待（秒）。
///
/// 工具可通过 [`AsyncPending::max_wait_secs`] 指定更短/更长的值；
/// 0 表示不限，此时由本常量兜底，避免收尾阶段无限等待。
pub const ASYNC_TOOL_MAX_WAIT_SECS: u64 = 600;

/// 并行子代理批次的默认最长等待（秒）。
///
/// 深度审查/分析类子代理整批耗时实测常超 600s（2026-10-16 08:33 会话两批均在
/// 600s 被放弃等待且结果未回填，模型随后整批重派再次超时）。批墙钟提高到
/// 3600s（2026-12-17，原 1800s）后，父层等待上限同步提高到 3900s
/// （批墙钟 + 300s 收口余量），保证批次墙钟先生效、已完成结果能正常回填；
/// 超出部分仍由收尾 hard_cap 与 Agent 总超时兜底。
pub const SUBAGENT_BATCH_MAX_WAIT_SECS: u64 = 3900;

/// 收尾等待时的轮询间隔。
///
/// 不用 `select_all` 而是定时轮询：任务数很少（通常 1~2 个），轮询开销可忽略，
/// 且避免了在 `&mut Vec<Receiver>` 上做 select 的借用复杂度。
const SETTLE_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// 异步工具任务的最终产出
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsyncToolOutcome {
    /// 是否成功
    pub success: bool,
    /// 回填给模型的正文
    pub content: String,
    /// 失败原因（成功时为 None）
    pub error: Option<String>,
    /// 后台任务自身耗时（毫秒）
    pub elapsed_ms: u64,
    /// 后台任务消耗的输入 token（如并行子代理批次），完成时回流会话统计
    pub input_tokens: u64,
    /// 后台任务消耗的输出 token
    pub output_tokens: u64,
}

impl AsyncToolOutcome {
    /// 构造成功的异步结果
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            success: true,
            content: content.into(),
            error: None,
            elapsed_ms: 0,
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    /// 构造失败的异步结果
    pub fn failure(error: impl Into<String>) -> Self {
        Self {
            success: false,
            content: String::new(),
            error: Some(error.into()),
            elapsed_ms: 0,
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    /// 设置后台任务自身耗时
    pub fn with_elapsed_ms(mut self, ms: u64) -> Self {
        self.elapsed_ms = ms;
        self
    }

    /// 设置后台任务消耗的 token（用于回流父会话统计）
    pub fn with_tokens(mut self, input: u64, output: u64) -> Self {
        self.input_tokens = input;
        self.output_tokens = output;
        self
    }

    /// 回填给模型的正文：成功用 content，失败把错误拼进去，
    /// 保证模型永远看得到「发生了什么」而不是空字符串。
    pub fn model_text(&self) -> String {
        if self.success {
            self.content.clone()
        } else {
            let err = self.error.clone().unwrap_or_else(|| "未知错误".to_string());
            if self.content.is_empty() {
                format!("[后台任务失败] {}", err)
            } else {
                format!("{}\n\n[后台任务失败] {}", self.content, err)
            }
        }
    }
}

/// 后台任务**内部**的一个进度项
///
/// 并行子代理批次用得上：批内某个子代理一完成就先回报到这里，
/// 父层据此把「已完成 k/N + 各自首行结论」就地写进 tool_result ——
/// 这就是用户要求的「谁先完成，谁的结果先反馈给主流程」在协议约束下
/// 能做到的最强形态（不必等整批结束）。
#[derive(Debug, Clone)]
pub struct AsyncProgressItem {
    /// 子任务名（如 `explore-2`）
    pub name: String,
    /// 是否成功
    pub success: bool,
    /// 结论首行（已截断，避免把整份结论塞进历史）
    pub head: String,
}

/// 进度回报消息：指明归属哪个 tool_call
#[derive(Debug, Clone)]
pub struct AsyncProgressMsg {
    pub call_id: String,
    pub item: AsyncProgressItem,
}

/// 一次异步任务的完成事件
#[derive(Debug, Clone)]
pub struct AsyncToolCompletion {
    /// 对应的 tool_call id（回填时按它定位消息）
    pub call_id: String,
    /// 工具名
    pub tool_name: String,
    /// 人类可读标签（用于给模型的提醒消息）
    pub label: String,
    /// 后台任务产出
    pub outcome: AsyncToolOutcome,
    /// 是否因超时被放弃（超时也有 outcome，内容是可读的放弃说明）
    pub timed_out: bool,
    /// 该任务是否阻塞本轮收尾。
    ///
    /// 收尾阶段据此决定是否值得**再跑一轮推理**：阻塞型任务（并行子代理批次）
    /// 的结论是模型要继续干活的依据，必须回去；非阻塞型（后台长期命令）只是
    /// 顺带回收，为一个「已启动的 dev server」再烧一轮推理不划算。
    pub blocking: bool,
}

/// 单个在飞的异步工具任务
pub struct AsyncToolTask {
    call_id: String,
    tool_name: String,
    label: String,
    /// 该任务内部子项总数（并行子代理 = 派发数；0 = 未知）
    total: usize,
    /// 已回报的子项进度（谁先完成谁先出现）
    progress: Vec<AsyncProgressItem>,
    /// 是否阻塞本轮收尾
    blocking: bool,
    started_at: Instant,
    deadline: Instant,
    rx: oneshot::Receiver<AsyncToolOutcome>,
}

impl AsyncToolTask {
    /// 非阻塞收取结果。
    ///
    /// - 未完成 → `None`
    /// - 后台任务被 abort / 通道提前关闭 → 返回失败结果（不能让调用永远悬着）
    pub fn try_collect(&mut self) -> Option<AsyncToolOutcome> {
        match self.rx.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => Some(AsyncToolOutcome::failure(
                "后台任务已终止（进程退出或任务被取消）",
            )),
        }
    }

    /// 是否已超过最长等待时间
    pub fn timed_out(&self) -> bool {
        Instant::now() >= self.deadline
    }

    /// 距离最长等待时间还剩多久
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// 任务已运行时长（毫秒）
    pub fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    /// 记录一个子项进度
    fn push_progress(&mut self, item: AsyncProgressItem) {
        self.progress.push(item);
    }

    /// 当前进度的可读文案（"已完成 k/N + 各自首行结论"）
    ///
    /// 这就是「谁先完成谁先反馈」落地到模型上下文的形态：模型下一次推理
    /// 就能看到已完成的部分，并可按取回索引拿全文，而不必等整批结束。
    fn progress_text(&self) -> String {
        let done = self.progress.len();
        let mut s = if self.total > 0 {
            format!("【{}】已完成 {}/{}：", self.label, done, self.total)
        } else {
            format!("【{}】已完成 {} 项：", self.label, done)
        };
        for it in &self.progress {
            s.push_str(&format!(
                "\n- {} {} {}",
                if it.success { "✅" } else { "❌" },
                it.name,
                it.head
            ));
        }
        if self.total > done && self.total > 0 {
            s.push_str(&format!(
                "\n（其余 {} 个仍在后台运行；完成后会自动回填到本条结果，\
                 请勿用相同参数重复派发同一批任务）",
                self.total - done
            ));
        }
        s
    }
}

/// 异步工具登记表
///
/// 挂在 AgentLoop 上，负责 spawn / 轮询 / 收尾等待。任务数量恒很小
/// （一次工具调用最多几个），故用 `Vec` 线性扫描而非 HashMap。
#[derive(Default)]
pub struct AsyncToolRegistry {
    tasks: Vec<AsyncToolTask>,
}

impl AsyncToolRegistry {
    /// 空登记表
    pub fn new() -> Self {
        Self { tasks: Vec::new() }
    }

    /// 是否还有在飞的异步任务
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// 在飞任务数
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    /// 在飞任务的标签（用于日志/提醒文案）
    pub fn pending_labels(&self) -> Vec<String> {
        self.tasks.iter().map(|t| t.label.clone()).collect()
    }

    /// 是否存在会阻塞「本轮收尾」的在飞任务
    pub fn has_blocking(&self) -> bool {
        self.tasks.iter().any(|t| t.blocking)
    }

    /// 阻塞型任务里**最长**的剩余等待时间（收尾等待上限的依据）。
    ///
    /// 取 max 而非 min：`wait_settle` 内部会在最早的完成/到期点返回，
    /// 外层上限只需不早于它截断。返回 `None` 表示没有阻塞任务，
    /// 调用方回退到 [`ASYNC_TOOL_MAX_WAIT_SECS`] 兜底。
    pub fn blocking_max_remaining(&self) -> Option<Duration> {
        self.tasks
            .iter()
            .filter(|t| t.blocking)
            .map(|t| t.remaining())
            .max()
    }

    /// 是否存在指定 call_id 的在飞任务
    pub fn contains(&self, call_id: &str) -> bool {
        self.tasks.iter().any(|t| t.call_id == call_id)
    }

    /// 回报一个子项进度（并行子代理：批内某个子代理完成）。
    ///
    /// 返回 false 表示对应 call_id 已不在飞（已完成/被放弃），进度应被忽略。
    pub fn push_progress(&mut self, call_id: &str, item: AsyncProgressItem) -> bool {
        match self.tasks.iter_mut().find(|t| t.call_id == call_id) {
            Some(t) => {
                t.push_progress(item);
                true
            }
            None => false,
        }
    }

    /// 所有「已有进度」的在飞任务的当前文案，供父层就地刷新 tool_result。
    ///
    /// 只要进度有变化就刷新，模型下一次推理即可见「谁先完成了」。
    pub fn progress_previews(&self) -> Vec<(String, String)> {
        self.tasks
            .iter()
            .filter(|t| !t.progress.is_empty())
            .map(|t| (t.call_id.clone(), t.progress_text()))
            .collect()
    }

    /// 登记并 spawn 一个后台任务。
    ///
    /// `max_wait_secs = 0` 表示不限时，此时用 [`ASYNC_TOOL_MAX_WAIT_SECS`] 兜底。
    pub fn spawn<F>(&mut self, meta: AsyncTaskMeta, fut: F)
    where
        F: Future<Output = AsyncToolOutcome> + Send + 'static,
    {
        let wait = if meta.max_wait_secs == 0 {
            ASYNC_TOOL_MAX_WAIT_SECS
        } else {
            meta.max_wait_secs
        };
        let (tx, rx) = oneshot::channel::<AsyncToolOutcome>();
        self.tasks.push(AsyncToolTask {
            call_id: meta.call_id,
            tool_name: meta.tool_name,
            label: meta.label,
            total: meta.total,
            progress: Vec::new(),
            blocking: meta.blocking,
            started_at: Instant::now(),
            deadline: Instant::now() + Duration::from_secs(wait),
            rx,
        });
        tokio::spawn(async move {
            let outcome = fut.await;
            // 接收端已被丢弃（agent 已结束）时无需报错，忽略即可。
            let _ = tx.send(outcome);
        });
    }

    /// 非阻塞收取所有已完成的任务（供主循环每次迭代调用）。
    ///
    /// v1.0.447：同时回收**已超 max_wait** 的任务。此前过期只在收尾等待
    /// （`wait_settle`）里处理，于是「模型还在正常迭代、没有走到 Responding」
    /// 时，一个跑满 600s 仍未结束的任务会一直挂在登记表里，那条占位
    /// tool_result 永远停在「后台执行中」—— `max_wait` 形同虚设。
    pub fn poll(&mut self) -> Vec<AsyncToolCompletion> {
        let mut done = Vec::new();
        let mut i = 0usize;
        while i < self.tasks.len() {
            let outcome = self.tasks[i].try_collect();
            match outcome {
                Some(outcome) => {
                    let t = self.tasks.remove(i);
                    done.push(AsyncToolCompletion {
                        call_id: t.call_id,
                        tool_name: t.tool_name,
                        label: t.label,
                        outcome,
                        timed_out: false,
                        blocking: t.blocking,
                    });
                    // remove 后索引不变，不递增
                }
                None => i += 1,
            }
        }
        done.extend(self.drain_expired());
        done
    }

    /// 收尾等待：等到「至少一个任务完成」或「最近的一个 deadline 到期」为止。
    ///
    /// 返回的列表可能包含超时被放弃的任务（`timed_out = true`），其 outcome
    /// 是可读的放弃说明，调用方照常回填即可 —— 不静默丢结果。
    pub async fn wait_settle(&mut self, hard_cap: Duration) -> Vec<AsyncToolCompletion> {
        // v1.0.447：先无条件收一次。若此时只有 non-blocking 任务（后台长期命令）
        // 且刚好已跑完，直接 return 会让它留在登记表里，被随后的
        // `abandon_all` 误报成「未完成即被放弃」，真实结果反被覆盖掉。
        let ready = self.poll();
        if !ready.is_empty() {
            return ready;
        }

        // 只等「阻塞型」任务：后台长期命令（blocking=false）不该卡住收尾。
        if !self.has_blocking() {
            return Vec::new();
        }
        let deadline = Instant::now()
            + self
                .tasks
                .iter()
                .filter(|t| t.blocking)
                .map(|t| t.remaining())
                .min()
                .unwrap_or(Duration::ZERO)
                .min(hard_cap);

        loop {
            let done = self.poll();
            if !done.is_empty() {
                return done;
            }
            // 超时任务：统一放弃并给出可读说明
            let expired: Vec<AsyncToolCompletion> = self.drain_expired();
            if !expired.is_empty() {
                return expired;
            }
            if Instant::now() >= deadline {
                return Vec::new();
            }
            tokio::time::sleep(SETTLE_POLL_INTERVAL).await;
        }
    }

    /// 把已超时的任务摘除，并返回可回填的「放弃说明」
    fn drain_expired(&mut self) -> Vec<AsyncToolCompletion> {
        let mut expired = Vec::new();
        let mut i = 0usize;
        while i < self.tasks.len() {
            if self.tasks[i].timed_out() {
                let t = self.tasks.remove(i);
                let elapsed = t.elapsed_ms();
                // 文案必须按任务类型分支：子代理批次才有「聚合结论 / 整批重派」语义，
                // 后台命令（run_command 转后台）只该说进程仍在后台、结果可取回。
                // 旧实现无条件写子代理文案，后台命令 600s 到期后模型会收到
                // 「不要用相同参数整批重复派发 / 子代理结论」这类与事实不符的提示。
                let retrievable = if t.tool_name == "run_subagents_parallel" {
                    "批次仍在后台运行：已完成子代理的结论可随时用 read_tool_result(批次id 或 子代理id) 取回\
                     （放弃后聚合结果不再自动回填本条工具结果）。\
                     不要用相同参数整批重复派发；确有缺口时只对未覆盖的子任务缩小范围重派。"
                } else {
                    "该后台命令可能仍在运行：需要时用 read_tool_result(任务id) 取回已产生的输出。\
                     放弃等待不代表进程已被终止。"
                };
                expired.push(AsyncToolCompletion {
                    call_id: t.call_id,
                    tool_name: t.tool_name,
                    label: t.label.clone(),
                    outcome: AsyncToolOutcome::failure(format!(
                        "后台任务「{}」已等待 {} 秒仍未全部完成，本轮先放弃等待继续其它工作。{}",
                        t.label,
                        elapsed / 1000,
                        retrievable
                    ))
                    .with_elapsed_ms(elapsed),
                    timed_out: true,
                    blocking: t.blocking,
                });
            } else {
                i += 1;
            }
        }
        expired
    }

    /// 放弃全部在飞任务（Agent 收尾/取消时调用），返回可回填的说明列表。
    ///
    /// v1.0.447：放弃前先 `try_collect()` 一次。任务可能在「上一次轮询」与
    /// 「本次放弃」之间刚好跑完，此前无条件把它报成「未完成即被放弃」，
    /// 真实结论被一句放弃说明覆盖 —— 与「绝不静默丢弃结果」的目标正好相反。
    ///
    /// v1.0.517：仍在飞的任务改挂**僵尸收集器**。底层 future 是 detach 的，
    /// 放弃后照旧跑到完；此前 rx 在此被丢弃，聚合结果完成时 `tx.send` 失败
    /// 被静默吞掉 —— 子代理白跑、结论全丢（2026-10-28 会话实证：两批探查
    /// 子代理分别因父代理 403 崩溃与收尾等待超限被放弃，聚合结果全部丢失）。
    /// 现在收集器把最终产出写入 `tool_result_store`，
    /// `read_tool_result(批次id)` 之后仍可取回真实结论。
    pub fn abandon_all(&mut self, reason: &str) -> Vec<AsyncToolCompletion> {
        self.tasks
            .drain(..)
            .map(|t| {
                let AsyncToolTask {
                    call_id,
                    tool_name,
                    label,
                    total: _,
                    progress: _,
                    blocking,
                    started_at,
                    deadline: _,
                    mut rx,
                } = t;
                let collected = match rx.try_recv() {
                    Ok(outcome) => Some(outcome),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Closed) => Some(AsyncToolOutcome::failure(
                        "后台任务已终止（进程退出或任务被取消）",
                    )),
                };
                if let Some(outcome) = collected {
                    return AsyncToolCompletion {
                        call_id,
                        tool_name,
                        label,
                        outcome,
                        timed_out: false,
                        blocking,
                    };
                }
                let elapsed = started_at.elapsed().as_millis() as u64;
                if tool_name == "run_subagents_parallel" {
                    // 放弃等待不等于批次仍在运行。若不收口，模型从
                    // read_tool_result(批次id) 读到的永远是「运行中 k/N」，与
                    // list_agents 的 0 running 自相矛盾，并误判结果尚未生成。
                    sinocode_tools::tool_result_store::close_unfinished_batch(&call_id);
                }
                let zombie_call_id = call_id.clone();
                let zombie_tool_name = tool_name.clone();
                tokio::spawn(async move {
                    if let Ok(outcome) = rx.await {
                        let text = outcome.model_text();
                        sinocode_tools::tool_result_store::store_result(&zombie_call_id, &text);
                        if zombie_tool_name == "run_subagents_parallel" {
                            sinocode_tools::tool_result_store::complete_batch(
                                &zombie_call_id,
                                outcome.success,
                                &text,
                            );
                        }
                    }
                });
                // non-blocking（后台长期命令）本来就不承诺等到结束，
                // 文案要说明进程可能仍在运行，别让模型以为它被杀掉了。
                let why = if blocking {
                    reason.to_string()
                } else {
                    format!("{}（该后台进程可能仍在继续运行）", reason)
                };
                // 阻塞型批次补上「聚合结果完成后可取回」：v1.0.476 会话实证，
                // 模型把放弃理解为结论已丢而整批重派，第二批同样超时、全部丢失。
                let retrievable = if blocking && tool_name == "run_subagents_parallel" {
                    "\n批次仍在后台运行：聚合结果完成后可用 read_tool_result(批次id) 取回真实结论。\
                     不要用相同参数整批重复派发；确有缺口时只对未覆盖的子任务缩小范围重派。"
                } else {
                    ""
                };
                AsyncToolCompletion {
                    call_id,
                    tool_name,
                    label: label.clone(),
                    outcome: AsyncToolOutcome::failure(format!(
                        "后台任务「{}」未完成即被放弃：{}{}",
                        label, why, retrievable
                    ))
                    .with_elapsed_ms(elapsed),
                    timed_out: true,
                    blocking,
                }
            })
            .collect()
    }
}

/// 登记异步任务所需的元信息
pub struct AsyncTaskMeta {
    /// 对应的 tool_call id
    pub call_id: String,
    /// 工具名
    pub tool_name: String,
    /// 人类可读标签
    pub label: String,
    /// 最长等待秒数（0 = 用 [`ASYNC_TOOL_MAX_WAIT_SECS`] 兜底）
    pub max_wait_secs: u64,
    /// 该任务内部子项总数（并行子代理 = 派发数；0 = 未知）
    pub total: usize,
    /// 是否阻塞「本轮收尾」。
    ///
    /// `false` 的任务（如后台长期命令）不会让 Responding 状态停下来等它，
    /// 但只要它在收尾前跑完，结果照样回填 —— 避免启动 dev server 这类
    /// 永不退出的进程把整个任务卡住。
    pub blocking: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn spawn_then_poll_returns_outcome_when_finished() {
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_1".to_string(),
                tool_name: "run_subagents_parallel".to_string(),
                label: "4 个子代理并行执行".to_string(),
                max_wait_secs: 10,
                total: 2,
                blocking: true,
            },
            async { AsyncToolOutcome::success("全部完成") },
        );
        assert_eq!(reg.len(), 1);
        // 立刻 poll 时后台任务通常还没跑完，允许为空；等一小段后必然有结果
        for _ in 0..50 {
            let done = reg.poll();
            if !done.is_empty() {
                assert_eq!(done.len(), 1);
                assert_eq!(done[0].call_id, "call_1");
                assert!(done[0].outcome.success);
                assert_eq!(done[0].outcome.content, "全部完成");
                assert!(reg.is_empty());
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("后台任务完成后 poll 应能收到结果");
    }

    #[tokio::test]
    async fn wait_settle_returns_failure_when_task_channel_dropped() {
        let mut reg = AsyncToolRegistry::new();
        // 立刻失败的后台任务
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_2".to_string(),
                tool_name: "run_command".to_string(),
                label: "后台命令 #1".to_string(),
                max_wait_secs: 5,
                total: 0,
                blocking: true,
            },
            async { AsyncToolOutcome::failure("命令退出码 1") },
        );
        let done = reg.wait_settle(Duration::from_secs(5)).await;
        assert_eq!(done.len(), 1, "收尾等待应拿到完成事件");
        assert!(!done[0].outcome.success);
        // 失败也要有可读正文，不能是空字符串
        assert!(done[0].outcome.model_text().contains("命令退出码 1"));
    }

    #[tokio::test]
    async fn wait_settle_abandons_expired_task_with_readable_text() {
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_3".to_string(),
                tool_name: "run_subagents_parallel".to_string(),
                label: "2 个子代理并行执行".to_string(),
                // 1 秒后即视为过期
                max_wait_secs: 1,
                total: 2,
                blocking: true,
            },
            std::future::pending::<AsyncToolOutcome>(),
        );
        // 硬上限给足，实际由任务自身的 1 秒 deadline 触发放弃
        let done = reg.wait_settle(Duration::from_secs(60)).await;
        assert_eq!(done.len(), 1, "过期任务应被放弃并返回可读说明");
        assert!(done[0].timed_out);
        assert!(done[0].outcome.model_text().contains("放弃等待"));
        assert!(reg.is_empty());
    }

    /// 回归：后台命令超时不得收到子代理专属文案（聚合结论 / 整批重派）。
    #[tokio::test]
    async fn expired_background_command_uses_command_text_not_subagent_text() {
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_bg".to_string(),
                tool_name: "run_command".to_string(),
                label: "后台命令 #1".to_string(),
                max_wait_secs: 1,
                total: 0,
                blocking: false,
            },
            std::future::pending::<AsyncToolOutcome>(),
        );
        // blocking=false 的后台命令不参与 wait_settle 收尾等待（has_blocking() 为 false
        // 会立即返回空）；它的超时由 poll() 末尾的 drain_expired 收口。先让它真正超时。
        tokio::time::sleep(Duration::from_secs(2)).await;
        let done = reg.poll();
        assert_eq!(done.len(), 1);
        let text = done[0].outcome.model_text();
        assert!(text.contains("放弃等待"));
        assert!(
            !text.contains("子代理"),
            "后台命令文案不应出现「子代理」: {text}"
        );
        assert!(
            !text.contains("整批重复派发"),
            "后台命令文案不应出现子代理批次专属的「整批重复派发」: {text}"
        );
        assert!(
            text.contains("后台命令"),
            "应明确告知这是仍在运行的后台命令: {text}"
        );
    }

    #[tokio::test]
    async fn poll_on_empty_registry_is_noop() {
        let mut reg = AsyncToolRegistry::new();
        assert!(reg.poll().is_empty());
        assert!(reg.wait_settle(Duration::from_millis(10)).await.is_empty());
    }

    #[test]
    fn outcome_model_text_covers_success_and_failure() {
        assert_eq!(AsyncToolOutcome::success("ok").model_text(), "ok");
        let f = AsyncToolOutcome::failure("boom");
        assert!(f.model_text().contains("boom"));
    }

    /// 批内子项「谁先完成谁先出现」：进度文案必须体现已完成数量与首行结论。
    ///
    /// **有效性验证**：把 `push_progress` 改成 no-op 后，`progress_previews()`
    /// 返回空，父层的 tool_result 就不会被刷新，本测试精确失败。
    #[tokio::test]
    async fn progress_previews_reflect_completed_items() {
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_p1".to_string(),
                tool_name: "run_subagents_parallel".to_string(),
                label: "3 个子代理并行执行".to_string(),
                max_wait_secs: 10,
                total: 3,
                blocking: true,
            },
            std::future::pending::<AsyncToolOutcome>(),
        );

        assert!(reg.progress_previews().is_empty(), "尚无进度时不应产出文案");

        assert!(reg.push_progress(
            "call_p1",
            AsyncProgressItem {
                name: "explore-2".to_string(),
                success: true,
                head: "a.rs:42 空指针风险".to_string(),
            }
        ));
        assert!(!reg.push_progress(
            "未知 call_id",
            AsyncProgressItem {
                name: "x".to_string(),
                success: true,
                head: "y".to_string(),
            }
        ));

        let previews = reg.progress_previews();
        assert_eq!(previews.len(), 1);
        let (call_id, text) = &previews[0];
        assert_eq!(call_id, "call_p1");
        assert!(text.contains("已完成 1/3"), "进度文案: {}", text);
        assert!(text.contains("explore-2"), "进度文案: {}", text);
        assert!(text.contains("a.rs:42"), "首行结论必须在: {}", text);
        assert!(
            text.contains("重复派发"),
            "必须提醒模型不要重复派发: {}",
            text
        );
    }

    /// v1.0.447：过期任务必须在**常规迭代**里就被回收。
    ///
    /// 此前 `drain_expired` 只在收尾等待时调用，模型还在正常迭代时一个跑满
    /// max_wait 的任务会永远挂在登记表里，那条占位 tool_result 一直停在
    /// 「后台执行中」—— `max_wait` 形同虚设。
    ///
    /// **有效性验证**：把 `poll()` 末尾的 `done.extend(self.drain_expired())`
    /// 去掉后，本测试精确失败于「过期任务应在常规 poll 中被回收」。
    #[tokio::test]
    async fn poll_reclaims_expired_task_during_normal_iteration() {
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_exp".to_string(),
                tool_name: "run_subagents_parallel".to_string(),
                label: "2 个子代理并行执行".to_string(),
                max_wait_secs: 1,
                total: 2,
                blocking: true,
            },
            std::future::pending::<AsyncToolOutcome>(),
        );
        // 尚未到期
        assert!(reg.poll().is_empty(), "未到期不应被回收");
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let done = reg.poll();
        assert_eq!(done.len(), 1, "过期任务应在常规 poll 中被回收");
        assert!(done[0].timed_out);
        assert!(reg.is_empty());
    }

    /// v1.0.447：放弃时若任务**刚好已经跑完**，必须回填真实结果，
    /// 不能被一句「未完成即被放弃」覆盖掉。
    ///
    /// 真实时序：收尾等待返回空 → 走放弃分支，而这中间后台任务完成了。
    ///
    /// **有效性验证**：把 `abandon_all` 里的 `try_collect()` 前置去掉后，
    /// 本测试精确失败于「已完成的任务不能被报成放弃」。
    #[tokio::test]
    async fn abandon_all_keeps_result_of_already_finished_task() {
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_done".to_string(),
                tool_name: "run_command".to_string(),
                label: "后台命令 #1".to_string(),
                max_wait_secs: 10,
                total: 0,
                blocking: false,
            },
            async { AsyncToolOutcome::success("退出码 0，构建成功") },
        );
        // 等到后台任务确实完成
        for _ in 0..100 {
            if !reg.poll().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // 模拟「刚完成但还没被 poll」：重新登记一个已完成的任务
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_done2".to_string(),
                tool_name: "run_command".to_string(),
                label: "后台命令 #2".to_string(),
                max_wait_secs: 10,
                total: 0,
                blocking: false,
            },
            async { AsyncToolOutcome::success("退出码 0，测试通过") },
        );
        tokio::time::sleep(Duration::from_millis(50)).await;

        let abandoned = reg.abandon_all("任务已收尾");
        assert_eq!(abandoned.len(), 1);
        let c = &abandoned[0];
        assert!(
            !c.timed_out,
            "已完成的任务不能被报成放弃，实际: {}",
            c.outcome.model_text()
        );
        assert!(
            c.outcome.model_text().contains("测试通过"),
            "必须保留真实结果，实际: {}",
            c.outcome.model_text()
        );
    }

    /// v1.0.447：`wait_settle` 在无阻塞任务时也要先收一次已完成的结果。
    ///
    /// 此前直接 `return Vec::new()`，随后调用方的 `abandon_all` 会把这个已经
    /// 跑完的后台命令报成「未完成即被放弃」，真实结果反被覆盖。
    ///
    /// **有效性验证**：把 `wait_settle` 开头的无条件 `poll()` 去掉后，
    /// 本测试精确失败于「已完成的结果必须被 wait_settle 收走」。
    #[tokio::test]
    async fn wait_settle_collects_finished_non_blocking_task() {
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_bg".to_string(),
                tool_name: "run_command".to_string(),
                label: "后台命令 #1".to_string(),
                max_wait_secs: 10,
                total: 0,
                blocking: false,
            },
            async { AsyncToolOutcome::success("dev server 已启动") },
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        let done = reg.wait_settle(Duration::from_millis(50)).await;
        assert_eq!(done.len(), 1, "已完成的结果必须被 wait_settle 收走");
        assert!(done[0].outcome.model_text().contains("dev server 已启动"));
        assert!(reg.is_empty());
    }

    /// v1.0.517：收尾等待上限的依据是**阻塞任务的最长剩余时间**。
    ///
    /// 此前写死 ≤600s/轮，v1.0.476 把批次 max_wait 提到 1800s 后两者脱节，
    /// 长批次必然在 600s 被「任务已收尾」放弃。本方法让上限跟随任务声明。
    ///
    /// **有效性验证**：删除 `blocking_max_remaining` 对 blocking 的过滤后，
    /// 本测试精确失败于「非阻塞任务的 1s max_wait 不得拉低上限」。
    #[tokio::test]
    async fn blocking_max_remaining_takes_max_of_blocking_tasks() {
        let mut reg = AsyncToolRegistry::new();
        assert_eq!(reg.blocking_max_remaining(), None, "空登记表应返回 None");
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_block_1".to_string(),
                tool_name: "run_subagents_parallel".to_string(),
                label: "2 个子代理并行执行".to_string(),
                max_wait_secs: 1800,
                total: 2,
                blocking: true,
            },
            std::future::pending::<AsyncToolOutcome>(),
        );
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_bg".to_string(),
                tool_name: "run_command".to_string(),
                label: "后台命令 #1".to_string(),
                max_wait_secs: 1,
                total: 0,
                blocking: false,
            },
            std::future::pending::<AsyncToolOutcome>(),
        );
        let remaining = reg
            .blocking_max_remaining()
            .expect("存在阻塞任务时应返回 Some");
        assert!(
            remaining > Duration::from_secs(1700),
            "应取阻塞任务的最长剩余时间，实际 {:?}",
            remaining
        );
    }

    /// v1.0.517：放弃时仍在飞的批次，聚合结果最终仍必须落库可取回。
    ///
    /// 此前 rx 在 `abandon_all` 里被丢弃，底层批次 future 继续跑到完，
    /// 聚合结果 `tx.send` 失败被静默吞掉 —— 子代理白跑、结论全丢
    /// （2026-10-28 会话实证：两批探查子代理被放弃后聚合结果无法取回）。
    ///
    /// **有效性验证**：把 `abandon_all` 里的僵尸收集器 `tokio::spawn` 去掉后，
    /// 本测试精确失败于「聚合结果应被写入批次记录」。
    #[tokio::test]
    async fn abandon_all_preserves_later_aggregate_via_tool_result_store() {
        let _guard = crate::test_batch_lock().await;
        sinocode_tools::tool_result_store::register_batch(
            "batch-zombie-test",
            "call_zombie_test",
            vec![sinocode_tools::tool_result_store::BatchChild {
                id: "child-zombie-1".to_string(),
                name: "explore-1".to_string(),
                description: "测试子任务：验证僵尸收集器".to_string(),
            }],
        );
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_zombie_test".to_string(),
                tool_name: "run_subagents_parallel".to_string(),
                label: "1 个子代理并行执行".to_string(),
                max_wait_secs: 60,
                total: 1,
                blocking: true,
            },
            async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                AsyncToolOutcome::success("聚合结论：R-BUG-042 已确证").with_tokens(10, 5)
            },
        );

        let abandoned = reg.abandon_all("任务已收尾，不再等待后台任务");
        assert_eq!(abandoned.len(), 1);
        assert!(abandoned[0].timed_out, "仍在飞的任务应报放弃");
        assert!(
            abandoned[0]
                .outcome
                .model_text()
                .contains("read_tool_result"),
            "放弃文案应说明聚合结果完成后可取回，实际: {}",
            abandoned[0].outcome.model_text()
        );

        // 等批次 future 完成（150ms）+ 僵尸收集器把聚合结果写入 store
        tokio::time::sleep(Duration::from_millis(500)).await;
        let snap = sinocode_tools::tool_result_store::get_batch("batch-zombie-test")
            .expect("批次应已登记");
        assert!(!snap.running, "僵尸收集器应把批次收口");
        let result = snap.result.expect("聚合结果应被僵尸收集器写入批次记录");
        assert!(
            result.contains("聚合结论"),
            "聚合结果应可取回，实际: {}",
            result
        );
        sinocode_tools::tool_result_store::clear_batches();
    }

    /// v1.0.565：被放弃的批次必须立刻停止报告「运行中」，同时僵尸收集器
    /// 仍保留后续真实聚合结果的回填能力。此前只有 rx 被丢弃时挂收集器，
    /// 批次 store 的 running 标志永远不清除，父代理读到的进度与
    /// list_agents 的 0 running 自相矛盾并提前结束会话。
    #[tokio::test]
    async fn abandon_all_closes_batch_running_state_immediately() {
        let _guard = crate::test_batch_lock().await;
        sinocode_tools::tool_result_store::register_batch(
            "batch-abandon-close",
            "call_abandon_close",
            vec![sinocode_tools::tool_result_store::BatchChild {
                id: "child-abandon-1".to_string(),
                name: "explore-1".to_string(),
                description: "测试子任务：验证放弃时收口".to_string(),
            }],
        );
        let mut reg = AsyncToolRegistry::new();
        reg.spawn(
            AsyncTaskMeta {
                call_id: "call_abandon_close".to_string(),
                tool_name: "run_subagents_parallel".to_string(),
                label: "1 个子代理并行执行".to_string(),
                max_wait_secs: 60,
                total: 1,
                blocking: true,
            },
            std::future::pending::<AsyncToolOutcome>(),
        );

        let abandoned = reg.abandon_all("任务已收尾");
        assert_eq!(abandoned.len(), 1);
        let snap = sinocode_tools::tool_result_store::get_batch("batch-abandon-close")
            .expect("批次应仍可查询");
        assert!(!snap.running, "放弃后不得继续报告运行中");
        assert!(snap.result.is_none(), "放弃等待时不应伪造聚合结果");

        sinocode_tools::tool_result_store::clear_batches();
    }
}
