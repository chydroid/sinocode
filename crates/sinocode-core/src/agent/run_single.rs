// =============================================================================
// SinoCode Core - Agent Loop: 单次执行与流式推理
// =============================================================================

use super::*;

impl AgentLoop {
    // =========================================================================
    // 非交互式单次执行（Headless / run_single）
    // =========================================================================

    /// 将一次模型调用的真实 usage 按**账单口径**计入任务统计并落全局用量账本。
    ///
    /// 返回 `(账单输入 token, 输出 token, 估算成本 USD（未登记价格表时为 None）)`。
    /// 任务总结的 `total_input_tokens / total_output_tokens / total_cost_usd`
    /// 统一经此方法累加，修复 v1.0.392 之前三类少算：
    /// 1. Anthropic 协议漏加 cache_read/cache_creation（与 input_tokens 并列三块）；
    /// 2. 成本对 OpenAI 协议缓存命中部分重复加价 10%；
    /// 3. 各累加点口径不一致。
    pub(super) fn account_inference_usage(
        &mut self,
        u: &sinocode_models::types::Usage,
        model_name: &str,
    ) -> (u64, u64, Option<f64>) {
        let provider_type = self.provider.provider_type();
        let input = u.billable_input_tokens(provider_type.clone());
        let output = u.completion_tokens as u64;
        self.state.total_input_tokens += input;
        self.state.total_output_tokens += output;
        self.state.cache_read_input_tokens = self
            .state
            .cache_read_input_tokens
            .saturating_add(u.cache_read_input_tokens as u64);

        // 账单口径成本估算（此处 move provider_type，账本记录直接再从 self.provider 取）
        let est_cost = estimate_cost_with_cache(
            model_name,
            u.prompt_tokens,
            u.completion_tokens,
            u.cache_read_input_tokens,
            u.cache_creation_input_tokens,
            provider_type,
        );
        let cost_value = est_cost.unwrap_or(0.0);
        if let Some(cost) = est_cost {
            self.state.total_cost_usd += cost;
        }

        let sess_key = self
            .session_id
            .clone()
            .unwrap_or_else(|| "__default__".to_string());
        let input_u32 = u32::try_from(input).unwrap_or(u32::MAX);
        crate::usage_accounting::record_usage_with_cache_report(
            &sess_key,
            model_name,
            self.provider.provider_type().as_str(),
            input_u32,
            u.completion_tokens,
            u.cache_read_input_tokens,
            u.cache_creation_input_tokens,
            cost_value,
            u.cache_fields_reported,
        );
        (input, output, est_cost)
    }

    /// 辅助模型调用（上下文压缩 / Goal Judge / recap 等）的 usage 计入任务统计。
    ///
    /// 这些调用同样由 API 真实计费，v1.0.392 之前 usage 被直接丢弃导致任务总结少算。
    /// usage 全为 0（网关未返回）时跳过，避免把空响应当成真实消耗。
    pub(super) fn account_aux_usage(
        &mut self,
        u: &sinocode_models::types::Usage,
        model_name: &str,
        kind: &str,
    ) {
        if u.prompt_tokens == 0
            && u.completion_tokens == 0
            && u.cache_read_input_tokens == 0
            && u.cache_creation_input_tokens == 0
        {
            return;
        }
        let (input, output, _cost) = self.account_inference_usage(u, model_name);
        info!(
            "辅助模型调用[{}] token 已计入任务统计：输入 {} / 输出 {}",
            kind, input, output
        );
    }

    /// 模型 usage 缺失（部分网关流式末块不返回 usage）时的估算兜底。
    ///
    /// 只补任务统计（state，即任务总结行），**不写权威用量 JSONL 账本**，
    /// 避免字符估算值污染仪表盘的真实账单数据。输入按当前对话上下文估算、
    /// 输出按本轮产出字符数 /4 估算（中英文混合的经验近似）。
    pub(super) fn account_estimated_usage(
        &mut self,
        input_est: usize,
        output_est: usize,
        scope: &str,
    ) {
        warn!(
            "未收到模型 usage（{}），任务 token 统计使用字符估算兜底：输入≈{} / 输出≈{}（\
             权威用量账本不记录估算值；若频繁出现请为该 provider 开启 stream_options）",
            scope, input_est, output_est
        );
        self.state.total_input_tokens += input_est as u64;
        self.state.total_output_tokens += output_est as u64;
    }

    /// 非交互式单次执行
    ///
    /// 对标 `claude -p "prompt"` 和 `opencode run`。
    /// 执行单个提示词后返回结果，不进入交互模式。
    pub async fn run_single(&mut self, prompt: String) -> CoreResult<RunSingleResult> {
        let start = std::time::Instant::now();

        // R24-FIX(会话隔离)：同 run() 一致，新任务开始前清除遗留 checkpoint，
        // 防止旧任务的压缩总结注入当前任务的系统提示、污染最终总结。
        if let Some(ref cp_manager) = self.memory_checkpoint {
            if let Err(e) = cp_manager.clear_checkpoint() {
                warn!("清除遗留 checkpoint 失败（忽略，下次压缩时会覆盖）: {}", e);
            }
        }
        // 与新任务同时复位 checkpoint 注入指纹（口径同 run_inner）。
        self.last_injected_checkpoint_fingerprint = None;

        // Headless 模式无用户可交互：禁用 ask_user 暂停（回退为普通工具执行）
        self.user_input_rx = None;

        // 保存用户输入，供路由器使用
        self.last_user_input = Some(prompt.clone());
        self.user_prompt_hook_fired = false;
        // 新一轮任务：清空上一轮的 PreToolUse 去重缓存。
        self.pre_tool_use_checked.clear();

        // v1.0.389：重置本轮"是否发生过写操作"标记（同 run()），作为 auto_review 门槛
        self.task_mutation_observed = false;
        // 守卫提示去重与待投递队列按 run 重置（同 run()）
        self.guard_nudges_emitted.clear();
        self.pending_guard_nudges.clear();
        // 未补回的改动失败按轮次结账（同 run()）
        self.pending_failed_mutations.clear();

        // 模型故障恢复状态同样按任务重置（同 run()）：批量任务/子代理每次
        // run_single 都从顺序链第 1 轮开始。
        self.model_recovery_tried.clear();
        self.model_recovery_round = 1;

        // R28-FIX(会话/任务隔离)：清除上下文管理器跨任务残留的旧压缩摘要
        //（可能从会话恢复带入），避免 LLM 压缩降级时回退误用数小时前旧任务的摘要。
        // 与 run_turn 同口径：引擎构造时若已带摘要（快照恢复，同会话续轮），
        // 保留摘要本体、只重置任务级闸门；否则按新任务隔离清空。
        // 判据是装配期置位的携带标记，而非「字段当前非空」（见 run_loop 注释）。
        // 顺序同 run_turn：先回填历史信封，再按装配期携带标记决定保留/清空。
        self.rehydrate_compaction_state_from_history();
        let carried_summary = self.compaction_summary_carried();
        if carried_summary {
            self.context.reset_task_compaction_gates();
        } else {
            self.context.clear_compaction_state();
        }

        // R25-FIX: 捕获权威任务目标（同 run()），供上下文压缩后强制续行提醒使用。
        self.task_goal = truncate_str(&prompt, 600);

        // R27-FIX: 同步到 ContextManager（同 run()），LLM 压缩提示词保留任务目标。
        self.context.set_task_goal(self.task_goal.clone());

        // v1.0.463：@ 引用上下文展开对齐 run()。
        //
        // 【差距根因】GUI 走 run()（内含 expand_references_in_text），CLI 走
        // run_single()——此前 run_single 不做任何引用展开，导致 CLI 中手输的
        // @skill:名称 / @file: / @folder: / @symbol: / @docs: / @url: 全部只是
        // 普通文本：刚在 GUI 落地的「@ 技能显式引用」在 CLI 完全无效。
        // 展开顺序与 run() 严格一致：先展开引用，再用**原始** prompt 检索记忆，
        // 最后把记忆折叠进展开后的文本。
        let working_dir = self.project_root.to_string_lossy().to_string();
        let (expanded_prompt, expansions) =
            crate::context_reference::expand_references_in_text(&prompt, &working_dir).await;
        if !expansions.is_empty() {
            let success_count = expansions.iter().filter(|e| e.success).count();
            info!(
                "@ 引用展开(run_single): 共 {} 个引用, 成功 {} 个",
                expansions.len(),
                success_count
            );
        }

        // Bug High 修复：run_single 此前缺失 persistent_memory 注入（run 方法有），
        // 导致批量任务/子代理使用 run_single 时记忆上下文丢失。
        // R-v1.0.384：检索结果折叠进当轮 user 消息（与 run 一致），不再注入 system。
        let memory_context = self.retrieve_persistent_memory(&prompt).await;
        let effective_prompt = Self::fold_retrieved_context(
            &expanded_prompt,
            &memory_context.into_iter().collect::<Vec<_>>(),
        );

        // 将用户消息添加到对话历史
        // 若本轮携带了多模态图片，构造带图片块的 user 消息，否则使用纯文本
        {
            let images = std::mem::take(&mut self.initial_images);
            if images.is_empty() {
                self.messages.push(ChatMessage::user(&effective_prompt));
            } else {
                self.messages
                    .push(ChatMessage::user_multimodal(&effective_prompt, images));
            }
        }

        let mut total_tokens = 0u64;
        let mut tool_call_count = 0u64;
        let mut final_message = String::new();
        let mut success = true;
        // P0-1：PrepareRequest 门控拒绝标记——拒绝不算"完成"，收尾不触发 FinishTurn
        let mut prepare_gate_denied = false;

        // 断路器：连续"仅空工具名/空ID 且无正文"响应计数。
        // 防止模型因协议缺陷反复返回空工具调用，陷入"跳过→反馈→再返回"死循环（耗尽速率/认证配额）
        let mut consecutive_empty_tool_runs: u32 = 0;
        // v1.0.480：正文里写着工具调用但解析不出结构化调用的连续轮数（与上面同构，
        // 都必须有上限，否则「重发提醒 → 模型原样再发」会变成死循环）
        let mut consecutive_textual_calls: u32 = 0;

        // Agent 循环：推理 → 工具调用 → 推理 → ...
        for i in 0..self.config.max_iterations {
            // E4: 取消令牌检查 — 允许外部优雅取消推理循环
            // 对标 Queued Prompts：用户发送新消息时取消当前推理
            // 然后处理队列中的下一条消息。修复 REPL "中断只停止事件显示、不停止推理" 的 bug。
            if self.cancellation_token.is_cancelled() {
                info!("收到取消信号，终止推理循环（第 {} 轮）", i);
                // R6-BUG-007 修复：终止路径用 try_send 避免 send().await 在通道满时阻塞，
                // 确保取消/超限信号能快速完成终止流程（前端来不及消费也不应拖延终止）
                let _ = self
                    .event_tx
                    .try_send(AgentStreamEvent::Error("推理已被用户取消".to_string()));
                success = false;
                final_message = "推理已被用户取消".to_string();
                break;
            }

            // ── 资源配额检查（费用/Token 上限）──
            // 任务级资源配额：超限后注入终止提示并停止循环
            if let Some(cap) = self.config.cost_cap {
                if self.state.total_cost_usd >= cap {
                    warn!(
                        "费用 ${:.4} 超过上限 ${:.4}，终止推理循环",
                        self.state.total_cost_usd, cap
                    );
                    let _ = self.event_tx.try_send(AgentStreamEvent::Error(format!(
                        "费用上限已达 ${:.4}（配额 ${:.4}），推理已停止",
                        self.state.total_cost_usd, cap
                    )));
                    success = false;
                    break;
                }
            }
            if let Some(cap) = self.config.token_cap {
                let total_tokens = self.state.total_input_tokens + self.state.total_output_tokens;
                if total_tokens >= cap {
                    warn!("Token 总量 {} 超过上限 {}，终止推理循环", total_tokens, cap);
                    let _ = self.event_tx.try_send(AgentStreamEvent::Error(format!(
                        "Token 总量已达 {}（配额 {}），推理已停止",
                        total_tokens, cap
                    )));
                    success = false;
                    break;
                }
            }

            // ── 总超时检查（agent_timeout_secs）──
            // 与单次推理超时（inference_timeout_secs）解耦，保护整个 run_single 循环
            let elapsed_secs = start.elapsed().as_secs();
            if elapsed_secs >= self.config.agent_timeout_secs {
                warn!(
                    "Agent 运行时间 {}s 超过总超时 {}s，终止推理循环",
                    elapsed_secs, self.config.agent_timeout_secs
                );
                let _ = self.event_tx.try_send(AgentStreamEvent::Error(format!(
                    "运行超时（{}s / {}s），推理已停止",
                    elapsed_secs, self.config.agent_timeout_secs
                )));
                success = false;
                break;
            }

            // Token 预算硬上限检查：超限时触发强制压缩，压缩失败则终止循环
            let current_tokens = self.context.token_usage();
            let total_capacity = self.context.budget().total_capacity;
            if current_tokens > total_capacity {
                warn!(
                    "Token 使用量 {} 超过硬上限 {}，尝试强制压缩",
                    current_tokens, total_capacity
                );
                let forced_msg = format!(
                    "Token 使用量 {} 超过硬上限 {}，正在强制压缩上下文...",
                    current_tokens, total_capacity
                );
                let _ = self.event_tx.try_send(AgentStreamEvent::Error(forced_msg));
                if let Err(e) = self.force_compact_context().await {
                    warn!("force_compact_context 失败: {}，终止循环", e);
                    let _ = self.event_tx.try_send(AgentStreamEvent::Error(format!(
                        "强制压缩失败，终止推理: {}",
                        e
                    )));
                    success = false;
                    break;
                }
                let after_tokens = self.context.token_usage();
                if after_tokens > total_capacity {
                    warn!(
                        "压缩后仍超限 {} > {}，终止循环",
                        after_tokens, total_capacity
                    );
                    let _ = self.event_tx.try_send(AgentStreamEvent::Error(format!(
                        "压缩后 token {} 仍超过硬上限 {}，终止推理",
                        after_tokens, total_capacity
                    )));
                    success = false;
                    break;
                }
            }

            self.state.iteration = i + 1;

            // 构建推理请求
            let model = self.model_name().to_string();
            let mut request = ChatRequest::new(&model, self.request_messages());
            request = request.with_prompt_cache_key(self.prompt_cache_key());

            // 使用锁定的工具快照以保持 prompt cache 命中率
            let tools_snapshot = self.tool_definitions().await;
            if !tools_snapshot.is_empty() && self.provider.supports_tools() {
                // v1.0.392：clone 一份给请求，保留原快照供无 usage 时的输入 token 估算兜底
                request = request.with_tools(tools_snapshot.clone());
                // 触顶禁止工具调用；连续空转强制调用（能力不足时回落 auto）
                let choice =
                    self.tool_choice_for_request(self.provider.supports_forced_tool_choice());
                request = request.with_tool_choice(choice);
            }

            let max_tokens = self.effective_request_max_tokens();
            request = request.with_max_tokens(max_tokens);

            // 编码任务使用低 temperature，确保确定性输出
            request = request.with_temperature(0.2);
            if let Some(effort) = self.effective_reasoning_effort() {
                request = request.with_reasoning_effort(effort);
            }

            // 如果启用了扩展思考，附加思考配置。
            // core 单轮直接走 self.provider，能力口径同它。
            if let Some(thinking) =
                self.effective_thinking_config(self.provider.supports_extended_thinking())
            {
                request = request.with_extended_thinking(thinking);
            }

            // 设置流式
            request = request.with_stream(true);

            // 注入取消令牌：使模型层重试退避可被"停止任务"立即打断
            request = request.with_cancel_token(self.cancellation_token.clone());

            // 推理前令牌桶限流，防止突发请求触发 429
            // 按 model_name 维度限流（不同 provider 的 model name 通常不同）
            let provider_key = self.model_name().to_string();
            let rate_decision = crate::rate_limiter::acquire(&provider_key, None);
            if !rate_decision.allowed {
                // 限流拒绝（需要等待时间超过最大等待），快速失败
                warn!(
                    "推理请求被限流（{}），需等待 {} 秒，超过最大等待时间，快速失败",
                    provider_key,
                    rate_decision.wait_duration.as_secs()
                );
                final_message = format!(
                    "请求过于频繁，已被限流。请稍后重试（建议等待 {} 秒）",
                    rate_decision.wait_duration.as_secs()
                );
                success = false;
                break;
            }
            if !rate_decision.wait_duration.is_zero() {
                // 令牌不足但可等待，sleep 后继续
                debug!(
                    "推理请求限流等待 {} ms（{}）",
                    rate_decision.wait_duration.as_millis(),
                    provider_key
                );
                tokio::time::sleep(rate_decision.wait_duration).await;
            }

            // P0-1：请求发送前触发 PrepareRequest 钩子（与 run() 路径一致）。
            // headless/批量/子代理路径此前完全绕过钩子，此处补齐。
            request = match self.prepare_request_decision().await {
                PrepareRequestDecision::Denied(reason) => {
                    warn!("PrepareRequest 钩子拦截本轮推理（run_single）: {}", reason);
                    let notice = format!("本轮请求已被钩子拦截：\n\n{}", reason);
                    self.messages.push(ChatMessage::assistant(&notice));
                    final_message = notice;
                    prepare_gate_denied = true;
                    success = true;
                    break;
                }
                PrepareRequestDecision::Proceed {
                    modified_request,
                    additional_context,
                } => self.apply_prepare_request_proceed(
                    request,
                    modified_request,
                    additional_context,
                ),
            };

            // 执行推理（带超时保护）
            let inference_timeout =
                std::time::Duration::from_secs(self.config.inference_timeout_secs);
            let infer_result =
                tokio::time::timeout(inference_timeout, self.infer_stream(request)).await;

            let (mut content, mut tool_calls) = match infer_result {
                Ok(Ok(result)) => {
                    // 推理成功，重置连续超时计数
                    self.state.consecutive_timeouts = 0;
                    total_tokens += result.tokens_used;

                    // R3.3e: 更新 self.state 的费用/Token 统计，
                    // 使 cost_cap/token_cap 检查生效（此前仅更新局部变量，配额检查形同虚设）
                    // P2: 账单口径取 InferResult.usage（mid-stream 重试的每次尝试都被
                    // 真实计费，必须跨尝试累加）；不 take last_inference_usage——它留着
                    // 最后一次尝试的 usage 供下方 last_usage_token_anchor 建锚（P2b），
                    // 在这里 take 掉会让锚点永远建不起来。
                    let usage = result.usage;
                    let model_name = self
                        .last_inference_model
                        .take()
                        .unwrap_or_else(|| self.model_name().to_string());
                    if let Some(ref u) = usage {
                        // v1.0.392：统一走账单口径记账（Anthropic 输入含 cache 三块；
                        // 成本按 provider 协议计价，不再对 OpenAI 缓存部分重复加价）。
                        let (billable_input, _billable_output, est_cost) =
                            self.account_inference_usage(u, &model_name);

                        // 持久轨迹：记录一次模型推理的用量事件（不依赖成本估算）
                        let sess_key = self
                            .session_id
                            .clone()
                            .unwrap_or_else(|| "__default__".to_string());
                        let prov_key = self.provider.provider_type().as_str().to_string();
                        let input_u32 = u32::try_from(billable_input).unwrap_or(u32::MAX);
                        crate::trajectory::record_model_usage(
                            &sess_key,
                            &prov_key,
                            &model_name,
                            input_u32,
                            u.completion_tokens,
                            u.cache_read_input_tokens,
                            u.cache_creation_input_tokens,
                            est_cost.unwrap_or(0.0),
                        );

                        // G11: 记录跨 Provider 消费账本（仅价格表可估算时）
                        if let Some(cost) = est_cost {
                            let source_key = format!("{}:{}", prov_key, model_name);
                            sinocode_models::provider_activity::record_spend(&source_key, cost);
                        }
                    } else {
                        // v1.0.392：网关流式末块未返回 usage 时，整轮 token 不再直接归零——
                        // 用上下文/产出字符估算兜底（只补任务统计，不写权威账本）。
                        let input_est = self.context.estimate_tokens_for(&self.messages)
                            + serde_json::to_string(&tools_snapshot)
                                .map(|s| s.chars().count().div_ceil(4))
                                .unwrap_or(0);
                        let output_chars = result.content.chars().count()
                            + result
                                .tool_calls
                                .iter()
                                .map(|tc| {
                                    tc.function.arguments.chars().count()
                                        + tc.function.name.chars().count()
                                })
                                .sum::<usize>();
                        self.account_estimated_usage(
                            input_est,
                            output_chars.div_ceil(4),
                            "run_single",
                        );
                    }

                    (result.content, result.tool_calls)
                }
                Ok(Err(e)) => {
                    final_message = format!("推理失败: {}", e);
                    success = false;
                    break;
                }
                Err(_) => {
                    // 推理超时，递增连续超时计数
                    self.state.consecutive_timeouts += 1;

                    if self.state.consecutive_timeouts >= 3 {
                        // 连续3次超时，终止循环
                        final_message = "连续多次推理超时".to_string();
                        success = false;
                        break;
                    }

                    // 第 2 次超时：尝试强制压缩上下文以减小 prompt 大小
                    if self.state.consecutive_timeouts == 2 {
                        let forced_msg = "推理连续超时，正在尝试强制压缩上下文以减小请求大小...";
                        warn!("{}", forced_msg);
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Error(forced_msg.to_string()))
                            .await;
                        // 强制执行上下文压缩（无视阈值）
                        if let Err(e) = self.force_compact_context().await {
                            warn!("force_compact_context 失败: {}，终止推理循环", e);
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Error(format!(
                                    "强制压缩失败，终止推理: {}",
                                    e
                                )))
                                .await;
                            // Bug 修复：原 break 未设置 success/final_message，
                            // 虽然下方安全网（line ~4026）会兜底设 success=false，
                            // 但错误消息会变成"已达到最大迭代次数"误导用户。
                            // 此处显式设置，让用户看到真实失败原因。
                            final_message = format!("强制压缩上下文失败，终止推理: {}", e);
                            success = false;
                            break;
                        }
                    }

                    // 超时但未达上限，将超时信息回传模型继续循环
                    let timeout_msg = format!(
                        "推理超时（{}分钟），这是第 {} 次超时。请尝试简化请求或分解任务为更小的步骤。",
                        inference_timeout.as_secs() / 60,
                        self.state.consecutive_timeouts,
                    );
                    warn!("{}", timeout_msg);

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(timeout_msg))
                        .await;

                    // 添加超时提示消息，让模型有机会调整策略
                    self.messages.push(ChatMessage::assistant(
                        "推理超时，请简化请求或分解为更小的步骤。",
                    ));
                    self.messages.push(ChatMessage::user_injected(
                        "上次推理超时，请继续尝试，但简化你的方法。",
                    ));

                    // 继续循环
                    continue;
                }
            };

            // 断路器：模型返回的工具调用全部为空名/空ID 且无正文 → 视为协议缺陷。
            // 连续出现时注入纠正，仍无效则终止，避免"空工具名跳过→反馈→再返回"死循环。
            let all_empty_tools = !tool_calls.is_empty()
                && tool_calls
                    .iter()
                    .all(|tc| tc.function.name.trim().is_empty() || tc.id.trim().is_empty())
                && content.trim().is_empty();
            if all_empty_tools {
                consecutive_empty_tool_runs += 1;
                if consecutive_empty_tool_runs >= 3 {
                    warn!(
                        "模型连续 {} 轮返回空工具名/空ID，终止以避免死循环",
                        consecutive_empty_tool_runs
                    );
                    final_message = "模型连续多次返回空工具名/空ID（流式工具调用未能正确解析），无法继续执行。请切换模型或提供商后重试。".to_string();
                    success = false;
                    break;
                }
                warn!(
                    "模型返回空工具名/空ID 的工具调用（第 {} 次），注入纠正后重试",
                    consecutive_empty_tool_runs
                );
                self.messages.push(ChatMessage::user_injected(
                    "【系统纠正】你上一轮的工具调用缺少工具名或 ID，属无效调用。\
                     请用本对话实际可用的工具名重新发起调用；若无需调用工具，请直接用文字回答用户。",
                ));
                continue;
            }
            consecutive_empty_tool_runs = 0;

            // v1.0.480：这条路径（CLI 单次执行 / 批量任务）此前一道「工具调用被写成正文」
            // 的闸都没有：不从正文恢复调用、不清洗协议残留，于是下面
            // `tool_calls.is_empty()` 会把整段协议文本当最终回复交差 —— 与 2026-10-16
            // GUI 事故同一根因，只是换了路径（主循环走 step_decide，早已具备等价三道闸）。
            let (recovered, needs_call_retry) =
                Self::reconcile_text_tool_call(&mut content, &mut tool_calls);
            if recovered > 0 {
                info!("run_single 从正文恢复出 {} 个文本化工具调用", recovered);
            }
            if needs_call_retry {
                consecutive_textual_calls += 1;
                if consecutive_textual_calls >= 3 {
                    warn!(
                        "模型连续 {} 轮把工具调用写成正文且框架无法解析，终止 run_single",
                        consecutive_textual_calls
                    );
                    final_message = "模型连续多轮把工具调用写进正文，框架无法解析执行，已停止：\
                     本轮没有拿到任何工具结果，不能当作任务完成。请切换模型或提供商后重试。"
                        .to_string();
                    success = false;
                    break;
                }
                warn!(
                    "run_single 正文含未解析的工具调用标记（第 {} 次），注入重发提醒",
                    consecutive_textual_calls
                );
                // 与主循环 TextToolCall 分支一致：保留这轮的正文（模型要能在历史里看到
                // 自己说了什么，否则纠正提醒指向一条不存在的消息），再追加重发要求。
                if !content.trim().is_empty() {
                    self.messages.push(ChatMessage::assistant(&content));
                }
                self.messages.push(ChatMessage::user_injected(
                    "【系统纠正】你上一轮把工具调用写进了正文，框架无法执行，本轮无任何工具结果。\
                     请用原生 tool_calls 重新发起；若确实无需调用工具，请直接用文字回答。",
                ));
                continue;
            }
            consecutive_textual_calls = 0;

            // 清洗模型退化输出的空链接引用伪语法与 U+FFFC（见 strip_empty_link_refs 注释）
            let history_content = Self::strip_empty_link_refs(&content);

            // 添加助手消息
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&history_content)
            } else {
                tool_call_count += tool_calls.len() as u64;
                // 清洗工具调用参数：流式传输中断可能产生截断的无效 JSON，
                // 持久化到会话历史会导致后续所有请求被 API 拒绝（400）
                for tc in &mut tool_calls {
                    let repaired =
                        sinocode_models::types::repair_json_arguments(&tc.function.arguments);
                    if repaired != tc.function.arguments {
                        warn!("修复历史写入前的截断工具参数 [{}]", tc.function.name);
                        tc.function.arguments = repaired;
                    }
                }
                ChatMessage::assistant_with_tools(&history_content, tool_calls.clone())
            };
            self.messages.push(assistant_msg);
            // v1.0.414：以本轮真实 API usage 建立上下文 token 锚点
            if let Some(anchor) = self.last_usage_token_anchor() {
                self.state.token_anchor = Some(anchor);
            }

            // 从模型本次输出中刷新任务步骤计划（首轮声明步骤、推进时更新当前步骤）
            self.sync_task_steps(&content).await;

            // 如果没有工具调用，检查是否需要注入停止提醒
            if tool_calls.is_empty() {
                // R21-FIX-003: 压缩后容忍计数器——在此期间强制 continue，
                // 豁免 stop_reminder 检查。给 LLM 3 次机会回忆起压缩前的挂起任务。
                // 若任务树已全部完成，说明收尾总结无需再被续行拖回，直接结束。
                let task_fully_done = self.task_tree.total_count() > 0
                    && self.task_tree.completed_count() >= self.task_tree.total_count();
                if self.state.compaction_tolerance_remaining > 0
                    && !task_fully_done
                    // 同 step_decide：最后一条 assistant 已是 <summary-start>
                    // 结论块时不再强制续行（结论-压缩-结论循环的根因之一）
                    && !Self::tail_message_already_concluded(&self.messages)
                {
                    self.state.compaction_tolerance_remaining -= 1;
                    info!(
                        "压缩后容忍计数器递减至 {}，强制注入 continue 提醒",
                        self.state.compaction_tolerance_remaining
                    );
                    // R25-FIX: 提醒中注入权威任务目标，确保压缩后模型仍知道真实任务，
                    // 避免仅凭最后几条消息（可能已被压缩掉）就误判任务完成。
                    let task_goal = self.effective_task_goal();
                    let mut reminder = format!(
                        "<system-reminder>\n\
                         这是上下文压缩后的恢复阶段（剩余 {} 次额外容忍机会）。\n",
                        self.state.compaction_tolerance_remaining
                    );
                    if !task_goal.is_empty() {
                        reminder.push_str(&format!("=== 原始用户任务目标 ===\n{}\n\n", task_goal));
                    }
                    reminder.push_str(
                        "请回顾压缩摘要中提到的所有工作项，\n\
                         特别是「待执行」「计划」「下一步」等未完成事项。\n\
                         不要因最后几条消息看似完成就停止——\n\
                         压缩摘要才是完整的进展记录。\n\
                         若还有未执行的工作，请立即调用工具执行。\n\
                         你最终的任务总结必须准确反映本次为上述任务目标实际完成的工作。\n\
                         </system-reminder>",
                    );
                    // 引擎注入的压缩容忍提醒：进 prompt 但不渲染成用户气泡
                    self.messages.push(ChatMessage::user_injected(&reminder));
                    continue;
                }

                // 判断是否应该继续循环：
                // 1. 有未完成任务（task_tree 中有未完成项）→ 继续
                // 2. 自主循环模式（max_iterations > 1）且尚未注入过停止提醒 → 继续一次
                //    （即使 task_tree 为空也应该让 Agent 有机会继续推进，
                //     避免模型在还没真正完成任务时就过早停止）
                let has_incomplete =
                    self.task_tree.total_count() > self.task_tree.completed_count();
                let should_continue = (has_incomplete || self.config.max_iterations > 1)
                    && !self.stop_reminder_injected;

                if should_continue {
                    let focus_id = self.task_tree.roots.first().map(|r| r.id.as_str());
                    let reminder = if has_incomplete {
                        build_stop_reminder(focus_id)
                    } else {
                        // task_tree 为空但处于自主循环模式：
                        // 不检查特定任务进度，而是让 Agent 自省任务是否真正完成
                        "<system-reminder>\n\
                             上一个助手回合以停止结束。再次停止前，\n\
                             请回顾原始用户请求和当前进展。\n\
                             任务目标真正达成了吗？还有未完成的步骤吗？\n\
                             若还有工作，请继续执行。只有确认任务已完成，\n\
                             或需要无法推断的用户输入时，才应停止。\n\
                             </system-reminder>"
                            .to_string()
                    };
                    self.messages.push(ChatMessage::user_injected(&reminder));
                    self.stop_reminder_injected = true;
                    continue;
                }
                // P5.2 Bug1: 空 content + 空 tool_calls 时模型可能故障，
                // 不应静默返回 success=true。为空时标记失败并给出提示。
                if content.trim().is_empty() {
                    warn!("模型返回空响应（content 和 tool_calls 均为空），标记为失败");
                    final_message =
                        "模型返回了空响应，未能完成任务。请重试或检查模型配置。".to_string();
                    success = false;
                } else {
                    final_message = content;
                }
                break;
            }

            // 执行工具调用
            // 新一轮 assistant 工具调用开始前，清空上一轮的重复结果指纹与
            // 只读调用记录（B2/I4 按轮生命周期管理）
            self.turn_result_fingerprints.clear();
            self.turn_executed_calls.clear();
            self.write_success_records.clear();
            // P3.3: 使用索引遍历，以便在 break 前为剩余 tool_calls 补占位 tool_result，
            // 避免 assistant(tool_calls) 后缺 tool 消息导致 API 400 错误
            self.process_tool_calls(&tool_calls).await?;
            // run_single 没有 run_loop 的 WaitingApproval 分支可消费审批队列：
            // 沙箱 Ask 的调用必须就地终结，否则缺配对 tool_result（API 400）。
            self.deny_unapprovable_permission_requests().await;
        }

        // P5.2 Bug4: for 循环自然退出（max_iterations 耗尽）时 success 仍为 true，
        // 调用方误以为任务成功。此时应标记失败并给出提示。
        if final_message.is_empty() && success {
            warn!(
                "run_single 达到 max_iterations={} 上限仍未完成任务",
                self.config.max_iterations
            );
            final_message = format!(
                "已达到最大迭代次数 {} 上限，任务未完成。请缩小任务范围或增加 max_iterations 配置后重试。",
                self.config.max_iterations
            );
            success = false;
        }

        // P0-1：正常完成（非门控拒绝）时触发 FinishTurn Observer 钩子，
        // 与 run() 主路径对齐；失败/拒绝不触发（本轮未真正完成）。
        if success && !prepare_gate_denied {
            self.trigger_finish_turn_hook().await;
            // 自动沉淀现成摘要为决策记忆（无额外 LLM 调用，失败不阻断）
            self.auto_capture_if_enabled(&final_message, tool_call_count > 0)
                .await;
        }

        let duration_ms = start.elapsed().as_millis() as u64;

        Ok(RunSingleResult {
            success,
            message: final_message,
            tool_call_count,
            tokens_used: total_tokens,
            input_tokens: self.state.total_input_tokens,
            output_tokens: self.state.total_output_tokens,
            duration_ms,
        })
    }

    /// 流式推理，收集完整内容
    ///
    /// + mid-stream retry：
    ///   流式响应中途出错时，已流式输出的 token 不丢弃，通过 retry 续传。
    ///   最多重试 `MID_STREAM_MAX_RETRIES` 次（默认 2），避免无限循环。
    ///   重试时追加"继续"指令让模型从断点补全，而非重发整段 prompt。
    pub(super) async fn infer_stream(&mut self, request: ChatRequest) -> CoreResult<InferResult> {
        const MID_STREAM_MAX_RETRIES: u32 = 2;
        let mut accumulated_content = String::new();
        let mut accumulated_tool_calls: std::collections::HashMap<u32, ToolCall> =
            std::collections::HashMap::new();
        let mut total_tokens = 0u64;
        let mut attempts = 0u32;
        // P2: mid-stream 重试的每次尝试都被 API 真实计费，账单口径跨尝试累加。
        // 此前只保留最后一次尝试的 usage，重试轮的用量全部漏记（少计费）。
        let mut accumulated_usage: Option<sinocode_models::types::Usage> = None;

        loop {
            // 每次尝试独立捕获流式末块的完整 token 用量（OpenAI 兼容接口多在末块携带 usage）
            let mut last_usage: Option<sinocode_models::types::Usage> = None;
            // 构建本次尝试的请求：首次用原 request，重试时追加"继续"指令
            let attempt_request = if attempts == 0 {
                request.clone()
            } else {
                // 保留已累积的输出
                // 追加 assistant 消息（已累积内容）+ user 续写请求
                // 续写前清洗空链接伪语法，避免模型继续模仿复读轨迹
                let mut msgs = request.messages.clone();
                msgs.push(ChatMessage::assistant(Self::strip_empty_link_refs(
                    &accumulated_content,
                )));
                msgs.push(ChatMessage::user_injected(
                    "[系统提示：你上一次响应在流式传输中中断。\
                     请从中断处继续输出，不要重复已输出的内容。]",
                ));
                ChatRequest {
                    model: request.model.clone(),
                    messages: msgs,
                    tools: request.tools.clone(),
                    tool_choice: request.tool_choice.clone(),
                    max_tokens: request.max_tokens,
                    temperature: request.temperature,
                    stream: request.stream,
                    stop: request.stop.clone(),
                    extended_thinking: request.extended_thinking.clone(),
                    reasoning_effort: request.reasoning_effort,
                    cancel_token: Some(self.cancellation_token.clone()),
                    // 续传重建的请求同样携带会话稳定缓存路由键（沿用原请求的键）
                    prompt_cache_key: request.prompt_cache_key.clone(),
                    // 续传是同一轮请求的重建，结构化输出约束必须一并沿用
                    structured_output: request.structured_output.clone(),
                }
            };

            // 子代理单轮是**独立于主循环的第二条推理路径**（不走
            // stream_inference.rs），请求/响应观测必须同样成对。mid-stream
            // retry 每次尝试都是一次新请求，attempt 用当前重试序号区分。
            let attempt_started = std::time::Instant::now();
            self.observe_provider_request("chat_stream", &attempt_request, attempts)
                .await;
            let stream = match self.provider.chat_stream(attempt_request.clone()).await {
                Ok(s) => {
                    self.observe_provider_response(
                        "chat_stream",
                        &attempt_request,
                        attempts,
                        true,
                        attempt_started,
                        serde_json::json!({ "status": "stream_started" }),
                    )
                    .await;
                    s
                }
                Err(e) => {
                    self.observe_provider_response(
                        "chat_stream",
                        &attempt_request,
                        attempts,
                        false,
                        attempt_started,
                        serde_json::json!({ "status": "error", "error": e.to_string() }),
                    )
                    .await;
                    return Err(CoreError::ModelError(e.to_string()));
                }
            };

            // 流式"静默等待"友好提示：30 秒内若未收到任何 chunk，输出 ⏳ 让用户
            // 知道是网络/网关慢而非卡死。收到第一个 chunk 即自动取消。
            // 这是 UX 提示，不影响数据流；输出到 stderr，UI/GUI 不受影响。
            let first_chunk_arrived =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let first_chunk_flag = first_chunk_arrived.clone();
            let cancel_token = self.cancellation_token.clone();
            let waiting_notice = tokio::spawn(async move {
                tokio::select! {
                    biased;
                    _ = cancel_token.cancelled() => {}
                    _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {
                        if !first_chunk_flag.load(std::sync::atomic::Ordering::Relaxed) {
                            eprintln!(
                                "\n⏳ 已等待 30 秒仍无响应（国内网关首连握手常见），正在继续重试，请稍候..."
                            );
                        }
                    }
                }
            });

            let mut stream_error: Option<String> = None;
            let mut chunk_content = String::new();
            let mut chunk_tool_calls: std::collections::HashMap<u32, ToolCall> =
                std::collections::HashMap::new();
            // TT-004: 子代理路径同样累积真实 token 捕获（与主循环
            // collect_stream 同口径：跨 chunk 合并、流收尾统一落盘）。
            // 原实现只接了主循环，子代理走 vLLM/SGLang 时整路漏捕获。
            let mut token_capture = crate::harness_intel::TokenCapture {
                session_id: self.session_id.clone().unwrap_or_default(),
                model: request.model.clone(),
                turn_iteration: self.state.iteration,
                capture_level: crate::harness_intel::CaptureLevel::Text,
                prompt_token_ids: Vec::new(),
                completion_token_ids: Vec::new(),
                per_token_logps: Vec::new(),
                prompt_tokens: 0,
                completion_tokens: 0,
                warnings: Vec::new(),
                ..Default::default()
            };

            // ── 正文增量限流缓冲（§9-1，对标 Pi Progress 节流 / stream_inference 同款）──
            // infer_stream（子代理路径）此前每个 chunk 逐条 try_send Token 事件，
            // 高频小块洪泛前端 IPC。100ms 内合并为一条；缓冲超 512 字符立即冲刷。
            let mut token_buffer = String::new();
            let mut last_token_flush = std::time::Instant::now();
            let token_flush_interval = std::time::Duration::from_millis(100);
            const TOKEN_BUFFER_MAX: usize = 512;
            let flush_token = |buffer: &mut String, last_flush: &mut std::time::Instant| {
                if buffer.is_empty() {
                    return;
                }
                if self
                    .event_tx
                    .try_send(AgentStreamEvent::Token(std::mem::take(buffer)))
                    .is_err()
                {
                    tracing::trace!("Token 事件因通道满被丢弃（节流缓冲 {} 字符）", buffer.len());
                }
                *last_flush = std::time::Instant::now();
            };

            futures::pin_mut!(stream);
            // M6 加固：infer_stream（run_single/子代理路径）流消费支持取消。
            // 此前 `while let Some(chunk_result) = stream.next().await` 阻塞在 stream 上，
            // 取消信号需等下一个 chunk 到达或外层 120s 超时才能生效。改为 select! 后，
            // 取消信号到达时立即退出（保留已收集的部分内容），子代理/批量任务挂起时
            // 也能快速响应停止。
            loop {
                let chunk_result = tokio::select! {
                    biased;
                    _ = self.cancellation_token.cancelled() => {
                        info!("推理流被用户取消（infer_stream，已收集 content 长度={}）", chunk_content.len());
                        break;
                    }
                    chunk = stream.next() => match chunk {
                        Some(c) => c,
                        None => break,
                    }
                };
                match chunk_result {
                    Ok(mut chunk) => {
                        first_chunk_arrived.store(true, std::sync::atomic::Ordering::Relaxed);
                        waiting_notice.abort();
                        // TT-004: 引擎 token id 跨 chunk 累积（普通 provider 为 None，零开销）
                        token_capture.merge_chunk(
                            chunk.prompt_token_ids.take(),
                            chunk.completion_token_ids.take(),
                            chunk.per_token_logps.take(),
                        );
                        // P0: provider 解析层的哨兵错位/模式探测结论并入捕获质量告警。
                        token_capture.warnings.append(&mut chunk.capture_warnings);
                        if let Some(mode) = chunk.capture_logprob_mode.as_deref() {
                            token_capture.logprob_mode = match mode {
                                "processed" => crate::harness_intel::LogprobMode::Processed,
                                "raw" => crate::harness_intel::LogprobMode::Raw,
                                _ => crate::harness_intel::LogprobMode::Unknown,
                            };
                        }
                        if !chunk.model.is_empty() {
                            token_capture.model = chunk.model.clone();
                        }
                        // 捕获流式块的 usage（多数接口仅末块携带完整 usage，取最后一个非空即可）
                        if let Some(u) = chunk.usage {
                            last_usage = Some(u);
                        }
                        for choice in chunk.choices {
                            if let Some(token) = choice.delta.content {
                                chunk_content.push_str(&token);
                                total_tokens += (token.chars().count() as u64).div_ceil(4);
                                // §9-1：先入节流缓冲，100ms 或 512 字符触发冲刷，
                                // 避免逐 chunk 洪泛前端 IPC（与 stream_inference 同款）
                                token_buffer.push_str(&token);
                                if token_buffer.len() >= TOKEN_BUFFER_MAX
                                    || last_token_flush.elapsed() >= token_flush_interval
                                {
                                    flush_token(&mut token_buffer, &mut last_token_flush);
                                }
                            }
                            if let Some(deltas) = choice.delta.tool_calls {
                                for delta in deltas {
                                    let entry =
                                        chunk_tool_calls.entry(delta.index).or_insert_with(|| {
                                            ToolCall {
                                                id: String::new(),
                                                call_type: "function".to_string(),
                                                function: sinocode_models::types::FunctionCall {
                                                    name: String::new(),
                                                    arguments: String::new(),
                                                },
                                            }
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
                        warn!("流式响应块错误: {}", e);
                        stream_error = Some(format!("{}", e));
                        break;
                    }
                }
            }
            // §9-1：循环退出（正常结束/取消/错误）后冲刷剩余缓冲，确保正文不丢
            flush_token(&mut token_buffer, &mut last_token_flush);
            // P3: 零 chunk 退出（空流 EOF / 取消 / 错误）时同样终止 30s ⏳ 提示任务，
            // 否则任务泄漏到本轮结束后才打印「正在继续重试」误导用户（对已完成的
            // 尝试而言）。（已 abort 的 handle 重复 abort 是 no-op）
            waiting_notice.abort();

            // TT-004: 本次尝试的真实 token 捕获落盘（含 mid-stream retry 的每次
            // 尝试；引擎无数据时零开销）。校验告警显式落盘，不静默丢弃。
            // TT-004/A2: 本次尝试的真实 token 捕获统一结算（含 mid-stream retry 的
            // 每次尝试；引擎无数据时零开销）。
            if let Some(sid) = &self.session_id {
                if let Some(ref u) = last_usage {
                    token_capture.prompt_tokens = u.prompt_tokens;
                    token_capture.completion_tokens = u.completion_tokens;
                }
                let adapter = self.provider.adapter_tag().map(str::to_string);
                crate::trajectory::settle_token_capture(
                    sid,
                    &mut token_capture,
                    adapter.as_deref(),
                    "subagent",
                );
            }

            // 记下本次推理的真实 token 用量供 run 循环统计（累计 input/output 与 /cost）
            // 优先 API usage 总数，接口未返回时回退到字符估算
            // P2: 先把本次尝试的 usage 并入跨尝试累计（账单口径——mid-stream 重试
            // 每次尝试都被 API 真实计费），再取总量。
            if let Some(ref u) = last_usage {
                match accumulated_usage.as_mut() {
                    Some(acc) => {
                        acc.prompt_tokens = acc.prompt_tokens.saturating_add(u.prompt_tokens);
                        acc.completion_tokens =
                            acc.completion_tokens.saturating_add(u.completion_tokens);
                        acc.total_tokens = acc.total_tokens.saturating_add(u.total_tokens);
                        acc.cache_read_input_tokens = acc
                            .cache_read_input_tokens
                            .saturating_add(u.cache_read_input_tokens);
                        acc.cache_creation_input_tokens = acc
                            .cache_creation_input_tokens
                            .saturating_add(u.cache_creation_input_tokens);
                        acc.cache_fields_reported =
                            acc.cache_fields_reported || u.cache_fields_reported;
                    }
                    None => accumulated_usage = Some(u.clone()),
                }
            }
            let usage_total = accumulated_usage
                .as_ref()
                .map(|u| (u.prompt_tokens + u.completion_tokens) as u64);
            // P1-2：用真实 usage 校准 token 估算（tokPerChar 自适应）
            // 测试构建下跳过：全局校准因子会被 mock usage 污染，影响其他测试的 token 断言
            #[cfg(not(test))]
            if let Some(ref u) = last_usage {
                // 此处 self.messages 仍是**本轮请求体**（助手消息由调用方在
                // infer_stream 返回后才 push），估算口径正确。
                let estimated = self.context.estimate_tokens_for(&self.messages);
                if let Some(sample) = crate::token_counter::calibration_sample(
                    estimated,
                    u,
                    &self.provider.provider_type(),
                ) {
                    crate::token_counter::observe_actual_tokens(sample.estimated, sample.actual);
                }
                // A2：真实缓存命中率观测（前缀稳定但命中率骤降 → harness bust 诊断）
                // 分母必须用协议感知口径：Anthropic 下 prompt_tokens 不含缓存命中部分，
                // 用 billable_input_tokens 才能拿到「本次实际发送的总输入」。
                // scope 传 session_id，多 Agent / 子代理并行时各自对比各自的上一轮，
                // 避免 A 的骤降被拿 B 的上一轮来算（交叉污染）。
                let is_anthropic = self.provider.provider_type()
                    == sinocode_models::provider::ProviderType::Anthropic;
                let cache_ttl =
                    crate::cache_tracker::cache_ttl_for_provider(self.provider.as_ref());
                crate::cache_tracker::observe_cache_usage(
                    self.session_id.as_deref().unwrap_or("main"),
                    u.cache_read_input_tokens as u64,
                    u.billable_input_tokens(self.provider.provider_type()),
                    u.cache_creation_input_tokens as u64,
                    is_anthropic,
                    cache_ttl,
                );
            }
            // P2: last_inference_usage 只留最后一次尝试的 usage，供
            // last_usage_token_anchor 建锚（锚点输入=最后一次请求的完整上下文）；
            // 账单口径的跨尝试累计在 InferResult.usage 里走（上方 accumulated_usage）。
            self.last_inference_usage = last_usage;

            // 根据错误类型决定是否重试
            if let Some(err) = stream_error {
                // 无任何内容 → 直接失败
                if chunk_content.is_empty()
                    && chunk_tool_calls.is_empty()
                    && accumulated_content.is_empty()
                {
                    return Err(CoreError::ModelError(format!(
                        "流式响应中断，未收到任何有效内容: {}",
                        err
                    )));
                }

                // 有部分内容但流中断
                // 累积本次尝试的输出
                accumulated_content.push_str(&chunk_content);
                for (idx, tc) in chunk_tool_calls {
                    // 合并 tool_calls（同 index 的追加 arguments）
                    let entry = accumulated_tool_calls
                        .entry(idx)
                        .or_insert_with(|| ToolCall {
                            id: String::new(),
                            call_type: "function".to_string(),
                            function: sinocode_models::types::FunctionCall {
                                name: String::new(),
                                arguments: String::new(),
                            },
                        });
                    if !tc.id.is_empty() {
                        entry.id = tc.id;
                    }
                    if !tc.function.name.is_empty() {
                        entry.function.name = tc.function.name;
                    }
                    entry.function.arguments.push_str(&tc.function.arguments);
                }

                // P1: 用户已取消时不再重试（取消语义是不再发起任何请求）
                if attempts < MID_STREAM_MAX_RETRIES
                    && self.is_retryable_stream_error(&err)
                    && !self.cancellation_token.is_cancelled()
                {
                    attempts += 1;
                    warn!(
                        "流式响应中断但有部分内容（累计 {} 字符），尝试重试 {}/{}",
                        accumulated_content.len(),
                        attempts,
                        MID_STREAM_MAX_RETRIES
                    );
                    // 重试请求只携带已输出的正文（assistant 续写），不携带上一次
                    // 尝试的 tool_call：模型会从头重发完整调用。若保留半截
                    // arguments，下一次尝试的完整 JSON 会被追加到残余后，拼出
                    // 损坏参数（如 `{"a":` + `{"a":1}`）直接交给工具执行。
                    // 未完成的工具调用不能跨尝试累积，这里整体丢弃。
                    if !accumulated_tool_calls.is_empty() {
                        warn!(
                            "重试前丢弃上一次尝试的 {} 个未完成工具调用",
                            accumulated_tool_calls.len()
                        );
                        accumulated_tool_calls.clear();
                    }
                    // TT-004: token_capture 声明在每次尝试的循环体内，continue
                    // 回到循环头即自动重建——上一次尝试的捕获已落盘，不会串轮。
                    continue;
                }

                // 重试次数耗尽或错误不可重试，保留部分结果
                warn!(
                    "流式响应中断，保留部分结果（累计 {} 字符）。错误: {}",
                    accumulated_content.len(),
                    err
                );
                // 流中断时丢弃 arguments 不完整的 tool_call
                accumulated_tool_calls.retain(|_, tc| {
                    let args_valid = tc.function.arguments.is_empty()
                        || serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                            .is_ok();
                    if !args_valid {
                        warn!(
                            "丢弃参数不完整的工具调用 [{}]: arguments 被截断",
                            tc.function.name
                        );
                    }
                    args_valid
                });

                let mut tool_calls: Vec<(u32, ToolCall)> =
                    accumulated_tool_calls.into_iter().collect();
                tool_calls.sort_by_key(|(idx, _)| *idx);
                let mut tool_calls: Vec<ToolCall> =
                    tool_calls.into_iter().map(|(_, tc)| tc).collect();
                // P1（R13-F6 同款）：用户取消时丢弃全部 tool_calls，只保留已生成正文
                if self.cancellation_token.is_cancelled() && !tool_calls.is_empty() {
                    warn!(
                        "用户取消时丢弃 {} 个 tool_calls（run_single 保留已生成 content）",
                        tool_calls.len()
                    );
                    tool_calls.clear();
                }
                return Ok(InferResult {
                    content: accumulated_content,
                    tool_calls,
                    tokens_used: usage_total.unwrap_or(total_tokens),
                    usage: accumulated_usage,
                });
            }

            // 流式正常完成：累积最终内容
            accumulated_content.push_str(&chunk_content);
            for (idx, tc) in chunk_tool_calls {
                let entry = accumulated_tool_calls
                    .entry(idx)
                    .or_insert_with(|| ToolCall {
                        id: String::new(),
                        call_type: "function".to_string(),
                        function: sinocode_models::types::FunctionCall {
                            name: String::new(),
                            arguments: String::new(),
                        },
                    });
                if !tc.id.is_empty() {
                    entry.id = tc.id;
                }
                if !tc.function.name.is_empty() {
                    entry.function.name = tc.function.name;
                }
                entry.function.arguments.push_str(&tc.function.arguments);
            }

            let mut tool_calls: Vec<(u32, ToolCall)> = accumulated_tool_calls.into_iter().collect();
            tool_calls.sort_by_key(|(idx, _)| *idx);
            let mut tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();
            // P1（R13-F6 同款）：用户取消时丢弃全部 tool_calls，只保留已生成正文。
            // 取消 break 后落在本路径，不丢弃会让 run_single 执行不完整工具调用。
            if self.cancellation_token.is_cancelled() && !tool_calls.is_empty() {
                warn!(
                    "用户取消时丢弃 {} 个 tool_calls（run_single 保留已生成 content）",
                    tool_calls.len()
                );
                tool_calls.clear();
            }
            return Ok(InferResult {
                content: accumulated_content,
                tool_calls,
                tokens_used: usage_total.unwrap_or(total_tokens),
                usage: accumulated_usage,
            });
        }
    }

    /// 判断流式错误是否可重试
    ///
    /// 可重试：网络瞬时错误、连接重置、超时
    /// 不可重试：认证失败、上下文超限、内容过滤
    pub(super) fn is_retryable_stream_error(&self, error: &str) -> bool {
        let lower = error.to_ascii_lowercase();
        // 不可重试的错误
        if lower.contains("401")
            || lower.contains("403")
            || lower.contains("unauthorized")
            || lower.contains("forbidden")
            || lower.contains("context length")
            || lower.contains("token limit")
            || lower.contains("content filter")
            || lower.contains("safety")
        {
            return false;
        }
        // 可重试的错误：网络瞬时错误
        lower.contains("connection reset")
            || lower.contains("broken pipe")
            || lower.contains("timeout")
            || lower.contains("timed out")
            || lower.contains("eof")
            || lower.contains("unexpected eof")
            || lower.contains("hyper")
            || lower.contains("reqwest")
            || lower.contains("transport")
            || lower.contains("429")
            || lower.contains("rate limit")
            || lower.contains("500")
            || lower.contains("502")
            || lower.contains("503")
            || lower.contains("504")
    }
}
