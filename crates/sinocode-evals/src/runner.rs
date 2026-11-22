// =============================================================================
// sinocode-evals - 离线运行器
// =============================================================================
// 在 tempdir 内装配真实 AgentLoop（内置文件工具 + ScriptedProvider），
// 收集 AgentStreamEvent 转录为 Transcript，再对 Expectations 逐条求值。
// =============================================================================

use crate::case::{EvalCase, Expectations, FileExpectation};
use crate::metrics::{CaseOutcome, CheckResult, EvalMetrics, EvalReport};
use crate::scripted_provider::ScriptedProvider;
use crate::transcript::{Transcript, TranscriptRecorder};
use sinocode_core::agent::{AgentLoop, AgentLoopConfig};
use sinocode_models::provider::ModelProvider;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
use sinocode_tools::validation::AdditionalPropertiesPolicy;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, RwLock};
use tempfile::TempDir;
use tokio::task::JoinHandle;

/// 运行单个离线 case（每次运行使用独立临时目录，drop 即清理）
pub async fn run_case(case: &EvalCase) -> anyhow::Result<CaseOutcome> {
    let workdir = TempDir::new()?;
    let workdir_path = workdir.path().to_path_buf();

    // 1) 写入 fixture
    for (rel, content) in &case.fixture_files {
        let full = workdir_path.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(full, content)?;
    }

    // 2) 脚本化 provider（轮次耗尽会返回明确错误而非 panic）
    let provider = Arc::new(ScriptedProvider::new(&workdir_path, case.turns.clone()));
    let provider_dyn: Arc<dyn ModelProvider> = provider.clone();

    // 3) 内置工具执行器：全权模式，不弹审批（离线确定性前提）
    let registry = Arc::new(ToolRegistry::default());
    let tool_context = ToolContext {
        working_dir: workdir_path.to_string_lossy().to_string(),
        skip_approval: true,
        permission_mode: Arc::new(RwLock::new("full".to_string())),
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new_with_policy(
        registry,
        tool_context,
        AdditionalPropertiesPolicy::Lenient,
    ));

    // 4) 真实 AgentLoop（限制迭代数，给脚本轮次留 +2 余量后硬性收敛）
    let config = AgentLoopConfig {
        max_iterations: case.turns.len() + 2,
        auto_approve_low_risk: true,
        permission_mode: "full".to_string(),
        trusted_tools: ["read_file", "write_file", "edit_file", "list_files"]
            .into_iter()
            .map(str::to_string)
            .collect::<HashSet<_>>(),
        ..Default::default()
    };

    let mut agent = AgentLoop::new(config, provider_dyn, executor);
    agent.set_project_root(workdir_path.clone());

    // 5) 订阅事件并运行
    let receiver = agent.subscribe().expect("AgentLoop 事件接收器应可取用");
    let prompt = case.prompt.clone();
    let join: JoinHandle<_> = tokio::spawn(async move { agent.run(prompt).await });

    let mut recorder = TranscriptRecorder::new();
    let mut terminal_seen = false;
    let mut receiver = receiver;
    while let Some(event) = receiver.recv().await {
        let is_terminal = matches!(
            event,
            sinocode_core::agent::AgentStreamEvent::Done { .. }
                | sinocode_core::agent::AgentStreamEvent::Error(_)
        );
        recorder.record(&event);
        if is_terminal {
            terminal_seen = true;
            break;
        }
    }

    // 终态后排空残留事件（终态之后理论上无事件，排空避免 join 阻塞在 channel 上）
    while let Ok(event) = receiver.try_recv() {
        recorder.record(&event);
    }

    let run_error = match join.await {
        Ok(Ok(_)) => None,
        Ok(Err(e)) => Some(format!("Agent 运行返回错误: {e}")),
        Err(e) => Some(format!("Agent 任务 join 失败: {e}")),
    };

    let transcript = recorder.finish();
    let metrics = transcript.metrics();

    // 6) 断言求值
    let mut checks = evaluate_expectations(&case.expect, &transcript, &workdir_path);
    if case.expect.expect_done && !terminal_seen {
        checks.push(CheckResult::failed(
            "expect_done",
            "未收到终态事件（Done/Error），Agent 可能异常中断",
        ));
    }
    if let Some(err) = &run_error {
        // 脚本耗尽等错误会体现为 Error 事件 + join 错误：登记为显式失败项
        checks.push(CheckResult::failed("run_error", err.clone()));
    }

    let success = checks.iter().all(|c| c.passed);

    // TT-001（审查修复）：效率分由 compute_metrics 从转录纯函数复算（以终态
    // Done/Error 门控），保证「写出 JSONL → 读回 → 复算指标一致」的离线重放
    // 契约不被破坏。断言级 success 是比终态更强的正确性口径，但它不可从转录
    // 复算——若在此覆写 efficiency 会让重放结果漂移（原提交的 with_efficiency
    // 方法正因此零调用）。这里在报告检查项中显式呈现两者的差异，不静默混用。
    if success != transcript.ended_done() {
        // 终态 Done 但断言失败（或反之）：效率分维持转录口径，检查项已有失败记录
        tracing::debug!(
            case = %case.id,
            checks_success = success,
            transcript_done = transcript.ended_done(),
            "断言口径与转录终态不一致；效率分按转录口径（可重放）计算"
        );
    }

    Ok(CaseOutcome {
        case_id: case.id.clone(),
        description: case.description.clone(),
        success,
        metrics,
        checks,
        error: run_error,
        transcript,
    })
}

/// 运行整个任务集并汇总报告
///
/// 单个用例的错误或 panic 不会中止整轮评估：每个用例在独立任务中运行，
/// 失败被收敛为该用例的一条 `harness_error` 断言，其余用例照常执行。
pub async fn run_suite(cases: &[EvalCase]) -> EvalReport {
    let mut outcomes = Vec::with_capacity(cases.len());
    for case in cases {
        outcomes.push(run_case_isolated(case).await);
    }
    EvalReport::from_outcomes(outcomes)
}

/// 隔离运行单个用例：把运行器错误与 panic 转成失败结果而非向上传播
pub async fn run_case_isolated(case: &EvalCase) -> CaseOutcome {
    let owned = case.clone();
    match tokio::spawn(async move { run_case(&owned).await }).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => isolation_failure(case, format!("运行器错误: {error:#}")),
        Err(join_error) => {
            let detail = if join_error.is_panic() {
                format!("用例 panic: {}", panic_payload(join_error.into_panic()))
            } else {
                format!("用例任务异常结束: {join_error}")
            };
            isolation_failure(case, detail)
        }
    }
}

fn panic_payload(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知 panic 信息".to_string()
    }
}

fn isolation_failure(case: &EvalCase, message: String) -> CaseOutcome {
    CaseOutcome {
        case_id: case.id.clone(),
        description: case.description.clone(),
        success: false,
        metrics: EvalMetrics::default(),
        checks: vec![CheckResult::failed("harness_error", message.clone())],
        error: Some(message),
        transcript: Transcript { events: Vec::new() },
    }
}

fn evaluate_expectations(
    expect: &Expectations,
    transcript: &crate::transcript::Transcript,
    workdir: &Path,
) -> Vec<CheckResult> {
    let mut checks = Vec::new();
    let metrics = transcript.metrics();

    if expect.expect_done {
        if transcript.ended_done() {
            checks.push(CheckResult::passed("expect_done", "以 Done 正常结束"));
        } else if let Some(msg) = transcript.terminal_error() {
            checks.push(CheckResult::failed(
                "expect_done",
                format!("以 Error 结束: {msg}"),
            ));
        }
    }

    // 终态 Error 的显式期望/意外错误判定
    match (
        expect.expect_error_contains.as_ref(),
        transcript.terminal_error(),
    ) {
        (Some(needle), Some(msg)) => {
            if msg.contains(needle) {
                checks.push(CheckResult::passed(
                    "expect_error_contains",
                    format!("错误包含 {needle:?}"),
                ));
            } else {
                checks.push(CheckResult::failed(
                    "expect_error_contains",
                    format!("错误信息 {msg:?} 未包含 {needle:?}"),
                ));
            }
        }
        (Some(needle), None) => checks.push(CheckResult::failed(
            "expect_error_contains",
            format!("未以 Error 结束（期望错误包含 {needle:?}）"),
        )),
        (None, Some(msg)) => checks.push(CheckResult::failed(
            "unexpected_terminal_error",
            format!("意外以 Error 结束: {msg}"),
        )),
        (None, None) => {}
    }

    let actual_tools = transcript.tool_sequence();
    if expect.tool_sequence == actual_tools {
        checks.push(CheckResult::passed(
            "tool_sequence",
            format!("{actual_tools:?}"),
        ));
    } else {
        checks.push(CheckResult::failed(
            "tool_sequence",
            format!("期望 {:?}，实际 {:?}", expect.tool_sequence, actual_tools),
        ));
    }

    if expect.tool_failures == metrics.tool_failures {
        checks.push(CheckResult::passed(
            "tool_failures",
            format!("{} 次失败", metrics.tool_failures),
        ));
    } else {
        checks.push(CheckResult::failed(
            "tool_failures",
            format!(
                "期望 {} 次失败，实际 {} 次",
                expect.tool_failures, metrics.tool_failures
            ),
        ));
    }

    if let Some(max_iter) = expect.max_iterations {
        if metrics.steps <= max_iter {
            checks.push(CheckResult::passed(
                "max_iterations",
                format!("{} <= {max_iter}", metrics.steps),
            ));
        } else {
            checks.push(CheckResult::failed(
                "max_iterations",
                format!("{} > {max_iter}", metrics.steps),
            ));
        }
    }

    if let Some(min_tokens) = expect.min_total_tokens {
        if metrics.total_tokens >= min_tokens {
            checks.push(CheckResult::passed(
                "min_total_tokens",
                format!("{} >= {min_tokens}", metrics.total_tokens),
            ));
        } else {
            checks.push(CheckResult::failed(
                "min_total_tokens",
                format!("{} < {min_tokens}", metrics.total_tokens),
            ));
        }
    }

    for file in &expect.files {
        checks.push(check_file(file, workdir));
    }

    checks
}

fn check_file(expect: &FileExpectation, workdir: &Path) -> CheckResult {
    let full = workdir.join(&expect.path);
    let name = format!("file:{}", expect.path.display());

    if let Some(want_exists) = expect.exists {
        let actual_exists = full.exists();
        if want_exists != actual_exists {
            return CheckResult::failed(
                name,
                format!("期望存在性 {want_exists}，实际 {actual_exists}"),
            );
        }
    }

    if let Some(want_bom) = expect.has_bom {
        let bytes = match std::fs::read(&full) {
            Ok(b) => b,
            Err(e) => return CheckResult::failed(name, format!("读取失败: {e}")),
        };
        let actual_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
        if want_bom != actual_bom {
            return CheckResult::failed(
                name,
                format!("期望 UTF-8 BOM {want_bom}，实际 {actual_bom}"),
            );
        }
    }

    if expect.content_contains.is_some() || expect.content_equals.is_some() {
        let content = match std::fs::read_to_string(&full) {
            Ok(c) => c,
            Err(e) => {
                return CheckResult::failed(name, format!("读取失败: {e}"));
            }
        };
        if let Some(needle) = &expect.content_contains {
            if !content.contains(needle) {
                return CheckResult::failed(name, format!("内容未包含 {needle:?}"));
            }
        }
        if let Some(exact) = &expect.content_equals {
            if &content != exact {
                return CheckResult::failed(
                    name,
                    format!("内容不等于期望（实际 {} 字符）", content.chars().count()),
                );
            }
        }
    }

    CheckResult::passed(name, "OK")
}
