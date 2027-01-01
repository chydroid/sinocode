// =============================================================================
// SinoCode Core - Ambient 后台自主循环模式
// =============================================================================
// Agent 在后台周期性自驱动
// 支持长时无人值守任务（如：监控日志、等待构建、轮询状态）。
//
// 核心概念：
// - Ambient Cycle：一次后台循环，agent 自主决定下一步动作
// - Schedule：循环调度策略（固定间隔/指数退避/事件触发）
// - Safety System：限制单次循环的工具调用数、总运行时长、成本上限
//
// 工作流程：
// 1. 用户启动 ambient 模式，指定目标和调度策略
// 2. Agent 在后台周期性唤醒，执行一轮自主决策
// 3. 每轮结束后，agent 决定是否继续、调整间隔或终止
// 4. 用户可随时通过 stop_ambient 终止
//
// =============================================================================
// ⚠️ 状态：仅 CLI/REPL 接入（进程内循环，不跨进程持久化）
// =============================================================================
// 注册表本身不含执行循环：唤醒由 `sinocode-cli` 的 REPL 泵驱动
// （`repl/pump.rs` 用 `next_due_at` 排程，到点跑一轮 `process_user_message`
// 并 `record_cycle`）。因此：
//   - 只在 REPL 进程存活期间推进，进程退出即丢失全部登记（不落盘、不跨进程补跑）。
//   - 触发时机：普通会话在每一轮结束回到提示符时；`--yes`（自动批准）会话还可在
//     空闲等待中按墙钟即时触发——普通会话不敢在空闲时抢占终端，因为一轮推理的
//     审批提示要从 stdin 读答案，会与 rustyline 持有的控制台互相抢字符。
//   - TUI 与 GUI 没有接这个泵，两端只给指引，不要在文案里宣称会自动跑。
// R9-IMPROVE-029 的历史状态（仅 session_store 删除路径调用 remove_session）
// 已被上述泵取代；`remove_session` 的清理语义不变。
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tracing::{debug, info, warn};

/// Ambient 循环状态
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum AmbientStatus {
    /// 已启动，等待首次循环
    #[default]
    Pending,
    /// 循环进行中
    Running,
    /// 循环间等待
    Waiting,
    /// 已暂停（用户手动暂停）
    Paused,
    /// 已完成（目标达成或达到终止条件）
    Completed,
    /// 已取消（用户终止）
    Cancelled,
    /// 已失败（连续错误超限）
    Failed,
}

/// 调度策略
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AmbientSchedule {
    /// 固定间隔（秒）
    Fixed { interval_secs: u64 },
    /// 指数退避（起始间隔、最大间隔、倍数）
    ExponentialBackoff {
        initial_secs: u64,
        max_secs: u64,
        multiplier: f64,
    },
    /// 事件触发（仅在收到外部事件时循环）
    EventDriven { timeout_secs: u64 },
}

impl Default for AmbientSchedule {
    fn default() -> Self {
        Self::Fixed { interval_secs: 60 }
    }
}

impl AmbientSchedule {
    /// 根据当前循环次数计算下一次循环的等待时间
    pub fn next_delay_secs(&self, cycle_count: u32) -> u64 {
        match self {
            Self::Fixed { interval_secs } => *interval_secs,
            Self::ExponentialBackoff {
                initial_secs,
                max_secs,
                multiplier,
            } => {
                let base = *initial_secs as f64;
                let factor = multiplier.powi(cycle_count as i32);
                let delay = (base * factor).min(*max_secs as f64);
                delay as u64
            }
            Self::EventDriven { timeout_secs } => *timeout_secs,
        }
    }
}

/// 单轮工具调用预算的下限。
///
/// 一轮自主推进常要连着读文件、跑命令、再验证，几百次工具调用并不罕见；
/// 预算设得比这还小，任务会在一半就被记成超支、几轮后整个会话被掐断。
/// 配置里写了更小的值也按本下限生效（见 [`AmbientSafetyLimits::effective_tool_call_budget`]）。
pub const MIN_TOOL_CALLS_PER_CYCLE: u32 = 500;

/// 安全限制
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbientSafetyLimits {
    /// 单轮工具调用预算；低于 [`MIN_TOOL_CALLS_PER_CYCLE`] 时按该下限生效
    pub max_tool_calls_per_cycle: u32,
    /// 最大总循环次数
    pub max_cycles: u32,
    /// 最大总运行时长（秒）
    pub max_total_duration_secs: u64,
    /// 最大成本上限（美元，可选）
    pub max_cost_usd: Option<f64>,
    /// 连续错误阈值（超过则自动失败）
    pub max_consecutive_errors: u32,
}

impl AmbientSafetyLimits {
    /// 实际生效的单轮工具调用预算（带下限钳制）。
    ///
    /// 宿主在每轮结束后把本轮工具调用数与它比较：超支的轮次按一次错误记账，
    /// 由 [`AmbientSession::should_continue`] 的连续错误上限决定是否终止。
    pub fn effective_tool_call_budget(&self) -> u32 {
        self.max_tool_calls_per_cycle.max(MIN_TOOL_CALLS_PER_CYCLE)
    }
}

impl Default for AmbientSafetyLimits {
    fn default() -> Self {
        Self {
            max_tool_calls_per_cycle: MIN_TOOL_CALLS_PER_CYCLE,
            max_cycles: 100,
            max_total_duration_secs: 3600, // 1 小时
            max_cost_usd: Some(1.0),
            max_consecutive_errors: 3,
        }
    }
}

/// Ambient 会话配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbientConfig {
    /// 会话 ID
    pub session_id: String,
    /// 目标描述（agent 的自主任务目标）
    pub objective: String,
    /// 调度策略
    pub schedule: AmbientSchedule,
    /// 安全限制
    pub safety: AmbientSafetyLimits,
    /// 启动时间
    pub started_at: DateTime<Utc>,
    /// 自定义标签
    pub tags: Vec<String>,
}

/// 循环执行统计
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AmbientStats {
    /// 已完成的循环数
    pub cycles_completed: u32,
    /// 总工具调用数
    pub total_tool_calls: u32,
    /// 总错误数
    pub total_errors: u32,
    /// 连续错误数
    pub consecutive_errors: u32,
    /// 累计等待时间（秒）
    pub total_wait_secs: u64,
    /// 累计执行时间（秒）
    pub total_run_secs: u64,
    /// 估算成本（美元）
    pub estimated_cost_usd: f64,
    /// 最后一次循环时间
    pub last_cycle_at: Option<DateTime<Utc>>,
}

/// Ambient 会话运行时状态
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AmbientSession {
    /// 配置
    pub config: AmbientConfig,
    /// 当前状态
    pub status: AmbientStatus,
    /// 统计
    pub stats: AmbientStats,
    /// 最后一次循环结果摘要
    pub last_summary: Option<String>,
    /// 循环历史（最近 N 条摘要）
    pub cycle_history: Vec<String>,
}

impl AmbientSession {
    pub fn new(config: AmbientConfig) -> Self {
        Self {
            config,
            status: AmbientStatus::Pending,
            stats: AmbientStats::default(),
            last_summary: None,
            cycle_history: Vec::new(),
        }
    }

    /// 是否应继续下一次循环
    pub fn should_continue(&self) -> bool {
        if self.status == AmbientStatus::Completed
            || self.status == AmbientStatus::Cancelled
            || self.status == AmbientStatus::Failed
        {
            return false;
        }

        // 安全限制检查
        if self.stats.cycles_completed >= self.config.safety.max_cycles {
            return false;
        }
        if self.stats.consecutive_errors >= self.config.safety.max_consecutive_errors {
            return false;
        }
        // R7-BUG-009 修复：时钟回拨（NTP 校时、VM 迁移）会导致 now < started_at，
        // num_seconds() 返回负值，as u64 回绕为巨大值，提前触发终止。
        // 用 max(0) 钳制负值，保证回绕后 elapsed=0 而非巨大值。
        let elapsed = (Utc::now() - self.config.started_at).num_seconds().max(0) as u64;
        if elapsed >= self.config.safety.max_total_duration_secs {
            return false;
        }
        if let Some(cost_limit) = self.config.safety.max_cost_usd {
            if self.stats.estimated_cost_usd >= cost_limit {
                return false;
            }
        }
        true
    }

    /// 记录一次循环完成
    pub fn record_cycle(&mut self, summary: String, tool_calls: u32, errors: u32, cost: f64) {
        self.stats.cycles_completed += 1;
        self.stats.total_tool_calls += tool_calls;
        self.stats.total_errors += errors;
        self.stats.estimated_cost_usd += cost;

        if errors > 0 {
            self.stats.consecutive_errors += errors;
        } else {
            self.stats.consecutive_errors = 0;
        }

        self.stats.last_cycle_at = Some(Utc::now());
        self.last_summary = Some(summary.clone());

        // 保留最近 20 条历史
        self.cycle_history.push(summary);
        if self.cycle_history.len() > 20 {
            self.cycle_history.remove(0);
        }
    }

    /// 下一次循环的等待时间
    pub fn next_delay(&self) -> Duration {
        let secs = self
            .config
            .schedule
            .next_delay_secs(self.stats.cycles_completed);
        Duration::from_secs(secs)
    }
}

// -------------------- 全局注册表 --------------------

/// 进程级全局注册表：session_id -> AmbientSession
static REGISTRY: OnceLock<Mutex<HashMap<String, AmbientSession>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, AmbientSession>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// CONC-BUG-007 修复：Mutex 中毒恢复。原代码 13 处 `expect("poisoned")` 在任意
/// Ambient 任务 panic 后会导致整个 Ambient 会话管理永久不可用。
fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<String, AmbientSession>> {
    registry().lock().unwrap_or_else(|e| e.into_inner())
}

/// 启动 Ambient 会话
pub fn start_ambient(config: AmbientConfig) -> bool {
    let session_id = config.session_id.clone();
    let mut reg = lock_registry();

    if reg.contains_key(&session_id) {
        warn!("Ambient 会话已存在: {}", session_id);
        return false;
    }

    let session = AmbientSession::new(config);
    info!(
        "启动 Ambient 会话: session={}, objective={}",
        session_id, session.config.objective
    );
    reg.insert(session_id, session);
    true
}

/// 停止 Ambient 会话（用户手动终止）
pub fn stop_ambient(session_id: &str) -> bool {
    let mut reg = lock_registry();
    if let Some(session) = reg.get_mut(session_id) {
        session.status = AmbientStatus::Cancelled;
        info!("停止 Ambient 会话: {}", session_id);
        return true;
    }
    false
}

/// 暂停 Ambient 会话
pub fn pause_ambient(session_id: &str) -> bool {
    let mut reg = lock_registry();
    if let Some(session) = reg.get_mut(session_id) {
        if session.status == AmbientStatus::Running || session.status == AmbientStatus::Waiting {
            session.status = AmbientStatus::Paused;
            debug!("暂停 Ambient 会话: {}", session_id);
            return true;
        }
    }
    false
}

/// 恢复 Ambient 会话
pub fn resume_ambient(session_id: &str) -> bool {
    let mut reg = lock_registry();
    if let Some(session) = reg.get_mut(session_id) {
        if session.status == AmbientStatus::Paused {
            session.status = AmbientStatus::Waiting;
            debug!("恢复 Ambient 会话: {}", session_id);
            return true;
        }
    }
    false
}

/// 获取 Ambient 会话
pub fn get_session(session_id: &str) -> Option<AmbientSession> {
    let reg = lock_registry();
    reg.get(session_id).cloned()
}

/// 获取当前状态
pub fn get_status(session_id: &str) -> AmbientStatus {
    let reg = lock_registry();
    reg.get(session_id)
        .map(|s| s.status)
        .unwrap_or(AmbientStatus::Cancelled)
}

/// 检查是否应继续下一次循环
pub fn should_continue(session_id: &str) -> bool {
    let reg = lock_registry();
    reg.get(session_id)
        .map(|s| s.should_continue())
        .unwrap_or(false)
}

/// 记录一次循环完成
pub fn record_cycle(
    session_id: &str,
    summary: String,
    tool_calls: u32,
    errors: u32,
    cost: f64,
) -> bool {
    let mut reg = lock_registry();
    if let Some(session) = reg.get_mut(session_id) {
        session.record_cycle(summary, tool_calls, errors, cost);

        // 检查是否应自动终止
        if !session.should_continue() {
            if session.stats.consecutive_errors >= session.config.safety.max_consecutive_errors {
                session.status = AmbientStatus::Failed;
                warn!("Ambient 会话因连续错误终止: {}", session_id);
            } else {
                session.status = AmbientStatus::Completed;
                info!(
                    "Ambient 会话完成: {}（共 {} 次循环）",
                    session_id, session.stats.cycles_completed
                );
            }
        } else if session.status != AmbientStatus::Paused {
            // 暂停中完成的循环不得把 Paused 推翻成 Waiting（那样定时泵会继续调度）。
            session.status = AmbientStatus::Waiting;
        }
        true
    } else {
        false
    }
}

/// 标记循环开始
pub fn mark_cycle_start(session_id: &str) -> bool {
    let mut reg = lock_registry();
    if let Some(session) = reg.get_mut(session_id) {
        if session.status == AmbientStatus::Waiting || session.status == AmbientStatus::Pending {
            session.status = AmbientStatus::Running;
            return true;
        }
    }
    false
}

/// 获取下一次循环的等待时间
pub fn next_delay(session_id: &str) -> Option<Duration> {
    let reg = lock_registry();
    reg.get(session_id).map(|s| s.next_delay())
}

/// 下一次循环的到期时刻。
///
/// 以「上一轮结束时间」（首轮用启动时间）加调度间隔计算；已终态或触碰安全
/// 上限的会话返回 `None`，调用方据此不再排程。
pub fn next_due_at(session_id: &str) -> Option<chrono::DateTime<Utc>> {
    let session = get_session(session_id)?;
    if !session.should_continue() {
        return None;
    }
    let base = session
        .stats
        .last_cycle_at
        .unwrap_or(session.config.started_at);
    let secs = session
        .config
        .schedule
        .next_delay_secs(session.stats.cycles_completed);
    Some(base + chrono::Duration::seconds(secs.min(i64::MAX as u64) as i64))
}

/// 移除会话
pub fn remove_session(session_id: &str) {
    let mut reg = lock_registry();
    reg.remove(session_id);
}

/// 列出所有活跃的 Ambient 会话 ID
pub fn list_active_sessions() -> Vec<String> {
    let reg = lock_registry();
    reg.iter()
        .filter(|(_, s)| {
            s.status != AmbientStatus::Completed
                && s.status != AmbientStatus::Cancelled
                && s.status != AmbientStatus::Failed
        })
        .map(|(k, _)| k.clone())
        .collect()
}

/// 生成状态摘要
pub fn status_report(session_id: &str) -> Option<String> {
    let reg = lock_registry();
    let s = reg.get(session_id)?;
    Some(format!(
        "Ambient 状态: session={}, status={:?}, cycles={}, tool_calls={}, errors={}, cost=${:.4}, last={}",
        session_id,
        s.status,
        s.stats.cycles_completed,
        s.stats.total_tool_calls,
        s.stats.total_errors,
        s.stats.estimated_cost_usd,
        s.last_summary.as_deref().unwrap_or("(无)")
    ))
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_config(session_id: &str) -> AmbientConfig {
        AmbientConfig {
            session_id: session_id.to_string(),
            objective: "监控构建状态".to_string(),
            schedule: AmbientSchedule::Fixed { interval_secs: 30 },
            safety: AmbientSafetyLimits {
                max_cycles: 5,
                max_tool_calls_per_cycle: 3,
                max_total_duration_secs: 3600,
                max_cost_usd: Some(0.5),
                max_consecutive_errors: 2,
            },
            started_at: Utc::now(),
            tags: vec!["test".to_string()],
        }
    }

    #[test]
    fn test_ambient_status_default() {
        assert_eq!(AmbientStatus::default(), AmbientStatus::Pending);
    }

    #[test]
    fn test_schedule_default() {
        let s = AmbientSchedule::default();
        assert_eq!(s.next_delay_secs(0), 60);
        assert_eq!(s.next_delay_secs(100), 60);
    }

    #[test]
    fn test_schedule_fixed() {
        let s = AmbientSchedule::Fixed { interval_secs: 120 };
        assert_eq!(s.next_delay_secs(0), 120);
        assert_eq!(s.next_delay_secs(10), 120);
    }

    #[test]
    fn test_schedule_exponential_backoff() {
        let s = AmbientSchedule::ExponentialBackoff {
            initial_secs: 10,
            max_secs: 300,
            multiplier: 2.0,
        };
        assert_eq!(s.next_delay_secs(0), 10); // 10 * 2^0 = 10
        assert_eq!(s.next_delay_secs(1), 20); // 10 * 2^1 = 20
        assert_eq!(s.next_delay_secs(2), 40); // 10 * 2^2 = 40
        assert_eq!(s.next_delay_secs(3), 80); // 10 * 2^3 = 80
        assert_eq!(s.next_delay_secs(5), 300); // 应被 max_secs 限制
    }

    #[test]
    fn test_schedule_event_driven() {
        let s = AmbientSchedule::EventDriven { timeout_secs: 600 };
        assert_eq!(s.next_delay_secs(0), 600);
    }

    #[test]
    fn test_safety_limits_default() {
        let l = AmbientSafetyLimits::default();
        assert_eq!(l.max_tool_calls_per_cycle, 500);
        assert_eq!(l.max_cycles, 100);
        assert_eq!(l.max_total_duration_secs, 3600);
        assert_eq!(l.max_cost_usd, Some(1.0));
        assert_eq!(l.max_consecutive_errors, 3);
    }

    /// 预算低于下限时按 500 生效：免得一轮自主推进还没跑完就被记成超支
    #[test]
    fn test_effective_tool_call_budget_has_floor() {
        let low = AmbientSafetyLimits {
            max_tool_calls_per_cycle: 5,
            ..AmbientSafetyLimits::default()
        };
        assert_eq!(low.effective_tool_call_budget(), MIN_TOOL_CALLS_PER_CYCLE);
        let high = AmbientSafetyLimits {
            max_tool_calls_per_cycle: 800,
            ..AmbientSafetyLimits::default()
        };
        assert_eq!(high.effective_tool_call_budget(), 800);
    }

    #[test]
    fn test_ambient_session_new() {
        let config = make_config("test_new");
        let session = AmbientSession::new(config);
        assert_eq!(session.status, AmbientStatus::Pending);
        assert_eq!(session.stats.cycles_completed, 0);
    }

    #[test]
    fn test_should_continue_initial() {
        let config = make_config("test_continue");
        let session = AmbientSession::new(config);
        assert!(session.should_continue());
    }

    #[test]
    fn test_should_continue_max_cycles() {
        let mut config = make_config("test_max_cycles");
        config.safety.max_cycles = 2;
        let mut session = AmbientSession::new(config);
        session.record_cycle("c1".to_string(), 1, 0, 0.1);
        session.record_cycle("c2".to_string(), 1, 0, 0.1);
        assert!(!session.should_continue(), "达到 max_cycles 应停止");
    }

    #[test]
    fn test_should_continue_consecutive_errors() {
        let mut config = make_config("test_errors");
        config.safety.max_consecutive_errors = 2;
        let mut session = AmbientSession::new(config);
        session.record_cycle("c1".to_string(), 1, 1, 0.1);
        session.record_cycle("c2".to_string(), 1, 1, 0.1);
        assert!(!session.should_continue(), "连续错误超限应停止");
    }

    #[test]
    fn test_should_continue_cost_limit() {
        let mut config = make_config("test_cost");
        config.safety.max_cost_usd = Some(0.5);
        let mut session = AmbientSession::new(config);
        session.record_cycle("c1".to_string(), 1, 0, 0.3);
        assert!(session.should_continue());
        session.record_cycle("c2".to_string(), 1, 0, 0.3);
        assert!(!session.should_continue(), "成本超限应停止");
    }

    #[test]
    fn test_should_continue_terminal_status() {
        let config = make_config("test_terminal");
        let mut session = AmbientSession::new(config);
        session.status = AmbientStatus::Completed;
        assert!(!session.should_continue());

        session.status = AmbientStatus::Cancelled;
        assert!(!session.should_continue());

        session.status = AmbientStatus::Failed;
        assert!(!session.should_continue());
    }

    #[test]
    fn test_record_cycle_resets_consecutive_errors_on_success() {
        let mut session = AmbientSession::new(make_config("test_reset"));
        session.record_cycle("c1".to_string(), 1, 1, 0.1);
        assert_eq!(session.stats.consecutive_errors, 1);
        session.record_cycle("c2".to_string(), 1, 0, 0.1);
        assert_eq!(session.stats.consecutive_errors, 0);
    }

    #[test]
    fn test_record_cycle_accumulates_errors() {
        let mut session = AmbientSession::new(make_config("test_accumulate"));
        session.record_cycle("c1".to_string(), 1, 2, 0.1);
        assert_eq!(session.stats.consecutive_errors, 2);
        assert_eq!(session.stats.total_errors, 2);
    }

    #[test]
    fn test_cycle_history_truncation() {
        let mut session = AmbientSession::new(make_config("test_history"));
        for i in 0..25 {
            session.record_cycle(format!("cycle {}", i), 1, 0, 0.01);
        }
        assert_eq!(session.cycle_history.len(), 20);
        // 应保留最后 20 条
        assert_eq!(session.cycle_history[0], "cycle 5");
        assert_eq!(session.cycle_history[19], "cycle 24");
    }

    #[test]
    fn test_next_delay() {
        let config = make_config("test_delay");
        let session = AmbientSession::new(config);
        let delay = session.next_delay();
        assert_eq!(delay, Duration::from_secs(30));
    }

    #[test]
    fn test_next_due_at_schedules_first_round_and_stops_when_bounded() {
        remove_session("test_due");
        let mut config = make_config("test_due");
        config.schedule = AmbientSchedule::Fixed { interval_secs: 300 };
        config.safety.max_cycles = 1;
        start_ambient(config);

        // 首轮按启动时刻 + 间隔排程
        let due = next_due_at("test_due").expect("活跃会话应给出到期时刻");
        assert!(due <= Utc::now() + chrono::Duration::seconds(301), "{due}");

        // 跑满 max_cycles 后会话进入终态，不该再占用唤醒定时器
        mark_cycle_start("test_due");
        record_cycle("test_due", "done".to_string(), 1, 0, 0.1);
        assert_eq!(get_status("test_due"), AmbientStatus::Completed);
        assert_eq!(next_due_at("test_due"), None, "终态会话不再排程");
        remove_session("test_due");
    }

    #[test]
    fn test_global_start_and_stop() {
        remove_session("test_global_start");
        let config = make_config("test_global_start");
        assert!(start_ambient(config));
        assert!(
            !start_ambient(make_config("test_global_start")),
            "重复启动应失败"
        );

        assert!(stop_ambient("test_global_start"));
        assert_eq!(get_status("test_global_start"), AmbientStatus::Cancelled);

        remove_session("test_global_start");
    }

    #[test]
    fn test_global_pause_and_resume() {
        remove_session("test_global_pr");
        start_ambient(make_config("test_global_pr"));

        // 初始 Pending 状态无法暂停
        assert!(!pause_ambient("test_global_pr"));

        // 标记开始运行后才能暂停
        assert!(mark_cycle_start("test_global_pr"));
        assert!(pause_ambient("test_global_pr"));
        assert_eq!(get_status("test_global_pr"), AmbientStatus::Paused);

        assert!(resume_ambient("test_global_pr"));
        assert_eq!(get_status("test_global_pr"), AmbientStatus::Waiting);

        remove_session("test_global_pr");
    }

    #[test]
    fn test_global_record_cycle() {
        remove_session("test_global_rc");
        start_ambient(make_config("test_global_rc"));

        assert!(mark_cycle_start("test_global_rc"));
        assert!(record_cycle(
            "test_global_rc",
            "完成监控".to_string(),
            2,
            0,
            0.05
        ));

        let session = get_session("test_global_rc").unwrap();
        assert_eq!(session.stats.cycles_completed, 1);
        assert_eq!(session.stats.total_tool_calls, 2);
        assert_eq!(session.status, AmbientStatus::Waiting);

        remove_session("test_global_rc");
    }

    #[test]
    fn test_global_auto_fail_on_errors() {
        remove_session("test_global_fail");
        let mut config = make_config("test_global_fail");
        config.safety.max_consecutive_errors = 2;
        start_ambient(config);

        mark_cycle_start("test_global_fail");
        record_cycle("test_global_fail", "err1".to_string(), 1, 1, 0.1);
        mark_cycle_start("test_global_fail");
        record_cycle("test_global_fail", "err2".to_string(), 1, 1, 0.1);

        // 连续错误 2 次，应自动 Failed
        assert_eq!(get_status("test_global_fail"), AmbientStatus::Failed);
        remove_session("test_global_fail");
    }

    #[test]
    fn test_global_auto_complete_on_max_cycles() {
        remove_session("test_global_complete");
        let mut config = make_config("test_global_complete");
        config.safety.max_cycles = 1;
        start_ambient(config);

        mark_cycle_start("test_global_complete");
        record_cycle("test_global_complete", "done".to_string(), 1, 0, 0.1);

        // 达到 max_cycles，应自动 Completed
        assert_eq!(get_status("test_global_complete"), AmbientStatus::Completed);
        remove_session("test_global_complete");
    }

    #[test]
    fn test_global_list_active() {
        remove_session("test_global_list1");
        remove_session("test_global_list2");

        start_ambient(make_config("test_global_list1"));
        start_ambient(make_config("test_global_list2"));

        let active = list_active_sessions();
        assert!(active.contains(&"test_global_list1".to_string()));
        assert!(active.contains(&"test_global_list2".to_string()));

        stop_ambient("test_global_list1");
        let active = list_active_sessions();
        assert!(!active.contains(&"test_global_list1".to_string()));
        assert!(active.contains(&"test_global_list2".to_string()));

        remove_session("test_global_list1");
        remove_session("test_global_list2");
    }

    #[test]
    fn test_status_report() {
        remove_session("test_report");
        start_ambient(make_config("test_report"));

        let report = status_report("test_report").unwrap();
        assert!(report.contains("Ambient 状态"));
        assert!(report.contains("test_report"));

        remove_session("test_report");
    }

    #[test]
    fn test_status_report_nonexistent() {
        let report = status_report("nonexistent_session");
        assert!(report.is_none());
    }

    #[test]
    fn paused_session_stays_paused_after_cycle_recorded() {
        // 回归：暂停中完成的循环旧实现把 Paused 推回 Waiting，定时泵会继续调度。
        remove_session("test_paused_record");
        let mut cfg = make_config("test_paused_record");
        cfg.safety.max_cycles = 10;
        start_ambient(cfg);
        assert!(mark_cycle_start("test_paused_record"));
        assert!(pause_ambient("test_paused_record"));
        assert_eq!(get_status("test_paused_record"), AmbientStatus::Paused);

        assert!(record_cycle(
            "test_paused_record",
            "暂停期间完成".to_string(),
            1,
            0,
            0.01
        ));
        assert_eq!(
            get_status("test_paused_record"),
            AmbientStatus::Paused,
            "暂停中的会话不得被 record_cycle 改成 Waiting"
        );
        remove_session("test_paused_record");
    }
}
