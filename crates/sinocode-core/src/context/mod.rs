// =============================================================================
// SinoCode Core - 上下文管理与 Prompt 构建
// =============================================================================
// 上下文管理是 Agent 质量的核心。本模块负责：
// 1. Token 预算管理：分配和追踪上下文窗口的使用
// 2. Prompt 构建管线：按优先级分层组装 Prompt
// 3. 上下文压缩：当 Token 超限时压缩对话历史
//
// Prompt 构建顺序（优先级从高到低）：
//   1. System Prompt     - 系统指令，定义角色和能力边界
//   2. Sandbox 配置      - 内置沙箱描述模板
//   3. Developer 指令    - 用户自定义的开发者级指令
//   4. 项目指令          - SINOCODE.md / CLAUDE.md
//   5. 目录指令          - 按目录层级覆盖的指令
//   6. Skills 元数据     - 已启用 Skills 的索引和描述符
//   7. 活跃规则          - 当前路径匹配的活跃规则
//   8. 对话历史          - 压缩后的对话历史
//   9. 用户消息          - 用户实际输入
// =============================================================================

use crate::compaction_event::{
    record_global as record_compaction_event_global, CompactionEvent, CompactionTrigger,
};
use crate::error::{CoreError, CoreResult};
use crate::token_counter::TokenCounter;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sinocode_models::provider::ModelProvider;
use sinocode_models::types::{
    ChatMessage, ChatRequest, FunctionCall, MessageContent, ToolCall, ToolDefinition, Usage,
};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::{debug, info, warn};

mod budgets;

pub use budgets::{
    approx_tokens_from_chars, compaction_threshold_tokens, critical_threshold_tokens,
    post_compaction_ceiling_tokens, CHARS_PER_TOKEN, COMPACTION_COOLDOWN_DELTA_RATIO,
    COMPACTION_INEFFECTIVE_RATIO, COMPACTION_SERIALIZE_MSG_CAP_CHARS, COMPACTION_SUMMARY_MAX_CHARS,
    COMPACTION_SUMMARY_MAX_TOKENS, COMPACTION_THRESHOLD_RATIO, CONTEXT_GUARD_THRESHOLD,
    CRITICAL_STATE_MSG_CHARS, CRITICAL_THRESHOLD_RATIO, DEFAULT_TOKEN_BUDGET,
    EMERGENCY_TOOL_RESULT_MAX_CHARS, IMAGE_TOKEN_COST, MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY,
    MIN_FOLD_TOKENS, MIN_TURNS_TO_KEEP, POST_COMPACTION_TARGET_RATIO, PREPARED_DIGESTS_MAX_CHARS,
    RECENT_TAIL_BUDGET_RATIO, RECENT_TAIL_MAX_TOKENS, RECENT_TAIL_MIN_TOKENS,
    RECENT_TAIL_THRESHOLD_RATIO, RECENT_TURNS_TO_KEEP, SINGLE_OUTPUT_MAX_FRACTION,
    SUBAGENT_BATCH_MARKER, SUMMARY_OUTPUT_MAX_TOKENS, TURN_DIGEST_MIN_TOKENS,
};

use budgets::{
    budget_truncation_marker_room, ASSISTANT_SUMMARIZED_MARKER, BUDGET_TRUNCATED_MARKER,
    COLLAPSED_SUMMARY_MARKER, HARD_TRIMMED_MARKER, MAX_COMPACTION_RECORDS, META_SUMMARY_MARKER,
    MICROCOMPACT_HARD_MAX, MICROCOMPACT_SKIP_THRESHOLD, MICROCOMPACT_SOFT_HEAD,
    MICROCOMPACT_SOFT_TAIL, PRUNE_PROTECTED_TOOLS, SOFT_TRIMMED_MARKER, TOOL_COMPACTED_MARKER,
};

mod checkpoint;
mod compaction;
mod digest;
mod instructions;
pub(crate) mod project_context_cache;
mod prompt;
pub(crate) mod prompt_sections;
mod token_budget;

pub use checkpoint::CheckpointManager;
pub use compaction::{
    cap_tool_output_for_history, content_char_boundary, count_images_by_type,
    emergency_strip_large_images, emergency_strip_large_images_with_options,
    emergency_truncate_tool_result, emergency_truncate_tool_results,
    emergency_truncate_tool_results_default, guard_context_overflow, hard_cap_tool_output,
    hard_compact_with_binary_decrease, is_request_payload_too_large_error, safe_compaction_cutoff,
    tail_str_boundary, truncate_str_boundary, truncate_with_head_tail, ImageTypeCounts,
    TOOL_OUTPUT_HARD_MAX_BYTES, TOOL_OUTPUT_HARD_MAX_LINES,
};
pub use instructions::{
    generate_init_instructions, load_project_instructions, load_project_instructions_with_cwd,
};
pub use project_context_cache::{
    clear_project_context_cache, invalidate_project_context, load_project_instructions_cached,
    register_reload_hook,
};
pub use prompt::{MessageSource, PromptBuilder, PromptMessage};
pub use token_budget::TokenBudget;

use compaction::*;
use digest::*;
#[cfg(test)]
use prompt_sections::DEFAULT_SYSTEM_PROMPT;

#[cfg(test)]
mod tests;

// =============================================================================
// 上下文管理器
// =============================================================================

/// 上下文管理器
///
/// 负责管理整个会话的上下文状态，包括：
/// - Prompt 构建
/// - Token 预算追踪
/// - 上下文压缩触发
/// - 提示词缓存管理
/// - 自动压缩（当上下文使用达到阈值时）
pub struct ContextManager {
    /// Prompt 构建器
    builder: PromptBuilder,

    /// 压缩后的对话摘要（当前 turn 层摘要）
    pub compacted_summary: Option<String>,

    /// 压缩次数
    pub compaction_count: usize,

    /// 上次压缩完成时的 token 水位（压缩冷却闸门用，仅任务级运行时状态，不持久化）。
    /// 距上次压缩新增内容不足阈值 20%（[`COMPACTION_COOLDOWN_DELTA_RATIO`]）时不再
    /// 发起 LLM 压缩，只走 4 层确定性管线，防止"压缩后水位仍在再触发线 → 立刻再压"
    /// 的空转循环。
    tokens_at_last_compaction: usize,

    /// 无效熔断：若某次压缩后水位仍 ≥70% 阈值（[`COMPACTION_INEFFECTIVE_RATIO`]），
    /// 说明 LLM 压缩对本任务无效，后续一律走确定性裁剪，不再重复烧一次 LLM 调用。
    llm_compaction_disabled: bool,

    /// 压缩记录（每次压缩一条，随 `ContextSnapshot` 落盘供审计与恢复）
    compaction_records: Vec<CompactionRecord>,

    /// 最近一次压缩保留段的原始 `ChatMessage`（含 `tool_calls` / `tool_call_id`）。
    ///
    /// `PromptMessage` 不携带工具配对字段，若从 builder 反向重建保留段，
    /// `assistant(tool_calls)` 与 `tool` 结果都会退化为普通文本。此处保存原始
    /// 消息，供 [`ContextManager::compacted_messages`] 无损还原配对。
    compacted_keep: Vec<ChatMessage>,

    /// 自动压缩阈值（0.0-1.0，默认 0.92）
    auto_compact_threshold: f64,

    /// 分层摘要树：turn 层摘要列表（多层级上下文压缩）
    ///
    /// 每次压缩生成一个 turn-level summary，存入此列表。
    /// 当列表达到 `session_summary_threshold` 时，合并为 session-level summary。
    summary_hierarchy: Vec<String>,

    /// Session 层摘要（高层语义骨架）
    ///
    /// 由多个 turn-level summaries 合并而成，保留长任务的高层语义。
    /// 在 `compacted_messages()` 中注入顶部，防止多次压缩后高层语义丢失。
    pub session_summary: Option<String>,

    /// 触发 session 层摘要合并的 turn 摘要数量阈值
    session_summary_threshold: usize,

    /// 当前会话 ID（可选，用于压缩事件追踪）
    ///
    /// 由 AgentLoop 在设置 session_id 时同步设置。
    /// 未设置时压缩事件归到 "__default__" bucket。
    pub session_id: Option<String>,

    /// 当前任务的权威目标（由 AgentLoop 在 run/run_single 入口捕获并同步）。
    ///
    /// 注入 LLM 压缩提示词，强制摘要保留"原始任务目标"，
    /// 避免压缩后模型把 few-shot 示例 / 项目上下文（SINOCODE.md）误当任务，
    /// 输出与任务无关的总结（用户报告的"压缩后立即结束任务"）。
    task_goal: Option<String>,

    /// 预生成轮次摘要存储（惰性增量折叠 + 积极预生成混合方案）
    ///
    /// 任务轮完成后在后台生成缓存对齐的轮次摘要存入此处备用（不注入消息流）；
    /// 压缩触发时优先拼装「预生成摘要 + verbatim tail」，常见情况下无需
    /// 再发起大摘要调用。Arc<Mutex> 共享给后台 tokio 任务回填结果。
    prepared_digests: Arc<Mutex<PreparedDigestStore>>,
}

/// 压缩结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionResult {
    /// 压缩前的 Token 数
    pub tokens_before: usize,
    /// 压缩后的 Token 数
    pub tokens_after: usize,
    /// 节省的 Token 数
    pub tokens_saved: usize,
    /// 保存到长期记忆的信息
    pub saved_to_memory: Vec<String>,
    /// 压缩的对话轮数
    pub rounds_compacted: usize,
}

/// 4 层压缩管线的执行结果
///
/// 对标 compaction pipeline，记录每层压缩的效果。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineCompactionResult {
    /// 第 1 层：工具结果截断节省的字符数
    pub tool_result_truncated: usize,
    /// 第 2 层：是否执行了历史消息裁剪
    pub snip_compacted: bool,
    /// 第 3 层：微压缩节省的字符数
    pub microcompact_saved: usize,
    /// 第 4 层：是否触发了 LLM 自动摘要
    pub llm_compacted: bool,
    /// 压缩后的文本摘要（用于质量验证）
    pub summary: Option<String>,
    /// 第 2 层裁剪实际移除的 user/assistant 原始消息（供 UI 上滚归档）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archived: Vec<ChatMessage>,
}

/// v1.0.394：确定性上下文天花板裁剪报告
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CeilingEnforceReport {
    /// 整段丢弃的消息数
    pub dropped_messages: usize,
    /// 被截断/降级的消息数
    pub truncated_messages: usize,
}

// =============================================================================
// 预生成轮次摘要（惰性增量折叠 + 积极预生成的混合方案）
// =============================================================================

/// 预生成的轮次摘要
///
/// 任务轮完成后在**后台**生成的缓存对齐摘要，存入 ContextManager 备用
/// （不注入消息流）。压缩触发时直接拼装「预生成摘要 + verbatim tail」，
/// 常见情况下无需再发起大摘要调用。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TurnDigest {
    /// 摘要正文（七段式简报）
    pub summary: String,
    /// 覆盖到的非 system 消息水位线（按非 system 消息计数）
    pub covered_upto: usize,
    /// 生成时该区段的估算 token（用于经济性统计）
    pub source_tokens: usize,
    /// 生成时间（Unix 毫秒）
    pub created_at_ms: i64,
}

/// 预生成摘要存储（后台任务写入，压缩路径读取）
///
/// Arc<Mutex> 共享给后台 tokio 任务，任务完成后回填摘要与水位线。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PreparedDigestStore {
    /// 已完成的预生成摘要（按时间序）
    pub digests: Vec<TurnDigest>,
    /// 已被预生成摘要覆盖的非 system 消息水位线
    pub digested_upto: usize,
    /// 水位线处消息的签名（防消息列表被重建/截断后水位线错位）
    #[serde(default)]
    pub watermark_signature: u64,
    /// 是否有后台生成任务进行中（防并发重复生成）
    pub generating: bool,
}

/// 计算消息签名（role + 内容头部），用于校验预生成摘要水位线仍然指向同一消息
fn message_signature(m: &ChatMessage) -> u64 {
    let mut h = DefaultHasher::new();
    m.role.hash(&mut h);
    let text = m.content.as_text();
    text.chars().take(512).for_each(|c| c.hash(&mut h));
    if let Some(id) = &m.tool_call_id {
        id.hash(&mut h);
    }
    h.finish()
}

/// 估算一条消息的 token 数（含 tool_calls 结构开销，快速近似）
fn estimate_message_tokens_approx(m: &ChatMessage) -> usize {
    let content = m.content.as_text();
    let mut t = approx_tokens_from_chars(content.len());
    if let Some(ref tcs) = m.tool_calls {
        for tc in tcs {
            t += approx_tokens_from_chars(tc.function.arguments.len()) + 16;
        }
    }
    t + 8 // role 元数据开销
}

// =============================================================================
// 上下文快照（用于持久化）
// =============================================================================

/// 一条压缩记录（一等会话条目，随 `ContextSnapshot` 落盘）。
///
/// 对标 Pi 的 `CompactionEntry`（summary / firstKeptEntryId / tokensBefore），
/// 但不引入条目树：SinoCode 的消息仍是数组，本记录用「保留段在压缩输入中的
/// 起始下标」与摘要一起落盘，使压缩边界可审计、可追溯，而不是只留一条
/// 无法定位压缩范围的 `system` 摘要消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionRecord {
    /// 本次压缩产出的摘要正文（不含信封与恢复指令）
    pub summary: String,
    /// 保留段在压缩输入（非 system 消息）中的起始下标；
    /// 等价于 Pi 的 firstKeptEntryId 的可寻址锚点（按消息位置索引）
    pub first_kept_index: usize,
    /// 压缩前输入消息总数（含 system）
    pub messages_before: usize,
    /// 压缩后消息总数（含 system、摘要与保留段）
    pub messages_after: usize,
    /// 压缩前估算 token（无精确计量时用估算值）
    pub tokens_before: Option<usize>,
    /// 压缩方式："llm"（语义摘要）或 "rule"（确定性规则摘要）
    pub mode: String,
    /// 压缩完成时间戳（Unix 毫秒）
    pub timestamp_ms: i64,
}

/// 上下文快照 - 保存 ContextManager 的关键状态，用于会话持久化和恢复
///
/// 当软件关闭时，保存当前会话的上下文快照；当软件重新打开时，
/// 读取并恢复上下文状态，确保上下文压缩信息不会丢失。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextSnapshot {
    /// 压缩后的对话摘要（当前 turn 层摘要）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_summary: Option<String>,

    /// 压缩次数
    #[serde(default)]
    pub compaction_count: usize,

    /// 压缩记录（一等条目：摘要 + 保留段起点 + 压缩前后水位）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compactions: Vec<CompactionRecord>,

    /// 分层摘要树：turn 层摘要列表
    #[serde(default)]
    pub summary_hierarchy: Vec<String>,

    /// Session 层摘要（高层语义骨架）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_summary: Option<String>,

    /// 触发 session 层摘要合并的 turn 摘要数量阈值
    #[serde(default)]
    pub session_summary_threshold: usize,

    /// 自动压缩阈值（0.0-1.0）
    #[serde(default)]
    pub auto_compact_threshold: f64,

    /// 预生成轮次摘要（P0-2：任务轮完成后后台生成，压缩时备用）
    #[serde(default)]
    pub prepared_digests: Vec<TurnDigest>,

    /// 预生成摘要覆盖的非 system 消息水位线
    #[serde(default)]
    pub digested_upto: usize,

    /// 最近更新时间戳（Unix 毫秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

impl ContextSnapshot {
    /// 从 ContextManager 创建快照
    pub fn from_manager(manager: &ContextManager) -> Self {
        let (digests, digested_upto) = manager
            .prepared_digests
            .lock()
            .map(|s| (s.digests.clone(), s.digested_upto))
            .unwrap_or_default();
        Self {
            compacted_summary: manager.compacted_summary.clone(),
            compaction_count: manager.compaction_count,
            compactions: manager.compaction_records.clone(),
            summary_hierarchy: manager.summary_hierarchy.clone(),
            session_summary: manager.session_summary.clone(),
            session_summary_threshold: manager.session_summary_threshold,
            auto_compact_threshold: manager.auto_compact_threshold,
            prepared_digests: digests,
            digested_upto,
            updated_at: Some(Utc::now().timestamp_millis()),
        }
    }

    /// 应用快照到 ContextManager（除了 builder 之外的所有字段）
    pub fn apply_to(&self, manager: &mut ContextManager) {
        if let Some(summary) = &self.compacted_summary {
            manager.compacted_summary = Some(summary.clone());
        }
        manager.compaction_count = self.compaction_count;
        manager.compaction_records = self.compactions.clone();
        manager.summary_hierarchy = self.summary_hierarchy.clone();
        if let Some(summary) = &self.session_summary {
            manager.session_summary = Some(summary.clone());
        }
        manager.session_summary_threshold = if self.session_summary_threshold > 0 {
            self.session_summary_threshold
        } else {
            3
        };
        manager.auto_compact_threshold = if self.auto_compact_threshold > 0.0 {
            self.auto_compact_threshold.clamp(0.5, 0.99)
        } else {
            0.92
        };
        // 恢复预生成轮次摘要（水位线签名置 0：恢复后消息列表若与快照时
        // 一致则首次校验自动补齐签名，否则校验失败自动重置，安全兜底）
        if let Ok(mut store) = manager.prepared_digests.lock() {
            store.digests = self.prepared_digests.clone();
            store.digested_upto = self.digested_upto;
            store.watermark_signature = 0;
            store.generating = false;
        }

        // 跨轮恢复必须把摘要重新写回 builder。
        //
        // `step_build_prompt` 每轮会 drain 掉开头的 system 消息（防重复注入），
        // 而摘要信封恰好就是一条 system 条目；若只在字段上恢复 `compacted_summary`
        // 而不重建 builder，摘要就再也进不了 prompt —— 前端每轮新建引擎
        // （GUI/TUI）或在轮间重建（REPL `/model`）时，压缩语义会静默丢失。
        manager.reinject_summary_envelope();
    }
}

impl ContextManager {
    /// 创建新的上下文管理器
    pub fn new(budget: TokenBudget, compaction_threshold: usize) -> Self {
        Self {
            builder: PromptBuilder::new(budget, compaction_threshold),
            compacted_summary: None,
            compaction_count: 0,
            tokens_at_last_compaction: 0,
            llm_compaction_disabled: false,
            compaction_records: Vec::new(),
            compacted_keep: Vec::new(),
            auto_compact_threshold: 0.92,
            summary_hierarchy: Vec::new(),
            session_summary: None,
            session_summary_threshold: 5,
            session_id: None,
            task_goal: None,
            prepared_digests: Arc::new(Mutex::new(PreparedDigestStore::default())),
        }
    }

    /// 设置会话 ID（用于压缩事件追踪）
    pub fn set_session_id(&mut self, session_id: impl Into<String>) {
        self.session_id = Some(session_id.into());
    }

    /// 设置当前任务的权威目标（供 LLM 压缩提示词保留任务目标）
    pub fn set_task_goal(&mut self, goal: impl Into<String>) {
        self.task_goal = Some(goal.into());
    }

    /// 获取预生成摘要存储的共享句柄（后台任务 / 诊断用）
    pub fn prepared_digests_store(&self) -> Arc<Mutex<PreparedDigestStore>> {
        self.prepared_digests.clone()
    }

    /// 重置预生成摘要（每次压缩消费后调用：消息列表被重建，水位线失效）
    fn reset_prepared_digests(&self) {
        if let Ok(mut store) = self.prepared_digests.lock() {
            store.digests.clear();
            store.digested_upto = 0;
            store.watermark_signature = 0;
        }
    }

    /// 校验并修复预生成摘要水位线：若消息列表被重建/截断导致签名不匹配，重置存储。
    /// 返回校验后的（有效性, 水位线）。
    fn validate_digest_watermark(
        &self,
        store: &mut PreparedDigestStore,
        non_system: &[&ChatMessage],
    ) -> (bool, usize) {
        if store.digests.is_empty() {
            return (false, 0);
        }
        let w = store.digested_upto.min(non_system.len());
        if w == 0 {
            store.digests.clear();
            store.digested_upto = 0;
            store.watermark_signature = 0;
            return (false, 0);
        }
        let sig = message_signature(non_system[w - 1]);
        if store.watermark_signature != 0 && store.watermark_signature != sig {
            debug!("预生成摘要水位线签名不匹配（消息列表已变化），重置预生成摘要");
            store.digests.clear();
            store.digested_upto = 0;
            store.watermark_signature = 0;
            return (false, 0);
        }
        (true, w)
    }

    /// P0-2：任务轮完成后，后台预生成缓存对齐的轮次摘要
    ///
    /// 混合方案（惰性增量折叠 + 积极预生成）：
    /// - 阈值门控：自上次摘要水位线以来新增的消息估算 token ≥ TURN_DIGEST_MIN_TOKENS
    ///   才发起后台调用（短对话轮直接跳过，控制成本）；
    /// - 缓存对齐：摘要请求 = 当前对话前缀原样重放 + 追加摘要指令，
    ///   该前缀同时也是下一条主请求的前缀，后台调用命中 KV 缓存，边际成本很低；
    /// - 结果存入 prepared_digests 备用（不注入消息流）。
    ///
    /// 注意（v1.0.503）：本方法当前**未接入生产路径**——唯一消费方
    /// `assemble_prepared_digest_summary` 仍是 `#[cfg(test)]`，生产压缩只走 LLM
    /// 管线。恢复调用前必须先让生产压缩消费预生成摘要，否则每次调用都是对完整
    /// 前缀的无谓重放（实测占用约 20 万未命中 token/日）。
    pub fn spawn_turn_digest_if_worthwhile(
        &self,
        messages: &[ChatMessage],
        provider: Arc<dyn ModelProvider>,
        model: String,
        tools: Option<Vec<ToolDefinition>>,
    ) {
        let non_system: Vec<&ChatMessage> =
            messages.iter().filter(|m| m.role != "system").collect();
        if non_system.is_empty() {
            return;
        }
        let mut store = match self.prepared_digests.lock() {
            Ok(s) => s,
            Err(_) => return,
        };
        if store.generating {
            return; // 已有后台任务进行中，防并发重复生成
        }
        let (_, w) = self.validate_digest_watermark(&mut store, &non_system);
        let start = w;
        if start >= non_system.len() {
            return;
        }
        // 阈值门控：新增区段估算 token 不足则跳过
        let seg_tokens: usize = non_system[start..]
            .iter()
            .map(|m| estimate_message_tokens_approx(m))
            .sum();
        if seg_tokens < TURN_DIGEST_MIN_TOKENS {
            return;
        }
        store.generating = true;
        let covered_upto = non_system.len();
        let watermark_signature = message_signature(non_system[covered_upto - 1]);
        drop(store);

        let store = self.prepared_digests.clone();
        let prefix: Vec<ChatMessage> = messages.to_vec();
        let capacity = self.builder.budget().total_capacity;
        tokio::spawn(async move {
            let result =
                generate_turn_digest(&prefix, provider, &model, capacity, tools.as_deref()).await;
            let mut store = match store.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            store.generating = false;
            match result {
                Ok(summary) if !summary.trim().is_empty() => {
                    info!(
                        "预生成轮次摘要完成：覆盖 {} 条非系统消息（约 {} token）",
                        covered_upto, seg_tokens
                    );
                    store.digests.push(TurnDigest {
                        summary,
                        covered_upto,
                        source_tokens: seg_tokens,
                        created_at_ms: Utc::now().timestamp_millis(),
                    });
                    store.digested_upto = covered_upto;
                    store.watermark_signature = watermark_signature;
                }
                Ok(_) => debug!("预生成轮次摘要返回空内容，丢弃"),
                Err(e) => warn!("预生成轮次摘要生成失败（忽略，压缩时回退 LLM 摘要）: {}", e),
            }
        });
    }

    /// 获取压缩次数
    pub fn compaction_count(&self) -> usize {
        self.compaction_count
    }

    /// 压缩冷却 / 无效熔断闸门：本次是否允许发起 LLM 压缩。
    ///
    /// - 已熔断（`llm_compaction_disabled`）→ 一律拒绝；
    /// - 距上次压缩新增内容不足阈值 20% → 拒绝（只走 4 层确定性管线），
    ///   防止"压缩后水位仍在再触发线 → 立刻再压"的空转循环；
    /// - 尚未压缩过（`tokens_at_last_compaction == 0`）→ 放行首次压缩。
    pub fn llm_compaction_allowed(&self, estimated: usize, threshold: usize) -> bool {
        if self.llm_compaction_disabled {
            return false;
        }
        if self.tokens_at_last_compaction == 0 || threshold == 0 {
            return true;
        }
        let required_delta = threshold * COMPACTION_COOLDOWN_DELTA_RATIO / 100;
        estimated.saturating_sub(self.tokens_at_last_compaction) >= required_delta
    }

    /// 压缩完成后回填水位；若压缩后水位仍 ≥70% 阈值则触发无效熔断。
    pub fn record_compaction_outcome(&mut self, post_tokens: usize, threshold: usize) {
        self.tokens_at_last_compaction = post_tokens;
        if threshold > 0 && post_tokens >= threshold * COMPACTION_INEFFECTIVE_RATIO / 100 {
            self.llm_compaction_disabled = true;
            warn!(
                "压缩后水位 {} 仍 ≥ {}% 阈值 {}，触发无效熔断：本任务后续只走确定性裁剪",
                post_tokens, COMPACTION_INEFFECTIVE_RATIO, threshold
            );
        }
    }

    /// P1（v1.0.618）：按 provider/model 精确解析压缩策略（对标 DSH `modelPolicies`）。
    ///
    /// `policies` 为 `AgentLoopConfig.compaction_model_policies`；`provider` / `model`
    /// 为当前路由。匹配规则：`provider` 与 `model` 同时精确匹配（忽略大小写）。
    /// 命中时返回 `Some(policy)`，未命中返回 `None`（调用方沿用全局默认）。
    pub fn resolve_model_compaction_policy<'a>(
        policies: &'a [crate::agent::ModelCompactionPolicy],
        provider: &str,
        model: &str,
    ) -> Option<&'a crate::agent::ModelCompactionPolicy> {
        let provider_lower = provider.to_ascii_lowercase();
        let model_lower = model.to_ascii_lowercase();
        policies.iter().find(|p| {
            p.provider.to_ascii_lowercase() == provider_lower
                && p.model.to_ascii_lowercase() == model_lower
        })
    }

    /// P1（v1.0.618）：解析摘要路由模型（对标 DSH `summarizationProvider` 跟随行为）。
    ///
    /// 优先级：
    /// 1. 显式配置 `compaction_summarization_model`（provider/model）；
    /// 2. 最近一条 assistant 消息的来源模型（`last_assistant_model`）；
    /// 3. 当前 provider 默认模型（`current_model`）。
    ///
    /// 返回 (provider, model) 元组。`last_assistant_model` 为 `None` 时跳过第 2 级。
    pub fn resolve_summarization_target(
        configured: Option<&str>,
        last_assistant_model: Option<&str>,
        current_model: &str,
    ) -> (String, String) {
        // 解析 "provider/model" 字符串（与 auto_select_models 条目同形态）
        let parse = |s: &str| -> (String, String) {
            match s.find('/') {
                Some(pos) => (s[..pos].to_string(), s[pos + 1..].to_string()),
                None => (String::new(), s.to_string()),
            }
        };
        if let Some(c) = configured {
            let (p, m) = parse(c);
            if !m.is_empty() {
                return (p, m);
            }
        }
        if let Some(a) = last_assistant_model {
            let (p, m) = parse(a);
            if !m.is_empty() {
                return (p, m);
            }
        }
        let (p, m) = parse(current_model);
        (p, m)
    }

    /// 获取分层摘要树长度
    pub fn summary_hierarchy_len(&self) -> usize {
        self.summary_hierarchy.len()
    }

    /// 获取压缩摘要
    pub fn compacted_summary(&self) -> Option<&str> {
        self.compacted_summary.as_deref()
    }

    /// 判断一条消息文本是不是压缩摘要信封（`[已压缩历史摘要]` 等）。
    ///
    /// 这就是「压缩摘要正文」进入消息流时的唯一标识，压缩过滤、跨轮重注入、
    /// 前端历史回灌都必须用同一口径，否则一处保留、一处丢弃会造成摘要静默丢失。
    pub fn is_compaction_summary_envelope(text: &str) -> bool {
        // 必须按**前缀**判定：信封永远以标记开头（`summary_envelope_content`
        // 构造、`extract_summary_body` 按首行剥离）。旧实现用 `contains`
        // 会把「Tier1 系统提示 + 历史信封」合并后的整块消息也判成信封——
        // `rehydrate_compaction_state_from_history` 会把它当摘要剥走，
        // `clear_compaction_state` 也会连带删除系统提示。
        text.starts_with("[已压缩历史摘要]")
            || text.starts_with("[会话摘要]")
            || text.starts_with("[压缩的对话摘要]")
    }

    /// 从摘要信封文本里取出摘要正文（去掉标记与尾部恢复指令）。
    ///
    /// 用于「历史里有信封、但 ContextManager 的字段是空的」场景：前端恢复历史
    /// （GUI/TUI 每轮新建引擎）时，摘要只以一条 system 消息存在于历史中，
    /// 必须反向提炼回 `compacted_summary`，否则下一轮构建 prompt 会把它 drain 掉。
    pub fn extract_summary_body(text: &str) -> Option<String> {
        if !Self::is_compaction_summary_envelope(text) {
            return None;
        }
        // 去掉首行标记（`[已压缩历史摘要]` / `[会话摘要]` / `[压缩的对话摘要]`）。
        // 标记行仅在首行；若首行没有换行（单行信封），正文从标记之后开始。
        let body = match text.find('\n') {
            Some(pos) => &text[pos + 1..],
            None => {
                let marker_end = text.find(']').map(|p| p + 1).unwrap_or(text.len());
                &text[marker_end..]
            }
        };
        // 去掉尾部恢复指令：用 rfind 定位恢复指令独有的措辞，且从该句所在
        // 段落的段首（"（以上为..." 的括号处）截断。用 rfind 而非 find，
        // 避免摘要正文里恰好出现"（以上为"时被提前截断。
        let cut = body
            .rfind("以下紧跟的为保留的最近原始对话")
            .map(|p| body[..p].rfind('（').unwrap_or(p))
            .or_else(|| body.rfind("（以上为已压缩的历史"))
            .unwrap_or(body.len());
        let summary = body[..cut].trim();
        (!summary.is_empty()).then(|| summary.to_string())
    }

    /// builder 中是否已有压缩摘要信封。
    pub fn has_summary_envelope(&self) -> bool {
        self.builder
            .messages
            .iter()
            .any(|m| Self::is_compaction_summary_envelope(&m.content))
    }

    /// 构造摘要信封的完整 system 内容（含恢复指令）。
    ///
    /// 与 `finalize_llm_compaction` / `compact` 里内联的文案保持一致，避免
    /// 「恢复后重注入」与「刚压缩时写入」两条路径出现措辞漂移。
    pub fn summary_envelope_content(summary: &str, aggressive_directive: bool) -> String {
        if aggressive_directive {
            format!(
                "[已压缩历史摘要]\n{}\n\n（以上为已压缩的历史对话精要。以下紧跟的为保留的最近原始对话，请结合两者继续当前任务，不要因摘要在前面而认为上下文已丢失，也不要重复询问已交代过的需求。\n\n**重要指令**：上下文压缩已完成，你必须继续执行之前的任务，**禁止使用 ask_user 工具**来询问用户选择技能、确认方案等，除非遇到真正需要用户决策的阻塞性问题（如缺少必要的凭据或权限）。）",
                summary
            )
        } else {
            format!(
                "[已压缩历史摘要]\n{}\n\n（以上为已压缩的历史对话精要。以下紧跟的为保留的最近原始对话，请结合两者继续当前任务，不要重复询问已交代过的需求。）",
                summary
            )
        }
    }

    /// 获取压缩记录（一等条目：摘要 + 保留段起点 + 压缩前后水位）
    pub fn compaction_records(&self) -> &[CompactionRecord] {
        &self.compaction_records
    }

    /// 追加一条压缩记录（保留最近 [`MAX_COMPACTION_RECORDS`] 条）
    fn push_compaction_record(&mut self, record: CompactionRecord) {
        self.compaction_records.push(record);
        if self.compaction_records.len() > MAX_COMPACTION_RECORDS {
            self.compaction_records.remove(0);
        }
    }

    /// 获取 Session 层摘要
    pub fn session_summary(&self) -> Option<&str> {
        self.session_summary.as_deref()
    }

    /// 获取分层摘要树
    pub fn summary_hierarchy(&self) -> &[String] {
        &self.summary_hierarchy
    }

    /// 获取 Prompt 构建器的可变引用
    pub fn builder_mut(&mut self) -> &mut PromptBuilder {
        &mut self.builder
    }

    /// 获取 Prompt 构建器的只读引用
    pub fn builder(&self) -> &PromptBuilder {
        &self.builder
    }

    /// 把当前 `compacted_summary` 重新写回 builder（幂等）。
    ///
    /// 两条路径需要它：
    /// 1. `ContextSnapshot::apply_to` —— 跨轮/跨进程恢复，builder 是新建的空壳；
    /// 2. 前端把「压缩后的消息历史」重新 `set_messages` 时，历史里可能只剩
    ///    摘要信封文本而没有 builder 条目。
    ///
    /// 幂等性由「builder 中是否已有摘要信封」决定：已有就替换（摘要内容可能
    /// 随再次压缩更新），没有就插入到 system 段最前（priority=1，与压缩写入
    /// 时一致）。不会重复追加，避免把摘要 echoe 成多条。
    pub fn reinject_summary_envelope(&mut self) {
        let Some(summary) = self.compacted_summary.clone() else {
            return;
        };
        if summary.trim().is_empty() {
            return;
        }
        let content = Self::summary_envelope_content(&summary, false);

        // 已有信封 → 原地替换正文（保留其 priority/source），不新增条目
        if let Some(pos) = self
            .builder
            .messages
            .iter()
            .position(|m| Self::is_compaction_summary_envelope(&m.content))
        {
            if self.builder.messages[pos].content != content {
                // 预算修正：先扣旧、再记新，避免反复替换把 used 累加歪
                let old_tokens = TokenCounter::count_tokens(&self.builder.messages[pos].content);
                self.builder.budget.used = self.builder.budget.used.saturating_sub(old_tokens);
                let new_tokens = TokenCounter::count_tokens(&content);
                self.builder.budget.used += new_tokens;
                self.builder.messages[pos].content = content;
            }
            return;
        }

        let tokens = TokenCounter::count_tokens(&content);
        self.builder.budget.used += tokens;
        self.builder.messages.push(PromptMessage {
            role: "system".to_string(),
            content,
            source: MessageSource::System,
            priority: 1,
        });
    }

    /// 获取 Token 使用量
    pub fn token_usage(&self) -> usize {
        self.builder.token_usage()
    }

    /// 获取 Token 预算引用
    pub fn budget(&self) -> &TokenBudget {
        self.builder.budget()
    }

    /// 从已有消息列表重建 token 使用量
    ///
    /// 会话恢复时调用：遍历消息历史，估算已占用的 token 数，
    /// 防止恢复后 ContextManager 误以为上下文为空而导致重复压缩或超限。
    ///
    /// 注意：此方法为粗略估算，仅计入消息文本内容，
    /// 不含 system prompt / tools 定义等固定开销（这些会在下次构建 prompt 时重新累加）。
    pub fn rebuild_usage_from_messages(
        &mut self,
        messages: &[sinocode_models::types::ChatMessage],
    ) {
        // 先重置 used，再累加每条消息的估算值
        self.builder.budget.used = 0;
        for msg in messages {
            let text = msg.content.as_text();
            let mut tokens = TokenCounter::count_tokens(&text);
            // 每条消息额外计入角色标记和分隔符的开销（约 4 token）
            tokens += 4;
            // R2.3d: 累加 assistant 消息的 tool_calls 参数 token
            // 会话恢复后若不计算 tool_calls，会严重低估 token 使用量，
            // 导致 needs_compaction() 返回 false，下一轮推理超出上下文窗口
            if let Some(ref tool_calls) = msg.tool_calls {
                for tc in tool_calls {
                    tokens += TokenCounter::count_tokens(&tc.function.name);
                    tokens += TokenCounter::count_tokens(&tc.function.arguments);
                    tokens += 8; // JSON 结构开销（id/type/function 字段名）
                }
            }
            self.builder.budget.used += tokens;
        }
        tracing::debug!(
            "从 {} 条消息重建 token 使用量: {} tokens",
            messages.len(),
            self.builder.budget.used
        );
    }

    /// 检查是否需要压缩
    pub fn needs_compaction(&self) -> bool {
        self.builder.needs_compaction()
    }

    /// 基于实际消息列表估算 Token 并判断是否需要压缩
    ///
    /// 修复：Agent 循环直接向 `self.messages` 追加消息，`budget.used` 仅在
    /// 会话恢复/压缩时重建，导致 `needs_compaction`/`should_auto_compact`
    /// 基于过期数据永不触发。此方法直接基于实际消息估算，确保压缩正常触发。
    ///
    /// 压缩阈值唯一取自用户设置的 `compaction_threshold`（经 AgentLoopConfig
    /// 传入）。此前附加的 `usage_ratio >= auto_compact_threshold`（0.92 × 模型
    /// 硬编码窗口）属于"另外设置"，无视用户配置，导致压缩过早、过于频繁——
    /// 已移除，仅以配置阈值为准。
    pub fn needs_compaction_for_messages(&self, messages: &[ChatMessage]) -> bool {
        let estimated = Self::estimate_messages_tokens(messages);
        estimated > self.builder.compaction_threshold()
    }

    /// 估算消息列表的 Token 数（公开包装 estimate_messages_tokens）
    pub fn estimate_tokens_for(&self, messages: &[ChatMessage]) -> usize {
        Self::estimate_messages_tokens(messages)
    }

    /// v1.0.394：确定性上下文天花板（零 LLM 调用）。
    ///
    /// 背景：今晚会话实测 46 分钟内 22 次 LLM 压缩，压缩后水位仍达阈值的
    /// 79%-120%（摘要 32K 预算 + 30K 尾部 + 每压一次注入一条含完整摘要的
    /// 续行消息），下一轮立刻再触发——压缩不仅没腾出空间，反而越压越满，
    /// 最终 prompt 涨到 240K token 触发路由超时、会话被用户中断。
    ///
    /// 本函数保证「无论单条消息多大、LLM 摘要是否听话」，消息列表都能被
    /// 确定性地压到 `ceiling_tokens` 以下，逐级加力：
    /// 1. 工具/工具结果消息按 3000→1000→300 字符三级收缩；
    /// 2. 移除 assistant 自产 `<summary-start>` 进度摘要块；
    /// 3. 其余非系统非用户消息压到 1500 字符；
    /// 4. 从最旧消息开始丢弃（保留首个用户任务目标与最后 2 条消息），
    ///    丢弃后修复孤立 tool 消息（降级 user 占位，防 API 400）。
    ///
    /// 调用点：① 每次压缩后强制达标（目标=阈值 60%）；② 压缩冷却/无效
    /// 闸门关闭时的窗口保护；③ 4 层管线第 4 层的 LLM 抑制兜底。
    pub fn enforce_context_ceiling(
        messages: &mut Vec<ChatMessage>,
        ceiling_tokens: usize,
    ) -> CeilingEnforceReport {
        let mut report = CeilingEnforceReport::default();
        if ceiling_tokens == 0 {
            return report;
        }

        // ── 阶段 3 重定义：单次压缩操作内的「按消息 token 记账」──
        //
        // 旧实现每级收紧前后都调 `estimate_messages_tokens`（全量词法扫描），
        // 本函数最多 6+ 次 O(总字节) 扫描。这里建一张与 messages 平行的
        // `tokens` 表，只在某条消息真的被改写/丢弃时重算那一条并更新 total，
        // 每级达标判定从 O(n) 降为 O(1)。缓存作用域严格限于本次调用：
        // 不跨轮、不受 `observe_actual_tokens` 校准漂移影响、不进 ChatMessage，
        // 因此没有阶段 2b/3 原本担心的失效与序列化兼容问题。
        let mut tokens: Vec<usize> = messages
            .iter()
            .map(Self::estimate_one_message_tokens)
            .collect();
        let mut total: usize = tokens.iter().sum();
        if total <= ceiling_tokens {
            return report;
        }

        /// 改写一条消息后同步刷新表项与总量（唯一改法，避免漏更新）。
        /// 只借用被改写的那条消息，避免与外层 `iter_mut()` 冲突。
        fn refresh(msg: &ChatMessage, tokens: &mut [usize], total: &mut usize, idx: usize) {
            let next = ContextManager::estimate_one_message_tokens(msg);
            *total = total.saturating_sub(tokens[idx]).saturating_add(next);
            tokens[idx] = next;
        }

        let is_tool_like = |m: &ChatMessage| -> bool {
            m.role == "tool" || m.content.as_text().starts_with("[工具结果]")
        };

        // ── 第 1 级：工具结果 3000 → 1000 → 300 字符递进收缩 ──
        for &cap in &[3_000usize, 1_000, 300] {
            if total <= ceiling_tokens {
                return report;
            }
            for (i, m) in messages.iter_mut().enumerate() {
                if !is_tool_like(m) {
                    continue;
                }
                let text = m.content.as_text();
                if text.chars().count() > cap {
                    m.content = sinocode_models::types::MessageContent::text(
                        Self::cap_serialized_text(&text, cap),
                    );
                    report.truncated_messages += 1;
                    refresh(m, &mut tokens, &mut total, i);
                }
            }
        }

        if total <= ceiling_tokens {
            return report;
        }

        // ── 第 2 级：移除 assistant 自产进度摘要块 ──
        for (i, m) in messages.iter_mut().enumerate() {
            if m.role != "assistant" {
                continue;
            }
            let text = m.content.as_text();
            if text.contains("<summary-start>") {
                let stripped = Self::strip_self_summary_blocks(&text);
                if stripped != text {
                    m.content = sinocode_models::types::MessageContent::text(stripped);
                    report.truncated_messages += 1;
                    refresh(m, &mut tokens, &mut total, i);
                }
            }
        }

        if total <= ceiling_tokens {
            return report;
        }

        // ── 第 3 级：其余非系统非用户消息统一 1500 字符 ──
        for (i, m) in messages.iter_mut().enumerate() {
            if m.role == "system" || m.role == "user" || is_tool_like(m) {
                continue;
            }
            let text = m.content.as_text();
            if text.chars().count() > 1_500 {
                m.content = sinocode_models::types::MessageContent::text(
                    Self::cap_serialized_text(&text, 1_500),
                );
                report.truncated_messages += 1;
                refresh(m, &mut tokens, &mut total, i);
            }
        }

        // ── 第 4 级：从最旧开始丢弃，保护任务目标与最新消息 ──
        loop {
            if total <= ceiling_tokens {
                break;
            }
            let n = messages.len();
            // 最后 2 条始终保留；system 不丢；前 2 条非 fewshot 用户消息（任务目标）不丢
            let mut user_goal_seen = 0usize;
            let mut candidate: Option<usize> = None;
            for (i, m) in messages.iter().enumerate() {
                if i + 2 >= n {
                    break;
                }
                if m.role == "system" {
                    continue;
                }
                if m.role == "user"
                    && m.name.as_deref() != Some("fewshot")
                    && !crate::agent::is_agent_injected_user_message(m)
                    && user_goal_seen < 2
                {
                    user_goal_seen += 1;
                    continue;
                }
                candidate = Some(i);
                break;
            }
            let Some(idx) = candidate else { break };
            // 配对安全：孤立的 tool 消息（位于受保护用户消息之后）不单独删除，
            // 直接降级为 user 占位；assistant(tool_calls) 与其后续连续 tool
            // 结果作为整组移除，避免制造 API 400 的悬空 tool 消息。
            if messages[idx].role == "tool" {
                let m = &mut messages[idx];
                let content = m.content.as_text();
                let stub: String = content.chars().take(200).collect();
                m.role = "user".to_string();
                m.content = sinocode_models::types::MessageContent::text(format!(
                    "[早期工具结果（配对消息已裁剪，仅保留片段）] {}",
                    stub
                ));
                m.tool_call_id = None;
                m.tool_calls = None;
                report.truncated_messages += 1;
                refresh(m, &mut tokens, &mut total, idx);
                continue;
            }
            let mut group_end = idx + 1;
            if messages[idx].tool_calls.is_some() {
                // v1.0.662 修复：组扩展不得越过「最后 2 条始终保留」的守卫边界。
                // 旧实现无上限扫描，若 assistant(tool_calls) 位于 n-3，整组会
                // 一路 drain 到 messages.len()，把受保护的最新工具结果也删掉。
                // 无法完整落进可删区间时降级占位而非整组删除。
                while group_end + 2 < messages.len() && messages[group_end].role == "tool" {
                    group_end += 1;
                }
            }
            if messages[idx].tool_calls.is_some()
                && group_end < messages.len()
                && messages[group_end].role == "tool"
            {
                // 组扩展被「最后 2 条」守卫截断：尾部仍有该调用的 tool 结果。
                // 若照常 drain 组头，会留下悬空 tool 消息（API 400），
                // 因此改为把组头降级为占位文本、保留尾部结果。
                let m = &mut messages[idx];
                let stub: String = m.content.as_text().chars().take(200).collect();
                m.content = sinocode_models::types::MessageContent::text(format!(
                    "[早期工具调用（结果消息已保留在尾部）] {}",
                    stub
                ));
                m.tool_call_id = None;
                m.tool_calls = None;
                report.truncated_messages += 1;
                refresh(m, &mut tokens, &mut total, idx);
                continue;
            }
            // 丢弃组：表与总量同步收缩，不做全量重算
            let removed: usize = tokens[idx..group_end].iter().sum();
            total = total.saturating_sub(removed);
            messages.drain(idx..group_end);
            tokens.drain(idx..group_end);
            report.dropped_messages += group_end - idx;
            Self::downgrade_orphan_tool_heads(messages, &mut tokens, &mut total, &mut report);
            if messages.is_empty() {
                break;
            }
        }

        // ── 第 5 级（终极兜底）：仍超天花板时，连受保护的用户目标/最后 2 条
        // 也压到 300 字符。只在极端情况（单条用户消息本身就超过天花板）触发，
        // 保证函数在 ceiling≥2000 token 的任何输入下都能收敛到达标线。 ──
        if total > ceiling_tokens {
            for (i, m) in messages.iter_mut().enumerate() {
                if m.role == "system" {
                    continue;
                }
                let text = m.content.as_text();
                if text.chars().count() > 300 {
                    m.content = sinocode_models::types::MessageContent::text(
                        Self::cap_serialized_text(&text, 300),
                    );
                    report.truncated_messages += 1;
                    refresh(m, &mut tokens, &mut total, i);
                }
            }
        }

        report
    }

    /// 压缩保留段的工具配对规范化。
    ///
    /// 压缩保留段来自原始消息切片，`assistant(tool_calls)` 与其 tool 结果通常
    /// 成对保留；但天花板裁剪可能丢掉其中一部分。这里只降级真正无法配对的部分：
    /// - assistant 的全部 tool_call 都有对应 tool 结果 → 原样保留配对；
    /// - 否则清空该 assistant 的 `tool_calls`，并把其后续 tool 结果降级为
    ///   user 占位（保内容、去配对），与历史行为一致；
    /// - 不紧跟任何 assistant(tool_calls) 的 tool 消息同样降级。
    ///
    /// 与 `downgrade_orphan_tool_heads` 的区别：后者只按「前一条是否 assistant
    /// 且带 tool_calls」判断，不看 call_id 是否匹配；本方法按 id 精确配对，
    /// 用于压缩收尾（此前该处直接降级**全部** tool 消息，白白丢失配对）。
    fn normalize_compact_tail_pairing(recent: &mut [ChatMessage]) {
        fn downgrade(msg: &mut ChatMessage, stub_prefix: &str) {
            let content = msg.content.as_text();
            let stub: String = content.chars().take(200).collect();
            msg.role = "user".to_string();
            msg.content = MessageContent::text(format!("{}{}", stub_prefix, stub));
            msg.tool_call_id = None;
            msg.tool_calls = None;
        }

        let mut idx = 0;
        while idx < recent.len() {
            let call_ids: Option<Vec<String>> = match recent[idx].role.as_str() {
                "assistant"
                    if recent[idx]
                        .tool_calls
                        .as_ref()
                        .is_some_and(|c| !c.is_empty()) =>
                {
                    Some(
                        recent[idx]
                            .tool_calls
                            .as_ref()
                            .expect("已判定 Some")
                            .iter()
                            .map(|tc| tc.id.clone())
                            .collect(),
                    )
                }
                _ => None,
            };

            if let Some(call_ids) = call_ids {
                let mut end = idx + 1;
                while end < recent.len() && recent[end].role == "tool" {
                    end += 1;
                }
                let fully_paired = end > idx + 1
                    && call_ids.iter().all(|id| {
                        recent[idx + 1..end]
                            .iter()
                            .any(|m| m.tool_call_id.as_deref() == Some(id.as_str()))
                    });
                if !fully_paired {
                    recent[idx].tool_calls = None;
                    for m in &mut recent[idx + 1..end] {
                        downgrade(m, "[早期工具结果（配对消息已裁剪，仅保留片段）] ");
                    }
                } else {
                    // 配对完整时仍可能出现「多出来的」工具结果（call_id 不属于
                    // 本轮 assistant）：它们同样会触发 API 400，按孤立处理。
                    for m in &mut recent[idx + 1..end] {
                        let matched = m
                            .tool_call_id
                            .as_deref()
                            .is_some_and(|id| call_ids.iter().any(|c| c == id));
                        if !matched {
                            downgrade(m, "[孤立工具结果] ");
                        }
                    }
                }
                idx = end;
                continue;
            }

            if recent[idx].role == "tool" {
                downgrade(&mut recent[idx], "[孤立工具结果] ");
            }
            idx += 1;
        }
    }

    /// 全序列扫描并降级所有孤立 tool 消息（前一条不是 assistant(tool_calls)
    /// 的 tool 一律降级为 user 占位）。
    ///
    /// v1.0.394：旧实现只修复非系统段「开头」的孤立 tool，但第 4 级丢弃可能
    /// 在消息中部移除 assistant，使其 tool 结果落在一条 user 消息之后——
    /// 这种中部孤立 tool 同样触发 API 400，必须全序列校验。
    /// 连续多条 tool 结果（并行工具调用）允许同属一个 assistant(tool_calls)。
    fn downgrade_orphan_tool_heads(
        messages: &mut [ChatMessage],
        tokens: &mut [usize],
        total: &mut usize,
        report: &mut CeilingEnforceReport,
    ) {
        let mut preceded_by_tool_calls = false;
        // 借用拆分：迭代需要同时改 messages[i] 与 tokens[i]，用索引避免双 &mut。
        for i in 0..messages.len() {
            let role = messages[i].role.clone();
            match role.as_str() {
                "assistant" => {
                    preceded_by_tool_calls = messages[i].tool_calls.is_some();
                }
                "tool" => {
                    if !preceded_by_tool_calls {
                        let content = messages[i].content.as_text();
                        let stub: String = content.chars().take(200).collect();
                        messages[i].role = "user".to_string();
                        messages[i].content = sinocode_models::types::MessageContent::text(
                            format!("[早期工具结果（配对消息已裁剪，仅保留片段）] {}", stub),
                        );
                        messages[i].tool_call_id = None;
                        messages[i].tool_calls = None;
                        report.truncated_messages += 1;
                        // 同步刷新本次改写对应的表项（阶段 3 增量记账）
                        let next = Self::estimate_one_message_tokens(&messages[i]);
                        *total = total.saturating_sub(tokens[i]).saturating_add(next);
                        tokens[i] = next;
                    }
                    // tool 之后仍允许连续 tool（同一 assistant 的并行结果）
                }
                _ => {
                    preceded_by_tool_calls = false;
                }
            }
        }
    }

    /// 执行上下文压缩
    ///
    /// 压缩策略（分层压缩）：
    /// 1. 保留层：系统消息、最近的 N 条消息（默认 4 条）
    /// 2. 压缩层：中间的对话历史压缩为结构化摘要
    /// 3. 丢弃层：工具调用细节（保留结果摘要）
    ///
    /// 摘要格式（XML 结构化标签，确定性结构化格式）：
    /// ```text
    /// <compaction count="{n}">
    ///   <actions>
    ///     <action>读取了项目入口文件，理解了整体结构</action>
    ///     <action>修改了核心模块，添加了新功能</action>
    ///   </actions>
    ///   <decisions>
    ///     <decision>采用分层架构组织代码</decision>
    ///   </decisions>
    ///   <read-files>
    ///     <file>docs/guide.md</file>
    ///   </read-files>
    ///   <modified-files>
    ///     <file>src/config.ini</file>
    ///   </modified-files>
    /// </compaction>
    /// ```
    pub fn compact(&mut self, messages: &[ChatMessage]) -> Vec<ChatMessage> {
        self.compaction_count += 1;
        // 规则压缩同样重建消息列表，预生成摘要水位线失效，重置
        self.reset_prepared_digests();
        debug!(
            "执行上下文压缩 (第 {} 次), 输入消息数: {}",
            self.compaction_count,
            messages.len()
        );

        // 1. 分离系统消息和对话消息
        let mut system_messages: Vec<ChatMessage> = Vec::new();
        let mut conversation_messages: Vec<ChatMessage> = Vec::new();

        for msg in messages {
            if msg.role == "system" {
                system_messages.push(msg.clone());
            } else {
                conversation_messages.push(msg.clone());
            }
        }

        // 如果对话消息很少，无需压缩
        // 保留最近 N 条完整对话（N 由 TokenBudget.keep_recent_count 配置，默认 20），
        // 从硬编码 4 改为配置值：4 条遇多工具长轮次往往不足一轮，压缩后易丢失最后几轮精要。
        let keep_recent = self.builder.budget().keep_recent_count;
        if conversation_messages.len() <= keep_recent {
            debug!("对话消息数 <= {}, 无需压缩", keep_recent);
            let mut result = system_messages;
            result.extend(conversation_messages);
            return result;
        }

        // 2. 分割：保留最近 N 条，中间部分压缩
        let initial_split = conversation_messages.len().saturating_sub(keep_recent);

        // 使用 safe_compaction_cutoff 确保不在 assistant(tool_calls) 和 tool_result 之间切开
        // 否则会导致 API 400 错误：recent 段以 tool_result 开头但缺少对应的 assistant(tool_calls)
        // 此函数会扫描保留段中所有 tool_result，向前回溯直到每条都有配对的 tool_use
        let split_point = safe_compaction_cutoff(&conversation_messages, initial_split);

        // safe_compaction_cutoff 返回 0 表示无法安全配对，放弃本次压缩
        if split_point == 0 && initial_split > 0 {
            debug!("safe_compaction_cutoff 无法配对 tool_use/tool_result，放弃本次压缩");
            let mut result = system_messages;
            result.extend(conversation_messages);
            return result;
        }

        let to_compress = &conversation_messages[..split_point];
        let recent = &conversation_messages[split_point..];

        // 3. 对中间消息生成结构化摘要
        // v1.0.414 S4：规则压缩同样程序化累积文件清单——解析旧摘要内嵌清单
        // （跨压缩不丢）+ 提取本轮待压缩消息，追加到规则摘要末尾。
        let file_manifest = {
            let mut m = crate::file_manifest::FileManifest::parse_embedded(
                self.compacted_summary.as_deref().unwrap_or(""),
            );
            let refs: Vec<&ChatMessage> = to_compress.iter().collect();
            m.merge(crate::file_manifest::extract_from_messages(&refs));
            m
        };
        let mut summary = self.generate_summary(to_compress);
        summary.push_str(&file_manifest.render());
        self.compacted_summary = Some(summary.clone());

        // 多层级压缩：将 turn 摘要加入分层树
        // 每 N 次压缩后合并为 session 摘要
        self.summary_hierarchy.push(summary.clone());
        if self.summary_hierarchy.len() >= self.session_summary_threshold {
            self.promote_to_session_summary();
        }

        debug!(
            "压缩完成: {} 条中间消息 -> 摘要, 保留 {} 条最近消息",
            to_compress.len(),
            recent.len()
        );

        // 4. 组装压缩后的消息列表
        let mut result = system_messages;

        // 多层级压缩：如果有 session 层摘要，注入顶部（高层语义骨架）
        if let Some(ref session) = self.session_summary {
            result.push(ChatMessage::system(format!(
                "[会话级摘要 - 跨多轮压缩的高层语义]\n{}",
                session
            )));
        }

        // 将当前 turn 摘要作为系统消息插入，并带「已压缩历史 / 最近原始对话」边界说明，
        // 防止 LLM 把摘要末尾与最近的原始消息混淆、误判为已丢失上下文而重复询问。
        // 关键修复：添加明确指令禁止压缩后使用 ask_user，避免LLM误判需要用户选择技能
        result.push(ChatMessage::system(Self::summary_envelope_content(
            &summary, true,
        )));

        // 追加最近的消息
        result.extend(recent.iter().cloned());

        // 记录结构化压缩事件
        let event = CompactionEvent {
            trigger: CompactionTrigger::Auto,
            pre_tokens: None,
            post_tokens: None,
            tokens_saved: None,
            duration_ms: None,
            messages_dropped: Some(0),
            messages_compacted: Some(to_compress.len()),
            summary_chars: Some(summary.chars().count()),
            active_messages: Some(result.len()),
            timestamp: chrono::Utc::now(),
            // 规则式压缩：无 LLM 摘要请求，三个审计字段均为 None（与 CompactionEvent::new 默认值一致）。
            usage: None,
            is_llm_stream: None,
            summarization_model: None,
        };
        let sid = self.session_id.clone().unwrap_or_default();
        record_compaction_event_global(&sid, event);

        // 压缩条目化：保留段的原始 ChatMessage（配对完整）与一条压缩记录
        // 一同留存，供 compacted_messages() 无损还原与快照审计。
        self.compacted_keep = recent.to_vec();
        self.push_compaction_record(CompactionRecord {
            summary,
            first_kept_index: split_point,
            messages_before: messages.len(),
            messages_after: result.len(),
            tokens_before: Some(Self::estimate_messages_tokens(messages)),
            mode: "rule".to_string(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
        });

        result
    }

    /// 生成"父分支上下文摘要"（差距二：分支摘要）。
    ///
    /// 复用 `generate_summary` 的确定性结构化摘要管线，把源分支的消息压缩成
    /// 摘要文本，供新分支挂到其头部。不修改本 ContextManager 的压缩计数或
    /// 摘要层级状态（只读）。摘要以 `<branch-summary parent="...">` 包裹，
    /// 便于分支模型清晰识别来源上下文。
    pub fn generate_branch_summary(&self, parent_id: &str, messages: &[ChatMessage]) -> String {
        let body = self.generate_summary(messages);
        format!(
            "<branch__summary parent=\"{}\">\n{}\n</branch__summary>",
            escape_xml(parent_id),
            body
        )
    }

    /// 将 turn 层摘要合并为 session 层摘要（多层级压缩核心方法）
    ///
    /// 当 turn 层摘要累积到阈值时，合并为更高层的 session 摘要，
    /// 保留高层语义骨架，防止多次压缩后关键信息丢失。
    fn promote_to_session_summary(&mut self) {
        if self.summary_hierarchy.is_empty() {
            return;
        }

        // 关键修复：用户意图（<user_intents>）是任务意图的唯一来源，必须完整保留。
        // 先从每个 turn 摘要里把 <user_intents> 段完整提取出来单独拼接，
        // 其它段（actions/decisions/tool_calls/context/file refs）再按原逻辑压缩合并。
        let mut combined = String::new();
        let mut user_intents_block = String::from("<session-user-intents>\n");
        let mut has_any_intent = false;

        for summary in self.summary_hierarchy.iter() {
            // 提取并完整保留 <user_intents> 段
            if let Some(start) = summary.find("<user_intents>") {
                let end_tag = "</user_intents>";
                // find 返回各自第一个出现位置；LLM 生成的文本可能把闭合标签
                // 写在开标签之前，此时 end + len < start，直接切片会 panic。
                // 必须从开标签之后开始找闭合标签，并校验顺序。
                if let Some(end) = summary[start..].find(end_tag).map(|p| start + p) {
                    let intent_chunk = &summary[start..end + end_tag.len()];
                    user_intents_block.push_str(intent_chunk);
                    user_intents_block.push('\n');
                    has_any_intent = true;
                }
            }

            // 非 user_intents 部分：每 turn 只保留前 500 字符（原逻辑）
            let non_user_part = summary.split("<user_intents>").next().unwrap_or("");
            let truncated = truncate_str(non_user_part.trim(), 500);
            combined.push_str(&truncated);
            combined.push_str("\n\n---\n\n");
        }

        // 限制 session 摘要的非用户段总长度（原 3500）
        combined = truncate_str(&combined, 3500);

        let final_summary = if has_any_intent {
            user_intents_block.push_str("</session-user-intents>\n\n");
            format!("{}{}", user_intents_block, combined)
        } else {
            combined
        };

        self.session_summary = Some(final_summary);
        self.summary_hierarchy.clear();

        debug!(
            "已将 {} 个 turn 摘要合并为 session 摘要 (第 {} 次压缩)",
            self.session_summary_threshold, self.compaction_count
        );
    }

    /// 从 assistant 的 tool_calls 建立 `tool_call_id -> 工具名` 映射。
    ///
    /// `ChatMessage::tool_result` 出于 wire 兼容把 `name` 设为 None；压缩摘要此前
    /// 只能显示「未知工具」，105 次/会话，模型无法判断哪条结果来自哪个工具。
    pub(crate) fn tool_name_by_call_id(
        messages: &[ChatMessage],
    ) -> std::collections::HashMap<&str, &str> {
        messages
            .iter()
            .filter(|m| m.role == "assistant")
            .flat_map(|m| m.tool_calls.iter().flatten())
            .map(|tc| (tc.id.as_str(), tc.function.name.as_str()))
            .collect()
    }

    /// 对中间消息生成结构化摘要
    ///
    /// 按角色分类提取关键信息：
    /// - assistant 消息：提取操作描述（"读取了"、"修改了"、"创建了"等动词开头的句子）
    /// - tool 消息：提取工具名和结果摘要（截断到 200 字符）
    /// - user 消息：保留完整内容（用户指令很重要）
    fn generate_summary(&self, messages: &[ChatMessage]) -> String {
        let tool_names = Self::tool_name_by_call_id(messages);
        let mut actions: Vec<String> = Vec::new(); // 已完成操作
        let mut decisions: Vec<String> = Vec::new(); // 关键决策
        let mut narratives: Vec<String> = Vec::new(); // 未命中动词但重要的中文叙述碎片
        let mut tool_summaries: Vec<String> = Vec::new(); // 工具调用摘要
        let mut user_intents: Vec<String> = Vec::new(); // 用户意图
        let mut read_files: Vec<String> = Vec::new(); // 读取的文件（file tracking）
        let mut modified_files: Vec<String> = Vec::new(); // 修改的文件

        for msg in messages {
            match msg.role.as_str() {
                "assistant" => {
                    // 提取操作描述和关键决策
                    let extracted = extract_assistant_info(&msg.content.as_text());
                    actions.extend(extracted.actions);
                    decisions.extend(extracted.decisions);
                    narratives.extend(extracted.narratives);

                    // 跟踪文件操作
                    if let Some(ref tool_calls) = msg.tool_calls {
                        for tc in tool_calls {
                            let name = &tc.function.name;
                            if let Ok(args) =
                                serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                            {
                                let path = args
                                    .get("file_path")
                                    .or_else(|| args.get("path"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                                if let Some(p) = path {
                                    match name.as_str() {
                                        "read_file" | "read_file_lines" | "grep_search"
                                        | "search_files" | "search_content" => {
                                            if !read_files.contains(&p) {
                                                read_files.push(p);
                                            }
                                        }
                                        "edit_file" | "apply_patch"
                                            if !modified_files.contains(&p) =>
                                        {
                                            modified_files.push(p);
                                        }
                                        // v1.0.226：临时生成后删除的文件不计入文件变动列表。
                                        // 若某文件先被 write/edit，随后被 delete_file 删除，
                                        // 应从修改列表与读取列表同时剔除（它的最终状态是"不存在"）。
                                        "delete_file" | "remove_file" | "delete_files" => {
                                            if let Some(idx) =
                                                modified_files.iter().position(|x| *x == p)
                                            {
                                                modified_files.remove(idx);
                                            }
                                            if let Some(idx) =
                                                read_files.iter().position(|x| *x == p)
                                            {
                                                read_files.remove(idx);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            } else {
                                // JSON 解析失败时尝试从原始参数字符串中提取路径（fallback）
                                // 匹配 file_path="..." 或 path="..." 模式
                                let arg_str = &tc.function.arguments;
                                let path_candidates = ["file_path=", "path="];
                                for prefix in &path_candidates {
                                    if let Some(pos) = arg_str.find(prefix) {
                                        let rest = &arg_str[pos + prefix.len()..];
                                        let end = rest
                                            .find(['"', '}', ','])
                                            .map(|e| e + pos + prefix.len())
                                            .unwrap_or(arg_str.len());
                                        let extracted = &arg_str[pos + prefix.len()..end];
                                        if extracted.contains('/') || extracted.contains('\\') {
                                            let p = extracted.to_string();
                                            match name.as_str() {
                                                "read_file" | "read_file_lines" | "grep_search"
                                                | "search_files" | "search_content" => {
                                                    if !read_files.contains(&p) {
                                                        read_files.push(p);
                                                    }
                                                }
                                                "edit_file" | "apply_patch"
                                                    if !modified_files.contains(&p) =>
                                                {
                                                    modified_files.push(p);
                                                }
                                                // v1.0.226：同 JSON 路径分支——delete 剔除
                                                "delete_file" | "remove_file" | "delete_files"
                                                    if modified_files.contains(&p)
                                                        || read_files.contains(&p) =>
                                                {
                                                    if let Some(idx) =
                                                        modified_files.iter().position(|x| *x == p)
                                                    {
                                                        modified_files.remove(idx);
                                                    }
                                                    if let Some(idx) =
                                                        read_files.iter().position(|x| *x == p)
                                                    {
                                                        read_files.remove(idx);
                                                    }
                                                }
                                                _ => {}
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                "tool" => {
                    // 提取工具名和结果摘要
                    let tool_name = msg
                        .name
                        .as_deref()
                        .or_else(|| {
                            msg.tool_call_id
                                .as_deref()
                                .and_then(|id| tool_names.get(id).copied())
                        })
                        .unwrap_or("工具");
                    let summary = truncate_str(&msg.content.as_text(), 200);
                    tool_summaries.push(format!("{}: {}", tool_name, summary));
                }
                "user" => {
                    // v1.0.617 FIX(连压死循环根因)：此前"用户指令完整保留"把**所有**
                    // user 消息逐字塞进 <user_intents>，包括引擎注入的压缩续行提示
                    // （user_injected，其自身内含上一轮完整压缩摘要）以及折叠进 user
                    // 文本的 <retrieved_context> 持久记忆。下一次规则压缩又把这条
                    // user 消息整段复述 → 摘要逐轮嵌套膨胀（实测 21 连压摘要从 33K
                    // 滚到 112K 字符），压缩后水位不降反升，立刻触发下一轮压缩形成
                    // 死循环（16:33–16:55 连压 21 次，用户看到多次"上下文已自动压缩"）。
                    // 现与 serialize_conversation_to_text / effective_task_goal 同口径：
                    // 跳过引擎注入与合成摘要，剥离 retrieved_context，真实输入有界保留。
                    if crate::agent::is_agent_injected_user_message(msg)
                        || matches!(msg.name.as_deref(), Some("memory") | Some("fewshot"))
                    {
                        continue;
                    }
                    let raw = msg.content.as_text();
                    let plain = crate::session_store::strip_retrieved_context_blocks(&raw);
                    let plain = plain.trim();
                    if plain.is_empty()
                        || plain.starts_with(COLLAPSED_SUMMARY_MARKER)
                        || plain.starts_with(META_SUMMARY_MARKER)
                    {
                        continue;
                    }
                    user_intents.push(truncate_str(plain, 600));
                }
                _ => {}
            }
        }

        // 构建结构化摘要文本（XML 格式 — 确定性结构化格式，提升 prefix cache 命中率）
        let mut parts = Vec::new();
        parts.push(format!("<compaction count=\"{}\">", self.compaction_count));

        if !actions.is_empty() {
            parts.push("  <actions>".to_string());
            for action in &actions {
                parts.push(format!("    <action>{}</action>", escape_xml(action)));
            }
            parts.push("  </actions>".to_string());
        }

        if !decisions.is_empty() {
            parts.push("  <decisions>".to_string());
            for decision in &decisions {
                parts.push(format!("    <decision>{}</decision>", escape_xml(decision)));
            }
            parts.push("  </decisions>".to_string());
        }

        if !tool_summaries.is_empty() {
            parts.push("  <tool_calls>".to_string());
            for summary in &tool_summaries {
                parts.push(format!("    <tool>{}</tool>", escape_xml(summary)));
            }
            parts.push("  </tool_calls>".to_string());
        }

        if !user_intents.is_empty() {
            parts.push("  <user_intents>".to_string());
            for intent in &user_intents {
                parts.push(format!("    <intent>{}</intent>", escape_xml(intent)));
            }
            parts.push("  </user_intents>".to_string());
        }

        if !narratives.is_empty() {
            // 中文叙述碎片：保留推理链/结论，避免被整段截断丢失
            parts.push("  <context>".to_string());
            for item in &narratives {
                parts.push(format!("    <item>{}</item>", escape_xml(item)));
            }
            parts.push("  </context>".to_string());
        }

        // 结构化文件引用（<read-files>/<modified-files> 格式）
        if !read_files.is_empty() {
            parts.push("  <read-files>".to_string());
            for f in &read_files {
                parts.push(format!("    <file>{}</file>", escape_xml(f)));
            }
            parts.push("  </read-files>".to_string());
        }

        if !modified_files.is_empty() {
            parts.push("  <modified-files>".to_string());
            for f in &modified_files {
                parts.push(format!("    <file>{}</file>", escape_xml(f)));
            }
            parts.push("  </modified-files>".to_string());
        }

        parts.push("</compaction>".to_string());

        let mut summary = parts.join("\n");

        // 空摘要兜底（防上下文信息丢失）：若结构化摘要没有任何实质内容——只有
        // `<compaction count="N">` 开标签与 `</compaction>` 闭标签，内部为空——
        // 说明 to_compress 中没有可归入各角色段的文本（如被压缩段全是空内容/孤立
        // 消息、或本轮压缩空转）。此时若直接产出空摘要，压缩后模型只能看到一段
        // 空壳，丢失任务上下文（用户实测：压缩摘要为 `<compaction count="3"></compaction>`
        // 空壳导致上下文信息丢失）。兜底为确定性归总：逐条消息截断拼接，确保
        // "已压缩历史摘要"始终带有可用的实质内容。
        let has_section = [
            "<actions>",
            "<decisions>",
            "<tool_calls>",
            "<user_intents>",
            "<context>",
            "<read-files>",
            "<modified-files>",
        ]
        .iter()
        .any(|s| summary.contains(s));
        if !has_section {
            let mut fallback = String::from("<compaction_fallback>\n");
            for msg in messages {
                let role = msg.role.as_str();
                let text = msg.content.as_text();
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                // 每条最多 400 字符，避免兜底段本身过大
                let snippet: String = trimmed.chars().take(400).collect();
                fallback.push_str(&format!("  <{role}>{}</{role}>\n", escape_xml(&snippet)));
            }
            fallback.push_str("</compaction_fallback>");
            if fallback.trim().len() > "<compaction_fallback>\n</compaction_fallback>".len() {
                summary = format!("{}\n{}", summary, fallback);
            }
        }

        Self::verify_compaction_quality(messages, &mut summary);
        summary
    }

    /// 从文本中提取关键实体（文件路径、函数名、错误信息等）
    ///
    /// 使用简单的字符串匹配，避免引入额外的正则依赖。
    fn extract_key_entities(text: &str) -> HashSet<String> {
        let mut entities = HashSet::new();

        // 文件路径模式：包含 / 或 \ 且带点号的 token
        for token in text.split_whitespace() {
            let trimmed = token.trim_matches(|c: char| ".,;:!?()[]{}'\"<>".contains(c));
            if trimmed.len() < 3 {
                continue;
            }
            if (trimmed.contains('/') || trimmed.contains('\\')) && trimmed.contains('.') {
                // 简单判断存在扩展名
                if let Some(last_dot) = trimmed.rfind('.') {
                    let ext = &trimmed[last_dot + 1..];
                    if !ext.is_empty()
                        && ext.chars().all(|c| c.is_alphanumeric())
                        && ext.len() <= 10
                    {
                        entities.insert(trimmed.to_string());
                    }
                }
            }
        }

        // 函数名模式：fn name( 或 def name(
        let function_prefixes = ["fn ", "def ", "function ", "func "];
        for line in text.lines() {
            let trimmed = line.trim();
            for prefix in &function_prefixes {
                if let Some(pos) = trimmed.find(prefix) {
                    let start = pos + prefix.len();
                    let rest = &trimmed[start..];
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty() {
                        entities.insert(name);
                    }
                }
            }
        }

        // 错误信息模式：Error: ... 或 error: ... 等
        let error_keywords = ["error", "panic", "exception", "failed"];
        for line in text.lines() {
            let lower = line.to_lowercase();
            for keyword in &error_keywords {
                if let Some(pos) = lower.find(keyword) {
                    // 注意：to_lowercase() 可能改变某些 Unicode 字符的字节长度
                    // （如德语 ß -> SS），导致 pos 在 line 中不是有效字符边界。
                    // 直接在 lower 上切片，确保字节边界对齐，避免 panic。
                    // R10-DEEP-002: 修复 UTF-8 字符边界 panic。
                    // `pos + keyword.len() + 100` 可能落在多字节字符中间，导致切片 panic。
                    // 修复：向前调整到下一个字符边界。
                    let mut end = (pos + keyword.len() + 100).min(lower.len());
                    while end < lower.len() && !lower.is_char_boundary(end) {
                        end += 1;
                    }
                    let end = end.min(lower.len());
                    let snippet = &lower[pos..end];
                    entities.insert(snippet.trim().to_string());
                }
            }
        }

        entities
    }

    /// 验证压缩质量，补充丢失的关键实体
    pub fn verify_compaction_quality(original_messages: &[ChatMessage], summary: &mut String) {
        let original_text = original_messages
            .iter()
            .map(|m| m.content.as_text())
            .collect::<Vec<_>>()
            .join("\n");

        let original_entities = Self::extract_key_entities(&original_text);
        let summary_entities = Self::extract_key_entities(summary);

        let missing: Vec<_> = original_entities.difference(&summary_entities).collect();
        if !missing.is_empty() {
            summary.push_str("\n\n【压缩补充】以下关键信息在摘要中被检测到但未充分体现：");
            for entity in missing.iter().take(20) {
                summary.push_str(&format!("\n- {}", entity));
            }
            if missing.len() > 20 {
                summary.push_str(&format!("\n- ... 还有 {} 个未列出", missing.len() - 20));
            }
        }
    }

    // =========================================================================
    // 4 层压缩管线
    // =========================================================================

    /// 4 层上下文压缩管线
    ///
    /// 对标 compaction pipeline，按顺序执行 4 层压缩：
    /// 1. apply_tool_result_budget - 限制每条工具结果的大小
    /// 2. snip_compact_if_needed  - 移除过时的中间历史消息
    /// 3. microcompact_messages   - 压缩冗长的工具输出
    /// 4. auto_compact            - LLM 驱动的完整摘要（仅在以上 3 层不够时）
    pub fn compact_pipeline(
        &mut self,
        messages: &mut Vec<ChatMessage>,
    ) -> PipelineCompactionResult {
        self.compact_pipeline_with_estimate(messages, None)
    }

    /// 4 层压缩管线（可传入调用方已有的上下文估算）
    ///
    /// `estimate_hint` 是调用方在**同一份 messages 上**刚算出的上下文估算
    /// （通常是 v1.0.414 的 usage 锚点估算，O(尾部)）。这里直接复用它作为
    /// 「压缩前」水位，避免每步再全量词法扫一遍历史；若第 1 层截断了工具结果
    /// （messages 已变化），hint 失效则自动回退全量估算。
    pub fn compact_pipeline_with_estimate(
        &mut self,
        messages: &mut Vec<ChatMessage>,
        estimate_hint: Option<usize>,
    ) -> PipelineCompactionResult {
        let mut result = PipelineCompactionResult::default();
        let budget = self.builder.budget().clone();
        // 轻量管线归档快照：只在可能触发第 2 层裁剪（消息数超过上限）时克隆，
        // 避免每步 prompt 构建都深拷贝整段历史。
        let pipeline_before = (messages.len() > budget.max_messages).then(|| messages.clone());

        // 第 1 层：工具结果预算
        result.tool_result_truncated =
            Self::apply_tool_result_budget(messages, budget.max_tool_result_chars);

        if result.tool_result_truncated > 0 {
            debug!(
                "第 1 层压缩（工具结果预算）: 截断了 {} 字符",
                result.tool_result_truncated
            );
        }

        // 第 2 层：历史消息裁剪（渐进式轻量裁剪，压缩阈值 65% 时触发）
        // v1.0.297 修复：此前用硬编码 budget.total_capacity * 65% 作为触发条件，
        // 无视用户设置的 compaction_threshold，导致 70K tokens 就提前触发压缩
        // （用户设 384K 阈值，但 budget.total_capacity=200K 导致 65%=130K 被估算器高估越过）。
        // 现在统一使用 compaction_threshold 作为唯一权威阈值：
        // - 第 2 层渐进裁剪：compaction_threshold * 65%
        // - 第 4 层 LLM 摘要：compaction_threshold * 80%
        // - needs_compaction_for_messages：> compaction_threshold
        let compaction_threshold = self.builder.compaction_threshold();
        // clamp 到 budget.total_capacity，防止用户设置超过模型窗口导致永远不触发
        let effective_threshold = compaction_threshold.min(budget.total_capacity);
        let estimated_tokens_before = match estimate_hint {
            // 第 1 层未改动 messages 时，hint 与当前列表一一对应，直接复用；
            // 锚点路径下这一步把 O(历史) 的词法扫描降为 0。
            Some(hint) if result.tool_result_truncated == 0 => hint,
            _ => Self::estimate_messages_tokens(messages),
        };
        // 压缩质量验证需要「压缩前」快照，但只有跨过第 2 层触发线（65%）才可能
        // 发生 snip / LLM 压缩。快照下沉到这个条件：绝大多数步（未接近阈值）
        // 不再无条件深拷贝整段历史（300KB 历史约 32 µs + 数百次分配）。
        // 计算位置保持在工具结果预算之后，与既有阈值口径完全一致。
        let original_messages =
            (estimated_tokens_before > effective_threshold * 65 / 100).then(|| messages.clone());
        let pressure = Self::compute_pressure_level(estimated_tokens_before, effective_threshold);
        if estimated_tokens_before > effective_threshold * 65 / 100 {
            result.snip_compacted = Self::snip_compact_if_needed(
                messages,
                budget.max_messages,
                budget.keep_recent_count,
                pressure,
            );
            if result.snip_compacted {
                if let Some(before) = pipeline_before.as_ref() {
                    result.archived = Self::removed_prefix_for_display(before, messages);
                }
                debug!(
                    "第 2 层压缩（历史消息裁剪）: 消息数裁剪到 {}",
                    messages.len()
                );
            }
        }

        // 第 3 层：微压缩
        result.microcompact_saved = Self::microcompact_messages(messages);
        if result.microcompact_saved > 0 {
            debug!(
                "第 3 层压缩（微压缩）: 节省了 {} 字符",
                result.microcompact_saved
            );
        }

        // 第 4 层：LLM 自动摘要（渐进阈值 80% 时触发）
        // v1.0.297 修复：统一使用 compaction_threshold * 80%，与第 2 层保持一致。
        // 第 2/3 层没有实际删减时估算值不可能变化，直接复用 before，避免每步
        // 白扫一遍全量历史。
        let estimated_tokens_after = if result.snip_compacted || result.microcompact_saved > 0 {
            Self::estimate_messages_tokens(messages)
        } else {
            estimated_tokens_before
        };

        // ── P0：裁剪短路 LLM（对标 DSH toolResultPruner 路径）──
        // 第 1/2/3 层已把水位压到 POST_COMPACTION_TARGET_RATIO（60%）以下时，
        // 直接跳过第 4 层 LLM 摘要，省一次 LLM 调用。这是「裁剪够就跳过 LLM」
        // 的短路，避免长工具调用会话（子代理 2M token 结果）反复烧摘要成本。
        let post_target = effective_threshold * POST_COMPACTION_TARGET_RATIO / 100;
        if estimated_tokens_after <= post_target {
            debug!(
                "第 4 层压缩（LLM 摘要）: 前 3 层裁剪已把水位压到 {} tokens（≤ 目标 {}），跳过 LLM 摘要",
                estimated_tokens_after, post_target
            );
        } else if estimated_tokens_after > effective_threshold * 80 / 100 {
            result.llm_compacted = true;
            debug!(
                "第 4 层压缩（LLM 摘要）: 需要触发，当前估算 {} tokens",
                estimated_tokens_after
            );
        }

        // 对实际发生摘要的层进行质量验证
        if result.snip_compacted || result.llm_compacted {
            let mut summary = messages
                .iter()
                .map(|m| format!("{}: {}", m.role, m.content))
                .collect::<Vec<_>>()
                .join("\n");
            if let Some(original_messages) = original_messages.as_ref() {
                Self::verify_compaction_quality(original_messages, &mut summary);
            }
            result.summary = Some(summary);
        }

        // 记录结构化压缩事件（仅在发生实际压缩时）
        if result.tool_result_truncated > 0
            || result.snip_compacted
            || result.microcompact_saved > 0
            || result.llm_compacted
        {
            let trigger = if result.llm_compacted {
                CompactionTrigger::Forced
            } else {
                CompactionTrigger::Auto
            };
            // P2（v1.0.618）：摘要事件可审计——4 层管线触发 LLM 摘要时，
            // is_llm_stream 置 Some(true)；前 3 层裁剪时不填 usage / summarization_model。
            let event = CompactionEvent {
                trigger,
                pre_tokens: Some(estimated_tokens_before as u64),
                post_tokens: Some(estimated_tokens_after as u64),
                tokens_saved: Some(
                    estimated_tokens_before.saturating_sub(estimated_tokens_after) as u64,
                ),
                duration_ms: None,
                messages_dropped: None,
                messages_compacted: None,
                summary_chars: result.summary.as_ref().map(|s| s.chars().count()),
                active_messages: Some(messages.len()),
                timestamp: chrono::Utc::now(),
                usage: None,
                is_llm_stream: result.llm_compacted.then_some(true),
                summarization_model: None,
            };
            let sid = self.session_id.clone().unwrap_or_default();
            record_compaction_event_global(&sid, event);
        }

        result
    }

    /// 从裁剪前后列表里取被移除的 user/assistant 前缀。
    ///
    /// 第 2 层只折叠中段、保留最近 N 条原样；从后往前逐字比对，保留段之后的
    /// 前缀就是被折叠进摘要的原始消息。system / tool 结果不进 UI 归档。
    fn removed_prefix_for_display(
        before: &[ChatMessage],
        after: &[ChatMessage],
    ) -> Vec<ChatMessage> {
        let mut keep = 0usize;
        while keep < before.len()
            && keep < after.len()
            && before[before.len() - 1 - keep].role == after[after.len() - 1 - keep].role
            && before[before.len() - 1 - keep].content.as_text()
                == after[after.len() - 1 - keep].content.as_text()
            && before[before.len() - 1 - keep].tool_call_id
                == after[after.len() - 1 - keep].tool_call_id
        {
            keep += 1;
        }
        before[..before.len().saturating_sub(keep)]
            .iter()
            .filter(|m| m.role == "user" || m.role == "assistant")
            .cloned()
            .collect()
    }

    /// 估算消息列表的总 Token 数
    ///
    /// 改进版：不仅计算消息内容的 token，还考虑：
    /// - 每条消息的 role 元数据开销
    /// - 消息的 JSON 格式开销
    /// - tool_calls 的结构开销
    /// - tool_call_id 的引用开销
    ///
    /// 这确保压缩管线在实际 token 数接近窗口限制之前就能触发，
    /// 避免因 token 估算严重低估导致 LLM 推理变慢（长考）。
    /// 单条消息的词法 token 估算（`estimate_messages_tokens` 的唯一口径来源）。
    ///
    /// 阶段 3 重定义：不往 `ChatMessage` 上加缓存字段（校准因子每次推理都会
    /// 变、step_prompt 每轮重建整个向量，缓存必然失效且会污染压缩阈值判定），
    /// 而是把「按消息记账」限制在**单次压缩操作内部**：`enforce_context_ceiling`
    /// 维护一张与本轮 messages 平行的 token 表，只在某条消息真的被改写/丢弃时
    /// 更新那一条，把该函数的 6 次全量扫描降为 1 次建表 + O(改变量) 增量。
    /// 对照 Pi `compaction.ts:227-262`：Pi 同样不在消息上挂 token 数，只在
    /// context_edit/compaction 后回退一次全扫。
    fn estimate_one_message_tokens(msg: &ChatMessage) -> usize {
        use sinocode_models::types::{ContentBlock, MessageContent};
        let mut total: usize = 0;

        // 1. 消息内容 token（文本部分）
        let content = msg.content.as_text_cow();
        total += TokenCounter::count_tokens(&content);

        // 1b. Image blocks 固定 token 成本（检测）
        // MessageContent::Blocks 里的 Image 不进 as_text()，需要单独计入
        // 如果忽略这里，多模态场景下图片 token 会被 100% 低估 → 压缩触发过晚
        if let MessageContent::Blocks(blocks) = &msg.content {
            let image_count = blocks
                .iter()
                .filter(|b| matches!(b, ContentBlock::Image { .. }))
                .count();
            total += image_count * IMAGE_TOKEN_COST;
        }

        // 2. 消息 role 元数据开销
        //    system 消息开销最大（含指令包装），其他角色较小
        total += match msg.role.as_str() {
            "system" => 25,
            "user" => 12,
            "assistant" => 12,
            "tool" => 18,
            _ => 15,
        };

        // 3. 消息 JSON 格式开销（结构包装）
        total += 15;

        // 4. tool_calls 结构开销
        if let Some(ref tool_calls) = msg.tool_calls {
            for tc in tool_calls {
                // 每个 tool_call 约 60-100 tokens（含 id, type, function 结构）
                total += 60;
                // function.name 开销
                total += TokenCounter::count_tokens(&tc.function.name);
                // function.arguments 开销（JSON 序列化后）
                total += TokenCounter::count_tokens(&tc.function.arguments);
            }
        }

        // 5. tool_call_id 引用开销
        if let Some(ref id) = msg.tool_call_id {
            total += TokenCounter::count_tokens(id) + 5;
        }

        // 6. reasoning_content 开销
        if let Some(ref reasoning) = msg.reasoning_content {
            total += TokenCounter::count_tokens(reasoning);
        }

        total
    }

    fn estimate_messages_tokens(messages: &[ChatMessage]) -> usize {
        messages.iter().map(Self::estimate_one_message_tokens).sum()
    }

    /// 第 1 层压缩：限制每条工具结果的大小
    ///
    /// 对标 applyToolResultBudget (query.ts:379)
    ///
    /// 当工具返回大量输出时（如搜索结果、文件内容），直接发送给模型会浪费 Token。
    /// 此方法将每条工具结果截断到预算内，并标注截断信息。
    ///
    /// R7-BUG-010 修复：参数 `max_result_chars` 实际与 `text.len()`（字节数）比较，
    /// 对中文等多字节文本语义不一致。重命名为 `max_result_bytes` 明确语义，
    /// 保持向后兼容（pub API 不变，仅文档+参数名调整）。
    #[allow(clippy::ptr_arg)]
    /// R32 工具输出跳过标记（与 microcompact_tool_output 共享）
    ///
    /// 这些工具的输出是**结构化、LLM 依赖其精确格式做决策**的：
    /// - read_file: LLM 依赖 FILE_READ_META 里的 total_lines / status 判断文件是否完整
    /// - list_directory: LLM 依赖目录列表判断项目结构
    /// - search_files: LLM 依赖结构化搜索结果定位文件
    /// - edit_file/write_file: LLM 依赖修改结果块判断是否成功
    /// - run_command 的 git diff/log 输出：同理
    ///
    /// 注：标记按**输出内容前缀**匹配而非工具名，故列表中保留部分历史标记
    /// （FILE_INDEX/PATCH_RESULT/GIT_*/SYMBOL_GRAPH 等）只为兼容旧会话记录，
    /// 当前工具不产生这些前缀时标记自然不会命中。
    ///
    /// 对这些输出做 optimize（精简 META、移除行号）或截断会让 LLM 丢失
    /// 关键决策信息，进而重复发起 read_file / 误判"文件被压缩了"。
    /// R34: read_file 经 optimize 后 FILE_READ_META 会被重写为 "[META:" 形式
    /// （见 recompile_file_read_meta），若跳过标记不含 "[META:" 则 read_file
    /// 输出会漏出保护，被 microcompact 当普通命令压缩成几行，模型误判
    /// "文件被压缩" 然后反复按行/按匹配反复重读同一文件。
    /// 因此必须包含 "[META:"，确保 optimize 前后的 read_file 均不受压缩。
    const TOOL_OUTPUT_SKIP_MARKERS: &[&str] = &[
        "[FILE_READ_META:",
        "[META:", // R34: 覆盖 optimize 后重写的 read_file 元信息标记
        "[FILE_INDEX",
        "[DIR_LISTING",
        "[FILE_SEARCH_META", // R35: search 结果也是结构化输出，永不压缩
        "[PATCH_RESULT",
        "[GIT_DIFF",
        "[GIT_LOG",
        "[SYMBOL_GRAPH",
        "[CALL_GRAPH",
        // v1.0.425：并行子代理聚合结果（run_subagents_parallel）
        // 会话实证 2026-10-04 12:09：4 个 explore 子代理全部成功、合计 188 万 token，
        // 拼出的 output 约 33K 字符，因超 MICROCOMPACT_HARD_MAX(12000) 触发
        // hard_truncate_tool_output 保留 头 max/2 + 尾 max/4，中间 29006 字符被丢——
        // 丢掉的正好是 explore-2/3/4 的全部结论。头部声明"4 个任务 4 成功"、
        // 尾部【汇总】也是 4 成功，主体却只剩 explore-1，形成自相矛盾的输出。
        // 根因是本名单覆盖了全部"结构化单次输出"工具，唯独漏了"结构化聚合输出"，
        // 使子代理的高成本产出被当作普通命令输出按字节裁剪，投入产出严重倒挂。
        // 聚合结果本身已由 agent/ 的 SUBAGENT_OUTPUT_MAX_CHARS 做分任务截断，
        // 上层只需按真实预算（max_tool_result_chars = 30K~80K）兜底，无需在此压缩。
        SUBAGENT_BATCH_MARKER,
    ];

    /// R32 检查工具输出是否应该跳过所有优化/截断
    fn should_skip_tool_output_processing(text: &str) -> bool {
        for marker in Self::TOOL_OUTPUT_SKIP_MARKERS {
            if text.contains(marker) {
                return true;
            }
        }
        false
    }

    pub fn apply_tool_result_budget(
        messages: &mut [ChatMessage],
        max_result_bytes: usize,
    ) -> usize {
        let mut total_truncated = 0;
        for msg in messages.iter_mut() {
            if msg.role == "tool" {
                let text = msg.content.as_text();

                // R32 硬保障：结构化工具输出（read_file / file_index 等）
                // 带 skip markers，完全跳过 optimize 和截断。
                // 这些输出格式已紧凑，且 LLM 依赖 META 里的 total_lines / status
                // 判断文件完整性，一旦优化丢失这些信息就会重复 read_file。
                if Self::should_skip_tool_output_processing(&text) {
                    continue;
                }

                // v1.0.402 缓存修复：已被本层截断过的消息必须字节冻结。旧实现
                // 不识别自身截断标记，而截断后总长度 = 切点 + 标记长度（中文标记
                // 上百字节）必然再次 > max_result_bytes，导致每轮构建都重新截断：
                // 切点逐轮前移（真实内容被持续侵蚀）、标记中的字节数逐轮变化，
                // 该历史消息字节每轮都变 → 其之后全部历史的 provider 前缀缓存
                // （DeepSeek/Qwen/网关自动缓存）逐轮击穿。
                if text.contains(BUDGET_TRUNCATED_MARKER) {
                    continue;
                }

                // 关键修复：先优化工具结果格式，移除冗余的行号等格式信息
                // read_file 输出格式: "{:>6}\t{}" 每行带行号，占大量 token
                // 在截断前先清理这些冗余格式，有效降低 token 开销
                let optimized_text = Self::optimize_tool_result_content(&text);
                if optimized_text != text {
                    msg.content = MessageContent::text(optimized_text.clone());
                }

                let text = msg.content.as_text();
                if text.len() > max_result_bytes {
                    let original_len = text.len();
                    // v1.0.402：先按「预算 - 标记预留」切，保证拼接标记后的总长度
                    // 不超过预算，下一轮构建不会再次触发截断（幂等不动点）。
                    let marker_room = budget_truncation_marker_room(original_len, max_result_bytes);
                    let head_budget = max_result_bytes.saturating_sub(marker_room);
                    // 安全截断到字符边界（不切断 UTF-8 多字节字符）
                    let truncate_at = content_char_boundary(text.as_str(), head_budget);
                    let truncated = format!(
                        "{}\n\n{}原始 {} 字节, 显示 {} 字节]",
                        &text[..truncate_at],
                        BUDGET_TRUNCATED_MARKER,
                        original_len, // R7-BUG-010: 统一为字节语义
                        truncate_at   // R7-BUG-010: 统一为字节语义
                    );
                    // 真实预算（≥30K）下截断后总长必然 ≤ 预算，下一轮不再触发截断；
                    // 极小预算（仅单测/异常配置）下标记本身可能放不下，此时头部为空、
                    // 仅留标记，但含 BUDGET_TRUNCATED_MARKER 仍保证下一轮字节冻结。
                    // R-BUG-037：极小预算下 truncated 只剩标记文本，其长度可大于
                    // original_len，直接相减会 usize 下溢（debug panic/release wrap）。
                    total_truncated += original_len.saturating_sub(truncated.len());
                    msg.content = MessageContent::text(truncated);
                }
            }
        }
        total_truncated
    }

    /// 优化工具结果内容，移除冗余的格式信息以节省 token
    ///
    /// 关键修复：read_file 等工具返回的内容包含大量格式信息（如行号），
    /// 这些信息对 LLM 理解内容没有帮助，但会占用大量 token。
    /// 通过在发送前清理这些格式，可以有效降低 token 开销，
    /// 避免因 token 过多导致 LLM 推理变慢（长考）。
    fn optimize_tool_result_content(text: &str) -> String {
        let mut result = text.to_string();

        // 优化1: 精简 FILE_READ_META 标记，只保留文件名和状态
        // 原始格式: [FILE_READ_META: file='xxx', total_lines=N, read_range=X-Y, status=COMPLETE/PARTIAL]
        // 优化为: [META: xxx, COMPLETE/PARTIAL]
        if result.contains("[FILE_READ_META:") {
            result = Self::recompile_file_read_meta(&result);
        }

        // 优化2: 移除行号前缀（read_file 格式: "     1\tcontent"）
        let lines: Vec<&str> = result.lines().collect();
        if lines.len() > 3 {
            let has_line_numbers = lines.iter().take(5).all(|line| {
                let trimmed = line.trim_start();
                trimmed
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_digit())
                    .unwrap_or(false)
                    && line.contains('\t')
            });

            if has_line_numbers {
                let optimized: String = lines
                    .iter()
                    .map(|line| {
                        if let Some(pos) = line.find('\t') {
                            line[pos + 1..].to_string()
                        } else {
                            line.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");

                if optimized.len() < result.len() * 8 / 10 {
                    result = optimized;
                }
            }
        }

        // 优化3: 压缩连续空行为单个空行
        result = Self::collapse_blank_lines(&result);

        // 优化4: 移除 grep/search 结果中行号前缀（如 "src/main.rs:42: content" -> "src/main.rs: content"）
        // 但保留文件名中的冒号和行号信息对调试仍有价值，仅压缩格式
        result
    }

    fn recompile_file_read_meta(text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        let mut remaining = text;
        while let Some(start) = remaining.find("[FILE_READ_META:") {
            result.push_str(&remaining[..start]);
            let after_start = &remaining[start + "[FILE_READ_META:".len()..];
            if let Some(end) = after_start.find(']') {
                let meta_content = &after_start[..end];
                let file = Self::extract_field(meta_content, "file");
                let status = Self::extract_field(meta_content, "status");
                match (file, status) {
                    (Some(f), Some(s)) => {
                        result.push_str(&format!("[META: {}, {}]", f, s));
                    }
                    _ => {
                        result.push_str("[META]");
                    }
                }
                remaining = &after_start[end + 1..];
            } else {
                result.push_str("[META]");
                remaining = after_start;
                break;
            }
        }
        result.push_str(remaining);
        result
    }

    fn extract_field(meta: &str, field: &str) -> Option<String> {
        let pattern = format!("{}='", field);
        if let Some(start) = meta.find(&pattern) {
            let start = start + pattern.len();
            if let Some(end) = meta[start..].find('\'') {
                return Some(meta[start..start + end].to_string());
            }
        }
        let pattern2 = format!("{}=", field);
        if let Some(start) = meta.find(&pattern2) {
            let start = start + pattern2.len();
            let end = meta[start..]
                .find([',', ' ', ']'])
                .unwrap_or(meta.len() - start);
            return Some(meta[start..start + end].to_string());
        }
        None
    }

    fn collapse_blank_lines(text: &str) -> String {
        let mut result = String::with_capacity(text.len());
        let mut prev_was_blank = false;
        for line in text.lines() {
            let is_blank = line.trim().is_empty();
            if is_blank {
                if !prev_was_blank {
                    result.push('\n');
                }
            } else {
                result.push_str(line);
                result.push('\n');
            }
            prev_was_blank = is_blank;
        }
        if result.ends_with('\n') {
            result.pop();
        }
        result
    }

    /// 第 2 层压缩：移除过时的中间历史消息
    ///
    /// 对标 snipCompactIfNeeded (query.ts:403)
    ///
    /// 策略：
    /// - 始终保留系统消息
    /// - 始终保留最近 N 条消息（N = keep_recent_count）
    /// - 中间消息：保留用户消息的摘要，移除冗长的工具结果
    /// - 根据上下文压力等级返回对应的截断预算
    ///
    /// 4 级 pressureLevel 策略：
    /// - pressure 0（<50%）：空闲，完全不裁剪历史消息
    /// - pressure 1（50-70%）：轻度，只裁剪明显冗余的历史消息
    /// - pressure 2（70-85%）：中度，积极裁剪 user/assistant/tool 历史
    /// - pressure 3（>85%）：紧急，最激进裁剪，只保留最关键信息
    ///
    /// 返回 (user_truncate, assistant_truncate, tool_truncate) 字符数上限
    fn pressure_trim_budget(pressure: u8) -> (usize, usize, usize) {
        match pressure {
            0 => (usize::MAX, usize::MAX, usize::MAX), // 空闲：不裁剪
            1 => (500, 300, 200),                      // 轻度
            2 => (300, 200, 150),                      // 中度
            _ => (150, 120, 80),                       // 紧急
        }
    }

    /// 根据当前上下文使用率计算压力等级
    ///
    /// - ratio < 0.50 → 0（空闲，不触发任何裁剪）
    /// - ratio < 0.70 → 1（轻度）
    /// - ratio < 0.85 → 2（中度）
    /// - ratio >= 0.85 → 3（紧急）
    fn compute_pressure_level(estimated_tokens: usize, total_capacity: usize) -> u8 {
        if total_capacity == 0 {
            return 0;
        }
        let ratio = estimated_tokens as f64 / total_capacity as f64;
        if ratio >= 0.85 {
            3
        } else if ratio >= 0.70 {
            2
        } else if ratio >= 0.50 {
            1
        } else {
            0
        }
    }

    /// 单行截断到 `cap` 字符（按字符边界，避免多字节 UTF-8 截断 panic）
    fn cap_line(line: &str, cap: usize) -> String {
        if line.chars().count() <= cap {
            line.to_string()
        } else {
            let cut: String = line.chars().take(cap).collect();
            format!("{}…", cut)
        }
    }

    /// 从一段助手陈述中摘出"发现/结论"类关键行，供上下文折叠时保留。
    ///
    /// 背景：折叠分支（见 `snip_compact_if_needed` 末尾）原本只保留 first/last
    /// 助手陈述，中间几十轮"发现 bug X / 根因 Y"的结论被整体丢弃，模型后续只能
    /// 重新推导同一结论（实测同一 bug 在 iter 34→49→70→71 被反复复述，最后陷入
    /// 反复 read_file_lines 的死循环）。此处把中间助手陈述里的关键行摘出来，
    /// 折叠时单独拼成清单保留。
    ///
    /// - 命中关键词的行原样保留（单行截断到 `FINDING_LINE_CAP`），单条消息最多
    ///   摘 `MAX_FINDINGS_PER_MESSAGE` 行，避免长报告把清单撑爆；
    /// - 一行都没命中时退回保留首个非空行，保证不空手。
    ///
    /// 判定一条助手陈述是否属于「实质进展」（可作为折叠摘要的区间末尾进展）。
    ///
    /// 【要解决的问题】折叠摘要的「最近进展」被模型当作"我上一步做到哪了"。若它
    /// 是「我继续复核…」「先确认…」这类**开场白/待办句**，模型就会为这句待办继续
    /// 找证据，形成自我续写的空转环。2026-11-27 GUI 会话实证：210 条有正文的
    /// assistant 消息里 114 条是这种 ≤120 字的铺垫句，而摘要恰好在 3 次连续压缩里
    /// 都选中了其中一句（reset 1481 第 3 条摘要的 `[最近进展]` =
    /// 「我复核实际 git 状态，并检查本次会话所写代码是否有遗留问题。」），
    /// 之后 26 分钟 94 次工具调用零写入。
    ///
    /// 【口径必须严】会话 210 条正文里 114 条是 ≤120 字铺垫句。草稿版「含反引号
    /// 即实质」会把 125 条判为实质，其中 35 条正是「继续推进。先修复 `persistNow`
    /// 前向引用问题。」这类铺垫句（反引号只提到符号名，不是结论）。
    /// 因此：短文本（< 200 字）必须命中结论词或真实 `file:line` 行号引用，
    /// 单靠反引号不算实质。
    fn is_substantive_progress(text: &str) -> bool {
        const SUBSTANTIVE_MIN_CHARS: usize = 200;
        let trimmed = text.trim();
        if trimmed.chars().count() >= SUBSTANTIVE_MIN_CHARS {
            return true;
        }
        const CONCLUSION_WORDS: &[&str] = &[
            "已确认",
            "已完成",
            "已修复",
            "已提交",
            "已通过",
            "根因",
            "结论",
            "证据",
            "修复了",
            "问题在于",
            "confirmed",
            "concluded",
            "root cause",
            "verified",
        ];
        if CONCLUSION_WORDS.iter().any(|w| trimmed.contains(w)) {
            return true;
        }
        trimmed.split_whitespace().any(Self::is_file_line_reference)
    }

    /// 是否在断言「检查点 / 记忆 / git 快照已过期」这类**关于记忆状态的元评论**。
    ///
    /// 2026-12-09 21:20 会话实证（v1.0.641，`session_202612092056145490000`）：
    /// 压缩写入的检查点被每轮重新注入后，模型连续 77 条 assistant 消息以
    /// "The checkpoint memory is stale — …" 开头，同义变体 27 种。注入本身已改为
    /// 内容指纹一次性投递（`step_prompt.rs`），但折叠摘要存在**第二条续命路径**：
    /// 这些句子都含 "confirmed" / "verified"，过了 [`Self::is_substantive_progress`]
    /// 的结论词口径，于是被当作「本区间末尾进展」写进下一次压缩摘要
    /// （该会话 13:26:17 的 reset 实测命中）。而锚定摘要在后续压缩里字节不变、
    /// 长期存活——一旦这句话被写进去，即使检查点文件早已消失，模型仍会读到
    /// 「记忆过期」并继续复读。
    ///
    /// 判定刻意从宽（同句提及 checkpoint 且提及 stale），只用于**不把元评论当成
    /// 进展摘进摘要**，不删除任何历史消息：命中代价仅是退回上一条实质结论。
    fn is_stale_memory_claim(text: &str) -> bool {
        let lower = text.to_lowercase();
        if lower.contains("checkpoint") && lower.contains("stale") {
            return true;
        }
        // 中文口径：检查点 + 过期/陈旧/过时。
        text.contains("检查点") && ["过期", "陈旧", "过时"].iter().any(|w| text.contains(w))
    }

    /// 是否为 `file:line` 形式的行号引用（`README.md:12`、`src/a/b.ts:7`）。
    ///
    /// 要求冒号前 token 形如路径（含 `/`、`\`、`.` 扩展名，或带反引号包裹），
    /// 冒号后是纯数字；两者都满足才算。用于排除 `12:30`、`a:b`、`E0308:xxx`
    /// 这类误命中。
    fn is_file_line_reference(token: &str) -> bool {
        let cleaned = token.trim_matches(|c: char| {
            c == '`' || c == '(' || c == ')' || c == ',' || c == '。' || c == '，' || c == ':'
        });
        let Some((left, right)) = cleaned.rsplit_once(':') else {
            return false;
        };
        if left.is_empty() || right.is_empty() {
            return false;
        }
        if !right.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        // 左侧必须是路径样式：含分隔符、含扩展名点，或本身是已知文件名。
        left.contains('/') || left.contains('\\') || left.contains('.')
    }

    fn collect_findings(text: &str, out: &mut Vec<String>) {
        const KEYWORDS: &[&str] = &[
            "bug", "问题", "缺陷", "根因", "原因", "结论", "发现", "修复", "P0", "P1", "P2",
            "todo", "待办", "风险", "建议",
        ];
        const FINDING_LINE_CAP: usize = 160;
        const MAX_FINDINGS_PER_MESSAGE: usize = 8;

        let mut pushed = 0usize;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 「检查点记忆已过期」这类元评论不是发现，见 is_stale_memory_claim：
            // 若让它进清单，压缩摘要会把同样的框架反复喂回模型。
            if Self::is_stale_memory_claim(trimmed) {
                continue;
            }
            let lower = trimmed.to_lowercase();
            if KEYWORDS.iter().any(|k| lower.contains(k)) {
                out.push(Self::cap_line(trimmed, FINDING_LINE_CAP));
                pushed += 1;
                if pushed >= MAX_FINDINGS_PER_MESSAGE {
                    return;
                }
            }
        }
        if pushed == 0 {
            if let Some(first) = text
                .lines()
                .find(|l| !l.trim().is_empty() && !Self::is_stale_memory_claim(l.trim()))
            {
                out.push(Self::cap_line(first.trim(), FINDING_LINE_CAP));
            }
        }
    }

    pub fn snip_compact_if_needed(
        messages: &mut Vec<ChatMessage>,
        max_messages: usize,
        keep_recent_count: usize,
        pressure: u8,
    ) -> bool {
        if messages.len() <= max_messages {
            return false;
        }

        // pressure 0（< 50% 使用率）：完全不裁剪，返回 false
        if pressure == 0 {
            return false;
        }

        // pressure ≥ 2（≥ 70% 使用率）：strip reasoning_content
        // reasoning/thinking blocks 是模型的内部思考过程，对后续任务几乎无信息价值，
        // 但可能占用数万 token。在中等以上压力下主动清理，能显著释放上下文空间。
        // 这里直接对 messages 原地处理（还没 drain 分离），确保后面的 as_text() 不会带上它们。
        if pressure >= 2 {
            let stripped_reasoning: usize = messages
                .iter_mut()
                .filter(|m| m.role == "assistant" && m.reasoning_content.is_some())
                .map(|m| m.reasoning_content = None)
                .count();
            if stripped_reasoning > 0 {
                debug!(
                    "snip_compact: pressure={}，strip 了 {} 条 reasoning_content",
                    pressure, stripped_reasoning
                );
            }
        }

        // 根据压力等级获取截断预算（压力分级裁剪）
        // 用户消息永不截断，这里只返回 assistant / tool 的截断上限
        let (_user_limit, assistant_limit, tool_limit) = Self::pressure_trim_budget(pressure);

        // 先分离系统消息，再基于非系统消息的位置判断分界点
        // 修复：drain 后用原始索引判断会导致索引偏移，系统消息被提取后
        // 非系统消息的索引与原始索引不一致，可能错误分类
        let mut system_msgs = Vec::new();
        let mut middle_msgs = Vec::new();
        let mut recent_msgs = Vec::new();

        // 先分离系统消息
        let mut non_system: Vec<ChatMessage> = messages
            .drain(..)
            .filter(|m| {
                if m.role == "system" {
                    system_msgs.push(m.clone());
                    false
                } else {
                    true
                }
            })
            .collect();

        // 【前缀缓存】钉住历史头部的合成摘要消息（上一轮的折叠摘要 / 文件记录汇总）。
        // 旧实现把它们当普通中段消息重新处理：折叠摘要会被当作「最早用户指令」
        // 递归嵌进新摘要（摘录上限 900 字符），文件 META 清单也只增不减——头部
        // 字节每轮裁剪都变，其后全部前缀缓存作废。这里把连续出现在最前部的合成
        // 消息整体摘出、原字节保留，新摘要只描述本轮新增的中段并追加在其后。
        //
        // v1.0.603（2026-11-27 GUI 会话空转实证）：**不能丢弃更早的摘要**。
        // 会话里堆了 3 条摘要（16:58 / 17:23 / 17:39），最早那条的进展标签写的是
        // 40 分钟前早已完成的一句 "I'll fix it by wrapping a compact send handler"。
        // 曾试图靠"只留最新一条、丢弃更早"来消除这条化石，但那会改动历史头部字节，
        // 击穿其后**全部**前缀缓存（本仓库刻意维持的前缀稳定不变式，见
        // `test_layer2_collapse_pins_existing_head_summary_across_growth`）。
        //
        // 改用零字节代价的语义修复：每条摘要都自述为「已折叠的历史区间」，
        // 且进展标签写成「本区间末尾进展」——模型据此知道它描述的是**该区间**、
        // 不是当前状态（当前状态在更靠后的摘要与原文里）。旧标签「最近进展」
        // 才是把化石误读成现状的根源。
        let mut pinned_msgs: Vec<ChatMessage> = Vec::new();
        let mut pinned_text = String::new();
        {
            let mut split_at = 0usize;
            while split_at < non_system.len() {
                let text = non_system[split_at].content.as_text();
                if !(text.starts_with(COLLAPSED_SUMMARY_MARKER)
                    || text.starts_with(META_SUMMARY_MARKER))
                {
                    break;
                }
                pinned_text.push_str(&text);
                pinned_text.push('\n');
                split_at += 1;
            }
            if split_at > 0 {
                pinned_msgs.extend(non_system.drain(..split_at));
            }
        }

        // 基于非系统消息的数量计算分界点
        let mut recent_start = non_system.len().saturating_sub(keep_recent_count);

        // P2.9（v1.0.618）：O(1) tool-pairing 平衡表（对标 DSH tool-pairing.ts 的
        // `toolPairingBalancedBefore` 增量缓存）。旧实现对每个 tool_result 从
        // recent_start 向前全量回溯找配对的 assistant(tool_calls)，最坏 O(k²)；
        // 新实现先 O(n) 扫一遍建立「tool_call_id → 最早 assistant 下标」映射，
        // 切点调整时 O(1) 查表，长会话（200+ 条消息）切点选择从 O(n²) 降到 O(n)。
        let mut tool_use_earliest: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for (i, m) in non_system.iter().enumerate() {
            if let Some(tcs) = &m.tool_calls {
                for tc in tcs {
                    // 只记录**最早**的 assistant 下标（首次出现即停），
                    // 与旧实现「向前回溯找配对」语义一致：切点移到最早配对处。
                    tool_use_earliest.entry(tc.id.clone()).or_insert(i);
                }
            }
        }

        // 向后调整分界点，确保不在 assistant(tool_calls) 和 tool_result 之间切开
        // 否则会导致 API 400 错误：tool_calls 后缺少 tool messages
        // 语义与旧实现一致：切点落在 tool_result 时，回退到该 tool_result 配对的
        // **最早** assistant(tool_calls) 下标（覆盖整个工具调用组，含并行 tool 结果）。
        if recent_start < non_system.len() && non_system[recent_start].role == "tool" {
            if let Some(ref tool_call_id) = non_system[recent_start].tool_call_id {
                if let Some(&earliest) = tool_use_earliest.get(tool_call_id) {
                    if earliest < recent_start {
                        recent_start = earliest;
                    }
                }
                // 找不到配对（历史本身不完整）：保持原切点，由后续
                // normalize_compact_tail_pairing 降级孤立 tool 结果兜底。
            }
        }

        // 构建 tool_call_id → tool_name 映射表
        // 让 tool 消息的 prune 能识别其来源工具，保护关键工具结果
        // R13-001 修复：原实现在下方 messages.drain(..) 之后从空的 messages 构建映射表，
        // 导致映射表恒为空，PRUNE_PROTECTED_TOOLS 保护在此处永不生效（关键工具结果被无差别截断）。
        // 故在 non_system 被 into_iter 消费前构建。
        let mut tool_call_name_map = std::collections::HashMap::new();
        for m in &non_system {
            if let Some(tcs) = &m.tool_calls {
                for tc in tcs {
                    tool_call_name_map.insert(tc.id.clone(), tc.function.name.clone());
                }
            }
        }

        for (i, msg) in non_system.into_iter().enumerate() {
            if i >= recent_start {
                recent_msgs.push(msg);
            } else {
                middle_msgs.push(msg);
            }
        }

        // PRUNE_MINIMUM_SAVED_CHARS：剪枝收益阈值检查
        // 思想：如果 middle 区域本身为空
        // 没有可裁剪的中间内容，直接返回 false 跳过本轮压缩。
        // 实际字符收益判断较难提前准确估算（压缩规则复杂），
        // 保守起见只做空检查，让后面的压缩逻辑自行决定裁剪强度。
        if middle_msgs.is_empty() {
            // messages 已被 drain（system 分离、其余在 locals），返回前必须原样还原，
            // 否则调用方会丢掉整段历史。钉住头部摘要后此分支更易命中，务必保留。
            *messages = system_msgs;
            messages.extend(pinned_msgs);
            messages.extend(recent_msgs);
            return false;
        }

        // 压缩中间消息：完全保留文件读取结果，积极压缩其他消息
        let mut compressed_middle = Vec::new();
        let mut file_read_metas = Vec::new();
        let mut file_read_count = 0usize;
        const MAX_FULL_FILE_READS: usize = 10; // 最多保留 10 个完整的文件读取结果（原 5 对大型项目偏紧）

        // 收藏任务连续性关键信息，防止折叠时把用户指令与任务规划一并丢光
        //（"失忆"修复：此前折叠分支把所有 middle 消息替换为纯计数摘要，
        //  用户在上一轮给出的 P0/P1/P2 规划会被整体丢弃，导致下一轮"忘了任务"）
        let mut first_user_text: Option<String> = None; // 最早的根任务指令
        let mut last_user_text: Option<String> = None; // 最近的用户指令
        let mut first_assistant_text: Option<String> = None; // 最早助手陈述（通常是方案/规划）
        let mut last_assistant_text: Option<String> = None; // 最近助手陈述（通常是进度/总结）
                                                            // 折叠时用于保留"中间轮次的发现/结论"（详见 collect_findings 的说明）
        let mut middle_findings: Vec<String> = Vec::new();
        const COLLAPSE_FINDINGS_CAP: usize = 2000; // 结论清单总字符上限
        const COLLAPSE_KEEP_TEXT_CAP: usize = 900; // 每条在折叠摘要中保留的最大字符数

        // v1.0.495：子代理派发状态统计——必须在 `for msg in middle_msgs` 所有权转移循环
        // 之前完成（middle_msgs 会被 move），供下方折叠摘要头部引用。
        // 统计口径：middle_msgs 中 tool_call 名为 run_subagents_parallel 的 assistant
        // 消息数。为 0 说明折叠范围内从未实际派发子代理；>0 说明曾派发（不区分是否
        // 成功回填）。该值是稳定整数（对固定折叠区间而言不随每轮新增消息变化），
        // 写入摘要不破坏前缀缓存安全性。
        //
        // 2026-10-17 会话修复：同时收集这些调用的 tool_call id。折叠后
        // assistant(tool_calls) 消息本身被摘要替换，模型只剩「派发过 N 次」
        // 这句叙述、拿不到任何取回键，于是 read_tool_result 缺 id 失败、
        // 已回填的结论被弃用。聚合结果以 tc.id 为键存入 tool_result_store
        // （asynchronous completion 的 call_id 即 tc.id），因此把最近几个 id
        // 写进摘要即可恢复取回链路。只留最近 3 个，限制摘要体积；对固定折叠
        // 区间字节稳定。
        let mut folded_subagent_calls = 0usize;
        let mut folded_subagent_ids: Vec<String> = Vec::new();
        for m in &middle_msgs {
            if m.role != "assistant" {
                continue;
            }
            let Some(tcs) = m.tool_calls.as_ref() else {
                continue;
            };
            if !tcs
                .iter()
                .any(|tc| tc.function.name == "run_subagents_parallel")
            {
                continue;
            }
            folded_subagent_calls += 1;
            for tc in tcs
                .iter()
                .filter(|tc| tc.function.name == "run_subagents_parallel" && !tc.id.is_empty())
            {
                folded_subagent_ids.push(tc.id.clone());
            }
        }
        if folded_subagent_ids.len() > 3 {
            let excess = folded_subagent_ids.len() - 3;
            folded_subagent_ids.drain(..excess);
        }
        // v1.0.555：只把**此刻确实仍可取回**的 id 写进摘要。
        //
        // 【会话实证】session_202611060915358590001：折叠摘要列出
        // `chatcmpl-tool-82240e29283cf5a9` 等 id，模型照抄去调
        // read_tool_result 却报「本会话从未以该 id 保留过任何内容」——该 id
        // 是参数被截断、从未真正派发成功的失败调用，store 里根本没有条目。
        // 摘要把「调用过」与「取回过」混为一谈，等于主动派模型去踩一个必败调用。
        // 只保留 `store_result` 里真实存在的 id：批完成时以 `call_id`（即 tc.id）
        // 为键写入（`impl_async.rs:148`），所以 tc.id 就是合法取回键。
        // 注意不要拿 `get_batch(id)` 来判：`register_batch` 以**批次 UUID** 为键，
        // tc.id 永远查不到（独立审查实证的死分支）。
        // 全部失效时走下方的「字面量查最近批次」兜底，不再给误导性清单。
        folded_subagent_ids
            .retain(|id| sinocode_tools::tool_result_store::get_result(id).is_some());

        // ── 折叠区间的「已落盘改动」：只认 tool_calls，不依赖助手可见正文 ─────
        // 2026-12-21 会话实证：整轮 71 步全是「思考 + 工具调用」，70 条助手消息
        // 正文为空（content=null）；10:09–10:14 的 12 次 edit_file 在折叠后一条
        // 不剩，摘要只落下「折叠点之后主要是工具调用与只读探查，没有产生新的
        // 实质结论」的兜底句——模型据此重建状态、重复推导十余分钟。
        // 参照 DSH `compaction-basic/src/recent-messages.ts`：工具调用与结果按
        // 文本记账（`[Tool call]`/`[Tool result]`），不依赖助手正文。这里只取
        // 「写工具 + 目标文件」，正文细节仍以原文为准。
        // 写工具统一按别名表归一（`write_file`/`Write`/`apply_patch` 等都已收编为
        // `edit_file`，见 `sinocode_tools::types::resolve_tool_name`）。
        const WRITE_TOOL: &str = "edit_file";
        let failed_call_ids: std::collections::HashSet<&str> = middle_msgs
            .iter()
            .filter(|m| m.role == "tool")
            .filter(|m| {
                let t = m.content.as_text();
                t.starts_with("编辑失败") || t.contains("执行失败")
            })
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        // (工具名, 路径, 是否曾有失败)；保持首次出现顺序，对固定折叠区间字节稳定。
        let mut applied_changes: Vec<(String, String, bool)> = Vec::new();
        let mut applied_index: std::collections::HashMap<(String, String), usize> =
            std::collections::HashMap::new();
        for m in &middle_msgs {
            let Some(tcs) = m.tool_calls.as_ref() else {
                continue;
            };
            for tc in tcs {
                let name = sinocode_tools::types::resolve_tool_name(&tc.function.name);
                if name != WRITE_TOOL {
                    continue;
                }
                let path = serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                    .ok()
                    .and_then(|v| {
                        v.get("file_path")
                            .or_else(|| v.get("path"))
                            .and_then(|p| p.as_str())
                            .map(|p| p.replace('\\', "/"))
                    })
                    .unwrap_or_else(|| "（未解析到路径）".to_string());
                let key = (name.to_string(), path);
                let failed = failed_call_ids.contains(tc.id.as_str());
                match applied_index.get(&key) {
                    Some(&i) => {
                        applied_changes[i].2 |= failed;
                    }
                    None => {
                        applied_index.insert(key.clone(), applied_changes.len());
                        applied_changes.push((key.0, key.1, failed));
                    }
                }
            }
        }

        for msg in middle_msgs {
            match msg.role.as_str() {
                "user" => {
                    let user_raw = msg.content.as_text().to_string();
                    // 记忆检索注入的 `<retrieved_context>…</retrieved_context>` 不是用户
                    // 意图，压缩摘要里必须剥掉，否则会被标成「根任务（最早用户指令）」——
                    // 2026-11-29 15:58 会话就因此把一条 39 天前的 provider 配置记忆
                    // 当成本轮任务，后续全程围绕错误的根任务自证。
                    let user_plain =
                        crate::session_store::strip_retrieved_context_blocks(&user_raw);
                    // 合成摘要不是用户意图：跳过采集，避免「摘要的摘要」递归。
                    // 头部合成消息已在前面钉住，这里防御的是不在最前部的残留。
                    let is_synthetic = crate::agent::is_agent_injected_user_message(&msg)
                        || user_plain.starts_with(COLLAPSED_SUMMARY_MARKER)
                        || user_plain.starts_with(META_SUMMARY_MARKER);
                    if !is_synthetic {
                        if first_user_text.is_none() {
                            first_user_text = Some(user_plain.clone());
                        }
                        last_user_text = Some(user_plain);
                    }
                    // 用户指令完整保留（永不截断）。用户消息是任务意图的唯一来源，
                    // 一旦截断丢失，模型就忘了"P0/P1/P2 共 32 个问题"这种关键清单，
                    // 后续指令都会跑偏。assistant/tool 消息可按压力裁剪，但用户消息不可。
                    compressed_middle.push(msg);
                }
                "assistant" => {
                    // 调用 todo_write / plan 等关键状态工具的消息完整保留
                    // 因为 tool_calls arguments 里包含了完整的 todo 列表 JSON
                    let has_critical_tool_call = msg.tool_calls.as_ref().is_some_and(|tcs| {
                        tcs.iter().any(|tc| {
                            let name = tc.function.name.as_str();
                            name == "todo_write" || name == "plan_mode" || name == "task_write"
                        })
                    });
                    if has_critical_tool_call {
                        compressed_middle.push(msg);
                        continue;
                    }
                    // 助手消息压缩到压力对应的字符上限
                    let text = msg.content.as_text();
                    if text.contains(ASSISTANT_SUMMARIZED_MARKER) {
                        compressed_middle.push(msg);
                        continue;
                    }
                    // 字节冻结：已是 `[摘要] …` 产物的消息不再二次摘要。
                    // 否则压力等级收紧（assistant_limit 300→200→120）会对同一条
                    // 消息反复重写，历史中部字节变动击穿其后全部前缀缓存。
                    if !text.trim().is_empty() {
                        let t = text.to_string();
                        // v1.0.642：断言「检查点/记忆已过期」的元评论不是进展。
                        // 摘要里的这类句子会长期存活（锚定摘要字节不变），让模型
                        // 即使检查点消失后仍继续复读「记忆过期」框架（13:26 reset 实证）。
                        let stale_meta = Self::is_stale_memory_claim(&t);
                        if first_assistant_text.is_none() && !stale_meta {
                            first_assistant_text = Some(t.clone());
                        }
                        // v1.0.603：`[最近进展]` 必须取**实质结论**，而不是套路铺垫句。
                        // 2026-11-27 GUI 会话实证：210 条有正文的 assistant 消息里 114 条
                        // 是「我继续复核/先确认/继续完成…」这类 ≤120 字的开场白。旧实现
                        // 只要非空就覆盖，于是折叠摘要的「最近进展」常常是
                        // 「我复核实际 git 状态，并检查本次会话所写代码是否有遗留问题。」
                        // —— 一句待办，而不是结论；模型读到它便继续"复核"，自我续写空转。
                        //
                        // 口径：遇到实质消息就记录；遇到铺垫句**不覆盖**已有记录，
                        // 只在从未记录过时兜底使用（保证标签非空）。这样"最后一条是
                        // 开场白"时，最近进展仍指向最近一条真正的结论。
                        if !stale_meta
                            && (Self::is_substantive_progress(&t) || last_assistant_text.is_none())
                        {
                            last_assistant_text = Some(t.clone());
                        }
                        // 折叠时只保留 first/last 助手陈述会丢掉中间轮次的结论，
                        // 导致模型重新推导同一结论；这里顺手把关键行摘出来备用。
                        Self::collect_findings(&text, &mut middle_findings);
                    }
                    if text.len() > assistant_limit {
                        let truncate_at = content_char_boundary(&text, assistant_limit);
                        compressed_middle.push(ChatMessage {
                            content: MessageContent::text(format!(
                                "[摘要] {}...",
                                &text[..truncate_at]
                            )),
                            ..msg
                        });
                    } else {
                        compressed_middle.push(msg);
                    }
                }
                "tool" => {
                    // PRUNE_PROTECTED_TOOLS：关键工具结果永不裁剪
                    if let Some(tc_id) = &msg.tool_call_id {
                        if let Some(tool_name) = tool_call_name_map.get(tc_id) {
                            if PRUNE_PROTECTED_TOOLS.contains(&tool_name.as_str()) {
                                compressed_middle.push(msg);
                                continue;
                            }
                        }
                    }

                    let text = msg.content.as_text();

                    // 在压缩前收集原始的 FILE_READ_META 信息
                    if text.starts_with("[FILE_READ_META:") {
                        if let Some(meta_end) = text.find("]\n") {
                            let meta = &text[..=meta_end];
                            // 已钉住的头部汇总里出现过的 META 不再重复收录，
                            // 否则每轮都会追加一条内容高度重复的汇总消息。
                            if !pinned_text.contains(meta) {
                                file_read_metas.push(meta.to_string());
                            }
                        }
                    }

                    // 检查是否包含 FILE_READ_META 标记 - 智能保留文件读取结果
                    if text.starts_with("[FILE_READ_META:") {
                        file_read_count += 1;

                        if file_read_count <= MAX_FULL_FILE_READS {
                            // 前 N 个文件读取结果，根据大小决定保留策略
                            if let Some(meta_end) = text.find("]\n") {
                                let meta_section = &text[..=meta_end + 1];
                                let content_after_meta = &text[meta_section.len()..];
                                let total_len = content_after_meta.len();

                                // 对于 <= 100K 字符的文件，完全保留
                                // 对于更大的文件，保留头尾各 5000 字符
                                if total_len <= 100_000 {
                                    // 小型文件，完全保留
                                    compressed_middle.push(msg);
                                } else {
                                    // 大型文件，保留头尾
                                    let tail_len = std::cmp::min(5000, total_len / 4);
                                    let head_len = std::cmp::min(5000, total_len - tail_len);
                                    let head_truncate =
                                        content_char_boundary(content_after_meta, head_len);
                                    // 尾部起始索引必须回退到字符边界，否则 slice 会落在多字节 UTF-8 字符中间 panic
                                    let tail_start = content_after_meta
                                        .floor_char_boundary(total_len.saturating_sub(tail_len));

                                    compressed_middle.push(ChatMessage {
                                        content: MessageContent::text(format!(
                                            "[工具结果已压缩] {}{}\n...[中间 {} 字符已省略]...\n{}",
                                            meta_section,
                                            &content_after_meta[..head_truncate],
                                            total_len.saturating_sub(head_len + tail_len),
                                            &content_after_meta[tail_start..]
                                        )),
                                        ..msg
                                    });
                                }
                            } else {
                                compressed_middle.push(msg);
                            }
                        } else {
                            // 超过限制的文件读取结果，只保留 META 信息
                            if let Some(meta_end) = text.find("]\n") {
                                let meta_section = &text[..=meta_end + 1];
                                compressed_middle.push(ChatMessage {
                                    content: MessageContent::text(format!(
                                        "[工具结果已压缩] {}[该文件正文已因上下文压缩被省略：META 只代表「读过」，\
                                         不代表内容还在上下文里。确需原文请重新读取，\
                                         但不要重复读取相同的文件/相同的行范围]",
                                        meta_section
                                    )),
                                    ..msg
                                });
                            } else {
                                compressed_middle.push(ChatMessage {
                                    content: MessageContent::text(
                                            "[工具结果已压缩] [文件读取结果因上下文压缩被省略；确需原文请重新读取，但不要重复读取相同的行范围]",
                                        ),
                                    ..msg
                                });
                            }
                        }
                        continue;
                    }

                    // 关键状态类工具结果（todo/plan/task tree）完整保留
                    // 这些是任务进度的核心标记，不能截断
                    let is_critical_state = text.contains("任务列表已更新")
                        || (text.contains("[x]") && text.contains("[ ]"))
                        || text.contains("[PLAN]")
                        || text.contains("[TASK_TREE]");
                    if is_critical_state {
                        compressed_middle.push(msg);
                        continue;
                    }

                    // 非文件读取的工具结果截断到压力对应的字符上限
                    if text.contains(TOOL_COMPACTED_MARKER) {
                        compressed_middle.push(msg);
                        continue;
                    }
                    // 字节冻结：已是 `[工具结果已压缩]` 产物的不再二次截断
                    // （tool_limit 随压力 200→150→80 收紧，否则同一条结果被反复重写）
                    // 未超上限的结果必须原样保留：旧实现缺长度守卫，短结果每轮都被
                    // 加上「[工具结果已压缩] 」前缀并改写历史，既误导模型又作废前缀缓存。
                    if text.len() > tool_limit {
                        let truncate_at = content_char_boundary(&text, tool_limit);
                        compressed_middle.push(ChatMessage {
                            content: MessageContent::text(format!(
                                "[工具结果已压缩] {}",
                                &text[..truncate_at]
                            )),
                            ..msg
                        });
                    } else {
                        compressed_middle.push(msg);
                    }
                }
                _ => compressed_middle.push(msg),
            }
        }

        // 如果中间消息仍然太多，只保留摘要
        if compressed_middle.len() > max_messages / 2 {
            // 【前缀缓存】摘要头部刻意不写「N 条用户消息 / M 条工具结果」这类精确计数：
            // 该计数每轮随新增消息递增，而折叠摘要位于历史前部，一旦数字变化，
            // 其后所有消息的前缀缓存全部作废（openai 协议对前缀字节零容忍）。
            // 改用定性的「已折叠」表述：信息量不减，字节跨轮稳定。
            //
            // v1.0.603：标题必须**声明自身是历史区间摘要**，并指向更靠后的最新摘要。
            // 会话里同时存在多条摘要（锚定的旧摘要 + 本轮新增）时，旧摘要的
            // `[最近进展]` 指的是"它的区间末尾"，不是"当前最新状态"。旧标题
            // 「保留关键结论与最近进展」让模型把历史区间当成现状，于是拿 40 分钟前
            // 那句待办继续复核（17:17–17:43 共 73 次 git status）。
            let mut summary = String::from(COLLAPSED_SUMMARY_MARKER);
            summary.push_str(
                "已折叠的历史区间, 仅代表该区间内的结论；当前最新状态见更靠后的摘要/原文]",
            );
            // v1.0.495：子代理派发状态声明——折叠摘要里若混杂了「子代理超时/轮询/回填」
            // 之类的历史叙述，模型容易泛化成「子代理结果已拿到、别再派」，从而在后续
            // 需要派发时只口头复述旧结论而不实际调用 run_subagents_parallel（会话
            // 2026-10-04 实测缺陷）。这里在摘要头部做一次明确的「派发状态」声明。
            // 统计量 folded_subagent_calls 已在 `for msg in middle_msgs` 所有权转移
            // 循环之前计算好（避免 E0382 borrow of moved value），此处直接引用。
            match folded_subagent_calls {
                0 => summary.push_str(
                    "\n[子代理派发状态: 折叠范围内从未调用 run_subagents_parallel。若后续任务需要并行探索，须重新实际派发，不要假定子代理结果已拿到。]",
                ),
                n => {
                    summary.push_str(&format!(
                        "\n[子代理派发状态: 折叠范围内曾调用 run_subagents_parallel 共 {n} 次。已回填的结论可复用；若需新的并行探索，须重新实际派发，不要假定此前的结果仍有效。]",
                    ));
                    // 2026-10-17 会话修复：给出可用的取回入口。原摘要只声明
                    // 「派发过 N 次」，折叠后既没有 id 也没有查询方式，模型只能
                    // 凭记忆复述或盲猜参数（会话实证：read_tool_result 只传
                    // intent 直接失败）。
                    if folded_subagent_ids.is_empty() {
                        summary.push_str(
                            "\n[子代理结果取回: 用 read_tool_result(tool_call_id=\"run_subagents_parallel\") 可读取最近批次的聚合结果或进度；参数名必须是 tool_call_id（或别名 id），不可省略。]",
                        );
                    } else {
                        summary.push_str(&format!(
                            "\n[子代理结果取回: 用 read_tool_result(tool_call_id=\"<id>\") 读取对应批次的完整聚合结果；可用 id: {}。参数名必须是 tool_call_id（或别名 id），不可省略；若 id 已失效，改用字面量 \"run_subagents_parallel\" 查询最近批次。]",
                            folded_subagent_ids.join(", ")
                        ));
                    }
                }
            }
            // "失忆"修复：折叠时保留用户指令与助手方案/进展，防止后续轮次丢失任务上下文
            // 恰好一条（first==last）时不重复输出
            let mut pushed_cap = |label: &str, text: &str| {
                if text.trim().is_empty() {
                    return;
                }
                let capped = if text.chars().count() > COLLAPSE_KEEP_TEXT_CAP {
                    let cut: String = text.chars().take(COLLAPSE_KEEP_TEXT_CAP).collect();
                    format!("{}…", cut)
                } else {
                    text.to_string()
                };
                summary.push('\n');
                summary.push_str(label);
                summary.push_str(":\n");
                summary.push_str(&capped);
                summary.push('\n');
            };
            // 方案/规划（最早助手陈述）通常承载 P0/P1/P2 等任务拆分，必须保留
            if let Some(ref a) = first_assistant_text {
                pushed_cap("[规划/方案（助手最早陈述）]", a);
            }
            // 根任务指令。已钉住历史摘要时，本段最早用户消息只是续段指令，
            // 真正的根任务在上游摘要里，不能张冠李戴。
            if let Some(ref u) = first_user_text {
                pushed_cap(
                    if pinned_msgs.is_empty() {
                        "[根任务（最早用户指令）]"
                    } else {
                        "[本段最早用户指令]"
                    },
                    u,
                );
            }
            // 最近的进展/总结 + 最近用户指令（避免与上面重复输出）
            //
            // v1.0.603：折叠段的"最近进展"与"最早方案"可能是同一条（折叠段只剩
            // 一条实质消息时），此时旧实现会整段跳过、导致**「最近进展」标签缺失**
            // —— 模型看到的是只有"最早方案"的摘要，于是把那句旧方案当成最新状态继续
            // 推进。这里改为：折叠段无可用的最新进展时，先回落到**保留窗口里**
            // （原文就在下文）最近一条实质消息，并明确标注它已在原文里；仍无则
            // 明确说明"折叠点之后是工具调用与只读探查，无新的实质结论"，
            // 而不是沉默或输出空标签。
            // 已落盘改动：助手正文为空时，这是**唯一**能证明「本区间确实改过文件」
            // 的证据（2026-12-21 会话：12 次 edit_file 曾被折叠成「没有实质结论」）。
            // 【前缀缓存】刻意不写「共 N 次 / M 个文件」这类计数：它随折叠区间增长
            // 每轮递增，而摘要位于历史前部，数字一变其后前缀缓存全部作废。改为只列
            // 去重后的「工具: 路径」（按首次出现顺序，对固定区间字节稳定）。
            if !applied_changes.is_empty() {
                let mut listing = String::from("来源是工具调用；助手正文为空也照样记账。\n");
                for (tool, path, failed) in applied_changes.iter().take(12) {
                    if *failed {
                        listing.push_str(&format!("- {tool}: {path}（曾有调用失败）\n"));
                    } else {
                        listing.push_str(&format!("- {tool}: {path}\n"));
                    }
                }
                if applied_changes.len() > 12 {
                    // 不写具体条数：计数随折叠区间增长而变，会击穿其后前缀缓存。
                    listing.push_str("- …其余写操作未列出\n");
                }
                pushed_cap("[本区间已落盘改动]", &listing);
            }
            let mut recent_progress_written = false;
            if let Some(ref a) = last_assistant_text {
                if Some(a) != first_assistant_text.as_ref() {
                    // v1.0.603：标签写明「本区间」，避免模型把历史区间的进展当成当前状态。
                    pushed_cap("[本区间末尾进展]", a);
                    recent_progress_written = true;
                }
            }
            if !recent_progress_written {
                // 反向找最近一条**实质** assistant 陈述（保留窗口里往往是"最后
                // 一条是开场白、实质结论在它前一条"的形态）。
                let fallback = recent_msgs
                    .iter()
                    .rev()
                    .filter(|m| m.role == "assistant")
                    .map(|m| m.content.as_text().to_string())
                    .find(|t| !Self::is_stale_memory_claim(t) && Self::is_substantive_progress(t));
                match fallback {
                    Some(t) => {
                        let mut note = t;
                        note.push_str(
                            "\n（此条出自折叠点之后的原文，原文仍在下方上下文里，\
                             可直接引用，不要据本摘要重新推导）",
                        );
                        pushed_cap("[本区间末尾进展]", &note);
                    }
                    None => {
                        // 折叠点之后没有实质结论：显式说明，避免模型把旧方案当最新状态。
                        // 但**确有写操作**时不能说「没有实质结论」：那会把已落盘的改动
                        // 抹掉（2026-12-21 会话：12 次 edit_file 被折叠成这句，模型随后
                        // 重建状态、重复推导十余分钟）。
                        if applied_changes.is_empty() {
                            pushed_cap(
                                "[折叠点之后的进展]",
                                "折叠点之后主要是工具调用与只读探查，没有产生新的实质结论；\
                                 如需了解细节请阅读下方原文，不要回到重新推导已完成的结论。",
                            );
                        } else {
                            pushed_cap(
                                "[本区间末尾进展]",
                                "本区间没有助手正文，但确有写操作（清单见上方\
                                 「本区间已落盘改动」）；这些改动已经落盘，\
                                 不要当成「还没开始改」重新推导。",
                            );
                        }
                    }
                }
            }
            if let Some(ref u) = last_user_text {
                if Some(u) != first_user_text.as_ref() {
                    pushed_cap("[最近用户指令]", u);
                }
            }
            // 中间轮次的发现/结论清单：不保留会让模型重新推导同一结论（死循环诱因之一）
            if !middle_findings.is_empty() {
                let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
                let mut listing = String::new();
                for finding in &middle_findings {
                    if !seen.insert(finding.as_str()) {
                        continue;
                    }
                    if listing.chars().count() + finding.chars().count() > COLLAPSE_FINDINGS_CAP {
                        break;
                    }
                    listing.push_str("- ");
                    listing.push_str(finding);
                    listing.push('\n');
                }
                if !listing.is_empty() {
                    summary.push_str(
                        "\n[历史发现/结论清单（来自已被折叠的中间轮次，可直接复用，不要重新推导）]\n",
                    );
                    summary.push_str(&listing);
                }
            }
            // 在摘要中保留文件读取元信息，防止 LLM 重复读取文件
            if !file_read_metas.is_empty() {
                summary.push_str("\n[文件读取记录]:\n");
                for meta in &file_read_metas {
                    summary.push_str(meta);
                    summary.push('\n');
                }
                summary.push_str(
                    "注意: 上述文件【读取过】，但其正文可能已被上下文压缩省略（META 只代表读过，\
                     不代表内容还在上下文里）。确需原文请直接重新读取，但不要重复读取相同的\
                     文件/相同的行范围；已经得出的结论请直接复用上方[历史发现/结论清单]，\
                     不要重新推导一遍。\n",
                );
            }
            // 折叠摘要是引擎注入的上下文，不是用户真实输入：必须带 agent-injected
            // 标记，否则展示层（is_agent_injected_user_message）把它渲染成用户气泡，
            // 摘要里折叠进来的助手结论/系统内容会被误显示成「用户输入」
            // （session_202612271410466360000 实证：任务总结被当成用户输入）。
            compressed_middle = vec![ChatMessage::user_injected(&summary)];
        } else if !file_read_metas.is_empty() {
            // 即使中间消息不太多，也将 META 信息汇总添加为一条元信息消息
            // 这样 LLM 有一个集中的文件读取记录
            let mut meta_summary = String::from(META_SUMMARY_MARKER);
            meta_summary.push_str(":\n");
            for meta in &file_read_metas {
                meta_summary.push_str(meta);
                meta_summary.push('\n');
            }
            meta_summary.push_str(
                "注意: 上述文件【读取过】，但其正文可能已被上下文压缩省略（META 只代表读过，\
                 不代表内容还在上下文里）。确需原文请直接重新读取，但不要重复读取相同的\
                 文件/相同的行范围，也不要重复推导已经得出的结论。\n",
            );
            // 插入到中间消息的最前面。同折叠摘要：引擎注入的元信息，不是用户输入，
            // 带 agent-injected 标记避免被渲染成用户气泡。
            compressed_middle.insert(0, ChatMessage::user_injected(&meta_summary));
        }

        // 重新组装：钉住的头部合成摘要保持原字节、原位置
        *messages = system_msgs;
        messages.extend(pinned_msgs);
        messages.extend(compressed_middle);
        messages.extend(recent_msgs);
        // 后置清理：移除压缩后产生的孤立 tool_result
        // 压缩可能删除了 assistant(tool_calls) 但保留了对应的 tool_result，
        // 导致 API 400 "tool role without previous assistant tool call"
        // 使用严格顺序检查（活跃集合），而非全局累积集合：
        // 遇到 assistant(tool_calls) 时重置集合并填入新 ID，遇到非 tool 消息时清空集合，
        // tool 消息响应后从集合中移除 ID。这能正确处理"被其他消息隔断的 tool 消息"。
        let mut active_tc_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut remove_indices: Vec<usize> = Vec::new();
        for (i, msg) in messages.iter().enumerate() {
            match msg.role.as_str() {
                "assistant" => {
                    if let Some(ref tcs) = msg.tool_calls {
                        if !tcs.is_empty() {
                            active_tc_ids.clear();
                            for tc in tcs {
                                active_tc_ids.insert(tc.id.clone());
                            }
                        } else {
                            active_tc_ids.clear();
                        }
                    } else {
                        active_tc_ids.clear();
                    }
                }
                "tool" => {
                    let tc_id = msg.tool_call_id.as_deref().unwrap_or("");
                    if !active_tc_ids.contains(tc_id) {
                        remove_indices.push(i);
                    } else {
                        active_tc_ids.remove(tc_id);
                    }
                }
                _ => {
                    active_tc_ids.clear();
                }
            }
        }
        for &i in remove_indices.iter().rev() {
            messages.remove(i);
        }

        // 后置清理2：为有 tool_calls 但缺少 tool_result 的 assistant 消息补占位
        let mut insert_pairs: Vec<(usize, String)> = Vec::new();
        for (i, msg) in messages.iter().enumerate() {
            if msg.role == "assistant" {
                if let Some(ref tcs) = msg.tool_calls {
                    for tc in tcs {
                        let has_result = messages[i + 1..]
                            .iter()
                            .any(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(&tc.id));
                        if !has_result {
                            insert_pairs.push((i + 1, tc.id.clone()));
                        }
                    }
                }
            }
        }
        for (pos, tc_id) in insert_pairs.into_iter().rev() {
            let pos = pos.min(messages.len());
            messages.insert(pos, ChatMessage::tool_result(&tc_id, "[工具调用未完成]"));
        }

        true
    }

    /// 第 3 层压缩：微压缩冗长的工具输出
    ///
    /// 对标 microcompactMessages (query.ts:414)
    ///
    /// 与第 1 层的区别：
    /// - 第 1 层是硬截断，简单粗暴
    /// - 第 3 层是智能压缩，保留关键信息
    ///
    /// 策略：
    /// - 搜索结果：只保留文件名和匹配行，移除上下文行
    /// - 文件内容：只保留函数签名和关键注释
    /// - 命令输出：只保留最后 N 行（通常包含结果）
    #[allow(clippy::ptr_arg)]
    pub fn microcompact_messages(messages: &mut Vec<ChatMessage>) -> usize {
        let mut total_saved = 0;
        // 最近 2 条工具结果不参与微压缩：同一轮里的推理几乎总依赖最新输出。
        let last_tool_idx = messages.iter().rposition(|m| m.role == "tool");

        for (idx, msg) in messages.iter_mut().enumerate() {
            if msg.role != "tool" {
                continue;
            }

            let text = msg.content.as_text_cow();
            let original_len = text.len();
            if original_len < 1000 {
                continue; // 短结果不需要微压缩（原 2000 偏低，1000 覆盖中等长度工具输出）
            }

            // 错误栈的根因常在中段（会话 B/C 实证），含错误特征的输出不剪。
            let looks_like_error = text.contains("ParserError")
                || text.contains("Exception")
                || text.contains("error:")
                || text.contains("denied")
                || text.contains("failed")
                || text.contains("退出码: 1");
            let is_recent = last_tool_idx.is_some_and(|last| idx + 2 > last);
            if is_recent || looks_like_error {
                continue;
            }

            let mut compacted = microcompact_tool_output(&text);
            if compacted.len() < original_len {
                // 裁剪前把原文存入全局工具结果缓存，并附上确定性取回指引。
                // 否则原文在 self.messages 里被原地覆盖，模型永远拿不回中段。
                if let Some(id) = msg.tool_call_id.clone() {
                    sinocode_tools::tool_result_store::store_result(&id, &text);
                    sinocode_tools::tool_result_store::protect_ids(std::slice::from_ref(&id));
                    if compacted.contains("字节已省略")
                        || compacted.contains("字节因紧急压缩被截断")
                    {
                        compacted.push_str(&format!(
                            "\n[完整内容可用 read_tool_result(tool_call_id=\"{}\") 分页取回]\n",
                            id
                        ));
                    }
                }
                total_saved += original_len - compacted.len();
                msg.content = MessageContent::text(compacted);
            }
        }

        total_saved
    }

    /// 获取当前 Token 使用比率
    pub fn usage_ratio(&self) -> f64 {
        let budget = self.builder.budget();
        // 防止 total_capacity 为 0 时产生 NaN 污染下游决策
        if budget.total_capacity == 0 {
            return 0.0;
        }
        budget.used as f64 / budget.total_capacity as f64
    }

    /// 基于模型 API 实际返回的本次推理输入 Token（prompt_tokens）计算上下文使用率。
    ///
    /// 背景：`budget.used` 仅是 PromptBuilder 内部静态部分的累计估算，在 Agent 循环中
    /// 各轮对话/工具结果直接追加到 `self.messages`，并不经过 builder，因此 `usage_ratio()`
    /// 长期停留在初始静态值（如 Ctx 恒为 1%~2%），与实际上下文占用严重不符。
    ///
    /// 此方法以模型真实报告的输入 Token 为基准，能如实反映多轮对话后上下文窗口的占用。
    pub fn usage_ratio_for_prompt(&self, prompt_tokens: usize) -> f64 {
        let budget = self.builder.budget();
        // 防止 total_capacity 为 0 时产生 NaN 污染下游决策
        if budget.total_capacity == 0 {
            return 0.0;
        }
        // 以 API 返回的实际输入 Token 为准，比内部估算更真实；
        // 个别模型可能返回异常小值，用当前内部用量做下限保护（不为 0）
        let used = prompt_tokens.max(budget.used);
        (used as f64 / budget.total_capacity as f64).clamp(0.0, 1.0)
    }

    /// 计算当前已使用的固定 token 数（系统提示词 + 项目指令等固定部分）
    ///
    /// 固定部分包括：系统指令、沙箱配置、开发者指令、项目指令、目录指令、
    /// Skills 元数据、活跃规则。这些部分不随对话变化。
    pub fn fixed_tokens_used(&self) -> usize {
        let mut total = 0;
        for msg in &self.builder.messages {
            match msg.source {
                MessageSource::System
                | MessageSource::Sandbox
                | MessageSource::Developer
                | MessageSource::Project
                | MessageSource::Directory
                | MessageSource::Skills
                | MessageSource::Rules => {
                    total += TokenCounter::count_tokens(&msg.content);
                }
                _ => {}
            }
        }
        total
    }

    /// 获取动态可用预算（对话历史 + 工具结果可用的共享池）
    ///
    /// 总预算 - 预留缓冲 - 已使用的固定部分 = 动态可用
    pub fn dynamic_budget_available(&self) -> usize {
        let fixed_used = self.fixed_tokens_used();
        self.builder.budget.available_dynamic_with_used(fixed_used)
    }

    /// 估算当前总 token 使用量（固定部分 + 动态部分）
    pub fn total_tokens_used(&self) -> usize {
        let mut total = self.fixed_tokens_used();
        for msg in &self.builder.messages {
            match msg.source {
                MessageSource::Conversation
                | MessageSource::User
                | MessageSource::ToolResult
                | MessageSource::Assistant => {
                    total += TokenCounter::count_tokens(&msg.content);
                }
                _ => {}
            }
        }
        total
    }

    /// 获取当前 Token 数（估算）
    pub fn current_tokens(&self) -> usize {
        self.builder.token_usage()
    }

    /// 执行自动压缩
    ///
    /// 1. 保存重要信息到长期记忆
    /// 2. 压缩对话历史
    /// 3. 更新 builder 内部状态
    /// 4. 返回压缩后的消息列表和压缩结果
    pub fn auto_compact(
        &mut self,
        messages: &[ChatMessage],
    ) -> (Vec<ChatMessage>, CompactionResult) {
        let tokens_before = self.current_tokens();
        let messages_before = messages.len();

        // 提取需要保存到长期记忆的重要信息
        let mut saved_to_memory = Vec::new();
        for msg in messages {
            if msg.role == "assistant" {
                let extracted = extract_assistant_info(&msg.content.as_text());
                for decision in extracted.decisions {
                    saved_to_memory.push(decision);
                }
            }
        }

        // 执行压缩
        let compressed = self.compact(messages);

        // 更新 builder 状态：清空旧消息，添加压缩后的消息
        self.builder.messages.clear();
        self.builder.budget.used = 0;

        // 添加压缩后的摘要作为系统消息
        if let Some(ref summary) = self.compacted_summary {
            let summary_tokens = TokenCounter::count_tokens(summary);
            self.builder.budget.used += summary_tokens;
            self.builder.messages.push(PromptMessage {
                role: "system".to_string(),
                // v1.0.394：与 LLM 压缩路径统一信封标记
                content: Self::summary_envelope_content(summary, false),
                source: MessageSource::System,
                priority: 1,
            });
        }

        // 保留最近的消息（条数对齐配置的 keep_recent_count，而非硬编码 4）
        // 修复：将 tool 消息降级为 user 消息（加 [工具结果] 前缀），
        // 因为 PromptMessage 不存储 tool_call_id，转换后会产生孤立 tool 消息
        let recent_count = compressed
            .len()
            .min(self.builder.budget().keep_recent_count);
        for msg in compressed.iter().rev().take(recent_count).rev() {
            let tokens = TokenCounter::count_tokens(&msg.content.as_text());
            self.builder.budget.used += tokens;
            let (role, content, source) = if msg.role == "tool" {
                (
                    "user".to_string(),
                    format!("[工具结果] {}", msg.content.as_text()),
                    MessageSource::User,
                )
            } else {
                let source = match msg.role.as_str() {
                    "system" => MessageSource::System,
                    "user" => MessageSource::User,
                    "assistant" => MessageSource::Assistant,
                    _ => MessageSource::Conversation,
                };
                (msg.role.clone(), msg.content.as_text(), source)
            };
            self.builder.messages.push(PromptMessage {
                role,
                content,
                source,
                priority: 8,
            });
        }

        let tokens_after = self.current_tokens();

        // 计算压缩的对话轮数（非系统消息）
        let rounds_compacted = messages_before
            .saturating_sub(compressed.iter().filter(|m| m.role != "system").count());

        let result = CompactionResult {
            tokens_before,
            tokens_after,
            tokens_saved: tokens_before.saturating_sub(tokens_after),
            saved_to_memory,
            rounds_compacted,
        };

        (compressed, result)
    }

    /// 获取压缩后的消息列表（从 builder 中获取）
    ///
    /// 保留段优先使用压缩时留存的原始 `ChatMessage`（[`Self::compacted_keep`]）：
    /// `PromptMessage` 不存 `tool_calls` / `tool_call_id`，从 builder 反向重建会把
    /// `assistant(tool_calls)` 与 tool 结果降级为普通文本，模型因此失去「某个
    /// 工具调用的结果」这层关系（Pi 用「cut 点不切工具对 + 保留原始条目」避免）。
    /// 只有没有留存原始消息时（旧状态 / 会话恢复后）才退回 builder 重建，
    /// 并保持历史行为：孤立 tool 消息降级为带 `[工具结果]` 前缀的 user 消息。
    pub fn compacted_messages(&self) -> Vec<ChatMessage> {
        if !self.compacted_keep.is_empty() {
            let mut out: Vec<ChatMessage> = self
                .builder
                .messages
                .iter()
                .filter(|pm| pm.role == "system")
                .map(Self::prompt_message_to_chat)
                .collect();
            out.extend(self.compacted_keep.iter().cloned());
            return out;
        }
        self.builder
            .messages
            .iter()
            .map(|pm| {
                if pm.role == "tool" {
                    ChatMessage {
                        id: None,
                        role: "user".to_string(),
                        content: MessageContent::text(format!("[工具结果] {}", pm.content)),
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                        reasoning_content: None,
                        thinking_signature: None,
                        timestamp_secs: None,
                    }
                } else {
                    Self::prompt_message_to_chat(pm)
                }
            })
            .collect()
    }

    /// PromptMessage → ChatMessage（文本消息，无工具字段）
    fn prompt_message_to_chat(pm: &PromptMessage) -> ChatMessage {
        ChatMessage {
            id: None,
            role: pm.role.clone(),
            content: MessageContent::text(pm.content.clone()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        }
    }

    /// 重置上下文管理器
    pub fn reset(&mut self) {
        self.builder.reset();
        self.compacted_summary = None;
        self.compaction_count = 0;
        self.tokens_at_last_compaction = 0;
        self.llm_compaction_disabled = false;
        self.compaction_records.clear();
        self.compacted_keep.clear();
        self.summary_hierarchy.clear();
        self.session_summary = None;
    }

    /// 清除遗留的压缩摘要状态（保留 builder 对话本身）。
    ///
    /// R28-FIX(会话/任务隔离)：`compacted_summary` / `session_summary` 是会跨压缩、
    /// 并可能经会话持久化（from_parts/to_parts）残留的字段。若一个 GUI 新任务复用了
    /// 一个恢复的会话，其 compacted_summary 里装的是数小时前旧任务的摘要（例如用户
    /// 报告的"用 CLI 修改 readme 的总结"）。此时若本次压缩的 LLM 调用失败降级、未产出
    /// 新摘要，上层强制续行提醒会回退读取这个残留的旧摘要，模型便把它误当当前任务的
    /// 完成总结输出——"压缩后立即结束任务并输出无关总结"的根源。故每个新任务入口
    /// 必须清除之。
    pub fn clear_compaction_state(&mut self) {
        self.compacted_summary = None;
        self.compaction_count = 0;
        // 冷却闸门与无效熔断是**任务级**状态，必须随新任务入口一起重置，
        // 否则上一任务触发的熔断会误伤后续任务。
        self.tokens_at_last_compaction = 0;
        self.llm_compaction_disabled = false;
        self.compaction_records.clear();
        self.compacted_keep.clear();
        self.summary_hierarchy.clear();
        self.session_summary = None;
        // builder 里的摘要条目一并移除：否则字段清空后 builder 仍留着一份
        // 「孤儿摘要」，下一轮 prompt 会继续携带它（与 R28 隔离意图相反）。
        // 删除时必须同步扣减 `budget.used`，否则被删条目仍占额度，
        // 压缩水位虚高会提前触发下一轮压缩。
        let mut removed_tokens = 0usize;
        self.builder.messages.retain(|m| {
            let is_envelope = Self::is_compaction_summary_envelope(&m.content);
            if is_envelope {
                removed_tokens += TokenCounter::count_tokens(&m.content);
            }
            !is_envelope
        });
        self.builder.budget.used = self.builder.budget.used.saturating_sub(removed_tokens);
    }

    /// 只重置**任务级**闸门（冷却水位 / 无效熔断），保留摘要本体。
    ///
    /// 用于「同一会话的续轮」：前端每轮新建引擎时会把上下文快照灌回，
    /// 若入口仍无条件 `clear_compaction_state()`，刚恢复的摘要会被立刻抹掉，
    /// 压缩语义只能活一轮（TUI/GUI 长任务「继续」多轮的典型退化）。
    /// 冷却水位是任务级指标，跨任务必须归零，故单独提供这个入口。
    pub fn reset_task_compaction_gates(&mut self) {
        self.tokens_at_last_compaction = 0;
        self.llm_compaction_disabled = false;
    }

    /// 直接对一段对话消息执行 LLM 语义压缩（供手动 /compact 在 Agent 非运行态调用）。
    ///
    /// 复用 [`ContextManager::compact_with_llm`] 压缩引擎，与运行中 Agent 的
    /// `step_compact` 走同一压缩路径，保证自动与手动压缩语义一致。
    /// 系统消息完整保留在最前，对话消息被 LLM 摘要替换为压缩后消息。
    ///
    /// # 返回
    /// 压缩摘要（`compacted_summary`）。若无需压缩（无对话消息/未生效）返回 `None`。
    pub async fn compact_conversation_direct(
        messages: &mut Vec<ChatMessage>,
        provider: &dyn ModelProvider,
        directives: &str,
    ) -> CoreResult<Option<String>> {
        Self::compact_conversation_direct_with_budget(messages, provider, directives, None).await
    }

    /// 同 [`Self::compact_conversation_direct`]，但允许显式覆盖摘要输出上限。
    ///
    /// 供手动 `/compact` 与「按 provider/model 策略表」对齐：这样用户在策略表里
    /// 声明的 `max_tokens` 在空闲压缩路径上同样生效，而不是只在运行中生效。
    pub async fn compact_conversation_direct_with_budget(
        messages: &mut Vec<ChatMessage>,
        provider: &dyn ModelProvider,
        directives: &str,
        max_tokens_override: Option<u32>,
    ) -> CoreResult<Option<String>> {
        // 历史里可能已有一条摘要信封（重复 /compact、快照回灌）：它的正文既是
        // 增量摘要的起点，也是输出里必须被新信封替换掉的旧条目。原样留在
        // `system_msgs` 里会与新信封并存，让下一轮 prompt 带两份摘要——重复
        // `/compact` 后摘要逐次翻倍的根因。先取出正文，再从 system 段剥离。
        let mut previous_summary: Option<String> = None;
        for m in messages.iter() {
            if m.role != "system" {
                continue;
            }
            let text = m.content.as_text();
            if Self::is_compaction_summary_envelope(&text) && previous_summary.is_none() {
                previous_summary = Self::extract_summary_body(&text);
            }
        }
        let system_msgs: Vec<ChatMessage> = messages
            .iter()
            .filter(|m| {
                m.role == "system" && !Self::is_compaction_summary_envelope(&m.content.as_text())
            })
            .cloned()
            .collect();
        let conv: Vec<ChatMessage> = messages
            .iter()
            .filter(|m| m.role != "system")
            .cloned()
            .collect();
        if conv.is_empty() {
            return Ok(None);
        }

        let budget = TokenBudget::for_model(provider.context_window());
        // 阈值设为 usize::MAX：逐条 add 时不触发内部自动压缩，
        // 统一由下方显式调用 compact_with_llm 一次性完成语义摘要。
        let mut ctx = ContextManager::new(budget, usize::MAX);
        // 旧摘要作为「增量摘要」的起点：`compact_with_llm_budgeted` 据
        // `compacted_summary` 决定是否走 UPDATE_SUMMARIZATION 提示，丢掉它会让
        // 重复 /compact 把已折叠的旧内容重新概括一遍（且更短、信息更少）。
        ctx.compacted_summary = previous_summary;
        for m in system_msgs.iter() {
            let _ = ctx.builder_mut().add_system_prompt(m.content.as_text());
        }
        for m in conv.iter() {
            match m.role.as_str() {
                "user" => {
                    let _ = ctx.builder_mut().add_user_message(m.content.as_text());
                }
                "assistant" => {
                    let _ = ctx.builder_mut().add_assistant_message(m.content.as_text());
                }
                "tool" | "tool_result" => {
                    let _ = ctx.builder_mut().add_tool_result(m.content.as_text());
                }
                _ => {
                    let _ = ctx.builder_mut().add_conversation(m.content.as_text());
                }
            }
        }

        // R27-FIX: 传入真实对话消息（与此前 compact_with_llm 签名变更保持一致），
        // 确保 LLM 摘要基于实际对话而非 builder 中的系统提示词。
        let (_llm_ok, llm_usage) = ctx
            .compact_with_llm_budgeted(
                messages,
                provider,
                provider.default_model(),
                directives,
                max_tokens_override,
            )
            .await?;
        // v1.0.392：压缩调用同样计费，记入全局用量账本（此路径无 AgentLoop 归属）
        if let Some(u) = llm_usage {
            crate::agent::record_aux_usage(
                "compaction-direct",
                provider.default_model(),
                provider.provider_type(),
                &u,
            );
        }
        let compacted: Vec<ChatMessage> = ctx
            .compacted_messages()
            .into_iter()
            // 摘要信封也是 role=system（finalize_llm_compaction 插入，含
            // `[已压缩历史摘要]` 标记）。原始 system 提示由 system_msgs 单独保留，
            // 这里只过滤掉它们；必须保留摘要信封，否则空闲 /compact 后历史只剩
            // 原始 system + 尾部，被摘要的旧对话语义永久丢失。运行态 step_compact
            // 走同一 compacted_messages() 但不过滤，行为一致。
            .filter(|m| {
                m.role != "system" || Self::is_compaction_summary_envelope(&m.content.as_text())
            })
            .collect();
        if compacted.is_empty() || compacted.len() >= conv.len() {
            return Ok(None);
        }

        let mut out = Vec::with_capacity(system_msgs.len() + compacted.len());
        out.extend(system_msgs);
        out.extend(compacted);
        // P3（v1.0.619）：compact_conversation_direct 内部经 prompt_message_to_chat
        // 重建消息，会丢 stable id / tool_calls / tool_call_id。这里按尾部逐字比对
        // 把未改动的尾部消息继承回原 id，避免所有调用方（GUI /compact 空闲路径、
        // CLI /compact、precompact_for_model_switch）在压缩后拿到 id 不稳定的消息。
        // 不处理则 /rewind、导出、checkpoint 全部指向错误历史条目。
        crate::session_store::carry_over_message_ids(messages, &mut out);
        *messages = out;
        Ok(ctx.compacted_summary.clone())
    }

    /// 使用 LLM 生成压缩摘要
    ///
    /// 参考 上下文压缩：使用 LLM 摘要替代关键词匹配
    /// 保留更多语义信息。如果模型不可用则降级到关键词压缩。
    ///
    /// # 返回
    /// - `Ok(true)`: LLM 语义摘要成功生成并生效
    /// - `Ok(false)`: 未能使用 LLM（无对话/降级到规则关键词压缩），返回给调用方以便记录准确诊断
    /// - `Err(e)`: provider 调用层出错
    ///
    /// Pi 式迭代式结构化 LLM compaction（严格参照 earendil-works/pi 的 generateSummary + completeSummarization）
    ///
    /// 与此前被 DISABLED 的版本的关键区别：
    /// 1. **固定结构化格式**（Goal / Constraints / Progress(Done/InProgress/Blocked) / Key Decisions / Next Steps / Critical Context），
    ///    而非让 LLM 自由发挥，避免 "compaction makes model dumber"。
    /// 2. **迭代式更新**：已有 previous summary 时，用 UPDATE_SUMMARIZATION_INSTRUCTIONS 提示 LLM
    ///    PRESERVE 所有旧内容 + ADD 新进度 + UPDATE Progress 分区，而非每次从零生成。
    /// 3. **summary 是独立的 LLM 请求**：把对话历史序列化为纯文本（role + content + tool_calls），
    ///    用 `<conversation>` 标签包裹，LLM 不会把它当作待继续的对话。
    /// 4. **安全检查**：finish_reason 不能是 length（摘要不完整），LLM 不能尝试调用 tool（summary 任务是纯文本生成）。
    /// 5. **经济性 token 预算**：max_tokens = min(0.8 * reserve, provider.max_output_tokens())。
    /// 6. **cacheRetention 概念**：compaction 是一次性请求，当前 sinocode provider 层还没独立 cacheRetention 选项，
    ///    但已通过独立的系统提示 + 单独的 user 消息确保其不与正常 agent run 的 prompt 结构重合。
    pub async fn compact_with_llm(
        &mut self,
        messages: &[ChatMessage],
        provider: &dyn ModelProvider,
        model: &str,
        directives: &str,
        // 保留在签名中以稳定调用方接口（压缩请求不传工具，强制纯文本输出）
        _tools: Option<&[ToolDefinition]>,
    ) -> CoreResult<(bool, Option<Usage>)> {
        self.compact_with_llm_budgeted(messages, provider, model, directives, None)
            .await
    }

    /// 同 [`Self::compact_with_llm`]，但允许显式覆盖摘要输出上限（token）。
    ///
    /// 供按 provider/model 的压缩策略表（`ModelCompactionPolicy.max_tokens`）真正
    /// 生效使用：覆盖值会与「0.8 × 预留」「绝对上限」「provider 上限」三者取 min，
    /// 不会突破任何硬边界。
    pub async fn compact_with_llm_budgeted(
        &mut self,
        messages: &[ChatMessage],
        provider: &dyn ModelProvider,
        model: &str,
        directives: &str,
        max_tokens_override: Option<u32>,
    ) -> CoreResult<(bool, Option<Usage>)> {
        // ── 1. 准备工作：提取待压缩消息 + 读取已有摘要（迭代式） ──
        // 过滤掉 system / fewshot / 已有的 summary 信封（避免递归嵌套）。
        // v1.0.394：信封统一为「[已压缩历史摘要]」，同时兼容旧版本残留的
        // 「[会话摘要]」「[压缩的对话摘要]」前缀（判定收敛到 is_compaction_summary_envelope）。
        let is_summary_envelope = Self::is_compaction_summary_envelope;
        let to_summarize: Vec<&ChatMessage> = messages
            .iter()
            .filter(|m| {
                m.role != "system"
                    && m.name.as_deref() != Some("fewshot")
                    && !matches!(m.content, MessageContent::Text(ref s) if is_summary_envelope(s))
            })
            .collect();

        if to_summarize.is_empty() {
            debug!("compact_with_llm: 无待压缩消息，跳过");
            return Ok((false, None));
        }

        let previous_summary = self
            .compacted_summary
            .clone()
            .filter(|s| !s.trim().is_empty());
        let is_incremental = previous_summary.is_some();

        // v1.0.414 S4：文件清单（对标 Pi compaction file-operations）。
        // 从待压缩消息程序化提取本轮 read_file / write_file / edit_file 路径，
        // 与旧摘要内嵌清单合并，实现跨压缩累积；清单不交给模型生成。
        let mut file_manifest = crate::file_manifest::FileManifest::parse_embedded(
            previous_summary.as_deref().unwrap_or(""),
        );
        file_manifest.merge(crate::file_manifest::extract_from_messages(&to_summarize));

        debug!(
            "compact_with_llm: LLM 摘要启动, messages={}, is_incremental={}",
            to_summarize.len(),
            is_incremental
        );

        // ── 2. 序列化对话历史为纯文本（Pi 的 serializeConversation 等效） ──
        let conversation_text = Self::serialize_conversation_to_text(&to_summarize);

        // ── 3. 构建 prompt ──
        // Pi 的做法：独立的 LLM 请求 —— 系统提示 + 一条 user 消息
        // user 消息 = <conversation>历史</conversation> + (若增量) <previous-summary>旧摘要</previous-summary> + 指令
        let prompt_text = Self::build_compaction_prompt(
            &conversation_text,
            previous_summary.as_deref(),
            directives,
        );

        // ── 4. 计算 token 预算（Pi 的 0.8 * reserveTokens 等效） ──
        let capacity = self.builder.budget().total_capacity;
        // 20% 预留（Pi 默认 16384 ≈ 0.08 * 200K）
        // v1.0.394：摘要输出绝对上限 6000 token。旧公式在 200K 窗口放行 32K，
        // 实测摘要膨胀到 9K-15K 字符、压缩后水位不降反升（22 连压的推手之一）。
        let reserve_tokens: u32 = (capacity as f64 * 0.20) as u32;
        // 覆盖值只能**收紧**上限，不能替换掉「0.8 × 预留」这一档；否则策略表
        // 配一个偏大的 max_tokens 就能突破压缩预算（文档承诺三者取 min）。
        let reserve_cap = (reserve_tokens as f64 * 0.80) as u32;
        let max_tokens = std::cmp::min(
            std::cmp::min(
                max_tokens_override
                    .map(|o| o.min(reserve_cap))
                    .unwrap_or(reserve_cap),
                COMPACTION_SUMMARY_MAX_TOKENS,
            ),
            provider.max_output_tokens(),
        );

        // ── 5. 发起 LLM 摘要请求 ──
        let summary_messages = vec![
            ChatMessage::system("You are a conversation summarizer. Your task is to create a structured context checkpoint summary that another LLM will use to continue the work. Output ONLY the structured summary, nothing else. Do NOT try to continue the conversation or call any tools."),
            ChatMessage::user(&prompt_text),
        ];

        let request = ChatRequest {
            // 压缩摘要请求与主会话同路由键：这不是为了复用**前缀**（summarizer 的
            // system 与主会话不同，命中不了），而是让同一会话的辅助请求落到同一缓存
            // 区，避免它们被散列到别处挤占/污染其它会话的缓存（v1.0.640）。
            prompt_cache_key: self
                .session_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(crate::cache_tracker::session_cache_key),
            model: model.to_string(),
            messages: summary_messages,
            tools: None, // 摘要任务严禁工具
            tool_choice: None,
            max_tokens: Some(max_tokens.max(512)),
            temperature: Some(0.0), // 摘要要稳定
            stream: None,
            stop: None,
            extended_thinking: None,
            reasoning_effort: None,
            cancel_token: None,
            structured_output: None,
        };

        let response = match provider.chat(request).await {
            Ok(r) => r,
            Err(e) => {
                warn!("compact_with_llm: LLM 调用失败，回退规则式压缩: {}", e);
                self.compacted_summary = None;
                return Ok((false, None));
            }
        };

        // ── 6. 安全检查（Pi 的 getSummarizationFailure 等效） ──
        let choice = match response.choices.first() {
            Some(c) => c,
            None => {
                warn!("compact_with_llm: 空响应，回退规则式压缩");
                self.compacted_summary = None;
                return Ok((false, None));
            }
        };

        // 拒绝 finish_reason=length（Pi 明确拒绝 length stop）
        if choice.finish_reason == "length" {
            warn!(
                "compact_with_llm: 摘要 hit token cap (length stop, max_tokens={}), 拒绝不完整摘要",
                max_tokens
            );
            self.compacted_summary = None;
            return Ok((false, None));
        }

        // 拒绝 LLM 调用工具（Pi 检查 toolCall）
        let assistant_msg = &choice.message;
        match assistant_msg.content {
            MessageContent::Text(ref text) if !text.trim().is_empty() => {
                // OK
            }
            _ => {
                warn!("compact_with_llm: 摘要响应无有效文本");
                self.compacted_summary = None;
                return Ok((false, None));
            }
        }

        // ── 7. 保存摘要 + 调用 finalize_llm_compaction 做收尾 ──
        // v1.0.414 S4：先剥离模型模仿输出的 <read-files>/<modified-files>
        // 段（权威清单由程序追加），再为清单预留字符预算后做硬上限截断。
        let raw_summary = assistant_msg.content.as_text().trim().to_string();
        let manifest_suffix = file_manifest.render();
        let body_budget =
            COMPACTION_SUMMARY_MAX_CHARS.saturating_sub(manifest_suffix.chars().count() + 2);
        let mut summary_text = Self::cap_summary_text(
            crate::file_manifest::FileManifest::strip_embedded(&raw_summary),
            body_budget,
        );
        summary_text.push_str(&manifest_suffix);

        // ── 7a. Shrink validation（对标 DSH compaction-basic region.ts:423-428）：
        // 摘要必须比「被替换的历史段」小，否则白压。
        // 计算口径：摘要 token 估算 vs 待压缩消息 token 估算。
        // 若摘要 ≥ 被替换段，拒绝本次 LLM 摘要，回退到规则式压缩（auto_compact），
        // 避免「压了反而更大」的最后一类根因。
        let shadowed_owned: Vec<ChatMessage> = to_summarize.iter().map(|m| (*m).clone()).collect();
        let shadowed_tokens = Self::estimate_messages_tokens(&shadowed_owned);
        let framed_summary_tokens = TokenCounter::count_tokens(&summary_text);
        if framed_summary_tokens >= shadowed_tokens {
            warn!(
                "compact_with_llm: 摘要 {} token ≥ 被替换段 {} token（shrink validation 失败），\
                 拒绝 LLM 摘要，回退规则式压缩",
                framed_summary_tokens, shadowed_tokens
            );
            self.compacted_summary = None;
            return Ok((false, None));
        }

        debug!(
            "compact_with_llm: LLM 摘要成功, chars={}, is_incremental={}, manifest(read={}, modified={}), shrink {} → {} token",
            summary_text.chars().count(),
            is_incremental,
            file_manifest.read.len(),
            file_manifest.modified.len(),
            shadowed_tokens,
            framed_summary_tokens,
        );

        // finalize 内部会做：摘要 + 用户消息摘录 + verbatim tail 裁剪 + 重建 builder
        self.finalize_llm_compaction(messages, summary_text, is_incremental, None);

        // v1.0.392：回传本次压缩调用的真实 usage，供调用方计入任务统计/用量账本
        Ok((true, Some(response.usage)))
    }

    /// 序列化对话为纯文本（Pi 的 serializeConversation 等效）
    ///
    /// 把 ChatMessage 列表序列化为 LLM 能理解的文本，避免模型
    /// 把对话当作待继续的会话（compaction 是纯总结任务）。
    /// 同时保留足够的信息：role + content + tool_calls + tool_result。
    ///
    /// v1.0.394：① 剥离模型自产的 `<summary-start>` 进度摘要块——它们是模型
    /// 每轮自写的总结，确定性进度摘要已覆盖任务状态，喂给摘要器只会被逐字复述
    /// （实测摘要随 22 连压滚到 15K 字符）；② 单条消息字符上限，防止一条巨型
    /// 工具输出（网页/子代理报告）主导整篇摘要、撑爆 compaction 请求。
    fn serialize_conversation_to_text(messages: &[&ChatMessage]) -> String {
        let mut buf = String::new();
        for m in messages {
            buf.push_str(&match m.role.as_str() {
                "user" => {
                    let raw = m.content.as_text();
                    let text = Self::cap_serialized_text(&raw, COMPACTION_SERIALIZE_MSG_CAP_CHARS);
                    if text.trim().is_empty() {
                        continue;
                    }
                    format!("[USER]\n{}\n\n", text)
                }
                "assistant" => {
                    // 先剥自产摘要块，再做单条上限
                    let stripped = Self::strip_self_summary_blocks(&m.content.as_text());
                    let text =
                        Self::cap_serialized_text(&stripped, COMPACTION_SERIALIZE_MSG_CAP_CHARS);
                    // tool_calls 也序列化进去
                    let tool_calls_text: String = if let Some(ref tcs) = m.tool_calls {
                        tcs.iter()
                            .map(|tc| {
                                format!(
                                    "  TOOL_CALL: {} args={}",
                                    tc.function.name, tc.function.arguments
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        String::new()
                    };
                    if text.trim().is_empty() && tool_calls_text.is_empty() {
                        continue;
                    }
                    format!(
                        "[ASSISTANT]\n{}{}{}\n\n",
                        text,
                        if !tool_calls_text.is_empty() {
                            "\n"
                        } else {
                            ""
                        },
                        tool_calls_text
                    )
                }
                "tool" => {
                    let text = Self::cap_serialized_text(
                        &m.content.as_text(),
                        COMPACTION_SERIALIZE_MSG_CAP_CHARS,
                    );
                    let tool_name = m.name.as_deref().unwrap_or("unknown");
                    let tool_call_id = m.tool_call_id.as_deref().unwrap_or("");
                    format!(
                        "[TOOL_RESULT] (tool={}, call_id={})\n{}\n\n",
                        tool_name, tool_call_id, text
                    )
                }
                "system" => continue, // system prompt 不进入 compaction summary
                other => {
                    let text = Self::cap_serialized_text(
                        &m.content.as_text(),
                        COMPACTION_SERIALIZE_MSG_CAP_CHARS,
                    );
                    format!("[{}]\n{}\n\n", other.to_uppercase(), text)
                }
            });
        }
        buf.trim_end().to_string()
    }

    /// 剥离模型在自主循环中自产的 `<summary-start>..<summary-end>` 进度摘要块。
    /// 无结束标签的残留块（截断/中断）同样从头移除到文末。
    ///
    /// 压缩收尾（`enforce_context_ceiling` 第 2 级）会就地改写保留段 assistant
    /// 消息，归档归属判定（`CompactionArchivedMsg::removed_between`）需要同一
    /// 口径识别「剥离前后是同一条消息」，故为 crate 内可见。
    pub(crate) fn strip_self_summary_blocks(text: &str) -> String {
        const START: &str = "<summary-start>";
        const END_TAG: &str = "<summary-end>";
        if !text.contains(START) {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find(START) {
            out.push_str(&rest[..start]);
            let after = &rest[start + START.len()..];
            match after.find(END_TAG) {
                Some(end) => rest = &after[end + END_TAG.len()..],
                // 无闭合标签：块后内容全部丢弃（都是摘要正文）
                None => {
                    rest = "";
                    break;
                }
            }
        }
        out.push_str(rest);
        out.trim().to_string()
    }

    /// 单条消息字符上限：保留头部 3/4 + 尾部 1/4，中间以省略标记连接。
    fn cap_serialized_text(text: &str, max_chars: usize) -> String {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= max_chars {
            return text.to_string();
        }
        let head: String = chars[..max_chars * 3 / 4].iter().collect();
        let tail: String = chars[chars.len() - max_chars / 4..].iter().collect();
        format!(
            "{}\n[...单条消息超长，中段 {} 字符已在压缩输入阶段截断...]\n{}",
            head,
            chars.len() - max_chars,
            tail
        )
    }

    /// 摘要字符硬上限：尽量在换行（其次句末标点）边界截断。
    fn cap_summary_text(text: String, max_chars: usize) -> String {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= max_chars {
            return text;
        }
        let mut cut = max_chars;
        // 在末 400 字符窗口内找最后一个换行边界（注意按「字符」计数，
        // 不能用字节偏移——CJK 字符 3 字节会把 cut 推出 max_chars）。
        let window_start = max_chars.saturating_sub(400);
        let window: String = chars[window_start..max_chars].iter().collect();
        if let Some((byte_pos, _)) = window
            .char_indices()
            .rev()
            .find(|&(_, c)| c == '\n' || c == '\r')
        {
            let rel_chars = window[..byte_pos].chars().count();
            cut = window_start + rel_chars;
        }
        let mut out: String = chars[..cut].iter().collect();
        out.push_str("\n\n[注：摘要达字符上限，更早的细节已截断；需要时可从文件路径重新获取。]");
        out
    }

    /// 构建 compaction prompt（Pi 的 SUMMARIZATION_PROMPT / UPDATE_SUMMARIZATION_PROMPT 等效）
    ///
    /// 有 previous_summary 时用迭代式 UPDATE 指令，而非从零生成。
    fn build_compaction_prompt(
        conversation_text: &str,
        previous_summary: Option<&str>,
        directives: &str,
    ) -> String {
        // 两份指令共用的输出预算（原先各自内嵌一份，重复占用提示词体积）
        const OUTPUT_BUDGET: &str = r#"OUTPUT BUDGET (hard requirement):
- Terse bullets, at most ~4000 Chinese characters total.
- NEVER paste file contents, code blocks, logs, HTML, or verbatim tool output; reference by path/name and state the key fact in one short line.
- Merge repeated actions (e.g. multiple file reads) into one bullet.
- If the previous summary already has a detail, mention it at most once briefly."#;

        let initial_prompt = r#"Create a structured context checkpoint summary that another LLM will use to continue the work.

Use this EXACT format:

## Goal
[What is the user trying to accomplish? Multiple items if the session covers different tasks.]

## Constraints & Preferences
- [Constraints, preferences, or requirements mentioned by user]
- [Preserve security-relevant instructions VERBATIM: forbidden operations, sensitive files or data, credential rules]
- [If user requests conflict, keep the latest and note what changed]
- [Or "(none)"]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered next actions]

## Critical Context
- [Data, examples, or references needed to continue]
- [Or "(none)"]

Keep each section concise. Preserve exact file paths, function names, and error messages.
Quote the most recent explicit user request VERBATIM under Critical Context, so the next LLM knows exactly where work left off.
Never invent details: write "not specified" if the conversation does not state something."#;

        let update_prompt = r#"Update the existing structured summary with new information. RULES:
- PRESERVE all existing information from the previous summary
- ADD new progress, decisions, and context from the new messages
- UPDATE Progress: move completed items from "In Progress" to "Done"
- UPDATE "Next Steps" based on what was accomplished
- PRESERVE exact file paths, function names, and error messages
- Remove items that are no longer relevant
- **MERGE, DO NOT FORWARD VERBATIM**: the <previous-summary> block is a PRIOR checkpoint. Do not copy it forward verbatim — it is already in this summary's structure. Preserve still-true facts, drop stale ones, and merge newer information into a single consolidated summary under the same structure. Never nest a <compaction count> block inside another <compaction count> block; that is the recursive-growth bug that caused 21 consecutive compactions in one session.

Use this EXACT format:

## Goal
[Preserve existing goals; add new ones if the task expanded]

## Constraints & Preferences
- [Preserve existing, add new ones discovered]
- [Keep security-relevant instructions VERBATIM: forbidden operations, sensitive paths, credential rules]

## Progress
### Done
- [x] [Previously done AND newly completed items]

### In Progress
- [ ] [Current work — update based on progress]

### Blocked
- [Current blockers — remove if resolved]

## Key Decisions
- **[Decision]**: [Brief rationale] (preserve all previous, add new)

## Next Steps
1. [Update based on current state]

## Critical Context
- [Preserve important context, add new if needed]

Keep each section concise. Preserve exact file paths, function names, and error messages."#;

        let mut prompt = String::new();
        prompt.push_str(&format!(
            "<conversation>\n{}\n</conversation>\n\n",
            conversation_text
        ));

        if let Some(prev) = previous_summary {
            prompt.push_str(&format!(
                "<previous-summary>\n{}\n</previous-summary>\n\n",
                prev
            ));
            prompt.push_str(update_prompt);
        } else {
            prompt.push_str(initial_prompt);
        }
        prompt.push_str("\n\n");
        prompt.push_str(OUTPUT_BUDGET);

        if !directives.trim().is_empty() {
            prompt.push_str(&format!("\n\nAdditional focus: {}", directives.trim()));
        }

        // 提示词的最后一句必须是禁调工具约束：它放在 directives 之后，保证
        // 追加的用户指令不会把这条硬约束挤到中间。
        prompt.push_str(
            "\n\nREMINDER: Respond with the structured summary only. Do NOT call any tools.",
        );

        prompt
    }

    /// P2.8（v1.0.618）：测试暴露 build_compaction_prompt（生产路径走 compact_with_llm，
    /// 不直接调用本方法；仅测试断言 6 段固定结构 + 「合并而非转发」指令不被回退移除）。
    #[cfg(test)]
    fn build_compaction_prompt_for_test(
        conversation_text: &str,
        previous_summary: Option<&str>,
        directives: &str,
    ) -> String {
        Self::build_compaction_prompt(conversation_text, previous_summary, directives)
    }

    /// P0-2b：尝试用预生成轮次摘要拼装压缩摘要（零 LLM 调用）
    ///
    /// 条件（全部满足才返回 Some）：
    /// 1. 存在预生成摘要，且水位线签名与当前消息列表匹配（未被重建/截断）；
    /// 2. 预生成摘要覆盖的源 token ≥ MIN_FOLD_TOKENS（经济性）；
    /// 3. 水位线之后、verbatim tail 之前的未覆盖中段足够小
    ///    （< TURN_DIGEST_MIN_TOKENS，否则值得回退 LLM 增量摘要）。
    ///
    /// 拼装结果 = 旧 compacted_summary（若有）+ 各轮预生成摘要，受
    /// PREPARED_DIGESTS_MAX_CHARS 上限约束（超限从最旧截断）。
    ///
    /// 目前仅单元测试覆盖（生产压缩走 LLM 管线），gated 到 cfg(test) 以消除
    /// 正常构建的 dead_code 警告。
    #[cfg(test)]
    fn assemble_prepared_digest_summary(&self, messages: &[ChatMessage]) -> Option<String> {
        let non_system: Vec<&ChatMessage> = messages
            .iter()
            .filter(|m| m.role != "system" && m.name.as_deref() != Some("fewshot"))
            .collect();
        let mut store = self.prepared_digests.lock().ok()?;
        if store.digests.is_empty() {
            return None;
        }
        let (_, w) = self.validate_digest_watermark(&mut store, &non_system);
        if w == 0 {
            return None;
        }

        // 经济性：预生成摘要覆盖的源 token 总量
        let covered_tokens: usize = store.digests.iter().map(|d| d.source_tokens).sum();
        if covered_tokens < MIN_FOLD_TOKENS {
            return None;
        }

        // verbatim tail 预算（v1.0.394：与 finalize_llm_compaction 一致，锚定阈值）
        let capacity = self.builder.budget().total_capacity;
        let threshold = self.builder.compaction_threshold().min(capacity);
        let tail_budget_tokens = ((threshold as f64 * RECENT_TAIL_THRESHOLD_RATIO) as usize)
            .clamp(RECENT_TAIL_MIN_TOKENS, RECENT_TAIL_MAX_TOKENS);

        // 倒序累积确定 tail 起点（近似 finalize 的选择逻辑）
        let mut accumulated = 0usize;
        let mut tail_from = non_system.len();
        for (i, m) in non_system.iter().enumerate().rev() {
            accumulated += estimate_message_tokens_approx(m);
            tail_from = i;
            if accumulated >= tail_budget_tokens {
                break;
            }
        }

        // 未覆盖中段：水位线之后、tail 之前
        let middle_tokens: usize = if w < tail_from {
            non_system[w..tail_from]
                .iter()
                .map(|m| estimate_message_tokens_approx(m))
                .sum()
        } else {
            0
        };
        if middle_tokens >= TURN_DIGEST_MIN_TOKENS {
            debug!(
                "assemble_prepared_digest_summary: 未覆盖中段约 {} token 过大，回退 LLM 摘要",
                middle_tokens
            );
            return None;
        }

        // 拼装：旧摘要（若有）+ 各轮预生成摘要
        let mut parts: Vec<String> = Vec::new();
        if let Some(prev) = self
            .compacted_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            parts.push(prev.to_string());
        }
        parts.extend(store.digests.iter().map(|d| d.summary.clone()));
        let mut merged = parts.join("\n\n");
        if merged.chars().count() > PREPARED_DIGESTS_MAX_CHARS {
            let total = merged.chars().count();
            let keep: String = merged
                .chars()
                .skip(total - PREPARED_DIGESTS_MAX_CHARS)
                .collect();
            merged = format!("[更早的预生成摘要已因体积上限截断]\n{}", keep);
        }
        Some(merged)
    }

    /// 压缩收尾：系统消息 + token 预算制 verbatim tail + 重建 builder
    ///
    /// 从 compact_with_llm 提取，LLM 摘要路径与预生成摘要快路径共用。
    fn finalize_llm_compaction(
        &mut self,
        messages: &[ChatMessage],
        summary: String,
        incremental: bool,
        summary_msg_pos: Option<usize>,
    ) {
        // 用户消息硬保证段（确定性追加，不依赖 LLM 自觉）
        let mut summary = summary;
        {
            const RECENT_USER_KEEP: usize = 3;
            const RECENT_USER_CHARS: usize = 500;
            const OLD_USER_CHARS: usize = 200;
            const MAX_USER_MSGS: usize = 30;
            const MAX_SECTION_CHARS: usize = 6_000;

            let mut user_msgs: Vec<String> = messages
                .iter()
                .filter(|m| {
                    m.role == "user"
                        && m.name.as_deref() != Some("fewshot")
                        && !crate::agent::is_agent_injected_user_message(m)
                })
                .map(|m| m.content.as_text())
                .filter(|t| !t.trim().is_empty())
                .collect();

            if !user_msgs.is_empty() {
                if incremental {
                    if summary_msg_pos.is_some() {
                        let keep = MAX_USER_MSGS.min(10);
                        if user_msgs.len() > keep {
                            let skip = user_msgs.len() - keep;
                            user_msgs.drain(0..skip);
                        }
                    }
                } else if user_msgs.len() > MAX_USER_MSGS {
                    let skip = user_msgs.len() - MAX_USER_MSGS;
                    user_msgs.drain(0..skip);
                }

                let n = user_msgs.len();
                let mut section = String::from(
                    "\n\n<user-messages>\n以下为本会话中用户消息的原文摘录（确定性保留，防止摘要遗漏用户意图）：\n",
                );
                let mut budget_used = section.chars().count();
                let mut dropped_oldest = 0usize;
                // 必须从**最新往最旧**分配预算：最近的 RECENT_USER_KEEP 条优先级最高
                // （配额也最大）。旧实现从最旧往最新遍历、超预算就 continue，导致
                // 预算耗尽时被丢弃的恰是最新几条，却还标「更早的消息」——意图保真
                // 完全反了。这里逆序贪心入选，最后反转回原文顺序输出。
                let mut kept: Vec<(usize, String)> = Vec::new();
                for (idx, msg_text) in user_msgs.iter().enumerate().rev() {
                    let max_chars = if n - idx <= RECENT_USER_KEEP {
                        RECENT_USER_CHARS
                    } else {
                        OLD_USER_CHARS
                    };
                    let snippet: String = msg_text.trim().chars().take(max_chars).collect();
                    let line_len = snippet.chars().count() + 24;
                    if budget_used + line_len > MAX_SECTION_CHARS {
                        dropped_oldest += 1;
                        continue;
                    }
                    budget_used += line_len;
                    kept.push((idx, snippet));
                }
                kept.reverse();
                for (_, snippet) in kept {
                    section.push_str(&format!("<msg>「{}」</msg>\n", snippet));
                }
                if dropped_oldest > 0 {
                    section.push_str(&format!(
                        "<omitted>{} 条更早的用户消息因体积限制未摘录（要点已在上方摘要中）</omitted>\n",
                        dropped_oldest
                    ));
                }
                section.push_str("</user-messages>");
                summary.push_str(&section);
            }
        }

        // 保存系统消息（真实 ChatMessage，按 role 过滤）
        let system_messages: Vec<ChatMessage> = messages
            .iter()
            .filter(|m| m.role == "system")
            .cloned()
            .collect();

        // =================================================================
        // 尾部保留按 token 预算（P1-1：窗口 16%
        // recentTailBudgetRatio / pi keepRecentTokens / MiMo TAIL_BUDGET）
        //
        // 旧实现按固定条数（keep_recent_count=20）：重工具轮次会话中 20 条
        // 可能只有一轮（信息不足），轻聊天会话中 20 条又过长（浪费窗口）。
        // 新实现按 token 预算倒序累积，对齐工具调用配对边界，条数上限仍
        // 保留 keep_recent_count 作为护栏。
        // =================================================================
        let tail_budget_tokens = {
            // v1.0.394：预算锚定 compaction_threshold（旧锚定窗口容量 16%，
            // 100K 阈值下尾部就放 30K token，压缩后水位立刻再触 80% 再压缩线）。
            let capacity = self.builder.budget().total_capacity;
            let threshold = self.builder.compaction_threshold().min(capacity);
            ((threshold as f64 * RECENT_TAIL_THRESHOLD_RATIO) as usize)
                .clamp(RECENT_TAIL_MIN_TOKENS, RECENT_TAIL_MAX_TOKENS)
        };
        let recent_count_cap = self.builder.budget().keep_recent_count * 2;

        let non_system_msgs: Vec<&ChatMessage> = messages
            .iter()
            .filter(|m| m.role != "system" && m.name.as_deref() != Some("fewshot"))
            .collect();

        let mut accumulated = 0usize;
        let mut keep_from_idx = non_system_msgs.len();
        for (i, m) in non_system_msgs.iter().enumerate().rev() {
            accumulated += estimate_message_tokens_approx(m);
            if accumulated >= tail_budget_tokens {
                keep_from_idx = i;
                break;
            }
            keep_from_idx = i;
            if non_system_msgs.len() - i >= recent_count_cap {
                break; // 条数护栏
            }
        }

        // 对齐工具配对边界：若起点落在 tool 消息上，向前回退到对应
        // assistant(tool_calls)（避免孤立 tool result 导致 API 400）
        let mut aligned_idx = keep_from_idx;
        while aligned_idx > 0 && non_system_msgs[aligned_idx].role == "tool" {
            aligned_idx -= 1;
        }

        let mut recent: Vec<ChatMessage> = non_system_msgs
            [aligned_idx.min(non_system_msgs.len())..]
            .iter()
            .map(|m| (*m).clone())
            .collect();

        // 最近 3 个工具结果完整保留判定
        let tool_positions: Vec<usize> = recent
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == "tool")
            .map(|(i, _)| i)
            .collect();
        let recent_full_tools: std::collections::HashSet<usize> =
            tool_positions.iter().rev().take(3).copied().collect();

        // 保留段旧工具结果收缩：更早的大型工具结果替换为省略占位
        // v1.0.394：8000→3000 字符；文案不再鼓励模型立即重新调用工具
        // （今晚会话 registry/ 被反复重读 6 次，正是旧文案诱导的重读空转）。
        const TAIL_TOOL_RESULT_SHRINK_CHARS: usize = 3_000;
        for (idx, msg) in recent.iter_mut().enumerate() {
            if msg.role != "tool" {
                continue;
            }
            if recent_full_tools.contains(&idx) {
                continue;
            }
            let content = msg.content.as_text();
            if content.len() > TAIL_TOOL_RESULT_SHRINK_CHARS {
                let tool_name = msg.name.clone().unwrap_or_else(|| "工具".to_string());
                msg.content = MessageContent::text(format!(
                    "[早期工具结果已省略（{} 字符，工具 {}）：仅当后续确实缺少其中具体细节时才重新获取，请勿仅凭省略标记重复调用。]",
                    content.len(),
                    tool_name
                ));
            }
        }

        // 工具配对规范化：保留 assistant(tool_calls) 与 tool 结果的配对
        // （call_id 精确匹配）；只有无法配对的才降级为 user 占位。
        // 旧实现在此无条件把保留段的**全部** tool 消息降级为 user，模型因此
        // 失去"这是某次工具调用的结果"这层信息，多轮工具场景下容易重复调用。
        Self::normalize_compact_tail_pairing(&mut recent);

        // 保留段有界化（R39-FIX：防连续压缩循环；v1.0.394：临界状态改为有界豁免）
        const MAX_RECENT_MSG_CHARS: usize = 2_000;
        const MAX_RECENT_TOOL_CHARS: usize = 3_000;
        for (idx, msg) in recent.iter_mut().enumerate() {
            let content = msg.content.as_text();
            let is_critical_state = content.contains("任务列表已更新")
                || (content.contains("[x]") && content.contains("[ ]") && content.contains("[~]"))
                || content.contains("[PLAN]")
                || content.contains("[TASK_TREE]");
            // v1.0.394：旧实现对临界状态完全豁免，子代理报告只要含 [x]/[ ]/[~]
            // 标记即可无限驻留（实测单条数十 K token，是压缩后水位不降的主因之一）。
            // 改为有界豁免：状态消息给 4 倍常规上限，既保结构又封顶。
            let limit = match (
                is_critical_state,
                (msg.role == "tool" || content.starts_with("[工具结果]"))
                    && recent_full_tools.contains(&idx),
            ) {
                (true, _) => CRITICAL_STATE_MSG_CHARS,
                (false, true) => MAX_RECENT_TOOL_CHARS,
                (false, false) => MAX_RECENT_MSG_CHARS,
            };
            if content.chars().count() > limit {
                let head: String = content.chars().take(limit * 3 / 4).collect();
                let tail_start = content.chars().count().saturating_sub(limit / 4);
                let tail: String = content.chars().skip(tail_start).collect();
                msg.content = MessageContent::text(format!(
                    "{}\n\n[...中段已截断以控制上下文，完整内容见会话摘要...]\n\n{}",
                    head, tail
                ));
            }
        }

        // v1.0.394：重建前做最后一道确定性达标——压缩后总水位（系统 + 摘要 +
        // 保留段）必须 ≤ 阈值 60%。LLM 摘要不听话、单条工具结果含临界标记
        // 等情况都由这里兜底，从结构上消灭「压完仍超阈值→立刻再压」的死循环。
        let post_target = {
            let capacity = self.builder.budget().total_capacity;
            let threshold = self.builder.compaction_threshold().min(capacity);
            threshold * POST_COMPACTION_TARGET_RATIO / 100
        };
        let system_est: usize = system_messages
            .iter()
            .map(|m| TokenCounter::count_tokens(&m.content.as_text()))
            .sum();
        let summary_est = TokenCounter::count_tokens(&summary);
        let recent_ceiling = post_target
            .saturating_sub(system_est + summary_est)
            .max(2_000);
        let enforce_report = Self::enforce_context_ceiling(&mut recent, recent_ceiling);
        if enforce_report.dropped_messages > 0 || enforce_report.truncated_messages > 0 {
            warn!(
                "LLM 压缩收尾确定性达标：丢弃 {} 条、截断/降级 {} 条，保留段天花板 {} token",
                enforce_report.dropped_messages, enforce_report.truncated_messages, recent_ceiling
            );
        }

        let messages_len_before = messages.len();

        // 用摘要替换历史消息
        self.builder.messages.clear();
        self.builder.budget.used = 0;

        // 恢复系统消息
        for msg in &system_messages {
            let content = msg.content.as_text();
            let tokens = TokenCounter::count_tokens(&content);
            self.builder.budget.used += tokens;
            self.builder.messages.push(PromptMessage {
                role: msg.role.clone(),
                content,
                source: MessageSource::System,
                priority: 0,
            });
        }

        // 插入摘要（含「已压缩历史 / 最近原始对话」边界说明）
        let summary_tokens = TokenCounter::count_tokens(&summary);
        self.builder.budget.used += summary_tokens;
        self.builder.messages.push(PromptMessage {
            role: "system".to_string(),
            // v1.0.394：与规则压缩路径统一使用「[已压缩历史摘要]」标记，
            // 下次压缩的 to_summarize 过滤依赖该标记识别旧摘要信封。
            content: Self::summary_envelope_content(&summary, true),
            source: MessageSource::System,
            priority: 1,
        });

        // 追加最近消息
        for msg in &recent {
            let content = msg.content.as_text();
            let tokens = TokenCounter::count_tokens(&content);
            self.builder.budget.used += tokens;
            self.builder.messages.push(PromptMessage {
                role: msg.role.clone(),
                content,
                source: if msg.role == "user" {
                    MessageSource::User
                } else {
                    MessageSource::Assistant
                },
                priority: 8,
            });
        }

        // 压缩条目化：留存保留段原始消息（配对完整）与一条压缩记录。
        // 保留段是 `compacted_messages()` 的无损来源；记录随 ContextSnapshot
        // 落盘，使「摘要压缩了哪些消息」成为可审计的一等条目。
        self.compacted_keep = recent.clone();
        let messages_after = self.builder.messages.len();
        self.push_compaction_record(CompactionRecord {
            summary: summary.clone(),
            first_kept_index: aligned_idx,
            messages_before: messages.len(),
            messages_after,
            tokens_before: Some(Self::estimate_messages_tokens(messages)),
            mode: "llm".to_string(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
        });

        self.compaction_count += 1;
        self.compacted_summary = Some(summary.clone());

        // 压缩后消息列表被重建，预生成摘要水位线失效，重置（已消费进新摘要）
        self.reset_prepared_digests();

        // 多层级压缩：LLM 摘要也加入分层树
        self.summary_hierarchy.push(summary);
        if self.summary_hierarchy.len() >= self.session_summary_threshold {
            self.promote_to_session_summary();
        }

        debug!(
            "LLM 压缩完成 (第 {} 次), 消息数: {} → {}",
            self.compaction_count,
            messages_len_before,
            self.builder.messages.len()
        );
    }
}
