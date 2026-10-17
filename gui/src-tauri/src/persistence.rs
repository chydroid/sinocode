// =============================================================================
// 会话持久化（快照落盘 / 事件过滤 / 导出）
// =============================================================================

use std::sync::Arc;

use tauri::Emitter;
use tokio::sync::RwLock;

use sinocode_core::agent::AgentStreamEvent;
use sinocode_core::session_store::SessionStore;
use sinocode_models::types::ChatMessage as ModelChatMessage;

use crate::events::build_agent_event_data;
use crate::state::AppState;

/// 构建并保存当前会话的增量快照（周期保存 / 停止推理 / 最终保存复用）
///
/// 从共享状态读取当前消息与已收集事件，合并已有会话元数据（title/created_at/config）
/// 后写入持久化存储。这样在 Agent 长时间运行期间发生断电或进程被杀时，
/// 已产生的消息与工具调用事件不会丢失，重启后可恢复。
///
/// 事件持久化策略：剔除仅用于流式/账本、对「重开应用后重建对话」无独立价值的
/// 高频事件（`StateChanged` 状态变更、`Token` 流式增量、`CommandOutput` 命令输出、
/// `RuleTriggered` 规则日志、`StreamKeepalive` 心跳），其余事件（用户消息、
/// InferenceComplete 完整正文、Thinking 推理、工具调用、任务总结、计划/审查/简化、
/// 会话统计、任务步骤等）原样保留，保证重开应用后对话仍结构完整、可读。
///
/// Token 的最终文本已由 `InferenceComplete.content` 完整承载，剔除 Token 不影响正文；
/// 状态变更、命令输出、规则日志、心跳对 UI 重建均无关。若全部落盘会使单个会话 JSON 膨胀
/// 到数百 MB，导致启动 `get_session` 全量反序列化耗时数分钟、UI 假死。
/// 过滤规则与 core 的 `AgentStreamEvent::should_persist()` 一致，二者共用保证一致。
pub(crate) fn clean_persist_events(events: Vec<AgentStreamEvent>) -> Vec<AgentStreamEvent> {
    events
        .into_iter()
        .filter(|ev| ev.should_persist())
        .collect()
}

/// 过滤掉不应作为聊天历史展示/持久化的消息（v1.0.326）。
///
/// - session-context 信封：host 注入模型的临时运行态上下文（role=user 仅用于
///   前缀缓存对齐），不是用户发言；旧版本曾把它落盘，重开会话会显示成一条
///   "用户消息"并打乱顺序，加载历史时必须剔除。
pub(crate) fn clean_chat_messages(messages: Vec<ModelChatMessage>) -> Vec<ModelChatMessage> {
    messages
        .into_iter()
        .filter(|m| {
            // few-shot 教学消息由 step_build_prompt 每轮重新注入，绝不能落盘进会话历史：
            // 否则恢复会话后会出现「历史里一份 + 每轮新注入一份」的重复传输，
            // 且教学示例的工具名可能已过时（如已删除的 grep_search），会误导模型。
            if m.name.as_deref() == Some("fewshot") {
                return false;
            }
            match &m.content {
                sinocode_models::types::MessageContent::Text(s) => {
                    !sinocode_core::session_context::is_content(s)
                }
                _ => true,
            }
        })
        .collect()
}

/// 后台压缩超大历史会话文件
///
/// 历史版本曾将海量 `StateChanged` 事件无上限持久化，导致某些会话 JSON 膨胀到数百 MB，
/// 使 `get_session`/`get_dashboard_stats` 启动时全量反序列化耗时数分钟、UI 假死。
/// 该函数在启动后台异步执行，复用 core 的 `compact_oversized` 对超过阈值大小的文件
/// 剔除 `StateChanged` 后重写，从而把存量超大文件压缩回合理体积。运行在 tokio 线程而非
/// UI 线程，不阻塞窗口交互。
const COMPACT_SESSION_SIZE_THRESHOLD: u64 = 5 * 1024 * 1024; // 5MB 以上的会话文件疑似事件账本膨胀，需要压缩
pub(crate) async fn compact_large_session_files(
    store: Arc<SessionStore>,
    _sessions_dir: &std::path::Path,
) {
    match store
        .compact_oversized(COMPACT_SESSION_SIZE_THRESHOLD)
        .await
    {
        Ok(compacted) => {
            if !compacted.is_empty() {
                tracing::info!("已后台压缩超大历史会话: {}", compacted.join(", "));
            }
        }
        Err(e) => tracing::warn!("后台压缩超大历史会话失败: {}", e),
    }
}

#[allow(clippy::too_many_arguments)]
/// 单次 Agent 运行的持久化防覆盖守卫（v1.0.326）。
///
/// 真实事故（2026-09-17 22:14 会话）：event_consume task 每 2 秒的周期快照与
/// agent_run task 的「最终保存」并发——周期快照先 clone 了「仅 4 条历史 user」的
/// 旧消息，最终保存写入完整 116 条后，周期快照才执行完 save_data，用旧数据覆盖了
/// 新文件，导致任务完成后会话里只剩 user 消息（1 分多钟后的另一次保存才恢复）。
///
/// 防护：本轮运行的所有保存点共用一把锁串行化，且周期快照在锁内确认运行未结束；
/// 运行一旦结束（finished=true），残留的 Running 快照直接放弃，最终保存必为最后写入。
#[derive(Default)]
pub(crate) struct RunSaveGuard {
    finished: std::sync::atomic::AtomicBool,
    lock: tokio::sync::Mutex<()>,
}

impl RunSaveGuard {
    /// 标记本轮运行已结束（最终/失败保存前置位）
    pub(crate) fn mark_finished(&self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)] // 快照落盘需要会话/消息/事件/状态等多方只读视图，逐个拆包会割裂调用点
pub(crate) async fn persist_session_snapshot(
    session_store: Arc<SessionStore>,
    session_id: &str,
    current_messages: Arc<RwLock<Vec<ModelChatMessage>>>,
    events: Arc<RwLock<Vec<AgentStreamEvent>>>,
    status: sinocode_core::session::SessionStatus,
    interrupt_reason: Option<String>,
    context_snapshot: Option<Arc<RwLock<Option<sinocode_core::context::ContextSnapshot>>>>,
    iteration_count: usize,
    tool_call_decisions: std::collections::HashMap<String, String>,
    save_guard: Option<&RunSaveGuard>,
    // v1.0.438：当前项目根（规范化后），写入 SessionData 供对话历史按项目隔离。
    // 由调用方从 state 读取后传入 —— 本函数刻意不持有 state 以免扩大依赖面。
    project_root: Option<String>,
) {
    // 与本轮运行的其它保存点互斥；无守卫的外部保存点（中断/切会话）不参与互斥
    let _guard_lock = if let Some(g) = save_guard {
        Some(g.lock.lock().await)
    } else {
        None
    };
    // 运行已结束后的残留 Running 快照必须放弃，避免覆盖最终保存
    if save_guard.is_some_and(|g| {
        status == sinocode_core::session::SessionStatus::Running
            && g.finished.load(std::sync::atomic::Ordering::Acquire)
    }) {
        tracing::debug!(
            "会话 {} 的运行已结束，放弃过期的周期快照保存（status=Running）",
            session_id
        );
        return;
    }
    let now = chrono::Utc::now();
    // 锁内读取消息/事件快照，确保「检查 finished → clone → 写盘」之间不被最终保存插入
    let messages_snapshot = current_messages.read().await.clone();
    let events_snapshot = events.read().await.clone();

    // v1.0.326：剔除 host 临时注入、不属于聊天历史的消息（session-context 信封等）
    let messages_snapshot: Vec<ModelChatMessage> = clean_chat_messages(messages_snapshot);
    // R11-F12: load 失败时记录日志而非静默吞没
    let existing = match session_store.load(session_id).await {
        Ok(d) => Some(d),
        Err(e) => {
            tracing::warn!("加载会话数据失败（将使用空元数据）: {}", e);
            None
        }
    };

    // 读取上下文快照：优先从参数中获取，否则使用已存在的快照
    let ctx_snapshot = if let Some(ctx_lock) = context_snapshot {
        let ctx = ctx_lock.read().await;
        ctx.clone()
    } else {
        existing.as_ref().and_then(|d| d.context_snapshot.clone())
    };

    let session_data = sinocode_core::session_store::SessionData {
        id: session_id.to_string(),
        title: existing.as_ref().and_then(|d| d.title.clone()),
        created_at: existing.as_ref().map(|d| d.created_at).unwrap_or(now),
        updated_at: now,
        status,
        config: existing
            .as_ref()
            .map(|d| d.config.clone())
            .unwrap_or_default(),
        messages: messages_snapshot,
        snapshots: existing
            .as_ref()
            .map(|d| d.snapshots.clone())
            .unwrap_or_default(),
        snapshot_index: existing.as_ref().map(|d| d.snapshot_index).unwrap_or(0),
        events: if events_snapshot.is_empty() {
            None
        } else {
            Some(clean_persist_events(events_snapshot))
        },
        parent_session_id: existing.as_ref().and_then(|d| d.parent_session_id.clone()),
        agent_loop_state: None,
        model: existing.as_ref().and_then(|d| d.model.clone()),
        interrupt_reason,
        context_snapshot: ctx_snapshot,
        iteration_count,
        tool_call_decisions,
        // P1-2：增量保存时保留 rewind undo 快照，避免保存动作清空可撤销状态
        rewind_undo_snapshot: existing
            .as_ref()
            .and_then(|d| d.rewind_undo_snapshot.clone()),
        // v1.0.438：已有会话沿用其原项目（会话不应因切换项目而「搬家」）；
        // 新会话写入当前项目。
        project_root: existing
            .as_ref()
            .and_then(|d| d.project_root.clone())
            .or(project_root),
    };
    if let Err(e) = session_store.save_data(&session_data).await {
        tracing::warn!("保存会话快照失败: {}", e);
    }
}

/// 发送消息并获取流式响应
///
/// 通过 AgentLoop 驱动完整的 Agent 循环：
/// 推理 → 工具调用 → 审批 → 响应。
/// 事件通过 Tauri 的 emit 推送到前端。
/// 发送系统消息事件到前端（R-FIX-2026-10-12）
///
/// 斜杠系统命令（/clear /save /export /rewind /undo /redo /compact）的执行结果
/// 经 `agent-event` 通道以 `System` 事件推送到对话界面，渲染为灰色信息框。
pub(crate) fn emit_system_event(app_handle: &tauri::AppHandle, session_id: &str, text: String) {
    let event = sinocode_core::agent::AgentStreamEvent::System(text);
    let data = build_agent_event_data(session_id, &event);
    let _ = app_handle.emit("agent-event", &data);
}

/// 把当前 current_messages 全量持久化到会话存储（load-merge-save，保留元数据）
///
/// 与 send_message 开头的增量持久化同构；供 /clear /save 等系统命令强制落盘。
pub(crate) async fn persist_messages_now(state: tauri::State<'_, Arc<AppState>>, session_id: &str) {
    let messages_snapshot = state.current_messages.read().await.clone();
    let now = chrono::Utc::now();
    let existing_data = state.session_store.load(session_id).await.ok();
    let created_at = existing_data.as_ref().map(|d| d.created_at).unwrap_or(now);
    let mut session_config = existing_data
        .as_ref()
        .map(|d| d.config.clone())
        .unwrap_or_default();
    session_config.root_path = state.config.read().await.general.project_root.clone();
    let session_data = sinocode_core::session_store::SessionData {
        id: session_id.to_string(),
        title: existing_data.as_ref().and_then(|d| d.title.clone()),
        created_at,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::Completed,
        config: session_config,
        messages: messages_snapshot,
        snapshots: existing_data
            .as_ref()
            .map(|d| d.snapshots.clone())
            .unwrap_or_default(),
        snapshot_index: existing_data
            .as_ref()
            .map(|d| d.snapshot_index)
            .unwrap_or(0),
        events: existing_data.as_ref().and_then(|d| d.events.clone()),
        parent_session_id: existing_data
            .as_ref()
            .and_then(|d| d.parent_session_id.clone()),
        agent_loop_state: existing_data
            .as_ref()
            .and_then(|d| d.agent_loop_state.clone()),
        model: existing_data.as_ref().and_then(|d| d.model.clone()),
        interrupt_reason: None,
        context_snapshot: state.context_snapshot.read().await.clone(),
        iteration_count: *state.current_iteration_count.read().await,
        tool_call_decisions: state.current_tool_call_decisions.read().await.clone(),
        rewind_undo_snapshot: existing_data
            .as_ref()
            .and_then(|d| d.rewind_undo_snapshot.clone()),
        project_root: existing_data.as_ref().and_then(|d| d.project_root.clone()),
    };
    if let Err(e) = state.session_store.save_data(&session_data).await {
        tracing::warn!("持久化会话失败: {}", e);
    }
}

/// 导出当前会话到 `~/.sinocode/exports/`（R-FIX-2026-10-12，/export 命令）
///
/// 默认 Markdown；参数含 `--json` / `json` 时导出 JSON。返回导出文件路径。
pub(crate) async fn export_session_to_file(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: &str,
    args: &str,
) -> Result<String, String> {
    let as_json = args
        .split_whitespace()
        .any(|a| a == "--json" || a.eq_ignore_ascii_case("json"));
    let messages = state.current_messages.read().await.clone();
    let home = dirs::home_dir().ok_or("无法获取用户主目录")?;
    let dir = home.join(".sinocode").join("exports");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建导出目录失败: {}", e))?;
    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let (content, ext) = if as_json {
        (
            serde_json::to_string_pretty(&messages).map_err(|e| e.to_string())?,
            "json",
        )
    } else {
        let mut md = format!(
            "# 会话导出\n\n- 会话 ID: {}\n- 导出时间: {}\n\n---\n\n",
            session_id,
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        for m in &messages {
            let role = m.role.as_str();
            if role == "tool" {
                continue; // 工具消息噪音大，导出时跳过
            }
            let label = match role {
                "user" => "用户",
                "assistant" => "助手",
                other => other,
            };
            md.push_str(&format!(
                "## {}\n\n{}\n\n---\n\n",
                label,
                m.content.as_text()
            ));
        }
        (md, "md")
    };
    let path = dir.join(format!("{}_{}.{}", session_id, ts, ext));
    std::fs::write(&path, content).map_err(|e| format!("写入导出文件失败: {}", e))?;
    Ok(path.to_string_lossy().to_string())
}
