// =============================================================================
// CnCoder Server - 对话 Handler（含 SSE 流式响应）
// =============================================================================
// 处理对话消息发送和历史查询，支持 Server-Sent Events 流式输出。
// =============================================================================

use crate::error::ApiError;
use crate::state::AppState;
use crate::types::{ChatMessageInfo, ChatRequest, SseEvent};
use axum::extract::{Path, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use futures::stream::Stream;
use std::convert::Infallible;

/// 发送消息（SSE 流式响应）
///
/// POST /api/sessions/:id/chat
pub async fn chat(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(req): Json<ChatRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    // 加载会话数据
    let session_data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|_| ApiError::session_not_found(&session_id))?;

    // 获取当前配置
    let config = state.config.read().await;
    let model = req.model.unwrap_or_else(|| config.general.default_model.clone());
    let provider_name = config.general.default_provider.clone();
    drop(config);

    // 构建消息列表
    let mut messages: Vec<cncoder_models::types::ChatMessage> = session_data
        .messages
        .iter()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();

    // 添加用户消息
    messages.push(cncoder_models::types::ChatMessage::user(&req.message));

    // 创建流式事件 channel
    let (tx, rx) = tokio::sync::mpsc::channel::<SseEvent>(64);

    // 在后台启动推理任务
    let router = state.router.clone();
    let _executor = state.executor.clone();
    let session_store = state.session_store.clone();
    let session_id_clone = session_id.clone();
    let user_message = req.message.clone();

    tokio::spawn(async move {
        // 获取路由器中的提供商
        let router_guard = router.read().await;

        // 尝试获取提供商进行推理
        let provider = router_guard.get_provider(&provider_name).cloned();

        if let Some(provider) = provider {
            // 构建推理请求
            let chat_request = cncoder_models::types::ChatRequest::new(&model, messages.clone())
                .with_max_tokens(provider.max_output_tokens());

            // 尝试流式推理
            match provider.chat_stream(chat_request).await {
                Ok(mut stream) => {
                    let mut full_content = String::new();

                    while let Some(chunk_result) = futures::StreamExt::next(&mut stream).await {
                        match chunk_result {
                            Ok(chunk) => {
                                for choice in chunk.choices {
                                    if let Some(token) = choice.delta.content {
                                        full_content.push_str(&token);
                                        let _ = tx
                                            .send(SseEvent::Token { content: token })
                                            .await;
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::warn!("流式响应块错误: {}", e);
                            }
                        }
                    }

                    // 发送完成事件
                    let _ = tx
                        .send(SseEvent::Done {
                            output: full_content.clone(),
                        })
                        .await;

                    // 保存对话历史
                    save_chat_history(
                        &session_store,
                        &session_id_clone,
                        &user_message,
                        &full_content,
                    )
                    .await;
                }
                Err(_) => {
                    // 流式不可用，回退到非流式
                    let chat_request =
                        cncoder_models::types::ChatRequest::new(&model, messages.clone())
                            .with_max_tokens(provider.max_output_tokens());

                    match provider.chat(chat_request).await {
                        Ok(response) => {
                            let content = response
                                .choices
                                .into_iter()
                                .next()
                                .map(|c| c.message.content)
                                .unwrap_or_default();

                            // 将完整内容作为单个 Token 发送
                            let _ = tx
                                .send(SseEvent::Token {
                                    content: content.clone(),
                                })
                                .await;
                            let _ = tx.send(SseEvent::Done { output: content.clone() }).await;

                            // 保存对话历史
                            save_chat_history(
                                &session_store,
                                &session_id_clone,
                                &user_message,
                                &content,
                            )
                            .await;
                        }
                        Err(e) => {
                            let _ = tx
                                .send(SseEvent::Error {
                                    message: e.to_string(),
                                })
                                .await;
                        }
                    }
                }
            }
        } else {
            let _ = tx
                .send(SseEvent::Error {
                    message: format!("提供商 {} 未注册", provider_name),
                })
                .await;
        }
    });

    // 将 mpsc receiver 转换为 SSE 流
    let receiver_stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    let stream = tokio_stream::StreamExt::map(receiver_stream, |event| {
        let data = serde_json::to_string(&event).unwrap_or_default();
        let event_type = match &event {
            SseEvent::Token { .. } => "token",
            SseEvent::ToolCall { .. } => "tool_call",
            SseEvent::ToolResult { .. } => "tool_result",
            SseEvent::Done { .. } => "done",
            SseEvent::Error { .. } => "error",
        };
        Ok(Event::default().event(event_type).data(data))
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// 获取对话历史
///
/// GET /api/sessions/:id/messages
pub async fn get_messages(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<Vec<ChatMessageInfo>>, ApiError> {
    let data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|_| ApiError::session_not_found(&session_id))?;

    let messages: Vec<ChatMessageInfo> = data
        .messages
        .iter()
        .filter_map(|v| {
            let msg: Option<cncoder_models::types::ChatMessage> =
                serde_json::from_value(v.clone()).ok();
            msg.as_ref().map(ChatMessageInfo::from)
        })
        .collect();

    Ok(Json(messages))
}

/// 保存对话历史到会话存储
async fn save_chat_history(
    session_store: &cncoder_core::SessionStore,
    session_id: &str,
    user_message: &str,
    assistant_message: &str,
) {
    // 重新加载会话数据
    if let Ok(mut data) = session_store.load(session_id).await {
        // 添加用户消息
        data.messages.push(serde_json::to_value(
            cncoder_models::types::ChatMessage::user(user_message),
        ).unwrap_or_default());

        // 添加助手回复
        data.messages.push(serde_json::to_value(
            cncoder_models::types::ChatMessage::assistant(assistant_message),
        ).unwrap_or_default());

        // 更新时间
        data.updated_at = chrono::Utc::now();

        // 如果没有标题，用第一条用户消息设置标题
        if data.title.is_none() {
            let title = if user_message.chars().count() > 50 {
                format!("{}...", user_message.chars().take(50).collect::<String>())
            } else {
                user_message.to_string()
            };
            data.title = Some(title);
        }

        // 保存
        if let Ok(json) = serde_json::to_string_pretty(&data) {
            let home = match dirs::home_dir() {
                Some(h) => h,
                None => return,
            };
            let dir = home.join(".cncoder").join("sessions");
            let file_path = dir.join(format!("{}.json", session_id));
            let _ = tokio::fs::write(&file_path, json).await;
        }
    }
}
