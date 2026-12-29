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

/// 会话中「运行中 Agent 的实时历史镜像」槽位类型。
///
/// 槽位为空 = 当前没有正在运行的轮次（或刚正常结束）；为 Some 时指向那一轮
/// AgentLoop 内部 `messages` 的实时副本。
pub(crate) type AgentMessagesMirrorSlot = Arc<RwLock<Option<Arc<RwLock<Vec<ModelChatMessage>>>>>>;

/// 把「被中止那一轮」的实时历史回填到 `current_messages`，返回是否发生了回填。
///
/// 背景：`current_messages` 只在一轮**正常结束**时由 `agent.run()` 的返回值覆盖
/// （见 send_message 的完成分支）。若一轮在推理途中被打断——用户插话触发
/// `abort()`、点停止、或 Agent 外层超时——本轮已执行的工具调用与结果会随
/// AgentLoop 一起被丢弃，`current_messages` 仍停留在本轮开始前的状态。
/// 用户下一句"继续"时，模型看到的上下文直接少了整轮进度（实测从 32K token
/// 退回 5.7K），自然"不记得前面的任务"。
///
/// AgentLoop 每轮构建 Prompt 前会把内部历史同步进镜像，这里把它取回替换历史。
/// 只在镜像存在时生效；正常结束的轮次会清空镜像，因此不会覆盖最终回复。
pub(crate) async fn restore_history_from_mirror(
    current_messages: &Arc<RwLock<Vec<ModelChatMessage>>>,
    mirror_slot: &AgentMessagesMirrorSlot,
) -> bool {
    let Some(mirror) = mirror_slot.write().await.take() else {
        return false;
    };
    let live = mirror.read().await.clone();
    if live.is_empty() {
        return false;
    }
    // 与最终保存同口径清洗：剔除 few-shot 教学消息与 session-context 信封；
    // 另外剔除 system 消息（每轮由 step_build_prompt 重建，不能落进聊天历史）。
    let cleaned: Vec<ModelChatMessage> = clean_chat_messages(live)
        .into_iter()
        .filter(|m| m.role != "system")
        .collect();
    if cleaned.is_empty() {
        return false;
    }
    let count = cleaned.len();
    let mut msgs = current_messages.write().await;
    msgs.clear();
    msgs.extend(cleaned);
    tracing::info!("已回填被中止轮次的实时历史：{} 条消息", count);
    true
}

/// 读取实时历史镜像的**只读**副本（不清空槽位），供周期快照使用。
///
/// 背景：`current_messages` 只在一轮正常结束时由 `agent.run()` 返回值覆盖，
/// 因此运行中的周期快照长期停留在本轮开始前的历史 —— 实测一轮 33 次迭代、
/// 100+ 工具调用跑完之前，会话文件里的 `messages` 仍是 51 条旧消息，重开
/// 应用/切换会话后本轮进度全部缺失（事件还在，但对话历史断档）。
///
/// 返回 `None` 表示当前没有运行中的镜像，调用方沿用自己的消息视图。
pub(crate) async fn messages_snapshot_from_mirror(
    mirror_slot: &AgentMessagesMirrorSlot,
) -> Option<Vec<ModelChatMessage>> {
    let mirror = mirror_slot.read().await.clone()?;
    let live = mirror.read().await.clone();
    if live.is_empty() {
        return None;
    }
    let cleaned: Vec<ModelChatMessage> = clean_chat_messages(live)
        .into_iter()
        .filter(|m| m.role != "system")
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// 丢弃实时历史镜像。
///
/// 用于**整段替换** `current_messages` 的场景（切换会话、新建会话、回退轮次、
/// 切换项目根目录、手动压缩）。这些场景下旧镜像属于被丢弃的历史，若残留，
/// 下一次 `send_message` 会把被替换掉的内容又回填回来。
pub(crate) async fn discard_messages_mirror(mirror_slot: &AgentMessagesMirrorSlot) {
    *mirror_slot.write().await = None;
}

/// 本轮正常结束：清空镜像槽位。
///
/// 用 `Arc::ptr_eq` 确认槽里仍是「这一轮」的镜像再清，避免与下一轮
/// 的安装竞争时误清新句柄。
pub(crate) async fn clear_messages_mirror(
    mirror_slot: &AgentMessagesMirrorSlot,
    this_turn: &Arc<RwLock<Vec<ModelChatMessage>>>,
) {
    let mut slot = mirror_slot.write().await;
    if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, this_turn)) {
        *slot = None;
    }
}

/// 后台压缩超大历史会话文件
///
/// 历史版本曾将海量 `StateChanged` 事件无上限持久化，导致某些会话 JSON 膨胀到数百 MB，
/// 使 `get_session`/`get_dashboard_stats` 启动时全量反序列化耗时数分钟、UI 假死。
/// 该函数在启动后台异步执行，复用 core 的 `compact_oversized` 对超过阈值大小的文件
/// 剔除 `StateChanged` 后重写，从而把存量超大文件压缩回合理体积。运行在 tokio 线程而非
/// UI 线程，不阻塞窗口交互。
#[cfg(test)]
mod mirror_tests {
    use super::*;

    /// 中止（插话/停止/超时）后必须把实时镜像回填进会话历史，
    /// 并剔除 system 消息；镜像为空时不得清空既有历史。
    #[tokio::test]
    async fn restore_history_from_mirror_replaces_stale_history() {
        let current = Arc::new(RwLock::new(vec![ModelChatMessage::user(
            "旧历史".to_string(),
        )]));
        let live = Arc::new(RwLock::new(vec![
            ModelChatMessage::user("重新打包发布".to_string()),
            ModelChatMessage::assistant("开始执行".to_string()),
            ModelChatMessage::user("工具结果：Cargo.toml 已改".to_string()),
            ModelChatMessage::system("每轮重建的系统消息".to_string()),
        ]));
        let slot: AgentMessagesMirrorSlot = Arc::new(RwLock::new(Some(live)));

        let restored = restore_history_from_mirror(&current, &slot).await;
        assert!(restored, "镜像存在时应发生回填");

        let got = current.read().await.clone();
        assert_eq!(got.len(), 3, "应保留 3 条真实对话消息并剔除 system");
        assert_eq!(got[0].content.as_text(), "重新打包发布");
        assert_eq!(
            got[2].content.as_text(),
            "工具结果：Cargo.toml 已改",
            "本轮已产生的工具结果必须保留，否则模型'不记得前面的任务'"
        );
        assert!(
            slot.read().await.is_none(),
            "回填后镜像槽位应清空，避免重复回填"
        );
    }

    #[tokio::test]
    async fn restore_history_keeps_existing_when_mirror_missing() {
        let current = Arc::new(RwLock::new(vec![ModelChatMessage::user(
            "已有历史".to_string(),
        )]));
        let slot: AgentMessagesMirrorSlot = Arc::new(RwLock::new(None));

        let restored = restore_history_from_mirror(&current, &slot).await;
        assert!(!restored, "无镜像（轮次正常结束）时不应回填");
        assert_eq!(current.read().await.len(), 1, "既有历史必须原样保留");
    }

    /// 正常结束清空镜像必须校验句柄归属，不能误清下一轮的新镜像。
    #[tokio::test]
    async fn clear_messages_mirror_only_clears_own_handle() {
        let this_turn = Arc::new(RwLock::new(Vec::<ModelChatMessage>::new()));
        let next_turn = Arc::new(RwLock::new(Vec::<ModelChatMessage>::new()));
        let slot: AgentMessagesMirrorSlot = Arc::new(RwLock::new(Some(next_turn.clone())));

        clear_messages_mirror(&slot, &this_turn).await;
        assert!(
            slot.read().await.is_some(),
            "槽里已是下一轮的句柄时不得清空"
        );

        let slot2: AgentMessagesMirrorSlot = Arc::new(RwLock::new(Some(this_turn.clone())));
        clear_messages_mirror(&slot2, &this_turn).await;
        assert!(slot2.read().await.is_none(), "归属本轮时应清空");
    }

    /// 周期快照：只读取镜像、不清空槽位，且剔除 system 消息。
    #[tokio::test]
    async fn messages_snapshot_from_mirror_is_readonly_and_filtered() {
        let live = Arc::new(RwLock::new(vec![
            ModelChatMessage::user("任务：打包发布".to_string()),
            ModelChatMessage::assistant("执行中".to_string()),
            ModelChatMessage::system("每轮重建的系统消息".to_string()),
        ]));
        let slot: AgentMessagesMirrorSlot = Arc::new(RwLock::new(Some(live)));

        let snapshot = messages_snapshot_from_mirror(&slot).await.unwrap();
        assert_eq!(snapshot.len(), 2, "应剔除 system 消息");
        assert_eq!(snapshot[0].content.as_text(), "任务：打包发布");
        assert!(slot.read().await.is_some(), "只读快照不得清空镜像槽位");
        assert_eq!(
            messages_snapshot_from_mirror(&slot).await.unwrap().len(),
            2,
            "可重复读取，供每 2 秒周期快照使用"
        );

        let empty_slot: AgentMessagesMirrorSlot = Arc::new(RwLock::new(None));
        assert!(
            messages_snapshot_from_mirror(&empty_slot).await.is_none(),
            "无镜像时应返回 None，调用方沿用 current_messages"
        );
    }
}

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
    /// 自上次成功周期快照以来的「可持久化状态变更」版本号。
    ///
    /// 周期快照每 2 秒触发一次，但大部分 tick 之间模型只是在慢慢吐 token
    /// （Token 事件明确不落盘、`current_messages` 只在迭代边界变化）。此前每次
    /// tick 都无条件做 `load()` 全文件反序列化 + 两次全历史 clone + 整会话
    /// `to_string` + `.bak` 拷贝 + `sync_all` + JSONL 逐消息重序列化，长任务里
    /// 是数量级最大的一块固定税。用版本号把「没有新状态」的 tick 变成 O(1)
    /// 的原子读，只有真正有变更时才落盘；崩溃恢复语义不变（变更仍 ≤2s 落盘）。
    dirty_version: std::sync::atomic::AtomicU64,
    /// 最近一次成功快照对应的版本号。
    saved_version: std::sync::atomic::AtomicU64,
}

impl RunSaveGuard {
    /// 标记本轮运行已结束（最终/失败保存前置位）
    pub(crate) fn mark_finished(&self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 记录一次可持久化状态变更（消息推进 / 可落盘事件到达）。
    pub(crate) fn mark_dirty(&self) {
        self.dirty_version
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// 是否有尚未落盘的变更。
    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty_version
            .load(std::sync::atomic::Ordering::Acquire)
            != self
                .saved_version
                .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 一次快照成功写入后推进水位（取调用时刻的版本号，期间新增变更留到下次）。
    pub(crate) fn mark_saved(&self) {
        let v = self
            .dirty_version
            .load(std::sync::atomic::Ordering::Acquire);
        self.saved_version
            .store(v, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(test)]
mod save_guard_tests {
    use super::RunSaveGuard;

    #[test]
    fn dirty_gate_skips_only_when_no_change_since_last_save() {
        let g = RunSaveGuard::default();
        assert!(!g.is_dirty(), "初始水位一致，不应触发快照");

        g.mark_dirty();
        assert!(g.is_dirty(), "可持久化事件到达后必须置脏");
        g.mark_dirty();
        g.mark_saved();
        assert!(!g.is_dirty(), "成功快照后应清空脏标记");

        // 快照期间又来了新事件：水位取的是调用时刻，新变更留到下次
        let g2 = RunSaveGuard::default();
        g2.mark_dirty();
        g2.mark_saved();
        g2.mark_dirty();
        assert!(g2.is_dirty(), "保存之后的新变更不得被吞掉");
    }

    #[test]
    fn finished_and_dirty_are_independent() {
        let g = RunSaveGuard::default();
        g.mark_finished();
        g.mark_dirty();
        assert!(g.is_dirty());
        assert!(g.finished.load(std::sync::atomic::Ordering::Acquire));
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
    // 运行时权威目标状态（Active/Cleared）。None 表示未知，回退到磁盘显式字段或旧事件流。
    // 绝不能先用事件流覆盖显式 Cleared，否则旧会话里的 GoalUpdated(Some) 会复活已清除目标。
    goal_state: Option<sinocode_core::session_store::SessionGoalState>,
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
    let goal_state = goal_state.or_else(|| {
        existing
            .as_ref()
            .and_then(sinocode_core::session_store::SessionGoalState::from_session)
    });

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
        goal_state,
        model: existing.as_ref().and_then(|d| d.model.clone()),
        interrupt_reason,
        context_snapshot: ctx_snapshot,
        iteration_count,
        tool_call_decisions,
        // P1-2：增量保存时保留 rewind undo 快照，避免保存动作清空可撤销状态
        rewind_undo_snapshot: existing
            .as_ref()
            .and_then(|d| d.rewind_undo_snapshot.clone()),
        // 保留已有任务事件流，避免保存时丢失
        task_events: existing
            .as_ref()
            .map(|d| d.task_events.clone())
            .unwrap_or_default(),
        // P4：保留已有条目树（分支 + context_edit；GUI 条目树 UI 未接线，
        // 保存路径先保真透传，避免把 CLI 侧产生的分支/编辑清掉）
        entry_tree: existing.as_ref().and_then(|d| d.entry_tree.clone()),
        // v1.0.438：已有会话沿用其原项目（会话不应因切换项目而「搬家」）；
        // 新会话写入当前项目。
        project_root: existing
            .as_ref()
            .and_then(|d| d.project_root.clone())
            .or(project_root),

        message_feedback: Vec::new(),
    };
    if let Err(e) = session_store.save_data(&session_data).await {
        tracing::warn!("保存会话快照失败: {}", e);
    } else if let Some(g) = save_guard {
        // 只有写入成功才推进水位；失败时下一 tick 会重试。
        g.mark_saved();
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
pub(crate) async fn persist_messages_now(state: &Arc<AppState>, session_id: &str) {
    let messages_snapshot = state.current_messages.read().await.clone();
    let now = chrono::Utc::now();
    // 续跑片段里的消息/事件/目标状态要一并载入，避免 /save 只保留主文件内容。
    let existing_data = state
        .session_store
        .load_with_continuations(session_id)
        .await
        .ok();
    let created_at = existing_data.as_ref().map(|d| d.created_at).unwrap_or(now);
    let mut session_config = existing_data
        .as_ref()
        .map(|d| d.config.clone())
        .unwrap_or_default();
    // 会话归属根取本窗口的根：`config.general.project_root` 是多窗口共享的
    // 持久化字段，别的窗口打开项目会把它写盘，读它会把本窗口的会话标注到
    // 别人的项目下。
    let window_root = state.project_root.read().await.clone();
    session_config.root_path =
        if window_root.is_empty() || window_root == "." || window_root == "./" {
            None
        } else {
            Some(window_root)
        };
    let goal_state = sinocode_core::session_store::SessionGoalState::from_runtime(
        state.goal_condition.read().await.as_ref(),
        *state.goal_restore_suppressed.read().await,
    )
    .or_else(|| {
        existing_data
            .as_ref()
            .and_then(sinocode_core::session_store::SessionGoalState::from_session)
    });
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
        goal_state,
        model: existing_data.as_ref().and_then(|d| d.model.clone()),
        interrupt_reason: None,
        context_snapshot: state.context_snapshot.read().await.clone(),
        iteration_count: *state.current_iteration_count.read().await,
        tool_call_decisions: state.current_tool_call_decisions.read().await.clone(),
        rewind_undo_snapshot: existing_data
            .as_ref()
            .and_then(|d| d.rewind_undo_snapshot.clone()),
        // 保留已有任务事件流，避免保存时丢失
        task_events: existing_data
            .as_ref()
            .map(|d| d.task_events.clone())
            .unwrap_or_default(),
        // P4：保留已有条目树（同上，GUI UI 未接线先透传保真）
        entry_tree: existing_data.as_ref().and_then(|d| d.entry_tree.clone()),
        project_root: existing_data.as_ref().and_then(|d| d.project_root.clone()),

        message_feedback: Vec::new(),
    };
    if let Err(e) = state.session_store.save_data(&session_data).await {
        tracing::warn!("持久化会话失败: {}", e);
    }
}

/// 导出当前会话到 `~/.sinocode/exports/`（R-FIX-2026-10-12，/export 命令）
///
/// 默认 Markdown；`--json` 导出 JSON。支持自定义文件名：`/export 报告.md` /
/// `/export --json data.json`（与 CLI 的 `/export [--json] [file]` 同源——
/// 此前 GUI 忽略任何文件名参数）。文件名只取最后一段（防路径穿越），
/// 扩展名决定格式。
pub(crate) async fn export_session_to_file(
    state: &Arc<AppState>,
    session_id: &str,
    args: &str,
) -> Result<String, String> {
    let (as_json, fname_arg) = match args.split_whitespace().next() {
        Some("--json") => (
            true,
            args.split_whitespace()
                .skip(1)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => (false, args.to_string()),
    };
    let messages = state.current_messages.read().await.clone();
    let home = dirs::home_dir().ok_or("无法获取用户主目录")?;
    let dir = home.join(".sinocode").join("exports");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建导出目录失败: {}", e))?;
    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let fname = if fname_arg.trim().is_empty() {
        let suffix = if as_json { "json" } else { "md" };
        format!("{}_{}.{}", session_id, ts, suffix)
    } else {
        fname_arg.trim().to_string()
    };
    let fname = fname
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&fname)
        .to_string();
    // 扩展名决定格式（缺省 md），与 CLI 语义一致
    let as_json = if fname.ends_with(".json") {
        true
    } else {
        as_json
    };
    let (content, _ext) = if as_json {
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
    let path = dir.join(&fname);
    std::fs::write(&path, content).map_err(|e| format!("写入导出文件失败: {}", e))?;
    Ok(path.to_string_lossy().to_string())
}
