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
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Semaphore;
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
    // P0: 以 case_id 作为轨迹/训练侧车的 session id，便于导出器按 case 关联 reward。
    agent.set_session_id(case.id.clone());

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

    let mut transcript = recorder.finish();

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
    // P0: 运行器错误视为 unscored（None），不是 0 分；0 分表示 verifier 跑过且失败。
    let score = if run_error.is_some() {
        None
    } else {
        Some(if success { 1.0 } else { 0.0 })
    };
    transcript.record_evaluation(score, success);
    let metrics = transcript.metrics();

    Ok(CaseOutcome {
        case_id: case.id.clone(),
        description: case.description.clone(),
        success,
        metrics,
        score,
        checks,
        error: run_error,
        transcript,
    })
}

/// 套件运行配置（对标 TRL `max_concurrent_rollouts` / `agent_timeout` / 连续失败熔断）。
#[derive(Debug, Clone)]
pub struct SuiteConfig {
    pub max_concurrent: usize,
    pub case_timeout: Duration,
    pub max_consecutive_failures: usize,
}

impl Default for SuiteConfig {
    fn default() -> Self {
        let max_concurrent = std::env::var("SINOCODE_EVAL_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|v| *v > 0)
            .unwrap_or(4);
        let case_timeout = std::env::var("SINOCODE_EVAL_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .map(Duration::from_secs)
            .unwrap_or_else(|| Duration::from_secs(300));
        let max_consecutive_failures = std::env::var("SINOCODE_EVAL_MAX_FAILURES")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|v| *v > 0)
            .unwrap_or(max_concurrent * 10);
        Self {
            max_concurrent,
            case_timeout,
            max_consecutive_failures,
        }
    }
}

/// 运行整个任务集并汇总报告（默认有界并发 + 超时 + 熔断）。
pub async fn run_suite(cases: &[EvalCase]) -> EvalReport {
    run_suite_with_config(cases, &SuiteConfig::default()).await
}

/// 可配置并发的套件运行：结果按输入顺序返回，避免改变报告契约。
pub async fn run_suite_with_config(cases: &[EvalCase], config: &SuiteConfig) -> EvalReport {
    if cases.is_empty() {
        return EvalReport::from_outcomes(Vec::new());
    }
    let concurrency = config.max_concurrent.max(1);
    let semaphore = Arc::new(Semaphore::new(concurrency));
    // 每个任务把输入序号随结果带回，select_all 只需保留 future 本体。
    // 用例内部的超时/panic 已由 run_case_isolated_with_timeout 收敛，这里不再额外 spawn，
    // 避免 JoinError 分支丢失序号映射。
    type CaseFuture =
        std::pin::Pin<Box<dyn std::future::Future<Output = (usize, CaseOutcome)> + Send>>;
    let mut handles: Vec<CaseFuture> = Vec::new();
    let mut indexed: Vec<(usize, CaseOutcome)> = Vec::with_capacity(cases.len());
    let mut next = 0usize;
    let mut consecutive_failures = 0usize;
    let mut tripped = false;

    while next < cases.len() || !handles.is_empty() {
        while next < cases.len() && handles.len() < concurrency && !tripped {
            let idx = next;
            next += 1;
            let owned = cases[idx].clone();
            let timeout = config.case_timeout;
            let sem = semaphore.clone();
            handles.push(Box::pin(async move {
                let permit = match sem.acquire().await {
                    Ok(permit) => permit,
                    Err(_) => {
                        return (
                            idx,
                            isolation_failure(&owned, "并发信号量已关闭".to_string()),
                        );
                    }
                };
                let outcome = run_case_isolated_with_timeout(&owned, timeout).await;
                drop(permit);
                (idx, outcome)
            }));
        }
        if handles.is_empty() {
            break;
        }
        let ((idx, outcome), _, remaining) = futures::future::select_all(handles).await;
        handles = remaining;
        if outcome.score.is_none() || !outcome.success {
            consecutive_failures += 1;
            if consecutive_failures >= config.max_consecutive_failures {
                tripped = true;
            }
        } else {
            consecutive_failures = 0;
        }
        indexed.push((idx, outcome));
    }

    if tripped {
        let reason = format!(
            "连续 {} 个用例失败，熔断后未执行",
            config.max_consecutive_failures
        );
        for (idx, case) in cases.iter().enumerate().skip(next) {
            indexed.push((idx, isolation_failure(case, reason.clone())));
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    EvalReport::from_outcomes(indexed.into_iter().map(|(_, o)| o).collect())
}

/// 隔离运行单个用例（默认超时）。
pub async fn run_case_isolated(case: &EvalCase) -> CaseOutcome {
    run_case_isolated_with_timeout(case, SuiteConfig::default().case_timeout).await
}

/// 隔离运行单个用例：超时、错误与 panic 都收敛为该用例的失败结果。
pub async fn run_case_isolated_with_timeout(case: &EvalCase, timeout: Duration) -> CaseOutcome {
    let owned = case.clone();
    let task = tokio::spawn(async move { run_case(&owned).await });
    match tokio::time::timeout(timeout, task).await {
        Ok(Ok(Ok(outcome))) => outcome,
        Ok(Ok(Err(error))) => isolation_failure(case, format!("运行器错误: {error:#}")),
        Ok(Err(join_error)) => {
            let detail = if join_error.is_panic() {
                format!("用例 panic: {}", panic_payload(join_error.into_panic()))
            } else {
                format!("用例任务异常结束: {join_error}")
            };
            isolation_failure(case, detail)
        }
        Err(_) => isolation_failure(case, format!("用例超时（{} 秒）", timeout.as_secs())),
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
        score: None,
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
