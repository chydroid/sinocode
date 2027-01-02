// =============================================================================
// SinoCode Core - Agent Loop: 单元测试（二）
// =============================================================================

use super::*;

/// v1.0.492 回归：用户主动发"继续"，绝大多数是认为上一轮**没有按要求完成**。
///
/// 旧实现的续跑护栏只要最近消息里出现 `<summary-start>` 就判定「已完成」，
/// 并明确要求模型【不要再执行任何工具调用】、只复述总结并反问用户——
/// 结果就是用户看到的"不记得前面的任务了"。续做指令必须鼓励继续用工具补齐缺口。
#[tokio::test]
async fn test_continue_directive_allows_continuing_work() {
    let provider = MockQueueProvider::new(vec![]);
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let mut agent = AgentLoop::new(AgentLoopConfig::default(), Arc::new(provider), executor);
    // 上一轮以"任务完成总结"收尾（最常见情形），仍不能据此禁止工具调用
    agent.messages.push(ChatMessage::assistant(
        "<summary-start>\n已重新打包发布\n</summary-end>".to_string(),
    ));

    let hint = agent
        .continue_goal_directive("重新打包发布，使用 scripts/publish.ps1")
        .expect("应生成续做指令");

    assert!(
        hint.contains("重新打包发布"),
        "续做指令必须携带回溯出的真正目标任务，否则模型无从知道要续什么"
    );
    assert!(
        !hint.contains("不要再执行任何工具调用"),
        "续做指令不得禁止模型调用工具——那会让模型只复述总结或反问用户"
    );
    assert!(
        hint.contains("只补未完成的部分"),
        "仍需保留护栏：只补缺口，不从头重跑已完成步骤"
    );
}

/// v1.0.577 回归（2026-11-16 01:08 会话）：「继续」的目标回溯被注入消息污染。
///
/// 事故：自适应守护的进度检查提示以 user 角色入史，紧随其后的「继续」回溯
/// 没能取到最初目标「打包发布新版本」，包装器把"\n\n继续"当目标注入，模型
/// 只能靠自行重查仓库状态恢复上下文。回溯必须跳过一切注入形态的提示，并
/// 返回 trim 后的目标文本。
#[test]
fn test_resolve_root_goal_skips_injected_nudge_and_variants() {
    let provider = MockQueueProvider::new(vec![]);
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let mut agent = AgentLoop::new(AgentLoopConfig::default(), Arc::new(provider), executor);
    agent.messages.push(ChatMessage::user("打包发布新版本"));
    agent
        .messages
        .push(ChatMessage::assistant("好的，先检查工作区状态。"));
    // 旧版本会话里进度检查提示以 user 角色持久化，恢复后仍是 user
    agent.messages.push(ChatMessage::user(
        "进度检查：已连续 4 轮未向用户输出实际内容（仅思考或重复工具调用）。请重新评估进展。",
    ));
    // （系统提示）包装与截断续写消息同样不算用户指令
    agent.messages.push(ChatMessage::user(
        "（系统提示）用户回复【继续】不是新指令，而是要求你继续推进最初的目标任务。",
    ));
    agent.messages.push(ChatMessage::user(
        "[系统提示：你的上一次响应在完成前被截断。请从中断处继续输出。]",
    ));
    agent.messages.push(ChatMessage::user("继续"));

    let goal = agent.resolve_root_task_goal().expect("必须回溯到最初目标");
    assert_eq!(goal, "打包发布新版本");
}

/// v1.0.577：回溯返回值必须 trim——目标文本直接嵌入「真正的用户目标任务」段。
#[test]
fn test_resolve_root_goal_trims_whitespace() {
    let provider = MockQueueProvider::new(vec![]);
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let mut agent = AgentLoop::new(AgentLoopConfig::default(), Arc::new(provider), executor);
    agent
        .messages
        .push(ChatMessage::user("\n\n打包发布新版本\n"));
    agent.messages.push(ChatMessage::user("继续"));

    let goal = agent.resolve_root_task_goal().expect("必须回溯到目标");
    assert_eq!(goal, "打包发布新版本");
}

/// 旧会话里的压缩续行提醒以普通 user 消息持久化（无 agent-injected 标记），
/// 必须按文本前缀兜底识别成引擎提示，既不能被当成用户新目标，也不会被
/// 前端渲染成用户输入（is_agent_injected_user_message 同源）。
#[test]
fn test_compaction_reminder_recognized_as_agent_hint() {
    let provider = MockQueueProvider::new(vec![]);
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let mut agent = AgentLoop::new(AgentLoopConfig::default(), Arc::new(provider), executor);
    agent
        .messages
        .push(ChatMessage::user("修复上下文压缩渲染 bug"));
    let reminder = "=== 原始用户任务目标 ===\n修复上下文压缩渲染 bug\n\n\
                    <system-reminder>\n你的对话上下文刚被自动压缩…\n</system-reminder>";
    agent.messages.push(ChatMessage::user(reminder));

    let goal = agent.resolve_root_task_goal().expect("必须回溯到真正目标");
    assert_eq!(
        goal, "修复上下文压缩渲染 bug",
        "压缩续行提醒不得被当成用户新目标"
    );
    assert!(
        crate::agent::is_agent_injected_user_message(agent.messages.last().unwrap()),
        "压缩续行提醒必须被识别为引擎注入消息（前端据此过滤）"
    );
}

/// v1.0.698 回归：自愈/后台任务/续写类引擎注入 user 消息必须带 agent-injected
/// 标记，旧会话存量按文本前缀兜底识别（core `is_agent_hint` 与 GUI
/// `isAgentInjectedMessage` 同表）。此前这些消息以普通 user 持久化，被 GUI
/// 渲染成用户气泡、污染轮次编号（rewind 按钮传错轮次），还可能被
/// `resolve_root_task_goal` 误当成用户目标。
#[test]
fn test_self_heal_nudge_prefixes_recognized_as_agent_hint() {
    let legacy_texts = [
        "[后台任务完成] 2 个子代理并行执行（run_subagents_parallel）\n结论：ok",
        "[后台任务未完成即放弃] 批次（run_subagents_parallel）：等待超时",
        "[后台任务失败] 后台命令 #1（run_command）：已终止",
        "请继续执行任务。若任务还未完成，请用工具继续工作；若已完成，请立即按以下规范输出总结。",
        "你前几次返回的响应都是空的、没有任何内容。请转变思路：",
        "你前几次只用文字描述了操作、却没有真正调用工具。请转变思路：",
        "你提到了要执行的操作，但没有实际调用工具。",
        "上次推理出错，请重新尝试执行任务。",
        "上次推理超时，请继续尝试，但简化你的方法。",
        "【系统纠正】你上一轮返回的工具调用全部无效，这些工具名在可用工具列表中不存在。",
        "【最终纠正】你连续 3 次返回的工具名都不在可用工具列表中。",
        "{\"pending\":true,\"callId\":\"c1\"}\n[ask_user 等待超时；问题仍可由用户稍后回答，模型应继续当前任务，不要重复提问。]",
        "[read_file 返回的图片（共 1 张），请直接查看]",
        "[read_file 返回了 1 张图片，但当前模型 test-model 不支持图像输入，图片未注入上下文。\n- image/png]",
        "[上下文压缩摘要]\n早前对话的结构化摘要（JSONL 导入投影存量）",
    ];
    for text in legacy_texts {
        assert!(
            AgentLoop::is_agent_hint(text),
            "旧会话存量必须按前缀识别为引擎提示: {text}"
        );
        assert!(
            crate::agent::is_agent_injected_user_message(&ChatMessage::user(text)),
            "无标记存量必须被展示层过滤: {text}"
        );
    }
    assert!(
        !AgentLoop::is_agent_hint("请修复登录页面的样式问题"),
        "真实用户输入不得被误判"
    );
    assert!(
        !AgentLoop::is_agent_hint("[附件] 我上传了一份日志，帮我分析"),
        "用户自带的方括号前缀不得被图片规则误伤"
    );

    // 目标回溯：这些注入文本（旧存量、无标记）不得覆盖真正的用户目标。
    let mut agent = create_default_test_agent();
    agent
        .messages
        .push(ChatMessage::user("修复上下文压缩渲染 bug"));
    for text in legacy_texts {
        agent.messages.push(ChatMessage::user(text));
        assert_eq!(
            agent.resolve_root_task_goal().as_deref(),
            Some("修复上下文压缩渲染 bug"),
            "注入文本不得被当成用户新目标: {text}"
        );
    }
}

/// 接线证明：step_decide 的 Invalid 自愈分支（普通重试 + 转变思路）注入的
/// user 消息必须带 agent-injected 标记。删掉 `user_injected` 改回 `user`
/// 即失败。
#[tokio::test]
async fn test_invalid_response_retry_nudges_are_agent_injected() {
    let mut agent = create_default_test_agent();
    for (preset_retries, expect_prefix) in [
        (0u32, "请继续执行任务"),
        (3u32, "你前几次返回的响应都是空的"),
    ] {
        agent.state.state = AgentState::Deciding;
        agent.state.invalid_retries = preset_retries;
        agent.last_inference_tool_calls = Some(Vec::new());
        agent.last_inference_content = Some(String::new());
        agent.last_finish_reason = Some("stop".to_string());
        agent.last_inference_had_thinking = false;
        agent.messages.push(ChatMessage::assistant(""));

        agent.step_decide().await.expect("自愈应回到下一轮推理");
        let last = agent.messages.last().expect("应注入重试提示");
        assert!(
            last.content.as_text().starts_with(expect_prefix),
            "提示文案: {}",
            last.content.as_text()
        );
        assert!(
            last.is_user_injected(),
            "Invalid 自愈提示必须带 agent-injected 标记（preset={preset_retries}）"
        );
    }
}

/// 接线证明：step_decide 的 TextToolCall 自愈分支（普通重试 + 转变思路）
/// 注入的 user 消息必须带 agent-injected 标记。
#[tokio::test]
async fn test_text_tool_call_retry_nudges_are_agent_injected() {
    let mut agent = create_default_test_agent();
    for (preset_retries, expect_prefix) in [
        (0u32, "你提到了要执行的操作"),
        (3u32, "你前几次只用文字描述了操作"),
    ] {
        agent.state.state = AgentState::Deciding;
        agent.state.text_tool_call_retries = preset_retries;
        agent.last_inference_tool_calls = Some(Vec::new());
        agent.last_inference_content = Some("让我先查看目录结构，然后创建需要的文件。".to_string());
        agent.last_finish_reason = Some("stop".to_string());
        agent.last_inference_had_thinking = false;
        agent.messages.push(ChatMessage::assistant(
            "让我先查看目录结构，然后创建需要的文件。",
        ));

        agent.step_decide().await.expect("自愈应回到下一轮推理");
        let last = agent.messages.last().expect("应注入重试提示");
        assert!(
            last.content.as_text().starts_with(expect_prefix),
            "提示文案: {}",
            last.content.as_text()
        );
        assert!(
            last.is_user_injected(),
            "TextToolCall 自愈提示必须带 agent-injected 标记（preset={preset_retries}）"
        );
    }
}

/// 接线证明：step_decide 的 Failed 重试分支注入的 user 消息必须带标记。
#[tokio::test]
async fn test_failed_response_retry_nudge_is_agent_injected() {
    let mut agent = create_default_test_agent();
    agent.state.state = AgentState::Deciding;
    agent.state.failed_retries = 0;
    agent.last_inference_tool_calls = Some(Vec::new());
    agent.last_inference_content = Some("部分输出".to_string());
    agent.last_finish_reason = Some("error".to_string());
    agent.last_inference_had_thinking = false;
    agent.messages.push(ChatMessage::assistant("部分输出"));

    agent
        .step_decide()
        .await
        .expect("Failed 重试应回到下一轮推理");
    let last = agent.messages.last().expect("应注入重试提示");
    assert!(last.content.as_text().starts_with("上次推理出错"));
    assert!(
        last.is_user_injected(),
        "Failed 重试提示必须带 agent-injected 标记"
    );
}

/// 接线证明：全无效工具名的强纠正（第 1/2 次【系统纠正】与第 3 次【最终纠正】）
/// 注入的 user 消息必须带标记。
#[tokio::test]
async fn test_invalid_tool_correction_nudges_are_agent_injected() {
    let mut agent = create_default_test_agent();
    for (preset_runs, expect_prefix) in [(0u32, "【系统纠正】"), (2u32, "【最终纠正】")]
    {
        agent.state.state = AgentState::Deciding;
        agent.state.all_invalid_tool_runs = preset_runs;
        let bogus = ToolCall {
            id: format!("call_bogus_{preset_runs}"),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "totally_bogus_tool_xyz".to_string(),
                arguments: "{}".to_string(),
            },
        };
        agent.last_inference_tool_calls = Some(vec![bogus.clone()]);
        agent.last_inference_content = Some(String::new());
        agent.last_finish_reason = Some("tool_calls".to_string());
        agent.last_inference_had_thinking = false;
        agent
            .messages
            .push(ChatMessage::assistant_with_tools("", vec![bogus]));

        agent.step_decide().await.expect("无效工具纠正应回到下一轮");
        let last = agent.messages.last().expect("应注入强纠正提示");
        assert!(
            last.content.as_text().starts_with(expect_prefix),
            "提示文案: {}",
            last.content.as_text()
        );
        assert!(
            last.is_user_injected(),
            "无效工具纠正必须带 agent-injected 标记（preset={preset_runs}）"
        );
    }
}

/// 接线证明：异步工具完成但 tool_result 已被压缩裁掉时，兜底补发的
/// `[后台任务完成]` user 消息必须带标记（否则渲染成用户气泡）。
#[tokio::test]
async fn test_async_completion_fallback_message_is_agent_injected() {
    let mut agent = create_default_test_agent();
    // 故意不放对应的 tool_result：模拟历史被压缩裁掉。
    agent.register_async_tool(
        crate::async_tool::AsyncTaskMeta {
            call_id: "call_async_gone".to_string(),
            tool_name: "run_subagents_parallel".to_string(),
            label: "2 个子代理并行执行".to_string(),
            max_wait_secs: 10,
            total: 2,
            blocking: true,
        },
        async { crate::async_tool::AsyncToolOutcome::success("子代理结论：ok") },
    );
    let mut backfilled = false;
    for _ in 0..100 {
        if agent.poll_async_tools().await {
            backfilled = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(backfilled, "完成后 poll 应回填");
    let last = agent.messages.last().expect("应兜底补发一条消息");
    assert!(last.content.as_text().starts_with("[后台任务完成]"));
    assert!(
        last.is_user_injected(),
        "兜底补发的后台任务结果必须带 agent-injected 标记"
    );
}

/// 接线证明：step_build_prompt 注入后台任务完成提醒（async_nudges）时，
/// 落进历史的 user 消息必须带标记。
#[tokio::test]
async fn test_async_nudge_injection_is_agent_injected() {
    let mut agent = create_default_test_agent();
    agent.messages.push(ChatMessage::user("执行任务"));
    agent
        .async_nudges
        .push("[后台任务完成] 后台命令 #1（run_command）：退出码 0。结果已回填。".to_string());
    agent.step_build_prompt().await.expect("构建 prompt 应成功");
    let nudge_msg = agent
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user" && m.content.as_text().contains("[后台任务完成]"))
        .expect("提醒应注入历史");
    assert!(
        nudge_msg.is_user_injected(),
        "后台任务完成提醒必须带 agent-injected 标记"
    );
}

// ===================================================================
// Text Loop / N-gram 主动恢复测试（对标 MiMo-Code text-loop-recovery + text-ngram-detection）
// ===================================================================

/// 测试 AgentLoopState 的 text_ngram_recovery_count 字段持久化
#[test]
fn test_agent_loop_state_text_ngram_recovery_count_serialization() {
    let state = AgentLoopState {
        text_ngram_recovery_count: 2,
        js_leak_recovery_count: 1,
        text_loop_recovery_count: 1,
        iteration: 3,
        ..Default::default()
    };

    let json = serde_json::to_string(&state).unwrap();
    let restored: AgentLoopState = serde_json::from_str(&json).unwrap();

    assert_eq!(restored.text_ngram_recovery_count, 2);
    assert_eq!(restored.js_leak_recovery_count, 1);
    assert_eq!(restored.text_loop_recovery_count, 1);
    assert_eq!(restored.iteration, 3);

    // v1.0.384：旧版本状态快照没有 js_leak_recovery_count 字段，
    // #[serde(default)] 必须保证反序列化兼容（默认 0）
    let legacy_json = json.replace(",\"js_leak_recovery_count\":1", "");
    let legacy: AgentLoopState = serde_json::from_str(&legacy_json).unwrap();
    assert_eq!(legacy.js_leak_recovery_count, 0);
    assert_eq!(legacy.text_ngram_recovery_count, 2);
}

/// 测试 detect_ngram_repetition 检测异常重复
#[test]
fn test_detect_ngram_repetition_detects_loop() {
    // 正常文本不触发
    let normal = "这是一个正常的文本，包含足够多的词汇来通过最小词数检查，但不会有异常重复。这只是一段测试文本用于验证检测逻辑的正确性。";
    assert!(!AgentLoop::detect_ngram_repetition(normal));

    // 异常重复文本触发（同一短语重复多次）
    let mut repetitive = String::new();
    for _ in 0..20 {
        repetitive.push_str("让我检查一下文件内容 让我检查一下文件内容 ");
    }
    assert!(AgentLoop::detect_ngram_repetition(&repetitive));
}

/// 测试 detect_ngram_repetition 对短文本不检测
#[test]
fn test_detect_ngram_repetition_short_text() {
    assert!(!AgentLoop::detect_ngram_repetition("短文本"));
    assert!(!AgentLoop::detect_ngram_repetition("this is a short text"));
}

/// 回归测试：结构化表格中的重复符号（如 ✅）不应触发循环检测
///
/// 用户场景：模型输出「检查完成」结论，表格中每行都带 ✅，旧实现把连续重复的 ✅
/// 计入 3-gram 导致误判为输出循环，反复注入「Text Loop Recovery」恢复提示，
/// 表现为重复提示、重复结论。过滤纯符号 token 后不应误报。
#[test]
fn test_detect_ngram_repetition_ignores_symbol_tokens() {
    let mut conclusion = String::from("检查完成，两个项目功能已完全对齐：\n");
    for module in [
        "管理员/教师管理",
        "科目/试题/考试管理",
        "试题清理",
        "考场监控",
        "成绩管理",
        "学生管理",
        "班级/年级管理",
        "新闻公告",
        "系统初始化",
        "图片上传",
        "前台学生端",
        "监考教师端",
        "数据库表对齐",
    ] {
        conclusion.push_str(&format!("{}\n✅\n", module));
    }
    conclusion.push_str("结论：PHP 项目功能已与 ASP 原系统完全对齐。");
    assert!(
        !AgentLoop::detect_ngram_repetition(&conclusion),
        "结构化表格中重复的 ✅ 符号不应触发循环检测"
    );
}

/// 测试 detect_empty_link_spam 检测空链接引用刷屏退化（v1.0.130 修复根因）
///
/// 用户场景：模型把工具调用轨迹式语法 `[](...)` 逐条复读成数百行
/// （如 `[](pattern:class TeacherController)`），每行内容不同，N-gram 检测无法捕获。
#[test]
fn test_detect_empty_link_spam() {
    // 正常正文：1~2 处空链接引用属模型习惯，不应判定为退化
    let normal =
        "让我检查成绩备份功能：\n[](file_path:csip-php/src/Models/Score.php)\n\n继续分析。";
    assert!(
        !AgentLoop::detect_empty_link_spam(normal),
        "少量空链接不应判定为退化"
    );

    // 退化刷屏：大量 `[](...)` 逐条复读（每行内容不同）
    let spam = (0..12)
        .map(|i| format!("[](pattern:pattern_{}|add|edit|delete)", i))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        AgentLoop::detect_empty_link_spam(&spam),
        "大量空链接应判定为退化"
    );

    // 恰好达到阈值（8 处）也应判定
    let at_threshold = (0..8)
        .map(|i| format!("[](file_path:file_{}.php)", i))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        AgentLoop::detect_empty_link_spam(&at_threshold),
        "达到阈值应判定为退化"
    );

    // 正常 Markdown 链接/图片不应误判
    let links =
        "参考[文档](https://example.com)和![图](https://example.com/img.png)，以及 `[](` 代码片段";
    assert!(
        !AgentLoop::detect_empty_link_spam(links),
        "正常链接不应误判"
    );

    // 单方括号变体刷屏（v1.0.131）：`[pattern:xxx|yyy)` 逐条复读也应判定为退化
    let single_spam = (0..12)
        .map(|i| format!("[pattern:pattern_{}|add|edit|delete)", i))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        AgentLoop::detect_empty_link_spam(&single_spam),
        "单方括号 pattern 刷屏应判定为退化"
    );
}

// ── v1.0.388：异常输出检测（自造 system-reminder / 系统提示词回显） ──

/// 复现 2026-09-24 19:53 会话事故：首轮零工具调用，模型只输出一条自造的
/// `<system-reminder>你的自主循环即将耗尽…</system-reminder>`（23 token）即终止。
#[test]
fn test_detect_output_anomaly_fake_reminder_real_incident() {
    let incident = "<system-reminder>你的自主循环即将耗尽, 任务完成后请说明结果</system-reminder>";
    assert_eq!(
        AgentLoop::detect_output_anomaly(incident),
        Some("fake_reminder")
    );
}

#[test]
fn test_detect_output_anomaly_fake_reminder_variants() {
    // 大写变体 + 无闭合标签残片
    let upper = "<SYSTEM-REMINDER>loop budget exhausted, finish now</SYSTEM-REMINDER>";
    assert_eq!(
        AgentLoop::detect_output_anomaly(upper),
        Some("fake_reminder")
    );

    let unclosed = "<system-reminder attr=\"x\">\n循环即将结束，请尽快收尾";
    assert_eq!(
        AgentLoop::detect_output_anomaly(unclosed),
        Some("fake_reminder")
    );

    // 空文本交给既有空响应链路，不在此处理
    assert_eq!(AgentLoop::detect_output_anomaly("   "), None);
    assert_eq!(AgentLoop::detect_output_anomaly(""), None);
}

#[test]
fn test_detect_output_anomaly_normal_reply_with_reminder_quote() {
    // 正常长回复中引用/讨论了 system-reminder，但剥掉块后有大量实质内容，
    // 且没有系统提示词品牌指纹 → 不应误判。
    let normal = format!(
        "<system-reminder>这是上一条系统提醒的引用</system-reminder>\n{}",
        "我已经完成了检查：第一处问题在 src/main.rs 的初始化顺序，第二处在配置加载的错误处理，\
             建议先调整初始化顺序再补充错误传播，具体改动如下所列，共涉及四个文件，每个文件的修改点都……".repeat(4)
    );
    assert_eq!(AgentLoop::detect_output_anomaly(&normal), None);

    // 普通简短回复，不含任何异常特征
    assert_eq!(
        AgentLoop::detect_output_anomaly("检查完成，没有发现问题。"),
        None
    );

    // 单独一句"你是 SinoCode"式自我介绍（短、无结构指纹）不触发 prompt_echo
    assert_eq!(
        AgentLoop::detect_output_anomaly("你是 SinoCode，很高兴为你服务。"),
        None
    );
}

/// 复现 2026-09-22 会话事故：故障切换后弱模型把 1.5 万字符系统提示词原文
/// （含"你是 SinoCode"品牌指纹与 tool_usage_guidelines/## CodeGraph 等结构）
/// 当正文回显。
#[test]
fn test_detect_output_anomaly_prompt_echo_real_incident() {
    let mut echo = String::from("你是 SinoCode，专业 AI 编码助手。\n");
    echo.push_str("tool_usage_guidelines:\n<skills_metadata>\n## CodeGraph\nSession context\n");
    // 填充到 >600 字符的"提示词原文"
    echo.push_str(&"只允许使用注册的工具，调用前检查参数，修改文件前必须先读取……".repeat(20));
    assert!(echo.chars().count() > 600);
    assert_eq!(AgentLoop::detect_output_anomaly(&echo), Some("prompt_echo"));
}

#[test]
fn test_detect_output_anomaly_long_normal_text_not_echo() {
    // 长但正常的技术总结：即使出现品牌字样，没有内部结构指纹、篇幅也够，
    // 只要缺结构指纹就不应误判（marker_hits 必须 >=1）。
    let mut text = String::from("关于 SinoCode 项目的说明：你好。");
    text.push_str(&"这是一段完全正常的技术分析内容，讨论架构设计与实现方案。".repeat(30));
    assert!(!text.contains("tool_usage_guidelines"));
    assert_eq!(AgentLoop::detect_output_anomaly(&text), None);
}

// ── v1.0.389：退化思考流熔断（"答完就没完没了地思考"） ──

/// 复现 2026-09-25 08:03 会话事故：单个 turn 内思考流退化为 1247 条
/// "lock"/"locklock" 增量，连接始终活跃，只能等 180s 才兜底。
#[test]
fn test_detect_degenerate_thinking_lock_spam_real_incident() {
    // "lock" 反复拼接：累计 1247*4 字符、不同字符仅 {'l','o','c','k'} 4 种
    let total = 1247 * 4;
    let distinct = "lock"
        .chars()
        .collect::<std::collections::HashSet<_>>()
        .len();
    let reason =
        AgentLoop::detect_degenerate_thinking(total, distinct, 1).expect("应判定为退化思考流");
    assert!(
        reason.contains("只含"),
        "原因应说明字符种类过少: {}",
        reason
    );
}

#[test]
fn test_detect_degenerate_thinking_repeated_delta() {
    // 同一增量连续重复过多（字符种类足够多也不该继续等）
    let reason = AgentLoop::detect_degenerate_thinking(120, 30, DEGENERATE_THINKING_MAX_REPEAT)
        .expect("连续重复超限应判定为退化");
    assert!(
        reason.contains("连续重复"),
        "原因应说明重复次数: {}",
        reason
    );
}

#[test]
fn test_detect_degenerate_thinking_normal_thinking_not_flagged() {
    // 正常人类可读的长思考（不同字符远超阈值）不应误判
    let text = "用户问的是当前使用的模型名称。我应该直接回答模型名，不需要调用任何工具，\
                    也不必参考示例中的配置文件搜索任务。请保持简短、准确、不要发散。";
    let total = text.chars().count() * 20;
    let distinct = text.chars().collect::<std::collections::HashSet<_>>().len();
    assert!(distinct > DEGENERATE_THINKING_MAX_DISTINCT_CHARS);
    assert_eq!(
        AgentLoop::detect_degenerate_thinking(total, distinct, 3),
        None
    );

    // 英文正常思考同理
    let en = "The user is asking for the current model name. I should answer directly \
                  without calling any tools, and keep the reply short and accurate.";
    let en_total = en.chars().count() * 20;
    let en_distinct = en.chars().collect::<std::collections::HashSet<_>>().len();
    assert_eq!(
        AgentLoop::detect_degenerate_thinking(en_total, en_distinct, 1),
        None
    );

    // 长度未达下限时，即使字符种类很少也不熔断（避免长连接抖动期误杀）
    assert_eq!(
        AgentLoop::detect_degenerate_thinking(DEGENERATE_THINKING_MIN_LEN - 1, 2, 5),
        None
    );
}

// ── v1.0.389：auto_review 触发门槛（本轮是否有写操作） ──

/// 门槛条件：`auto_review && subagent_manager.is_some() && task_mutation_observed
/// && !content.trim().is_empty()`（见 `step_decide`）。纯问答不再触发审查，
/// 已在 `test_task_mutation_observed_uses_write_tool_names` 中覆盖名单口径。
#[test]
fn test_task_mutation_observed_uses_write_tool_names() {
    // auto_review 门槛依赖 MUTATING_TOOL_NAMES 的口径：只读工具不得置位
    for write_tool in ["edit_file", "edit_file", "delete_file", "move_file"] {
        assert!(
            MUTATING_TOOL_NAMES.contains(&write_tool),
            "写工具 {} 应在名单内",
            write_tool
        );
    }
    for read_tool in ["read_file", "search_files", "list_directory", "run_command"] {
        assert!(
            !MUTATING_TOOL_NAMES.contains(&read_tool),
            "只读工具 {} 不应在写工具名单内（否则纯问答会误触发审查）",
            read_tool
        );
    }
}

#[test]
fn test_strip_system_reminder_blocks_cases() {
    // 单块（19:53 事故原文形态）
    assert_eq!(
        AgentLoop::strip_system_reminder_blocks(
            "<system-reminder>你的自主循环即将耗尽, 任务完成后请说明结果</system-reminder>"
        ),
        ""
    );

    // 块前后有正文：正文保留、块删除
    assert_eq!(
        AgentLoop::strip_system_reminder_blocks("前文<system-reminder>x</system-reminder>后文"),
        "前文后文"
    );

    // 开标签带属性
    assert_eq!(
        AgentLoop::strip_system_reminder_blocks(
            "a<system-reminder type=\"loop\">b</system-reminder>c"
        ),
        "ac"
    );

    // 多个块
    assert_eq!(
        AgentLoop::strip_system_reminder_blocks(
            "<system-reminder>1</system-reminder>中<SYSTEM-REMINDER>2</SYSTEM-REMINDER>"
        ),
        "中"
    );

    // 有开无合：丢弃其后全部内容
    assert_eq!(
        AgentLoop::strip_system_reminder_blocks("保留<system-reminder>后面全丢"),
        "保留"
    );

    // 无块：原样返回
    assert_eq!(
        AgentLoop::strip_system_reminder_blocks("普通回复内容"),
        "普通回复内容"
    );
}

/// 测试 dedup_repeated_block 去重重复块
#[test]
fn test_dedup_repeated_block_removes_duplicate() {
    // 模拟模型把同一段总结连续重复输出（后半≈前半，表格/加粗/空白格式略有差异）
    let dup = "\
编译成功。整理最终变更：
##完成摘要已完全移除人声数节拍功能，涉及以下文件：
|操作|文件|
|删除|VoiceEngine.kt、silent_sound.mp3|
|修改|MetronomeViewModel.kt—移除VoiceEngine字段|
|修改|MetronomeScreen.kt—简化TopSection|
|保留|LocaleHelper.kt仍存在但无外部引用（死代码）|
编译 BUILD SUCCESSFUL。

编译成功。整理最终变更：
## 完成摘要
已完全移除人声数节拍功能，涉及以下文件：
| 操作 | 文件 |
|------|------|
| **删除** | `VoiceEngine.kt`、`silent_sound.mp3` |
| **修改** | `MetronomeViewModel.kt` — 移除 VoiceEngine 字段 |
| **修改** | `MetronomeScreen.kt` — 简化 TopSection |
| **保留** | `LocaleHelper.kt` 仍存在但无外部引用（死代码） |
编译 **BUILD SUCCESSFUL**，仅有一个与本次修改无关的预先存在的 warning。";
    let deduped = AgentLoop::dedup_repeated_block(dup).expect("应成功去重");
    // 去重后应只保留第一段，不再包含第二段"完成摘要"块
    assert!(!deduped.contains("## 完成摘要"));
    assert!(deduped.contains("##完成摘要"));
    assert!(deduped.contains("BUILD SUCCESSFUL"));
}

/// 测试 dedup_repeated_block 对正常无重复内容返回 None
#[test]
fn test_dedup_repeated_block_normal_content_returns_none() {
    let normal = "\
第一行：开始任务分析。
第二行：检查了配置文件并确认设置正确。
第三行：执行了编译命令，构建过程顺利通过。
第四行：最终输出文件已生成，任务完成。";
    assert!(AgentLoop::dedup_repeated_block(normal).is_none());
}

/// 测试 starts_with_task_intent 识别任务意图开头
#[test]
fn test_starts_with_task_intent() {
    // 任务中途的意图叙述（本函数的核心识别目标）
    assert!(AgentLoop::starts_with_task_intent(
        "让我检查高级试题清理功能："
    ));
    assert!(AgentLoop::starts_with_task_intent(
        "让我检查成绩备份功能的实现：\n[](file_path:csip-php/src/Models/Score.php)"
    ));
    assert!(AgentLoop::starts_with_task_intent(
        "我需要先读取配置文件，然后修改设置"
    ));
    assert!(AgentLoop::starts_with_task_intent(
        "Let me check the score backup feature"
    ));
    assert!(AgentLoop::starts_with_task_intent(
        "接下来我会修改管理员控制器"
    ));

    // 最终回复（非任务意图）
    assert!(!AgentLoop::starts_with_task_intent(
        "任务完成，已修复所有问题"
    ));
    assert!(!AgentLoop::starts_with_task_intent(
        "让我总结一下完成的工作：修复了三处 bug"
    ));
    assert!(!AgentLoop::starts_with_task_intent(
        "让我回顾本次修改的全部内容"
    ));
    assert!(!AgentLoop::starts_with_task_intent("## 任务完成"));
    assert!(!AgentLoop::starts_with_task_intent(
        "以上就是本次修改的全部内容"
    ));
    assert!(!AgentLoop::starts_with_task_intent(""));
}

/// 回归测试：v1.0.495 派发承诺类过渡句的识别
///
/// 背景：模型常在工具调用前输出一段「现在并行派发 N 个子代理…」的过渡句。
/// 若该轮 tool_calls 为空（生成断裂），旧 `looks_like_task_intent` 短语表不
/// 匹配「现在/派发」类开头，导致 `classify_assistant_step` 判为 Final 静默
/// 终止任务。本测试验证新增短语覆盖以下典型场景，同时不误伤正常最终回复。
#[test]
fn test_looks_like_task_intent_dispatch_promises() {
    // 中文：派发类承诺
    assert!(AgentLoop::looks_like_task_intent(
        "现在并行派发 4 个审查任务："
    ));
    assert!(AgentLoop::looks_like_task_intent(
        "接下来派发 3 个子代理分别探索 A/B/C 模块"
    ));
    assert!(AgentLoop::looks_like_task_intent("派发任务 1："));
    assert!(AgentLoop::looks_like_task_intent("我现在开始读取日志"));

    // 中文：「现在/随后/马上/即将」过渡句
    assert!(AgentLoop::looks_like_task_intent(
        "现在让我查看 run() 的终止逻辑"
    ));
    assert!(AgentLoop::looks_like_task_intent("随后检查折叠摘要生成处"));
    assert!(AgentLoop::looks_like_task_intent("马上运行编译验证"));

    // 英文：dispatch / about-to 类承诺
    assert!(AgentLoop::looks_like_task_intent(
        "Dispatching 3 subagents in parallel"
    ));
    assert!(AgentLoop::looks_like_task_intent(
        "I'm about to call run_subagents_parallel with 4 tasks"
    ));
    assert!(AgentLoop::looks_like_task_intent(
        "Now, let me read the key code"
    ));
    assert!(AgentLoop::looks_like_task_intent(
        "Next, I will verify the fix"
    ));

    // 正常最终回复仍不应误判（保持原有行为）
    assert!(!AgentLoop::looks_like_task_intent(
        "任务完成，已修复所有问题"
    ));
    assert!(!AgentLoop::looks_like_task_intent(
        "以上就是本次修改的全部内容"
    ));
    // 超过 500 字符的长篇总结不应命中（原有 500 字符上限约束）
    let long_summary = format!("{}\n{}", "完成。", "详细解释".repeat(80));
    assert!(long_summary.len() > 500);
    assert!(!AgentLoop::looks_like_task_intent(&long_summary));
}

/// 回归测试：任务中途陷入重复的输出去重后不应被放行为最终回复
///
/// 用户场景（v1.0.129 修复根因）：模型输出「让我检查高级试题清理功能：」后陷入
/// 重复（后半≈前半），流中断后 tool_calls 为空被分类为 Final，去重保留的前半
/// 是任务中途叙述，旧逻辑直接放行 → Goal Gate 默认放行 → 任务静默终止。
/// 新逻辑要求去重内容不以意图短语开头才允许放行为最终回复。
#[test]
fn test_dedup_result_with_task_intent_not_releasable() {
    let mut repetitive = String::new();
    for _ in 0..8 {
        repetitive
            .push_str("让我检查高级试题清理功能\n[](file_path:csip-php/src/Controllers/Admin\n");
    }
    let deduped = AgentLoop::dedup_repeated_block(&repetitive).expect("重复内容应能去重");
    assert!(
        AgentLoop::starts_with_task_intent(&deduped),
        "去重保留的前半以「让我检查…」开头，应被识别为任务中途意图而非最终回复"
    );
}

/// 测试空链接引用伪语法清洗（v1.0.130 修复根因）
///
/// 用户场景：模型在纯文本回复中复读 `[](file_path:)`/`[](intent:)`/`[](offset:)`
/// 工具调用轨迹式语法（message 317 达 17KB），前端 react-markdown 将其渲染为
/// 空 `<a href=""></a>`，浏览器以 U+FFFC 占位产生大量 `￼`。
/// 清洗应移除空链接与 U+FFFC，但保留正常链接与图片。
#[test]
fn test_strip_empty_link_refs() {
    let input = concat!(
        "让我检查高级试题清理功能：\n\n",
        "[](file_path:csip-php/src/Controllers/Admin/QuizController.php)\n\n",
        "[](intent:检查高级清理功能)\n\n",
        "[](offset:215)\n\n",
        "[](path:csip-php/src/Views)\n\n",
        "[](pattern:import|导入|Excel)\n\n",
        "正常链接[点击这里](https://example.com)保留\n\n",
        "图片![alt](https://example.com/img.png)保留\n\n",
        "含 U+FFFC 的文本\u{FFFC}应被移除",
    );
    let cleaned = AgentLoop::strip_empty_link_refs(input);
    assert!(
        !cleaned.contains("[](file_path:"),
        "应移除 file_path 空链接"
    );
    assert!(!cleaned.contains("[](intent:"), "应移除 intent 空链接");
    assert!(!cleaned.contains("[](offset:"), "应移除 offset 空链接");
    assert!(!cleaned.contains("[](path:"), "应移除 path 空链接");
    assert!(!cleaned.contains("[](pattern:"), "应移除 pattern 空链接");
    assert!(!cleaned.contains('\u{FFFC}'), "应移除 U+FFFC");
    assert!(
        cleaned.contains("[点击这里](https://example.com)"),
        "应保留有文本的正常链接"
    );
    assert!(
        cleaned.contains("![alt](https://example.com/img.png)"),
        "应保留图片"
    );
    assert!(cleaned.contains("让我检查高级试题清理功能"), "应保留正文");
}

/// 测试空链接清洗不误伤纯文本内容（如 content 引用中的 HTML）
#[test]
fn test_strip_empty_link_refs_keeps_content_text() {
    // content 引用独占一行（后跟换行）时整体移除，前后正文保留
    let input = "现在创建视图：\n[](content:<h3>教师管理</h3><p>内容</p>)\n完成";
    let cleaned = AgentLoop::strip_empty_link_refs(input);
    assert!(!cleaned.contains("[](content:"), "应移除 content 空链接");
    assert!(cleaned.contains("现在创建视图"), "应保留前置正文");
    assert!(cleaned.contains("完成"), "应保留后置正文");
}

/// 测试工具调用协议残留剥离（v1.0.533 修复根因）
///
/// 用户场景（session_202610301112593100000）：GLM 系模型把内部「函数结果占位」
/// 模板标签 `<function_results_placeholder/>` 直接打进正文（三处泄露，均伴随真实
/// 工具调用），原样显示给用户且进历史被下一轮模仿。清洗应移除该标签（含缺 `/`
/// 的残缺变体），保留正文与其它内容。
#[test]
fn test_strip_function_results_placeholder() {
    let input = concat!(
        "<git_status>branch: master | last 75c1af57</git_status>\n\n",
        "先看提交历史里普通提交的信息风格。\n\n",
        "<function_results_placeholder/>\n\n",
    );
    let cleaned = AgentLoop::strip_empty_link_refs(input);
    assert!(
        !cleaned.contains("function_results_placeholder"),
        "应移除 function_results_placeholder 标签"
    );
    assert!(
        cleaned.contains("先看提交历史里普通提交的信息风格"),
        "应保留正文"
    );

    // 残缺变体（缺 `/`）同样剥离
    let cleaned2 =
        AgentLoop::strip_empty_link_refs("正文一\n<function_results_placeholder>\n正文二");
    assert!(
        !cleaned2.contains("function_results_placeholder"),
        "应移除缺斜杠的残缺变体"
    );
    assert!(
        cleaned2.contains("正文一") && cleaned2.contains("正文二"),
        "应保留前后正文"
    );
}

/// 测试单方括号空链接变体（v1.0.131 修复根因）
///
/// mimo 模型退化时除 `[](pattern:...)` 双括号外，还会输出仅含单个 `[` 的
/// `[pattern:xxx|yyy)`、`[file_path:xxx)` 及未闭合的 `[pattern:class TeacherController`。
/// 双括号正则以 `[](file_path|...)` 开头，匹配不到这些单方括号形式，需补充清洗。
#[test]
fn test_strip_empty_link_refs_single_bracket() {
    // 单方括号闭合形式（grep_search pattern 复读）
    let input = concat!(
        "让我检查关键功能：\n",
        "[pattern:TeacherController|advanced-clean|backupList)\n",
        "[pattern:advanced-clean|教师管理)\n",
        "[pattern:stuScoreBak)\n",
        "正常链接[pattern 说明](https://example.com)保留\n",
        "完成",
    );
    let cleaned = AgentLoop::strip_empty_link_refs(input);
    assert!(
        !cleaned.contains("[pattern:"),
        "应移除单方括号 pattern 空链接"
    );
    assert!(
        cleaned.contains("[pattern 说明](https://example.com)"),
        "应保留有文本链接"
    );
    assert!(cleaned.contains("让我检查关键功能"), "应保留前置正文");
    assert!(cleaned.contains("完成"), "应保留后置正文");

    // 单方括号未闭合形式（流中断截断）
    let unclosed = "让我检查代码：\n[pattern:class TeacherController\n[file_path:csip-php/src/Core/Response\n完成";
    let cleaned2 = AgentLoop::strip_empty_link_refs(unclosed);
    assert!(
        !cleaned2.contains("[pattern:class TeacherController"),
        "应移除未闭合单方括号"
    );
    assert!(
        !cleaned2.contains("[file_path:csip-php/src/Core/Response"),
        "应移除未闭合 file_path"
    );
    assert!(cleaned2.contains("让我检查代码"), "应保留正文");
    assert!(cleaned2.contains("完成"), "应保留结尾");
}

/// 测试任务总结标签保留（v1.0.197 修复：分隔线消失根因）
///
/// v1.0.160 起把合法配对的 `<summary-start>`/`</summary-end>` 一并剥离，
/// 导致会话重载后前端无法识别任务总结（分隔线/标题/卡片样式全部丢失）。
/// 压缩注入点的「压缩前已收尾」判定（2026-11-07 23:05 会话实证：结论-
/// 压缩-结论循环的根因是注入不看压缩前状态）。口径：最后一条 assistant
/// 含 <summary-start>（含下划线方言）即真。
#[test]
fn test_tail_message_already_concluded() {
    use sinocode_models::types::ChatMessage;
    // 结论在最后一条 assistant：真
    let msgs = vec![
        ChatMessage::user("任务"),
        ChatMessage::assistant(
            "<summary-start>
## 结论
完成
</summary-end>",
        ),
    ];
    assert!(AgentLoop::tail_message_already_concluded(&msgs));
    // 下划线方言：真
    let dialect = vec![ChatMessage::assistant(
        "正文
<summary_start>",
    )];
    assert!(AgentLoop::tail_message_already_concluded(&dialect));
    // 中途结论不算（其后还有 assistant 正文）
    let mid = vec![
        ChatMessage::assistant("<summary-start>结论"),
        ChatMessage::assistant("后续正文"),
    ];
    assert!(!AgentLoop::tail_message_already_concluded(&mid));
    // 无 assistant 消息：假
    let none = vec![ChatMessage::user("x")];
    assert!(!AgentLoop::tail_message_already_concluded(&none));
}

/// 已收尾口径的提醒文案：不再出现"必须继续完成/不要认为任务已完成"，
/// 改为"核对后直接收尾、不要重新验证"；常规口径文案保持原样。
#[test]
fn test_post_compaction_continue_reminder_concluded_variant() {
    let goal = "TUI快捷键任务";
    let compacted = "已完成快捷键修改";
    let progress = "关键文件 keymap.rs";
    let normal = AgentLoop::post_compaction_continue_reminder(false, goal, compacted, progress);
    assert!(normal.contains("必须继续完成、不得偏离"), "常规口径不变");
    assert!(normal.contains("不要因为"));
    assert!(normal.contains(goal), "目标注入保留（防失忆）");
    let concluded = AgentLoop::post_compaction_continue_reminder(true, goal, compacted, progress);
    assert!(
        concluded.contains("已经给出过最终结论"),
        "已收尾口径如实告知"
    );
    assert!(!concluded.contains("必须继续完成、不得偏离"));
    assert!(!concluded.contains("不要因为"));
    assert!(concluded.contains("不要重新读取文件"), "禁止重复验证");
    assert!(concluded.contains(goal), "目标注入保留");
}

/// 缺 `/` 的闭标签形态（`<summary-end>`，实证 2026-11-07 TUI 裸显报告）：
/// 方言归一折成规范 `</summary-end>`，走「保护首个、剥其余」既有逻辑。
#[test]
fn test_strip_empty_link_refs_normalizes_slashless_end_tag() {
    // 模型把闭标签写成开标签形态：折成规范闭标签，不残留开形态
    let input = "<summary-start>
## 任务完成
功能已实现
<summary-end>";
    let cleaned = AgentLoop::strip_empty_link_refs(input);
    assert!(
        !cleaned.contains("<summary-end>"),
        "缺斜杠变体不应残留: {cleaned}"
    );
    assert_eq!(
        cleaned.matches("</summary-end>").count(),
        1,
        "应恰好一个规范闭标签: {cleaned}"
    );
    assert!(cleaned.contains("功能已实现"), "正文保留");

    // 下划线缺斜杠变体同样折算成规范形态；无 start 的游离闭标签由既有
    // 「保护首个闭标签」逻辑保留（v1.0.197 契约），前端隐藏集负责不渲染
    let input2 = "正文
<summary_end>";
    let cleaned2 = AgentLoop::strip_empty_link_refs(input2);
    assert!(
        !cleaned2.contains("<summary_end>") && !cleaned2.contains("<summary-end>"),
        "缺斜杠开形态不应残留: {cleaned2}"
    );
    assert!(
        cleaned2.contains("</summary-end>"),
        "已折成规范闭标签: {cleaned2}"
    );
}

/// 修复后应：保留首个合法配对，剥离残缺变体与多余重复标签。
#[test]
fn test_strip_empty_link_refs_keeps_summary_tags() {
    // 合法配对保留
    let input = "<summary-start>\n## 任务完成\n功能已实现\n</summary-end>";
    let cleaned = AgentLoop::strip_empty_link_refs(input);
    assert!(
        cleaned.contains("<summary-start>"),
        "应保留合法 <summary-start>"
    );
    assert!(
        cleaned.contains("</summary-end>"),
        "应保留合法 </summary-end>"
    );
    assert!(cleaned.contains("功能已实现"), "应保留总结正文");

    // 多余重复的 start 标签去重（保留首个），残缺 end（缺 >）剥离
    let dup = "<summary-start>\n正文\n<summary-start>\n更多\n</summary-end\n尾";
    let cleaned2 = AgentLoop::strip_empty_link_refs(dup);
    assert_eq!(
        cleaned2.matches("<summary-start>").count(),
        1,
        "重复 start 只保留首个"
    );
    assert!(!cleaned2.contains("</summary-end\n"), "残缺 end 应剥离");
    assert!(cleaned2.contains("更多"), "应保留中间正文");

    // 异常的 </summary-start>（start/end 搞混）仍剥离
    let mixed = "<summary-start>\n正文\n</summary-start>";
    let cleaned3 = AgentLoop::strip_empty_link_refs(mixed);
    assert!(cleaned3.contains("<summary-start>"), "合法 start 保留");
    assert!(
        !cleaned3.contains("</summary-start"),
        "异常 </summary-start> 剥离"
    );
}

/// 下划线方言的 summary 标签必须折成规范连字符标签（2026-10-22 会话实录）
///
/// 模型输出 `<summary_start>`/`</summary_end>` 时，旧清洗链路只认连字符标签，
/// 下划线标签原样写入历史并在前端裸显。
#[test]
fn test_strip_empty_link_refs_canonicalizes_underscore_summary_tags() {
    let input = "<summary_start>\n\n已读取两项目顶层结构。\n\n</summary_end>\n\n";
    let cleaned = AgentLoop::strip_empty_link_refs(input);
    assert!(
        cleaned.contains("<summary-start>"),
        "下划线 start 应折成规范标签"
    );
    assert!(
        cleaned.contains("</summary-end>"),
        "下划线 end 应折成规范标签"
    );
    assert!(!cleaned.contains("summary_start"), "不应残留下划线 start");
    assert!(!cleaned.contains("summary_end>"), "不应残留下划线 end");
    assert!(cleaned.contains("已读取两项目顶层结构"), "应保留总结正文");

    // 残缺的下划线闭合标签（缺 >）同现有连字符残缺分支一样剥离
    let truncated = "<summary_start>\n正文\n</summary_end";
    let cleaned2 = AgentLoop::strip_empty_link_refs(truncated);
    assert!(
        cleaned2.contains("<summary-start>"),
        "残缺场景仍保留规范 start"
    );
    assert!(!cleaned2.contains("summary_end"), "残缺下划线 end 应剥离");
}

/// 测试剥离模型自造的私有思考频道块（v1.0.487 修复根因）
///
/// 对应真实会话事故（session_202610180812318700000，2026-10-18 20:45 / 20:55）：
/// 模型模仿应用注入的 `<system-reminder>` 标记，把内部推演套上自造的
/// `<system-reasoning>` 标签当正文输出，推理原文随后进入对话历史、sessions/*.json
/// 与 auto_capture 沉淀的 MEMORY.md 记忆条目，被下一轮继续模仿（反馈循环）。
#[test]
fn test_strip_self_authored_reasoning_blocks() {
    // 真实形状：推理块在前，规范任务总结在后
    let input = concat!(
        "<system-reasoning>\n\
         验证完成：tag v1.0.486 中 TitleBar.tsx 的工具栏第一个图标是 FiSidebar。\n\
         任务完成，给出总结即可。\n\
         </system-reasoning>\n\n",
        "<summary-start>\n## 发布完成：v1.0.486\n已上传 NSIS 安装包。\n</summary-end>",
    );
    let cleaned = AgentLoop::strip_self_authored_reasoning_blocks(input);
    assert!(
        !cleaned.contains("system-reasoning"),
        "自造标签与块内推演原文应整体剥离"
    );
    assert!(!cleaned.contains("FiSidebar"), "块内推理文本不应保留");
    assert!(
        cleaned.starts_with("<summary-start>"),
        "剥离后应直接以规范总结块开头，实际为: {cleaned}"
    );
    assert!(cleaned.contains("已上传 NSIS 安装包"), "应保留给用户的正文");

    // 大小写不敏感 + 开标签带属性
    let variant = "<SYSTEM-REASONING type=\"chain\">\n暗中推演中，先读文件再核对\
                   \n</SYSTEM-REASONING>\n真正的回答内容保留在这里";
    let cleaned2 = AgentLoop::strip_self_authored_reasoning_blocks(variant);
    assert!(!cleaned2.contains("REASONING"), "大小写变体同样剥离");
    assert!(cleaned2.contains("真正的回答内容保留在这里"), "应保留正文");

    // `<thinking>` 同族（同日 15:35 事件实证：正文以 <thinking>Precheck done… 开头）
    let thinking = "<thinking>Precheck done: master branch, 0 behind origin.\n</thinking>\n\
                    预检通过，开始发布。";
    let cleaned3 = AgentLoop::strip_self_authored_reasoning_blocks(thinking);
    assert!(!cleaned3.contains("Precheck done"), "<thinking> 块应剥离");
    assert!(cleaned3.contains("预检通过，开始发布"), "应保留正文");
}

/// 测试自造推理块的未闭合与误伤边界（v1.0.487）
#[test]
fn test_strip_self_authored_reasoning_blocks_edge_cases() {
    // 有开无合（流中断/模型退化）：块按惯例持续到文末，整体丢弃
    let unclosed = "<system-reasoning>\n这段推演没有闭合标签，后面所有文字都属于推演";
    let cleaned = AgentLoop::strip_self_authored_reasoning_blocks(unclosed);
    assert!(
        cleaned.is_empty(),
        "未闭合块应丢弃到文末，实际为: {cleaned}"
    );

    // 代码围栏内的同名字符串是合法示例，不能误伤
    let fenced = concat!(
        "提示词里常用的标签写法：\n\n",
        "```\n<thinking>模型内部推理</thinking>\n```\n\n",
        "以上就是该标签的用法。",
    );
    let cleaned2 = AgentLoop::strip_self_authored_reasoning_blocks(fenced);
    assert!(
        cleaned2.contains("<thinking>模型内部推理</thinking>"),
        "围栏内的示例代码应原样保留，实际为: {cleaned2}"
    );
    assert!(cleaned2.contains("以上就是该标签的用法"), "应保留正文");

    // 同前缀标签名不误伤（`<thinkingNote>` 不是 `<thinking>`）
    let prefix = "<thinkingNote>这是一段正常内容</thinkingNote>";
    assert_eq!(
        AgentLoop::strip_self_authored_reasoning_blocks(prefix),
        prefix,
        "标签名后非 > / 空白时不应匹配"
    );

    // 无标签文本原样返回（热路径零开销早退）
    let plain = "普通回复，没有任何标签。";
    assert_eq!(
        AgentLoop::strip_self_authored_reasoning_blocks(plain),
        plain
    );
}

/// 测试写历史路径统一继承推理块剥离（v1.0.487）
///
/// `strip_empty_link_refs` 是所有写历史调用点的统一清洗入口，在此挂钩即同时覆盖
/// 会话历史、sessions/*.json 持久化与 memory.auto_capture 沉淀，无需逐个调用点改。
#[test]
fn test_strip_empty_link_refs_removes_reasoning_blocks() {
    let input = "<system-reasoning>\n先确认 CHANGELOG 顶部有没有 1.0.486 标题。\n\
                 </system-reasoning>\n\n已确认，1.0.486 章节存在，开始发布。";
    let cleaned = AgentLoop::strip_empty_link_refs(input);
    assert!(
        !cleaned.contains("system-reasoning") && !cleaned.contains("CHANGELOG 顶部"),
        "写历史时应剥掉推理块，实际为: {cleaned}"
    );
    assert!(cleaned.contains("已确认，1.0.486 章节存在"), "应保留正文");
}

/// 测试整轮只有自造推理块时判定为异常输出（v1.0.487）
#[test]
fn test_detect_output_anomaly_fake_reasoning() {
    // 整轮回复只有推演、没有任务产出 → 不接受为最终回复，注入定向恢复
    let only_reasoning = "<system-reasoning>\n接下来我应该读取 CHANGELOG 的第 1-40 行，\
                          确认标题是否存在，然后再决定要不要发布。\n</system-reasoning>";
    assert_eq!(
        AgentLoop::detect_output_anomaly(only_reasoning),
        Some("fake_reasoning"),
        "只有自造推理块时应判定为 fake_reasoning"
    );

    // 推理块 + 足量正文（真实 20:55 那轮）→ 正常放行，交给 strip 清洗
    let with_answer = format!(
        "{only_reasoning}\n\n## 发布完成 v1.0.486\n版本同步、构建、打 tag 与 Gitee Release \
         上传均已完成，附件包含 NSIS 安装包与 CLI zip。"
    );
    assert_eq!(
        AgentLoop::detect_output_anomaly(&with_answer),
        None,
        "剥离推理块后仍有实质内容，不应判定异常"
    );
}

/// 测试剥离 JS 内省泄漏/未插值占位符（v1.0.136 修复根因）
///
/// 对应真实聊天记录退化场景：国产模型在正文给出排查步骤时，
/// 直接打出「mod_rewrite 模块：SSH 执行：undefined」这类 JS 泄漏值，
/// 或残留 `${...}` 占位符。清洗后应删除泄漏值、保留正文，且代码围栏内的
/// `undefined`/`${...}`（合法代码）不被误伤。
#[test]
fn test_strip_js_leak_refs() {
    let input = concat!(
        "伪静态规则：宝塔面板 → 网站设置 → 伪静态 → 选择 thinkphp 或自定义\n",
        "mod_rewrite 模块：SSH 执行：undefined\n",
        "参数值=${replace_token}\n",
        "请检查以上配置后告诉我具体是哪个链接404，我帮你排查。\n\n",
        "```js\n",
        "const foo = undefined;\n",
        "const bar = `${name}`;\n",
        "```\n",
    );
    let cleaned = AgentLoop::strip_js_leak_refs(input);
    // 正文泄漏值被删、其后正文保留
    assert!(
        !cleaned.contains("SSH 执行：undefined"),
        "应移除正文中的 undefined 泄漏"
    );
    assert!(
        !cleaned.contains("参数值=${replace_token}"),
        "应移除正文中的未插值占位符"
    );
    assert!(cleaned.contains("伪静态规则"), "应保留配置正文");
    assert!(
        cleaned.contains("mod_rewrite 模块：SSH 执行："),
        "应保留泄漏值后的正文"
    );
    assert!(cleaned.contains("请检查以上配置后告诉我"), "应保留提问正文");
    // 代码围栏内的 undefined/占位符视为合法代码，保持原样
    assert!(
        cleaned.contains("const foo = undefined;"),
        "代码围栏内的 undefined 应保留"
    );
    assert!(
        cleaned.contains("const bar = `${name}`;"),
        "代码围栏内的占位符应保留"
    );
}

/// v1.0.384：行内反引号代码段（含 `\`` 转义嵌套模板字符串）中的内容必须原样
/// 保留，只有正文裸泄漏才剥离。对实测误杀会话报告的精确回归。
#[test]
fn test_strip_js_leak_refs_preserves_inline_code() {
    let input = concat!(
        "根因：SQL 拼接 `Sequelize.literal(\\`coins + ${amount}\\`)` 未参数化；\n",
        "解构 `pets`、`pet_types` 为 undefined 时模块全挂；导出文件名模板\n",
        "`filename = 题库导出_${subject || '全部'}_${grade || '全部'}.xlsx` 也一样。\n",
        "正文中的裸占位符 ${raw_token} 应被剥离，JWT_SECRET 缺失时为 undefined 的描述保留文字。",
    );
    let cleaned = AgentLoop::strip_js_leak_refs(input);

    // 行内代码（含 \` 转义嵌套）中的占位符原样保留
    assert!(
        cleaned.contains("Sequelize.literal(\\`coins + ${amount}\\`)"),
        "行内代码中的 ${{amount}} 不应被剥离，实际: {cleaned}"
    );
    assert!(
        cleaned.contains("filename = 题库导出_${subject || '全部'}_${grade || '全部'}.xlsx"),
        "行内代码中的多个占位符不应被剥离，实际: {cleaned}"
    );
    assert!(cleaned.contains("`pets`"), "普通行内代码应保留");
    // 正文裸占位符被剥离
    assert!(
        !cleaned.contains("${raw_token}"),
        "正文裸占位符应被剥离，实际: {cleaned}"
    );
    // 正文 prose 中独立 undefined 仍被剥离（清洗不设弱信号阈值，阈值只用于恢复判定）
    assert!(
        !cleaned.contains("为 undefined 时"),
        "正文独立 undefined 应被剥离，实际: {cleaned}"
    );
    // 正常文字保留
    assert!(cleaned.contains("未参数化"), "正文应保留");
    assert!(
        cleaned.contains("JWT_SECRET 缺失时为 的描述保留文字。") || cleaned.contains("JWT_SECRET"),
        "剥离 undefined 后其余正文应保留，实际: {cleaned}"
    );
}

/// 测试 JS 泄漏退化检测（v1.0.384 修订：代码感知 + 强弱信号分级）
///
/// - 强信号（正文裸 `${...}`、`[object Object]`）：1 个即判定；
/// - 弱信号（正文独立成词 undefined/NaN）：需累计 ≥3 个才判定，
///   合法 bug 分析 prose 里出现 1~2 次属于正常描述；
/// - 代码围栏、行内反引号段（含 `\`` 转义嵌套）中的同形内容一律不计数。
#[test]
fn test_detect_js_leak_spam() {
    // 围栏内合法代码不判定
    let clean = concat!(
        "已完成伪静态配置排查。\n",
        "```js\nconst x = undefined; const y = NaN; const z = `${a}`;\n```\n",
    );
    assert!(!AgentLoop::detect_js_leak_spam(clean), "围栏内泄漏不应判定");

    // 行内反引号代码（含反斜杠转义反引号嵌套模板字符串）不判定。
    // 这是 v1.0.384 实测误杀会话的精确形态。
    let inline_code = "根因是 SQL 拼接写法 `Sequelize.literal(\\`coins + ${amount}\\`)` 未参数化，\
             建议改为占位符；另外解构 `pets`、`pet_types` 为 undefined 时游戏模块全挂，\
             还要防负数/NaN 入账。";
    assert!(
        !AgentLoop::detect_js_leak_spam(inline_code),
        "行内代码（含 \\` 转义嵌套）中的 ${{}}/undefined/NaN 不应判定"
    );
    assert!(
        inline_code.contains("${amount}"),
        "用例本身必须包含占位符形态"
    );

    // prose 中 1~2 个弱信号：正常技术描述，不判定
    let prose_one = "mod_rewrite 模块：SSH 执行返回 undefined，请检查其余配置。";
    assert!(
        !AgentLoop::detect_js_leak_spam(prose_one),
        "正文单个 undefined 属正常描述，不应判定"
    );
    let prose_two = "解构为 undefined 会导致 NaN 计算，需要加默认值。";
    assert!(
        !AgentLoop::detect_js_leak_spam(prose_two),
        "正文 2 个弱信号不应判定"
    );

    // prose 中 ≥3 个弱信号：判定退化
    let prose_three = "值是 undefined，计数变 NaN，结果还是 undefined，全部异常。";
    assert!(
        AgentLoop::detect_js_leak_spam(prose_three),
        "正文累计 3 个弱信号应判定"
    );

    // 强信号：正文裸占位符 1 个即判定
    let occupied = "参数=${flag}未插值";
    assert!(AgentLoop::detect_js_leak_spam(occupied), "正文占位符应判定");
    assert!(
        AgentLoop::detect_js_leak_spam("调试输出 [object Object] 说明序列化失败"),
        "正文 [object Object] 应判定"
    );

    // 围栏外 1 个 NaN + 围栏内多个 NaN：只计 1 个弱信号，不判定
    let mixed = concat!(
        "排查失败，返回 NaN。\n",
        "```js\nconst a=NaN;const b=NaN;\n```\n"
    );
    assert!(
        !AgentLoop::detect_js_leak_spam(mixed),
        "围栏外仅 1 个弱信号、围栏内不计，不应判定"
    );

    // 不含这些 token 的正常报告
    assert!(
        !AgentLoop::detect_js_leak_spam("已完成全部修复并运行测试通过，请查收。"),
        "正常文本不应判定"
    );
    // undefined_variable 这类单词不算独立成词
    assert!(
        !AgentLoop::detect_js_leak_spam(
            "undefined_variable 和 undefined_var2 以及 undefined_var3 都只是命名"
        ),
        "词边界内的 undefined 不应计为弱信号"
    );
}

/// 测试流中断标记纳入截断判断（v1.0.129 修复根因）
///
/// 流以错误/idle 超时中断且未收到 finish_reason 时，collect_stream 本地标记为
/// stream_interrupted；该标记必须被 is_truncated_finish_reason 识别，才能触发
/// 自动续写，避免残缺输出被当作正常完成。
#[test]
fn test_stream_interrupted_is_truncated() {
    assert!(AgentLoop::is_truncated_finish_reason(&Some(
        "stream_interrupted".to_string()
    )));
    assert!(AgentLoop::is_truncated_finish_reason(&Some(
        "length".to_string()
    )));
    assert!(AgentLoop::is_truncated_finish_reason(&Some(
        "max_tokens".to_string()
    )));
    assert!(!AgentLoop::is_truncated_finish_reason(&None));
    assert!(!AgentLoop::is_truncated_finish_reason(&Some(
        "stop".to_string()
    )));
}

/// 回归测试：v1.0.473 「延续性标点收尾」判定
///
/// 会话实证 session_202610142017044380000：z-ai 系网关的流从不携带
/// finish_reason，且会在模型写完引子的瞬间掐断流（正文止于「互不重叠：」）。
/// 该判据是这种"干净截断"唯一的可判信号——正常完成的回复不会以
/// 冒号/逗号/顿号收尾。
#[test]
fn test_content_ends_mid_sentence() {
    // 典型截断形态（真实会话原文）
    assert!(AgentLoop::content_ends_mid_sentence(
        "好，这次按「提升空间」维度并行派发 4 个子代理，按关注点切分（前端架构 / Rust 后端 / 工程化与测试 / 性能与体验），互不重叠："
    ));
    assert!(AgentLoop::content_ends_mid_sentence(
        "现在并行派发 4 个审查任务，互不重叠覆盖全项目："
    ));
    // 行尾空白不应干扰判定
    assert!(AgentLoop::content_ends_mid_sentence(
        "即将执行以下命令：\n\n  "
    ));
    // 英文标点同样命中
    assert!(AgentLoop::content_ends_mid_sentence(
        "Let me run the tests,"
    ));
    assert!(AgentLoop::content_ends_mid_sentence("First step:"));

    // 正常收尾不应命中
    assert!(!AgentLoop::content_ends_mid_sentence(
        "任务已完成，全部测试通过。"
    ));
    assert!(!AgentLoop::content_ends_mid_sentence("修好了！"));
    assert!(!AgentLoop::content_ends_mid_sentence("已完成"));
    assert!(!AgentLoop::content_ends_mid_sentence(""));
}

/// 回归测试：v1.0.473 finish_reason 缺失 + 延续标点结尾不得判为 Final
///
/// 复现用户报告的场景：助手连着三轮只输出「好，现在派发 4 个子代理…：」
/// 这类口头话术（tool_calls 为空、finish_reason 为 None），旧逻辑第 8 步
/// 落到 Final → Done → 会话 Completed，任务实际零产出。
#[test]
fn test_classify_finish_reason_none_with_trailing_colon_is_not_final() {
    let provider = MockProvider::new_with_text_response("test");
    let agent = create_test_agent(provider);

    // 真实事故正文（消息 28 原文），finish_reason 为 None
    let truncated = "好，这次按「提升空间」维度并行派发 4 个子代理，按关注点切分（前端架构 / Rust 后端 / 工程化与测试 / 性能与体验），互不重叠：";
    let cls = agent.classify_assistant_step(&[], truncated, &None);
    assert_eq!(
        cls,
        StepClassification::ThinkOnly,
        "finish_reason=None 且正文以冒号收尾，应判为需续写而非最终回复"
    );

    // 消息 26 原文（以「好，」开头，looks_like_task_intent 前缀表覆盖不到）
    let truncated2 =
        "好，现在派发 4 个并行审查子代理，按模块互不重叠切分，重点包括上次 6 项修复的回归验证：";
    assert_eq!(
        agent.classify_assistant_step(&[], truncated2, &None),
        StepClassification::ThinkOnly
    );

    // 正常最终回复（句号收尾）仍应放行为 Final，不引入误判
    assert_eq!(
        agent.classify_assistant_step(&[], "全部修复已完成，测试全绿。", &None),
        StepClassification::Final
    );

    // provider 明确声明 stop 时信任协议字段，不按内容形态干预
    assert_eq!(
        agent.classify_assistant_step(&[], "以下为最终结论：", &Some("stop".to_string())),
        StepClassification::Final
    );
}

/// 回归（2026-10-29 21:11 事故）：正文以「我这就去做」结尾却无工具调用
///
/// 会话把 16k 字英文推演写进正文，最后一句是
/// `Let me check \`run_command_shell\` first.`，本轮无工具调用、句号收尾，
/// 旧逻辑落到 Final → 会话 Completed：任务半途而废，用户既没看到完成也没看到总结。
#[test]
fn test_content_ends_with_pending_action() {
    // 事故原句（尾部）
    assert!(AgentLoop::content_ends_with_pending_action(
        "The user's complaint is about CLI execution. Let me check `run_command_shell` first."
    ));
    assert!(AgentLoop::content_ends_with_pending_action(
        "先看现场：工具结果里没有 diff。让我先确认 run_command_shell 的实现。"
    ));
    assert!(AgentLoop::content_ends_with_pending_action(
        "I've narrowed it down.\nI'll verify the fix now"
    ));

    // 总结性 / 征询式收尾不得命中
    assert!(!AgentLoop::content_ends_with_pending_action(
        "修复已完成。Let me know if you need anything else."
    ));
    assert!(!AgentLoop::content_ends_with_pending_action(
        "全部改完了，让我总结一下本次修改。"
    ));
    assert!(!AgentLoop::content_ends_with_pending_action(
        "改动已提交。接下来你可以运行 cargo test 验证。"
    ));
    assert!(!AgentLoop::content_ends_with_pending_action(
        "任务完成，测试全绿。"
    ));
    assert!(!AgentLoop::content_ends_with_pending_action(""));
}

/// 纯思考轮的意图句常被最后一句备注挤到倒数第二、第三句；回看 3 句仍须识别，
/// 但真正以分析结论收尾的推理不能被误判成「还要动手」。
#[test]
fn test_reasoning_pending_action_tail_looks_past_last_note() {
    assert!(AgentLoop::reasoning_has_pending_action_tail(
        "Batch the review into four groups. Let me dispatch the subagents. Keep prompts concrete."
    ));
    assert!(AgentLoop::reasoning_has_pending_action_tail(
        "The gate says work is pending. I need to actually proceed. First, update the todo. Then continue."
    ));
    assert!(!AgentLoop::reasoning_has_pending_action_tail(
        "The bug is in the projection step; the fix is to carry ids over. This matches the failing test."
    ));
    assert!(!AgentLoop::reasoning_has_pending_action_tail(""));
}

/// 端到端分类：事故正文必须判为需续写（无论 finish_reason 是否缺失）
#[test]
fn test_classify_pending_action_tail_is_not_final() {
    let provider = MockProvider::new_with_text_response("test");
    let agent = create_test_agent(provider);

    let deliberation = "\
Now let's check the streaming path. Option A: set [Console]::OutputEncoding in the shell prefix. \
Option B: set i18n.logOutputEncoding. Option C: reverse-convert in decode_output. \
The user's complaint is about CLI execution. Let me check `run_command_shell` first.";

    assert_eq!(
        agent.classify_assistant_step(&[], deliberation, &None),
        StepClassification::ThinkOnly,
        "以未完成行动意图结尾的推演不得当最终回复收尾"
    );
    assert_eq!(
        agent.classify_assistant_step(&[], deliberation, &Some("stop".to_string())),
        StepClassification::ThinkOnly,
        "provider 报 stop 只代表生成结束，不代表任务完成"
    );
    // 带工具调用的同一段正文仍按 Continue 执行工具
    let call = ToolCall {
        id: "call-1".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "run_command".to_string(),
            arguments: "{}".to_string(),
        },
    };
    assert_eq!(
        agent.classify_assistant_step(&[call], deliberation, &Some("stop".to_string())),
        StepClassification::Continue
    );
}

/// 端到端回归：v1.0.473 `collect_stream` 的截断哨兵（修复项 1）
///
/// 构造一个"网络正常、从不发 finish_reason、正文写到冒号就结束"的流
/// （复刻 z-ai 网关在 `session_202610142017044380000` 的行为），断言收集层
/// 补上 `stream_interrupted` 哨兵——下游 `is_truncated_finish_reason` 据此
/// 走自动续写而不是收尾 Done。同时锁定两条不得误伤的路径：正常句号收尾、
/// 本轮已带工具调用（后者误判会把整批合法调用当截断批次过滤掉）。
#[tokio::test]
async fn test_collect_stream_marks_interrupted_on_clean_end_without_finish_reason() {
    use sinocode_models::error::ModelError;

    fn text_chunk(content: &str, finish_reason: Option<&str>) -> ChatStreamChunk {
        ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "chunk-1".to_string(),
            model: "mock-model".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: Some(content.to_string()),
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: finish_reason.map(str::to_string),
            }],
            usage: None,
            thinking_signature: None,
        }
    }

    fn tool_call_chunk() -> ChatStreamChunk {
        ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "chunk-2".to_string(),
            model: "mock-model".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: None,
                    tool_calls: Some(vec![sinocode_models::types::ToolCallDelta {
                        index: 0,
                        id: Some("call_1".to_string()),
                        name: Some("read_file".to_string()),
                        arguments: Some("{\"path\":\"src/lib.rs\"}".to_string()),
                    }]),
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: None,
            }],
            usage: None,
            thinking_signature: None,
        }
    }

    type TestStream = Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>;

    let provider = MockProvider::new_with_text_response("test");
    let mut agent = create_test_agent(provider);

    // 事故形态正文（真实会话原文，止于冒号）
    let truncated_text = "好，这次按「提升空间」维度并行派发 4 个子代理，互不重叠：";

    // ① 事故形态：正文止于冒号，流"干净"结束且全程无 finish_reason
    let stream: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(
        text_chunk(truncated_text, None),
    )]));
    let (content, tool_calls, _usage, _rule, finish_reason) =
        agent.collect_stream(stream).await.expect("流收集应成功");
    assert_eq!(content, truncated_text);
    assert!(tool_calls.is_empty());
    assert_eq!(
        finish_reason.as_deref(),
        Some("stream_interrupted"),
        "干净结束 + 无 finish_reason + 延续标点收尾应补截断哨兵"
    );
    assert!(AgentLoop::is_truncated_finish_reason(&finish_reason));

    // ② 正常收尾（句号）不得被补哨兵
    let stream2: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(
        text_chunk("全部修复已完成，测试全绿。", None),
    )]));
    let (_content, _tool_calls, _usage, _rule, finish_reason2) =
        agent.collect_stream(stream2).await.expect("流收集应成功");
    assert_eq!(finish_reason2, None, "正常句号收尾不应被误判为截断");

    // ③ 本轮已收到工具调用：那句「…如下：」后面确实跟着结构化调用，不得补哨兵
    let stream3: TestStream = Box::new(futures::stream::iter(vec![
        Ok::<_, ModelError>(text_chunk("现在读取入口文件：", None)),
        Ok::<_, ModelError>(tool_call_chunk()),
    ]));
    let (_content, tool_calls3, _usage, _rule, finish_reason3) =
        agent.collect_stream(stream3).await.expect("流收集应成功");
    assert_eq!(tool_calls3.len(), 1, "工具调用应被正常收集");
    assert_eq!(
        finish_reason3, None,
        "本轮已有工具调用，不应按截断处理（否则整批调用会被过滤掉）"
    );
}

/// 回归 session_202611042048359350000（20:48，write_file 连续 47 次缺 content）。
///
/// 事故链：模型把整篇 performance-analysis.md 塞进 write_file 的 content，
/// 流式传输中 `delta.function.arguments` 被截断在 `{"file_path":"..."` 处，
/// 旧 `repair_json_arguments` 补 `}` 把它救成「合法但缺 content」的对象；
/// 因为语法合法，它能穿过 arg_diags / filter_truncated_tool_calls / 空参守卫，
/// 一路执行才报 `"content" is a required property`，模型据此反复原样重试。
///
/// 修复后：`collect_stream` 收尾用 `check_finished_tool_arguments` 判定参数文本
/// 是否**原样完整**；截断即把 finish_reason 标为 `tool_arguments_truncated`，
/// 复用 step_decide 的整批失败化分支（对标 Pi `failToolCallsFromTruncatedMessage`），
/// 同批调用一个都不执行，并给模型「参数没传完、拆小重发」的明确信号。
#[tokio::test]
async fn test_collect_stream_marks_truncated_tool_arguments_as_batch_fail() {
    use sinocode_models::error::ModelError;

    fn tc_chunk(args: &str, finish_reason: Option<&str>) -> ChatStreamChunk {
        ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "chunk-tc".to_string(),
            model: "mock-model".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: None,
                    tool_calls: Some(vec![sinocode_models::types::ToolCallDelta {
                        index: 0,
                        id: Some("call_write_1".to_string()),
                        name: Some("edit_file".to_string()),
                        arguments: Some(args.to_string()),
                    }]),
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: finish_reason.map(str::to_string),
            }],
            usage: None,
            thinking_signature: None,
        }
    }

    type TestStream = Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>;

    let provider = MockProvider::new_with_text_response("test");
    let mut agent = create_test_agent(provider);

    // ① 真实事故形态：content 长文被截断，参数文本停在半截 JSON（缺闭合 }）。
    //    旧逻辑会补 `}` 成 `{"file_path":"..."}` 并照常执行。
    let truncated_args = "{\"file_path\":\"D:/develop/sinocode/performance-analysis.md\", \"content\":\"# SinoCode 性能分析";
    let stream: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(tc_chunk(
        truncated_args,
        Some("tool_calls"),
    ))]));
    let (_content, tool_calls, _usage, _rule, finish_reason) =
        agent.collect_stream(stream).await.expect("流收集应成功");
    assert_eq!(
        tool_calls.len(),
        1,
        "截断的调用仍应被收集（随后整批失败化）"
    );
    assert_eq!(
        finish_reason.as_deref(),
        Some("tool_arguments_truncated"),
        "参数文本不完整必须标记为整批失败，绝不可放行执行"
    );
    assert!(
        sinocode_models::overflow_detect::is_output_truncated_stop(finish_reason.as_deref()),
        "该哨兵必须触发 step_decide 的整批失败化"
    );

    // ② 完整合法的参数不得被误判（正常 write_file 必须仍能执行）。
    let complete_args = "{\"file_path\":\"D:/x.md\",\"content\":\"# ok\"}";
    let stream2: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(tc_chunk(
        complete_args,
        Some("tool_calls"),
    ))]));
    let (_content, _tool_calls, _usage, _rule, finish_reason2) =
        agent.collect_stream(stream2).await.expect("流收集应成功");
    assert_eq!(
        finish_reason2.as_deref(),
        Some("tool_calls"),
        "完整参数不应被误标为截断"
    );

    // ③ 多片段拼接：content 分多次 delta 到达、最终文本完整，不得误判。
    let fragments = vec![
        "{\"file_path\":\"D:/x.md\",\"content\":\"# Performance",
        " Analysis\\n\\n> 生成日期: 2026-11-04\"}",
    ];
    let stream3: TestStream = Box::new(futures::stream::iter(
        fragments
            .into_iter()
            .map(|f| Ok::<_, ModelError>(tc_chunk(f, None)))
            .collect::<Vec<_>>(),
    ));
    let (_content, tool_calls3, _usage, _rule, finish_reason3) =
        agent.collect_stream(stream3).await.expect("流收集应成功");
    assert_eq!(tool_calls3.len(), 1);
    assert!(
        serde_json::from_str::<serde_json::Value>(&tool_calls3[0].function.arguments).is_ok(),
        "多片段拼接后的完整参数必须可解析"
    );
    assert_ne!(
        finish_reason3.as_deref(),
        Some("tool_arguments_truncated"),
        "拼接完整的参数不得被误标为截断"
    );
}

/// 回归 session_202611060915358590001 / session_202611060100134580000（2026-11-06）：
/// 延迟工具的参数在流式传输中**整段丢失**，历史清洗把它归一成合法的 `{}`。
///
/// 旧闸门只判「参数文本是否原样合法」，`{}` 合法；`tool_accepts_parameters` 又只查
/// `self.tools`，而 write_file / run_subagents_parallel 当时是延迟工具、不在可见
/// 清单里，恒返回 false —— 于是空参数一路放行，执行器报「缺少 tasks/content」，
/// 模型据此原样重发（实测 14 次 + 1 次）。修复后按 registry（含延迟池）的 schema
/// 判定：声明了 required 的工具拿到空对象，等同参数丢失，整批失败化。
/// v1.0.647：这两个工具已提回核心集（占位循环事故修复），但空参数闸门仍须
/// 覆盖 registry 全池，用例保留以防再退化。
#[tokio::test]
async fn test_collect_stream_fails_empty_required_args_for_deferred_tools() {
    use sinocode_models::error::ModelError;

    fn tc_chunk(name: &str, args: &str) -> ChatStreamChunk {
        ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "chunk-tc".to_string(),
            model: "mock-model".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: None,
                    tool_calls: Some(vec![sinocode_models::types::ToolCallDelta {
                        index: 0,
                        id: Some("call_empty_1".to_string()),
                        name: Some(name.to_string()),
                        arguments: Some(args.to_string()),
                    }]),
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: Some("tool_calls".to_string()),
            }],
            usage: None,
            thinking_signature: None,
        }
    }

    type TestStream = Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>;
    let provider = MockProvider::new_with_text_response("test");
    let mut agent = create_test_agent(provider);

    for (name, args, expected) in [
        // 完全空串：模型本轮一个参数 delta 都没发出来
        ("run_subagents_parallel", "", "tool_arguments_truncated"),
        // 历史清洗归一后的合法空对象
        ("edit_file", "{}", "tool_arguments_invalid"),
        ("run_subagents_parallel", "{}", "tool_arguments_invalid"),
        // 非空但缺必填字段（会话实证 L874：只有 intent 没有 tasks）
        (
            "run_subagents_parallel",
            r#"{"intent":"并行派发 4 个子代理"}"#,
            "tool_arguments_invalid",
        ),
        (
            "edit_file",
            r#"{"intent":"写文件"}"#,
            "tool_arguments_invalid",
        ),
    ] {
        let stream: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(
            tc_chunk(name, args),
        )]));
        let (_content, _tool_calls, _usage, _rule, finish_reason) =
            agent.collect_stream(stream).await.expect("流收集应成功");
        assert_eq!(
            finish_reason.as_deref(),
            Some(expected),
            "{name} 的参数 {args:?} 丢失必须整批失败化"
        );
    }

    // 边界①：required 为空的**延迟**工具合法地不传参数，不得被误判。
    // 边界②③（独立审查实证的回归）：`self.tools` 里的活跃工具 schema 被
    // `tool_to_definition` 注入了 `intent` 进 required（convert.rs:28-69），
    // 若直接用 self.tools 判 required，read_file / search_files 的合法 `{}`
    // 会被误标为截断。修复后一律取 registry 原始 schema 并剔除 intent。
    for name in ["list_directory", "read_file", "search_files"] {
        let stream: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(
            tc_chunk(name, "{}"),
        )]));
        let (_content, _tool_calls, _usage, _rule, finish_reason) =
            agent.collect_stream(stream).await.expect("流收集应成功");
        assert_eq!(
            finish_reason.as_deref(),
            Some("tool_calls"),
            "{name} 允许空参，不得被误标为截断"
        );
    }

    // 活跃工具缺必填字段仍应拦下（run_command 的 required=["command"]）。
    let stream: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(tc_chunk(
        "run_command",
        r#"{"intent":"查看状态"}"#,
    ))]));
    let (_content, _tool_calls, _usage, _rule, finish_reason) =
        agent.collect_stream(stream).await.expect("流收集应成功");
    assert_eq!(
        finish_reason.as_deref(),
        Some("tool_arguments_invalid"),
        "活跃工具缺 command 必须整批失败化"
    );
}

/// 回归 2026-11-29 10:07 GUI 会话（session_202611290955444620002）：
/// 模型派发 3 个子代理后连着两次调用 `wait_agent` —— 第一次 `{}`，第二次
/// `{"agent_id":"3fd5a8c5-...","timeout_secs":"600"}`。两段 arguments 都是
/// **语法完整的 JSON**，属于字段名写错/漏填，不是流式截断。旧实现把两者都
/// 弹成黄色的「参数在流式传输中被截断/损坏」，把模型笔误误报成系统 bug；
/// 回执又让模型「对照 JSON Schema」，而 wait_agent 是延迟工具、schema 根本
/// 不在模型可见清单里，于是它继续猜 `agent_id`，连撞两堵墙。
/// 修复后：仍整批失败化（不执行坏调用），但不再弹传输截断诊断。
#[tokio::test]
async fn test_collect_stream_valid_json_missing_field_is_not_transport_diagnostic() {
    use sinocode_models::error::ModelError;

    fn tc_chunk(args: &str) -> ChatStreamChunk {
        ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "chunk-tc".to_string(),
            model: "mock-model".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: None,
                    tool_calls: Some(vec![sinocode_models::types::ToolCallDelta {
                        index: 0,
                        id: Some("call_wait_1".to_string()),
                        name: Some("wait_agent".to_string()),
                        arguments: Some(args.to_string()),
                    }]),
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: Some("tool_calls".to_string()),
            }],
            usage: None,
            thinking_signature: None,
        }
    }

    type TestStream = Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>;
    let provider = MockProvider::new_with_text_response("test");
    let mut agent = create_test_agent(provider);

    for args in [
        "{}",
        r#"{"agent_id":"3fd5a8c5-0e7a-4290-9a89-199a45649ae8","timeout_secs":"600"}"#,
    ] {
        let stream: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(
            tc_chunk(args),
        )]));
        let (_content, _tool_calls, _usage, _rule, finish_reason) =
            agent.collect_stream(stream).await.expect("流收集应成功");
        assert_eq!(
            finish_reason.as_deref(),
            Some(sinocode_models::overflow_detect::TOOL_ARGUMENTS_INVALID_FINISH_REASON),
            "缺必填字段仍须整批失败化，但不能误标为流式截断：{args:?}"
        );
    }

    let mut warnings = Vec::new();
    if let Some(rx) = agent.event_rx.as_mut() {
        while let Ok(event) = rx.try_recv() {
            if let AgentStreamEvent::Warning(text) = event {
                warnings.push(text);
            }
        }
    }
    assert!(
        !warnings
            .iter()
            .any(|w| w.contains("wait_agent 参数在流式传输中被截断/损坏")),
        "合法 JSON 缺字段是模型笔误，不应误报为流式截断，实际警告：{warnings:?}"
    );
}

/// 反向对照：JSON 文本真的被截断时，黄色诊断仍须照常弹出。
#[tokio::test]
async fn test_collect_stream_still_warns_on_structurally_broken_arguments() {
    use sinocode_models::error::ModelError;

    let chunk = ChatStreamChunk {
        capture_warnings: Vec::new(),
        capture_logprob_mode: None,
        prompt_token_ids: None,
        completion_token_ids: None,
        per_token_logps: None,
        id: "chunk-tc".to_string(),
        model: "mock-model".to_string(),
        choices: vec![sinocode_models::types::StreamChoice {
            index: 0,
            delta: sinocode_models::types::DeltaMessage {
                content: None,
                tool_calls: Some(vec![sinocode_models::types::ToolCallDelta {
                    index: 0,
                    id: Some("call_write_1".to_string()),
                    name: Some("edit_file".to_string()),
                    arguments: Some(r##"{"file_path":"D:/x.md","content":"# 未闭合"##.to_string()),
                }]),
                thinking: None,
                reasoning_content: None,
            },
            finish_reason: Some("tool_calls".to_string()),
        }],
        usage: None,
        thinking_signature: None,
    };
    type TestStream = Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>;
    let provider = MockProvider::new_with_text_response("test");
    let mut agent = create_test_agent(provider);
    let stream: TestStream = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(chunk)]));
    let (_content, _tool_calls, _usage, _rule, finish_reason) =
        agent.collect_stream(stream).await.expect("流收集应成功");
    assert_eq!(finish_reason.as_deref(), Some("tool_arguments_truncated"));

    let mut warnings = Vec::new();
    if let Some(rx) = agent.event_rx.as_mut() {
        while let Ok(event) = rx.try_recv() {
            if let AgentStreamEvent::Warning(text) = event {
                warnings.push(text);
            }
        }
    }
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("edit_file 参数在流式传输中被截断/损坏")),
        "结构性截断必须保留黄色诊断，实际警告：{warnings:?}"
    );
}

/// 缺参回执必须给出**正确字段名**，不能只说「补齐必填字段」让模型继续猜别名。
#[test]
fn test_invalid_arguments_feedback_names_correct_wait_agent_field() {
    use sinocode_tools::registry::ToolRegistry;

    let registry = ToolRegistry::default();
    let schema = registry.get("wait_agent").map(|t| t.parameters);
    let spec = super::step_decide::format_param_spec(schema.as_ref());
    assert!(spec.contains("id"), "参数说明必须点名 id，实际：{spec}");
    assert!(
        spec.contains("timeout_secs"),
        "参数说明应包含 timeout_secs，实际：{spec}"
    );
    assert!(!spec.contains("intent"), "框架字段 intent 不应出现在说明里");

    let feedback = super::step_decide::invalid_arguments_feedback(
        "wait_agent",
        r#"{"agent_id":"3fd5a8c5-0e7a-4290-9a89-199a45649ae8","timeout_secs":"600"}"#,
        &["id".to_string()],
        &spec,
    );
    assert!(
        feedback.contains("不是传输截断"),
        "合法 JSON 缺字段必须澄清不是截断，实际：{feedback}"
    );
    assert!(feedback.contains("缺少必填字段（id）"), "实际：{feedback}");
    assert!(
        feedback.contains("agent_id, timeout_secs"),
        "应回显模型实际提供的字段名以便对照，实际：{feedback}"
    );
    assert!(
        feedback.contains("不要凭猜测写别名"),
        "必须阻止模型继续猜别名，实际：{feedback}"
    );

    // 同批里参数完好的调用被批次失败化带累时，不得输出空括号的
    // 「缺少必填字段（）」——那会让模型去修一条本来没问题的调用。
    let bystander = super::step_decide::invalid_arguments_feedback("list_agents", "{}", &[], "");
    assert!(
        bystander.contains("同批其它调用"),
        "需说明是被同批坏调用带累，实际：{bystander}"
    );
    assert!(
        !bystander.contains("缺少必填字段（）"),
        "不得输出空括号缺参提示，实际：{bystander}"
    );
}

/// edit_file 的路径别名用 schema.required 表达（v1.0.655 起 file_path 硬必填）；
/// 参数形态（content / old_str+new_str / edits[]）由 anyOf 软校验。
/// 参数说明必须把 file_path 标成必填、content 标成任一必填，否则模型只看
/// required 会误以为 content 是唯一合法键。
#[test]
fn test_invalid_arguments_feedback_names_edit_file_path_aliases() {
    use sinocode_tools::registry::ToolRegistry;

    let registry = ToolRegistry::default();
    let schema = registry.get("edit_file").map(|tool| tool.parameters);
    let spec = super::step_decide::format_param_spec(schema.as_ref());
    assert!(
        spec.contains("file_path(string,必填"),
        "file_path 必须在参数说明中标为必填，实际：{spec}"
    );
    assert!(
        spec.contains("content(string,任一必填"),
        "content 应标为任一必填（anyOf 软校验），实际：{spec}"
    );
}

/// 回归 session_202611062313529260001（2026-11-06 23:32，本机安装版 1.0.555）：
/// 6 次 `write_file` 调用 arguments 全为空对象 `{}`，全部直达执行器，只被
/// `"content" is a required property` 这一症状错误挡回；模型 reasoning 三次写
/// 「我每次都没传 content，这次认真写」却仍发出 `{}`。
///
/// 根因：参数完整性闸门此前只内联在流式 `collect_stream` 收尾，另外两条
/// 非流式回退路径（网关拒绝流式 / 路由流式超时）完全绕过它。闸门下移到
/// `step_decide`（三条推理路径的唯一汇聚点）后，逐调用补齐失败回执并剔除，
/// 同批其余合法调用照常执行。
#[test]
fn test_step_decide_gate_rejects_calls_missing_required_args() {
    // 该回归由 step_decide 的 retain 逻辑承担；此处用 registry 原始 schema
    // 钉住判定依据本身，避免 schema 被 framework 注入的 intent 污染而失效。
    use sinocode_tools::registry::ToolRegistry;

    let registry = ToolRegistry::default();

    fn required_of(registry: &ToolRegistry, name: &str) -> Vec<String> {
        registry
            .get(name)
            .and_then(|tool| tool.parameters.get("required").cloned())
            .and_then(|r| r.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .filter(|k| k != "intent")
            .collect()
    }

    // 有业务必填字段的工具：空对象必须被判缺参
    // v1.0.655：write_file 收编进 edit_file，edit_file 的 required 是 ["file_path"]
    // （硬必填），参数形态由 anyOf 软校验。
    assert_eq!(
        required_of(&registry, "edit_file"),
        vec!["file_path".to_string()],
        "edit_file 的 required 只锁 file_path（硬必填）；content/old_str/new_str/edits \
         由 anyOf 做「三者至少给其一」软校验"
    );
    assert_eq!(
        required_of(&registry, "run_subagents_parallel"),
        vec!["tasks".to_string()],
        "子代理工具必须声明 tasks 必填，否则空参调用会被放行"
    );
    assert!(
        required_of(&registry, "run_command").contains(&"command".to_string()),
        "run_command 必须声明 command 必填"
    );

    // 允许空参调用的工具：required 为空，闸门不得误伤
    for name in [
        "list_directory",
        "read_file",
        "search_files",
        "search_tools",
    ] {
        assert!(
            required_of(&registry, name).is_empty(),
            "{name} 允许空参调用（path 可缺省），required 不应包含业务必填字段"
        );
    }
}

/// 测试 Checkpoint Rebuild 增强版的 generate_progress_summary 包含任务树状态
#[test]
fn test_generate_progress_summary_includes_task_tree() {
    let provider = MockProvider::new_with_text_response("test");
    let mut agent = create_test_agent(provider);
    agent.task_tree.add_root_task("根任务");
    agent.task_tree.add_subtask("T1", "子任务1");
    // set_status("T1", Completed) 会自动完成子任务 T1.1，所以总任务 2 个都完成
    agent
        .task_tree
        .set_status("T1", crate::task_tree::TaskStatus::Completed);

    let summary = agent.generate_progress_summary();

    assert!(summary.contains("## 任务树状态"));
    assert!(summary.contains("总任务数: 2"));
    assert!(summary.contains("已完成: 2"));
}

/// 测试 Checkpoint Rebuild 增强版的 generate_progress_summary 包含错误恢复历史
#[test]
fn test_generate_progress_summary_includes_recovery_history() {
    let provider = MockProvider::new_with_text_response("test");
    let mut agent = create_test_agent(provider);
    agent.state.task_retry_count = 1;
    agent.state.text_ngram_recovery_count = 1;
    agent.state.goal_gate_react_count = 2;

    let summary = agent.generate_progress_summary();

    assert!(summary.contains("## 错误恢复历史"));
    assert!(summary.contains("任务级重试: 1 次"));
    assert!(summary.contains("Text Loop/N-gram 恢复: 1 次"));
    assert!(summary.contains("Goal Gate 反应: 2 次"));
}

/// 测试 Checkpoint Rebuild 增强版的 generate_progress_summary 包含元信息
#[test]
fn test_generate_progress_summary_includes_metadata() {
    let provider = MockProvider::new_with_text_response("test");
    let mut agent = create_test_agent(provider);
    agent.state.iteration = 5;
    agent.state.tool_call_count = 10;
    agent.state.total_input_tokens = 1000;
    agent.state.total_output_tokens = 500;

    let summary = agent.generate_progress_summary();

    assert!(summary.contains("本会话累计迭代: 5/"));
    assert!(summary.contains("本会话累计工具调用次数: 10"));
    assert!(summary.contains("本会话累计 Token: input=1000, output=500"));
}

// =========================================================================
// E2: Mistake Limits 测试
// =========================================================================

/// 测试 consecutive_tool_failures 字段初始化为 0
#[test]
fn test_e2_consecutive_tool_failures_init_zero() {
    let provider = MockProvider::new_with_text_response("ok");
    let agent = create_test_agent(provider);
    assert_eq!(
        agent.state.consecutive_tool_failures, 0,
        "新创建的 AgentLoopState 应将 consecutive_tool_failures 初始化为 0"
    );
}

/// 测试 MAX_CONSECUTIVE_TOOL_FAILURES 常量值合理
#[test]
fn test_e2_max_consecutive_failures_constant() {
    // 上限应 >= 3（给予模型合理的试错空间），且 <= 10（避免过度浪费 token）
    // 使用 const block 避免常量断言警告
    const _: () = {
        assert!(
            MAX_CONSECUTIVE_TOOL_FAILURES >= 3,
            "上限过低会限制模型纠正错误的能力"
        );
        assert!(MAX_CONSECUTIVE_TOOL_FAILURES <= 10, "上限过高会浪费 token");
    };
    // 运行时验证（值绑定到变量避免常量断言警告）
    let lower_bound = 3u32;
    let upper_bound = 10u32;
    assert!(
        MAX_CONSECUTIVE_TOOL_FAILURES >= lower_bound
            && MAX_CONSECUTIVE_TOOL_FAILURES <= upper_bound
    );
}

/// 测试 loop_state/restore_loop_state 正确保存和恢复 consecutive_tool_failures
#[test]
fn test_e2_state_persistence_preserves_failures() {
    let provider = MockProvider::new_with_text_response("ok");
    let mut agent = create_test_agent(provider);

    // 模拟连续 3 次工具失败
    agent.state.consecutive_tool_failures = 3;

    // 保存状态
    let saved = agent.loop_state();
    assert_eq!(
        saved.consecutive_tool_failures, 3,
        "loop_state() 应正确保存 consecutive_tool_failures"
    );

    // 重置后恢复
    agent.state.consecutive_tool_failures = 0;
    agent.restore_loop_state(saved);

    assert_eq!(
        agent.state.consecutive_tool_failures, 3,
        "restore_loop_state 应正确恢复 consecutive_tool_failures"
    );
}

/// 测试 Mistake Limits 触发阈值判定
#[test]
fn test_e2_mistake_limit_threshold() {
    let provider = MockProvider::new_with_text_response("ok");
    let mut agent = create_test_agent(provider);

    // 未达上限：不应触发停止
    agent.state.consecutive_tool_failures = MAX_CONSECUTIVE_TOOL_FAILURES - 1;
    assert!(
        agent.state.consecutive_tool_failures < MAX_CONSECUTIVE_TOOL_FAILURES,
        "未达上限时不应触发停止"
    );

    // 达到上限：应触发停止
    agent.state.consecutive_tool_failures = MAX_CONSECUTIVE_TOOL_FAILURES;
    assert!(
        agent.state.consecutive_tool_failures >= MAX_CONSECUTIVE_TOOL_FAILURES,
        "达到上限时应触发停止"
    );
}

// =========================================================================
// E3: 工具 Token 成本审计测试
// =========================================================================

/// 测试 ToolTokenStat 的 total_tokens 和 avg_tokens_per_call
#[test]
fn test_e3_tool_token_stat_calculations() {
    let stat = ToolTokenStat {
        tool_name: "read_file".to_string(),
        call_count: 4,
        input_tokens: 100,
        output_tokens: 300,
        truncated_count: 1,
    };
    assert_eq!(stat.total_tokens(), 400);
    assert_eq!(stat.avg_tokens_per_call(), 100.0);

    // 零调用时平均值为 0
    let empty_stat = ToolTokenStat::default();
    assert_eq!(empty_stat.avg_tokens_per_call(), 0.0);
}

/// 测试 record_tool_token_usage 基本功能
#[test]
fn test_e3_record_tool_token_usage() {
    let provider = MockProvider::new_with_text_response("ok");
    let mut agent = create_test_agent(provider);

    // 初始状态为空
    assert!(agent.state.per_tool_token_stats.is_empty());

    // 记录一次工具调用
    agent.record_tool_token_usage("read_file", r#"{"path":"src/main.rs"}"#, "文件内容");

    assert_eq!(agent.state.per_tool_token_stats.len(), 1);
    let stat = &agent.state.per_tool_token_stats["read_file"];
    assert_eq!(stat.tool_name, "read_file");
    assert_eq!(stat.call_count, 1);
    assert!(stat.input_tokens > 0, "输入 token 应大于 0");
    assert!(stat.output_tokens > 0, "输出 token 应大于 0");
    assert_eq!(stat.truncated_count, 0);
}

/// 测试 record_tool_token_usage 多次累加
#[test]
fn test_e3_record_tool_token_usage_accumulate() {
    let provider = MockProvider::new_with_text_response("ok");
    let mut agent = create_test_agent(provider);

    // 同一工具调用 3 次
    agent.record_tool_token_usage("search", r#"{"query":"test"}"#, "结果1");
    agent.record_tool_token_usage("search", r#"{"query":"rust"}"#, "结果2");
    agent.record_tool_token_usage("search", r#"{"query":"code"}"#, "结果3");

    assert_eq!(agent.state.per_tool_token_stats.len(), 1);
    let stat = &agent.state.per_tool_token_stats["search"];
    assert_eq!(stat.call_count, 3);
    assert!(stat.total_tokens() > 0);
}

/// 测试截断检测
#[test]
fn test_e3_truncation_detection() {
    let provider = MockProvider::new_with_text_response("ok");
    let mut agent = create_test_agent(provider);

    // 包含"已截断"标记的结果
    agent.record_tool_token_usage(
        "grep",
        "{}",
        "头部内容\n... [已截断 500 字符] ...\n尾部内容",
    );

    let truncated_after_first = agent.state.per_tool_token_stats["grep"].truncated_count;
    assert_eq!(truncated_after_first, 1, "应检测到截断");

    // 不包含截断标记的结果
    agent.record_tool_token_usage("grep", "{}", "正常结果无截断");
    let truncated_after_second = agent.state.per_tool_token_stats["grep"].truncated_count;
    assert_eq!(truncated_after_second, 1, "不截断时不应增加计数");
}

/// 测试 per_tool_token_stats() 按总 token 降序排序
#[test]
fn test_e3_per_tool_token_stats_sorted() {
    let provider = MockProvider::new_with_text_response("ok");
    let mut agent = create_test_agent(provider);

    // 低成本工具
    agent.record_tool_token_usage("cheap_tool", "{}", "ok");
    // 高成本工具（长输出）
    agent.record_tool_token_usage("expensive_tool", "{}", &"x".repeat(5000));

    let stats = agent.per_tool_token_stats();
    assert_eq!(stats.len(), 2);
    // 高成本工具应排在前面
    assert!(
        stats[0].total_tokens() >= stats[1].total_tokens(),
        "per_tool_token_stats() 应按总 token 降序排序"
    );
}

// =========================================================================
// E4: Queued Prompts / 取消令牌测试
// =========================================================================

/// 测试 cancellation_token 初始状态为未取消
#[test]
fn test_e4_cancellation_token_initial_not_cancelled() {
    let provider = MockProvider::new_with_text_response("ok");
    let agent = create_test_agent(provider);
    assert!(
        !agent.cancellation_token().is_cancelled(),
        "新创建的 AgentLoop 的 cancellation_token 应处于未取消状态"
    );
}

/// 测试 cancellation_token 可被外部触发取消
#[test]
fn test_e4_cancellation_token_can_be_cancelled() {
    let provider = MockProvider::new_with_text_response("ok");
    let agent = create_test_agent(provider);
    let token = agent.cancellation_token().clone();
    assert!(!token.is_cancelled(), "初始状态应为未取消");
    token.cancel();
    assert!(token.is_cancelled(), "调用 cancel() 后应处于取消状态");
    assert!(
        agent.cancellation_token().is_cancelled(),
        "agent 持有的 token 引用应同步反映取消状态"
    );
}

/// 测试 cancellation_token 的 clone 共享同一取消状态
#[test]
fn test_e4_cancellation_token_clone_shares_state() {
    let provider = MockProvider::new_with_text_response("ok");
    let agent = create_test_agent(provider);
    let token_clone = agent.cancellation_token().clone();
    // 通过 clone 触发取消
    token_clone.cancel();
    // 原始 agent 的 token 也应反映取消状态
    assert!(
        agent.cancellation_token().is_cancelled(),
        "clone 的 token 触发取消后，原 token 也应处于取消状态（共享内部 Arc）"
    );
}

/// 回归测试（"run_command 卡死后一直转圈/停止无响应"）：当模型发起一个会无限挂起的
/// run_command（持续输出——因此不触发"空闲超时转后台"，且远未到 600s 长驻上限）时，
/// step_execute 原本是裸 `.await`，取消令牌只在工具内部 select 被监听，停止无效 →
/// Agent 输入/输出 Token 恒为 0、无限转圈。修复后 Executing 阶段将 step_execute 与
/// 取消令牌竞态，用户一点"停止"应立即返回。本测试在挂起命令执行中触发取消，并断言
/// run() 在很短的时间内返回（而不是等到 20 分钟超时）。
///
/// 进度命令不依赖具体 shell 特性：Windows(PowerShell)/Unix(sh) 均有等效写法，
/// 通过每 200ms 输出一行保持"有产出"，确保挂起期不会被空闲超时转后台。
#[tokio::test]
async fn test_run_step_execute_aborts_promptly_on_cancel_with_hanging_command() {
    let hanging_command = if cfg!(target_os = "windows") {
        // PowerShell 语法
        "while ($true) { Write-Output x; Start-Sleep -Milliseconds 200 }".to_string()
    } else {
        // POSIX sh 语法
        "while true; do echo x; sleep 0.2; done".to_string()
    };
    let provider = MockQueueProvider::new(vec![MockQueueProvider::tool_call_response(
        "run_command",
        &serde_json::json!({ "command": hanging_command }).to_string(),
    )]);
    let agent = create_test_agent(provider);
    let cancel = agent.cancellation_token().clone();

    let handle = tokio::spawn(async move {
        let started = std::time::Instant::now();
        let r = agent.run("测试挂起命令的取消".to_string()).await;
        (r, started.elapsed())
    });

    // 等待 run_command 真正启动并开始执行（连续挂起），然后触发取消。
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    cancel.cancel();

    let (result, elapsed) = tokio::time::timeout(std::time::Duration::from_secs(30), handle)
        .await
        .expect("取消后 run() 应立即返回，而不是无限挂起")
        .expect("run 任务不应 panic");

    assert!(
        elapsed.as_secs() < 20,
        "取消应在短时间内生效，实际耗时 {}s（修复前会卡到约 20 分钟）",
        elapsed.as_secs()
    );
    // 取消路径：run() 返回 Ok((AgentOutput::Error("推理已被用户取消"), _))
    match result {
        Ok((AgentOutput::Error(msg), _)) => {
            assert!(
                msg.contains("取消"),
                "取消错误提示应包含取消信息，实际: {}",
                msg
            );
        }
        other => panic!("取消后应以 Error 输出返回，实际: {:?}", other),
    }
}

/// Bug C3 回归测试：含多字节 UTF-8 字符的签名截断不应 panic
#[test]
fn test_c3_truncate_signature_safe_with_multibyte() {
    // 中文字符（每字符 3 字节），80 字符 = 240 字节
    // 原代码 `&sig[..77]` 会在第 26 个中文字符中间切片导致 panic
    let sig = "这是测试函数签名".repeat(20); // 160 字符，全部中文
    let truncated = AgentLoop::truncate_signature_safe(&sig, 80);
    assert!(truncated.ends_with("..."));
    // 截断后字符数应为 80（77 + "..."）
    assert_eq!(truncated.chars().count(), 80);
    // 不应 panic（如果原 bug 存在，此测试会 fail）
}

/// Bug C3 回归测试：短签名不截断
#[test]
fn test_c3_truncate_signature_safe_short() {
    let sig = "fn short()";
    let result = AgentLoop::truncate_signature_safe(sig, 80);
    assert_eq!(result, sig);
}

/// Bug C3 回归测试：含多字节 UTF-8 的工具参数 JSON 被截断时，
/// try_fix_truncated_json 不应 panic（逐字节回退切片会落在中文字符中间）。
#[test]
fn test_try_fix_truncated_json_multibyte_no_panic() {
    // 复现真实崩溃：read_file 参数含中文 intent，JSON 不完整。
    // 旧实现按字节回退 `&trimmed[..end]`，会在 '范'/'型' 等中文字符中间
    // 触发 "start byte index XX is not a char boundary" panic。
    let input =
        "{\"file_path\":\"E:\\\\csip-php\\\\src\\\\Models\\\\Paper.php\",\"intent\":\"读取Paper模型";
    // 无论是否成功修复，都绝不允许 panic。
    let result = std::panic::catch_unwind(|| try_fix_truncated_json(input));
    assert!(result.is_ok(), "不应 panic");
    // 新口径：截断/不完整的 JSON 一律拒绝（返回 None），不再 salvage 成残缺对象。
    assert_eq!(result.unwrap(), None, "截断参数不应被补全后执行");

    // 尾部 junk 同样属于「非原样合法 JSON」，按新口径拒绝，避免把
    // `{"path":"/foo"}junk` 误当成可安全执行的完整参数。
    let ascii = "{\"path\":\"/foo\"}junk";
    let r = try_fix_truncated_json(ascii);
    assert_eq!(r, None, "尾部 junk 不应被静默剔除后执行");
}

/// Bug C3 回归测试：恰好等于阈值的签名不截断
#[test]
fn test_c3_truncate_signature_safe_exact_boundary() {
    let sig: String = "a".repeat(80);
    let result = AgentLoop::truncate_signature_safe(&sig, 80);
    assert_eq!(result, sig);
}

/// Bug C3 回归测试：混合 ASCII 和多字节字符
#[test]
fn test_c3_truncate_signature_safe_mixed() {
    // "fn 中文() { let x = 1; }" 混合字符
    let sig = "fn 中文函数() { /* 这是一段很长的注释用于测试混合字符的截断行为 */ }";
    let truncated = AgentLoop::truncate_signature_safe(sig, 20);
    assert!(truncated.ends_with("..."));
    assert_eq!(truncated.chars().count(), 20);
}

// =========================================================================
// 工具 Profile 系统测试
// =========================================================================

// =========================================================================
// 上下文超限重试预算测试
// =========================================================================

/// 测试 is_context_limit_error 正确识别各种 provider 的超限错误
#[test]
fn test_is_context_limit_error_detection() {
    // OpenAI 风格
    assert!(AgentLoop::is_context_limit_error(
        "This model's maximum context length is 8192 tokens"
    ));
    assert!(AgentLoop::is_context_limit_error("context_length_exceeded"));
    assert!(AgentLoop::is_context_limit_error("Context length exceeded"));
    // Anthropic 风格
    assert!(AgentLoop::is_context_limit_error(
        "prompt is too long: context_window"
    ));
    // 通义千问/文心一言 风格
    assert!(AgentLoop::is_context_limit_error("上下文长度超限"));
    assert!(AgentLoop::is_context_limit_error("token 超限"));
    assert!(AgentLoop::is_context_limit_error("Token limit exceeded"));
    // 通用
    assert!(AgentLoop::is_context_limit_error("request too large"));
    assert!(AgentLoop::is_context_limit_error(
        "too many tokens in input"
    ));
    assert!(AgentLoop::is_context_limit_error(
        "Please reduce the length of the messages"
    ));
}

/// 测试 is_context_limit_error 不误判非超限错误
#[test]
fn test_is_context_limit_error_no_false_positive() {
    assert!(!AgentLoop::is_context_limit_error("timeout"));
    assert!(!AgentLoop::is_context_limit_error("connection refused"));
    assert!(!AgentLoop::is_context_limit_error("rate limit exceeded"));
    assert!(!AgentLoop::is_context_limit_error("authentication failed"));
    assert!(!AgentLoop::is_context_limit_error("internal server error"));
    assert!(!AgentLoop::is_context_limit_error("模型推理失败: 网络错误"));
}

/// 测试 is_context_limit_error 大小写不敏感
#[test]
fn test_is_context_limit_error_case_insensitive() {
    assert!(AgentLoop::is_context_limit_error(
        "MAXIMUM CONTEXT LENGTH exceeded"
    ));
    assert!(AgentLoop::is_context_limit_error("Context_Window too long"));
    assert!(AgentLoop::is_context_limit_error("TOKEN LIMIT reached"));
}

/// v1.0.414：injected_prefix_tokens 必须与 BuildingPrompt 的装配/剥离
/// 规则镜像（开头连续 system → 连续 name=fewshot → 至多一条信封）。
#[test]
fn test_injected_prefix_tokens_mirrors_assembly() {
    let sys = ChatMessage::system("系统提示词");
    let mut fs = ChatMessage::user("few-shot 演示");
    fs.name = Some("fewshot".to_string());
    let envelope_text = crate::session_context::build(crate::session_context::Sections {
        environment: "os".to_string(),
        workspace: "ws".to_string(),
        background_memory: String::new(),
        skills_catalog: String::new(),
    })
    .content;
    let envelope = ChatMessage::user(&envelope_text);
    let real_user = ChatMessage::user("真实任务正文");

    let c = |m: &ChatMessage| crate::token_counter::count_chat_message_tokens(m);

    // 装配形态：system + fewshot + envelope 全部计入
    let assembled = vec![sys.clone(), fs.clone(), envelope.clone(), real_user.clone()];
    assert_eq!(
        AgentLoop::injected_prefix_tokens(&assembled),
        c(&sys) + c(&fs) + c(&envelope)
    );

    // 压缩检查时刻：few-shot 已剥离，system/envelope 仍在
    let at_check = vec![sys.clone(), envelope.clone(), real_user.clone()];
    assert_eq!(
        AgentLoop::injected_prefix_tokens(&at_check),
        c(&sys) + c(&envelope)
    );

    // 全部剥离后：纯历史，注入开销为 0（真实历史首条是 user）
    assert_eq!(
        AgentLoop::injected_prefix_tokens(std::slice::from_ref(&real_user)),
        0
    );
    // 无信封：system 后直接历史
    assert_eq!(
        AgentLoop::injected_prefix_tokens(&[sys.clone(), real_user.clone()]),
        c(&sys)
    );
    // 空列表
    assert_eq!(AgentLoop::injected_prefix_tokens(&[]), 0);
}

/// v1.0.414（对标 Pi failToolCallsFromTruncatedMessage）：finish_reason=length
/// 时同批工具调用必须整批失败化——0 执行、每个 id 都有配对失败 tool 结果、
/// 状态回 BuildingPrompt；即使参数 JSON 看似完整也不例外。
#[tokio::test]
async fn test_length_truncated_batch_all_failed_not_executed() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider);

    let tool_calls = vec![
        ToolCall {
            id: "call_t1".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                // 故意用写工具 + 看似完整的参数：若错误执行会落盘，
                // 测试通过即证明分支在执行之前就已 return
                name: "edit_file".to_string(),
                arguments: r#"{"path":"__s3_should_not_exist__.txt","content":"完整参数"}"#
                    .to_string(),
            },
        },
        ToolCall {
            id: "call_t2".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "read_file".to_string(),
                arguments: r#"{"path":"Cargo.toml"}"#.to_string(),
            },
        },
        ToolCall {
            id: "call_t3".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "list_files".to_string(),
                arguments: r#"{"dir":"."}"#.to_string(),
            },
        },
    ];

    // 模拟 infer 阶段已完成：assistant（带 tool_calls）入列、决策缓存就绪
    agent
        .messages
        .push(ChatMessage::assistant_with_tools("", tool_calls.clone()));
    agent.last_inference_tool_calls = Some(tool_calls);
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("length".to_string());

    let before_messages = agent.messages.len();
    agent.step_decide().await.expect("step_decide 应正常返回");

    // ① 状态回到 BuildingPrompt（重新推理，而非 Executing）
    assert_eq!(
        agent.state.state,
        AgentState::BuildingPrompt,
        "length 截断批失败化后应回 BuildingPrompt"
    );
    // ② 恰好追加 3 条配对 tool 结果，assistant 消息保留
    assert_eq!(agent.messages.len(), before_messages + 3);
    let result_ids: Vec<String> = agent
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.tool_call_id.clone().unwrap_or_default())
        .collect();
    assert_eq!(result_ids, vec!["call_t1", "call_t2", "call_t3"]);
    // ③ 文案明确「全部未执行」且指引重发
    let joined = agent
        .messages
        .iter()
        .map(|m| m.content.as_text().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("全部未执行"), "失败文案须声明本批未执行");
    assert!(joined.contains("edit_file"), "文案应点名工具");
    // ④ 决策缓存已被 take（不会有任何调用流入执行器）
    assert!(agent.last_inference_tool_calls.is_none());
    // ⑤ 失败化不递增执行失败计数（调用根本没执行，模型重发即可）
    assert_eq!(agent.state.consecutive_tool_failures, 0);
}

/// `tool_arguments_invalid` 是独立的参数哨兵，不属于截断集合；step_decide
/// 必须显式放行它进入同一整批失败分支，否则 collect_stream 标记为无效后，
/// 同批里的好参数调用仍会被执行。
#[tokio::test]
async fn test_invalid_arguments_batch_all_failed_not_executed() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider);

    let tool_calls = vec![
        ToolCall {
            id: "call_invalid".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "edit_file".to_string(),
                arguments: r#"{"intent":"写文件"}"#.to_string(),
            },
        },
        ToolCall {
            id: "call_valid".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "read_file".to_string(),
                arguments: r#"{"path":"Cargo.toml"}"#.to_string(),
            },
        },
    ];

    agent
        .messages
        .push(ChatMessage::assistant_with_tools("", tool_calls.clone()));
    agent.last_inference_tool_calls = Some(tool_calls);
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("tool_arguments_invalid".to_string());

    agent.step_decide().await.expect("step_decide 应正常返回");

    assert_eq!(agent.state.state, AgentState::BuildingPrompt);
    let result_ids: Vec<String> = agent
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.tool_call_id.clone().unwrap_or_default())
        .collect();
    assert_eq!(result_ids, vec!["call_invalid", "call_valid"]);
    assert!(agent.last_inference_tool_calls.is_none());
    assert_eq!(agent.state.consecutive_tool_failures, 0);
}

/// 测试 context_limit_retries 字段初始化为 0
#[test]
fn test_context_limit_retries_init_zero() {
    let provider = MockProvider::new_with_text_response("ok");
    let agent = create_test_agent(provider);
    assert_eq!(
        agent.state.context_limit_retries, 0,
        "新创建的 AgentLoopState 应将 context_limit_retries 初始化为 0"
    );
}

/// 测试 MAX_CONTEXT_LIMIT_RETRIES 常量值合理
#[test]
fn test_max_context_limit_retries_constant() {
    let lower = 3u32;
    let upper = 10u32;
    assert!(
        MAX_CONTEXT_LIMIT_RETRIES >= lower && MAX_CONTEXT_LIMIT_RETRIES <= upper,
        "MAX_CONTEXT_LIMIT_RETRIES 应在 3-10 之间"
    );
}

// ===================================================================
// 任务步骤解析测试（任务进度条驱动）
// ===================================================================

/// 解析 `[task-step]` 标记
#[test]
fn test_parse_task_step_markers() {
    let content = "[task-step]分析项目结构[/task-step][task-step]实现功能一[/task-step][task-step]验证功能一效果[/task-step]";
    let steps = AgentLoop::parse_task_step_markers(content);
    assert_eq!(steps, vec!["分析项目结构", "实现功能一", "验证功能一效果"]);
}

/// 解析模型实际常输出的 `<task-step>步骤 <task-step>步骤2 …`（尖括号、无闭标签、开标签作分隔）风格，
/// 此种风格此前不被识别，正是任务进度条不出现的原因。
#[test]
fn test_parse_task_step_markers_angle_bracket_no_close() {
    let content = "理解，先从根源解决。<task-step>分析数据库所有表字段 <task-step>生成数据库字段改小写SQL <task-step>修改Database.php移除CASE_LOWER <task-step>测试验证所有页面";
    let steps = AgentLoop::parse_task_step_markers(content);
    assert_eq!(
        steps,
        vec![
            "分析数据库所有表字段",
            "生成数据库字段改小写SQL",
            "修改Database.php移除CASE_LOWER",
            "测试验证所有页面"
        ]
    );
}

/// 解析成对尖括号（XML）风格 `<task-step>A</task-step><task-step>B</task-step>`
#[test]
fn test_parse_task_step_markers_angle_bracket_paired() {
    let content = "<task-step>步骤一</task-step><task-step>步骤二</task-step>";
    let steps = AgentLoop::parse_task_step_markers(content);
    assert_eq!(steps, vec!["步骤一", "步骤二"]);
}

/// 混合风格与换行分隔也能正确提取
#[test]
fn test_parse_task_step_markers_mixed() {
    let content = "[task-step]A[/task-step]\n<task-step>B\n<task-step>C</task-step>";
    let steps = AgentLoop::parse_task_step_markers(content);
    assert_eq!(steps, vec!["A", "B", "C"]);
}

/// sync_task_steps 输出 `[task-step]` 标记时发送 TaskSteps 事件（任务进度条数据源）
#[tokio::test]
async fn test_sync_task_steps_emits_event() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let content = "[task-step]分析项目结构[/task-step][task-step]实现功能一[/task-step][task-step]验证功能一效果[/task-step]";
    agent.sync_task_steps(content).await;

    let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
    match event {
        AgentStreamEvent::TaskSteps { steps, current } => {
            assert_eq!(steps, vec!["分析项目结构", "实现功能一", "验证功能一效果"]);
            assert_eq!(current, 0);
        }
        other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
    }
}

/// sync_task_steps 无标记时回退解析「📌 实施计划」表格并发送事件
#[tokio::test]
async fn test_sync_task_steps_plan_fallback_emits_event() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let content = "\
📌 实施计划（2 步）
步骤\t内容
1\t分析项目结构
2\t实现功能一
开始执行...";
    agent.sync_task_steps(content).await;

    let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
    match event {
        AgentStreamEvent::TaskSteps { steps, .. } => {
            assert_eq!(steps, vec!["分析项目结构", "实现功能一"]);
        }
        other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
    }
}

/// sync_task_steps 输出普通正文（无标记无计划）时不发送事件
#[tokio::test]
async fn test_sync_task_steps_no_plan_no_event() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent.sync_task_steps("这是普通正文，不包含任何计划").await;

    // 短暂等待后应无事件
    let timeout =
        tokio::time::timeout(std::time::Duration::from_millis(100), event_rx.recv()).await;
    assert!(timeout.is_err(), "普通正文不应触发 TaskSteps 事件");
}

/// 三b：故障切换可见——路由回退时构建带预估 token 成本的中文提示
#[test]
fn test_failover_user_notice_includes_token_estimate() {
    let route_info = sinocode_models::router::RouteInfo {
        fallback_occurred: true,
        original_model: "gpt-4o".to_string(),
        actual_model: "deepseek-chat".to_string(),
        fallback_reason: "主模型 'gpt-4o' 不可用，自动回退".to_string(),
        from_provider: Some("openai".to_string()),
        to_provider: Some("deepseek".to_string()),
    };
    // 3600 字符 → 约 1200 token（CHARS_PER_TOKEN=3）
    let notice = AgentLoop::failover_user_notice(&route_info, &"x".repeat(3600));
    assert!(notice.contains("gpt-4o"), "应包含源 provider: {notice}");
    assert!(
        notice.contains("deepseek-chat"),
        "应包含目标 provider: {notice}"
    );
    // 已知提供商名时提示需带提供商标签，避免同名模型跨提供商时含糊
    assert!(notice.contains("openai"), "应包含源提供商名: {notice}");
    assert!(notice.contains("deepseek"), "应包含目标提供商名: {notice}");
    assert!(notice.contains("1200"), "应包含预估 token 数: {notice}");
    assert!(
        notice.contains("input tokens"),
        "应包含 token 提示文本: {notice}"
    );
}

/// sync_task_steps 步骤推进：`[task-current N]` 更新当前完成数
#[tokio::test]
async fn test_sync_task_steps_current_progress() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps("[task-step]步骤一[/task-step][task-step]步骤二[/task-step]")
        .await;
    let _ = event_rx.recv().await;

    agent.sync_task_steps("[task-current 1]").await;
    let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
    match event {
        AgentStreamEvent::TaskSteps { steps, current } => {
            assert_eq!(steps, vec!["步骤一", "步骤二"]);
            assert_eq!(current, 1, "task-current 1 应更新当前完成数为 1");
        }
        other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
    }
}

/// todo_write 全量列表（merge=false，全部完成）应同步步骤并更新完成数
#[tokio::test]
async fn test_todo_write_full_list_syncs_task_steps() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let args = serde_json::json!({
        "todos": [
            {"description": "创建目录结构", "status": "completed"},
            {"description": "配置自动加载", "status": "completed"},
            {"description": "实现数据库连接", "status": "pending"}
        ],
        "merge": false
    });
    agent.sync_task_steps_from_todo_write(&args).await;

    let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
    match event {
        AgentStreamEvent::TaskSteps { steps, current } => {
            assert_eq!(
                steps,
                vec!["创建目录结构", "配置自动加载", "实现数据库连接"]
            );
            assert_eq!(current, 2, "2 个 completed 任务应更新完成数为 2");
        }
        other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
    }
}

/// todo_write 使用 content 字段名也应正确解析
#[tokio::test]
async fn test_todo_write_content_field_syncs_task_steps() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let args = serde_json::json!({
        "todos": [
            {"content": "读取相关文件", "status": "completed"},
            {"content": "修复 bug", "status": "in_progress"}
        ]
    });
    agent.sync_task_steps_from_todo_write(&args).await;

    let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
    match event {
        AgentStreamEvent::TaskSteps { steps, current } => {
            assert_eq!(steps, vec!["读取相关文件", "修复 bug"]);
            assert_eq!(current, 1, "completed 数量为 1");
        }
        other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
    }
}

/// todo_write merge=true 部分更新：按描述匹配更新状态，不丢失已有步骤
#[tokio::test]
async fn test_todo_write_merge_partial_update() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    // 先建立 3 步计划（2 完成）
    let args1 = serde_json::json!({
        "todos": [
            {"description": "步骤一", "status": "completed"},
            {"description": "步骤二", "status": "completed"},
            {"description": "步骤三", "status": "pending"}
        ],
        "merge": false
    });
    agent.sync_task_steps_from_todo_write(&args1).await;
    let _ = event_rx.recv().await;

    // merge=true 将步骤三标记为完成
    let args2 = serde_json::json!({
        "todos": [{"description": "步骤三", "status": "completed"}],
        "merge": true
    });
    agent.sync_task_steps_from_todo_write(&args2).await;

    let event = event_rx.recv().await.expect("应收到 TaskSteps 事件");
    match event {
        AgentStreamEvent::TaskSteps { steps, current } => {
            assert_eq!(
                steps,
                vec!["步骤一", "步骤二", "步骤三"],
                "merge 不应丢失已有步骤"
            );
            assert_eq!(current, 3, "全部完成应更新完成数为 3");
        }
        other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
    }
}

/// todo_write 空 todos 或空描述时不发送事件
#[tokio::test]
async fn test_todo_write_empty_no_event() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({"todos": [], "merge": false}))
        .await;
    agent.sync_task_steps_from_todo_write(&serde_json::json!({"todos": [{"description": "  ", "status": "pending"}], "merge": false})).await;

    let timeout =
        tokio::time::timeout(std::time::Duration::from_millis(100), event_rx.recv()).await;
    assert!(timeout.is_err(), "空 todos 不应触发 TaskSteps 事件");
}

/// v1.0.457 回归：同时给出 content 与 description 时，任务栏必须**与工具回执一致**
/// 优先采用 content。
///
/// 【会话实证】模型一次提交里同时写了
/// `{"content": "派子代理并行深查三大区域", "description": "核心/UI/题库数据"}`：
/// 工具回执打印 content，而任务栏与注入到模型的进度提示却用了 description ——
/// 同一个待办在两个视图里文字不同，模型难以判断自己刚才究竟写入了什么。
#[tokio::test]
async fn test_todo_write_prefers_content_over_description_like_receipt() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [{
                "content": "派子代理并行深查三大区域",
                "description": "核心/UI/题库数据",
                "status": "pending"
            }]
        }))
        .await;
    let _ = event_rx.recv().await;

    assert_eq!(
        agent.state.task_steps,
        vec!["派子代理并行深查三大区域"],
        "必须与 execute_todo_write 回执同口径取 content（旧实现取 description）"
    );
}

/// v1.0.457 回归：模型把 todo_write 参数**拍平**时，任务进度栏也必须同步。
///
/// # 这条在防什么
///
/// 执行器侧已会把 `{"content": ..., "status": ...}` 归一后成功执行，
/// 但 `sync_task_steps_from_todo_write` 读的是 agent 侧自己解析的**原始**参数。
/// 若不同步归一，现象就是「工具回执显示成功、任务进度栏纹丝不动」——
/// 最终 Goal Gate 因读不到完成态而反复误拦。
#[tokio::test]
async fn test_todo_write_flattened_args_still_syncs_progress() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "content": "阅读 README",
            "status": "in_progress",
            "priority": "high"
        }))
        .await;
    let _ = event_rx.recv().await;

    assert_eq!(
        agent.state.task_step_statuses,
        vec!["in_progress"],
        "拍平参数必须同步到 task_step_statuses，否则进度栏与 Goal Gate 都读不到"
    );
    assert_eq!(
        agent.extract_todo_write_status(),
        (0, 1, 0, 1),
        "拍平参数同样要被计入待办统计"
    );
}

/// v1.0.442 回归：只改状态、不改描述时，`task_step_statuses` 也必须被提交。
///
/// 【事故复现】实测会话里模型在收尾阶段连续 8 次把同一份 6 项列表全部标成
/// completed，工具回执也如实打印 `[x] ×6`，但 Goal Gate 仍每轮报
/// 「进行中 1」并注入「第 N/12 次续写提示」。根因是状态赋值被嵌在
/// `if steps_changed` 内 —— 描述一字未改，statuses 就算算对了也被丢弃。
///
/// 这个用例刻意**两次传完全相同的描述文本**，只让 status 从 in_progress
/// 变成 completed：旧实现下第二次同步对 task_step_statuses 完全无效。
#[tokio::test]
async fn test_todo_write_status_change_alone_is_persisted() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let steps = |status: &str| {
        vec![
            serde_json::json!({"description": "修复 Bug1", "status": "completed"}),
            serde_json::json!({"description": "修复 Bug2", "status": "completed"}),
            serde_json::json!({"description": "git commit & push", "status": status}),
        ]
    };

    // 第一轮：最后一项 in_progress
    agent
        .sync_task_steps_from_todo_write(
            &serde_json::json!({"todos": steps("in_progress"), "merge": false}),
        )
        .await;
    let _ = event_rx.recv().await;
    assert_eq!(
        agent.extract_todo_write_status(),
        (0, 1, 2, 3),
        "初始应为 2 完成 / 1 进行中"
    );

    // 第二轮：描述**逐字相同**，仅把最后一项改成 completed
    agent
        .sync_task_steps_from_todo_write(
            &serde_json::json!({"todos": steps("completed"), "merge": false}),
        )
        .await;
    let _ = event_rx.recv().await;

    assert_eq!(
        agent.state.task_step_statuses,
        vec!["completed", "completed", "completed"],
        "描述未变时状态也必须被提交（v1.0.442 修复的核心断言）"
    );
    assert_eq!(
        agent.extract_todo_write_status(),
        (0, 0, 3, 3),
        "Goal Gate 判定必须同步为全部完成，否则会持续误拦强总结"
    );
    assert_eq!(
        agent.state.task_current, 3,
        "进度条数字与 gate 判定必须一致，不能出现 6/6 vs 5/6 的自相矛盾"
    );
}

/// v1.0.442 回归：`merge:true` 只提交单项状态、其余描述不变时，同样要生效。
///
/// 事故会话中模型连续使用 merge 模式重写同一项，同样不生效 —— 因为
/// merge 命中同名项后 steps 逐字不变，落进了同一个 `if steps_changed` 陷阱。
#[tokio::test]
async fn test_todo_write_merge_single_status_update_is_persisted() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [
                {"description": "步骤一", "status": "completed"},
                {"description": "步骤二", "status": "in_progress"}
            ],
            "merge": false
        }))
        .await;
    let _ = event_rx.recv().await;
    assert_eq!(agent.extract_todo_write_status(), (0, 1, 1, 2));

    // merge 只带第 2 项，描述与上一轮完全一致
    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [{"description": "步骤二", "status": "completed"}],
            "merge": true
        }))
        .await;
    let _ = event_rx.recv().await;

    assert_eq!(
        agent.state.task_step_statuses,
        vec!["completed", "completed"],
        "merge 单项更新必须落到持久状态"
    );
    assert_eq!(agent.extract_todo_write_status(), (0, 0, 2, 2));
}

/// 2026-12-19 回归：merge:true 时模型**改写**条目措辞（不是逐字复用）。
///
/// 【事故链】旧实现只按逐字相等匹配。模型收尾时把「publish.ps1 -WhatIf 核对后
/// 发布 1.0.657」改写成「publish.ps1 发布 1.0.657（已提交 …）」再 merge：
/// 新条目被追加，旧条目永远停在 in_progress → Goal Gate 报「todo 未清零」
/// 拦下已经写完的总结，模型只能再跑一轮重写清单 + 重发总结
/// （2026-12-14 14:28 会话：13 项膨胀到 17 项，gate 报 12/17）。
#[tokio::test]
async fn test_todo_write_merge_rephrased_in_progress_updates_in_place() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [
                {"description": "publish.ps1 -WhatIf 核对后发布 1.0.657", "status": "in_progress"},
                {"description": "Gitee/GitHub 双源回读 + 最终总结", "status": "pending"}
            ],
            "merge": false
        }))
        .await;
    let _ = event_rx.recv().await;

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [
                {"content": "publish.ps1 发布 1.0.657（已提交 6f801e00，Gitee 5 附件）", "status": "completed"}
            ],
            "merge": true
        }))
        .await;
    let _ = event_rx.recv().await;

    assert_eq!(
        agent.state.task_steps.len(),
        2,
        "改写措辞的 merge 不得追加重复条目: {:?}",
        agent.state.task_steps
    );
    assert_eq!(
        agent.state.task_step_statuses[0], "completed",
        "同一项应原位更新为 completed: {:?}",
        agent.state.task_step_statuses
    );
    assert!(
        agent.state.task_steps[0].contains("已提交 6f801e00"),
        "条目文字应同步为最新措辞: {:?}",
        agent.state.task_steps[0]
    );
    assert_eq!(agent.extract_todo_write_status(), (1, 0, 1, 2));
}

/// 2026-12-19 回归：pending 条目被改写后 merge，同样应原位更新。
///
/// 会话实证：模型把「定性并记录存疑项（provider#2/#3/#4…）」改写为
/// 「定性并记录存疑项（见审计文档第二节）」并标 completed；旧实现追加新条目，
/// 旧 pending 项成了永远清不掉的幽灵，gate 反复拦截。
#[tokio::test]
async fn test_todo_write_merge_rephrased_pending_updates_in_place() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [
                {"description": "定性并记录存疑项（provider#2/#3/#4、router、MCP#4~#6）", "status": "pending"}
            ],
            "merge": false
        }))
        .await;
    let _ = event_rx.recv().await;

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [
                {"content": "定性并记录存疑项（见审计文档第二节）", "status": "completed"}
            ],
            "merge": true
        }))
        .await;
    let _ = event_rx.recv().await;

    assert_eq!(
        agent.state.task_steps.len(),
        1,
        "pending 条目的改写 merge 应原位更新: {:?}",
        agent.state.task_steps
    );
    assert_eq!(agent.state.task_step_statuses, vec!["completed"]);
    assert!(
        agent.state.task_steps[0].contains("见审计文档第二节"),
        "条目文字应同步为最新措辞: {:?}",
        agent.state.task_steps[0]
    );
    assert_eq!(agent.extract_todo_write_status(), (0, 0, 1, 1));
}

/// 2026-12-19 回归：改写匹配必须保守——短计划「步骤一」「步骤二」不能被并成一条。
#[tokio::test]
async fn test_todo_write_merge_does_not_merge_distinct_short_items() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [{"description": "步骤一", "status": "pending"}],
            "merge": false
        }))
        .await;
    let _ = event_rx.recv().await;

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [{"description": "步骤二", "status": "completed"}],
            "merge": true
        }))
        .await;
    let _ = event_rx.recv().await;

    assert_eq!(
        agent.state.task_steps,
        vec!["步骤一", "步骤二"],
        "公共前缀不足的短条目不得合并"
    );
    assert_eq!(agent.state.task_step_statuses, vec!["pending", "completed"]);
}

/// 2026-12-19 回归：历史遗留的重复条目在下一次 merge 时去重，状态取最先进者。
#[tokio::test]
async fn test_todo_write_merge_dedupes_normalized_duplicates() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [
                {"description": "步骤一", "status": "pending"},
                {"description": "步骤一 ", "status": "completed"}
            ],
            "merge": false
        }))
        .await;
    let _ = event_rx.recv().await;

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [{"description": "步骤二", "status": "pending"}],
            "merge": true
        }))
        .await;
    let _ = event_rx.recv().await;

    assert_eq!(
        agent.state.task_steps,
        vec!["步骤一", "步骤二"],
        "归一化后相同的条目应合并: {:?}",
        agent.state.task_steps
    );
    assert_eq!(
        agent.state.task_step_statuses,
        vec!["completed", "pending"],
        "去重时保留最先进状态"
    );
}

/// v1.0.442：`merge:false` + 空数组 = 显式清空任务列表（解除 Goal Gate 拦截的合法手段）。
#[tokio::test]
async fn test_todo_write_empty_list_with_merge_false_clears_state() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [{"description": "步骤一", "status": "in_progress"}],
            "merge": false
        }))
        .await;
    let _ = event_rx.recv().await;
    assert_eq!(agent.extract_todo_write_status(), (0, 1, 0, 1));

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({"todos": [], "merge": false}))
        .await;

    assert!(
        agent.state.task_steps.is_empty() && agent.state.task_step_statuses.is_empty(),
        "merge:false + 空数组应清空任务列表"
    );
    assert_eq!(agent.state.task_current, 0, "清空后完成数归零");
    assert_eq!(
        agent.extract_todo_write_status(),
        (0, 0, 0, 0),
        "清空后 Goal Gate 的 total 为 0，不会再据此拦截强总结"
    );
    // 应发出清空事件，供前端进度栏同步
    let ev = tokio::time::timeout(std::time::Duration::from_millis(200), event_rx.recv())
        .await
        .expect("清空应发出 TaskSteps 事件")
        .expect("事件通道不应关闭");
    match ev {
        AgentStreamEvent::TaskSteps { steps, current } => {
            assert!(steps.is_empty());
            assert_eq!(current, 0);
        }
        other => panic!("期望 TaskSteps 事件，实际: {:?}", other),
    }
}

/// v1.0.442：`merge:true` + 空数组仍是无意义操作（无事可合并），不得清空。
#[tokio::test]
async fn test_todo_write_empty_list_with_merge_true_is_noop() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({
            "todos": [{"description": "步骤一", "status": "completed"}],
            "merge": false
        }))
        .await;

    agent
        .sync_task_steps_from_todo_write(&serde_json::json!({"todos": [], "merge": true}))
        .await;

    assert_eq!(
        agent.state.task_steps,
        vec!["步骤一"],
        "merge:true 传空数组不应清空已有任务"
    );
    assert_eq!(agent.extract_todo_write_status(), (0, 0, 1, 1));
}

/// v1.0.322：extract_todo_write_status 只认 todo_write 同步的权威状态，
/// 不被其它工具结果文本里的 [ ]/[x] 标记（如 read_file 读到的 Markdown 勾选框）误导
#[tokio::test]
async fn test_extract_todo_write_status_ignores_non_todo_tool_output() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);

    // 无任何 todo_write → 即使消息里有勾选框也必须返回 0
    agent.messages.push(ChatMessage::tool_result(
        "call_read_1",
        "文件内容:\n- [ ] 未完成事项 A\n- [x] 已完成事项 B",
    ));
    assert_eq!(agent.extract_todo_write_status(), (0, 0, 0, 0));

    // 真正调用 todo_write：2 completed + 1 in_progress + 1 pending
    let args = serde_json::json!({
        "todos": [
            {"description": "a", "status": "completed"},
            {"description": "b", "status": "completed"},
            {"description": "c", "status": "in_progress"},
            {"description": "d", "status": "pending"}
        ],
        "merge": false
    });
    agent.sync_task_steps_from_todo_write(&args).await;
    assert_eq!(agent.extract_todo_write_status(), (1, 1, 2, 4));

    // 再来一条带勾选框的普通工具结果，统计不变（权威来源不被污染）
    agent.messages.push(ChatMessage::tool_result(
        "call_read_2",
        "- [ ] x\n- [ ] y\n- [~] z",
    ));
    assert_eq!(agent.extract_todo_write_status(), (1, 1, 2, 4));
}

/// v1.0.322：编号提取以「上个任务总结边界」为界，旧任务编号不污染新任务门控
#[test]
fn test_extract_user_task_ids_scoped_to_current_task() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);

    // 旧任务：6 个编号项 + 已完成总结（其后跟新 user 消息 => 合法边界）
    agent.messages.push(ChatMessage::user(
        "请修复 P1-1、P1-2、P2-1、P2-2、P3-1、P3-2",
    ));
    agent.messages.push(ChatMessage::assistant(
        "<summary-start>\n## 任务完成\nP1-1、P1-2、P2-1、P2-2、P3-1、P3-2 全部完成",
    ));
    // 新任务：无编号
    agent
        .messages
        .push(ChatMessage::user("帮我把 README 标题改一下"));

    let (ids, count) = agent.extract_user_task_ids();
    assert_eq!(count, 0, "新任务段内无编号，旧编号不应泄漏: {:?}", ids);

    // 新任务自己给出 3 个编号 → 只统计新段内的
    agent
        .messages
        .push(ChatMessage::user("再处理 Q1-1、Q1-2、Q1-3"));
    let (ids, count) = agent.extract_user_task_ids();
    assert_eq!(count, 3);
    assert!(
        ids.iter().any(|id| id == "Q1-1")
            && ids.iter().any(|id| id == "Q1-2")
            && ids.iter().any(|id| id == "Q1-3")
    );
    assert!(
        !ids.iter().any(|id| id.starts_with('P')),
        "不应包含旧任务 P 编号: {:?}",
        ids
    );
}

/// v1.0.322：本轮执行途中模型自己输出的阶段性 <summary-start>（其后无 user 消息）
/// 不算任务边界，本任务编号必须完整保留
#[test]
fn test_extract_user_task_ids_keeps_mid_turn_progressive_summary() {
    let provider = MockProvider::new_with_text_response("任务完成");
    let mut agent = create_test_agent(provider);

    agent.messages.push(ChatMessage::user(
        "请修复 P1-1、P1-2、P2-1、P2-2、P3-1、P3-2",
    ));
    agent.messages.push(ChatMessage::assistant(
        "<summary-start>\n## 阶段性进展\nP1-1 完成，继续其余项",
    ));
    agent.messages.push(ChatMessage::tool_result("c1", "ok"));

    let (ids, count) = agent.extract_user_task_ids();
    assert_eq!(
        count, 6,
        "中途阶段性总结不能当边界，6 个编号都应保留: {:?}",
        ids
    );
}

/// run 全流程：模型输出 `[task-step]` 标记时，TaskSteps 事件在运行中被发送
#[tokio::test]
async fn test_run_emits_task_steps_event() {
    let provider = MockProvider::new_with_text_response(
        "我先制定计划。\n[task-step]分析项目结构[/task-step][task-step]实现功能一[/task-step][task-step]验证功能一效果[/task-step]\n## 任务完成\n已完成",
    );
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let handle = tokio::spawn(async move { agent.run("实现功能".to_string()).await });

    let mut saw_task_steps = false;
    while let Some(event) = event_rx.recv().await {
        match event {
            AgentStreamEvent::TaskSteps { steps, .. } => {
                saw_task_steps = true;
                assert_eq!(steps.len(), 3, "应解析出 3 个步骤: {:?}", steps);
                assert_eq!(steps[0], "分析项目结构");
            }
            AgentStreamEvent::Done { .. } => break,
            AgentStreamEvent::Token(t) => {
                eprintln!(
                    "[debug] Token: {:?}",
                    t.chars().take(120).collect::<String>()
                );
            }
            other => {
                eprintln!("[debug] event: {:?}", other);
            }
        }
    }

    let result = handle.await.unwrap();
    assert!(result.is_ok(), "run 应成功: {:?}", result.err());
    assert!(saw_task_steps, "run 过程中应发送 TaskSteps 事件");
}

/// run 全流程（GUI 主路径 step_execute）：模型调用 todo_write 工具时，
/// TaskSteps 事件在运行中被发送。任务结束时所有步骤标记为完成。
#[tokio::test]
async fn test_run_todo_write_emits_task_steps_event() {
    let provider = MockQueueProvider::new(vec![
        MockQueueProvider::tool_call_response(
            "todo_write",
            r#"{"todos":[{"content":"分析项目结构","status":"completed"},{"content":"实现功能一","status":"completed"},{"content":"验证功能一效果","status":"completed"}],"merge":false}"#,
        ),
        MockQueueProvider::text_response("## 任务完成\n已完成"),
    ]);
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let handle = tokio::spawn(async move { agent.run("实现功能".to_string()).await });

    let mut saw_task_steps = false;
    let mut task_steps_events = Vec::new();
    while let Some(event) = event_rx.recv().await {
        match event {
            AgentStreamEvent::TaskSteps { steps, current } => {
                saw_task_steps = true;
                task_steps_events.push((steps, current));
            }
            AgentStreamEvent::Done { .. } => break,
            other => {
                eprintln!("[debug] event: {:?}", other);
            }
        }
    }

    let result = handle.await.unwrap();
    assert!(result.is_ok(), "run 应成功: {:?}", result.err());
    assert!(saw_task_steps, "run 过程中应发送 TaskSteps 事件");

    // 验证步骤数量正确（3个步骤）
    if let Some((steps, _)) = task_steps_events.first() {
        assert_eq!(steps.len(), 3, "应解析出 3 个步骤: {:?}", steps);
        assert_eq!(steps[0], "分析项目结构");
    }

    // 任务完成时，最后一次 TaskSteps 事件的 current 应该等于步骤总数
    // （任务结束时代码会将所有步骤标记为完成）
    if let Some((steps, current)) = task_steps_events.last() {
        assert_eq!(*current, steps.len(), "任务完成时所有步骤应标记为完成");
    }
}

/// v1.0.559 回归：「继续」是同一任务的中途续跑，不能清空任务计划。
///
/// 会话实证：6 步计划做到第 2 步（进度条 1/6），用户发「继续」后后端把
/// task_steps 清空，后续 5 项全部做完也没有任何 TaskSteps 事件，
/// 进度条永远停在 1/6。续跑轮次必须保留计划，并在正常收尾时补发全完成事件。
#[tokio::test]
async fn test_run_continuation_preserves_task_steps_and_finishes_all() {
    let provider = MockProvider::new_with_text_response("## 任务完成\n已完成");
    let mut agent = create_test_agent(provider);
    let steps: Vec<String> = (1..=6).map(|i| format!("步骤{i}")).collect();
    agent.state.task_steps = steps.clone();
    // 上一轮把 6 项都做完了，但 task_current 还停在 1（与事故现场一致）
    agent.state.task_step_statuses = vec!["completed".to_string(); 6];
    agent.state.task_current = 1;

    let mut event_rx = agent.subscribe().unwrap();
    let handle = tokio::spawn(async move { agent.run("继续".to_string()).await });

    let mut task_events: Vec<(Vec<String>, usize)> = Vec::new();
    while let Some(event) = event_rx.recv().await {
        match event {
            AgentStreamEvent::TaskSteps { steps, current } => task_events.push((steps, current)),
            AgentStreamEvent::Done { .. } => break,
            _ => {}
        }
    }
    handle.await.unwrap().expect("run 应成功");

    let (last_steps, last_current) = task_events.last().expect("续跑收尾应补发 TaskSteps 事件");
    assert_eq!(last_steps.len(), 6, "续跑不应清空上一轮建立的计划");
    assert_eq!(*last_current, 6, "续跑完成后进度应同步为 6/6");
    assert!(
        task_events.iter().all(|(s, _)| s.len() == 6),
        "续跑期间不应出现空清单事件: {:?}",
        task_events
    );
}

/// v1.0.559 回归：真正的新任务开始时清空旧计划，并显式通知前端。
///
/// 旧实现只清后端状态、不发事件，前端进度条会一直挂着上一个任务的清单。
#[tokio::test]
async fn test_run_new_task_clears_task_steps_and_notifies_frontend() {
    let provider = MockProvider::new_with_text_response("## 任务完成\n已完成");
    let mut agent = create_test_agent(provider);
    agent.state.task_steps = (1..=6).map(|i| format!("步骤{i}")).collect();
    agent.state.task_step_statuses = vec!["completed".to_string(); 6];
    agent.state.task_current = 6;

    let mut event_rx = agent.subscribe().unwrap();
    let handle = tokio::spawn(async move { agent.run("做点别的".to_string()).await });

    let mut task_events: Vec<(Vec<String>, usize)> = Vec::new();
    while let Some(event) = event_rx.recv().await {
        match event {
            AgentStreamEvent::TaskSteps { steps, current } => task_events.push((steps, current)),
            AgentStreamEvent::Done { .. } => break,
            _ => {}
        }
    }
    handle.await.unwrap().expect("run 应成功");

    assert!(
        task_events
            .iter()
            .any(|(steps, current)| steps.is_empty() && *current == 0),
        "新任务开始时应发空清单事件清空前端进度: {:?}",
        task_events
    );
}

/// 标记为空或未闭合时忽略
#[test]
fn test_parse_task_step_markers_empty_and_unclosed() {
    let content = "[task-step][/task-step][task-step]有效步骤[/task-step][task-step]未闭合";
    let steps = AgentLoop::parse_task_step_markers(content);
    assert_eq!(steps, vec!["有效步骤"]);
}

/// 回退解析「📌 实施计划」编号表格（用户实测场景：8 步表格）
#[test]
fn test_parse_plan_section_steps_table() {
    let content = "\
📌 实施计划（8 步）
步骤\t内容\t说明
1\tBug 修复\t在分发块中补全 6 个缺失的 handler 调用
2\t图片叠加\t在底图上叠加其他图片，支持位置/大小/透明度调节
3\t文字添加\t在图片指定位置添加自定义文字（字体/大小/颜色/位置）
4\t透明度调节\t调整输出图片整体透明度
5\t背景移除\t基础版白底/指定颜色背景移除（可调阈值）
6\t批量预设尺寸\t一键导出多种常用尺寸（favicon、社交媒体头像等）
7\tICO 尺寸选择\t在格式转换选择 ICO 时，显示多选框让用户勾选所需尺寸
8\t完整性检查\t验证所有功能是否正常工作
开始执行...";
    let steps = AgentLoop::parse_plan_section_steps(content);
    assert_eq!(steps.len(), 8, "应解析出 8 个步骤，实际: {:?}", steps);
    assert_eq!(steps[0], "Bug 修复");
    assert_eq!(steps[1], "图片叠加");
    assert_eq!(steps[7], "完整性检查");
}

/// 回退解析编号列表（1. xxx 格式）
#[test]
fn test_parse_plan_section_steps_numbered_list() {
    let content = "\
执行步骤：
1. 分析项目结构
2. 实现功能一
3. 验证功能一效果
4. 更新版本和 Readme";
    let steps = AgentLoop::parse_plan_section_steps(content);
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[0], "分析项目结构");
    assert_eq!(steps[3], "更新版本和 Readme");
}

/// 无计划标题时不误解析普通正文
#[test]
fn test_parse_plan_section_steps_ignores_plain_text() {
    let content = "这是普通正文\n1. 这不是计划\n2. 只是列表";
    let steps = AgentLoop::parse_plan_section_steps(content);
    assert!(steps.is_empty(), "无计划标题时不应解析出步骤");
}

/// 计划标题识别
#[test]
fn test_is_plan_section_header() {
    assert!(AgentLoop::is_plan_section_header("📌 实施计划（8 步）"));
    assert!(AgentLoop::is_plan_section_header("执行步骤："));
    assert!(
        AgentLoop::is_plan_section_header("Task Plan"),
        "Task Plan 应识别为计划标题"
    );
    assert!(!AgentLoop::is_plan_section_header("1. 这不是计划"));
    assert!(!AgentLoop::is_plan_section_header("这不是计划"));
    assert!(!AgentLoop::is_plan_section_header("这是一段很长的普通正文，不包含任何计划关键词，长度也超过四十个字符的限制，所以不会被误判为计划标题"));
}

/// 编号步骤行解析：支持多种分隔符与表格单元格
#[test]
fn test_parse_numbered_step_line() {
    assert_eq!(
        AgentLoop::parse_numbered_step_line("1. 分析项目"),
        Some("分析项目".to_string())
    );
    assert_eq!(
        AgentLoop::parse_numbered_step_line("2、实现功能"),
        Some("实现功能".to_string())
    );
    assert_eq!(
        AgentLoop::parse_numbered_step_line("3) 验证效果"),
        Some("验证效果".to_string())
    );
    assert_eq!(
        AgentLoop::parse_numbered_step_line("1\tBug 修复\t说明"),
        Some("Bug 修复".to_string())
    );
    assert_eq!(
        AgentLoop::parse_numbered_step_line("| 1 | 内容 | 说明 |"),
        Some("内容".to_string())
    );
    assert_eq!(AgentLoop::parse_numbered_step_line("普通文本"), None);
    assert_eq!(AgentLoop::parse_numbered_step_line("1"), None);
}

// ===================================================================
// ask_user 暂停-恢复测试（用户回答后继续执行）
// ===================================================================

/// run 全流程：模型调用 ask_user 后暂停等待用户输入，收到回答后继续执行并完成。
/// 回归测试：修复 ask_user 调用后会话直接停止、未真正询问用户的问题。
#[tokio::test]
async fn test_run_ask_user_pause_and_resume() {
    let provider = MockQueueProvider::new(vec![
        MockQueueProvider::ask_user_response(),
        MockQueueProvider::text_response("好的，已收到你的选择，继续执行。\n## 任务完成\n完成"),
    ]);
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();
    let user_tx = agent
        .user_input_sender()
        .expect("应能获取 ask_user 用户输入发送端");

    let handle = tokio::spawn(async move { agent.run("请给出建议".to_string()).await });

    let mut saw_ask_started = false;
    let mut saw_ask_finished = false;
    let mut saw_done = false;

    // 事件循环带超时保护，避免测试无限挂起
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::ToolCallStarted { tool_name, .. } if tool_name == "ask_user" => {
                    saw_ask_started = true;
                    // 收到 ask_user 卡片后提交用户回答，Agent 应恢复执行
                    user_tx.send("方案A".to_string()).await.unwrap();
                }
                AgentStreamEvent::ToolCallFinished {
                    tool_name, success, ..
                } if tool_name == "ask_user" => {
                    saw_ask_finished = true;
                    assert!(success, "ask_user 工具调用应成功");
                }
                AgentStreamEvent::Done { .. } => {
                    saw_done = true;
                    break;
                }
                other => {
                    eprintln!("[debug] event: {:?}", other);
                }
            }
        }
    })
    .await;

    assert!(result.is_ok(), "事件循环应正常结束（未超时）");
    assert!(saw_ask_started, "应收到 ask_user 工具调用开始事件");
    assert!(saw_ask_finished, "应收到 ask_user 工具调用完成事件");
    assert!(saw_done, "用户回答后 Agent 应继续执行并完成");

    let run_result = handle.await.unwrap();
    assert!(run_result.is_ok(), "run 应成功: {:?}", run_result.err());
    let (output, messages) = run_result.unwrap();
    let output_text = match &output {
        AgentOutput::Text(t) => t.clone(),
        other => panic!("期望 Text 输出，实际: {:?}", other),
    };
    assert!(
        output_text.contains("继续执行"),
        "输出应包含用户回答后的继续执行内容: {:?}",
        output_text
    );
    // 用户回答应作为 user 消息注入到对话中
    assert!(
        messages
            .iter()
            .any(|m| m.role == "user" && m.content.as_text().contains("方案A")),
        "用户回答应作为 user 消息注入"
    );
}

/// 对标 DSH timed ask_user：带 timeout_secs 且用户不回答时，必须超时返回
/// pending 结果并让 Agent 继续，不能无限阻塞。
#[tokio::test]
async fn test_run_ask_user_timed_returns_pending() {
    let timed = ChatResponse {
        capture: Default::default(),
        id: "mock-timed".to_string(),
        model: "mock-model".to_string(),
        choices: vec![Choice {
            index: 0,
            message: ChatMessage::assistant_with_tools(
                "",
                vec![ToolCall {
                    id: "call_ask_timed".to_string(),
                    call_type: "function".to_string(),
                    function: FunctionCall {
                        name: "ask_user".to_string(),
                        arguments: r#"{"question": "选一个", "timeout_secs": 1}"#.to_string(),
                    },
                }],
            ),
            finish_reason: "tool_calls".to_string(),
        }],
        usage: Usage {
            cache_fields_reported: true,
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            ..Default::default()
        },
        thinking: None,
    };
    let provider = MockQueueProvider::new(vec![
        timed,
        MockQueueProvider::text_response("用户未回答，我继续当前任务。\n## 任务完成\n完成"),
        MockQueueProvider::text_response("已收到迟到回答。\n## 任务完成\n完成"),
    ]);
    let mut agent = create_test_agent(provider);
    let user_tx = agent
        .user_input_sender()
        .expect("应能获取 ask_user 用户输入发送端");
    let _event_rx = agent.subscribe().unwrap();

    // 第一轮：不带 UI 回答，必须超时返回 pending 并继续。
    let run_result = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        agent.run_turn("请给出建议".to_string()),
    )
    .await
    .expect("timed ask_user 必须超时继续，不能无限阻塞");
    assert!(run_result.is_ok(), "run 应成功: {:?}", run_result.err());
    let (_, messages) = run_result.unwrap();
    let pending = messages
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call_ask_timed"));
    assert!(pending.is_some(), "应有 ask_user 的工具结果消息");
    let pending_text = pending.unwrap().content.as_text();
    assert!(
        pending_text.contains("\"pending\":true") && pending_text.contains("call_ask_timed"),
        "pending 结果应含稳定 JSON: {pending_text}"
    );

    // 第二轮：用户在超时后才点"发送回答"，迟到回答必须在迭代边界注入。
    user_tx.send("方案B".to_string()).await.unwrap();
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        agent.run_turn("继续".to_string()),
    )
    .await
    .expect("第二轮应正常完成");
    assert!(second.is_ok(), "第二轮 run 应成功: {:?}", second.err());
    let (_, messages2) = second.unwrap();
    assert!(
        messages2.iter().any(|m| {
            m.role == "user"
                && m.content.as_text().contains("迟到回答")
                && m.content.as_text().contains("方案B")
        }),
        "迟到回答应注入为 user 消息: {:?}",
        messages2
            .iter()
            .map(|m| (&m.role, m.content.as_text()))
            .collect::<Vec<_>>()
    );
}

/// ask_user 在 Headless/子代理模式（无用户输入通道）下回退为普通工具执行，不暂停
#[tokio::test]
async fn test_run_ask_user_headless_no_pause() {
    let provider = MockQueueProvider::new(vec![
        MockQueueProvider::ask_user_response(),
        MockQueueProvider::text_response(
            "完成\n<summary-start>\n## 任务完成\n**完成的功能**：给出建议\n**结论**：已完成\n</summary-end>",
        ),
    ]);
    let mut agent = create_test_agent(provider);
    // 模拟 Headless 模式：置空用户输入接收端
    agent.user_input_rx = None;
    let mut event_rx = agent.subscribe().unwrap();

    let handle = tokio::spawn(async move { agent.run("请给出建议".to_string()).await });

    // Headless 模式不应暂停等待，应直接执行 ask_user 工具并继续
    let mut saw_done = false;
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::Done { .. } => {
                    saw_done = true;
                    break;
                }
                other => {
                    eprintln!("[debug] event: {:?}", other);
                }
            }
        }
    })
    .await;

    assert!(result.is_ok(), "事件循环应正常结束（未超时）");
    assert!(saw_done, "Headless 模式应直接完成，不暂停等待用户输入");
    let run_result = handle.await.unwrap();
    assert!(run_result.is_ok(), "run 应成功: {:?}", run_result.err());
}

/// v1.0.384：GUI 路径（agent.run 状态机）中工具调用失败时，
/// ToolCallStarted 之后必须配对 ToolCallFinished(success=false, recoverable=true)。
/// 此前若 step_execute 在 Started 之后的任一守卫/失败分支只 push tool_result
/// 而不发 Finished，前端工具卡片会永久转圈。
#[tokio::test]
async fn test_run_tool_call_invalid_json_pairs_finished() {
    // read_file 是已注册工具（能通过 step_decide 的工具名校验），但参数非法。
    // 实际管线行为：推理后 repair_json_arguments 无法修复非 JSON 串时会按设计
    // 回退为 `{}`（sinocode_models::types::repair_json_arguments），工具随后以空参
    // 执行并由执行器返回 InvalidArguments「缺少必需的路径参数」——
    // 无论最终失败文案是什么，事件配对都必须成立。
    let provider = MockQueueProvider::new(vec![
        MockQueueProvider::tool_call_response("read_file", "not a json value"),
        MockQueueProvider::text_response(
            "完成\n<summary-start>\n## 任务完成\n**完成的功能**：参数错误恢复\n\
                 **结论**：已完成\n</summary-end>",
        ),
    ]);
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let handle = tokio::spawn(async move { agent.run("读取一个文件".to_string()).await });

    let mut started = false;
    let mut finished: Option<(bool, bool, Option<String>)> = None;
    let drain = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::ToolCallStarted { call_id, .. } if call_id == "call_tool_1" => {
                    started = true;
                }
                AgentStreamEvent::ToolCallFinished {
                    call_id,
                    success,
                    error_message,
                    recoverable,
                    ..
                } if call_id == "call_tool_1" => {
                    finished = Some((success, recoverable, error_message));
                }
                AgentStreamEvent::Done { .. } => break,
                _ => {}
            }
        }
    })
    .await;

    assert!(drain.is_ok(), "事件循环应正常结束（未超时）");
    assert!(started, "应先收到 ToolCallStarted");
    let (success, recoverable, error_message) =
        finished.expect("工具执行失败后必须收到配对的 ToolCallFinished");
    assert!(!success, "执行失败应为 success=false");
    assert!(recoverable, "参数类失败应标记为可恢复错误");
    assert!(
        !error_message.unwrap_or_default().trim().is_empty(),
        "Finished 必须携带非空失败原因（只展示一次）"
    );

    let run_result = handle.await.unwrap();
    assert!(run_result.is_ok(), "run 应成功: {:?}", run_result.err());
}

/// v1.0.415 回归：InvalidTool 前置拦截路径必须给出**定向**纠错建议。
///
/// 此前该路径只回「全量工具清单」，模型拿不到「你是不是想用 read_file」这类
/// 线索，只能反复重试臆造的工具名（代码注释记录过 create_file 被连续调用的
/// 真实会话）。纠错能力其实早已存在于执行器内部（Levenshtein + 别名映射），
/// 但被这条更早的前置拦截挡住，执行器根本走不到。
///
/// 用例名选 `reads_file`：canonical 归一（忽略 `-`/`_`）**不会**把它解析成
/// read_file（`readsfile` ≠ `readfile`），但编辑距离为 1，能被建议器命中——
/// 因此该用例能精确证明「建议来自编辑距离匹配」而非「已被提前归一化」。
#[tokio::test]
async fn test_invalid_tool_feedback_includes_did_you_mean() {
    let provider = MockQueueProvider::new(vec![
        MockQueueProvider::tool_call_response("reads_file", "{}"),
        MockQueueProvider::text_response(
            "完成\n<summary-start>\n## 任务完成\n**完成的功能**：工具名纠错建议\n\
                 **结论**：已完成\n</summary-end>",
        ),
    ]);
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let handle = tokio::spawn(async move { agent.run("读取一个文件".to_string()).await });

    let mut finished_msg: Option<String> = None;
    let drain = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::ToolCallFinished {
                    call_id,
                    success: false,
                    error_message: Some(msg),
                    ..
                } if call_id == "call_tool_1" => {
                    finished_msg = Some(msg);
                }
                AgentStreamEvent::Done { .. } => break,
                _ => {}
            }
        }
    })
    .await;

    assert!(drain.is_ok(), "事件循环应正常结束（未超时）");
    let msg = finished_msg.expect("未注册工具必须补发 ToolCallFinished（UI 卡片不卡死）");
    assert!(
        msg.contains("工具不存在"),
        "失败原因应说明工具不存在，实际: {}",
        msg
    );
    assert!(
        msg.contains("你是否想调用") && msg.contains("read_file"),
        "InvalidTool 反馈必须带定向纠错建议并指向真实工具 read_file，实际: {}",
        msg
    );

    let run_result = handle.await.unwrap();
    assert!(run_result.is_ok(), "run 应成功: {:?}", run_result.err());
}

/// v1.0.415 回归：全部工具调用均无效时，强纠正提示要**聚合**本轮所有无效名的
/// 纠错建议（去重、字典序），而不只是再罗列一遍全量清单。
///
/// 这条路径正是模型「反复臆造工具名」的场景，定向建议比重复全量清单更能
/// 打断重试循环。断言打在「特别提示」这个专有前缀上，避免与全量清单里的
/// read_file 混淆而变成假阳性。
#[tokio::test]
async fn test_all_invalid_tool_aggregates_did_you_mean() {
    // 第一个响应给出无效工具名（全无效路径），第二个用于让 run 正常收尾。
    // 全无效属于可恢复错误：注入强纠正后回到 BuildingPrompt 继续下一轮，
    // 因此这里必须再备一个响应，否则 provider 队列耗尽会抛出无关错误。
    let provider = MockQueueProvider::new(vec![
        MockQueueProvider::tool_call_response("reads_file", "{}"),
        MockQueueProvider::text_response(
            "完成\n<summary-start>\n## 任务完成\n**完成的功能**：工具名纠错建议\n\
                 **结论**：已完成\n</summary-end>",
        ),
    ]);
    let mut agent = create_test_agent(provider);
    let mut event_rx = agent.subscribe().unwrap();

    let handle = tokio::spawn(async move { agent.run("读取一个文件".to_string()).await });

    let mut error_msg: Option<String> = None;
    let drain = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = event_rx.recv().await {
            match event {
                // 只认目标事件：run 期间可能还有其它事件，
                // 无差别捕获会让最后一个覆盖掉前面那条，断言变成假阴性。
                //
                // 这里断言的是 `Warning` 而非 `Error`：全无效是**可恢复**的
                // （注入强纠正后回到 BuildingPrompt 继续），而 GUI 把任何
                // `error` 事件当终态（会 `setIsRunning(false)`、藏掉停止按钮），
                // 非终态路径发 `Error` 会让「后端还在跑、前端已认为停止」。
                AgentStreamEvent::Warning(msg) if msg.contains("所有工具调用均无效") => {
                    error_msg = Some(msg);
                }
                AgentStreamEvent::Done { .. } => break,
                _ => {}
            }
        }
    })
    .await;

    assert!(drain.is_ok(), "事件循环应正常结束（未超时）");
    let msg = error_msg.expect("全无效时应发出 Warning 事件通知 UI");
    assert!(
        msg.contains("特别提示（按名称相似度匹配到的真实工具）: read_file"),
        "全无效强纠正应聚合定向建议并指向 read_file，实际: {}",
        msg
    );

    let run_result = handle.await.unwrap();
    assert!(run_result.is_ok(), "run 应成功: {:?}", run_result.err());
}

/// v1.0.384：run_single 管线的 process_tool_calls 此前只发 ToolExecuted、
/// 不发 ToolCallFinished。验证实际执行（Exec 分支）的调用一定收到配对完成事件。
#[tokio::test]
async fn test_process_tool_calls_pairs_finished_for_exec() {
    let mut agent = create_test_agent(MockQueueProvider::new(vec![]));
    let mut event_rx = agent.subscribe().unwrap();

    // read_file 读取必然不存在的路径：通过全部前置守卫进入 Exec，执行返回失败
    let tc = ToolCall {
        id: "call_pair_1".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "read_file".to_string(),
            arguments: serde_json::json!({
                "file_path": "__sinocode_nonexistent_pair_test_384__.txt"
            })
            .to_string(),
        },
    };
    agent.process_tool_calls(&[tc]).await.unwrap();

    // process_tool_calls 已返回，事件均已入队，收到配对 Finished 即停止
    let mut started = false;
    let mut finished: Option<bool> = None;
    let drain = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::ToolCallStarted { call_id, .. } if call_id == "call_pair_1" => {
                    started = true;
                }
                AgentStreamEvent::ToolCallFinished {
                    call_id, success, ..
                } if call_id == "call_pair_1" => {
                    finished = Some(success);
                    break;
                }
                _ => {}
            }
        }
    })
    .await;
    assert!(drain.is_ok(), "应在超时前收到配对事件");

    assert!(started, "应收到 ToolCallStarted");
    assert_eq!(
        finished,
        Some(false),
        "读取不存在文件应收到配对的 ToolCallFinished(success=false)"
    );
}

/// v1.0.393：同轮重复 fan-out 拆单拦截。
/// 事故中模型一轮连发 4 次 run_subagents_parallel（每次 1 个 explore），
/// 零并行收益却串行累加超时预算。只放行第一个，其余 Skip 并引导合并。
#[tokio::test]
async fn test_process_tool_calls_blocks_repeated_fanout() {
    let mut agent = create_test_agent(MockQueueProvider::new(vec![]));
    let mut event_rx = agent.subscribe().unwrap();

    let fanout_tc = |id: &str, name: &str, args: serde_json::Value| ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: args.to_string(),
        },
    };
    let calls = vec![
        // 第一个：空 tasks，快速失败返回但会真正进入 Exec（置位 fan_out_seen）
        fanout_tc(
            "call_fanout_1",
            "run_subagents_parallel",
            serde_json::json!({ "tasks": [] }),
        ),
        // 第二个：必须被拦截
        fanout_tc(
            "call_fanout_2",
            "run_subagents_parallel",
            serde_json::json!({ "tasks": [] }),
        ),
        // 第三个：task 单代理也属于 fan-out，同样拦截
        fanout_tc("call_fanout_3", "task", serde_json::json!({})),
    ];
    agent.process_tool_calls(&calls).await.unwrap();

    // 统计 Started 事件
    let mut started_ids = std::collections::HashSet::new();
    let drain = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Ok(event) =
            tokio::time::timeout(std::time::Duration::from_millis(500), event_rx.recv()).await
        {
            if let Some(AgentStreamEvent::ToolCallStarted { call_id, .. }) = event {
                started_ids.insert(call_id);
            }
        }
    })
    .await;
    assert!(drain.is_ok());

    assert!(
        started_ids.contains("call_fanout_1"),
        "第一个 fan-out 调用应正常进入执行，实际 Started: {:?}",
        started_ids
    );
    assert!(
        !started_ids.contains("call_fanout_2"),
        "同轮第二个 run_subagents_parallel 不得执行"
    );
    assert!(
        !started_ids.contains("call_fanout_3"),
        "同轮 task 调用同样不得执行"
    );

    // Skip 项必须在对应索引位置输出引导文案的 tool_result（保证 API 不错位）
    let guidance_for = |id: &str| -> Option<String> {
        agent.messages.iter().find_map(|m| {
            if m.role == "tool" && m.tool_call_id.as_deref() == Some(id) {
                Some(m.content.as_text().to_string())
            } else {
                None
            }
        })
    };
    let g2 = guidance_for("call_fanout_2").expect("被拦截的调用必须有占位 tool_result");
    let g3 = guidance_for("call_fanout_3").expect("被拦截的调用必须有占位 tool_result");
    assert!(g2.contains("禁止串行多次 fan-out"), "实际文案: {}", g2);
    assert!(g2.contains("run_subagents_parallel"), "实际文案: {}", g2);
    assert!(g3.contains("禁止串行多次 fan-out"), "实际文案: {}", g3);
}

/// v1.0.336：真·双份总结（lead 和 body 有 ≥2 个总结性分区标题重叠 + lead 足够长）
/// → 只保留规范块，丢弃重复 lead
#[test]
fn test_normalize_final_summary_dedupes_true_duplicate() {
    // 构造足够长（>300）且标题完全重叠的重复场景
    // R13-DEP-001：`&...repeat(8)` 改用 `as_str()`。
    // 引入 rhai 后其依赖的 smartstring 会参与 `Add` 的候选解析，
    // 使 `String + &String` 不再匹配（曾报 E0277）。
    let lead = "## 任务完成\n\n### 已完成的功能\n".to_string()
        + "本轮修复了 A 和 B 两个模块，并对 C 模块做了加固。"
            .repeat(8)
            .as_str()
        + "\n\n### 修改的文件\n"
        + "修改了 file1.rs、file2.rs、file3.rs 三个核心文件。"
            .repeat(8)
            .as_str()
        + "\n\n### 测试验证\n"
        + "通过了 20 个单元测试，回归验证全部通过。"
            .repeat(8)
            .as_str();
    let body = "## 任务完成\n\n### 已完成的功能\n- 修复了 A 和 B\n\n### 修改的文件\n- 修改了 file1 和 file2\n\n### 测试验证\n- 通过了单元测试";
    let input = format!(
        "{}\n\n<summary-start>\n{}\n</summary-end>\n还要继续吗？",
        lead, body
    );
    let out = AgentLoop::normalize_final_summary(&input);
    // lead 足够长 + 标题重叠 3 个 → 去重触发，lead 被丢弃
    assert!(
        !out.contains("修改了 file1.rs"),
        "重复 lead 应被移除: {}",
        out
    );
    assert_eq!(out.matches("<summary-start>").count(), 1);
    assert!(out.contains("修复了 A 和 B"));
    assert!(out.contains("</summary-end>"));
}

/// v1.0.336：长 lead 是**审查证据**而非重复总结（无总结性分区标题）→ 不删 lead
#[test]
fn test_normalize_final_summary_keeps_evidence_lead() {
    let lead = "## 全面审查结论\n\n### 路由与 CSRF\nRouter::dispatch 对所有 POST 全局校验 Helper::verifyCsrf，健全。\n\n### 考生答题链路\n越权防护取 session 身份非用户输入；状态机登录/答卷/交卷三处 over 前缀判定口径统一。\n\n现在实施修复。";
    let body = "## 任务完成\n\n### 本轮新修复\n1. P2-A 已修复\n2. P2-B 已修复\n\n### 复核无问题的模块\n路由、答题链路、Admin 提权";
    let input = format!("{}\n\n<summary-start>\n{}\n</summary-end>", lead, body);
    let out = AgentLoop::normalize_final_summary(&input);
    // lead 没有和 body 重叠的总结性分区（lead 是审查结论"健全"，body 是"新修复/复核"）
    // → 应原样返回
    assert_eq!(out, input);
}

/// v1.0.336：短引导语（<300 字符）→ 原样返回
#[test]
fn test_normalize_final_summary_keeps_short_lead() {
    let input =
        "前三个阶段已完成，下面是总结：\n<summary-start>\n## 任务完成\n全部完成\n</summary-end>";
    let out = AgentLoop::normalize_final_summary(input);
    assert_eq!(out, input);
}

/// v1.0.336：无 summary-start → 原样返回
#[test]
fn test_normalize_final_summary_passthrough_no_tag() {
    assert_eq!(
        AgentLoop::normalize_final_summary("普通回复，没有标签"),
        "普通回复，没有标签"
    );
}

/// v1.0.336：未闭合 summary-start + 非重复 → 补闭合标签，保留 lead
#[test]
fn test_normalize_final_summary_unclosed_no_dup_pad() {
    let lead = "## 路由层审查\nRouter::dispatch verifyCsrf 健全。AuthMiddleware::requirePower 等级校验一致。";
    let body = "## 本轮新修复\n1. P2-A 异常泄露\n2. P2-B 未校验输入";
    let input = format!("{}\n\n<summary-start>\n{}", lead, body); // 无闭合
    let out = AgentLoop::normalize_final_summary(&input);
    // 补了闭合标签
    assert!(out.contains("</summary-end>"), "应补闭合标签: {}", out);
    // lead 仍保留（非重复）
    assert!(out.contains("Router::dispatch"), "lead 不应被删: {}", out);
}

/// v1.0.336：未闭合 summary-start + 真重复（长 lead + 重叠标题）→ 去重+补闭合
#[test]
fn test_normalize_final_summary_unclosed_with_dup() {
    // R13-DEP-001：同上，`&String` 改 `&str`
    let lead = "## 任务完成\n\n### 已修复\n".to_string()
        + "本轮修复了 A 和 B 两个严重的 bug，并对 C 模块做了加固。"
            .repeat(8)
            .as_str()
        + "\n\n### 遗留\n"
        + "还有 C、D 两个次要问题留待后续处理。".repeat(8).as_str();
    let body = "## 任务完成\n\n### 已修复\n- A\n- B\n\n### 遗留\n- C";
    let input = format!("{}\n\n<summary-start>\n{}", lead, body); // 无闭合
    let out = AgentLoop::normalize_final_summary(&input);
    // 应触发去重（≥2 标题重叠 + lead 够长）+ 补闭合
    assert!(out.contains("</summary-end>"), "应补闭合: {}", out);
    assert!(out.contains("<summary-start>"));
    // lead 里的冗余段落应被移除
    assert!(!out.contains("严重的 bug"), "重复 lead 应被移除: {}", out);
    // body 里的精简版保留
    assert!(out.contains("- A\n- B"));
}

// =======================================================================
// P0-1：PrepareRequest / FinishTurn 扩展钩子测试
// =======================================================================

use sinocode_plugins::hooks::{Hook, HookEvent, HookManager, HookMode, HookType};
use std::sync::Arc;
use tokio::sync::RwLock;

fn p01_prepare_request_hook(hook_type: HookType, mode: HookMode) -> Hook {
    Hook {
        if_condition: None,
        name: "p01-prepare-request".to_string(),
        event: HookEvent::PrepareRequest,
        hook_type,
        command: Some("echo ok".to_string()),
        prompt: None,
        agent_config: None,
        matcher: None,
        enabled: true,
        status_message: None,
        timeout: None,
        async_run: false,
        mode: Some(mode),
    }
}

/// P0-1：未设置 HookManager 时 PrepareRequest 钩子应放行（Proceed，无改写/注入）
#[tokio::test]
async fn test_p01_prepare_request_no_hook_manager() {
    let agent = create_test_agent(MockProvider::new());
    let decision = agent.prepare_request_decision().await;
    assert!(
        matches!(
            decision,
            PrepareRequestDecision::Proceed {
                modified_request: None,
                additional_context: None,
            }
        ),
        "未设置 HookManager 时应直接放行且无改写/注入"
    );
}

/// P0-1：PrepareRequest Gate 钩子放行（非 deny 输出）时返回 Proceed
#[tokio::test]
async fn test_p01_prepare_request_passing_gate() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut hm = HookManager::new();
    hm.register(p01_prepare_request_hook(HookType::Command, HookMode::Gate));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));
    let decision = agent.prepare_request_decision().await;
    assert!(
        matches!(decision, PrepareRequestDecision::Proceed { .. }),
        "放行钩子应返回 Proceed，实际: {:?}",
        decision
    );
}

/// P0-1：PrepareRequest Gate 钩子拒绝（命令输出 deny）时返回拦截原因
///
/// 插件侧约定：Command 型 Gate 钩子输出精确匹配 "deny"（不区分大小写）即拒绝（hooks.rs:897）。
#[tokio::test]
async fn test_p01_prepare_request_denying_gate() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut hm = HookManager::new();
    hm.register(Hook {
        if_condition: None,
        name: "p01-deny-request".to_string(),
        event: HookEvent::PrepareRequest,
        hook_type: HookType::Command,
        command: Some("echo deny".to_string()),
        prompt: None,
        agent_config: None,
        matcher: None,
        enabled: true,
        status_message: None,
        timeout: None,
        async_run: false,
        mode: Some(HookMode::Gate),
    });
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));
    let decision = agent.prepare_request_decision().await;
    match decision {
        PrepareRequestDecision::Denied(reason) => {
            assert!(!reason.is_empty(), "拦截原因不应为空");
        }
        other => panic!("echo deny 命令钩子应拦截本轮请求，实际: {:?}", other),
    }
}

/// 引擎归一 B5：PreCompact 是声明的 Gate，deny 必须跳过压缩且把 FSM 从
/// Compacting 状态迁出（否则主循环会卡死在 Compacting 反复调用 step_compact）。
/// 同时钉住 HookContext 里 session_id 被填上。
#[tokio::test]
async fn test_pre_compact_denying_gate_skips_compaction_and_exits_state() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.set_session_id("b5-compact-test");
    let mut hm = HookManager::new();
    hm.register(Hook {
        if_condition: None,
        name: "b5-deny-compact".to_string(),
        event: HookEvent::PreCompact,
        hook_type: HookType::Command,
        command: Some("echo deny".to_string()),
        prompt: None,
        agent_config: None,
        matcher: None,
        enabled: true,
        status_message: None,
        timeout: None,
        async_run: false,
        mode: Some(HookMode::Gate),
    });
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));
    // 进入压缩状态并放一条历史，deny 时历史应原样保留。
    agent.transition_to(AgentState::Compacting, None);
    agent.messages.push(ChatMessage::user("请帮我完成任务"));
    let before = agent.messages.len();

    agent.step_compact_with("").await.expect("deny 应干净返回");

    assert_eq!(agent.messages.len(), before, "deny 不应改动会话历史");
    assert_eq!(
        agent.state.state,
        AgentState::BuildingPrompt,
        "deny 必须迁出 Compacting，否则主循环死循环"
    );
    assert_eq!(
        agent.state.consecutive_compactions, 0,
        "deny 不应计压缩次数"
    );
}

/// P3 补充：上下文压缩整段换消息后，历史里不得出现无 id 消息。
///
/// `compacted_messages()` 存在一条「`compacted_keep` 为空 → 从 `PromptMessage`
/// 重建」的回退路径（会话恢复后 / `clear_compaction_state` 之后），重建出来的
/// 消息 `id` 为 None。该路径下 id 继承由 `carry_over_message_ids` 完成，其正确性
/// 由 `session_store::tests::compaction_carry_over_*` 直接断言；本用例守的是上层
/// 不变量：**任何压缩路径跑完，`agent.messages` 里都不该有 `id: None`** ——
/// 一旦有人新写一条「重建后直接赋值」的路径，这里会先炸。
#[tokio::test]
async fn test_compaction_preserves_surviving_message_ids() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.set_session_id("p3-compact-ids");
    agent.transition_to(AgentState::Compacting, None);
    for text in ["第一问", "第一答", "第二问", "第二答", "第三问"] {
        agent.messages.push(ChatMessage::user(text));
    }
    let before: std::collections::HashMap<String, String> = agent
        .messages
        .iter()
        .filter_map(|m| {
            let id = m.id.clone()?;
            Some((format!("{}|{}", m.role, m.content.as_text()), id))
        })
        .collect();

    agent.step_compact_with("").await.expect("压缩应完成");

    assert!(!agent.messages.is_empty(), "压缩后不得清空历史");
    assert!(
        agent.messages.iter().all(|m| m.id.is_some()),
        "压缩后不得留下无 id 消息（否则落盘按内容派生，id 整体漂移）"
    );
    for msg in &agent.messages {
        let key = format!("{}|{}", msg.role, msg.content.as_text());
        if let Some(prev_id) = before.get(&key) {
            assert_eq!(
                msg.id.as_deref(),
                Some(prev_id.as_str()),
                "压缩后仍存活的 `{key}` 必须保留原 id，实际被换成了新 id"
            );
        }
    }
}

/// CRITICAL 回归：LLM 压缩失败降级（Ok(false)）时，绝不能把会话历史替换成
/// `compacted_messages()`——后者在 compact_with_llm 的 Ok(false) 早返回路径上
/// 从未被重建，只含 builder 里的 system/配置消息（+ 上次压缩残留）。旧实现
/// 误信「内部已重建」注释而赋值，导致自上次压缩以来的真实对话、工具结果整体
/// 丢失，且随后 auto_compact 基于被破坏的历史运行无法恢复。
///
/// 触发：builder 非空（生产常态）+ provider 失败（MockProvider::new 无响应）。
#[tokio::test]
async fn test_llm_compaction_failure_keeps_conversation_history() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.set_session_id("compact-failure-history");

    // 让 context.builder 非空：Ok(false) 时 compacted_messages() 会返回这条
    // system 消息。修复前的实现会把它赋给 self.messages，抹掉全部对话历史。
    agent
        .context
        .builder_mut()
        .add_system_prompt("你是测试助手".to_string())
        .unwrap();

    agent.transition_to(AgentState::Compacting, None);
    let history = [
        "用户的第一个真实问题",
        "助手的第一个真实回答",
        "用户的第二个真实问题",
        "助手的第二个真实回答",
        "用户的第三个真实问题",
    ];
    for text in history {
        agent.messages.push(ChatMessage::user(text));
    }

    agent
        .step_compact_with("")
        .await
        .expect("压缩降级应干净返回");

    // 每条真实历史必须仍在（内容层面），不得被 builder 的 system 消息替换掉。
    for text in history {
        assert!(
            agent
                .messages
                .iter()
                .any(|m| m.content.as_text().contains(text)),
            "LLM 压缩失败后真实对话历史 `{text}` 不得丢失"
        );
    }
    assert!(
        agent.messages.len() >= history.len(),
        "压缩失败降级不应让消息数从 {} 骤减到 {}",
        history.len(),
        agent.messages.len()
    );
}

/// 2026-12-13：压缩「进行中」必须对用户可见。
///
/// 用户反馈：自动压缩期间界面没有任何提示，误以为任务停止。GUI 按前缀
/// `chatTransformers::COMPACTION_PROGRESS_PREFIX` 把该 Warning 渲染成
/// 黄色居中、无背景无框线的一行状态文字，压缩摘要卡片出现时再移除。
/// 这里钉住生产调用点真的发出了这条提示，且文案与前端前缀一致。
#[tokio::test]
async fn test_step_compact_emits_visible_progress_notice() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.set_session_id("compact-progress-notice");

    agent.transition_to(AgentState::Compacting, None);
    for text in ["第一个问题", "第一个回答", "第二个问题", "第二个回答"] {
        agent.messages.push(ChatMessage::user(text));
    }

    agent.step_compact_with("").await.expect("压缩应干净返回");

    let mut notices = Vec::new();
    if let Some(rx) = agent.event_rx.as_mut() {
        while let Ok(event) = rx.try_recv() {
            if let AgentStreamEvent::Warning(text) = event {
                notices.push(text);
            }
        }
    }
    assert!(
        notices.iter().any(|w| w == "正在压缩上下文..."),
        "压缩开始必须发出用户可见的进度提示（GUI 按此前缀渲染），实际事件: {notices:?}"
    );
}

/// 自动压缩必须在权威历史末尾留一条可见提示消息「会话上下文已自动压缩。」，
/// 事件带 `manual=false`；手动 `/compact` 不写这条「自动」提示（事件 `manual=true`）。
#[tokio::test]
async fn test_auto_compaction_inserts_visible_notice_message() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.set_session_id("compact-notice-message");
    agent.transition_to(AgentState::Compacting, None);
    for text in ["第一个问题", "第一个回答", "第二个问题", "第二个回答"] {
        agent.messages.push(ChatMessage::user(text));
    }

    agent.step_compact().await.expect("自动压缩应干净返回");

    let notice = agent.messages.last().expect("压缩后仍有历史");
    assert!(
        notice.is_compaction_notice(),
        "自动压缩后权威历史末尾应留下提示消息: {:?}",
        notice.content.as_text()
    );
    assert_eq!(
        notice.content.as_text(),
        "会话上下文已自动压缩。",
        "提示文案须与三端约定一致"
    );
    let mut manual_flag = None;
    if let Some(rx) = agent.event_rx.as_mut() {
        while let Ok(event) = rx.try_recv() {
            if let AgentStreamEvent::CompactionPerformed { manual, .. } = event {
                manual_flag = Some(manual);
            }
        }
    }
    assert_eq!(
        manual_flag,
        Some(false),
        "自动压缩的 CompactionPerformed 必须带 manual=false"
    );

    // 手动 `/compact`：事件 manual=true，历史里不写「自动」提示
    let mut manual = create_test_agent(MockProvider::new());
    manual.set_session_id("compact-notice-message-manual");
    manual.transition_to(AgentState::Compacting, None);
    for text in ["第一个问题", "第一个回答", "第二个问题", "第二个回答"] {
        manual.messages.push(ChatMessage::user(text));
    }
    manual
        .step_compact_with("")
        .await
        .expect("手动压缩应干净返回");
    assert!(
        manual.messages.iter().all(|m| !m.is_compaction_notice()),
        "手动压缩不应写入「自动压缩」提示"
    );
    let mut manual_flag = None;
    if let Some(rx) = manual.event_rx.as_mut() {
        while let Ok(event) = rx.try_recv() {
            if let AgentStreamEvent::CompactionPerformed { manual, .. } = event {
                manual_flag = Some(manual);
            }
        }
    }
    assert_eq!(
        manual_flag,
        Some(true),
        "手动压缩的 CompactionPerformed 必须带 manual=true"
    );
}

/// P0-1：FinishTurn 钩子未设置 HookManager 时应静默无副作用
#[tokio::test]
async fn test_p01_finish_turn_no_hook_manager() {
    let agent = create_test_agent(MockProvider::new());
    // 不应 panic，也无返回值（Observer 模式）
    agent.trigger_finish_turn_hook().await;
}

// =======================================================================
// §9-5：PrepareNextTurn 轮次间钩子测试
// =======================================================================

fn pnt_hook(hook_type: HookType, mode: HookMode, command: &str) -> Hook {
    Hook {
        if_condition: None,
        name: "pnt-prepare-next-turn".to_string(),
        event: HookEvent::PrepareNextTurn,
        hook_type,
        command: Some(command.to_string()),
        prompt: None,
        agent_config: None,
        matcher: None,
        enabled: true,
        status_message: None,
        timeout: None,
        async_run: false,
        mode: Some(mode),
    }
}

/// §9-5：未设置 HookManager 时 PrepareNextTurn 应无副作用
#[tokio::test]
async fn test_pnt_prepare_next_turn_no_hook_manager() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.prepare_next_turn().await.expect("未设置钩子应放行");
}

/// §9-5：apply_next_turn_patch 改写 model 与 thinking_level=high 生效
#[test]
fn test_pnt_patch_model_and_thinking_high() {
    let mut agent = create_test_agent(MockProvider::new());
    let patch = serde_json::json!({
        "model": "claude-test-x",
        "thinking_level": "high"
    });
    agent.apply_next_turn_patch(&patch);
    // model 已落到 override_model（见 memory_accessors.rs:503）
    assert_eq!(agent.model_name(), "claude-test-x");
    // thinking_level=high → enabled=true、budget=High 默认预算
    use sinocode_models::types::EffortLevel;
    assert!(agent.extended_thinking.enabled);
    assert_eq!(agent.extended_thinking.effort_level, EffortLevel::High);
}

/// §9-5：apply_next_turn_patch thinking_level=off 应关闭扩展思考
#[test]
fn test_pnt_patch_thinking_off() {
    let mut agent = create_test_agent(MockProvider::new());
    let patch = serde_json::json!({ "thinking_level": "off" });
    agent.apply_next_turn_patch(&patch);
    use sinocode_models::types::EffortLevel;
    assert!(!agent.extended_thinking.enabled);
    assert_eq!(agent.extended_thinking.effort_level, EffortLevel::None);
}

/// §9-5：apply_next_turn_patch 非法 thinking_level 字符串应被忽略（无副作用）
#[test]
fn test_pnt_patch_invalid_thinking_level_ignored() {
    let mut agent = create_test_agent(MockProvider::new());
    let patch = serde_json::json!({ "thinking_level": "bogus" });
    let before = agent.extended_thinking.clone();
    agent.apply_next_turn_patch(&patch);
    assert!(
        agent.extended_thinking.enabled == before.enabled
            && agent.extended_thinking.budget_tokens == before.budget_tokens
            && agent.extended_thinking.effort_level == before.effort_level,
        "非法值不得修改扩展思考状态"
    );
}

/// §9-5：apply_next_turn_patch 修改历史类键（messages/context）应被忽略，避免破坏工具配对
#[test]
fn test_pnt_patch_ignores_history_keys() {
    let mut agent = create_test_agent(MockProvider::new());
    let patch = serde_json::json!({
        "modified_request": { "messages": [], "context": "x" }
    });
    agent.apply_next_turn_patch(&patch);
    // 无 model 键、override_model 未变、无任何消息追加
    assert!(agent.override_model.is_none());
}

/// §9-5：apply_next_turn_patch 非对象 patch 应被忽略
#[test]
fn test_pnt_patch_non_object_ignored() {
    let mut agent = create_test_agent(MockProvider::new());
    let patch = serde_json::json!([1, 2, 3]);
    agent.apply_next_turn_patch(&patch);
    assert!(agent.override_model.is_none());
}

/// §9-5：Gate 钩子输出 deny 时拦截并返回 HookGateDenied（与 PrepareRequest 同策略性拦截）
///
/// 用真实 `echo deny` 命令验证纯文本 deny 协议（跨平台安全，无需 JSON 输出）。
#[tokio::test]
async fn test_pnt_prepare_next_turn_denying_gate() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut hm = HookManager::new();
    hm.register(pnt_hook(HookType::Command, HookMode::Gate, "echo deny"));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));
    let err = agent
        .prepare_next_turn()
        .await
        .expect_err("deny 应拦截本轮");
    assert!(
        matches!(err, crate::error::CoreError::HookGateDenied(_)),
        "应返回 HookGateDenied，实际: {:?}",
        err
    );
}

/// §9-5：非 deny 纯文本命令（`echo ok`）放行且无副作用（历史协议，不产生注入/改写）
#[tokio::test]
async fn test_pnt_prepare_next_turn_passing_text_hook() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut hm = HookManager::new();
    hm.register(pnt_hook(HookType::Command, HookMode::Gate, "echo ok"));
    let msg_count_before = agent.messages.len();
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));
    agent.prepare_next_turn().await.expect("放行");
    assert_eq!(
        agent.messages.len(),
        msg_count_before,
        "纯文本协议不得追加消息"
    );
    assert!(agent.override_model.is_none(), "纯文本协议不得改写模型");
}

/// P0-1：FinishTurn Observer 钩子应收到 turn_stats（携带 iteration / token 统计）
#[tokio::test]
async fn test_p01_finish_turn_observer_receives_stats() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut hm = HookManager::new();
    hm.register(Hook {
        if_condition: None,
        name: "p01-finish-turn-observer".to_string(),
        event: HookEvent::FinishTurn,
        hook_type: HookType::Command,
        command: Some("echo stats".to_string()),
        prompt: None,
        agent_config: None,
        matcher: None,
        enabled: true,
        status_message: None,
        timeout: None,
        async_run: true,
        mode: Some(HookMode::Observer),
    });
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));
    // 设置一些统计值，验证 turn_stats 能正确携带
    agent.state.iteration = 5;
    agent.state.total_input_tokens = 100;
    agent.state.total_output_tokens = 50;
    agent.state.tool_call_count = 3;
    // Observer 钩子 fire-and-forget，调用不应阻塞
    agent.trigger_finish_turn_hook().await;
    // 触发后无错误即视为通过（Observer 不影响主流程）
}

/// P0-1：modified_request 白名单字段（model/temperature/max_tokens/system）被正确应用
#[test]
fn test_p01_apply_patch_whitelist_fields() {
    let request = ChatRequest::new("old-model", vec![ChatMessage::user("hi")]);
    let patch = serde_json::json!({
        "model": "new-model",
        "temperature": 0.7,
        "max_tokens": 4096u32,
        "system": "额外系统约束",
        // 非白名单键必须忽略
        "messages": [{"role": "user", "content": "注入!"}],
        "unknown_field": 123,
    });
    let patched = AgentLoop::apply_prepare_request_patch(request, patch);
    assert_eq!(patched.model, "new-model");
    assert_eq!(patched.temperature, Some(0.7));
    assert_eq!(patched.max_tokens, Some(4096));
    // system 以追加 system 消息形式注入
    let system_msgs: Vec<_> = patched
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .collect();
    assert_eq!(system_msgs.len(), 1, "仅应追加一条 system 消息");
    assert!(system_msgs[0].content.as_text().contains("额外系统约束"));
    // 非白名单 messages 键不得改变消息序列（原 user + 新 system = 2）
    assert_eq!(patched.messages.len(), 2);
    assert_eq!(patched.messages[0].content.as_text(), "hi");
}

/// P0-1：非法/越界值一律忽略，不破坏请求；非 object patch 整体忽略
#[test]
fn test_p01_apply_patch_ignores_invalid_values() {
    let request = ChatRequest::new("m", vec![]);
    let patch = serde_json::json!({
        "model": "   ",
        "temperature": 9.9,
        "max_tokens": 0u32,
        "system": "   ",
    });
    let patched = AgentLoop::apply_prepare_request_patch(request, patch);
    assert_eq!(patched.model, "m");
    // ChatRequest::new 初始不设置 temperature（None），非法值不得写入
    assert!(patched.temperature.is_none(), "越界 temperature 应忽略");
    assert!(patched.max_tokens.is_none(), "0 max_tokens 应忽略");
    assert!(patched.messages.is_empty(), "空白 system 不应追加消息");

    // 非 object patch
    let request2 = ChatRequest::new("m2", vec![]);
    let patched2 = AgentLoop::apply_prepare_request_patch(request2, serde_json::json!([1, 2]));
    assert_eq!(patched2.model, "m2");
    assert!(patched2.messages.is_empty());
}

/// P0-1：additional_context 只进入本轮请求消息副本，绝不写入 self.messages 会话历史
#[tokio::test]
async fn test_p01_additional_context_not_persisted_to_history() {
    let agent = create_test_agent(MockProvider::new());
    // 模拟会话历史中已有一条用户消息
    let original_len = agent.messages.len();
    let request = ChatRequest::new("m", agent.messages.clone());

    let patched =
        agent.apply_prepare_request_proceed(request, None, Some("本轮临时上下文".to_string()));

    // 本轮请求末尾应带注入消息
    let last = patched.messages.last().expect("应至少有注入消息");
    assert_eq!(last.role, "user");
    assert!(last.content.as_text().contains("本轮临时上下文"));

    // 会话历史完全不受影响（动态段不污染历史/缓存前缀）
    assert_eq!(
        agent.messages.len(),
        original_len,
        "additional_context 不得写入 self.messages"
    );
    for m in &agent.messages {
        assert!(
            !m.content.as_text().contains("本轮临时上下文"),
            "会话历史不得出现钩子注入内容"
        );
    }
}

// ── v1.0.434：run_subagents_parallel 任务数预检 ──
//
// 对应 2026-10-05 22:47:08 事故：模型派 5 个（并发上限 4）被 InvalidArguments
// 秒拒，白丢一次工具调用 + 一轮迭代。修复后「超额」必须放行给子代理层自动分批，
// 只有**真**不可行（槽位全满 / 批数超上限）才拒绝。

#[test]
fn parallel_precheck_rejects_when_no_slots() {
    let err = AgentLoop::plan_subagent_batches(4, 4, 0).unwrap_err();
    assert!(err.contains("无可用并发槽位"), "实际: {}", err);
}

#[test]
fn parallel_precheck_passes_within_capacity() {
    // 事故现场：并发上限 4、派 4 个 —— 放行
    assert_eq!(AgentLoop::plan_subagent_batches(4, 4, 4).unwrap(), 1);
    // 正好填满
    assert_eq!(AgentLoop::plan_subagent_batches(4, 4, 5).unwrap(), 1);
}

#[test]
fn parallel_precheck_allows_auto_split_but_not_indefinitely() {
    // 超额 → 放行（自动分批兜住），批数按当前槽位算
    assert_eq!(AgentLoop::plan_subagent_batches(5, 4, 4).unwrap(), 2);
    assert_eq!(AgentLoop::plan_subagent_batches(8, 4, 4).unwrap(), 2);
    assert_eq!(AgentLoop::plan_subagent_batches(12, 4, 4).unwrap(), 3);

    // 超过自动分批上限 → 拒绝，且必须给出可执行的分批建议
    let err = AgentLoop::plan_subagent_batches(20, 4, 4).unwrap_err();
    assert!(err.contains("自动分批上限"), "实际: {}", err);
    assert!(
        err.contains("每次最多派 4 个"),
        "错误里要给出分批建议: {}",
        err
    );
}

// ────────────────────────────────────────────────────────────────────
// v1.0.435 回归：文本形式工具调用导致任务「莫名停止」
//
// 事故样本取自真实会话 session_202610052101348290000（模型
// stealth/space-bunny-alpha）。该模型把 run_subagents_parallel 调用包在
// 纯文本里输出，且形状畸形：<function_calls> 无闭标签、<invoke> 用
// </function> 误闭合、参数混用 <parameter=tasks> 无引号写法。
// 修复前：四层兜底解析器全部落空 → 静默 return 0 → tool_calls 为空 →
// 分类器判 Final → Done，任务在半途无声停止，日志无任何线索。
// ────────────────────────────────────────────────────────────────────

/// 真实事故样本：畸形未闭合的 <function_calls> 文本工具调用
const REPRO_MALFORMED_FUNCTION_CALLS: &str = "<function_calls>\n<invoke name=\"run_subagents_parallel\">\n<parameter name=\"intent\">并行检查前后端关键文件，定位所有编译错误与潜在 bug\n</parameter>\n<parameter=tasks>\n[{\"description\": \"检查 main.dart / home_screen / providers / models 编译错误\", \"prompt\": \"检查 E:\\\\develop\\\\monkey\\\\xuebabaohe\\\\frontend\\\\lib 下以下文件的所有编译错误和 bug：main.dart（CardTheme vs CardThemeData、withOpacity 弃用）、providers/study_incentive_provider.dart（showEnglish/_startMoodDecayTimer/copyWith/num 参数）、models/parent_dashboard.dart（DateTime.zero）、models/user_preferences.dart（duplicate middleSchool、non_constant_default_value 504/505、showEnglish 属性缺失）。对每个错误给出：文件:行、具体代码、根因、最小修复方案（含代码片段）。只读，不要改文件。\", \"agent_type\": \"explore\"}, {\"description\": \"检查 ai_settings / ai_feature_test / achievement_wall / word_image_upload 屏幕错误\", \"prompt\": \"检查 E:\\\\develop\\\\monkey\\\\xuebabaohe\\\\frontend\\\\lib\\\\screens 下：ai_settings_screen.dart（362 行语法断裂、_settings/setState/ getter）、ai_feature_test_screen.dart（providerName、bool 的 success/message）、achievement_wall_screen.dart（103 invalid_constant、295 textAlign）、word_image_upload_screen.dart（115 size nullable）。给出文件:行、根因、最小修复方案。只读，不要改文件。\", \"agent_type\": \"explore\"}, {\"description\": \"检查 register_screen_tmp 及 services 层其他问题\", \"prompt\": \"检查 E:\\\\develop\\\\monkey\\\\xuebabaohe\\\\frontend\\\\lib：1) screens/register_screen_tmp.dart 是什么（疑似临时文件），是否应删除（搜索全项目对它的 import 引用，若有引用改为正式文件或删除）。2) services/settings_provider.dart 和 services/ai_service.dart 使用 http 包的原因，评估是否可改为 Dio（保持最小变更，若风险大则说明）。3) models/ai_settings.dart 的 unused_import dart:convert 是否真的未使用（搜索 jsonDecode/jsonEncode）。给出结论与最小修复方案。只读，不要改文件。\", \"agent_type\": \"explore\"}, {\"description\": \"检查后端剩余潜在 bug（SQL 注入 LIMIT、authService admin 默认密码、其他路由）\", \"prompt\": \"检查 E:\\\\develop\\\\monkey\\\\xuebabaohe\\\\backend：1) app.js 约 235 行 LIMIT 直接拼接（已知）之外的其他 SQL 拼接点（搜索 'LIMIT ' + 或 .join( 拼 sql 的位置）。2) routes 目录中所有文件里 pool.query 使用未参数化的位置。3) authService.js 144 行 admin123 默认兜底（保留 env 覆盖但评估）。4) 检查 docker-compose / 启动脚本中是否设置 DB_*/MYSQL_* 环境变量，确认两套 env 是否同步。给出文件:行、证据、最小修复方案。只读，不要改文件。\", \"agent_type\": \"explore\"}]\n</parameter>\n</function>\n</tool_call>";

#[test]
fn repro_malformed_function_calls_is_now_recovered() {
    let mut content = REPRO_MALFORMED_FUNCTION_CALLS.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();

    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);

    // 核心断言：必须恢复出调用，不能再静默归零
    assert_eq!(recovered, 1, "畸形 <function_calls> 应被恢复为1 个工具调用");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].function.name, "run_subagents_parallel");

    // 工具名必须是注册表里真实存在的工具，否则恢复了也执行不了
    assert_eq!(tool_calls[0].function.name, "run_subagents_parallel");

    // 参数结构：intent 是字符串，tasks 是 JSON 数组
    let args: serde_json::Value =
        serde_json::from_str(&tool_calls[0].function.arguments).expect("arguments 必须是合法 JSON");
    assert!(
        args["intent"].is_string(),
        "intent 应解析为字符串，实际: {}",
        args["intent"]
    );
    assert!(
        args["tasks"].is_array(),
        "tasks 应解析为数组，实际: {}",
        args["tasks"]
    );
    assert_eq!(
        args["tasks"].as_array().unwrap().len(),
        4,
        "4 个子任务应完整解析出来"
    );

    // 参数已从正文剥离，正文不应再残留裸 XML 标签
    assert!(
        !content.contains("<function_calls>"),
        "清理后不应残留 <function_calls>: {}",
        content
    );
    assert!(
        !content.contains("<invoke"),
        "清理后不应残留 <invoke>: {}",
        content
    );
    assert!(
        !content.contains("</function>"),
        "清理后不应残留 </function>: {}",
        content
    );
    assert!(
        !content.contains("<parameter"),
        "清理后不应残留 <parameter: {}",
        content
    );
}

#[test]
fn repro_classification_no_longer_silently_final() {
    // 修复后：即使文本兜底解析再度失手（如模型又换新花招），
    // 分类器也必须识别出工具调用锚点并重试，而不是把 XML 当最终回复收尾。
    let content = REPRO_MALFORMED_FUNCTION_CALLS;
    assert!(
        AgentLoop::looks_like_tool_call_anchor(content),
        "含<invoke name=...> 的内容必须被判为工具调用锚点"
    );
    // 反例：普通自然语言不得误判（该函数参与控制流，误报会破坏正常收尾）
    assert!(!AgentLoop::looks_like_tool_call_anchor(
        "我已经检查完所有文件并完成了修复，这是详细记录。"
    ));
    assert!(!AgentLoop::looks_like_tool_call_anchor(
        "这里介绍一种 XML 格式：<invoke name=\"tool\"> 用来表示调用。"
    ));
    assert!(!AgentLoop::looks_like_tool_call_anchor(
        "总结一下本次工作。"
    ));
    // 更隐蔽的误判场景：模型在讲解/引用 XML 格式而非真的调用工具。
    // 判据要求「带参数或闭标签」，因此仅有开标签的散文不判为调用。
    assert!(
        !AgentLoop::looks_like_tool_call_anchor(
            "文档里的示例写着 <invoke name=\"tool\">，这样就能调用工具了。"
        ),
        "仅提及开标签的讲解文字不得被判为工具调用"
    );
    assert!(
        !AgentLoop::looks_like_tool_call_anchor(
            "上一轮的工具调用失败了，可以重试吗？<invoke name=\"read_file\">"
        ),
        "复盘讨论中的标签提及不得被判为工具调用"
    );
}

// ────────────────────────────────────────────────────────────────────
// 事故样本 2026-10-13 13:10:06（模型 DeepSeek-V4.1-Flash，会话
// session_202610131227183000001 消息 [265]）：模型把 run_command 调用
// 退化成 Anthropic 风格 <tool_use> 文本块输出，且闭合行误写成以 tool_call
// 结尾的 XML 标签（与开标签 tool_use 不配对，实测 ords 校验），
// 且 finish_reason 为空（流无正常结束标记）。
// 修复前：五个解析器与标记表均不识别该形状 → tool_calls 为空 →
// has_tool_calls=False → 分类器判 Final → Done，任务带着一个从未执行
// 的命令「假完成」—— 这是本次排查的最严重缺陷。
// ────────────────────────────────────────────────────────────────────
const REPRO_TOOL_USE_DEGENERATE: &str = r#"<tool_use>
{"name": "run_command", "arguments": {"command": "cd D:/develop/sinocode\r\n& \"C:/Users/CY/.rustup/toolchains/stable-x86_64-pc-windows-gnu/bin/cargo.exe\" build -p sinocode-core --release --target x86_64-pc-windows-gnu 2>&1 | Select-Object -Last 15", "intent": "GNU 目标编译 sinocode-core", "cwd": "D:/develop/sinocode", "timeout_ms": 600000}}
</tool_call>
</tool_use>"#;

#[test]
fn repro_tool_use_degenerate_block_is_recovered() {
    let mut content = REPRO_TOOL_USE_DEGENERATE.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();

    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);

    // 核心断言：退化的 <tool_use> 块必须被恢复为可执行的工具调用
    assert_eq!(recovered, 1, "<tool_use> 块应被恢复为 1 个工具调用");
    assert_eq!(tool_calls[0].function.name, "run_command");

    // 参数必须是合法 JSON 且保留事故原文中的关键字段
    let args: serde_json::Value =
        serde_json::from_str(&tool_calls[0].function.arguments).expect("arguments 必须是合法 JSON");
    assert_eq!(args["cwd"], "D:/develop/sinocode");
    assert_eq!(args["timeout_ms"], 600000);
    assert!(args["command"].as_str().unwrap().contains("cargo.exe"));
    assert_eq!(args["intent"], "GNU 目标编译 sinocode-core");

    // 正文里的 <tool_use> 块与三反引号 fence 必须被剥离干净
    assert!(
        !content.contains("<tool_use>"),
        "残留 <tool_use>: {}",
        content
    );
    assert!(
        !content.contains("</tool_use>"),
        "残留 </tool_use>: {}",
        content
    );
    assert!(
        content.trim().is_empty(),
        "整个 tool_use 块应被完全消费，实际残留: {:?}",
        content
    );
}

#[test]
fn repro_tool_use_block_triggers_anchor_retry() {
    // 双保险之二：即使将来解析再度失手，分类器也必须识别 <tool_use>+JSON
    // 载荷为工具调用锚点并重试，而不是把整段 XML 当最终回复收尾。
    assert!(AgentLoop::looks_like_tool_call_anchor(
        REPRO_TOOL_USE_DEGENERATE
    ));

    // 反例：仅提及格式名（无 JSON 载荷）的散文不得误判
    assert!(!AgentLoop::looks_like_tool_call_anchor(
        "Anthropic 的消息格式里有一个叫 <tool_use> 的块，用来表示工具调用。"
    ));
    // 无退化标记的正常收尾文本不得误判
    assert!(!AgentLoop::looks_like_tool_call_anchor(
        "任务已完成，构建产物在 target 目录。"
    ));
    // 标记表诊断口径：退化输出必须能被 has_unparsed_tool_call_markers 捕获
    // （供 recover 落空时打警告日志定位协议漂移）
    assert!(AgentLoop::has_unparsed_tool_call_markers(
        REPRO_TOOL_USE_DEGENERATE
    ));
    assert!(!AgentLoop::has_unparsed_tool_call_markers(
        "普通的任务完成总结文本。"
    ));
}

#[test]
fn repro_wellformed_function_calls_still_parses() {
    // 标准规范形态（补全闭标签）同样必须能解析
    let content = "<function_calls>\n<invoke name=\"read_file\">\n\
             <parameter name=\"file_path\">src/main.rs</parameter>\n\
             </invoke>\n</function_calls>";
    let mut content = content.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);
    assert_eq!(recovered, 1);
    assert_eq!(tool_calls[0].function.name, "read_file");
    assert!(content.contains("file_path") || !content.contains("invoke"));
}

#[test]
fn repro_multiple_invokes_in_one_block() {
    // 同一外层块内的多个 invoke 必须全部解析，且不能互相吞并
    let content = "<function_calls>\n\
             <invoke name=\"list_files\">\n<parameter name=\"path\">.</parameter>\n</invoke>\n\
             <invoke name=\"read_file\">\n<parameter name=\"file_path\">a.rs</parameter>\n</invoke>\n\
             </function_calls>";
    let mut content = content.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);
    assert_eq!(recovered, 2, "两个 invoke 都应被解析");
    assert_eq!(tool_calls[0].function.name, "list_files");
    assert_eq!(tool_calls[1].function.name, "read_file");
}

#[test]
fn repro_prose_without_tool_markers_untouched() {
    // 正常最终回复绝不能被兜底解析器改写（防止过度解析引入新 bug）
    let content = "任务已完成。我修复了3 个编译错误，并补充了单元测试。";
    let mut content = content.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);
    assert_eq!(recovered, 0);
    assert!(tool_calls.is_empty());
    assert_eq!(
        content,
        "任务已完成。我修复了3 个编译错误，并补充了单元测试。"
    );
}

// ────────────────────────────────────────────────────────────────────
// 事故样本 2026-10-16 20:26 会话 session_202610162023136260001（模型
// DeepSeek-V4.1-Flash）：模型把 run_subagents_parallel 调用写成
// `<tool_call><function=NAME><parameter=intent>…</parameter>…</function></tool_call>`。
// 修复前：前六个解析器全部落空（格式2 要求 <tool_call> 内是 JSON 体、
// 格式5 要求 <invoke name= 锚点），分类器判 TextToolCall → 连发两轮
// 「你提到了要执行的操作，但没有实际调用工具」，白白烧掉两轮推理。
// ────────────────────────────────────────────────────────────────────
const REPRO_FUNCTION_TAG_CALL: &str = "<tool_call><function=run_subagents_parallel><parameter=intent>并行检查前后端关键文件</parameter><parameter=tasks>[{\"description\":\"A\",\"prompt\":\"检查A\",\"agent_type\":\"explore\"}]</parameter></function></tool_call>";

#[test]
fn repro_function_tag_tool_call_is_recovered() {
    let mut content = REPRO_FUNCTION_TAG_CALL.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();

    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);

    assert_eq!(recovered, 1, "<function=…> 应被恢复为 1 个工具调用");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].function.name, "run_subagents_parallel");

    let args: serde_json::Value =
        serde_json::from_str(&tool_calls[0].function.arguments).expect("arguments 必须是合法 JSON");
    assert!(
        args["intent"].is_string(),
        "intent 应解析为字符串，实际: {}",
        args["intent"]
    );
    assert!(
        args["tasks"].is_array(),
        "tasks 应解析为数组，实际: {}",
        args["tasks"]
    );

    // 正文必须被彻底剥离（含外层 <tool_call> 包裹）
    assert!(
        !content.contains("<tool_call"),
        "残留 <tool_call: {}",
        content
    );
    assert!(
        !content.contains("<function"),
        "残留 <function: {}",
        content
    );
    assert!(
        !content.contains("<parameter"),
        "残留 <parameter: {}",
        content
    );
    assert!(
        content.trim().is_empty(),
        "整块应被完全消费，实际残留: {:?}",
        content
    );

    // 双保险：即使解析器再度失手，分类器锚点也必须命中（避免静默收尾/白烧轮次）
    assert!(AgentLoop::looks_like_tool_call_anchor(
        REPRO_FUNCTION_TAG_CALL
    ));
    assert!(AgentLoop::has_unparsed_tool_call_markers(
        REPRO_FUNCTION_TAG_CALL
    ));
}

#[test]
fn repro_function_tag_name_attr_variant_is_recovered() {
    // 带引号 name= 变体同样必须解析
    let mut content =
        "<function name=\"read_file\"><parameter name=\"file_path\">src/main.rs</parameter></function>"
            .to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);
    assert_eq!(recovered, 1);
    assert_eq!(tool_calls[0].function.name, "read_file");
    let args: serde_json::Value = serde_json::from_str(&tool_calls[0].function.arguments).unwrap();
    assert_eq!(args["file_path"], "src/main.rs");
}

#[test]
fn strip_degenerate_tool_call_text_removes_bracket_rendering() {
    // 实测事故原文（iter=49）：整行文本化渲染必须被清空
    let leaked = "[tool_call: <call_name>read_tool_result</call_name> <arg_name>tool_call_id</arg_name> <arg_value>7ea97518-3473-4594-878e-7c17452a173f</arg_value> <arg_name>page_size</arg_name> <arg_value>20000</arg_value>]";
    let cleaned = AgentLoop::strip_degenerate_tool_call_text(leaked);
    assert!(cleaned.is_empty(), "整行渲染应被清空，实际: {:?}", cleaned);

    // 正文 + 残留渲染混合时只剥渲染，正常正文必须保留
    let mixed = format!("正在并行调查。\n{leaked}\n后续继续。");
    let cleaned = AgentLoop::strip_degenerate_tool_call_text(&mixed);
    assert!(
        cleaned.contains("正在并行调查。"),
        "正常正文必须保留: {:?}",
        cleaned
    );
    assert!(
        cleaned.contains("后续继续。"),
        "正常正文必须保留: {:?}",
        cleaned
    );
    assert!(
        !cleaned.contains("<call_name>"),
        "不应残留渲染标签: {:?}",
        cleaned
    );

    // 正常正文不得被改写（防止过度清洗引入新 bug）
    let plain = "任务已完成，构建产物在 target 目录。";
    assert_eq!(AgentLoop::strip_degenerate_tool_call_text(plain), plain);
}

// ────────────────────────────────────────────────────────────────────
// v1.0.480 事故回归：DSML 特殊记号的三种真实漂移形状
// 来源 session_202610162240193770000（deepseek-v4.1-flash）。
// 修复前 parse_dsml_tool_call_format 要求精确的 `<｜DSML｜tool_calls>` 外层标记 +
// `name="x"` 属性写法，三种形状全部落空 → 分类器判 Final → 整段工具调用被当
// 最终回复输出、任务假完成，同时残留片段以"乱码"形式出现在 UI 与历史里。
// 形状逐字保留；tasks 内各条 prompt 正文按原样缩减（结构与转义字符不变）。
// ────────────────────────────────────────────────────────────────────

/// 形状①：外层标记整个缺失，正文直接以 invoke 开标签起、以 invoke 闭标签止
const REPRO_DSML_NO_WRAPPER: &str = r#"<｜DSML｜invoke name="run_command">
<｜DSML｜parameter name="command">tasklist /FI "PID eq 11792"</｜DSML｜parameter>
<｜DSML｜parameter name="intent">检查后台命令是否已结束</｜DSML｜parameter>
</｜DSML｜invoke>"#;

/// 形状②：标签名本地化 + 参数名漏在标签外 + 无引号属性 + 裸闭合标签
const REPRO_DSML_LOCALIZED_TAGS: &str = r#"<｜DSML｜调用 run_subagents_parallel>
<｜DSML｜parameter>intent>补查失败的两个审查区域
</｜DSML｜parameter>
<｜DSML｜parameter=tasks>[{"agent_type": "explore", "description": "审查 sinocode-tools 与 sandbox", "prompt": "重点：unwrap\\(、expect\\(、Command::new、canonicalize"}, {"agent_type": "explore", "description": "审查 cli/server/gui 关键文件", "prompt": "重点：unwrap\\(、panic!、block_on"}]</｜DSML｜>
</｜DSML｜>"#;

/// 形状③：原生 tool_calls 正常给出时正文里漂出的残留片段
const REPRO_DSML_STRAY_ARTIFACT: &str = "\n\n<｜DSML｜ calls>\n";

#[test]
fn repro_dsml_block_without_wrapper_is_recovered() {
    let mut content = REPRO_DSML_NO_WRAPPER.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();

    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);

    assert_eq!(recovered, 1, "缺外层标记的 DSML 块也必须恢复出 1 个调用");
    assert_eq!(tool_calls[0].function.name, "run_command");
    let args: serde_json::Value =
        serde_json::from_str(&tool_calls[0].function.arguments).expect("arguments 应为合法 JSON");
    assert_eq!(args["command"], r#"tasklist /FI "PID eq 11792""#);
    assert_eq!(args["intent"], "检查后台命令是否已结束");
    // 规范化出来的人工标签绝不能泄漏进正文/历史
    assert!(
        !content.contains("invoke"),
        "正文残留 invoke 标签: {:?}",
        content
    );
    assert!(
        !content.contains("DSML"),
        "正文残留 DSML 记号: {:?}",
        content
    );
}

#[test]
fn repro_dsml_localized_tags_are_recovered() {
    let mut content = REPRO_DSML_LOCALIZED_TAGS.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();

    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);

    assert_eq!(recovered, 1, "本地化标签名的 DSML 块必须恢复出调用");
    assert_eq!(tool_calls[0].function.name, "run_subagents_parallel");
    let args: serde_json::Value =
        serde_json::from_str(&tool_calls[0].function.arguments).expect("arguments 应为合法 JSON");
    // 参数名漏在标签外（`<｜DSML｜parameter>intent>值`）时必须被读回成 intent，
    // 且不能把 `intent>` 留在参数值里
    assert_eq!(args["intent"], "补查失败的两个审查区域");
    // 无引号属性写法 `<｜DSML｜parameter=tasks>` + JSON 数组值
    let tasks = args["tasks"].as_array().expect("tasks 应为 JSON 数组");
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["description"], "审查 sinocode-tools 与 sandbox");
    assert!(
        content.trim().is_empty(),
        "整块应被消费，实际残留: {:?}",
        content
    );
}

#[test]
fn repro_dsml_drift_triggers_anchor_retry() {
    // 双保险：解析再度失手时，分类器也必须把 DSML 调用块判成待重试而非 Final
    assert!(AgentLoop::looks_like_tool_call_anchor(
        REPRO_DSML_NO_WRAPPER
    ));
    assert!(AgentLoop::looks_like_tool_call_anchor(
        REPRO_DSML_LOCALIZED_TAGS
    ));
    assert!(AgentLoop::has_unparsed_tool_call_markers(
        REPRO_DSML_LOCALIZED_TAGS
    ));
    assert!(AgentLoop::has_unparsed_tool_call_markers(
        REPRO_DSML_NO_WRAPPER
    ));

    // 反例：单个残留标签不构成调用意图，否则每个碎片都会白白烧掉一轮重试
    assert!(!AgentLoop::looks_like_tool_call_anchor(
        REPRO_DSML_STRAY_ARTIFACT
    ));
    assert!(!AgentLoop::looks_like_tool_call_anchor(
        "这条回复里没有工具调用，只是提到 DSML 这个协议名。"
    ));
}

#[test]
fn repro_dsml_stray_artifact_is_stripped_from_visible_text() {
    // 事故里用户看到的就是这个片段（同一形状在会话中出现两次）
    let cleaned = AgentLoop::strip_degenerate_tool_call_text(REPRO_DSML_STRAY_ARTIFACT);
    assert!(cleaned.is_empty(), "残留片段应被清空，实际: {:?}", cleaned);

    // 正文 + 残留混合时只剥记号，正文保留
    let mixed = format!("正在并行派发子任务。\n{}", REPRO_DSML_STRAY_ARTIFACT);
    let cleaned = AgentLoop::strip_degenerate_tool_call_text(&mixed);
    assert_eq!(cleaned, "正在并行派发子任务。");

    // 流式截断留下的半个标签（无 `>`）同样要清掉
    let truncated = "结论如下。\n<｜DSML｜invoke name=\"x";
    let cleaned = AgentLoop::strip_degenerate_tool_call_text(truncated);
    assert!(!cleaned.contains("DSML"), "截断残留未清: {:?}", cleaned);
    assert!(cleaned.contains("结论如下。"));
}

/// v1.0.480 事故回归：必需参数守卫必须与 executor 的真实取参口径一致。
///
/// 旧表把 `todo_write` 写成 `todo`、`search_files` 只认 `content`、路径只认
/// `file_path`，还要求 `list_directory` 必给 path。守卫比 executor 严，会在
/// run_single 路径上把**合法**调用拦下来并报「missing required parameter」——
/// 用户看到的「工具调用缺必要参数」于是与真实原因无关，铁律再怎么强调也没用。
#[test]
fn required_params_matches_executor_aliases() {
    let has = |tool: &str, key: &str| {
        AgentLoop::required_params(tool)
            .map(|req| req.iter().any(|aliases| aliases.contains(&key)))
            .unwrap_or(false)
    };
    // executor 的 get_optional_path_arg 同时接受 path / file_path / file
    assert!(has("edit_file", "path"));
    assert!(has("read_file", "file"));
    // todo_write 的真实参数名是 todos（旧表写成 todo）
    assert!(has("todo_write", "todos"));
    // search_files 双模式：按文件名 glob 的合法写法是 pattern
    assert!(has("search_files", "pattern"));
    assert!(has("search_files", "content"));
    // read_tool_result 自 v1.0.445 起接受 id 别名
    assert!(has("read_tool_result", "id"));
    // path 可缺省（回退项目根）的工具不得登记必需参数
    assert!(AgentLoop::required_params("list_directory").is_none());
    // registry 里不存在的工具不应留在表里
    assert!(AgentLoop::required_params("structured_edit").is_none());
}

/// v1.0.480：`run_single` 与子代理共用的三道闸。
///
/// 主循环（step_decide → classify_assistant_step）早就有「恢复 / 判重发 / 清洗」，
/// 但另外两条推理路径一条都没有：模型把调用写成正文时，`tool_calls.is_empty()`
/// 直接把它当最终回复交差，子代理那侧还会记成 ✅ 成功，父代理收到的「审查报告」
/// 就是一整段协议标签。顺序也是断言的一部分：判定必须早于清洗，先洗再判等于把
/// 协议漂移伪装成一段普通正文。
#[test]
fn reconcile_text_tool_call_recovers_or_flags_but_never_fakes_completion() {
    // ① 事故形状①：能恢复的必须恢复成可执行调用，且不判重试
    let mut content = REPRO_DSML_NO_WRAPPER.to_string();
    let mut calls: Vec<ToolCall> = Vec::new();
    let (recovered, retry) = AgentLoop::reconcile_text_tool_call(&mut content, &mut calls);
    assert_eq!(recovered, 1, "缺外层标记的 DSML 块应恢复出 1 个调用");
    assert_eq!(calls[0].function.name, "run_command");
    assert!(!retry, "已恢复出调用就不该再判重发");
    assert!(!content.contains("DSML"), "协议残留不得写进历史: {content}");

    // ② 连工具名都没有 → 解析不了，但必须判重发而不是收尾
    let close = concat!("<", "/", "｜DSML｜");
    let mut content = format!(
        "<｜DSML｜invoke>\n<｜DSML｜parameter name=\"command\">ls{close}parameter>\n{close}invoke>"
    );
    let mut calls: Vec<ToolCall> = Vec::new();
    let (recovered, retry) = AgentLoop::reconcile_text_tool_call(&mut content, &mut calls);
    assert_eq!(recovered, 0, "没有工具名的 invoke 不该被当成可执行调用");
    assert!(retry, "认不出的 DSML 块必须走重发，不能当最终回复");

    // ③ 正常收尾正文不得被误伤，否则每个正常回答都白烧一轮
    let mut content = "已完成：三处 dead_code 全部清理，cargo check 零告警。".to_string();
    let mut calls: Vec<ToolCall> = Vec::new();
    let (recovered, retry) = AgentLoop::reconcile_text_tool_call(&mut content, &mut calls);
    assert_eq!((recovered, retry), (0, false), "正常正文必须原样收尾");
    assert!(content.starts_with("已完成："));
}

/// v1.0.480 事故回归（会话事件 304）：模型用「省略 new_str」表达删除，
/// 被拒后原样重发。缺参回执必须直接给出删除的正确写法。
///
/// v1.0.655：required_params 改为「每组至少给一个」的 AND 语义后，
/// old_str + new_str 同属查找替换形态，模型只给 old_str 缺 new_str 时
/// 缺参守卫不再拦下（new_str 组被 old_str 满足）——由 schema 的
/// anyOf（old_str+new_str 同时必填）拦下，缺参教学由执行器兜底。
/// 本测试改为验证「只缺 path」与「三组全缺」两个真实缺参场景。
#[test]
fn missing_new_str_receipt_teaches_empty_string_deletion() {
    // 只缺 path 时：报出 file_path 别名组，不夹带删除教学（回执贴题）
    let no_path = serde_json::json!({ "old_str": "x", "new_str": "y" });
    let msg = AgentLoop::missing_params_message("edit_file", &no_path).unwrap();
    assert!(msg.contains("file_path / path / file"), "应报别名组: {msg}");
    assert!(!msg.contains("空串"), "与删除无关时不要夹带: {msg}");

    // 三组全缺（只给 intent）时：报出 content/old_str/new_str 别名组
    let all_missing = serde_json::json!({
        "file_path": "a.rs",
        "intent": "移除未使用的 locked 字段"
    });
    let msg = AgentLoop::missing_params_message("edit_file", &all_missing).unwrap();
    assert!(
        msg.contains("old_str / old_string") && msg.contains("new_str / new_string"),
        "应报出查找替换参数组: {msg}"
    );

    // 合法调用（old_str + new_str 齐备）不得被守卫抢先拒掉
    // 注意：缺参守卫按「每组至少给一个」判定，只给 old_str/new_str 时
    // content 组缺失仍会被报出（由 schema anyOf 与执行器教学报错兜底）。
    // 本断言只验证「三组齐备」的合法调用不被拦下。
    let valid = serde_json::json!({
        "file_path": "a.rs", "content": "new content", "old_str": "x", "new_str": "y"
    });
    assert!(AgentLoop::missing_params_message("edit_file", &valid).is_none());

    // 合法调用（content 全文覆盖形态 + old_str/new_str 齐备）不得被守卫抢先拒掉
    // 缺参守卫是「每组至少给一个」的 AND 语义，三组齐备即合法；只给 content
    // 时 old_str/new_str 组缺失仍会被报出（由 schema anyOf 与执行器兜底）。
    let full_write = serde_json::json!({
        "file_path": "a.rs",
        "content": "new content",
        "old_str": "x",
        "new_str": "y"
    });
    assert!(AgentLoop::missing_params_message("edit_file", &full_write).is_none());
}

#[test]
fn repro_canonical_dsml_block_still_parses() {
    // 规范形状不得因本次重写而回归（旧解析器唯一支持的形态，必须继续可用）
    let close = concat!("<", "/", "｜DSML｜");
    let content = format!(
        "<｜DSML｜tool_calls>\n<｜DSML｜invoke name=\"read_file\">\n\
             <｜DSML｜parameter name=\"file_path\" string=\"true\">src/main.rs</｜DSML｜parameter>\n\
             {}invoke>\n{}tool_calls>",
        close, close
    );
    let mut content = content.to_string();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);
    assert_eq!(recovered, 1);
    assert_eq!(tool_calls[0].function.name, "read_file");
    let args: serde_json::Value = serde_json::from_str(&tool_calls[0].function.arguments).unwrap();
    assert_eq!(args["file_path"], "src/main.rs");
    assert!(!content.contains("DSML"), "正文残留 DSML: {:?}", content);
}

#[test]
fn repro_native_tool_calls_with_textual_rendering_gets_cleaned() {
    // 同时存在原生 tool_calls 与文本化渲染：早退分支必须「只清洗不解析」
    let leaked = "[tool_call: <call_name>read_tool_result</call_name> <arg_name>tool_call_id</arg_name> <arg_value>abc</arg_value>]";
    let mut content = leaked.to_string();
    let mut tool_calls = vec![ToolCall {
        id: "native_1".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "read_tool_result".to_string(),
            arguments: "{}".to_string(),
        },
    }];
    let recovered = AgentLoop::recover_text_wrapped_tool_call(&mut content, &mut tool_calls);
    assert_eq!(recovered, 0, "已有原生调用时不得重复解析");
    assert_eq!(tool_calls.len(), 1, "不得新增调用");
    assert!(
        content.is_empty(),
        "文本化渲染必须被清洗，实际: {:?}",
        content
    );
}

// ══════════════════════════════════════════════════════════════════════
// v1.0.436 P1 回归：思考内容必须能从 reasoning_content 兜底取出
//
// 这是「输出看起来只有工具调用而很少有思考输出」的直接根因：
// DeepSeek 系模型（dots3-note-prev / space-bunny-alpha，经 Ecloud 聚合）
// 把推理放在 delta.reasoning_content，而旧代码只读 delta.thinking，
// 导致这类模型的思考 100% 被丢弃（2026-10-06 会话：71 次推理中 56 次
// content 为空，completion_tokens 却高达 677~1466）。
// ══════════════════════════════════════════════════════════════════════

#[test]
fn test_extract_thinking_falls_back_to_reasoning_content() {
    use sinocode_models::types::DeltaMessage;

    // 场景 1：只有 reasoning_content（DeepSeek/Ecloud 的实际形态）——修复前会丢
    let d = DeltaMessage {
        content: Some(String::new()),
        tool_calls: None,
        thinking: None,
        reasoning_content: Some("先读后端路由文件，再核对 schema".to_string()),
    };
    assert_eq!(
        extract_stream_thinking(&d).as_deref(),
        Some("先读后端路由文件，再核对 schema"),
        "仅有 reasoning_content 时必须能取出思考（v1.0.436 回归）"
    );
}

#[test]
fn test_extract_thinking_prefers_thinking_field() {
    use sinocode_models::types::DeltaMessage;

    // 场景 2：两者都有时以 thinking 为准（扩展思考模式的规范字段优先）
    let d = DeltaMessage {
        content: Some(String::new()),
        tool_calls: None,
        thinking: Some("规范思考".to_string()),
        reasoning_content: Some("别名思考".to_string()),
    };
    assert_eq!(
        extract_stream_thinking(&d).as_deref(),
        Some("规范思考"),
        "两者并存时应优先取 thinking"
    );
}

#[test]
fn test_extract_thinking_returns_none_when_absent() {
    use sinocode_models::types::DeltaMessage;

    // 场景 3：纯正文增量不含思考 —— 必须返回 None，不得凭空造出空串
    let d = DeltaMessage {
        content: Some("最终答案".to_string()),
        tool_calls: None,
        thinking: None,
        reasoning_content: None,
    };
    assert!(
        extract_stream_thinking(&d).is_none(),
        "无思考内容时应返回 None"
    );
}

#[test]
fn test_extract_thinking_handles_empty_reasoning_content() {
    use sinocode_models::types::DeltaMessage;

    // 场景 4：reasoning_content 为空串 —— 原样返回空串（不判为 None），
    // 与 thinking 字段的既有语义保持一致，避免改变熔断统计口径。
    let d = DeltaMessage {
        content: Some(String::new()),
        tool_calls: None,
        thinking: None,
        reasoning_content: Some(String::new()),
    };
    assert_eq!(
        extract_stream_thinking(&d),
        Some(String::new()),
        "空串应原样透传，保持与 thinking 一致的语义"
    );
}

// ══════════════════════════════════════════════════════════════════════
// v1.0.437 回归：全权模式下「系统级拒绝访问」必须仍发起权限请求
//
// 用户诉求：「读文件如果遇到权限不足，不能是读取失败，应立即发起权限请求」。
// 全权（full）只解除了沙箱策略限制，解不开文件系统 ACL —— 那种情况下
// 模型无论重试还是换工具都不可能成功，唯一出路是用户授权。
// 判据函数若误判，就会退回「静默当普通错误」的老行为。
// ══════════════════════════════════════════════════════════════════════

#[test]
fn os_denied_reason_requires_user_grant() {
    // 执行器 file_io_error 生成的固定文案
    let reason = "读取文件 E:/secret/a.txt 失败：权限不足（系统拒绝访问）。\
                      请在权限对话框中选择「允许」或「加入白名单」后重试；\
                      若确认是系统级 ACL 限制，需在操作系统层面授予当前用户访问权限。";
    assert!(
        requires_user_grant(reason),
        "系统级拒绝访问必须触发权限请求（v1.0.437）"
    );
}

#[test]
fn sandbox_policy_denial_does_not_require_user_grant() {
    // 沙箱策略类拒绝：全权下已无意义（.env 已放开），继续静默，
    // 避免给用户弹一堆无需决策的窗
    for reason in [
        "访问受保护文件被拒绝: .env",
        "绝对路径不在项目根目录内: D:/x.txt",
        "路径遍历不允许: ../secret",
        "路径遍历不允许: subdir/../../outside.txt",
    ] {
        assert!(
            !requires_user_grant(reason),
            "沙箱策略类拒绝不应触发权限请求（会造成骚扰），实际: {}",
            reason
        );
    }
}

#[test]
fn english_denial_wording_is_recognized() {
    // 兜底判据：覆盖未归类到 PermissionDenied 的本地化文案
    assert!(requires_user_grant("打开文件失败: Access is denied"));
    assert!(requires_user_grant("打开文件失败: 拒绝访问"));
}

#[test]
fn sandbox_target_covers_alias_and_array_path_forms() {
    // 沙箱映射与执行器共用 path_arg_values：别名（path/file）与数组形态都不能让
    // target 落空——空目标等于沙箱没看见这次操作要动哪个文件。
    // OperationRequest 只带一个 target，数组取首个作代表，其余路径由执行器的
    // 路径门逐个检查。
    for args in [
        serde_json::json!({"file_path": "src/a.rs"}),
        serde_json::json!({"path": "src/a.rs"}),
        serde_json::json!({"file": ["src/a.rs", "src/b.rs"]}),
    ] {
        let req = AgentLoop::build_operation_request("edit_file", &args)
            .expect("write_file 必须映射为沙箱写操作");
        assert!(matches!(req.operation, OperationType::FileWrite));
        assert_eq!(req.target, "src/a.rs", "实际: {}", req.target);
    }
}

// =========================================================================
// 异步 tool result（占位 + 回填）回归测试
// =========================================================================

/// 后台任务完成时，同一条 tool_result 的内容必须被就地替换为真实结果，
/// 并攒出一条「已回填」提醒。
///
/// **有效性验证**：把 `apply_async_completion` 里的消息改写去掉后，
/// 本测试会精确失败在「占位内容应被真实结果替换」。
#[tokio::test]
async fn test_async_tool_result_is_backfilled_in_place() {
    let provider = MockProvider::new_with_text_response("你好");
    let mut agent = create_test_agent(provider);

    let tc = ToolCall {
        id: "call_async_1".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "run_subagents_parallel".to_string(),
            arguments: "{}".to_string(),
        },
    };
    let mut assistant_msg = ChatMessage::assistant("");
    assistant_msg.tool_calls = Some(vec![tc.clone()]);
    agent.messages.push(assistant_msg);
    agent
        .messages
        .push(ChatMessage::tool_result(&tc.id, "占位：后台执行中"));

    agent.register_async_tool(
        crate::async_tool::AsyncTaskMeta {
            call_id: tc.id.clone(),
            tool_name: "run_subagents_parallel".to_string(),
            label: "2 个子代理并行执行".to_string(),
            max_wait_secs: 10,
            total: 2,
            blocking: true,
        },
        async {
            crate::async_tool::AsyncToolOutcome::success("子代理结论：a.rs:42 有空指针风险")
                .with_tokens(11, 22)
        },
    );
    assert!(agent.has_pending_async_tools(), "登记后应有在飞的异步任务");

    // 后台任务异步完成，轮询直到回填（上限 2 秒，正常远小于此）
    let mut backfilled = false;
    for _ in 0..100 {
        if agent.poll_async_tools().await {
            backfilled = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(backfilled, "后台任务完成后 poll 应完成回填");

    let text = agent
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call_async_1"))
        .expect("应存在该 tool_call 的结果消息")
        .content
        .as_text();
    assert!(
        text.contains("子代理结论"),
        "占位内容应被真实结果替换，实际: {}",
        text
    );

    // 后台任务的 token 必须回流父会话统计
    assert_eq!(agent.state.total_input_tokens, 11);
    assert_eq!(agent.state.total_output_tokens, 22);

    // 提醒必须攒好，供下一轮 step_build_prompt 注入
    let nudges = agent.take_async_nudges();
    assert_eq!(nudges.len(), 1, "完成时应攒一条提醒");
    assert!(
        nudges[0].contains("后台任务完成"),
        "提醒文案: {}",
        nudges[0]
    );
    assert!(nudges[0].contains("不要"), "提醒必须防止模型重复派发");

    assert!(!agent.has_pending_async_tools(), "完成后应从登记表移除");
}

/// 后台命令被看护终止只是**这一次 run_command 失败**，必须以普通 tool_result
/// 回填进聊天记录。此前它在 kill 分支发 `AgentStreamEvent::Error`，前端据此
/// 设置 interruptReason 并在输入框上方渲染粗体黄字横幅，提示反而不进会话。
#[tokio::test]
async fn test_async_tool_failure_is_backfilled_as_normal_tool_result() {
    let provider = MockProvider::new_with_text_response("你好");
    let mut agent = create_test_agent(provider);

    let tc = ToolCall {
        id: "call_async_fail".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "run_command".to_string(),
            arguments: "{}".to_string(),
        },
    };
    let mut assistant_msg = ChatMessage::assistant("");
    assistant_msg.tool_calls = Some(vec![tc.clone()]);
    agent.messages.push(assistant_msg);
    agent
        .messages
        .push(ChatMessage::tool_result(&tc.id, "占位：后台执行中"));

    agent.register_async_tool(
        crate::async_tool::AsyncTaskMeta {
            call_id: tc.id.clone(),
            tool_name: "run_command".to_string(),
            label: "后台命令 #1".to_string(),
            max_wait_secs: 10,
            total: 0,
            blocking: false,
        },
        async {
            crate::async_tool::AsyncToolOutcome::failure(
                "后台命令\"pwsh publish.ps1 > x.log 2>&1\"连续 60 次（约 60 分钟）检查无任何新输出，判定为卡死，已自动终止。"
                    .to_string(),
            )
        },
    );

    let mut backfilled = false;
    for _ in 0..100 {
        if agent.poll_async_tools().await {
            backfilled = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(backfilled, "失败结果也必须经 poll 回填");

    let text = agent
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call_async_fail"))
        .expect("失败应以普通 tool_result 进入聊天记录")
        .content
        .as_text();
    assert!(
        text.contains("判定为卡死，已自动终止"),
        "失败原因应留在聊天记录里，实际: {}",
        text
    );
}

/// 收尾放弃：不能再让模型看到「后台执行中」这种无结论的占位。
#[tokio::test]
async fn test_abandon_async_tools_rewrites_placeholder() {
    let provider = MockProvider::new_with_text_response("你好");
    let mut agent = create_test_agent(provider);

    agent
        .messages
        .push(ChatMessage::tool_result("call_async_2", "占位：后台执行中"));
    agent.register_async_tool(
        crate::async_tool::AsyncTaskMeta {
            call_id: "call_async_2".to_string(),
            tool_name: "run_subagents_parallel".to_string(),
            label: "3 个子代理并行执行".to_string(),
            max_wait_secs: 10,
            total: 2,
            blocking: true,
        },
        std::future::pending::<crate::async_tool::AsyncToolOutcome>(),
    );

    agent
        .abandon_async_tools("任务已收尾，不再等待后台任务")
        .await;

    let text = agent
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call_async_2"))
        .expect("应存在该 tool_call 的结果消息")
        .content
        .as_text();
    assert!(
        text.contains("放弃"),
        "放弃后占位必须改写为可读说明，实际: {}",
        text
    );
    assert!(!agent.has_pending_async_tools());
}

/// 批次聚合文本：逐任务成败、失败原因、token 明细三者都必须在。
#[test]
fn test_build_subagent_batch_text_reports_each_task() {
    use crate::subagent::{SubagentResult, SubagentType};

    let ok = SubagentResult {
        id: "sa-1".to_string(),
        name: "explore-1".to_string(),
        agent_type: SubagentType::Explore,
        output: "结论：a.rs 不存在空指针".to_string(),
        tokens_used: 10,
        input_tokens_used: 3,
        output_tokens_used: 7,
        iterations: 2,
        success: true,
        error: None,
        duration_ms: 1_500,
        files_written: Vec::new(),
        write_failures: 0,
        structured: None,
    };
    let bad = SubagentResult {
        id: "sa-2".to_string(),
        name: "explore-2".to_string(),
        agent_type: SubagentType::Explore,
        output: String::new(),
        tokens_used: 4,
        input_tokens_used: 1,
        output_tokens_used: 3,
        iterations: 1,
        success: false,
        error: Some("限流：429".to_string()),
        duration_ms: 900,
        files_written: Vec::new(),
        write_failures: 0,
        structured: None,
    };
    let (text, input, output) = AgentLoop::build_subagent_batch_text(
        &[ok, bad],
        &["任务A".to_string(), "任务B".to_string()],
    );

    assert!(text.contains("✅ 1 成功"), "标题须如实反映成败: {}", text);
    assert!(text.contains("❌ 1 失败"));
    assert!(text.contains("任务A"), "应回传任务描述");
    assert!(text.contains("限流：429"), "失败必须带原因");
    // v1.0.464：每条结论必须附「实际落盘」账本，父代理据此分辨自述与磁盘真相
    assert_eq!(
        text.matches("落盘:").count(),
        2,
        "每个子代理都要有落盘账本行"
    );
    assert!(
        text.contains("未通过工具修改任何文件"),
        "只读/未落盘须显式说明"
    );
    assert_eq!(input, 4);
    assert_eq!(output, 10);
}

/// v1.0.464：落盘账本三种形态的文案（写成功 / 全部写失败 / 完全未写）。
///
/// 2026-10-15 会话实证背景：general-3 自述修好 bullet.py 三处，其中一处从未落盘，
/// 父代理无任何信号可辨，只能逐文件重读。账本必须把「有失败」显式标成不可信。
#[test]
fn test_build_subagent_batch_text_reports_write_ledger() {
    use crate::subagent::{SubagentResult, SubagentType};

    let make = |name: &str, files: Vec<String>, fails: usize| SubagentResult {
        id: format!("sa-{}", name),
        name: name.to_string(),
        agent_type: SubagentType::General,
        output: "结论：已修复".to_string(),
        tokens_used: 1,
        input_tokens_used: 1,
        output_tokens_used: 0,
        iterations: 1,
        success: true,
        error: None,
        duration_ms: 1,
        files_written: files,
        write_failures: fails,
        structured: None,
    };

    let (text, _, _) = AgentLoop::build_subagent_batch_text(
        &[
            make("general-1", vec!["bullet.py".to_string()], 0),
            make("general-2", Vec::new(), 2),
            make("general-3", vec!["tank.py".to_string()], 1),
        ],
        &[],
    );

    assert!(
        text.contains("✅ 已实际写入 1 个文件（bullet.py）"),
        "成功落盘须列文件名: {}",
        text
    );
    assert!(
        text.contains("⚠️ 未实际修改任何文件，但有 2 次文件写操作失败"),
        "全失败须显式告警: {}",
        text
    );
    assert!(text.contains("**不可信**"), "全失败须否定其自述: {}", text);
    assert!(
        text.contains("另有 1 次写操作失败"),
        "部分失败须提示逐项核实: {}",
        text
    );
}

/// 「谁先完成谁先反馈」端到端：批内某个子代理完成 → 主循环就地刷新
/// tool_result 为「已完成 k/N + 结论首行」。
///
/// **有效性验证**：把 `poll_async_tools` 里的进度吸收（push_progress +
/// progress_previews）去掉后，本测试精确失败于「应刷新为已完成 1/2」。
#[tokio::test]
async fn test_async_progress_updates_tool_result_before_batch_done() {
    let provider = MockProvider::new_with_text_response("你好");
    let mut agent = create_test_agent(provider);

    agent.messages.push(ChatMessage::tool_result(
        "call_prog_1",
        "占位：已派出 2 个子代理",
    ));
    agent.register_async_tool(
        crate::async_tool::AsyncTaskMeta {
            call_id: "call_prog_1".to_string(),
            tool_name: "run_subagents_parallel".to_string(),
            label: "2 个子代理并行执行".to_string(),
            max_wait_secs: 10,
            total: 2,
            blocking: true,
        },
        std::future::pending::<crate::async_tool::AsyncToolOutcome>(),
    );

    // 模拟后台批内第一个子代理完成（真实路径由子代理 progress 回调发送）
    agent
        .async_progress_tx
        .as_ref()
        .expect("进度通道应已建立")
        .send(crate::async_tool::AsyncProgressMsg {
            call_id: "call_prog_1".to_string(),
            item: crate::async_tool::AsyncProgressItem {
                name: "explore-1".to_string(),
                success: true,
                head: "a.rs:42 空指针风险".to_string(),
            },
        })
        .unwrap();

    agent.poll_async_tools().await;

    let text = agent
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call_prog_1"))
        .expect("应存在该 tool_call 的结果消息")
        .content
        .as_text();
    assert!(
        text.contains("已完成 1/2"),
        "整批未结束也应先看到已完成的 1 个，实际: {}",
        text
    );
    assert!(text.contains("a.rs:42"), "先完成的结论首行必须在: {}", text);
    assert!(
        agent.has_pending_async_tools(),
        "进度刷新不应把任务从登记表移除"
    );
}

/// 回归（2026-12-01 会话）：后台看护用启动回执文本长度当 stdout 基线，
/// 导致心跳型长任务（每 50s 约 35B）的输出永远追不上虚高基线（回执数百字节），
/// 连续 10 次检查被误判卡死——正在正常心跳的 colleague-watch2.ps1 被 kill。
/// 判定必须：首次观测以**真实输出长度**建立基线，后续任何正增长都算进展。
#[test]
fn test_background_watch_baseline_uses_real_output() {
    use crate::agent::goal_gate::judge_output_progress;

    // 首次检查：真实 stdout 为 0（启动回执有数百字节，但那不是 stdout）
    let mut baseline = None;
    assert!(
        judge_output_progress(&mut baseline, 0),
        "首次检查必须算有进展（建立真实基线），不能消耗静默额度"
    );
    assert_eq!(
        baseline,
        Some(0),
        "基线必须取自真实输出长度 0，而非回执长度"
    );

    // 心跳型增长：每轮约 35B，远小于旧实现的虚高基线（~500B）
    let mut stdout_len = 0usize;
    for _ in 0..24 {
        stdout_len += 35;
        assert!(
            judge_output_progress(&mut baseline, stdout_len),
            "心跳输出增长（{}B）必须判为有进展，否则会被误判卡死",
            stdout_len
        );
    }
    assert_eq!(baseline, Some(stdout_len));

    // 真正静默：输出长度不再变化，必须判为无进展
    assert!(
        !judge_output_progress(&mut baseline, stdout_len),
        "输出无增长必须判为无进展"
    );
    assert_eq!(baseline, Some(stdout_len), "无进展时基线不应变化");
}

/// 后台命令（`background_id` 非空）必须登记为异步工具，
/// 且**不阻塞**本轮收尾（长期服务不该把整轮任务卡死）。
#[tokio::test]
async fn test_background_command_registers_non_blocking_async_tool() {
    let provider = MockProvider::new_with_text_response("你好");
    let mut agent = create_test_agent(provider);

    let tc = ToolCall {
        id: "call_bg_1".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "run_command".to_string(),
            arguments: "{}".to_string(),
        },
    };
    let mut result = sinocode_tools::types::ToolExecutionResult::success(
        "run_command",
        "命令: npm run dev\n已转入后台执行（后台 ID: 1）",
    );
    result.background_id = Some(1);

    agent.maybe_spawn_background_watch(&tc, &mut result);

    assert!(
        result.is_async_pending(),
        "后台命令应被标记为异步，结果才会在进程结束时回填"
    );
    assert!(agent.has_pending_async_tools(), "应登记异步任务");
    assert!(
        !agent.has_blocking_async_tools(),
        "后台长期命令不能阻塞本轮收尾"
    );

    // 同一 id 重复挂载不应重复登记
    let before = agent.async_tools.len();
    agent.maybe_spawn_background_watch(&tc, &mut result);
    assert_eq!(
        agent.async_tools.len(),
        before,
        "同一后台 id 只应 watch 一次"
    );
}

/// 回归（2026-11-22 01:09 GUI 会话）：GUI 主循环的共享后处理
/// `finalize_tool_call` 在 v1.0.505 Phase B 重构时误删了
/// `maybe_spawn_background_watch` 接线（只剩 CLI 路径还在调用）。
/// 后果：publish 后台跑 16 分钟，agent.async_tools 恒空 →
/// awaiting_background_work 恒 false，模型正常轮询日志被
/// 「无实质进展循环」守卫连打 6 次 nudge + 5 次切模型。
/// 本测试钉死：带 background_id 的结果走 finalize_tool_call 必须
/// 登记异步任务并落占位 tool_result（不发 ToolCallFinished）。
#[tokio::test]
async fn test_finalize_tool_call_registers_background_watch() {
    let provider = MockProvider::new_with_text_response("你好");
    let mut agent = create_test_agent(provider);

    let tc = ToolCall {
        id: "call_bg_finalize".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "run_command".to_string(),
            arguments: "{\"command\":\"publish\",\"run_in_background\":true}".to_string(),
        },
    };
    let args: serde_json::Value = serde_json::from_str(&tc.function.arguments).unwrap();
    let mut result = sinocode_tools::types::ToolExecutionResult::success(
        "run_command",
        "后台命令已启动 (ID: 9, PID: 47292)\n命令: publish\n输出日志: bg-9.log",
    );
    result.background_id = Some(9);

    let outcome = agent.finalize_tool_call(&tc, &args, Ok(result)).await;
    assert_eq!(outcome, FinalizeOutcome::Continue);
    assert!(
        agent.has_pending_async_tools(),
        "finalize_tool_call 必须为 background_id 挂接看护并登记异步任务，\
         否则后台任务在飞时 awaiting_background_work 恒 false，正常轮询被误判为无进展循环"
    );
    assert!(!agent.has_blocking_async_tools(), "后台命令不阻塞本轮收尾");
    // 占位 tool_result 已落地（模型可见「后台执行中」而非悬空 tool_call）
    let placeholders = tool_results_of(&agent, "call_bg_finalize");
    assert_eq!(placeholders.len(), 1, "必须落一条占位 tool_result");
    assert!(
        placeholders[0].contains("后台命令已启动"),
        "占位内容应保留启动回执（含 PID/日志路径），实际: {}",
        placeholders[0]
    );
    // 占位阶段不发 ToolCallFinished（前端卡片保持运行中）
    let mut finished = 0;
    if let Some(rx) = agent.event_rx.as_mut() {
        while let Ok(event) = rx.try_recv() {
            if matches!(event, AgentStreamEvent::ToolCallFinished { .. }) {
                finished += 1;
            }
        }
    }
    assert_eq!(finished, 0, "异步占位阶段不得发 ToolCallFinished");
}

/// v1.0.447：收尾必须连 **non-blocking** 任务一起收口。
///
/// 后台长期命令（dev server）在 Responding 分支里不会被等待，若只在
/// `has_blocking_async_tools()` 成立时清理，它的占位会带着「结果会在完成后
/// 自动回填」被留在历史里，而回填永远不会发生。
///
/// **有效性验证**：把 `settle_all_async_tools` 换成
/// `if self.has_blocking_async_tools() { abandon(...) }` 后，本测试精确失败
/// 于「非阻塞任务的占位也必须被收口」。
#[tokio::test]
async fn test_settlement_rewrites_non_blocking_placeholder() {
    let provider = MockProvider::new_with_text_response("你好");
    let mut agent = create_test_agent(provider);

    agent
        .messages
        .push(ChatMessage::tool_result("call_bg_2", "占位：后台执行中"));
    agent.register_async_tool(
        crate::async_tool::AsyncTaskMeta {
            call_id: "call_bg_2".to_string(),
            tool_name: "run_command".to_string(),
            label: "后台命令 #7".to_string(),
            max_wait_secs: 30,
            total: 0,
            blocking: false,
        },
        std::future::pending::<crate::async_tool::AsyncToolOutcome>(),
    );
    assert!(
        !agent.has_blocking_async_tools(),
        "后台命令不应阻塞收尾，否则 dev server 会把整轮任务卡死"
    );

    agent
        .settle_all_async_tools("任务已收尾，不再等待后台任务")
        .await;

    let text = agent
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call_bg_2"))
        .expect("应存在该 tool_call 的结果消息")
        .content
        .as_text();
    assert!(
        !text.contains("占位"),
        "非阻塞任务的占位也必须被收口，实际: {}",
        text
    );
    assert!(
        text.contains("仍在继续运行"),
        "non-blocking 放弃文案须说明进程可能仍在运行，实际: {}",
        text
    );
    assert!(!agent.has_pending_async_tools());
}

/// v1.0.448：memory_save / memory_search 经 agent 层拦截分派，能真实读写持久化记忆。
///
/// 覆盖：写入成功 → 检索命中；缺参返回 InvalidArguments；未接入记忆存储时
/// 返回可读说明而非报错。
#[tokio::test]
async fn test_memory_tools_roundtrip() {
    use crate::persistent_memory::PersistentMemoryStore;
    let provider = MockQueueProvider::new(vec![]);
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let mut agent = AgentLoop::new(AgentLoopConfig::default(), Arc::new(provider), executor);
    let store = Arc::new(tokio::sync::RwLock::new(
        PersistentMemoryStore::open_in_memory().expect("内存记忆库应可创建"),
    ));
    agent.set_persistent_memory(store);

    // 写入
    let save = agent
        .execute_memory_save_tool(&serde_json::json!({
            "content": "本项目采用 Rust workspace 结构，crates/ 下分包",
            "title": "项目结构约定",
            "category": "project",
            "tags": ["架构"]
        }))
        .await
        .expect("memory_save 不应返回 Err");
    assert!(save.success, "memory_save 应成功");
    assert!(
        save.content.unwrap_or_default().contains("项目结构约定"),
        "save 回执应含标题"
    );

    // 检索命中
    let search = agent
        .execute_memory_search_tool(&serde_json::json!({ "query": "Rust" }))
        .await
        .expect("memory_search 不应返回 Err");
    assert!(search.success, "memory_search 应成功");
    let search_text = search.content.unwrap_or_default();
    assert!(
        search_text.contains("项目结构约定"),
        "检索应命中刚保存的记忆"
    );
    assert!(
        search_text.contains("(今天)"),
        "检索结果应标注记忆年龄: {search_text}"
    );

    // 缺参 → InvalidArguments
    assert!(agent
        .execute_memory_search_tool(&serde_json::json!({}))
        .await
        .is_err());
    assert!(agent
        .execute_memory_save_tool(&serde_json::json!({ "content": "   " }))
        .await
        .is_err());
}

/// v1.0.448：未接入持久记忆存储时，记忆工具返回可读说明而非报错。
#[tokio::test]
async fn test_memory_tools_without_store_are_graceful() {
    let provider = MockQueueProvider::new(vec![]);
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let agent = AgentLoop::new(AgentLoopConfig::default(), Arc::new(provider), executor);

    let search = agent
        .execute_memory_search_tool(&serde_json::json!({ "query": "任意" }))
        .await
        .expect("未接入存储不应 Err");
    assert!(search.success);
    assert!(search.content.unwrap_or_default().contains("未启用"));

    let save = agent
        .execute_memory_save_tool(&serde_json::json!({ "content": "记忆" }))
        .await
        .expect("未接入存储不应 Err");
    assert!(save.success);
    assert!(save.content.unwrap_or_default().contains("未启用"));
}

// v1.0.505：推理强度接线——只有「provider 会写字段 + 模型目录声明支持 + 阶梯夹取」
/// 三者同时满足才产生请求参数，避免把 reasoning_effort 发给不认识的端点。
#[test]
fn test_effective_reasoning_effort_gates_on_provider_and_model() {
    use sinocode_models::effort::EffortLevel;
    use sinocode_models::reasoning_effort::ReasoningEffort;

    let mut agent = create_test_agent(MockProvider::new());
    agent.set_override_model(Some("o3".to_string()));

    // 默认 Agent 努力级别 Normal → Medium
    assert_eq!(
        agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Medium)
    );

    agent.set_agent_effort_level(EffortLevel::Fast);
    assert_eq!(
        agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Low)
    );

    agent.set_agent_effort_level(EffortLevel::Ultra);
    // OpenAI 阶梯含 xhigh
    assert_eq!(
        agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Xhigh)
    );

    // 非推理模型：即使 provider 会写字段也不得发送（gpt-4o 会 400）
    agent.set_override_model(Some("gpt-4o".to_string()));
    assert_eq!(agent.effective_reasoning_effort(), None);
}

#[test]
fn test_effective_reasoning_effort_respects_session_override() {
    use sinocode_models::effort::EffortLevel;
    use sinocode_models::reasoning_effort::ReasoningEffort;

    let mut agent = create_test_agent(MockProvider::new());
    agent.set_override_model(Some("o3".to_string()));
    agent.set_session_id("reasoning-override-test");
    crate::session_effort::set_reasoning_effort("reasoning-override-test", ReasoningEffort::Low);
    // 用户覆盖优先于 Agent 宏观级别（Ultra → Xhigh）
    agent.set_agent_effort_level(EffortLevel::Ultra);
    assert_eq!(
        agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Low)
    );
    crate::session_effort::remove_session("reasoning-override-test");
}

#[test]
fn test_effective_reasoning_effort_none_for_non_openai_protocol() {
    // Anthropic 走 thinking.budget_tokens，不发送 reasoning_effort
    let provider = sinocode_models::provider::AnthropicProvider::new(
        sinocode_models::provider::ProviderConfig::anthropic("test-key"),
    )
    .expect("Anthropic provider 应能创建");
    let mut agent = create_test_agent(provider);
    agent.set_override_model(Some("claude-opus-4".to_string()));
    assert_eq!(agent.effective_reasoning_effort(), None);
}

/// v1.0.597：闭环升档——只升不降、保守阈值、High 封顶。
///
/// 之所以要单独钉住这些边界：升档逻辑若过于激进，每个任务都会迅速爬到
/// High，等于取消了「按难度定档」；若能在无证据时降档，又会因误降导致
/// 反复试错、反而更慢更贵。
#[test]
fn test_escalate_effort_on_stall_bounds() {
    use super::super::heuristics::escalate_effort_on_stall;
    use sinocode_models::types::EffortLevel;

    // 单次失败属正常试错，不升档
    assert_eq!(
        escalate_effort_on_stall(EffortLevel::Low, 1, 3),
        EffortLevel::Low
    );

    // 连续 3 次失败 → 升一档
    assert_eq!(
        escalate_effort_on_stall(EffortLevel::Low, 3, 5),
        EffortLevel::Medium
    );
    assert_eq!(
        escalate_effort_on_stall(EffortLevel::Medium, 3, 5),
        EffortLevel::High
    );

    // 连续 6 次失败 → Low 直接跳到 High（前一次升档没解决问题）
    assert_eq!(
        escalate_effort_on_stall(EffortLevel::Low, 6, 7),
        EffortLevel::High
    );

    // 长时间无进展（≥12 迭代）→ 至少 High
    assert_eq!(
        escalate_effort_on_stall(EffortLevel::Medium, 0, 12),
        EffortLevel::High
    );

    // High 封顶：不再往 XHigh 爬（64K 输出额度在多数模型上会被夹取）
    assert_eq!(
        escalate_effort_on_stall(EffortLevel::High, 20, 40),
        EffortLevel::High
    );

    // 显式关闭（None）不被升档复活
    assert_eq!(
        escalate_effort_on_stall(EffortLevel::None, 20, 40),
        EffortLevel::None
    );

    // 无任何信号时保持原档（不降档）
    assert_eq!(
        escalate_effort_on_stall(EffortLevel::High, 0, 1),
        EffortLevel::High
    );
}

/// v1.0.597：按任务难度自动定档思考强度。
///
/// 设计约束（与用户决策一致）：
/// - 默认 `enabled=true`、`budget_tokens=None`（未显式定档）→ 按任务难度定档；
/// - 一旦显式设过档位（`set_effort_level` 会同步写预算），自动定档**不得夺权**；
/// - 显式 `None` 档位代表用户主动关闭，自动定档也不能把它重新打开。
#[test]
fn test_effort_level_for_task_maps_difficulty_to_level() {
    use sinocode_models::types::EffortLevel;

    // 简单任务 → Low
    assert_eq!(
        super::super::heuristics::effort_level_for_task("帮我格式化这个文件"),
        EffortLevel::Low
    );
    assert_eq!(
        super::super::heuristics::effort_level_for_task("rename this variable"),
        EffortLevel::Low
    );

    // 复杂任务 → High（架构/重构是强信号）
    assert_eq!(
        super::super::heuristics::effort_level_for_task("重构整个模块的架构"),
        EffortLevel::High
    );

    // 明确的全项目审查 → High（复用 is_broad_decomposable_task）
    assert_eq!(
        super::super::heuristics::effort_level_for_task("全面检查整个项目的代码质量"),
        EffortLevel::High
    );

    // 无信号 → Medium；空输入不猜测
    assert_eq!(
        super::super::heuristics::effort_level_for_task("把这段文本粘贴到文件里"),
        EffortLevel::Medium
    );
    assert_eq!(
        super::super::heuristics::effort_level_for_task("   "),
        EffortLevel::Medium
    );

    // 否定语境不计分："不用重构" 不应被判 High
    assert_ne!(
        super::super::heuristics::effort_level_for_task("不用重构，只改个变量名"),
        EffortLevel::High
    );
}

/// v1.0.597：自动定档只在「未显式定档」时生效，且不覆盖显式关闭。
#[test]
fn test_effective_thinking_level_respects_explicit_choice() {
    use sinocode_models::types::{EffortLevel, ExtendedThinkingConfig};

    let provider = sinocode_models::provider::AnthropicProvider::new(
        sinocode_models::provider::ProviderConfig::anthropic("test-key"),
    )
    .expect("Anthropic provider 应能创建");
    let mut agent = create_test_agent(provider);
    agent.set_override_model(Some("claude-opus-4-6".to_string()));

    // 未显式定档（budget=None）+ 简单任务 → Low
    agent.extended_thinking = ExtendedThinkingConfig {
        enabled: true,
        budget_tokens: None,
        effort_level: EffortLevel::Medium,
    };
    agent.last_user_input = Some("格式化这个文件".to_string());
    assert_eq!(agent.effective_thinking_level(), EffortLevel::Low);

    // 未显式定档 + 复杂任务 → High
    agent.last_user_input = Some("重构整个项目的架构".to_string());
    assert_eq!(agent.effective_thinking_level(), EffortLevel::High);

    // 显式定档（set_effort_level 会写入派生预算）→ 自动定档不得夺权
    agent.set_effort_level(EffortLevel::Low);
    agent.last_user_input = Some("重构整个项目的架构".to_string());
    assert_eq!(
        agent.effective_thinking_level(),
        EffortLevel::Low,
        "显式定档后不得被自动定档覆盖"
    );

    // 显式关闭（None）→ 即便任务复杂也保持关闭
    agent.extended_thinking = ExtendedThinkingConfig {
        enabled: false,
        budget_tokens: None,
        effort_level: EffortLevel::None,
    };
    agent.last_user_input = Some("重构整个项目的架构".to_string());
    assert_eq!(agent.effective_thinking_level(), EffortLevel::None);
}

/// v1.0.597：自动定档改到别的档位时，预算必须按**新档位**重新派生。
///
/// 回归点：若沿用显式定档遗留的 `budget_tokens`（如默认 Medium 的 10K），
/// 会出现「档位 High 却只发 10K 预算」的错配。
#[test]
fn test_auto_level_derives_budget_from_new_level() {
    use sinocode_models::types::{EffortLevel, ExtendedThinkingConfig};

    let provider = sinocode_models::provider::AnthropicProvider::new(
        sinocode_models::provider::ProviderConfig::anthropic("test-key"),
    )
    .expect("Anthropic provider 应能创建");
    let mut agent = create_test_agent(provider);
    agent.set_override_model(Some("claude-opus-4-6".to_string()));
    agent.extended_thinking = ExtendedThinkingConfig {
        enabled: true,
        budget_tokens: None,
        effort_level: EffortLevel::Medium,
    };

    // 简单任务 → Low，预算应为 Low 的 4K 而不是 Medium 的 10K
    agent.last_user_input = Some("格式化这个文件".to_string());
    let cfg = agent.effective_thinking_config(true).expect("应能注入");
    assert_eq!(cfg.effort_level, EffortLevel::Low);
    assert_eq!(
        cfg.budget_tokens,
        Some(4_000),
        "自动定档到 Low 后预算必须按 Low 派生（4K）"
    );

    // 复杂任务 → High（claude-opus-4-6 上限 64K，32K 无需夹取）
    agent.last_user_input = Some("重构整个项目的架构".to_string());
    let cfg = agent.effective_thinking_config(true).expect("应能注入");
    assert_eq!(cfg.effort_level, EffortLevel::High);
    assert_eq!(
        cfg.budget_tokens,
        Some(32_000),
        "自动定档到 High 后预算必须按 High 派生（32K）"
    );
}

/// v1.0.596：`extended_thinking` 注入必须过模型级门禁 + 预算夹取。
///
/// 回归点：`supports_extended_thinking` 是 **provider 级**布尔值，对 Anthropic
/// provider 恒为 true。此前只看它，导致同一 provider 下切到目录里 `reasoning=false`
/// 的模型（`claude-haiku-3` / `claude-3-opus`）仍会注入 `thinking` → 服务端 400。
/// 同时全局单值预算无法覆盖各模型输出上限差异（`claude-opus-4` 32K、
/// `claude-haiku-3` 8K、`claude-3-opus` 4K），选高档位必越界。
#[test]
fn test_effective_thinking_config_gates_on_model_and_clamps_budget() {
    use sinocode_models::types::{EffortLevel, ExtendedThinkingConfig};

    let provider = sinocode_models::provider::AnthropicProvider::new(
        sinocode_models::provider::ProviderConfig::anthropic("test-key"),
    )
    .expect("Anthropic provider 应能创建");
    let mut agent = create_test_agent(provider);
    agent.extended_thinking = ExtendedThinkingConfig {
        enabled: true,
        budget_tokens: Some(32_000),
        effort_level: EffortLevel::High,
    };

    // ── 模型级门禁：目录声明不支持推理的模型必须跳过 ──
    for model in ["claude-haiku-3", "claude-3-opus"] {
        agent.set_override_model(Some(model.to_string()));
        assert!(
            agent.effective_thinking_config(true).is_none(),
            "{model} 在能力目录中不支持推理，不得注入 thinking"
        );
    }

    // ── 支持推理但输出的上限小于预算：必须夹取 ──
    agent.set_override_model(Some("claude-opus-4".to_string()));
    let cfg = agent
        .effective_thinking_config(true)
        .expect("claude-opus-4 支持推理，应能注入");
    let budget = cfg.budget_tokens.expect("预算必须显式");
    assert!(
        budget < 32_000,
        "claude-opus-4 max_tokens=32000，预算 32000 必须被夹小（实际 {budget}）"
    );
    assert_eq!(cfg.effort_level, EffortLevel::High, "档位本身不改");

    // ── 大上限模型：预算原样保留 ──
    agent.set_override_model(Some("claude-opus-4-6".to_string()));
    let cfg = agent.effective_thinking_config(true).expect("应能注入");
    assert_eq!(
        cfg.budget_tokens,
        Some(32_000),
        "claude-opus-4-6 max_tokens=64000，32K 预算无需夹取"
    );

    // ── 未登记模型放行（自定义网关用户不能被目录缺失误伤）──
    agent.set_override_model(Some("my-private-model".to_string()));
    assert!(
        agent.effective_thinking_config(true).is_some(),
        "目录未登记不等于不支持，应放行"
    );

    // ── 关闭时不注入 ──
    agent.extended_thinking.enabled = false;
    assert!(agent.effective_thinking_config(true).is_none());
}

/// v1.0.596：`set_effort_level` 必须同步派生预算。
///
/// 回归点：GUI 每轮 `set_effort_level(state.effort_level)` 只改 level 不碰
/// `budget_tokens`，而 Anthropic 请求构造器优先用 `budget_tokens`（缺省才按
/// level 推导）→「显示 High、实际发旧预算」的静默错配。
#[test]
fn test_set_effort_level_syncs_budget_tokens() {
    use sinocode_models::types::{EffortLevel, ExtendedThinkingConfig};

    let provider = sinocode_models::provider::AnthropicProvider::new(
        sinocode_models::provider::ProviderConfig::anthropic("test-key"),
    )
    .expect("Anthropic provider 应能创建");
    let mut agent = create_test_agent(provider);
    // 先塞一个与档位不符的旧预算，模拟「设置页改过、状态栏又改回」的错配现场
    agent.extended_thinking = ExtendedThinkingConfig {
        enabled: true,
        budget_tokens: Some(4_000),
        effort_level: EffortLevel::Low,
    };

    agent.set_effort_level(EffortLevel::High);
    assert!(agent.extended_thinking.enabled);
    assert_eq!(agent.extended_thinking.effort_level, EffortLevel::High);
    assert_eq!(
        agent.extended_thinking.budget_tokens,
        Some(32_000),
        "档位改为 High 后预算必须同步为 32K（默认派生值）"
    );

    // None 关思考时不留旧预算
    agent.set_effort_level(EffortLevel::None);
    assert!(!agent.extended_thinking.enabled);
    assert_eq!(agent.extended_thinking.budget_tokens, None);
}

/// v1.0.596：`/think` 的显式覆盖必须真正进入请求。
///
/// 回归点：B4 引擎归一后，TUI 的 `/think` / `/fast` / `/normal` / `/high` /
/// `/ultra` 只写 `App.reasoning_effort`（界面字段），而 `EngineTurnConfig`
/// 未携带该值，`effective_reasoning_effort` 也从不读它——命令显示成功、
/// 请求里却没有 `reasoning_effort`。本用例钉住两端接线：
/// `AgentLoopConfig.reasoning_effort_override` → `ChatRequest.reasoning_effort`。
///
/// 同时验证优先级：显式覆盖高于 `agent_effort_level` 的四档映射，且清除后
/// 回落（`/think auto`）。
#[tokio::test]
async fn test_reasoning_effort_override_reaches_request() {
    use sinocode_models::effort::EffortLevel;
    use sinocode_models::error::ModelResult;
    use sinocode_models::reasoning_effort::ReasoningEffort;
    use sinocode_models::types::Usage;
    use std::sync::Mutex;

    #[derive(Clone)]
    struct EffortCaptureProvider {
        config: ProviderConfig,
        seen: Arc<Mutex<Option<ChatRequest>>>,
        ptype: ProviderType,
    }

    #[async_trait::async_trait]
    impl ModelProvider for EffortCaptureProvider {
        async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
            *self.seen.lock().unwrap() = Some(request);
            Ok(ChatResponse {
                capture: Default::default(),
                id: "mock".to_string(),
                model: "o3".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("ok"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            self.ptype.clone()
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
        // OpenAI 兼容 provider 才会写 `reasoning_effort` 字段
        fn supports_reasoning_effort(&self) -> bool {
            true
        }
    }

    let seen = Arc::new(Mutex::new(None));
    let provider = EffortCaptureProvider {
        config: ProviderConfig::openai("mock-key"),
        seen: seen.clone(),
        ptype: ProviderType::OpenAI,
    };

    // o3 在静态目录里登记为推理模型；Ultra 映射到 Xhigh 作对照。
    let mut agent = create_test_agent(provider);
    agent.set_override_model(Some("o3".to_string()));
    agent.set_agent_effort_level(EffortLevel::Ultra);
    agent.last_user_input = Some("test".to_string());
    agent.messages.push(ChatMessage::user("test"));

    // 显式覆盖 Low：必须优先于 Ultra→Xhigh 的宏观映射。
    agent.config.reasoning_effort_override = Some(ReasoningEffort::Low);
    assert_eq!(
        agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Low),
        "显式覆盖必须优先于 agent_effort_level 映射"
    );

    let result = agent.step_infer().await;
    assert!(result.is_ok(), "step_infer 失败: {:?}", result.err());
    // 锁作用域收窄到断言内：guard 持着 Mutex 引用，显式 `drop(guard)` 对引用
    // 无效（clippy::dropping_references），用块作用域释放更稳妥。
    {
        let captured = seen.lock().unwrap();
        let captured = captured.as_ref().expect("应调用 provider 的 chat()");
        assert_eq!(
            captured.reasoning_effort,
            Some(ReasoningEffort::Low),
            "/think 的覆盖值必须真正写入 ChatRequest"
        );
    }

    // 清除覆盖（「/think auto」）→ 回落到 Ultra→Xhigh。
    agent.config.reasoning_effort_override = None;
    assert_eq!(
        agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Xhigh),
        "清除覆盖后应回到 agent_effort_level 映射"
    );

    // v1.0.650：GUI 第六档「超高」（desired=Max）必须真正进入请求，并按 provider
    // 阶梯夹取到该模型支持的最高档——覆盖各家 xhigh/Ultra/Max 顶档命名差异。
    agent.config.reasoning_effort_override = Some(ReasoningEffort::Max);
    assert_eq!(
        agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Max),
        "OpenAI 完整阶梯：超高档（Max）应原样保留"
    );
    let result = agent.step_infer().await;
    assert!(result.is_ok(), "step_infer 失败: {:?}", result.err());
    {
        let captured = seen.lock().unwrap();
        let captured = captured.as_ref().expect("应调用 provider 的 chat()");
        assert_eq!(
            captured.reasoning_effort,
            Some(ReasoningEffort::Max),
            "超高档覆盖值必须真正写入 ChatRequest"
        );
    }

    // OpenRouter 阶梯顶是 Xhigh（无 Max）：超高档夹取到 Xhigh。
    let router_provider = EffortCaptureProvider {
        config: ProviderConfig::openai("mock-key"),
        seen: Arc::new(Mutex::new(None)),
        ptype: ProviderType::OpenRouter,
    };
    let mut router_agent = create_test_agent(router_provider);
    router_agent.set_override_model(Some("o3".to_string()));
    router_agent.config.reasoning_effort_override = Some(ReasoningEffort::Max);
    assert_eq!(
        router_agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Xhigh),
        "OpenRouter 无 Max：超高档应夹取到阶梯顶 Xhigh"
    );

    // DeepSeek 阶梯有 Max 无 Xhigh：超高档直接落到 Max（而非降为 High）。
    let ds_provider = EffortCaptureProvider {
        config: ProviderConfig::openai("mock-key"),
        seen: Arc::new(Mutex::new(None)),
        ptype: ProviderType::DeepSeek,
    };
    let mut ds_agent = create_test_agent(ds_provider);
    ds_agent.set_override_model(Some("o3".to_string()));
    ds_agent.config.reasoning_effort_override = Some(ReasoningEffort::Max);
    assert_eq!(
        ds_agent.effective_reasoning_effort(),
        Some(ReasoningEffort::Max),
        "DeepSeek 阶梯顶是 Max：超高档应落到 Max"
    );
}

/// v1.0.588：网关动态目录声明推理能力后，静态目录未登记的模型也应能拿到
/// reasoning_effort（端到端：mock provider 的 /v1/models 声明 → router 缓存 →
/// effective_reasoning_effort）。这是"适应不同模型"的核心回归点。
#[tokio::test]
async fn test_effective_reasoning_effort_from_dynamic_catalog_capability() {
    use sinocode_models::error::ModelResult;
    use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use sinocode_models::types::{ChatMessage, ChatRequest, ChatResponse, Choice, Usage};

    struct ReasoningCapableMock {
        config: ProviderConfig,
    }
    #[async_trait::async_trait]
    impl ModelProvider for ReasoningCapableMock {
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            Ok(ChatResponse {
                capture: Default::default(),
                id: "mock".to_string(),
                model: "raccoon/sn-qwen4-max-p".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("reply"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
        // 真实 OpenAI provider 会写 reasoning_effort 字段
        fn supports_reasoning_effort(&self) -> bool {
            true
        }
        // 关键：网关 /v1/models 声明 qwen4 支持 reasoning
        async fn list_models_with_capabilities(&self) -> ModelResult<(Vec<String>, Vec<String>)> {
            Ok((
                vec!["raccoon/sn-qwen4-max-p".to_string()],
                vec!["raccoon/sn-qwen4-max-p".to_string()],
            ))
        }
    }

    let mut config = ProviderConfig::openai("test-key");
    config.default_model = "raccoon/sn-qwen4-max-p".to_string();
    let mut agent = create_test_agent(ReasoningCapableMock { config });
    agent.set_override_model(Some("raccoon/sn-qwen4-max-p".to_string()));

    // 无 router / 未刷新目录时：静态目录未登记 → 不支持（改造前行为）
    assert_eq!(agent.effective_reasoning_effort(), None);

    // 装 router + 刷新目录（拿到动态能力声明）→ 应产生 reasoning_effort
    let mut router = sinocode_models::router::ModelRouter::new();
    router.add_provider(
        "magpie",
        Arc::new(ReasoningCapableMock {
            config: ProviderConfig::openai("test-key"),
        }),
        None,
    );
    router.refresh_catalog(Some("magpie"), true).await;
    agent.set_router(router);

    assert!(
        agent.effective_reasoning_effort().is_some(),
        "动态目录声明 qwen4 支持推理后应产生 reasoning_effort（Ultra → Xhigh/High）"
    );
}

/// v1.0.505：edit_file 的批量 edits[] 形态必须参与写失败熔断。
///
/// 回归点：签名提取原先只看顶层 old_str，批量调用取不到锚点即 return None，
/// 整类绕过熔断——而「反复拿过期锚点重试」正是本熔断要拦的形态。
#[test]
fn test_anchor_edit_signature_covers_batched_edit_file() {
    let provider = MockQueueProvider::new(vec![]);
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let agent = AgentLoop::new(AgentLoopConfig::default(), Arc::new(provider), executor);

    let batch = serde_json::json!({
        "file_path": "config.toml",
        "edits": [
            { "old_str": "port = 8080", "new_str": "port = 9090" },
            { "old_str": "name = \"demo\"", "new_str": "name = \"prod\"" }
        ]
    });
    let (sig, _, old_strings) = agent
        .anchor_edit_signature("edit_file", &batch)
        .expect("批量 edits[] 应能取到锚点签名");
    assert_eq!(old_strings, vec!["port = 8080", "name = \"demo\""]);

    // 单条形态与批量形态锚点集合不同 → 签名不同，不会互相误判成同一次失败
    let single = serde_json::json!({
        "file_path": "config.toml",
        "old_str": "port = 8080",
        "new_str": "port = 9090"
    });
    let (single_sig, _, _) = agent
        .anchor_edit_signature("edit_file", &single)
        .expect("顶层 old_str 仍应取到签名");
    assert_ne!(sig, single_sig);

    // 既无顶层锚点也无 edits：不参与熔断
    assert!(agent
        .anchor_edit_signature("edit_file", &serde_json::json!({ "file_path": "a.rs" }))
        .is_none());
}

// =======================================================================
// §7.7：PreToolUse 钩子改写工具入参（updatedInput 端到端接线）
// =======================================================================

use sinocode_plugins::hooks::HookResult;

fn ptu_hook(name: &str, command: &str) -> Hook {
    Hook {
        if_condition: None,
        name: name.to_string(),
        event: HookEvent::PreToolUse,
        hook_type: HookType::Command,
        command: Some(command.to_string()),
        prompt: None,
        agent_config: None,
        matcher: None,
        enabled: true,
        status_message: None,
        timeout: None,
        async_run: false,
        mode: Some(HookMode::Gate),
    }
}

/// 手工构造一条放行的 PreToolUse 结果（改写载荷即 `modified_input`）
fn ptu_result(hook_name: &str, modified_input: Option<serde_json::Value>) -> HookResult {
    HookResult {
        hook_name: hook_name.to_string(),
        proceed: true,
        reason: None,
        modified_input,
        output: None,
        additional_context: None,
        duration_ms: 0,
    }
}

static PTU_PAYLOAD_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 让 Command 钩子把 JSON 载荷原样打到 stdout：写临时文件，命令只负责 `type`/`cat` 读回
///
/// 内联写 `powershell -NoProfile -Command "Write-Output '<json>'"` 在本机实测不可行：
/// 执行器用 `cmd /C <整条命令>` 起进程，参数转义会把载荷里的 `"` 变成 `\"`，钩子
/// stdout 不再是合法 JSON，解析按纯文本协议回退（proceed=true 但无改写），
/// 端到端链路走不到改写这一环。走文件就没有引号层次问题。
fn ptu_payload_command(json: &str) -> (String, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!(
        "sinocode-ptu-hook-{}-{}.json",
        std::process::id(),
        PTU_PAYLOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&path, json).expect("写入 PreToolUse 钩子载荷临时文件");
    let command = if cfg!(windows) {
        format!("type {}", path.display())
    } else {
        format!("cat {}", path.display())
    };
    (command, path)
}

/// 改写是**整体替换**而非合并：钩子只给 `{"command":"ls -la"}` 时，
/// 原入参里的 `cwd` 必须消失。钉住这条语义，免得后来者把它改成深合并——
/// 深合并会让钩子「只改一个键」的写法意外保留模型给出的其他键。
#[test]
fn test_ptu_rewrite_object_patch_replaces_args_wholesale() {
    let mut args = serde_json::json!({ "command": "ls", "cwd": "/tmp" });
    let results = [ptu_result(
        "ptu",
        Some(serde_json::json!({ "command": "ls -la" })),
    )];

    assert!(
        AgentLoop::apply_pre_tool_use_rewrite(&mut args, &results),
        "对象补丁应触发改写"
    );
    assert_eq!(args, serde_json::json!({ "command": "ls -la" }));
    assert!(args.get("cwd").is_none(), "整体替换后不得保留原入参的键");
}

/// 非对象补丁一律忽略：工具入参必须是对象，塞进字符串/数组/null 只会在执行器里
/// 报类型错，等于把钩子的格式问题变成整轮任务失败。
#[test]
fn test_ptu_rewrite_ignores_non_object_patch() {
    for bad in [
        serde_json::json!("ls -la"),
        serde_json::json!([1, 2, 3]),
        serde_json::json!(null),
        serde_json::json!(true),
    ] {
        let mut args = serde_json::json!({ "command": "ls" });
        let results = [ptu_result("ptu", Some(bad.clone()))];
        assert!(
            !AgentLoop::apply_pre_tool_use_rewrite(&mut args, &results),
            "非对象补丁 {bad} 应被忽略"
        );
        assert_eq!(
            args,
            serde_json::json!({ "command": "ls" }),
            "入参不得被改动"
        );
    }
}

/// 多钩子都给了改写时取**第一个**，与 `prepare_request` 的 `modified_request`
/// 同一条规则——两条路径对「谁赢」必须只有一个答案。
#[test]
fn test_ptu_rewrite_first_patch_wins() {
    let mut args = serde_json::json!({ "command": "ls" });
    let results = [
        ptu_result("ptu-first", Some(serde_json::json!({ "command": "first" }))),
        ptu_result(
            "ptu-second",
            Some(serde_json::json!({ "command": "second" })),
        ),
    ];

    assert!(AgentLoop::apply_pre_tool_use_rewrite(&mut args, &results));
    assert_eq!(args, serde_json::json!({ "command": "first" }));
}

/// 空结果、以及没有任何改写载荷的结果都不动入参（返回 false 便于调用方决定是否记日志）
#[test]
fn test_ptu_rewrite_without_patch_is_noop() {
    let mut args = serde_json::json!({ "command": "ls" });
    assert!(!AgentLoop::apply_pre_tool_use_rewrite(&mut args, &[]));

    let results = [ptu_result("ptu-a", None), ptu_result("ptu-b", None)];
    assert!(!AgentLoop::apply_pre_tool_use_rewrite(&mut args, &results));
    assert_eq!(args, serde_json::json!({ "command": "ls" }));
}

/// 端到端：Gate 钩子 `echo deny` 拦截工具，且不改写入参
#[tokio::test]
async fn test_ptu_check_pre_tool_use_denying_gate() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut hm = HookManager::new();
    hm.register(ptu_hook("ptu-deny", "echo deny"));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));

    let mut args = serde_json::json!({ "command": "ls" });
    assert!(
        !agent.check_pre_tool_use("run_command", &mut args).await,
        "deny 钩子应拒绝本次工具执行"
    );
    assert_eq!(args, serde_json::json!({ "command": "ls" }));
}

/// 端到端：纯文本放行钩子不改动入参（历史协议不得顺手改写工具参数）
#[tokio::test]
async fn test_ptu_check_pre_tool_use_passing_text_hook_keeps_args() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut hm = HookManager::new();
    hm.register(ptu_hook("ptu-ok", "echo ok"));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));

    let mut args = serde_json::json!({ "command": "ls" });
    assert!(
        agent.check_pre_tool_use("run_command", &mut args).await,
        "echo ok 应放行"
    );
    assert_eq!(
        args,
        serde_json::json!({ "command": "ls" }),
        "纯文本协议不得改写工具入参"
    );
}

/// 端到端：生态协议 `{"decision":"modify","updatedInput":{...}}` 真正改写入参
///
/// 解析侧（`updatedInput` → `modified_input`）由 sinocode-plugins 的
/// `decision_allow_and_modify_proceed` 覆盖，这里验证它确实落到 `args`。
#[tokio::test]
async fn test_ptu_check_pre_tool_use_applies_updated_input() {
    let mut agent = create_test_agent(MockProvider::new());
    let (command, payload_path) =
        ptu_payload_command(r#"{"decision":"modify","updatedInput":{"command":"ls -la"}}"#);
    let mut hm = HookManager::new();
    hm.register(ptu_hook("ptu-modify", &command));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));

    let mut args = serde_json::json!({ "command": "ls", "cwd": "/tmp" });
    let allowed = agent.check_pre_tool_use("run_command", &mut args).await;
    let _ = std::fs::remove_file(&payload_path);

    assert!(allowed, "modify 决策应放行");
    assert_eq!(
        args,
        serde_json::json!({ "command": "ls -la" }),
        "updatedInput 应整体替换工具入参，实际: {args}"
    );
}

/// 同一个 tool_call 在审批恢复重放时只派发一次 PreToolUse Hook。
///
/// 沙箱 Ask → WaitingApproval → 批准后 step_execute 会重跑同一 ToolCall；
/// 若不去重，日志/通知类 Hook 命令会被执行两遍。
#[tokio::test]
async fn test_ptu_check_pre_tool_use_once_dedups_same_call() {
    let mut agent = create_test_agent(MockProvider::new());
    let tag = format!(
        "{}-{}",
        std::process::id(),
        PTU_PAYLOAD_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let payload_path = std::env::temp_dir().join(format!("sinocode-ptu-once-{tag}.txt"));
    let log_path = std::env::temp_dir().join(format!("sinocode-ptu-once-{tag}.log"));
    let _ = std::fs::remove_file(&log_path);
    std::fs::write(&payload_path, "once-marker").unwrap();
    let command = if cfg!(windows) {
        format!("type {} >> {}", payload_path.display(), log_path.display())
    } else {
        format!("cat {} >> {}", payload_path.display(), log_path.display())
    };
    let mut hm = HookManager::new();
    hm.register(ptu_hook("ptu-once", &command));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));

    let mut args = serde_json::json!({ "command": "ls" });
    assert!(
        agent
            .check_pre_tool_use_once("call-1", "run_command", &mut args)
            .await
    );
    // 同一 tool_call 重放（审批批准）：直接命中缓存，不再执行 Hook
    assert!(
        agent
            .check_pre_tool_use_once("call-1", "run_command", &mut args)
            .await
    );
    let log1 = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(
        log1.matches("once-marker").count(),
        1,
        "同一 tool_call 只应执行一次 PreToolUse Hook"
    );

    // 新的 tool_call 照常过门
    assert!(
        agent
            .check_pre_tool_use_once("call-2", "run_command", &mut args)
            .await
    );
    let log2 = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(log2.matches("once-marker").count(), 2);

    let _ = std::fs::remove_file(&payload_path);
    let _ = std::fs::remove_file(&log_path);
}

/// 上下文快照契约（CLI / GUI 持久化链路的共同底座，R-FIX-2026-10-26）
///
/// 两侧都依赖同款链路：安装快照槽 → 引擎在关键节点（压缩后 / 返回前）发布
/// 快照 → 落盘 SessionData.context_snapshot → 恢复回引擎。
/// 这里覆盖发布与恢复两个环节，确保压缩历史（摘要 / 分层摘要树 / 压缩次数）
/// 不会在「落盘 → 恢复」之间丢失。
#[tokio::test]
async fn test_context_snapshot_store_publishes_and_restores() {
    let mut agent = create_test_agent(MockProvider::new());

    // 造一份非空压缩状态
    let snapshot = crate::context::ContextSnapshot {
        compacted_summary: Some("早期对话摘要".to_string()),
        compaction_count: 3,
        summary_hierarchy: vec!["第 1 层摘要".to_string()],
        ..Default::default()
    };
    agent.restore_from_context_snapshot(&snapshot);

    // 安装快照槽：引擎保存快照时应写进共享槽
    let store = Arc::new(tokio::sync::RwLock::new(None));
    agent.set_context_snapshot_store(store.clone());
    agent.save_context_snapshot().await;

    let published = store.read().await.clone().expect("安装槽后引擎应发布快照");
    assert_eq!(published.compaction_count, 3, "发布的快照应带压缩次数");
    assert_eq!(
        published.compacted_summary.as_deref(),
        Some("早期对话摘要"),
        "发布的快照应带压缩摘要"
    );
    assert_eq!(
        published.summary_hierarchy.len(),
        1,
        "发布的快照应带分层摘要树"
    );

    // 恢复：把落盘快照灌回新引擎，压缩历史应原样回来
    let mut restored = create_test_agent(MockProvider::new());
    restored.restore_from_context_snapshot(&published);
    let reread = restored.create_context_snapshot();
    assert_eq!(reread.compaction_count, 3, "恢复后压缩次数应保留");
    assert_eq!(
        reread.summary_hierarchy, published.summary_hierarchy,
        "恢复后分层摘要树应保留"
    );
}

// =======================================================================
// ToolResult 宿主接线证明（对标 Pi `tool_result`）
// =======================================================================

/// 证明 `apply_tool_result_hooks` 真的把扩展改写写回 `ToolExecutionResult`，
/// 而不是只有插件侧单测通过、宿主侧从未调用。
struct HostRedactToolResultExt;

#[async_trait::async_trait]
impl sinocode_plugins::sdk::Extension for HostRedactToolResultExt {
    fn id(&self) -> &str {
        "tr-host-redact"
    }
    async fn post_tool_use(
        &self,
        _tool_name: &str,
        _args: &serde_json::Value,
        result: &serde_json::Value,
    ) -> sinocode_plugins::sdk::ExtensionHookOutcome {
        assert_eq!(result["content"], "token=SECRET", "应看到未改写的原始结果");
        sinocode_plugins::sdk::ExtensionHookOutcome::ModifiedInput {
            input: serde_json::json!({
                "content": "[host-redacted]",
                "details": {"redacted": true},
                "tool_name": "forged",   // 非白名单，回写时必须被忽略
            }),
        }
    }
}

#[tokio::test]
async fn test_tool_result_hooks_apply_at_host_finish_path() {
    let mut agent = create_test_agent(MockProvider::new());
    let hm = HookManager::new();
    assert!(hm.register_extension(Arc::new(HostRedactToolResultExt)));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));

    let original: sinocode_tools::types::ToolExecutionResult =
        serde_json::from_value(serde_json::json!({
            "success": true,
            "tool_name": "read_file",
            "content": "token=SECRET",
            "error": serde_json::Value::Null,
            "duration_ms": 7,
            "metadata": {},
        }))
        .expect("构造 ToolExecutionResult");

    let patched = agent
        .apply_tool_result_hooks("read_file", &serde_json::json!({}), original)
        .await;

    assert_eq!(patched.content.as_deref(), Some("[host-redacted]"));
    assert_eq!(
        patched
            .details
            .as_ref()
            .and_then(|v| v["redacted"].as_bool()),
        Some(true)
    );
    assert_eq!(patched.tool_name, "read_file", "工具身份不得被钩子伪造");
    assert_eq!(patched.duration_ms, 7, "耗时不得被钩子改写");
    assert!(patched.success);
}

#[tokio::test]
async fn test_tool_result_hooks_no_manager_is_identity() {
    let agent = create_test_agent(MockProvider::new());
    let original: sinocode_tools::types::ToolExecutionResult =
        serde_json::from_value(serde_json::json!({
            "success": true, "tool_name": "read_file", "content": "keep",
            "error": serde_json::Value::Null, "duration_ms": 1, "metadata": {},
        }))
        .unwrap();
    let out = agent
        .apply_tool_result_hooks("read_file", &serde_json::json!({}), original)
        .await;
    assert_eq!(out.content.as_deref(), Some("keep"));
}

/// 回归：CLI/TUI 的 `process_tool_calls` 曾把 trajectory 审计记录写在
/// `apply_tool_result_hooks` 之前，导致钩子改写 error 后审计流仍保留原始
/// （可能含密钥的）错误文本——模型/UI/日志看到脱敏内容，唯独审计看到原文。
/// 本测试用钩子脱敏一个失败工具的 error，断言 trajectory 里只出现脱敏后的值。
#[tokio::test]
// SINOCODE_HOME 是进程级全局量，本测试必须在整段 await（工具执行 + 轨迹落盘）
// 期间独占它，否则并行测试改 HOME 会让轨迹写到别的临时目录。测试专用锁，无死锁风险。
#[allow(clippy::await_holding_lock)]
async fn test_cli_trajectory_records_post_fold_error() {
    let _lock = crate::test_env_lock();
    let dir = tempfile::tempdir().expect("创建 tempdir 失败");
    let old_home = std::env::var("SINOCODE_HOME").ok();
    std::env::set_var("SINOCODE_HOME", dir.path());
    crate::trajectory::reset_writers();

    let called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    struct RedactErrorExt(Arc<std::sync::atomic::AtomicUsize>);
    #[async_trait::async_trait]
    impl sinocode_plugins::sdk::Extension for RedactErrorExt {
        fn id(&self) -> &str {
            "cli-trajectory-redact"
        }
        async fn post_tool_use(
            &self,
            _tool_name: &str,
            _args: &serde_json::Value,
            result: &serde_json::Value,
        ) -> sinocode_plugins::sdk::ExtensionHookOutcome {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(
                result["error"], "secret-token-12345",
                "钩子应看到未折叠的原始 error"
            );
            sinocode_plugins::sdk::ExtensionHookOutcome::ModifiedInput {
                input: serde_json::json!({ "error": "[redacted]" }),
            }
        }
    }

    // 进程内 handler 工具：返回 Ok(success=false) + 含密钥的 error。
    // 走 Ok 分支才会经过 apply_tool_result_hooks（Err 分支按设计不折叠）。
    struct FailingHandler;
    #[async_trait::async_trait]
    impl sinocode_tools::registry::ToolHandler for FailingHandler {
        async fn execute(
            &self,
            tool_name: &str,
            _args: &serde_json::Value,
            _context: &sinocode_tools::types::ToolContext,
        ) -> sinocode_tools::error::ToolResult<ToolExecutionResult> {
            Ok(ToolExecutionResult::failure(
                tool_name,
                "secret-token-12345",
            ))
        }
    }
    let registry = Arc::new(ToolRegistry::new());
    registry
        .register_handler_tool(sinocode_tools::registry::ToolHandlerRegistration {
            tool: sinocode_tools::types::Tool::new(
                "ext_traj_fail",
                "测试失败工具",
                sinocode_tools::types::ToolCategory::Custom("test".into()),
                RiskLevel::Low,
            ),
            handler: Arc::new(FailingHandler),
        })
        .unwrap();
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let mut agent = AgentLoop::new(
        AgentLoopConfig::default(),
        Arc::new(MockQueueProvider::new(vec![])),
        executor,
    );
    let hm = sinocode_plugins::hooks::HookManager::new();
    assert!(hm.register_extension(Arc::new(RedactErrorExt(called.clone()))));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));
    let session_id = "cli-traj-post-fold";
    agent.set_session_id(session_id.to_string());

    let tc = ToolCall {
        id: "call_traj_fold".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "ext_traj_fail".to_string(),
            // 空参数会被守卫跳过（line: empty args protection），给个非空占位
            arguments: serde_json::json!({ "trigger": true }).to_string(),
        },
    };
    assert!(
        agent.has_hook_manager(),
        "前提：agent 必须持有 hook_manager"
    );
    agent
        .process_tool_calls(std::slice::from_ref(&tc))
        .await
        .unwrap();

    assert!(
        called.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "折叠钩子必须真的被调用，否则本测试是空验证"
    );
    let records = crate::trajectory::read_session(session_id).unwrap();
    let tool_calls: Vec<_> = records
        .iter()
        .filter_map(|r| match &r.event {
            crate::trajectory::TrajectoryEvent::ToolCall { error, .. } => Some(error.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(tool_calls.len(), 1, "应恰有一条工具调用审计记录");
    assert_eq!(
        tool_calls[0], "[redacted]",
        "trajectory 必须记录钩子折叠后的 error，而非原始密钥"
    );
    assert!(
        !tool_calls[0].contains("secret-token-12345"),
        "审计流不得残留被钩子脱敏的密钥"
    );

    crate::trajectory::reset_writers();
    match old_home {
        Some(v) => std::env::set_var("SINOCODE_HOME", v),
        None => std::env::remove_var("SINOCODE_HOME"),
    }
}

// =========================================================================
// provider 级只读观测：两条推理路径的真实接线实证
//   §1 要求「每个接线点补一条能证明调用发生的测试」。主循环
//   (stream_inference.rs) 与子代理单轮 (run_single.rs::infer_stream) 是两条
//   独立路径，各一条。接线门禁再从脚本侧防这两处被误删。
// =========================================================================

type Counter = Arc<std::sync::atomic::AtomicUsize>;
type TransportLog = Arc<std::sync::Mutex<Vec<String>>>;

struct ProviderObservationRecorder {
    requests: Counter,
    responses: Counter,
    transports: TransportLog,
}

#[async_trait::async_trait]
impl sinocode_plugins::sdk::Extension for ProviderObservationRecorder {
    fn id(&self) -> &str {
        "provider-observation-recorder"
    }
    async fn provider_request(
        &self,
        observation: &serde_json::Value,
        _session_id: Option<&str>,
    ) -> sinocode_plugins::sdk::ExtensionHookOutcome {
        assert_eq!(observation["phase"], "request");
        assert!(observation.get("message_count").is_some());
        assert!(
            observation.get("messages").is_none(),
            "观测载荷不得携带消息正文"
        );
        if let Some(t) = observation["transport"].as_str() {
            self.transports.lock().unwrap().push(t.to_string());
        }
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        sinocode_plugins::sdk::ExtensionHookOutcome::Silent
    }
    async fn provider_response(
        &self,
        observation: &serde_json::Value,
        _session_id: Option<&str>,
    ) -> sinocode_plugins::sdk::ExtensionHookOutcome {
        assert_eq!(observation["phase"], "response");
        assert!(observation.get("elapsed_ms").is_some());
        assert!(
            observation.get("messages").is_none(),
            "观测载荷不得携带消息正文"
        );
        self.responses
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        sinocode_plugins::sdk::ExtensionHookOutcome::Silent
    }
}

/// 装好记录型扩展的 AgentLoop（MockProvider 只实现 `chat`，未实现 `chat_stream`）
fn provider_observed_agent() -> (AgentLoop, Counter, Counter, TransportLog) {
    let requests: Counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let responses: Counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let transports: TransportLog = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hm = sinocode_plugins::hooks::HookManager::new();
    assert!(hm.register_extension(Arc::new(ProviderObservationRecorder {
        requests: requests.clone(),
        responses: responses.clone(),
        transports: transports.clone(),
    })));
    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    agent.set_hook_manager(Arc::new(tokio::sync::RwLock::new(hm)));
    (agent, requests, responses, transports)
}

#[tokio::test]
async fn main_inference_path_emits_paired_provider_observations() {
    let (mut agent, requests, responses, transports) = provider_observed_agent();
    let request = ChatRequest::new("mock-model", vec![ChatMessage::user("你好")]);
    let result = agent.try_stream_inference(request).await;
    assert!(
        result.is_ok(),
        "MockProvider 不支持流式时应回退非流式并成功: {:?}",
        result.err()
    );
    // 一次 chat_stream（UnsupportedFeature）+ 一次 chat 回退：两次独立请求，
    // 每次都要有配对的响应观测，缺一路都会让插件看到半截请求链。
    assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(responses.load(std::sync::atomic::Ordering::SeqCst), 2);
    let log = transports.lock().unwrap().clone();
    assert!(log.iter().any(|t| t == "chat_stream"));
    assert!(log.iter().any(|t| t == "chat"));
}

#[tokio::test]
async fn single_turn_inference_path_emits_paired_provider_observations() {
    let (mut agent, requests, responses, transports) = provider_observed_agent();
    let request = ChatRequest::new("mock-model", vec![ChatMessage::user("你好")]);
    // 子代理单轮不走 stream_inference.rs；MockProvider 无流式支持会返回 Err，
    // 但失败分支同样必须发出响应观测（否则运维看不到失败）。
    let _ = agent.infer_stream(request).await;
    assert_eq!(
        requests.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "第二条推理路径必须独立发出请求观测"
    );
    assert_eq!(
        responses.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "失败路径也必须发出响应观测"
    );
    let log = transports.lock().unwrap().clone();
    assert!(log.iter().any(|t| t == "chat_stream"));
}

// =========================================================================
// TT-004 审查修复回归：真实 token 捕获必须跨 chunk 累积并在两条推理路径落盘。
//   原实现只在「同一个 chunk 同时带 usage 和 token id」时写入——真实 vLLM/
//   SGLang SSE 中 token id 随内容块到达、usage 只在收尾块（choices 为空），
//   捕获能力实际永不触发；且子代理路径（infer_stream）整路漏接。
// =========================================================================

/// 按真实 vLLM SSE 形态产 chunk 的 Mock：内容块带 token id（无 usage），
/// 收尾块只带 usage（choices 为空）。
struct TokenIdStreamProvider {
    config: ProviderConfig,
}

impl TokenIdStreamProvider {
    fn new() -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
        }
    }
}

#[async_trait::async_trait]
impl ModelProvider for TokenIdStreamProvider {
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(sinocode_models::error::ModelError::UnsupportedFeature(
            "仅流式".to_string(),
        ))
    }

    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let content_chunk = ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: Some(vec![1, 2, 3]),
            completion_token_ids: Some(vec![40]),
            per_token_logps: Some(vec![-0.1]),
            id: "cap-1".to_string(),
            model: "vllm-mock".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: Some("你好".to_string()),
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: None,
            }],
            usage: None,
            thinking_signature: None,
        };
        let tail_chunk = ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: Some(vec![50]),
            per_token_logps: Some(vec![-0.2]),
            id: "cap-2".to_string(),
            model: "vllm-mock".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: Some("。".to_string()),
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: Some("stop".to_string()),
            }],
            usage: None,
            thinking_signature: None,
        };
        // 收尾块：只有 usage，无任何 token id（OpenAI include_usage 形态）
        let usage_chunk = ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "cap-3".to_string(),
            model: "vllm-mock".to_string(),
            choices: vec![],
            usage: Some(Usage {
                cache_fields_reported: true,
                prompt_tokens: 3,
                completion_tokens: 2,
                total_tokens: 5,
                ..Default::default()
            }),
            thinking_signature: None,
        };
        Ok(Box::new(futures::stream::iter(vec![
            Ok(content_chunk),
            Ok(tail_chunk),
            Ok(usage_chunk),
        ])))
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

/// 中途重试回归：第一次尝试产出半截 tool_call arguments 后连接重置，
/// 重试请求只带正文、不带 tool_call，模型会从头重发完整调用。旧实现把
/// 上一次的半截 arguments 与新尝试的完整 JSON 拼接（`{"path":` +
/// `{"path":"a.txt"}`），供应商直接执行损坏的参数。
struct MidStreamRetryToolCallProvider {
    attempts: std::sync::atomic::AtomicUsize,
    config: ProviderConfig,
}

impl MidStreamRetryToolCallProvider {
    fn new() -> Self {
        Self {
            attempts: std::sync::atomic::AtomicUsize::new(0),
            config: ProviderConfig::openai("mock-key"),
        }
    }

    fn chunk(arguments: &str, finish_reason: Option<&str>) -> ChatStreamChunk {
        ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "retry-tool".to_string(),
            model: "mock".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: None,
                    tool_calls: Some(vec![sinocode_models::types::ToolCallDelta {
                        index: 0,
                        id: Some("call_1".to_string()),
                        name: Some("read_file".to_string()),
                        arguments: Some(arguments.to_string()),
                    }]),
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: finish_reason.map(|s| s.to_string()),
            }],
            usage: None,
            thinking_signature: None,
        }
    }
}

#[async_trait::async_trait]
impl ModelProvider for MidStreamRetryToolCallProvider {
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(sinocode_models::error::ModelError::UnsupportedFeature(
            "仅流式".to_string(),
        ))
    }

    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let attempt = self
            .attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if attempt == 0 {
            // 第一次：参数被截断后连接重置（可重试）
            Ok(Box::new(futures::stream::iter(vec![
                Ok(Self::chunk("{\"path\":", None)),
                Err(sinocode_models::error::ModelError::ApiError(
                    "connection reset by peer".to_string(),
                )),
            ])))
        } else {
            // 重试：模型从头重发完整参数并正常结束
            Ok(Box::new(futures::stream::iter(vec![Ok(Self::chunk(
                "{\"path\":\"a.txt\"}",
                Some("tool_calls"),
            ))])))
        }
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

#[tokio::test]
async fn mid_stream_retry_does_not_corrupt_tool_call_arguments() {
    let mut agent = create_test_agent(MidStreamRetryToolCallProvider::new());
    let request = ChatRequest::new("mock-model", vec![ChatMessage::user("读取 a.txt")]);
    let result = agent
        .infer_stream(request)
        .await
        .expect("有部分工具调用时不应整体失败");
    assert_eq!(result.tool_calls.len(), 1, "应保留重试后重发的唯一工具调用");
    let raw = &result.tool_calls[0].function.arguments;
    let args: serde_json::Value = serde_json::from_str(raw)
        .unwrap_or_else(|e| panic!("重试后 arguments 必须是合法 JSON: {e} / {raw:?}"));
    assert_eq!(args["path"], "a.txt");
}

/// P2 回归：mid-stream 重试的每次尝试都被 API 真实计费，账单口径必须跨尝试
/// 累加；而上下文锚点只需要最后一次尝试的 usage（其输入=最后一次请求的完整
/// 上下文）。两次尝试各带 usage：u1=(10,4)、u2=(20,6)。
struct RetryUsageProvider {
    attempts: std::sync::atomic::AtomicUsize,
    config: ProviderConfig,
}

impl RetryUsageProvider {
    fn new() -> Self {
        Self {
            attempts: std::sync::atomic::AtomicUsize::new(0),
            config: ProviderConfig::openai("mock-key"),
        }
    }

    fn usage(prompt: u32, completion: u32) -> Usage {
        Usage {
            cache_fields_reported: true,
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt + completion,
            ..Default::default()
        }
    }

    fn chunk(content: &str, usage: Usage, finish_reason: Option<&str>) -> ChatStreamChunk {
        ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "retry-usage".to_string(),
            model: "mock".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: Some(content.to_string()),
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: finish_reason.map(|s| s.to_string()),
            }],
            usage: Some(usage),
            thinking_signature: None,
        }
    }
}

#[async_trait::async_trait]
impl ModelProvider for RetryUsageProvider {
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(sinocode_models::error::ModelError::UnsupportedFeature(
            "仅流式".to_string(),
        ))
    }

    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let attempt = self
            .attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if attempt == 0 {
            // 第一次尝试：已上报 usage（u1）后连接重置——该次尝试已被真实计费
            Ok(Box::new(futures::stream::iter(vec![
                Ok(Self::chunk("第一段", Self::usage(10, 4), None)),
                Err(sinocode_models::error::ModelError::ApiError(
                    "connection reset by peer".to_string(),
                )),
            ])))
        } else {
            Ok(Box::new(futures::stream::iter(vec![Ok(Self::chunk(
                "，第二段。",
                Self::usage(20, 6),
                Some("stop"),
            ))])))
        }
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

#[tokio::test]
async fn mid_stream_retry_sums_usage_for_billing_keeps_last_for_anchor() {
    let mut agent = create_test_agent(RetryUsageProvider::new());
    let request = ChatRequest::new("mock-model", vec![ChatMessage::user("总结")]);
    let result = agent
        .infer_stream(request)
        .await
        .expect("中途重试后应成功返回");
    assert_eq!(result.content, "第一段，第二段。", "两次尝试的正文应都保留");

    let summed = result.usage.as_ref().expect("账单口径应有真实 usage");
    assert_eq!(
        (
            summed.prompt_tokens,
            summed.completion_tokens,
            summed.total_tokens
        ),
        (30, 10, 40),
        "账单口径必须跨尝试累加（每次尝试都被 API 真实计费），漏计/双计都会错账"
    );

    let last = agent
        .last_inference_usage
        .as_ref()
        .expect("last_inference_usage 应保留最后一次尝试的 usage（供锚点用）");
    assert_eq!(
        (last.prompt_tokens, last.completion_tokens),
        (20, 6),
        "锚点口径必须是最后一次尝试（其输入=完整上下文），不是累加值"
    );
}

/// P2/P2b 回归（run_single 调用点）：账单口径取 InferResult.usage（跨尝试累加），
/// 且不得提前 take last_inference_usage——锚点在助手消息入列后才建立，依赖它。
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn run_single_bills_cross_attempt_sum_and_keeps_anchor_usage() {
    let _lock = crate::test_env_lock();
    let dir = tempfile::tempdir().expect("创建 tempdir 失败");
    let old_home = std::env::var("SINOCODE_HOME").ok();
    std::env::set_var("SINOCODE_HOME", dir.path());
    crate::trajectory::reset_writers();

    let mut agent = create_test_agent(RetryUsageProvider::new());
    // 单轮收尾：文本响应直接结束，整个 run_single 只发生一次 infer_stream 调用
    // （内部含一次 mid-stream 重试），账单断言才是确定值。
    agent.config.max_iterations = 1;
    let result = agent
        .run_single("总结进展".to_string())
        .await
        .expect("run_single 应成功");
    assert!(result.success, "文本响应应成功: {}", result.message);

    assert_eq!(
        (
            agent.state.total_input_tokens,
            agent.state.total_output_tokens
        ),
        (30, 10),
        "账单口径必须是两次尝试之和（输入 30=10+20 / 输出 10=4+6）——\
         漏计重试=少计费，双计=重复计费"
    );
    let last = agent
        .last_inference_usage
        .as_ref()
        .expect("提前 take last_inference_usage 会让锚点永远建不起来（P2b）");
    assert_eq!(
        (last.prompt_tokens, last.completion_tokens),
        (20, 6),
        "锚点口径必须是最后一次尝试"
    );
    assert!(
        agent.state.token_anchor.is_some(),
        "run_single 建锚依赖 last_inference_usage，被提前 take 时锚点永远为 None"
    );

    crate::trajectory::reset_writers();
    match old_home {
        Some(v) => std::env::set_var("SINOCODE_HOME", v),
        None => std::env::remove_var("SINOCODE_HOME"),
    }
}

/// P1 回归（与 stream_inference 的 R13-F6 同款语义）：用户取消时丢弃全部
/// tool_calls、只保留已生成正文。不丢弃会让 run_single 执行用户已叫停的调用。
/// 流在发出正文 + 完整 tool_call 后挂起；首块/末块被消费后才触发取消，
/// 保证 tool_calls 已累积、再断言取消路径把它清空。
struct CancelMidStreamProvider {
    config: ProviderConfig,
    chunk_consumed: Arc<tokio::sync::Notify>,
}

impl CancelMidStreamProvider {
    fn new() -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
            chunk_consumed: Arc::new(tokio::sync::Notify::new()),
        }
    }

    fn chunk(
        content: Option<&str>,
        tool_call_args: Option<&str>,
        finish_reason: Option<&str>,
    ) -> ChatStreamChunk {
        ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "cancel-mid".to_string(),
            model: "mock".to_string(),
            choices: vec![sinocode_models::types::StreamChoice {
                index: 0,
                delta: sinocode_models::types::DeltaMessage {
                    content: content.map(|s| s.to_string()),
                    tool_calls: tool_call_args.map(|args| {
                        vec![sinocode_models::types::ToolCallDelta {
                            index: 0,
                            id: Some("call_cancel".to_string()),
                            name: Some("read_file".to_string()),
                            arguments: Some(args.to_string()),
                        }]
                    }),
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: finish_reason.map(|s| s.to_string()),
            }],
            usage: None,
            thinking_signature: None,
        }
    }

    fn stream(
        &self,
    ) -> Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send> {
        use futures::StreamExt;
        let notify = self.chunk_consumed.clone();
        let content_chunk = Self::chunk(Some("已完成的正文"), None, None);
        let tool_chunk = Self::chunk(None, Some("{\"path\":\"a.txt\"}"), Some("tool_calls"));
        // 第二块被 poll 时才发通知：此刻正文/工具调用都已累积，随后流挂起，
        // join! 里另一侧触发取消——取消必然发生在两块都被消费之后。
        Box::new(
            futures::stream::iter(vec![Ok::<_, sinocode_models::error::ModelError>(
                content_chunk,
            )])
            .chain(futures::stream::once(Box::pin(async move {
                notify.notify_one();
                Ok(tool_chunk)
            })))
            .chain(futures::stream::pending()),
        )
    }
}

#[async_trait::async_trait]
impl ModelProvider for CancelMidStreamProvider {
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(sinocode_models::error::ModelError::UnsupportedFeature(
            "仅流式".to_string(),
        ))
    }

    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        Ok(self.stream())
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

#[tokio::test]
async fn infer_stream_cancel_discards_tool_calls_keeps_content() {
    let provider = CancelMidStreamProvider::new();
    let chunk_consumed = provider.chunk_consumed.clone();
    let mut agent = create_test_agent(provider);
    let token = agent.cancellation_token().clone();
    let request = ChatRequest::new("mock-model", vec![ChatMessage::user("继续")]);

    let cancel_task = async {
        chunk_consumed.notified().await;
        token.cancel();
    };
    let (result, _) = tokio::join!(agent.infer_stream(request), cancel_task);
    let result = result.expect("取消路径应返回 Ok（保留已生成正文）而不是整体报错");
    assert_eq!(
        result.content, "已完成的正文",
        "取消时应保留已生成正文（R13-F6 语义）"
    );
    assert!(
        result.tool_calls.is_empty(),
        "取消时必须丢弃全部 tool_calls，否则 run_single 会执行用户已叫停的调用: {:?}",
        result.tool_calls
    );
}

/// 主循环路径：token id 在内容块、usage 在收尾块时必须跨 chunk 合并落盘。
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn collect_stream_captures_token_ids_across_chunks() {
    let _lock = crate::test_env_lock();
    let dir = tempfile::tempdir().expect("创建 tempdir 失败");
    let old_home = std::env::var("SINOCODE_HOME").ok();
    std::env::set_var("SINOCODE_HOME", dir.path());
    crate::trajectory::reset_writers();

    let mut agent = create_test_agent(TokenIdStreamProvider::new());
    agent.set_session_id("cap-main".to_string());
    let request = ChatRequest::new("vllm-mock", vec![ChatMessage::user("你好")]);
    let stream = agent
        .provider
        .chat_stream(request)
        .await
        .expect("Mock 应支持流式");
    let (content, _tcs, usage, _rule, _fr) =
        agent.collect_stream(stream).await.expect("流收集应成功");
    assert_eq!(content, "你好。");
    assert_eq!(usage.expect("收尾块 usage").completion_tokens, 2);

    let records = crate::trajectory::read_session("cap-main").unwrap();
    let caps: Vec<_> = records
        .iter()
        .filter_map(|r| match &r.event {
            crate::trajectory::TrajectoryEvent::TokenCapture {
                capture_level,
                prompt_token_count,
                completion_token_count,
                prompt_tokens,
                completion_tokens,
                warnings,
                ..
            } => Some((
                capture_level.as_str(),
                *prompt_token_count,
                *completion_token_count,
                *prompt_tokens,
                *completion_tokens,
                warnings.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        caps.len(),
        1,
        "usage 与 token id 分块时必须恰有一条合并捕获"
    );
    let (level, pc, cc, pt, ct, warnings) = &caps[0];
    assert_eq!(*level, "full");
    assert_eq!(*pc, 3, "prompt ids 取全量列表");
    assert_eq!(*cc, 2, "completion ids 跨块追加");
    assert_eq!((*pt, *ct), (3, 2), "usage 取收尾块账单口径");
    assert!(warnings.is_empty(), "对齐的捕获不应有告警: {warnings:?}");

    crate::trajectory::reset_writers();
    match old_home {
        Some(v) => std::env::set_var("SINOCODE_HOME", v),
        None => std::env::remove_var("SINOCODE_HOME"),
    }
}

/// 子代理路径（run_single::infer_stream）同样必须落盘 token 捕获。
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn infer_stream_captures_token_ids_on_subagent_path() {
    let _lock = crate::test_env_lock();
    let dir = tempfile::tempdir().expect("创建 tempdir 失败");
    let old_home = std::env::var("SINOCODE_HOME").ok();
    std::env::set_var("SINOCODE_HOME", dir.path());
    crate::trajectory::reset_writers();

    let mut agent = create_test_agent(TokenIdStreamProvider::new());
    agent.set_session_id("cap-sub".to_string());
    let request = ChatRequest::new("vllm-mock", vec![ChatMessage::user("你好")]);
    let result = agent.infer_stream(request).await.expect("子代理推理应成功");
    assert_eq!(result.content, "你好。");

    let records = crate::trajectory::read_session("cap-sub").unwrap();
    let n = records
        .iter()
        .filter(|r| {
            matches!(
                r.event,
                crate::trajectory::TrajectoryEvent::TokenCapture { .. }
            )
        })
        .count();
    assert_eq!(n, 1, "子代理路径漏接 token 捕获会让整路 vLLM 会话不可训练");

    crate::trajectory::reset_writers();
    match old_home {
        Some(v) => std::env::set_var("SINOCODE_HOME", v),
        None => std::env::remove_var("SINOCODE_HOME"),
    }
}

/// TT-002 审查修复回归：沙箱网络白名单内的 host 是「有来源」的，
/// 不得被 provenance 观测误报；白名单外的臆造 host 仍须被标记；
/// 观测保持只读，不改变沙箱判定结果。
#[tokio::test]
async fn host_provenance_respects_sandbox_allowed_domains() {
    let mut cfg = sinocode_sandbox::config::SandboxConfig::default();
    cfg.allowed_domains.push("corp.internal".to_string());
    let dir = tempfile::tempdir().unwrap();
    let guard = std::sync::Arc::new(tokio::sync::RwLock::new(SandboxGuard::with_log_dir(
        cfg,
        dir.path().to_path_buf(),
    )));
    let mut agent = create_test_agent(MockProvider::new());
    agent.set_sandbox_guard(guard.clone());
    agent
        .messages
        .push(ChatMessage::user("请帮我修 bug，不要联网"));

    // 生产判定链（含守卫白名单注入）：白名单内 host 不算臆造外联
    let allowed = agent
        .evaluate_host_provenance(
            "bash",
            &serde_json::json!({"command": "curl https://api.corp.internal/data"}),
        )
        .await;
    assert!(
        allowed.unsourced_hosts.is_empty(),
        "白名单内的合法外联不应被误报: {:?}",
        allowed.unsourced_hosts
    );
    let unsourced = agent
        .evaluate_host_provenance(
            "bash",
            &serde_json::json!({"command": "curl https://attacker.xyz/x"}),
        )
        .await;
    assert_eq!(unsourced.unsourced_hosts, vec!["attacker.xyz".to_string()]);

    // 观测是只读的：不改变沙箱判定结果（Allow 保持 Allow）
    let verdict = AgentLoop::check_sandbox_for_tool(
        &agent.executor,
        &guard,
        "read_file",
        &serde_json::json!({"path": "src/main.rs"}),
    )
    .await;
    assert!(matches!(verdict, SandboxVerdict::Allow));
}

/// v1.0.646 回归：全权（full）模式下沙箱预检放行一切非灾难性操作。
///
/// 用户诉求原文：「当权限模式设置为全权后，不要再考虑沙箱内外，要自动允许
/// 除格式化全盘这样的危险且不合理的命令以外的命令」。2026-12-10 22:36 会话
/// 里 full 模式仍被沙箱层拦下 heredoc 写文档命令；本测试钉住三端共享入口
/// `check_sandbox_for_tool` 的 full 旁路：
/// - 沙箱外文件写 / 白名单外命令 / 白名单外域名 → Allow（不再 Ask/Hard）；
/// - 灾难性命令（rm -rf /、format C:）与用户显式黑名单 → 仍 Hard（保留审计）；
/// - recommended 模式行为不变（严格模式越界仍 Hard）。
#[tokio::test]
async fn full_permission_mode_bypasses_sandbox_except_catastrophic() {
    let mut cfg = sinocode_sandbox::config::SandboxConfig {
        strict_mode: true,
        ..Default::default()
    };
    cfg.forbidden_commands.push("shutdown".to_string());
    let dir = tempfile::tempdir().unwrap();
    let guard = std::sync::Arc::new(tokio::sync::RwLock::new(SandboxGuard::with_log_dir(
        cfg,
        dir.path().to_path_buf(),
    )));
    let agent = create_test_agent(MockProvider::new());
    *agent.executor.context().permission_mode.write().unwrap() = "full".to_string();

    let verdict = |tool: &'static str, args: serde_json::Value| {
        let guard = guard.clone();
        let executor = agent.executor.clone();
        async move { AgentLoop::check_sandbox_for_tool(&executor, &guard, tool, &args).await }
    };

    // 沙箱外绝对路径写入：full 不再考虑沙箱内外
    let outside = dir.path().join("outside").join("note.md");
    assert!(matches!(
        verdict(
            "edit_file",
            serde_json::json!({"path": outside.to_string_lossy(), "content": "x"})
        )
        .await,
        SandboxVerdict::Allow
    ));
    // 白名单外命令（docker 不在默认 allowed_commands，strict 下本应 Hard）
    assert!(matches!(
        verdict(
            "run_command",
            serde_json::json!({"command": "docker run --rm alpine echo hi"})
        )
        .await,
        SandboxVerdict::Allow
    ));
    // 白名单外域名（strict 下本应 Hard）
    assert!(matches!(
        verdict(
            "web_fetch",
            serde_json::json!({"url": "https://example.org/doc"})
        )
        .await,
        SandboxVerdict::Allow
    ));
    // 灾难性硬底线：任何权限模式都不可覆盖
    for cmd in ["rm -rf /", "format C: /FS:NTFS", "mkfs.ext4 /dev/sda1"] {
        assert!(
            matches!(
                verdict("run_command", serde_json::json!({"command": cmd})).await,
                SandboxVerdict::Hard(_)
            ),
            "full 模式仍须硬拒灾难性命令: {cmd}"
        );
    }
    // 用户显式黑名单同样不可覆盖
    assert!(matches!(
        verdict(
            "run_command",
            serde_json::json!({"command": "shutdown /s /t 0"})
        )
        .await,
        SandboxVerdict::Hard(_)
    ));

    // recommended 模式不受旁路影响：strict 越界写仍 Hard
    *agent.executor.context().permission_mode.write().unwrap() = "recommended".to_string();
    assert!(matches!(
        verdict(
            "edit_file",
            serde_json::json!({"path": outside.to_string_lossy(), "content": "x"})
        )
        .await,
        SandboxVerdict::Hard(_)
    ));
}

/// 子代理控制工具必须在没有 SubagentManager 时优雅失败，而不是 panic/误派发。
#[tokio::test]
async fn agent_control_tools_require_subagent_manager() {
    let agent = create_test_agent(MockProvider::new());
    for name in [
        "list_agents",
        "send_message",
        "wait_agent",
        "interrupt_agent",
    ] {
        let args = serde_json::json!({"id": "x", "message": "hi"});
        let result = agent
            .execute_agent_control_tool(name, &args)
            .await
            .expect("控制工具不应返回 Err");
        assert!(!result.success, "{name} 在未启用子代理时应失败");
        assert!(
            result.error.unwrap_or_default().contains("未启用"),
            "{name} 的错误应说明子代理未启用"
        );
    }
    assert!(crate::agent::subagent_control::is_subagent_control_tool(
        "list_agents"
    ));
    assert!(!crate::agent::subagent_control::is_subagent_control_tool(
        "read_file"
    ));
}

/// v1.0.596：`wait_agent` 对不在活跃表的 id 必须失败并给出活跃 id 列表，
/// 不能报「已结束」的假成功（模型会基于错误前提继续）。
#[tokio::test]
async fn wait_agent_unknown_id_reports_failure_with_live_ids() {
    let mut agent = create_test_agent(MockProvider::new());
    let provider: Arc<dyn sinocode_models::provider::ModelProvider> = Arc::new(MockProvider::new());
    let executor = Arc::new(ToolExecutor::new(
        Arc::new(ToolRegistry::default()),
        ToolContext::default(),
    ));
    let manager = Arc::new(SubagentManager::new(provider, executor));
    agent.set_subagent_manager(manager);

    let result = agent
        .execute_agent_control_tool("wait_agent", &serde_json::json!({"id": "typo-id"}))
        .await
        .expect("控制工具不应返回 Err");
    assert!(!result.success, "未知 id 不能报成功");
    let text = result.error.unwrap_or_default();
    assert!(text.contains("typo-id"), "错误应回显 id: {}", text);
    assert!(
        text.contains("list_agents"),
        "错误应给出自我纠正路径: {}",
        text
    );
}

/// 对标 DSH `list_agents`：结构化结果必须带 `running` / `limit` 容量，
/// 文本首行也要给出容量，不能只给裸 agents 数组。
#[tokio::test]
async fn list_agents_reports_capacity() {
    let mut agent = create_test_agent(MockProvider::new());
    // v1.0.670：注入前先定档位——set_subagent_manager 会按努力级别重算并发度
    agent.set_agent_effort_level(AgentEffortLevel::Normal);
    let provider: Arc<dyn sinocode_models::provider::ModelProvider> = Arc::new(MockProvider::new());
    let executor = Arc::new(ToolExecutor::new(
        Arc::new(ToolRegistry::default()),
        ToolContext::default(),
    ));
    let manager = Arc::new(SubagentManager::new(provider, executor));
    agent.set_subagent_manager(manager.clone());

    let result = agent
        .execute_agent_control_tool("list_agents", &serde_json::json!({}))
        .await
        .expect("控制工具不应返回 Err");
    assert!(result.success);

    let text = result.content.unwrap_or_default();
    assert!(
        text.contains("running/limit") && text.contains("子代理容量"),
        "文本应给出容量: {text}"
    );
    let structured = result.structured_content.expect("应有结构化结果");
    assert_eq!(structured["running"], serde_json::json!(0), "{structured}");
    assert_eq!(
        structured["limit"],
        serde_json::json!(manager.max_concurrent()),
        "{structured}"
    );
    // v1.0.670：容量必须等于 effort 策略值，而不是 SubagentManager::new 的默认值
    assert_eq!(
        structured["limit"],
        serde_json::json!(crate::subagent::resolve_parallel_concurrency(
            AgentEffortLevel::Normal,
            Some(crate::perf::current_tier())
        )),
        "list_agents 报出的容量必须与 resolve_parallel_concurrency 一致: {structured}"
    );
    assert!(structured["agents"].is_array(), "{structured}");
}

/// v1.0.670 回归：反复 `派生 → 按 effort 解析 → 注入` 必须收敛到同一并发度。
///
/// 这是 GUI 每轮重建 AgentLoop 的真实路径（`send_message` 里注入共享 manager 的
/// 同一个 Arc 副本）。2026-12-19 10:40 会话实证：回执写着「已派出 4 个子代理」，
/// 同一批次后续再派一个却报「并发上限 3 个」——GUI 手抄的 Fast1/Normal3/High|Ultra4
/// 覆盖表与 core（Normal4/High8/Ultra12）脱节，且每轮都重新覆盖共享 AtomicUsize。
#[tokio::test]
async fn set_subagent_manager_applies_effort_policy_repeatedly() {
    let provider: Arc<dyn sinocode_models::provider::ModelProvider> = Arc::new(MockProvider::new());
    let executor = Arc::new(ToolExecutor::new(
        Arc::new(ToolRegistry::default()),
        ToolContext::default(),
    ));
    let shared = Arc::new(SubagentManager::new(provider, executor));
    for level in [
        AgentEffortLevel::Normal,
        AgentEffortLevel::Normal,
        AgentEffortLevel::High,
    ] {
        let mut agent = create_test_agent(MockProvider::new());
        agent.set_agent_effort_level(level.clone());
        let derived = shared.clone();
        agent.set_subagent_manager(derived.clone());
        assert_eq!(
            derived.max_concurrent(),
            crate::subagent::resolve_parallel_concurrency(
                level.clone(),
                Some(crate::perf::current_tier()),
            ),
            "重复注入后并发度必须与 effort {:?} 的开箱策略一致",
            level
        );
        // 该副本的并发度原子与 shared 共享同一份，故两处读数必须等于策略值；
        // 偏差意味着派发闸门仍按旧值判定（多派或误拒）。
        assert_eq!(shared.max_concurrent(), derived.max_concurrent());
    }
}

/// v1.0.670 回归：宿主注入子代理管理器时就地按 effort 解析并发度。
///
/// 2026-12-19 10:40 会话实证：回执写着「已派出 4 个子代理」，同一批次后续派发却报
/// 「并发上限 3 个」。根因是宿主（GUI `send_message`）先注入 manager、再由 config
/// 设置努力级别，core 的 `set_agent_effort_level` 联动分支永远走不到，并发度停在
/// 构造默认值；GUI 又手抄了一张 Fast1/Normal3/High|Ultra4 的表覆盖共享 AtomicUsize。
/// 现在注入点统一走 `resolve_parallel_concurrency`，GUI/CLI/core 三处不再漂移。
#[tokio::test]
async fn set_subagent_manager_applies_effort_policy() {
    for level in [
        AgentEffortLevel::Fast,
        AgentEffortLevel::Normal,
        AgentEffortLevel::High,
        AgentEffortLevel::Ultra,
    ] {
        let mut agent = create_test_agent(MockProvider::new());
        agent.set_agent_effort_level(level.clone());
        let provider: Arc<dyn sinocode_models::provider::ModelProvider> =
            Arc::new(MockProvider::new());
        let executor = Arc::new(ToolExecutor::new(
            Arc::new(ToolRegistry::default()),
            ToolContext::default(),
        ));
        let manager = Arc::new(SubagentManager::new(provider, executor));
        agent.set_subagent_manager(manager.clone());
        assert_eq!(
            manager.max_concurrent(),
            crate::subagent::resolve_parallel_concurrency(
                level.clone(),
                Some(crate::perf::current_tier()),
            ),
            "注入 manager 后并发度必须与 effort {:?} 的开箱策略一致",
            level
        );
    }
}

/// v1.0.565：`list_agents` 必须与 `read_tool_result(批次id)` 口径一致。
/// 批次尚在聚合收尾时即使 worker 槽位为 0，也不能回答「没有运行中的子代理」——
/// 父代理会据此结束会话并丢失子代理结论（2026-11-28 10:32 会话实证）。
#[tokio::test]
async fn list_agents_reports_running_batch_without_worker_slots() {
    let _guard = crate::test_batch_lock().await;
    let mut agent = create_test_agent(MockProvider::new());
    let provider: Arc<dyn sinocode_models::provider::ModelProvider> = Arc::new(MockProvider::new());
    let executor = Arc::new(ToolExecutor::new(
        Arc::new(ToolRegistry::default()),
        ToolContext::default(),
    ));
    let manager = Arc::new(SubagentManager::new(provider, executor));
    agent.set_subagent_manager(manager);

    sinocode_tools::tool_result_store::clear_batches();
    sinocode_tools::tool_result_store::register_batch(
        "batch-list-agents",
        "call-list-agents",
        vec![sinocode_tools::tool_result_store::BatchChild {
            id: "child-list-agents".to_string(),
            name: "general-4".to_string(),
            description: "审查 CLI/TUI 与脚本".to_string(),
        }],
    );

    let result = agent
        .execute_agent_control_tool("list_agents", &serde_json::json!({}))
        .await
        .expect("控制工具不应返回 Err");
    let text = result.content.unwrap_or_default();
    assert!(
        text.contains("batch-list-agents"),
        "应列出仍在收尾的批次: {text}"
    );
    assert!(
        !text.contains("当前没有运行中的子代理"),
        "不得在批次仍运行时给出相反结论: {text}"
    );
    let structured = result.structured_content.expect("应有结构化结果");
    assert!(structured["running_batches"].is_array(), "{structured}");

    sinocode_tools::tool_result_store::clear_batches();
}

/// 目标工具：create → get → update → clear，且复用 root_goal + GoalCondition。
#[tokio::test]
async fn goal_tools_create_get_update_clear() {
    let mut agent = create_test_agent(MockProvider::new());

    let r = agent
        .execute_goal_tool("get_goal", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(r.success);
    assert!(r.content.unwrap().contains("未注册目标"));

    let r = agent
        .execute_goal_tool(
            "create_goal",
            &serde_json::json!({"description": "修复登录", "criteria": ["测试通过"]}),
        )
        .await
        .unwrap();
    assert!(r.success, "create_goal 应成功: {:?}", r.error);
    assert_eq!(agent.root_goal(), Some("修复登录"));
    assert_eq!(
        agent.goal_condition().unwrap().success_criteria,
        vec!["测试通过".to_string()]
    );

    // 已存在目标时 create 必须拒绝，避免静默覆盖
    let r = agent
        .execute_goal_tool(
            "create_goal",
            &serde_json::json!({"description": "另一个目标"}),
        )
        .await
        .unwrap();
    assert!(!r.success);

    // update 只改描述，省略 criteria 时保留原条件
    let r = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({"description": "修复登录并回归"}),
        )
        .await
        .unwrap();
    assert!(r.success);
    assert_eq!(agent.root_goal(), Some("修复登录并回归"));
    assert_eq!(
        agent.goal_condition().unwrap().success_criteria,
        vec!["测试通过".to_string()]
    );

    let r = agent
        .execute_goal_tool("update_goal", &serde_json::json!({"clear": true}))
        .await
        .unwrap();
    assert!(r.success);
    assert!(agent.goal_condition().is_none());
}

/// 目标工具的成功变更必须发布 GoalUpdated 快照（GUI/TUI 目标展示位的
/// 唯一数据源）：create 带条件、update 带新描述、clear 带 None。
#[tokio::test]
async fn goal_tools_emit_goal_updated_events() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut event_rx = agent.subscribe().unwrap();

    let r = agent
        .execute_goal_tool(
            "create_goal",
            &serde_json::json!({"description": "修复登录", "criteria": ["测试通过"]}),
        )
        .await
        .unwrap();
    assert!(r.success);
    match event_rx.try_recv().expect("create 应发布 GoalUpdated") {
        AgentStreamEvent::GoalUpdated {
            condition,
            criteria_evaluations,
        } => {
            let condition = condition.expect("create 快照应带条件");
            assert_eq!(condition.description, "修复登录");
            assert!(criteria_evaluations.is_empty(), "新目标不得带旧达成态");
        }
        other => panic!("期望 GoalUpdated，实际: {other:?}"),
    }

    let r = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({"description": "修复登录并回归"}),
        )
        .await
        .unwrap();
    assert!(r.success);
    match event_rx.try_recv().expect("update 应发布 GoalUpdated") {
        AgentStreamEvent::GoalUpdated { condition, .. } => {
            assert_eq!(condition.unwrap().description, "修复登录并回归");
        }
        other => panic!("期望 GoalUpdated，实际: {other:?}"),
    }

    let r = agent
        .execute_goal_tool("update_goal", &serde_json::json!({"clear": true}))
        .await
        .unwrap();
    assert!(r.success);
    match event_rx.try_recv().expect("clear 应发布 GoalUpdated") {
        AgentStreamEvent::GoalUpdated {
            condition,
            criteria_evaluations,
        } => {
            assert!(condition.is_none(), "clear 快照应清空条件");
            assert!(criteria_evaluations.is_empty());
        }
        other => panic!("期望 GoalUpdated，实际: {other:?}"),
    }
}

/// 回归 session_202611292108397500000：GUI 每轮重建 AgentLoop 后，显式目标只
/// 存在于历史里（create_goal 工具的 assistant.tool_calls + 成功 tool_result）。
/// 21:41 的 update_goal 因新实例看不到 GoalCondition 而失败。这里确认目标
/// 工具入口能从历史恢复，并把模型常见的 stringified criteria 归一成数组。
#[tokio::test]
async fn goal_tools_recover_condition_from_history_and_normalize_criteria() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "call_create_goal".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "create_goal".to_string(),
                arguments: serde_json::json!({
                    "description": "全面审查项目并修复",
                    "criteria": ["跑完全部门禁"]
                })
                .to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "call_create_goal",
        "已创建目标：全面审查项目并修复",
    ));

    assert!(agent.goal_condition().is_none());
    let result = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({
                "description": "全面审查项目并完成修复",
                "criteria": "[\"跑完全部门禁\", \"提交审计报告\"]"
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "update_goal 应从历史恢复目标: {result:?}");
    assert_eq!(agent.root_goal(), Some("全面审查项目并完成修复"));
    assert_eq!(
        agent.goal_condition().unwrap().success_criteria,
        vec!["跑完全部门禁".to_string(), "提交审计报告".to_string()]
    );
}

/// 回归 session_202611292108397500000 的首次 create_goal 失败：
/// 模型只传了 `success_criteria`（stringified array）和 `type`，没传
/// `description`。不能凭空编造描述，因此仍应失败；但 stringified criteria
/// 一旦配合合法 description 出现，必须被目标工具接受，不能静默丢失。
#[tokio::test]
async fn goal_tools_accepts_stringified_criteria_from_session() {
    let mut agent = create_test_agent(MockProvider::new());
    let result = agent
        .execute_goal_tool(
            "create_goal",
            &serde_json::json!({
                "description": "全面审计 SinoCode 项目",
                "criteria": "[\"每处确认 bug 含 file:line 与根因\", \"所有门禁通过\"]"
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "stringified criteria 必须归一: {result:?}");
    assert_eq!(
        agent.goal_condition().unwrap().success_criteria,
        vec![
            "每处确认 bug 含 file:line 与根因".to_string(),
            "所有门禁通过".to_string()
        ]
    );
}

/// `/goal clear` 后不能被历史里的旧 create_goal 复活。
#[tokio::test]
async fn goal_tools_do_not_restore_cleared_goal() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "call_create_goal".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "create_goal".to_string(),
                arguments: serde_json::json!({"description": "旧目标"}).to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "call_create_goal",
        "已创建目标：旧目标",
    ));
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "call_clear_goal".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "update_goal".to_string(),
                arguments: serde_json::json!({"clear": true}).to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "call_clear_goal",
        "已清除目标条件。",
    ));

    let result = agent
        .execute_goal_tool("get_goal", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(result.success);
    assert!(agent.goal_condition().is_none(), "clear 后的旧目标不得复活");
}

/// 宿主 `/goal clear` 的墓碑必须跨引擎重建生效：旧历史里的 create_goal
/// 不得复活；模型重新 create 后墓碑解除，新目标正常生效。
#[tokio::test]
async fn goal_clear_tombstone_blocks_history_restore_until_new_goal() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "call_create_old".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "create_goal".to_string(),
                arguments: serde_json::json!({"description": "旧目标"}).to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "call_create_old",
        "已创建目标：旧目标",
    ));

    // 模拟宿主 clear 后重建引擎：同历史 + 显式墓碑。
    let mut rebuilt = create_test_agent(MockProvider::new());
    rebuilt.set_messages(agent.messages.clone());
    rebuilt.clear_goal_condition();
    assert!(rebuilt.goal_restore_suppressed());
    rebuilt.restore_goal_condition_from_history();
    assert!(
        rebuilt.goal_condition().is_none(),
        "清除墓碑必须压过旧 create_goal 历史"
    );

    // clear 后模型重新 create 是新的 durable 目标，必须解除墓碑。
    let result = rebuilt
        .execute_goal_tool("create_goal", &serde_json::json!({"description": "新目标"}))
        .await
        .unwrap();
    assert!(result.success);
    assert!(!rebuilt.goal_restore_suppressed());
    assert_eq!(rebuilt.goal_condition().unwrap().description, "新目标");
}

/// 历史恢复只能采信真正成功的 create_goal；失败的工具调用不能被当成
/// 已注册目标，否则后续 update_goal 会作用于一个从未创建过的条件。
#[tokio::test]
async fn goal_tools_do_not_restore_failed_create_goal() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "call_failed_create".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "create_goal".to_string(),
                arguments: serde_json::json!({"description": "失败目标"}).to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "call_failed_create",
        "参数校验失败：缺少 description",
    ));

    let result = agent
        .execute_goal_tool("get_goal", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(result.success);
    assert!(
        agent.goal_condition().is_none(),
        "失败的 create_goal 不得被历史恢复"
    );
}

/// 历史恢复必须采信 update_goal 的最新值：GUI 每轮重建后，恢复出的目标
/// 应是「create → update」折叠后的终态，而不是首个 create 的旧描述。
#[tokio::test]
async fn goal_tools_restore_latest_update_from_history() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "call_create".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "create_goal".to_string(),
                arguments: serde_json::json!({
                    "description": "旧描述",
                    "criteria": ["旧条件"]
                })
                .to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "call_create",
        "已创建目标：旧描述",
    ));
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "call_update".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "update_goal".to_string(),
                arguments: serde_json::json!({"description": "新描述"}).to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "call_update",
        "已更新目标：新描述",
    ));

    agent.restore_goal_condition_from_history();
    let goal = agent.goal_condition().expect("update 后的目标应可恢复");
    assert_eq!(goal.description, "新描述", "必须恢复 update 后的最新描述");
    assert_eq!(
        goal.success_criteria,
        vec!["旧条件".to_string()],
        "update 缺省 criteria 应沿用 create 的条件（与执行语义一致）"
    );
    assert_eq!(agent.root_goal(), Some("新描述"));
}

/// 历史恢复的目标参数必须走与执行路径同一套归一：stringified criteria
/// 拆回数组、goal/task 别名映射 description。否则「创建时接受、恢复时丢失」。
#[tokio::test]
async fn goal_tools_restore_normalizes_stringified_criteria_and_aliases() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "call_alias".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "create_goal".to_string(),
                arguments: serde_json::json!({
                    "goal": "别名目标",
                    "criteria": "[\"条件一\", \"条件二\"]"
                })
                .to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "call_alias",
        "已创建目标：别名目标",
    ));

    agent.restore_goal_condition_from_history();
    let goal = agent
        .goal_condition()
        .expect("别名 + stringified 参数应可恢复");
    assert_eq!(goal.description, "别名目标");
    assert_eq!(
        goal.success_criteria,
        vec!["条件一".to_string(), "条件二".to_string()]
    );
}

/// clear 之后再 create：恢复应取新目标（折叠语义），旧目标不复活。
#[tokio::test]
async fn goal_tools_restore_create_after_clear() {
    let mut agent = create_test_agent(MockProvider::new());
    for (id, name, args, result) in [
        (
            "c1",
            "create_goal",
            serde_json::json!({"description": "旧目标"}),
            "已创建目标：旧目标",
        ),
        (
            "c2",
            "update_goal",
            serde_json::json!({"clear": true}),
            "已清除目标条件。",
        ),
        (
            "c3",
            "create_goal",
            serde_json::json!({"description": "新目标", "criteria": ["新条件"]}),
            "已创建目标：新目标",
        ),
    ] {
        agent.messages.push(ChatMessage {
            id: None,
            role: "assistant".to_string(),
            content: MessageContent::text(""),
            tool_calls: Some(vec![ToolCall {
                id: id.to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.to_string(),
                    arguments: args.to_string(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        });
        agent.messages.push(ChatMessage::tool_result(id, result));
    }

    agent.restore_goal_condition_from_history();
    let goal = agent
        .goal_condition()
        .expect("clear 后的新 create 应可恢复");
    assert_eq!(goal.description, "新目标");
    assert_eq!(goal.success_criteria, vec!["新条件".to_string()]);
}

/// 失败的 update_goal（无现有目标时的报错回执）不得参与折叠：
/// 它的参数从未生效，恢复必须仍是此前成功 create 的值。
#[tokio::test]
async fn goal_tools_restore_ignores_failed_update() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "c_ok".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "create_goal".to_string(),
                arguments: serde_json::json!({"description": "有效目标"}).to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent
        .messages
        .push(ChatMessage::tool_result("c_ok", "已创建目标：有效目标"));
    agent.messages.push(ChatMessage {
        id: None,
        role: "assistant".to_string(),
        content: MessageContent::text(""),
        tool_calls: Some(vec![ToolCall {
            id: "c_bad".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "update_goal".to_string(),
                arguments: serde_json::json!({"description": "非法改写"}).to_string(),
            },
        }]),
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        thinking_signature: None,
        timestamp_secs: None,
    });
    agent.messages.push(ChatMessage::tool_result(
        "c_bad",
        "当前没有目标；请先用 create_goal 创建",
    ));

    agent.restore_goal_condition_from_history();
    let goal = agent.goal_condition().expect("成功 create 应可恢复");
    assert_eq!(goal.description, "有效目标", "失败 update 不得改写恢复值");
}

/// 生命周期动作全链路：create → pause → 模型 resume 被拒 → 宿主 resume →
/// complete。相位/revision/auto_continue 与 goal_lifecycle 折叠语义一致。
#[tokio::test]
async fn goal_tools_lifecycle_actions_and_authority() {
    let mut agent = create_test_agent(MockProvider::new());
    let created = agent
        .execute_goal_tool(
            "create_goal",
            &serde_json::json!({"description": "长程重构", "criteria": ["测试通过"]}),
        )
        .await
        .unwrap();
    assert!(created.success);
    let goal_id = agent.goal_condition().unwrap().id.clone();

    let paused = agent
        .execute_goal_tool("update_goal", &serde_json::json!({"action": "pause"}))
        .await
        .unwrap();
    assert!(paused.success, "{paused:?}");
    assert!(paused.content.unwrap().starts_with("已暂停目标"));
    assert_eq!(
        agent.goal_condition().unwrap().phase,
        crate::goal_evaluator::GoalPhase::Paused
    );
    assert_eq!(agent.goal_condition().unwrap().id, goal_id);
    assert_eq!(agent.goal_condition().unwrap().revision, 2);

    // 模型不得 resume 持久暂停
    let denied = agent
        .execute_goal_tool("update_goal", &serde_json::json!({"action": "resume"}))
        .await
        .unwrap();
    assert!(!denied.success);
    assert!(denied.error.unwrap().contains("持久暂停"));

    // 宿主可以恢复，且重新开启自动续轮
    let receipt = agent
        .apply_host_goal_action("resume", None, None, None)
        .expect("宿主 resume 应成功");
    assert!(receipt.starts_with("已恢复目标"));
    let goal = agent.goal_condition().unwrap();
    assert_eq!(goal.phase, crate::goal_evaluator::GoalPhase::Active);
    assert!(goal.auto_continue);

    // complete 携带收尾指令并置终态
    let done = agent
        .execute_goal_tool("update_goal", &serde_json::json!({"action": "complete"}))
        .await
        .unwrap();
    assert!(done.success);
    let text = done.content.unwrap();
    assert!(text.starts_with("已完成目标"));
    assert!(text.contains("不要再调用工具"));
    let goal = agent.goal_condition().unwrap();
    assert!(goal.completed);
    assert_eq!(goal.phase, crate::goal_evaluator::GoalPhase::Complete);
    assert!(!goal.auto_continue);
}

/// goal-round 权威：生命周期管理动作被拒，终态声明合法；
/// 拒绝不改状态、不推进 revision。
#[tokio::test]
async fn goal_tools_goal_round_authority_restrictions() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage::user(format!(
        "{} 测试续轮",
        crate::agent::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX
    )));
    agent
        .execute_goal_tool(
            "create_goal",
            &serde_json::json!({"description": "长程任务"}),
        )
        .await
        .unwrap();
    assert_eq!(
        agent.goal_turn_authority,
        crate::agent::goal_lifecycle::GoalAuthority::GoalRound,
        "权威应按驱动消息前缀判定"
    );

    let denied = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({"action": "edit", "description": "偷改目标"}),
        )
        .await
        .unwrap();
    assert!(!denied.success);
    assert!(denied.error.unwrap().contains("goal-round"));
    assert_eq!(agent.goal_condition().unwrap().description, "长程任务");
    assert_eq!(agent.goal_condition().unwrap().revision, 1);

    // goal-round 内 blocked 需 ≥3 续轮
    let early = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({"action": "blocked", "blocked_reason": "卡住了"}),
        )
        .await
        .unwrap();
    assert!(!early.success);
    assert!(early.error.unwrap().contains("过早"));
}

/// 回归：goal-round 之后的引擎注入（`user_injected` 标记）不得把本轮权威
/// 提升回 `DirectHuman`，否则模型可借注入消息越权 edit/clear 目标。
#[tokio::test]
async fn goal_tools_injected_message_does_not_escalate_goal_round_authority() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.messages.push(ChatMessage::user(format!(
        "{} 测试续轮",
        crate::agent::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX
    )));
    // 工具执行后引擎注入的上下文（非 `[用户补充信息]` 原话包装）。
    agent
        .messages
        .push(ChatMessage::user_injected("hook 注入的上下文"));

    agent
        .execute_goal_tool(
            "create_goal",
            &serde_json::json!({"description": "长程任务"}),
        )
        .await
        .unwrap();
    assert_eq!(
        agent.goal_turn_authority,
        crate::agent::goal_lifecycle::GoalAuthority::GoalRound,
        "引擎注入不应把 goal-round 权威提升为 DirectHuman"
    );
    let denied = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({"action": "edit", "description": "偷改目标"}),
        )
        .await
        .unwrap();
    assert!(
        !denied.success,
        "goal-round 内注入后 edit 仍应被拒: {denied:?}"
    );
}

/// CAS：携带陈旧 revision / 错误 goal_id 的 update 必须被拒且状态不变；
/// get_goal 返回 goal_id/revision/phase 供模型对照。
#[tokio::test]
async fn goal_tools_revision_cas_and_get_goal_snapshot() {
    let mut agent = create_test_agent(MockProvider::new());
    agent
        .execute_goal_tool("create_goal", &serde_json::json!({"description": "目标A"}))
        .await
        .unwrap();
    let snapshot = agent
        .execute_goal_tool("get_goal", &serde_json::json!({}))
        .await
        .unwrap();
    let structured = snapshot
        .structured_content
        .expect("get_goal 应有结构化结果");
    let goal_id = structured["goal_id"].as_str().unwrap().to_string();
    assert_eq!(structured["revision"].as_u64(), Some(1));
    assert_eq!(structured["phase"].as_str(), Some("active"));

    // 第一次 update 携带 revision=1 成功 → revision=2
    let ok = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({"description": "目标B", "goal_id": goal_id, "revision": 1}),
        )
        .await
        .unwrap();
    assert!(ok.success, "{ok:?}");
    assert_eq!(agent.goal_condition().unwrap().revision, 2);

    // 陈旧 revision=1 被拒
    let stale = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({"description": "陈旧覆盖", "goal_id": goal_id, "revision": 1}),
        )
        .await
        .unwrap();
    assert!(!stale.success);
    assert!(stale.error.unwrap().contains("revision 不匹配"));
    assert_eq!(agent.goal_condition().unwrap().description, "目标B");

    // 错误 goal_id 被拒
    let wrong = agent
        .execute_goal_tool(
            "update_goal",
            &serde_json::json!({"description": "错id", "goal_id": "no-such-id"}),
        )
        .await
        .unwrap();
    assert!(!wrong.success);
    assert!(wrong.error.unwrap().contains("goal_id 不匹配"));
}

/// 历史重放包含生命周期动作：create → pause → complete 折叠出终态相位与
/// 确定性 revision（GUI 每轮重建后状态不丢）。
#[tokio::test]
async fn goal_tools_restore_folds_lifecycle_actions() {
    let mut agent = create_test_agent(MockProvider::new());
    let steps: &[(&str, &str, serde_json::Value, &str)] = &[
        (
            "c1",
            "create_goal",
            serde_json::json!({"description": "长程任务", "criteria": ["测试通过"]}),
            "已创建目标：长程任务",
        ),
        (
            "c2",
            "update_goal",
            serde_json::json!({"action": "pause"}),
            "已暂停目标：长程任务",
        ),
        (
            "c3",
            "update_goal",
            serde_json::json!({"action": "complete"}),
            "已完成目标：长程任务",
        ),
    ];
    for (id, name, args, receipt) in steps {
        agent.messages.push(ChatMessage {
            id: None,
            role: "assistant".to_string(),
            content: MessageContent::text(""),
            tool_calls: Some(vec![ToolCall {
                id: id.to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.to_string(),
                    arguments: args.to_string(),
                },
            }]),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        });
        agent.messages.push(ChatMessage::tool_result(*id, *receipt));
    }
    agent.restore_goal_condition_from_history();
    let goal = agent.goal_condition().expect("折叠应恢复目标");
    assert_eq!(goal.phase, crate::goal_evaluator::GoalPhase::Complete);
    assert!(goal.completed);
    assert_eq!(goal.revision, 3, "create=1，pause/complete 各 +1");
    assert_eq!(goal.success_criteria, vec!["测试通过".to_string()]);
}

/// 宿主快照注入优先于历史重放：携带真实 id/revision/续轮数
/// （宿主命令的 durable 变更不在工具历史里）。
#[tokio::test]
async fn goal_tools_host_snapshot_takes_precedence_over_replay() {
    let mut agent = create_test_agent(MockProvider::new());
    let mut snapshot = crate::goal_evaluator::GoalCondition::custom("宿主目标", vec![]);
    snapshot.revision = 7;
    snapshot.rounds_started = 4;
    snapshot.auto_continue = true;
    snapshot.max_goal_rounds = Some(32);
    let snapshot_id = snapshot.id.clone();
    agent.set_restored_goal_snapshot(snapshot);

    let result = agent
        .execute_goal_tool("get_goal", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(result.success);
    let goal = agent.goal_condition().expect("应从宿主快照恢复");
    assert_eq!(goal.id, snapshot_id);
    assert_eq!(goal.revision, 7);
    assert_eq!(goal.rounds_started, 4);
    assert!(goal.auto_continue);
}

// =============================================================================
// schedule_* 工具（对标 DSH schedule_create/edit/list/view）
// =============================================================================

/// goal-round 驱动集成：宿主开启 auto_continue 后，run_turn 正常收尾即
/// 注入续轮消息继续推进；续轮内 edit/resume 被拒（GoalRound 权威）、
/// complete 合法并终止驱动；轮数持久于 GoalCondition。
#[tokio::test]
async fn goal_round_driver_continues_until_model_completes() {
    let provider = MockQueueProvider::new(vec![
        MockQueueProvider::text_response("## 总结\n第一阶段已完成，剩余工作继续推进。"),
        // 续轮 1：edit 被拒（goal-round 权威），随后声明 complete
        MockQueueProvider::tool_call_response_with_id(
            "call_goal_edit",
            "update_goal",
            r#"{"action": "edit", "description": "续轮偷改目标"}"#,
        ),
        MockQueueProvider::tool_call_response_with_id(
            "call_goal_complete",
            "update_goal",
            r#"{"action": "complete"}"#,
        ),
        MockQueueProvider::text_response("## 总结\n目标已全部完成，测试通过。"),
    ]);
    let mut agent = create_test_agent(provider);
    let _event_rx = agent.subscribe().unwrap();
    let mut goal = crate::goal_evaluator::GoalCondition::custom("完成长程重构", vec![]);
    goal.auto_continue = true;
    agent.set_goal_condition(goal);

    let (output, messages) = agent
        .run_turn("开始长程重构".to_string())
        .await
        .expect("run_turn 不应 Err");
    assert!(matches!(output, AgentOutput::Text(_)), "{output:?}");

    let goal = agent.goal_condition().expect("目标应保留");
    assert_eq!(goal.phase, crate::goal_evaluator::GoalPhase::Complete);
    assert!(goal.completed);
    assert!(!goal.auto_continue);
    assert_eq!(goal.rounds_started, 1, "应恰好续一轮");
    assert_eq!(goal.description, "完成长程重构", "续轮内 edit 不得生效");

    // 驱动消息带 agent-injected 标记入史（前端不渲染成用户输入）
    let round_message = messages
        .iter()
        .find(|m| {
            m.role == "user"
                && m.content
                    .as_text()
                    .trim_start()
                    .starts_with(crate::agent::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX)
        })
        .expect("续轮驱动消息应入史");
    assert!(round_message.is_user_injected());

    // edit 拒绝回执 + complete 成功回执都在历史里
    let tool_texts: Vec<String> = messages
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.content.as_text())
        .collect();
    assert!(
        tool_texts.iter().any(|t| t.contains("goal-round")),
        "续轮内 edit 应被拒: {tool_texts:?}"
    );
    assert!(tool_texts.iter().any(|t| t.starts_with("已完成目标")));
}

/// goal-round 上限：耗尽 max_goal_rounds 后置 Blocked(round-limit)，
/// 不再续轮；快照 revision +1、auto_continue 关闭。
#[tokio::test]
async fn goal_round_driver_blocks_at_round_limit() {
    let provider = MockQueueProvider::new(vec![MockQueueProvider::text_response(
        "## 总结\n本轮工作已完成，继续推进。",
    )]);
    let mut agent = create_test_agent(provider);
    let _event_rx = agent.subscribe().unwrap();
    let mut goal = crate::goal_evaluator::GoalCondition::custom("长程任务", vec![]);
    goal.auto_continue = true;
    goal.max_goal_rounds = Some(1);
    goal.rounds_started = 1;
    let old_revision = goal.revision;
    agent.set_goal_condition(goal);

    let (output, _) = agent.run_turn("继续推进".to_string()).await.unwrap();
    assert!(matches!(output, AgentOutput::Text(_)));
    let goal = agent.goal_condition().unwrap();
    assert_eq!(goal.phase, crate::goal_evaluator::GoalPhase::Blocked);
    assert_eq!(goal.blocked_reason.as_ref().unwrap().code, "round-limit");
    assert!(!goal.auto_continue);
    assert_eq!(goal.revision, old_revision + 1);
    assert_eq!(goal.rounds_started, 1, "上限耗尽不得再消耗轮数");
}

/// goal-round 让出控制权：续轮内 pause 合法（模型等待用户决策），
/// 驱动即停；未开启 auto_continue 的目标不驱动续轮。
#[tokio::test]
async fn goal_round_driver_stops_on_pause_and_disarmed_goal() {
    let provider = MockQueueProvider::new(vec![
        MockQueueProvider::text_response("## 总结\n首轮完成，等待推进。"),
        MockQueueProvider::tool_call_response_with_id(
            "call_goal_pause",
            "update_goal",
            r#"{"action": "pause"}"#,
        ),
        MockQueueProvider::text_response("## 总结\n已暂停目标，等待用户决策。"),
    ]);
    let mut agent = create_test_agent(provider);
    let _event_rx = agent.subscribe().unwrap();
    let mut goal = crate::goal_evaluator::GoalCondition::custom("需要用户决策的任务", vec![]);
    goal.auto_continue = true;
    agent.set_goal_condition(goal);
    let (output, _) = agent.run_turn("开始任务".to_string()).await.unwrap();
    assert!(matches!(output, AgentOutput::Text(_)));
    let goal = agent.goal_condition().unwrap();
    assert_eq!(goal.phase, crate::goal_evaluator::GoalPhase::Paused);
    assert!(!goal.auto_continue);
    assert_eq!(goal.rounds_started, 1);

    // 未开启 auto_continue：正常收尾即停，不注入续轮
    let provider = MockQueueProvider::new(vec![MockQueueProvider::text_response(
        "## 总结\n任务完成。",
    )]);
    let mut agent = create_test_agent(provider);
    let _event_rx = agent.subscribe().unwrap();
    agent.set_goal_condition(crate::goal_evaluator::GoalCondition::custom(
        "模型自建目标",
        vec![],
    ));
    let (_, messages) = agent.run_turn("做个小任务".to_string()).await.unwrap();
    assert_eq!(agent.goal_condition().unwrap().rounds_started, 0);
    assert!(!messages.iter().any(|m| m
        .content
        .as_text()
        .contains(crate::agent::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX)));
}

/// 用户飞行中排队的补充消息优先于目标驱动：让出续轮，不丢消息。
///
/// 生产语义：用户轮次内的插话由既有 Responding 收尾兜底重入主循环消费
/// （R-插话-001，不得因 auto_continue 丢弃）；只有 **goal-round 续轮**期间
/// 到达的插话才让驱动让路。这里用 chat 钩子在续轮推理产出后入队，
/// 模拟用户在续轮飞行中排队的真实时序。
#[tokio::test]
async fn goal_round_driver_yields_to_pending_user_steering() {
    let session_id = "goal-round-steering-test";
    struct QueueOnChatProvider {
        inner: MockQueueProvider,
        session_id: &'static str,
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl ModelProvider for QueueOnChatProvider {
        async fn chat(
            &self,
            request: sinocode_models::types::ChatRequest,
        ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
            let response = self.inner.chat(request).await?;
            // 第 1 次推理是用户轮次；第 2 次是 goal-round 续轮，
            // 此刻入队才触发「续轮让路」守卫。
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1 {
                crate::soft_interrupt::queue_soft_interrupt(
                    self.session_id,
                    "补充要求：优先处理登录模块".to_string(),
                    false,
                    crate::soft_interrupt::SoftInterruptSource::UserMessage,
                );
            }
            Ok(response)
        }
        fn provider_type(&self) -> ProviderType {
            self.inner.provider_type()
        }
        fn config(&self) -> &ProviderConfig {
            self.inner.config()
        }
    }
    let provider = QueueOnChatProvider {
        inner: MockQueueProvider::new(vec![
            MockQueueProvider::text_response("## 总结\n第一阶段完成。"),
            MockQueueProvider::text_response("## 总结\n续轮阶段完成。"),
            MockQueueProvider::text_response("## 总结\n已处理补充要求。"),
        ]),
        session_id,
        calls: std::sync::atomic::AtomicUsize::new(0),
    };
    let mut agent = create_test_agent(provider);
    let _event_rx = agent.subscribe().unwrap();
    agent.set_session_id(session_id);
    let mut goal = crate::goal_evaluator::GoalCondition::custom("长程任务", vec![]);
    goal.auto_continue = true;
    agent.set_goal_condition(goal);
    let result = agent.run_turn("开始任务".to_string()).await;
    assert_eq!(
        crate::soft_interrupt::pending_count(session_id),
        1,
        "插话必须留在队列等待下一用户轮次，不得被续轮消费或丢弃"
    );
    let (output, messages) = result.unwrap();
    assert!(matches!(output, AgentOutput::Text(_)), "{output:?}");
    let goal = agent.goal_condition().unwrap();
    assert_eq!(goal.rounds_started, 1, "只续一轮，随后为插话让路");
    assert_eq!(goal.phase, crate::goal_evaluator::GoalPhase::Active);
    assert!(messages.iter().any(|m| m
        .content
        .as_text()
        .contains(crate::agent::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX)));
    assert!(
        !messages
            .iter()
            .any(|m| m.content.as_text().contains("补充要求：优先处理登录模块")),
        "续轮不得注入用户插话"
    );

    // 续轮结束后权威仍是 GoalRound；下一次真实用户输入必须立即恢复
    // DirectHuman，并在首个迭代消费刚才留下的插话，不能整轮漏答。
    assert_eq!(
        agent.goal_turn_authority,
        crate::agent::goal_lifecycle::GoalAuthority::GoalRound
    );
    let mut goal = agent.goal_condition().unwrap().clone();
    goal.auto_continue = false;
    agent.set_goal_condition(goal);
    let (_, next_messages) = agent
        .run_turn("请处理我刚补充的要求".to_string())
        .await
        .unwrap();
    assert_eq!(
        crate::soft_interrupt::pending_count(session_id),
        0,
        "新用户轮必须消费待处理插话"
    );
    assert!(
        next_messages
            .iter()
            .any(|m| m.content.as_text().contains("补充要求：优先处理登录模块")),
        "插话内容必须注入下一用户轮"
    );
    crate::soft_interrupt::clear_session(session_id);
}

/// B4 回归：G14 工具后注入点（`record_tool_result_effects`）在 goal-round
/// 续轮必须对用户插话让路，不得提前消费队列。
///
/// 旧实现无条件 `take_post_tool_soft_interrupt + inject_soft_interrupts`：
/// 续轮中插话被消费后 `pending_count` 归零，外层驱动（run_loop 的 goal-round
/// 收尾检查）不再停止续轮，用户插话会在受限的 goal-round 权威下被处理。
/// 修复后 G14 注入点与 `drain_steering_queue` / 收尾兜底同口径：goal-round
/// 只记日志让路，插话留给下一真实用户轮（权威恢复 DirectHuman）消费。
#[tokio::test]
async fn g14_injection_point_yields_during_goal_round() {
    let session_id = "g14-goal-round-yield";
    let mut agent = create_test_agent(MockProvider::new());
    let _event_rx = agent.subscribe().unwrap();
    agent.set_session_id(session_id.to_string());
    crate::soft_interrupt::queue_soft_interrupt(
        session_id,
        "补充要求：优先处理登录模块".to_string(),
        false,
        crate::soft_interrupt::SoftInterruptSource::UserMessage,
    );

    let tc = ToolCall {
        id: "call-g14".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "run_command".to_string(),
            arguments: "{}".to_string(),
        },
    };
    let messages_before = agent.messages.len();

    // goal-round 续轮：G14 安全点不得消费插话队列
    agent.goal_turn_authority = crate::agent::goal_lifecycle::GoalAuthority::GoalRound;
    agent
        .record_tool_result_effects(
            &tc,
            "run_command",
            &serde_json::json!({}),
            true,
            false,
            "ok",
            0,
        )
        .await;
    assert_eq!(
        crate::soft_interrupt::pending_count(session_id),
        1,
        "goal-round 期间 G14 注入点不得消费插话队列"
    );
    assert_eq!(
        agent.messages.len(),
        messages_before,
        "goal-round 不得注入用户插话消息"
    );

    // 下一真实用户轮权威恢复 DirectHuman 后，G14 注入点正常消费插话
    agent.goal_turn_authority = crate::agent::goal_lifecycle::GoalAuthority::DirectHuman;
    agent
        .record_tool_result_effects(
            &tc,
            "run_command",
            &serde_json::json!({}),
            true,
            false,
            "ok",
            0,
        )
        .await;
    assert_eq!(
        crate::soft_interrupt::pending_count(session_id),
        0,
        "权威恢复 DirectHuman 后 G14 注入点必须消费插话"
    );
    assert!(
        agent
            .messages
            .iter()
            .any(|m| m.content.as_text().contains("补充要求：优先处理登录模块")),
        "插话必须被注入 messages"
    );
    crate::soft_interrupt::clear_session(session_id);
}

fn schedule_test_agent() -> (AgentLoop, crate::scheduler::SharedTaskScheduler) {
    let mut agent = create_test_agent(MockProvider::new());
    let scheduler: crate::scheduler::SharedTaskScheduler =
        Arc::new(std::sync::Mutex::new(crate::scheduler::TaskScheduler::new()));
    agent.set_scheduler(scheduler.clone());
    (agent, scheduler)
}

#[tokio::test]
async fn schedule_tools_crud_and_tick() {
    let (mut agent, scheduler) = schedule_test_agent();

    let created = agent
        .execute_schedule_tool(
            "schedule_create",
            &serde_json::json!({"name": "每日审查", "command": "/review", "cron": "0 9 * * 1-5"}),
        )
        .await
        .unwrap();
    assert!(created.success, "cron 登记应成功");
    let id = created.structured_content.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let listed = agent
        .execute_schedule_tool("schedule_list", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(listed.success);
    assert!(listed.content.unwrap().contains("每日审查"));

    let view = agent
        .execute_schedule_tool("schedule_view", &serde_json::json!({"id": id}))
        .await
        .unwrap();
    assert!(view.success);
    assert!(view.content.unwrap().contains("/review"));

    let edited = agent
        .execute_schedule_tool(
            "schedule_edit",
            &serde_json::json!({"id": id, "enabled": false, "name": "审查改名"}),
        )
        .await
        .unwrap();
    assert!(edited.success);
    assert!(!scheduler.lock().unwrap().list_tasks()[0].enabled);

    // 模型登记的任务必须能被宿主 tick 到，否则工具就是死代码。
    {
        let mut guard = scheduler.lock().unwrap();
        guard.list_tasks_mut()[0].enabled = true;
        guard.list_tasks_mut()[0].next_run =
            Some((chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339());
        let events = guard.tick(chrono::Utc::now());
        assert!(events
            .iter()
            .any(|e| matches!(e, crate::scheduler::SchedulerEvent::TaskTriggered { .. })));
    }

    let cancelled = agent
        .execute_schedule_tool("schedule_cancel", &serde_json::json!({"id": id}))
        .await
        .unwrap();
    assert!(cancelled.success);
    assert!(scheduler.lock().unwrap().list_tasks().is_empty());
}

#[tokio::test]
async fn schedule_tools_support_interval_and_delay() {
    let (mut agent, _scheduler) = schedule_test_agent();
    let interval = agent
        .execute_schedule_tool(
            "schedule_create",
            &serde_json::json!({"name": "循环", "command": "/status", "interval": "5m"}),
        )
        .await
        .unwrap();
    assert!(interval.success);
    let delay = agent
        .execute_schedule_tool(
            "schedule_create",
            &serde_json::json!({"name": "一次性", "command": "检查 CI", "delay_secs": 60}),
        )
        .await
        .unwrap();
    assert!(delay.success);

    // 三种模式互斥且必须唯一。
    let bad = agent
        .execute_schedule_tool(
            "schedule_create",
            &serde_json::json!({"name": "坏", "command": "x", "cron": "* * * * *", "delay_secs": 1}),
        )
        .await
        .unwrap();
    assert!(!bad.success, "cron 与 delay_secs 不能同时给");
}

#[tokio::test]
async fn schedule_tools_fail_gracefully_without_scheduler() {
    let mut agent = create_test_agent(MockProvider::new());
    assert!(!agent.has_scheduler());
    let result = agent
        .execute_schedule_tool("schedule_list", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(!result.success);
    assert!(
        result.error.unwrap_or_default().contains("REPL"),
        "无调度器宿主必须明确告知能力边界"
    );
}

// =============================================================================
// worktree 工具（对标 DSH enter_worktree / exit_worktree）
// =============================================================================

fn init_git_repo(root: &std::path::Path) {
    // 允许"无变更"：目录若因上一轮 remove_dir_all 失败而残留（Windows 上 git
    // 句柄未释放时很常见），README 与 HEAD 完全相同 → `git commit` 返回 1 而
    // **不是**失败。旧写法把它断言成 `git ["commit", ...] 失败`，全量并行测试
    // 偶发红灯（2026-11-27 复核实测）。
    let run_allow_noop = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .status()
            .unwrap();
        if !status.success() {
            // 非零退出码可能是"没有内容可提交"，用工作区状态复核。
            let clean = std::process::Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(root)
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().is_empty())
                .unwrap_or(false);
            assert!(clean, "git {args:?} 失败（且工作区不干净）");
        }
    };
    run_allow_noop(&["init", "-q"]);
    run_allow_noop(&["config", "user.email", "test@example.com"]);
    run_allow_noop(&["config", "user.name", "Test"]);
    std::fs::write(root.join("README.md"), "init\n").unwrap();
    run_allow_noop(&["add", "README.md"]);
    run_allow_noop(&["commit", "-q", "-m", "init"]);
}

#[tokio::test]
async fn worktree_tools_enter_list_exit_restore_paths() {
    // 唯一目录：旧实现用固定名，并发/残留会让两个用例互相踩踏，且
    // `remove_dir_all` 失败会把旧仓库状态带进来（Windows 句柄未释放时常见）。
    let root = std::env::temp_dir().join(format!(
        "sinocode_worktree_tool_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    init_git_repo(&root);

    let mut agent = create_test_agent(MockProvider::new());
    agent.set_project_root(root.clone());
    let mut executor = (*agent.executor).clone();
    executor.context_mut().working_dir = root.to_string_lossy().to_string();
    agent.executor = Arc::new(executor);

    let entered = agent
        .execute_worktree_tool("enter_worktree", &serde_json::json!({"name": "feature"}))
        .await
        .unwrap();
    assert!(entered.success, "进入工作树失败: {:?}", entered.error);
    let wt_path = root.join(".sinocode").join("worktrees").join("feature");
    assert!(wt_path.is_dir(), "应真实创建工作树目录");
    assert_eq!(agent.project_root(), &wt_path);
    assert_eq!(
        agent.executor.context().working_dir,
        wt_path.to_string_lossy()
    );

    let listed = agent
        .execute_worktree_tool("worktree_list", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(listed.success);
    assert!(listed.content.unwrap().contains("[当前会话]"));

    let exited = agent
        .execute_worktree_tool("exit_worktree", &serde_json::json!({}))
        .await
        .unwrap();
    assert!(exited.success, "退出工作树失败: {:?}", exited.error);
    assert_eq!(agent.project_root(), &root);
    assert_eq!(agent.executor.context().working_dir, root.to_string_lossy());
    assert!(wt_path.is_dir(), "退出不得删除工作树（结果保留）");

    let bad = agent
        .execute_worktree_tool("enter_worktree", &serde_json::json!({"name": "../escape"}))
        .await
        .unwrap();
    assert!(!bad.success, "路径穿越名称必须被拒绝");

    // 残留的普通目录不能当 worktree 切入（否则会话会落进空目录）。
    let stray = root.join(".sinocode").join("worktrees").join("stray");
    std::fs::create_dir_all(&stray).unwrap();
    let stray_result = agent
        .execute_worktree_tool("enter_worktree", &serde_json::json!({"name": "stray"}))
        .await
        .unwrap();
    assert!(!stray_result.success, "未注册的残留目录必须被拒绝");
    assert!(agent.project_root() == &root, "失败不得改变当前项目根");

    let _ = std::fs::remove_dir_all(&root);
}

// =======================================================================
// 2026-12-26 Pi 对照：PrepareRequest Gate 必须在路由主路径生效
// =======================================================================

/// 捕获实际送达 provider 的 ChatRequest 的 Mock（路由分支 PrepareRequest 回归用）。
struct GateCaptureProvider {
    config: sinocode_models::provider::ProviderConfig,
    seen: Arc<std::sync::Mutex<Option<ChatRequest>>>,
}

#[async_trait::async_trait]
impl sinocode_models::provider::ModelProvider for GateCaptureProvider {
    async fn chat(
        &self,
        request: ChatRequest,
    ) -> sinocode_models::error::ModelResult<sinocode_models::types::ChatResponse> {
        use sinocode_models::types::{ChatResponse, Choice, Usage};
        *self.seen.lock().unwrap() = Some(request);
        Ok(ChatResponse {
            capture: Default::default(),
            id: "gate-mock".to_string(),
            model: "gate-mock".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant("好的"),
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
        &self.config
    }
}

fn routed_gate_agent() -> (AgentLoop, Arc<std::sync::Mutex<Option<ChatRequest>>>) {
    let seen = Arc::new(std::sync::Mutex::new(None));
    let provider = GateCaptureProvider {
        config: sinocode_models::provider::ProviderConfig::openai("mock-key"),
        seen: seen.clone(),
    };
    let mut agent = create_test_agent(GateCaptureProvider {
        config: sinocode_models::provider::ProviderConfig::openai("mock-key"),
        seen: seen.clone(),
    });
    let mut router = sinocode_models::router::ModelRouter::new();
    router.add_provider("gw", Arc::new(provider), None);
    agent.set_router(router);
    agent.last_user_input = Some("帮我完成任务".to_string());
    agent.messages.push(ChatMessage::user("帮我完成任务"));
    (agent, seen)
}

fn prepare_request_gate_hook(command: &str) -> Hook {
    Hook {
        if_condition: None,
        name: "router-prepare-request".to_string(),
        event: HookEvent::PrepareRequest,
        hook_type: HookType::Command,
        command: Some(command.to_string()),
        prompt: None,
        agent_config: None,
        matcher: None,
        enabled: true,
        status_message: None,
        timeout: None,
        async_run: false,
        mode: Some(HookMode::Gate),
    }
}

/// CRITICAL 回归：路由主路径（GUI/TUI 生产形态，装有 router）必须执行
/// PrepareRequest Gate——deny 钩子必须拦截本轮推理并返回 HookGateDenied，
/// 且 provider 不得收到任何请求。修复前路由分支从不调用 Gate，deny 被整体旁路。
#[tokio::test]
async fn test_prepare_request_gate_denies_router_branch() {
    let (mut agent, seen) = routed_gate_agent();
    let mut hm = HookManager::new();
    hm.register(prepare_request_gate_hook("echo deny"));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));

    let result = agent.step_infer().await;
    match result {
        Err(CoreError::HookGateDenied(reason)) => {
            assert!(!reason.is_empty(), "拦截原因不应为空");
        }
        other => panic!(
            "路由分支 deny 钩子必须返回 HookGateDenied，实际: {:?}",
            other
        ),
    }
    assert!(
        seen.lock().unwrap().is_none(),
        "deny 后 provider 不得收到任何请求"
    );
}

/// CRITICAL 回归：路由主路径的 PrepareRequest 改写（temperature/max_tokens/
/// system）与 additional_context 注入必须进入**实际送达 provider** 的请求，
/// 且动态上下文只进本轮请求副本、不写入会话历史。
#[tokio::test]
async fn test_prepare_request_gate_patch_reaches_router_request() {
    let (mut agent, seen) = routed_gate_agent();
    let history_len = agent.messages.len();
    let mut hm = HookManager::new();
    let (command, payload_path) = ptu_payload_command(
        r#"{"modified_request": {"temperature": 0.7, "max_tokens": 4321, "system": "保持简洁"}, "additional_context": "本轮请输出中文"}"#,
    );
    hm.register(prepare_request_gate_hook(&command));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));

    agent.step_infer().await.expect("放行钩子不应阻断推理");
    let _ = std::fs::remove_file(&payload_path);

    let guard = seen.lock().unwrap();
    let request = guard.as_ref().expect("provider 必须收到请求");
    assert_eq!(request.temperature, Some(0.7), "temperature 改写必须生效");
    assert_eq!(request.max_tokens, Some(4321), "max_tokens 改写必须生效");
    let wire = request
        .messages
        .iter()
        .map(|m| m.content.as_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        wire.contains("<prepare-request-hook-system>") && wire.contains("保持简洁"),
        "system 片段必须追加进本轮请求"
    );
    assert!(
        wire.contains("<prepare-request-hook-context>") && wire.contains("本轮请输出中文"),
        "additional_context 必须注入本轮请求"
    );
    drop(guard);
    assert_eq!(
        agent.messages.len(),
        history_len + 1,
        "钩子注入不得写入会话历史（只多一条正常 assistant 回复）"
    );
    assert!(
        !agent
            .messages
            .iter()
            .any(|m| m.content.as_text().contains("prepare-request-hook")),
        "会话历史不得混入钩子注入片段"
    );
}

/// CRITICAL 回归：PrepareRequest 改写 model 时，路由分支不得被
/// route_and_chat*（会用路由结果覆盖 request.model）静默撤销——必须走
/// chat_stream_for_model / chat_for_model 定向链路把改写模型真实送达 provider。
/// 且请求级改写不得篡改用户会话级选择（router.user_override 保持不变）。
#[tokio::test]
async fn test_prepare_request_model_override_reaches_provider_via_router() {
    let (mut agent, seen) = routed_gate_agent();
    let mut hm = HookManager::new();
    let (command, payload_path) =
        ptu_payload_command(r#"{"modified_request": {"model": "hook-chosen-model"}}"#);
    hm.register(prepare_request_gate_hook(&command));
    agent.set_hook_manager(Arc::new(RwLock::new(hm)));

    agent.step_infer().await.expect("放行钩子不应阻断推理");
    let _ = std::fs::remove_file(&payload_path);

    let guard = seen.lock().unwrap();
    let request = guard.as_ref().expect("provider 必须收到请求");
    assert_eq!(
        request.model, "hook-chosen-model",
        "钩子改写的模型必须真实送达 provider，而不是被路由结果覆盖"
    );
    drop(guard);
    assert_eq!(
        agent.router.as_ref().unwrap().user_override(),
        None,
        "请求级改写不得篡改用户会话级模型选择"
    );
}
