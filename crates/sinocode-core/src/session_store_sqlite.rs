// =============================================================================
// SinoCode Core - 会话存储 SQLite 索引
// =============================================================================
// 为 SessionStore 提供基于 SQLite 的元数据索引，加速会话列表查询。
//
// 设计要点：
// 1. JSON 文件仍是会话完整数据的"权威源"（保证向后兼容与可移植性）
// 2. SQLite 仅存储元数据（id/title/timestamps/status/model/count/parent）
// 3. 每次 save/delete 同步更新索引，保证一致性
// 4. list() 优先查 SQLite（O(1) 单文件读取），fallback 到 JSON 扫描
// 5. 使用 WAL 模式支持并发读取
// 6. 所有阻塞操作通过 spawn_blocking 执行，避免污染异步运行时
// =============================================================================

use crate::error::{CoreError, CoreResult};
use crate::session::SessionStatus;
use crate::session_store::SessionMetadata;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::Mutex;
use tracing::{debug, warn};

/// SQLite 索引句柄
///
/// 通过 `Mutex<Connection>` 保证线程安全。
/// 由于元数据操作均为短事务，使用 `std::sync::Mutex` 即可，
/// 不会长时间持有锁（不跨 await 点）。
pub struct SqliteIndex {
    conn: Mutex<Connection>,
}

impl SqliteIndex {
    /// 打开或创建 SQLite 索引
    ///
    /// 数据库文件位于 `storage_dir/sessions.db`。
    /// 启用 WAL 模式以支持并发读取。
    pub fn open(storage_dir: &Path) -> CoreResult<Self> {
        // 确保目录存在
        std::fs::create_dir_all(storage_dir)
            .map_err(|e| CoreError::SessionError(format!("创建 SQLite 索引目录失败: {}", e)))?;

        let db_path = storage_dir.join("sessions.db");
        let conn = Connection::open(&db_path)
            .map_err(|e| CoreError::SessionError(format!("打开 SQLite 索引失败: {}", e)))?;

        // 启用 WAL 模式（提升并发读性能）
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| CoreError::SessionError(format!("设置 WAL 模式失败: {}", e)))?;
        // 正常同步级别（兼顾性能与安全）
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(|e| CoreError::SessionError(format!("设置 synchronous 失败: {}", e)))?;
        // R13-F1: 设置 busy_timeout，防止并发写时立即返回 SQLITE_BUSY
        conn.pragma_update(None, "busy_timeout", 5000)
            .map_err(|e| CoreError::SessionError(format!("设置 busy_timeout 失败: {}", e)))?;

        // v1.0.438：建表 + 迁移 + 建索引，三步**顺序不可调换**。
        //
        // 【为什么必须先迁移再建索引】`CREATE TABLE IF NOT EXISTS` 在**已存在的
        // 旧库**上不会执行 —— 旧表没有 project_root 列。而随后的
        // `CREATE INDEX ... ON sessions(project_root, ...)` 会引用该列，
        // 于是**整个 execute_batch 失败**，`open()` 直接返回 Err，
        // 升级用户的应用启动即崩（回归测试
        // `migration_adds_project_root_column_to_legacy_db` 精确复现了这一点）。
        //
        // 正确次序：① 建表（新库才有列）→ ② 探测并 ALTER 补列（旧库）→ ③ 建索引（两库都有列）。

        // ① 建表
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id                TEXT PRIMARY KEY,
                title             TEXT,
                created_at        TEXT NOT NULL,
                updated_at        TEXT NOT NULL,
                status            TEXT NOT NULL,
                model             TEXT NOT NULL,
                message_count     INTEGER NOT NULL,
                parent_session_id TEXT,
                -- v1.0.438：项目隔离。GUI 对话历史下拉只列当前项目下产生的会话。
                project_root      TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_updated_at
                ON sessions(updated_at DESC);
            "#,
        )
        .map_err(|e| CoreError::SessionError(format!("创建会话索引表失败: {}", e)))?;

        // ② 迁移：旧库缺 project_root 列时补上。
        //
        // 为什么用「探测 + ALTER」而不是版本表：sessions 表极简，加一列的
        // 迁移用 PRAGMA table_info 探测已足够，避免为一个字段引入迁移框架。
        // 旧行的 project_root 为 NULL，即「不归属任何项目」，
        // 不会出现在任何项目的历史列表里（符合直觉：无法确认归属就不展示）。
        //
        // 注意：这里**必须成功**——失败则后续建索引会因缺列而报错，
        // 导致整个索引不可用。故用硬错误而非 warn。
        {
            let has_col = conn
                .prepare("PRAGMA table_info(sessions)")
                .ok()
                .and_then(|mut stmt| {
                    let cols: Vec<String> = stmt
                        .query_map([], |row| row.get::<_, String>(1))
                        .ok()?
                        .flatten()
                        .collect();
                    Some(cols.iter().any(|name| name == "project_root"))
                })
                .unwrap_or(false);
            if !has_col {
                conn.execute("ALTER TABLE sessions ADD COLUMN project_root TEXT", [])
                    .map_err(|e| {
                        CoreError::SessionError(format!(
                            "迁移 sessions.project_root 失败（会话历史将无法按项目隔离）: {}",
                            e
                        ))
                    })?;
                debug!("已迁移 sessions 表：新增 project_root 列");
            }
        }

        // ③ 建索引（此时两库都已有 project_root 列）
        conn.execute_batch(
            r#"
            -- v1.0.438：按项目过滤会话的索引（列表查询总是带 project_root 条件）
            CREATE INDEX IF NOT EXISTS idx_sessions_project
                ON sessions(project_root, updated_at DESC);
            "#,
        )
        .map_err(|e| CoreError::SessionError(format!("创建会话项目索引失败: {}", e)))?;

        debug!("SQLite 会话索引已就绪: {:?}", db_path);
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 统计索引现状：(总条数, project_root 未归属的条数) —— v1.0.442 回填判据
    ///
    /// 回填要全量扫描 JSON（百来个文件、单文件最大数 MB），属一次性动作，
    /// 因此先用这个 O(1) 统计短路：绝大多数正常情况返回 (N, 0)，
    /// 扫描逻辑根本不会执行。
    ///
    /// 注意**不能只看未归属数**：索引整体为空时未归属数同样是 0
    /// （库里一条记录都没有），但此时恰恰最需要扫描 —— 否则索引永远不会建立。
    /// 故两个值都要返回，由调用方组合判断。
    pub fn assignment_stats(&self) -> CoreResult<(usize, usize)> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let (total, unassigned): (i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), \
                 SUM(CASE WHEN project_root IS NULL OR TRIM(project_root) = '' THEN 1 ELSE 0 END) \
                 FROM sessions",
                [],
                |row| Ok((row.get(0)?, row.get::<_, Option<i64>>(1)?.unwrap_or(0))),
            )
            .map_err(|e| CoreError::SessionError(format!("统计会话归属情况失败: {}", e)))?;
        Ok((total as usize, unassigned as usize))
    }

    /// 插入或更新会话元数据
    pub fn upsert(&self, meta: &SessionMetadata) -> CoreResult<()> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        conn.execute(
            r#"
            INSERT INTO sessions
                (id, title, created_at, updated_at, status, model, message_count, parent_session_id, project_root)
            VALUES
                (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(id) DO UPDATE SET
                title             = excluded.title,
                created_at        = excluded.created_at,
                updated_at        = excluded.updated_at,
                status            = excluded.status,
                model             = excluded.model,
                message_count     = excluded.message_count,
                parent_session_id = excluded.parent_session_id,
                project_root      = excluded.project_root
            "#,
            params![
                meta.id,
                meta.title,
                meta.created_at.to_rfc3339(),
                meta.updated_at.to_rfc3339(),
                // R4.3b: 改用 serde JSON 序列化（稳定协议），替代不稳定的 Debug 格式
                serde_json::to_string(&meta.status)
                    .unwrap_or_else(|_| format!("{:?}", meta.status)),
                meta.model,
                meta.message_count as i64,
                meta.parent_session_id,
                // v1.0.438：项目隔离字段
                meta.project_root,
            ],
        )
        .map_err(|e| CoreError::SessionError(format!("写入会话索引失败: {}", e)))?;
        Ok(())
    }

    /// 删除指定会话的索引记录
    pub fn delete(&self, id: &str) -> CoreResult<()> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        conn.execute("DELETE FROM sessions WHERE id = ?1", params![id])
            .map_err(|e| CoreError::SessionError(format!("删除会话索引失败: {}", e)))?;
        Ok(())
    }

    /// 列出所有会话元数据（按 updated_at 降序）
    ///
    /// v1.0.438：仅供内部维护/诊断使用。GUI 的对话历史列表应走
    /// [`list_by_project`](Self::list_by_project) 以按项目隔离。
    pub fn list_all(&self) -> CoreResult<Vec<SessionMetadata>> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let mut stmt = conn
            .prepare(
                r#"
                SELECT id, title, created_at, updated_at, status, model, message_count,
                       parent_session_id, project_root
                FROM sessions
                ORDER BY updated_at DESC
                "#,
            )
            .map_err(|e| CoreError::SessionError(format!("准备查询失败: {}", e)))?;

        let rows = stmt
            .query_map([], |row| {
                let id: String = row.get(0)?;
                let title: Option<String> = row.get(1)?;
                let created_at_str: String = row.get(2)?;
                let updated_at_str: String = row.get(3)?;
                let status_str: String = row.get(4)?;
                let model: String = row.get(5)?;
                let message_count: i64 = row.get(6)?;
                let parent_session_id: Option<String> = row.get(7)?;
                // v1.0.438：项目标识（旧行为 NULL）
                let project_root: Option<String> = row.get(8)?;

                let created_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&created_at_str)
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .with_timezone(&Utc);
                let updated_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&updated_at_str)
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .with_timezone(&Utc);
                let status = parse_status(&status_str);

                Ok(SessionMetadata {
                    id,
                    title,
                    created_at,
                    updated_at,
                    status,
                    model,
                    message_count: message_count.max(0) as usize,
                    parent_session_id,
                    project_root,
                })
            })
            .map_err(|e| CoreError::SessionError(format!("查询会话索引失败: {}", e)))?;

        let mut result = Vec::new();
        for row in rows {
            match row {
                Ok(meta) => result.push(meta),
                Err(e) => warn!("解析会话索引行失败: {}", e),
            }
        }
        Ok(result)
    }

    /// v1.0.438：按项目根目录列出会话（GUI 对话历史下拉专用）。
    ///
    /// 隔离语义（与用户诉求一一对应）：
    /// - 打开 A 项目 → 只返回 `project_root == A` 的会话；
    /// - 新窗口 / 未打开项目 / 该项目下从未产生过对话 → 返回**空列表**
    ///   （前端下拉自然显示为空，而不是列出其它项目的历史）；
    /// - 旧会话（`project_root IS NULL`）**不返回** —— 无法确认归属，
    ///   在任意项目下展示都属于噪声，且违背「相对隔离」的预期。
    ///
    /// 参数 `project_root` 须为规范化后的绝对路径（大小写/分隔符已归一），
    /// 否则同一项目会因写法差异而查不到自己的会话。
    pub fn list_by_project(&self, project_root: &str) -> CoreResult<Vec<SessionMetadata>> {
        if project_root.is_empty() {
            // 未打开项目 → 不返回任何会话（用户诉求：新窗口下列表为空）
            return Ok(Vec::new());
        }
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let mut stmt = conn
            .prepare(
                r#"
                SELECT id, title, created_at, updated_at, status, model, message_count,
                       parent_session_id, project_root
                FROM sessions
                WHERE project_root = ?1
                ORDER BY updated_at DESC
                "#,
            )
            .map_err(|e| CoreError::SessionError(format!("准备按项目查询失败: {}", e)))?;

        let rows = stmt
            .query_map(params![project_root], |row| {
                let id: String = row.get(0)?;
                let title: Option<String> = row.get(1)?;
                let created_at_str: String = row.get(2)?;
                let updated_at_str: String = row.get(3)?;
                let status_str: String = row.get(4)?;
                let model: String = row.get(5)?;
                let message_count: i64 = row.get(6)?;
                let parent_session_id: Option<String> = row.get(7)?;
                let project_root: Option<String> = row.get(8)?;

                let created_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&created_at_str)
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .with_timezone(&Utc);
                let updated_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&updated_at_str)
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .with_timezone(&Utc);
                let status = parse_status(&status_str);

                Ok(SessionMetadata {
                    id,
                    title,
                    created_at,
                    updated_at,
                    status,
                    model,
                    message_count: message_count.max(0) as usize,
                    parent_session_id,
                    project_root,
                })
            })
            .map_err(|e| CoreError::SessionError(format!("按项目查询会话索引失败: {}", e)))?;

        let mut result = Vec::new();
        for row in rows {
            match row {
                Ok(meta) => result.push(meta),
                Err(e) => warn!("解析会话索引行失败: {}", e),
            }
        }
        Ok(result)
    }

    /// 清空索引（用于重建）
    pub fn clear(&self) -> CoreResult<()> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        conn.execute("DELETE FROM sessions", [])
            .map_err(|e| CoreError::SessionError(format!("清空会话索引失败: {}", e)))?;
        Ok(())
    }

    /// 统计索引中的记录数
    pub fn count(&self) -> CoreResult<usize> {
        // R12-F14: Mutex poisoned 时强制恢复，避免 panic 导致永久性死锁
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .map_err(|e| CoreError::SessionError(format!("统计会话索引失败: {}", e)))?;
        Ok(count as usize)
    }

    /// B 档（会话树）：列出直接子会话（parent_session_id == ?1）
    ///
    /// 用于 `session tree` 命令渲染分支树。按更新时间倒序返回。
    pub fn children_of(&self, parent_id: &str) -> CoreResult<Vec<SessionMetadata>> {
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("SQLite Mutex 中毒，强制恢复: {}", e);
            e.into_inner()
        });
        let mut stmt = conn
            .prepare(
                r#"
                SELECT id, title, created_at, updated_at, status, model, message_count,
                       parent_session_id, project_root
                FROM sessions
                WHERE parent_session_id = ?1
                ORDER BY updated_at DESC
                "#,
            )
            .map_err(|e| CoreError::SessionError(format!("准备子会话查询失败: {}", e)))?;

        let rows = stmt
            .query_map(params![parent_id], |row| {
                let id: String = row.get(0)?;
                let title: Option<String> = row.get(1)?;
                let created_at_str: String = row.get(2)?;
                let updated_at_str: String = row.get(3)?;
                let status_str: String = row.get(4)?;
                let model: String = row.get(5)?;
                let message_count: i64 = row.get(6)?;
                let parent_session_id: Option<String> = row.get(7)?;
                let project_root: Option<String> = row.get(8)?;

                let created_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&created_at_str)
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .with_timezone(&Utc);
                let updated_at: DateTime<Utc> = DateTime::parse_from_rfc3339(&updated_at_str)
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .with_timezone(&Utc);
                let status = parse_status(&status_str);

                Ok(SessionMetadata {
                    id,
                    title,
                    created_at,
                    updated_at,
                    status,
                    model,
                    message_count: message_count.max(0) as usize,
                    parent_session_id,
                    project_root,
                })
            })
            .map_err(|e| CoreError::SessionError(format!("查询子会话索引失败: {}", e)))?;

        let mut result = Vec::new();
        for row in rows {
            match row {
                Ok(meta) => result.push(meta),
                Err(e) => warn!("解析子会话索引行失败: {}", e),
            }
        }
        Ok(result)
    }
}

/// 解析 SessionStatus 字符串（容错处理历史数据）
///
/// R4.3b: 优先按 serde JSON 格式解析（带引号，如 "New"），
/// 失败时回退兼容旧版 Debug 格式（不带引号，如 New）。
/// 同时补全 WaitingForApproval 和 Paused 变体（此前缺失会导致回退为 New）。
fn parse_status(s: &str) -> SessionStatus {
    // 优先按 serde JSON 格式解析（新数据）
    if let Ok(status) = serde_json::from_str::<SessionStatus>(s) {
        return status;
    }
    // 回退兼容旧版 Debug 格式（历史数据）
    match s {
        "New" => SessionStatus::New,
        "Running" => SessionStatus::Running,
        "WaitingForUser" => SessionStatus::WaitingForUser,
        "WaitingForApproval" => SessionStatus::WaitingForApproval,
        "Paused" => SessionStatus::Paused,
        "Completed" => SessionStatus::Completed,
        "Error" => SessionStatus::Error,
        _ => {
            debug!("未知会话状态字符串，回退为 New: {}", s);
            SessionStatus::New
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_meta(id: &str, title: Option<&str>, updated_offset_secs: i64) -> SessionMetadata {
        SessionMetadata {
            id: id.to_string(),
            title: title.map(|s| s.to_string()),
            created_at: Utc::now(),
            updated_at: Utc::now() + chrono::Duration::seconds(updated_offset_secs),
            status: SessionStatus::Running,
            model: "test-model".to_string(),
            message_count: 3,
            parent_session_id: None,
            project_root: None,
        }
    }

    // ══════════════════════════════════════════════════════════════════
    // v1.0.438：会话按项目隔离
    //
    // 用户诉求：打开 A 项目时，对话历史下拉只显示**在 A 项目内工作**时
    // 产生的会话；新窗口 / 未打开项目 / 该项目下无对话 → 列表为空。
    //
    // 关键判据：`project_root` 列必须真的参与 WHERE 条件 ——
    // 旧实现是 list_all()（全量返回），跨项目泄露。
    // ══════════════════════════════════════════════════════════════════

    #[test]
    fn list_by_project_only_returns_that_project_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let idx = SqliteIndex::open(dir.path()).unwrap();

        let mut a1 = make_meta("a-1", Some("A 项目会话 1"), 10);
        a1.project_root = Some("e:/proj-a".to_string());
        let mut a2 = make_meta("a-2", Some("A 项目会话 2"), 20);
        a2.project_root = Some("e:/proj-a".to_string());
        let mut b1 = make_meta("b-1", Some("B 项目会话"), 30);
        b1.project_root = Some("e:/proj-b".to_string());
        // 旧会话：无项目标识
        let legacy = make_meta("legacy", Some("旧会话"), 40);

        for m in [&a1, &a2, &b1, &legacy] {
            idx.upsert(m).unwrap();
        }

        // A 项目只看到自己的 2 条
        let got = idx.list_by_project("e:/proj-a").unwrap();
        assert_eq!(
            got.len(),
            2,
            "A 项目应只看到 2 条会话（实际 {}）—— 跨项目泄露会让用户误开别的项目的对话",
            got.len()
        );
        assert!(
            got.iter().all(|m| m.id.starts_with('a')),
            "混入了其它项目的会话"
        );

        // B 项目只看到自己的 1 条
        let got_b = idx.list_by_project("e:/proj-b").unwrap();
        assert_eq!(got_b.len(), 1);
        assert_eq!(got_b[0].id, "b-1");

        // 未打开项目（空串）→ 空列表，绝不返回全部
        let got_none = idx.list_by_project("").unwrap();
        assert!(
            got_none.is_empty(),
            "未打开项目时必须返回空列表（新窗口的历史下拉应为空的），实际 {} 条",
            got_none.len()
        );

        // 不存在的项目 → 空列表
        assert!(idx
            .list_by_project("e:/never-worked-here")
            .unwrap()
            .is_empty());

        // 旧会话（project_root 为 NULL）不出现在任何项目下 ——
        // 无法确认归属，在任意项目展示都是噪声
        assert!(
            !idx.list_by_project("e:/proj-a")
                .unwrap()
                .iter()
                .any(|m| m.id == "legacy"),
            "旧会话（无项目标识）不应出现在任何项目的历史里"
        );
    }

    #[test]
    fn project_root_survives_upsert_and_reload() {
        // 回归：project_root 必须真的落库。此前只在内存结构体上加字段，
        // 若 upsert 的 SQL 漏了该列，隔离会「看起来生效」但重启后失效。
        let dir = tempfile::tempdir().unwrap();
        let idx = SqliteIndex::open(dir.path()).unwrap();
        let mut m = make_meta("p-1", Some("带项目"), 0);
        m.project_root = Some("e:/proj-x".to_string());
        idx.upsert(&m).unwrap();

        let got = idx.list_by_project("e:/proj-x").unwrap();
        assert_eq!(got.len(), 1, "project_root 未持久化，重启后隔离会失效");
        assert_eq!(
            got[0].project_root.as_deref(),
            Some("e:/proj-x"),
            "读回的 project_root 应与写入一致"
        );
    }

    #[test]
    fn migration_adds_project_root_column_to_legacy_db() {
        // 构造一个「旧版库」（无 project_root 列），验证打开时自动迁移补列，
        // 而不是因缺列直接报错 —— 升级用户的既有索引必须能用。
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("sessions.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE sessions (
                    id                TEXT PRIMARY KEY,
                    title             TEXT,
                    created_at        TEXT NOT NULL,
                    updated_at        TEXT NOT NULL,
                    status            TEXT NOT NULL,
                    model             TEXT NOT NULL,
                    message_count     INTEGER NOT NULL,
                    parent_session_id TEXT
                );
                "#,
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (id, title, created_at, updated_at, status, model, message_count)
                 VALUES ('old-1', '旧库会话', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '\"New\"', 'm', 1)",
                [],
            )
            .unwrap();
        }

        let idx = SqliteIndex::open(dir.path()).expect("旧库应能打开（自动迁移补列）");
        // 旧行迁移后 project_root 为 NULL → 不归属任何项目
        let all = idx.list_all().unwrap();
        assert_eq!(all.len(), 1, "旧库数据应保留");
        assert!(
            all[0].project_root.is_none(),
            "旧行迁移后 project_root 应为 NULL（不归属任何项目）"
        );
        // 按项目查不到它
        assert!(idx.list_by_project("e:/anything").unwrap().is_empty());
    }

    #[test]
    fn test_sqlite_open_and_schema() {
        let dir = tempfile::tempdir().unwrap();
        let idx = SqliteIndex::open(dir.path());
        assert!(idx.is_ok(), "打开索引失败: {:?}", idx.err());
        // 表已创建
        let idx = idx.unwrap();
        assert_eq!(idx.count().unwrap(), 0);
    }

    #[test]
    fn test_sqlite_upsert_and_list() {
        let dir = tempfile::tempdir().unwrap();
        let idx = SqliteIndex::open(dir.path()).unwrap();

        let m1 = make_meta("id-1", Some("会话1"), 100);
        let m2 = make_meta("id-2", Some("会话2"), 200);
        idx.upsert(&m1).unwrap();
        idx.upsert(&m2).unwrap();

        assert_eq!(idx.count().unwrap(), 2);

        let list = idx.list_all().unwrap();
        assert_eq!(list.len(), 2);
        // 按 updated_at 降序：m2 更晚，应在前
        assert_eq!(list[0].id, "id-2");
        assert_eq!(list[1].id, "id-1");
    }

    #[test]
    fn test_sqlite_upsert_replaces_existing() {
        let dir = tempfile::tempdir().unwrap();
        let idx = SqliteIndex::open(dir.path()).unwrap();

        let mut m = make_meta("id-1", Some("原标题"), 0);
        idx.upsert(&m).unwrap();
        assert_eq!(idx.count().unwrap(), 1);

        // 更新标题
        m.title = Some("新标题".to_string());
        m.message_count = 10;
        idx.upsert(&m).unwrap();
        // 仍是 1 条记录（ON CONFLICT 更新）
        assert_eq!(idx.count().unwrap(), 1);

        let list = idx.list_all().unwrap();
        assert_eq!(list[0].title, Some("新标题".to_string()));
        assert_eq!(list[0].message_count, 10);
    }

    #[test]
    fn test_sqlite_delete() {
        let dir = tempfile::tempdir().unwrap();
        let idx = SqliteIndex::open(dir.path()).unwrap();

        idx.upsert(&make_meta("id-1", Some("a"), 0)).unwrap();
        idx.upsert(&make_meta("id-2", Some("b"), 0)).unwrap();
        assert_eq!(idx.count().unwrap(), 2);

        idx.delete("id-1").unwrap();
        assert_eq!(idx.count().unwrap(), 1);

        let list = idx.list_all().unwrap();
        assert_eq!(list[0].id, "id-2");

        // 删除不存在的 id 不报错
        idx.delete("nonexistent").unwrap();
        assert_eq!(idx.count().unwrap(), 1);
    }

    #[test]
    fn test_sqlite_clear() {
        let dir = tempfile::tempdir().unwrap();
        let idx = SqliteIndex::open(dir.path()).unwrap();

        idx.upsert(&make_meta("id-1", None, 0)).unwrap();
        idx.upsert(&make_meta("id-2", None, 0)).unwrap();
        idx.clear().unwrap();
        assert_eq!(idx.count().unwrap(), 0);
    }

    #[test]
    fn test_sqlite_persists_across_connections() {
        let dir = tempfile::tempdir().unwrap();

        // 第一次连接写入
        {
            let idx = SqliteIndex::open(dir.path()).unwrap();
            idx.upsert(&make_meta("persist-1", Some("持久化测试"), 0))
                .unwrap();
        }

        // 第二次连接应能读到
        {
            let idx = SqliteIndex::open(dir.path()).unwrap();
            let list = idx.list_all().unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].id, "persist-1");
            assert_eq!(list[0].title, Some("持久化测试".to_string()));
        }
    }

    #[test]
    fn test_parse_status_all_variants() {
        assert!(matches!(parse_status("New"), SessionStatus::New));
        assert!(matches!(parse_status("Running"), SessionStatus::Running));
        assert!(matches!(
            parse_status("WaitingForUser"),
            SessionStatus::WaitingForUser
        ));
        assert!(matches!(
            parse_status("Completed"),
            SessionStatus::Completed
        ));
        assert!(matches!(parse_status("Error"), SessionStatus::Error));
        // 未知值回退为 New
        assert!(matches!(parse_status("Garbage"), SessionStatus::New));
        assert!(matches!(parse_status(""), SessionStatus::New));
    }
}
