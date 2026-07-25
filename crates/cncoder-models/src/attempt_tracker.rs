// =============================================================================
// CnCoder Models - Provider Attempt Tracker
// =============================================================================
// 借鉴 jcode `attempt_tracker.rs`：跨重试追踪 provider 调用尝试历史，
// 记录每次尝试的时间、错误分类、延迟等，用于：
// 1. 决策是否继续重试（如已尝试 N 次仍失败则放弃）
// 2. 故障转移分析（同一 provider 持续失败应切换到备用）
// 3. 遥测统计（provider 可用性、P99 延迟等）
//
// 与 cncoder 现有 network_retry 的区别：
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
#[derive(Debug, Clone, Default)]
pub struct AttemptHistory {
    /// 所有尝试记录（按时间顺序）
    pub records: Vec<AttemptRecord>,
    /// 连续失败次数
    pub consecutive_failures: u32,
    /// 连续成功次数
    pub consecutive_successes: u32,
    /// 总耗时
    pub total_duration_ms: u64,
}

impl AttemptHistory {
    /// 添加一次尝试记录
    pub fn record(&mut self, mut record: AttemptRecord) {
        record.attempt_number = (self.records.len() + 1) as u32;

        if record.success {
            self.consecutive_successes += 1;
            self.consecutive_failures = 0;
        } else {
            self.consecutive_failures += 1;
            self.consecutive_successes = 0;
        }

        self.total_duration_ms += record.duration_ms;
        self.records.push(record);
    }

    /// 总尝试次数
    pub fn total_attempts(&self) -> usize {
        self.records.len()
    }

    /// 成功次数
    pub fn success_count(&self) -> usize {
        self.records.iter().filter(|r| r.success).count()
    }

    /// 失败次数
    pub fn failure_count(&self) -> usize {
        self.records.iter().filter(|r| !r.success).count()
    }

    /// 成功率（0.0 - 1.0）
    pub fn success_rate(&self) -> f64 {
        if self.records.is_empty() {
            return 1.0;
        }
        self.success_count() as f64 / self.records.len() as f64
    }

    /// 平均延迟（毫秒）
    pub fn average_latency_ms(&self) -> f64 {
        if self.records.is_empty() {
            return 0.0;
        }
        self.total_duration_ms as f64 / self.records.len() as f64
    }

    /// P99 延迟（毫秒）
    pub fn p99_latency_ms(&self) -> u64 {
        if self.records.is_empty() {
            return 0;
        }
        let mut latencies: Vec<u64> = self.records.iter().map(|r| r.duration_ms).collect();
        latencies.sort_unstable();
        let idx = ((latencies.len() as f64 - 1.0) * 0.99).round() as usize;
        latencies[idx.min(latencies.len() - 1)]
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
    }
}

/// 进程级全局注册表：session_id -> AttemptHistory
static REGISTRY: OnceLock<Mutex<HashMap<String, AttemptHistory>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, AttemptHistory>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 记录一次尝试
pub fn record_attempt(session_id: &str, record: AttemptRecord) {
    let mut reg = registry().lock().expect("AttemptTracker mutex poisoned");
    let history = reg
        .entry(session_id.to_string())
        .or_insert_with(AttemptHistory::default);
    history.record(record);
}

/// 记录一次成功的尝试（便捷函数）
pub fn record_success(
    session_id: &str,
    provider: &str,
    model: &str,
    duration: Duration,
) {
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
    let truncated = if error_message.len() > 500 {
        &error_message[..500]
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
    let reg = registry().lock().expect("AttemptTracker mutex poisoned");
    reg.get(session_id).cloned()
}

/// 获取当前连续失败次数
pub fn consecutive_failures(session_id: &str) -> u32 {
    let reg = registry().lock().expect("AttemptTracker mutex poisoned");
    reg.get(session_id)
        .map(|h| h.consecutive_failures)
        .unwrap_or(0)
}

/// 是否应触发故障转移
pub fn should_failover(session_id: &str) -> bool {
    let reg = registry().lock().expect("AttemptTracker mutex poisoned");
    reg.get(session_id)
        .map(|h| h.should_failover())
        .unwrap_or(false)
}

/// 是否应放弃重试
pub fn should_give_up(session_id: &str, max_consecutive_failures: u32) -> bool {
    let reg = registry().lock().expect("AttemptTracker mutex poisoned");
    reg.get(session_id)
        .map(|h| h.should_give_up(max_consecutive_failures))
        .unwrap_or(false)
}

/// 清空会话历史
pub fn clear_history(session_id: &str) {
    let mut reg = registry().lock().expect("AttemptTracker mutex poisoned");
    if let Some(h) = reg.get_mut(session_id) {
        h.clear();
    }
}

/// 移除会话条目
pub fn remove_session(session_id: &str) {
    let mut reg = registry().lock().expect("AttemptTracker mutex poisoned");
    reg.remove(session_id);
}

/// 生成摘要报告
pub fn summary_report(session_id: &str) -> Option<String> {
    let reg = registry().lock().expect("AttemptTracker mutex poisoned");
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
        record_success("test_global_record", "openai", "gpt-5", Duration::from_millis(150));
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
            record_failure("test_cf", "openai", "gpt-5", Duration::from_millis(100), "transient", "err");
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
            record_failure("test_sf", "openai", "gpt-5", Duration::from_millis(100), "transient", "err");
        }
        assert!(should_failover("test_sf"));
        remove_session("test_sf");
    }

    #[test]
    fn test_summary_report() {
        remove_session("test_report");
        record_success("test_report", "openai", "gpt-5", Duration::from_millis(100));
        record_failure("test_report", "openai", "gpt-5", Duration::from_millis(200), "transient", "err");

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
}
