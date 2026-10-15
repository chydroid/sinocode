// =============================================================================
// SinoCode Core - 会话持久化存储
// =============================================================================
// 负责会话的持久化存储和恢复，包括：
// 1. 会话数据的序列化与反序列化
// 2. 会话文件的读写（每个会话一个 JSON 文件）
// 3. 会话元数据的列表查询（不加载完整对话历史）
// 4. 会话的导出（Markdown / JSON）
// =============================================================================

use crate::agent::AgentLoopState;
use crate::agent::AgentStreamEvent;
use crate::context::ContextSnapshot;
use crate::error::{CoreError, CoreResult};
use crate::message_rewind::MessageRewindSnapshot;
use crate::session::{Session, SessionConfig, SessionSnapshot, SessionStatus};
use crate::session_store_sqlite::SqliteIndex;
use chrono::{DateTime, Local, Utc};
use sinocode_models::types::ChatMessage;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// 原子写入临时文件的进程内自增计数器。
/// 配合进程 id 生成唯一的临时文件名，防止多进程并发保存同一会话时踩踏同一个 tmp。
static TMP_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

// =============================================================================
// 会话 ID 生成
// =============================================================================

/// 会话 ID 内的进程内单调递增序号：保证同一毫秒内多次生成也唯一，
/// 避免并发创建会话时（同一毫秒）ID 冲突覆盖彼此的文件。
static SESSION_ID_SEQ: AtomicU64 = AtomicU64::new(0);

/// 生成人类可读的会话 ID：`{项目文件夹名}_{YYYYMMDDHHMMSS}{毫秒}{序号}`
///
/// - 项目文件夹名来自 `root_path` 的最后一段（根目录退化为 `"session"`）
/// - 时间为本地时间，精确到毫秒
/// - 追加进程内单调递增序号，保证同一毫秒内并发生成也唯一
/// - 项目名中的 Windows 非法文件名字符会被替换为 `_`，空字符串退化为 `"session"`
pub fn generate_session_id(root_path: Option<&Path>) -> String {
    let folder = root_path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|s| {
            s.chars()
                .map(|c| match c {
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                    _ => c,
                })
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "session".to_string());

    let now = Local::now().format("%Y%m%d%H%M%S%3f");
    let seq = SESSION_ID_SEQ.fetch_add(1, Ordering::Relaxed) % 10000;
    format!("{}_{}{:04}", folder, now, seq)
}

// =============================================================================
// 会话元数据
// =============================================================================

/// v1.0.438：规范化项目根目录，供会话按项目隔离比对。
///
/// 为什么要专门规范化：项目路径在会话写入与查询两侧可能写法不同
/// （`E:\proj` vs `e:/proj/` vs 相对路径），若直接字符串比较，同一项目的
/// 会话会「查不到自己」。这里统一为「绝对路径 + 正斜杠 + 无尾分隔符 +
/// Windows 下转小写」，使比较稳定。
///
/// 磁盘上较 Windows 大小写不敏感，故小写归一可避免 `E:\Proj` 与
/// `e:\proj` 被当成两个项目。
pub fn normalize_project_root(path: &str) -> String {
    let p = path.trim();
    if p.is_empty() {
        return String::new();
    }
    let abs = if Path::new(p).is_absolute() {
        PathBuf::from(p)
    } else {
        std::env::current_dir()
            .unwrap_or_default()
            .join(p)
    };
    let mut s = abs.to_string_lossy().replace('\\', "/");
    // 去掉尾部多余分隔符（根目录 "/" 与盘符 "C:/" 除外）
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    if cfg!(windows) {
        s = s.to_lowercase();
    }
    s
}

/// 从会话 JSON 中解析项目标识，兼容 v1.0.438 之前的老会话。
///
/// # 为什么需要回填（v1.0.442）
///
/// v1.0.438 引入「按项目隔离对话历史」时，只让**新产生**的会话写 `project_root` 字段，
/// 却没有给存量会话补数据。实测用户的会话库里 139 条会话只有 4 条带该字段 ——
/// 剩下 99 条老会话全是 `None`，于是全部从任何项目的历史列表里消失：
/// 数据没丢，只是「无法确认归属 → 不展示」，用户看到的却是「之前的对话不见了」。
///
/// # 回填依据
///
/// 老会话的 `config.root_path` 里一直记着当时的**项目根绝对路径**
/// （实测分布：csip-php 25 条、novel_reader 21 条、xuebabaohe 10 条…），
/// 这正是当时 Agent 的工作根，与现在的 `project_root` 语义一致，可直接作为归属依据。
///
/// # 优先级
///
/// 1. 顶层 `project_root`（v1.0.438+ 的权威字段，非空即采用）
/// 2. `config.root_path`（老会话回填来源）
/// 3. `config.working_dir`（更老的会话可能只记了工作目录，作为兜底）
/// 4. 全都拿不到 → `None`，不归属任何项目（保持 v1.0.438 的既定语义：
///    无法确认归属就不展示，而不是猜一个项目误挂）
fn resolve_project_root(value: &serde_json::Value) -> Option<String> {
    // ① 权威字段：存在且非空串即采用
    if let Some(s) = value["project_root"].as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    // ②③ 回填来源：老会话的工作根
    for key in ["root_path", "working_dir"] {
        if let Some(s) = value["config"][key].as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// 会话元数据（用于列表显示，不包含完整对话历史）
///
/// 在列出所有会话时使用，避免加载每个会话的完整对话记录，
/// 从而提升列表查询性能。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMetadata {
    /// 会话 ID
    pub id: String,
    /// 会话标题
    pub title: Option<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最后更新时间
    pub updated_at: DateTime<Utc>,
    /// 当前状态
    pub status: SessionStatus,
    /// 消息数量
    pub message_count: usize,
    /// 使用的模型名称
    pub model: String,
    /// 父会话 ID（如果是分支会话）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// v1.0.438：会话所属项目根目录（规范化后的绝对路径）。
    ///
    /// 为什么需要：GUI 的「对话历史」下拉此前列出**全部**项目��会话 ——
    /// 在 A 项目工作却能看到 B 项目的对话，违反直觉且可能误开。
    /// 隔离判据必须是「本会话在哪个项目下产生」，而非「当前打开了什么」。
    ///
    /// 兼容：`None` 表示旧会话（无项目标识）。`list_by_project` 对 `None` 的
    /// 处理是**不返回**（见该函数注释），避免旧会话在任意项目下泄露。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
}

/// 跨会话费用与 Token 用量聚合结果
///
/// 由 `SessionStore::aggregate_costs()` 返回，用于 `/cost --all` 命令
/// 展示历史所有会话的累计费用和 Token 用量。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostAggregate {
    /// 累计费用（美元）
    pub total_cost_usd: f64,
    /// 累计输入 Token
    pub total_input_tokens: u64,
    /// 累计输出 Token
    pub total_output_tokens: u64,
    /// 聚合的会话数量
    pub session_count: u32,
}

// =============================================================================
// 可序列化的会话数据
// =============================================================================

/// 可序列化的会话数据
///
/// 包含会话的完整信息，用于持久化存储和恢复。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionData {
    /// 会话 ID
    pub id: String,
    /// 会话标题
    pub title: Option<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最后更新时间
    pub updated_at: DateTime<Utc>,
    /// 当前状态
    pub status: SessionStatus,
    /// 会话配置
    pub config: SessionConfig,
    /// 对话消息列表
    pub messages: Vec<ChatMessage>,
    /// 快照历史（用于 undo/redo）
    #[serde(default)]
    pub snapshots: Vec<SessionSnapshot>,
    /// 当前快照索引
    #[serde(default)]
    pub snapshot_index: usize,
    /// 保存的流式事件（用于完整恢复 UI 状态）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<AgentStreamEvent>>,
    /// 父会话 ID（如果是分支会话，记录源会话 ID）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// v1.0.438：会话所属项目根目录（规范化的绝对路径）。
    ///
    /// GUI「对话历史」下拉据此按项目隔离 —— 只列出**在当前项目下产生**的会话。
    /// 旧会话为 `None`，不归属任何项目（见 `SessionStore::list_by_project`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Agent Loop 运行时状态（用于会话恢复后保持连续超时计数等状态）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_loop_state: Option<AgentLoopState>,
    /// 最近一次推理使用的模型名称
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 最近一次任务被中断的原因（如"用户手工中断"），用于重开应用后恢复中断提示
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupt_reason: Option<String>,
    /// 上下文快照（保存 ContextManager 的关键状态，用于会话恢复）
    ///
    /// 当软件关闭时保存当前会话的上下文快照，当软件重新打开时读取并恢复上下文状态，
    /// 确保上下文压缩信息不会丢失，包括：压缩摘要、分层摘要树、压缩次数等。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_snapshot: Option<ContextSnapshot>,
    /// R21-FIX-004: Agent 运行时迭代计数（用于会话恢复后状态栏 Iter 显示）
    #[serde(default)]
    pub iteration_count: usize,
    /// R21-FIX-001: 工具调用决策状态持久化（call_id → "accepted"/"rejected"）
    /// 用于关闭 App 后重新打开时恢复 write_file 等工具调用的接受/拒绝状态
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tool_call_decisions: HashMap<String, String>,
    /// P1-2：最近一次消息级 rewind 的 undo 快照（回放契约）
    ///
    /// 持久化后重开应用仍可 `undo_rewind()` 恢复回滚前消息；仅保留最近一次。
    /// 旧会话文件无此字段时默认 None（向后兼容硬约束）；恢复时经
    /// `MessageRewindSnapshot::is_consistent()` 校验，异常快照被丢弃。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewind_undo_snapshot: Option<MessageRewindSnapshot>,
}

// =============================================================================
// 会话存储管理器
// =============================================================================

/// 会话存储管理器
///
/// 负责会话的持久化存储和恢复。每个会话保存为一个独立的 JSON 文件，
/// 存储目录默认为 `~/.sinocode/sessions/`。
///
/// # 存储结构
///
/// ```text
/// ~/.sinocode/sessions/
///   ├── {session_id_1}.json
///   ├── {session_id_2}.json
///   ├── ...
///   └── sessions.db          # SQLite 元数据索引（加速 list 查询）
/// ```
///
/// # 索引策略
///
/// JSON 文件是会话完整数据的"权威源"（保证可移植性与向后兼容）。
/// SQLite 索引仅缓存元数据，用于加速 `list()` 查询。
/// 若索引缺失或损坏，会自动回退到扫描 JSON 文件并重建索引。
pub struct SessionStore {
    /// 会话存储目录
    storage_dir: PathBuf,
    /// SQLite 元数据索引（可选，失败时回退到 JSON 扫描）
    sqlite_index: Option<SqliteIndex>,
    /// 按 session_id 串行化写入的锁表
    ///
    /// 外层 `std::sync::Mutex` 仅在查找/插入 HashMap 时短暂持有（不跨 .await）；
    /// 内层 `tokio::sync::Mutex` 用于跨 .await 串行化同一 session 的写操作，
    /// 防止并发保存同一 session 时出现 last-writer-wins 数据丢失。
    write_locks: StdMutex<HashMap<String, Arc<Mutex<()>>>>,
    /// v1.0.442：老会话 project_root 回填是否已在本进程执行过。
    ///
    /// 回填要全量扫描 JSON（百来个大文件，最大数 MB），属一次性动作。
    /// 用原子标记保证同一进程内只做一次，避免每次打开下拉都重扫。
    project_backfill_done: std::sync::atomic::AtomicBool,
}

impl SessionStore {
    /// 创建新的 SessionStore
    ///
    /// # 参数
    /// - `storage_dir`: 会话存储目录路径，通常为 `~/.sinocode/sessions/`
    pub fn new(storage_dir: PathBuf) -> Self {
        // 尝试初始化 SQLite 索引，失败时降级为纯 JSON 模式
        let sqlite_index = match SqliteIndex::open(&storage_dir) {
            Ok(idx) => Some(idx),
            Err(e) => {
                warn!("初始化 SQLite 会话索引失败，降级为纯 JSON 模式: {}", e);
                None
            }
        };
        Self {
            storage_dir,
            sqlite_index,
            write_locks: StdMutex::new(HashMap::new()),
            project_backfill_done: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 获取（或创建）指定 session_id 的写入锁
    ///
    /// 使用 `Arc<Mutex<()>>` 实现 per-session 串行化：
    /// - 不同 session_id 的写入可并行
    /// - 同一 session_id 的写入严格串行化，避免并发覆盖
    ///
    /// 外层 `std::sync::Mutex` 仅用于保护 HashMap 查找/插入，不跨 .await 持有。
    /// 内层 `tokio::sync::Mutex` 的 Guard 由调用方在 .await 上下文中持有。
    fn get_write_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        // R3b-4: 使用 unwrap_or_else(into_inner) 从 mutex poisoning 恢复，
        // 避免某个线程 panic 后所有后续操作级联 panic
        let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(arc) = locks.get(session_id) {
            arc.clone()
        } else {
            let arc = Arc::new(Mutex::new(()));
            locks.insert(session_id.to_string(), arc.clone());
            arc
        }
    }

    /// R3b-2: 移除指定 session_id 的写入锁条目
    ///
    /// 在会话删除时调用，防止 `write_locks` HashMap 无限增长导致内存泄漏。
    ///
    /// R9-F12: 会话已删除时强制移除锁条目（无视 strong_count），
    /// 因为已删除的会话不应再有保存任务。若有在途保存任务持有旧锁，
    /// 它会在完成时自然释放 Arc，不影响新会话（新会话使用新的 session_id）。
    fn remove_write_lock(&self, session_id: &str) {
        let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
        locks.remove(session_id);
    }

    /// 使用默认路径创建 SessionStore
    ///
    /// 默认路径为 `~/.sinocode/sessions/`。
    pub fn default_path() -> CoreResult<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| CoreError::SessionError("无法确定用户主目录".to_string()))?;
        let storage_dir = home.join(".sinocode").join("sessions");
        Ok(Self::new(storage_dir))
    }

    /// 确保存储目录存在
    async fn ensure_dir(&self) -> CoreResult<()> {
        if !self.storage_dir.exists() {
            tokio::fs::create_dir_all(&self.storage_dir).await?;
            info!("创建会话存储目录: {:?}", self.storage_dir);
        }
        Ok(())
    }

    /// 获取会话文件路径
    ///
    /// 每个会话保存为 `{storage_dir}/{session_id}.json`
    /// 校验 session_id 为合法文件名字符，防止路径遍历攻击。
    /// 支持旧 UUID 格式（历史会话）和新格式 `{项目文件夹名}_{YYYYMMDDHHMMSS}`。
    fn session_file_path(&self, id: &str) -> CoreResult<PathBuf> {
        // 不能为空
        if id.is_empty() {
            return Err(CoreError::SessionError("会话 ID 不能为空".to_string()));
        }
        // 不能是 "." 或 ".."（防止路径遍历）
        if id == "." || id == ".." {
            return Err(CoreError::SessionError(format!("无效的会话 ID: {}", id)));
        }
        // 不能包含路径分隔符或 Windows 非法文件名字符
        let invalid_chars = ['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
        if let Some(c) = id.chars().find(|c| invalid_chars.contains(c)) {
            return Err(CoreError::SessionError(format!(
                "会话 ID 包含非法字符 '{}': {}",
                c, id
            )));
        }
        // 长度上限（防止极端长文件名）
        if id.len() > 200 {
            return Err(CoreError::SessionError(format!(
                "会话 ID 过长 ({}): {}",
                id.len(),
                id
            )));
        }
        Ok(self.storage_dir.join(format!("{}.json", id)))
    }

    /// 保存会话
    ///
    /// 将会话数据和消息列表序列化为 JSON 并写入文件。
    /// 如果存储目录不存在，会自动创建。
    ///
    /// # 参数
    /// - `session`: 会话实例
    /// - `messages`: 对话消息列表
    pub async fn save(&self, session: &Session, messages: &[ChatMessage]) -> CoreResult<()> {
        info!("保存会话: {}", session.id());
        self.ensure_dir().await?;

        let mut data = session.to_data();
        // 使用传入的 messages 覆盖（可能比 session 内部的更新）
        data.messages = messages.to_vec();

        let json = serde_json::to_string(&data)
            .map_err(|e| CoreError::Internal(format!("序列化会话 {} 失败: {}", session.id(), e)))?;
        let session_id = session.id().to_string();
        let path = self.session_file_path(&session_id)?;

        // M9: 按 session_id 加锁，串行化同一会话的并发写入
        let lock = self.get_write_lock(&session_id);
        let _guard = lock.lock().await;

        self.atomic_write(&path, json.as_bytes()).await?;
        debug!("会话已保存: {:?}", path);

        // 同步更新 SQLite 索引（失败仅记录日志，不影响主流程）
        self.upsert_index_from_data(&data);

        // R6-BUG-001 修复：原实现 `Arc::strong_count(&lock) == 1` 是死代码——
        // 本地变量 `lock` 仍持有 Arc 引用，strong_count 至少为 2（HashMap + 本地），
        // 条件永远为 false，导致 write_locks HashMap 无限增长（内存泄漏）。
        //
        // 正确做法：先 drop _guard 释放 tokio Mutex，再在持有 HashMap 锁的情况下
        // 检查 strong_count。此时 strong_count = HashMap(1) + 本地lock(1) = 2
        // 表示无其他并发保存任务在等待此锁，可安全移除条目。
        // 必须在持有 HashMap 锁时检查，防止与并发的 get_write_lock 竞态。
        drop(_guard);
        {
            let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
            if Arc::strong_count(&lock) == 2 {
                locks.remove(&session_id);
            }
        }

        Ok(())
    }

    /// 直接保存会话数据
    ///
    /// 当无法通过 `Session` 对象保存时（例如从 GUI 层没有完整的 Session 实例），
    /// 可以直接传入 `SessionData` 进行保存。会话数据中的 `id` 字段用于确定文件名。
    ///
    /// # 参数
    /// - `data`: 会话数据
    pub async fn save_data(&self, data: &SessionData) -> CoreResult<()> {
        self.ensure_dir().await?;

        // 借鉴 jcode `memorable_session_id`：当 title 为 None 时自动生成可记忆名称
        // 让用户在 /resume 选择会话时看到 "clever-otter-abc123" 而非空白
        let data = if data.title.is_none() {
            let memorable = crate::memorable_name::memorable_name_from_session_id(&data.id);
            let mut data = data.clone();
            data.title = Some(memorable);
            data
        } else {
            data.clone()
        };

        let json = serde_json::to_string(&data)
            .map_err(|e| CoreError::Internal(format!("序列化会话 {} 失败: {}", data.id, e)))?;
        let session_id = data.id.clone();
        let path = self.session_file_path(&session_id)?;

        // M9: 按 session_id 加锁，串行化同一会话的并发写入
        let lock = self.get_write_lock(&session_id);
        let _guard = lock.lock().await;

        self.atomic_write(&path, json.as_bytes()).await?;
        debug!("会话数据已保存: {:?}", path);

        // 同步更新 SQLite 索引（失败仅记录日志，不影响主流程）
        self.upsert_index_from_data(&data);

        // R6-BUG-001 修复：同 save()，在持有 HashMap 锁时检查 strong_count == 2
        drop(_guard);
        {
            let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
            if Arc::strong_count(&lock) == 2 {
                locks.remove(&session_id);
            }
        }

        Ok(())
    }

    /// 压缩超大历史会话文件：剔除对 UI 重建无价值的账本事件并重写。
    ///
    /// 历史版本会无上限持久化 `StateChanged`/`Token` 等高频事件（一个长会话可累积数十万到
    /// 数百万条），导致单个会话 JSON 膨胀到数百 MB，使启动 `get_session`/`get_dashboard_stats`
    /// 全量反序列化耗时数分钟、UI 假死。该方法对超过 `threshold`（字节）的文件加载后按
    /// `AgentStreamEvent::should_persist()` 剔除 StateChanged/Token/CommandOutput/RuleTriggered/
    /// StreamKeepalive 后重写（正文由 InferenceComplete 完整承载，可读性不受影响），
    /// 将存量超大文件压缩回合理体积。返回已压缩的会话 id 列表。
    pub async fn compact_oversized(&self, threshold: u64) -> CoreResult<Vec<String>> {
        let mut ids = Vec::new();
        let mut entries = match tokio::fs::read_dir(&self.storage_dir).await {
            Ok(e) => e,
            Err(e) => {
                return Err(CoreError::Internal(format!(
                    "读取会话目录 {:?} 失败: {}",
                    self.storage_dir, e
                )))
            }
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let name = match path.file_stem().and_then(|s| s.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };
            // 所有 .json 会话文件都检查大小（支持旧 UUID 格式和新可读格式）
            if let Ok(meta) = tokio::fs::metadata(&path).await {
                if meta.len() > threshold {
                    ids.push(name);
                }
            }
        }

        let mut result = Vec::new();
        for id in ids {
            let mut data = match self.load(&id).await {
                Ok(d) => d,
                Err(e) => {
                    warn!("压缩会话 {} 加载失败: {}", id, e);
                    continue;
                }
            };
            let orig_len = data.events.as_ref().map(|e| e.len()).unwrap_or(0);
            let cleaned = data
                .events
                .take()
                .map(|evs| {
                    evs.into_iter()
                        .filter(|ev| ev.should_persist())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            // 仅当确实剔除了事件（存在应剔除的账本事件）时才重写，避免无谓写入
            if cleaned.len() < orig_len {
                let cleaned_len = cleaned.len();
                data.events = if cleaned.is_empty() {
                    None
                } else {
                    Some(cleaned)
                };
                if let Err(e) = self.save_data(&data).await {
                    warn!("压缩会话 {} 写入失败: {}", id, e);
                } else {
                    info!(
                        "已压缩超大历史会话 {}: 事件 {} -> {}",
                        id, orig_len, cleaned_len
                    );
                    result.push(id);
                }
            }
        }
        Ok(result)
    }

    /// 原子写入文件：先写入同目录临时文件，再 rename 替换目标文件
    ///
    /// 防止进程在写入过程中崩溃导致文件损坏。rename 在同一文件系统上是原子的。
    ///
    /// 借鉴 jcode `persistence::save_with_backup`：覆盖前将旧文件备份为 `.bak`，
    /// 使崩溃或新数据损坏时仍可从备份恢复。
    async fn atomic_write(&self, path: &std::path::Path, content: &[u8]) -> CoreResult<()> {
        // R13-SS-001 修复：临时文件使用唯一后缀（进程 id + 自增序号），
        // 避免两个独立进程（如 GUI 与 CLI）同时保存同一会话时抢用同一个 `{id}.tmp`：
        // 进程 A 写完 tmp 后 rename，进程 B 可能在 A rename 前覆盖/删除 tmp，
        // 造成目标文件内容错乱或缺失。唯一名使每次写入各自独立，互不干扰。
        let unique = TMP_WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp_path = path.with_extension(format!("tmp.{}.{}", std::process::id(), unique));

        // 若目标文件已存在，先备份为 .bak（best-effort，失败不影响主流程）
        // 借鉴 jcode `backup_previous_session_file`：保留上一版以便回滚
        if path.exists() {
            let bak_path = path.with_extension("bak");
            if let Err(e) = tokio::fs::copy(path, &bak_path).await {
                debug!("创建 .bak 备份失败（不影响保存）: {}", e);
            }
        }

        // PERSIST-BUG-003 修复：用 File + sync_all 替代 tokio::fs::write，
        // 确保数据落盘后再 rename，与 checkpoint.rs::atomic_write_json 保持一致。
        // 否则 OS 崩溃/断电时 rename 可能先于数据落盘，导致目标文件存在但内容为空。
        {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::File::create(&tmp_path).await.map_err(|e| {
                CoreError::Internal(format!("创建临时文件 {:?} 失败: {}", tmp_path, e))
            })?;
            file.write_all(content).await.map_err(|e| {
                CoreError::Internal(format!("写入临时文件 {:?} 失败: {}", tmp_path, e))
            })?;
            file.sync_all().await.map_err(|e| {
                CoreError::Internal(format!("sync 临时文件 {:?} 失败: {}", tmp_path, e))
            })?; // 关键：fsync 确保数据落盘
        }

        // rename 失败时清理临时文件，避免残留
        if let Err(e) = tokio::fs::rename(&tmp_path, path).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(CoreError::Internal(format!(
                "原子写入 {:?} → {:?} 失败: {}",
                tmp_path, path, e
            )));
        }
        Ok(())
    }

    /// 清理过期的 .bak 备份文件
    ///
    /// 借鉴 jcode `prune_old_backups`：扫描会话目录，删除超过 `max_age_days` 天的 .bak 文件，
    /// 防止备份文件无限增长占用磁盘。
    ///
    /// 此方法为 best-effort：任何单个文件删除失败仅记录日志，不中断整体清理。
    /// 应在 SessionStore 初始化时以后台任务方式调用（非阻塞主流程）。
    ///
    /// # 参数
    /// - `max_age_days`: 备份最大保留天数，默认 30 天
    pub async fn prune_old_backups(&self, max_age_days: u64) -> CoreResult<usize> {
        if !self.storage_dir.exists() {
            return Ok(0);
        }

        let mut read_dir = tokio::fs::read_dir(&self.storage_dir).await?;
        let now = std::time::SystemTime::now();
        let max_age = std::time::Duration::from_secs(max_age_days * 24 * 60 * 60);
        let mut pruned = 0usize;

        while let Some(entry) = read_dir.next_entry().await? {
            let path = entry.path();

            // 仅处理 .bak 文件
            if path.extension().and_then(|s| s.to_str()) != Some("bak") {
                continue;
            }

            // 读取文件修改时间，判断是否过期
            let metadata = match tokio::fs::metadata(&path).await {
                Ok(m) => m,
                Err(_) => continue, // 无法读取元数据，跳过
            };

            let modified = match metadata.modified() {
                Ok(t) => t,
                Err(_) => continue,
            };

            let age = match now.duration_since(modified) {
                Ok(d) => d,
                Err(_) => continue, // 修改时间在未来（时钟漂移），跳过
            };

            if age > max_age {
                match tokio::fs::remove_file(&path).await {
                    Ok(()) => {
                        pruned += 1;
                        debug!("清理过期 .bak 备份: {:?}", path);
                    }
                    Err(e) => {
                        warn!("清理 .bak 备份失败: {:?} - {}", path, e);
                    }
                }
            }
        }

        if pruned > 0 {
            info!(
                "已清理 {} 个过期 .bak 备份文件（>{} 天）",
                pruned, max_age_days
            );
        }

        Ok(pruned)
    }

    /// 后台启动 .bak 备份清理（非阻塞）
    ///
    /// 在 SessionStore 初始化时调用，spawn 一个后台任务执行清理。
    /// 使用 `tokio::spawn` 确保不阻塞主流程，失败仅记录日志。
    pub fn spawn_backup_prune_task(self: &Arc<Self>, max_age_days: u64) {
        let store = self.clone();
        tokio::spawn(async move {
            // 延迟 5 秒启动，避免与启动期其他初始化竞争 IO
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;

            tracing::info!("开始后台清理过期 .bak 备份（保留 {} 天）", max_age_days);
            if let Err(e) = store.prune_old_backups(max_age_days).await {
                tracing::warn!("后台清理 .bak 备份失败: {}", e);
            }
        });
    }

    /// 从 SessionData 提取元数据并写入 SQLite 索引
    ///
    /// 索引写入失败时仅记录警告日志，不影响会话保存主流程。
    /// 这样即使 SQLite 损坏，会话数据仍可通过 JSON 文件恢复。
    fn upsert_index_from_data(&self, data: &SessionData) {
        if let Some(ref idx) = self.sqlite_index {
            let metadata = SessionMetadata {
                id: data.id.clone(),
                title: data.title.clone(),
                created_at: data.created_at,
                updated_at: data.updated_at,
                status: data.status.clone(),
                model: data.model.clone().unwrap_or_else(|| "unknown".to_string()),
                message_count: data.messages.len(),
                parent_session_id: data.parent_session_id.clone(),
                // v1.0.438：项目隔离判据（从会话数据透传）
                project_root: data.project_root.clone(),
            };
            if let Err(e) = idx.upsert(&metadata) {
                warn!("更新 SQLite 会话索引失败（不影响保存）: {}", e);
            }
        }
    }

    /// 加载会话数据
    ///
    /// 从文件中读取并反序列化会话数据。
    ///
    /// # 参数
    /// - `id`: 会话 ID 字符串
    pub async fn load(&self, id: &str) -> CoreResult<SessionData> {
        info!("加载会话: {}", id);
        let path = self.session_file_path(id)?;

        if !path.exists() {
            return Err(CoreError::SessionError(format!("会话文件不存在: {}", id)));
        }

        let content = tokio::fs::read_to_string(&path).await.map_err(|e| {
            CoreError::Internal(format!("读取会话文件 {:?} (id={}) 失败: {}", path, id, e))
        })?;

        // 尝试解析主文件
        match serde_json::from_str::<SessionData>(&content) {
            Ok(data) => {
                debug!("会话已加载: {:?}", path);
                Ok(data)
            }
            Err(parse_err) => {
                // 主文件解析失败，尝试从 .bak 备份恢复
                // 借鉴 jcode `restore_from_backup`：损坏时自动回退到上一版本
                warn!(
                    "会话文件解析失败，尝试从 .bak 恢复: {:?} (错误: {})",
                    path, parse_err
                );
                let bak_path = path.with_extension("bak");
                if bak_path.exists() {
                    match tokio::fs::read_to_string(&bak_path).await {
                        Ok(bak_content) => {
                            match serde_json::from_str::<SessionData>(&bak_content) {
                                Ok(bak_data) => {
                                    warn!("从 .bak 备份恢复会话成功: {:?}", bak_path);
                                    // best-effort：用备份覆盖损坏的主文件
                                    // R11-DEEP-006: 不再静默丢弃 copy 错误。覆盖失败时
                                    // 主文件仍为损坏状态，下次加载还会触发 .bak 恢复流程，
                                    // 记录 warn 日志便于运维发现并手动介入。
                                    if let Err(copy_err) = tokio::fs::copy(&bak_path, &path).await {
                                        warn!(
                                            "从 .bak 恢复会话时覆盖主文件失败 {:?}: {}（主文件仍损坏，已返回备份数据）",
                                            path, copy_err
                                        );
                                    }
                                    return Ok(bak_data);
                                }
                                Err(bak_parse_err) => {
                                    warn!(
                                        ".bak 备份也解析失败: {:?} (错误: {})",
                                        bak_path, bak_parse_err
                                    );
                                }
                            }
                        }
                        Err(read_err) => {
                            warn!("读取 .bak 备份失败: {:?} (错误: {})", bak_path, read_err);
                        }
                    }
                } else {
                    warn!("无 .bak 备份可用: {:?}", bak_path);
                }
                // 主文件和备份都失败，返回原始解析错误
                Err(CoreError::SessionError(format!(
                    "会话文件解析失败且无可用备份: {} (错误: {})",
                    id, parse_err
                )))
            }
        }
    }

    /// v1.0.438：按项目根目录列出会话（GUI 对话历史下拉专用）。
    ///
    /// 隔离语义严格对应用户诉求：
    /// - 打开 A 项目 → 只返回**在 A 项目下产生**的会话；
    /// - 新窗口 / 未打开项目 / 该项目下从未产生过对话 → 返回空列表；
    /// - 旧会话（无项目标识）不返回 —— 无法确认归属，在任意项目下展示都是噪声。
    ///
    /// `project_root` 为空（未打开项目）时直接返回空，不查库。
    pub async fn list_by_project(
        &self,
        project_root: &str,
    ) -> CoreResult<Vec<SessionMetadata>> {
        let normalized = normalize_project_root(project_root);
        if normalized.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_dir().await?;

        if let Some(ref idx) = self.sqlite_index {
            match idx.list_by_project(&normalized) {
                Ok(list) => {
                    // v1.0.442：**惰性回填**。存量库里大量老会话在 SQLite 中
                    // project_root 为 NULL（v1.0.438 只给新会话写该字段，事后未补），
                    // 于是索引查询永远漏掉它们 —— 用户表现为「本项目之前的对话历史
                    // 全都不见了」，而 JSON 文件里数据完好。
                    //
                    // 这里不加区分地直接返回，会让回填永远等不到触发条件
                    //（list() 只在索引为空时才 rebuild，而索引并不为空）。
                    // 故：仅当**全库仍有未归属会话**时才做一次性回填扫描，
                    // 完成后置标记，同一进程内不再重复。
                    if !list.is_empty() || !self.project_backfill_done.load(Ordering::Relaxed) {
                        self.backfill_project_roots_from_json().await;
                    }
                    self.project_backfill_done.store(true, Ordering::Relaxed);
                    if !list.is_empty() {
                        debug!(
                            "项目 {} 下有 {} 条会话（SQLite 索引）",
                            normalized,
                            list.len()
                        );
                        return Ok(list);
                    }
                    // 索引里该项目为空，但全库存在未归属会话 —— 回填后重查一次，
                    // 命中即为回填救回来的老会话。
                    match idx.list_by_project(&normalized) {
                        Ok(list) if !list.is_empty() => {
                            debug!(
                                "项目 {} 下有 {} 条会话（v1.0.442 回填老会话索引后）",
                                normalized,
                                list.len()
                            );
                            return Ok(list);
                        }
                        _ => return Ok(Vec::new()),
                    }
                }
                Err(e) => {
                    warn!("按项目查询 SQLite 索引失败，回退到 JSON 扫描: {}", e);
                }
            }
        }

        // 回退：扫描 JSON 文件并按 project_root 过滤。
        // 性能不如索引，但保证索引缺失/损坏时功能仍可用。
        let all = self.list_from_json().await?;
        Ok(all
            .into_iter()
            .filter(|m| {
                m.project_root
                    .as_deref()
                    .map(|p| normalize_project_root(p) == normalized)
                    .unwrap_or(false)
            })
            .collect())
    }

    /// v1.0.442：把「可从 config.root_path 推断出项目」的存量会话补进索引。
    ///
    /// # 背景
    ///
    /// v1.0.438 给会话加了 `project_root` 实现按项目隔离，但只对**新产生**的会话
    /// 写该字段。存量会话在 SQLite 索引里 `project_root IS NULL`，
    /// 于是 `list_by_project` 永远查不到它们 —— 用户看到的是「本项目之前的对话
    /// 历史全没了」，而 JSON 文件完好无损。
    ///
    /// # 做法
    ///
    /// 扫描 JSON（`extract_metadata` 内已用 `resolve_project_root` 做回填推导），
    /// 只 upsert **原本未归属、现在能推断出**的记录。有明确 `project_root` 的
    /// 不动 —— 避免用推导值覆盖权威值。仅更新索引，**不改写用户的 JSON 文件**
    /// （回填是读取期的兼容补偿，不应污染用户数据）。
    ///
    /// # 失败处理
    ///
    /// 纯补偿逻辑，任何失败只记日志，绝不影响会话列表主流程。
    async fn backfill_project_roots_from_json(&self) {
        let Some(ref idx) = self.sqlite_index else {
            return;
        };
        // 判据：索引里有未归属记录 **或** 索引整体为空，都需要扫描 JSON。
        // 后者同样重要 —— 空库时未归属计数也是 0，若只判前者，
        // 索引将永远得不到建立（实测踩过：测试用空目录时回填被误跳过）。
        match idx.assignment_stats() {
            Ok((0, _)) => debug!("会话索引为空，执行一次全量扫描以建立索引与项目归属"),
            Ok((_, 0)) => return, // 全部已归属，无需任何工作（绝大多数正常情况）
            Ok((total, n)) => debug!(
                "索引 {} 条中有 {} 条未归属，尝试从 config.root_path 回填",
                total, n
            ),
            Err(e) => {
                warn!("统计会话归属情况失败，跳过 project_root 回填: {}", e);
                return;
            }
        }

        let mut all = match self.list_from_json().await {
            Ok(v) => v,
            Err(e) => {
                warn!("回填 project_root 时扫描 JSON 失败: {}", e);
                return;
            }
        };
        if all.is_empty() {
            return;
        }

        // 【关键】写入索引前必须归一化，否则回填形同虚设。
        //
        // 查询侧 `list_by_project` 用的是 `normalize_project_root(...)`
        // （转正斜杠 + Windows 转小写），而回填来源 `config.root_path` 是
        // **原始写法** `E:\develop\beta`。实测这正是第一次回填实现失败的原因：
        // 索引里写进 `E:\develop\beta`，查询按 `e:/develop/beta` 找，永远对不上。
        // （权威字段本身已是归一化形式，再归一化是幂等的，故可统一处理。）
        for meta in all.iter_mut() {
            if let Some(pr) = meta.project_root.as_deref() {
                meta.project_root = Some(normalize_project_root(pr));
            }
        }

        // 全量重建而非逐条 UPDATE：JSON 文件里的 project_root（含 resolve_project_root
        // 的回填推导）才是权威来源，重建天然保证「有权威值的用权威值、
        // 只有 root_path 的用推导值」，比在 SQL 里写一堆条件分支更难写错。
        // 代价是重建 139 条索引，实测毫秒级，且同进程内只做一次。
        let backfilled = all.iter().filter(|m| m.project_root.is_some()).count();
        self.rebuild_index(&all);
        if backfilled > 0 {
            info!(
                "v1.0.442：已重建会话索引，{} 条会话具备项目归属（含从 config.root_path 回填的老会话）",
                backfilled
            );
        }
    }

    /// 列出所有会话元数据
    ///
    /// v1.0.438：**跨项目**。GUI 的对话历史列表不应使用本方法 ——
    /// 那会把其它项目的会话也列出来。用 [`list_by_project`](Self::list_by_project)。
    pub async fn list(&self) -> CoreResult<Vec<SessionMetadata>> {
        self.ensure_dir().await?;

        // 优先尝试 SQLite 索引
        if let Some(ref idx) = self.sqlite_index {
            match idx.list_all() {
                Ok(list) if !list.is_empty() => {
                    debug!("从 SQLite 索引加载 {} 条会话元数据", list.len());
                    return Ok(list);
                }
                Ok(_) => {
                    // 索引为空，可能首次启动或索引丢失，触发重建
                    debug!("SQLite 索引为空，尝试从 JSON 文件重建");
                }
                Err(e) => {
                    warn!("查询 SQLite 索引失败，回退到 JSON 扫描: {}", e);
                }
            }
        }

        // 回退路径：扫描 JSON 文件
        let metadata_list = self.list_from_json().await?;

        // 异步重建索引（不阻塞返回）
        if !metadata_list.is_empty() {
            self.rebuild_index(&metadata_list);
        }

        Ok(metadata_list)
    }

    /// 按关键词搜索会话（匹配标题、ID、模型名）
    ///
    /// 大小写不敏感，返回匹配的会话元数据列表（按更新时间降序）。
    pub async fn search(&self, query: &str) -> CoreResult<Vec<SessionMetadata>> {
        let all = self.list().await?;
        let query_lower = query.to_lowercase();
        Ok(all
            .into_iter()
            .filter(|m| {
                m.title
                    .as_deref()
                    .map(|t| t.to_lowercase().contains(&query_lower))
                    .unwrap_or(false)
                    || m.id.to_lowercase().contains(&query_lower)
                    || m.model.to_lowercase().contains(&query_lower)
            })
            .collect())
    }

    /// 扫描 JSON 文件列出会话元数据（内部方法，作为 SQLite 索引的回退）
    async fn list_from_json(&self) -> CoreResult<Vec<SessionMetadata>> {
        let mut metadata_list = Vec::new();

        let mut entries = tokio::fs::read_dir(&self.storage_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();

            // 只处理 .json 文件（跳过 sessions.db 等）
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }

            // 读取文件内容并提取元数据
            match tokio::fs::read_to_string(&path).await {
                Ok(content) => {
                    // 尝试只解析元数据部分，避免反序列化完整的 messages
                    match Self::extract_metadata(&content) {
                        Ok(metadata) => metadata_list.push(metadata),
                        Err(e) => {
                            warn!("解析会话元数据失败 {:?}: {}", path, e);
                        }
                    }
                }
                Err(e) => {
                    warn!("读取会话文件失败 {:?}: {}", path, e);
                }
            }
        }

        // 按更新时间降序排列（最近更新的排在前面）
        metadata_list.sort_by_key(|b| std::cmp::Reverse(b.updated_at));

        Ok(metadata_list)
    }

    /// 跨会话聚合费用与 Token 用量
    ///
    /// 扫描所有会话文件，从 `agent_loop_state` 中提取累计费用和 Token 用量，
    /// 返回汇总结果。用于 `/cost --all` 命令展示历史总用量。
    ///
    /// 仅读取必要字段，避免反序列化完整 messages 列表。
    pub async fn aggregate_costs(&self) -> CoreResult<CostAggregate> {
        self.ensure_dir().await?;

        let mut total_cost_usd = 0.0;
        let mut total_input_tokens = 0u64;
        let mut total_output_tokens = 0u64;
        let mut session_count = 0u32;

        let mut entries = tokio::fs::read_dir(&self.storage_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }

            match tokio::fs::read_to_string(&path).await {
                Ok(content) => {
                    // 使用 serde_json::Value 部分解析，避免反序列化完整 SessionData
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
                        if let Some(state) = value.get("agent_loop_state") {
                            // R13-F19: 兼容字符串形式的数值（历史会话格式变更）
                            let cost = state
                                .get("total_cost_usd")
                                .and_then(|v| v.as_f64())
                                .or_else(|| {
                                    state
                                        .get("total_cost_usd")
                                        .and_then(|v| v.as_str())
                                        .and_then(|s| s.parse::<f64>().ok())
                                })
                                .unwrap_or(0.0);
                            let input = state
                                .get("total_input_tokens")
                                .and_then(|v| v.as_u64())
                                .or_else(|| {
                                    state
                                        .get("total_input_tokens")
                                        .and_then(|v| v.as_str())
                                        .and_then(|s| s.parse::<u64>().ok())
                                })
                                .unwrap_or(0);
                            let output = state
                                .get("total_output_tokens")
                                .and_then(|v| v.as_u64())
                                .or_else(|| {
                                    state
                                        .get("total_output_tokens")
                                        .and_then(|v| v.as_str())
                                        .and_then(|s| s.parse::<u64>().ok())
                                })
                                .unwrap_or(0);

                            total_cost_usd += cost;
                            total_input_tokens += input;
                            total_output_tokens += output;
                            session_count += 1;
                        }
                    }
                }
                Err(e) => {
                    warn!("读取会话文件失败（聚合费用时跳过） {:?}: {}", path, e);
                }
            }
        }

        Ok(CostAggregate {
            total_cost_usd,
            total_input_tokens,
            total_output_tokens,
            session_count,
        })
    }

    /// 从给定的元数据列表重建 SQLite 索引
    ///
    /// 先清空再批量写入，保证索引与 JSON 文件一致。
    fn rebuild_index(&self, metadata_list: &[SessionMetadata]) {
        if let Some(ref idx) = self.sqlite_index {
            if let Err(e) = idx.clear() {
                warn!("清空 SQLite 索引失败（重建中止）: {}", e);
                return;
            }
            let total = metadata_list.len();
            for meta in metadata_list {
                if let Err(e) = idx.upsert(meta) {
                    warn!("重建索引时写入元数据失败 {}: {}", meta.id, e);
                }
            }
            info!("SQLite 会话索引重建完成: {} 条记录", total);
        }
    }

    /// 从 JSON 内容中提取元数据（不反序列化完整 messages）
    ///
    /// 通过先解析为 serde_json::Value，再提取元数据字段，
    /// 避免反序列化大量对话消息。
    fn extract_metadata(content: &str) -> CoreResult<SessionMetadata> {
        let value: serde_json::Value = serde_json::from_str(content)?;

        let id = value["id"]
            .as_str()
            .ok_or_else(|| CoreError::SessionError("会话数据缺少 id 字段".to_string()))?
            .to_string();

        let title = value["title"].as_str().map(|s| s.to_string());

        let created_at: DateTime<Utc> = serde_json::from_value(value["created_at"].clone())
            .map_err(|e| CoreError::SessionError(format!("解析 created_at 失败: {}", e)))?;

        let updated_at: DateTime<Utc> = serde_json::from_value(value["updated_at"].clone())
            .map_err(|e| CoreError::SessionError(format!("解析 updated_at 失败: {}", e)))?;

        let status: SessionStatus = serde_json::from_value(value["status"].clone())
            .map_err(|e| CoreError::SessionError(format!("解析 status 失败: {}", e)))?;

        let message_count = value["messages"]
            .as_array()
            .map(|arr| arr.len())
            .unwrap_or(0);

        // 优先从 model 字段提取，回退到 config.agent_config.model
        let model = value["model"]
            .as_str()
            .or_else(|| value["config"]["agent_config"]["model"].as_str())
            .unwrap_or("unknown")
            .to_string();

        Ok(SessionMetadata {
            id,
            title,
            created_at,
            updated_at,
            status,
            message_count,
            model,
            parent_session_id: value["parent_session_id"].as_str().map(|s| s.to_string()),
            // v1.0.438：从 JSON 回读项目标识（旧会话无此字段 → None）
            project_root: resolve_project_root(&value),
        })
    }

    /// 删除会话
    ///
    /// 删除指定 ID 的会话文件，并同步移除 SQLite 索引记录。
    ///
    /// # 参数
    /// - `id`: 会话 ID 字符串
    pub async fn delete(&self, id: &str) -> CoreResult<()> {
        let session_id = id.to_string();
        let path = self.session_file_path(id)?;

        // R13-SS-001 修复：delete 与 save 共用同一把 per-session 写锁，串行化两者。
        // 原实现 delete 既不持锁、又在删除后强制 remove_write_lock(id)；若此刻有在途
        // save 已取得旧锁 Arc，它会在删完文件后把文件重新写回——已删除会话"复活"；
        // 同时删除后重建的同 id 会话拿到的是新 Arc，与原在途 Arc 不同，二者可并发写
        // 同一文件，失去串行化。此处先取同一把锁，in-flight save 先跑完（文件已重写），
        // delete 再删，杜绝旧保存的复活。删除后的新 save 是合法重建，不受影响。
        let lock = self.get_write_lock(&session_id);
        let _guard = lock.lock().await;

        if !path.exists() {
            return Err(CoreError::SessionError(format!("会话文件不存在: {}", id)));
        }

        tokio::fs::remove_file(&path).await?;
        info!("会话已删除: {:?}", path);

        // 同步删除 SQLite 索引记录（失败仅记录日志）
        if let Some(ref idx) = self.sqlite_index {
            if let Err(e) = idx.delete(id) {
                warn!("删除 SQLite 索引记录失败（不影响删除）: {}", e);
            }
        }

        // 先释放锁再清理锁表条目，避免持锁期间 remove 后并发的 get_write_lock 重建新 Arc
        drop(_guard);
        // R3b-2: 清理 write_locks 条目，防止内存泄漏
        self.remove_write_lock(&session_id);

        // BUG-056 修复：清理全局注册表中该会话的残留数据，防止内存泄漏。
        // 长期运行的 GUI 进程在多次创建/关闭会话后，这些 HashMap 会无限增长。
        // 所有清理都是 best-effort，失败不影响主流程。
        crate::session_metrics::forget(id);
        crate::session_effort::remove_session(id);
        crate::session_search::clear_session_index(id);
        crate::file_activity::remove_session(id);
        crate::decision_journal::forget(id);
        crate::ambient::remove_session(id);
        sinocode_models::attempt_tracker::remove_session(id);

        Ok(())
    }

    /// 返回 SQLite 索引中的记录数（用于诊断）
    ///
    /// 若索引不可用，返回 None。
    pub fn index_count(&self) -> Option<usize> {
        self.sqlite_index.as_ref().and_then(|idx| idx.count().ok())
    }

    /// 导出会话为 Markdown
    ///
    /// 将会话数据格式化为 Markdown 文本，每条消息标注角色。
    ///
    /// # 格式示例
    ///
    /// ```markdown
    /// # 会话标题
    ///
    /// > 创建时间: 2024-01-01 12:00:00 UTC
    /// > 状态: Completed
    ///
    /// ## 👤 User
    ///
    /// 请帮我创建一个 Rust 项目
    ///
    /// ## 🤖 Assistant
    ///
    /// 好的，我来帮你创建...
    /// ```
    pub fn export_markdown(data: &SessionData) -> String {
        let mut md = String::new();

        // 标题
        let title = data.title.as_deref().unwrap_or("未命名会话");
        md.push_str(&format!("# {}\n\n", title));

        // 元数据
        md.push_str(&format!(
            "> 创建时间: {}\n",
            data.created_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));
        md.push_str(&format!(
            "> 更新时间: {}\n",
            data.updated_at.format("%Y-%m-%d %H:%M:%S UTC")
        ));
        md.push_str(&format!("> 状态: {:?}\n", data.status));
        md.push_str(&format!("> 消息数: {}\n\n", data.messages.len()));

        // 消息列表
        for msg in &data.messages {
            let (icon, label) = match msg.role.as_str() {
                "system" => ("⚙️", "System"),
                "user" => ("👤", "User"),
                "assistant" => ("🤖", "Assistant"),
                "tool" => ("🔧", "Tool"),
                _ => ("❓", msg.role.as_str()),
            };

            md.push_str(&format!("## {} {}\n\n", icon, label));
            md.push_str(&format!("{}\n\n", msg.content.as_text()));

            // 如果有工具调用，也输出
            if let Some(tool_calls) = &msg.tool_calls {
                for tc in tool_calls {
                    md.push_str(&format!("**调用工具:** `{}`\n", tc.function.name));
                    md.push_str(&format!("```json\n{}\n```\n\n", tc.function.arguments));
                }
            }
        }

        md
    }

    /// 导出会话为 JSON
    ///
    /// 将会话数据序列化为格式化的 JSON 字符串。
    pub fn export_json(data: &SessionData) -> CoreResult<String> {
        serde_json::to_string_pretty(data).map_err(CoreError::SerializationError)
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionConfig;
    use sinocode_models::error::ModelResult;
    use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use sinocode_models::types::ChatMessage;
    use sinocode_models::types::ChatRequest;
    use sinocode_tools::executor::ToolExecutor;
    use sinocode_tools::registry::ToolRegistry;
    use sinocode_tools::types::ToolContext;
    use std::sync::Arc;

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

    /// 创建测试用消息列表
    fn create_test_messages() -> Vec<ChatMessage> {
        vec![
            ChatMessage::system("你是一个有帮助的助手"),
            ChatMessage::user("请帮我创建一个 Rust 项目"),
            ChatMessage::assistant("好的，我来帮你创建一个 Rust 项目。"),
        ]
    }

    /// 测试 SessionStore 创建
    #[test]
    fn test_session_store_new() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());
        assert_eq!(store.storage_dir, dir.path());
    }

    /// 测试默认路径创建
    #[test]
    fn test_session_store_default_path() {
        let store = SessionStore::default_path();
        assert!(store.is_ok());
        let store = store.unwrap();
        assert!(store.storage_dir.to_string_lossy().contains(".sinocode"));
        assert!(store.storage_dir.to_string_lossy().contains("sessions"));
    }

    /// 测试会话保存和加载
    #[tokio::test]
    async fn test_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        let session = create_test_session();
        let messages = create_test_messages();
        let session_id = session.id().to_string();

        // 保存
        store.save(&session, &messages).await.unwrap();

        // 验证文件存在
        let file_path = dir.path().join(format!("{}.json", session_id));
        assert!(file_path.exists());

        // 加载
        let loaded = store.load(&session_id).await.unwrap();
        assert_eq!(loaded.id, session_id);
        assert_eq!(loaded.messages.len(), 3);
        assert_eq!(loaded.status, SessionStatus::New);
    }

    /// 测试保存时自动创建目录
    #[tokio::test]
    async fn test_auto_create_dir() {
        let dir = tempfile::tempdir().unwrap();
        let nested_dir = dir.path().join("a").join("b").join("sessions");
        let store = SessionStore::new(nested_dir.clone());

        let session = create_test_session();
        let messages = create_test_messages();

        // 保存到不存在的嵌套目录
        store.save(&session, &messages).await.unwrap();
        assert!(nested_dir.exists());
    }

    /// 测试加载不存在的会话
    #[tokio::test]
    async fn test_load_nonexistent() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        let result = store.load("nonexistent-id").await;
        assert!(result.is_err());
    }

    /// 测试列出会话
    #[tokio::test]
    async fn test_list_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        // 保存两个会话
        let session1 = create_test_session();
        let id1 = session1.id().to_string();
        store
            .save(&session1, &create_test_messages())
            .await
            .unwrap();

        let session2 = create_test_session();
        let id2 = session2.id().to_string();
        store
            .save(&session2, &create_test_messages())
            .await
            .unwrap();

        // 列出所有会话
        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 2);

        // 验证元数据
        let ids: Vec<&str> = list.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&id1.as_str()));
        assert!(ids.contains(&id2.as_str()));

        // 验证消息数量
        for metadata in &list {
            assert_eq!(metadata.message_count, 3);
        }
    }

    /// 测试列出空目录
    #[tokio::test]
    async fn test_list_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        let list = store.list().await.unwrap();
        assert!(list.is_empty());
    }

    /// 测试删除会话
    #[tokio::test]
    async fn test_delete_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        let session = create_test_session();
        let id = session.id().to_string();
        store.save(&session, &create_test_messages()).await.unwrap();

        // 删除
        store.delete(&id).await.unwrap();

        // 验证文件已删除
        let file_path = dir.path().join(format!("{}.json", id));
        assert!(!file_path.exists());

        // 再次加载应失败
        let result = store.load(&id).await;
        assert!(result.is_err());
    }

    /// 测试删除不存在的会话
    #[tokio::test]
    async fn test_delete_nonexistent() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        let result = store.delete("nonexistent-id").await;
        assert!(result.is_err());
    }

    /// 测试导出 Markdown
    #[test]
    fn test_export_markdown() {
        let data = SessionData {
            id: "test-id".to_string(),
            title: Some("测试会话".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::Completed,
            config: SessionConfig::default(),
            messages: vec![
                ChatMessage::system("系统提示"),
                ChatMessage::user("你好"),
                ChatMessage::assistant("你好！"),
            ],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            project_root: None,
        };

        let md = SessionStore::export_markdown(&data);

        assert!(md.contains("# 测试会话"));
        assert!(md.contains("👤 User"));
        assert!(md.contains("🤖 Assistant"));
        assert!(md.contains("⚙️ System"));
        assert!(md.contains("你好"));
        assert!(md.contains("你好！"));
    }

    /// 测试导出 Markdown - 未命名会话
    #[test]
    fn test_export_markdown_no_title() {
        let data = SessionData {
            id: "test-id".to_string(),
            title: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::New,
            config: SessionConfig::default(),
            messages: vec![],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            project_root: None,
        };

        let md = SessionStore::export_markdown(&data);
        assert!(md.contains("# 未命名会话"));
    }

    /// 测试导出 Markdown - 带工具调用的消息
    #[test]
    fn test_export_markdown_with_tool_calls() {
        let data = SessionData {
            id: "test-id".to_string(),
            title: Some("工具调用测试".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::Running,
            config: SessionConfig::default(),
            messages: vec![ChatMessage::assistant_with_tools(
                "让我读取文件",
                vec![sinocode_models::types::ToolCall {
                    id: "call_1".to_string(),
                    call_type: "function".to_string(),
                    function: sinocode_models::types::FunctionCall {
                        name: "read_file".to_string(),
                        arguments: "{\"path\": \"/test.txt\"}".to_string(),
                    },
                }],
            )],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            project_root: None,
        };

        let md = SessionStore::export_markdown(&data);
        assert!(md.contains("调用工具"));
        assert!(md.contains("read_file"));
    }

    /// 测试导出 JSON
    #[test]
    fn test_export_json() {
        let data = SessionData {
            id: "test-id".to_string(),
            title: Some("测试会话".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::Completed,
            config: SessionConfig::default(),
            messages: vec![ChatMessage::user("你好")],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            project_root: None,
        };

        let json = SessionStore::export_json(&data).unwrap();

        // 验证 JSON 格式正确
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["id"], "test-id");
        assert_eq!(parsed["title"], "测试会话");
        assert_eq!(parsed["messages"].as_array().unwrap().len(), 1);
    }

    /// 测试 SessionData 序列化和反序列化
    #[test]
    fn test_session_data_roundtrip() {
        let data = SessionData {
            id: "roundtrip-id".to_string(),
            title: Some("往返测试".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::WaitingForUser,
            config: SessionConfig::default(),
            messages: vec![
                ChatMessage::user("测试消息"),
                ChatMessage::assistant("回复消息"),
            ],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            project_root: None,
        };

        let json = serde_json::to_string(&data).unwrap();
        let deserialized: SessionData = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, data.id);
        assert_eq!(deserialized.title, data.title);
        assert_eq!(deserialized.status, data.status);
        assert_eq!(deserialized.messages.len(), data.messages.len());
    }

    /// 测试 extract_metadata
    #[test]
    fn test_extract_metadata() {
        let data = SessionData {
            id: "meta-test-id".to_string(),
            title: Some("元数据测试".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::Running,
            config: SessionConfig::default(),
            messages: vec![
                ChatMessage::user("消息1"),
                ChatMessage::assistant("消息2"),
                ChatMessage::user("消息3"),
            ],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            project_root: None,
        };

        let json = serde_json::to_string(&data).unwrap();
        let metadata = SessionStore::extract_metadata(&json).unwrap();

        assert_eq!(metadata.id, "meta-test-id");
        assert_eq!(metadata.title, Some("元数据测试".to_string()));
        assert_eq!(metadata.status, SessionStatus::Running);
        assert_eq!(metadata.message_count, 3);
    }

    /// 测试 extract_metadata - 缺少必要字段
    #[test]
    fn test_extract_metadata_missing_fields() {
        let json = r#"{"title": "no id"}"#;
        let result = SessionStore::extract_metadata(json);
        assert!(result.is_err());
    }

    /// 测试完整流程：保存 → 列表 → 加载 → 删除
    #[tokio::test]
    async fn test_full_workflow() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        // 创建并保存会话
        let session = create_test_session();
        let mut messages = create_test_messages();
        let id = session.id().to_string();

        store.save(&session, &messages).await.unwrap();

        // 列表查询
        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id);

        // 加载
        let loaded = store.load(&id).await.unwrap();
        assert_eq!(loaded.id, id);
        assert_eq!(loaded.messages.len(), 3);

        // 追加消息并重新保存
        messages.push(ChatMessage::user("追加消息"));
        store.save(&session, &messages).await.unwrap();

        // 重新加载验证
        let loaded = store.load(&id).await.unwrap();
        assert_eq!(loaded.messages.len(), 4);

        // 删除
        store.delete(&id).await.unwrap();
        let list = store.list().await.unwrap();
        assert!(list.is_empty());
    }

    /// 测试会话文件路径生成
    #[test]
    fn test_session_file_path() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        // 合法 ID 应成功（可读式 ID，不再是 UUID）
        let valid_uuid = generate_session_id(None);
        let path = store.session_file_path(&valid_uuid).unwrap();
        assert_eq!(path, dir.path().join(format!("{}.json", valid_uuid)));
        assert!(store.session_file_path("abc-123").is_ok());

        // 非法 ID 应失败（含路径分隔符 / Windows 非法文件名字符 / "."、".."）
        assert!(store.session_file_path("../../etc/passwd").is_err());
        assert!(store.session_file_path("会话:123").is_err());
        assert!(store.session_file_path(".").is_err());
        assert!(store.session_file_path("..").is_err());
    }

    /// 测试 SQLite 索引与 JSON 文件的一致性
    ///
    /// 验证 save/delete 后索引记录数与实际会话数一致，
    /// 以及 list() 能正确从索引读取。
    #[tokio::test]
    async fn test_sqlite_index_consistency() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        // 初始索引应为空（或 0）
        assert_eq!(store.index_count().unwrap_or(0), 0);

        // 保存 3 个会话
        let mut ids = Vec::new();
        for _ in 0..3 {
            let session = create_test_session();
            let id = session.id().to_string();
            store.save(&session, &create_test_messages()).await.unwrap();
            ids.push(id);
        }

        // 索引应包含 3 条记录
        assert_eq!(store.index_count().unwrap_or(0), 3);

        // list() 应返回 3 条（优先从 SQLite 索引读取）
        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 3);

        // 删除一个
        store.delete(&ids[0]).await.unwrap();

        // 索引应只剩 2 条
        assert_eq!(store.index_count().unwrap_or(0), 2);

        // list() 应返回 2 条
        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 2);
        // 被删除的 id 不应出现在列表中
        assert!(!list.iter().any(|m| m.id == ids[0]));
    }

    /// 测试索引重建：删除 sessions.db 后 list() 应自动回退并重建
    #[tokio::test]
    async fn test_index_rebuild_on_missing() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = SessionStore::new(dir.path().to_path_buf());

            // 保存 2 个会话
            let session1 = create_test_session();
            let id1 = session1.id().to_string();
            store
                .save(&session1, &create_test_messages())
                .await
                .unwrap();

            let session2 = create_test_session();
            let id2 = session2.id().to_string();
            store
                .save(&session2, &create_test_messages())
                .await
                .unwrap();

            // 索引应有 2 条
            assert_eq!(store.index_count().unwrap_or(0), 2);

            // 记录 id 用于后续验证
            let ids = (id1, id2);

            // 显式 drop store，释放 SQLite 文件锁（Windows 上必须）
            drop(store);

            // 删除 SQLite 索引文件，模拟索引丢失
            let db_path = dir.path().join("sessions.db");
            let _ = std::fs::remove_file(&db_path);
            // WAL/SHM 临时文件也清理
            let _ = std::fs::remove_file(dir.path().join("sessions.db-wal"));
            let _ = std::fs::remove_file(dir.path().join("sessions.db-shm"));

            // 重新创建 store（重新打开索引）
            let store2 = SessionStore::new(dir.path().to_path_buf());

            // list() 应回退到 JSON 扫描并重建索引
            let list = store2.list().await.unwrap();
            assert_eq!(list.len(), 2);

            // 重建后索引应有 2 条
            assert_eq!(store2.index_count().unwrap_or(0), 2);

            // 验证两个 id 都在列表中
            let list_ids: Vec<&str> = list.iter().map(|m| m.id.as_str()).collect();
            assert!(list_ids.contains(&ids.0.as_str()));
            assert!(list_ids.contains(&ids.1.as_str()));
        }
    }

    /// M9: 测试并发保存同一会话不会导致数据丢失或文件损坏
    ///
    /// 启动多个并发任务同时保存同一 session_id（带不同的消息内容），
    /// 验证：
    /// 1. 所有保存操作都能成功完成（无 panic、无写入失败）
    /// 2. 最终文件存在且可被正确反序列化
    /// 3. 文件内容是某一次完整保存的结果（而非多次写入交错的损坏数据）
    #[tokio::test]
    async fn test_concurrent_save_same_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));

        // 使用同一 session_id 进行并发保存（必须是合法 UUID 格式）
        let session_id = generate_session_id(None);

        // 构造 N 个不同的 SessionData 变体（每个有不同 user/assistant 内容，便于验证完整性）
        let n = 8;
        let mut handles = Vec::new();
        for i in 0..n {
            let store_clone = store.clone();
            let data = SessionData {
                id: session_id.clone(),
                title: Some(format!("concurrent-{}", i)),
                created_at: Utc::now(),
                updated_at: Utc::now(),
                status: SessionStatus::Running,
                config: SessionConfig::default(),
                messages: vec![
                    ChatMessage::system("test"),
                    ChatMessage::user(format!("variant-{}", i)),
                    ChatMessage::assistant(format!("reply-{}", i)),
                ],
                snapshots: Vec::new(),
                snapshot_index: 0,
                events: None,
                parent_session_id: None,
                agent_loop_state: None,
                model: None,
                interrupt_reason: None,
                context_snapshot: None,
                iteration_count: 0,
                tool_call_decisions: HashMap::new(),
                rewind_undo_snapshot: None,
                project_root: None,
            };
            handles.push(tokio::spawn(async move {
                store_clone.save_data(&data).await.expect("并发保存失败")
            }));
        }

        // 等待所有保存完成
        for handle in handles {
            handle.await.expect("task panicked");
        }

        // 验证文件存在且可加载
        let loaded = store.load(&session_id).await.expect("加载失败");
        assert_eq!(loaded.id, session_id);
        // 消息数量必须是某次完整保存的结果（3 条），不能是交错写入的损坏数据
        assert_eq!(
            loaded.messages.len(),
            3,
            "消息数量异常，可能是并发写入导致数据交错损坏"
        );

        // 验证消息内容成对一致（即 user/assistant 必须来自同一次保存）
        let user_content = loaded
            .messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| m.content.as_text())
            .unwrap_or_default();
        let assistant_content = loaded
            .messages
            .iter()
            .find(|m| m.role == "assistant")
            .map(|m| m.content.as_text())
            .unwrap_or_default();
        assert!(
            user_content.starts_with("variant-"),
            "user 内容异常: {}",
            user_content
        );
        // 提取 variant 索引
        let idx: usize = user_content
            .strip_prefix("variant-")
            .and_then(|s| s.parse().ok())
            .expect("无法解析 variant 索引");
        assert_eq!(
            assistant_content,
            format!("reply-{}", idx),
            "user/assistant 不匹配，可能是并发写入交错: user={} assistant={}",
            user_content,
            assistant_content
        );
    }

    /// M9: 测试并发保存不同会话可以并行执行（不阻塞）
    ///
    /// 不同 session_id 的保存应可并行，验证锁是 per-session 而非全局。
    #[tokio::test]
    async fn test_concurrent_save_different_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SessionStore::new(dir.path().to_path_buf()));

        let n = 5;
        let mut handles = Vec::new();
        for _ in 0..n {
            let store_clone = store.clone();
            let session_id = generate_session_id(None);
            let data = SessionData {
                id: session_id.clone(),
                title: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                status: SessionStatus::New,
                config: SessionConfig::default(),
                messages: create_test_messages(),
                snapshots: Vec::new(),
                snapshot_index: 0,
                events: None,
                parent_session_id: None,
                agent_loop_state: None,
                model: None,
                interrupt_reason: None,
                context_snapshot: None,
                iteration_count: 0,
                tool_call_decisions: HashMap::new(),
                rewind_undo_snapshot: None,
                project_root: None,
            };
            handles.push(tokio::spawn(async move {
                store_clone.save_data(&data).await.expect("保存失败");
                session_id
            }));
        }

        let mut saved_ids = Vec::new();
        for handle in handles {
            saved_ids.push(handle.await.expect("task panicked"));
        }

        // 所有不同 session 都应成功保存
        assert_eq!(saved_ids.len(), n);
        let list = store.list().await.unwrap();
        assert_eq!(list.len(), n);
    }

    /// 测试 .bak 备份在保存时被创建
    ///
    /// 借鉴 jcode `backup_previous_session_file`：保存已存在的会话时应生成 .bak 备份。
    #[tokio::test]
    async fn test_bak_backup_created_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        let session_id = generate_session_id(None);
        let mut data = SessionData {
            id: session_id.clone(),
            title: Some("v1".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::New,
            config: SessionConfig::default(),
            messages: create_test_messages(),
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: None,
            project_root: None,
        };

        // 第一次保存（无 .bak 生成，因为文件不存在）
        store.save_data(&data).await.unwrap();

        let bak_path = dir.path().join(format!("{}.bak", session_id));
        assert!(
            !bak_path.exists(),
            "首次保存不应生成 .bak（无旧文件可备份）"
        );

        // 修改后第二次保存（应生成 .bak）
        data.title = Some("v2".to_string());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        store.save_data(&data).await.unwrap();

        assert!(bak_path.exists(), "第二次保存应生成 .bak 备份");
        // .bak 内容应是 v1
        let bak_content = tokio::fs::read_to_string(&bak_path).await.unwrap();
        assert!(bak_content.contains("v1"), ".bak 应保留上一版内容");
    }

    /// 测试 prune_old_backups 清理过期 .bak 文件
    ///
    /// 借鉴 jcode `prune_old_backups`：超过 max_age_days 的 .bak 应被清理，
    /// 新于 max_age_days 的应保留。
    #[tokio::test]
    async fn test_prune_old_backups() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        // 1. 创建一个"旧" .bak 文件（修改时间为 60 天前）
        let old_bak = dir.path().join("old-session.bak");
        tokio::fs::write(&old_bak, b"{}").await.unwrap();

        // 把修改时间设置为 60 天前
        let old_time =
            std::time::SystemTime::now() - std::time::Duration::from_secs(60 * 24 * 60 * 60);
        let _ = filetime::set_file_mtime(&old_bak, filetime::FileTime::from_system_time(old_time));

        // 2. 创建一个"新" .bak 文件（修改时间为当前）
        let new_bak = dir.path().join("new-session.bak");
        tokio::fs::write(&new_bak, b"{}").await.unwrap();

        // 3. 创建一个非 .bak 文件（不应被清理）
        let json_file = dir.path().join("session.json");
        tokio::fs::write(&json_file, b"{}").await.unwrap();

        // 执行清理：保留 30 天
        let pruned = store.prune_old_backups(30).await.unwrap();

        // 应清理 1 个（旧的）
        assert_eq!(pruned, 1, "应清理 1 个过期 .bak 文件");
        assert!(!old_bak.exists(), "旧 .bak 应被删除");
        assert!(new_bak.exists(), "新 .bak 应保留");
        assert!(json_file.exists(), "非 .bak 文件不应被清理");
    }

    /// 测试 prune_old_backups 在空目录上不报错
    #[tokio::test]
    async fn test_prune_old_backups_empty_dir() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        let pruned = store.prune_old_backups(30).await.unwrap();
        assert_eq!(pruned, 0, "空目录应清理 0 个文件");
    }

    /// 测试 prune_old_backups 在不存在的目录上不报错
    #[tokio::test]
    async fn test_prune_old_backups_nonexistent_dir() {
        let dir = tempfile::tempdir().unwrap();
        let nonexistent = dir.path().join("does-not-exist");
        let store = SessionStore::new(nonexistent);

        let pruned = store.prune_old_backups(30).await.unwrap();
        assert_eq!(pruned, 0, "不存在的目录应清理 0 个文件");
    }
}

// =============================================================================
// 会话历史检索实现 SessionStoreSearcher
// =============================================================================
// 支撑 sinocode-tools 的 list_sessions / read_session_history 工具，
// 让模型在上下文压缩后仍能从持久化会话 JSON 中主动读取早期被裁剪的消息。

/// 会话历史检索器，包装 Arc<SessionStore>，实现 SessionHistorySearcher trait。
///
/// 放在 sinocode-core 的 session_store.rs 里实现，
/// 避免 sinocode-tools 反向依赖 sinocode-core 造成循环依赖。
pub struct SessionStoreSearcher {
    store: Arc<SessionStore>,
}

impl SessionStoreSearcher {
    pub fn new(store: Arc<SessionStore>) -> Self {
        Self { store }
    }
}

#[async_trait::async_trait]
impl sinocode_tools::types::SessionHistorySearcher for SessionStoreSearcher {
    async fn read_history(
        &self,
        session_id: Option<&str>,
        scope: Option<&str>,
        from_offset: usize,
        count: usize,
        role_filter: Option<&str>,
        max_fallback_sessions: usize,
    ) -> String {
        let scope = scope.unwrap_or("all").to_lowercase();
        let count = count.clamp(1, 100);

        // ── 1) 构造要尝试的 session ID 列表 ──
        let attempt_ids: Vec<String> = if let Some(id) = session_id {
            vec![id.to_string()]
        } else {
            match self.store.list().await {
                Ok(s) if !s.is_empty() => s
                    .into_iter()
                    .take(1 + max_fallback_sessions.clamp(0, 10))
                    .map(|m| m.id)
                    .collect(),
                Ok(_) => return "没有可用的会话记录。".to_string(),
                Err(e) => return format!("获取会话列表失败: {}", e),
            }
        };

        let role_filter_owned = role_filter.map(|s| s.to_string());
        let mut empty_count: usize = 0;
        let attempt_count = attempt_ids.len();

        // ── 2) 逐个尝试，找到有内容的立即返回 ──
        for tid in attempt_ids {
            let data = match self.store.load(&tid).await {
                Ok(d) => d,
                Err(_) => {
                    empty_count += 1;
                    continue;
                }
            };

            // 收集可展示的 (index, role, text) 条目
            let mut entries: Vec<(usize, String, String)> = Vec::new();

            if scope == "messages" {
                for (idx, msg) in data.messages.iter().enumerate() {
                    let text = msg.content.as_text();
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(ref rf) = role_filter_owned {
                        if msg.role != rf.as_str() {
                            continue;
                        }
                    }
                    entries.push((idx, msg.role.clone(), text.to_string()));
                }
            } else {
                let mut source_events = false;
                if let Some(events) = &data.events {
                    source_events = true;
                    for (ev_idx, ev) in events.iter().enumerate() {
                        match ev {
                            AgentStreamEvent::User { content, .. } => {
                                let trimmed = content.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Some(ref rf) = role_filter_owned {
                                    if rf != "user" {
                                        continue;
                                    }
                                }
                                entries.push((ev_idx, "user".to_string(), content.clone()));
                            }
                            AgentStreamEvent::InferenceComplete { content, .. } => {
                                let trimmed = content.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Some(ref rf) = role_filter_owned {
                                    if rf != "assistant" {
                                        continue;
                                    }
                                }
                                entries.push((ev_idx, "assistant".to_string(), content.clone()));
                            }
                            AgentStreamEvent::ToolExecuted {
                                tool_name, result, ..
                            } => {
                                let trimmed = result.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if let Some(ref rf) = role_filter_owned {
                                    if rf != "tool" {
                                        continue;
                                    }
                                }
                                let truncated = if result.chars().count() > 500 {
                                    let mut s: String = result.chars().take(500).collect();
                                    s.push_str("...(已截断)");
                                    s
                                } else {
                                    result.clone()
                                };
                                entries.push((ev_idx, format!("tool[{}]", tool_name), truncated));
                            }
                            AgentStreamEvent::CompactionPerformed {
                                summary: Some(s), ..
                            } if !s.trim().is_empty() => {
                                entries.push((ev_idx, "system[压缩摘要]".to_string(), s.clone()));
                            }
                            _ => {}
                        }
                    }
                }
                if !source_events || entries.is_empty() {
                    entries.clear();
                    for (idx, msg) in data.messages.iter().enumerate() {
                        let text = msg.content.as_text();
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Some(ref rf) = role_filter_owned {
                            if msg.role != rf.as_str() {
                                continue;
                            }
                        }
                        entries.push((idx, msg.role.clone(), text.to_string()));
                    }
                }
            }

            // 这个 session 有内容 → 立即返回
            if !entries.is_empty() {
                let total = entries.len();
                let start = from_offset.min(total.saturating_sub(1));
                let end = (start + count).min(total);

                let mut output = format!(
                    "【会话历史: {}】共 {} 条消息，读取区间 [{}..{}]\n",
                    tid, total, start, end
                );
                if let Some(title) = &data.title {
                    output.push_str(&format!("标题: {}\n", title));
                }
                output.push_str(&format!(
                    "时间: {} ~ {}\n\n",
                    data.created_at.format("%Y-%m-%d %H:%M"),
                    data.updated_at.format("%Y-%m-%d %H:%M")
                ));

                for (i, (idx, role, text)) in entries[start..end].iter().enumerate() {
                    output.push_str(&format!(
                        "--- [{}/{} role={}] (原始序号#{}) ---\n",
                        start + i,
                        total,
                        role,
                        idx
                    ));
                    let display: String = if text.chars().count() > 3000 {
                        let mut s: String = text.chars().take(3000).collect();
                        s.push_str("\n...(已截断，如需完整内容请缩小 count)");
                        s
                    } else {
                        text.clone()
                    };
                    output.push_str(&display);
                    output.push('\n');
                }

                if end < total {
                    output.push_str(&format!(
                        "\n--- 还有 {} 条未读，用 from_offset={} 继续读取 ---\n",
                        total - end,
                        end
                    ));
                }

                if empty_count > 0 {
                    return format!(
                        "（自动跳过了 {} 个空会话后找到目标会话）\n\n{}",
                        empty_count, output
                    );
                }
                return output;
            }

            // 这个 session 没内容，继续 fallback
            empty_count += 1;
        }

        // ── 3) 所有尝试都空 ──
        if let Some(id) = session_id {
            // 明确指定的 session_id → 直接返回错误
            return format!(
                "会话 {} 没有可展示的消息{}。",
                id,
                role_filter_owned
                    .as_deref()
                    .map(|r| format!("（role={}）", r))
                    .unwrap_or_default()
            );
        }
        let filter_note = role_filter_owned
            .as_deref()
            .map(|r| format!("（role_filter={} 过滤后全空）", r))
            .unwrap_or_default();
        format!(
            "最近 {} 个会话都没有可展示的消息{}。\n提示：可以去掉 role_filter 或者指定具体 session_id。",
            attempt_count,
            filter_note
        )
    }

    async fn list_sessions(&self, limit: usize) -> String {
        let limit = limit.clamp(1, 30);
        let sessions = match self.store.list().await {
            Ok(s) => s,
            Err(e) => return format!("获取会话列表失败: {}", e),
        };

        if sessions.is_empty() {
            return "没有可用的会话记录。".to_string();
        }

        let mut output = format!(
            "【最近活跃会话】共 {} 个，列出前 {} 个\n\n",
            sessions.len(),
            limit
        );

        for (i, meta) in sessions.iter().take(limit).enumerate() {
            let title = meta.title.as_deref().unwrap_or("（无标题）");
            // 标题截断
            let title_display: String = if title.chars().count() > 40 {
                let mut s: String = title.chars().take(40).collect();
                s.push('…');
                s
            } else {
                title.to_string()
            };

            // 加载消息数（轻量：只看元数据）
            let msg_count = {
                if let Ok(d) = self.store.load(&meta.id).await {
                    d.messages.len()
                } else {
                    0
                }
            };

            output.push_str(&format!(
                "{i}. id={id}\n   标题: {title}\n   更新: {updated} | 消息数: {msgs}\n\n",
                i = i + 1,
                id = meta.id,
                title = title_display,
                updated = meta.updated_at.format("%m-%d %H:%M"),
                msgs = msg_count,
            ));
        }

        output
    }
}

#[cfg(test)]
mod project_backfill_tests {
    use super::*;
    use chrono::Utc;

    /// 写一个「v1.0.438 之前」的老会话 JSON：有 config.root_path、无顶层 project_root。
    fn write_legacy_session(dir: &Path, id: &str, root_path: &str) {
        let json = serde_json::json!({
            "id": id,
            "title": "老会话",
            "created_at": Utc::now().to_rfc3339(),
            "updated_at": Utc::now().to_rfc3339(),
            "status": "Completed",
            "model": "test-model",
            "messages": [],
            "config": {
                "root_path": root_path,
                "agent_config": { "model": "test-model" }
            }
        });
        std::fs::write(
            dir.join(format!("session_{}.json", id)),
            serde_json::to_string(&json).unwrap(),
        )
        .unwrap();
    }

    /// 写一个 v1.0.438+ 的新会话 JSON：有权威顶层 project_root。
    fn write_modern_session(dir: &Path, id: &str, project_root: &str) {
        let json = serde_json::json!({
            "id": id,
            "title": "新会话",
            "created_at": Utc::now().to_rfc3339(),
            "updated_at": Utc::now().to_rfc3339(),
            "status": "Completed",
            "model": "test-model",
            "messages": [],
            "project_root": project_root,
            "config": { "root_path": "D:/some/other/place" }
        });
        std::fs::write(
            dir.join(format!("session_{}.json", id)),
            serde_json::to_string(&json).unwrap(),
        )
        .unwrap();
    }

    /// v1.0.442 核心回归：老会话（无 project_root 字段）应能按项目找回。
    ///
    /// 这正是用户报的「本项目之前的对话历史看不到」：会话文件完好，
    /// 只是没有顶层 project_root，v1.0.438 的隔离逻辑把它们全判为「不归属」。
    #[test]
    fn legacy_session_project_resolved_from_config_root_path() {
        let value = serde_json::json!({
            "config": { "root_path": "E:\\develop\\novel_reader" }
        });
        let got = resolve_project_root(&value);
        assert_eq!(
            got.as_deref(),
            Some("E:\\develop\\novel_reader"),
            "老会话应能从 config.root_path 推断项目归属"
        );
    }

    /// 权威字段优先于回填来源：顶层 project_root 不得被推导值覆盖。
    #[test]
    fn authoritative_project_root_wins_over_root_path() {
        let value = serde_json::json!({
            "project_root": "E:/authoritative",
            "config": { "root_path": "E:\\develop\\other" }
        });
        assert_eq!(
            resolve_project_root(&value).as_deref(),
            Some("E:/authoritative"),
            "顶层 project_root 是权威值，必须优先"
        );
    }

    /// 顶层字段存在但为空串时，应继续往下找回填来源（而不是当成"已归属空项目"）。
    #[test]
    fn empty_project_root_falls_back_to_root_path() {
        let value = serde_json::json!({
            "project_root": "   ",
            "config": { "root_path": "E:\\develop\\x" }
        });
        assert_eq!(resolve_project_root(&value).as_deref(), Some("E:\\develop\\x"));
    }

    /// 两条线索都没有时归为 None —— 保持 v1.0.438 语义：无法确认归属就不展示。
    #[test]
    fn no_project_clues_yields_none() {
        let value = serde_json::json!({ "config": {} });
        assert!(resolve_project_root(&value).is_none());
        let bare = serde_json::json!({});
        assert!(resolve_project_root(&bare).is_none());
    }

    /// working_dir 作为更老会话的兜底来源。
    #[test]
    fn working_dir_is_last_resort_clue() {
        let value = serde_json::json!({
            "config": { "working_dir": "E:\\develop\\legacy" }
        });
        assert_eq!(
            resolve_project_root(&value).as_deref(),
            Some("E:\\develop\\legacy")
        );
    }

    /// 端到端：混合库（新会话 + 老会话）里，两个项目各自都能查到自己的会话。
    #[tokio::test]
    async fn list_by_project_recovers_legacy_sessions_after_backfill() {
        let dir = tempfile::tempdir().unwrap();
        write_modern_session(dir.path(), "modern", "E:/develop/alpha");
        write_legacy_session(dir.path(), "legacy", "E:\\develop\\beta");

        let store = SessionStore::new(dir.path().to_path_buf());

        // 首次调用触发惰性回填，beta 项目应能查到那条老会话
        let beta = store.list_by_project("E:/develop/beta").await.unwrap();
        assert_eq!(
            beta.len(),
            1,
            "老会话应被回填后出现在项目历史中（用户投诉的核心场景）"
        );
        assert_eq!(beta[0].id, "legacy");

        // alpha 项目只应看到自己的新会话，不受回填影响
        let alpha = store.list_by_project("E:/develop/alpha").await.unwrap();
        assert_eq!(alpha.len(), 1);
        assert_eq!(alpha[0].id, "modern");
    }

    /// 回填不得改写用户的 JSON 文件 —— 它只是读取期的索引补偿。
    #[tokio::test]
    async fn backfill_does_not_mutate_user_json() {
        let dir = tempfile::tempdir().unwrap();
        write_legacy_session(dir.path(), "legacy", "E:\\develop\\beta");
        let path = dir.path().join("session_legacy.json");
        let before = std::fs::read_to_string(&path).unwrap();

        let store = SessionStore::new(dir.path().to_path_buf());
        let _ = store.list_by_project("E:/develop/beta").await.unwrap();

        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(before, after, "回填只补索引，不应污染用户的会话文件");
    }

    /// 回填不得覆盖已有归属：已归属会话的权威值不能被推导值顶掉。
    #[tokio::test]
    async fn backfill_never_overwrites_existing_assignment() {
        let dir = tempfile::tempdir().unwrap();
        // 该会话 config.root_path 指向 beta，但权威 project_root 是 alpha
        write_modern_session(dir.path(), "authoritative", "E:/develop/alpha");
        write_legacy_session(dir.path(), "legacy", "E:\\develop\\beta");

        let store = SessionStore::new(dir.path().to_path_buf());
        let _ = store.list_by_project("E:/develop/alpha").await.unwrap();

        // alpha 下只能有 authoritative 那条，不能混进 root_path 推导的 legacy
        let alpha = store.list_by_project("E:/develop/alpha").await.unwrap();
        assert_eq!(
            alpha.len(),
            1,
            "回填不得把 root_path 推导值写进已归属的会话"
        );
        assert_eq!(alpha[0].id, "authoritative");
    }
}

#[cfg(test)]
mod history_search_tests {
    use super::*;

    /// P1-2：rewind undo 快照必须真实落盘并可经 load 恢复（回放契约磁盘层）
    #[tokio::test]
    async fn test_p1_2_rewind_snapshot_persists_through_save_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().to_path_buf());

        // 回滚前 4 条可见消息；当前（回滚后）只剩 2 条
        let pre_rewind = vec![
            ChatMessage::user("问题1"),
            ChatMessage::assistant("回答1"),
            ChatMessage::user("问题2"),
            ChatMessage::assistant("回答2"),
        ];
        let snapshot = MessageRewindSnapshot {
            messages: pre_rewind.clone(),
            visible_message_count: 4,
            created_at: Utc::now(),
        };
        let data = SessionData {
            id: "p1-2-rewind".to_string(),
            title: Some("回放契约".to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            status: SessionStatus::WaitingForUser,
            config: SessionConfig::default(),
            messages: vec![ChatMessage::user("问题1"), ChatMessage::assistant("回答1")],
            snapshots: Vec::new(),
            snapshot_index: 0,
            events: None,
            parent_session_id: None,
            agent_loop_state: None,
            model: None,
            interrupt_reason: None,
            context_snapshot: None,
            iteration_count: 0,
            tool_call_decisions: HashMap::new(),
            rewind_undo_snapshot: Some(snapshot),
            project_root: None,
        };

        store.save_data(&data).await.unwrap();
        let loaded = store.load("p1-2-rewind").await.unwrap();

        let restored = loaded
            .rewind_undo_snapshot
            .expect("rewind undo 快照必须随会话 JSON 落盘并恢复");
        assert_eq!(restored.messages.len(), 4);
        assert_eq!(restored.visible_message_count, 4);
        assert!(restored.is_consistent());
        // 当前消息仍为回滚后的 2 条
        assert_eq!(loaded.messages.len(), 2);
    }
}
