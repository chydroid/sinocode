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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
        .load_with_continuations(&session_id)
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
    // 引擎归一 B3：完整 AgentLoopConfig 交给 build_engine（权限模式/超时/压缩
    // 阈值等 20+ 配置项不再由手写循环自己拼），project_root 也一并带下去。
    let mut agent_cfg = config.agent.clone();
    // 会话级 plan_mode 优先：create_session 把 req.plan_mode 存进 SessionConfig，
    // 全局 config.agent.plan_mode 只是进程默认值。装配时以会话级为准，
    // 让该会话的提示词注入 / 批次拦截 / 计划写盘真实生效（此前是死字段）。
    agent_cfg.plan_mode = session_data.config.plan_mode;
    let project_root = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());
    drop(config);

    // 构建消息列表：只放**已存会话历史**。本轮 user 消息由 core `run_turn`
    // 自行推入（run_loop.rs:622），若这里再 push 一次，模型每轮会收到两条
    // 相同 user 消息、落盘历史也会永久累积重复（B5 全量复查修复）。
    let messages: Vec<sinocode_models::types::ChatMessage> = session_data.messages.clone();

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
    // 任务代次槽：在 spawn 前创建，register_task 返回后填入，
    // spawn 闭包收尾时读取；用 Arc<Mutex> 同步避免代次尚未写入时任务已结束。
    let generation_slot = Arc::new(std::sync::Mutex::new(None::<u64>));
    let generation_slot_task = Arc::clone(&generation_slot);
    // 任务收尾旗标：收尾块置位后再取槽。若任务在 register_task 返回前就跑完，
    // 它只能拿到占位代次 0（unregister 被代次校验丢弃），此时由登记侧看到
    // 旗标后补一次带真实代次的注销，避免残留死 entry。
    let task_finished = Arc::new(AtomicBool::new(false));
    let task_finished_task = Arc::clone(&task_finished);

    // 在后台启动推理任务
    let router = state.router.clone();
    let executor = state.executor.read().await.clone();
    let sandbox_guard = state.sandbox_guard.clone();
    let plugin_runtime = state.plugin_runtime.clone();
    let session_store = state.session_store.clone();
    let session_id_clone = session_id.clone();
    let user_message = req.message.clone();
    let model_clone = model.clone();
    let state_clone = state.clone();
    // 引擎归一 B3：owned 配置/项目根带进 spawn 闭包
    let agent_cfg_clone = agent_cfg.clone();
    let project_root_clone = project_root.clone();

    let task_handle = tokio::spawn({
        // R4.3a: catch_unwind 保护，panic 时通知前端并注销任务，避免 SSE 连接静默挂起
        let tx_panic = tx.clone();
        let session_id_panic = session_id_clone.clone();
        let state_panic = state_clone.clone();
        async move {
            let result = AssertUnwindSafe(async move {
                // ── 引擎归一 B3：委托 core AgentLoop::run_turn ──
                // 历史：这里手写「非流式 provider.chat + 工具执行」循环，只手动触发
                // UserPromptSubmit，无 Gate deny/modify、无 ModelRouter failover、无流式
                // token、无压缩 hooks。现在全部收敛到唯一引擎，SSE 外壳/持久化/断连
                // 语义保持不变。
                let provider = {
                    let router_guard = router.read().await;
                    router_guard.get_provider(&provider_name).cloned()
                };

                if let Some(provider) = provider {
                    // HookManager 来自 PluginRuntime（与 GUI/REPL 同一份加载入口）。
                    let hook_manager = {
                        let runtime = plugin_runtime.read().await;
                        runtime.hook_manager().clone()
                    };
                    // 每轮派生路由副本（provider Arc 廉价共享，user_override 按请求模型）。
                    let forked_router = {
                        let router_guard = router.read().await;
                        sinocode_core::fork_router(&router_guard, Some(&model_clone))
                    };

                    // 会话级 plan_mode 同步到工具执行层（C 机制）。每轮派生独立
                    // executor 并替换 plan_mode 的整个 Arc：Server 的 state.executor
                    // 为多会话共享，直接写全局 plan_mode 会让不同会话互相串扰。
                    let mut per_turn_executor = executor.clone_shared_with_fresh_token();
                    per_turn_executor.context_mut().plan_mode =
                        std::sync::Arc::new(std::sync::RwLock::new(agent_cfg_clone.plan_mode));
                    let per_turn_executor = std::sync::Arc::new(per_turn_executor);

                    let spec = sinocode_core::EngineSpec::new(
                        agent_cfg_clone,
                        provider,
                        per_turn_executor,
                        forked_router,
                        hook_manager,
                    )
                    .with_project_root(std::path::PathBuf::from(&project_root_clone))
                    .with_session_id(session_id_clone.clone())
                    // 会话历史（不含本轮用户消息：run_turn 会自行推入展开后的用户消息）
                    .with_messages(messages.clone())
                    .with_override_model(Some(model_clone.clone()))
                    .with_sandbox_guard(sandbox_guard.clone());
                    let (mut agent, _mirror) = sinocode_core::build_engine(spec);
                    match sinocode_core::session_store::SessionGoalState::from_session(
                        &session_data,
                    ) {
                        Some(sinocode_core::session_store::SessionGoalState::Active {
                            condition,
                        }) => agent.set_restored_goal_snapshot(condition),
                        Some(sinocode_core::session_store::SessionGoalState::Cleared) => {
                            agent.clear_goal_condition()
                        }
                        None => {}
                    }

                    // 事件泵：core AgentStreamEvent → 既有 SSE 协议。
                    let event_rx = agent.subscribe();
                    // 审批通道：Server 无人可审批，遇到 ApprovalRequired/PermissionRequired
                    // 一律回 Rejected（与旧手写循环「Hard/Ask 均拒绝」语义一致）。
                    let approval_tx = agent.approval_sender();
                    let cancel_token = agent.cancellation_token().clone();

                    // 断连监视：SSE 发起连接关闭时取消引擎（替代旧循环里的 tx.is_closed()
                    // 逐轮检查），让流式推理/工具等待能及时退出。
                    let disconnect_tx = tx.clone();
                    let disconnect_cancel = cancel_token.clone();
                    let disconnect_session = session_id_clone.clone();
                    tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            if disconnect_tx.is_closed() {
                                tracing::info!(
                                    "SSE 客户端断连，取消引擎推理 (session: {})",
                                    disconnect_session
                                );
                                disconnect_cancel.cancel();
                                break;
                            }
                        }
                    });

                    // 并发：run_turn 跑完整 FSM，事件泵实时转译 + 自动回绝审批请求。
                    let pump_tx = tx.clone();
                    let pump_session = session_id_clone.clone();
                    let pump_handle = tokio::spawn(async move {
                        let Some(mut rx) = event_rx else { return };
                        let mut adapter = SseAdapter::default();
                        while let Some(event) = rx.recv().await {
                            // 审批事件单独处理：Server 无交互审批 UI，统一拒绝，
                            // 避免 run_turn 停在 WaitingApproval 永久阻塞。
                            match &event {
                                sinocode_core::AgentStreamEvent::ApprovalRequired { .. }
                                | sinocode_core::AgentStreamEvent::PermissionRequired { .. } => {
                                    if let Some(ref atx) = approval_tx {
                                        let _ = atx
                                            .send(sinocode_core::ApprovalDecision::Rejected {
                                                reason: "Server 端不支持交互审批".to_string(),
                                            })
                                            .await;
                                    }
                                }
                                _ => {}
                            }
                            for sse in adapter.map(event) {
                                if let Err(e) = pump_tx.send(sse).await {
                                    tracing::warn!(
                                        "SSE 事件转发失败 (session={}): {}",
                                        pump_session,
                                        e
                                    );
                                    return;
                                }
                            }
                        }
                    });

                    let run_result = agent.run_turn(user_message.clone()).await;
                    let goal_state = sinocode_core::session_store::SessionGoalState::from_runtime(
                        agent.goal_condition(),
                        agent.goal_restore_suppressed(),
                    );
                    // 收敛事件泵（run_turn 返回后 channel 里可能还有尾事件，给一点排空时间）
                    let _ =
                        tokio::time::timeout(std::time::Duration::from_millis(500), pump_handle)
                            .await;

                    // 权威历史：成功用 run_turn 返回的 messages；失败时退回入轮历史
                    // + 本轮用户消息，保证 R14-F9「用户输入不丢」仍然成立。
                    let final_messages = match &run_result {
                        Ok((_output, msgs)) => clean_conversation_history(msgs),
                        Err(e) => {
                            tracing::warn!("引擎推理失败 (session={}): {}", session_id_clone, e);
                            let mut fallback = messages.clone();
                            fallback.push(sinocode_models::types::ChatMessage::user(&user_message));
                            if let Err(send_err) = tx
                                .send(SseEvent::Error {
                                    message: ApiError::chat_failed(e.to_string()).message,
                                })
                                .await
                            {
                                tracing::warn!(
                                    "SSE Error 事件发送失败 (session={}): {}",
                                    session_id_clone,
                                    send_err
                                );
                            }
                            fallback
                        }
                    };

                    // Done 由 core 的 AgentStreamEvent::Done 经 map_agent_event 发出，
                    // 这里不再重复发一条（旧手写循环是自己在末尾发的）。

                    // 保存完整对话历史（含工具调用/结果），per-session 串行化。
                    let save_lock = state_clone.get_save_lock(&session_id_clone).await;
                    let _save_guard = save_lock.lock().await;
                    save_chat_history(
                        &session_store,
                        &session_id_clone,
                        &final_messages,
                        &user_message,
                        &model_clone,
                        goal_state,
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
                        None,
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
                            session_id_clone,
                            e
                        );
                    }
                }
            })
            .catch_unwind()
            .await;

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

            // 任务完成后注销句柄和 SSE sender，允许该会话发起新推理。
            // 仅当代次仍属于本任务时才注销，避免旧任务收尾误删新任务 sender。
            {
                task_finished_task.store(true, Ordering::SeqCst);
                let generation = generation_slot_task
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .unwrap_or(0);
                state_panic
                    .unregister_task(&session_id_panic, generation)
                    .await;
            }
        }
    });

    // 注册任务句柄和 SSE sender（如果该会话已有运行中任务，自动取消旧的）
    let generation = state
        .register_task(&session_id, task_handle, tx_for_register)
        .await;
    if task_finished.load(Ordering::SeqCst) {
        // 任务在登记前已跑完收尾（它那次 unregister 是代次 0 空操作），补注销。
        state.unregister_task(&session_id, generation).await;
    } else {
        *generation_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(generation);
    }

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
        // wrapping_add：Last-Event-ID 由客户端提供，取 u64::MAX 时 fetch_add
        // 返回 u64::MAX，再 +1 会在 debug 构建溢出 panic（持 SSE 流任务被杀）。
        let event_id = event_counter
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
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
        .load_with_continuations(&session_id)
        .await
        .map_err(|_| ApiError::session_not_found(&session_id))?;

    let messages: Vec<ChatMessageInfo> = data.messages.iter().map(ChatMessageInfo::from).collect();

    Ok(Json(messages))
}

// =============================================================================
// 引擎归一 B3：AgentStreamEvent → SseEvent 适配
// =============================================================================
//
// Server 此前手写了一整套「非流式 chat + 工具执行」循环，没有 hooks（只手动
// 触发 UserPromptSubmit）、没有 ModelRouter failover、没有流式 token。改为委托
// core AgentLoop::run_turn 后，事件经这里翻译成既有 SSE 协议（前端契约不变），
// 一次性拿到全部引擎能力。

/// 有状态的事件适配器（引擎归一 B3）。
///
/// core 对每次工具调用会**成对**发 `ToolCallFinished` 与 `ToolExecuted`；而旧
/// Server SSE 协议每次工具调用只发一条 `ToolResult`。这里用 `last_call_id` 记住
/// `ToolCallStarted` 的 id，由 `ToolExecuted`（带完整结果正文）产出唯一一条
/// `ToolResult`，`ToolCallFinished` 丢弃，避免前端收到重复结果事件。
///
/// B5 全量复查：并发工具批次下 core 先**连续**发 N 个 `ToolCallStarted`，再发
/// `ToolExecuted`；单个 `last_call_id` 会让所有结果都挂到最后一个 id 上。
/// 优先用 B4 的 `ToolCallResult`（自带 call_id）做精确配对；异步/占位路径
/// 没有该事件，才用 FIFO 队列兜底。
#[derive(Default)]
struct SseAdapter {
    /// (call_id, tool_name)：core 的 ToolCallResult 不带工具名，从 Started 配对反查。
    pending_calls: std::collections::VecDeque<(String, String)>,
}

impl SseAdapter {
    /// 把一条 core 事件映射成 0..N 条 SSE 事件。
    fn map(&mut self, event: sinocode_core::AgentStreamEvent) -> Vec<SseEvent> {
        use sinocode_core::AgentStreamEvent as E;
        match event {
            E::Token(delta) => vec![SseEvent::Token { content: delta }],
            E::ToolCallStarted {
                call_id,
                tool_name,
                arguments,
            } => {
                self.pending_calls
                    .push_back((call_id.clone(), tool_name.clone()));
                vec![SseEvent::ToolCall {
                    call_id,
                    tool_name,
                    arguments,
                }]
            }
            // 与 ToolCallResult 成对；已在 ToolCallResult 分支产出结果，避免重复。
            E::ToolCallFinished { .. } => Vec::new(),
            // B4 新增：带 call_id 的权威结果，精确配对并移出队列。
            E::ToolCallResult {
                call_id,
                content,
                success,
                ..
            } => {
                // core 的 Result 事件不带工具名：从 Started 配对反查（与 CLI
                // engine_adapter 同口径），避免 wire 上 tool_name 恒为空串。
                let tool_name = self
                    .pending_calls
                    .iter()
                    .find(|(id, _)| id == &call_id)
                    .map(|(_, name)| name.clone())
                    .unwrap_or_default();
                self.pending_calls.retain(|(id, _)| id != &call_id);
                vec![SseEvent::ToolResult {
                    call_id,
                    tool_name,
                    success,
                    content,
                }]
            }
            E::ToolExecuted {
                call_id,
                tool_name,
                result,
                is_error,
                ..
            } => {
                // 事件自带 id（异步回填/run_single）时直接采用；占位阶段已把
                // Started 消费掉，回填若仍靠 FIFO 只会得到空串。
                let (call_id, fallback_name) = match call_id.filter(|id| !id.is_empty()) {
                    Some(id) => {
                        let name = self
                            .pending_calls
                            .iter()
                            .find(|(x, _)| x == &id)
                            .map(|(_, n)| n.clone())
                            .unwrap_or_default();
                        self.pending_calls.retain(|(x, _)| x != &id);
                        (id, name)
                    }
                    None => self.pending_calls.pop_front().unwrap_or_default(),
                };
                // 占位/回填路径事件自带 name 可能为空，用配对反查值兜底。
                let tool_name = if tool_name.is_empty() {
                    fallback_name
                } else {
                    tool_name
                };
                vec![SseEvent::ToolResult {
                    call_id,
                    tool_name,
                    success: !is_error,
                    content: result,
                }]
            }
            E::CommandOutput { stream_type, line } => {
                vec![SseEvent::CommandOutput { stream_type, line }]
            }
            E::Done { output } => vec![SseEvent::Done {
                output: match output {
                    sinocode_core::AgentOutput::Text(t) => t,
                    sinocode_core::AgentOutput::Error(e) => e,
                    _ => String::new(),
                },
            }],
            // 旧手写循环在正常/出错时都以一条 Done 收尾；core 的 run_turn 正常
            // 路径发 Done、错误路径只发 Error（不发 Done）。这里给 Error 补一条
            // 空 Done，保证「每轮恰好一条 Done」的 SSE 协议契约不变。
            E::Error(msg) => vec![
                SseEvent::Error { message: msg },
                SseEvent::Done {
                    output: String::new(),
                },
            ],
            E::Warning(msg) => vec![SseEvent::Error { message: msg }],
            // 其余事件在 Server 的 SSE 协议里没有对应展示项，静默忽略。
            _ => Vec::new(),
        }
    }
}

/// 过滤 core `run_turn` 返回的**展示级污染**（B5 全量复查）。
///
/// `step_build_prompt` 会把系统提示、few-shot 示例（`name == "fewshot"`）、
/// session-context 信封直接塞进 `self.messages`；这些是给模型看的临时层，
/// 不该落进会话存储或下一轮历史。只保留真实对话（user/assistant/tool）。
fn clean_conversation_history(
    msgs: &[sinocode_models::types::ChatMessage],
) -> Vec<sinocode_models::types::ChatMessage> {
    msgs.iter()
        .filter(|m| m.role != "system" && m.name.as_deref() != Some("fewshot"))
        .cloned()
        .collect()
}

/// 无状态便捷封装（仅供单元测试直接断言单条映射语义；生产路径用有状态
/// `SseAdapter` 保证 call_id 配对与去重）。
#[cfg(test)]
fn map_agent_event(event: sinocode_core::AgentStreamEvent) -> Vec<SseEvent> {
    SseAdapter::default().map(event)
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
    goal_state: Option<sinocode_core::session_store::SessionGoalState>,
) {
    // 重新加载会话数据
    // R16-DEEP-048: 加载失败时记录错误日志，避免整轮对话静默丢失
    match session_store.load_with_continuations(session_id).await {
        Ok(mut data) => {
            // 整体替换消息列表，保留完整的工具调用上下文
            data.messages = messages.to_vec();

            // 更新时间
            data.updated_at = chrono::Utc::now();

            // 记录本次使用的模型
            data.model = Some(model.to_string());
            if let Some(goal_state) = goal_state {
                data.goal_state = Some(goal_state);
            }

            // R13-F11: 推理结束后更新会话状态为 WaitingForUser，
            // 避免崩溃恢复后 status 仍为 Running 导致前端显示"运行中"但实际无任务
            data.status = sinocode_core::session::SessionStatus::WaitingForUser;

            // 如果没有标题，用第一条用户消息设置标题（27 汉字 / 52 英文字母封顶）
            if data.title.is_none() {
                data.title = Some(
                    sinocode_core::session_title_ai::truncate_title_with_ellipsis(user_message),
                );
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
// 单元测试：引擎归一 B3 事件适配
// =============================================================================
#[cfg(test)]
mod adapter_tests {
    use super::*;
    use sinocode_core::session_store::{SessionGoalState, SessionStore};
    use sinocode_core::AgentStreamEvent as E;

    /// Server 每轮重建 AgentLoop：显式目标快照/清除墓碑必须在收尾时回写，
    /// 否则模型 clear 后磁盘仍是 Active，GUI 再打开会把已清除目标复活。
    #[tokio::test]
    async fn save_chat_history_persists_goal_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());
        let mut data = sinocode_core::session_store::SessionData::empty("server-goal");
        data.goal_state = Some(SessionGoalState::Active {
            condition: sinocode_core::goal_evaluator::GoalCondition::custom("旧目标", vec![]),
        });
        store.save_data(&data).await.unwrap();

        save_chat_history(
            &store,
            "server-goal",
            &[sinocode_models::types::ChatMessage::user("继续")],
            "继续",
            "test-model",
            Some(SessionGoalState::Cleared),
        )
        .await;

        let loaded = store.load("server-goal").await.unwrap();
        assert_eq!(loaded.goal_state, Some(SessionGoalState::Cleared));
    }

    #[test]
    fn token_maps_to_sse_token() {
        let out = map_agent_event(E::Token("你好".into()));
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0], SseEvent::Token { content } if content == "你好"));
    }

    #[test]
    fn tool_call_started_maps_to_tool_call() {
        let out = map_agent_event(E::ToolCallStarted {
            call_id: "c1".into(),
            tool_name: "read_file".into(),
            arguments: "{\"path\":\"a.rs\"}".into(),
        });
        assert!(
            matches!(&out[0], SseEvent::ToolCall { call_id, tool_name, .. }
            if call_id == "c1" && tool_name == "read_file")
        );
    }

    /// core 对每次工具调用成对发 Finished + Executed，适配器只产出一条
    /// ToolResult，且把 Started 的 call_id 带上（旧手写循环的协议口径）。
    #[test]
    fn paired_tool_events_produce_one_result_with_call_id() {
        let mut adapter = SseAdapter::default();
        let started = adapter.map(E::ToolCallStarted {
            call_id: "c1".into(),
            tool_name: "read_file".into(),
            arguments: "{}".into(),
        });
        assert_eq!(started.len(), 1);
        let finished = adapter.map(E::ToolCallFinished {
            call_id: "c1".into(),
            tool_name: "read_file".into(),
            success: true,
            duration_ms: 1,
            error_message: None,
            recoverable: false,
        });
        assert!(finished.is_empty(), "ToolCallFinished 不应重复产出结果");
        let executed = adapter.map(E::ToolExecuted {
            call_id: None,
            tool_name: "read_file".into(),
            result: "内容".into(),
            is_error: false,
            async_pending: false,
            details: None,
        });
        assert_eq!(executed.len(), 1);
        assert!(
            matches!(&executed[0], SseEvent::ToolResult { call_id, content, .. }
            if call_id == "c1" && content == "内容")
        );
    }

    /// B5 全量复查：并发批次 core 先连发 N 个 Started 再发结果，FIFO 配对
    /// 保证每个 ToolResult 挂到正确的 call_id（旧单 last_call_id 会全挂最后一个）。
    #[test]
    fn concurrent_tool_batch_pairs_call_ids_in_fifo_order() {
        let mut adapter = SseAdapter::default();
        for id in ["c1", "c2", "c3"] {
            adapter.map(E::ToolCallStarted {
                call_id: id.into(),
                tool_name: "read_file".into(),
                arguments: "{}".into(),
            });
        }
        // 结果按原批次顺序到达
        let out = adapter.map(E::ToolExecuted {
            call_id: None,
            tool_name: "read_file".into(),
            result: "A".into(),
            is_error: false,
            async_pending: false,
            details: None,
        });
        assert!(matches!(&out[0], SseEvent::ToolResult { call_id, .. } if call_id == "c1"));
        let out = adapter.map(E::ToolExecuted {
            call_id: None,
            tool_name: "read_file".into(),
            result: "B".into(),
            is_error: false,
            async_pending: false,
            details: None,
        });
        assert!(matches!(&out[0], SseEvent::ToolResult { call_id, .. } if call_id == "c2"));
    }

    /// v1.0.633：异步回填的 ToolExecuted 自带 call_id。占位阶段已把 Started
    /// 消费掉，FIFO 此刻为空——若仍靠 FIFO 会得到空串，客户端的结果卡片永远
    /// 配不上；带 id 时必须精确命中，且不得误消费其它在飞调用。
    #[test]
    fn tool_executed_call_id_beats_empty_fifo() {
        let mut adapter = SseAdapter::default();
        let out = adapter.map(E::ToolExecuted {
            call_id: Some("batch-1".into()),
            tool_name: "run_subagents_parallel".into(),
            result: "子代理结果".into(),
            is_error: false,
            async_pending: false,
            details: None,
        });
        assert!(matches!(&out[0], SseEvent::ToolResult { call_id, .. } if call_id == "batch-1"));

        // 另一个调用仍在飞：带 id 的回填不能把它从 FIFO 里顶掉。
        adapter.map(E::ToolCallStarted {
            call_id: "other".into(),
            tool_name: "read_file".into(),
            arguments: "{}".into(),
        });
        let out = adapter.map(E::ToolExecuted {
            call_id: Some("batch-2".into()),
            tool_name: "run_subagents_parallel".into(),
            result: "第二批".into(),
            is_error: false,
            async_pending: false,
            details: None,
        });
        assert!(matches!(&out[0], SseEvent::ToolResult { call_id, .. } if call_id == "batch-2"));
        let out = adapter.map(E::ToolExecuted {
            call_id: None,
            tool_name: "read_file".into(),
            result: "内容".into(),
            is_error: false,
            async_pending: false,
            details: None,
        });
        assert!(matches!(&out[0], SseEvent::ToolResult { call_id, .. } if call_id == "other"));
    }

    /// B4 的 ToolCallResult 自带 call_id，是精确配对的权威来源。
    #[test]
    fn tool_call_result_uses_its_own_call_id() {
        let mut adapter = SseAdapter::default();
        adapter.map(E::ToolCallStarted {
            call_id: "c1".into(),
            tool_name: "read_file".into(),
            arguments: "{}".into(),
        });
        let out = adapter.map(E::ToolCallResult {
            call_id: "c1".into(),
            content: "正文".into(),
            success: true,
            duration_ms: 2,
        });
        assert_eq!(out.len(), 1);
        assert!(
            matches!(&out[0], SseEvent::ToolResult { call_id, content, .. }
            if call_id == "c1" && content == "正文")
        );
        assert!(adapter.pending_calls.is_empty(), "配对后应清掉队列");
    }

    /// A5：ToolCallResult 不带工具名，适配器须从 Started 配对反查填充，
    /// 否则 wire 上 tool_name 恒为空串，SDK 客户端无法把结果关联到工具。
    #[test]
    fn tool_call_result_recovers_tool_name_from_started() {
        let mut adapter = SseAdapter::default();
        adapter.map(E::ToolCallStarted {
            call_id: "c1".into(),
            tool_name: "read_file".into(),
            arguments: "{}".into(),
        });
        let out = adapter.map(E::ToolCallResult {
            call_id: "c1".into(),
            content: "正文".into(),
            success: true,
            duration_ms: 2,
        });
        assert!(
            matches!(&out[0], SseEvent::ToolResult { tool_name, .. } if tool_name == "read_file"),
            "ToolResult 应反查出工具名，而非空串"
        );
    }

    #[test]
    fn done_text_maps_to_done_output() {
        let out = map_agent_event(E::Done {
            output: sinocode_core::AgentOutput::Text("完成".into()),
        });
        assert!(matches!(&out[0], SseEvent::Done { output } if output == "完成"));
    }

    #[test]
    fn done_error_maps_error_text_as_output() {
        let out = map_agent_event(E::Done {
            output: sinocode_core::AgentOutput::Error("出错了".into()),
        });
        assert!(matches!(&out[0], SseEvent::Done { output } if output == "出错了"));
    }

    /// 错误路径也必须有一条 Done 收尾（core 只发 Error，此处补齐）。
    #[test]
    fn error_always_terminates_with_done() {
        let out = map_agent_event(E::Error("失败".into()));
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], SseEvent::Error { message } if message == "失败"));
        assert!(matches!(&out[1], SseEvent::Done { output } if output.is_empty()));
    }

    /// 其余事件（含新增的 ToolCallDelta / MessagesSynced / 审批）在 SSE 协议
    /// 里没有对应展示项，静默忽略——不因新增变体把无关日志推给前端。
    #[test]
    fn non_display_events_are_dropped() {
        assert!(map_agent_event(E::ApprovalRequired { tools: vec![] }).is_empty());
        assert!(map_agent_event(E::MessagesSynced {
            messages: vec![],
            archived: vec![],
        })
        .is_empty());
        assert!(map_agent_event(E::ToolCallDelta {
            index: 0,
            id: None,
            name: Some("read_file".into()),
            arguments: None,
        })
        .is_empty());
        assert!(map_agent_event(E::StreamKeepalive {
            timestamp: "t".into()
        })
        .is_empty());
    }
}
