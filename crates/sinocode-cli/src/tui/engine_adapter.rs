// =============================================================================
// SinoCode TUI - 引擎归一 B4：AgentLoop 事件适配层
// =============================================================================
//
// 此前 TUI 在 `tui.rs::run_agent_loop` 里手写了第二套引擎（流式推理 + 工具
// 执行 + 审批门 + 沙箱门 + 压缩 + 子代理派发），hooks 与 ModelRouter failover
// 完全不生效。B4 把它收敛到 core `build_engine` + `run_turn`：
//
//   App(submit_message) ── EngineTurnConfig ──► build_engine
//                                              │
//                          ┌───────────────────┴───────────────────┐
//                          │  agent.run_turn()     event pump       │
//                          │  (完整 FSM)           (本文件)         │
//                          └───────────────────┬───────────────────┘
//                                              ▼
//                                   既有 AppEvent → App
//
// 设计原则：**App / AppEvent / handle_app_event / 全部 render 层零改动**。
// 适配层发出与旧手写循环等价的 AppEvent 序列，界面侧无感。唯一新增的是把
// 审批、取消、steer 从「循环内直接做」改成「经 core 事件/通道回灌」。

use std::path::PathBuf;
use std::sync::Arc;

use sinocode_core::agent::{AgentOutput, AgentStreamEvent, ApprovalDecision, PermissionGrant};
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::task::TaskEventSink;
use sinocode_models::provider::ModelProvider;
use sinocode_models::router::ModelRouter;
use sinocode_models::types::ChatMessage;
use sinocode_plugins::hooks::HookManager;
use sinocode_sandbox::guard::SandboxGuard;
use sinocode_tools::executor::ToolExecutor;
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_util::sync::CancellationToken;

use super::{AppEvent, TuiApproval};

/// 启动一轮引擎推理所需的全部输入（由 `App::submit_message` 组装）。
///
/// 字段与旧 `run_agent_loop` 的 16 个参数一一对应，但 router / hook_manager
/// 是新增的必填项（引擎归一的构造不变量）。
pub(crate) struct EngineTurnConfig {
    pub provider: Arc<dyn ModelProvider>,
    pub executor: Arc<ToolExecutor>,
    pub router: ModelRouter,
    pub hook_manager: Arc<RwLock<HookManager>>,
    pub config: SinoCodeConfig,
    /// 权威历史（不含本轮用户消息；`run_turn` 自行推入）
    pub messages: Vec<ChatMessage>,
    /// 系统提示（由 `set_project_root` + core PromptBuilder 取代，保留字段仅为
    /// 兼容 `MessagesSynced` 里 system 消息的提取/回灌语义）
    pub system_prompt: Option<String>,
    pub model_name: String,
    pub max_iterations: usize,
    pub session_id: Option<String>,
    pub sandbox_guard: Option<Arc<RwLock<SandboxGuard>>>,
    pub task_sink: Option<Arc<dyn TaskEventSink>>,
    pub project_root: PathBuf,
    pub subagent_manager: Option<Arc<sinocode_core::subagent::SubagentManager>>,
    /// 定时任务调度器（可选；装配后模型 schedule_* 工具在 TUI 生效，
    /// 与 `/schedule` `/loop` 本地命令、后台 watcher 共享同一份用户级任务表）
    pub scheduler: Option<sinocode_core::scheduler::SharedTaskScheduler>,
    pub user_message: String,
    pub tx: mpsc::UnboundedSender<AppEvent>,
    /// Skills 元数据（注入 core 系统提示，替代旧 build_tui_system_prompt）
    pub skills_metadata: String,
    /// 用户显式指定的推理强度（`/think`、`/fast`、`/normal`、`/high`、`/ultra`）
    ///
    /// `None` = 未指定，跟随 `config.agent.agent_effort_level` 的四档映射。
    /// `Some` = 直接写进 `AgentLoopConfig.reasoning_effort_override`，由 core 的
    /// `effective_reasoning_effort` 做 provider/模型能力门槛与阶梯夹取。
    pub reasoning_effort: Option<sinocode_models::reasoning_effort::ReasoningEffort>,
    /// 上一轮的上下文压缩状态（摘要 / 压缩次数 / 冷却水位）。
    ///
    /// TUI 每轮新建引擎，`run_inner` 入口又会 `clear_compaction_state()`（新任务
    /// 隔离）。若不跨轮传递，压缩水位与冷却闸门每轮归零：要么重复烧 LLM 摘要，
    /// 要么「本轮压过、下轮忘了」。由 App 持有一份槽，进出各同步一次。
    pub context_snapshot: Option<sinocode_core::context::ContextSnapshot>,
    /// 回写槽：本轮结束后引擎把最新压缩状态发布到这里，供下一轮再灌回。
    pub context_snapshot_store:
        Option<Arc<RwLock<Option<sinocode_core::context::ContextSnapshot>>>>,
    /// 本轮随消息附带的图片（(media_type, base64) 列表，v1.0.692 @image: 引用）。
    ///
    /// build_engine 之后、run_turn 之前经 `set_initial_images` 注入，
    /// core 在构造当轮 user 消息时消费为多模态块（与 REPL 同一条通路）。
    pub initial_images: Vec<(String, String)>,
    /// 宿主注册的目标条件（TUI `/goal set`）：TUI 每轮重建引擎，
    /// build_engine 之后经 `set_goal_condition` 注入实现跨轮持久；
    /// core `run_turn` 入口还会按历史恢复模型 create_goal 的目标。
    pub goal_condition: Option<sinocode_core::goal_evaluator::GoalCondition>,
    /// 显式清除目标后的墓碑：禁止重建引擎时从旧 create_goal 历史复活。
    pub goal_restore_suppressed: bool,
    /// 检查点回调（run_tui 装配的共享 wrapper）：每轮 build_engine 后注入
    /// AgentLoop，轮次检查点与写前检查点才会创建。None = 检查点不可用
    /// （初始化失败降级），行为退化为不建检查点，不阻断推理。
    pub checkpoint_callback: Option<Arc<sinocode_core::checkpoint::CheckpointCallbackWrapper>>,
}

/// 一轮推理的句柄（替代旧的 `JoinHandle::abort()`）。
pub(crate) struct EngineTurnHandle {
    /// 优雅取消（core `run_turn` 会在推理/工具/审批等待点检查）
    pub cancel: CancellationToken,
    /// 事件泵句柄（主任务完成后仍需短暂排空尾事件）
    pub pump: tokio::task::JoinHandle<()>,
    /// 引擎主任务句柄（App 侧借此判断结束/异常）
    pub run: tokio::task::JoinHandle<()>,
}

/// 把 TUI 的 6 路审批决定映射成 core `ApprovalDecision`。
///
/// `path_target` 来自 `PermissionGrant.path_target`（`AppEvent::ApprovalRequired`
/// 已把它带给界面）；`command_target` 来自工具参数里的命令原文。
fn map_approval(decision: TuiApproval, path_target: Option<String>) -> ApprovalDecision {
    match decision {
        TuiApproval::Once => ApprovalDecision::Approved,
        TuiApproval::Session => ApprovalDecision::ApprovedSession,
        TuiApproval::Always => ApprovalDecision::ApprovedAll,
        TuiApproval::AlwaysCommand(command) => ApprovalDecision::ApprovedCommand { command },
        TuiApproval::Path => ApprovalDecision::ApprovedWithPath {
            path_pattern: path_target.unwrap_or_default(),
        },
        TuiApproval::Reject => ApprovalDecision::Rejected {
            reason: "用户拒绝".to_string(),
        },
    }
}

/// 从 core 的审批事件构造 TUI 审批条所需的字段。
///
/// core 的 `ApprovalRequired.tools = (name, risk, args)`、
/// `PermissionRequired.tools = (name, reason, args)` 同形，只是第二项语义不同；
/// `grants` 决定 `[y]/[a]/[p]` 是否亮键。批量时只取第一项（TUI 审批条是单工具
/// 交互，与旧手写循环一致——旧循环也是逐工具弹窗）。
fn approval_fields(
    tools: &[(String, String, String)],
    grants: &[PermissionGrant],
) -> (
    String,
    String,
    String,
    Option<String>,
    bool,
    bool,
    Option<String>,
) {
    let (tool, reason, args) = tools
        .first()
        .cloned()
        .unwrap_or_else(|| ("未知工具".into(), "需要审批".into(), "{}".into()));
    // 命令原文 / 路径目标：从参数 JSON 里取（与 core extract_pending_command /
    // permission_grants 同口径），两种审批事件都能用。
    let parsed = serde_json::from_str::<serde_json::Value>(&args).ok();
    let command_target = parsed.as_ref().and_then(|v| {
        v.get("command")
            .and_then(|c| c.as_str())
            .map(str::to_string)
    });
    let path_target_from_args = parsed.as_ref().and_then(|v| {
        v.get("file_path")
            .or_else(|| v.get("path"))
            .and_then(|p| p.as_str())
            .map(str::to_string)
    });

    // B5 全量复查：`ApprovalRequired`（风险等级审批）不带 grants，旧代码用
    // `unwrap_or_default()` 得到 can_grant=false / path_target=None，导致 TUI
    // 审批条所有 [y]/[a]/[s]/[p] 键都被禁用、只剩 Reject——core 永远等不到批准。
    // 风险审批本身是可批准/可持久化的，故无 grants 时给出可用默认值；
    // `PermissionRequired`（执行器层拒绝）才用 core 的 PermissionGrant 判定。
    let (path_target, can_grant, can_persist) = match grants.first() {
        Some(g) => (g.path_target.clone(), g.can_grant, g.can_grant),
        None => (path_target_from_args, true, true),
    };
    (
        tool,
        args,
        reason,
        path_target,
        can_grant,
        can_persist,
        command_target,
    )
}

/// 计算被压缩裁掉的旧消息前缀（旧 core 兼容用）。
///
/// 新 core 在 `CompactionPerformed.archived` 里直接给出完整归档；此函数只
/// 留给没有该字段的旧事件源，以及空闲 `/compact`（`ManualCompactDone`），
/// 复用 core 的 [`sinocode_core::agent::CompactionArchivedMsg::removed_between`]
/// 口径（保留段可能被裁剪/剥离总结块/降级工具调用，逐字尾比对会误把保留项
/// 当归档）。
pub(super) fn archived_prefix(before: &[ChatMessage], after: &[ChatMessage]) -> Vec<ChatMessage> {
    sinocode_core::agent::CompactionArchivedMsg::removed_between(before, after)
        .into_iter()
        .map(|m| m.into_chat_message())
        .collect()
}

/// 把软中断插话的模型包装还原成用户原话；其它注入消息不在此处理。
fn is_tui_engine_injected_user_message(m: &ChatMessage) -> bool {
    if m.role != "user" {
        return false;
    }
    // 自动压缩提示：core 写入权威历史的可见留痕，必须保留在 App.messages
    // （展示层按 is_compaction_notice 单独渲染成暗色行，不占展示下标）。
    if m.is_compaction_notice() {
        return false;
    }
    // 插话包装虽带 agent-injected 标记，但原话是用户说的：交给下面的
    // unwrap 还原成普通 user 消息，保留在 App.messages 供展示与下一轮。
    if sinocode_core::soft_interrupt::parse_injected_message(&m.content.as_text()).is_some() {
        return false;
    }
    sinocode_core::agent::is_agent_injected_user_message(m)
}

fn unwrap_injected_interjections(messages: &mut [ChatMessage]) {
    for message in messages.iter_mut() {
        if message.role != "user" {
            continue;
        }
        let Some(items) =
            sinocode_core::soft_interrupt::parse_injected_message(&message.content.as_text())
        else {
            continue;
        };
        if let Some(first) = items.into_iter().next() {
            *message = ChatMessage::user(first);
        }
    }
}

/// 引擎内部历史 → TUI 展示/持久化域的清洗（MessagesSynced 与 /rewind 共用）。
///
/// core 的权威历史含系统层、few-shot 示例（name=="fewshot"）与引擎注入
/// user 消息；这些是给模型看的装配层，不能进 App.messages（否则虚构示例
/// 渲染成真实对话、落盘进会话文件、下一轮重复注入无限膨胀）。插话是用户
/// 真实说过的话：协议包装还原成原话保留。
pub(super) fn clean_engine_history(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut clean: Vec<ChatMessage> = messages
        .iter()
        .filter(|m| {
            m.role != "system"
                && m.name.as_deref() != Some("fewshot")
                && !is_tui_engine_injected_user_message(m)
        })
        .cloned()
        .collect();
    unwrap_injected_interjections(&mut clean);
    clean
}

#[allow(dead_code)]
fn same_message(a: &ChatMessage, b: &ChatMessage) -> bool {
    if a.role != b.role || a.tool_call_id != b.tool_call_id {
        return false;
    }
    if a.content.as_text() != b.content.as_text() {
        return false;
    }
    let empty = Vec::new();
    let at = a.tool_calls.as_ref().unwrap_or(&empty);
    let bt = b.tool_calls.as_ref().unwrap_or(&empty);
    at.len() == bt.len()
        && at.iter().zip(bt).all(|(x, y)| {
            x.id == y.id
                && x.function.name == y.function.name
                && x.function.arguments == y.function.arguments
        })
}

/// 丢弃上一条未作答的审批并向 core 回「拒绝」，避免覆盖时 core 永久阻塞。
async fn reject_pending_approval(
    pending: &mut Option<(oneshot::Receiver<TuiApproval>, Option<String>)>,
    approval_tx: &Option<mpsc::Sender<ApprovalDecision>>,
) {
    if pending.take().is_some() {
        if let Some(atx) = approval_tx {
            let _ = atx
                .send(ApprovalDecision::Rejected {
                    reason: "新审批到达，上一条自动拒绝".into(),
                })
                .await;
        }
    }
}

/// 处理单条 core 事件，返回 true 表示事件泵应终止。
///
/// `Done` 不再终止泵：core 的 `MessagesSynced` 由外层 `run_turn` 在 `Done`
/// 之后才发；泵的终止改由主任务结束的 oneshot + 排空超时决定。
#[allow(clippy::too_many_arguments)]
async fn handle_event(
    ev: AgentStreamEvent,
    tx: &mpsc::UnboundedSender<AppEvent>,
    last_history: &mut Vec<ChatMessage>,
    streamed_any: &mut bool,
    pending: &mut Option<(oneshot::Receiver<TuiApproval>, Option<String>)>,
    pump_cancel: &CancellationToken,
    approval_tx: &Option<mpsc::Sender<ApprovalDecision>>,
    pending_calls: &mut Vec<(String, String)>,
) -> bool {
    match ev {
        // 推理边界：TUI 据此知道「有一次回复在飞、还没落进 messages」，
        // 插话锚点要为它 +1，气泡排在该回复之后（见 App::interject_message）。
        AgentStreamEvent::InferenceStart { .. } => {
            let _ = tx.send(AppEvent::InferenceStarted);
        }
        AgentStreamEvent::Token(t) => {
            *streamed_any = true;
            let _ = tx.send(AppEvent::StreamToken(t));
        }
        AgentStreamEvent::Thinking { content } => {
            let _ = tx.send(AppEvent::StreamThinking(content));
        }
        AgentStreamEvent::ToolCallDelta {
            index,
            id,
            name,
            arguments,
        } => {
            let _ = tx.send(AppEvent::StreamToolCallDelta {
                index,
                id,
                name,
                arguments,
            });
        }
        // 流式结束边界：core 每次推理都发 InferenceComplete（工具轮
        // `has_tool_calls=true`、收尾轮 `false`）。旧手写循环每轮都发
        // StreamDone，但**只在最后一轮**发 InferenceComplete——后者被
        // App::handle_app_event 当作「结束本轮」(is_generating=false / Idle)，
        // 若在工具轮也发会让界面提前收尾、后续工具卡片全丢。
        AgentStreamEvent::InferenceComplete {
            content,
            has_tool_calls,
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            ..
        } => {
            let _ = tx.send(AppEvent::StreamDone);
            if let (Some(p), Some(c)) = (prompt_tokens, completion_tokens) {
                // 缓存字段由 core 逐请求透出（None = 网关未回 usage）。
                // 旧实现用 `..` 丢弃，TUI 因此永远看不到输入缓存命中率。
                let _ = tx.send(AppEvent::Usage {
                    prompt_tokens: p,
                    completion_tokens: c,
                    cache_read_tokens: cache_read_tokens.unwrap_or(0),
                    cache_creation_tokens: cache_creation_tokens.unwrap_or(0),
                });
            }
            // 非流式回退时 core 仍会给完整 content；流式时 content 可能与
            // Token 重复，故只在未流式输出过正文时下发（与旧
            // InferenceComplete.content 契约一致）。
            let payload = if *streamed_any {
                String::new()
            } else {
                content
            };
            *streamed_any = false;
            if !has_tool_calls {
                let _ = tx.send(AppEvent::InferenceComplete {
                    content: payload,
                    tool_calls: Vec::new(),
                });
            }
        }
        AgentStreamEvent::ToolCallStarted {
            call_id,
            tool_name,
            arguments,
        } => {
            pending_calls.push((call_id.clone(), tool_name.clone()));
            let _ = tx.send(AppEvent::ToolCallStart {
                call_id,
                name: tool_name,
                args: arguments,
            });
        }
        AgentStreamEvent::ToolCallResult {
            call_id,
            content,
            success,
            duration_ms,
        } => {
            // 正常同步路径：ToolCallResult 带 call_id，配对后移出待完成队列。
            // 工具名从 Started 配对取（core 的 Result 事件不带 name），供
            // App 侧轮次完成度量区分写文件类工具。
            let tool_name = pending_calls
                .iter()
                .find(|(id, _)| id == &call_id)
                .map(|(_, name)| name.clone())
                .unwrap_or_default();
            pending_calls.retain(|(id, _)| id != &call_id);
            let _ = tx.send(AppEvent::ToolCallResult {
                call_id,
                tool_name,
                success,
                content,
                duration_ms,
            });
        }
        AgentStreamEvent::ToolExecuted {
            call_id,
            tool_name,
            result,
            is_error,
            async_pending,
            ..
        } => {
            // 事件自带 id（异步回填 / run_single 路径）时直接采用：占位阶段已把
            // 对应 `ToolCallStarted` 从 FIFO 消费掉，回填若仍靠 FIFO 会拿到空串，
            // TUI 的在飞清单（`async_inflight`）就永远清不掉（v1.0.633 修复）。
            // 无 id 的旧事件源回退 FIFO（并发批次按 Started 顺序配对）。
            let call_id = match call_id.filter(|id| !id.is_empty()) {
                Some(id) => {
                    pending_calls.retain(|(cid, _)| cid != &id);
                    id
                }
                None => {
                    if pending_calls.is_empty() {
                        String::new()
                    } else {
                        pending_calls.remove(0).0
                    }
                }
            };
            if async_pending {
                // 占位结果不代表执行完成（子代理批次/后台命令刚转入后台）：
                // 发 AsyncToolDispatched，TUI 保持卡片进行中并推迟本轮收尾；
                // 真实结果回填时（async_pending=false）才发 ToolCallResult。
                let _ = tx.send(AppEvent::AsyncToolDispatched {
                    call_id,
                    tool_name,
                    placeholder: result,
                });
            } else {
                let _ = tx.send(AppEvent::ToolCallResult {
                    call_id,
                    tool_name,
                    success: !is_error,
                    content: result,
                    duration_ms: 0,
                });
            }
        }
        AgentStreamEvent::CommandOutput { stream_type, line } => {
            let _ = tx.send(AppEvent::ToolOutputDelta { stream_type, line });
        }
        AgentStreamEvent::CompactionPerformed {
            messages_before,
            messages_after,
            archived,
            manual,
            ..
        } => {
            // core 直接透传被移除的完整 user/assistant 消息：4 层管线与常规
            // step_compact 都走这条路径，不再依赖尾部逐字比对（注入续行消息、
            // tool 降级都会让比对提前失配）。
            if !archived.is_empty() {
                let dropped = archived
                    .into_iter()
                    .map(|m| m.into_chat_message())
                    .collect();
                let _ = tx.send(AppEvent::MessagesArchived(dropped));
            }
            if manual {
                // 手动 `/compact`：沿用原有提示行（落到 App.compaction_notices，
                // 不随 MessagesSynced 整体替换丢失）。
                let _ = tx.send(AppEvent::CompactionNotice(format!(
                    "⟳ 上下文已压缩：{messages_before} → {messages_after} 条消息"
                )));
            } else {
                // 自动压缩：core 已在权威历史末尾写入提示消息（随 MessagesSynced
                // 落盘、/resume 后仍在）；这里只通知 App 立即本地补一条同文案行，
                // 压缩发生时点即可见，轮末整段替换后与 core 历史一致、不重复。
                let _ = tx.send(AppEvent::CompactionNoticeAuto);
            }
        }
        AgentStreamEvent::MessagesSynced {
            messages: new_history,
            archived,
        } => {
            // B5 全量复查：core 返回的是「构建后的 prompt 历史」，含系统层与
            // few-shot 示例（name=="fewshot"）。这些是给模型看的临时层，绝不能
            // 替换进 App.messages（否则虚构示例会当成真实对话渲染、下一轮又被
            // 重新灌回、无限膨胀）。这里只保留真实对话消息。
            //
            // 压缩摘要也在此过滤：它由 ContextManager 的字段 + builder 承载，
            // 跨轮由 `set_messages` 的 `rehydrate` 自动重建；留在 App.messages
            // 只会让展示层多一条 system、并造成下一轮重复注入。
            // 清洗口径与 /rewind 恢复共用 clean_engine_history（单一实现）。
            let clean = clean_engine_history(&new_history);
            // legacy 兼容：老 core 或测试若只在 MessagesSynced 里带 archived，
            // 这里照单全收；新 core 的完整归档由 CompactionPerformed 直接下发。
            if !archived.is_empty() {
                let _ = tx.send(AppEvent::MessagesArchived(archived));
            }
            let _ = tx.send(AppEvent::MessagesSynced(clean.clone()));
            *last_history = clean;
        }
        // 两种审批事件同形（批量时只取第一项，与旧循环逐工具弹窗一致）；
        // PermissionRequired 的 grants 决定是否亮 [y]/[a]/[p]。
        AgentStreamEvent::ApprovalRequired { tools } => {
            let (tool, args, reason, path_target, can_grant, can_persist, command_target) =
                approval_fields(&tools, &[]);
            // B5 全量复查：若上一条审批还没作答就来了新审批，旧 oneshot 被覆盖
            // 会让 core 永远停在 WaitingApproval。先把旧审批按「拒绝」收口，
            // 再挂新的（App 侧 pending_approval 也会被新事件覆盖，语义一致）。
            reject_pending_approval(pending, approval_tx).await;
            let (respond, answer_rx) = oneshot::channel();
            *pending = Some((answer_rx, path_target.clone()));
            let _ = tx.send(AppEvent::ApprovalRequired {
                tool,
                args,
                reason,
                path_target,
                can_persist_allow: can_persist,
                can_grant,
                command_target,
                respond,
            });
        }
        AgentStreamEvent::PermissionRequired { tools, grants } => {
            let (tool, args, reason, path_target, can_grant, can_persist, command_target) =
                approval_fields(&tools, &grants);
            reject_pending_approval(pending, approval_tx).await;
            let (respond, answer_rx) = oneshot::channel();
            *pending = Some((answer_rx, path_target.clone()));
            let _ = tx.send(AppEvent::ApprovalRequired {
                tool,
                args,
                reason,
                path_target,
                can_persist_allow: can_persist,
                can_grant,
                command_target,
                respond,
            });
        }
        AgentStreamEvent::Error(msg) => {
            // 取消由 stop_generation 统一提示；core 的这条例行 Error
            // （"推理已被用户取消"）不再重复弹成红色错误条。
            if !pump_cancel.is_cancelled() {
                let _ = tx.send(AppEvent::InferenceError(msg));
            }
        }
        AgentStreamEvent::Warning(msg) => {
            let _ = tx.send(AppEvent::CommandNotice(msg));
        }
        // todo_write 的任务清单：core 在每次工具成功后、以及「新任务/清空」
        // 时发出。此前被归入 `_ => {}` 静默丢弃，导致 TUI 是唯一算出了
        // todo 却无处可看的前端。这里只回灌 App 的只读快照（见 /todolist），
        // 不进对话历史、不触发推理、不影响当前工作进程。
        AgentStreamEvent::TaskSteps { steps, current } => {
            let _ = tx.send(AppEvent::TaskSteps { steps, current });
        }
        // 目标条件快照：任务清单弹窗底部目标行 + /goal status 的数据源。
        // 低频事件（create/update/clear、run_turn 入口、judge 结论后），
        // 只回灌展示快照，不进对话历史、不触发推理。
        AgentStreamEvent::GoalUpdated {
            condition,
            criteria_evaluations,
        } => {
            let _ = tx.send(AppEvent::GoalUpdated {
                condition,
                criteria_evaluations,
            });
        }
        // 并行子代理的运行期进展：TUI 底部面板按名字一行（2026-12-20 用户要求）。
        // 此前这两个事件被 `_ => {}` 静默丢弃，子代理在 TUI 上完全不可见。
        // 只喂展示状态，不进对话历史（core 侧 `should_persist=false`）。
        AgentStreamEvent::SubagentStep {
            name,
            completed,
            total,
            action,
        } => {
            let _ = tx.send(AppEvent::SubagentStep {
                name,
                action,
                completed,
                total,
            });
        }
        // 完成即收口：面板移除该行，没有正在工作的子代理就恢复原状。
        AgentStreamEvent::SubagentProgress { name, .. } => {
            let _ = tx.send(AppEvent::SubagentFinished { name });
        }
        // 正文已由 Token/InferenceComplete 输出；Done 只作终态收口，
        // 不再重复推一条 assistant 消息（旧循环也是靠 InferenceComplete）。
        // 不 return true：MessagesSynced 还在后面（外层 run_turn 发）。
        AgentStreamEvent::Done {
            output: AgentOutput::Error(msg),
        } => {
            let _ = tx.send(AppEvent::InferenceError(msg));
        }
        AgentStreamEvent::Done { .. } => {}
        // 其余事件（User / StateChanged / IterationProgress /
        // SessionStats / 计划审查 / 心跳 …）在 TUI 既有 AppEvent
        // 里没有对应展示项，静默忽略。TaskSteps / Subagent* 已单独回灌（见上）。
        _ => {}
    }
    false
}

/// 启动一轮引擎推理 + 事件泵。
pub(crate) fn spawn_engine_turn(cfg: EngineTurnConfig) -> EngineTurnHandle {
    let EngineTurnConfig {
        provider,
        executor,
        router,
        hook_manager,
        config,
        messages,
        system_prompt,
        model_name,
        max_iterations,
        session_id,
        sandbox_guard,
        task_sink,
        project_root,
        subagent_manager,
        scheduler,
        user_message,
        tx,
        skills_metadata,
        reasoning_effort,
        context_snapshot,
        context_snapshot_store,
        initial_images,
        goal_condition,
        goal_restore_suppressed,
        checkpoint_callback,
    } = cfg;

    // ── 1. 装配引擎（B0 唯一装配口：router + hook_manager 强制注入）──
    let mut agent_config = config.agent.clone();
    agent_config.max_iterations = max_iterations;
    agent_config.plan_mode = config.agent.plan_mode;
    // TUI 由 Markdown/语法高亮渲染，但 GUI 的提示词建议不适用终端窄屏——
    // gui_surface 保持 false（与旧 build_tui_system_prompt 口径一致）。
    agent_config.gui_surface = false;
    agent_config.context_window_override = Some(config.general.context_window);
    // `/think` 等 TUI 命令的显式指定：写进 config 后由 core 的
    // `effective_reasoning_effort` 统一做「provider 会写字段 + 模型支持 + 阶梯夹取」
    // 三门槛，非法或模型不支持时自然退化为 None（不发出该字段）。
    agent_config.reasoning_effort_override = reasoning_effort;

    // system 提示：core 用 set_project_root 自行构建 PromptBuilder（Tier1/2/3 +
    // AGENTS.md + 技能元数据），不再由 TUI 手拼。若会话历史里带 system（旧会话
    // 恢复），保留它进入历史但 core 每轮会注入自己的系统层，二者靠 messages 里
    // 的 role=system 去重由 step_build_prompt 处理。
    let mut spec = sinocode_core::EngineSpec::new(
        agent_config,
        provider.clone(),
        executor.clone(),
        router,
        hook_manager,
    )
    .with_project_root(project_root)
    .with_messages(messages.clone())
    .with_override_model(Some(model_name.clone()))
    .with_messages_synced()
    .with_tool_call_delta()
    .with_messages_mirror();

    if !skills_metadata.trim().is_empty() {
        spec = spec.with_skills_metadata(skills_metadata);
    }
    if let Some(sid) = session_id.clone() {
        spec = spec.with_session_id(sid);
    }
    if let Some(guard) = sandbox_guard {
        spec = spec.with_sandbox_guard(guard);
    }
    if let Some(sink) = task_sink {
        spec = spec.with_task_event_sink(sink);
    }
    if let Some(mgr) = subagent_manager {
        spec = spec.with_subagent_manager(mgr);
    }
    if let Some(sch) = scheduler {
        spec = spec.with_scheduler(sch);
    }
    // 跨轮压缩状态：先恢复上一轮（摘要/压缩次数/冷却水位），再装回写槽，
    // 让本轮结束时的 `save_context_snapshot` 把最新状态发布给下一轮。
    if let Some(snapshot) = context_snapshot {
        spec = spec.with_context_snapshot(snapshot);
    }
    if let Some(store) = context_snapshot_store {
        spec = spec.with_context_snapshot_store(store);
    }
    let (mut agent, mirror) = sinocode_core::build_engine(spec);

    // 检查点接线：TUI 每轮重建引擎，callback 不注入则 run_loop 的轮次检查点
    // 与 impl_step 的写前检查点恒不创建（/rewind 只剩别端留下的旧检查点）。
    if let Some(callback) = checkpoint_callback {
        agent.set_checkpoint_callback(callback);
    }

    // 多模态输入：run_turn 注入当轮 user 消息时消费（run_loop.rs）。
    if !initial_images.is_empty() {
        agent.set_initial_images(initial_images);
    }
    // 宿主注册的目标（/goal set）：跨轮注入。core run_turn 入口会再按历史
    // 恢复模型 create_goal 的目标（已显式注册时不覆盖）并广播 GoalUpdated。
    if let Some(goal) = goal_condition {
        // 快照注入（非直接置值）：保留真实 id/revision/续轮数，且 run_turn
        // 入口的历史折叠可在快照缺失时兜底（DSH 对标批1）。
        agent.set_restored_goal_snapshot(goal);
    } else if goal_restore_suppressed {
        agent.clear_goal_condition();
    }

    // 历史里的摘要信封 → `compacted_summary` 回填 + builder 重建。
    // `build_engine` 内部 `set_messages` 已做，但快照可能覆盖字段，这里再
    // 幂等校准一次，确保「历史有信封、字段为空」的恢复场景不漏。
    agent.rehydrate_compaction_state_from_history();

    let event_rx = agent.subscribe();
    let approval_tx = agent.approval_sender();
    let cancel = agent.cancellation_token().clone();
    // 引擎主任务结束时通知事件泵进入排空模式：core 的 `Done` 在 run_inner
    // 内发出，而 `MessagesSynced` 由外层 run_turn 在返回**之后**才发；若泵见到
    // Done 就 break，会丢掉终态权威历史。故用 oneshot 显式界定终止点。
    let (done_tx, done_rx) = oneshot::channel::<()>();

    // ── 2. 引擎主任务 ──
    let run_cancel = cancel.clone();
    let run_tx = tx.clone();
    let run = tokio::spawn(async move {
        let result = agent.run_turn(user_message).await;
        let _ = done_tx.send(());
        if run_cancel.is_cancelled() {
            // 取消路径由 App::stop_generation 统一推「[本轮推理已被用户停止]」，
            // 这里不再补 InferenceError，避免与 core 的 Error 事件重复。
            return;
        }
        match result {
            Ok((AgentOutput::Error(msg), _)) => {
                let _ = run_tx.send(AppEvent::InferenceError(msg));
            }
            Err(e) => {
                let _ = run_tx.send(AppEvent::InferenceError(e.to_string()));
            }
            Ok(_) => {}
        }
    });

    // ── 3. 事件泵：core AgentStreamEvent → 既有 AppEvent ──
    let pump_cancel = cancel.clone();
    let pump_system_prompt = system_prompt;
    let pump = tokio::spawn(async move {
        let Some(mut rx) = event_rx else { return };
        // 上一轮权威历史（旧 core 的 MessagesSynced.archived 兼容路径）
        let mut last_history: Vec<ChatMessage> = messages.clone();
        let mut streamed_any = false;
        // 当前等待用户作答的审批：oneshot 接收端 + 该次拒绝的 path_target
        let mut pending: Option<(oneshot::Receiver<TuiApproval>, Option<String>)> = None;
        // 引擎主任务已结束：进入排空模式（core 的 MessagesSynced 在 Done 之后发）。
        let mut done_rx = Some(done_rx);
        let mut draining = false;
        let mut pending_calls: Vec<(String, String)> = Vec::new();

        loop {
            // 排空模式：主任务已结束，用短超时把 channel 里剩余尾事件收干净，
            // 超时即退出（event_tx 被 ToolExecutor 的 output_callback 持有 clone，
            // channel 永远不会自行关闭，不能等 recv() 返回 None）。
            if draining {
                match tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await {
                    Ok(Some(ev)) => {
                        if handle_event(
                            ev,
                            &tx,
                            &mut last_history,
                            &mut streamed_any,
                            &mut pending,
                            &pump_cancel,
                            &approval_tx,
                            &mut pending_calls,
                        )
                        .await
                        {
                            break;
                        }
                        continue;
                    }
                    _ => break,
                }
            }

            // 四路并发：取消 / 主任务结束 / core 事件 / 用户审批回答。
            let ev = if let Some((ref mut answer_rx, _)) = pending {
                tokio::select! {
                    biased;
                    _ = pump_cancel.cancelled() => break,
                    _ = async { done_rx.as_mut().unwrap().await }, if done_rx.is_some() => {
                        done_rx = None;
                        draining = true;
                        continue;
                    }
                    answer = &mut *answer_rx => {
                        let (_, path_target) = pending.take().unwrap();
                        let decision = answer.unwrap_or(TuiApproval::Reject);
                        if let Some(atx) = approval_tx.as_ref() {
                            let _ = atx.send(map_approval(decision, path_target)).await;
                        }
                        continue;
                    }
                    maybe = rx.recv() => match maybe {
                        Some(e) => e,
                        None => break,
                    },
                }
            } else {
                tokio::select! {
                    biased;
                    _ = pump_cancel.cancelled() => break,
                    _ = async { done_rx.as_mut().unwrap().await }, if done_rx.is_some() => {
                        done_rx = None;
                        draining = true;
                        continue;
                    }
                    maybe = rx.recv() => match maybe {
                        Some(e) => e,
                        None => break,
                    },
                }
            };

            if handle_event(
                ev,
                &tx,
                &mut last_history,
                &mut streamed_any,
                &mut pending,
                &pump_cancel,
                &approval_tx,
                &mut pending_calls,
            )
            .await
            {
                break;
            }
        }

        // 泵退出后若有未回答的审批，按拒绝收口，避免 core 永远停在 WaitingApproval。
        if pending.is_some() {
            if let Some(atx) = approval_tx.as_ref() {
                let _ = atx
                    .send(ApprovalDecision::Rejected {
                        reason: "界面已退出".into(),
                    })
                    .await;
            }
        }
        let _ = pump_system_prompt;
    });

    let _ = mirror; // 镜像由 core 维护；旧 core 归档比对走 last_history。
    EngineTurnHandle { cancel, pump, run }
}

// =============================================================================
// 测试兼容层：保留旧 run_agent_loop 的 16 参签名
// =============================================================================
//
// B4 删除了 tui.rs 里 669 行手写循环，但 9 个端到端测试仍通过这个函数驱动
// 引擎（喂 ScriptedProvider、断言 AppEvent 序列）。这里提供同签名的薄封装：
// 由传入的 provider 构造最小 Router/HookManager/Config，走同一条
// spawn_engine_turn 事件链，再 await 主任务与事件泵结束。
//
// 这样测试验证的是**真实引擎路径**（含 core 审批/沙箱/压缩），而不是一个
// 平行实现；断言随 core 语义更新（如审批事件顺序）由测试侧承担。

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_agent_loop(
    provider: Arc<dyn ModelProvider>,
    executor: Arc<ToolExecutor>,
    _tools: Vec<sinocode_models::types::ToolDefinition>,
    messages: Vec<ChatMessage>,
    model_name: String,
    _cache_key: String,
    _max_output_tokens: u32,
    max_iterations: usize,
    reasoning_effort: Option<sinocode_models::reasoning_effort::ReasoningEffort>,
    tx: mpsc::UnboundedSender<AppEvent>,
    task_sink: Option<Arc<dyn TaskEventSink>>,
    _task_id: Option<String>,
    steer_queue: Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    _gate: super::PermissionGateSettings,
    sandbox_guard: Option<Arc<RwLock<SandboxGuard>>>,
    _llm_compaction_enabled: bool,
) {
    // 用同一个 provider 建最小路由器（provider 名固定 "test"）。
    let mut router = ModelRouter::new();
    router.add_provider("test".to_string(), provider.clone(), None);
    router.set_default_provider("test".to_string());
    // 模型名作为 user_override，避免自动路由挑到别的模型把脚本响应打乱。
    router.set_user_override(Some(model_name.clone()));

    // 排队插话：沿用旧语义，在本轮开始前转进 soft_interrupt 队列。
    // 测试隔离：把持久化目录指到临时目录，绝不写真实 ~/.sinocode。
    static TEST_SOFT_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    TEST_SOFT_DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("sinocode-tui-b4-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::env::set_var("SINOCODE_SOFT_INTERRUPT_DIR", &dir);
        dir
    });
    // 每次调用用唯一 session_id：soft_interrupt 的队列是进程全局静态，测试
    // 并行跑时若共用同一个 id，别的用例会在迭代边界把这条插话先取走。
    static TEST_SESSION_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sid = format!(
        "tui-engine-test-{}-{}",
        std::process::id(),
        TEST_SESSION_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let session_id = Some(sid.clone());
    if let Ok(mut q) = steer_queue.lock() {
        for text in q.drain(..) {
            sinocode_core::soft_interrupt::queue_soft_interrupt(
                &sid,
                text,
                false,
                sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
            );
        }
    }

    // 旧签名把本轮用户消息放在 messages 末尾；run_turn 会自行推入 user_message，
    // 故这里把它摘出来，避免重复一条空 user 消息。
    let mut messages = messages;
    let user_message = if messages.last().is_some_and(|m| m.role == "user") {
        messages
            .pop()
            .map(|m| m.content.as_text())
            .unwrap_or_default()
    } else {
        String::new()
    };

    // 项目根取执行器的工作目录：审批的 path_allowlist 落盘要落在测试临时目录
    // 而不是仓库根目录（与旧手写循环用 executor.context().working_dir 同口径）。
    let project_root = std::path::PathBuf::from(&executor.context().working_dir);

    let cfg = EngineTurnConfig {
        provider,
        executor,
        router,
        hook_manager: Arc::new(RwLock::new(HookManager::new())),
        config: SinoCodeConfig::default(),
        messages,
        system_prompt: None,
        model_name,
        max_iterations,
        session_id,
        sandbox_guard,
        task_sink,
        project_root,
        subagent_manager: None,
        scheduler: None,
        user_message,
        tx,
        skills_metadata: String::new(),
        reasoning_effort,
        context_snapshot: None,
        context_snapshot_store: None,
        initial_images: Vec::new(),
        goal_condition: None,
        goal_restore_suppressed: false,
        checkpoint_callback: None,
    };
    let handle = spawn_engine_turn(cfg);
    let _ = handle.run.await;
    // 事件泵：主任务结束后 channel 里可能还有尾事件，给一点排空时间。
    let _ = tokio::time::timeout(std::time::Duration::from_millis(300), handle.pump).await;
}

// =============================================================================
// 单元测试：B4 适配层自身的纯逻辑
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::types::{FunctionCall, ToolCall};

    fn user(text: &str) -> ChatMessage {
        ChatMessage::user(text)
    }

    #[test]
    fn map_approval_covers_all_six_tui_decisions() {
        assert!(matches!(
            map_approval(TuiApproval::Once, None),
            ApprovalDecision::Approved
        ));
        assert!(matches!(
            map_approval(TuiApproval::Session, None),
            ApprovalDecision::ApprovedSession
        ));
        assert!(matches!(
            map_approval(TuiApproval::Always, None),
            ApprovalDecision::ApprovedAll
        ));
        assert!(matches!(
            map_approval(TuiApproval::AlwaysCommand("ls".into()), None),
            ApprovalDecision::ApprovedCommand { command } if command == "ls"
        ));
        assert!(matches!(
            map_approval(TuiApproval::Path, Some("E:/p/.env".into())),
            ApprovalDecision::ApprovedWithPath { path_pattern } if path_pattern == "E:/p/.env"
        ));
        assert!(matches!(
            map_approval(TuiApproval::Reject, None),
            ApprovalDecision::Rejected { .. }
        ));
    }

    #[test]
    fn approval_fields_extracts_command_and_grants() {
        let tools = vec![(
            "run_command".to_string(),
            "需要审批".to_string(),
            r#"{"command":"git status"}"#.to_string(),
        )];
        let grants = vec![PermissionGrant {
            can_grant: true,
            path_target: Some("E:/p/.env".to_string()),
        }];
        let (tool, args, reason, path, can_grant, can_persist, command) =
            approval_fields(&tools, &grants);
        assert_eq!(tool, "run_command");
        assert!(args.contains("git status"));
        assert_eq!(reason, "需要审批");
        assert_eq!(path.as_deref(), Some("E:/p/.env"));
        assert!(can_grant);
        assert!(can_persist);
        assert_eq!(command.as_deref(), Some("git status"));
    }

    #[test]
    fn archived_prefix_returns_dropped_head_only() {
        let before = vec![
            user("旧1"),
            ChatMessage::assistant("旧答1"),
            user("新问"),
            ChatMessage::assistant("新答"),
        ];
        let after = vec![
            // 压缩把前两条折成摘要，尾部两条原样保留
            user("新问"),
            ChatMessage::assistant("新答"),
        ];
        let dropped = archived_prefix(&before, &after);
        assert_eq!(dropped.len(), 2);
        assert_eq!(dropped[0].content.as_text(), "旧1");
        assert_eq!(dropped[1].content.as_text(), "旧答1");
    }

    #[test]
    fn archived_prefix_is_empty_when_nothing_dropped() {
        let history = vec![user("a"), ChatMessage::assistant("b")];
        assert!(archived_prefix(&history, &history).is_empty());
    }

    /// 保留段被压缩收尾改写（剥离 `<summary-start>` / 清空 `tool_calls`）时，
    /// 不能再把保留项当归档前缀。
    #[test]
    fn archived_prefix_handles_rewritten_retained_tail() {
        let tc = ToolCall {
            id: "c1".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: "{}".into(),
            },
        };
        let before = vec![
            user("旧问题"),
            ChatMessage::assistant("<summary-start>\n旧总结\n<summary-end>\n收尾正文"),
            ChatMessage::assistant_with_tools("工具前正文", vec![tc]),
            user("本轮任务"),
        ];
        let after = vec![
            ChatMessage::system("[已压缩历史摘要] 旧问题"),
            ChatMessage::assistant("收尾正文"),
            ChatMessage::assistant("工具前正文"),
            user("本轮任务"),
        ];
        let dropped = archived_prefix(&before, &after);
        assert_eq!(dropped.len(), 1, "只归档真正被移除的旧消息");
        assert_eq!(dropped[0].content.as_text(), "旧问题");
    }

    #[tokio::test]
    async fn compaction_event_archives_without_tail_matching() {
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let mut history = vec![user("旧问题"), ChatMessage::assistant("旧回答")];
        let mut streamed = false;
        let mut pending = None;
        let cancel = CancellationToken::new();
        let mut pending_calls = Vec::new();

        handle_event(
            AgentStreamEvent::CompactionPerformed {
                messages_before: 4,
                messages_after: 2,
                summary: None,
                source: Vec::new(),
                archived: vec![
                    sinocode_core::agent::CompactionArchivedMsg::from_displayable(&history)
                        .into_iter()
                        .next()
                        .expect("测试历史非空"),
                ],
                manual: false,
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;

        let mut archived = None;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::MessagesArchived(msgs) = ev {
                archived = Some(msgs);
            }
        }
        let archived = archived.expect("压缩事件必须直接归档被移除的消息");
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].content.as_text(), "旧问题");
    }

    /// 压缩事件的提示类型按 manual 区分：自动 → CompactionNoticeAuto（由 App
    /// 本地补提示消息并随权威历史落盘），手动 → 原有带计数的 CompactionNotice。
    #[tokio::test]
    async fn compaction_event_notice_depends_on_manual_flag() {
        let run = |manual: bool| async move {
            let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
            let mut history = Vec::new();
            let mut streamed = false;
            let mut pending = None;
            let cancel = CancellationToken::new();
            let mut pending_calls = Vec::new();
            handle_event(
                AgentStreamEvent::CompactionPerformed {
                    messages_before: 9,
                    messages_after: 3,
                    summary: None,
                    source: Vec::new(),
                    archived: Vec::new(),
                    manual,
                },
                &tx,
                &mut history,
                &mut streamed,
                &mut pending,
                &cancel,
                &None,
                &mut pending_calls,
            )
            .await;
            let mut events = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                events.push(ev);
            }
            events
        };

        let auto = run(false).await;
        assert!(
            auto.iter()
                .any(|ev| matches!(ev, AppEvent::CompactionNoticeAuto)),
            "自动压缩应通知 App 本地补提示消息: {}",
            auto.len()
        );
        assert!(
            !auto
                .iter()
                .any(|ev| matches!(ev, AppEvent::CompactionNotice(_))),
            "自动压缩不再走旧提示行（避免与权威历史里的提示消息重复）"
        );

        let manual = run(true).await;
        assert!(
            manual.iter().any(|ev| matches!(
                ev,
                AppEvent::CompactionNotice(text) if text.contains("9 → 3")
            )),
            "手动压缩沿用带计数的提示行"
        );
        assert!(
            !manual
                .iter()
                .any(|ev| matches!(ev, AppEvent::CompactionNoticeAuto)),
            "手动压缩不得补自动提示"
        );
    }

    #[tokio::test]
    async fn messages_synced_filters_engine_injected_user_messages() {
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let mut history = Vec::new();
        let mut streamed = false;
        let mut pending = None;
        let cancel = CancellationToken::new();
        let mut pending_calls = Vec::new();

        handle_event(
            AgentStreamEvent::MessagesSynced {
                messages: vec![
                    ChatMessage::system("[已压缩历史摘要] 折叠"),
                    user("真实问题"),
                    ChatMessage::user_injected("<system-reminder>继续</system-reminder>"),
                ],
                archived: Vec::new(),
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;

        let mut synced = None;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::MessagesSynced(msgs) = ev {
                synced = Some(msgs);
            }
        }
        let synced = synced.expect("应回灌权威历史");
        // 展示层只保留真实对话：注入 user 消息被过滤；system（含压缩摘要信封）
        // 也不进 App.messages —— 摘要由 ContextManager 字段 + builder 承载，
        // 跨轮由 `set_messages` 的 rehydrate 重建，留在历史里会重复注入。
        assert_eq!(synced.len(), 1);
        assert_eq!(synced[0].content.as_text(), "真实问题");
    }

    #[test]
    fn same_message_compares_tool_calls() {
        let tc = ToolCall {
            id: "c1".into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: r#"{"path":"a"}"#.into(),
            },
        };
        let a = ChatMessage::assistant_with_tools("x", vec![tc.clone()]);
        let b = ChatMessage::assistant_with_tools("x", vec![tc]);
        assert!(same_message(&a, &b));
        let c = ChatMessage::assistant_with_tools(
            "x",
            vec![ToolCall {
                id: "c1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"b"}"#.into(),
                },
            }],
        );
        assert!(!same_message(&a, &c));
    }

    /// ToolCallResult 事件必须转成带 call_id/正文/工具名的 AppEvent::ToolCallResult，
    /// 否则 TUI 结果卡片（按 call_id 匹配 + diff 解析）拿不到内容、
    /// 轮次完成度量分不清写文件类工具。工具名从 Started 的配对队列取。
    #[tokio::test]
    async fn handle_event_maps_tool_call_result() {
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let mut history = Vec::new();
        let mut streamed = false;
        let mut pending = None;
        let cancel = CancellationToken::new();
        let mut pending_calls: Vec<(String, String)> = vec![("c1".into(), "edit_file".into())];
        let stop = handle_event(
            AgentStreamEvent::ToolCallResult {
                call_id: "c1".into(),
                content: "文件内容".into(),
                success: true,
                duration_ms: 7,
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        assert!(!stop);
        assert!(pending_calls.is_empty(), "配对后应移出待完成队列");
        match rx.recv().await.unwrap() {
            AppEvent::ToolCallResult {
                call_id,
                tool_name,
                success,
                content,
                duration_ms,
            } => {
                assert_eq!(call_id, "c1");
                assert_eq!(tool_name, "edit_file", "工具名从 Started 配对补齐");
                assert!(success);
                assert_eq!(content, "文件内容");
                assert_eq!(duration_ms, 7);
            }
            other => {
                let _ = other;
                panic!("期望 ToolCallResult")
            }
        }
    }

    /// PermissionRequired 必须打开 TUI 审批条，并记住 path_target 供
    /// TuiApproval::Path 映射成 ApprovedWithPath。
    #[tokio::test]
    async fn handle_event_opens_approval_bar() {
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let mut history = Vec::new();
        let mut streamed = false;
        let mut pending = None;
        let cancel = CancellationToken::new();
        let mut pending_calls: Vec<(String, String)> = Vec::new();
        handle_event(
            AgentStreamEvent::PermissionRequired {
                tools: vec![(
                    "read_file".into(),
                    "需要审批".into(),
                    r#"{"path":"a"}"#.into(),
                )],
                grants: vec![PermissionGrant {
                    can_grant: false,
                    path_target: Some("E:/p/.env".into()),
                }],
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        assert!(pending.is_some());
        match rx.recv().await.unwrap() {
            AppEvent::ApprovalRequired { path_target, .. } => {
                assert_eq!(path_target.as_deref(), Some("E:/p/.env"));
            }
            other => {
                let _ = other;
                panic!("期望 ApprovalRequired")
            }
        }
    }

    /// B5 全量复查：ApprovalRequired（风险审批）不带 grants，旧代码用
    /// `unwrap_or_default()` 把所有批准键都禁用了，审批条成为死条。修复后
    /// can_grant / can_persist_allow 必须为 true。
    #[tokio::test]
    async fn risk_approval_keeps_approve_keys_enabled() {
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let mut history = Vec::new();
        let mut streamed = false;
        let mut pending = None;
        let cancel = CancellationToken::new();
        let mut pending_calls: Vec<(String, String)> = Vec::new();
        handle_event(
            AgentStreamEvent::ApprovalRequired {
                tools: vec![(
                    "run_command".into(),
                    "High".into(),
                    r#"{"command":"ls"}"#.into(),
                )],
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        match rx.recv().await.unwrap() {
            AppEvent::ApprovalRequired {
                can_grant,
                can_persist_allow,
                command_target,
                ..
            } => {
                assert!(can_grant, "[y]/[a] 必须可用");
                assert!(can_persist_allow, "[s]/[c] 必须可用");
                assert_eq!(command_target.as_deref(), Some("ls"));
            }
            other => {
                let _ = other;
                panic!("期望 ApprovalRequired")
            }
        }
    }

    /// 推理边界要透出给 TUI：插话锚点靠它知道「回复在飞、还没落进 messages」。
    #[tokio::test]
    async fn inference_start_is_forwarded_for_interjection_anchor() {
        let cancel = CancellationToken::new();
        let mut pending_calls: Vec<(String, String)> = Vec::new();
        let mut streamed = false;
        let mut history = Vec::new();
        let mut pending = None;
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        handle_event(
            AgentStreamEvent::InferenceStart {
                model_name: None,
                iteration: 1,
                created_at: None,
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        assert!(
            matches!(rx.try_recv(), Ok(AppEvent::InferenceStarted)),
            "InferenceStart 必须映射成 AppEvent::InferenceStarted"
        );
    }

    /// 工具轮（has_tool_calls=true）只发 StreamDone，不发 InferenceComplete：
    /// 后者会让 App 提前把 is_generating 置 false、卡片全丢。收尾轮才发。
    #[tokio::test]
    async fn inference_complete_only_ends_turn_on_final_reply() {
        let cancel = CancellationToken::new();
        let mut pending_calls: Vec<(String, String)> = Vec::new();
        let mut streamed = false;
        let mut history = Vec::new();
        let mut pending = None;

        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        handle_event(
            AgentStreamEvent::InferenceComplete {
                content: String::new(),
                has_tool_calls: true,
                prompt_tokens: None,
                completion_tokens: None,
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: None,
                context_usage_ratio: None,
                context_capacity: None,
                model_name: None,
                created_at: None,
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert_eq!(events.len(), 1, "工具轮只应有 StreamDone");
        assert!(matches!(events[0], AppEvent::StreamDone));
        assert!(!events
            .iter()
            .any(|e| matches!(e, AppEvent::InferenceComplete { .. })));

        let (tx2, mut rx2) = mpsc::unbounded_channel::<AppEvent>();
        handle_event(
            AgentStreamEvent::InferenceComplete {
                content: "收尾".into(),
                has_tool_calls: false,
                prompt_tokens: None,
                completion_tokens: None,
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: None,
                context_usage_ratio: None,
                context_capacity: None,
                model_name: None,
                created_at: None,
            },
            &tx2,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        let mut events = Vec::new();
        while let Ok(ev) = rx2.try_recv() {
            events.push(ev);
        }
        assert!(events
            .iter()
            .any(|e| matches!(e, AppEvent::InferenceComplete { .. })));
    }

    /// 回归：Token → StateChanged(Inferring→Deciding) → InferenceComplete(完整正文)
    /// 不得把同一段非思考正文输出两遍。TUI 以 `streamed` 标志为准：StateChanged
    /// 被忽略不打断流式状态，收尾 InferenceComplete 在已流式时空载。
    #[tokio::test]
    async fn state_changed_between_token_and_inference_complete_does_not_duplicate() {
        let cancel = CancellationToken::new();
        let mut pending_calls: Vec<(String, String)> = Vec::new();
        let mut streamed = false;
        let mut history = Vec::new();
        let mut pending = None;
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

        handle_event(
            AgentStreamEvent::Token("完整正文".into()),
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        handle_event(
            AgentStreamEvent::StateChanged {
                from: sinocode_core::AgentState::Inferring,
                to: sinocode_core::AgentState::Deciding,
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        handle_event(
            AgentStreamEvent::InferenceComplete {
                content: "完整正文".into(),
                has_tool_calls: false,
                prompt_tokens: None,
                completion_tokens: None,
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: None,
                context_usage_ratio: None,
                context_capacity: None,
                model_name: None,
                created_at: None,
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        let tokens = events
            .iter()
            .filter(|e| matches!(e, AppEvent::StreamToken(_)))
            .count();
        assert_eq!(tokens, 1, "正文 token 只应输出一次");
        let complete = events.iter().find_map(|e| match e {
            AppEvent::InferenceComplete { content, .. } => Some(content.clone()),
            _ => None,
        });
        assert_eq!(
            complete.as_deref(),
            Some(""),
            "已流式输出时收尾 InferenceComplete 必须空载，防止气泡重复"
        );
    }

    /// 子代理批次/后台命令派发瞬间 core 发的是**占位** ToolExecuted
    /// （`async_pending=true`）：不得映射成 ToolCallResult（会让 TUI 误标
    /// 「执行完成」并提前定格「已完成」轮次），须改发 AsyncToolDispatched；
    /// 真实结果回填（`async_pending=false`）才走 ToolCallResult。
    #[tokio::test]
    async fn tool_executed_splits_async_placeholder_from_backfill() {
        let cancel = CancellationToken::new();
        let mut pending_calls: Vec<(String, String)> =
            vec![("call-1".into(), "run_subagents_parallel".into())];
        let mut streamed = false;
        let mut history = Vec::new();
        let mut pending = None;

        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        handle_event(
            AgentStreamEvent::ToolExecuted {
                call_id: Some("call-1".into()),
                tool_name: "run_subagents_parallel".into(),
                result: "已派出 2 个子代理并行执行".into(),
                is_error: false,
                async_pending: true,
                details: None,
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        let ev = rx.try_recv().expect("占位应发 AsyncToolDispatched");
        match &ev {
            AppEvent::AsyncToolDispatched {
                call_id,
                tool_name,
                placeholder,
            } => {
                assert_eq!(call_id, "call-1");
                assert_eq!(tool_name, "run_subagents_parallel");
                assert!(placeholder.contains("子代理"));
            }
            _ => panic!("占位应只发 AsyncToolDispatched，不应发其他事件"),
        }
        assert!(rx.try_recv().is_err(), "占位只应发一个事件");
        assert!(pending_calls.is_empty(), "占位应消耗 FIFO 队列里的 call_id");

        // 回填：真实结果自带 call_id（v1.0.633）。占位阶段已消费 FIFO，
        // 若回填退化为空串，TUI 的 `async_inflight` 永远清不掉。
        let (tx2, mut rx2) = mpsc::unbounded_channel::<AppEvent>();
        handle_event(
            AgentStreamEvent::ToolExecuted {
                call_id: Some("call-1".into()),
                tool_name: "run_subagents_parallel".into(),
                result: "子代理结果".into(),
                is_error: false,
                async_pending: false,
                details: None,
            },
            &tx2,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        let ev = rx2.try_recv().expect("回填应发 ToolCallResult");
        match ev {
            AppEvent::ToolCallResult {
                call_id,
                ref tool_name,
                ref content,
                ..
            } => {
                assert_eq!(call_id, "call-1", "回填必须带真实 call_id");
                assert_eq!(tool_name, "run_subagents_parallel");
                assert_eq!(content, "子代理结果");
            }
            _ => panic!("回填应发 ToolCallResult，不应发其他事件"),
        }
        assert!(rx2.try_recv().is_err(), "回填只应发一个事件");
    }

    /// v1.0.633：回填自带 call_id 时不得从 FIFO 顶掉其它在飞调用；
    /// 无 id 的旧事件源仍按 FIFO 配对（并发批次兼容）。
    #[tokio::test]
    async fn tool_executed_call_id_does_not_consume_unrelated_fifo_entry() {
        let cancel = CancellationToken::new();
        let mut pending_calls: Vec<(String, String)> =
            vec![("other-call".into(), "read_file".into())];
        let mut streamed = false;
        let mut history = Vec::new();
        let mut pending = None;

        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        handle_event(
            AgentStreamEvent::ToolExecuted {
                call_id: Some("batch-1".into()),
                tool_name: "run_subagents_parallel".into(),
                result: "批次结果".into(),
                is_error: false,
                async_pending: false,
                details: None,
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        match rx.try_recv().expect("回填应发 ToolCallResult") {
            AppEvent::ToolCallResult { call_id, .. } => assert_eq!(call_id, "batch-1"),
            _ => panic!("回填应发 ToolCallResult"),
        }
        assert_eq!(
            pending_calls,
            vec![("other-call".to_string(), "read_file".to_string())],
            "带 id 的回填不得消费无关的 FIFO 条目"
        );
    }

    /// 子代理运行期进展必须回灌给 TUI：此前 `Subagent*` 被 `_ => {}` 静默
    /// 丢弃，TUI 上完全看不到子代理在工作（2026-12-20 用户反馈）。
    /// 步骤事件 → `SubagentStep`（底部面板建行/更新），
    /// 完成事件 → `SubagentFinished`（移除该行）。
    #[tokio::test]
    async fn subagent_step_and_progress_reach_app() {
        let cancel = CancellationToken::new();
        let mut streamed = false;
        let mut history = Vec::new();
        let mut pending = None;
        let mut pending_calls = Vec::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

        handle_event(
            AgentStreamEvent::SubagentStep {
                name: "explore-1".into(),
                completed: 1,
                total: 3,
                action: "read_file src/a.rs".into(),
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        match rx.try_recv().expect("步骤事件应映射为 SubagentStep") {
            AppEvent::SubagentStep {
                name,
                action,
                completed,
                total,
            } => {
                assert_eq!(name, "explore-1");
                assert_eq!(action, "read_file src/a.rs");
                assert_eq!((completed, total), (1, 3));
            }
            _ => panic!("步骤事件应映射为 AppEvent::SubagentStep"),
        }

        handle_event(
            AgentStreamEvent::SubagentProgress {
                name: "explore-1".into(),
                completed: 1,
                total: 3,
                success: true,
                detail: "完成".into(),
            },
            &tx,
            &mut history,
            &mut streamed,
            &mut pending,
            &cancel,
            &None,
            &mut pending_calls,
        )
        .await;
        match rx.try_recv().expect("完成事件应映射为 SubagentFinished") {
            AppEvent::SubagentFinished { name } => assert_eq!(name, "explore-1"),
            _ => panic!("完成事件应映射为 AppEvent::SubagentFinished"),
        }
    }
}
