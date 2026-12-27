// =============================================================================
// SinoCode Core - Agent Loop: 构造与访问器
// =============================================================================

use super::*;

impl AgentLoop {
    /// 创建新的 Agent Loop 实例
    ///
    /// Agent 初始状态为 `Idle`，等待用户输入。
    ///
    /// # 参数
    /// - `config`: Agent 配置
    /// - `provider`: 模型提供商（通过 Arc 共享）
    /// - `executor`: 工具执行器（通过 Arc 共享）
    pub fn new(
        config: AgentLoopConfig,
        provider: Arc<dyn ModelProvider>,
        executor: Arc<ToolExecutor>,
    ) -> Self {
        // 引擎预算的窗口基准：用户设置（general.context_window）与 provider
        // 实际窗口**取较小者**。
        //
        // 两个相反的风险必须同时兜住：
        // 1. 只按 provider 窗口：用户把窗口调小到 32K（例如想收紧成本）时，
        //    压缩阈值与 4 层管线仍按 200K 计算，设置形同虚设（旧实现的缺口）。
        // 2. 只按用户设置：默认值是 200K，若实际模型只有 32K，压缩永不触发，
        //    直接在 provider 端 400。
        //
        // 取 min 后两种配置都安全：调小立刻生效；默认 200K 也不会突破真实窗口。
        // 三个前端（GUI/TUI/REPL）都经这里装配，口径统一。
        let model_window = provider.context_window();
        let window = config
            .context_window_override
            .filter(|w| *w >= 1_000)
            .map(|w| w.min(model_window))
            .unwrap_or(model_window);
        let budget = TokenBudget::for_model(window);
        let mut context = ContextManager::new(budget, config.compaction_threshold);

        // 注入工具使用指南（Pi 式 promptSnippet + promptGuidelines 汇总）
        // Tier1 静态前缀的一部分，会话期间不变
        //
        // v1.0.440：同时拼上「延迟工具索引」。低频工具（script / 联网 / 会话历史 /
        // 子代理 / 截断恢复）的 schema 不再每轮携带，只在索引里留「名字 + 一句话用途」；
        // 模型需要时按名字直接调用，executor 当场装载并立即执行。
        // 索引本身字节确定，与指南段一起构成稳定的 Tier1 缓存前缀。
        //
        // v1.0.477（方案 A）：再拼上「MCP 服务器按需清单」（只列服务器名 + search_tools
        // 用法），MCP 工具 schema 不进每轮上下文。本段字节与展开状态无关，
        // 不破坏前缀缓存。
        {
            let tools_section = Self::compose_tools_prompt_section(executor.as_ref());
            if !tools_section.is_empty() {
                context
                    .builder_mut()
                    .set_tools_prompt_section(tools_section);
            }
        }

        // 能力声明对齐真实工具表：`## 子代理并行` 等条件段落只在对应工具可用时注入，
        // 避免提示词教模型调用不存在的工具。延迟池里的工具也算可用（首次调用会
        // 自动装载），因此一并并入名单。
        {
            let registry = executor.registry();
            let mut names: std::collections::HashSet<String> =
                registry.names().into_iter().collect();
            names.extend(
                registry
                    .deferred_catalog()
                    .into_iter()
                    .map(|(name, _)| name),
            );
            context.builder_mut().set_available_tools(names);
        }

        // 创建事件 channel，缓冲区大小 1024
        // （thinking 限流后事件量大幅下降，1024 提供充足余量避免瞬时洪泛阻塞）
        let (event_tx, event_rx) = mpsc::channel(1024);

        // 创建审批 channel，缓冲区大小 16
        let (approval_tx, approval_rx) = mpsc::channel(16);

        // 创建 ask_user 用户输入 channel，缓冲区大小 4
        let (user_input_tx, user_input_rx) = mpsc::channel(4);

        // 从工具注册表导出对 LLM 可见的工具定义（过滤掉 hidden_from_llm 的废弃工具）
        let tools = executor
            .registry()
            .visible_to_llm()
            .into_iter()
            .map(|t| tool_to_definition(&t))
            .collect();

        // 将 event_tx 包装为 output_callback 设置到 ToolExecutor 的上下文中
        // 这样 run_command 在流式模式下可以通过回调发送 CommandOutput 事件
        let event_tx_for_callback = event_tx.clone();
        #[allow(clippy::type_complexity)]
        let output_callback: Arc<dyn Fn(&str, &str) + Send + Sync> =
            Arc::new(move |stream_type, line| {
                // Bug L3 修复：CommandOutput 是流式输出，丢失时记录 debug 级日志即可
                // （channel 满或关闭时丢弃单条输出不影响功能正确性）
                if let Err(e) = event_tx_for_callback.try_send(AgentStreamEvent::CommandOutput {
                    stream_type: stream_type.to_string(),
                    line: line.to_string(),
                }) {
                    tracing::debug!(
                        "发送 CommandOutput 事件失败（channel 可能已满或关闭）: {}",
                        e
                    );
                }
            });

        // 修复：将 output_callback 设置到 ToolExecutor 的上下文中
        // 此前使用 Arc::get_mut，当 Arc 引用计数 > 1（如 SubagentManager 持有同一 Arc）时
        // 静默失败，导致命令流式输出不可用。改为使用 Arc<RwLock> 内部可变性，
        // 通过 write() 设置回调，无论引用计数多少都能成功。
        {
            let executor_ref = executor.as_ref();
            let mut cb_guard = executor_ref
                .context()
                .output_callback
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *cb_guard = Some(output_callback);
        }

        // M6: 使用 ToolExecutor context 中的 cancellation_token，使 AgentLoop 和工具执行层共享同一取消状态
        // CancellationToken 内部使用 Arc，clone 共享同一取消状态，
        // 工具执行期间可通过 context.cancellation_token.is_cancelled() 检查取消信号。
        let cancellation_token = executor.context().cancellation_token.clone();

        info!("Agent Loop 初始化完成，配置: {:?}", config);

        // 异步任务内部进度回报通道（并行子代理：批内谁先完成谁先回报）
        let (async_progress_tx, async_progress_rx) =
            tokio::sync::mpsc::unbounded_channel::<crate::async_tool::AsyncProgressMsg>();

        let extended_thinking = config.extended_thinking.clone();

        // Goal Gate 的 LLM Judge：显式配置 judge 模型 → 启发式拿不准时评审；
        // 开启收尾仲裁（默认）→ 启发式想放行时再复核一次是否真的完成。
        let goal_evaluator = if config.goal_judge_model.is_some() || config.goal_judge_before_stop {
            if let Some(ref judge_model) = config.goal_judge_model {
                info!("已启用 Goal Gate LLM Judge（模型: {}）", judge_model);
            }
            Some(GoalEvaluator::new())
        } else {
            None
        };

        Self {
            state: AgentLoopState {
                state: AgentState::Idle,
                iteration: 0,
                previous_state: None,
                error_message: None,
                waiting_for_user: true,
                consecutive_compactions: 0,
                compaction_tolerance_remaining: 0,
                compaction_no_reduction: false,
                recent_tool_signatures: VecDeque::new(),
                loop_detection_threshold: 3,
                failed_approaches: Vec::new(),
                loop_detection_count: 0,
                consecutive_tool_failures: 0,
                consecutive_failed_key: None,
                consecutive_failed_count: 0,
                identical_failure: Default::default(),
                consecutive_timeouts: 0,
                max_iterations_nudge_injected: false,
                invalid_output_continuation_count: 0,
                circuit_breaker: CircuitBreaker::new(
                    config.circuit_breaker_config.clone().unwrap_or_default(),
                ),
                hook_manager: None,
                task_steps: Vec::new(),
                task_current: 0,
                task_step_statuses: Vec::new(),
                total_input_tokens: 0,
                total_output_tokens: 0,
                cache_read_input_tokens: 0,
                total_cost_usd: 0.0,
                tool_call_count: 0,
                work_tool_call_count: 0,
                per_tool_token_stats: HashMap::new(),
                think_only_retries: 0,
                invalid_retries: 0,
                text_tool_call_retries: 0,
                failed_retries: 0,
                all_invalid_tool_runs: 0,
                goal_gate_react_count: 0,
                task_retry_count: 0,
                task_gate_react_count: 0,
                text_loop_recovery_count: 0,
                text_ngram_recovery_count: 0,
                js_leak_recovery_count: 0,
                output_anomaly_recovery_count: 0,
                agent_mode: AgentMode::Build,
                context_limit_retries: 0,
                current_boundary_turns: 0,
                completed_boundary_request_counts: Vec::new(),
                pending_boundary: None,
                last_todos_json: None,
                plan_boundary_compaction_count: 0,
                token_anchor: None,
            },
            config,
            provider,
            router: None,
            executor,
            attachment_store: sinocode_tools::attachment_store::AttachmentStore::default_store(),
            context,
            tool_intent_log: None,
            checkpoint_callback: None,
            subagent_manager: None,
            mcp_clients: None,
            mcp_tool_generation: 0,
            prompt_cache: Some(PromptCache::with_default_dir(100)),
            event_tx,
            event_rx: Some(event_rx),
            messages: Vec::new(),
            pending_think_only_nudge: None,
            pending_guard_nudges: Vec::new(),
            guard_nudges_emitted: std::collections::HashSet::new(),
            guard_nudges_delivered: 0,
            last_delivered_guard_nudge: None,
            compaction_summary_carried: false,
            messages_mirror: None,
            entry_tree: crate::session_tree::RuntimeEntryTree::default(),
            task_event_sink: None,
            current_task_id: None,
            last_verification_failed: false,
            acceptance_spec: None,
            acceptance_gate_blocks: 0,
            acceptance_gate_tool_count: 0,
            last_todo_write_fingerprint: None,
            last_emitted_task_phase: std::sync::Mutex::new(None),
            initial_images: Vec::new(),
            tools,
            last_inference_content: None,
            last_inference_tool_calls: None,
            last_inference_usage: None,
            last_inference_model: None,
            last_iteration_model: None,
            model_recovery_tried: Vec::new(),
            model_recovery_round: 1,
            model_recovery_original_model: None,
            last_finish_reason: None,
            last_inference_had_thinking: false,
            consecutive_tool_calls: std::collections::HashMap::new(),
            last_inference_reasoning: None,
            last_inference_reasoning_signature: None,
            last_user_input: None,
            user_prompt_hook_fired: false,
            task_goal: String::new(),
            root_goal: None,
            extended_thinking,
            memory: None,
            pending_tool_calls: Vec::new(),
            pending_rejected_ids: HashSet::new(),
            pre_tool_use_checked: HashMap::new(),
            pending_permission_denied: Vec::new(),
            pending_sandbox_requests: Vec::new(),
            pending_doom_loop: false,
            approval_grants: Vec::new(),
            approval_tx: Some(approval_tx),
            approval_rx: Some(approval_rx),
            user_input_tx: Some(user_input_tx),
            user_input_rx: Some(user_input_rx),
            scheduler: None,
            worktree: None,
            pending_user_input: None,
            pending_exit_plan: None,
            pending_user_input_timeout: None,
            pending_timed_question: None,
            project_root: PathBuf::from("."),
            project_context_applied: None,
            planned_steps: Vec::new(),
            plan_file_path: None,
            stream_rules: crate::stream_rules::StreamRuleEngine::new(),
            task_tree: crate::task_tree::TaskTree::new(),
            stop_reminder_injected: false,
            repeat_tool_advisory_count: 0,
            placeholder_round_streak: 0,
            digest_echo_retry_used: false,
            parallel_hint_applicable: false,
            parallel_hints_sent: 0,
            readonly_calls_without_parallel: 0,
            parallel_dispatched: false,
            task_mutation_observed: false,
            plan_only_stop_blocked: false,
            session_created_at: chrono::Utc::now(),
            git_snapshot: None,
            git_snapshot_loaded: false,
            last_injected_checkpoint_fingerprint: None,
            override_model: None,
            persistent_memory: None,
            on_demand_hub: None,
            memory_auto_capture: true,
            memory_recall_budget: 1500,
            turn_had_tool_call: false,
            strong_summary_gate_blocks: 0,
            strong_summary_gate_tool_count: 0,
            memory_checkpoint: None,
            cancellation_token,
            session_id: None,
            cache_key: std::sync::OnceLock::new(),
            watched_backgrounds: std::collections::HashSet::new(),
            goal_evaluator,
            last_goal_evaluations: Vec::new(),
            mcp_watchdog_handles: Vec::new(),
            async_tools: crate::async_tool::AsyncToolRegistry::new(),
            async_nudges: Vec::new(),
            async_progress_tx: Some(async_progress_tx),
            async_progress_rx: Some(async_progress_rx),
            sandbox_guard: None,
            locked_tools: None,
            mcp_late_register_resolved: false,
            cache_tracker: crate::cache_tracker::CacheTracker::new(),
            context_snapshot_store: None,
            last_system_build: None,
            last_tier1_hash: 0,
            last_deferred_generation: 0,
            turn_result_fingerprints: std::collections::HashMap::new(),
            turn_executed_calls: std::collections::HashMap::new(),
            poll_repeat_state: std::collections::HashMap::new(),
            write_failure_records: std::collections::HashMap::new(),
            write_success_records: std::collections::HashMap::new(),
            pending_failed_mutations: std::collections::HashMap::new(),
            system_mutations: Vec::new(),
            system_mutation_seq: 0,
        }
    }

    /// 获取取消令牌的引用（可 clone 以在外部触发取消）
    ///
    /// 外部调用方可在 spawn agent task 之前 clone 此令牌，
    /// 在需要取消时调用 `token.cancel()`，WaitingApproval 会通过
    /// `tokio::select!` 响应取消信号，优雅退出而非依赖 task abort。
    pub fn cancellation_token(&self) -> &tokio_util::sync::CancellationToken {
        &self.cancellation_token
    }

    /// 创建子代理用的 cancellation_token（Bug H3 修复）
    ///
    /// 此前子代理 SubagentConfig 直接 `CancellationToken::new()` 创建独立令牌，
    /// 父 agent 调用 `cancel()` 无法传播到子代理，导致 Ctrl+C 后子代理仍继续运行。
    /// 改为 `child_token()` 后，父 token 取消会自动级联到所有子 token。
    pub fn child_cancellation_token(&self) -> tokio_util::sync::CancellationToken {
        self.cancellation_token.child_token()
    }

    /// 设置当前会话 ID
    ///
    /// 设置后，`run` 方法会在主循环开始时注册 turn 的取消令牌到
    /// `TurnCancelRegistry`，使外部可通过 `cancel_session(session_id)`
    /// 即时取消飞行中的推理，无需获取 agent 锁。
    ///
    /// 应在 `run` 之前调用。会话结束时调用 `forget_session` 清理注册项。
    ///
    /// 同时是「排队插话/手动压缩崩溃恢复」的生产接线点：会话绑定到引擎时
    /// 从磁盘还原上次进程遗留的未消费软中断。restore 自带进程内幂等
    /// （同一 session 只恢复一次），所以每轮/重建反复调用无副作用。
    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        let session_id = session_id.into();
        let restored = crate::soft_interrupt::restore_persisted_soft_interrupts(&session_id);
        if restored > 0 {
            tracing::info!(
                "已恢复 {} 条持久化的软中断: session={}",
                restored,
                session_id
            );
        }
        self.session_id = Some(session_id);
    }

    /// 缓存路由键（每实例稳定，惰性生成；优先取 session_id）
    ///
    /// OpenAI 协议发 `prompt_cache_key`、Anthropic 协议发 `metadata.user_id`：
    /// 相同键的请求被路由到同一缓存区，同会话逐轮前缀高度重合，
    /// 输入缓存命中率随之提升（键跨实例不同，不牺牲不同会话间的隔离）。
    pub(crate) fn prompt_cache_key(&self) -> String {
        self.cache_key
            .get_or_init(|| match self.session_id.as_deref() {
                Some(s) if !s.trim().is_empty() => crate::cache_tracker::session_cache_key(s),
                _ => {
                    let nanos = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    format!("sinocode-{nanos:x}")
                }
            })
            .clone()
    }

    /// 投递一条**一次性**行为守卫提示（重复工具 / 只读打转 / 低产出 / 首次落笔）。
    ///
    /// 与直接 `messages.push(ChatMessage::system(..))` 的区别：不写历史，只在下一
    /// 次推理的动态后缀里出现一轮，然后消失。历史里留存的守卫提示会逐轮复读
    /// （2026-12-09 会话：同一条过期断言被模型回复了 25 次「系统提醒是陈旧的」）。
    ///
    /// 同一族提示（数字归一后同一文本）在一次 run 内只投递一次：阈值是一个
    /// 区间而不是事件，计数器越过阈值后会一直在阈值之上，不去重就是定时复读。
    pub(crate) fn push_guard_nudge(&mut self, nudge: impl Into<String>) {
        let nudge = nudge.into();
        if nudge.trim().is_empty() {
            return;
        }
        let fingerprint = super::heuristics::guard_nudge_fingerprint(&nudge);
        if !self.guard_nudges_emitted.insert(fingerprint) {
            debug!("守卫提示已在本 run 投递过，跳过重复投递");
            return;
        }
        // 同一轮最多携带三条：低产出提示（Inferring 阶段）+ churn + 重复调用提示
        // 可能落在同一次组装窗口里；再多就让动态后缀变成噪音，也让模型难以挑出动作。
        if self.pending_guard_nudges.len() >= 3 {
            self.pending_guard_nudges.remove(0);
        }
        self.pending_guard_nudges.push(nudge);
    }

    /// 清空尚未投递的守卫提示与去重指纹。
    ///
    /// 出现**成功写操作**时调用：此时"尚未修改任何文件"族断言已经过期，继续
    /// 投递会让模型花整轮反驳（2026-12-09 会话 09:18–09:22 实证）。
    pub(crate) fn clear_guard_nudges(&mut self) {
        self.pending_guard_nudges.clear();
        self.guard_nudges_emitted.clear();
    }

    /// 获取当前状态
    pub fn state(&self) -> AgentState {
        self.state.state
    }

    /// 折叠当前消息流得到「仍可回答的 timed ask_user 问题」。
    ///
    /// 纯函数视图，供持久化（`Session::to_data`）与宿主 UI（`get_session`）共用。
    pub fn pending_questions(&self) -> Vec<ask_user_projection::PendingQuestion> {
        ask_user_projection::project_pending_questions(&self.messages)
    }

    /// 恢复后仍可接收迟到回答的 call_id（供测试与宿主诊断）。
    pub fn late_answer_call_id(&self) -> Option<&str> {
        self.pending_timed_question.as_deref()
    }

    /// 会话恢复后重新装配待回答问题。
    ///
    /// `user_input_rx` 是进程内 channel，无法跨进程恢复；但迟到回答标记已经
    /// 写进消息流，投影能重建「仍可回答」集合。把最后一个 `continued` 问题的
    /// call_id 挂回 `pending_timed_question`，让 `drain_late_user_answers` 在新
    /// 一轮开始时把迟到回答注入对话（对标 DSH resumed continued question）。
    pub fn restore_pending_questions(&mut self, saved: &[ask_user_projection::PendingQuestion]) {
        let projected = if saved.is_empty() {
            self.pending_questions()
        } else {
            saved.to_vec()
        };
        self.pending_timed_question = projected
            .into_iter()
            .rev()
            .find(|q| q.state == ask_user_projection::PendingQuestionState::Continued)
            .map(|q| q.call_id);
    }

    /// 获取最近一次推理使用的模型名称
    pub fn last_inference_model(&self) -> Option<&str> {
        self.last_inference_model.as_deref()
    }

    /// 获取完整的 AgentLoopState（用于持久化）
    ///
    /// 返回状态的克隆，包含迭代次数、连续超时计数等运行时信息。
    /// M5 修复：circuit_breaker 现在参与序列化，随会话持久化。
    /// hook_manager 仍不参与序列化（#[serde(skip)]）。
    pub fn loop_state(&self) -> AgentLoopState {
        AgentLoopState {
            state: self.state.state,
            iteration: self.state.iteration,
            previous_state: self.state.previous_state,
            error_message: self.state.error_message.clone(),
            waiting_for_user: self.state.waiting_for_user,
            consecutive_compactions: self.state.consecutive_compactions,
            recent_tool_signatures: self.state.recent_tool_signatures.clone(),
            loop_detection_threshold: self.state.loop_detection_threshold,
            failed_approaches: self.state.failed_approaches.clone(),
            loop_detection_count: self.state.loop_detection_count,
            consecutive_tool_failures: self.state.consecutive_tool_failures,
            consecutive_failed_key: self.state.consecutive_failed_key.clone(),
            consecutive_failed_count: self.state.consecutive_failed_count,
            identical_failure: self.state.identical_failure.clone(),
            consecutive_timeouts: self.state.consecutive_timeouts,
            max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
            invalid_output_continuation_count: self.state.invalid_output_continuation_count,
            // M5: 导出当前 circuit_breaker 实例（参与序列化，重启后恢复熔断状态）
            circuit_breaker: self.state.circuit_breaker.clone(),
            hook_manager: None,
            task_steps: self.state.task_steps.clone(),
            task_current: self.state.task_current,
            task_step_statuses: self.state.task_step_statuses.clone(),
            total_input_tokens: self.state.total_input_tokens,
            total_output_tokens: self.state.total_output_tokens,
            cache_read_input_tokens: self.state.cache_read_input_tokens,
            total_cost_usd: self.state.total_cost_usd,
            tool_call_count: self.state.tool_call_count,
            work_tool_call_count: self.state.work_tool_call_count,
            per_tool_token_stats: self.state.per_tool_token_stats.clone(),
            think_only_retries: self.state.think_only_retries,
            invalid_retries: self.state.invalid_retries,
            text_tool_call_retries: self.state.text_tool_call_retries,
            failed_retries: self.state.failed_retries,
            all_invalid_tool_runs: self.state.all_invalid_tool_runs,
            goal_gate_react_count: self.state.goal_gate_react_count,
            task_retry_count: self.state.task_retry_count,
            task_gate_react_count: self.state.task_gate_react_count,
            text_loop_recovery_count: self.state.text_loop_recovery_count,
            text_ngram_recovery_count: self.state.text_ngram_recovery_count,
            js_leak_recovery_count: self.state.js_leak_recovery_count,
            output_anomaly_recovery_count: self.state.output_anomaly_recovery_count,
            agent_mode: self.state.agent_mode,
            context_limit_retries: self.state.context_limit_retries,
            current_boundary_turns: self.state.current_boundary_turns,
            completed_boundary_request_counts: self.state.completed_boundary_request_counts.clone(),
            pending_boundary: self.state.pending_boundary,
            last_todos_json: self.state.last_todos_json.clone(),
            plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
            compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
            compaction_no_reduction: self.state.compaction_no_reduction,
            token_anchor: self.state.token_anchor.clone(),
        }
    }

    /// 从持久化的 AgentLoopState 恢复运行时状态
    ///
    /// 用于会话恢复时还原迭代次数、连续超时计数等。
    /// M5 修复：circuit_breaker 现在从持久化恢复（saved.circuit_breaker），
    /// 重启后保持熔断状态，避免已熔断的下游被冲击。
    /// hook_manager 仍保持当前运行时值（不参与序列化）。
    pub fn restore_loop_state(&mut self, saved: AgentLoopState) {
        // hook_manager 不参与序列化，保留当前运行时值
        let hook_manager = self.state.hook_manager.clone();

        // R13-F5: 崩溃恢复时，将非终态的中间状态归一化为 Idle，
        // 避免恢复后处于 Inferring/Executing/Compacting 等中间状态但底层
        // provider/stream/tool 执行上下文已丢失，导致下一次 run() 空转或 panic。
        let restored_state = match saved.state {
            AgentState::Idle | AgentState::Error | AgentState::WaitingApproval => saved.state,
            _ => {
                warn!(
                    "崩溃恢复：将中间状态 {:?} 归一化为 Idle，避免状态机错乱",
                    saved.state
                );
                AgentState::Idle
            }
        };

        self.state = AgentLoopState {
            state: restored_state,
            iteration: saved.iteration,
            previous_state: saved.previous_state,
            error_message: saved.error_message,
            waiting_for_user: saved.waiting_for_user,
            consecutive_compactions: saved.consecutive_compactions,
            recent_tool_signatures: saved.recent_tool_signatures,
            loop_detection_threshold: saved.loop_detection_threshold,
            failed_approaches: saved.failed_approaches,
            loop_detection_count: saved.loop_detection_count,
            consecutive_tool_failures: saved.consecutive_tool_failures,
            consecutive_failed_key: saved.consecutive_failed_key,
            consecutive_failed_count: saved.consecutive_failed_count,
            identical_failure: saved.identical_failure,
            consecutive_timeouts: saved.consecutive_timeouts,
            max_iterations_nudge_injected: saved.max_iterations_nudge_injected,
            invalid_output_continuation_count: saved.invalid_output_continuation_count,
            // M5: 从持久化恢复 circuit_breaker（保持熔断状态）
            circuit_breaker: saved.circuit_breaker,
            hook_manager,
            task_steps: saved.task_steps,
            task_current: saved.task_current,
            task_step_statuses: saved.task_step_statuses,
            total_input_tokens: saved.total_input_tokens,
            total_output_tokens: saved.total_output_tokens,
            cache_read_input_tokens: saved.cache_read_input_tokens,
            total_cost_usd: saved.total_cost_usd,
            tool_call_count: saved.tool_call_count,
            work_tool_call_count: saved.work_tool_call_count,
            per_tool_token_stats: saved.per_tool_token_stats,
            think_only_retries: saved.think_only_retries,
            invalid_retries: saved.invalid_retries,
            text_tool_call_retries: saved.text_tool_call_retries,
            failed_retries: saved.failed_retries,
            all_invalid_tool_runs: saved.all_invalid_tool_runs,
            goal_gate_react_count: saved.goal_gate_react_count,
            task_retry_count: saved.task_retry_count,
            task_gate_react_count: saved.task_gate_react_count,
            text_loop_recovery_count: saved.text_loop_recovery_count,
            text_ngram_recovery_count: saved.text_ngram_recovery_count,
            js_leak_recovery_count: saved.js_leak_recovery_count,
            output_anomaly_recovery_count: saved.output_anomaly_recovery_count,
            agent_mode: saved.agent_mode,
            context_limit_retries: saved.context_limit_retries,
            current_boundary_turns: saved.current_boundary_turns,
            completed_boundary_request_counts: saved.completed_boundary_request_counts.clone(),
            pending_boundary: None,
            last_todos_json: None,
            plan_boundary_compaction_count: saved.plan_boundary_compaction_count,
            compaction_tolerance_remaining: saved.compaction_tolerance_remaining,
            compaction_no_reduction: saved.compaction_no_reduction,
            // v1.0.414：锚点为进程内瞬态（#[serde(skip)]），恢复后首轮无锚点，
            // 走全量词法估算，下一次成功推理即重新建立
            token_anchor: None,
        };
        info!(
            "已恢复 Agent Loop 状态: 迭代={}, 连续超时={}, 状态={:?}",
            self.state.iteration, self.state.consecutive_timeouts, self.state.state
        );
    }

    /// 获取当前迭代次数
    pub fn iteration(&self) -> usize {
        self.state.iteration
    }

    /// 获取配置引用
    pub fn config(&self) -> &AgentLoopConfig {
        &self.config
    }

    /// 获取错误信息
    pub fn error_message(&self) -> Option<&str> {
        self.state.error_message.as_deref()
    }

    /// 是否等待用户输入
    pub fn is_waiting_for_user(&self) -> bool {
        self.state.waiting_for_user
    }

    /// 获取事件接收器
    ///
    /// 调用此方法会取出内部的事件接收器，后续调用将返回 None。
    /// 外部消费者通过此接收器获取 Agent 的流式事件。
    pub fn subscribe(&mut self) -> Option<mpsc::Receiver<AgentStreamEvent>> {
        self.event_rx.take()
    }

    /// 获取对话历史引用
    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    /// 注册用户显式目标条件（/goal set）
    ///
    /// 此前 `GoalEvaluator.goal` 没有任何写入路径——/goal 在 CLI/GUI 都只是
    /// 提示词增强，Goal Gate 收尾仲裁从未拿到用户显式注册的目标条件。
    /// 注册后：(a) judge prompt 携带目标条件；(b) 目标存在本身视作收尾
    /// 仲裁的启用条件（用户明确要求 gate 把关，见 goal_gate::should_judge_stop）。
    pub fn set_goal_condition(&mut self, goal: crate::goal_evaluator::GoalCondition) {
        // acceptance 只作为宿主传参通道：搬运到运行时字段。无法从 `create_goal`
        // 历史恢复（验收刻意不进入模型可见 schema），因此门禁读取的权威来源
        // 是 `self.acceptance_spec`，而不是 `GoalEvaluator` 里的 GoalCondition。
        if let Some(spec) = goal.acceptance.as_ref().filter(|s| !s.is_empty()) {
            self.acceptance_spec = Some(spec.clone());
        }
        // 新条件的旧达成态不可信：judge 尚未对照新条件评估过。
        self.last_goal_evaluations.clear();
        let evaluator = self.goal_evaluator.get_or_insert_with(GoalEvaluator::new);
        evaluator.set_goal(goal);
    }

    /// 声明确定性验收判据（P1：Goal Gate 验收器）。
    ///
    /// 供给方是宿主 API（CLI/GUI/SDK）与离线评估 runner。验收在模型即将收尾
    /// （启发式 `Completed`）时执行，失败则拦截并注入补救提示；空规格或 None
    /// 等价于不启用。刻意不放进 `create_goal` 的模型可见参数：那会推高
    /// always-on / 工具描述 token 预算，且无法随历史可靠恢复。
    pub fn set_acceptance_spec(&mut self, spec: Option<crate::goal_evaluator::AcceptanceSpec>) {
        self.acceptance_spec = spec.filter(|s| !s.is_empty());
    }

    /// 当前宿主声明的验收判据（测试与宿主查询用）。
    pub fn acceptance_spec(&self) -> Option<&crate::goal_evaluator::AcceptanceSpec> {
        self.acceptance_spec.as_ref()
    }

    /// 清除用户注册的目标条件（/goal clear）
    ///
    /// **不会**清除宿主声明的验收判据：`acceptance_spec` 由宿主独立注入
    /// （见 [`Self::set_acceptance_spec`]），生命周期跟宿主，不随 `/goal clear`
    /// 消失。要撤销验收请显式调用 `set_acceptance_spec(None)`。
    pub fn clear_goal_condition(&mut self) {
        self.last_goal_evaluations.clear();
        if let Some(evaluator) = self.goal_evaluator.as_mut() {
            evaluator.clear_goal();
        }
    }

    /// 当前注册的目标条件（/goal status）
    pub fn goal_condition(&self) -> Option<&crate::goal_evaluator::GoalCondition> {
        self.goal_evaluator.as_ref().and_then(|e| e.goal())
    }

    /// 最近一次 Goal Judge 的逐条达成态（空 = 尚未评估）
    pub fn last_goal_evaluations(&self) -> &[crate::goal_evaluator::JudgeCriterionEval] {
        &self.last_goal_evaluations
    }

    /// 发布目标条件快照（GoalUpdated 事件）。
    ///
    /// 生产调用点：目标工具 create/update/clear、run_turn 入口（跨轮恢复后
    /// 让 GUI/TUI 重建的展示位拿到目标）、Goal Judge 得出逐条结论后。
    /// 低频事件（每轮至常数条），走 try_send 不阻塞主循环。
    pub fn emit_goal_updated(&self) {
        let _ = self.event_tx.try_send(AgentStreamEvent::GoalUpdated {
            condition: self.goal_condition().cloned(),
            criteria_evaluations: self.last_goal_evaluations.clone(),
        });
    }

    /// 当前会话的根目标（首条真实用户消息或模型显式设置）
    pub fn root_goal(&self) -> Option<&str> {
        self.root_goal.as_deref()
    }

    /// 从对话历史恢复显式注册的目标条件。
    ///
    /// GUI 每轮重建 `AgentLoop`：`root_goal` 能从真实用户消息重新派生，但
    /// `goal_condition` 只存在于 `GoalEvaluator` 内存里。原会话在 21:09 创建
    /// 目标，21:41 收到 Goal Gate 的继续提示后再调用 `update_goal`，新实例
    /// 因看不到显式目标而报「当前没有目标；请先用 create_goal 创建」。
    /// 恢复口径（v1.0.694）：按时间序折叠历史里**成功**的目标工具调用——
    /// `create_goal` 置值、`update_goal` 合并（缺省 description/criteria 沿用
    /// 现有值，与 `goal_tools.rs` 执行语义一致）、`clear: true` 清空；取折叠
    /// 终态。参数先经 `normalize_goal_tool_args` 归一（stringified criteria、
    /// goal/task/name/title 别名），与执行路径同一套规则。不覆盖宿主显式调用
    /// `set_goal_condition` 写入的状态，也不改变 `/goal clear` 的语义：
    /// clear 之后没有新的成功 create/update 时不复活旧目标。
    pub fn restore_goal_condition_from_history(&mut self) {
        if self.goal_condition().is_some() {
            return;
        }
        // 只采信真正成功的调用：失败 create/update 的参数不能被当成已注册
        // 目标。成功回执前缀与 `goal_tools.rs` 的返回文案一一对应。
        let mut successful_goal_ids: std::collections::HashSet<&str> =
            std::collections::HashSet::new();
        for message in &self.messages {
            if message.role != "tool" {
                continue;
            }
            let Some(id) = message.tool_call_id.as_deref() else {
                continue;
            };
            let text = message.content.as_text();
            if text.starts_with("已创建目标")
                || text.starts_with("已更新目标")
                || text.starts_with("已清除目标条件")
            {
                successful_goal_ids.insert(id);
            }
        }
        // 折叠终态：(description, criteria)。None = 无目标（初始或已 clear）。
        let mut folded: Option<(String, Vec<String>)> = None;
        for message in &self.messages {
            let Some(tool_calls) = &message.tool_calls else {
                continue;
            };
            for tool_call in tool_calls {
                let name = tool_call.function.name.as_str();
                if name != "create_goal" && name != "update_goal" {
                    continue;
                }
                if !successful_goal_ids.contains(tool_call.id.as_str()) {
                    continue;
                }
                let Ok(raw_args) =
                    serde_json::from_str::<serde_json::Value>(&tool_call.function.arguments)
                else {
                    continue;
                };
                let normalized = sinocode_tools::normalize_goal_tool_args(&raw_args);
                let args = normalized.as_ref().unwrap_or(&raw_args);
                if name == "update_goal"
                    && args.get("clear").and_then(|value| value.as_bool()) == Some(true)
                {
                    folded = None;
                    continue;
                }
                let Some(description) = args
                    .get("description")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        // update 缺省 description 沿用现有值；create 必须有描述
                        // （成功回执意味着执行时已有合法描述，此处仅防御）。
                        match (name, folded.as_ref()) {
                            ("update_goal", Some((existing, _))) => Some(existing.clone()),
                            _ => None,
                        }
                    })
                else {
                    continue;
                };
                let criteria = args
                    .get("criteria")
                    .and_then(|value| value.as_array())
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(|value| value.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                    .or_else(|| {
                        // update 缺省 criteria 沿用现有条件（与执行语义一致）
                        if name == "update_goal" {
                            folded.as_ref().map(|(_, existing)| existing.clone())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();
                folded = Some((description, criteria));
            }
        }
        if let Some((description, criteria)) = folded {
            let goal = crate::goal_evaluator::GoalCondition::custom(&description, criteria);
            self.set_root_goal(description);
            self.set_goal_condition(goal);
        }
    }

    /// 设置根目标（模型 `create_goal` / `update_goal` 与宿主恢复路径共用）
    pub fn set_root_goal(&mut self, goal: impl Into<String>) {
        let goal = goal.into();
        if !goal.trim().is_empty() {
            self.root_goal = Some(goal);
        }
    }

    /// 设置初始消息列表（用于会话恢复）
    ///
    /// 恢复会话后，将之前保存的对话历史同步到 AgentLoop，
    /// 使 AgentLoop 拥有完整的上下文，避免降级为简化循环。
    pub fn set_messages(&mut self, messages: Vec<ChatMessage>) {
        self.messages = messages;
        // v1.0.414：会话恢复整体替换历史，旧 usage 锚点不再可信
        self.invalidate_token_anchor();
        // 整体替换历史即「外部给了新历史」：先复位携带标记，只有这份历史
        // 里真的带信封时 `rehydrate` 才会重新置位。REPL 每轮都 set_messages
        // 且会剥掉 system 消息，因此不会被上一任务自己的压缩误判为「续轮」。
        self.compaction_summary_carried = false;
        self.rehydrate_compaction_state_from_history();
    }

    /// 本引擎装配时是否从外部带入了压缩摘要（快照 / 历史信封）。
    ///
    /// 任务入口（`run_turn` / `run_single`）据此区分「同会话续轮」与
    /// 「跨任务残留」：只有外部带入才保留摘要本体，否则按 R28 清空。
    pub fn compaction_summary_carried(&self) -> bool {
        self.compaction_summary_carried
    }

    /// 把消息历史里的压缩摘要信封回填成 `ContextManager.compacted_summary`，
    /// 并把摘要**归一化到 builder**（幂等）。
    ///
    /// 跨轮/跨引擎重建时，压缩摘要只以一条 `[已压缩历史摘要]` system 消息
    /// 存在于历史里；而 `step_build_prompt` 每轮会 drain 掉开头的 system 消息。
    /// 不执行本步则 GUI/TUI 每轮新建引擎、REPL `/model` 轮间重建都会静默丢掉
    /// 压缩语义（表现为：压缩后模型忘了任务目标、重复询问已交代过的需求）。
    ///
    /// 归一化方向是「历史 → 字段 → builder」，**并把信封从 messages 里摘掉**：
    /// AgentLoop 的 `messages` 应当只存真实对话（系统层每轮由 PromptBuilder 重建），
    /// 摘要作为「已折叠的历史」本就属于 builder。若把它留在 messages，
    /// `step_build_prompt` drain 开头 system 与 builder 已插入的副本并存时
    /// 会形成两条摘要（一条被 drain、一条残留），且 MessagesSynced 把它们再
    /// 推回前端后下一轮又各被判一次，长期累积成重复注入。
    pub fn rehydrate_compaction_state_from_history(&mut self) {
        // 历史里可能有多条信封（历史遗留/多次回灌）：取第一条作为当前摘要，
        // 其余一律丢弃——摘要只应有唯一一份。
        let mut from_history: Option<String> = None;
        self.messages.retain(|m| {
            if m.role != "system" {
                return true;
            }
            let text = m.content.as_text();
            if !ContextManager::is_compaction_summary_envelope(&text) {
                return true;
            }
            if from_history.is_none() {
                from_history = ContextManager::extract_summary_body(&text);
            }
            false // 信封移出 messages：其语义由 builder 承载
        });
        if let Some(summary) = from_history {
            self.context.compacted_summary = Some(summary);
            self.compaction_summary_carried = true;
        }
        self.context.reinject_summary_envelope();
    }

    /// 安装实时历史镜像，返回可与宿主共享的句柄。
    ///
    /// 宿主（GUI/CLI）在每次 `run()` 前安装；Agent 每轮构建 Prompt 前把
    /// 当前 `messages` 同步进镜像。这样即使宿主在推理中途中止（用户插话/
    /// 停止按钮），也能取到本轮已产生的工具调用与结果并回填到会话历史，
    /// 而不是把整轮工作丢掉（否则用户下一句"继续"时模型已无从得知进度）。
    pub fn install_messages_mirror(&mut self) -> Arc<tokio::sync::RwLock<Vec<ChatMessage>>> {
        let handle = Arc::new(tokio::sync::RwLock::new(self.messages.clone()));
        self.messages_mirror = Some(handle.clone());
        handle
    }

    /// 安装任务事件 sink（规划 M5「对外暴露」，对照 Pi `TaskGraphView` 组装）。
    ///
    /// 宿主（CLI/GUI）经 `task::TaskEventHost::open(store, session_id)` 构建
    /// 后注入；Agent 在任务创建/正常收尾/失败收尾三处事件边界触发
    /// （`run_loop.rs`）。未注入时触发点静默跳过，行为与未启用任务图一致。
    ///
    /// 重复安装会整体替换（新 run 对应新会话任务；宿主侧的旧 watch 随
    /// `TaskEventHost` 析构卸载，等价 Pi `subscribeClose` 统一 `end`）。
    pub fn install_task_event_sink(&mut self, sink: Arc<dyn crate::task::TaskEventSink>) {
        self.task_event_sink = Some(sink);
    }

    /// 当前注入的任务事件 sink（宿主读取用于装配/诊断；典型宿主实现
    /// 保留自己持有的 `TaskEventHost` 实例，经其 `watch()` 消费只读快照）。
    pub fn task_event_sink(&self) -> Option<&Arc<dyn crate::task::TaskEventSink>> {
        self.task_event_sink.as_ref()
    }

    /// 同步一次历史镜像。
    ///
    /// 使用 `try_write` 而非 `write`：宿主只在中止瞬间短暂读锁，
    /// 抢不到锁就跳过本轮（下一轮构建 Prompt 时会再同步），
    /// 绝不让镜像拖慢或阻塞 Agent 主循环。
    pub(super) fn sync_messages_mirror(&self) {
        if let Some(mirror) = &self.messages_mirror {
            if let Ok(mut guard) = mirror.try_write() {
                *guard = self.messages.clone();
            }
        }
    }

    /// 获取上下文管理器引用
    pub fn context(&self) -> &ContextManager {
        &self.context
    }

    /// 显式清空本引擎的压缩状态（摘要 / 计数 / 冷却水位 / builder 中的信封）。
    ///
    /// 供宿主的「清空对话」路径使用（CLI `/clear`）：`set_messages(Vec::new())`
    /// 末尾会调用 `rehydrate_compaction_state_from_history()`，而该方法以
    /// `reinject_summary_envelope()` 收尾——旧摘要会被重新写回 builder，等于
    /// 清空后模型仍带着上一段对话的摘要。先 `set_messages` 再调用本方法即可
    /// 得到真正的空状态；同时复位携带标记，避免下一次任务入口把它当续轮保留。
    pub fn clear_compaction_state(&mut self) {
        self.context.clear_compaction_state();
        self.compaction_summary_carried = false;
    }

    /// 创建上下文快照（用于持久化）
    ///
    /// 当软件关闭时调用，保存当前会话的上下文状态，
    /// 包括压缩摘要、分层摘要树、压缩次数等关键信息。
    pub fn create_context_snapshot(&self) -> crate::context::ContextSnapshot {
        crate::context::ContextSnapshot::from_manager(&self.context)
    }

    /// 从快照恢复上下文状态
    ///
    /// 当软件重新打开时调用，从保存的快照中恢复上下文状态，
    /// 确保上下文压缩信息不会丢失。
    pub fn restore_from_context_snapshot(&mut self, snapshot: &crate::context::ContextSnapshot) {
        snapshot.apply_to(&mut self.context);
        // 快照带来的摘要属于「同会话续轮」，置位携带标记供任务入口保留。
        if self.context.compacted_summary.is_some() {
            self.compaction_summary_carried = true;
        }
        info!(
            "Agent Loop 已从快照恢复上下文状态: compaction_count={}, summary_hierarchy_len={}",
            self.context.compaction_count(),
            self.context.summary_hierarchy_len()
        );
    }

    /// 设置模型路由器
    ///
    /// 设置后，Agent Loop 在推理时会优先使用路由器选择模型。
    /// 如果路由器未设置或路由失败，则回退到默认的 provider。
    pub fn set_router(&mut self, router: ModelRouter) {
        info!(
            "Agent Loop 已设置模型路由器，注册 {} 个提供商",
            router.provider_count()
        );
        self.router = Some(router);
    }

    /// 获取路由器引用（如果存在）
    pub fn router(&self) -> Option<&ModelRouter> {
        self.router.as_ref()
    }

    /// 是否已注入 Hook 管理器（引擎归一 B0 的诊断/断言用）。
    ///
    /// `loop_state()` 因 `#[serde(skip)]` 恒返回 `hook_manager: None`，不能用它
    /// 判断运行时是否接线；统一装配口与各前端自检改用本方法。
    pub fn has_hook_manager(&self) -> bool {
        self.state.hook_manager.is_some()
    }

    /// 构建故障转移用户提示（三b：故障切换可见）。
    ///
    /// 当路由发生模型回退时，用 `ProviderFailoverPrompt` 生成带预估 token
    /// 成本的中文提示，让用户对"静默切换"的 token 消耗有感知。预估 token 数
    /// 基于即将重发的用户输入字符数换算（见 `estimate_tokens_from_chars`）。
    /// 已知提供商时附带 `模型（提供商）` 标签，避免同名模型跨提供商时提示含糊。
    pub(super) fn failover_user_notice(
        route_info: &sinocode_models::router::RouteInfo,
        user_input: &str,
    ) -> String {
        let estimated_chars = user_input.chars().count() as u64;
        let label = |model: &str, provider: &Option<String>| match provider {
            Some(p) if !p.is_empty() => format!("{}（{}）", model, p),
            _ => model.to_string(),
        };
        let prompt = sinocode_models::failover::ProviderFailoverPrompt::new(
            label(&route_info.original_model, &route_info.from_provider),
            label(&route_info.actual_model, &route_info.to_provider),
            route_info.fallback_reason.clone(),
            estimated_chars,
        );
        prompt.to_user_notice()
    }

    /// v1.0.325：任务执行过程中模型发生切换时，向用户发送明确通知——
    /// 包含切换前模型、切换后模型与本地当前时间（如手动改选、故障回退生效后的新一轮）。
    /// 仅在与「上一轮迭代所用模型」不同且非首轮时通知，避免每次推理都刷屏。
    pub(super) async fn notify_model_switch(&mut self, current_model: &str) {
        if let Some(prev) = self.last_iteration_model.as_deref() {
            if prev != current_model {
                let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "🕒 {} 模型已切换：{} → {}",
                        now, prev, current_model
                    )))
                    .await;

                // P1.4（v1.0.618）：模型切换预压（对标 DSH agent/pre-step 的 switchedHeader 检测）。
                // 目标模型窗口比当前水位小时，先用旧路由的摘要模型做一次
                // compact_conversation_direct，避免直接 400。
                // 触发条件：当前水位 > 目标模型阈值（全局 compaction_threshold 与
                // 目标模型窗口 80% 取小者）。
                self.precompact_for_model_switch(current_model).await;
            }
        }
        self.last_iteration_model = Some(current_model.to_string());
    }

    /// P1.4（v1.0.618）：模型切换时按目标窗口预压历史（对标 DSH switchedHeader 路径）。
    ///
    /// 仅当「当前水位 > 目标模型阈值」时触发；阈值 = min(全局 compaction_threshold,
    /// 目标模型窗口 × 80%)。压缩走 `compact_conversation_direct`（与手动 /compact
    /// 同路径），失败不阻断模型切换（DSH 行为：MODEL_SWITCH_COMPACTION_FAILED 才
    /// 阻断，但 SinoCode 没有独立的目标模型 provider 实例，沿用当前 provider 做
    /// 摘要，失败则降级为「不压，让推理阶段 is_context_limit_error 兜底重试」）。
    /// 模型切换预压的触发阈值（纯函数，便于回归测试）。
    ///
    /// 语义：`min(全局 compaction_threshold, 目标窗口 × 80%)`。两者取小是为了
    /// 同时兜住两种配置——用户把全局阈值调得很小（主动早压），或目标模型窗口
    /// 本身很小（必须按窗口比例压）。原实现用 `current_est.min(target_capacity)`，
    /// 等于只有水位超过整个窗口才压，80% 判据从未生效。
    pub(super) fn model_switch_compaction_threshold(
        global_compaction_threshold: usize,
        target_capacity: usize,
    ) -> usize {
        global_compaction_threshold
            .min(crate::context::compaction_threshold_tokens(target_capacity))
    }

    async fn precompact_for_model_switch(&mut self, target_model: &str) {
        let current_est = self.current_context_token_estimate();
        // 目标容量取「引擎预算窗口」与「目标模型真实窗口」的较小者：
        // 前者已含用户 `context_window` 收紧；后者优先查 `model_catalog` 的精确值
        // （AGENTS.md 记录的双源有意并存：catalog 是精确值、`ProviderConfig` 是
        // 保守预算），查不到才回退 provider 级窗口。只用 provider 窗口会在
        // 切到同 provider 下的小窗口模型时把阈值算大，预压不触发直接 400。
        let target_capacity = self.context.builder().budget().total_capacity.min(
            sinocode_models::model_catalog::context_window(target_model)
                .unwrap_or_else(|| self.provider.context_window()),
        );
        // 阈值 = min(全局 compaction_threshold, 目标窗口 × 80%)。
        // 原实现写的是 `current_est.min(target_capacity)`：只有水位超过整个窗口
        // 才压，80% 判据形同虚设，且与上方文档/`notify_model_switch` 注释不符。
        let target_threshold = Self::model_switch_compaction_threshold(
            self.config.compaction_threshold,
            target_capacity,
        );
        // 当前水位未超目标阈值时不压（避免无谓 LLM 调用）
        if current_est <= target_threshold {
            return;
        }
        info!(
            "模型切换到 {}（窗口 {} token），当前水位 {} > 目标阈值 {}，触发预压",
            target_model, target_capacity, current_est, target_threshold
        );
        // 直接对 self.messages 做 LLM 摘要压缩（与 /compact 同路径）。
        // 失败仅 warn，不阻断模型切换——推理阶段 is_context_limit_error 仍会兜底。
        //
        // P3（v1.0.619）：compact_conversation_direct 内部已用 carry_over_message_ids
        // 按尾部逐字比对把未改动的尾部消息继承回原 id（stable id / tool_calls /
        // tool_call_id 不再丢失），这里无需再单独调用。
        let mut msgs = self.messages.clone();
        let old_len = msgs.len();
        match ContextManager::compact_conversation_direct(&mut msgs, self.provider.as_ref(), "")
            .await
        {
            Ok(Some(summary)) => {
                let compacted_count = msgs.len();
                let summary_chars = summary.chars().count();
                // 替换 self.messages 为压缩后的版本（stable id 已由 compact_conversation_direct 内部继承）
                self.messages = msgs;
                self.invalidate_token_anchor();
                info!(
                    "模型切换预压完成：{} → {} 条消息，摘要 {} 字符",
                    old_len, compacted_count, summary_chars
                );
            }
            Ok(None) => {
                debug!("模型切换预压：无待压缩消息或无需压缩");
            }
            Err(e) => {
                warn!(
                    "模型切换预压失败（{}），降级为推理阶段 is_context_limit_error 兜底",
                    e
                );
            }
        }
    }

    /// 判断错误是否为认证/凭证类错误（API Key 无效、过期、余额不足等）。
    ///
    /// 此类错误重试同一模型毫无意义（同样的坏 Key 会再次失败），
    /// 应切换到能提供有效 Key 的备用提供商/模型（see try_model_recovery）。
    pub(super) fn is_auth_error(&self, msg: &str) -> bool {
        let m = msg.to_lowercase();
        m.contains("authorization")
            || msg.contains("401")
            || msg.contains("认证")
            || msg.contains("鉴权")
            || m.contains("api key")
            || msg.contains("apikey")
            || m.contains("unauthorized")
            || m.contains("authentication")
            || msg.contains("凭证")
            || msg.contains("余额")
            || (m.contains("invalid") && m.contains("key"))
            || m.contains("insufficient balance")
    }

    /// 判断错误是否为「模型/提供商连通性故障」（连接被拒/重置、DNS 失败、
    /// 网关 502/503/504、请求超时等）。
    ///
    /// 这类故障说明模型侧确实不可用：重试同一提供商通常无效，应当切换备用
    /// 模型兜底（与认证失败、HTTP 429 同级处理）。注意本函数只用于推理阶段
    /// 的错误（不是用户工具执行失败），避免把工具报错误判成模型故障。
    pub(super) fn is_model_connectivity_error(msg: &str) -> bool {
        let m = msg.to_lowercase();
        [
            "error sending request",
            "failed to connect",
            "connect error",
            "connection refused",
            "connection reset",
            "connection closed",
            "connection aborted",
            "connection error",
            "broken pipe",
            "unexpected eof",
            "dns",
            "failed to lookup address",
            "502",
            "503",
            "504",
            "bad gateway",
            "service unavailable",
            "gateway timeout",
            "upstream connect",
            "timed out",
            "timeout",
            "网络错误",
            "连接失败",
            "连接超时",
            "请求超时",
        ]
        .iter()
        .any(|p| m.contains(p))
    }

    /// 判断错误是否为「模型不可用」（模型不存在/未开通/不支持当前模型名）。
    ///
    /// 这类失败重试同一模型同样无效，应切到备用模型继续任务。
    pub(super) fn is_model_unavailable_error(&self, msg: &str) -> bool {
        let m = msg.to_lowercase();
        [
            "model not found",
            "model_not_found",
            "model does not exist",
            "unsupported model",
            "invalid model",
            "no such model",
            "model unavailable",
            "模型不存在",
            "模型不可用",
            "不支持该模型",
        ]
        .iter()
        .any(|p| m.contains(p))
    }

    /// 尝试因模型病态（超时/循环/认证失败等原因）进行模型恢复
    ///
    /// 当模型长时间无正文输出时（仅思考/工具调用），或单次推理直接抛错
    /// （如 API Key 认证失败），此方法按「让AI自行选择」的顺序链往后切换到
    /// 下一个尚未尝试的模型，然后继续执行。
    ///
    /// 链语义（用户 2026-10-31 明确要求）：链上配了多少个就按顺序切多少个，
    /// 一个都不跳过；走到链尾（兜底模型）仍不可用时回到链首继续，最多循环
    /// [`model_chain::MAX_MODEL_RECOVERY_ROUNDS`] 轮；轮次用尽则停止任务并报
    /// 「无可用模型」。
    ///
    /// # 返回
    /// - `true`: 已成功切换模型，应重置计数器并继续循环
    /// - `false`: 无法恢复（轮次耗尽或链上没有其他模型），应停止任务
    pub(super) async fn try_model_recovery(&mut self, reason: &str) -> bool {
        let current_model = self
            .last_inference_model
            .clone()
            .unwrap_or_else(|| self.model_name().to_string());

        if self.router.is_none() {
            return false;
        }

        // 链来源：优先「让AI自行选择」顺序链（`auto_select_candidates` 已把
        // 兜底模型排在末位）；没配这条链时才退回旧版 simple/complex 与
        // 提供商回退链拼一条等效链。
        let chain = {
            let router = self.router.as_ref().expect("router 已检查");
            let configured = router.auto_select_candidates();
            if !configured.is_empty() {
                configured
            } else {
                let config = router.router_config();
                let mut legacy: Vec<String> =
                    vec![config.simple_model.clone(), config.complex_model.clone()];
                legacy.extend_from_slice(router.fallback_models());
                let mut seen: Vec<String> = Vec::new();
                legacy.retain(|m| {
                    if m.trim().is_empty()
                        || m == crate::config::AUTO_MODEL_SELECT
                        || seen.iter().any(|s| s == m)
                    {
                        return false;
                    }
                    seen.push(m.clone());
                    true
                });
                legacy
            }
        };

        // 归一化与可用性判定都交给路由器，保证「链项（带 provider/ 前缀）」与
        // 「运行时记录的当前模型（裸名）」能被认成同一个模型。
        //
        // v1.0.592（2026-11-22 01:19 会话实证）：等值判定必须用**实际路由结果**
        // （resolve_provider_for_model → (提供商, 发给 API 的模型名)），不能只用
        // api_model_name 的字符串归一——聚合网关目录里混入带前缀的污染项
        // （magpie 目录同时含 raccoon/sn-qwen4-max-p 与 magpie/raccoon/sn-qwen4-max-p）
        // 时，认领优先的归一会把链项认成带前缀形态，与运行时裸名字符串不等，
        // 但真实路由剥前缀后落到**同一个提供商的同一个模型**：「切换到自身」
        // 毫无恢复效果，却把停滞计数清零，让无进展循环无限续命（实测连切 5 次、
        // 每次都报「顺序链第 1/3 轮」）。这里把假备选记为已试并继续找下一个。
        let route_key = |router: &sinocode_models::router::ModelRouter, m: &str| -> String {
            match router.resolve_provider_for_model(m) {
                Some((provider, bare)) => format!("{provider}\u{0}{bare}"),
                // 解析不出提供商时退回字符串归一（保守：只拦完全同名）
                None => router.api_model_name(m),
            }
        };
        // 假备选账本：advance_model_chain 的 tried 存 api_model_name 归一键，
        // 与真实路由键口径不同（污染目录里两者恰好不等，这正是假切换能反复
        // 被选中的原因）。假备选的归一键记入 fake_api_keys，每次 advance 前
        // 补进账本——回卷会清空 tried，只有跨轮保留的账本才能保证收敛。
        let mut fake_api_keys: Vec<String> = Vec::new();
        let mut tried = self.model_recovery_tried.clone();
        let mut round = self.model_recovery_round;
        let alt_model = loop {
            for k in &fake_api_keys {
                if !tried.contains(k) {
                    tried.push(k.clone());
                }
            }
            let advance = {
                let router = self.router.as_ref().expect("router 已检查");
                let api_name = |m: &str| router.api_model_name(m);
                let is_known = |m: &str| router.is_model_known(m);
                super::model_chain::advance_model_chain(
                    &chain,
                    &current_model,
                    &tried,
                    round,
                    &api_name,
                    &is_known,
                )
            };
            match advance {
                super::model_chain::ChainAdvance::Switch {
                    model,
                    tried: next_tried,
                    round: next_round,
                } => {
                    let (next_key, cur_key) = {
                        let router = self.router.as_ref().expect("router 已检查");
                        (route_key(router, &model), route_key(router, &current_model))
                    };
                    if next_key != cur_key {
                        tried = next_tried;
                        round = next_round;
                        break model;
                    }
                    warn!(
                        "模型恢复: 链上备选 {} 与当前模型 {} 实际路由到同一模型，跳过假切换",
                        model, current_model
                    );
                    tried = next_tried;
                    round = next_round;
                    // 假备选的归一键跨轮记账（advance 的 untried 按归一键判定），
                    // 回卷清空账本后也不会再次选中它，保证收敛。
                    let fake_api = {
                        let router = self.router.as_ref().expect("router 已检查");
                        router.api_model_name(&model)
                    };
                    if !fake_api_keys.contains(&fake_api) {
                        fake_api_keys.push(fake_api);
                    }
                }
                super::model_chain::ChainAdvance::Exhausted { round } => {
                    warn!(
                        "模型恢复: 顺序链已循环 {} 轮仍无可用模型，停止任务（原因：{}）",
                        round, reason
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(format!(
                            "⛔ 无可用模型：已按自动选择顺序链循环 {} 轮（含兜底模型），每次都失败（最后原因：{}），任务停止。",
                            round, reason
                        )))
                        .await;
                    return false;
                }
                super::model_chain::ChainAdvance::NoAlternative => {
                    warn!(
                        "模型恢复: 自动选择链上没有除当前模型之外的可用模型，停止任务（原因：{}）",
                        reason
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            "⛔ 无可用模型：自动选择顺序链未配置、或链上除当前模型外没有认识的候选，任务停止。".to_string(),
                        ))
                        .await;
                    return false;
                }
            }
        };

        // 写回轮转状态
        self.model_recovery_tried = tried;
        self.model_recovery_round = round;
        self.model_recovery_original_model = Some(current_model.clone());

        if let Some(ref mut router) = self.router {
            // 自动恢复不是用户显式选择：只写「先试这个模型」，不继承
            // 豁免冷却/钉住提供商的显式语义（否则恢复候选会打回刚失败的网关）。
            router.set_auto_recovery_override(Some(alt_model.clone()));
        }

        warn!(
            "模型恢复: 因{}，将模型从 {} 切换到 {}（第 {} 轮）",
            reason, current_model, alt_model, round
        );

        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(format!(
                "🔄 检测到模型 {} 出现异常（{}），自动切换到 {} 继续执行（顺序链第 {}/{} 轮）...",
                current_model,
                reason,
                alt_model,
                round,
                super::model_chain::MAX_MODEL_RECOVERY_ROUNDS
            )))
            .await;

        // 新模型是新的推进周期：旧模型累计的 Think-only 计数不能带过去，
        // 否则新模型可能下一轮就被推到第 13 轮上限直接失败。
        self.state.think_only_retries = 0;

        true
    }

    /// 获取模型提供商的 Arc 引用（用于会话分支）
    pub fn provider(&self) -> Arc<dyn ModelProvider> {
        self.provider.clone()
    }

    /// 获取工具执行器的 Arc 引用（用于会话分支）
    pub fn executor(&self) -> Arc<ToolExecutor> {
        self.executor.clone()
    }

    /// 设置检查点管理器
    ///
    /// 设置后，Agent Loop 在执行文件修改工具前会自动创建检查点。
    /// 同时将 CheckpointCallback 设置到 ToolExecutor 的上下文中，
    /// 使 ToolExecutor 在写操作前也能自动创建检查点。
    pub fn set_checkpoint_manager(&mut self, manager: CheckpointManager) {
        info!(
            "Agent Loop 已设置检查点管理器，已有检查点: {}",
            manager.checkpoint_count()
        );

        // 创建 CheckpointCallback 包装器并设置到 ToolExecutor 的上下文中
        let callback = Arc::new(crate::checkpoint::CheckpointCallbackWrapper::new(manager));
        self.set_checkpoint_callback(callback);
    }

    /// 设置共享的检查点回调（允许外部持有同一 Arc 以便 GUI 等上层访问）
    ///
    /// 与 `set_checkpoint_manager` 不同，此方法接受外部已创建的 `Arc<CheckpointCallbackWrapper>`，
    /// 使得调用方（如 GUI 的 AppState）可以持有同一引用，在 Agent 运行结束后仍能访问检查点。
    pub fn set_checkpoint_callback(
        &mut self,
        callback: Arc<crate::checkpoint::CheckpointCallbackWrapper>,
    ) {
        // 修复：使用 Arc<RwLock> 内部可变性设置回调，避免 Arc::get_mut 静默失败。
        // 此前当 ToolExecutor 的 Arc 引用计数 > 1 时，checkpoint_callback 无法设置，
        // 导致文件编辑检查点功能静默失效。
        {
            let executor_ref = self.executor.as_ref();
            let mut cb_guard = executor_ref
                .context()
                .checkpoint_callback
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *cb_guard = Some(callback.clone());
        }

        // 保存回调引用以便 rewind 等操作
        self.checkpoint_callback = Some(callback);
    }

    /// 获取检查点回调的 Arc 引用（用于外部共享访问）
    ///
    /// 返回 `Option<Arc<CheckpointCallbackWrapper>>`，调用方可持有该 Arc
    /// 在 Agent 运行结束后继续访问检查点（如列出、对比、回滚）。
    pub fn checkpoint_callback_arc(
        &self,
    ) -> Option<Arc<crate::checkpoint::CheckpointCallbackWrapper>> {
        self.checkpoint_callback.clone()
    }

    /// 获取检查点管理器引用（如果存在）
    ///
    /// CheckpointManager 内部已使用 Mutex 保护可变状态，返回 Arc 后可直接调用其方法。
    pub fn checkpoint_manager(&self) -> Option<Arc<CheckpointManager>> {
        self.checkpoint_callback
            .as_ref()
            .map(|callback| callback.manager())
    }

    /// 获取检查点数量（同步方法）
    pub fn checkpoint_count(&self) -> usize {
        self.checkpoint_callback
            .as_ref()
            .map(|cb| cb.checkpoint_count())
            .unwrap_or(0)
    }

    /// 获取检查点列表快照（同步方法）
    pub fn list_checkpoints_snapshot(&self) -> Vec<crate::checkpoint::CheckpointMeta> {
        self.checkpoint_callback
            .as_ref()
            .map(|cb| cb.list_checkpoints_snapshot())
            .unwrap_or_default()
    }

    /// 获取检查点回调引用（如果存在）
    pub fn checkpoint_callback(
        &self,
    ) -> Option<&Arc<crate::checkpoint::CheckpointCallbackWrapper>> {
        self.checkpoint_callback.as_ref()
    }

    /// 设置子代理管理器
    ///
    /// 设置后，Agent Loop 可以通过 Task 工具启动子代理执行任务。
    ///
    /// v1.0.670：注入前按 `agent_effort_level` 重算并发度（与 CLI `repl/setup.rs`
    /// 的装配口径一致）。此前并发度完全由宿主各自设置：core 只在
    /// `set_agent_effort_level` 里联动，宿主先注入 manager 再从 config 设置努力级别时
    /// （GUI 每轮重建 AgentLoop 正是这个顺序）它永远不会被调用；GUI 又自己手抄了一张
    /// Fast1/Normal3/High|Ultra4 的表覆盖共享 AtomicUsize，与 core 承诺的
    /// Normal4/High8/Ultra12 脱节。2026-12-19 10:40 会话因此出现「已派出 4 个子代理」
    /// 之后同一批次又被判「并发上限 3 个」。收敛到唯一策略函数后两处不会再漂移。
    pub fn set_subagent_manager(&mut self, manager: Arc<SubagentManager>) {
        info!("Agent Loop 已设置子代理管理器");
        let level = self.agent_effort_level().clone();
        let resolved = crate::subagent::resolve_parallel_concurrency(
            level.clone(),
            Some(crate::perf::current_tier()),
        );
        manager.set_max_concurrent(resolved);
        debug!(
            "子代理并发度随努力级别 {:?} 解析为 {}（当前性能档位 {:?}）",
            level,
            resolved,
            crate::perf::current_tier()
        );
        self.subagent_manager = Some(manager);
    }

    /// 获取子代理管理器引用（如果存在）
    pub fn subagent_manager(&self) -> Option<&Arc<SubagentManager>> {
        self.subagent_manager.as_ref()
    }

    /// 注入宿主共享的定时任务调度器（REPL 空闲泵 ↔ AgentLoop 工具同一实例）。
    pub fn set_scheduler(&mut self, scheduler: crate::scheduler::SharedTaskScheduler) {
        info!("Agent Loop 已接入共享定时任务调度器");
        self.scheduler = Some(scheduler);
    }

    /// 是否已接入调度器（工具在无调度器宿主里应优雅失败）。
    pub fn has_scheduler(&self) -> bool {
        self.scheduler.is_some()
    }

    /// 设置 Hook 管理器
    ///
    /// 设置后，Agent Loop 会在关键生命周期点（用户提交、工具执行前后、压缩前）
    /// 触发对应的 Hooks。
    pub fn set_hook_manager(&mut self, manager: Arc<tokio::sync::RwLock<HookManager>>) {
        info!("Agent Loop 已设置 Hook 管理器");
        self.state.hook_manager = Some(manager);
    }
}
