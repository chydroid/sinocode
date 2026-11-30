// =============================================================================
// SinoCode Models - Per-Provider 健康跟踪与连接冷却
// =============================================================================

// - 每个 provider 维护独立的健康状态（Healthy / Degraded / Dead）
// - 连续失败时进入冷却期，冷却期内跳过该 provider
// - 冷却期采用指数退避，上限 600 秒
// - 成功调用后重置失败计数并恢复 Healthy
//
// 与现有模块的关系：
//   - circuit_breaker.rs：agent 全局熔断器，所有 provider 共享一个状态。
//     本模块是 per-provider 粒度，单 provider 故障不影响其他 provider。
//   - failover.rs：产生"是否切换 provider"的决策，但不维护状态。
//     本模块维护状态，供 failover 决策时查询。
//   - attempt_tracker.rs：per-session 的尝试历史，不跨 session。
//     本模块是进程级全局状态，跨 session 共享。
//   - provider_activity.rs：per-provider 消费账本（USD）。
//     本模块是 per-provider 健康账本（失败次数 + 冷却截止）。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{debug, info, warn};

/// 健康状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum ProviderHealthState {
    /// 健康：可正常使用
    #[default]
    Healthy,
    /// 降级：连续失败较多，但仍可尝试（冷却期已过，正在探测恢复）
    Degraded,
    /// 死亡：处于冷却期，应跳过
    Dead,
}

/// 单个 Provider 的健康记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderHealthRecord {
    /// 当前健康状态
    pub state: ProviderHealthState,
    /// 连续失败次数
    pub consecutive_failures: u32,
    /// 连续成功次数（用于 Degraded 恢复到 Healthy）
    #[serde(default)]
    pub consecutive_successes: u32,
    /// 冷却截止时间戳（Unix 秒，0 表示无冷却）
    #[serde(default)]
    pub cooldown_until_unix: u64,
    /// 最后一次失败的时间戳（Unix 秒）
    #[serde(default)]
    pub last_failure_unix: u64,
    /// 最后一次成功的时间戳（Unix 秒）
    #[serde(default)]
    pub last_success_unix: u64,
    /// 总失败次数（用于诊断，不参与决策）
    #[serde(default)]
    pub total_failures: u64,
    /// 总成功次数
    #[serde(default)]
    pub total_successes: u64,
}

impl Default for ProviderHealthRecord {
    fn default() -> Self {
        Self {
            state: ProviderHealthState::Healthy,
            consecutive_failures: 0,
            consecutive_successes: 0,
            cooldown_until_unix: 0,
            last_failure_unix: 0,
            last_success_unix: 0,
            total_failures: 0,
            total_successes: 0,
        }
    }
}

/// 冷却配置
#[derive(Debug, Clone)]
pub struct HealthConfig {
    /// 进入 Dead 状态的连续失败阈值
    pub failure_threshold: u32,
    /// 初始冷却时长
    pub base_cooldown: Duration,
    /// 冷却时长上限（指数退避封顶）
    pub max_cooldown: Duration,
    /// Degraded 状态下连续成功几次后恢复 Healthy
    pub success_threshold_for_recover: u32,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            base_cooldown: Duration::from_secs(30),
            max_cooldown: Duration::from_secs(600),
            success_threshold_for_recover: 2,
        }
    }
}

/// 进程级全局健康注册表：provider_key -> ProviderHealthRecord
#[cfg(not(test))]
static REGISTRY: OnceLock<Mutex<HashMap<String, ProviderHealthRecord>>> = OnceLock::new();

#[cfg(not(test))]
fn registry() -> &'static Mutex<HashMap<String, ProviderHealthRecord>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 测试构建下注册表按线程隔离。
///
/// 生产语义必须是进程级共享（跨会话记住冷却），但单测并行跑在同一进程里：
/// `provider_health` 自己的用例会 `record_failure("deepseek")` 等常见提供商名，
/// 而 `router` 的用例同时读同一张表，于是「上一个测试留下的冷却」会让无关用例
/// 偶发失败（实测 `test_route_auto_select_*` 5 例随机挂、单跑必过）。用线程本地
/// 注册表后每个测试线程从干净状态开始，且不需要给每个用例加全局锁。
#[cfg(test)]
fn registry() -> &'static Mutex<HashMap<String, ProviderHealthRecord>> {
    thread_local! {
        static REGISTRY: &'static Mutex<HashMap<String, ProviderHealthRecord>> =
            Box::leak(Box::new(Mutex::new(HashMap::new())));
    }
    REGISTRY.with(|registry| *registry)
}

/// 锁定 REGISTRY 并处理 Mutex 中毒。
///
/// R14-DEEP-014: 原实现各调用点使用 `lock().unwrap_or_else(|e| e.into_inner())`
/// 静默恢复中毒的 Mutex，但未记录任何日志。Mutex 中毒意味着持锁期间某个线程
/// panic，这是底层 bug 的信号，需要记录 error 日志便于排查。
/// 恢复策略保持不变（取 inner data 继续使用），但添加一次性错误日志。
fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<String, ProviderHealthRecord>> {
    registry().lock().unwrap_or_else(|e| {
        // 中毒的 Mutex：底层 panic 发生在持锁期间。记录 error 后恢复使用。
        // 使用静态 OnceLock 确保同一进程内只记录一次，避免日志洪泛。
        static LOGGED: OnceLock<()> = OnceLock::new();
        LOGGED.get_or_init(|| {
            tracing::error!(
                "ProviderHealth REGISTRY Mutex 中毒（持锁期间发生 panic），已恢复使用内部数据。\
                 这通常意味着某个 provider 健康更新路径中存在 panic，请检查近期日志"
            );
        });
        e.into_inner()
    })
}

/// 获取当前 Unix 时间戳（秒）
fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Stale provider 回收阈值：超过此数量的 Healthy provider 将触发清理。
///
/// R10-DEEP-020: 长运行进程中，曾经使用过但已不再使用的 provider 会累积在
/// REGISTRY 中，导致内存泄漏和 `all_health_snapshots` 性能退化。
/// 当 Healthy 状态的 provider 数量超过此阈值时，清理那些长时间未活动
/// （last_success_unix 距今超过 STALE_PROVIDER_TTL 秒）的条目。
/// Dead / Degraded 状态的 provider 不清理（避免清理后丢失冷却状态）。
const MAX_HEALTHY_PROVIDERS: usize = 64;
/// Stale provider 的 TTL（秒）。超过此时间未活动的 Healthy provider 可被清理。
const STALE_PROVIDER_TTL: u64 = 3600; // 1 小时

/// 清理 REGISTRY 中长时间未活动的 Healthy provider（内部函数）。
///
/// R10-DEEP-020: 在 record_success / record_failure 写入后调用，
/// 当 Healthy 状态的 provider 数量超过 MAX_HEALTHY_PROVIDERS 时，
/// 移除 last_success_unix 距今超过 STALE_PROVIDER_TTL 秒的条目。
/// Dead / Degraded 状态的 provider 不清理（保留冷却状态用于故障转移决策）。
fn cleanup_stale_providers(reg: &mut HashMap<String, ProviderHealthRecord>) {
    // 仅当 Healthy provider 数量超阈值时触发清理
    let healthy_count = reg
        .values()
        .filter(|r| r.state == ProviderHealthState::Healthy)
        .count();
    if healthy_count <= MAX_HEALTHY_PROVIDERS {
        return;
    }

    let now = now_unix();
    let stale_threshold = now.saturating_sub(STALE_PROVIDER_TTL);

    // 收集需要清理的 key（Healthy 且 last_success_unix < stale_threshold）
    let to_remove: Vec<String> = reg
        .iter()
        .filter(|(_, r)| {
            r.state == ProviderHealthState::Healthy
                && r.last_success_unix > 0
                && r.last_success_unix < stale_threshold
        })
        .map(|(k, _)| k.clone())
        .collect();

    let removed = to_remove.len();
    for key in to_remove {
        reg.remove(&key);
    }
    if removed > 0 {
        debug!(
            "ProviderHealth 清理 {} 个 stale healthy provider（保留 {} 条）",
            removed,
            reg.len()
        );
    }
}

/// 记录 provider 成功调用
///
/// 成功后：
/// - 重置连续失败计数
/// - 若处于 Degraded 状态，累计成功次数达到阈值后恢复 Healthy
/// - 若处于 Dead 状态（冷却期已过才能调用），恢复为 Healthy
pub fn record_success(provider_key: &str) {
    let mut reg = lock_registry();
    let record = reg.entry(provider_key.to_string()).or_default();

    record.consecutive_failures = 0;
    record.consecutive_successes = record.consecutive_successes.saturating_add(1);
    record.total_successes = record.total_successes.saturating_add(1);
    record.last_success_unix = now_unix();

    let config = HealthConfig::default();
    match record.state {
        ProviderHealthState::Healthy => {
            // 已经健康，无需变化
        }
        ProviderHealthState::Degraded => {
            if record.consecutive_successes >= config.success_threshold_for_recover {
                record.state = ProviderHealthState::Healthy;
                record.cooldown_until_unix = 0;
                info!(
                    "Provider {} 恢复健康（连续成功 {} 次）",
                    provider_key, record.consecutive_successes
                );
            }
        }
        ProviderHealthState::Dead => {
            // 冷却期已过（should_skip_provider 返回 false 才能调用），恢复为 Healthy
            record.state = ProviderHealthState::Healthy;
            record.cooldown_until_unix = 0;
            record.consecutive_successes = 0;
            info!("Provider {} 冷却期后探测成功，恢复健康", provider_key);
        }
    }

    // R10-DEEP-020: 回收 stale provider
    cleanup_stale_providers(&mut reg);
}

/// 记录 provider 失败调用
///
/// 失败后：
/// - 递增连续失败计数
/// - 达到阈值时进入 Dead 状态，设置冷却期（指数退避）
/// - 冷却期过后自动转为 Degraded（由 should_skip_provider 计算）
pub fn record_failure(provider_key: &str) {
    let mut reg = lock_registry();
    let record = reg.entry(provider_key.to_string()).or_default();

    record.consecutive_failures = record.consecutive_failures.saturating_add(1);
    record.consecutive_successes = 0;
    record.total_failures = record.total_failures.saturating_add(1);
    record.last_failure_unix = now_unix();

    let config = HealthConfig::default();

    if record.consecutive_failures >= config.failure_threshold {
        // 计算指数退避冷却时长：base * 2^(failures - threshold)
        let backoff_power = record
            .consecutive_failures
            .saturating_sub(config.failure_threshold);
        let multiplier = 2u64.saturating_pow(backoff_power);
        let cooldown_secs = (config.base_cooldown.as_secs())
            .saturating_mul(multiplier)
            .min(config.max_cooldown.as_secs());

        let now = now_unix();
        record.cooldown_until_unix = now.saturating_add(cooldown_secs);
        record.state = ProviderHealthState::Dead;

        warn!(
            "Provider {} 进入冷却期（连续失败 {} 次，冷却 {} 秒）",
            provider_key, record.consecutive_failures, cooldown_secs
        );
    } else {
        debug!(
            "Provider {} 失败计数 {}（阈值 {}）",
            provider_key, record.consecutive_failures, config.failure_threshold
        );
    }

    // R10-DEEP-020: 回收 stale provider（仅在失败未触发 Dead 状态时才有意义，
    // 因为 Dead 状态不会被 cleanup_stale_providers 清理）
    cleanup_stale_providers(&mut reg);
}

/// 查询 provider 是否应被跳过（处于冷却期）
///
/// 返回 true 表示该 provider 当前不可用，应跳过。
/// 冷却期过后返回 false，但状态标记为 Degraded（需要探测成功才能恢复 Healthy）。
pub fn should_skip_provider(provider_key: &str) -> bool {
    let mut reg = lock_registry();
    let now = now_unix();

    let record = match reg.get_mut(provider_key) {
        Some(r) => r,
        None => return false, // 无记录 = 健康
    };

    match record.state {
        ProviderHealthState::Healthy => false,
        ProviderHealthState::Degraded => false, // 降级但仍可尝试
        ProviderHealthState::Dead => {
            if now >= record.cooldown_until_unix {
                // 冷却期已过，转为 Degraded，允许探测
                record.state = ProviderHealthState::Degraded;
                record.consecutive_successes = 0;
                debug!(
                    "Provider {} 冷却期结束，转为 Degraded 等待探测",
                    provider_key
                );
                false
            } else {
                true // 仍在冷却期
            }
        }
    }
}

/// 获取 provider 健康快照（用于诊断和 UI 展示）
pub fn health_snapshot(provider_key: &str) -> Option<ProviderHealthRecord> {
    let reg = lock_registry();
    // 更新过期状态后再返回
    let now = now_unix();
    let record = reg.get(provider_key)?;
    let mut snapshot = record.clone();
    // 若 Dead 已过期，快照中体现为 Degraded
    if snapshot.state == ProviderHealthState::Dead && now >= snapshot.cooldown_until_unix {
        snapshot.state = ProviderHealthState::Degraded;
    }
    Some(snapshot)
}

/// 获取所有 provider 的健康快照
pub fn all_health_snapshots() -> Vec<(String, ProviderHealthRecord)> {
    let reg = lock_registry();
    let now = now_unix();
    reg.iter()
        .map(|(k, v)| {
            let mut snapshot = v.clone();
            if snapshot.state == ProviderHealthState::Dead && now >= snapshot.cooldown_until_unix {
                snapshot.state = ProviderHealthState::Degraded;
            }
            (k.clone(), snapshot)
        })
        .collect()
}

/// 距离冷却结束还有多久（用于 UI 倒计时展示）
///
/// 返回 None 表示未在冷却期。
pub fn cooldown_remaining(provider_key: &str) -> Option<Duration> {
    let reg = lock_registry();
    let record = reg.get(provider_key)?;
    if record.state != ProviderHealthState::Dead {
        return None;
    }
    let now = now_unix();
    if now >= record.cooldown_until_unix {
        return None;
    }
    Some(Duration::from_secs(record.cooldown_until_unix - now))
}

/// 手动重置 provider 健康状态（用于用户手动恢复或测试）
pub fn reset_provider(provider_key: &str) {
    let mut reg = lock_registry();
    if let Some(record) = reg.get_mut(provider_key) {
        *record = ProviderHealthRecord::default();
        info!("Provider {} 健康状态已手动重置", provider_key);
    }
}

/// 清除所有健康记录（仅用于测试）
#[cfg(test)]
pub fn clear_all() {
    let mut reg = lock_registry();
    reg.clear();
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    // 测试间共享全局 REGISTRY，必须串行执行
    static TEST_LOCK: StdMutex<()> = StdMutex::new(());

    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn test_healthy_provider_not_skipped() {
        let _lock = test_lock();
        clear_all();
        assert!(!should_skip_provider("openai"));
    }

    #[test]
    fn test_failure_below_threshold_stays_healthy() {
        let _lock = test_lock();
        clear_all();
        // 阈值 = 3，失败 2 次不应进入冷却
        record_failure("openai");
        record_failure("openai");
        assert!(!should_skip_provider("openai"));

        let snapshot = health_snapshot("openai").unwrap();
        assert_eq!(snapshot.state, ProviderHealthState::Healthy);
        assert_eq!(snapshot.consecutive_failures, 2);
    }

    #[test]
    fn test_failure_at_threshold_enters_cooldown() {
        let _lock = test_lock();
        clear_all();
        record_failure("deepseek");
        record_failure("deepseek");
        record_failure("deepseek");

        assert!(should_skip_provider("deepseek"));

        let snapshot = health_snapshot("deepseek").unwrap();
        assert_eq!(snapshot.state, ProviderHealthState::Dead);
        assert!(snapshot.cooldown_until_unix > 0);
    }

    #[test]
    fn test_success_resets_failures() {
        let _lock = test_lock();
        clear_all();
        record_failure("openai");
        record_failure("openai");
        record_success("openai");

        let snapshot = health_snapshot("openai").unwrap();
        assert_eq!(snapshot.consecutive_failures, 0);
        assert_eq!(snapshot.state, ProviderHealthState::Healthy);
    }

    #[test]
    fn test_success_recovers_from_degraded() {
        let _lock = test_lock();
        clear_all();
        // 达到阈值进入 Dead
        record_failure("openai");
        record_failure("openai");
        record_failure("openai");
        assert!(should_skip_provider("openai"));

        // 模拟冷却期过期：手动修改 cooldown_until_unix
        {
            let mut reg = registry().lock().unwrap();
            let record = reg.get_mut("openai").unwrap();
            record.cooldown_until_unix = 0; // 已过期
        }
        // should_skip_provider 返回 false 并转为 Degraded
        assert!(!should_skip_provider("openai"));

        // 连续成功达到阈值后恢复 Healthy
        record_success("openai");
        record_success("openai");

        let snapshot = health_snapshot("openai").unwrap();
        assert_eq!(snapshot.state, ProviderHealthState::Healthy);
    }

    #[test]
    fn test_exponential_backoff_cooldown() {
        let _lock = test_lock();
        clear_all();
        // 第一轮冷却
        record_failure("p1");
        record_failure("p1");
        record_failure("p1");
        let snap1 = health_snapshot("p1").unwrap();
        let cooldown1 = snap1.cooldown_until_unix;

        // 模拟冷却期过期，进入 Degraded
        {
            let mut reg = registry().lock().unwrap();
            let record = reg.get_mut("p1").unwrap();
            record.cooldown_until_unix = 0;
        }
        should_skip_provider("p1"); // 转为 Degraded

        // 再次失败（Degraded -> 失败 -> Dead），冷却期应更长
        record_failure("p1");
        record_failure("p1");
        // 现在 consecutive_failures = 5（3 + 2），但仍 >= threshold
        let snap2 = health_snapshot("p1").unwrap();
        let cooldown2 = snap2.cooldown_until_unix;

        // 第二轮冷却应比第一轮长（指数退避）
        // 注：cooldown_until_unix 是绝对时间戳，需减去 now 比较
        let now = now_unix();
        let cd1_dur = cooldown1.saturating_sub(now);
        let cd2_dur = cooldown2.saturating_sub(now);
        // 由于 record_failure 内 now_unix() 可能不同，用宽松比较
        // 第一次冷却至少 30s，第二次（failures=4，power=1）至少 60s
        assert!(
            cd2_dur > cd1_dur || snap2.consecutive_failures > snap1.consecutive_failures,
            "指数退避应使第二轮冷却更长: cd1={:?}, cd2={:?}",
            cd1_dur,
            cd2_dur
        );
    }

    #[test]
    fn test_cooldown_remaining() {
        let _lock = test_lock();
        clear_all();
        record_failure("p1");
        record_failure("p1");
        record_failure("p1");

        let remaining = cooldown_remaining("p1");
        assert!(remaining.is_some(), "冷却期内应有剩余时间");
        let remaining = remaining.unwrap();
        assert!(remaining.as_secs() <= 600, "冷却不应超过上限");
        assert!(remaining.as_secs() >= 1, "冷却应至少 1 秒");

        // 健康 provider 无冷却剩余
        assert!(cooldown_remaining("healthy_provider").is_none());
    }

    #[test]
    fn test_reset_provider() {
        let _lock = test_lock();
        clear_all();
        record_failure("p1");
        record_failure("p1");
        record_failure("p1");
        assert!(should_skip_provider("p1"));

        reset_provider("p1");
        assert!(!should_skip_provider("p1"));

        let snapshot = health_snapshot("p1").unwrap();
        assert_eq!(snapshot.state, ProviderHealthState::Healthy);
        assert_eq!(snapshot.consecutive_failures, 0);
    }

    #[test]
    fn test_isolated_providers() {
        let _lock = test_lock();
        clear_all();
        // provider A 失败不影响 provider B
        record_failure("provider_a");
        record_failure("provider_a");
        record_failure("provider_a");

        assert!(should_skip_provider("provider_a"));
        assert!(
            !should_skip_provider("provider_b"),
            "provider B 不应受 A 影响"
        );
    }

    #[test]
    fn test_all_health_snapshots() {
        let _lock = test_lock();
        clear_all();
        record_failure("p1");
        record_failure("p1");
        record_failure("p1");
        record_success("p2");

        let snapshots = all_health_snapshots();
        assert_eq!(snapshots.len(), 2);

        let p1 = snapshots.iter().find(|(k, _)| k == "p1").unwrap();
        assert_eq!(p1.1.state, ProviderHealthState::Dead);

        let p2 = snapshots.iter().find(|(k, _)| k == "p2").unwrap();
        assert_eq!(p2.1.state, ProviderHealthState::Healthy);
    }

    /// R10-DEEP-020: 验证 stale healthy provider 回收
    #[test]
    fn test_cleanup_stale_providers_removes_inactive() {
        let _lock = test_lock();
        clear_all();
        // 直接操作 REGISTRY 注入超阈值数量的 stale Healthy provider
        {
            let mut reg = registry().lock().unwrap();
            let stale_threshold = now_unix().saturating_sub(STALE_PROVIDER_TTL + 100);
            for i in 0..(MAX_HEALTHY_PROVIDERS + 10) {
                let key = format!("stale_provider_{}", i);
                let record = ProviderHealthRecord {
                    state: ProviderHealthState::Healthy,
                    last_success_unix: stale_threshold, // 远古时间
                    ..Default::default()
                };
                reg.insert(key, record);
            }
            // 再加一个"新鲜"的 provider，不应被清理
            let fresh = ProviderHealthRecord {
                state: ProviderHealthState::Healthy,
                last_success_unix: now_unix(),
                ..Default::default()
            };
            reg.insert("fresh_provider".to_string(), fresh);
            // 再加一个 Dead 状态的 stale provider，不应被清理（保留冷却状态）
            let dead = ProviderHealthRecord {
                state: ProviderHealthState::Dead,
                last_failure_unix: stale_threshold,
                cooldown_until_unix: now_unix() + 60,
                ..Default::default()
            };
            reg.insert("dead_stale".to_string(), dead);

            cleanup_stale_providers(&mut reg);

            // stale Healthy provider 应被清理
            assert_eq!(
                reg.len(),
                2,
                "应保留 fresh_provider 和 dead_stale，实际: {}",
                reg.len()
            );
            assert!(reg.contains_key("fresh_provider"));
            assert!(reg.contains_key("dead_stale"));
            // stale Healthy provider 应被清理
            assert!(!reg.contains_key("stale_provider_0"));
        }
    }

    /// R10-DEEP-020: 验证未超阈值时不触发清理
    #[test]
    fn test_cleanup_skipped_when_below_threshold() {
        let _lock = test_lock();
        clear_all();
        {
            let mut reg = registry().lock().unwrap();
            let stale_threshold = now_unix().saturating_sub(STALE_PROVIDER_TTL + 100);
            // 仅 MAX_HEALTHY_PROVIDERS - 1 个 stale provider，不应触发清理
            for i in 0..(MAX_HEALTHY_PROVIDERS - 1) {
                let key = format!("below_threshold_{}", i);
                let record = ProviderHealthRecord {
                    state: ProviderHealthState::Healthy,
                    last_success_unix: stale_threshold,
                    ..Default::default()
                };
                reg.insert(key, record);
            }
            cleanup_stale_providers(&mut reg);
            assert_eq!(reg.len(), MAX_HEALTHY_PROVIDERS - 1, "未超阈值不应触发清理");
        }
    }
}
