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
