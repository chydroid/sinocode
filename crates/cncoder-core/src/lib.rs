// =============================================================================
// CnCoder Core - 核心引擎库入口
// =============================================================================
// 本模块是 CnCoder 的核心引擎，负责：
// 1. Agent Loop 状态机：驱动 AI Agent 的推理-执行循环
// 2. 上下文管理：Prompt 构建、上下文压缩、Token 预算管理
// 3. 会话管理：会话生命周期、持久化、恢复
// =============================================================================
// Phase 0 实现范围：
//   - Agent Loop 状态机定义与状态转换
//   - 基础 Prompt 构建管线
//   - 会话结构定义
// =============================================================================

pub mod agent;
pub mod agent_mode;
pub mod checkpoint;
pub mod circuit_breaker;
pub mod clarify;
pub mod code_review;
pub mod compose_mode;
pub mod config;
pub mod context;
pub mod context_reference;
pub mod context_rebuilder;
pub mod context_selector;
pub mod dreaming;
pub mod distill;
pub mod edit_transaction;
pub mod error;
pub mod goal_evaluator;
pub mod max_mode;
pub mod memory;
pub mod outcomes;
pub mod persistent_memory;
pub mod pipeline;
pub mod post_edit;
pub mod prompt_cache;
pub mod scaffold;
pub mod scheduler;
pub mod secrets_scan;
pub mod slash_commands;
pub mod session;
pub mod session_log;
pub mod session_store;
mod session_store_sqlite;
pub mod stream_rules;
pub mod subagent;
pub mod task_tree;
pub mod token_counter;

// 类型转换实现（Tool/McpTool → ToolDefinition）
pub mod convert;
pub mod dev_data;
// 重新导出核心类型，方便外部使用
pub use agent::{AgentEvent, AgentLoop, AgentLoopConfig, AgentLoopState, AgentOutput, AgentState, AgentStreamEvent, ApprovalDecision, PlannedStep, ReviewDimension, ReviewIssue, ReviewResult, ComplexityIssue, SimplifySuggestion, SimplifyResult, RunSingleResult};
pub use agent_mode::{AgentMode, ModeStateMachine, ModeTransition, enter_compose_mode, enter_debug_mode, enter_plan_mode, enter_review_mode, return_to_build};
pub use checkpoint::{
    Checkpoint, CheckpointCallbackWrapper, CheckpointDiff, CheckpointManager, CheckpointMeta, CheckpointTrigger, FileDiff, FileDiffType, FileSnapshot, RewindResult,
};
pub use clarify::{ClarityIssue, ClarityLevel, ClarityReport, IssueType, analyze_clarity};
pub use compose_mode::{ComposePhase, ComposeTask, ComposeWorkflow, PhaseArtifact, Spec};
pub use config::{CnCoderConfig, ConfigError, GeneralConfig, OutputStyle, ProviderEntry, SandboxConfig, ServerConfig};
pub use context::{CompactionResult, ContextManager, PipelineCompactionResult, PromptBuilder, TokenBudget, generate_init_instructions, load_project_instructions, load_project_instructions_with_cwd};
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
pub use scaffold::{
    ScaffoldResult, TemplateFile, TemplateType, TemplateVars, create_scaffold, get_post_commands,
    get_template_files, list_templates,
};
pub use scheduler::{CronSchedule, ScheduledTask, ScheduleMode, SchedulerEvent, SchedulerHandle, SchedulerRunner, TaskScheduler, parse_cron, parse_interval};
pub use secrets_scan::{SecretFinding, SecretType, Severity, scan_file, scan_text, format_findings};
pub use session::{Session, SessionConfig, SessionId, SessionSnapshot, SessionStatus};
pub use session_log::{LogEntry, SessionConfigSnapshot, SessionLog, ToolCallSnapshot};
pub use session_store::{SessionData, SessionMetadata, SessionStore};
pub use subagent::{
    ModelSelectionStrategy, SubagentConfig, SubagentExecutionMode, SubagentInfo, SubagentManager, SubagentPermission,
    SubagentResult, SubagentStatus, SubagentType, TaskComplexity,
};
pub use task_tree::{TaskNode, TaskPriority, TaskStatus, TaskTree};
pub use token_counter::TokenCounter;