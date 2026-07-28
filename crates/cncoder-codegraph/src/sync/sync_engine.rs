//! 同步引擎
//!
//! 对应 codegraph 的 src/extraction/index.ts 中 `ExtractionOrchestrator.indexAll/sync`
//!
//! 负责将项目文件同步到图谱数据库：
//! - `index_all`：全量索引（首次或重建）
//! - `sync`：增量同步（基于内容哈希检测变更）

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use sha2::{Sha256, Digest};

use crate::db::queries::QueryBuilder;
use crate::error::{CodeGraphError, CodeGraphResult};
use crate::extractor::{detect_language, ExtractionEngine};
use crate::resolution::ReferenceResolver;
use crate::types::{ExtractionError, ErrorSeverity, FileEntry};

/// R13-F9: 读取文件并剥离 UTF-8 BOM（\u{FEFF}）。
///
/// Windows 上 Visual Studio / Notepad 保存的文件常带 BOM，
/// `fs::read_to_string` 会将 BOM 作为 \u{FEFF} 保留在字符串开头，
/// 导致 tree-sitter 解析异常或首符号提取错误。
///
/// R17-BUG-004: 增加文件大小检查，避免大文件 OOM
fn read_to_string_no_bom(path: &Path) -> std::io::Result<String> {
    // R17-BUG-004: 与 background_indexer 保持一致的 5MB 上限
    const MAX_SYNC_FILE_SIZE: u64 = 5 * 1024 * 1024;
    if let Ok(metadata) = fs::metadata(path) {
        if metadata.len() > MAX_SYNC_FILE_SIZE {
            tracing::warn!(
                "文件 {} 大小 {}MB 超过同步上限 {}MB，跳过",
                path.display(),
                metadata.len() / 1024 / 1024,
                MAX_SYNC_FILE_SIZE / 1024 / 1024
            );
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "文件过大（{}MB），超过同步上限 {}MB",
                    metadata.len() / 1024 / 1024,
                    MAX_SYNC_FILE_SIZE / 1024 / 1024
                ),
            ));
        }
    }
    let content = fs::read_to_string(path)?;
    Ok(content.strip_prefix('\u{feff}').map(|s| s.to_string()).unwrap_or(content))
}
use crate::sync::scanner::scan_directory;

/// 索引进度回调
#[derive(Debug, Clone)]
pub struct IndexProgress {
    pub phase: IndexPhase,
    pub current: usize,
    pub total: usize,
    pub current_file: Option<String>,
}

/// 索引阶段
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexPhase {
    Scanning,
    Parsing,
    Done,
}

/// 全量索引结果
#[derive(Debug, Clone, Default)]
pub struct IndexResult {
    pub success: bool,
    pub files_indexed: usize,
    pub files_skipped: usize,
    pub files_errored: usize,
    pub nodes_created: usize,
    pub edges_created: usize,
    pub errors: Vec<ExtractionError>,
    pub duration_ms: u64,
}

/// 增量同步结果
#[derive(Debug, Clone, Default)]
pub struct SyncResult {
    pub success: bool,
    pub files_checked: usize,
    pub files_added: usize,
    pub files_modified: usize,
    pub files_removed: usize,
    pub files_skipped: usize,
    pub nodes_updated: usize,
    pub changed_files: Vec<String>,
    pub duration_ms: u64,
}

/// 计算内容的 SHA256 哈希（对应 codegraph 的 `hashContent`）
pub fn hash_content(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let hash = hasher.finalize();
    hash.iter().map(|b| format!("{:02x}", b)).collect()
}

/// 获取文件的修改时间（Unix 秒）
fn get_modified_at(path: &Path) -> Option<i64> {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
}

/// 同步引擎：将项目文件同步到图谱数据库
pub struct SyncEngine {
    project_root: PathBuf,
}

impl SyncEngine {
    /// 创建新的同步引擎
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
        }
    }

    /// 全量索引：扫描并索引项目中的所有源文件
    pub fn index_all<F>(
        &self,
        queries: &QueryBuilder,
        engine: &ExtractionEngine,
        on_progress: Option<F>,
    ) -> CodeGraphResult<IndexResult>
    where
        F: FnMut(&IndexProgress),
    {
        let start = Instant::now();
        let mut result = IndexResult::default();
        let mut progress_fn: Option<F> = on_progress;

        // 阶段 1：扫描文件
        if let Some(ref mut f) = progress_fn {
            f(&IndexProgress {
                phase: IndexPhase::Scanning,
                current: 0,
                total: 0,
                current_file: None,
            });
        }

        let files = scan_directory(&self.project_root, |current, file| {
            if let Some(ref mut f) = progress_fn {
                f(&IndexProgress {
                    phase: IndexPhase::Scanning,
                    current,
                    total: 0,
                    current_file: Some(file.to_string()),
                });
            }
        });

        let total = files.len();

        // 阶段 2：解析文件
        if let Some(ref mut f) = progress_fn {
            f(&IndexProgress {
                phase: IndexPhase::Parsing,
                current: 0,
                total,
                current_file: None,
            });
        }

        for (idx, rel_path) in files.iter().enumerate() {
            if let Some(ref mut f) = progress_fn {
                f(&IndexProgress {
                    phase: IndexPhase::Parsing,
                    current: idx + 1,
                    total,
                    current_file: Some(rel_path.clone()),
                });
            }

            let full_path = self.project_root.join(rel_path);
            let content = match read_to_string_no_bom(&full_path) {
                Ok(c) => c,
                Err(e) => {
                    result.files_errored += 1;
                    result.errors.push(ExtractionError {
                        message: format!("Failed to read {}: {}", rel_path, e),
                        file_path: Some(rel_path.clone()),
                        line: None,
                        column: None,
                        severity: ErrorSeverity::Error,
                        code: Some("read_failed".to_string()),
                    });
                    continue;
                }
            };

            let extraction = engine.extract_file(rel_path, &content);
            if !extraction.errors.is_empty() {
                result.files_errored += 1;
                result.errors.extend(extraction.errors.clone());
            } else {
                result.files_indexed += 1;
            }

            // 准备文件记录数据
            let content_hash = hash_content(&content);
            let size = content.len() as u64;
            let modified_at = get_modified_at(&full_path).unwrap_or(0);
            let indexed_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let language = detect_language(rel_path);

            // T2: 在事务中执行所有写入，保证原子性
            let node_count = extraction.nodes.len();
            let edges_count = extraction.edges.len();
            let errors = extraction.errors.clone();
            queries.with_transaction(|q| {
                // 写入节点和边
                if !extraction.nodes.is_empty() {
                    q.insert_nodes_batch_inner(&extraction.nodes)?;
                }
                if !extraction.edges.is_empty() {
                    q.insert_edges_batch_inner(&extraction.edges)?;
                }

                // 写入未解析引用（供解析阶段转换为 Calls/References 等边）
                if !extraction.unresolved_references.is_empty() {
                    q.insert_unresolved_references_batch_inner(&extraction.unresolved_references)?;
                }

                // 写入文件记录
                q.upsert_file_inner(&FileEntry {
                    path: rel_path.to_string(),
                    content_hash,
                    language,
                    size,
                    modified_at,
                    indexed_at,
                    node_count: node_count as u32,
                    errors,
                })?;

                Ok(())
            })?;

            result.nodes_created += node_count;
            result.edges_created += edges_count;
        }

        // 解析未解析引用 → 创建 Calls/References/Imports 等边
        // 必须在所有节点写入完成后执行，否则跨文件引用无法匹配目标节点
        let mut resolver = ReferenceResolver::new(queries);
        // R10-F7: 累加 resolver 创建的边数（原 `let _ = resolver.resolve_all()?;` 丢弃了统计）
        let resolver_stats = resolver.resolve_all()?;
        result.edges_created += resolver_stats.edges_created;

        if let Some(ref mut f) = progress_fn {
            f(&IndexProgress {
                phase: IndexPhase::Done,
                current: total,
                total,
                current_file: None,
            });
        }

        result.success = result.files_errored == 0 || result.files_indexed > 0;
        result.duration_ms = start.elapsed().as_millis() as u64;
        Ok(result)
    }

    /// 增量同步：基于内容哈希检测变更并重新索引
    ///
    /// 流程：
    /// 1. 扫描当前文件系统
    /// 2. 与数据库中的已追踪文件对比
    /// 3. 删除已不存在的文件记录
    /// 4. 对新增或修改的文件重新索引
    pub fn sync<F>(
        &self,
        queries: &QueryBuilder,
        engine: &ExtractionEngine,
        on_progress: Option<F>,
    ) -> CodeGraphResult<SyncResult>
    where
        F: FnMut(&IndexProgress),
    {
        let start = Instant::now();
        let mut result = SyncResult::default();
        let mut progress_fn: Option<F> = on_progress;

        if let Some(ref mut f) = progress_fn {
            f(&IndexProgress {
                phase: IndexPhase::Scanning,
                current: 0,
                total: 0,
                current_file: None,
            });
        }

        // 1. 扫描当前文件系统
        let current_files = scan_directory(&self.project_root, |_, _| {});
        result.files_checked = current_files.len();
        let current_set: HashSet<String> = current_files.iter().cloned().collect();

        // 2. 获取已追踪文件
        let tracked_files = queries.get_all_files()?;
        let tracked_map: HashMap<String, FileEntry> = tracked_files
            .iter()
            .map(|f| (f.path.clone(), f.clone()))
            .collect();

        // 3. 删除已不存在的文件
        for tracked in &tracked_files {
            if !current_set.contains(&tracked.path) {
                // 双重检查：文件确实不存在
                let full_path = self.project_root.join(&tracked.path);
                if !full_path.exists() {
                    // T2: 事务保证 delete_file + delete_nodes_by_file 原子性
                    queries.with_transaction(|q| {
                        q.delete_file_inner(&tracked.path)?;
                        Ok(())
                    })?;
                    result.files_removed += 1;
                }
            }
        }

        // 4. 检测新增/修改的文件
        let mut files_to_index: Vec<String> = Vec::new();
        for file_path in &current_files {
            let full_path = self.project_root.join(file_path);
            let tracked = tracked_map.get(file_path);

            // 便宜的预过滤：size + mtime 匹配则跳过
            if let Some(t) = tracked {
                if let Ok(meta) = fs::metadata(&full_path) {
                    let size = meta.len();
                    let mtime = get_modified_at(&full_path).unwrap_or(0);
                    if size == t.size && mtime == t.modified_at {
                        // size + mtime 都没变，跳过
                        continue;
                    }
                }
            }

            // 读取并计算哈希
            let content = match read_to_string_no_bom(&full_path) {
                Ok(c) => c,
                Err(e) => {
                    // R2.3g: 记录跳过原因，便于排查索引缺失问题
                    tracing::warn!("跳过文件 {}（读取失败）: {}", full_path.display(), e);
                    result.files_skipped = result.files_skipped.saturating_add(1);
                    continue;
                }
            };
            let content_hash = hash_content(&content);

            match tracked {
                None => {
                    files_to_index.push(file_path.clone());
                    result.changed_files.push(file_path.clone());
                    result.files_added += 1;
                }
                Some(t) if t.content_hash != content_hash => {
                    files_to_index.push(file_path.clone());
                    result.changed_files.push(file_path.clone());
                    result.files_modified += 1;
                }
                _ => {}
            }
        }

        // 5. 重新索引变更文件
        if !files_to_index.is_empty() {
            let total = files_to_index.len();
            if let Some(ref mut f) = progress_fn {
                f(&IndexProgress {
                    phase: IndexPhase::Parsing,
                    current: 0,
                    total,
                    current_file: None,
                });
            }

            for (idx, rel_path) in files_to_index.iter().enumerate() {
                if let Some(ref mut f) = progress_fn {
                    f(&IndexProgress {
                        phase: IndexPhase::Parsing,
                        current: idx + 1,
                        total,
                        current_file: Some(rel_path.clone()),
                    });
                }

                let full_path = self.project_root.join(rel_path);
                let content = match read_to_string_no_bom(&full_path) {
                    Ok(c) => c,
                    Err(e) => {
                        // R2.3g: 记录跳过原因
                        tracing::warn!("跳过文件 {}（读取失败）: {}", full_path.display(), e);
                        result.files_skipped = result.files_skipped.saturating_add(1);
                        continue;
                    }
                };

                let extraction = engine.extract_file(rel_path, &content);

                let content_hash = hash_content(&content);
                let size = content.len() as u64;
                let modified_at = get_modified_at(&full_path).unwrap_or(0);
                let indexed_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let language = detect_language(rel_path);

                // T2: 在事务中执行删除+插入+upsert，保证每个文件的索引原子性
                let node_count = extraction.nodes.len();
                let edges_count = extraction.edges.len();
                let errors = extraction.errors.clone();

                queries.with_transaction(|q| {
                    // 删除旧节点
                    q.delete_nodes_by_file_inner(rel_path)?;

                    if !extraction.nodes.is_empty() {
                        q.insert_nodes_batch_inner(&extraction.nodes)?;
                    }
                    if !extraction.edges.is_empty() {
                        q.insert_edges_batch_inner(&extraction.edges)?;
                    }

                    // 写入未解析引用（delete_nodes_by_file 已级联删除旧引用）
                    if !extraction.unresolved_references.is_empty() {
                        q.insert_unresolved_references_batch_inner(&extraction.unresolved_references)?;
                    }

                    q.upsert_file_inner(&FileEntry {
                        path: rel_path.to_string(),
                        content_hash,
                        language,
                        size,
                        modified_at,
                        indexed_at,
                        node_count: node_count as u32,
                        errors,
                    })?;

                    Ok(())
                })?;

                result.nodes_updated += node_count;
                // R10-F7: SyncResult 无 edges_created 字段，记录日志供调试
                tracing::debug!("sync: 文件 {} 产生 {} 条边", rel_path, edges_count);
            }
        }

        // 解析未解析引用 → 创建边
        let mut resolver = ReferenceResolver::new(queries);
        // R10-F7: SyncResult 无 edges_created 字段，记录日志供调试
        let resolver_stats = resolver.resolve_all()?;
        tracing::debug!("sync: resolver 创建了 {} 条边", resolver_stats.edges_created);

        if let Some(ref mut f) = progress_fn {
            f(&IndexProgress {
                phase: IndexPhase::Done,
                current: files_to_index.len(),
                total: files_to_index.len(),
                current_file: None,
            });
        }

        result.success = true;
        result.duration_ms = start.elapsed().as_millis() as u64;
        Ok(result)
    }

    /// 索引单个文件（用于 FileWatcher 触发的增量更新）
    pub fn index_file(
        &self,
        queries: &QueryBuilder,
        engine: &ExtractionEngine,
        rel_path: &str,
    ) -> CodeGraphResult<usize> {
        let full_path = self.project_root.join(rel_path);
        let content = read_to_string_no_bom(&full_path)
            .map_err(|e| CodeGraphError::DatabaseError(format!("Failed to read {}: {}", rel_path, e)))?;

        let extraction = engine.extract_file(rel_path, &content);

        let content_hash = hash_content(&content);
        let size = content.len() as u64;
        let modified_at = get_modified_at(&full_path).unwrap_or(0);
        let indexed_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let language = detect_language(rel_path);

        // T2: 在事务中执行删除+插入+upsert，保证原子性
        // 防止崩溃后出现"旧节点已删除但新节点未写入"的数据不一致
        let node_count = extraction.nodes.len();
        queries.with_transaction(|q| {
            // 删除旧节点
            q.delete_nodes_by_file_inner(rel_path)?;

            if !extraction.nodes.is_empty() {
                q.insert_nodes_batch_inner(&extraction.nodes)?;
            }
            if !extraction.edges.is_empty() {
                q.insert_edges_batch_inner(&extraction.edges)?;
            }

            // 写入未解析引用
            if !extraction.unresolved_references.is_empty() {
                q.insert_unresolved_references_batch_inner(&extraction.unresolved_references)?;
            }

            q.upsert_file_inner(&FileEntry {
                path: rel_path.to_string(),
                content_hash,
                language,
                size,
                modified_at,
                indexed_at,
                node_count: node_count as u32,
                errors: extraction.errors,
            })?;

            Ok(())
        })?;

        // 解析未解析引用 → 创建边
        let mut resolver = ReferenceResolver::new(queries);
        // R11-DEEP-009: 不再 `let _ =` 丢弃 resolve_all 的统计信息。
        // 错误仍通过 `?` 传播，统计信息记录到 debug 日志，便于排查索引完整性
        // （与 sync() 增量同步路径 R10-F7 保持一致）。
        let resolver_stats = resolver.resolve_all()?;
        tracing::debug!(
            "index_file: 文件 {} resolver 创建了 {} 条边",
            rel_path, resolver_stats.edges_created
        );

        Ok(node_count)
    }

    /// 移除文件记录（用于文件删除事件）
    /// T2: 使用事务保证 delete_file + delete_nodes_by_file 原子性
    pub fn remove_file(&self, queries: &QueryBuilder, rel_path: &str) -> CodeGraphResult<()> {
        queries.with_transaction(|q| {
            q.delete_file_inner(rel_path)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DatabaseConnection;
    use tempfile::TempDir;

    #[test]
    fn test_hash_content_consistency() {
        let h1 = hash_content("fn main() {}");
        let h2 = hash_content("fn main() {}");
        let h3 = hash_content("fn other() {}");
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
    }

    #[test]
    fn test_index_all_basic() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        std::fs::write(
            root.join("main.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }",
        )
        .unwrap();
        std::fs::write(root.join("lib.py"), "def hello():\n    return 'hi'\n").unwrap();

        let db_path = root.join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        let q = QueryBuilder::new(db.connection());
        let engine = ExtractionEngine::new();
        let sync = SyncEngine::new(root);

        let result = sync.index_all(&q, &engine, None::<fn(&IndexProgress)>).unwrap();
        assert!(result.success);
        assert_eq!(result.files_indexed, 2);
        assert!(result.nodes_created > 0);

        // 验证文件记录已写入
        let files = q.get_all_files().unwrap();
        assert_eq!(files.len(), 2);
    }

    #[test]
    fn test_sync_detects_changes() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        // 初始文件
        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();

        let db_path = root.join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        let q = QueryBuilder::new(db.connection());
        let engine = ExtractionEngine::new();
        let sync = SyncEngine::new(root);

        // 全量索引
        sync.index_all(&q, &engine, None::<fn(&IndexProgress)>).unwrap();

        // 修改文件
        std::fs::write(root.join("a.rs"), "fn a() { let x = 1; }").unwrap();
        // 新增文件
        std::fs::write(root.join("b.rs"), "fn b() {}").unwrap();

        // 增量同步
        let result = sync.sync(&q, &engine, None::<fn(&IndexProgress)>).unwrap();
        assert!(result.success);
        assert_eq!(result.files_added, 1);
        assert_eq!(result.files_modified, 1);
        assert_eq!(result.files_removed, 0);
    }

    #[test]
    fn test_sync_detects_removals() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();
        std::fs::write(root.join("b.rs"), "fn b() {}").unwrap();

        let db_path = root.join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        let q = QueryBuilder::new(db.connection());
        let engine = ExtractionEngine::new();
        let sync = SyncEngine::new(root);

        // 全量索引
        sync.index_all(&q, &engine, None::<fn(&IndexProgress)>).unwrap();
        assert_eq!(q.get_all_files().unwrap().len(), 2);

        // 删除一个文件
        std::fs::remove_file(root.join("b.rs")).unwrap();

        // 增量同步
        let result = sync.sync(&q, &engine, None::<fn(&IndexProgress)>).unwrap();
        assert_eq!(result.files_removed, 1);
        assert_eq!(q.get_all_files().unwrap().len(), 1);
    }

    #[test]
    fn test_sync_no_changes() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();

        let db_path = root.join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        let q = QueryBuilder::new(db.connection());
        let engine = ExtractionEngine::new();
        let sync = SyncEngine::new(root);

        // 全量索引
        sync.index_all(&q, &engine, None::<fn(&IndexProgress)>).unwrap();

        // 立即增量同步（无变更）
        let result = sync.sync(&q, &engine, None::<fn(&IndexProgress)>).unwrap();
        assert_eq!(result.files_added, 0);
        assert_eq!(result.files_modified, 0);
        assert_eq!(result.files_removed, 0);
    }

    #[test]
    fn test_index_single_file() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();

        let db_path = root.join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        let q = QueryBuilder::new(db.connection());
        let engine = ExtractionEngine::new();
        let sync = SyncEngine::new(root);

        let node_count = sync.index_file(&q, &engine, "a.rs").unwrap();
        assert!(node_count > 0);

        let files = q.get_all_files().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.rs");
    }

    #[test]
    fn test_remove_file() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();

        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();

        let db_path = root.join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        let q = QueryBuilder::new(db.connection());
        let engine = ExtractionEngine::new();
        let sync = SyncEngine::new(root);

        sync.index_file(&q, &engine, "a.rs").unwrap();
        assert_eq!(q.get_all_files().unwrap().len(), 1);

        sync.remove_file(&q, "a.rs").unwrap();
        assert_eq!(q.get_all_files().unwrap().len(), 0);
    }
}
