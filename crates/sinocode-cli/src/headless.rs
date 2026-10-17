// =============================================================================
// SinoCode CLI - Headless 模式
// =============================================================================
// 非交互式运行模式，用于 CI/CD 自动化场景。
// 支持三种权限模式：Suggest、AutoEdit、FullAuto。
// =============================================================================

use sinocode_core::config::SinoCodeConfig;
use sinocode_core::convert::tool_to_definition;
use sinocode_models::effort::EffortLevel as AgentEffortLevel;
use sinocode_models::provider::{ModelProvider, OpenAiProvider, ProviderConfig};
use sinocode_models::router::ModelRouter;
use sinocode_models::types::{ChatMessage, ChatRequest, ChatStreamChunk, ToolCall, ToolDefinition};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
use futures::StreamExt;
use std::sync::{Arc, RwLock};
use tracing::{error, warn};

/// Headless 运行配置
#[derive(Debug, Clone)]
pub struct HeadlessConfig {
    /// 要执行的提示词
    pub prompt: String,
    /// 最大迭代次数
    pub max_iterations: usize,
    /// 权限模式
    pub permission_mode: PermissionMode,
    /// 输出格式
    pub output_format: OutputFormat,
    /// 工作目录
    pub working_dir: Option<String>,
    /// 指定模型
    pub model: Option<String>,
    /// 努力级别
    pub effort: AgentEffortLevel,
}

/// 权限模式
#[derive(Debug, Clone, PartialEq)]
pub enum PermissionMode {
    /// 建议模式 - 只显示建议，不执行
    Suggest,
    /// 自动编辑模式 - 自动执行文件修改，命令需确认
    AutoEdit,
    /// 完全自动模式 - 自动执行所有操作
    FullAuto,
}

impl PermissionMode {
    /// 从字符串解析权限模式
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "suggest" => Some(Self::Suggest),
            "auto-edit" | "autoedit" => Some(Self::AutoEdit),
            "full-auto" | "fullauto" | "auto" => Some(Self::FullAuto),
            _ => None,
        }
    }
}

/// 输出格式
#[derive(Debug, Clone, PartialEq)]
pub enum OutputFormat {
    /// 纯文本
    Text,
    /// JSON 格式（最终结果）
    Json,
    /// JSON 流式格式（逐事件输出 JSONL）
    JsonStream,
    /// 静默模式（只输出最终结果）
    Quiet,
}

impl OutputFormat {
    /// 从字符串解析输出格式
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "json-stream" | "jsonl" | "ndjson" => Some(Self::JsonStream),
            "quiet" | "silent" => Some(Self::Quiet),
            _ => None,
        }
    }
}

/// Headless 流式事件（用于 JsonStream 输出格式）
///
/// 借鉴 Cline CLI 的 JSON mode：在执行过程中逐事件输出 JSONL，
/// 每个 JSON 对象占一行，便于 CI/CD 管道程序化解析。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HeadlessEvent {
    /// Agent 开始推理
    InferenceStart { iteration: usize },
    /// Agent 推理完成
    InferenceComplete {
        iteration: usize,
        content: String,
        tool_call_count: usize,
    },
    /// 工具调用开始
    ToolCallStart {
        iteration: usize,
        tool: String,
        arguments: String,
    },
    /// 工具调用完成
    ToolCallComplete {
        iteration: usize,
        tool: String,
        success: bool,
        duration_ms: u64,
        output: String,
    },
    /// 最终结果
    Done {
        output: String,
        tokens_used: usize,
        iterations: usize,
        success: bool,
        duration_ms: u64,
    },
}

impl HeadlessEvent {
    /// 输出为 JSONL（单行 JSON）
    pub fn to_jsonl(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string(self)?)
    }
}

/// Headless 运行结果
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct HeadlessResult {
    /// 最终输出
    pub output: String,
    /// 使用的 Token 总数（输入 + 输出）
    pub tokens_used: usize,
    /// 输入 Token 数
    pub prompt_tokens: usize,
    /// 输出 Token 数
    pub completion_tokens: usize,
    /// 执行的迭代次数
    pub iterations: usize,
    /// 是否成功
    pub success: bool,
    /// 执行时间（毫秒）
    pub duration_ms: u64,
}

/// 运行 Headless 模式
pub async fn run_headless(config: HeadlessConfig) -> anyhow::Result<HeadlessResult> {
    let start = std::time::Instant::now();

    // 1. 加载配置
    let app_config = SinoCodeConfig::load();

    // 2. 确定工作目录
    let working_dir = config
        .working_dir
        .clone()
        .or(app_config.general.project_root.clone())
        .unwrap_or_else(|| ".".to_string());

    // 3. 创建模型路由器
    let model_name = config
        .model
        .clone()
        .unwrap_or_else(|| app_config.general.default_model.clone());
    let mut router = create_headless_router(&app_config, &model_name)?;

    // 如果用户指定了模型（非默认），设置路由器的 user_override
    if config.model.is_some() {
        router.set_user_override(Some(model_name.clone()));
    }

    // 4. 创建工具执行器（含检查点回调）
    let plan_mode = config.permission_mode == PermissionMode::Suggest;
    let skip_approval = config.permission_mode == PermissionMode::FullAuto;

    // 创建检查点管理器，使 headless 模式也支持文件回滚
    let checkpoint_callback: Option<Arc<dyn sinocode_tools::types::CheckpointCallback>> = {
        let project_root = std::path::PathBuf::from(&working_dir);
        match sinocode_core::checkpoint::CheckpointManager::default_path(project_root) {
            Ok(manager) => {
                let wrapper = sinocode_core::checkpoint::CheckpointCallbackWrapper::new(manager);
                Some(Arc::new(wrapper))
            }
            Err(e) => {
                warn!("检查点管理器初始化失败，headless 模式将不支持回滚: {}", e);
                None
            }
        }
    };

    // 创建插件运行时（注入 skill_loader 使 read_file 的 skill:// URI 可用）
    let plugin_runtime =
        sinocode_plugins::PluginRuntime::new(std::path::PathBuf::from(&working_dir))
            .await
            .unwrap_or_else(|e| {
                warn!("插件运行时初始化失败，使用空实例: {}", e);
                sinocode_plugins::PluginRuntime::empty(std::path::PathBuf::from(&working_dir))
            });
    let plugin_runtime: Arc<tokio::sync::RwLock<sinocode_plugins::PluginRuntime>> =
        Arc::new(tokio::sync::RwLock::new(plugin_runtime));

    let executor = create_headless_executor(
        plan_mode,
        skip_approval,
        &working_dir,
        checkpoint_callback,
        plugin_runtime,
        app_config.agent.strict_tool_param_validation,
    );

    // headless 直接经 ToolExecutor 跑自实现循环（无 AgentLoop），按需懒连接
    // 不参与；仅连接插件包声明的非按需 MCP 服务器并注册其 mcp__* 工具。
    {
        let shared: sinocode_tools::mcp::SharedMcpClients =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        executor.set_mcp_clients(shared.clone());
        // headless 不加载用户 .mcp.json，因此用户同名集合为空（与既有行为一致）
        let user_names = std::collections::HashSet::new();
        let _on_demand_table = sinocode_core::on_demand_mcp::reconcile_plugin_transports(
            std::path::Path::new(&working_dir),
            &user_names,
            executor.registry(),
            &shared,
        )
        .await;
    }

    // 5. 获取当前模型名（优先使用用户指定的模型）
    let current_model = if config.model.is_some() {
        model_name.clone()
    } else {
        router
            .get_provider(router.default_provider_name().unwrap_or(""))
            .map(|p| p.default_model().to_string())
            .unwrap_or(model_name)
    };

    // 6. 获取工具定义
    let tools: Vec<ToolDefinition> = executor
        .registry()
        .all()
        .iter()
        .map(tool_to_definition)
        .collect();

    // 7. 执行 Agent 循环
    let mut messages = vec![ChatMessage::user(&config.prompt)];
    let mut total_prompt_tokens = 0usize;
    let mut total_completion_tokens = 0usize;
    let mut iterations = 0usize;
    let mut final_output = String::new();
    let mut success = true;

    // 获取模型最大输出 Token 数
    let max_output_tokens = router
        .get_provider(router.default_provider_name().unwrap_or(""))
        .map(|p| p.max_output_tokens())
        .unwrap_or(4096);

    // 根据努力级别调整推理参数和行为
    let (effort_max_tokens, effort_max_iterations, effort_truncate_output) = match config.effort {
        AgentEffortLevel::Fast => (max_output_tokens / 2, 10.min(config.max_iterations), 5000),
        AgentEffortLevel::Normal => (max_output_tokens, config.max_iterations, 50000),
        AgentEffortLevel::High => (max_output_tokens, config.max_iterations, 50000),
        AgentEffortLevel::Ultra => (max_output_tokens, 100.max(config.max_iterations), 50000),
    };
    let skip_review = config.effort.skip_review();

    for i in 0..effort_max_iterations {
        iterations = i + 1;

        emit_event(
            &HeadlessEvent::InferenceStart {
                iteration: iterations,
            },
            &config.output_format,
        );

        // 构建推理请求
        let mut request = ChatRequest::new(&current_model, messages.clone());
        if !tools.is_empty() {
            request = request.with_tools(tools.clone());
        }
        request = request.with_max_tokens(effort_max_tokens);

        // 推理
        let (content, tool_calls, usage) =
            match try_stream_inference(&router, &config.prompt, request).await {
                Ok(result) => result,
                Err(e) => {
                    final_output = format!("推理失败: {}", e);
                    success = false;
                    break;
                }
            };

        // 添加助手消息
        let assistant_msg = if tool_calls.is_empty() {
            ChatMessage::assistant(&content)
        } else {
            ChatMessage::assistant_with_tools(&content, tool_calls.clone())
        };
        messages.push(assistant_msg);

        // 累加本轮真实 token 用量（优先取 API usage；若接口未返回则回退到字符估算）
        let prompt_tokens = usage.prompt_tokens as usize;
        let completion_tokens = usage.completion_tokens as usize;
        if prompt_tokens > 0 || completion_tokens > 0 {
            total_prompt_tokens += prompt_tokens;
            total_completion_tokens += completion_tokens;
        } else {
            total_prompt_tokens += content.chars().count() / 4;
        }

        emit_event(
            &HeadlessEvent::InferenceComplete {
                iteration: iterations,
                content: content.clone(),
                tool_call_count: tool_calls.len(),
            },
            &config.output_format,
        );

        // 如果没有工具调用，检查是否需要继续执行
        // 关键修复：简单的完成检测，防止模型过早结束任务
        if tool_calls.is_empty() {
            // 检查内容是否为空
            if content.trim().is_empty() {
                // 空响应，注入续写提示
                messages.push(ChatMessage::user(
                    "你没有输出任何内容。请继续执行任务，使用工具完成工作。如果任务已完成，请输出总结。"
                ));
                continue;
            }

            // 检查内容是否包含"继续工作"的信号（如太短、只是计划描述等）
            let content_lower = content.to_lowercase();
            let is_too_short = content.chars().count() < 20;

            // 检查是否为意图描述而非最终回复
            let intent_signals = [
                "让我",
                "我需要",
                "我将",
                "我来",
                "我先",
                "let me",
                "i need to",
                "i will",
            ];
            let has_intent = intent_signals.iter().any(|s| content_lower.starts_with(s));

            // 如果内容太短或以意图短语开头，注入续写提示
            if is_too_short || (has_intent && iterations > 1) {
                messages.push(ChatMessage::user(
                    "你的回复太短或只是在描述计划。请使用工具继续执行任务，完成后再输出总结。",
                ));
                continue;
            }

            // 正常完成
            final_output = content;
            break;
        }

        // 执行工具调用
        for tc in &tool_calls {
            let tool_name = &tc.function.name;

            emit_event(
                &HeadlessEvent::ToolCallStart {
                    iteration: iterations,
                    tool: tool_name.clone(),
                    arguments: tc.function.arguments.clone(),
                },
                &config.output_format,
            );
            let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                Ok(v) => v,
                Err(e) => {
                    // 参数 JSON 解析失败：回传错误让模型修正，而非带空对象盲执行
                    let err_msg = format!(
                        "工具参数 JSON 解析失败 ({}): {}",
                        tool_name, e
                    );
                    emit_event(
                        &HeadlessEvent::ToolCallComplete {
                            iteration: iterations,
                            tool: tool_name.clone(),
                            success: false,
                            duration_ms: 0,
                            output: err_msg.clone(),
                        },
                        &config.output_format,
                    );
                    messages.push(ChatMessage::tool_result(&tc.id, &err_msg));
                    continue;
                }
            };

            // 权限检查
            if config.permission_mode == PermissionMode::Suggest {
                // 建议模式：不执行，只记录
                let msg = format!(
                    "[建议] 执行工具: {}({})",
                    tool_name,
                    truncate_str(&tc.function.arguments, 100)
                );
                if config.output_format != OutputFormat::Quiet {
                    eprintln!("{}", msg);
                }
                messages.push(ChatMessage::tool_result(
                    &tc.id,
                    format!("建议模式：跳过执行 {}", tool_name),
                ));
                continue;
            }

            // 执行工具
            let result = executor.execute(tool_name, &args).await;
            match result {
                Ok(exec_result) => {
                    let result_content = if exec_result.success {
                        exec_result.content.unwrap_or_default()
                    } else {
                        format!(
                            "工具执行失败: {}",
                            exec_result.error.as_deref().unwrap_or("未知错误")
                        )
                    };

                    // 根据 effort 级别截断输出（按字节边界安全截断，避免在多字节 UTF-8 字符中间切片 panic）
                    let result_content = if result_content.len() > effort_truncate_output {
                        let end = result_content
                            .char_indices()
                            .take_while(|(i, _)| *i <= effort_truncate_output)
                            .last()
                            .map(|(i, c)| i + c.len_utf8())
                            .unwrap_or(0);
                        format!(
                            "{}...[输出已截断，共 {} 字符]",
                            &result_content[..end],
                            result_content.chars().count()
                        ) // R13-F15: 显示字符数而非字节数
                    } else {
                        result_content.clone()
                    };

                    if config.output_format != OutputFormat::Quiet {
                        eprintln!(
                            "[工具] {} - {} ({}ms){}",
                            tool_name,
                            if exec_result.success {
                                "成功"
                            } else {
                                "失败"
                            },
                            exec_result.duration_ms,
                            if skip_review {
                                " [快速模式: 跳过审查]"
                            } else {
                                ""
                            }
                        );
                    }

                    emit_event(
                        &HeadlessEvent::ToolCallComplete {
                            iteration: iterations,
                            tool: tool_name.clone(),
                            success: exec_result.success,
                            duration_ms: exec_result.duration_ms,
                            output: result_content.clone(),
                        },
                        &config.output_format,
                    );

                    messages.push(ChatMessage::tool_result(&tc.id, &result_content));
                }
                Err(e) => {
                    let err_msg = format!("工具执行错误: {}", e);
                    if config.output_format != OutputFormat::Quiet {
                        eprintln!("[工具] {} - 错误: {}", tool_name, e);
                    }
                    emit_event(
                        &HeadlessEvent::ToolCallComplete {
                            iteration: iterations,
                            tool: tool_name.clone(),
                            success: false,
                            duration_ms: 0,
                            output: err_msg.clone(),
                        },
                        &config.output_format,
                    );
                    messages.push(ChatMessage::tool_result(&tc.id, &err_msg));
                }
            }
        }

        // Ultra 模式下，工具执行后添加审查提示
        if config.effort == AgentEffortLevel::Ultra && !tool_calls.is_empty() {
            messages.push(ChatMessage::user(
                "请审查上一步工具调用的结果，确认是否正确，如有问题请修正。",
            ));
        }
    }

    // 如果达到最大迭代次数
    if iterations >= effort_max_iterations && final_output.is_empty() {
        final_output = "达到最大迭代次数限制".to_string();
        success = false;
    }

    let duration_ms = start.elapsed().as_millis() as u64;

    // 输出结果
    let result = HeadlessResult {
        output: final_output.clone(),
        tokens_used: total_prompt_tokens + total_completion_tokens,
        prompt_tokens: total_prompt_tokens,
        completion_tokens: total_completion_tokens,
        iterations,
        success,
        duration_ms,
    };

    match config.output_format {
        // Text / Quiet 不再在此打印，统一由 main.rs 在拿到 HeadlessResult 后经
        // markdown 渲染器输出一次，避免与调用方重复打印并支持终端格式美化。
        OutputFormat::Text => {}
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        OutputFormat::JsonStream => {
            emit_event(
                &HeadlessEvent::Done {
                    output: final_output,
                    tokens_used: total_prompt_tokens + total_completion_tokens,
                    iterations,
                    success,
                    duration_ms,
                },
                &config.output_format,
            );
        }
        OutputFormat::Quiet => {}
    }

    Ok(result)
}

/// 创建 Headless 模式的模型路由器
fn create_headless_router(config: &SinoCodeConfig, model: &str) -> anyhow::Result<ModelRouter> {
    let mut router = ModelRouter::new();

    if !config.general.providers.is_empty() {
        for entry in &config.general.providers {
            let api_key = entry
                .api_key_env
                .as_ref()
                .and_then(|env_var| std::env::var(env_var).ok())
                .or_else(|| config.get_api_key(&entry.name));

            let provider: Arc<dyn ModelProvider> = match entry.provider_type.as_str() {
                "openai" => {
                    let key = api_key.unwrap_or_default();
                    let mut pc = ProviderConfig::openai(&key);
                    pc.available_models = entry.available_models.clone();
                    pc.default_model = entry.model.clone();
                    if let Some(ref base_url) = entry.base_url {
                        pc.base_url = base_url.clone();
                    }
                    Arc::new(OpenAiProvider::new(pc)?)
                }
                _ => {
                    // 未知/自定义 provider_type 回退到 OpenAI 兼容模式（许多国内厂商
                    // 都用 OpenAI 兼容协议但声明自定义 type），属于正常运行时降级。
                    // 降为 info 避免启动时噪声。
                    tracing::info!(
                        "自定义 provider_type '{}' (provider={}) 使用 OpenAI 兼容模式",
                        entry.provider_type,
                        entry.name
                    );
                    let key = api_key.unwrap_or_default();
                    let mut pc = ProviderConfig::openai(&key);
                    pc.available_models = entry.available_models.clone();
                    pc.default_model = entry.model.clone();
                    if let Some(ref base_url) = entry.base_url {
                        pc.base_url = base_url.clone();
                    }
                    Arc::new(OpenAiProvider::new(pc)?)
                }
            };
            router.add_provider(&entry.name, provider, None);
        }
    }

    if router.provider_count() == 0 {
        let api_key = config
            .get_api_key("openai")
            .ok_or_else(|| anyhow::anyhow!("API Key 未配置"))?;
        let mut pc = ProviderConfig::openai(&api_key);
        pc.default_model = model.to_string();
        let provider: Arc<dyn ModelProvider> = Arc::new(OpenAiProvider::new(pc)?);
        router.add_provider("openai", provider, None);
    }

    if router.default_provider_name().is_none() {
        router.set_default_provider(&config.general.default_provider);
    }

    Ok(router)
}

/// 创建 Headless 模式的工具执行器
fn create_headless_executor(
    plan_mode: bool,
    skip_approval: bool,
    working_dir: &str,
    checkpoint_callback: Option<Arc<dyn sinocode_tools::types::CheckpointCallback>>,
    plugin_runtime: Arc<tokio::sync::RwLock<sinocode_plugins::PluginRuntime>>,
    strict_param_validation: bool,
) -> Arc<ToolExecutor> {
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: working_dir.to_string(),
        plan_mode: Arc::new(RwLock::new(plan_mode)),
        skip_approval,
        permission_mode: Arc::new(RwLock::new("recommended".to_string())),
        timeout_ms: 30_000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 120,
        command_idle_timeout_secs: Arc::new(RwLock::new(180)),
        os_sandbox_config: None,
        checkpoint_callback: Arc::new(RwLock::new(checkpoint_callback)),
        session_history_searcher: None,
        skill_loader: Some(Arc::new(sinocode_plugins::PluginRuntimeSkillLoader::new(
            plugin_runtime,
        ))),
        output_callback: Arc::new(RwLock::new(None)),
        allowed_commands: None,
        allowed_commands_override: Arc::new(RwLock::new(None)),
        session_allowed_commands: Arc::new(RwLock::new(std::collections::HashSet::new())),
        tool_timeouts: Default::default(),
        // R11-DEEP-001: 修复 headless 模式跳过权限规则加载的安全漏洞。
        // 原实现 `Default::default()` 导致用户在 ~/.sinocode/permissions.json
        // 和 .sinocode/settings.json 中配置的 allow/deny/ask 规则全部失效，
        // headless 模式下安全策略被静默绕过。现与 main.rs / provider_factory.rs
        // 保持一致，调用 load_permission_rules_with_settings 加载完整规则。
        permission_rules: crate::load_permission_rules_with_settings(std::path::Path::new(
            working_dir,
        )),
        protected_files: Default::default(),
        runtime_overrides: Default::default(),
        // v1.0.437：调用方工具白名单（子代理隔离用，默认不限制）
        caller_tool_allowlist: Default::default(),
        // v1.0.437：路径白名单（用户逐条确认，默认空）
        path_allowlist: Default::default(),
        current_tool_name: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
    };
    Arc::new(ToolExecutor::new_with_policy(
        registry,
        context,
        if strict_param_validation {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Strict
        } else {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Lenient
        },
    ))
}

/// 发射流式事件（用于 JsonStream 输出格式）
fn emit_event(event: &HeadlessEvent, output_format: &OutputFormat) {
    if output_format == &OutputFormat::JsonStream {
        if let Ok(jsonl) = event.to_jsonl() {
            println!("{}", jsonl);
        }
    }
}

/// 尝试流式推理，返回 (内容文本, 工具调用列表, token 用量)
async fn try_stream_inference(
    router: &ModelRouter,
    user_input: &str,
    request: ChatRequest,
) -> anyhow::Result<(String, Vec<ToolCall>, StreamUsage)> {
    // 尝试流式推理
    match router
        .route_and_chat_stream(user_input, request.clone())
        .await
    {
        Ok(stream) => collect_stream(stream).await,
        Err(_) => {
            // 回退到非流式
            let response = router
                .route_and_chat(user_input, request)
                .await
                .map_err(|e| anyhow::anyhow!("{}", e))?;
            let usage = StreamUsage {
                prompt_tokens: response.usage.prompt_tokens,
                completion_tokens: response.usage.completion_tokens,
            };
            let choice = response
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| anyhow::anyhow!("模型返回空响应"))?;
            Ok((
                choice.message.content.as_text(),
                choice.message.tool_calls.unwrap_or_default(),
                usage,
            ))
        }
    }
}

/// 流式推理的 Token 用量统计
#[derive(Debug, Default, Clone, Copy)]
pub struct StreamUsage {
    /// 累计输入 token
    pub prompt_tokens: u32,
    /// 累计输出 token
    pub completion_tokens: u32,
}

/// 从流式响应中收集完整内容
async fn collect_stream(
    mut stream: Box<
        dyn futures::Stream<Item = sinocode_models::error::ModelResult<ChatStreamChunk>>
            + Unpin
            + Send,
    >,
) -> anyhow::Result<(String, Vec<ToolCall>, StreamUsage)> {
    let mut content = String::new();
    let mut tool_calls_map: std::collections::HashMap<u32, ToolCall> =
        std::collections::HashMap::new();
    let mut usage = StreamUsage::default();

    while let Some(chunk_result) = stream.next().await {
        match chunk_result {
            Ok(chunk) => {
                // 从流式块的 usage 中累加真实 token 用量（多数 OpenAI 兼容接口
                // 仅在末块携带完整 usage，其余块为 None，累加非 None 即可得到总数）
                if let Some(u) = chunk.usage {
                    if u.prompt_tokens > 0 {
                        usage.prompt_tokens = u.prompt_tokens;
                    }
                    if u.completion_tokens > 0 {
                        usage.completion_tokens = u.completion_tokens;
                    }
                }
                for choice in chunk.choices {
                    if let Some(token) = choice.delta.content {
                        content.push_str(&token);
                    }
                    if let Some(deltas) = choice.delta.tool_calls {
                        for delta in deltas {
                            let entry =
                                tool_calls_map
                                    .entry(delta.index)
                                    .or_insert_with(|| ToolCall {
                                        id: String::new(),
                                        call_type: "function".to_string(),
                                        function: sinocode_models::types::FunctionCall {
                                            name: String::new(),
                                            arguments: String::new(),
                                        },
                                    });
                            if let Some(id) = delta.id {
                                if !id.is_empty() {
                                    entry.id = id;
                                }
                            }
                            if let Some(name) = delta.name {
                                if !name.is_empty() {
                                    entry.function.name = name;
                                }
                            }
                            if let Some(args) = delta.arguments {
                                entry.function.arguments.push_str(&args);
                            }
                        }
                    }
                }
            }
            Err(e) => {
                // R-HEADLESS-001: 流式块错误须 error 级（warn 在默认 error 过滤下不可见），
                // 否则中途断流会被静默当成完整响应。
                error!("流式响应块错误: {}", e);
                if !content.ends_with("[流式响应中断]") {
                    content.push_str("\n[流式响应中断]");
                }
            }
        }
    }

    // 按 index 键排序，恢复模型返回的工具调用原始顺序
    let mut tool_calls: Vec<(u32, ToolCall)> = tool_calls_map.into_iter().collect();
    tool_calls.sort_by_key(|(idx, _)| *idx);
    let tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();

    Ok((content, tool_calls, usage))
}

/// 截断字符串（字符级别，UTF-8 安全）
fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max_len).collect::<String>())
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_permission_mode_from_str() {
        assert_eq!(
            PermissionMode::from_str("suggest"),
            Some(PermissionMode::Suggest)
        );
        assert_eq!(
            PermissionMode::from_str("auto-edit"),
            Some(PermissionMode::AutoEdit)
        );
        assert_eq!(
            PermissionMode::from_str("autoedit"),
            Some(PermissionMode::AutoEdit)
        );
        assert_eq!(
            PermissionMode::from_str("full-auto"),
            Some(PermissionMode::FullAuto)
        );
        assert_eq!(
            PermissionMode::from_str("auto"),
            Some(PermissionMode::FullAuto)
        );
        assert_eq!(PermissionMode::from_str("unknown"), None);
    }

    #[test]
    fn test_output_format_from_str() {
        assert_eq!(OutputFormat::from_str("text"), Some(OutputFormat::Text));
        assert_eq!(OutputFormat::from_str("json"), Some(OutputFormat::Json));
        assert_eq!(OutputFormat::from_str("quiet"), Some(OutputFormat::Quiet));
        assert_eq!(OutputFormat::from_str("silent"), Some(OutputFormat::Quiet));
        assert_eq!(OutputFormat::from_str("unknown"), None);
    }

    #[test]
    fn test_headless_config() {
        let config = HeadlessConfig {
            prompt: "修复 bug".to_string(),
            max_iterations: 50,
            permission_mode: PermissionMode::AutoEdit,
            output_format: OutputFormat::Json,
            working_dir: Some("/tmp/project".to_string()),
            model: Some("deepseek-v4-flash".to_string()),
            effort: AgentEffortLevel::Normal,
        };

        assert_eq!(config.prompt, "修复 bug");
        assert_eq!(config.max_iterations, 50);
        assert_eq!(config.permission_mode, PermissionMode::AutoEdit);
        assert_eq!(config.output_format, OutputFormat::Json);
    }

    #[test]
    fn test_headless_result_serialization() {
        let result = HeadlessResult {
            output: "修复完成".to_string(),
            tokens_used: 1500,
            prompt_tokens: 1000,
            completion_tokens: 500,
            iterations: 5,
            success: true,
            duration_ms: 3200,
        };

        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("修复完成"));
        assert!(json.contains("1500"));

        let deserialized: HeadlessResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.output, "修复完成");
        assert_eq!(deserialized.tokens_used, 1500);
    }

    #[test]
    fn test_truncate_str() {
        assert_eq!(truncate_str("hello", 10), "hello");
        assert_eq!(truncate_str("hello world", 5), "hello...");
    }
}
