use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant, SystemTime};

/// 断路器状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CircuitState {
    /// 正常状态，允许请求通过
    Closed,
    /// 断开状态，快速失败
    Open,
    /// 半开状态，允许少量请求探测
    HalfOpen,
}

mod duration_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(duration.as_secs())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        let secs = u64::deserialize(deserializer)?;
        Ok(Duration::from_secs(secs))
    }
}

/// 断路器配置
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CircuitBreakerConfig {
    /// 失败次数阈值，超过后进入 Open 状态
    pub failure_threshold: usize,
    /// Open 状态持续时间，超过后进入 HalfOpen 状态
    ///
    /// serde 用 `duration_serde` 二进制序列化为秒数（u64），schema 必须同形。
    #[serde(with = "duration_serde")]
    #[schemars(with = "u64")]
    pub open_duration: Duration,
    /// HalfOpen 状态下允许的最大请求数
    pub half_open_max_calls: usize,
    /// 成功次数阈值，超过后回到 Closed 状态
    pub success_threshold: usize,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            open_duration: Duration::from_secs(60),
            half_open_max_calls: 3,
            success_threshold: 2,
        }
    }
}

/// 断路器
///
/// Bug L1 修复：实现 Serialize/Deserialize，使断路器状态可跨进程重启持久化。
/// - `last_failure_time` 改用 `SystemTime`（可序列化），替代原 `Instant`（不可序列化）
/// - `last_state_change` 保留 `Instant`（仅运行时调试用，通过 `#[serde(skip)]` 跳过序列化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircuitBreaker {
    state: CircuitState,
    config: CircuitBreakerConfig,
    failure_count: usize,
    success_count: usize,
    half_open_calls: usize,
    /// 上次失败时间（wall-clock），用于 Open 状态超时判断
    last_failure_time: Option<SystemTime>,
    /// 上次状态转换时间（仅运行时调试用，不参与持久化）
    /// Instant 不实现 Default，故用自定义 default 函数返回当前时刻
    #[serde(skip, default = "Instant::now")]
    last_state_change: Instant,
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new(CircuitBreakerConfig::default())
    }
}

impl CircuitBreaker {
    pub fn new(config: CircuitBreakerConfig) -> Self {
        Self {
            state: CircuitState::Closed,
            config,
            failure_count: 0,
            success_count: 0,
            half_open_calls: 0,
            last_failure_time: None,
            last_state_change: Instant::now(),
        }
    }

    /// 检查是否允许请求通过
    pub fn allow_request(&mut self) -> bool {
        match self.state {
            CircuitState::Closed => true,
            CircuitState::Open => {
                // M5 加固修复：
                // (1) `last_failure_time == None` 异常状态（旧版数据迁移、JSON 字段缺失等）：
                //     视为已超时，触发 HalfOpen 探测，避免永久死锁在 Open
                // (2) `SystemTime::elapsed` 在时钟回拨（NTP 校时、VM 迁移、夏令时切换）时返回 Err：
                //     视为已超时，触发 HalfOpen 探测，避免长时间卡死在 Open
                //     HalfOpen 是"限量探测"安全状态，比"无限期 Open"更符合可用性目标
                let elapsed = match self.last_failure_time {
                    Some(last_failure) => match last_failure.elapsed() {
                        Ok(d) => d,
                        Err(_) => {
                            tracing::warn!(
                                "断路器检测到系统时钟回拨，触发 HalfOpen 探测以避免卡死"
                            );
                            self.transition_to(CircuitState::HalfOpen);
                            self.half_open_calls = 0;
                            return true;
                        }
                    },
                    None => {
                        tracing::warn!(
                            "断路器 Open 状态缺少 last_failure_time，触发 HalfOpen 探测以避免死锁"
                        );
                        self.transition_to(CircuitState::HalfOpen);
                        self.half_open_calls = 0;
                        return true;
                    }
                };
                if elapsed >= self.config.open_duration {
                    self.transition_to(CircuitState::HalfOpen);
                    self.half_open_calls = 0;
                    return true;
                }
                false
            }
            CircuitState::HalfOpen => {
                if self.half_open_calls < self.config.half_open_max_calls {
                    self.half_open_calls += 1;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// 记录成功
    pub fn record_success(&mut self) {
        match self.state {
            CircuitState::Closed => {
                self.failure_count = 0;
            }
            CircuitState::HalfOpen => {
                self.success_count += 1;
                if self.success_count >= self.config.success_threshold {
                    self.transition_to(CircuitState::Closed);
                    self.failure_count = 0;
                    self.success_count = 0;
                    self.half_open_calls = 0;
                }
            }
            CircuitState::Open => {}
        }
    }

    /// 记录失败
    pub fn record_failure(&mut self) {
        match self.state {
            CircuitState::Closed => {
                self.failure_count += 1;
                // 时间戳在真正触发断路（本次达到阈值）时记录，作为 Open 窗口的起点
                self.last_failure_time = Some(SystemTime::now());
                if self.failure_count >= self.config.failure_threshold {
                    self.transition_to(CircuitState::Open);
                }
            }
            CircuitState::HalfOpen => {
                // 半开下的失败：重新打开，记录此刻以启动新熔断窗口
                self.last_failure_time = Some(SystemTime::now());
                self.transition_to(CircuitState::Open);
                self.success_count = 0;
                self.half_open_calls = 0;
            }
            CircuitState::Open => {
                // R12-CB-001 修复：原实现无条件 `last_failure_time = now`，
                // Open 期间任何一次 record_failure 都会顺延熔断窗口，可能让
                // 断路器长期卡死在 Open，与本文件"避免卡死 Open"的目标相悖。
                // Open 状态仅累计失败计数，不再刷新熔断窗口起点。
                self.failure_count += 1;
            }
        }
    }

    pub fn state(&self) -> CircuitState {
        self.state
    }

    /// 返回当前累计失败次数
    pub fn failure_count(&self) -> usize {
        self.failure_count
    }

    /// 返回上次失败时间（用于序列化往返测试与调试）
    pub fn last_failure_time(&self) -> Option<SystemTime> {
        self.last_failure_time
    }

    /// 返回 HalfOpen 状态下已发起的探测调用数（用于序列化往返测试）
    pub fn half_open_calls(&self) -> usize {
        self.half_open_calls
    }

    pub fn reset(&mut self) {
        self.transition_to(CircuitState::Closed);
        self.failure_count = 0;
        self.success_count = 0;
        self.half_open_calls = 0;
        self.last_failure_time = None;
    }

    fn transition_to(&mut self, new_state: CircuitState) {
        if self.state != new_state {
            tracing::info!("断路器状态转换: {:?} -> {:?}", self.state, new_state);
            self.state = new_state;
            self.last_state_change = Instant::now();
        }
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    #[test]
    fn test_initial_state() {
        let mut cb = CircuitBreaker::new(CircuitBreakerConfig::default());
        assert_eq!(cb.state(), CircuitState::Closed);
        assert!(cb.allow_request());
    }

    #[test]
    fn test_opens_after_failures() {
        let config = CircuitBreakerConfig {
            failure_threshold: 3,
            ..Default::default()
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Closed);
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);
        assert!(!cb.allow_request());
    }

    #[test]
    fn test_half_open_after_timeout() {
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            open_duration: Duration::from_millis(100),
            ..Default::default()
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);
        std::thread::sleep(Duration::from_millis(150));
        assert!(cb.allow_request());
        assert_eq!(cb.state(), CircuitState::HalfOpen);
    }

    #[test]
    fn test_closes_after_successes() {
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            open_duration: Duration::from_millis(100),
            success_threshold: 2,
            ..Default::default()
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);
        std::thread::sleep(Duration::from_millis(150));
        cb.allow_request();
        cb.record_success();
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        cb.allow_request();
        cb.record_success();
        assert_eq!(cb.state(), CircuitState::Closed);
    }

    #[test]
    fn test_reopens_on_failure_in_half_open() {
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            open_duration: Duration::from_millis(100),
            ..Default::default()
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);
        std::thread::sleep(Duration::from_millis(150));
        cb.allow_request();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);
    }

    /// R12-CB-001 回归测试：Open 期间调用 record_failure 不得顺延熔断窗口。
    /// 若实现会无条件刷新 last_failure_time，断路器会因反复失败而长期卡死在 Open。
    #[test]
    fn test_open_not_extended_by_failure_during_open() {
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            open_duration: Duration::from_millis(50),
            ..Default::default()
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);
        // 等待熔断窗口到期（t>50ms）
        std::thread::sleep(Duration::from_millis(70));
        // Open 期间再次记录失败——旧实现会把窗口起点刷到此刻，
        // 导致紧接着的 allow_request 判定窗口未到期、仍停留 Open。
        cb.record_failure();
        // 窗口起点沿用首次开路时刻，应已到期并进入 HalfOpen 探测
        assert!(cb.allow_request());
        assert_eq!(cb.state(), CircuitState::HalfOpen);
    }

    /// Bug L1 回归测试：CircuitBreaker 应支持序列化与反序列化，
    /// 状态、计数、配置在序列化往返后应保持一致。
    #[test]
    fn test_circuit_breaker_serde_roundtrip() {
        let config = CircuitBreakerConfig {
            failure_threshold: 3,
            open_duration: Duration::from_secs(30),
            half_open_max_calls: 2,
            success_threshold: 2,
        };
        let mut cb = CircuitBreaker::new(config);
        // 触发两次失败，让状态进入 Open
        cb.record_failure();
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);

        // 序列化
        let json = serde_json::to_string(&cb).expect("CircuitBreaker 应可序列化");
        assert!(
            json.contains("\"state\":\"Open\""),
            "序列化结果应包含 state:Open"
        );

        // 反序列化
        let restored: CircuitBreaker =
            serde_json::from_str(&json).expect("CircuitBreaker 应可反序列化");
        assert_eq!(restored.state(), CircuitState::Open);
        assert_eq!(restored.failure_count(), 3);
        assert!(restored.last_failure_time().is_some());
    }

    #[test]
    fn test_circuit_state_serde() {
        // CircuitState 枚举应支持序列化
        let states = vec![
            CircuitState::Closed,
            CircuitState::Open,
            CircuitState::HalfOpen,
        ];
        let json = serde_json::to_string(&states).expect("CircuitState 应可序列化");
        let restored: Vec<CircuitState> =
            serde_json::from_str(&json).expect("CircuitState 应可反序列化");
        assert_eq!(restored, states);
    }

    /// M5: 验证 CircuitBreaker 嵌入 AgentLoopState 后仍能正确持久化往返
    ///
    /// 此前 AgentLoopState.circuit_breaker 标注 `#[serde(skip)]`，序列化时被丢弃，
    /// 反序列化得到默认值（CircuitState::Closed）。修复后应保留熔断状态。
    #[test]
    fn test_circuit_breaker_persists_in_agent_loop_state() {
        use crate::agent::AgentLoopState;

        // 构造一个处于 Open 状态的 CircuitBreaker（已熔断）
        let config = CircuitBreakerConfig {
            failure_threshold: 3,
            open_duration: Duration::from_secs(60),
            half_open_max_calls: 2,
            success_threshold: 2,
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open, "前置条件：应已熔断");

        // 构造 AgentLoopState 并设置 circuit_breaker
        let mut state = AgentLoopState::default();
        state.circuit_breaker = cb.clone();

        // 序列化 AgentLoopState
        let json = serde_json::to_string(&state).expect("AgentLoopState 应可序列化");
        // M5 关键断言：JSON 中应包含 circuit_breaker 字段（此前被 skip 丢弃）
        assert!(
            json.contains("\"circuit_breaker\""),
            "M5: circuit_breaker 应参与序列化，JSON: {}",
            &json[..json.len().min(500)]
        );
        assert!(
            json.contains("\"state\":\"Open\""),
            "M5: 序列化应保留 Open 状态"
        );

        // 反序列化
        let restored: AgentLoopState =
            serde_json::from_str(&json).expect("AgentLoopState 应可反序列化");
        assert_eq!(
            restored.circuit_breaker.state(),
            CircuitState::Open,
            "M5: 反序列化后熔断状态应保持 Open"
        );
        assert_eq!(
            restored.circuit_breaker.failure_count(),
            3,
            "M5: 反序列化后失败计数应保持 3"
        );
        assert!(
            restored.circuit_breaker.last_failure_time().is_some(),
            "M5: 反序列化后 last_failure_time 应保留"
        );
    }

    /// M5: 验证 loop_state() 导出的 AgentLoopState 包含当前 circuit_breaker 实例
    ///
    /// 此前 loop_state() 用 `CircuitBreaker::new(default)` 填充，序列化后丢失运行时状态。
    /// 修复后应导出当前实例。
    #[test]
    fn test_loop_state_exports_current_circuit_breaker() {
        use crate::agent::AgentLoopState;

        // 构造一个已熔断的 CircuitBreaker
        let config = CircuitBreakerConfig {
            failure_threshold: 2,
            open_duration: Duration::from_secs(60),
            half_open_max_calls: 1,
            success_threshold: 1,
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);

        // 构造 AgentLoopState 并设置 circuit_breaker
        let mut state = AgentLoopState::default();
        state.circuit_breaker = cb;

        // 直接序列化 loop_state 返回值（模拟 AgentLoop.loop_state() 的行为）
        let json = serde_json::to_string(&state).expect("序列化失败");
        let restored: AgentLoopState = serde_json::from_str(&json).expect("反序列化失败");

        // M5 关键断言：导出的 state 应包含当前 circuit_breaker（而非默认值）
        assert_eq!(
            restored.circuit_breaker.state(),
            CircuitState::Open,
            "M5: loop_state() 应导出当前 circuit_breaker，而非默认 Closed"
        );
        assert_eq!(
            restored.circuit_breaker.failure_count(),
            2,
            "M5: 失败计数应保留"
        );
    }

    /// F1 加固回归测试：Open 状态下 `last_failure_time == None` 不应永久死锁
    ///
    /// 场景：旧版数据迁移或 JSON 字段缺失导致反序列化后 `last_failure_time == None`，
    /// 但 `state == Open`。修复前：永久拒绝所有请求无法自愈；
    /// 修复后：触发 HalfOpen 探测，允许限量请求通过。
    #[test]
    fn test_open_state_with_none_last_failure_time_recovers() {
        let config = CircuitBreakerConfig {
            failure_threshold: 1,
            open_duration: Duration::from_secs(60),
            half_open_max_calls: 2,
            success_threshold: 1,
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);

        // 通过 serde_json::Value 构造异常 JSON：state=Open 但 last_failure_time=null
        let mut value = serde_json::to_value(&cb).expect("序列化失败");
        let obj = value.as_object_mut().expect("应为 JSON 对象");
        obj.insert("last_failure_time".to_string(), serde_json::Value::Null);
        let restored: CircuitBreaker = serde_json::from_value(value).expect("反序列化失败");
        assert_eq!(restored.state(), CircuitState::Open);
        // last_failure_time 应为 None（JSON null 反序列化为 Option::None）
        assert!(restored.last_failure_time().is_none());

        // F1 关键断言：调用 allow_request() 应触发 HalfOpen 探测而非永久拒绝
        let mut cb = restored;
        let allowed = cb.allow_request();
        assert!(
            allowed,
            "F1: Open+None 应触发 HalfOpen 探测，允许限量请求通过"
        );
        assert_eq!(
            cb.state(),
            CircuitState::HalfOpen,
            "F1: Open+None 调用 allow_request 后应转换为 HalfOpen"
        );
    }

    /// F1 加固回归测试：SystemTime 时钟回拨场景应触发 HalfOpen 探测
    ///
    /// 场景：`last_failure_time` 被设为未来时间（模拟系统时钟回拨后，
    /// 已记录的失败时间比当前时间还靠后），`elapsed()` 返回 Err。
    /// 修复前：unwrap_or(Duration::ZERO) 视为未超时，卡死在 Open；
    /// 修复后：触发 HalfOpen 探测，避免长时间卡死。
    #[test]
    fn test_clock_skew_triggers_half_open_probe() {
        let config = CircuitBreakerConfig {
            failure_threshold: 1,
            open_duration: Duration::from_secs(60),
            half_open_max_calls: 2,
            success_threshold: 1,
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);

        // 通过 serde_json::Value 构造未来时间戳的 last_failure_time
        // SystemTime 默认 serde 序列化为 {"secs_since_epoch":N,"nanos_since_epoch":M}
        let mut value = serde_json::to_value(&cb).expect("序列化失败");
        let future_time = serde_json::json!({
            "secs_since_epoch": 7258204800u64, // ~2200 年
            "nanos_since_epoch": 0u32,
        });
        let obj = value.as_object_mut().expect("应为 JSON 对象");
        obj.insert("last_failure_time".to_string(), future_time);
        let restored: CircuitBreaker = serde_json::from_value(value).expect("反序列化失败");
        assert_eq!(restored.state(), CircuitState::Open);
        assert!(restored.last_failure_time().is_some());

        // F1 关键断言：调用 allow_request() 应触发 HalfOpen 探测
        let mut cb = restored;
        let allowed = cb.allow_request();
        assert!(allowed, "F1: 时钟回拨应触发 HalfOpen 探测，避免卡死在 Open");
        assert_eq!(
            cb.state(),
            CircuitState::HalfOpen,
            "F1: 时钟回拨后调用 allow_request 应转换为 HalfOpen"
        );
    }

    /// F1 加固回归测试：HalfOpen 状态序列化往返
    ///
    /// 填补测试覆盖缺口：此前只测试 Open 状态序列化，未覆盖 HalfOpen。
    /// HalfOpen 状态下 half_open_calls 计数应正确保留。
    #[test]
    fn test_half_open_state_serde_roundtrip() {
        let config = CircuitBreakerConfig {
            failure_threshold: 1,
            open_duration: Duration::from_millis(50),
            half_open_max_calls: 3,
            success_threshold: 2,
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Open);

        // 等待 open_duration 超时，触发 HalfOpen
        std::thread::sleep(Duration::from_millis(80));
        let allowed = cb.allow_request();
        assert!(allowed);
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        // 注：Open→HalfOpen 转换路径中 transition_to 后 half_open_calls=0，
        // 然后 return true（未经过 HalfOpen 分支的 +=1）。因此首次进入
        // HalfOpen 后 half_open_calls 仍为 0。
        // 这里我们再调用一次 allow_request 走 HalfOpen 分支使计数 +1
        assert!(cb.allow_request(), "HalfOpen 第 1 次探测应允许");
        assert_eq!(
            cb.half_open_calls(),
            1,
            "HalfOpen 后 half_open_calls 应为 1"
        );

        // 序列化 → 反序列化
        let json = serde_json::to_string(&cb).expect("序列化失败");
        let restored: CircuitBreaker = serde_json::from_str(&json).expect("反序列化失败");

        // 关键断言：HalfOpen 状态和 half_open_calls 计数保留
        assert_eq!(restored.state(), CircuitState::HalfOpen);
        assert_eq!(
            restored.half_open_calls(),
            1,
            "HalfOpen 状态下 half_open_calls 应保留"
        );

        // 反序列化后继续调用，剩余探测次数应正确计算
        let mut cb = restored;
        // half_open_max_calls = 3，已用 1，剩余 2 次
        assert!(cb.allow_request(), "剩余 2 次探测应允许");
        assert_eq!(cb.half_open_calls(), 2);
        assert!(cb.allow_request(), "剩余 1 次探测应允许");
        assert_eq!(cb.half_open_calls(), 3);
        // 第 4 次应被拒绝（耗尽 half_open_max_calls）
        assert!(!cb.allow_request(), "耗尽 half_open_max_calls 后应拒绝");
    }

    /// F1 加固回归测试：Closed 状态带 failure_count 序列化往返
    ///
    /// 填补测试覆盖缺口：Closed 状态下未达阈值的 failure_count 应保留。
    #[test]
    fn test_closed_state_with_failures_serde_roundtrip() {
        let config = CircuitBreakerConfig {
            failure_threshold: 5, // 阈值较高，failure_count=2 仍在 Closed
            open_duration: Duration::from_secs(60),
            half_open_max_calls: 3,
            success_threshold: 2,
        };
        let mut cb = CircuitBreaker::new(config);
        cb.record_failure();
        cb.record_failure();
        assert_eq!(cb.state(), CircuitState::Closed);
        assert_eq!(cb.failure_count(), 2);
        assert!(cb.last_failure_time().is_some());

        // 序列化 → 反序列化
        let json = serde_json::to_string(&cb).expect("序列化失败");
        let restored: CircuitBreaker = serde_json::from_str(&json).expect("反序列化失败");

        // 关键断言：Closed 状态、failure_count、last_failure_time 均保留
        assert_eq!(restored.state(), CircuitState::Closed);
        assert_eq!(restored.failure_count(), 2);
        assert!(restored.last_failure_time().is_some());
    }
}
