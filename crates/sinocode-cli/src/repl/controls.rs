// =============================================================================
// SinoCode CLI - REPL 模型、计划与思考控制
// =============================================================================

use super::*;

impl ReplSession {
    /// 切换模型
    ///
    /// 支持切换到路由器中注册的任何模型。
    /// 切换模型后，AgentLoop 将被重建以使用新的提供商。
    pub(crate) fn switch_model(&mut self, raw_model: &str) -> anyhow::Result<()> {
        // 容错：自动去除用户误加的前导短横与空白（如 `--minimax-m2.5` → `minimax-m2.5`）
        let trimmed = raw_model.trim();
        let stripped = trimmed.trim_start_matches('-').trim();
        let corrected = stripped.len() != trimmed.len();
        let model_name = stripped;

        // 检查模型是否在路由器的某个提供商中可用
        let mut found = false;
        for provider_name in self.router.list_providers() {
            if let Some(models) = self.router.list_models(provider_name) {
                if models.contains(&model_name.to_string()) {
                    found = true;
                    break;
                }
            }
        }

        if corrected {
            println!("已移除模型名前的多余符号 \"-\"，实际切换为: {}", model_name);
        }

        if found {
            self.current_model = model_name.to_string();
            // 同时设置路由器的用户覆盖，确保路由到该模型
            self.router.set_user_override(Some(model_name.to_string()));
            println!("已切换模型到: {}", model_name);
        } else {
            // 即使不在列表中也允许切换（可能是自定义模型），但未知名会让之后
            // 每轮推理都失败——先确认再切，避免手滑输入错误名称后反复排错
            if !crate::tty_enabled() {
                anyhow::bail!(
                    "模型 '{}' 不在任何提供商的可用列表中。非交互式环境不切换未知模型名；\
                     如确要切换请先在交互模式确认",
                    model_name
                );
            }
            print!(
                "⚠️  模型 '{}' 不在任何提供商的可用列表中，切换后每轮推理都会失败。确认切换？[y/N] ",
                model_name
            );
            use std::io::Write as _;
            let _ = std::io::stdout().flush();
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
                println!("已取消切换，保持当前模型");
                return Ok(());
            }
            self.current_model = model_name.to_string();
            self.router.set_user_override(Some(model_name.to_string()));
            println!(
                "已切换模型到: {} ⚠️（该模型名不在任何提供商的可用列表中，若调用失败请用 /models 确认正确名称）",
                model_name
            );
        }

        // 尝试重建 AgentLoop 以使用新的模型提供商
        self.rebuild_agent_loop();

        Ok(())
    }

    /// 把沙箱守卫挂到 AgentLoop（初始创建 / 重建 / 批量子任务三处共用）
    ///
    /// AgentLoop 的沙箱检查在 `process_tool_calls` 执行前跑（与 GUI 同一管线）；
    /// 每次**重建**都会换掉整个引擎，漏挂一次沙箱就静默失效。
    pub(crate) fn attach_sandbox_guard(&self, agent_loop: &mut sinocode_core::agent::AgentLoop) {
        if let Some(ref g) = self.sandbox_guard {
            agent_loop.set_sandbox_guard(g.clone());
        }
    }

    /// 重建 AgentLoop
    ///
    /// 在模型切换或配置变更后调用，尝试用当前路由器状态重建 AgentLoop。
    /// 重建成功后，将现有对话历史同步到新的 AgentLoop。
    /// 如果重建失败，AgentLoop 将被设为 None，降级为简化循环。
    pub(crate) fn rebuild_agent_loop(&mut self) {
        // 重建前先取旧引擎的上下文快照：重建会换掉整个 ContextManager，
        // 不搬运的话压缩历史（压缩摘要 / 分层摘要树 / 压缩次数）随重建丢失。
        let carried_snapshot = self
            .agent_loop
            .as_ref()
            .map(|al| al.create_context_snapshot());
        // /goal 注册的目标条件同样随重建丢失（新引擎是全新 GoalEvaluator），
        // 与压缩快照一起搬运，否则 /model 切换后 Gate 收尾仲裁静默失效。
        let carried_goal = self
            .agent_loop
            .as_ref()
            .and_then(|al| al.goal_condition().cloned());
        let carried_goal_cleared = self
            .agent_loop
            .as_ref()
            .is_some_and(|al| al.goal_restore_suppressed());
        // 引擎归一 B2：重建同样必须带上 hook_manager（漏挂 = /model 切换后
        // Gate deny/modify 静默失效）。plugin_runtime 是 std::sync::RwLock，
        // try_read 失败时退回空管理器，不让重建因瞬时写锁直接失败。
        let hook_manager = self
            .plugin_runtime
            .try_read()
            .map(|rt| rt.hook_manager().clone())
            .unwrap_or_else(|_| Arc::new(RwLock::new(sinocode_plugins::hooks::HookManager::new())));
        match Self::try_create_agent_loop_with_reason(
            &self.router,
            &self.executor,
            &self.agent_cfg,
            self.plan_mode,
            self.max_tool_iterations,
            self.context_window,
            hook_manager,
        ) {
            Ok(mut new_agent_loop) => {
                // v1.0.405：重建后重新注入子代理管理器（注册表层共享无需重注册）
                if let Some(ref mgr) = self.subagent_manager {
                    new_agent_loop.set_subagent_manager(mgr.clone());
                }
                // 定时任务调度器随重建回灌：模型登记的任务必须仍能被执行泵触发。
                new_agent_loop.set_scheduler(self.scheduler.clone());
                // 沙箱守卫随重建回灌（漏挂 = /model 切换后沙箱静默失效）
                self.attach_sandbox_guard(&mut new_agent_loop);
                // 盲区 ③ 补齐：重建后的新引擎此前不带项目根——AGENTS.md 项目
                // 指令、任务树、技术栈检测全部丢失，/model 切换后模型失忆项目
                // 约定。进程级 project_context_cache 命中时这次只 stat 不重读盘。
                {
                    let project_dir = std::fs::canonicalize(&self.project_dir)
                        .unwrap_or_else(|_| self.project_dir.clone());
                    new_agent_loop.set_project_root(project_dir);
                }
                // R-FIX-2026-10-12（CLI 补齐）：重建后回灌对话历史——
                // run_single 只接收本轮 prompt，循环内历史存于 AgentLoop 内部状态；
                // 此前仅 --resume 路径调用 set_messages，/model /style 切换重建后
                // 模型丢失全部上文（GUI 切模型是保留历史的，行为不一致）
                new_agent_loop.set_messages(self.messages.clone());
                // R-FIX-2026-10-26（CLI 补齐）：把压缩历史搬进新引擎，
                // 并重新安装快照槽（重建后引擎仍需随运行更新快照）。
                if let Some(ref snapshot) = carried_snapshot {
                    new_agent_loop.restore_from_context_snapshot(snapshot);
                }
                new_agent_loop.set_context_snapshot_store(self.context_snapshot.clone());
                // 回灌 /goal 目标条件（GoalCondition: Clone）
                if let Some(goal) = carried_goal {
                    new_agent_loop.set_goal_condition(goal);
                } else if carried_goal_cleared {
                    // `/goal clear` 是显式墓碑：重建后不能让旧 create_goal 历史复活。
                    new_agent_loop.clear_goal_condition();
                }
                self.approval_tx = new_agent_loop.approval_sender();
                self.agent_loop = Some(new_agent_loop);
                println!("[AgentLoop] 核心引擎已重建");
            }
            Err(reason) => {
                self.agent_loop = None;
                self.approval_tx = None;
                println!("[AgentLoop] 核心引擎重建失败，将使用简化循环");
                println!("[AgentLoop] 原因: {}", reason);
            }
        }
    }

    /// 列出所有可用模型
    pub(crate) fn list_available_models(&self) {
        println!("可用模型:");
        for provider_name in self.router.list_providers() {
            println!("  [{}]", provider_name);
            if let Some(models) = self.router.list_models(provider_name) {
                for model in models {
                    let marker = if *model == self.current_model {
                        " ← 当前"
                    } else {
                        ""
                    };
                    println!("    - {}{}", model, marker);
                }
            }
        }
    }

    /// 切换 Plan 模式
    pub(crate) fn toggle_plan_mode(&mut self) {
        self.plan_mode = !self.plan_mode;
        // 直接通过 Arc<RwLock<bool>> 写入，避免 Arc::get_mut 在引用计数 > 1 时静默失败
        *self
            .executor
            .context()
            .plan_mode
            .write()
            .unwrap_or_else(|e| e.into_inner()) = self.plan_mode;
        // 重建 AgentLoop 以同步 Plan Mode 配置
        // （AgentLoop 没有 set_plan_mode 方法，需要重建）
        self.rebuild_agent_loop();
        if self.plan_mode {
            println!("Plan 模式: 已启用（只读模式，不允许修改文件）");
        } else {
            println!("Plan 模式: 已关闭");
        }
    }

    /// 批准当前计划，逐步执行计划步骤
    pub(crate) async fn approve_plan(&mut self) -> anyhow::Result<()> {
        if self.planned_steps.is_empty() {
            println!("当前没有待审批的计划");
            return Ok(());
        }

        let steps_count = self.planned_steps.len();
        println!("✅ 批准计划，共 {} 个步骤", steps_count);

        // 临时退出 plan mode 执行计划
        self.plan_mode = false;
        *self
            .executor
            .context()
            .plan_mode
            .write()
            .unwrap_or_else(|e| e.into_inner()) = false;

        for (i, step) in self.planned_steps.drain(..).enumerate() {
            println!(
                "\n[{}/{}] 执行: {} (风险: {})",
                i + 1,
                steps_count,
                step.tool_name,
                step.risk_level
            );

            // 参数 JSON 损坏时跳过该步骤，不能带空对象盲执行
            let args: serde_json::Value = match serde_json::from_str(&step.args) {
                Ok(v) => v,
                Err(e) => {
                    println!("  ❌ 参数 JSON 解析失败，跳过该步骤: {}", e);
                    continue;
                }
            };

            let result = self.executor.execute(&step.tool_name, &args).await;

            match result {
                Ok(exec_result) => {
                    if exec_result.success {
                        println!(
                            "  ✅ 成功 (耗时: {:.1}s)",
                            exec_result.duration_ms as f64 / 1000.0
                        );
                    } else {
                        println!(
                            "  ❌ 失败: {}",
                            exec_result.error.as_deref().unwrap_or("未知错误")
                        );
                    }
                }
                Err(e) => {
                    println!("  ❌ 执行错误: {}", e);
                }
            }
        }

        // 恢复 plan mode
        self.plan_mode = true;
        *self
            .executor
            .context()
            .plan_mode
            .write()
            .unwrap_or_else(|e| e.into_inner()) = true;

        println!("\n计划执行完毕");
        Ok(())
    }

    /// 拒绝当前计划，清空计划步骤
    pub(crate) fn reject_plan(&mut self) {
        if self.planned_steps.is_empty() {
            println!("当前没有待审批的计划");
            return;
        }

        let count = self.planned_steps.len();
        self.planned_steps.clear();
        println!("❌ 已拒绝计划，清空 {} 个步骤", count);
    }

    /// 显示当前计划
    pub(crate) fn show_plan(&self) {
        if self.planned_steps.is_empty() {
            println!("当前没有待审批的计划");
            return;
        }

        println!("📋 当前计划 (共 {} 个步骤):", self.planned_steps.len());
        println!("{}", "─".repeat(60));
        for (i, step) in self.planned_steps.iter().enumerate() {
            println!(
                "  {}. {} (风险: {})",
                i + 1,
                step.tool_name,
                step.risk_level
            );
            println!("     参数: {}", truncate_str(&step.args, 100));
        }
        println!("{}", "─".repeat(60));
        println!("使用 /approve 批准执行，/reject 拒绝计划");
    }

    /// 切换扩展思考模式（`/think` 无参）
    ///
    /// 双向管理两条通道（与 `/think <level>` 同一口径）：
    ///   关 → 开 = 自动档（清除显式定档，按任务难度定预算）；
    ///   开 → 关 = off（双通道全关：extended_thinking 关闭 + 推理强度覆盖置
    ///   `Some(None)` 显式关闭档）。
    ///
    /// 显式定档请用 `/think <level>`。
    pub(crate) fn toggle_thinking(&mut self) {
        if self.extended_thinking.enabled {
            // 开 → 关（off）：两条通道全关。
            self.extended_thinking.enabled = false;
            self.extended_thinking.budget_tokens = None;
            self.agent_cfg.reasoning_effort_override =
                Some(sinocode_models::reasoning_effort::ReasoningEffort::None);
            if let Some(ref mut al) = self.agent_loop {
                al.set_effort_level(EffortLevel::None);
                al.set_reasoning_effort_override(Some(
                    sinocode_models::reasoning_effort::ReasoningEffort::None,
                ));
            }
            println!("思考: 已关闭（off，含 OpenAI 系推理强度通道）");
        } else {
            // 关 → 开 = 自动档：清除显式定档，按任务难度定预算。
            self.extended_thinking.enabled = true;
            self.extended_thinking.budget_tokens = None;
            self.agent_cfg.reasoning_effort_override = None;
            if let Some(ref mut al) = self.agent_loop {
                al.set_effort_level(self.extended_thinking.effort_level.clone());
                al.set_reasoning_effort_override(None);
            }
            println!("思考: 已启用（自动档，按任务难度定预算；显式定档用 /think <level>）");
        }
    }

    /// 设置思考强度（v1.0.647 五档；v1.0.650 增 xhigh：off / auto / low / medium / high / xhigh）
    ///
    /// 双通道写入，与 GUI `set_thinking_strength` 同一口径：
    ///   1. `agent_cfg.reasoning_effort_override`（`None` = auto，`Some(None)` = off）
    ///      ——OpenAI 系 / 聚合网关 / custom 走 `reasoning_effort` 字段；
    ///   2. `extended_thinking`（本会话字段 + 运行时 AgentLoop）——
    ///      Anthropic 系走 `thinking.budget_tokens` 字段。
    ///
    /// 通道 1 写进 `self.agent_cfg` 后，AgentLoop 重建（/model 切换）自动携带，
    /// 不重建也会同步进当前运行时引擎，立即生效。
    pub(crate) fn set_effort_level(&mut self, level: &str) {
        let lowered = level.to_lowercase();
        // auto/default/reset：清除推理强度覆盖，扩展思考回到按任务难度自动定档。
        if matches!(lowered.as_str(), "auto" | "default" | "reset") {
            self.agent_cfg.reasoning_effort_override = None;
            self.extended_thinking.enabled = true;
            self.extended_thinking.effort_level = EffortLevel::Medium;
            self.extended_thinking.budget_tokens = None;
            if let Some(ref mut al) = self.agent_loop {
                al.set_reasoning_effort_override(None);
                al.set_effort_level(EffortLevel::Medium);
            }
            println!("思考强度: 自动（清除显式定档，跟随 effort level 映射，按任务难度自动定档）");
            return;
        }

        // 主六档 off/auto/low/medium/high/xhigh + 扩展档位 minimal/max
        // （`ReasoningEffort::from_str` 全阶梯，REPL 比 GUI 入口多两档）。
        let strength = match lowered.as_str() {
            "off" | "none" | "no" => sinocode_models::reasoning_effort::ReasoningEffort::None,
            "minimal" => sinocode_models::reasoning_effort::ReasoningEffort::Minimal,
            "low" => sinocode_models::reasoning_effort::ReasoningEffort::Low,
            "medium" | "med" => sinocode_models::reasoning_effort::ReasoningEffort::Medium,
            "high" => sinocode_models::reasoning_effort::ReasoningEffort::High,
            "xhigh" | "x-high" => sinocode_models::reasoning_effort::ReasoningEffort::Xhigh,
            "extreme" | "max" => sinocode_models::reasoning_effort::ReasoningEffort::Max,
            _ => {
                println!(
                    "未知思考强度: {}。可选: off, auto, low, medium, high, xhigh（扩展: minimal, max）",
                    level
                );
                return;
            }
        };

        // 扩展思考通道的档位映射（EffortLevel 阶梯 None/Low/Medium/High/XHigh；
        // off → 关闭扩展思考，其余 → 打开并同步派生预算）。
        let effort = match strength {
            sinocode_models::reasoning_effort::ReasoningEffort::None => EffortLevel::None,
            sinocode_models::reasoning_effort::ReasoningEffort::Minimal
            | sinocode_models::reasoning_effort::ReasoningEffort::Low => EffortLevel::Low,
            sinocode_models::reasoning_effort::ReasoningEffort::Medium => EffortLevel::Medium,
            sinocode_models::reasoning_effort::ReasoningEffort::High
            | sinocode_models::reasoning_effort::ReasoningEffort::Max => EffortLevel::High,
            sinocode_models::reasoning_effort::ReasoningEffort::Xhigh => EffortLevel::XHigh,
        };

        self.agent_cfg.reasoning_effort_override = Some(strength);
        self.extended_thinking.effort_level = effort.clone();
        self.extended_thinking.enabled =
            strength != sinocode_models::reasoning_effort::ReasoningEffort::None;
        self.extended_thinking.budget_tokens = if self.extended_thinking.enabled {
            Some(ExtendedThinkingConfig::default_budget_for_level(&effort))
        } else {
            None
        };
        // 同步到运行时 AgentLoop（两条通道都写）
        if let Some(ref mut al) = self.agent_loop {
            al.set_reasoning_effort_override(Some(strength));
            al.set_effort_level(effort.clone());
        }
        println!(
            "思考强度已设置为: {}（扩展思考档位: {:?}），下一条消息生效",
            lowered, effort
        );
    }

    /// 设置 Agent 努力级别（Velocity 模式）
    ///
    /// 对标 /fast、normal、/xhigh 和 Ultra Code。
    pub(crate) fn set_agent_effort_level(&mut self, level: &str) {
        let effort = match level.to_lowercase().as_str() {
            "fast" => AgentEffortLevel::Fast,
            "normal" | "default" => AgentEffortLevel::Normal,
            "high" | "xhigh" | "x-high" => AgentEffortLevel::High,
            "ultra" => AgentEffortLevel::Ultra,
            _ => {
                println!("未知努力级别: {}。可选: fast, normal, high, ultra", level);
                return;
            }
        };
        self.agent_effort_level = effort.clone();
        // 同步到 AgentLoop
        if let Some(ref mut al) = self.agent_loop {
            al.set_agent_effort_level(effort);
        }
        println!(
            "努力级别已设置为: {} ({})",
            self.agent_effort_level,
            self.agent_effort_level.model_suffix()
        );
    }

    /// 手动压缩上下文
    pub(crate) fn compact_context(&mut self) {
        let msg_count = self.messages.len();
        if msg_count <= 6 {
            println!("对话历史较短 ({} 条消息)，无需压缩", msg_count);
            return;
        }

        // 简化压缩：保留系统消息 + 最近 4 条消息
        let system_msgs: Vec<ChatMessage> = self
            .messages
            .iter()
            .filter(|m| m.role == "system")
            .cloned()
            .collect();

        let recent_msgs: Vec<ChatMessage> = self
            .messages
            .iter()
            .rev()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();

        // 用饱和减法：系统消息与最近 4 条可能重叠/总和超过总数
        // （如 7 条消息中有 6 条 system），直接相减会 usize 下溢 panic。
        let compacted_count = msg_count
            .saturating_sub(system_msgs.len())
            .saturating_sub(recent_msgs.len());
        self.messages = system_msgs;
        self.messages.push(ChatMessage::system(format!(
            "[上下文摘要] 已压缩 {} 条早期消息",
            compacted_count
        )));
        self.messages.extend(recent_msgs);

        println!(
            "上下文已压缩: {} → {} 条消息",
            msg_count,
            self.messages.len()
        );
    }

    /// 读取当前上下文快照（会话落盘用，R-FIX-2026-10-26）
    ///
    /// 优先取 AgentLoop 实时状态（最新，含压缩摘要与分层摘要树）；
    /// 引擎不可用时（降级简化循环 / 重建失败）回退共享槽里的最后已知快照。
    pub(crate) async fn current_context_snapshot(
        &self,
    ) -> Option<sinocode_core::context::ContextSnapshot> {
        let live = self
            .agent_loop
            .as_ref()
            .map(|al| al.create_context_snapshot());
        let slot = self.context_snapshot.read().await.clone();
        live.or(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 上下文快照回退契约（CLI 补齐 GUI 同款接线，R-FIX-2026-10-26）
    ///
    /// 引擎缺席时（未配置 provider → 降级简化循环 / 引擎重建失败），
    /// 保存路径必须回退到共享槽里的最后已知快照；否则落盘会把压缩历史写空，
    /// 下次 `--resume` 恢复出来的会话压缩信息全丢。
    #[tokio::test]
    async fn current_context_snapshot_falls_back_to_slot_without_engine() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let plugin_runtime = Arc::new(RwLock::new(PluginRuntime::empty(root.clone())));
        let session = ReplSession::new(
            ModelRouter::new(),
            executor,
            "test-model".to_string(),
            false,
            root,
            4,
            plugin_runtime,
            false,
            32_000,
            AgentLoopConfig::default(),
            None,
        );
        assert!(
            session.agent_loop.is_none(),
            "未配置 provider 时不应有引擎，测试前提不成立"
        );

        let snapshot = sinocode_core::context::ContextSnapshot {
            compacted_summary: Some("早期对话摘要".to_string()),
            compaction_count: 2,
            summary_hierarchy: vec!["第 1 层摘要".to_string()],
            ..Default::default()
        };
        *session.context_snapshot.write().await = Some(snapshot.clone());

        let got = session
            .current_context_snapshot()
            .await
            .expect("引擎缺席时应回退到共享槽的快照");
        assert_eq!(got.compaction_count, 2, "回退快照应带压缩次数");
        assert_eq!(
            got.compacted_summary.as_deref(),
            Some("早期对话摘要"),
            "回退快照应带压缩摘要"
        );
        assert_eq!(
            got.summary_hierarchy, snapshot.summary_hierarchy,
            "回退快照应带分层摘要树"
        );
    }
}
