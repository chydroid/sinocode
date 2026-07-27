//! # CnCoder Core - 核心引擎库入口
//!
//! 本模块是 CnCoder 的核心引擎，负责：
//! 1. Agent Loop 状态机：驱动 AI Agent 的推理-执行循环
//! 2. 上下文管理：Prompt 构建、上下文压缩、Token 预算管理
//! 3. 会话管理：会话生命周期、持久化、恢复
//!
//! Phase 0 实现范围：
//!   - Agent Loop 状态机定义与状态转换
//!   - 基础 Prompt 构建管线
//!   - 会话结构定义

pub mod agent;
pub mod agent_mode;
pub mod ambient;
pub mod active_char_estimate;
pub mod cache_tracker;
pub mod checkpoint;
pub mod circuit_breaker;
pub mod clarify;
pub mod code_review;
pub mod compaction_event;
pub mod compaction_safety;
pub mod compose_mode;
pub mod config;
pub mod config_reload_listeners;
pub mod config_watcher;
pub mod context;
pub mod context_rebuilder;
pub mod context_reference;
pub mod context_selector;
pub mod crash_recovery;
pub mod decision_journal;
pub mod dreaming;
pub mod distill;
pub mod edit_transaction;
pub mod error;
pub mod gateway;
pub mod event_bus;
pub mod file_activity;
pub mod goal_evaluator;
pub mod harden_permissions;
pub mod log_redact;
pub mod max_mode;
pub mod memorable_name;
pub mod message_rewind;
pub mod memory;
pub mod mission;
pub mod notify_email;
pub mod outcomes;
pub mod overnight;
pub mod oversized_compaction;
pub mod parallelism_budget;
pub mod perf;
pub mod persistent_memory;
pub mod plan_dag;
pub mod power_inhibit;
pub mod productivity;
pub mod pipeline;
pub mod post_edit;
pub mod prompt_cache;
pub mod rate_limiter;
pub mod restart_snapshot;
pub mod scaffold;
pub mod scheduler;
pub mod secrets_scan;
pub mod slash_commands;
pub mod session;
pub mod session_backup_pruning;
pub mod session_effort;
pub mod setup_hints;
pub mod session_log;
pub mod session_metrics;
pub mod session_search;
pub mod session_store;
pub mod soft_interrupt;
mod session_store_sqlite;
pub mod startup_profile;
pub mod stream_rules;
pub mod subagent;
pub mod swarm;
pub mod task_tree;
pub mod telemetry;
pub mod token_counter;
pub mod tool_cooldown;
pub mod turn_cancel_registry;
pub mod util;

// 类型转换实现（Tool/McpTool → ToolDefinition）
pub mod convert;
pub mod dev_data;
// 重新导出核心类型，方便外部使用
pub use agent::{AgentEvent, AgentLoop, AgentLoopConfig, AgentLoopState, AgentOutput, AgentState, AgentStreamEvent, ApprovalDecision, PlannedStep, ReviewDimension, ReviewIssue, ReviewResult, ComplexityIssue, SimplifySuggestion, SimplifyResult, RunSingleResult, SessionStats};
pub use agent_mode::{AgentMode, ModeStateMachine, ModeTransition, enter_compose_mode, enter_debug_mode, enter_plan_mode, enter_review_mode, return_to_build};
pub use checkpoint::{
    Checkpoint, CheckpointCallbackWrapper, CheckpointDiff, CheckpointManager, CheckpointMeta, CheckpointTrigger, FileDiff, FileDiffType, FileSnapshot, RewindResult,
};
pub use clarify::{ClarityIssue, ClarityLevel, ClarityReport, IssueType, analyze_clarity};
pub use compose_mode::{ComposePhase, ComposeTask, ComposeWorkflow, PhaseArtifact, Spec};
pub use config::{CnCoderConfig, ConfigError, GeneralConfig, OutputStyle, ProviderEntry, SandboxConfig, ServerConfig};
pub use config_watcher::ConfigWatcher;
pub use context::{
    CompactionResult, ContextManager, PipelineCompactionResult, PromptBuilder, TokenBudget,
    CHARS_PER_TOKEN, COMPACTION_THRESHOLD_RATIO, CONTEXT_GUARD_THRESHOLD,
    CRITICAL_THRESHOLD_RATIO, DEFAULT_TOKEN_BUDGET, EMERGENCY_TOOL_RESULT_MAX_CHARS,
    IMAGE_TOKEN_COST, MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY, MIN_TURNS_TO_KEEP,
    RECENT_TURNS_TO_KEEP, SINGLE_OUTPUT_MAX_FRACTION,
    approx_tokens_from_chars, cap_tool_output_for_history, compaction_threshold_tokens,
    content_char_boundary, critical_threshold_tokens, count_images_by_type,
    emergency_strip_large_images, emergency_strip_large_images_with_options,
    emergency_truncate_tool_result, emergency_truncate_tool_results,
    emergency_truncate_tool_results_default, generate_init_instructions,
    guard_context_overflow, hard_compact_with_binary_decrease,
    is_request_payload_too_large_error, load_project_instructions,
    load_project_instructions_with_cwd, safe_compaction_cutoff, truncate_str_boundary,
    ImageTypeCounts,
};
pub use context_reference::{ContextReference, ExpandedReference, ReferenceType, expand_reference, expand_references_in_text, parse_references};
pub use context_rebuilder::{BudgetAllocation, CheckpointDecision, ContextRebuildBudget, ContextRebuilder, RebuiltContext};
pub use context_selector::{CandidateType, ContextCandidate, ContextSelector};
pub use convert::{tool_to_definition, mcp_tool_to_definition};
pub use dreaming::{DreamingConfig, DreamingEngine, DreamMemory, PatternType};
pub use distill::{DistillConfig, DistillEngine, DistilledSkill, SessionToolSequence, ToolCallRecord, WorkflowPattern};
pub use edit_transaction::{EditTransaction, EditTransactionCallbackWrapper, EditTransactionManager, TransactionState};
pub use error::CoreError;
pub use goal_evaluator::{CompilationStatus, CriterionEvaluation, GoalCondition, GoalEvaluationResult, GoalEvaluator, GoalType, JudgeCriterionEval, JudgeResponse, TestResultSummary, EvaluationEvidence};
pub use max_mode::{JudgeRequest, JudgeVerdict, MaxModeConfig, MaxModeResult, MaxModeRunner, ReasoningAttempt, ScoreDimension, parse_judge_response};
pub use memory::{MemoryContent, MemoryManager};
pub use outcomes::{Criterion, CriterionScore, Outcome, OutcomeGrade};
pub use persistent_memory::{MemoryCategory, MemoryEntry, MemorySearchResult, PersistentMemoryStore};
pub use pipeline::{
    Artifact, ArtifactType, ArtifactValidator, KeywordValidator, NonEmptyValidator, Pipeline,
    PipelinePhase, PipelineResult, ValidationResult, ValidatorMap, bug_fix_pipeline,
    software_development_pipeline, software_development_validators,
};
pub use prompt_cache::{CacheEntry, PromptCache};
pub use message_rewind::{
    MessageRewindSnapshot, RewindResult as MessageRewindResult,
    compute_rewind_targets, list_rewind_points, rewind_target_count, rewind_to_message,
};
pub use restart_snapshot::{
    clear_snapshot, get_restorable_session, is_crash_recovery, load_snapshot,
    save_current_snapshot, set_auto_restore_on_next_start, RestartSnapshot, RestartSnapshotSession,
};
pub use scaffold::{
    ScaffoldResult, TemplateFile, TemplateType, TemplateVars, create_scaffold, get_post_commands,
    get_template_files, list_templates,
};
pub use scheduler::{CronSchedule, ScheduledTask, ScheduleMode, SchedulerEvent, SchedulerHandle, SchedulerRunner, TaskScheduler, parse_cron, parse_interval};
pub use secrets_scan::{
    SecretFinding, SecretType, Severity, format_findings, format_tool_args_warning,
    scan_file, scan_text, scan_tool_arguments, should_block_for_secrets,
};
pub use session::{Session, SessionConfig, SessionId, SessionSnapshot, SessionStatus};
pub use session_log::{LogEntry, SessionConfigSnapshot, SessionLog, ToolCallSnapshot};
pub use session_store::{CostAggregate, SessionData, SessionMetadata, SessionStore};
pub use subagent::{
    ModelSelectionStrategy, SubagentConfig, SubagentExecutionMode, SubagentInfo, SubagentManager, SubagentPermission,
    SubagentResult, SubagentStatus, SubagentType, TaskComplexity,
};
pub use task_tree::{TaskNode, TaskPriority, TaskStatus, TaskTree};
pub use token_counter::TokenCounter;

// =============================================================================
// 运行时前置初始化（统一入口，供 CLI / GUI 启动时调用）
// =============================================================================
// 整合以下模块的启动初始化（对应差距分析 G17/G18/G20）：
// - G17 harden_permissions：一键加固 ~/.cncoder/ 目录权限
// - G18 startup_profile：启动性能打点 init
// - G20 config_reload_listeners：注册内置回调（缓存失效等）
//
// 调用时机：main() 入口、日志系统初始化之后、业务逻辑之前。
// 幂等安全：重复调用不会产生副作用。
// =============================================================================

/// 注册内置的配置重载回调（G20）
///
/// 在首次调用 `init_runtime_prerequisites` 时注册一次。
/// 使用 `OnceLock` 保证幂等。
static BUILTIN_LISTENERS_REGISTERED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

fn register_builtin_config_listeners() {
    BUILTIN_LISTENERS_REGISTERED.get_or_init(|| {
        // 回调 1：日志提示配置已重载
        config_reload_listeners::on_config_reloaded(|| {
            tracing::info!("配置已重载（内置回调：日志提示）");
        });

        // 回调 2：重置 cache_tracker（配置变更可能影响 prompt cache 前缀）
        config_reload_listeners::on_config_reloaded(|| {
            // cache_tracker 是 per-AgentLoop 的，这里仅做全局提示
            tracing::debug!("配置已重载：建议在下次推理时重置 cache_tracker");
        });
    });
}

/// 运行时前置初始化（CLI / GUI 启动时调用一次）
///
/// 执行以下操作（顺序）：
/// 1. `startup_profile::init()` — 启动性能打点开始
/// 2. `harden_permissions::harden_cncoder_home()` — 加固 ~/.cncoder/ 权限
/// 3. `register_builtin_config_listeners()` — 注册内置配置重载回调
///
/// # 参数
/// - `profile_name`: 启动场景名称（如 "cli" / "gui"），用于 startup_profile 标记
///
/// # 示例
/// ```ignore
/// use cncoder_core::init_runtime_prerequisites;
///
/// fn main() {
///     init_runtime_prerequisites("cli");
///     // ... 后续业务逻辑
/// }
/// ```
pub fn init_runtime_prerequisites(profile_name: &str) {
    // G18: 启动性能打点
    startup_profile::init();
    startup_profile::mark(&format!("{}_entry", profile_name));

    // G17: 一键加固 ~/.cncoder/ 目录权限
    match harden_permissions::harden_cncoder_home() {
        harden_permissions::HardenResult::Hardened => {
            tracing::info!("[init_runtime] ~/.cncoder/ 权限已加固");
        }
        harden_permissions::HardenResult::AlreadySecure => {
            tracing::debug!("[init_runtime] ~/.cncoder/ 权限已安全，无需修改");
        }
        harden_permissions::HardenResult::NotFound => {
            tracing::debug!("[init_runtime] ~/.cncoder/ 不存在，跳过权限加固");
        }
        harden_permissions::HardenResult::Skipped => {
            tracing::debug!("[init_runtime] ~/.cncoder/ 权限硬化已跳过（平台不支持真正硬化）");
        }
        harden_permissions::HardenResult::Failed(e) => {
            tracing::warn!("[init_runtime] ~/.cncoder/ 权限加固失败: {}", e);
        }
    }

    // G20: 注册内置配置重载回调（幂等）
    register_builtin_config_listeners();

    startup_profile::mark("runtime_prerequisites_done");
}

/// 启动后台会话备份清理任务（G19）
///
/// 在 tokio runtime 中每小时执行一次 `session_backup_pruning::prune_old_backups`。
/// 应在异步上下文中调用（如 tauri setup 钩子或 cli main_inner）。
///
/// # 参数
/// - `sessions_dir`: 会话存储目录（如 ~/.cncoder/sessions）
/// - `interval_hours`: 触发间隔（小时），默认 1
pub fn spawn_session_backup_pruning_task(
    sessions_dir: std::path::PathBuf,
    interval_hours: u64,
) {
    let interval_secs = interval_hours.max(1) * 3600;
    tokio::spawn(async move {
        // 启动时先清理一次（强制清理，跳过速率限制）
        let pruned = session_backup_pruning::force_prune(&sessions_dir);
        if pruned > 0 {
            tracing::info!("[session_backup_pruning] 启动清理: 删除 {} 个过期备份", pruned);
        }
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(interval_secs)).await;
            // 周期清理使用带速率限制的版本
            let pruned = session_backup_pruning::prune_old_session_backups(&sessions_dir);
            if pruned > 0 {
                tracing::info!(
                    "[session_backup_pruning] 周期清理: 删除 {} 个过期备份",
                    pruned
                );
            }
        }
    });
}