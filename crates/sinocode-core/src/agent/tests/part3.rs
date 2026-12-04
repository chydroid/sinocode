// =============================================================================
// SinoCode Core - Agent Loop: 单元测试（三）—— 无进展空转熔断
// =============================================================================

use super::*;

// ===================================================================
// 无进展空转熔断测试（同工具 + 同参数 + 同报错的原样重发）
// ===================================================================

/// 2026-11-04 会话实证的失败形态：`write_file` 的 `content` 在流式传输中丢失后，
/// 模型连续 49 次原样重发同一个 `{"file_path": "..."}`，每次报错逐字相同。
/// 参数错误归类为可恢复，旧机制因此全程不计数。
fn identical_bad_args_call() -> (ToolCall, serde_json::Value) {
    let tc = ToolCall {
        id: "call_write_file_0".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "write_file".to_string(),
            arguments: r#"{"file_path":"D:/develop/sinocode/performance-analysis.md"}"#.to_string(),
        },
    };
    let args = serde_json::from_str(&tc.function.arguments).unwrap();
    (tc, args)
}

const BAD_ARGS_ERR: &str =
    "参数验证失败: 工具 'write_file' 参数校验失败: \"content\" is a required property";

/// 签名判定规则：只有「工具 + 参数 + 报错」三者逐字相同才累加。
#[test]
fn test_identical_failure_streak_signature_rules() {
    let (tc, args) = identical_bad_args_call();
    let tool = tc.function.name.as_str();
    let mut state = AgentLoopState::default();

    assert_eq!(state.record_identical_failure(tool, &args, BAD_ARGS_ERR), 1);
    assert_eq!(state.record_identical_failure(tool, &args, BAD_ARGS_ERR), 2);
    assert_eq!(state.record_identical_failure(tool, &args, BAD_ARGS_ERR), 3);

    // 同参数换了报错 → 情况在变，不是原样重发，重新从 1 数
    assert_eq!(
        state.record_identical_failure(tool, &args, "文件被其它进程占用"),
        1
    );

    // 同报错换了参数 → 同理重置
    let other: serde_json::Value = serde_json::json!({"file_path": "D:/other.md"});
    assert_eq!(
        state.record_identical_failure(tool, &other, "文件被其它进程占用"),
        1
    );

    // 穿插**别的工具**的成功不得清零：这正是 `consecutive_failed_key` 对 49 次
    // 原样重发毫无感知（提示 0 次触发）的原因
    let n = state.record_identical_failure(tool, &other, BAD_ARGS_ERR);
    state.record_identical_failure(tool, &other, BAD_ARGS_ERR);
    state.clear_identical_failure_on_success("read_file", &other);
    assert_eq!(
        state.identical_failure.count, 2,
        "其它工具的成功不应替坏调用清零空转计数"
    );

    // 同工具同参数这一次成功了 → 此前那些失败不再说明无进展
    let _ = n;
    state.clear_identical_failure_on_success(tool, &other);
    assert_eq!(state.identical_failure.count, 0);
    assert!(state.identical_failure.target.is_none());
}

/// 旧会话 JSON 没有 `identical_failure` 字段，恢复时必须能落到默认值。
#[test]
fn test_identical_failure_streak_backwards_compatible_deserialization() {
    let mut state = AgentLoopState::default();
    let (tc, args) = identical_bad_args_call();
    state.record_identical_failure(&tc.function.name, &args, BAD_ARGS_ERR);
    state.record_identical_failure(&tc.function.name, &args, BAD_ARGS_ERR);

    let mut json = serde_json::to_value(&state).unwrap();
    json.as_object_mut()
        .unwrap()
        .remove("identical_failure")
        .expect("新字段应参与序列化");
    let restored: AgentLoopState = serde_json::from_value(json).unwrap();
    assert_eq!(restored.identical_failure.count, 0, "旧会话应回落到默认值");
}

/// 核心回归：同工具+同参数+同报错的原样重发，第 5 次硬停，且**不认穿插的成功**。
///
/// 每轮之间穿插一次 `read_file` 成功，复刻 2026-11-04 那次 49 连发的真实节奏：
/// 旧的两道防线（`consecutive_tool_failures` 只在不可恢复错误上累加、
/// `consecutive_failed_key` 被任一成功归零）在这种节奏下双双失效，因此这里
/// 同时断言「Mistake Limits 计数仍为 0」——它证明硬停是同签名计数**独立**
/// 触发的，而不是借了那个会被成功清零的计数。
#[tokio::test]
async fn test_identical_bad_args_repeats_hit_mistake_limit() {
    let temp = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let ctx = ToolContext {
        working_dir: temp.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, ctx));
    let mut agent = AgentLoop::new(
        AgentLoopConfig::default(),
        Arc::new(MockQueueProvider::new(vec![])),
        executor,
    );
    let session = format!("identical_loop_{}", std::process::id());
    agent.set_session_id(session.clone());
    crate::file_activity::clear_session(&session);

    let (tc, args) = identical_bad_args_call();
    let count_hints = |agent: &AgentLoop| {
        agent
            .messages
            .iter()
            .filter(|m| m.content.as_text().contains("完全相同的参数"))
            .count()
    };

    let read_tc = read_file_call("call_read_ok", "a.txt");
    let read_args: serde_json::Value = serde_json::from_str(&read_tc.function.arguments).unwrap();

    for i in 1..=IDENTICAL_FAILURE_HARD_STOP {
        let failure = ToolExecutionResult::failure("write_file", BAD_ARGS_ERR);
        let outcome = agent.finalize_tool_call(&tc, &args, Ok(failure)).await;

        // 穿插一次**别的方法**的成功：旧机制在此清零，新机制必须保留计数；
        // 且判停是「刚失败」的边沿事件，成功不得再次触发终止提示。
        let read_ok = ToolExecutionResult::success("read_file", "内容".to_string());
        let read_outcome = agent
            .finalize_tool_call(&read_tc, &read_args, Ok(read_ok))
            .await;
        assert_eq!(
            read_outcome,
            FinalizeOutcome::Continue,
            "第 {i} 轮：健康调用不得被判停接管"
        );

        assert_eq!(
            agent.state.identical_failure.count, i,
            "第 {i} 轮的原样重发应累加同签名计数，穿插的成功不得清零"
        );
        assert_eq!(
            agent.state.consecutive_tool_failures, 0,
            "参数错误按分类可恢复，不该借用会被成功归零的 Mistake Limits 计数"
        );

        let stopped = outcome == FinalizeOutcome::LimitReached;
        assert_eq!(
            stopped,
            i >= IDENTICAL_FAILURE_HARD_STOP,
            "第 {i} 次原样重发是否应终止本轮循环"
        );
        assert_eq!(
            agent.tool_failure_limit_reached(),
            i >= IDENTICAL_FAILURE_HARD_STOP,
            "硬停阈值由同签名计数独立决定"
        );
        assert_eq!(
            count_hints(&agent),
            if i >= IDENTICAL_FAILURE_HINT_AT { 1 } else { 0 },
            "提醒在第 {IDENTICAL_FAILURE_HINT_AT} 次注入且只注入一次"
        );
    }

    // 硬停文案要说「原样重发无效」，而不是「检查环境后重试」——后者会把模型
    // 推回同一次调用的第 6 次重试。
    let notice = agent
        .messages
        .iter()
        .filter(|m| m.content.as_text().contains("已自动停止本轮"))
        .count();
    assert_eq!(notice, 1, "达到上限应注入一条与原因匹配的终止提示");

    // 断路器只认真正不可恢复的错误：空转重发停的是本轮，不该把 write_file 拉黑
    assert_eq!(agent.state.circuit_breaker.failure_count(), 0);
    crate::tool_cooldown::force_reset("write_file");
}

// =======================================================================
// 压缩摘要信封跨轮回灌 + 引擎预算/阈值口径回归
// =======================================================================

/// P0 回归：跨轮 `set_messages` 必须把历史里的摘要信封提炼回字段与 builder，
/// 并把信封移出 messages（否则展示层多一条 system、下一轮重复注入）。
///
/// 这是 TUI/GUI 每轮新建引擎恢复历史的唯一通道：`step_build_prompt` 每轮
/// drain 开头 system，只有 builder 里的条目能跨轮存活。
#[tokio::test]
async fn test_set_messages_rehydrates_summary_from_history_envelope() {
    let mut agent = create_test_agent(MockProvider::new());
    let envelope = crate::context::ContextManager::summary_envelope_content(
        "Goal: 跨轮保留压缩摘要\nDone: 已接线",
        false,
    );
    agent.set_messages(vec![
        ChatMessage::system(envelope),
        ChatMessage::user("继续"),
        ChatMessage::assistant("好"),
    ]);

    // 字段回填：从信封正文提炼，而不是整段带有恢复指令的文本
    let summary = agent
        .context()
        .compacted_summary()
        .expect("必须从历史信封回填摘要")
        .to_string();
    assert!(summary.contains("跨轮保留压缩摘要"), "摘要正文: {summary}");
    assert!(
        !summary.contains("以上为已压缩的历史对话精要"),
        "恢复指令不得混进摘要正文: {summary}"
    );

    // builder 重建：摘要条目必须存在（step_build_prompt 每轮 drain 开头 system）
    assert!(
        agent.context().has_summary_envelope(),
        "builder 必须重建摘要条目，否则下一轮 prompt 丢失压缩语义"
    );

    // messages 归一化：信封移出历史，只留真实对话
    assert!(
        !agent.messages().iter().any(|m| m.role == "system"
            && crate::context::ContextManager::is_compaction_summary_envelope(
                &m.content.as_text()
            )),
        "摘要信封必须移出 messages，语义由 builder 承载"
    );
    assert_eq!(agent.messages().len(), 2, "只应保留真实对话");
}

/// P0 回归：重复回灌不得让摘要信封在 messages 里累积成多条。
#[tokio::test]
async fn test_repeated_set_messages_does_not_accumulate_envelopes() {
    let mut agent = create_test_agent(MockProvider::new());
    let envelope =
        crate::context::ContextManager::summary_envelope_content("Goal: 幂等回灌", false);
    for _ in 0..3 {
        agent.set_messages(vec![
            ChatMessage::system(envelope.clone()),
            ChatMessage::user("继续"),
        ]);
    }
    let msgs = agent.messages();
    assert_eq!(msgs.len(), 1, "多轮回灌后 messages 只剩真实对话");
    assert_eq!(msgs[0].role, "user");
    assert_eq!(msgs[0].content.as_text(), "继续");
    // builder 里只能有一条摘要：has_summary_envelope 以「存在」为准，
    // 数量由 context 侧 test_reinject_summary_envelope_is_idempotent 锁定。
    assert!(
        agent.context().has_summary_envelope(),
        "builder 必须仍保留唯一一条摘要条目"
    );
}

// =======================================================================
// 自动压缩在 GUI/TUI/REPL 三端共用路径上的口径回归
// =======================================================================

/// 引擎预算必须跟随用户设置的 `general.context_window`（context_window_override），
/// 否则设置页/配置把窗口调小后，压缩阈值与 4 层管线仍按 provider 大窗口计算。
#[tokio::test]
async fn test_engine_budget_honors_context_window_override() {
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let config = AgentLoopConfig {
        context_window_override: Some(32_000),
        ..Default::default()
    };
    let agent = AgentLoop::new(config, Arc::new(MockProvider::new()), executor);

    assert_eq!(
        agent.context().builder().budget().total_capacity,
        32_000,
        "预算必须按用户设置的窗口建立，而不是 provider 默认窗口"
    );
    // 4 层管线的比例阈值以这个容量为基准
    assert_eq!(
        agent.effective_compaction_threshold().min(32_000),
        agent.effective_compaction_threshold()
    );
}

/// 未设置 override 时回退 provider 窗口（保持既有行为）。
#[tokio::test]
async fn test_engine_budget_falls_back_to_provider_window() {
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let provider = Arc::new(MockProvider::new());
    let expected = provider.context_window();
    let agent = AgentLoop::new(AgentLoopConfig::default(), provider, executor);
    assert_eq!(
        agent.context().builder().budget().total_capacity,
        expected,
        "未配置 override 时必须沿用 provider 窗口"
    );
}

/// 策略表命中时：触发阈值按 threshold_ratio 折算，且 builder 阈值被同步覆盖；
/// 切到未命中策略的模型后回退到配置的全局值（不粘滞）。
#[tokio::test]
async fn test_policy_threshold_applies_and_resets_across_model_switch() {
    use crate::agent::ModelCompactionPolicy;

    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let provider = Arc::new(MockProvider::new());
    let provider_type = provider.provider_type();
    let model = provider.default_model().to_string();

    let config = AgentLoopConfig {
        context_window_override: Some(100_000),
        compaction_threshold: 80_000,
        compaction_model_policies: vec![ModelCompactionPolicy {
            provider: provider_type.as_str().to_string(),
            model: model.clone(),
            threshold_ratio: Some(0.5),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut agent = AgentLoop::new(config, provider, executor);

    // 命中策略：0.5 × 100K = 50K
    assert_eq!(
        agent.effective_compaction_threshold(),
        50_000,
        "策略命中时必须按 threshold_ratio 折算"
    );

    // builder 未被同步写入时仍是构造时的全局值；step_prompt 每轮会写入有效值
    assert_eq!(agent.context().builder().compaction_threshold(), 80_000);

    // 切到未命中策略的模型：必须回到配置里的全局 80K，而不是停在 50K
    agent.set_override_model(Some("another-model-not-in-policy".to_string()));
    assert_eq!(
        agent.effective_compaction_threshold(),
        80_000,
        "模型切换后阈值必须回退到全局值（不可粘滞在策略比例上）"
    );
}

/// 用户设置的窗口大于模型真实窗口时，预算不得突破 provider 窗口——
/// 否则默认 200K 配置遇上 32K 模型会「永不触发压缩」并直接 400。
#[tokio::test]
async fn test_engine_budget_never_exceeds_provider_window() {
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let provider = Arc::new(MockProvider::with_context_window(32_000));

    let config = AgentLoopConfig {
        context_window_override: Some(200_000), // 设置页默认值，远大于模型窗口
        ..Default::default()
    };
    let agent = AgentLoop::new(config, provider, executor);

    assert_eq!(
        agent.context().builder().budget().total_capacity,
        32_000,
        "预算必须被 provider 真实窗口夹住，不能按 200K 配置放大"
    );
}

// ===================================================================
// 纯思考（Think-only）轮次：提醒阶梯、进展重置与硬停
// ===================================================================

#[tokio::test]
async fn think_only_retry_streak_resets_when_model_requests_a_tool() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider);
    agent.state.state = AgentState::Deciding;
    agent.state.think_only_retries = 2;

    let tool_calls = vec![ToolCall {
        id: "call_progress".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "read_file".to_string(),
            arguments: r#"{"file_path":"Cargo.toml"}"#.to_string(),
        },
    }];
    agent
        .messages
        .push(ChatMessage::assistant_with_tools("", tool_calls.clone()));
    agent.last_inference_tool_calls = Some(tool_calls);
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("tool_calls".to_string());

    agent
        .step_decide()
        .await
        .expect("有效工具调用应正常进入执行阶段");

    assert_eq!(agent.state.state, AgentState::Executing);
    assert_eq!(agent.state.think_only_retries, 0);
}

/// run_loop 的纯思考豁免只针对「有 reasoning、无正文、无工具调用」。工具调用轮
/// 也常带 reasoning，不能被误豁免；没有 reasoning 的空响应仍走原有停滞守卫。
#[test]
fn test_is_thinking_only_round_requires_no_content_and_no_tools() {
    assert!(heuristics::is_thinking_only_round(true, 0, Some("  \n")));
    assert!(heuristics::is_thinking_only_round(true, 0, None));
    assert!(
        !heuristics::is_thinking_only_round(true, 1, Some("")),
        "带工具调用的轮次不是纯思考，不能豁免工具循环检测"
    );
    assert!(!heuristics::is_thinking_only_round(
        true,
        0,
        Some("可交付正文")
    ));
    assert!(
        !heuristics::is_thinking_only_round(false, 0, Some("")),
        "没有 reasoning 的空响应仍走原有停滞守卫"
    );
}

/// 用户规则（2026-12-04）：纯思考连续无推进时，前 3 轮静默；第 4..12 轮
/// 静默注入逐级加强的内部提示（不向用户显示黄字）；第 13 轮红字终止。
/// 只要本轮推理有新增内容（非重复），计数立即重置，给多轮审查足够自由。
#[tokio::test]
async fn think_only_reminders_escalate_silently_and_stop_on_thirteenth() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider);
    agent.last_inference_model = Some("test-model".to_string());
    let mut events = agent.subscribe().expect("应可订阅 agent 事件");

    // 每轮都输出相同的推理：属于「大量反复重复」，应触发计数与提醒。
    let reasoning = "需要先核对现有实现，再决定下一步改动范围，然后验证。";
    let mut prompts: Vec<String> = Vec::new();

    for expected_retry in 1..=THINK_ONLY_MAX_RECOVERY_RETRIES {
        agent.state.state = AgentState::Deciding;
        agent.last_inference_tool_calls = Some(Vec::new());
        agent.last_inference_content = Some(String::new());
        agent.last_finish_reason = Some("stop".to_string());
        agent.last_inference_had_thinking = true;
        let mut msg = ChatMessage::assistant("");
        msg.reasoning_content = Some(reasoning.to_string());
        agent.messages.push(msg);

        let before = agent.messages.len();
        agent.step_decide().await.expect("提醒应回到下一轮推理");

        assert_eq!(agent.state.think_only_retries, expected_retry);
        assert_eq!(agent.state.state, AgentState::BuildingPrompt);
        if expected_retry < THINK_ONLY_FIRST_REMINDER {
            assert_eq!(
                agent.messages.len(),
                before,
                "前 3 轮必须完全静默，不注入任何提示"
            );
        } else {
            assert_eq!(agent.messages.len(), before + 1);
            let last = agent.messages.last().expect("应注入内部提示");
            assert_eq!(last.role, "system", "提醒必须是内部 system 消息");
            prompts.push(last.content.as_text());
        }
    }

    // 第 13 轮：红字错误终止，不再注入提醒。
    agent.state.state = AgentState::Deciding;
    agent.last_inference_tool_calls = Some(Vec::new());
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("stop".to_string());
    agent.last_inference_had_thinking = true;
    let mut msg = ChatMessage::assistant("");
    msg.reasoning_content = Some(reasoning.to_string());
    agent.messages.push(msg);

    agent.step_decide().await.expect("恢复耗尽应以明确错误收尾");
    assert_eq!(
        agent.state.think_only_retries, THINK_ONLY_MAX_RECOVERY_RETRIES,
        "第 13 轮不应把计数写成 13"
    );
    assert_eq!(agent.state.state, AgentState::Error);

    // 提醒覆盖第 4..12 轮，共 9 条，且力度逐级提升。
    assert_eq!(
        prompts.len() as u32,
        THINK_ONLY_MAX_RECOVERY_RETRIES - THINK_ONLY_FIRST_REMINDER + 1
    );
    assert!(prompts[0].contains("不要再把方案继续写在思考里"));
    assert!(prompts.iter().any(|p| p.contains("任务没有推进")));
    assert!(prompts.last().unwrap().contains("仍无推进"));

    // 这些提醒绝不向用户显示黄字。
    let warnings: Vec<String> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            AgentStreamEvent::Warning(message) => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        warnings.is_empty(),
        "Think-only 提醒必须静默，不应发出用户可见 Warning: {warnings:?}"
    );
}

/// 有推理进展（本轮内容不是复述）时必须重置连续计数，而不是继续累积到 13 轮。
#[tokio::test]
async fn think_only_progress_resets_consecutive_counter() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider);
    agent.last_inference_model = Some("test-model".to_string());

    let repeated = "检查现有实现并修改文件。".repeat(THINK_ONLY_OVERTHINK_CHARS / 10);
    // 先制造连续 6 轮重复，把计数推到 6（已进入提醒区）。
    for expected_retry in 1..=6 {
        agent.state.state = AgentState::Deciding;
        agent.last_inference_tool_calls = Some(Vec::new());
        agent.last_inference_content = Some(String::new());
        agent.last_finish_reason = Some("stop".to_string());
        agent.last_inference_had_thinking = true;
        let mut msg = ChatMessage::assistant("");
        msg.reasoning_content = Some(repeated.clone());
        agent.messages.push(msg);
        agent.step_decide().await.expect("应继续下一轮");
        assert_eq!(agent.state.think_only_retries, expected_retry);
    }

    // 新一轮推理包含了全新的判断：计数必须重置为新周期的第 1 轮。
    agent.state.state = AgentState::Deciding;
    agent.last_inference_tool_calls = Some(Vec::new());
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("stop".to_string());
    agent.last_inference_had_thinking = true;
    let mut msg = ChatMessage::assistant("");
    msg.reasoning_content =
        Some("决定改为只修改 session_tree.rs 的 entry_tree 投影，然后跑定向测试。".to_string());
    agent.messages.push(msg);

    let before = agent.messages.len();
    agent.step_decide().await.expect("有进展应继续下一轮");
    assert_eq!(
        agent.state.think_only_retries, 1,
        "有推理进展时计数必须重置（本轮作为新周期第 1 轮）"
    );
    assert_eq!(agent.state.state, AgentState::BuildingPrompt);
    assert_eq!(agent.messages.len(), before, "有进展的轮次不应注入任何提醒");
}

/// 回归：`last_inference_had_thinking` 为 true、但思考没有落进消息历史时，
/// `think_only_repeat_streak` 恒为 0。不能把这种轮次当成「有推理进展」反复
/// 重置计数，否则第 4..12 轮提醒与第 13 轮硬停都永远不会发生。
#[tokio::test]
async fn think_only_missing_reasoning_text_still_reaches_hard_stop() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider);
    agent.last_inference_model = Some("test-model".to_string());

    for expected_retry in 1..=THINK_ONLY_MAX_RECOVERY_RETRIES {
        agent.state.state = AgentState::Deciding;
        agent.last_inference_tool_calls = Some(Vec::new());
        agent.last_inference_content = Some(String::new());
        agent.last_finish_reason = Some("stop".to_string());
        agent.last_inference_had_thinking = true;
        // 只有 had_thinking 标记，助手消息不带 reasoning_content。
        agent.messages.push(ChatMessage::assistant(""));

        agent.step_decide().await.expect("应继续下一轮");
        assert_eq!(
            agent.state.think_only_retries, expected_retry,
            "无可比较推理文本也必须累计计数"
        );
    }

    agent.state.state = AgentState::Deciding;
    agent.last_inference_tool_calls = Some(Vec::new());
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("stop".to_string());
    agent.last_inference_had_thinking = true;
    agent.messages.push(ChatMessage::assistant(""));

    agent.step_decide().await.expect("恢复耗尽应以明确错误收尾");
    assert_eq!(agent.state.state, AgentState::Error);
}

/// 回归（2026-12-04 14:48 会话）：模型每轮都换一种说法重复「马上派发子代理」，
/// 却从不真正发起工具调用。文本 8-gram 覆盖率很低（< 0.7），只靠文本重合会
/// 被误判为「有推理进展」而无限重置；行动意图收尾必须仍计入停滞并走到第 13 轮。
#[tokio::test]
async fn think_only_paraphrased_action_intent_still_reaches_hard_stop() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider);
    agent.last_inference_model = Some("test-model".to_string());

    let rounds = [
        "Plan the batch audit: four explore agents, each covering a file group. Ask for file:line evidence and no style nits. Let me dispatch.",
        "I should split the CLI review across four read-only explorers. Require exact code frames and confirmed/likely severity. I'll dispatch.",
        "Next step is sending the tasks in parallel. Prompts must be self-contained and say which audit doc to consult. Let me write the call.",
        "The todo list still shows pending work. Four investigators can take separate modules while I consolidate findings. Let's dispatch.",
        "I need to actually start the review instead of describing it. Four agents, separate directories, output format is mandated. I need to dispatch now.",
        "Before mapping call sites, set up the explore jobs. One per subsystem, read-only, cite every claim. Now let me dispatch.",
        "Break the 470KB tree into four chunks and delegate each one. Emphasize logic bugs over wording. I'm going to dispatch.",
        "Recheck the plan: no dependencies between the four review tasks, all can run together. Each must return evidence. I will dispatch.",
        "Construct four prompts: repl, slash, cli leftovers, and misc. Include the known-issues document. Let me call run_subagents_parallel.",
        "The earlier attempt produced words only. This round has to launch the workers. Specify file lists and confidence labels. First, let me dispatch.",
        "Audit batch two should begin with the CLI directories. Ask each explorer for clean areas too. Next, I'll dispatch.",
        "Draft the per-agent instructions, keep them precise, and avoid duplicate findings. Then let me dispatch.",
        "No more analysis: send the four parallel tasks immediately and collect the reports. I'll dispatch now.",
    ];

    for (idx, reasoning) in rounds.iter().enumerate() {
        agent.state.state = AgentState::Deciding;
        agent.last_inference_tool_calls = Some(Vec::new());
        agent.last_inference_content = Some(String::new());
        agent.last_finish_reason = Some("stop".to_string());
        agent.last_inference_had_thinking = true;
        let mut msg = ChatMessage::assistant("");
        msg.reasoning_content = Some((*reasoning).to_string());
        agent.messages.push(msg);

        agent.step_decide().await.expect("应继续下一轮");
        let expected = (idx as u32 + 1).min(THINK_ONLY_MAX_RECOVERY_RETRIES);
        assert_eq!(
            agent.state.think_only_retries,
            expected,
            "第 {} 轮改写措辞重复行动计划，不得被当作推理进展重置",
            idx + 1
        );
    }

    assert_eq!(
        agent.state.state,
        AgentState::Error,
        "连续 13 轮只重复行动计划、从不调用工具，必须红字终止"
    );
}
