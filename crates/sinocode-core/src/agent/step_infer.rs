// =============================================================================
// SinoCode Core - Agent Loop: 步骤：推理
// =============================================================================

use super::*;

impl AgentLoop {
    /// 修复消息历史中不配对的 tool_calls
    ///
    /// toModelMessagesEffect（errored assistant 跳过）机制
    /// 在每次推理前对消息历史进行彻底清洗：
    ///
    /// 1. 清理 assistant 消息中空 id/空 name 的 tool_calls
    ///    - 若过滤后 tool_calls 为空，将消息降级为纯文本 assistant 消息
    /// 2. 移除孤立的 tool_result（没有对应 tool_calls 的 tool 消息）
    /// 3. 为有效但不配对的 tool_calls 补占位 tool_result
    ///
    /// 常见触发场景：
    /// - 模型返回空工具名/空参数的 tool_calls（流中断或增量未完整）
    /// - 上下文压缩丢失了部分 tool_result 消息
    /// - 会话恢复时消息历史不完整（旧版本数据）
    /// - 工具阶段被外层墙钟/取消强制中止，step_execute future 被 drop
    pub(super) async fn repair_unpaired_tool_calls(&mut self) {
        let original_len = self.messages.len();
        let mut changed = false;

        // 第 1 步：清理 assistant 消息中无效的 tool_calls
        for msg in self.messages.iter_mut() {
            if msg.role == "assistant" {
                if let Some(ref tool_calls) = msg.tool_calls {
                    if !tool_calls.is_empty() {
                        let mut valid: Vec<_> = tool_calls
                            .iter()
                            .filter(|tc| !tc.id.is_empty() && !tc.function.name.is_empty())
                            .cloned()
                            .collect();

                        if valid.len() != tool_calls.len() {
                            let removed = tool_calls.len() - valid.len();
                            warn!(
                                "清理 assistant 消息中 {} 个无效 tool_calls（空 id/name）",
                                removed
                            );
                            changed = true;
                        }

                        // 修复被截断的工具调用参数（流式传输中断产生）。
                        // 无效 JSON 会被 API 拒绝（400 Invalid request parameters），
                        // 且持久化在会话历史中导致每次重试都复现同样的错误。
                        for tc in &mut valid {
                            let repaired = sinocode_models::types::repair_json_arguments(
                                &tc.function.arguments,
                            );
                            if repaired != tc.function.arguments {
                                warn!("修复截断的工具调用参数 [{}]（历史消息）", tc.function.name);
                                tc.function.arguments = repaired;
                                changed = true;
                            }
                        }

                        if valid.is_empty() {
                            msg.tool_calls = None;
                            changed = true;
                            warn!("assistant 消息的所有 tool_calls 均无效，降级为纯文本消息");
                        } else {
                            msg.tool_calls = Some(valid);
                        }
                    }
                }
            }
        }

        // 第 1.5 步：把夹在 assistant(tool_calls) 与 tool_result 之间的 system 提示
        // 移到该批次 tool_result 之后。
        //
        // 【为什么需要】低产出收敛提示、重复工具自纠偏等提示是在**推理完成后、
        // 工具执行前** push 的，此时本轮 tool_calls 的结果还没落地，消息顺序会变成
        // assistant(tool_calls) → system → tool。第 2 步的严格顺序检查会把真实的
        // tool_result 判为「孤立」并删除，再靠 tool_result_store 恢复（2026-12-06
        // 00:0x 会话的 `replace` 记录里反复出现「结果曾被历史修复误删」）。
        // system 提示本来就是给下一次推理看的，移到 tool_result 之后语义不变，
        // 既保住真实结果，又满足 API「tool_calls 后必须紧跟 tool」的校验。
        // 先做零拷贝探测：只有确实存在「批次内既有 system 又有 tool」才重建，
        // 避免每轮推理都整份克隆消息历史（长会话有上百条大结果）。
        let needs_reorder = {
            let mut i = 0usize;
            let mut need = false;
            while i < self.messages.len() {
                let opens_tool_batch = self.messages[i].role == "assistant"
                    && self.messages[i]
                        .tool_calls
                        .as_ref()
                        .is_some_and(|tcs| !tcs.is_empty());
                if !opens_tool_batch {
                    i += 1;
                    continue;
                }
                let mut end = i + 1;
                while end < self.messages.len()
                    && matches!(self.messages[end].role.as_str(), "system" | "tool")
                {
                    end += 1;
                }
                let window = &self.messages[i + 1..end];
                if window.iter().any(|m| m.role == "tool")
                    && window.iter().any(|m| m.role == "system")
                {
                    need = true;
                    break;
                }
                i = end;
            }
            need
        };
        if needs_reorder {
            let mut normalized: Vec<ChatMessage> = Vec::with_capacity(self.messages.len());
            let mut idx = 0usize;
            while idx < self.messages.len() {
                let opens_tool_batch = self.messages[idx].role == "assistant"
                    && self.messages[idx]
                        .tool_calls
                        .as_ref()
                        .is_some_and(|tcs| !tcs.is_empty());
                if !opens_tool_batch {
                    normalized.push(self.messages[idx].clone());
                    idx += 1;
                    continue;
                }
                let mut end = idx + 1;
                while end < self.messages.len()
                    && matches!(self.messages[end].role.as_str(), "system" | "tool")
                {
                    end += 1;
                }
                let window = &self.messages[idx + 1..end];
                let has_tool = window.iter().any(|m| m.role == "tool");
                let has_system = window.iter().any(|m| m.role == "system");
                normalized.push(self.messages[idx].clone());
                if has_tool && has_system {
                    normalized.extend(window.iter().filter(|m| m.role == "tool").cloned());
                    normalized.extend(window.iter().filter(|m| m.role == "system").cloned());
                } else {
                    normalized.extend(window.iter().cloned());
                }
                idx = end;
            }
            self.messages = normalized;
            changed = true;
            warn!("历史修复：已将夹在 tool_calls 与 tool_result 之间的 system 提示移到结果之后");
        }

        // 第 2 步：移除孤立的 tool_result
        // 严格顺序检查：tool_result 必须紧跟在 assistant(tool_calls) 或另一个合法的 tool_result 后面。
        // 使用"当前活跃的 tool_call_ids"集合，而非全局累积集合——
        // 一旦出现非 tool 消息（user/assistant 无 tool_calls 等），活跃集合即清空，
        // 后续的 tool 消息即使 tool_call_id 与之前的 assistant 匹配也会被判定为孤立。
        // 这修复了 API 400 "Message has tool role, but there was no previous assistant
        // message with a tool call!" 的残留场景。
        let mut active_tool_call_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut indices_to_remove: Vec<usize> = Vec::new();

        for (i, msg) in self.messages.iter().enumerate() {
            match msg.role.as_str() {
                "assistant" => {
                    if let Some(ref tool_calls) = msg.tool_calls {
                        if !tool_calls.is_empty() {
                            // 新的 assistant(tool_calls) 开启新的活跃集合
                            active_tool_call_ids.clear();
                            for tc in tool_calls {
                                active_tool_call_ids.insert(tc.id.clone());
                            }
                        } else {
                            // assistant 有 tool_calls 字段但为空，视为无 tool_calls
                            active_tool_call_ids.clear();
                        }
                    } else {
                        // assistant 无 tool_calls，清空活跃集合
                        active_tool_call_ids.clear();
                    }
                }
                "tool" => {
                    let tc_id = msg.tool_call_id.as_deref().unwrap_or("");
                    if !active_tool_call_ids.contains(tc_id) {
                        warn!(
                            "移除孤立的 tool_result（位置 {}，tool_call_id='{}' 前面无对应 assistant tool_calls 或已被其他消息隔断）",
                            i, tc_id
                        );
                        indices_to_remove.push(i);
                        changed = true;
                    } else {
                        // 已响应的 tool_call_id 从活跃集合中移除，防止重复 tool_result
                        active_tool_call_ids.remove(tc_id);
                    }
                }
                "system" => {
                    // 框架注入的 system 提示（收敛/自纠偏）不是轮次边界。第 1.5 步
                    // 已把夹在批次中间的提示移到结果之后，这里仍保持透明，避免历史
                    // 里残留的夹层提示让真实 tool_result 被误删。
                }
                _ => {
                    // user 等消息，清空活跃集合
                    active_tool_call_ids.clear();
                }
            }
        }

        // 倒序删除以避免索引偏移
        for &i in indices_to_remove.iter().rev() {
            self.messages.remove(i);
        }

        // 第 3 步：为有效但不配对的 tool_calls 补占位 tool_result
        // 必须插入到对应 assistant 消息之后
        let mut inserts: Vec<(usize, Vec<ChatMessage>)> = Vec::new();
        for (i, msg) in self.messages.iter().enumerate() {
            if msg.role == "assistant" {
                if let Some(ref tool_calls) = msg.tool_calls {
                    let mut unpaired: Vec<String> = Vec::new();
                    for tc in tool_calls {
                        let has_result = self.messages[i + 1..]
                            .iter()
                            .any(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(&tc.id));
                        if !has_result {
                            unpaired.push(tc.id.clone());
                        }
                    }
                    if !unpaired.is_empty() {
                        warn!(
                            "检测到 {} 个不配对的 tool_calls（assistant 消息位置 {}），尝试恢复/补占位 tool_result: {:?}",
                            unpaired.len(),
                            i,
                            unpaired
                        );
                        // 优先从 tool_result_store 恢复真实结果（v1.0.474 根因修复）：
                        // 会话实证——工具执行成功、ToolCallFinished(success=true) 已发、
                        // 真实结果也 push 过，但 step_decide 在 assistant(tool_calls) 与
                        // tool 结果之间注入的 system 提示（churn 收敛/doom_loop 策略）
                        // 使第 2 步严格顺序判定把真实结果当"孤立"删除。store 在
                        // finalize_tool_call 里已存全量结果，此处直接取回即可无损恢复。
                        // 走 read_result（内存 miss 回读落盘 spill），大结果被容量
                        // 淘汰后崩溃恢复仍可无损取回。
                        let placeholders: Vec<ChatMessage> = unpaired
                            .iter()
                            .map(|id| {
                                let restored =
                                    sinocode_tools::tool_result_store::read_result(id);
                                match restored {
                                    Some(content) => {
                                        warn!(
                                            "tool_call_id='{}' 的结果已从 tool_result_store 恢复（原结果曾被误删）",
                                            id
                                        );
                                        ChatMessage::tool_result(
                                            id,
                                            format!(
                                                "{}\n[系统说明：该结果已从本地完整结果存储补齐，可直接使用。]",
                                                content
                                            ),
                                        )
                                    }
                                    None => ChatMessage::tool_result(
                                        id,
                                        "[工具调用结果缺失：该调用可能已开始执行，但结果未被持久记录，\
                                         执行结果未知（可能未执行、也可能已执行成功或失败）。\
                                         请按工具语义决定是否重试：只读或幂等操作可以直接重新调用；\
                                         可能产生副作用的操作（写入、删除、发送、支付、执行命令等），\
                                         先核实外部实际状态或询问用户，切勿盲目重试造成重复副作用。\
                                         若该结果此前已成功获取，可用 read_tool_result(tool_call_id) 取回。]",
                                    ),
                                }
                            })
                            .collect();
                        inserts.push((i + 1, placeholders));
                        changed = true;
                    }
                }
            }
        }

        // 倒序插入，避免索引偏移
        for (pos, placeholders) in inserts.into_iter().rev() {
            let pos = pos.min(self.messages.len());
            for (offset, msg) in placeholders.into_iter().enumerate() {
                self.messages.insert(pos + offset, msg);
            }
        }

        if changed {
            let msg = format!(
                "消息历史修复完成: {} → {} 条消息",
                original_len,
                self.messages.len()
            );
            // 内部自愈：为不配对的 tool_calls 补占位 tool_result，保证消息结构对
            // API 合法（否则请求会被拒）。纯后台修复，仅记日志，不再作为可见
            // Warning 推给聊天窗（用户无需看到"68 → 70 条消息"这类内部信息）。
            warn!("{}", msg);
        }
    }

    /// 步骤：调用模型推理
    ///
    /// 如果设置了路由器，使用路由器选择模型并推理；
    /// 否则使用默认的 provider 进行推理。
    pub(super) async fn step_infer(&mut self) -> CoreResult<()> {
        trace!("步骤: 模型推理");

        // 调试日志：记录推理开始时的状态
        {
            let msg_count = self.messages.len();
            let model = self.model_name().to_string();
            info!(
                "step_infer 开始：模型={}, 消息数={}, 迭代={}, 状态={:?}",
                model, msg_count, self.state.iteration, self.state.state
            );
            // 记录消息角色分布
            let role_counts: Vec<(String, usize)> = {
                let mut counts = std::collections::HashMap::new();
                for msg in &self.messages {
                    *counts.entry(format!("{:?}", msg.role)).or_insert(0) += 1;
                }
                counts.into_iter().collect()
            };
            info!("消息角色分布: {:?}", role_counts);
        }

        // 清洗历史中的空链接伪语法（兼容旧会话已污染的 history），打断模型复读反馈循环
        self.clean_history_empty_link_refs();

        // 修复消息历史中不配对的 tool_calls：
        // 如果最后一条 assistant 消息包含 tool_calls 但后续缺少对应的 tool_result，
        // 补上占位 tool_result，避免 API 400 "insufficient tool messages" 错误
        self.repair_unpaired_tool_calls().await;

        // 发送推理开始事件（对标 MiMo-Code 的事件边界）
        let _ = self
            .event_tx
            .send(AgentStreamEvent::InferenceStart {
                model_name: self.last_inference_model.clone(),
                iteration: self.state.iteration,
                created_at: Some(chrono::Utc::now()),
            })
            .await;

        // 判断是否使用路由器
        if let Some(ref router) = self.router {
            // v1.0.588：推理前懒刷新当前 provider 的动态模型目录（TTL 内零网络开销），
            // 让网关 `/v1/models` 的 reasoning 能力声明进入缓存——下方的
            // `effective_reasoning_effort` 据此判断"静态目录未登记但网关声明支持"的模型。
            // 用 clone 避免与下方 `&self.router` 借用冲突；刷新失败按静态口径兜底。
            {
                let catalog_router = router.clone();
                if let Some(provider_name) = catalog_router.resolve_agent_provider_name() {
                    let _ = catalog_router
                        .refresh_catalog(Some(&provider_name), false)
                        .await;
                }
            }

            // 使用路由器推理
            // 先克隆用户输入，避免借用冲突
            let user_input_owned = self.last_user_input.clone().unwrap_or_default();

            // 构建推理请求：同时保留 route() 选出的 provider 名，供下方扩展思考
            // 能力判断使用（B1：必须用**实际路由** provider，而非启动期默认 provider）。
            // 不能读 get_last_route_info()——用户显式选模型时 find_provider_for_model
            // 成功路径不写该字段，只有自动选择/回退才写，用它判断会漏掉常见场景。
            // 会话级粘性路由（v1.0.641）：同会话沿用上次模型，避免按每轮输入的
            // 复杂度在 simple/medium/complex 之间切换——每切一次就换一个 provider
            // 缓存命名空间，该轮输入 100% miss。
            let (route_provider_name, model) = match router.route_for_session(&user_input_owned) {
                Ok((provider, model)) => (Some(provider), model),
                Err(_) => (None, self.model_name().to_string()),
            };
            let route_provider_supports_thinking = route_provider_name
                .as_deref()
                .and_then(|name| router.get_provider(name))
                .map(|p| p.supports_extended_thinking())
                .unwrap_or_else(|| self.provider.supports_extended_thinking());
            // 强制工具选择同样按**实际路由** provider 的能力判定：OpenAI/DeepSeek
            // 支持 `tool_choice: "required"`，Anthropic/Gemini 等协议尚未映射。
            let route_provider_supports_forced_choice = route_provider_name
                .as_deref()
                .and_then(|name| router.get_provider(name))
                .map(|p| p.supports_forced_tool_choice())
                .unwrap_or(false);

            // v1.0.325：任务执行中途模型发生变化时，明确告知用户 from→to + 当前时间。
            // v1.0.536：通知**不再在请求前发**——此处拿到的只是「选定模型」，而
            // 路由兜底（提供商冷却/默认兜底）后实际用的是另一个模型，响应后才会
            // 同步进 last_iteration_model。两个口径交替，导致「选定 agnes → 实际
            // dots」的每个迭代都误报一条「模型已切换：dots → agnes」（实测
            // v1.0.535 会话 50 秒刷 4 条，实际每轮都在用 dots）。通知统一挪到
            // 响应后按**实际模型**发（见下方 late_route_info 同步处）。
            // 请求前那次 `notify_route_fallback` 已删除：route() 预检的回退在
            // 响应后会被 `get_last_route_info()` 再读一次，两处都发就是同一条
            // 提示连发两次（2026-11-30 会话事件 [46]/[47] 实测）。
            self.last_inference_model = Some(model.clone());
            // P4：context_edit 投影——请求侧按稳定 id 删除/替换目标消息，
            // self.messages 保持原始历史（压缩/rewind/导出不受影响）
            let mut request = ChatRequest::new(model, self.request_messages());
            request = request.with_prompt_cache_key(self.prompt_cache_key());

            // 如果有可用工具且默认 provider 支持工具调用，则附加工具定义
            // 使用锁定的工具快照以保持 prompt cache 命中率
            let tools_snapshot = self.tool_definitions().await;
            if !tools_snapshot.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(tools_snapshot);
                // 触顶禁止工具调用；连续空转则强制调用（仅在 provider 明确支持时），
                // 其余保持 auto（决策见 `tool_choice_for_request`）。
                let choice = self.tool_choice_for_request(route_provider_supports_forced_choice);
                request = request.with_tool_choice(choice);
            }

            // 记录本次请求的线上前缀（工具指纹 + 消息前缀）。
            // 路由分支是生产主路径（GUI/TUI 都装 router），此前完全没有记录，
            // 缓存违背诊断长期是盲区；只接直连分支等于没接。
            self.track_prompt_cache_prefix(
                &request.messages,
                request.tools.as_ref().map(|t| t.as_slice()),
            );

            // 设置最大输出 Token
            request = request.with_max_tokens(self.effective_request_max_tokens());

            // 编码任务使用低 temperature，确保确定性输出
            request = request.with_temperature(0.2);
            if let Some(effort) = self.effective_reasoning_effort() {
                request = request.with_reasoning_effort(effort);
            }

            // B1 修复：路由分支是 GUI/TUI 生产主路径，用户开启 extended_thinking 后
            // 此前只有直连分支（step_infer_with_provider）与子代理单轮会注入，路由
            // 主路径静默忽略该配置——thinking 在生产路径始终不生效。这里与直连分支
            // 同口径补齐注入，能力判断用上面 route() 解析出的实际 provider，避免把
            // thinking 配置发给不支持的端点导致 400。enabled 默认 false，仅修改
            // 显式开启 thinking 的用户请求，不改变其他用户行为。
            // provider 能力用 route() 实际选出的那个（B1 口径），不是启动期
            // 默认 provider——二者可能不同。
            if let Some(thinking) = self.effective_thinking_config(route_provider_supports_thinking)
            {
                request = request.with_extended_thinking(thinking);
            }

            // P0-1（2026-12-26 Pi 对照）：路由分支是 GUI/TUI 生产主路径，此前
            // 从不调用 PrepareRequest Gate——装了该钩子的插件在主路径完全不生效
            //（拒绝/改写 model/temperature/max_tokens/system/注入 additional_context
            // 全部旁路），只有直连分支与子代理单轮过门。这里与 step_infer_with_provider
            // 同口径补齐：拒绝 → HookGateDenied（上层按策略性控制流干净收尾）；
            // 放行 → 应用请求改写与本轮动态上下文（只进本轮请求副本，不落历史）。
            request = match self.prepare_request_decision().await {
                PrepareRequestDecision::Denied(reason) => {
                    warn!("PrepareRequest 钩子拦截本轮推理（router 分支）: {}", reason);
                    return Err(CoreError::HookGateDenied(reason));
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
            // route_and_chat* 会用 route_for_session 的结果覆盖 request.model，
            // 钩子改写模型必须走「按请求模型解析提供商」的定向路径
            //（chat_stream_for_model / chat_for_model，与子代理同链路：显式
            // provider/ 前缀解析 + 认领候选 + 冷却/兜底）。改写只作用于本轮请求，
            // 不动 router.user_override / 粘性路由——那是用户会话级选择，
            // PrepareRequest 的契约是请求级（与直连分支只改 request.model 一致）。
            let hook_model_override = self
                .last_inference_model
                .as_deref()
                .is_some_and(|routed| routed != request.model);
            if hook_model_override {
                self.last_inference_model = Some(request.model.clone());
            }

            // 尝试路由流式推理（带取消 + 超时包装）
            //
            // 与 step_infer_with_provider 相同的 M6 加固：推理入口支持取消。
            // 此前直接 await try_route_stream_inference，其连接阶段（provider.chat_stream /
            // router.route_and_chat_stream）不感知取消信号——模型 API 连接挂起时
            // token.cancel() 无效，只能等 provider 内部超时（连接 300s + body idle 180s），
            // 单次推理最长挂 ~480s，期间前端收不到任何事件，表现为「一直思考中、
            // 输出也没有、停止按钮无效」，最终由外层 1800s 超时兜底。
            // 改造为 select! { biased; 取消优先; timeout(inference_timeout, ...) }：
            // - 取消信号到达时立即返回 Err（drop 底层 future 会中断连接中的请求）
            // - 超时（inference_timeout_secs，默认 120s）后回退到路由非流式推理
            //
            // v1.0.463：流式推理的总时长上限**不得短于**「纯思考超时」
            // （thinking_only_timeout_secs，默认 180s），否则外层上限会先于该判据
            // 生效，把「持续吐 thinking、尚无正文」的推理流当成卡死掐断。
            // 2026-10-15 会话实证：glm-5.3-flash 在 iter 1 持续吐 thinking token、
            // 连接与流都健康，仍在 120s 被掐断（thinking_only 的 180s 根本没机会
            // 触发），随后回退非流式又耗 120s、仍超时，整个迭代被迫重跑；
            // 另有 6 个历史会话共 35 处同类「路由推理超时」告警。取两者较大值，
            // 让内层判据（纯思考 / idle）先生效，外层上限只兜真正挂死的连接。
            // 注：非流式回退没有 thinking 事件、也就没有纯思考判据，仍沿用
            // inference_timeout，保留其原有的挂起兜底强度。
            let cancel_token = self.cancellation_token.clone();
            let inference_timeout =
                std::time::Duration::from_secs(self.config.inference_timeout_secs);
            let stream_timeout = std::time::Duration::from_secs(
                self.config
                    .inference_timeout_secs
                    .max(self.config.thinking_only_timeout_secs),
            );
            let response_result = tokio::select! {
                biased;
                _ = cancel_token.cancelled() => {
                    info!("推理被用户取消（step_infer router 分支）");
                    return Err(CoreError::Internal("推理已被用户取消".to_string()));
                }
                r = tokio::time::timeout(
                    stream_timeout,
                    async {
                        if hook_model_override {
                            self.try_model_stream_inference(request.clone()).await
                        } else {
                            self.try_route_stream_inference(&user_input_owned, request.clone())
                                .await
                        }
                    },
                ) => {
                    match r {
                        Ok(result) => result,
                        Err(_) => {
                            // 路由流式推理超时，回退到路由非流式推理（同样带取消 + 超时保护，
                            // 避免非流式调用（router.route_and_chat）在连接阶段挂起时无法取消/超时，
                            // 否则仍会卡到外层 1800s 总超时）
                            warn!("路由流式推理超时（{}秒），回退到路由非流式推理", stream_timeout.as_secs());
                            tokio::select! {
                                biased;
                                _ = cancel_token.cancelled() => {
                                    info!("推理被用户取消（step_infer router 非流式回退）");
                                    return Err(CoreError::Internal("推理已被用户取消".to_string()));
                                }
                                r2 = tokio::time::timeout(
                                    inference_timeout,
                                    async {
                                        if hook_model_override {
                                            self.try_model_non_stream_inference(request).await
                                        } else {
                                            self.try_route_non_stream_inference(
                                                &user_input_owned,
                                                request,
                                            )
                                            .await
                                        }
                                    },
                                ) => {
                                    match r2 {
                                        Ok(result) => result,
                                        Err(_) => {
                                            warn!("路由非流式推理超时（{}秒），终止本次推理", self.config.inference_timeout_secs);
                                            // 与 step_infer_with_provider 对称：递增连续超时计数，
                                            // 否则「截断自动续写」预算守卫 consecutive_timeouts < 3 恒为真
                                            self.state.consecutive_timeouts += 1;
                                            return Err(CoreError::Internal(format!(
                                                "路由推理超时（{}秒），请检查网络连接或模型配置",
                                                self.config.inference_timeout_secs
                                            )));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            };

            match response_result {
                Ok((content, mut tool_calls, usage, rule_trigger, finish_reason)) => {
                    // 推理成功，重置连续超时计数（与 step_infer_with_provider 对称）
                    self.state.consecutive_timeouts = 0;
                    // 推理期间路由可能再次发生回退（提供商冷却切换、候选切换、
                    // 默认提供商兜底等）——这类回退在 route() 预检时看不到，
                    // 需要拿到响应后补发一次可见提示，并同步真实调用的模型名，
                    // 保证 UI 显示与计费口径都指向实际使用的模型。
                    let late_route_info =
                        self.router.as_ref().and_then(|r| r.get_last_route_info());
                    let route_fallback_actual = late_route_info
                        .as_ref()
                        .filter(|info| info.fallback_occurred && !info.actual_model.is_empty())
                        .map(|info| info.actual_model.clone());
                    if let Some(info) = &late_route_info {
                        if info.fallback_occurred {
                            self.notify_route_fallback(info, &user_input_owned).await;
                        }
                    }
                    // v1.0.536：模型切换通知统一在**响应后**按「实际使用的模型」发
                    //（有路由回退用 actual_model，否则就是选定模型）。请求前发的旧
                    // 口径拿的是选定模型，与响应后同步进 last_iteration_model 的
                    // 实际模型每迭代交替——「选定 agnes → 实际 dots」的每个迭代都
                    // 误报一条「模型已切换：dots → agnes」（实测 v1.0.535 某会话
                    // 50 秒刷 4 条，而实际每轮都在用 dots）。按实际口径后，冷却
                    // 兜底期间每个迭代 actual 相同不再误报；真正换模型（恢复切换、
                    // 冷却结束切回）仍各提示一次。
                    let actual_model = route_fallback_actual
                        .unwrap_or_else(|| self.last_inference_model.clone().unwrap_or_default());
                    if !actual_model.is_empty() {
                        self.notify_model_switch(&actual_model).await;
                        self.last_inference_model = Some(actual_model);
                    }
                    // TTSR: 如果规则触发，注入提醒并重试推理
                    if let Some(trigger) = rule_trigger {
                        info!("流式规则 '{}' 触发，注入提醒后重试推理", trigger.rule_name);
                        // 注入规则提醒到上下文（在上下文压缩后仍保留）
                        self.context
                            .builder_mut()
                            .add_rules(trigger.reminder.clone())
                            .map_err(|e| CoreError::Internal(format!("注入流式规则失败: {}", e)))?;
                        // 回到 BuildingPrompt 状态，主循环将重新推理
                        self.state = AgentLoopState {
                            state: AgentState::BuildingPrompt,
                            iteration: self.state.iteration,
                            previous_state: Some(AgentState::Inferring),
                            error_message: None,
                            waiting_for_user: false,
                            consecutive_compactions: self.state.consecutive_compactions,
                            recent_tool_signatures: self.state.recent_tool_signatures.clone(),
                            loop_detection_threshold: self.state.loop_detection_threshold,
                            failed_approaches: self.state.failed_approaches.clone(),
                            loop_detection_count: self.state.loop_detection_count,
                            // Bug H4 修复：状态转换不应重置 consecutive_tool_failures
                            consecutive_tool_failures: self.state.consecutive_tool_failures,
                            consecutive_failed_key: self.state.consecutive_failed_key.clone(),
                            consecutive_failed_count: self.state.consecutive_failed_count,
                            identical_failure: self.state.identical_failure.clone(),
                            consecutive_timeouts: self.state.consecutive_timeouts,
                            max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
                            invalid_output_continuation_count: self
                                .state
                                .invalid_output_continuation_count,
                            circuit_breaker: std::mem::take(&mut self.state.circuit_breaker),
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
                            completed_boundary_request_counts: self
                                .state
                                .completed_boundary_request_counts
                                .clone(),
                            pending_boundary: self.state.pending_boundary,
                            last_todos_json: self.state.last_todos_json.clone(),
                            plan_boundary_compaction_count: self
                                .state
                                .plan_boundary_compaction_count,
                            compaction_tolerance_remaining: self
                                .state
                                .compaction_tolerance_remaining,
                            compaction_no_reduction: self.state.compaction_no_reduction,
                            token_anchor: self.state.token_anchor.clone(),
                        };
                        return Ok(());
                    }

                    // 截断自动续写 + Provider 守门检测
                    let content = if Self::is_truncated_finish_reason(&finish_reason)
                        && tool_calls.is_empty()
                        && self.state.consecutive_timeouts < 3
                    {
                        self.auto_continue_output(content).await?
                    } else {
                        // 检测守门停止并提示用户
                        if let Some(notice) = Self::provider_guardrail_notice(
                            &finish_reason,
                            content.is_empty(),
                            self.last_inference_had_thinking,
                        ) {
                            // R5-BUG-008: Warning 通道满时降级为 warn! 日志
                            // 空响应告警由内部重试机制处理，无需展示给用户
                            if !notice.contains("空响应")
                                && self
                                    .event_tx
                                    .try_send(AgentStreamEvent::Warning(notice.clone()))
                                    .is_err()
                            {
                                warn!(
                                    "Provider guardrail notice（事件通道满，降级为日志）: {}",
                                    notice
                                );
                            }
                        }
                        content
                    };

                    // 清洗模型退化输出的空链接引用伪语法（`[](file_path:)` 等）与 U+FFFC，
                    // 仅清洗写入会话历史的消息正文：避免模型在下一轮看到自己的复读轨迹
                    // 而继续模仿（反馈循环），同时保留原始 content 供 Goal Gate 判定。
                    // v1.0.478：一并剥掉「工具调用的文本化渲染」残留（见
                    // strip_degenerate_tool_call_text），避免无意义片段落进历史。
                    let history_content = Self::strip_degenerate_tool_call_text(
                        &Self::strip_empty_link_refs(&content),
                    );

                    let mut assistant_msg = if tool_calls.is_empty() {
                        ChatMessage::assistant(&history_content)
                    } else {
                        // 清洗工具调用参数：防止截断的无效 JSON 写入会话历史
                        for tc in &mut tool_calls {
                            let repaired = sinocode_models::types::repair_json_arguments(
                                &tc.function.arguments,
                            );
                            if repaired != tc.function.arguments {
                                warn!("修复历史写入前的截断工具参数 [{}]", tc.function.name);
                                tc.function.arguments = repaired;
                            }
                        }
                        ChatMessage::assistant_with_tools(&history_content, tool_calls.clone())
                    };
                    // v1.0.444：把推理模型的思考随助手消息一起持久化，
                    // 修复「space-bunny 等推理模型在仅工具调用轮次思考被整体丢失」的问题。
                    // v1.0.505：Anthropic thinking 块签名同时落盘，下一轮原样回放。
                    let reasoning = self.last_inference_reasoning.take();
                    let reasoning_signature = self.last_inference_reasoning_signature.take();
                    if let Some(reasoning) = reasoning {
                        if !reasoning.trim().is_empty() {
                            assistant_msg.reasoning_content = Some(reasoning);
                            assistant_msg.thinking_signature = reasoning_signature;
                        }
                    }
                    // P1-2：估算必须在助手消息入历史**之前**取——入历史后再估算会
                    // 把模型刚生成的输出也算成输入，校准因子被系统性压小。
                    #[cfg(not(test))]
                    let calibration_estimate = self.context.estimate_tokens_for(&self.messages);
                    self.messages.push(assistant_msg);

                    // 调试日志：记录推理响应
                    info!(
                        "step_infer 响应：content长度={}, tool_calls数={}, finish_reason={:?}, usage={:?}",
                        content.len(), tool_calls.len(), finish_reason, usage
                    );
                    if !tool_calls.is_empty() {
                        let tool_names: Vec<String> = tool_calls
                            .iter()
                            .map(|tc| format!("{}({})", tc.function.name, tc.id))
                            .collect();
                        info!("工具调用: {:?}", tool_names);
                    }

                    // 从模型本次输出中刷新任务步骤计划（任务进度条数据源）
                    self.sync_task_steps(&content).await;
                    self.last_inference_content = Some(content);
                    self.last_inference_tool_calls = Some(tool_calls);
                    // P1-2：用真实 usage 校准 token 估算（tokPerChar 自适应）
                    // 测试构建下跳过：防止 mock usage 污染全局校准因子
                    #[cfg(not(test))]
                    if let Some(ref u) = usage {
                        // A2：真实缓存命中率观测。分母必须用协议感知口径：
                        // Anthropic 下 prompt_tokens 不含缓存命中部分，直接传会
                        // 让命中率被系统性算低（见 Usage::billable_input_tokens 注释）。
                        // B2：口径必须按**实际路由** provider，不能用默认 self.provider——
                        // 路由分支可能落到另一协议/TTL 的 provider，用错会让分母口径
                        // 与冷启动判据系统性失真。late_route_info 反映运行时回退，
                        // route_provider_name 是请求前预选（显式选模型时 to_provider 空）。
                        // 注意：这里不能复用外层 `router`（from line 258）——它在
                        // self.sync_task_steps(&mut self) 之后仍被借用会触发 E0502。
                        // 现取一次短 borrow，解析出 owned 的 type/ttl 后引用即结束。
                        let observed_provider = self.resolve_cache_observation_provider(
                            self.router.as_ref().expect("路由分支必有 router"),
                            late_route_info
                                .as_ref()
                                .and_then(|i| i.to_provider.as_deref()),
                            route_provider_name.as_deref(),
                        );
                        let observed_type = observed_provider.provider_type();
                        let is_anthropic =
                            observed_type == sinocode_models::provider::ProviderType::Anthropic;
                        let cache_ttl =
                            crate::cache_tracker::cache_ttl_for_provider(observed_provider);
                        if let Some(sample) = crate::token_counter::calibration_sample(
                            calibration_estimate,
                            u,
                            &observed_type,
                        ) {
                            crate::token_counter::observe_actual_tokens(
                                sample.estimated,
                                sample.actual,
                            );
                        }
                        crate::cache_tracker::observe_cache_usage(
                            self.session_id.as_deref().unwrap_or("main"),
                            u.cache_read_input_tokens as u64,
                            u.billable_input_tokens(observed_type),
                            u.cache_creation_input_tokens as u64,
                            is_anthropic,
                            cache_ttl,
                        );
                    }
                    self.last_inference_usage = usage;
                    self.last_finish_reason = finish_reason;
                    // v1.0.414：以本轮真实 API usage 建立上下文 token 锚点
                    if let Some(anchor) = self.last_usage_token_anchor() {
                        self.state.token_anchor = Some(anchor);
                    }

                    self.handle_event(AgentEvent::InferenceComplete).await?;
                    Ok(())
                }
                Err(e) => {
                    // 路由推理失败，回退到默认 provider
                    warn!("路由推理失败: {}，回退到默认 provider", e);
                    self.step_infer_with_provider().await
                }
            }
        } else {
            // 使用默认 provider 推理
            self.step_infer_with_provider().await
        }
    }

    /// 解析缓存命中率观测应使用的 provider（B2，2026-11-20 GUI 会话）。
    ///
    /// 路由分支实际调用的是 router 选出的 provider，`self.provider` 只是启动期
    /// 默认 provider。两者协议不同时（如默认 OpenAI、路由到 Anthropic），
    /// `billable_input_tokens` 分母、`is_anthropic`、`cache_ttl` 都会按错误协议
    /// 计算，命中率被系统性算错。优先级：
    ///   响应后实际 provider（运行时冷却/回退已写入 to_provider）
    ///   → 请求前 route() 预选 provider（用户显式选模型时 to_provider 为空）
    ///   → 默认 provider（兜底，直连分支本就正确）。
    pub(super) fn resolve_cache_observation_provider<'a>(
        &'a self,
        router: &'a ModelRouter,
        late_to_provider: Option<&str>,
        preselected_provider: Option<&str>,
    ) -> &'a dyn ModelProvider {
        late_to_provider
            .and_then(|name| router.get_provider(name))
            .or_else(|| preselected_provider.and_then(|name| router.get_provider(name)))
            .map(|arc| arc.as_ref())
            .unwrap_or(self.provider.as_ref())
    }

    /// 记录本次请求的**线上前缀**哈希并归因（两条推理分支共用）。
    ///
    /// 传 `request.messages`（投影后的真实请求体）而非 `self.messages`：
    /// provider 发送层会移除 Tier3 动态系统消息，`CacheTracker` 内部按
    /// `prefix_hashes_for_cache_visible` 同样跳过它，否则每轮都会在动态
    /// 后缀处误报 divergence。
    fn track_prompt_cache_prefix(
        &mut self,
        messages: &[ChatMessage],
        tools: Option<&[ToolDefinition]>,
    ) {
        let Some(violation) = self
            .cache_tracker
            .record_request_with_tools(messages, tools)
        else {
            return;
        };
        let invalidations = crate::prompt_cache::cache_invalidation_since(
            chrono::Utc::now() - chrono::Duration::minutes(5),
        );
        let attribution =
            crate::cache_tracker::attribute_violation(&violation.reason, &invalidations);
        // 用 info 而非 debug：压缩/rewind 走「前缀变短」分支不会进入这里；
        // 能走到这里说明会话中途有非预期历史改写 —— 这是一次整段前缀失效。
        info!("CacheTracker: {}", attribution);
    }

    /// 发送一次「模型/提供商回退」用户提示。
    ///
    /// v1.0.536（用户明确要求）：**每次实际发生的替换都要提示，不许静默兜底**。
    /// 此前按提示文本去重（主模型不可用时每轮迭代算出同一条提示，只发一次），
    /// 首条之后的迭代全部静默——用户看到第一条后就以为一直在用选定模型，
    /// 实际每轮都被替换。现在每次被替换的推理都会提示；提示不再出现本身就是
    /// 「没有再被替换」的信号。
    async fn notify_route_fallback(
        &mut self,
        route_info: &sinocode_models::router::RouteInfo,
        user_input: &str,
    ) {
        let notice = Self::failover_user_notice(route_info, user_input);
        let _ = self
            .event_tx
            .send(AgentStreamEvent::Warning(format!("🔄 {}", notice)))
            .await;
    }

    /// 使用默认 provider 进行推理
    pub(super) async fn step_infer_with_provider(&mut self) -> CoreResult<()> {
        // 清洗历史中的空链接伪语法（幂等，防御性调用，正常路径已由 step_infer 清洗）
        self.clean_history_empty_link_refs();

        // 构建推理请求
        //
        // v1.0.588（2026-11-19 12:35 GUI 会话实证）：直连分支拿到的是**保存值**
        // （`default_model`，形如 `magpie/raccoon/sn-qwen4-max-p`），从来没经过
        // `route()`。router 分支由 `find_provider_for_model` 第零轮剥掉自己的
        // provider 前缀，直连分支此前却把带前缀的原值直接发给 API，网关期望裸名
        // `raccoon/sn-qwen4-max-p` → HTTP 400「模型不存在」→ 触发无意义的模型切换
        // （实测事件：`模型已切换 raccoon/… → magpie/raccoon/…` 紧接「所选模型不可用」）。
        // 与 `chat_stream_for_model` 的入口解析同口径：有 router 时先剥前缀，
        // 且 notify / 账本一律用剥后的真名，避免 UI 显示带前缀的坏值。
        let configured_model = self.model_name().to_string();
        let model = self
            .router
            .as_ref()
            .map(|r| r.effective_wire_model(&configured_model))
            .unwrap_or(configured_model);
        // v1.0.325：任务执行中途模型发生变化时，明确告知用户 from→to + 当前时间
        self.notify_model_switch(&model).await;
        self.last_inference_model = Some(model.clone());
        // P4：context_edit 投影（直连分支，语义与上方路由分支一致）
        let mut request = ChatRequest::new(model, self.request_messages());
        // 缓存路由键与路由分支同口径：本分支（无 router / 无可用路由时的直连）
        // 此前漏设，OpenAI `prompt_cache_key` / Anthropic `metadata.user_id` 缺省，
        // 同一会话的请求可能散列到不同缓存区。
        request = request.with_prompt_cache_key(self.prompt_cache_key());

        // 如果有可用工具且模型支持工具调用，则附加工具定义
        // 使用锁定的工具快照以保持 prompt cache 命中率
        let tools_snapshot = self.tool_definitions().await;
        // C2：先捕获工具 schema 切片供缓存指纹对比（with_tools 会消费所有权）
        let tools_for_tracker: Option<&[ToolDefinition]> = if tools_snapshot.is_empty() {
            None
        } else {
            Some(&tools_snapshot)
        };
        if !tools_snapshot.is_empty() && self.provider.supports_tools() {
            // clone：tools_snapshot 仍被 tools_for_tracker（缓存指纹对比）借用，
            // with_tools 按值消费，故克隆一份交给请求（工具列表更新频率低，开销可忽略）
            request = request.with_tools(tools_snapshot.clone());
            // 连续空转时强制工具调用（能力按直连 provider 判定）
            let choice = self.tool_choice_for_request(self.provider.supports_forced_tool_choice());
            request = request.with_tool_choice(choice);
        }

        // 记录线上前缀哈希以检测 cache 违背。
        // C2：同时记录工具 schema 指纹（消息前缀哈希不含工具，两者互补，
        // 对齐 Reasonix `CaptureShape` 对 system/tools/messages 的分部哈希诊断）。
        self.track_prompt_cache_prefix(&request.messages, tools_for_tracker);

        // 设置最大输出 Token
        request = request.with_max_tokens(self.effective_request_max_tokens());

        // 编码任务使用低 temperature，确保确定性输出
        request = request.with_temperature(0.2);
        if let Some(effort) = self.effective_reasoning_effort() {
            request = request.with_reasoning_effort(effort);
        }

        // 如果启用了扩展思考且提供商/模型支持，附加思考配置。
        // 直连分支用的就是 self.provider，故能力口径也取它。
        if let Some(thinking) =
            self.effective_thinking_config(self.provider.supports_extended_thinking())
        {
            request = request.with_extended_thinking(thinking);
        }

        // 尝试流式推理（使用配置的超时时间）
        //
        // v1.0.463：该上限不得短于「纯思考超时」（thinking_only_timeout_secs，默认
        // 180s），否则长思考流会在纯思考判据生效前被外层上限掐断（详见 step_infer
        // router 分支同名注释）。取两者较大值。
        let inference_timeout = std::time::Duration::from_secs(
            self.config
                .inference_timeout_secs
                .max(self.config.thinking_only_timeout_secs),
        );

        // P0-1：请求发送前触发 PrepareRequest 钩子（Gate 模式）。
        // 拒绝 → HookGateDenied（上层按策略性控制流干净终止，不重试/不报红错）；
        // 放行 → 应用请求改写（model/temperature/max_tokens/system）与本轮动态上下文注入。
        request = match self.prepare_request_decision().await {
            PrepareRequestDecision::Denied(reason) => {
                warn!("PrepareRequest 钩子拦截本轮推理: {}", reason);
                return Err(CoreError::HookGateDenied(reason));
            }
            PrepareRequestDecision::Proceed {
                modified_request,
                additional_context,
            } => self.apply_prepare_request_proceed(request, modified_request, additional_context),
        };

        // M6 加固：推理入口支持取消
        //
        // 此前直接 `tokio::time::timeout(timeout, try_stream_inference(...)).await`，
        // 即使用户已取消，仍需等待 timeout 到期或 stream 返回才能退出。
        // 改造为 `select! { biased; 取消优先; timeout(...)=... }`：
        // - 取消信号到达时立即返回 Err，不走下面的"超时重试"路径
        //   （取消是用户主动行为，不应递增 consecutive_timeouts）
        // - timeout 到期或 try_stream_inference 完成时走原逻辑
        //
        // 注意：必须先 clone cancellation_token，否则 select! 中同时
        // 不可变借用 self.cancellation_token 和可变借用 self（try_stream_inference）
        // 会触发 E0502 借用冲突。CancellationToken 内部 Arc，clone 共享同一取消状态。
        let cancel_token = self.cancellation_token.clone();
        let response_result = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                info!("推理被用户取消（step_infer_with_provider 入口）");
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Error("推理已被用户取消".to_string()))
                    .await;
                return Err(CoreError::Internal("推理已被用户取消".to_string()));
            }
            r = tokio::time::timeout(
                inference_timeout,
                self.try_stream_inference(request.clone()),
            ) => r,
        };

        let response_result = match response_result {
            Ok(result) => result,
            Err(_) => {
                // 推理超时，递增连续超时计数
                self.state.consecutive_timeouts += 1;

                if self.state.consecutive_timeouts >= 3 {
                    // 连续3次超时，终止循环
                    let err_msg = "连续多次推理超时".to_string();
                    error!("{}", err_msg);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(err_msg.clone()))
                        .await;
                    self.state = AgentLoopState {
                        state: AgentState::Error,
                        iteration: self.state.iteration,
                        previous_state: Some(self.state.state),
                        error_message: Some(err_msg.clone()),
                        waiting_for_user: false,
                        consecutive_compactions: self.state.consecutive_compactions,
                        recent_tool_signatures: self.state.recent_tool_signatures.clone(),
                        loop_detection_threshold: self.state.loop_detection_threshold,
                        failed_approaches: self.state.failed_approaches.clone(),
                        loop_detection_count: self.state.loop_detection_count,
                        // Bug H4 修复：状态转换不应重置 consecutive_tool_failures，
                        // 否则 E2 阈值检查可被绕过（重试推理后计数归零）
                        consecutive_tool_failures: self.state.consecutive_tool_failures,
                        consecutive_failed_key: self.state.consecutive_failed_key.clone(),
                        consecutive_failed_count: self.state.consecutive_failed_count,
                        identical_failure: self.state.identical_failure.clone(),
                        consecutive_timeouts: self.state.consecutive_timeouts,
                        max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
                        invalid_output_continuation_count: self
                            .state
                            .invalid_output_continuation_count,
                        circuit_breaker: std::mem::take(&mut self.state.circuit_breaker),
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
                        completed_boundary_request_counts: self
                            .state
                            .completed_boundary_request_counts
                            .clone(),
                        pending_boundary: self.state.pending_boundary,
                        last_todos_json: self.state.last_todos_json.clone(),
                        plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
                        compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
                        compaction_no_reduction: self.state.compaction_no_reduction,
                        token_anchor: self.state.token_anchor.clone(),
                    };
                    return Err(CoreError::ModelError(err_msg));
                }

                // 超时但未达上限，将超时信息回传模型继续循环
                let timeout_msg = format!(
                    "推理超时（{}分钟），这是第 {} 次超时。请尝试简化请求或分解任务为更小的步骤。",
                    inference_timeout.as_secs() / 60,
                    self.state.consecutive_timeouts,
                );
                warn!("{}", timeout_msg);

                // 发 `Warning` 而不是 `Error`：本次超时**不终止**本轮（下面会回到
                // BuildingPrompt 继续推理）。GUI 把 `error` 当终态处理，会把停止
                // 按钮藏掉并写死 `interruptReason`，让用户对着仍在运行的后端无
                // 法中止——只有真正结束任务的分支才允许发 `Error`。
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(timeout_msg.clone()))
                    .await;

                // 添加超时提示消息，让模型有机会调整策略
                self.messages.push(ChatMessage::assistant(
                    "推理超时，请简化请求或分解为更小的步骤。",
                ));
                self.messages.push(ChatMessage::user_injected(
                    "上次推理超时，请继续尝试，但简化你的方法。",
                ));

                // 推进到 BuildingPrompt 状态继续循环
                self.state = AgentLoopState {
                    state: AgentState::BuildingPrompt,
                    iteration: self.state.iteration,
                    previous_state: Some(AgentState::Inferring),
                    error_message: None,
                    waiting_for_user: false,
                    consecutive_compactions: self.state.consecutive_compactions,
                    recent_tool_signatures: self.state.recent_tool_signatures.clone(),
                    loop_detection_threshold: self.state.loop_detection_threshold,
                    failed_approaches: self.state.failed_approaches.clone(),
                    loop_detection_count: self.state.loop_detection_count,
                    // Bug H4 修复：状态转换不应重置 consecutive_tool_failures
                    consecutive_tool_failures: self.state.consecutive_tool_failures,
                    consecutive_failed_key: self.state.consecutive_failed_key.clone(),
                    consecutive_failed_count: self.state.consecutive_failed_count,
                    identical_failure: self.state.identical_failure.clone(),
                    consecutive_timeouts: self.state.consecutive_timeouts,
                    max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
                    invalid_output_continuation_count: self.state.invalid_output_continuation_count,
                    circuit_breaker: std::mem::take(&mut self.state.circuit_breaker),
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
                    completed_boundary_request_counts: self
                        .state
                        .completed_boundary_request_counts
                        .clone(),
                    pending_boundary: self.state.pending_boundary,
                    last_todos_json: self.state.last_todos_json.clone(),
                    plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
                    compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
                    compaction_no_reduction: self.state.compaction_no_reduction,
                    token_anchor: self.state.token_anchor.clone(),
                };
                return Ok(());
            }
        };

        match response_result {
            Ok((content, mut tool_calls, usage, rule_trigger, finish_reason)) => {
                // TTSR: 如果规则触发，注入提醒并回到 BuildingPrompt 重试
                if let Some(trigger) = rule_trigger {
                    info!("流式规则 '{}' 触发，注入提醒后重试推理", trigger.rule_name);
                    self.context
                        .builder_mut()
                        .add_rules(trigger.reminder.clone())
                        .map_err(|e| CoreError::Internal(format!("注入流式规则失败: {}", e)))?;
                    // 回到 BuildingPrompt 状态，主循环将重新推理
                    self.state = AgentLoopState {
                        state: AgentState::BuildingPrompt,
                        iteration: self.state.iteration,
                        previous_state: Some(AgentState::Inferring),
                        error_message: None,
                        waiting_for_user: false,
                        consecutive_compactions: self.state.consecutive_compactions,
                        recent_tool_signatures: self.state.recent_tool_signatures.clone(),
                        loop_detection_threshold: self.state.loop_detection_threshold,
                        failed_approaches: self.state.failed_approaches.clone(),
                        loop_detection_count: self.state.loop_detection_count,
                        // Bug H4 修复：状态转换不应重置 consecutive_tool_failures，
                        // 否则 E2 阈值检查可被绕过（重试推理后计数归零）
                        consecutive_tool_failures: self.state.consecutive_tool_failures,
                        consecutive_failed_key: self.state.consecutive_failed_key.clone(),
                        consecutive_failed_count: self.state.consecutive_failed_count,
                        identical_failure: self.state.identical_failure.clone(),
                        consecutive_timeouts: self.state.consecutive_timeouts,
                        max_iterations_nudge_injected: self.state.max_iterations_nudge_injected,
                        invalid_output_continuation_count: self
                            .state
                            .invalid_output_continuation_count,
                        circuit_breaker: std::mem::take(&mut self.state.circuit_breaker),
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
                        completed_boundary_request_counts: self
                            .state
                            .completed_boundary_request_counts
                            .clone(),
                        pending_boundary: self.state.pending_boundary,
                        last_todos_json: self.state.last_todos_json.clone(),
                        plan_boundary_compaction_count: self.state.plan_boundary_compaction_count,
                        compaction_tolerance_remaining: self.state.compaction_tolerance_remaining,
                        compaction_no_reduction: self.state.compaction_no_reduction,
                        token_anchor: self.state.token_anchor.clone(),
                    };
                    return Ok(());
                }

                // 推理成功，重置连续超时计数
                self.state.consecutive_timeouts = 0;
                // 推理成功，重置上下文超限重试计数
                self.state.context_limit_retries = 0;

                // 截断自动续写 + Provider 守门检测
                let content = if Self::is_truncated_finish_reason(&finish_reason)
                    && tool_calls.is_empty()
                    && self.state.consecutive_timeouts < 3
                {
                    self.auto_continue_output(content).await?
                } else {
                    // 检测守门停止并提示用户
                    if let Some(notice) = Self::provider_guardrail_notice(
                        &finish_reason,
                        content.is_empty(),
                        self.last_inference_had_thinking,
                    ) {
                        // R5-BUG-008: Warning 通道满时降级为 warn! 日志
                        // 空响应告警由内部重试机制处理，无需展示给用户
                        if !notice.contains("空响应")
                            && self
                                .event_tx
                                .try_send(AgentStreamEvent::Warning(notice.clone()))
                                .is_err()
                        {
                            warn!(
                                "Provider guardrail notice（事件通道满，降级为日志）: {}",
                                notice
                            );
                        }
                    }
                    content
                };

                // 清洗模型退化输出的空链接引用伪语法与 U+FFFC（见 strip_empty_link_refs 注释），
                // 仅清洗写入会话历史的消息正文，保留原始 content 供 Goal Gate 判定。
                // v1.0.478：一并剥掉「工具调用的文本化渲染」残留。
                let history_content =
                    Self::strip_degenerate_tool_call_text(&Self::strip_empty_link_refs(&content));

                // 将助手响应添加到对话历史
                let mut assistant_msg = if tool_calls.is_empty() {
                    ChatMessage::assistant(&history_content)
                } else {
                    // 清洗工具调用参数：防止截断的无效 JSON 写入会话历史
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
                // 直连分支此前只把思考发成事件、没有随助手消息落盘：流式回退/非流式
                // 轮次的推理在历史里丢失，下一轮既看不到自己的方案，纯思考停滞检测
                // 也因拿不到 reasoning_content 而失效。与路由分支同口径补齐。
                let reasoning = self.last_inference_reasoning.take();
                let reasoning_signature = self.last_inference_reasoning_signature.take();
                if let Some(reasoning) = reasoning {
                    if !reasoning.trim().is_empty() {
                        assistant_msg.reasoning_content = Some(reasoning);
                        assistant_msg.thinking_signature = reasoning_signature;
                    }
                }
                // P1-2：估算必须在助手消息入历史**之前**取（同路由分支）。
                #[cfg(not(test))]
                let calibration_estimate = self.context.estimate_tokens_for(&self.messages);
                self.messages.push(assistant_msg);

                // 从模型本次输出中刷新任务步骤计划（任务进度条数据源）
                self.sync_task_steps(&content).await;
                // 保存推理结果，供决策步骤使用
                self.last_inference_content = Some(content);
                self.last_inference_tool_calls = Some(tool_calls);
                // P1-2：用真实 usage 校准 token 估算（tokPerChar 自适应）
                // 测试构建下跳过：防止 mock usage 污染全局校准因子
                #[cfg(not(test))]
                if let Some(ref u) = usage {
                    // A2：真实缓存命中率观测（同上方路由分支：分母用协议感知口径）
                    let provider_type = self.provider.provider_type();
                    let is_anthropic =
                        provider_type == sinocode_models::provider::ProviderType::Anthropic;
                    let cache_ttl =
                        crate::cache_tracker::cache_ttl_for_provider(self.provider.as_ref());
                    if let Some(sample) = crate::token_counter::calibration_sample(
                        calibration_estimate,
                        u,
                        &provider_type,
                    ) {
                        crate::token_counter::observe_actual_tokens(
                            sample.estimated,
                            sample.actual,
                        );
                    }
                    crate::cache_tracker::observe_cache_usage(
                        self.session_id.as_deref().unwrap_or("main"),
                        u.cache_read_input_tokens as u64,
                        u.billable_input_tokens(self.provider.provider_type()),
                        u.cache_creation_input_tokens as u64,
                        is_anthropic,
                        cache_ttl,
                    );
                }
                self.last_inference_usage = usage;
                self.last_finish_reason = finish_reason;
                // v1.0.414：以本轮真实 API usage 建立上下文 token 锚点
                if let Some(anchor) = self.last_usage_token_anchor() {
                    self.state.token_anchor = Some(anchor);
                }

                // 推理完成，推进到决策状态
                self.handle_event(AgentEvent::InferenceComplete).await?;
                Ok(())
            }
            Err(e) => {
                // 检测上下文超限错误，自动压缩后重试
                let err_str = e.to_string();
                if Self::is_context_limit_error(&err_str)
                    && self.state.context_limit_retries < MAX_CONTEXT_LIMIT_RETRIES
                {
                    self.state.context_limit_retries += 1;

                    // 解析错误消息获取精确 token 数
                    // 从 OpenAI "maximum context length is N tokens... resulted in M tokens"
                    // 格式中提取实际 token 数和限制数，发送诊断事件给前端
                    if let Some(info) = crate::oversized_compaction::parse_oversized_error(&err_str)
                    {
                        crate::oversized_compaction::log_oversized_diagnostic(&info);
                        let diag = crate::oversized_compaction::diagnostic_message(&info);
                        // R5-BUG-008: Warning 事件包含重要诊断信息，通道满时降级为 warn! 日志
                        if self
                            .event_tx
                            .try_send(AgentStreamEvent::Warning(diag.clone()))
                            .is_err()
                        {
                            warn!("上下文超限诊断（事件通道满，降级为日志）: {}", diag);
                        }
                    }

                    warn!(
                        "上下文超限错误，触发自动压缩重试 ({}/{})",
                        self.state.context_limit_retries, MAX_CONTEXT_LIMIT_RETRIES
                    );
                    // 推进到压缩状态，压缩完成后会回到 BuildingPrompt 重新推理
                    self.handle_event(AgentEvent::CompactionNeeded).await?;
                    return Ok(());
                }
                // v1.0.457：用 `message_without_kind` 剥掉内层已有的分类前缀，
                // 避免「模型调用错误: 模型推理失败: 模型调用错误: …」同一前缀叠两次。
                let err_msg = format!("模型推理失败: {}", e.message_without_kind());
                error!("{}", err_msg);
                self.handle_event(AgentEvent::ErrorOccurred(err_msg.clone()))
                    .await?;
                Err(CoreError::ModelError(err_msg))
            }
        }
    }

    /// 过滤截断响应中的无效工具调用
    ///
    /// 当 `finish_reason = max_tokens`（或 `length`）时，模型响应被截断，
    /// 可能产生输入为 null/空字符串的损坏工具调用。执行这些调用会失败。
    /// 此函数丢弃这些无效调用，保留有效调用。
    ///
    /// 返回被丢弃的数量。
    pub(super) fn filter_truncated_tool_calls(
        tool_calls: &mut Vec<ToolCall>,
        finish_reason: &Option<String>,
    ) -> usize {
        // v1.0.457：改用 models 层的**共享**截断原因集合（此前这里是一份独立的
        // matches! 列表，漏了 `stream_idle_timeout` 等哨兵，导致「真空闲超时被打断的
        // 残缺工具调用」不被清洗，照常执行并报错）。单一事实来源 = 不再各自漂移。
        let is_truncated =
            sinocode_models::overflow_detect::is_output_truncated_stop(finish_reason.as_deref());
        if !is_truncated || tool_calls.is_empty() {
            return 0;
        }
        let original_len = tool_calls.len();
        tool_calls.retain(|tc| {
            let args = tc.function.arguments.trim();
            !args.is_empty() && args != "null" && args != "{}"
        });
        let dropped = original_len - tool_calls.len();
        if dropped > 0 {
            warn!(
                "finish_reason=max_tokens，丢弃 {} 个无效工具调用（空/null 参数）",
                dropped
            );
        }
        dropped
    }
}
