// =============================================================================
// SinoCode Models - 跨 Provider 消费账本 (Provider Activity Ledger)
// =============================================================================

// - 维护跨 provider、跨进程共享的消费账本
// - 按日/月/全部三档统计 USD 消费
// - 持久化到 ~/.sinocode/provider_activity.json，跨进程共享
// - 日期变更时自动滚动消费桶（重置日/月消费）
//
// 解决的问题：
//   sinocode 仅有 per-session 的 total_cost_usd，无跨会话、跨 provider 的消费聚合。
//   用户无法查看"今天用了多少钱"、"这个 provider 本月消费多少"。
//   本模块提供进程级、持久化的消费追踪，支持多 provider 聚合统计。
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use tracing::{debug, warn};

/// 跨进程文件锁的有效期（秒）。超过此时间的锁文件视为 stale（进程崩溃遗留），
/// 可被强制覆盖。30 秒足以覆盖正常的 load → modify → persist 流程。
const LOCK_STALE_SECS: u64 = 30;

/// CONC-BUG-002 修复：跨进程互斥锁。
///
/// 原实现 `load_from_disk() → 修改 → persist_to_disk()` 之间无任何同步，
/// CLI 与 GUI 进程并发调用时会读相同旧数据各自累加后写回，导致后写者覆盖前写者，
/// 消费记录丢失。此处用 lock 文件 + stale 检测实现简单互斥（不引入 fs2/libc 依赖）。
///
/// **注意**：这是 best-effort 锁，不保证强一致性（极端情况下 stale 检测可能误判）。
/// 对于消费账本这种非关键数据足够；若需强一致应改用 SQLite。
struct FileLock {
    path: std::path::PathBuf,
    _file: std::fs::File,
}

impl FileLock {
    fn acquire(lock_path: std::path::PathBuf) -> Option<Self> {
        // 尝试创建 lock 文件（create_new 保证原子性）
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                // R10-DEEP-024: 写入 PID + 时间戳便于 stale 检测。
                // 原实现用 `let _ =` 吞噬 write_all 错误，若写入失败，
                // stale 检测将无法识别真正的 stale 锁（因为无法读取 PID/时间戳）。
                // 现在写入失败时记 warn 日志，但仍然持有锁（避免因日志写入失败而放弃锁）。
                if let Err(e) = std::io::Write::write_all(
                    &mut file,
                    format!("{}:{}", std::process::id(), Utc::now().timestamp()).as_bytes(),
                ) {
                    warn!(
                        "ProviderActivity 写入锁文件 PID 失败（不影响锁持有）: {}",
                        e
                    );
                }
                Some(FileLock {
                    path: lock_path,
                    _file: file,
                })
            }
            Err(_) => {
                // lock 文件已存在，检查是否 stale
                if let Ok(metadata) = std::fs::metadata(&lock_path) {
                    if let Ok(modified) = metadata.modified() {
                        if let Ok(elapsed) = modified.elapsed() {
                            if elapsed.as_secs() > LOCK_STALE_SECS {
                                warn!(
                                    "ProviderActivity 锁文件已 stale（>{}s），强制覆盖",
                                    LOCK_STALE_SECS
                                );
                                // R10-DEEP-024: remove_file 失败时记 warn，
                                // 避免静默丢失失败原因（如权限不足导致锁无法释放）
                                if let Err(e) = std::fs::remove_file(&lock_path) {
                                    warn!(
                                        "ProviderActivity 删除 stale 锁文件失败 {:?}: {}",
                                        lock_path, e
                                    );
                                    return None;
                                }
                                // 递归重试一次
                                return std::fs::OpenOptions::new()
                                    .write(true)
                                    .create_new(true)
                                    .open(&lock_path)
                                    .ok()
                                    .map(|f| FileLock {
                                        path: lock_path,
                                        _file: f,
                                    });
                            }
                        }
                    }
                }
                None
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 获取账本的跨进程锁（best-effort，失败不阻塞主流程）
fn acquire_ledger_lock() -> Option<FileLock> {
    let lock_path = ledger_path().with_extension("json.lock");
    FileLock::acquire(lock_path)
}

/// 单个 Provider 的消费统计
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderSpend {
    /// 当日日期（"2026-07-24"）
    pub day_date: String,
    /// 当日消费（USD）
    pub day_usd: f64,
    /// 当月（"2026-07"）
    pub month: String,
    /// 当月消费（USD）
    pub month_usd: f64,
    /// 历史总消费（USD）
    pub all_time_usd: f64,
}

/// 单个 Provider 的活动记录
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderActivityEntry {
    /// 最后使用时间（Unix 秒）
    pub last_used_unix_secs: Option<u64>,
    /// 消费统计
    pub spend: Option<ProviderSpend>,
}

/// 消费账本快照
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderActivityStore {
    /// provider_key -> 活动记录
    pub entries: HashMap<String, ProviderActivityEntry>,
    /// 最后持久化时间
    pub last_persisted_at: Option<DateTime<Utc>>,
}

/// 进程级全局账本
static STORE: Mutex<Option<ProviderActivityStore>> = Mutex::new(None);

/// 持久化文件路径
///
/// 默认路径：`~/.sinocode/provider_activity.json`
/// 可通过 `SINOCODE_HOME` 环境变量覆盖根目录（主要用于测试隔离，
/// 与 restart_snapshot/approval_queue 等模块保持一致）。
fn ledger_path() -> std::path::PathBuf {
    // 测试/自定义覆盖：SINOCODE_HOME 环境变量优先
    if let Ok(custom_home) = std::env::var("SINOCODE_HOME") {
        if !custom_home.is_empty() {
            return std::path::PathBuf::from(custom_home).join("provider_activity.json");
        }
    }
    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join(".sinocode").join("provider_activity.json")
}

/// 获取今天的日期字符串
fn today_string() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// 获取当月字符串
fn month_string() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

/// 确保账本已加载到内存
fn ensure_loaded() {
    // CONC-BUG-005 修复：Mutex 中毒恢复
    let mut store = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if store.is_none() {
        let loaded = load_from_disk().unwrap_or_default();
        *store = Some(loaded);
    }
}

/// 从磁盘加载账本
fn load_from_disk() -> Option<ProviderActivityStore> {
    let path = ledger_path();
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return None;
        }
        Err(e) => {
            warn!("ProviderActivity 账本读取失败: {}", e);
            return None;
        }
    };
    match serde_json::from_str::<ProviderActivityStore>(&content) {
        Ok(store) => {
            debug!(
                "ProviderActivity 账本已加载: {} 个 provider",
                store.entries.len()
            );
            Some(store)
        }
        Err(e) => {
            warn!("ProviderActivity 账本解析失败: {}，将使用空账本", e);
            let bak_path = path.with_extension("json.bak");
            let _ = std::fs::rename(&path, &bak_path);
            None
        }
    }
}

/// 持久化账本到磁盘
fn persist_to_disk(store: &ProviderActivityStore) {
    let path = ledger_path();

    // 确保目录存在
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                warn!("ProviderActivity 创建目录失败: {}", e);
                return;
            }
        }
    }

    match serde_json::to_string_pretty(store) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&path, json) {
                warn!("ProviderActivity 持久化失败: {}", e);
            }
        }
        Err(e) => {
            warn!("ProviderActivity 序列化失败: {}", e);
        }
    }
}

/// 日期变更时滚动消费桶
///
/// 如果日期或月份已变更，重置对应的消费桶。
fn roll_spend(spend: &mut ProviderSpend) {
    let today = today_string();
    if spend.day_date != today {
        spend.day_date = today;
        spend.day_usd = 0.0;
    }

    let month = month_string();
    if spend.month != month {
        spend.month = month;
        spend.month_usd = 0.0;
    }
}

/// 记录一次 provider 使用
///
/// 仅更新最后使用时间，不涉及消费。
///
/// # 并发正确性（CONC-BUG-006 / TOCTOU 修复）
///
/// 旧实现的路径是：`ensure_loaded → 改内存 → drop 进程锁 → 抢跨进程锁 →
/// 直接把内存快照写盘`。跨进程锁只在**写盘**那一瞬间才拿到，而**读盘**在
/// 锁外（ensure_loaded 时）。于是：进程 A 读到 t0 的账本、进程 B 读到 t0 的
/// 账本、B 先写盘、A 后写盘——A 的快照把 B 的写入原样覆盖，B 的 `record_use`
/// 悄悄丢失。这与 `record_spend` 的做法不一致：后者持锁期间**重新从磁盘
/// 加载**再合并，所以不会丢。
///
/// 这里把 `record_use` 与 `record_spend` 统一成同一条流水线：
/// ① 抢跨进程锁 → ② 从磁盘重新加载最新账本（不复用内存缓存）→ ③ 合并本次
/// 更新 → ④ 写盘 → ⑤ 回写内存缓存。读写在同一个锁保护区内，跨进程不再有
/// 「各读各的、后写覆盖先写」的窗口。
pub fn record_use(source_key: &str) {
    // CONC-BUG-005 修复：Mutex 中毒恢复
    let mut store_guard = STORE.lock().unwrap_or_else(|e| e.into_inner());

    // CONC-BUG-002 修复：跨进程文件锁保护「读-改-写」整个临界区
    let _lock = acquire_ledger_lock();

    // 每次都从磁盘重新加载最新账本，避免跨进程覆盖（与 record_spend 同一口径）
    let mut store = match load_from_disk() {
        Some(store) => store,
        None => {
            let path = ledger_path();
            if path.exists() {
                warn!(
                    "ProviderActivity 账本读取失败但文件存在，跳过本次使用记录避免数据丢失: {}",
                    path.display()
                );
                return;
            }
            ProviderActivityStore::default()
        }
    };

    let entry = store.entries.entry(source_key.to_string()).or_default();
    entry.last_used_unix_secs = Some(Utc::now().timestamp() as u64);

    // 持久化到磁盘（持锁期间，保证进程内原子性）
    persist_to_disk(&store);

    // 更新内存缓存（供 spend_snapshot 等读取，避免每次都读磁盘）
    *store_guard = Some(store);
}

/// 记录一次消费
///
/// # 参数
/// - `source_key`: provider 标识（如 "openai:gpt-4"、"anthropic:claude-3"）
/// - `usd`: 消费金额（美元）
///
/// # 实现说明（BUG-003 + CONC-BUG-002 修复）
/// 为避免跨进程并发覆盖（CLI 和 GUI 同时运行时），使用跨进程文件锁
/// 保护 load → modify → persist 整个临界区。进程内仍用 Mutex 串行化。
pub fn record_spend(source_key: &str, usd: f64) {
    // 持锁期间完成：加载磁盘最新 → 合并 → 写回磁盘 → 更新内存缓存
    // CONC-BUG-005 修复：Mutex 中毒恢复
    let mut store_guard = STORE.lock().unwrap_or_else(|e| e.into_inner());

    // CONC-BUG-002 修复：跨进程文件锁保护临界区
    let _lock = acquire_ledger_lock();

    // BUG-003 修复：每次都从磁盘重新加载最新账本，避免跨进程覆盖
    // R13-DEEP-001: 不再 unwrap_or_default 吞噬读取失败。
    // - 文件不存在（首次运行）→ default() 合法
    // - 文件存在但读取失败（瞬时 I/O 错误）→ 磁盘上有数据但无法读取，
    //   此时写入空账本+新消费会覆盖原有数据，造成数据丢失。应中止写入。
    // - 文件存在但解析失败 → load_from_disk 已将文件重命名为 .bak，
    //   原文件已不存在，default() 合法
    let mut store = match load_from_disk() {
        Some(store) => store,
        None => {
            let path = ledger_path();
            if path.exists() {
                // 文件存在但读取失败（非 NotFound、非解析失败），
                // 磁盘上有数据但无法读取，中止写入避免覆盖。
                warn!(
                    "ProviderActivity 账本读取失败但文件存在，跳过本次消费记录避免数据丢失: {}",
                    path.display()
                );
                return;
            }
            ProviderActivityStore::default()
        }
    };

    let entry = store
        .entries
        .entry(source_key.to_string())
        .or_insert_with(Default::default);
    entry.last_used_unix_secs = Some(Utc::now().timestamp() as u64);

    let spend = entry.spend.get_or_insert_with(Default::default);
    roll_spend(spend);
    spend.day_usd += usd;
    spend.month_usd += usd;
    spend.all_time_usd += usd;

    debug!(
        "ProviderActivity 消费记录: provider={}, usd={:.6}, day={:.4}, month={:.4}, all={:.4}",
        source_key, usd, spend.day_usd, spend.month_usd, spend.all_time_usd
    );

    // 持久化到磁盘（持锁期间，保证进程内原子性）
    persist_to_disk(&store);

    // 更新内存缓存（供 spend_snapshot 等读取，避免每次都读磁盘）
    *store_guard = Some(store);
}

/// 获取单个 provider 的消费快照
pub fn spend_snapshot(source_key: &str) -> Option<ProviderSpend> {
    ensure_loaded();
    let store_guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = store_guard.as_ref()?;

    store
        .entries
        .get(source_key)
        .and_then(|e| e.spend.clone())
        .map(|mut s| {
            roll_spend(&mut s);
            s
        })
}

/// 获取所有 provider 的活动记录
pub fn all_entries() -> HashMap<String, ProviderActivityEntry> {
    ensure_loaded();
    let store_guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = store_guard.as_ref().unwrap();

    // 对每个 entry 执行 roll_spend
    let mut result = store.entries.clone();
    for entry in result.values_mut() {
        if let Some(spend) = &mut entry.spend {
            roll_spend(spend);
        }
    }
    result
}

/// 生成消费摘要文本（用于 UI 展示）
pub fn summary_text() -> String {
    let entries = all_entries();
    if entries.is_empty() {
        return "暂无消费记录".to_string();
    }

    let mut total_day = 0.0;
    let mut total_month = 0.0;
    let mut total_all = 0.0;

    for entry in entries.values() {
        if let Some(spend) = &entry.spend {
            total_day += spend.day_usd;
            total_month += spend.month_usd;
            total_all += spend.all_time_usd;
        }
    }

    format!(
        "今日: ${:.4} | 本月: ${:.4} | 总计: ${:.4}（{} 个 provider）",
        total_day,
        total_month,
        total_all,
        entries.len()
    )
}

/// 强制重新加载账本（用于配置变更或手动刷新）
pub fn reload() {
    let mut store_guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    *store_guard = load_from_disk();
}

// =============================================================================
// 单元测试
// =============================================================================
//
// R9-IMPROVE-017 (MODELS-020): 测试隔离修复。
// 此前测试直接使用真实路径 `~/.sinocode/provider_activity.json`，存在三个问题：
// 1. 测试与生产数据共用同一文件，遗留数据会让累加测试失败（如 day_usd 始终
//    包含历史运行的旧值，断言 `(day_usd - 0.03).abs() < 0.0001` 永远不成立）。
// 2. 多个测试并行运行时通过 `STORE` 全局 Mutex + `load_from_disk()` 互相干扰。
// 3. TRAE Sandbox 阻止测试写入 `C:\Users\CHY\.sinocode\`。
//
// 修复方案（与 restart_snapshot/approval_queue 模块一致）：
// - `ledger_path()` 支持 `SINOCODE_HOME` 环境变量覆盖
// - 全局 `ENV_TEST_LOCK` Mutex 序列化所有依赖 SINOCODE_HOME 的测试
// - 每个测试使用独立 tempdir，并在 setup 时调用 `reload()` 清空内存缓存
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // R9-IMPROVE-017: 全局测试锁。多个测试通过 std::env::set_var("SINOCODE_HOME", ...)
    // 修改进程级环境变量，并行执行时互相干扰。用全局 Mutex 序列化所有依赖
    // SINOCODE_HOME 的测试，确保同一时刻只有一个测试在运行。
    // 锁 poisoned 时自动恢复（避免一个测试 panic 阻塞后续所有测试）。
    static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 获取环境变量测试锁，确保 SINOCODE_HOME 相关测试串行执行
    fn env_test_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 测试 setup：获取锁 + 创建独立 tempdir + 设置 SINOCODE_HOME + 清空内存缓存
    ///
    /// 返回 (锁守卫, tempdir)。tempdir 必须在测试期间保活，否则目录被自动清理。
    ///
    /// **关键点**：每次切换 SINOCODE_HOME 后必须调用 `reload()` 清空内存中的
    /// `STORE` 缓存，否则 `ensure_loaded()` 看到 STORE 已有数据就跳过磁盘加载，
    /// 导致读到上一个测试的旧数据。
    fn setup_isolated_home() -> (std::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
        let lock = env_test_lock();
        let dir = tempfile::tempdir().expect("创建 tempdir 失败");
        std::env::set_var("SINOCODE_HOME", dir.path());
        // 清空内存缓存，强制下次 ensure_loaded 从新的 SINOCODE_HOME 加载
        reload();
        (lock, dir)
    }

    /// 测试 teardown：清空内存缓存 + 移除 SINOCODE_HOME 环境变量
    fn teardown_isolated_home() {
        // 清空内存缓存，避免影响后续测试
        let mut store_guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
        *store_guard = None;
        drop(store_guard);
        std::env::remove_var("SINOCODE_HOME");
    }

    #[test]
    fn test_roll_spend_same_day() {
        let mut spend = ProviderSpend {
            day_date: today_string(),
            month: month_string(),
            day_usd: 1.0,
            month_usd: 10.0,
            all_time_usd: 100.0,
        };

        roll_spend(&mut spend);

        // 同一天，不应重置
        assert_eq!(spend.day_usd, 1.0);
        assert_eq!(spend.month_usd, 10.0);
        assert_eq!(spend.all_time_usd, 100.0);
    }

    #[test]
    fn test_roll_spend_different_day() {
        let mut spend = ProviderSpend {
            day_date: "2020-01-01".to_string(),
            month: month_string(),
            day_usd: 5.0,
            month_usd: 10.0,
            all_time_usd: 100.0,
        };

        roll_spend(&mut spend);

        // 日期变更，日消费重置
        assert_eq!(spend.day_usd, 0.0);
        assert_eq!(spend.day_date, today_string());
        // 月份未变，月消费保留
        assert_eq!(spend.month_usd, 10.0);
        // 总计不变
        assert_eq!(spend.all_time_usd, 100.0);
    }

    #[test]
    fn test_roll_spend_different_month() {
        let mut spend = ProviderSpend {
            day_date: "2020-01-01".to_string(),
            month: "2020-01".to_string(),
            day_usd: 5.0,
            month_usd: 50.0,
            all_time_usd: 100.0,
        };

        roll_spend(&mut spend);

        // 日期和月份都变更
        assert_eq!(spend.day_usd, 0.0);
        assert_eq!(spend.month_usd, 0.0);
        assert_eq!(spend.all_time_usd, 100.0);
    }

    #[test]
    fn test_record_spend_accumulates() {
        // R9-IMPROVE-017: 使用独立 tempdir 隔离测试环境
        let _lock = setup_isolated_home().0;
        let key = "test_record_spend_accumulates";

        // tempdir 是空的，无需预先清理
        record_spend(key, 0.01);
        record_spend(key, 0.02);

        let snapshot = spend_snapshot(key).expect("应有消费快照");
        assert!(
            (snapshot.day_usd - 0.03).abs() < 0.0001,
            "day_usd 应为 0.03，实际为 {}",
            snapshot.day_usd
        );
        assert!(
            (snapshot.month_usd - 0.03).abs() < 0.0001,
            "month_usd 应为 0.03，实际为 {}",
            snapshot.month_usd
        );
        assert!(
            (snapshot.all_time_usd - 0.03).abs() < 0.0001,
            "all_time_usd 应为 0.03，实际为 {}",
            snapshot.all_time_usd
        );

        teardown_isolated_home();
    }

    #[test]
    fn test_record_use_updates_timestamp() {
        let _lock = setup_isolated_home().0;
        let key = "test_record_use_updates_timestamp";

        record_use(key);

        let entries = all_entries();
        let entry = entries.get(key).expect("应有记录");
        assert!(entry.last_used_unix_secs.is_some());
        assert!(entry.spend.is_none()); // record_use 不记录消费

        teardown_isolated_home();
    }

    #[test]
    fn test_summary_text() {
        let _lock = setup_isolated_home().0;

        let text = summary_text();
        // 空账本应返回"暂无消费记录"
        assert!(
            text.contains("暂无"),
            "空账本应显示'暂无'，实际为: {}",
            text
        );

        // 记录一笔消费后应有"今日"
        record_spend("test_summary_provider", 0.5);
        let text = summary_text();
        assert!(
            text.contains("今日"),
            "有消费记录后应显示'今日'，实际为: {}",
            text
        );

        teardown_isolated_home();
    }

    #[test]
    fn test_spend_snapshot_nonexistent() {
        let _lock = setup_isolated_home().0;

        let snapshot = spend_snapshot("nonexistent_provider_99999");
        assert!(snapshot.is_none());

        teardown_isolated_home();
    }

    #[test]
    fn test_multiple_providers_isolated() {
        let _lock = setup_isolated_home().0;
        let key1 = "test_multi_provider_1";
        let key2 = "test_multi_provider_2";

        record_spend(key1, 0.05);
        record_spend(key2, 0.10);

        let s1 = spend_snapshot(key1).expect("key1 应有快照");
        let s2 = spend_snapshot(key2).expect("key2 应有快照");

        assert!(
            (s1.day_usd - 0.05).abs() < 0.0001,
            "key1 day_usd 应为 0.05，实际为 {}",
            s1.day_usd
        );
        assert!(
            (s2.day_usd - 0.10).abs() < 0.0001,
            "key2 day_usd 应为 0.10，实际为 {}",
            s2.day_usd
        );

        // 验证 key1 不包含 key2 的消费（隔离性）
        assert!(
            (s1.month_usd - 0.05).abs() < 0.0001,
            "key1 month_usd 应为 0.05（隔离），实际为 {}",
            s1.month_usd
        );

        teardown_isolated_home();
    }
}
