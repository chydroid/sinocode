// =============================================================================
// sinocode-evals - 离线运行器
// =============================================================================
// 在 tempdir 内装配真实 AgentLoop（内置文件工具 + ScriptedProvider），
// 收集 AgentStreamEvent 转录为 Transcript，再对 Expectations 逐条求值。
// =============================================================================

use crate::case::{EvalCase, Expectations, FileExpectation, HarnessVariant};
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
    // P1: 宿主声明的确定性验收判据（模型收尾前执行；None = 不启用）。
    agent.set_acceptance_spec(case.acceptance.clone());
    // P0: 以 case_id 作为轨迹/训练侧车的 session id，便于导出器按 case 关联 reward。
    agent.set_session_id(case.id.clone());

    // 4.5) harness 变体装配（None = 保持基线，零行为差异）
    if let Some(variant) = &case.harness {
        apply_harness_variant(&mut agent, variant, &workdir_path).await?;
    }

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
    // E2: 成功 rollout 但训练样本校验失败 = 致命（scored 状态不可信），同样降为 unscored，
    // 并把原因记进 error；transport 失败本来就是 unscored，两者在此分开。
    let capture_fatal = if run_error.is_none() && success {
        capture_fatal_reason(&case.id)
    } else {
        None
    };
    let score = if run_error.is_some() || capture_fatal.is_some() {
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
        advantage: None,
        group_id: None,
        checks,
        error: run_error.or(capture_fatal),
        transcript,
    })
}

/// 给单条 case 装配 harness 变体（P0：离线 A/B 的可观测差异来源）
///
/// 为什么需要它：`ScriptedProvider` 按轮次返回脚本响应、**不读** `ChatRequest`，
/// 因此提示词与 Skills 元数据的改动在离线评估里完全不可观测。能改变评估结果的
/// 只有「工具执行前」的拦截面——即 `HookManager` 的 PreToolUse 判定。本函数把
/// 变体落到三处：
///
/// 1. **插件包**（`package_dir`）：用 `PluginCompatLayer` 显式加载仓库内被跟踪
///    的 `hooks/hooks.json` 与 `skills/`。普通发现只扫 `.sinocode/` / `.claude/`
///    （均在 .gitignore 内），仓库里的 harness 包必须显式加载才有生产调用点。
/// 2. **进程内拒绝**（`deny_tools`）：注册一个 `sdk::Extension`，命中名单的工具在
///    PreToolUse 阶段被确定性拒绝——跨平台、不经 shell，适合做 CI 断言。
/// 3. **Skills 元数据**：把加载到的 Skills 渲染成摘要注入系统提示（与 GUI/CLI
///    装配同一入口 `render_skill_metadata_summary`）。
async fn apply_harness_variant(
    agent: &mut AgentLoop,
    variant: &HarnessVariant,
    workdir: &Path,
) -> anyhow::Result<()> {
    use sinocode_plugins::compat::PluginCompatLayer;
    use sinocode_plugins::hooks::HookManager;
    use sinocode_plugins::render_skill_metadata_summary;

    let mut manager = HookManager::new();
    manager.set_project_root(workdir.to_path_buf());

    // 1) + 3) 仓库内被跟踪的插件包
    if let Some(package_dir) = &variant.package_dir {
        let dir = resolve_package_dir(package_dir);
        if !dir.is_dir() {
            anyhow::bail!("harness 插件包目录不存在: {}", dir.display());
        }
        let layer = PluginCompatLayer::new(dir.clone());
        for hook in layer.load_hooks(&dir).await? {
            manager.register(hook);
        }
        let skills = layer.load_skills(&dir).await;
        if !skills.is_empty() {
            agent.set_skills_metadata(render_skill_metadata_summary(&skills));
        }
    }

    // 2) 进程内确定性拒绝（与插件包可叠加）
    if !variant.deny_tools.is_empty() {
        manager.register_extension(Arc::new(DenyToolsExtension {
            id: "harness_deny".to_string(),
            tools: variant.deny_tools.clone(),
        }));
    }

    agent.set_hook_manager(Arc::new(tokio::sync::RwLock::new(manager)));
    Ok(())
}

/// 解析 `HarnessVariant.package_dir`：相对路径按**仓库根**解析（不是进程 CWD），
/// 这样从任意目录跑 `cargo test` 都能命中被跟踪的 `plugins/harness`。
fn resolve_package_dir(package_dir: &str) -> std::path::PathBuf {
    let p = Path::new(package_dir);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p)
}

/// PreToolUse 拒绝扩展：命中名单的工具一律 Deny（确定性、无 shell、跨平台）
struct DenyToolsExtension {
    id: String,
    tools: Vec<String>,
}

#[async_trait::async_trait]
impl sinocode_plugins::sdk::Extension for DenyToolsExtension {
    fn id(&self) -> &str {
        &self.id
    }

    async fn pre_tool_use(
        &self,
        tool_name: &str,
        _args: &serde_json::Value,
        _session_id: Option<&str>,
    ) -> sinocode_plugins::sdk::ExtensionHookOutcome {
        use sinocode_plugins::sdk::ExtensionHookOutcome;
        if self.tools.iter().any(|t| t == tool_name) {
            ExtensionHookOutcome::Deny {
                reason: format!("harness 变体禁止调用工具 '{tool_name}'"),
            }
        } else {
            ExtensionHookOutcome::Silent
        }
    }
}

/// 成功 rollout 之后的训练样本体检（E2「capture 校验失败视为致命」）。
///
/// 只采集开关打开时才检查：没开 `SINOCODE_TRACE_FULL` 就没有侧车，什么都不用判。
/// 判据是「已经写下的样本能不能通过 `validate_training_turn`」——写不进去的样本
/// 说明 token/logprob 通道对不上，这条 rollout 的分数也就不能当监督信号。
fn capture_fatal_reason(case_id: &str) -> Option<String> {
    if std::env::var("SINOCODE_TRACE_FULL").as_deref() != Ok("1") {
        return None;
    }
    match sinocode_core::trace::read_session(case_id) {
        Ok(turns) => turns.iter().enumerate().find_map(|(idx, turn)| {
            sinocode_core::harness_intel::validate_training_turn(turn)
                .err()
                .map(|e| {
                    format!(
                        "第 {} 轮训练样本非法（该 rollout 降为未评分）: {e}",
                        idx + 1
                    )
                })
        }),
        Err(e) => Some(format!("训练轨迹读取失败（该 rollout 降为未评分）: {e}")),
    }
}

/// 套件运行配置（对标 TRL `max_concurrent_rollouts` / `agent_timeout` / 连续失败熔断）。
#[derive(Debug, Clone)]
pub struct SuiteConfig {
    pub max_concurrent: usize,
    pub case_timeout: Duration,
    pub max_consecutive_failures: usize,
    /// 同一个 case 跑几次（TRL 的 `num_generations`）。>1 时才计算组内优势。
    pub n_generations: usize,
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
        let n_generations = std::env::var("SINOCODE_EVAL_N_GENERATIONS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|v| *v > 0)
            .unwrap_or(1);
        Self {
            max_concurrent,
            case_timeout,
            max_consecutive_failures,
            n_generations,
        }
    }
}

/// 一次调度的执行单元：某个 case 的第 n 次 rollout。
#[derive(Debug, Clone)]
struct Job {
    case_idx: usize,
    case: EvalCase,
}

/// 运行整个任务集并汇总报告（默认有界并发 + 超时 + 熔断）。
pub async fn run_suite(cases: &[EvalCase]) -> EvalReport {
    run_suite_with_config(cases, &SuiteConfig::default()).await
}

/// 可配置并发的套件运行：结果按输入顺序返回，避免改变报告契约。
///
/// `n_generations > 1` 时，每个 case 会以 `<id>#g<i>` 为 session id 跑 n 次
/// （session id 直接决定侧车 trace 文件名，必须唯一，否则多次 rollout 会写同一个文件），
/// 收集完后按原始 case id 归组算 GRPO 优势，写进 `CaseOutcome.advantage` / `group_id`。
pub async fn run_suite_with_config(cases: &[EvalCase], config: &SuiteConfig) -> EvalReport {
    if cases.is_empty() {
        return EvalReport::from_outcomes(Vec::new());
    }
    let n_generations = config.n_generations.max(1);
    // E4: 准入检查在花 rollout 预算之前做。默认关闭（避免老任务集因为一条
    // 新规则突然全被拒），`SINOCODE_EVAL_ADMISSION=1` 打开。
    let rejected = admission_rejections(cases);
    if rejected.len() == cases.len() {
        // 全被拒：不必起调度器
        return EvalReport::from_outcomes(
            cases
                .iter()
                .enumerate()
                .map(|(idx, case)| isolation_failure(case, admission_reason(&rejected, idx)))
                .collect(),
        );
    }
    // E4: 跑之前先算出规模——组采样会把 token 需求乘上世代数，先让它可见，
    // 免得 `SINOCODE_EVAL_N_GENERATIONS=8` 一开才发现账单翻了八倍。
    let estimate = crate::admission::estimate_cost(
        cases
            .iter()
            .enumerate()
            .filter(|(idx, _)| !rejected.contains_key(idx))
            .map(|(_, case)| case),
        n_generations,
    );
    tracing::info!(
        cases = cases.len() - rejected.len(),
        rejected = rejected.len(),
        generations = n_generations,
        runs = estimate.runs,
        prompt_tokens = estimate.prompt_tokens,
        completion_tokens = estimate.completion_tokens,
        total_tokens = estimate.total_tokens(),
        "评测规模预估"
    );
    let jobs = build_jobs(cases, n_generations, &rejected);

    let concurrency = config.max_concurrent.max(1);
    let semaphore = Arc::new(Semaphore::new(concurrency));
    // 每个任务把任务序号随结果带回，select_all 只需保留 future 本体。
    // 用例内部的超时/panic 已由 run_case_isolated_with_timeout 收敛，这里不再额外 spawn，
    // 避免 JoinError 分支丢失序号映射。
    type CaseFuture =
        std::pin::Pin<Box<dyn std::future::Future<Output = (usize, CaseOutcome)> + Send>>;
    let mut handles: Vec<CaseFuture> = Vec::new();
    let mut indexed: Vec<(usize, CaseOutcome)> = Vec::with_capacity(jobs.len());
    let mut next = 0usize;
    let mut consecutive_failures = 0usize;
    let mut tripped = false;

    while next < jobs.len() || !handles.is_empty() {
        while next < jobs.len() && handles.len() < concurrency && !tripped {
            let idx = next;
            next += 1;
            let owned = jobs[idx].case.clone();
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
        for (offset, job) in jobs[next..].iter().enumerate() {
            indexed.push((next + offset, isolation_failure(&job.case, reason.clone())));
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);

    // 按「原始 case 序 + 组内世代序」还原：稳定排序保证同一 case 的多次 rollout
    // 保持输入顺序，`apply_group_advantages` 依赖这个顺序对号入座。
    let mut ordered: Vec<(usize, CaseOutcome)> = indexed
        .into_iter()
        .map(|(job_idx, mut outcome)| {
            let case_idx = jobs[job_idx].case_idx;
            if n_generations > 1 {
                outcome.group_id = Some(cases[case_idx].id.clone());
            }
            (case_idx, outcome)
        })
        .collect();
    // 被准入拒掉的任务也要出现在报告里，否则「少了一个任务」会被误读成漏跑。
    for idx in rejected.keys() {
        ordered.push((
            *idx,
            isolation_failure(&cases[*idx], admission_reason(&rejected, *idx)),
        ));
    }
    ordered.sort_by_key(|(idx, _)| *idx);

    let mut outcomes: Vec<CaseOutcome> = ordered.into_iter().map(|(_, o)| o).collect();
    apply_group_advantages(&mut outcomes);
    EvalReport::from_outcomes(outcomes)
}

/// 准入开关。默认关闭：新规则不该让存量任务集突然集体消失。
fn admission_enabled() -> bool {
    std::env::var("SINOCODE_EVAL_ADMISSION").as_deref() == Ok("1")
}

/// 返回 `case 下标 -> 拒绝原因`；未开启准入时为空表。
fn admission_rejections(cases: &[EvalCase]) -> std::collections::BTreeMap<usize, String> {
    let mut rejected = std::collections::BTreeMap::new();
    if !admission_enabled() {
        return rejected;
    }
    for (idx, verdict) in crate::admission::admit_suite(cases).iter().enumerate() {
        if !verdict.admitted() {
            let summary = verdict.summary();
            tracing::warn!(case = %cases[idx].id, "任务未通过准入检查: {summary}");
            rejected.insert(idx, summary);
        }
    }
    rejected
}

fn admission_reason(rejected: &std::collections::BTreeMap<usize, String>, idx: usize) -> String {
    match rejected.get(&idx) {
        Some(reason) => format!("准入拒绝（未执行）: {reason}"),
        None => "未执行".to_string(),
    }
}

/// 展开调度单元：`n_generations > 1` 时每个 case 复制 n 份，session id 加 `#g<i>` 后缀。
///
/// 被准入拒掉的 case 不产生任务（`rejected` 按下标命中即跳过），`case_idx`
/// 始终是**原始**下标，报告顺序据此还原。
fn build_jobs(
    cases: &[EvalCase],
    n_generations: usize,
    rejected: &std::collections::BTreeMap<usize, String>,
) -> Vec<Job> {
    let mut jobs = Vec::with_capacity(cases.len() * n_generations);
    for (case_idx, case) in cases.iter().enumerate() {
        if rejected.contains_key(&case_idx) {
            continue;
        }
        for gen in 0..n_generations {
            let mut owned = case.clone();
            if n_generations > 1 {
                // session id 同时是侧车 trace 的文件名（见 core/trace.rs），
                // 不加后缀会让 n 次 rollout 互相覆盖。
                owned.id = format!("{}#g{}", case.id, gen);
            }
            jobs.push(Job {
                case_idx,
                case: owned,
            });
        }
    }
    jobs
}

/// 按 `group_id` 归组并写入 GRPO 优势。
///
/// 单次 rollout（`group_id = None`）直接跳过——一组的优势恒为 0，算出来只会误导。
pub(crate) fn apply_group_advantages(outcomes: &mut [CaseOutcome]) {
    let mut groups: std::collections::BTreeMap<String, Vec<usize>> = Default::default();
    for (idx, outcome) in outcomes.iter().enumerate() {
        if let Some(group_id) = &outcome.group_id {
            groups.entry(group_id.clone()).or_default().push(idx);
        }
    }
    for (group_id, idxs) in groups {
        let rewards: Vec<Option<f64>> = idxs.iter().map(|&i| outcomes[i].score).collect();
        let result = sinocode_core::harness_intel::group_advantages(&rewards);
        if let Some(reason) = result.dropped {
            tracing::warn!(
                group = %group_id,
                reason = ?reason,
                scored = result.scored,
                "GRPO 组内优势被丢弃（该组不产生训练信号）"
            );
        }
        for (slot, &idx) in idxs.iter().enumerate() {
            outcomes[idx].advantage = result.advantages[slot];
        }
    }
}

/// 隔离运行单个用例（默认超时）。
pub async fn run_case_isolated(case: &EvalCase) -> CaseOutcome {
    run_case_isolated_with_timeout(case, SuiteConfig::default().case_timeout).await
}

/// 隔离运行单个用例：超时、错误与 panic 都收敛为该用例的失败结果。
pub async fn run_case_isolated_with_timeout(case: &EvalCase, timeout: Duration) -> CaseOutcome {
    let owned = case.clone();
    let mut task = tokio::spawn(async move { run_case(&owned).await });
    // 传 &mut task（JoinHandle: Unpin）而非按值移动，超时分支才能重取句柄 abort。
    match tokio::time::timeout(timeout, &mut task).await {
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
        Err(_) => {
            // 超时分支：tokio::time::timeout 在 Err 时按值 drop 传入的 JoinHandle，
            // 而 drop JoinHandle 是 detach（任务继续后台运行）而非 cancel。被 spawn 的
            // run_case 仍持 TempDir、驱动 AgentLoop、写训练侧车 trace，会在超时后继续
            // 产生副作用（甚至报告生成后才落盘）。这里已重取句柄并 abort，确保收敛。
            task.abort();
            isolation_failure(case, format!("用例超时（{} 秒）", timeout.as_secs()))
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
        score: None,
        advantage: None,
        group_id: None,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(id: &str, score: Option<f64>, group: Option<&str>) -> CaseOutcome {
        CaseOutcome {
            case_id: id.to_string(),
            description: "d".to_string(),
            success: score.is_some_and(|s| s >= 1.0),
            metrics: EvalMetrics::default(),
            score,
            advantage: None,
            group_id: group.map(str::to_string),
            checks: Vec::new(),
            error: None,
            transcript: Transcript { events: Vec::new() },
        }
    }

    fn sample_case(id: &str) -> EvalCase {
        EvalCase {
            id: id.to_string(),
            description: "d".to_string(),
            prompt: "p".to_string(),
            fixture_files: Vec::new(),
            turns: Vec::new(),
            harness: None,
            acceptance: None,
            expect: Expectations::default(),
        }
    }

    #[test]
    fn build_jobs_expands_sessions_with_distinct_ids() {
        let cases = vec![sample_case("a"), sample_case("b")];
        let jobs = build_jobs(&cases, 3, &Default::default());
        assert_eq!(jobs.len(), 6);
        // session id 必须唯一，否则三次 rollout 会写同一个侧车 trace 文件
        let ids: Vec<&str> = jobs.iter().map(|j| j.case.id.as_str()).collect();
        let unique: std::collections::HashSet<&&str> = ids.iter().collect();
        assert_eq!(
            unique.len(),
            6,
            "rollout 的 session id 必须互不相同: {ids:?}"
        );
        assert_eq!(jobs[0].case.id, "a#g0");
        assert_eq!(jobs[2].case.id, "a#g2");
        assert_eq!(jobs[3].case.id, "b#g0");
        assert_eq!(jobs[3].case_idx, 1);
    }

    #[test]
    fn build_jobs_single_generation_keeps_original_id() {
        let cases = vec![sample_case("a")];
        let jobs = build_jobs(&cases, 1, &Default::default());
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].case.id, "a", "单次 rollout 不应改写 case id");
    }

    #[test]
    fn apply_group_advantages_writes_normalized_values() {
        let mut outcomes = vec![
            outcome("a#g0", Some(1.0), Some("a")),
            outcome("a#g1", Some(0.0), Some("a")),
            outcome("b#g0", Some(1.0), Some("b")),
            outcome("b#g1", Some(1.0), Some("b")),
            outcome("solo", Some(1.0), None),
        ];
        apply_group_advantages(&mut outcomes);

        let a0 = outcomes[0].advantage.expect("a 组应产生优势");
        let a1 = outcomes[1].advantage.expect("a 组应产生优势");
        assert!(a0 > 0.0 && a1 < 0.0);
        assert!((a0 + a1).abs() < 1e-9, "组内优势应零均值");

        // 零方差组被丢弃：advantage 保持 None，而不是 0
        assert!(outcomes[2].advantage.is_none());
        assert!(outcomes[3].advantage.is_none());

        // 单次 rollout 不参与组计算
        assert!(outcomes[4].advantage.is_none());
    }

    #[test]
    fn apply_group_advantages_skips_unscored_groups() {
        let mut outcomes = vec![
            outcome("a#g0", None, Some("a")),
            outcome("a#g1", None, Some("a")),
        ];
        apply_group_advantages(&mut outcomes);
        assert!(outcomes.iter().all(|o| o.advantage.is_none()));
    }
}
