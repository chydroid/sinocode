//! # SinoCode Core - 核心引擎库入口
//!
//! 本模块是 SinoCode 的核心引擎，负责：
//! 1. Agent Loop 状态机：驱动 AI Agent 的推理-执行循环
//! 2. 上下文管理：Prompt 构建、上下文压缩、Token 预算管理
//! 3. 会话管理：会话生命周期、持久化、恢复
//!
//! Phase 0 实现范围：
//!   - Agent Loop 状态机定义与状态转换
//!   - 基础 Prompt 构建管线
//!   - 会话结构定义

pub mod agent;
pub mod agent_checkpoint;
pub mod agent_loop_improvements;
pub mod agent_mode;
pub mod agent_runtime;
pub mod ambient;
pub mod async_tool;
pub mod batch;
pub mod cache_tracker;
pub mod checkpoint;
pub mod circuit_breaker;
pub mod clarify;
pub mod code_review;
pub mod code_validation;
pub mod compaction_event;
pub mod compaction_safety;
pub mod compose_mode;
pub mod config;
pub mod config_reload_listeners;
pub mod config_schema;
pub mod config_watcher;
pub mod context;
pub mod context_rebuilder;
pub mod context_reference;
pub mod conversation_export;
pub mod crash_recovery;
pub mod credentials;
pub mod decision_journal;
pub mod distill;
pub mod dreaming;
pub mod error;
pub mod event_bus;
pub mod file_activity;
pub mod file_manifest;
pub mod gateway;
pub mod harness_intel;
// （tool/file-mutation-queue + harness/prompt-templates）新增模块
pub mod goal_evaluator;
pub mod harden_permissions;
pub mod import_core;
pub mod log_redact;
pub mod max_mode;
pub mod media;
pub mod media_generation;
pub mod media_tools;
pub mod memorable_name;
pub mod memory;
pub mod memory_graph;
pub mod message_feedback;
pub mod message_rewind;
pub mod mission;
pub mod model_selection;
pub mod notify_email;
pub mod on_demand_mcp;
pub mod outcomes;
pub mod overnight;
pub mod oversized_compaction;
pub mod parallelism_budget;
pub mod path_allowlist;
pub mod perf;
pub mod persistent_memory;
pub mod pipeline;
pub mod post_edit;
pub mod power_inhibit;
pub mod process_title;
pub mod prompt_cache;
pub mod protocol;
pub mod provider_config;
pub mod rate_limiter;
pub mod render_core;
pub mod restart_snapshot;
pub mod rules;
pub mod scaffold;
pub mod scheduler;
pub mod schema_canon;
pub mod secrets_scan;
pub mod selfdev;
pub mod session;
pub mod session_backup_pruning;
pub mod session_context;
pub mod session_effort;
pub mod session_entry_log;
pub mod session_metrics;
pub mod session_search;
pub mod session_store;
mod session_store_sqlite;
pub mod session_title_ai;
pub mod session_tree;
pub mod skills;
pub mod slash_catalog;
pub mod slash_commands;
pub mod soft_interrupt;
pub mod startup_profile;
pub mod storage;
pub mod stream_rules;
pub mod structured_edit;
pub mod subagent;
pub mod task;
pub mod task_title;
pub mod task_tree;
pub mod token_counter;
pub mod tool_cooldown;
pub mod tool_core;
pub mod tool_intent_log;
pub mod trace;
pub mod trajectory;
pub mod turn_cancel_registry;
pub mod usage_accounting;
pub mod util;
pub mod workspace_trust;

// 类型转换实现（Tool/McpTool → ToolDefinition）
pub mod convert;
pub mod dev_data;
// 重新导出核心类型，方便外部使用
pub use agent::{
    AgentEvent, AgentLoop, AgentLoopConfig, AgentLoopState, AgentOutput, AgentState,
    AgentStreamEvent, ApprovalDecision, ComplexityIssue, PlannedStep, ReviewDimension, ReviewIssue,
    ReviewResult, RunSingleResult, SessionStats, SimplifyResult, SimplifySuggestion,
};
// 引擎归一 B0：唯一装配口（四前端共用）
pub use agent::builder::{
    build_engine, fork_router, gated_direct_chat, gated_lightweight_chat,
    gated_lightweight_chat_stream, EngineSpec,
};
pub use agent_checkpoint::{
    global_checkpoint_manager, AgentCheckpoint, AgentCheckpointManager, CheckpointConfig,
    CheckpointSummary, CheckpointType,
};
pub use agent_loop_improvements::{
    AgentLoopImprovements, DelegationBuilder, DelegationPattern, ErrorCategory, ErrorRecovery,
    ErrorRecoveryEngine, NestedAgentDefinition, NestedAgentResult, NestedAgentScheduler,
    NestedAgentStats, NestedAgentTask, NestedAgentTaskStatus, Plan, PlanStatus, PlanStep,
    PlanStepStatus, PlanningEngine, ProgressTracker, Reflection, ReflectionEngine,
};
pub use agent_mode::{
    enter_compose_mode, enter_debug_mode, enter_plan_mode, enter_review_mode, return_to_build,
    AgentMode, ModeStateMachine, ModeTransition,
};
pub use agent_runtime::{
    AgentRuntime, RuntimeBuilder, RuntimeConfig, RuntimeEvent, RuntimeMetrics, RuntimePhase,
    RuntimeStrategy, TaskComplexity as RuntimeTaskComplexity,
};
pub use batch::{
    BatchConfig, BatchExecutor, BatchOperation, BatchOperationResult, BatchProgress, BatchResult,
    BatchSubcallProgress, BatchSubcallState,
};
pub use checkpoint::{
    Checkpoint, CheckpointCallbackWrapper, CheckpointDiff, CheckpointManager, CheckpointMeta,
    CheckpointTrigger, FileDiff, FileDiffType, FileSnapshot, RewindResult,
};
pub use clarify::{analyze_clarity, ClarityIssue, ClarityLevel, ClarityReport, IssueType};
pub use code_review::{
    parse_review_output, PriorityCounts, ReviewFinding, ReviewPriority,
    ReviewResult as CodeReviewResult,
};
pub use code_validation::{
    quick_validate, quick_validate_snippet, CodeValidator, CompileError, CompileWarning, LintIssue,
    LintSeverity, TestFailure, TestRunResult, ValidationConfig, ValidationResult,
};
pub use compose_mode::{ComposePhase, ComposeTask, ComposeWorkflow, PhaseArtifact, Spec};
pub use config::{
    ConfigError, ConfigScope, ConfigSourceEntry, ConfigSourceReport, GeneralConfig, OutputStyle,
    ProviderEntry, SandboxConfig, ServerConfig, SinoCodeConfig,
};
pub use config_watcher::ConfigWatcher;
pub use context::{
    approx_tokens_from_chars, cap_tool_output_for_history, compaction_threshold_tokens,
    content_char_boundary, count_images_by_type, critical_threshold_tokens,
    emergency_strip_large_images, emergency_strip_large_images_with_options,
    emergency_truncate_tool_result, emergency_truncate_tool_results,
    emergency_truncate_tool_results_default, generate_init_instructions, guard_context_overflow,
    hard_compact_with_binary_decrease, is_request_payload_too_large_error,
    load_project_instructions, load_project_instructions_cached,
    load_project_instructions_with_cwd, safe_compaction_cutoff, truncate_str_boundary,
    CompactionResult, ContextManager, ImageTypeCounts, PipelineCompactionResult, PromptBuilder,
    TokenBudget, CHARS_PER_TOKEN, COMPACTION_THRESHOLD_RATIO, CONTEXT_GUARD_THRESHOLD,
    CRITICAL_THRESHOLD_RATIO, DEFAULT_TOKEN_BUDGET, EMERGENCY_TOOL_RESULT_MAX_CHARS,
    IMAGE_TOKEN_COST, MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY, MIN_TURNS_TO_KEEP, RECENT_TURNS_TO_KEEP,
    SINGLE_OUTPUT_MAX_FRACTION,
};
pub use context_rebuilder::{
    BudgetAllocation, CheckpointDecision, ContextRebuildBudget, ContextRebuilder, RebuiltContext,
};
pub use context_reference::{
    expand_reference, expand_references_in_text, parse_references, ContextReference,
    ExpandedReference, ReferenceType,
};
pub use conversation_export::{
    export_to_html, export_to_json, export_to_markdown, ConversationExporter,
    ExportConfig as ConversationExportConfig, ExportFormat as ConversationExportFormat,
    ExportResult as ConversationExportResult, ExportSessionData,
};
pub use convert::{mcp_tool_to_definition, tool_to_definition};
pub use distill::{
    DistillConfig, DistillEngine, DistilledSkill, SessionToolSequence, ToolCallRecord,
    WorkflowPattern,
};
pub use dreaming::{DreamMemory, DreamingConfig, DreamingEngine, PatternType};
pub use error::CoreError;
pub use goal_evaluator::{
    CompilationStatus, CriterionEvaluation, EvaluationEvidence, GoalCondition,
    GoalEvaluationResult, GoalEvaluator, GoalType, JudgeCriterionEval, JudgeResponse,
    TestResultSummary,
};
pub use import_core::{
    ExportConfig, ExportFormat, ImportConfig, ImportResult, ImportSource, Importer,
};
pub use max_mode::{
    parse_judge_response, JudgeRequest, JudgeVerdict, MaxModeConfig, MaxModeResult, MaxModeRunner,
    ReasoningAttempt, ScoreDimension,
};
pub use memory::{MemoryContent, MemoryManager};
pub use memory_graph::{
    EdgeId, GraphRetrievalResult, GraphTraversalContext, MemoryEdge, MemoryEdgeType, MemoryGraph,
    MemoryNode, MemoryNodeType, NodeId,
};
pub use message_rewind::{
    compute_rewind_targets, list_rewind_points, rewind_target_count, rewind_to_message,
    MessageRewindSnapshot, RewindResult as MessageRewindResult,
};
pub use notify_email::{EmailConfig, EmailNotifier, NotificationPriority};
pub use outcomes::{Criterion, CriterionScore, Outcome, OutcomeGrade};
pub use overnight::{
    global_overnight_manager, init_overnight_manager, AggregationMode, CoordinatorConfig,
    CoordinatorProgress, OvernightConfig, OvernightManager, OvernightState, OvernightStats,
    OvernightTask, OvernightTaskCard, OvernightTaskExecutor, OvernightTaskStatus,
    OvernightTaskType, PreflightCategory, PreflightCheck, PreflightResult, PreflightRunner,
    PreflightSeverity, TaskCoordinator, TaskDependency, TaskDependencyType, TaskEstimate,
    TaskLogEntry, TaskLogLevel, TaskRetryPolicy,
};
pub use persistent_memory::{
    MemoryCategory, MemoryEntry, MemorySearchResult, PersistentMemoryStore,
};
pub use pipeline::{
    bug_fix_pipeline, software_development_pipeline, software_development_validators, Artifact,
    ArtifactType, ArtifactValidator, KeywordValidator, NonEmptyValidator, Pipeline, PipelinePhase,
    PipelineResult, ValidationResult as PipelineValidationResult, ValidatorMap,
};
pub use prompt_cache::{CacheEntry, PromptCache};
pub use protocol::{
    decode_request, encode_event, encode_request, AgentId, ContextEntry as ProtocolContextEntry,
    HistoryMessage, ImageAttachment, InputShellResult, MessageId, ModelInfo, ModelSelection,
    NotificationType, ProtocolEvent, ProtocolRequest, SubagentProtocolConfig, SwarmChannelInfo,
    TaskGraphNodeSpec, ToolCallData, ToolCallSummary, TranscriptMode,
};
pub use render_core::{
    AnsiRenderer, ChunkType, ColorSupport, HintLevel, PlainTextRenderer, RenderChunk,
    RenderContext, RenderFormat, RenderPipeline, RenderStrategy, Renderer, RendererFactory,
    ToolCallStatus,
};
pub use restart_snapshot::{
    clear_snapshot, get_restorable_session, is_crash_recovery, load_snapshot,
    save_current_snapshot, set_auto_restore_on_next_start, RestartSnapshot, RestartSnapshotSession,
};
pub use rules::{
    add_rule, create_builtin_rules, get_rules_prompt, global_rule_set, init_rules, list_rules,
    parse_rule_file, remove_rule, search_rules_by_tag, Rule, RuleCondition, RuleLoader, RuleScope,
    RuleSet, RuleType,
};
pub use scaffold::{
    create_scaffold, get_post_commands, get_template_files, list_templates, ScaffoldResult,
    TemplateFile, TemplateType, TemplateVars,
};
pub use scheduler::{
    parse_cron, parse_interval, user_storage_path, CronSchedule, ScheduleMode, ScheduledTask,
    SchedulerEvent, SchedulerHandle, SchedulerRunner, TaskScheduler,
};
pub use scheduler::{
    trigger_host_is_owner, TriggerHost, TRIGGER_HOST_RETRY_SECS, TRIGGER_HOST_STALE_SECS,
};
pub use secrets_scan::{
    format_findings, format_tool_args_warning, scan_file, scan_text, scan_tool_arguments,
    should_block_for_secrets, SecretFinding, SecretType, Severity,
};
pub use selfdev::{
    FileStats, SelfDevAction, SelfDevCapability, SelfDevContext, SelfDevExecutor, SelfDevPlan,
    SelfDevPlanner, SelfDevProfile, SelfDevResult, SelfDevStep,
};
pub use session::{Session, SessionConfig, SessionId, SessionSnapshot, SessionStatus, SnapshotId};
pub use session_store::{
    generate_session_id, CostAggregate, MirrorAudit, SessionData, SessionMetadata, SessionStore,
};
pub use skills::{
    activate_skill, active_skills_prompt, create_builtin_skills, deactivate_skill,
    global_skill_manager, init_skills, match_skills, parse_skill_file, register_skill,
    search_skills, Skill, SkillActivation, SkillManager, SkillParam, SkillTrigger,
};
pub use structured_edit::{
    global_editor, parse_edit_instructions, parse_search_replace_blocks, BatchEdit,
    BatchEditResult, EditOperation, EditResult, EditStrategy, SearchReplaceBlock, StructuredEditor,
};
pub use subagent::{
    ModelSelectionStrategy, SubagentConfig, SubagentExecutionMode, SubagentInfo, SubagentManager,
    SubagentPermission, SubagentResult, SubagentStatus, SubagentType, TaskComplexity,
};
pub use task_tree::{TaskNode, TaskPriority, TaskStatus, TaskTree};
pub use token_counter::TokenCounter;
pub use tool_core::{
    EnhancedToolMetadata, OrchestrationStep, SecurityCheckResult, ToolCategory, ToolDiscoverer,
    ToolExample, ToolMetadataBuilder, ToolOrchestrationPlan, ToolOrchestrator, ToolParamType,
    ToolPermission, ToolSearchQuery, ToolSecurityAuditor, ToolSecurityPolicy, ToolSortBy,
    ToolUsageStats, ToolValidationRule, ToolValidator, ValidationError, ValidationErrorCode,
};
// R13-DEAD-004: 移除 update_core 再导出（945 行死子系统）。
// 零引用验证：`UpdateManager`/`GitHubAsset`/`GitHubRelease`/`UpdateEstimate` 全仓 0 引用；
// `UpdateCheckResult` 的 4 处引用全部位于 `gui/src-tauri/src/update.rs`（其自带独立定义）；
// `selfdev.rs:440` 的 `UpdateConfig` 是 `SelfDevAction` 的**枚举变体**，与本 struct 只是同名；
// `sinocode-server` 的 `UpdateConfigRequest` 亦为独立类型。
// 实际生效的更新实现是 `sinocode-cli/src/updater.rs`（由 `main.rs:6650/6664` 调用），
// GUI 侧另有 `gui/src-tauri/src/update.rs`，二者均不依赖本模块。

pub use workspace_trust::{
    default_trust_storage_dir, global_trust_manager, init_default_workspace_trust_manager,
    init_workspace_trust_manager, is_workspace_trusted, resolve_workspace_root, trust_workspace,
    untrust_workspace, workspace_trust_status, TrustCheckResult, TrustPolicy, TrustRecord,
    TrustStatus, WorkspaceTrustManager,
};

// =============================================================================
// 运行时前置初始化（统一入口，供 CLI / GUI 启动时调用）
// =============================================================================
// 整合以下模块的启动初始化（对应差距分析 G17/G18/G20）：
// - G17 harden_permissions：一键加固 ~/.sinocode/ 目录权限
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
/// 2. `harden_permissions::harden_sinocode_home()` — 加固 ~/.sinocode/ 权限
/// 3. `register_builtin_config_listeners()` — 注册内置配置重载回调
///
/// # 参数
/// - `profile_name`: 启动场景名称（如 "cli" / "gui"），用于 startup_profile 标记
///
/// # 示例
/// ```ignore
/// use sinocode_core::init_runtime_prerequisites;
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

    // G17: 一键加固 ~/.sinocode/ 目录权限
    //
    // **放到后台线程**（2026-12-18 实测）：该函数在 Windows 上不做任何硬化
    // （真 ACL 硬化未实现），且已改为直接返回 Skipped，不再逐个探测文件；
    // 在 Unix 上它是若干次 chmod 系统调用，很快但也没必要阻塞首帧。
    // 权限加固早 100ms 还是晚 100ms 对安全性没有区别，对用户感知的启动速度
    // 却是全部——实测把这段从启动路径移走后，TUI 首帧从 0.65s 降到 0.04s。
    std::thread::spawn(|| {
        match harden_permissions::harden_sinocode_home() {
            harden_permissions::HardenResult::Hardened => {
                tracing::info!("[init_runtime] ~/.sinocode/ 权限已加固");
            }
            harden_permissions::HardenResult::AlreadySecure => {
                tracing::debug!("[init_runtime] ~/.sinocode/ 权限已安全，无需修改");
            }
            harden_permissions::HardenResult::NotFound => {
                tracing::debug!("[init_runtime] ~/.sinocode/ 不存在，跳过权限加固");
            }
            harden_permissions::HardenResult::Skipped => {
                tracing::debug!("[init_runtime] ~/.sinocode/ 权限硬化已跳过（平台不支持真正硬化）");
            }
            harden_permissions::HardenResult::Failed(e) => {
                tracing::warn!("[init_runtime] ~/.sinocode/ 权限加固失败: {}", e);
            }
        }
        startup_profile::mark("harden_done_background");
    });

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
/// - `sessions_dir`: 会话存储目录（如 ~/.sinocode/sessions）
/// - `interval_hours`: 触发间隔（小时），默认 1
pub fn spawn_session_backup_pruning_task(sessions_dir: std::path::PathBuf, interval_hours: u64) {
    let interval_secs = interval_hours.max(1) * 3600;
    tokio::spawn(async move {
        // 启动时先清理一次（强制清理，跳过速率限制）
        let pruned = session_backup_pruning::force_prune(&sessions_dir);
        if pruned > 0 {
            tracing::info!(
                "[session_backup_pruning] 启动清理: 删除 {} 个过期备份",
                pruned
            );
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

// =============================================================================
// 测试工具：全局环境变量锁
// =============================================================================
// R2.4-FIX：trajectory / usage_accounting / restart_snapshot 等模块的测试都会
// 通过 std::env::set_var("SINOCODE_HOME", ...) 修改进程级环境变量。此前各模块
// 各自声明 static ENV_TEST_LOCK，互不共享，导致跨模块并行时互相覆盖
// SINOCODE_HOME，出现偶发失败（实测：trajectory::test_append_db_reopen_preserves_seq
// 与 usage_accounting::test_append_multiple_dedup_projection 并行必失败、隔离必通过）。
// 这里统一定义全局锁，所有依赖 SINOCODE_HOME 的测试模块复用同一把锁。
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 获取全局环境变量测试锁（锁 poisoned 时自动恢复，避免单个测试 panic 阻塞后续）
#[cfg(test)]
pub(crate) fn test_env_lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// 进程级工具结果/批次 store 的跨模块测试串行锁。
/// tools crate 的同款锁仅 crate 内可见，core 的异步工具、控制工具与后处理
/// 用例都会 clear_batches/clear_results，必须共用本锁避免互相清空。
#[cfg(test)]
pub(crate) async fn test_batch_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static BATCH_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    BATCH_TEST_LOCK.lock().await
}
