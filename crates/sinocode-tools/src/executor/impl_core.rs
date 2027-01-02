// =============================================================================
// SinoCode Tools - 工具执行器：构造、权限与主执行流程
// =============================================================================

use super::*;

/// 相邻两次相同调用的间隔达到该值即视为「主动轮询」而非死循环。
///
/// 取 10 秒：模型卡死后重试通常在 1~3 秒内连续发生；而等待构建/上传/下载
/// 完成的轮询间隔普遍在 15 秒以上（实测发布任务为 16~20 秒）。
const DOOM_LOOP_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

/// 工具执行槽位守卫（RAII）：进入时保存并覆写 `current_tool_name`，
/// Drop 时（含正常返回 / 早退 / panic）把在飞计数减回；计数归零即清槽。
///
/// 修复 v1.0.709 B2：旧实现在 `execute_inner` 入口裸写 `current_tool_name`
/// **从不还原**，执行器空闲后槽位残留上一个工具名——未授权路径直调
/// `resolve_path`（undo/redo 快照等）会误命中 `runtime_overrides` 宽松分支。
///
/// 语义（首个进入者占有，末个退出者清零）：
/// - 进入：槽位为空则写入本工具名（非空 = 已有并行/嵌套在飞，不覆盖——
///   并行批次共享单槽位，谁先占有由并发顺序决定，无所谓，因为读端
///   `resolve_path` 在 `tool_exec_inflight ≥ 2` 时一律走严格分支）。
/// - 退出：在飞计数 -1，归零时把槽位清回 `None`。
///
/// 计数保证「清零时无任何在飞调用」：交错顺序（A 先入 B 后入、A 先出 B 后出等）
/// 都不会残留上一批的工具名；panic 走 Drop 同样收口。
struct CurrentToolGuard {
    slot: std::sync::Arc<std::sync::RwLock<Option<String>>>,
    inflight: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    owns_slot: bool,
}

impl CurrentToolGuard {
    fn enter(context: &crate::types::ToolContext, tool_name: &str) -> Self {
        let owns_slot = {
            let mut ct = context
                .current_tool_name
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if ct.is_none() {
                *ct = Some(tool_name.to_string());
                true
            } else {
                false
            }
        };
        context
            .tool_exec_inflight
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self {
            slot: context.current_tool_name.clone(),
            inflight: context.tool_exec_inflight.clone(),
            owns_slot,
        }
    }
}

impl Drop for CurrentToolGuard {
    fn drop(&mut self) {
        self.inflight
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        // 只有写入槽位的那个守卫退出时才清槽：已授权工具先退出、另一个未授权
        // 工具仍在飞时，槽位若继续挂着授权工具名（在飞=1），后者的 resolve_path
        // 会误判 `is_current_tool_approved` 走宽松分支（v1.0.709 B2 的残留缺口）。
        if self.owns_slot {
            *self.slot.write().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

/// 计算工具结果的指纹，用于判断同一调用的重复执行是否产出了新信息。
///
/// 只覆盖模型实际看到的内容（成功标记 + content/error），不包含耗时等
/// 每次都会变化的元数据 —— 否则任何重复调用都会被误判为「有进展」。
fn tool_result_fingerprint(result: &ToolExecutionResult) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    result.success.hash(&mut hasher);
    result.content.as_deref().unwrap_or("").hash(&mut hasher);
    result.error.as_deref().unwrap_or("").hash(&mut hasher);
    hasher.finish()
}

impl ToolExecutor {
    /// 创建新的工具执行器（参数校验默认 Lenient 策略，行为与历史一致）
    pub fn new(registry: Arc<ToolRegistry>, context: ToolContext) -> Self {
        Self::new_with_policy(
            registry,
            context,
            crate::validation::AdditionalPropertiesPolicy::Lenient,
        )
    }

    /// 创建新的工具执行器，并指定工具参数校验的 additionalProperties 策略
    ///
    /// P0-2：Lenient（默认）按 schema 原样校验；Strict 会在 schema 未显式声明时
    /// 注入 `additionalProperties: false`，拒绝模型传入的未声明参数。
    pub fn new_with_policy(
        registry: Arc<ToolRegistry>,
        context: ToolContext,
        param_validation_policy: crate::validation::AdditionalPropertiesPolicy,
    ) -> Self {
        let permission_rules = Arc::new(RwLock::new(context.permission_rules.clone()));
        Self {
            registry,
            context,
            mcp_clients: Arc::new(RwLock::new(None)),
            terminals: Arc::new(std::sync::Mutex::new(
                crate::terminal::TerminalRegistry::new(),
            )),
            lazy_user_mcp: Arc::new(RwLock::new(None)),
            undo_stack: Arc::new(Mutex::new(Vec::new())),
            redo_stack: Arc::new(Mutex::new(Vec::new())),
            background_processes: Arc::new(Mutex::new(HashMap::new())),
            background_process_counter: Arc::new(AtomicU64::new(1)),
            job_persistence: Arc::new(tokio::sync::Mutex::new(None)),
            recent_calls: Arc::new(Mutex::new(VecDeque::with_capacity(12))),
            doom_loop_threshold: 3,
            permission_rules,
            file_queue: Arc::new(crate::file_mutation_queue::FileMutationQueue::new()),
            result_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
            result_cache_capacity: 64,
            schema_validator: crate::validation::SchemaValidator::with_policy(
                param_validation_policy,
            ),
            // R13-DEP-009：store 默认**纯内存**（不落盘）。
            //
            // 【为什么不默认落盘】落盘意味着写用户主目录，而 `ToolExecutor::new`
            // 被**测试**（143 处构造点）与**库使用者**共用。若默认落盘：
            // - 跑一次 `cargo test` 就会污染开发者真实的 store；
            // - 每个临时 executor 都会读写同一个全局文件，互相覆盖。
            // 落盘是**应用层**的决策，不该由库的构造函数替用户做。
            // 应用入口用 `enable_script_store_persistence()` 显式开启。
            script_store: Arc::new(crate::script::store::ScriptStore::new()),
        }
    }

    /// 克隆执行器但隔离所有可变共享状态
    ///
    /// Bug Critical 修复：批量任务（`execute_batch_tasks`）中原本使用 `clone()`
    /// 浅克隆 ToolExecutor，由于内部所有共享字段（undo_stack、redo_stack、
    /// background_processes、recent_calls、result_cache）都是 `Arc<Mutex<...>>`，
    /// 多个并发任务会污染彼此的撤销栈、Doom Loop 检测计数、后台进程表等。
    ///
    /// 此方法创建新的 ToolExecutor：
    /// - **保留共享的只读部分**：`registry`（工具注册表）、`permission_rules`（权限规则）
    /// - **复制 `mcp_clients` 的 Arc 句柄**：MCP 客户端本身是有状态的，应跨任务共享
    /// - **重置所有可变状态**：undo/redo 栈、background_processes、recent_calls、result_cache
    ///
    /// 调用方应在调用此方法后通过 `context_mut()` 修改 working_dir 等上下文字段。
    pub fn clone_isolated(&self) -> Self {
        Self {
            // 只读部分：直接克隆 Arc 句柄
            registry: Arc::clone(&self.registry),
            // 上下文：克隆结构体（ToolContext 内部 Arc 字段仍共享，但 working_dir 等字段独立）
            context: self.context.clone(),
            // MCP 客户端：跨任务共享（避免每个批量任务重建连接）
            mcp_clients: Arc::clone(&self.mcp_clients),
            // 终端会话跨任务共享（与 MCP 客户端同口径），否则子任务看不到主会话的 PTY
            terminals: Arc::clone(&self.terminals),
            // v1.0.419：写锁队列**必须共享**而非新建——它是互斥机制，
            // 复制一份就会让同一文件出现两把互不相干的锁，互斥直接失效。
            file_queue: Arc::clone(&self.file_queue),
            // 用户按需 MCP 中枢：同样跨任务共享
            lazy_user_mcp: Arc::clone(&self.lazy_user_mcp),
            // 可变状态：全部重置为空
            undo_stack: Arc::new(Mutex::new(Vec::new())),
            redo_stack: Arc::new(Mutex::new(Vec::new())),
            background_processes: Arc::new(Mutex::new(HashMap::new())),
            background_process_counter: Arc::new(AtomicU64::new(1)),
            // 隔离克隆不继承作业持久化：批量子任务不应写主会话的 jobs.json
            job_persistence: Arc::new(tokio::sync::Mutex::new(None)),
            recent_calls: Arc::new(Mutex::new(VecDeque::with_capacity(12))),
            doom_loop_threshold: self.doom_loop_threshold,
            // 权限规则：跨任务共享（/permissions 命令的修改应即时生效）
            permission_rules: Arc::clone(&self.permission_rules),
            // 结果缓存：每个任务独立，避免缓存污染
            result_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
            result_cache_capacity: self.result_cache_capacity,
            // 校验器：克隆共享同一份编译缓存（Arc），策略随原实例复制
            schema_validator: self.schema_validator.clone(),
            // script store：**共享而非重置**。
            //
            // 上面「可变状态全部重置」的理由是隔离批量任务间的干扰
            // （撤销栈互相污染、Doom Loop 计数串味）。store 不属于这一类：
            // 它是**脚本之间传数据的通道**，模型的意图就是「这次 script 写、
            // 下次 script 读」。若在批量任务里重置，store 就只在单个任务内有效，
            // 与工具描述承诺的「跨调用持久化」不符。
            script_store: Arc::clone(&self.script_store),
        }
    }

    /// 克隆执行器但使用全新的 cancellation_token，共享所有其他 Arc 状态。
    ///
    /// R20-BUG-001 修复：取消推理后无法再次推理。
    ///
    /// 根因：`CancellationToken` 一旦 cancel 无法恢复。`AgentLoop::new` 从 executor
    /// context 克隆 token（executor/ types.rs:1042），而 `state.executor` 是
    /// `Arc<ToolExecutor>` 跨推理复用。用户点"取消"后 token 永久 cancelled，
    /// 后续每次 `AgentLoop::new` 都克隆到已取消的 token，导致推理循环立即退出
    /// （agent/ `is_cancelled()` 为 true）且所有工具调用返回"被取消"
    /// （executor/ 入口检查）。
    ///
    /// 修复：每次推理前调用此方法，创建共享所有 Arc 状态（undo_stack、
    /// background_processes、permission_rules、result_cache 等）但含全新
    /// cancellation_token 的执行器。原 `state.executor` 的 token 从不被取消，
    /// 仅 agent 使用的临时 executor 的 token 被取消。
    pub fn clone_shared_with_fresh_token(&self) -> Self {
        let mut fresh_context = self.context.clone();
        fresh_context.cancellation_token = tokio_util::sync::CancellationToken::new();
        Self {
            registry: Arc::clone(&self.registry),
            context: fresh_context,
            mcp_clients: Arc::clone(&self.mcp_clients),
            terminals: Arc::clone(&self.terminals),
            lazy_user_mcp: Arc::clone(&self.lazy_user_mcp),
            // v1.0.419：同 clone_isolated —— 写锁队列必须共享而非新建，
            // 复制一份会让同一文件出现两把互不相干的锁，互斥失效。
            file_queue: Arc::clone(&self.file_queue),
            undo_stack: Arc::clone(&self.undo_stack),
            redo_stack: Arc::clone(&self.redo_stack),
            background_processes: Arc::clone(&self.background_processes),
            background_process_counter: Arc::clone(&self.background_process_counter),
            job_persistence: Arc::clone(&self.job_persistence),
            recent_calls: Arc::clone(&self.recent_calls),
            doom_loop_threshold: self.doom_loop_threshold,
            permission_rules: Arc::clone(&self.permission_rules),
            result_cache: Arc::clone(&self.result_cache),
            result_cache_capacity: self.result_cache_capacity,
            // 校验器：克隆共享编译缓存（跨推理复用，避免重复编译 schema），策略随原实例
            schema_validator: self.schema_validator.clone(),
            // script store：会话级数据，跨推理共享（否则每次推理都要重写一遍）
            script_store: Arc::clone(&self.script_store),
        }
    }

    /// 共享克隆但替换工作目录（审计 #6 配置热重载用）。
    ///
    /// 与 `clone()` 一样共享全部内部 `Arc` 状态（注册表、MCP 客户端、撤销栈、
    /// 后台进程表、权限规则、cancellation_token 等），只把 `working_dir`
    /// 换成新值——项目根热重载后工具解析相对路径必须基于新根。
    pub fn with_working_dir(&self, working_dir: String) -> Self {
        let mut cloned = self.clone();
        cloned.context.working_dir = working_dir;
        cloned
    }

    /// 检测 Doom Loop（相同工具+参数重复调用）
    ///
    /// 返回 `Some(重复次数)` 表示检测到 Doom Loop，应拒绝执行。
    ///
    /// 只统计【连续】的相同 (tool_name, args_hash)，而非窗口内任意相同调用：
    /// 若中间穿插了其它工具/不同参数（例如"构建→编辑→再构建"的迭代开发），
    /// 说明任务在推进，不应判定为死循环，避免把合法的迭代重试误拦截。
    ///
    /// 真正的 Doom Loop 是同一调用连续空转、无任何进展。单纯按次数判定会把
    /// 合法轮询（等构建/上传完成时反复读日志）误杀 —— 实测一次发布任务中
    /// `tasklist + Get-Content -Tail` 每 20 秒轮询一次，第 3 次被硬拒。
    /// 因此达到阈值时再检查两个「有进展」信号，命中任一即视为正常推进：
    /// 1. **输出变化**：最近两次相同调用的结果指纹不同（由
    ///    [`Self::record_doom_loop_result`] 在执行完成后回填）；
    /// 2. **主动间隔**：本次与上一次相同调用间隔 ≥ [`DOOM_LOOP_POLL_INTERVAL`]，
    ///    说明模型是在有节奏地等待外部任务，而不是紧张重试。
    ///
    /// 命中任一信号时清空连续串重新计数，避免长轮询后紧跟一次快速重试就被误判。
    ///
    /// 信号 3（v1.0.555）：**本次调用确实是在查询框架自己登记的后台进程状态**。
    /// `run_command(run_in_background)` / 超时转后台的回执引导模型用
    /// `job_output`（兜底 `read_file` 日志）查看进度并给出 PID，模型照做就是同参数
    /// 重复调用；但这类轮询往往 4~9 秒一次、日志短时间内没有新行，既够不到
    /// 10 秒「主动间隔」阈值也拿不到「输出变化」指纹，第 3 次必被硬拒——
    /// 引导与拦截自相矛盾（会话实证 session_202611060915358590001：bg-2.log
    /// 读 3 次被拒、发布进程 PID 34032 轮询连拒 6 次；session_202611061728143360000
    /// 同一形态又发生一次）。
    ///
    /// 【豁免必须收窄】只认「只读/状态查询工具 + 参数确实引用该后台进程的日志
    /// 路径或 PID」。19fcd263 初版用「存在任意后台进程」这一全局信号，会把整场
    /// 会话所有工具（含写入类、无关循环）一并豁免，真死循环可逃逸——独立审查
    /// 实证的回归。写入类工具一律不豁免。
    pub(super) async fn check_doom_loop(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<usize> {
        // 先刷新后台进程状态：`finished` 原本只在 check_background_process /
        // list_background_processes 被惰性刷新，而 `run_in_background:true` 路径
        // 没有 60s 看护，进程退出后可能长期停留在 false，造成永久豁免。
        // try_wait 是非阻塞的，放在这里每次执行工具顺带做一次即可。
        let active_backgrounds: Vec<(u64, Option<u32>)> = {
            let mut processes = self.background_processes.lock().await;
            for handle in processes.values_mut() {
                if handle.finished {
                    continue;
                }
                match handle.child.try_wait() {
                    Ok(Some(status)) => {
                        handle.finished = true;
                        handle.finished_at = Some(std::time::Instant::now());
                        handle.exit_code = status.code();
                    }
                    Ok(None) => {}
                    Err(_) => {
                        // 查询失败时保守视为已结束：宁可不再豁免，也不能永久关闭闸门
                        handle.finished = true;
                        handle.finished_at = Some(std::time::Instant::now());
                        handle.exit_code = None;
                    }
                }
            }
            processes
                .iter()
                .filter(|(_, h)| !h.finished)
                .map(|(id, h)| (*id, h.pid))
                .collect()
        };
        let background_poll_exempt = if active_backgrounds.is_empty() {
            false
        } else {
            let is_readonly = matches!(
                tool_name,
                "read_file" | "run_command" | "list_directory" | "search_files"
            );
            let args_text = args.to_string();
            is_readonly
                && active_backgrounds.iter().any(|(id, pid)| {
                    args_text.contains(&format!("bg-{id}.log"))
                        || pid.is_some_and(|p| {
                            args_text.contains(&format!("PID eq {p}"))
                                || args_text.contains(&format!("ps -p {p}"))
                                || args_text.contains(&format!("/PID {p}"))
                        })
                })
        };
        let hash = normalized_target_hash(tool_name, args, &self.context.working_dir);
        let mut calls = self.recent_calls.lock().await;
        // 统计最近【连续】相同 (tool_name, args_hash) 的次数（从队尾向前数）
        let mut streak = 0usize;
        let mut newest_fp = None;
        let mut prev_fp = None;
        let mut last_at = None;
        for call in calls.iter().rev() {
            if call.same_call(tool_name, hash) {
                match streak {
                    0 => {
                        newest_fp = call.result_fingerprint;
                        last_at = Some(call.at);
                    }
                    1 => prev_fp = call.result_fingerprint,
                    _ => {}
                }
                streak += 1;
            } else {
                break;
            }
        }

        // 信号 1：输出变化 = 工具确实产出了新信息（如日志又追加了几行）
        let output_progressed = matches!((newest_fp, prev_fp), (Some(a), Some(b)) if a != b);
        // 信号 2：间隔够长 = 主动轮询（如每 20 秒检查一次构建进程）
        let deliberate_poll = last_at
            .map(|t| t.elapsed() >= DOOM_LOOP_POLL_INTERVAL)
            .unwrap_or(false);
        let progressed = output_progressed || deliberate_poll || background_poll_exempt;

        // 有进展时把连续串清掉重新计数：长轮询后模型若突然快速重复同一调用，
        // 仍需累积到阈值才判定，而不是沿用此前轮询的计数立即拦截。
        if progressed {
            while calls
                .back()
                .map(|c| c.same_call(tool_name, hash))
                .unwrap_or(false)
            {
                calls.pop_back();
            }
            streak = 0;
        }

        // 记录本次调用（保留最近 12 条）
        calls.push_back(RecentCall {
            tool_name: tool_name.to_string(),
            args_hash: hash,
            at: std::time::Instant::now(),
            result_fingerprint: None,
        });
        if calls.len() > 12 {
            calls.pop_front();
        }
        // 本次也算一个：连续相同共有 streak+1 次
        if !progressed && streak + 1 >= self.doom_loop_threshold {
            Some(streak + 1)
        } else {
            None
        }
    }

    /// 执行完成后回填本次调用的结果指纹（供 Doom Loop 的「输出变化」判定）
    ///
    /// 只回填最近一条尚未记录结果的同参数调用；找不到对应记录（脚本批量、
    /// 用户已批准跳过检查、参数在入口被归一化改写等）时静默忽略。
    pub(super) async fn record_doom_loop_result(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        result: &ToolExecutionResult,
    ) {
        let tool_name = sanitize_tool_name(tool_name);
        let hash = normalized_target_hash(&tool_name, args, &self.context.working_dir);
        let mut calls = self.recent_calls.lock().await;
        if let Some(call) = calls
            .iter_mut()
            .rev()
            .find(|c| c.same_call(&tool_name, hash) && c.result_fingerprint.is_none())
        {
            call.result_fingerprint = Some(tool_result_fingerprint(result));
        }
    }

    /// 清空 Doom Loop 检测的历史记录
    ///
    /// 在 Agent 完成一轮推理后调用，避免跨轮次的误判。
    pub async fn clear_doom_loop_history(&self) {
        self.recent_calls.lock().await.clear();
    }

    /// 设置 Doom Loop 检测阈值
    pub fn set_doom_loop_threshold(&mut self, threshold: usize) {
        self.doom_loop_threshold = threshold.max(2);
    }

    /// 获取执行上下文
    pub fn context(&self) -> &ToolContext {
        &self.context
    }

    /// 获取执行上下文的可变引用
    pub fn context_mut(&mut self) -> &mut ToolContext {
        &mut self.context
    }

    /// v1.0.410：取出命令白名单热更句柄。
    ///
    /// GUI 设置页修改白名单后通过该句柄写入，命令鉴权即时生效，无需重启；
    /// 写入 `None` 可回退到启动时静态白名单。
    pub fn allowed_commands_override_handle(&self) -> Arc<std::sync::RwLock<Option<Vec<String>>>> {
        self.context.allowed_commands_override.clone()
    }

    /// 权限模式共享句柄（`strict` / `recommended` / `relaxed` / `full`）。
    ///
    /// CLI `/permissions mode` 运行时热切换用：写入后 executor 侧的
    /// 全权放行判断（`full`）即时生效；AgentLoop 侧的审批阈值仍以
    /// AgentLoopConfig 为准，需调用方同步重建引擎（CLI rebuild_agent_loop）。
    pub fn permission_mode_handle(&self) -> Arc<std::sync::RwLock<String>> {
        Arc::clone(&self.context.permission_mode)
    }

    /// 获取权限规则的共享句柄
    ///
    /// 返回 `Arc<RwLock<PermissionRules>>`，调用方可以通过 `write()` 运行时修改权限规则，
    /// 修改立即对所有使用此 executor 的工具调用生效。
    pub fn permission_rules_handle(&self) -> Arc<RwLock<PermissionRules>> {
        Arc::clone(&self.permission_rules)
    }

    /// 获取工具注册表
    pub fn registry(&self) -> &Arc<ToolRegistry> {
        &self.registry
    }

    /// 获取 `script` 工具的会话级 store
    ///
    /// 供 `script::host` 在脚本成功后提交写入。跨 Clone 共享（见字段注释）。
    pub fn script_store(&self) -> &Arc<crate::script::store::ScriptStore> {
        &self.script_store
    }

    /// 获取执行上下文（供 `script` 的流式接口做路径校验）
    ///
    /// v1.0.429：`tools.grep_lines` 需要与 `read_file` **完全相同**的路径校验，
    /// 否则等于给沙箱开了个绕过项目根与受保护文件的后门。
    /// 暴露的是**内部工具用的那一份**，保证口径一致。
    pub fn tool_context(&self) -> &ToolContext {
        &self.context
    }

    /// 启用 `script` store 的**跨进程持久化**（R13-DEP-009）
    ///
    /// 开启后 store 落盘到 `~/.sinocode/script_store/<项目指纹>.json`（按项目
    /// 隔离，见 `ScriptStore::with_project_persistence`），进程重启后仍可继续
    /// 「分批处理」这类跨轮次的用法。**同一项目内的会话级隔离尚未实现**。
    ///
    /// # 为什么必须显式调用
    ///
    /// 落盘 = 写用户主目录。`ToolExecutor::new` 有 100+ 处调用点
    /// （含全部单元测试），若默认开启，跑一次 `cargo test` 就会污染
    /// 开发者真实的 store，且多个临时 executor 会互相覆盖同一文件。
    /// **持久化是应用层的决策，不该由库的构造函数替用户做。**
    ///
    /// 应由应用入口（CLI / GUI 启动处）调用一次。
    ///
    /// 取不到 home 目录时内部降级为内存模式并打 `warn!`，不 panic。
    pub fn enable_script_store_persistence(&mut self) {
        self.script_store = Arc::new(crate::script::store::ScriptStore::with_project_persistence(
            &self.context.working_dir,
        ));
    }

    /// 设置 MCP 客户端列表
    ///
    /// 设置后，ToolExecutor 可以执行以 `mcp__` 开头的 MCP 工具。
    pub fn set_mcp_clients(&self, clients: crate::mcp::SharedMcpClients) {
        *self.mcp_clients.write().unwrap_or_else(|e| e.into_inner()) = Some(clients);
    }

    /// 获取 MCP 客户端列表的共享句柄
    ///
    /// 返回 `Arc<RwLock<Option<...>>>`，调用方可以通过 `read()` 获取客户端列表，
    /// 无论 ToolExecutor 的 Arc 引用计数多少都能正常工作。
    pub fn mcp_clients_handle(&self) -> Arc<RwLock<Option<crate::mcp::SharedMcpClients>>> {
        Arc::clone(&self.mcp_clients)
    }

    /// 持久终端会话表句柄（TUI `!@`/`!!@` 与 terminal_* 工具共用）。
    pub fn terminals(&self) -> &Arc<std::sync::Mutex<crate::terminal::TerminalRegistry>> {
        &self.terminals
    }

    /// 设置用户 MCP 按需连接中枢
    ///
    /// 设置后，执行 `mcp__{server}__{tool}` 时若共享列表中无对应连接且该服务器
    /// 由中枢受管，执行器会先触发冷启动，再走标准分发；空闲停用由中枢回收。
    pub fn set_lazy_user_mcp_hub(&self, hub: Arc<crate::lazy_user_mcp::LazyUserMcpHub>) {
        *self
            .lazy_user_mcp
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(hub);
    }

    /// 获取用户按需 MCP 中枢（未设置时 None，如 CLI/headless 路径）
    pub fn lazy_user_mcp_hub(&self) -> Option<Arc<crate::lazy_user_mcp::LazyUserMcpHub>> {
        self.lazy_user_mcp
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 工具参数里表示「目标文件路径」的键名
    ///
    /// `check_permission`（做拒绝判定）与 `path_grant_target`（给 UI 找可放行路径）
    /// 必须用同一份列表：两套列表一旦漂移，就会出现「审批框上给了路径授权按键，
    /// 但那个参数其实不是本次拒绝的原因」——用户按了却仍被拒。
    /// 提取一律经 [`Self::path_arg_values`]（含 core 的沙箱映射
    /// `build_operation_request`）：沙箱层若只认 `file_path` 一个键名，模型传
    /// `path` 别名的调用会以空目标溜过沙箱检查。`pub` 另供 coerce 的路径护栏复用。
    pub const PATH_ARG_KEYS: &'static [&'static str] =
        &["file_path", "path", "file", "source", "destination"];

    /// 取出参数里的**全部**路径目标，字符串与字符串数组两种形态都认
    ///
    /// 数组形态不是假想：MCP 工具的 schema 由远端服务器给，`path` 完全可能声明成
    /// `array`，本地校验放行后参数原样转发给远端。此前提取一律 `as_str()`，数组
    /// 直接落空——受保护文件、路径遍历、沙箱外三道门一起静默跳过。
    ///
    /// 判定层（`permission_rejection`）与「给 UI 找可放行路径」层
    /// （`path_grant_target`）必须共用本函数：形态口径一旦漂移，审批框就会给出
    /// 一个兑现不了的授权按键。
    pub fn path_arg_values(args: &serde_json::Value) -> Vec<&str> {
        let mut out = Vec::new();
        for key in Self::PATH_ARG_KEYS {
            match args.get(*key) {
                Some(serde_json::Value::String(s)) => out.push(s.as_str()),
                Some(serde_json::Value::Array(items)) => {
                    out.extend(items.iter().filter_map(|v| v.as_str()));
                }
                _ => {}
            }
        }
        out
    }

    /// 预检查工具是否会因权限被拒绝（不实际执行工具）
    ///
    /// 在 `step_decide` 阶段调用，用于在实际执行前检测权限问题，
    /// 从而可以弹出权限对话框让用户选择（拒绝/加入白名单/允许），
    /// 而不是直接将权限错误反馈给模型导致任务失败。
    ///
    /// # 返回
    /// - `None`: 工具可以执行（权限检查通过）
    /// - `Some(reason)`: 工具会被拒绝，`reason` 是拒绝原因
    pub fn check_permission(&self, tool_name: &str, args: &serde_json::Value) -> Option<String> {
        let rules = self
            .permission_rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let user_approved = self
            .context
            .runtime_overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(tool_name);
        self.permission_rejection(tool_name, args, &rules, user_approved)
    }

    /// `check_permission` 的实现体，权限规则表与用户授权态由调用方给定
    ///
    /// 拆出来只为一件事：让 `allow_rule_can_unblock` 与 `once_grant_can_unblock` 等
    /// 可用性谓词能在**同一条判定顺序**上试跑「授权之后」的结果——前者试
    /// 「allow 里多了这条工具名」，后者试「工具名已进运行时放行集」。另抄一份
    /// 顺序就会与真实门禁漂移，审批按键又会变成猜。
    pub(super) fn permission_rejection(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        rules: &crate::types::PermissionRules,
        user_approved: bool,
    ) -> Option<String> {
        // 用户已运行时授权的工具跳过审批对话框，但仍需通过安全检查
        // （is_dangerous_command、check_path_permission、check_config_protection）
        // 这是防止"授权一次后任意命令都通过"的关键安全边界
        let is_mcp_tool = tool_name.starts_with("mcp__");

        // 对 run_command 类工具，即使用户已授权也必须通过危险命令检查
        // 防止用户授权"运行命令"后被用于执行 rm -rf / 等危险命令。
        // 理由文案与执行层同源（dangerous_command_reason），预检与执行不各说各话。
        if tool_name == "run_command" || tool_name == "bash" || tool_name == "shell" {
            if let Some(command) = args.get("command").and_then(|v| v.as_str()) {
                if let Some(reason) = dangerous_command_reason_for_context(command, &self.context) {
                    return Some(reason);
                }
            }
        }

        // 路径安全检查（对带路径参数的文件操作工具）——即使用户已授权也必须通过
        // 覆盖所有常见路径参数名：file_path/path/file、source/destination（move_file 等）
        //
        // v1.0.670（参考 DSH dsh-fs-sandbox / dsh-tool-fs）：文件沙箱只约束写入，
        // 只读工具（read_file / list_directory / search_files）读取不受项目根围栏，
        // 也不因 `..` 触发审批；仅保留受保护文件（.env 等）底线。2026-12-19 13:15
        // 会话实证：推荐模式下 read_file `/tmp/ws_test.log` 被「路径超出项目范围」拦下
        // 并弹审批条（用户被迫点始终允许），根因就是读工具误用写入路径门。
        let read_only_path_tool = Self::is_read_only_path_tool(tool_name);
        for file_path in Self::path_arg_values(args) {
            let reason = if read_only_path_tool {
                self.check_read_path_permission(file_path)
            } else {
                self.check_path_permission(file_path)
            };
            if let Some(reason) = reason {
                return Some(reason);
            }
        }

        // deny 规则是绝对禁止：排在运行时授权短路**之前**（也排在全权模式之前）。
        // 此前 deny 在短路之后——deny 配置的工具被批准过一次（含 core 的
        // ApprovedAll）就不再被拦，"deny"名不副实；v1.0.505 收紧为显式配置的
        // 禁止高于一切授权（§9.10 登记的既有语义已按此翻转，测试同步钉住）。
        // MCP 工具不走规则门禁（与下方 ask 判定同一约定）。
        if !is_mcp_tool && rules.check(tool_name, args) == crate::types::PermissionDecision::Deny {
            return Some(format!(
                "工具 '{}' 被权限规则拒绝（deny 高于任何授权）",
                tool_name
            ));
        }

        // 用户已授权的工具跳过剩余的审批/Plan Mode/权限规则检查
        if user_approved {
            return None;
        }

        // 4.5 沙箱外绝对路径检查（v1.0.536 自 check_path_permission 迁入，
        // 移到授权短路**之后**）：非全权模式下**写类**工具（edit_file 等）的
        // 绝对路径必须在项目根内，但用户显式批准可以触达——「本次允许/本会话允许」
        // 把工具名写进 `runtime_overrides` 后再走本函数时已被上面的短路放行
        // （`resolve_path` 的已授权分支同样允许根外文件，两处语义对齐）。
        // v1.0.670（参考 DSH dsh-fs-sandbox / dsh-tool-fs）：文件沙箱只约束
        // mutation，只读工具（read_file / list_directory / search_files）读取
        // 不围项目根，因此这里跳过它们（`resolve_read_path` 执行期也不再因根外拒绝）。
        // 路径遍历与受保护文件两道底线不受影响（仍在短路之前的
        // `check_path_permission` 里）；allow 规则（[s] 始终允许）也解不开
        // 本项——持久规则不应在用户看不见的时候静默打开沙箱边界。
        let is_full_permission_mode = self
            .context
            .permission_mode
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_str()
            == "full";
        if !is_full_permission_mode && !read_only_path_tool {
            let working_dir = PathBuf::from(&self.context.working_dir);
            let normalized_working = strip_verbatim_prefix(&normalize_path(&working_dir));
            for file_path in Self::path_arg_values(args) {
                let path = Path::new(file_path);
                if path.is_absolute() {
                    let normalized_path = strip_verbatim_prefix(&normalize_path(path));
                    // 与 resolve_path 同口径（Windows 忽略大小写），否则小写盘符/
                    // 目录名差异会让真正可访问的路径被误判为沙箱外而反复弹审批框。
                    if !super::format_helpers::path_lexically_within(
                        &normalized_path,
                        &normalized_working,
                    ) {
                        return Some(format!(
                            "目标路径在项目根目录之外（沙箱外）: {}（项目根目录: {}）。\
                             请在权限对话框中选择「本次允许」或「加入白名单」后继续。",
                            file_path,
                            working_dir.display()
                        ));
                    }
                }
            }
        }

        // 1. Plan Mode 检查
        if *self
            .context
            .plan_mode
            .read()
            .unwrap_or_else(|e| e.into_inner())
        {
            if is_mcp_tool {
                return Some(format!(
                    "Plan Mode 下不允许执行 MCP 工具 '{}'（MCP 工具默认视为高风险）",
                    tool_name
                ));
            }
            if let Some(tool) = self.registry.get(tool_name) {
                if tool.risk_level > RiskLevel::Low {
                    return Some(format!(
                        "Plan Mode 下不允许执行 '{}'（风险等级: {:?}）",
                        tool_name, tool.risk_level
                    ));
                }
            }
        }

        // 2. 权限规则检查（非 MCP 工具）——ask 档
        // deny 已在函数开头（授权短路之前）判过，这里只剩 ask：
        // 全权模式下将 Ask 视为 Allow（用户已明确表达「我信任这个项目环境」）。
        let is_full_permission_mode = self
            .context
            .permission_mode
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_str()
            == "full";
        if !is_mcp_tool
            && rules.check(tool_name, args) == crate::types::PermissionDecision::Ask
            && !is_full_permission_mode
        {
            return Some(format!("工具 '{}' 需要审批（权限规则要求确认）", tool_name));
        }

        // 路径安全检查已在用户授权检查前统一完成（见函数开头），此处不再重复

        None
    }

    /// 判断 `relative_to_root` 是否命中受保护文件列表。
    ///
    /// v1.0.437：`permission_mode == "full"`（完全访问）时**直接放行**。
    ///
    /// 背景（用户实测痛点）：`.env` 在默认 `protected_files` 里，读它会被
    /// 「访问受保护文件被拒绝」拦掉。用户反馈「完全访问下不要限制对 .env 的访问，
    /// 不然会经常导致读取失败」——排查配置、核对环境变量是极常见的只读操作，
    /// 被拦后模型只能反复重试或瞎猜。
    ///
    /// 为什么只在 full 模式放开：`recommended` / `restricted` 下保留防护，
    /// 因为那里「不读 .env」本身就是安全策略的一部分。全权是用户已明确表达
    /// 「我信任这个项目环境」的授权，此时再拦只会制造摩擦。
    ///
    /// 注意：路径遍历（`..`）与绝对路径越界是**另一套**检查，不在此函数内，
    /// 全权模式下也不放开（见调用方注释）。
    pub(super) fn is_protected_file_hit(
        permission_mode_full: bool,
        protected_files: &[String],
        relative_to_root: &str,
    ) -> bool {
        if permission_mode_full {
            return false;
        }
        // Windows 文件系统大小写不敏感，且 Win32 会忽略组件末尾的 `.`/空格、
        // `::$DATA` 指向默认数据流；须按 sandbox 侧 windows_path_key 同口径归一化
        // 后再比较，否则 `.ENV` / `.Git/config` 变体可绕过受保护文件底线
        // （bug-audit-2026-12-20 D）。非 Windows 保持精确比较。
        #[cfg(windows)]
        let key = |s: &str| {
            s.strip_suffix(":$DATA")
                .unwrap_or(s)
                .trim_end_matches(['.', ' ', ':'])
                .to_ascii_lowercase()
        };
        #[cfg(not(windows))]
        let key = |s: &str| s.to_string();

        let rel = relative_to_root
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string();
        let rel_key = key(&rel);
        let components: Vec<String> = rel.split('/').filter(|c| !c.is_empty()).map(&key).collect();
        protected_files.iter().any(|protected| {
            let protected_normalized = protected.replace('\\', "/");
            let protected_trimmed = protected_normalized.trim_end_matches('/');
            if protected_trimmed.is_empty() {
                return false;
            }
            let protected_key = key(protected_trimmed);
            if rel_key == protected_key || rel_key.starts_with(&format!("{}/", protected_key)) {
                return true;
            }
            // 根外读取时 relative_to_root 会回落为完整绝对路径（strip_prefix_compat 失败）。
            // 仍需命中受保护文件底线：按路径组件/后缀匹配，口径同
            // sinocode-sandbox 的 `path_matches_protected`（文件名/组件精确或后缀）。
            if protected_trimmed.contains('/') {
                let protected_parts: Vec<String> = protected_trimmed
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .map(&key)
                    .collect();
                if protected_parts.is_empty() || protected_parts.len() > components.len() {
                    return false;
                }
                let start = components.len() - protected_parts.len();
                components[start..]
                    .iter()
                    .zip(protected_parts.iter())
                    .all(|(a, b)| a == b)
            } else {
                components.iter().any(|c| c == &protected_key)
            }
        })
    }

    /// 该工具是否属于「只读路径工具」：读取不受项目根围栏（DSH fs-sandbox 语义，
    /// 沙箱只约束 mutation）。写入/编辑（edit_file / delete_file / move_file 等）不在内。
    pub(super) fn is_read_only_path_tool(tool_name: &str) -> bool {
        matches!(
            crate::types::resolve_tool_name(tool_name),
            "read_file" | "list_directory" | "search_files"
        )
    }

    /// 只读路径工具的准入检查：只保留受保护文件底线（.env / .ssh 等）。
    ///
    /// 读取类工具不再因绝对路径在项目根外或 `..` 弹审批（DSH 无读围栏）；
    /// 与 `resolve_read_path` 执行期检查同一口径，避免预检弹窗而执行放行/反之。
    pub(super) fn check_read_path_permission(&self, file_path: &str) -> Option<String> {
        if self.protected_path_hit(file_path).is_some() {
            return Some(format!("访问受保护文件被拒绝: {}", file_path));
        }
        None
    }

    /// 检查文件路径是否会触发权限拒绝
    ///
    /// 模拟 `resolve_path` 的核心检查逻辑，但不实际解析路径。
    pub(super) fn check_path_permission(&self, file_path: &str) -> Option<String> {
        let path = Path::new(file_path);

        // v1.0.536：**沙箱外检查已移出本函数**——迁到 `permission_rejection` 的
        // 用户授权短路之后（见该函数 4.5 步）。原因：沙箱外拒绝排在授权短路之前
        // 会让 `grant_can_unblock` 永远为 false，各端审批界面亮不出「本次允许」，
        // 而本函数的拒绝文案却在承诺它——仓库外绝对路径读取无条件失败（TUI
        // 实测）。移到短路之后，用户显式批准即可触达（与 `resolve_path` 的
        // 已授权分支语义一致）；路径遍历与受保护文件两道底线仍在短路之前。

        // 路径遍历检查
        if path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Some(format!("路径遍历不允许: {}", file_path));
        }

        #[cfg(target_os = "windows")]
        {
            let path_str = path.to_string_lossy();
            if path_str.contains("..\\") || path_str.contains("\\..") {
                return Some(format!("路径遍历不允许: {}", file_path));
            }
        }

        // 受保护文件检查
        // v1.0.437：全权模式放行（见 is_protected_file_hit 注释）
        if self.protected_path_hit(file_path).is_some() {
            return Some(format!("访问受保护文件被拒绝: {}", file_path));
        }

        None
    }

    /// 「命中受保护文件」时返回该路径归一化后的绝对形式，否则返回 `None`
    ///
    /// 抽出来的原因是：**只有这一类拒绝能被路径白名单解开**。
    /// `is_path_allowlisted` 只在受保护文件判定里被查（沙箱边界与路径遍历两处
    /// 都不查白名单，见 `check_path_permission` 前两段），所以「按路径放行有没有用」
    /// 只能由这个函数回答。各前端（core AgentLoop、TUI、GUI）据此决定要不要给出
    /// 路径授权按键，不在 UI 侧另写一套字符串猜测。
    pub(super) fn protected_path_hit(&self, file_path: &str) -> Option<String> {
        let path = Path::new(file_path);
        let working_dir = PathBuf::from(&self.context.working_dir);
        let is_full_permission_mode = self
            .context
            .permission_mode
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_str()
            == "full";

        let full_path = normalize_path(&working_dir.join(path));
        let root_normalized = normalize_path(&working_dir);
        let relative_to_root =
            super::format_helpers::strip_prefix_compat(&full_path, &root_normalized)
                .unwrap_or_else(|| full_path.clone())
                .to_string_lossy()
                .replace('\\', "/");
        if Self::is_protected_file_hit(
            is_full_permission_mode,
            &self.context.protected_files,
            &relative_to_root,
        ) && !self
            .context
            .is_path_allowlisted(&full_path.to_string_lossy())
        {
            return Some(full_path.to_string_lossy().into_owned());
        }
        None
    }

    /// 执行工具
    ///
    /// # 参数
    /// - `tool_name`: 工具名称
    /// - `args`: 工具参数（JSON 格式）
    ///
    /// # 返回
    /// 工具执行结果
    ///
    /// # 流程
    /// 1. 查找工具定义
    /// 2. 检查权限（Plan Mode 下只允许只读操作）
    /// 3. 检查风险等级（高风险操作需要审批）
    /// 4. 执行工具
    /// 5. 返回结果
    ///
    /// 执行工具（薄壳，返回 boxed future）
    ///
    /// # R13-P3：必须 `Box::pin`（**因类型递归，与栈无关**）
    ///
    /// `script` 工具会回调本函数，构成**类型层面**的递归：
    /// `execute` → `match_tool_and_execute` → `inner` → `execute_script`
    /// → `executor.execute`。Rust 要求递归的 async fn 必须 boxing，
    /// 否则 future 类型大小无法确定，**编译不过**。
    ///
    /// ## 曾有一段错误的注释（已修正，勿回退）
    ///
    /// 本处原注释写「本函数体有 600+ 行、内联大量分支，若不 boxing，其 future
    /// 状态机会在 2MiB 栈上展开过深 —— 实测 STATUS_STACK_OVERFLOW」。
    ///
    /// **该归因是错的**，实测数据：
    /// - `execute_inner` 的 future 体积仅 **3,664 字节**（0.0035 MiB），
    ///   远不到 2MiB 栈的限制；
    /// - 真正的崩溃原因是 [`resolve_path`] 在 `working_dir` 退化为空时的
    ///   **无限递归**（见 R13-DEEP-004），与本函数是否 boxing 毫无关系。
    ///
    /// 所以：boxing **必须保留**（类型递归的硬性要求），但请勿再把它
    /// 当成栈溢出的修复手段——那个问题在别处。
    pub fn execute<'a>(
        &'a self,
        tool_name: &'a str,
        args: &'a serde_json::Value,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = ToolResult<ToolExecutionResult>> + Send + 'a>,
    > {
        Box::pin(async move {
            let outcome = self.execute_inner(tool_name, args).await;
            // 回填结果指纹供 Doom Loop 的「输出是否有变化」判定（同参数重复调用才会命中）。
            // 脚本批量调用不参与 Doom Loop（见 in_script_batch 豁免），也不回填，
            // 避免把脚本内的输出算到此前同名同参的模型调用头上。
            if let Ok(result) = &outcome {
                if !in_script_batch() {
                    self.record_doom_loop_result(tool_name, args, result).await;
                }
            }
            outcome
        })
    }

    /// 执行工具并**保留完整结果**供脚本读取（Pi 式双额度模型的宿主侧实现）
    ///
    /// # 为什么需要这个方法（v1.0.426核心修复）
    ///
    /// Pi 的 token 效率来自**双额度**：同一工具对**脚本**给大额度（bash 1MiB）、
    /// 对**模型**给小额度（50KB）。脚本在完整数据上做过滤/聚合，只有摘要进模型上下文。
    ///
    /// 本项目原先**没有**这层区分：脚本经 `tools.invoke` 走的是普通
    /// [`Self::execute`]，而不少工具在构造 `ToolExecutionResult` 时**已经**把
    /// `content` 按模型额度截断（`TRUNCATE_DEFAULT_MAX_BYTES` = 50KB / 2000 行）。
    ///
    /// 于是 `tools.result(i)` 拿到的与模型看到的**完全相同** ——
    /// 「在沙箱内过滤、只让摘要见模型」退化为「把已截断的数据换个格式再吐一遍」，
    /// **不产生任何 token 收益**。这是移植 Pi 思想时最本质的缺失。
    ///
    /// # 本方法如何补救
    ///
    /// 在 `SCRIPT_FULL_RESULT` 这个 task-local 作用域内执行工具。共享的截断
    /// 原语（`truncate_output_smart` / `_v2`）会读到该标记，把上限提升到
    /// `SCRIPT_VISIBLE_MAX_BYTES`（1MiB），于是脚本能看到远超模型的数据。
    ///
    /// 改动面因此极小：不需要触碰那 28 处调用点，也不需要事后反查任何存储。
    ///
    /// # 为什么不是在别的地方补救
    ///
    /// 曾尝试「事后补票」：给 `tool_result_store` 加内容指纹，再用**截断后**的
    /// 内容去反查完整版本。这条路是**死的** —— agent 层写进 store 的正是
    /// `ToolExecutionResult.content` 本身，按自己的指纹反查永远只能查到自己。
    /// 教训：瓶颈在**截断发生的位置**，而不在落盘环节，事后无法弥补。
    ///
    /// # 边界与诚实说明
    ///
    /// - 只放宽「脚本可见额度」，**模型可见额度不变**，因此不会削弱上下文膨胀防护。
    /// - 并非所有工具都会受益：凡不经 [`truncate_output_smart*`] 裁剪的工具，
    ///   各自的额度不受本标记影响（例如 `read_file` 用的是
    ///   `context.max_file_read_size`，默认 10MB，本就远高于模型额度）。
    pub fn execute_for_script<'a>(
        &'a self,
        tool_name: &'a str,
        args: &'a serde_json::Value,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = ToolResult<ToolExecutionResult>> + Send + 'a>,
    > {
        Box::pin(async move {
            // 标记「本调用服务于脚本」。该标记会沿途作用于共享的截断原语
            // （`truncate_output_smart*`），把它们的上限提升到
            // `SCRIPT_VISIBLE_MAX_BYTES`（1MiB），使脚本看到远多于模型的数据。
            //
            // 安全性：这条路径的结果只进入沙箱变量，**不写入消息历史**，
            // 因此放宽额度不会造成上下文膨胀——脚本必须自己把结果压缩成
            // 摘要返回，那才是模型实际看到的部分。这正是 Pi 式双额度模型：
            // 「脚本看得全，模型只看摘要」。
            SCRIPT_FULL_RESULT
                .scope(true, self.execute_inner(tool_name, args))
                .await
        })
    }

    pub(super) async fn execute_inner(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        let start = Instant::now();

        // v1.0.410：旧"文件内搜索"工具名（search_in_file/grep 等）在 v1.0.405
        // 工具精简时被 resolve_tool_name 统一改写到 search_files，但它们的
        // `pattern`/`query` 语义是"内容正则"而非文件名 glob；改名后会被
        // search_files 的文件名分支误当 glob（R22 回归：test_search_in_file_
        // pattern_query_alias）。这里在改名之前把关键词平移到 content，
        // file_path/path 仍由内容分支解析为搜索目标（文件或目录）。
        let legacy_search_args: Option<serde_json::Value> = if matches!(
            tool_name,
            "search_in_file"
                | "search_in_files"
                | "grep_search"
                | "file_grep"
                | "grep"
                | "Grep"
                | "search_content"
        ) && args.is_object()
            && args.get("content").is_none()
            && args.get("grep").is_none()
            && args.get("search_content").is_none()
        {
            let keyword = args
                .get("pattern")
                .or_else(|| args.get("query"))
                .or_else(|| args.get("search"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            keyword.map(|kw| {
                let mut rewritten = args.clone();
                if let Some(obj) = rewritten.as_object_mut() {
                    obj.insert(
                        "content".to_string(),
                        serde_json::Value::String(kw.to_string()),
                    );
                }
                rewritten
            })
        } else {
            None
        };
        let args: &serde_json::Value = match &legacy_search_args {
            Some(rewritten) => rewritten,
            None => args,
        };

        // v1.0.368: LLM 输出污染清洗——去掉工具名里混进的 HTML 标签残片、引号、控制字符等垃圾。
        // 实测会话：tool_call.name = "git add -A\n</parameter" → registry 找不到 → 返回 ToolNotFound → 模型循环重试。
        // 现在 execute() 入口统一清洗，所有工具自动获得鲁棒的名字归一化能力。
        let sanitized = sanitize_tool_name(tool_name);
        let tool_name: &str = sanitized.as_str();

        // 工具参数归一统一入口：必须在步骤 3.6 的 schema 校验【之前】生效，
        // 否则 `{"content": ...}` 会先被 `required: ["todos"]` 拦下，归一
        // 永远捞不到执行机会。Core 的前置参数闸门也调用同一函数，避免两边
        // 别名规则漂移（session_202611292108397500000 实测）。
        let normalized_args = normalize_tool_args(tool_name, args);
        let args: &serde_json::Value = match &normalized_args {
            Some(v) => v,
            None => args,
        };

        let tool_def = self.registry.get(tool_name);

        // 参数类型强制转换（对标 Pi `schema/src/coerce.ts`）：模型把数字/布尔写成
        // 字符串、把数组写成单值、给可选字段塞 null 时按 schema 确定性还原，省一轮
        // 「校验失败 → 模型重发」。与上面几处归一同口径：必须在 schema 校验与权限
        // 判定【之前】生效，否则 required/type 会先把调用拦下。
        let coerced_args: Option<serde_json::Value> = tool_def
            .as_ref()
            .and_then(|tool| crate::validation::coerce_args(&tool.parameters, args));
        let args: &serde_json::Value = match &coerced_args {
            Some(v) => v,
            None => args,
        };

        // 在调用任何工具前检查 cancellation_token
        // 避免每个工具重复实现入口检查。取消语义：返回 Ok(failure) 而非 Err，
        // 让 Agent 层能继续处理（与现有 run_command/run_python 等入口检查保持一致）
        if self.context.cancellation_token.is_cancelled() {
            return Ok(ToolExecutionResult::failure(
                tool_name,
                "工具被用户取消（未执行）",
            ));
        }

        // 设置当前正在执行的工具名（供 resolve_path 等内部函数检查授权）
        // RAII 守卫：本函数内所有出口（return / ? / panic）都会把槽位还原为
        // 进入前的值并减在飞计数（见 `CurrentToolGuard` 注释）。旧实现裸写不
        // 还原，槽位粘滞导致未授权路径误走宽松分支、并行批次互相污染。
        let _guard = CurrentToolGuard::enter(&self.context, tool_name);

        // 0.5. 运行时用户授权检查：用户在权限对话框中选择"允许"或"加入白名单"后，
        // 该工具名被加入 runtime_overrides 集合，跳过 Plan Mode、权限规则等检查
        let is_user_approved = self
            .context
            .runtime_overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(tool_name);

        // 0. Doom Loop 检测
        // 当相同工具以相同参数重复调用达到阈值时，拒绝执行，防止死循环
        // 注意：此检查在 runtime_overrides 之后，用户已批准的工具跳过 doom_loop 检查
        // （避免 Agent 层 doom_loop 批准后 Executor 层再次拒绝导致无限权限对话框循环）
        //
        // R13-DEP-007：script 工具的批量调用**豁免**本检查。
        // 见 [`in_script_batch`] 的完整论证。一句话：Doom Loop 防的是
        // 「Agent 无进展空转」，而脚本内的重复调用是**模型显式编排的**，
        // 二者语义相反。
        if !is_user_approved && !in_script_batch() {
            if let Some(count) = self.check_doom_loop(tool_name, args).await {
                warn!(
                    "Doom Loop 检测触发：工具 '{}' 以相同参数重复调用 {} 次，拒绝执行",
                    tool_name, count
                );
                return Err(ToolError::PermissionDenied(format!(
                    "检测到 Doom Loop：工具 '{}' 以相同参数重复调用 {} 次。\
                         请尝试不同的方法或检查上次工具返回的结果，避免重复相同操作。",
                    tool_name, count
                )));
            }
        }

        // 1. 查找工具（MCP 工具不在 registry 中，但 mcp__ 前缀的工具名需要特殊处理）
        let is_mcp_tool = tool_name.starts_with("mcp__");

        // 1.5. v1.0.388：MCP 参数容错——剥离模型臆造的、schema 未声明的顶层字段
        // （实测模型给 browser_navigate 加 intent 字段，被 Playwright 的
        // additionalProperties:false 拒绝）。清洗后的 args 同时用于下方本地
        // schema 预检和发往 MCP 服务器的实际调用，两处都不会再见到额外字段。
        let mcp_clean_args: Option<serde_json::Value> = if is_mcp_tool {
            self.registry
                .get(tool_name)
                .and_then(|tool| strip_mcp_undeclared_args(args, &tool.parameters))
        } else {
            None
        };
        // 原生工具也容忍描述性参数（intent/reason/...），只在 schema 校验前剥离，
        // 不影响真实拼写错误。MCP 已由上面的 strip_mcp_undeclared_args 全量处理。
        let descriptive_clean_args = if !is_mcp_tool {
            self.registry
                .get(tool_name)
                .and_then(|tool| strip_undeclared_descriptive_args(args, &tool.parameters))
        } else {
            None
        };
        let args: &serde_json::Value = match (&descriptive_clean_args, &mcp_clean_args) {
            (Some(clean), _) => clean,
            (None, Some(clean)) => clean,
            (None, None) => args,
        };

        // 2. Plan Mode 检查：对所有工具生效（包括 MCP 工具）
        // 用户已运行时授权的工具跳过此检查
        if !is_user_approved
            && *self
                .context
                .plan_mode
                .read()
                .unwrap_or_else(|e| e.into_inner())
        {
            // MCP 工具默认视为高风险（可能产生副作用）
            if is_mcp_tool {
                return Err(ToolError::PermissionDenied(format!(
                    "Plan Mode 下不允许执行 MCP 工具 '{}'（MCP 工具默认视为高风险）",
                    tool_name
                )));
            }
            // 非 MCP 工具：检查风险等级
            let tool = self.registry.get(tool_name);
            if let Some(tool) = tool {
                if tool.risk_level > RiskLevel::Low {
                    return Err(ToolError::PermissionDenied(format!(
                        "Plan Mode 下不允许执行 '{}'（风险等级: {:?}）",
                        tool_name, tool.risk_level
                    )));
                }
            }
        }

        // 2.5. 工具发现工具：list_available_tools / list_mcp_servers / search_tools
        // 这些工具需要访问 ToolRegistry / mcp_clients，且作为"元工具"应始终可用，
        // 即使未在注册表中注册也能工作（便于在空注册表场景下发现可用工具）。
        // 因此在风险等级检查之前特殊处理，跳过后续的注册表查找和审批流程。
        if tool_name == "list_available_tools" {
            let result = self.execute_list_available_tools(args).await?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }
        if tool_name == "list_mcp_servers" {
            let result = self.execute_list_mcp_servers().await?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }
        // MCP 资源：客户端 API 已有，这里把模型工具接到同一个 mcp_clients 上。
        if tool_name == "list_mcp_resources" {
            let result = self.execute_list_mcp_resources(args).await?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }
        if tool_name == "list_mcp_resource_templates" {
            let result = self.execute_list_mcp_resource_templates(args).await?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }
        if tool_name == "read_mcp_resource" {
            let result = self.execute_read_mcp_resource(args).await?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }
        // 持久终端：需要 executor 持有的 PTY 会话表，元工具直通。
        if matches!(
            tool_name,
            "terminal_open"
                | "terminal_send"
                | "terminal_read"
                | "terminal_close"
                | "terminal_list"
                | "terminal_signal"
        ) {
            let result = self.execute_terminal_tool(tool_name, args).await?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }
        // v1.0.477 方案 A：MCP 工具按需加载的检索/展开元工具。
        // MCP 工具默认停在服务器目录（schema 不占每轮 token），模型需要
        // 外部能力时先调本工具检索并展开对应服务器，之后直接按名调用。
        if tool_name == "search_tools" {
            let result = self.execute_search_tools(args)?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }

        // v1.0.440：首次装载的延迟工具，其使用指南随本次结果一并交给模型
        // （声明在块外，供末尾 Ok(result) 处使用）
        let mut deferred_hint = String::new();

        // 3. 风险等级检查（对所有工具生效）
        if !is_mcp_tool {
            // v1.0.440：延迟工具自动装载。
            //
            // 延迟工具停在 registry 的延迟池里，不进模型可见清单（schema 不占
            // 每轮输入 token），只有在系统提示词的 `<deferred_tools>` 索引里
            // 露一个名字 + 一句话用途。模型按名字直接调用时，这里把它从延迟池
            // 装载进活跃表，**当场继续执行** —— 不额外多花一轮往返。
            //
            // 装载会推进 registry 的 deferred_generation，agent 侧下一轮据此
            // 同步工具清单并解锁快照（接受一次有意识的 prompt-cache miss，
            // 与 MCP 工具晚注册同一套处理）。之后该工具照常带完整 schema。
            let loaded_deferred = if self.registry.is_deferred(tool_name) {
                self.registry.take_deferred(tool_name)
            } else {
                None
            };

            // 存在性检查：未注册的名字在这里就报错并给出候选名（值本身已由
            // `permission_decision` 自行取用，此处不再绑定）
            self.registry
                    .get(tool_name)
                    .ok_or_else(|| {
                        // v1.0.440：模型若调了一个**确实存在过**但当前不在任何池里
                        // 的名字，把可装载的延迟工具也列进建议里，避免它反复重试。
                        let mut candidates = self.registry.names();
                        candidates.extend(
                            self.registry.deferred_catalog().into_iter().map(|(n, _)| n),
                        );
                        // v1.0.477：按需目录里的 MCP 工具名也进候选（盲调可自动展开）
                        candidates.extend(self.registry.mcp_catalog_tool_names());
                        let suggestion = format_tool_suggestion(tool_name, &candidates);
                        // R2.4-FIX：未找到工具时除了纠错建议，还明确告知"工具不存在，
                        // 请使用工具清单中的名称"，避免模型把失败误解为参数问题而反复重试
                        // 同一臆造名（实测会话：create_file 连续被调用）。
                        ToolError::ToolNotFound(format!(
                            "工具不存在: {}{}。请只使用工具清单中提供的工具名（详见工具定义），不要臆造或推测工具名。",
                            tool_name, suggestion
                        ))
                    })?;

            // 首次装载的延迟工具：把它的使用指南随本次结果一并交给模型。
            // 指南原本在 Tier1（每轮都在），延迟后不在了；装载这一刻补上，
            // 模型下一次调用就有完整说明，不会因为没见过规则而反复写错
            // （典型：script 必须 sink.text(...) 输出）。
            deferred_hint = loaded_deferred
                .as_ref()
                .map(Self::format_deferred_load_notice)
                .unwrap_or_default();

            // 3.1 权限规则检查（对标 allow/deny/ask 系统）
            // 判定本体在 `approval.rs::permission_decision`——各前端预检时调同一个
            // 函数，避免「界面以为不用问、执行器却要审批」这类两套规则分叉。
            match self.permission_decision(tool_name, args) {
                crate::types::PermissionDecision::Deny => {
                    return Err(ToolError::PermissionDenied(format!(
                        "工具 '{}' 被权限规则拒绝",
                        tool_name
                    )));
                }
                crate::types::PermissionDecision::Ask => {
                    // 有审批界面的宿主（GUI/REPL/TUI 主循环）都会在 execute 之前
                    // 弹审批，走不到这里；能拿到这个错误的只有**没有审批通道**的
                    // 上下文：脚本内嵌套调用、并行子代理、后台执行路径。文案必须
                    // 告诉模型「别重试」，否则会拿同一个错误反复撞墙（v1.0.533 实测）。
                    let context_hint = if super::script_result_mode() {
                        "脚本内的嵌套调用不经审批条，无法在此获得用户确认"
                    } else {
                        "当前上下文没有审批界面（子代理/后台路径）"
                    };
                    return Err(ToolError::RequiresApproval(format!(
                        "工具 '{}' 需要用户审批才能执行，而{}。\
                         请勿重复同一调用：请在主对话中直接发起该工具（会弹出审批条），或改用无需审批的方式完成任务。",
                        tool_name, context_hint
                    )));
                }
                // Allow：可继续执行（Default 已在 permission_decision 内折算掉）
                _ => {}
            }
        }

        // 3.6. JSON Schema 参数验证
        // v1.0.343：MCP 工具也做本地 schema 预检——registry 中 MCP 工具（register_mcp_tool
        // 用 with_parameters(input_schema) 注册）携带 JSON Schema，把缺参/类型错误（如
        // hash_edit 缺 hash、apply_patch 缺 type、write_file 缺 content）提前在本地拦截，
        // 省一次无效 MCP 往返并让模型拿到精确的错误位置信息。
        // JSONSchema 编译结果按工具缓存，避免每次调用重新编译。
        if let Some(tool) = &tool_def {
            let validation_result =
                self.schema_validator
                    .validate_params(tool_name, &tool.parameters, args);
            if let Some(base_msgs) =
                crate::validation::SchemaValidator::format_errors(tool_name, &validation_result)
            {
                // v1.0.457：裸 schema 文案不足以让模型改对，补一段该工具的
                // canonical 形态示例（未提供示例的工具维持原行为）。
                let error_msgs = match arg_shape_hint(tool_name) {
                    Some(hint) => format!("{}\n{}", base_msgs, hint),
                    None => base_msgs,
                };
                if is_mcp_tool {
                    // MCP 工具：可恢复参数错误，让模型修正后重试（不带 checkpoint/undo 副作用）
                    return Err(ToolError::InvalidArguments {
                            tool: tool_name.to_string(),
                            message: format!(
                                "MCP 工具 '{}' 参数校验失败:\n{}\n请按工具的 JSON Schema 修正参数后重试。",
                                tool_name,
                                error_msgs
                            ),
                        });
                }
                return Ok(ToolExecutionResult::failure(
                    tool_name,
                    format!("参数验证失败:\n{}", error_msgs),
                ));
            }
        }

        // 3.7. 计算工具超时（优先使用 ToolContext 的覆盖，其次工具默认超时，最后 120 秒）
        // run_command 前台执行已由内部"空闲超时→自动转后台"机制管理（默认连续 28800 秒
        // 无输出才判定卡死并转后台），外层这里仅保留一个巨大的纯安全网（24h），避免
        // 120s 的绝对死线把仍在正常产出的长耗时命令（打包/编译/装环境）硬杀。用户仍可通过
        // tool_timeouts["run_command"] 显式覆盖。
        let timeout_secs = if tool_name == "run_command" {
            self.context
                .tool_timeouts
                .get(tool_name)
                .copied()
                .unwrap_or(86400)
        } else {
            self.context
                .tool_timeouts
                .get(tool_name)
                .copied()
                .or_else(|| tool_def.as_ref().map(|t| t.default_timeout_secs))
                .unwrap_or(120)
        };
        let tool_timeout = Duration::from_secs(timeout_secs);

        // 3.8. 只读工具结果缓存检查（工具结果缓存）
        // 对可缓存的只读幂等工具，按参数哈希查找缓存命中。
        // 仅缓存 builtin 只读服务器（builtin_memory/builtin_sqlite/builtin_github）的工具：
        // 自定义 stdio/HTTP MCP 服务器（Playwright、数据库等）有外部副作用，绝不缓存。
        let mcp_server = if is_mcp_tool {
            // mcp__{server}__{tool} → 取 server 段（tool 段本身可能含下划线，故从第 3 段起取）
            tool_name.strip_prefix("mcp__").and_then(|rest| {
                let parts: Vec<&str> = rest.splitn(2, "__").collect();
                parts.first().copied()
            })
        } else {
            None
        };
        let is_mcp_readonly_cacheable = mcp_server
            .is_some_and(|s| matches!(s, "builtin_memory" | "builtin_sqlite" | "builtin_github"));
        if (!is_mcp_tool && Self::is_cacheable_read_only(tool_name)) || is_mcp_readonly_cacheable {
            // 键算不出来（路径解析/mtime 失败）时 `None` → 跳过缓存，
            // 宁可少命中也不返回陈旧内容
            if let Some(cache_key) = Self::compute_cache_key(tool_name, args, &self.context) {
                if let Ok(mut cache) = self.result_cache.lock() {
                    // 访问序号取「当前最大值 + 1」，而不是墙钟毫秒：同一毫秒内的
                    // 连续访问会产生并列，淘汰时退化为 HashMap 迭代顺序（Linux 上
                    // 64 次快速读取可落在 1ms 内 → LRU 用例随机失败）。
                    let next_tick = cache
                        .values()
                        .map(|v| v.last_accessed)
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1);
                    if let Some(cached) = cache.get_mut(&cache_key) {
                        if cached.result.success {
                            // M3 修复：更新访问序号，实现真正的 LRU
                            cached.last_accessed = next_tick;
                            tracing::debug!("工具 '{}' 缓存命中", tool_name);
                            self.registry.record_usage(tool_name);
                            return Ok(cached.result.clone().with_duration(0));
                        }
                    }
                }
            }
        }

        // 4. 写操作前自动创建检查点（对所有写操作生效）
        //
        // 【v1.0.430 修正】原先是 `if is_mcp_tool || is_write_operation(...)`，
        // 于是**任何** MCP 工具（含只读的 builtin_memory / builtin_sqlite /
        // builtin_github）执行前都会 `clear_result_cache()` —— 清掉整个缓存。
        //
        // 后果：模型每次调一次只读 memory 工具，之前所有 `read_file` /
        // `search_files` 的缓存条目全部作废。缓存命中率被显著拉低，
        // 而这些 MCP 工具**根本没有文件副作用**。
        //
        // 改为：只对**确实有副作用**的 MCP 工具清缓存。
        // builtin_* 三个是只读服务器（其结果在下面也走可缓存路径），
        // 不清；其余自定义 stdio/HTTP MCP 可能有外部副作用，保持清。
        let mcp_has_side_effects = is_mcp_tool && !is_mcp_readonly_cacheable;
        // r3：写操作的两段式撤销捕获——执行前只读「操作前快照」，
        // 成功后（见函数尾部）才入栈并清空 redo 历史。
        let mut pending_undo: Option<UndoAction> = None;
        if mcp_has_side_effects || Self::is_write_operation(tool_name) {
            // 写操作前清空结果缓存，确保后续读取获取最新文件内容
            self.clear_result_cache();
            // clone Arc 后立即释放 RwLockReadGuard，避免 guard 跨 await 持有（非 Send）
            let callback = {
                let guard = self
                    .context
                    .checkpoint_callback
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                guard.clone()
            };
            if let Some(ref callback) = callback {
                let affected_files = if is_mcp_tool {
                    // MCP 工具可能影响任何文件，无法确定具体文件
                    Vec::new()
                } else {
                    Self::extract_affected_files(tool_name, args)
                };
                let description = format!("自动检查点: {} 执行前", tool_name);
                callback
                    .create_checkpoint_before_write(&description, affected_files)
                    .await;
            }

            // 4.5. 捕获撤销操作（仅对非 MCP 的写操作生效）
            // 只读快照不入栈：旧实现在执行前就压栈并清空 redo 栈，写操作失败会
            // 留下「什么都没发生」的幻影条目，并毁掉合法的 redo 历史（2026-12-15 r3）。
            if !is_mcp_tool {
                pending_undo = self.prepare_undo_action(tool_name, args).await;
            }
        }

        // 5. MCP 工具走 MCP 执行路径
        if is_mcp_tool {
            let result = self.execute_mcp_tool(tool_name, args).await?;
            let duration = start.elapsed().as_millis() as u64;
            self.registry.record_usage(tool_name);
            return Ok(result.with_duration(duration));
        }

        // 6. 非 MCP 工具：查找工具定义并执行
        let tool = self.registry.get(tool_name).ok_or_else(|| {
            let mut candidates = self.registry.names();
            candidates.extend(self.registry.mcp_catalog_tool_names());
            let suggestion = format_tool_suggestion(tool_name, &candidates);
            ToolError::ToolNotFound(format!("{}{}", tool_name, suggestion))
        })?;

        // R13-F7: 不在 debug 日志记录完整参数（可能含敏感信息如文件内容/token）
        tracing::debug!("执行工具: {}", tool_name);

        // 6.4. 进程内扩展工具（§7.8 M1）：handler 槽命中即进程内调用，
        // 不进子进程模板路径。权限门禁与超时语义与子进程路径一致——
        // 门禁在上面已经跑过（读 Tool 定义），这里只补超时包裹。
        if let Some(handler) = self.registry.handler_for(tool_name) {
            let tool_name_owned = tool_name.to_string();
            let args_owned = args.clone();
            let context = self.context.clone();
            let timeout_result = tokio::time::timeout(tool_timeout, async move {
                handler
                    .execute(&tool_name_owned, &args_owned, &context)
                    .await
            })
            .await;

            let result = match timeout_result {
                Ok(exec_result) => exec_result?,
                Err(_) => {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        format!(
                            "扩展工具 '{}' 执行超时（{}秒）。请检查扩展实现是否阻塞，\
                             或调大该工具的 default_timeout_secs。",
                            tool_name, timeout_secs
                        ),
                    ));
                }
            };

            let duration = start.elapsed().as_millis() as u64;
            let result = result.with_duration(duration);
            self.registry.record_usage(tool_name);
            tracing::debug!("扩展工具执行完成: {} (耗时: {}ms)", tool_name, duration);
            return Ok(result);
        }

        // 6.5. 自定义工具走自定义命令执行路径
        //
        // v1.0.434：判据补上 `custom_command.is_some()`。
        // 仅凭 `Custom(_)` 分类就分流是**危险**的 —— `script` 曾注册成
        // `ToolCategory::Custom("script")`，于是每次调用都落进本分支、
        // 取不到 command、0ms 秒失败「未配置 command」（22:58:50 现场），
        // 自引入起从未真正执行过。
        //
        // 为什么加上这个条件不会误伤真正的自定义工具：配置里的自定义工具
        // 一律经 `register_custom_tools` 注册并 `with_custom_command(..)`，
        // `custom_command` 恒为 `Some`（空串由 execute_custom_tool 单独报错）。
        // 因此「Custom 分类 + 没有 command」**只可能是**内置工具被误标，
        // 必须放行给下面的内置分发，而不是死在这里。
        if matches!(tool.category, ToolCategory::Custom(_)) && tool.custom_command.is_some() {
            let tool_name_owned = tool_name.to_string();
            let args_owned = args.clone();
            let tool_def = tool.clone();
            let context = self.context.clone();
            let timeout_result = tokio::time::timeout(tool_timeout, async move {
                Self::execute_custom_tool(&tool_name_owned, &args_owned, &tool_def, &context).await
            })
            .await;

            let result = match timeout_result {
                Ok(exec_result) => exec_result?,
                Err(_) => {
                    return Ok(ToolExecutionResult::failure(
                            tool_name,
                            format!(
                                "工具 '{}' 执行超时（{}秒），进程已终止。\
                                 \n常见原因：1) 长时间下载/编译/安装（pip install 编译 wheel、cargo build、\
                                 npm install 等）；2) 命令卡住等待交互输入或网络/端口不可用；3) 任务本身耗时长。\
                                 \n建议（按需选择，不要原样重试）：若确为长耗时任务，请改用 run_in_background=true \
                                 转后台执行，或显式增大 timeout_ms / timeout_secs；否则先排查命令是否在等待输入，\
                                 或拆分命令为更小的可重试步骤。",
                                tool_name, timeout_secs
                            ),
                        )
                        .with_duration(timeout_secs * 1000));
                }
            };

            let duration = start.elapsed().as_millis() as u64;
            let result = result.with_duration(duration);
            self.registry.record_usage(tool_name);
            tracing::debug!("自定义工具执行完成: {} (耗时: {}ms)", tool_name, duration);
            return Ok(result);
        }

        // 6.5-bis v1.0.434：「Custom 分类但没有 command」= 内置工具被误标分类。
        // 这里**不能**报错（否则就是 22:58:50 那次 `script` 永久失效的复现），
        // 只能留下诊断线索后继续走下面的内置分发。
        if matches!(tool.category, ToolCategory::Custom(_)) && tool.custom_command.is_none() {
            tracing::warn!(
                "工具 '{}' 注册为 Custom 分类但没有 custom_command，疑似内置工具的分类被填错；\
                     已放行给内置分发，请修正注册处的 ToolCategory",
                tool_name
            );
        }

        // 6.5. 后台命令执行拦截：run_command 的 run_in_background 参数
        if tool_name == "run_command" {
            if let Some(true) = args.get("run_in_background").and_then(|v| v.as_bool()) {
                // 后台执行模式
                let command = match get_string_arg(args, "command") {
                    Ok(cmd) => cmd,
                    Err(_) => {
                        return Ok(ToolExecutionResult::failure(
                            "run_command",
                            "缺少必需参数 command",
                        ));
                    }
                };

                // 检查危险命令（破坏性命令硬拦截，绝不弹窗）
                if let Some(reason) = dangerous_command_reason_for_context(command, &self.context) {
                    return Ok(ToolExecutionResult::failure("run_command", reason));
                }

                // 白名单门（与前台路径一致）：未放行则走用户审批，绝不硬失败
                if let Err(reason) = is_command_allowed(&self.context, command) {
                    return Err(ToolError::RequiresApproval(reason));
                }

                // 2027-01-02 审计：OS 沙箱启用时后台路径直接 spawn shell，
                // 不经过 execute_in_sandbox → 绕过隔离。显式拒绝并给可行动提示。
                if let Some(cfg) = &self.context.os_sandbox_config {
                    if cfg.enabled {
                        return Ok(ToolExecutionResult::failure(
                            "run_command",
                            "OS 沙箱启用时暂不支持 run_in_background（后台进程无法套用沙箱隔离）。\
                             请去掉 run_in_background 以前台方式执行，或关闭 os_sandbox 后重试。",
                        ));
                    }
                }

                let cwd = match get_optional_string_arg(args, "cwd") {
                    Some(p) => match resolve_path(p, &self.context) {
                        Ok(path) => path,
                        Err(e) => return Err(e),
                    },
                    None => PathBuf::from(&self.context.working_dir),
                };

                match self.spawn_background_process(command, &cwd).await {
                    Ok(launch) => {
                        let duration = start.elapsed().as_millis() as u64;
                        self.registry.record_usage(tool_name);
                        let msg = format_background_launch(&launch, command, &cwd);
                        let mut result = ToolExecutionResult::success("run_command", msg)
                            .with_duration(duration);
                        // 与「空闲超时自动转后台」路径同口径：带 id 才能由
                        // maybe_spawn_background_watch 起 60s 看护，及时刷新
                        // handle.finished，避免 Doom Loop 的后台轮询豁免永久残留。
                        result.background_id = Some(launch.id);
                        return Ok(result);
                    }
                    Err(e) => {
                        return Ok(ToolExecutionResult::failure(
                            "run_command",
                            format!("启动后台命令失败: {}", e),
                        ));
                    }
                }
            }
        }

        // 6.5b. 超时转后台执行：run_command 的 timeout_to_background 参数
        // 当命令超时后不终止进程，而是将其保留为后台进程，返回后台进程 ID。
        // 用户/模型可通过 job_list / job_output 查询后续输出。
        if tool_name == "run_command" {
            if let Some(true) = args.get("timeout_to_background").and_then(|v| v.as_bool()) {
                self.registry.record_usage(tool_name);
                // 该路径会一直轮询到命令结束或 timeout_ms 到期，必须回填真实耗时；
                // 否则 ToolCallFinished.duration_ms 恒为 0，前端「已用 0s」与实际
                // 执行时长（实测可达 9 分钟）严重不符，也无法据此判断是否超时。
                let result = self.execute_run_command_timeout_to_background(args).await?;
                let duration = start.elapsed().as_millis() as u64;
                return Ok(result.with_duration(duration));
            }
        }

        // 6.6. 后台命令管理工具
        // 7. 分发执行工具（使用工具级超时包装执行）
        let tool_name_owned = tool_name.to_string();
        let args_owned = args.clone();
        let context = self.context.clone();
        let timeout_result = tokio::time::timeout(tool_timeout, async move {
            match_tool_and_execute(&tool_name_owned, &args_owned, &context, self).await
        })
        .await;

        let result = match timeout_result {
            Ok(exec_result) => exec_result?,
            Err(_) => {
                return Ok(ToolExecutionResult::failure(
                        tool_name,
                        format!(
                            "工具 '{}' 执行超时（{}秒），进程已终止。\
                             \n常见原因：1) 长时间下载/编译/安装（pip install 编译 wheel、cargo build、\
                             npm install 等）；2) 命令卡住等待交互输入或网络/端口不可用；3) 任务本身耗时长。\
                             \n建议（按需选择，不要原样重试）：若确为长耗时任务，请改用 run_in_background=true \
                             转后台执行，或显式增大 timeout_ms / timeout_secs；否则先排查命令是否在等待输入，\
                             或拆分命令为更小的可重试步骤。",
                            tool_name, timeout_secs
                        ),
                    )
                    .with_duration(timeout_secs * 1000));
            }
        };

        let duration = start.elapsed().as_millis() as u64;
        let result = result.with_duration(duration).pre_compress();

        tracing::debug!("工具执行完成: {} (耗时: {}ms)", tool_name, duration);

        // R9-IMPROVE-002:
        // 限制工具输出大小（512KB），保护会话历史和 prompt cache。
        // 超过限制时截断并添加可见提示，引导 Agent 使用文件重定向。
        //
        // 【v1.0.430 修正顺序】**先封顶、再写缓存**。
        // 原顺序是「先写缓存、后封顶」，而缓存命中时直接 `return` 跳过封顶 ——
        // 于是同一份超 512KB 的输出：第一次被封顶，第二次（命中）却原样返回，
        // **大输出可以靠缓存绕过封顶**，且缓存越大越容易命中。
        // 封顶后写入则命中与未命中路径**输出一致**，封顶是真正的最后一道。
        let result = Self::cap_tool_output(tool_name, result);

        // 缓存只存**已封顶**的结果（与命中返回的内容口径一致）
        if result.success && Self::is_cacheable_read_only(tool_name) {
            if let Some(cache_key) = Self::compute_cache_key(tool_name, args, &self.context) {
                if let Ok(mut cache) = self.result_cache.lock() {
                    if cache.len() >= self.result_cache_capacity {
                        if let Some(oldest_key) = cache
                            .iter()
                            .min_by_key(|(_, v)| v.last_accessed)
                            .map(|(k, _)| k.clone())
                        {
                            cache.remove(&oldest_key);
                        }
                    }
                    // 与命中路径同一套「逻辑时钟」：淘汰后取当前最大值 + 1，
                    // 保证新条目一定比所有现存条目新。
                    let next_tick = cache
                        .values()
                        .map(|v| v.last_accessed)
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1);
                    cache.insert(
                        cache_key,
                        CachedToolResult {
                            result: result.clone(),
                            last_accessed: next_tick,
                        },
                    );
                }
            }
        }

        // v1.0.440：首次装载的延迟工具 —— 把它的使用指南附在本次结果末尾。
        // 指南原本每轮都在 Tier1 里，延迟后不在了；装载这一刻补一次，
        // 后续轮次该工具已在清单里，模型能直接看到 schema，无需再补。
        let result = if deferred_hint.is_empty() {
            result
        } else {
            Self::attach_deferred_notice(result, &deferred_hint)
        };

        // r3：写操作成功才提交撤销条目（失败不留幻影条目；prepare 只对 edit_file
        // 产出条目，而 edit_file 只走上面的主分发路径，故一处提交即可）。
        if result.success {
            if let Some(action) = pending_undo {
                self.commit_undo_action(action).await;
            }
        }

        Ok(result)
    }

    /// 生成「延迟工具已装载」的一次性说明（随本次工具结果交给模型）
    ///
    /// 内容 = 工具名 + 完整描述 + 该工具的使用指南（若有）。
    /// 只在本轮出现一次，不进 Tier1，因此不会长期占用上下文。
    pub(super) fn format_deferred_load_notice(tool: &crate::types::Tool) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "\n\n[工具 {} 已装载] 参数说明：{}\n",
            tool.name, tool.description
        ));
        // 会话实证：后台命令的装载说明没有写清「不要重复发起同类命令」，
        // 模型随后连发多个 cargo check/test 抢同一把 build lock。指南只有
        // 一句时仍补一条通用约束，不改变 Tier1 字节。
        if !tool
            .usage_guidelines
            .iter()
            .any(|g| g.contains("不要重复") || g.contains("勿重复"))
        {
            s.push_str("- 调用成功后不要重复发起同类操作；后台任务用 read_file 看日志或 read_tool_result 取结果\n");
        }
        if !tool.usage_guidelines.is_empty() {
            s.push_str("使用要点：\n");
            for g in &tool.usage_guidelines {
                s.push_str(&format!("- {}\n", g));
            }
        }
        s
    }

    /// 把装载说明追加到工具结果内容上（失败结果则追加到错误信息上）
    pub(super) fn attach_deferred_notice(
        result: ToolExecutionResult,
        notice: &str,
    ) -> ToolExecutionResult {
        let mut result = result;
        if result.success {
            match result.content.take() {
                Some(c) => result.content = Some(format!("{}{}", c, notice)),
                None => result.content = Some(notice.trim_start().to_string()),
            }
        } else {
            match result.error.take() {
                Some(e) => result.error = Some(format!("{}{}", e, notice)),
                None => result.error = Some(notice.trim_start().to_string()),
            }
        }
        result
    }

    /// 批量执行工具（并行）
    ///
    /// 对于标记为 parallelizable 的工具，可以并行执行。
    /// 如果所有工具都可并行且调用数大于 1，使用 join_all 并行执行；
    /// 否则串行执行。
    pub async fn execute_batch(
        &self,
        calls: &[(String, serde_json::Value)],
    ) -> Vec<ToolResult<ToolExecutionResult>> {
        // 检查是否所有调用都可并行
        let can_parallel = calls.iter().all(|(name, _)| {
            self.registry
                .get(name)
                .map(|t| t.parallelizable)
                .unwrap_or(false) // 未知工具默认不可并行，安全优先
        });

        if can_parallel && calls.len() > 1 {
            // 并行执行
            let futures: Vec<_> = calls
                .iter()
                .map(|(tool_name, args)| self.execute(tool_name, args))
                .collect();
            futures::future::join_all(futures).await
        } else {
            // 串行执行
            let mut results = Vec::with_capacity(calls.len());
            for (tool_name, args) in calls {
                results.push(self.execute(tool_name, args).await);
            }
            results
        }
    }

    /// 并发执行多个工具调用
    ///
    /// 对标 StreamingToolExecutor 并发执行。
    /// 使用 tokio::spawn 并行执行所有工具调用，等待全部完成后返回结果。
    /// 适用于已通过分区器确认可并发执行的工具（只读、无副作用）。
    ///
    /// # 参数
    /// - `calls`: 工具调用列表，每项为 (工具名称, 参数 JSON)
    ///
    /// # 返回
    /// 与输入顺序对应的执行结果列表
    pub async fn execute_concurrent(
        &self,
        calls: &[(String, serde_json::Value)],
    ) -> Vec<ToolResult<ToolExecutionResult>> {
        self.execute_concurrent_with_limit(calls, usize::MAX).await
    }

    /// 带并发上限的并发执行（滚动补位池）
    ///
    /// 最多 `max_concurrent` 个任务同时在飞：任一个完成立刻补位启动下一个，
    /// 快工具释放的槽位不会被慢工具占死（静态 `chunks()` 分批 + 整批 `await`
    /// 存在队头阻塞，慢工具会挡住同批之后所有调用的启动）。
    ///
    /// panic/取消的归因：`JoinSet` 只返回 `JoinError`（自带任务 id，不带闭包内
    /// 的 idx），因此用 `task::Id → idx` 映射把错误填回**它真正的调用槽位**；
    /// 此前填「第一个空位」且 `tool:"unknown"` 会归因错位（模型看到的是别的
    /// 工具名，或后续调用被连带写成失败）。
    pub async fn execute_concurrent_with_limit(
        &self,
        calls: &[(String, serde_json::Value)],
        max_concurrent: usize,
    ) -> Vec<ToolResult<ToolExecutionResult>> {
        if calls.is_empty() {
            return Vec::new();
        }

        // 单个调用无需 spawn，直接执行
        if calls.len() == 1 {
            let (tool_name, args) = &calls[0];
            return vec![self.execute(tool_name, args).await];
        }

        let limit = max_concurrent.max(1);
        let mut results: Vec<Option<ToolResult<ToolExecutionResult>>> =
            (0..calls.len()).map(|_| None).collect();
        // 使用 JoinSet 而非手动 Vec<JoinHandle>，JoinSet 在 drop 时自动 abort 所有未完成任务，
        // 避免外部取消该 future 时 spawned tasks 仍在后台运行浪费资源。
        let mut join_set: tokio::task::JoinSet<(usize, ToolResult<ToolExecutionResult>)> =
            tokio::task::JoinSet::new();
        // 在飞任务 id → 调用下标：panic/取消时按真实归属填补错误
        let mut in_flight: std::collections::HashMap<tokio::task::Id, usize> =
            std::collections::HashMap::new();
        let mut next = 0usize;

        // 首批填满（调用数不足上限时全部启动）
        while next < calls.len() && join_set.len() < limit {
            let idx = next;
            next += 1;
            let (tool_name, args) = &calls[idx];
            let executor = self.clone();
            let tool_name = tool_name.clone();
            let args = args.clone();
            let handle =
                join_set.spawn(async move { (idx, executor.execute(&tool_name, &args).await) });
            in_flight.insert(handle.id(), idx);
        }

        // 滚动补位：完成一个补一个，直到全部完成
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((idx, result)) => {
                    // 任务已正常结束：按 idx 移除映射（id 已随完成失效）
                    in_flight.retain(|_, v| *v != idx);
                    results[idx] = Some(result);
                }
                Err(e) => {
                    // 任务 panic 或被取消：JoinError 自带任务 id，映射回真实调用槽位
                    if let Some(idx) = in_flight.remove(&e.id()) {
                        let tool = calls[idx].0.clone();
                        results[idx] = Some(Err(ToolError::ExecutionFailed {
                            tool,
                            message: format!("工具执行异常: {}", e),
                        }));
                    }
                }
            }
            if next < calls.len() && join_set.len() < limit {
                let idx = next;
                next += 1;
                let (tool_name, args) = &calls[idx];
                let executor = self.clone();
                let tool_name = tool_name.clone();
                let args = args.clone();
                let handle =
                    join_set.spawn(async move { (idx, executor.execute(&tool_name, &args).await) });
                in_flight.insert(handle.id(), idx);
            }
        }
        // join_set 在此处 drop，所有未完成任务被 abort

        results
            .into_iter()
            .enumerate()
            .map(|(idx, r)| {
                r.unwrap_or_else(|| {
                    Err(ToolError::ExecutionFailed {
                        tool: calls
                            .get(idx)
                            .map(|(n, _)| n.clone())
                            .unwrap_or_else(|| "unknown".to_string()),
                        message: "工具执行结果丢失".to_string(),
                    })
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod protected_file_tests {
    use super::*;

    fn pf(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn protected_file_hit_exact_and_full_access() {
        // 精确命中 / 无关文件不命中 / 全权模式放行（跨平台基线）
        assert!(ToolExecutor::is_protected_file_hit(
            false,
            &pf(&[".env"]),
            ".env"
        ));
        assert!(!ToolExecutor::is_protected_file_hit(
            false,
            &pf(&[".env"]),
            "src/main.rs"
        ));
        assert!(!ToolExecutor::is_protected_file_hit(
            true,
            &pf(&[".env"]),
            ".env"
        ));
    }

    /// 回归（bug-audit-2026-12-20 D）：Windows 文件系统大小写不敏感且忽略组件
    /// 末尾点/空格、`:$DATA` 为默认数据流。旧实现字面比较让 `.ENV`/`.Git/config`
    /// 绕过受保护文件底线；须与 sandbox `windows_path_key` 同口径归一化后比较。
    #[cfg(windows)]
    #[test]
    fn protected_file_hit_normalizes_windows_variants() {
        assert!(ToolExecutor::is_protected_file_hit(
            false,
            &pf(&[".env"]),
            ".ENV"
        ));
        assert!(ToolExecutor::is_protected_file_hit(
            false,
            &pf(&[".git/config"]),
            ".GIT/CONFIG"
        ));
        // 尾点 + ADS 变体
        assert!(ToolExecutor::is_protected_file_hit(
            false,
            &pf(&[".env"]),
            ".env::$DATA"
        ));
        // 组件后缀匹配也要归一化（根外读取回落为绝对路径的场景）
        assert!(ToolExecutor::is_protected_file_hit(
            false,
            &pf(&[".ssh"]),
            "C:/Users/me/.SSH/id_rsa"
        ));
    }
}

#[cfg(test)]
mod current_tool_guard_tests {
    use super::*;

    /// 回归（bug-audit-2027-01-01）：已授权工具先退出、未授权工具仍在飞时，
    /// 槽位不得继续挂着授权工具名——否则后者的 resolve_path 会误判
    /// `is_current_tool_approved` 走宽松分支。只有写入槽位的守卫退出才清槽。
    #[test]
    fn owner_exit_clears_slot_while_non_owner_inflight() {
        let ctx = crate::types::ToolContext::default();
        let owner = CurrentToolGuard::enter(&ctx, "approved_tool");
        let bystander = CurrentToolGuard::enter(&ctx, "other_tool");

        assert_eq!(
            *ctx.current_tool_name.read().unwrap(),
            Some("approved_tool".to_string()),
            "首个进入者写入槽位"
        );
        assert_eq!(
            ctx.tool_exec_inflight
                .load(std::sync::atomic::Ordering::Acquire),
            2
        );

        // 写入者先退出：在飞仍为 1（bystander 未退出），但槽位必须已清空
        drop(owner);
        assert_eq!(
            *ctx.current_tool_name.read().unwrap(),
            None,
            "写入者退出后槽位必须立即清空，不能等在飞计数归零"
        );
        assert_eq!(
            ctx.tool_exec_inflight
                .load(std::sync::atomic::Ordering::Acquire),
            1
        );

        drop(bystander);
        assert_eq!(
            ctx.tool_exec_inflight
                .load(std::sync::atomic::Ordering::Acquire),
            0
        );
        assert_eq!(*ctx.current_tool_name.read().unwrap(), None);
    }
}
