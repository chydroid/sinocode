// =============================================================================
// SinoCode Core - 令牌桶限流器 (Token Bucket Rate Limiter)
// =============================================================================
// 借鉴 jcode `rate_limiter`：
// - 进程级令牌桶限流，按 provider 维度限制请求速率
// - 防止突发请求打爆 provider API（触发 429 或封禁）
// - 支持突发容量（burst）和持续速率（rate）
// - 令牌不足时返回需要等待的时间，调用方可选择等待或快速失败
//
// 解决的问题：
//   现有 network_retry.rs 仅提供被动重试和退避，无法主动限流。
//   当 agent 高频调用 provider（如并行工具触发多次推理）时，
//   可能触发 provider 的 429 限流，导致整个会话受阻。
//   本模块提供主动限流，平滑请求节奏。
// =============================================================================

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

/// 默认桶容量（突发上限）
const DEFAULT_BUCKET_CAPACITY: u32 = 5;
/// 默认令牌补充速率（每秒补充的令牌数）
const DEFAULT_REFILL_RATE_PER_SEC: f64 = 1.0;
/// 默认最大等待时间（超过则建议快速失败，秒）
const DEFAULT_MAX_WAIT_SECS: u64 = 10;

/// 令牌桶状态
#[derive(Debug, Clone)]
struct TokenBucket {
    /// 当前令牌数（可为小数，因为补充是连续的）
    tokens: f64,
    /// 桶容量（突发上限）
    capacity: u32,
    /// 每秒补充的令牌数
    refill_rate_per_sec: f64,
    /// 上次补充时间
    last_refill: Instant,
}

impl TokenBucket {
    fn new(capacity: u32, refill_rate_per_sec: f64) -> Self {
        Self {
            tokens: capacity as f64, // 初始满桶
            capacity,
            refill_rate_per_sec,
            last_refill: Instant::now(),
        }
    }

    /// 补充令牌（基于时间差连续补充）
    fn refill(&mut self, now: Instant) {
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        let refilled = elapsed * self.refill_rate_per_sec;
        self.tokens = (self.tokens + refilled).min(self.capacity as f64);
        self.last_refill = now;
    }

    /// 尝试消耗 1 个令牌
    ///
    /// 返回需要等待的时间（0 表示立即可用）。
    ///
    /// R8-BUG-014 修复：原实现在 `tokens < 1.0` 时**不消耗令牌**，仅返回等待时间。
    /// 这导致并发调用者都会获得 `allowed=true`，全部等待后执行，限流形同虚设。
    /// 修复：等待路径也预借令牌（`tokens -= 1.0`，允许为负），这样后续调用者
    /// 会看到更少的令牌，从而正确限流。拒绝路径（`acquire` 中 `wait > max_wait`）
    /// 由调用方回补预借的令牌。
    fn try_consume(&mut self, now: Instant) -> Duration {
        self.refill(now);

        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Duration::ZERO
        } else {
            // R8-BUG-014 修复：预借令牌（允许 tokens 为负），防止并发调用者绕过限流。
            // 例如：tokens=0.5 时，预借后 tokens=-0.5，下一个调用者会看到 -0.5，
            // 预借后 tokens=-1.5，等待时间递增，请求被平滑分发。
            self.tokens -= 1.0;
            // 预借后 tokens 可能为负，调用者需等待至 tokens 回到 0（回本）。
            // needed = -tokens（等价于 0.0 - tokens）。
            let needed = -self.tokens;
            // R7-BUG-006 修复：refill_rate_per_sec 为 0 或负值时除零会产生 inf，
            // Duration::from_secs_f64(inf) 会 panic。配置错误不应让进程崩溃，
            // 返回 Duration::MAX 表示"永远等不到令牌"，调用方可降级处理。
            if self.refill_rate_per_sec <= 0.0 {
                Duration::MAX
            } else {
                let wait_secs = needed / self.refill_rate_per_sec;
                Duration::from_secs_f64(wait_secs)
            }
        }
    }
}

/// 限流决策结果
#[derive(Debug, Clone)]
pub struct RateLimitDecision {
    /// 是否允许立即请求
    pub allowed: bool,
    /// 需要等待的时间（allowed=true 时为 0）
    pub wait_duration: Duration,
    /// 当前剩余令牌数（估算）
    pub remaining_tokens: f64,
    /// 桶容量
    pub capacity: u32,
}

/// 进程级全局注册表：provider_key -> TokenBucket
static REGISTRY: Mutex<Option<HashMap<String, TokenBucket>>> = Mutex::new(None);

fn ensure_init() {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if reg.is_none() {
        *reg = Some(HashMap::new());
    }
}

/// 配置或获取 provider 的限流参数
///
/// 若 provider 未配置过，按默认值创建新桶。
/// 已配置过的 provider 不受影响（避免运行时被重置）。
pub fn configure(provider_key: &str, capacity: Option<u32>, refill_rate_per_sec: Option<f64>) {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();

    // 仅在不存在时创建（避免重置已消费的令牌）
    reg.entry(provider_key.to_string()).or_insert_with(|| {
        TokenBucket::new(
            capacity.unwrap_or(DEFAULT_BUCKET_CAPACITY),
            refill_rate_per_sec.unwrap_or(DEFAULT_REFILL_RATE_PER_SEC),
        )
    });

    // 如果提供了新参数且桶已存在，更新参数（保留当前令牌数）
    if let Some(bucket) = reg.get_mut(provider_key) {
        if let Some(cap) = capacity {
            bucket.capacity = cap;
            bucket.tokens = bucket.tokens.min(cap as f64);
        }
        if let Some(rate) = refill_rate_per_sec {
            bucket.refill_rate_per_sec = rate;
        }
    }
}

/// 尝试获取请求许可（借鉴 jcode `acquire`）
///
/// # 参数
/// - `provider_key`: provider 标识（如 "openai"、"anthropic"）
/// - `max_wait`: 最大可等待时间（None 用默认值 10 秒）
///
/// # 返回
/// - `RateLimitDecision`: allowed=true 时可立即请求，allowed=false 时应快速失败或降级
pub fn acquire(provider_key: &str, max_wait: Option<Duration>) -> RateLimitDecision {
    ensure_init();
    let now = Instant::now();
    let max_wait = max_wait.unwrap_or(Duration::from_secs(DEFAULT_MAX_WAIT_SECS));

    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();

    let bucket = reg
        .entry(provider_key.to_string())
        .or_insert_with(|| TokenBucket::new(DEFAULT_BUCKET_CAPACITY, DEFAULT_REFILL_RATE_PER_SEC));

    let wait = bucket.try_consume(now);

    if wait.is_zero() {
        debug!(
            "RateLimiter[{}]: 允许请求，剩余令牌 {:.2}",
            provider_key, bucket.tokens
        );
        RateLimitDecision {
            allowed: true,
            wait_duration: Duration::ZERO,
            remaining_tokens: bucket.tokens,
            capacity: bucket.capacity,
        }
    } else if wait <= max_wait {
        debug!(
            "RateLimiter[{}]: 需等待 {:.2}s（剩余令牌 {:.2}）",
            provider_key,
            wait.as_secs_f64(),
            bucket.tokens
        );
        RateLimitDecision {
            allowed: true,
            wait_duration: wait,
            remaining_tokens: bucket.tokens,
            capacity: bucket.capacity,
        }
    } else {
        warn!(
            "RateLimiter[{}]: 请求被限流，需等待 {:.2}s 超过最大等待 {:.2}s",
            provider_key,
            wait.as_secs_f64(),
            max_wait.as_secs_f64()
        );
        // R8-BUG-014 修复：try_consume 现在在等待路径预借令牌（tokens -= 1.0），
        // 拒绝时调用方不执行请求，必须回补预借的令牌，否则会导致过度限流。
        // 注意：R3-BUG-001 当时的"删除回补"是正确的，因为那时 try_consume 不消耗令牌；
        // 现在 R8-BUG-014 改为预借令牌，回补再次成为必要。
        bucket.tokens += 1.0;
        RateLimitDecision {
            allowed: false,
            wait_duration: wait,
            remaining_tokens: bucket.tokens,
            capacity: bucket.capacity,
        }
    }
}

/// 异步等待并获取许可
///
/// 若需要等待，则 sleep 对应时长后返回 Ok(())；
/// 若超过 max_wait 则返回 Err。
pub async fn acquire_async(
    provider_key: &str,
    max_wait: Option<Duration>,
) -> Result<RateLimitDecision, String> {
    let decision = acquire(provider_key, max_wait);

    if !decision.allowed {
        return Err(format!(
            "provider {} 限流，需等待 {:.2}s",
            provider_key,
            decision.wait_duration.as_secs_f64()
        ));
    }

    if !decision.wait_duration.is_zero() {
        tokio::time::sleep(decision.wait_duration).await;
    }

    Ok(decision)
}

/// 获取 provider 的限流快照
pub fn snapshot(provider_key: &str) -> Option<(u32, f64, f64)> {
    ensure_init();
    let now = Instant::now();

    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();

    let bucket = reg.get_mut(provider_key)?;
    bucket.refill(now);

    Some((bucket.capacity, bucket.refill_rate_per_sec, bucket.tokens))
}

/// 重置 provider 的令牌桶（测试用）
pub fn reset(provider_key: &str) {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(reg) = reg.as_mut() {
        reg.remove(provider_key);
    }
}

/// 重置所有令牌桶（测试用）
#[cfg(test)]
pub fn reset_all() {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    *reg = None;
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;

    #[test]
    fn test_initial_bucket_full() {
        reset("test_initial");
        let decision = acquire("test_initial", None);
        assert!(decision.allowed);
        assert!(decision.wait_duration.is_zero());
        // 满桶 5 个令牌，消耗 1 个后应剩 4
        assert!((decision.remaining_tokens - 4.0).abs() < 0.1);
    }

    #[test]
    fn test_burst_capacity() {
        reset("test_burst");
        // 默认容量 5，连续 5 次应都允许
        for i in 0..5 {
            let d = acquire("test_burst", None);
            assert!(d.allowed, "第 {} 次请求应被允许", i + 1);
            assert!(d.wait_duration.is_zero(), "第 {} 次应无需等待", i + 1);
        }
        // 第 6 次应需要等待
        let d6 = acquire("test_burst", None);
        // 可能 allowed=true 但需等待，也可能 allowed=false
        assert!(!d6.wait_duration.is_zero(), "第 6 次应需要等待");
    }

    #[test]
    fn test_refill_over_time() {
        reset("test_refill");
        // 配置高速补充：容量 2，每秒 10 个
        configure("test_refill", Some(2), Some(10.0));

        // 消耗 2 个
        acquire("test_refill", None);
        acquire("test_refill", None);

        // 第 3 个应需要等待
        let d3 = acquire("test_refill", None);
        assert!(!d3.wait_duration.is_zero());

        // 等待 200ms 应补充 2 个令牌（10/s * 0.2s = 2）
        sleep(Duration::from_millis(200));

        let d4 = acquire("test_refill", None);
        assert!(d4.allowed);
        assert!(d4.wait_duration.is_zero(), "补充后应立即可用");
    }

    #[test]
    fn test_max_wait_exceeded() {
        reset("test_max_wait");
        // 容量 1，每秒 0.1 个（10 秒才补充 1 个）
        configure("test_max_wait", Some(1), Some(0.1));

        // 消耗唯一的令牌
        acquire("test_max_wait", None);

        // 第 2 次需等待 10 秒，超过 max_wait=1 秒
        let d = acquire("test_max_wait", Some(Duration::from_secs(1)));
        assert!(!d.allowed, "超过最大等待应拒绝");
        assert!(d.wait_duration.as_secs() >= 9, "应需等待约 10 秒");
    }

    #[test]
    fn test_max_wait_within() {
        reset("test_max_wait_ok");
        // 容量 1，每秒 5 个
        configure("test_max_wait_ok", Some(1), Some(5.0));

        acquire("test_max_wait_ok", None);

        // 第 2 次需等待 0.2 秒，在 max_wait=1 秒内
        let d = acquire("test_max_wait_ok", Some(Duration::from_secs(1)));
        assert!(d.allowed, "在最大等待内应允许");
        assert!(!d.wait_duration.is_zero(), "应需短暂等待");
        assert!(d.wait_duration.as_millis() < 300, "应在 300ms 内");
    }

    #[test]
    fn test_configure_updates_existing() {
        reset("test_configure_update");
        configure("test_configure_update", Some(5), Some(1.0));
        acquire("test_configure_update", None); // 消耗 1

        // 更新容量为 10，当前令牌应被保留（min(4, 10)=4）
        configure("test_configure_update", Some(10), None);
        let snap = snapshot("test_configure_update").unwrap();
        assert_eq!(snap.0, 10); // capacity
        assert!(snap.2 > 3.0 && snap.2 < 5.0, "令牌应保留约 4 个");
    }

    #[test]
    fn test_snapshot_nonexistent() {
        reset("test_snap_nonexistent");
        assert!(snapshot("test_snap_nonexistent").is_none());
    }

    #[test]
    fn test_acquire_async_immediate() {
        reset("test_async_immediate");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(acquire_async("test_async_immediate", None));
        assert!(result.is_ok());
        let decision = result.unwrap();
        assert!(decision.allowed);
    }

    #[test]
    fn test_acquire_async_with_wait() {
        reset("test_async_wait");
        configure("test_async_wait", Some(1), Some(5.0));
        acquire("test_async_wait", None); // 消耗令牌

        let rt = tokio::runtime::Runtime::new().unwrap();
        let start = Instant::now();
        let result = rt.block_on(acquire_async(
            "test_async_wait",
            Some(Duration::from_secs(2)),
        ));
        let elapsed = start.elapsed();

        assert!(result.is_ok());
        // 应等待了约 200ms
        assert!(elapsed.as_millis() >= 150, "应已等待");
    }

    #[test]
    fn test_acquire_async_rejected() {
        reset("test_async_rejected");
        configure("test_async_rejected", Some(1), Some(0.01)); // 极慢补充
        acquire("test_async_rejected", None);

        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(acquire_async(
            "test_async_rejected",
            Some(Duration::from_millis(100)),
        ));
        assert!(result.is_err());
    }

    /// R8-BUG-014 回归测试：验证并发调用者获得递增的等待时间，限流器正确工作。
    ///
    /// 修复前：try_consume 在 tokens < 1.0 时不消耗令牌，多个调用者获得相同
    /// 的 wait_duration，全部等待后执行，限流形同虚设。
    /// 修复后：try_consume 预借令牌，后续调用者看到更少的令牌，等待时间递增。
    #[test]
    fn test_concurrent_callers_increasing_wait() {
        reset("test_concurrent_wait");
        // 容量 1，每秒 1 个令牌
        configure("test_concurrent_wait", Some(1), Some(1.0));

        // 第一次：满桶消耗，立即可用
        let d1 = acquire("test_concurrent_wait", None);
        assert!(d1.allowed);
        assert!(d1.wait_duration.is_zero());

        // 第二次：tokens=0，预借后 tokens=-1.0，wait ≈ 1.0s
        let d2 = acquire("test_concurrent_wait", Some(Duration::from_secs(5)));
        assert!(d2.allowed);
        assert!(d2.wait_duration.as_millis() >= 900, "第二次应等待约 1s");

        // 第三次：tokens=-1.0，预借后 tokens=-2.0，wait ≈ 2.0s（递增）
        let d3 = acquire("test_concurrent_wait", Some(Duration::from_secs(5)));
        assert!(d3.allowed);
        assert!(
            d3.wait_duration.as_millis() >= 1900,
            "第三次应等待约 2s（递增），实际: {}ms",
            d3.wait_duration.as_millis()
        );

        // 第四次：tokens=-2.0，预借后 tokens=-3.0，wait ≈ 3.0s（继续递增）
        let d4 = acquire("test_concurrent_wait", Some(Duration::from_secs(5)));
        assert!(d4.allowed);
        assert!(
            d4.wait_duration.as_millis() >= 2900,
            "第四次应等待约 3s（递增），实际: {}ms",
            d4.wait_duration.as_millis()
        );
    }

    /// R8-BUG-014 回归测试：拒绝路径回补预借令牌，避免过度限流。
    #[test]
    fn test_reject_refunds_preborrowed_token() {
        reset("test_reject_refund");
        // 容量 1，每秒 0.1 个令牌（10s 补充 1 个）
        configure("test_reject_refund", Some(1), Some(0.1));

        // 消耗唯一令牌
        acquire("test_reject_refund", None);

        // 第二次：预借后 tokens=-1.0，wait ≈ 10s，超过 max_wait=1s → 拒绝并回补
        let d2 = acquire("test_reject_refund", Some(Duration::from_secs(1)));
        assert!(!d2.allowed);

        // 回补后 tokens=0。再次拒绝应保持 tokens=0（不会因反复拒绝而变成正数）
        let d3 = acquire("test_reject_refund", Some(Duration::from_secs(1)));
        assert!(!d3.allowed);

        // 反复拒绝不应让 tokens 超过 capacity（原 R3-BUG-001 的问题）
        for _ in 0..10 {
            let _ = acquire("test_reject_refund", Some(Duration::from_secs(1)));
        }
        let snap = snapshot("test_reject_refund").unwrap();
        assert!(
            snap.2 <= 1.0,
            "反复拒绝后 tokens 不应超过 capacity，实际: {:.2}",
            snap.2
        );
    }
}
