// =============================================================================
// SinoCode Core - Agent Loop: 工具执行
// =============================================================================

use super::*;

impl AgentLoop {
    // =========================================================================
    // 辅助方法
    // =========================================================================

    /// 自动续写被截断的输出
    ///
    /// 当模型输出因 max_tokens/length/incomplete/trunc 被截断时，
    /// 追加一条 "继续" 消息让模型补全剩余内容。
    /// 最多续写 3 次，避免无限循环。
    pub(super) async fn auto_continue_output(
        &mut self,
        initial_content: String,
    ) -> CoreResult<String> {
        let mut content = initial_content;
        let max_continues = 3;

        // R7-BUG-011 修复：记录循环开始前的 messages 长度作为回滚点。
        // 每次循环 push 两条临时消息（assistant + user continue），推理后立即 pop。
        // 若 future 被外部 cancel（drop），临时消息可能残留——但在函数返回前
        // 用 finally 语义截断回 original_len，保证不会污染历史。
        // 注意：cancel 时 future 被 drop，控制流不会回到本函数，因此无法完全
        // 保证清理。但 auto_continue_output 的调用方 run() 在 cancel 时会结束
        // 整个会话，messages 残留不影响新会话（session 切换会重建 messages）。
        let original_len = self.messages.len();

        for _ in 0..max_continues {
            info!("输出被截断（finish_reason 为截断类），自动续写...");

            // 追加 assistant 消息（当前已截断的内容）+ user 续写请求
            // 明确指示不要重复已输出内容
            // 续写前清洗空链接伪语法，避免模型在续写时继续模仿复读轨迹
            self.messages
                .push(ChatMessage::assistant(Self::strip_empty_link_refs(
                    &content,
                )));
            self.messages.push(ChatMessage::user_injected(
                "[系统提示：你的上一次响应在完成前被截断。请从中断处继续输出，不要重复已输出的内容。]"
            ));

            // 构建续写请求（clone messages，避免后续借用冲突）
            // P4：context_edit 投影——续写请求与主推理同一投影语义（含空转推理瘦身）
            let model = self.model_name().to_string();
            let messages_snapshot = self.request_messages();
            let mut request = ChatRequest::new(model, messages_snapshot);
            // 续写请求同样是「同会话的下一段前缀」，必须携带会话稳定缓存路由键
            // （否则截断续写这一跳落在另一个缓存区，白付一次整段 prefill）。
            request = request.with_prompt_cache_key(self.prompt_cache_key());
            // 使用锁定的工具快照以保持 prompt cache 命中率
            let tools_snapshot = self.tool_definitions().await;
            if !tools_snapshot.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(tools_snapshot);
                let choice =
                    self.tool_choice_for_request(self.provider.supports_forced_tool_choice());
                request = request.with_tool_choice(choice);
            }
            request = request.with_max_tokens(self.effective_request_max_tokens());
            request = request.with_temperature(0.2);
            if let Some(effort) = self.effective_reasoning_effort() {
                request = request.with_reasoning_effort(effort);
            }

            // 推理（带超时）
            let inference_timeout =
                std::time::Duration::from_secs(self.config.inference_timeout_secs);
            let result =
                tokio::time::timeout(inference_timeout, self.try_stream_inference(request)).await;

            // 推理结束，立即移除临时消息（无论成功/失败/超时）
            // R7-BUG-011: 确保所有路径都 pop，避免污染 self.messages
            self.messages.pop(); // user continue
            self.messages.pop(); // assistant

            match result {
                Ok(Ok((continuation, _tool_calls, _usage, _trigger, finish_reason))) => {
                    content.push_str(&continuation);
                    // 如果续写后仍然截断，继续循环（下一次会重新 push）；否则退出
                    if !Self::is_truncated_finish_reason(&finish_reason) {
                        break;
                    }
                }
                _ => {
                    warn!("自动续写失败，返回已截断的内容");
                    break;
                }
            }
        }

        // 安全网：确保 messages 长度不超过 original_len（防止任何残留路径污染）
        while self.messages.len() > original_len {
            self.messages.pop();
        }

        Ok(content)
    }

    /// 判断正文是否以「延续性标点」结尾——冒号/逗号/顿号后面必然还有内容。
    ///
    /// v1.0.473 新增：z-ai 系网关的流从不发送 finish_reason，截断与正常结束
    /// 都表现为 None，无法用协议字段判别；只能改用内容形态判据。
    /// 正常完成的最终回复不会以这些标点收尾，命中即说明模型刚要往下写
    /// （典型形态：「现在并行派发 4 个子代理，互不重叠：」）就被掐断了。
    ///
    /// 采纳的标点严格限定为强延续性字符（中英文冒号/逗号/顿号），
    /// 有意不含句号、问号、感叹号、分号等收尾或半收尾标点，控制误判率。
    pub(super) fn content_ends_mid_sentence(content: &str) -> bool {
        matches!(
            content.trim_end().chars().next_back(),
            Some('：' | ':' | '，' | ',' | '、')
        )
    }

    /// 判断 finish_reason 是否表示响应被截断
    ///
    /// 以下 finish_reason 表示输出未完成，需要续写：
    /// - `length`：达到 max_tokens 限制
    /// - `max_tokens`：OpenAI 风格的 max_tokens 截断
    /// - `max_output_tokens`：Anthropic 风格的截断
    /// - `incomplete`：部分 provider 使用的截断标志
    /// - `trunc`：部分 provider 使用的截断标志
    /// - `stream_interrupted`：流以错误/idle 超时中断且未收到 finish_reason（本地标记）
    pub(super) fn is_truncated_finish_reason(finish_reason: &Option<String>) -> bool {
        // v1.0.457：主体判定下沉到 models 层的共享集合（`TRUNCATED_FINISH_REASONS`），
        // 这里只保留本纬度的额外取值。此前三份列表各自维护，`stream_idle_timeout`
        // 只在一处出现，于是「半截文本被当终稿」这条路径长期无人拦截。
        match finish_reason.as_deref() {
            Some(r) => {
                sinocode_models::overflow_detect::is_output_truncated_stop(Some(r))
                    || matches!(r, "incomplete" | "trunc")
            }
            None => false,
        }
    }

    /// 检测 Provider 守门停止并返回用户友好提示
    ///
    /// 当模型因安全策略/内容过滤/拒绝等原因停止时，返回用户友好提示。
    /// 返回 Some(notice) 表示检测到守门停止，None 表示正常停止。
    pub(super) fn provider_guardrail_notice(
        finish_reason: &Option<String>,
        visible_text_empty: bool,
        had_reasoning: bool,
    ) -> Option<String> {
        let reason = finish_reason.as_deref()?;
        let lower = reason.to_lowercase();

        // 守门类停止原因
        let is_guardrail = lower.contains("refusal")
            || lower.contains("content_filter")
            || lower.contains("content filter")
            || lower.contains("safety")
            || lower.contains("guardrail")
            || lower.contains("policy_violation")
            || lower.contains("policy violation")
            || lower.contains("blocked")
            || lower.contains("filtered");

        if is_guardrail {
            return Some(format!(
                "⚠️ 模型因安全策略停止响应（stop_reason: {}）。\
                 这通常意味着模型拒绝了当前请求。建议：\n\
                 1. 改写请求，避免敏感内容\n\
                 2. 检查是否触发了内容过滤规则\n\
                 3. 尝试换一个模型或 provider",
                reason
            ));
        }

        // 非守门但可见文本为空（可能是静默拒绝）
        if visible_text_empty && !had_reasoning {
            return Some(
                "⚠️ 模型返回了空响应（无文本内容、无工具调用）。\
                 可能原因：\n\
                 1. 模型无法理解请求\n\
                 2. 触发了 provider 的隐式过滤\n\
                 3. 上下文过长导致模型无响应\n\
                 建议：简化请求或清理上下文后重试"
                    .to_string(),
            );
        }

        None
    }

    /// 发送状态变更事件
    pub(super) fn emit_state_change(&self, new_state: AgentState) {
        if let Some(prev) = self.state.previous_state {
            let _ = self.event_tx.try_send(AgentStreamEvent::StateChanged {
                from: prev,
                to: new_state,
            });
        }
        // A1 任务图接线（缺口 1）：把 Agent 阶段推进同步落到任务图。
        //
        // 此前只有 `Created`（初始 Running）与 `Outcome`（终态）两个事件，
        // 任务图面板上主任务全程停在 `running(in-progress)`，看不到
        // 「推理中 / 执行工具中 / 压缩上下文」这些真实阶段。
        // 这里借状态机既有的唯一阶段入口补一条 `StateChanged`：
        //   - 只映射可执行的四个阶段（BuildingPrompt/Inferring/Deciding/Executing
        //     /Responding/Compacting 一律 `Running{phase}`），不改状态种类，
        //     因此不会与依赖/阻塞推导产生歧义；
        //   - `Idle`/`Error` 不发：它们不代表任务推进，终态由外层 `Outcome` 收口；
        //   - 同一 phase 不重复发：主循环每轮都会经过同样的阶段序列，
        //     不去重会让长任务产生大量仅 phase 相同的事件行（每行一次 fsync）。
        if let (Some(sink), Some(task_id)) = (
            self.task_event_sink.as_ref(),
            self.current_task_id.as_deref(),
        ) {
            if let Some(phase) = Self::task_phase_of(new_state) {
                let changed = self
                    .last_emitted_task_phase
                    .lock()
                    .map(|mut last| {
                        if last.as_deref() == Some(phase) {
                            false
                        } else {
                            *last = Some(phase.to_string());
                            true
                        }
                    })
                    .unwrap_or(true);
                if changed {
                    let _ = sink.emit_event(
                        task_id,
                        &crate::task::TaskEvent::StateChanged {
                            state: crate::task::state::TaskState::Running {
                                phase: phase.to_string(),
                            },
                            phase: Some(phase.to_string()),
                        },
                    );
                }
            }
        }
    }

    /// 把 Agent 阶段映射为任务图里展示的阶段名（缺口 1）。
    ///
    /// 只映射「任务在推进」的阶段；`Idle`/`Error` 返回 `None`——它们不代表
    /// 任务进度，终态由外层 `Outcome` 统一收口，这里若也发会与终态抢写。
    fn task_phase_of(state: AgentState) -> Option<&'static str> {
        match state {
            AgentState::BuildingPrompt => Some("building-prompt"),
            AgentState::Inferring => Some("inferring"),
            AgentState::Deciding => Some("deciding"),
            AgentState::Executing => Some("executing"),
            AgentState::Responding => Some("responding"),
            AgentState::WaitingApproval => Some("awaiting-approval"),
            AgentState::Compacting => Some("compacting"),
            AgentState::Idle | AgentState::Error => None,
        }
    }

    /// 提取最终回复文本
    pub(super) fn extract_final_response(&self) -> String {
        // 从对话历史中查找最后一条 assistant 消息
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .map(|m| m.content.as_text())
            .unwrap_or_default()
    }

    /// 解析子代理使用的模型上下文窗口（token）。
    ///
    /// 优先级：设置项「上下文窗口」general.context_window（context_window_override）
    /// → 路由器内模型元数据 → provider 元数据。
    /// 子代理 token 预算取该值的 90%（见 `subagent::compute_subagent_token_budget`）。
    pub(super) fn resolve_subagent_context_window(&self, resolved_model: &str) -> usize {
        self.config
            .context_window_override
            .or_else(|| {
                self.router
                    .as_ref()
                    .map(|r| r.get_context_window(resolved_model))
            })
            .unwrap_or_else(|| self.provider.context_window())
    }

    /// 由单个子代理的完整输出生成「结论摘要」（v1.0.425 P6）。
    ///
    /// # 为什么不按头尾切
    /// 子代理输出有两个结构性特征，头尾切会丢掉最值钱的部分：
    /// 1. 中段往往是"已核查为非bug"的流水账（占字符最多、信息量最低）；
    /// 2. 结论条目（带 `文件:行` 证据）可能在开头、也可能散落全文。
    ///
    /// 故按信息密度筛选而非按位置切。
    ///
    /// # 筛选优先级
    /// 1. **证据行**：含 `文件.ext:行号` 形态的行——正是交付物合同要求的结论行；
    /// 2. **状态行**：含 严重度 / 已确认 / 存疑 / 无法确认 / 建议 / 风险 等标记；
    /// 3. **兜底**：证据行与状态行都没捞到时，取**结尾**（模型落定的结论区）。
    ///
    /// 兜底取结尾而非开头：无结构输出多是子代理把整段推理当最终答复的产物，
    /// 其开头多在反复自问自答、尚未落定（2026-10-15 会话实证，见实现处注释）。
    ///
    /// # 返回值
    /// `(摘要, 是否被省略)`。未省略时调用方应直出原文，不必追加取回索引。
    pub(super) fn build_subagent_digest(output: &str, max_chars: usize) -> (String, bool) {
        let total = output.chars().count();
        if total <= max_chars {
            return (output.to_string(), false);
        }

        let is_evidence_line = |l: &str| {
            // 形如 foo.dart:123 / src/a/b.rs:45-67 —— 冒号后是行号
            let mut found = false;
            for part in l.split_whitespace().chain(std::iter::once(l)) {
                let Some((_, tail)) = part.rsplit_once(':') else {
                    continue;
                };
                let tail = tail.trim_end_matches(|c: char| {
                    matches!(c, ',' | ';' | '。' | ')' | '】' | '：' | ':')
                });
                let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
                if !digits.is_empty() && part.contains('.') && !part.starts_with("http") {
                    found = true;
                    break;
                }
            }
            found
        };
        const STATUS_HINTS: &[&str] = &[
            "严重度",
            "已确认",
            "存疑",
            "无法确认",
            "建议",
            "风险",
            "未覆盖",
            "阻断",
            "需要主代理",
            "结论",
            "改动",
            "验证",
        ];
        let is_status_line = |l: &str| STATUS_HINTS.iter().any(|k| l.contains(k));

        // v1.0.464：**无结构输出**必须先判出来，否则上面两轮筛选会从段落式推理里
        // 捞出断章取义的句子，摘要读起来依然「反复自我矛盾」。
        //
        // 2026-10-15 会话实证：general-2 的 15 页结论就是整段推理散文，其中
        // 「逐行验证」「结论」等词在自问自答中反复出现，于是状态行筛选把
        // 「Hmm, let me reconsider…」「BUT — hold on…」这类思维行当成了结论行。
        // 判据用**行长分布**（结构化交付物必然是短行项目符号），不引入任何关键词，
        // 避免重蹈"含『验证』二字就算结论"的覆辙。
        const PROSE_LINE_MAX_CHARS: usize = 240;
        let prose_dominated = {
            let mut total_lines = 0usize;
            let mut prose_lines = 0usize;
            for line in output.lines() {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                total_lines += 1;
                if t.chars().count() > PROSE_LINE_MAX_CHARS {
                    prose_lines += 1;
                }
            }
            total_lines > 0 && prose_lines * 2 > total_lines
        };

        // 第一轮：只要证据行；第二轮：补状态行；仍不足则取结尾兜底
        let mut picked: Vec<&str> = Vec::new();
        let mut used = 0usize;
        if !prose_dominated {
            for line in output.lines() {
                let t = line.trim();
                if t.is_empty() || !is_evidence_line(t) {
                    continue;
                }
                let cost = t.chars().count() + 1;
                if used + cost > max_chars {
                    break;
                }
                picked.push(t);
                used += cost;
            }
            if picked.is_empty() {
                for line in output.lines() {
                    let t = line.trim();
                    if t.is_empty() || !is_status_line(t) {
                        continue;
                    }
                    let cost = t.chars().count() + 1;
                    if used + cost > max_chars {
                        break;
                    }
                    picked.push(t);
                    used += cost;
                }
            }
        }
        // 兜底：证据行、状态行都没捞到 —— 说明这是一段**无结构**的连续文本。
        //
        // v1.0.463（2026-10-15 会话实证修复）：旧实现取**开头**（理由是交付物
        // 合同要求「结论先行」）。但无结构输出恰恰是子代理违反合同、把整段推理
        // 过程当成最终答复的产物：开头在反复自问自答、尚未落定，读起来
        // 「反复自我矛盾」。该会话里 general-2 的 15 页结论即被摘要成这种开头，
        // 父代理看不到任何结论，只能逐页翻完 15 页原文（为此多花了 20 次
        // read_tool_result 调用）。模型真正的判断在**结尾**，故改为取结尾。
        //
        // 另一常见成因是「长单行」：整段无换行时上面每一行都超预算、被 `break`
        // 直接跳过（本次会话的 general-2 正是如此）—— 同样由结尾兜住。
        if picked.is_empty() {
            let mut tail_used = 0usize;
            for line in output.lines().rev() {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                let cost = t.chars().count() + 1;
                if tail_used + cost > max_chars {
                    break;
                }
                picked.push(t);
                tail_used += cost;
            }
            // 反向收集后还原为原文顺序，便于阅读
            picked.reverse();
        }

        if picked.is_empty() {
            // 极端情况（全为超长单行或空白）：直接取结尾字符窗口
            return (Self::tail_excerpt(output, max_chars), true);
        }
        (picked.join("\n"), true)
    }

    /// 取文本结尾的字符窗口作为摘要（`build_subagent_digest` 兜底用）。
    ///
    /// 尽量从一个「换行 / 句末标点」边界起头，避免摘要以半句话开头。
    pub(super) fn tail_excerpt(output: &str, max_chars: usize) -> String {
        let chars: Vec<char> = output.chars().collect();
        let total = chars.len();
        if total <= max_chars {
            return output.trim().to_string();
        }
        let mut start = total - max_chars;
        // 在窗口前段 160 字符内取**最早**的边界，尽量少丢内容
        let probe_end = (start + 160).min(total);
        for (offset, c) in chars[start..probe_end].iter().enumerate() {
            let i = start + offset;
            if (*c == '\n' || matches!(*c, '。' | '！' | '？' | '；')) && i + 1 < total {
                start = i + 1;
                break;
            }
        }
        chars[start..].iter().collect::<String>().trim().to_string()
    }

    /// 子代理任务的「交付物合同」片段，task 与 run_subagents_parallel
    /// 两条派发路径共用（v1.0.412 在并行路径引入，v1.0.413 抽取并复用到 task）。
    /// 作用：会话实证子代理触顶时易只交回探索过程流水账，
    /// 故在任务 prompt 末尾强制最终回复的结构——结论先行、逐条带证据与状态、
    /// 边确认边记录、未覆盖项显式列出。plan 类给可执行步骤清单格式。
    pub(super) fn subagent_handoff_contract(agent_type: &str) -> &'static str {
        if agent_type == "plan" {
            "\n\n【交付物合同（必须遵守）】最终回复只给可执行计划，禁止探索流水账，\
             按此结构：1) 步骤清单：`序号 | 改动点(文件:行/新建) | 做法 | 依赖/风险`；\
             2) 已确认的关键约束（带来源 文件:行）；3) 未决项与需主代理决策的问题。\
             边确认边记录，不要攒到最后一轮。"
        } else {
            "\n\n【交付物合同（必须遵守）】最终回复必须结论先行，禁止探索流水账，\
             按此结构：1) 结论清单，每条一行：`文件:行 | 问题/改动 | 证据(关键代码或命令输出) \
             | 严重度 | 状态(已确认/已修复/存疑/无法确认)`；2) 已做改动与验证结果（如有）；\
             3) 未覆盖、被阻断或需主代理跟进的事项（必须显式列出，不得隐瞒）。\
             边确认边记录，不要攒到最后一轮；中途触顶也能凭已记录的结论完整交接。"
        }
    }

    /// 执行 task 工具：启动子代理执行任务
    ///
    /// 拦截 task 工具调用，将任务委托给 SubagentManager 执行。
    /// 根据任务描述自动选择模型（简单任务用轻量模型，复杂任务用强力模型）。
    /// 如果未设置 SubagentManager，回退到普通工具执行。
    pub(super) async fn execute_task_tool(
        &mut self,
        args: &serde_json::Value,
    ) -> Result<sinocode_tools::types::ToolExecutionResult, sinocode_tools::error::ToolError> {
        use crate::subagent::{ModelSelectionStrategy, SubagentConfig, SubagentType};

        // v1.0.412：拦截类工具不经执行器，ToolCallFinished duration_ms 恒为 0，入口计时回填。
        let task_tool_started = std::time::Instant::now();

        // 如果没有设置子代理管理器，回退到普通工具执行
        let manager = match self.subagent_manager {
            Some(ref m) => m,
            None => {
                // 回退到普通工具执行（使用占位实现）
                return self.executor.execute("task", args).await;
            }
        };
        // 父会话缓存路由键透传给单个子代理：与父会话共享网关缓存区。
        manager.set_prompt_cache_key(self.prompt_cache_key());

        // 解析参数
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut prompt = args
            .get("prompt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let agent_type_str = args
            .get("agent_type")
            .and_then(|v| v.as_str())
            .unwrap_or("general");
        // 结构化输出契约（可选）：只接受 JSON Schema 对象，其它形态忽略，
        // 保证未声明时子代理行为与提示字节完全不变。
        let output_schema = args.get("output_schema").filter(|v| v.is_object()).cloned();

        // v1.0.413：与 run_subagents_parallel 一致，单任务子代理也追加交付物合同，
        // 防止触顶/长任务时只交回探索过程（调用方已自带合同时不重复追加）。
        if !prompt.is_empty() && !prompt.contains("交付物合同") {
            prompt.push_str(Self::subagent_handoff_contract(agent_type_str));
        }

        // 使用 Auto 模型选择策略，根据任务复杂度自动选模型。
        // 硬编码模型名（deepseek-v4-flash/claude-sonnet-4-20250514）可能不被用户
        // provider 支持（实测返回 400 "Unsupported model"），导致 task 工具一启动
        // 即失败。统一使用父代理当前模型，保证子代理可正常执行。
        // v1.0.362：父模型可能因 API key 失效/provider 冷却等不可用，
        // 需先通过 router 校验，不可用则回退到 provider 的 default_model
        let parent_model = self.model_name().to_string();
        let resolved_model = if let Some(router) = &self.router {
            if router.is_model_known(&parent_model) {
                parent_model
            } else {
                let fallback = router
                    .default_model()
                    .unwrap_or_else(|| self.provider.default_model().to_string());
                warn!(
                    "子代理(task): 父模型 '{}' 在 router 中不可用，回退到 '{}'",
                    parent_model, fallback
                );
                // 子代理换模型必须让用户看见，不能只在日志里静默调包
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "🔄 子代理无法继承父模型「{}」（路由器未配置该模型），已改用「{}」执行",
                        parent_model, fallback
                    )))
                    .await;
                fallback
            }
        } else {
            parent_model // 无 router 时保持原状
        };
        // v1.0.412：子代理预算 = 设置中上下文窗口的 90%。
        // 必须在 auto_model_selection 之前计算：其 complex_model 会 move 掉 resolved_model。
        let context_window = self.resolve_subagent_context_window(&resolved_model);
        let subagent_token_budget = crate::subagent::compute_subagent_token_budget(context_window);
        info!(
            "子代理(task): resolved_model={}, context_window={}, subagent_token_budget={}",
            resolved_model, context_window, subagent_token_budget
        );

        let auto_model_selection = ModelSelectionStrategy::Auto {
            simple_model: Some(resolved_model.clone()),
            medium_model: Some(resolved_model.clone()),
            complex_model: Some(resolved_model),
        };

        let config = match agent_type_str {
            "explore" => SubagentConfig {
                agent_type: SubagentType::Explore,
                name: "explore".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: crate::subagent::EXPLORE_MAX_ITERATIONS,
                max_tokens: subagent_token_budget,
                allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                model_selection: auto_model_selection.clone(),
                execution_mode: crate::subagent::SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                // Bug H3 修复：使用 child_token() 让父 agent 取消级联传播
                cancellation_token: self.child_cancellation_token(),
                parent_id: None,
                nesting_level: 0,
                output_schema: output_schema.clone(),
            },
            "plan" => SubagentConfig {
                agent_type: SubagentType::Plan,
                name: "plan".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: crate::subagent::PLAN_MAX_ITERATIONS,
                max_tokens: subagent_token_budget,
                allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                model_selection: auto_model_selection.clone(),
                execution_mode: crate::subagent::SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                // Bug H3 修复：使用 child_token() 让父 agent 取消级联传播
                cancellation_token: self.child_cancellation_token(),
                parent_id: None,
                nesting_level: 0,
                output_schema: output_schema.clone(),
            },
            _ => SubagentConfig {
                agent_type: SubagentType::General,
                name: "general".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::FullAccess,
                system_prompt_prefix: None,
                max_iterations: crate::subagent::GENERAL_MAX_ITERATIONS,
                max_tokens: subagent_token_budget,
                // Bug M4 修复：显式排除 "task" 工具，防止子代理再调用 task 形成无限递归。
                // 之前为 None（允许所有工具），若子代理调用 task 会再次进入 execute_task_tool，
                // 形成 A→task→B→task→C 的递归调用链，最终栈溢出。
                // 通用工具集仍覆盖读写、搜索、命令、git、web 等绝大多数场景。
                allowed_tools: Some(crate::subagent::general_subagent_toolset()),
                model_selection: auto_model_selection,
                execution_mode: crate::subagent::SubagentExecutionMode::default(),
                timeout_secs: 0,
                cost_cap: None,
                id: None,
                // Bug H3 修复：使用 child_token() 让父 agent 取消级联传播
                cancellation_token: self.child_cancellation_token(),
                parent_id: None,
                nesting_level: 0,
                output_schema: output_schema.clone(),
            },
        };

        info!(
            "通过 task 工具启动子代理 [type={}]: {}",
            agent_type_str, description
        );

        // 执行子代理（v1.0.325：传入父会话路由器，保证鉴权/模型解析一致）
        // v1.0.410：前后触发 SubagentStart/Stop 生命周期 hook（Observer）
        let task_subagent_name = config.name.clone();
        self.notify_lifecycle_hook(HookEvent::SubagentStart, Some(&task_subagent_name))
            .await;
        // v1.0.436 P0：单任务 `task` 此前完全没有运行期反馈（用户只有一张静态
        // 「运行中...」卡片）。复用同一套 SubagentStep/SubagentProgress 事件，
        // 让单代理与并行批次在 UI 上表现一致。
        // 注意：这里装的是**临时**回调（1/1 批次），执行完由下方清除，
        // 避免污染后续并行批次的计数口径。
        {
            use crate::subagent::{SubagentProgressCallback, SubagentStepCallback};
            let tx_step_task = self.event_tx.clone();
            let tx_task = self.event_tx.clone();
            let name_task = task_subagent_name.clone();
            let name_task_step = name_task.clone();
            manager.set_step_callback(Some(
                Arc::new(move |e: crate::subagent::SubagentStepEvent| {
                    let action = if e.target.is_empty() {
                        e.tool.clone()
                    } else {
                        format!("{} {}", e.tool, e.target)
                    };
                    let _ = tx_step_task.try_send(AgentStreamEvent::SubagentStep {
                        name: name_task_step.clone(),
                        completed: 0,
                        total: 1,
                        action,
                    });
                }) as SubagentStepCallback,
            ));
            manager.set_progress_callback(Some(Arc::new(
                move |e: crate::subagent::SubagentProgressEvent| {
                    // 只关心本次这个子代理的完成事件
                    if e.name != name_task {
                        return;
                    }
                    let detail = if e.success {
                        let head = e.result.output.trim().lines().next().unwrap_or("").trim();
                        if head.is_empty() {
                            format!("完成（{} 次迭代）", e.result.iterations)
                        } else {
                            format!(
                                "{}（{} 次迭代）",
                                head.chars().take(120).collect::<String>(),
                                e.result.iterations
                            )
                        }
                    } else {
                        let raw = e.result.error.as_deref().unwrap_or("").trim().to_string();
                        let reason = if raw.is_empty() {
                            e.result
                                .output
                                .trim()
                                .lines()
                                .next()
                                .unwrap_or("未知原因")
                                .to_string()
                        } else {
                            raw
                        };
                        format!(
                            "失败：{}",
                            reason
                                .replace(&e.result.id, "该子代理")
                                .chars()
                                .take(200)
                                .collect::<String>()
                        )
                    };
                    let _ = tx_task.try_send(AgentStreamEvent::SubagentProgress {
                        name: name_task.clone(),
                        completed: 1,
                        total: 1,
                        success: e.success,
                        detail,
                    });
                },
            ) as SubagentProgressCallback));
        }
        let task_outcome = match manager
            .execute_with_router(config, prompt.to_string(), self.router.clone())
            .await
        {
            Ok(result) => {
                // v1.0.392：子代理 token 回流父会话任务统计（此前完全丢失，
                // 子代理烧掉的全部 token 不计入"本轮对话"总结）
                self.state.total_input_tokens += result.input_tokens_used as u64;
                self.state.total_output_tokens += result.output_tokens_used as u64;
                info!(
                    "子代理 [{}] token 回流：输入 {} / 输出 {}",
                    result.name, result.input_tokens_used, result.output_tokens_used
                );
                if result.success {
                    // v1.0.464：单任务路径同样回交「实际落盘」账本（与并行批次一致）。
                    // 理由见 `SubagentResult::files_written`：子代理自述的「已修复」
                    // 与磁盘真相可能不一致（edit_file old_str 不匹配即静默失败），
                    // 父代理需要执行侧的事实，而不是转述。
                    let mut content = String::new();
                    if result.files_written.is_empty() && result.write_failures > 0 {
                        content.push_str(&format!(
                            "落盘: ⚠️ 未实际修改任何文件，但有 {} 次文件写操作失败。\
                             本子代理结论中的「已修复/已改动」**不可信**，必须亲自读文件核实并补做。\n\n",
                            result.write_failures
                        ));
                    } else if result.files_written.is_empty() {
                        content.push_str(
                            "落盘: 本次未通过工具修改任何文件（仅有报告/分析）。\
                             结论若声称「已修复/已改动」，一律视为未落盘，必须亲自核实。\n\n",
                        );
                    } else {
                        content.push_str(&format!(
                            "落盘: ✅ 已实际写入 {} 个文件（{}）{}\n\n",
                            result.files_written.len(),
                            result.files_written.join("、"),
                            if result.write_failures > 0 {
                                format!(
                                    "；另有 {} 次写操作失败，其结论中对应项可能未落地",
                                    result.write_failures
                                )
                            } else {
                                String::new()
                            }
                        ));
                    }
                    content.push_str(&result.output);
                    sinocode_tools::types::ToolExecutionResult::success("task", content)
                } else {
                    sinocode_tools::types::ToolExecutionResult::failure(
                        "task",
                        result.error.unwrap_or_else(|| "子代理执行失败".to_string()),
                    )
                }
            }
            Err(e) => sinocode_tools::types::ToolExecutionResult::failure(
                "task",
                format!("子代理执行错误: {}", e),
            ),
        };
        self.notify_lifecycle_hook(HookEvent::SubagentStop, Some(&task_subagent_name))
            .await;
        Ok(task_outcome.with_duration(task_tool_started.elapsed().as_millis() as u64))
    }

    /// v1.0.434：预检任务数需要几批（纯函数，便于守门测试）。
    ///
    /// 返回 `Ok(批数)` 表示放行（超额时由子代理层自动分批）；
    /// 返回 `Err(说明)` 表示必须拒绝——只有两种真理由：
    /// 1) 可用槽位为 0（并发全占满，派了也只会立刻撞"已达上限"）；
    /// 2) 需要批数 > [`AUTO_SPLIT_MAX_BATCHES`]（自动分批会串行太久，交回模型自己拆）。
    pub(super) fn plan_subagent_batches(
        task_count: usize,
        max_concurrent: usize,
        available_slots: usize,
    ) -> Result<usize, String> {
        if available_slots == 0 {
            return Err(format!(
                "当前无可用并发槽位（并发上限 {} 个，全部被在跑的子代理占用），无法发起 {} 个新子代理。\
                 上一批结果不会丢：可用 read_tool_result(call_id) 取回；等它们结束后再派发，\
                 或把新任务并入下一批一次性派发。",
                max_concurrent, task_count
            ));
        }
        let batches = task_count.div_ceil(available_slots);
        if batches > crate::subagent::AUTO_SPLIT_MAX_BATCHES {
            return Err(format!(
                "tasks 数组最多支持 {} 个（当前并发上限 {}、可用槽位 {}）。当前 {} 个需至少 {} 批，\
                 已超过自动分批上限 {} 批，请分批执行：每次最多派 {} 个，第一批跑完再派下一批。",
                available_slots * crate::subagent::AUTO_SPLIT_MAX_BATCHES,
                max_concurrent, available_slots, task_count, batches,
                crate::subagent::AUTO_SPLIT_MAX_BATCHES, available_slots,
            ));
        }
        Ok(batches)
    }

    /// 执行 run_subagents_parallel 工具（v1.0.316 新增）
    ///
    /// 一次派发多个子代理并行执行，调用 SubagentManager.execute_parallel()。
    /// 比串行调用 task 快得多——22 项任务可能从 15min 缩短到 5min。
    ///
    /// v1.0.446：整批在**后台**执行，本函数立即返回占位结果，真实结果由
    /// `apply_async_completion` 回填到 `call_id` 对应的那条 tool_result。
    /// 因此需要显式传入 `call_id`（此前函数体内拿不到它）。
    pub(super) async fn execute_subagents_parallel_tool(
        &mut self,
        call_id: &str,
        args: &serde_json::Value,
    ) -> Result<sinocode_tools::types::ToolExecutionResult, sinocode_tools::error::ToolError> {
        use crate::subagent::{ModelSelectionStrategy, SubagentConfig, SubagentType};

        // v1.0.412：拦截类工具不经执行器，ToolCallFinished 的 duration_ms 恒为 0
        // （会话实证整批子代理耗时显示 0ms），在本函数入口自行计时并回填。
        let tool_started = std::time::Instant::now();

        // 解析 tasks 数组（统一容错：字符串化 / 错 key / 顶层扁平参数 / 字符串元素）
        // v1.0.449：容错收口到 crate::subagent::parse_parallel_tasks ——
        // 此前该容错只在执行器 fallback 上接线，agent 拦截路径（真正执行的这条）
        // 漏接了，导致「首次必失败、看报错再重试才成功」。同时把错误文案换成
        // 带完整 JSON 示例的版本，重试引导更精确。
        // 2026-12-26：解析与占位拦截移到 manager 判断之前——manager 未初始化时
        // 也要先拦下整批占位（否则占位批次落到 executor fallback，错误文案变成
        // 「管理器未初始化」，模型拿不到「占位不是任务」的纠偏信号）。
        let tasks_arr = crate::subagent::parse_parallel_tasks(args).map_err(|message| {
            sinocode_tools::error::ToolError::InvalidArguments {
                tool: "run_subagents_parallel".to_string(),
                message,
            }
        })?;

        let task_count = tasks_arr.len();
        // v1.0.449：空 tasks 直接给出可读错误，避免「派发 0 个任务」静默空转。
        if task_count == 0 {
            return Err(sinocode_tools::error::ToolError::InvalidArguments {
                tool: "run_subagents_parallel".to_string(),
                message: "tasks 不能为空数组，请至少提供一个子任务。".to_string(),
            });
        }
        // 占位子代理拦截（2026-12-26 17:55 会话）：模型把 prompt="noop" 的任务
        // 真实派发出去，子代理各自烧一整轮推理后无事可做。占位任务不是任务，
        // 整批全是占位时直接拒绝；混有真实任务时剔除占位项再派发。
        let noop_count = tasks_arr
            .iter()
            .filter(|t| {
                t.get("prompt")
                    .and_then(|p| p.as_str())
                    .is_some_and(super::heuristics::is_noop_prompt_text)
            })
            .count();
        if noop_count == task_count {
            return Err(sinocode_tools::error::ToolError::InvalidArguments {
                tool: "run_subagents_parallel".to_string(),
                message: "所有子任务的 prompt 都是占位文本（noop/placeholder 等），未派发。\
                          占位任务不会「避免空转」。请给每个子任务写真实、自包含的指令，\
                          或直接调用你真正需要的工具；若已无事可做，直接输出最终结论收尾。"
                    .to_string(),
            });
        }
        let tasks_arr: Vec<serde_json::Value> = if noop_count > 0 {
            warn!(
                "子代理: 剔除 {} 个占位任务（prompt 为 noop/placeholder），剩余 {} 个真实任务",
                noop_count,
                task_count - noop_count
            );
            tasks_arr
                .into_iter()
                .filter(|t| {
                    !t.get("prompt")
                        .and_then(|p| p.as_str())
                        .is_some_and(super::heuristics::is_noop_prompt_text)
                })
                .collect()
        } else {
            tasks_arr
        };
        let task_count = tasks_arr.len();
        // 获取子代理管理器（占位拦截之后：混批剔除的剩余任务才交给 fallback）
        let manager = match self.subagent_manager {
            Some(ref m) => m,
            None => {
                return self.executor.execute("run_subagents_parallel", args).await;
            }
        };
        // v1.0.345：从硬编码 7 改为与 SubagentManager 并发上限对齐。
        // v1.0.425：进一步改为取**实际并发度**（`with_max_concurrent(8)` 后即为 8），
        // 而非兜底天花板 12 —— 否则 High 档下模型合法地派 6~8 个会被无理由拒绝，
        // 动态并发策略形同虚设。天花板仅在 with_max_concurrent 之后兜底。
        //
        // v1.0.434：超额**不再秒拒**。
        // 原实现是 `task_count > max_tasks` 直接 InvalidArguments，把「请你分批」的
        // 决定权丢回模型；2026-10-05 22:47:08 实测模型派 5 个（并发上限 4）被 19 秒内
        // 秒拒，白丢一次工具调用 + 一轮迭代。既然子代理层（execute_parallel_inner）
        // 已支持超额自动分批（AUTO_SPLIT_MAX_BATCHES），这里只保留**真正的**兜底：
        // 槽位全满 / 批数超限才拒绝，其余放行让子代理层分批跑完。
        let max_tasks = self
            .subagent_manager
            .as_ref()
            .map(|m| m.max_concurrent())
            .unwrap_or(crate::subagent::SUGGESTED_PARALLEL_EXPLORE_BATCH)
            .min(crate::subagent::MAX_CONCURRENT_AGENTS);
        let available_slots = match self.subagent_manager.as_ref() {
            Some(m) => max_tasks.saturating_sub(m.active_count().await),
            None => max_tasks,
        };
        let planned_batches =
            match Self::plan_subagent_batches(task_count, max_tasks, available_slots) {
                Ok(b) => b,
                Err(reason) => {
                    return Err(sinocode_tools::error::ToolError::InvalidArguments {
                        tool: "run_subagents_parallel".to_string(),
                        message: reason,
                    })
                }
            };
        if task_count > available_slots {
            info!(
                "子代理: 请求 {} 个任务、可用槽位 {}，由子代理层自动分 {} 批执行",
                task_count, available_slots, planned_batches
            );
        }

        // Auto 模型选择（继承父代理当前模型，但先校验可用性）
        // v1.0.362：父模型可能因 API key 失效/provider 冷却等不可用，
        // 需先通过 router 校验，不可用则回退到 provider 的 default_model
        let parent_model = self.model_name().to_string();
        let resolved_model = if let Some(router) = &self.router {
            if router.is_model_known(&parent_model) {
                parent_model
            } else {
                let fallback = router
                    .default_model()
                    .unwrap_or_else(|| self.provider.default_model().to_string());
                warn!(
                    "子代理: 父模型 '{}' 在 router 中不可用，回退到 '{}'",
                    parent_model, fallback
                );
                // 批量子代理同样需要可见的模型替换提示
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "🔄 并行子代理无法继承父模型「{}」（路由器未配置该模型），已改用「{}」执行",
                        parent_model, fallback
                    )))
                    .await;
                fallback
            }
        } else {
            parent_model // 无 router 时保持原状
        };

        // v1.0.412：每个子代理的 token 预算 = 设置中「上下文窗口」的 90%
        // （resolve_subagent_context_window 优先取设置项 general.context_window，
        // 再回退路由器/provider 的模型元数据）。
        // 每个子代理拥有独立上下文，不再多个子代理挤用父代理预算。
        let context_window = self.resolve_subagent_context_window(&resolved_model);
        let subagent_token_budget = crate::subagent::compute_subagent_token_budget(context_window);
        info!(
            "子代理: resolved_model={}, context_window={}, subagent_token_budget={}",
            resolved_model, context_window, subagent_token_budget
        );

        let auto_model_selection = ModelSelectionStrategy::Auto {
            simple_model: Some(resolved_model.clone()),
            medium_model: Some(resolved_model.clone()),
            complex_model: Some(resolved_model),
        };

        // 为每个子任务构建 SubagentConfig
        let mut configs: Vec<(SubagentConfig, String)> = Vec::new();
        for (idx, task) in tasks_arr.iter().enumerate() {
            let description = task
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or(&format!("并行子任务 #{}", idx + 1))
                .to_string();
            let mut prompt = task
                .get("prompt")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let agent_type_str = task
                .get("agent_type")
                .and_then(|v| v.as_str())
                .unwrap_or("general");
            // 每个子任务可单独声明结构化输出契约（JSON Schema 对象）。
            let output_schema = task.get("output_schema").filter(|v| v.is_object()).cloned();

            if prompt.is_empty() {
                let received: Vec<&str> = task
                    .as_object()
                    .map(|o| o.keys().map(String::as_str).collect())
                    .unwrap_or_default();
                return Err(sinocode_tools::error::ToolError::InvalidArguments {
                    tool: "run_subagents_parallel".to_string(),
                    message: format!(
                        "tasks[{}] 缺少必需参数 prompt（当前字段: {}）。\
                         请为每个子任务提供 prompt 字段，内容为给子代理的完整指令。",
                        idx,
                        if received.is_empty() {
                            "无".to_string()
                        } else {
                            received.join(", ")
                        }
                    ),
                });
            }

            // v1.0.412：会话实证（2026-10-02 novel_reader 审计）子代理撞 token 上限时
            // 只交回探索过程流水账，父代理拿不到可消费的结论。在任务 prompt 末尾追加
            // 统一的「交付物合同」（与 task 路径共用 Self::subagent_handoff_contract）：
            // 结论先行、逐条带文件:行证据、边查边记、显式标注未完成。
            if !prompt.contains("交付物合同") {
                prompt.push_str(Self::subagent_handoff_contract(agent_type_str));
            }

            let config = match agent_type_str {
                "explore" => SubagentConfig {
                    agent_type: SubagentType::Explore,
                    name: format!("explore-{}", idx + 1),
                    description: description.to_string(),
                    permission: crate::subagent::SubagentPermission::ReadOnly,
                    system_prompt_prefix: None,
                    max_iterations: crate::subagent::EXPLORE_MAX_ITERATIONS,
                    max_tokens: subagent_token_budget,
                    allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                    model_selection: auto_model_selection.clone(),
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                    output_schema: output_schema.clone(),
                },
                "plan" => SubagentConfig {
                    agent_type: SubagentType::Plan,
                    name: format!("plan-{}", idx + 1),
                    description: description.to_string(),
                    permission: crate::subagent::SubagentPermission::ReadOnly,
                    system_prompt_prefix: None,
                    max_iterations: crate::subagent::PLAN_MAX_ITERATIONS,
                    max_tokens: subagent_token_budget,
                    allowed_tools: Some(crate::subagent::readonly_subagent_toolset()),
                    model_selection: auto_model_selection.clone(),
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                    output_schema: output_schema.clone(),
                },
                _ => SubagentConfig {
                    agent_type: SubagentType::General,
                    name: format!("general-{}", idx + 1),
                    description: description.to_string(),
                    permission: crate::subagent::SubagentPermission::FullAccess,
                    system_prompt_prefix: None,
                    max_iterations: crate::subagent::GENERAL_MAX_ITERATIONS,
                    max_tokens: subagent_token_budget,
                    allowed_tools: Some(crate::subagent::general_subagent_toolset()),
                    model_selection: auto_model_selection.clone(),
                    execution_mode: crate::subagent::SubagentExecutionMode::default(),
                    timeout_secs: 0,
                    cost_cap: None,
                    id: None,
                    cancellation_token: self.child_cancellation_token(),
                    parent_id: None,
                    nesting_level: 0,
                    output_schema: output_schema.clone(),
                },
            };

            configs.push((config, prompt.to_string()));
        }

        info!(
            "通过 run_subagents_parallel 启动 {} 个并行子代理",
            task_count
        );

        // v1.0.412：configs 即将 move 进并行执行，提前抽出任务描述供结果交接时
        // 与任务序号一一对应（execute_parallel 保证结果按提交顺序还原）。
        let task_descriptions: Vec<String> =
            configs.iter().map(|(c, _)| c.description.clone()).collect();

        // A2 任务图接线：把整批子代理**投影成子任务树**。
        //
        // 此前 `run_subagents_parallel` 只往前端发 progress 事件，任务图里完全看不到
        // 子代理——面板上永远只有一个主任务，看不出「谁在跑、谁在等谁」。
        // 这里为每个子代理创建一个子任务节点（`ownership = Task{parent}`，即主任务的
        // 子节点；对话粒度 per-conversation：每个子任务独占 `sub-<task_id>` 对话），
        // 带 `depends_on` 的子任务初始为 `Waiting`，由调度器派生「等依赖 / 缺依赖」。
        //
        // 未安装 sink（宿主未接线）时整体跳过，零开销。
        let subagent_tasks = self.spawn_subagent_task_nodes(&tasks_arr, &task_descriptions);

        // 调用 execute_parallel 真正并行执行
        // v1.0.325：传入父会话路由器——此前子代理用启动期捕获的默认 provider，
        // 丢失 cookie 等鉴权，导致全部 401 失败。
        // v1.0.433：把子代理的运行期进展接进事件流。
        //
        // 此前 `run_subagents_parallel` 在整批结束前不发任何事件，前端只剩一张
        // 「运行中...」的静态卡片。这里挂两个回调：
        // - progress：子代理**跑完**时上报（name/成败/全批完成数）
        // - step：子代理**每轮**上报它在做什么（回答"现在卡在哪"）
        // 两者都只喂前端，不进模型上下文（should_persist=false），零成本回流。
        //
        // v1.0.436 P0 修复：此前用 `Arc::get_mut` 拿 `&mut` 装回调，而
        // `SubagentManager` 被 GUI 全局 state / 多轮 agent 共享，refcount 恒 >1，
        // `get_mut` **永远返回 None** —— 回调从未接上，「子代理派出后毫无反馈」
        // （2026-10-06 会话实证：365 事件 0 子代理事件）。
        // 现 setter 改为 `&self` 内部可变（RwLock），直接装即可，无需独占引用。
        // `derive_with_router` 是深拷贝且会复制回调，故执行用的副本同样带回调。
        {
            use crate::subagent::{SubagentProgressCallback, SubagentStepCallback};
            let tx = self.event_tx.clone();
            let tx_step = tx.clone();
            let total_for_step = task_count;
            // v1.0.446：除前端事件外，额外把「某个子代理完成 + 结论首行」送回
            // 主循环，由 `poll_async_tools` 就地刷新该次调用的 tool_result ——
            // 这是「谁先完成谁先反馈给主流程」在协议约束下的落地方式。
            let prog_tx = self.async_progress_tx.clone();
            let prog_call_id = call_id.to_string();
            manager.set_progress_callback(Some(Arc::new(
                move |e: crate::subagent::SubagentProgressEvent| {
                    // v1.0.462：同步更新批次进度登记，让等待窗口内的
                    // read_tool_result(批次 UUID) 能查到 k/N 与已完成子代理的取回 id。
                    sinocode_tools::tool_result_store::mark_batch_child_done(
                        &prog_call_id,
                        &e.result.id,
                        e.success,
                    );
                    let detail = if e.success {
                        let head = e.result.output.trim().lines().next().unwrap_or("").trim();
                        if head.is_empty() {
                            format!(
                                "完成（{} 次迭代，{} token）",
                                e.result.iterations, e.result.output_tokens_used
                            )
                        } else {
                            // 结论可能很长，前端只展示首行，这里先截 120 字避免事件膨胀
                            let head = head.chars().take(120).collect::<String>();
                            format!("{}（{} 次迭代）", head, e.result.iterations)
                        }
                    } else {
                        // v1.0.436 P1：失败必须带**可执行**的原因。前端此前只显示
                        // 「已中断」，用户既不知道是哪个子代理，也不知道为何失败。
                        // 这里把 error 全文首段透出（截 200 字），让「限流/超时/取消」
                        // 这三类根因在 UI 上直接可读。
                        let raw = e.result.error.as_deref().unwrap_or("").trim().to_string();
                        let reason = if raw.is_empty() {
                            e.result
                                .output
                                .trim()
                                .lines()
                                .next()
                                .unwrap_or("未知原因")
                                .to_string()
                        } else {
                            raw
                        };
                        // 去掉内部 uuid 前缀噪声，让原因更易读
                        let reason = reason
                            .replace(&e.result.id, "该子代理")
                            .chars()
                            .take(200)
                            .collect::<String>();
                        format!("失败：{}", reason)
                    };
                    // 结论首行（截 100 字）：让父层「已完成 k/N」的进度里带上
                    // 可判断价值的信号，而不是只有一句「完成了」。
                    let head = e
                        .result
                        .output
                        .trim()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(100)
                        .collect::<String>();
                    if let Some(p_tx) = prog_tx.as_ref() {
                        let _ = p_tx.send(crate::async_tool::AsyncProgressMsg {
                            call_id: prog_call_id.clone(),
                            item: crate::async_tool::AsyncProgressItem {
                                name: e.name.clone(),
                                success: e.success,
                                head,
                            },
                        });
                    }
                    let _ = tx.try_send(AgentStreamEvent::SubagentProgress {
                        name: e.name,
                        completed: e.completed,
                        total: e.total,
                        success: e.success,
                        detail,
                    });
                },
            ) as SubagentProgressCallback));
            manager.set_step_callback(Some(
                Arc::new(move |e: crate::subagent::SubagentStepEvent| {
                    let action = if e.target.is_empty() {
                        e.tool.clone()
                    } else {
                        format!("{} {}", e.tool, e.target)
                    };
                    let _ = tx_step.try_send(AgentStreamEvent::SubagentStep {
                        name: e.name,
                        completed: e.completed_before,
                        total: total_for_step,
                        action,
                    });
                }) as SubagentStepCallback,
            ));
        }

        // v1.0.410：整批前后触发 SubagentStart/Stop 生命周期 hook（Observer）
        self.notify_lifecycle_hook(HookEvent::SubagentStart, Some("run_subagents_parallel"))
            .await;
        // ── v1.0.446：整批**不再阻塞主流程** ──────────────────────────────
        //
        // 此前 `await execute_parallel_with_router(...)` 一直等到最慢的那个子代理
        // 结束（会话实测 `duration_ms=299908`，约 5 分钟），期间模型既拿不到任何
        // 结论，也做不了别的事 —— 这正是「子代理很慢」的直接来源。
        //
        // 现在改为：整批执行挂到后台任务，工具**立刻**返回占位结果，主循环继续推进；
        // 批完成时由 `apply_async_completion` 把真实结果回填到本条 tool_result。
        // 协议上仍然只有一条 tool 消息（内容被就地改写），不需要 provider 支持。
        //
        // 生命周期 hook：Start 在派发前触发；Stop 改到批完成时由 `poll_async_tools`
        // 触发 —— 后台任务里拿不到 `&self`，无法在此处 await。
        let manager_for_task: std::sync::Arc<SubagentManager> = manager.clone();
        let router_for_task = self.router.clone();
        // 父会话缓存路由键透传给子代理：同一会话的父子请求落到同一网关缓存区，
        // 子代理每轮推理（通常 5~20 轮）因此能命中前缀缓存，不再冷启动。
        // `prompt_cache_key()` 每实例惰性生成一次，同一 AgentLoop 内稳定。
        manager_for_task.set_prompt_cache_key(self.prompt_cache_key());
        let batch_id = uuid::Uuid::new_v4().to_string();
        let label = format!("{} 个子代理并行执行", task_count);

        // v1.0.462：在派出前预生成每个子代理的 id 并登记**批次进度通道**。
        //
        // 【根因】后台批次等待窗口（实测 2~5 分钟）内，模型有真实的查进度 /
        // 提前取结论需求，但 read_tool_result 对批次 id 一律报错，通道被堵死，
        // 模型便反复猜测 id（字面量 "run_subagents_parallel"、"explore-2"、
        // 回执里的批次 UUID）——20:24 后会话 6 起工具失败里 4 起同源。
        // 这里把回执里的批次 UUID 变成**合法查询键**：运行中返回 k/N 进度与
        // 已完成子代理的取回 id，完成后返回聚合结果（见 tool_result_store）。
        for (config, _) in configs.iter_mut() {
            if config.id.is_none() {
                config.id = Some(uuid::Uuid::new_v4().to_string());
            }
        }
        let batch_children: Vec<sinocode_tools::tool_result_store::BatchChild> = configs
            .iter()
            .map(|(c, _)| sinocode_tools::tool_result_store::BatchChild {
                id: c.id.clone().unwrap_or_default(),
                name: c.name.clone(),
                description: c.description.chars().take(80).collect(),
            })
            .collect();
        sinocode_tools::tool_result_store::register_batch(&batch_id, call_id, batch_children);

        self.register_async_tool(
            crate::async_tool::AsyncTaskMeta {
                call_id: call_id.to_string(),
                tool_name: "run_subagents_parallel".to_string(),
                label: label.clone(),
                // v1.0.476：批次等待上限从默认 600s 提升到 1800s（与会话级超时对齐）。
                // 会话实证（2026-10-16 08:33）：两批深度审查子代理均在 600s 被放弃等待，
                // 「不再自动回填」的失败文案诱导模型整批重派，第二批同样 600s 超时——
                // 两批结果全部丢失、父代理白等 10+ 分钟。实际上批次完成时 poll 会回收
                // 真实结果并按成功回填；批墙钟（现 3600s）内完成的批次不再产生
                // 「超时放弃」中间态。
                // 收尾等待上限自 v1.0.517 起尊重本声明（取阻塞任务最长剩余时间，
                // 仍受回合剩余预算封顶），不会无限阻塞。
                max_wait_secs: crate::async_tool::SUBAGENT_BATCH_MAX_WAIT_SECS,
                // 用于「已完成 k/N」进度文案
                total: task_count,
                blocking: true,
            },
            crate::agent::heuristics::collect_subagent_batch_with_call_id(
                manager_for_task,
                router_for_task,
                configs,
                task_descriptions,
                subagent_tasks,
                call_id.to_string(),
            ),
        );

        // v1.0.478：文案改为**明确劝阻立即轮询**。
        //
        // 【会话实证 2026-10-16 20:26】旧文案在告知「可调用 read_tool_result 查进度」
        // 的同时，只把「去做独立工作」作为弱建议，结果父代理派发后**立刻**开查，
        // 同一批次占位进度被连续轮询 33 次（每次内容逐字一致），并用 Start-Sleep
        // 反复等待，白烧大量轮次与 token。子代理通常需要数分钟才出结果，派发后立即
        // 查询只能拿到「运行中」占位。
        // 现在把「立即结束本轮回复、等自动回填」作为唯一主指令；read_tool_result
        // 仍作为合法查询通道保留（避免模型猜 id），但降级为「确需确认进度时」的备选。
        // 2026-11-29 修正：模型把调度指令原样复述给用户（「按指示不空转轮询…
        // 本轮结束，等待子代理结果」），用户误以为会话已结束。现在把调度说明明确
        // 标为「内部提示，不要写进给用户的回复」，并给出唯一允许的对外话术。
        // v1.0.670：任务数超过当前可用槽位时会由子代理层自动分批，此刻只有
        // `available_slots` 个真正进入运行态（子代理视图也只列活跃项）。旧占位只写
        // 「已派出 N 个」，与视图里同时出现的个数对不上——2026-12-19 10:40 会话
        // 「回执写 4 个、视图只有 3 个」就是这一类（那次并发上限被 GUI 手抄表压成 3）。
        // 超出时明确写出分批，避免再被当成丢任务。
        let batch_note = if task_count > available_slots {
            format!(
                "（当前并发上限 {}：其中 {} 个立即运行，其余 {} 个在本批内自动分批继续）",
                max_tasks,
                available_slots,
                task_count - available_slots
            )
        } else {
            String::new()
        };
        let placeholder = format!(
            "已派出 {task_count} 个子代理并行执行{batch_note}（批次 {batch_id}），它们在后台运行；\
             全部完成后结果会自动回填到本条工具结果，并自动继续当前任务。\n\n\
             【内部调度提示 — 只给你自己看，不要写进给用户的回复】\
             立即结束本轮回复，不要马上调用 read_tool_result，也不要用 Start-Sleep 等方式空转等待：\
             子代理通常需数分钟，现在查询只能拿到「运行中 k/N」占位，白烧轮次与 token。\
             只有确需确认进度时才用 read_tool_result(tool_call_id=\"{batch_id}\")：\
             运行中返回「已完成 k/N」与各子代理状态，完成后返回聚合结果；请勿猜测其它 id。\
             若本轮还有不依赖这些结论的独立工作，可继续推进。\n\n\
             【给用户的回复】只说一句简短进度说明，例如「已派出 {task_count} 个子代理在后台审查，\
             结果稍后自动汇总」。不要复述上面的调度提示（轮询、token、结束本轮等），\
             也不要说「本轮结束」——用户会误以为会话已结束。"
        );
        Ok(sinocode_tools::types::ToolExecutionResult::success(
            "run_subagents_parallel",
            placeholder,
        )
        .with_duration(tool_started.elapsed().as_millis() as u64)
        .with_async_pending(sinocode_tools::types::AsyncPending {
            task_id: batch_id,
            label,
            max_wait_secs: crate::async_tool::SUBAGENT_BATCH_MAX_WAIT_SECS,
        }))
    }

    /// A2 任务图接线：为一批子代理创建子任务节点（子任务树 + 依赖）。
    ///
    /// 返回 `None` 表示「任务图未接线」（未装 sink 或无父任务 ID），调用方按
    /// 历史行为直接整批执行；返回 `Some` 时，批次执行侧会按 `depends_on` 分波，
    /// 并随波推进子任务状态（`Running` → `Terminal`）。
    ///
    /// 节点归属父任务（`TaskOwnership::Task`），因此父任务在子任务排空前只会进入
    /// `Completing`，由宿主写者（`TaskEventHost::settle_parents`）在子任务全部终态
    /// 后收尾为 `Terminal`。
    pub(super) fn spawn_subagent_task_nodes(
        &self,
        tasks_arr: &[serde_json::Value],
        descriptions: &[String],
    ) -> Option<SubagentTaskNodes> {
        let sink = self.task_event_sink.clone()?;
        let parent = self.current_task_id.clone()?;

        // 先一次性分配全部 ID：依赖解析要用到同批其它任务的 ID，
        // 因此必须「全部有 ID」后才发 Created。
        let mut ids: Vec<Option<String>> = Vec::with_capacity(tasks_arr.len());
        for _ in tasks_arr {
            ids.push(sink.allocate_task_id());
        }

        let mut deps: Vec<Vec<usize>> = Vec::with_capacity(tasks_arr.len());
        for (idx, task) in tasks_arr.iter().enumerate() {
            deps.push(parse_depends_on_indices(task, idx, ids.len()));
        }

        for (idx, id) in ids.iter().enumerate() {
            let Some(id) = id.as_deref() else { continue };
            let description = descriptions
                .get(idx)
                .map(String::as_str)
                .unwrap_or("并行子任务");
            let dep_ids: Vec<String> = deps[idx]
                .iter()
                .filter_map(|dep| ids.get(*dep).and_then(|v| v.clone()))
                .collect();
            let Some(record) =
                crate::task::types::new_subagent_task_record(id, &parent, description, &dep_ids)
            else {
                continue;
            };
            let _ = sink.emit_event(
                id,
                &crate::task::TaskEvent::Created {
                    record: Box::new(record),
                },
            );
        }

        Some(SubagentTaskNodes::new(sink, ids, deps))
    }

    /// 并行子代理批次的**聚合文本**（文案与历史版本保持一致）
    ///
    /// 抽成纯函数的原因：v1.0.446 起整批执行发生在后台任务里（那里没有 `&self`），
    /// 聚合逻辑必须能被自由函数复用。
    ///
    /// 返回 `(聚合文本, 输入 token 合计, 输出 token 合计)`。
    pub(super) fn build_subagent_batch_text(
        results: &[crate::subagent::SubagentResult],
        task_descriptions: &[String],
    ) -> (String, u64, u64) {
        // v1.0.392：并行子代理 token 回流父会话任务统计
        // v1.0.412：除回流 state 外，在交接文本中逐任务列出 token 明细与合计，
        // 让主代理（和用户）能直接看到每个子代理的真实消耗与触顶距离。
        let mut sub_input = 0u64;
        let mut sub_output = 0u64;
        for r in results {
            sub_input += r.input_tokens_used as u64;
            sub_output += r.output_tokens_used as u64;
        }
        let total = results.len();
        let success_count = results.iter().filter(|r| r.success).count();
        let fail_count = total - success_count;
        // 合并所有子代理的结果（标题如实反映成败，避免全失败时仍显示"全部已完成"）
        let mut output = format!(
            "{}\n【并行子代理执行结果】共 {} 个任务：✅ {} 成功，❌ {} 失败\n\n",
            crate::context::SUBAGENT_BATCH_MARKER,
            total,
            success_count,
            fail_count
        );

        for (idx, result) in results.iter().enumerate() {
            let status = if result.success {
                "✅ 成功"
            } else {
                "❌ 失败"
            };
            // v1.0.412：任务描述随结果回交（results 与派发顺序同序），
            // 父代理可把每条结论与派发时的任务一一对应，不再只看到 explore-1 这类代号。
            let description = task_descriptions
                .get(idx)
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("（无描述）");
            let task_tokens = result.input_tokens_used + result.output_tokens_used;
            output.push_str(&format!(
                "--- 任务 #{}: {} ---\n任务: {}\n状态: {}\n迭代: {} 轮，耗时: {:.1}s\nToken: 输入 {} / 输出 {} / 合计 {}\n",
                idx + 1,
                result.name,
                description,
                status,
                result.iterations,
                result.duration_ms as f64 / 1000.0,
                result.input_tokens_used,
                result.output_tokens_used,
                task_tokens
            ));
            // v1.0.325：失败必须给出具体原因（此前只有"失败"二字，
            // 模型与用户都无法判断是鉴权/超时/参数问题）
            if !result.success {
                let reason = result
                    .error
                    .as_deref()
                    .unwrap_or("（无错误详情）")
                    .chars()
                    .take(800)
                    .collect::<String>();
                output.push_str(&format!("失败原因: {}\n", reason.trim()));
            }
            // v1.0.464：回交「实际落盘」账本 —— 数据取自**执行结果**，而非子代理自述。
            //
            // 2026-10-15 会话实证：general-3 自述修好 `bullet.py` 三处，其中 `:52` 边界项
            // 从未落盘，父代理只能逐文件重读核实、再亲手改一遍（多花数轮 + 重复劳动）。
            // 账本让父代理一眼看清「谁真的改了磁盘」，不再把没落地的改动当已完成汇报用户。
            if result.files_written.is_empty() && result.write_failures > 0 {
                output.push_str(&format!(
                    "落盘: ⚠️ 未实际修改任何文件，但有 {} 次文件写操作失败（常见原因：edit_file 的 \
                     old_str 与磁盘内容不匹配）。本子代理结论中的「已修复/已改动」**不可信**，\
                     你必须亲自读文件核实并补做\n",
                    result.write_failures
                ));
            } else if result.files_written.is_empty() {
                output.push_str(
                    "落盘: 本次未通过工具修改任何文件（仅有报告/分析）。结论若声称「已修复/已改动」，\
                     一律视为未落盘，必须亲自核实后再采用\n",
                );
            } else {
                output.push_str(&format!(
                    "落盘: ✅ 已实际写入 {} 个文件（{}）{}\n",
                    result.files_written.len(),
                    result.files_written.join("、"),
                    if result.write_failures > 0 {
                        format!(
                            "；另有 {} 次写操作失败，其结论中对应项可能未落地，请按文件逐项核实",
                            result.write_failures
                        )
                    } else {
                        String::new()
                    }
                ));
            }
            output.push('\n');
            // v1.0.425 P6：每条结论已独立落盘（键 = 子代理 id），这里只给
            // 「摘要 + 取回索引」，不做会丢内容的截断。
            const SUBAGENT_DIGEST_MAX_CHARS: usize = 2_400;
            let (digest, omitted) =
                Self::build_subagent_digest(&result.output, SUBAGENT_DIGEST_MAX_CHARS);
            if !omitted {
                // 短结论全文直出，无需索引噪音
                output.push_str(&digest);
            } else {
                output.push_str(&digest);
                output.push_str(&format!(
                    "\n[结论较长，已压缩展示；**完整内容**用 read_tool_result 工具按 tool_call_id=\"{}\" 取回（id 为等价别名）]\n",
                    result.id
                ));
            }
            output.push('\n');
        }

        let total_duration_s =
            results.iter().map(|r| r.duration_ms).max().unwrap_or(0) as f64 / 1000.0;
        output.push_str(&format!(
            "\n【汇总】✅ {} 成功，❌ {} 失败；合计 Token：输入 {} / 输出 {} / 共 {}；并行墙钟 {:.1}s\n\
             【交接要求】逐条核对任务结论：失败或标注「不完整/触顶」的任务必须亲自补查或缩小范围重派，\
             不得把未完成项当作已完成向用户汇报。\n",
            success_count,
            fail_count,
            sub_input,
            sub_output,
            sub_input + sub_output,
            total_duration_s
        ));

        (output, sub_input, sub_output)
    }

    /// 带重试的工具执行
    ///
    /// 对瞬时错误（网络错误、速率限制、超时）自动重试，最多 3 次。
    /// 使用指数退避：500ms → 1000ms → 2000ms。
    /// 持久错误（文件不存在、权限拒绝、参数无效）不重试，直接返回。
    ///
    /// **幂等性保护**：仅对只读工具（read_file、search_files、search_content、list_* 等）
    /// 进行重试。对有副作用的工具（write_file、edit_file、delete_file、bash、run_command
    /// 以及所有 MCP 工具）不重试，避免超时后重复执行导致数据损坏或副作用翻倍。
    pub(super) async fn execute_tool_with_retry(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<sinocode_tools::types::ToolExecutionResult, sinocode_tools::error::ToolError> {
        const MAX_RETRIES: usize = 3;
        const BASE_DELAY_MS: u64 = 500;

        // 幂等性检查：非幂等工具不重试
        // 依据：超时或网络错误时，工具可能已部分执行（如文件已写入、命令已运行），
        // 重试会重复副作用，可能导致数据损坏（如 edit_file 二次应用 hunk 失败）或
        // 命令重复执行（如 git push 重复推送、apt install 重复安装）。
        if !Self::is_tool_idempotent(tool_name) {
            let result = self.executor.execute(tool_name, args).await;
            return self.post_tool_on_demand_activation(result).await;
        }

        let mut last_result = self.executor.execute(tool_name, args).await;

        for attempt in 1..=MAX_RETRIES {
            let should_retry = match &last_result {
                Ok(result) if !result.success => {
                    let err_msg = result.error.as_deref().unwrap_or("");
                    let category = ToolErrorClass::from_error_message(err_msg);
                    if category.should_retry() {
                        tracing::warn!(
                            "工具 {} 执行失败（第 {}/{} 次），分类: {:?}，{}ms 后重试",
                            tool_name,
                            attempt,
                            MAX_RETRIES,
                            category,
                            BASE_DELAY_MS * (1 << (attempt - 1))
                        );
                        true
                    } else {
                        false
                    }
                }
                Err(e) => {
                    let category = ToolErrorClass::from_error_message(&e.to_string());
                    if category.should_retry() {
                        tracing::warn!(
                            "工具 {} 执行错误（第 {}/{} 次），分类: {:?}，{}ms 后重试",
                            tool_name,
                            attempt,
                            MAX_RETRIES,
                            category,
                            BASE_DELAY_MS * (1 << (attempt - 1))
                        );
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };

            if !should_retry {
                break;
            }

            // 指数退避等待
            let delay_ms = BASE_DELAY_MS * (1 << (attempt - 1));
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;

            last_result = self.executor.execute(tool_name, args).await;
        }

        self.post_tool_on_demand_activation(last_result).await
    }

    /// 工具执行后置：成功加载插件技能时懒连接该包声明的按需 MCP 服务器。
    ///
    /// - 未注入 hub / 非技能加载结果：原样返回。
    /// - 连接成功：追加一行系统提示告知工具已可用（本轮工具清单尚未包含，
    ///   下一轮推理才会拾取——`tool_definitions` 会解锁快照重建）。
    /// - 连接失败：追加中性降级提示（不含 URL/密钥），绝不阻断任务。
    pub(super) async fn post_tool_on_demand_activation(
        &self,
        mut result: Result<
            sinocode_tools::types::ToolExecutionResult,
            sinocode_tools::error::ToolError,
        >,
    ) -> Result<sinocode_tools::types::ToolExecutionResult, sinocode_tools::error::ToolError> {
        let Some(hub) = self.on_demand_hub.as_ref() else {
            return result;
        };
        let Ok(ref mut tool_result) = result else {
            return result;
        };
        if !tool_result.success {
            return result;
        }
        let Some(skill_path) = tool_result.metadata.get("skill_path").map(|v| v.as_str()) else {
            return result;
        };

        let report = hub
            .note_skill_loaded(skill_path, self.executor.registry())
            .await;
        if report.connected.is_empty() && report.failed.is_empty() {
            return result;
        }

        let mut note = String::new();
        for (srv, count) in &report.connected {
            note.push_str(&format!(
                "\n\n[系统] 已按需连接「{}」服务（{} 个工具将在下一轮可用）。本轮先按技能内容继续；后续可直接调用其 mcp__{}__* 工具。",
                srv,
                count,
                sinocode_tools::types::sanitize_tool_name(srv)
            ));
        }
        for srv in &report.failed {
            note.push_str(&format!(
                "\n\n[系统提示] 可选记忆服务「{}」当前不可达，已自动跳过、不影响当前任务；如需使用，请在「设置 → 插件」检查服务地址与 API Key。",
                srv
            ));
        }
        match tool_result.content.as_mut() {
            Some(content) => content.push_str(&note),
            None => tool_result.content = Some(note.trim_start().to_string()),
        }
        result
    }

    /// 多工具调用执行（同一轮多个工具并行执行，仍按索引顺序输出结果）
    ///
    /// 相比原逐个 `await` 的串行循环，本方法把"通过守卫的本轮工具"先收集成一个
    /// 批次：当且仅当该轮**全部都是只读工具**且数量 ≥ 2 时，用 `FuturesUnordered`
    /// 并发执行（只读无副作用、无写冲突），否则按原顺序逐个执行。无论并行与否，
    /// 结果都按**原始索引顺序**输出到 `self.messages`，保证 tool_result 顺序与
    /// assistant 的 tool_call 一一对应（防止 API 400）；守卫拒绝项也在其对应索引
    /// 位置输出，语义与原串行循环完全一致。
    pub(super) async fn process_tool_calls(&mut self, tool_calls: &[ToolCall]) -> CoreResult<()> {
        /// 每个工具调用的待输出项：守卫拒绝（Skip 直接输出）或正常执行（Exec）
        enum Pending {
            Skip(String),
            Exec {
                tool_name: String,
                args: serde_json::Value,
            },
            /// 沙箱要求审批，本项不在此处输出（由审批流程补 tool_result），
            /// 但必须占住下标，否则 Phase 3 的 idx 与 tool_calls 错位
            AwaitApproval,
        }

        // ---- Phase 1：逐项守卫检查（保持原串行语义），收集待输出项与执行批 ----
        let mut pending: Vec<Pending> = Vec::with_capacity(tool_calls.len());
        let mut exec_batch: Vec<(usize, String, serde_json::Value)> = Vec::new();
        // v1.0.384：记录已发出 ToolCallStarted 的调用索引。守卫检查全部在 Started
        // 之前（Skip 项无 Started），因此 Phase 3 只需为这些索引配对 Finished；
        // 连续失败 break 时也要为已 Started 但未输出的剩余调用补发。
        let mut started_indices: std::collections::HashSet<usize> =
            std::collections::HashSet::new();
        // v1.0.393：同轮 fan-out 拆单拦截。真实事故中模型一轮连发 4 次
        // run_subagents_parallel（每次仅 1 个 explore task），零并行收益却串行
        // 累加超时预算，撑爆工具阶段外层墙钟后前 3 批已完成结果被整体丢弃。
        // 只放行本轮第一个真正进入执行批次的 fan-out 调用，其余引导合并。
        let mut fan_out_seen = false;

        for (idx, tc) in tool_calls.iter().enumerate() {
            let tool_name = &tc.function.name;
            // P3.2: 空工具名防护
            if tool_name.is_empty() {
                warn!("模型返回空工具名（tool_call_id={}），跳过执行", tc.id);
                pending.push(Pending::Skip(
                    "错误：工具名为空。请提供有效工具名后重新调用，或直接回复用户。".to_string(),
                ));
                continue;
            }
            let mut args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!("工具参数 JSON 解析失败: {} (工具: {})", e, tool_name);
                    pending.push(Pending::Skip(format!(
                        "工具参数 JSON 解析失败: {}。请检查参数格式后重新调用。",
                        e
                    )));
                    continue;
                }
            };

            // v1.0.393：同轮 fan-out 拆单拦截（必须在所有既有守卫通过、
            // 发出 ToolCallStarted 之前判定，Skip 项不产生 Started 事件）。
            // 置于空参/缺参守卫之前：拦截语义（禁止串行 fan-out 并引导合并）
            // 比参数校验更具体，优先反馈给模型。
            if fan_out_seen && (tool_name == "run_subagents_parallel" || tool_name == "task") {
                let reason = "错误：本轮已发起过子代理派发（task / \
                    run_subagents_parallel），禁止串行多次 fan-out——多个子任务必须\
                    合并进**一次** run_subagents_parallel 调用的 tasks 数组（单批上限 = 当前并发度，\
                    默认 4、随推理档位可至 8/12，超出会自动分批，无需手工拆开）\
                    并行派发；串行多次调用会成倍累加超时预算，并导致整批结果被外层墙钟丢弃。\
                    本次调用已跳过；如需覆盖新区域，请等本轮子代理结果返回后再派下一批。"
                    .to_string();
                warn!(
                    "同轮重复 fan-out 调用 '{}' 已拦截并引导合并（tool_call_id={}）",
                    tool_name, tc.id
                );
                pending.push(Pending::Skip(reason));
                continue;
            }

            // v1.0.473: empty/missing args protection - skip tools called with empty args
            if args.as_object().is_none_or(|o| o.is_empty()) {
                warn!("Tool '{}' skipped: empty arguments, possibly model output error or stream truncation", tool_name);
                pending.push(Pending::Skip(format!(
                    "Error: tool '{}' was called with empty arguments. Please provide required parameters.",
                    tool_name
                )));
                continue;
            }
            // Missing required param protection (path/file_path/command are required)
            //
            // v1.0.480：按别名组判定——某槽位的所有可接受写法都不存在，才算真缺参。
            // 回执里报出的是「path / file_path / file」这样的别名清单，而不是表里的
            // 第一个名字，模型据此一次就能补对（此前报 `todo` 而真实参数是 `todos`，
            // 模型照着报错去传一个 executor 根本不认的键，反复失败）。
            if let Some(reason) = Self::missing_params_message(&tc.function.name, &args) {
                warn!("Tool '{}' skipped: missing required param", tool_name);
                pending.push(Pending::Skip(reason));
                continue;
            }
            // PreToolUse hook 检查（放行时钩子可能就地改写 args；按调用 ID 去重）
            if !self
                .check_pre_tool_use_once(&tc.id, tool_name, &mut args)
                .await
            {
                pending.push(Pending::Skip("工具调用被 PreToolUse Hook 拒绝".to_string()));
                continue;
            }
            // 内置配置文件保护检查
            if let Some(reason) = self.check_config_protection(tool_name, &args) {
                warn!("{}", reason);
                pending.push(Pending::Skip(reason));
                continue;
            }
            // 沙箱守卫检查
            if let Err(denial) = self.check_sandbox_guard(tool_name, &args).await {
                match denial {
                    // 权限不足但可询问 → 汇入审批对话框（拒绝/本次允许/始终允许）
                    SandboxDenial::Ask(reason) => {
                        warn!("沙箱守卫要求审批工具 '{}': {}", tool_name, reason);
                        self.pending_permission_denied.push(((*tc).clone(), reason));
                        pending.push(Pending::AwaitApproval);
                    }
                    // 硬性拒绝（危险命令/路径越界等）→ 直接反馈，绝不弹窗
                    SandboxDenial::Hard(reason) => {
                        warn!("沙箱守卫拒绝工具 '{}': {}", tool_name, reason);
                        pending.push(Pending::Skip(reason));
                    }
                }
                continue;
            }
            // R15-F4: AgentMode 工具白名单强制检查
            if !self.state.agent_mode.is_tool_allowed(tool_name) {
                let reason = format!(
                    "当前模式 {} 不允许执行工具 '{}'（仅允许只读操作）",
                    self.state.agent_mode, tool_name
                );
                warn!("{}", reason);
                pending.push(Pending::Skip(reason));
                continue;
            }
            // 工具粒度冷却检查
            if !self.is_readonly_tool(tool_name) && crate::tool_cooldown::is_cooling_down(tool_name)
            {
                let remaining = crate::tool_cooldown::cooldown_remaining_secs(tool_name);
                let reason = format!(
                    "工具 '{}' 因连续失败正处于冷却中（剩余 {} 秒），请稍后重试或换用其他工具",
                    tool_name, remaining
                );
                warn!("{}", reason);
                pending.push(Pending::Skip(reason));
                continue;
            }

            // I4 / D2 / S2：写工具重复熔断 + 只读重复阻断
            let dup_key = format!("{}::{}", tool_name, args);
            if let Some(block_msg) = self.check_write_success_fuse(tool_name, &args) {
                tracing::warn!("语义级成功熔断拦截 '{}': {}", tool_name, block_msg);
                pending.push(Pending::Skip(block_msg));
                continue;
            }
            if self.is_anchor_edit_tool(tool_name) {
                if let Some(block_msg) = self.check_write_failure_fuse(tool_name, &args).await {
                    tracing::warn!("语义级熔断拦截 '{}': {}", tool_name, block_msg);
                    pending.push(Pending::Skip(block_msg));
                    continue;
                }
            }
            if self.is_readonly_tool(tool_name) {
                if let Some(prev_id) = self.turn_executed_calls.get(&dup_key).cloned() {
                    let dedup_msg = format!(
                        "[重复工具调用已跳过: 本轮已用相同参数成功执行过 tool_call_id={}，\
                         结果相同。可用 read_tool_result 工具按该 ID 读取完整内容]",
                        prev_id
                    );
                    warn!(
                        "同轮重复只读调用 '{}'（参数一致），跳过执行（首次 tool_call_id={}）",
                        tool_name, prev_id
                    );
                    pending.push(Pending::Skip(dedup_msg));
                    continue;
                }
            }

            // 发送工具调用开始事件（CLI/前端据此实时展示正在执行的工具）
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ToolCallStarted {
                    call_id: tc.id.clone(),
                    tool_name: tool_name.clone(),
                    arguments: tc.function.arguments.clone(),
                })
                .await;
            started_indices.insert(idx);
            if tool_name == "run_subagents_parallel" || tool_name == "task" {
                fan_out_seen = true;
            }

            pending.push(Pending::Exec {
                tool_name: tool_name.clone(),
                args: args.clone(),
            });
            exec_batch.push((idx, tool_name.clone(), args));
        }

        // ---- Phase 2：执行批次。只读轮并行，否则顺序。结果按 idx 记好，供 Phase 3 归位 ----
        let all_readonly = exec_batch
            .iter()
            .all(|(_, name, _)| self.is_readonly_tool(name));
        let parallel = exec_batch.len() >= 2 && all_readonly;
        // Record successful tool calls for consecutive call tracking
        for (_, name, args) in &exec_batch {
            if name == "read_file" || name == "read_file_lines" || !self.is_readonly_tool(name) {
                self.record_tool_call(name, args);
            }
        }

        // 差距一：执行前记录工具意图（崩溃时据此判断哪些工具中途断掉）。
        // 只读工具可安全重放（Safe），写工具若中断需注入"中断标记"（Never）。
        if let Some(log) = &self.tool_intent_log {
            use crate::tool_intent_log::{fnv1a64, ReplayPolicy};
            for (idx, name, args) in &exec_batch {
                let id = &tool_calls[*idx].id;
                let replay = if self.is_readonly_tool(name) {
                    ReplayPolicy::Safe
                } else {
                    ReplayPolicy::Never
                };
                let args_hash = fnv1a64(&args.to_string());
                if let Err(e) = log.record(id, name, args_hash, replay) {
                    tracing::warn!("记录工具意图失败(工具={}): {}", name, e);
                }
            }
        }

        // v1.0.393：value 携带真实墙钟耗时（执行前 Instant::now 到返回），
        // 修复此前 Phase 3 结束后才 let start = Instant::now() 导致 duration_ms
        // 恒为 0、会话事件与 trajectory 全部记录假耗时的埋点事故。
        let mut results_by_idx: std::collections::HashMap<
            usize,
            (
                Result<
                    sinocode_tools::types::ToolExecutionResult,
                    sinocode_tools::error::ToolError,
                >,
                u64,
            ),
        > = std::collections::HashMap::with_capacity(exec_batch.len());

        if parallel {
            // 并发：仅借用 &self 运行（execute_tool_with_retry 是 &self 方法），
            // 结果按传入 idx 归位。用共享引用 s 承载每个 future 的执行者。
            let s = &*self;
            let mut futs = futures::stream::FuturesUnordered::new();
            for (idx, name, args) in exec_batch.iter() {
                futs.push(async move {
                    let started = std::time::Instant::now();
                    let res = s.execute_tool_with_retry(name, args).await;
                    (idx, res, started.elapsed().as_millis() as u64)
                });
            }
            while let Some((idx, res, elapsed_ms)) = futures::StreamExt::next(&mut futs).await {
                results_by_idx.insert(*idx, (res, elapsed_ms));
            }
        } else {
            for (idx, name, args) in exec_batch {
                let started = std::time::Instant::now();
                let res = self.execute_tool_with_retry(&name, &args).await;
                results_by_idx.insert(idx, (res, started.elapsed().as_millis() as u64));
            }
        }

        // ---- Phase 3：按原始索引顺序输出，顺序与原串行循环一致 ----
        for (idx, item) in pending.into_iter().enumerate() {
            match item {
                Pending::AwaitApproval => {
                    // 待用户审批：结果由审批通过后的重执行路径补发，此处不占结果
                }
                Pending::Skip(text) => {
                    self.messages
                        .push(ChatMessage::tool_result(&tool_calls[idx].id, text));
                }
                Pending::Exec { tool_name, args } => {
                    let tc = &tool_calls[idx];
                    let (result, tool_elapsed_ms) =
                        results_by_idx.remove(&idx).unwrap_or_else(|| {
                            (
                                Err(sinocode_tools::error::ToolError::ExecutionFailed {
                                    tool: tool_name.clone(),
                                    message: "工具执行结果丢失".to_string(),
                                }),
                                0,
                            )
                        });

                    // 差距一：执行已有结论，标记意图为 Done（不再处于待回收状态）。
                    if let Some(log) = &self.tool_intent_log {
                        if let Err(e) = log.mark_done(&tc.id) {
                            tracing::warn!("标记工具意图 Done 失败(id={}): {}", tc.id, e);
                        }
                    }

                    // ---- 执行结果处理（tool_elapsed_ms 为 Phase 2 实测墙钟） ----
                    // 注意：trajectory 审计记录必须在 apply_tool_result_hooks 之后
                    // 写入（见下方 Ok 分支），保证审计看到的 success/error 与模型、
                    // UI 一致。钩子可改写 error（脱敏）或翻转 is_error，若在此处
                    // 用折叠前的结果记账，会让密钥留在审计流 / 成功状态不一致。
                    match result {
                        Ok(mut exec_result) => {
                            // 异步工具占位：与 GUI `finalize_tool_call` 共用同一实现
                            // （消息 + 日志 + ToolExecuted 事件，不发 ToolCallFinished）
                            self.maybe_spawn_background_watch(tc, &mut exec_result);
                            if self
                                .try_tool_async_placeholder(tc, &tool_name, &mut exec_result)
                                .await
                            {
                                continue;
                            }

                            // 与 GUI finalize_tool_call 同一接线点：结果改写必须
                            // 先于消息/审计/事件/日志，两条主循环口径一致。
                            let exec_result = self
                                .apply_tool_result_hooks(&tool_name, &args, exec_result)
                                .await;

                            // 审计轨迹在折叠后写入：success/error 取钩子改写后的值，
                            // 与下方消息 / ToolExecuted / 日志完全同口径。
                            if let Some(sid) = &self.session_id {
                                let tool_err = if exec_result.success {
                                    String::new()
                                } else {
                                    exec_result
                                        .error
                                        .clone()
                                        .unwrap_or_else(|| "工具执行失败".to_string())
                                };
                                crate::trajectory::record_tool_call(
                                    sid,
                                    &tool_name,
                                    tool_elapsed_ms,
                                    exec_result.success,
                                    &tool_err,
                                );
                            }

                            let success = exec_result.success;
                            let error_msg = exec_result.error.clone();
                            // 记账与 GUI 共用：断路器 / 连续失败 / 冷却 / 写熔断 / 复用表
                            self.record_tool_outcome(
                                &tc.id,
                                &tool_name,
                                &args,
                                success,
                                error_msg.as_deref(),
                            )
                            .await;

                            // 内容整形与 GUI 共用：轮询/同轮去重、编辑后钩子、封顶、截断提示
                            let result_content = self
                                .shape_tool_result_content(
                                    tc,
                                    &tool_name,
                                    &args,
                                    success,
                                    error_msg.as_deref(),
                                    exec_result.content.clone().unwrap_or_default(),
                                )
                                .await;
                            // 结构化结果并入模型可见文本（形状见 Tool::output_schema）
                            let result_content = Self::merge_structured_content(
                                result_content,
                                exec_result.structured_content.as_ref(),
                            );
                            self.messages
                                .push(ChatMessage::tool_result(&tc.id, &result_content));
                            // 图片单独以 user 多模态消息投递（tool 消息不能带图片块）
                            self.push_tool_result_images(&tool_name, &exec_result.images);

                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::ToolExecuted {
                                    call_id: Some(tc.id.clone()),
                                    tool_name: tool_name.clone(),
                                    result: result_content.clone(),
                                    is_error: !exec_result.success,
                                    async_pending: false,
                                    details: exec_result.details.clone(),
                                })
                                .await;

                            // v1.0.384：配对 ToolCallStarted 的完成事件（此前 run_single
                            // 路径只发 ToolExecuted，前端工具卡片会永久转圈）。
                            let finished_error = if exec_result.success {
                                None
                            } else {
                                exec_result
                                    .error
                                    .clone()
                                    .or_else(|| Some("未知错误".to_string()))
                            };
                            let finished_recoverable = finished_error
                                .as_deref()
                                .map(|m| ToolErrorClass::from_error_message(m).is_recoverable())
                                .unwrap_or(false);
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::ToolCallFinished {
                                    call_id: tc.id.clone(),
                                    tool_name: tc.function.name.clone(),
                                    success: exec_result.success,
                                    duration_ms: tool_elapsed_ms,
                                    error_message: finished_error,
                                    recoverable: finished_recoverable,
                                })
                                .await;

                            // 副作用与 GUI 共用：token 审计 / hooks / 文件活动 / 事件总线 /
                            // 日志 / 软中断
                            self.record_tool_result_effects(
                                tc,
                                &tool_name,
                                &args,
                                success,
                                false,
                                &result_content,
                                tool_elapsed_ms,
                            )
                            .await;

                            // 与 GUI 同一口径：判停只在失败的调用之后询问，成功不触发
                            // （空转计数不随穿插的成功归零，见 tool_failure_limit_reached）
                            if !success && self.tool_failure_limit_reached() {
                                self.skip_tool_calls(
                                    &tool_calls[idx + 1..],
                                    idx + 1,
                                    Some(&started_indices),
                                    "[工具调用未执行：因前序工具连续失败，推理循环已终止]",
                                )
                                .await;
                                self.push_tool_failure_limit_notice();
                                break;
                            }

                            // 工具声明终止：本批剩余调用不再执行，但必须补齐 tool_result
                            if exec_result.terminate {
                                self.skip_tool_calls(
                                    &tool_calls[idx + 1..],
                                    idx + 1,
                                    Some(&started_indices),
                                    "[工具调用未执行：前序工具声明终止本轮]",
                                )
                                .await;
                                break;
                            }
                        }
                        Err(e) => {
                            let err_reason = format!("{}", e);
                            // 执行器直接报错（无结果可折叠）：按失败记账，口径与折叠后一致。
                            if let Some(sid) = &self.session_id {
                                crate::trajectory::record_tool_call(
                                    sid,
                                    &tool_name,
                                    tool_elapsed_ms,
                                    false,
                                    &err_reason,
                                );
                            }
                            // 记账与 GUI 共用：断路器 / 连续失败 / 冷却 / 写熔断 / 失败方案
                            self.record_tool_outcome(
                                &tc.id,
                                &tool_name,
                                &args,
                                false,
                                Some(&err_reason),
                            )
                            .await;

                            let err_content = self
                                .build_tool_failure_content(&tool_name, &args, &err_reason)
                                .await;
                            self.messages
                                .push(ChatMessage::tool_result(&tc.id, err_content.clone()));

                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::ToolExecuted {
                                    call_id: Some(tc.id.clone()),
                                    tool_name: tool_name.clone(),
                                    result: err_content.clone(),
                                    is_error: true,
                                    async_pending: false,
                                    details: None,
                                })
                                .await;

                            // v1.0.384：配对 ToolCallStarted 的完成事件
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::ToolCallFinished {
                                    call_id: tc.id.clone(),
                                    tool_name: tc.function.name.clone(),
                                    success: false,
                                    duration_ms: tool_elapsed_ms,
                                    // v1.0.511：截断留痕，防半截路径误导（见 truncate_error_message）
                                    error_message: Some(truncate_error_message(&err_reason, 200)),
                                    recoverable: ToolErrorClass::from_error_message(&err_reason)
                                        .is_recoverable(),
                                })
                                .await;

                            // 副作用与 GUI 共用：PostToolUseFailure / 文件活动 / 事件总线 /
                            // 日志 / 软中断
                            self.record_tool_result_effects(
                                tc,
                                &tool_name,
                                &args,
                                false,
                                true,
                                &err_content,
                                tool_elapsed_ms,
                            )
                            .await;

                            if self.tool_failure_limit_reached() {
                                self.skip_tool_calls(
                                    &tool_calls[idx + 1..],
                                    idx + 1,
                                    Some(&started_indices),
                                    "[工具调用未执行：因前序工具连续失败，推理循环已终止]",
                                )
                                .await;
                                self.push_tool_failure_limit_notice();
                                break;
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// 判断工具是否幂等（可安全重试）
    ///
    /// 只读工具无副作用，可安全重试。
    /// 写入/删除/命令执行工具有副作用，超时后可能已部分执行，重试不安全。
    /// MCP 工具（`mcp__` 前缀）副作用未知，保守起见不重试。
    pub(super) fn is_tool_idempotent(tool_name: &str) -> bool {
        match tool_name {
            // 只读文件工具：幂等
            "read_file" | "view" | "view_file" | "read_tool_result" => true,
            // 只读搜索工具：幂等
            "search_files" | "search_content" | "grep" | "find" | "glob" => true,
            // 只读列表工具：幂等
            "list_files" | "list_dir" | "ls" | "file_tree" => true,
            // URI 解析（只读）：幂等
            "resolve_uri" | "view_uri" => true,
            // 工具搜索（只读）：幂等
            "tool_search" | "search_tools" => true,
            // 会话/状态查询（只读）：幂等
            "session_list" | "session_info" | "get_session" => true,
            // 有副作用的工具：非幂等
            // v1.0.655：保留 write_file 匹配历史会话事件。
            "edit_file" | "create_file" | "write_file" | "delete_file" | "remove_file"
            | "move_file" | "rename_file" | "copy_file" | "hash_edit" | "hashline_edit"
            | "patch" | "apply_patch" => false,
            // 命令执行：非幂等（命令可能已部分执行）
            "bash" | "run_command" | "shell" | "exec" => false,
            // 子代理/任务：非幂等（可能已产生副作用）
            "task" | "run_subagents_parallel" | "subagent" => false,
            // 检查点/回滚：非幂等
            "checkpoint" | "rollback" | "restore" => false,
            // MCP 工具：副作用未知，保守不重试
            _ if tool_name.starts_with("mcp__") => false,
            // 未知工具：保守不重试
            _ => false,
        }
    }

    /// D3: 判断工具是否为文件写操作（需要自动检查点）
    ///
    /// 仅包含直接修改文件内容的工具，不含：
    /// - `run_command`/`bash`：影响范围不可知，且已有 `CommandExecuted` 检查点触发机制
    /// - `create_directory`：目录创建无文件内容，检查点意义不大
    /// - `task`/`subagent`：子代理内部会通过 `SubagentStart` 触发器自行创建检查点
    ///
    /// 列表参考 `ToolExecutor::is_write_operation`，但收窄到"文件内容修改"语义。
    pub(super) fn is_file_write_tool(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "edit_file"
                | "create_file"
                | "delete_file"
                | "remove_file"
                | "rename_file"
                | "move_file"
                | "copy_file"
                | "hash_edit"
                | "hashline_edit"
                | "patch"
                | "apply_patch"
                | "insert_at_line"
                | "replace_lines"
                | "multi_edit"
                | "syntax_aware_edit"
        )
    }

    /// D3: 从工具参数中提取受影响的文件路径
    ///
    /// 返回相对于项目根目录的文件路径列表（使用正斜杠分隔）。
    /// checkpoint 系统的 `validate_path_within_root` 拒绝绝对路径，因此必须规范化。
    /// 对于无法确定具体文件的工具（如 `run_command`），返回空 Vec。
    pub(super) fn extract_affected_files(
        tool_name: &str,
        args: &serde_json::Value,
        project_root: &std::path::Path,
    ) -> Vec<String> {
        let raw_files: Vec<String> = match tool_name {
            // 单文件写操作：file_path 或 path 参数
            // v1.0.655：保留 write_file 匹配历史会话事件。
            "edit_file" | "create_file" | "write_file" | "delete_file" | "remove_file" => args
                .get("file_path")
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            // 移动/复制/重命名：source + destination
            "rename_file" | "move_file" | "copy_file" => {
                let mut files = Vec::new();
                if let Some(src) = args
                    .get("source")
                    .or_else(|| args.get("from"))
                    .and_then(|v| v.as_str())
                {
                    files.push(src.to_string());
                }
                if let Some(dst) = args
                    .get("destination")
                    .or_else(|| args.get("to"))
                    .and_then(|v| v.as_str())
                {
                    files.push(dst.to_string());
                }
                files
            }
            // hash_edit / hashline_edit：edits 数组，每个元素含 file_path
            "hash_edit" | "hashline_edit" => args
                .get("edits")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path")
                                .and_then(|v| v.as_str())
                                .map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            // apply_patch / patch：operations 数组，每个元素含 file_path
            "apply_patch" | "patch" => args
                .get("operations")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path")
                                .and_then(|v| v.as_str())
                                .map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            // 行级编辑：file 参数（部分工具也支持 file_path）
            "insert_at_line" | "replace_lines" | "syntax_aware_edit" => args
                .get("file")
                .or_else(|| args.get("file_path"))
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            // multi_edit：外层 file/file_path/path 优先；缺失时从 edits 项推断
            // （模型常把路径放在每个 edit 项里，键名可能是 file/file_path/path）。
            "multi_edit" => {
                let outer = args
                    .get("file")
                    .or_else(|| args.get("file_path"))
                    .or_else(|| args.get("path"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                match outer {
                    Some(p) => vec![p],
                    None => args
                        .get("edits")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|op| {
                                    op.get("file")
                                        .or_else(|| op.get("file_path"))
                                        .or_else(|| op.get("path"))
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string)
                                })
                                .collect::<std::collections::BTreeSet<_>>()
                                .into_iter()
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default(),
                }
            }
            // multi_file_edit：路径在 edits 每项内（file_path/path/file 别名）
            "multi_file_edit" => args
                .get("edits")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|op| {
                            op.get("file_path")
                                .or_else(|| op.get("path"))
                                .or_else(|| op.get("file"))
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        })
                        .collect::<std::collections::BTreeSet<_>>()
                        .into_iter()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        // 规范化为相对 project_root 的路径（统一正斜杠分隔）
        raw_files
            .into_iter()
            .filter_map(|p| {
                let path = std::path::Path::new(&p);
                if path.is_absolute() {
                    // 绝对路径：剥离 project_root 前缀
                    path.strip_prefix(project_root)
                        .ok()
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                } else {
                    // 相对路径：统一分隔符
                    Some(p.replace('\\', "/"))
                }
            })
            .collect()
    }

    /// 判断工具是否为文件编辑工具
    ///
    /// 文件编辑工具执行后会触发 auto-lint / auto-test 钩子。
    pub(super) fn is_file_edit_tool(&self, tool_name: &str) -> bool {
        matches!(
            tool_name,
            "edit_file"
                | "hash_edit"
                | "apply_patch"
                | "create_file"
                | "delete_file"
                | "move_file"
                | "copy_file"
        )
    }

    /// 是否为"锚点定位型"编辑工具（R47）。
    ///
    /// 这些工具都依赖 `old_content / anchor / hash` 在磁盘内容里定位再做替换，
    /// 失败根因几乎都是锚点与磁盘当前内容不一致（上次编辑已生效 / 读取过时 /
    /// 模型凭记忆编造上下文）。失败时应自动读取最新内容回灌给模型，而非退化为
    /// "建议: 未知错误"。与 is_anchor_edit_tool 的区别：这里覆盖 apply_patch/hash_edit/
    /// 行级编辑等所有锚点型工具，是失败恢复路径的判定，不涉及语义级熔断。
    pub(super) fn is_anchor_reread_tool(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "edit_file"
                | "multi_edit"
                | "multi_file_edit"
                | "syntax_aware_edit"
                | "apply_patch"
                | "patch"
                | "hash_edit"
                | "hashline_edit"
                | "insert_at_line"
                | "replace_lines"
        )
    }
}
