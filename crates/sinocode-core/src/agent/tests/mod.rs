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

    /// 指定模型上下文窗口的 Mock（预算/压缩阈值口径回归用）
    fn with_context_window(window: usize) -> Self {
        let mut config = ProviderConfig::openai("mock-key");
        config.max_context_window = window;
        Self {
            config,
            response: None,
        }
    }

    /// 创建返回纯文本回复的 Mock
    fn new_with_text_response(text: &str) -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
            response: Some(ChatResponse {
                capture: Default::default(),
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(text),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    cache_fields_reported: true,
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            }),
        }
    }

    /// 创建「先思考、后正文」的 Mock（非流式回退路径的推理持久化回归用）
    fn new_with_thinking_response(text: &str, thinking: &str) -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
            response: Some(ChatResponse {
                capture: Default::default(),
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(text),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    cache_fields_reported: true,
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: Some(sinocode_models::types::ThinkingBlock {
                    thinking: thinking.to_string(),
                    token_count: None,
                    signature: Some("sig-test".to_string()),
                }),
            }),
        }
    }

    /// 创建返回工具调用的 Mock
    fn new_with_tool_call(tool_name: &str, args: &str) -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
            response: Some(ChatResponse {
                capture: Default::default(),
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
                    cache_fields_reported: true,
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

    fn supports_reasoning_effort(&self) -> bool {
        true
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
            capture: Default::default(),
            id: "mock-id".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant(text),
                finish_reason: "stop".to_string(),
            }],
            usage: Usage {
                cache_fields_reported: true,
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
            capture: Default::default(),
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
                cache_fields_reported: true,
                prompt_tokens: 10,
                completion_tokens: 20,
                total_tokens: 30,
                ..Default::default()
            },
            thinking: None,
        }
    }

    fn tool_call_response(tool_name: &str, args: &str) -> ChatResponse {
        Self::tool_call_response_with_id("call_tool_1", tool_name, args)
    }

    fn tool_call_response_with_id(call_id: &str, tool_name: &str, args: &str) -> ChatResponse {
        ChatResponse {
            capture: Default::default(),
            id: "mock-id".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant_with_tools(
                    "",
                    vec![ToolCall {
                        id: call_id.to_string(),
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
                cache_fields_reported: true,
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
pub(super) fn create_test_agent<P: ModelProvider + Send + Sync + 'static>(
    provider: P,
) -> AgentLoop {
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let config = AgentLoopConfig::default();
    AgentLoop::new(config, Arc::new(provider), executor)
}

/// 同模块外的测试只需要一个默认 mock agent，不必接触 MockProvider 的构造细节。
pub(super) fn create_default_test_agent() -> AgentLoop {
    create_test_agent(MockProvider::new())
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
        capture: Default::default(),
        id: "mock-id".to_string(),
        model: "mock-model".to_string(),
        choices: vec![Choice {
            index: 0,
            message: ChatMessage::assistant_with_tools("", tool_calls),
            finish_reason: "tool_calls".to_string(),
        }],
        usage: Usage {
            cache_fields_reported: true,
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

/// v1.0.565：后台批次完成时，聚合结果必须自行收口批次 store，
/// 不能依赖父轮次仍在运行并调用 `apply_async_completion`。
/// 这是「父进程结束会话 → 子代理结果无人回填」的根因回归。
#[tokio::test]
async fn batch_collector_finalizes_store_without_parent_loop() {
    let _guard = crate::test_batch_lock().await;
    struct NoopSink;
    impl crate::task::TaskEventSink for NoopSink {
        fn allocate_task_id(&self) -> Option<String> {
            Some("task-test".to_string())
        }
        fn emit_event(&self, _task_id: &str, _event: &crate::task::TaskEvent) -> bool {
            true
        }
    }

    let batch_id = "batch-finalizer-test";
    let call_id = "call-finalizer-test";
    sinocode_tools::tool_result_store::clear_batches();
    sinocode_tools::tool_result_store::register_batch(
        batch_id,
        call_id,
        vec![sinocode_tools::tool_result_store::BatchChild {
            id: "child-finalizer-1".to_string(),
            name: "review-1".to_string(),
            description: "验证聚合任务独立收口".to_string(),
        }],
    );

    let provider: Arc<dyn sinocode_models::provider::ModelProvider> = Arc::new(MockProvider::new());
    let executor = Arc::new(ToolExecutor::new(
        Arc::new(ToolRegistry::default()),
        ToolContext::default(),
    ));
    let manager = Arc::new(SubagentManager::new(provider, executor));
    let nodes = crate::agent::heuristics::SubagentTaskNodes::new(
        Arc::new(NoopSink),
        vec![None],
        vec![vec![]],
    );
    let configs = vec![(
        crate::subagent::SubagentConfig {
            name: "review-1".to_string(),
            ..crate::subagent::SubagentManager::builtin_configs()
                .into_iter()
                .find(|c| c.agent_type == crate::subagent::SubagentType::General)
                .expect("builtin general config")
        },
        "验证结果落库".to_string(),
    )];

    // 不持有 AgentLoop，也不调用 apply_async_completion：模拟父会话已结束。
    let outcome = crate::agent::heuristics::collect_subagent_batch_with_call_id(
        manager,
        None,
        configs,
        vec!["验证聚合任务独立收口".to_string()],
        Some(nodes),
        call_id.to_string(),
    )
    .await;

    let snapshot = sinocode_tools::tool_result_store::get_batch(batch_id).expect("批次应仍可查询");
    assert!(!snapshot.running, "聚合任务必须自行把批次收口");
    assert_eq!(
        snapshot.result.as_deref(),
        Some(outcome.model_text().as_str())
    );
    assert!(
        sinocode_tools::tool_result_store::get_result(call_id).is_some(),
        "聚合结果应按 tool_call_id 落库，供父会话重新进入时取回"
    );

    sinocode_tools::tool_result_store::clear_batches();
    sinocode_tools::tool_result_store::clear_results();
}

/// 2026-11-29：批次 future 被取消时，任务图节点必须被兜底写成 failed，
/// 否则任务图面板会永久显示 running(in-progress)。
#[test]
fn batch_cancel_finalizes_unfinished_task_nodes() {
    #[derive(Clone)]
    struct RecordingSink {
        events: Arc<std::sync::Mutex<Vec<(String, crate::task::TaskEvent)>>>,
    }
    impl crate::task::TaskEventSink for RecordingSink {
        fn allocate_task_id(&self) -> Option<String> {
            Some("task-finalize-test".to_string())
        }
        fn emit_event(&self, task_id: &str, event: &crate::task::TaskEvent) -> bool {
            self.events
                .lock()
                .unwrap()
                .push((task_id.to_string(), event.clone()));
            true
        }
    }

    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let nodes = crate::agent::heuristics::SubagentTaskNodes::new(
        Arc::new(RecordingSink {
            events: events.clone(),
        }),
        vec![
            Some("task-finalize-test".to_string()),
            Some("task-finalize-test-2".to_string()),
        ],
        vec![vec![], vec![]],
    );

    // 先正常收口第 0 个节点，再兜底：未收口的必须写 failed，已收口的不得重复写。
    nodes.emit_outcome(0, crate::task::TaskOutcome::completed());
    nodes.finalize_unfinished("批次被取消");

    let outcomes_of = || -> Vec<crate::task::TaskOutcome> {
        events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(_, e)| match e {
                crate::task::TaskEvent::Outcome { outcome } => Some(outcome.clone()),
                _ => None,
            })
            .collect()
    };
    let outcomes = outcomes_of();
    assert_eq!(outcomes.len(), 2, "两个节点都应有终态");
    assert_eq!(outcomes[0].status, crate::task::OutcomeStatus::Completed);
    assert_eq!(
        outcomes[1].status,
        crate::task::OutcomeStatus::Failed,
        "未收口节点必须兜底为 failed"
    );

    nodes.finalize_unfinished("批次被取消"); // 幂等
    assert_eq!(outcomes_of().len(), 2, "重复兜底不得再写 Outcome");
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
            recent_tool_signatures: agent.state.recent_tool_signatures.iter().cloned().collect(),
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
mod part3;
mod part4;
mod prompt_trajectory;
mod replay;

// =======================================================================
// Git 快照：分支/脏净/最近提交的采集与降级
// =======================================================================

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn git_snapshot_reports_branch_dirty_and_recent_commits() {
    if !git_available() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} 执行失败");
    };
    git(&["init"]);
    std::fs::write(root.join("tracked.txt"), "hello").unwrap();
    git(&["add", "tracked.txt"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-m",
        "feat: 初始提交",
    ]);
    // 一个未跟踪文件 → 快照应报告脏工作区
    std::fs::write(root.join("untracked.txt"), "x").unwrap();

    let snap = super::git_snapshot::collect_git_snapshot(root)
        .await
        .expect("git 仓库应产出快照");
    assert!(snap.contains("Git 快照"), "缺少段落标题: {snap}");
    assert!(snap.contains("分支: "), "缺少分支信息: {snap}");
    assert!(snap.contains("未跟踪"), "应报告未跟踪文件: {snap}");
    assert!(
        snap.contains("feat: 初始提交"),
        "应包含最近提交信息: {snap}"
    );
    // R2 回归（2026-11-27 空转会话）：快照必须是"非权威补充信息"，并明确禁止
    // 为核对快照而重复 git status。旧文案只写"可能已过时"，模型据此每轮都去
    // 执行一次 git status 核对，17:17–17:43 累计 73 次。
    assert!(
        snap.contains("非权威") || snap.contains("补充信息"),
        "快照必须自述为补充信息而非权威: {snap}"
    );
    assert!(
        snap.contains("以工具输出为准") || snap.contains("以工具实测为准"),
        "快照必须声明冲突时以工具实测为准: {snap}"
    );
    assert!(
        snap.contains("不要为了核对本快照而重复执行 git status"),
        "快照必须显式禁止为核对而重复 git status: {snap}"
    );
}

#[tokio::test]
async fn git_snapshot_none_outside_repo() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        super::git_snapshot::collect_git_snapshot(dir.path())
            .await
            .is_none(),
        "非 git 仓库应静默返回 None"
    );
}

// =======================================================================
// Plan Mode：只读白名单判定与提示词注入
// =======================================================================

fn plan_tc(name: &str) -> ToolCall {
    ToolCall {
        id: format!("call_{name}"),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: "{}".to_string(),
        },
    }
}

#[test]
fn test_plan_mode_readonly_batch_detection() {
    assert!(
        AgentLoop::plan_mode_batch_all_readonly(&[plan_tc("read_file"), plan_tc("search_files")]),
        "全只读批次应放行执行"
    );
    assert!(
        !AgentLoop::plan_mode_batch_all_readonly(&[plan_tc("read_file"), plan_tc("edit_file")]),
        "混入写操作时必须整批记录为计划步骤"
    );
    assert!(
        !AgentLoop::plan_mode_batch_all_readonly(&[plan_tc("run_command")]),
        "命令执行属变更类"
    );
    assert!(
        !AgentLoop::plan_mode_batch_all_readonly(&[]),
        "空批次不应判为只读"
    );
}

fn exit_plan_tc(id: &str, plan: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: "exit_plan_mode".to_string(),
            arguments: serde_json::json!({ "plan": plan }).to_string(),
        },
    }
}

#[test]
fn test_plan_approval_answer_is_fail_closed() {
    assert!(AgentLoop::plan_approval_from_answer("批准执行"));
    assert!(AgentLoop::plan_approval_from_answer("批准"));
    assert!(AgentLoop::plan_approval_from_answer("Approved"));
    assert!(!AgentLoop::plan_approval_from_answer("继续规划"));
    assert!(!AgentLoop::plan_approval_from_answer(
        "先别急，改一下第 2 步"
    ));
    assert!(!AgentLoop::plan_approval_from_answer(""));
}

#[tokio::test]
async fn test_exit_plan_mode_without_channel_keeps_plan_mode() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("计划"));
    agent.config.plan_mode = true;
    // 夹具默认带交互通道；显式置空模拟 headless / 子代理环境。
    agent.user_input_rx = None;
    assert!(agent.user_input_rx.is_none(), "应模拟无交互通道环境");

    let tc = exit_plan_tc("call_exit_no_channel", "1. 改 a.rs");
    agent
        .handle_exit_plan_mode(&tc, std::slice::from_ref(&tc))
        .await
        .unwrap();

    assert!(
        agent.config.plan_mode,
        "无交互确认通道时必须 fail-closed，保持计划模式"
    );
    assert!(
        agent.pending_exit_plan.is_none(),
        "未进入等待态时不应残留待结算标记"
    );
    let msg = agent
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_exit_no_channel"))
        .expect("应为 exit_plan_mode 写入 tool_result");
    assert!(
        msg.content.as_text().contains("计划模式保持开启"),
        "应把 fail-closed 原因回报给模型: {}",
        msg.content.as_text()
    );
}

#[tokio::test]
async fn test_exit_plan_mode_approval_exits_plan_mode() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("计划"));
    agent.config.plan_mode = true;
    let (_tx, rx) = tokio::sync::mpsc::channel::<String>(4);
    agent.user_input_rx = Some(rx);

    let tc = exit_plan_tc("call_exit_approve", "1. 改 a.rs");
    agent
        .handle_exit_plan_mode(&tc, std::slice::from_ref(&tc))
        .await
        .unwrap();

    assert!(
        matches!(agent.state.state, AgentState::WaitingApproval),
        "有交互通道时应进入等待确认态"
    );
    assert_eq!(
        agent.pending_user_input.as_deref(),
        Some("call_exit_approve")
    );
    assert!(agent.pending_exit_plan.is_some());

    assert!(agent.settle_exit_plan_answer("call_exit_approve", "批准执行"));
    assert!(!agent.config.plan_mode, "批准后应退出计划模式");
    assert!(agent.pending_exit_plan.is_none());
    let msg = agent
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_exit_approve"))
        .expect("tool_result 应被结算文案替换");
    assert!(
        msg.content.as_text().contains("计划已获批准"),
        "批准文案应写回 tool_result: {}",
        msg.content.as_text()
    );
}

#[tokio::test]
async fn test_exit_plan_mode_feedback_keeps_plan_mode() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("计划"));
    agent.config.plan_mode = true;
    let (_tx, rx) = tokio::sync::mpsc::channel::<String>(4);
    agent.user_input_rx = Some(rx);

    let tc = exit_plan_tc("call_exit_feedback", "1. 改 a.rs");
    agent
        .handle_exit_plan_mode(&tc, std::slice::from_ref(&tc))
        .await
        .unwrap();
    assert!(agent.settle_exit_plan_answer("call_exit_feedback", "继续规划：第 2 步先写测试"));

    assert!(agent.config.plan_mode, "非批准回答必须保持计划模式");
    let msg = agent
        .messages
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("call_exit_feedback"))
        .expect("tool_result 应被反馈文案替换");
    assert!(
        msg.content.as_text().contains("继续规划"),
        "反馈应写回 tool_result: {}",
        msg.content.as_text()
    );
}

#[tokio::test]
async fn test_build_prompt_injects_plan_mode_guidance() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("计划如下"));
    agent.config.plan_mode = true;
    agent
        .handle_event(AgentEvent::UserMessage("帮我重构缓存层".to_string()))
        .await
        .unwrap();
    agent.step_build_prompt().await.unwrap();

    let sys_prompt: String = agent
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.content.as_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        sys_prompt.contains("=== Plan Mode ==="),
        "计划模式下应注入模式说明，实际: {sys_prompt}"
    );
    assert!(
        sys_prompt.contains("recorded only as plan steps"),
        "应说明变更类操作不会落地"
    );

    // 非计划模式不得出现
    let mut plain = create_test_agent(MockProvider::new_with_text_response("好"));
    plain
        .handle_event(AgentEvent::UserMessage("你好".to_string()))
        .await
        .unwrap();
    plain.step_build_prompt().await.unwrap();
    let plain_sys: String = plain
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.content.as_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!plain_sys.contains("=== Plan Mode ==="));
}

/// GUI 宿主：提示词应说明 Markdown 渲染能力（表格/mermaid），CLI 不注入。
#[tokio::test]
async fn test_build_prompt_injects_gui_surface_guidance() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("好"));
    agent.config.gui_surface = true;
    agent
        .handle_event(AgentEvent::UserMessage("画一下架构".to_string()))
        .await
        .unwrap();
    agent.step_build_prompt().await.unwrap();

    let sys_prompt: String = agent
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.content.as_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        sys_prompt.contains("Rendering environment (desktop GUI)"),
        "GUI 宿主应注入呈现能力说明"
    );
    assert!(sys_prompt.contains("mermaid"), "应说明支持 mermaid 图");
    assert!(
        sys_prompt.contains("Markdown tables"),
        "应建议用 Markdown 表格"
    );

    // CLI（默认）不得出现
    let mut cli = create_test_agent(MockProvider::new_with_text_response("好"));
    cli.handle_event(AgentEvent::UserMessage("你好".to_string()))
        .await
        .unwrap();
    cli.step_build_prompt().await.unwrap();
    let cli_sys: String = cli
        .messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.content.as_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!cli_sys.contains("Rendering environment (desktop GUI)"));
}

// =============================================================================
// A1 任务图接线不变式：`AgentLoop::run` 的**任意**退出路径都必须产出任务终态。
//
// 背景：`run` 主体里有十余条提前退出（取消 / 总超时 / 无产出超时 / 卡死止损 /
// 低产出止损 / 推理失败 / Idle 兜底 / `?` 提前返回……）。若只在「正常收尾」和
// 「Error 状态」两处 emit，其余路径会留下永久 `Running` 的僵尸任务——而 GUI 与
// CLI REPL 都走 `AgentLoop::run`，一处漏点会被两条生产路径同时放大。
// 因此创建/收口被上提到最外层 `run`，本文件用记录型 sink 锁死该不变式。
// =============================================================================

/// 记录型 sink：把触发点发出的事件按顺序收进 `Vec`，供断言。
#[derive(Default)]
struct RecordingSink {
    next: std::sync::Mutex<u32>,
    events: std::sync::Mutex<Vec<(String, crate::task::TaskEvent)>>,
}

impl RecordingSink {
    fn snapshot(&self) -> Vec<(String, crate::task::TaskEvent)> {
        self.events.lock().unwrap().clone()
    }
}

impl crate::task::TaskEventSink for RecordingSink {
    fn allocate_task_id(&self) -> Option<String> {
        let mut guard = self.next.lock().unwrap();
        *guard += 1;
        Some(format!("task-{}", *guard))
    }

    fn emit_event(&self, task_id: &str, event: &crate::task::TaskEvent) -> bool {
        self.events
            .lock()
            .unwrap()
            .push((task_id.to_string(), event.clone()));
        true
    }
}

/// 取出唯一的终态事件（`Outcome`），断言其状态与预期一致。
fn assert_terminal_outcome(
    events: &[(String, crate::task::TaskEvent)],
    expected: crate::task::types::OutcomeStatus,
) {
    let outcomes: Vec<_> = events
        .iter()
        .filter_map(|(_, e)| match e {
            crate::task::TaskEvent::Outcome { outcome } => Some(outcome.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes.len(),
        1,
        "一次 run 必须且只能产出 1 个终态事件，实际 {} 个：{events:?}",
        outcomes.len()
    );
    assert_eq!(outcomes[0].status, expected, "终态类型不符合预期");
}

/// 正常完成：Created（初始 Running）+ Outcome(Completed)，且只有一次终态。
#[tokio::test]
async fn run_emits_created_and_completed_outcome() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("你好"));
    let sink = Arc::new(RecordingSink::default());
    agent.install_task_event_sink(sink.clone());

    let _ = agent.run("你好".to_string()).await;

    let events = sink.snapshot();
    assert!(
        matches!(
            events.first().map(|(_, e)| e),
            Some(crate::task::TaskEvent::Created { .. })
        ),
        "首个事件必须是 Created，实际：{events:?}"
    );
    assert_terminal_outcome(&events, crate::task::types::OutcomeStatus::Completed);
}

/// 取消退出（`run` 的早退路径之一）：仍必须产出终态，且标记为 Aborted。
///
/// 这条正是此前会漏收口的路径：取消分支直接 `return Ok(Error(..))`，
/// 不经过正常收尾，若收口散在主循环里就会留下僵尸任务。
#[tokio::test]
async fn cancelled_run_still_emits_aborted_outcome() {
    let mut agent = create_test_agent(MockProvider::new_with_text_response("你好"));
    let sink = Arc::new(RecordingSink::default());
    agent.install_task_event_sink(sink.clone());
    // 进入 run 前就置位取消：主循环的首个取消检查点会立刻早退。
    agent.cancellation_token().cancel();

    let _ = agent.run("你好".to_string()).await;

    let events = sink.snapshot();
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, crate::task::TaskEvent::Created { .. })),
        "取消路径也必须先有 Created：{events:?}"
    );
    assert_terminal_outcome(&events, crate::task::types::OutcomeStatus::Aborted);
}

/// 未注入 sink：零事件、零 panic（默认构件路径不受影响）。
#[tokio::test]
async fn run_without_sink_emits_nothing() {
    let agent = create_test_agent(MockProvider::new_with_text_response("你好"));
    // 不注入 sink：必须在 `run` 前断言（`run` 取走 self）
    assert!(
        agent.task_event_sink().is_none(),
        "未注入时 sink 必须保持 None"
    );
    let _ = agent.run("你好".to_string()).await;
}

/// P1.4 回归：模型切换预压阈值必须是 `min(全局阈值, 目标窗口 × 80%)`。
///
/// 原实现误写为 `current_est.min(target_capacity)`，80% 判据从未生效：只有
/// 水位超过整个窗口才会预压，切到小窗口模型时直接 400。
#[test]
fn model_switch_compaction_threshold_takes_min_of_global_and_window_ratio() {
    use super::AgentLoop;

    // 目标窗口 200K：80% = 160K；全局阈值 100K 更小 → 取 100K
    assert_eq!(
        AgentLoop::model_switch_compaction_threshold(100_000, 200_000),
        100_000
    );
    // 目标窗口 32K：80% = 25.6K；全局阈值 100K 更大 → 取窗口比例
    assert_eq!(
        AgentLoop::model_switch_compaction_threshold(100_000, 32_000),
        25_600
    );
    // 窗口为 0 的退化输入：阈值 0（由调用方 `current_est <= threshold` 早退兜住）
    assert_eq!(AgentLoop::model_switch_compaction_threshold(100_000, 0), 0);
}
