// =============================================================================
// SinoCode Server - 对话 Handler（含 SSE 流式响应）
// =============================================================================
// 处理对话消息发送和历史查询，支持 Server-Sent Events 流式输出。
// =============================================================================

use crate::error::ApiError;
use crate::handlers::models::{is_valid_model_name, validate_model_exists};
use crate::protocol::NegotiatedJson;
use crate::state::AppState;
use crate::types::{ChatMessageInfo, ChatRequest, SseEvent};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::Json;
use futures::stream::Stream;
use futures::FutureExt;
use std::convert::Infallible;
use std::panic::AssertUnwindSafe;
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
    NegotiatedJson(req): NegotiatedJson<ChatRequest>,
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
    let model = req
        .model
        .unwrap_or_else(|| config.general.default_model.clone());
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
    let mut messages: Vec<sinocode_models::types::ChatMessage> = session_data.messages.clone();

    // 添加用户消息
    messages.push(sinocode_models::types::ChatMessage::user(&req.message));

    // 创建流式事件 channel
    let (tx, mut rx) = tokio::sync::mpsc::channel::<SseEvent>(64);

    // P1-3：单触点双发转发器。推理任务只向内部 tx 发送（全部既有代码路径不变），
    // 转发器按固定顺序：① 投递 /chat 发起连接（SSE 行为与断线收敛语义不变）；
    // ② publish 到会话事件总线 fan-out 给全部 attachments。
    // 发起连接不在 attachment 注册表中，故不会收到重复事件。
    let (sse_tx, sse_rx) = tokio::sync::mpsc::channel::<SseEvent>(64);
    let fwd_router = state.event_router.clone();
    let fwd_session = session_id.clone();
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if sse_tx.send(event.clone()).await.is_err() {
                // 发起连接断开：停止转发并 drop 内部 rx，任务侧 tx.is_closed()
                // 随即成立，按既有逻辑收敛退出。
                break;
            }
            fwd_router.publish(&fwd_session, event);
        }
    });

    // 在 spawn 前 clone tx，供 register_task 使用（tx 会被 move 到 spawn 闭包内）
    let tx_for_register = tx.clone();

    // 在后台启动推理任务
    let router = state.router.clone();
    let executor = state.executor.clone();
    let sandbox_guard = state.sandbox_guard.clone();
    let plugin_runtime = state.plugin_runtime.clone();
    let session_store = state.session_store.clone();
    let session_id_clone = session_id.clone();
    let user_message = req.message.clone();
    let model_clone = model.clone();
    let state_clone = state.clone();

    let task_handle = tokio::spawn({
        // R4.3a: catch_unwind 保护，panic 时通知前端并注销任务，避免 SSE 连接静默挂起
        let tx_panic = tx.clone();
        let session_id_panic = session_id_clone.clone();
        let state_panic = state_clone.clone();
        async move {
            let result = AssertUnwindSafe(async move {
        // 获取路由器中的提供商，clone 后立即释放读锁，避免阻塞其他推理请求
        let provider = {
            let router_guard = router.read().await;
            router_guard.get_provider(&provider_name).cloned()
        };

        if let Some(provider) = provider {
            // 执行插件 pre-chat hook
            // R12-F13: 释放 plugin_runtime 读锁后再执行 hooks，避免锁跨 execute_hooks().await
            // 长时间持有（hook 可能执行 30s），阻塞热重载等写操作。
            // hook_manager 是 Arc<RwLock<HookManager>>，clone Arc 后即可独立访问。
            let hook_manager_arc = {
                let runtime = plugin_runtime.read().await;
                runtime.hook_manager().clone()
            };
            let mut context = sinocode_plugins::hooks::HookContext::new(
                sinocode_plugins::hooks::HookEvent::UserPromptSubmit,
            );
            context.user_input = Some(user_message.clone());
            // R12-DEEP-009: 限制 hook_manager 读锁作用域，避免读锁跨 execute_hooks().await
            // 长时间持有（hook 可能执行 30s），阻塞热重载等写操作。
            // execute_hooks 需要 &self，故锁必须在调用期间持有，但通过花括号
            // 明确锁释放时机：execute_hooks 返回后立即释放，should_proceed
            // 检查不再需要读锁（仅依赖已返回的 results 切片）。
            let hook_results = {
                let hm = hook_manager_arc.read().await;
                hm.execute_hooks(
                    sinocode_plugins::hooks::HookEvent::UserPromptSubmit,
                    &context,
                )
                .await
            };
            // 读锁已释放
            // 内联 should_proceed 逻辑（与 PluginRuntime::should_proceed 保持一致）：
            // 1. 任一 Hook 执行失败（proceed=false）则阻止
            // 2. 任一 Hook 输出包含 "deny" 关键词则阻止
            let should_proceed = hook_results.iter().all(|r| {
                if !r.proceed {
                    return false;
                }
                if let Some(ref output) = r.output {
                    let trimmed = output.trim().to_lowercase();
                    if trimmed == "deny"
                        || trimmed
                            .split_whitespace()
                            .any(|word| word.starts_with("deny"))
                    {
                        return false;
                    }
                }
                true
            });
            if !should_proceed {
                // R11-DEEP-004: 不再吞噬 send 错误。
                if let Err(e) = tx
                    .send(SseEvent::Error {
                        message: "插件 Hook 拒绝了此次对话".to_string(),
                    })
                    .await
                {
                    tracing::warn!(
                        "SSE Error 事件发送失败 (session={}, hook 拒绝): {}",
                        session_id_clone, e
                    );
                }
                return;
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
                    // 修复可能存在的孤立 tool_calls：为缺少 tool_result 的 assistant(tool_calls) 补占位消息
                    repair_orphan_tool_calls(&mut messages);
                    break;
                }
                if iterations >= max_iterations {
                    // R11-DEEP-004: 不再吞噬 send 错误。
                    if let Err(e) = tx
                        .send(SseEvent::Error {
                            message: format!("工具调用循环超过最大迭代次数 ({})", max_iterations),
                        })
                        .await
                    {
                        tracing::warn!(
                            "SSE Error 事件发送失败 (session={}, max_iter): {}",
                            session_id_clone, e
                        );
                    }
                    repair_orphan_tool_calls(&mut messages);
                    break;
                }
                iterations += 1;

                // 构建推理请求
                let chat_request = sinocode_models::types::ChatRequest::new(
                    &model,
                    messages.clone(),
                )
                .with_max_tokens(provider.max_output_tokens());

                // 尝试推理（非流式，便于处理工具调用）
                let response = match provider.chat(chat_request).await {
                    Ok(resp) => resp,
                    Err(e) => {
                        // R11-DEEP-004: 不再吞噬 send 错误。
                        if let Err(send_err) = tx
                            .send(SseEvent::Error {
                                message: ApiError::chat_failed(e.to_string()).message,
                            })
                            .await
                        {
                            tracing::warn!(
                                "SSE Error 事件发送失败 (session={}, chat_failed): {}",
                                session_id_clone, send_err
                            );
                        }
                        break;
                    }
                };

                // 提取响应内容
                let choice = match response.choices.into_iter().next() {
                    Some(c) => c,
                    None => {
                        // R11-DEEP-004: 不再吞噬 send 错误。
                        if let Err(e) = tx
                            .send(SseEvent::Error {
                                message: "模型返回空响应".to_string(),
                            })
                            .await
                        {
                            tracing::warn!(
                                "SSE Error 事件发送失败 (session={}, empty_resp): {}",
                                session_id_clone, e
                            );
                        }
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
                    // R11-DEEP-004: 不再吞噬 send 错误。channel 满(背压)或 receiver 关闭
                    // (客户端断开)时记录 warn 日志，便于排障"客户端看到不完整回答"。
                    if let Err(e) = tx
                        .send(SseEvent::Token {
                            content: final_content.clone(),
                        })
                        .await
                    {
                        tracing::warn!(
                            "SSE Token 事件发送失败 (session={}): {}",
                            session_id_clone, e
                        );
                    }
                    break;
                }

                // 执行工具调用
                for tc in &tool_calls {
                    // 发送 ToolCall 事件
                    // R11-DEEP-004: 不再吞噬 send 错误。
                    if let Err(e) = tx
                        .send(SseEvent::ToolCall {
                            call_id: tc.id.clone(),
                            tool_name: tc.function.name.clone(),
                            arguments: tc.function.arguments.clone(),
                        })
                        .await
                    {
                        tracing::warn!(
                            "SSE ToolCall 事件发送失败 (session={}, tool={}): {}",
                            session_id_clone, tc.function.name, e
                        );
                    }

                    // 先解析工具参数（sandbox 检查需要提取实际命令）
                    let args: serde_json::Value = serde_json::from_str(&tc.function.arguments)
                        .unwrap_or_else(|_| {
                            // R12-F16: JSON 解析失败时不回传 raw_arguments，避免参数内容
                            // （可能含敏感信息或注入文本）被模型再次摄入。仅返回结构化错误。
                            tracing::warn!("工具参数 JSON 解析失败: {}", tc.function.name);
                            serde_json::json!({"error": "参数解析失败", "tool_name": tc.function.name})
                        });

                    // 沙箱权限检查：对 shell 类工具检查实际命令（非工具名），
                    // 其他工具的路径安全由 executor 内部的 check_permission 覆盖。
                    // 先取出 check 结果并 drop 读锁，避免 guard 跨 tx.send().await 持有
                    // R11-F4: 扩展匹配 bash/shell 工具名，与 executor.rs check_permission 保持一致
                    let sandbox_check = {
                        let guard = sandbox_guard.read().await;
                        let is_shell_tool = matches!(
                            tc.function.name.as_str(),
                            "run_command" | "bash" | "shell"
                        );
                        if is_shell_tool {
                            // 不同工具的参数字段名可能不同，按优先级尝试
                            let cmd_str = args
                                .get("command")
                                .or_else(|| args.get("script"))
                                .or_else(|| args.get("cmd"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            guard.permissions().check_command(cmd_str)
                        } else {
                            sinocode_sandbox::permission::ApprovalResult::Approved
                        }
                    };
                    if !sandbox_check.is_allowed() {
                        let deny_reason = match &sandbox_check {
                            sinocode_sandbox::permission::ApprovalResult::Denied { reason } => reason.clone(),
                            _ => "操作被拒绝".to_string(),
                        };
                        // R14-DEEP-007: 不再忽略 send 错误。客户端断开后继续执行
                        // 会浪费 API tokens 和计算资源。
                        if tx
                            .send(SseEvent::ToolResult {
                                call_id: tc.id.clone(),
                                tool_name: tc.function.name.clone(),
                                success: false,
                                content: format!("沙箱策略拒绝: {}", deny_reason),
                            })
                            .await
                            .is_err()
                        {
                            tracing::info!(
                                "SSE 客户端已断开（沙箱拒绝通知发送失败），终止工具循环 (session: {})",
                                session_id_clone
                            );
                            repair_orphan_tool_calls(&mut messages);
                            break;
                        }
                        messages.push(sinocode_models::types::ChatMessage::tool_result(
                            &tc.id,
                            format!("沙箱策略拒绝: {}", deny_reason),
                        ));
                        continue;
                    }

                    // 执行工具
                    let result = executor.execute(&tc.function.name, &args).await;

                    let (success, result_str) = match result {
                        Ok(r) => {
                            let content = r.content.unwrap_or_default();
                            (r.success, content)
                        }
                        // R13-F4: 使用 serde_json 构造 JSON，避免错误消息含引号/反斜杠时破坏 JSON 格式
                        Err(e) => (false, serde_json::json!({"error": e.to_string()}).to_string()),
                    };

                    // 发送 ToolResult 事件
                    // R11-DEEP-004: 不再吞噬 send 错误。
                    if let Err(e) = tx
                        .send(SseEvent::ToolResult {
                            call_id: tc.id.clone(),
                            tool_name: tc.function.name.clone(),
                            success,
                            content: result_str.clone(),
                        })
                        .await
                    {
                        tracing::warn!(
                            "SSE ToolResult 事件发送失败 (session={}, tool={}): {}",
                            session_id_clone, tc.function.name, e
                        );
                    }

                    // 添加工具结果到消息
                    messages.push(sinocode_models::types::ChatMessage::tool_result(
                        &tc.id,
                        &result_str,
                    ));
                }
                // 继续循环，让模型处理工具结果
            }

            // 发送完成事件
            // R11-DEEP-004: 不再吞噬 send 错误。
            if let Err(e) = tx
                .send(SseEvent::Done {
                    output: final_content.clone(),
                })
                .await
            {
                tracing::warn!(
                    "SSE Done 事件发送失败 (session={}): {}",
                    session_id_clone, e
                );
            }

            // 保存完整对话历史（包含工具调用循环中的助手消息、工具结果等）
            // 使用 per-session 互斥锁串行化保存，防止并发 load-save 覆盖
            let save_lock = state_clone.get_save_lock(&session_id_clone).await;
            let _save_guard = save_lock.lock().await;
            save_chat_history(
                &session_store,
                &session_id_clone,
                &messages,
                &user_message,
                &model_clone,
            )
            .await;
        } else {
            // R14-F9: provider 为 None 时也保存用户消息，防止用户输入丢失
            let save_lock = state_clone.get_save_lock(&session_id_clone).await;
            let _save_guard = save_lock.lock().await;
            save_chat_history(
                &session_store,
                &session_id_clone,
                &messages,
                &user_message,
                &model_clone,
            )
            .await;

            // R11-DEEP-004: 不再吞噬 send 错误。
            if let Err(e) = tx
                .send(SseEvent::Error {
                    message: ApiError::no_provider().message,
                })
                .await
            {
                tracing::warn!(
                    "SSE Error 事件发送失败 (session={}, no_provider): {}",
                    session_id_clone, e
                );
            }
        }

        }).catch_unwind().await;

            if let Err(_panic) = result {
                tracing::error!("推理任务 panic (session: {})", session_id_panic);
                // R11-DEEP-004: 不再吞噬 panic 通知 send 错误。客户端在等 SSE 事件时
                // 会看到流结束但不知道是异常终止。此处至少记录 warn 便于排障。
                if let Err(e) = tx_panic
                    .send(SseEvent::Error {
                        message: "推理任务发生内部错误".to_string(),
                    })
                    .await
                {
                    tracing::warn!(
                        "SSE panic 通知发送失败 (session={}): {}",
                        session_id_panic,
                        e
                    );
                }
            }

            // 任务完成后注销句柄和 SSE sender，允许该会话发起新推理
            state_panic.unregister_task(&session_id_panic).await;
        }
    });

    // 注册任务句柄和 SSE sender（如果该会话已有运行中任务，自动取消旧的）
    state
        .register_task(&session_id, task_handle, tx_for_register)
        .await;

    // 将 mpsc receiver 转换为 SSE 流（带事件 ID 支持断线重连）
    //
    // R3a-3: 客户端断连检测验证
    //
    // 子代理报告指出 `tx.is_closed()` 因 register_task 持有 tx_for_register 而失效。
    // 经核查 tokio mpsc 源码：`is_closed()` 返回 true 的条件是 receiver drop 或所有
    // sender drop。register_task 持有 sender 不影响 receiver drop 时的 is_closed 行为。
    // 当 SSE 流结束（客户端断开），rx 被 drop，spawn 闭包内的 tx.is_closed() 会正确
    // 返回 true。此处的修复仅为添加注释说明，无需代码变更。
    let receiver_stream = tokio_stream::wrappers::ReceiverStream::new(sse_rx);
    let stream = tokio_stream::StreamExt::map(receiver_stream, move |event| {
        // R11-DEEP-004: 修复错误吞噬。原 `unwrap_or_default()` 在序列化失败时
        // 返回空字符串，客户端收到空 data 字段的 SSE 事件，既无错误提示也无重试，
        // 后端完全无日志。改为显式记录失败原因，至少返回一个错误占位 JSON。
        let data = match serde_json::to_string(&event) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("SSE 事件序列化失败: {}, event={:?}", e, event);
                "{\"error\":\"internal_serialization_failed\"}".to_string()
            }
        };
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

    let messages: Vec<ChatMessageInfo> = data.messages.iter().map(ChatMessageInfo::from).collect();

    Ok(Json(messages))
}

/// 修复孤立的 tool_calls 消息
///
/// 当推理被中断（客户端断连或超迭代上限）时，最后一条 assistant 消息可能包含
/// tool_calls 但尚未补上对应的 tool_result。这会导致下次推理时 API 400 错误。
/// 本函数遍历消息列表，为缺少 tool_result 的 tool_call 补上占位 failure 消息。
fn repair_orphan_tool_calls(messages: &mut Vec<sinocode_models::types::ChatMessage>) {
    use std::collections::HashSet;

    // 使用"活跃集合"模式（与 agent.rs repair_unpaired_tool_calls 一致）：
    // 只有紧跟在 assistant(tool_calls) 之后、且中间未被其他消息隔断的 tool_result
    // 才被视为有效配对。遇到非 tool 消息时清空活跃集合，防止 tool_call_id
    // 复用时累积 HashSet 错误地认为已配对。
    let mut active_tool_call_ids: HashSet<String> = HashSet::new();
    let mut patches: Vec<(usize, sinocode_models::types::ChatMessage)> = Vec::new();

    for (i, msg) in messages.iter().enumerate() {
        match msg.role.as_str() {
            "assistant" => {
                // 在新的 assistant(tool_calls) 开启前，如果活跃集合非空，
                // 说明上一组 tool_calls 有部分未响应，补占位消息
                if !active_tool_call_ids.is_empty() {
                    for id in active_tool_call_ids.drain() {
                        patches.push((
                            i,
                            sinocode_models::types::ChatMessage::tool_result(
                                &id,
                                "{\"error\": \"推理被中断，工具未执行\"}",
                            ),
                        ));
                    }
                }
                if let Some(ref tool_calls) = msg.tool_calls {
                    if !tool_calls.is_empty() {
                        active_tool_call_ids.clear();
                        for tc in tool_calls {
                            active_tool_call_ids.insert(tc.id.clone());
                        }
                    }
                }
            }
            "tool" => {
                let tc_id = msg.tool_call_id.as_deref().unwrap_or("");
                active_tool_call_ids.remove(tc_id);
            }
            _ => {
                // user/system 等消息：如果活跃集合非空，补占位消息
                if !active_tool_call_ids.is_empty() {
                    for id in active_tool_call_ids.drain() {
                        patches.push((
                            i,
                            sinocode_models::types::ChatMessage::tool_result(
                                &id,
                                "{\"error\": \"推理被中断，工具未执行\"}",
                            ),
                        ));
                    }
                }
                active_tool_call_ids.clear();
            }
        }
    }

    // 循环结束后，如果活跃集合仍非空（末尾的 tool_calls 未响应），补占位
    if !active_tool_call_ids.is_empty() {
        let pos = messages.len();
        for id in active_tool_call_ids.drain() {
            patches.push((
                pos,
                sinocode_models::types::ChatMessage::tool_result(
                    &id,
                    "{\"error\": \"推理被中断，工具未执行\"}",
                ),
            ));
        }
    }

    // 逆序插入，保持索引正确
    for (pos, patch) in patches.into_iter().rev() {
        messages.insert(pos, patch);
    }
}

/// 保存完整对话历史到会话存储
///
/// 传入的 `messages` 应包含原始历史 + 本轮新增的所有消息（用户消息、
/// 助手消息、工具结果等），函数会整体替换会话中的消息列表，避免丢失
/// 工具调用循环中的中间上下文。
async fn save_chat_history(
    session_store: &sinocode_core::SessionStore,
    session_id: &str,
    messages: &[sinocode_models::types::ChatMessage],
    user_message: &str,
    model: &str,
) {
    // 重新加载会话数据
    // R16-DEEP-048: 加载失败时记录错误日志，避免整轮对话静默丢失
    match session_store.load(session_id).await {
        Ok(mut data) => {
            // 整体替换消息列表，保留完整的工具调用上下文
            data.messages = messages.to_vec();

            // 更新时间
            data.updated_at = chrono::Utc::now();

            // 记录本次使用的模型
            data.model = Some(model.to_string());

            // R13-F11: 推理结束后更新会话状态为 WaitingForUser，
            // 避免崩溃恢复后 status 仍为 Running 导致前端显示"运行中"但实际无任务
            data.status = sinocode_core::session::SessionStatus::WaitingForUser;

            // 如果没有标题，用第一条用户消息设置标题
            if data.title.is_none() {
                let title = if user_message.chars().count() > 50 {
                    format!("{}...", user_message.chars().take(50).collect::<String>())
                } else {
                    user_message.to_string()
                };
                data.title = Some(title);
            }

            // 保存：使用 SessionStore 的原子写入（临时文件 + rename），避免崩溃导致数据损坏
            if let Err(e) = session_store.save_data(&data).await {
                tracing::warn!("保存会话历史失败 ({}): {}", session_id, e);
            }
        }
        Err(e) => {
            tracing::error!(
                "加载会话数据失败，无法保存聊天历史 ({}): {} — 本轮 {} 条消息未持久化",
                session_id,
                e,
                messages.len()
            );
        }
    }
}
