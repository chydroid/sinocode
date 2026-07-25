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
pub mod outcomes;
pub mod oversized_compaction;
pub mod parallelism_budget;
pub mod perf;
pub mod persistent_memory;
pub mod plan_dag;
pub mod power_inhibit;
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