// =============================================================================
// SinoCode - 按文件串行变更队列
// =============================================================================
//
// Pi 按 canonical path 为每个文件维护串行队列，确保同一文件的读写/编辑互相
// 互斥，从而支撑"并行工具安全写文件"。本项目单轮内的工具循环本来就是串行的
// （写工具 `parallelizable = false`），但**并行子代理是另一回事**：
// `run_subagents_parallel` 用 `JoinSet` 真正并发跑多个子代理
// （`MAX_CONCURRENT_AGENTS = 4`），所有子代理共享同一个 `Arc<ToolExecutor>`，
// 而 `general` 子代理工具集含 `write_file`/`edit_file` 且无 worktree 目录隔离。
//
// 因此本队列的语义是（**不是**"让同一文件并行写"，恰恰相反）：
// - 同一文件 → 串行。`edit_file` 的读-改-写在单次工具调用内完成，整段持锁，
//   因此不会出现「A 读 → B 读 → A 写 → B 写」的**静默丢更新**。
// - 不同文件 → 互不阻塞，完整保留并发度。
//
// v1.0.419 由死代码接为活防线（调用点：`ToolExecutor::lock_affected_files`）。
// v1.0.505 锁键由纯词法归一升级为 realpath 归一（`lock_key`）：符号链接的两条
// 路径、Windows 大小写不同的拼写原先各拿一把锁，互斥被绕过；新建文件尚不存在
// 时回退词法结果，与 Pi 的 `getMutationQueueKey` 同语义。
// =============================================================================

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use tokio::sync::{Mutex, OwnedMutexGuard};

/// 写工具按文件串行化时持有的守卫（`OwnedMutexGuard` 的类型别名）。
pub type FileLockGuard = OwnedMutexGuard<()>;

/// 按文件串行化工具变更的作用域锁
///
/// `with_file_lock(f, fut)` 会对 `f` 的规范化路径取互斥守卫，串行执行写操作；
/// 不同文件可并发。守卫在闭包结束后自动释放。
pub struct FileMutationQueue {
    locks: Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>,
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
        }
    }

    /// 规范化文件路径（realpath 优先，词法回退）——见 [`lock_key`]
    fn canonical_key(path: &Path) -> PathBuf {
        lock_key(path)
    }

    /// 取某文件的互斥守卫。返回守卫后即可安全读改写该文件。
    pub async fn lock(&self, path: &Path) -> FileLockGuard {
        let key = Self::canonical_key(path);
        let mut locks = self.locks.lock().await;
        // 顺手清理已无持有者的死条目：每个不同路径一条，长进程不清理会无限增长。
        locks.retain(|_, w| w.strong_count() > 0);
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

    /// `lock` 的路径版，便于调用方直接传字符串路径。
    pub async fn lock_path(&self, path: &Path) -> FileLockGuard {
        self.lock(path).await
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

/// v1.0.505：锁键归一——realpath 优先，词法绝对路径兜底（对齐 Pi 的
/// `getMutationQueueKey`，`file-mutation-queue.ts:16-26`）。
///
/// 【为什么词法键不够】它把「两种拼写的同一个文件」当成两个文件：
/// - `docs/notes.md` 与 `links/notes.md`（symlink 指向同一目标）各拿一把锁，
///   并发写交错 → 静默丢更新，正是本队列要防的那类事故；
/// - Windows 路径大小写不敏感，`Readme.md` 与 `readme.md` 是同一文件，词法键
///   却是两个。
///
/// 已存在的路径问文件系统（`canonicalize` 同时解析 symlink 并返回真实大小写）；
/// 新建文件尚不存在，`canonicalize` 失败即回退词法结果——与 Pi 的 ENOENT 回退同义。
///
/// 键只用于互斥分桶，不参与任何实际文件操作，所以大小写折叠不会写坏文件。
pub fn lock_key(path: &Path) -> PathBuf {
    let lexical = normalize_path(path);
    let resolved = match std::fs::canonicalize(&lexical) {
        Ok(real) => real,
        Err(_) => lexical,
    };
    fold_platform_key(&strip_verbatim_prefix(&resolved))
}

/// 剥离 Windows 扩展路径前缀：`\\?\C:\…` → `C:\…`；`\\?\UNC\srv\…` → `\\srv\…`。
/// `canonicalize` 在 Windows 上总是返回 `\\?\` 形态，不剥掉就无法与词法键对齐。
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.as_os_str().to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", rest));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest.to_owned());
        }
    }
    path.to_path_buf()
}

/// Windows 大小写不敏感 → 折叠为小写；POSIX 区分大小写 → 原样。
fn fold_platform_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.as_os_str().to_string_lossy().to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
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
        assert_eq!(normalize_path(Path::new("a/b/../c")), PathBuf::from("a/c"));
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

    // =================================================================
    // v1.0.419：接线后的语义保证——同文件串行、不同文件并行
    // =================================================================

    /// 模拟 `edit_file` 的读-改-写临界区：进入后先读、让出、再写。
    /// 若锁生效，同一文件的两个并发调用不会交错，读到的始终是上一版值。
    async fn read_modify_write(path: &Path, new_value: u32) -> u32 {
        let prev = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        std::fs::write(path, new_value.to_string()).unwrap();
        prev
    }

    #[tokio::test]
    async fn same_file_is_serialized_no_lost_update() {
        let dir = std::env::temp_dir().join(format!("cn_fmq_same_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("same.txt");
        std::fs::write(&file, "0").unwrap();

        let q = std::sync::Arc::new(FileMutationQueue::new());
        let mut handles = Vec::new();
        for i in 1..=4u32 {
            let q = q.clone();
            let f = file.clone();
            handles.push(tokio::spawn(async move {
                q.with_file_lock(&f, read_modify_write(&f, i)).await
            }));
        }
        let mut prevs = Vec::new();
        for h in handles {
            prevs.push(h.await.unwrap());
        }
        prevs.sort_unstable();

        // 串行的关键判据：4 次读到的前置值必须是 0,1,2,3 且互不相同。
        // 若发生交错（读-读-写-写），必然出现重复的前置值 → 丢更新。
        assert_eq!(
            prevs,
            vec![0, 1, 2, 3],
            "同文件必须严格串行，否则出现静默丢更新；实际读到 {:?}",
            prevs
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn different_files_are_not_blocked() {
        let dir = std::env::temp_dir().join(format!("cn_fmq_diff_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "0").unwrap();
        std::fs::write(&b, "0").unwrap();

        let q = std::sync::Arc::new(FileMutationQueue::new());
        let entered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut handles = Vec::new();
        for f in [a, b] {
            let q = q.clone();
            let entered = entered.clone();
            let peak = peak.clone();
            handles.push(tokio::spawn(async move {
                q.with_file_lock(&f, async {
                    let cur = entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    peak.fetch_max(cur, std::sync::atomic::Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    entered.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                })
                .await;
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        assert_eq!(
            peak.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "不同文件必须真并发（这是保留并发度的关键）"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn same_file_different_path_spellings_are_the_same_lock() {
        // 归一化必须生效：`a/./b.txt` 与 `a/c/../b.txt` 应是同一把锁，
        // 否则并发写会绕过互斥（模型给出等价但不同拼写的路径很常见）。
        //
        // 用超时判定而非直接取第二把锁：tokio Mutex 不可重入，若确为同一把锁，
        // 直接 await 会永久阻塞把测试挂死。
        let q = FileMutationQueue::new();
        let _g1 = q.lock_path(Path::new("a/./b.txt")).await;
        let second = tokio::time::timeout(
            std::time::Duration::from_millis(150),
            q.lock_path(Path::new("a/c/../b.txt")),
        )
        .await;
        assert!(
            second.is_err(),
            "归一化后应是同一把锁，第二次获取理应超时（说明归一化失效）"
        );
    }

    // =================================================================
    // v1.0.505：realpath 归一后的锁键
    // =================================================================

    #[test]
    fn lock_key_is_idempotent_for_existing_and_missing_paths() {
        let dir = std::env::temp_dir().join(format!("cn_fmq_idem_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("idem.txt");
        std::fs::write(&file, "x").unwrap();

        for p in [file.as_path(), dir.join("does_not_exist.txt").as_path()] {
            let once = lock_key(p);
            assert_eq!(once, lock_key(&once), "锁键必须幂等，否则去重形同虚设");
        }

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lock_key_falls_back_to_lexical_for_missing_file() {
        // 新建文件尚不存在，canonicalize 失败时必须回退到词法路径而不是 panic，
        // 且回退结果仍可作稳定键（幂等）。
        let dir = std::env::temp_dir().join(format!("cn_fmq_missing_{}", std::process::id()));
        let target = dir.join("a").join("./b.txt");
        let key = lock_key(&target);
        assert!(key.is_absolute(), "temp_dir 是绝对路径，回退键应保持绝对");
        assert!(
            key.ends_with(Path::new("a").join("b.txt")),
            "词法回退应吃掉 `.` 段，实际 {key:?}"
        );
        assert_eq!(key, lock_key(&key), "锁键必须幂等");
    }

    /// 符号链接两种路径必须落到同一把锁——这是词法归一挡不住的真实丢更新场景。
    #[cfg(unix)]
    #[tokio::test]
    async fn lock_key_resolves_symlink_to_same_lock() {
        let dir = std::env::temp_dir().join(format!("cn_fmq_symlink_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.txt");
        let link = dir.join("link.txt");
        std::fs::write(&real, "0").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert_eq!(
            lock_key(&real),
            lock_key(&link),
            "symlink 与目标必须同键，否则两个并发写会绕过互斥"
        );

        // 持 link 的锁时，取 real 必须阻塞（同一把锁）
        let q = FileMutationQueue::new();
        let _g = q.lock(&link).await;
        let second =
            tokio::time::timeout(std::time::Duration::from_millis(150), q.lock(&real)).await;
        assert!(second.is_err(), "symlink 与目标应是同一把锁");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Windows 大小写不敏感：`Readme.md` 与 `readme.md` 是同一文件，必须同键。
    #[cfg(windows)]
    #[tokio::test]
    async fn lock_key_folds_case_on_windows() {
        let dir = std::env::temp_dir().join(format!("cn_fmq_case_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Mixed_Case.txt");
        std::fs::write(&file, "0").unwrap();

        let lower = dir.join("mixed_case.txt");
        assert_eq!(
            lock_key(&file).as_os_str().to_string_lossy(),
            lock_key(&lower).as_os_str().to_string_lossy(),
            "Windows 上大小写不同的拼写必须同键"
        );
        assert!(
            !lock_key(&file)
                .as_os_str()
                .to_string_lossy()
                .starts_with(r"\\?\"),
            "canonicalize 的扩展路径前缀必须剥掉，否则与词法键永不相等"
        );

        let q = FileMutationQueue::new();
        let _g = q.lock(&file).await;
        let second =
            tokio::time::timeout(std::time::Duration::from_millis(150), q.lock(&lower)).await;
        assert!(second.is_err(), "大小写不同的同一文件应是同一把锁");

        std::fs::remove_dir_all(&dir).ok();
    }
}
