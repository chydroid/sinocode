// =============================================================================
// CnCoder Core - 工具并行预算 (Tool Parallelism Budget)
// =============================================================================
// 借鉴 jcode `parallelism_budget`：
// - 限制单层内并发执行的工具数量，防止一次性 spawn 过多任务
// - 基于系统负载和provider速率动态调整并行度
// - 提供 Semaphore 风格的许可获取/释放
//
// 解决的问题：
//   现有 execute_concurrent 直接 join_set.spawn 全部并发工具，
//   单层若有 20 个工具会一次性 spawn 20 个 task，
//   可能导致：CPU 过载、文件句柄耗尽、provider 触发限流。
//   本模块提供动态并行度限制，平滑资源占用。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// 默认最大并行度
const DEFAULT_MAX_CONCURRENT: usize = 8;
/// 最小并行度（即使系统负载高也保留）
const MIN_CONCURRENT: usize = 2;
/// 自适应检查间隔
const ADAPTIVE_CHECK_INTERVAL_SECS: u64 = 30;

/// 并行预算配置
#[derive(Debug, Clone)]
struct BudgetConfig {
    /// 最大并行度上限
    max_concurrent: usize,
    /// 当前生效的并行度（可能因负载动态降低）
    current_concurrent: usize,
    /// 是否启用自适应调整
    adaptive: bool,
    /// 上次自适应检查时间
    last_check: Option<Instant>,
    /// 最近工具成功率（0.0-1.0），低于阈值时降低并行度
    recent_success_rate: f64,
    /// 最近工具执行样本数
    recent_samples: usize,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            current_concurrent: DEFAULT_MAX_CONCURRENT,
            adaptive: true,
            last_check: None,
            recent_success_rate: 1.0,
            recent_samples: 0,
        }
    }
}

/// 并行预算快照
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParallelismBudgetSnapshot {
    pub max_concurrent: usize,
    pub current_concurrent: usize,
    pub adaptive: bool,
    pub recent_success_rate: f64,
    pub recent_samples: usize,
}

/// 进程级全局预算
static BUDGET: Mutex<Option<BudgetConfig>> = Mutex::new(None);

// R3-BUG-002 修复：统一使用 BUG-046 mutex 中毒恢复策略，避免级联 panic
fn lock_budget() -> std::sync::MutexGuard<'static, Option<BudgetConfig>> {
    BUDGET.lock().unwrap_or_else(|e| e.into_inner())
}

fn ensure_init() {
    let mut b = lock_budget();
    if b.is_none() {
        *b = Some(BudgetConfig::default());
    }
}

/// 配置最大并行度
pub fn configure(max_concurrent: usize, adaptive: bool) {
    ensure_init();
    let mut b = lock_budget();
    let b = b.as_mut().unwrap();

    b.max_concurrent = max_concurrent.max(MIN_CONCURRENT);
    b.adaptive = adaptive;
    // 当前并行度不超过新的上限
    b.current_concurrent = b.current_concurrent.min(b.max_concurrent);

    info!(
        "ParallelismBudget: 最大并行度={}, 自适应={}",
        b.max_concurrent, b.adaptive
    );
}

/// 获取当前生效的并行度
pub fn current_concurrent() -> usize {
    ensure_init();
    maybe_adapt();

    let b = lock_budget();
    b.as_ref()
        .map(|b| b.current_concurrent)
        .unwrap_or(DEFAULT_MAX_CONCURRENT)
}

/// 记录工具执行结果（用于自适应调整）
pub fn record_tool_result(success: bool) {
    ensure_init();
    let mut b = lock_budget();
    let b = b.as_mut().unwrap();

    b.recent_samples += 1;

    // 简单移动平均：新样本权重 0.1
    let weight = 0.1;
    if success {
        b.recent_success_rate = b.recent_success_rate * (1.0 - weight) + 1.0 * weight;
    } else {
        b.recent_success_rate = b.recent_success_rate * (1.0 - weight);
    }

    // R3-BUG-004 修复：样本数过多时同步重置成功率为乐观初值，
    // 避免样本计数与成功率窗口语义不一致（计数显示 50 但成功率仍是 100+ 样本的长期历史）。
    if b.recent_samples > 100 {
        b.recent_samples = 50;
        b.recent_success_rate = 1.0;
    }
}

/// 自适应调整并行度
///
/// R3-BUG-003 修复：原实现采用"先检查后修改"的双次加锁模式，
/// 两次加锁之间存在 TOCTOU 窗口，高并发下多个线程可同时通过第一次检查，
/// 然后依次进入第二次加锁段，导致并行度被重复下调。
/// 现合并为单次加锁，在持锁期间完成检查与修改。
fn maybe_adapt() {
    let now = Instant::now();
    let mut b = lock_budget();
    let b = match b.as_mut() {
        Some(b) if b.adaptive => b,
        _ => return,
    };

    // 在同一把锁内完成"是否需要检查"判断
    let should_check = match b.last_check {
        Some(last) => now.duration_since(last) > Duration::from_secs(ADAPTIVE_CHECK_INTERVAL_SECS),
        None => true,
    };
    if !should_check {
        return;
    }
    b.last_check = Some(now);

    let old = b.current_concurrent;

    // 成功率低时降低并行度
    if b.recent_success_rate < 0.5 && b.recent_samples >= 10 {
        let new = (b.current_concurrent / 2).max(MIN_CONCURRENT);
        if new != b.current_concurrent {
            b.current_concurrent = new;
            warn!(
                "ParallelismBudget: 成功率 {:.0}% < 50%，并行度 {} → {}",
                b.recent_success_rate * 100.0,
                old,
                new
            );
        }
    }
    // 成功率高且样本充足时尝试恢复
    else if b.recent_success_rate > 0.9 && b.recent_samples >= 20 && b.current_concurrent < b.max_concurrent {
        let new = (b.current_concurrent + 1).min(b.max_concurrent);
        if new != b.current_concurrent {
            b.current_concurrent = new;
            debug!(
                "ParallelismBudget: 成功率 {:.0}% > 90%，并行度 {} → {}",
                b.recent_success_rate * 100.0,
                old,
                new
            );
        }
    }
}

/// 获取快照
pub fn snapshot() -> ParallelismBudgetSnapshot {
    ensure_init();
    let b = lock_budget();
    let b = b.as_ref().unwrap();

    ParallelismBudgetSnapshot {
        max_concurrent: b.max_concurrent,
        current_concurrent: b.current_concurrent,
        adaptive: b.adaptive,
        recent_success_rate: b.recent_success_rate,
        recent_samples: b.recent_samples,
    }
}

/// 重置为默认值（测试用）
#[cfg(test)]
pub fn reset() {
    let mut b = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
    *b = None;
}

/// 强制恢复到最大并行度（手动恢复）
pub fn force_restore_max() {
    ensure_init();
    let mut b = lock_budget();
    let b = b.as_mut().unwrap();
    b.current_concurrent = b.max_concurrent;
    b.recent_success_rate = 1.0;
    b.recent_samples = 0;
    info!("ParallelismBudget: 强制恢复到最大并行度 {}", b.max_concurrent);
}

/// 根据当前并行度，将工具调用列表分批
///
/// 返回分批后的 Vec，每批大小不超过 current_concurrent
pub fn batch_tool_calls<T: Clone>(calls: &[T]) -> Vec<Vec<T>> {
    let concurrent = current_concurrent();
    if concurrent == 0 || calls.is_empty() {
        return if calls.is_empty() { vec![] } else { vec![calls.to_vec()] };
    }

    calls
        .chunks(concurrent)
        .map(|chunk| chunk.to_vec())
        .collect()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 全局串行化锁：所有测试都操作同一个进程级 BUDGET，
    /// 并行运行会互相干扰。强制串行执行。
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn test_default_config() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let snap = snapshot();
        assert_eq!(snap.max_concurrent, DEFAULT_MAX_CONCURRENT);
        assert_eq!(snap.current_concurrent, DEFAULT_MAX_CONCURRENT);
        assert!(snap.adaptive);
        assert_eq!(snap.recent_success_rate, 1.0);
    }

    #[test]
    fn test_configure_updates_max() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(4, true);
        let snap = snapshot();
        assert_eq!(snap.max_concurrent, 4);
    }

    #[test]
    fn test_configure_min_enforced() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(0, true); // 低于最小值
        let snap = snapshot();
        assert_eq!(snap.max_concurrent, MIN_CONCURRENT);
    }

    #[test]
    fn test_record_success() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        record_tool_result(true);
        record_tool_result(true);
        let snap = snapshot();
        assert!(snap.recent_success_rate > 0.99);
        assert_eq!(snap.recent_samples, 2);
    }

    #[test]
    fn test_record_failure_lowers_rate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        // 先记录一些成功
        for _ in 0..20 {
            record_tool_result(true);
        }
        let initial_rate = snapshot().recent_success_rate;

        // 记录失败
        for _ in 0..10 {
            record_tool_result(false);
        }
        let after_rate = snapshot().recent_success_rate;

        assert!(after_rate < initial_rate, "失败后成功率应下降");
    }

    #[test]
    fn test_current_concurrent_returns_value() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(6, false);
        assert_eq!(current_concurrent(), 6);
    }

    #[test]
    fn test_batch_tool_calls_basic() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(3, false);
        let calls = vec![1, 2, 3, 4, 5, 6, 7];
        let batches = batch_tool_calls(&calls);
        assert_eq!(batches.len(), 3, "7 个调用按 3 分批应为 3 批");
        assert_eq!(batches[0].len(), 3);
        assert_eq!(batches[1].len(), 3);
        assert_eq!(batches[2].len(), 1);
    }

    #[test]
    fn test_batch_tool_calls_empty() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let calls: Vec<i32> = vec![];
        let batches = batch_tool_calls(&calls);
        assert!(batches.is_empty());
    }

    #[test]
    fn test_batch_tool_calls_within_limit() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(10, false);
        let calls = vec![1, 2, 3];
        let batches = batch_tool_calls(&calls);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].len(), 3);
    }

    #[test]
    fn test_force_restore_max() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(5, false);

        // 通过记录大量失败降低成功率（但并行度不会立即降，因为 maybe_adapt 有时间间隔）
        for _ in 0..50 {
            record_tool_result(false);
        }

        force_restore_max();
        let snap = snapshot();
        assert_eq!(snap.current_concurrent, 5);
        assert_eq!(snap.recent_success_rate, 1.0);
        assert_eq!(snap.recent_samples, 0);
    }

    #[test]
    fn test_samples_reset_after_threshold() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        for _ in 0..150 {
            record_tool_result(true);
        }
        let snap = snapshot();
        // 记录 150 次：第 101 次时 >100 重置为 50，之后继续记录到 99
        // 101 次时重置为 50，再记录 49 次到 99
        assert_eq!(snap.recent_samples, 99, "150 次记录后样本数应为 99");
    }
}
