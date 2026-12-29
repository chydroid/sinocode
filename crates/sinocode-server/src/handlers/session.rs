// =============================================================================
// SinoCode Server - 会话管理 Handler
// =============================================================================
// 处理会话的创建、查询、删除等操作。
// =============================================================================

use crate::error::ApiError;
use crate::protocol::NegotiatedJson;
use crate::session_router::RoutedEvent;
use crate::state::AppState;
#[cfg(test)]
use crate::types::SseEvent;
use crate::types::{CreateSessionRequest, SessionDetail, SessionInfo};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use serde::Deserialize;
use std::convert::Infallible;
use std::sync::Arc;
use tokio_stream::{Stream, StreamExt};

/// 创建新会话
///
/// POST /api/sessions
pub async fn create_session(
    State(state): State<AppState>,
    NegotiatedJson(req): NegotiatedJson<CreateSessionRequest>,
) -> Result<Json<SessionInfo>, ApiError> {
    // 生成会话 ID
    let session_id = sinocode_core::generate_session_id(None);
    let now = chrono::Utc::now();

    // 获取当前配置中的默认模型
    let config = state.config.read().await;
    let model = config.general.default_model.clone();
    let root_path = req
        .root_path
        .or_else(|| config.general.project_root.clone());
    // 会话级 plan_mode 缺省时回落到全局进程默认值（与 chat.rs 装配口径一致：
    // 全局 config.agent.plan_mode 是默认值，会话显式指定才覆盖）。
    let default_plan_mode = config.agent.plan_mode;
    drop(config);

    // R12-F3: 校验 root_path 必须是绝对路径且为有效目录
    // 防止 LLM 设置 root_path 为项目外路径后利用工具操作影响项目外文件
    if let Some(ref rp) = root_path {
        let p = std::path::Path::new(rp);
        if !p.is_absolute() {
            return Err(ApiError::bad_request(format!(
                "root_path 必须是绝对路径: {}",
                rp
            )));
        }
        if !p.is_dir() {
            return Err(ApiError::bad_request(format!(
                "root_path 不是有效目录: {}",
                rp
            )));
        }
    }

    // 构建会话数据并保存
    let session_data = sinocode_core::session_store::SessionData {
        id: session_id.clone(),
        title: req.title.clone(),
        created_at: now,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::New,
        config: sinocode_core::session::SessionConfig {
            plan_mode: req.plan_mode.unwrap_or(default_plan_mode),
            root_path,
            ..Default::default()
        },
        messages: Vec::new(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: None,
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        // 新建会话：尚无任务事件流
        task_events: Vec::new(),
        entry_tree: None,
        project_root: None,
        message_feedback: Vec::new(),
    };

    // 序列化并保存到文件
    let json = serde_json::to_string_pretty(&session_data)
        .map_err(|e| ApiError::session_create_failed(e.to_string()))?;

    // 确保存储目录存在
    let home = dirs::home_dir().ok_or_else(|| ApiError::internal("无法确定用户主目录"))?;
    let dir = home.join(".sinocode").join("sessions");
    tokio::fs::create_dir_all(&dir).await?;
    let file_path = dir.join(format!("{}.json", session_id));
    // R2.3h: 使用 temp file + rename 实现原子写入
    // 防止进程在写入过程中崩溃导致 session 文件损坏为半截 JSON
    let temp_path = dir.join(format!("{}.json.tmp", session_id));
    tokio::fs::write(&temp_path, &json).await?;
    tokio::fs::rename(&temp_path, &file_path).await?;

    tracing::info!("创建会话: {}", session_id);

    Ok(Json(SessionInfo {
        id: session_id,
        title: req.title,
        created_at: now.to_rfc3339(),
        updated_at: now.to_rfc3339(),
        status: sinocode_core::session::SessionStatus::New,
        message_count: 0,
        model,
    }))
}

/// 列出所有会话
///
/// GET /api/sessions
pub async fn list_sessions(
    State(state): State<AppState>,
) -> Result<Json<Vec<SessionInfo>>, ApiError> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let sessions: Vec<SessionInfo> = metadata_list
        .into_iter()
        .map(|m| SessionInfo {
            id: m.id,
            title: m.title,
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: m.status,
            message_count: m.message_count,
            model: m.model,
        })
        .collect();

    Ok(Json(sessions))
}

/// 获取会话详情
///
/// GET /api/sessions/:id
pub async fn get_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SessionDetail>, ApiError> {
    let data = state
        .session_store
        .load_with_continuations(&id)
        .await
        .map_err(|_| ApiError::session_not_found(&id))?;

    // 估算会话已有消息的 Token 占用：文本 + 工具调用参数 + 工具结果 + 推理内容，
    // 作为打开软件时初始化 Ctx 进度的依据（否则无推理前恒为 0%）。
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

    Ok(Json(SessionDetail {
        id: data.id,
        title: data.title,
        created_at: data.created_at.to_rfc3339(),
        updated_at: data.updated_at.to_rfc3339(),
        status: data.status,
        message_count: data.messages.len(),
        model: data.model.clone().unwrap_or_else(|| "unknown".to_string()),
        plan_mode: data.config.plan_mode,
        root_path: data.config.root_path,
        token_count,
    }))
}

/// 删除会话
///
/// DELETE /api/sessions/:id
pub async fn delete_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .session_store
        .delete(&id)
        .await
        .map_err(|_| ApiError::session_not_found(&id))?;

    // R3b-2: 清理 session_save_locks 条目，防止内存泄漏
    state.remove_save_lock(&id).await;

    // P1-3：移除会话事件总线（环形缓冲与在线 attachments 一并释放）
    state.event_router.remove_session(&id);

    tracing::info!("删除会话: {}", id);

    Ok(Json(serde_json::json!({
        "success": true,
        "message": format!("会话 {} 已删除", id)
    })))
}

// =============================================================================
// P1-3：多客户端 SSE attachments
// =============================================================================

/// `GET /api/sessions/:id/events` 的查询参数
#[derive(Debug, Deserialize)]
pub struct AttachQuery {
    /// 客户端自定 attachment ID（缺省服务端生成 UUID）
    #[serde(default)]
    pub attachment_id: Option<String>,
}

/// SSE 断开时自动注销 attachment 的 RAII 守卫（随流一起 drop）
struct AttachmentGuard {
    router: Arc<crate::session_router::SessionEventRouter>,
    session_id: String,
    attachment_id: String,
}

impl Drop for AttachmentGuard {
    fn drop(&mut self) {
        self.router.detach(&self.session_id, &self.attachment_id);
    }
}

/// 构造附件事件信封文本：共享的事件体 JSON + 顶层 seq / attachment_id。
///
/// 对照 Pi 事件扇出的引用共享口径：事件体已在 [`SharedSseEvent::new`] 里
/// 序列化一次，这里只在共享文本上拼接外壳，**不再**把 SseEvent 反序列化成
/// `serde_json::Value` 树再逐 attachment 克隆一遍。
fn routed_event_envelope(attachment_id: &str, routed: &RoutedEvent) -> String {
    routed.event.envelope(routed.seq, attachment_id)
}

/// 渲染附件事件信封：原事件扁平字段保留在顶层，仅新增 seq / attachment_id
fn render_routed_event(attachment_id: &str, routed: RoutedEvent) -> Event {
    let event_type = routed.event.event_type();
    let seq = routed.seq;
    let data = routed_event_envelope(attachment_id, &routed);
    Event::default()
        .event(event_type)
        .id(seq.to_string())
        .data(data)
}

/// 构造回放缺口提示 JSON（seq 过旧、环形缓冲无法补全）
fn replay_unavailable_payload(
    attachment_id: &str,
    from_seq: u64,
    oldest_available_seq: u64,
) -> serde_json::Value {
    serde_json::json!({
        "type": "event_replay_unavailable",
        "attachment_id": attachment_id,
        "seq": serde_json::Value::Null,
        "from_seq": from_seq,
        "oldest_available_seq": oldest_available_seq,
    })
}

/// 渲染回放缺口提示（seq 过旧、环形缓冲无法补全）
fn render_replay_unavailable(
    attachment_id: &str,
    from_seq: u64,
    oldest_available_seq: u64,
) -> Event {
    Event::default()
        .event("event_replay_unavailable")
        .data(replay_unavailable_payload(attachment_id, from_seq, oldest_available_seq).to_string())
}

/// 建立会话事件 SSE attachment（多客户端可 attach 同一会话）
///
/// `GET /api/sessions/:id/events?attachment_id=<可选>`，可带 `Last-Event-ID`
/// 请求环形缓冲增量回放。会话不存在在 SSE 建立前返回 404（区别于静默空流）。
pub async fn session_events(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<AttachQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    // 先校验会话存在（不存在 → 404），避免对无效会话静默挂空流
    state
        .session_store
        .load(&session_id)
        .await
        .map_err(|_| ApiError::session_not_found(&session_id))?;

    let last_event_id = headers
        .get("Last-Event-ID")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);

    let (attachment_id, rx, replay_unavailable) =
        state
            .event_router
            .attach(&session_id, query.attachment_id, last_event_id);

    let guard = AttachmentGuard {
        router: state.event_router.clone(),
        session_id: session_id.clone(),
        attachment_id: attachment_id.clone(),
    };

    // 回放缺口提示必须先于实时事件送达
    let render_id = attachment_id.clone();
    let prelude = if let Some(oldest) = replay_unavailable {
        vec![Ok(render_replay_unavailable(
            &render_id,
            last_event_id,
            oldest,
        ))]
    } else {
        Vec::new()
    };

    let live = tokio_stream::wrappers::ReceiverStream::new(rx)
        .map(move |routed| Ok::<_, Infallible>(render_routed_event(&render_id, routed)));
    let stream = tokio_stream::iter(prelude).chain(live);

    // guard 随流存活；SSE 断开（流 drop）即注销 attachment
    let stream = stream.map(move |item| {
        let _guard = &guard;
        item
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// 主动摘除 attachment（幂等：重复调用/不存在均 200）
///
/// `DELETE /api/sessions/:id/attachments/:attachment_id`
pub async fn detach_attachment(
    State(state): State<AppState>,
    Path((session_id, attachment_id)): Path<(String, String)>,
) -> Json<serde_json::Value> {
    let existed = state.event_router.detach(&session_id, &attachment_id);
    Json(serde_json::json!({
        "success": true,
        "session_id": session_id,
        "attachment_id": attachment_id,
        "existed": existed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_router::RoutedEvent;
    use crate::types::SharedSseEvent;
    use std::sync::Arc;

    /// 附件信封：原事件扁平字段保留，顶层新增 seq / attachment_id
    #[test]
    fn test_render_routed_event_envelope() {
        let routed = RoutedEvent {
            seq: 42,
            event: Arc::new(SharedSseEvent::new(SseEvent::Token {
                content: "你好".to_string(),
            })),
        };
        let text = routed_event_envelope("att-1", &routed);
        let value: serde_json::Value = serde_json::from_str(&text).expect("信封必须是合法 JSON");
        assert_eq!(value["type"], "token");
        assert_eq!(value["content"], "你好");
        assert_eq!(value["seq"], 42);
        assert_eq!(value["attachment_id"], "att-1");
    }

    /// 信封拼接在空载荷与特殊字符 id 下仍是合法 JSON（防 JSON 注入）
    #[test]
    fn test_shared_event_envelope_escapes_attachment_id() {
        let shared = SharedSseEvent::new(SseEvent::Done {
            output: "a\"b\\c".to_string(),
        });
        let text = shared.envelope(7, "att\"\\\n1");
        let value: serde_json::Value = serde_json::from_str(&text).expect("转义后仍是合法 JSON");
        assert_eq!(value["seq"], 7);
        assert_eq!(value["attachment_id"], "att\"\\\n1");
        assert_eq!(value["output"], "a\"b\\c");
    }

    /// 回放缺口提示载荷字段齐全
    #[test]
    fn test_render_replay_unavailable_payload() {
        let value = replay_unavailable_payload("att-2", 300, 51);
        assert_eq!(value["type"], "event_replay_unavailable");
        assert_eq!(value["attachment_id"], "att-2");
        assert_eq!(value["from_seq"], 300);
        assert_eq!(value["oldest_available_seq"], 51);
        assert!(value["seq"].is_null());
    }
}
