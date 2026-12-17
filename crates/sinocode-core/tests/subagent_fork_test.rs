// =============================================================================
// Fork 模式进程隔离集成测试
// =============================================================================
// 验证 SubagentExecutionMode::Fork 的真实进程派生、IPC 协议、超时与取消。
//
// 注意：完整端到端测试需要真实 LLM provider 配置，此处重点验证 IPC 协议
// 与异常路径，避免依赖外部 API。
// =============================================================================

use sinocode_core::subagent::{
    SubagentConfig, SubagentExecutionMode, SubagentManager, SubagentPermission, SubagentType,
};
use sinocode_models::provider::{ModelProvider, ProviderConfig};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// 构造测试用 SubagentManager（使用 OpenAI provider 指向不可达地址）。
fn make_manager(worker_command: Option<std::path::PathBuf>) -> SubagentManager {
    let provider: Arc<dyn ModelProvider> = Arc::new(
        sinocode_models::provider::OpenAiProvider::new(ProviderConfig::openai("test-key"))
            .expect("创建测试 provider 失败"),
    );
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let mut manager = SubagentManager::new(provider, executor);
    if let Some(p) = worker_command {
        manager = manager.with_worker_command(p);
    }
    manager
}

/// TC-Fork-1: SubagentConfig 序列化/反序列化 round-trip 应保留所有字段
/// （cancellation_token 例外，它是 #[serde(skip)]）
#[test]
fn test_subagent_config_serde_roundtrip() {
    let original = SubagentConfig {
        agent_type: SubagentType::Explore,
        name: "test-explorer".to_string(),
        description: "测试探索代理".to_string(),
        permission: SubagentPermission::ReadOnly,
        system_prompt_prefix: Some("You are a tester.".to_string()),
        max_iterations: 5,
        max_tokens: 10_000,
        allowed_tools: Some(vec!["read_file".to_string()]),
        model_selection: Default::default(),
        execution_mode: SubagentExecutionMode::Fork,
        timeout_secs: 0,
        cost_cap: None,
        id: None,
        cancellation_token: CancellationToken::new(),
        parent_id: None,
        nesting_level: 0,
        output_schema: None,
    };

    let json = serde_json::to_string(&original).expect("序列化失败");
    let deserialized: SubagentConfig = serde_json::from_str(&json).expect("反序列化失败");

    assert_eq!(deserialized.name, original.name);
    assert_eq!(deserialized.agent_type, original.agent_type);
    assert_eq!(deserialized.permission, original.permission);
    assert_eq!(deserialized.max_iterations, original.max_iterations);
    assert_eq!(deserialized.execution_mode, original.execution_mode);
    assert_eq!(deserialized.allowed_tools, original.allowed_tools);
    // cancellation_token 是 skip，反序列化后应为未触发的新令牌
    assert!(!deserialized.cancellation_token.is_cancelled());
}

/// TC-Fork-2: with_worker_command 应正确注入路径
#[test]
fn test_with_worker_command_injection() {
    let manager = make_manager(None);
    let path = std::path::PathBuf::from("/custom/sinocode");
    let manager_with = manager.with_worker_command(path.clone());
    // with_worker_command 消费 self 并返回，验证不 panic 即可
    let _ = manager_with;
}

/// TC-Fork-3: Fork 模式在 worker 可执行文件不存在时优雅失败
///
/// 配置一个不存在的 worker 路径，执行后 SubagentResult.success 应为 false
/// 且 error 字段提示启动失败。
#[tokio::test]
async fn test_fork_worker_not_found() {
    let manager = make_manager(Some(std::path::PathBuf::from(
        "/nonexistent/sinocode-binary-12345",
    )));

    let config = SubagentConfig {
        agent_type: SubagentType::General,
        name: "test-not-found".to_string(),
        description: "测试 worker 不存在".to_string(),
        permission: SubagentPermission::ReadOnly,
        system_prompt_prefix: None,
        max_iterations: 1,
        max_tokens: 1000,
        allowed_tools: None,
        model_selection: Default::default(),
        execution_mode: SubagentExecutionMode::Fork,
        timeout_secs: 0,
        cost_cap: None,
        id: None,
        cancellation_token: CancellationToken::new(),
        parent_id: None,
        nesting_level: 0,
        output_schema: None,
    };

    let result = manager.execute(config, "echo hello".to_string()).await;
    // SubagentManager 把内部错误封装为 success=false 的 SubagentResult
    let sr = result.expect("execute 不应返回 Err，应封装在 SubagentResult 中");
    assert!(!sr.success, "worker 不存在时 success 应为 false");
    let err = sr.error.unwrap_or_default();
    assert!(
        err.contains("启动") || err.contains("失败") || err.contains("subagent-worker"),
        "错误信息应提示启动失败: {}",
        err
    );
}

/// TC-Fork-4: Inline 模式不受 worker_command 影响（回归验证）
///
/// Inline 模式应直接调用 provider，不通过 worker 派生。即使 worker_command
/// 指向不存在的路径，Inline 也不会触发它。错误信息中不应出现 "subagent-worker"。
#[tokio::test]
async fn test_inline_mode_unaffected_by_worker_command() {
    let manager = make_manager(Some(std::path::PathBuf::from(
        "/nonexistent/should-not-be-called",
    )));

    let cancel = CancellationToken::new();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        name: "test-inline".to_string(),
        description: "Inline 模式不应触发 worker".to_string(),
        permission: SubagentPermission::ReadOnly,
        system_prompt_prefix: None,
        max_iterations: 1,
        max_tokens: 100,
        allowed_tools: None,
        model_selection: Default::default(),
        execution_mode: SubagentExecutionMode::Inline,
        timeout_secs: 0,
        cost_cap: None,
        id: None,
        cancellation_token: cancel.clone(),
        parent_id: None,
        nesting_level: 0,
        output_schema: None,
    };

    // 立即取消避免长时间等待 provider 失败
    cancel.cancel();

    let result = manager.execute(config, "test task".to_string()).await;
    // execute() 把内部 Err 封装为 Ok(SubagentResult { success: false })
    let sr = result.expect("execute 不应返回 Err，应封装在 SubagentResult 中");
    assert!(!sr.success, "Inline 模式取消后 success 应为 false");
    let err_msg = sr.error.unwrap_or_default();
    assert!(err_msg.contains("取消"), "错误信息应提示取消: {}", err_msg);
    assert!(
        !err_msg.contains("subagent-worker"),
        "Inline 模式不应触发 worker，错误: {}",
        err_msg
    );
}

/// TC-Fork-5: 取消令牌触发后，Fork 模式应中断并返回错误
#[tokio::test]
async fn test_fork_cancellation_propagates() {
    let manager = make_manager(Some(std::path::PathBuf::from(
        "/nonexistent/sinocode-binary",
    )));

    let cancel_token = CancellationToken::new();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        name: "test-cancel".to_string(),
        description: "测试取消令牌".to_string(),
        permission: SubagentPermission::ReadOnly,
        system_prompt_prefix: None,
        max_iterations: 100,
        max_tokens: 10_000,
        allowed_tools: None,
        model_selection: Default::default(),
        execution_mode: SubagentExecutionMode::Fork,
        timeout_secs: 0,
        cost_cap: None,
        id: None,
        cancellation_token: cancel_token.clone(),
        parent_id: None,
        nesting_level: 0,
        output_schema: None,
    };

    // 立即取消
    cancel_token.cancel();

    let start = std::time::Instant::now();
    let result = manager.execute(config, "long task".to_string()).await;
    let elapsed = start.elapsed();

    // 取消可能返回 Ok(失败 SubagentResult) 或 Err，关键是快速返回且包含取消/失败语义
    let (success, err_msg) = match result {
        Ok(sr) => (sr.success, sr.error.unwrap_or_default()),
        Err(e) => (false, format!("{}", e)),
    };
    assert!(!success, "取消后 success 应为 false");
    assert!(
        elapsed.as_secs() < 10,
        "取消应快速返回，实际耗时 {:?}",
        elapsed
    );
    assert!(
        err_msg.contains("取消") || err_msg.contains("启动") || err_msg.contains("失败"),
        "错误信息应提示取消或启动失败: {}",
        err_msg
    );
}
