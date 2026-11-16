// =============================================================================
// SinoCode Core - Agent Loop: 状态机
// =============================================================================

use super::*;

impl AgentLoop {
    // =========================================================================
    // 状态转换核心方法
    // =========================================================================

    /// 处理事件并执行状态转换
    ///
    /// 这是 Agent Loop 的核心方法。根据当前状态和传入事件，
    /// 决定下一个状态并执行相应的操作。
    ///
    /// # 参数
    /// - `event`: 触发状态转换的事件
    ///
    /// # 返回
    /// - `Ok(AgentState)`: 转换后的新状态
    /// - `Err(CoreError)`: 状态转换失败
    pub async fn handle_event(&mut self, event: AgentEvent) -> CoreResult<AgentState> {
        trace!("状态转换: {:?} + {:?} → ?", self.state.state, event);

        // 检查迭代次数限制
        //
        // maxSteps 机制：达到最大迭代次数时不直接报错
        // 而是给模型最后一次收尾机会（仅第一次触发时）。
        if self.state.iteration >= self.config.max_iterations && !self.state.state.is_terminal() {
            if !self.state.max_iterations_nudge_injected {
                warn!(
                    "达到最大迭代次数限制: {}，注入收尾提示让模型总结",
                    self.config.max_iterations
                );
                self.state.max_iterations_nudge_injected = true;
                // 注入收尾提示
                let nudge = format!(
                    "你已达到最大迭代次数（{}轮），请立即收尾。{} 不要再调用工具。",
                    self.config.max_iterations, TASK_SUMMARY_INSTRUCTION
                );
                // user_injected：收尾提示是引擎注入，前端展示层按标记过滤，
                // 不渲染成用户气泡、不计入展示下标
                self.messages.push(ChatMessage::user_injected(&nudge));
                // 回到 BuildingPrompt 让模型生成最终回复
                self.transition_to(AgentState::BuildingPrompt, None);
                return Ok(AgentState::BuildingPrompt);
            } else {
                warn!(
                    "达到最大迭代次数限制且已注入过收尾提示: {}",
                    self.config.max_iterations
                );
                self.transition_to(AgentState::Error, Some("达到最大迭代次数".to_string()));
                return Ok(AgentState::Error);
            }
        }

        let new_state = match (self.state.state, &event) {
            // ── IDLE 状态转换 ──
            (AgentState::Idle, AgentEvent::UserMessage(_)) => {
                self.state.waiting_for_user = false;
                AgentState::BuildingPrompt
            }
            (AgentState::Idle, AgentEvent::Reset) => {
                self.reset();
                AgentState::Idle
            }

            // ── BUILDING_PROMPT 状态转换 ──
            (AgentState::BuildingPrompt, AgentEvent::PromptBuilt) => AgentState::Inferring,
            (AgentState::BuildingPrompt, AgentEvent::CompactionNeeded) => AgentState::Compacting,
            (AgentState::BuildingPrompt, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── INFERRING 状态转换 ──
            (AgentState::Inferring, AgentEvent::InferenceComplete) => AgentState::Deciding,
            (AgentState::Inferring, AgentEvent::Timeout) => {
                self.state.error_message = Some("推理超时".to_string());
                AgentState::Error
            }
            (AgentState::Inferring, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }
            (AgentState::Inferring, AgentEvent::UserInterrupt) => {
                info!("用户中断推理");
                AgentState::Idle
            }

            // ── DECIDING 状态转换 ──
            (AgentState::Deciding, AgentEvent::ToolCallRequested) => AgentState::Executing,
            (AgentState::Deciding, AgentEvent::FinalResponse) => AgentState::Responding,
            (AgentState::Deciding, AgentEvent::CompactionNeeded) => AgentState::Compacting,
            (AgentState::Deciding, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── EXECUTING 状态转换 ──
            (AgentState::Executing, AgentEvent::ToolExecutionComplete) => {
                self.state.iteration += 1;
                AgentState::BuildingPrompt
            }
            (AgentState::Executing, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── RESPONDING 状态转换 ──
            (AgentState::Responding, AgentEvent::UserMessage(_)) => {
                self.state.waiting_for_user = false;
                AgentState::BuildingPrompt
            }
            (AgentState::Responding, AgentEvent::FinalResponse) => {
                self.state.waiting_for_user = true;
                AgentState::Idle
            }
            (AgentState::Responding, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }
            (AgentState::Responding, _) => {
                self.state.waiting_for_user = true;
                AgentState::Idle
            }

            // ── WAITING_APPROVAL 状态转换 ──
            (AgentState::WaitingApproval, AgentEvent::UserApproved) => AgentState::Executing,
            (AgentState::WaitingApproval, AgentEvent::UserRejected) => {
                info!("用户拒绝操作，进入执行步骤以添加拒绝反馈");
                // 不再转到 Idle 终止循环，而是转到 Executing
                // step_execute 会为被拒绝的工具添加反馈消息，然后回到 BuildingPrompt
                AgentState::Executing
            }
            (AgentState::WaitingApproval, AgentEvent::Timeout) => {
                info!("等待审批超时，自动拒绝");
                // 同样转到 Executing 以添加拒绝反馈
                AgentState::Executing
            }

            // ── COMPACTING 状态转换 ──
            (AgentState::Compacting, AgentEvent::CompactionComplete) => AgentState::BuildingPrompt,
            (AgentState::Compacting, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── ERROR 状态转换 ──
            (AgentState::Error, AgentEvent::Reset) => {
                self.reset();
                AgentState::Idle
            }
            (AgentState::Error, AgentEvent::UserMessage(_)) => {
                // 从错误中恢复，继续处理用户消息
                self.state.error_message = None;
                AgentState::BuildingPrompt
            }

            // ── 全局事件处理 ──
            (_, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }
            (_, AgentEvent::UserInterrupt) if self.state.state.is_interruptible() => {
                info!("用户中断当前操作");
                AgentState::Idle
            }

            // ── 容错处理：未预期的状态/事件组合 ──
            // 不再返回错误终止 Agent 循环，而是记录警告并保持当前状态继续运行。
            // 这样可以避免因单个意外事件导致整个任务执行中断。
            (from, event) => {
                warn!(
                    "未预期的状态转换: {:?} + {:?}，保持当前状态继续运行",
                    from, event
                );
                self.state.state
            }
        };

        // 执行状态转换
        self.transition_to(new_state, None);
        info!(
            "状态转换完成: {:?} → {:?}, 迭代={}",
            self.state.previous_state, new_state, self.state.iteration
        );
        Ok(new_state)
    }

    // =========================================================================
    // 内部辅助方法
    // =========================================================================

    /// 执行状态转换
    pub(super) fn transition_to(&mut self, new_state: AgentState, error_msg: Option<String>) {
        trace!(
            "状态转换: {:?} → {:?} (迭代: {})",
            self.state.state,
            new_state,
            self.state.iteration
        );

        self.state.previous_state = Some(self.state.state);
        self.state.state = new_state;

        if let Some(msg) = error_msg {
            self.state.error_message = Some(msg);
        }

        // 进入新状态时的处理
        match new_state {
            AgentState::Idle => {
                self.state.waiting_for_user = true;
            }
            AgentState::Error => {
                warn!("Agent 进入错误状态: {:?}", self.state.error_message);
                // R13-F13: 重置压缩计数器，避免错误恢复后首次压缩即触发强制截断
                self.state.consecutive_compactions = 0;
            }
            _ => {}
        }
    }

    /// 发送工具调用失败完成事件（v1.0.384：补齐所有"发了 Started 却跳过执行"
    /// 分支的配对事件，避免前端工具卡片永久转圈）。
    ///
    /// 前端对无对应 Started 的 Finished 做安全忽略（按 call_id 查不到卡片即跳过，
    /// pendingToolCalls 计数也有 Math::max(0, n-1) 钳制），因此预检查阶段（尚未
    /// 发送 Started）的拒绝调用此方法也无副作用。
    pub(super) async fn emit_tool_finished_failed(
        &self,
        call_id: &str,
        tool_name: &str,
        error_message: impl Into<String>,
        recoverable: bool,
    ) {
        let msg = error_message.into();
        let _ = self
            .event_tx
            .send(AgentStreamEvent::ToolCallFinished {
                call_id: call_id.to_string(),
                tool_name: tool_name.to_string(),
                success: false,
                duration_ms: 0,
                // v1.0.511：截断必须留痕（截断标记），否则半截路径会被误读为
                // 「锚点本身算错了」——见 truncate_error_message 的会话实证注释。
                error_message: Some(truncate_error_message(&msg, 200)),
                recoverable,
            })
            .await;
    }

    /// 发送工具调用成功完成事件（用于同轮只读去重等"未实际执行但已有等价结果"
    /// 的跳过分支；工具未失败，前端以中性/成功态停止转圈，不显示红色错误）。
    pub(super) async fn emit_tool_finished_ok(&self, call_id: &str, tool_name: &str) {
        let _ = self
            .event_tx
            .send(AgentStreamEvent::ToolCallFinished {
                call_id: call_id.to_string(),
                tool_name: tool_name.to_string(),
                success: true,
                duration_ms: 0,
                error_message: None,
                recoverable: false,
            })
            .await;
    }

    /// 当断路器处于 Open 状态时，拒绝单个工具调用并记录失败反馈
    pub(super) async fn reject_tool_call_circuit_open(&mut self, tc: &ToolCall) {
        warn!("断路器处于 Open 状态，拒绝执行工具: {}", tc.function.name);
        let error_msg = "断路器处于 Open 状态，请稍后重试".to_string();

        let _ = self
            .event_tx
            .send(AgentStreamEvent::ToolCallFinished {
                call_id: tc.id.clone(),
                tool_name: tc.function.name.clone(),
                success: false,
                duration_ms: 0,
                error_message: Some(error_msg.clone()),
                // 断路器瞬时拒绝：可恢复，提示稍后重试
                recoverable: true,
            })
            .await;
        let error_feedback = format!("工具执行失败: {}", error_msg);
        self.messages
            .push(ChatMessage::tool_result(&tc.id, &error_feedback));

        self.log_entry(LogEntry::ToolResult {
            tool_call_id: tc.id.clone(),
            tool_name: tc.function.name.clone(),
            content: error_feedback,
            success: false,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });
    }

    /// 重置 Agent 到初始状态
    pub(super) fn reset(&mut self) {
        info!("重置 Agent Loop");
        let mut circuit_breaker = std::mem::take(&mut self.state.circuit_breaker);
        circuit_breaker.reset();
        self.state = AgentLoopState {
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
            circuit_breaker,
            hook_manager: self.state.hook_manager.clone(),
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
            token_anchor: self.state.token_anchor.clone(),
        };
        self.last_system_build = None;
        self.last_tier1_hash = 0;
    }
}
