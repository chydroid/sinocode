//! 进程级 SQLite 连接池（opt-in，默认关闭，由 GUI/CLI 入口显式启用）。
//!
//! # 背景：为什么需要常驻连接池
//!
//! 2026-09-18 11:36 的真实事故：codegraph_explore 对一个**完全健康**的库
//! （事后 `PRAGMA integrity_check` 与 FTS5 `integrity-check` 全部 ok）报
//! `database disk image is malformed`，而同一会话此前/此后的查询都成功；
//! 同样的瞬时失败在前一晚 22:10、当天 08:42 已反复出现。
//!
//! 根因是 WAL 模式下的**短连接开关抖动**：
//! - 此前每个 codegraph 工具调用都 `Connection::open` 一次、用完立即 drop；
//! - SQLite 在 WAL 模式下，当**最后一个连接关闭**时会执行 checkpoint 并删除
//!   `-wal`/`-shm`，下个连接打开时再重建；
//! - 会话启动后短时间内多个 spawn_blocking 线程（启动健康探测 + sync/circular/
//!   report/explore 连续工具调用）高频开关连接，-wal/-shm 被反复创建/删除，
//!   在 Windows 上与实时杀软扫描、WAL 热恢复形成窄竞争窗口，瞬时读到不一致
//!   状态即表现为 `database disk image is malformed`。
//!
//! 连接池让同一 db 的连接在进程内常驻复用：没有"最后一个连接关闭"，就没有
//! checkpoint/unlink 抖动，从根上消除该竞争。同时提供自愈重建所需的：
//! - [`PoolLease`]：连接租约，drop 时归还（槽位死亡/路径失效则直接销毁）；
//! - [`begin_rebuild`]：标记池死亡、排空在途连接，供删库/换库重建使用
//!   （Windows 下被打开的 db 文件无法删除）；
//! - [`with_rebuild_lock`]：按路径串行化自愈重建，杜绝两个线程同时删库
//!   重建互相写坏。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, Arc};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::error::{CodeGraphError, CodeGraphResult};

/// 每个 db 空闲连接上限。codegraph 工具均为 spawn_blocking 内的短查询，
/// 少量常驻连接足以复用；超出部分在租约结束时直接关闭。
const MAX_IDLE_PER_DB: usize = 6;
/// 池内最多保留的项目 db 数（GUI 同一会话内切换项目时淘汰最久未用者）。
const MAX_POOLED_DBS: usize = 4;
/// 自愈重建时等待在途查询连接归还的最长时间。
const DRAIN_TIMEOUT: Duration = Duration::from_secs(15);

static POOL_ENABLED: AtomicBool = AtomicBool::new(false);

/// 启用进程级连接池。应在 GUI/CLI 启动早期调用一次；测试默认不启用，
/// 保持「随开随关、临时目录随删」的既有行为。
pub fn enable() {
    POOL_ENABLED.store(true, Ordering::SeqCst);
}

/// 连接池是否已启用
pub fn is_enabled() -> bool {
    POOL_ENABLED.load(Ordering::SeqCst)
}

/// 单个 db 的池槽位
struct PoolSlot {
    /// 空闲可复用连接
    idle: Vec<Connection>,
    /// 已借出、仍在查询中的连接数
    outstanding: usize,
    /// 槽位存活标记。自愈重建时置 false：在途租约归还后直接销毁，不再回收，
    /// 等待方（新借取者/排空调用）经 condvar 唤醒。
    alive: bool,
    /// 最近一次借出/归还时间，用于多项目淘汰
    last_used: Instant,
}

type SlotArc = Arc<(Mutex<PoolSlot>, Condvar)>;

/// 全局池：db 路径 → 槽位
static POOLS: LazyLock<Mutex<HashMap<PathBuf, SlotArc>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 自愈重建串行锁：db 路径 → 互斥锁
static REBUILD_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 获取（或创建）某 db 的池槽位。池满时淘汰最久未用、且无在途连接的旧项目。
fn slot_for(path: &Path) -> SlotArc {
    let mut pools = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = pools.get(path) {
        return slot.clone();
    }
    if pools.len() >= MAX_POOLED_DBS {
        let victim = pools
            .iter()
            .filter_map(|(p, s)| {
                let (guard, _c) = &**s;
                let slot = guard.lock().unwrap_or_else(|e| e.into_inner());
                // 重建排空中（alive=false）的槽位禁止淘汰：否则等待方会经
                // slot_for 新建一个活槽位，把连接打开到正在被替换的库文件上。
                (slot.alive && slot.outstanding == 0).then(|| (p.clone(), slot.last_used))
            })
            .min_by_key(|(_, t)| *t)
            .map(|(p, _)| p);
        if let Some(victim) = victim {
            pools.remove(&victim);
        }
    }
    let slot: SlotArc = Arc::new((
        Mutex::new(PoolSlot {
            idle: Vec::new(),
            outstanding: 0,
            alive: true,
            last_used: Instant::now(),
        }),
        Condvar::new(),
    ));
    pools.insert(path.to_path_buf(), slot.clone());
    slot
}


/// 连接租约：Deref 到内部连接，drop 时归还池（槽位死亡则销毁）。
pub struct PoolLease {
    conn: Option<Connection>,
    path: PathBuf,
    slot: SlotArc,
}

impl std::ops::Deref for PoolLease {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("connection already taken")
    }
}

impl std::ops::DerefMut for PoolLease {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("connection already taken")
    }
}

impl PoolLease {
    /// 主动丢弃连接：立即关闭且**不归还池**。
    ///
    /// 查询在连接上命中 SQLite 损坏/不可恢复错误后调用，避免退避重试时
    /// 从池中取回同一条已处于错误状态的连接。
    pub fn discard(mut self) {
        if let Some(conn) = self.conn.take() {
            drop(conn);
        }
        // self.drop() 仍会执行 outstanding-- 与唤醒
    }
}

impl Drop for PoolLease {
    fn drop(&mut self) {
        let conn = self.conn.take();
        let (lock, cvar) = &*self.slot;
        let mut slot = lock.lock().unwrap_or_else(|e| e.into_inner());
        slot.outstanding = slot.outstanding.saturating_sub(1);
        slot.last_used = Instant::now();
        // 仅当槽位存活、未超空闲上限且 db 文件仍在原位时才回收；
        // 自愈重建（槽位已死）、临时目录已删除或主动 discard 时直接关闭连接。
        if let Some(conn) = conn {
            let recycle = slot.alive
                && slot.idle.len() < MAX_IDLE_PER_DB
                && db_file_exists(&self.path);
            if recycle {
                slot.idle.push(conn);
            }
        }
        cvar.notify_all();
    }
}

/// 从池中借取一个连接；池空则新建并用 `configure` 配置 pragma。
///
/// 仅在 [`is_enabled`] 时调用。槽位处于重建排空期（`alive=false`）时循环等待
/// 并在槽位被替换后重新解析，**绝不**向即将换库的旧槽位借出连接，避免新连接
/// 打开正在被重命名/删除的库文件。
pub fn acquire(
    path: &Path,
    configure: impl Fn(&Connection) -> CodeGraphResult<()>,
) -> CodeGraphResult<PoolLease> {
    let path = normalize_path(path);
    enum Action {
        Reuse(Connection),
        OpenNew,
    }
    loop {
        let slot = slot_for(&path);
        // 守卫的作用域必须在构造/移动 slot 的租约之前结束
        let action = {
            let mut guard = slot.0.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.alive {
                // 槽位处于重建排空期：等待后回到循环头部重新解析槽位
                // （finish_rebuild 会移除旧槽位，slot_for 将取到新槽位）
                let (g, _timeout) = slot
                    .1
                    .wait_timeout(guard, Duration::from_secs(5))
                    .unwrap_or_else(|e| e.into_inner());
                drop(g);
                continue;
            }
            if let Some(conn) = guard.idle.pop() {
                guard.outstanding += 1;
                guard.last_used = Instant::now();
                Action::Reuse(conn)
            } else {
                guard.outstanding += 1;
                guard.last_used = Instant::now();
                Action::OpenNew
            }
            // guard 在此 drop
        };

        match action {
            Action::Reuse(conn) => {
                return Ok(PoolLease { conn: Some(conn), path, slot });
            }
            Action::OpenNew => {
                // 锁外打开并配置（可能触发磁盘 IO）；失败路径手动归还 outstanding 计数。
                match Connection::open(&path) {
                    Ok(conn) => {
                        if let Err(e) = configure(&conn) {
                            release_failed_acquire(&slot);
                            return Err(e);
                        }
                        return Ok(PoolLease { conn: Some(conn), path, slot });
                    }
                    Err(e) => {
                        release_failed_acquire(&slot);
                        return Err(CodeGraphError::from(e));
                    }
                }
            }
        }
    }
}

/// 把外部新建、已完成建表/pragma 配置的连接包装为池租约。
///
/// 供 [`crate::db::DatabaseConnection::initialize`] 使用：新库的首次连接
/// 在池外创建（要执行 schema 建表），包装后其 drop 即按正常租约归还池。
/// 若槽位正处于重建排空（alive=false），租约结束时直接销毁该连接，
/// 不污染换库后的新槽位。
pub fn wrap_initialized(path: &Path, conn: Connection) -> CodeGraphResult<PoolLease> {
    let path = normalize_path(path);
    let slot = slot_for(&path);
    {
        let (lock, _cvar) = &*slot;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.outstanding += 1;
        guard.last_used = Instant::now();
    }
    Ok(PoolLease { conn: Some(conn), path, slot })
}

fn release_failed_acquire(slot: &SlotArc) {
    let (lock, cvar) = &**slot;
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.outstanding = g.outstanding.saturating_sub(1);
    cvar.notify_all();
}

/// 在某 db 的重建串行锁内执行闭包。同一路径的自愈重建全局串行，
/// 杜绝两个线程同时删库重建、交错写入把新库再次写坏。
pub fn with_rebuild_lock<T>(path: &Path, f: impl FnOnce() -> T) -> T {
    let arc = {
        let mut locks = REBUILD_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        locks
            .entry(normalize_path(path))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    };
    let _guard = arc.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

/// 标记某 db 的池槽位死亡，关闭全部空闲连接，并等待在途查询连接归还。
///
/// 成功（true）后槽位仍以 `alive=false` 保留在池中：此期间 [`acquire`] 只会
/// 阻塞等待，不会把新连接打开到即将被替换的库文件。调用方完成换库/重建后
/// 必须调用 [`finish_rebuild`] 放行新借取；超时（false）时槽位自动复活，
/// 调用方应放弃本次破坏性换库，避免撕毁活连接。
pub fn begin_rebuild(path: &Path) -> bool {
    let path = normalize_path(path);
    let slot = {
        let pools = POOLS.lock().unwrap_or_else(|e| e.into_inner());
        pools.get(&path).cloned()
    };
    let Some(slot) = slot else { return true; };
    let (lock, cvar) = &*slot;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.alive = false;
    // 关闭全部空闲连接（它们指向即将被替换的旧库文件）
    guard.idle.clear();
    // 等待在途查询归还（均为毫秒级短查询）
    let deadline = Instant::now().checked_add(DRAIN_TIMEOUT).unwrap_or_else(Instant::now);
    while guard.outstanding > 0 {
        let now = Instant::now();
        if now >= deadline {
            tracing::warn!(
                "CodeGraph 连接池排空超时（{} 个在途连接未归还），放弃本次换库重建",
                guard.outstanding
            );
            // 复活槽位并放行等待中的借取
            guard.alive = true;
            cvar.notify_all();
            return false;
        }
        let remain = deadline.saturating_duration_since(now);
        let (g, _) = cvar
            .wait_timeout(guard, remain)
            .unwrap_or_else(|e| e.into_inner());
        guard = g;
    }
    true
}

/// 换库/重建完成后移除死亡槽位并放行借取：后续 [`acquire`] 会建立全新槽位
/// 与连接，指向已替换的新库文件。
pub fn finish_rebuild(path: &Path) {
    let path = normalize_path(path);
    let mut pools = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = pools.remove(&path) {
        let (lock, cvar) = &*slot;
        if let Ok(mut guard) = lock.lock() {
            guard.alive = false;
            guard.idle.clear();
        }
        cvar.notify_all();
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn db_file_exists(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn open_test_db(path: &Path) -> CodeGraphResult<Connection> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Ok(conn)
    }

    // 注：不断言 is_enabled()==false——enable() 是进程级开关，并行测试中
    // 其他用例会合法开启它；池行为由下面的直接 API 测试覆盖。

    #[test]
    fn test_lease_recycles_connection() {
        static ENABLE_ONCE: std::sync::Once = std::sync::Once::new();
        ENABLE_ONCE.call_once(enable);

        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("recycle.db");
        open_test_db(&db).unwrap();

        let lease1 = acquire(&db, |c| {
            c.pragma_update(None, "busy_timeout", 5000)?;
            Ok(())
        })
        .unwrap();
        let p = normalize_path(&db);
        let slot1 = {
            let pools = POOLS.lock().unwrap();
            pools.get(&p).cloned()
        }
        .unwrap();
        assert_eq!(slot1.0.lock().unwrap().outstanding, 1);
        drop(lease1);
        assert_eq!(slot1.0.lock().unwrap().outstanding, 0);
        assert_eq!(slot1.0.lock().unwrap().idle.len(), 1);

        // 再次借取应复用同一连接
        let _lease2 = acquire(&db, |c| {
            c.pragma_update(None, "busy_timeout", 5000)?;
            Ok(())
        })
        .unwrap();
        assert_eq!(slot1.0.lock().unwrap().idle.len(), 0);
    }

    #[test]
    fn test_with_rebuild_lock_passthrough() {
        static ENABLE_ONCE: std::sync::Once = std::sync::Once::new();
        ENABLE_ONCE.call_once(enable);

        let v = with_rebuild_lock(Path::new("__nonexistent_other_db__.db"), || 42);
        assert_eq!(v, 42);
    }

    #[test]
    fn test_begin_rebuild_waits_outstanding_lease() {
        static ENABLE_ONCE: std::sync::Once = std::sync::Once::new();
        ENABLE_ONCE.call_once(enable);

        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("drain.db");
        open_test_db(&db).unwrap();

        let lease = acquire(&db, |c| {
            c.pragma_update(None, "busy_timeout", 5000)?;
            Ok(())
        })
        .unwrap();
        let db2 = db.clone();
        let waiter = std::thread::spawn(move || begin_rebuild(&db2));
        std::thread::sleep(Duration::from_millis(300));
        // 租约未归还时重建应仍在等待
        assert!(!waiter.is_finished());
        drop(lease);
        // 租约归还后排空成功
        assert!(waiter.join().unwrap());
        // 重建期间槽位死亡保留：finish 后移除
        finish_rebuild(&db);
        let absent = POOLS.lock().unwrap().contains_key(&normalize_path(&db));
        assert!(!absent);
    }
}
