// =============================================================================
// SinoCode Core - 工具并行预算 (Tool Parallelism Budget)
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
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// 默认最大并行度
const DEFAULT_MAX_CONCURRENT: usize = 8;
/// 最小并行度（即使系统负载高也保留）
const MIN_CONCURRENT: usize = 2;
/// 自适应检查间隔
const ADAPTIVE_CHECK_INTERVAL_SECS: u64 = 30;
/// R9-IMPROVE-025 (PARALLELISM-BUDGET-001): 滑动窗口大小
/// 此前用"简单移动平均 + 粗暴重置"策略：样本数 > 100 时重置为 50 和成功率 1.0，
/// 导致重置后短时间内成功率虚高，自适应算法可能立即提升并行度，与实际错误率脱节。
/// 改用固定大小的滑动窗口，始终基于最近 WINDOW_SIZE 个样本计算成功率，语义清晰。
const WINDOW_SIZE: usize = 100;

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
    /// R9-IMPROVE-025: 滑动窗口，存储最近 WINDOW_SIZE 个样本（true=成功，false=失败）
    /// 替代原有的 `recent_success_rate` + `recent_samples` 移动平均方案
    recent_window: VecDeque<bool>,
    /// R9-IMPROVE-026 (PARALLELISM-BUDGET-001): Semaphore 许可计数
    /// 用于 try_acquire_permit / release_permit API，实现真正的 Semaphore 风格并发控制
    /// available_permits 初始 = current_concurrent，acquire 时 -1，release 时 +1
    available_permits: usize,
}

impl BudgetConfig {
    /// 基于滑动窗口计算成功率
    fn success_rate(&self) -> f64 {
        if self.recent_window.is_empty() {
            return 1.0;
        }
        let successes = self.recent_window.iter().filter(|&&s| s).count();
        successes as f64 / self.recent_window.len() as f64
    }

    /// 当前窗口样本数
    fn sample_count(&self) -> usize {
        self.recent_window.len()
    }
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            current_concurrent: DEFAULT_MAX_CONCURRENT,
            adaptive: true,
            last_check: None,
            recent_window: VecDeque::with_capacity(WINDOW_SIZE),
            available_permits: DEFAULT_MAX_CONCURRENT,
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
    // R9-IMPROVE-026: 许可数也跟随上限调整（保持 available_permits <= current_concurrent）
    b.available_permits = b.available_permits.min(b.current_concurrent);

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
///
/// R9-IMPROVE-025 (PARALLELISM-BUDGET-001): 改用滑动窗口替代移动平均 + 粗暴重置。
/// - 滑动窗口始终保持最近 WINDOW_SIZE 个样本，成功率基于实际样本计算
/// - 不再需要"重置"逻辑，语义清晰
/// - 旧实现的"重置为 1.0"会导致成功率虚高，可能立即提升并行度，与实际错误率脱节
pub fn record_tool_result(success: bool) {
    ensure_init();
    let mut b = lock_budget();
    let b = b.as_mut().unwrap();

    // 推入新样本，超出窗口大小时弹出最旧的
    b.recent_window.push_back(success);
    if b.recent_window.len() > WINDOW_SIZE {
        b.recent_window.pop_front();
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
    let success_rate = b.success_rate();
    let samples = b.sample_count();

    // 成功率低时降低并行度
    if success_rate < 0.5 && samples >= 10 {
        let new = (b.current_concurrent / 2).max(MIN_CONCURRENT);
        if new != b.current_concurrent {
            b.current_concurrent = new;
            // 并行度下降时同步缩减可用许可（避免已有许可超过新上限）
            b.available_permits = b.available_permits.min(b.current_concurrent);
            warn!(
                "ParallelismBudget: 成功率 {:.0}% < 50%，并行度 {} → {}",
                success_rate * 100.0,
                old,
                new
            );
        }
    }
    // 成功率高且样本充足时尝试恢复
    else if success_rate > 0.9 && samples >= 20 && b.current_concurrent < b.max_concurrent {
        let new = (b.current_concurrent + 1).min(b.max_concurrent);
        if new != b.current_concurrent {
            b.current_concurrent = new;
            // 并行度提升时增加一个可用许可
            b.available_permits = b
                .available_permits
                .saturating_add(1)
                .min(b.current_concurrent);
            debug!(
                "ParallelismBudget: 成功率 {:.0}% > 90%，并行度 {} → {}",
                success_rate * 100.0,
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
        recent_success_rate: b.success_rate(),
        recent_samples: b.sample_count(),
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
    b.recent_window.clear();
    b.available_permits = b.max_concurrent;
    info!(
        "ParallelismBudget: 强制恢复到最大并行度 {}",
        b.max_concurrent
    );
}

// R9-IMPROVE-026 (PARALLELISM-BUDGET-001): 真正的 Semaphore 风格 API
//
// 此前模块注释声称"提供 Semaphore 风格的许可获取/释放"，但实际只提供 batch_tool_calls
// 分批函数。batch 模式有"短板效应"：一批必须全部完成才开始下一批，慢工具会阻塞快工具
// 的调度，与"动态并行度限制"的语义不符。
//
// 新增的 try_acquire_permit / release_permit API 提供真正的许可制并发控制：
// - 工具执行前 try_acquire_permit()，获取许可后执行
// - 工具执行后 release_permit()，立即释放许可给等待的工具
// - 这样快工具释放许可后，慢工具可以立即被调度，避免短板效应
//
// 当前 agent.rs 仍使用 batch_tool_calls（兼容性考虑），新 API 供未来重构使用。

/// 尝试获取一个许可（非阻塞）
///
/// 成功返回 true，失败（许可已用完）返回 false。
/// 调用方必须在工具执行完成后调用 `release_permit()` 归还许可。
///
/// # 典型用法
/// ```ignore
/// if parallelism_budget::try_acquire_permit() {
///     let result = execute_tool().await;
///     parallelism_budget::release_permit();
/// } else {
///     // 等待或降级处理
/// }
/// ```
pub fn try_acquire_permit() -> bool {
    ensure_init();
    let mut b = lock_budget();
    let b = match b.as_mut() {
        Some(b) => b,
        None => return false,
    };
    if b.available_permits > 0 {
        b.available_permits -= 1;
        true
    } else {
        false
    }
}

/// 释放一个许可
///
/// 必须与 `try_acquire_permit()` 配对调用。
/// 如果释放数超过当前并行度上限（例如并行度被自适应下调），会自动截断。
pub fn release_permit() {
    ensure_init();
    let mut b = lock_budget();
    let b = match b.as_mut() {
        Some(b) => b,
        None => return,
    };
    // 释放许可，但不超过当前并行度上限
    b.available_permits = (b.available_permits + 1).min(b.current_concurrent);
}

/// 获取当前可用许可数（用于诊断/监控）
pub fn available_permits() -> usize {
    ensure_init();
    let b = lock_budget();
    b.as_ref().map(|b| b.available_permits).unwrap_or(0)
}

/// 根据当前并行度，将工具调用列表分批
///
/// 返回分批后的 Vec，每批大小不超过 current_concurrent
pub fn batch_tool_calls<T: Clone>(calls: &[T]) -> Vec<Vec<T>> {
    let concurrent = current_concurrent();
    if concurrent == 0 || calls.is_empty() {
        return if calls.is_empty() {
            vec![]
        } else {
            vec![calls.to_vec()]
        };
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
        assert_eq!(
            snap.recent_success_rate, 1.0,
            "清空窗口后成功率应回落到 1.0"
        );
        assert_eq!(snap.recent_samples, 0, "清空窗口后样本数应为 0");
    }

    #[test]
    fn test_sliding_window_eviction() {
        // R9-IMPROVE-025: 验证滑动窗口弹出旧样本的行为
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        // 填满窗口（100 个成功）
        for _ in 0..WINDOW_SIZE {
            record_tool_result(true);
        }
        let snap = snapshot();
        assert_eq!(snap.recent_samples, WINDOW_SIZE);
        assert!(
            (snap.recent_success_rate - 1.0).abs() < 1e-9,
            "全成功时成功率应为 1.0"
        );

        // 推入 50 个失败，应弹出 50 个成功
        for _ in 0..50 {
            record_tool_result(false);
        }
        let snap = snapshot();
        assert_eq!(snap.recent_samples, WINDOW_SIZE, "窗口大小应保持不变");
        // 50 成功 + 50 失败 = 0.5 成功率
        assert!(
            (snap.recent_success_rate - 0.5).abs() < 1e-9,
            "50% 成功率期望"
        );
    }

    #[test]
    fn test_window_does_not_grow_unbounded() {
        // R9-IMPROVE-025: 验证窗口不会无限增长（替代旧的 test_samples_reset_after_threshold）
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        for _ in 0..150 {
            record_tool_result(true);
        }
        let snap = snapshot();
        // 滑动窗口固定为 WINDOW_SIZE，不会超过
        assert_eq!(snap.recent_samples, WINDOW_SIZE, "窗口应保持固定大小");
        assert!(
            (snap.recent_success_rate - 1.0).abs() < 1e-9,
            "全成功时成功率应为 1.0"
        );
    }

    // R9-IMPROVE-026: Semaphore 风格 API 测试

    #[test]
    fn test_try_acquire_permit_success() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(3, false);
        // 初始应有 3 个许可
        assert!(try_acquire_permit(), "第 1 个许可应成功");
        assert!(try_acquire_permit(), "第 2 个许可应成功");
        assert!(try_acquire_permit(), "第 3 个许可应成功");
        assert!(!try_acquire_permit(), "第 4 个许可应失败（已耗尽）");
        assert_eq!(available_permits(), 0);
    }

    #[test]
    fn test_release_permit_restores_availability() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(2, false);
        // 获取全部许可
        assert!(try_acquire_permit());
        assert!(try_acquire_permit());
        assert_eq!(available_permits(), 0);
        // 释放一个
        release_permit();
        assert_eq!(available_permits(), 1, "释放后应有 1 个可用许可");
        // 可以再次获取
        assert!(try_acquire_permit(), "释放后应能重新获取许可");
    }

    #[test]
    fn test_release_permit_clamped_to_current() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        configure(2, false);
        // 释放但不获取（模拟异常情况：release 多于 acquire）
        release_permit();
        release_permit();
        release_permit();
        // 许可数不应超过 current_concurrent
        assert_eq!(
            available_permits(),
            2,
            "许可数不应超过 current_concurrent 上限"
        );
    }
}
