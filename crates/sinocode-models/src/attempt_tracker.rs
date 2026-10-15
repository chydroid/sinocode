// =============================================================================
// SinoCode Models - Provider Attempt Tracker
// =============================================================================
// 借鉴 jcode `attempt_tracker.rs`：跨重试追踪 provider 调用尝试历史，
// 记录每次尝试的时间、错误分类、延迟等，用于：
// 1. 决策是否继续重试（如已尝试 N 次仍失败则放弃）
// 2. 故障转移分析（同一 provider 持续失败应切换到备用）
// 3. 遥测统计（provider 可用性、P99 延迟等）
//
// 与 sinocode 现有 network_retry 的区别：
// - network_retry：单次请求的退避重试逻辑
// - attempt_tracker：跨请求的尝试历史记录，提供更宏观的视角
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tracing::debug;

/// 单次尝试记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptRecord {
    /// 尝试序号（从 1 开始）
    pub attempt_number: u32,
    /// 提供商名称
    pub provider: String,
    /// 模型名称
    pub model: String,
    /// 是否成功
    pub success: bool,
    /// 错误分类（失败时）
    pub error_category: Option<String>,
    /// 错误消息（失败时，截断到 500 字符）
    pub error_message: Option<String>,
    /// 耗时
    pub duration_ms: u64,
    /// 时间戳（RFC3339）
    pub timestamp: String,
}

/// 单个会话的尝试历史
///
/// R10-DEEP-018: records 字段加入无界增长保护。
/// 长会话中 provider 调用可能产生数千条尝试记录，导致内存膨胀和
/// `p99_latency_ms` / `recent_failure_rate` 性能退化。现引入 MAX_RECORDS 上限：
/// 超限时一次性 drain 旧记录至 TRIM_TARGET，保留近 TRIM_TARGET 条。
/// consecutive_failures / consecutive_successes / total_duration_ms 是累计
/// 统计，与 records 长度解耦，drain 旧 records 不影响统计正确性。
/// attempt_number 在 drain 后会"跳跃"（如从 2001 跳到 8001），但这只是
/// 序号展示问题，不影响 attempt_tracker 的核心决策（基于 consecutive_*
/// 和 recent_failure_rate）。
#[derive(Debug, Clone, Default)]
pub struct AttemptHistory {
    /// 所有尝试记录（按时间顺序，受 MAX_RECORDS 上限保护）
    pub records: Vec<AttemptRecord>,
    /// 连续失败次数
    pub consecutive_failures: u32,
    /// 连续成功次数
    pub consecutive_successes: u32,
    /// 总耗时
    pub total_duration_ms: u64,
    /// 累计尝试次数（含已淘汰的记录，用于 attempt_number 编号）
    ///
    /// R10-DEEP-018: drain 旧 records 后 records.len() 不再反映真实尝试总数，
    /// 引入 total_attempt_count 保持 attempt_number 单调递增。
    pub total_attempt_count: u64,
}

/// records 字段硬上限。超过此值会触发批量淘汰。
const MAX_RECORDS: usize = 5_000;
/// 淘汰后保留的记录数（MAX_RECORDS 的 80%）。
const RECORDS_TRIM_TARGET: usize = 4_000;

impl AttemptHistory {
    /// 添加一次尝试记录
    pub fn record(&mut self, mut record: AttemptRecord) {
        self.total_attempt_count = self.total_attempt_count.saturating_add(1);
        // R15-DEEP-036: 使用 saturating cast 避免 usize -> u32 截断。
        // total_attempt_count 通过 saturating_add 可达到 usize::MAX，
        // 直接 `as u32` 会静默截断导致 attempt_number 回绕到小值，
        // 破坏单调递增不变式（影响 retry 决策和日志排序）。
        record.attempt_number = u32::try_from(self.total_attempt_count).unwrap_or(u32::MAX);

        if record.success {
            self.consecutive_successes += 1;
            self.consecutive_failures = 0;
        } else {
            self.consecutive_failures += 1;
            self.consecutive_successes = 0;
        }

        self.total_duration_ms = self.total_duration_ms.saturating_add(record.duration_ms);
        self.records.push(record);

        // R10-DEEP-018: 无界集合保护 - 超过 MAX_RECORDS 时批量淘汰最旧记录。
        if self.records.len() > MAX_RECORDS {
            let drain_count = self.records.len() - RECORDS_TRIM_TARGET;
            self.records.drain(0..drain_count);
            debug!(
                "AttemptHistory records 达到上限，淘汰 {} 条旧记录，保留 {} 条",
                drain_count,
                self.records.len()
            );
        }
    }

    /// 总尝试次数
    ///
    /// R10-DEEP-018: 返回累计总数（含已 drain 的记录），而非 records.len()。
    /// 这样即使 records 被淘汰，total_attempts 仍反映会话的真实尝试规模。
    pub fn total_attempts(&self) -> usize {
        self.total_attempt_count as usize
    }

    /// 成功次数
    ///
    /// 注意：drain 旧记录后此值仅反映保留窗口内的成功数，不是会话全量。
    /// 如需全量成功率，应使用 `success_rate` 的累计版本（基于 total_*)。
    pub fn success_count(&self) -> usize {
        self.records.iter().filter(|r| r.success).count()
    }

    /// 失败次数
    ///
    /// 注意：drain 旧记录后此值仅反映保留窗口内的失败数。
    pub fn failure_count(&self) -> usize {
        self.records.iter().filter(|r| !r.success).count()
    }

    /// 成功率（0.0 - 1.0）
    ///
    /// R10-DEEP-018: 基于保留窗口内的 records 计算。
    /// 若需基于累计总数的近似成功率，可使用：
    ///   1.0 - (consecutive_failures as f64 / total_attempt_count as f64)
    /// 但这会忽略历史成功，仅适合近期失败率判断。
    pub fn success_rate(&self) -> f64 {
        if self.records.is_empty() {
            return 1.0;
        }
        self.success_count() as f64 / self.records.len() as f64
    }

    /// 平均延迟（毫秒）
    ///
    /// R10-DEEP-018: 基于累计总耗时和累计总次数计算，
    /// 不受 records drain 影响。
    pub fn average_latency_ms(&self) -> f64 {
        if self.total_attempt_count == 0 {
            return 0.0;
        }
        self.total_duration_ms as f64 / self.total_attempt_count as f64
    }

    /// P99 延迟（毫秒）
    ///
    /// R10-DEEP-019: 修复 P99 计算简陋问题。
    /// 原实现 `((len - 1) * 0.99).round()` 在小样本下退化为最大值，
    /// 且 round() 不符合统计学标准的 nearest-rank 或线性插值法。
    ///
    /// 新实现采用线性插值法（业界标准，参考 numpy.percentile 默认方法）：
    ///   1. 排序延迟样本
    ///   2. 计算连续秩 rank = (n - 1) * 0.99
    ///   3. 取 floor(rank) 和 ceil(rank) 两个相邻样本
    ///   4. 按小数部分线性插值
    ///
    /// 小样本（如 n=10）时仍接近最大值，但避免了 round() 的边界跳变；
    /// 大样本时给出更平滑、更接近真实 P99 的估计。
    pub fn p99_latency_ms(&self) -> u64 {
        if self.records.is_empty() {
            return 0;
        }
        let mut latencies: Vec<u64> = self.records.iter().map(|r| r.duration_ms).collect();
        latencies.sort_unstable();
        let n = latencies.len();
        if n == 1 {
            return latencies[0];
        }
        // 线性插值法：rank ∈ [0, n-1]
        let rank = (n as f64 - 1.0) * 0.99;
        let lower = rank.floor() as usize;
        let upper = rank.ceil() as usize;
        // 边界保护：upper 不会超过 n-1（rank 上界为 n-1）
        let lower_idx = lower.min(n - 1);
        let upper_idx = upper.min(n - 1);
        if lower_idx == upper_idx {
            return latencies[lower_idx];
        }
        let frac = rank - lower as f64;
        let lower_val = latencies[lower_idx] as f64;
        let upper_val = latencies[upper_idx] as f64;
        (lower_val + (upper_val - lower_val) * frac).round() as u64
    }

    /// 最近 N 次尝试的失败率
    pub fn recent_failure_rate(&self, last_n: usize) -> f64 {
        let start = self.records.len().saturating_sub(last_n);
        let recent = &self.records[start..];
        if recent.is_empty() {
            return 0.0;
        }
        let failures = recent.iter().filter(|r| !r.success).count();
        failures as f64 / recent.len() as f64
    }

    /// 是否应触发故障转移
    ///
    /// 条件：最近 5 次中至少 4 次失败（80% 失败率）
    pub fn should_failover(&self) -> bool {
        self.recent_failure_rate(5) >= 0.8
    }

    /// 是否应放弃重试
    ///
    /// 条件：连续失败 >= max_consecutive_failures
    pub fn should_give_up(&self, max_consecutive_failures: u32) -> bool {
        self.consecutive_failures >= max_consecutive_failures
    }

    /// 清空历史
    pub fn clear(&mut self) {
        self.records.clear();
        self.consecutive_failures = 0;
        self.consecutive_successes = 0;
        self.total_duration_ms = 0;
        self.total_attempt_count = 0;
    }
}

/// 进程级全局注册表：session_id -> AttemptHistory
static REGISTRY: OnceLock<Mutex<HashMap<String, AttemptHistory>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, AttemptHistory>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// BUG-046 修复：Mutex 中毒恢复，避免级联 panic
fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<String, AttemptHistory>> {
    registry().lock().unwrap_or_else(|e| e.into_inner())
}

/// 记录一次尝试
pub fn record_attempt(session_id: &str, record: AttemptRecord) {
    let mut reg = lock_registry();
    let history = reg.entry(session_id.to_string()).or_default();
    history.record(record);
}

/// 记录一次成功的尝试（便捷函数）
pub fn record_success(session_id: &str, provider: &str, model: &str, duration: Duration) {
    record_attempt(
        session_id,
        AttemptRecord {
            attempt_number: 0, // 由 record() 自动填充
            provider: provider.to_string(),
            model: model.to_string(),
            success: true,
            error_category: None,
            error_message: None,
            duration_ms: duration.as_millis() as u64,
            timestamp: chrono::Utc::now().to_rfc3339(),
        },
    );
}

/// 记录一次失败的尝试（便捷函数）
pub fn record_failure(
    session_id: &str,
    provider: &str,
    model: &str,
    duration: Duration,
    error_category: &str,
    error_message: &str,
) {
    // 截断错误消息到 500 字符
    // R12-DEEP-007: 修复 UTF-8 字符边界 panic。原 `&error_message[..500]`
    // 在 error_message 包含多字节字符且字节 500 落在字符中间时会 panic。
    let truncated = if error_message.len() > 500 {
        let mut end = 500;
        while !error_message.is_char_boundary(end) {
            end -= 1;
        }
        &error_message[..end]
    } else {
        error_message
    };

    record_attempt(
        session_id,
        AttemptRecord {
            attempt_number: 0,
            provider: provider.to_string(),
            model: model.to_string(),
            success: false,
            error_category: Some(error_category.to_string()),
            error_message: Some(truncated.to_string()),
            duration_ms: duration.as_millis() as u64,
            timestamp: chrono::Utc::now().to_rfc3339(),
        },
    );

    debug!(
        "AttemptTracker 记录失败: session={}, provider={}, category={}",
        session_id, provider, error_category
    );
}

/// 获取会话的尝试历史
pub fn get_history(session_id: &str) -> Option<AttemptHistory> {
    let reg = lock_registry();
    reg.get(session_id).cloned()
}

/// 获取当前连续失败次数
pub fn consecutive_failures(session_id: &str) -> u32 {
    let reg = lock_registry();
    reg.get(session_id)
        .map(|h| h.consecutive_failures)
        .unwrap_or(0)
}

/// 是否应触发故障转移
pub fn should_failover(session_id: &str) -> bool {
    let reg = lock_registry();
    reg.get(session_id)
        .map(|h| h.should_failover())
        .unwrap_or(false)
}

/// 是否应放弃重试
pub fn should_give_up(session_id: &str, max_consecutive_failures: u32) -> bool {
    let reg = lock_registry();
    reg.get(session_id)
        .map(|h| h.should_give_up(max_consecutive_failures))
        .unwrap_or(false)
}

/// 清空会话历史
pub fn clear_history(session_id: &str) {
    let mut reg = lock_registry();
    if let Some(h) = reg.get_mut(session_id) {
        h.clear();
    }
}

/// 移除会话条目
pub fn remove_session(session_id: &str) {
    let mut reg = lock_registry();
    reg.remove(session_id);
}

/// 生成摘要报告
pub fn summary_report(session_id: &str) -> Option<String> {
    let reg = lock_registry();
    let h = reg.get(session_id)?;

    Some(format!(
        "Provider 尝试摘要: 总计 {} 次 (成功 {} / 失败 {}), 成功率 {:.1}%, 平均延迟 {:.0}ms, P99 {}ms, 连续失败 {} 次{}",
        h.total_attempts(),
        h.success_count(),
        h.failure_count(),
        h.success_rate() * 100.0,
        h.average_latency_ms(),
        h.p99_latency_ms(),
        h.consecutive_failures,
        if h.should_failover() { " [建议故障转移]" } else { "" }
    ))
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_record(success: bool, duration_ms: u64, provider: &str) -> AttemptRecord {
        AttemptRecord {
            attempt_number: 0,
            provider: provider.to_string(),
            model: "test-model".to_string(),
            success,
            error_category: if success {
                None
            } else {
                Some("transient".to_string())
            },
            error_message: if success {
                None
            } else {
                Some("connection reset".to_string())
            },
            duration_ms,
            timestamp: chrono::Utc::now().to_rfc3339(),
        }
    }

    #[test]
    fn test_attempt_record_serialization() {
        let record = make_record(false, 100, "openai");
        let json = serde_json::to_string(&record).unwrap();
        let back: AttemptRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back.provider, "openai");
        assert!(!back.success);
    }

    #[test]
    fn test_history_record_increments_attempt_number() {
        let mut h = AttemptHistory::default();
        h.record(make_record(true, 100, "openai"));
        h.record(make_record(false, 200, "openai"));

        assert_eq!(h.records[0].attempt_number, 1);
        assert_eq!(h.records[1].attempt_number, 2);
    }

    #[test]
    fn test_history_counts() {
        let mut h = AttemptHistory::default();
        h.record(make_record(true, 100, "openai"));
        h.record(make_record(true, 100, "openai"));
        h.record(make_record(false, 200, "openai"));

        assert_eq!(h.total_attempts(), 3);
        assert_eq!(h.success_count(), 2);
        assert_eq!(h.failure_count(), 1);
    }

    #[test]
    fn test_success_rate() {
        let mut h = AttemptHistory::default();
        assert_eq!(h.success_rate(), 1.0); // 空历史视为 100%

        h.record(make_record(true, 100, "openai"));
        h.record(make_record(false, 200, "openai"));
        assert!((h.success_rate() - 0.5).abs() < 0.001);
    }

    #[test]
    fn test_consecutive_tracking() {
        let mut h = AttemptHistory::default();

        h.record(make_record(false, 100, "openai"));
        h.record(make_record(false, 100, "openai"));
        assert_eq!(h.consecutive_failures, 2);
        assert_eq!(h.consecutive_successes, 0);

        h.record(make_record(true, 100, "openai"));
        assert_eq!(h.consecutive_failures, 0);
        assert_eq!(h.consecutive_successes, 1);

        h.record(make_record(true, 100, "openai"));
        assert_eq!(h.consecutive_successes, 2);
    }

    #[test]
    fn test_average_latency() {
        let mut h = AttemptHistory::default();
        h.record(make_record(true, 100, "openai"));
        h.record(make_record(true, 200, "openai"));
        h.record(make_record(true, 300, "openai"));
        assert!((h.average_latency_ms() - 200.0).abs() < 0.001);
    }

    #[test]
    fn test_p99_latency() {
        let mut h = AttemptHistory::default();
        for i in 1..=100 {
            h.record(make_record(true, i * 10, "openai"));
        }
        // P99 应接近最大值
        assert!(h.p99_latency_ms() >= 990);
    }

    #[test]
    fn test_recent_failure_rate() {
        let mut h = AttemptHistory::default();
        // 前 5 次成功
        for _ in 0..5 {
            h.record(make_record(true, 100, "openai"));
        }
        // 后 5 次失败
        for _ in 0..5 {
            h.record(make_record(false, 100, "openai"));
        }
        // 最近 5 次：全部失败
        assert!((h.recent_failure_rate(5) - 1.0).abs() < 0.001);
        // 最近 10 次：50% 失败
        assert!((h.recent_failure_rate(10) - 0.5).abs() < 0.001);
    }

    #[test]
    fn test_should_failover() {
        let mut h = AttemptHistory::default();
        // 3 次失败 2 次成功（最近 5 次中 3 次失败 = 60% 失败率，不触发）
        h.record(make_record(true, 100, "openai"));
        h.record(make_record(false, 100, "openai"));
        h.record(make_record(true, 100, "openai"));
        h.record(make_record(false, 100, "openai"));
        h.record(make_record(false, 100, "openai"));
        // 3/5 = 60%，不触发故障转移（阈值 80%）
        assert!(!h.should_failover());

        // 再加一次失败（最近 5 次中 4 次失败 = 80%）
        h.record(make_record(false, 100, "openai"));
        assert!(h.should_failover());
    }

    #[test]
    fn test_should_give_up() {
        let mut h = AttemptHistory::default();
        for _ in 0..5 {
            h.record(make_record(false, 100, "openai"));
        }
        assert!(h.should_give_up(5));
        assert!(!h.should_give_up(6));
    }

    #[test]
    fn test_clear() {
        let mut h = AttemptHistory::default();
        h.record(make_record(true, 100, "openai"));
        h.record(make_record(false, 100, "openai"));
        h.clear();
        assert_eq!(h.total_attempts(), 0);
        assert_eq!(h.consecutive_failures, 0);
    }

    #[test]
    fn test_global_record_and_get() {
        remove_session("test_global_record");
        record_success(
            "test_global_record",
            "openai",
            "gpt-5",
            Duration::from_millis(150),
        );
        record_failure(
            "test_global_record",
            "openai",
            "gpt-5",
            Duration::from_millis(300),
            "transient",
            "timeout",
        );

        let h = get_history("test_global_record").unwrap();
        assert_eq!(h.total_attempts(), 2);
        assert_eq!(h.success_count(), 1);
        assert_eq!(h.failure_count(), 1);

        remove_session("test_global_record");
    }

    #[test]
    fn test_global_consecutive_failures() {
        remove_session("test_cf");
        for _ in 0..3 {
            record_failure(
                "test_cf",
                "openai",
                "gpt-5",
                Duration::from_millis(100),
                "transient",
                "err",
            );
        }
        assert_eq!(consecutive_failures("test_cf"), 3);
        assert!(should_give_up("test_cf", 3));
        remove_session("test_cf");
    }

    #[test]
    fn test_global_should_failover() {
        remove_session("test_sf");
        // 5 次全失败
        for _ in 0..5 {
            record_failure(
                "test_sf",
                "openai",
                "gpt-5",
                Duration::from_millis(100),
                "transient",
                "err",
            );
        }
        assert!(should_failover("test_sf"));
        remove_session("test_sf");
    }

    #[test]
    fn test_summary_report() {
        remove_session("test_report");
        record_success("test_report", "openai", "gpt-5", Duration::from_millis(100));
        record_failure(
            "test_report",
            "openai",
            "gpt-5",
            Duration::from_millis(200),
            "transient",
            "err",
        );

        let report = summary_report("test_report").unwrap();
        assert!(report.contains("总计 2 次"));
        assert!(report.contains("成功 1"));
        assert!(report.contains("失败 1"));
        remove_session("test_report");
    }

    #[test]
    fn test_error_message_truncation() {
        remove_session("test_trunc");
        let long_msg = "x".repeat(1000);
        record_failure(
            "test_trunc",
            "openai",
            "gpt-5",
            Duration::from_millis(100),
            "transient",
            &long_msg,
        );
        let h = get_history("test_trunc").unwrap();
        let msg = h.records[0].error_message.as_ref().unwrap();
        assert_eq!(msg.len(), 500, "错误消息应被截断到 500 字符");
        remove_session("test_trunc");
    }

    /// R10-DEEP-018: 验证 records Vec 无界增长保护
    #[test]
    fn test_records_bounded_after_exceeding_max() {
        let mut h = AttemptHistory::default();
        // 写入 MAX_RECORDS + 500 条记录
        for _ in 0..(MAX_RECORDS + 500) {
            h.record(make_record(true, 100, "openai"));
        }
        // 长度应被压回 RECORDS_TRIM_TARGET 附近
        assert!(
            h.records.len() <= MAX_RECORDS,
            "records 长度 {} 应不超过 MAX_RECORDS ({})",
            h.records.len(),
            MAX_RECORDS
        );
        assert!(
            h.records.len() >= RECORDS_TRIM_TARGET,
            "records 长度 {} 应至少为 RECORDS_TRIM_TARGET ({})",
            h.records.len(),
            RECORDS_TRIM_TARGET
        );
        // total_attempt_count 应反映真实总数（不受 drain 影响）
        assert_eq!(h.total_attempt_count, (MAX_RECORDS + 500) as u64);
        // total_attempts() 应基于 total_attempt_count，而非 records.len()
        assert_eq!(h.total_attempts(), MAX_RECORDS + 500);
        // attempt_number 应保持单调递增（即使 records 被 drain）
        // drain 在 len > MAX_RECORDS 时触发，第一次触发时 len = MAX_RECORDS + 1 = 5001，
        // drain_count = 5001 - RECORDS_TRIM_TARGET = 1001，
        // 移除 attempt_number 1..=1001 的记录，保留 attempt_number 1002 起的记录。
        // 之后插入 attempt_number 5002..5500（共 499 条），不再触发 drain。
        // 因此 records[0].attempt_number 应为 1002。
        let drain_count = (MAX_RECORDS + 1) - RECORDS_TRIM_TARGET;
        assert_eq!(
            h.records[0].attempt_number,
            (drain_count + 1) as u32,
            "drain 后第一条记录的 attempt_number 应保持单调递增"
        );
    }

    /// R10-DEEP-018: 验证 drain 后累计统计正确
    #[test]
    fn test_cumulative_stats_preserved_after_drain() {
        let mut h = AttemptHistory::default();
        // 全部成功，每条 100ms
        for _ in 0..(MAX_RECORDS + 100) {
            h.record(make_record(true, 100, "openai"));
        }
        // average_latency_ms 基于累计 total_duration_ms / total_attempt_count
        assert_eq!(h.average_latency_ms(), 100.0);
        // total_duration_ms 应累计全部
        assert_eq!(h.total_duration_ms, ((MAX_RECORDS + 100) as u64) * 100);
    }

    /// R10-DEEP-019: 验证 P99 线性插值法在小样本下不退化为最大值
    #[test]
    fn test_p99_linear_interpolation_small_sample() {
        let mut h = AttemptHistory::default();
        // 10 个样本：10, 20, 30, ..., 100
        for i in 1..=10 {
            h.record(make_record(true, i * 10, "openai"));
        }
        let p99 = h.p99_latency_ms();
        // n=10, rank = 9 * 0.99 = 8.91, lower=8 (val=90), upper=9 (val=100), frac=0.91
        // P99 = 90 + (100 - 90) * 0.91 = 99.1 → round → 99
        assert_eq!(
            p99, 99,
            "P99 应使用线性插值法，10 样本下应为 99，实际: {}",
            p99
        );
        // 不应等于最大值 100
        assert_ne!(p99, 100, "P99 不应在小样本下退化为最大值");
    }

    /// R10-DEEP-019: 验证 P99 单样本边界
    #[test]
    fn test_p99_single_sample() {
        let mut h = AttemptHistory::default();
        h.record(make_record(true, 42, "openai"));
        assert_eq!(h.p99_latency_ms(), 42);
    }

    /// R10-DEEP-019: 验证 P99 大样本接近最大值
    #[test]
    fn test_p99_large_sample_near_max() {
        let mut h = AttemptHistory::default();
        for i in 1..=1000 {
            h.record(make_record(true, i, "openai"));
        }
        let p99 = h.p99_latency_ms();
        // n=1000, rank = 999 * 0.99 = 989.01, lower=989 (val=990), upper=990 (val=991)
        // P99 = 990 + (991 - 990) * 0.01 = 990.01 → round → 990
        assert!(
            (990..=991).contains(&p99),
            "P99 大样本应接近最大值 1000，实际: {}",
            p99
        );
    }
}
