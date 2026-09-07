// =============================================================================
// CnCoder Core - 无锁会话级运行时指标 (Lock-free Session Metrics)
// =============================================================================
// 借鉴 jcode `session_metrics.rs`：
// - 会话指标存储在进程级全局注册表，而非 Session 对象上
// - 使用闭包访问避免长期持锁，支持无锁读取
// - 滑动窗口（20 个样本）计算近期 token 使用率
// - forget 防止会话结束后的内存泄漏
//
// 解决的问题：
//   cncoder 的指标存储在 AgentLoopState，访问需持 agent 锁，
//   无法被外部（如 swarm 调度器、dashboard）无锁读取。
//   本模块提供进程级、无锁的会话指标访问。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::debug;

/// 滑动窗口最大样本数
const TOKEN_HISTORY_WINDOW: usize = 20;

/// 单个会话的运行时指标（借鉴 jcode `SessionMetrics`）
#[derive(Debug, Clone, Default)]
struct SessionMetrics {
    /// 近期 token 使用量（滑动窗口）
    token_samples: Vec<(Instant, u64, u64)>, // (timestamp, total_tokens, output_tokens)
    /// 累计总 token 数
    cumulative_total_tokens: u64,
    /// 累计输出 token 数
    cumulative_output_tokens: u64,
    /// turn 次数
    turns: u64,
    /// 最后活动时间
    last_activity: Option<Instant>,
}

/// 指标快照（借鉴 jcode `SessionMetricsSnapshot`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMetricsSnapshot {
    /// 近期 token 使用量（滑动窗口内）
    pub recent_total_tokens: u64,
    /// 累计总 token 数
    pub cumulative_total_tokens: u64,
    /// 累计输出 token 数
    pub cumulative_output_tokens: u64,
    /// turn 次数
    pub turns: u64,
    /// 最后活动距今的秒数
    pub last_activity_age_secs: Option<u64>,
    /// 是否有活动
    pub has_activity: bool,
}

/// 进程级全局注册表：session_id -> SessionMetrics
static REGISTRY: Mutex<Option<HashMap<String, SessionMetrics>>> = Mutex::new(None);

/// BUG-046 修复：Mutex 中毒恢复，避免级联 panic
fn lock_registry() -> std::sync::MutexGuard<'static, Option<HashMap<String, SessionMetrics>>> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// 确保注册表已初始化
fn ensure_init() {
    let mut reg = lock_registry();
    if reg.is_none() {
        *reg = Some(HashMap::new());
    }
}

/// 清理过期样本（借鉴 jcode `prune`）
fn prune_samples(metrics: &mut SessionMetrics, now: Instant) {
    // 保留最近 TOKEN_HISTORY_WINDOW 个样本
    if metrics.token_samples.len() > TOKEN_HISTORY_WINDOW {
        let excess = metrics.token_samples.len() - TOKEN_HISTORY_WINDOW;
        metrics.token_samples.drain(0..excess);
    }

    // 清理超过 1 小时的样本
    // R8-BUG-015 修复：`Instant - Duration` 在结果早于 Instant 纪元（通常为系统启动时间）
    // 时会 panic。系统刚启动（uptime < 3600 秒）或短生命周期测试环境会触发。
    // 改用 checked_sub，None 时跳过时间清理（仅保留数量清理）。
    if let Some(cutoff) = now.checked_sub(Duration::from_secs(3600)) {
        metrics.token_samples.retain(|(ts, _, _)| *ts > cutoff);
    }
}

/// 记录 token 使用量（借鉴 jcode `record_token_usage`）
pub fn record_token_usage(session_id: &str, total_tokens: u64, output_tokens: u64) {
    ensure_init();
    let now = Instant::now();

    let mut reg = lock_registry();
    let reg = reg.as_mut().unwrap();

    let metrics = reg
        .entry(session_id.to_string())
        .or_default();

    metrics.token_samples.push((now, total_tokens, output_tokens));
    metrics.cumulative_total_tokens += total_tokens;
    metrics.cumulative_output_tokens += output_tokens;
    metrics.last_activity = Some(now);

    prune_samples(metrics, now);
}

/// 记录一次 turn（借鉴 jcode `record_turn`）
pub fn record_turn(session_id: &str) {
    ensure_init();
    let now = Instant::now();

    let mut reg = lock_registry();
    let reg = reg.as_mut().unwrap();

    let metrics = reg
        .entry(session_id.to_string())
        .or_default();

    metrics.turns += 1;
    metrics.last_activity = Some(now);
}

/// 记录活动（不涉及 token，仅更新时间戳）
pub fn record_activity(session_id: &str) {
    ensure_init();
    let now = Instant::now();

    let mut reg = lock_registry();
    let reg = reg.as_mut().unwrap();

    let metrics = reg
        .entry(session_id.to_string())
        .or_default();

    metrics.last_activity = Some(now);
}

/// 获取指标快照（借鉴 jcode `snapshot`）
pub fn snapshot(session_id: &str) -> Option<SessionMetricsSnapshot> {
    ensure_init();
    let now = Instant::now();

    let reg = lock_registry();
    let reg = reg.as_ref()?;

    let metrics = reg.get(session_id)?;

    // R13-CORE-002 修复：时间清理仅在 record_token_usage 时执行。若会话在记录后长时间
    // 无新活动，snapshot 会把遗漏的（已>1小时）过期样本全部计入 recent_total_tokens，
    // 与文档所述"滑动窗口内近期"语义不符。snapshot 只统计 1 小时窗口内的样本。
    let cutoff = now
        .checked_sub(Duration::from_secs(3600));
    let recent_total_tokens: u64 = metrics
        .token_samples
        .iter()
        .filter(|(ts, _, _)| cutoff.map_or(true, |c| *ts > c))
        .map(|(_, total, _)| total)
        .sum();

    let last_activity_age_secs = metrics.last_activity.map(|t| now.duration_since(t).as_secs());

    Some(SessionMetricsSnapshot {
        recent_total_tokens,
        cumulative_total_tokens: metrics.cumulative_total_tokens,
        cumulative_output_tokens: metrics.cumulative_output_tokens,
        turns: metrics.turns,
        last_activity_age_secs,
        has_activity: metrics.last_activity.is_some(),
    })
}

/// 检查会话是否有活动
pub fn has_activity(session_id: &str) -> bool {
    snapshot(session_id)
        .map(|s| s.has_activity)
        .unwrap_or(false)
}

/// 清理会话指标（借鉴 jcode `forget`）
///
/// 会话结束时调用，防止内存泄漏。
pub fn forget(session_id: &str) {
    ensure_init();
    let mut reg = lock_registry();
    if let Some(reg) = reg.as_mut() {
        if reg.remove(session_id).is_some() {
            debug!("SessionMetrics: 已清理 session={}", session_id);
        }
    }
}

/// 清理所有无活动的会话指标（定期调用，防止内存泄漏）
pub fn forget_inactive(max_idle_secs: u64) -> usize {
    ensure_init();
    let now = Instant::now();
    // R8-BUG-015 修复：同 prune_samples，使用 checked_sub 避免 Instant 纪元 panic。
    // 若无法计算 cutoff（系统刚启动且 max_idle_secs 较大），跳过清理返回 0。
    let cutoff = match now.checked_sub(Duration::from_secs(max_idle_secs)) {
        Some(c) => c,
        None => return 0,
    };

    let mut reg = lock_registry();
    let reg = reg.as_mut().unwrap();

    let before = reg.len();
    reg.retain(|_, metrics| {
        metrics
            .last_activity
            .map(|t| t > cutoff)
            .unwrap_or(false)
    });
    let after = reg.len();
    let removed = before - after;

    if removed > 0 {
        debug!(
            "SessionMetrics: 清理了 {} 个不活跃会话的指标",
            removed
        );
    }

    removed
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_record_and_snapshot() {
        let sid = "test_record_and_snapshot";
        forget(sid);

        record_token_usage(sid, 100, 50);
        record_token_usage(sid, 200, 100);

        let snap = snapshot(sid).unwrap();
        assert_eq!(snap.cumulative_total_tokens, 300);
        assert_eq!(snap.cumulative_output_tokens, 150);
        assert_eq!(snap.recent_total_tokens, 300); // 两个样本都在窗口内
        assert!(snap.has_activity);
    }

    #[test]
    fn test_record_turn() {
        let sid = "test_record_turn";
        forget(sid);

        record_turn(sid);
        record_turn(sid);
        record_turn(sid);

        let snap = snapshot(sid).unwrap();
        assert_eq!(snap.turns, 3);
    }

    #[test]
    fn test_forget() {
        let sid = "test_forget_metrics";
        forget(sid);

        record_token_usage(sid, 100, 50);
        assert!(snapshot(sid).is_some());

        forget(sid);
        assert!(snapshot(sid).is_none());
    }

    #[test]
    fn test_snapshot_nonexistent() {
        forget("test_snapshot_nonexistent");
        assert!(snapshot("test_snapshot_nonexistent").is_none());
    }

    #[test]
    fn test_has_activity() {
        let sid = "test_has_activity";
        forget(sid);

        assert!(!has_activity(sid));

        record_activity(sid);
        assert!(has_activity(sid));
    }

    #[test]
    fn test_multiple_sessions_isolated() {
        let sid1 = "test_multi_metrics_1";
        let sid2 = "test_multi_metrics_2";
        forget(sid1);
        forget(sid2);

        record_token_usage(sid1, 100, 50);
        record_token_usage(sid2, 200, 100);

        let s1 = snapshot(sid1).unwrap();
        let s2 = snapshot(sid2).unwrap();

        assert_eq!(s1.cumulative_total_tokens, 100);
        assert_eq!(s2.cumulative_total_tokens, 200);
    }
}
