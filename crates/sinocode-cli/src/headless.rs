// =============================================================================
// SinoCode CLI - Headless 模式
// =============================================================================
// 非交互式运行模式，用于 CI/CD 自动化场景。
// 支持三种权限模式：Suggest、AutoEdit、FullAuto。
// =============================================================================

use futures::StreamExt;
use sinocode_core::agent::AgentLoop;
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::convert::tool_to_definition;
use sinocode_models::effort::EffortLevel as AgentEffortLevel;
use sinocode_models::router::ModelRouter;
use sinocode_models::types::{ChatMessage, ChatRequest, ChatStreamChunk, ToolCall, ToolDefinition};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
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

// =============================================================================
// AgentCore / TurnState / run_turn（§7.6 rpc 模式的复用地基）
// =============================================================================
// `run_headless` 此前是「装配 + 一次 prompt 的完整 agent 循环」单体：rpc
// 模式需要**持久会话**（装配一次、多条 prompt 逐轮流跑、事件流式转发），
// 所以拆出 `AgentCore`（装配产物，会话期复用）+ `TurnState`（跨轮状态）
// + `run_turn`（单轮循环：事件经 `sink`、工具日志经 `tool_log`）。
// `run_headless` 变薄壳——行为与事件序列不变，既有消费方（JsonStream 管道）
// 无感；rpc 模式与 headless 共享**同一份**循环实现，不养第二份 agent 循环。

/// Agent 装配产物（路由器 / 执行器 / 工具表 / effort 派生参数）
pub struct AgentCore {
    pub router: ModelRouter,
    pub executor: Arc<ToolExecutor>,
    pub tools: Vec<ToolDefinition>,
    /// 实际使用的模型名（用户指定或 provider 默认）
    pub model_name: String,
    /// effort 折算后的推理上限
    pub effort_max_tokens: usize,
    /// effort 折算后的最大迭代数
    pub max_iterations: usize,
    /// effort 折算后的工具输出截断阈值（字节）
    pub truncate_output: usize,
    /// effort 是否跳过审查提示
    pub skip_review: bool,
    pub permission_mode: PermissionMode,
    pub effort: AgentEffortLevel,
    /// 取消令牌：rpc 的 abort 经它打断工具执行与迭代（推理 await 不可断，
    /// 取消在迭代/工具边界生效——M1 语义，见 §7.9）
    pub cancellation: tokio_util::sync::CancellationToken,
}

impl AgentCore {
    /// 装配（原 run_headless 的 1–6 步：配置 / 路由器 / 执行器 / 工具表）
    pub async fn assemble(
        config: &HeadlessConfig,
        app_config: &SinoCodeConfig,
    ) -> anyhow::Result<Self> {
        // 未显式给出工作目录时用当前目录；不回落 `config.general.project_root`——
        // 那是 GUI 的「上次打开的项目」，回落会让 headless 任务悄悄跑在别的项目上。
        let working_dir = config
            .working_dir
            .clone()
            .unwrap_or_else(|| ".".to_string());

        let model_name = config
            .model
            .clone()
            .unwrap_or_else(|| app_config.general.default_model.clone());
        let mut router = create_headless_router(app_config, &model_name)?;

        if config.model.is_some() {
            router.set_user_override(Some(model_name.clone()));
        }

        let plan_mode = config.permission_mode == PermissionMode::Suggest;
        let skip_approval = config.permission_mode == PermissionMode::FullAuto;

        // 创建检查点管理器，使 headless 模式也支持文件回滚
        let checkpoint_callback: Option<Arc<dyn sinocode_tools::types::CheckpointCallback>> = {
            let project_root = std::path::PathBuf::from(&working_dir);
            match sinocode_core::checkpoint::CheckpointManager::default_path(project_root) {
                Ok(manager) => {
                    let wrapper =
                        sinocode_core::checkpoint::CheckpointCallbackWrapper::new(manager);
                    Some(Arc::new(wrapper))
                }
                Err(e) => {
                    warn!("检查点管理器初始化失败，headless 模式将不支持回滚: {}", e);
                    None
                }
            }
        };

        // 创建插件运行时（注入 skill_loader 使 read_file 的 skill:// URI 可用）
        // 未信任工作区只加载全局资源；headless/CI 可用 SINOCODE_TRUST_WORKSPACE=1 显式放行。
        let plugin_root = std::path::PathBuf::from(&working_dir);
        let workspace_trusted = sinocode_core::is_workspace_trusted(&plugin_root);
        let plugin_runtime =
            sinocode_plugins::PluginRuntime::new(plugin_root.clone(), workspace_trusted)
                .await
                .unwrap_or_else(|e| {
                    warn!("插件运行时初始化失败，使用空实例: {}", e);
                    sinocode_plugins::PluginRuntime::empty(plugin_root)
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

        // 获取当前模型名（优先使用用户指定的模型）
        let current_model = if config.model.is_some() {
            model_name.clone()
        } else {
            router
                .get_provider(router.default_provider_name().unwrap_or(""))
                .map(|p| p.default_model().to_string())
                .unwrap_or(model_name.clone())
        };

        // 获取工具定义
        let tools: Vec<ToolDefinition> = executor
            .registry()
            .all()
            .iter()
            .map(tool_to_definition)
            .collect();

        // 获取模型最大输出 Token 数
        let max_output_tokens: usize = router
            .get_provider(router.default_provider_name().unwrap_or(""))
            .map(|p| p.max_output_tokens() as usize)
            .unwrap_or(4096);

        // 根据努力级别调整推理参数和行为
        let (effort_max_tokens, max_iterations, truncate_output) = match config.effort {
            AgentEffortLevel::Fast => (max_output_tokens / 2, 10.min(config.max_iterations), 5000),
            AgentEffortLevel::Normal => (max_output_tokens, config.max_iterations, 50000),
            AgentEffortLevel::High => (max_output_tokens, config.max_iterations, 50000),
            AgentEffortLevel::Ultra => (max_output_tokens, 100.max(config.max_iterations), 50000),
        };
        let skip_review = config.effort.skip_review();

        Ok(Self {
            router,
            executor,
            tools,
            model_name: current_model,
            effort_max_tokens,
            max_iterations,
            truncate_output,
            skip_review,
            permission_mode: config.permission_mode.clone(),
            effort: config.effort.clone(),
            cancellation: tokio_util::sync::CancellationToken::new(),
        })
    }
}

/// 跨轮会话状态（rpc 模式持久；headless 单轮即弃）
#[derive(Default)]
pub struct TurnState {
    pub messages: Vec<ChatMessage>,
    pub total_prompt_tokens: usize,
    pub total_completion_tokens: usize,
    pub iterations: usize,
}

/// 单轮执行结局
pub struct TurnOutcome {
    /// 最终输出（空串 = 未产出）
    pub output: String,
    pub success: bool,
    /// 被 cancellation 打断（rpc 的 abort）
    pub aborted: bool,
}

/// 跑一轮 prompt 的完整 agent 循环（事件经 `sink`、工具日志经 `tool_log`）
///
/// 与原 run_headless 循环体一一对应（行为/事件序列不变）：
/// - `sink` 承接全部 [`HeadlessEvent`]（headless 侧转发 JsonStream；rpc 侧
///   包上 `{"type":"event",...}` 转发 stdout）；
/// - `tool_log` 承接人类可读的进度行（headless 侧 eprintln 按 OutputFormat
///   分流；rpc 侧走 tracing，不污染 stdout 协议流）；
/// - `core.cancellation` 在迭代边界检查，触发即提前返回 `aborted=true`。
pub async fn run_turn(
    core: &AgentCore,
    state: &mut TurnState,
    prompt: &str,
    cancel: &tokio_util::sync::CancellationToken,
    sink: &(dyn Fn(&HeadlessEvent) + Send + Sync),
    tool_log: &(dyn Fn(&str) + Send + Sync),
) -> TurnOutcome {
    let start = std::time::Instant::now();
    let mut final_output = String::new();
    let mut success = true;
    let mut aborted = false;
    // 连续「只描述下一步、不调工具」的续写提示次数上限
    const PENDING_ACTION_LIMIT: u32 = 3;
    let mut pending_action_nudges: u32 = 0;

    state.messages.push(ChatMessage::user(prompt));

    for i in 0..core.max_iterations {
        if cancel.is_cancelled() {
            aborted = true;
            success = false;
            break;
        }
        let iterations = i + 1;
        state.iterations = iterations;

        sink(&HeadlessEvent::InferenceStart {
            iteration: iterations,
        });

        // 构建推理请求
        let mut request = ChatRequest::new(&core.model_name, state.messages.clone());
        if !core.tools.is_empty() {
            request = request.with_tools(core.tools.clone());
        }
        request = request.with_max_tokens(core.effort_max_tokens as u32);

        // 推理
        let (content, tool_calls, usage) =
            match try_stream_inference(&core.router, prompt, request).await {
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
        state.messages.push(assistant_msg);

        // 累加本轮真实 token 用量（优先取 API usage；若接口未返回则回退到字符估算）
        let prompt_tokens = usage.prompt_tokens as usize;
        let completion_tokens = usage.completion_tokens as usize;
        if prompt_tokens > 0 || completion_tokens > 0 {
            state.total_prompt_tokens += prompt_tokens;
            state.total_completion_tokens += completion_tokens;
        } else {
            state.total_prompt_tokens += content.chars().count() / 4;
        }

        sink(&HeadlessEvent::InferenceComplete {
            iteration: iterations,
            content: content.clone(),
            tool_call_count: tool_calls.len(),
        });

        // 如果没有工具调用，检查是否需要继续执行
        // 关键修复：简单的完成检测，防止模型过早结束任务
        if tool_calls.is_empty() {
            // 检查内容是否为空
            if content.trim().is_empty() {
                // 空响应，注入续写提示
                state.messages.push(ChatMessage::user(
                    "你没有输出任何内容。请继续执行任务，使用工具完成工作。如果任务已完成，请输出总结。",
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

            // 与主循环同一判定：正文停在「我这就去做」这类未完成意图上却无工具调用。
            // 旧实现只看开头短语，模型的超长推演（例如 16k 字英文、最后一句
            // "Let me check … first."）会被当成最终回复，任务半途而废。
            let pending_action = AgentLoop::content_ends_with_pending_action(&content);

            if pending_action && pending_action_nudges >= PENDING_ACTION_LIMIT {
                // 连续多轮只说不做：如实失败，不把半截推演当产出
                final_output = format!(
                    "模型连续 {PENDING_ACTION_LIMIT} 次只在正文中描述下一步、未调用任何工具，任务未完成。"
                );
                success = false;
                break;
            }

            // 如果内容太短、以意图短语开头或停在未完成意图上，注入续写提示
            if is_too_short || (has_intent && iterations > 1) || pending_action {
                if pending_action {
                    pending_action_nudges += 1;
                }
                state.messages.push(ChatMessage::user(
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

            sink(&HeadlessEvent::ToolCallStart {
                iteration: iterations,
                tool: tool_name.clone(),
                arguments: tc.function.arguments.clone(),
            });
            let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                Ok(v) => v,
                Err(e) => {
                    // 参数 JSON 解析失败：回传错误让模型修正，而非带空对象盲执行
                    let err_msg = format!("工具参数 JSON 解析失败 ({}): {}", tool_name, e);
                    sink(&HeadlessEvent::ToolCallComplete {
                        iteration: iterations,
                        tool: tool_name.clone(),
                        success: false,
                        duration_ms: 0,
                        output: err_msg.clone(),
                    });
                    state
                        .messages
                        .push(ChatMessage::tool_result(&tc.id, &err_msg));
                    continue;
                }
            };

            // 权限检查
            if core.permission_mode == PermissionMode::Suggest {
                // 建议模式：不执行，只记录
                tool_log(&format!(
                    "[建议] 执行工具: {}({})",
                    tool_name,
                    truncate_str(&tc.function.arguments, 100)
                ));
                state.messages.push(ChatMessage::tool_result(
                    &tc.id,
                    format!("建议模式：跳过执行 {}", tool_name),
                ));
                continue;
            }

            // 执行工具
            let result = core.executor.execute(tool_name, &args).await;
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
                    let result_content = if result_content.len() > core.truncate_output {
                        let end = result_content
                            .char_indices()
                            .take_while(|(i, _)| *i <= core.truncate_output)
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

                    tool_log(&format!(
                        "[工具] {} - {} ({}ms){}",
                        tool_name,
                        if exec_result.success {
                            "成功"
                        } else {
                            "失败"
                        },
                        exec_result.duration_ms,
                        if core.skip_review {
                            " [快速模式: 跳过审查]"
                        } else {
                            ""
                        }
                    ));

                    sink(&HeadlessEvent::ToolCallComplete {
                        iteration: iterations,
                        tool: tool_name.clone(),
                        success: exec_result.success,
                        duration_ms: exec_result.duration_ms,
                        output: result_content.clone(),
                    });

                    state
                        .messages
                        .push(ChatMessage::tool_result(&tc.id, &result_content));
                }
                Err(e) => {
                    let err_msg = format!("工具执行错误: {}", e);
                    tool_log(&format!("[工具] {} - 错误: {}", tool_name, e));
                    sink(&HeadlessEvent::ToolCallComplete {
                        iteration: iterations,
                        tool: tool_name.clone(),
                        success: false,
                        duration_ms: 0,
                        output: err_msg.clone(),
                    });
                    state
                        .messages
                        .push(ChatMessage::tool_result(&tc.id, &err_msg));
                }
            }
        }

        // Ultra 模式下，工具执行后添加审查提示
        if core.effort == AgentEffortLevel::Ultra && !tool_calls.is_empty() {
            state.messages.push(ChatMessage::user(
                "请审查上一步工具调用的结果，确认是否正确，如有问题请修正。",
            ));
        }
    }

    // 如果达到最大迭代次数
    if state.iterations >= core.max_iterations && final_output.is_empty() && !aborted {
        final_output = "达到最大迭代次数限制".to_string();
        success = false;
    }
    if aborted {
        final_output = "已被中止".to_string();
    }

    let duration_ms = start.elapsed().as_millis() as u64;
    sink(&HeadlessEvent::Done {
        output: final_output.clone(),
        tokens_used: state.total_prompt_tokens + state.total_completion_tokens,
        iterations: state.iterations,
        success,
        duration_ms,
    });

    TurnOutcome {
        output: final_output,
        success,
        aborted,
    }
}

/// Headless 流式事件（用于 JsonStream 输出格式）
///
/// JSON mode：在执行过程中逐事件输出 JSONL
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

/// 运行 Headless 模式（薄壳：装配 → 单轮 → 输出格式化，循环体在 [`run_turn`]）
pub async fn run_headless(config: HeadlessConfig) -> anyhow::Result<HeadlessResult> {
    let start = std::time::Instant::now();
    let app_config = SinoCodeConfig::load();
    let core = AgentCore::assemble(&config, &app_config).await?;
    let mut state = TurnState::default();

    // 事件与工具日志按输出格式分流（与原实现行为一致）：
    // - JsonStream：事件逐条 stdout JSONL（含 run_turn 尾部的 Done）
    // - 非 Quiet：工具日志 eprintln
    let output_format = config.output_format.clone();
    let sink = |event: &HeadlessEvent| emit_event(event, &output_format);
    let tool_log = |line: &str| {
        if output_format != OutputFormat::Quiet {
            eprintln!("{}", line);
        }
    };

    let outcome = run_turn(
        &core,
        &mut state,
        &config.prompt,
        &core.cancellation,
        &sink,
        &tool_log,
    )
    .await;
    let duration_ms = start.elapsed().as_millis() as u64;

    let result = HeadlessResult {
        output: outcome.output.clone(),
        tokens_used: state.total_prompt_tokens + state.total_completion_tokens,
        prompt_tokens: state.total_prompt_tokens,
        completion_tokens: state.total_completion_tokens,
        iterations: state.iterations,
        success: outcome.success,
        duration_ms,
    };

    match config.output_format {
        // Text / Quiet 不再在此打印，统一由 main.rs 在拿到 HeadlessResult 后经
        // markdown 渲染器输出一次，避免与调用方重复打印并支持终端格式美化。
        OutputFormat::Text => {}
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        OutputFormat::JsonStream => {}
        OutputFormat::Quiet => {}
    }

    Ok(result)
}

/// 创建 Headless 模式的模型路由器
///
/// v1.0.483 修复：此前这里是 `SinoCodeConfig::create_router` 的过时复制品，
/// 存在两个已知缺陷：
/// 1) 密钥解析用 `std::env::var`，缺少 `env_var_current` 的 Windows 注册表兜底
///    （config.rs v1.0.442 已在 create_provider_from_entry 统一，但漏掉了这里，
///    症状：`setx` 后新开的进程读不到密钥，请求 401 "Token not provided"）；
/// 2) 与 create_router 相同的「默认提供商被首个注册者覆盖」bug，导致 -p 模式
///    无视配置的 default_provider，始终路由到 provider 列表第一项。
///
/// 现直接委托给 create_router，与交互模式（main.rs）保持同一实现，避免漂移。
fn create_headless_router(config: &SinoCodeConfig, model: &str) -> anyhow::Result<ModelRouter> {
    config
        .create_router(model, false)
        .map_err(anyhow::Error::msg)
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
