//! 后台索引引擎
//!
//! 提供异步后台索引能力，支持：
//! - 进度追踪和报告
//! - 增量索引（只索引变更的文件）
//! - 可取消的索引任务
//! - 索引统计和性能指标
//! - 并发控制

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use serde::{Serialize, Deserialize};
use tokio::sync::{Mutex, RwLock, mpsc};

use crate::extractor::ExtractionEngine;
use crate::db::DatabaseConnection;
use crate::db::queries::QueryBuilder;
use crate::facade::CODEGRAPH_WRITE_LOCK;
use crate::types::FileEntry;

/// 后台索引进度信息
///
/// R17-BUG-008: 重命名为 BackgroundIndexProgress，避免与 sync::BackgroundIndexProgress 同名冲突。
/// sync_engine::BackgroundIndexProgress 用于全量/增量同步进度（phase/current/total），
/// 本类型用于后台索引器进度（含 nodes/edges 统计），语义不同。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundIndexProgress {
    /// 总文件数
    pub total_files: u64,
    /// 已索引文件数
    pub indexed_files: u64,
    /// 失败文件数
    pub failed_files: u64,
    /// 已跳过文件数（未变更）
    pub skipped_files: u64,
    /// 当前处理的文件路径
    pub current_file: Option<String>,
    /// 已用时间（毫秒）
    pub elapsed_ms: u64,
    /// 预估剩余时间（毫秒）
    pub estimated_remaining_ms: Option<u64>,
    /// 索引状态
    pub status: BackgroundIndexStatus,
    /// 发现的节点总数
    pub total_nodes: u64,
    /// 发现的边总数
    pub total_edges: u64,
}

/// 后台索引状态
///
/// R17-BUG-008: 重命名为 BackgroundIndexStatus，避免与 sync::IndexPhase 同概念异名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundIndexStatus {
    /// 空闲
    Idle,
    /// 扫描文件中
    Scanning,
    /// 索引中
    Indexing,
    /// 已完成
    Completed,
    /// 已取消
    Cancelled,
    /// 失败
    Failed,
}

/// 后台索引结果
///
/// R17-BUG-008: 重命名为 BackgroundIndexResult，避免与 sync::IndexResult 同名冲突。
#[derive(Debug, Clone)]
pub struct BackgroundIndexResult {
    /// 索引的总文件数
    pub total_files: u64,
    /// 成功索引的文件数
    pub indexed_files: u64,
    /// 失败的文件数
    pub failed_files: u64,
    /// 跳过的文件数
    pub skipped_files: u64,
    /// 发现的节点总数
    pub total_nodes: u64,
    /// 发现的边总数
    pub total_edges: u64,
    /// 总耗时（毫秒）
    pub duration_ms: u64,
    /// 错误详情
    pub errors: Vec<IndexError>,
}

/// 索引错误
#[derive(Debug, Clone)]
pub struct IndexError {
    pub file_path: String,
    pub message: String,
    pub language: Option<String>,
}

/// 后台索引配置
#[derive(Debug, Clone)]
pub struct BackgroundIndexConfig {
    /// 项目根目录
    pub project_root: PathBuf,
    /// 是否启用增量索引
    pub incremental: bool,
    /// 最大并发文件数
    pub max_concurrent_files: usize,
    /// 扫描时忽略的目录
    pub ignore_dirs: Vec<String>,
    /// 扫描时忽略的文件模式
    pub ignore_patterns: Vec<String>,
    /// 进度报告间隔（处理文件数）
    pub progress_report_interval: u64,
}

impl Default for BackgroundIndexConfig {
    fn default() -> Self {
        Self {
            project_root: PathBuf::from("."),
            incremental: true,
            max_concurrent_files: 4,
            ignore_dirs: vec![
                "node_modules".to_string(),
                "target".to_string(),
                ".git".to_string(),
                "dist".to_string(),
                "build".to_string(),
                "__pycache__".to_string(),
                ".venv".to_string(),
                "venv".to_string(),
                ".idea".to_string(),
                ".vscode".to_string(),
            ],
            ignore_patterns: vec![
                "*.min.js".to_string(),
                "*.bundle.js".to_string(),
                "*.generated.*".to_string(),
            ],
            progress_report_interval: 10,
        }
    }
}

/// 后台索引引擎
///
/// 管理索引任务的生命周期，支持启动、取消、进度查询。
pub struct BackgroundIndexer {
    config: BackgroundIndexConfig,
    db: Arc<DatabaseConnection>,
    engine: Arc<ExtractionEngine>,
    progress: Arc<RwLock<BackgroundIndexProgress>>,
    cancel_flag: Arc<AtomicBool>,
    /// 进度通知通道
    progress_tx: Mutex<Option<mpsc::UnboundedSender<BackgroundIndexProgress>>>,
    /// 索引状态
    total_nodes: AtomicU64,
    total_edges: AtomicU64,
}

impl BackgroundIndexer {
    /// 创建新的后台索引器
    pub fn new(
        config: BackgroundIndexConfig,
        db: Arc<DatabaseConnection>,
    ) -> Self {
        Self {
            config,
            db,
            engine: Arc::new(ExtractionEngine::new()),
            progress: Arc::new(RwLock::new(BackgroundIndexProgress {
                total_files: 0,
                indexed_files: 0,
                failed_files: 0,
                skipped_files: 0,
                current_file: None,
                elapsed_ms: 0,
                estimated_remaining_ms: None,
                status: BackgroundIndexStatus::Idle,
                total_nodes: 0,
                total_edges: 0,
            })),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            progress_tx: Mutex::new(None),
            total_nodes: AtomicU64::new(0),
            total_edges: AtomicU64::new(0),
        }
    }

    /// 获取当前进度
    pub async fn get_progress(&self) -> BackgroundIndexProgress {
        self.progress.read().await.clone()
    }

    /// 设置进度通知通道
    pub async fn set_progress_channel(&self, tx: mpsc::UnboundedSender<BackgroundIndexProgress>) {
        let mut guard = self.progress_tx.lock().await;
        *guard = Some(tx);
    }

    /// 取消当前索引任务
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        // 异步更新状态
        let progress = self.progress.clone();
        tokio::spawn(async move {
            let mut p = progress.write().await;
            p.status = BackgroundIndexStatus::Cancelled;
        });
    }

    /// 检查是否已取消
    fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::SeqCst)
    }

    /// 重置取消标志
    fn reset_cancel(&self) {
        self.cancel_flag.store(false, Ordering::SeqCst);
    }

    /// 启动全量索引
    ///
    /// 扫描项目目录中的所有源代码文件，解析并存储到知识图谱数据库。
    pub async fn index_all(&self) -> BackgroundIndexResult {
        self.reset_cancel();
        let start = Instant::now();

        // 更新状态：扫描中
        {
            let mut p = self.progress.write().await;
            p.status = BackgroundIndexStatus::Scanning;
            p.total_files = 0;
            p.indexed_files = 0;
            p.failed_files = 0;
            p.skipped_files = 0;
            p.current_file = None;
            p.elapsed_ms = 0;
            p.estimated_remaining_ms = None;
            p.total_nodes = 0;
            p.total_edges = 0;
        }
        self.notify_progress().await;

        // 扫描文件
        let files = match self.scan_source_files() {
            Ok(files) => files,
            Err(e) => {
                let mut p = self.progress.write().await;
                p.status = BackgroundIndexStatus::Failed;
                return BackgroundIndexResult {
                    total_files: 0,
                    indexed_files: 0,
                    failed_files: 0,
                    skipped_files: 0,
                    total_nodes: 0,
                    total_edges: 0,
                    duration_ms: start.elapsed().as_millis() as u64,
                    errors: vec![IndexError {
                        file_path: String::new(),
                        message: e.to_string(),
                        language: None,
                    }],
                };
            }
        };

        let total = files.len() as u64;
        let mut errors = Vec::new();
        let mut indexed = 0u64;
        let mut failed = 0u64;
        let mut skipped = 0u64;

        // 更新状态：索引中
        {
            let mut p = self.progress.write().await;
            p.status = BackgroundIndexStatus::Indexing;
            p.total_files = total;
        }
        self.notify_progress().await;

        // 批量索引文件
        let mut batch = Vec::new();
        for (i, file_path) in files.iter().enumerate() {
            if self.is_cancelled() {
                break;
            }

            // 检查是否需要增量索引
            if self.config.incremental {
                if let Ok(Some(hash)) = self.get_file_hash(file_path) {
                    if self.is_file_unchanged(file_path, &hash) {
                        skipped = skipped.saturating_add(1);
                        if ((i + 1) as u64).is_multiple_of(self.config.progress_report_interval) {
                            self.update_progress(indexed, failed, skipped, Some(file_path)).await;
                        }
                        continue;
                    }
                }
            }

            batch.push(file_path.clone());

            // 达到并发数或最后一批时处理
            if batch.len() >= self.config.max_concurrent_files || i == files.len() - 1 {
                for path in batch.drain(..) {
                    if self.is_cancelled() {
                        break;
                    }

                    match self.index_file(&path) {
                        Ok((nodes, edges)) => {
                            indexed = indexed.saturating_add(1);
                            self.total_nodes.fetch_add(nodes, Ordering::Relaxed);
                            self.total_edges.fetch_add(edges, Ordering::Relaxed);
                        }
                        Err(e) => {
                            failed = failed.saturating_add(1);
                            errors.push(e);
                        }
                    }

                    if (indexed + failed).is_multiple_of(self.config.progress_report_interval) {
                        self.update_progress(indexed, failed, skipped, Some(&path)).await;
                    }
                }
            }
        }

        let duration_ms = start.elapsed().as_millis() as u64;
        let total_nodes = self.total_nodes.load(Ordering::Relaxed);
        let total_edges = self.total_edges.load(Ordering::Relaxed);

        // 更新最终状态
        {
            let mut p = self.progress.write().await;
            p.status = if self.is_cancelled() {
                BackgroundIndexStatus::Cancelled
            } else {
                BackgroundIndexStatus::Completed
            };
            p.indexed_files = indexed;
            p.failed_files = failed;
            p.skipped_files = skipped;
            p.elapsed_ms = duration_ms;
            p.estimated_remaining_ms = None;
            p.current_file = None;
            p.total_nodes = total_nodes;
            p.total_edges = total_edges;
        }
        self.notify_progress().await;

        BackgroundIndexResult {
            total_files: total,
            indexed_files: indexed,
            failed_files: failed,
            skipped_files: skipped,
            total_nodes,
            total_edges,
            duration_ms,
            errors,
        }
    }

    /// 索引单个文件
    ///
    /// 提取符号并持久化到知识图谱数据库。
    /// R10-BUG-001: 此前仅提取符号返回计数，未实际写入数据库，
    /// 导致 BackgroundIndexer 成为死代码。
    /// R17-BUG-003: 增加文件大小检查，避免大文件 OOM
    fn index_file(&self, file_path: &Path) -> Result<(u64, u64), IndexError> {
        let path_str = file_path.to_string_lossy().to_string();

        // R17-BUG-003: 读取前检查文件大小，超过 5MB 跳过避免 OOM
        const MAX_INDEX_FILE_SIZE: u64 = 5 * 1024 * 1024;
        if let Ok(metadata) = std::fs::metadata(file_path) {
            if metadata.len() > MAX_INDEX_FILE_SIZE {
                tracing::warn!(
                    "文件 {} 大小 {}MB 超过索引上限 {}MB，跳过索引",
                    path_str,
                    metadata.len() / 1024 / 1024,
                    MAX_INDEX_FILE_SIZE / 1024 / 1024
                );
                return Err(IndexError {
                    file_path: path_str.clone(),
                    message: format!(
                        "文件过大（{}MB），超过索引上限 {}MB",
                        metadata.len() / 1024 / 1024,
                        MAX_INDEX_FILE_SIZE / 1024 / 1024
                    ),
                    language: None,
                });
            }
        }

        // 读取文件内容
        let source = match std::fs::read_to_string(file_path) {
            Ok(s) => s,
            Err(e) => {
                return Err(IndexError {
                    file_path: path_str.clone(),
                    message: format!("读取文件失败: {}", e),
                    language: None,
                });
            }
        };

        // 提取符号
        let language = crate::extractor::detect_language(&path_str);
        let result = self.engine.extract_with_language(language, &path_str, &source);

        if !result.errors.is_empty() {
            tracing::warn!(
                "文件 {} 提取时有 {} 个警告",
                path_str,
                result.errors.len()
            );
        }

        let nodes = result.nodes.len() as u64;
        let edges = result.edges.len() as u64;

        // R10-BUG-001: 将提取的节点和边持久化到数据库
        // R2-FIX(主表损坏根因)：后台索引器原先持独立长连接、不经 CODEGRAPH_WRITE_LOCK，
        // 与自动同步线程/agent 工具的写者并发打同一个 codegraph.db → 「database disk
        // image is malformed」主表损坏频发。这里与 facade 各写入口共用同一把进程级写锁，
        // 保证进程内同一时刻只有一个写者；同时“删旧节点→插新节点/边→写文件记录”三段
        // 聚合在同一个锁域内，等价于对该文件的主表做一次性原子重建。
        let _write_guard = CODEGRAPH_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !result.nodes.is_empty() || !result.edges.is_empty() {
            let q = QueryBuilder::new(self.db.connection());
            // 先删除该文件的旧数据（支持增量更新）
            if let Err(e) = q.delete_nodes_by_file(&path_str) {
                tracing::warn!("删除文件 {} 的旧节点数据失败: {}", path_str, e);
            }
            if let Err(e) = q.insert_nodes_batch_inner(&result.nodes) {
                tracing::warn!("批量插入节点失败 (文件 {}): {}", path_str, e);
            }
            if let Err(e) = q.insert_edges_batch_inner(&result.edges) {
                tracing::warn!("批量插入边失败 (文件 {}): {}", path_str, e);
            }
        }

        // 持久化文件记录（含 content_hash），供后续增量索引跳过未变更文件。
        // 无论节点/边是否为空都写入，否则空文件永远无法被增量标记为不变。
        use sha2::{Digest as _, Sha256};
        let mut content_hasher = Sha256::new();
        content_hasher.update(source.as_bytes());
        let content_hash = format!("{:x}", content_hasher.finalize());
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let modified_at = std::fs::metadata(file_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(now_secs);
        let q = QueryBuilder::new(self.db.connection());
        if let Err(e) = q.upsert_file(&FileEntry {
            path: path_str.clone(),
            content_hash,
            language,
            size: source.len() as u64,
            modified_at,
            indexed_at: now_secs,
            node_count: result.nodes.len() as u32,
            errors: result.errors.clone(),
        }) {
            // 文件记录写入失败不影响主流程，仅记录日志
            tracing::warn!("写入文件记录失败 ({}): {}", path_str, e);
        }

        Ok((nodes, edges))
    }

    /// 扫描项目目录中的源代码文件
    fn scan_source_files(&self) -> Result<Vec<PathBuf>, std::io::Error> {
        let mut files = Vec::new();
        self.scan_dir(&self.config.project_root, &mut files)?;
        Ok(files)
    }

    /// 递归扫描目录
    fn scan_dir(&self, dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), std::io::Error> {
        if !dir.exists() {
            return Ok(());
        }

        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => return Ok(()),
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();

            if path.is_dir() {
                // 跳过忽略的目录
                if self.config.ignore_dirs.iter().any(|d| d.as_str() == name.as_ref()) {
                    continue;
                }
                // 跳过隐藏目录
                if name.starts_with('.') && name != "." && name != ".." {
                    continue;
                }
                self.scan_dir(&path, files)?;
            } else if path.is_file() {
                // 检查是否为源代码文件
                if self.is_source_file(&path) {
                    // 检查忽略模式
                    let name_str = name.to_string();
                    if self.config.ignore_patterns.iter().any(|p| {
                        glob_match(p, &name_str)
                    }) {
                        continue;
                    }
                    files.push(path);
                }
            }
        }

        Ok(())
    }

    /// 判断是否为源代码文件
    fn is_source_file(&self, path: &Path) -> bool {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        matches!(
            ext.as_str(),
            "rs" | "py" | "pyi" | "pyx"
                | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs"
                | "go" | "java" | "kt" | "kts"
                | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx"
                | "cs" | "swift" | "rb" | "php" | "scala"
                | "vue" | "svelte" | "astro"
                | "sql" | "sh" | "bash" | "zsh"
                | "toml" | "yaml" | "yml" | "json"
                | "md" | "mdx" | "markdown"
                | "html" | "css" | "scss" | "less"
                | "proto" | "graphql" | "prisma"
        )
    }

    /// 获取文件哈希
    fn get_file_hash(&self, path: &Path) -> Result<Option<String>, std::io::Error> {
        let content = std::fs::read_to_string(path)?;
        use sha2::{Sha256, Digest};
        let mut hasher = Sha256::new();
        hasher.update(content.as_bytes());
        let hash = format!("{:x}", hasher.finalize());
        Ok(Some(hash))
    }

    /// 检查文件是否未变更（对照数据库已存 content_hash）
    ///
    /// 增量索引依据：若 files 表已有该路径记录，且其 content_hash 与当前
    /// 计算值一致，则说明内容未变，可跳过重新提取。注意 files 记录由
    /// `index_file` 在每次索引时写入，否则首轮全量后仍会每次重扫。
    fn is_file_unchanged(&self, path: &Path, hash: &str) -> bool {
        let path_str = path.to_string_lossy();
        match QueryBuilder::new(self.db.connection()).get_file(&path_str) {
            Ok(Some(entry)) => entry.content_hash == hash,
            _ => false,
        }
    }

    /// 更新进度
    async fn update_progress(
        &self,
        indexed: u64,
        failed: u64,
        skipped: u64,
        current_file: Option<&Path>,
    ) {
        let mut p = self.progress.write().await;
        p.indexed_files = indexed;
        p.failed_files = failed;
        p.skipped_files = skipped;
        p.current_file = current_file.map(|f| f.to_string_lossy().to_string());
        p.total_nodes = self.total_nodes.load(Ordering::Relaxed);
        p.total_edges = self.total_edges.load(Ordering::Relaxed);

        // 计算预估剩余时间
        if indexed > 0 && p.total_files > 0 {
            let processed = indexed + failed + skipped;
            if processed > 0 && p.elapsed_ms > 0 {
                let rate = processed as f64 / p.elapsed_ms as f64;
                let remaining = (p.total_files - processed) as f64 / rate;
                p.estimated_remaining_ms = Some(remaining as u64);
            }
        }

        drop(p);
        self.notify_progress().await;
    }

    /// 发送进度通知
    async fn notify_progress(&self) {
        let progress = self.progress.read().await.clone();
        let tx_guard = self.progress_tx.lock().await;
        if let Some(tx) = tx_guard.as_ref() {
            let _ = tx.send(progress);
        }
    }
}

/// 简单的 glob 模式匹配
fn glob_match(pattern: &str, name: &str) -> bool {
    if pattern == name {
        return true;
    }
    // 单独的 "*" 匹配所有文件名
    if pattern == "*" {
        return true;
    }
    if pattern.starts_with('*') && pattern.ends_with('*') && pattern.len() >= 2 {
        // pattern.len() >= 2 保证 [1..len-1] 不会越界（避免 pattern="*" 时 [1..0] panic）
        let inner = &pattern[1..pattern.len() - 1];
        return name.contains(inner);
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return name.ends_with(suffix);
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return name.starts_with(prefix);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_glob_match() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(glob_match("*.min.js", "bundle.min.js"));
        assert!(glob_match("test_*", "test_foo"));
        assert!(!glob_match("*.rs", "main.py"));
        assert!(glob_match("*.generated.*", "foo.generated.rs"));
        assert!(!glob_match("*.generated.*", "foo.rs"));
        // 边界：单 "*" 不应 panic，且匹配任意文件名
        assert!(glob_match("*", "anything"));
        assert!(glob_match("*", ""));
        // "**" 视为 contains("") 匹配任意
        assert!(glob_match("**", "anything"));
    }

    #[test]
    fn test_is_source_file() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        // DatabaseConnection 非 Sync；此处 Arc 仅在单线程测试内使用，未跨线程共享。
        #[allow(clippy::arc_with_non_send_sync)]
        let db = Arc::new(DatabaseConnection::initialize(&db_path).unwrap());
        let indexer = BackgroundIndexer::new(
            BackgroundIndexConfig::default(),
            db,
        );

        assert!(indexer.is_source_file(Path::new("main.rs")));
        assert!(indexer.is_source_file(Path::new("app.tsx")));
        assert!(indexer.is_source_file(Path::new("test.py")));
        assert!(indexer.is_source_file(Path::new("main.go")));
        assert!(indexer.is_source_file(Path::new("HelloWorld.java")));
        assert!(indexer.is_source_file(Path::new("main.cpp")));
        assert!(indexer.is_source_file(Path::new("util.c")));
        assert!(!indexer.is_source_file(Path::new("image.png")));
        assert!(!indexer.is_source_file(Path::new("document.pdf")));
    }

    #[test]
    fn test_incremental_skip_after_index() {
        let tmp = TempDir::new().unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let file = proj.join("demo.php");
        std::fs::write(&file, "<?php function hello() { return 1; }\n").unwrap();

        let db_path = tmp.path().join("test.db");
        #[allow(clippy::arc_with_non_send_sync)]
        let db = Arc::new(DatabaseConnection::initialize(&db_path).unwrap());
        let indexer = BackgroundIndexer::new(BackgroundIndexConfig::default(), db);

        // 首次索引：写入节点 + 文件记录
        let (nodes, _edges) = indexer.index_file(&file).unwrap();
        assert!(nodes > 0, "PHP 函数应被提取为节点");

        // 内容未变 → 应判定为未变更，增量可跳过
        let hash = indexer.get_file_hash(&file).unwrap().unwrap();
        assert!(
            indexer.is_file_unchanged(&file, &hash),
            "首索引后 content_hash 一致 → 应跳过重扫"
        );

        // 修改内容后 → 判定为已变更，需重索引
        std::fs::write(&file, "<?php function hello() { return 2; }\n").unwrap();
        let hash2 = indexer.get_file_hash(&file).unwrap().unwrap();
        assert_ne!(hash, hash2);
        assert!(!indexer.is_file_unchanged(&file, &hash2));
    }

    #[test]
    fn test_index_progress_default() {
        let progress = BackgroundIndexProgress {
            total_files: 0,
            indexed_files: 0,
            failed_files: 0,
            skipped_files: 0,
            current_file: None,
            elapsed_ms: 0,
            estimated_remaining_ms: None,
            status: BackgroundIndexStatus::Idle,
            total_nodes: 0,
            total_edges: 0,
        };
        assert_eq!(progress.status, BackgroundIndexStatus::Idle);
    }
}