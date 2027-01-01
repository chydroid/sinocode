// =============================================================================
// Tauri Commands - 会话
// =============================================================================

use std::sync::Arc;

use sinocode_core::session_store::{SessionData, SessionStore};

use crate::dto::*;
use crate::events::{agent_stream_event_json, spawn_lifecycle_hook};
use crate::persistence::clean_chat_messages;
use crate::AppState;
use sinocode_core::agent::AgentStreamEvent;
// v1.0.520+：项目根解析统一走 get_project_root（占位值 "." / "./" 映射为 "."，
// 见 state::window_working_root），与工具/executor 的权威根保持一致。它**不再**
// 回退 config.general.project_root——那是跨进程共享的持久化字段（2026-12-18
// 跨窗口串根事故）。
use crate::commands::util::get_project_root;

/// 把会话目标状态应用到窗口级 AppState：Active 注入快照，Cleared 设置墓碑，
/// 旧会话（None）保持可回退历史折叠。
async fn apply_session_goal_state(
    state: &AppState,
    goal_state: Option<sinocode_core::session_store::SessionGoalState>,
) {
    let (condition, suppressed) = match goal_state {
        Some(sinocode_core::session_store::SessionGoalState::Active { condition }) => {
            (Some(condition), false)
        }
        Some(sinocode_core::session_store::SessionGoalState::Cleared) => (None, true),
        None => (None, false),
    };
    *state.goal_condition.write().await = condition;
    *state.goal_restore_suppressed.write().await = suppressed;
}

/// 从会话元数据中提取项目文件夹名（`e:/develop/novel_reader` → `novel_reader`）
///
/// 无法判定归属时返回 `None`，前端会退化为不带前缀显示 —— 不猜项目，
/// 免得给历史会话贴上错误的标签。
pub(crate) fn project_folder_of(
    meta: &sinocode_core::session_store::SessionMetadata,
) -> Option<String> {
    let raw = meta.project_root.as_deref()?;
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// 读取已归档会话 id 集合。
///
/// 归档标记来自会话目录下的 sidecar（见 `SessionStore::archived_ids`）；
/// 读取失败按「无归档」处理——归档只是展示层状态，不能因为它丢不出历史列表。
async fn archived_id_set(state: &Arc<AppState>) -> std::collections::HashSet<String> {
    state
        .session_store
        .archived_ids()
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// 列出历史会话
#[tauri::command]
pub(crate) async fn list_sessions(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SessionMetadataFront>, String> {
    list_sessions_impl(&state).await
}

/// `list_sessions` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn list_sessions_impl(
    state: &Arc<AppState>,
) -> Result<Vec<SessionMetadataFront>, String> {
    let state_arc = state.clone();
    let raw_root = get_project_root(&state_arc).await;
    let project_root = sinocode_core::session_store::normalize_project_root(&raw_root);
    let metadata_list = if project_root.is_empty() {
        Vec::new()
    } else {
        state_arc
            .session_store
            .list_by_project(&project_root)
            .await
            .map_err(|e| e.to_string())?
    };

    let archived = archived_id_set(state).await;
    Ok(metadata_list
        .iter()
        .map(|m| SessionMetadataFront {
            id: m.id.clone(),
            title: m.title.clone(),
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: format!("{:?}", m.status),
            message_count: m.message_count,
            model: m.model.clone(),
            parent_session_id: m.parent_session_id.clone(),
            project_folder: project_folder_of(m),
            archived: archived.contains(&m.id),
        })
        .collect())
}

/// 列出**全部**项目的历史会话（v1.0.442）
///
/// 与 [`list_sessions`] 的分工：
/// - `list_sessions` → 聊天面板第二行的「对话历史」下拉，**只列当前项目**
/// - `list_all_sessions` → 顶部工具栏的「会话历史」面板，**跨项目全量**
///
/// 用户诉求：工具栏那个入口要能看到所有会话，且每条前面标出项目文件夹名 ——
/// 否则在 A 项目里翻不到之前在 B 项目做过的对话，等于历史丢了。
#[tauri::command]
pub(crate) async fn list_all_sessions(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SessionMetadataFront>, String> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    let archived = archived_id_set(state.inner()).await;
    Ok(metadata_list
        .iter()
        .map(|m| SessionMetadataFront {
            id: m.id.clone(),
            title: m.title.clone(),
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: format!("{:?}", m.status),
            message_count: m.message_count,
            model: m.model.clone(),
            parent_session_id: m.parent_session_id.clone(),
            project_folder: project_folder_of(m),
            archived: archived.contains(&m.id),
        })
        .collect())
}

/// 将 SessionData 的 messages 映射为前端 SessionMessage JSON 数组。
///
/// 补齐前端 `SessionMessage` 类型声明的 timestamp/model/tokensUsed 字段。
/// ChatMessage 无原生 timestamp/model/tokens_used，故从 SessionData 派生：
// R30 严重修复：消息 timestamp 必须每条独立
///
/// 旧实现用 `data.updated_at` 覆盖所有消息，导致 GUI 恢复会话时
/// 每条消息时间都是"打开时间"。现在优先用 ChatMessage.timestamp_secs
/// （每条消息创建时自动写入，cargo-messages 构造器中 Utc::now().timestamp()）。
/// 旧会话无 timestamp_secs 时兜底：用 data.created_at 作为起点，
/// 每条消息按序加 5 秒偏移，保证消息间有合理先后顺序。
pub(crate) fn map_session_messages(data: &SessionData) -> Vec<serde_json::Value> {
    let model = data.model.clone();
    // 旧会话兜底基准：优先用会话创建时间 created_at（解析 RFC3339），
    // 解析失败才用当前时间。避免无 timestamp_secs 的消息被兜底成"打开时刻"，
    // 导致恢复会话时消息时间显示为今天。新会话每条 ChatMessage 都有 timestamp_secs。
    let base_ts_secs: i64 = data.created_at.timestamp();
    data.messages
        .iter()
        // v1.0.326：剔除旧版本落盘的 session-context 信封（role=user 的 host 临时消息）
        .filter(|msg| match &msg.content {
            sinocode_models::types::MessageContent::Text(s) => {
                !sinocode_core::session_context::is_content(s)
            }
            _ => true,
        })
        .enumerate()
        .map(|(idx, msg)| {
            // 优先使用消息自身的 timestamp_secs；旧会话无该字段时兜底
            let ts_secs = msg
                .timestamp_secs
                .map(|s| s as i64)
                .unwrap_or_else(|| base_ts_secs + (idx as i64) * 5);
            let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(ts_secs, 0)
                .unwrap_or_else(chrono::Utc::now);
            let timestamp_rfc = dt.to_rfc3339();
            serde_json::json!({
                // #11：消息级反馈的定位键（load 时 ensure_message_ids 已确定性回填）
                "id": msg.id,
                "role": msg.role,
                "content": msg.content.as_text(),
                "toolCalls": msg.tool_calls,
                "toolCallId": msg.tool_call_id,
                "name": msg.name,
                "timestamp": timestamp_rfc,
                "model": model,
                "tokensUsed": serde_json::Value::Null,
            })
        })
        .collect()
}

/// 只保留最后 N 轮（每个 `User` 事件算一轮）；`max_rounds` 为 `None` 时返回全部。
/// `max_r == 0` 返回空集合（旧实现 `len - 0` 越界 panic）。
fn filter_events_max_rounds<'a>(
    evs: &'a [sinocode_core::agent::AgentStreamEvent],
    max_rounds: Option<usize>,
) -> Vec<&'a sinocode_core::agent::AgentStreamEvent> {
    use sinocode_core::agent::AgentStreamEvent;
    let Some(max_r) = max_rounds else {
        return evs.iter().collect();
    };
    if max_r == 0 {
        return Vec::new();
    }
    let user_positions: Vec<usize> = evs
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            if matches!(e, AgentStreamEvent::User { .. }) {
                Some(i)
            } else {
                None
            }
        })
        .collect();
    if user_positions.len() > max_r {
        let start_idx = user_positions[user_positions.len() - max_r];
        evs.iter().skip(start_idx).collect()
    } else {
        evs.iter().collect()
    }
}

/// 获取会话详情
#[tauri::command]
pub(crate) async fn get_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    max_rounds: Option<usize>,
) -> Result<serde_json::Value, String> {
    let data = state
        .session_store
        .load_with_continuations(&id)
        .await
        .map_err(|e| e.to_string())?;

    // 转换为前端友好的 camelCase 格式（含 timestamp/model/tokensUsed 补齐）
    let messages = map_session_messages(&data);

    // 转换事件为前端格式。token/state 级高频事件在持久化时已被剔除
    // （见 clean_persist_events），会话文件保持在合理体积，因此这里始终回放全量事件，
    // 前端用它们重建出结构完整、可读的对话（推理、工具调用卡片、任务总结分隔线等）。
    // 支持 max_rounds 参数：只返回最后 N 轮（每个用户消息算一轮），用于懒加载
    let events = data.events.as_ref().map(|evs| {
        filter_events_max_rounds(evs, max_rounds)
            .into_iter()
            .map(agent_stream_event_json)
            .collect::<Vec<_>>()
    });

    // timed ask_user：从已持久化的消息流投影出「仍可回答」的问题，供前端在
    // /resume 后渲染可回答卡片。与 DSH 的 userQuestions projection 同口径：
    // 等待状态/deadline 不落盘，只由 tool_call / tool_result / 迟到回答折叠。
    let pending_questions =
        sinocode_core::agent::ask_user_projection::project_pending_questions(&data.messages);

    // 估算会话已有消息的 Token 占用：正文 + 工具调用参数/结果 + 推理内容。
    // 用于打开软件时初始化 Ctx 进度（否则尚无推理前恒为 0%）；第一次真实推理后
    // 会被 API 返回的 prompt_tokens 覆盖。
    let mut token_count = 0usize;
    for msg in &data.messages {
        token_count +=
            sinocode_core::token_counter::TokenCounter::count_tokens(&msg.content.as_text());
        if let Some(rc) = &msg.reasoning_content {
            token_count += sinocode_core::token_counter::TokenCounter::count_tokens(rc);
        }
        if let Some(calls) = &msg.tool_calls {
            for tc in calls {
                token_count +=
                    sinocode_core::token_counter::TokenCounter::count_tokens(&tc.function.name);
                token_count += sinocode_core::token_counter::TokenCounter::count_tokens(
                    &tc.function.arguments,
                );
            }
        }
    }

    // 计算总轮数（用户消息数）用于前端懒加载判断
    let total_rounds = data
        .events
        .as_ref()
        .map(|evs| {
            evs.iter()
                .filter(|e| matches!(e, sinocode_core::agent::AgentStreamEvent::User { .. }))
                .count()
        })
        .unwrap_or(0);
    let has_more_rounds = max_rounds.map(|mr| total_rounds > mr).unwrap_or(false);

    Ok(serde_json::json!({
        "id": data.id,
        "title": data.title,
        "createdAt": data.created_at,
        "updatedAt": data.updated_at,
        "status": data.status,
        "messages": messages,
        "events": events,
        "pendingQuestions": pending_questions,
        "interruptReason": data.interrupt_reason,
        "tokenCount": token_count,
        "totalRounds": total_rounds,
        "hasMoreRounds": has_more_rounds,
    }))
}

/// 删除会话
#[tauri::command]
pub(crate) async fn delete_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    tracing::debug!("删除会话: {}", id);
    // 检查是否为当前活跃会话且 Agent 正在运行
    {
        let current_sid = state.current_session_id.read().await.clone();
        if current_sid.as_deref() == Some(&id) {
            let handle_guard = state.agent_handle.read().await;
            // 自然完成后句柄残留、is_some() 恒真：按 is_finished() 判断是否真在运行。
            if handle_guard
                .as_ref()
                .map(|h| !h.inner().is_finished())
                .unwrap_or(false)
            {
                return Err("无法删除正在运行推理的会话，请先停止任务".to_string());
            }
            // 清除当前会话 ID
            drop(handle_guard);
            *state.current_session_id.write().await = None;
        }
    }

    // 若被删会话持有按需 MCP 懒连接，断开并注销其工具
    if let Some((sid, hub)) = state.on_demand_session.read().await.as_ref() {
        if sid == &id {
            hub.deactivate_all(state.executor.registry()).await;
        }
    }
    {
        let mut guard = state.on_demand_session.write().await;
        if guard.as_ref().map(|(sid, _)| sid == &id).unwrap_or(false) {
            *guard = None;
        }
    }

    state
        .session_store
        .delete(&id)
        .await
        .map_err(|e| e.to_string())
}

/// 归档 / 取消归档会话（GUI 会话标签右键菜单）。
///
/// 归档只写 sidecar 标记，不删除会话：对话历史照常列出，也能重新加载。
/// 正在运行推理的会话拒绝归档——与 `delete_session` 同一判据（句柄仍在跑，
/// 自然结束后句柄残留不算运行中），否则标签被移走会让用户看不到也停不掉任务。
#[tauri::command]
pub(crate) async fn archive_session(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
    archived: bool,
) -> Result<(), String> {
    if archived {
        let current_sid = state.current_session_id.read().await.clone();
        if current_sid.as_deref() == Some(session_id.as_str()) {
            let handle_guard = state.agent_handle.read().await;
            if handle_guard
                .as_ref()
                .map(|h| !h.inner().is_finished())
                .unwrap_or(false)
            {
                return Err("正在运行推理的会话无法归档，请先停止任务".to_string());
            }
        }
    }

    state
        .session_store
        .set_session_archived(&session_id, archived)
        .await
        .map_err(|e| e.to_string())
}

/// 搜索会话：标题/ID 精确匹配 + 消息正文语义召回
///
/// 只匹配标题时，用户搜「上次那个压缩 bug」往往搜不到——标题里根本没有这些词。
/// 语义命中排在精确匹配之后、按 id 去重、封顶 10 条，避免低相关结果刷屏。
#[tauri::command]
pub(crate) async fn search_sessions(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
) -> Result<Vec<SessionMetadataFront>, String> {
    search_sessions_impl(&state, query).await
}

/// `search_sessions` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn search_sessions_impl(
    state: &Arc<AppState>,
    query: String,
) -> Result<Vec<SessionMetadataFront>, String> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    let archived = archived_id_set(state).await;
    let to_front = |m: &sinocode_core::session_store::SessionMetadata| SessionMetadataFront {
        id: m.id.clone(),
        title: m.title.clone(),
        created_at: m.created_at.to_rfc3339(),
        updated_at: m.updated_at.to_rfc3339(),
        status: format!("{:?}", m.status),
        message_count: m.message_count,
        model: m.model.clone(),
        parent_session_id: m.parent_session_id.clone(),
        project_folder: project_folder_of(m),
        archived: archived.contains(&m.id),
    };

    let query_lower = query.to_lowercase();
    let mut filtered: Vec<SessionMetadataFront> = metadata_list
        .iter()
        .filter(|m| {
            m.title
                .as_ref()
                .map(|t| t.to_lowercase().contains(&query_lower))
                .unwrap_or(false)
                || m.id.to_lowercase().contains(&query_lower)
        })
        .map(&to_front)
        .collect();

    if !query.trim().is_empty() {
        let opts = sinocode_core::session_search::SearchOptions {
            top_n: 20,
            ..Default::default()
        };
        let hits = sinocode_core::session_search::recall(&state.session_store, &query, &opts).await;
        let mut known: std::collections::HashSet<String> =
            filtered.iter().map(|m| m.id.clone()).collect();
        let mut added = 0usize;
        for hit in hits {
            if added >= 10 || known.contains(&hit.session_id) {
                continue;
            }
            if let Some(m) = metadata_list.iter().find(|m| m.id == hit.session_id) {
                known.insert(m.id.clone());
                filtered.push(to_front(m));
                added += 1;
            }
        }
    }

    Ok(filtered)
}

/// 导出会话
#[tauri::command]
pub(crate) async fn export_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    format: String,
) -> Result<String, String> {
    let data = state
        .session_store
        .load_with_continuations(&id)
        .await
        .map_err(|e| e.to_string())?;

    match format.as_str() {
        "markdown" | "md" => Ok(SessionStore::export_markdown(&data)),
        "json" => SessionStore::export_json(&data).map_err(|e| e.to_string()),
        _ => Err(format!("不支持的导出格式: {}", format)),
    }
}

/// 获取 last_session_id 文件路径
pub(crate) fn last_session_file_path() -> std::path::PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".sinocode")
        .join("last_session.json")
}

/// 保存 last_session_id 到文件（用于应用启动时恢复上次会话）
pub(crate) async fn save_last_session_id(session_id: &str) {
    let path = last_session_file_path();
    let data = serde_json::json!({ "session_id": session_id });
    if let Err(e) = tokio::fs::write(&path, data.to_string()).await {
        tracing::warn!("保存 last_session_id 失败: {}", e);
    }
}

/// 获取上次活跃会话 ID（用于应用启动时恢复）
#[tauri::command]
pub(crate) async fn get_last_session_id() -> Result<Option<String>, String> {
    let path = last_session_file_path();
    match tokio::fs::read_to_string(&path).await {
        Ok(content) => {
            let data: serde_json::Value = serde_json::from_str(&content)
                .map_err(|e| format!("解析 last_session.json 失败: {}", e))?;
            Ok(data
                .get("session_id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()))
        }
        Err(_) => Ok(None),
    }
}

/// 恢复会话
///
/// 从 SessionStore 加载会话数据，恢复消息历史到当前会话。
/// 返回恢复后的会话数据（含 tokenCount），供前端直接更新 UI 显示。
#[tauri::command]
pub(crate) async fn resume_session(
    state: tauri::State<'_, Arc<AppState>>,
    _app_handle: tauri::AppHandle,
    session_id: String,
) -> Result<serde_json::Value, String> {
    // 获取发送锁，防止与 send_message 并发导致竞态
    // R10-F10: tokio::sync::Mutex 不会 poison，try_lock 失败仅表示锁被占用
    let _send_guard = state
        .send_lock
        .try_lock()
        .map_err(|_| "正在处理请求，请稍候".to_string())?;

    // v1.0.410：离开当前会话 → SessionStop hook（携带旧 sid）
    {
        let old_sid = state.current_session_id.read().await.clone();
        if old_sid.is_some() && old_sid.as_deref() != Some(session_id.as_str()) {
            spawn_lifecycle_hook(
                &state,
                sinocode_plugins::hooks::HookEvent::SessionStop,
                old_sid,
            );
        }
    }

    // 取消正在运行的 Agent，防止消息历史被覆盖
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("恢复会话前取消正在运行的 Agent");
        }
    }

    // 清除审批通道（与 stop_inference/new_session 保持一致）
    *state.approval_tx.write().await = None;
    // 清除 ask_user 用户输入通道
    *state.user_input_tx.write().await = None;

    // 切换到目标会话：清空会话文件变更记录与共享事件缓存
    if let Some(callback) = state.checkpoint_callback.read().await.as_ref() {
        callback.clear_session_changes();
        callback.clear_round_checkpoints();
    }
    // 事件缓存清空不得依赖 checkpoint_callback 存在：初始化失败时回调为空，
    // 否则旧会话事件会残留串到新会话。
    state.current_events.write().await.clear();

    // R13-F14: 清理 cancel_token，避免切换会话后 stop_inference 读到陈旧 token
    *state.cancel_token.write().await = None;

    // 切换会话：旧会话的实时历史镜像必须丢弃，否则下一次发消息会把
    // 旧会话的历史回填进新会话。
    crate::persistence::discard_messages_mirror(&state.agent_messages_mirror).await;

    // 从存储加载会话数据
    let data = state
        .session_store
        .load_with_continuations(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;

    // 恢复消息历史（v1.0.326：剔除旧版本落盘的 session-context 信封等非聊天消息）
    let msg_count = {
        let mut messages = state.current_messages.write().await;
        messages.clear();
        for msg in clean_chat_messages(data.messages.clone()) {
            messages.push(msg);
        }
        messages.len()
    };

    // 恢复事件历史到 current_events（用于后续对话继续时保持完整上下文）
    if let Some(ref events) = data.events {
        let mut current_events = state.current_events.write().await;
        current_events.clear();
        for evt in events {
            // 跳过 StateChanged（减少噪音），保留其他所有事件
            if !matches!(evt, AgentStreamEvent::StateChanged { .. }) {
                current_events.push(evt.clone());
            }
        }
        tracing::info!("已恢复事件历史，事件数: {}", current_events.len());
    }

    // 恢复目标条件：state.goal_condition 是窗口级共享状态，不随恢复回写
    // 会把上一个会话的目标带进本会话的 Goal Gate / /goal status。
    apply_session_goal_state(
        state.as_ref(),
        sinocode_core::session_store::SessionGoalState::from_session(&data),
    )
    .await;

    // 设置当前会话 ID 并持久化（用于应用启动时恢复）
    {
        let mut sid = state.current_session_id.write().await;
        *sid = Some(session_id.clone());
    }
    save_last_session_id(&session_id).await;

    // v1.0.410：会话恢复完成 → SessionStart hook（enum 语义含"恢复"）
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::SessionStart,
        Some(session_id.clone()),
    );

    // R9-F11: 同步会话元数据到 AppState，供前端查询模型/checkpoint/分支关系
    {
        let mut meta = state.current_session_meta.write().await;
        *meta = Some(sinocode_core::session::SessionMeta {
            title: data.title.clone(),
            model: data.model.clone(),
            parent_session_id: data.parent_session_id.clone(),
            snapshot_count: data.snapshots.len(),
            snapshot_index: data.snapshot_index,
        });
    }

    // 任务栏窗口名跟随切换后的会话名（无名字时保持原标题）
    state.sync_session_window_title(data.title.as_deref());

    // R21-FIX-004/001: 恢复 iteration_count 和 tool_call_decisions 到 AppState
    {
        *state.current_iteration_count.write().await = data.iteration_count;
        *state.current_tool_call_decisions.write().await = data.tool_call_decisions.clone();
    }

    // 计算 token 数量，用于前端恢复 Ctx 显示
    let token_count: usize = data
        .messages
        .iter()
        .map(|msg| {
            let text = msg.content.as_text();
            let mut t = sinocode_core::token_counter::TokenCounter::count_tokens(&text);
            if let Some(rc) = &msg.reasoning_content {
                t += sinocode_core::token_counter::TokenCounter::count_tokens(rc);
            }
            if let Some(calls) = &msg.tool_calls {
                for tc in calls {
                    t +=
                        sinocode_core::token_counter::TokenCounter::count_tokens(&tc.function.name);
                    t += sinocode_core::token_counter::TokenCounter::count_tokens(
                        &tc.function.arguments,
                    );
                }
            }
            t
        })
        .sum();

    tracing::info!(
        "已恢复会话，消息数: {}, token 数: {}",
        msg_count,
        token_count
    );

    // 返回完整的会话数据供前端更新 UI
    let messages = map_session_messages(&data);
    let events = data
        .events
        .as_ref()
        .map(|evs| evs.iter().map(agent_stream_event_json).collect::<Vec<_>>());

    Ok(serde_json::json!({
        "id": data.id,
        "title": data.title,
        "createdAt": data.created_at,
        "updatedAt": data.updated_at,
        "status": data.status,
        "messages": messages,
        "events": events,
        "interruptReason": data.interrupt_reason,
        "tokenCount": token_count,
        "iterationCount": data.iteration_count,
        "toolCallDecisions": data.tool_call_decisions,
    }))
}

/// 轻量切换后端「当前会话」指针（会话标签切换用，不重载历史）
///
/// 前端切换标签只改本地 `activeSessionId`，消息已在内存中；但后端的
/// `send_message`、历史镜像与审批通道都以 `current_session_id` 为准。
/// 不同步的后果：切换标签后发出的消息会被写进**上一个**会话文件。
/// 本命令只切指针 + 丢弃旧会话的实时镜像，不重载消息、不动 Agent
/// （Agent 运行中直接拒绝，避免打断进行中的回合）。
#[tauri::command]
pub(crate) async fn switch_session(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<(), String> {
    // 句柄在自然完成后不会清空（只在 stop_inference / 新消息开轮时 take），
    // 只看 is_some() 会把「已结束」长期误判为「运行中」而拒绝切换。与 chat.rs
    // 渠道忙判定同口径：按 is_finished() 判断任务是否真的还在跑。
    let running = {
        let h = state.agent_handle.read().await;
        h.as_ref()
            .map(|h| !h.inner().is_finished())
            .unwrap_or(false)
    };
    if running {
        return Err("Agent 正在运行，无法切换会话".to_string());
    }
    let old_sid = state.current_session_id.read().await.clone();
    if old_sid.as_deref() == Some(session_id.as_str()) {
        return Ok(());
    }
    if old_sid.is_some() {
        spawn_lifecycle_hook(
            &state,
            sinocode_plugins::hooks::HookEvent::SessionStop,
            old_sid,
        );
    }
    // 与 resume_session 一致：旧会话的实时历史镜像必须丢弃，否则下一次
    // 发消息会把旧会话的历史回填进新会话。
    crate::persistence::discard_messages_mirror(&state.agent_messages_mirror).await;
    // 与 resume_session 同口径：上一会话的审批/提问通道、取消令牌与会话变更记录
    // 必须清掉，否则切标签后 submit_approval 会把决定投进上一会话的僵尸通道，
    // stop_inference 会读到陈旧 cancel_token。
    *state.approval_tx.write().await = None;
    *state.user_input_tx.write().await = None;
    *state.cancel_token.write().await = None;
    if let Some(callback) = state.checkpoint_callback.read().await.as_ref() {
        callback.clear_session_changes();
        callback.clear_round_checkpoints();
    }
    // 空白占位标签（后端尚未生成会话 id）传空串：复位为「无当前会话」，
    // 下一次 send_message 才会生成新的会话 id。旧实现把前端占位 id（"default"）
    // 直接存成会话 id，之后的消息全落进固定 id 的会话文件。
    let loaded = if session_id.is_empty() {
        *state.current_session_id.write().await = None;
        None
    } else {
        *state.current_session_id.write().await = Some(session_id.clone());
        save_last_session_id(&session_id).await;
        // 任务栏窗口名跟随切换后的会话名：轻量切换不重载历史，标题从存储元数据读；
        // 会话尚未落盘（新标签还没发消息）时无名字 → 保持原标题。
        state
            .session_store
            .load_with_continuations(&session_id)
            .await
            .ok()
    };
    // 与 resume_session 同口径：切换标签后后端窗口级状态必须整体换成目标会话的。
    // 旧实现只换 current_session_id，下一次 send_message 会把上一会话的
    // current_messages 追加后按新 session_id 落盘（旧历史写进新会话、新会话原历史丢失）。
    {
        let mut messages = state.current_messages.write().await;
        messages.clear();
        if let Some(data) = loaded.as_ref() {
            for msg in clean_chat_messages(data.messages.clone()) {
                messages.push(msg);
            }
        }
    }
    {
        let mut events = state.current_events.write().await;
        events.clear();
        if let Some(data) = loaded.as_ref() {
            if let Some(ref evts) = data.events {
                for evt in evts {
                    if !matches!(evt, AgentStreamEvent::StateChanged { .. }) {
                        events.push(evt.clone());
                    }
                }
            }
        }
    }
    {
        *state.current_iteration_count.write().await =
            loaded.as_ref().map(|d| d.iteration_count).unwrap_or(0);
        *state.current_tool_call_decisions.write().await = loaded
            .as_ref()
            .map(|d| d.tool_call_decisions.clone())
            .unwrap_or_default();
    }
    *state.context_snapshot.write().await =
        loaded.as_ref().and_then(|d| d.context_snapshot.clone());
    {
        let mut meta = state.current_session_meta.write().await;
        *meta = loaded
            .as_ref()
            .map(|data| sinocode_core::session::SessionMeta {
                title: data.title.clone(),
                model: data.model.clone(),
                parent_session_id: data.parent_session_id.clone(),
                snapshot_count: data.snapshots.len(),
                snapshot_index: data.snapshot_index,
            });
    }
    let new_title = loaded.as_ref().and_then(|d| d.title.clone());
    state.sync_session_window_title(new_title.as_deref());
    // 目标条件跟随切换后的会话（与 resume_session 同口径）：未落盘的新标签
    // 无事件流 → None；已落盘会话取最后一条 GoalUpdated 快照。
    apply_session_goal_state(
        state.as_ref(),
        loaded
            .as_ref()
            .and_then(sinocode_core::session_store::SessionGoalState::from_session),
    )
    .await;
    Ok(())
}

/// R21-FIX-001/004: 保存工具调用决策状态（accept/reject）和迭代计数到当前会话
/// 前端在用户点击"接受"或"拒绝"后调用，确保持久化到 session 文件
#[tauri::command]
pub(crate) async fn save_tool_call_decisions(
    state: tauri::State<'_, Arc<AppState>>,
    tool_call_decisions: std::collections::HashMap<String, String>,
    iteration_count: Option<usize>,
) -> Result<(), String> {
    // 更新运行时状态
    {
        let mut decisions = state.current_tool_call_decisions.write().await;
        *decisions = tool_call_decisions.clone();
    }
    if let Some(iter) = iteration_count {
        *state.current_iteration_count.write().await = iter;
    }

    // 持久化到会话文件
    let session_id = state
        .current_session_id
        .read()
        .await
        .clone()
        .ok_or_else(|| "无当前会话".to_string())?;

    let mut data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;

    data.tool_call_decisions = tool_call_decisions;
    if let Some(iter) = iteration_count {
        data.iteration_count = iter;
    }

    state
        .session_store
        .save_data(&data)
        .await
        .map_err(|e| format!("保存会话失败: {}", e))?;

    Ok(())
}

/// 获取会话任务图（M5 消费侧：GUI 前端 TaskGraphPanel）。
///
/// 优先走长期持有的 `TaskEventHost`（增量 watch，反映运行中最新状态）；
/// host 尚未创建（该会话本轮未发消息）时回退 `SessionStore` 全量回放
///（历史会话 / 只读查看场景）。
/// 阻塞原因由 `Scheduler` 现算（无状态纯函数，不写 task_event）。
#[tauri::command]
pub(crate) async fn get_task_graph(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<TaskGraphDto, String> {
    let view: sinocode_core::task::TaskConsumeView = if let Some(host) = state
        .task_event_hosts
        .read()
        .await
        .get(&session_id)
        .cloned()
    {
        host.consumption()
    } else {
        // 回退路径：从会话持久化数据全量回放（与 host.open 同判据）
        let data = state
            .session_store
            .load(&session_id)
            .await
            .map_err(|e| format!("加载会话失败: {e}"))?;
        let outcome = data.task_graph();
        let watch = sinocode_core::task::TaskGraphWatch::observe(outcome);
        sinocode_core::task::TaskConsumeView::from_watch(watch)
    };

    let summary = view.summary();
    let lines = view.lines();
    let snap = view.watch().snapshot();

    let mut dto_lines = Vec::with_capacity(lines.len());
    for line in &lines {
        let r = &line.record;
        let waiting_on = match &r.state {
            sinocode_core::task::TaskState::Waiting { on, .. } => {
                on.iter().map(|t| t.to_string()).collect()
            }
            _ => Vec::new(),
        };
        let sleeping_until_ms = match &r.state {
            sinocode_core::task::TaskState::Sleeping { until_ms, .. } => Some(*until_ms),
            _ => None,
        };
        let (outcome_status, outcome_message) = r.state.outcome().map_or((None, None), |o| {
            (
                Some(format!("{:?}", o.status).to_lowercase()),
                o.message.clone(),
            )
        });
        let blocked = line.blocked.map(|b| match b {
            sinocode_core::task::BlockedReason::MissingTask => "missing_task".to_string(),
            sinocode_core::task::BlockedReason::TaskTooOld => "task_too_old".to_string(),
            sinocode_core::task::BlockedReason::MigrationFailed => "migration_failed".to_string(),
            sinocode_core::task::BlockedReason::RestartLimit => "restart_limit".to_string(),
        });
        dto_lines.push(TaskGraphLineDto {
            id: r.id.to_string(),
            kind: r.kind.clone(),
            state: r.state.label().to_string(),
            phase: r.state.phase().map(String::from),
            waiting_on,
            sleeping_until_ms,
            background: r.background,
            abort_reason: r.abort_reason.clone(),
            restarts: r.restarts,
            outcome_status,
            outcome_message,
            blocked,
            parent: r.ownership.parent_task().map(|p| p.to_string()),
        });
    }

    Ok(TaskGraphDto {
        total: summary.total,
        pending: summary.pending,
        running: summary.running,
        waiting: summary.waiting,
        sleeping: summary.sleeping,
        completing: summary.completing,
        terminal: summary.terminal,
        blocked: summary.blocked,
        last_seq: snap.last_seq,
        skipped: snap.skipped,
        lines: dto_lines,
    })
}

/// `get_task_graph` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn get_task_graph_impl(
    state: &Arc<AppState>,
    session_id: String,
) -> Result<TaskGraphDto, String> {
    let view: sinocode_core::task::TaskConsumeView = if let Some(host) = state
        .task_event_hosts
        .read()
        .await
        .get(&session_id)
        .cloned()
    {
        host.consumption()
    } else {
        let data = state
            .session_store
            .load(&session_id)
            .await
            .map_err(|e| format!("加载会话失败: {e}"))?;
        let outcome = data.task_graph();
        let watch = sinocode_core::task::TaskGraphWatch::observe(outcome);
        sinocode_core::task::TaskConsumeView::from_watch(watch)
    };

    let summary = view.summary();
    let lines = view.lines();
    let snap = view.watch().snapshot();

    let mut dto_lines = Vec::with_capacity(lines.len());
    for line in &lines {
        let r = &line.record;
        let waiting_on = match &r.state {
            sinocode_core::task::TaskState::Waiting { on, .. } => {
                on.iter().map(|t| t.to_string()).collect()
            }
            _ => Vec::new(),
        };
        let sleeping_until_ms = match &r.state {
            sinocode_core::task::TaskState::Sleeping { until_ms, .. } => Some(*until_ms),
            _ => None,
        };
        let (outcome_status, outcome_message) = r.state.outcome().map_or((None, None), |o| {
            (
                Some(format!("{:?}", o.status).to_lowercase()),
                o.message.clone(),
            )
        });
        let blocked = line.blocked.map(|b| match b {
            sinocode_core::task::BlockedReason::MissingTask => "missing_task".to_string(),
            sinocode_core::task::BlockedReason::TaskTooOld => "task_too_old".to_string(),
            sinocode_core::task::BlockedReason::MigrationFailed => "migration_failed".to_string(),
            sinocode_core::task::BlockedReason::RestartLimit => "restart_limit".to_string(),
        });
        dto_lines.push(TaskGraphLineDto {
            id: r.id.to_string(),
            kind: r.kind.clone(),
            state: r.state.label().to_string(),
            phase: r.state.phase().map(String::from),
            waiting_on,
            sleeping_until_ms,
            background: r.background,
            abort_reason: r.abort_reason.clone(),
            restarts: r.restarts,
            outcome_status,
            outcome_message,
            blocked,
            parent: r.ownership.parent_task().map(|p| p.to_string()),
        });
    }

    Ok(TaskGraphDto {
        total: summary.total,
        pending: summary.pending,
        running: summary.running,
        waiting: summary.waiting,
        sleeping: summary.sleeping,
        completing: summary.completing,
        terminal: summary.terminal,
        blocked: summary.blocked,
        last_seq: snap.last_seq,
        skipped: snap.skipped,
        lines: dto_lines,
    })
}

/// 创建新会话
#[tauri::command]
pub(crate) async fn new_session(
    state: tauri::State<'_, Arc<AppState>>,
    _app_handle: tauri::AppHandle,
) -> Result<String, String> {
    tracing::debug!("创建新会话");
    // 获取发送锁，防止与 send_message 并发导致竞态
    // R10-F10: tokio::sync::Mutex 不会 poison，try_lock 失败仅表示锁被占用
    let _send_guard = state
        .send_lock
        .try_lock()
        .map_err(|_| "正在处理请求，请稍候".to_string())?;

    // v1.0.410：旧会话结束 → SessionStop hook（在 abort 前触发，携带旧 sid）
    {
        let old_sid = state.current_session_id.read().await.clone();
        if old_sid.is_some() {
            spawn_lifecycle_hook(
                &state,
                sinocode_plugins::hooks::HookEvent::SessionStop,
                old_sid,
            );
        }
    }

    // 取消正在运行的 Agent，防止消息历史被覆盖
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("创建新会话前取消正在运行的 Agent");
        }
    }

    // 与 resume/switch 同口径：被 abort 的轮次不会再自己清理历史镜像，
    // 不清掉的话新会话第一条消息会把旧会话的在飞历史整体灌回（跨会话污染）。
    crate::persistence::discard_messages_mirror(&state.agent_messages_mirror).await;

    // 清空当前消息
    {
        let mut messages = state.current_messages.write().await;
        messages.clear();
    }

    // 重置运行时账本状态：iteration_count / tool_call_decisions 是**窗口级**
    // 共享状态，新会话必须归零。此前只在 load_session 恢复时写入、new_session
    // 不清空——上一会话最后一轮的迭代数会泄漏进新会话的首条 meta
    // （2026-11-16 实证：新会话 meta 带上一会话的 iteration_count=468）。
    {
        *state.current_iteration_count.write().await = 0;
        state.current_tool_call_decisions.write().await.clear();
    }

    // 目标条件同为窗口级状态：新会话不得继承上一会话的目标。
    apply_session_goal_state(state.as_ref(), None).await;

    // 生成新会话 ID
    let session_id = sinocode_core::generate_session_id(None);
    {
        let mut sid = state.current_session_id.write().await;
        *sid = Some(session_id.clone());
    }

    // 清除审批通道
    {
        let mut tx = state.approval_tx.write().await;
        *tx = None;
    }
    // 清除 ask_user 用户输入通道
    {
        let mut tx = state.user_input_tx.write().await;
        *tx = None;
    }

    // 清空本次会话的文件变更记录（新会话开始）
    if let Some(callback) = state.checkpoint_callback.read().await.as_ref() {
        callback.clear_session_changes();
        callback.clear_round_checkpoints();
    }
    // 同时清空共享事件缓存，避免串到新会话（不因回调解空而跳过）
    state.current_events.write().await.clear();

    // R13-F14: 清理 cancel_token，与 load_session 保持一致
    *state.cancel_token.write().await = None;

    // 保存为新会话 ID，确保应用重启后能恢复到此会话
    save_last_session_id(&session_id).await;

    // v1.0.410：新会话已创建 → SessionStart hook
    spawn_lifecycle_hook(
        &state,
        sinocode_plugins::hooks::HookEvent::SessionStart,
        Some(session_id.clone()),
    );

    tracing::info!("创建新会话: {}", session_id);
    Ok(session_id)
}

/// 渠道消息自动处理入口：消费 `channel_input` 队列第一条消息，
/// 在默认项目目录下自动创建或复用渠道专用会话，触发 agent 处理。
///
/// 语义：
/// - 首次消息：在默认项目目录新建一个会话，记入 `channel_session_id`；
/// - 后续消息：复用已有渠道会话，除非用户明确说"新建会话"；
/// - 用户明确说"新建会话"：重置 `channel_session_id`，下条消息会新建。
pub(crate) async fn process_channel_message(
    state: Arc<AppState>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let mgr = crate::channel_connectors::manager();

    // 串行化「取队列 + 会话分配」：同一时刻只允许一个流程做这件事，
    // 把并发到达的 A/B/C 串行成顺序处理，避免重复取队列与并发写
    // channel_session_id。锁范围刻意收窄到"决策"阶段；真正的 agent 任务
    // 与网络出站放在锁外，避免慢 I/O 阻塞后续渠道消息的排队。
    let to_process: Option<(String, String, String)> = {
        let _processing_guard = mgr.channel_processing_lock().lock().await;

        // 原子取队首一条（FIFO，其余不动）。旧实现「取全部再放回其余」会
        // 在取/放之间插入新消息时把它排到旧消息前面（乱序）。
        let Some((text, _ts, channel)) = mgr.pop_channel_input().await else {
            return Ok(());
        };

        // 检测用户是否明确要求新建会话
        let wants_new_session = text.to_lowercase().contains("新建会话")
            || text.to_lowercase().contains("新会话")
            || text.to_lowercase().contains("new session");

        if wants_new_session {
            tracing::info!("渠道消息要求新建会话，重置渠道会话");
            mgr.set_channel_session_id(None).await;
        }

        // 获取或创建渠道会话
        let session_id = if let Some(existing) = mgr.channel_session_id().await {
            // 复用已有渠道会话
            tracing::info!("渠道消息复用已有会话: {}", existing);
            existing
        } else {
            // 新建渠道会话（在默认项目目录）
            let new_id = sinocode_core::generate_session_id(None);
            tracing::info!("渠道消息新建会话: {}", new_id);
            mgr.set_channel_session_id(Some(new_id.clone())).await;
            new_id
        };

        Some((text.clone(), session_id, channel))
    };
    let Some((text, session_id, channel)) = to_process else {
        return Ok(());
    };

    // 渠道回合使用**独立的会话视图**（见 `AppState::channel_session_view`）。
    // 不再改写窗口级 `current_session_id` / `current_messages`：旧实现只切指针
    // 不载入渠道会话历史，会把 GUI 当前会话的历史写进渠道会话文件，并让渠道
    // 模型看到 GUI 的上下文；回合结束后指针仍停在渠道会话上，用户下一条 GUI
    // 消息被写进渠道会话。
    let round_state = Arc::new(state.channel_session_view());
    // 载入渠道会话自己的历史（否则本轮以空历史起跑，增量落盘会把渠道会话
    // 文件原有的对话覆盖成只剩本条消息）。
    hydrate_channel_session_view(round_state.as_ref(), &session_id).await;
    *round_state.current_session_id.write().await = Some(session_id.clone());

    // 渠道专用独占入口：agent 忙（send_lock 被占）时不排队进前端 E4 队列，
    // 而是直接返回错误——此时把消息放回渠道队列头部，等 agent Done 钩子
    // 重新触发 process_channel_message（见 chat.rs Done 分支）。
    // 把来源渠道写进载荷：模型据此把 `--channel <name>` 传给 `sinocode schedule`，
    // 到点任务才会回到这个渠道执行（而不是写进用户正在看的 GUI 窗口）。
    let msg_text = format!("[渠道消息·{channel}] {}", text);
    match crate::commands::chat::send_message_internal_exclusive(
        round_state,
        app_handle.clone(),
        msg_text,
    )
    .await
    {
        Ok(_) => {
            // 执行中即时反馈：让用户在渠道侧知道任务已开始处理（对标 DSH "正在执行…"）。
            crate::channel_connectors::notify_clawbot_outbound("⏳ SinoCode 正在处理中…").await;
        }
        Err(e) if e.contains("agent 忙") => {
            // agent 忙：本轮没有开始，把消息放回队列头部（保持顺序），
            // 等 agent 完成后重新触发。视图是独立副本，无需回滚任何指针。
            let mut guard = mgr.channel_input.write().await;
            guard.insert(0, (text, std::time::SystemTime::now(), channel.clone()));
            tracing::debug!("agent 忙，渠道消息留在队列等待下次触发");
        }
        Err(e) => {
            tracing::warn!("渠道消息处理失败: {e}");
            crate::channel_connectors::notify_clawbot_outbound(&format!(
                "❌ 渠道消息处理失败：{e}"
            ))
            .await;
        }
    }

    Ok(())
}

/// 执行一条**由渠道创建**的到点定时任务。
///
/// 与 `process_channel_message` 的差别只在入口：任务载荷不是刚到的入站消息，
/// 而是调度器早已登记、到点催发的载荷。共用同一套「渠道会话视图 + 独占发送」
/// 语义，保证结果回到创建它的那个渠道会话，而不是写进用户正在看的 GUI 窗口。
///
/// - `channel`：任务来源渠道名（`feishu` / `dingtalk` / `wecom` / `qq` / `clawbot`）。
/// - `new_session`：到点是否另起渠道会话（重置 `channel_session_id`，下条走新建）。
pub(crate) async fn run_channel_scheduled_task(
    state: Arc<AppState>,
    app_handle: tauri::AppHandle,
    channel: String,
    new_session: bool,
    command: String,
) -> Result<(), String> {
    let mgr = crate::channel_connectors::manager();

    // 与入站消息共用同一把锁：避免与 process_channel_message 并发写
    // channel_session_id / 并发触发 send_message 撞 send_lock。
    let session_id = {
        let _guard = mgr.channel_processing_lock().lock().await;
        if new_session {
            tracing::info!("渠道定时任务要求新建会话，重置渠道会话（来源 {channel}）");
            mgr.set_channel_session_id(None).await;
        }
        match mgr.channel_session_id().await {
            Some(existing) if !new_session => existing,
            _ => {
                let new_id = sinocode_core::generate_session_id(None);
                mgr.set_channel_session_id(Some(new_id.clone())).await;
                new_id
            }
        }
    };

    // 渠道回合独立视图：历史、事件、上下文都不与 GUI 窗口串台。
    let round_state = Arc::new(state.channel_session_view());
    hydrate_channel_session_view(round_state.as_ref(), &session_id).await;
    *round_state.current_session_id.write().await = Some(session_id.clone());

    // 载荷加来源标记，便于会话里区分「定时任务」与普通入站消息。
    let msg_text = format!("[定时任务·{channel}] {command}");
    match crate::commands::chat::send_message_internal_exclusive(
        round_state,
        app_handle.clone(),
        msg_text,
    )
    .await
    {
        Ok(_) => {
            crate::channel_connectors::notify_clawbot_outbound(&format!(
                "⏰ 定时任务已到点，正在执行：{command}"
            ))
            .await;
        }
        Err(e) if e.contains("agent 忙") => {
            // 忙时不丢：放回渠道队列，由 agent 完成后的重触发继续消费。
            let mut guard = mgr.channel_input.write().await;
            guard.insert(0, (command, std::time::SystemTime::now(), channel.clone()));
            tracing::debug!("agent 忙，渠道定时任务留在队列等待下次触发");
        }
        Err(e) => {
            tracing::warn!("渠道定时任务执行失败: {e}");
            crate::channel_connectors::notify_clawbot_outbound(&format!(
                "❌ 定时任务执行失败：{e}"
            ))
            .await;
            return Err(e);
        }
    }

    Ok(())
}

/// 把已落盘的渠道会话数据载入渠道回合视图（会话级字段）。
///
/// 渠道回合不能以空历史起跑：`send_message_impl` 在推理前会把
/// `current_messages` 增量落盘成会话文件，空历史会把渠道会话原有的对话覆盖
/// 掉。这里补上它不会自行载入的消息历史、事件、上下文快照、迭代计数与工具
/// 决策；不存在的会话（首次渠道消息）保持空视图。
async fn hydrate_channel_session_view(view: &AppState, session_id: &str) {
    let Ok(data) = view.session_store.load_with_continuations(session_id).await else {
        return;
    };
    let goal_state = sinocode_core::session_store::SessionGoalState::from_session(&data);
    *view.current_messages.write().await = clean_chat_messages(data.messages);
    *view.current_iteration_count.write().await = data.iteration_count;
    *view.current_tool_call_decisions.write().await = data.tool_call_decisions;
    *view.context_snapshot.write().await = data.context_snapshot;
    {
        let mut events = view.current_events.write().await;
        events.clear();
        for evt in data.events.unwrap_or_default() {
            if !matches!(evt, AgentStreamEvent::StateChanged { .. }) {
                events.push(evt);
            }
        }
    }
    apply_session_goal_state(view, goal_state).await;
    *view.current_session_meta.write().await = Some(sinocode_core::session::SessionMeta {
        title: data.title,
        model: data.model,
        parent_session_id: data.parent_session_id,
        snapshot_count: data.snapshots.len(),
        snapshot_index: data.snapshot_index,
    });
}

/// 从源会话数据生成分支数据（纯数据变换，便于单元测试）
///
/// 创建一个新的 SessionData，保留源会话的标题/配置/消息历史，
/// 但重置 ID、时间戳、状态、快照、事件，并设置 parent_session_id 指向源会话。
pub(crate) fn branch_session_data(
    source: &sinocode_core::session_store::SessionData,
    source_id: &str,
) -> sinocode_core::session_store::SessionData {
    let new_id = sinocode_core::generate_session_id(None);
    let now = chrono::Utc::now();
    sinocode_core::session_store::SessionData {
        id: new_id,
        title: source.title.clone(),
        created_at: now,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::New,
        config: source.config.clone(),
        messages: source.messages.clone(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: Some(source_id.to_string()),
        agent_loop_state: None,
        goal_state: sinocode_core::session_store::SessionGoalState::from_session(source),
        model: source.model.clone(),
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: source.iteration_count,
        tool_call_decisions: source.tool_call_decisions.clone(),
        rewind_undo_snapshot: source.rewind_undo_snapshot.clone(),
        // 分支继承源会话的任务事件流（任务归属随会话派生）
        task_events: source.task_events.clone(),
        // P4：分支继承源会话的条目树（与 core Session::branch 同语义）
        entry_tree: source.entry_tree.clone(),
        // v1.0.438：分支会话继承源会话的项目归属（分支必在同一项目下产生）
        project_root: source.project_root.clone(),
        message_feedback: Vec::new(),
    }
}

/// 从现有会话创建分支
///
/// 加载源会话数据，创建一个新的会话副本（新 ID + parent_session_id 指向源会话），
/// 保留完整的消息历史但重置状态为 New。原会话不受影响。
#[tauri::command]
pub(crate) async fn branch_session(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<String, String> {
    tracing::debug!("分支会话: {}", session_id);
    // 获取发送锁，防止与 send_message 并发导致竞态
    // R10-F10: tokio::sync::Mutex 不会 poison，try_lock 失败仅表示锁被占用
    let _send_guard = state
        .send_lock
        .try_lock()
        .map_err(|_| "正在处理请求，请稍候".to_string())?;

    // 取消正在运行的 Agent，防止消息历史被覆盖
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("分支会话前取消正在运行的 Agent");
        }
    }

    // 加载源会话数据
    let source_data = state
        .session_store
        .load_with_continuations(&session_id)
        .await
        .map_err(|e| format!("加载源会话失败: {}", e))?;

    // 创建分支会话数据
    let branched_data = branch_session_data(&source_data, &session_id);
    let new_id = branched_data.id.clone();

    // 保存分支会话
    state
        .session_store
        .save_data(&branched_data)
        .await
        .map_err(|e| format!("保存分支会话失败: {}", e))?;

    tracing::info!("创建会话分支: {} -> {}", session_id, new_id);
    Ok(new_id)
}

/// `branch_session` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn branch_session_impl(
    state: &Arc<AppState>,
    session_id: String,
) -> Result<String, String> {
    tracing::debug!("分支会话: {}", session_id);
    let _send_guard = state
        .send_lock
        .try_lock()
        .map_err(|_| "正在处理请求，请稍候".to_string())?;

    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("分支会话前取消正在运行的 Agent");
        }
    }

    let source_data = state
        .session_store
        .load_with_continuations(&session_id)
        .await
        .map_err(|e| format!("加载源会话失败: {}", e))?;

    let branched_data = branch_session_data(&source_data, &session_id);
    let new_id = branched_data.id.clone();

    state
        .session_store
        .save_data(&branched_data)
        .await
        .map_err(|e| format!("保存分支会话失败: {}", e))?;

    tracing::info!("创建会话分支: {} -> {}", session_id, new_id);
    Ok(new_id)
}

#[cfg(test)]
mod session_field_tests {
    use super::*;
    use chrono::Utc;
    use sinocode_core::session::{SessionConfig, SessionStatus};
    use sinocode_core::session_store::SessionData;
    use sinocode_models::types::{ChatMessage, MessageContent};

    /// 构造最小可用的 SessionData 用于测试 map_session_messages
    fn make_test_data(messages: Vec<ChatMessage>, model: Option<String>) -> SessionData {
        let now = Utc::now();
        SessionData {
            id: "test-session-id".to_string(),
            title: Some("测试会话".to_string()),
            created_at: now,
            updated_at: now,
            status: SessionStatus::Completed,
            config: SessionConfig::default(),
            messages,
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            goal_state: None,
            model,
            // v1.0.442：SessionData 新增字段。SessionData 未实现 Default（status 等
            // 字段无默认值），故每次加字段都会在此类字面量构造处编译失败。
            // 本轮为它补齐；若后续频繁加字段，应给 SessionData 实现 Default。
            project_root: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: std::collections::HashMap::new(),
            rewind_undo_snapshot: None,
            // 测试用最小会话：无任务事件流
            task_events: Vec::new(),
            entry_tree: None,
            message_feedback: Vec::new(),
        }
    }

    fn make_user_message(content: &str) -> ChatMessage {
        ChatMessage {
            id: None,
            role: "user".to_string(),
            content: MessageContent::Text(content.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        }
    }

    #[test]
    fn test_filter_events_max_rounds_zero_does_not_panic() {
        use sinocode_core::agent::AgentStreamEvent;
        let evs = vec![AgentStreamEvent::User {
            content: "第一轮".to_string(),
            images: Vec::new(),
            created_at: None,
        }];
        assert!(
            filter_events_max_rounds(&evs, Some(0)).is_empty(),
            "max_rounds=0 应返回空集合且不 panic"
        );
        assert_eq!(filter_events_max_rounds(&evs, Some(1)).len(), 1);
        assert_eq!(filter_events_max_rounds(&evs, None).len(), 1);
    }

    #[test]
    fn test_map_session_messages_includes_timestamp() {
        let data = make_test_data(vec![make_user_message("hello")], None);
        let messages = map_session_messages(&data);
        assert_eq!(messages.len(), 1);
        let ts = messages[0].get("timestamp").and_then(|v| v.as_str());
        assert!(ts.is_some(), "timestamp 字段应存在");
        let ts_str = ts.unwrap();
        assert!(!ts_str.is_empty(), "timestamp 不应为空字符串: {}", ts_str);
        // 验证为合法 RFC3339 时间戳
        assert!(
            chrono::DateTime::parse_from_rfc3339(ts_str).is_ok(),
            "timestamp 应为合法 RFC3339 格式: {}",
            ts_str
        );
    }

    #[test]
    fn test_map_session_messages_includes_model() {
        // 有模型名：应出现在映射结果中
        let data_with_model =
            make_test_data(vec![make_user_message("hi")], Some("gpt-5".to_string()));
        let messages_with = map_session_messages(&data_with_model);
        let model_val = messages_with[0].get("model").and_then(|v| v.as_str());
        assert_eq!(model_val, Some("gpt-5"), "model 字段应为 gpt-5");

        // 无模型名：model 字段应为 null
        let data_no_model = make_test_data(vec![make_user_message("hi")], None);
        let messages_without = map_session_messages(&data_no_model);
        let model_null = messages_without[0].get("model");
        assert!(
            model_null.is_some() && model_null.unwrap().is_null(),
            "无 model 时字段应为 null"
        );
    }

    #[test]
    fn test_map_session_messages_tokens_used_null() {
        let data = make_test_data(vec![make_user_message("hello")], None);
        let messages = map_session_messages(&data);
        let tokens = messages[0].get("tokensUsed");
        assert!(
            tokens.is_some() && tokens.unwrap().is_null(),
            "tokensUsed 应为 null（无 per-message token 统计）"
        );
    }

    /// 会话恢复的目标状态：取事件流最后一条 GoalUpdated（含 None 墓碑），
    /// 无事件/无 GoalUpdated 时为 None——上一会话的目标不得残留。
    #[test]
    fn goal_condition_from_events_takes_last_snapshot() {
        let goal = sinocode_core::goal_evaluator::GoalCondition::custom("修复缺陷", vec![]);
        let events = vec![
            AgentStreamEvent::GoalUpdated {
                condition: Some(goal.clone()),
                criteria_evaluations: Vec::new(),
            },
            AgentStreamEvent::System("中间事件".to_string()),
            AgentStreamEvent::GoalUpdated {
                condition: None,
                criteria_evaluations: Vec::new(),
            },
        ];
        assert_eq!(
            sinocode_core::session_store::SessionGoalState::from_events(Some(&events)),
            Some(sinocode_core::session_store::SessionGoalState::Cleared),
            "最后一条 None 快照必须保留显式清除墓碑"
        );

        let events_set = vec![AgentStreamEvent::GoalUpdated {
            condition: Some(goal.clone()),
            criteria_evaluations: Vec::new(),
        }];
        let restored =
            sinocode_core::session_store::SessionGoalState::from_events(Some(&events_set))
                .and_then(|state| state.condition().cloned())
                .expect("应恢复目标");
        assert_eq!(restored.description, "修复缺陷");

        assert!(sinocode_core::session_store::SessionGoalState::from_events(None).is_none());
        let no_goal = vec![AgentStreamEvent::System("无关事件".to_string())];
        assert!(
            sinocode_core::session_store::SessionGoalState::from_events(Some(&no_goal)).is_none()
        );
    }

    #[test]
    fn test_map_session_messages_preserves_legacy_fields() {
        // 验证原有字段仍然存在（向后兼容）
        let data = make_test_data(vec![make_user_message("hello")], None);
        let messages = map_session_messages(&data);
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].get("role").and_then(|v| v.as_str()),
            Some("user")
        );
        // content 是 MessageContent::Text，序列化后应为字符串
        assert!(messages[0].get("content").is_some(), "content 字段应存在");
        // toolCalls 和 toolCallId 应存在（即使为 null）
        assert!(
            messages[0].get("toolCalls").is_some(),
            "toolCalls 字段应存在"
        );
        assert!(
            messages[0].get("toolCallId").is_some(),
            "toolCallId 字段应存在"
        );
    }

    #[test]
    fn test_map_session_messages_independent_timestamp_per_message() {
        // R30 修复：每条消息应有独立 timestamp，而非共享会话级 updated_at
        // 1. 新会话（无 timestamp_secs 的旧消息兜底）：应递增
        let data = make_test_data(
            vec![
                make_user_message("first"),
                make_user_message("second"),
                make_user_message("third"),
            ],
            Some("claude-sonnet-4".to_string()),
        );
        let messages = map_session_messages(&data);
        assert_eq!(messages.len(), 3);
        let ts1 = messages[0]
            .get("timestamp")
            .and_then(|v| v.as_str())
            .unwrap();
        let ts2 = messages[1]
            .get("timestamp")
            .and_then(|v| v.as_str())
            .unwrap();
        let ts3 = messages[2]
            .get("timestamp")
            .and_then(|v| v.as_str())
            .unwrap();
        // 旧会话兜底：每条消息 idx*5 秒偏移 → 至少不同
        assert_ne!(
            ts1, ts2,
            "第 1、2 条旧会话消息 timestamp 应不同（兜底 +5s 偏移）"
        );
        assert_ne!(ts2, ts3, "第 2、3 条旧会话消息 timestamp 应不同");
        assert_eq!(
            messages[0].get("model").and_then(|v| v.as_str()),
            Some("claude-sonnet-4")
        );
        assert_eq!(
            messages[2].get("model").and_then(|v| v.as_str()),
            Some("claude-sonnet-4")
        );
    }

    #[test]
    fn test_map_session_messages_empty_messages() {
        // 空消息列表应返回空数组
        let data = make_test_data(vec![], None);
        let messages = map_session_messages(&data);
        assert!(messages.is_empty(), "空消息列表应返回空数组");
    }

    #[test]
    fn test_branch_session_data_preserves_messages() {
        // 构造源会话：3 条消息，无父会话
        let source = make_test_data(
            vec![
                make_user_message("第一条"),
                make_user_message("第二条"),
                make_user_message("第三条"),
            ],
            Some("deepseek-chat".to_string()),
        );
        let source_id = source.id.clone();

        // 生成分支
        let branched = branch_session_data(&source, &source_id);

        // 断言：新 ID 与源 ID 不同
        assert_ne!(branched.id, source_id, "分支会话 ID 必须与源会话不同");
        // 断言：parent_session_id 指向源会话
        assert_eq!(
            branched.parent_session_id,
            Some(source_id.clone()),
            "parent_session_id 应指向源会话"
        );
        // 断言：消息历史完整保留
        assert_eq!(branched.messages.len(), 3, "分支会话应保留全部 3 条消息");
        // 断言：状态重置为 New
        assert_eq!(branched.status, SessionStatus::New, "分支会话状态应为 New");
        // 断言：标题与模型保留
        assert_eq!(branched.title, source.title, "标题应保留");
        assert_eq!(branched.model, source.model, "模型应保留");
        // 断言：快照与事件重置
        assert!(branched.snapshots.is_empty(), "快照应清空");
        assert!(branched.events.is_none(), "事件应清空");
        assert!(
            branched.agent_loop_state.is_none(),
            "agent_loop_state 应清空"
        );
        // 断言：源会话未被修改
        assert!(source.parent_session_id.is_none(), "源会话不应被修改");
        assert_eq!(source.messages.len(), 3, "源会话消息不应被修改");
    }
}
