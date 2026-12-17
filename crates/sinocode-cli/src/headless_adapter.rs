// =============================================================================
// SinoCode CLI - Headless 引擎归一 B5：AgentStreamEvent → HeadlessEvent 适配
// =============================================================================
//
// headless / rpc 此前在 `headless::run_turn` 手写了一整套「推理 → 工具 → 续写」
// 循环（无 hooks、无 failover、无压缩），是四前端归一后最后一处独立引擎。
// B5 改为委托 core `build_engine` + `run_turn`；本文件只做事件翻译：
//
//   core AgentStreamEvent ──► HeadlessEvent（JsonStream/rpc 的既有 wire 契约）
//
// 刻意不引入新的 HeadlessEvent 变体、不改 `run_turn` 的 6 参签名、不改
// `TurnState`，这样 main.rs 的 `-p` 与 rpc_mode.rs 的持久会话都零改动。

use std::collections::HashMap;
use std::sync::Arc;

use sinocode_core::agent::{AgentOutput, AgentStreamEvent, ApprovalDecision};
use tokio::sync::{mpsc, oneshot};

use crate::headless::HeadlessEvent;

// ── #7 opt-in 客户端审批（RPC 模式）──
//
// 默认（`client_approval = None`）：保持「headless 无审批 UI 一律批准」的旧行为。
// 客户端显式 `set_approval` 切入 `client` 模式后，事件泵在遇到
// `ApprovalRequired` / `PermissionRequired` 时把请求交给 `ApprovalResolver`
// 等待客户端裁决；超时/断连/未知回包由裁决器 fail-closed 返回 `Rejected`。
// 未 opt-in 的旧客户端字节行为完全不变。

/// 审批请求种类（透传给客户端，`approval` | `permission`）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalKind {
    /// 风险等级审批（`AgentStreamEvent::ApprovalRequired`）
    Approval,
    /// 执行器层权限请求（`AgentStreamEvent::PermissionRequired`）
    Permission,
}

impl ApprovalKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Permission => "permission",
        }
    }
}

/// 一次客户端审批请求的内容
#[derive(Debug, Clone)]
pub(crate) struct ApprovalPrompt {
    pub kind: ApprovalKind,
    /// `(工具名, 风险等级或拒绝原因, 参数 JSON)`，与 core 事件同序同形
    pub tools: Vec<(String, String, String)>,
}

/// 客户端裁决器：发出审批请求并等待决定。
///
/// 实现方必须自行保证 fail-closed：超时 / 断连 / 回包丢失都返回 `Rejected`，
/// 绝不能以 `Approved` 兜底。
pub(crate) type ApprovalResolver = Arc<
    dyn Fn(ApprovalPrompt) -> futures::future::BoxFuture<'static, ApprovalDecision> + Send + Sync,
>;

/// opt-in 客户端审批拦截：返回 `true` 表示该事件已由客户端通道裁决并已把决定
/// 交给 core（调用方勿再交给 `handle_event`，否则会再发一次自动 `Approved`）。
async fn resolve_client_approval(
    ev: &AgentStreamEvent,
    approval_tx: &Option<mpsc::Sender<ApprovalDecision>>,
    client_approval: Option<&ApprovalResolver>,
) -> bool {
    let Some(resolve) = client_approval else {
        return false;
    };
    let (kind, tools) = match ev {
        AgentStreamEvent::ApprovalRequired { tools } => (ApprovalKind::Approval, tools.clone()),
        AgentStreamEvent::PermissionRequired { tools, .. } => {
            (ApprovalKind::Permission, tools.clone())
        }
        _ => return false,
    };
    let decision = resolve(ApprovalPrompt { kind, tools }).await;
    if let Some(tx) = approval_tx {
        let _ = tx.send(decision).await;
    }
    true
}

/// 事件泵累积的终态统计（喂给唯一的 `HeadlessEvent::Done`）。
#[derive(Default)]
pub struct TurnStats {
    pub tokens_used: usize,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub iterations: usize,
    pub success: bool,
    pub saw_error: bool,
}

/// 工具调用配对：Started 记 call_id→工具名，Result/Executed/Finished 用 id 找回。
struct PendingCall {
    tool: String,
    iteration: usize,
    /// 插入序号（Started 顺序）。旧事件源的 ToolExecuted 不带 call_id，
    /// 只能按「同工具名里最早一张未完成卡片」FIFO 配对。
    seq: u64,
    /// `ToolCallFinished` 已到、但正文可能还没到（core 在 finalize 路径先发
    /// Finished 再发 Result）。此时**不能立刻**发 ToolCallComplete，否则同一
    /// 次调用会出两条 complete（先一条空 output、再一条真 output）。暂存到
    /// 事件泵排空时，若始终没有正文事件再兜底发出。
    deferred: Option<DeferredFinish>,
}

/// 暂存的 Finished 兜底信息（仅在无正文事件时使用）。
struct DeferredFinish {
    success: bool,
    duration_ms: u64,
    output: String,
}

/// 按 call_id 取走待完成调用；不带 id 的旧事件源按「同工具名 + 最早 seq」FIFO 配对。
fn take_pending(
    pending: &mut HashMap<String, PendingCall>,
    call_id: Option<&str>,
    tool_name: &str,
) -> Option<PendingCall> {
    match call_id {
        Some(id) => pending.remove(id),
        None => {
            let key = pending
                .iter()
                .filter(|(_, p)| p.tool == tool_name)
                .min_by_key(|(_, p)| p.seq)
                .map(|(k, _)| k.clone())?;
            pending.remove(&key)
        }
    }
}

/// 把一条 core 事件翻译成 0..N 条 HeadlessEvent（写入 `sink_out`）。
///
/// B5 全量复查后始终返回 false：终止只由主任务的 `done_rx` 决定。
#[allow(clippy::too_many_arguments)]
async fn handle_event(
    ev: AgentStreamEvent,
    tool_log: &(dyn Fn(&str) + Send + Sync),
    sink_out: &mut Vec<HeadlessEvent>,
    pending: &mut HashMap<String, PendingCall>,
    next_seq: &mut u64,
    iteration: &mut usize,
    stats: &mut TurnStats,
    approval_tx: &Option<mpsc::Sender<ApprovalDecision>>,
    tool_call_count: &mut usize,
    last_content: &mut String,
) -> bool {
    match ev {
        AgentStreamEvent::InferenceStart { iteration: it, .. } => {
            *iteration = it.max(1);
            sink_out.push(HeadlessEvent::InferenceStart {
                iteration: *iteration,
            });
        }
        AgentStreamEvent::IterationProgress { current, .. } => {
            if current > 0 {
                *iteration = current;
            }
        }
        AgentStreamEvent::InferenceComplete {
            content,
            prompt_tokens,
            completion_tokens,
            ..
        } => {
            *last_content = content.clone();
            if let (Some(p), Some(c)) = (prompt_tokens, completion_tokens) {
                stats.prompt_tokens += p as usize;
                stats.completion_tokens += c as usize;
                stats.tokens_used += (p as usize) + (c as usize);
            }
            sink_out.push(HeadlessEvent::InferenceComplete {
                iteration: *iteration,
                content,
                tool_call_count: *tool_call_count,
            });
            *tool_call_count = 0;
        }
        AgentStreamEvent::ToolCallStarted {
            call_id,
            tool_name,
            arguments,
        } => {
            *tool_call_count += 1;
            let seq = *next_seq;
            *next_seq += 1;
            pending.insert(
                call_id.clone(),
                PendingCall {
                    tool: tool_name.clone(),
                    iteration: *iteration,
                    seq,
                    deferred: None,
                },
            );
            sink_out.push(HeadlessEvent::ToolCallStart {
                iteration: *iteration,
                tool: tool_name,
                arguments,
            });
        }
        // B4 新增：带 call_id + 结果正文，正好是 ToolCallComplete 的权威来源。
        AgentStreamEvent::ToolCallResult {
            call_id,
            content,
            success,
            duration_ms,
        } => {
            let (tool, iter) = pending
                .remove(&call_id)
                .map(|p| (p.tool, p.iteration))
                .unwrap_or_else(|| (String::new(), *iteration));
            tool_log(&format!(
                "[工具] {} - {} ({}ms)",
                tool,
                if success { "成功" } else { "失败" },
                duration_ms
            ));
            sink_out.push(HeadlessEvent::ToolCallComplete {
                iteration: iter,
                tool,
                success,
                duration_ms,
                output: content,
            });
        }
        AgentStreamEvent::ToolCallFinished {
            call_id,
            tool_name,
            success,
            duration_ms,
            error_message,
            ..
        } => {
            // 不能立刻收口：finalize 路径先发 Finished 再发 Result（带正文），
            // 立即发会得到两条 complete（先空正文、后真正文）。把 Finished 暂存
            // 在 pending 上，等 Result/Executed 用同 id 取走；只有始终没有正文
            // 事件（审批拒绝 / 参数解析失败 / 跳过执行）才由排空阶段兜底发出。
            if let Some(mut p) = take_pending(pending, Some(&call_id), &tool_name) {
                p.deferred = Some(DeferredFinish {
                    success,
                    duration_ms,
                    output: error_message.unwrap_or_default(),
                });
                pending.insert(call_id, p);
            }
        }
        AgentStreamEvent::ToolExecuted {
            call_id,
            tool_name,
            result,
            is_error,
            async_pending,
            ..
        } => {
            // 异步工具**派发占位**（async_pending=true）不是完成事件：真实结果
            // 稍后由 apply_async_completion 回填并再发一条 ToolExecuted。此前
            // 不看该标志，派发瞬间就推一条「完成」，与紧随其后的占位说明自相
            // 矛盾，回填时又推第二条。
            if async_pending {
                return false;
            }
            // v1.0.633 起 core 带 call_id，可精确配对；旧事件源（无 id）按
            // 同工具名 FIFO 兜底。配对不到 Started 的事件仍照旧透出（例如
            // run_single 路径的 ToolExecuted 可能早于/晚于卡片生命周期）。
            let paired = take_pending(pending, call_id.as_deref(), &tool_name);
            let (tool, iter, duration_ms) = match paired {
                Some(p) => {
                    let duration_ms = p.deferred.as_ref().map(|d| d.duration_ms).unwrap_or(0);
                    (p.tool, p.iteration, duration_ms)
                }
                None => (tool_name, *iteration, 0),
            };
            sink_out.push(HeadlessEvent::ToolCallComplete {
                iteration: iter,
                tool,
                success: !is_error,
                duration_ms,
                output: result,
            });
        }
        // headless 无交互审批 UI：一律批准（旧手写循环从不弹审批，直接执行）。
        AgentStreamEvent::ApprovalRequired { .. } | AgentStreamEvent::PermissionRequired { .. } => {
            if let Some(tx) = approval_tx {
                let _ = tx.send(ApprovalDecision::Approved).await;
            }
        }
        AgentStreamEvent::SessionStats {
            total_input_tokens,
            total_output_tokens,
            iteration_count,
            ..
        } => {
            // SessionStats 是累计权威值，覆盖逐轮累加的估算。
            // 分项一并记录：总 token = prompt + completion，JSON/文件输出不能用
            // 总和顶替 prompt 又把 completion 写死为 0。
            stats.prompt_tokens = total_input_tokens as usize;
            stats.completion_tokens = total_output_tokens as usize;
            stats.tokens_used = (total_input_tokens + total_output_tokens) as usize;
            stats.iterations = iteration_count;
        }
        AgentStreamEvent::Warning(msg) | AgentStreamEvent::System(msg) => {
            tool_log(&msg);
        }
        AgentStreamEvent::Error(msg) => {
            // B5 全量复查：core 的 `Error` **不是**终态——工具参数纠错、超时
            // 兜底等路径会发 Error 后继续 FSM。旧实现 `return true` 会让泵提前
            // 收摊，丢掉后续 ToolCall*/InferenceComplete/Done 事件并误判失败。
            // 这里只记标志，终止完全交给主任务的 `done_rx`。
            *last_content = msg;
            stats.saw_error = true;
        }
        AgentStreamEvent::Done { output } => {
            stats.success = !matches!(output, AgentOutput::Error(_)) && !stats.saw_error;
            // 不终止：core 的 Done 在 run_inner 内发出，后面仍可能有
            // SessionStats / MessagesSynced 等尾事件；等 done_rx 统一排空。
        }
        // Token / Thinking / ToolCallDelta / MessagesSynced / CompactionPerformed /
        // CommandOutput / 计划审查 / Subagent* / 心跳 …：headless 的 JsonStream
        // wire 没有对应项（且刻意不新增变体，保持协议稳定），静默忽略。
        _ => {}
    }
    false
}

/// 运行事件泵：与 core `run_turn` 并发，主任务结束后排空尾事件再退出。
///
/// `done_rx` 由主任务在 `run_turn` 返回后发出——core 的 `Done` 在 run_inner
/// 内发、外层 `MessagesSynced` 在返回后发，不能见 `Done` 就立刻停。
pub(crate) async fn pump_events(
    mut rx: mpsc::Receiver<AgentStreamEvent>,
    sink: &(dyn Fn(&HeadlessEvent) + Send + Sync),
    tool_log: &(dyn Fn(&str) + Send + Sync),
    approval_tx: Option<mpsc::Sender<ApprovalDecision>>,
    client_approval: Option<ApprovalResolver>,
    mut done_rx: oneshot::Receiver<()>,
    stats: &mut TurnStats,
) {
    let mut pending: HashMap<String, PendingCall> = HashMap::new();
    let mut next_seq = 0u64;
    let mut iteration = 0usize;
    let mut tool_call_count = 0usize;
    let mut last_content = String::new();
    // `done_rx` 是**唯一**终止信号：主任务在 `run_turn` 返回后发出。core 的
    // Error/Done 都不是可靠终止点（Error 可恢复、Done 之后还有尾事件），
    // 所以不因事件提前进入排空。B5 全量复查修复。
    let mut draining = false;

    loop {
        if draining {
            // 排空：主任务已结束，channel 里剩余尾事件收干净即退出。
            // event_tx 被 ToolExecutor 的 output_callback 持有 clone，channel
            // 不会自行关闭，故用短超时而非等 recv() -> None。
            match tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await {
                Ok(Some(ev)) => {
                    let mut out = Vec::new();
                    if !resolve_client_approval(&ev, &approval_tx, client_approval.as_ref()).await {
                        handle_event(
                            ev,
                            tool_log,
                            &mut out,
                            &mut pending,
                            &mut next_seq,
                            &mut iteration,
                            stats,
                            &approval_tx,
                            &mut tool_call_count,
                            &mut last_content,
                        )
                        .await;
                    }
                    flush(&out, sink);
                    continue;
                }
                _ => break,
            }
        }
        tokio::select! {
            biased;
            _ = &mut done_rx => {
                draining = true;
                continue;
            }
            maybe = rx.recv() => {
                let Some(ev) = maybe else { break };
                let mut out = Vec::new();
                if !resolve_client_approval(&ev, &approval_tx, client_approval.as_ref()).await {
                    handle_event(
                        ev, tool_log, &mut out, &mut pending, &mut next_seq, &mut iteration,
                        stats, &approval_tx, &mut tool_call_count, &mut last_content,
                    ).await;
                }
                flush(&out, sink);
            }
        }
    }

    // 排空结束：仍带 deferred 的调用是「只有 Finished、没有正文事件」的
    // 兜底情形（审批拒绝 / 参数解析失败 / 跳过执行）。此时才发 ToolCallComplete。
    // 按 Started 顺序输出，保证 JSONL 中工具事件顺序稳定。
    let mut leftover: Vec<(u64, HeadlessEvent)> = pending
        .into_values()
        .filter_map(|p| {
            let d = p.deferred?;
            Some((
                p.seq,
                HeadlessEvent::ToolCallComplete {
                    iteration: p.iteration,
                    tool: p.tool,
                    success: d.success,
                    duration_ms: d.duration_ms,
                    output: d.output,
                },
            ))
        })
        .collect();
    leftover.sort_by_key(|(seq, _)| *seq);
    let tail: Vec<HeadlessEvent> = leftover.into_iter().map(|(_, e)| e).collect();
    flush(&tail, sink);
}

fn flush(out: &[HeadlessEvent], sink: &(dyn Fn(&HeadlessEvent) + Send + Sync)) {
    for e in out {
        sink(e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_core::agent::AgentOutput;

    fn no_log(_: &str) {}
    fn no_log_fn() -> &'static (dyn Fn(&str) + Send + Sync) {
        &no_log
    }

    #[tokio::test]
    async fn inference_start_and_complete_map_to_headless_events() {
        let mut out = Vec::new();
        let mut pending = HashMap::new();
        let mut next_seq = 0u64;
        let mut iteration = 0usize;
        let mut stats = TurnStats::default();
        let mut tool_call_count = 0usize;
        let mut last_content = String::new();
        let stop = handle_event(
            AgentStreamEvent::InferenceStart {
                model_name: Some("m".into()),
                iteration: 1,
                created_at: None,
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut next_seq,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(!stop);
        assert!(matches!(
            out[0],
            HeadlessEvent::InferenceStart { iteration: 1 }
        ));

        out.clear();
        handle_event(
            AgentStreamEvent::InferenceComplete {
                content: "答案".into(),
                has_tool_calls: false,
                prompt_tokens: Some(10),
                completion_tokens: Some(5),
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: None,
                context_usage_ratio: None,
                context_capacity: None,
                model_name: None,
                created_at: None,
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut next_seq,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(matches!(
            &out[0],
            HeadlessEvent::InferenceComplete { content, .. } if content == "答案"
        ));
        assert_eq!(stats.tokens_used, 15);
    }

    /// B4 的 ToolCallResult 是 ToolCallComplete.output 的权威来源（带 call_id）。
    #[tokio::test]
    async fn tool_call_result_pairs_with_started_call_id() {
        let mut out = Vec::new();
        let mut pending = HashMap::new();
        let mut next_seq = 0u64;
        let mut iteration = 1usize;
        let mut stats = TurnStats::default();
        let mut tool_call_count = 0usize;
        let mut last_content = String::new();
        handle_event(
            AgentStreamEvent::ToolCallStarted {
                call_id: "c1".into(),
                tool_name: "read_file".into(),
                arguments: "{}".into(),
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut next_seq,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(
            matches!(&out[0], HeadlessEvent::ToolCallStart { tool, .. } if tool == "read_file")
        );

        out.clear();
        handle_event(
            AgentStreamEvent::ToolCallResult {
                call_id: "c1".into(),
                content: "文件内容".into(),
                success: true,
                duration_ms: 3,
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut next_seq,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(matches!(
            &out[0],
            HeadlessEvent::ToolCallComplete { tool, success, output, .. }
                if tool == "read_file" && *success && output == "文件内容"
        ));
        assert!(pending.is_empty(), "配对后应清掉 pending");
    }

    /// 审批事件在 headless 一律自动批准（旧手写循环从不弹审批）。
    #[tokio::test]
    async fn approval_events_are_auto_approved() {
        let (atx, mut arx) = mpsc::channel(4);
        let mut out = Vec::new();
        let mut pending = HashMap::new();
        let mut next_seq = 0u64;
        let mut iteration = 1usize;
        let mut stats = TurnStats::default();
        let mut tool_call_count = 0usize;
        let mut last_content = String::new();
        handle_event(
            AgentStreamEvent::ApprovalRequired { tools: vec![] },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut next_seq,
            &mut iteration,
            &mut stats,
            &Some(atx),
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(matches!(arx.try_recv(), Ok(ApprovalDecision::Approved)));
    }

    /// #7 opt-in：开启客户端审批后，审批/权限事件交裁决器而不是自动批准；
    /// 非审批事件不被拦截（`resolve_client_approval` 返回 `false`）。
    #[tokio::test]
    async fn client_approval_intercepts_approval_and_permission_events() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_clone = seen.clone();
        let resolver: ApprovalResolver = Arc::new(move |prompt: ApprovalPrompt| {
            seen_clone
                .lock()
                .unwrap()
                .push(prompt.kind.as_str().to_string());
            Box::pin(async move {
                ApprovalDecision::Rejected {
                    reason: "客户端拒绝".to_string(),
                }
            })
        });

        let (atx, mut arx) = mpsc::channel(4);
        let ev = AgentStreamEvent::ApprovalRequired {
            tools: vec![(
                "write_file".to_string(),
                "Medium".to_string(),
                "{}".to_string(),
            )],
        };
        let handled = resolve_client_approval(&ev, &Some(atx), Some(&resolver)).await;
        assert!(handled, "opt-in 后审批事件必须交客户端裁决");
        assert!(matches!(
            arx.try_recv(),
            Ok(ApprovalDecision::Rejected { .. })
        ));

        let (atx2, mut arx2) = mpsc::channel(4);
        let ev2 = AgentStreamEvent::PermissionRequired {
            tools: vec![],
            grants: vec![],
        };
        let handled2 = resolve_client_approval(&ev2, &Some(atx2), Some(&resolver)).await;
        assert!(handled2, "权限请求走同一客户端审批通道");
        assert!(matches!(
            arx2.try_recv(),
            Ok(ApprovalDecision::Rejected { .. })
        ));
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["approval", "permission"],
            "两种审批事件都要经过裁决器，且只调一次"
        );

        // 非审批事件不得被拦截
        let done = AgentStreamEvent::Done {
            output: AgentOutput::Text("x".to_string()),
        };
        assert!(
            !resolve_client_approval(&done, &None, Some(&resolver)).await,
            "非审批事件应返回 false 继续走 handle_event"
        );
    }

    /// B5 全量复查：Done / Error **不再**是泵的终止信号（core 的 Error 可恢复、
    /// Done 之后还有尾事件）。它们只更新统计；泵统一由主任务 done_rx 收口。
    #[tokio::test]
    async fn done_and_error_update_stats_without_terminating_pump() {
        let mut out = Vec::new();
        let mut pending = HashMap::new();
        let mut next_seq = 0u64;
        let mut iteration = 1usize;
        let mut stats = TurnStats::default();
        let mut tool_call_count = 0usize;
        let mut last_content = String::new();
        let stop = handle_event(
            AgentStreamEvent::Done {
                output: AgentOutput::Text("好".into()),
            },
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut next_seq,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(!stop, "Done 不应提前终止泵");
        assert!(stats.success);

        let stop = handle_event(
            AgentStreamEvent::Error("失败".into()),
            no_log_fn(),
            &mut out,
            &mut pending,
            &mut next_seq,
            &mut iteration,
            &mut stats,
            &None,
            &mut tool_call_count,
            &mut last_content,
        )
        .await;
        assert!(!stop, "Error 也不应提前终止泵（core 可恢复）");
        assert!(stats.saw_error);
    }

    /// 每个工具调用在 headless wire 上必须**恰好一条** ToolCallComplete。
    ///
    /// core 的三条生产路径事件顺序不同：finalize 是 Finished→Result、同步路径
    /// 是 Executed→Finished、异步回填是 Finished→Executed。原适配器对每个事件
    /// 都直接推 complete，导致 JSONL 里每次调用出两条（其中一条 output 为空或
    /// 重复）。这里逐路径断言只出 1 条，且正文来自带内容的事件。
    fn count_completes(out: &[HeadlessEvent]) -> usize {
        out.iter()
            .filter(|e| matches!(e, HeadlessEvent::ToolCallComplete { .. }))
            .count()
    }

    fn complete_output(out: &[HeadlessEvent]) -> String {
        out.iter()
            .find_map(|e| match e {
                HeadlessEvent::ToolCallComplete { output, .. } => Some(output.clone()),
                _ => None,
            })
            .expect("必须有 complete")
    }

    /// 测试夹具：一次调用的最小状态集。
    struct Harness {
        out: Vec<HeadlessEvent>,
        pending: HashMap<String, PendingCall>,
        next_seq: u64,
        iteration: usize,
        stats: TurnStats,
        tool_call_count: usize,
        last_content: String,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                pending: HashMap::new(),
                next_seq: 0,
                iteration: 1,
                stats: TurnStats::default(),
                tool_call_count: 0,
                last_content: String::new(),
            }
        }

        async fn feed(&mut self, ev: AgentStreamEvent) {
            handle_event(
                ev,
                no_log_fn(),
                &mut self.out,
                &mut self.pending,
                &mut self.next_seq,
                &mut self.iteration,
                &mut self.stats,
                &None,
                &mut self.tool_call_count,
                &mut self.last_content,
            )
            .await;
        }
    }

    fn started(call_id: &str, tool: &str) -> AgentStreamEvent {
        AgentStreamEvent::ToolCallStarted {
            call_id: call_id.into(),
            tool_name: tool.into(),
            arguments: "{}".into(),
        }
    }

    fn finished(call_id: &str, tool: &str, success: bool, error: Option<&str>) -> AgentStreamEvent {
        AgentStreamEvent::ToolCallFinished {
            call_id: call_id.into(),
            tool_name: tool.into(),
            success,
            duration_ms: 7,
            error_message: error.map(str::to_string),
            recoverable: !success,
        }
    }

    #[tokio::test]
    async fn finalize_order_finished_then_result_emits_single_complete() {
        let mut h = Harness::new();
        h.feed(started("c1", "read_file")).await;
        h.feed(finished("c1", "read_file", true, None)).await;
        assert_eq!(count_completes(&h.out), 0, "Finished 只暂存，不应立即收口");
        h.feed(AgentStreamEvent::ToolCallResult {
            call_id: "c1".into(),
            content: "正文".into(),
            success: true,
            duration_ms: 7,
        })
        .await;
        assert_eq!(
            count_completes(&h.out),
            1,
            "Finished→Result 只能有一条 complete"
        );
        assert_eq!(complete_output(&h.out), "正文");
        assert!(h.pending.is_empty());
    }

    #[tokio::test]
    async fn sync_order_executed_then_finished_emits_single_complete() {
        let mut h = Harness::new();
        h.feed(started("c1", "run_command")).await;
        h.feed(AgentStreamEvent::ToolExecuted {
            call_id: Some("c1".into()),
            tool_name: "run_command".into(),
            result: "退出码 0".into(),
            is_error: false,
            async_pending: false,
            details: None,
        })
        .await;
        h.feed(finished("c1", "run_command", true, None)).await;
        assert_eq!(
            count_completes(&h.out),
            1,
            "Executed→Finished 只能有一条 complete"
        );
        assert_eq!(complete_output(&h.out), "退出码 0");
        assert!(
            h.pending.is_empty(),
            "Finished 后 pending 必须清空，不留 deferred"
        );
    }

    /// 异步派发占位（async_pending=true）不得当完成事件透出；真实回填才收口。
    #[tokio::test]
    async fn async_placeholder_is_not_a_completion() {
        let mut h = Harness::new();
        h.feed(started("c1", "run_subagents_parallel")).await;
        h.feed(AgentStreamEvent::ToolExecuted {
            call_id: Some("c1".into()),
            tool_name: "run_subagents_parallel".into(),
            result: "已派出 3 个子代理".into(),
            is_error: false,
            async_pending: true,
            details: None,
        })
        .await;
        assert_eq!(count_completes(&h.out), 0, "占位不是完成");

        // 完成时 core 发 Finished 再发真实 ToolExecuted
        h.feed(finished("c1", "run_subagents_parallel", true, None))
            .await;
        h.feed(AgentStreamEvent::ToolExecuted {
            call_id: Some("c1".into()),
            tool_name: "run_subagents_parallel".into(),
            result: "聚合结论".into(),
            is_error: false,
            async_pending: false,
            details: None,
        })
        .await;
        assert_eq!(count_completes(&h.out), 1);
        assert_eq!(complete_output(&h.out), "聚合结论");
    }

    /// 审批拒绝 / 参数解析失败：只有 Finished、没有正文事件。complete 必须由
    /// 排空阶段兜底发出（否则调用在 wire 上永远没有完成记录）。
    #[tokio::test]
    async fn finished_only_call_is_flushed_when_pump_drains() {
        let (tx, rx) = mpsc::channel(8);
        let (done_tx, done_rx) = oneshot::channel();
        let seen: std::sync::Arc<std::sync::Mutex<Vec<HeadlessEvent>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let sink = move |e: &HeadlessEvent| {
            seen2.lock().unwrap().push(e.clone());
        };
        tx.send(started("c1", "edit_file")).await.unwrap();
        tx.send(finished("c1", "edit_file", false, Some("用户拒绝")))
            .await
            .unwrap();
        drop(tx);
        done_tx.send(()).unwrap();
        let mut stats = TurnStats::default();
        pump_events(rx, &sink, no_log_fn(), None, None, done_rx, &mut stats).await;

        let events = seen.lock().unwrap().clone();
        let completes: Vec<&HeadlessEvent> = events
            .iter()
            .filter(|e| matches!(e, HeadlessEvent::ToolCallComplete { .. }))
            .collect();
        assert_eq!(completes.len(), 1, "Finished-only 调用必须在排空时兜底收口");
        assert!(matches!(
            completes[0],
            HeadlessEvent::ToolCallComplete { tool, success: false, output, .. }
                if tool == "edit_file" && output == "用户拒绝"
        ));
    }
}
