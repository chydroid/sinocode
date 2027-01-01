// =============================================================================
// SinoCode Core - Agent Loop: 流式推理辅助
// =============================================================================

use super::*;

/// 第一次流式 idle 超时发给用户的**中性**提示（自愈中，不终止本轮）。
///
/// 抽成纯函数是为了让文案可断言：超时秒数必须出现在文案里，否则用户只知道
/// 「在等」，不知道还要等多久；同时也说明「继续无响应会自动中止」，
/// 避免用户误以为界面卡死而手动点停止。
///
/// 选用 `System` 而非 `Warning`：这是自愈事件，不该用警告色（黄字留给
/// 「已终止本轮收集」这类真正需要用户处置的终态）。
pub(super) fn idle_timeout_soft_notice(secs: u64) -> String {
    format!(
        "上游模型已 {secs} 秒没有任何输出（连接仍在保持），正在继续等待，\
         最多再等 {secs} 秒；若仍无响应会自动中止本轮并提示重试。"
    )
}

impl AgentLoop {
    // =========================================================================
    // 流式推理辅助方法
    // =========================================================================

    /// 尝试流式推理，如果模型不支持则回退到非流式
    ///
    /// 返回 (内容文本, 工具调用列表, 使用量, 规则触发结果)
    pub(super) async fn try_stream_inference(
        &mut self,
        request: ChatRequest,
    ) -> CoreResult<(
        String,
        Vec<ToolCall>,
        Option<sinocode_models::types::Usage>,
        Option<crate::stream_rules::RuleTriggerResult>,
        Option<String>,
    )> {
        // 记录流式推理生命周期阶段
        let lifecycle_start = std::time::Instant::now();
        let model_name = self.model_name().to_string();
        info!(
            "[stream_lifecycle] https_request_start model={} messages={} tools={}",
            model_name,
            request.messages.len(),
            request.tools.as_ref().map(|t| t.len()).unwrap_or(0)
        );

        // 尝试流式推理
        self.observe_provider_request("chat_stream", &request, 0)
            .await;
        match self.provider.chat_stream(request.clone()).await {
            Ok(stream) => {
                // 与 Pi `after_provider_response` 同一时点：响应已到、body 未消费。
                self.observe_provider_response(
                    "chat_stream",
                    &request,
                    0,
                    true,
                    lifecycle_start,
                    serde_json::json!({ "status": "stream_started" }),
                )
                .await;
                let connect_elapsed = lifecycle_start.elapsed();
                info!(
                    "[stream_lifecycle] https_connected elapsed_ms={} model={}",
                    connect_elapsed.as_millis(),
                    model_name
                );
                let result = self.collect_stream(stream).await;
                let total_elapsed = lifecycle_start.elapsed();
                info!(
                    "[stream_lifecycle] stream_completed elapsed_ms={} model={} content_len={}",
                    total_elapsed.as_millis(),
                    model_name,
                    result.as_ref().map(|(c, _, _, _, _)| c.len()).unwrap_or(0)
                );
                result
            }
            Err(stream_err) => {
                // R12-F17: 保留原始流式错误，避免丢失诊断信息（如认证失败 vs 不支持流式）
                let elapsed = lifecycle_start.elapsed();
                warn!(
                    "[stream_lifecycle] https_http_error elapsed_ms={} error=\"{}\"",
                    elapsed.as_millis(),
                    stream_err
                );
                debug!("流式推理不可用（{}），回退到非流式", stream_err);
                self.observe_provider_response(
                    "chat_stream",
                    &request,
                    0,
                    false,
                    lifecycle_start,
                    serde_json::json!({
                        "status": "error",
                        "error": stream_err.to_string(),
                    }),
                )
                .await;
                // 非流式回退是**另一次** provider 请求，观测必须成对再发一次。
                self.observe_provider_request("chat", &request, 1).await;
                let response = match self.provider.chat(request.clone()).await {
                    Ok(r) => r,
                    Err(e) => {
                        self.observe_provider_response(
                            "chat",
                            &request,
                            1,
                            false,
                            lifecycle_start,
                            serde_json::json!({
                                "status": "error",
                                "error": e.to_string(),
                            }),
                        )
                        .await;
                        return Err(CoreError::ModelError(format!(
                            "流式推理失败: {}; 非流式回退也失败: {}",
                            stream_err, e
                        )));
                    }
                };

                // A2: 非流式回退同样结算捕获。此前这条路的捕获恒为
                // `CaptureLevel::Text`——`ChatResponse` 没有 token id 载体，
                // provider 就算拿到引擎 id 也传不上来，训练侧一条样本都拿不到。
                // 现在 provider 层把引擎 id 解析进 `ResponseCapture`，这里并进
                // 同一个 `TokenCapture`，按主循环同一口径结算（含可训练门控）。
                let mut fallback_capture = crate::harness_intel::TokenCapture {
                    session_id: self.session_id.clone().unwrap_or_default(),
                    model: response.model.clone(),
                    turn_iteration: self.state.iteration,
                    ..Default::default()
                };
                fallback_capture.absorb_response(&response.capture);
                fallback_capture.prompt_tokens = response.usage.prompt_tokens;
                fallback_capture.completion_tokens = response.usage.completion_tokens;
                if let Some(sid) = &self.session_id {
                    let adapter = self.provider.adapter_tag().map(str::to_string);
                    crate::trajectory::settle_token_capture(
                        sid,
                        &mut fallback_capture,
                        adapter.as_deref(),
                        "fallback_nonstream",
                    );
                }

                let choice = response
                    .choices
                    .into_iter()
                    .next()
                    .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

                let content = choice.message.content.as_text();
                let tool_calls = choice.message.tool_calls.unwrap_or_default();
                let usage = Some(response.usage);
                let finish_reason = Some(choice.finish_reason);
                self.observe_provider_response(
                    "chat",
                    &request,
                    1,
                    true,
                    lifecycle_start,
                    serde_json::json!({
                        "status": "completed",
                        "content_len": content.len(),
                        "tool_call_count": tool_calls.len(),
                        "finish_reason": &finish_reason,
                    }),
                )
                .await;

                // v1.0.557：非流式回退同样要透出思考——此前 thinking 既不发
                // Thinking 事件也不随助手消息持久化，推理模型走这条回退时整轮
                // 思考在界面上消失（前端实时视图只认 Thinking 事件）。
                // 与 collect_stream 的末尾兜底同口径：ThinkingBlock 优先（带
                // Anthropic 签名），其次 message.reasoning_content；整块一次性
                // 下发（GUI 端有合并限流，不会洪泛）。
                self.last_inference_had_thinking = false;
                self.last_inference_reasoning = None;
                self.last_inference_reasoning_signature = None;
                let mut reasoning_text: Option<String> = None;
                if let Some(block) = response.thinking {
                    if !block.thinking.trim().is_empty() {
                        reasoning_text = Some(block.thinking);
                        self.last_inference_reasoning_signature = block.signature;
                    }
                }
                if reasoning_text.is_none() {
                    if let Some(reasoning) = choice.message.reasoning_content.as_deref() {
                        if !reasoning.trim().is_empty() {
                            reasoning_text = Some(reasoning.to_string());
                        }
                    }
                }
                if let Some(reasoning) = reasoning_text {
                    self.last_inference_had_thinking = true;
                    self.last_inference_reasoning = Some(reasoning.clone());
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Thinking { content: reasoning })
                        .await;
                }

                // 非流式也要检查规则
                let trigger = self.stream_rules.check(&content);
                if let Some(ref t) = trigger {
                    let trigger_count = self.stream_rules.trigger_count(&t.rule_name);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::RuleTriggered {
                            rule_name: t.rule_name.clone(),
                            matched_text: t.matched_text.clone(),
                            reminder: t.reminder.clone(),
                            trigger_count,
                        })
                        .await;
                }

                Ok((content, tool_calls, usage, trigger, finish_reason))
            }
        }
    }

    /// 尝试路由流式推理
    ///
    /// 使用路由器选择模型并执行流式推理。
    pub(super) async fn try_route_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> CoreResult<(
        String,
        Vec<ToolCall>,
        Option<sinocode_models::types::Usage>,
        Option<crate::stream_rules::RuleTriggerResult>,
        Option<String>,
    )> {
        let router = self
            .router
            .as_ref()
            .ok_or_else(|| CoreError::Internal("路由器未设置".to_string()))?;

        let started = std::time::Instant::now();
        self.observe_provider_request("route_and_chat_stream", &request, 0)
            .await;
        match router
            .route_and_chat_stream(user_input, request.clone())
            .await
        {
            Ok(stream) => {
                self.observe_provider_response(
                    "route_and_chat_stream",
                    &request,
                    0,
                    true,
                    started,
                    serde_json::json!({ "status": "stream_started" }),
                )
                .await;
                debug!("使用路由流式推理");
                self.collect_stream(stream).await
            }
            Err(stream_err) => {
                self.observe_provider_response(
                    "route_and_chat_stream",
                    &request,
                    0,
                    false,
                    started,
                    serde_json::json!({
                        "status": "error",
                        "error": stream_err.to_string(),
                    }),
                )
                .await;
                // R12-F17: 保留原始流式错误，避免丢失诊断信息
                debug!("路由流式推理不可用（{}），回退到路由非流式", stream_err);
                self.try_route_non_stream_inference(user_input, request)
                    .await
                    .map_err(|e| {
                        CoreError::Internal(format!(
                            "路由流式推理失败: {}; 路由非流式回退也失败: {}",
                            stream_err, e
                        ))
                    })
            }
        }
    }

    /// 尝试路由非流式推理
    ///
    /// 使用路由器选择模型并执行非流式推理。
    pub(super) async fn try_route_non_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> CoreResult<(
        String,
        Vec<ToolCall>,
        Option<sinocode_models::types::Usage>,
        Option<crate::stream_rules::RuleTriggerResult>,
        Option<String>,
    )> {
        let router = self
            .router
            .as_ref()
            .ok_or_else(|| CoreError::Internal("路由器未设置".to_string()))?;

        let started = std::time::Instant::now();
        self.observe_provider_request("route_and_chat", &request, 0)
            .await;
        let response = match router.route_and_chat(user_input, request.clone()).await {
            Ok(r) => r,
            Err(e) => {
                self.observe_provider_response(
                    "route_and_chat",
                    &request,
                    0,
                    false,
                    started,
                    serde_json::json!({ "status": "error", "error": e.to_string() }),
                )
                .await;
                return Err(CoreError::ModelError(format!("{}", e)));
            }
        };
        self.observe_provider_response(
            "route_and_chat",
            &request,
            0,
            true,
            started,
            serde_json::json!({ "status": "completed" }),
        )
        .await;

        self.parse_non_stream_response(response).await
    }

    /// PrepareRequest 钩子改写模型后的定向流式推理（2026-12-26 Pi 对照）。
    ///
    /// route_and_chat_stream 会用路由结果覆盖 request.model，钩子的模型改写
    /// 必须走「按请求模型解析提供商」的 chat_stream_for_model（与子代理同链路：
    /// 显式 provider/ 前缀解析 + 认领候选 + 冷却/兜底）。观测走独立的
    /// chat_stream_for_model 方法名，与路由路径可区分。
    pub(super) async fn try_model_stream_inference(
        &mut self,
        request: ChatRequest,
    ) -> CoreResult<(
        String,
        Vec<ToolCall>,
        Option<sinocode_models::types::Usage>,
        Option<crate::stream_rules::RuleTriggerResult>,
        Option<String>,
    )> {
        let router = self
            .router
            .as_ref()
            .ok_or_else(|| CoreError::Internal("路由器未设置".to_string()))?;

        let started = std::time::Instant::now();
        self.observe_provider_request("chat_stream_for_model", &request, 0)
            .await;
        match router.chat_stream_for_model(request.clone()).await {
            Ok(stream) => {
                self.observe_provider_response(
                    "chat_stream_for_model",
                    &request,
                    0,
                    true,
                    started,
                    serde_json::json!({ "status": "stream_started" }),
                )
                .await;
                debug!("PrepareRequest 模型改写：定向流式推理");
                self.collect_stream(stream).await
            }
            Err(stream_err) => {
                self.observe_provider_response(
                    "chat_stream_for_model",
                    &request,
                    0,
                    false,
                    started,
                    serde_json::json!({
                        "status": "error",
                        "error": stream_err.to_string(),
                    }),
                )
                .await;
                debug!("定向流式推理不可用（{}），回退到定向非流式", stream_err);
                self.try_model_non_stream_inference(request)
                    .await
                    .map_err(|e| {
                        CoreError::Internal(format!(
                            "定向流式推理失败: {}; 定向非流式回退也失败: {}",
                            stream_err, e
                        ))
                    })
            }
        }
    }

    /// PrepareRequest 钩子改写模型后的定向非流式推理（chat_for_model 同链路）。
    pub(super) async fn try_model_non_stream_inference(
        &mut self,
        request: ChatRequest,
    ) -> CoreResult<(
        String,
        Vec<ToolCall>,
        Option<sinocode_models::types::Usage>,
        Option<crate::stream_rules::RuleTriggerResult>,
        Option<String>,
    )> {
        let router = self
            .router
            .as_ref()
            .ok_or_else(|| CoreError::Internal("路由器未设置".to_string()))?;

        let started = std::time::Instant::now();
        self.observe_provider_request("chat_for_model", &request, 0)
            .await;
        let response = match router.chat_for_model(request.clone()).await {
            Ok(r) => r,
            Err(e) => {
                self.observe_provider_response(
                    "chat_for_model",
                    &request,
                    0,
                    false,
                    started,
                    serde_json::json!({ "status": "error", "error": e.to_string() }),
                )
                .await;
                return Err(CoreError::ModelError(format!("{}", e)));
            }
        };
        self.observe_provider_response(
            "chat_for_model",
            &request,
            0,
            true,
            started,
            serde_json::json!({ "status": "completed" }),
        )
        .await;

        self.parse_non_stream_response(response).await
    }

    /// 非流式响应 → 推理五元组的共享解析（路由与定向路径共用，语义不变）。
    async fn parse_non_stream_response(
        &mut self,
        response: sinocode_models::types::ChatResponse,
    ) -> CoreResult<(
        String,
        Vec<ToolCall>,
        Option<sinocode_models::types::Usage>,
        Option<crate::stream_rules::RuleTriggerResult>,
        Option<String>,
    )> {
        let thinking = response.thinking;
        let usage = Some(response.usage);

        let choice = response
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

        let content = choice.message.content.as_text();
        // 非流式路径同样要把思考（及 Anthropic 签名）随助手消息持久化：
        // 此前 response.thinking 没有任何消费方，非流式回退轮次的思考被整体丢弃。
        // v1.0.557：同时补发一条 Thinking 事件——前端实时视图只认 Thinking
        // 事件累加渲染，只落历史不发事件会让整轮思考在界面上消失（实测
        // magpie 网关整会话 0 条 Thinking 事件、content 全为空串）。
        // 另补 had_thinking 复位：此前只在有思考时置 true，无思考轮次会残留
        // 上一轮的 true，误导 provider_guardrail_notice 判定。
        self.last_inference_had_thinking = false;
        self.last_inference_reasoning = None;
        self.last_inference_reasoning_signature = None;
        let mut reasoning_text: Option<String> = None;
        if let Some(block) = thinking {
            if !block.thinking.trim().is_empty() {
                reasoning_text = Some(block.thinking);
                self.last_inference_reasoning_signature = block.signature;
            }
        } else if let Some(reasoning) = choice.message.reasoning_content.as_deref() {
            if !reasoning.trim().is_empty() {
                reasoning_text = Some(reasoning.to_string());
            }
        }
        if let Some(reasoning) = reasoning_text {
            self.last_inference_had_thinking = true;
            self.last_inference_reasoning = Some(reasoning.clone());
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Thinking { content: reasoning })
                .await;
        }
        let tool_calls = choice.message.tool_calls.unwrap_or_default();
        let finish_reason = Some(choice.finish_reason);

        // 非流式也要检查规则
        let trigger = self.stream_rules.check(&content);
        if let Some(ref t) = trigger {
            let trigger_count = self.stream_rules.trigger_count(&t.rule_name);
            let _ = self
                .event_tx
                .send(AgentStreamEvent::RuleTriggered {
                    rule_name: t.rule_name.clone(),
                    matched_text: t.matched_text.clone(),
                    reminder: t.reminder.clone(),
                    trigger_count,
                })
                .await;
        }

        Ok((content, tool_calls, usage, trigger, finish_reason))
    }

    /// 从流式响应中收集完整内容和工具调用
    pub(super) async fn collect_stream(
        &mut self,
        mut stream: Box<
            dyn futures::Stream<Item = sinocode_models::error::ModelResult<ChatStreamChunk>>
                + Unpin
                + Send,
        >,
    ) -> CoreResult<(
        String,
        Vec<ToolCall>,
        Option<sinocode_models::types::Usage>,
        Option<crate::stream_rules::RuleTriggerResult>,
        Option<String>,
    )> {
        let mut content = String::new();
        let mut tool_calls_map: std::collections::HashMap<u32, ToolCall> =
            std::collections::HashMap::new();
        // 传输层取证：记下本轮开始前的 SSE 载荷丢弃计数，结束时取差值，
        // 用于判断「参数为空」是否发生在解析层（见下方工具参数诊断）。
        let sse_drops_before = sinocode_models::provider::sse_parse_drop_count();
        let mut last_usage: Option<sinocode_models::types::Usage> = None;
        let mut rule_trigger: Option<crate::stream_rules::RuleTriggerResult> = None;
        let mut finish_reason: Option<String> = None;
        // 重置思考标志（在本次推理中如果收到 thinking delta 会被设为 true）
        self.last_inference_had_thinking = false;
        // 重置累计思考内容（v1.0.444：随助手消息持久化用）
        self.last_inference_reasoning = None;
        self.last_inference_reasoning_signature = None;
        // 本轮累计的思考文本（delta 思考 + 末尾 message 兜底思考）
        let mut reasoning_accumulated = String::new();
        // Anthropic thinking 块签名（signature_delta），随助手消息持久化
        let mut reasoning_signature: Option<String> = None;

        // ── 思考增量限流缓冲 ──
        // 高频率 thinking 增量若逐条发送，会洪泛前端 IPC 与渲染主线程
        // （冻结根因之一：单次任务 5000+ 条 Thinking 事件拖垮 UI）。
        // 50ms 内合并多个小块为一条 Thinking 事件；缓冲超 200 字符立即冲刷。
        let mut thinking_buffer = String::new();
        let mut last_thinking_flush = std::time::Instant::now();
        let thinking_flush_interval = std::time::Duration::from_millis(50);
        const THINKING_BUFFER_MAX: usize = 200;
        let thinking_tx = self.event_tx.clone();
        let flush_thinking = |buffer: &mut String, last_flush: &mut std::time::Instant| {
            if buffer.is_empty() {
                return;
            }
            // 通道满时把内容回填缓冲，下一轮冲刷重试。此前 try_send 失败即丢弃
            // 整段思考，前端实时输出会整词/整句缺失（落盘内容完整，重开会话才正常）。
            // 只有通道关闭（接收端已不存在）才真正放弃。
            match thinking_tx.try_send(AgentStreamEvent::Thinking {
                content: std::mem::take(buffer),
            }) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(AgentStreamEvent::Thinking {
                    content,
                })) => {
                    buffer.push_str(&content);
                }
                Err(_) => {}
            }
            *last_flush = std::time::Instant::now();
        };

        // ── 正文增量限流缓冲（对标 Pi Progress 节流）──
        // 此前每个 chunk 的 content 增量都逐条 try_send Token 事件，
        // 前端 IPC 渲染慢时 1024 容量通道被填满后正文被静默丢弃
        // （有真实事故记录：GUI 卡顿反压推理，输出残缺）。
        // 现在 100ms 内合并多个小块为一条 Token 事件；缓冲超 512 字符立即冲刷。
        // 语义不变：最终所有正文内容都会送达，只是事件条数大幅减少。
        let mut token_buffer = String::new();
        let mut last_token_flush = std::time::Instant::now();
        let token_flush_interval = std::time::Duration::from_millis(100);
        const TOKEN_BUFFER_MAX: usize = 512;
        let token_tx = self.event_tx.clone();
        let flush_token = |buffer: &mut String, last_flush: &mut std::time::Instant| {
            if buffer.is_empty() {
                return;
            }
            // 与思考事件同理：通道满时回填缓冲、下一轮重试，避免实时正文残缺。
            match token_tx.try_send(AgentStreamEvent::Token(std::mem::take(buffer))) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(AgentStreamEvent::Token(
                    content,
                ))) => {
                    buffer.push_str(&content);
                }
                Err(_) => {}
            }
            *last_flush = std::time::Instant::now();
        };

        // ── 无正文输出超时检测 ──
        // 模型持续输出 thinking/工具调用但从不产出正文 Token 时，idle 超时与
        // 总超时都无法及时兜底（thinking 数据持续流动使连接保持活跃），
        // 导致 Agent 长时间空转（"无限思考"或"思考+工具调用循环"）。
        // 超过阈值即强制中断本次推理。
        let thinking_only_timeout_secs = self.config.thinking_only_timeout_secs;
        let thinking_only_enabled = thinking_only_timeout_secs > 0;
        let thinking_only_timeout = std::time::Duration::from_secs(thinking_only_timeout_secs);
        // 最近一次正文 Token 输出的时间点。仅正文重置；thinking/工具调用不重置，
        // 否则"思考+工具调用循环"会不断刷新计时器导致超时永远失效（冻结根因）。
        let mut last_content_instant = std::time::Instant::now();
        // 是否已产生任何输出（thinking/工具调用/正文），用于区分"无输出"与"空转循环"
        let mut has_any_output = false;

        // ── 退化思考流熔断（v1.0.389）──
        // 实测故障（9-25 08:03 会话）：模型思考流退化为重复垃圾——单个 turn 内
        // 1247 条 "lock"/"locklock" 增量，共 1263 条 Thinking 事件。此时连接始终
        // 有数据、idle 超时永不触发，只能等 thinking_only_timeout（默认 180s）兜底，
        // 用户看到的是"回答完就没完没了地思考"。
        // 这里对"尚未产出任何正文"的思考流做内容退化检测，命中即立刻熔断；
        // 判定规则见 DEGENERATE_THINKING_* 常量与 detect_degenerate_thinking。
        let mut thinking_total_len: usize = 0;
        let mut thinking_distinct: std::collections::HashSet<char> =
            std::collections::HashSet::new();
        let mut last_thinking_delta: Option<String> = None;
        let mut last_thinking_delta_repeat: usize = 0;

        // M6 加固：流式推理过程支持取消
        //
        // 此前 `while let Some(chunk_result) = stream.next().await` 会阻塞在 stream 上，
        // 即使用户已触发 cancellation_token，仍需等待下一个 chunk 到达才能退出。
        // 改造为 `tokio::select! { biased; 取消分支优先; stream.next() 分支 }`：
        // - 取消信号到达时立即退出循环（保留已收集的部分内容/tool_calls）
        // - stream 自然结束（None）或收到 chunk 时走原逻辑
        //
        // 注意：取消退出后不返回 Err，而是按"正常结束"处理已收集到的部分内容，
        // 让 step_infer 走完整路径（处理 tool_calls/文本响应），后续循环边界
        // 的 is_cancelled() 检查会终止循环。这避免了"取消即丢弃已生成内容"，
        // 同时仍能快速响应取消信号。
        //
        // 流式 idle 超时
        // 在两个 chunk 之间若超过 idle_timeout 无数据，认为连接已断，
        // 触发流中断处理（保留已收集内容，避免无限等待）。
        let idle_timeout_secs = self.config.stream_idle_timeout_secs;
        let idle_timeout = if idle_timeout_secs > 0 {
            Some(std::time::Duration::from_secs(idle_timeout_secs))
        } else {
            None
        };
        let mut idle_missed_count: u32 = 0;
        // idle 超时最多重试 1 次后放弃（共 2 次超时后终止）
        // 关键修复：原重试 2 次（共 3 次超时）太长，会导致 LLM 长考时等待时间过长
        const MAX_IDLE_RETRIES: u32 = 1;

        // 应用层心跳事件
        //
        // 在流式推理期间定期发送 StreamKeepalive 事件，让客户端知道连接仍然活跃。
        // 防止 SSE 代理/负载均衡器因空闲超时断开连接。
        // 使用独立 task 实现，不干扰 collect_stream 主循环的 select! 逻辑。
        // cancellation_token 触发时自动终止。
        let keepalive_tx = self.event_tx.clone();
        let keepalive_token = self.cancellation_token.clone();
        let keepalive_handle = tokio::spawn(async move {
            // 心跳间隔：15 秒（比常见代理超时 60 秒短得多）
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
            // 跳过第一次立即触发（刚连接时不需要心跳）
            interval.tick().await;
            loop {
                tokio::select! {
                    biased;
                    _ = keepalive_token.cancelled() => break,
                    _ = interval.tick() => {
                        let _ = keepalive_tx.try_send(AgentStreamEvent::StreamKeepalive {
                            timestamp: chrono::Utc::now().to_rfc3339(),
                        });
                    }
                }
            }
        });

        // TT-004: 真实 token 捕获的跨 chunk 累积器（审查修复）。
        // SSE 形态下 token id 随内容块到达、usage 只在收尾块（choices 为空），
        // 原实现只看「当前 chunk 同时带 usage 和 token id」——真实 vLLM/SGLang
        // 流几乎从不满足，捕获能力实际永不触发。这里按流累积，结束时统一落盘。
        let mut token_capture = crate::harness_intel::TokenCapture {
            session_id: self.session_id.clone().unwrap_or_default(),
            model: self.model_name().to_string(),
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

        loop {
            let chunk_result = if let Some(timeout_dur) = idle_timeout {
                tokio::select! {
                    biased;
                    _ = self.cancellation_token.cancelled() => {
                        info!("推理流被用户取消（已收集 content 长度={}，tool_calls={})",
                            content.len(), tool_calls_map.len());
                        break;
                    }
                    _ = tokio::time::sleep(timeout_dur) => {
                        // idle 超时
                        idle_missed_count += 1;
                        warn!(
                            "流式响应 idle 超时（{}秒无数据），第 {} 次超时（已收集 content 长度={}，tool_calls={}）",
                            idle_timeout_secs, idle_missed_count,
                            content.len(), tool_calls_map.len()
                        );

                        // 关键修复：idle 超时后直接 break，不再 continue 重试
                        // 原逻辑 continue 会导致反复触发 idle timeout，累计等待时间过长
                        if idle_missed_count > MAX_IDLE_RETRIES {
                            // 真正放弃：连续 2 次 idle 超时，终止本轮流式收集。
                            // 此刻值得对用户诚实提示一次：已收集内容可能不完整。
                            // 注意：终止分支**不能**再发下面的「继续等待」中性提示——
                            // 否则用户会先看到「正在继续等待，最多再等 N 秒」，紧接着
                            // 又看到「已终止本轮收集」，语义自相矛盾（本轮已经结束）。
                            let _ = self.event_tx.try_send(AgentStreamEvent::Warning(
                                "流式响应连续空闲超时，已终止本轮收集，已生成内容可能不完整。若回复异常请重试。".to_string(),
                            ));
                            warn!("流式响应 idle 超时达到最大重试次数 {}，终止流式收集", MAX_IDLE_RETRIES);
                            if finish_reason.is_none() {
                                finish_reason = Some("stream_idle_timeout".to_string());
                            }
                            break;
                        }

                        // 自愈行为：仅「本次超时后仍会继续等待」时才发中性提示。
                        // 这是模型可自愈的内部事件（网络抖动 / LLM 长考），不打断本轮。
                        //
                        // 但不能**完全静默**：2026-12-08 会话实证（session_202612081919315410001），
                        // 上游先卡 72s 才回响应头、随后 360s 零字节，用户在这 6 分 53 秒里
                        // 只看到「思考中」，既不知道上游已无响应，也不知道还要等多久。
                        // 此处补一条**中性**提示（`System` → 前端灰色信息框，不用警告色，
                        // 与「已保存」等回执同口径）：自愈不打断流程，但等待不再毫无反馈。
                        warn!(
                            "流式响应 idle 超时（{}秒无数据），第 {} 次超时，继续等待（自愈）",
                            idle_timeout_secs, idle_missed_count
                        );
                        let _ = self
                            .event_tx
                            .try_send(AgentStreamEvent::System(idle_timeout_soft_notice(
                                idle_timeout_secs,
                            )));
                        // 第一次超时后继续等待，但如果再次超时就终止
                        continue;
                    }
                    chunk = stream.next() => match chunk {
                        Some(c) => c,
                        None => break,
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = self.cancellation_token.cancelled() => {
                        info!("推理流被用户取消（已收集 content 长度={}，tool_calls={})",
                            content.len(), tool_calls_map.len());
                        break;
                    }
                    chunk = stream.next() => match chunk {
                        Some(c) => c,
                        None => break,
                    }
                }
            };

            match chunk_result {
                Ok(mut chunk) => {
                    // 收到新数据，重置 idle 超时计数器（连接活跃）
                    idle_missed_count = 0;

                    // TT-004: 引擎返回的真实 token id 跨 chunk 累积（普通
                    // provider 三个字段都是 None，零开销；usage 收尾块与
                    // token 内容块分离也能正确合并）。
                    token_capture.merge_chunk(
                        chunk.prompt_token_ids.take(),
                        chunk.completion_token_ids.take(),
                        chunk.per_token_logps.take(),
                    );
                    // P0: provider 解析层的质量告警与 logprob 模式并入捕获。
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

                    // 提取 usage（最后一个 chunk 可能包含）
                    if let Some(usage) = chunk.usage {
                        // 流式 usage 实时更新
                        // 在流式过程中收到 usage 时立即更新会话级统计，
                        // 即使推理被中断（取消或错误），已收到的 usage 也能被记录
                        if let Some(sid) = &self.session_id {
                            // R15-DEEP-037: u32 加法先于 as u64 转换，两者之和超 u32::MAX 时
                            // debug 模式 panic、release 模式 wrap-around，导致 token 统计错误。
                            // 修复：先转 u64 再相加（对比 agent/ 的正确写法）。
                            let total =
                                (usage.prompt_tokens as u64) + (usage.completion_tokens as u64);
                            let output = usage.completion_tokens as u64;
                            if total > 0 {
                                crate::session_metrics::record_token_usage(sid, total, output);
                            }
                        }
                        last_usage = Some(usage);
                    }

                    // thinking 块签名（Anthropic signature_delta，choices 为空）
                    if let Some(signature) = chunk.thinking_signature {
                        if !signature.is_empty() {
                            reasoning_signature = Some(signature);
                        }
                    }

                    for choice in chunk.choices {
                        // 捕获 finish_reason（最后一个 chunk 会携带）
                        if let Some(fr) = choice.finish_reason {
                            finish_reason = Some(fr);
                        }

                        // 处理思考增量（扩展思考模式）
                        //
                        // v1.0.436 P1：见 `extract_stream_thinking`——
                        // 同时读 thinking 与 reasoning_content 两个并列来源。
                        let thinking_delta = extract_stream_thinking(&choice.delta);
                        if let Some(thinking_delta) = thinking_delta {
                            self.last_inference_had_thinking = true;
                            // v1.0.444：累计思考内容，随助手消息持久化（含末尾 message 兜底思考）
                            reasoning_accumulated.push_str(&thinking_delta);
                            has_any_output = true;
                            // v1.0.389：退化思考流统计（熔断判定在主循环末尾统一执行）
                            thinking_total_len += thinking_delta.chars().count();
                            if thinking_distinct.len() <= DEGENERATE_THINKING_MAX_DISTINCT_CHARS {
                                for ch in thinking_delta.chars() {
                                    thinking_distinct.insert(ch);
                                    if thinking_distinct.len()
                                        > DEGENERATE_THINKING_MAX_DISTINCT_CHARS
                                    {
                                        break;
                                    }
                                }
                            }
                            if last_thinking_delta.as_deref() == Some(thinking_delta.as_str()) {
                                last_thinking_delta_repeat += 1;
                            } else {
                                last_thinking_delta = Some(thinking_delta.clone());
                                last_thinking_delta_repeat = 1;
                            }
                            // 限流合并：累积到缓冲，按时间/大小阈值批量发送，
                            // 避免高频率 thinking 事件洪泛前端（冻结根因之一）
                            thinking_buffer.push_str(&thinking_delta);
                            if last_thinking_flush.elapsed() >= thinking_flush_interval
                                || thinking_buffer.len() >= THINKING_BUFFER_MAX
                            {
                                flush_thinking(&mut thinking_buffer, &mut last_thinking_flush);
                            }
                        }

                        // 处理文本增量
                        if let Some(token) = choice.delta.content {
                            // 先冲刷思考缓冲，保证思考内容在正文之前显示
                            flush_thinking(&mut thinking_buffer, &mut last_thinking_flush);
                            // 收到正文输出，重置无正文超时计时
                            last_content_instant = std::time::Instant::now();
                            has_any_output = true;
                            content.push_str(&token);
                            // 发送流式 Token 事件（节流缓冲：合并小增量，降低前端 IPC 压力）
                            token_buffer.push_str(&token);
                            if last_token_flush.elapsed() >= token_flush_interval
                                || token_buffer.len() >= TOKEN_BUFFER_MAX
                            {
                                flush_token(&mut token_buffer, &mut last_token_flush);
                            }

                            // TTSR: 检查流式规则
                            if let Some(trigger) = self.stream_rules.check(&content) {
                                let trigger_count =
                                    self.stream_rules.trigger_count(&trigger.rule_name);
                                // R4.3i: try_send 避免通道满时阻塞推理循环
                                if self
                                    .event_tx
                                    .try_send(AgentStreamEvent::RuleTriggered {
                                        rule_name: trigger.rule_name.clone(),
                                        matched_text: trigger.matched_text.clone(),
                                        reminder: trigger.reminder.clone(),
                                        trigger_count,
                                    })
                                    .is_err()
                                {
                                    tracing::debug!(
                                        "RuleTriggered 事件因通道满被丢弃: rule={}",
                                        trigger.rule_name
                                    );
                                }
                                rule_trigger = Some(trigger);
                                // 中止当前生成流
                                break;
                            }
                        }

                        // 处理工具调用增量
                        if let Some(deltas) = choice.delta.tool_calls {
                            // 工具调用也是"输出"，但不重置无正文超时计时器
                            has_any_output = true;
                            // 引擎归一 B0：按需把增量透出给需要「调用中」预览的前端。
                            // 默认关闭（config.emit_tool_call_delta），避免高频噪声。
                            let emit_delta = self.config.emit_tool_call_delta;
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

                                let mut delta_id = None;
                                let mut delta_name = None;
                                let mut delta_args = None;
                                if let Some(id) = delta.id {
                                    if !id.is_empty() {
                                        entry.id = id.clone();
                                        delta_id = Some(id);
                                    }
                                }
                                if let Some(name) = delta.name {
                                    if !name.is_empty() {
                                        entry.function.name = name.clone();
                                        delta_name = Some(name);
                                    }
                                }
                                if let Some(args) = delta.arguments {
                                    entry.function.arguments.push_str(&args);
                                    delta_args = Some(args);
                                }
                                if emit_delta
                                    && (delta_id.is_some()
                                        || delta_name.is_some()
                                        || delta_args.is_some())
                                {
                                    let _ =
                                        self.event_tx.try_send(AgentStreamEvent::ToolCallDelta {
                                            index: delta.index,
                                            id: delta_id,
                                            name: delta_name,
                                            arguments: delta_args,
                                        });
                                }
                            }
                        }
                    }

                    // v1.0.389：退化思考流熔断（判定规则见 DEGENERATE_THINKING_* 常量）。
                    // 仅在尚未产出任何正文时生效；命中立即中断本次推理，不再等
                    // thinking_only_timeout（默认 180s），避免长时间空转。
                    if content.is_empty() {
                        if let Some(reason) = Self::detect_degenerate_thinking(
                            thinking_total_len,
                            thinking_distinct.len(),
                            last_thinking_delta_repeat,
                        ) {
                            warn!(
                                "检测到退化的思考流（{}），立即中断本次推理，避免长时间空转",
                                reason
                            );
                            if self.event_tx.try_send(AgentStreamEvent::Warning(format!(
                                "模型思考输出已退化为重复内容（{}），已中断本次推理并自动重试；若反复出现，建议更换模型或简化任务。",
                                reason
                            ))).is_err() {
                                tracing::trace!("Warning 事件因通道满被丢弃");
                            }
                            break;
                        }
                    }

                    // 无正文输出超时检测：已产生 thinking/工具调用但超过阈值无正文 Token，
                    // 强制中断本次推理，防止模型"无限思考"或"思考+工具调用循环"死循环
                    // 拖垮 Agent 与前端（冻结根因）。
                    //
                    // v1.0.460：不再向用户发 Warning。中断后主循环会自动重试下一轮迭代，
                    // 绝大多数情况一次重试即恢复（2026-10-12 18:23 实测：两次中断任务都
                    // 立即继续），旧文案「请简化任务或更换模型后重试」对用户是误导——
                    // 用户什么都不用做。真正的病态循环由上层护栏接管并给出准确提示：
                    // 低产出分级提示 → 模型切换 → 全程无正文止损（各自的 Warning/Error
                    // 文案均如实描述动作）。此处仅保留日志供诊断。
                    if thinking_only_enabled
                        && has_any_output
                        && last_content_instant.elapsed() >= thinking_only_timeout
                    {
                        warn!(
                            "流式响应 {}s 无正文输出（仅 thinking/工具调用），强制中断本次推理（已收集 thinking 长度={}），自动重试下一轮",
                            thinking_only_timeout_secs,
                            thinking_buffer.len()
                        );
                        break;
                    }

                    // 如果规则触发，中止整个流
                    if rule_trigger.is_some() {
                        break;
                    }
                }
                Err(e) => {
                    warn!("流式响应块错误: {}", e);
                    // 网络错误或连接中断时中断流，避免残留的不完整 tool_call 被执行
                    if content.is_empty() && tool_calls_map.is_empty() {
                        // CONC-BUG-001 修复：早返回前 abort keepalive_handle，避免泄漏
                        // 注意：keepalive_handle 是 JoinHandle<()> 而非 Option，
                        // 直接调用 abort() 即可（abort 是幂等的，重复调用无副作用）
                        keepalive_handle.abort();
                        return Err(CoreError::ModelError(format!(
                            "流式响应在收到任何数据前失败: {}",
                            e
                        )));
                    }
                    // 流以错误中断且未收到 finish_reason：标记为 stream_interrupted，
                    // 让下游把本次输出当作"不完整"处理（截断续写 / 损坏 tool_call 过滤），
                    // 避免残缺内容被当作正常完成导致任务静默终止。
                    if finish_reason.is_none() {
                        finish_reason = Some("stream_interrupted".to_string());
                        let msg = format!("流式响应中断（{}），已收集内容将尝试自动续写", e);
                        warn!("{}", msg);
                        if self
                            .event_tx
                            .try_send(AgentStreamEvent::Warning(msg))
                            .is_err()
                        {
                            tracing::trace!("流中断 Warning 事件因通道满被丢弃");
                        }
                    }
                    break;
                }
            }
        }

        // ── v1.0.473：流"干净结束"却从未收到 finish_reason 的截断识别 ──
        //
        // 会话实证（session_202610142017044380000）：z-ai 系网关的 SSE 流
        // **从不携带 finish_reason**（该会话 106 轮推理全部为 None），且会在
        // 模型写完引子、正要发出工具调用的瞬间掐断流——正文止于
        // 「…互不重叠：」，工具调用一个都没流出来。
        //
        // 因为结束是"干净"的（无 Err、无 idle 超时），既有的 stream_interrupted
        // 哨兵（只在 Err 分支设置）不触发；下游 classify_assistant_step 对
        // finish_reason=None 也无任何防御 → 半截话被当作最终回复 → 任务带着
        // "现在并行派发 N 个子代理："这句口头话术静默 Completed（用户不得不
        // 手动催三次「你再派出若干个子代理」）。
        //
        // 判据：**从未收到 finish_reason** + 正文以延续性标点（冒号/逗号/顿号）
        // 结尾。正常完成的回复不会以这些标点收尾，命中即判定为输出被截断，
        // 补 stream_interrupted 哨兵 → 下游走「自动续写 / ThinkOnly 重试」，
        // 而不是收尾 Done。
        //
        // 排除三种"不应判为截断"的情形：
        // - rule_trigger：流规则命中，由 step_infer 注入提醒后重试（非截断）；
        // - 用户取消：应当保留已生成内容直接收尾，不算任务被截断；
        // - 本轮已收到工具调用：那句「…如下：」后面确实跟着结构化调用，
        //   本轮是正常 Continue；若在此判截断会把整批合法工具调用按
        //   「截断批次一律不执行」过滤掉（filter_truncated_tool_calls），
        //   反而毁掉正常流程。
        if finish_reason.is_none()
            && rule_trigger.is_none()
            && !self.cancellation_token.is_cancelled()
            && tool_calls_map.is_empty()
            && Self::content_ends_mid_sentence(&content)
        {
            finish_reason = Some("stream_interrupted".to_string());
            let msg = "流式响应结束但未收到 finish_reason，且正文以延续性标点结尾（疑似被网关截断），本次输出按不完整处理".to_string();
            warn!("{}", msg);
            if self
                .event_tx
                .try_send(AgentStreamEvent::Warning(msg))
                .is_err()
            {
                tracing::trace!("截断判定 Warning 事件因通道满被丢弃");
            }
        }

        // 流结束/中断，冲刷残留的思考与正文缓冲（保证最后一段内容不丢失）。
        // 流已结束、没有下一次冲刷机会，这里改用带超时的 send().await：
        // 通道满时等待消费端腾出空间，而不是像 try_send 那样把尾段直接丢掉。
        if !thinking_buffer.is_empty() {
            let content = std::mem::take(&mut thinking_buffer);
            match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                thinking_tx.send(AgentStreamEvent::Thinking { content }),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(_)) => tracing::trace!("流结束时思考事件发送失败：接收端已关闭"),
                Err(_) => tracing::warn!("流结束时思考事件发送超时（通道持续满），末尾思考未送达"),
            }
        }
        if !token_buffer.is_empty() {
            let content = std::mem::take(&mut token_buffer);
            match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                token_tx.send(AgentStreamEvent::Token(content)),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(_)) => tracing::trace!("流结束时正文事件发送失败：接收端已关闭"),
                Err(_) => tracing::warn!("流结束时正文事件发送超时（通道持续满），末尾正文未送达"),
            }
        }

        // 将工具调用按索引排序
        let mut tool_calls: Vec<(u32, ToolCall)> = tool_calls_map.into_iter().collect();
        tool_calls.sort_by_key(|(idx, _)| *idx);

        // R13-F6: 用户取消时丢弃所有 tool_calls，避免不完整的 tool_call
        // （如 arguments JSON 不完整、id/name 缺失）被执行导致混乱错误。
        // 用户取消意图是不再执行任何操作，应保留已生成内容作为响应。
        if self.cancellation_token.is_cancelled() && !tool_calls.is_empty() {
            warn!(
                "用户取消时丢弃 {} 个不完整 tool_calls（保留已生成 content 长度={}）",
                tool_calls.len(),
                content.len()
            );
            tool_calls.clear();
        }

        let tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();

        // 修复不完整的工具调用（空工具名或空 ID）
        //
        // 策略（experimental_repairToolCall 机制）：
        // - 不丢弃不完整的 tool_call（会导致模型任务意图丢失，任务直接结束）
        // - name 为空但 id 不为空：保留，让 step_execute 补占位 tool_result 反馈给模型
        // - id 为空但 name 不为空：生成临时 id，确保后续配对正常
        // - 两者都为空：丢弃（无意义的 tool_call）
        let before_count = tool_calls.len();
        let mut warnings_collected: Vec<String> = Vec::new();
        // 同批同名 tool_call 若都缺 id，`_auto_{name}` 会互相碰撞：下游按 id
        // 配对 tool_result（HashSet 命中即 remove），第二条结果会被判为孤立并删除，
        // 请求变成「2 个同 id 调用只配 1 个结果」→ provider 400 + 丢结果。
        // 这里用已占用 id 集合保证临时 id 批内唯一。
        let mut used_ids: std::collections::HashSet<String> = tool_calls
            .iter()
            .filter(|tc| !tc.id.is_empty())
            .map(|tc| tc.id.clone())
            .collect();
        let tool_calls: Vec<ToolCall> = tool_calls
            .into_iter()
            .filter_map(|mut tc| {
                let name_empty = tc.function.name.is_empty();
                let id_empty = tc.id.is_empty();

                if name_empty && id_empty {
                    let msg = "丢弃完全无效的 tool_call（name 和 id 均为空）".to_string();
                    warn!("{}", msg);
                    warnings_collected.push(msg);
                    return None;
                }

                if id_empty && !name_empty {
                    let temp_id = unique_temp_tool_call_id(&tc.function.name, &mut used_ids);
                    let msg = format!("tool_call 缺少 id，生成临时 id: '{}'", temp_id);
                    warn!("{}", msg);
                    warnings_collected.push(msg);
                    tc.id = temp_id;
                }

                if name_empty && !id_empty {
                    let msg = format!(
                        "保留空名 tool_call（id='{}'），将由 step_execute 反馈给模型重新发起",
                        tc.id
                    );
                    warn!("{}", msg);
                    warnings_collected.push(msg);
                }

                Some(tc)
            })
            .collect();
        if tool_calls.len() < before_count {
            // R9-IMPROVE-006 (AGENT-008): 修复格式串参数重复 bug。
            // 此前 before_count 重复传入两次，导致消息显示"处理了 X 个（X → Y）"，
            // 第一个 X 应为丢弃数（before_count - tool_calls.len()），意义不明。
            let dropped = before_count - tool_calls.len();
            let msg = format!(
                "处理了 {} 个不完整的 tool_call（原 {} 个 → 保留 {} 个，丢弃 {} 个）",
                before_count,
                before_count,
                tool_calls.len(),
                dropped
            );
            warn!("{}", msg);
            warnings_collected.push(msg);
        }

        // ── 工具参数完整性闸门（对标 Pi `parseToolCallArguments` + `stopReason=length` 批处理）──
        //
        // 会话实证 session_202611042048359350000（20:48）：模型想写一份很长的
        // performance-analysis.md，write_file 的 `content` 在流式传输中被截断，
        // 旧逻辑用 `repair_json_arguments` 补 `}` 把半截串「救」成合法 JSON
        // （`{"file_path":"..."}`，或 content 被截短的合法对象）。因为补出来的
        // JSON **语法合法**，它能通过 `arg_diags`、`filter_truncated_tool_calls`
        // （只丢空/`{}`/`null`）、空参守卫，一路走到执行器才报
        // `"content" is a required property`；模型据此连续 **47 次** 原样重发同一组
        // 坏参数，任务彻底卡死。edit_file 缺 `new_str` 同理（13 次）。
        //
        // Pi 的做法是：一次工具调用结束后，参数文本必须**原样**是完整合法 JSON；
        // 截断/损坏一律不 salvage、不执行，同批调用整批失败并把原始文本回给模型
        // （`json-parse.ts:106` 的 `argumentsError` + `agent-loop.ts` 的
        // `failToolCallsFromTruncatedMessage`）。这里复用现成的
        // `step_decide` 批处理失败化分支：把 finish_reason 标成
        // `tool_arguments_truncated`（已登记进 `TRUNCATED_FINISH_REASONS`），
        // `step_decide` 会为同批每个调用补失败 tool_result、不执行任何调用，
        // 并明确提示模型「参数没传完、拆小调用重发」，从根上打断重试死循环。
        //
        // 2026-11-29 10:07 修正（wait_agent `{}` / `{"agent_id":...}`）：
        // 「JSON 文本被截断」与「合法 JSON 缺必填字段」是两种成因，原来都被
        // 贴上「参数在流式传输中被截断/损坏」并弹黄色诊断，后者其实是模型
        // 字段名写错/漏填（尤其延迟工具：schema 不在模型清单里，它只能猜）。
        // 这里只给前者弹传输故障诊断；两者仍整批失败化，但由 step_decide
        // 按原始 arguments 给出可执行的字段名纠错提示。
        let mut arg_diags: Vec<String> = Vec::new();
        let mut arguments_truncated = false;
        let mut arguments_invalid = false;
        for tc in &tool_calls {
            let raw = tc.function.arguments.trim();
            // 使用 models 层的**共享**判定，避免本处与执行层各自漂移。
            // 空串 / 非对象 / 非法 JSON 都算「传输中被截断或模型没给全」。
            let accepts_parameters = self.tool_accepts_parameters(&tc.function.name);
            let args_check = sinocode_models::types::check_finished_tool_arguments(raw);
            // 判定「JSON 文本本身没传完」的两条互不依赖工具快照的充分条件：
            // ① 该工具本应带参数（properties 非空）却拿到空/残缺参数；
            // ② 参数文本以 `{`/`[` 开头却解析失败——这必然是被截断/损坏的
            //    JSON 结构，与工具是否需要参数无关（工具清单为空/未同步时
            //    也能拦住，避免像旧逻辑那样悄悄补 `}` 后照常执行）。
            // 零参数工具偶然出现的 `"null"` / 纯文本等不会被误报。
            let looks_like_object = raw.starts_with('{') || raw.starts_with('[');
            // 语法合法的对象若缺**业务必填参数**（排除框架注入的 intent），
            // 说明模型字段名写错或漏填。仍要整批失败化以免执行坏调用、打断
            // 「原样重发同一组坏参数」的死循环（会话实证
            // session_202611060915358590001 里 run_subagents_parallel 连发 14 次），
            // 但这是**模型侧参数错误，不是传输截断**：不弹黄色的「被截断/损坏」
            // 诊断，也不把 SSE 丢包算到它头上。具体缺哪个字段、正确字段名是什么
            // 由 step_decide 对照原始 arguments 给出（对延迟工具尤其重要——
            // 反馈里那句「对照 JSON Schema」在模型侧根本无法执行）。
            let missing_required = if args_check.is_ok() {
                serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .map(|v| {
                        let current = if raw == "{}" {
                            v
                        } else {
                            sinocode_tools::normalize_tool_args(&tc.function.name, &v).unwrap_or(v)
                        };
                        self.missing_business_required_params(&tc.function.name, &current)
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            // 只有 JSON 文本**结构性**没传完才弹截断诊断；合法 JSON 缺字段是
            // 模型笔误，给用户弹「流式传输中被截断」等于把模型笔误误报成系统 bug。
            if let Err(e) = &args_check {
                if accepts_parameters || looks_like_object {
                    arguments_truncated = true;
                    let preview: String = raw.chars().take(120).collect();
                    arg_diags.push(format!(
                        "{} 参数在流式传输中被截断/损坏（{}），原始片段：{}",
                        tc.function.name, e, preview
                    ));
                }
            } else if !missing_required.is_empty() {
                arguments_invalid = true;
            }
        }
        let sse_drops =
            sinocode_models::provider::sse_parse_drop_count().saturating_sub(sse_drops_before);
        // 只在**本轮确实出现了参数异常**时才补这条归因线索：丢包计数是进程级的
        // （并行子代理的丢包也会计进来），把它挂到每次成功轮次上纯属噪音——
        // 2026-10-31 20:10 的会话就是一次完全成功的回答后弹了这条 Warning。
        // 载荷级的取证由 openai.rs 的 note_sse_parse_drops（error 级日志）负责。
        if sse_drops > 0 && !arg_diags.is_empty() {
            arg_diags.push(format!(
                "同期有 {} 条 SSE data 载荷解析失败被丢弃",
                sse_drops
            ));
        }
        if !arg_diags.is_empty() {
            let summary = arg_diags.join("；");
            warn!("[工具参数诊断] {}", summary);
            if self
                .event_tx
                .try_send(AgentStreamEvent::Warning(format!(
                    "[工具参数诊断] {}",
                    summary
                )))
                .is_err()
            {
                warn!("[工具参数诊断] 事件通道已满，仅记入日志: {}", summary);
            }
        }
        // 复用 `step_decide` 的「输出被截断，同批工具调用全部失败化」分支。
        // 只在本轮确实产出过工具调用时覆盖 finish_reason——没有工具调用就
        // 没有需要拦下的执行，正常正文收尾不应被误标成中断。
        if !tool_calls.is_empty() {
            if arguments_truncated {
                warn!(
                    "检测到 {} 个工具调用的参数在流式传输中被截断，整批失败化、均不执行（原 finish_reason={:?}）",
                    tool_calls.len(),
                    finish_reason
                );
                finish_reason = Some("tool_arguments_truncated".to_string());
            } else if arguments_invalid {
                warn!(
                    "检测到 {} 个工具调用的参数 JSON 完整但缺少必填字段，整批失败化、均不执行（原 finish_reason={:?}）",
                    tool_calls.len(),
                    finish_reason
                );
                finish_reason = Some(
                    sinocode_models::overflow_detect::TOOL_ARGUMENTS_INVALID_FINISH_REASON
                        .to_string(),
                );
            }
        }

        // 将关键警告发送到前端（精简显示）
        if !warnings_collected.is_empty() {
            let summary = warnings_collected.join("; ");
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Warning(format!(
                    "[工具调用修复] {}",
                    summary
                )))
                .await;
        }

        // 流式结束，终止心跳 task
        keepalive_handle.abort();

        // TT-004/A2: 真实 token 捕获统一结算（计数轨迹 + 训练轨迹侧车）。
        // 收尾点放在流结束之后：兼容「usage 收尾块与 token 内容块分离」的真实 SSE
        // 形态，也覆盖取消/中断时已捕获的部分数据。普通 provider 无引擎数据时
        // 零开销、不产生任何事件。
        if let Some(sid) = &self.session_id {
            if let Some(u) = &last_usage {
                token_capture.prompt_tokens = u.prompt_tokens;
                token_capture.completion_tokens = u.completion_tokens;
            }
            let adapter = self.provider.adapter_tag().map(str::to_string);
            crate::trajectory::settle_token_capture(
                sid,
                &mut token_capture,
                adapter.as_deref(),
                "main_loop",
            );
        }

        // v1.0.444：持久化本轮累计思考内容（仅当确有思考时），供助手消息携带，
        // 避免推理模型在仅工具调用轮次里思考被整体丢失。
        self.last_inference_reasoning = if reasoning_accumulated.trim().is_empty() {
            None
        } else {
            Some(reasoning_accumulated)
        };
        // 签名只在有思考文本时才有回放价值
        self.last_inference_reasoning_signature = if self.last_inference_reasoning.is_some() {
            reasoning_signature
        } else {
            None
        };

        Ok((content, tool_calls, last_usage, rule_trigger, finish_reason))
    }

    /// 工具的 JSON Schema 是否声明了参数（`properties` 非空）。
    ///
    /// 用于区分「本来就是零参数工具」与「参数在链路上丢了」，避免对前者误报。
    /// 注意不能用 `required` 判断：本仓库多个文件类工具刻意把 `required` 留空，
    /// 改由执行器给出带正确形态示例的错误（见 `sinocode-tools` registry）。
    pub(super) fn tool_accepts_parameters(&self, name: &str) -> bool {
        let schema = Self::tool_schema(name, &self.tools, &self.executor);
        schema
            .as_ref()
            .and_then(|s| s.get("properties"))
            .and_then(|properties| properties.as_object())
            .map(|properties| !properties.is_empty())
            .unwrap_or(false)
    }

    /// 工具 schema 中**业务必填参数**（排除框架注入的 `intent`）是否缺失。
    ///
    /// 【必须排除 intent】`tool_to_definition`（`convert.rs:103`）会给所有活跃工具
    /// 的 schema 无条件注入 `intent` 进 `required`（`convert.rs:28-69`，供前端紧凑
    /// 展示调用意图）。若直接判「required 非空」，则 `read_file` / `search_files` /
    /// `list_directory` 这些**本可合法以 `{}` 调用**的活跃工具都会恒被判为丢参，
    /// 连同批其它合法调用一起失败化——这是 19fcd263 引入的真实回归。
    /// 因此这里只从 registry 的**原始** schema 取 required，并剔除 `intent`。
    /// 返回缺失的参数名列表（含 `{}` 与 `{"intent":...}` 两种形态）。
    pub(super) fn missing_business_required_params(
        &self,
        name: &str,
        args: &serde_json::Value,
    ) -> Vec<String> {
        let Some(obj) = args.as_object() else {
            return Vec::new();
        };
        let schema = Self::tool_schema(name, &self.tools, &self.executor);
        let Some(schema) = schema.as_ref() else {
            return Vec::new();
        };
        let mut required: Vec<&str> = schema
            .get("required")
            .and_then(|r| r.as_array())
            .map(|values| values.as_slice())
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str())
            .collect();
        // JSON Schema `anyOf: [{"required":["path"]}, ...]` 表达的是
        // 「别名至少给一个」；核心层必须把它读成`未满足的分支`，
        // 否则 write_file 只声明 content required 时，路径别名约束会被静默忽略。
        if let Some(alternatives) = schema.get("anyOf").and_then(|value| value.as_array()) {
            let satisfied = alternatives.iter().any(|alternative| {
                alternative
                    .get("required")
                    .and_then(|value| value.as_array())
                    .map(|keys| {
                        keys.iter()
                            .filter_map(|value| value.as_str())
                            .all(|key| obj.contains_key(key))
                    })
                    .unwrap_or(false)
            });
            if !satisfied {
                for alternative in alternatives {
                    let keys: Vec<&str> = alternative
                        .get("required")
                        .and_then(|value| value.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|value| value.as_str())
                        .collect();
                    required.extend(keys);
                }
            }
        }
        required
            .into_iter()
            // intent 是框架注入的展示字段，不是业务参数；模型漏填它不该被当成丢参。
            .filter(|key| *key != "intent")
            .filter(|key| !obj.contains_key(*key))
            .map(str::to_string)
            .collect()
    }

    /// 取工具 schema：**一律以 registry 的原始 schema 为准**。
    ///
    /// v1.0.440 起延迟工具（write_file / run_subagents_parallel / 会话历史工具等）
    /// 平时停在 registry 延迟池，不进 `self.tools`；模型按名字盲调时由 agent 层
    /// 直接拦截或 executor 当场装载。旧实现只查 `self.tools`，对这些工具恒返回
    /// false，`collect_stream` 的参数完整性闸门因此对它们完全失效——
    /// 会话实证 session_202611060915358590001 里 `run_subagents_parallel` 的
    /// 参数整段丢失成 `{}` 后连续 14 次被执行器报「缺少 tasks」。
    /// `registry.get()` 覆盖活跃表、延迟池与 MCP 按需目录。
    ///
    /// **不能优先取 `self.tools`**：那里的 schema 已被 `tool_to_definition` 注入
    /// `intent`，会污染 `required`（见 `missing_business_required_params`）。
    /// registry 找不到时（例如仅在 self.tools 里的历史定义）才回退。
    /// 返回 owned Value：`registry.get()` 返回的是 Tool 克隆，无法借用其字段。
    fn tool_schema(
        name: &str,
        tools: &[ToolDefinition],
        executor: &std::sync::Arc<sinocode_tools::executor::ToolExecutor>,
    ) -> Option<serde_json::Value> {
        if let Some(tool) = executor.registry().get(name) {
            return Some(tool.parameters.clone());
        }
        tools
            .iter()
            .find(|t| t.function.name == name)
            .map(|def| def.function.parameters.clone())
    }
}

/// 为缺失 id 的 tool_call 生成批内唯一的临时 id。
///
/// 同批同名 tool_call 若都缺 id，`_auto_{name}` 会互相碰撞：下游按 id 配对
/// tool_result（HashSet 命中即 remove），第二条结果会被判为孤立并删除，
/// 请求变成「2 个同 id 调用只配 1 个结果」→ provider 400 + 丢结果。
/// 因此传入批内已占用的 id 集合，冲突时追加从 2 起的序号。
fn unique_temp_tool_call_id(
    name: &str,
    used_ids: &mut std::collections::HashSet<String>,
) -> String {
    let mut temp_id = format!("_auto_{}", name);
    let mut suffix = 1u32;
    while used_ids.contains(&temp_id) {
        suffix += 1;
        temp_id = format!("_auto_{}_{}", name, suffix);
    }
    used_ids.insert(temp_id.clone());
    temp_id
}

#[cfg(test)]
mod temp_id_tests {
    use super::*;
    use std::collections::HashSet;

    /// 回归：同批两个同名缺 id 的 tool_call 必须分到不同临时 id，
    /// 且不得与批内已存在的显式 id 冲突（旧实现均生成 `_auto_{name}` 碰撞）。
    #[test]
    fn temp_tool_call_ids_are_unique_within_batch() {
        let mut used_ids = HashSet::new();
        used_ids.insert("call_explicit".to_string());
        // 预先占掉默认临时 id，模拟批内已有同名调用
        used_ids.insert("_auto_read_file".to_string());

        let first = unique_temp_tool_call_id("read_file", &mut used_ids);
        let second = unique_temp_tool_call_id("read_file", &mut used_ids);
        let third = unique_temp_tool_call_id("read_file", &mut used_ids);

        assert_ne!(first, second);
        assert_ne!(second, third);
        assert_ne!(first, third);
        assert_eq!(first, "_auto_read_file_2", "跳过已占用的默认临时 id");
        assert_eq!(second, "_auto_read_file_3");
        assert_eq!(third, "_auto_read_file_4");
        // 不同工具名的临时 id 互相独立
        assert_eq!(
            unique_temp_tool_call_id("grep", &mut used_ids),
            "_auto_grep"
        );
    }
}
