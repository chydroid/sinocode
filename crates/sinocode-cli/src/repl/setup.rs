// =============================================================================
// SinoCode CLI - REPL 初始化与 MCP 装配
// =============================================================================

use super::*;

/// 读取 MCP 配置文件：先读字节，再按多编码解码（UTF-8 / GBK / Big5 / Shift_JIS…）。
///
/// 配置里写中文备注后，中文 Windows 编辑器常把文件存成 GBK。直接 `read_to_string`
/// 会整份失败，而各调用点普遍把「读失败」当作「文件不存在」，于是用户配好的 MCP
/// 服务器被静默丢弃、且没有任何提示。这里统一走 `decode_output`，与 `read_file`
/// 工具的解码口径保持一致。
pub(crate) fn read_config_text(path: &std::path::Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(sinocode_tools::decode_output(&bytes))
}

impl ReplSession {
    /// 创建新的 REPL 会话
    ///
    /// 尝试从路由器的默认提供商创建 AgentLoop。
    /// 如果创建成功，process_user_message 将通过 AgentLoop 执行；
    /// 如果创建失败，降级为简化循环。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        router: ModelRouter,
        executor: Arc<ToolExecutor>,
        current_model: String,
        plan_mode: bool,
        project_dir: PathBuf,
        max_iterations: usize,
        plugin_runtime: Arc<RwLock<PluginRuntime>>,
        verbose: bool,
        context_window: usize,
        agent_cfg: AgentLoopConfig,
        sandbox_guard: Option<Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>>>,
    ) -> Self {
        // 从工具注册表导出工具定义
        let mut tools = executor
            .registry()
            .all()
            .iter()
            .map(tool_to_definition)
            .collect::<Vec<_>>();

        // 获取权限规则共享句柄（与 executor 共享，/permissions 命令可运行时修改）
        let permission_rules = executor.permission_rules_handle();

        // Claude Code 兼容环境变量
        // CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC：禁用网络类工具
        if std::env::var("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC").is_ok() {
            tools.retain(|t| !matches!(t.function.name.as_str(), "web_search" | "web_fetch"));
        }
        // MAX_THINKING_TOKENS：设置扩展思考预算上限
        let mut extended_thinking = ExtendedThinkingConfig::default();
        if let Ok(val) = std::env::var("MAX_THINKING_TOKENS") {
            if let Ok(tokens) = val.parse::<u32>() {
                extended_thinking.budget_tokens = Some(tokens);
                extended_thinking.enabled = true;
            }
        }

        // 上下文快照共享槽（CLI 补齐 GUI 同款接线，R-FIX-2026-10-26）
        // 引擎在压缩后 / 返回前写入此槽；会话保存时据此落盘，--resume 时据此恢复。
        let context_snapshot = Arc::new(RwLock::new(None));

        // 定时任务调度器：/schedule、/loop 与模型 schedule_* 工具共享同一实例，
        // 模型登记的任务才能被 REPL 空闲泵到点执行。
        //
        // 用户级持久化（`~/.sinocode/scheduled_tasks.json`）：REPL/TUI/GUI 与
        // 模型 schedule_* 工具共享同一份任务表，跨进程、跨重启存活（对标 DSH
        // Host-owned tasks）；home 不可用时退回纯内存模式，启动不 fail。
        let scheduler = Arc::new(std::sync::Mutex::new(TaskScheduler::load_user()));

        // 尝试从路由器的默认提供商创建 AgentLoop（引擎归一 B2：注入 hooks）
        let hook_manager = plugin_runtime
            .try_read()
            .map(|rt| rt.hook_manager().clone())
            .unwrap_or_else(|_| Arc::new(RwLock::new(sinocode_plugins::hooks::HookManager::new())));
        let mut agent_loop = match Self::try_create_agent_loop_with_reason(
            &router,
            &executor,
            &agent_cfg,
            plan_mode,
            max_iterations,
            context_window,
            hook_manager,
        ) {
            Ok(al) => Some(al),
            Err(reason) => {
                println!("[AgentLoop] 核心引擎创建失败，将使用简化循环");
                println!("[AgentLoop] 原因: {}", reason);
                println!(
                    "[AgentLoop] 提示: 请通过 /config 配置模型提供商和 API 密钥以启用完整功能"
                );
                None
            }
        };

        // 安装快照槽：引擎在关键节点（压缩后、返回前）把上下文快照写入共享槽，
        // 退出保存时据此落盘，--resume 时据此恢复压缩历史。
        if let Some(ref mut agent) = agent_loop {
            agent.set_context_snapshot_store(context_snapshot.clone());
        }

        // 定时任务接线：模型工具与宿主空闲泵共享同一个调度器实例。
        if let Some(ref mut agent) = agent_loop {
            agent.set_scheduler(scheduler.clone());
        }

        // 沙箱守卫接线：与 GUI 同一份语义（网络访问/严格模式/危险命令硬检）。
        // 初始创建在这里挂，/model /style 等触发的重建在 controls.rs 回灌——
        // 两条路都不挂的话，重建一次沙箱就静默失效。
        if let Some(ref mut agent) = agent_loop {
            if let Some(ref g) = sandbox_guard {
                agent.set_sandbox_guard(g.clone());
            }
        }

        // 注入 Skills 元数据到系统提示（让模型知道有哪些可用 Skill，以及**怎么用**）
        // v1.0.450：改用规范的 skill_metadata_summary()，它带「用 read_file 读取
        // skill://<技能名>」的加载说明；此前裸列表漏了这一步，Skill 从不被加载使用。
        if let Some(ref mut agent) = agent_loop {
            if let Ok(runtime) = plugin_runtime.try_read() {
                if !runtime.list_skill_metadata().is_empty() {
                    agent.set_skills_metadata(runtime.skill_metadata_summary());
                }
            }
        }

        // v1.0.405：AgentLoop 创建成功（provider 可用）时接线子代理——
        // ① 按需注册 run_subagents_parallel（幂等）；② 创建 SubagentManager
        // 并注入 AgentLoop，使 task / run_subagents_parallel 被拦截后真正执行。
        // 注册表层为 executor 共享，后续重建的 AgentLoop 与批量任务同样可见。
        let subagent_manager = match agent_loop.as_mut() {
            Some(agent) => {
                let mgr = Self::create_subagent_manager(
                    &router,
                    &executor,
                    Some(agent.agent_effort_level().clone()),
                );
                if let Some(ref m) = mgr {
                    agent.set_subagent_manager(m.clone());
                }
                mgr
            }
            None => None,
        };

        // 从 AgentLoop 获取审批 channel 的发送端
        let approval_tx = agent_loop.as_mut().and_then(|al| al.approval_sender());

        if agent_loop.is_some() {
            println!("[AgentLoop] 核心引擎已激活，将使用完整状态机执行");
        }

        // 从 DreamingEngine 加载相关记忆，注入到系统提示词
        let mut initial_messages: Vec<ChatMessage> = Vec::new();
        let mut dreaming = DreamingEngine::new(DreamingConfig::default(), &project_dir);
        let memories = dreaming.get_relevant_memories("", 5);
        if !memories.is_empty() {
            let memory_text = memories
                .iter()
                .map(|m| format!("- {}", m.content))
                .collect::<Vec<_>>()
                .join("\n");
            let memory_prompt = format!(
                "以下是之前会话中提取的重要记忆，请参考这些信息来更好地辅助用户:\n{}",
                memory_text
            );
            initial_messages.push(ChatMessage::system(&memory_prompt));
            println!("[Dreaming] 已加载 {} 条相关记忆", memories.len());
        }

        // 记忆必须注入 AgentLoop 内部历史：process_user_message 直接跑
        // run_single() 并在结束后用 agent_loop.messages() 覆盖宿主镜像，
        // 只放进 ReplSession.messages 的话，首轮请求根本看不到记忆，
        // 日志却会误报“已加载”。
        if let Some(al) = agent_loop.as_mut() {
            if !initial_messages.is_empty() {
                al.set_messages(initial_messages.clone());
            }
        }

        // 加载自定义斜杠命令（从 .sinocode/commands/*.md 和 .claude/commands/*.md）
        let custom_commands = sinocode_plugins::load_all_custom_commands(&project_dir);
        // 自定义命令与内置名/别名冲突时，parse 层会把名字先认成内置变体，
        // 自定义文件永远执行不到（静默失效）。加载时打警告而非默默放过。
        for cmd in &custom_commands {
            if let Some((builtin, _)) =
                sinocode_core::slash_commands::SlashCommand::parse(&format!("/{}", cmd.name))
            {
                if !matches!(
                    builtin,
                    sinocode_core::slash_commands::SlashCommand::Custom(_)
                ) {
                    eprintln!(
                        "⚠️  自定义命令 /{} 与内置命令冲突（同名/别名），将被内置命令遮蔽。\
                         请换一个名字。",
                        cmd.name
                    );
                }
            }
        }
        if !custom_commands.is_empty() {
            println!("[Commands] 已加载 {} 个自定义命令", custom_commands.len());
        }

        // 加载自定义 Agent（从 .sinocode/agents/*.md 和 .claude/agents/*.md）
        let custom_agents = sinocode_plugins::load_all_custom_agents(&project_dir);
        if !custom_agents.is_empty() {
            println!("[Agents] 已加载 {} 个自定义 Agent", custom_agents.len());
        }

        Self {
            messages: initial_messages,
            router,
            executor,
            tools,
            current_model,
            plan_mode,
            planned_steps: Vec::new(),
            total_prompt_tokens: 0,
            total_completion_tokens: 0,
            total_cache_read_tokens: 0,
            max_tool_iterations: max_iterations,
            extended_thinking,
            scheduler: scheduler.clone(),
            // 触发宿主锁由 `handle_interactive` 在真正进入交互时装配；
            // 构造期不抢锁（测试与一次性命令不该持有跨进程锁）。
            trigger_host: None,
            output_style: OutputStyle::Default,
            agent_effort_level: AgentEffortLevel::default(),
            agent_loop,
            subagent_manager,
            approval_tx,
            project_dir,
            lazy_user_mcp: None,
            agent_running: Arc::new(AtomicBool::new(false)),
            agent_cancel_token: Arc::new(std::sync::Mutex::new(None)),
            custom_commands,
            custom_agents,
            plugin_runtime,
            session_id: None,
            session_title: None,
            context_snapshot,
            task_event_host: None,
            permission_rules,
            sandbox_guard,
            auto_approve: false,
            no_save: false,
            ambient_cfg: sinocode_core::config::AmbientSettings::default(),
            context_window,
            agent_cfg,
            agent_task_mode: sinocode_core::agent_mode::AgentMode::Build,
            verbose,
        }
    }

    /// 尝试创建 AgentLoop 并返回失败原因（用于诊断降级根因）
    ///
    /// R-FIX-2026-10-12（CLI 补齐）：以 `config.agent`（完整 AgentLoopConfig，
    /// 与 GUI 设置页同一份 TOML）为基底，仅覆盖 CLI 运行时决定的字段。
    /// 此前硬编码 `auto_approve_low_risk: true` 且 `..Default()` 兜底，导致
    /// `permission_mode`、审批开关、推理/会话/流式超时、压缩阈值、输出风格、
    /// 逐工具权限、信任工具、自动化开关、cost/token 上限等 20+ 配置项
    /// 「config set 写得进、CLI 运行时不生效」（与 GUI 行为不一致）。
    pub(crate) fn try_create_agent_loop_with_reason(
        router: &ModelRouter,
        executor: &Arc<ToolExecutor>,
        agent_cfg: &AgentLoopConfig,
        plan_mode: bool,
        max_iterations: usize,
        context_window: usize,
        hook_manager: Arc<RwLock<sinocode_plugins::hooks::HookManager>>,
    ) -> Result<AgentLoop, String> {
        // 优先绑定用户覆盖模型对应的提供商（如 /model 切换到的提供商），
        // 避免 AgentLoop 始终绑定固定默认提供商导致切模型后请求仍打到旧提供商
        let provider_name = router
            .resolve_agent_provider_name()
            .ok_or_else(|| "未配置默认模型提供商".to_string())?;
        let provider = router
            .get_provider(&provider_name)
            .ok_or_else(|| format!("提供商 '{}' 的 API 密钥未配置或无效", provider_name))?
            .clone();

        let mut config = agent_cfg.clone();
        config.max_iterations = max_iterations;
        config.plan_mode = plan_mode;
        // v1.0.412：子代理预算 = 设置中上下文窗口的 90%
        config.context_window_override = Some(context_window);

        // 引擎归一 B2：走 core 唯一装配口，强制注入 router + hook_manager。
        // 此前这里只 `AgentLoop::new`，REPL 因此既无 Gate deny/modify 也无
        // ModelRouter failover（报告 §9.38 口径纠正记录的正是这处）。
        let spec = sinocode_core::EngineSpec::new(
            config,
            provider,
            executor.clone(),
            sinocode_core::fork_router(router, None),
            hook_manager,
        );
        let (agent, _mirror) = sinocode_core::build_engine(spec);
        Ok(agent)
    }

    /// v1.0.405：创建子代理管理器并按需注册 run_subagents_parallel。
    ///
    /// 必须在 provider 可用时调用：未接线时 tools crate 内只有
    /// 「子代理管理器未初始化」的失败存根，注册即必败，故 provider
    /// 不可用时返回 None 且不注册，模型不会收到必败工具 schema。
    pub(crate) fn create_subagent_manager(
        router: &ModelRouter,
        executor: &Arc<ToolExecutor>,
        effort: Option<sinocode_models::effort::EffortLevel>,
    ) -> Option<Arc<SubagentManager>> {
        let provider_name = router.resolve_agent_provider_name()?;
        let provider = router.get_provider(&provider_name)?.clone();
        if let Err(e) = executor.registry().register_subagent_tools() {
            tracing::warn!("子代理工具注册失败: {}", e);
        }
        let manager = SubagentManager::with_router(
            provider,
            executor.clone(),
            sinocode_core::fork_router(router, None),
        );

        // v1.0.425：创建时即按 effort 解析并发度，而不是等用户切档位才生效
        if let Some(level) = effort {
            // EffortLevel 不实现 Copy：解析与日志各用一次，故先 clone 给解析函数
            let resolved = sinocode_core::subagent::resolve_parallel_concurrency(
                level.clone(),
                Some(sinocode_core::perf::current_tier()),
            );
            manager.set_max_concurrent(resolved);
            tracing::info!("子代理并发度（按努力档位 {:?}）: {}", level, resolved);
        }

        // v1.0.425 P2：批内进度回调。并行批次可能跑数分钟，此前全程零反馈，
        // 用户无法区分"在跑"与"卡死"，也无法知道哪个区域已完成。
        // 这里逐个子代理完成即打印一行，让等待变成可感知的进度。
        manager.set_progress_callback(Some(Arc::new(|ev| {
            let mark = if ev.success { "✓" } else { "✗" };
            tracing::info!(
                "[并行子代理] {}/{} {} {} 完成（{} 轮/ {}ms，完整结论可用 read_tool_result 按 tool_call_id={} 取回）",
                ev.completed,
                ev.total,
                ev.name,
                mark,
                ev.result.iterations,
                ev.duration_ms,
                ev.result.id
            );
        })));

        // v1.0.425 P5：**逐轮**进度回调。只在完成时打一行，长任务中间仍是空白；
        // 这里每个子代理每轮工具调用都上报一次「正在读哪个文件/第几轮/已耗多少 token」，
        // 让几分钟的等待变成可读的流水。
        manager.set_step_callback(Some(Arc::new(|ev| {
            tracing::debug!(
                "[子代理进度] {} 第 {}/{} 轮 · {} → {}（已耗 {} token，本批已完成 {} 个）",
                ev.name,
                ev.iteration,
                ev.max_iterations,
                ev.tool,
                ev.target,
                ev.tokens_used,
                ev.completed_before
            );
        })));

        Some(Arc::new(manager))
    }

    /// 加载 MCP 服务器配置并启动客户端
    ///
    /// 按优先级搜索以下路径：
    /// 1. `{project_dir}/.mcp.json`（Claude Code 标准格式）
    /// 2. `{project_dir}/.sinocode/mcp.json`（SinoCode 格式）
    ///
    /// 两种格式均使用 `mcpServers`（camelCase）字段名，与 Claude Code 兼容。
    pub(crate) async fn load_mcp_clients(&mut self) {
        // 优先尝试 Claude Code 标准路径 .mcp.json
        let claude_path = self.project_dir.join(".mcp.json");
        let sinocode_path = self.project_dir.join(".sinocode").join("mcp.json");
        let config_path = if claude_path.exists() {
            claude_path
        } else if sinocode_path.exists() {
            sinocode_path
        } else {
            return;
        };

        let content = match read_config_text(&config_path) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("读取 MCP 配置文件失败: {}", e);
                return;
            }
        };

        let config: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("解析 MCP 配置文件失败: {}", e);
                return;
            }
        };

        let mut clients = Vec::new();

        // 支持 mcpServers (camelCase, Claude Code 标准) 和 mcp_servers (snake_case, 向后兼容)
        let servers = config
            .get("mcpServers")
            .or_else(|| config.get("mcp_servers"))
            .and_then(|v| v.as_object());

        if let Some(servers) = servers {
            for (name, server_config) in servers {
                // auto_connect=false 的服务器跳过：不拉子进程、工具不进提示词，
                // 需要时改为 true 或删除该字段（缺省即自动连接）。
                if server_config.get("auto_connect").and_then(|v| v.as_bool()) == Some(false) {
                    tracing::info!("MCP 服务器 '{}' 已停用（auto_connect=false），跳过", name);
                    continue;
                }
                match Self::create_mcp_client(name, server_config).await {
                    Some(client) => clients.push(client),
                    None => {
                        tracing::warn!("MCP 服务器 '{}' 启动失败，已跳过", name);
                    }
                }
            }
        }

        if !clients.is_empty() {
            let client_count = clients.len();
            if let Some(ref mut al) = self.agent_loop {
                al.set_mcp_clients(clients).await;
                // 安全提示：MCP 服务器会作为子进程运行，可能执行任意代码。
                // 所有 MCP 工具默认标记为 High 风险，需要用户审批才能执行。
                println!(
                    "[MCP] 已启动 {} 个 MCP 服务器（安全提示：MCP 工具需用户审批后执行）",
                    client_count
                );
            } else {
                tracing::warn!("AgentLoop 未创建，MCP 客户端无法设置");
            }
        }
    }

    /// 根据配置创建单个 MCP 客户端
    pub(crate) async fn create_mcp_client(
        name: &str,
        config: &serde_json::Value,
    ) -> Option<McpClient> {
        // 优先使用 transport 配置（支持 stdio 和 http）
        let client = if let Some(transport) = config.get("transport") {
            let transport_config: McpTransportConfig = serde_json::from_value(transport.clone())
                .map_err(|e| {
                    tracing::warn!("MCP 服务器 '{}' transport 配置解析失败: {}", name, e);
                    e
                })
                .ok()?;
            McpClient::from_transport_config(&transport_config).ok()?
        } else {
            // 向后兼容：使用 command/args/env 格式
            let command = config.get("command").and_then(|v| v.as_str())?;
            let args: Vec<String> = config
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let env: std::collections::HashMap<String, String> = config
                .get("env")
                .and_then(|v| v.as_object())
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();

            let auto_connect = config
                .get("auto_connect")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let server_config = McpServerConfig {
                name: name.to_string(),
                command: command.to_string(),
                args,
                env,
                auto_connect,
            };
            McpClient::new(server_config)
        };

        // 启动并初始化客户端（30 秒超时边界）
        let mut client = client;
        // 设置服务器名称（用于 MCP 工具名前缀）
        client.set_server_name(name.to_string());
        let start_timeout = std::time::Duration::from_secs(30);
        match tokio::time::timeout(start_timeout, client.start()).await {
            Ok(Ok(())) => {
                tracing::info!("MCP 服务器 '{}' 已启动", name);
                Some(client)
            }
            Ok(Err(e)) => {
                tracing::warn!("MCP 服务器 '{}' 启动失败: {}", name, e);
                let _ = client.stop().await;
                None
            }
            Err(_) => {
                tracing::warn!("MCP 服务器 '{}' 启动超时（30秒），跳过", name);
                let _ = client.stop().await;
                None
            }
        }
    }

    /// 加载用户级 MCP 配置（v1.0.467：CLI 补齐 GUI 已有的用户 MCP 能力）
    ///
    /// 读 `%APPDATA%\sinocode\mcp_servers.json`（与 GUI 设置页同一份文件，
    /// schema 一致），挂 LazyUserMcpHub，按需冷启动 + schema 缓存暴露。
    /// GUI 配的 Tavily/Playwright 在 CLI 也能直接调用。
    /// 与 `load_plugin_mcp` 共享同一个 `SharedMcpClients`（executor 级）。
    /// 文件不存在 / 空对象 → 跳过（不报错）。
    ///
    /// 在 `load_mcp_clients` / `load_plugin_mcp` 之后调用。
    pub(crate) async fn load_user_mcp(&mut self) {
        let path = match dirs::config_dir() {
            Some(d) => d.join("sinocode").join("mcp_servers.json"),
            None => return,
        };
        let content = match read_config_text(&path) {
            Ok(c) => c,
            Err(_) => return, // 文件不存在：用户未配置
        };
        let v: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("用户级 MCP 配置解析失败（{}）: {}", path.display(), e);
                return;
            }
        };

        let servers = match v.get("servers").cloned() {
            Some(s) => s,
            None => return,
        };

        // 解析服务器列表 → Vec<McpServerConfig>（set_configs 需要的形状）
        let mut configs: Vec<sinocode_tools::McpServerConfig> = Vec::new();
        if let Some(arr) = servers.as_array() {
            for item in arr {
                let raw_name = item
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                if raw_name.is_empty() {
                    continue;
                }
                let auto_connect = item
                    .get("auto_connect")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false);
                // command/args/env 三件套
                let command = item
                    .get("command")
                    .and_then(|c| c.as_str())
                    .unwrap_or("")
                    .to_string();
                let args: Vec<String> = item
                    .get("args")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| s.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let env: std::collections::HashMap<String, String> = item
                    .get("env")
                    .and_then(|e| e.as_object())
                    .map(|obj| {
                        obj.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                            .collect()
                    })
                    .unwrap_or_default();
                configs.push(sinocode_tools::McpServerConfig {
                    name: raw_name,
                    command,
                    args,
                    env,
                    auto_connect,
                });
            }
        }
        if configs.is_empty() {
            return;
        }

        // 取得（或创建）executor 与 agent 共享的客户端列表（与 load_plugin_mcp 同范式）
        let shared: sinocode_tools::mcp::SharedMcpClients = {
            let handle = self.executor.mcp_clients_handle();
            let existing = handle
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .cloned();
            match existing {
                Some(c) => c,
                None => {
                    let c: sinocode_tools::mcp::SharedMcpClients =
                        Arc::new(tokio::sync::Mutex::new(Vec::new()));
                    self.executor.set_mcp_clients(c.clone());
                    c
                }
            }
        };

        // 取 executor 共享的 ToolRegistry（set_configs 需要 &ToolRegistry）
        let registry: std::sync::Arc<sinocode_tools::ToolRegistry> =
            self.executor.registry().clone();

        // 建中枢（空闲 10 分钟后自动回收子进程）
        let hub =
            sinocode_tools::lazy_user_mcp::LazyUserMcpHub::new(std::time::Duration::from_secs(600));
        hub.set_configs(configs.clone(), &registry, &shared).await;
        self.lazy_user_mcp = Some(hub.clone());

        // 关键接线：把 hub 注入 executor，execute_mcp_tool 命中 mcp__{name}__ 前缀
        // 时经 executor.lazy_user_mcp_hub() → ensure_active 冷启动（差距 4 生效点）。
        // AgentLoop 经 executor 读同一份 hub（agent/ self.executor.lazy_user_mcp_hub()），
        // 无需额外注入 AgentLoop。
        self.executor.set_lazy_user_mcp_hub(hub);

        tracing::info!(
            "已加载 {} 个用户级 MCP 服务器（LazyUserMcpHub，按需冷启动）",
            configs.len()
        );
    }

    /// 读取用户在 `.mcp.json` / `.sinocode/mcp.json` 中声明的 MCP 服务器名
    ///
    /// 包含 auto_connect=false 的条目：这些名字属于用户配置，插件包声明
    /// 同名服务器时用户配置优先（不自动连接、不进按需表）。
    pub(crate) fn user_mcp_server_names(&self) -> std::collections::HashSet<String> {
        let mut names = std::collections::HashSet::new();
        for path in [
            self.project_dir.join(".mcp.json"),
            self.project_dir.join(".sinocode").join("mcp.json"),
        ] {
            let Ok(content) = read_config_text(&path) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) else {
                continue;
            };
            if let Some(obj) = v
                .get("mcpServers")
                .or_else(|| v.get("mcp_servers"))
                .and_then(|x| x.as_object())
            {
                names.extend(obj.keys().cloned());
            }
        }
        names
    }

    /// 加载已安装插件包声明的 MCP 服务器
    ///
    /// - 非按需：宿主自动连接（trusted，允许 127.0.0.1），用户同名优先；
    /// - 按需：生成懒连接表注入会话级 OnDemandMcpHub，技能加载时才连接。
    ///
    /// 在 `load_mcp_clients` 之后调用，与其共享同一个 SharedMcpClients。
    pub(crate) async fn load_plugin_mcp(&mut self) {
        // 取得（或创建）executor 与 agent 共享的客户端列表
        let shared: sinocode_tools::mcp::SharedMcpClients = {
            let handle = self.executor.mcp_clients_handle();
            let existing = handle
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .cloned();
            match existing {
                Some(c) => c,
                None => {
                    let c: sinocode_tools::mcp::SharedMcpClients =
                        Arc::new(tokio::sync::Mutex::new(Vec::new()));
                    self.executor.set_mcp_clients(c.clone());
                    c
                }
            }
        };

        let user_names = self.user_mcp_server_names();
        let table = sinocode_core::on_demand_mcp::reconcile_plugin_transports(
            &self.project_dir,
            &user_names,
            self.executor.registry(),
            &shared,
        )
        .await;

        let Some(al) = self.agent_loop.as_mut() else {
            tracing::warn!("AgentLoop 未创建，插件 MCP 无法注入");
            return;
        };

        if !table.is_empty() {
            let hub = sinocode_core::on_demand_mcp::OnDemandMcpHub::new();
            hub.set_table(table).await;
            al.set_on_demand_hub(hub);
        }

        // 重新挂载共享列表，刷新 AgentLoop 的工具定义（含新连接的插件 MCP）
        al.set_mcp_clients_shared(shared).await;
    }
}

/// TUI 专用 MCP 装配：项目级 + 用户级。
///
/// TUI 走独立循环，`main` 在 REPL 的 MCP 装配之前就 return 了，此前项目级/用户级
/// MCP 都不会连接（`/mcp` 只读配置文件、统计数量）。这里直接对 TUI 的 executor
/// 做与 REPL 同源的事：
/// - 项目级：读 `.mcp.json` / `.sinocode/mcp.json`，启动客户端并注册工具；
/// - 用户级：复用 `LazyUserMcpHub`（GUI 设置页写入的 mcp_servers.json，按需冷启动）。
///   插件级按需 MCP 依赖 AgentLoop 的 OnDemandMcpHub，TUI 暂不支持。
pub(crate) async fn load_tui_mcp(executor: &Arc<ToolExecutor>, project_dir: &Path) {
    load_project_mcp_into(executor, project_dir).await;
    let _ = load_user_mcp_into(executor).await;
}

/// 项目级 MCP：启动客户端、共享给 executor，并把工具注册进 registry。
///
/// 必须用「活跃」注册（`register_mcp_tools`，而非 deferred）：TUI 的工具清单
/// 在 `App::new` 时从 `registry().all()` 快照导出，deferred 工具不在其中。
async fn load_project_mcp_into(executor: &Arc<ToolExecutor>, project_dir: &Path) {
    let claude_path = project_dir.join(".mcp.json");
    let sinocode_path = project_dir.join(".sinocode").join("mcp.json");
    let config_path = if claude_path.exists() {
        claude_path
    } else if sinocode_path.exists() {
        sinocode_path
    } else {
        return;
    };
    let content = match read_config_text(&config_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("读取 MCP 配置文件失败: {}", e);
            return;
        }
    };
    let config: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("解析 MCP 配置文件失败: {}", e);
            return;
        }
    };
    let Some(servers) = config
        .get("mcpServers")
        .or_else(|| config.get("mcp_servers"))
        .and_then(|v| v.as_object())
    else {
        return;
    };

    let mut clients = Vec::new();
    for (name, server_config) in servers {
        if server_config.get("auto_connect").and_then(|v| v.as_bool()) == Some(false) {
            tracing::info!("MCP 服务器 '{}' 已停用（auto_connect=false），跳过", name);
            continue;
        }
        match ReplSession::create_mcp_client(name, server_config).await {
            Some(client) => clients.push(client),
            None => tracing::warn!("MCP 服务器 '{}' 启动失败，已跳过", name),
        }
    }
    if clients.is_empty() {
        return;
    }
    let client_count = clients.len();

    let shared: sinocode_tools::mcp::SharedMcpClients = Arc::new(tokio::sync::Mutex::new(
        clients
            .into_iter()
            .map(|c| Arc::new(tokio::sync::Mutex::new(c)))
            .collect(),
    ));
    executor.set_mcp_clients(shared.clone());

    let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
        let guard = shared.lock().await;
        guard.iter().cloned().collect()
    };
    for client_arc in client_arcs {
        let mut client = client_arc.lock().await;
        let server_name = client.server_name().to_string();
        if !client.is_healthy() {
            continue;
        }
        let listed =
            tokio::time::timeout(std::time::Duration::from_secs(30), client.list_tools()).await;
        match listed {
            Ok(Ok(tools)) => {
                executor.registry().register_mcp_tools(tools, &server_name);
            }
            Ok(Err(e)) => tracing::warn!("MCP 服务器 '{}' 列工具失败: {}", server_name, e),
            Err(_) => tracing::warn!("MCP 服务器 '{}' 列工具超时（30秒）", server_name),
        }
    }
    tracing::info!("TUI 已连接 {} 个项目级 MCP 服务器", client_count);
}

/// 用户级 MCP：读 `%APPDATA%\sinocode\mcp_servers.json`，挂 `LazyUserMcpHub`。
///
/// 与 `ReplSession::load_user_mcp` 同源；独立成自由函数供 TUI 复用。
async fn load_user_mcp_into(
    executor: &Arc<ToolExecutor>,
) -> Option<Arc<sinocode_tools::lazy_user_mcp::LazyUserMcpHub>> {
    let path = match dirs::config_dir() {
        Some(d) => d.join("sinocode").join("mcp_servers.json"),
        None => return None,
    };
    let content = match read_config_text(&path) {
        Ok(c) => c,
        Err(_) => return None, // 文件不存在：用户未配置
    };
    let v: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("用户级 MCP 配置解析失败（{}）: {}", path.display(), e);
            return None;
        }
    };
    let servers = match v.get("servers").cloned() {
        Some(s) => s,
        None => return None,
    };

    let mut configs: Vec<sinocode_tools::McpServerConfig> = Vec::new();
    if let Some(arr) = servers.as_array() {
        for item in arr {
            let raw_name = item
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            if raw_name.is_empty() {
                continue;
            }
            let auto_connect = item
                .get("auto_connect")
                .and_then(|b| b.as_bool())
                .unwrap_or(false);
            let command = item
                .get("command")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string();
            let args: Vec<String> = item
                .get("args")
                .and_then(|a| a.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let env: std::collections::HashMap<String, String> = item
                .get("env")
                .and_then(|e| e.as_object())
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            configs.push(sinocode_tools::McpServerConfig {
                name: raw_name,
                command,
                args,
                env,
                auto_connect,
            });
        }
    }
    if configs.is_empty() {
        return None;
    }

    let shared: sinocode_tools::mcp::SharedMcpClients = {
        let handle = executor.mcp_clients_handle();
        let existing = handle
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned();
        match existing {
            Some(c) => c,
            None => {
                let c: sinocode_tools::mcp::SharedMcpClients =
                    Arc::new(tokio::sync::Mutex::new(Vec::new()));
                executor.set_mcp_clients(c.clone());
                c
            }
        }
    };

    let registry: std::sync::Arc<sinocode_tools::ToolRegistry> = executor.registry().clone();
    let hub =
        sinocode_tools::lazy_user_mcp::LazyUserMcpHub::new(std::time::Duration::from_secs(600));
    hub.set_configs(configs.clone(), &registry, &shared).await;
    executor.set_lazy_user_mcp_hub(hub.clone());

    tracing::info!(
        "TUI 已加载 {} 个用户级 MCP 服务器（LazyUserMcpHub，按需冷启动）",
        configs.len()
    );
    Some(hub)
}

#[cfg(test)]
mod tests {
    use super::read_config_text;

    /// 用户级 MCP 配置被存成 GBK 时，读取不能失败。
    ///
    /// 2026-11-21 实测：`mcp_servers.json` 里写中文服务器名后，中文 Windows 编辑器
    /// 常把文件存成 GBK。旧实现用 `read_to_string`，读取直接报
    /// `stream did not contain valid UTF-8`，而调用点把「读失败」当作「用户未配置」，
    /// 于是用户配好的 MCP 服务器**完全静默不加载**，界面上看不到任何提示。
    #[test]
    fn read_config_text_decodes_gbk_mcp_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp_servers.json");

        // {"servers":[{"name":"本地服务","command":"npx"}]}，其中「本地服务」按 GBK 编码。
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(br#"{"servers":[{"name":""#);
        bytes.extend_from_slice(&[0xB1, 0xBE, 0xB5, 0xD8, 0xB7, 0xFE, 0xCE, 0xF1]);
        bytes.extend_from_slice(br#"","command":"npx"}]}"#);
        std::fs::write(&path, &bytes).unwrap();

        let text = read_config_text(&path).expect("GBK 编码的 MCP 配置必须能读出");
        let v: serde_json::Value = serde_json::from_str(&text).expect("解码后必须是合法 JSON");
        assert_eq!(v["servers"][0]["name"], "本地服务");
        assert_eq!(v["servers"][0]["command"], "npx");
    }

    /// 文件不存在时必须仍返回 `Err`——调用方靠它区分「未配置」与「配置损坏」。
    #[test]
    fn read_config_text_reports_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_config_text(&dir.path().join("absent.json")).is_err());
    }
}
