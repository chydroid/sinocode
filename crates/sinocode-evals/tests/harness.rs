// =============================================================================
// sinocode-evals - harness 自身契约测试（全部离线、确定性）
// =============================================================================

use serde_json::json;
use sinocode_evals::stress_tasks::stress_suite;
use sinocode_evals::tasks::{create_then_read_case, offline_suite};
use sinocode_evals::{
    run_case, run_suite, EvalCase, Expectations, FileExpectation, HarnessVariant, ScriptedToolCall,
    ScriptedTurn, TranscriptEventKind,
};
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
        harness: None,
        acceptance: None,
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

/// 6) harness 变体开关对**同一 case** 产生可观测差异（离线 A/B 契约）
///
/// `ScriptedProvider` 按轮次返回脚本、不读 `ChatRequest`，因此提示词与 Skills
/// 元数据在离线评估里不可观测；唯一能改变结果的拦截面是 PreToolUse。这里用
/// 同一条 case 跑两遍——`harness: None` 与开启变体——断言：
/// - 基线：`write_file` 成功、目标文件存在、0 次工具失败；
/// - 变体：目标文件**不存在**、`tool_failures == 1`、工具结果里带拒绝文案。
///
/// 注意：PreToolUse 拒绝**不会**把工具从 `tool_sequence` 里去掉（拒绝在
/// `ToolCallStarted` 之后、执行之前发生），所以断言必须落在失败计数/文件状态上，
/// 不能断言 `tool_sequence` 变短。
#[tokio::test]
async fn harness_variant_flips_same_case_outcome() {
    // 单工具写文件 → 文本收尾。变体拒绝后工具结果已配对，仍能进入下一轮正常结束。
    let base = write_once_case("harness-ab-write-file", "out.txt");

    // 基线：文件应被创建、无失败
    let baseline = run_case(&base).await.expect("基线运行失败");
    assert_eq!(
        baseline.transcript.tool_sequence(),
        vec!["write_file".to_string()],
        "基线应调用一次 write_file"
    );
    assert_eq!(baseline.metrics.tool_failures, 0, "基线不应有工具失败");
    assert!(
        baseline.success,
        "基线应按断言判通过: {:#?}",
        baseline.checks
    );

    // 变体：插件包（echo deny）+ 进程内拒绝名单同时拦截 write_file
    let mut variant_case = base.clone();
    variant_case.id = "harness-ab-write-file-variant".to_string();
    variant_case.harness = Some(HarnessVariant {
        package_dir: Some("plugins/harness".to_string()),
        deny_tools: vec!["write_file".to_string()],
    });
    variant_case.expect = Expectations {
        tool_sequence: vec!["write_file".to_string()],
        // 文件必须不存在（拒绝生效的直接证据）
        files: vec![FileExpectation {
            path: "out.txt".into(),
            exists: Some(false),
            content_contains: None,
            content_equals: None,
            has_bom: None,
        }],
        // 拒绝会配对一次失败结果
        tool_failures: 1,
        ..Expectations::default()
    };

    let variant = run_case(&variant_case).await.expect("变体运行失败");
    assert_eq!(
        variant.metrics.tool_failures, 1,
        "变体应产生 1 次工具失败: {:#?}",
        variant.checks
    );
    // 拒绝文案出现在 ToolResult 事件里
    let denied = variant.transcript.events.iter().any(|e| {
        matches!(
            &e.kind,
            TranscriptEventKind::ToolResult {
                success: false,
                error_message: Some(msg),
                ..
            } if msg.contains("PreToolUse")
        )
    });
    assert!(denied, "工具结果应带 PreToolUse 拒绝文案");
    // 文件断言通过 = 文件确实没被创建
    assert!(
        variant
            .checks
            .iter()
            .any(|c| c.name == "file:out.txt" && c.passed),
        "变体应通过「文件不存在」断言: {:#?}",
        variant.checks
    );
    assert!(
        variant.success,
        "变体按预期断言应判通过: {:#?}",
        variant.checks
    );

    // 同一 case、仅 harness 开关不同 → 结果不同（这就是 A/B 的意义）
    assert_ne!(
        baseline.metrics.tool_failures, variant.metrics.tool_failures,
        "开/关 harness 的工具失败数必须不同"
    );
}

/// 7) 进程内 deny_tools 单独生效（不依赖插件包，也不经 shell）
#[tokio::test]
async fn harness_variant_deny_tools_alone_is_effective() {
    let mut case = write_once_case("harness-deny-tools-only", "only.txt");
    // 只开进程内拒绝，不给插件包
    case.harness = Some(HarnessVariant {
        package_dir: None,
        deny_tools: vec!["write_file".to_string()],
    });
    case.expect = Expectations {
        tool_sequence: vec!["write_file".to_string()],
        files: vec![FileExpectation {
            path: "only.txt".into(),
            exists: Some(false),
            content_contains: None,
            content_equals: None,
            has_bom: None,
        }],
        tool_failures: 1,
        ..Expectations::default()
    };

    let outcome = run_case(&case).await.expect("运行器不应报错");
    assert_eq!(
        outcome.metrics.tool_failures, 1,
        "deny_tools 应拦下一次 write_file: {:#?}",
        outcome.checks
    );
    assert!(
        outcome
            .checks
            .iter()
            .any(|c| c.name == "file:only.txt" && c.passed),
        "write_file 被拒后 only.txt 不应存在: {:#?}",
        outcome.checks
    );
    assert!(outcome.success, "变体按断言应判通过: {:#?}", outcome.checks);
}

/// 构造「写一个文件 → 文本收尾」的最小 case（供 A/B 两遍复用）
fn write_once_case(id: &str, file_name: &str) -> EvalCase {
    EvalCase {
        id: id.to_string(),
        description: "同一 case 开/关 harness 变体的差异".to_string(),
        prompt: format!("创建 {file_name}。"),
        fixture_files: vec![],
        turns: vec![
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-write-1".to_string(),
                    name: "write_file".to_string(),
                    arguments: json!({
                        "file_path": format!("${{WORKDIR}}/{file_name}"),
                        "content": "hello\n"
                    }),
                }],
                prompt_tokens: 100,
                completion_tokens: 20,
            },
            // 收尾正文必须 >30 字节且带完成信号，否则 Goal Gate 规则 5
            // （「回复过短」）会拦下并要求继续工作，脚本就得多备一轮响应。
            ScriptedTurn {
                text: "已完成：目标文件已写入，任务完成。".to_string(),
                tool_calls: vec![],
                prompt_tokens: 120,
                completion_tokens: 20,
            },
        ],
        harness: None,
        acceptance: None,
        expect: Expectations {
            tool_sequence: vec!["write_file".to_string()],
            files: vec![FileExpectation {
                path: file_name.into(),
                exists: Some(true),
                content_contains: None,
                content_equals: Some("hello\n".to_string()),
                has_bom: None,
            }],
            ..Expectations::default()
        },
    }
}

/// 9) P1 验收器：模型改了别的文件、未满足验收却宣布完成 → 收尾被拦，
///    脚本没有第 3 轮 → 终态 Error。这是「被拦」的确定性证据。
#[tokio::test]
async fn acceptance_gate_blocks_completion_until_file_verifier_passes() {
    let outcome = run_case(&acceptance_case("acceptance-blocked", "wrong.txt"))
        .await
        .expect("运行器本身不应 panic");

    assert!(
        outcome.success,
        "被验收拦下后脚本耗尽是预期终态: {:#?}",
        outcome.checks
    );
    assert!(
        outcome
            .checks
            .iter()
            .any(|c| c.name == "expect_error_contains" && c.passed),
        "应命中「脚本轮次耗尽」而非 Done: {:#?}",
        outcome.checks
    );
}

/// 10) 对照组：脚本写入的正是验收要求的文件 → 验收通过，正常 Done。
#[tokio::test]
async fn acceptance_gate_passes_when_verifier_is_satisfied() {
    let outcome = run_case(&acceptance_case("acceptance-passed", "expected.txt"))
        .await
        .expect("运行器本身不应 panic");

    assert!(
        outcome.success,
        "满足验收时应正常收尾: {:#?}",
        outcome.checks
    );
    assert!(
        outcome
            .checks
            .iter()
            .any(|c| c.name == "expect_done" && c.passed),
        "满足验收后应以 Done 结束: {:#?}",
        outcome.checks
    );
}

/// 构造「写一个文件 → 文本收尾」的验收用例：
/// - `written` 是脚本实际写入的文件；
/// - 验收固定要求 `expected.txt` 存在，因此只有对照组能通过。
fn acceptance_case(id: &str, written: &str) -> EvalCase {
    use sinocode_core::goal_evaluator::{AcceptanceFile, AcceptanceSpec};

    EvalCase {
        id: id.to_string(),
        description: "Goal Gate 验收器：未满足验收不得宣布完成".to_string(),
        prompt: "创建验收要求的文件。".to_string(),
        fixture_files: vec![],
        turns: vec![
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-write-1".to_string(),
                    name: "write_file".to_string(),
                    arguments: json!({
                        "file_path": format!("${{WORKDIR}}/{written}"),
                        "content": "hello\n"
                    }),
                }],
                prompt_tokens: 100,
                completion_tokens: 20,
            },
            // 收尾正文必须 >30 字节且带强完成信号，否则规则 5「回复过短」
            // 会先拦，脚本就得多备一轮，无法证明拦截来自验收器。
            ScriptedTurn {
                text: "已完成：目标文件已写入，任务完成。".to_string(),
                tool_calls: vec![],
                prompt_tokens: 120,
                completion_tokens: 20,
            },
        ],
        harness: None,
        acceptance: Some(AcceptanceSpec {
            commands: vec![],
            files: vec![AcceptanceFile {
                path: "expected.txt".to_string(),
                exists: Some(true),
                content_contains: None,
            }],
        }),
        expect: Expectations {
            // 负向用例以脚本耗尽（Error）为预期终态；对照组由默认 expect_done 覆盖。
            expect_done: written == "expected.txt",
            expect_error_contains: (written != "expected.txt").then(|| "脚本轮次耗尽".to_string()),
            tool_sequence: vec!["write_file".to_string()],
            ..Expectations::default()
        },
    }
}

/// 8) 复杂代码任务压测集全部跑通（多文件编排/冲突恢复/门禁/批量编辑/同批去重）
#[tokio::test]
async fn stress_suite_passes() {
    let cases = stress_suite();
    assert_eq!(cases.len(), 15, "压测集应含 15 个复杂用例");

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
