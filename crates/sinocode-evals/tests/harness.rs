// =============================================================================
// sinocode-evals - harness 自身契约测试（全部离线、确定性）
// =============================================================================

use serde_json::json;
use sinocode_evals::stress_tasks::stress_suite;
use sinocode_evals::tasks::{create_then_read_case, offline_suite};
use sinocode_evals::{run_case, run_suite, EvalCase, Expectations, ScriptedToolCall, ScriptedTurn};
use std::io::Cursor;

/// 1) 离线任务集全部跑通，且报告含全部 5 项指标
#[tokio::test]
async fn offline_suite_passes_with_full_metrics() {
    let report = run_suite(&offline_suite()).await;

    assert_eq!(report.total, 12, "内置任务集应有 12 个任务");
    assert!(report.all_passed(), "离线任务集应全部通过: {report:#?}");
    assert_eq!(report.success_rate, 1.0);

    for outcome in &report.cases {
        let m = &outcome.metrics;
        // 五项指标都有效：步数/token/工具错误率/耗时（成功率体现在 report 层）
        assert!(m.steps >= 1, "{} 应有推理步数", outcome.case_id);
        assert!(m.total_tokens > 0, "{} 应有 token 统计", outcome.case_id);
        if outcome.case_id == "fs-no-tool-answer" {
            assert_eq!(m.tool_calls, 0, "纯文本用例不应有工具调用");
        } else {
            assert!(m.tool_calls >= 1, "{} 应有工具调用", outcome.case_id);
        }
        assert!(m.elapsed_ms > 0, "{} 应有耗时", outcome.case_id);
        assert!(
            (0.0..=1.0).contains(&m.tool_error_rate),
            "{} 工具错误率越界",
            outcome.case_id
        );
    }
}

/// 2) Transcript JSONL 写出 → 读回 → 指标复算完全一致（重放契约）
#[tokio::test]
async fn transcript_jsonl_replay_recomputes_same_metrics() {
    let outcome = run_case(&create_then_read_case())
        .await
        .expect("case 运行失败");

    let mut buf = Vec::new();
    outcome
        .transcript
        .write_jsonl(&mut buf)
        .expect("写出 JSONL 失败");

    // 每事件一行 JSON
    let line_count = String::from_utf8_lossy(&buf).lines().count();
    assert_eq!(line_count, outcome.transcript.events.len());

    let replayed =
        sinocode_evals::Transcript::from_jsonl(&mut Cursor::new(buf)).expect("读回 JSONL 失败");
    assert_eq!(replayed.events, outcome.transcript.events);
    assert_eq!(replayed.metrics(), outcome.metrics);
}

/// 3) 断言失败时报告明确标注失败项（CI 门禁语义在 examples/run_offline 体现为退出码）
#[tokio::test]
async fn failed_expectation_is_reported_not_panicked() {
    let mut case = create_then_read_case();
    case.id = "negative-wrong-tool-sequence".to_string();
    // 故意制造不可能成立的期望：工具序列与实际不符
    case.expect = Expectations {
        expect_done: true,
        expect_error_contains: None,
        tool_sequence: vec!["nonexistent_tool".to_string()],
        tool_failures: 0,
        files: vec![],
        max_iterations: None,
        min_total_tokens: None,
    };

    let outcome = run_case(&case).await.expect("运行器本身不应报错");
    assert!(!outcome.success, "该 case 应当判定失败");

    let failed_checks: Vec<_> = outcome.checks.iter().filter(|c| !c.passed).collect();
    assert!(
        failed_checks.iter().any(|c| c.name == "tool_sequence"),
        "应包含 tool_sequence 失败项: {failed_checks:#?}"
    );
}

/// 4) 脚本轮次耗尽时给出明确错误事件，而非 panic
#[tokio::test]
async fn script_turns_exhausted_gives_clear_error() {
    // 只预置 1 轮（发起 write_file）；工具结果返回后 Agent 必然请求第 2 轮 → 耗尽
    let case = EvalCase {
        id: "negative-script-exhausted".to_string(),
        description: "脚本轮次不足应报错".to_string(),
        prompt: "创建文件并汇报结果".to_string(),
        fixture_files: vec![],
        turns: vec![ScriptedTurn {
            text: String::new(),
            tool_calls: vec![ScriptedToolCall {
                id: "call-write-only".to_string(),
                name: "write_file".to_string(),
                arguments: json!({
                    "file_path": "${WORKDIR}/only.txt",
                    "content": "x\n"
                }),
            }],
            prompt_tokens: 10,
            completion_tokens: 5,
        }],
        expect: Expectations {
            expect_done: false, // 耗尽时以 Error 终态结束
            expect_error_contains: Some("脚本轮次耗尽".to_string()),
            tool_sequence: vec!["write_file".to_string()],
            tool_failures: 0,
            files: vec![],
            max_iterations: None,
            min_total_tokens: None,
        },
    };

    let outcome = run_case(&case).await.expect("运行器本身不应 panic");
    // 错误完全符合预期 → case 判定通过；关键是错误信息明确且全程无 panic
    assert!(
        outcome.success,
        "期望的错误终态应判通过: {:#?}",
        outcome.checks
    );

    let error_check = outcome
        .checks
        .iter()
        .find(|c| c.name == "expect_error_contains")
        .expect("应有 expect_error_contains 断言项");
    assert!(error_check.passed);
    assert_eq!(outcome.metrics.tool_calls, 1);
}

/// 5) 失败隔离：一个用例的运行器错误不会中止整个任务集
#[tokio::test]
async fn runner_error_is_isolated_to_single_case() {
    let mut broken = create_then_read_case();
    broken.id = "negative-broken-fixture".to_string();
    // 含 NUL 的 fixture 路径必然写盘失败，使 run_case 返回 Err
    broken.fixture_files = vec![("bad\u{0}name.txt".to_string(), "x".to_string())];

    let cases = vec![
        create_then_read_case(),
        broken,
        sinocode_evals::tasks::no_tool_answer_case(),
    ];
    let report = run_suite(&cases).await;

    assert_eq!(report.total, 3, "全部用例都应出现在报告中");
    assert_eq!(report.failed, 1, "只有一个用例失败: {report:#?}");
    assert_eq!(report.passed, 2, "其余用例应照常运行并通过");

    let broken_outcome = report
        .cases
        .iter()
        .find(|c| c.case_id == "negative-broken-fixture")
        .expect("失败用例应在报告中");
    assert!(!broken_outcome.success);
    assert!(
        broken_outcome
            .checks
            .iter()
            .any(|c| c.name == "harness_error"),
        "失败应登记为 harness_error: {:#?}",
        broken_outcome.checks
    );
    assert!(
        broken_outcome.error.is_some(),
        "失败原因应记录在 error 字段"
    );
}

/// 6) 复杂代码任务压测集全部跑通（多文件编排/冲突恢复/门禁/批量编辑/同批去重）
#[tokio::test]
async fn stress_suite_passes() {
    let cases = stress_suite();
    assert_eq!(cases.len(), 14, "压测集应含 14 个复杂用例");

    let report = run_suite(&cases).await;
    assert!(
        report.all_passed(),
        "复杂任务压测集应全部通过:\n{}",
        report.to_markdown()
    );
    assert_eq!(report.success_rate, 1.0);

    for outcome in &report.cases {
        assert!(
            outcome.metrics.steps >= 1,
            "{} 应有推理步数",
            outcome.case_id
        );
        assert!(
            outcome.metrics.total_tokens > 0,
            "{} 应有 token 统计",
            outcome.case_id
        );
    }
}
