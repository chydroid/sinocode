// =============================================================================
// SinoCode Core - Persistent Memory（持久化记忆系统）
// =============================================================================
// Persistent Memory 设计：
// 1. SQLite FTS5 全文检索：跨会话快速检索历史记忆
// 2. 结构化记忆文件：MEMORY.md / checkpoint.md / notes.md / tasks/<id>/progress.md
// 3. 自动注入：会话恢复时根据查询注入相关记忆
//
// 设计原则：
// - 双层存储：SQLite（检索）+ Markdown（人类可读可编辑）
// - FTS5 全文索引支持中英文混合检索（简单分词 + unicode61）
// - 所有阻塞操作通过 spawn_blocking 执行
// - 与已有 MemoryManager（SINOCODE.md）互补：本模块提供更细粒度的结构化记忆
// =============================================================================

use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tracing::{debug, info, warn};

/// 记忆类别（对应 MiMo-Code 的多种结构化文件）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryCategory {
    /// 项目记忆（MEMORY.md）：持久项目知识、规则、架构决策
    Project,
    /// 会话检查点（checkpoint.md）：会话状态快照
    Checkpoint,
    /// 临时笔记（notes.md）：临时记录区
    Note,
    /// 任务进度（tasks/<id>/progress.md）：每个任务的进度日志
    TaskProgress,
    /// 关键决策（可独立检索）
    Decision,
}

impl MemoryCategory {
    /// 转为字符串表示（用于 SQLite 索引）
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Checkpoint => "checkpoint",
            Self::Note => "note",
            Self::TaskProgress => "task_progress",
            Self::Decision => "decision",
        }
    }

    /// 对应的 Markdown 文件名
    pub fn markdown_filename(&self) -> &'static str {
        match self {
            Self::Project => "MEMORY.md",
            Self::Checkpoint => "checkpoint.md",
            Self::Note => "notes.md",
            Self::TaskProgress => "progress.md",
            Self::Decision => "MEMORY.md", // 决策也写入 MEMORY.md
        }
    }

    /// 从字符串解析
    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "project" => Some(Self::Project),
            "checkpoint" => Some(Self::Checkpoint),
            "note" => Some(Self::Note),
            "task_progress" => Some(Self::TaskProgress),
            "decision" => Some(Self::Decision),
            _ => None,
        }
    }

    /// 列出所有类别
    pub fn all() -> &'static [Self] {
        &[
            Self::Project,
            Self::Checkpoint,
            Self::Note,
            Self::TaskProgress,
            Self::Decision,
        ]
    }
}

/// 记忆条目（一行 SQLite 记录 + Markdown 章节的双向映射）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    /// 唯一 ID（UUID v4 简化）
    pub id: String,
    /// 类别
    pub category: MemoryCategory,
    /// 标题（简短描述）
    pub title: String,
    /// 内容主体
    pub content: String,
    /// 关联的任务 ID（仅 TaskProgress 类别使用）
    pub task_id: Option<String>,
    /// 标签（逗号分隔，便于过滤）
    pub tags: Vec<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 更新时间
    pub updated_at: DateTime<Utc>,
    /// 引用次数（衡量重要性）
    pub reference_count: u32,
}

/// 检索结果（带相关性分数）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySearchResult {
    /// 命中的记忆条目
    pub entry: MemoryEntry,
    /// 综合相关性分数（越小越相关；由 BM25、命中词数、标题/标签命中共同计算）
    pub rank: f64,
}

/// Markdown → SQLite 同步结果
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySyncStats {
    /// 实际扫描到的 Markdown 文件数
    pub scanned_files: usize,
    /// 新导入的条目数
    pub imported: usize,
    /// 内容有变化并更新的条目数
    pub updated: usize,
    /// 与 SQLite 完全一致、未改动的条目数
    pub unchanged: usize,
    /// 无法解析而跳过的章节数
    pub skipped: usize,
}

/// 单个 Markdown 章节解析结果（内部使用）
struct ParsedMarkdownEntry {
    entry: MemoryEntry,
    /// 原章节是否已带 `{{id:...}}` 标记
    had_id: bool,
    /// 规范化后的章节文本（缺失 id 时补上，用于回写文件）
    section: String,
}

/// Markdown 单条同步动作
enum MarkdownUpsert {
    Imported,
    Updated,
    Unchanged,
}

/// 单次查询最多使用的检索词数（长消息按位置均匀采样）
const MAX_SEARCH_TERMS: usize = 24;

/// 持久化记忆存储
///
/// 双层存储：
/// - SQLite FTS5：用于全文检索（检索层）
/// - Markdown 文件：人类可读可编辑（权威层）
///
/// 写入路径：`add` → 写 SQLite + 同步 Markdown
/// 读取路径：`search` → 查 SQLite FTS5；`list_*` → 查 SQLite
/// 同步路径：`sync_from_markdown` → 从 Markdown 文件反向同步到 SQLite
pub struct PersistentMemoryStore {
    /// 存储根目录（通常是 `.sinocode/memory/`）
    storage_dir: PathBuf,
    /// SQLite 连接（线程安全）
    conn: Mutex<Connection>,
    /// Markdown 文件读改写锁
    ///
    /// 存储本身常被 `Arc<RwLock<...>>` 以**读锁**共享（所有写方法都取 `&self`），
    /// 因此多个 `add` / `update` / `sync_from_markdown` 可以并发进入。SQLite 由
    /// `conn` 串行化，但 Markdown 是「读全部章节 → 改一节 → 覆盖写」的
    /// read-modify-write，并发时会互相覆盖、丢掉刚写入的条目。此锁把文件级
    /// 操作串行化，保证人类可读层不丢数据。
    markdown_lock: Mutex<()>,
}

impl PersistentMemoryStore {
    /// 打开或创建持久化记忆存储
    ///
    /// `storage_dir` 通常是 `<project_root>/.sinocode/memory`
    pub fn open(storage_dir: &Path) -> CoreResult<Self> {
        std::fs::create_dir_all(storage_dir)
            .map_err(|e| CoreError::Internal(format!("创建记忆存储目录失败: {}", e)))?;

        let db_path = storage_dir.join("memory.db");
        let conn = Connection::open(&db_path)
            .map_err(|e| CoreError::Internal(format!("打开记忆 SQLite 失败: {}", e)))?;

        // WAL 模式
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| CoreError::Internal(format!("设置 WAL 失败: {}", e)))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| CoreError::Internal(format!("设置 synchronous 失败: {}", e)))?;
        // R13-F1: 设置 busy_timeout，防止并发写时立即返回 SQLITE_BUSY
        conn.pragma_update(None, "busy_timeout", 5000)
            .map_err(|e| CoreError::Internal(format!("设置 busy_timeout 失败: {}", e)))?;

        // 创建表 + FTS5 全文索引
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS memories (
                id              TEXT PRIMARY KEY,
                category        TEXT NOT NULL,
                title           TEXT NOT NULL,
                content         TEXT NOT NULL,
                task_id         TEXT,
                tags            TEXT NOT NULL DEFAULT '',
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL,
                reference_count INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_memories_category
                ON memories(category);
            CREATE INDEX IF NOT EXISTS idx_memories_task_id
                ON memories(task_id);
            CREATE INDEX IF NOT EXISTS idx_memories_created_at
                ON memories(created_at DESC);

            -- FTS5 全文索引（content + title + tags）
            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                title,
                content,
                tags,
                content='memories',
                content_rowid='rowid',
                tokenize='unicode61 remove_diacritics 2'
            );

            -- 同步触发器：插入时同步到 FTS
            CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(rowid, title, content, tags)
                VALUES (new.rowid, new.title, new.content, new.tags);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, title, content, tags)
                VALUES ('delete', old.rowid, old.title, old.content, old.tags);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, title, content, tags)
                VALUES ('delete', old.rowid, old.title, old.content, old.tags);
                INSERT INTO memories_fts(rowid, title, content, tags)
                VALUES (new.rowid, new.title, new.content, new.tags);
            END;
            "#,
        )
        .map_err(|e| CoreError::Internal(format!("创建记忆表失败: {}", e)))?;

        // 确保 tasks 子目录存在
        let tasks_dir = storage_dir.join("tasks");
        if !tasks_dir.exists() {
            std::fs::create_dir_all(&tasks_dir)
                .map_err(|e| CoreError::Internal(format!("创建 tasks 目录失败: {}", e)))?;
        }

        debug!("持久化记忆存储已就绪: {:?}", db_path);
        Ok(Self {
            storage_dir: storage_dir.to_path_buf(),
            conn: Mutex::new(conn),
            markdown_lock: Mutex::new(()),
        })
    }

    /// 打开纯内存的临时记忆存储（不持久化到磁盘）
    ///
    /// 当磁盘存储完全不可用时（如只读文件系统、权限不足），
    /// 提供最终兜底方案，保证 GUI 仍可启动。
    /// 数据仅在进程生命周期内有效，进程退出即丢失。
    ///
    /// R15-F3: 改为返回 Result，避免 panic 导致兜底失效。
    /// 调用方应在失败时使用 NoOp 存储或跳过记忆功能。
    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| CoreError::Internal(format!("open_in_memory 失败: {}", e)))?;

        // 与 open() 相同的表结构初始化
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS memories (
                id              TEXT PRIMARY KEY,
                category        TEXT NOT NULL,
                title           TEXT NOT NULL,
                content         TEXT NOT NULL,
                task_id         TEXT,
                tags            TEXT NOT NULL DEFAULT '',
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL,
                reference_count INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_memories_category ON memories(category);
            CREATE INDEX IF NOT EXISTS idx_memories_task_id ON memories(task_id);
            CREATE INDEX IF NOT EXISTS idx_memories_created_at ON memories(created_at DESC);

            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                title, content, tags,
                content='memories', content_rowid='rowid',
                tokenize='unicode61 remove_diacritics 2'
            );

            CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(rowid, title, content, tags)
                VALUES (new.rowid, new.title, new.content, new.tags);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, title, content, tags)
                VALUES ('delete', old.rowid, old.title, old.content, old.tags);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, title, content, tags)
                VALUES ('delete', old.rowid, old.title, old.content, old.tags);
                INSERT INTO memories_fts(rowid, title, content, tags)
                VALUES (new.rowid, new.title, new.content, new.tags);
            END;
            "#,
        )
        .map_err(|e| CoreError::Internal(format!("open_in_memory 表初始化失败: {}", e)))?;

        tracing::warn!("持久化记忆存储降级为内存模式，进程退出后数据将丢失");

        Ok(Self {
            storage_dir: PathBuf::new(),
            conn: Mutex::new(conn),
            markdown_lock: Mutex::new(()),
        })
    }

    /// 添加记忆条目
    ///
    /// 同时写入 SQLite 索引和对应的 Markdown 文件。
    pub fn add(&self, mut entry: MemoryEntry) -> CoreResult<MemoryEntry> {
        if entry.id.is_empty() {
            entry.id = uuid::Uuid::new_v4().to_string();
        }
        entry.title = entry.title.trim().to_string();
        entry.content = entry.content.trim().to_string();
        if entry.content.is_empty() {
            return Err(CoreError::Internal("记忆内容不能为空".to_string()));
        }
        if entry.title.is_empty() {
            entry.title = entry
                .content
                .lines()
                .next()
                .unwrap_or("记忆")
                .chars()
                .take(60)
                .collect();
        }
        entry.tags = Self::normalize_tags(entry.tags);
        let now = Utc::now();
        entry.created_at = now;
        entry.updated_at = now;
        entry.reference_count = 0;

        let tags_str = entry.tags.join(",");
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });

        conn.execute(
            r#"INSERT INTO memories
               (id, category, title, content, task_id, tags, created_at, updated_at, reference_count)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"#,
            params![
                entry.id,
                entry.category.as_str(),
                entry.title,
                entry.content,
                entry.task_id,
                tags_str,
                entry.created_at.to_rfc3339(),
                entry.updated_at.to_rfc3339(),
                entry.reference_count,
            ],
        )
        .map_err(|e| CoreError::Internal(format!("插入记忆失败: {}", e)))?;

        drop(conn);

        // 同步到 Markdown 文件
        if let Err(e) = self.sync_entry_to_markdown(&entry) {
            warn!("同步记忆到 Markdown 失败（不影响 SQLite）: {}", e);
        }

        info!(
            "已添加记忆 [{}] {}: {}",
            entry.category.as_str(),
            entry.id,
            entry.title
        );
        Ok(entry)
    }

    /// 更新记忆条目
    pub fn update(
        &self,
        id: &str,
        title: Option<&str>,
        content: Option<&str>,
        tags: Option<&[String]>,
    ) -> CoreResult<Option<MemoryEntry>> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });

        // 先读取现有条目
        // R10-F11: 区分 QueryReturnedNoRows（合法，返回 None）与其他 SQLite 错误（应传播）
        type ExistingRow = (String, String, String, Option<String>, String, String, i64);
        let existing: Option<ExistingRow> = match conn.query_row(
            "SELECT category, title, content, task_id, tags, created_at, reference_count \
             FROM memories WHERE id = ?1",
            params![id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            },
        ) {
            Ok(row) => Some(row),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(CoreError::Internal(format!("查询记忆条目失败: {}", e))),
        };

        let Some((
            category_str,
            old_title,
            old_content,
            task_id,
            old_tags,
            created_at,
            reference_count,
        )) = existing
        else {
            return Ok(None);
        };

        let category = MemoryCategory::parse_str(&category_str)
            .ok_or_else(|| CoreError::Internal(format!("无效的记忆类别: {}", category_str)))?;

        let new_title = title.map(|s| s.trim().to_string()).unwrap_or(old_title);
        let new_content = content.map(|s| s.trim().to_string()).unwrap_or(old_content);
        if new_title.is_empty() {
            return Err(CoreError::Internal("记忆标题不能为空".to_string()));
        }
        if new_content.is_empty() {
            return Err(CoreError::Internal("记忆内容不能为空".to_string()));
        }
        let new_tags = tags
            .map(|t| Self::normalize_tags(t.to_vec()))
            .unwrap_or_else(|| Self::normalize_tags(vec![old_tags]));
        let now = Utc::now();

        conn.execute(
            r#"UPDATE memories SET title = ?1, content = ?2, tags = ?3, updated_at = ?4 WHERE id = ?5"#,
            params![new_title, new_content, new_tags.join(","), now.to_rfc3339(), id],
        )
        .map_err(|e| CoreError::Internal(format!("更新记忆失败: {}", e)))?;

        drop(conn);

        let entry = MemoryEntry {
            id: id.to_string(),
            category,
            title: new_title,
            content: new_content,
            task_id,
            tags: new_tags,
            created_at: DateTime::parse_from_rfc3339(&created_at)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
            updated_at: now,
            reference_count: reference_count.max(0) as u32,
        };

        // 重新同步 Markdown（删除旧的、写入新的）
        if let Err(e) = self.sync_entry_to_markdown(&entry) {
            warn!("同步记忆到 Markdown 失败: {}", e);
        }

        Ok(Some(entry))
    }

    /// 删除记忆条目
    pub fn delete(&self, id: &str) -> CoreResult<bool> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });

        // PERSIST-BUG-002 修复：先查询条目信息，用于同步删除 Markdown 章节
        // 区分 "行不存在"（合法 None）与 "查询出错"（应传播错误）
        // v1.0.507：一并取 title——用户手工删掉 `{{id:...}}` 标记后，章节只能靠
        // 「同类别 + 同标题且无标记」兜底定位。
        type EntryInfo = (MemoryCategory, Option<String>, String);
        let entry_info: Option<EntryInfo> = match conn.query_row(
            "SELECT category, task_id, title FROM memories WHERE id = ?1",
            params![id],
            |row| {
                let cat_str: String = row.get(0)?;
                let task_id: Option<String> = row.get(1)?;
                let title: String = row.get(2)?;
                let category = match cat_str.as_str() {
                    "project" => MemoryCategory::Project,
                    "checkpoint" => MemoryCategory::Checkpoint,
                    "note" => MemoryCategory::Note,
                    "task_progress" => MemoryCategory::TaskProgress,
                    "decision" => MemoryCategory::Decision,
                    _ => MemoryCategory::Note,
                };
                Ok((category, task_id, title))
            },
        ) {
            Ok(info) => Some(info),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => {
                return Err(CoreError::Internal(format!("查询记忆条目信息失败: {}", e)));
            }
        };

        let affected = conn
            .execute("DELETE FROM memories WHERE id = ?1", params![id])
            .map_err(|e| CoreError::Internal(format!("删除记忆失败: {}", e)))?;
        drop(conn);

        // PERSIST-BUG-002 修复：同步从 Markdown 文件移除对应章节
        if affected > 0 {
            if let Some((category, task_id, title)) = entry_info {
                if let Err(e) = self.remove_entry_from_markdown(id, category, task_id, &title) {
                    tracing::warn!("从 Markdown 移除条目 {} 失败（SQLite 已删除）: {}", id, e);
                }
            }
        }

        Ok(affected > 0)
    }

    /// PERSIST-BUG-002 修复：从 Markdown 文件中移除指定 id 的章节
    ///
    /// 按 `{{id:xxx}}` marker 定位章节；v1.0.507 起再按「同类别 + 同标题且
    /// 无标记」兜底——用户手工删掉 marker 后章节仍代表同一条记忆，只按 marker
    /// 删除会留下孤儿章节，下次 `sync_from_markdown` 又把它导回 SQLite
    /// （删除的条目「复活」）。
    fn remove_entry_from_markdown(
        &self,
        id: &str,
        category: MemoryCategory,
        task_id: Option<String>,
        title: &str,
    ) -> CoreResult<()> {
        if self.storage_dir.as_os_str().is_empty() {
            return Ok(());
        }
        let _guard = self.lock_markdown();

        // 构造一个临时 entry 用于计算路径
        let temp_entry = MemoryEntry {
            id: id.to_string(),
            category,
            task_id,
            title: String::new(),
            content: String::new(),
            tags: Vec::new(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            reference_count: 0,
        };
        let md_path = self.markdown_path_for(&temp_entry)?;

        let mut existing = match Self::read_markdown_sections(&md_path) {
            Ok(sections) => sections,
            Err(_) => return Ok(()), // 文件不存在视为已删除
        };

        let marker = format!("{{{{id:{}}}}}", id);
        let before_len = existing.len();
        existing.retain(|section| {
            !section.contains(&marker) && !Self::section_matches_idless(section, category, title)
        });

        if existing.len() == before_len {
            // 未找到章节，无需写回
            return Ok(());
        }

        // 写回文件（与 sync_entry_to_markdown 一致的标题行；Decision 与
        // Project 共用 MEMORY.md，文件头必须按文件决定）
        let title_line = Self::markdown_title_line(category);
        Self::write_markdown_sections(&md_path, title_line, &existing)
    }

    /// 全文检索（FTS5 + 多词 LIKE 兜底）
    ///
    /// 检索策略（精度从高到低）：
    /// 1. FTS5 严格查询：所有词都必须命中（AND），精度最高；
    /// 2. FTS5 宽松查询：严格查询无结果时改为任一词命中（OR），避免长句因
    ///    「要求全部词命中」而零召回；
    /// 3. LIKE 兜底：unicode61 不切分 CJK，且只能做词首前缀匹配，中文句子、
    ///    代码标识符中段等场景由 `%词%` 模糊匹配补齐。
    ///
    /// 候选结果按「命中检索词数 + BM25 + 标题/标签命中 + 引用次数」综合排序，
    /// 并要求至少命中 `min_matched` 个检索词，避免长句里一两个常见词把无关
    /// 旧记忆拉进当前上下文。
    pub fn search(&self, query: &str, limit: usize) -> CoreResult<Vec<MemorySearchResult>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let terms = Self::extract_search_terms(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }

        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });

        // 候选池放大，给综合排序与相关性门槛留出裁剪空间。
        let candidate_limit = limit.saturating_mul(4).min(200).max(limit);
        let mut merged: std::collections::HashMap<String, MemorySearchResult> =
            std::collections::HashMap::new();

        // 1) 严格 AND：短查询/精确短语的首选
        let strict_query = Self::build_fts_query(query);
        for r in Self::query_fts(&conn, &strict_query, candidate_limit)? {
            merged.insert(r.entry.id.clone(), r);
        }

        // 2) 严格查询零命中时降级为 OR：长句里要求所有词都命中几乎不可能
        if merged.is_empty() && terms.len() > 1 {
            let or_query = Self::build_fts_or_query(&terms);
            for r in Self::query_fts(&conn, &or_query, candidate_limit)? {
                merged.insert(r.entry.id.clone(), r);
            }
        }

        // 3) LIKE 兜底：补齐 FTS 对 CJK / 词中片段无能为力的部分
        for r in Self::query_like(&conn, &terms, candidate_limit)? {
            merged.entry(r.entry.id.clone()).or_insert(r);
        }

        let min_matched = Self::min_matched_terms(terms.len());
        let mut results: Vec<MemorySearchResult> = merged
            .into_values()
            .filter_map(|mut r| {
                let title_hits = Self::count_term_hits(&r.entry.title, &terms);
                let tag_hits = Self::count_term_hits(&r.entry.tags.join(","), &terms);
                let matched = Self::count_entry_hits(&r.entry, &terms);
                if matched < min_matched
                    && !Self::passes_distinctive_single_hit(&r.entry, &terms, matched)
                {
                    return None;
                }
                // FTS rank 为负值（越负越相关）；LIKE 候选初始 rank 为 0。
                let bm25_score = -r.rank;
                let score = bm25_score
                    + matched as f64 * 10.0
                    + title_hits as f64 * 6.0
                    + tag_hits as f64 * 3.0
                    + (r.entry.reference_count as f64).ln_1p();
                r.rank = -score;
                Some(r)
            })
            .collect();

        results.sort_by(|a, b| {
            a.rank
                .partial_cmp(&b.rank)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.entry.updated_at.cmp(&a.entry.updated_at))
        });
        results.truncate(limit);
        Ok(results)
    }

    /// 执行一次 FTS5 查询（`fts_query` 为空时返回空结果）
    fn query_fts(
        conn: &Connection,
        fts_query: &str,
        limit: usize,
    ) -> CoreResult<Vec<MemorySearchResult>> {
        if fts_query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = conn
            .prepare(
                r#"SELECT m.id, m.category, m.title, m.content, m.task_id, m.tags,
                          m.created_at, m.updated_at, m.reference_count, f.rank
                   FROM memories_fts f
                   JOIN memories m ON m.rowid = f.rowid
                   WHERE memories_fts MATCH ?1
                   ORDER BY f.rank
                   LIMIT ?2"#,
            )
            .map_err(|e| CoreError::Internal(format!("FTS 查询准备失败: {}", e)))?;

        let rows = stmt
            .query_map(params![fts_query, limit as i64], |row| {
                let entry = Self::row_to_entry(row)?;
                let rank: f64 = row.get(9)?;
                Ok(MemorySearchResult { entry, rank })
            })
            .map_err(|e| CoreError::Internal(format!("FTS 查询执行失败: {}", e)))?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| CoreError::Internal(format!("FTS 结果收集失败: {}", e)))?);
        }
        Ok(out)
    }

    /// LIKE 多词兜底查询：任一词命中即进入候选池，后续再按命中数过滤排序。
    fn query_like(
        conn: &Connection,
        terms: &[String],
        limit: usize,
    ) -> CoreResult<Vec<MemorySearchResult>> {
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let mut sql = String::from(
            "SELECT id, category, title, content, task_id, tags, created_at, updated_at, \
             reference_count FROM memories WHERE ",
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::with_capacity(terms.len() + 1);
        for (i, term) in terms.iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            values.push(rusqlite::types::Value::Text(format!(
                "%{}%",
                Self::escape_like(term)
            )));
            let idx = i + 1;
            sql.push_str(&format!(
                "(title LIKE ?{idx} ESCAPE '\\' OR content LIKE ?{idx} ESCAPE '\\' \
                 OR tags LIKE ?{idx} ESCAPE '\\')"
            ));
        }
        sql.push_str(&format!(
            " ORDER BY updated_at DESC LIMIT ?{}",
            terms.len() + 1
        ));
        values.push(rusqlite::types::Value::Integer(limit as i64));

        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| CoreError::Internal(format!("LIKE 查询准备失败: {}", e)))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(values), |row| {
                let entry = Self::row_to_entry(row)?;
                // 占位分数：LIKE 无 BM25，后续按命中词数重新打分。
                Ok(MemorySearchResult { entry, rank: 0.0 })
            })
            .map_err(|e| CoreError::Internal(format!("LIKE 查询执行失败: {}", e)))?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| CoreError::Internal(format!("LIKE 结果收集失败: {}", e)))?);
        }
        Ok(out)
    }

    /// 将 SQLite 行映射为记忆条目（列顺序须与查询一致）
    fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryEntry> {
        let category_str: String = row.get(1)?;
        let tags_str: String = row.get(5)?;
        let created_at_str: String = row.get(6)?;
        let updated_at_str: String = row.get(7)?;
        let tags: Vec<String> = tags_str
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        Ok(MemoryEntry {
            id: row.get(0)?,
            category: MemoryCategory::parse_str(&category_str).unwrap_or(MemoryCategory::Note),
            title: row.get(2)?,
            content: row.get(3)?,
            task_id: row.get(4)?,
            tags,
            created_at: DateTime::parse_from_rfc3339(&created_at_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
            updated_at: DateTime::parse_from_rfc3339(&updated_at_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now()),
            reference_count: row.get(8)?,
        })
    }

    /// 检索词至少需要命中的个数：短查询放宽到 1，长句要求 2
    fn min_matched_terms(term_count: usize) -> usize {
        if term_count <= 6 {
            1
        } else {
            2
        }
    }

    /// 长查询的单命中豁免：命中的是长度 ≥ 4 的实词（或完整中文片段）时，
    /// 仍视为相关。否则「please help me deploy …」这类长英文句会因为只有
    /// 一个实词命中而被误杀。
    fn passes_distinctive_single_hit(
        entry: &MemoryEntry,
        terms: &[String],
        matched: usize,
    ) -> bool {
        if matched != 1 {
            return false;
        }
        let haystack = format!(
            "{}\n{}\n{}",
            entry.title,
            entry.content,
            entry.tags.join(",")
        )
        .to_lowercase();
        terms
            .iter()
            .any(|term| term.chars().count() >= 4 && haystack.contains(term.as_str()))
    }

    /// 统计一段文本命中了多少个检索词（每个词最多计 1 次）
    fn count_term_hits(text: &str, terms: &[String]) -> usize {
        let haystack = text.to_lowercase();
        terms
            .iter()
            .filter(|term| haystack.contains(term.as_str()))
            .count()
    }

    /// 统计一条记忆（标题 + 正文 + 标签）命中了多少个检索词
    fn count_entry_hits(entry: &MemoryEntry, terms: &[String]) -> usize {
        let haystack = format!(
            "{}\n{}\n{}",
            entry.title,
            entry.content,
            entry.tags.join(",")
        )
        .to_lowercase();
        terms
            .iter()
            .filter(|term| haystack.contains(term.as_str()))
            .count()
    }

    /// 转义 LIKE 通配符，避免用户输入 `%`/`_` 变成全表匹配
    fn escape_like(term: &str) -> String {
        term.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    }

    /// 从自然语言查询中抽取检索词。
    ///
    /// - 拉丁文/数字：按非字母数字边界切词，保留长度 ≥ 1 的词；
    /// - CJK：连续汉字构成一个 run。unicode61 会把整段中文当成**一个 token**，
    ///   因此补充相邻二元组（bigram），让长中文句子也能命中记忆中的片段；
    /// - 去重后最多保留 [`MAX_SEARCH_TERMS`] 个词，长句按位置均匀采样。
    fn extract_search_terms(query: &str) -> Vec<String> {
        let mut terms: Vec<String> = Vec::new();
        let mut run = String::new();
        let mut run_is_cjk = false;

        fn flush(run: &mut String, run_is_cjk: bool, terms: &mut Vec<String>) {
            if run.is_empty() {
                return;
            }
            let chars: Vec<char> = run.chars().collect();
            if run_is_cjk {
                // 整段保留（LIKE 精确短语），并补充相邻二元组（片段召回）
                terms.push(run.clone());
                if chars.len() >= 2 {
                    for window in chars.windows(2) {
                        terms.push(window.iter().collect());
                    }
                }
            } else {
                terms.push(run.to_lowercase());
            }
            run.clear();
        }

        for ch in query.chars() {
            let cjk = Self::is_cjk_letter(ch) || Self::is_cjk_char(ch) && ch.is_alphanumeric();
            let word = ch.is_alphanumeric() || ch == '_';
            if !word {
                flush(&mut run, run_is_cjk, &mut terms);
                run_is_cjk = false;
                continue;
            }
            if !run.is_empty() && cjk != run_is_cjk {
                flush(&mut run, run_is_cjk, &mut terms);
            }
            run_is_cjk = cjk;
            run.push(ch);
        }
        flush(&mut run, run_is_cjk, &mut terms);

        // 去重并保持顺序
        let mut seen = std::collections::HashSet::new();
        terms.retain(|t| !t.is_empty() && seen.insert(t.clone()));

        // 丢弃「长查询里的单字符拉丁词」：`don't` 会被切成 `don` + `t`，
        // 缩写、冠词、标点残留也会留下 `a` / `I`。这些单字符经 LIKE 几乎
        // 命中任何记忆，是长句召回噪声的主要来源。纯单字符查询（如搜 `R`）
        // 仍保留，避免用户明确检索单个标识符时零召回。
        // v1.0.507：中文单字**不**丢——「查 bug」里的「查」是实词，unicode61
        // 又不切分 CJK，丢掉它会让长中文查询少一个命中词而漏召回。
        if terms.iter().any(|t| t.chars().count() > 1) {
            terms.retain(|t| t.chars().count() > 1 || t.chars().any(Self::is_cjk_letter));
        }

        // 长消息均匀采样，避免只取句首而漏掉后半句的关键词
        if terms.len() > MAX_SEARCH_TERMS {
            let step = terms.len() as f64 / MAX_SEARCH_TERMS as f64;
            terms = (0..MAX_SEARCH_TERMS)
                .map(|i| terms[(i as f64 * step) as usize].clone())
                .collect();
        }
        terms
    }

    /// 判断字符是否属于 CJK 文字（不含 CJK 标点，避免标点混进检索词）
    fn is_cjk_letter(c: char) -> bool {
        let code = c as u32;
        (0x4E00..=0x9FFF).contains(&code)
            || (0x3400..=0x4DBF).contains(&code)
            || (0xF900..=0xFAFF).contains(&code)
            || (0x3040..=0x309F).contains(&code)
            || (0x30A0..=0x30FF).contains(&code)
            || (0xAC00..=0xD7AF).contains(&code)
    }

    /// R13-F18: 重建 FTS5 全文索引。
    ///
    /// 当触发器因外部修改、磁盘错误等原因导致 FTS5 索引与主表不一致时，
    /// 调用此方法可强制重建索引。内部执行 `INSERT INTO memories_fts(memories_fts) VALUES('rebuild')`。
    pub fn rebuild_fts_index(&self) -> CoreResult<()> {
        // R12-F14: Mutex poisoned 时强制恢复
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        conn.execute(
            "INSERT INTO memories_fts(memories_fts) VALUES('rebuild')",
            [],
        )
        .map_err(|e| CoreError::Internal(format!("重建 FTS5 索引失败: {}", e)))?;
        info!("FTS5 全文索引已重建");
        Ok(())
    }

    /// 按类别列出记忆
    pub fn list_by_category(
        &self,
        category: MemoryCategory,
        limit: usize,
    ) -> CoreResult<Vec<MemoryEntry>> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let mut stmt = conn
            .prepare(
                r#"SELECT id, category, title, content, task_id, tags, created_at, updated_at, reference_count
                   FROM memories
                   WHERE category = ?1
                   ORDER BY updated_at DESC, created_at DESC
                   LIMIT ?2"#,
            )
            .map_err(|e| CoreError::Internal(format!("查询准备失败: {}", e)))?;

        let entries = stmt
            .query_map(params![category.as_str(), limit as i64], |row| {
                Self::row_to_entry(row)
            })
            .map_err(|e| CoreError::Internal(format!("查询执行失败: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Internal(format!("结果收集失败: {}", e)))?;

        Ok(entries)
    }

    /// 列出全部类别记忆（按更新时间倒序，单次查询）
    ///
    /// 旧实现按类别逐个查询再拼接，导致面板「全部」视图按类别分组而非按时间
    /// 排序，且每类各限 500 条会放大查询次数。此处改为单条 SQL 全局排序。
    pub fn list_all(&self, limit: usize) -> CoreResult<Vec<MemoryEntry>> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let mut stmt = conn
            .prepare(
                r#"SELECT id, category, title, content, task_id, tags, created_at, updated_at, reference_count
                   FROM memories
                   ORDER BY updated_at DESC, created_at DESC
                   LIMIT ?1"#,
            )
            .map_err(|e| CoreError::Internal(format!("查询准备失败: {}", e)))?;

        let entries = stmt
            .query_map(params![limit as i64], Self::row_to_entry)
            .map_err(|e| CoreError::Internal(format!("查询执行失败: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Internal(format!("结果收集失败: {}", e)))?;

        Ok(entries)
    }

    /// 列出指定任务的所有进度记录
    pub fn list_task_progress(&self, task_id: &str) -> CoreResult<Vec<MemoryEntry>> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let mut stmt = conn
            .prepare(
                r#"SELECT id, category, title, content, task_id, tags, created_at, updated_at, reference_count
                   FROM memories
                   WHERE task_id = ?1 AND category = 'task_progress'
                   ORDER BY created_at ASC"#,
            )
            .map_err(|e| CoreError::Internal(format!("查询准备失败: {}", e)))?;

        let entries = stmt
            .query_map(params![task_id], Self::row_to_entry)
            .map_err(|e| CoreError::Internal(format!("查询执行失败: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Internal(format!("结果收集失败: {}", e)))?;

        Ok(entries)
    }

    /// 增加引用计数（衡量重要性）
    pub fn increment_reference(&self, id: &str) -> CoreResult<()> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        conn.execute(
            "UPDATE memories SET reference_count = reference_count + 1 WHERE id = ?1",
            params![id],
        )
        .map_err(|e| CoreError::Internal(format!("更新引用计数失败: {}", e)))?;
        Ok(())
    }

    /// 获取总数
    pub fn count(&self) -> CoreResult<usize> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))
            .map_err(|e| CoreError::Internal(format!("查询总数失败: {}", e)))?;
        Ok(count as usize)
    }

    /// 注入到 Prompt 的记忆摘要
    ///
    /// 根据查询检索相关记忆，返回紧凑的字符串形式。
    ///
    /// 等价于 `inject_context_budgeted(query, max_entries, 1500)`（默认预算）。
    pub fn inject_context(&self, query: &str, max_entries: usize) -> CoreResult<String> {
        self.inject_context_budgeted(query, max_entries, 1500)
    }

    /// 注入到 Prompt 的记忆摘要（带字符预算）
    ///
    /// 按 rank 从高到低装填，所有条目行合计不超过 `budget_chars` 个字符；
    /// 单条内容装不下剩余预算时截断并标注「…[截断]」，预算耗尽即停止。
    /// 零命中返回空字符串（不做"最近记忆"兜底，避免跨任务串味）。
    pub fn inject_context_budgeted(
        &self,
        query: &str,
        max_entries: usize,
        budget_chars: usize,
    ) -> CoreResult<String> {
        let results = self.search(query, max_entries)?;
        if results.is_empty() {
            // 无相关匹配时不注入任何内容。
            // 原实现曾在无匹配时兜底注入"最近的项目记忆"，但当查询与当前任务无关时，
            // 兜底注入会把旧任务（如数小时前的 readme 修改）的总结带进当前任务上下文，
            // 压缩后模型误把旧总结当成当前任务的最终总结输出——这是错误的"兜底总结"思维，予以移除。
            return Ok(String::new());
        }

        let marker = "…[截断]";
        let mut parts = vec!["[持久记忆-相关]".to_string()];
        let mut used: usize = parts[0].chars().count() + 1; // 含换行
        let mut included = Vec::new();

        for r in results.iter().take(max_entries) {
            let prefix = format!(
                "- [{}] {} ({}): ",
                r.entry.category.as_str(),
                r.entry.title,
                r.entry.age_label()
            );
            let prefix_len = prefix.chars().count();
            // 至少保留 24 个字符给内容（+截断标记），否则停止装填
            let min_room = prefix_len + 24;
            if used + min_room > budget_chars {
                break;
            }
            let remaining = budget_chars.saturating_sub(used + prefix_len);
            let full_content = r.entry.content.trim();
            let full_len = full_content.chars().count();

            let (line_content, truncated) = if full_len <= remaining {
                (full_content.to_string(), false)
            } else {
                let keep = remaining.saturating_sub(marker.chars().count()).max(8);
                let head: String = full_content.chars().take(keep).collect();
                (format!("{}{}", head, marker), true)
            };

            let line = format!("{}{}", prefix, line_content);
            used += line.chars().count() + 1;
            parts.push(line);
            included.push((r.entry.id.clone(), truncated));
        }

        // 引用计数只统计实际注入的条目。这里是只读检索路径，引用计数只是统计副产物：
        // 记忆库只读挂载 / 磁盘满 / SQLITE_BUSY 时不能让它把整次检索拖成 Err——
        // 否则本轮记忆注入直接归零（调用方 Err(e) => None）。降级为 best-effort。
        for (id, _) in &included {
            if let Err(e) = self.increment_reference(id) {
                debug!("更新记忆引用计数失败（不影响本次注入）: {}", e);
            }
        }
        Ok(parts.join("\n"))
    }

    /// 任务正常完成后的自动沉淀入口。
    ///
    /// 复用调用方已生成的任务摘要（**不额外触发 LLM**），裁剪为 ≤500 字后写入
    /// Decision 类记忆（MEMORY.md + FTS 索引）。标题取摘要首行/前 30 字，
    /// 对标题做 normalize 后哈希作为指纹，24 小时内同指纹去重。
    ///
    /// 返回 `true` 表示本次确实写入；`false` 表示空摘要或命中 24h 去重。
    pub fn auto_capture_decision(&self, summary: &str) -> CoreResult<bool> {
        let summary = summary.trim();
        if summary.is_empty() {
            return Ok(false);
        }

        // 标题：首行，≤30 字
        let first_line = summary.lines().map(str::trim).find(|l| !l.is_empty());
        let Some(first_line) = first_line else {
            return Ok(false);
        };
        let title: String = first_line.chars().take(30).collect();

        // 指纹：normalize（小写/折叠空白/截 30 字）后哈希
        let normalized: String = {
            let collapsed = title.to_lowercase();
            let collapsed: String = collapsed.split_whitespace().collect::<Vec<_>>().join(" ");
            collapsed.chars().take(30).collect()
        };
        let fp = fingerprint_hex(&normalized);
        let fp_tag = format!("fp:{}", fp);

        // 24h 去重
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let cutoff = (Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
        let like = format!("%{}%", fp_tag);
        let exists: bool = conn
            .query_row(
                "SELECT 1 FROM memories WHERE category = 'decision' \
                 AND tags LIKE ?1 AND created_at >= ?2 LIMIT 1",
                params![like, cutoff],
                |_| Ok(()),
            )
            .optional()
            .map_err(|e| CoreError::Internal(format!("自动沉淀去重查询失败: {}", e)))?
            .is_some();
        drop(conn);
        if exists {
            debug!("任务摘要命中 24h 自动沉淀去重（fp={}），跳过", fp);
            return Ok(false);
        }

        // 内容 ≤500 字（按字符截断）
        let content: String = summary.chars().take(500).collect();
        let entry = MemoryEntry::decision(title, content)
            .with_tags(vec!["auto_capture".to_string(), fp_tag]);
        self.add(entry)?;
        info!("任务摘要已自动沉淀为决策记忆（fp={}）", fp);
        Ok(true)
    }

    /// 从 Markdown 文件反向同步到 SQLite（导入 / 更新，不删除）。
    ///
    /// 设计文档承诺「Markdown 是人类可读可编辑的权威层」，但此前只有
    /// SQLite → Markdown 的单向同步：手工编辑 `MEMORY.md` / `notes.md` 后
    /// 面板与检索都看不到。此方法读取全部已知 Markdown 文件，把章节解析
    /// 回 [`MemoryEntry`] 并 upsert 进 SQLite（FTS 触发器随之更新）。
    ///
    /// 约定：
    /// - 章节以 `### ` 开头；`{{id:...}}` 标记用于幂等匹配；
    /// - 缺少 id 的手工章节会分配新 id 并回写文件头，避免每次同步重复导入；
    /// - 只做新增/更新，不从 SQLite 删除（防止误删/半截文件导致记忆丢失）。
    pub fn sync_from_markdown(&self) -> CoreResult<MemorySyncStats> {
        let mut stats = MemorySyncStats::default();
        if self.storage_dir.as_os_str().is_empty() {
            return Ok(stats);
        }
        // 整个同步过程（读文件 → upsert SQLite → 回写 id）持锁，避免与并发的
        // add/update 的 Markdown 读改写交错，导致刚写入的章节被覆盖。
        let _guard = self.lock_markdown();

        let mut files: Vec<(PathBuf, MemoryCategory, Option<String>)> = vec![
            (
                self.storage_dir.join("MEMORY.md"),
                MemoryCategory::Project,
                None,
            ),
            (
                self.storage_dir.join("checkpoint.md"),
                MemoryCategory::Checkpoint,
                None,
            ),
            (
                self.storage_dir.join("notes.md"),
                MemoryCategory::Note,
                None,
            ),
        ];

        let tasks_dir = self.storage_dir.join("tasks");
        if let Ok(entries) = std::fs::read_dir(&tasks_dir) {
            let mut task_dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            task_dirs.sort();
            for dir in task_dirs {
                let Some(task_id) = dir.file_name().map(|s| s.to_string_lossy().to_string()) else {
                    continue;
                };
                if Self::validate_single_component(&task_id).is_err() {
                    stats.skipped += 1;
                    continue;
                }
                files.push((
                    dir.join("progress.md"),
                    MemoryCategory::TaskProgress,
                    Some(task_id),
                ));
            }
        }

        for (path, default_category, task_id) in files {
            if !path.exists() {
                continue;
            }
            stats.scanned_files += 1;
            let sections = match Self::read_markdown_sections(&path) {
                Ok(sections) => sections,
                Err(e) => {
                    warn!("读取 Markdown 记忆文件失败 {}: {}", path.display(), e);
                    stats.skipped += 1;
                    continue;
                }
            };

            let mut rewritten = Vec::with_capacity(sections.len());
            let mut rewrite_needed = false;
            for section in sections {
                match Self::parse_markdown_section(&section, default_category, task_id.as_deref()) {
                    Some(parsed) => {
                        match self.upsert_markdown_entry(&parsed.entry)? {
                            MarkdownUpsert::Imported => stats.imported += 1,
                            MarkdownUpsert::Updated => stats.updated += 1,
                            MarkdownUpsert::Unchanged => stats.unchanged += 1,
                        }
                        if !parsed.had_id {
                            rewrite_needed = true;
                        }
                        rewritten.push(parsed.section);
                    }
                    None => {
                        stats.skipped += 1;
                        rewritten.push(section);
                    }
                }
            }

            if rewrite_needed {
                if let Err(e) = Self::write_markdown_sections(
                    &path,
                    Self::markdown_title_line(default_category),
                    &rewritten,
                ) {
                    warn!("回写 Markdown 记忆文件失败 {}: {}", path.display(), e);
                }
            }
        }

        if stats.imported > 0 || stats.updated > 0 {
            info!(
                "Markdown → SQLite 记忆同步完成: 新增 {}，更新 {}，未变 {}，跳过 {}",
                stats.imported, stats.updated, stats.unchanged, stats.skipped
            );
        }
        Ok(stats)
    }

    /// 判断章节是否是「同类别 + 同标题、但 `{{id:...}}` 标记已被手工删掉」的那一条。
    ///
    /// 用于 marker 定位失效时的兜底：手工编辑 Markdown 时最容易被删掉的就是
    /// 行尾的 `{{id:...}}`。若只认 marker，同一条记忆会在文件里长出第二个章节
    /// （更新时追加），删除时也留下孤儿章节被反向同步「复活」。
    fn section_matches_idless(section: &str, category: MemoryCategory, title: &str) -> bool {
        if title.is_empty() || section.contains("{{id:") {
            return false;
        }
        match Self::parse_markdown_section(section, category, None) {
            Some(parsed) => parsed.entry.category == category && parsed.entry.title == title,
            None => false,
        }
    }

    /// 解析单个 Markdown 章节
    fn parse_markdown_section(
        section: &str,
        default_category: MemoryCategory,
        task_id: Option<&str>,
    ) -> Option<ParsedMarkdownEntry> {
        let mut lines = section.lines();
        let first = lines.next()?.trim_end();
        let header = first.strip_prefix("### ")?.trim();
        if header.is_empty() {
            return None;
        }

        // 提取 `{{id:...}}` 标记（标记可位于标题行任意位置）
        let mut had_id = false;
        let header_without_id = match header.rfind("{{id:") {
            Some(start) => {
                let tail = &header[start + 5..];
                match tail.find("}}") {
                    Some(end) => {
                        let id = tail[..end].trim();
                        had_id = !id.is_empty();
                        let after = tail[end + 2..].trim();
                        if after.is_empty() {
                            header[..start].trim_end().to_string()
                        } else {
                            format!("{} {}", header[..start].trim_end(), after)
                        }
                    }
                    None => header.to_string(),
                }
            }
            None => header.to_string(),
        };
        let id = if had_id {
            let start = header.rfind("{{id:").unwrap();
            let tail = &header[start + 5..];
            tail.find("}}").map(|end| tail[..end].trim().to_string())
        } else {
            None
        };

        // 类别与标题：`[category] title`；手工章节可省略类别前缀
        let (category, title) = match header_without_id.strip_prefix('[') {
            Some(rest) => match rest.find(']') {
                Some(end) => {
                    let category =
                        MemoryCategory::parse_str(rest[..end].trim()).unwrap_or(default_category);
                    (category, rest[end + 1..].trim().to_string())
                }
                None => (default_category, header_without_id.trim().to_string()),
            },
            None => (default_category, header_without_id.trim().to_string()),
        };

        // 正文 + 尾部元信息行 `_创建: ... | 更新: ... | 标签: ..._`
        let body: Vec<&str> = lines.collect();
        let mut content_lines: Vec<&str> = body.clone();
        let mut created_at = Utc::now();
        let mut updated_at = created_at;
        let mut tags: Vec<String> = Vec::new();
        if let Some(idx) = content_lines.iter().rposition(|l| !l.trim().is_empty()) {
            let footer = content_lines[idx].trim();
            let looks_like_footer = footer.starts_with("_创建") && footer.ends_with('_');
            if looks_like_footer {
                let inner = footer.trim_matches('_').trim();
                for part in inner.split('|') {
                    let part = part.trim();
                    if let Some((key, value)) =
                        part.split_once(':').or_else(|| part.split_once('：'))
                    {
                        match key.trim() {
                            "创建" => {
                                if let Some(dt) = Self::parse_markdown_datetime(value.trim()) {
                                    created_at = dt;
                                }
                            }
                            "更新" => {
                                if let Some(dt) = Self::parse_markdown_datetime(value.trim()) {
                                    updated_at = dt;
                                }
                            }
                            "标签" => {
                                // 写入端在无标签时写「无」以保持可读性；解析时
                                // 必须还原为空，否则每次同步都会给条目凭空加上
                                // 一个 `无` 标签（且覆盖原空标签）。
                                let raw = value.trim();
                                if !raw.is_empty()
                                    && raw != "无"
                                    && !raw.eq_ignore_ascii_case("none")
                                {
                                    tags = Self::normalize_tags(vec![raw.to_string()]);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                content_lines.truncate(idx);
            }
        }

        let content = content_lines.join("\n").trim().to_string();
        if title.is_empty() && content.is_empty() {
            return None;
        }
        let title = if title.is_empty() {
            content
                .lines()
                .next()
                .unwrap_or("记忆")
                .chars()
                .take(60)
                .collect()
        } else {
            title
        };
        let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let entry = MemoryEntry {
            id,
            category,
            title,
            content,
            task_id: task_id.map(str::to_string),
            tags,
            created_at,
            updated_at,
            reference_count: 0,
        };

        // 回写用章节：章节标题规范化并补上 id 标记；正文/尾部元信息原样保留
        let mut normalized = format!(
            "### [{}] {} {{{{id:{}}}}}",
            entry.category.as_str(),
            entry.title,
            entry.id
        );
        for line in &body {
            normalized.push('\n');
            normalized.push_str(line);
        }

        Some(ParsedMarkdownEntry {
            entry,
            had_id,
            section: normalized.trim_end().to_string(),
        })
    }

    /// 把 Markdown 章节 upsert 进 SQLite（保留原 reference_count/created_at）
    fn upsert_markdown_entry(&self, entry: &MemoryEntry) -> CoreResult<MarkdownUpsert> {
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });

        type ExistingRow = (String, String, String, Option<String>, String);
        let existing: Option<ExistingRow> = match conn.query_row(
            "SELECT category, title, content, task_id, tags FROM memories WHERE id = ?1",
            params![entry.id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        ) {
            Ok(row) => Some(row),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => {
                return Err(CoreError::Internal(format!(
                    "同步时查询记忆条目失败: {}",
                    e
                )))
            }
        };

        let tags_str = entry.tags.join(",");
        match existing {
            Some((category, title, content, task_id, tags)) => {
                let unchanged = category == entry.category.as_str()
                    && title == entry.title
                    && content == entry.content
                    && task_id == entry.task_id
                    && tags == tags_str;
                if unchanged {
                    return Ok(MarkdownUpsert::Unchanged);
                }
                conn.execute(
                    "UPDATE memories SET category = ?1, title = ?2, content = ?3, \
                     task_id = ?4, tags = ?5, updated_at = ?6 WHERE id = ?7",
                    params![
                        entry.category.as_str(),
                        entry.title,
                        entry.content,
                        entry.task_id,
                        tags_str,
                        // 手工编辑通常不会更新尾部时间戳；用同步时刻作为
                        // 实际修改时间，避免编辑后的条目仍按旧时间排序。
                        Utc::now().to_rfc3339(),
                        entry.id,
                    ],
                )
                .map_err(|e| CoreError::Internal(format!("同步更新记忆失败: {}", e)))?;
                Ok(MarkdownUpsert::Updated)
            }
            None => {
                conn.execute(
                    r#"INSERT INTO memories
                       (id, category, title, content, task_id, tags, created_at, updated_at, reference_count)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)"#,
                    params![
                        entry.id,
                        entry.category.as_str(),
                        entry.title,
                        entry.content,
                        entry.task_id,
                        tags_str,
                        entry.created_at.to_rfc3339(),
                        entry.updated_at.to_rfc3339(),
                    ],
                )
                .map_err(|e| CoreError::Internal(format!("同步导入记忆失败: {}", e)))?;
                Ok(MarkdownUpsert::Imported)
            }
        }
    }

    /// 解析 Markdown 中 `_创建: 2026-01-01 12:00 ..._` 的时间（按 UTC 处理）
    fn parse_markdown_datetime(value: &str) -> Option<DateTime<Utc>> {
        chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M")
            .ok()
            .map(|dt| dt.and_utc())
    }

    /// 统一标签：支持中英文逗号/分号分隔、去空、去重
    fn normalize_tags(tags: Vec<String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for tag in tags {
            for part in tag.split([',', '，', ';', '；']) {
                let part = part.trim();
                if !part.is_empty() && !out.iter().any(|existing| existing == part) {
                    out.push(part.to_string());
                }
            }
        }
        out
    }

    /// Markdown 文件头（Decision 与 Project 共用 MEMORY.md，必须返回同一种头）
    fn markdown_title_line(category: MemoryCategory) -> &'static str {
        match category {
            MemoryCategory::Project | MemoryCategory::Decision => {
                "# 项目记忆（MEMORY.md）\n\n> 持久项目知识、规则、架构决策。可手动编辑。\n"
            }
            MemoryCategory::Checkpoint => "# 会话检查点\n\n> 自动维护的会话状态快照。\n",
            MemoryCategory::Note => "# 临时笔记\n\n> 临时记录区。\n",
            MemoryCategory::TaskProgress => "# 任务进度\n\n> 每个任务的进度日志。\n",
        }
    }

    /// 写回 Markdown 文件（统一章节间空行格式）
    fn write_markdown_sections(
        path: &Path,
        title_line: &str,
        sections: &[String],
    ) -> CoreResult<()> {
        let mut content = title_line.to_string();
        for section in sections {
            content.push_str(section.trim_end());
            content.push_str("\n\n");
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(CoreError::IoError)?;
        }
        std::fs::write(path, &content).map_err(CoreError::IoError)?;
        Ok(())
    }

    /// 获取 Markdown 读改写锁（Mutex 中毒时强制恢复，与 SQLite 连接一致）
    fn lock_markdown(&self) -> std::sync::MutexGuard<'_, ()> {
        self.markdown_lock.lock().unwrap_or_else(|e| {
            tracing::warn!("Markdown 记忆锁中毒，强制恢复: {}", e);
            e.into_inner()
        })
    }

    /// 同步单条记忆到对应的 Markdown 文件
    fn sync_entry_to_markdown(&self, entry: &MemoryEntry) -> CoreResult<()> {
        // Bug Critical 修复：内存模式（storage_dir 为空）跳过 Markdown 持久化，
        // 仅依赖 SQLite 内存表（数据仅进程生命周期内有效）
        if self.storage_dir.as_os_str().is_empty() {
            return Ok(());
        }
        let _guard = self.lock_markdown();
        let md_path = self.markdown_path_for(entry)?;
        let mut existing = match Self::read_markdown_sections(&md_path) {
            Ok(sections) => sections,
            Err(e) => {
                tracing::warn!(
                    "读取 Markdown 记忆文件 {} 失败，跳过同步以避免数据丢失: {}",
                    md_path.display(),
                    e
                );
                return Ok(());
            }
        };

        // 用 id 作为唯一标识，更新或新增
        let header = format!(
            "### [{}] {} {{{{id:{}}}}}",
            entry.category.as_str(),
            entry.title,
            entry.id
        );
        let body = format!(
            "{}\n\n{}\n\n_创建: {} | 更新: {} | 标签: {}_\n",
            header,
            entry.content.trim(),
            entry.created_at.format("%Y-%m-%d %H:%M"),
            entry.updated_at.format("%Y-%m-%d %H:%M"),
            if entry.tags.is_empty() {
                "无".to_string()
            } else {
                entry.tags.join(", ")
            }
        );

        // 简单策略：找到已有 section 替换；否则追加
        let marker = format!("{{{{id:{}}}}}", entry.id);
        let mut replaced = false;
        for (i, section) in existing.iter().enumerate() {
            if section.contains(&marker) {
                existing[i] = body.trim_end().to_string();
                replaced = true;
                break;
            }
        }
        // v1.0.507 兜底：marker 被手工删掉时，同类别同标题的无标记章节仍是
        // 同一条记忆——就地替换而不是追加。否则文件里会并存两个章节，且下次
        // `sync_from_markdown` 会把无标记那个当成新条目再 INSERT 一份。
        if !replaced {
            if let Some(i) = existing
                .iter()
                .position(|s| Self::section_matches_idless(s, entry.category, &entry.title))
            {
                existing[i] = body.trim_end().to_string();
                replaced = true;
            }
        }
        if !replaced {
            existing.push(body.trim_end().to_string());
        }

        // 写回文件（文件头按**文件**而非条目类别决定，避免同一 MEMORY.md
        // 在写入 decision 后被改成「关键决策」标题）
        let title_line = Self::markdown_title_line(entry.category);
        Self::write_markdown_sections(&md_path, title_line, &existing)
    }

    /// 计算条目对应的 Markdown 文件路径
    fn markdown_path_for(&self, entry: &MemoryEntry) -> CoreResult<PathBuf> {
        Ok(match entry.category {
            MemoryCategory::TaskProgress => {
                let task_id = entry
                    .task_id
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string());
                // R11-F1: 校验 task_id 防止路径遍历（Agent/LLM 可传入恶意 task_id 如 "../../etc/passwd"）
                Self::validate_single_component(&task_id)?;
                self.storage_dir
                    .join("tasks")
                    .join(&task_id)
                    .join("progress.md")
            }
            MemoryCategory::Project | MemoryCategory::Decision => {
                self.storage_dir.join("MEMORY.md")
            }
            MemoryCategory::Checkpoint => self.storage_dir.join("checkpoint.md"),
            MemoryCategory::Note => self.storage_dir.join("notes.md"),
        })
    }

    /// 校验字符串为单一路径组件（不含分隔符、..、空字节），防止路径遍历
    fn validate_single_component(s: &str) -> CoreResult<()> {
        if s.is_empty()
            || s.contains('/')
            || s.contains('\\')
            || s.contains("..")
            || s.contains('\0')
            || s.contains(std::path::MAIN_SEPARATOR)
        {
            return Err(CoreError::Internal(format!(
                "非法路径组件（含分隔符/遍历/空字节）: {:?}",
                s
            )));
        }
        Ok(())
    }

    /// 读取 Markdown 文件中的章节（按 ### 分割）
    fn read_markdown_sections(path: &Path) -> CoreResult<Vec<String>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let content = std::fs::read_to_string(path).map_err(CoreError::IoError)?;
        let mut sections = Vec::new();
        let mut current = String::new();
        for line in content.lines() {
            if line.starts_with("### ") {
                if !current.is_empty() {
                    sections.push(current.trim_end().to_string());
                }
                current = line.to_string();
                current.push('\n');
            } else if current.is_empty() && (line.starts_with("# ") || line.starts_with("> ")) {
                // R13-PM-001 修复：原实现无条件跳过 `# `/`> ` 起始行，导致章节正文内
                // 的引用块/子标题行被误当作文件头丢弃，Markdown→SQLite→Markdown 往返丢正文。
                // 改为仅在尚未进入任何章节（文件头区）时跳过，进入章节后正常保留。
                continue;
            } else if !current.is_empty() || !line.trim().is_empty() {
                current.push_str(line);
                current.push('\n');
            }
        }
        if !current.is_empty() {
            sections.push(current.trim_end().to_string());
        }
        Ok(sections)
    }

    /// 构建 FTS5 严格查询（所有词都必须命中）
    ///
    /// 按空白/标点切词，每个 token 加 `*` 前缀匹配；CJK 连续文本仍是一个
    /// token（unicode61 的行为），中段命中由 LIKE 兜底负责。
    fn build_fts_query(query: &str) -> String {
        let mut tokens: Vec<String> = Vec::new();
        let mut run = String::new();
        for ch in query.chars() {
            if ch.is_alphanumeric() || ch == '_' {
                run.push(ch);
            } else if !run.is_empty() {
                tokens.push(run.clone());
                run.clear();
            }
        }
        if !run.is_empty() {
            tokens.push(run);
        }
        tokens
            .iter()
            .filter(|s| !s.is_empty())
            // 用引号包住每个 token：否则 `AND` / `OR` / `NOT` / `NEAR`
            // 会被 FTS5 当成布尔运算符，`AND*` 直接触发语法错误。
            // token 只含字母数字/下划线，无需转义双引号。
            .map(|s| format!("\"{}\"*", s))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// 构建 FTS5 宽松查询（任一词命中即可）
    fn build_fts_or_query(terms: &[String]) -> String {
        let mut seen = std::collections::HashSet::new();
        let mut tokens: Vec<String> = Vec::new();
        for term in terms {
            let cleaned: String = term
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let cleaned = cleaned.trim_matches('_').to_string();
            if cleaned.is_empty() || !seen.insert(cleaned.clone()) {
                continue;
            }
            // 引号包裹，避免布尔运算符/保留字被 FTS5 解析（同 build_fts_query）。
            tokens.push(format!("\"{}\"*", cleaned));
        }
        tokens.join(" OR ")
    }

    /// 截断字符串（按字符计数，避免中文字节截断问题）
    #[cfg(test)]
    fn truncate(s: &str, max_chars: usize) -> String {
        let chars: Vec<char> = s.chars().collect();
        if chars.len() <= max_chars {
            return s.to_string();
        }
        let truncated: String = chars.iter().take(max_chars).collect();
        format!("{}...", truncated)
    }

    /// 判断字符是否为 CJK 字符（中文、日文、韩文）
    fn is_cjk_char(c: char) -> bool {
        let code = c as u32;
        // CJK 统一表意文字（常用汉字）
        (0x4E00..=0x9FFF).contains(&code)
        // CJK 扩展 A
        || (0x3400..=0x4DBF).contains(&code)
        // CJK 兼容表意文字
        || (0xF900..=0xFAFF).contains(&code)
        // 日文平假名
        || (0x3040..=0x309F).contains(&code)
        // 日文片假名
        || (0x30A0..=0x30FF).contains(&code)
        // 韩文谚文音节
        || (0xAC00..=0xD7AF).contains(&code)
        // 全角标点
        || (0x3000..=0x303F).contains(&code)
    }

    /// 获取存储目录
    pub fn storage_dir(&self) -> &Path {
        &self.storage_dir
    }
}

/// 计算标题指纹（normalize 后的 64 位十六进制哈希），用于自动沉淀 24h 去重
fn fingerprint_hex(s: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

impl MemoryEntry {
    /// 记忆年龄短标签：随条目一起显示，便于判断旧结论是否已经过时
    pub fn age_label(&self) -> String {
        let days = (Utc::now() - self.updated_at).num_days();
        if days <= 0 {
            "今天".to_string()
        } else {
            format!("{days}天前")
        }
    }

    /// 创建一条新的项目记忆（便捷构造器）
    pub fn project(title: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            category: MemoryCategory::Project,
            title: title.into(),
            content: content.into(),
            task_id: None,
            tags: Vec::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            reference_count: 0,
        }
    }

    /// 创建一条新的检查点记忆
    pub fn checkpoint(title: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            category: MemoryCategory::Checkpoint,
            title: title.into(),
            content: content.into(),
            task_id: None,
            tags: Vec::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            reference_count: 0,
        }
    }

    /// 创建一条新的笔记
    pub fn note(title: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            category: MemoryCategory::Note,
            title: title.into(),
            content: content.into(),
            task_id: None,
            tags: Vec::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            reference_count: 0,
        }
    }

    /// 创建一条新的任务进度
    pub fn task_progress(
        task_id: impl Into<String>,
        title: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            id: String::new(),
            category: MemoryCategory::TaskProgress,
            title: title.into(),
            content: content.into(),
            task_id: Some(task_id.into()),
            tags: Vec::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            reference_count: 0,
        }
    }

    /// 创建一条新的决策
    pub fn decision(title: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            category: MemoryCategory::Decision,
            title: title.into(),
            content: content.into(),
            task_id: None,
            tags: Vec::new(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            reference_count: 0,
        }
    }

    /// 设置标签
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_test_store() -> (TempDir, PersistentMemoryStore) {
        let temp_dir = TempDir::new().unwrap();
        let store = PersistentMemoryStore::open(temp_dir.path()).unwrap();
        (temp_dir, store)
    }

    #[test]
    fn test_memory_age_label() {
        let mut entry = MemoryEntry::project("t", "c");
        assert_eq!(entry.age_label(), "今天");

        entry.updated_at = Utc::now() - chrono::Duration::days(3);
        assert_eq!(entry.age_label(), "3天前");

        // 时钟回拨/未来时间按今天处理，不输出负数
        entry.updated_at = Utc::now() + chrono::Duration::days(2);
        assert_eq!(entry.age_label(), "今天");
    }

    #[test]
    fn test_open_creates_db_and_dirs() {
        let (temp_dir, store) = create_test_store();
        assert!(temp_dir.path().join("memory.db").exists());
        assert!(temp_dir.path().join("tasks").exists());
        assert!(store.storage_dir().exists());
    }

    #[test]
    fn test_add_and_count() {
        let (_tmp, store) = create_test_store();
        assert_eq!(store.count().unwrap(), 0);

        store
            .add(MemoryEntry::project("测试项目", "这是一个测试项目"))
            .unwrap();
        assert_eq!(store.count().unwrap(), 1);

        store.add(MemoryEntry::note("笔记1", "临时记录")).unwrap();
        assert_eq!(store.count().unwrap(), 2);
    }

    #[test]
    fn test_search_english() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project(
                "Rust project",
                "Using tokio async runtime",
            ))
            .unwrap();
        store
            .add(MemoryEntry::note(
                "Python note",
                "List comprehension is powerful",
            ))
            .unwrap();

        let results = store.search("tokio", 10).unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].entry.title, "Rust project");

        let results = store.search("python", 10).unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].entry.title, "Python note");
    }

    #[test]
    fn test_search_chinese() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project(
                "中文项目",
                "采用分层架构，使用 PostgreSQL 数据库",
            ))
            .unwrap();
        store
            .add(MemoryEntry::note("笔记", "调试 async 死锁问题"))
            .unwrap();

        let results = store.search("架构", 10).unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].entry.title, "中文项目");

        let results = store.search("PostgreSQL", 10).unwrap();
        assert!(!results.is_empty());
    }

    #[test]
    fn test_search_prefix() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project(
                "async lib",
                "asynchronous programming",
            ))
            .unwrap();

        // 前缀匹配
        let results = store.search("async", 10).unwrap();
        assert!(!results.is_empty());
    }

    #[test]
    fn test_search_empty_query() {
        let (_tmp, store) = create_test_store();
        store.add(MemoryEntry::project("test", "content")).unwrap();

        let results = store.search("", 10).unwrap();
        assert!(results.is_empty());

        let results = store.search("   ", 10).unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_list_by_category() {
        let (_tmp, store) = create_test_store();
        store.add(MemoryEntry::project("项目1", "内容1")).unwrap();
        store.add(MemoryEntry::project("项目2", "内容2")).unwrap();
        store.add(MemoryEntry::note("笔记1", "笔记内容")).unwrap();
        store
            .add(MemoryEntry::decision("决策1", "决策内容"))
            .unwrap();

        let projects = store.list_by_category(MemoryCategory::Project, 10).unwrap();
        assert_eq!(projects.len(), 2);

        let notes = store.list_by_category(MemoryCategory::Note, 10).unwrap();
        assert_eq!(notes.len(), 1);

        let decisions = store
            .list_by_category(MemoryCategory::Decision, 10)
            .unwrap();
        assert_eq!(decisions.len(), 1);
    }

    #[test]
    fn test_task_progress() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::task_progress(
                "task-1",
                "步骤1",
                "开始实现功能A",
            ))
            .unwrap();
        store
            .add(MemoryEntry::task_progress("task-1", "步骤2", "完成功能A"))
            .unwrap();
        store
            .add(MemoryEntry::task_progress("task-2", "步骤1", "开始功能B"))
            .unwrap();

        let task1_progress = store.list_task_progress("task-1").unwrap();
        assert_eq!(task1_progress.len(), 2);
        assert_eq!(task1_progress[0].title, "步骤1");
        assert_eq!(task1_progress[1].title, "步骤2");

        let task2_progress = store.list_task_progress("task-2").unwrap();
        assert_eq!(task2_progress.len(), 1);
    }

    #[test]
    fn test_delete() {
        let (_tmp, store) = create_test_store();
        let entry = store.add(MemoryEntry::note("待删除", "内容")).unwrap();
        assert_eq!(store.count().unwrap(), 1);

        let deleted = store.delete(&entry.id).unwrap();
        assert!(deleted);
        assert_eq!(store.count().unwrap(), 0);

        // 重复删除返回 false
        let deleted_again = store.delete(&entry.id).unwrap();
        assert!(!deleted_again);
    }

    #[test]
    fn test_update() {
        let (_tmp, store) = create_test_store();
        let entry = store.add(MemoryEntry::project("原标题", "原内容")).unwrap();

        let updated = store
            .update(&entry.id, Some("新标题"), Some("新内容"), None)
            .unwrap();
        assert!(updated.is_some());
        let updated = updated.unwrap();
        assert_eq!(updated.title, "新标题");
        assert_eq!(updated.content, "新内容");
    }

    #[test]
    fn test_update_nonexistent() {
        let (_tmp, store) = create_test_store();
        let result = store
            .update("nonexistent-id", Some("title"), None, None)
            .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_increment_reference() {
        let (_tmp, store) = create_test_store();
        let entry = store.add(MemoryEntry::project("test", "content")).unwrap();
        assert_eq!(entry.reference_count, 0);

        store.increment_reference(&entry.id).unwrap();
        store.increment_reference(&entry.id).unwrap();

        let projects = store.list_by_category(MemoryCategory::Project, 10).unwrap();
        assert_eq!(projects[0].reference_count, 2);
    }

    #[test]
    fn test_inject_context_with_match() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project(
                "架构",
                "采用分层架构，使用 PostgreSQL",
            ))
            .unwrap();
        store
            .add(MemoryEntry::note("笔记", "调试 async 死锁"))
            .unwrap();

        let injection = store.inject_context("架构", 5).unwrap();
        assert!(injection.contains("[持久记忆-相关]"));
        assert!(injection.contains("架构"));
    }

    #[test]
    fn test_inject_context_no_match_injects_nothing() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project("项目A", "完全无关的内容"))
            .unwrap();

        // 查询不匹配时不注入任何内容（不再兜底注入最近项目记忆，避免旧总结污染当前任务）
        let injection = store.inject_context("xyzqqq", 5).unwrap();
        assert!(injection.is_empty());
    }

    #[test]
    fn test_inject_context_empty() {
        let (_tmp, store) = create_test_store();
        let injection = store.inject_context("anything", 5).unwrap();
        assert!(injection.is_empty());
    }

    #[test]
    fn test_markdown_file_written() {
        let (tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project("测试项目", "测试内容"))
            .unwrap();

        let md_path = tmp.path().join("MEMORY.md");
        assert!(md_path.exists());
        let content = std::fs::read_to_string(&md_path).unwrap();
        assert!(content.contains("测试项目"));
        assert!(content.contains("测试内容"));
    }

    #[test]
    fn test_task_progress_markdown_in_tasks_dir() {
        let (tmp, store) = create_test_store();
        store
            .add(MemoryEntry::task_progress("task-abc", "步骤1", "开始实现"))
            .unwrap();

        let md_path = tmp
            .path()
            .join("tasks")
            .join("task-abc")
            .join("progress.md");
        assert!(md_path.exists());
        let content = std::fs::read_to_string(&md_path).unwrap();
        assert!(content.contains("步骤1"));
    }

    #[test]
    fn test_build_fts_query() {
        assert_eq!(
            PersistentMemoryStore::build_fts_query("hello world"),
            "\"hello\"* \"world\"*"
        );
        assert_eq!(PersistentMemoryStore::build_fts_query(""), "");
        assert_eq!(PersistentMemoryStore::build_fts_query("   "), "");
        // 特殊字符被过滤
        let q = PersistentMemoryStore::build_fts_query("hello! @world");
        assert!(q.contains("\"hello\"*"));
        assert!(q.contains("\"world\"*"));
        // FTS5 布尔运算符必须被当作普通 token（引号包裹）
        assert_eq!(
            PersistentMemoryStore::build_fts_query("AND OR"),
            "\"AND\"* \"OR\"*"
        );
    }

    #[test]
    fn test_truncate() {
        assert_eq!(PersistentMemoryStore::truncate("hello", 10), "hello");
        assert_eq!(
            PersistentMemoryStore::truncate("hello world", 5),
            "hello..."
        );
        // 中文按字符计数
        let long_cn = "中".repeat(20);
        let truncated = PersistentMemoryStore::truncate(&long_cn, 10);
        assert!(truncated.ends_with("..."));
        assert_eq!(truncated.chars().count(), 13); // 10 + ...
    }

    #[test]
    fn test_category_roundtrip() {
        for cat in MemoryCategory::all() {
            let s = cat.as_str();
            let back = MemoryCategory::parse_str(s).unwrap();
            assert_eq!(*cat, back);
        }
    }

    #[test]
    fn test_with_tags() {
        let entry = MemoryEntry::project("test", "content")
            .with_tags(vec!["rust".to_string(), "async".to_string()]);
        assert_eq!(entry.tags, vec!["rust", "async"]);
    }

    #[test]
    fn test_reopen_persists_data() {
        let (tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project("持久化测试", "重新打开后应能检索"))
            .unwrap();
        drop(store);

        // 重新打开
        let store2 = PersistentMemoryStore::open(tmp.path()).unwrap();
        let results = store2.search("持久化", 10).unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].entry.title, "持久化测试");
    }

    #[test]
    fn test_multiple_entries_search_ranking() {
        let (_tmp, store) = create_test_store();
        // 第一条更相关（标题和内容都包含 tokio）
        store
            .add(MemoryEntry::project(
                "Tokio runtime",
                "The tokio async runtime for Rust",
            ))
            .unwrap();
        // 第二条只有内容包含
        store
            .add(MemoryEntry::note("Async note", "Mentioning tokio briefly"))
            .unwrap();

        let results = store.search("tokio", 10).unwrap();
        assert!(!results.is_empty());
        // FTS5 rank 越小越相关，第一条应排在前面
        assert_eq!(results[0].entry.title, "Tokio runtime");
    }

    // ── inject_context_budgeted：预算截断 / 耗尽停止 / 零命中 ──

    #[test]
    fn test_inject_budgeted_zero_hit_returns_empty() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project("架构主题", "PostgreSQL 分层设计"))
            .unwrap();
        // 与任何条目都不相关：返回空串（不做"最近记忆"兜底）
        let out = store
            .inject_context_budgeted("完全无关的查询内容zzz", 5, 1500)
            .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn test_inject_budgeted_truncates_with_marker() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project("截断项目", "关键内容".repeat(100)))
            .unwrap();

        let out = store.inject_context_budgeted("截断", 5, 60).unwrap();
        // 装不下整条 → 截断并标注 marker，且总长不超过预算
        assert!(out.contains("…[截断]"), "输出应含截断标记: {}", out);
        assert!(out.chars().count() <= 60);
        assert!(out.starts_with("[持久记忆-相关]"));
    }

    #[test]
    fn test_inject_budgeted_stops_when_budget_exhausted() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project("首条项目", "预算主题内容第一段"))
            .unwrap();
        store
            .add(MemoryEntry::project("次条项目", "预算主题内容第二段"))
            .unwrap();

        // 预算只够装一条：具体是哪条由相关性/更新时间决定，但绝不能两条都注入
        let out = store.inject_context_budgeted("预算主题", 5, 70).unwrap();
        let included = ["首条项目", "次条项目"]
            .iter()
            .filter(|title| out.contains(**title))
            .count();
        assert_eq!(included, 1, "预算只够一条时应停止装填: {}", out);
    }

    // ── auto_capture_decision：写入 / 空摘要 / 24h 指纹去重 ──

    #[test]
    fn test_auto_capture_empty_summary_returns_false() {
        let (_tmp, store) = create_test_store();
        assert!(!store.auto_capture_decision("   ").unwrap());
        assert!(!store.auto_capture_decision("\n\n  \n").unwrap());
        assert_eq!(store.count().unwrap(), 0);
    }

    #[test]
    fn test_auto_capture_writes_decision_once() {
        let (_tmp, store) = create_test_store();
        let written = store
            .auto_capture_decision("Done Task\n任务的具体结果说明")
            .unwrap();
        assert!(written);
        assert_eq!(store.count().unwrap(), 1);

        let decisions = store
            .list_by_category(MemoryCategory::Decision, 10)
            .unwrap();
        assert_eq!(decisions.len(), 1);
        assert!(decisions[0].tags.iter().any(|t| t == "auto_capture"));
        assert!(decisions[0].tags.iter().any(|t| t.starts_with("fp:")));
    }

    #[test]
    fn test_auto_capture_dedupes_same_fingerprint_within_24h() {
        let (_tmp, store) = create_test_store();
        // 大小写/空白差异 normalize 后指纹相同（标题取首行）
        assert!(store.auto_capture_decision("Done Task").unwrap());
        assert!(!store.auto_capture_decision("  done   task  ").unwrap());
        // 仅大小写不同同样命中
        assert!(!store.auto_capture_decision("DONE TASK").unwrap());
        assert_eq!(store.count().unwrap(), 1);

        // 不同标题正常写入
        assert!(store.auto_capture_decision("Another Task").unwrap());
        assert_eq!(store.count().unwrap(), 2);
    }

    // ── 记忆能力增强：长句召回 / 排序 / 列表 / 双向同步 / 去重 ──

    #[test]
    fn test_search_long_chinese_sentence_recalls_fragment() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::project(
                "登录流程约定",
                "登录页面使用统一按钮样式，错误提示走全局 Toast 组件",
            ))
            .unwrap();
        store
            .add(MemoryEntry::note("无关笔记", "周末计划去爬山"))
            .unwrap();

        // 真实用户消息通常是一整句中文：unicode61 会把整段当一个 token，
        // 旧实现（FTS AND + 整句 LIKE）几乎必然零召回。
        let results = store
            .search("帮我修复登录页面的按钮样式问题，顺便看看错误提示", 10)
            .unwrap();
        assert!(
            results.iter().any(|r| r.entry.title == "登录流程约定"),
            "长中文句子应能召回片段命中的记忆: {:?}",
            results
                .iter()
                .map(|r| r.entry.title.clone())
                .collect::<Vec<_>>()
        );
        assert!(!results.iter().any(|r| r.entry.title == "无关笔记"));
    }

    #[test]
    fn test_search_long_english_sentence_falls_back_to_or() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::note(
                "Deploy notes",
                "production deploy requires running the migration first",
            ))
            .unwrap();

        // 多个词里只有一个命中：严格 AND 会零命中，OR 兜底应召回
        let results = store
            .search("please help me deploy this service tomorrow", 10)
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.title, "Deploy notes");
    }

    #[test]
    fn test_search_title_hit_ranks_before_content_hit() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::note("Memory 缓存策略", "这里只是顺带提到一次"))
            .unwrap();
        store
            .add(MemoryEntry::note(
                "普通笔记",
                "memory 在正文里反复出现 memory memory memory",
            ))
            .unwrap();

        let results = store.search("memory", 10).unwrap();
        assert!(results.len() >= 2);
        assert_eq!(results[0].entry.title, "Memory 缓存策略", "标题命中应优先");
    }

    #[test]
    fn test_search_ignores_punctuation_only_query() {
        let (_tmp, store) = create_test_store();
        store.add(MemoryEntry::note("标题", "正文")).unwrap();
        assert!(store.search("？！。，", 10).unwrap().is_empty());
        // 只含下划线/通配符的输入不应让 FTS5 语法错误冒泡到面板
        assert!(store.search("___", 10).is_ok());
        assert!(store.search("*", 10).is_ok());
        // FTS5 保留字不应被当成运算符导致语法错误
        assert!(store.search("AND OR NOT NEAR", 10).is_ok());
    }

    #[test]
    fn test_search_drops_single_letter_tokens_from_longer_query() {
        let (_tmp, store) = create_test_store();
        store
            .add(MemoryEntry::note("完全无关", "qqq zzz mmm"))
            .unwrap();

        // `don't` 会拆出单字符 `t`；旧实现会因 LIKE '%t%' 命中任意正文。
        let results = store.search("don't stop", 10).unwrap();
        assert!(
            results.is_empty(),
            "单字符残留不应召回无关记忆: {:?}",
            results
                .iter()
                .map(|r| r.entry.title.clone())
                .collect::<Vec<_>>()
        );

        // 用户明确检索单个标识符时仍应保留单字符词
        store
            .add(MemoryEntry::note("R 语言", "R 的向量化运算"))
            .unwrap();
        let results = store.search("R", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].entry.title, "R 语言");
    }

    #[test]
    fn test_list_all_sorted_by_updated_at_across_categories() {
        let (tmp, store) = create_test_store();
        let first = store.add(MemoryEntry::project("较早项目", "内容")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let second = store.add(MemoryEntry::note("较新笔记", "内容")).unwrap();

        let all = store.list_all(10).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, second.id, "全部视图应按更新时间全局倒序");
        assert_eq!(all[1].id, first.id);

        // 更新后应排到最前
        std::thread::sleep(std::time::Duration::from_millis(5));
        store
            .update(&first.id, Some("较早项目"), Some("改过"), None)
            .unwrap();
        let all = store.list_all(10).unwrap();
        assert_eq!(all[0].id, first.id);
        drop(tmp);
    }

    #[test]
    fn test_add_trims_and_normalizes_tags() {
        let (_tmp, store) = create_test_store();
        let entry = store
            .add(MemoryEntry::note("  标题  ", "  正文  ").with_tags(vec![
                "a,b".into(),
                " b ".into(),
                "c;d".into(),
            ]))
            .unwrap();
        assert_eq!(entry.title, "标题");
        assert_eq!(entry.content, "正文");
        assert_eq!(entry.tags, vec!["a", "b", "c", "d"]);
        assert!(store.add(MemoryEntry::note("   ", "   ")).is_err());
    }

    #[test]
    fn test_update_preserves_reference_count() {
        let (_tmp, store) = create_test_store();
        let entry = store.add(MemoryEntry::note("标题", "正文")).unwrap();
        store.increment_reference(&entry.id).unwrap();
        store.increment_reference(&entry.id).unwrap();

        let updated = store
            .update(&entry.id, Some("新标题"), None, None)
            .unwrap()
            .unwrap();
        assert_eq!(updated.reference_count, 2, "更新不应把引用次数清零");
        let listed = store.list_by_category(MemoryCategory::Note, 10).unwrap();
        assert_eq!(listed[0].reference_count, 2);
    }

    #[test]
    fn test_memory_md_header_stays_project_when_writing_decision() {
        let (tmp, store) = create_test_store();
        store.add(MemoryEntry::project("项目知识", "内容")).unwrap();
        store
            .add(MemoryEntry::decision("关键决策", "选择 SQLite"))
            .unwrap();

        let content = std::fs::read_to_string(tmp.path().join("MEMORY.md")).unwrap();
        assert!(
            content.starts_with("# 项目记忆（MEMORY.md）"),
            "MEMORY.md 文件头不应被 decision 改写成「关键决策」: {content}"
        );
        assert!(content.contains("关键决策"));
    }

    #[test]
    fn test_sync_from_markdown_imports_manual_section_once() {
        let (tmp, store) = create_test_store();
        // 模拟用户手工编辑 MEMORY.md（无 id 标记）
        let manual = "# 项目记忆（MEMORY.md）\n\n\
                      ### [project] 手工约定\n\
                      所有 API 错误必须返回 code + message\n";
        std::fs::write(tmp.path().join("MEMORY.md"), manual).unwrap();

        let stats = store.sync_from_markdown().unwrap();
        assert_eq!(stats.scanned_files, 1);
        assert_eq!(stats.imported, 1);
        assert_eq!(store.count().unwrap(), 1);

        let entries = store.list_all(10).unwrap();
        assert_eq!(entries[0].title, "手工约定");
        assert_eq!(entries[0].content, "所有 API 错误必须返回 code + message");

        // 第一次同步已把 id 回写进文件；再次同步不应重复导入
        let stats2 = store.sync_from_markdown().unwrap();
        assert_eq!(stats2.imported, 0);
        assert_eq!(stats2.unchanged, 1);
        assert_eq!(store.count().unwrap(), 1);

        let file = std::fs::read_to_string(tmp.path().join("MEMORY.md")).unwrap();
        assert!(
            file.contains("{{id:"),
            "缺失 id 的手工章节应被补上标记: {file}"
        );
    }

    #[test]
    fn test_sync_from_markdown_updates_edited_content_and_tags() {
        let (tmp, store) = create_test_store();
        let entry = store
            .add(MemoryEntry::project("约定", "旧内容").with_tags(vec!["old".into()]))
            .unwrap();

        let path = tmp.path().join("MEMORY.md");
        let content = std::fs::read_to_string(&path).unwrap();
        let edited = content.replace("旧内容", "新内容").replace("old", "new");
        std::fs::write(&path, edited).unwrap();

        let stats = store.sync_from_markdown().unwrap();
        assert_eq!(stats.updated, 1);

        let listed = store.list_by_category(MemoryCategory::Project, 10).unwrap();
        let updated = listed.iter().find(|e| e.id == entry.id).unwrap();
        assert_eq!(updated.content, "新内容");
        assert_eq!(updated.tags, vec!["new"]);
    }

    #[test]
    fn test_sync_from_markdown_imports_task_progress() {
        let (tmp, store) = create_test_store();
        let dir = tmp.path().join("tasks").join("task-x");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("progress.md"),
            "# 任务进度\n\n### [task_progress] 步骤1\n实现了登录\n",
        )
        .unwrap();

        let stats = store.sync_from_markdown().unwrap();
        assert_eq!(stats.imported, 1);
        let entries = store.list_task_progress("task-x").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].task_id.as_deref(), Some("task-x"));
        assert_eq!(entries[0].content, "实现了登录");
    }

    #[test]
    fn test_markdown_roundtrip_preserves_empty_tags() {
        let (tmp, store) = create_test_store();
        let entry = store.add(MemoryEntry::note("无标签笔记", "正文")).unwrap();
        assert!(entry.tags.is_empty());

        // 写入端在无标签时写「标签: 无」；反向同步不得把它当成真实标签。
        let stats = store.sync_from_markdown().unwrap();
        assert_eq!(stats.updated, 0, "无标签条目不应被同步改写");
        assert_eq!(stats.unchanged, 1);

        let listed = store.list_by_category(MemoryCategory::Note, 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].tags.is_empty(), "标签不应变成 ['无']");

        let file = std::fs::read_to_string(tmp.path().join("notes.md")).unwrap();
        assert!(file.contains("标签: 无"));
    }

    #[test]
    fn test_concurrent_adds_keep_all_markdown_sections() {
        let (tmp, store) = create_test_store();
        let store_ref = &store;
        let ids: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    scope.spawn(move || {
                        store_ref
                            .add(MemoryEntry::note(format!("并发笔记{}", i), "正文"))
                            .unwrap()
                            .id
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("并发写入线程不应 panic"))
                .collect()
        });

        let file = std::fs::read_to_string(tmp.path().join("notes.md")).unwrap();
        for id in &ids {
            assert!(
                file.contains(&format!("{{{{id:{}}}}}", id)),
                "并发写入后 Markdown 不应丢失条目 {}: {}",
                id,
                file
            );
        }
        assert_eq!(store.count().unwrap(), 8);
    }

    /// 模拟用户手工编辑 Markdown：删掉标题行尾的 `{{id:...}}` 标记
    fn strip_id_markers(path: &std::path::Path) {
        let raw = std::fs::read_to_string(path).unwrap();
        let cleaned: String = raw
            .lines()
            .map(|line| match line.rfind(" {{id:") {
                Some(pos) => format!("{}\n", &line[..pos]),
                None => format!("{}\n", line),
            })
            .collect();
        std::fs::write(path, cleaned).unwrap();
    }

    #[test]
    fn test_delete_removes_section_after_id_marker_stripped() {
        let (tmp, store) = create_test_store();
        let entry = store
            .add(MemoryEntry::note("手工编辑", "原始内容"))
            .unwrap();
        let md = tmp.path().join("notes.md");
        strip_id_markers(&md);
        assert!(!std::fs::read_to_string(&md).unwrap().contains("{{id:"));

        assert!(store.delete(&entry.id).unwrap());
        let after = std::fs::read_to_string(&md).unwrap();
        assert!(
            !after.contains("原始内容"),
            "marker 被手工删掉后，删除仍应移除该章节（否则会被反向同步复活）: {after}"
        );

        let stats = store.sync_from_markdown().unwrap();
        assert_eq!(stats.imported, 0, "已删除的章节不应被重新导入");
        assert_eq!(store.count().unwrap(), 0);
    }

    /// 只读检索路径的引用计数更新必须是 best-effort。
    ///
    /// 记忆库只读挂载 / 磁盘满 / SQLITE_BUSY 时 increment_reference 会 Err；
    /// 若用 `?` 传播，整轮记忆注入直接归零（调用方 Err(e) => None）。源码契约锁定：
    /// 调用点必须用 `if let Err` 降级而非 `?`。needle 拼接构造防自指。
    #[test]
    fn inject_context_reference_count_is_best_effort() {
        let src = include_str!("persistent_memory.rs");
        let guarded = concat!("if let Err(e) = self.", "increment_reference(id) {");
        assert!(
            src.contains(guarded),
            "引用计数更新必须用 if let Err 降级，不得用 ? 传播错误"
        );
    }

    #[test]
    fn test_update_replaces_idless_section_without_duplicating() {
        let (tmp, store) = create_test_store();
        let entry = store.add(MemoryEntry::note("标题不变", "旧内容")).unwrap();
        let md = tmp.path().join("notes.md");
        strip_id_markers(&md);

        store.update(&entry.id, None, Some("新内容"), None).unwrap();
        let after = std::fs::read_to_string(&md).unwrap();
        assert_eq!(
            after.matches("### [note] 标题不变").count(),
            1,
            "marker 被删后更新应就地替换，不得追加重复章节: {after}"
        );
        assert!(after.contains("新内容"));
        assert!(!after.contains("旧内容"));

        store.sync_from_markdown().unwrap();
        assert_eq!(store.count().unwrap(), 1, "不应因重复章节多出一条记忆");
    }
}
