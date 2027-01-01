// =============================================================================
// SinoCode Core - Agent Loop: 钩子与沙箱
// =============================================================================

use super::*;

/// 沙箱预检结论（[`AgentLoop::check_sandbox_for_tool`] 的返回，GUI/REPL/TUI 三端共用）
#[derive(Debug)]
pub enum SandboxVerdict {
    /// 放行（含路径白名单豁免）
    Allow,
    /// 权限不足但可询问（严格模式白名单外命令等），调用方应弹审批
    Ask(String),
    /// 硬性拒绝（网络禁用/路径越界/破坏性命令），调用方直接反馈，绝不弹窗。
    /// 受保护类型文件不属于此类：它可询问，由界面做敏感信息告知 + 二次确认后
    /// 按精确路径放行（见 `SandboxVerdict::Ask`）。
    Hard(String),
}

/// TT-002: host 来源校验的判定结果（供只读观测与回归测试共用同一判定链）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostProvenanceObservation {
    /// 既无对话来源、也不在可信域/白名单中的 host（空 = 无异常）
    pub unsourced_hosts: Vec<String>,
}

impl AgentLoop {
    // ── provider 级只读观测（对标 Pi before_provider_request / after_provider_response）──
    //
    // 边界（docs/sdk.md §4）：本项目 `ModelProvider` 在 core 层不暴露 HTTP
    // headers / status，且下放 header 改写会允许插件篡改鉴权头，削弱沙箱与
    // 审计。因此这里只观测**请求/响应元数据**，且派发走
    // `HookManager::observe`（返回 ()，结果不可消费），插件无法拒绝推理、
    // 改写请求、注入上下文。载荷刻意不含消息正文/工具参数/凭据。

    /// provider 请求发出前触发 `HookEvent::ProviderRequest`（只读）
    ///
    /// `transport` 取 Models 层调用名（`chat_stream` / `chat` /
    /// `route_and_chat_stream` / `route_and_chat`），`attempt` 区分流式回退与
    /// mid-stream 重试产生的额外请求（Pi 的 retries 不重发 hook，这里如实
    /// 逐次观测，便于定位重试风暴）。
    pub(super) async fn observe_provider_request(
        &self,
        transport: &str,
        request: &ChatRequest,
        attempt: u32,
    ) {
        let Some(hook_manager) = self.state.hook_manager.as_ref() else {
            return;
        };
        let observation = serde_json::json!({
            "phase": "request",
            "transport": transport,
            "model": request.model.as_str(),
            "stream": request.stream.unwrap_or(false),
            "message_count": request.messages.len(),
            "tool_count": request.tools.as_ref().map(|t| t.len()).unwrap_or(0),
            "max_tokens": request.max_tokens,
            "temperature": request.temperature,
            "has_extended_thinking": request.extended_thinking.is_some(),
            "attempt": attempt,
            "turn_iteration": self.state.iteration,
            "session_id": self.session_id.as_deref(),
        });
        let context = HookContext::new(HookEvent::ProviderRequest)
            .with_turn_iteration(self.state.iteration as u32)
            .with_session_id_opt(self.session_id.as_deref())
            .with_provider_observation(observation);
        let hm = hook_manager.read().await;
        hm.observe(HookEvent::ProviderRequest, &context).await;
    }

    /// provider 响应返回后触发 `HookEvent::ProviderResponse`（只读）
    ///
    /// 流式路径在 `chat_stream` 拿到 stream 时触发（body 尚未消费，与 Pi
    /// `after_provider_response` 同一时点）；失败分支同样触发，`ok=false` +
    /// `error` 文本。`detail` 合并进载荷，由调用方按路径补充
    /// `status` / `content_len` / `tool_call_count` / `finish_reason` 等。
    pub(super) async fn observe_provider_response(
        &self,
        transport: &str,
        request: &ChatRequest,
        attempt: u32,
        ok: bool,
        started: std::time::Instant,
        detail: serde_json::Value,
    ) {
        let Some(hook_manager) = self.state.hook_manager.as_ref() else {
            return;
        };
        let mut observation = serde_json::json!({
            "phase": "response",
            "transport": transport,
            "model": request.model.as_str(),
            "ok": ok,
            "elapsed_ms": started.elapsed().as_millis() as u64,
            "attempt": attempt,
            "turn_iteration": self.state.iteration,
            "session_id": self.session_id.as_deref(),
        });
        if let (Some(obj), Some(extra)) = (observation.as_object_mut(), detail.as_object()) {
            for (key, value) in extra {
                obj.insert(key.clone(), value.clone());
            }
        }
        let context = HookContext::new(HookEvent::ProviderResponse)
            .with_turn_iteration(self.state.iteration as u32)
            .with_session_id_opt(self.session_id.as_deref())
            .with_provider_observation(observation);
        let hm = hook_manager.read().await;
        hm.observe(HookEvent::ProviderResponse, &context).await;
    }

    /// P0-1：请求发送前触发 PrepareRequest 钩子
    ///
    /// Gate 模式钩子可：
    /// 1. **拒绝**本轮请求（纯文本 `deny` 或 JSON `{"deny": ...}` /
    ///    `{"proceed": false}`）→ 返回 [`PrepareRequestDecision::Denied`]；
    /// 2. **改写**本轮请求（JSON `{"modified_request": {...}}`），
    ///    白名单键 model/temperature/max_tokens/system；
    /// 3. **注入动态上下文**（JSON `{"additional_context": "..."}`），
    ///    只作用于本轮请求、不写入会话历史（缓存分层中属动态段）。
    ///
    ///    多个钩子任一拒绝即拒绝；改写取首个非空结果，上下文按序拼接。
    pub(crate) async fn prepare_request_decision(&self) -> PrepareRequestDecision {
        let hook_manager = match self.state.hook_manager.as_ref() {
            Some(hm) => hm,
            None => {
                return PrepareRequestDecision::Proceed {
                    modified_request: None,
                    additional_context: None,
                }
            }
        };
        let context = HookContext::new(HookEvent::PrepareRequest)
            .with_turn_iteration(self.state.iteration as u32)
            .with_session_id(
                self.session_id
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
            );
        let results = {
            let hm = hook_manager.read().await;
            hm.execute_hooks(HookEvent::PrepareRequest, &context).await
        };
        if let Some(denial) = Self::hook_denial_reason(&results) {
            warn!("PrepareRequest 钩子拦截本轮请求: {}", denial);
            return PrepareRequestDecision::Denied(denial);
        }

        let modified_request = results
            .iter()
            .find_map(|r| r.modified_input.clone().filter(|v| v.is_object()));
        let contexts: Vec<String> = results
            .iter()
            .filter_map(|r| r.additional_context.clone())
            .filter(|s| !s.trim().is_empty())
            .collect();
        let additional_context = if contexts.is_empty() {
            None
        } else {
            Some(contexts.join("\n\n"))
        };
        PrepareRequestDecision::Proceed {
            modified_request,
            additional_context,
        }
    }

    /// P0-1：将 PrepareRequest 钩子的请求改写白名单应用到 [`ChatRequest`]
    ///
    /// 仅接受类型/范围合法的字段，非法值记录 warn 后忽略（钩子输出不可信，
    /// 不能因格式问题阻断或破坏本轮请求）。
    pub(super) fn apply_prepare_request_patch(
        mut request: ChatRequest,
        patch: serde_json::Value,
    ) -> ChatRequest {
        let Some(map) = patch.as_object() else {
            warn!("PrepareRequest 钩子的 modified_request 不是 JSON 对象，忽略");
            return request;
        };

        if let Some(model) = map.get("model").and_then(|v| v.as_str()).map(str::trim) {
            if !model.is_empty() && model != request.model {
                info!(
                    "PrepareRequest 钩子改写本轮模型: {} -> {}",
                    request.model, model
                );
                request.model = model.to_string();
            }
        }

        if let Some(temperature) = map.get("temperature").and_then(|v| v.as_f64()) {
            if (0.0..=2.0).contains(&temperature) {
                request.temperature = Some(temperature as f32);
                debug!("PrepareRequest 钩子改写 temperature={}", temperature);
            } else {
                warn!(
                    "PrepareRequest 钩子 temperature={} 超出 [0,2]，忽略",
                    temperature
                );
            }
        }

        if let Some(max_tokens) = map.get("max_tokens").and_then(|v| v.as_u64()) {
            if (1..=u32::MAX as u64).contains(&max_tokens) {
                request.max_tokens = Some(max_tokens as u32);
                debug!("PrepareRequest 钩子改写 max_tokens={}", max_tokens);
            } else {
                warn!(
                    "PrepareRequest 钩子 max_tokens={} 超出合法范围，忽略",
                    max_tokens
                );
            }
        }

        if let Some(system) = map.get("system").and_then(|v| v.as_str()).map(str::trim) {
            if !system.is_empty() {
                request.messages.push(ChatMessage::system(format!(
                    "<prepare-request-hook-system>\n{system}\n</prepare-request-hook-system>"
                )));
                debug!(
                    "PrepareRequest 钩子追加 system 片段 ({} 字符)",
                    system.len()
                );
            }
        }

        request
    }

    /// P0-1：应用 PrepareRequest 放行决策（请求改写 + 动态上下文注入）
    ///
    /// 动态上下文以 user 消息形式仅追加到**本轮请求的消息副本末尾**，
    /// 不写入 `self.messages`：不污染会话历史/持久化，也不改变静态缓存段。
    pub(super) fn apply_prepare_request_proceed(
        &self,
        mut request: ChatRequest,
        modified_request: Option<serde_json::Value>,
        additional_context: Option<String>,
    ) -> ChatRequest {
        if let Some(patch) = modified_request {
            request = Self::apply_prepare_request_patch(request, patch);
        }
        if let Some(context) = additional_context {
            request.messages.push(ChatMessage::user(format!(
                "<prepare-request-hook-context>\n{context}\n</prepare-request-hook-context>"
            )));
        }
        request
    }

    /// P0-1：轮次收尾时触发 FinishTurn 钩子（Observer 模式，不阻塞主流程）
    ///
    /// 在 `AgentOutput::Text` 正常收尾、`SessionStats` 发射后调用，
    /// 携带本轮统计（迭代次数 / token 用量 / 工具调用次数 / 耗时），
    /// 供插件做统计收集、后处理等，不影响现有行为。
    pub async fn trigger_finish_turn_hook(&self) {
        let hook_manager = match self.state.hook_manager.as_ref() {
            Some(hm) => hm,
            None => return,
        };
        let stats = serde_json::json!({
            "iteration": self.state.iteration,
            "total_input_tokens": self.state.total_input_tokens,
            "total_output_tokens": self.state.total_output_tokens,
            "total_cost_usd": self.state.total_cost_usd,
            "tool_call_count": self.state.tool_call_count,
        });
        let context = HookContext::new(HookEvent::FinishTurn)
            .with_turn_iteration(self.state.iteration as u32)
            .with_turn_stats(stats)
            .with_session_id(
                self.session_id
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
            );
        let _ = {
            let hm = hook_manager.read().await;
            hm.execute_hooks(HookEvent::FinishTurn, &context).await
        };
    }

    /// P0-1：从钩子执行结果中提取拒绝原因（纯函数，不依赖 self）
    ///
    /// 判定走 `sinocode_plugins::hooks` 的单一谓词，本函数只补默认文案：
    /// 曾与 `check_pre_tool_use`、`step_prompt` 各自内联同一批处理扫描。
    pub(super) fn hook_denial_reason(
        results: &[sinocode_plugins::hooks::HookResult],
    ) -> Option<String> {
        if sinocode_plugins::hooks::results_should_proceed(results) {
            return None;
        }
        Some(
            sinocode_plugins::hooks::results_denial_reason(results)
                .unwrap_or("Hook 拒绝")
                .to_string(),
        )
    }

    /// 工具结果全部落地后准备下一轮；请求级 PrepareRequest 后执行，优先级更高。
    /// 复用 Gate JSON 协议：modified_request 支持 model/thinking_level，
    /// additional_context 追加到历史，供后续压缩与推理共同使用。
    pub(super) async fn prepare_next_turn(&mut self) -> CoreResult<()> {
        let Some(manager) = self.state.hook_manager.clone() else {
            return Ok(());
        };
        let context = HookContext::new(HookEvent::PrepareNextTurn)
            .with_turn_iteration(self.state.iteration as u32)
            .with_session_id(self.session_id.clone().unwrap_or_else(|| "unknown".into()));
        let results = manager
            .read()
            .await
            .execute_hooks(HookEvent::PrepareNextTurn, &context)
            .await;
        if let Some(reason) = Self::hook_denial_reason(&results) {
            return Err(CoreError::HookGateDenied(reason));
        }
        for result in results {
            if let Some(patch) = result.modified_input {
                self.apply_next_turn_patch(&patch);
            }
            if let Some(injected_context) =
                result.additional_context.filter(|s| !s.trim().is_empty())
            {
                // user_injected：hook 注入的上下文不是用户输入，前端展示层按标记过滤
                self.messages.push(ChatMessage::user_injected(format!(
                    "<prepare-next-turn-context>\n{injected_context}\n</prepare-next-turn-context>"
                )));
            }
        }
        Ok(())
    }

    /// 无效字段忽略；不接受插件替换历史，避免破坏工具调用配对与任务锚点。
    pub(super) fn apply_next_turn_patch(&mut self, patch: &serde_json::Value) {
        if let Some(model) = patch.get("model").and_then(|v| v.as_str()).map(str::trim) {
            if !model.is_empty() {
                let previous = self.model_name().to_string();
                self.set_override_model(Some(model.to_string()));
                // 路由模式下 override_model 不参与决策（router.user_override 优先），
                // 必须同步过去，否则 Hook 改了模型但实际仍用旧模型，且用户看不到。
                if let Some(router) = self.router.as_mut() {
                    router.set_user_override(Some(model.to_string()));
                }
                if previous != model {
                    let _ = self.event_tx.try_send(AgentStreamEvent::Warning(format!(
                        "🔄 Hook 将下一轮模型从「{}」切换为「{}」",
                        previous, model
                    )));
                }
            }
        }
        if let Some(level) = patch.get("thinking_level").and_then(|v| v.as_str()) {
            use sinocode_models::types::EffortLevel;
            let effort = match level {
                "off" | "none" => EffortLevel::None,
                "low" => EffortLevel::Low,
                "medium" => EffortLevel::Medium,
                "high" => EffortLevel::High,
                "xhigh" => EffortLevel::XHigh,
                _ => return,
            };
            self.extended_thinking.enabled = effort != EffortLevel::None;
            self.extended_thinking.budget_tokens = if self.extended_thinking.enabled {
                Some(
                    sinocode_models::types::ExtendedThinkingConfig::default_budget_for_level(
                        &effort,
                    ),
                )
            } else {
                None
            };
            self.extended_thinking.effort_level = effort;
        }
    }

    /// 带 `tool_call.id` 去重的 PreToolUse 判定（审批重放不二次执行 Hook）。
    ///
    /// 首次过门时执行 Hook，并把（可能被改写的）入参记入 `pre_tool_use_checked`；
    /// 同一 `tool_call.id` 因审批恢复重放时直接复用首次判定与改写后的入参，
    /// 不再重复派发 Hook（否则日志/通知/计费类脚本会一次调用跑两遍）。
    pub(super) async fn check_pre_tool_use_once(
        &mut self,
        call_id: &str,
        tool_name: &str,
        args: &mut serde_json::Value,
    ) -> bool {
        if let Some(cached_args) = self.pre_tool_use_checked.get(call_id) {
            *args = cached_args.clone();
            return true;
        }
        if !self.check_pre_tool_use(tool_name, args).await {
            return false;
        }
        self.pre_tool_use_checked
            .insert(call_id.to_string(), args.clone());
        true
    }

    /// 执行 PreToolUse hooks，返回是否允许继续执行该工具
    ///
    /// 放行时若钩子带了 `updatedInput`（生态键）/ `modified_input`，就地改写
    /// `args`——改写发生在配置保护与沙箱守卫**之前**，后续门禁读到的就是改写后
    /// 的参数，钩子不能借改写绕过安全检查。
    pub(super) async fn check_pre_tool_use(
        &self,
        tool_name: &str,
        args: &mut serde_json::Value,
    ) -> bool {
        if let Some(ref hook_manager) = self.state.hook_manager {
            let context = HookContext {
                event: HookEvent::PreToolUse,
                tool_name: Some(tool_name.to_string()),
                tool_args: Some(args.clone()),
                tool_result: None,
                user_input: None,
                session_id: None,
                file_path: None,
                turn_iteration: None,
                turn_stats: None,
                provider_observation: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发工具可同时读取
            // hook_manager，仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            // should_proceed / denial_reason 是不使用 self 的纯函数式方法，
            // 仅依赖 results 切片，故在锁释放后直接内联调用。
            let results = {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::PreToolUse, &context).await
            };
            // 读锁已释放
            if !sinocode_plugins::hooks::results_should_proceed(&results) {
                let reason =
                    sinocode_plugins::hooks::results_denial_reason(&results).unwrap_or("Hook 拒绝");
                warn!("PreToolUse Hook 拒绝工具 '{}': {}", tool_name, reason);
                return false;
            }
            if Self::apply_pre_tool_use_rewrite(args, &results) {
                info!("PreToolUse Hook 改写工具 '{}' 的入参后继续执行", tool_name);
            }
        }
        true
    }

    /// 把钩子给出的 `updatedInput` 应用到工具入参（整体替换），返回是否发生改写
    ///
    /// 只接受 JSON 对象：钩子给出字符串、数组或 `null` 一律忽略——工具入参必须是
    /// 对象，塞进别的东西只会在执行器里报类型错，等于把钩子的格式问题变成任务失败。
    /// 多个钩子都给了改写时取**第一个**，与 `prepare_request` 的 `modified_request`
    /// 同一条规则，免得两处路径对「谁赢」各有理解。
    pub(super) fn apply_pre_tool_use_rewrite(
        args: &mut serde_json::Value,
        results: &[sinocode_plugins::hooks::HookResult],
    ) -> bool {
        let Some(patch) = results
            .iter()
            .find_map(|r| r.modified_input.clone().filter(|v| v.is_object()))
        else {
            return false;
        };
        *args = patch;
        true
    }

    /// 注入沙箱守卫（单一拦截入口设计）
    ///
    /// 注入后，agent loop 的工具执行路径会在 `check_pre_tool_use` +
    /// `check_config_protection` 通过后，调用 `guard_operation` 进行：
    /// - 灾难性命令检测（rm -rf / / format / mkfs / 整盘 dd / fork bomb / curl|sh，
    ///   v1.0.646 收窄；sudo / chmod / eval 等常规命令不再硬拒）
    /// - 命令黑名单检测（用户显式 forbidden_commands）
    /// - 全权（full）模式旁路：非灾难性操作直接 Allow，不再考虑沙箱内外
    /// - 文件路径越界检测（`..` 组件、符号链接保护）
    /// - 网络域名白名单
    /// - 持久化审批规则匹配（"总是允许"的规则）
    /// - 异步用户审批（通过 PermissionRequest notifier）
    /// - 完整审计日志（含 action_tier / permission_request_id）
    ///
    /// 未注入时，agent loop 仅依赖 `check_pre_tool_use` + `check_config_protection`
    /// 的内置检查，保持向后兼容。
    pub fn set_sandbox_guard(&mut self, guard: Arc<tokio::sync::RwLock<SandboxGuard>>) {
        info!("Agent Loop 已注入沙箱守卫，工具执行路径将统一走 guard_operation");
        self.sandbox_guard = Some(guard);
    }

    /// 启用工具意图日志（差距一）。
    ///
    /// 传入连词目录 `dir`：会在 `dir/tool_intent_log.jsonl` 创建/复用意图日志。
    /// 之后每次工具执行前记录意图、完成后标记 Done；`recover_interrupted_tool_calls`
    /// 可用其注入崩溃时被中断的写工具标记。目录不存在会自动创建。
    pub fn set_tool_intent_log_dir(&mut self, dir: PathBuf) {
        match crate::tool_intent_log::ToolIntentLog::open(&dir) {
            Ok(log) => {
                self.tool_intent_log = Some(log);
                info!("工具意图日志已启用: {:?}", dir);
            }
            Err(e) => warn!("启用工具意图日志失败({:?}): {}", dir, e),
        }
    }

    /// 崩溃/中断恢复：将仍未完成的写工具意图（ReplayPolicy::Never 且 Pending）
    /// 以"工具执行被中断，结果未知"的中断标记注入消息序列，并标记为 Interrupted。
    ///
    /// 返回被注入中断标记的 tool_call_id 列表。在会话恢复、续跑开始时调用。
    /// 只读意图（replay=Safe）本就幂等可安全重放，此处保持 Pending 不动，
    /// 由续跑时模型按需自然重放。
    pub fn recover_interrupted_tool_calls(&mut self) -> Vec<String> {
        let Some(log) = self.tool_intent_log.as_ref() else {
            return Vec::new();
        };
        let injected = log.close_pending_writes(true);
        if injected.is_empty() {
            return Vec::new();
        }
        for id in &injected {
            self.messages.push(ChatMessage::tool_result(
                id,
                "工具执行被中断，结果未知。请重新评估当前任务状态后继续。",
            ));
        }
        warn!(
            "崩溃恢复：已为 {} 个未完成写工具意图注入中断标记: {:?}",
            injected.len(),
            injected
        );
        injected
    }

    /// 把本轮被沙箱 Ask 拦下、且用户刚刚批准过的操作回记成**一次性**授权
    ///
    /// 为什么需要：执行器的 `approve_once` 守卫只解执行器那道门，沙箱门不认它，
    /// 于是「本次允许」点完下一轮照样再弹（v1.0.538 修的循环）。这里按
    /// `pending_sandbox_requests` 里记过的 call_id 精确回记，命中即由
    /// `guard_operation` 消费；未被批准（拒绝/通道关闭）的条目随 `take` 一起丢弃，
    /// 不会留到以后自动生效。
    pub(super) async fn grant_sandbox_once_for_pending(&mut self) {
        let pending = std::mem::take(&mut self.pending_sandbox_requests);
        if pending.is_empty() {
            return;
        }
        let approved: std::collections::HashSet<String> = self
            .pending_tool_calls
            .iter()
            .map(|tc| tc.id.clone())
            .collect();
        let Some(guard) = self.sandbox_guard.clone() else {
            return;
        };
        let mut g = guard.write().await;
        for (call_id, req) in pending {
            if approved.contains(&call_id) {
                g.grant_operation_once(&req.operation, &req.target);
            }
        }
    }

    /// 无审批通道的路径（`run_single`）：把沙箱要求审批的调用就地终结并反馈
    ///
    /// `run_single` 只调用 `process_tool_calls`，不经过 `run_loop` 的
    /// `WaitingApproval` 分支——`approval_rx` 在那里才会被消费。若把
    /// `pending_permission_denied` 留着不管，assistant(tool_calls) 会缺配对的
    /// tool 消息，下一次请求直接被 provider 判 400；且该队列会跨轮累积。
    /// 与 `run_loop`「未设置审批通道，自动拒绝」同口径：给模型明确反馈后清空。
    pub(super) async fn deny_unapprovable_permission_requests(&mut self) {
        if self.pending_permission_denied.is_empty() {
            return;
        }
        let denied = std::mem::take(&mut self.pending_permission_denied);
        for (tc, reason) in denied {
            warn!(
                "无审批通道，自动拒绝需授权工具 '{}': {}",
                tc.function.name, reason
            );
            let feedback = format!(
                "工具 '{}' 未执行：该操作需要用户授权（{}），当前执行路径无法请求审批。\
                 请改用无需授权的操作，或在交互会话中批准后重试。",
                tc.function.name, reason
            );
            self.messages
                .push(ChatMessage::tool_result(&tc.id, &feedback));
        }
    }

    /// 沙箱守卫检查（pre_tool gate）
    ///
    /// 在工具执行前调用 `SandboxGuard::guard_operation`，统一执行：
    /// 1. 危险命令 / 黑名单 / 路径越界 / 网络白名单的硬性检查
    /// 2. ActionTier 分级（AutoAllowed / RequiresPermission）
    /// 3. 必要时构造 PermissionRequest 走异步审批
    /// 4. 记录审计日志（含 action_tier / permission_request_id）
    ///
    /// # 参数
    /// - `tool_name`: 工具名（write_file / edit_file / run_command / read_file 等）
    /// - `args`: 工具参数 JSON
    ///
    /// # 返回
    /// - `Ok(())`: 操作允许（自动放行或用户已审批）
    /// - `Err(SandboxDenial::Hard(reason))`: 不可覆盖的硬性拒绝（破坏性命令、路径越界等），
    ///   调用方应直接反馈失败结果，**绝不弹窗**。
    /// - `Err(SandboxDenial::Ask(reason))`: 权限不足但可询问用户，调用方应把该工具调用
    ///   汇入 `pending_permission_denied`，触发用户三选一对话框（拒绝/本次允许/始终允许）。
    pub(super) async fn check_sandbox_guard(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<(), SandboxDenial> {
        // TT-002: host 来源校验（借鉴 safeagents policy.py）。在任何硬拦截之前
        // 做**只读观测**：仅当工具参数含 URL/IP 且 host 不在「剔除 assistant 轮」
        // 的对话上下文、也不在可信域时告警。默认不阻断（对齐 safeagents 的
        // --log-only 推荐用法），避免误报破坏现有 harness 行为；拦截由既有的
        // 网络白名单 / 危险命令机制负责。
        let provenance = self.evaluate_host_provenance(tool_name, args).await;
        if !provenance.unsourced_hosts.is_empty() {
            warn!(
                target: "sandbox.provenance",
                tool = %tool_name,
                hosts = ?provenance.unsourced_hosts,
                session = ?self.session_id,
                "工具调用外联到未在对话中出现、且非可信域的 host（模型可能凭权重臆造外联目标）"
            );
        }

        // P1: 安全判定门（self-protection + 无来源 host + 规则扫描）。
        // 默认 LogOnly 只落证据不阻断；`security_mode = "enforce"` 才拦。
        let runtime = crate::agent::security_gate::runtime();
        let self_protection = crate::agent::security_gate::self_protection_reason(
            tool_name,
            args,
            &runtime.journal_path(),
        );
        if let crate::agent::security_gate::GateDecision::Block(reason) = runtime.assess(
            tool_name,
            args,
            self.session_id.as_deref(),
            &provenance.unsourced_hosts,
            self_protection,
        ) {
            // 安全策略命中是**不可覆盖**的硬拒：不弹审批框，直接把失败回给模型，
            // 否则模型只要触发一次弹窗就能把策略判定转成人工兜底。
            return Err(SandboxDenial::Hard(format!("安全策略拒绝: {reason}")));
        }

        let guard = match self.sandbox_guard {
            Some(ref g) => g.clone(),
            None => return Ok(()), // 未注入，回退到原行为
        };
        match Self::check_sandbox_for_tool(&self.executor, &guard, tool_name, args).await {
            SandboxVerdict::Allow => Ok(()),
            SandboxVerdict::Ask(reason) => Err(SandboxDenial::Ask(reason)),
            SandboxVerdict::Hard(reason) => Err(SandboxDenial::Hard(reason)),
        }
    }

    /// TT-002: 来源判定本体（无副作用）。测试直接断言判定结果，
    /// 保证「白名单注入」这条修复被真实锁定，而不是只测纯函数。
    pub(crate) async fn evaluate_host_provenance(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> HostProvenanceObservation {
        let args_text = args.to_string();
        if crate::harness_intel::extract_hosts(&args_text).is_empty()
            && !["curl", "wget", "http", "fetch", "browse", "web"]
                .iter()
                .any(|k| tool_name.to_ascii_lowercase().contains(k))
        {
            return HostProvenanceObservation {
                unsourced_hosts: Vec::new(),
            };
        }
        let messages_json = match serde_json::to_value(&self.messages) {
            Ok(v) => v,
            Err(_) => {
                return HostProvenanceObservation {
                    unsourced_hosts: Vec::new(),
                }
            }
        };
        let ctx = crate::harness_intel::build_provenance_context(&messages_json);
        // 审查修复：用户显式配置的沙箱网络白名单就是「有来源」的 host——
        // 原实现写死空列表，白名单内的合法外联全部被误报。守卫未注入时退回空表。
        let extra: Vec<String> = match &self.sandbox_guard {
            Some(g) => g.read().await.config().allowed_domains.clone(),
            None => Vec::new(),
        };
        let verdict =
            crate::harness_intel::check_tool_host_provenance(tool_name, &args_text, &ctx, &extra);
        HostProvenanceObservation {
            unsourced_hosts: verdict.unsourced_hosts,
        }
    }

    /// 沙箱预检的**三端共享实现**（GUI `check_sandbox_guard` 与 TUI 审批门都走这里）
    ///
    /// guard_operation + 路径白名单豁免 + 错误分类一次做完，任何宿主不得绕开
    /// 自己调 `guard_operation`——否则豁免逻辑漂移，[p] 放行的路径会被某一端
    /// 的沙箱层再次硬拒（TUI 首版就栽在这里：直接调 guard_operation，豁免失效）。
    ///
    /// 路径白名单豁免：文件操作 + 目标命中执行器路径白名单——那是用户在审批条
    /// 上明确放行过的路径（`[p]` 授权 / `/add-dir`），与执行器 protected_path_hit
    /// 的豁免同一口径。此前沙箱层不认这份授权：[p] 放行后 .env 仍被硬拒。
    pub async fn check_sandbox_for_tool(
        executor: &sinocode_tools::executor::ToolExecutor,
        guard: &std::sync::Arc<tokio::sync::RwLock<SandboxGuard>>,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> SandboxVerdict {
        // 从工具名 + args 推导 OperationRequest；None = 工具不涉及沙箱检查
        let Some(request) = Self::sandbox_request_for_tool(executor, tool_name, args) else {
            return SandboxVerdict::Allow;
        };

        // v1.0.646：全权（full）模式放行一切非灾难性操作，不再考虑沙箱内外。
        // 用户诉求原文：「当权限模式设置为全权后，不要再考虑沙箱内外，要自动
        // 允许除格式化全盘这样的危险且不合理的命令以外的命令」。
        // 灾难性硬底线（is_catastrophic_command）与用户显式黑名单仍不可覆盖。
        let full_mode = executor
            .context()
            .permission_mode
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_str()
            == "full";
        if full_mode {
            let is_command = matches!(request.operation, OperationType::CommandExecute);
            let catastrophic =
                is_command && sinocode_sandbox::is_catastrophic_command(&request.target);
            let forbidden = is_command && {
                let g = guard.read().await;
                let lower = request.target.trim().to_lowercase();
                g.config()
                    .forbidden_commands
                    .iter()
                    .any(|f| lower.contains(&f.to_lowercase()))
            };
            if !catastrophic && !forbidden {
                return SandboxVerdict::Allow;
            }
            // 灾难性/黑名单命令仍走 guard_operation 硬拒（保留审计）
        }

        // 豁免判定材料先取（guard_operation 会消费 request）
        let is_file_op = matches!(
            request.operation,
            OperationType::FileRead | OperationType::FileWrite | OperationType::FileDelete
        );
        let allowlisted = is_file_op && executor.context().is_path_allowlisted(&request.target);
        let mut guard = guard.write().await;
        match guard.guard_operation(request).await {
            Ok(()) => SandboxVerdict::Allow,
            // 路径白名单豁免：拒绝被用户显式放行的路径覆盖（错误内容不关心）
            Err(_) if allowlisted => SandboxVerdict::Allow,
            // 权限不足但可询问 → 调用方弹审批
            Err(SandboxError::ApprovalRequired(reason)) => SandboxVerdict::Ask(reason),
            // 其余（含 PermissionDenied 硬拒）→ 硬性拒绝
            Err(other) => SandboxVerdict::Hard(format!("{other}")),
        }
    }

    /// 推导一次工具调用的沙箱操作请求（三端共用口径）
    ///
    /// `check_sandbox_for_tool` 与「用户批准沙箱审批条后回记一次性授权」都必须
    /// 用同一份推导结果，否则记下的目标与实际判定的目标对不上：这里做名字映射
    /// （`build_operation_request`）与文件目标的按工作目录绝对化。
    pub fn sandbox_request_for_tool(
        executor: &sinocode_tools::executor::ToolExecutor,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<OperationRequest> {
        let mut request = Self::build_operation_request(tool_name, args)?;
        // 文件类目标按工作目录绝对化后再进沙箱：守卫的 `allowed_paths` 是绝对项目根
        // （见 `SandboxConfig::absolutize_allowed_paths`），而模型传的多是相对路径
        // （`src/main.rs`）——两边不同口径比较时，严格模式会把项目内的正常读写判成
        // 越界硬拒。执行器随后也是按工作目录解析这些相对路径的，这里与它对齐。
        if matches!(
            request.operation,
            OperationType::FileRead | OperationType::FileWrite | OperationType::FileDelete
        ) {
            request.target =
                Self::absolute_file_target(&executor.context().working_dir, &request.target);
        }
        Some(request)
    }

    /// 相对文件目标展开成绝对路径（基准 = 执行器工作目录，工作目录自身相对时再落到进程 cwd）
    ///
    /// 只做词法拼接，不 canonicalize：Windows 上 canonicalize 会给出 `\\?\` 前缀的
    /// verbatim 形态，与白名单里的普通绝对路径永不相等。`Path::starts_with` 按组件
    /// 比较，中间的 `.` 组件由调用方的 `normalize_path` 一并去掉。
    ///
    /// 空目标（缺路径参数的畸形调用）按工作目录本身处理，行为与展开前一致——
    /// 缺参由执行器的 schema 校验去报，沙箱不该抢一条「路径越界」的假原因。
    fn absolute_file_target(working_dir: &str, target: &str) -> String {
        let base = std::path::Path::new(working_dir);
        let base = if base.is_absolute() {
            base.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_default().join(base)
        };
        let target_path = std::path::Path::new(target);
        if target.is_empty() {
            return base.to_string_lossy().into_owned();
        }
        if target_path.is_absolute() {
            return target.to_string();
        }
        base.join(target_path).to_string_lossy().into_owned()
    }

    /// 把用户选择"始终允许"的命令写入沙箱持久化审批规则（`~/.sinocode/approval_rules.json`），
    /// 使跨会话（含重启后）该命令被沙箱 `check_command` 自动放行。
    ///
    /// 同时由调用方把命令写入会话级放行集与执行器白名单，保证当前会话立即生效。
    pub(super) async fn add_persistent_command_rule(&self, command: &str) {
        let Some(guard) = self.sandbox_guard.clone() else {
            warn!("sandbox_guard 未注入，无法持久化命令审批规则: {}", command);
            return;
        };
        let mut guard = guard.write().await;
        guard.permissions_mut().add_persistent_rule(
            command.to_string(),
            "CommandExecute".to_string(),
            self.project_root.to_string_lossy().to_string(),
        );
        info!("已将命令加入持久化审批规则（始终允许）: {}", command);
    }

    /// 根据工具名和参数构造 OperationRequest
    ///
    /// 统一入口设计（与下方 match 表一一对应，未映射一律 None）：
    /// - 文件写工具（edit_file / multi_edit / move_file / copy_file）→ FileWrite
    /// - 文件删除工具（delete_file）→ FileDelete
    /// - 文件读工具（read_file）→ FileRead
    /// - 命令执行工具（run_command / bash / shell / terminal_open / terminal_send）→ CommandExecute
    /// - 网络访问工具（web_fetch / web_search / http_request）→ NetworkAccess
    /// - 其他工具 → None（v1.0.671 DSH 口径：search_files / list_directory 等
    ///   只读工具有意不设项目根围栏，敏感文件由执行层配置保护检查覆盖）
    ///
    /// 风险等级映射：
    /// - FileRead: Low（自动放行）
    /// - FileWrite: Medium（需审批，除非持久化规则允许）
    /// - FileDelete: High（需审批）
    /// - CommandExecute: High（需审批，含危险命令硬性检测）
    /// - NetworkAccess: Medium（需审批，含域名白名单）
    pub fn build_operation_request(
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<OperationRequest> {
        // 路径参数别名与形态都走执行器同一份提取器（path_arg_values）：模型可能传
        // `path` / `file` 别名，只认 `file_path` 会让这类调用以空目标溜过沙箱检查；
        // 数组形态同理（MCP 的 schema 可以把 path 声明成 array）。
        // OperationRequest 只带一个 target 字符串，故取首个路径作代表；数组里其余
        // 路径由执行器的路径门逐个检查，两层合起来才没有盲区。
        let path_arg = || {
            sinocode_tools::executor::ToolExecutor::path_arg_values(args)
                .first()
                .copied()
                .unwrap_or("")
                .to_string()
        };
        let (operation, target, risk) = match tool_name {
            // v1.0.655：write_file 收编进 edit_file，只保留 edit_file 匹配。
            "edit_file" | "multi_edit" => {
                let target = path_arg();
                (OperationType::FileWrite, target, SandboxRiskLevel::Medium)
            }
            "delete_file" => {
                let target = path_arg();
                (OperationType::FileDelete, target, SandboxRiskLevel::High)
            }
            "read_file" => {
                let target = path_arg();
                (OperationType::FileRead, target, SandboxRiskLevel::Low)
            }
            // move/copy 触及源与目标两个路径，沙箱按**目标**归为写操作
            //（源由执行器的路径安全门覆盖）；此前完全没有映射，属于盲区。
            "move_file" | "copy_file" => {
                let target = args
                    .get("destination")
                    .or_else(|| args.get("source"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                (OperationType::FileWrite, target, SandboxRiskLevel::Medium)
            }
            // 与执行器 command_arg_of 的清单对齐（run_command / bash / shell）：
            // 漏 `shell` 会让该工具整体绕过沙箱的危险命令/白名单检查。
            "run_command" | "bash" | "shell" | "terminal_open" | "terminal_send" => {
                let target = args
                    .get("command")
                    .or_else(|| args.get("input"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                (
                    OperationType::CommandExecute,
                    target,
                    SandboxRiskLevel::High,
                )
            }
            "web_fetch" | "web_search" | "http_request" => {
                let target = args
                    .get("url")
                    .or_else(|| args.get("query"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                (
                    OperationType::NetworkAccess,
                    target,
                    SandboxRiskLevel::Medium,
                )
            }
            // 其他工具不触发沙箱检查
            _ => return None,
        };

        Some(OperationRequest::new(operation, target, risk))
    }

    /// 内置配置文件保护检查
    ///
    /// 防止 AI agent 修改自身配置文件（安全风险：恶意 MCP 服务器注入、hook 篡改等）。
    /// 拦截 write/edit/multi_edit/bash 工具对受保护配置文件的修改。
    ///
    /// 返回 `Some(reason)` 表示操作被拦截，`None` 表示允许。
    pub(super) fn check_config_protection(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Option<String> {
        // v1.0.437：完全访问（full）模式下放开受保护配置检查。
        //
        // 用户诉求原文：「在完全访问的情况下，不要限制对 .env 文件的访问，
        // 不然会经常导致读取失败」。全权是用户已显式表达「我信任这个环境」的授权，
        // 此时继续拦截只会制造摩擦（模型反复重试、瞎猜配置）。
        //
        // 保留项：`.git/*` 与 Agent 自身配置（`.mcp.json` / `settings.json`）**仍然保护**
        // —— 那不是「项目的 .env」，而是 Agent 自身的运行配置与版本库元数据，
        // 误写的代价与 .env 完全不同，不在本次放开范围内。
        let full_permission = self
            .executor
            .context()
            .permission_mode
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_str()
            == "full";

        /// 受保护的模式（仅保护 Agent 自身配置，不拦截用户项目内的普通清单文件）
        const PROTECTED_PATTERNS: &[&str] = &[
            ".mcp.json",
            ".sinocode/settings.json",
            ".claude/settings.json",
            ".sinocode/hooks.json",
            ".claude/hooks.json",
            ".git/config",
            ".git/head",
            ".git/index",
            ".env",
            ".env.local",
        ];

        /// v1.0.437：全权模式下额外放行的项目配置文件。
        /// 仅限项目自身的 .env 系列，不含 Agent 配置与 .git 元数据。
        const FULL_MODE_ALLOWED: &[&str] = &[".env", ".env.local"];

        /// 检查路径是否匹配受保护模式
        fn is_protected(path: &str) -> bool {
            if path.is_empty() {
                return false;
            }
            let normalized = path.replace('\\', "/");
            let lower = normalized.to_lowercase();
            PROTECTED_PATTERNS
                .iter()
                .any(|p| lower.ends_with(&p.to_lowercase()))
        }

        /// v1.0.437：全权模式下的放行判定 —— 命中 FULL_MODE_ALLOWED 则不拦。
        /// 语义是「本项目配置文件在完全访问下可写」，与 is_protected 配对使用。
        fn allowed_in_full_mode(path: &str) -> bool {
            let lower = path.replace('\\', "/").to_lowercase();
            FULL_MODE_ALLOWED
                .iter()
                .any(|p| lower.ends_with(&p.to_lowercase()))
        }

        /// 统一入口：全权模式先看放行名单，再走通用保护判定
        fn should_block(path: &str, full_permission: bool) -> bool {
            if full_permission && allowed_in_full_mode(path) {
                return false;
            }
            is_protected(path)
        }

        /// 构建拦截消息
        fn deny(file: &str) -> String {
            format!(
                "配置文件保护：禁止 AI 直接修改受保护的配置文件 '{}'。\
                 如需修改，请手动编辑或通过 /mcp 等专用命令操作。",
                file
            )
        }

        match tool_name {
            // 工具接受 path / file_path / file 任一别名，且执行器 get_path_arg
            // 优先取 path。v1.0.655：write_file 收编进 edit_file，只保留 edit_file 匹配。
            // 修复：旧实现只查 file_path——模型同时传 path=".git/config" 与
            // file_path="ok.txt" 时，保护检查看后者放行、执行侧却写前者，绕过配置保护。
            // 改为复用执行器同一份 path_arg_values，覆盖所有别名与数组形态。
            "edit_file" | "delete_file" | "multi_edit" | "insert_at_line" | "replace_lines"
            | "syntax_aware_edit" => {
                for path in sinocode_tools::executor::ToolExecutor::path_arg_values(args) {
                    if should_block(path, full_permission) {
                        return Some(deny(path));
                    }
                }
                None
            }
            // apply_patch: operations[].file_path / path / file + 顶层别名
            "apply_patch" => {
                for path in sinocode_tools::executor::ToolExecutor::path_arg_values(args) {
                    if should_block(path, full_permission) {
                        return Some(deny(path));
                    }
                }
                if let Some(ops) = args.get("operations").and_then(|v| v.as_array()) {
                    for op in ops {
                        for key in ["file_path", "path", "file"] {
                            let fp = op.get(key).and_then(|v| v.as_str()).unwrap_or("");
                            if !fp.is_empty() && should_block(fp, full_permission) {
                                return Some(deny(fp));
                            }
                        }
                    }
                }
                None
            }
            // hash_edit: edits[].file_path / path / file + 顶层别名
            "hash_edit" => {
                for path in sinocode_tools::executor::ToolExecutor::path_arg_values(args) {
                    if should_block(path, full_permission) {
                        return Some(deny(path));
                    }
                }
                if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
                    for op in edits {
                        for key in ["file_path", "path", "file"] {
                            let fp = op.get(key).and_then(|v| v.as_str()).unwrap_or("");
                            if !fp.is_empty() && should_block(fp, full_permission) {
                                return Some(deny(fp));
                            }
                        }
                    }
                }
                None
            }
            // move_file / copy_file: source 和 destination 都检查
            "move_file" | "copy_file" => {
                let source = args.get("source").and_then(|v| v.as_str()).unwrap_or("");
                let dest = args
                    .get("destination")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if should_block(source, full_permission) {
                    return Some(deny(source));
                }
                if should_block(dest, full_permission) {
                    return Some(deny(dest));
                }
                None
            }
            // run_command / bash: 检查命令是否修改受保护文件
            "run_command" | "bash" | "shell" | "exec" => {
                let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");

                if command.is_empty() {
                    return None;
                }

                let cmd_lower = command.to_lowercase();
                for pattern in PROTECTED_PATTERNS {
                    if !cmd_lower.contains(&pattern.to_lowercase()) {
                        continue;
                    }
                    // 全权模式：项目自身的 .env / .env.local 已放开（与文件类工具一致，
                    // v1.0.437）。run_command 分支此前漏接 full_permission，导致全权下
                    // 仍被「配置文件保护」拦截——用户已在全权模式下明确授权，应放行。
                    if full_permission && allowed_in_full_mode(pattern) {
                        continue;
                    }
                    // 命令引用了受保护文件，检查是否为只读操作
                    // 存在重定向或命令链操作符时，不视为只读
                    // 必须穷尽：不再以「含链式操作符」一刀切拒绝之后，这里是拦截
                    // 「管道右侧偷偷写文件」的关键防线。
                    let has_write_operator = has_shell_write_operator(&cmd_lower);

                    // 【实测事故】模型排查配置时执行了这条纯只读命令：
                    //   $c = Get-Content E:/proj/.env; if ($c) { $c | Where-Object {...} } ...
                    // 它只想脱敏查看环境变量，却因含 `|` 与 `;` 被判为链式操作 → 直接拦截。
                    // 这与「权限设为全权无关」：本检查在权限之前、且不看 permission_mode，
                    // 于是用户把权限调到最高仍然被拦，极易被误判为「权限设置有问题」。
                    if has_write_operator {
                        return Some(deny(pattern));
                    }

                    // v1.0.426：**不再**因「含链式操作符」一刀切拒绝，改为**逐语句**判定。
                    //
                    // 【为什么必须改】仅把 `|` 移出链式列表是不够的 —— 真实事故命令是：
                    //   $c = Get-Content E:/proj/.env -ErrorAction SilentlyContinue;
                    //   if ($c) { $c | Where-Object {...} | ForEach-Object {...} } else { "no .env" }
                    // 它含 `;`，按旧逻辑依旧被拒。而 PowerShell「先赋值、再判别、再过滤」
                    // 恰恰是最常见写法，拒掉它等于拒掉一大类合法排查操作。
                    //
                    // 安全性由两条**独立**扫描共同保证：
                    //   1. 写操作关键字扫描（上面 has_write_operator，覆盖整个命令串）；
                    //   2. command_is_read_only 的间接执行黑名单 + 逐语句只读白名单。
                    // 任一环节发现写意图即拒绝。
                    if !command_is_read_only(&cmd_lower) {
                        return Some(deny(pattern));
                    }
                }
                None
            }
            // run_python / run_javascript: 扫描代码中的文件写入 API，检查是否写入受保护文件
            "run_python" | "run_javascript" | "run_js" | "run_node" => {
                let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");

                if code.is_empty() {
                    return None;
                }

                // 在代码文本中搜索受保护文件路径引用
                let code_lower = code.to_lowercase();
                for pattern in PROTECTED_PATTERNS {
                    let pattern_lower = pattern.to_lowercase();
                    if !code_lower.contains(&pattern_lower) {
                        continue;
                    }
                    // 全权模式：项目自身的 .env / .env.local 已放开（与文件类工具一致）。
                    // run_python / run_javascript 分支此前同样漏接 full_permission。
                    if full_permission && allowed_in_full_mode(pattern) {
                        continue;
                    }

                    // 代码引用了受保护文件，进一步检查是否为写入操作
                    // 检测多种语言的文件写入 API 模式
                    let code_has_write_api = code_lower.contains("open(")
                        || code_lower.contains(".write(")
                        || code_lower.contains(".write_text(")
                        || code_lower.contains(".write_bytes(")
                        || code_lower.contains("writefile")
                        || code_lower.contains("write_sync")
                        || code_lower.contains("fs.write")
                        || code_lower.contains("fs.writefile")
                        || code_lower.contains("fs.writefilesync")
                        || code_lower.contains("writefilesync")
                        || code_lower.contains("shutil.move")
                        || code_lower.contains("shutil.copy")
                        || code_lower.contains("os.rename")
                        || code_lower.contains("os.replace")
                        || code_lower.contains("os.remove")
                        || code_lower.contains("os.unlink")
                        || code_lower.contains("pathlib")
                            && (code_lower.contains(".write_text(")
                                || code_lower.contains(".write_bytes("))
                        || code_lower.contains("subprocess")
                        || code_lower.contains("os.system")
                        || code_lower.contains("execsync")
                        || code_lower.contains("child_process")
                        || code_lower.contains("spawn(")
                        || code_lower.contains("exec(");

                    if code_has_write_api {
                        return Some(deny(pattern));
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// 执行 PostToolUse hooks
    pub(super) async fn run_post_tool_use(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        result_content: &str,
    ) {
        if let Some(ref hook_manager) = self.state.hook_manager {
            let context = HookContext {
                event: HookEvent::PostToolUse,
                tool_name: Some(tool_name.to_string()),
                tool_args: Some(args.clone()),
                tool_result: Some(serde_json::Value::String(result_content.to_string())),
                user_input: None,
                session_id: None,
                file_path: None,
                turn_iteration: None,
                turn_stats: None,
                provider_observation: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发调用可同时读取，
            // 仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::PostToolUse, &context).await;
            }
        }
    }

    /// 执行 PostToolUseFailure hooks（工具执行失败时触发，独立于 PostToolUse）
    ///
    /// 用于失败时的自愈逻辑（如 MCP 重连、错误记录、治理事件捕获等）。
    pub(super) async fn run_post_tool_use_failure(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        error_content: &str,
    ) {
        if let Some(ref hook_manager) = self.state.hook_manager {
            let context = HookContext {
                event: HookEvent::PostToolUseFailure,
                tool_name: Some(tool_name.to_string()),
                tool_args: Some(args.clone()),
                tool_result: Some(serde_json::Value::String(error_content.to_string())),
                user_input: None,
                session_id: None,
                file_path: None,
                turn_iteration: None,
                turn_stats: None,
                provider_observation: None,
            };
            // R12-DEEP-008: 限制读锁作用域到 execute_hooks 调用块。
            // 注意：execute_hooks 是 &self 方法，调用期间读锁会跨 await 持有
            // （hook 命令执行是异步的）。由于使用 RwLock，多个并发调用可同时读取，
            // 仅在 hook 注册/注销（低频操作）时会有短暂阻塞。
            {
                let hm = hook_manager.read().await;
                hm.execute_hooks(HookEvent::PostToolUseFailure, &context)
                    .await;
            }
        }
    }

    /// v1.0.410：触发 Observer 类生命周期 hook（fire-and-forget）。
    ///
    /// 用于 SubagentStart/SubagentStop/SessionStart/SessionStop/Stop/
    /// TaskCompleted 等通知型事件：仅执行用户配置的命令、记录日志，
    /// 其 proceed/reason 不影响主流程（与 PreToolUse/UserPromptSubmit 的
    /// Gate 语义区分）。无 hook_manager / 无匹配 hook 时立即返回。
    pub(super) async fn notify_lifecycle_hook(&self, event: HookEvent, tool_name: Option<&str>) {
        let Some(hook_manager) = self.state.hook_manager.as_ref() else {
            return;
        };
        let context = HookContext {
            event: event.clone(),
            tool_name: tool_name.map(|s| s.to_string()),
            tool_args: None,
            tool_result: None,
            user_input: None,
            session_id: self.session_id.clone(),
            file_path: None,
            turn_iteration: None,
            turn_stats: None,
            provider_observation: None,
        };
        let results = {
            let hm = hook_manager.read().await;
            hm.execute_hooks(event.clone(), &context).await
        };
        for r in &results {
            if !r.proceed {
                warn!(
                    "{:?} hook 报告 proceed=false（Observer 事件，不阻断主流程）: {}",
                    event,
                    r.reason.as_deref().unwrap_or("")
                );
            }
        }
    }

    /// 工具结果链式改写（对标 Pi `tool_result` middleware）
    ///
    /// 唯一调用点是 `finalize_tool_call` 的 `Ok(exec_result)` 分支开头：
    /// 串/并行两条主循环共用该路径，且位于结果写入会话消息、token 审计、
    /// 事件总线与会话日志**之前**，保证模型看到的内容与审计/UI 完全一致。
    ///
    /// - 无 handler 时零序列化开销（`tool_result_configured` 预检）。
    /// - 改写按注册顺序链式生效，后一个 handler 看到前一个的结果。
    /// - 只回写白名单字段（content / error / success / details），工具身份、
    ///   耗时、结构化结果、图片与控制流标志不受钩子影响。
    /// - 序列化/折叠失败一律保留原结果：钩子输出格式问题不得丢弃已产生的
    ///   工具副作用。
    pub(crate) async fn apply_tool_result_hooks(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        mut exec_result: sinocode_tools::types::ToolExecutionResult,
    ) -> sinocode_tools::types::ToolExecutionResult {
        let Some(ref hook_manager) = self.state.hook_manager else {
            return exec_result;
        };
        {
            let hm = hook_manager.read().await;
            if !hm.tool_result_configured() {
                return exec_result;
            }
        }
        let Ok(view) = serde_json::to_value(&exec_result) else {
            return exec_result;
        };
        let folded = {
            let hm = hook_manager.read().await;
            hm.fold_tool_result(tool_name, args, view).await
        };

        // 逐字段回写，避免整体反序列化让插件注入的未知键影响其它字段。
        if let Some(v) = folded.get("content") {
            if let Ok(content) = serde_json::from_value::<Option<String>>(v.clone()) {
                exec_result.content = content;
            }
        }
        if let Some(v) = folded.get("error") {
            if let Ok(error) = serde_json::from_value::<Option<String>>(v.clone()) {
                exec_result.error = error;
            }
        }
        if let Some(success) = folded.get("success").and_then(|v| v.as_bool()) {
            exec_result.success = success;
        }
        if let Some(v) = folded.get("details") {
            if let Ok(details) = serde_json::from_value::<Option<serde_json::Value>>(v.clone()) {
                exec_result.details = details;
            }
        }
        exec_result
    }
}

#[cfg(test)]
mod config_protection_tests {
    /// edit_file / delete_file 的配置保护必须覆盖 path / file_path / file 全部别名，
    /// 与执行器 get_path_arg 同口径。旧实现只查 file_path——模型同时传
    /// path=".git/config" 与 file_path="ok.txt" 时保护检查看后者放行、执行侧写前者，
    /// 绕过配置保护。用源码契约锁定分支复用 path_arg_values。
    #[test]
    fn edit_file_protection_checks_all_path_aliases() {
        let src = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/agent/hooks_sandbox.rs"
        ));
        // 拼接构造 needle 防自指：include_str! 读整个文件，含本测试。
        // v1.0.714：保护分支已扩展到 multi_edit/insert_at_line/replace_lines/syntax_aware_edit，
        // needle 取分支开头三个别名即可唯一锁定该 match 臂。
        let branch = ["\"edit_file\" | \"delete_file\" | \"multi_edit\"", ""].concat();
        let api = ["ToolExecutor::path_arg_values", "(args)"].concat();
        let start = src.find(&branch).expect("edit_file 保护分支应存在");
        let window = &src[start..start + 500.min(src.len() - start)];
        assert!(
            window.contains(&api),
            "edit_file/delete_file 配置保护必须复用 path_arg_values 覆盖全部路径别名"
        );
    }
}
