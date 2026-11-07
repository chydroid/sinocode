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
    //
    // 事件在**这里**唯一一次包装成 SharedSseEvent（内含唯一一次事件体序列化），
    // 之后发起连接与全部 attachment 共享同一个 Arc：对照 Pi 的引用扇出
    // （agent.ts:619-621），不再 N+2 次深拷贝大 String 载荷。
    let (sse_tx, sse_rx) =
        tokio::sync::mpsc::channel::<std::sync::Arc<crate::types::SharedSseEvent>>(64);
    let fwd_router = state.event_router.clone();
    let fwd_session = session_id.clone();
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            let shared = std::sync::Arc::new(crate::types::SharedSseEvent::new(event));
            if sse_tx.send(std::sync::Arc::clone(&shared)).await.is_err() {
                // 发起连接断开：停止转发并 drop 内部 rx，任务侧 tx.is_closed()
                // 随即成立，按既有逻辑收敛退出。
                break;
            }
            fwd_router.publish_shared(&fwd_session, shared);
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
            // 判定走 hooks 模块的同一入口：stdout 的 deny 文本与 JSON 载荷在解析阶段
            // 已折算成 proceed，这里不再另立一套关键词规则。
            let should_proceed = sinocode_plugins::hooks::results_should_proceed(&hook_results);
            if !should_proceed {
                let reason = sinocode_plugins::hooks::results_denial_reason(&hook_results)
                    .unwrap_or("插件 Hook 拒绝了此次对话");
                tracing::info!("UserPromptSubmit Hook 拒绝本次对话: {}", reason);
                // R11-DEEP-004: 不再吞噬 send 错误。
                if let Err(e) = tx
                    .send(SseEvent::Error {
                        message: format!("插件 Hook 拒绝了此次对话: {}", reason),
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

            // 模型工具清单（盲区补齐）：此前 ChatRequest 从不带工具定义——模型
            // 看不到任何工具 schema 就不会产出 tool_calls，下方 `executor.execute`
            // 的工具循环实际不可达，Server 退化为纯问答。对齐 core AgentLoop 构建
            // 工具清单的口径：`registry.visible_to_llm()`（过滤 hidden_from_llm 的
            // 废弃工具 + 缓存友好排序，见 registry 注释），经 `tool_to_definition`
            // 转换后包成 Arc，循环内每轮 `with_tools` 只做 O(1) 引用克隆。
            let model_tools = build_model_tools(&executor);

            // 上下文管理：此前 Server 完全没有压缩——messages 只增不减直至
            // max_iterations，长会话直接撞模型上下文上限。复用 core
            // ContextManager 的规则压缩 + 确定性天花板（B3 增量 token 表：
            // 1 次建表 + O(改变量)），与 TUI 独立循环同口径。
            let context_window = provider.context_window().max(1);
            let mut context_manager = sinocode_core::context::ContextManager::new(
                sinocode_core::context::TokenBudget::for_model(context_window),
                sinocode_core::context::compaction_threshold_tokens(context_window),
            );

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

                // 上下文压缩检查：会话历史本身可能已超阈值（首轮即检查），且
                // 每轮工具结果都在追加。压缩/天花板只影响发给模型的上下文，
                // 请求结束时压缩后的历史照常写回会话存储（与 core 压缩语义一致）。
                if compact_context_if_needed(&mut messages, &mut context_manager, context_window)
                {
                    tracing::info!(
                        "Server 上下文已压缩 (session={}, iteration={iterations}, messages={})",
                        session_id_clone,
                        messages.len()
                    );
                }

                // 构建推理请求（带工具定义；provider 不支持工具时省略，
                // 与 TUI/AgentLoop 的 supports_tools 门控同口径）
                let mut chat_request = sinocode_models::types::ChatRequest::new(
                    &model,
                    messages.clone(),
                );
                if !model_tools.is_empty() && provider.supports_tools() {
                    chat_request = chat_request.with_tools(std::sync::Arc::clone(&model_tools));
                }
                let chat_request = chat_request
                    .with_max_tokens(provider.max_output_tokens())
                    // 会话稳定键：同会话逐轮请求路由到同一缓存区
                    .with_prompt_cache_key(session_id_clone.clone());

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

                    // 沙箱权限检查：统一走三端共享的 `check_sandbox_for_tool`。
                    //
                    // 此前 Server 只对 run_command/bash/shell 三个 shell 类工具调
                    // `guard.permissions().check_command`，其余工具（write_file /
                    // edit_file / delete_file / move_file / copy_file / web_fetch /
                    // web_search / http_request / read_file / grep / ls …）完全不进
                    // 沙箱门——等于把 core AgentLoop 与 TUI 都有的整套检查在 Server
                    // 侧整段旁路。典型逃逸：模型用 write_file 往项目外写文件、用
                    // web_fetch 打白名单外域名、用 delete_file 删受保护的 .env /
                    // .git/*——这些在 TUI 会被硬拒或弹审批，在 Server 却直接执行。
                    //
                    // `check_sandbox_for_tool` 内部一次性完成：OperationRequest 推导
                    // （与 build_operation_request 同一份映射表）+ guard_operation
                    // 硬性检查 + 路径白名单豁免（[p] 放行 / /add-dir）+ 错误分类
                    // （Allow / Ask / Hard）。这里按三类 verdict 分别处理，与 TUI
                    // 的审批门、core 的 pending_permission_denied 语义对齐。
                    //
                    // 读锁在判定结果出来后立即 drop，不跨 tx.send().await。
                    let sandbox_verdict = {
                        sinocode_core::agent::AgentLoop::check_sandbox_for_tool(
                            &executor,
                            &sandbox_guard,
                            &tc.function.name,
                            &args,
                        )
                        .await
                    };
                    match sandbox_verdict {
                        sinocode_core::agent::SandboxVerdict::Allow => {}
                        sinocode_core::agent::SandboxVerdict::Ask(reason) => {
                            // 权限不足但可询问（严格模式白名单外命令等）。
                            // Server 无人可审批，按「拒绝并说明」处理——与 TUI 拒绝
                            // 语义一致，不静默放行也不假装有审批 UI。
                            if tx
                                .send(SseEvent::ToolResult {
                                    call_id: tc.id.clone(),
                                    tool_name: tc.function.name.clone(),
                                    success: false,
                                    content: format!("沙箱权限不足（需用户审批）: {}", reason),
                                })
                                .await
                                .is_err()
                            {
                                tracing::info!(
                                    "SSE 客户端已断开（沙箱审批需求通知发送失败），终止工具循环 (session: {})",
                                    session_id_clone
                                );
                                repair_orphan_tool_calls(&mut messages);
                                break;
                            }
                            messages.push(sinocode_models::types::ChatMessage::tool_result(
                                &tc.id,
                                format!("沙箱权限不足（需用户审批）: {}", reason),
                            ));
                            continue;
                        }
                        sinocode_core::agent::SandboxVerdict::Hard(reason) => {
                            // 硬性拒绝（网络禁用 / 受保护文件 / 路径越界 /
                            // 破坏性命令）——直接反馈，绝不弹窗。
                            if tx
                                .send(SseEvent::ToolResult {
                                    call_id: tc.id.clone(),
                                    tool_name: tc.function.name.clone(),
                                    success: false,
                                    content: format!("沙箱策略拒绝: {}", reason),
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
                                format!("沙箱策略拒绝: {}", reason),
                            ));
                            continue;
                        }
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
    let stream = tokio_stream::StreamExt::map(receiver_stream, move |shared| {
        // 事件体已在 SharedSseEvent::new 里序列化并做失败兜底（含错误日志），
        // /chat 流直接复用同一份文本，与 /events 附件流共享序列化结果。
        let event_type = shared.event_type();
        // 递增事件 ID 并设置到 SSE 事件的 id 字段
        let event_id = event_counter.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(Event::default()
            .event(event_type)
            // payload 在 Arc 里与附件流共享，不能移出；克隆一份 String 只为交给
            // axum 的 Event（一次 memcpy），昂贵的 JSON 序列化仍只有 new() 那一次。
            .data(shared.payload.clone())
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

/// 上下文压缩检查：Server 此前完全没有压缩，长会话 `messages` 只增不减直至
/// `max_iterations`，直接撞模型上下文上限。
///
/// 复用 core `ContextManager` 的规则压缩（`compact`）+ 确定性天花板
/// （`enforce_context_ceiling`，B3 增量 token 表：1 次建表 + O(改变量)），
/// 与 TUI 独立循环同口径；天花板取 [`post_compaction_ceiling_tokens`]（阈值
/// × 60%，下限 2000），system 消息在各级都被保护（不丢不截）。
///
/// 返回是否发生了压缩/裁剪（调用方据此记日志）。
fn compact_context_if_needed(
    messages: &mut Vec<sinocode_models::types::ChatMessage>,
    context_manager: &mut sinocode_core::context::ContextManager,
    context_window: usize,
) -> bool {
    if !context_manager.needs_compaction_for_messages(messages) {
        return false;
    }
    let mut compacted = context_manager.compact(messages);
    let ceiling = sinocode_core::context::post_compaction_ceiling_tokens(context_window);
    let report =
        sinocode_core::context::ContextManager::enforce_context_ceiling(&mut compacted, ceiling);
    *messages = compacted;
    if report.dropped_messages > 0 || report.truncated_messages > 0 {
        tracing::info!(
            "确定性天花板兜底：丢弃 {} 条、截断/降级 {} 条（ceiling={ceiling} token）",
            report.dropped_messages,
            report.truncated_messages
        );
    }
    true
}

/// 构建发给模型的工具定义清单（Server 循环用）。
///
/// 口径与 core AgentLoop 一致：`registry.visible_to_llm()`——
/// - 过滤 `hidden_from_llm`（search_content、git_status 等废弃工具不暴露给模型）；
/// - 缓存友好排序（基础工具按名字节序、中途上线工具尾部追加），tools 数组
///   序列化在请求前部，顺序稳定是 DeepSeek 等协议前缀缓存的前提；
/// - 经 `sinocode_core::convert::tool_to_definition` 转换（与 AgentLoop/TUI
///   同一转换器）。
///
/// 返回 `Arc`：请求逐轮构建时只克隆引用，不深拷贝整表（S6 口径）。
fn build_model_tools(
    executor: &sinocode_tools::executor::ToolExecutor,
) -> std::sync::Arc<Vec<sinocode_models::types::ToolDefinition>> {
    let definitions: Vec<sinocode_models::types::ToolDefinition> = executor
        .registry()
        .visible_to_llm()
        .iter()
        .map(sinocode_core::convert::tool_to_definition)
        .collect();
    std::sync::Arc::new(definitions)
}

/// 修复孤立的 tool_calls 消息
///
/// 当推理被中断（客户端断连或超迭代上限）时，最后一条 assistant 消息可能包含
/// tool_calls 但尚未补上对应的 tool_result。这会导致下次推理时 API 400 错误。
/// 本函数遍历消息列表，为缺少 tool_result 的 tool_call 补上占位 failure 消息。
fn repair_orphan_tool_calls(messages: &mut Vec<sinocode_models::types::ChatMessage>) {
    use std::collections::HashSet;

    // 使用"活跃集合"模式（与 agent/ repair_unpaired_tool_calls 一致）：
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

// =============================================================================
// 单元测试：上下文压缩（补盲区 ①）
// =============================================================================
#[cfg(test)]
mod compaction_tests {
    use super::compact_context_if_needed;
    use sinocode_models::types::ChatMessage;

    /// 超阈值历史必须被压回阈值以下，且受保护消息保留、不留下悬空 tool 消息。
    #[test]
    fn compaction_trims_over_threshold_history() {
        let window = 8_000usize;
        let mut ctx = sinocode_core::context::ContextManager::new(
            sinocode_core::context::TokenBudget::for_model(window),
            sinocode_core::context::compaction_threshold_tokens(window),
        );
        let big = "内".repeat(30_000);
        // 配对良好的真实形态：tool_result 前面必须有 assistant(tool_calls)
        //（Server 历史来自工具循环 + repair_orphan_tool_calls 兜底）。
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("任务目标"),
            ChatMessage::assistant_with_tools(
                "中间回答",
                vec![sinocode_models::types::ToolCall {
                    id: "t1".to_string(),
                    call_type: "function".to_string(),
                    function: sinocode_models::types::FunctionCall {
                        name: "read_file".to_string(),
                        arguments: "{\"path\":\"a.txt\"}".to_string(),
                    },
                }],
            ),
            ChatMessage::tool_result("t1", big.clone()),
            ChatMessage::user("最后的问题"),
        ];
        assert!(
            ctx.needs_compaction_for_messages(&messages),
            "前置：构造的历史必须超阈值"
        );

        let changed = compact_context_if_needed(&mut messages, &mut ctx, window);
        assert!(changed, "超阈值时必须发生压缩");

        // 核心不变量：压缩 + 确定性天花板后必须回到阈值以下（终止「压完仍超」循环）
        assert!(
            !ctx.needs_compaction_for_messages(&messages),
            "压缩后仍超阈值 = 天花板失效"
        );
        // 受保护消息保留
        assert!(messages
            .iter()
            .any(|m| m.content.as_text().contains("任务目标")));
        assert!(messages
            .iter()
            .any(|m| m.content.as_text().contains("最后的问题")));
        // 配对安全：不允许出现无 assistant(tool_calls) 前导的孤立 tool 消息
        let mut preceded_by_calls = false;
        for m in &messages {
            match m.role.as_str() {
                "assistant" => preceded_by_calls = m.tool_calls.is_some(),
                "tool" => assert!(preceded_by_calls, "出现未配对的孤立 tool 消息"),
                _ => preceded_by_calls = false,
            }
        }
    }

    /// 未超阈值时是纯 O(阈值) 判定，不得改动消息。
    #[test]
    fn compaction_is_noop_under_threshold() {
        let window = 8_000usize;
        let mut ctx = sinocode_core::context::ContextManager::new(
            sinocode_core::context::TokenBudget::for_model(window),
            sinocode_core::context::compaction_threshold_tokens(window),
        );
        let mut messages = vec![
            ChatMessage::system("系统指令"),
            ChatMessage::user("你好"),
            ChatMessage::assistant("你好，有什么可以帮你？"),
        ];
        let before_len = messages.len();
        let before_first = messages[0].content.as_text();
        assert!(!compact_context_if_needed(&mut messages, &mut ctx, window));
        assert_eq!(messages.len(), before_len, "未超阈值时不得增删消息");
        assert_eq!(
            messages[0].content.as_text(),
            before_first,
            "未超阈值时不得改写消息内容"
        );
    }
}

// =============================================================================
// 单元测试：模型工具清单（补盲区：Server 此前请求不带工具定义）
// =============================================================================
#[cfg(test)]
mod tools_tests {
    use super::build_model_tools;

    fn test_executor() -> sinocode_tools::executor::ToolExecutor {
        let registry = std::sync::Arc::new(sinocode_tools::registry::ToolRegistry::default());
        sinocode_tools::executor::ToolExecutor::new(
            registry,
            sinocode_tools::types::ToolContext {
                working_dir: std::env::temp_dir().to_string_lossy().to_string(),
                ..Default::default()
            },
        )
    }

    /// 清单必须非空（default registry 含内置工具），且与 registry.visible_to_llm()
    /// 的名字序列**逐一对应**——这是对 AgentLoop 口径一致性的直接断言：既不能
    /// 暴露 hidden_from_llm 的废弃工具，也不能漏掉应可见的工具。
    #[test]
    fn model_tools_match_visible_to_llm_exactly() {
        let executor = test_executor();
        let tools = build_model_tools(&executor);
        assert!(!tools.is_empty(), "default registry 的内置工具不应为空");

        let expected: Vec<String> = executor
            .registry()
            .visible_to_llm()
            .iter()
            .map(|t| t.name.clone())
            .collect();
        let got: Vec<String> = tools.iter().map(|d| d.function.name.clone()).collect();
        assert_eq!(
            got, expected,
            "工具清单必须与 visible_to_llm 完全一致（含顺序）"
        );
    }

    /// 顺序确定性：tools 数组位于请求前部，DeepSeek 等协议的前缀缓存按
    /// 最长公共前缀匹配——同 registry 两次构建必须逐字节同序。
    #[test]
    fn model_tools_order_is_deterministic() {
        let executor = test_executor();
        let a = build_model_tools(&executor);
        let b = build_model_tools(&executor);
        let a_names: Vec<String> = a.iter().map(|d| d.function.name.clone()).collect();
        let b_names: Vec<String> = b.iter().map(|d| d.function.name.clone()).collect();
        assert_eq!(a_names, b_names, "两次构建顺序必须一致（前缀缓存前提）");
    }

    /// 定义内容抽查：非延迟的核心工具必须在清单中，且 parameters 为 JSON 对象。
    /// 注意：web_fetch / list_directory / script 等是**延迟工具**（`.with_deferred()`，
    /// 刻意不占每轮上下文），与 AgentLoop 口径一致地不在 visible_to_llm 里——
    /// 本测试首版误把它们当预期，被真实输出纠正。
    #[test]
    fn model_tools_contain_core_builtins_with_schema() {
        let executor = test_executor();
        let tools = build_model_tools(&executor);
        let names: Vec<&str> = tools.iter().map(|d| d.function.name.as_str()).collect();
        for core in [
            "read_file",
            "run_command",
            "edit_file",
            "search_files",
            "todo_write",
        ] {
            assert!(
                names.contains(&core),
                "核心工具 {core} 必须在清单中: {names:?}"
            );
        }
        for deferred in ["list_directory", "web_fetch"] {
            assert!(
                !names.contains(&deferred),
                "延迟工具 {deferred} 不应进每轮工具清单: {names:?}"
            );
        }
        for d in tools.iter() {
            assert!(
                d.function.parameters.is_object(),
                "工具 {} 的 parameters 应为 JSON 对象",
                d.function.name
            );
        }
    }
}
