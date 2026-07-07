//! 文件同步模块
//!
//! 对应 codegraph 的 src/sync/
//!
//! 提供文件系统与图谱数据库的同步能力：
//!
//! ## 模块结构
//!
//! - [`scanner`]：文件扫描器 —— 遍历项目目录，返回源文件列表
//! - [`sync_engine`]：同步引擎 —— 全量索引 + 增量同步
//! - [`watcher`]：文件监听器 —— notify 驱动的去抖同步

pub mod scanner;
pub mod sync_engine;
pub mod watcher;

pub use scanner::{scan_directory, scan_directory_simple, is_source_file};
pub use sync_engine::{SyncEngine, IndexProgress, IndexPhase, IndexResult, SyncResult, hash_content};
pub use watcher::{FileWatcher, WatchOptions, PendingFile};
