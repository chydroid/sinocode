// =============================================================================
// SinoCode CLI - Headless 模式
// =============================================================================
// 非交互式运行模式，用于 CI/CD 自动化场景。
// 支持三种权限模式：Suggest、AutoEdit、FullAuto。
// =============================================================================

use sinocode_core::config::SinoCodeConfig;
use sinocode_models::effort::EffortLevel as AgentEffortLevel;
use sinocode_models::router::ModelRouter;
use sinocode_models::types::ChatMessage;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
use std::sync::{Arc, RwLock};
use tracing::warn;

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

/// Agent 装配产物（引擎归一 B5：只保留 core 引擎需要的输入）
pub struct AgentCore {
    pub router: ModelRouter,
    pub executor: Arc<ToolExecutor>,
    /// 实际使用的模型名（用户指定或 provider 默认）
    pub model_name: String,
    /// effort 折算后的最大迭代数（交给 AgentLoopConfig.max_iterations）
    pub max_iterations: usize,
    pub permission_mode: PermissionMode,
    /// 取消令牌：rpc 的 abort 经它打断工具执行与迭代（推理 await 不可断，
    /// 取消在迭代/工具边界生效——M1 语义，见 §7.9）
    pub cancellation: tokio_util::sync::CancellationToken,
    // ── 引擎归一 B5：build_engine 的必填构造不变量 ──
    /// 绑定的默认/回退 provider（自 router 解析，供 AgentLoop 取能力位）
    pub provider: Arc<dyn sinocode_models::provider::ModelProvider>,
    /// 项目 HookManager（Gate deny/modify 在 headless/rpc 生效）
    pub hook_manager: Arc<tokio::sync::RwLock<sinocode_plugins::hooks::HookManager>>,
    /// 保留 PluginRuntime 引用，确保 hook 配置在会话期不被释放
    pub plugin_runtime: Arc<tokio::sync::RwLock<sinocode_plugins::PluginRuntime>>,
    /// 会话 ID（rpc 持久会话用；core 的 steering / 缓存键依赖它）
    pub session_id: String,
    /// Skills 元数据（与 GUI/REPL/TUI 同源：`skill_metadata_summary()`）。
    ///
    /// 此前 headless/RPC 不注入，模型在无人值守会话里看不到内置 `scheduled-tasks`
    /// 等 Skill，遇到「建个定时任务」只能自己编近似方案。装配点补上后与交互端一致。
    pub skills_metadata: Option<String>,
    /// 用户级定时任务表（与 REPL/TUI/GUI 共享同一份
    /// `~/.sinocode/scheduled_tasks.json`）。
    ///
    /// 本进程不负责 `tick`（headless/RPC 没有常驻宿主循环），但注入后模型
    /// 登记的任务会落到共享表，由当前持有触发宿主锁的 GUI/TUI/REPL 到点执行。
    pub scheduler: Option<sinocode_core::scheduler::SharedTaskScheduler>,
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
        // 引擎归一 B5：HookManager 是 build_engine 的必填项，从本会话的
        // PluginRuntime 取（与 GUI/REPL/TUI/Server 同一份加载入口）。
        let hook_manager = plugin_runtime.read().await.hook_manager().clone();

        let media_tool_config =
            sinocode_core::media_tools::MediaToolConfig::from_config(app_config);
        let executor = create_headless_executor(
            plan_mode,
            skip_approval,
            &working_dir,
            checkpoint_callback,
            plugin_runtime.clone(),
            app_config.agent.strict_tool_param_validation,
            &app_config.agent.default_shell,
            Some(&media_tool_config),
            &app_config.lsp,
        );

        // 与其他入口一致：一等扩展（SDK / WASM）工具接线
        let _ = plugin_runtime
            .read()
            .await
            .register_sdk_extension_tools(executor.registry());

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

        // 引擎归一 B5：工具表 / max_output_tokens / 输出截断 / 审查提示全部由
        // core `AgentLoop` 自行管理（visible_to_llm + PromptBuilder + 压缩管线），
        // 这里只保留 effort 对迭代上限的折算（与 GUI/REPL 的 max_iterations 同义）。
        let max_iterations = match config.effort {
            AgentEffortLevel::Fast => 10.min(config.max_iterations),
            AgentEffortLevel::Ultra => 100.max(config.max_iterations),
            _ => config.max_iterations,
        };

        // build_engine 需要一个绑定的 provider（router 内部另有自己的 map）。
        // 与 GUI main.rs / Server chat.rs 同口径：按 default_provider_name 取。
        let provider = router
            .get_provider(router.default_provider_name().unwrap_or(""))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("headless: 未配置可用的模型提供商"))?;

        // rpc 持久会话用进程级稳定 id；单轮 headless 也用它拿到稳定缓存键。
        let session_id = format!("headless-{}", std::process::id());

        // Skills 元数据：与 GUI `chat.rs` / REPL `setup.rs` / TUI `main.rs` 同一来源。
        // `plugin_runtime` 已在上方装配（含 `PluginRuntime::empty()` 回退，回退运行时
        // 也带内置 scheduled-tasks Skill，见 plugins/runtime.rs::insert_builtin_skill）。
        let skills_metadata = {
            let runtime = plugin_runtime.read().await;
            (!runtime.list_skill_metadata().is_empty()).then(|| runtime.skill_metadata_summary())
        };

        Ok(Self {
            router,
            executor,
            model_name: current_model,
            max_iterations,
            permission_mode: config.permission_mode.clone(),
            cancellation: tokio_util::sync::CancellationToken::new(),
            provider,
            hook_manager,
            plugin_runtime,
            session_id,
            skills_metadata,
            // 只做「登记端」：headless/RPC 无常驻 tick，到点执行仍归触发宿主。
            // home 不可用时 `load_user` 退回纯内存，不会让装配失败。
            scheduler: Some(Arc::new(std::sync::Mutex::new(
                sinocode_core::scheduler::TaskScheduler::load_user(),
            ))),
        })
    }
}

/// 跨轮会话状态（rpc 模式持久；headless 单轮即弃）
#[derive(Default, Clone)]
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

/// 跑一轮 prompt（引擎归一 B5：委托 core `build_engine` + `run_turn`）
///
/// 对外 6 参签名、`HeadlessEvent` wire 契约、`TurnState` 跨轮语义全部保持不变
/// （`main.rs` 的 `-p` 与 `rpc_mode.rs` 的持久会话都依赖它们）。变化只在内部：
/// 删掉手写的「推理 → 工具 → 续写」循环，改由 core 完整 FSM 执行，一次性拿到
/// hooks（Gate deny/modify）、ModelRouter failover、压缩管线与 @ 引用展开。
/// 事件经 `crate::headless_adapter::pump_events` 翻译成既有 `HeadlessEvent`。
pub async fn run_turn(
    core: &AgentCore,
    state: &mut TurnState,
    prompt: &str,
    cancel: &tokio_util::sync::CancellationToken,
    sink: &(dyn Fn(&HeadlessEvent) + Send + Sync),
    tool_log: &(dyn Fn(&str) + Send + Sync),
) -> TurnOutcome {
    run_turn_with_client_approval(core, state, prompt, cancel, sink, tool_log, None).await
}

/// 同 [`run_turn`]，但允许注入 opt-in 的客户端审批裁决器（#7，RPC 模式用）。
///
/// `client_approval = None` → 保持默认「无审批 UI 一律批准」；`Some(resolver)`
/// → 每个审批点把请求交给客户端裁决，超时/断连 fail-closed 拒绝。单发
/// `-p`（headless）没有双向回包通道，固定传 `None`。
#[allow(clippy::too_many_arguments)]
pub async fn run_turn_with_client_approval(
    core: &AgentCore,
    state: &mut TurnState,
    prompt: &str,
    cancel: &tokio_util::sync::CancellationToken,
    sink: &(dyn Fn(&HeadlessEvent) + Send + Sync),
    tool_log: &(dyn Fn(&str) + Send + Sync),
    client_approval: Option<crate::headless_adapter::ApprovalResolver>,
) -> TurnOutcome {
    let start = std::time::Instant::now();

    // ── 1. 装配 core 引擎（router + hook_manager 强制注入）──
    // Suggest 映射为 core plan_mode：不执行写操作，把 tool_calls 记成
    // PlannedStep 并回灌反馈。注意 core plan_mode 仍允许只读工具（read_file /
    // list_directory / web_fetch …），与旧手写循环「任何工具都不跑」不完全等价
    // ——这是引擎归一后刻意接受的语义变化，已登记在 §9.44 / CHANGELOG。
    // headless 无交互审批 UI：审批事件由 pump 统一批准（与旧手写循环「直接
    // 执行、不弹审批」一致）。`AgentLoopConfig.permission_mode` 在 core 里只
    // 做校验、运行时读的是 executor.context().permission_mode，故这里不设。
    let agent_config = sinocode_core::AgentLoopConfig {
        max_iterations: core.max_iterations.max(1),
        plan_mode: core.permission_mode == PermissionMode::Suggest,
        auto_approve_low_risk: true,
        ..Default::default()
    };

    // B5 全量复查：rpc 是持久会话，`core.executor` 跨轮复用。core 的
    // `AgentLoop::new` 从 executor.context 克隆 cancellation_token；一旦某轮
    // abort 取消了它，token 永久 cancelled，之后**每一轮**都会立即退出。
    // 与 GUI `chat.rs:335` 同款：每轮用共享状态但全新 token 的执行器。
    let turn_executor = Arc::new(core.executor.clone_shared_with_fresh_token());
    let spec = sinocode_core::EngineSpec::new(
        agent_config,
        core.provider.clone(),
        turn_executor,
        sinocode_core::fork_router(&core.router, Some(&core.model_name)),
        core.hook_manager.clone(),
    )
    .with_project_root(std::path::PathBuf::from(
        &core.executor.context().working_dir,
    ))
    .with_session_id(core.session_id.clone())
    .with_messages(state.messages.clone())
    .with_override_model(Some(core.model_name.clone()));
    // 与交互端同源：Skills 元数据 + 用户级任务表（headless/RPC 只登记、不 tick）。
    // 空串不注入：`add_skills_metadata("")` 会在系统提示里留一个空的 Skills 段。
    let spec = match core.skills_metadata.as_deref() {
        Some(metadata) if !metadata.trim().is_empty() => {
            spec.with_skills_metadata(metadata.to_string())
        }
        _ => spec,
    };
    let spec = match core.scheduler.as_ref() {
        Some(scheduler) => spec.with_scheduler(scheduler.clone()),
        None => spec,
    };

    // 保留 PluginRuntime 引用（hook 配置生命周期），避免被提前释放。
    let _runtime_guard = core.plugin_runtime.clone();
    let (mut agent, _mirror) = sinocode_core::build_engine(spec);

    let event_rx = agent.subscribe();
    let approval_tx = agent.approval_sender();
    let engine_cancel = agent.cancellation_token().clone();

    // ── 2. 取消桥接：rpc 的 abort（core.cancellation）→ 引擎取消令牌 ──
    // core 的 run_turn 在推理/工具/审批等待点检查自己的令牌；这里把外部令牌
    // 桥过去，task 在 run_turn 结束后 abort（不泄漏）。
    let outer_cancel = cancel.clone();
    let bridge_cancel = engine_cancel.clone();
    let bridge = tokio::spawn(async move {
        tokio::select! {
            _ = outer_cancel.cancelled() => bridge_cancel.cancel(),
        }
    });

    // ── 3. 主任务 + 事件泵并发（oneshot 界定终止，Done 之后还有尾事件）──
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let run_fut = async {
        let result = agent.run_turn(prompt.to_string()).await;
        let _ = done_tx.send(());
        result
    };
    let mut stats = crate::headless_adapter::TurnStats::default();
    let pump_fut = crate::headless_adapter::pump_events(
        event_rx.unwrap_or_else(|| tokio::sync::mpsc::channel(1).1),
        sink,
        tool_log,
        approval_tx,
        client_approval,
        done_rx,
        &mut stats,
    );
    let (result, ()) = futures::join!(run_fut, pump_fut);
    bridge.abort();

    // ── 4. 回灌权威历史（rpc 持久会话跨轮依赖它）──
    let mut final_output = String::new();
    let mut success = true;
    let mut aborted = false;
    match result {
        Ok((agent_out, messages)) => {
            // B5 全量复查：core 返回的 `messages` 是构建后的 prompt 历史，含
            // 系统层 + few-shot 示例 + 运行中注入的 system 提示。rpc 会话跨轮
            // 复用 `state.messages`，若原样回灌会不断累积虚假对话/系统层。
            // 只保留真实对话（与 Server/TUI 的 clean 口径一致）。
            state.messages = messages
                .into_iter()
                .filter(|m| m.role != "system" && m.name.as_deref() != Some("fewshot"))
                .collect();
            match agent_out {
                sinocode_core::agent::AgentOutput::Text(t) => final_output = t,
                sinocode_core::agent::AgentOutput::Error(e) => {
                    final_output = e;
                    success = false;
                }
                sinocode_core::agent::AgentOutput::ToolCalls(_) => {
                    // FSM 正常收尾不会返回未执行的 ToolCalls；保守处理。
                    success = false;
                }
                sinocode_core::agent::AgentOutput::ToolResult { .. } => {}
            }
        }
        Err(e) => {
            final_output = format!("推理失败: {}", e);
            success = false;
        }
    }
    if cancel.is_cancelled() {
        aborted = true;
        success = false;
        final_output = "已被中止".to_string();
    }
    if stats.saw_error {
        success = false;
        if final_output.is_empty() {
            final_output = "推理过程中发生错误".to_string();
        }
    }

    // token/迭代统计：core 的 SessionStats 是累计权威值（pump 已折算）。
    state.total_prompt_tokens = stats.prompt_tokens;
    state.total_completion_tokens = stats.completion_tokens;
    state.iterations = stats.iterations.max(1);

    let duration_ms = start.elapsed().as_millis() as u64;
    // 唯一的 Done（与旧手写循环一致，JsonStream/rpc 都靠它收尾）。
    sink(&HeadlessEvent::Done {
        output: final_output.clone(),
        tokens_used: stats.tokens_used,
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
#[allow(clippy::too_many_arguments)] // 与主入口/子代理工厂同参数面：模式、工作目录、插件、校验、shell、媒体缺一不可
fn create_headless_executor(
    plan_mode: bool,
    skip_approval: bool,
    working_dir: &str,
    checkpoint_callback: Option<Arc<dyn sinocode_tools::types::CheckpointCallback>>,
    plugin_runtime: Arc<tokio::sync::RwLock<sinocode_plugins::PluginRuntime>>,
    strict_param_validation: bool,
    default_shell: &str,
    media_config: Option<&sinocode_core::media_tools::MediaToolConfig>,
    lsp_config: &sinocode_tools::lsp::LspConfig,
) -> Arc<ToolExecutor> {
    let registry = Arc::new(ToolRegistry::default());
    if let Some(config) = media_config {
        if let Err(error) = sinocode_core::media_tools::register_media_tools(
            &registry,
            config.clone(),
            std::path::PathBuf::from(working_dir),
        ) {
            tracing::warn!("生图/视频工具注册失败: {}", error);
        }
    }
    let context = ToolContext {
        working_dir: working_dir.to_string(),
        plan_mode: Arc::new(RwLock::new(plan_mode)),
        skip_approval,
        permission_mode: Arc::new(RwLock::new("recommended".to_string())),
        // 本入口的权限模式是硬编码 recommended（见上方注释），阈值开关取同口径默认值
        auto_approve_low_risk: Arc::new(RwLock::new(true)),
        timeout_ms: 30_000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 120,
        command_idle_timeout_secs: Arc::new(RwLock::new(28_800)),
        default_shell: Arc::new(RwLock::new(sinocode_tools::types::ShellKind::from_config(
            default_shell,
        ))),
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
        // v1.0.437：路径白名单（用户逐条确认，默认空）
        path_allowlist: Default::default(),
        current_tool_name: Default::default(),
        tool_exec_inflight: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
        lsp: lsp_config.clone(),
    };
    let mut executor = ToolExecutor::new_with_policy(
        registry,
        context,
        if strict_param_validation {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Strict
        } else {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Lenient
        },
    );
    // 与交互模式（runtime.rs）同口径：script store 落盘到项目级文件。
    // 本函数也是 rpc 模式的执行器来源（`AgentCore::assemble`），故一处接线两处生效。
    executor.enable_script_store_persistence();
    executor.enable_job_persistence();
    Arc::new(executor)
}

/// 发射流式事件（用于 JsonStream 输出格式）
fn emit_event(event: &HeadlessEvent, output_format: &OutputFormat) {
    if output_format == &OutputFormat::JsonStream {
        if let Ok(jsonl) = event.to_jsonl() {
            // 下游管道（如 `| head -n1`）提前关闭时 println! 会 panic；JSONL
            // 流写失败只应安静结束，不应把整个进程打成 101。
            use std::io::Write as _;
            let _ = writeln!(std::io::stdout(), "{}", jsonl);
        }
    }
}

/// 截断字符串（字符级别，UTF-8 安全）
///
/// 引擎归一 B5 后生产路径改由 core 管工具输出整形；保留本纯函数给回归用例。
#[allow(dead_code)]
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

    /// 对外契约快照：字段增删改必须同步 `docs/json.md` 并显式修改本用例。
    /// 与 `test_headless_result_serialization`（只测包含字符串）不同，这里锁定
    /// 每个事件的**完整** JSON 形状，防止悄悄加字段破坏下游解析器。
    #[test]
    fn headless_event_jsonl_contract_snapshot() {
        use serde_json::json;

        let cases: Vec<(HeadlessEvent, serde_json::Value)> = vec![
            (
                HeadlessEvent::InferenceStart { iteration: 1 },
                json!({"type": "inference_start", "iteration": 1}),
            ),
            (
                HeadlessEvent::InferenceComplete {
                    iteration: 1,
                    content: "思考完毕".to_string(),
                    tool_call_count: 2,
                },
                json!({"type": "inference_complete", "iteration": 1, "content": "思考完毕", "tool_call_count": 2}),
            ),
            (
                HeadlessEvent::ToolCallStart {
                    iteration: 2,
                    tool: "read_file".to_string(),
                    arguments: "{\"path\":\"a.rs\"}".to_string(),
                },
                json!({"type": "tool_call_start", "iteration": 2, "tool": "read_file", "arguments": "{\"path\":\"a.rs\"}"}),
            ),
            (
                HeadlessEvent::ToolCallComplete {
                    iteration: 2,
                    tool: "read_file".to_string(),
                    success: true,
                    duration_ms: 12,
                    output: "fn main() {}".to_string(),
                },
                json!({"type": "tool_call_complete", "iteration": 2, "tool": "read_file", "success": true, "duration_ms": 12, "output": "fn main() {}"}),
            ),
            (
                HeadlessEvent::Done {
                    output: "完成".to_string(),
                    tokens_used: 42,
                    iterations: 3,
                    success: true,
                    duration_ms: 99,
                },
                json!({"type": "done", "output": "完成", "tokens_used": 42, "iterations": 3, "success": true, "duration_ms": 99}),
            ),
        ];

        for (event, expected) in cases {
            let line = event.to_jsonl().unwrap();
            assert!(!line.contains('\n'), "JSONL 必须单行: {line}");
            let actual: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(actual, expected, "事件形状变更需同步更新 docs/json.md");
        }
    }

    #[test]
    fn headless_result_json_contract_snapshot() {
        let result = HeadlessResult {
            output: "ok".to_string(),
            tokens_used: 15,
            prompt_tokens: 10,
            completion_tokens: 5,
            iterations: 1,
            success: true,
            duration_ms: 7,
        };
        let value = serde_json::to_value(&result).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "completion_tokens",
                "duration_ms",
                "iterations",
                "output",
                "prompt_tokens",
                "success",
                "tokens_used",
            ]
        );
        assert_eq!(value["tokens_used"], 15);
    }

    // =========================================================================
    // 停滞守卫 CLI 侧回归（headless / RPC / TUI 的引擎装配入口）
    // =========================================================================
    //
    // core 侧已有 `test_background_in_flight_does_not_exempt_non_waiting_repeat_calls`，
    // 但它直接构造 `AgentLoop`。CLI 三个前端走的是 `build_engine` + `run_turn`，
    // 本组用例证明那条真实装配路径上没有第二个旁路循环：修复前
    // `awaiting_background_work = has_pending_async_tools()` 恒真，后台任务
    // 在飞期间所有停滞守卫豁免，重复 `git status` 一路跑到 mock 队列耗尽。

    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU32, Ordering};

    use sinocode_core::agent::AgentOutput;
    use sinocode_models::error::ModelResult;
    use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use sinocode_models::types::{
        ChatMessage, ChatRequest, ChatResponse, Choice, FunctionCall, ToolCall, Usage,
    };
    use sinocode_plugins::hooks::HookManager;

    static CALL_N: AtomicU32 = AtomicU32::new(0);

    /// 顺序吐预设响应的假 provider（与 core `MockQueueProvider` 同形）：
    /// 第 1 轮派后台任务，之后原样重复同一组工具调用，末尾给一条文本收尾。
    struct QueueProvider {
        config: ProviderConfig,
        responses: std::sync::Mutex<VecDeque<ChatResponse>>,
    }

    impl QueueProvider {
        fn new(responses: Vec<ChatResponse>) -> Self {
            let mut config = ProviderConfig::openai("mock-key");
            config.available_models = vec!["mock-model".to_string()];
            Self {
                config,
                responses: std::sync::Mutex::new(responses.into()),
            }
        }

        fn tool_calls(name: &str, args: &str) -> ChatResponse {
            ChatResponse {
                capture: Default::default(),
                id: "mock-id".into(),
                model: "mock-model".into(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant_with_tools(
                        "",
                        vec![ToolCall {
                            id: format!("call_cli_{}", CALL_N.fetch_add(1, Ordering::Relaxed)),
                            call_type: "function".into(),
                            function: FunctionCall {
                                name: name.into(),
                                arguments: args.into(),
                            },
                        }],
                    ),
                    finish_reason: "tool_calls".into(),
                }],
                usage: Usage {
                    cache_fields_reported: true,
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    total_tokens: 2,
                    ..Default::default()
                },
                thinking: None,
            }
        }

        fn text(text: &str) -> ChatResponse {
            ChatResponse {
                capture: Default::default(),
                id: "mock-id".into(),
                model: "mock-model".into(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(text),
                    finish_reason: "stop".into(),
                }],
                usage: Usage {
                    cache_fields_reported: true,
                    prompt_tokens: 1,
                    completion_tokens: 1,
                    total_tokens: 2,
                    ..Default::default()
                },
                thinking: None,
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for QueueProvider {
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            let mut guard = self.responses.lock().unwrap();
            guard
                .pop_front()
                .ok_or_else(|| sinocode_models::error::ModelError::ApiError("无响应".into()))
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    /// CLI 前端装配路径下的主回归：后台任务在飞期间，重复的非等待类工具调用
    /// 仍必须触发无正文硬停。
    #[tokio::test]
    async fn cli_engine_wiring_does_not_exempt_repeat_calls_while_background_in_flight() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_string_lossy().to_string();

        // ── 1. CLI 装配口径（headless / RPC / TUI 共用 build_engine）──
        let mut executor = ToolExecutor::new(
            Arc::new(ToolRegistry::default()),
            ToolContext {
                working_dir: dir.clone(),
                skip_approval: true,
                permission_mode: Arc::new(RwLock::new("full".to_string())),
                ..Default::default()
            },
        );
        executor.set_doom_loop_threshold(99);
        let executor = Arc::new(executor);

        // ── 2. 响应序列：第 1 轮派一条 300s 长命令但只给 1s 前台超时 ——
        // run_command 达到 timeout_ms 后把进程**移交后台**（不终止），
        // maybe_spawn_background_watch 据此注册看护异步任务 → async_tools
        // 全程非空，问题会话同形态。之后原样重复同一组只读命令，末尾给收尾文本。
        // 跨平台等价的长命命令：Windows 的 ping 用 -n 计次，Unix 用 -c。
        // 两者都约 300 秒、1 秒一次、静默常驻，1s 前台超时后同样走
        // register_converted_to_background → maybe_spawn_background_watch。
        #[cfg(windows)]
        const LONG_RUNNING_CMD: &str = "ping -n 301 127.0.0.1";
        #[cfg(not(windows))]
        const LONG_RUNNING_CMD: &str = "ping -c 301 127.0.0.1";

        let mut responses = Vec::new();
        responses.push(QueueProvider::tool_calls(
            "run_command",
            &serde_json::json!({
                "command": LONG_RUNNING_CMD,
                "timeout_ms": 1000,
                "cwd": dir
            })
            .to_string(),
        ));
        let args = serde_json::json!({
            "command": "git status --short; git log --oneline -1",
            "cwd": dir
        })
        .to_string();
        for _ in 0..13 {
            responses.push(QueueProvider::tool_calls("run_command", &args));
        }
        responses.push(QueueProvider::text("完成"));

        let provider = Arc::new(QueueProvider::new(responses));
        let mut router = ModelRouter::new();
        router.add_provider("mock", provider.clone(), None);
        router.set_user_override(Some("mock-model".to_string()));

        let config = sinocode_core::AgentLoopConfig {
            max_iterations: 40,
            max_low_output_iterations: 0,
            max_consecutive_no_content_iterations: 3,
            auto_approve_low_risk: true,
            ..Default::default()
        };
        let spec = sinocode_core::EngineSpec::new(
            config,
            provider,
            executor.clone(),
            router,
            Arc::new(tokio::sync::RwLock::new(HookManager::new())),
        );
        let (mut agent, _) = sinocode_core::build_engine(spec);

        // ── 3. 跑一轮（与 headless::run_turn / TUI engine_adapter 同一入口）──
        // 同时保留消息历史：旧实现会把 13 轮重复调用全部跑完（assistant 工具调用
        // 消息数 = 14），修复后应在阈值附近硬停。
        let (output, messages) = agent
            .run_turn("复查双语 README".to_string())
            .await
            .expect("run_turn 不应返回 Err");

        match &output {
            AgentOutput::Error(msg) => assert!(
                msg.contains("未输出实际内容"),
                "后台在飞期间重复非等待调用必须触发无正文硬停，实际: {msg}"
            ),
            other => panic!("预期守卫硬停错误，实际: {other:?}"),
        }

        // ── 4. 佐证「在飞」真实发生：首轮命令达到前台超时后必须已被移交后台
        // （否则本用例没咬住回归点，第 3 步只是普通无正文硬停的假通过）──
        let bg = executor.list_background_processes().await;
        assert!(
            !bg.is_empty(),
            "首轮长命令应已移交后台注册（生产路径 maybe_spawn_background_watch）"
        );
        for info in bg {
            let _ = executor.kill_background_process(info.id).await;
        }

        // ── 5. 硬停应在守卫阈值附近触发（旧实现会跑满 mock 队列：
        // assistant 工具调用消息 = 14，修复后 <= 8）──
        let assistant_tool_rounds = messages.iter().filter(|m| m.role == "assistant").count();
        assert!(
            assistant_tool_rounds <= 8,
            "硬停应在阈值附近触发，实际 assistant 工具调用轮数 {assistant_tool_rounds}"
        );
    }
}
