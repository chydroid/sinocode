//! 文件监听器
//!
//! 对应 codegraph 的 src/sync/watcher.ts
//!
//! 使用 `notify` crate 监听项目目录的文件变更，
//! 触发去抖（debounce）后的同步操作以保持图谱与文件系统一致。
//!
//! 设计目标：
//! - 去抖避免快速保存时的抖动
//! - 仅监听支持的源文件（按扩展名过滤）
//! - 忽略 .codegraph/ 和 .git/ 目录

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{Watcher, RecursiveMode, EventKind, Event, RecommendedWatcher, Config};

use crate::sync::scanner::is_source_file;

/// R11-DEEP-010: pending 集合大小硬上限，防止 take_pending() 长期不被调用时
/// HashSet 无限增长导致内存膨胀。达到上限后丢弃新事件并记录 warn（首次触发）。
/// 10_000 个相对路径约占几 MB，对监控场景足够宽裕。
const MAX_PENDING_FILES: usize = 10_000;

/// 监听选项
#[derive(Debug, Clone)]
pub struct WatchOptions {
    /// 去抖延迟（毫秒）。默认 2000ms。
    pub debounce_ms: u64,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self { debounce_ms: 2000 }
    }
}

/// 待处理文件（已被 watcher 看到、尚未同步的源文件）
#[derive(Debug, Clone)]
pub struct PendingFile {
    /// 项目相对 POSIX 路径
    pub path: String,
    /// 首次看到的时间戳（毫秒）
    pub first_seen_ms: u128,
    /// 最近一次看到的时间戳（毫秒）
    pub last_seen_ms: u128,
}

/// 文件监听器
///
/// 监听项目目录的源文件变更，去抖后触发同步回调。
///
/// 与 codegraph 的 FileWatcher 对应，但使用 `notify` crate
/// 代替 Node.js 的 `fs.watch`。去抖逻辑通过共享的 pending 集合
/// + 定时检查实现（而非 setTimeout）。
pub struct FileWatcher {
    project_root: PathBuf,
    options: WatchOptions,
    watcher: Option<RecommendedWatcher>,
    pending: Arc<Mutex<HashSet<String>>>,
    last_sync: Arc<Mutex<Instant>>,
}

impl FileWatcher {
    /// 创建新的文件监听器
    pub fn new(project_root: impl Into<PathBuf>, options: WatchOptions) -> Self {
        Self {
            project_root: project_root.into(),
            options,
            watcher: None,
            pending: Arc::new(Mutex::new(HashSet::new())),
            last_sync: Arc::new(Mutex::new(Instant::now())),
        }
    }

    /// 启动监听
    ///
    /// 安装 notify watcher，开始记录文件变更到 pending 集合。
    /// 调用者应定期调用 `should_sync()` 检查是否到了同步时机。
    pub fn start(&mut self) -> notify::Result<()> {
        let pending = self.pending.clone();
        let root = self.project_root.clone();

        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                if let Ok(event) = res {
                    // 仅处理源文件的创建/修改/删除
                    if !matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)) {
                        return;
                    }
                    for path in &event.paths {
                        let rel = match path.strip_prefix(&root) {
                            Ok(r) => r,
                            Err(_) => continue,
                        };
                        let rel_str = rel.to_string_lossy().replace('\\', "/");
                        if is_source_file(&rel_str) && !is_always_ignored(&rel_str) {
                            if let Ok(mut p) = pending.lock() {
                                // R11-DEEP-010: 无界集合保护。达到上限后丢弃新事件，
                                // 记录 warn 提示调用方未及时调用 take_pending()。
                                // 已存在的路径 insert 会返回 false 不增加大小，所以
                                // 重复事件不会触发丢弃逻辑。
                                if p.len() >= MAX_PENDING_FILES && !p.contains(&rel_str) {
                                    tracing::warn!(
                                        "FileWatcher pending 集合已达上限 {}，丢弃新事件: {}（请检查 take_pending() 调用频率）",
                                        MAX_PENDING_FILES, rel_str
                                    );
                                } else {
                                    p.insert(rel_str);
                                }
                            }
                        }
                    }
                }
            },
            Config::default(),
        )?;

        watcher.watch(&self.project_root, RecursiveMode::Recursive)?;
        self.watcher = Some(watcher);
        Ok(())
    }

    /// 停止监听
    pub fn stop(&mut self) {
        if self.watcher.take().is_some() {
            // watcher Drop 时会自动 unwatch
        }
        if let Ok(mut p) = self.pending.lock() {
            p.clear();
        }
    }

    /// 是否仍在监听
    pub fn is_active(&self) -> bool {
        self.watcher.is_some()
    }

    /// 获取待同步的文件列表快照
    pub fn get_pending_files(&self) -> Vec<PendingFile> {
        if let Ok(p) = self.pending.lock() {
            let now = now_ms();
            p.iter()
                .map(|s| PendingFile {
                    path: s.clone(),
                    first_seen_ms: now,
                    last_seen_ms: now,
                })
                .collect()
        } else {
            Vec::new()
        }
    }

    /// 是否应该触发同步
    ///
    /// 当 pending 非空且距离上次同步超过 debounce_ms 时返回 true。
    pub fn should_sync(&self) -> bool {
        let pending_count = self
            .pending
            .lock()
            .map(|p| p.len())
            .unwrap_or(0);
        if pending_count == 0 {
            return false;
        }
        let debounce = Duration::from_millis(self.options.debounce_ms);
        let elapsed = self
            .last_sync
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or(debounce);
        elapsed >= debounce
    }

    /// 取出并清空 pending 集合（在开始同步时调用）
    pub fn take_pending(&self) -> Vec<String> {
        if let Ok(mut p) = self.pending.lock() {
            let files: Vec<String> = p.drain().collect();
            return files;
        }
        Vec::new()
    }

    /// 标记同步完成（更新 last_sync 时间戳）
    pub fn mark_synced(&self) {
        if let Ok(mut t) = self.last_sync.lock() {
            *t = Instant::now();
        }
    }

    /// 手动注入一个变更事件（用于测试）
    pub fn ingest_event(&self, rel_path: &str) {
        if is_source_file(rel_path) && !is_always_ignored(rel_path) {
            if let Ok(mut p) = self.pending.lock() {
                // R11-DEEP-010: 与 notify 回调保持一致的容量保护
                if p.len() < MAX_PENDING_FILES || p.contains(rel_path) {
                    p.insert(rel_path.to_string());
                }
            }
        }
    }
}

impl Drop for FileWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 判断路径是否属于"始终忽略"的目录（.codegraph/、.git/）
fn is_always_ignored(rel_path: &str) -> bool {
    let first_seg = rel_path.split(['/', '\\']).next().unwrap_or("");
    first_seg == ".codegraph" || first_seg == ".git" || rel_path.starts_with(".git/")
}

/// 当前时间戳（毫秒）
fn now_ms() -> u128 {
    use std::time::SystemTime;
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_is_always_ignored() {
        assert!(is_always_ignored(".codegraph/db.sqlite"));
        assert!(is_always_ignored(".git/config"));
        assert!(!is_always_ignored("src/main.rs"));
        assert!(!is_always_ignored("lib/utils.ts"));
    }

    #[test]
    fn test_ingest_event_source_file() {
        let watcher = FileWatcher::new("/tmp", WatchOptions::default());
        watcher.ingest_event("src/main.rs");
        assert_eq!(watcher.get_pending_files().len(), 1);
        assert_eq!(watcher.get_pending_files()[0].path, "src/main.rs");
    }

    #[test]
    fn test_ingest_event_ignores_non_source() {
        let watcher = FileWatcher::new("/tmp", WatchOptions::default());
        watcher.ingest_event("README.md");
        assert_eq!(watcher.get_pending_files().len(), 0);
    }

    #[test]
    fn test_ingest_event_ignores_codegraph_dir() {
        let watcher = FileWatcher::new("/tmp", WatchOptions::default());
        // 即便是 .rs 文件，在 .codegraph/ 下也应忽略
        watcher.ingest_event(".codegraph/internal.rs");
        assert_eq!(watcher.get_pending_files().len(), 0);
    }

    #[test]
    fn test_take_pending_clears() {
        let watcher = FileWatcher::new("/tmp", WatchOptions::default());
        watcher.ingest_event("a.rs");
        watcher.ingest_event("b.rs");
        let taken = watcher.take_pending();
        assert_eq!(taken.len(), 2);
        assert_eq!(watcher.get_pending_files().len(), 0);
    }

    #[test]
    fn test_should_sync_empty() {
        let watcher = FileWatcher::new("/tmp", WatchOptions { debounce_ms: 100 });
        assert!(!watcher.should_sync());
    }

    #[test]
    fn test_should_sync_with_pending_after_debounce() {
        let watcher = FileWatcher::new("/tmp", WatchOptions { debounce_ms: 50 });
        watcher.ingest_event("a.rs");
        // 等待 debounce
        std::thread::sleep(Duration::from_millis(60));
        assert!(watcher.should_sync());
    }

    #[test]
    fn test_mark_synced_resets_timer() {
        let watcher = FileWatcher::new("/tmp", WatchOptions { debounce_ms: 50 });
        watcher.ingest_event("a.rs");
        std::thread::sleep(Duration::from_millis(60));
        assert!(watcher.should_sync());

        watcher.mark_synced();
        // 刚标记完，不应立即触发
        assert!(!watcher.should_sync());
    }

    #[test]
    fn test_start_stop_watcher() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("a.rs"), "fn a() {}").unwrap();

        let mut watcher = FileWatcher::new(tmp.path(), WatchOptions::default());
        assert!(!watcher.is_active());

        // start 可能因平台差异失败，但成功时应标记 active
        if watcher.start().is_ok() {
            assert!(watcher.is_active());
            watcher.stop();
            assert!(!watcher.is_active());
        }
    }
}
