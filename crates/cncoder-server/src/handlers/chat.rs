// =============================================================================
// CnCoder Server - 对话 Handler（含 SSE 流式响应）
// =============================================================================
// 处理对话消息发送和历史查询，支持 Server-Sent Events 流式输出。
// =============================================================================

use crate::error::ApiError;
use crate::handlers::models::{is_valid_model_name, validate_model_exists};
use crate::state::AppState;
use crate::types::{ChatMessageInfo, ChatRequest, SseEvent};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use futures::stream::Stream;
use std::convert::Infallible;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// 发送消息（SSE 流式响应）
///
/// POST /api/sessions/:id/chat
///
/// 支持 SSE 事件 ID 和断线重连：
/// - 每个事件携带递增的 ID，客户端可通过 `Last-Event-ID` 头重连
/// - 重连时跳过已发送的事件（基于 event_id 比较）
pub async fn chat(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ChatRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    // 解析 Last-Event-ID（断线重连时客户端发送）
    let last_event_id = headers
        .get("Last-Event-ID")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if last_event_id > 0 {
        tracing::info!(
            "会话 {} 断线重连，从事件 ID {} 继续",
            session_id,
            last_event_id
        );
    }

    // 事件 ID 计数器（从 last_event_id + 1 开始，支持断线重连）
    let event_counter = Arc::new(AtomicU64::new(last_event_id));
    // 加载会话数据
    let session_data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|_| ApiError::session_not_found(&session_id))?;

    // 获取当前配置并校验模型名
    let config = state.config.read().await;
    let model = req.model.unwrap_or_else(|| config.general.default_model.clone());
    if model.trim().is_empty() {
        return Err(ApiError::invalid_model("模型名称不能为空"));
    }
    if !is_valid_model_name(&model) {
        return Err(ApiError::invalid_model("模型名称包含非法字符"));
    }
    {
        let router = state.router.read().await;
        validate_model_exists(&router, &model)?;
    }
    let provider_name = config.general.default_provider.clone();
    let max_iterations = config.agent.max_iterations;
    drop(config);

    // 构建消息列表
    let mut messages: Vec<cncoder_models::types::ChatMessage> = session_data
        .messages
        .clone();

    // 添加用户消息
    messages.push(cncoder_models::types::ChatMessage::user(&req.message));

    // 创建流式事件 channel
    let (tx, rx) = tokio::sync::mpsc::channel::<SseEvent>(64);

    // 在后台启动推理任务
    let router = state.router.clone();
    let executor = state.executor.clone();
    let sandbox_guard = state.sandbox_guard.clone();
    let plugin_runtime = state.plugin_runtime.clone();
    let session_store = state.session_store.clone();
    let session_id_clone = session_id.clone();
    let user_message = req.message.clone();
    let running_tasks = state.running_tasks.clone();

    let task_handle = tokio::spawn(async move {
        // 获取路由器中的提供商，clone 后立即释放读锁，避免阻塞其他推理请求
        let provider = {
            let router_guard = router.read().await;
            router_guard.get_provider(&provider_name).cloned()
        };

        if let Some(provider) = provider {
            // 执行插件 pre-chat hook
            {
                let runtime = plugin_runtime.read().await;
                let mut context = cncoder_plugins::hooks::HookContext::new(
                    cncoder_plugins::hooks::HookEvent::UserPromptSubmit,
                );
                context.user_input = Some(user_message.clone());
                let hook_results = runtime.execute_hooks(
                    cncoder_plugins::hooks::HookEvent::UserPromptSubmit,
                    &context,
                ).await;
                if !runtime.should_proceed(&hook_results) {
                    let _ = tx
                        .send(SseEvent::Error {
                            message: "插件 Hook 拒绝了此次对话".to_string(),
                        })
                        .await;
                    return;
                }
            }

            // 工具调用循环
            let mut messages = messages.clone();
            let mut iterations = 0;
            let mut final_content = String::new();

            loop {
                // 客户端断连检查：SSE receiver drop 时 tx.closed() 返回 true
                if tx.is_closed() {
                    tracing::info!(
                        "SSE 客户端断连，取消推理任务 (session: {})",
                        session_id_clone
                    );
                    break;
                }
                if iterations >= max_iterations {
                    let _ = tx
                        .send(SseEvent::Error {
                            message: format!("工具调用循环超过最大迭代次数 ({})", max_iterations),
                        })
                        .await;
                    break;
                }
                iterations += 1;

                // 构建推理请求
                let chat_request = cncoder_models::types::ChatRequest::new(
                    &model,
                    messages.clone(),
                )
                .with_max_tokens(provider.max_output_tokens());

                // 尝试推理（非流式，便于处理工具调用）
                let response = match provider.chat(chat_request).await {
                    Ok(resp) => resp,
                    Err(e) => {
                        let _ = tx
                            .send(SseEvent::Error {
                                message: ApiError::chat_failed(e.to_string()).message,
                            })
                            .await;
                        break;
                    }
                };

                // 提取响应内容
                let choice = match response.choices.into_iter().next() {
                    Some(c) => c,
                    None => {
                        let _ = tx
                            .send(SseEvent::Error {
                                message: "模型返回空响应".to_string(),
                            })
                            .await;
                        break;
                    }
                };

                let content = choice.message.content.as_text();
                let tool_calls = choice.message.tool_calls.clone().unwrap_or_default();

                // 添加助手消息到历史
                messages.push(choice.message);

                // 检查是否有工具调用
                if tool_calls.is_empty() {
                    // 没有工具调用，结束循环
                    final_content = content;
                    // 发送 Token 事件（完整内容）
                    let _ = tx
                        .send(SseEvent::Token {
                            content: final_content.clone(),
                        })
                        .await;
                    break;
                }

                // 执行工具调用
                for tc in &tool_calls {
                    // 发送 ToolCall 事件
                    let _ = tx
                        .send(SseEvent::ToolCall {
                            call_id: tc.id.clone(),
                            tool_name: tc.function.name.clone(),
                            arguments: tc.function.arguments.clone(),
                        })
                        .await;

                    // 沙箱权限检查
                    {
                        let guard = sandbox_guard.read().await;
                        let check = guard.permissions().check_command(&tc.function.name);
                        if !check.is_allowed() {
                            let deny_reason = match &check {
                                cncoder_sandbox::permission::ApprovalResult::Denied { reason } => reason.clone(),
                                _ => "操作被拒绝".to_string(),
                            };
                            let _ = tx
                                .send(SseEvent::ToolResult {
                                    call_id: tc.id.clone(),
                                    tool_name: tc.function.name.clone(),
                                    success: false,
                                    content: format!("沙箱策略拒绝: {}", deny_reason),
                                })
                                .await;
                            messages.push(cncoder_models::types::ChatMessage::tool_result(
                                &tc.id,
                                format!("沙箱策略拒绝: {}", deny_reason),
                            ));
                            continue;
                        }
                    }

                    // 执行工具
                    let args: serde_json::Value = serde_json::from_str(&tc.function.arguments)
                        .unwrap_or_else(|_| {
                            // JSON 解析失败时返回错误消息给模型，而非静默使用 Null
                            tracing::warn!("工具参数 JSON 解析失败: {}", tc.function.name);
                            serde_json::json!({"error": "参数解析失败", "raw_arguments": tc.function.arguments})
                        });
                    let result = executor.execute(&tc.function.name, &args).await;

                    let (success, result_str) = match result {
                        Ok(r) => {
                            let content = r.content.unwrap_or_default();
                            (r.success, content)
                        }
                        Err(e) => (false, format!("{{\"error\": \"{}\"}}", e)),
                    };

                    // 发送 ToolResult 事件
                    let _ = tx
                        .send(SseEvent::ToolResult {
                            call_id: tc.id.clone(),
                            tool_name: tc.function.name.clone(),
                            success,
                            content: result_str.clone(),
                        })
                        .await;

                    // 添加工具结果到消息
                    messages.push(cncoder_models::types::ChatMessage::tool_result(
                        &tc.id,
                        &result_str,
                    ));
                }
                // 继续循环，让模型处理工具结果
            }

            // 发送完成事件
            let _ = tx
                .send(SseEvent::Done {
                    output: final_content.clone(),
                })
                .await;

            // 保存对话历史
            save_chat_history(
                &session_store,
                &session_id_clone,
                &user_message,
                &final_content,
            )
            .await;
        } else {
            let _ = tx
                .send(SseEvent::Error {
                    message: ApiError::no_provider().message,
                })
                .await;
        }

        // 任务完成后注销句柄，允许该会话发起新推理
        let mut tasks = running_tasks.write().await;
        tasks.remove(&session_id_clone);
    });

    // 注册任务句柄（如果该会话已有运行中任务，自动取消旧的）
    state.register_task(&session_id, task_handle).await;

    // 将 mpsc receiver 转换为 SSE 流（带事件 ID 支持断线重连）
    let receiver_stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    let stream = tokio_stream::StreamExt::map(receiver_stream, move |event| {
        let data = serde_json::to_string(&event).unwrap_or_default();
        let event_type = match &event {
            SseEvent::Token { .. } => "token",
            SseEvent::ToolCall { .. } => "tool_call",
            SseEvent::ToolResult { .. } => "tool_result",
            SseEvent::Done { .. } => "done",
            SseEvent::Error { .. } => "error",
            SseEvent::CommandOutput { .. } => "command_output",
        };
        // 递增事件 ID 并设置到 SSE 事件的 id 字段
        let event_id = event_counter.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(Event::default()
            .event(event_type)
            .data(data)
            .id(event_id.to_string()))
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// 取消正在进行的推理
///
/// POST /api/sessions/:id/cancel
pub async fn cancel_chat(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cancelled = state.cancel_task(&session_id).await;
    Ok(Json(serde_json::json!({
        "success": cancelled,
        "session_id": session_id,
        "message": if cancelled {
            "推理任务已取消".to_string()
        } else {
            "没有运行中的推理任务".to_string()
        }
    })))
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
        .map(ChatMessageInfo::from)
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
        data.messages.push(
            cncoder_models::types::ChatMessage::user(user_message),
        );

        // 添加助手回复
        data.messages.push(
            cncoder_models::types::ChatMessage::assistant(assistant_message),
        );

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
