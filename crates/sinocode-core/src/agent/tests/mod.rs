// =============================================================================
// SinoCode Core - Agent Loop: 单元测试（公共夹具）
// =============================================================================

use super::*;
use sinocode_models::error::ModelResult;
use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
use sinocode_models::types::{
    ChatMessage, ChatRequest, ChatResponse, Choice, FunctionCall, FunctionDefinition, ToolCall,
    ToolDefinition, Usage,
};
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;

/// 测试用的 Mock 模型提供商
struct MockProvider {
    config: ProviderConfig,
    response: Option<ChatResponse>,
}

impl MockProvider {
    /// 创建无响应 Mock（仅用于不发起推理的纯函数测试，如工具 schema 归一化）
    fn new() -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
            response: None,
        }
    }

    /// 创建返回纯文本回复的 Mock
    fn new_with_text_response(text: &str) -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
            response: Some(ChatResponse {
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(text),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            }),
        }
    }

    /// 创建返回工具调用的 Mock
    fn new_with_tool_call(tool_name: &str, args: &str) -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
            response: Some(ChatResponse {
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant_with_tools(
                        "",
                        vec![ToolCall {
                            id: "call_1".to_string(),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: tool_name.to_string(),
                                arguments: args.to_string(),
                            },
                        }],
                    ),
                    finish_reason: "tool_calls".to_string(),
                }],
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            }),
        }
    }
}

#[async_trait::async_trait]
impl ModelProvider for MockProvider {
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        self.response
            .clone()
            .ok_or_else(|| sinocode_models::error::ModelError::ApiError("无响应".to_string()))
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

/// 按顺序返回多个响应的 Mock Provider（用于多轮交互测试，如 ask_user 暂停-恢复）
struct MockQueueProvider {
    config: ProviderConfig,
    responses: std::sync::Mutex<VecDeque<ChatResponse>>,
}

impl MockQueueProvider {
    fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
            responses: std::sync::Mutex::new(responses.into()),
        }
    }

    fn text_response(text: &str) -> ChatResponse {
        ChatResponse {
            id: "mock-id".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant(text),
                finish_reason: "stop".to_string(),
            }],
            usage: Usage {
                prompt_tokens: 10,
                completion_tokens: 20,
                total_tokens: 30,
                ..Default::default()
            },
            thinking: None,
        }
    }

    fn ask_user_response() -> ChatResponse {
        ChatResponse {
            id: "mock-id".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant_with_tools(
                    "",
                    vec![ToolCall {
                        id: "call_ask_1".to_string(),
                        call_type: "function".to_string(),
                        function: FunctionCall {
                            name: "ask_user".to_string(),
                            arguments: r#"{"question": "要继续推进，我需要更多信息：", "options": ["方案A", "方案B"]}"#
                                .to_string(),
                        },
                    }],
                ),
                finish_reason: "tool_calls".to_string(),
            }],
            usage: Usage {
                prompt_tokens: 10,
                completion_tokens: 20,
                total_tokens: 30,
                ..Default::default()
            },
            thinking: None,
        }
    }

    fn tool_call_response(tool_name: &str, args: &str) -> ChatResponse {
        ChatResponse {
            id: "mock-id".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant_with_tools(
                    "",
                    vec![ToolCall {
                        id: "call_tool_1".to_string(),
                        call_type: "function".to_string(),
                        function: FunctionCall {
                            name: tool_name.to_string(),
                            arguments: args.to_string(),
                        },
                    }],
                ),
                finish_reason: "tool_calls".to_string(),
            }],
            usage: Usage {
                prompt_tokens: 10,
                completion_tokens: 20,
                total_tokens: 30,
                ..Default::default()
            },
            thinking: None,
        }
    }
}

#[async_trait::async_trait]
impl ModelProvider for MockQueueProvider {
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        let mut guard = self
            .responses
            .lock()
            .map_err(|_| sinocode_models::error::ModelError::ApiError("锁失败".to_string()))?;
        guard
            .pop_front()
            .ok_or_else(|| sinocode_models::error::ModelError::ApiError("无响应".to_string()))
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

/// 创建测试用的 AgentLoop
fn create_test_agent<P: ModelProvider + Send + Sync + 'static>(provider: P) -> AgentLoop {
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let config = AgentLoopConfig::default();
    AgentLoop::new(config, Arc::new(provider), executor)
}

/// 构造一条含**多个** tool_call 的助手响应。
///
/// v1.0.417：用于把一轮推理驱动到 `step_execute` 的**并发**路径。
/// 单 tool_call 的 `tool_call_response` 只能触发串行分支（`execute_concurrent`
/// 对单个调用直接走 `execute`，事件发布路径与串行分支不同），无法覆盖
/// 「并发批次下的 EventBus 发布」这一本次补齐的目标。
fn multi_tool_call_response(calls: &[(&str, &str)]) -> ChatResponse {
    let tool_calls: Vec<ToolCall> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, args))| ToolCall {
            id: format!("call_multi_{}", i),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: name.to_string(),
                arguments: args.to_string(),
            },
        })
        .collect();
    ChatResponse {
        id: "mock-id".to_string(),
        model: "mock-model".to_string(),
        choices: vec![Choice {
            index: 0,
            message: ChatMessage::assistant_with_tools("", tool_calls),
            finish_reason: "tool_calls".to_string(),
        }],
        usage: Usage {
            prompt_tokens: 10,
            completion_tokens: 20,
            total_tokens: 30,
            ..Default::default()
        },
        thinking: None,
    }
}

// =======================================================================
// v1.0.422：Phase B —— 串/并行共享后处理的等价性回归测试
// =======================================================================

/// 构造一个只含单个 `read_file` 调用的 `ToolCall`（指向真实存在的文件）。
fn read_file_call(id: &str, file: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "read_file".to_string(),
            arguments: format!("{{\"file_path\":\"{}\"}}", file),
        },
    }
}

/// 收集某个 call_id 对应的全部 tool_result 内容。
fn tool_results_of(agent: &AgentLoop, call_id: &str) -> Vec<String> {
    agent
        .messages
        .iter()
        .filter(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some(call_id))
        .map(|m| m.content.as_text().to_string())
        .collect()
}

/// 共享后处理后的可观测状态快照——用于逐项比对两条路径的产出。
struct Snapshot {
    tool_results: Vec<String>,
    consecutive_tool_failures: u32,
    consecutive_failed_key: Option<String>,
    consecutive_failed_count: u32,
    recent_tool_signatures: Vec<String>,
    turn_executed_calls: HashMap<String, String>,
    turn_result_fingerprints: HashMap<String, String>,
    failed_approaches: Vec<String>,
    task_mutation_observed: bool,
    tool_token_stats: HashMap<String, (u64, u64)>,
    circuit_breaker_state: String,
    touched_files: Vec<String>,
}

impl Snapshot {
    fn capture(agent: &AgentLoop) -> Self {
        let session = agent.session_id.clone().unwrap_or_default();
        Snapshot {
            tool_results: tool_results_of(agent, "call_equiv_0"),
            consecutive_tool_failures: agent.state.consecutive_tool_failures,
            consecutive_failed_key: agent.state.consecutive_failed_key.clone(),
            consecutive_failed_count: agent.state.consecutive_failed_count,
            recent_tool_signatures: agent
                .state
                .recent_tool_signatures
                .iter()
                .cloned()
                .collect(),
            turn_executed_calls: agent.turn_executed_calls.clone(),
            turn_result_fingerprints: agent.turn_result_fingerprints.clone(),
            failed_approaches: agent.state.failed_approaches.clone(),
            task_mutation_observed: agent.task_mutation_observed,
            tool_token_stats: agent
                .state
                .per_tool_token_stats
                .iter()
                .map(|(k, v)| (k.clone(), (v.call_count, v.output_tokens)))
                .collect(),
            circuit_breaker_state: format!(
                "{:?}/{}",
                agent.state.circuit_breaker.state(),
                agent.state.circuit_breaker.failure_count()
            ),
            // G9 file_activity 是进程级全局注册表，按 session_id 归集
            touched_files: crate::file_activity::touched_files(&session),
        }
    }
}

// =======================================================================
// D2：语义级写工具重复失败熔断测试（对齐 Reasonix `repeat_failure_guard.go`）
// =======================================================================

/// 构造一个 edit_file 工具参数（new_string 可变化以验证「跨 new_string 判重」）
fn anchor_args(file_path: &str, old: &str, new: &str) -> serde_json::Value {
    serde_json::json!({
        "file_path": file_path,
        "old_string": old,
        "new_string": new,
    })
}

#[tokio::test]
async fn test_write_fuse_same_anchor_across_new_string() {
    let mut agent = create_test_agent(MockProvider::new());
    let args_a = anchor_args("src/main.rs", "fn old()", "A");
    let args_b = anchor_args("src/main.rs", "fn old()", "B");

    for _ in 0..2 {
        agent.record_write_failure("edit_file", &args_a, "some failure");
    }
    // 达到阈值后，即使 new_string 变化（同一 old_string 锚点）也应被拦截
    let block = agent.check_write_failure_fuse("edit_file", &args_b).await;
    assert!(
        block.is_some(),
        "同 old_string 跨 new_string 变体应被熔断拦截"
    );
    let msg = block.unwrap();
    assert!(
        msg.contains("loop guard"),
        "消息应含 loop guard 标记，实际: {}",
        msg
    );
}

#[tokio::test]
async fn test_write_fuse_below_threshold_not_blocked() {
    let mut agent = create_test_agent(MockProvider::new());
    agent.record_write_failure("edit_file", &anchor_args("a.rs", "old", "x"), "boom");
    // 仅 1 次失败 < 阈值(2)，不应拦截
    let block = agent
        .check_write_failure_fuse("edit_file", &anchor_args("a.rs", "old", "y"))
        .await;
    assert!(block.is_none(), "阈值未达不应拦截: {:?}", block);
}

#[tokio::test]
async fn test_write_fuse_class_change_resets_count() {
    let mut agent = create_test_agent(MockProvider::new());
    let args = anchor_args("a.rs", "old", "x");
    // 同一锚点两次错误分类 A
    agent.record_write_failure("edit_file", &args, "errA");
    agent.record_write_failure("edit_file", &args, "errA");
    let block = agent.check_write_failure_fuse("edit_file", &args).await;
    assert!(block.is_some());

    // 错误分类变化 → 序列重置，count 回到 1，不再拦截（非状态类）
    agent.record_write_failure("edit_file", &args, "errB");
    let block = agent.check_write_failure_fuse("edit_file", &args).await;
    assert!(block.is_none(), "错误分类变化应重置失败序列");
}

#[test]
fn test_write_fuse_anchor_error_classification() {
    assert_eq!(
        AgentLoop::edit_failure_class("edit_file", "old_string not found: xxx"),
        "old_string_not_found"
    );
    assert_eq!(
        AgentLoop::edit_failure_class("edit_file", "old_string is not unique"),
        "old_string_not_unique"
    );
    // 普通错误 → 原样首行，且不触发状态复核
    let cls = AgentLoop::edit_failure_class("edit_file", "permission denied");
    assert_eq!(cls, "permission denied");
    assert!(!AgentLoop::edit_failure_needs_recheck("edit_file", &cls));
    assert!(AgentLoop::edit_failure_needs_recheck(
        "edit_file",
        "old_string_not_found"
    ));
}

// =======================================================================
// S2：写工具「重复成功」熔断测试（对齐 Reasonix `repeatedSuccessBlock`）
// =======================================================================

fn write_args(path: &str) -> serde_json::Value {
    serde_json::json!({ "file_path": path, "content": "same" })
}

mod part1;
mod part2;
