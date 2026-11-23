// =============================================================================
// SinoCode Core - 上下文：轮次摘要与信息提取
// =============================================================================

use super::*;

/// P0-2：后台生成缓存对齐的轮次摘要（惰性增量折叠）
///
/// 请求形态与主请求共享同一消息前缀（原样重放 + 追加摘要指令），
/// provider 的 KV 前缀缓存可复用，边际成本很低。
/// C3：同时携带与主请求一致的工具 schema（对齐 Reasonix `summaryRequest`
/// 的 `Tools: schemas`），使压缩/摘要请求与主请求共享「系统 + 工具 + 消息」
/// 完整缓存前缀；若 provider 将工具计入前缀缓存（Anthropic 多断点 /
/// 部分 OpenAI 系），摘要调用同样命中缓存。
pub(super) async fn generate_turn_digest(
    prefix: &[ChatMessage],
    provider: Arc<dyn ModelProvider>,
    model: &str,
    capacity: usize,
    tools: Option<&[ToolDefinition]>,
) -> CoreResult<String> {
    // 溢出保护：前缀超出窗口时从头部丢弃旧消息（保留最近部分）
    let mut prefix_vec: Vec<ChatMessage> = prefix.to_vec();
    loop {
        let estimated = ContextManager::estimate_messages_tokens(&prefix_vec);
        if capacity == 0 || estimated + 2_048 < capacity {
            break;
        }
        if prefix_vec.len() <= 2 {
            break;
        }
        prefix_vec.remove(0);
    }

    let instruction = "\
你是上下文压缩组件。本条消息之前的全部消息（含系统提示与历史对话）都是待提取的原始对话。\
请压缩为结构化简报，供后续上下文压缩作为预生成摘要。\
必须极度致密（删除寒暄与过程性叙述），逐字保留文件路径、函数名、命令、错误信息与用户约束。\
按以下结构输出（无内容项省略）：
## 任务目标
## 关键事实与约束（用户明确提出的偏好/路径/版本/禁止事项）
## 已完成工作（工具+文件+结果要点）
## 关键决策与理由
## 错误与修复
## 下一步
只输出 Markdown 简报，不要调用工具，不要输出推理过程。";

    let mut req_messages = prefix_vec;
    req_messages.push(ChatMessage::user(instruction.to_string()));
    let mut request = sinocode_models::types::ChatRequest::new(model.to_string(), req_messages);
    request.max_tokens = Some(SUMMARY_OUTPUT_MAX_TOKENS);
    // C3：携带与主请求一致的工具 schema，共享完整缓存前缀
    if let Some(tools) = tools {
        if !tools.is_empty() && provider.supports_tools() {
            request.tools = Some(std::sync::Arc::new(tools.to_vec()));
        }
    }
    let response = provider
        .chat(request)
        .await
        .map_err(|e| CoreError::ModelError(format!("{}", e)))?;
    // v1.0.392：后台 turn digest 也是计费调用，记入全局用量账本
    // （spawn 任务脱离 AgentLoop，无法回写会话统计；至少保证仪表盘不漏账）
    crate::agent::record_aux_usage(
        "turn-digest",
        model,
        provider.provider_type(),
        &response.usage,
    );
    Ok(response
        .choices
        .into_iter()
        .next()
        .map(|c| c.message.content.as_text())
        .unwrap_or_default())
}

/// 压缩输入的高保真序列化
///
/// 相比旧实现（每条消息一律截断 800 字符、tool_calls 完全丢失），本函数按角色
/// 差异化保留，最大化摘要输入的信息密度：
/// - 用户消息：高保真保留（≤4000 字符）——用户意图是压缩中最不可丢的信息
///   （Codex 对用户消息逐字保留 64K 预算；Claude Code 摘要 prompt 强制列出全部用户消息）
/// - 助手正文：≤2000 字符
/// - 助手 tool_calls：序列化为 `工具名(k=v, ...)` 紧凑格式（参数值截断），
///   让摘要模型能看到"做了什么操作、对哪个文件"，而不是只看到空壳文本
/// - 工具结果：≤2000 字符（pi 的 TOOL_RESULT_MAX_CHARS 标准）
/// - 关键状态消息（todo/plan/task tree）：完整保留不截断
/// - reasoning_content：不序列化（内部思考对续行任务无信息价值，且体积巨大）
///
/// 目前仅单元测试使用（生产压缩管线不再直接调用），gated 到 cfg(test)。
#[cfg(test)]
pub(super) fn serialize_conversation_for_compaction(messages: &[&ChatMessage]) -> String {
    const USER_MSG_MAX_CHARS: usize = 4_000;
    const ASSISTANT_TEXT_MAX_CHARS: usize = 2_000;
    const TOOL_RESULT_MAX_CHARS: usize = 2_000;
    const TOOL_ARG_MAX_CHARS: usize = 200;
    const TOOL_ARGS_PER_CALL_MAX: usize = 5;

    // 与 generate_summary 同口径：tool_result 的 name 为 None，按 tool_call_id 回填真实工具名。
    let tool_name_by_call_id: std::collections::HashMap<&str, &str> = messages
        .iter()
        .filter(|m| m.role == "assistant")
        .flat_map(|m| m.tool_calls.iter().flatten())
        .map(|tc| (tc.id.as_str(), tc.function.name.as_str()))
        .collect();

    let is_critical_state = |content: &str| {
        content.contains("任务列表已更新")
            || (content.contains("[x]") && content.contains("[ ]") && content.contains("[~]"))
            || content.contains("[PLAN]")
            || content.contains("[TASK_TREE]")
    };

    let truncate_chars = |s: &str, max: usize| -> String {
        if s.chars().count() <= max {
            s.to_string()
        } else {
            let cut: String = s.chars().take(max).collect();
            format!("{}…[已截断]", cut)
        }
    };

    // 将单个工具调用序列化为 `name(k=v, k2=v2)` 紧凑格式
    let format_tool_call = |name: &str, arguments: &str| -> String {
        let args_str = match serde_json::from_str::<serde_json::Value>(arguments) {
            Ok(serde_json::Value::Object(map)) => {
                let pairs: Vec<String> = map
                    .iter()
                    .take(TOOL_ARGS_PER_CALL_MAX)
                    .map(|(k, v)| {
                        let val_str = match v {
                            serde_json::Value::String(s) => truncate_chars(s, TOOL_ARG_MAX_CHARS),
                            other => truncate_chars(&other.to_string(), TOOL_ARG_MAX_CHARS),
                        };
                        format!("{}={}", k, val_str)
                    })
                    .collect();
                pairs.join(", ")
            }
            _ => truncate_chars(arguments, TOOL_ARG_MAX_CHARS),
        };
        format!("{}({})", name, args_str)
    };

    let mut parts: Vec<String> = Vec::new();

    for msg in messages {
        // 跳过 few-shot 教学示例（不属于真实对话）
        if msg.name.as_deref() == Some("fewshot") {
            continue;
        }
        let text = msg.content.as_text();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            // 空正文但含 tool_calls 的 assistant 消息仍需处理（见下方 assistant 分支）
            if msg.role != "assistant" || msg.tool_calls.is_none() {
                continue;
            }
        }

        match msg.role.as_str() {
            "user" => {
                if is_critical_state(trimmed) {
                    parts.push(format!("[User]: {}", trimmed));
                } else {
                    parts.push(format!(
                        "[User]: {}",
                        truncate_chars(trimmed, USER_MSG_MAX_CHARS)
                    ));
                }
            }
            "assistant" => {
                if !trimmed.is_empty() {
                    if is_critical_state(trimmed) {
                        parts.push(format!("[Assistant]: {}", trimmed));
                    } else {
                        parts.push(format!(
                            "[Assistant]: {}",
                            truncate_chars(trimmed, ASSISTANT_TEXT_MAX_CHARS)
                        ));
                    }
                }
                // 序列化 tool_calls（旧实现完全丢失此信息）
                if let Some(ref tool_calls) = msg.tool_calls {
                    if !tool_calls.is_empty() {
                        let calls: Vec<String> = tool_calls
                            .iter()
                            .map(|tc| format_tool_call(&tc.function.name, &tc.function.arguments))
                            .collect();
                        parts.push(format!("[Assistant 工具调用]: {}", calls.join("; ")));
                    }
                }
            }
            "tool" => {
                let name = msg
                    .name
                    .as_deref()
                    .or_else(|| {
                        msg.tool_call_id
                            .as_deref()
                            .and_then(|id| tool_name_by_call_id.get(id).copied())
                    })
                    .unwrap_or("工具");
                if is_critical_state(trimmed) {
                    parts.push(format!("[工具结果 {}]: {}", name, trimmed));
                } else {
                    parts.push(format!(
                        "[工具结果 {}]: {}",
                        name,
                        truncate_chars(trimmed, TOOL_RESULT_MAX_CHARS)
                    ));
                }
            }
            _ => {
                // system 等其他角色：压缩输入只关心对话流，跳过
                continue;
            }
        }
    }

    parts.join("\n\n")
}

/// 从 assistant 消息中提取的信息
pub(super) struct AssistantExtract {
    /// 已完成操作（动词开头的句子）
    pub(super) actions: Vec<String>,
    /// 关键决策（选择、决定类句子）
    pub(super) decisions: Vec<String>,
    /// 未命中动作/决策动词、但对理解上下文有价值的中文叙述碎片
    /// （按分号/冒号/句号切分后的句子，避免整段被截断成 200 字符而丢失推理链）
    pub(super) narratives: Vec<String>,
}

/// 从 assistant 消息内容中提取操作描述和关键决策
///
/// 识别中文和英文的操作动词，将句子分类为"操作"或"决策"
pub(super) fn extract_assistant_info(content: &str) -> AssistantExtract {
    let mut actions = Vec::new();
    let mut decisions = Vec::new();
    let mut narratives = Vec::new();

    // 操作动词（中文）：表示已完成的动作
    let action_verbs = [
        "读取了",
        "修改了",
        "创建了",
        "删除了",
        "添加了",
        "更新了",
        "修复了",
        "实现了",
        "重构了",
        "移动了",
        "重命名了",
        "安装了",
        "卸载了",
        "运行了",
        "测试了",
        "编译了",
        "部署了",
        "配置了",
        "初始化了",
        "写入了",
        "查看了",
        "分析了",
        "检查了",
        "验证了",
        "搜索了",
        "替换了",
        "插入",
        "追加",
    ];

    // 决策动词（中文）：表示选择和决定
    let decision_verbs = [
        "选择", "决定", "采用", "使用", "优先", "推荐", "Choose", "Decided", "Selected", "Opted",
    ];

    // 英文操作动词
    let action_verbs_en = [
        "Read",
        "Modified",
        "Created",
        "Deleted",
        "Added",
        "Updated",
        "Fixed",
        "Implemented",
        "Refactored",
        "Moved",
        "Renamed",
        "Installed",
        "Ran",
        "Tested",
        "Built",
        "Deployed",
        "Configured",
        "Wrote",
        "Analyzed",
        "Checked",
        "Verified",
        "Searched",
        "Replaced",
    ];

    // 按中文/英文句读分句处理（替代原按行处理）
    // 中文大模型常用"先…再…因此…"连句而非"- "列表，按行+动词前缀匹配会漏判，
    // 导致整段被截断成 200 字符；按句读切分后逐句分类，未命中的叙述碎片进 narratives 保留推理链。
    for sentence in split_sentences(content) {
        // 剥离行首列表/编号前缀
        let cleaned = sentence
            .trim_start_matches("- ")
            .trim_start_matches("* ")
            .trim_start_matches("+ ")
            .trim_start_matches("0. ")
            .trim_start_matches("1. ")
            .trim_start_matches("2. ")
            .trim_start_matches("3. ")
            .trim_start_matches("4. ")
            .trim_start_matches("5. ")
            .trim_start_matches("6. ")
            .trim_start_matches("7. ")
            .trim_start_matches("8. ")
            .trim_start_matches("9. ")
            .to_string();
        if cleaned.is_empty() {
            continue;
        }

        // 检查是否为操作描述
        let is_action = action_verbs.iter().any(|v| cleaned.starts_with(v))
            || action_verbs_en.iter().any(|v| {
                cleaned.starts_with(v)
                    || cleaned.starts_with(&format!("- {}", v))
                    || cleaned.starts_with(&format!("* {}", v))
            });

        // 检查是否为决策描述
        let is_decision = decision_verbs.iter().any(|v| cleaned.starts_with(v))
            || decision_verbs.iter().any(|v| {
                cleaned.starts_with(&format!("- {}", v)) || cleaned.starts_with(&format!("* {}", v))
            });

        if is_action {
            actions.push(cleaned);
        } else if is_decision {
            decisions.push(cleaned);
        } else if cleaned.chars().count() >= 6 {
            // 有实质内容的中文叙述碎片保存到 narratives，随后并入摘要，避免信息丢失
            narratives.push(cleaned);
        }
    }

    // 如果没有提取到任何结构化信息，将内容截断作为操作记录
    if actions.is_empty() && decisions.is_empty() && !content.trim().is_empty() {
        actions.push(truncate_str(content.trim(), 200));
    }

    AssistantExtract {
        actions,
        decisions,
        narratives,
    }
}

/// 按中英文句读标点切分句子，保留推理链碎片（替代整段截断，避免关键结论丢失）
///
/// 切分符：`；;。！？：:` 与换行。逗号不进切分符，避免把中文长句过度切碎。
pub(super) fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        current.push(ch);
        if matches!(ch, '；' | ';' | '。' | '！' | '？' | '：' | ':' | '\n') {
            let s = current.trim().to_string();
            if !s.is_empty() {
                sentences.push(s);
            }
            current = String::new();
        }
    }
    let tail = current.trim().to_string();
    if !tail.is_empty() {
        sentences.push(tail);
    }
    sentences
}

/// 将字符串截断到指定字符数
pub(super) fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_chars).collect();
        format!("{}...", truncated)
    }
}

/// 转义 XML 特殊字符（escape_xml_attr，确保结构化标签内容安全）
///
/// 在 XML 结构化输出中，文本内容可能包含 `&`、`<`、`>`、`"`、`'` 等字符，
/// 必须转义为对应的 XML 实体，否则破坏 <tag> 结构并导致 LLM 解析错误。
pub(super) fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
