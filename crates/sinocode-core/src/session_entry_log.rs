// =============================================================================
// Pi 风格条目级会话日志（sinocode-session-jsonl v2）
// =============================================================================
// 设计参考 earendil-works/pi 的会话条目树（`SessionEntry` / `id` + `parentId`）：
//
// 1. 会话不再只是「消息数组」，而是一串**带类型的一等条目**：消息、压缩、分支摘要、
//    上下文编辑、标签、用量、模型切换、会话信息等；
// 2. 条目通过 `parent_id` 串成树，模型上下文由「当前叶子」回溯得到路径后再投影，
//    因此可原位分支（同一份历史派生多条对话线）；
// 3. 压缩（compaction）作为一等条目持有 `first_kept_entry_id`：早期消息被摘要替换，
//    但原始条目仍保留在日志中，可审计、可回溯；
// 4. 上下文编辑（context_edit）是**追加式**的：不改写原始条目，只改变该条目对未来
//    模型上下文的贡献（删除或替换内容），从而在不破坏历史的前提下节省 token。
//
// 本模块同时是**跨工具互操作层**：可直接解析 Pi 的 v1/v2/v3 JSONL 会话文件
// （`type` + `parentId` + Pi 消息形状），也可以把 SinoCode 会话导出成 v2 条目日志。
// 内部权威存储仍是 JSON/SQLite，本模块只负责开放交换格式与上下文投影。

use crate::context::{CompactionRecord, ContextSnapshot};
use crate::error::{CoreError, CoreResult};
use crate::session::{SessionConfig, SessionStatus};
use crate::session_store::{SessionData, SESSION_JSONL_VERSION};
use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sinocode_models::types::{
    ChatMessage, ContentBlock, FunctionCall, ImageSource, MessageContent, ToolCall,
};
use std::collections::HashMap;

// =============================================================================
// 条目模型
// =============================================================================

/// 会话头（JSONL 第 1 行）
///
/// 兼容 Pi 的 `SessionHeader`：Pi 使用 `type:"session"` / `version` / `parentSession`，
/// 本模块在解析前统一把驼峰键归一化为下划线键。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionHeaderEntry {
    /// 格式版本（Pi v1 无此字段，按 1 处理）
    #[serde(default = "default_entry_log_version")]
    pub version: u32,
    pub id: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

/// 可解析的最高外部版本（Pi 当前为 v3；SinoCode 自身导出为 v2）
const MAX_ACCEPTED_SESSION_VERSION: u32 = 3;

fn default_entry_log_version() -> u32 {
    SESSION_JSONL_VERSION
}

/// 条目公共字段：`id` + `parent_id` 构成树结构
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EntryBase {
    pub id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub timestamp: String,
}

/// 消息条目：`message` 保留原始 JSON，兼容 SinoCode 与 Pi 两种消息形状
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    pub message: Value,
}

impl MessageEntry {
    fn is_system(&self) -> bool {
        self.message.get("role").and_then(Value::as_str) == Some("system")
    }
}

/// 压缩条目（对标 Pi `CompactionEntry`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactionEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    pub summary: String,
    /// 保留段第一条消息的条目 ID（Pi `firstKeptEntryId`）
    #[serde(default)]
    pub first_kept_entry_id: String,
    #[serde(default)]
    pub tokens_before: Option<u64>,
    /// 压缩边界处的完整系统提示与工具状态（Pi `systemMessage`）
    #[serde(default)]
    pub system_message: Option<Value>,
}

/// 分支摘要条目（对标 Pi `BranchSummaryEntry`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchSummaryEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    #[serde(default)]
    pub from_id: String,
    #[serde(default)]
    pub summary: String,
}

/// 追加式上下文编辑（对标 Pi `ContextEditEntry`）
///
/// `replacement` 为 `None`（Pi 的 `null`）表示把目标条目从模型上下文中移除；
/// 为 `Some` 时只替换目标条目的内容，不改变其角色/工具调用等元数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextEditEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    pub target_id: String,
    #[serde(default)]
    pub replacement: Option<Value>,
}

/// 标签条目（用户书签）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabelEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    pub target_id: String,
    #[serde(default)]
    pub label: Option<String>,
}

/// 会话元信息条目（显示名等）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfoEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    #[serde(default)]
    pub name: Option<String>,
}

/// 用量条目（可审计的 token/费用记录）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub usage: Value,
    #[serde(default)]
    pub note: Option<String>,
}

/// 模型切换条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelChangeEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model_id: String,
}

/// 思考等级切换条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThinkingLevelChangeEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    #[serde(default)]
    pub thinking_level: String,
}

/// 扩展私有状态条目（不参与模型上下文）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    #[serde(default)]
    pub custom_type: String,
    #[serde(default)]
    pub data: Value,
}

/// 扩展注入消息条目（参与模型上下文）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomMessageEntry {
    #[serde(flatten)]
    pub base: EntryBase,
    #[serde(default)]
    pub custom_type: String,
    #[serde(default)]
    pub content: Value,
    #[serde(default = "default_display")]
    pub display: bool,
}

fn default_display() -> bool {
    true
}

/// 会话条目（JSONL 每行一条）
///
/// 使用 `typ` 作为内部标签；解析 Pi 文件时会先把 `type` 归一化为 `typ`。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "typ", rename_all = "snake_case")]
pub enum SessionEntry {
    Message(MessageEntry),
    Compaction(CompactionEntry),
    BranchSummary(BranchSummaryEntry),
    ContextEdit(ContextEditEntry),
    Label(LabelEntry),
    SessionInfo(SessionInfoEntry),
    Usage(UsageEntry),
    ModelChange(ModelChangeEntry),
    ThinkingLevelChange(ThinkingLevelChangeEntry),
    Custom(CustomEntry),
    CustomMessage(CustomMessageEntry),
    /// 未知条目（向前兼容：解析时跳过，不影响上下文投影）
    #[serde(other)]
    Unknown,
}

impl SessionEntry {
    pub fn id(&self) -> Option<&str> {
        match self {
            SessionEntry::Message(e) => Some(&e.base.id),
            SessionEntry::Compaction(e) => Some(&e.base.id),
            SessionEntry::BranchSummary(e) => Some(&e.base.id),
            SessionEntry::ContextEdit(e) => Some(&e.base.id),
            SessionEntry::Label(e) => Some(&e.base.id),
            SessionEntry::SessionInfo(e) => Some(&e.base.id),
            SessionEntry::Usage(e) => Some(&e.base.id),
            SessionEntry::ModelChange(e) => Some(&e.base.id),
            SessionEntry::ThinkingLevelChange(e) => Some(&e.base.id),
            SessionEntry::Custom(e) => Some(&e.base.id),
            SessionEntry::CustomMessage(e) => Some(&e.base.id),
            SessionEntry::Unknown => None,
        }
    }

    pub fn parent_id(&self) -> Option<&str> {
        match self {
            SessionEntry::Message(e) => e.base.parent_id.as_deref(),
            SessionEntry::Compaction(e) => e.base.parent_id.as_deref(),
            SessionEntry::BranchSummary(e) => e.base.parent_id.as_deref(),
            SessionEntry::ContextEdit(e) => e.base.parent_id.as_deref(),
            SessionEntry::Label(e) => e.base.parent_id.as_deref(),
            SessionEntry::SessionInfo(e) => e.base.parent_id.as_deref(),
            SessionEntry::Usage(e) => e.base.parent_id.as_deref(),
            SessionEntry::ModelChange(e) => e.base.parent_id.as_deref(),
            SessionEntry::ThinkingLevelChange(e) => e.base.parent_id.as_deref(),
            SessionEntry::Custom(e) => e.base.parent_id.as_deref(),
            SessionEntry::CustomMessage(e) => e.base.parent_id.as_deref(),
            SessionEntry::Unknown => None,
        }
    }

    fn is_system_message(&self) -> bool {
        matches!(
            self,
            SessionEntry::Message(m)
                if m.message
                    .get("role")
                    .and_then(Value::as_str)
                    == Some("system")
        )
    }
}

// =============================================================================
// 条目日志
// =============================================================================

/// 条目日志：会话头 + 条目树 + 当前叶子
#[derive(Debug, Clone, Default)]
pub struct SessionEntryLog {
    pub header: Option<SessionHeaderEntry>,
    pub entries: Vec<SessionEntry>,
    /// 当前叶子条目 ID；缺省时取最后一条有效条目
    pub leaf: Option<String>,
}

impl SessionEntryLog {
    /// 由条目构造日志（自动跳过未知条目、去重 ID、推导叶子）
    pub fn from_entries(header: SessionHeaderEntry, entries: Vec<SessionEntry>) -> Self {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut kept: Vec<SessionEntry> = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(id) = entry.id().map(str::to_string) else {
                continue; // Unknown
            };
            if seen.contains_key(&id) {
                continue; // 重复 ID 忽略，保持日志可解析
            }
            seen.insert(id, kept.len());
            kept.push(entry);
        }
        let leaf = kept.iter().rev().find_map(|e| e.id().map(str::to_string));
        Self {
            header: Some(header),
            entries: kept,
            leaf,
        }
    }

    /// 解析 JSONL 文本
    ///
    /// 接受：
    /// - SinoCode v1（`typ` + 消息行 + `meta` 行）
    /// - SinoCode v2（本模块格式）
    /// - Pi v1/v2/v3（`type` + `parentId`，消息为 Pi 形状）
    pub fn parse(text: &str) -> CoreResult<(Self, Option<Value>)> {
        let values: Result<Vec<Value>, _> = serde_json::Deserializer::from_str(text)
            .into_iter::<Value>()
            .collect();
        let values =
            values.map_err(|e| CoreError::SessionError(format!("JSONL 解析失败: {}", e)))?;
        Self::parse_values(values)
    }

    /// 解析已分割的 JSON 值序列（便于调用方复用一次解析结果）
    pub fn parse_values(values: Vec<Value>) -> CoreResult<(Self, Option<Value>)> {
        if values.is_empty() {
            return Err(CoreError::SessionError(
                "JSONL 缺少会话头（第 1 行须为会话头）".into(),
            ));
        }

        let mut header: Option<SessionHeaderEntry> = None;
        let mut entries: Vec<SessionEntry> = Vec::new();
        let mut meta: Option<Value> = None;

        for (idx, raw) in values.into_iter().enumerate() {
            let value = normalize_entry_value(raw);
            let typ = value
                .get("typ")
                .or_else(|| value.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match typ {
                "session" => {
                    if header.is_some() {
                        return Err(CoreError::SessionError("JSONL 中出现多个会话头".into()));
                    }
                    let mut h: SessionHeaderEntry = serde_json::from_value(value)
                        .map_err(|e| CoreError::SessionError(format!("会话头解析失败: {}", e)))?;
                    if h.version == 0 {
                        h.version = 1;
                    }
                    if h.version > MAX_ACCEPTED_SESSION_VERSION {
                        return Err(CoreError::SessionError(format!(
                            "不支持的 JSONL 会话版本: {}（当前支持 ≤ {}）",
                            h.version, MAX_ACCEPTED_SESSION_VERSION
                        )));
                    }
                    header = Some(h);
                }
                "meta" => {
                    meta = value.get("data").cloned();
                }
                _ => {
                    if header.is_none() {
                        return Err(CoreError::SessionError(
                            "JSONL 缺少会话头（首条目必须是会话头）".into(),
                        ));
                    }
                    let entry: SessionEntry = serde_json::from_value(value).map_err(|e| {
                        CoreError::SessionError(format!("第 {} 个条目解析失败: {}", idx + 1, e))
                    })?;
                    if !matches!(entry, SessionEntry::Unknown) {
                        entries.push(entry);
                    }
                }
            }
        }

        let header = header.ok_or_else(|| {
            CoreError::SessionError("JSONL 缺少会话头（首条目须为会话头）".into())
        })?;
        let mut log = Self::from_entries(header, entries);
        // 保留文件里显式声明的叶子（如有），否则用最后一条
        if log.leaf.is_none() {
            log.leaf = log.entries.last().and_then(|e| e.id().map(str::to_string));
        }
        Ok((log, meta))
    }

    fn index_map(&self) -> HashMap<&str, usize> {
        let mut map = HashMap::with_capacity(self.entries.len());
        for (i, entry) in self.entries.iter().enumerate() {
            if let Some(id) = entry.id() {
                map.insert(id, i);
            }
        }
        map
    }

    pub fn entry(&self, id: &str) -> Option<&SessionEntry> {
        self.index_map()
            .get(id)
            .and_then(|idx| self.entries.get(*idx))
    }

    /// 当前叶子（缺省最后一条）
    pub fn leaf_id(&self) -> Option<&str> {
        self.leaf
            .as_deref()
            .or_else(|| self.entries.last().and_then(|e| e.id()))
    }

    /// 从根到当前叶子的活动路径
    pub fn active_path(&self) -> Vec<&SessionEntry> {
        let mut out: Vec<&SessionEntry> = Vec::new();
        let mut cursor = self.leaf_id().map(str::to_string);
        let mut guard = 0usize;
        let entries = &self.entries;
        // 线性回溯：条目数量通常是会话消息量级，避免额外分配索引表
        while let Some(id) = cursor {
            guard += 1;
            if guard > entries.len() + 1 {
                break; // 防御：环或超长链
            }
            let Some(entry) = entries.iter().find(|e| e.id() == Some(id.as_str())) else {
                break;
            };
            cursor = entry.parent_id().map(str::to_string);
            out.push(entry);
        }
        out.reverse();
        out
    }

    pub fn children(&self, id: &str) -> Vec<&SessionEntry> {
        self.entries
            .iter()
            .filter(|e| e.parent_id() == Some(id))
            .collect()
    }

    /// 活动路径上最新的标签映射（target_id → label）
    pub fn labels(&self) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for entry in self.active_path() {
            if let SessionEntry::Label(label) = entry {
                if let Some(text) = &label.label {
                    out.insert(label.target_id.clone(), text.clone());
                }
            }
        }
        out
    }

    /// 活动路径上最新的模型 ID
    pub fn latest_model(&self) -> Option<String> {
        self.active_path().iter().rev().find_map(|entry| {
            if let SessionEntry::ModelChange(change) = entry {
                if change.model_id.is_empty() {
                    None
                } else {
                    Some(change.model_id.clone())
                }
            } else {
                None
            }
        })
    }

    /// 压缩感知的上下文条目序列（对标 Pi `buildContextEntries`）
    ///
    /// 最新压缩条目本身进入上下文（贡献摘要），其后只保留
    /// `first_kept_entry_id` 起的条目；更早的普通条目被摘要替代。
    pub fn context_entries(&self) -> Vec<&SessionEntry> {
        let path = self.active_path();
        let Some(compaction_idx) = path
            .iter()
            .rposition(|e| matches!(e, SessionEntry::Compaction(_)))
        else {
            return path;
        };
        let SessionEntry::Compaction(compaction) = path[compaction_idx] else {
            return path;
        };

        let mut out: Vec<&SessionEntry> = Vec::with_capacity(path.len());
        out.push(path[compaction_idx]);
        let mut found_first_kept = compaction.first_kept_entry_id.is_empty();
        for entry in path.iter().take(compaction_idx) {
            if entry.id() == Some(compaction.first_kept_entry_id.as_str()) {
                found_first_kept = true;
            }
            if found_first_kept && !entry.is_system_message() {
                out.push(entry);
            }
        }
        out.extend(path.iter().skip(compaction_idx + 1).copied());
        out
    }

    /// 投影为模型可见消息（对标 Pi `buildSessionContext`）
    ///
    /// - 最新压缩条目 → 摘要消息（+ 可选系统消息）；
    /// - 分支摘要 / 扩展消息 → 用户消息；
    /// - `context_edit` 追加式生效：`null` 删除目标，有值替换内容。
    pub fn projected_messages(&self) -> Vec<ChatMessage> {
        self.project_messages(true)
    }

    /// 投影实现；`include_compaction_summary=false` 时摘要由调用方（ContextSnapshot）
    /// 承载，避免导入后摘要消息与压缩快照重复出现。
    fn project_messages(&self, include_compaction_summary: bool) -> Vec<ChatMessage> {
        let context = self.context_entries();
        let mut edits: HashMap<&str, &ContextEditEntry> = HashMap::new();
        for entry in &context {
            if let SessionEntry::ContextEdit(edit) = entry {
                edits.insert(edit.target_id.as_str(), edit);
            }
        }

        let mut out: Vec<ChatMessage> = Vec::new();
        for (idx, entry) in context.iter().enumerate() {
            match entry {
                SessionEntry::Message(msg_entry) => {
                    let Some(mut msg) = chat_message_from_value(&msg_entry.message) else {
                        continue;
                    };
                    // 条目 id 即消息稳定 id：Pi 形状 / 老 JSONL 里 message 对象
                    // 没有 id 时，用条目 id 回填，导入后仍可被 context_edit 定位。
                    if msg.id.is_none() && !msg_entry.base.id.is_empty() {
                        msg.id = Some(msg_entry.base.id.clone());
                    }
                    if let Some(edit) = edits.get(msg_entry.base.id.as_str()) {
                        if edit.replacement.is_none() {
                            continue; // 移除：不进入模型上下文
                        }
                        let replacement = edit.replacement.as_ref().unwrap();
                        let content = replacement
                            .get("content")
                            .cloned()
                            .unwrap_or_else(|| replacement.clone());
                        msg.content = message_content_from_value(&content);
                    }
                    out.push(msg);
                }
                SessionEntry::Compaction(compaction) if idx == 0 && include_compaction_summary => {
                    if let Some(system) = &compaction.system_message {
                        if let Some(msg) = chat_message_from_value(system) {
                            out.push(msg);
                        }
                    }
                    // 合成摘要/扩展注入不是用户输入：必须带 agent-injected 标记，
                    // 否则导入后 resume 会被 GUI 渲染成用户气泡、被压缩管线当成
                    // 用户意图（与运行时 agent/entry_tree.rs 的产出同口径）。
                    out.push(ChatMessage::user_injected(format!(
                        "[上下文压缩摘要]\n{}",
                        compaction.summary
                    )));
                }
                SessionEntry::BranchSummary(summary) if !summary.summary.is_empty() => {
                    out.push(ChatMessage::user_injected(format!(
                        "[分支摘要]\n{}",
                        summary.summary
                    )));
                }
                SessionEntry::CustomMessage(custom) => {
                    let text = message_content_from_value(&custom.content).as_text();
                    if !text.is_empty() {
                        out.push(ChatMessage::user_injected(text));
                    }
                }
                // 旧压缩条目（idx > 0）与其它元数据条目不参与上下文
                _ => {}
            }
        }
        out
    }

    /// 活动路径上的全部原始消息（不应用压缩/上下文编辑）
    fn raw_active_messages(&self) -> Vec<ChatMessage> {
        self.active_path()
            .iter()
            .filter_map(|entry| match entry {
                SessionEntry::Message(msg_entry) => {
                    let mut msg = chat_message_from_value(&msg_entry.message)?;
                    // 与 project_messages 同口径：Pi 形状 / 老 JSONL 的 message
                    // 对象可能没有 id，用条目 id 回填，避免 meta 导入路径
                    // （to_session_data 的 has_meta 分支）把稳定 id 丢掉。
                    if msg.id.is_none() && !msg_entry.base.id.is_empty() {
                        msg.id = Some(msg_entry.base.id.clone());
                    }
                    Some(msg)
                }
                _ => None,
            })
            .collect()
    }

    /// 转为 SinoCode 会话数据
    ///
    /// - `meta` 存在（SinoCode v2 自身导出）：以 meta 为准，消息取活动路径的**原始**
    ///   历史，保证往返无损；
    /// - `meta` 缺失（外部/Pi 导入）：消息取**压缩投影**，并把压缩条目映射到
    ///   `ContextSnapshot`，让 SinoCode 继续以摘要+保留段的方式工作。
    pub fn to_session_data(&self, meta: Option<Value>) -> CoreResult<SessionData> {
        let header = self
            .header
            .clone()
            .ok_or_else(|| CoreError::SessionError("条目日志缺少会话头".into()))?;
        let has_meta = meta.is_some();

        let mut data: SessionData = match meta {
            Some(value) => serde_json::from_value(value)
                .map_err(|e| CoreError::SessionError(format!("meta.data 反序列化失败: {}", e)))?,
            None => {
                let created = parse_rfc3339(&header.timestamp).unwrap_or_else(Utc::now);
                SessionData {
                    id: header.id.clone(),
                    title: header.title.clone(),
                    created_at: created,
                    updated_at: created,
                    status: SessionStatus::New,
                    config: SessionConfig::default(),
                    messages: Vec::new(),
                    snapshots: Vec::new(),
                    snapshot_index: 0,
                    events: None,
                    parent_session_id: header.parent_session_id.clone(),
                    project_root: None,
                    agent_loop_state: None,
                    goal_state: None,
                    model: None,
                    interrupt_reason: None,
                    context_snapshot: None,
                    iteration_count: 0,
                    tool_call_decisions: HashMap::new(),
                    rewind_undo_snapshot: None,
                    task_events: Vec::new(),
                    entry_tree: None,

                    message_feedback: Vec::new(),
                }
            }
        };

        // 头字段优先，保证 id / 标题 / 工作目录一致
        data.id = header.id.clone();
        if data.title.is_none() {
            data.title = header.title.clone().or_else(|| self.session_display_name());
        }
        if data.config.working_dir.is_none() {
            data.config.working_dir = header.cwd.clone();
        }
        if header.parent_session_id.is_some() {
            data.parent_session_id = header.parent_session_id.clone();
        }

        if has_meta {
            data.messages = self.raw_active_messages();
        } else {
            // 摘要进入 ContextSnapshot，消息只保留未被压缩的原始段
            data.messages = self.project_messages(false);
            self.apply_compaction_snapshot(&mut data);
            if let Some(model) = self.latest_model() {
                data.model = Some(model);
            }
        }
        Ok(data)
    }

    /// 活动路径上的会话显示名（session_info 条目的 name）
    fn session_display_name(&self) -> Option<String> {
        self.active_path().iter().rev().find_map(|entry| {
            if let SessionEntry::SessionInfo(info) = entry {
                info.name.clone()
            } else {
                None
            }
        })
    }

    /// 把最新压缩条目映射为 SinoCode 的一等压缩记录
    fn apply_compaction_snapshot(&self, data: &mut SessionData) {
        let path = self.active_path();
        let Some(compaction_idx) = path
            .iter()
            .rposition(|e| matches!(e, SessionEntry::Compaction(_)))
        else {
            return;
        };
        let SessionEntry::Compaction(compaction) = path[compaction_idx] else {
            return;
        };

        // `first_kept_index`：保留段第一条在「非 system 消息」中的序号
        let first_kept_index = path
            .iter()
            .position(|e| e.id() == Some(compaction.first_kept_entry_id.as_str()))
            .map(|pos| {
                path.iter()
                    .take(pos)
                    .filter(|e| matches!(e, SessionEntry::Message(m) if !m.is_system()))
                    .count()
            })
            .unwrap_or(0);
        let messages_before = path
            .iter()
            .take(compaction_idx + 1)
            .filter(|e| matches!(e, SessionEntry::Message(_)))
            .count();
        let timestamp_ms = parse_rfc3339(&compaction.base.timestamp)
            .map(|t| t.timestamp_millis())
            .unwrap_or(0);

        data.context_snapshot = Some(ContextSnapshot {
            compacted_summary: Some(compaction.summary.clone()),
            compaction_count: 1,
            compactions: vec![CompactionRecord {
                summary: compaction.summary.clone(),
                first_kept_index,
                messages_before,
                messages_after: data.messages.len(),
                tokens_before: compaction.tokens_before.map(|v| v as usize),
                mode: "llm".into(),
                timestamp_ms,
            }],
            ..Default::default()
        });
    }

    /// 由 SinoCode 会话数据构造条目日志
    pub fn from_session_data(data: &SessionData) -> Self {
        let header = SessionHeaderEntry {
            version: SESSION_JSONL_VERSION,
            id: data.id.clone(),
            timestamp: data.created_at.to_rfc3339(),
            title: data.title.clone(),
            cwd: data.config.working_dir.clone(),
            parent_session_id: data.parent_session_id.clone(),
        };

        let compactions: Vec<&CompactionRecord> = data
            .context_snapshot
            .as_ref()
            .map(|snapshot| snapshot.compactions.iter().collect())
            .unwrap_or_default();

        // 条目 id 优先用运行时消息的稳定 id（会话存储迁移后必有），旧数据
        // 回退到位置式 `m{i}`。这样导出的条目树与 JSON 主存储指向同一条消息，
        // `context_edit` / 分支摘要才能跨导出、导入稳定定位。
        let entry_ids: Vec<String> = data
            .messages
            .iter()
            .enumerate()
            .map(|(i, msg)| {
                msg.id
                    .clone()
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| format!("m{i}"))
            })
            .collect();

        // 非 system 消息的原始下标序列：`first_kept_index` 按此序列寻址
        let non_system_indices: Vec<usize> = data
            .messages
            .iter()
            .enumerate()
            .filter(|(_, msg)| msg.role != "system")
            .map(|(i, _)| i)
            .collect();

        // 每条压缩记录：在其「压缩时已存在的最后一条消息」之后插入（Pi 的追加语义），
        // `first_kept_entry_id` 指向保留段第一条消息。
        let mut collapses: Vec<(usize, String, String, &CompactionRecord)> = compactions
            .iter()
            .copied()
            .enumerate()
            .map(|(n, record)| {
                let first_kept_msg = non_system_indices
                    .get(record.first_kept_index)
                    .copied()
                    .or_else(|| non_system_indices.last().copied());
                let first_kept_entry_id = first_kept_msg
                    .map(|i| entry_ids[i].clone())
                    .unwrap_or_default();
                let insert_after = record
                    .messages_before
                    .checked_sub(1)
                    .filter(|_| !data.messages.is_empty())
                    .map(|i| i.min(data.messages.len() - 1));
                (
                    // `usize::MAX` 表示空会话/无消息：压缩条目直接放到消息之前
                    insert_after.unwrap_or(usize::MAX),
                    format!("c{}", n),
                    first_kept_entry_id,
                    record,
                )
            })
            .collect();
        collapses.sort_by_key(|(insert_after, _, _, _)| *insert_after);

        let mut entries: Vec<SessionEntry> = Vec::new();
        let mut prev: Option<String> = None;
        let mut next_compaction = 0usize;

        // 空会话（或 messages_before=0）：压缩条目先入链
        while next_compaction < collapses.len() && collapses[next_compaction].0 == usize::MAX {
            let (_, entry_id, first_kept, record) = &collapses[next_compaction];
            entries.push(SessionEntry::Compaction(CompactionEntry {
                base: EntryBase {
                    id: entry_id.clone(),
                    parent_id: prev.clone(),
                    timestamp: millis_to_rfc3339(record.timestamp_ms),
                },
                summary: record.summary.clone(),
                first_kept_entry_id: first_kept.clone(),
                tokens_before: record.tokens_before.map(|v| v as u64),
                system_message: None,
            }));
            prev = Some(entry_id.clone());
            next_compaction += 1;
        }

        // ── P4：导出非活动分支与 context_edit（Pi v2 树形）──────────────────
        // 这些条目挂在活动链**之前**：解析侧 leaf 取「最后一条条目」，把
        // 分支/编辑放后面会让 leaf 落到非活动条目上，活动路径投影随之走偏。
        // parent 指向活动链条目属于前向引用，JSONL 解析按 id 索引，无碍。
        let active_last_id = entry_ids.last().cloned();
        if let Some(tree) = &data.entry_tree {
            // 分支消息 id 防碰撞：旧数据的位置式 id（m{i}）可能已在活动链占用；
            // 缺 id 或撞 id 一律按确定性命名空间重派生（导出→导入幂等）
            let mut used_ids: std::collections::HashSet<String> =
                entry_ids.iter().cloned().collect();
            let mut branch_entry_ids: Vec<Vec<String>> = Vec::with_capacity(tree.branches.len());
            for (bi, branch) in tree.branches.iter().enumerate() {
                let mut ids = Vec::with_capacity(branch.messages.len());
                for (j, m) in branch.messages.iter().enumerate() {
                    let mut id = match m
                        .id
                        .clone()
                        .filter(|id| !id.is_empty() && !used_ids.contains(id))
                    {
                        Some(id) => id,
                        None => format!("{}/branch/{}/{}", data.id, bi, j),
                    };
                    let mut k = 0u32;
                    while used_ids.contains(&id) {
                        k += 1;
                        id = format!("{}/branch/{}/{}#{}", data.id, bi, j, k);
                    }
                    used_ids.insert(id.clone());
                    ids.push(id);
                }
                branch_entry_ids.push(ids);
            }

            // 分支消息条目 + 分支摘要条目（Pi BranchSummaryEntry 形状）
            for (bi, branch) in tree.branches.iter().enumerate() {
                let ids = &branch_entry_ids[bi];
                let mut prev_branch: Option<String> = if branch.root_parent.is_empty() {
                    None
                } else if used_ids.contains(&branch.root_parent) {
                    Some(branch.root_parent.clone())
                } else {
                    // 防御：分支点已被压缩/重写吞掉 → 挂到活动链尾（仍可审计）
                    active_last_id.clone()
                };
                for (j, m) in branch.messages.iter().enumerate() {
                    entries.push(SessionEntry::Message(MessageEntry {
                        base: EntryBase {
                            id: ids[j].clone(),
                            parent_id: prev_branch.clone(),
                            timestamp: m
                                .timestamp_secs
                                .map(|secs| millis_to_rfc3339(secs as i64 * 1000))
                                .unwrap_or_default(),
                        },
                        message: crate::session_store::persisted_message_value(m)
                            .unwrap_or(Value::Null),
                    }));
                    prev_branch = Some(ids[j].clone());
                }
                if let Some(summary) = &branch.summary {
                    if !summary.is_empty() {
                        entries.push(SessionEntry::BranchSummary(BranchSummaryEntry {
                            base: EntryBase {
                                id: format!("bs{}", bi),
                                parent_id: prev_branch.clone(),
                                timestamp: String::new(),
                            },
                            from_id: prev_branch.unwrap_or_default(),
                            summary: summary.clone(),
                        }));
                    }
                }
            }
        }

        for (i, msg) in data.messages.iter().enumerate() {
            let msg_id = entry_ids[i].clone();
            entries.push(SessionEntry::Message(MessageEntry {
                base: EntryBase {
                    id: msg_id.clone(),
                    parent_id: prev.clone(),
                    timestamp: msg
                        .timestamp_secs
                        .map(|secs| millis_to_rfc3339(secs as i64 * 1000))
                        .unwrap_or_default(),
                },
                // 与会话 JSON 共用「协议 JSON + 显式 id」的持久化形状；
                // 协议 Serialize 本身不输出 id，避免污染模型请求 / RPC wire。
                message: crate::session_store::persisted_message_value(msg).unwrap_or(Value::Null),
            }));
            prev = Some(msg_id);

            // 该消息是压缩时最后一条已存在消息 → 追加压缩条目
            while next_compaction < collapses.len() && collapses[next_compaction].0 == i {
                let (_, entry_id, first_kept, record) = &collapses[next_compaction];
                entries.push(SessionEntry::Compaction(CompactionEntry {
                    base: EntryBase {
                        id: entry_id.clone(),
                        parent_id: prev.clone(),
                        timestamp: millis_to_rfc3339(record.timestamp_ms),
                    },
                    summary: record.summary.clone(),
                    first_kept_entry_id: first_kept.clone(),
                    tokens_before: record.tokens_before.map(|v| v as u64),
                    system_message: None,
                }));
                prev = Some(entry_id.clone());
                next_compaction += 1;
            }
        }

        // 防御：越界压缩记录追加到末尾（仍可审计）
        while next_compaction < collapses.len() {
            let (_, entry_id, first_kept, record) = &collapses[next_compaction];
            entries.push(SessionEntry::Compaction(CompactionEntry {
                base: EntryBase {
                    id: entry_id.clone(),
                    parent_id: prev.clone(),
                    timestamp: millis_to_rfc3339(record.timestamp_ms),
                },
                summary: record.summary.clone(),
                first_kept_entry_id: first_kept.clone(),
                tokens_before: record.tokens_before.map(|v| v as u64),
                system_message: None,
            }));
            prev = Some(entry_id.clone());
            next_compaction += 1;
        }

        // ── P4：context_edit 条目（追加式）────────────────────────────────
        // 放在活动链**之后**且 parent = 当前活动叶子：解析侧 leaf 取最后一条
        // 条目、从 parent 回溯活动路径，这样 (a) 编辑条目落在活动路径上，
        // 投影才能生效；(b) leaf 回溯仍经过完整活动链。编辑的分支相对锚点
        // （created_at_leaf）由 meta.data.entry_tree 全量保真，条目层只保证
        // 「最新编辑生效」的投影语义。
        if let Some(tree) = &data.entry_tree {
            for (n, edit) in tree.edits.iter().enumerate() {
                entries.push(SessionEntry::ContextEdit(ContextEditEntry {
                    base: EntryBase {
                        id: format!("e{}", n),
                        parent_id: prev.clone(),
                        timestamp: millis_to_rfc3339(edit.created_at_ms),
                    },
                    target_id: edit.target_id.clone(),
                    replacement: edit
                        .replacement
                        .as_ref()
                        .map(|content| serde_json::json!({ "content": content })),
                }));
            }
        }

        Self::from_entries(header, entries)
    }

    /// 序列化为 JSONL（不含 meta 行）
    pub fn to_jsonl(&self) -> CoreResult<String> {
        let mut out = String::new();
        let header = self
            .header
            .as_ref()
            .ok_or_else(|| CoreError::SessionError("条目日志缺少会话头".into()))?;
        out.push_str(
            &serde_json::to_string(&HeaderLine {
                typ: "session".into(),
                version: header.version,
                id: header.id.clone(),
                timestamp: header.timestamp.clone(),
                title: header.title.clone(),
                cwd: header.cwd.clone(),
                parent_session_id: header.parent_session_id.clone(),
            })
            .map_err(CoreError::SerializationError)?,
        );
        out.push('\n');
        for entry in &self.entries {
            out.push_str(&serde_json::to_string(entry).map_err(CoreError::SerializationError)?);
            out.push('\n');
        }
        Ok(out)
    }
}

/// 会话头线格式（`SessionHeaderEntry` 不含 `typ`，单独包装为 JSONL 首行）
#[derive(Debug, Clone, Serialize)]
struct HeaderLine {
    typ: String,
    version: u32,
    id: String,
    timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_session_id: Option<String>,
}

// =============================================================================
// 消息形状归一化（Pi ↔ SinoCode）
// =============================================================================

/// 把条目 JSON 中的 Pi 驼峰键归一化为内部下划线键
fn normalize_entry_value(mut value: Value) -> Value {
    if let Some(obj) = value.as_object_mut() {
        for (from, to) in [
            ("type", "typ"),
            ("parentId", "parent_id"),
            ("parentSession", "parent_session_id"),
            ("firstKeptEntryId", "first_kept_entry_id"),
            ("tokensBefore", "tokens_before"),
            ("systemMessage", "system_message"),
            ("targetId", "target_id"),
            ("customType", "custom_type"),
            ("modelId", "model_id"),
            ("thinkingLevel", "thinking_level"),
            ("fromId", "from_id"),
            ("fromHook", "from_hook"),
        ] {
            if let Some(v) = obj.remove(from) {
                obj.entry(to.to_string()).or_insert(v);
            }
        }
    }
    value
}

/// 判断消息 JSON 是否带有 Pi 专有字段（需走 Pi 形状转换）
fn looks_like_pi_message(obj: &Map<String, Value>) -> bool {
    if matches!(
        obj.get("role").and_then(Value::as_str),
        Some("toolResult") | Some("custom")
    ) {
        return true;
    }
    if obj.get("toolCallId").is_some() || obj.get("toolCalls").is_some() {
        return true;
    }
    obj.get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items.iter().any(|item| {
                matches!(
                    item.get("type").and_then(Value::as_str),
                    Some("toolCall")
                        | Some("tool_call")
                        | Some("thinking")
                        | Some("image_url")
                        | Some("reasoning")
                )
            })
        })
        .unwrap_or(false)
}

/// 把任意消息 JSON 转为 SinoCode `ChatMessage`
pub fn chat_message_from_value(value: &Value) -> Option<ChatMessage> {
    let obj = value.as_object()?;
    if !looks_like_pi_message(obj) {
        if let Ok(msg) = serde_json::from_value::<ChatMessage>(value.clone()) {
            return Some(msg);
        }
        // 空 content（assistant 仅含 tool_calls 时序列化为 null）→ 补空串后重试，
        // 避免丢失 tool_calls 等 SinoCode 原生字段
        let mut normalized = value.clone();
        if let Some(map) = normalized.as_object_mut() {
            match map.get("content") {
                None | Some(Value::Null) => {
                    map.insert("content".into(), Value::String(String::new()));
                }
                _ => {}
            }
        }
        if let Ok(msg) = serde_json::from_value::<ChatMessage>(normalized) {
            return Some(msg);
        }
    }

    let pi_role = obj.get("role").and_then(Value::as_str).unwrap_or("user");
    let role = match pi_role {
        "toolResult" => "tool",
        "custom" => "user",
        other => other,
    }
    .to_string();

    let mut reasoning: Option<String> = None;
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let content = convert_content(obj.get("content"), &mut reasoning, &mut tool_calls);

    let tool_call_id = obj
        .get("toolCallId")
        .or_else(|| obj.get("tool_call_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let timestamp_secs = obj
        .get("timestamp_secs")
        .and_then(Value::as_u64)
        .or_else(|| {
            obj.get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339)
                .map(|t| t.timestamp() as u64)
        });

    // Pi 形状的消息对象通常不带 id（id 在条目层）；若有则沿用，
    // 没有时由 `projected_messages` 用条目 id 兜底。
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty());

    Some(ChatMessage {
        id,
        role,
        content,
        tool_calls: if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        },
        tool_call_id,
        name: obj.get("name").and_then(Value::as_str).map(str::to_string),
        reasoning_content: reasoning,
        thinking_signature: obj
            .get("thinking_signature")
            .and_then(Value::as_str)
            .map(str::to_string),
        timestamp_secs,
    })
}

/// 内容 JSON → SinoCode `MessageContent`
fn message_content_from_value(content: &Value) -> MessageContent {
    let mut reasoning = None;
    let mut tool_calls = Vec::new();
    convert_content(Some(content), &mut reasoning, &mut tool_calls)
}

/// 兼容字符串/文本块/图片块/Pi 工具调用块的内容转换
fn convert_content(
    content: Option<&Value>,
    reasoning: &mut Option<String>,
    tool_calls: &mut Vec<ToolCall>,
) -> MessageContent {
    match content {
        None | Some(Value::Null) => MessageContent::text(""),
        Some(Value::String(text)) => MessageContent::text(text.clone()),
        Some(Value::Array(items)) => {
            let mut text_parts: Vec<String> = Vec::new();
            let mut blocks: Vec<ContentBlock> = Vec::new();
            let mut has_non_text = false;

            for item in items {
                let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "text" => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            text_parts.push(text.to_string());
                            blocks.push(ContentBlock::Text {
                                text: text.to_string(),
                            });
                        }
                    }
                    "thinking" | "reasoning" => {
                        let text = item
                            .get("thinking")
                            .or_else(|| item.get("text"))
                            .and_then(Value::as_str);
                        if let Some(text) = text {
                            reasoning.get_or_insert_with(String::new).push_str(text);
                        }
                        has_non_text = true;
                    }
                    "image" => {
                        if let Some(source) = item.get("source").and_then(image_source_from_value) {
                            blocks.push(ContentBlock::Image { source });
                            has_non_text = true;
                        }
                    }
                    "image_url" => {
                        if let Some(url) = item
                            .get("image_url")
                            .and_then(|v| v.get("url"))
                            .and_then(Value::as_str)
                        {
                            blocks.push(ContentBlock::Image {
                                source: ImageSource::Url {
                                    url: url.to_string(),
                                },
                            });
                            has_non_text = true;
                        }
                    }
                    "toolCall" | "tool_call" | "tool_use" => {
                        let id = item
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        // Pi 用 `arguments` 对象，Anthropic 用 `input` 对象
                        let args = item
                            .get("arguments")
                            .or_else(|| item.get("input"))
                            .cloned()
                            .unwrap_or_else(|| Value::Object(Map::new()));
                        tool_calls.push(ToolCall {
                            id,
                            call_type: "function".into(),
                            function: FunctionCall {
                                name,
                                arguments: serde_json::to_string(&args)
                                    .unwrap_or_else(|_| "{}".into()),
                            },
                        });
                        has_non_text = true;
                    }
                    _ => {}
                }
            }

            if has_non_text && !blocks.is_empty() {
                MessageContent::Blocks(blocks)
            } else {
                MessageContent::text(text_parts.join("\n"))
            }
        }
        _ => MessageContent::text(""),
    }
}

fn image_source_from_value(value: &Value) -> Option<ImageSource> {
    match value.get("type").and_then(Value::as_str) {
        Some("base64") => Some(ImageSource::Base64 {
            media_type: value
                .get("mediaType")
                .or_else(|| value.get("media_type"))
                .and_then(Value::as_str)
                .unwrap_or("image/png")
                .to_string(),
            data: value.get("data").and_then(Value::as_str)?.to_string(),
        }),
        Some("url") => Some(ImageSource::Url {
            url: value.get("url").and_then(Value::as_str)?.to_string(),
        }),
        _ => None,
    }
}

fn parse_rfc3339(text: &str) -> Option<DateTime<Utc>> {
    if text.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn millis_to_rfc3339(millis: i64) -> String {
    if millis <= 0 {
        return String::new();
    }
    Utc.timestamp_millis_opt(millis)
        .single()
        .map(|t| t.to_rfc3339())
        .unwrap_or_default()
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message_entry(id: &str, parent: Option<&str>, role: &str, text: &str) -> SessionEntry {
        SessionEntry::Message(MessageEntry {
            base: EntryBase {
                id: id.into(),
                parent_id: parent.map(str::to_string),
                timestamp: String::new(),
            },
            message: json!({ "role": role, "content": text }),
        })
    }

    fn header() -> SessionHeaderEntry {
        SessionHeaderEntry {
            version: SESSION_JSONL_VERSION,
            id: "s1".into(),
            timestamp: "2026-01-01T00:00:00Z".into(),
            title: Some("测试会话".into()),
            cwd: Some("/tmp".into()),
            parent_session_id: None,
        }
    }

    #[test]
    fn active_path_follows_leaf_branch() {
        // s1 → u1 → a1 → u2(a)
        //            └→ u2b(b)   ← 当前叶子走 b 分支
        let log = SessionEntryLog::from_entries(
            header(),
            vec![
                message_entry("u1", Some("s1"), "user", "first"),
                message_entry("a1", Some("u1"), "assistant", "answer"),
                message_entry("u2", Some("a1"), "user", "branch-a"),
                message_entry("u2b", Some("a1"), "user", "branch-b"),
            ],
        );
        let path: Vec<_> = log.active_path().iter().filter_map(|e| e.id()).collect();
        assert_eq!(path, vec!["u1", "a1", "u2b"]);

        let children: Vec<_> = log.children("a1").iter().filter_map(|e| e.id()).collect();
        assert_eq!(children, vec!["u2", "u2b"]);
    }

    #[test]
    fn compaction_drops_summarized_messages() {
        let log = SessionEntryLog::from_entries(
            header(),
            vec![
                message_entry("u1", Some("s1"), "user", "old-1"),
                message_entry("a1", Some("u1"), "assistant", "old-2"),
                SessionEntry::Compaction(CompactionEntry {
                    base: EntryBase {
                        id: "c1".into(),
                        parent_id: Some("a1".into()),
                        timestamp: String::new(),
                    },
                    summary: "早起对话摘要".into(),
                    first_kept_entry_id: "u2".into(),
                    tokens_before: Some(500),
                    system_message: None,
                }),
                message_entry("u2", Some("c1"), "user", "kept-1"),
                message_entry("a2", Some("u2"), "assistant", "kept-2"),
            ],
        );

        let messages = log.projected_messages();
        let texts: Vec<String> = messages.iter().map(|m| m.content.as_text()).collect();
        assert_eq!(texts.len(), 3, "摘要 + 两条保留消息");
        assert!(texts[0].contains("上下文压缩摘要"));
        assert!(texts[1].contains("kept-1"));
        assert!(texts[2].contains("kept-2"));
        assert!(
            messages[0].is_user_injected(),
            "导入投影的压缩摘要是引擎合成消息，必须带 agent-injected 标记"
        );

        let data = log.to_session_data(None).unwrap();
        let snapshot = data.context_snapshot.expect("压缩应映射为 ContextSnapshot");
        assert_eq!(snapshot.compactions.len(), 1);
        assert_eq!(snapshot.compactions[0].first_kept_index, 2);
        assert_eq!(snapshot.compactions[0].tokens_before, Some(500));
        assert_eq!(snapshot.compacted_summary.as_deref(), Some("早起对话摘要"));
    }

    /// JSONL 导入投影的分支摘要 / 扩展注入消息都是引擎合成内容，不是用户输入：
    /// 必须带 agent-injected 标记，否则 resume 后被 GUI 渲染成用户气泡、被压缩
    /// 管线（generate_summary / 折叠 first_user_text / ceiling 保护名额）当成
    /// 用户意图。与运行时 agent/entry_tree.rs 的 `[分支摘要]` 产出同口径。
    #[test]
    fn branch_summary_and_custom_message_projection_are_agent_injected() {
        let log = SessionEntryLog::from_entries(
            header(),
            vec![
                message_entry("u1", Some("s1"), "user", "真实任务"),
                SessionEntry::BranchSummary(BranchSummaryEntry {
                    base: EntryBase {
                        id: "b1".into(),
                        parent_id: Some("u1".into()),
                        timestamp: String::new(),
                    },
                    from_id: "u1".into(),
                    summary: "另一分支的结论".into(),
                }),
                SessionEntry::CustomMessage(CustomMessageEntry {
                    base: EntryBase {
                        id: "cm1".into(),
                        parent_id: Some("b1".into()),
                        timestamp: String::new(),
                    },
                    custom_type: "ext".into(),
                    content: json!("扩展注入的上下文"),
                    display: true,
                }),
                message_entry("u2", Some("cm1"), "user", "继续真实任务"),
            ],
        );

        let data = log.to_session_data(None).unwrap();
        let branch = data
            .messages
            .iter()
            .find(|m| m.content.as_text().starts_with("[分支摘要]"))
            .expect("导入投影应含分支摘要消息");
        assert!(
            branch.is_user_injected(),
            "导入投影的分支摘要必须带 agent-injected 标记"
        );
        let custom = data
            .messages
            .iter()
            .find(|m| m.content.as_text() == "扩展注入的上下文")
            .expect("导入投影应含扩展注入消息");
        assert!(
            custom.is_user_injected(),
            "导入投影的扩展注入消息必须带 agent-injected 标记"
        );
        let real = data
            .messages
            .iter()
            .find(|m| m.content.as_text() == "真实任务")
            .expect("真实用户消息应保留");
        assert!(!real.is_user_injected(), "真实用户消息不得被误标为引擎注入");
    }

    #[test]
    fn context_edit_is_append_only() {
        let log = SessionEntryLog::from_entries(
            header(),
            vec![
                message_entry("u1", Some("s1"), "user", "huge tool output"),
                message_entry("a1", Some("u1"), "assistant", "ok"),
                SessionEntry::ContextEdit(ContextEditEntry {
                    base: EntryBase {
                        id: "e1".into(),
                        parent_id: Some("a1".into()),
                        timestamp: String::new(),
                    },
                    target_id: "u1".into(),
                    replacement: None,
                }),
                SessionEntry::ContextEdit(ContextEditEntry {
                    base: EntryBase {
                        id: "e2".into(),
                        parent_id: Some("e1".into()),
                        timestamp: String::new(),
                    },
                    target_id: "a1".into(),
                    replacement: Some(json!({ "content": "修正后的回答" })),
                }),
            ],
        );

        let messages = log.projected_messages();
        assert_eq!(messages.len(), 1, "目标 u1 被移除");
        assert_eq!(messages[0].content.as_text(), "修正后的回答");
        // 原始条目仍在日志里（可审计、可回滚）
        assert!(log.entry("u1").is_some());
    }

    /// 稳定 id 的真实消费点：导出/导入后消息带 id，`context_edit` 能按 id
    /// 精确指向一条消息（这正是 Pi 条目树能原位分支的前提）。
    #[test]
    fn stable_id_survives_export_import_and_is_targetable_by_context_edit() {
        let mut first = message_entry("stable-1", Some("s1"), "user", "A");
        if let SessionEntry::Message(m) = &mut first {
            m.message = json!({ "role": "user", "content": "A", "id": "stable-1" });
        }
        let mut second = message_entry("stable-2", Some("stable-1"), "assistant", "B");
        if let SessionEntry::Message(m) = &mut second {
            m.message = json!({ "role": "assistant", "content": "B", "id": "stable-2" });
        }
        let log = SessionEntryLog::from_entries(header(), vec![first, second]);
        let jsonl = log.to_jsonl().unwrap();
        assert!(jsonl.contains("stable-1"), "导出 JSONL 必须携带稳定 id");

        let (parsed, _) = SessionEntryLog::parse(&jsonl).unwrap();
        let projected = parsed.projected_messages();
        assert_eq!(projected.len(), 2);
        assert_eq!(projected[0].id.as_deref(), Some("stable-1"));
        assert_eq!(projected[1].id.as_deref(), Some("stable-2"));

        let mut entries = parsed.entries.clone();
        entries.push(SessionEntry::ContextEdit(ContextEditEntry {
            base: EntryBase {
                id: "e1".into(),
                parent_id: Some("stable-2".into()),
                timestamp: String::new(),
            },
            target_id: "stable-1".into(),
            replacement: None,
        }));
        let edited = SessionEntryLog::from_entries(header(), entries);
        let after = edited.projected_messages();
        assert_eq!(after.len(), 1, "按稳定 id 的删除必须生效");
        assert_eq!(after[0].id.as_deref(), Some("stable-2"));
        assert_eq!(after[0].content.as_text(), "B");
    }

    /// 回归：meta 导入路径（to_session_data 的 has_meta 分支）用 raw_active_messages
    /// 取原始历史。message 对象没有 id 时（Pi 形状 / 老 JSONL），必须用条目 id
    /// 回填，否则导出→导入→导出不再幂等，context_edit 的稳定 id 锚点也随之丢失。
    #[test]
    fn meta_import_backfills_message_id_from_entry_id() {
        // 两条 message 条目：message 对象均无 id，但条目 id 为 stable-1/stable-2。
        let first = message_entry("stable-1", None, "user", "A");
        let second = message_entry("stable-2", Some("stable-1"), "assistant", "B");
        let log = SessionEntryLog::from_entries(header(), vec![first, second]);
        let jsonl = log.to_jsonl().unwrap();
        let (parsed, _meta) = SessionEntryLog::parse(&jsonl).unwrap();

        // 无 meta 时走 project_messages，已有回填（基线）。
        let projected = parsed.projected_messages();
        assert_eq!(projected[0].id.as_deref(), Some("stable-1"));

        // 有 meta 时走 raw_active_messages —— 旧实现在此丢掉条目 id。
        // meta 参数是已解包的 meta.data（见 parse()），不是带 data 键的外壳。
        let mut meta_data = serde_json::to_value(parsed.to_session_data(None).unwrap()).unwrap();
        if let Some(obj) = meta_data.as_object_mut() {
            obj.remove("messages");
        }
        let data = parsed.to_session_data(Some(meta_data)).unwrap();

        assert_eq!(data.messages.len(), 2);
        assert_eq!(
            data.messages[0].id.as_deref(),
            Some("stable-1"),
            "meta 导入必须用条目 id 回填无 id 的 message"
        );
        assert_eq!(data.messages[1].id.as_deref(), Some("stable-2"));
    }

    #[test]
    fn parses_pi_v3_session() {
        let text = r#"{"type":"session","version":3,"id":"pi-1","timestamp":"2026-01-01T00:00:00Z","cwd":"/work"}
{"type":"message","id":"p1","parentId":null,"timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":[{"type":"text","text":"列一下文件"}]}}
{"type":"message","id":"p2","parentId":"p1","timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"好的"},{"type":"toolCall","id":"call-1","name":"bash","arguments":{"command":"ls"}}]}}
{"type":"message","id":"p3","parentId":"p2","timestamp":"2026-01-01T00:00:03Z","message":{"role":"toolResult","toolCallId":"call-1","content":[{"type":"text","text":"a.txt"}],"isError":false}}
{"type":"label","id":"l1","parentId":"p3","timestamp":"2026-01-01T00:00:04Z","targetId":"p2","label":"关键步骤"}
"#;
        let (log, _meta) = SessionEntryLog::parse(text).unwrap();
        let data = log.to_session_data(None).unwrap();

        assert_eq!(data.id, "pi-1");
        assert_eq!(data.config.working_dir.as_deref(), Some("/work"));
        assert_eq!(data.messages.len(), 3);
        assert_eq!(data.messages[1].role, "assistant");
        let calls = data.messages[1]
            .tool_calls
            .as_ref()
            .expect("工具调用应被保留");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call-1");
        assert_eq!(calls[0].function.name, "bash");
        assert_eq!(data.messages[2].role, "tool");
        assert_eq!(data.messages[2].tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(log.labels().get("p2").map(String::as_str), Some("关键步骤"));
    }

    #[test]
    fn export_import_roundtrip_preserves_messages_and_compaction() {
        let now = Utc::now();
        let mut data = SessionData {
            id: "roundtrip".into(),
            title: Some("往返".into()),
            created_at: now,
            updated_at: now,
            status: SessionStatus::Completed,
            config: SessionConfig::default(),
            messages: vec![
                ChatMessage::user("one"),
                ChatMessage::assistant("two"),
                ChatMessage::user("three"),
            ],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            project_root: None,
            agent_loop_state: None,
            goal_state: None,
            model: Some("test-model".into()),
            interrupt_reason: None,
            context_snapshot: Some(ContextSnapshot {
                compacted_summary: Some("摘要".into()),
                compaction_count: 1,
                compactions: vec![CompactionRecord {
                    summary: "摘要".into(),
                    first_kept_index: 2,
                    messages_before: 3,
                    messages_after: 2,
                    tokens_before: Some(100),
                    mode: "llm".into(),
                    timestamp_ms: 1_700_000_000_000,
                }],
                ..Default::default()
            }),
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            task_events: Vec::new(),
            entry_tree: None,
            message_feedback: Vec::new(),
        };
        data.config.working_dir = Some("/work".into());
        // 固定稳定 id：导出后条目 id 应直接等于消息 id（m0/m1/m2）。
        for (i, msg) in data.messages.iter_mut().enumerate() {
            msg.id = Some(format!("m{i}"));
        }

        let log = SessionEntryLog::from_session_data(&data);
        let jsonl = log.to_jsonl().unwrap();

        // 压缩条目插入在保留段起点（非 system 消息序号 2 之前，即 m2 之前）
        let has_compaction = log
            .entries
            .iter()
            .any(|e| matches!(e, SessionEntry::Compaction(_)));
        assert!(has_compaction);
        let compaction = log
            .entries
            .iter()
            .find_map(|e| match e {
                SessionEntry::Compaction(c) => Some(c),
                _ => None,
            })
            .unwrap();
        assert_eq!(compaction.first_kept_entry_id, "m2");
        let msg_entry_ids: Vec<&str> = log
            .entries
            .iter()
            .filter_map(|e| match e {
                SessionEntry::Message(m) => Some(m.base.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            msg_entry_ids,
            vec!["m0", "m1", "m2"],
            "导出条目 id 必须等于消息稳定 id，不能再用位置式另起一套"
        );

        // meta 缺失时按投影导入：摘要进 ContextSnapshot，消息仅保留段 m2
        let (parsed, _) = SessionEntryLog::parse(&jsonl).unwrap();
        let imported = parsed.to_session_data(None).unwrap();
        assert_eq!(imported.messages.len(), 1, "只保留未被压缩的 m2");
        assert_eq!(
            imported.messages[0].id.as_deref(),
            Some("m2"),
            "导入后消息仍带稳定 id"
        );
        assert_eq!(imported.id, "roundtrip");
        let snapshot = imported.context_snapshot.expect("压缩应映射为快照");
        assert_eq!(snapshot.compacted_summary.as_deref(), Some("摘要"));
        assert_eq!(snapshot.compactions[0].first_kept_index, 2);
        assert_eq!(snapshot.compactions[0].messages_before, 3);
    }

    #[test]
    fn rejects_future_version() {
        let err =
            SessionEntryLog::parse(r#"{"typ":"session","version":99,"id":"x","timestamp":"t"}"#)
                .unwrap_err();
        assert!(err.to_string().contains("版本"));
    }

    #[test]
    fn unknown_entry_type_is_skipped() {
        let text = r#"{"type":"session","version":3,"id":"x","timestamp":"t"}
{"type":"message","id":"a","parentId":null,"message":{"role":"user","content":"hi"}}
{"type":"future_thing","id":"z","parentId":"a","payload":1}
"#;
        let (log, _) = SessionEntryLog::parse(text).unwrap();
        assert_eq!(log.active_path().len(), 1);
        assert_eq!(log.projected_messages().len(), 1);
    }
}
