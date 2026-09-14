//! SQLite 数据库连接管理
//!
//! 对应 codegraph 的 src/db/index.ts

pub mod schema;
pub mod queries;
pub mod models;

use rusqlite::Connection;
use std::path::{Path, PathBuf};
use crate::error::{CodeGraphError, CodeGraphResult};

/// SQLite 数据库连接管理器
pub struct DatabaseConnection {
    conn: Connection,
    db_path: PathBuf,
}

impl DatabaseConnection {
    /// 初始化新数据库
    pub fn initialize(db_path: &Path) -> CodeGraphResult<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(db_path)?;
        let db = Self {
            conn,
            db_path: db_path.to_path_buf(),
        };

        db.configure_pragmas()?;
        db.conn.execute_batch(schema::SCHEMA_SQL)?;

        tracing::info!("CodeGraph 数据库已初始化: {}", db_path.display());
        Ok(db)
    }

    /// 打开现有数据库
    pub fn open(db_path: &Path) -> CodeGraphResult<Self> {
        if !db_path.exists() {
            return Err(CodeGraphError::DatabaseError(format!(
                "数据库不存在: {}",
                db_path.display()
            )));
        }

        let conn = Connection::open(db_path)?;
        let db = Self {
            conn,
            db_path: db_path.to_path_buf(),
        };

        db.configure_pragmas()?;
        Ok(db)
    }

    /// 初始化或打开（自动判断）
    pub fn open_or_initialize(db_path: &Path) -> CodeGraphResult<Self> {
        if db_path.exists() {
            Self::open(db_path)
        } else {
            Self::initialize(db_path)
        }
    }

    fn configure_pragmas(&self) -> CodeGraphResult<()> {
        self.conn.pragma_update(None, "busy_timeout", 5000)?;
        self.conn.pragma_update(None, "foreign_keys", "ON")?;
        self.conn.pragma_update(None, "journal_mode", "WAL")?;
        self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        self.conn.pragma_update(None, "cache_size", -64000)?;
        self.conn.pragma_update(None, "temp_store", "MEMORY")?;
        // R47-根因修复：禁用 mmap（mmap_size=0）。
        // 背景全量索引/增量同步会在会话运行时与 codegraph_search 并发写同一 SQLite 文件。
        // 此前的 mmap_size=256MB 使读连接把 db 页映射进内存；当并发写方通过 WAL 提交/checkpoint
        // 时，只读方映射到的旧页变脏，会在查询期暴露为反复出现的 `database disk image is malformed`
        // （即便 open_self_healing 重建，重建的同时又被背景写方重新写坏，故"自愈后仍复发"）。
        // WAL 本身给只读方一致快照，无需 mmap 也不会阻塞；禁用 mmap 彻底消除该抖动性损坏来源。
        self.conn.pragma_update(None, "mmap_size", 0)?;
        Ok(())
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// 获取数据库文件大小
    pub fn db_size(&self) -> u64 {
        std::fs::metadata(&self.db_path).map(|m| m.len()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::*;
    use tempfile::TempDir;

    #[test]
    fn test_initialize_database() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        let _db = DatabaseConnection::initialize(&db_path).unwrap();
        assert!(db_path.exists());
    }

    #[test]
    fn test_open_existing_database() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");

        DatabaseConnection::initialize(&db_path).unwrap();
        let db = DatabaseConnection::open(&db_path).unwrap();
        assert!(db.connection().prepare("SELECT count(*) FROM nodes").is_ok());
    }

    #[test]
    fn test_insert_and_query_node() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();

        let node = Node {
            id: "test_id_1".to_string(),
            kind: NodeKind::Function,
            name: "test_func".to_string(),
            qualified_name: "src/main.rs::test_func".to_string(),
            file_path: "src/main.rs".to_string(),
            language: Language::Rust,
            start_line: 10,
            end_line: 20,
            start_column: 0,
            end_column: 1,
            is_exported: true,
            updated_at: 1234567890,
            ..Default::default()
        };

        let queries = queries::QueryBuilder::new(db.connection());
        queries.insert_node(&node).unwrap();

        let retrieved = queries.get_node_by_id("test_id_1").unwrap();
        assert!(retrieved.is_some());
        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.name, "test_func");
        assert_eq!(retrieved.kind, NodeKind::Function);
        assert_eq!(retrieved.language, Language::Rust);
        assert!(retrieved.is_exported);
    }

    #[test]
    fn test_insert_and_query_edge() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();

        let queries = queries::QueryBuilder::new(db.connection());

        let node_a = Node {
            id: "node_a".to_string(),
            kind: NodeKind::Function,
            name: "func_a".to_string(),
            qualified_name: "src/a.rs::func_a".to_string(),
            file_path: "src/a.rs".to_string(),
            language: Language::Rust,
            updated_at: 1234567890,
            ..Default::default()
        };
        let node_b = Node {
            id: "node_b".to_string(),
            kind: NodeKind::Function,
            name: "func_b".to_string(),
            qualified_name: "src/b.rs::func_b".to_string(),
            file_path: "src/b.rs".to_string(),
            language: Language::Rust,
            updated_at: 1234567890,
            ..Default::default()
        };

        queries.insert_node(&node_a).unwrap();
        queries.insert_node(&node_b).unwrap();

        let edge = Edge {
            source: "node_a".to_string(),
            target: "node_b".to_string(),
            kind: EdgeKind::Calls,
            line: Some(15),
            provenance: Some(EdgeProvenance::TreeSitter),
            ..Default::default()
        };
        queries.insert_edge(&edge).unwrap();

        let outgoing = queries.get_outgoing_edges("node_a", None).unwrap();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].kind, EdgeKind::Calls);

        let incoming = queries.get_incoming_edges("node_b", None).unwrap();
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].source, "node_a");
    }

    #[test]
    fn test_fts5_search() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();

        let queries = queries::QueryBuilder::new(db.connection());

        let node = Node {
            id: "fts_test_1".to_string(),
            kind: NodeKind::Function,
            name: "calculate_total_price".to_string(),
            qualified_name: "src/cart.rs::calculate_total_price".to_string(),
            file_path: "src/cart.rs".to_string(),
            language: Language::Rust,
            docstring: Some("Calculate the total price of items in cart".to_string()),
            updated_at: 1234567890,
            ..Default::default()
        };
        queries.insert_node(&node).unwrap();

        let results = queries
            .search_nodes("calculate", &SearchOptions::default())
            .unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].node.name, "calculate_total_price");
    }

    #[test]
    fn test_file_entry_crud() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();

        let queries = queries::QueryBuilder::new(db.connection());

        let file = FileEntry {
            path: "src/main.rs".to_string(),
            content_hash: "abc123".to_string(),
            language: Language::Rust,
            size: 1024,
            modified_at: 1234567890,
            indexed_at: 1234567891,
            node_count: 5,
            errors: Vec::new(),
        };
        queries.upsert_file(&file).unwrap();

        let retrieved = queries.get_file("src/main.rs").unwrap();
        assert!(retrieved.is_some());
        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.content_hash, "abc123");
        assert_eq!(retrieved.node_count, 5);

        let all_files = queries.get_all_files().unwrap();
        assert_eq!(all_files.len(), 1);

        queries.delete_file("src/main.rs").unwrap();
        let after_delete = queries.get_file("src/main.rs").unwrap();
        assert!(after_delete.is_none());
    }
}
