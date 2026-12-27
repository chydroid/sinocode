// =============================================================================
// SinoCode Core - Agent Loop: 步骤：决策
// =============================================================================

use super::*;

/// Plan Mode 下仍可真实执行的只读工具白名单
///
/// 计划模式若连读文件都不执行，模型只能凭猜测写计划；但所有变更类操作必须
/// 只记录为计划步骤、不落地。白名单之外的一切工具（写文件、跑命令、子代理、
/// MCP 等）一律按变更类处理——宁可少执行，不可误执行。
pub(super) const PLAN_MODE_READONLY_TOOLS: &[&str] = &[
    "read_file",
    "read_tool_result",
    "search_files",
    "list_directory",
    "web_search",
    "web_fetch",
    "memory_search",
    "list_sessions",
    "read_session_history",
    "search_tools",
];

/// 把 registry 原始 schema 压成一行「字段名(类型,必填/可选，简述)」，供缺参回执引用。
///
/// 延迟工具的 schema 不在模型可见清单里（`<deferred_tools>` 只有名字+一句用途），
/// 因此拦截-call 的反馈必须把字段名**直接写出来**，否则模型只能凭猜测写
/// `agent_id` 之类的错名，反复撞同一堵墙（2026-11-29 wait_agent 实测）。
/// `intent` 是框架注入的展示字段，不是业务参数，不写进说明。
pub(super) fn format_param_spec(schema: Option<&serde_json::Value>) -> String {
    let Some(schema) = schema else {
        return String::new();
    };
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else {
        return String::new();
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .filter(|k| *k != "intent")
                .collect()
        })
        .unwrap_or_default();
    // `anyOf: [{"required":["file_path"]}, {"required":["path"]}, ...]`
    // 表示字段别名至少给一个；反馈里必须把它写成「任一必填」，
    // 否则模型会误以为只有 required 数组里的字段才重要。
    let any_of: Vec<Vec<&str>> = schema
        .get("anyOf")
        .and_then(|value| value.as_array())
        .map(|alternatives| {
            alternatives
                .iter()
                .map(|alternative| {
                    alternative
                        .get("required")
                        .and_then(|value| value.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|value| value.as_str())
                        .filter(|key| *key != "intent")
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default();
    let mut parts = Vec::new();
    for (key, val) in props {
        if key == "intent" {
            continue;
        }
        let ty = val.get("type").and_then(|t| t.as_str()).unwrap_or("any");
        let mark = if required.contains(&key.as_str()) {
            "必填"
        } else if any_of.iter().any(|keys| keys.contains(&key.as_str())) {
            "任一必填"
        } else {
            "可选"
        };
        let desc = val
            .get("description")
            .and_then(|d| d.as_str())
            .map(|d| d.chars().take(48).collect::<String>())
            .unwrap_or_default();
        parts.push(if desc.is_empty() {
            format!("{key}({ty},{mark})")
        } else {
            format!("{key}({ty},{mark}：{desc})")
        });
    }
    parts.join("，")
}

/// 缺参/错参回执：区分「JSON 文本被流式截断」与「字段名写错/漏填」。
///
/// 旧文案对两者一律说「参数在生成/传输过程中被整段截断」，并把「对照 JSON
/// Schema 补齐字段」当修法——对延迟工具这是死指令：schema 此时并不在模型
/// 可见清单里，模型只能再猜一个错名字。这里按原始 arguments 分流，合法 JSON
/// 缺字段时直接给出正确字段名清单（由调用方从 registry 传入 `spec`）。
pub(super) fn invalid_arguments_feedback(
    name: &str,
    raw: &str,
    missing: &[String],
    spec: &str,
) -> String {
    let structurally_broken = sinocode_models::types::check_finished_tool_arguments(raw).is_err();
    if structurally_broken {
        let preview: String = raw.chars().take(120).collect();
        return format!(
            "【系统提示】工具调用 \"{name}\" 未执行：参数 JSON 在流式传输中被截断/损坏（原文：{preview}）。\
             这是文本没传完整，不是字段名问题。请重新发起：① 一次只调用 1 个工具；\
             ② 大段内容先写文件头部再用 edit_file 分多次追加；③ 确保 JSON 完整闭合后再提交。"
        );
    }
    // 本调用参数本身没问题，只是同批另一条被整批失败化带累（batch-fail 是
    // 批次级动作）。不能说「缺少必填字段（）」——括号里空空如也会误导模型。
    if missing.is_empty() {
        return format!(
            "【系统提示】工具调用 \"{name}\" 本轮未执行：同批其它调用的参数不完整或缺必填字段，\
             本批已整批失败化。请确认本调用参数后重新发起。"
        );
    }
    let provided: Vec<String> = serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .map(|obj| {
            obj.keys()
                .filter(|k| k.as_str() != "intent")
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let provided_text = if provided.is_empty() {
        "无（空对象，或只传了 intent）".to_string()
    } else {
        provided.join(", ")
    };
    // 延迟工具首轮失败时完整 schema 还没装载，模型只看得到索引里的一句
    // 用途。核心层的前置闸门又发生在执行器装载之前，因此这里必须把字段
    // 形状直接交给模型，否则「对照 JSON Schema」和装载提示都拿不到。
    let spec_text = if spec.is_empty() {
        "（延迟工具首轮装载前暂无完整 schema）".to_string()
    } else {
        spec.to_string()
    };
    let first_use_hint = if spec.is_empty() {
        ""
    } else {
        " 这是延迟工具首次装载前的校验；正确参数形态已列在上方，请照字段名重发，勿再猜别名。"
    };
    format!(
        "【系统提示】工具调用 \"{name}\" 未执行：参数校验失败，缺少必填字段（{}）。\
         这不是传输截断——参数 JSON 是完整的，问题是字段名写错或漏填：你这次提供的字段是（{}）。\
         请严格按以下字段名重发，不要凭猜测写别名：{}。\
         重新发起时一次只调用 1 个工具，不要原样重发上一组参数。{}",
        missing.join(", "),
        provided_text,
        spec_text,
        first_use_hint
    )
}

impl AgentLoop {
    /// 本批工具调用是否全部为 Plan Mode 允许执行的只读工具
    ///
    /// 空批次返回 false（交由上层按“无可执行调用”处理），避免误判后静默跳过。
    pub(super) fn plan_mode_batch_all_readonly(tool_calls: &[ToolCall]) -> bool {
        !tool_calls.is_empty()
            && tool_calls
                .iter()
                .all(|tc| PLAN_MODE_READONLY_TOOLS.contains(&tc.function.name.as_str()))
    }

    /// 判断上次推理使用的模型是否是 GPT reasoning model
    ///
    /// GPT reasoning models（gpt-5*、o1*、o3*、o4*）可能合法地以 reasoning 结束 step
    /// 而无单独的 text part。此方法用于 `classify_assistant_step` 区分 ThinkOnly 和 Final。
    /// 参考 MiMo-Code 5a19a94。
    pub(super) fn is_gpt_reasoning_model(&self) -> bool {
        let model = match &self.last_inference_model {
            Some(m) => m,
            None => return false,
        };
        let lower = model.to_lowercase();
        // GPT-5 系列（gpt-5、gpt-5-mini、gpt-5.4 等）和 o 系列 reasoning models（o1/o3/o4）
        // 注意：gpt-4 / gpt-3.5 不是 reasoning model，不做特殊处理
        lower.starts_with("gpt-5")
            || lower.starts_with("o1")
            || lower.starts_with("o3")
            || lower.starts_with("o4")
    }

    /// 检测错误信息是否为上下文超限错误
    ///
    /// v1.0.414：委托 `sinocode_models::overflow_detect`（对标 Pi overflow.ts）：
    /// - 精确正则覆盖 30+ 种 provider 模式（Anthropic/OpenAI/Google/xAI/Groq/
    ///   OpenRouter/Together/llama.cpp/Copilot/MiniMax/Kimi/Mistral/z.ai/DS4/
    ///   Qwen/Ollama/Cerebras + 中文标记）；
    /// - 限流类文案（rate limit / too many requests / throttling）即使含
    ///   "too many tokens" 字样也排除，不再误触 compact-and-retry；
    /// - 裸 "too long" 收窄为必须共现 token/context/prompt/input 等语义词，
    ///   "audio too long" / "waited too long" 不再误判。
    ///
    /// 静默 overflow（成功响应但 usage 超窗）与 MiMo length 零输出的检测在
    /// 推理收尾处用 `overflow_detect::is_context_overflow` 综合判定。
    pub(super) fn is_context_limit_error(err_str: &str) -> bool {
        sinocode_models::overflow_detect::is_context_overflow_message(err_str)
    }

    /// v1.0.414：计算消息列表头部「每轮装配注入段」的词法 token——
    /// 与 BuildingPrompt 的装配/剥离规则严格镜像：开头连续 system
    /// （静态/半动态/动态三段）→ 连续 name=fewshot 示例 → 至多一条
    /// session-context envelope（user）。其余消息视为真实对话历史。
    pub(super) fn injected_prefix_tokens(messages: &[ChatMessage]) -> usize {
        let mut total = 0usize;
        let mut i = 0usize;
        while i < messages.len() && messages[i].role == "system" {
            total += crate::token_counter::count_chat_message_tokens(&messages[i]);
            i += 1;
        }
        while i < messages.len() && messages[i].name.as_deref() == Some("fewshot") {
            total += crate::token_counter::count_chat_message_tokens(&messages[i]);
            i += 1;
        }
        if i < messages.len() {
            let is_envelope = match &messages[i].content {
                sinocode_models::types::MessageContent::Text(s) => {
                    crate::session_context::is_content(s)
                }
                _ => false,
            };
            if is_envelope {
                total += crate::token_counter::count_chat_message_tokens(&messages[i]);
            }
        }
        total
    }

    /// v1.0.414：以本轮真实 API usage 为刚入列（messages 末尾）的 assistant
    /// 消息构建上下文 token 锚点（对标 Pi `estimate.ts` 的 estimateContextTokens）。
    ///
    /// 两条推理路径（流式 infer_stream / 非流式 step_infer）的 usage 就绪
    /// 时机不同，统一在「assistant 入列之后」调用：本方法同时读末尾消息与
    /// `last_inference_usage`，末尾非 assistant 或 usage 缺失/全零时返回 None。
    /// 输入取账单口径（`billable_input_tokens`：Anthropic 含缓存读+创建，
    /// 其余 provider 的 prompt_tokens 已含缓存命中），加 completion_tokens，
    /// 再扣除建立时刻头部注入段（此时 messages 为装配后形态）。
    pub(super) fn last_usage_token_anchor(
        &self,
    ) -> Option<crate::token_counter::ContextTokenAnchor> {
        let usage = self.last_inference_usage.as_ref()?;
        let msg = self.messages.last()?;
        if msg.role != "assistant" {
            return None;
        }
        let input = usage.billable_input_tokens(self.provider.provider_type());
        if input == 0 && usage.completion_tokens == 0 {
            return None;
        }
        let overhead = Self::injected_prefix_tokens(&self.messages);
        Some(crate::token_counter::ContextTokenAnchor::new(
            msg, usage, input, overhead,
        ))
    }

    /// v1.0.414：当前上下文 token 估算——锚点优先（真实 usage + 尾部增量），
    /// 锚点失配/缺失时由 `estimate_context_tokens` 自动回退全量词法路径。
    pub(super) fn current_context_token_estimate(&self) -> usize {
        let overhead = Self::injected_prefix_tokens(&self.messages);
        crate::token_counter::estimate_context_tokens(
            &self.messages,
            self.state.token_anchor.as_ref(),
            overhead,
        )
    }

    /// 当前上下文的完整计量快照（诊断/`/context` 用；不在每轮热路径调用）
    ///
    /// 与 `current_context_token_estimate` 同口径，额外给出每条消息的词法估算，
    /// 让 `/context` 能指出最大消耗者；热路径仍只取总量，避免 Vec 分配。
    pub fn measure_context(&self) -> crate::token_counter::TokenMeasurement {
        let overhead = Self::injected_prefix_tokens(&self.messages);
        crate::token_counter::measure_context(
            &self.messages,
            self.state.token_anchor.as_ref(),
            overhead,
        )
    }

    /// v1.0.414：前缀发生结构性变更（压缩成功 / message_rewind / 历史重建）
    /// 后失效 token 锚点；指纹失配本身是第二道保险，这里宁错杀。
    pub(super) fn invalidate_token_anchor(&mut self) {
        if self.state.token_anchor.is_some() {
            self.state.token_anchor = None;
        }
    }

    /// 工具名规范化（对标 MiMo-Code 的 ToolCompat.resolveName）
    ///
    /// 模型有时会返回大小写或分隔符不同的工具名（如 `WriteFile` vs `write_file`，
    /// `list-files` vs `list_files`）。此方法尝试匹配已注册的工具名。
    ///
    /// JC-IDEA-005 先做别名映射（处理 `functions.`
    /// 前缀、Claude Code 别名、Anthropic OAuth PascalCase 名），再做三级模糊匹配。
    ///
    /// 四级匹配：别名映射 → 精确 → 大小写不敏感 → canonical（忽略分隔符和大小写）
    pub(super) fn resolve_tool_name(&self, requested: &str) -> String {
        // 快路径：模型绝大多数时候原样返回注册名，直接查表命中即返回，
        // 免去每次调用重建全量名字列表（Vec<String>）与后续 lowercase 分配。
        // 这一步每轮每个工具调用都会执行，属于纯可避免开销。
        if requested.is_empty() {
            return String::new();
        }
        if self.executor.registry().get(requested).is_some() {
            return requested.to_string();
        }

        let registered: Vec<String> = self.executor.registry().names();

        // 0. JC-IDEA-005：别名映射（functions. 前缀剥离 + Claude Code/OAuth 别名）
        let resolved = sinocode_tools::types::resolve_tool_name(requested);
        if resolved != requested && registered.iter().any(|n| n == resolved) {
            debug!("工具名规范化: {} → {}（别名映射）", requested, resolved);
            return resolved.to_string();
        }

        // 1. 精确匹配
        if registered.iter().any(|n| n == requested) {
            return requested.to_string();
        }

        // 2. 大小写不敏感匹配
        let requested_lower = requested.to_lowercase();
        for n in &registered {
            if n.to_lowercase() == requested_lower {
                debug!("工具名规范化: {} → {}（大小写不敏感）", requested, n);
                return n.clone();
            }
        }

        // 3. canonical 匹配（忽略 -, _, 空格，转小写）
        let canonical = |s: &str| -> String {
            s.to_lowercase()
                .chars()
                .filter(|c| *c != '-' && *c != '_' && *c != ' ')
                .collect()
        };
        let requested_canonical = canonical(requested);
        for n in &registered {
            if canonical(n) == requested_canonical {
                debug!("工具名规范化: {} → {}（canonical 匹配）", requested, n);
                return n.clone();
            }
        }

        // 未找到匹配，返回原名（将触发 ToolNotFound → InvalidTool 兜底）
        requested.to_string()
    }

    /// 检查工具名是否已注册（内置工具）
    /// MCP 工具的检查在 execute_mcp_tool 中处理
    pub(super) fn is_tool_registered(&self, tool_name: &str) -> bool {
        self.executor.registry().get(tool_name).is_some()
    }

    /// 根据权限模式与「自动审批低风险」开关计算工具执行的审批阈值。
    ///
    /// **委托到执行器**（`sinocode_tools::executor::approval_threshold`）：宿主
    /// 审批条与 `script` 内嵌套调用必须用同一条规则——两套阈值一旦漂移，就会
    /// 出现「直调要审批、脚本内不审批直接执行」的绕过（S1，已实证）。
    /// 各档语义与「用 min 而非 max」的历史教训见该函数文档。
    pub fn approval_threshold(mode: &str, auto_approve_low_risk: bool) -> RiskLevel {
        sinocode_tools::executor::approval_threshold(mode, auto_approve_low_risk)
    }

    /// 计算一批工具的放行能力（判定权在执行器，界面只负责呈现）
    ///
    /// 两个按键各问执行器一句：「允许」能不能解开这次拒绝
    /// （`grant_can_unblock`）、「按路径放行」有没有目标路径
    /// （`path_grant_target`）。
    /// 危险命令、受保护文件、沙箱越界、路径遍历、deny 规则排在授权短路**之前**，
    /// 这类拒绝即使用户点了「允许」也仍会被拒。界面自己猜就是亮假按钮。
    ///
    /// 与 `tools` 同序返回，长度一致。
    pub(super) fn permission_grants(&self, tools: &[(String, String)]) -> Vec<PermissionGrant> {
        tools
            .iter()
            .map(|(name, args_json)| {
                let args: serde_json::Value =
                    serde_json::from_str(args_json).unwrap_or_else(|_| serde_json::json!({}));
                PermissionGrant {
                    can_grant: self.executor.grant_can_unblock(name, &args),
                    path_target: self.executor.path_grant_target(&args),
                }
            })
            .collect()
    }

    /// 注入一条「完全相同工具调用连续重复」的模型可见自纠偏提示（限次）。
    ///
    /// 对标 ZCode `repeated_tool_call` 与 DSH `repeat-tool-reminder`：重复首先是
    /// 发给模型的信号，而不是只弹给用户的审批框。全权模式下 Agent 层 doom_loop
    /// 会静默放行，执行器层拒绝则走 WaitingApproval——两条路径都必须补这条提示，
    /// 否则模型始终拿不到「你在原样重复」的可读信息。
    ///
    /// 配额由 [`MAX_REPEAT_TOOL_ADVISORIES`] 封顶、阶段由
    /// `repeat_tool_advisory_count` 承载；`run_turn` 开始时归零（对齐
    /// ZCode「新用户输入重置 streak」）。
    pub(super) async fn emit_repeat_tool_advisory(&mut self, tool_name: &str, repeat_count: usize) {
        if tool_name.is_empty() || self.repeat_tool_advisory_count >= MAX_REPEAT_TOOL_ADVISORIES {
            return;
        }
        let stage = self.repeat_tool_advisory_count as u8;
        let reminder = build_repeat_tool_reminder(stage, tool_name, repeat_count);
        self.push_guard_nudge(reminder);
        self.repeat_tool_advisory_count += 1;
    }

    /// 解析模型输出，判断是工具调用还是最终回复。
    /// 如果工具需要审批，根据风险等级和配置决定是否进入 WaitingApproval 状态。
    ///
    /// 在 Plan Mode 下，工具调用不会立即执行，而是记录为计划步骤，
    /// 推理完成后生成计划文件，等待用户审批。
    pub(super) async fn step_decide(&mut self) -> CoreResult<()> {
        trace!("步骤: 决策");

        // ── doom_loop 检测（对标 MiMo-Code DOOM_LOOP_THRESHOLD）──
        // 检测到连续相同工具调用达到阈值时，弹出权限对话框让用户决定是否继续，
        // 而非仅注入策略提示。用户批准则继续执行，拒绝则注入策略调整提示。
        // ── FAIL-FLAIL 守卫：只读工具对同一目标反复"重读-重推"打转检测 ──
        // 既有 doom_loop 只认【连续完全相同的工具签名】，模型换一下参数/换一个工具即可绕过。
        // 实测会把同一文件重读 13 次仍在反复数 25/26 列：42 次迭代、260 万 token 都耗在
        // "再读一次、再推导一次"上。此处放宽判定：自最近一次文件改动以来，同一【只读目标】
        // 被重复只读 ≥ READ_ONLY_CHURN_THRESHOLD 次即注入收敛提示（仅提示、不强停、可恢复），
        // 让模型基于已有信息直接修改或结案，而不是无限重读重推。
        //
        // 计数口径修正（v1.0.331）：
        // ① 窗口由 10 扩到 RECENT_TOOL_SIGNATURE_WINDOW(24)——实测读 40+ 文件的场景下，
        //    同一目标的重读签名会被其他文件的签名挤出 10 条窗口，检测永不触发；
        // ② 不再用"窗口内出现过任何一个写工具就整体放弃检测"这种一刀切抑制，改为遇到写
        //    操作就清空计数：只惩罚"自最近一次改动之后"的重复只读，既能拦住打转，也不会
        //    把"改一点、读一点"的正常交替误判成打转。
        // 读取框架自己的后台命令日志（`.sinocode/background/bg-N.log`）是官方引导的
        // 进度轮询，日志本身随进程推进而增长，不算「同一只读目标反复重读」或
        // 「相同参数循环」。2026-12-06 00:08 会话：轮询 bg-1.log 第 3 次即触发
        // 自纠偏提示（第 6 次还会撞 churn），而模型只是在等长编译完成。
        let background_log_poll = self
            .last_inference_tool_calls
            .as_deref()
            .is_some_and(is_background_log_poll);
        if !background_log_poll {
            let signatures: Vec<String> =
                self.state.recent_tool_signatures.iter().cloned().collect();
            let churn = find_readonly_churn(&signatures, |name| self.is_readonly_tool(name));
            if let Some((target, cnt)) = churn {
                // churn 返回的 target 已由 find_readonly_churn 剥掉区分参数指纹，
                // 是可读的归一化目标路径/命令，可直接用于日志与给模型的提示。
                let display_target = target.as_str();
                warn!(
                    "检测到只读重读打转：目标 '{}' 自最近一次文件改动以来被反复只读 {} 次，注入收敛提示",
                    display_target, cnt
                );
                let hint = format!(
                    "（系统提示）你已连续多次只读/调查同一目标「{}」，却始终没有实际文件改动。\
                     请停止重复读取与重复推导，直接基于已有信息做出决定：\
                     要么立即修改文件推进任务，要么明确输出最终结论并结束。",
                    display_target
                );
                self.push_guard_nudge(hint);
                // 清空窗口，避免每轮都重复注入同一提示
                self.state.recent_tool_signatures.clear();
            }
        }

        if !background_log_poll
            && self.state.recent_tool_signatures.len() >= self.state.loop_detection_threshold
        {
            let recent = &self.state.recent_tool_signatures;
            if let Some(last) = recent.back() {
                let repeat_count = recent
                    .iter()
                    .rev()
                    .take_while(|s| s.as_str() == last.as_str())
                    .count();
                if repeat_count >= self.state.loop_detection_threshold {
                    warn!(
                        "检测到工具调用循环 (doom_loop): {} 重复 {} 次",
                        last, repeat_count
                    );
                    let repeat_tool = last
                        .split_once(':')
                        .map(|(name, _)| name)
                        .unwrap_or(last.as_str())
                        .to_string();

                    // 取出当前工具调用，准备弹出权限对话框
                    let loop_tool_calls = self.last_inference_tool_calls.take().unwrap_or_default();

                    if !loop_tool_calls.is_empty() {
                        let is_full_permission_mode = {
                            let permission_mode = self
                                .executor
                                .context()
                                .permission_mode
                                .read()
                                .unwrap_or_else(|e| e.into_inner());
                            permission_mode.as_str() == "full"
                        };

                        if is_full_permission_mode {
                            info!("全权模式下自动批准 doom_loop 继续");
                            // 全权模式不会进入 run_loop 的 WaitingApproval 分支，
                            // 这里是唯一能补「自纠偏提示」的时机（对标 ZCode/DSH）。
                            self.emit_repeat_tool_advisory(&repeat_tool, repeat_count)
                                .await;
                            self.state.recent_tool_signatures.clear();
                            self.state.loop_detection_count = 0;
                            self.state.failed_approaches.clear();
                            self.executor.clear_doom_loop_history().await;

                            // 全权模式下本轮自动放行：approve_once 守卫与人工批准的
                            // 「本次允许」走同一份机制，step_execute 结束时 drop 撤销
                            // （R16-DEEP-041 的生命周期由守卫承载）。
                            for tc in &loop_tool_calls {
                                let name = tc.function.name.clone();
                                self.approval_grants
                                    .push(self.executor.approve_once(&name, None));
                            }

                            self.pending_tool_calls = loop_tool_calls;
                            // 直接转入 Executing 状态（不能调用 handle_event(UserApproved)，
                            // 因为当前状态是 Deciding 而非 WaitingApproval）
                            self.transition_to(AgentState::Executing, None);
                            return Ok(());
                        }

                        self.pending_doom_loop = true;
                        self.pending_tool_calls = loop_tool_calls.clone();

                        let permission_infos: Vec<(String, String, String)> = loop_tool_calls
                            .iter()
                            .map(|tc| {
                                (
                                    tc.function.name.clone(),
                                    format!(
                                        "doom_loop: 工具 '{}' 已连续重复调用 {} 次，是否允许继续？",
                                        tc.function.name, repeat_count
                                    ),
                                    tc.function.arguments.clone(),
                                )
                            })
                            .collect();

                        // 放行能力由执行器判定（界面据此门控按钮）
                        let grant_targets: Vec<(String, String)> = loop_tool_calls
                            .iter()
                            .map(|tc| (tc.function.name.clone(), tc.function.arguments.clone()))
                            .collect();
                        let grants = self.permission_grants(&grant_targets);

                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::PermissionRequired {
                                tools: permission_infos,
                                grants,
                            })
                            .await;

                        self.transition_to(AgentState::WaitingApproval, None);
                        return Ok(());
                    } else {
                        // 没有工具调用（可能是纯文本循环），回退到策略提示
                        self.state.loop_detection_count += 1;
                        self.state
                            .failed_approaches
                            .push(format!("重复调用: {}", last));
                        // R17-DEEP-002: 限制 failed_approaches 长度，防止无界增长
                        if self.state.failed_approaches.len() > 5 {
                            self.state.failed_approaches.remove(0);
                        }
                        self.state.recent_tool_signatures.clear();
                        let strategy_hint = generate_strategy_hint(&self.state.failed_approaches);
                        self.messages.push(ChatMessage::system(&strategy_hint));
                    }
                }
            }
        }

        let mut tool_calls = self.last_inference_tool_calls.take().unwrap_or_default();
        let mut content = self.last_inference_content.take().unwrap_or_default();
        let finish_reason = self.last_finish_reason.take();

        // ── v1.0.414（对标 Pi failToolCallsFromTruncatedMessage）──────────────
        // finish_reason=length 截断时，流式工具参数经 best-effort JSON salvage
        // 后可能「能解析却静默缺参」，同批调用无论看似是否完整一律不得执行：
        // 保留 assistant.tool_calls，为每个调用补配对的失败 tool 结果，直接回
        // BuildingPrompt 让模型以更少/更小的调用重发。stop_sequence 不在此列
        // （命中配置的停止串是协议内正常结束，参数未被长度切断）。
        let arguments_invalid =
            sinocode_models::overflow_detect::is_tool_arguments_invalid(finish_reason.as_deref());
        if !tool_calls.is_empty()
            && (sinocode_models::overflow_detect::is_output_truncated_stop(
                finish_reason.as_deref(),
            ) || arguments_invalid)
        {
            let total = tool_calls.len();
            // 工具参数截断是比「输出长度上限」更精确的归因：参数在流式传输中
            // 断在半截 JSON，旧 repair 会把它补成合法却缺参的对象继续执行。
            // 给模型一个**不同于**"content is a required property"的明确信号，
            // 才能打断「原样重发同一组坏参数」的死循环（session_202611042048359350000
            // 里连续 47 次）。
            let arguments_truncated = finish_reason.as_deref() == Some("tool_arguments_truncated");
            warn!(
                "工具批次被拦截（finish_reason={:?}，参数截断={}，参数无效={}），同批 {} 个工具调用全部失败化、均不执行",
                finish_reason, arguments_truncated, arguments_invalid, total
            );
            let snapshot: Vec<(String, String, String)> = tool_calls
                .iter()
                .map(|tc| {
                    (
                        tc.id.clone(),
                        tc.function.name.clone(),
                        tc.function.arguments.clone(),
                    )
                })
                .collect();
            for (id, name, raw) in &snapshot {
                let schema = self.executor.registry().get(name).map(|t| t.parameters);
                let spec = format_param_spec(schema.as_ref());
                let missing: Vec<String> = serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .map(|v| {
                        let normalized = sinocode_tools::normalize_tool_args(name, &v).unwrap_or(v);
                        self.missing_business_required_params(name, &normalized)
                    })
                    .unwrap_or_default();
                let structurally_broken =
                    sinocode_models::types::check_finished_tool_arguments(raw).is_err();
                let short_reason = if (arguments_truncated || arguments_invalid)
                    && !structurally_broken
                    && !missing.is_empty()
                {
                    // 合法 JSON 缺字段：明确告诉模型是字段名问题，别再笼统说
                    // 「为空、不完整」——它据此反复原样重发（wait_agent 实测）。
                    format!(
                        "工具 {name} 参数校验失败：缺少必填字段（{}），未执行",
                        missing.join(", ")
                    )
                } else if (arguments_truncated || arguments_invalid) && !structurally_broken {
                    format!("工具 {name} 因同批其它调用参数异常未执行")
                } else if arguments_truncated {
                    format!("工具 {name} 的参数在流式传输中被截断，未执行")
                } else {
                    format!("响应在输出长度上限处被截断，参数可能不完整，工具 {name} 未执行")
                };
                self.emit_tool_finished_failed(id, name, short_reason, true)
                    .await;
                let feedback = if arguments_truncated || arguments_invalid {
                    // 反馈由 invalid_arguments_feedback 按原始 arguments 分流：
                    // 结构性截断说「没传完」，合法 JSON 缺字段则直接点名正确字段名。
                    // 旧文案让模型「对照 JSON Schema」——延迟工具的 schema 此时
                    // 并不在模型可见清单里，等于给了条无法执行的指令（wait_agent 实测）。
                    let mut f = invalid_arguments_feedback(name, raw, &missing, &spec);
                    f.push_str(&format!(
                        " 本批共 {total} 个调用因此整批未执行，请勿假设任何调用已经生效。"
                    ));
                    f
                } else {
                    format!(
                        "【系统提示】工具调用 \"{name}\" 未执行：上一轮响应命中输出长度上限（finish_reason=length），\
 同批共 {total} 个调用的参数都可能被截断（即使 JSON 看似完整也可能静默缺参），因此本批全部未执行，\
 请勿假设任何调用已经生效。请重新发起：① 一次只发最关键的调用、减少同批数量；\
 ② 大段内容先用 edit_file（content 参数）落盘而不是塞进参数；③ 确保参数完整后再提交。"
                    )
                };
                self.messages.push(ChatMessage::tool_result(id, &feedback));
            }
            self.transition_to(AgentState::BuildingPrompt, None);
            return Ok(());
        }

        // ── 过滤截断响应中的无效工具调用──
        // finish_reason=max_tokens 时，模型可能产生 null/空参数的损坏工具调用。
        // 丢弃这些无效调用，避免执行失败。
        Self::filter_truncated_tool_calls(&mut tool_calls, &finish_reason);

        // ── 恢复文本包裹的工具调用──
        // 某些 provider（OpenRouter/Kimi/Mistral）把工具调用包在纯文本里输出，
        // 当 tool_calls 为空时尝试从 content 中解析出工具调用。
        Self::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);

        // ── 占位命令熔断（2026-12-26 17:55 会话事故）──────────────────────
        // 弱模型（thinking low）在 reasoning 里每轮正确写「停止占位、直接按名
        // 调用 memory_search」，下一轮却又发 `echo noop/skip/placeholder` 占位：
        // 60 次占位 0 次真实调用。doom_loop 只认完全相同签名（占位文本每轮
        // 不同）、churn 按 `echo X` 区分目标、低产出被换措辞的「新推理」每轮
        // 归零——三层守卫全部失效。这里按「整批都是占位」语义熔断：连续第
        // PLACEHOLDER_FUSE_ROUNDS 轮起拒绝执行，回执直接点名模型宣称要调用
        // 的工具（从 intent/正文提取、注册表含延迟池核实）并附完整参数说明，
        // 把「下一条直接调用 X」变成可执行的指令而不是又一句口号。
        if is_placeholder_round(&tool_calls) {
            self.placeholder_round_streak += 1;
        } else if !tool_calls.is_empty() {
            self.placeholder_round_streak = 0;
        }
        if self.placeholder_round_streak >= PLACEHOLDER_FUSE_ROUNDS {
            let rounds = self.placeholder_round_streak;
            // 从占位调用的 intent 与本轮正文里提取「宣称要调用的工具名」：
            // 只认注册表（含延迟池 / MCP 目录）真实存在的名字，避免把
            // 「memory」「tools」这类普通词误报成工具。
            let mut announcement = String::new();
            for tc in &tool_calls {
                if let Ok(args) = serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                {
                    if let Some(intent) = args.get("intent").and_then(|v| v.as_str()) {
                        announcement.push_str(intent);
                        announcement.push('\n');
                    }
                }
            }
            announcement.push_str(&content);
            let mut announced: Vec<(String, String)> = Vec::new();
            // 先按「非名字字符」切词；每个词再按 `:` 拆出前缀候选——MCP 工具名
            // 可能形如 `server:tool`（整词优先查），而中文正文里的
            // 「调用:memory_search」也会落在同一词里，冒号前缀必须剥掉再查，
            // 否则最常见的宣称写法反而提取不到。
            for word in announcement.split(|c: char| {
                !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' || c == ':')
            }) {
                let word = word.trim_matches(|c| c == '-' || c == '.');
                if word.is_empty() {
                    continue;
                }
                let mut candidates: Vec<&str> = vec![word];
                candidates.extend(word.split(':').filter(|part| !part.is_empty()));
                for token in candidates {
                    let token = token.trim_matches(|c| c == '-' || c == '.');
                    if token.len() < 4 || announced.iter().any(|(n, _)| n == token) {
                        continue;
                    }
                    if let Some(tool) = self.executor.registry().get(token) {
                        let spec = format_param_spec(Some(&tool.parameters));
                        announced.push((token.to_string(), spec));
                    }
                }
                if announced.len() >= 4 {
                    break;
                }
            }
            warn!(
                "占位命令熔断：连续 {} 轮整批占位（宣称调用 {:?}），本批 {} 个占位调用全部拒绝",
                rounds,
                announced
                    .iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>(),
                tool_calls.len()
            );
            let feedback = build_placeholder_fuse_feedback(rounds, &announced);
            for tc in &tool_calls {
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::ToolCallStarted {
                        call_id: tc.id.clone(),
                        tool_name: tc.function.name.clone(),
                        arguments: tc.function.arguments.clone(),
                    })
                    .await;
                self.emit_tool_finished_failed(
                    &tc.id,
                    &tc.function.name,
                    format!("占位命令已连续 {rounds} 轮，未执行；请直接调用真实工具或收尾"),
                    true,
                )
                .await;
                self.messages
                    .push(ChatMessage::tool_result(&tc.id, &feedback));
            }
            // 与 Plan Mode 记录分支同口径：不经 ToolExecutionComplete 事件
            // 直接回 BuildingPrompt 时必须手动计一次迭代，否则 max_iterations
            // 对占位熔断循环失效（模型持续占位时可无限烧轮次）。
            self.state.iteration += 1;
            self.transition_to(AgentState::BuildingPrompt, None);
            return Ok(());
        }

        // ── 参数为空/缺必填字段的调用前置拦截（v1.0.557）──
        //
        // 【为什么必须放在这里】此前的参数完整性闸门只内联在
        // `stream_inference::collect_stream` 收尾，也就是**只有流式路径**才拦。
        // 但 `step_infer` 有三个收口：流式、`try_stream_inference` 的非流式回退、
        // 以及 `try_route_non_stream_inference` 的路由非流式回退——后两条完全
        // 绕过闸门。`step_decide` 是三者唯一的汇聚点，放在这里才能保证
        // 无论网关怎么答都拦得住。
        //
        // 【会话实证】session_202611062313529260001（2026-11-06 23:32，本机
        // 安装版 1.0.555）走网关非流式回退：模型连续 6 次调用 `write_file`，
        // arguments 均为空对象 `{}`，全部直达执行器，每次只被
        // `"content" is a required property` 这一**症状级**错误挡回；模型自己在
        // reasoning 里三次写下「我每次调用都没传 content…这次认真写」，随后又发出
        // `{}`——症状错误既不告诉它「参数整段是空的」，也不留任何诊断。
        //
        // 【为什么不整批失败】整批作废会连带丢弃同批里参数完好的合法调用。
        // 这里逐调用判定：缺必填字段的那条补失败回执并剔除，其余照常执行。
        // 只有全部被剔除时才回到 BuildingPrompt 让模型重发。
        let before_reject = tool_calls.len();
        let mut rejected: Vec<(String, String, Vec<String>, String)> = Vec::new();
        let mut kept: Vec<ToolCall> = Vec::with_capacity(before_reject);
        for tc in tool_calls.drain(..) {
            let raw = tc.function.arguments.trim();
            let parsed: Option<serde_json::Value> = serde_json::from_str(raw).ok();
            let normalized = if raw == "{}" {
                None
            } else {
                parsed
                    .as_ref()
                    .and_then(|value| sinocode_tools::normalize_tool_args(&tc.function.name, value))
            };
            let missing: Vec<String> = self
                .executor
                .registry()
                .get(&tc.function.name)
                .and_then(|tool| tool.parameters.get("required").cloned())
                .and_then(|r| r.as_array().cloned())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                // intent 是框架注入的展示字段，不是业务参数：活跃工具的 schema
                // 都被 `tool_to_definition` 追加过它，漏填不能算丢参。
                .filter(|key| key != "intent")
                .filter(|key| {
                    normalized
                        .as_ref()
                        .or(parsed.as_ref())
                        .and_then(|value| value.as_object())
                        .map(|obj| !obj.contains_key(key.as_str()))
                        .unwrap_or(false)
                })
                .collect();
            if missing.is_empty() {
                // 前置闸门必须把归一后的参数继续往下传，否则执行器虽然认识
                // 别名，却永远拿不到调用机会（session_202611292108397500000）。
                let mut kept_call = tc;
                if let Some(value) = normalized {
                    kept_call.function.arguments = value.to_string();
                }
                kept.push(kept_call);
            } else {
                rejected.push((
                    tc.id.clone(),
                    tc.function.name.clone(),
                    missing,
                    raw.to_string(),
                ));
            }
        }
        tool_calls = kept;
        for (id, name, missing, raw) in &rejected {
            warn!(
                "工具 '{}'（{}）参数缺少必填字段 {:?}，已拦截并回执",
                name, id, missing
            );
            // 先发 Started 再发配对的 Finished：前端按 Started 建卡片、
            // 按 Finished 停转圈，只发后者会让卡片永久转圈（v1.0.384 契约）。
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ToolCallStarted {
                    call_id: id.clone(),
                    tool_name: name.clone(),
                    arguments: String::new(),
                })
                .await;
            let short_reason = format!(
                "工具 {name} 的参数缺少必填字段（{}），未执行",
                missing.join(", ")
            );
            self.emit_tool_finished_failed(id, name, short_reason, true)
                .await;
            let schema = self.executor.registry().get(name).map(|t| t.parameters);
            let spec = format_param_spec(schema.as_ref());
            let feedback = invalid_arguments_feedback(name, raw, missing, &spec);
            self.messages.push(ChatMessage::tool_result(id, &feedback));
        }
        if tool_calls.is_empty() && before_reject > 0 {
            // 全批坏调用：已逐条回执，让模型据此重发。
            self.transition_to(AgentState::BuildingPrompt, None);
            return Ok(());
        }

        // ── 步骤分类（对标 MiMo-Code classifyAssistantStep）──
        // 根据 finish_reason 和内容判断下一步行为，避免 think-only/empty
        // 响应被误判为最终回复导致任务过早终止。
        let classification = self.classify_assistant_step(&tool_calls, &content, &finish_reason);
        if matches!(&classification, StepClassification::Continue) {
            self.state.think_only_retries = 0;
        }

        // 持久化步骤分类决策，支持事后回溯
        if let Some(sid) = &self.session_id {
            let (dtype, trigger, description) = match &classification {
                StepClassification::Final => (
                    crate::decision_journal::DecisionType::Final,
                    format!("finish_reason={:?}", finish_reason),
                    "模型返回最终回复".to_string(),
                ),
                StepClassification::Continue => (
                    crate::decision_journal::DecisionType::Continue,
                    format!("tool_calls={}", tool_calls.len()),
                    format!("继续执行 {} 个工具调用", tool_calls.len()),
                ),
                StepClassification::TextToolCall => (
                    crate::decision_journal::DecisionType::TextToolCall,
                    "text_contains_tool_call".to_string(),
                    "模型用文字描述工具调用而非使用 API".to_string(),
                ),
                StepClassification::ThinkOnly => (
                    crate::decision_journal::DecisionType::ThinkOnly,
                    "content_is_thinking_only".to_string(),
                    "模型仅返回思考内容".to_string(),
                ),
                StepClassification::Invalid => (
                    crate::decision_journal::DecisionType::Invalid,
                    "empty_response".to_string(),
                    "模型返回空响应".to_string(),
                ),
                StepClassification::Filtered => (
                    crate::decision_journal::DecisionType::Filtered,
                    "finish_reason=content_filter".to_string(),
                    "模型输出被内容过滤".to_string(),
                ),
                StepClassification::Failed(reason) => (
                    crate::decision_journal::DecisionType::Failed,
                    "finish_reason=error".to_string(),
                    format!("模型返回错误: {}", reason),
                ),
            };
            crate::decision_journal::record(sid, dtype, trigger, description, self.state.iteration);
        }

        // 只在自主循环模式下做 auto-continuation（单轮对话直接返回）
        if self.config.max_iterations > 1 {
            match &classification {
                StepClassification::ThinkOnly => {
                    let reasoning_only =
                        content.trim().is_empty() && self.last_inference_had_thinking;
                    // 纯思考轮先判「有没有推理进展」：只认**文本复述**。
                    // 用户规则（2026-12-17）：纯思考只要有思考的推进就不算空转，
                    // 只有无效地反复思考才算。因此不再把「以行动意图收尾」
                    // （Let me dispatch / I need to ...）当成停滞——那可能是
                    // 强模型在长推理后马上要发起调用；真正重复的方案会被
                    // `think_only_repeat_streak` 的 8-gram/字符分布判据识别。
                    // 同时不把「推理很长」本身当作停滞：大规模代码审查本来
                    // 就需要多轮长推理，不能因为暂时没调用工具就判失败。
                    let repeat_streak = if reasoning_only {
                        think_only_repeat_streak(&self.messages)
                    } else {
                        0
                    };
                    let current_reasoning = self
                        .messages
                        .iter()
                        .rev()
                        .find(|m| m.role == "assistant")
                        .and_then(|m| m.reasoning_content.as_deref())
                        .unwrap_or_default();
                    let planning_like = !current_reasoning.is_empty()
                        && (Self::starts_with_task_intent(current_reasoning)
                            || Self::reasoning_has_pending_action_tail(current_reasoning));
                    if reasoning_only
                        && think_only_current_has_reasoning(&self.messages)
                        && repeat_streak == 0
                    {
                        // 有推理进展（或本轮的上一轮不是纯思考）：开启一个新的
                        // 连续计数周期。计为 1 而不是 0——本轮本身就是新周期的
                        // 第 1 轮，否则第一轮纯思考永远不计数，4/13 的阈值会整体
                        // 后移一轮，达不到用户要求的「第 4 次开始提醒、第 13 次
                        // 终止」。
                        //
                        // 还要求历史里确有推理文本：`last_inference_had_thinking`
                        // 可能为 true 而思考并未落进消息历史。此时 repeat_streak
                        // 必然是 0，若据此重置，计数永远停在 1，13 轮上限失效。
                        if self.state.think_only_retries > 0 {
                            info!(
                                "纯思考轮出现新增推理内容，重置 Think-only 连续计数（此前 {}）",
                                self.state.think_only_retries
                            );
                        }
                        self.state.think_only_retries = 1;
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }

                    let retry_number = self.state.think_only_retries.saturating_add(1);
                    if retry_number >= THINK_ONLY_HARD_STOP_ROUNDS {
                        // 用户规则（2026-12-17）：第 13 轮不再终止，改为注入强指令；
                        // 只有连续复述到 40 轮（`THINK_ONLY_HARD_STOP_ROUNDS`）才止损，
                        // 且**不自动切换模型**——切换只留给"原模型无法提供服务"与
                        // "连续 64 次无正文迭代"两类原因。
                        warn!(
                            "Think-only 连续 {} 轮无推进（推理反复复述），达到止损上限，终止任务",
                            retry_number
                        );
                        // 不用 repeat_streak 报轮数：它只统计尾部 8 轮窗口，
                        // 实际连续 40 轮时最多报 7，会与主句自相矛盾。
                        let stall_detail = if reasoning_only && repeat_streak > 0 {
                            "，推理内容在反复重复，没有产生新结论".to_string()
                        } else if planning_like {
                            "，推理始终以「即将调用工具」收尾，却从未真正发起调用".to_string()
                        } else {
                            String::new()
                        };
                        let reminder_count =
                            THINK_ONLY_MAX_RECOVERY_RETRIES - THINK_ONLY_FIRST_REMINDER + 1;
                        self.handle_event(AgentEvent::ErrorOccurred(
                            format!(
                                "模型连续 {} 轮未完成响应{stall_detail}（第 {}–{} 轮已静默注入 {} 次递进提醒），任务无法继续。\n\
                                 常见原因：推理没有转化为答复或工具操作，或上下文已偏离任务目标。\n\
                                 建议：把任务拆成更小的步骤重试，或手动更换模型 / 降低思考档位后继续。",
                                retry_number,
                                THINK_ONLY_FIRST_REMINDER,
                                THINK_ONLY_MAX_RECOVERY_RETRIES,
                                reminder_count
                            ),
                        ))
                        .await?;
                        return Ok(());
                    }

                    self.state.think_only_retries = retry_number;
                    if retry_number > THINK_ONLY_MAX_RECOVERY_RETRIES {
                        // 13 轮起：可见强指令，要求必须落地一个动作（调用工具或
                        // 给出结论）；不终止任务、不切换模型。连续复述到
                        // `THINK_ONLY_HARD_STOP_ROUNDS` 才止损。
                        if retry_number == THINK_ONLY_MAX_RECOVERY_RETRIES + 1 {
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::System(format!(
                                    "模型已连续 {} 轮只有思考，已要求其立即落地动作或给出结论（连续 {} 轮仍无动作才会停止）。",
                                    retry_number, THINK_ONLY_HARD_STOP_ROUNDS
                                )))
                                .await;
                        }
                        warn!(
                            "Think-only 连续 {} 轮无推进，注入强制落地指令（止损上限 {} 轮）",
                            retry_number, THINK_ONLY_HARD_STOP_ROUNDS
                        );
                        self.pending_think_only_nudge =
                            Some(think_only_hard_directive(retry_number));
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }
                    // 前 3 轮完全静默（不注入任何提示），给模型足够自由完成
                    // 多轮推理；第 4..12 轮注入逐步升级的内部提示。所有提示都
                    // 走 system 消息，绝不向用户显示黄字。
                    if retry_number >= THINK_ONLY_FIRST_REMINDER {
                        let prompt = if reasoning_only {
                            think_only_action_prompt(retry_number)
                        } else {
                            think_only_recovery_prompt(retry_number, false)
                        };
                        if let Some(prompt) = prompt {
                            if reasoning_only {
                                warn!(
                                    "识别到纯思考连续 {} 轮重复，静默注入第 {} 轮递进提示",
                                    repeat_streak, retry_number
                                );
                            } else {
                                debug!("答复未完成，静默注入第 {} 轮续写提示", retry_number);
                            }
                            // 不写历史：直接 push system 会打断 prompt cache
                            // （CHANGELOG.md:715 实测约 2.2 万 token 重新计费）。
                            // 交给 step_prompt 并入 Tier3 动态后缀，逐轮重建不累积。
                            self.pending_think_only_nudge = Some(prompt.to_string());
                        }
                    }
                    self.transition_to(AgentState::BuildingPrompt, None);
                    return Ok(());
                }
                StepClassification::Invalid => {
                    // 自愈阶段预算：前 3 次普通续跑 → 第 4 次"转变思路" → 后续至多 2 次；
                    // 全部用尽仍为空响应则诚实报错（带具体原因）。
                    const INVALID_NORMAL: u32 = 3;
                    const INVALID_REFRAME_AT: u32 = INVALID_NORMAL + 1;
                    const INVALID_TOTAL: u32 = INVALID_NORMAL + 1 + 2;
                    if self.state.invalid_retries < INVALID_TOTAL {
                        self.state.invalid_retries += 1;
                        if self.state.invalid_retries == INVALID_REFRAME_AT {
                            warn!(
                                "模型连续 {} 次返回空响应，第 {} 次尝试转变思路",
                                INVALID_NORMAL, self.state.invalid_retries
                            );
                            self.messages.push(ChatMessage::user_injected(
                                "你前几次返回的响应都是空的、没有任何内容。请转变思路：\n1. 每次回复都要有实质产出——要么调用工具执行具体操作，要么给出明确的进展或结论；\n2. 不要返回空白、只有标点或只有空白字符的回复；\n3. 若任务已完成，请立即按规范输出总结。",
                            ));
                        } else {
                            warn!(
                                "模型返回空响应（第 {}/{} 次），注入重试提示（自愈合，不打扰用户）",
                                self.state.invalid_retries, INVALID_TOTAL
                            );
                            self.messages.push(ChatMessage::user_injected(
                                "请继续执行任务。若任务还未完成，请用工具继续工作；若已完成，请立即按以下规范输出总结。\n\n".to_string()
                                    + TASK_SUMMARY_INSTRUCTION,
                            ));
                        }
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }
                    warn!("Invalid 重试已耗尽（含一次思路转变尝试），终止任务并如实报错");
                    self.handle_event(AgentEvent::ErrorOccurred(
                        format!(
                            "模型连续 {} 次返回空响应、未输出任何内容（其中第 {} 次已尝试转变思路仍失败），任务无法继续。\n常见原因：模型生成被截断、返回了空 completion，或上游服务异常。",
                            INVALID_TOTAL, INVALID_REFRAME_AT
                        ),
                    ))
                    .await?;
                    return Ok(());
                }
                StepClassification::TextToolCall => {
                    // 自愈阶段预算：前 3 次普通续跑 → 第 4 次"转变思路" → 后续至多 2 次；
                    // 全部用尽仍只描述不执行则诚实报错（带具体原因）。
                    const TEXT_TOOL_CALL_NORMAL: u32 = 3;
                    const TEXT_TOOL_CALL_REFRAME_AT: u32 = TEXT_TOOL_CALL_NORMAL + 1;
                    const TEXT_TOOL_CALL_TOTAL: u32 = TEXT_TOOL_CALL_NORMAL + 1 + 2;
                    if self.state.text_tool_call_retries < TEXT_TOOL_CALL_TOTAL {
                        self.state.text_tool_call_retries += 1;
                        if self.state.text_tool_call_retries == TEXT_TOOL_CALL_REFRAME_AT {
                            warn!(
                                "模型连续 {} 次仅描述未调用工具，第 {} 次尝试转变思路",
                                TEXT_TOOL_CALL_NORMAL, self.state.text_tool_call_retries
                            );
                            self.messages.push(ChatMessage::user_injected(
                                "你前几次只用文字描述了操作、却没有真正调用工具。请转变思路：\n1. 不要只描述，立即用真实的工具调用落实——例如调用 list_directory 查看目录、edit_file（content 参数）创建文件；\n2. 写文件请用相对路径（相对于项目根目录），不要用绝对路径；\n3. 先调用一个工具开始行动，而不是把操作写在回复里。",
                            ));
                        } else {
                            warn!(
                                "检测到文本工具调用（第 {}/{} 次），注入提示使用工具 API（自愈合，不打扰用户）",
                                self.state.text_tool_call_retries, TEXT_TOOL_CALL_TOTAL
                            );
                            let nudge = "你提到了要执行的操作，但没有实际调用工具。\
                                         请直接用可用工具完成任务，而不是只描述你要做什么。\
                                         例如查看目录结构请调用 list_directory，创建文件请调用 edit_file（content 参数）。\
                                         注意：写文件请使用相对路径（相对于项目根目录），不要使用绝对路径。";
                            self.messages.push(ChatMessage::user_injected(nudge));
                        }
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }
                    warn!("Text-tool-call 重试已耗尽（含一次思路转变尝试），终止任务并如实报错");
                    self.handle_event(AgentEvent::ErrorOccurred(
                        format!(
                            "模型连续 {} 次仅用文字描述操作而未调用工具（其中第 {} 次已尝试转变思路仍失败），任务无法继续。\n常见原因：模型倾向于用自然语言复述工具用法，而非真正发起 tool_call。",
                            TEXT_TOOL_CALL_TOTAL, TEXT_TOOL_CALL_REFRAME_AT
                        ),
                    ))
                    .await?;
                    return Ok(());
                }
                StepClassification::Filtered => {
                    warn!("模型输出被内容过滤，终止任务");
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            "模型输出被内容过滤器阻止，任务无法继续".to_string(),
                        ))
                        .await;
                    // 直接触发最终回复（内容为过滤提示）
                    self.handle_event(AgentEvent::FinalResponse).await?;
                    return Ok(());
                }
                StepClassification::Failed(reason) => {
                    const FAILED_LIMIT: u32 = 2;
                    if self.state.failed_retries < FAILED_LIMIT {
                        self.state.failed_retries += 1;
                        warn!(
                            "模型返回错误（{}）（第 {}/{} 次），注入重试提示",
                            reason, self.state.failed_retries, FAILED_LIMIT
                        );
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Warning(format!(
                                "[自动重试] 模型返回错误: {}（第 {}/{} 次）",
                                reason, self.state.failed_retries, FAILED_LIMIT
                            )))
                            .await;
                        self.messages.push(ChatMessage::user_injected(
                            "上次推理出错，请重新尝试执行任务。",
                        ));
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }
                    warn!("Failed 重试已达上限，尝试任务级重试");

                    // 尝试任务级重试（双层重试 Layer 2）
                    // 步骤级重试（Layer 1）已耗尽，此处尝试任务级重试
                    if self.attempt_task_retry(reason).await {
                        // 任务级重试成功，回到 BuildingPrompt 重新推理
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    }

                    // 任务级重试也耗尽，真正终止任务
                    warn!("任务级重试也已达上限，终止任务");
                    self.handle_event(AgentEvent::ErrorOccurred(reason.clone()))
                        .await?;
                    return Ok(());
                }
                StepClassification::Continue | StepClassification::Final => {
                    // 正常流程，继续到下方的工具执行或最终回复处理
                }
            }
        }

        // R24-FIX(压缩后强制续行)：run() 状态机路径此前不消费 compaction_tolerance_remaining
        // （仅在 run_single 中消费），导致 GUI 在自动压缩后，模型一返回纯文本"总结"就被当成
        // Final 直接收尾——"压缩后立即结束任务"。此处补齐：压缩后第 1~3 次 Final 回复，
        // 把"原始任务目标 + 系统进度摘要"作为继续提醒回注，强制模型回顾后继续，避免失忆误终止。
        // 任务树已全部完成时不再强制续行：若压缩发生在任务收尾阶段，模型已输出的
        // 正确最终总结不会再被"压缩后继续任务"机械拖回，从而避免重复总结与浪费 tokens。
        //
        // v1.0.454 修正判定数据源：原实现读 `task_tree`，但 `task_tree` 在生产路径上
        // 只有 `new()` 与 `load_from_disk_sync`，`add_root_task` / `add_subtask` 的调用点
        // 全部位于 `#[cfg(test)]` 内 —— `total_count()` 恒为 0，`task_fully_done`
        // 恒为 false，本分支的豁免逻辑从未生效，压缩后无条件强制续行 3 次。
        //
        // 改用 `extract_todo_write_status`：其数据源 `state.task_step_statuses`
        // 由 `sync_task_steps_from_todo_write` 在模型真正调用 todo_write 时写入，
        // 是 v1.0.322 起明确的权威来源。语义等价且真实可达：
        // 「模型已把待办全部标记完成」才认为任务做完。
        let (_pending, _in_progress, completed_todos, total_todos) =
            self.extract_todo_write_status();
        // 只有"有具体未完成证据"才强制续行：todo 仍有 pending/in_progress，
        // 或存在未修复的写失败。旧逻辑用 `!task_fully_done`，
        // 在模型从未调用 todo_write 时恒为 true → 无条件续行 3 次（会话 B 实证）。
        let has_pending_work = (total_todos > 0 && completed_todos < total_todos)
            || self.unresolved_mutation_reason().is_some();
        if classification == StepClassification::Final
            && self.state.compaction_tolerance_remaining > 0
            && has_pending_work
            // 2026-11-07 实测：模型已给出 <summary-start> 最终结论却被"压缩后
            // 继续任务"拖回循环 3+ 轮（结论-压缩-结论，重复验证烧 token）。
            // 最后一条 assistant 已是结论块时不再强制续行，走正常停止路径。
            && !Self::tail_message_already_concluded(&self.messages)
        {
            self.state.compaction_tolerance_remaining -= 1;
            info!(
                "压缩后容忍计数器递减至 {}（GUI/run 路径），强制注入 continue 提醒",
                self.state.compaction_tolerance_remaining
            );
            let original_task_goal = self.effective_task_goal();
            let progress_summary = self.generate_progress_summary();
            let mut reminder = r#"<system-reminder>
你的对话上下文刚刚被自动压缩（接近 Token 上限）。这是压缩后的恢复阶段。
不要因为"看不到之前的完整对话"就认为任务已完成。

"#
            .to_string();
            if !original_task_goal.is_empty() {
                reminder.push_str(&format!(
                    "=== 原始用户任务目标 ===\n{}\n\n",
                    original_task_goal
                ));
            }
            reminder.push_str(&format!(
                "=== 系统确定性进度摘要 ===\n{}\n\n",
                progress_summary
            ));
            reminder.push_str(&format!(
                "请根据以上原始任务目标 + 进度摘要 + 最近的工具结果继续执行任务。\n\
                 特别注意：若其中提到「待执行」「计划」「下一步」等未完成工作项，必须先执行。\n\
                 你最终的任务总结必须准确反映本次为上述任务目标实际完成的工作，\n\
                 不得输出与任务无关的通用结束语。（剩余额外容忍机会 {} 次）\n\
                 </system-reminder>",
                self.state.compaction_tolerance_remaining
            ));
            let _ = self
                .event_tx
                .send(AgentStreamEvent::Warning("压缩后继续任务".to_string()))
                .await;
            // 引擎注入的压缩恢复提醒：进 prompt 但不渲染成用户气泡
            self.messages.push(ChatMessage::user_injected(&reminder));
            self.transition_to(AgentState::BuildingPrompt, None);
            return Ok(());
        }

        if classification == StepClassification::Continue {
            // 模型请求工具调用
            // 发送推理完成事件（含工具调用标记）
            let usage = self.last_inference_usage.take();
            let model_name = self
                .last_inference_model
                .take()
                .unwrap_or_else(|| self.model_name().to_string());
            // v1.0.392：账单口径统一记账（Anthropic 含 cache、成本按协议计价）。
            // 事件透出的 prompt_tokens 也使用账单口径，前端逐轮累加与最终
            // SessionStats 完全一致；cache_read_tokens 仍单独透出供缓存展示。
            let (
                prompt_tokens,
                completion_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                cost_usd,
                context_usage_ratio,
            ) = match &usage {
                Some(u) => {
                    let (input, _output, cost) = self.account_inference_usage(u, &model_name);
                    let input_u32 = u32::try_from(input).unwrap_or(u32::MAX);
                    (
                        Some(input_u32),
                        Some(u.completion_tokens),
                        Some(u.cache_read_input_tokens),
                        Some(u.cache_creation_input_tokens),
                        cost,
                        Some(self.context.usage_ratio_for_prompt(input as usize)),
                    )
                }
                None => {
                    // 网关未回 usage：估算兜底（只补任务统计，不写权威账本）
                    let input_est = self.context.estimate_tokens_for(&self.messages);
                    let output_chars = content.chars().count()
                        + tool_calls
                            .iter()
                            .map(|tc| {
                                tc.function.arguments.chars().count()
                                    + tc.function.name.chars().count()
                            })
                            .sum::<usize>();
                    self.account_estimated_usage(
                        input_est,
                        output_chars.div_ceil(4),
                        "step_decide:continue",
                    );
                    (
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(self.context.usage_ratio()),
                    )
                }
            };
            // 用模型 API 实际返回的输入 Token 计算上下文使用率（比内部静态估算更真实，多轮后不再恒为 1%-2%）
            let _ = self
                .event_tx
                .send(AgentStreamEvent::InferenceComplete {
                    // v1.0.487：事件正文剥离模型自造的私有思考频道块——本事件同时被
                    // TUI/REPL 直接打印、GUI 渲染与 session_store 落盘，原文透传即等于
                    // 把推理文本泄露给用户（历史会话 2026-10-18 20:45 实证）。
                    // 同时归一化 summary 标签方言，防止下划线变体在事件流里裸显。
                    content: Self::normalize_summary_tag_dialect(
                        &Self::strip_self_authored_reasoning_blocks(&content),
                    ),
                    has_tool_calls: true,
                    prompt_tokens,
                    completion_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    cost_usd,
                    context_usage_ratio,
                    context_capacity: Some(self.context.builder().budget().total_capacity),
                    model_name: Some(model_name),
                    created_at: Some(chrono::Utc::now()),
                })
                .await;

            // ── 工具名规范化（对标 MiMo-Code ToolCompat.resolveName）──
            // 模型有时返回大小写或分隔符不同的工具名，尝试匹配已注册工具
            let mut tool_calls = tool_calls;
            for tc in &mut tool_calls {
                let resolved = self.resolve_tool_name(&tc.function.name);
                if resolved != tc.function.name {
                    info!("工具名规范化: {} → {}", tc.function.name, resolved);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(format!(
                            "[工具名规范化] {} → {}",
                            tc.function.name, resolved
                        )))
                        .await;
                    tc.function.name = resolved;
                }
            }
            // 把规范化后的工具名回写进历史里的 assistant 消息：step_execute 从
            // 最后一条 assistant 消息重新读取 tool_calls 再执行。只改本地副本会让
            // 旧别名（如 write_file → edit_file）在执行阶段仍以原名分发，注册表
            // 查不到后落入 MCP 兜底，误报「所有 MCP 服务器均不可用」。
            if let Some(assistant) = self
                .messages
                .iter_mut()
                .rev()
                .find(|m| m.role == "assistant")
            {
                if let Some(stored) = assistant.tool_calls.as_mut() {
                    for stored_tc in stored.iter_mut() {
                        if let Some(resolved_tc) =
                            tool_calls.iter().find(|tc| tc.id == stored_tc.id)
                        {
                            stored_tc.function.name = resolved_tc.function.name.clone();
                        }
                    }
                }
            }

            // ── InvalidTool 兜底（对标 MiMo-Code InvalidTool）──
            // 未注册的工具调用直接生成错误反馈，不进入执行流程
            // BUG-FIX: 原来 InvalidTool 只生成 tool_result 消息但不发 ToolCallStarted/Finished
            // 事件给 UI，导致 UI 显示 has_tool_calls=true 但永远等不到工具执行结果，
            // Agent 内部却已经 transition_to(BuildingPrompt) 开始下一轮 → UI 卡死。
            // 现在给每个无效工具调用补发 ToolCallStarted + ToolCallFinished(success=false)，
            // 让 UI 能正确渲染"工具不存在"卡片并与 Agent 内部状态对齐。
            let mut valid_tool_calls = Vec::new();
            // v1.0.415：注册表名字只取一次，既拼全量清单又供纠错建议生成器复用。
            let registry_names = self.executor.registry().names();
            let names_list = registry_names.join(", ");
            // v1.0.415：收集本轮全部无效工具名，供"全无效"强纠正路径聚合建议。
            let mut invalid_names: Vec<String> = Vec::new();
            for tc in tool_calls {
                // 元工具虽不在 ToolRegistry，但由 AgentLoop / ToolExecutor 直接处理：
                // - task：子代理派发（step_execute 特殊分支）
                // - ask_user：暂停等待用户输入（step_execute ask_user 分支）
                // - list_available_tools / list_mcp_servers：执行器内置发现工具
                // v1.0.388：注册表收窄到 13 个内置工具后，ask_user 在此被误判为无效工具，
                // 导致暂停-恢复机制失效（实测回归 test_run_ask_user_pause_and_resume）。
                const AGENT_META_TOOLS: &[&str] = &[
                    "task",
                    "ask_user",
                    "list_available_tools",
                    "list_mcp_servers",
                ];
                if AGENT_META_TOOLS.contains(&tc.function.name.as_str())
                    || self.is_tool_registered(&tc.function.name)
                {
                    valid_tool_calls.push(tc);
                } else {
                    // 工具不存在，生成 InvalidTool 风格的反馈 + UI 事件
                    warn!("工具 '{}' 不存在，生成 InvalidTool 反馈", tc.function.name);

                    // v1.0.415：复用执行器同源的纠错建议生成器（Levenshtein 编辑距离
                    // + 显式别名映射，executor/ 的 format_tool_suggestion）。
                    //
                    // 此前本路径只回「全量工具清单」，模型拿不到任何定向线索，只能
                    // 反复重试臆造的工具名（代码注释记录过 create_file 被连续调用的
                    // 真实会话）。而纠错能力其实早已存在，只是挂在执行器内部的
                    // registry 未命中分支上，而本前置拦截更早命中、执行器根本走不到。
                    //
                    // 对标 Pi prelude-source.ts:127-131 的分级策略：先给最接近的候选，
                    // 没有候选时才退化为完整清单。两处路径现在共用同一生成器，
                    // 保证同一次误用给出的引导完全一致。
                    // v1.0.477：按需目录里的 MCP 工具名也进候选（盲调可自动展开）。
                    let mut suggest_names = registry_names.clone();
                    suggest_names.extend(self.executor.registry().mcp_catalog_tool_names());
                    let suggestion =
                        sinocode_tools::format_tool_suggestion(&tc.function.name, &suggest_names);
                    invalid_names.push(tc.function.name.clone());

                    // BUG-FIX: 补发 UI 事件（ToolCallStarted/Finished）
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallStarted {
                            call_id: tc.id.clone(),
                            tool_name: tc.function.name.clone(),
                            arguments: tc.function.arguments.clone(),
                        })
                        .await;
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallFinished {
                            call_id: tc.id.clone(),
                            tool_name: tc.function.name.clone(),
                            success: false,
                            duration_ms: 0,
                            error_message: Some(format!(
                                "工具不存在: {}{}",
                                tc.function.name, suggestion
                            )),
                            // InvalidTool 属可恢复错误（模型可自查工具列表纠正）
                            recoverable: true,
                        })
                        .await;

                    let feedback = format!(
                        "工具 '{}' 不存在。{}请只使用本轮工具清单（tools 定义）中的工具名，\
                         检查拼写后重试；可用工具包括: {}",
                        tc.function.name, suggestion, names_list
                    );
                    self.messages
                        .push(ChatMessage::tool_result(&tc.id, &feedback));
                }
            }

            // v1.0.415：把本轮全部无效名的纠错建议聚合成一行（去重 + 字典序稳定序），
            // 附到"全无效"强纠正提示里。这条路径正是模型反复臆造工具名的场景，
            // 定向建议比再罗列一遍全量清单更能打断"反复重试同一个错名"的循环。
            // suggest_tool_names 的候选集是注册表真值，别名表也带 `candidates.contains`
            // 校验，故产出的建议必然是真实存在的工具名，不会把无效名再建议一次。
            let aggregated_suggestion: String = {
                let set: std::collections::BTreeSet<String> = invalid_names
                    .iter()
                    .flat_map(|n| sinocode_tools::suggest_tool_names(n, &registry_names))
                    .collect();
                if set.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n特别提示（按名称相似度匹配到的真实工具）: {}",
                        set.into_iter().collect::<Vec<_>>().join("、")
                    )
                }
            };

            if valid_tool_calls.is_empty() {
                // 所有工具调用都无效，给模型注入强纠正提示 + UI 错误事件
                self.state.all_invalid_tool_runs += 1;
                warn!(
                    "所有工具调用都无效（连续第 {} 次），回到 BuildingPrompt",
                    self.state.all_invalid_tool_runs
                );

                // 发送 Warning 事件通知 UI。
                //
                // 不能用 `Error`：这条路径是**可恢复**的——注入强纠正提示后立刻
                // 回到 BuildingPrompt 继续下一轮。而 GUI 把任何 `error` 事件当作
                // 终态（`useAgent.ts` 的 `case "error"` 会 `setIsRunning(false)`），
                // 于是停止按钮消失、`interruptReason` 被误设为「执行异常中断」，
                // 用户看着后端继续跑却停不下来。终态才允许发 `Error`。
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(format!(
                        "所有工具调用均无效（第 {} 次）：模型返回的工具名均未在注册表中找到。{}{}",
                        self.state.all_invalid_tool_runs, names_list, aggregated_suggestion
                    )))
                    .await;

                if self.state.all_invalid_tool_runs >= 3 {
                    // 连续 3 次全无效 → 发 Warning 让 UI 显示，然后直接 return
                    // run() 状态机将因后续推理不再产生 has_tool_calls 而正常收尾
                    warn!(
                        "模型连续 {} 轮返回全无效工具调用，继续循环但已注入强纠正",
                        self.state.all_invalid_tool_runs
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            format!(
                                "模型连续 {} 次返回不存在的工具名，已注入纠正提示并继续执行。若问题持续请检查模型提供商或切换模型。",
                                self.state.all_invalid_tool_runs
                            ),
                        ))
                        .await;
                    self.state.all_invalid_tool_runs = 0;
                    // 注入最终的强纠正：告知模型可用工具列表 + 强调不要返回无效工具
                    let tool_list = self.executor.registry().names().join(", ");
                    self.messages.push(ChatMessage::user_injected(format!(
                        "【最终纠正】你连续 3 次返回的工具名都不在可用工具列表中。\n\
                         可用工具列表（请从中精确选择工具名）: {}\n\
                         下次回复必须使用上面列表中的实际工具名调用工具；\n\
                         若确实无需调用任何工具，请直接用中文回答用户，不要虚构工具名。\n\
                         再次强调：你只有上面列出的工具可用，没有其他工具。{}",
                        tool_list, aggregated_suggestion
                    )));
                    self.transition_to(AgentState::BuildingPrompt, None);
                    return Ok(());
                }

                // 注入强纠正提示
                self.messages.push(ChatMessage::user_injected(format!(
                    "【系统纠正】你上一轮返回的工具调用全部无效，这些工具名在可用工具列表中不存在。\n\
                     可用工具列表（请从中选择）: {}\n\
                     请务必使用上面列表中实际存在的工具名重新发起调用；\n\
                     若无需调用任何工具，请直接用文字回答用户。\n\
                     连续 {} 次全无效后将强制终止任务。{}",
                    names_list, self.state.all_invalid_tool_runs, aggregated_suggestion
                )));
                self.transition_to(AgentState::BuildingPrompt, None);
                return Ok(());
            }

            // 至少有一个有效工具调用 → 重置计数器
            self.state.all_invalid_tool_runs = 0;

            let tool_calls = valid_tool_calls;

            // Plan Mode：只读批次照常执行（先摸清现状再出计划），其余只记录为计划步骤。
            // 批次里只要含一个变更类调用就整批记录、不执行——避免半个批次已落地、
            // 计划与实际状态错位。
            if self.config.plan_mode && !Self::plan_mode_batch_all_readonly(&tool_calls) {
                // `exit_plan_mode`：模型主动呈交计划并请求批准。它本身不含变更，
                // 不能记成计划步骤；这里改为经问答通道征询「批准执行 / 继续规划」，
                // 回答在 run_loop 的 WaitingApproval 分支结算。
                if let Some(exit_tc) = tool_calls
                    .iter()
                    .find(|tc| tc.function.name == "exit_plan_mode")
                {
                    return self.handle_exit_plan_mode(exit_tc, &tool_calls).await;
                }
                for tc in &tool_calls {
                    let tool_name = tc.function.name.clone();
                    let tool_args = tc.function.arguments.clone();

                    // 获取工具的风险等级
                    let risk_level = self
                        .executor
                        .registry()
                        .get(&tool_name)
                        .map(|t| format!("{:?}", t.risk_level))
                        .unwrap_or_else(|| "Unknown".to_string());

                    self.planned_steps.push(PlannedStep {
                        tool_name,
                        args: tool_args,
                        risk_level,
                    });
                }

                // 继续推理（不执行工具），回到 BuildingPrompt
                // 将工具调用信息作为 assistant 消息保留在历史中（已在 step_infer 中添加）
                // 添加模拟工具结果，让模型知道工具调用已被记录为计划
                for tc in &tool_calls {
                    let plan_feedback = format!(
                        "[Plan Mode] 工具调用 '{}' 已记录为计划步骤，待审批后执行。",
                        tc.function.name
                    );
                    self.messages
                        .push(ChatMessage::tool_result(&tc.id, &plan_feedback));
                }

                // 直接回到 BuildingPrompt（不能调用 handle_event(ToolExecutionComplete)，
                // 因为当前状态是 Deciding 而非 Executing）
                self.state.iteration += 1;
                self.transition_to(AgentState::BuildingPrompt, None);
                return Ok(());
            }

            // 检查是否需要审批（高风险或危险工具）
            // 根据工具权限策略分类处理：Auto 跳过审批，Deny 直接拒绝，Confirm 按原逻辑审批
            let mut approval_tool_calls: Vec<&ToolCall> = Vec::new();
            for tc in &tool_calls {
                let tool_name = &tc.function.name;
                match self.get_tool_permission_policy(tool_name) {
                    PermissionPolicy::Auto => {
                        debug!("工具 '{}' 权限策略为 Auto，跳过审批", tool_name);
                        continue;
                    }
                    PermissionPolicy::Deny => {
                        debug!("工具 '{}' 已被权限策略禁止", tool_name);
                        self.pending_rejected_ids.insert(tc.id.clone());
                        continue;
                    }
                    PermissionPolicy::Confirm => {
                        // 已信任的工具跳过审批
                        if self.config.trusted_tools.contains(tool_name) {
                            debug!("工具 '{}' 在信任列表中，跳过审批", tool_name);
                            continue;
                        }
                        if self
                            .executor
                            .registry()
                            .get(tool_name)
                            .map(|t| t.requires_approval)
                            .unwrap_or(false)
                        {
                            approval_tool_calls.push(tc);
                        }
                    }
                }
            }

            if !approval_tool_calls.is_empty() {
                let max_risk_level = approval_tool_calls.iter().fold(RiskLevel::Low, |acc, tc| {
                    let level = self
                        .executor
                        .registry()
                        .get(&tc.function.name)
                        .map(|t| t.risk_level)
                        // MCP 工具及未注册工具默认 Medium 风险
                        .unwrap_or(RiskLevel::Medium);
                    std::cmp::max(acc, level)
                });

                // 根据权限模式决定审批阈值
                // - strict: Medium 及以上风险需审批（大多数操作需要授权）
                // - recommended: High 及以上风险需审批（敏感操作需要授权）
                // - relaxed: 仅 Dangerous 需审批（只有危险操作才需授权）
                // - full: 全部自动通过（除删除项目目录和修改沙箱外文件）
                // 必须从 executor 的实时上下文中读取权限模式，而非创建时的静态 config 快照，
                // 否则设置面板修改权限模式后，运行中的 AgentLoop 仍使用旧值触发权限请求。
                let mode = {
                    let permission_mode = self
                        .executor
                        .context()
                        .permission_mode
                        .read()
                        .unwrap_or_else(|e| e.into_inner());
                    permission_mode.clone()
                };
                let mut needs_user_approval = false;
                // v1.0.459：`auto_approve_low_risk` 真正接线。
                //
                // 【审计发现】此前 GUI 全链路对该字段**零读取**——设置页开关、权限模式
                // 联动、「批准本次及后续同类操作」的置位全部落空；唯一消费方是
                // CLI（审批循环）与 sinocode-server（skip_approval）。
                //
                // 【接线语义】阈值化：
                // - 开（默认）= 现状：各权限模式维持原阈值，低风险读写自动放行；
                // - 关 = 阈值收紧到 **Medium**：write_file / edit_file 这类文件写入
                //   操作也必须经用户确认（relaxed 模式同样收紧；full 模式是用户显式
                //   选择的全权放行，优先级高于本开关，不受影响）。
                // 选择阈值语义而非 per-tool 豁免的原因：全库工具默认策略都是 Auto、
                // requires_approval 仅 High/Dangerous 为 true，Confirm 分支在真实
                // 配置下几乎不触发——只有改阈值才能让开关在 GUI 产生可感知效果。
                if mode.as_str() != "full" {
                    // 全权模式（full）保持全部自动通过：用户显式选择，优先于本开关
                    let threshold =
                        Self::approval_threshold(&mode, self.config.auto_approve_low_risk);
                    needs_user_approval = max_risk_level >= threshold;
                }

                if needs_user_approval {
                    // 收集所有需要审批的工具信息，一起展示给用户
                    let approval_infos: Vec<(String, String, String)> = approval_tool_calls
                        .iter()
                        .map(|tc| {
                            let risk_level = self
                                .executor
                                .registry()
                                .get(&tc.function.name)
                                .map(|t| format!("{:?}", t.risk_level))
                                .unwrap_or_else(|| "Unknown".to_string());
                            (
                                tc.function.name.clone(),
                                risk_level,
                                tc.function.arguments.clone(),
                            )
                        })
                        .collect();

                    // 保存所有需要审批的工具调用
                    self.pending_tool_calls =
                        approval_tool_calls.iter().map(|tc| (*tc).clone()).collect();

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ApprovalRequired {
                            tools: approval_infos,
                        })
                        .await;

                    // v1.0.410：需要用户审批 → Notification hook（Observer，
                    // 可用于播放提示音/发外部通知，不参与审批准入判定）
                    self.notify_lifecycle_hook(HookEvent::Notification, None)
                        .await;

                    self.transition_to(AgentState::WaitingApproval, None);
                    return Ok(());
                }

                // 低风险且启用自动批准，直接进入执行
            }

            // ── 执行器层面权限预检查 ──
            // 对所有即将执行的工具调用运行 executor.check_permission()，
            // 检测权限规则、Plan Mode、路径安全、受保护文件等拒绝条件。
            // 如果检测到拒绝，弹出权限对话框（拒绝/加入白名单/允许），
            // 而不是直接执行后把权限错误反馈给模型导致任务失败。
            // 全权模式下跳过对话框：用户对项目内操作已明确授予全权，
            // 不再弹出 PermissionRequired 提示。Plan Mode 仍然生效（只读模式）。
            // 同样从 executor 实时上下文读取权限模式，确保设置变更后立即生效。
            let is_full_permission_mode = self
                .executor
                .context()
                .permission_mode
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_str()
                == "full";
            let mut permission_denied_tools: Vec<(ToolCall, String)> = Vec::new();
            for tc in &tool_calls {
                // 跳过已被权限策略 Deny 标记的工具（已在上方处理）
                if self.pending_rejected_ids.contains(&tc.id) {
                    continue;
                }
                let args: serde_json::Value = serde_json::from_str(&tc.function.arguments)
                    .unwrap_or_else(|e| {
                        // R13-F7: 不记录原始参数（可能含敏感信息），仅记录工具名和错误
                        tracing::warn!(
                            "工具参数 JSON 解析失败: {} (工具: {})",
                            e,
                            tc.function.name
                        );
                        serde_json::json!({})
                    });
                if let Some(reason) = self.executor.check_permission(&tc.function.name, &args) {
                    permission_denied_tools.push((tc.clone(), reason));
                } else {
                    // 工具入参层密钥检测
                    // 在权限检查通过后、实际执行前，扫描参数中的密钥
                    let findings =
                        crate::secrets_scan::scan_tool_arguments(&tc.function.name, &args);
                    if let Some(block_reason) =
                        crate::secrets_scan::should_block_for_secrets(&findings)
                    {
                        // Critical 级别密钥：阻断执行
                        tracing::warn!(
                            "工具入参密钥检测阻断: tool={}, findings={}",
                            tc.function.name,
                            findings.len()
                        );
                        permission_denied_tools.push((tc.clone(), block_reason));
                    } else if !findings.is_empty() {
                        // 非阻断性密钥发现：记录警告，允许执行
                        if let Some(warning) =
                            crate::secrets_scan::format_tool_args_warning(&findings)
                        {
                            tracing::warn!(
                                "工具入参密钥警告: tool={}, warning={}",
                                tc.function.name,
                                warning
                            );
                        }
                    }
                }
            }

            if !permission_denied_tools.is_empty() {
                if is_full_permission_mode {
                    // 全权模式：将权限预检查中的问题自动记录为警告并继续执行，
                    // 由具体工具执行时再根据其内部路径/安全校验决定是否真正拒绝。
                    for (tc, reason) in &permission_denied_tools {
                        tracing::warn!(
                            "全权模式跳过权限对话框: tool={}, reason={}",
                            tc.function.name,
                            reason
                        );
                    }
                } else {
                    let permission_infos: Vec<(String, String, String)> = permission_denied_tools
                        .iter()
                        .map(|(tc, reason)| {
                            (
                                tc.function.name.clone(),
                                reason.clone(),
                                tc.function.arguments.clone(),
                            )
                        })
                        .collect();

                    // 放行能力由执行器判定（界面据此门控按钮）
                    let grant_targets: Vec<(String, String)> = permission_denied_tools
                        .iter()
                        .map(|(tc, _)| (tc.function.name.clone(), tc.function.arguments.clone()))
                        .collect();
                    let grants = self.permission_grants(&grant_targets);

                    // 保存需要权限审批的工具调用（WaitingApproval 处理时使用）
                    self.pending_tool_calls = permission_denied_tools
                        .iter()
                        .map(|(tc, _)| tc.clone())
                        .collect();
                    self.pending_permission_denied = permission_denied_tools;

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::PermissionRequired {
                            tools: permission_infos,
                            grants,
                        })
                        .await;

                    self.transition_to(AgentState::WaitingApproval, None);
                    return Ok(());
                }
            }

            // 不需要审批或已自动批准，进入执行
            self.handle_event(AgentEvent::ToolCallRequested).await?;
        } else {
            // 模型返回最终回复
            let usage = self.last_inference_usage.take();
            let model_name = self
                .last_inference_model
                .take()
                .unwrap_or_else(|| self.model_name().to_string());
            // v1.0.392：账单口径统一记账（与 Continue 分支同一套逻辑）
            let (
                prompt_tokens,
                completion_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                cost_usd,
                context_usage_ratio,
            ) = match &usage {
                Some(u) => {
                    let (input, _output, cost) = self.account_inference_usage(u, &model_name);
                    let input_u32 = u32::try_from(input).unwrap_or(u32::MAX);
                    (
                        Some(input_u32),
                        Some(u.completion_tokens),
                        Some(u.cache_read_input_tokens),
                        Some(u.cache_creation_input_tokens),
                        cost,
                        Some(self.context.usage_ratio_for_prompt(input as usize)),
                    )
                }
                None => {
                    // 网关未回 usage：估算兜底（只补任务统计，不写权威账本）
                    let input_est = self.context.estimate_tokens_for(&self.messages);
                    let output_est = content.chars().count().div_ceil(4);
                    self.account_estimated_usage(input_est, output_est, "step_decide:final");
                    (
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(self.context.usage_ratio()),
                    )
                }
            };
            let _ = self
                .event_tx
                .send(AgentStreamEvent::InferenceComplete {
                    // v1.0.487：同上——事件正文给界面与事件流，须剥离自造推理块；
                    // `content` 本身保留原文，供下方 detect_output_anomaly / Goal Gate
                    // 在完整输出上判定（fake_reasoning 命中靠原文才判得准）。
                    // 同时归一化 summary 标签方言，防止下划线变体在事件流里裸显。
                    content: Self::normalize_summary_tag_dialect(
                        &Self::strip_self_authored_reasoning_blocks(&content),
                    ),
                    has_tool_calls: false,
                    prompt_tokens,
                    completion_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    cost_usd,
                    context_usage_ratio,
                    context_capacity: Some(self.context.builder().budget().total_capacity),
                    model_name: Some(model_name),
                    created_at: Some(chrono::Utc::now()),
                })
                .await;

            // v1.0.388：拦截异常输出——①模型自造 <system-reminder> 空回复
            // （首轮幻觉"自主循环即将耗尽"事故）；②把系统提示词原文当正文回显
            // （故障切换后弱模型回显 1.5 万字符提示词事故）。
            // 命中时不把异常内容当作最终回复收尾，注入定向纠正提示后继续执行；
            // 恢复次数超限才终止。必须放在 Goal/Task Gate 之前，避免在幻觉文本上
            // 误判"任务完成"。
            if let Some(anomaly) = Self::detect_output_anomaly(&content) {
                warn!(
                    "检测到异常输出（{}），不接受为最终回复，注入定向恢复提示",
                    anomaly
                );
                if self.handle_text_ngram_recovery(anomaly).await? {
                    self.transition_to(AgentState::BuildingPrompt, None);
                    return Ok(());
                } else {
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(format!(
                            "模型连续输出异常内容（{}）且恢复次数超限，任务终止",
                            anomaly
                        )))
                        .await;
                    self.transition_to(
                        AgentState::Error,
                        Some("模型自造系统指令或回显系统提示词，恢复次数超限".to_string()),
                    );
                    return Ok(());
                }
            }

            // A4: auto_review（配置开关，默认关）——任务产生最终答复前，自动触发
            // repo_map + review 子代理校验，审查小结通过 Review 事件回写。
            //
            // v1.0.389：必须同时满足「本轮真的改过文件」且「回复非空」。
            // 此前只判断配置开关，纯问答（如"你现在用的模型名是啥？"）也会起
            // 3 个维度、作用域为整个项目的只读审查子代理，实测答完一句话后仍空转
            // 4 分 42 秒才被用户中断。
            if self.config.auto_review
                && self.subagent_manager.is_some()
                && self.task_mutation_observed
                && !content.trim().is_empty()
            {
                info!("auto_review 开启且本轮有文件改动，任务完成前自动执行代码审查");
                if let Err(e) = self.maybe_run_auto_review().await {
                    warn!("auto_review 执行失败: {}", e);
                }
            }

            // v1.0.410：补齐生命周期 hook——
            // Stop：主代理最终响应已定稿（含 auto_review 收尾之后）；
            // TaskCompleted：本轮任务交付完成。均为 Observer，不阻断。
            // 仅在此"最终答复"分支触发，迭代中途的普通文本不会误触发。
            self.notify_lifecycle_hook(HookEvent::Stop, None).await;
            self.notify_lifecycle_hook(HookEvent::TaskCompleted, None)
                .await;

            // Plan Mode：推理完成后如果有计划步骤，生成计划文件
            if self.config.plan_mode && !self.planned_steps.is_empty() {
                if let Err(e) = self.generate_plan(&content).await {
                    warn!("生成计划文件失败: {}", e);
                }
            }

            // Goal/Task 完成信号检测（对标 MiMo-Code 的 stop conditions）
            // 当模型输出明确表示任务已完成时，记录日志
            if self.state.iteration > 0
                && self.config.max_iterations > 1
                && Self::detect_task_completion(&content)
            {
                info!(
                    "检测到任务完成信号，自主循环在第 {}/{} 轮提前停止",
                    self.state.iteration + 1,
                    self.config.max_iterations
                );
            }

            // ── Text Loop / N-gram 主动恢复（对标 MiMo-Code text-loop-recovery + text-ngram-detection）──
            // 当模型输出包含异常重复时，注入 MILD/STRONG 或 REMIND/REPLAN 提示，
            // 超过 MAX_RECOVERY 后终止任务。两级恢复策略。
            // 同时检测"空链接引用刷屏"退化（`[](...)` 伪语法逐条复读，每行内容不同，
            // N-gram 无法捕获，见 detect_empty_link_spam）。
            let is_ngram_loop = Self::detect_ngram_repetition(&content);
            let is_link_spam = Self::detect_empty_link_spam(&content);
            if is_ngram_loop || is_link_spam {
                // 空链接刷屏退化：每行内容不同，去重无效，直接注入定向恢复提示
                if is_link_spam {
                    warn!(
                        "检测到模型输出空链接刷屏退化（{} 处 []() 引用），注入恢复提示",
                        content.matches("[](").count()
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            "检测到模型输出大量空链接引用，已注入恢复提示".to_string(),
                        ))
                        .await;
                    if self.handle_text_ngram_recovery("empty_link").await? {
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    } else {
                        // 恢复次数超限 → 终止任务
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Error(
                                "检测到模型输出空链接刷屏且恢复次数超限，任务终止".to_string(),
                            ))
                            .await;
                        self.transition_to(
                            AgentState::Error,
                            Some("模型输出空链接刷屏（[]() 伪语法），恢复次数超限".to_string()),
                        );
                        return Ok(());
                    }
                }

                // R-LOOP-DEDUP: 优先尝试去重——若模型把同一段内容（如"完成摘要"）连续重复
                // 输出（后半≈前半），去重后直接作为最终回复继续，避免重复内容污染对话历史，
                // 也省去一次无谓重跑。
                //
                // 放行条件收紧：保留的前半必须不是任务中途的意图叙述。若前半以
                // 「让我检查…」等意图短语开头，说明模型是在任务执行中途陷入重复
                // （而非输出最终总结时重复），保留的前半不是合格的最终回复——直接
                // 放行会让残缺内容被当作最终回复、任务被静默终止。此时回退到注入
                // 恢复提示让模型重新推理。
                let deduped = Self::dedup_repeated_block(&content);
                let dedup_releasable = deduped
                    .as_ref()
                    .map(|d| !Self::starts_with_task_intent(d))
                    .unwrap_or(false);

                if dedup_releasable {
                    let deduped = deduped.unwrap_or_default();
                    warn!(
                        "检测到模型输出重复，已自动去重并继续（{} 字符 → {} 字符）",
                        content.len(),
                        deduped.len()
                    );
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(
                            "检测到模型输出重复，已自动去重并保留第一段内容".to_string(),
                        ))
                        .await;
                    content = deduped;
                } else {
                    // 去重不可用（无重复块）或保留的前半是任务中途意图叙述：
                    // 先用去重结果（若可用）替换历史中最后一条 assistant 消息，
                    // 避免重复内容继续占据上下文，再注入恢复提示重新推理。
                    if let Some(d) = &deduped {
                        if let Some(last) = self.messages.last_mut() {
                            if last.role == "assistant"
                                && matches!(&last.content, MessageContent::Text(t) if t == &content)
                            {
                                last.content = MessageContent::text(d.clone());
                                warn!(
                                    "已将历史中的重复输出替换为去重内容（{} 字符 → {} 字符）",
                                    content.len(),
                                    d.len()
                                );
                            }
                        }
                    }
                    if self.handle_text_ngram_recovery("ngram").await? {
                        self.transition_to(AgentState::BuildingPrompt, None);
                        return Ok(());
                    } else {
                        // 恢复次数超限 → 终止任务
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Error(
                                "检测到模型输出异常重复且恢复次数超限，任务终止".to_string(),
                            ))
                            .await;
                        self.transition_to(
                            AgentState::Error,
                            Some("模型输出异常重复（N-gram），恢复次数超限".to_string()),
                        );
                        return Ok(());
                    }
                }
            }

            // ── JS 内省泄漏 / 未插值占位符退化（v1.0.136 修复根因）──
            // 国产模型（mimo 等）会把 `${...}` 模板占位符或 `undefined`/`NaN`/
            // `[object Object]` 直接打进最终回复（如「SSH 执行：undefined」）。
            // 这类残缺内容既没价值，又会让下游 Goal Gate 在退化正文上误判
            // （反复注入续写 → 收敛到超限收尾异常）。检测到即注入定向恢复，
            // 让模型重新生成干净、完整的收尾。
            let is_js_leak = Self::detect_js_leak_spam(&content);
            if is_js_leak {
                warn!(
                    "检测到模型输出 JS 泄漏/未插值占位符（强信号≥{} 或弱信号≥{}），注入恢复提示",
                    JS_LEAK_STRONG_THRESHOLD, JS_LEAK_WEAK_THRESHOLD
                );
                let _ = self
                    .event_tx
                    .send(AgentStreamEvent::Warning(
                        "检测到模型输出泄漏的 undefined/占位符，已注入恢复提示".to_string(),
                    ))
                    .await;
                if self.handle_text_ngram_recovery("js_leak").await? {
                    self.transition_to(AgentState::BuildingPrompt, None);
                    return Ok(());
                } else {
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(
                            "检测到模型输出泄漏的 undefined/占位符且恢复次数超限，任务终止"
                                .to_string(),
                        ))
                        .await;
                    self.transition_to(
                        AgentState::Error,
                        Some("模型输出 JS 泄漏（undefined/占位符），恢复次数超限".to_string()),
                    );
                    return Ok(());
                }
            }

            // 任务意图检测已由上方的分类系统（StepClassification::TextToolCall）处理，
            // 此处不再重复检测。

            // ── Task Gate 检查（对标 MiMo-Code taskGate）──
            // 在 Goal Gate 之前执行：检查 task_tree 是否有未完成任务。
            // 先清理任务板，避免未完成任务污染 Goal Gate 的判定。
            // taskGate 机制（packages/opencode/src/task/gate.ts）
            // 基于 task_tree 状态（无判官模型），保守上限 3 次。
            if self.task_gate_check().await {
                self.transition_to(AgentState::BuildingPrompt, None);
                return Ok(());
            }

            // ── Goal Gate 检查（对标 MiMo-Code goalGate）──
            // 在模型声称完成（StepClassification::Final）时，用启发式规则
            // 检查任务是否真正完成。未完成时注入合成 user message 继续循环。
            // goalGate 机制（packages/opencode/src/session/goal.ts）
            // 但使用轻量级启发式规则而非独立 judge 模型评审。
            let goal_verdict = self.goal_gate_check(&content).await;
            match goal_verdict {
                GoalGateVerdict::Completed => {
                    // 正常完成，进入最终回复
                }
                GoalGateVerdict::Impossible(reason) => {
                    warn!("Goal Gate 判定任务无法完成: {}", reason);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Warning(format!(
                            "[Goal Gate] {}，任务终止",
                            reason
                        )))
                        .await;
                    // 允许停止，进入最终回复
                }
                GoalGateVerdict::NeedsMoreWork(hint) => {
                    // 自愈行为：Gate 判定未完成 → 注入续写提示拉回循环，模型通常会继续并完成。
                    // 这是模型可自愈的内部事件，无需打扰用户（此前每次都弹黄字 + "第 X/12 次"，
                    // 在长任务里会刷屏且误导用户"需关注"）。仅记日志，机制本身（hint 注入）保留。
                    warn!(
                        "Goal Gate 判定任务未完成（第 {}/{} 次反应），注入续写提示（自愈合，不打扰用户）",
                        self.state.goal_gate_react_count, MAX_GOAL_REACT
                    );
                    // user_injected：引擎注入，不是用户真实输入。前缀让
                    // `is_agent_hint` 也能识别（旧会话/未带 name 的存量消息），
                    // 避免模型把提示读成「用户在催」或把它当成新的任务目标。
                    self.messages
                        .push(ChatMessage::user_injected(format!("【Goal Gate】{hint}")));
                    self.transition_to(AgentState::BuildingPrompt, None);
                    return Ok(());
                }
            }

            // ── 无人值守自主模式：任务完成后自动退出 ──
            // Goal Gate 已判定 Completed 或 Impossible，自主模式下直接退出循环
            if self.config.autonomous_mode {
                info!("自主模式：任务完成，退出 Agent 循环");
                self.handle_event(AgentEvent::FinalResponse).await?;
                return Ok(());
            }

            self.handle_event(AgentEvent::FinalResponse).await?;
        }

        Ok(())
    }
}
