// =============================================================================
// 集成测试 - AgentLoop 状态机集成测试
// =============================================================================
// 测试 AgentLoop 的状态定义、状态转换规则和配置默认值。
// 不依赖真实模型 API 调用，只测试状态机逻辑。
// =============================================================================

use sinocode_core::agent::{AgentLoopConfig, AgentLoopState, AgentState};
use sinocode_core::circuit_breaker::CircuitBreaker;
use std::collections::VecDeque;

/// 测试 Agent 状态的初始值和分类
#[test]
fn test_agent_state_initial_values() {
    // 终止状态
    let idle = AgentState::Idle;
    assert!(idle.is_terminal());
    assert!(!idle.is_active());
    assert!(!idle.is_interruptible());

    let error = AgentState::Error;
    assert!(error.is_terminal());
    assert!(!error.is_active());

    // 活跃状态
    let inferring = AgentState::Inferring;
    assert!(!inferring.is_terminal());
    assert!(inferring.is_active());
    assert!(inferring.is_interruptible());

    let executing = AgentState::Executing;
    assert!(!executing.is_terminal());
    assert!(executing.is_active());
    assert!(executing.is_interruptible());
}

/// 测试 AgentLoopConfig 默认值
#[test]
fn test_agent_loop_config_default() {
    let config = AgentLoopConfig::default();

    assert_eq!(config.max_iterations, 200);
    assert_eq!(config.inference_timeout_secs, 120);
    assert_eq!(config.compaction_threshold, 100_000);
    assert!(config.auto_approve_low_risk);
    assert!(!config.plan_mode);
    assert!(config.trusted_tools.is_empty());
    assert!(config.circuit_breaker_config.is_none());
}

/// 测试 AgentLoopState 的初始状态
#[test]
fn test_agent_loop_state_initial() {
    // 模拟 AgentLoop 内部的初始状态构造
    let state = AgentLoopState {
        state: AgentState::Idle,
        iteration: 0,
        previous_state: None,
        error_message: None,
        waiting_for_user: true,
        consecutive_compactions: 0,
        recent_tool_signatures: VecDeque::new(),
        loop_detection_threshold: 0,
        failed_approaches: Vec::new(),
        loop_detection_count: 0,
        circuit_breaker: CircuitBreaker::default(),
        hook_manager: None,
        consecutive_timeouts: 0,
        total_input_tokens: 0,
        total_output_tokens: 0,
        total_cost_usd: 0.0,
        tool_call_count: 0,
        ..Default::default()
    };

    assert_eq!(state.state, AgentState::Idle);
    assert_eq!(state.iteration, 0);
    assert!(state.previous_state.is_none());
    assert!(state.error_message.is_none());
    assert!(state.waiting_for_user);
    assert_eq!(state.consecutive_compactions, 0);
}

/// 测试 AgentState 的 Display 实现
#[test]
fn test_agent_state_display() {
    assert_eq!(format!("{}", AgentState::Idle), "空闲");
    assert_eq!(format!("{}", AgentState::BuildingPrompt), "构建Prompt");
    assert_eq!(format!("{}", AgentState::Inferring), "推理中");
    assert_eq!(format!("{}", AgentState::Deciding), "决策中");
    assert_eq!(format!("{}", AgentState::Executing), "执行中");
    assert_eq!(format!("{}", AgentState::Responding), "响应中");
    assert_eq!(format!("{}", AgentState::WaitingApproval), "等待审批");
    assert_eq!(format!("{}", AgentState::Compacting), "压缩中");
    assert_eq!(format!("{}", AgentState::Error), "错误");
}

/// 测试 AgentState 的活跃状态判断
#[test]
fn test_agent_state_active_states() {
    // 活跃状态
    assert!(AgentState::BuildingPrompt.is_active());
    assert!(AgentState::Inferring.is_active());
    assert!(AgentState::Deciding.is_active());
    assert!(AgentState::Executing.is_active());
    assert!(AgentState::Compacting.is_active());

    // 非活跃状态
    assert!(!AgentState::Idle.is_active());
    assert!(!AgentState::Responding.is_active());
    assert!(!AgentState::WaitingApproval.is_active());
    assert!(!AgentState::Error.is_active());
}

/// 测试 AgentState 的可中断状态判断
#[test]
fn test_agent_state_interruptible_states() {
    // 可中断状态
    assert!(AgentState::Inferring.is_interruptible());
    assert!(AgentState::Executing.is_interruptible());
    assert!(AgentState::WaitingApproval.is_interruptible());

    // 不可中断状态
    assert!(!AgentState::Idle.is_interruptible());
    assert!(!AgentState::BuildingPrompt.is_interruptible());
    assert!(!AgentState::Deciding.is_interruptible());
    assert!(!AgentState::Responding.is_interruptible());
    assert!(!AgentState::Compacting.is_interruptible());
    assert!(!AgentState::Error.is_interruptible());
}

/// 测试 AgentState 的终止状态判断
#[test]
fn test_agent_state_terminal_states() {
    // 终止状态
    assert!(AgentState::Idle.is_terminal());
    assert!(AgentState::Error.is_terminal());

    // 非终止状态
    assert!(!AgentState::BuildingPrompt.is_terminal());
    assert!(!AgentState::Inferring.is_terminal());
    assert!(!AgentState::Deciding.is_terminal());
    assert!(!AgentState::Executing.is_terminal());
    assert!(!AgentState::Responding.is_terminal());
    assert!(!AgentState::WaitingApproval.is_terminal());
    assert!(!AgentState::Compacting.is_terminal());
}

/// 测试 AgentState 的序列化和反序列化
#[test]
fn test_agent_state_serialize_deserialize() {
    let states = vec![
        AgentState::Idle,
        AgentState::BuildingPrompt,
        AgentState::Inferring,
        AgentState::Deciding,
        AgentState::Executing,
        AgentState::Responding,
        AgentState::WaitingApproval,
        AgentState::Compacting,
        AgentState::Error,
    ];

    for state in states {
        let json = serde_json::to_string(&state).unwrap();
        let deserialized: AgentState = serde_json::from_str(&json).unwrap();
        assert_eq!(state, deserialized);
    }
}

/// 测试 AgentLoopConfig 的序列化和反序列化
#[test]
fn test_agent_loop_config_serialize_deserialize() {
    let config = AgentLoopConfig::default();
    let json = serde_json::to_string(&config).unwrap();
    let deserialized: AgentLoopConfig = serde_json::from_str(&json).unwrap();

    assert_eq!(config.max_iterations, deserialized.max_iterations);
    assert_eq!(
        config.inference_timeout_secs,
        deserialized.inference_timeout_secs
    );
    assert_eq!(
        config.compaction_threshold,
        deserialized.compaction_threshold
    );
    assert_eq!(
        config.auto_approve_low_risk,
        deserialized.auto_approve_low_risk
    );
    assert_eq!(config.plan_mode, deserialized.plan_mode);
}

/// 测试 AgentLoopState 的序列化和反序列化
#[test]
fn test_agent_loop_state_serialize_deserialize() {
    let state = AgentLoopState {
        state: AgentState::Executing,
        iteration: 5,
        previous_state: Some(AgentState::Deciding),
        error_message: None,
        waiting_for_user: false,
        consecutive_compactions: 1,
        recent_tool_signatures: VecDeque::new(),
        loop_detection_threshold: 0,
        failed_approaches: Vec::new(),
        loop_detection_count: 0,
        circuit_breaker: CircuitBreaker::default(),
        hook_manager: None,
        consecutive_timeouts: 0,
        total_input_tokens: 0,
        total_output_tokens: 0,
        total_cost_usd: 0.0,
        tool_call_count: 0,
        ..Default::default()
    };

    let json = serde_json::to_string(&state).unwrap();
    let deserialized: AgentLoopState = serde_json::from_str(&json).unwrap();

    assert_eq!(state.state, deserialized.state);
    assert_eq!(state.iteration, deserialized.iteration);
    assert_eq!(state.previous_state, deserialized.previous_state);
    assert_eq!(state.error_message, deserialized.error_message);
    assert_eq!(state.waiting_for_user, deserialized.waiting_for_user);
    assert_eq!(
        state.consecutive_compactions,
        deserialized.consecutive_compactions
    );
}
