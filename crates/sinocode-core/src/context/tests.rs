// =============================================================================
// SinoCode Core - 上下文：单元测试
// =============================================================================

use super::*;
use sinocode_models::types::ChatMessage;

// =====================================================================
// v2 压缩机制升级的单元测试
// =====================================================================

/// 高保真序列化：用户消息 / tool_calls / 工具结果按差异化预算保留
#[test]
fn test_serialize_conversation_basic_roles() {
    let messages = [
        ChatMessage::user("请帮我修复登录 bug"),
        ChatMessage {
            id: None,
            role: "assistant".to_string(),
            content: sinocode_models::types::MessageContent::text("我先查看相关文件"),
            tool_calls: Some(vec![sinocode_models::types::ToolCall {
                id: "tc_1".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "read_file".to_string(),
                    arguments: r#"{"file_path":"src/auth.rs"}"#.to_string(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        },
        ChatMessage {
            id: None,
            role: "tool".to_string(),
            content: sinocode_models::types::MessageContent::text("fn login() -> Result"),
            tool_calls: None,
            tool_call_id: Some("tc_1".to_string()),
            name: Some("read_file".to_string()),
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        },
    ];

    let refs: Vec<&ChatMessage> = messages.iter().collect();
    let text = serialize_conversation_for_compaction(&refs);

    // 用户消息保留
    assert!(
        text.contains("请帮我修复登录 bug"),
        "用户消息应保留: {}",
        text
    );
    // tool_calls 序列化为紧凑格式（v2 关键改进：旧实现完全丢失）
    assert!(
        text.contains("read_file(file_path=src/auth.rs)"),
        "tool_calls 应序列化: {}",
        text
    );
    // 工具结果保留
    assert!(text.contains("fn login() -> Result"));
    // 助手正文保留
    assert!(text.contains("我先查看相关文件"));
}

/// 高保真序列化：长用户消息截断到 4000 字符，超长工具结果截断到 2000 字符
#[test]
fn test_serialize_conversation_truncation_budgets() {
    let long_user: String = "用".repeat(5_000);
    let long_tool: String = "x".repeat(3_000);

    let messages = [
        ChatMessage::user(&long_user),
        ChatMessage {
            id: None,
            role: "tool".to_string(),
            content: sinocode_models::types::MessageContent::text(long_tool),
            tool_calls: None,
            tool_call_id: None,
            name: Some("run_command".to_string()),
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        },
    ];
    let refs: Vec<&ChatMessage> = messages.iter().collect();
    let text = serialize_conversation_for_compaction(&refs);

    // 用户消息 4000 截断标记
    assert!(text.contains("…[已截断]"), "超长用户消息应有截断标记");
    // 工具结果 2000 截断
    assert!(
        !text.contains(&"x".repeat(2_100)),
        "超长工具结果应截断到 2000"
    );
}

/// 序列化：关键状态消息（todo/plan）完整保留不截断
#[test]
fn test_serialize_conversation_critical_state_kept_full() {
    let todo_content = format!("任务列表已更新\n{}", "[ ] 待办项".repeat(150));

    let messages = [ChatMessage::user(&todo_content)];
    let refs: Vec<&ChatMessage> = messages.iter().collect();
    let text = serialize_conversation_for_compaction(&refs);

    // 关键状态不应带截断标记（完整保留）
    assert!(!text.contains("…[已截断]"), "关键状态消息应完整保留");
    assert!(text.contains("任务列表已更新"));
}

/// 序列化：few-shot 示例被跳过
#[test]
fn test_serialize_conversation_skips_fewshot() {
    let messages = [
        ChatMessage {
            id: None,
            role: "user".to_string(),
            content: sinocode_models::types::MessageContent::text("fewshot 示例内容"),
            tool_calls: None,
            tool_call_id: None,
            name: Some("fewshot".to_string()),
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        },
        ChatMessage::user("真实用户消息"),
    ];
    let refs: Vec<&ChatMessage> = messages.iter().collect();
    let text = serialize_conversation_for_compaction(&refs);

    assert!(!text.contains("fewshot 示例内容"), "few-shot 应被跳过");
    assert!(text.contains("真实用户消息"));
}

#[test]
fn test_token_budget_default() {
    let budget = TokenBudget::default();
    assert_eq!(budget.total_capacity, DEFAULT_TOKEN_BUDGET);
    assert!(budget.fixed_overhead() > 0);
    assert!(budget.available_dynamic() > 0);
}

#[test]
fn test_token_estimation() {
    let text = "Hello, 你好！这是一个测试。";
    let tokens = TokenCounter::count_tokens(text);
    // 粗略估算：字符数 / 4
    assert!(tokens > 0);
}

#[test]
fn test_prompt_builder_add_system() {
    let budget = TokenBudget::default();
    let mut builder = PromptBuilder::new(budget, 150_000);

    builder
        .add_system_prompt("You are a helpful assistant.".to_string())
        .unwrap();
    assert_eq!(builder.message_count(), 1);
    assert!(builder.token_usage() > 0);
}

/// 系统提示词必须包含「规划/分析前先探索项目」规则，
/// 防止模型未读取项目文件就输出方案对比/推荐技术栈（回归测试）
#[test]
fn test_system_prompt_requires_exploration_before_planning() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("Explore before planning"),
        "系统提示词应包含「规划前先探索」规则"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("list_directory"),
        "系统提示词应要求先 list_directory 探索项目"
    );
}

/// 系统提示词必须要求编号列表每项独占一行（回归测试）
#[test]
fn test_system_prompt_requires_list_newline() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("each list item on its own line"),
        "系统提示词应要求列表每项独占一行"
    );
}

/// 总结内容契约（2026-11-20，TUI/REPL 完成总结完善）：
/// ① 逐项对照用户原始请求、每个问题/子项都要作答（不得只报工作量）；
/// ② 必要时给 1-3 条下一步建议；
/// ③ 终端宿主保持精简。三处文案（默认提示词 / TASK_SUMMARY_INSTRUCTION /
/// Goal Gate 7.6 续写提示）同口径，本用例钉住默认提示词这一份。
#[test]
fn test_system_prompt_summary_answers_questions_and_suggests_next_steps() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("A summary must cover three things"),
        "系统提示词应包含总结内容三要素契约"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("multiple questions must each be answered"),
        "总结应要求逐项回答用户提出的问题，不得只报工作量"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("1-3 concrete suggestions"),
        "总结应要求必要时给出下一步建议"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("Terminal (TUI/REPL) summaries use a brief list"),
        "总结应要求终端宿主保持精简（参考 GUI 但更简洁）"
    );
}

/// 系统提示词必须包含「调用工具前先备齐全部必填参数」硬约束（回归测试）
#[test]
fn test_system_prompt_requires_all_required_args_before_tool_call() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("Gather all required parameters before calling"),
        "系统提示词应包含调用工具前必须备齐全部必填参数的硬约束"
    );
    // v1.0.478：该条作为「工具使用铁律」之一列入「工具使用」段
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("Tool-use iron rules"),
        "系统提示词应把工具调用规则显式标注为「工具使用铁律」清单"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("Gather all required parameters before calling"),
        "备齐必填参数应是「工具使用铁律」的第 1 条"
    );
}

/// v1.0.646 回归：想好即做——reasoning 里成形的计划必须当轮发出真实调用，
/// 不得用 echo 占位文本替代（2026-12-10 22:22 会话 ~40 轮占位事故）。
#[test]
fn test_system_prompt_forbids_placeholder_and_requires_same_turn_action() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("A plan formed in your reasoning is not progress"),
        "系统提示词应要求计划成形后当轮发出真实工具调用"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("placeholder"),
        "系统提示词应明确禁止 echo/print 占位命令替代真实调用"
    );
    // 延迟工具可直接按名调用：首次调用自动装载 schema 并执行
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("auto-loads the schema"),
        "系统提示词应说明延迟工具首次调用自动装载并立即执行，不必等待"
    );
    // 探索有界：知道改哪些文件后当轮就动手，不再反复重读/重规划
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("Exploration is bounded"),
        "系统提示词应给探索设边界，防止想好之后反复拖延"
    );
}

/// v1.0.646 回归：并行子代理段与 fan-out 拦截文案同口径——一次调用、
/// 超额自动分批，不得再教模型「每批最多 4 个、多了自己拆」。
#[test]
fn test_subagent_section_matches_auto_batching_semantics() {
    use super::prompt_sections::SUBAGENT_PARALLEL_SECTION;
    assert!(
        SUBAGENT_PARALLEL_SECTION.contains("ONE call"),
        "并行子代理段应要求合并进一次调用"
    );
    assert!(
        SUBAGENT_PARALLEL_SECTION.contains("auto-batched"),
        "并行子代理段应说明超额自动分批"
    );
    assert!(
        !SUBAGENT_PARALLEL_SECTION.contains("at most 4 per batch"),
        "不得保留与自动分批冲突的旧手工分批口径"
    );
}

/// 系统提示词必须要求最终消息自成完整答复（对标 ZCode：用户看不到中间过程）。
#[test]
fn test_system_prompt_requires_complete_final_message() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("final message must be self-contained"),
        "系统提示词应要求最终消息包含结论/改动/验证结果"
    );
}

/// 进展播报契约（对标 DSH `context/progress-updates`）：开始前与自然检查点各给
/// 1–2 句「刚发现/刚完成什么、下一步做什么」。
///
/// 2026-12-21 会话实证：整轮 71 步助手消息正文全空（content=null），折叠摘要
/// 拿不到任何可见进展，只能写「没有产生新的实质结论」。播报要求让中间过程
/// 变成可见正文，同时要求挂在下一个工具调用上，避免多花一轮。
#[test]
fn test_system_prompt_requires_progress_narration() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("Narrate progress"),
        "系统提示词应要求边做边给用户进展"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT
            .contains("one or two sentences when you start and at each phase change"),
        "播报应限定在「开始前 + 每个阶段变化」各 1–2 句，避免变成流水账"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("rather than spending a turn on them alone"),
        "播报必须挂在下一个工具调用上，不得单独占一轮（多一轮就多一次请求）"
    );
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("final summary stays separate"),
        "中间播报与最终总结必须区分，避免模型用播报代替总结"
    );
}

/// 任务明确时不得以「要不要我…」等待确认（对标 ZCode 的自主执行契约）。
#[test]
fn test_system_prompt_forbids_permission_seeking() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("shall I"),
        "系统提示词应禁止在任务明确时讨要确认"
    );
}

/// 工具被拒后不得原样重试（权限/hook 拒绝 = 用户否决）。
#[test]
fn test_system_prompt_denied_tool_not_retried() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("never retry unchanged"),
        "系统提示词应说明被拒绝的调用不要原样重试"
    );
}

/// 禁止编造 URL/链接/引用/路径。
#[test]
fn test_system_prompt_no_url_fabrication() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("Never fabricate URLs"),
        "系统提示词应禁止编造 URL 与引用"
    );
}

/// 上下文压缩后应继续推进，而不是提前收尾。
#[test]
fn test_system_prompt_continues_after_compaction() {
    assert!(
        DEFAULT_SYSTEM_PROMPT.contains("auto-summarized and continues"),
        "系统提示词应说明压缩后继续任务"
    );
}

/// 项目指令必须带优先级声明，且声明保全安全/如实汇报。
#[test]
fn test_project_instructions_declare_priority() {
    let budget = TokenBudget::default();
    let mut builder = PromptBuilder::new(budget, 150_000);
    builder
        .add_project_instructions("项目约定：用 tabs。".to_string())
        .unwrap();

    let (static_part, _, _) = builder.build_system_message_split();
    assert!(
        static_part
            .contains("Project instructions override the general conventions of this prompt"),
        "项目指令前应有优先级声明，实际: {static_part}"
    );
    assert!(
        static_part.contains("security and honest reporting cannot be overridden"),
        "优先级声明必须保留安全与如实汇报要求"
    );
    assert!(static_part.contains("<project_instructions>"));
}

/// 会话指导按真实工具表裁剪：子代理不可用时不得教模型调用 `run_subagents_parallel`。
#[test]
fn test_subagent_section_gated_by_tool_table() {
    // 未注入工具表（未知）→ 保持既有行为，照常注入
    let builder = PromptBuilder::new(TokenBudget::default(), 150_000);
    let (static_part, _, _) = builder.build_system_message_split();
    assert!(
        static_part.contains("## Parallel subagents"),
        "未注入工具表时应保留子代理段落（向后兼容）"
    );

    // 有 run_subagents_parallel（常态）→ 注入
    let mut builder = PromptBuilder::new(TokenBudget::default(), 150_000);
    builder.set_available_tools(
        [
            "read_file".to_string(),
            "run_subagents_parallel".to_string(),
        ]
        .into_iter()
        .collect(),
    );
    let (static_part, _, _) = builder.build_system_message_split();
    assert!(
        static_part.contains("## Parallel subagents"),
        "子代理工具可用时应注入并行指导"
    );

    // 工具表里没有它 → 整段不注入
    let mut builder = PromptBuilder::new(TokenBudget::default(), 150_000);
    builder.set_available_tools(["read_file".to_string()].into_iter().collect());
    let (static_part, _, _) = builder.build_system_message_split();
    assert!(
        !static_part.contains("## Parallel subagents"),
        "子代理工具不可用时不得注入并行指导，实际: {static_part}"
    );
    assert!(
        !static_part.contains("run_subagents_parallel"),
        "不得在提示词中提未注册的工具名"
    );
    // 与工具无关的规则保持不变
    assert!(static_part.contains("## Tool-use iron rules"));
}

#[test]
fn test_prompt_builder_ordering() {
    let budget = TokenBudget::default();
    let mut builder = PromptBuilder::new(budget, 150_000);

    // 按任意顺序添加
    builder.add_user_message("用户消息".to_string()).unwrap();
    builder.add_system_prompt("系统指令".to_string()).unwrap();
    builder
        .add_project_instructions("项目指令".to_string())
        .unwrap();

    // build() 应该按优先级排序
    let messages = builder.build();
    assert_eq!(messages[0].source, MessageSource::System);
    assert_eq!(messages[1].source, MessageSource::Project);
    assert_eq!(messages[2].source, MessageSource::User);
}

#[test]
fn test_needs_compaction() {
    let budget = TokenBudget::default();
    let mut builder = PromptBuilder::new(budget, 100);

    // 添加大量内容触发压缩
    let large_text = "a".repeat(1000);
    builder.add_user_message(large_text).unwrap();
    assert!(builder.needs_compaction());
}

/// 回归测试：needs_compaction_for_messages 必须基于实际消息估算，
/// 即使 budget.used 未被更新（模拟 Agent 循环直接操作 self.messages 的场景）
#[test]
fn test_needs_compaction_for_messages_uses_actual_messages() {
    let budget = TokenBudget::for_model(200_000);
    let ctx = ContextManager::new(budget.clone(), 150_000);

    // 少量消息：不触发压缩
    let small_messages = vec![
        ChatMessage::user("你好".to_string()),
        ChatMessage::assistant("你好，有什么可以帮你？".to_string()),
    ];
    assert!(!ctx.needs_compaction_for_messages(&small_messages));

    // 大量消息（估算 token 超过 150_000 阈值）：触发压缩
    // 即使 budget.used 仍为 0（模拟循环中未同步用量的场景）
    assert_eq!(ctx.token_usage(), 0, "前置条件：budget.used 未被更新");
    let big_text = "x".repeat(800_000);
    let big_messages = vec![ChatMessage::user(big_text)];
    assert!(
        ctx.needs_compaction_for_messages(&big_messages),
        "基于实际消息估算应触发压缩，即使 budget.used 为 0"
    );
}

/// few-shot 示例必须语言中立：不包含 Rust 特定文件名/命令/语法，
/// 避免模型探索新项目时默认按 Rust 项目处理（回归测试）
#[test]
fn test_few_shot_messages_are_language_neutral() {
    let budget = TokenBudget::default();
    let builder = PromptBuilder::new(budget, 150_000);
    let messages = builder.build_few_shot_messages();
    // 精简后：2 个示例（读取编辑 + 并行搜索），每个示例 4-5 条消息，共 9 条
    assert!(
        messages.len() >= 6 && messages.len() <= 12,
        "few-shot 应包含精简后的消息（6-12 条），实际: {}",
        messages.len()
    );

    let joined: String = messages
        .iter()
        .map(|m| m.content.as_text())
        .collect::<Vec<_>>()
        .join("\n");

    // Rust 特定内容不应出现在 few-shot 示例中
    for banned in [
        "main.rs",
        "lib.rs",
        "cargo",
        "println",
        "*.rs",
        "parse_config",
        "tokio",
    ] {
        assert!(
            !joined.to_lowercase().contains(banned),
            "few-shot 不应包含 Rust 特定内容 '{}'，否则会诱导模型默认按 Rust 项目处理",
            banned
        );
    }

    // 语言中立示例应存在（文档编辑 + 通用配置搜索）
    assert!(
        joined.contains("docs/guide.md"),
        "应包含语言中立的文档编辑示例"
    );
    assert!(joined.contains("config.ini"), "应包含通用配置文件搜索示例");
}

/// few-shot 必须演示「进展播报 + 工具调用同一条消息」。
///
/// 只发工具调用、正文留空的示例会把默认提示词的播报契约教反：2026-12-21 会话
/// 71 步助手消息正文全空（content=null），折叠摘要因此拿不到任何可见进展。
/// 示例是比指令更强的信号，两者必须同口径。
#[test]
fn test_few_shot_demonstrates_progress_narration_with_tool_calls() {
    let builder = PromptBuilder::new(TokenBudget::default(), 150_000);
    let messages = builder.build_few_shot_messages();
    let narrated: Vec<String> = messages
        .iter()
        .filter(|m| {
            m.role == "assistant" && m.tool_calls.as_ref().is_some_and(|tcs| !tcs.is_empty())
        })
        .map(|m| m.content.as_text())
        .collect();
    assert!(
        !narrated.is_empty(),
        "few-shot 应含带工具调用的助手消息（否则示例不成立）"
    );
    assert!(
        narrated.iter().any(|t| !t.trim().is_empty()),
        "至少一条带工具调用的示例必须同时给出进展播报，否则示例在教模型正文留空"
    );
}

/// v1.0.389 回归（会话污染根治）：few-shot 块必须自带"虚构示例"框架，
/// 且每条示例 user 消息都带内联标记。
///
/// 事故：9-25 08:03 新会话问"你现在用的模型名是啥"，模型答完模型名后继续输出
/// "config 相关文件：src/config.ini …；包含 TODO 的代码行：src/config.ini:12 →
/// TODO: 补充超时处理"——与示例 2 的假 tool_result 逐字吻合。根因是示例以真实
/// user/assistant/tool 形态注入，新会话（compaction_count=0）又没有任何
/// "这是示例"的说明。
#[test]
fn test_few_shot_messages_carry_fiction_frame() {
    let budget = TokenBudget::default();
    let builder = PromptBuilder::new(budget, 150_000);
    let messages = builder.build_few_shot_messages();

    // 块首框架：虚构声明 + 明确禁止
    let first = messages.first().expect("few-shot 不应为空");
    assert_eq!(first.role, "user", "块首框架应为 user 消息（紧随系统前缀）");
    let first_text = first.content.as_text();
    assert!(
        first_text.contains("虚构演示"),
        "块首必须声明内容为虚构: {}",
        first_text
    );
    assert!(
        first_text.contains("禁止执行"),
        "块首必须明确禁止执行示例: {}",
        first_text
    );
    assert!(
        first_text.contains("session-context"),
        "块首必须说明示例边界（其后带 session-context 的才是真实对话）: {}",
        first_text
    );

    // 每条示例 user 消息都带内联标记（即使框架消息被剥离也不会误读为真实请求）
    for m in messages.iter().filter(|m| m.role == "user") {
        let t = m.content.as_text();
        let is_frame = t.contains("【以下为工具调用格式示例");
        assert!(
            is_frame || t.contains("【示例·虚构】"),
            "示例 user 消息必须带内联虚构标记，实际开头: {}",
            t.chars().take(40).collect::<String>()
        );
    }

    // 全部消息都带 fewshot 标记：压缩摘要/会话序列化会据此跳过
    assert!(
        messages
            .iter()
            .all(|m| m.name.as_deref() == Some("fewshot")),
        "few-shot 块内所有消息都应带 name=fewshot"
    );
}

#[test]
fn test_build_system_message_split_three_tiers() {
    let budget = TokenBudget::default();
    let mut builder = PromptBuilder::new(budget, 150_000);

    // 静态度：系统提示词 + 开发者指令 + 项目指令
    builder
        .add_system_prompt("你是 AI 助手".to_string())
        .unwrap();
    builder
        .add_developer_instructions("开发者指令".to_string())
        .unwrap();
    builder
        .add_project_instructions("项目指令".to_string())
        .unwrap();
    // 静态度：Skills 元数据（已前移）
    builder
        .add_skills_metadata("skills 元数据列表".to_string())
        .unwrap();
    // 半动态段：目录指令
    builder
        .add_directory_instructions("目录指令内容".to_string(), 0)
        .unwrap();
    // 动态段：活跃规则
    builder.add_rules("活跃规则内容".to_string()).unwrap();

    let (static_part, semi_part, dynamic_part) = builder.build_system_message_split();

    // 静态前缀包含系统/开发者/项目/Skills
    assert!(static_part.contains("你是 AI 助手"));
    assert!(static_part.contains("开发者指令"));
    assert!(static_part.contains("项目指令"));
    assert!(static_part.contains("skills 元数据列表"));
    // Skills 元数据已从动态段前移，动态段不应再包含
    assert!(!dynamic_part.contains("skills 元数据列表"));

    // 半动态中段包含目录指令
    assert!(semi_part.contains("目录指令内容"));

    // 动态后缀包含活跃规则
    assert!(dynamic_part.contains("活跃规则内容"));
}

// =========================================================================
// 上下文压缩测试
// =========================================================================

#[test]
fn test_compact_preserves_system_messages() {
    let budget = TokenBudget::default();
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("你好"),
        ChatMessage::assistant("你好！有什么可以帮助你的？"),
        ChatMessage::user("帮我写代码"),
        ChatMessage::assistant("好的，我来帮你"),
        ChatMessage::user("继续"),
    ];

    let result = ctx.compact(&messages);

    // 系统消息应该保留
    assert!(result
        .iter()
        .any(|m| m.role == "system" && m.content.as_text() == "系统指令"));
    assert_eq!(ctx.compaction_count, 1);
}

#[test]
fn test_compact_preserves_recent_messages() {
    // 显式使用较小的 keep_recent_count，使下方 9 条消息能触发压缩
    let budget = TokenBudget {
        keep_recent_count: 4,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("第一条"),
        ChatMessage::assistant("回复1"),
        ChatMessage::user("第二条"),
        ChatMessage::assistant("回复2"),
        ChatMessage::user("第三条"),
        ChatMessage::assistant("回复3"),
        ChatMessage::user("第四条"),
        ChatMessage::assistant("回复4"),
        ChatMessage::user("最近的用户消息"),
        ChatMessage::assistant("最近的助手回复"),
    ];

    let result = ctx.compact(&messages);

    // 最近 4 条消息应该原样保留
    assert!(result
        .iter()
        .any(|m| m.content.as_text() == "最近的用户消息"));
    assert!(result
        .iter()
        .any(|m| m.content.as_text() == "最近的助手回复"));

    // 应该有摘要消息（XML 格式）
    assert!(result
        .iter()
        .any(|m| m.content.as_text().contains("<compaction")));
}

#[test]
fn test_compact_no_compress_when_few_messages() {
    let budget = TokenBudget::default();
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("你好"),
        ChatMessage::assistant("你好！"),
    ];

    let result = ctx.compact(&messages);

    // 消息少，不应生成摘要
    assert!(!result
        .iter()
        .any(|m| m.content.as_text().contains("<compaction")));
    // 原始消息应全部保留
    assert_eq!(result.len(), 3);
}

#[test]
fn test_compact_extracts_actions() {
    let budget = TokenBudget {
        keep_recent_count: 4,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("帮我读文件"),
        ChatMessage::assistant("读取了 src/main.rs，发现入口函数\n修改了 src/lib.rs，添加了新模块"),
        ChatMessage::user("继续"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("再读一个"),
        ChatMessage::assistant("读取了 config.toml"),
        ChatMessage::user("完成"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("结束"),
    ];

    let result = ctx.compact(&messages);

    // 摘要中应包含操作信息（XML 格式）
    let summary_msg = result.iter().find(|m| m.content.contains("<compaction"));
    assert!(summary_msg.is_some());
    let summary = &summary_msg.unwrap().content;
    assert!(summary.contains("<actions>"));
}

#[test]
fn test_compact_extracts_tool_summaries() {
    let budget = TokenBudget {
        keep_recent_count: 4,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 150_000);

    let mut tool_msg = ChatMessage::tool_result("call_1", "这是工具返回的很长很长的结果内容");
    tool_msg.name = Some("read_file".to_string());

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("读文件"),
        ChatMessage::assistant("我来读取文件"),
        tool_msg,
        ChatMessage::user("继续"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("再读"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("继续2"),
        ChatMessage::assistant("好的"),
    ];

    let result = ctx.compact(&messages);

    // 摘要中应包含工具调用摘要（XML 格式）
    let summary_msg = result.iter().find(|m| m.content.contains("<compaction"));
    assert!(summary_msg.is_some());
    let summary = &summary_msg.unwrap().content;
    assert!(summary.contains("<tool_calls>"));
    assert!(summary.contains("read_file"));
}

#[test]
fn test_extract_assistant_info_chinese() {
    let info = extract_assistant_info("读取了 src/main.rs\n修改了 src/lib.rs\n选择使用 tokio");
    assert!(info.actions.iter().any(|a| a.contains("读取了")));
    assert!(info.actions.iter().any(|a| a.contains("修改了")));
    assert!(info.decisions.iter().any(|d| d.contains("选择")));
}

#[test]
fn test_extract_assistant_info_english() {
    let info = extract_assistant_info("Read the file\n- Modified the config\nDecided to use async");
    assert!(info.actions.iter().any(|a| a.contains("Read")));
    assert!(info.actions.iter().any(|a| a.contains("Modified")));
    assert!(info.decisions.iter().any(|d| d.contains("Decided")));
}

#[test]
fn test_extract_assistant_info_fallback() {
    // 没有匹配动词时，整段内容截断作为操作
    let info = extract_assistant_info("这是一段普通文本，没有操作动词");
    assert_eq!(info.actions.len(), 1);
    assert!(info.decisions.is_empty());
}

#[test]
fn test_truncate_str() {
    assert_eq!(truncate_str("hello", 10), "hello");
    assert_eq!(truncate_str("hello world", 5), "hello...");
    // 中文字符
    let long_chinese = "你好世界这是一段很长的中文文本";
    let result = truncate_str(long_chinese, 5);
    assert!(result.ends_with("..."));
}

#[test]
fn test_content_char_boundary_ascii() {
    // ASCII：每个字符 1 字节，boundary 等于 max_bytes
    assert_eq!(content_char_boundary("hello world", 5), 5);
    assert_eq!(
        &"hello world"[..content_char_boundary("hello world", 5)],
        "hello"
    );
}

#[test]
fn test_content_char_boundary_chinese() {
    // 中文：每个字符 3 字节，截断到 4 字节应回退到 3 字节边界（1 个字符）
    let s = "你好世界";
    assert_eq!(s.len(), 12); // 4 个中文字符 = 12 字节
                             // 截断到 4 字节 -> 回退到 3 字节（第一个字符后）
    assert_eq!(content_char_boundary(s, 4), 3);
    assert_eq!(&s[..content_char_boundary(s, 4)], "你");
    // 截断到 6 字节 -> 正好在字符边界
    assert_eq!(content_char_boundary(s, 6), 6);
    assert_eq!(&s[..content_char_boundary(s, 6)], "你好");
}

#[test]
fn test_content_char_boundary_emoji() {
    // Emoji：每个 emoji 4 字节
    let s = "😀😁😂";
    assert_eq!(s.len(), 12); // 3 个 emoji = 12 字节
                             // 截断到 5 字节 -> 回退到 4 字节（第一个 emoji 后）
    assert_eq!(content_char_boundary(s, 5), 4);
    assert_eq!(&s[..content_char_boundary(s, 5)], "😀");
}

#[test]
fn test_content_char_boundary_no_truncation_needed() {
    // max_bytes >= len：返回完整长度
    assert_eq!(content_char_boundary("hello", 10), 5);
    assert_eq!(content_char_boundary("你好", 100), 6);
}

#[test]
fn test_truncate_str_boundary_function() {
    // ASCII
    assert_eq!(truncate_str_boundary("hello world", 5), "hello");
    // 中文：不切坏多字节字符
    assert_eq!(truncate_str_boundary("你好世界", 7), "你好"); // 7 -> 6
                                                              // 完整保留
    assert_eq!(truncate_str_boundary("hi", 100), "hi");
}

#[test]
fn test_compaction_threshold_tokens() {
    // 200K * 0.80 = 160K
    assert_eq!(compaction_threshold_tokens(200_000), 160_000);
    // 100K * 0.80 = 80K
    assert_eq!(compaction_threshold_tokens(100_000), 80_000);
}

#[test]
fn test_critical_threshold_tokens() {
    // 200K * 0.95 = 190K
    assert_eq!(critical_threshold_tokens(200_000), 190_000);
    // 100K * 0.95 = 95K
    assert_eq!(critical_threshold_tokens(100_000), 95_000);
}

#[test]
fn test_approx_tokens_from_chars() {
    // 4000 字符 / 4 = 1000 tokens
    assert_eq!(approx_tokens_from_chars(4000), 1000);
    // 0 字符 = 0 tokens
    assert_eq!(approx_tokens_from_chars(0), 0);
    // 3 字符 = 0 tokens（整数除法）
    assert_eq!(approx_tokens_from_chars(3), 0);
}

#[test]
fn test_token_budget_threshold_methods() {
    let mut budget = TokenBudget {
        used: 100_000,
        ..Default::default()
    };
    // 300K 容量，80% = 240K，95% = 285K
    assert!(!budget.is_compaction_threshold_reached());
    assert!(!budget.is_critical_threshold_reached());
    assert!(budget.usage_ratio() < 0.80);

    budget.used = 250_000;
    assert!(budget.is_compaction_threshold_reached());
    assert!(!budget.is_critical_threshold_reached());
    assert!(budget.usage_ratio() >= 0.80 && budget.usage_ratio() < 0.95);

    budget.used = 290_000;
    assert!(budget.is_compaction_threshold_reached());
    assert!(budget.is_critical_threshold_reached());
    assert!(budget.usage_ratio() >= 0.95);
}

#[test]
fn test_safe_compaction_cutoff_keeps_tool_use_with_tool_result() {
    // 保留段含 tool_result 时，其配对的 tool_use 必须也保留
    let tool_use = ChatMessage::assistant_with_tools(
        "",
        vec![ToolCall {
            id: "call_1".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "read".to_string(),
                arguments: "{\"file\":\"src/lib.rs\"}".to_string(),
            },
        }],
    );
    let tool_result = ChatMessage::tool_result("call_1", "ok");
    let messages = vec![
        ChatMessage::user("old"),
        tool_use,
        tool_result,
        ChatMessage::user("new"),
    ];
    // initial_cutoff=2 会把 tool_use 放入丢弃段，safe_compaction_cutoff 应回退到 1
    assert_eq!(safe_compaction_cutoff(&messages, 2), 1);
}

#[test]
fn test_safe_compaction_cutoff_no_tool_messages() {
    // 无 tool 消息时，cutoff 不变
    let messages = vec![
        ChatMessage::user("a"),
        ChatMessage::assistant("b"),
        ChatMessage::user("c"),
        ChatMessage::assistant("d"),
    ];
    assert_eq!(safe_compaction_cutoff(&messages, 2), 2);
}

#[test]
fn test_safe_compaction_cutoff_already_paired() {
    // tool_use 和 tool_result 都在保留段，cutoff 不变
    let tool_use = ChatMessage::assistant_with_tools(
        "",
        vec![ToolCall {
            id: "call_1".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "read".to_string(),
                arguments: "{}".to_string(),
            },
        }],
    );
    let tool_result = ChatMessage::tool_result("call_1", "ok");
    let messages = vec![
        ChatMessage::user("old"),
        ChatMessage::assistant("old reply"),
        tool_use,
        tool_result,
    ];
    // cutoff=2 保留 [tool_use, tool_result]，已配对，不变
    assert_eq!(safe_compaction_cutoff(&messages, 2), 2);
}

#[test]
fn test_safe_compaction_cutoff_multiple_interleaved() {
    // 多个交错 tool_use/tool_result 对，全部需配对
    let tc = |id: &str| ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "read".to_string(),
            arguments: "{}".to_string(),
        },
    };
    let messages = vec![
        ChatMessage::user("old1"),
        ChatMessage::assistant_with_tools("", vec![tc("c1")]),
        ChatMessage::tool_result("c1", "r1"),
        ChatMessage::assistant_with_tools("", vec![tc("c2")]),
        ChatMessage::tool_result("c2", "r2"),
        ChatMessage::user("new"),
    ];
    // cutoff=4 保留 [tool_result(c2), user(new)]，c2 的 tool_use 在丢弃段
    // 应回退到包含 c2 的 tool_use（idx=3），即 cutoff=3
    assert_eq!(safe_compaction_cutoff(&messages, 4), 3);
}

// v1.0.414 S5：工具输出行级硬上限（对标 Pi truncate.ts）
#[test]
fn test_hard_cap_tool_output_passthrough_when_within_limits() {
    let small = "line1\nline2\n";
    assert_eq!(hard_cap_tool_output(small), small);

    let exactly_lines: String = (0..TOOL_OUTPUT_HARD_MAX_LINES)
        .map(|i| format!("L{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(hard_cap_tool_output(&exactly_lines), exactly_lines);
}

#[test]
fn test_hard_cap_tool_output_line_limit_keeps_whole_lines() {
    let raw: String = (0..3000)
        .map(|i| format!("line-{i:04}"))
        .collect::<Vec<_>>()
        .join("\n");
    let result = hard_cap_tool_output(&raw);

    assert!(result.contains("OUTPUT HARD-LIMIT TRUNCATED"));
    assert!(result.contains("total 3000 lines"));
    // 正文部分（截断标记前）必须恰好 2000 行且全部完整
    let body = result.split("\n\n⚠️").next().unwrap();
    let body_lines: Vec<&str> = body.split('\n').collect();
    assert_eq!(body_lines.len(), TOOL_OUTPUT_HARD_MAX_LINES);
    assert_eq!(body_lines.first(), Some(&"line-0000"));
    assert_eq!(body_lines.last(), Some(&"line-1999"));
    // 不得出现半截行
    assert!(body_lines.iter().all(|l| l.len() == 9));
}

#[test]
fn test_hard_cap_tool_output_byte_limit_hits_first() {
    // 每行 40 ASCII 字节（5 位序号 + 35 个 x）+ 换行；
    // 2000 行 ≈ 82KB > 50KB → 字节限先到
    let raw: String = (0..2000)
        .map(|i| format!("{i:05}{}", "x".repeat(35)))
        .collect::<Vec<_>>()
        .join("\n");
    let result = hard_cap_tool_output(&raw);
    assert!(result.contains("OUTPUT HARD-LIMIT TRUNCATED"));

    let body = result.split("\n\n⚠️").next().unwrap();
    let body_lines = body.split('\n').count();
    assert!(
        body_lines < TOOL_OUTPUT_HARD_MAX_LINES,
        "字节限应先于行限触发"
    );
    // 整行边界：正文每行仍是完整的 40 字节
    assert!(body.lines().all(|l| l.len() == 40));
    // 正文（不含标记）不超过 50KB
    assert!(body.len() <= TOOL_OUTPUT_HARD_MAX_BYTES);
}

#[test]
fn test_hard_cap_tool_output_first_giant_line_cjk_boundary() {
    // 首行 60KB（20000 个中文，每字 3 字节 = 60000 字节）
    let giant = "中".repeat(20_000);
    let result = hard_cap_tool_output(&giant);
    assert!(result.contains("character boundary"));

    let body = result.split("\n\n⚠️").next().unwrap();
    assert!(body.len() <= TOOL_OUTPUT_HARD_MAX_BYTES);
    // 切在 UTF-8 字符边界 → 内容必须仍全部是完整的「中」字
    assert!(body.chars().all(|c| c == '中'));
    assert!(body.is_char_boundary(body.len()));
    assert!(body.len().is_multiple_of(3));
}

#[test]
fn test_guard_context_overflow_applies_hard_cap_even_without_pressure() {
    // 预算充裕（动态阈值绝不命中），但输出 3000 行 → 仍须硬截断
    let raw: String = (0..3000)
        .map(|i| format!("row{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let result = guard_context_overflow("read_file", &raw, 0, 10_000_000);
    assert!(
        result.contains("OUTPUT HARD-LIMIT TRUNCATED"),
        "无上下文压力时行级硬上限也必须生效"
    );
    let body = result.split("\n\n⚠️").next().unwrap();
    assert_eq!(body.split('\n').count(), TOOL_OUTPUT_HARD_MAX_LINES);
}

#[test]
fn test_emergency_truncate_tool_result_preserves_head_tail() {
    // R13-DEP-001：`&"x".repeat(200)` 改用 `as_str()`。
    // 引入 rhai 后其依赖的 smartstring 会参与 `Add` 的候选解析，
    // 使 `String + &String` 不再匹配（曾报 E0277）。
    // 显式取 `&str` 可同时匹配 std 的 `impl Add<&str> for String`。
    let content = "HEAD".to_string() + "x".repeat(200).as_str() + "TAIL";
    let result = emergency_truncate_tool_result(&content, 100);
    assert!(result.starts_with("HEAD"));
    assert!(result.ends_with("TAIL"));
    assert!(result.contains("truncated"));
}

#[test]
fn test_emergency_truncate_tool_results_batch() {
    let mut messages = vec![
        ChatMessage::tool_result("c1", "a".repeat(50)),
        ChatMessage::tool_result("c2", "b".repeat(200)),
        ChatMessage::user("keep"),
    ];
    let count = emergency_truncate_tool_results(&mut messages, 100);
    assert_eq!(count, 1);
    // 短消息不变
    assert_eq!(messages[0].content.as_text().chars().count(), 50);
    // 长消息被截断
    assert!(messages[1].content.as_text().contains("truncated"));
}

#[test]
fn test_is_request_payload_too_large_error() {
    assert!(is_request_payload_too_large_error("413 Payload Too Large"));
    assert!(is_request_payload_too_large_error(
        "request entity too large"
    ));
    assert!(is_request_payload_too_large_error("payload_too_large"));
    assert!(!is_request_payload_too_large_error("401 unauthorized"));
    assert!(!is_request_payload_too_large_error("rate limited"));
}

#[test]
fn test_compact_summary_structure() {
    let budget = TokenBudget {
        keep_recent_count: 4,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("帮我读文件"),
        ChatMessage::assistant("读取了 src/main.rs"),
        ChatMessage::user("选择 tokio"),
        ChatMessage::assistant("选择使用 tokio 异步运行时"),
        ChatMessage::user("继续"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("再读"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("结束"),
    ];

    let result = ctx.compact(&messages);

    let summary_msg = result.iter().find(|m| m.content.contains("<compaction"));
    assert!(summary_msg.is_some());
    let summary = &summary_msg.unwrap().content;

    // 摘要应包含压缩编号
    assert!(summary.contains("count=\"1\""));
    // 摘要应包含操作和决策分类（XML 格式）
    assert!(
        summary.contains("<actions>")
            || summary.contains("<decisions>")
            || summary.contains("<user_intents>")
    );
}

#[test]
fn test_generate_summary_fallback_when_sections_empty() {
    // 防上下文丢失：当被压缩消息无法归入任一结构化分段（这里用一个无法识别角色
    // 但带实质内容的"未知"消息模拟"空转压缩"，恰好触发空摘要兜底）时，摘要必须始终
    // 携带可用的实质内容，而不是产物为只有开/闭标签的空壳（`<compaction count="N"></compaction>`）。
    let budget = TokenBudget::default();
    let ctx = ContextManager::new(budget, 150_000);

    let messages = vec![ChatMessage {
        id: None,
        role: "unknown".to_string(),
        content: MessageContent::text("系统进入压缩空转，但这里有必须保留的关键上下文XYZ123"),
        tool_calls: None,
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    }];

    let summary = ctx.generate_summary(&messages);

    // 空摘要兜底必须被触发：输出包含 compaction_fallback 段并保留实质内容
    assert!(
        summary.contains("<compaction_fallback>"),
        "空摘要兜底应触发，实际摘要: {:?}",
        summary
    );
    assert!(
        summary.contains("关键上下文XYZ123"),
        "摘要必须保留被压缩段的实质内容，实际摘要: {:?}",
        summary
    );
    // 摘要不应是产品裸壳（仅开/闭标签）
    assert!(summary.trim().len() > "<compaction count=\"0\"> \n</compaction>".len());
}

#[test]
fn test_generate_summary_resolves_tool_names() {
    let budget = TokenBudget::default();
    let ctx = ContextManager::new(budget, 150_000);
    let messages = vec![
        ChatMessage {
            id: None,
            role: "assistant".to_string(),
            content: MessageContent::text("确认状态"),
            tool_calls: Some(vec![ToolCall {
                id: "tc_reg".to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "run_command".to_string(),
                    arguments: r#"{"command":"cmdkey /list"}"#.to_string(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        },
        ChatMessage::tool_result("tc_reg", "目标: TERMSRV/8.148.29.215"),
    ];

    let summary = ctx.generate_summary(&messages);
    assert!(
        summary.contains("run_command:"),
        "摘要应使用真实工具名: {summary}"
    );
    assert!(
        !summary.contains("未知工具"),
        "不应再出现未知工具: {summary}"
    );
}

/// 回归：规则压缩 <user_intents> 不得把引擎注入的压缩续行提示整段复述。
/// 16:33–16:55 连压 21 次的根因：forced_continue 是 user_injected 消息且自带上一轮
/// 完整摘要，generate_summary 此前"用户指令完整保留"逐字塞入，导致摘要逐轮嵌套
/// 膨胀到 112K 字符、压缩后水位不降反升。
#[test]
fn test_generate_summary_skips_injected_compaction_reminder() {
    let budget = TokenBudget::default();
    let ctx = ContextManager::new(budget, 150_000);

    let injected = format!(
        "=== 原始用户任务目标 ===\n{}\n\n<system-reminder>\n你的对话上下文刚被自动压缩（接近 Token 上限）。\n=== 压缩前进展摘要 ===\n<compaction count=\"21\">RECURSIVE_LEAK_MARKER</compaction>\n=== 压缩前进展摘要（结束） ===\n</system-reminder>",
        "X".repeat(2_000)
    );
    let messages = vec![
        ChatMessage::user("本轮真实任务：补齐 QQ 消息渠道"),
        ChatMessage::user_injected(&injected),
    ];

    let summary = ctx.generate_summary(&messages);

    assert!(
        !summary.contains("RECURSIVE_LEAK_MARKER"),
        "注入的压缩续行提示不得被复述进下一轮摘要: {summary}"
    );
    assert!(
        summary.contains("补齐 QQ 消息渠道"),
        "真实用户指令必须保留: {summary}"
    );
    assert!(
        !summary.contains(&"X".repeat(100)),
        "注入提示的长文本不得泄漏: {summary}"
    );
}

/// 回归（v1.0.700）：`<user_intents>` 判定必须与展示层同口径——无标记的
/// `[分支摘要]`（JSONL 导入投影存量）等 is_agent_hint 前缀消息不是用户意图，
/// 不得被复述进摘要（v1.0.617 连压死循环的同型残留：只认 name 标记、不认前缀）。
#[test]
fn test_generate_summary_skips_unmarked_injected_prefixes() {
    let budget = TokenBudget::default();
    let ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::user("[分支摘要]\nBRANCH_LEAK_MARKER 另一分支的结论"),
        ChatMessage::user("本轮真实任务：修复导入会话标题"),
        ChatMessage::user("[上下文压缩摘要]\nCOMPACT_LEAK_MARKER 早前对话摘要"),
    ];

    let summary = ctx.generate_summary(&messages);

    assert!(
        !summary.contains("BRANCH_LEAK_MARKER"),
        "无标记分支摘要（导入存量）不得被当作用户意图复述: {summary}"
    );
    assert!(
        !summary.contains("COMPACT_LEAK_MARKER"),
        "无标记压缩摘要（导入存量）不得被当作用户意图复述: {summary}"
    );
    assert!(
        summary.contains("修复导入会话标题"),
        "真实用户指令必须保留: {summary}"
    );
}

/// 回归：规则压缩用户意图需剥离检索记忆并做有界保留，防单条巨型消息主导摘要。
#[test]
fn test_generate_summary_caps_user_text_and_strips_retrieved_context() {
    let budget = TokenBudget::default();
    let ctx = ContextManager::new(budget, 150_000);

    let long_real_task = format!("真实任务{}", "汉字".repeat(900));
    let messages = vec![ChatMessage::user(format!(
        "<retrieved_context>\n[持久记忆-相关]\nSECRET_MEMORY_MARKER\n</retrieved_context>\n\n{long_real_task}"
    ))];

    let summary = ctx.generate_summary(&messages);

    assert!(
        !summary.contains("SECRET_MEMORY_MARKER"),
        "retrieved_context 不是用户意图，必须剥离: {summary}"
    );
    let intent_line = summary
        .lines()
        .find(|l| l.contains("真实任务"))
        .unwrap_or("");
    assert!(
        intent_line.chars().count() <= 640,
        "单条用户意图必须截断到约 600 字符，实际 {}",
        intent_line.chars().count()
    );
}

/// 回归：压缩冷却闸门 + 无效熔断，防"压缩后立刻再压"空转循环。
#[test]
fn test_compaction_cooldown_and_ineffective_circuit_breaker() {
    let mut ctx = ContextManager::new(TokenBudget::default(), 100_000);
    let threshold = 100_000;

    // 首次压缩永远放行。
    assert!(ctx.llm_compaction_allowed(threshold, threshold));

    // 压缩后水位 20K：新增不足阈值 20%（20K）时不许再压。
    ctx.record_compaction_outcome(20_000, threshold);
    assert!(!ctx.llm_compaction_allowed(25_000, threshold));
    assert!(!ctx.llm_compaction_allowed(39_999, threshold));
    assert!(ctx.llm_compaction_allowed(40_000, threshold));

    // 压缩后水位 80K（≥70% 阈值）→ 无效熔断，本任务后续一律拒绝。
    ctx.record_compaction_outcome(80_000, threshold);
    assert!(!ctx.llm_compaction_allowed(threshold, threshold));
    assert!(!ctx.llm_compaction_allowed(threshold * 2, threshold));

    // 新任务入口清空状态后恢复。
    ctx.clear_compaction_state();
    assert!(ctx.llm_compaction_allowed(threshold, threshold));
}

#[test]
fn test_generate_branch_summary_wraps_and_preserves_content() {
    // 差距二：分支摘要应包裹父分支 id，并复用结构化摘要管线。
    let budget = TokenBudget::default();
    let ctx = ContextManager::new(budget, 150_000);
    let messages = vec![
        ChatMessage::user("帮我实现用户模块"),
        ChatMessage::assistant("已创建 user.rs 并实现注册接口"),
        ChatMessage::user("继续"),
    ];
    let summary = ctx.generate_branch_summary("parent_sess_123", &messages);
    assert!(
        summary.contains("<branch__summary parent=\"parent_sess_123\">"),
        "应包含父分支来源标记: {}",
        summary
    );
    assert!(summary.contains("</branch__summary>"), "应包含闭合标签");
    assert!(summary.contains("<user_intents>"), "应复用结构化摘要管线");
    // 不修改压缩计数：多次调用保持 count=0
    assert!(
        summary.contains("count=\"0\""),
        "应是独立调用，计数为 0: {}",
        summary
    );
}

#[test]
fn test_compact_respects_keep_recent_count() {
    // 验证压缩时保留最近条数取自配置的 keep_recent_count（而非硬编码 4）
    let budget = TokenBudget {
        keep_recent_count: 2,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("s"),
        ChatMessage::user("o1"),
        ChatMessage::assistant("a1"),
        ChatMessage::user("o2"),
        ChatMessage::assistant("a2"),
        ChatMessage::user("o3"),
        ChatMessage::assistant("a3"),
        ChatMessage::user("最近1"),
        ChatMessage::assistant("最近2"),
    ];

    let result = ctx.compact(&messages);

    // 仅保留最近 2 条原始消息，其余压缩为摘要
    assert!(result.iter().any(|m| m.content.as_text() == "最近1"));
    assert!(result.iter().any(|m| m.content.as_text() == "最近2"));
    assert!(result
        .iter()
        .any(|m| m.content.as_text().contains("<compaction")));
    // 更早的 o1 不应以原文形式出现（仅存在于摘要中）
    assert!(!result.iter().any(|m| m.content.as_text() == "o1"));
}

#[test]
fn test_compact_boundary_hint_between_summary_and_recent() {
    // 修复2：摘要与最近原始对话之间应带「已压缩历史 / 最近对话」边界说明
    let budget = TokenBudget {
        keep_recent_count: 4,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("第一条"),
        ChatMessage::assistant("读取了 a.rs"),
        ChatMessage::user("第二条"),
        ChatMessage::assistant("读取了 b.rs"),
        ChatMessage::user("第三条"),
        ChatMessage::assistant("读取了 c.rs"),
        ChatMessage::user("第四条"),
        ChatMessage::assistant("读取了 d.rs"),
        ChatMessage::user("最近用户"),
        ChatMessage::assistant("最近回复"),
    ];

    let result = ctx.compact(&messages);

    // 边界提示应存在于输出（标在压缩摘要系统消息上）
    assert!(result
        .iter()
        .any(|m| m.content.as_text().contains("已压缩历史")
            && m.content.as_text().contains("最近原始对话")));
}

#[test]
fn test_extract_assistant_info_chinese_narrative_segmentation() {
    // 修复3：中文连句（非动词开头）应被切分进 narratives，保留推理链，而非整段只留 200 字符
    let info = extract_assistant_info("我先读取了 src/main.rs；然后修改了配置；因此决定使用 tokio");
    assert!(info.narratives.iter().any(|n| n.contains("src/main.rs")));
    assert!(info.narratives.iter().any(|n| n.contains("决定")));
    assert!(info.narratives.len() >= 2);
}

#[test]
fn test_compact_emits_context_block_for_chinese_narrative() {
    // 修复3：中文叙述碎片应出现在摘要的 <context> 块中
    let budget = TokenBudget {
        keep_recent_count: 4,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("分析结构"),
        ChatMessage::assistant("我先读取了 src/main.rs；然后梳理了依赖；因此决定采用分层架构"),
        ChatMessage::user("继续"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("再读"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("继续2"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("结束"),
    ];

    let result = ctx.compact(&messages);

    let summary_msg = result.iter().find(|m| m.content.contains("<compaction"));
    assert!(summary_msg.is_some());
    let summary = &summary_msg.unwrap().content;
    assert!(summary.contains("<context>"));
    assert!(summary.contains("src/main.rs"));
}

// =========================================================================
// 自动压缩测试
// =========================================================================

#[test]
fn test_auto_compact_result() {
    // 使用较小 keep_recent_count，使下方 9 条消息能真正触发压缩
    let budget = TokenBudget {
        keep_recent_count: 4,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("帮我读文件"),
        ChatMessage::assistant("读取了 src/main.rs"),
        ChatMessage::user("选择 tokio"),
        ChatMessage::assistant("选择使用 tokio 异步运行时"),
        ChatMessage::user("继续"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("再读"),
        ChatMessage::assistant("好的"),
        ChatMessage::user("结束"),
    ];

    let (compressed, result) = ctx.auto_compact(&messages);

    // 压缩结果应有数据
    assert!(result.rounds_compacted > 0);
    // 应提取到决策信息
    assert!(!result.saved_to_memory.is_empty());
    // 压缩后的消息数应少于原始
    assert!(compressed.len() < messages.len());
}

#[test]
fn test_usage_ratio() {
    let budget = TokenBudget::default();
    let ctx = ContextManager::new(budget, 150_000);
    // 初始使用率应接近 0
    assert!(ctx.usage_ratio() < 0.01);
}

#[test]
fn test_token_budget_for_model_200k() {
    let budget = TokenBudget::for_model(200_000);
    assert_eq!(budget.total_capacity, 200_000);
    assert!(budget.system_prompt > 0);
    assert!(budget.conversation_history > 0);
    assert!(budget.file_content > 0);
    assert!(budget.buffer > 0);
}

#[test]
fn test_token_budget_for_model_1m() {
    let budget = TokenBudget::for_model(1_000_000);
    assert_eq!(budget.total_capacity, 1_000_000);
    // 1M 上下文窗口应该有更大的动态空间
    assert!(budget.conversation_history > 100_000);
    assert!(budget.file_content > 200_000);
    assert!(budget.buffer > 400_000);
}

// =========================================================================
// 项目指令文件加载测试
// =========================================================================

#[test]
fn test_load_project_instructions_not_found() {
    // 在临时目录中不应该找到 SINOCODE.md
    let tmp = std::env::temp_dir();
    let result = load_project_instructions(&tmp);
    assert!(result.is_none());
}

#[test]
fn test_load_project_instructions_found() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("sinocode_test_instructions");
    let _ = std::fs::create_dir_all(&tmp);

    // 创建测试用的 SINOCODE.md
    let file_path = tmp.join("SINOCODE.md");
    let mut file = std::fs::File::create(&file_path).unwrap();
    writeln!(file, "# 项目指令\n\n这是一个测试项目。\n").unwrap();

    let result = load_project_instructions(&tmp);
    assert!(result.is_some());
    assert_eq!(result.unwrap(), "# 项目指令\n\n这是一个测试项目。");

    // 清理
    let _ = std::fs::remove_file(&file_path);
    let _ = std::fs::remove_dir(&tmp);
}

/// 对标 DSH `agent-instructions`：超预算时保留更具体的来源，并在模型可见的
/// 预算行里点名被省略的路径，而不是静默砍掉尾部（旧行为会先丢本地覆盖）。
#[test]
fn test_instruction_budget_keeps_specific_and_names_omitted() {
    use std::io::Write;

    let root = std::env::temp_dir().join("sinocode_test_instr_budget_root");
    let sub = root.join("pkg");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&sub).unwrap();

    // 项目根：超大的宽泛指令（应被省略）
    let broad = format!("BROAD_ROOT_MARKER {}\n", "x".repeat(70 * 1024));
    let mut f = std::fs::File::create(root.join("SINOCODE.md")).unwrap();
    f.write_all(broad.as_bytes()).unwrap();

    // 子目录 + 本地覆盖：具体指令（应保留）
    std::fs::write(sub.join("AGENTS.md"), "SUBDIR_SPECIFIC_MARKER\n").unwrap();
    std::fs::write(sub.join("SINOCODE.local.md"), "LOCAL_OVERRIDE_MARKER\n").unwrap();

    let result = load_project_instructions_with_cwd(&root, &sub).expect("应有指令");
    assert!(result.len() <= super::instructions::MAX_INSTRUCTIONS_SIZE);
    assert!(
        result.contains("<system-reminder>"),
        "超预算时应有模型可见的预算标记: {result}"
    );
    assert!(
        result.contains("Workspace instruction budget") && result.contains("omitted"),
        "预算行应点名被省略来源: {result}"
    );
    assert!(
        result.contains("SINOCODE.md"),
        "预算行应给出被省略文件路径: {result}"
    );
    assert!(
        result.contains("SUBDIR_SPECIFIC_MARKER") && result.contains("LOCAL_OVERRIDE_MARKER"),
        "更具体的子目录/本地覆盖指令必须保留: {result}"
    );
    assert!(
        !result.contains("BROAD_ROOT_MARKER"),
        "宽泛的超大根指令应被省略: {result}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// 单个最具体来源就超预算时：截断到预算内、UTF-8 安全，并点名 truncated。
#[test]
fn test_instruction_budget_truncates_most_specific_safely() {
    let root = std::env::temp_dir().join("sinocode_test_instr_budget_truncate");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // 多字节字符，确保二分截断落在 char_boundary 上，不 panic
    let huge = "中".repeat(super::instructions::MAX_INSTRUCTIONS_SIZE + 100);
    std::fs::write(root.join("SINOCODE.md"), huge).unwrap();

    let result = load_project_instructions(&root).expect("应有指令");
    assert!(result.len() <= super::instructions::MAX_INSTRUCTIONS_SIZE);
    assert!(result.is_char_boundary(result.len()));
    assert!(result.contains("truncated"), "应点名被截断来源: {result}");
    assert!(
        result.contains("Workspace instruction budget"),
        "应有预算行: {result}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_load_project_instructions_priority() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("sinocode_test_priority");
    let _ = std::fs::create_dir_all(&tmp);

    // 创建 CLAUDE.md（低优先级）
    let lower_file = tmp.join("CLAUDE.md");
    let mut file = std::fs::File::create(&lower_file).unwrap();
    writeln!(file, "lower priority").unwrap();

    // 创建 SINOCODE.md（高优先级）
    let higher_file = tmp.join("SINOCODE.md");
    let mut file2 = std::fs::File::create(&higher_file).unwrap();
    writeln!(file2, "higher priority").unwrap();

    // 应该返回高优先级文件的内容
    let result = load_project_instructions(&tmp);
    assert!(result.is_some());
    assert_eq!(result.unwrap(), "higher priority");

    // 清理
    let _ = std::fs::remove_file(&lower_file);
    let _ = std::fs::remove_file(&higher_file);
    let _ = std::fs::remove_dir(&tmp);
}

#[test]
fn test_load_project_instructions_agents_md() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("sinocode_test_agents_md");
    let _ = std::fs::create_dir_all(&tmp);

    // 创建 AGENTS.md（Codex 兼容）
    let agents_file = tmp.join("AGENTS.md");
    let mut file = std::fs::File::create(&agents_file).unwrap();
    writeln!(file, "agents md content").unwrap();

    let result = load_project_instructions(&tmp);
    assert!(result.is_some());
    assert_eq!(result.unwrap(), "agents md content");

    // 清理
    let _ = std::fs::remove_file(&agents_file);
    let _ = std::fs::remove_dir(&tmp);
}

#[test]
fn test_load_project_instructions_override() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("sinocode_test_override");
    let _ = std::fs::create_dir_all(&tmp);

    // 创建 SINOCODE.md
    let base_file = tmp.join("SINOCODE.md");
    let mut file = std::fs::File::create(&base_file).unwrap();
    writeln!(file, "base content").unwrap();

    // 创建 AGENTS.override.md（最高优先级）
    let override_file = tmp.join("AGENTS.override.md");
    let mut file2 = std::fs::File::create(&override_file).unwrap();
    writeln!(file2, "override content").unwrap();

    let result = load_project_instructions(&tmp);
    assert!(result.is_some());
    assert_eq!(result.unwrap(), "override content");

    // 清理
    let _ = std::fs::remove_file(&base_file);
    let _ = std::fs::remove_file(&override_file);
    let _ = std::fs::remove_dir(&tmp);
}

#[test]
fn test_load_project_instructions_hierarchical() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("sinocode_test_hierarchical");
    let subdir = tmp.join("src").join("module");
    let _ = std::fs::create_dir_all(&subdir);

    // 项目根指令
    let root_file = tmp.join("SINOCODE.md");
    let mut file = std::fs::File::create(&root_file).unwrap();
    writeln!(file, "root instruction").unwrap();

    // 子目录指令
    let sub_file = subdir.join("SINOCODE.md");
    let mut file2 = std::fs::File::create(&sub_file).unwrap();
    writeln!(file2, "subdir instruction").unwrap();

    // 从子目录加载，应该包含两个层级的内容
    let result = load_project_instructions_with_cwd(&tmp, &subdir);
    assert!(result.is_some());
    let content = result.unwrap();
    assert!(content.contains("root instruction"));
    assert!(content.contains("subdir instruction"));

    // 清理
    let _ = std::fs::remove_file(&root_file);
    let _ = std::fs::remove_file(&sub_file);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_load_project_instructions_imports() {
    use std::io::Write;

    let tmp = std::env::temp_dir().join("sinocode_test_imports");
    let _ = std::fs::create_dir_all(&tmp);

    // 创建被引用的文件
    let imported_file = tmp.join("rules.md");
    let mut file = std::fs::File::create(&imported_file).unwrap();
    writeln!(file, "imported rules content").unwrap();

    // 创建主指令文件，使用 @import 语法
    let main_file = tmp.join("SINOCODE.md");
    let mut file2 = std::fs::File::create(&main_file).unwrap();
    writeln!(file2, "main content\n\n@rules.md\n\nend").unwrap();

    let result = load_project_instructions(&tmp);
    assert!(result.is_some());
    let content = result.unwrap();
    assert!(content.contains("main content"));
    assert!(content.contains("imported rules content"));
    assert!(content.contains("end"));

    // 清理
    let _ = std::fs::remove_file(&imported_file);
    let _ = std::fs::remove_file(&main_file);
    let _ = std::fs::remove_dir(&tmp);
}

/// GBK 编码的 `SINOCODE.md` 与被 `@import` 的规则文件不能整份丢失。
///
/// 2026-11-21 实测：`read_instructions_text` 之前用 `read_to_string`，GBK 文件
/// 直接报 `stream did not contain valid utf-8`，调用点 `if let Ok(...)` 静默跳过，
/// 用户写的中文项目指令等于不存在。
#[test]
fn test_load_project_instructions_decodes_gbk() {
    let tmp = std::env::temp_dir().join("sinocode_test_gbk_instructions");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    // GBK 字节：正文「项目指令」与「引用规则」（ASCII 部分保持原样）
    let main_file = tmp.join("SINOCODE.md");
    std::fs::write(
        &main_file,
        b"# \xCF\xEE\xC4\xBF\xD6\xB8\xC1\xEE\n\n@rules.md\n\nend\n",
    )
    .unwrap();
    let rules_file = tmp.join("rules.md");
    std::fs::write(&rules_file, b"\xD2\xFD\xD3\xC3\xB9\xE6\xD4\xF2\n").unwrap();

    let content = load_project_instructions(&tmp).expect("GBK 编码的 SINOCODE.md 不应被静默丢弃");
    assert!(content.contains("项目指令"), "正文应被 GBK 解码: {content}");
    assert!(
        content.contains("引用规则"),
        "@import 的 GBK 文件应被解码: {content}"
    );
    assert!(content.contains("end"), "ASCII 部分应保留: {content}");

    // 清理
    let _ = std::fs::remove_file(&main_file);
    let _ = std::fs::remove_file(&rules_file);
    let _ = std::fs::remove_dir_all(&tmp);
}

// =========================================================================
// 4 层压缩管线测试
// =========================================================================

#[test]
fn test_apply_tool_result_budget_truncates_long_output() {
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::tool_result("call_1", "a".repeat(100)),
    ];

    let truncated = ContextManager::apply_tool_result_budget(&mut messages, 50);

    // 应该截断了工具结果
    assert!(truncated > 0);
    // 工具消息内容应包含截断标记
    let tool_msg = messages.iter().find(|m| m.role == "tool").unwrap();
    assert!(tool_msg.content.contains("[工具输出已截断"));
    // 系统消息不应被截断
    let sys_msg = messages.iter().find(|m| m.role == "system").unwrap();
    assert_eq!(sys_msg.content.as_text(), "系统指令");
}

#[test]
fn test_apply_tool_result_budget_skips_short_output() {
    let mut messages = vec![ChatMessage::tool_result("call_1", "短内容")];

    let truncated = ContextManager::apply_tool_result_budget(&mut messages, 1000);

    // 短内容不应被截断
    assert_eq!(truncated, 0);
    assert_eq!(messages[0].content.as_text(), "短内容");
}

/// R-BUG-037（P2）回归：极小 max_result_bytes 时 total_truncated 不减下溢。
///
/// 当 `max_result_bytes` 小于截断标记文本长度（≈60 字节）时：
/// `head_budget = saturating_sub(max, marker_room) = 0` → `truncate_at = 0`，
/// 截断后只剩标记文本，其长度可大于 `original_len`。
/// 旧实现 `total_truncated += original_len - truncated.len()` 在此 usize 下溢
/// （debug 模式 panic / release wrap），须用 saturating_sub 兜底。
/// 生产路径预算 ≥30_000，不受影响。
#[test]
fn test_apply_tool_result_budget_tiny_budget_no_underflow() {
    // 40 字节普通工具输出（无 META/行号，optimize 不改动）+ 极小预算 10。
    let mut messages = vec![ChatMessage::tool_result("call_1", "a".repeat(40))];
    let truncated = ContextManager::apply_tool_result_budget(&mut messages, 10);
    // 头部被完全截掉（仅留标记），截断量为 0（不 panic）
    assert_eq!(truncated, 0);
    let tool_msg = messages.iter().find(|m| m.role == "tool").unwrap();
    assert!(tool_msg.content.contains("[工具输出已截断"));
}

#[test]
fn test_collect_findings_keeps_key_lines() {
    // 命中关键词的行被摘出（"发现"/"根因"），无关行丢弃
    let mut out = Vec::new();
    ContextManager::collect_findings(
        "检查完成。\n发现 examOver GET action=submit 缺少 CSRF 校验。\n这是一段无关说明。\n根因：路由未注册中间件。",
        &mut out,
    );
    assert_eq!(out.len(), 2);
    assert!(out[0].contains("CSRF"));
    assert!(out[1].contains("根因"));

    // 一行都没命中关键词 → 退回保留首个非空行，保证不空手
    let mut out2 = Vec::new();
    ContextManager::collect_findings("先看一下这个文件。\n然后继续。", &mut out2);
    assert_eq!(out2.len(), 1);
    assert!(out2[0].starts_with("先看一下"));

    // 单行超长时按字符边界截断（不 panic、不超长）
    let long = format!("问题：{}", "很长的描述".repeat(100));
    let mut out3 = Vec::new();
    ContextManager::collect_findings(&long, &mut out3);
    assert_eq!(out3.len(), 1);
    assert!(out3[0].chars().count() <= 161);
}

/// 2026-11-29 15:58 会话实证：折叠摘要把 `<retrieved_context>` 里的旧记忆
/// 标成了「根任务（最早用户指令）」，后续全程围绕错误的根任务自证。
/// 注入块不是用户意图，必须在采集 first/last user 文本时剥掉。
#[test]
fn test_collapse_summary_strips_retrieved_context_from_root_task() {
    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    msgs.push(ChatMessage::user(
        "<retrieved_context>\n[持久记忆-相关]\n- [decision] 旧任务：配置 provider\n</retrieved_context>\n\n本轮真实任务：修复状态栏布局"
            .to_string(),
    ));
    for i in 0..12 {
        msgs.push(ChatMessage::assistant(format!(
            "第{}轮分析：{}",
            i,
            "内容".repeat(40)
        )));
        msgs.push(ChatMessage::tool_result(
            format!("call_{}", i),
            format!("输出{}：{}", i, "数据".repeat(30)),
        ));
    }

    assert!(ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1));
    let summary = msgs
        .iter()
        .find(|m| m.content.as_text().starts_with(COLLAPSED_SUMMARY_MARKER))
        .expect("应产出折叠摘要")
        .content
        .as_text();
    assert!(
        !summary.contains("旧任务：配置 provider"),
        "记忆注入块不得被当作根任务：{summary}"
    );
    assert!(
        summary.contains("本轮真实任务：修复状态栏布局"),
        "真实用户指令必须保留：{summary}"
    );
}

/// session_202612271410466360000 实证：确定性折叠摘要以普通 user 消息持久化，
/// 展示层把它渲染成用户气泡——摘要里折叠进来的助手结论/系统内容被误显示成
/// 「用户输入的任务总结」。折叠摘要与文件读取汇总都是引擎注入的上下文，必须
/// 被 is_agent_injected_user_message 识别（新数据靠 agent-injected 标记，
/// 旧会话存量靠文本前缀兜底），既不能渲染成用户输入，也不能被当成用户新目标。
#[test]
fn test_collapse_summary_is_agent_injected_not_user_input() {
    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    msgs.push(ChatMessage::user("本轮真实任务：修复状态栏布局"));
    for i in 0..12 {
        msgs.push(ChatMessage::assistant(format!(
            "第{}轮结论：{}",
            i,
            "分析".repeat(42)
        )));
        msgs.push(ChatMessage::tool_result(
            format!("call_{}", i),
            format!("输出{}：{}", i, "数据".repeat(30)),
        ));
    }

    assert!(ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1));
    let summary_msg = msgs
        .iter()
        .find(|m| m.content.as_text().starts_with(COLLAPSED_SUMMARY_MARKER))
        .expect("应产出折叠摘要");
    assert!(
        summary_msg.is_user_injected(),
        "新产折叠摘要必须带 agent-injected 标记"
    );
    assert!(
        crate::agent::is_agent_injected_user_message(summary_msg),
        "折叠摘要必须被识别为引擎注入消息（前端据此过滤，不渲染成用户输入）"
    );

    // 旧会话存量：无标记的普通 user 折叠摘要 / 文件读取汇总，按文本前缀兜底识别。
    let legacy_collapse = ChatMessage::user(format!(
        "{COLLAPSED_SUMMARY_MARKER}已折叠的历史区间]\n[历史发现/结论清单]\n- 某结论"
    ));
    assert!(
        crate::agent::is_agent_injected_user_message(&legacy_collapse),
        "旧会话折叠摘要（无标记）必须按文本前缀识别为引擎注入"
    );
    let legacy_meta = ChatMessage::user(format!("{META_SUMMARY_MARKER}:\n[FILE_READ_META: x]"));
    assert!(
        crate::agent::is_agent_injected_user_message(&legacy_meta),
        "旧会话文件读取汇总（无标记）必须按文本前缀识别为引擎注入"
    );

    // 真实用户输入不得被误判为注入。
    let real_user = ChatMessage::user("本轮真实任务：修复状态栏布局");
    assert!(
        !crate::agent::is_agent_injected_user_message(&real_user),
        "真实用户输入不得被误判为引擎注入"
    );
}

/// 回归（v1.0.700）：折叠摘要的 first/last user 采集必须跳过引擎注入消息
/// （标记或前缀兜底），不能只认 COLLAPSED/META 两种前缀——否则无标记的
/// `[分支摘要]`（JSONL 导入投影存量）会被标成「根任务（最早用户指令）」，
/// 扩展注入的任意文本会被标成「最近用户指令」，后续全程围绕错误目标推进。
#[test]
fn test_collapse_summary_skips_injected_branch_summary_and_custom() {
    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    msgs.push(ChatMessage::user(
        "[分支摘要]\nBRANCH_ROOT_LEAK 另一分支的结论".to_string(),
    ));
    msgs.push(ChatMessage::user("本轮真实任务：修复导入分支摘要"));
    msgs.push(ChatMessage::user_injected(
        "扩展注入的上下文 EXT_LAST_LEAK".to_string(),
    ));
    for i in 0..12 {
        msgs.push(ChatMessage::assistant(format!(
            "第{}轮分析：{}",
            i,
            "内容".repeat(40)
        )));
        msgs.push(ChatMessage::tool_result(
            format!("call_{}", i),
            format!("输出{}：{}", i, "数据".repeat(30)),
        ));
    }
    msgs.push(ChatMessage::user("请继续补齐测试"));

    assert!(ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1));
    let summary = msgs
        .iter()
        .find(|m| m.content.as_text().starts_with(COLLAPSED_SUMMARY_MARKER))
        .expect("应产出折叠摘要")
        .content
        .as_text();
    assert!(
        !summary.contains("[根任务（最早用户指令）]:\n[分支摘要]"),
        "无标记分支摘要不得被标成根任务: {summary}"
    );
    assert!(
        !summary.contains("EXT_LAST_LEAK"),
        "注入的扩展消息不得被标成最近用户指令: {summary}"
    );
    assert!(
        summary.contains("本轮真实任务：修复导入分支摘要"),
        "真实用户指令必须保留: {summary}"
    );
}

/// 记录第 2 层裁剪两个出口的实际可达性与前缀稳定性（v1.0.454）。
///
/// 【背景】openai 协议的前缀缓存对前缀字节改动零容忍——历史中部任何一条消息的字节
/// 变化，都会使其后所有消息的缓存作废。`snip_compact_if_needed` 有两个出口：
///   A. 逐条裁剪 —— 助手消息超 `assistant_limit` 时产出 `[摘要] …`，工具结果超
///      `tool_limit` 时产出 `[工具结果已压缩] …`；
///   B. 整段折叠 —— `compressed_middle.len() > max_messages / 2` 时，中段被替换成
///      单条 `[历史消息摘要: …]`。
///
/// 【实测结论】在消息总数超过 `max_messages` 的典型长会话里，出口 A 几乎不可达：
/// middle 区即使被逐条裁剪过，长度仍大于 `max_messages / 2`，于是必定触发折叠出口 B，
/// A 的产物标记被整体吞掉。前缀稳定性的实际保证来自 B——这也是为什么只断言 B：
/// 断言 A 会得到一个「恒成立但无意义」的假测试。
///
/// 【修复】原实现中 B 的摘要头部写入「N 条用户消息, M 条工具结果已压缩」，计数每轮随
/// 新增消息递增，而折叠摘要位于历史前部，一旦数字变化，其后所有消息的前缀缓存全部
/// 作废。改为定性表述，信息量不减，字节跨轮稳定。
#[test]
fn test_layer2_collapse_summary_header_has_no_incrementing_counts() {
    let build = || -> Vec<ChatMessage> {
        let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
        for i in 0..12 {
            msgs.push(ChatMessage::assistant(format!(
                "第{}轮结论：{}",
                i,
                "分析".repeat(42)
            )));
            msgs.push(ChatMessage::tool_result(
                format!("call_{}", i),
                format!("输出{}：{}", i, "数据".repeat(30)),
            ));
        }
        msgs
    };

    let mut round1 = build();
    assert!(
        ContextManager::snip_compact_if_needed(&mut round1, 20, 4, 1),
        "长会话应触发第 2 层裁剪"
    );
    assert!(
        round1
            .iter()
            .any(|m| m.content.as_text().contains(COLLAPSED_SUMMARY_MARKER)),
        "该用例应走整段折叠出口（实测长会话中这是主出口）"
    );

    // 折叠摘要的头部必须不含任何数字计数——它位于历史前部，
    // 每轮变化都会击穿其后全部前缀缓存。
    for m in round1.iter() {
        let text = m.content.as_text();
        if let Some(pos) = text.find(COLLAPSED_SUMMARY_MARKER) {
            let header: String = text[pos..].chars().take(40).collect();
            assert!(
                !header.chars().any(|c| c.is_ascii_digit()),
                "折叠摘要头部含逐轮递增的计数，会击穿前缀缓存：{:?}",
                header
            );
        }
    }

    // 同一份历史再次裁剪（压力收紧），折叠摘要字节必须完全一致。
    let mut round2 = round1.clone();
    ContextManager::snip_compact_if_needed(&mut round2, 20, 4, 3);
    for (i, (a, b)) in round1.iter().zip(round2.iter()).enumerate() {
        let at = a.content.as_text();
        if at.contains(COLLAPSED_SUMMARY_MARKER) {
            assert_eq!(
                at,
                b.content.as_text(),
                "第 {} 条折叠摘要在压力收紧后字节被改写，会击穿其后全部前缀缓存",
                i
            );
        }
    }
}

/// 前缀缓存增长稳定性回归（v1.0.503）：
/// 会话继续增长后再次折叠，历史头部已有的折叠摘要必须逐字节保留，
/// 新摘要追加在其后，且不得把旧摘要原文递归嵌进新摘要。
#[test]
fn test_layer2_collapse_pins_existing_head_summary_across_growth() {
    fn build_tail(start: usize, rounds: usize) -> Vec<ChatMessage> {
        let mut msgs = Vec::new();
        for i in start..start + rounds {
            msgs.push(ChatMessage::assistant(format!(
                "第{}轮结论：{}",
                i,
                "分析".repeat(42)
            )));
            msgs.push(ChatMessage::tool_result(
                format!("call_{}", i),
                format!("输出{}：{}", i, "数据".repeat(30)),
            ));
        }
        msgs
    }

    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    msgs.extend(build_tail(0, 12));
    assert!(
        ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1),
        "长会话应触发第 2 层裁剪"
    );
    let first_pos = msgs
        .iter()
        .position(|m| m.content.as_text().starts_with(COLLAPSED_SUMMARY_MARKER))
        .expect("首轮应产生折叠摘要");
    let first_summary = msgs[first_pos].content.as_text();

    // 会话继续增长，再次跨过 max_messages 触发折叠
    msgs.extend(build_tail(100, 12));
    assert!(
        ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1),
        "增长后应再次触发第 2 层裁剪"
    );

    assert_eq!(
        msgs[first_pos].content.as_text(),
        first_summary,
        "再度折叠改写了历史头部摘要，会击穿其后全部前缀缓存"
    );
    let summaries: Vec<String> = msgs
        .iter()
        .map(|m| m.content.as_text().to_string())
        .filter(|t| t.starts_with(COLLAPSED_SUMMARY_MARKER))
        .collect();
    assert_eq!(
        summaries.len(),
        2,
        "新折叠应追加一条摘要而不是重写旧摘要，实际={}",
        summaries.len()
    );
    assert_eq!(
        summaries[1].matches(COLLAPSED_SUMMARY_MARKER).count(),
        1,
        "新摘要递归嵌入了旧摘要（应只含自身头部），会污染摘要并扩大前缀抖动"
    );
}

/// 文件读取记录汇总同样必须钉住：旧实现每轮裁剪都会在头部插入一条新的
/// `[文件读取记录汇总]`，且把旧的汇总消息当普通中段消息重复处理。
#[test]
fn test_layer2_meta_summary_is_pinned_not_regenerated() {
    fn file_read(i: usize) -> ChatMessage {
        ChatMessage::tool_result(
            format!("call_f{}", i),
            format!(
                "[FILE_READ_META: path=/src/f{}.rs, total_lines=10, shown=10, mode=full]\n正文……",
                i
            ),
        )
    }

    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    for i in 0..4 {
        msgs.push(ChatMessage::assistant(format!("读取文件{}", i)));
        msgs.push(file_read(i));
    }
    for i in 0..16 {
        msgs.push(ChatMessage::assistant(format!("最近进展{}", i)));
    }
    // 24 条非系统消息 > 20；keep=16 → middle=8 ≤ 10，走 META 汇总出口
    assert!(
        ContextManager::snip_compact_if_needed(&mut msgs, 20, 16, 1),
        "应触发第 2 层裁剪"
    );
    let pos = msgs
        .iter()
        .position(|m| m.content.as_text().starts_with(META_SUMMARY_MARKER))
        .expect("应插入文件读取记录汇总");
    let first_meta = msgs[pos].content.as_text();

    // 少量增长，middle 仍不超过 max/2，仍走 META 汇总出口
    for i in 0..2 {
        msgs.push(ChatMessage::assistant(format!("继续进展{}", i)));
    }
    ContextManager::snip_compact_if_needed(&mut msgs, 20, 16, 1);

    assert_eq!(
        msgs[pos].content.as_text(),
        first_meta,
        "头部 META 汇总被重写，会击穿其后全部前缀缓存"
    );
    let count = msgs
        .iter()
        .filter(|m| m.content.as_text().starts_with(META_SUMMARY_MARKER))
        .count();
    assert_eq!(count, 1, "META 汇总不应重复插入，实际={}", count);
}

// 2026-10-17 会话修复回归：折叠掉 run_subagents_parallel 的
// assistant(tool_calls) 后，摘要必须保留可用的取回 id，否则模型只能盲猜
// read_tool_result 参数。
#[test]
fn test_layer2_collapse_summary_keeps_subagent_retrieval_ids() {
    // 进程级全局 store 会被同二进制内并行用例读写（async_tool.rs 的批次用例、
    // step_build_prompt 的 retain_only）。这里不调 clear_results_and_history()，
    // 只用带测试名的唯一 id 登记自己的条目，避免清空别人的状态造成 flaky；
    // 其它用例的 retain_only 即使清掉它，也只会让本用例走「字面量兜底」分支，
    // 因此断言只检查「不出现失效 id」这一稳定性质。
    let live_id = "call_sub_abc_collapse_summary_regression";
    sinocode_tools::tool_result_store::store_result(live_id, "子代理聚合结论");

    /// 构造一条会触发第 2 层折叠的长会话，返回折叠摘要文本。
    fn collapse_with_subagent_call(id: &str, result: &str) -> String {
        let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
        msgs.push(ChatMessage::assistant_with_tools(
            "派发子代理",
            vec![ToolCall {
                id: id.to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: "run_subagents_parallel".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        ));
        msgs.push(ChatMessage::tool_result(id, result));
        for i in 0..12 {
            msgs.push(ChatMessage::assistant(format!(
                "第{}轮结论：{}",
                i,
                "分析".repeat(42)
            )));
            msgs.push(ChatMessage::tool_result(
                format!("call_{}", i),
                format!("输出{}：{}", i, "数据".repeat(30)),
            ));
        }
        assert!(ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1));
        msgs.iter()
            .find(|m| m.content.as_text().contains(COLLAPSED_SUMMARY_MARKER))
            .expect("应走整段折叠出口")
            .content
            .as_text()
            .to_string()
    }

    let text = collapse_with_subagent_call(live_id, "批次已派发（后台运行）");
    assert!(
        text.contains("run_subagents_parallel"),
        "摘要应说明子代理派发状态，实际={}",
        text
    );
    assert!(
        text.contains("read_tool_result(tool_call_id="),
        "摘要应给出取回工具的调用形式（含参数名），实际={}",
        text
    );
    // 无论本条 store 登记是否被并行用例清掉，摘要都必须给出两种合法入口之一：
    // 命中则列 id，未命中则给字面量兜底。绝不列一个取不到的死 id。
    assert!(
        text.contains(live_id) || text.contains("tool_call_id=\"run_subagents_parallel\""),
        "摘要应给出可用 id 或字面量兜底，实际={}",
        text
    );

    // 回归 session_202611060915358590001：折叠摘要曾把**失败调用**的 id
    // （chatcmpl-tool-82240e29283cf5a9，参数 `{}` 从未真正派发）当作可用的
    // 取回键写进摘要，模型照抄去 read_tool_result 必然报「从未保留过」。
    // 现在只列 tool_result_store 里真实存在的 id；全部失效时改走字面量兜底。
    let dead_text = collapse_with_subagent_call(
        "chatcmpl-tool-82240e29283cf5a9",
        "工具参数错误：缺少必需参数 tasks",
    );
    assert!(
        !dead_text.contains("chatcmpl-tool-82240e29283cf5a9"),
        "失效 id 不得再写进摘要，实际={}",
        dead_text
    );
    assert!(
        dead_text.contains("tool_call_id=\"run_subagents_parallel\""),
        "全部 id 失效时应给出「查最近批次」的字面量兜底，实际={}",
        dead_text
    );
}

/// 第 2 层裁剪在 middle 为空时提前返回，必须原样还原已 drain 的历史。
/// 钉住头部摘要的改动使该分支更易命中，若还原缺失会整段丢失对话。
#[test]
fn test_snip_compact_empty_middle_preserves_messages() {
    let mut msgs: Vec<ChatMessage> = (0..12)
        .map(|i| ChatMessage::user(format!("用户消息 {}", i)))
        .collect();
    let before: Vec<String> = msgs
        .iter()
        .map(|m| m.content.as_text().to_string())
        .collect();

    // 12 > max=10，但 keep_recent=20 ≥ 非系统消息数 → middle 为空
    let changed = ContextManager::snip_compact_if_needed(&mut msgs, 10, 20, 1);

    assert!(!changed);
    let after: Vec<String> = msgs
        .iter()
        .map(|m| m.content.as_text().to_string())
        .collect();
    assert_eq!(after, before, "middle 为空提前返回时不得丢失任何历史消息");
}

#[test]
fn test_snip_compact_if_needed_preserves_recent() {
    let mut messages: Vec<ChatMessage> = (0..120)
        .map(|i| {
            if i % 3 == 0 {
                ChatMessage::user(format!("用户消息 {}", i))
            } else if i % 3 == 1 {
                ChatMessage::assistant(format!("助手回复 {}", i))
            } else {
                ChatMessage::tool_result(format!("call_{}", i), format!("工具结果 {}", i))
            }
        })
        .collect();

    // 插入系统消息
    messages.insert(0, ChatMessage::system("系统指令"));

    let result = ContextManager::snip_compact_if_needed(&mut messages, 100, 20, 1);

    assert!(result);
    // 系统消息应保留
    assert!(messages
        .iter()
        .any(|m| m.role == "system" && m.content.as_text() == "系统指令"));
    // 消息数应减少
    assert!(messages.len() < 121);
}

#[test]
fn test_snip_compact_if_needed_no_op_when_under_limit() {
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("你好"),
        ChatMessage::assistant("你好！"),
    ];

    let result = ContextManager::snip_compact_if_needed(&mut messages, 100, 20, 1);

    assert!(!result);
    assert_eq!(messages.len(), 3);
}

#[test]
fn test_microcompact_messages_compresses_long_tool_output() {
    // 创建一个超过 12000 字符的工具输出（R35：统一字符上限截断兜底）
    let long_output: String = (0..3000)
        .map(|i| format!("第 {} 行输出内容 这是一段较长的输出来触发字符截断限", i))
        .collect::<Vec<_>>()
        .join("\n");

    // 目标工具消息后追加两条短工具结果，使其不在"最近 2 条"保护窗口内。
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::tool_result("call_1", long_output.clone()),
        ChatMessage::tool_result("call_recent_1", "短1"),
        ChatMessage::tool_result("call_recent_2", "短2"),
    ];

    let saved = ContextManager::microcompact_messages(&mut messages);

    // 应该有压缩效果
    assert!(saved > 0);
    // 工具消息内容应被压缩
    let tool_msg = messages.iter().find(|m| m.role == "tool").unwrap();
    assert!(tool_msg.content.len() < long_output.len());
}

#[test]
fn test_microcompact_messages_skips_short_output() {
    let mut messages = vec![ChatMessage::tool_result("call_1", "短内容")];

    let saved = ContextManager::microcompact_messages(&mut messages);

    assert_eq!(saved, 0);
    assert_eq!(messages[0].content.as_text(), "短内容");
}

#[test]
fn test_compact_pipeline_layer1_only() {
    let budget = TokenBudget::default();
    let mut ctx = ContextManager::new(budget, 150_000);

    // 只有一条超长工具结果，其他正常
    // 默认预算 max_tool_result_chars = 500K，工具结果需超过该值才会触发第 1 层截断
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("你好"),
        ChatMessage::tool_result("call_1", "a".repeat(600_000)),
    ];

    let result = ctx.compact_pipeline(&mut messages);

    // 第 1 层应该截断工具结果
    assert!(result.tool_result_truncated > 0);
    // 第 2 层不应触发（消息数少）
    assert!(!result.snip_compacted);
}

#[test]
fn test_compact_pipeline_all_layers() {
    let budget = TokenBudget::for_model(10_000); // 小窗口，容易触发各层
    let mut ctx = ContextManager::new(budget, 8_000);

    // 创建大量消息和超长工具输出
    let mut messages = vec![ChatMessage::system("系统指令")];
    for i in 0..50 {
        messages.push(ChatMessage::user(format!("用户消息 {}", i)));
        messages.push(ChatMessage::assistant(format!("助手回复 {}", i)));
        messages.push(ChatMessage::tool_result(
            format!("call_{}", i),
            "x".repeat(1000),
        ));
    }

    let result = ctx.compact_pipeline(&mut messages);

    // 至少第 1 层或第 3 层应该有效果
    assert!(
        result.tool_result_truncated > 0 || result.microcompact_saved > 0 || result.snip_compacted
    );
}

#[test]
fn test_compact_pipeline_reports_removed_display_messages() {
    let budget = TokenBudget {
        max_messages: 6,
        keep_recent_count: 2,
        ..Default::default()
    };
    let mut ctx = ContextManager::new(budget, 100);

    let mut messages: Vec<ChatMessage> = (0..5)
        .flat_map(|i| {
            vec![
                ChatMessage::user(format!("旧问题 {i}")),
                ChatMessage::assistant(format!("旧回答 {i}")),
            ]
        })
        .collect();
    messages.push(ChatMessage::user("最近问题"));
    messages.push(ChatMessage::assistant("最近回答"));
    let before = messages.clone();

    let result = ctx.compact_pipeline(&mut messages);

    assert!(result.snip_compacted, "第 2 层应执行消息裁剪");
    assert_eq!(
        result.archived.len(),
        before.len() - 2,
        "只归档被折叠的中段，不含保留的最近消息"
    );
    assert_eq!(result.archived[0].content.as_text(), "旧问题 0");
    assert!(messages.iter().any(|m| m.content.as_text() == "最近问题"));
}

#[test]
fn test_microcompact_tool_output_search_meta_never_compressed() {
    // R35：search 结果带 [FILE_SEARCH_META: 标记，属于结构化输出，
    // 由 TOOL_OUTPUT_SKIP_MARKERS 保护，永不压缩（旧策略1曾按行压缩）。
    let content: String = (0..300)
        .map(|i| {
            if i % 5 == 0 {
                format!("match: 文件 {}: 匹配内容", i)
            } else {
                format!("上下文行 {}", i)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let content = format!(
        "{}\n[FILE_SEARCH_META: file='x', query='q', matches=60, total_lines=300]",
        content
    );

    let result = microcompact_tool_output(&content);

    assert_eq!(
        result, content,
        "带 FILE_SEARCH_META 的搜索结果必须原样保留"
    );
}

#[test]
fn test_microcompact_tool_output_command_output_with_keywords_never_compressed() {
    // Phase 1 新版分级策略：普通命令输出按字符长度分级裁剪（软裁剪头尾各 1536），
    // 不再因"匹配/match/found"关键词启发式误判压缩——这是 R35 修复的延续。
    // 本测试验证：含关键词的普通输出仍然被统一的字符长度分级处理，
    // 不会因关键词被额外/过度压缩。
    let content: String = (0..200)
        .map(|i| {
            if i % 5 == 0 {
                format!("✅ 学生{} 考场密码匹配", i)
            } else {
                format!("普通输出行 {}", i)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let result = microcompact_tool_output(&content);

    // 200 行 × ~20 字符 ≈ 4000 字符，走软裁剪（2000-12000 区间）
    assert!(result.len() < content.len(), "4000 字符应被软裁剪");
    assert!(result.contains("中间"), "软裁剪应包含中间省略标记");
    assert!(result.contains("保留头尾"), "软裁剪应说明保留头尾");
    // 关键词"匹配"应仍出现在结果中（头部保留了前 1536 字符）
    assert!(result.contains("匹配"), "软裁剪后头部应保留包含关键词的行");
}

#[test]
fn test_microcompact_tool_output_marked_read_file_after_optimize() {
    // R34：read_file 经 optimize 后 FILE_READ_META 被重写为 [META: xxx, PARTIAL]
    // 形式，必须同样被跳过标记保护，绝不能被压缩成几行，否则模型误判
    // "文件被压缩" 反复按行/按匹配重读。
    let content = format!(
        "[META: test_output_current.txt, PARTIAL]\n{}",
        (1..=600)
            .map(|i| format!("{:>6}\tline {}", i, i))
            .collect::<Vec<_>>()
            .join("\n")
    );

    let result = microcompact_tool_output(&content);

    assert_eq!(
        result, content,
        "optimize 后的 [META: read_file 输出必须原样保留"
    );
}

/// v1.0.428：分页续读信号必须活过 optimize（跨 crate 契约）
///
/// `read_file` 现在会在结果末尾给出 `[PAGING next_offset=N ...]`，
/// 告诉模型「文件还没读完，下一页从 N 开始」。这条信息一旦在
/// 上下文优化环节被抹掉，模型就会把一页当成全文 —— 分页机制等于不存在，
/// 而且是**静默**失效：所有工具都「成功」，只是模型不再往下读。
///
/// 故显式钉死：`FILE_READ_META` 会被压缩成 `[META: ...]`（省 token），
/// 但 PAGING 段必须原样保留。
#[test]
fn test_read_file_paging_signal_survives_optimize() {
    let body: String = (1..=300)
        .map(|i| format!("{:>6}\tcontent line {}", i, i))
        .collect::<Vec<_>>()
        .join("\n");
    let content = format!(
        "[FILE_READ_META: file='big.rs', total_lines=>5000, read_range=1-300, status=PARTIAL]\n{}\n\
         [PAGING next_offset=300 next_start_line=301 has_more=true] 文件未读完：已显示第 1-300 行。\n\
         继续读取请用 read_file(offset=300, limit=2000)。",
        body
    );

    // 直接调 optimize：microcompact 对 read_file 输出会整段跳过，
    // 走它测不到「元信息被压缩、PAGING 段保留」这个组合。
    let result = ContextManager::optimize_tool_result_content(&content);

    assert!(
        result.contains("next_offset=300"),
        "分页续读信号必须保留（否则模型以为读完了），实际输出尾部: {}",
        &result[result.len().saturating_sub(200)..]
    );
    assert!(
        result.contains("has_more=true"),
        "has_more 标记必须保留，实际输出尾部: {}",
        &result[result.len().saturating_sub(200)..]
    );
    // 元信息头仍按原规则压缩（这部分省 token 是既有行为）
    assert!(
        result.contains("[META: big.rs, PARTIAL]"),
        "FILE_READ_META 仍应被压缩为 [META: ...]，实际: {}",
        &result[..result.len().min(120)]
    );
}

#[test]
fn test_microcompact_tool_output_long_command_char_limit() {
    // Phase 1 新版分级策略：>12000 字符走硬截断（max/2 头 + max/4 尾），
    // 标记改为 "紧急压缩被截断"，替代旧版简单的 "工具输出已截断"。
    let content: String = (0..5000)
        .map(|i| format!("输出行 {} 内容内容内容内容内容内容", i))
        .collect::<Vec<_>>()
        .join("\n");

    let result = microcompact_tool_output(&content);

    assert!(result.contains("紧急压缩被截断"), ">12000 字符应走硬截断");
    assert!(result.len() < content.len());
    // 硬截断后总长度 ≈ max/2(6000) + max/4(3000) + 标记 ≈ 9000+
    assert!(result.len() < content.len(), "截断后必然比原始短");
}

#[test]
fn test_microcompact_tool_output_keeps_upto_200_lines() {
    // R33/R34：200 行内的命令输出不再被压缩，避免模型误判「输出被压缩」
    let content: String = (0..150)
        .map(|i| format!("输出行 {}", i))
        .collect::<Vec<_>>()
        .join("\n");
    let result = microcompact_tool_output(&content);
    assert_eq!(result, content, "150 行命令输出应原样保留");
}

/// 构造一条并行子代理聚合结果，模拟 v1.0.425 会话实证（2026-10-04 12:09）：
/// 4 个 explore 子代理全部成功，拼出的 output 约 33K 字符。
fn subagent_batch_result() -> String {
    let mut s = format!(
        "{}\n【并行子代理执行结果】共 4 个任务：✅ 4 成功，❌ 0 失败\n\n",
        SUBAGENT_BATCH_MARKER
    );
    for idx in 1..=4 {
        // 每个子代理产出约 8K 字符的结论清单
        let body: String = (0..220)
            .map(|i| {
                format!(
                    "- src/module_{}/service.rs:{} | 问题描述 {} | 证据 {} | 严重度: 中等\n",
                    idx,
                    i + 1,
                    i,
                    i
                )
            })
            .collect::<Vec<_>>()
            .join("");
        s.push_str(&format!(
            "--- 任务 #{}: explore-{} ---\n任务: 审查模块 {}\n状态: ✅ 成功\n{}",
            idx, idx, idx, body
        ));
    }
    s.push_str("\n【汇总】✅ 4 成功，❌ 0 失败；子代理合计 Token：输入 1844523 / 输出 37745 / 共 1882268\n");
    s
}

#[test]
fn test_subagent_batch_output_survives_microcompact() {
    // v1.0.425 回归（会话实证 2026-10-04 12:09）：
    // 子代理聚合结果此前未被保护，会超 12KB 触发 hard_truncate，
    // 中间 29006 字符被丢 → explore-2/3/4 结论整段消失。
    let content = subagent_batch_result();
    assert!(
        content.len() > MICROCOMPACT_HARD_MAX,
        "样本必须超硬截断阈值，否则测不到问题（实际 {} 字节）",
        content.len()
    );

    let result = microcompact_tool_output(&content);

    assert_eq!(
        result, content,
        "子代理聚合结果必须原样保留，不得被紧急压缩"
    );
    assert!(
        !result.contains(HARD_TRIMMED_MARKER),
        "绝不能出现「紧急压缩被截断」标记"
    );
}

#[test]
fn test_subagent_batch_keeps_all_task_sections() {
    // v1.0.425 回归：四个任务分段必须全部可见（事故中只剩 explore-1）
    let content = subagent_batch_result();
    let result = microcompact_tool_output(&content);
    for idx in 1..=4 {
        assert!(
            result.contains(&format!("--- 任务 #{}: explore-{} ---", idx, idx)),
            "任务 #{} 的结论段落丢失了",
            idx
        );
    }
}

#[test]
fn test_subagent_batch_output_survives_tool_budget() {
    // v1.0.425 回归：apply_tool_result_budget 同样必须跳过子代理聚合结果，
    // 否则会在优化阶段被砍（事故现场用的是32K 级预算，此处用极小预算固化语义）
    let content = subagent_batch_result();
    let mut msg = ChatMessage::tool_result("call_sub", content.clone());
    msg.name = Some("run_subagents_parallel".to_string());
    let mut msgs = vec![msg];

    let truncated = ContextManager::apply_tool_result_budget(&mut msgs, 1000);

    assert_eq!(truncated, 0, "子代理聚合结果不应计入截断量");
    assert_eq!(
        msgs[0].content.as_text(),
        content,
        "子代理聚合结果必须原样保留"
    );
}

#[test]
fn test_subagent_batch_marker_matches_generator_constant() {
    // v1.0.425：保护端与生成端共用同一常量，防止只改一处导致静默失效
    assert!(SUBAGENT_BATCH_MARKER.starts_with('['));
    assert!(SUBAGENT_BATCH_MARKER.contains("SUBAGENT_BATCH"));
    assert!(
        ContextManager::should_skip_tool_output_processing(&format!(
            "{}xxx",
            SUBAGENT_BATCH_MARKER
        )),
        "带标记的聚合结果必须命中保护名单"
    );
}

/// 构造一条 read_file 的完整结果：FILE_READ_META + 全部带行号内容
fn read_file_result(total_lines: usize) -> String {
    let body: String = (1..=total_lines)
        .map(|i| format!("{:>6}\tline {}", i, i))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "[FILE_READ_META: file='test_full_exam.php', total_lines={}, read_range=1-{}, status=COMPLETE]\n{}",
        total_lines, total_lines, body
    )
}

#[test]
fn test_read_file_full_output_survives_microcompact() {
    // R32 回归：read_file 完整结果（含 FILE_READ_META）绝不能被微压缩
    let content = read_file_result(526); // 526 行，反应用户场景中的 test_full_exam.php
    let result = microcompact_tool_output(&content);
    assert_eq!(result, content, "read_file 完整输出必须原样保留");
    assert!(result.contains("status=COMPLETE"));
}

#[test]
fn test_read_file_full_output_survives_tool_budget() {
    // R32 回归：apply_tool_result_budget 对 read_file 输出必须跳过优化与截断
    let content = read_file_result(526);
    let mut msg = ChatMessage::tool_result("call_1", content.clone());
    msg.name = Some("read_file".to_string());
    let mut msgs = vec![msg];
    ContextManager::apply_tool_result_budget(&mut msgs, 1000); // 预算远小于内容，仍须跳过
    assert_eq!(
        msgs[0].content.as_text(),
        content,
        "read_file 输出不能被预算截断"
    );
    // 行号必须保留（行号是 LLM 定位编辑点的重要信息，不能被 optimize 移除）
    assert!(msgs[0].content.as_text().contains("\tline 526"));
}

#[test]
fn test_microcompact_tool_output_generic() {
    // Phase 1 新版分级策略：通用内容超过 12000 字符走硬截断（max/2 头 + max/4 尾）
    let content = "a".repeat(15000);

    let result = microcompact_tool_output(&content);

    assert!(result.contains("紧急压缩被截断"), ">12000 字符应走硬截断");
    assert!(result.len() < content.len());
}

#[test]
fn test_microcompact_tool_output_short() {
    // 短内容：不需要压缩
    let content = "短内容";

    let result = microcompact_tool_output(content);

    assert_eq!(result, content);
}

#[test]
fn test_token_budget_new_fields_default() {
    let budget = TokenBudget::default();
    // v2：第 1 层预算收紧 500K→80K 字符（对齐 Claude Code 50K / MiMo 8K token 折中）
    assert_eq!(budget.max_tool_result_chars, 80_000);
    assert_eq!(budget.max_messages, 100);
    assert_eq!(budget.keep_recent_count, 20);
}

#[test]
fn test_token_budget_for_model_new_fields() {
    let budget = TokenBudget::for_model(200_000);
    assert!(budget.max_tool_result_chars > 0);
    assert!(budget.max_messages >= 20);
    assert!(budget.keep_recent_count >= 4);
}

#[test]
fn test_pipeline_compaction_result_default() {
    let result = PipelineCompactionResult::default();
    assert_eq!(result.tool_result_truncated, 0);
    assert!(!result.snip_compacted);
    assert_eq!(result.microcompact_saved, 0);
    assert!(!result.llm_compacted);
    assert!(result.summary.is_none());
}

#[test]
fn test_rebuild_usage_from_messages_empty() {
    let budget = TokenBudget::for_model(200_000);
    let mut ctx = ContextManager::new(budget, 150_000);
    ctx.rebuild_usage_from_messages(&[]);
    assert_eq!(ctx.token_usage(), 0);
}

#[test]
fn test_rebuild_usage_from_messages_nonempty() {
    let budget = TokenBudget::for_model(200_000);
    let mut ctx = ContextManager::new(budget, 150_000);

    let messages = vec![
        ChatMessage::user("Hello, this is a test message."),
        ChatMessage::assistant("Hi! I received your message."),
        ChatMessage::user("请帮我创建一个 Rust 项目"),
    ];

    ctx.rebuild_usage_from_messages(&messages);

    // 3 条消息，每条至少有 4 token 的角色开销 + 文本 token
    let usage = ctx.token_usage();
    assert!(usage > 0, "token 使用量应大于 0");
    // 至少 3 * 4 = 12 token 的角色开销
    assert!(usage >= 12, "角色开销至少 12 token，实际: {}", usage);

    // 中文消息应被正确估算（CJK 约 1.5 字符/token）
    let chinese_only = vec![ChatMessage::user("请帮我创建一个 Rust 项目")];
    ctx.rebuild_usage_from_messages(&chinese_only);
    let chinese_usage = ctx.token_usage();
    assert!(
        chinese_usage > 4,
        "中文消息 token 估算应大于 4，实际: {}",
        chinese_usage
    );
}

#[test]
fn test_rebuild_usage_resets_previous() {
    let budget = TokenBudget::for_model(200_000);
    let mut ctx = ContextManager::new(budget, 150_000);

    // 先设置一些消息
    let long_messages = vec![ChatMessage::user(
        "这是一条很长的消息，包含很多内容，用于测试 token 估算的正确性。".repeat(3),
    )];
    ctx.rebuild_usage_from_messages(&long_messages);
    let long_usage = ctx.token_usage();
    assert!(long_usage > 0);

    // 再用空消息列表重建，应重置为 0
    ctx.rebuild_usage_from_messages(&[]);
    assert_eq!(ctx.token_usage(), 0, "重建后 token 使用量应重置为 0");
}

// =========================================================================
// emergency_strip_large_images / count_images_by_type 测试
// =========================================================================

fn make_msg_with_base64_image(text: &str, data_len: usize) -> ChatMessage {
    let data = "x".repeat(data_len);
    ChatMessage::user_multimodal(text, vec![("image/png".to_string(), data)])
}

fn make_msg_with_url_image(text: &str, url: &str) -> ChatMessage {
    use sinocode_models::types::{ContentBlock, ImageSource, MessageContent};
    let mut msg = ChatMessage::user(text);
    msg.content = MessageContent::Blocks(vec![
        ContentBlock::Text {
            text: text.to_string(),
        },
        ContentBlock::Image {
            source: ImageSource::Url {
                url: url.to_string(),
            },
        },
    ]);
    msg
}

#[test]
fn test_count_images_by_type_empty() {
    let messages = vec![ChatMessage::user("hello")];
    let counts = count_images_by_type(&messages);
    assert_eq!(counts, ImageTypeCounts::default());
}

#[test]
fn test_count_images_by_type_mixed() {
    let messages = vec![
        make_msg_with_base64_image("msg1", 1000),
        make_msg_with_url_image("msg2", "https://example.com/a.png"),
        make_msg_with_base64_image("msg3", 2000),
        make_msg_with_url_image("msg4", "https://example.com/b.png"),
    ];
    let counts = count_images_by_type(&messages);
    assert_eq!(counts.base64_count, 2);
    assert_eq!(counts.base64_bytes, 3000);
    assert_eq!(counts.url_count, 2);
}

#[test]
fn test_emergency_strip_no_images() {
    let mut messages = vec![ChatMessage::user("plain text")];
    let stripped = emergency_strip_large_images(&mut messages, 1000);
    assert_eq!(stripped, 0);
}

#[test]
fn test_emergency_strip_under_budget() {
    let mut messages = vec![make_msg_with_base64_image("msg", 500)];
    // 预算 1000，实际 500，无需剥离
    let stripped = emergency_strip_large_images(&mut messages, 1000);
    assert_eq!(stripped, 0);
}

#[test]
fn test_emergency_strip_over_budget_strips_oldest_first() {
    // 三条 Base64 图片消息，分别 1000/2000/3000 字节，总 6000
    let mut messages = vec![
        make_msg_with_base64_image("oldest", 1000),
        make_msg_with_base64_image("middle", 2000),
        make_msg_with_base64_image("newest", 3000),
    ];
    // 预算 3500，需释放 2500 字节
    // 剥离 oldest(1000) + middle(2000) = 3000 >= 2500，停止
    let stripped = emergency_strip_large_images(&mut messages, 3500);
    assert_eq!(stripped, 2);

    // 验证：前两条被替换为文本标记，第三条保留
    let counts = count_images_by_type(&messages);
    assert_eq!(counts.base64_count, 1);
    assert_eq!(counts.base64_bytes, 3000);
}

#[test]
fn test_emergency_strip_url_images_never_stripped() {
    // URL 图片不计入预算，永不剥离
    let mut messages = vec![
        make_msg_with_url_image("url1", "https://example.com/a.png"),
        make_msg_with_url_image("url2", "https://example.com/b.png"),
    ];
    // 预算 0（强制触发剥离逻辑），但 URL 图片字节为 0，total=0<=0，不剥离
    let stripped = emergency_strip_large_images(&mut messages, 0);
    assert_eq!(stripped, 0);

    let counts = count_images_by_type(&messages);
    assert_eq!(counts.url_count, 2);
    assert_eq!(counts.base64_count, 0);
}

#[test]
fn test_emergency_strip_mixed_base64_and_url() {
    // 混合：1 个 URL + 2 个 Base64（各 2000 字节）
    let mut messages = vec![
        make_msg_with_url_image("url", "https://example.com/a.png"),
        make_msg_with_base64_image("b64-1", 2000),
        make_msg_with_base64_image("b64-2", 2000),
    ];
    // 预算 1000，需释放 3000 字节
    let stripped = emergency_strip_large_images(&mut messages, 1000);
    // 两个 Base64 都被剥离
    assert_eq!(stripped, 2);

    // URL 图片应保留
    let counts = count_images_by_type(&messages);
    assert_eq!(counts.url_count, 1);
    assert_eq!(counts.base64_count, 0);
}

#[test]
fn test_emergency_strip_with_options_preserve_latest() {
    // 三条 Base64 图片，分别 1000/1000/5000 字节，总 7000
    let mut messages = vec![
        make_msg_with_base64_image("oldest", 1000),
        make_msg_with_base64_image("middle", 1000),
        make_msg_with_base64_image("latest", 5000),
    ];
    // 预算 1000，需释放 6000 字节
    // preserve_latest=true：先剥离 oldest+middle(2000)，仍不达标，再剥离 latest(5000)
    let stripped = emergency_strip_large_images_with_options(&mut messages, 1000, true);
    // 第一次剥离 oldest+middle=2000，不够；继续剥离 latest
    // 但 latest 是最后一条，第一遍跳过，第二遍才剥离
    // 剥离 oldest(1000) + middle(1000) = 2000 < 6000，第二遍剥离 latest(5000) → 总 7000 >= 6000
    assert_eq!(stripped, 3);
    let counts = count_images_by_type(&messages);
    assert_eq!(counts.base64_count, 0);
}

#[test]
fn test_emergency_strip_with_options_preserve_latest_keeps_latest_when_enough_freed() {
    // 三条 Base64 图片：oldest=5000, middle=2000, latest=1000，总 8000
    let mut messages = vec![
        make_msg_with_base64_image("oldest", 5000),
        make_msg_with_base64_image("middle", 2000),
        make_msg_with_base64_image("latest", 1000),
    ];
    // 预算 1500，需释放 6500 字节
    // preserve_latest=true：剥离 oldest(5000) + middle(2000) = 7000 >= 6500，无需剥离 latest
    let stripped = emergency_strip_large_images_with_options(&mut messages, 1500, true);
    assert_eq!(stripped, 2);

    // latest 应保留
    let counts = count_images_by_type(&messages);
    assert_eq!(counts.base64_count, 1);
    assert_eq!(counts.base64_bytes, 1000);
}

#[test]
fn test_emergency_strip_with_options_no_preserve_strips_in_order() {
    // preserve_latest=false：行为应与 emergency_strip_large_images 一致
    let mut messages1 = vec![
        make_msg_with_base64_image("oldest", 1000),
        make_msg_with_base64_image("middle", 2000),
        make_msg_with_base64_image("newest", 3000),
    ];
    let mut messages2 = messages1.clone();

    let s1 = emergency_strip_large_images(&mut messages1, 3500);
    let s2 = emergency_strip_large_images_with_options(&mut messages2, 3500, false);
    assert_eq!(s1, s2);
    assert_eq!(
        count_images_by_type(&messages1),
        count_images_by_type(&messages2)
    );
}

#[test]
fn test_emergency_strip_with_options_no_images() {
    let mut messages = vec![ChatMessage::user("plain text")];
    let stripped = emergency_strip_large_images_with_options(&mut messages, 1000, true);
    assert_eq!(stripped, 0);
}

#[test]
fn test_emergency_strip_with_options_only_url_images() {
    let mut messages = vec![
        make_msg_with_url_image("url1", "https://example.com/a.png"),
        make_msg_with_url_image("url2", "https://example.com/b.png"),
    ];
    // URL 图片不计入预算，base64_bytes=0 <= 0，无需剥离
    let stripped = emergency_strip_large_images_with_options(&mut messages, 0, true);
    assert_eq!(stripped, 0);
}

#[test]
fn test_emergency_strip_replaces_with_text_marker() {
    let mut messages = vec![make_msg_with_base64_image("msg", 1000)];
    let stripped = emergency_strip_large_images(&mut messages, 0);
    assert_eq!(stripped, 1);

    // 验证图片被替换为文本标记
    use sinocode_models::types::{ContentBlock, MessageContent};
    let content = &messages[0].content;
    match content {
        MessageContent::Blocks(blocks) => {
            let has_text_marker = blocks.iter().any(|b| match b {
                ContentBlock::Text { text } => text.contains("Image omitted"),
                _ => false,
            });
            assert!(has_text_marker, "应包含图片剥离文本标记");
        }
        _ => panic!("应为 Blocks 变体"),
    }
}

// =====================================================================
// P0/P1 缓存对齐压缩 + 预生成轮次摘要 单元测试
// =====================================================================

/// 测试用 Noop Provider（调用即失败，用于门控测试）
struct NoopProvider {
    config: sinocode_models::provider::ProviderConfig,
}

#[async_trait::async_trait]
impl sinocode_models::provider::ModelProvider for NoopProvider {
    async fn chat(
        &self,
        _request: sinocode_models::types::ChatRequest,
    ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
        Err(sinocode_models::error::ModelError::ApiError(
            "noop provider".to_string(),
        ))
    }

    fn provider_type(&self) -> sinocode_models::provider::ProviderType {
        sinocode_models::provider::ProviderType::OpenAI
    }

    fn config(&self) -> &sinocode_models::provider::ProviderConfig {
        &self.config
    }
}

fn noop_provider() -> std::sync::Arc<dyn sinocode_models::provider::ModelProvider> {
    std::sync::Arc::new(NoopProvider {
        config: sinocode_models::provider::ProviderConfig::openai("mock-key"),
    })
}

/// P0-2 阈值门控：短对话轮不触发后台摘要生成
#[tokio::test]
async fn test_turn_digest_small_segment_skipped() {
    let ctx = ContextManager::new(TokenBudget::default(), 150_000);
    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("你好"),
        ChatMessage::assistant("你好！"),
    ];
    ctx.spawn_turn_digest_if_worthwhile(&messages, noop_provider(), "test-model".into(), None);
    let store = ctx.prepared_digests_store();
    let store = store.lock().unwrap();
    assert!(!store.generating, "短对话轮不应触发后台摘要生成");
    assert!(store.digests.is_empty());
}

/// P0-2 阈值门控：新增区段足够大时生成任务被调度（水位线推进前 generating=true）
#[tokio::test]
async fn test_turn_digest_large_segment_spawns() {
    let ctx = ContextManager::new(TokenBudget::default(), 150_000);
    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("任务：执行一个大型任务"),
        ChatMessage::assistant("x".repeat(40_000)), // ≈10K token，超过阈值
    ];
    ctx.spawn_turn_digest_if_worthwhile(&messages, noop_provider(), "test-model".into(), None);
    let store = ctx.prepared_digests_store();
    {
        let store = store.lock().unwrap();
        // current_thread runtime 下，spawn 的任务尚未执行
        assert!(store.generating, "大区段应触发后台生成任务");
    }
    // 让后台任务执行完（noop provider 报错 → generating 复位、无摘要）
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let store = store.lock().unwrap();
    assert!(!store.generating, "失败后 generating 应复位");
    assert!(store.digests.is_empty(), "失败的生成不应产出摘要");
}

/// P0-2b：预生成摘要成功拼装（含旧 compacted_summary）
#[test]
fn test_assemble_prepared_digest_summary_success() {
    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    let mut messages = vec![ChatMessage::system("系统指令")];
    for i in 0..8 {
        messages.push(ChatMessage::user(format!("消息{}", i)));
        messages.push(ChatMessage::assistant(format!("回复{}", i)));
    }
    ctx.compacted_summary = Some("旧摘要内容".to_string());

    let non_system: Vec<&ChatMessage> = messages.iter().filter(|m| m.role != "system").collect();
    let w = 10;
    {
        let digest_store = ctx.prepared_digests_store();
        let mut store = digest_store.lock().unwrap();
        store.digests.push(TurnDigest {
            summary: "第一轮任务摘要：完成了 A 功能".to_string(),
            covered_upto: w,
            source_tokens: 5_000,
            created_at_ms: 0,
        });
        store.digested_upto = w;
        store.watermark_signature = message_signature(non_system[w - 1]);
    }

    let assembled = ctx.assemble_prepared_digest_summary(&messages);
    assert!(assembled.is_some(), "条件满足时应成功拼装");
    let summary = assembled.unwrap();
    assert!(summary.contains("旧摘要内容"));
    assert!(summary.contains("第一轮任务摘要"));
}

/// P0-2b：水位线签名不匹配（消息列表被重建）→ 拒绝拼装并重置
#[test]
fn test_assemble_prepared_digest_watermark_mismatch() {
    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    let mut messages = vec![ChatMessage::system("系统指令")];
    for i in 0..8 {
        messages.push(ChatMessage::user(format!("消息{}", i)));
        messages.push(ChatMessage::assistant(format!("回复{}", i)));
    }

    {
        let digest_store = ctx.prepared_digests_store();
        let mut store = digest_store.lock().unwrap();
        store.digests.push(TurnDigest {
            summary: "摘要".to_string(),
            covered_upto: 10,
            source_tokens: 5_000,
            created_at_ms: 0,
        });
        store.digested_upto = 10;
        store.watermark_signature = 12345; // 与实际消息不匹配
    }

    let assembled = ctx.assemble_prepared_digest_summary(&messages);
    assert!(assembled.is_none(), "签名不匹配应拒绝拼装");
    let digest_store = ctx.prepared_digests_store();
    let store = digest_store.lock().unwrap();
    assert!(store.digests.is_empty(), "签名不匹配后应重置存储");
    assert_eq!(store.digested_upto, 0);
    // 消除 unused 警告（compacted_summary 在拼装时使用）
    ctx.compacted_summary = None;
}

/// P0-2b：未覆盖中段过大 → 回退 LLM 摘要（返回 None）
#[test]
fn test_assemble_prepared_digest_middle_too_large() {
    let budget = TokenBudget {
        total_capacity: 30_000,
        ..Default::default()
    };
    let ctx = ContextManager::new(budget, 24_000);
    let mut messages = vec![ChatMessage::system("系统指令")];
    messages.push(ChatMessage::user("任务开始"));
    messages.push(ChatMessage::assistant("开始执行"));
    // 中段：大量未被摘要覆盖的内容（≈ 30K token，远超 TURN_DIGEST_MIN_TOKENS）
    for i in 0..6 {
        messages.push(ChatMessage::assistant(format!(
            "中段内容{}：{}",
            i,
            "y".repeat(20_000)
        )));
    }
    messages.push(ChatMessage::user("最近的消息"));

    let non_system: Vec<&ChatMessage> = messages.iter().filter(|m| m.role != "system").collect();
    let w = 2;
    {
        let digest_store = ctx.prepared_digests_store();
        let mut store = digest_store.lock().unwrap();
        store.digests.push(TurnDigest {
            summary: "早期摘要".to_string(),
            covered_upto: w,
            source_tokens: 5_000,
            created_at_ms: 0,
        });
        store.digested_upto = w;
        store.watermark_signature = message_signature(non_system[w - 1]);
    }

    let assembled = ctx.assemble_prepared_digest_summary(&messages);
    assert!(assembled.is_none(), "未覆盖中段过大时应回退 LLM 摘要");
}

/// P0-1：缓存对齐压缩请求形态——前缀原样重放 + 追加唯一指令消息
#[tokio::test]
async fn test_compact_with_llm_cache_aligned_request_form() {
    use sinocode_models::types::{Choice, Usage};
    use std::sync::Mutex as StdMutex;

    struct CapturingProvider {
        config: sinocode_models::provider::ProviderConfig,
        captured: StdMutex<Vec<sinocode_models::types::ChatRequest>>,
    }

    #[async_trait::async_trait]
    impl sinocode_models::provider::ModelProvider for CapturingProvider {
        async fn chat(
            &self,
            request: sinocode_models::types::ChatRequest,
        ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
            self.captured.lock().unwrap().push(request);
            Ok(sinocode_models::types::ChatResponse {
                capture: Default::default(),
                id: "mock".to_string(),
                model: "test-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("## 任务目标\n测试摘要"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    cache_fields_reported: true,
                    prompt_tokens: 10,
                    completion_tokens: 5,
                    total_tokens: 15,
                    ..Default::default()
                },
                thinking: None,
            })
        }

        fn provider_type(&self) -> sinocode_models::provider::ProviderType {
            sinocode_models::provider::ProviderType::OpenAI
        }

        fn config(&self) -> &sinocode_models::provider::ProviderConfig {
            &self.config
        }
    }

    let provider = std::sync::Arc::new(CapturingProvider {
        config: sinocode_models::provider::ProviderConfig::openai("mock-key"),
        captured: StdMutex::new(Vec::new()),
    });

    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    ctx.set_task_goal("完成测试任务");
    let mut messages = vec![ChatMessage::system("系统指令")];
    messages.push(ChatMessage::user("任务：执行测试"));
    messages.push(ChatMessage::assistant("z".repeat(4_000))); // ≈1K token

    let (ok, _usage) = ctx
        .compact_with_llm(&messages, provider.as_ref(), "test-model", "", None)
        .await
        .unwrap();
    assert!(ok, "应成功生成 LLM 摘要");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let req = &captured[0];

    // Pi 式摘要：独立请求形态 = 2 条消息
    //   [0] system: "You are a conversation summarizer..."
    //   [1] user: "<conversation>...</conversation>" + 结构化摘要提示
    assert_eq!(
        req.messages.len(),
        2,
        "Pi 式摘要 = 2 条独立消息（system summarizer + user with <conversation>）"
    );

    let sys_msg = &req.messages[0];
    assert_eq!(sys_msg.role, "system");
    assert!(
        sys_msg
            .content
            .as_text()
            .contains("conversation summarizer"),
        "系统提示应明确是总结任务"
    );

    let user_msg = &req.messages[1];
    assert_eq!(user_msg.role, "user");
    let user_text = user_msg.content.as_text();
    assert!(user_text.contains("<conversation>"), "应包含对话历史标签");
    assert!(user_text.contains("## Goal"), "Pi 式结构化格式应包含 Goal");
    assert!(
        user_text.contains("## Progress"),
        "Pi 式结构化格式应包含 Progress"
    );
    assert!(
        user_text.contains("## Key Decisions"),
        "Pi 式结构化格式应包含 Key Decisions"
    );

    // 模型选择与输出预算
    assert_eq!(req.model, "test-model", "应使用传入的模型");
    assert!(
        req.max_tokens.unwrap() >= 512,
        "应设置合理的输出预算（≥ 512）"
    );

    // 摘要任务严禁工具（Pi 做法）
    assert!(
        req.tools.is_none(),
        "Pi 式摘要请求不应携带工具 schema（summary 是纯文本生成任务）"
    );

    // 温度设为 0（摘要要稳定可复现）
    assert_eq!(req.temperature, Some(0.0));

    // 摘要生效
    assert!(ctx.compacted_summary().is_some());
}

/// C3：压缩请求不携带工具 schema（Pi 做法：summary 是纯文本生成任务）
///
/// Pi 的 completeSummarization 始终不携带 tools：
///   const options: SimpleStreamOptions = { ...options, cacheRetention: "none" };
/// summary 任务目标是输出结构化 Markdown 摘要，不是继续对话或调用工具。
/// 即使传入了 tools 参数也应忽略，防止 LLM 尝试在 summary 中 tool_call。
#[tokio::test]
async fn test_compact_with_llm_carries_tools() {
    use sinocode_models::types::{Choice, FunctionDefinition, ToolDefinition, Usage};
    use std::sync::Mutex as StdMutex;

    fn tool_def(name: &str) -> ToolDefinition {
        ToolDefinition {
            tool_type: "function".to_string(),
            function: FunctionDefinition {
                name: name.to_string(),
                description: "工具描述".to_string(),
                parameters: serde_json::json!({"type": "object"}),
            },
            cache_control: None,
        }
    }

    struct CapturingProvider {
        config: sinocode_models::provider::ProviderConfig,
        captured: StdMutex<Vec<sinocode_models::types::ChatRequest>>,
    }

    #[async_trait::async_trait]
    impl sinocode_models::provider::ModelProvider for CapturingProvider {
        async fn chat(
            &self,
            request: sinocode_models::types::ChatRequest,
        ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
            self.captured.lock().unwrap().push(request.clone());
            Ok(sinocode_models::types::ChatResponse {
                capture: Default::default(),
                id: "mock".to_string(),
                model: "mock".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("压缩摘要"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn context_window(&self) -> usize {
            128_000
        }
        fn supports_tools(&self) -> bool {
            true
        }
        fn provider_type(&self) -> sinocode_models::provider::ProviderType {
            sinocode_models::provider::ProviderType::OpenAI
        }
        fn config(&self) -> &sinocode_models::provider::ProviderConfig {
            &self.config
        }
    }

    let provider = std::sync::Arc::new(CapturingProvider {
        config: sinocode_models::provider::ProviderConfig::openai("mock-key"),
        captured: StdMutex::new(Vec::new()),
    });

    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    ctx.set_task_goal("完成测试任务");
    let mut messages = vec![ChatMessage::system("系统指令")];
    messages.push(ChatMessage::user("任务：执行测试"));
    messages.push(ChatMessage::assistant("z".repeat(4_000)));

    let tools = vec![tool_def("read_file"), tool_def("edit_file")];
    let (ok, _usage) = ctx
        .compact_with_llm(&messages, provider.as_ref(), "test-model", "", Some(&tools))
        .await
        .unwrap();
    assert!(ok, "应成功生成 LLM 摘要");

    let captured = provider.captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let req = &captured[0];
    // Pi 做法：摘要请求严禁工具 schema（即使传入了 tools 参数也忽略）
    assert!(
        req.tools.is_none(),
        "Pi 式摘要请求不应携带工具 schema（即使传入了 tools 参数也忽略）"
    );
}

/// v1.0.414 S4：文件清单程序化追加 + 跨压缩累积（对标 Pi file-operations）
#[tokio::test]
async fn test_compact_with_llm_file_manifest_accumulates() {
    use sinocode_models::types::{Choice, FunctionCall, ToolCall, Usage};

    struct StubProvider;

    #[async_trait::async_trait]
    impl sinocode_models::provider::ModelProvider for StubProvider {
        async fn chat(
            &self,
            _request: sinocode_models::types::ChatRequest,
        ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
            // 模型故意模仿输出清单标签（幻觉文件），宿主必须剥离并替换为权威清单
            Ok(sinocode_models::types::ChatResponse {
                capture: Default::default(),
                id: "mock".to_string(),
                model: "mock".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(
                        "## Goal\n测试\n\n<modified-files>\n幻觉文件.txt\n</modified-files>",
                    ),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> sinocode_models::provider::ProviderType {
            sinocode_models::provider::ProviderType::OpenAI
        }
        fn config(&self) -> &sinocode_models::provider::ProviderConfig {
            static CONFIG: std::sync::OnceLock<sinocode_models::provider::ProviderConfig> =
                std::sync::OnceLock::new();
            CONFIG.get_or_init(|| sinocode_models::provider::ProviderConfig::openai("k"))
        }
    }

    fn call(id: &str, name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: name.to_string(),
                arguments: args.to_string(),
            },
        }
    }

    let provider = std::sync::Arc::new(StubProvider);
    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    ctx.set_task_goal("文件清单任务");

    // ── 第一次压缩：读过 a.rs ──
    let messages1 = vec![
        ChatMessage::user("任务：读取 a.rs"),
        ChatMessage::assistant_with_tools(
            "",
            vec![call("c1", "read_file", r#"{"path":"src/a.rs"}"#)],
        ),
        ChatMessage::tool_result("c1", "文件内容"),
        ChatMessage::assistant("z".repeat(4_000)),
    ];
    let (ok, _) = ctx
        .compact_with_llm(&messages1, provider.as_ref(), "test-model", "", None)
        .await
        .unwrap();
    assert!(ok, "第一次压缩应成功");

    let summary1 = ctx.compacted_summary().expect("摘要应落库").to_string();
    assert!(
        summary1.contains("<read-files>\nsrc/a.rs\n</read-files>"),
        "应程序化追加真实读取清单，实际：{summary1}"
    );
    assert!(
        !summary1.contains("幻觉文件"),
        "模型模仿输出的标签段必须被剥离，实际：{summary1}"
    );

    // ── 第二次压缩（增量）：编辑 b.rs；旧摘要的 a.rs 必须累积保留 ──
    let messages2 = vec![
        ChatMessage::user("继续：编辑 b.rs"),
        ChatMessage::assistant_with_tools(
            "",
            vec![call("c2", "edit_file", r#"{"file_path":"src/b.rs"}"#)],
        ),
        ChatMessage::tool_result("c2", "已修改"),
        ChatMessage::assistant("z".repeat(4_000)),
    ];
    let (ok2, _) = ctx
        .compact_with_llm(&messages2, provider.as_ref(), "test-model", "", None)
        .await
        .unwrap();
    assert!(ok2, "第二次压缩应成功");

    let summary2 = ctx.compacted_summary().expect("摘要应落库");
    assert!(
        summary2.contains("<read-files>\nsrc/a.rs\n</read-files>"),
        "跨压缩后旧清单 a.rs 必须保留，实际：{summary2}"
    );
    assert!(
        summary2.contains("<modified-files>\nsrc/b.rs\n</modified-files>"),
        "本轮修改的 b.rs 必须进修改清单，实际：{summary2}"
    );
}

/// P2 经济性门槛：对话总量过小（< MIN_FOLD_TOKENS）直接跳过 LLM 摘要
#[tokio::test]
async fn test_compact_with_llm_economics_gate() {
    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    let messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("你好"),
        ChatMessage::assistant("你好！"),
    ];
    let (ok, _usage) = ctx
        .compact_with_llm(&messages, noop_provider().as_ref(), "test-model", "", None)
        .await
        .unwrap();
    assert!(!ok, "对话总量过小应跳过 LLM 摘要调用");
}

// =========================================================================
// v1.0.618：P1 压缩能力增强回归测试（摘要路由 + 按 provider/model 策略表）
// =========================================================================

/// P1.2：摘要路由解析 —— 优先级：显式配置 > 最近 assistant > 当前模型。
#[test]
fn test_resolve_summarization_target_precedence() {
    use crate::context::ContextManager;

    // ① 显式配置优先
    let (p, m) = ContextManager::resolve_summarization_target(
        Some("deepseek/deepseek-chat"),
        None,
        "gpt-4o",
    );
    assert_eq!(p, "deepseek");
    assert_eq!(m, "deepseek-chat");

    // ② 无显式配置时跟随最近 assistant
    let (p, m) =
        ContextManager::resolve_summarization_target(None, Some("openai/gpt-4o-mini"), "gpt-4o");
    assert_eq!(p, "openai");
    assert_eq!(m, "gpt-4o-mini");

    // ③ 前两者都缺时回退当前模型
    let (p, m) = ContextManager::resolve_summarization_target(None, None, "deepseek-chat");
    assert_eq!(p, "");
    assert_eq!(m, "deepseek-chat");

    // ④ 显式配置为空字符串时跳过，跟随最近 assistant
    let (p, m) =
        ContextManager::resolve_summarization_target(Some(""), Some("ollama/llama3"), "gpt-4o");
    assert_eq!(p, "ollama");
    assert_eq!(m, "llama3");
}

/// P1.3：按 provider/model 策略表解析 —— 精确匹配（忽略大小写）。
#[test]
fn test_resolve_model_compaction_policy_exact_match() {
    use crate::agent::ModelCompactionPolicy;
    use crate::context::ContextManager;

    let policies = vec![
        ModelCompactionPolicy {
            provider: "deepseek".to_string(),
            model: "deepseek-chat".to_string(),
            threshold_ratio: Some(0.7),
            headroom_tokens: Some(4096),
            retain_tokens: Some(2048),
            max_tokens: Some(4096),
        },
        ModelCompactionPolicy {
            provider: "openai".to_string(),
            model: "gpt-4o".to_string(),
            threshold_ratio: None,
            headroom_tokens: None,
            retain_tokens: None,
            max_tokens: None,
        },
    ];

    // 命中第一条
    let hit =
        ContextManager::resolve_model_compaction_policy(&policies, "deepseek", "deepseek-chat");
    assert!(hit.is_some());
    assert_eq!(hit.unwrap().threshold_ratio, Some(0.7));

    // 大小写不敏感
    let hit =
        ContextManager::resolve_model_compaction_policy(&policies, "DEEPSEEK", "DeepSeek-Chat");
    assert!(hit.is_some());

    // 未命中
    let miss = ContextManager::resolve_model_compaction_policy(&policies, "anthropic", "claude-3");
    assert!(miss.is_none());
}

// =========================================================================
// v1.0.618：P2 摘要事件可审计 + 8 段固定结构回归测试
// =========================================================================

/// P2.7：CompactionEvent 新增可审计字段（usage / is_llm_stream / summarization_model）
/// 序列化往返 + 旧事件反序列化兼容（skip_serializing_if = Option::is_none 保证旧 JSON 不炸）。
#[test]
fn test_compaction_event_audit_fields_roundtrip() {
    use crate::compaction_event::{CompactionEvent, CompactionTrigger, CompactionUsage};

    let mut event = CompactionEvent::new(CompactionTrigger::Auto);
    event.usage = Some(CompactionUsage {
        prompt_tokens: 1000,
        completion_tokens: 200,
        total_tokens: 1200,
    });
    event.is_llm_stream = Some(true);
    event.summarization_model = Some("deepseek/deepseek-chat".to_string());

    let json = serde_json::to_string(&event).unwrap();
    let restored: CompactionEvent = serde_json::from_str(&json).unwrap();
    assert_eq!(restored.usage, event.usage);
    assert_eq!(restored.is_llm_stream, event.is_llm_stream);
    assert_eq!(restored.summarization_model, event.summarization_model);

    // 旧事件（无审计字段）反序列化兼容：缺省字段走 serde(default) 不炸
    let legacy_json = r#"{
        "trigger": "auto",
        "pre_tokens": 100,
        "post_tokens": 50,
        "tokens_saved": 50,
        "messages_dropped": 0,
        "messages_compacted": 10,
        "summary_chars": 1000,
        "active_messages": 5,
        "timestamp": "2026-12-01T00:00:00Z"
    }"#;
    let legacy: CompactionEvent = serde_json::from_str(legacy_json).unwrap();
    assert!(legacy.usage.is_none(), "旧事件缺 usage 应默认 None");
    assert!(legacy.is_llm_stream.is_none());
    assert!(legacy.summarization_model.is_none());
}

/// P2.7：usage_from_model_usage 转换
#[test]
fn test_compaction_event_usage_from_model_usage() {
    use crate::compaction_event::{CompactionEvent, CompactionUsage};
    use sinocode_models::types::Usage;

    let u = Usage {
        cache_fields_reported: true,
        prompt_tokens: 500,
        completion_tokens: 100,
        total_tokens: 600,
        ..Default::default()
    };
    let cu = CompactionEvent::usage_from_model_usage(&u);
    assert_eq!(
        cu,
        CompactionUsage {
            prompt_tokens: 500,
            completion_tokens: 100,
            total_tokens: 600,
        }
    );
}

/// P2.8：摘要 prompt 必须包含固定段结构（6 段顶层：Goal / Constraints & Preferences /
/// Progress / Key Decisions / Next Steps / Critical Context）+「合并而非转发」显式指令。
/// 注：DSH 用 8 段（Primary Request / Key Concepts / Files & Code / Errors & Fixes /
/// Pending Jobs / Current Work / Next Step / Critical Context）；SinoCode 的 6 段
/// 结构语义等价但命名不同（Progress 段含 Done/In Progress/Blocked 三个子段，
/// 覆盖了 DSH 的 Pending Jobs + Current Work + Errors & Fixes 语义）。
#[test]
fn test_compaction_prompt_has_fixed_structure_and_merge_rule() {
    let prompt =
        ContextManager::build_compaction_prompt_for_test("对话内容", Some("旧摘要"), "用户指令");
    // 6 段固定结构
    for section in [
        "## Goal",
        "## Constraints & Preferences",
        "## Progress",
        "## Key Decisions",
        "## Next Steps",
        "## Critical Context",
    ] {
        assert!(
            prompt.contains(section),
            "摘要 prompt 必须包含固定段 {section}: {prompt}"
        );
    }
    // 「合并而非转发」显式指令（P0 防递归膨胀的关键 prompt 层防线）
    assert!(
        prompt.contains("MERGE, DO NOT FORWARD VERBATIM"),
        "增量摘要必须含「合并而非转发」显式指令（防 12 层嵌套递归膨胀）"
    );
    // 用户指令透传
    assert!(prompt.contains("用户指令"));
}

// =========================================================================
// v1.0.618：P1.4 模型切换预压回归测试（stable id 保留）
// =========================================================================

/// P1.4 / P3（v1.0.619）：compact_conversation_direct 经 prompt_message_to_chat
/// 重建消息，会丢 stable id / tool_calls / tool_call_id。v1.0.619 起该修复已下沉
/// 到 compact_conversation_direct 内部（自动调用 carry_over_message_ids），所有调用方
/// （GUI /compact 空闲路径、CLI /compact、precompact_for_model_switch）均无需再单独
/// 处理。本测试直接验证 carry_over_message_ids 的「尾部继承」行为，锁定该机制可用：
/// 构造 4 条原始消息（含 stable id），模拟压缩后只保留尾部 2 条（前 2 条被摘要
/// 替换），断言尾部 2 条继承回原 id。
#[test]
fn test_precompact_for_model_switch_preserves_stable_ids_via_carry_over() {
    use crate::session_store::carry_over_message_ids;

    // 原始消息（带 stable id，模拟已持久化的历史）
    let original = vec![
        ChatMessage::user("任务目标"),
        ChatMessage::assistant("我开始执行"),
        ChatMessage::assistant_with_tools(
            "调用工具",
            vec![sinocode_models::types::ToolCall {
                id: "call_X".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "run_command".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        ),
        ChatMessage::tool_result("call_X", "结果 X"),
    ];
    // 模拟：每条消息已有 stable id（ensure_stable_id 在持久化时已生成）
    let original_ids: Vec<_> = original
        .iter()
        .map(|m| m.id.clone().unwrap_or_default())
        .collect();
    assert!(
        original_ids.iter().all(|id| !id.is_empty()),
        "原始消息必须已带 stable id"
    );

    // 模拟预压：compact_conversation_direct 只保留尾部 2 条（前 2 条被摘要替换）。
    // compacted_messages() 经 prompt_message_to_chat 重建，新消息 id=None。
    let mut new_msgs: Vec<ChatMessage> = original[2..].to_vec();
    for m in new_msgs.iter_mut() {
        m.id = None; // 模拟重建后丢失 stable id
    }

    // carry_over_message_ids 按尾部逐字比对，把未改动尾部继承回原 id
    carry_over_message_ids(&original, &mut new_msgs);

    // 断言尾部 2 条继承回原 id
    let new_ids: Vec<_> = new_msgs
        .iter()
        .map(|m| m.id.clone().unwrap_or_default())
        .collect();
    assert_eq!(new_ids.len(), 2, "尾部 2 条消息保留");
    assert_eq!(
        new_ids[0], original_ids[2],
        "尾部第 1 条（asst tool_calls）必须继承原 id"
    );
    assert_eq!(
        new_ids[1], original_ids[3],
        "尾部第 2 条（tool_result）必须继承原 id"
    );
}

// =========================================================================
// v1.0.618：P2.9 tool-pairing O(1) 平衡表回归测试
// =========================================================================

/// P2.9：snip 切点调整 —— 切点落在 tool_result 时，必须回退到该 tool_result
/// 配对的**最早** assistant(tool_calls) 下标（覆盖并行工具调用组）。
///
/// 旧实现 O(k²) 全量回溯；新实现 O(n) 建表 + O(1) 查表。本测试锁定切点语义
/// 不变：构造 [user, asst(tools=[A,B]), tool(A), tool(B), user, asst(tools=[C]),
/// tool(C), user]，keep_recent_count=4 使切点落在 tool(C)（index=5），
/// 必须回退到 asst(tools=[C])（index=4），而不是停在 tool(C)。
#[test]
fn test_snip_cut_point_rolls_back_to_earliest_tool_use() {
    let _ctx = ContextManager::new(TokenBudget::default(), 200_000);
    // 7 条消息：user@0, asst[0]@1, tool(A)@2, tool(B)@3, user@4, asst[1]@5, tool(C)@6
    // 非系统消息 7 条，keep_recent_count=4 → recent_start = 7-4 = 3（tool(B)@3）
    // tool(B) 的最早配对 asst[0] 在 index 1 → 回退到 1
    let mut messages = vec![
        ChatMessage::user("任务"),
        ChatMessage::assistant_with_tools(
            "调用工具组 1",
            vec![
                sinocode_models::types::ToolCall {
                    id: "call_A".to_string(),
                    call_type: "function".to_string(),
                    function: sinocode_models::types::FunctionCall {
                        name: "read_file".to_string(),
                        arguments: "{}".to_string(),
                    },
                },
                sinocode_models::types::ToolCall {
                    id: "call_B".to_string(),
                    call_type: "function".to_string(),
                    function: sinocode_models::types::FunctionCall {
                        name: "read_file".to_string(),
                        arguments: "{}".to_string(),
                    },
                },
            ],
        ),
        ChatMessage::tool_result("call_A", "结果 A"),
        ChatMessage::tool_result("call_B", "结果 B"),
        ChatMessage::user("中间消息"),
        ChatMessage::assistant_with_tools(
            "调用工具组 2",
            vec![sinocode_models::types::ToolCall {
                id: "call_C".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "run_command".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        ),
        ChatMessage::tool_result("call_C", "结果 C"),
    ];

    // 让 snip 触发：把 max_messages 设得比 messages.len() 小
    let max_messages = 5;
    let keep_recent_count = 4;
    // pressure=1（中等压力）
    let changed =
        ContextManager::snip_compact_if_needed(&mut messages, max_messages, keep_recent_count, 1);

    // snip 应触发裁剪（7 > 5 且 pressure > 0）
    assert!(changed, "snip 应触发（7 条消息 > max_messages=5）");
    // 裁剪后，tool_result 段必须配对完整：
    // 任何保留的 tool(C) 必须紧跟其配对 asst[1]（最早配对下标）
    let tool_c_idx = messages
        .iter()
        .position(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call_C"))
        .expect("tool(C) 应被保留（keep_recent_count=4 覆盖它）");
    if tool_c_idx > 0 {
        let prev = &messages[tool_c_idx - 1];
        assert!(
            prev.role == "assistant"
                && prev
                    .tool_calls
                    .as_ref()
                    .is_some_and(|tcs| tcs.iter().any(|tc| tc.id == "call_C")),
            "tool(C) 前一条必须是配对 asst[1]（O(1) 查表语义：回退到最早配对），实际: {:?}",
            prev.role
        );
    }
}

/// P2.9：孤立 tool_result（无配对 assistant）不触发回退（保持原切点）。
///
/// 与 DSH `toolPairingBalancedBefore` 一致：查表失败（无配对）时**保持原切点**，
/// 不向前回退。构造「recent_start 落在孤立 tool_result」的场景，验证 snip 切点
/// 调整不回退（若回退到 0 会让 middle 段为空、snip 不触发）。
/// 降级孤立 tool_result 是 `normalize_compact_tail_pairing` 的职责（压缩收尾时
/// 全序列扫描兜底），不是 snip 切点调整的职责。
#[test]
fn test_snip_cut_point_orphan_tool_no_rollback() {
    let _ctx = ContextManager::new(TokenBudget::default(), 200_000);
    // 消息：user@0, user@1, tool(ORPHAN)@2, user@3（4 条非系统消息）
    // keep_recent_count=2 → recent_start = 4 - 2 = 2（tool(ORPHAN)@2）
    // ORPHAN 无配对 asst → 查表失败 → 保持 recent_start=2（不回退到 0）
    // 正确语义：middle 段 = [user@0, user@1]（非空），snip 触发并折叠 middle。
    // 若错误回退到 0：middle 段为空，snip 不触发（changed=false）。
    let mut messages = vec![
        ChatMessage::user("任务"),
        ChatMessage::user("中间用户消息"),
        ChatMessage::tool_result("ORPHAN", "孤立结果"),
        ChatMessage::user("后续"),
    ];

    let max_messages = 3;
    let keep_recent_count = 2;
    let changed =
        ContextManager::snip_compact_if_needed(&mut messages, max_messages, keep_recent_count, 1);

    assert!(
        changed,
        "孤立 tool_result 不应回退切点到 0（middle 段非空 [user@0,user@1]），snip 必须触发；\
         若 changed=false 说明切点错误回退导致 middle 段为空"
    );
}

// =========================================================================
// v1.0.618：P0 压缩死循环治理回归测试（shrink validation + 裁剪短路 LLM）
// =========================================================================

/// P0.1：shrink validation —— 摘要必须比被替换的历史段小，否则拒绝 LLM 摘要。
///
/// 构造一个「历史段 token 很小（几条短消息），但 LLM 摘要模型输出比它大」的
/// 场景（用 mock provider 的固定超长摘要模拟弱模型不听话），断言
/// `compact_with_llm` 返回 `Ok((false, _))` 并把 `compacted_summary` 置 None，
/// 让调用方回退到规则式压缩。
#[tokio::test]
async fn test_compact_with_llm_shrink_validation_rejects_oversized_summary() {
    // 用 mock provider 模拟「摘要比被替换段大」的场景。
    // 极短历史段（3 条短消息，约 30 token）+ 固定超长摘要（6000 字符上限），
    // shrink validation 必失败。
    use sinocode_models::error::ModelResult;
    use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use sinocode_models::types::{ChatMessage, ChatRequest, ChatResponse, Choice, Usage};

    struct BigSummaryProvider {
        config: ProviderConfig,
    }
    #[async_trait::async_trait]
    impl ModelProvider for BigSummaryProvider {
        async fn chat(&self, _req: ChatRequest) -> ModelResult<ChatResponse> {
            Ok(ChatResponse {
                id: "shrink_test".to_string(),
                model: "shrink-test".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("摘要".repeat(3000)), // 6000 字符 ≈ 3000 token
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    cache_fields_reported: true,
                    prompt_tokens: 30,
                    completion_tokens: 3000,
                    total_tokens: 3030,
                    ..Default::default()
                },
                capture: Default::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    let provider = BigSummaryProvider {
        config: ProviderConfig::openai("mock-key"),
    };

    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    // 极短历史段：3 条短消息（约 30 token）
    let messages = vec![
        ChatMessage::user("你好"),
        ChatMessage::assistant("你好！有什么可以帮你？"),
        ChatMessage::user("谢谢"),
    ];

    let (ok, _usage) = ctx
        .compact_with_llm(&messages, &provider, "shrink-test", "", None)
        .await
        .unwrap();

    assert!(
        !ok,
        "摘要（3000 字符）≥ 被替换段（~30 token），shrink validation 必须拒绝 LLM 摘要"
    );
    assert!(
        ctx.compacted_summary.is_none(),
        "拒绝 LLM 摘要后 compacted_summary 必须置 None，让调用方回退规则式压缩"
    );
}

/// P0.2：裁剪短路 LLM —— 4 层管线前 3 层把水位压到 60% 以下时跳过第 4 层 LLM 摘要。
#[test]
fn test_pipeline_short_circuits_llm_when_trim_reaches_target() {
    let mut ctx = ContextManager::new(TokenBudget::default(), 100_000);
    // 构造一个中等大小的历史：system + user + 3 条大工具结果（每条 ~5000 字符）
    // 第 1 层截断到 max_tool_result_chars 后，水位应 ≤ 60% × 100_000 = 60_000
    let big = "工具输出".repeat(2_500); // ~5000 字符 ≈ 1250 token
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("任务目标"),
        ChatMessage::assistant_with_tools(
            "调用工具",
            vec![sinocode_models::types::ToolCall {
                id: "call_1".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "run_command".to_string(),
                    arguments: r#"{"command":"ls"}"#.to_string(),
                },
            }],
        ),
        ChatMessage::tool_result("call_1", big.clone()),
        ChatMessage::assistant_with_tools(
            "调用工具 2",
            vec![sinocode_models::types::ToolCall {
                id: "call_2".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "run_command".to_string(),
                    arguments: r#"{"command":"pwd"}"#.to_string(),
                },
            }],
        ),
        ChatMessage::tool_result("call_2", big.clone()),
    ];

    let result = ctx.compact_pipeline(&mut messages);

    // 第 1 层（工具结果预算）+ 第 2 层（历史裁剪）+ 第 3 层（微压缩）已把水位
    // 压到 60% 目标以下，第 4 层 LLM 摘要应被短路，`llm_compacted` 必须为 false。
    assert!(
        !result.llm_compacted,
        "前 3 层裁剪已达标（≤60%），第 4 层 LLM 摘要应被短路，实际 tool_result_truncated={tool_result_truncated}, snip={snip_compacted}, microcompact={microcompact_saved}, llm={llm_compacted}",
        tool_result_truncated = result.tool_result_truncated,
        snip_compacted = result.snip_compacted,
        microcompact_saved = result.microcompact_saved,
        llm_compacted = result.llm_compacted
    );
}

// =========================================================================
// v1.0.394：压缩死循环治理回归测试
// =========================================================================

/// 确定性天花板：任何巨型消息组合都必须被压到天花板以下
#[test]
fn test_enforce_context_ceiling_reaches_target() {
    let ctx = ContextManager::new(TokenBudget::default(), 200_000);
    let big = "重".repeat(20_000);
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("完成修复登录 bug 的任务"),
        ChatMessage::assistant(big.clone()),
        ChatMessage::tool_result("call_1", big.clone()),
        ChatMessage::tool_result("call_2", big.clone()),
        ChatMessage::user("最后再确认一下"),
    ];
    assert!(ctx.estimate_tokens_for(&messages) > 3_000);

    let report = ContextManager::enforce_context_ceiling(&mut messages, 3_000);

    assert!(
        report.dropped_messages + report.truncated_messages > 0,
        "应当发生裁剪，report={:?}",
        report
    );
    assert!(
        ctx.estimate_tokens_for(&messages) <= 3_000,
        "裁剪后必须 ≤ 天花板，实际 {}",
        ctx.estimate_tokens_for(&messages)
    );
    // 任务目标与最后一条受保护消息保留
    assert!(messages
        .iter()
        .any(|m| m.content.as_text().contains("完成修复登录 bug")));
    assert!(messages
        .iter()
        .any(|m| m.content.as_text().contains("最后再确认一下")));
}

/// 回归（v1.0.700）：第 4 级「前 2 条用户消息（任务目标）不丢」的保护名额
/// 不得被引擎注入消息占用——注入的续行提醒/分支摘要不是任务目标，若占掉
/// 名额，真正的用户目标反而会被从最旧开始丢弃。
#[test]
fn test_enforce_context_ceiling_goal_protection_skips_injected() {
    let big = "重".repeat(20_000);
    let injected_reminder = format!(
        "=== 原始用户任务目标 ===\n旧目标\n<system-reminder>\n{}\n</system-reminder>",
        "提".repeat(20_000)
    );
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        // 无标记存量（导入/旧会话）：按前缀兜底识别，不占保护名额
        ChatMessage::user("[分支摘要]\n旧分支结论"),
        // 新数据标记：同样不占保护名额
        ChatMessage::user_injected(injected_reminder),
        ChatMessage::user("真实目标：修复导入投影标记"),
        ChatMessage::assistant(big.clone()),
        ChatMessage::tool_result("call_1", big.clone()),
        ChatMessage::tool_result("call_2", big),
        ChatMessage::user("最后再确认一下"),
    ];

    let ctx = ContextManager::new(TokenBudget::default(), 200_000);
    let _report = ContextManager::enforce_context_ceiling(&mut messages, 3_000);

    assert!(
        messages
            .iter()
            .any(|m| m.content.as_text().contains("真实目标：修复导入投影标记")),
        "真实任务目标不得因注入消息占用保护名额而被丢弃"
    );
    assert!(
        messages
            .iter()
            .any(|m| m.content.as_text().contains("最后再确认一下")),
        "最新用户消息必须保留"
    );
    assert!(
        ctx.estimate_tokens_for(&messages) <= 3_000,
        "裁剪后必须 ≤ 天花板"
    );
}

/// 确定性天花板：丢弃配对 assistant 后，孤立 tool 消息必须被降级
/// （不能留下会触发 API 400 的悬空 tool 消息）
#[test]
fn test_enforce_context_ceiling_orphan_tool_downgraded() {
    let _ctx = ContextManager::new(TokenBudget::default(), 200_000);
    let big = "据".repeat(20_000);
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("任务目标"),
        // 裁剪起点：一个无配对 assistant 的孤立 tool（模拟历史被剪后的现场）
        ChatMessage::tool_result("orphan_1", big.clone()),
        ChatMessage::assistant(big.clone()),
        ChatMessage::tool_result("call_9", big.clone()),
        ChatMessage::user("最后的问题"),
        ChatMessage::assistant("最后的回答"),
    ];

    let _report = ContextManager::enforce_context_ceiling(&mut messages, 2_000);

    // 全序列不允许任何 role=="tool" 残留在无配对 assistant 的位置
    // （本用例所有 assistant 均无 tool_calls，故不应有任何 tool 残留，
    // 否则会触发 API 400 "Message has tool role..."）。
    assert!(
        messages.iter().all(|m| m.role != "tool"),
        "仍存在未降级的孤立 tool 消息: {:?}",
        messages.iter().map(|m| &m.role).collect::<Vec<_>>()
    );
}

/// 阶段 3 重定义门禁：`enforce_context_ceiling` 内部改用按消息 token 表做增量
/// 记账，裁剪结果必须与「每级都全量重算」的旧实现完全一致，且表不漂移：
/// 裁剪结束后用权威公式 `estimate_tokens_for` 复核，数值必须与内部 total 一致。
/// 用例刻意覆盖全部 5 级：工具结果三级收缩、摘要块移除、非系统非用户消息
/// 1500 字符、按组 drain + 孤立 tool 降级、终极 300 字符兜底。
#[test]
fn test_enforce_context_ceiling_incremental_tokens_match_full_scan() {
    let ctx = ContextManager::new(TokenBudget::default(), 200_000);
    let big = "内".repeat(9_000);
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("任务目标一"),
        ChatMessage::user("任务目标二"),
        ChatMessage::assistant(format!("<summary-start>进度{}<summary-end>", big)),
        ChatMessage::assistant_with_tools(
            "调用工具",
            vec![sinocode_models::types::ToolCall {
                id: "t1".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "read_file".to_string(),
                    arguments: format!("{{\"path\":\"{}\"}}", "x".repeat(3_000)),
                },
            }],
        ),
        ChatMessage::tool_result("t1", big.clone()),
        ChatMessage::tool_result("orphan", big.clone()),
        ChatMessage::assistant(big.clone()),
        ChatMessage::user("最后的问题"),
        ChatMessage::assistant("最后的回答"),
    ];
    assert!(ctx.estimate_tokens_for(&messages) > 2_000);

    let report = ContextManager::enforce_context_ceiling(&mut messages, 2_000);

    assert!(
        report.dropped_messages + report.truncated_messages > 0,
        "应发生裁剪: {report:?}"
    );
    // 权威公式复核：内部增量 total 与全量扫描必须收敛到同一个达标结论。
    let fresh = ctx.estimate_tokens_for(&messages);
    assert!(
        fresh <= 2_000,
        "增量记账漂移：裁剪后全量估算 {fresh} 仍超天花板，report={report:?}"
    );
    // drain 之后不得留下悬空 tool 消息（配对安全，防 API 400）
    let mut preceded_by_calls = false;
    for m in &messages {
        match m.role.as_str() {
            "assistant" => preceded_by_calls = m.tool_calls.is_some(),
            "tool" => assert!(preceded_by_calls, "出现未配对的孤立 tool 消息"),
            _ => preceded_by_calls = false,
        }
    }
    assert!(messages
        .iter()
        .any(|m| m.content.as_text().contains("任务目标一")));
}

/// v1.0.662 回归：第 4 级丢弃时「最后 2 条始终保留」的守卫不得被
/// tool 组扩展击穿。旧实现组扩展无上限扫描：assistant(tool_calls) 位于
/// n-3 时整组 drain 到 messages.len()，把受保护的最新工具结果一起删掉。
/// 场景要点：user 目标消息不受第 1-3 级收缩，用巨型 user 消息撑爆总量
/// 迫使第 4 级启动（巨型 tool 结果会在第 1 级被收缩到 300 字符而提前达标）。
#[test]
fn test_enforce_context_ceiling_keeps_last_two_through_group_extension() {
    let huge_goal = "任".repeat(50_000);
    let big = "据".repeat(9_000);
    let mut messages = vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user(huge_goal),
        // 组头位于 n-3：组扩展旧实现会一路扫到末尾，连最后 2 条一起删
        ChatMessage::assistant_with_tools(
            "调用工具",
            vec![sinocode_models::types::ToolCall {
                id: "t1".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "read_file".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        ),
        ChatMessage::tool_result("t1", big.clone()),
        ChatMessage::tool_result("t2", big.clone()),
    ];

    let report = ContextManager::enforce_context_ceiling(&mut messages, 2_000);

    // 旧实现整组 drain 后只剩 system+user 共 2 条；修复后最后 2 条必须存活
    assert_eq!(messages.len(), 4, "最后 2 条不得被组扩展删除");
    assert!(report.dropped_messages > 0, "第 4 级应当发生丢弃");
    // 尾部两条是最新工具结果的降级占位（孤立 tool 降级保内容），片段仍在
    for m in &messages[2..] {
        assert!(
            m.content.as_text().contains("据"),
            "最新工具结果片段必须保留，实际：{}",
            m.content.as_text()
        );
    }
}

/// 摘要字符硬上限：超长摘要在换行边界截断并附加说明
#[test]
fn test_cap_summary_text_hard_limit() {
    let input = (0..400)
        .map(|i| format!("第 {:04} 行进展：{}\n", i, "细节描述内容".repeat(2)))
        .collect::<String>();
    assert!(input.chars().count() > COMPACTION_SUMMARY_MAX_CHARS);

    let out = ContextManager::cap_summary_text(input, COMPACTION_SUMMARY_MAX_CHARS);
    // 截断说明约 40 字符，允许略超 max_chars
    assert!(
        out.chars().count() <= COMPACTION_SUMMARY_MAX_CHARS + 60,
        "摘要超长: {} 字符",
        out.chars().count()
    );
    assert!(out.contains("摘要达字符上限"), "应附截断说明");
    // 短摘要原样返回
    let short = ContextManager::cap_summary_text("短摘要".to_string(), 6_000);
    assert_eq!(short, "短摘要");
}

/// 模型自产 summary 块剥离：闭合与未闭合两种形态
#[test]
fn test_strip_self_summary_blocks() {
    let closed = "正文先写点<summary-start>\n滚动总结正文\n<summary-end>结尾正文";
    let out = ContextManager::strip_self_summary_blocks(closed);
    assert!(!out.contains("滚动总结正文"), "块内容应剥离: {out}");
    assert!(out.contains("正文先写点"));
    assert!(out.contains("结尾正文"));

    let unclosed = "前文<summary-start>\n没有结束标签的滚动总结……";
    let out2 = ContextManager::strip_self_summary_blocks(unclosed);
    assert!(
        !out2.contains("滚动总结"),
        "无闭合标签时块后内容应全部丢弃: {out2}"
    );
    assert!(out2.contains("前文"));

    let none = "普通正文，没有摘要块";
    assert_eq!(ContextManager::strip_self_summary_blocks(none), none);
}

/// 常量护栏：达标线必须低于第 4 层再压缩触发线（阈值 80%），
/// 冷却增量必须为正且小于目标余量（60%-20% 间隔），否则结构上还会连压。
/// 编译期断言，任何常量回归在构建时即失败。
const _: () = {
    assert!(
        POST_COMPACTION_TARGET_RATIO < 80,
        "达标线必须低于 80% 再压缩线"
    );
    assert!(COMPACTION_INEFFECTIVE_RATIO >= POST_COMPACTION_TARGET_RATIO);
    assert!(COMPACTION_COOLDOWN_DELTA_RATIO > 0);
    assert!(
        POST_COMPACTION_TARGET_RATIO + COMPACTION_COOLDOWN_DELTA_RATIO < 100,
        "达标 60% + 冷却增量 20% 必须留出继续新增内容的空间"
    );
    assert!(COMPACTION_SUMMARY_MAX_CHARS >= 2_000);
    assert!(COMPACTION_SUMMARY_MAX_TOKENS >= 2_000);
};

// =====================================================================
// v1.0.402：工具结果压缩的幂等不动点（前缀缓存字节稳定性）回归测试
//
// 背景：compact_pipeline 每次构建 prompt 都会对【全部】历史 tool 消息重放
// 第 1/3 层压缩。任何非幂等变换都会让历史中部消息字节逐轮变化，击穿其后
// 全部历史的 provider 自动前缀缓存（实测日志每轮"微压缩 2 字符"）。
// =====================================================================

/// 构造一条不含结构化 skip marker 的长工具输出（避免触发 R32 跳过保护）。
fn plain_tool_msg(byte_len: usize) -> ChatMessage {
    let line = "plain command output line with stable wording abcdefghijklmnopqrstuvwxyz\n";
    let mut text = String::new();
    while text.len() < byte_len {
        text.push_str(line);
    }
    text.truncate(content_char_boundary(&text, byte_len));
    ChatMessage::tool_result("tc_test", &text)
}

/// 第 1 层预算截断：结果必须不超过预算，且重复执行字节冻结。
#[test]
fn budget_truncation_is_idempotent_fixed_point() {
    let budget = 80_000usize;
    let mut msg = plain_tool_msg(200_000);
    let first_saved =
        ContextManager::apply_tool_result_budget(std::slice::from_mut(&mut msg), budget);
    assert!(first_saved > 0, "首次应发生截断");
    assert!(
        msg.content.as_text().len() <= budget,
        "截断后总长度（含标记）不得超过预算，实际 {}",
        msg.content.as_text().len()
    );
    assert!(msg.content.as_text().contains("[工具输出已截断:"));
    let frozen = msg.content.as_text().to_string();
    for round in 0..5 {
        let saved =
            ContextManager::apply_tool_result_budget(std::slice::from_mut(&mut msg), budget);
        assert_eq!(saved, 0, "第 {round} 轮重复截断，压缩非幂等");
        assert_eq!(
            msg.content.as_text(),
            frozen,
            "第 {round} 轮历史消息字节发生变化，会击穿前缀缓存"
        );
    }
}

/// 旧版本（v1.0.401 及以前）产生的超预算截断消息也必须被识别并冻结。
#[test]
fn legacy_budget_marker_is_frozen() {
    // 旧格式：切点顶到预算 + 标记导致总长度 > 预算
    let old = format!(
        "{} tool output body\n\n[工具输出已截断: 原始 90000 字节, 显示 80000 字节]",
        "x".repeat(80_500)
    );
    assert!(old.len() > 80_000);
    let mut msg = ChatMessage::tool_result("tc_legacy", &old);
    let saved = ContextManager::apply_tool_result_budget(std::slice::from_mut(&mut msg), 80_000);
    assert_eq!(saved, 0, "旧截断消息必须原样冻结，不得二次重截");
    assert_eq!(msg.content.as_text(), old);
}

/// 第 3 层软裁剪（2KB-12KB）：重复执行字节冻结（旧实现标记数字每轮变）。
#[test]
fn soft_microcompaction_is_idempotent_fixed_point() {
    // 后两条工具消息模拟"最新输出"，保证目标不在最近 2 条保护窗口内。
    let mut msgs = vec![
        plain_tool_msg(6_000),
        plain_tool_msg(10),
        plain_tool_msg(10),
    ];
    let first_saved = ContextManager::microcompact_messages(&mut msgs);
    assert!(first_saved > 0);
    let text = msgs[0].content.as_text();
    assert!(text.contains(SOFT_TRIMMED_MARKER));
    assert!(text.len() < 6_000);
    let frozen = text.to_string();
    for round in 0..5 {
        let saved = ContextManager::microcompact_messages(&mut msgs);
        assert_eq!(saved, 0, "第 {round} 轮软裁剪重复改写，压缩非幂等");
        assert_eq!(
            msgs[0].content.as_text(),
            frozen,
            "第 {round} 轮软裁剪消息字节变化"
        );
    }
}

#[test]
fn microcompact_keeps_recent_results_and_exposes_retrieval_hint() {
    // 最近 2 条工具结果必须原样保留。
    let mut recent_only = vec![plain_tool_msg(6_000), plain_tool_msg(6_000)];
    assert_eq!(ContextManager::microcompact_messages(&mut recent_only), 0);
    assert_eq!(recent_only[1].content.as_text().len(), 6_000);

    // 较早的长输出被裁剪后，必须留下 read_tool_result 指引，且原文进 store。
    let mut msgs = vec![
        plain_tool_msg(6_000),
        plain_tool_msg(10),
        plain_tool_msg(10),
    ];
    msgs[0].tool_call_id = Some("call_retrievable".to_string());
    assert!(ContextManager::microcompact_messages(&mut msgs) > 0);
    let text = msgs[0].content.as_text();
    assert!(text.contains("read_tool_result"), "缺少取回指引: {text}");
    assert!(text.contains("call_retrievable"));
    let stored = sinocode_tools::tool_result_store::get_result("call_retrievable");
    assert!(stored.is_some(), "原文必须已存入工具结果缓存");
}

/// 回归：软裁剪/硬截断的省略量与保留量是以**字节**计的，标记措辞必须写「字节」。
/// 旧实现误写「字符」，中文（3 字节/字符）下会让 LLM 系统性高估实际保留量（~3 倍）。
/// 本测试用被测函数同款 boundary 计算期望值，锁定「措辞=字节 + 数值=被删字节数」。
#[test]
fn soft_hard_microcompact_markers_are_worded_bytes() {
    // 中文内容：3 字节/字符，使「字符数」与「字节数」明显不同（旧「字符」措辞误导源）
    let zh = "中".repeat(10_000); // 30_000 字节 > 12_000 → hard_truncate

    // 硬截断：期望值用与函数相同口径的字节 boundary 计算（不手算，保证自洽）
    let keep_head = MICROCOMPACT_HARD_MAX / 2; // 6_000（字节）
    let keep_tail = MICROCOMPACT_HARD_MAX / 4; // 3_000（字节）
    let head_bytes = content_char_boundary(&zh, keep_head);
    let tail_slice = tail_str_boundary(&zh, keep_tail);
    let expected_trunc = zh.len().saturating_sub(head_bytes + tail_slice.len());
    let hard = hard_truncate_tool_output(&zh, MICROCOMPACT_HARD_MAX);
    assert!(
        hard.contains(&format!("[中间 {} 字节因紧急压缩被截断]", expected_trunc)),
        "硬截断标记应为「字节」且数值=被删字节数({} 字节)，实际: {}",
        expected_trunc,
        hard
    );
    assert!(
        !hard.contains("字符因紧急压缩被截断"),
        "硬截断不得再出现「字符」措辞"
    );
    // 保留头 = head_bytes 字节；按旧「字符」口径 LLM 会把它当成 head_bytes 个字符
    // （中文下实际仅 head_bytes/3 个字符），故保留字符数必须 < 保留字节数，证明误导量级
    let kept_head_chars = head_bytes / 3;
    assert!(
        kept_head_chars < head_bytes,
        "中文下保留头字符数({})应远小于保留头字节数({})，旧「字符」措辞导致 LLM 高估 ~3 倍",
        kept_head_chars,
        head_bytes
    );

    // 软裁剪：10_000 字符 = 30_000 字节 → 落 [2_000, 12_000) 走 soft_trim
    let zh_soft = "中".repeat(5_000); // 15_000 字节
    let s_head = content_char_boundary(&zh_soft, MICROCOMPACT_SOFT_HEAD);
    let s_tail = tail_str_boundary(&zh_soft, MICROCOMPACT_SOFT_TAIL);
    let s_trunc = zh_soft.len().saturating_sub(s_head + s_tail.len());
    let soft = soft_trim_tool_output(&zh_soft);
    assert!(
        soft.contains(&format!(
            "[中间 {} 字节已省略，保留头尾各 {} 字节]",
            s_trunc, MICROCOMPACT_SOFT_HEAD
        )),
        "软裁剪标记应为「字节」且数值=被删字节数({} 字节)，实际: {}",
        s_trunc,
        soft
    );
    assert!(!soft.contains("字符已省略"), "软裁剪不得再出现「字符」措辞");
}

/// 回归：入口阈值 2KB < head+tail(3072)。2KB-3KB 的输出其全部内容都落在
/// head+tail 之内，没有可省略的中段，必须原样返回。
/// 旧实现头尾各取 1536 字节，对 2500 字节输入会得到 [0..1536] + [964..2500]，
/// 中段 [964..1536] 被拼出两次（破坏 JSON/代码结构），且 saturating_sub 把
/// truncated 压成 0，误报「中间 0 字节已省略」。
#[test]
fn soft_trim_does_not_duplicate_content_near_threshold() {
    // 用可定位的 ASCII 块，便于判断哪段字节被重复。
    let content = format!(
        "{}{}{}",
        "A".repeat(MICROCOMPACT_SOFT_HEAD),
        "M".repeat(400),
        "Z".repeat(564)
    );
    assert_eq!(content.len(), 2500);
    let soft = soft_trim_tool_output(&content);

    assert_eq!(soft, content, "无中段可省略时应原样返回，不得拼出重复内容");

    // 真正超过 head+tail 的输出仍应正常裁剪且省略量为正。
    let big = format!(
        "{}{}{}",
        "A".repeat(MICROCOMPACT_SOFT_HEAD),
        "M".repeat(200),
        "Z".repeat(MICROCOMPACT_SOFT_TAIL)
    );
    let big_soft = soft_trim_tool_output(&big);
    assert!(
        big_soft.contains("[中间 200 字节已省略"),
        "超阈值输出省略量应为 200，实际: {big_soft}"
    );
}

/// 第 3 层硬截断（>12KB）：输出下一轮不得落入 soft 区间被二次裁剪，
/// 且重复执行字节冻结（旧实现 ~9KB 会被再压成 ~3KB，信息持续流失）。
#[test]
fn hard_microcompaction_not_soft_recompressed_and_frozen() {
    let mut msgs = vec![
        plain_tool_msg(30_000),
        plain_tool_msg(10),
        plain_tool_msg(10),
    ];
    let first_saved = ContextManager::microcompact_messages(&mut msgs);
    assert!(first_saved > 0);
    let text = msgs[0].content.as_text();
    assert!(text.contains(HARD_TRIMMED_MARKER), "应保留硬截断标记");
    assert!(!text.contains(SOFT_TRIMMED_MARKER), "不得被二次软裁剪");
    // 硬截断保留 6000 头 + 3000 尾，输出应明显大于 soft 的 ~3.1KB
    assert!(text.len() > 8_000, "硬截断结果不应被 soft 二次压缩");
    let frozen = text.to_string();
    for round in 0..5 {
        let saved = ContextManager::microcompact_messages(&mut msgs);
        assert_eq!(saved, 0, "第 {round} 轮硬截断结果被重复改写");
        assert_eq!(msgs[0].content.as_text(), frozen);
    }
}

/// 模拟 compact_pipeline 的真实顺序（预算层 → 微压缩层）连续 5 轮构建：
/// 大输出首轮收敛，之后整条历史字节完全冻结。
#[test]
fn pipeline_layers_reach_stable_fixed_point_across_builds() {
    let budget = 80_000usize;
    // 后两条模拟"最新输出"，保证目标不在最近 2 条保护窗口内。
    let mut msgs = vec![
        plain_tool_msg(200_000),
        plain_tool_msg(10),
        plain_tool_msg(10),
    ];
    // 第 1 轮构建
    ContextManager::apply_tool_result_budget(&mut msgs, budget);
    ContextManager::microcompact_messages(&mut msgs);
    let frozen = msgs[0].content.as_text().to_string();
    assert!(frozen.contains(HARD_TRIMMED_MARKER));
    for round in 0..5 {
        let b = ContextManager::apply_tool_result_budget(&mut msgs, budget);
        let m = ContextManager::microcompact_messages(&mut msgs);
        assert_eq!((b, m), (0, 0), "第 {round} 轮仍发生压缩改写");
        assert_eq!(msgs[0].content.as_text(), frozen);
    }
}

// =========================================================================
// v1.0.505：压缩条目化 + 保留工具配对（对标 Pi CompactionEntry）
// =========================================================================

/// 固定返回结构化摘要的桩 provider
struct SummaryStubProvider;

#[async_trait::async_trait]
impl sinocode_models::provider::ModelProvider for SummaryStubProvider {
    async fn chat(
        &self,
        _request: sinocode_models::types::ChatRequest,
    ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
        Ok(sinocode_models::types::ChatResponse {
            capture: Default::default(),
            id: "mock".to_string(),
            model: "mock".to_string(),
            choices: vec![sinocode_models::types::Choice {
                index: 0,
                message: ChatMessage::assistant(
                    "## Goal\n保留工具配对\n\n## Progress\n已读取并修改 src/main.rs",
                ),
                finish_reason: "stop".to_string(),
            }],
            usage: sinocode_models::types::Usage::default(),
            thinking: None,
        })
    }

    fn provider_type(&self) -> sinocode_models::provider::ProviderType {
        sinocode_models::provider::ProviderType::OpenAI
    }

    fn config(&self) -> &sinocode_models::provider::ProviderConfig {
        static CONFIG: std::sync::OnceLock<sinocode_models::provider::ProviderConfig> =
            std::sync::OnceLock::new();
        CONFIG.get_or_init(|| sinocode_models::provider::ProviderConfig::openai("k"))
    }
}

fn paired_call(id: &str, name: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: r#"{"file_path":"src/main.rs"}"#.to_string(),
        },
    }
}

/// 两轮完整工具调用（c1 读、c2 改）的对话输入
fn pairing_messages() -> Vec<ChatMessage> {
    vec![
        ChatMessage::system("系统指令"),
        ChatMessage::user("任务：读取并修改 src/main.rs"),
        ChatMessage::assistant_with_tools("", vec![paired_call("c1", "read_file")]),
        ChatMessage::tool_result("c1", "文件内容"),
        ChatMessage::assistant("已读取 src/main.rs"),
        ChatMessage::user("继续修改"),
        ChatMessage::assistant_with_tools("", vec![paired_call("c2", "edit_file")]),
        ChatMessage::tool_result("c2", "已修改"),
    ]
}

fn find_tool_call_msg(messages: &[ChatMessage], call_id: &str) -> usize {
    messages
        .iter()
        .position(|m| {
            m.tool_calls
                .as_ref()
                .is_some_and(|calls| calls.iter().any(|tc| tc.id == call_id))
        })
        .unwrap_or_else(|| panic!("找不到 tool_call {call_id} 的 assistant 消息"))
}

/// LLM 压缩后，保留段必须仍保持 assistant(tool_calls) ↔ tool 的配对，
/// 而不是把所有 tool 结果降级为「[工具结果]」user 消息。
#[tokio::test]
async fn test_llm_compaction_preserves_tool_pairing() {
    let provider = std::sync::Arc::new(SummaryStubProvider);
    let messages = pairing_messages();
    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    ctx.set_task_goal("保留工具配对");

    let (ok, _usage) = ctx
        .compact_with_llm(&messages, provider.as_ref(), "test-model", "", None)
        .await
        .unwrap();
    assert!(ok, "LLM 摘要压缩应成功");

    let compacted = ctx.compacted_messages();
    assert_eq!(compacted[0].role, "system", "首条应为系统指令");
    assert!(
        compacted
            .iter()
            .any(|m| m.role == "system" && m.content.as_text().contains("[已压缩历史摘要]")),
        "应包含摘要信封"
    );

    for call_id in ["c1", "c2"] {
        let idx = find_tool_call_msg(&compacted, call_id);
        let next = compacted.get(idx + 1).expect("tool_call 后应紧跟工具结果");
        assert_eq!(next.role, "tool", "{call_id} 的结果必须保持 tool 角色");
        assert_eq!(next.tool_call_id.as_deref(), Some(call_id));
    }

    assert!(
        !compacted.iter().any(|m| {
            m.role == "user"
                && (m.content.as_text().starts_with("[工具结果]")
                    || m.content.as_text().starts_with("[孤立工具结果]")
                    || m.content.as_text().starts_with("[早期工具结果"))
        }),
        "配对完整的工具结果不得被降级为 user 占位"
    );
}

/// 回归（v1.0.700）：LLM 压缩收尾的 `<user-messages>` 原文摘录段不得复述
/// 引擎注入消息（压缩续行提醒自带上一轮完整摘要，逐字摘录会让摘要逐轮
/// 嵌套膨胀——v1.0.617 连压死循环的同型残留；无标记的导入存量按前缀兜底）。
#[tokio::test]
async fn test_llm_compaction_user_messages_section_skips_injected() {
    let provider = std::sync::Arc::new(SummaryStubProvider);
    let mut messages = pairing_messages();
    let reminder = format!(
        "=== 原始用户任务目标 ===\n旧目标\n<system-reminder>\n{}\n</system-reminder>",
        "巨".repeat(2_000)
    );
    messages.insert(2, ChatMessage::user_injected(reminder));
    messages.insert(
        3,
        ChatMessage::user("[分支摘要]\nUNMARKED_BRANCH_LEAK 另一分支的结论"),
    );
    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    ctx.set_task_goal("摘录段不泄漏注入");

    let (ok, _usage) = ctx
        .compact_with_llm(&messages, provider.as_ref(), "test-model", "", None)
        .await
        .unwrap();
    assert!(ok, "LLM 摘要压缩应成功");

    let envelope = ctx
        .compacted_messages()
        .iter()
        .find(|m| m.content.as_text().contains("[已压缩历史摘要]"))
        .expect("应包含摘要信封")
        .content
        .as_text();
    assert!(
        !envelope.contains("UNMARKED_BRANCH_LEAK"),
        "无标记分支摘要不得进入 <user-messages> 摘录段"
    );
    assert!(
        !envelope.contains(&"巨".repeat(100)),
        "注入的压缩续行提醒不得被逐字摘录: 长度 {}",
        envelope.chars().count()
    );
    assert!(
        envelope.contains("<user-messages>"),
        "真实用户消息的摘录段仍应存在"
    );
    assert!(
        envelope.contains("任务：读取并修改 src/main.rs"),
        "真实用户消息必须保留摘录"
    );
}

/// 压缩记录是一等持久化条目：摘要 + 保留段起点 + 压缩前后水位可随
/// ContextSnapshot 序列化，并能恢复到新的 ContextManager。
#[tokio::test]
async fn test_compaction_record_is_first_class() {
    let provider = std::sync::Arc::new(SummaryStubProvider);
    let messages = pairing_messages();
    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    ctx.set_task_goal("压缩记录落盘");

    let (ok, _usage) = ctx
        .compact_with_llm(&messages, provider.as_ref(), "test-model", "", None)
        .await
        .unwrap();
    assert!(ok);

    let records = ctx.compaction_records().to_vec();
    assert_eq!(records.len(), 1, "一次压缩应产出一条记录");
    let record = &records[0];
    assert_eq!(record.mode, "llm");
    assert!(record.summary.contains("## Goal"), "记录应携带摘要正文");
    assert_eq!(record.messages_before, messages.len());
    assert_eq!(
        record.messages_after,
        ctx.compacted_messages().len(),
        "记录的后水位应与 compacted_messages 一致"
    );
    assert!(record.tokens_before.unwrap_or(0) > 0);
    assert!(record.first_kept_index <= record.messages_before);
    assert!(record.timestamp_ms > 0);

    let snapshot = ContextSnapshot::from_manager(&ctx);
    let json = serde_json::to_string(&snapshot).unwrap();
    assert!(
        json.contains("\"compactions\""),
        "压缩记录必须进入快照 JSON"
    );

    let mut restored = ContextManager::new(TokenBudget::default(), 150_000);
    snapshot.apply_to(&mut restored);
    assert_eq!(restored.compaction_records().len(), 1);
    assert_eq!(restored.compaction_records()[0].summary, record.summary);
}

/// 保留段内没有对应 assistant(tool_calls) 的工具结果必须降级为 user 占位，
/// 不能作为非法 tool 消息进入下一次请求；合法配对不受影响。
#[tokio::test]
async fn test_orphan_tool_in_tail_downgraded_to_user() {
    let provider = std::sync::Arc::new(SummaryStubProvider);
    let mut messages = pairing_messages();
    messages.push(ChatMessage::tool_result("c9", "无主工具结果"));
    let mut ctx = ContextManager::new(TokenBudget::default(), 150_000);
    ctx.set_task_goal("孤立工具结果降级");

    let (ok, _usage) = ctx
        .compact_with_llm(&messages, provider.as_ref(), "test-model", "", None)
        .await
        .unwrap();
    assert!(ok);

    let compacted = ctx.compacted_messages();
    assert!(
        !compacted
            .iter()
            .any(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("c9")),
        "孤立工具结果不得以 tool 角色保留"
    );
    assert!(
        compacted
            .iter()
            .any(|m| m.role == "user" && m.content.as_text().starts_with("[孤立工具结果] ")),
        "孤立工具结果应降级为带标记的 user 消息"
    );

    // 合法配对仍完好
    let idx = find_tool_call_msg(&compacted, "c2");
    assert_eq!(compacted[idx + 1].role, "tool");
    assert_eq!(compacted[idx + 1].tool_call_id.as_deref(), Some("c2"));
}

#[test]
fn test_normalize_compact_tail_pairing_keeps_complete_pairs() {
    let mut msgs = vec![
        ChatMessage::assistant_with_tools(
            "",
            vec![
                paired_call("c1", "read_file"),
                paired_call("c2", "edit_file"),
            ],
        ),
        ChatMessage::tool_result("c1", "a"),
        ChatMessage::tool_result("c2", "b"),
    ];
    ContextManager::normalize_compact_tail_pairing(&mut msgs);
    assert!(
        msgs[0].tool_calls.as_ref().is_some_and(|c| c.len() == 2),
        "并行工具调用配对完整时应原样保留"
    );
    assert_eq!(msgs[1].role, "tool");
    assert_eq!(msgs[1].tool_call_id.as_deref(), Some("c1"));
    assert_eq!(msgs[2].role, "tool");
    assert_eq!(msgs[2].tool_call_id.as_deref(), Some("c2"));
}

#[test]
fn test_normalize_compact_tail_pairing_downgrades_partial_calls() {
    let mut msgs = vec![
        ChatMessage::assistant_with_tools(
            "",
            vec![
                paired_call("c1", "read_file"),
                paired_call("c2", "edit_file"),
            ],
        ),
        // c2 的结果在裁剪中丢失
        ChatMessage::tool_result("c1", "a"),
    ];
    ContextManager::normalize_compact_tail_pairing(&mut msgs);
    assert!(msgs[0].tool_calls.is_none(), "配对不完整应清空 tool_calls");
    assert_eq!(msgs[1].role, "user");
    assert!(msgs[1]
        .content
        .as_text()
        .starts_with("[早期工具结果（配对消息已裁剪，仅保留片段）] "));
    assert!(msgs[1].tool_call_id.is_none());
}

#[test]
fn test_normalize_compact_tail_pairing_downgrades_unclaimed_tool_result() {
    let mut msgs = vec![
        ChatMessage::assistant_with_tools("", vec![paired_call("c1", "read_file")]),
        ChatMessage::tool_result("c1", "a"),
        // c9 不属于上面任何一次 tool_call
        ChatMessage::tool_result("c9", "unclaimed"),
    ];
    ContextManager::normalize_compact_tail_pairing(&mut msgs);
    assert!(msgs[0].tool_calls.is_some(), "合法配对应保留");
    assert_eq!(msgs[1].role, "tool");
    assert_eq!(msgs[2].role, "user");
    assert!(msgs[2].content.as_text().starts_with("[孤立工具结果] "));
    assert!(msgs[2].tool_call_id.is_none());
}

/// 补盲区门禁：`post_compaction_ceiling_tokens`（TUI 规则压缩后 / Server 循环内
/// 使用的整段兜底天花板）必须与 `finalize_llm_compaction` 的 recent_ceiling 同口径
/// ——阈值 × 60%，下限 2000——且在常规窗口下低于阈值，才能真正终止「压完仍超
/// → 再压」循环。
#[test]
fn post_compaction_ceiling_matches_finalize_formula() {
    use crate::context::{compaction_threshold_tokens, post_compaction_ceiling_tokens};
    for window in [4_000usize, 8_000, 32_000, 128_000, 200_000] {
        let threshold = compaction_threshold_tokens(window);
        let ceiling = post_compaction_ceiling_tokens(window);
        assert_eq!(
            ceiling,
            (threshold * 60 / 100).max(2_000),
            "口径漂移: window={window}"
        );
        assert!(ceiling >= 2_000, "收敛下限: window={window}");
        if threshold >= 2_000 {
            assert!(
                ceiling < threshold,
                "天花板必须低于阈值: window={window} threshold={threshold} ceiling={ceiling}"
            );
        }
    }
}

// =======================================================================
// v1.0.603（2026-11-27 GUI 会话空转）回归：摘要钉住与「最近进展」选取
// =======================================================================

/// 回归：头部只允许保留**一条**折叠摘要，更早的必须被吸收，否则摘要条数
/// 只增不减、且最早那条的「最近进展」永远是旧待办。
///
/// 会话实证：reset 918/1252/1481 里最前部那条摘要长度均为 1416、sha 完全相同，
/// 其 `[最近进展]` 是 40 分钟前早已完成的一句 "I'll fix it by wrapping a
/// compact send handler"。模型每轮读它 → 继续 `git status` 复核（17:17–17:43
/// 共 73 次）。
/// 回归（v1.0.603）：多条摘要并存时，**最新一条必须紧跟锚定摘要之后**，且每条
/// 都自述为「历史区间」，让模型不会把旧区间的 `[本区间末尾进展]` 当成当前状态。
///
/// 会话实证：reset 1481 里 3 条摘要全部自称「保留关键结论与最近进展」，最早那条
/// 的进展是 40 分钟前早已完成的一句 "I'll fix it by wrapping a compact send
/// handler"，模型据此在 17:17–17:43 做了 73 次 git status 复核。
///
/// 注：保留 2 条（锚定旧摘要 + 本轮新摘要）是**既有刻意设计**
/// （`test_layer2_collapse_pins_existing_head_summary_across_growth` 要求旧摘要字节
/// 不变、新摘要追加），用于保护前缀缓存；这里不改该契约，只锁死语义标注。
#[test]
fn test_collapsed_summaries_are_self_described_as_historical() {
    fn rounds(start: usize, n: usize) -> Vec<ChatMessage> {
        let mut msgs = Vec::new();
        for i in start..start + n {
            msgs.push(ChatMessage::assistant(format!(
                "第{}轮结论：已完成第{}项，证据见 file.rs:{}",
                i, i, i
            )));
            msgs.push(ChatMessage::tool_result(
                format!("call_p{}", i),
                format!("输出{}：{}", i, "数据".repeat(40)),
            ));
        }
        msgs
    }

    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    msgs.extend(rounds(0, 14));
    assert!(ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1));

    for cycle in 0..3 {
        msgs.extend(rounds(14 + cycle * 10, 10));
        assert!(ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1));
    }

    let summaries: Vec<String> = msgs
        .iter()
        .map(|m| m.content.as_text().to_string())
        .filter(|t| t.starts_with(COLLAPSED_SUMMARY_MARKER))
        .collect();
    assert!(
        !summaries.is_empty(),
        "折叠后必须存在摘要，实际={}",
        summaries.len()
    );
    // 摘要条数随折叠次数线性增加是**既有设计**（每轮追加一条、旧摘要字节不变），
    // 用前缀缓存换"信息不丢"。本测试不改变该契约，只锁死语义标注（见下）。
    for s in &summaries {
        assert!(
            s.contains("已折叠的历史区间"),
            "每条摘要都必须自述为历史区间，否则旧区间的进展会被当成现状: {}",
            s.chars().take(80).collect::<String>()
        );
        assert!(
            s.contains("本区间末尾进展") || s.contains("折叠点之后的进展"),
            "摘要必须显式给出区间末尾进展或说明无新进展（不得沉默）: {}",
            s.chars().take(80).collect::<String>()
        );
    }
    // 最新摘要必须位于摘要区段的最末（紧跟锚定摘要），而不是被挤到历史中段。
    let summary_positions: Vec<usize> = msgs
        .iter()
        .enumerate()
        .filter(|(_, m)| m.content.as_text().starts_with(COLLAPSED_SUMMARY_MARKER))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        summary_positions.first().copied(),
        Some(1),
        "摘要区段必须从第 1 条（system 之后）开始，实际={summary_positions:?}"
    );
}

/// 回归：「最近进展」必须取**实质结论**，不能取「我继续复核…」这类开场白。
///
/// 会话实证：210 条有正文的 assistant 消息里 114 条是 ≤120 字铺垫句，而 reset
/// 1481 第 3 条摘要的 `[最近进展]` 恰好是「我复核实际 git 状态，并检查本次会话
/// 所写代码是否有遗留问题。」——一句待办。模型据此继续复核并自我续写。
#[test]
fn test_collapse_recent_progress_skips_lead_in_sentences() {
    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    // 实质结论（含 file:line 与结论词）
    msgs.push(ChatMessage::assistant(
        "已确认 sendEnterMode 真正接管了按键：ChatPanel.tsx:2784 的 Enter 分支改为读取配置。",
    ));
    msgs.push(ChatMessage::tool_result("call_a1", "ok"));
    // 大量中段填充
    for i in 0..12 {
        msgs.push(ChatMessage::assistant(format!(
            "中间分析 {}：{}",
            i,
            "细节".repeat(60)
        )));
        msgs.push(ChatMessage::tool_result(
            format!("call_m{}", i),
            format!("结果{}：{}", i, "数据".repeat(40)),
        ));
    }
    // 结尾是纯开场白（待办句），不得被选为「最近进展」
    msgs.push(ChatMessage::assistant(
        "我继续复核当前 git 状态，然后逐个检查本会话写的代码。",
    ));
    msgs.push(ChatMessage::tool_result("call_z", "ok"));

    assert!(ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1));
    let summary = msgs
        .iter()
        .find(|m| m.content.as_text().starts_with(COLLAPSED_SUMMARY_MARKER))
        .map(|m| m.content.as_text().to_string())
        .expect("应产生折叠摘要");

    // `pushed_cap` 的输出格式是「标签:」换行「正文」，因此正文在标签后的下一行。
    // 两种可接受结果（都不得是"沉默"或"待办句"）：
    // ① 有实质进展 → 「[最近进展] 实质结论」；
    // ② 折叠点之后只有开场白/探查 → 明确写出「[折叠点之后的进展] 无新结论」。
    let has_progress = summary.contains("[本区间末尾进展]:");
    let has_explicit_gap = summary.contains("[折叠点之后的进展]:");
    assert!(
        has_progress || has_explicit_gap,
        "摘要必须显式给出进展或说明无新进展，不能沉默（否则模型会把旧方案当最新状态）: {summary}"
    );
    if has_progress {
        let prog = summary
            .split("[本区间末尾进展]:\n")
            .nth(1)
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .trim();
        assert!(
            !prog.contains("我继续复核当前 git 状态"),
            "开场白待办句不得成为最近进展，实际={prog:?}"
        );
    }
    // 无论哪种分支，摘要都不得把开场白当成进展原样写入。
    assert!(
        !summary.contains("[本区间末尾进展]:\n我继续复核当前 git 状态"),
        "开场白不得作为最近进展写入摘要: {summary}"
    );
}

/// 回归：`is_substantive_progress` 的判定口径（防止后续调参把铺垫句当结论）。
#[test]
fn test_is_substantive_progress_classification() {
    // 短铺垫句 → 非实质
    assert!(!ContextManager::is_substantive_progress(
        "我继续复核当前 git 状态，然后逐个检查本会话写的代码。"
    ));
    assert!(!ContextManager::is_substantive_progress(
        "I need to check how Enter is handled in the textarea."
    ));
    // 含结论词 → 实质
    assert!(ContextManager::is_substantive_progress(
        "根因已确认：闭包陈旧导致删除失效。"
    ));
    // 含可核验证据（file:line）→ 实质
    assert!(ContextManager::is_substantive_progress(
        "见 `ChatPanel.tsx:2784`"
    ));
    assert!(ContextManager::is_substantive_progress(
        "ChatPanel.tsx:4713 处类型不匹配"
    ));
    // 长正文 → 实质
    assert!(ContextManager::is_substantive_progress(&"细节".repeat(120)));

    // v1.0.603 收紧口径：**单靠反引号不算实质**。会话实证：草稿版「含反引号即
    // 实质」会把 125/210 条判为实质，其中 35 条正是「继续推进。先修复
    // `persistNow` 前向引用问题。」这类铺垫句（反引号只提到符号名，不是结论）。
    assert!(!ContextManager::is_substantive_progress(
        "继续推进。先修复 `persistNow` 前向引用问题。"
    ));
    assert!(!ContextManager::is_substantive_progress(
        "继续实施。现在创建统一分发器 `useHotkeys.ts`。"
    ));
    // 但 `file:line`（路径样式 + 行号）仍算实质
    assert!(ContextManager::is_substantive_progress(
        "改在 src/components/ChatPanel.tsx:2279 这一行"
    ));
    // 非路径样式的冒号不算（时间、键值），避免把 `12:30` 当行号引用
    assert!(!ContextManager::is_substantive_progress(
        "大约 12:30 再复核一次"
    ));
    // reset 1481 的真实待办句必须被排除（本会话空转的直接诱因）
    assert!(!ContextManager::is_substantive_progress(
        "我复核实际 git 状态，并检查本次会话所写代码是否有遗留问题。"
    ));
}

// =========================================================================
// v1.0.642（2026-12-09 会话复读检查点）回归：过期元评论不得进摘要
// =========================================================================

/// 「检查点记忆已过期」是**记忆状态元评论**，不是进展结论：它含
/// confirmed / verified，旧口径会把它当实质进展选进 `[本区间末尾进展]`。
#[test]
fn test_stale_memory_claim_detection() {
    assert!(ContextManager::is_stale_memory_claim(
        "The checkpoint memory is stale — tool outputs (git diff) confirm all three fixes."
    ));
    assert!(ContextManager::is_stale_memory_claim(
        "The injected checkpoint and git snapshot are stale. Verification passed."
    ));
    assert!(ContextManager::is_stale_memory_claim(
        "检查点记忆已过期，工具输出才是当前状态。"
    ));
    assert!(ContextManager::is_stale_memory_claim(
        "注入的检查点已陈旧，不要再据此复核。"
    ));
    // 正常结论句（即便谈论检查点/陈旧闭包）不得误伤。
    assert!(!ContextManager::is_stale_memory_claim(
        "根因已确认：闭包陈旧导致删除失效，修复见 ChatPanel.tsx:2784。"
    ));
    assert!(!ContextManager::is_stale_memory_claim(
        "已修复检查点注入重复投递的问题（step_prompt.rs:577）。"
    ));
}

/// 回归：折叠摘要的 `[本区间末尾进展]` 与「历史发现清单」都不能把
/// "The checkpoint memory is stale — …" 这类元评论原样带入下一次压缩。
///
/// 会话实证（13:26:17 reset）：这句话被当作区间末尾进展写进摘要，而锚定摘要
/// 字节不变、长期存活——即使检查点文件早已消失，模型仍会读到「记忆过期」框架。
#[test]
fn test_stale_checkpoint_commentary_not_replanted_by_collapse_summary() {
    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    msgs.push(ChatMessage::user("继续完成"));
    for i in 0..14 {
        msgs.push(ChatMessage::assistant(format!(
            "第{i}轮结论：已完成第{i}项，证据见 src/file.rs:{i}"
        )));
        msgs.push(ChatMessage::tool_result(
            format!("callp{i}"),
            "输出".repeat(80),
        ));
    }
    // 末尾实质消息 = 元评论（长度 >200 且含结论词，旧实现必然选中）。
    msgs.push(ChatMessage::assistant(
        "The checkpoint memory is stale — earlier tool outputs (git diff) confirmed \
         all three fixes and the audit doc are done. Verification passed: fmt ✓, \
         cargo check ✓, core acceptance 4/4 ✓, GUI 71 files/732 tests ✓, MCP protocol 4/4 ✓. \
         Let me poll clippy.",
    ));
    // 之后只放非实质铺垫句，确保折叠点后的原文里没有更“新”的结论可回落。
    for i in 0..6 {
        msgs.push(ChatMessage::assistant("我继续复核当前状态。"));
        msgs.push(ChatMessage::tool_result(
            format!("callt{i}"),
            "数据".repeat(40),
        ));
    }

    assert!(ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1));

    let summary = msgs
        .iter()
        .map(|m| m.content.as_text().to_string())
        .find(|t| t.starts_with(COLLAPSED_SUMMARY_MARKER))
        .expect("折叠后必须存在摘要");
    assert!(
        !summary
            .to_lowercase()
            .contains("checkpoint memory is stale"),
        "过期元评论不得作为区间末尾进展进入摘要: {summary}"
    );
    assert!(
        !summary.to_lowercase().contains("stale"),
        "任何 stale 框架都不应被摘要续命: {summary}"
    );
    assert!(
        summary.contains("本区间末尾进展") || summary.contains("折叠点之后的进展"),
        "摘要仍必须显式给出区间进展或说明无新进展: {summary}"
    );
}

// =========================================================================
// v1.0.62x：压缩摘要跨轮存活（信封识别 / 正文提炼 / builder 重注入）
// =========================================================================

/// 信封识别必须覆盖当前标记与两种历史遗留标记，且不能误伤普通 system 文本。
#[test]
fn test_compaction_summary_envelope_detection() {
    assert!(ContextManager::is_compaction_summary_envelope(
        "[已压缩历史摘要]\nGoal: 修复压缩"
    ));
    assert!(ContextManager::is_compaction_summary_envelope(
        "[会话摘要] 旧版残留"
    ));
    assert!(ContextManager::is_compaction_summary_envelope(
        "[压缩的对话摘要] 更早版本"
    ));
    assert!(!ContextManager::is_compaction_summary_envelope(
        "You are a helpful assistant."
    ));
    assert!(!ContextManager::is_compaction_summary_envelope(""));
}

/// 从信封文本提炼摘要正文：去掉标记行与尾部恢复指令，保留正文。
#[test]
fn test_extract_summary_body_strips_envelope_and_directive() {
    let text = ContextManager::summary_envelope_content(
        "Goal: 定位压缩死循环\nDone: 加了 shrink validation",
        false,
    );
    let body = ContextManager::extract_summary_body(&text).expect("信封必须能提炼正文");
    assert!(body.contains("定位压缩死循环"));
    assert!(body.contains("shrink validation"));
    // 恢复指令与标记不能混进正文
    assert!(!body.contains("[已压缩历史摘要]"));
    assert!(!body.contains("以上为已压缩的历史对话精要"));

    // 非信封文本返回 None，避免误把系统提示当摘要
    assert!(ContextManager::extract_summary_body("普通系统提示").is_none());
}

/// 恢复快照后摘要必须回到 builder：`step_build_prompt` 每轮会 drain 开头 system，
/// 只有 builder 里有条目才能在下一轮构建时重新注入。
#[test]
fn test_apply_to_reinjects_summary_envelope_into_builder() {
    let budget = TokenBudget::default();
    let mut ctx = ContextManager::new(budget, 150_000);
    assert!(!ctx.has_summary_envelope());

    let snapshot = ContextSnapshot {
        compacted_summary: Some("Goal: 把压缩摘要跨轮保留住".to_string()),
        compaction_count: 2,
        ..Default::default()
    };
    snapshot.apply_to(&mut ctx);

    assert!(
        ctx.has_summary_envelope(),
        "apply_to 必须把摘要写回 builder，否则下一轮 prompt 里没有摘要"
    );
    let envelope = ctx
        .builder()
        .messages
        .iter()
        .find(|m| ContextManager::is_compaction_summary_envelope(&m.content))
        .expect("摘要信封必须存在");
    assert!(envelope.content.contains("把压缩摘要跨轮保留住"));
    assert_eq!(ctx.compaction_count(), 2, "压缩次数应一并恢复");
}

/// 重注入幂等：重复调用不得产生第二条摘要信封（否则摘要会被 echo 成多条）。
#[test]
fn test_reinject_summary_envelope_is_idempotent() {
    let budget = TokenBudget::default();
    let mut ctx = ContextManager::new(budget, 150_000);
    ctx.compacted_summary = Some("Goal: 幂等性".to_string());
    ctx.reinject_summary_envelope();
    ctx.reinject_summary_envelope();
    ctx.reinject_summary_envelope();

    let count = ctx
        .builder()
        .messages
        .iter()
        .filter(|m| ContextManager::is_compaction_summary_envelope(&m.content))
        .count();
    assert_eq!(count, 1, "重复重注入只能保留一条摘要信封");

    // 摘要内容更新时应原地替换，而不是追加
    ctx.compacted_summary = Some("Goal: 更新后的摘要".to_string());
    ctx.reinject_summary_envelope();
    let envelopes: Vec<_> = ctx
        .builder()
        .messages
        .iter()
        .filter(|m| ContextManager::is_compaction_summary_envelope(&m.content))
        .collect();
    assert_eq!(envelopes.len(), 1, "更新摘要不得追加第二条信封");
    assert!(envelopes[0].content.contains("更新后的摘要"));
}

/// 同会话续轮：只重置任务级闸门，摘要本体与 builder 条目必须保留。
/// 否则前端每轮新建引擎灌回快照后，压缩语义只活一轮。
#[test]
fn test_reset_task_gates_keeps_summary_but_clear_removes_it() {
    let mut ctx = ContextManager::new(TokenBudget::default(), 100_000);
    ctx.compacted_summary = Some("Goal: 长任务跨轮保留摘要".to_string());
    ctx.reinject_summary_envelope();
    ctx.record_compaction_outcome(80_000, 100_000); // 触发无效熔断 + 记录水位
    assert!(!ctx.llm_compaction_allowed(100_000, 100_000));

    // 续轮：闸门归零可再次压缩，摘要与 builder 条目原样保留
    ctx.reset_task_compaction_gates();
    assert!(ctx.llm_compaction_allowed(100_000, 100_000), "闸门应被重置");
    assert_eq!(
        ctx.compacted_summary(),
        Some("Goal: 长任务跨轮保留摘要"),
        "续轮不得丢掉摘要本体"
    );
    assert!(
        ctx.has_summary_envelope(),
        "续轮不得丢掉 builder 里的摘要条目"
    );

    // 新任务：全量清空，builder 里的摘要条目也必须一并移除
    ctx.clear_compaction_state();
    assert!(ctx.compacted_summary().is_none());
    assert!(
        !ctx.has_summary_envelope(),
        "清空字段后 builder 不得残留孤儿摘要（否则下一轮 prompt 仍会携带）"
    );
}

/// 正文里出现"（以上为"之类字样时不得被当成分隔符提前截断。
#[test]
fn test_extract_summary_body_does_not_truncate_on_decoy_phrase() {
    // 模拟摘要正文里引用了一句以「（以上为」开头的内容
    let text = ContextManager::summary_envelope_content(
        "Goal: 复核\n注意（以上为旧结论，不一定还成立）继续核对\nDone: 已核对",
        false,
    );
    let body = ContextManager::extract_summary_body(&text).expect("必须提炼出正文");
    assert!(
        body.contains("继续核对"),
        "正文中的「（以上为」不得被当成恢复指令分隔符: {body}"
    );
    assert!(
        body.contains("已核对"),
        "恢复指令之前的内容必须完整保留: {body}"
    );
    assert!(!body.contains("以上为已压缩的历史对话精要"));
}

/// 策略表阈值不得「粘滞」：命中后改写 builder，切到未命中策略的模型必须回退
/// 到配置的全局值，而不是停留在上一个策略的比例阈值。
#[test]
fn test_builder_threshold_override_can_be_reset_to_global() {
    let mut ctx = ContextManager::new(TokenBudget::default(), 100_000);
    assert_eq!(ctx.builder().compaction_threshold(), 100_000);

    // 命中策略：小窗口模型 32K → 0.7 折算（这里直接注入绝对阈值模拟折算结果）
    ctx.builder_mut().set_compaction_threshold(70_000);
    assert_eq!(ctx.builder().compaction_threshold(), 70_000);

    // 切回全局：宿主用 config.compaction_threshold 重写回来（不是读 builder）
    ctx.builder_mut().set_compaction_threshold(100_000);
    assert_eq!(
        ctx.builder().compaction_threshold(),
        100_000,
        "阈值必须能回退到全局值，不能粘在策略值上"
    );
}

/// 回归：折叠区间里助手正文全为空、只有工具调用时，摘要必须记账已落盘改动。
///
/// 会话实证（2026-12-21，session_202612210938279400000）：整轮 71 步全是
/// 「思考 + 工具调用」，70 条助手消息正文为空（content=null）；10:09–10:14 的
/// 12 次 edit_file 在折叠后一条不剩，摘要只落下「折叠点之后主要是工具调用与
/// 只读探查，没有产生新的实质结论」——模型据此重建状态、重复推导十余分钟。
/// 修法对标 DSH `compaction-basic/src/recent-messages.ts`：工具调用按文本记账，
/// 不依赖助手正文。
#[test]
fn test_collapse_records_applied_edits_without_assistant_text() {
    fn tool_call(id: &str, name: &str, args: &str) -> sinocode_models::types::ToolCall {
        sinocode_models::types::ToolCall {
            id: id.to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: name.to_string(),
                arguments: args.to_string(),
            },
        }
    }

    let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("系统指令")];
    msgs.push(ChatMessage::user(
        "把插话气泡钉在插入位置，不要固定停在最后",
    ));
    // 12 次 edit_file：助手正文为空，只有 tool_calls 与成功结果。
    for i in 0..12 {
        msgs.push(ChatMessage::assistant_with_tools(
            "",
            vec![tool_call(
                &format!("call_e{i}"),
                "edit_file",
                r#"{"file_path":"crates/sinocode-cli/src/tui.rs","old_str":"a","new_str":"b"}"#,
            )],
        ));
        msgs.push(ChatMessage::tool_result(
            format!("call_e{i}"),
            "替换: 1 处（行 240）",
        ));
    }
    // 只读填充：同样没有助手正文，确保「最近进展」只能回落到工具事实。
    for i in 0..10 {
        msgs.push(ChatMessage::assistant_with_tools(
            "",
            vec![tool_call(
                &format!("call_r{i}"),
                "read_file",
                r#"{"file_path":"crates/sinocode-cli/src/tui/chat_doc.rs"}"#,
            )],
        ));
        msgs.push(ChatMessage::tool_result(
            format!("call_r{i}"),
            "读到 120 行",
        ));
    }

    assert!(
        ContextManager::snip_compact_if_needed(&mut msgs, 20, 4, 1),
        "前置：消息数应超过 max_messages 触发折叠"
    );
    let summary = msgs
        .iter()
        .find(|m| m.content.as_text().starts_with(COLLAPSED_SUMMARY_MARKER))
        .map(|m| m.content.as_text().to_string())
        .expect("应产生折叠摘要");

    assert!(
        summary.contains("[本区间已落盘改动]"),
        "正文为空时也必须从 tool_calls 记账已落盘改动: {summary}"
    );
    assert!(
        summary.contains("- edit_file: crates/sinocode-cli/src/tui.rs"),
        "改动清单必须含写工具与路径: {summary}"
    );
    assert_eq!(
        summary
            .matches("edit_file: crates/sinocode-cli/src/tui.rs")
            .count(),
        1,
        "同一文件的多次编辑必须去重（计数会随折叠区间增长击穿前缀缓存）: {summary}"
    );
    assert!(
        !summary.contains("没有产生新的实质结论"),
        "确有 12 次写操作时不得断言「没有实质结论」: {summary}"
    );
    assert!(
        summary.contains("[本区间末尾进展]") && summary.contains("已经落盘"),
        "无正文但有写操作时，进展标签必须指向已落盘改动: {summary}"
    );
}
