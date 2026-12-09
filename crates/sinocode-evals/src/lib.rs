// =============================================================================
// sinocode-evals - SinoCode 离线评估 harness（P2-1）
// =============================================================================
// 固定任务集 + TranscriptEvent 转录 + 指标（成功率/步数/token/工具错误率）
// + 离线 JSONL 重放。普通 `cargo test -p sinocode-evals` 跑确定性离线任务；
// live 模式见 examples/live_smoke.rs（SINOCODE_EVAL_LIVE=1 手动触发，CI 用
// workflow_dispatch）。
// =============================================================================

pub mod admission;
pub mod canary;
pub mod case;
pub mod export;
pub mod metrics;
pub mod runner;
pub mod scripted_provider;
pub mod stress_tasks;
pub mod tasks;
pub mod transcript;

pub use admission::{
    admit_case, admit_suite, estimate_cost, screen_scores, AdmissionIssue, AdmissionVerdict,
    CostEstimate, IssueKind, ScreeningVerdict,
};
pub use canary::{canary_suite, evaluate as evaluate_canary, CanaryFailure, CanaryReport};
pub use case::{
    EvalCase, Expectations, FileExpectation, HarnessVariant, ScriptedToolCall, ScriptedTurn,
};
pub use export::{
    collect_redactions, export_training_traces, scrub_value, ExportOptions, ExportSummary,
};
pub use metrics::{CaseOutcome, CheckResult, EvalMetrics, EvalReport};
pub use runner::{run_case, run_case_isolated, run_suite};
pub use scripted_provider::ScriptedProvider;
pub use tasks::offline_suite;
pub use transcript::{Transcript, TranscriptEvent, TranscriptEventKind, TranscriptRecorder};
