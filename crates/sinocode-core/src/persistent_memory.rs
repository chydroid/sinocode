// =============================================================================
// SinoCode Core - Persistent Memory（持久化记忆系统）
// =============================================================================
// 借鉴 MiMo-Code 的 Persistent Memory 设计：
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
    /// FTS5 rank 分数（越小越相关）
    pub rank: f64,
}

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
        })
    }

    /// 添加记忆条目
    ///
    /// 同时写入 SQLite 索引和对应的 Markdown 文件。
    pub fn add(&self, mut entry: MemoryEntry) -> CoreResult<MemoryEntry> {
        if entry.id.is_empty() {
            entry.id = uuid::Uuid::new_v4().to_string();
        }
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
        type ExistingRow = (
            String,
            String,
            String,
            Option<String>,
            String,
            String,
            String,
        );
        let existing: Option<ExistingRow> = match conn.query_row(
            "SELECT category, title, content, task_id, tags, created_at, updated_at FROM memories WHERE id = ?1",
            params![id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        ) {
            Ok(row) => Some(row),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(CoreError::Internal(format!("查询记忆条目失败: {}", e))),
        };

        let Some((category_str, old_title, old_content, task_id, old_tags, created_at, _)) =
            existing
        else {
            return Ok(None);
        };

        let category = MemoryCategory::parse_str(&category_str)
            .ok_or_else(|| CoreError::Internal(format!("无效的记忆类别: {}", category_str)))?;

        let new_title = title.map(|s| s.to_string()).unwrap_or(old_title);
        let new_content = content.map(|s| s.to_string()).unwrap_or(old_content);
        let new_tags = tags.map(|t| t.to_vec()).unwrap_or_else(|| {
            old_tags
                .split(',')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        });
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
            reference_count: 0,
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
        let entry_info: Option<(MemoryCategory, Option<String>)> = match conn.query_row(
            "SELECT category, task_id FROM memories WHERE id = ?1",
            params![id],
            |row| {
                let cat_str: String = row.get(0)?;
                let task_id: Option<String> = row.get(1)?;
                let category = match cat_str.as_str() {
                    "project" => MemoryCategory::Project,
                    "checkpoint" => MemoryCategory::Checkpoint,
                    "note" => MemoryCategory::Note,
                    "task_progress" => MemoryCategory::TaskProgress,
                    "decision" => MemoryCategory::Decision,
                    _ => MemoryCategory::Note,
                };
                Ok((category, task_id))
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
            if let Some((category, task_id)) = entry_info {
                if let Err(e) = self.remove_entry_from_markdown(id, category, task_id) {
                    tracing::warn!("从 Markdown 移除条目 {} 失败（SQLite 已删除）: {}", id, e);
                }
            }
        }

        Ok(affected > 0)
    }

    /// PERSIST-BUG-002 修复：从 Markdown 文件中移除指定 id 的章节
    ///
    /// 按 `{{id:xxx}}` marker 定位章节，移除该章节（含分隔空行）。
    fn remove_entry_from_markdown(
        &self,
        id: &str,
        category: MemoryCategory,
        task_id: Option<String>,
    ) -> CoreResult<()> {
        if self.storage_dir.as_os_str().is_empty() {
            return Ok(());
        }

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
        existing.retain(|section| !section.contains(&marker));

        if existing.len() == before_len {
            // 未找到章节，无需写回
            return Ok(());
        }

        // 写回文件（与 sync_entry_to_markdown 一致的标题行）
        let title_line = match category {
            MemoryCategory::Project => {
                "# 项目记忆（MEMORY.md）\n\n> 持久项目知识、规则、架构决策。可手动编辑。\n"
            }
            MemoryCategory::Checkpoint => "# 会话检查点\n\n> 自动维护的会话状态快照。\n",
            MemoryCategory::Note => "# 临时笔记\n\n> 临时记录区。\n",
            MemoryCategory::TaskProgress => "# 任务进度\n\n> 每个任务的进度日志。\n",
            MemoryCategory::Decision => "# 关键决策\n\n> 自动维护的决策记录。\n",
        };
        let mut content = title_line.to_string();
        for section in &existing {
            content.push_str(section);
            content.push_str("\n\n");
        }
        if let Some(parent) = md_path.parent() {
            std::fs::create_dir_all(parent).map_err(CoreError::IoError)?;
        }
        std::fs::write(&md_path, &content).map_err(CoreError::IoError)?;
        Ok(())
    }

    /// 全文检索（FTS5 + LIKE 兜底）
    ///
    /// - 英文/拉丁字符：使用 FTS5 全文索引（高效）
    /// - 中文/CJK 字符：unicode61 不分词 CJK，追加 LIKE 模糊匹配兜底
    /// - 结果合并去重后按相关性排序
    pub fn search(&self, query: &str, limit: usize) -> CoreResult<Vec<MemorySearchResult>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let fts_query = Self::build_fts_query(query);
        let has_cjk = query.chars().any(Self::is_cjk_char);

        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });

        // 1. FTS5 查询（英文/拉丁字符效果最佳）
        let mut results: Vec<MemorySearchResult> = Vec::new();
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

        if !fts_query.is_empty() {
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

            let fts_results = stmt
                .query_map(params![fts_query, limit as i64], |row| {
                    let category_str: String = row.get(1)?;
                    let tags_str: String = row.get(5)?;
                    let category =
                        MemoryCategory::parse_str(&category_str).unwrap_or(MemoryCategory::Note);
                    let tags: Vec<String> = tags_str
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect();
                    let created_at_str: String = row.get(6)?;
                    let updated_at_str: String = row.get(7)?;
                    let entry = MemoryEntry {
                        id: row.get(0)?,
                        category,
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
                    };
                    let rank: f64 = row.get(9)?;
                    Ok(MemorySearchResult { entry, rank })
                })
                .map_err(|e| CoreError::Internal(format!("FTS 查询执行失败: {}", e)))?;

            for r in fts_results {
                let r = r.map_err(|e| CoreError::Internal(format!("FTS 结果收集失败: {}", e)))?;
                seen_ids.insert(r.entry.id.clone());
                results.push(r);
            }
        }

        // 2. CJK 兜底：LIKE 模糊匹配（unicode61 不分词中文）
        if has_cjk {
            let like_pattern = format!("%{}%", query.trim());
            let mut stmt = conn
                .prepare(
                    r#"SELECT id, category, title, content, task_id, tags,
                              created_at, updated_at, reference_count
                       FROM memories
                       WHERE title LIKE ?1 OR content LIKE ?1 OR tags LIKE ?1
                       ORDER BY created_at DESC
                       LIMIT ?2"#,
                )
                .map_err(|e| CoreError::Internal(format!("LIKE 查询准备失败: {}", e)))?;

            let like_results = stmt
                .query_map(params![like_pattern, limit as i64], |row| {
                    let category_str: String = row.get(1)?;
                    let tags_str: String = row.get(5)?;
                    let category =
                        MemoryCategory::parse_str(&category_str).unwrap_or(MemoryCategory::Note);
                    let tags: Vec<String> = tags_str
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect();
                    let created_at_str: String = row.get(6)?;
                    let updated_at_str: String = row.get(7)?;
                    Ok(MemoryEntry {
                        id: row.get(0)?,
                        category,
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
                })
                .map_err(|e| CoreError::Internal(format!("LIKE 查询执行失败: {}", e)))?;

            for r in like_results {
                let r = r.map_err(|e| CoreError::Internal(format!("LIKE 结果收集失败: {}", e)))?;
                if seen_ids.insert(r.id.clone()) {
                    // LIKE 命中给一个较差的 rank（数值更大 = 更不相关）
                    results.push(MemorySearchResult {
                        entry: r,
                        rank: 100.0,
                    });
                }
            }
        }

        // 3. 相对分数阈值过滤（借鉴 MiMo-Code/OpenCode）
        // BM25 分数大小与语料库规模相关，使用绝对阈值会误杀小语料下的真实命中。
        // 改用相对阈值：保留分数 >= 最高分 15% 的结果。
        // FTS5 rank 为负值（越负越相关），取绝对值比较。
        if !results.is_empty() {
            let best_abs = results.iter().map(|r| r.rank.abs()).fold(0.0f64, f64::max);
            let floor_ratio = 0.15; // 保留分数 >= 最高分 15% 的结果
            let threshold = best_abs * floor_ratio;
            results.retain(|r| r.rank.abs() >= threshold);
        }

        // 截断到 limit
        results.truncate(limit);
        Ok(results)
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
                   ORDER BY created_at DESC
                   LIMIT ?2"#,
            )
            .map_err(|e| CoreError::Internal(format!("查询准备失败: {}", e)))?;

        let entries = stmt
            .query_map(params![category.as_str(), limit as i64], |row| {
                let tags_str: String = row.get(5)?;
                let tags: Vec<String> = tags_str
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                let created_at_str: String = row.get(6)?;
                let updated_at_str: String = row.get(7)?;
                Ok(MemoryEntry {
                    id: row.get(0)?,
                    category,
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
            })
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
            .query_map(params![task_id], |row| {
                let tags_str: String = row.get(5)?;
                let tags: Vec<String> = tags_str
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                let created_at_str: String = row.get(6)?;
                let updated_at_str: String = row.get(7)?;
                let category_str: String = row.get(1)?;
                let category = MemoryCategory::parse_str(&category_str)
                    .unwrap_or(MemoryCategory::TaskProgress);
                Ok(MemoryEntry {
                    id: row.get(0)?,
                    category,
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
            })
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
            let prefix = format!("- [{}] {}: ", r.entry.category.as_str(), r.entry.title);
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

        // 引用计数只统计实际注入的条目
        for (id, _) in &included {
            self.increment_reference(id)?;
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

    /// 同步单条记忆到对应的 Markdown 文件
    fn sync_entry_to_markdown(&self, entry: &MemoryEntry) -> CoreResult<()> {
        // Bug Critical 修复：内存模式（storage_dir 为空）跳过 Markdown 持久化，
        // 仅依赖 SQLite 内存表（数据仅进程生命周期内有效）
        if self.storage_dir.as_os_str().is_empty() {
            return Ok(());
        }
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
        if !replaced {
            existing.push(body.trim_end().to_string());
        }

        // 写回文件
        let title_line = match entry.category {
            MemoryCategory::Project => {
                "# 项目记忆（MEMORY.md）\n\n> 持久项目知识、规则、架构决策。可手动编辑。\n"
            }
            MemoryCategory::Checkpoint => "# 会话检查点\n\n> 自动维护的会话状态快照。\n",
            MemoryCategory::Note => "# 临时笔记\n\n> 临时记录区。\n",
            MemoryCategory::TaskProgress => "# 任务进度\n\n> 每个任务的进度日志。\n",
            MemoryCategory::Decision => "# 关键决策\n\n> 自动维护的决策记录。\n",
        };
        let mut content = title_line.to_string();
        for section in &existing {
            content.push_str(section);
            content.push_str("\n\n");
        }
        if let Some(parent) = md_path.parent() {
            std::fs::create_dir_all(parent).map_err(CoreError::IoError)?;
        }
        std::fs::write(&md_path, &content).map_err(CoreError::IoError)?;
        Ok(())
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

    /// 构建 FTS5 查询字符串
    ///
    /// 简化策略：按空白分词，每个 token 加上 * 前缀匹配。
    /// 中文字符直接作为整体查询（FTS5 unicode61 支持中文）。
    fn build_fts_query(query: &str) -> String {
        let tokens: Vec<String> = query
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(|s| {
                // 转义特殊字符
                let cleaned: String = s
                    .chars()
                    .map(|c| {
                        if c.is_alphanumeric() || c == '_' || c == '*' {
                            c
                        } else {
                            ' '
                        }
                    })
                    .collect();
                cleaned.trim().to_string()
            })
            .filter(|s| !s.is_empty())
            .map(|s| format!("{}*", s))
            .collect();
        if tokens.is_empty() {
            return String::new();
        }
        tokens.join(" ")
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
            "hello* world*"
        );
        assert_eq!(PersistentMemoryStore::build_fts_query(""), "");
        assert_eq!(PersistentMemoryStore::build_fts_query("   "), "");
        // 特殊字符被过滤
        let q = PersistentMemoryStore::build_fts_query("hello! @world");
        assert!(q.contains("hello*"));
        assert!(q.contains("world*"));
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

        // 预算只够装首条：header(10) + 首行 + 换行后，剩余不足第二条 min_room
        let out = store.inject_context_budgeted("预算主题", 5, 70).unwrap();
        assert!(out.contains("首条项目"), "应包含首条: {}", out);
        assert!(!out.contains("次条项目"), "预算耗尽应停止装填: {}", out);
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
}
