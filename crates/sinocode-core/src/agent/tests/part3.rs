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
            name: "edit_file".to_string(),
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
        let failure = ToolExecutionResult::failure("edit_file", BAD_ARGS_ERR);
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
    crate::tool_cooldown::force_reset("edit_file");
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

/// 用户规则（2026-12-17）：纯思考前 3 轮静默；第 4..12 轮静默注入逐级加强的
/// 内部提示（不向用户显示黄字）；第 13 轮起改为可见强指令，要求必须落地一个
/// 动作；只有连续复述到 40 轮才红字终止。只要本轮推理有新增内容（非重复），
/// 计数立即重置，给多轮审查足够自由。
#[tokio::test]
async fn think_only_reminders_escalate_silently_then_directive_and_stop_at_fortieth() {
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
        // 不写历史：避免打断 prompt cache（CHANGELOG.md:715 实测约 2.2 万 token 重算）。
        assert_eq!(agent.messages.len(), before, "提醒不得写进对话历史");
        if expected_retry < THINK_ONLY_FIRST_REMINDER {
            assert!(
                agent.pending_think_only_nudge.is_none(),
                "前 3 轮必须完全静默，不注入任何提示"
            );
        } else {
            let nudge = agent
                .pending_think_only_nudge
                .take()
                .expect("应写入待注入提醒");
            prompts.push(nudge);
        }
    }

    // 第 13 轮：改为强指令，继续执行（不终止）。
    agent.state.state = AgentState::Deciding;
    agent.last_inference_tool_calls = Some(Vec::new());
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("stop".to_string());
    agent.last_inference_had_thinking = true;
    let mut msg = ChatMessage::assistant("");
    msg.reasoning_content = Some(reasoning.to_string());
    agent.messages.push(msg);

    agent
        .step_decide()
        .await
        .expect("第 13 轮应注入强指令并继续，而不是终止");
    assert_eq!(
        agent.state.think_only_retries,
        THINK_ONLY_MAX_RECOVERY_RETRIES + 1
    );
    assert_eq!(
        agent.state.state,
        AgentState::BuildingPrompt,
        "第 13 轮只强制行动，不得终止任务"
    );
    let directive = agent
        .pending_think_only_nudge
        .take()
        .expect("第 13 轮必须注入强制落地指令");
    assert!(
        directive.contains("必须落地一个动作"),
        "强指令必须要求落地动作: {directive}"
    );

    // 提醒覆盖第 4..12 轮，共 9 条，且力度逐级提升。
    assert_eq!(
        prompts.len() as u32,
        THINK_ONLY_MAX_RECOVERY_RETRIES - THINK_ONLY_FIRST_REMINDER + 1
    );
    assert!(prompts[0].contains("不要再把方案继续写在思考里"));
    assert!(prompts.iter().any(|p| p.contains("任务没有推进")));
    assert!(prompts.last().unwrap().contains("仍无推进"));

    // 4..12 轮的提醒绝不向用户显示黄字（第 13 轮起只发灰色 System 提示）。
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

    // 连续复述到第 40 轮才终止。
    agent.state.think_only_retries = THINK_ONLY_HARD_STOP_ROUNDS - 1;
    agent.state.state = AgentState::Deciding;
    agent.last_inference_tool_calls = Some(Vec::new());
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("stop".to_string());
    agent.last_inference_had_thinking = true;
    let mut msg = ChatMessage::assistant("");
    msg.reasoning_content = Some(reasoning.to_string());
    agent.messages.push(msg);

    agent.step_decide().await.expect("恢复耗尽应以明确错误收尾");
    assert_eq!(agent.state.state, AgentState::Error);
    assert!(
        agent
            .state
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("反复重复"),
        "终止原因必须说明是反复复述: {:?}",
        agent.state.error_message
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

/// Think-only 提醒走 Tier3 动态后缀：不写历史、不打断稳定前缀缓存。
/// 接线证明：step_decide 写入的瞬态字段被 step_prompt 消费后，提醒只出现在
/// sinocode_dynamic 标记的 system 消息里，且不作为独立 system 消息落进历史。
#[tokio::test]
async fn think_only_nudge_lands_only_in_tier3_dynamic_suffix() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("unused"));
    let nudge = "（系统提示）立即调用工具推进任务";
    agent.pending_think_only_nudge = Some(nudge.to_string());
    agent.messages.push(ChatMessage::user("继续".to_string()));
    agent.step_build_prompt().await.unwrap();

    // 瞬态字段被 take 消费，不残留到下一轮
    assert!(agent.pending_think_only_nudge.is_none());

    let systems: Vec<&ChatMessage> = agent
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .collect();
    assert_eq!(
        systems.len(),
        3,
        "提醒不得作为独立 system 消息写进历史（应恰好 Tier1/2/3 三条）"
    );

    let tier3 = systems
        .iter()
        .find(|m| m.name.as_deref() == Some(sinocode_models::types::DYNAMIC_SYSTEM_NAME))
        .expect("Tier3 必须带 sinocode_dynamic 标记");
    assert!(
        tier3.content.as_text().contains(nudge),
        "提醒必须落在 Tier3 动态后缀"
    );
    for sys in systems
        .iter()
        .filter(|m| m.name.as_deref() != Some(sinocode_models::types::DYNAMIC_SYSTEM_NAME))
    {
        assert!(
            !sys.content.as_text().contains(nudge),
            "提醒不得进入稳定前缀（Tier1/Tier2）"
        );
    }
}

/// 回归：`last_inference_had_thinking` 为 true、但思考没有落进消息历史时，
/// `think_only_repeat_streak` 恒为 0。不能把这种轮次当成「有推理进展」反复
/// 重置计数，否则 4..12 轮提醒与 40 轮止损都永远不会发生。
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

    // 跳到止损前一轮：第 40 轮才终止。
    agent.state.think_only_retries = THINK_ONLY_HARD_STOP_ROUNDS - 1;
    agent.state.state = AgentState::Deciding;
    agent.last_inference_tool_calls = Some(Vec::new());
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("stop".to_string());
    agent.last_inference_had_thinking = true;
    agent.messages.push(ChatMessage::assistant(""));

    agent.step_decide().await.expect("恢复耗尽应以明确错误收尾");
    assert_eq!(agent.state.state, AgentState::Error);
}

/// 用户规则（2026-12-17）：纯思考只要有思考的推进就不算空转。模型每轮都换一种
/// 说法推进同一个计划（8-gram 覆盖率很低），属于**新增推理**，不得计入停滞，
/// 更不该在第 13 轮被打断。
#[tokio::test]
async fn think_only_paraphrased_new_plan_counts_as_progress() {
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
        assert_eq!(
            agent.state.think_only_retries,
            1,
            "第 {} 轮是新推理（只是改写措辞），必须按新周期第 1 轮处理",
            idx + 1
        );
        assert_eq!(agent.state.state, AgentState::BuildingPrompt);
        assert!(
            agent.pending_think_only_nudge.is_none(),
            "有推进的轮次不得注入提醒"
        );
    }
}

// ===================================================================
// Think-only 第 13 轮只止损、不切模型（用户 2026-12-17 规则）
// ===================================================================

/// 构造带备选模型的路由器：当前 m1，自动选择链 m1→m2，兜底 fb。
fn think_only_switch_router() -> sinocode_models::router::ModelRouter {
    use sinocode_models::router::{ModelRouter, RouterConfig};

    let mut config = ProviderConfig::openai("mock-key");
    config.default_model = "m1".to_string();
    config.available_models = ["m1", "m2", "fb"].iter().map(|m| m.to_string()).collect();
    let provider: Arc<dyn ModelProvider> = Arc::new(MockProvider {
        config,
        response: None,
    });

    let mut router = ModelRouter::new();
    router.add_provider("gw", provider, None);
    router.set_router_config(RouterConfig {
        auto_select_models: ["gw/m1", "gw/m2"].iter().map(|m| m.to_string()).collect(),
        auto_fallback_model: "fb".to_string(),
        ..Default::default()
    });
    router
}

/// 驱动一轮 think-only（有 thinking、无正文、无工具），进入 Deciding 待判定。
fn drive_think_only_round(agent: &mut AgentLoop, reasoning: &str) {
    agent.state.state = AgentState::Deciding;
    agent.last_inference_tool_calls = Some(Vec::new());
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("stop".to_string());
    agent.last_inference_had_thinking = true;
    let mut msg = ChatMessage::assistant("");
    msg.reasoning_content = Some(reasoning.to_string());
    agent.messages.push(msg);
}

/// 用户规则（2026-12-17）：13 轮纯思考只注入强指令、继续执行；即使自动选择链
/// 上有备选模型，也不得自动切换模型（切换只留给"原模型无法提供服务"与"连续
/// 64 次无正文迭代"）。连续复述到 40 轮才止损。
#[tokio::test]
async fn think_only_directive_then_stop_at_fortieth_without_switching_model() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider);
    agent.set_router(think_only_switch_router());
    agent.last_inference_model = Some("m1".to_string());
    let mut events = agent.subscribe().expect("应可订阅 agent 事件");

    let reasoning = "核对现有实现但不落地，反复思考下一步该怎么改。";

    for expected_retry in 1..=THINK_ONLY_MAX_RECOVERY_RETRIES {
        drive_think_only_round(&mut agent, reasoning);
        agent.step_decide().await.expect("前 12 轮应继续下一轮");
        assert_eq!(agent.state.think_only_retries, expected_retry);
        agent.pending_think_only_nudge.take();
    }

    // 第 13 轮：强指令继续，不终止、不切模型。
    drive_think_only_round(&mut agent, reasoning);
    agent
        .step_decide()
        .await
        .expect("第 13 轮应注入强指令并继续");
    assert_eq!(agent.state.state, AgentState::BuildingPrompt);
    assert!(
        agent
            .pending_think_only_nudge
            .take()
            .is_some_and(|n| n.contains("必须落地一个动作")),
        "第 13 轮必须注入强制落地指令"
    );
    assert!(
        agent.router().and_then(|r| r.user_override()).is_none(),
        "13 轮纯思考不得写入模型 override（不得自动切换模型）"
    );

    // 连续复述到第 40 轮：止损，仍不切模型。
    agent.state.think_only_retries = THINK_ONLY_HARD_STOP_ROUNDS - 1;
    drive_think_only_round(&mut agent, reasoning);
    agent.step_decide().await.expect("终止应以明确错误收尾");

    assert_eq!(
        agent.state.state,
        AgentState::Error,
        "连续复述到 {} 轮才止损",
        THINK_ONLY_HARD_STOP_ROUNDS
    );
    assert!(
        agent.router().and_then(|r| r.user_override()).is_none(),
        "止损时不得写入模型 override（不得自动切换模型）"
    );
    let err = agent.state.error_message.as_deref().unwrap_or("");
    assert!(
        err.contains("轮未完成响应"),
        "终止原因必须说明连续空转轮数: {err}"
    );

    let warnings: Vec<String> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            AgentStreamEvent::Warning(message) => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        !warnings.iter().any(|w| w.contains("自动切换")),
        "纯思考空转不得触发自动切换模型: {warnings:?}"
    );
}

/// 没有可切换模型（无 router）时，连续复述到 40 轮才终止，并说清终止原因。
#[tokio::test]
async fn think_only_hard_stop_without_alternative_terminates_with_reason() {
    let provider = MockProvider::new_with_text_response("unused");
    let mut agent = create_test_agent(provider); // 不设 router
    agent.last_inference_model = Some("m1".to_string());

    let reasoning = "核对现有实现但不落地，反复思考下一步该怎么改。";
    for _ in 1..=THINK_ONLY_MAX_RECOVERY_RETRIES {
        drive_think_only_round(&mut agent, reasoning);
        agent.step_decide().await.expect("前 12 轮应继续下一轮");
        agent.pending_think_only_nudge.take();
    }

    agent.state.think_only_retries = THINK_ONLY_HARD_STOP_ROUNDS - 1;
    drive_think_only_round(&mut agent, reasoning);
    agent.step_decide().await.expect("终止应以明确错误收尾");

    assert_eq!(agent.state.state, AgentState::Error);
    let err = agent.state.error_message.as_deref().unwrap_or("");
    assert!(
        err.contains("轮未完成响应") && err.contains("建议"),
        "终止时必须说清轮数与可行出路: {err}"
    );
}

/// 回归：流式 idle 超时的**提示体验**（第一次超时必须给中性提示，第二次才终止）。
///
/// 2026-12-08 会话实证（session_202612081919315410001）：上游先卡 72s 才回响应头、
/// 随后 360s 零字节；用户在这 6 分 53 秒里只看到「思考中」，既不知道上游已无响应，
/// 也不知道还要等多久。旧实现在第一次 idle 超时时**完全静默**（只写日志），
/// 于是「自愈」对用户表现为界面卡死。
///
/// 本用例锁两条不变量：
/// 1. 第一次超时必须发 `System`（灰色信息框，非警告色）且文案含超时秒数；
/// 2. 只有第二次超时才发 `Warning` 并标记 `finish_reason=stream_idle_timeout`。
#[tokio::test]
async fn idle_timeout_first_is_soft_notice_second_terminates() {
    let mut agent = create_default_test_agent();
    agent.config.stream_idle_timeout_secs = 1;
    let mut event_rx = agent.subscribe().unwrap();

    // 永不产出的流：模拟上游「连接在、但一个字节都不发」。
    let stream: Box<
        dyn futures::Stream<
                Item = sinocode_models::error::ModelResult<sinocode_models::types::ChatStreamChunk>,
            > + Unpin
            + Send,
    > = Box::new(futures::stream::pending());

    // 与 collect_stream 并发消费事件：收到终止警告即停，避免测试挂死。
    let collector = async {
        let mut seen: Vec<AgentStreamEvent> = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_secs(10), event_rx.recv()).await
        {
            let terminal =
                matches!(&event, AgentStreamEvent::Warning(w) if w.contains("已终止本轮收集"));
            seen.push(event);
            if terminal {
                break;
            }
        }
        seen
    };

    let (result, events) = tokio::join!(agent.collect_stream(stream), collector);
    let (content, tool_calls, _usage, _trigger, finish_reason) =
        result.expect("idle 超时后应正常返回已收集内容，而不是报错");

    assert!(content.is_empty(), "零字节流不应凭空产生正文");
    assert!(tool_calls.is_empty(), "零字节流不应凭空产生工具调用");
    assert_eq!(
        finish_reason.as_deref(),
        Some("stream_idle_timeout"),
        "放弃时必须留下截断哨兵，供上层判定「需续写/清洗残缺调用」"
    );

    let soft_idx = events
        .iter()
        .position(|e| matches!(e, AgentStreamEvent::System(t) if t.contains("1 秒")))
        .expect("第一次 idle 超时必须发中性提示（System），不得完全静默");
    let hard_idx = events
        .iter()
        .position(|e| matches!(e, AgentStreamEvent::Warning(w) if w.contains("已终止本轮收集")))
        .expect("第二次 idle 超时必须终止并给出警告");

    assert!(
        soft_idx < hard_idx,
        "中性提示必须先于终止警告，否则用户仍然只等到一条终态黄字"
    );
    assert!(
        !events
            .iter()
            .take(hard_idx)
            .any(|e| matches!(e, AgentStreamEvent::Warning(_))),
        "自愈阶段不得用警告色打扰用户"
    );
    // 回归：终止那次超时不能再发「正在继续等待」中性提示，否则用户会先看到
    // 「继续等待 N 秒」紧接着「已终止」，语义自相矛盾。中性提示必须只出现一次。
    let soft_count = events
        .iter()
        .filter(|e| matches!(e, AgentStreamEvent::System(t) if t.contains("1 秒")))
        .count();
    assert_eq!(
        soft_count, 1,
        "「继续等待」中性提示只应在第一次（自愈）超时发出，终止那次不得重复发送"
    );
    assert!(
        !events
            .iter()
            .skip(hard_idx)
            .any(|e| matches!(e, AgentStreamEvent::System(t) if t.contains("继续等待"))),
        "终止警告之后不得再出现「继续等待」提示"
    );
}

// ===================================================================
// 行为守卫提示：一次性投递（2026-12-09 复读事故回归）
// ===================================================================

/// 2026-12-09 09:17–09:22 会话：守卫提示被 `messages.push` 永久留在历史里，
/// 模型逐轮读到过期断言「你已连续多次只读…始终没有实际文件改动」，同一句
/// 「系统提醒是陈旧的」复读 25 次。守卫提示必须只出现在**当轮** Tier3 动态
/// 后缀，历史里留下任何独立 system 副本都算回归。
#[tokio::test]
async fn guard_nudge_lands_only_in_tier3_dynamic_suffix() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("unused"));
    let nudge = "（系统守卫提示）你已连续多轮只读，尚未修改任何文件";
    agent.push_guard_nudge(nudge);
    agent.messages.push(ChatMessage::user("继续".to_string()));
    agent.step_build_prompt().await.unwrap();

    assert!(
        agent.pending_guard_nudges.is_empty(),
        "待投递队列必须在组装时被消费，不得残留到下一轮"
    );
    let systems: Vec<&ChatMessage> = agent
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .collect();
    let tier3 = systems
        .iter()
        .find(|m| m.name.as_deref() == Some(sinocode_models::types::DYNAMIC_SYSTEM_NAME))
        .expect("Tier3 必须带 sinocode_dynamic 标记");
    assert!(
        tier3.content.as_text().contains(nudge),
        "守卫提示必须落在 Tier3 动态后缀"
    );
    assert_eq!(
        systems.len(),
        3,
        "守卫提示不得作为独立 system 消息落进历史（应恰好 Tier1/2/3 三条）"
    );
}

/// 守卫阈值是持续区间而不是一次性事件：数字每轮都在变（「已连续 612 秒、
/// 18 轮」→「已连续 1204 秒、30 轮」）。按原文去重会换皮复读，数字归一后
/// 必须判定为同一族，一次 run 内只投递一次。
#[test]
fn guard_nudge_dedupes_same_family_across_changing_numbers() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("unused"));
    agent.push_guard_nudge("（系统守卫提示）已连续约 612 秒、18 轮只读探索");
    agent.push_guard_nudge("（系统守卫提示）已连续约 1204 秒、30 轮只读探索");
    assert_eq!(
        agent.pending_guard_nudges.len(),
        1,
        "同一族守卫提示（仅数字不同）在一次 run 内只投递一次"
    );
    // 文案族不同（低产出 vs 重复工具）仍应各自投递，不能误合并
    agent.push_guard_nudge("（系统守卫提示）你刚以完全相同的参数连续调用 `read_file` 6 次");
    assert_eq!(agent.pending_guard_nudges.len(), 2);
}

/// 成功写操作后，`clear_guard_nudges` 必须同时清掉待投递队列与去重指纹：
/// 断言已过期，且后续新任务里同一族提示仍应能再次触发。
#[test]
fn clear_guard_nudges_resets_pending_and_fingerprints() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("unused"));
    agent.push_guard_nudge("（系统守卫提示）尚未修改任何文件");
    agent.clear_guard_nudges();
    assert!(agent.pending_guard_nudges.is_empty());
    agent.push_guard_nudge("（系统守卫提示）尚未修改任何文件");
    assert_eq!(
        agent.pending_guard_nudges.len(),
        1,
        "清空指纹后同一文案应可重新投递"
    );
}

/// 回归（2026-12-09 21:20 会话）：checkpoint 重建上下文只允许在内容变化后
/// 投递**一次**。旧实现每轮都把它拼进 Tier3，模型面对同一份压缩前摘要
/// 连续 ~70 轮复述 “The checkpoint memory is stale”。
#[tokio::test]
async fn checkpoint_rebuild_context_is_injected_once_per_content() {
    fn tier3_text(agent: &AgentLoop) -> String {
        agent
            .messages
            .iter()
            .find(|m| m.name.as_deref() == Some(sinocode_models::types::DYNAMIC_SYSTEM_NAME))
            .map(|m| m.content.as_text().to_string())
            .unwrap_or_default()
    }

    let tmp = tempfile::tempdir().unwrap();
    let cp = crate::context::CheckpointManager::new(tmp.path());
    cp.save_checkpoint("# Checkpoint Rebuild\n\n旧进度：Bug 2 / Bug 3 尚未修改")
        .unwrap();

    let mut agent = create_test_agent(MockProvider::new_with_text_response("unused"));
    agent.memory_checkpoint = Some(cp);
    agent.messages.push(ChatMessage::user("继续".to_string()));

    // 第一次构建：投递，并带上「历史摘要、以工具实测为准」的口径说明。
    agent.step_build_prompt().await.unwrap();
    let first = tier3_text(&agent);
    assert!(
        first.contains("旧进度：Bug 2 / Bug 3 尚未修改"),
        "内容变化后必须投递一次 checkpoint 供模型恢复上下文"
    );
    assert!(
        first.contains("历史摘要，不是当前状态"),
        "必须说明这不是当前状态，避免模型为核对旧摘要反复执行工具"
    );
    assert!(
        agent.last_injected_checkpoint_fingerprint.is_some(),
        "投递后必须记录指纹，接线才算发生"
    );

    // 第二、三轮：checkpoint 内容未变 → 不得再出现在 Tier3。
    for round in 0..2 {
        agent
            .messages
            .push(ChatMessage::assistant(format!("继续验证 {round}")));
        agent.step_build_prompt().await.unwrap();
        assert!(
            !tier3_text(&agent).contains("旧进度：Bug 2 / Bug 3 尚未修改"),
            "同一份 checkpoint 不得逐轮重复注入（第 {} 次复检）",
            round + 1
        );
    }

    // 新一次压缩写入新内容 → 再投递一次；随后再次静默。
    agent
        .memory_checkpoint
        .as_ref()
        .unwrap()
        .save_checkpoint("# Checkpoint Rebuild\n\n新进度：全部完成")
        .unwrap();
    agent.messages.push(ChatMessage::assistant("x"));
    agent.step_build_prompt().await.unwrap();
    assert!(
        tier3_text(&agent).contains("新进度：全部完成"),
        "新 checkpoint 内容必须重新投递一次"
    );
    agent.messages.push(ChatMessage::assistant("y"));
    agent.step_build_prompt().await.unwrap();
    assert!(
        !tier3_text(&agent).contains("新进度：全部完成"),
        "新内容同样只投递一次"
    );
}

/// 回归（2026-12-09 21:20 会话）：`job_output` 跨迭代轮询去重。
/// 同一后台作业在无新输出时，每次读取只差「已运行=Ns」；旧实现把整段相同
/// 文本逐轮灌进历史（实测 73 次），且不触发任何守卫（job_* 被豁免）。
#[tokio::test]
async fn job_output_identical_polls_are_suppressed() {
    use sinocode_models::types::{FunctionCall, ToolCall};

    let mut agent = create_test_agent(MockProvider::new_with_text_response("unused"));
    let call = |id: &str| ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "job_output".to_string(),
            arguments: "{\"id\":1}".to_string(),
        },
    };
    let args = serde_json::json!({ "id": 1 });
    let render = |elapsed: u64, stdout: &str| {
        format!(
            "作业 #1 pid=24172 状态=running 退出码=None 已运行={elapsed}s\n\
             命令: cargo test\ncwd: D:/develop/sinocode\n\n\
             --- stdout（offset 0，共 {} 字节）---\n{}\n\
             --- stderr（offset 0，共 0 字节）---\n(空)",
            stdout.len(),
            if stdout.is_empty() { "(空)" } else { stdout }
        )
    };

    let first = agent
        .shape_tool_result_content(
            &call("job-poll-1"),
            "job_output",
            &args,
            true,
            None,
            render(15, ""),
        )
        .await;
    assert!(first.contains("已运行=15s"), "首次读取必须原样返回作业输出");

    // 仅秒数变化 → 抑制，且不得要求「立即结束回复」（那会放弃非阻塞后台作业）。
    let second = agent
        .shape_tool_result_content(
            &call("job-poll-2"),
            "job_output",
            &args,
            true,
            None,
            render(25, ""),
        )
        .await;
    assert!(
        second.contains("重复轮询已抑制"),
        "无新输出的重复轮询必须被抑制: {second}"
    );
    assert!(
        !second.contains("已运行=25s"),
        "被抑制时不得把相同内容重新注入: {second}"
    );
    assert!(
        !second.contains("请立即结束本轮回复"),
        "后台命令收尾时没有可等待的阻塞任务，不能诱导模型放弃看护"
    );

    // 有新输出 → 指纹变化，自动放行。
    let grown = agent
        .shape_tool_result_content(
            &call("job-poll-3"),
            "job_output",
            &args,
            true,
            None,
            render(30, "running 12 tests"),
        )
        .await;
    assert!(
        grown.contains("running 12 tests"),
        "有新输出时必须放行新内容: {grown}"
    );

    // 状态翻转（完成）→ 首次读取放行。
    let exited = agent
        .shape_tool_result_content(
            &call("job-poll-4"),
            "job_output",
            &args,
            true,
            None,
            "作业 #1 pid=24172 状态=exited 退出码=Some(0) 已运行=61s\n命令: cargo test\ncwd: D:/develop/sinocode\n\n--- stdout（offset 0，共 8 字节）---\nok\n--- stderr（offset 0，共 0 字节）---\n(空)".to_string(),
        )
        .await;
    assert!(
        exited.contains("状态=exited"),
        "作业完成后首次读取必须返回真实结果"
    );

    // 完成后的再次读取同样抑制，并说明无需重复读取。
    let exited_again = agent
        .shape_tool_result_content(
            &call("job-poll-5"),
            "job_output",
            &args,
            true,
            None,
            "作业 #1 pid=24172 状态=exited 退出码=Some(0) 已运行=61s\n命令: cargo test\ncwd: D:/develop/sinocode\n\n--- stdout（offset 0，共 8 字节）---\nok\n--- stderr（offset 0，共 0 字节）---\n(空)".to_string(),
        )
        .await;
    assert!(
        exited_again.contains("已结束"),
        "完成后的重复读取应提示结果已返回: {exited_again}"
    );
}

// ── 工具图片视觉能力门控（对标 DSH read-image.ts:136-138） ──

fn mock_provider_with_image_support(supported: bool) -> MockProvider {
    let mut provider = MockProvider::new();
    provider.config.supports_images = supported;
    provider
}

/// 模型明确不支持图像输入时，工具图片降级为文本元信息，不注入多模态消息。
#[test]
fn tool_images_degrade_to_text_when_model_lacks_vision() {
    let mut agent = create_test_agent(mock_provider_with_image_support(false));
    agent.push_tool_result_images(
        "read_file",
        &[sinocode_tools::types::ToolImage::new("image/png", "QUJD")],
    );
    let last = agent.messages.last().expect("应推入一条降级说明");
    assert_eq!(last.role, "user");
    let json = serde_json::to_string(last).unwrap();
    assert!(json.contains("不支持图像输入"), "{json}");
    assert!(!json.contains("image_url"), "不得注入图像块: {json}");
    assert!(json.contains("image/png"), "应保留媒体类型元信息: {json}");
    assert!(
        last.is_user_injected(),
        "图片降级说明是引擎注入，必须带 agent-injected 标记（不得渲染成用户气泡）"
    );
}

/// 支持图像的模型保持原行为：注入多模态 user 消息。
#[test]
fn tool_images_attach_multimodal_when_model_supports_vision() {
    let mut agent = create_test_agent(mock_provider_with_image_support(true));
    agent.push_tool_result_images(
        "read_file",
        &[sinocode_tools::types::ToolImage::new("image/png", "QUJD")],
    );
    let last = agent.messages.last().expect("应推入多模态消息");
    let json = serde_json::to_string(last).unwrap();
    assert!(json.contains("返回的图片（共 1 张）"), "{json}");
    assert!(json.contains("image/png"), "{json}");
    assert!(
        last.is_user_injected(),
        "工具图片多模态消息是引擎注入，必须带 agent-injected 标记"
    );
    assert!(
        crate::agent::is_agent_injected_user_message(last),
        "多模态图片消息必须被展示层过滤（含文本前缀兜底）"
    );
}

// ===================================================================
// 占位命令熔断（2026-12-26 17:55 会话：60 次 echo 占位 0 次真实调用）
// ===================================================================

fn placeholder_echo_call(id: &str, text: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "run_command".to_string(),
            arguments: serde_json::json!({
                "command": format!("echo {text}"),
                "intent": "避免空转，下一条直接调用:memory_search 检索项目记忆"
            })
            .to_string(),
        },
    }
}

fn drive_placeholder_round(agent: &mut AgentLoop, call: ToolCall) {
    agent.state.state = AgentState::Deciding;
    agent
        .messages
        .push(ChatMessage::assistant_with_tools("", vec![call.clone()]));
    agent.last_inference_tool_calls = Some(vec![call]);
    agent.last_inference_content = Some(String::new());
    agent.last_finish_reason = Some("tool_calls".to_string());
}

/// 连续两轮整批占位 → 第二轮熔断：拒绝执行、回执点名宣称工具（含延迟池里的
/// memory_search）并附参数说明、手动计一次迭代、回 BuildingPrompt。
#[tokio::test]
async fn placeholder_fuse_trips_on_second_round_with_announced_tool_spec() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("unused"));
    agent
        .executor
        .registry()
        .register_memory_tools()
        .expect("记忆工具应注册为延迟工具");
    let mut events = agent.subscribe().expect("应可订阅 agent 事件");

    // 第 1 轮放行（一次性口误无实害），只累计 streak。
    drive_placeholder_round(&mut agent, placeholder_echo_call("ph-1", "noop"));
    agent.step_decide().await.expect("第一轮占位应放行执行");
    assert_eq!(agent.placeholder_round_streak, 1);
    assert_eq!(agent.state.state, AgentState::Executing);

    // 第 2 轮整批占位 → 熔断。
    drive_placeholder_round(&mut agent, placeholder_echo_call("ph-2", "skip"));
    let iteration_before = agent.state.iteration;
    agent.step_decide().await.expect("熔断应正常回下一轮");
    assert_eq!(agent.placeholder_round_streak, 2);
    assert_eq!(
        agent.state.state,
        AgentState::BuildingPrompt,
        "熔断后必须回 BuildingPrompt，不得执行占位命令"
    );
    assert_eq!(
        agent.state.iteration,
        iteration_before + 1,
        "熔断不经 ToolExecutionComplete，必须手动计迭代，否则 max_iterations 失效"
    );

    let feedback = agent
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("ph-2"))
        .map(|m| m.content.as_text().to_string())
        .expect("熔断必须补配对 tool_result");
    assert!(
        feedback.contains("memory_search"),
        "回执应点名宣称工具: {feedback}"
    );
    assert!(
        feedback.contains("query"),
        "延迟工具必须附参数说明: {feedback}"
    );
    assert!(
        feedback.contains("最终结论"),
        "回执应给出收尾出路: {feedback}"
    );

    // 事件契约：先 Started 再配对的失败 Finished（前端按 Started 建卡片）。
    let mut saw_started = false;
    let mut saw_failed = false;
    while let Ok(ev) = events.try_recv() {
        match ev {
            AgentStreamEvent::ToolCallStarted { call_id, .. } if call_id == "ph-2" => {
                saw_started = true;
            }
            AgentStreamEvent::ToolCallFinished {
                call_id,
                success,
                recoverable,
                ..
            } if call_id == "ph-2" => {
                assert!(!success, "熔断调用必须以失败收尾");
                assert!(recoverable, "熔断是可恢复拦截，不是致命错误");
                saw_failed = true;
            }
            _ => {}
        }
    }
    assert!(saw_started && saw_failed, "Started/Finished 必须配对");
}

/// 真实操作批次必须归零占位计数：偶尔一条 echo 分隔命令不构成熔断前提。
#[tokio::test]
async fn placeholder_streak_resets_on_real_tool_round() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("unused"));
    drive_placeholder_round(&mut agent, placeholder_echo_call("ph-r1", "noop"));
    agent.step_decide().await.expect("第一轮占位应放行");
    assert_eq!(agent.placeholder_round_streak, 1);

    let real = ToolCall {
        id: "real-1".to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "read_file".to_string(),
            arguments: r#"{"file_path":"Cargo.toml"}"#.to_string(),
        },
    };
    drive_placeholder_round(&mut agent, real);
    agent.step_decide().await.expect("真实调用应正常执行");
    assert_eq!(agent.placeholder_round_streak, 0);
    assert_eq!(agent.state.state, AgentState::Executing);
}

/// 全 noop prompt 的子代理批次必须整批拒绝（manager 未初始化也要拦，
/// 不能落到 executor fallback 报「管理器未初始化」误导模型）。
#[tokio::test]
async fn noop_subagent_batch_rejected_even_without_manager() {
    let mut agent = create_test_agent(MockProvider::new());
    let args = serde_json::json!({
        "tasks": [
            {"description": "占位一", "prompt": "noop"},
            {"description": "占位二", "prompt": "placeholder"}
        ]
    });
    let err = agent
        .execute_subagents_parallel_tool("sub-1", &args)
        .await
        .expect_err("整批占位必须拒绝");
    let msg = format!("{err}");
    assert!(msg.contains("占位"), "错误应说明占位不是任务: {msg}");
    assert!(
        !msg.contains("未初始化"),
        "占位拦截必须先于 manager 缺失兜底: {msg}"
    );
}

/// 混批：剔除占位项后剩余真实任务照常派发（不因个别占位整批作废）。
#[tokio::test]
async fn mixed_subagent_batch_strips_noop_and_dispatches_real_tasks() {
    let mut agent = create_test_agent(MockProvider::new());
    let provider: Arc<dyn sinocode_models::provider::ModelProvider> = Arc::new(MockProvider::new());
    let executor = Arc::new(ToolExecutor::new(
        Arc::new(ToolRegistry::default()),
        ToolContext::default(),
    ));
    let manager = Arc::new(SubagentManager::new(provider, executor));
    agent.set_subagent_manager(manager.clone());

    let args = serde_json::json!({
        "tasks": [
            {"description": "占位", "prompt": "noop"},
            {"description": "真实任务", "prompt": "阅读 Cargo.toml 并报告 workspace 成员列表"}
        ]
    });
    let result = agent
        .execute_subagents_parallel_tool("sub-2", &args)
        .await
        .expect("混批剔除占位后应正常派发");
    assert!(result.success, "剩余真实任务应派发成功");
    let text = result.content.unwrap_or_default();
    assert!(
        text.contains("已派出 1 个子代理"),
        "占位项必须被剔除、只派发 1 个真实任务，实际回执: {text}"
    );
}
