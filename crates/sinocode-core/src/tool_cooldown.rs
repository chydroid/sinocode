// =============================================================================
// SinoCode Core - 工具冷却注册表 (Tool Cooldown Registry)
// =============================================================================
// 借鉴 jcode `tool_cooldown`：
// - 按工具名粒度的短期禁用机制（区别于全局断路器）
// - 工具连续失败 N 次后，在冷却窗口内禁用该工具
// - 冷却期过后自动恢复，支持手动强制恢复
// - 进程级全局注册表，跨会话共享
//
// 解决的问题：
//   现有 CircuitBreaker 是 agent 全局粒度，一个工具失败会熔断所有工具。
//   实际场景中，某个工具（如网络请求）失败不应影响其他工具（如文件读写）。
//   本模块提供按工具名粒度的冷却，精准隔离失败工具。
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

/// 默认连续失败阈值（达到此次数后进入冷却）
const DEFAULT_FAILURE_THRESHOLD: u32 = 3;
/// 默认冷却时长（秒）
const DEFAULT_COOLDOWN_SECS: u64 = 60;
/// 默认最大冷却时长（指数退避上限，秒）
const DEFAULT_MAX_COOLDOWN_SECS: u64 = 600;
/// 单工具连续失败记录保留时长（超过则清理）
const FAILURE_HISTORY_TTL_SECS: u64 = 3600;

/// 工具冷却状态
#[derive(Debug, Clone)]
struct ToolCooldownState {
    /// 连续失败次数
    consecutive_failures: u32,
    /// 当前冷却到期时间（None 表示未在冷却中）
    cooldown_until: Option<Instant>,
    /// 历史冷却次数（用于指数退避）
    cooldown_count: u32,
    /// 最后更新时间
    last_updated: Instant,
}

impl Default for ToolCooldownState {
    fn default() -> Self {
        Self {
            consecutive_failures: 0,
            cooldown_until: None,
            cooldown_count: 0,
            last_updated: Instant::now(),
        }
    }
}

/// 工具冷却快照（对外暴露的只读视图）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCooldownSnapshot {
    /// 工具名
    pub tool_name: String,
    /// 连续失败次数
    pub consecutive_failures: u32,
    /// 是否处于冷却中
    pub is_cooling_down: bool,
    /// 冷却剩余秒数（未冷却时为 0）
    pub cooldown_remaining_secs: u64,
    /// 历史冷却次数
    pub cooldown_count: u32,
}

/// 进程级全局注册表：tool_name -> ToolCooldownState
static REGISTRY: Mutex<Option<HashMap<String, ToolCooldownState>>> = Mutex::new(None);

fn ensure_init() {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if reg.is_none() {
        *reg = Some(HashMap::new());
    }
}

/// 记录工具执行失败（借鉴 jcode `record_failure`）
///
/// 连续失败次数达到阈值后，自动进入冷却。
/// 冷却时长按指数退避（60s → 120s → 240s ...，上限 600s）。
///
/// # 参数
/// - `tool_name`: 工具名
/// - `failure_threshold`: 自定义失败阈值（None 用默认值 3）
/// - `cooldown_secs`: 自定义冷却时长（None 用默认值 60s）
pub fn record_failure(
    tool_name: &str,
    failure_threshold: Option<u32>,
    cooldown_secs: Option<u64>,
) -> ToolCooldownSnapshot {
    ensure_init();
    let now = Instant::now();
    let threshold = failure_threshold.unwrap_or(DEFAULT_FAILURE_THRESHOLD);
    let base_cooldown = cooldown_secs.unwrap_or(DEFAULT_COOLDOWN_SECS);

    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();

    let state = reg.entry(tool_name.to_string()).or_default();

    state.consecutive_failures += 1;
    state.last_updated = now;

    // 达到阈值，进入冷却
    if state.consecutive_failures >= threshold {
        state.cooldown_count += 1;
        // 指数退避：base * 2^(cooldown_count-1)，上限 DEFAULT_MAX_COOLDOWN_SECS
        let backoff_factor = 2_u64.pow(state.cooldown_count.saturating_sub(1).min(10));
        let cooldown_dur = std::cmp::min(
            base_cooldown.saturating_mul(backoff_factor),
            DEFAULT_MAX_COOLDOWN_SECS,
        );
        state.cooldown_until = Some(now + Duration::from_secs(cooldown_dur));

        warn!(
            "工具 {} 连续失败 {} 次，进入冷却 {} 秒（第 {} 次冷却）",
            tool_name, state.consecutive_failures, cooldown_dur, state.cooldown_count
        );
    } else {
        debug!(
            "工具 {} 失败 {}/{}，未达冷却阈值",
            tool_name, state.consecutive_failures, threshold
        );
    }

    make_snapshot(tool_name, state, now)
}

/// 记录工具执行成功（借鉴 jcode `record_success`）
///
/// R9-IMPROVE-028 (AGENT-017): 改进成功重置策略，修复 flapping 检测失效。
///
/// 此前实现：一次成功即清零 consecutive_failures、cooldown_count、cooldown_until。
/// 问题：破坏 flapping 检测——fail×3 → success×1 → fail×3 不会触发退避升级，
/// 永远停在 base cooldown，对间歇性故障工具是危险的。
///
/// 改进：只清零 consecutive_failures 和 cooldown_until（解除当前冷却），
/// 保留 cooldown_count（退避历史）。这样：
/// - 冷却中成功：解除冷却，但下次失败仍用更高退避倍数（flapping 检测有效）
/// - 冷却到期自然解除（is_cooling_down 检测）：完全重置包括 cooldown_count
pub fn record_success(tool_name: &str) {
    ensure_init();
    let now = Instant::now();

    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();

    if let Some(state) = reg.get_mut(tool_name) {
        let was_cooling = state.cooldown_until.is_some();
        if state.consecutive_failures > 0 || was_cooling {
            debug!(
                "工具 {} 成功，重置失败计数（此前连续失败 {} 次，退避历史 count={}，was_cooling={}）",
                tool_name, state.consecutive_failures, state.cooldown_count, was_cooling
            );
        }
        state.consecutive_failures = 0;
        state.cooldown_until = None;
        // R9-IMPROVE-028: 区分两种成功场景
        // - 冷却中成功（was_cooling=true，flapping 场景）：保留 cooldown_count，
        //   下次失败用更高退避倍数，防止"失败→成功→失败"循环永远停在 base cooldown
        // - 非冷却中成功（was_cooling=false，稳定运行）：清零 cooldown_count，
        //   工具已恢复正常，下次失败从 base 重新开始退避
        if !was_cooling {
            state.cooldown_count = 0;
        }
        state.last_updated = now;
    }
}

/// 检查工具是否处于冷却中（借鉴 jcode `is_cooling_down`）
///
/// 若冷却已到期，自动清除冷却状态。
pub fn is_cooling_down(tool_name: &str) -> bool {
    ensure_init();
    let now = Instant::now();

    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();

    let state = match reg.get_mut(tool_name) {
        Some(s) => s,
        None => return false,
    };

    if let Some(until) = state.cooldown_until {
        if now >= until {
            // 冷却到期，自动清除并重置失败计数
            // 这样下次需要重新积累 threshold 次失败才会再次进入冷却
            // （避免冷却到期后单次失败立即再次触发冷却）
            state.cooldown_until = None;
            state.consecutive_failures = 0;
            debug!("工具 {} 冷却期已过，自动解除冷却并重置失败计数", tool_name);
            return false;
        }
        return true;
    }

    false
}

/// 获取工具冷却剩余秒数
pub fn cooldown_remaining_secs(tool_name: &str) -> u64 {
    ensure_init();
    let now = Instant::now();

    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_ref().unwrap();

    match reg.get(tool_name) {
        Some(state) => match state.cooldown_until {
            Some(until) => {
                if now >= until {
                    0
                } else {
                    until.duration_since(now).as_secs()
                }
            }
            None => 0,
        },
        None => 0,
    }
}

/// 获取工具冷却快照
pub fn snapshot(tool_name: &str) -> Option<ToolCooldownSnapshot> {
    ensure_init();
    let now = Instant::now();

    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_ref()?;

    let state = reg.get(tool_name)?;
    Some(make_snapshot(tool_name, state, now))
}

fn make_snapshot(tool_name: &str, state: &ToolCooldownState, now: Instant) -> ToolCooldownSnapshot {
    let is_cooling = state
        .cooldown_until
        .map(|until| now < until)
        .unwrap_or(false);

    let remaining = state
        .cooldown_until
        .map(|until| {
            if now >= until {
                0
            } else {
                until.duration_since(now).as_secs()
            }
        })
        .unwrap_or(0);

    ToolCooldownSnapshot {
        tool_name: tool_name.to_string(),
        consecutive_failures: state.consecutive_failures,
        is_cooling_down: is_cooling,
        cooldown_remaining_secs: remaining,
        cooldown_count: state.cooldown_count,
    }
}

/// 强制解除工具冷却（手动恢复，借鉴 jcode `force_reset`）
pub fn force_reset(tool_name: &str) {
    ensure_init();
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(reg) = reg.as_mut() {
        if let Some(state) = reg.get_mut(tool_name) {
            state.cooldown_until = None;
            state.consecutive_failures = 0;
            state.cooldown_count = 0;
            state.last_updated = Instant::now();
            info!("工具 {} 冷却被强制解除", tool_name);
        }
    }
}

/// 清理超过保留时长的失败记录（定期调用，防止内存泄漏）
pub fn prune_stale_entries() -> usize {
    ensure_init();
    let now = Instant::now();

    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_mut().unwrap();

    let before = reg.len();
    reg.retain(|_, state| {
        // 保留：仍在冷却中，或最后更新时间在 TTL 内。
        // 用 saturating_duration_since 比较而非 `now - TTL`：Windows 上 Instant 自开机计时，
        // 开机时长不足 TTL（1h）时减法会下溢 panic（短开机时间内 prune 必崩）。
        state.cooldown_until.is_some()
            || now.saturating_duration_since(state.last_updated).as_secs()
                < FAILURE_HISTORY_TTL_SECS
    });
    let removed = before - reg.len();

    if removed > 0 {
        debug!("ToolCooldownRegistry: 清理了 {} 个过期记录", removed);
    }
    removed
}

/// 获取所有处于冷却中的工具名
pub fn cooling_down_tools() -> Vec<String> {
    ensure_init();
    let now = Instant::now();

    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = reg.as_ref().unwrap();

    reg.iter()
        .filter_map(|(name, state)| {
            state.cooldown_until.and_then(|until| {
                if now < until {
                    Some(name.clone())
                } else {
                    None
                }
            })
        })
        .collect()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;

    /// 全局串行化锁：所有测试都操作同一个进程级 REGISTRY，
    /// 并行运行会互相干扰。强制串行执行。
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn reset_tool(tool_name: &str) {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reg) = reg.as_mut() {
            reg.remove(tool_name);
        }
    }

    #[test]
    fn test_record_failure_below_threshold() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_below_threshold";
        reset_tool(tool);

        // 失败 2 次（默认阈值 3），不应进入冷却
        let _snap1 = record_failure(tool, None, None);
        let snap2 = record_failure(tool, None, None);

        assert_eq!(snap2.consecutive_failures, 2);
        assert!(!snap2.is_cooling_down);
        assert!(!is_cooling_down(tool));
    }

    #[test]
    fn test_record_failure_triggers_cooldown() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_cooldown_trigger";
        reset_tool(tool);

        // 失败 3 次（默认阈值），应进入冷却
        record_failure(tool, None, None);
        record_failure(tool, None, None);
        let snap3 = record_failure(tool, None, None);

        assert_eq!(snap3.consecutive_failures, 3);
        assert!(snap3.is_cooling_down);
        assert!(snap3.cooldown_count == 1);
        assert!(is_cooling_down(tool));
    }

    #[test]
    fn test_record_success_resets() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_success_reset";
        reset_tool(tool);

        record_failure(tool, None, None);
        record_failure(tool, None, None);
        assert!(!is_cooling_down(tool));

        record_success(tool);

        let snap = snapshot(tool).unwrap();
        assert_eq!(snap.consecutive_failures, 0);
        assert!(!snap.is_cooling_down);
    }

    /// R9-IMPROVE-028 (AGENT-017): 验证 flapping 检测——冷却中成功保留 cooldown_count
    #[test]
    fn test_record_success_in_cooldown_preserves_count() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_flapping";
        reset_tool(tool);

        // 3 次失败进入第 1 次冷却
        record_failure(tool, Some(3), Some(60));
        record_failure(tool, Some(3), Some(60));
        let snap1 = record_failure(tool, Some(3), Some(60));
        assert!(snap1.is_cooling_down);
        assert_eq!(snap1.cooldown_count, 1);

        // 冷却中成功（flapping 场景）：应保留 cooldown_count
        record_success(tool);
        let snap2 = snapshot(tool).unwrap();
        assert_eq!(snap2.consecutive_failures, 0, "成功应清零失败计数");
        assert!(!snap2.is_cooling_down, "成功应解除冷却");
        assert_eq!(
            snap2.cooldown_count, 1,
            "冷却中成功应保留 cooldown_count 用于 flapping 检测"
        );

        // 再次 3 次失败：cooldown_count 应升到 2（退避升级）
        record_failure(tool, Some(3), Some(60));
        record_failure(tool, Some(3), Some(60));
        let snap3 = record_failure(tool, Some(3), Some(60));
        assert_eq!(snap3.cooldown_count, 2, "flapping 后再次失败应触发退避升级");
    }

    /// R9-IMPROVE-028: 验证非冷却中成功清零 cooldown_count（稳定运行恢复）
    #[test]
    fn test_record_success_outside_cooldown_resets_count() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_stable_recovery";
        reset_tool(tool);

        // 3 次失败进入冷却
        record_failure(tool, Some(3), Some(1));
        record_failure(tool, Some(3), Some(1));
        record_failure(tool, Some(3), Some(1));
        assert_eq!(snapshot(tool).unwrap().cooldown_count, 1);

        // 模拟冷却到期（is_cooling_down 会清零 consecutive_failures 但保留 cooldown_count）
        {
            let mut reg = REGISTRY.lock().unwrap();
            let reg = reg.as_mut().unwrap();
            let state = reg.get_mut(tool).unwrap();
            state.cooldown_until = Some(
                // checked_sub：开机不足 1s 的极端环境下避免 Instant 下溢
                Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(Instant::now),
            );
        }
        assert!(!is_cooling_down(tool));
        // 冷却到期后 cooldown_count 仍为 1（保留退避历史）
        assert_eq!(snapshot(tool).unwrap().cooldown_count, 1);

        // 非冷却中成功（稳定运行）：应清零 cooldown_count
        record_success(tool);
        let snap = snapshot(tool).unwrap();
        assert_eq!(
            snap.cooldown_count, 0,
            "非冷却中成功应清零 cooldown_count，工具已稳定恢复"
        );
    }

    #[test]
    fn test_cooldown_expires() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_cooldown_expire";
        reset_tool(tool);

        // 阈值 3，冷却 1 秒：3 次失败后进入第 1 次冷却（1 秒）
        record_failure(tool, Some(3), Some(1));
        record_failure(tool, Some(3), Some(1));
        record_failure(tool, Some(3), Some(1));

        assert!(is_cooling_down(tool));

        // 等待冷却过期（1 秒冷却 + 余量）
        sleep(Duration::from_secs(2));

        assert!(!is_cooling_down(tool));
    }

    #[test]
    fn test_force_reset() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_force_reset";
        reset_tool(tool);

        record_failure(tool, Some(1), None);
        record_failure(tool, Some(1), None);
        record_failure(tool, Some(1), None);
        assert!(is_cooling_down(tool));

        force_reset(tool);
        assert!(!is_cooling_down(tool));

        let snap = snapshot(tool).unwrap();
        assert_eq!(snap.consecutive_failures, 0);
        assert_eq!(snap.cooldown_count, 0);
    }

    #[test]
    fn test_exponential_backoff() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_backoff";
        reset_tool(tool);

        // 阈值 3，冷却 60s：3 次失败后进入第 1 次冷却
        record_failure(tool, Some(3), Some(60));
        record_failure(tool, Some(3), Some(60));
        let snap1 = record_failure(tool, Some(3), Some(60));
        assert!(snap1.is_cooling_down);
        assert_eq!(snap1.cooldown_count, 1);

        // 模拟冷却到期后再次失败进入第 2 次冷却
        // 手动设置冷却已过期
        {
            let mut reg = REGISTRY.lock().unwrap();
            let reg = reg.as_mut().unwrap();
            let state = reg.get_mut(tool).unwrap();
            state.cooldown_until = Some(
                // checked_sub：开机不足 1s 的极端环境下避免 Instant 下溢
                Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(Instant::now),
            );
        }
        // is_cooling_down 会自动清除过期冷却
        assert!(!is_cooling_down(tool));

        // 再次失败 3 次进入第 2 次冷却
        record_failure(tool, Some(3), Some(60));
        record_failure(tool, Some(3), Some(60));
        let snap2 = record_failure(tool, Some(3), Some(60));
        assert_eq!(snap2.cooldown_count, 2);
        // 第 2 次冷却应为 120s（60 * 2^1）
        // 这里只验证冷却次数，具体时长通过日志验证
    }

    #[test]
    fn test_cooldown_remaining_secs() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool = "test_tool_remaining";
        reset_tool(tool);

        // 阈值 3，冷却 60s：3 次失败后进入第 1 次冷却（60s）
        record_failure(tool, Some(3), Some(60));
        record_failure(tool, Some(3), Some(60));
        record_failure(tool, Some(3), Some(60));

        let remaining = cooldown_remaining_secs(tool);
        assert!(
            remaining > 0 && remaining <= 60,
            "remaining 应在 1-60 之间，实际: {}",
            remaining
        );
    }

    #[test]
    fn test_cooling_down_tools_list() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tool1 = "test_list_tool_1";
        let tool2 = "test_list_tool_2";
        reset_tool(tool1);
        reset_tool(tool2);

        // tool1 进入冷却
        record_failure(tool1, Some(1), None);
        record_failure(tool1, Some(1), None);
        record_failure(tool1, Some(1), None);

        // tool2 不冷却
        record_failure(tool2, Some(5), None);

        let cooling = cooling_down_tools();
        assert!(cooling.contains(&tool1.to_string()));
        assert!(!cooling.contains(&tool2.to_string()));
    }

    #[test]
    fn test_snapshot_nonexistent() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_tool("test_nonexistent_snapshot");
        assert!(snapshot("test_nonexistent_snapshot").is_none());
    }

    #[test]
    fn test_prune_stale_entries() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 清理测试会受其他测试影响，仅验证不 panic
        let _ = prune_stale_entries();
    }
}
