//! # CnCoder CodeGraph — 代码知识图谱引擎
//!
//! 基于 tree-sitter 的语义代码知识图谱系统，从任意代码库构建
//! 符号节点与关系边的知识图谱，支持图遍历、影响分析、上下文构建。
//!
//! ## 核心能力
//!
//! - **代码提取**：使用 tree-sitter 解析 8+ 种语言，提取函数/类/结构体等符号
//! - **知识图谱**：SQLite 存储节点（21 种 NodeKind）与边（12 种 EdgeKind）
//! - **图遍历**：BFS/DFS、调用者/被调用者、影响半径、路径查找、循环依赖检测
//! - **上下文构建**：FTS5 全文搜索 + 图遍历 + 相关性评分
//! - **文件同步**：notify 文件监听 + 内容哈希增量同步
//!
//! ## 模块结构
//!
//! - [`types`]：核心数据类型（Node, Edge, NodeKind, EdgeKind）
//! - [`extractor`]：语言提取器 trait 与 tree-sitter 提取管线
//! - [`db`]：SQLite 存储层（schema、迁移、查询）
//! - [`graph`]：图遍历算法（BFS/DFS、callers/callees、impact）
//! - [`context`]：上下文构建器（搜索 + 遍历 + 评分）
//! - [`sync`]：文件同步（监听 + 增量更新）
//! - [`resolution`]：引用解析（未解析引用 → 图边）

pub mod types;
pub mod error;
pub mod db;
pub mod extractor;
pub mod graph;
pub mod context;
pub mod sync;
pub mod resolution;
pub mod facade;
pub mod background_indexer;
pub mod completion;

pub use types::*;
pub use error::CodeGraphError;
pub use db::DatabaseConnection;
pub use db::queries::{parse_search_query, ParsedSearchQuery};
pub use extractor::{LanguageExtractor, TreeSitterExtractor, ExtractionEngine};
pub use graph::{GraphTraverser, GraphQueryManager};
pub use context::{ContextBuilder, extract_symbols_from_query, format_context_as_markdown, format_context_as_json};
pub use sync::{SyncEngine, FileWatcher, WatchOptions, IndexProgress, IndexResult, SyncResult};
pub use resolution::{ReferenceResolver, ResolutionStats};
pub use facade::{CodeGraph, get_codegraph_dir, get_database_path, is_initialized, AutoSyncHandle, spawn_auto_sync_watcher};
