// =============================================================================
// SinoCode Core - 会话管理
// =============================================================================
// 会话管理负责：
// 1. 会话生命周期管理：创建、保存、恢复
// 2. 会话状态持久化：保存到本地磁盘
// 3. 会话分支：支持从任意点创建分支探索不同方案
// 4. Undo/Redo：支持操作级别的撤销和重做
// =============================================================================

use crate::agent::{AgentLoop, AgentLoopConfig, AgentState};
use crate::context::{ContextManager, TokenBudget};
use crate::error::{CoreError, CoreResult};
use crate::session_store::{
    deserialize_messages_with_ids, ensure_message_ids, serialize_messages_with_ids, SessionData,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sinocode_models::provider::ModelProvider;
use sinocode_models::types::ChatMessage;
use sinocode_tools::executor::ToolExecutor;
use std::sync::Arc;
use tracing::info;
use uuid::Uuid;

// =============================================================================
// 品牌化标识符（P1-2，branded-id 思路）
// =============================================================================

/// 唯一的会话 ID（品牌新类型）
///
/// 使用 UUID v4 确保全局唯一性；GUI 也可传入可读格式 `{项目名}_{时间戳}`。
///
/// P1-2：字段私有化（原为 `pub String`，编译期零防护，可与任意 String/其他
/// 业务 ID 混用）。跨边界（DTO/HTTP/Tauri command）一律先转 String，进出
/// core 只走 `From<String>/From<&str>`/`as_str()` 这一条路径。
/// `#[serde(transparent)]` 保证线格式与裸 String 完全一致（旧数据直读）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(String);

impl SessionId {
    /// 生成新的会话 ID（UUID v4 格式，CLI 内部使用）
    ///
    /// GUI 端通过 `generate_session_id()` 生成可读格式 `{项目文件夹名}_{YYYYMMDDHHMMSS}`，
    /// 用 `SessionId::from_string(...)` 构造。此处的 new() 仅用于 CLI / 内部自动生成场景。
    pub fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    /// 从字符串构造（兼容 UUID 格式和可读格式）
    pub fn from_string(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// 借用内部字符串（用于 HashMap<_, _> 按 `&str` 查找等场景，见 Borrow<str>）
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

/// DTO/传输边界统一转换路径：String → 品牌 ID
impl From<String> for SessionId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for SessionId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// DTO/传输边界统一转换路径：品牌 ID → String
impl From<SessionId> for String {
    fn from(value: SessionId) -> Self {
        value.0
    }
}

impl AsRef<str> for SessionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for SessionId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for SessionId {
    // 任何字符串都是语法合法的会话 ID（可读格式无固定语法），故不会失败
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(s.to_owned()))
    }
}

/// 会话快照 ID（品牌新类型，P1-2）
///
/// 包装 `Uuid`，防止与其他 Uuid/String ID 在编译期混用。
/// `#[serde(transparent)]` 使线格式与旧版裸 Uuid 字符串 JSON 完全等价，
/// 旧会话文件可直接反序列化。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SnapshotId(Uuid);

impl SnapshotId {
    /// 生成新的快照 ID
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// 取出内部 Uuid
    pub fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl Default for SnapshotId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<Uuid> for SnapshotId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl From<SnapshotId> for Uuid {
    fn from(value: SnapshotId) -> Self {
        value.0
    }
}

impl std::str::FromStr for SnapshotId {
    type Err = uuid::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(SnapshotId)
    }
}

/// R9-F11: 当前会话的元数据快照（供前端查询）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionMeta {
    /// 会话标题
    pub title: Option<String>,
    /// 使用的模型
    pub model: Option<String>,
    /// 父会话 ID（分支会话）
    pub parent_session_id: Option<String>,
    /// 快照数量
    pub snapshot_count: usize,
    /// 当前快照索引
    pub snapshot_index: usize,
}

// =============================================================================
// 会话状态
// =============================================================================

/// 会话的当前状态
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    /// 新建会话，尚未开始
    New,
    /// Agent 正在运行
    Running,
    /// 正在等待用户输入
    WaitingForUser,
    /// 正在等待用户审批
    WaitingForApproval,
    /// 会话已暂停
    Paused,
    /// 会话已完成
    Completed,
    /// 会话因错误终止
    Error,
}

impl SessionStatus {
    /// 是否为活跃状态（正在处理）
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Running | Self::WaitingForUser | Self::WaitingForApproval
        )
    }
}

// =============================================================================
// 会话配置
// =============================================================================

/// 会话配置
///
/// 每个会话都有独立的配置，可以通过用户覆盖全局配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    /// Agent Loop 配置
    pub agent_config: AgentLoopConfig,

    /// 上下文窗口容量（tokens）
    pub context_window: usize,

    /// 是否启用 Plan Mode（只读探索，不修改文件）
    pub plan_mode: bool,

    /// 是否自动批准低风险操作
    pub auto_approve_low_risk: bool,

    /// 项目根目录
    pub root_path: Option<String>,

    /// 工作目录（相对根目录）
    pub working_dir: Option<String>,

    /// 是否持久化会话
    pub persist: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            agent_config: AgentLoopConfig::default(),
            context_window: 200_000,
            plan_mode: false,
            auto_approve_low_risk: true,
            root_path: None,
            working_dir: None,
            persist: true,
        }
    }
}

// =============================================================================
// 会话快照
// =============================================================================

/// 会话快照
///
/// 保存某个时间点的完整会话状态，用于分支创建和撤销。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// 快照 ID（P1-2：品牌新类型，线格式仍为 Uuid 字符串）
    pub id: SnapshotId,

    /// 创建时间
    pub created_at: DateTime<Utc>,

    /// Agent 状态
    pub agent_state: AgentState,

    /// 上下文管理器状态
    pub context_summary: String,

    /// 用户消息历史
    pub user_messages: Vec<String>,

    /// 最后用户输入
    pub last_user_input: Option<String>,

    /// 对话消息列表（用于 undo/redo 恢复；与 SessionData 共用稳定 id 注入）
    #[serde(
        default,
        serialize_with = "serialize_messages_with_ids",
        deserialize_with = "deserialize_messages_with_ids"
    )]
    pub messages: Vec<ChatMessage>,
}

// =============================================================================
// 会话实体
// =============================================================================

/// 会话
///
/// 表示一个完整的 SinoCode 会话，包含：
/// - ID、创建时间、更新时间
/// - Agent Loop 状态
/// - 上下文管理器
/// - 配置
/// - 快照历史（用于 undo/redo 和分支）
pub struct Session {
    /// 会话 ID
    id: SessionId,

    /// 创建时间
    created_at: DateTime<Utc>,

    /// 最后更新时间
    updated_at: DateTime<Utc>,

    /// 当前状态
    status: SessionStatus,

    /// 配置
    config: SessionConfig,

    /// Agent Loop
    agent_loop: AgentLoop,

    /// 上下文管理器
    context: ContextManager,

    /// 标题（从第一条用户消息提取）
    title: Option<String>,

    /// 对话消息历史
    messages: Vec<ChatMessage>,

    /// 快照历史，用于 undo/redo
    snapshots: Vec<SessionSnapshot>,

    /// 当前快照索引（用于 undo/redo）
    snapshot_index: usize,

    /// 消息级 Rewind 的 undo 快照
    ///
    /// P1-2 起随 SessionData 持久化（`rewind_undo_snapshot` 字段），重开应用
    /// 后仍可 undo；旧会话文件无该字段时恢复为 None。仅保留最近一次 rewind
    /// 前的完整消息列表，rewind 后再次 rewind 会覆盖此快照（只支持一步 undo）。
    rewind_undo_snapshot: Option<crate::message_rewind::MessageRewindSnapshot>,

    /// 父会话 ID（如果是分支会话，记录源会话 ID）
    parent_session_id: Option<SessionId>,

    /// v1.0.438：会话所属项目根目录（规范化的绝对路径）。
    ///
    /// GUI「对话历史」下拉据此按项目隔离 —— 只列当前项目下产生的会话。
    /// 由 `SessionStore` 在保存时按当前工作目录写入；旧会话为 `None`。
    project_root: Option<String>,
}

impl Session {
    /// 创建新会话
    ///
    /// # 参数
    /// - `config`: 会话配置，如果为 None 则使用默认配置
    /// - `provider`: 模型提供商
    /// - `executor`: 工具执行器
    pub fn new(
        config: Option<SessionConfig>,
        provider: Arc<dyn ModelProvider>,
        executor: Arc<ToolExecutor>,
    ) -> Self {
        let config = config.unwrap_or_default();
        let agent_config = config.agent_config.clone();
        let context_window = config.context_window;

        let now = Utc::now();
        let id = SessionId::new();

        // v1.0.438：先取出工作目录（executor 随后会被 move 进 AgentLoop）。
        // 记录本会话所属项目，供 GUI 对话历史按项目隔离。
        let project_root = {
            let wd = executor.context().working_dir.clone();
            let norm = crate::session_store::normalize_project_root(&wd);
            if norm.is_empty() {
                None
            } else {
                Some(norm)
            }
        };

        info!("创建新会话: {}", id.to_string());

        Self {
            id,
            created_at: now,
            updated_at: now,
            status: SessionStatus::New,
            config,
            agent_loop: AgentLoop::new(agent_config, provider, executor),
            context: ContextManager::new(
                TokenBudget::for_model(context_window),
                context_window * 3 / 4,
            ),
            title: None,
            messages: Vec::new(),
            snapshots: Vec::new(),
            snapshot_index: 0,
            rewind_undo_snapshot: None,
            parent_session_id: None,
            // v1.0.438：会话所属项目（空 = 未打开项目的新窗口 → None，
            // 此类会话不会出现在任何项目的历史列表里）
            project_root,
        }
    }

    /// 获取会话 ID
    pub fn id(&self) -> SessionId {
        self.id.clone()
    }

    /// 获取创建时间
    pub fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }

    /// 获取最后更新时间
    pub fn updated_at(&self) -> DateTime<Utc> {
        self.updated_at
    }

    /// 获取当前状态
    pub fn status(&self) -> &SessionStatus {
        &self.status
    }

    /// 获取配置
    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// 获取配置的可变引用（用于动态修改）
    pub fn config_mut(&mut self) -> &mut SessionConfig {
        &mut self.config
    }

    /// 获取 Agent Loop 引用
    pub fn agent_loop(&self) -> &AgentLoop {
        &self.agent_loop
    }

    /// 获取 Agent Loop 可变引用
    pub fn agent_loop_mut(&mut self) -> &mut AgentLoop {
        &mut self.agent_loop
    }

    /// 获取上下文管理器引用
    pub fn context(&self) -> &ContextManager {
        &self.context
    }

    /// 获取上下文管理器可变引用
    pub fn context_mut(&mut self) -> &mut ContextManager {
        &mut self.context
    }

    /// 获取会话标题
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// 设置会话标题
    pub fn set_title(&mut self, title: String) {
        self.title = Some(title);
        self.touch();
    }

    /// 获取对话消息历史
    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    /// 获取对话消息历史的可变引用
    pub fn messages_mut(&mut self) -> &mut Vec<ChatMessage> {
        &mut self.messages
    }

    /// 设置对话消息历史
    ///
    /// P7.3c: 同步消息到 AgentLoop，避免后续推理使用陈旧消息导致上下文不一致
    /// 或 tool_calls 与 tool_results 不配对（API 400 错误）
    pub fn set_messages(&mut self, messages: Vec<ChatMessage>) {
        self.agent_loop.set_messages(messages.clone());
        self.messages = messages;
        self.touch();
    }

    /// 更新最后修改时间
    fn touch(&mut self) {
        self.updated_at = Utc::now();
    }

    /// 获取当前 Token 使用量
    pub fn token_usage(&self) -> usize {
        self.context.token_usage()
    }

    /// 获取总容量
    pub fn total_capacity(&self) -> usize {
        self.context.builder().budget().total_capacity
    }

    /// 检查是否需要压缩
    pub fn needs_compaction(&self) -> bool {
        self.context.needs_compaction()
    }

    /// 创建当前状态的快照
    ///
    /// 快照用于 undo/redo 和会话分支。
    /// 保存当前对话消息历史，以便 undo/redo 时恢复。
    pub fn create_snapshot(&mut self) -> SessionSnapshot {
        let snapshot = SessionSnapshot {
            id: SnapshotId::new(),
            created_at: Utc::now(),
            agent_state: self.agent_loop.state(),
            context_summary: format!(
                "{} tokens, {} messages",
                self.context.token_usage(),
                self.context.builder().message_count()
            ),
            user_messages: Vec::new(),
            last_user_input: None,
            messages: self.messages.clone(),
        };

        // 截断 redo 历史：undo 后创建新快照时，丢弃旧的"未来"快照
        if self.snapshot_index + 1 < self.snapshots.len() {
            self.snapshots.truncate(self.snapshot_index + 1);
        }
        self.snapshots.push(snapshot.clone());
        self.snapshot_index = self.snapshots.len() - 1;

        // R4.3h: 限制快照数量上限，防止长会话场景内存持续增长导致 OOM
        const MAX_SNAPSHOTS: usize = 50;
        if self.snapshots.len() > MAX_SNAPSHOTS {
            let excess = self.snapshots.len() - MAX_SNAPSHOTS;
            // 移除最早的快照（队首），snapshot_index 相应前移
            self.snapshots.drain(0..excess);
            self.snapshot_index = self.snapshot_index.saturating_sub(excess);
        }

        self.touch();

        snapshot
    }

    /// 撤销到上一个快照
    ///
    /// # 返回
    /// - `Ok(())`: 撤销成功
    /// - `Err(CoreError)`: 已经在最开始，无法撤销
    pub fn undo(&mut self) -> CoreResult<()> {
        if self.snapshot_index == 0 {
            return Err(CoreError::SessionError(
                "已经没有更早的快照可以撤销".to_string(),
            ));
        }
        self.snapshot_index -= 1;
        let snapshot = &self.snapshots[self.snapshot_index];
        self.messages = snapshot.messages.clone();
        // 同步消息到 AgentLoop
        self.agent_loop.set_messages(self.messages.clone());
        // 恢复 ContextManager 的 token 使用量估算
        self.context.rebuild_usage_from_messages(&self.messages);
        self.touch();
        Ok(())
    }

    /// 重做被撤销的快照
    ///
    /// # 返回
    /// - `Ok(())`: 重做成功
    /// - `Err(CoreError)`: 已经在最新，无法重做
    pub fn redo(&mut self) -> CoreResult<()> {
        if self.snapshots.is_empty() || self.snapshot_index >= self.snapshots.len() - 1 {
            return Err(CoreError::SessionError(
                "已经是最新的快照，无法重做".to_string(),
            ));
        }
        self.snapshot_index += 1;
        let snapshot = &self.snapshots[self.snapshot_index];
        self.messages = snapshot.messages.clone();
        // 同步消息到 AgentLoop
        self.agent_loop.set_messages(self.messages.clone());
        // 恢复 ContextManager 的 token 使用量估算
        self.context.rebuild_usage_from_messages(&self.messages);
        self.touch();
        Ok(())
    }

    /// 获取快照数量
    pub fn snapshot_count(&self) -> usize {
        self.snapshots.len()
    }

    // =========================================================================
    // 消息级 Rewind（/ `undo_rewind`）
    // =========================================================================

    /// 获取可回滚的消息数量（user/assistant 消息数）
    pub fn rewind_target_count(&self) -> usize {
        crate::message_rewind::rewind_target_count(&self.messages)
    }

    /// 列出可回滚的消息点（用于 UI 显示回滚点列表）
    ///
    /// 返回 `(1-based 编号, 消息索引, 角色, 内容预览)` 列表。
    pub fn list_rewind_points(&self) -> Vec<(usize, usize, String, String)> {
        crate::message_rewind::list_rewind_points(&self.messages)
    }

    /// 是否有可撤销的消息级 rewind
    pub fn has_rewind_undo(&self) -> bool {
        self.rewind_undo_snapshot.is_some()
    }

    /// 执行消息级 Rewind
    ///
    /// 将对话回滚到第 `message_index` 条可见消息（1-based，只对 user/assistant 编号）。
    /// 回滚前的状态会保存到 `rewind_undo_snapshot`，可通过 `undo_rewind()` 恢复。
    ///
    /// # 配对安全
    /// 如果目标消息是带 `tool_calls` 的 assistant 消息，自动回退到前一条
    /// 可回滚消息，避免留下未配对的 tool_calls（API 400 错误）。
    ///
    /// # 参数
    /// - `message_index`: 1-based 可见消息编号
    ///
    /// # 返回
    /// - `Ok(RewindResult)`: 回滚成功，包含移除消息数等信息
    /// - `Err(CoreError)`: 索引越界或其他错误
    pub fn rewind_to_message(
        &mut self,
        message_index: usize,
    ) -> CoreResult<crate::message_rewind::RewindResult> {
        let (truncated, result) =
            crate::message_rewind::rewind_to_message(&self.messages, message_index)
                .map_err(CoreError::SessionError)?;

        // 保存 undo 快照（回滚前的完整消息列表）
        let visible_count = crate::message_rewind::rewind_target_count(&self.messages);
        self.rewind_undo_snapshot = Some(crate::message_rewind::MessageRewindSnapshot {
            messages: self.messages.clone(),
            visible_message_count: visible_count,
            created_at: chrono::Utc::now(),
        });

        // 应用截断后的消息列表
        self.set_messages(truncated);

        info!(
            "消息级 Rewind: 回滚到第 {} 条消息，移除 {} 条消息。使用 undo_rewind() 可恢复。",
            result.actual_target, result.removed_count
        );

        Ok(result)
    }

    /// 撤销最近一次消息级 Rewind
    ///
    /// 恢复到 rewind 前的消息列表。仅支持一步 undo（再次调用返回错误）。
    ///
    /// # 返回
    /// - `Ok(restored_count)`: 恢复的消息数
    /// - `Err(CoreError)`: 没有 rewind 可撤销
    pub fn undo_rewind(&mut self) -> CoreResult<usize> {
        let snapshot = self
            .rewind_undo_snapshot
            .take()
            .ok_or_else(|| CoreError::SessionError("没有可撤销的消息级 rewind".to_string()))?;

        let current_count = crate::message_rewind::rewind_target_count(&self.messages);
        let restored = snapshot.visible_message_count.saturating_sub(current_count);

        // 恢复消息列表
        self.set_messages(snapshot.messages);

        info!("消息级 Rewind undo: 恢复了 {} 条消息", restored);
        Ok(restored)
    }

    /// 创建会话分支
    ///
    /// 从当前会话状态创建一个新的分支，保留原会话不变。
    /// 这允许你探索不同的方案而不影响原始会话。
    ///
    /// 注意：分支共享同一个 provider 和 executor 实例。
    /// 创建会话分支
    ///
    /// 从当前会话创建一个分支，复制当前对话历史和配置，
    /// 但共享同一个 provider 和 executor（通过 Arc 克隆）。
    /// 分支会话的 `parent_session_id` 指向当前会话。
    ///
    /// # 返回
    /// 新的 Session 实例，包含当前会话的消息历史副本
    pub fn branch(&self) -> CoreResult<Session> {
        let provider = self.agent_loop.provider();
        let executor = self.agent_loop.executor();
        let agent_config = self.agent_loop.config().clone();

        let now = Utc::now();
        let new_id = SessionId::new();

        info!(
            "创建会话分支: {} -> {} (消息数: {})",
            self.id,
            new_id,
            self.messages.len()
        );

        let context_window = self.config.context_window;

        let mut agent_loop = AgentLoop::new(agent_config, provider, executor);
        if let Some(condition) = self.agent_loop.goal_condition() {
            agent_loop.set_goal_condition(condition.clone());
        } else if self.agent_loop.goal_restore_suppressed() {
            agent_loop.clear_goal_condition();
        }
        // P4：分支会话继承父会话的条目树（分支与 context_edit 随历史副本一起带走；
        // 编辑锚点仍指向复制后的同 id 消息，语义不变）
        if !self.agent_loop.entry_tree().is_empty() {
            agent_loop.set_entry_tree(self.agent_loop.entry_tree().clone());
        }
        // R13-CORE-001 修复：分支共享父会话的完整消息历史，必须重建 ContextManager 的
        // token 使用量估算。此前分支的 context 初始 token_usage=0，而 messages 和 agent_loop
        // 已含全部历史，导致 needs_compaction()/token_usage() 严重低估余量，
        // 长上下文分支可能溢出窗口（与 from_data() 的恢复逻辑保持一致）。
        // 此 context 需在生成分支摘要前创建。
        let mut context = ContextManager::new(
            TokenBudget::for_model(context_window),
            context_window * 3 / 4,
        );
        context.rebuild_usage_from_messages(&self.messages);

        // 同步消息到 AgentLoop，否则新分支的 AgentLoop 消息为空
        // 差距二：生成父分支结构化摘要并挂到新分支头部，作为上下文锚点。
        // 复用 context.generate_summary 的确定性摘要管线，全程无需 LLM 调用；
        // 保留全量历史以保证分支可完整续跑，摘要仅作为高层语义锚点。
        let branch_summary = context.generate_branch_summary(self.id.as_str(), &self.messages);
        let mut branch_messages = vec![ChatMessage::system(format!(
            "[父分支上下文摘要]\n当前分支源自会话 {name}，其先前工作的结构化摘要如下，请结合\n下方保留的完整历史继续后续任务：\n{summary}",
            name = self.id,
            summary = branch_summary,
        ))];
        branch_messages.extend(self.messages.clone());
        agent_loop.set_messages(branch_messages);

        Ok(Session {
            id: new_id,
            created_at: now,
            updated_at: now,
            status: SessionStatus::New,
            config: self.config.clone(),
            agent_loop,
            context,
            title: self.title.clone(),
            messages: self.messages.clone(),
            snapshots: Vec::new(),
            snapshot_index: 0,
            rewind_undo_snapshot: None,
            parent_session_id: Some(self.id.clone()),
            // v1.0.438：分支会话继承父会话的项目归属（分支必然在同一项目下产生）
            project_root: self.project_root.clone(),
        })
    }

    /// v1.0.438：获取会话所属项目根目录
    pub fn project_root(&self) -> Option<&str> {
        self.project_root.as_deref()
    }

    /// 获取父会话 ID（如果是分支会话）
    pub fn parent_session_id(&self) -> Option<SessionId> {
        self.parent_session_id.clone()
    }

    /// 将会话序列化为 JSON 用于持久化
    ///
    /// 使用 SessionData 作为中间格式，只序列化可恢复的数据。
    pub fn to_json(&self) -> CoreResult<String> {
        let data = self.to_data();
        serde_json::to_string_pretty(&data).map_err(CoreError::SerializationError)
    }

    /// 从 SessionData 恢复会话
    ///
    /// 需要提供 provider 和 executor 来重建 AgentLoop。
    pub fn from_data(
        mut data: SessionData,
        provider: Arc<dyn ModelProvider>,
        executor: Arc<ToolExecutor>,
    ) -> Self {
        // 旧会话 / 直接构造的 SessionData 可能没有稳定 id：恢复进内存前按
        // 会话 id 确定性回填，保证运行时消息与条目日志可互相定位。
        ensure_message_ids(&data.id, &mut data.messages);
        // P4：条目树分支消息的 id 防碰撞修正——分支消息此前在活动路径上时
        // 派生的 `m{i}` 与恢复后重新派生的活动路径 id 可能撞车；缺 id 或撞 id
        // 的分支消息按确定性命名空间重派生（跨进程稳定，仍可被 context_edit
        // 定位）。
        if let Some(tree) = &mut data.entry_tree {
            let mut seen: std::collections::HashSet<String> =
                data.messages.iter().filter_map(|m| m.id.clone()).collect();
            for (bi, branch) in tree.branches.iter_mut().enumerate() {
                for (j, m) in branch.messages.iter_mut().enumerate() {
                    let needs_fix =
                        m.id.as_ref()
                            .map(|id| id.is_empty() || seen.contains(id))
                            .unwrap_or(true);
                    if needs_fix {
                        let base = format!("{}/branch/{}/{}", data.id, bi, j);
                        let mut candidate = base.clone();
                        let mut k = 0usize;
                        // 派生出的 id 仍可能撞上活动路径里已有的消息（如存量
                        // 坏数据把 `s/branch/0/0` 当普通消息 id），必须循环消歧，
                        // 与 session_entry_log::from_session_data 同口径。
                        while seen.contains(&candidate) {
                            k += 1;
                            candidate = format!("{base}#{k}");
                        }
                        m.id = Some(candidate);
                    }
                    if let Some(id) = &m.id {
                        seen.insert(id.clone());
                    }
                }
            }
        }
        // undo/redo 快照里的消息同样是运行时消息：按「会话 id + 快照序号」
        // 派生，保证从快照恢复后每条消息仍有稳定且可复现的 id。
        for (snapshot_index, snapshot) in data.snapshots.iter_mut().enumerate() {
            ensure_message_ids(
                &format!("{}/snapshot/{snapshot_index}", data.id),
                &mut snapshot.messages,
            );
        }
        let mut config = SessionConfig::default();
        config.agent_config = data.config.agent_config.clone();
        config.context_window = data.config.context_window;
        config.plan_mode = data.config.plan_mode;
        config.auto_approve_low_risk = data.config.auto_approve_low_risk;
        config.root_path = data.config.root_path.clone();
        config.working_dir = data.config.working_dir.clone();
        config.persist = data.config.persist;

        let agent_config = data.config.agent_config.clone();
        let context_window = data.config.context_window;

        // 直接使用原始 id 字符串（兼容旧 UUID 格式和新可读格式）
        let id = SessionId::from_string(&data.id);

        // 校验并修正 snapshot_index，防止越界
        let snapshots_len = data.snapshots.len();
        let snapshot_index = if snapshots_len == 0 {
            0
        } else {
            data.snapshot_index.min(snapshots_len - 1)
        };

        // 重建上下文 token 使用量：会话恢复时 ContextManager 为空，
        // 需要从消息历史估算已用 token，防止恢复后误判上下文余量
        let messages_for_rebuild = data.messages.clone();
        let context_snapshot = data.context_snapshot.clone();
        let mut context = ContextManager::new(
            TokenBudget::for_model(context_window),
            context_window * 3 / 4,
        );
        context.rebuild_usage_from_messages(&messages_for_rebuild);
        let goal_state = crate::session_store::SessionGoalState::from_session(&data);

        Self {
            id,
            created_at: data.created_at,
            updated_at: data.updated_at,
            status: data.status,
            config,
            agent_loop: {
                let mut loop_ = AgentLoop::new(agent_config, provider, executor);
                // 同步消息到 AgentLoop，否则恢复的 AgentLoop 消息为空
                loop_.set_messages(data.messages.clone());
                // timed ask_user：从已持久化的消息流重建「仍可回答」集合（对标 DSH
                // userQuestions projection 由 Session 日志折叠，不额外落盘等待状态）。
                loop_.restore_pending_questions(&[]);
                // P4：恢复运行时条目树（分支 + context_edit 投影）
                if let Some(tree) = data.entry_tree.clone() {
                    loop_.set_entry_tree(tree);
                }
                // 恢复压缩历史（摘要 / 分层摘要树 / 压缩次数）。
                // 此前 from_data 忽略 context_snapshot，只有 CLI/GUI 各自手工兜底，
                // 通过公开 API 恢复的调用方会静默丢失压缩状态。
                if let Some(ref snapshot) = context_snapshot {
                    loop_.restore_from_context_snapshot(snapshot);
                }
                // 恢复持久化的 Agent Loop 运行时状态（迭代次数、连续超时计数等）
                if let Some(saved_state) = data.agent_loop_state {
                    loop_.restore_loop_state(saved_state);
                }
                match goal_state {
                    Some(crate::session_store::SessionGoalState::Active { condition }) => {
                        loop_.set_goal_condition(condition);
                    }
                    Some(crate::session_store::SessionGoalState::Cleared) => {
                        loop_.clear_goal_condition();
                    }
                    None => {}
                }
                loop_
            },
            context,
            title: data.title,
            messages: data.messages,
            snapshots: data.snapshots,
            snapshot_index,
            // P1-2 回放契约：恢复最近一次 rewind 的 undo 快照；
            // 一致性校验失败（损坏/篡改）则丢弃，按无 undo 回放。
            rewind_undo_snapshot: data
                .rewind_undo_snapshot
                .filter(crate::message_rewind::MessageRewindSnapshot::is_consistent),
            parent_session_id: data
                .parent_session_id
                .as_deref()
                .map(SessionId::from_string),
            // v1.0.438：恢复项目归属（旧会话为 None）
            project_root: data.project_root,
        }
    }

    /// 导出为 SessionData
    ///
    /// 将 Session 转为可序列化的 SessionData，用于持久化存储。
    pub fn to_data(&self) -> SessionData {
        // M5 加固：同步 agent_loop 运行时配置变更到 Session.config
        //
        // 此前 to_data() 直接使用 self.config.clone()，丢失了 agent_loop.config 在运行时
        // 被修改的字段（如 trusted_tools、agent_effort_level、plan_mode、auto_approve_low_risk
        // 等，这些字段在 agent/ 被直接修改）。
        //
        // 修复：用 agent_loop 当前的 config 覆盖 Session.config.agent_config，
        // 确保运行时变更被持久化，下次 from_data() 恢复时能还原。
        // 与 Session::branch()（session.rs:439）的同步方式保持一致。
        let mut config = self.config.clone();
        config.agent_config = self.agent_loop.config().clone();

        SessionData {
            id: self.id.to_string(),
            title: self.title.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            status: self.status.clone(),
            config,
            messages: self.messages.clone(),
            snapshots: self.snapshots.clone(),
            snapshot_index: self.snapshot_index,
            events: None,
            parent_session_id: self.parent_session_id.as_ref().map(|id| id.to_string()),
            // v1.0.438：持久化项目归属，供对话历史按项目隔离
            project_root: self.project_root.clone(),
            agent_loop_state: Some(self.agent_loop.loop_state()),
            goal_state: crate::session_store::SessionGoalState::from_runtime(
                self.agent_loop.goal_condition(),
                self.agent_loop.goal_restore_suppressed(),
            ),
            model: self
                .agent_loop
                .last_inference_model()
                .map(|s| s.to_string()),
            interrupt_reason: None,
            context_snapshot: Some(self.agent_loop.create_context_snapshot()),
            iteration_count: self.agent_loop.loop_state().iteration,
            tool_call_decisions: std::collections::HashMap::new(),
            rewind_undo_snapshot: self.rewind_undo_snapshot.clone(),
            // M1：Session 内存态当前不持有任务事件流（图只在回放侧由事件流构建），
            // 故 from_data/to_data 往返时置空流；事件流的权威写入走 session_store。
            task_events: Vec::new(),
            // P4：携带运行时条目树（空树省略，旧会话零迁移）
            entry_tree: (!self.agent_loop.entry_tree().is_empty())
                .then(|| self.agent_loop.entry_tree().clone()),
            message_feedback: Vec::new(),
        }
    }
}

// 手动实现 Serialize 和 Deserialize
impl Serialize for Session {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct SessionSerialize<'a> {
            id: SessionId,
            created_at: DateTime<Utc>,
            updated_at: DateTime<Utc>,
            status: SessionStatus,
            config: &'a SessionConfig,
            agent_state: AgentState,
            title: &'a Option<String>,
            messages: &'a Vec<ChatMessage>,
            snapshots: &'a Vec<SessionSnapshot>,
            snapshot_index: usize,
            parent_session_id: &'a Option<SessionId>,
        }

        let s = SessionSerialize {
            id: self.id.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            status: self.status.clone(),
            config: &self.config,
            agent_state: self.agent_loop.state(),
            title: &self.title,
            messages: &self.messages,
            snapshots: &self.snapshots,
            snapshot_index: self.snapshot_index,
            parent_session_id: &self.parent_session_id,
        };
        s.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Session {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        // 字段仅用于验证 JSON 可反序列化，不读取值——这是故意的
        #[allow(dead_code)]
        struct SessionDeserialize {
            id: SessionId,
            created_at: DateTime<Utc>,
            updated_at: DateTime<Utc>,
            status: SessionStatus,
            config: SessionConfig,
            agent_state: AgentState,
            title: Option<String>,
            #[serde(default)]
            messages: Vec<ChatMessage>,
            #[serde(default)]
            snapshots: Vec<SessionSnapshot>,
            #[serde(default)]
            snapshot_index: usize,
        }

        // Session 反序列化需要 provider 和 executor，
        // 但它们无法从 JSON 中恢复。这是一个已知的架构限制。
        // 请使用 Session::from_data() 方法恢复会话。
        let _data = SessionDeserialize::deserialize(deserializer)?;

        Err(serde::de::Error::custom(
            "Session 反序列化需要 provider 和 executor，请使用 Session::from_data() 恢复会话",
        ))
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::error::ModelResult;
    use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use sinocode_models::types::ChatRequest;
    use sinocode_tools::registry::ToolRegistry;
    use sinocode_tools::types::ToolContext;

    /// 测试用 Mock 模型提供商
    struct MockProvider;

    #[async_trait::async_trait]
    impl ModelProvider for MockProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> ModelResult<sinocode_models::types::ChatResponse> {
            Err(sinocode_models::error::ModelError::ApiError(
                "Mock provider".to_string(),
            ))
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            static CONFIG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();
            CONFIG.get_or_init(|| ProviderConfig::openai("test-key"))
        }
    }

    /// 创建测试用 Session
    fn create_test_session() -> Session {
        let provider = Arc::new(MockProvider) as Arc<dyn ModelProvider>;
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        Session::new(None, provider, executor)
    }

    #[test]
    fn test_session_new() {
        let session = create_test_session();
        assert_eq!(session.status(), &SessionStatus::New);
        assert!(session.title().is_none());
        assert_eq!(session.token_usage(), 0);
    }

    #[test]
    fn test_session_set_title() {
        let mut session = create_test_session();
        session.set_title("测试会话".to_string());
        assert_eq!(session.title(), Some("测试会话"));
    }

    #[test]
    fn test_create_snapshot() {
        let mut session = create_test_session();
        assert_eq!(session.snapshot_count(), 0);
        session.create_snapshot();
        assert_eq!(session.snapshot_count(), 1);
    }

    #[test]
    fn test_undo_redo() {
        let mut session = create_test_session();
        session.create_snapshot();
        session.create_snapshot();
        session.create_snapshot();

        assert_eq!(session.snapshot_count(), 3);
        assert_eq!(session.snapshot_index, 2);

        // 撤销两次
        assert!(session.undo().is_ok());
        assert!(session.undo().is_ok());
        assert_eq!(session.snapshot_index, 0);

        // 无法再撤销
        assert!(session.undo().is_err());

        // 重做两次
        assert!(session.redo().is_ok());
        assert!(session.redo().is_ok());
        assert_eq!(session.snapshot_index, 2);

        // 无法再重做
        assert!(session.redo().is_err());
    }

    #[test]
    fn test_session_branch() {
        let mut session = create_test_session();
        session.set_title("原始会话".to_string());
        session.messages_mut().push(ChatMessage::user("你好"));
        session
            .messages_mut()
            .push(ChatMessage::assistant("你好！"));

        let original_id = session.id();

        // 创建分支
        let branched = session.branch().unwrap();

        // 分支应有新的 ID
        assert_ne!(branched.id(), original_id);

        // 分支应记录父会话 ID
        assert_eq!(branched.parent_session_id(), Some(original_id.clone()));

        // 分支应继承标题和消息
        assert_eq!(branched.title(), Some("原始会话"));
        assert_eq!(branched.messages().len(), 2);

        // 原始会话不受影响
        assert_eq!(session.id(), original_id);
        assert_eq!(session.messages().len(), 2);
    }

    #[test]
    fn test_session_branch_no_parent() {
        let session = create_test_session();
        // 新会话不应有父会话
        assert!(session.parent_session_id().is_none());
    }

    #[test]
    fn test_serialization() {
        let mut session = create_test_session();
        session.set_title("测试序列化".to_string());
        session.create_snapshot();

        let json = session.to_json().unwrap();
        assert!(!json.is_empty());
    }

    /// G7 回归测试：to_data() 同步 agent_loop.config() 的运行时变更
    ///
    /// 验证：当用户在运行时通过 `set_agent_effort_level` 修改 agent_loop.config
    /// 后，`to_data()` 应将最新值同步到 SessionData.config.agent_config，
    /// 而非使用 Session.config 创建时的快照。
    ///
    /// 此前 bug：to_data() 直接使用 self.config.clone()，丢失运行时变更，
    /// 导致 from_data() 恢复后 effort_level 回退到默认值。
    #[test]
    fn test_to_data_syncs_agent_loop_config() {
        use sinocode_models::effort::EffortLevel;

        let mut session = create_test_session();
        // 默认 effort_level 应为 Normal
        assert_eq!(
            session.agent_loop().config().agent_effort_level,
            EffortLevel::Normal
        );

        // 运行时修改 agent_loop.config.agent_effort_level
        session
            .agent_loop_mut()
            .set_agent_effort_level(EffortLevel::Fast);

        // to_data() 应同步最新值
        let data = session.to_data();
        assert_eq!(
            data.config.agent_config.agent_effort_level,
            EffortLevel::Fast,
            "to_data() 必须同步 agent_loop.config() 的运行时变更"
        );
    }

    /// G7 回归测试：from_data() 后 agent_loop.config 与 Session.config 一致
    ///
    /// 验证：经过 to_data() -> from_data() 往返后，新 Session 的
    /// agent_loop.config 应与持久化的 SessionData.config.agent_config 一致。
    #[test]
    fn test_from_data_restores_agent_loop_config() {
        use sinocode_models::effort::EffortLevel;

        let mut session = create_test_session();
        session
            .agent_loop_mut()
            .set_agent_effort_level(EffortLevel::Fast);

        let data = session.to_data();
        let provider = Arc::new(MockProvider) as Arc<dyn ModelProvider>;
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));

        let restored = Session::from_data(data, provider, executor);
        assert_eq!(
            restored.agent_loop().config().agent_effort_level,
            EffortLevel::Fast,
            "from_data() 应正确恢复 agent_loop.config"
        );
    }

    // =====================================================================
    // P1-2：品牌类型 ID + rewind 回放契约
    // =====================================================================

    /// 构造 from_data 所需的全新运行时依赖
    fn fresh_runtime() -> (Arc<dyn ModelProvider>, Arc<ToolExecutor>) {
        let provider = Arc::new(MockProvider) as Arc<dyn ModelProvider>;
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        (provider, executor)
    }

    #[test]
    fn test_p1_2_session_id_branded_type_and_wire_format() {
        let id = SessionId::from_string("proj_20260927");

        // 线格式必须仍是裸 JSON 字符串（旧数据/旧客户端直读）
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, r#""proj_20260927""#);
        let back: SessionId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);

        // 统一转换路径
        assert_eq!(id.as_str(), "proj_20260927");
        assert_eq!(String::from(id.clone()), "proj_20260927");
        assert_eq!(SessionId::from("proj_20260927".to_string()), id);
        assert_eq!(SessionId::from("proj_20260927"), id);
        assert_eq!(<SessionId as AsRef<str>>::as_ref(&id), "proj_20260927");
        let parsed: SessionId = "proj_20260927".parse().unwrap();
        assert_eq!(parsed, id);

        // Borrow<str>：以 SessionId 为键的 HashMap 可直接用 &str 查找
        let mut map = std::collections::HashMap::new();
        map.insert(id.clone(), 1u32);
        assert_eq!(map.get("proj_20260927"), Some(&1));
    }

    #[test]
    fn test_p1_2_snapshot_id_wire_format_equals_uuid() {
        let id = SnapshotId::new();

        // transparent：线格式与内部 Uuid 字符串完全一致
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, serde_json::to_string(&id.as_uuid()).unwrap());
        let back: SnapshotId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);

        // FromStr / Display 往返
        let parsed: SnapshotId = id.to_string().parse().unwrap();
        assert_eq!(parsed, id);

        // 旧会话文件中的裸 Uuid 字符串可直接反序列化为品牌 SnapshotId
        let uuid = Uuid::new_v4();
        let legacy_json = serde_json::to_string(&uuid).unwrap();
        let from_legacy: SnapshotId = serde_json::from_str(&legacy_json).unwrap();
        assert_eq!(from_legacy.as_uuid(), uuid);
    }

    #[test]
    fn test_p1_2_rewind_undo_replay_through_data_roundtrip() {
        let mut session = create_test_session();
        let original = vec![
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
            ChatMessage::user("问题2"),
            ChatMessage::assistant("回答2"),
            ChatMessage::user("问题3"),
            ChatMessage::assistant("回答3"),
        ];
        session.set_messages(original.clone());
        assert_eq!(session.rewind_target_count(), 6);

        // 回滚到第 2 条可见消息
        let result = session.rewind_to_message(2).unwrap();
        assert_eq!(result.remaining_visible, 2);
        assert_eq!(session.messages().len(), 2);
        assert!(session.has_rewind_undo());

        // to_data 必须带出 undo 快照
        let data = session.to_data();
        let saved_snapshot = data
            .rewind_undo_snapshot
            .as_ref()
            .expect("to_data 必须持久化 rewind undo 快照");
        assert_eq!(saved_snapshot.messages.len(), 6);
        assert_eq!(saved_snapshot.visible_message_count, 6);

        // 回放：from_data 后 undo 能力与运行态一致
        let (provider, executor) = fresh_runtime();
        let mut restored = Session::from_data(data, provider, executor);
        assert_eq!(restored.messages().len(), 2);
        assert!(
            restored.has_rewind_undo(),
            "回放后必须仍能 undo 最近一次 rewind"
        );

        let restored_visible = restored.undo_rewind().unwrap();
        assert_eq!(restored_visible, 4, "undo 应恢复 4 条可见消息");
        assert_eq!(restored.messages().len(), 6);
        assert_eq!(restored.rewind_target_count(), 6);
        assert_eq!(restored.messages()[0].role, "user");
        assert_eq!(restored.messages()[5].role, "assistant");
        // ChatMessage 未实现 PartialEq，按文本内容比对首尾消息
        use sinocode_models::types::MessageContent;
        let text_of = |m: &ChatMessage| match &m.content {
            MessageContent::Text(s) => s.clone(),
            other => format!("{other:?}"),
        };
        assert_eq!(text_of(&restored.messages()[0]), "问题1");
        assert_eq!(text_of(&restored.messages()[5]), "回答3");
        assert!(!restored.has_rewind_undo());
    }

    #[test]
    fn test_p1_2_inconsistent_rewind_snapshot_dropped_on_restore() {
        let mut session = create_test_session();
        session.set_messages(vec![
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
        ]);
        session.rewind_to_message(1).unwrap();
        assert!(session.has_rewind_undo());

        let mut data = session.to_data();
        // 模拟损坏/篡改：可见计数超过消息总数，且不等于真实计数
        data.rewind_undo_snapshot
            .as_mut()
            .unwrap()
            .visible_message_count = 999;

        let (provider, executor) = fresh_runtime();
        let restored = Session::from_data(data, provider, executor);
        assert!(
            !restored.has_rewind_undo(),
            "不一致的 undo 快照必须在恢复时丢弃"
        );
    }

    #[test]
    fn test_p1_2_legacy_session_data_json_without_new_fields_loads() {
        let mut session = create_test_session();
        session.set_messages(vec![ChatMessage::user("旧会话消息")]);
        let json = session.to_json().unwrap();

        // 移除 snapshots 之后引入的全部字段（含 P1-2 rewind_undo_snapshot），
        // 模拟早期版本写出的旧会话文件
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let removed_fields = [
            "snapshots",
            "snapshot_index",
            "events",
            "parent_session_id",
            "agent_loop_state",
            "model",
            "interrupt_reason",
            "context_snapshot",
            "iteration_count",
            "tool_call_decisions",
            "rewind_undo_snapshot",
        ];
        for field in removed_fields {
            value.as_object_mut().unwrap().remove(field);
        }
        let legacy_json = serde_json::to_string(&value).unwrap();

        // 旧文件必须可直接反序列化（向后兼容硬约束）
        let data: SessionData =
            serde_json::from_str(&legacy_json).expect("旧版 SessionData JSON 必须可直接读取");
        assert!(data.rewind_undo_snapshot.is_none());

        let (provider, executor) = fresh_runtime();
        let restored = Session::from_data(data, provider, executor);
        assert!(!restored.has_rewind_undo());
        assert_eq!(restored.messages().len(), 1);
    }

    #[test]
    fn test_p1_2_branch_link_survives_data_roundtrip() {
        let mut session = create_test_session();
        session.set_title("原始会话".to_string());
        session.set_messages(vec![
            ChatMessage::user("问题"),
            ChatMessage::assistant("回答"),
        ]);

        let branched = session.branch().unwrap();
        assert_eq!(branched.parent_session_id(), Some(session.id()));

        let data = branched.to_data();
        assert_eq!(
            data.parent_session_id.as_deref(),
            Some(session.id().as_str())
        );

        let (provider, executor) = fresh_runtime();
        let restored = Session::from_data(data, provider, executor);
        // 父会话链接、标题、消息（分支头摘要 + 原消息）全部保持
        assert_eq!(restored.parent_session_id(), Some(session.id()));
        assert_eq!(restored.title(), Some("原始会话"));
        assert_eq!(restored.messages().len(), branched.messages().len());
    }

    // =========================================================================
    // P4：运行时条目树（branch_at / switch_branch / context_edit）经
    // SessionData 往返后语义不变
    // =========================================================================

    #[test]
    fn test_p4_branch_context_edit_roundtrip_and_projection() {
        let mut session = create_test_session();
        let messages = vec![
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
            ChatMessage::user("问题2"),
        ];
        session.set_messages(messages);

        // 开分支：问题2 进分支；主线追加编辑（移除 问题1）
        let outcome = session
            .agent_loop_mut()
            .branch_at(2, Some("另一条路".into()))
            .unwrap();
        assert_eq!(outcome.moved_count, 1);
        let target_id = session.messages()[0].id.clone().unwrap();
        let edit_id = session
            .agent_loop_mut()
            .context_edit(&target_id, None)
            .unwrap();

        // to_data → from_data 往返：条目树保真
        let data = session.to_data();
        let tree = data.entry_tree.as_ref().expect("to_data 必须携带条目树");
        assert_eq!(tree.branches.len(), 1);
        assert_eq!(tree.branches[0].messages.len(), 1);
        assert_eq!(tree.edits.len(), 1);

        let (provider, executor) = fresh_runtime();
        let mut restored = Session::from_data(data, provider, executor);
        let tree = restored.agent_loop().entry_tree();
        assert_eq!(tree.branches.len(), 1);
        assert_eq!(tree.branches[0].messages.len(), 1);
        // 分支消息带稳定 id（恢复时防碰撞派生，与活动路径不冲突）
        assert!(tree.branches[0].messages[0].id.is_some());
        // 撤销编辑仍可用（编辑 id 跨持久化稳定）
        assert!(restored
            .agent_loop_mut()
            .remove_context_edit(&edit_id)
            .is_ok());
        // 切回分支仍可用
        let sw = restored
            .agent_loop_mut()
            .switch_branch(&outcome.branch_id)
            .unwrap();
        assert_eq!(sw.restored_count, 1);
        assert_eq!(restored.messages().len(), 3);
    }

    /// timed ask_user 的待回答状态跨进程恢复：只由已落盘消息流投影，不额外落盘等待状态。
    #[test]
    fn from_data_restores_timed_ask_user_pending_projection() {
        use crate::agent::ask_user_projection::PendingQuestionState;
        use sinocode_models::types::{ChatMessage, FunctionCall, MessageContent, ToolCall};

        let mut ask = ChatMessage::assistant("");
        ask.tool_calls = Some(vec![ToolCall {
            id: "timed-call-1".to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "ask_user".to_string(),
                arguments: r#"{"question":"继续吗？","options":["是","否"],"timeout_secs":30}"#
                    .to_string(),
            },
        }]);
        let pending_result = {
            let mut m = ChatMessage::tool_result(
                "timed-call-1",
                r#"{"pending":true,"callId":"timed-call-1"}"#,
            );
            m.content = MessageContent::text(r#"{"pending":true,"callId":"timed-call-1"}"#);
            m
        };

        let mut data = SessionData::empty("ask-user-resume");
        data.messages = vec![ask, pending_result];
        let (provider, executor) = fresh_runtime();
        let restored = Session::from_data(data, provider, executor);

        let pending = restored.agent_loop().pending_questions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].call_id, "timed-call-1");
        assert_eq!(pending[0].state, PendingQuestionState::Continued);
        // 迟到回答通道挂回：新一轮开始后能把补充回答注入对话。
        assert_eq!(
            restored.agent_loop().late_answer_call_id(),
            Some("timed-call-1")
        );
    }
}
