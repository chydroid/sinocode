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
