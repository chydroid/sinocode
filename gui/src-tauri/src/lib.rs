// =============================================================================
// CnCoder GUI - Tauri 库入口
// =============================================================================
// Tauri 2.x 要求将命令定义在 lib.rs 中，main.rs 仅调用 lib::run()
// 本模块负责：
// 1. 定义 Tauri Commands（前端可调用的后端接口）
// 2. 管理应用状态（AppState）
// 3. 连接核心引擎（cncoder-core, cncoder-models, cncoder-tools 等）
// =============================================================================

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::Emitter;
use tokio::sync::{mpsc, RwLock};

// 核心引擎导入
use cncoder_core::agent::{AgentLoop, AgentStreamEvent, ApprovalDecision, AgentOutput};
use cncoder_core::config::CnCoderConfig;
use cncoder_core::convert::tool_to_definition;
use cncoder_core::session_store::SessionStore;
use cncoder_models::provider::{ModelProvider, OpenAiProvider, ProviderConfig};
use cncoder_models::router::ModelRouter;
use cncoder_models::types::{
    ChatMessage as ModelChatMessage, ChatRequest, EffortLevel,
    ToolDefinition,
};
use cncoder_sandbox::config::SandboxConfig;
use cncoder_sandbox::guard::SandboxGuard;
use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::registry::ToolRegistry;
use cncoder_tools::types::ToolContext;
use cncoder_plugins::runtime::PluginRuntime;

// =============================================================================
// 前端数据结构
// =============================================================================

/// Agent 事件（推送到前端）
#[derive(Debug, Clone, Serialize)]
pub struct AgentEventData {
    /// 事件类型
    pub event_type: String,
    /// 事件数据
    pub data: serde_json::Value,
}

/// 聊天消息数据（前端格式）
#[derive(Debug, Clone, Serialize)]
pub struct ChatMessageData {
    /// 角色：user / assistant / system / tool
    pub role: String,
    /// 消息内容
    pub content: String,
    /// 工具调用列表
    pub tool_calls: Option<Vec<ToolCallData>>,
}

/// 工具调用数据（前端格式）
#[derive(Debug, Clone, Serialize)]
pub struct ToolCallData {
    /// 工具调用 ID
    pub id: String,
    /// 工具名称
    pub name: String,
    /// 工具参数（JSON 字符串）
    pub arguments: String,
}

/// 文件条目（前端格式）
#[derive(Serialize)]
struct FileEntry {
    /// 文件/目录名
    name: String,
    /// 完整路径
    path: String,
    /// 是否为目录
    is_dir: bool,
    /// 子条目（延迟加载）
    children: Option<Vec<FileEntry>>,
    /// 文件大小（字节），仅文件有
    size: Option<u64>,
}

/// 会话信息（前端格式）
#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    /// 会话 ID
    pub id: String,
    /// 创建时间
    pub created_at: String,
    /// 消息数量
    pub message_count: usize,
    /// 使用的模型
    pub model: String,
}

/// 配置信息（前端格式）
#[derive(Serialize, Deserialize)]
struct AppConfig {
    model: String,
    theme: String,
    language: String,
}

/// 聊天请求（前端格式）
#[derive(Deserialize)]
struct FrontendChatRequest {
    message: String,
    model: Option<String>,
}

/// 聊天响应
#[derive(Serialize)]
struct ChatResponse {
    reply: String,
    model: String,
    tokens_used: u32,
}

/// 工具信息
#[derive(Serialize)]
struct ToolInfo {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

/// 执行工具请求
#[derive(Deserialize)]
struct ExecuteToolRequest {
    tool_name: String,
    arguments: serde_json::Value,
}

/// 执行工具响应
#[derive(Serialize)]
struct ExecuteToolResponse {
    result: serde_json::Value,
    success: bool,
}

/// 会话元数据（前端格式）
#[derive(Serialize)]
struct SessionMetadataFront {
    id: String,
    title: Option<String>,
    created_at: String,
    updated_at: String,
    status: String,
    message_count: usize,
    model: String,
}

/// 插件信息（前端格式）
#[derive(Serialize)]
struct PluginInfo {
    name: String,
    description: String,
    enabled: bool,
}

/// 终端输出事件（PTY 模式）
#[derive(Serialize, Clone)]
struct TerminalOutput {
    data: String,
    stream: String,
}

impl TerminalOutput {
    /// 创建标准输出事件
    fn stdout(data: String) -> Self {
        Self {
            data,
            stream: "stdout".to_string(),
        }
    }

    /// 创建标准错误输出事件
    fn stderr(data: String) -> Self {
        Self {
            data,
            stream: "stderr".to_string(),
        }
    }
}

/// 仪表盘统计
#[derive(Serialize)]
struct DashboardStats {
    total_sessions: usize,
    total_messages: usize,
    active_plugins: usize,
    available_tools: usize,
}

// =============================================================================
// 应用状态
// =============================================================================

/// 应用全局状态
///
/// 持有所有核心引擎组件的引用，通过 Tauri 的 State 管理共享给 Commands。
pub struct AppState {
    /// 全局配置
    pub config: Arc<RwLock<CnCoderConfig>>,
    /// 会话存储
    pub session_store: Arc<SessionStore>,
    /// 模型路由器
    pub router: Arc<RwLock<ModelRouter>>,
    /// 工具执行器
    pub executor: Arc<ToolExecutor>,
    /// 沙箱守卫
    pub sandbox_guard: Arc<RwLock<SandboxGuard>>,
    /// 插件运行时
    pub plugin_runtime: Arc<RwLock<PluginRuntime>>,

    // ── Agent 集成字段 ──
    /// 当前会话的消息历史
    pub current_messages: Arc<RwLock<Vec<ModelChatMessage>>>,
    /// 当前会话 ID
    pub current_session_id: Arc<RwLock<Option<String>>>,
    /// 当前运行的 Agent 任务句柄（用于取消）
    pub agent_handle: Arc<RwLock<Option<tokio::task::JoinHandle<()>>>>,
    /// 审批决定发送端
    pub approval_tx: Arc<RwLock<Option<mpsc::Sender<ApprovalDecision>>>>,
    /// 当前思考级别
    pub effort_level: Arc<RwLock<EffortLevel>>,
}

impl AppState {
    /// 初始化应用状态
    ///
    /// 加载配置、创建各核心组件。如果部分组件初始化失败，
    /// 使用降级方案（空实例）确保应用可以启动。
    pub async fn new() -> Result<Self, String> {
        // 加载配置
        let config = CnCoderConfig::load();
        let working_dir = config
            .general
            .project_root
            .clone()
            .unwrap_or_else(|| ".".to_string());

        // 创建模型路由器
        let mut router = ModelRouter::new();
        for provider_entry in &config.general.providers {
            match provider_entry.provider_type.as_str() {
                "openai" | "custom" => {
                    let api_key = config.get_api_key(&provider_entry.name);
                    if let Some(key) = api_key {
                        let mut provider_config = ProviderConfig::openai(&key);
                        provider_config.default_model = provider_entry.model.clone();
                        if let Some(ref base_url) = provider_entry.base_url {
                            provider_config.base_url = base_url.clone();
                        }
                        if let Ok(provider) = OpenAiProvider::new(provider_config) {
                            router.add_provider(
                                provider_entry.name.clone(),
                                Arc::new(provider) as Arc<dyn ModelProvider>,
                                None,
                            );
                        }
                    }
                }
                _ => {
                    // 其他提供商类型暂不支持，后续扩展
                }
            }
        }
        if router.provider_count() == 0 {
            tracing::warn!("未配置任何模型提供商，AI 聊天功能将不可用");
        }

        // 创建工具执行器
        let registry = Arc::new(ToolRegistry::default());
        let tool_context = ToolContext {
            working_dir: working_dir.clone(),
            plan_mode: false,
            skip_approval: false,
            timeout_ms: 30_000,
            max_file_read_size: 10 * 1024 * 1024,
            command_timeout_secs: 120,
            os_sandbox_config: None,
            checkpoint_callback: None,
            output_callback: None,
        };
        let executor = Arc::new(ToolExecutor::new(registry, tool_context));

        // 创建会话存储
        let session_store = SessionStore::default_path()
            .map_err(|e| format!("创建会话存储失败: {}", e))?;

        // 创建沙箱守卫
        let sandbox_config = SandboxConfig::default();
        let sandbox_guard = SandboxGuard::new(sandbox_config);

        // 创建插件运行时
        let project_root = std::path::PathBuf::from(&working_dir);
        let plugin_runtime = PluginRuntime::new(project_root)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("插件运行时初始化失败，使用空实例: {}", e);
                PluginRuntime::empty(std::path::PathBuf::from(&working_dir))
            });

        Ok(Self {
            config: Arc::new(RwLock::new(config)),
            session_store: Arc::new(session_store),
            router: Arc::new(RwLock::new(router)),
            executor,
            sandbox_guard: Arc::new(RwLock::new(sandbox_guard)),
            plugin_runtime: Arc::new(RwLock::new(plugin_runtime)),
            // Agent 集成字段
            current_messages: Arc::new(RwLock::new(Vec::new())),
            current_session_id: Arc::new(RwLock::new(None)),
            agent_handle: Arc::new(RwLock::new(None)),
            approval_tx: Arc::new(RwLock::new(None)),
            effort_level: Arc::new(RwLock::new(EffortLevel::Medium)),
        })
    }

    /// 从路由器获取默认提供商
    async fn get_default_provider(&self) -> Option<Arc<dyn ModelProvider>> {
        let router = self.router.read().await;
        let provider_name = router.default_provider_name()?;
        router.get_provider(provider_name).cloned()
    }

    /// 获取工具定义列表（用于 AgentLoop）
    fn get_tool_definitions(&self) -> Vec<ToolDefinition> {
        self.executor
            .registry()
            .all()
            .iter()
            .map(|t| tool_to_definition(t))
            .collect()
    }
}

// =============================================================================
// Tauri Commands - 工具定义
// =============================================================================

/// 获取工具定义列表
///
/// 返回所有可用工具的 JSON Schema 定义，供前端展示工具详情或构建自定义 AgentLoop。
#[tauri::command]
fn get_tool_definitions(state: tauri::State<'_, Arc<AppState>>) -> Vec<ToolInfo> {
    let definitions = state.get_tool_definitions();
    definitions
        .into_iter()
        .map(|def| ToolInfo {
            name: def.function.name,
            description: def.function.description,
            parameters: def.function.parameters,
        })
        .collect()
}

// =============================================================================
// Tauri Commands - 基础
// =============================================================================

/// 测试命令
#[tauri::command]
fn greet(name: &str) -> String {
    format!("你好, {}! 欢迎使用 CnCoder!", name)
}

// =============================================================================
// Tauri Commands - 对话相关
// =============================================================================

/// 发送消息并获取流式响应
///
/// 通过 AgentLoop 驱动完整的 Agent 循环：
/// 推理 → 工具调用 → 审批 → 响应。
/// 事件通过 Tauri 的 emit 推送到前端。
#[tauri::command]
async fn send_message(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
    message: String,
) -> Result<String, String> {
    // 如果有正在运行的 Agent，先取消
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("取消之前运行的 Agent");
        }
    }

    // 添加用户消息到历史
    {
        let mut messages = state.current_messages.write().await;
        messages.push(ModelChatMessage::user(&message));
    }

    // 生成或获取会话 ID
    let session_id = {
        let mut sid = state.current_session_id.write().await;
        if sid.is_none() {
            *sid = Some(uuid::Uuid::new_v4().to_string());
        }
        sid.clone().unwrap()
    };

    // 获取默认提供商
    let provider = state
        .get_default_provider()
        .await
        .ok_or_else(|| "未配置任何模型提供商，请在配置文件中添加 API Key".to_string())?;

    // 读取当前消息历史和 Agent 配置
    let _messages = state.current_messages.read().await.clone();
    let config = state.config.read().await;
    let agent_config = config.agent.clone();
    drop(config);

    // 创建 AgentLoop
    let mut agent = AgentLoop::new(agent_config, provider, state.executor.clone());

    // 设置路由器
    {
        let router = state.router.read().await;
        if router.provider_count() > 0 {
            // 克隆路由器供 AgentLoop 使用
            let mut cloned_router = ModelRouter::new();
            for name in router.list_providers() {
                if let Some(p) = router.get_provider(name) {
                    cloned_router.add_provider(name.to_string(), p.clone(), None);
                }
            }
            agent.set_router(cloned_router);
        }
    }

    // 设置思考级别
    {
        let level = state.effort_level.read().await;
        agent.set_effort_level(level.clone());
    }

    // 订阅事件流
    let event_rx = agent.subscribe();

    // 获取审批发送端
    let approval_sender = agent.approval_sender();
    {
        let mut tx = state.approval_tx.write().await;
        *tx = approval_sender;
    }

    // 在后台运行 Agent
    let app_handle_clone = app_handle.clone();
    let current_messages = state.current_messages.clone();
    let session_store = state.session_store.clone();
    let session_id_clone = session_id.clone();
    let agent_handle = state.agent_handle.clone();

    let handle = tokio::spawn(async move {
        // 将 agent.run() 和事件消费放在两个并发 task 中，
        // 确保事件在 Agent 运行期间实时推送到前端，而非运行完成后才消费。
        //
        // agent_run_task: 运行 Agent，产生事件到 event_tx
        // event_consume_task: 消费 event_rx，将事件 emit 到前端
        // 两个 task 并发执行，通过 oneshot channel 传递运行结果

        let (result_tx, result_rx) = tokio::sync::oneshot::channel();

        // Task 1: 运行 Agent
        let agent_run_task = tokio::spawn(async move {
            let result = agent.run(message.clone()).await;
            // 无论成功失败，都发送结果（如果接收端已关闭则忽略）
            let _ = result_tx.send(result);
        });

        // Task 2: 实时消费事件流并推送到前端
        let event_app_handle = app_handle_clone.clone();
        let event_consume_task = tokio::spawn(async move {
            if let Some(mut rx) = event_rx {
                while let Some(event) = rx.recv().await {
                    let event_data = match &event {
                        AgentStreamEvent::Token(token) => AgentEventData {
                            event_type: "token".to_string(),
                            data: serde_json::json!({ "token": token }),
                        },
                        AgentStreamEvent::Thinking { content } => AgentEventData {
                            event_type: "thinking".to_string(),
                            data: serde_json::json!({ "content": content }),
                        },
                        AgentStreamEvent::StateChanged { from, to } => AgentEventData {
                            event_type: "state_changed".to_string(),
                            data: serde_json::json!({
                                "from": format!("{:?}", from),
                                "to": format!("{:?}", to),
                            }),
                        },
                        AgentStreamEvent::InferenceComplete { content, has_tool_calls, prompt_tokens, completion_tokens } => AgentEventData {
                            event_type: "inference_complete".to_string(),
                            data: serde_json::json!({
                                "content": content,
                                "has_tool_calls": has_tool_calls,
                                "prompt_tokens": prompt_tokens,
                                "completion_tokens": completion_tokens,
                            }),
                        },
                        AgentStreamEvent::ToolCallStarted { call_id, tool_name, arguments } => AgentEventData {
                            event_type: "tool_call_started".to_string(),
                            data: serde_json::json!({
                                "call_id": call_id,
                                "tool_name": tool_name,
                                "arguments": arguments,
                            }),
                        },
                        AgentStreamEvent::ToolCallFinished { call_id, tool_name, success, duration_ms } => AgentEventData {
                            event_type: "tool_call_finished".to_string(),
                            data: serde_json::json!({
                                "call_id": call_id,
                                "tool_name": tool_name,
                                "success": success,
                                "duration_ms": duration_ms,
                            }),
                        },
                        AgentStreamEvent::ApprovalRequired { tools } => AgentEventData {
                            event_type: "approval_required".to_string(),
                            data: serde_json::json!({
                                "tools": tools.iter().map(|(name, risk, args)| serde_json::json!({
                                    "tool_name": name,
                                    "risk_level": risk,
                                    "args": args,
                                })).collect::<Vec<_>>(),
                            }),
                        },
                        AgentStreamEvent::CompactionPerformed { messages_before, messages_after } => AgentEventData {
                            event_type: "compaction".to_string(),
                            data: serde_json::json!({
                                "messages_before": messages_before,
                                "messages_after": messages_after,
                            }),
                        },
                        AgentStreamEvent::IterationProgress { current, max } => AgentEventData {
                            event_type: "iteration_progress".to_string(),
                            data: serde_json::json!({
                                "current": current,
                                "max": max,
                            }),
                        },
                        AgentStreamEvent::Done { output } => AgentEventData {
                            event_type: "done".to_string(),
                            data: serde_json::to_value(output).unwrap_or_default(),
                        },
                        AgentStreamEvent::Error(msg) => AgentEventData {
                            event_type: "error".to_string(),
                            data: serde_json::json!({ "message": msg }),
                        },
                        AgentStreamEvent::PlanGenerated { plan_path, content } => AgentEventData {
                            event_type: "plan_generated".to_string(),
                            data: serde_json::json!({
                                "plan_path": plan_path,
                                "content": content,
                            }),
                        },
                        AgentStreamEvent::PlanApproved { steps } => AgentEventData {
                            event_type: "plan_approved".to_string(),
                            data: serde_json::json!({ "steps": steps }),
                        },
                        AgentStreamEvent::PlanRejected => AgentEventData {
                            event_type: "plan_rejected".to_string(),
                            data: serde_json::json!({}),
                        },
                        AgentStreamEvent::ReviewStarted { dimension } => AgentEventData {
                            event_type: "review_started".to_string(),
                            data: serde_json::json!({
                                "dimension": dimension,
                            }),
                        },
                        AgentStreamEvent::ReviewCompleted { dimension, score, issue_count } => AgentEventData {
                            event_type: "review_completed".to_string(),
                            data: serde_json::json!({
                                "dimension": dimension,
                                "score": score,
                                "issue_count": issue_count,
                            }),
                        },
                        AgentStreamEvent::SimplifyStarted { file_path } => AgentEventData {
                            event_type: "simplify_started".to_string(),
                            data: serde_json::json!({
                                "file_path": file_path,
                            }),
                        },
                        AgentStreamEvent::SimplifyCompleted { file_path, suggestion_count, lines_savable } => AgentEventData {
                            event_type: "simplify_completed".to_string(),
                            data: serde_json::json!({
                                "file_path": file_path,
                                "suggestion_count": suggestion_count,
                                "lines_savable": lines_savable,
                            }),
                        },
                        AgentStreamEvent::CommandOutput { stream_type, line } => AgentEventData {
                            event_type: "command_output".to_string(),
                            data: serde_json::json!({
                                "stream_type": stream_type,
                                "line": line,
                            }),
                        },
                    };

                    // 实时推送事件到前端
                    if let Err(e) = event_app_handle.emit("agent-event", &event_data) {
                        tracing::warn!("推送 Agent 事件到前端失败: {}", e);
                    }
                }
            }
        });

        // 等待 Agent 运行完成
        let _ = agent_run_task.await;
        // Agent 运行完成后，事件流也会结束，等待事件消费 task 完成
        let _ = event_consume_task.await;

        // 获取运行结果
        let result = result_rx.await.unwrap_or_else(|_| {
            Err(cncoder_core::error::CoreError::Internal("Agent 运行结果获取失败".to_string()))
        });

        // 处理 Agent 运行结果
        match result {
            Ok(output) => {
                // 将最终输出添加到消息历史
                let mut msgs = current_messages.write().await;
                match output {
                    AgentOutput::Text(text) => {
                        msgs.push(ModelChatMessage::assistant(&text));
                    }
                    AgentOutput::Error(err) => {
                        msgs.push(ModelChatMessage::assistant(format!("[错误] {}", err)));
                    }
                    AgentOutput::ToolCalls(_) => {
                        // 工具调用结果已在 AgentLoop 内部处理
                    }
                    AgentOutput::ToolResult { .. } => {
                        // 工具结果已在 AgentLoop 内部处理
                    }
                }
                drop(msgs); // 释放写锁后再保存会话

                // 保存会话到持久化存储
                // 直接构建 SessionData 保存，避免创建 Session 对象（Session 需要 provider + executor）
                let messages_snapshot = current_messages.read().await.clone();
                let now = chrono::Utc::now();
                let session_data = cncoder_core::session_store::SessionData {
                    id: session_id_clone,
                    title: None,
                    created_at: now,
                    updated_at: now,
                    status: cncoder_core::session::SessionStatus::Completed,
                    config: cncoder_core::session::SessionConfig::default(),
                    messages: messages_snapshot,
                    snapshots: Vec::new(),
                    snapshot_index: 0,
                };
                if let Err(e) = session_store.save_data(&session_data).await {
                    tracing::warn!("保存会话失败: {}", e);
                }
            }
            Err(e) => {
                tracing::error!("Agent 运行失败: {}", e);
                let event_data = AgentEventData {
                    event_type: "error".to_string(),
                    data: serde_json::json!({ "message": format!("Agent 运行失败: {}", e) }),
                };
                let _ = app_handle_clone.emit("agent-event", &event_data);
            }
        }

        // 清除 Agent 句柄
        let mut handle_guard = agent_handle.write().await;
        *handle_guard = None;
    });

    // 保存 Agent 句柄
    {
        let mut handle_guard = state.agent_handle.write().await;
        *handle_guard = Some(handle);
    }

    Ok(session_id)
}

/// 获取对话历史
#[tauri::command]
async fn get_messages(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ChatMessageData>, String> {
    let messages = state.current_messages.read().await;
    Ok(messages
        .iter()
        .map(|m| ChatMessageData {
            role: m.role.clone(),
            content: m.content.clone(),
            tool_calls: m.tool_calls.as_ref().map(|tcs| {
                tcs.iter()
                    .map(|tc| ToolCallData {
                        id: tc.id.clone(),
                        name: tc.function.name.clone(),
                        arguments: tc.function.arguments.clone(),
                    })
                    .collect()
            }),
        })
        .collect())
}

/// 停止当前推理
#[tauri::command]
async fn stop_inference(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let mut handle_guard = state.agent_handle.write().await;
    if let Some(handle) = handle_guard.take() {
        handle.abort();
        tracing::info!("用户中断 Agent 推理");
        Ok(())
    } else {
        Err("当前没有正在运行的推理任务".to_string())
    }
}

// =============================================================================
// Tauri Commands - 聊天（兼容旧接口）
// =============================================================================

/// 发送消息给 AI - 使用实际模型路由（兼容旧前端接口）
#[tauri::command]
async fn chat(
    state: tauri::State<'_, Arc<AppState>>,
    request: FrontendChatRequest,
) -> Result<ChatResponse, String> {
    let router = state.router.read().await;

    if router.provider_count() == 0 {
        return Ok(ChatResponse {
            reply: "[提示] 未配置任何模型提供商，请在配置文件中添加 API Key。".to_string(),
            model: "none".to_string(),
            tokens_used: 0,
        });
    }

    let model = request.model.unwrap_or_else(|| "default".to_string());
    let chat_request = ChatRequest::new(
        &model,
        vec![ModelChatMessage::user(&request.message)],
    );

    match router.route_and_chat(&request.message, chat_request).await {
        Ok(response) => {
            let reply = response
                .choices
                .first()
                .map(|c| c.message.content.clone())
                .unwrap_or_default();
            Ok(ChatResponse {
                reply,
                model: response.model,
                tokens_used: response.usage.total_tokens,
            })
        }
        Err(e) => Ok(ChatResponse {
            reply: format!("[模型调用失败] {}", e),
            model,
            tokens_used: 0,
        }),
    }
}

/// 内联代码补全
#[tauri::command]
async fn inline_completion(
    state: tauri::State<'_, Arc<AppState>>,
    prompt: String,
) -> Result<String, String> {
    let router = state.router.read().await;
    if router.provider_count() == 0 {
        return Err("未配置模型提供商".to_string());
    }

    let chat_request = ChatRequest::new(
        "default",
        vec![ModelChatMessage::user(&prompt)],
    )
    .with_max_tokens(256)
    .with_temperature(0.2);

    match router.route_and_chat(&prompt, chat_request).await {
        Ok(response) => Ok(response
            .choices
            .first()
            .map(|c| c.message.content.clone())
            .unwrap_or_default()),
        Err(e) => Err(format!("补全失败: {}", e)),
    }
}

// =============================================================================
// Tauri Commands - 文件系统
// =============================================================================

/// 列出目录内容
#[tauri::command]
async fn list_directory(
    path: String,
) -> Result<Vec<FileEntry>, String> {
    let mut entries = Vec::new();
    let ignore_dirs = [
        ".git", "node_modules", "target", "__pycache__", ".vs", "dist", "build",
    ];

    let mut read_dir = tokio::fs::read_dir(&path)
        .await
        .map_err(|e| format!("读取目录失败: {}", e))?;

    while let Some(entry) = read_dir
        .next_entry()
        .await
        .map_err(|e| e.to_string())?
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if ignore_dirs.contains(&name.as_str()) {
            continue;
        }

        let entry_path = entry.path().to_string_lossy().to_string();
        let metadata = entry.metadata().await.map_err(|e| e.to_string())?;
        let is_dir = metadata.is_dir();
        let size = if is_dir { None } else { Some(metadata.len()) };

        entries.push(FileEntry {
            name,
            path: entry_path,
            is_dir,
            children: None,
            size,
        });
    }

    // 目录优先，然后按名称排序
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(entries)
}

/// 列出文件（兼容旧前端接口）
#[tauri::command]
async fn list_files(path: String) -> Result<Vec<FileEntry>, String> {
    // 复用 list_directory 实现
    list_directory(path).await
}

/// 读取文件内容
#[tauri::command]
async fn read_file_content(
    path: String,
) -> Result<String, String> {
    tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("读取文件失败: {}", e))
}

/// 读取文件（兼容旧前端接口）
#[tauri::command]
async fn read_file(path: String) -> Result<String, String> {
    read_file_content(path).await
}

/// 写入文件
#[tauri::command]
async fn write_file_content(
    path: String,
    content: String,
) -> Result<(), String> {
    if let Some(parent) = std::path::Path::new(&path).parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建目录失败: {}", e))?;
    }
    tokio::fs::write(&path, &content)
        .await
        .map_err(|e| format!("写入文件失败: {}", e))
}

/// 写入文件（兼容旧前端接口）
#[tauri::command]
async fn write_file(path: String, content: String) -> Result<(), String> {
    write_file_content(path, content).await
}

// =============================================================================
// Tauri Commands - 配置
// =============================================================================

/// 获取配置
#[tauri::command]
async fn get_config(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<AppConfig, String> {
    let config = state.config.read().await;
    Ok(AppConfig {
        model: config.general.default_model.clone(),
        theme: "dark".to_string(),
        language: "zh-CN".to_string(),
    })
}

/// 设置配置项
#[tauri::command]
async fn set_config(
    state: tauri::State<'_, Arc<AppState>>,
    key: String,
    value: String,
) -> Result<(), String> {
    let mut config = state.config.write().await;
    match key.as_str() {
        "default_model" => {
            config.general.default_model = value;
        }
        "default_provider" => {
            config.general.default_provider = value;
        }
        "context_window" => {
            config.general.context_window = value
                .parse()
                .map_err(|e| format!("无效的上下文窗口大小: {}", e))?;
        }
        "project_root" => {
            config.general.project_root = Some(value);
        }
        "plan_mode" => {
            config.agent.plan_mode = value
                .parse()
                .map_err(|e| format!("无效的布尔值: {}", e))?;
        }
        "auto_approve_low_risk" => {
            config.agent.auto_approve_low_risk = value
                .parse()
                .map_err(|e| format!("无效的布尔值: {}", e))?;
        }
        "max_iterations" => {
            config.agent.max_iterations = value
                .parse()
                .map_err(|e| format!("无效的迭代次数: {}", e))?;
        }
        _ => {
            return Err(format!("未知的配置项: {}", key));
        }
    }
    // 尝试保存配置到文件
    if let Err(e) = config.save() {
        tracing::warn!("保存配置到文件失败: {}", e);
    }
    Ok(())
}

// =============================================================================
// Tauri Commands - 会话
// =============================================================================

/// 列出历史会话
#[tauri::command]
async fn list_sessions(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SessionMetadataFront>, String> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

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
        })
        .collect())
}

/// 获取会话详情
#[tauri::command]
async fn get_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
) -> Result<serde_json::Value, String> {
    let data = state
        .session_store
        .load(&id)
        .await
        .map_err(|e| e.to_string())?;
    serde_json::to_value(&data).map_err(|e| format!("序列化会话数据失败: {}", e))
}

/// 删除会话
#[tauri::command]
async fn delete_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    state
        .session_store
        .delete(&id)
        .await
        .map_err(|e| e.to_string())
}

/// 搜索会话
#[tauri::command]
async fn search_sessions(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
) -> Result<Vec<SessionMetadataFront>, String> {
    let metadata_list = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    let query_lower = query.to_lowercase();
    let filtered: Vec<SessionMetadataFront> = metadata_list
        .iter()
        .filter(|m| {
            m.title
                .as_ref()
                .map(|t| t.to_lowercase().contains(&query_lower))
                .unwrap_or(false)
                || m.id.to_lowercase().contains(&query_lower)
        })
        .map(|m| SessionMetadataFront {
            id: m.id.clone(),
            title: m.title.clone(),
            created_at: m.created_at.to_rfc3339(),
            updated_at: m.updated_at.to_rfc3339(),
            status: format!("{:?}", m.status),
            message_count: m.message_count,
            model: m.model.clone(),
        })
        .collect();

    Ok(filtered)
}

/// 导出会话
#[tauri::command]
async fn export_session(
    state: tauri::State<'_, Arc<AppState>>,
    id: String,
    format: String,
) -> Result<String, String> {
    let data = state
        .session_store
        .load(&id)
        .await
        .map_err(|e| e.to_string())?;

    match format.as_str() {
        "markdown" | "md" => Ok(SessionStore::export_markdown(&data)),
        "json" => SessionStore::export_json(&data).map_err(|e| e.to_string()),
        _ => Err(format!("不支持的导出格式: {}", format)),
    }
}

/// 恢复会话
///
/// 从 SessionStore 加载会话数据，恢复消息历史到当前会话。
#[tauri::command]
async fn resume_session(
    state: tauri::State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<(), String> {
    // 从存储加载会话数据
    let data = state
        .session_store
        .load(&session_id)
        .await
        .map_err(|e| format!("加载会话失败: {}", e))?;

    // 恢复消息历史
    let mut messages = state.current_messages.write().await;
    messages.clear();
    for msg in &data.messages {
        messages.push(msg.clone());
    }

    // 设置当前会话 ID
    let mut sid = state.current_session_id.write().await;
    *sid = Some(session_id);

    tracing::info!("已恢复会话，消息数: {}", messages.len());
    Ok(())
}

/// 创建新会话
#[tauri::command]
async fn new_session(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<String, String> {
    // 清空当前消息
    {
        let mut messages = state.current_messages.write().await;
        messages.clear();
    }

    // 生成新会话 ID
    let session_id = uuid::Uuid::new_v4().to_string();
    {
        let mut sid = state.current_session_id.write().await;
        *sid = Some(session_id.clone());
    }

    // 清除审批通道
    {
        let mut tx = state.approval_tx.write().await;
        *tx = None;
    }

    tracing::info!("创建新会话: {}", session_id);
    Ok(session_id)
}

// =============================================================================
// Tauri Commands - 工具
// =============================================================================

/// 列出工具
#[tauri::command]
fn list_tools(state: tauri::State<'_, Arc<AppState>>) -> Vec<ToolInfo> {
    state
        .executor
        .registry()
        .all()
        .iter()
        .map(|tool| ToolInfo {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool.parameters.clone(),
        })
        .collect()
}

/// 执行工具
#[tauri::command]
async fn execute_tool(
    state: tauri::State<'_, Arc<AppState>>,
    request: ExecuteToolRequest,
) -> Result<ExecuteToolResponse, String> {
    let result = state
        .executor
        .execute(&request.tool_name, &request.arguments)
        .await
        .map_err(|e| e.to_string())?;

    let content = result.content.unwrap_or_default();
    let result_value = serde_json::from_str::<serde_json::Value>(&content)
        .unwrap_or(serde_json::Value::String(content));

    Ok(ExecuteToolResponse {
        result: result_value,
        success: result.success,
    })
}

// =============================================================================
// Tauri Commands - 审批
// =============================================================================

/// 提交审批决定
///
/// 当 Agent 遇到需要审批的操作时，前端通过此命令提交审批结果。
#[tauri::command]
async fn submit_approval(
    state: tauri::State<'_, Arc<AppState>>,
    approved: bool,
    reason: Option<String>,
) -> Result<(), String> {
    let mut tx_guard = state.approval_tx.write().await;
    if let Some(tx) = tx_guard.take() {
        let decision = if approved {
            ApprovalDecision::Approved
        } else {
            ApprovalDecision::Rejected {
                reason: reason.unwrap_or_else(|| "用户拒绝操作".to_string()),
            }
        };
        tx.send(decision)
            .await
            .map_err(|e| format!("发送审批决定失败: {}", e))?;
        Ok(())
    } else {
        Err("当前没有等待审批的操作".to_string())
    }
}

// =============================================================================
// Tauri Commands - 扩展思考
// =============================================================================

/// 设置思考级别
#[tauri::command]
async fn set_effort_level(
    state: tauri::State<'_, Arc<AppState>>,
    level: String,
) -> Result<String, String> {
    let effort = match level.to_lowercase().as_str() {
        "low" => EffortLevel::Low,
        "medium" | "med" => EffortLevel::Medium,
        "high" => EffortLevel::High,
        "xhigh" | "x-high" | "extreme" => EffortLevel::XHigh,
        _ => return Err(format!("未知思考级别: {}。可选: low, medium, high, xhigh", level)),
    };

    let mut current = state.effort_level.write().await;
    *current = effort.clone();

    Ok(format!("{:?}", effort))
}

// =============================================================================
// Tauri Commands - 插件
// =============================================================================

/// 列出插件
#[tauri::command]
async fn list_plugins(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<PluginInfo>, String> {
    let runtime = state.plugin_runtime.read().await;
    let skills_info: Vec<PluginInfo> = runtime
        .list_commands()
        .iter()
        .map(|(name, desc)| PluginInfo {
            name: format!("/{}", name),
            description: desc.to_string(),
            enabled: true,
        })
        .chain(
            runtime
                .list_subagents()
                .iter()
                .map(|(name, desc)| PluginInfo {
                    name: name.to_string(),
                    description: desc.to_string(),
                    enabled: true,
                }),
        )
        .collect();

    Ok(skills_info)
}

/// 切换插件启用状态（占位实现）
#[tauri::command]
async fn toggle_plugin(
    _state: tauri::State<'_, Arc<AppState>>,
    name: String,
    enabled: bool,
) -> Result<(), String> {
    tracing::warn!("插件切换功能尚未实现: {} -> {}", name, enabled);
    Err("插件切换功能尚未实现".to_string())
}

/// 安装插件（占位实现）
#[tauri::command]
async fn install_plugin(
    _state: tauri::State<'_, Arc<AppState>>,
    source: String,
) -> Result<(), String> {
    let _ = source;
    Err("插件安装功能尚未实现".to_string())
}

/// 卸载插件（占位实现）
#[tauri::command]
async fn uninstall_plugin(
    _state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<(), String> {
    let _ = name;
    Err("插件卸载功能尚未实现".to_string())
}

/// 获取插件配置（占位实现）
#[tauri::command]
async fn get_plugin_config(
    _state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "name": name,
        "enabled": true,
    }))
}

/// 更新插件配置（占位实现）
#[tauri::command]
async fn update_plugin_config(
    _state: tauri::State<'_, Arc<AppState>>,
    name: String,
    config: serde_json::Value,
) -> Result<(), String> {
    let _ = (name, config);
    Err("插件配置更新功能尚未实现".to_string())
}

// =============================================================================
// Tauri Commands - 终端
// =============================================================================

/// 启动终端进程（简单模式占位）
#[tauri::command]
async fn terminal_spawn(
    command: Option<String>,
    cwd: Option<String>,
) -> Result<String, String> {
    let _ = (command, cwd);
    Err("终端持久化进程尚未实现，请使用 execute_terminal_command".to_string())
}

/// 向终端发送输入（简单模式占位）
#[tauri::command]
async fn terminal_write(id: String, data: String) -> Result<(), String> {
    let _ = (id, data);
    Err("终端写入尚未实现".to_string())
}

/// 调整终端大小（简单模式占位）
#[tauri::command]
async fn terminal_resize(id: String, cols: u32, rows: u32) -> Result<(), String> {
    let _ = (id, cols, rows);
    Err("终端调整大小尚未实现".to_string())
}

/// 终止终端进程（简单模式占位）
#[tauri::command]
async fn terminal_kill(id: String) -> Result<(), String> {
    let _ = id;
    Err("终止终端尚未实现".to_string())
}

/// 执行终端命令（简单模式，非 PTY）
#[tauri::command]
async fn execute_terminal_command(
    command: String,
    cwd: Option<String>,
) -> Result<String, String> {
    let shell = if cfg!(windows) { "cmd" } else { "sh" };
    let shell_arg = if cfg!(windows) { "/C" } else { "-c" };
    let work_dir = cwd.unwrap_or_else(|| ".".to_string());

    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::process::Command::new(shell)
            .arg(shell_arg)
            .arg(&command)
            .current_dir(&work_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| "命令执行超时 (30秒)".to_string())?
    .map_err(|e| format!("执行命令失败: {}", e))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // 使用 TerminalOutput 构造结构化的输出事件
    let term_stdout = TerminalOutput::stdout(stdout.to_string());
    let term_stderr = TerminalOutput::stderr(stderr.to_string());

    let mut result = String::new();
    if !term_stdout.data.is_empty() {
        result.push_str(&term_stdout.data);
    }
    if !term_stderr.data.is_empty() {
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&format!("[{}] {}", term_stderr.stream, term_stderr.data));
    }

    if result.is_empty() {
        result = format!("命令完成 (退出码: {})", output.status.code().unwrap_or(-1));
    }

    Ok(result)
}

// =============================================================================
// Tauri Commands - 仪表盘
// =============================================================================

/// 获取仪表盘统计
#[tauri::command]
async fn get_dashboard_stats(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<DashboardStats, String> {
    let sessions = state
        .session_store
        .list()
        .await
        .map_err(|e| e.to_string())?;

    let total_messages: usize = sessions.iter().map(|s| s.message_count).sum();

    let plugin_runtime = state.plugin_runtime.read().await;
    let active_plugins = plugin_runtime.list_commands().len() + plugin_runtime.list_subagents().len();

    let available_tools = state.executor.registry().count();

    Ok(DashboardStats {
        total_sessions: sessions.len(),
        total_messages,
        active_plugins,
        available_tools,
    })
}

// =============================================================================
// Tauri 应用入口
// =============================================================================

/// Tauri 应用入口
pub fn run() {
    // 在阻塞上下文中初始化 AppState
    let app_state = tauri::async_runtime::block_on(async {
        AppState::new().await.unwrap_or_else(|e| {
            eprintln!("初始化应用状态失败: {}", e);
            std::process::exit(1);
        })
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .manage(Arc::new(app_state))
        .invoke_handler(tauri::generate_handler![
            // 基础
            greet,
            // 对话（Agent 集成）
            send_message,
            get_messages,
            stop_inference,
            // 聊天（兼容旧接口）
            chat,
            inline_completion,
            // 文件系统
            list_directory,
            list_files,
            read_file_content,
            read_file,
            write_file_content,
            write_file,
            // 配置
            get_config,
            set_config,
            // 会话
            list_sessions,
            get_session,
            delete_session,
            search_sessions,
            export_session,
            resume_session,
            new_session,
            // 工具
            list_tools,
            execute_tool,
            get_tool_definitions,
            // 审批
            submit_approval,
            // 扩展思考
            set_effort_level,
            // 插件
            list_plugins,
            toggle_plugin,
            install_plugin,
            uninstall_plugin,
            get_plugin_config,
            update_plugin_config,
            // 终端
            terminal_spawn,
            terminal_write,
            terminal_resize,
            terminal_kill,
            execute_terminal_command,
            // 仪表盘
            get_dashboard_stats,
        ])
        .run(tauri::generate_context!())
        .expect("启动 Tauri 应用失败");
}
