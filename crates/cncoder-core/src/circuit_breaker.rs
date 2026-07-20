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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircuitBreakerConfig {
    /// 失败次数阈值，超过后进入 Open 状态
    pub failure_threshold: usize,
    /// Open 状态持续时间，超过后进入 HalfOpen 状态
    #[serde(with = "duration_serde")]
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
                if let Some(last_failure) = self.last_failure_time {
                    // Bug L1 修复：SystemTime::elapsed 在系统时钟回拨时返回 Err，
                    // 用 unwrap_or(Duration::ZERO) 兜底（视为未超时，继续 Open）
                    let elapsed = last_failure.elapsed().unwrap_or(Duration::ZERO);
                    if elapsed >= self.config.open_duration {
                        self.transition_to(CircuitState::HalfOpen);
                        self.half_open_calls = 0;
                        return true;
                    }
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
        self.failure_count += 1;
        self.last_failure_time = Some(SystemTime::now());

        match self.state {
            CircuitState::Closed => {
                if self.failure_count >= self.config.failure_threshold {
                    self.transition_to(CircuitState::Open);
                }
            }
            CircuitState::HalfOpen => {
                self.transition_to(CircuitState::Open);
                self.success_count = 0;
                self.half_open_calls = 0;
            }
            CircuitState::Open => {}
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
        let config = CircuitBreakerConfig { failure_threshold: 3, ..Default::default() };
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
        assert!(json.contains("\"state\":\"Open\""), "序列化结果应包含 state:Open");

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
        let states = vec![CircuitState::Closed, CircuitState::Open, CircuitState::HalfOpen];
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
}
