// =============================================================================
// CnCoder - 按文件串行变更队列（借鉴 Pi tools/file-mutation-queue.ts）
// =============================================================================
//
// Pi 按 canonical path 为每个文件维护串行队列，确保同一文件的读写/编辑互相
// 互斥，从而支撑"并行工具安全写文件"。本项目工具循环目前串行执行，暂无并发
// 写覆盖问题；但这是未来"工具级 lane 并行执行"（差距 A）的必要前提。本模块
// 提供按文件的异步作用域锁，供写类工具（edit/write/structured_edit）统一接入。
// =============================================================================

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::{Mutex, OwnedMutexGuard};

/// 按文件串行化工具变更的作用域锁
///
/// `with_file_lock(f, fut)` 会对 `f` 的规范化路径取互斥守卫，串行执行写操作；
/// 不同文件可并发。守卫在闭包结束后自动释放。
pub struct FileMutationQueue {
    locks: Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>,
    /// 若某文件等待时间超长，可写审计日志（保留字段，暂不开启）
    _max_wait: Duration,
}

impl Default for FileMutationQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl FileMutationQueue {
    pub fn new() -> Self {
        Self {
            locks: Mutex::new(HashMap::new()),
            _max_wait: Duration::from_secs(60),
        }
    }

    /// 规范化文件路径（lexical，避免 `./a` 与 `a` 被视为不同文件）
    fn canonical_key(path: &Path) -> PathBuf {
        normalize_path(path)
    }

    /// 取某文件的互斥守卫。返回守卫后即可安全读改写该文件。
    pub async fn lock(&self, path: &Path) -> OwnedMutexGuard<()> {
        let key = Self::canonical_key(path);
        let mut locks = self.locks.lock().await;
        let lock = if let Some(weak) = locks.get(&key) {
            if let Some(strong) = weak.upgrade() {
                strong
            } else {
                let m = Arc::new(Mutex::new(()));
                locks.insert(key.clone(), Arc::downgrade(&m));
                m
            }
        } else {
            let m = Arc::new(Mutex::new(()));
            locks.insert(key.clone(), Arc::downgrade(&m));
            m
        };
        drop(locks);
        lock.lock_owned().await
    }

    /// 串行执行针对某文件的写操作
    pub async fn with_file_lock<F, O>(&self, path: &Path, fut: F) -> O
    where
        F: std::future::Future<Output = O>,
    {
        let _guard = self.lock(path).await;
        fut.await
    }

    /// 已并发持锁的文件数（诊断用）
    pub async fn tracked_count(&self) -> usize {
        let locks = self.locks.lock().await;
        locks.iter().filter(|(_, w)| w.strong_count() > 0).count()
    }
}

/// 词法规范化路径：去 `.` 段、合并非首级 `..`、统一分隔符。
/// 不触及文件系统（不解析符号链接），保证低开销且幂等。
pub fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = Vec::new();
    for comp in path.components() {
        use Component::*;
        match comp {
            CurDir => {}
            ParentDir => {
                // 栈顶是普通目录则出栈；已是 ParentDir 则保留；
                // 是 RootDir/Prefix/CurDir 则忽略（不能越过根）
                match out.last() {
                    Some(Component::Normal(_)) => {
                        out.pop();
                    }
                    Some(Component::ParentDir) => out.push(comp),
                    _ => {}
                }
            }
            other => out.push(other),
        }
    }
    out.into_iter().collect()
}

// =============================================================================
// 测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn test_normalize_path_cur_dir() {
        assert_eq!(
            normalize_path(Path::new("./a/b/./c")),
            PathBuf::from("a/b/c")
        );
    }

    #[test]
    fn test_normalize_path_parent() {
        assert_eq!(
            normalize_path(Path::new("a/b/../c")),
            PathBuf::from("a/c")
        );
        // 根级 .. 越界时保留
        assert_eq!(normalize_path(Path::new("/a/../../b")), PathBuf::from("/b"));
    }

    #[test]
    fn test_normalize_path_keeps_colon_on_windows() {
        // 只要幂等且可作 key 即可（不校验盘符语义）
        let p = normalize_path(Path::new("C:\\dev\\x\\.\\y"));
        let p2 = normalize_path(&p);
        assert_eq!(p, p2);
    }

    #[tokio::test]
    async fn test_same_file_serialized() {
        let q = Arc::new(FileMutationQueue::new());
        let counter = Arc::new(AtomicUsize::new(0));
        let file = Path::new("/tmp/same.txt");

        let mut handles = Vec::new();
        for _ in 0..8 {
            let q = q.clone();
            let c = counter.clone();
            handles.push(tokio::spawn(async move {
                q.with_file_lock(file, async move {
                    // 进入临界区后读取当前值
                    let v = c.load(Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    // 写完前不允许其他任务读到被改写的值
                    c.store(v + 1, Ordering::SeqCst);
                })
                .await;
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        // 由于串行，最终值恰为 8（不丢更新）
        assert_eq!(counter.load(Ordering::SeqCst), 8);
    }

    #[tokio::test]
    async fn test_different_files_parallelizable() {
        let q = Arc::new(FileMutationQueue::new());
        let started = Arc::new(AtomicUsize::new(0));
        let started_peak = Arc::new(AtomicUsize::new(0));
        let file_a = Path::new("/tmp/a.txt");
        let file_b = Path::new("/tmp/b.txt");

        let mut handles = Vec::new();
        for f in [file_a, file_b] {
            let q = q.clone();
            let started = started.clone();
            let peak = started_peak.clone();
            handles.push(tokio::spawn(async move {
                q.with_file_lock(f, async move {
                    let cur = started.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    started.fetch_sub(1, Ordering::SeqCst);
                })
                .await;
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        // 两个不同文件的临界区可重叠 → 并发峰值应达到 2
        assert_eq!(started_peak.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn test_tracked_count_cleanup() {
        let q = FileMutationQueue::new();
        assert_eq!(q.tracked_count().await, 0);
        let path = Path::new("/tmp/x.txt");
        let _g = q.lock(path).await;
        assert_eq!(q.tracked_count().await, 1);
        drop(_g);
        // 守卫释放后 Weak 已失效，且本测试独立 queue，计数应归零
        assert_eq!(q.tracked_count().await, 0);
    }
}