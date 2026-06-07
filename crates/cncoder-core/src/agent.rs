// =============================================================================
// CnCoder Core - Agent Loop 状态机
// =============================================================================
// Agent Loop 是 CnCoder 的核心执行引擎，采用有限状态机（FSM）设计。
//
// 设计理念：
//   借鉴 Claude Code 的六层架构和 Codex CLI 的 Harness 工程，CnCoder 的
//   Agent Loop 将 Agent 的执行过程建模为明确的状态转换，而非简单的
//   "推理-回答"循环。每个状态有明确的职责、前置条件和后续状态。
//
// 状态机图：
//                    ┌─────────────────────────────────┐
//                    │                                 │
//                    ▼                                 │
//   IDLE ──► BUILDING_PROMPT ──► INFERRING ──► DECIDING
//               ▲                     │              │
//               │                     │              ├──► RESPONDING ──► IDLE
//               │                     │              │
//               └─── EXECUTING ◄──────┘              └──► WAITING_APPROVAL
//                      │                                      │
//                      └──► COMPACTING ──► BUILDING_PROMPT    │
//                                                             ▼
//                    ERROR ◄── (任何状态)              EXECUTING / IDLE
//
// 状态说明：
//   IDLE             - 空闲，等待用户输入
//   BUILDING_PROMPT  - 构建推理提示词
//   INFERRING        - 模型推理中
//   DECIDING         - 解析模型输出，决定下一步动作
//   EXECUTING        - 执行工具调用
//   RESPONDING       - 返回结果给用户
//   WAITING_APPROVAL - 等待用户审批高风险操作
//   COMPACTING       - 压缩上下文
//   ERROR            - 错误处理
// =============================================================================

use crate::checkpoint::{CheckpointManager, CheckpointTrigger};
use crate::context::{ContextManager, TokenBudget};
use crate::error::{CoreError, CoreResult};
use crate::memory::MemoryManager;
use crate::subagent::SubagentManager;
use cncoder_models::provider::ModelProvider;
use cncoder_models::router::ModelRouter;
use cncoder_models::types::{
    ChatMessage, ChatRequest, ChatStreamChunk, EffortLevel, ExtendedThinkingConfig, ToolCall, ToolDefinition,
};
use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::types::ToolExecutionResult;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

// =============================================================================
// Agent 状态定义
// =============================================================================

/// Agent Loop 的九种状态
///
/// 每个状态代表 Agent 执行周期中的一个阶段。
/// 状态转换由 `AgentLoop` 的 `transition` 方法管理，
/// 确保只允许合法的状态转换。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AgentState {
    /// 空闲状态：Agent 刚启动或刚完成一个任务周期，等待用户输入
    Idle,

    /// Prompt 构建状态：正在组装即将发送给模型的上下文
    BuildingPrompt,

    /// 推理状态：模型正在处理 Prompt 并生成响应
    Inferring,

    /// 决策状态：解析模型输出，判断是工具调用还是直接回复
    Deciding,

    /// 执行状态：正在执行模型请求的工具调用
    Executing,

    /// 响应状态：将模型输出呈现给用户
    Responding,

    /// 等待审批状态：高风险操作需要用户确认
    WaitingApproval,

    /// 压缩状态：上下文 Token 超限，正在压缩对话历史
    Compacting,

    /// 错误状态：发生了需要处理的异常
    Error,
}

impl fmt::Display for AgentState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            AgentState::Idle => "空闲",
            AgentState::BuildingPrompt => "构建Prompt",
            AgentState::Inferring => "推理中",
            AgentState::Deciding => "决策中",
            AgentState::Executing => "执行中",
            AgentState::Responding => "响应中",
            AgentState::WaitingApproval => "等待审批",
            AgentState::Compacting => "压缩中",
            AgentState::Error => "错误",
        };
        write!(f, "{}", name)
    }
}

/// 判断给定状态是否为终止状态（不再需要继续处理）
impl AgentState {
    /// 是否为终止状态
    pub fn is_terminal(&self) -> bool {
        matches!(self, AgentState::Idle | AgentState::Error)
    }

    /// 是否为活跃状态（Agent 正在工作中）
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            AgentState::BuildingPrompt
                | AgentState::Inferring
                | AgentState::Deciding
                | AgentState::Executing
                | AgentState::Compacting
        )
    }

    /// 是否允许用户中断
    pub fn is_interruptible(&self) -> bool {
        matches!(
            self,
            AgentState::Inferring | AgentState::Executing | AgentState::WaitingApproval
        )
    }
}

// =============================================================================
// Agent 事件定义
// =============================================================================

/// 触发状态转换的事件
///
/// 事件可以由用户输入、模型响应、工具结果或系统条件触发。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentEvent {
    /// 用户发送了新消息
    UserMessage(String),

    /// Prompt 构建完成
    PromptBuilt,

    /// 模型推理完成，返回了响应内容
    InferenceComplete,

    /// 模型返回了工具调用请求
    ToolCallRequested,

    /// 工具执行完成
    ToolExecutionComplete,

    /// 模型返回了最终回复（无需工具调用）
    FinalResponse,

    /// 用户批准了操作
    UserApproved,

    /// 用户拒绝了操作
    UserRejected,

    /// 上下文需要压缩
    CompactionNeeded,

    /// 压缩完成
    CompactionComplete,

    /// 发生了错误
    ErrorOccurred(String),

    /// 用户请求中断
    UserInterrupt,

    /// 操作超时
    Timeout,

    /// 重置 Agent 到初始状态
    Reset,
}

// =============================================================================
// Agent 输出与流式事件
// =============================================================================

/// Agent 的输出类型
///
/// 表示 Agent 在一次执行循环中可能产生的输出。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentOutput {
    /// 文本回复：模型生成的最终文本回复
    Text(String),

    /// 工具调用请求：模型请求调用工具
    ToolCalls(Vec<ToolCall>),

    /// 工具执行结果：工具执行完成后的结果
    ToolResult {
        /// 工具调用 ID
        tool_call_id: String,
        /// 工具名称
        tool_name: String,
        /// 执行结果
        result: ToolExecutionResult,
    },

    /// 错误输出
    Error(String),
}

/// Agent 流式事件
///
/// 在 Agent 执行过程中，通过 mpsc channel 发送给外部消费者的事件。
/// 外部消费者（如 CLI、TUI、Server）可以据此实时展示 Agent 的执行状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentStreamEvent {
    /// 状态变更：Agent 进入新状态
    StateChanged {
        /// 旧状态
        from: AgentState,
        /// 新状态
        to: AgentState,
    },

    /// 流式 Token：模型推理时实时输出的文本片段
    Token(String),

    /// 扩展思考内容：模型在思考过程中产生的内容片段
    Thinking { content: String },

    /// 推理完成：模型返回完整响应
    InferenceComplete {
        /// 模型输出的文本内容
        content: String,
        /// 是否包含工具调用
        has_tool_calls: bool,
    },

    /// 工具调用开始
    ToolCallStarted {
        /// 工具调用 ID
        call_id: String,
        /// 工具名称
        tool_name: String,
        /// 工具参数
        arguments: String,
    },

    /// 工具调用结束
    ToolCallFinished {
        /// 工具调用 ID
        call_id: String,
        /// 工具名称
        tool_name: String,
        /// 是否成功
        success: bool,
        /// 执行耗时（毫秒）
        duration_ms: u64,
    },

    /// 上下文压缩
    CompactionPerformed {
        /// 压缩前消息数
        messages_before: usize,
        /// 压缩后消息数
        messages_after: usize,
    },

    /// 迭代进度
    IterationProgress {
        /// 当前迭代
        current: usize,
        /// 最大迭代
        max: usize,
    },

    /// Agent 执行完成
    Done {
        /// 最终输出
        output: AgentOutput,
    },

    /// 错误
    Error(String),
}

// =============================================================================
// Agent Loop 执行引擎
// =============================================================================

/// Agent Loop 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLoopConfig {
    /// 最大迭代次数（防止无限循环）
    pub max_iterations: usize,

    /// 每次推理的超时时间（秒）
    pub inference_timeout_secs: u64,

    /// 触发上下文压缩的 Token 阈值
    pub compaction_threshold: usize,

    /// 是否启用自动审批（低风险操作）
    pub auto_approve_low_risk: bool,

    /// 是否启用 Plan Mode（只读探索，不修改文件）
    pub plan_mode: bool,
}

impl Default for AgentLoopConfig {
    fn default() -> Self {
        Self {
            max_iterations: 100,
            inference_timeout_secs: 120,
            compaction_threshold: 150_000,
            auto_approve_low_risk: true,
            plan_mode: false,
        }
    }
}

/// Agent Loop 执行状态
///
/// 包含当前状态、迭代计数、错误信息等运行时信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLoopState {
    /// 当前状态
    pub state: AgentState,

    /// 当前迭代次数
    pub iteration: usize,

    /// 上一个状态（用于回滚）
    pub previous_state: Option<AgentState>,

    /// 错误信息（仅在 Error 状态时有值）
    pub error_message: Option<String>,

    /// 是否正在等待用户输入
    pub waiting_for_user: bool,
}

/// Agent Loop 执行引擎
///
/// 这是 CnCoder 的核心，负责管理 Agent 的状态转换和执行流程。
/// 通过集成 `ModelProvider` 和 `ToolExecutor`，驱动完整的 Agent 循环：
/// 接收用户消息 → 构建 Prompt → 调用模型 → 解析响应 →
/// 如果有工具调用则执行工具 → 循环直到模型返回最终回复。
///
/// # 架构
///
/// ```text
/// AgentLoop
///   ├── ModelProvider (Arc<dyn>)  → 模型推理
///   ├── ToolExecutor (Arc)        → 工具执行
///   ├── ContextManager            → 上下文管理
///   └── event_tx (mpsc::Sender)   → 流式事件输出
/// ```
///
/// # 使用示例
///
/// ```ignore
/// use std::sync::Arc;
/// use cncoder_core::agent::{AgentLoop, AgentLoopConfig, AgentStreamEvent};
/// use cncoder_models::provider::OpenAiProvider;
/// use cncoder_tools::executor::ToolExecutor;
///
/// let provider = Arc::new(OpenAiProvider::new(config)?);
/// let executor = Arc::new(ToolExecutor::new(registry, context));
/// let config = AgentLoopConfig::default();
///
/// let agent = AgentLoop::new(config, provider, executor);
///
/// // 启动 Agent，获取事件接收器
/// let event_rx = agent.subscribe();
///
/// // 在后台运行 Agent
/// let handle = tokio::spawn(async move {
///     agent.run("请帮我创建一个 Rust 项目".to_string()).await
/// });
///
/// // 消费流式事件
/// while let Ok(event) = event_rx.recv().await {
///     match event {
///         AgentStreamEvent::Token(token) => print!("{}", token),
///         AgentStreamEvent::Done { output } => println!("\n完成: {:?}", output),
///         _ => {}
///     }
/// }
/// ```
pub struct AgentLoop {
    /// 当前执行状态
    state: AgentLoopState,

    /// 配置
    config: AgentLoopConfig,

    /// 模型提供商
    provider: Arc<dyn ModelProvider>,

    /// 模型路由器（可选，如果设置则使用路由功能）
    router: Option<ModelRouter>,

    /// 工具执行器
    executor: Arc<ToolExecutor>,

    /// 上下文管理器
    context: ContextManager,

    /// 检查点管理器（可选，用于文件修改前自动创建检查点）
    checkpoint_manager: Option<CheckpointManager>,

    /// 子代理管理器（可选，用于通过 Task 工具启动子代理）
    subagent_manager: Option<Arc<SubagentManager>>,

    /// 流式事件发送端
    event_tx: mpsc::Sender<AgentStreamEvent>,

    /// 流式事件接收端（外部消费者通过 subscribe 获取）
    /// 使用 Option 包装，subscribe 时 take 出来，后续调用返回 None
    event_rx: Option<mpsc::Receiver<AgentStreamEvent>>,

    /// 对话历史（维护完整的消息序列，用于发送给模型）
    messages: Vec<ChatMessage>,

    /// 可用工具定义列表（用于发送给模型）
    tools: Vec<ToolDefinition>,

    /// 上一次推理的文本内容（供决策步骤使用）
    last_inference_content: Option<String>,

    /// 上一次推理的工具调用列表（供决策步骤使用）
    last_inference_tool_calls: Option<Vec<ToolCall>>,

    /// 上一次用户输入（供路由器使用）
    last_user_input: Option<String>,

    /// 扩展思考配置
    extended_thinking: ExtendedThinkingConfig,

    /// 长期记忆管理器（可选）
    memory: Option<MemoryManager>,
}

impl AgentLoop {
    /// 创建新的 Agent Loop 实例
    ///
    /// Agent 初始状态为 `Idle`，等待用户输入。
    ///
    /// # 参数
    /// - `config`: Agent 配置
    /// - `provider`: 模型提供商（通过 Arc 共享）
    /// - `executor`: 工具执行器（通过 Arc 共享）
    pub fn new(
        config: AgentLoopConfig,
        provider: Arc<dyn ModelProvider>,
        executor: Arc<ToolExecutor>,
    ) -> Self {
        let budget = TokenBudget::new(provider.context_window());
        let context = ContextManager::new(budget, config.compaction_threshold);

        // 创建事件 channel，缓冲区大小 256
        let (event_tx, event_rx) = mpsc::channel(256);

        // 从工具注册表导出工具定义
        let tools = executor
            .registry()
            .all()
            .iter()
            .map(|tool| ToolDefinition {
                tool_type: "function".to_string(),
                function: cncoder_models::types::FunctionDefinition {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    parameters: tool.parameters.clone(),
                },
            })
            .collect();

        info!("Agent Loop 初始化完成，配置: {:?}", config);

        Self {
            state: AgentLoopState {
                state: AgentState::Idle,
                iteration: 0,
                previous_state: None,
                error_message: None,
                waiting_for_user: true,
            },
            config,
            provider,
            router: None,
            executor,
            context,
            checkpoint_manager: None,
            subagent_manager: None,
            event_tx,
            event_rx: Some(event_rx),
            messages: Vec::new(),
            tools,
            last_inference_content: None,
            last_inference_tool_calls: None,
            last_user_input: None,
            extended_thinking: ExtendedThinkingConfig::default(),
            memory: None,
        }
    }

    /// 获取当前状态
    pub fn state(&self) -> AgentState {
        self.state.state
    }

    /// 获取当前迭代次数
    pub fn iteration(&self) -> usize {
        self.state.iteration
    }

    /// 获取配置引用
    pub fn config(&self) -> &AgentLoopConfig {
        &self.config
    }

    /// 获取错误信息
    pub fn error_message(&self) -> Option<&str> {
        self.state.error_message.as_deref()
    }

    /// 是否等待用户输入
    pub fn is_waiting_for_user(&self) -> bool {
        self.state.waiting_for_user
    }

    /// 获取事件接收器
    ///
    /// 调用此方法会取出内部的事件接收器，后续调用将返回 None。
    /// 外部消费者通过此接收器获取 Agent 的流式事件。
    pub fn subscribe(&mut self) -> Option<mpsc::Receiver<AgentStreamEvent>> {
        self.event_rx.take()
    }

    /// 获取对话历史引用
    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    /// 获取上下文管理器引用
    pub fn context(&self) -> &ContextManager {
        &self.context
    }

    /// 设置模型路由器
    ///
    /// 设置后，Agent Loop 在推理时会优先使用路由器选择模型。
    /// 如果路由器未设置或路由失败，则回退到默认的 provider。
    pub fn set_router(&mut self, router: ModelRouter) {
        info!("Agent Loop 已设置模型路由器，注册 {} 个提供商", router.provider_count());
        self.router = Some(router);
    }

    /// 获取路由器引用（如果存在）
    pub fn router(&self) -> Option<&ModelRouter> {
        self.router.as_ref()
    }

    /// 设置检查点管理器
    ///
    /// 设置后，Agent Loop 在执行文件修改工具前会自动创建检查点。
    pub fn set_checkpoint_manager(&mut self, manager: CheckpointManager) {
        info!(
            "Agent Loop 已设置检查点管理器，已有检查点: {}",
            manager.checkpoint_count()
        );
        self.checkpoint_manager = Some(manager);
    }

    /// 获取检查点管理器引用（如果存在）
    pub fn checkpoint_manager(&self) -> Option<&CheckpointManager> {
        self.checkpoint_manager.as_ref()
    }

    /// 设置子代理管理器
    ///
    /// 设置后，Agent Loop 可以通过 Task 工具启动子代理执行任务。
    pub fn set_subagent_manager(&mut self, manager: Arc<SubagentManager>) {
        info!("Agent Loop 已设置子代理管理器");
        self.subagent_manager = Some(manager);
    }

    /// 获取子代理管理器引用（如果存在）
    pub fn subagent_manager(&self) -> Option<&Arc<SubagentManager>> {
        self.subagent_manager.as_ref()
    }

    /// 切换扩展思考的启用状态
    pub fn toggle_thinking(&mut self) {
        self.extended_thinking.enabled = !self.extended_thinking.enabled;
    }

    /// 设置扩展思考的力度级别
    pub fn set_effort_level(&mut self, level: EffortLevel) {
        self.extended_thinking.effort_level = level;
    }

    /// 获取扩展思考的力度级别
    pub fn effort_level(&self) -> &EffortLevel {
        &self.extended_thinking.effort_level
    }

    /// 设置长期记忆管理器
    pub fn set_memory(&mut self, memory: MemoryManager) {
        info!("Agent Loop 已设置长期记忆管理器, 路径: {:?}", memory.memory_file_path());
        self.memory = Some(memory);
    }

    /// 获取长期记忆管理器引用
    pub fn memory(&self) -> Option<&MemoryManager> {
        self.memory.as_ref()
    }

    /// 获取检查点管理器可变引用（如果存在）
    pub fn checkpoint_manager_mut(&mut self) -> Option<&mut CheckpointManager> {
        self.checkpoint_manager.as_mut()
    }

    /// 判断工具是否为文件修改类工具
    ///
    /// 文件修改类工具在执行前需要自动创建检查点。
    fn is_file_modifying_tool(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "write_file"
                | "edit_file"
                | "create_file"
                | "delete_file"
                | "move_file"
                | "replace_in_file"
                | "insert_content"
                | "remove_content"
                | "apply_diff"
                | "apply_patch"
        )
    }

    /// 判断工具是否为命令执行类工具
    fn is_command_tool(tool_name: &str) -> bool {
        matches!(tool_name, "run_command" | "execute" | "shell" | "bash")
    }

    /// 从工具参数中提取受影响的文件路径
    fn extract_affected_files(tool_name: &str, args: &serde_json::Value) -> Vec<String> {
        match tool_name {
            "write_file" | "create_file" | "edit_file" | "replace_in_file"
            | "insert_content" | "remove_content" | "apply_diff" | "apply_patch" => {
                // 尝试从参数中提取 file_path 或 path
                args.get("file_path")
                    .or_else(|| args.get("path"))
                    .and_then(|v| v.as_str())
                    .map(|s| vec![s.to_string()])
                    .unwrap_or_default()
            }
            "delete_file" => args
                .get("file_path")
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .map(|s| vec![s.to_string()])
                .unwrap_or_default(),
            "move_file" => {
                let mut files = Vec::new();
                if let Some(src) = args
                    .get("source")
                    .or_else(|| args.get("src"))
                    .and_then(|v| v.as_str())
                {
                    files.push(src.to_string());
                }
                if let Some(dst) = args
                    .get("destination")
                    .or_else(|| args.get("dst"))
                    .and_then(|v| v.as_str())
                {
                    files.push(dst.to_string());
                }
                files
            }
            _ => Vec::new(),
        }
    }

    // =========================================================================
    // 核心 run 方法
    // =========================================================================

    /// 运行 Agent 循环
    ///
    /// 驱动完整的 Agent 执行流程：
    /// 1. 接收用户消息
    /// 2. 构建 Prompt
    /// 3. 调用模型推理
    /// 4. 解析响应
    /// 5. 如果有工具调用则执行工具，然后回到步骤 2
    /// 6. 直到模型返回最终回复
    ///
    /// 在执行过程中，通过内部的事件 channel 发送流式事件，
    /// 外部消费者可通过 `subscribe()` 获取的接收器消费这些事件。
    ///
    /// # 参数
    /// - `user_message`: 用户输入的消息文本
    ///
    /// # 返回
    /// Agent 的最终输出
    pub async fn run(mut self, user_message: String) -> CoreResult<AgentOutput> {
        info!("Agent Loop 开始运行，用户消息: {:?}", user_message);

        // 保存用户输入，供路由器使用
        self.last_user_input = Some(user_message.clone());

        // ── 步骤 1：接收用户消息，进入 BuildingPrompt ──
        self.handle_event(AgentEvent::UserMessage(user_message.clone()))
            .await?;

        // 将用户消息添加到对话历史
        self.messages.push(ChatMessage::user(user_message));

        // ── 主循环 ──
        loop {
            match self.state.state {
                AgentState::BuildingPrompt => {
                    self.emit_state_change(AgentState::BuildingPrompt);
                    self.step_build_prompt().await?;
                }

                AgentState::Inferring => {
                    self.emit_state_change(AgentState::Inferring);
                    self.step_infer().await?;
                }

                AgentState::Deciding => {
                    self.emit_state_change(AgentState::Deciding);
                    self.step_decide().await?;
                }

                AgentState::Executing => {
                    self.emit_state_change(AgentState::Executing);
                    self.step_execute().await?;
                }

                AgentState::Compacting => {
                    self.emit_state_change(AgentState::Compacting);
                    self.step_compact().await?;
                }

                AgentState::Responding => {
                    self.emit_state_change(AgentState::Responding);
                    // Responding 状态下自动转换到 Idle
                    self.handle_event(AgentEvent::FinalResponse).await?;
                    // 最终回复已在 step_decide 中提取
                    let final_text = self.extract_final_response();
                    let output = AgentOutput::Text(final_text);
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Done {
                            output: output.clone(),
                        })
                        .await;
                    return Ok(output);
                }

                AgentState::Error => {
                    let err_msg = self
                        .state
                        .error_message
                        .clone()
                        .unwrap_or_else(|| "未知错误".to_string());
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::Error(err_msg.clone()))
                        .await;
                    return Ok(AgentOutput::Error(err_msg));
                }

                AgentState::Idle => {
                    // 不应该在这里到达 Idle，如果到达则返回错误
                    return Err(CoreError::Internal(
                        "Agent Loop 在非预期状态下到达 Idle".to_string(),
                    ));
                }

                AgentState::WaitingApproval => {
                    // 等待审批状态：当前骨架实现中自动批准低风险操作
                    if self.config.auto_approve_low_risk {
                        self.handle_event(AgentEvent::UserApproved).await?;
                    } else {
                        // 暂时自动拒绝
                        self.handle_event(AgentEvent::UserRejected).await?;
                        let output = AgentOutput::Error("用户拒绝操作".to_string());
                        let _ = self
                            .event_tx
                            .send(AgentStreamEvent::Done {
                                output: output.clone(),
                            })
                            .await;
                        return Ok(output);
                    }
                }
            }
        }
    }

    // =========================================================================
    // 各步骤实现
    // =========================================================================

    /// 步骤：构建 Prompt
    ///
    /// 从上下文管理器构建发送给模型的消息列表，
    /// 检查是否需要压缩，然后推进到推理状态。
    async fn step_build_prompt(&mut self) -> CoreResult<()> {
        debug!("步骤: 构建 Prompt");

        // 检查是否需要上下文压缩（基于 Token 阈值）
        if self.context.needs_compaction() {
            self.handle_event(AgentEvent::CompactionNeeded).await?;
            return Ok(());
        }

        // 检查是否需要自动压缩（基于使用比率阈值，默认 92%）
        if self.context.should_auto_compact() {
            info!("上下文使用率达到 {:.1}%，触发自动压缩", self.context.usage_ratio() * 100.0);
            self.handle_event(AgentEvent::CompactionNeeded).await?;
            return Ok(());
        }

        // 如果有长期记忆，将记忆摘要注入系统提示词
        if let Some(ref memory) = self.memory {
            let summary = memory.memory_summary().await;
            if !summary.is_empty() {
                // 检查是否已有记忆注入（避免重复）
                let has_memory = self.messages.iter().any(|m| {
                    m.role == "system" && m.content.contains("[项目记忆]")
                });
                if !has_memory {
                    self.messages.insert(0, ChatMessage::system(&summary));
                    debug!("已注入长期记忆摘要到系统提示词");
                }
            }
        }

        // Prompt 构建完成，推进到推理状态
        self.handle_event(AgentEvent::PromptBuilt).await?;
        Ok(())
    }

    /// 步骤：调用模型推理
    ///
    /// 如果设置了路由器，使用路由器选择模型并推理；
    /// 否则使用默认的 provider 进行推理。
    async fn step_infer(&mut self) -> CoreResult<()> {
        debug!("步骤: 模型推理");

        // 判断是否使用路由器
        if let Some(ref router) = self.router {
            // 使用路由器推理
            // 先克隆用户输入，避免借用冲突
            let user_input_owned = self.last_user_input.clone().unwrap_or_default();

            // 构建推理请求
            let model = router.route(&user_input_owned)
                .map(|(_, m)| m)
                .unwrap_or_else(|_| self.provider.default_model().to_string());
            let mut request = ChatRequest::new(model, self.messages.clone());

            // 如果有可用工具且默认 provider 支持工具调用，则附加工具定义
            if !self.tools.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(self.tools.clone());
            }

            // 设置最大输出 Token
            request = request.with_max_tokens(self.provider.max_output_tokens());

            // 尝试路由流式推理
            let response_result = match self.try_route_stream_inference(&user_input_owned, request.clone()).await {
                Ok(result) => Ok(result),
                Err(_) => {
                    // 路由流式推理失败，回退到路由非流式推理
                    debug!("路由流式推理不可用，回退到路由非流式推理");
                    self.try_route_non_stream_inference(&user_input_owned, request).await
                }
            };

            match response_result {
                Ok((content, tool_calls)) => {
                    let assistant_msg = if tool_calls.is_empty() {
                        ChatMessage::assistant(&content)
                    } else {
                        ChatMessage::assistant_with_tools(&content, tool_calls.clone())
                    };
                    self.messages.push(assistant_msg);

                    self.last_inference_content = Some(content);
                    self.last_inference_tool_calls = Some(tool_calls);

                    self.handle_event(AgentEvent::InferenceComplete).await?;
                    Ok(())
                }
                Err(e) => {
                    // 路由推理失败，回退到默认 provider
                    warn!("路由推理失败: {}，回退到默认 provider", e);
                    self.step_infer_with_provider().await
                }
            }
        } else {
            // 使用默认 provider 推理
            self.step_infer_with_provider().await
        }
    }

    /// 使用默认 provider 进行推理
    async fn step_infer_with_provider(&mut self) -> CoreResult<()> {
        // 构建推理请求
        let model = self.provider.default_model().to_string();
        let mut request = ChatRequest::new(model, self.messages.clone());

        // 如果有可用工具且模型支持工具调用，则附加工具定义
        if !self.tools.is_empty() && self.provider.supports_tools() {
            request = request.with_tools(self.tools.clone());
        }

        // 设置最大输出 Token
        request = request.with_max_tokens(self.provider.max_output_tokens());

        // 如果启用了扩展思考且提供商支持，附加思考配置
        if self.extended_thinking.enabled && self.provider.supports_extended_thinking() {
            request = request.with_extended_thinking(self.extended_thinking.clone());
            debug!("已启用扩展思考, budget={:?}, level={:?}",
                self.extended_thinking.budget_tokens, self.extended_thinking.effort_level);
        }

        // 尝试流式推理
        let response_result = self.try_stream_inference(request.clone()).await;

        match response_result {
            Ok((content, tool_calls)) => {
                // 将助手响应添加到对话历史
                let assistant_msg = if tool_calls.is_empty() {
                    ChatMessage::assistant(&content)
                } else {
                    ChatMessage::assistant_with_tools(&content, tool_calls.clone())
                };
                self.messages.push(assistant_msg);

                // 保存推理结果，供决策步骤使用
                self.last_inference_content = Some(content);
                self.last_inference_tool_calls = Some(tool_calls);

                // 推理完成，推进到决策状态
                self.handle_event(AgentEvent::InferenceComplete).await?;
                Ok(())
            }
            Err(e) => {
                let err_msg = format!("模型推理失败: {}", e);
                error!("{}", err_msg);
                self.handle_event(AgentEvent::ErrorOccurred(err_msg.clone()))
                    .await?;
                Err(CoreError::ModelError(err_msg))
            }
        }
    }

    /// 步骤：决策
    ///
    /// 解析模型输出，判断是工具调用还是最终回复。
    async fn step_decide(&mut self) -> CoreResult<()> {
        debug!("步骤: 决策");

        let tool_calls = self
            .last_inference_tool_calls
            .take()
            .unwrap_or_default();
        let content = self
            .last_inference_content
            .take()
            .unwrap_or_default();

        if !tool_calls.is_empty() {
            // 模型请求工具调用
            // 发送推理完成事件（含工具调用标记）
            let _ = self
                .event_tx
                .send(AgentStreamEvent::InferenceComplete {
                    content,
                    has_tool_calls: true,
                })
                .await;

            // 检查是否需要审批（高风险工具）
            let needs_approval = tool_calls.iter().any(|tc| {
                self.executor
                    .registry()
                    .get(&tc.function.name)
                    .map(|t| t.requires_approval)
                    .unwrap_or(false)
            });

            if needs_approval && !self.config.auto_approve_low_risk {
                // 需要用户审批
                // 注：当前骨架实现中，直接进入执行状态
                // TODO: Phase 1 实现完整的审批流程
                self.handle_event(AgentEvent::ToolCallRequested).await?;
            } else {
                self.handle_event(AgentEvent::ToolCallRequested).await?;
            }
        } else {
            // 模型返回最终回复
            let _ = self
                .event_tx
                .send(AgentStreamEvent::InferenceComplete {
                    content: content.clone(),
                    has_tool_calls: false,
                })
                .await;

            self.handle_event(AgentEvent::FinalResponse).await?;
        }

        Ok(())
    }

    /// 步骤：执行工具调用
    ///
    /// 遍历模型返回的工具调用列表，逐个执行工具，
    /// 将结果作为 tool 角色消息添加到对话历史。
    /// 在执行文件修改类工具前，自动创建检查点。
    async fn step_execute(&mut self) -> CoreResult<()> {
        debug!("步骤: 执行工具");

        // 取出待执行的工具调用（在 step_decide 中已保存到 last_inference_tool_calls，
        // 但 step_decide 会 take 走。我们需要在 step_infer 中保存到 messages 中，
        // 然后从最后一条 assistant 消息中提取）
        let tool_calls: Vec<ToolCall> = self
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .and_then(|m| m.tool_calls.clone())
            .unwrap_or_default();

        if tool_calls.is_empty() {
            // 没有工具调用，直接完成
            self.handle_event(AgentEvent::ToolExecutionComplete).await?;
            return Ok(());
        }

        // 逐个执行工具
        for tc in &tool_calls {
            let tool_name = tc.function.name.clone();
            let call_id = tc.id.clone();

            // 发送工具调用开始事件
            let _ = self
                .event_tx
                .send(AgentStreamEvent::ToolCallStarted {
                    call_id: call_id.clone(),
                    tool_name: tool_name.clone(),
                    arguments: tc.function.arguments.clone(),
                })
                .await;

            // 解析工具参数
            let args: serde_json::Value =
                serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::json!({}));

            // 在执行文件修改类工具前，自动创建检查点
            if Self::is_file_modifying_tool(&tool_name) {
                if let Some(ref mut manager) = self.checkpoint_manager {
                    let affected_files = Self::extract_affected_files(&tool_name, &args);
                    let description = format!("执行工具 {} (修改前自动检查点)", tool_name);

                    // 将对话历史序列化为 JSON
                    let conversation_snapshot: Vec<serde_json::Value> = self
                        .messages
                        .iter()
                        .map(|m| serde_json::to_value(m).unwrap_or(serde_json::json!(null)))
                        .collect();

                    match manager
                        .create_checkpoint(
                            CheckpointTrigger::FileModified,
                            description,
                            affected_files,
                            &conversation_snapshot,
                        )
                        .await
                    {
                        Ok(cp_id) => {
                            debug!("文件修改前自动创建检查点: {}", cp_id);
                        }
                        Err(e) => {
                            warn!("创建检查点失败: {}，继续执行工具", e);
                        }
                    }
                }
            }

            // 命令执行类工具也创建检查点
            if Self::is_command_tool(&tool_name) {
                if let Some(ref mut manager) = self.checkpoint_manager {
                    let description = format!("执行命令 {} (执行前自动检查点)", tool_name);

                    let conversation_snapshot: Vec<serde_json::Value> = self
                        .messages
                        .iter()
                        .map(|m| serde_json::to_value(m).unwrap_or(serde_json::json!(null)))
                        .collect();

                    match manager
                        .create_checkpoint(
                            CheckpointTrigger::CommandExecuted,
                            description,
                            Vec::new(),
                            &conversation_snapshot,
                        )
                        .await
                    {
                        Ok(cp_id) => {
                            debug!("命令执行前自动创建检查点: {}", cp_id);
                        }
                        Err(e) => {
                            warn!("创建检查点失败: {}，继续执行工具", e);
                        }
                    }
                }
            }

            // 拦截 task 工具调用，委托给 SubagentManager
            let result = if tool_name == "task" {
                self.execute_task_tool(&args).await
            } else {
                self.executor.execute(&tool_name, &args).await
            };

            match result {
                Ok(exec_result) => {
                    // 发送工具调用完成事件
                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallFinished {
                            call_id: call_id.clone(),
                            tool_name: tool_name.clone(),
                            success: exec_result.success,
                            duration_ms: exec_result.duration_ms,
                        })
                        .await;

                    // 将工具结果作为 tool 角色消息添加到对话历史
                    let result_content = if exec_result.success {
                        exec_result.content.unwrap_or_default()
                    } else {
                        format!(
                            "工具执行失败: {}",
                            exec_result.error.unwrap_or_else(|| "未知错误".to_string())
                        )
                    };
                    self.messages
                        .push(ChatMessage::tool_result(&call_id, &result_content));
                }
                Err(e) => {
                    // 工具执行出错
                    let err_msg = format!("{}", e);
                    warn!("工具 '{}' 执行失败: {}", tool_name, err_msg);

                    let _ = self
                        .event_tx
                        .send(AgentStreamEvent::ToolCallFinished {
                            call_id: call_id.clone(),
                            tool_name: tool_name.clone(),
                            success: false,
                            duration_ms: 0,
                        })
                        .await;

                    // 将错误结果也作为 tool 消息添加，让模型知道执行失败
                    self.messages.push(ChatMessage::tool_result(
                        &call_id,
                        format!("工具执行错误: {}", err_msg),
                    ));
                }
            }
        }

        // 发送迭代进度
        let _ = self
            .event_tx
            .send(AgentStreamEvent::IterationProgress {
                current: self.state.iteration + 1,
                max: self.config.max_iterations,
            })
            .await;

        // 工具执行完成，回到 BuildingPrompt 继续循环
        self.handle_event(AgentEvent::ToolExecutionComplete).await?;
        Ok(())
    }

    /// 步骤：压缩上下文
    ///
    /// 当上下文 Token 超限时，压缩对话历史。
    async fn step_compact(&mut self) -> CoreResult<()> {
        debug!("步骤: 压缩上下文");

        let messages_before = self.messages.len();

        // 使用 auto_compact 方法，提取重要信息并压缩
        let (compressed, compaction_result) = self.context.auto_compact(&self.messages);
        self.messages = compressed;

        let messages_after = self.messages.len();

        // 如果有长期记忆管理器，将提取的重要信息保存
        if let Some(ref memory) = self.memory {
            if !compaction_result.saved_to_memory.is_empty() {
                match memory.add_decisions(compaction_result.saved_to_memory.clone()).await {
                    Ok(_) => {
                        info!("已保存 {} 条决策到长期记忆", compaction_result.saved_to_memory.len());
                    }
                    Err(e) => {
                        warn!("保存到长期记忆失败: {}", e);
                    }
                }
            }
        }

        let _ = self
            .event_tx
            .send(AgentStreamEvent::CompactionPerformed {
                messages_before,
                messages_after,
            })
            .await;

        // 压缩完成，回到 BuildingPrompt
        self.handle_event(AgentEvent::CompactionComplete).await?;
        Ok(())
    }

    // =========================================================================
    // 流式推理辅助方法
    // =========================================================================

    /// 尝试流式推理，如果模型不支持则回退到非流式
    ///
    /// 返回 (内容文本, 工具调用列表)
    async fn try_stream_inference(
        &mut self,
        request: ChatRequest,
    ) -> CoreResult<(String, Vec<ToolCall>)> {
        // 尝试流式推理
        match self.provider.chat_stream(request.clone()).await {
            Ok(stream) => {
                debug!("使用流式推理");
                self.collect_stream(stream).await
            }
            Err(_) => {
                // 流式不支持，回退到非流式
                debug!("流式推理不可用，回退到非流式");
                let response = self
                    .provider
                    .chat(request)
                    .await
                    .map_err(|e| CoreError::ModelError(format!("{}", e)))?;

                let choice = response
                    .choices
                    .into_iter()
                    .next()
                    .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

                let content = choice.message.content;
                let tool_calls = choice.message.tool_calls.unwrap_or_default();

                Ok((content, tool_calls))
            }
        }
    }

    /// 尝试路由流式推理
    ///
    /// 使用路由器选择模型并执行流式推理。
    async fn try_route_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> CoreResult<(String, Vec<ToolCall>)> {
        let router = self.router.as_ref()
            .ok_or_else(|| CoreError::Internal("路由器未设置".to_string()))?;

        match router.route_and_chat_stream(user_input, request).await {
            Ok(stream) => {
                debug!("使用路由流式推理");
                self.collect_stream(stream).await
            }
            Err(_) => {
                // 路由流式不可用，回退到路由非流式
                debug!("路由流式推理不可用，回退到路由非流式");
                self.try_route_non_stream_inference(user_input, ChatRequest::new(
                    self.provider.default_model(),
                    self.messages.clone(),
                )).await
            }
        }
    }

    /// 尝试路由非流式推理
    ///
    /// 使用路由器选择模型并执行非流式推理。
    async fn try_route_non_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> CoreResult<(String, Vec<ToolCall>)> {
        let router = self.router.as_ref()
            .ok_or_else(|| CoreError::Internal("路由器未设置".to_string()))?;

        let response = router
            .route_and_chat(user_input, request)
            .await
            .map_err(|e| CoreError::ModelError(format!("{}", e)))?;

        let choice = response
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

        let content = choice.message.content;
        let tool_calls = choice.message.tool_calls.unwrap_or_default();

        Ok((content, tool_calls))
    }

    /// 从流式响应中收集完整内容和工具调用
    async fn collect_stream(
        &mut self,
        mut stream: Box<
            dyn futures::Stream<Item = cncoder_models::error::ModelResult<ChatStreamChunk>>
                + Unpin
                + Send,
        >,
    ) -> CoreResult<(String, Vec<ToolCall>)> {
        let mut content = String::new();
        let mut tool_calls_map: std::collections::HashMap<u32, ToolCall> =
            std::collections::HashMap::new();

        while let Some(chunk_result) = stream.next().await {
            match chunk_result {
                Ok(chunk) => {
                    for choice in chunk.choices {
                        // 处理思考增量（扩展思考模式）
                        if let Some(thinking_delta) = choice.delta.thinking {
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Thinking {
                                    content: thinking_delta,
                                })
                                .await;
                        }

                        // 处理文本增量
                        if let Some(token) = choice.delta.content {
                            content.push_str(&token);
                            // 发送流式 Token 事件
                            let _ = self
                                .event_tx
                                .send(AgentStreamEvent::Token(token))
                                .await;
                        }

                        // 处理工具调用增量
                        if let Some(deltas) = choice.delta.tool_calls {
                            for delta in deltas {
                                let entry = tool_calls_map
                                    .entry(delta.index)
                                    .or_insert_with(|| ToolCall {
                                        id: String::new(),
                                        call_type: "function".to_string(),
                                        function: cncoder_models::types::FunctionCall {
                                            name: String::new(),
                                            arguments: String::new(),
                                        },
                                    });

                                if let Some(id) = delta.id {
                                    entry.id = id;
                                }
                                if let Some(name) = delta.name {
                                    entry.function.name = name;
                                }
                                if let Some(args) = delta.arguments {
                                    entry.function.arguments.push_str(&args);
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!("流式响应块错误: {}", e);
                    // 继续处理后续块，不中断
                }
            }
        }

        // 将工具调用按索引排序
        let mut tool_calls: Vec<ToolCall> = tool_calls_map.into_values().collect();
        tool_calls.sort_by_key(|tc| {
            // 按 id 中的数字排序（如果 id 格式为 "call_xxx"）
            tc.id.clone()
        });

        Ok((content, tool_calls))
    }

    // =========================================================================
    // 辅助方法
    // =========================================================================

    /// 发送状态变更事件
    fn emit_state_change(&self, new_state: AgentState) {
        if let Some(prev) = self.state.previous_state {
            let _ = self
                .event_tx
                .try_send(AgentStreamEvent::StateChanged {
                    from: prev,
                    to: new_state,
                });
        }
    }

    /// 提取最终回复文本
    fn extract_final_response(&self) -> String {
        // 从对话历史中查找最后一条 assistant 消息
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .map(|m| m.content.clone())
            .unwrap_or_default()
    }

    /// 执行 task 工具：启动子代理执行任务
    ///
    /// 拦截 task 工具调用，将任务委托给 SubagentManager 执行。
    /// 如果未设置 SubagentManager，回退到普通工具执行。
    async fn execute_task_tool(
        &self,
        args: &serde_json::Value,
    ) -> Result<cncoder_tools::types::ToolExecutionResult, cncoder_tools::error::ToolError> {
        use crate::subagent::{SubagentConfig, SubagentType};

        // 如果没有设置子代理管理器，回退到普通工具执行
        let manager = match self.subagent_manager {
            Some(ref m) => m,
            None => {
                // 回退到普通工具执行（使用占位实现）
                return self.executor.execute("task", args).await;
            }
        };

        // 解析参数
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let prompt = args
            .get("prompt")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let agent_type_str = args
            .get("agent_type")
            .and_then(|v| v.as_str())
            .unwrap_or("general");

        // 根据类型选择内置配置或创建自定义配置
        let config = match agent_type_str {
            "explore" => SubagentConfig {
                agent_type: SubagentType::Explore,
                name: "explore".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::ReadOnly,
                max_iterations: 10,
                max_tokens: 50_000,
                allowed_tools: Some(vec![
                    "read_file".to_string(),
                    "search_files".to_string(),
                    "search_content".to_string(),
                ]),
                ..Default::default()
            },
            "plan" => SubagentConfig {
                agent_type: SubagentType::Plan,
                name: "plan".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::ReadOnly,
                max_iterations: 15,
                max_tokens: 80_000,
                allowed_tools: Some(vec![
                    "read_file".to_string(),
                    "search_files".to_string(),
                    "search_content".to_string(),
                ]),
                ..Default::default()
            },
            _ => SubagentConfig {
                agent_type: SubagentType::General,
                name: "general".to_string(),
                description: description.to_string(),
                permission: crate::subagent::SubagentPermission::FullAccess,
                max_iterations: 20,
                max_tokens: 100_000,
                ..Default::default()
            },
        };

        info!("通过 task 工具启动子代理 [type={}]: {}", agent_type_str, description);

        // 执行子代理
        match manager.execute(config, prompt.to_string()).await {
            Ok(result) => {
                if result.success {
                    Ok(cncoder_tools::types::ToolExecutionResult::success(
                        "task",
                        result.output,
                    ))
                } else {
                    Ok(cncoder_tools::types::ToolExecutionResult::failure(
                        "task",
                        result.error.unwrap_or_else(|| "子代理执行失败".to_string()),
                    ))
                }
            }
            Err(e) => Ok(cncoder_tools::types::ToolExecutionResult::failure(
                "task",
                format!("子代理执行错误: {}", e),
            )),
        }
    }

    // =========================================================================
    // 状态转换核心方法
    // =========================================================================

    /// 处理事件并执行状态转换
    ///
    /// 这是 Agent Loop 的核心方法。根据当前状态和传入事件，
    /// 决定下一个状态并执行相应的操作。
    ///
    /// # 参数
    /// - `event`: 触发状态转换的事件
    ///
    /// # 返回
    /// - `Ok(AgentState)`: 转换后的新状态
    /// - `Err(CoreError)`: 状态转换失败
    pub async fn handle_event(&mut self, event: AgentEvent) -> CoreResult<AgentState> {
        debug!(
            "状态转换: {:?} + {:?} → ?",
            self.state.state, event
        );

        // 检查迭代次数限制
        if self.state.iteration >= self.config.max_iterations
            && !self.state.state.is_terminal()
        {
            warn!("达到最大迭代次数限制: {}", self.config.max_iterations);
            self.transition_to(AgentState::Error, Some("达到最大迭代次数".to_string()));
            return Ok(AgentState::Error);
        }

        let new_state = match (self.state.state, &event) {
            // ── IDLE 状态转换 ──
            (AgentState::Idle, AgentEvent::UserMessage(_)) => {
                self.state.waiting_for_user = false;
                AgentState::BuildingPrompt
            }
            (AgentState::Idle, AgentEvent::Reset) => {
                self.reset();
                AgentState::Idle
            }

            // ── BUILDING_PROMPT 状态转换 ──
            (AgentState::BuildingPrompt, AgentEvent::PromptBuilt) => AgentState::Inferring,
            (AgentState::BuildingPrompt, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── INFERRING 状态转换 ──
            (AgentState::Inferring, AgentEvent::InferenceComplete) => AgentState::Deciding,
            (AgentState::Inferring, AgentEvent::Timeout) => {
                self.state.error_message = Some("推理超时".to_string());
                AgentState::Error
            }
            (AgentState::Inferring, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }
            (AgentState::Inferring, AgentEvent::UserInterrupt) => {
                info!("用户中断推理");
                AgentState::Idle
            }

            // ── DECIDING 状态转换 ──
            (AgentState::Deciding, AgentEvent::ToolCallRequested) => AgentState::Executing,
            (AgentState::Deciding, AgentEvent::FinalResponse) => AgentState::Responding,
            (AgentState::Deciding, AgentEvent::CompactionNeeded) => AgentState::Compacting,
            (AgentState::Deciding, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── EXECUTING 状态转换 ──
            (AgentState::Executing, AgentEvent::ToolExecutionComplete) => {
                self.state.iteration += 1;
                AgentState::BuildingPrompt
            }
            (AgentState::Executing, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── RESPONDING 状态转换 ──
            (AgentState::Responding, AgentEvent::UserMessage(_)) => {
                self.state.waiting_for_user = false;
                AgentState::BuildingPrompt
            }
            (AgentState::Responding, AgentEvent::FinalResponse) => {
                self.state.waiting_for_user = true;
                AgentState::Idle
            }
            (AgentState::Responding, _) => {
                self.state.waiting_for_user = true;
                AgentState::Idle
            }

            // ── WAITING_APPROVAL 状态转换 ──
            (AgentState::WaitingApproval, AgentEvent::UserApproved) => AgentState::Executing,
            (AgentState::WaitingApproval, AgentEvent::UserRejected) => {
                info!("用户拒绝操作，回到空闲状态");
                AgentState::Idle
            }
            (AgentState::WaitingApproval, AgentEvent::Timeout) => {
                info!("等待审批超时，自动拒绝");
                AgentState::Idle
            }

            // ── COMPACTING 状态转换 ──
            (AgentState::Compacting, AgentEvent::CompactionComplete) => {
                AgentState::BuildingPrompt
            }
            (AgentState::Compacting, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }

            // ── ERROR 状态转换 ──
            (AgentState::Error, AgentEvent::Reset) => {
                self.reset();
                AgentState::Idle
            }
            (AgentState::Error, AgentEvent::UserMessage(_)) => {
                // 从错误中恢复，继续处理用户消息
                self.state.error_message = None;
                AgentState::BuildingPrompt
            }

            // ── 全局事件处理 ──
            (_, AgentEvent::ErrorOccurred(msg)) => {
                self.state.error_message = Some(msg.clone());
                AgentState::Error
            }
            (_, AgentEvent::UserInterrupt) if self.state.state.is_interruptible() => {
                info!("用户中断当前操作");
                AgentState::Idle
            }

            // ── 非法状态转换 ──
            (from, _event) => {
                return Err(CoreError::InvalidStateTransition {
                    from,
                    to: self.state.state,
                });
            }
        };

        // 执行状态转换
        self.transition_to(new_state, None);
        Ok(new_state)
    }

    // =========================================================================
    // 内部辅助方法
    // =========================================================================

    /// 执行状态转换
    fn transition_to(&mut self, new_state: AgentState, error_msg: Option<String>) {
        debug!(
            "状态转换: {:?} → {:?} (迭代: {})",
            self.state.state, new_state, self.state.iteration
        );

        self.state.previous_state = Some(self.state.state);
        self.state.state = new_state;

        if let Some(msg) = error_msg {
            self.state.error_message = Some(msg);
        }

        // 进入新状态时的处理
        match new_state {
            AgentState::Idle => {
                self.state.waiting_for_user = true;
            }
            AgentState::Error => {
                warn!("Agent 进入错误状态: {:?}", self.state.error_message);
            }
            _ => {}
        }
    }

    /// 重置 Agent 到初始状态
    fn reset(&mut self) {
        info!("重置 Agent Loop");
        self.state = AgentLoopState {
            state: AgentState::Idle,
            iteration: 0,
            previous_state: None,
            error_message: None,
            waiting_for_user: true,
        };
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use cncoder_models::error::ModelResult;
    use cncoder_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use cncoder_models::types::{
        ChatMessage, ChatRequest, ChatResponse, Choice, FunctionCall, ToolCall, Usage,
    };
    use cncoder_tools::executor::ToolExecutor;
    use cncoder_tools::registry::ToolRegistry;
    use cncoder_tools::types::ToolContext;

    /// 测试用的 Mock 模型提供商
    struct MockProvider {
        config: ProviderConfig,
        response: Option<ChatResponse>,
    }

    impl MockProvider {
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
                .ok_or_else(|| cncoder_models::error::ModelError::ApiError("无响应".to_string()))
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    /// 创建测试用的 AgentLoop
    fn create_test_agent(provider: MockProvider) -> AgentLoop {
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let config = AgentLoopConfig::default();
        AgentLoop::new(config, Arc::new(provider), executor)
    }

    /// 测试 Agent 初始状态
    #[test]
    fn test_initial_state() {
        let provider = MockProvider::new_with_text_response("你好");
        let agent = create_test_agent(provider);
        assert_eq!(agent.state(), AgentState::Idle);
        assert_eq!(agent.iteration(), 0);
        assert!(agent.is_waiting_for_user());
    }

    /// 测试正常的状态转换流程：Idle → BuildingPrompt → Inferring → Deciding → Responding
    #[tokio::test]
    async fn test_normal_flow() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 用户发送消息
        let state = agent
            .handle_event(AgentEvent::UserMessage("Hello".to_string()))
            .await
            .unwrap();
        assert_eq!(state, AgentState::BuildingPrompt);

        // Prompt 构建完成
        let state = agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        assert_eq!(state, AgentState::Inferring);

        // 推理完成
        let state = agent
            .handle_event(AgentEvent::InferenceComplete)
            .await
            .unwrap();
        assert_eq!(state, AgentState::Deciding);

        // 模型返回最终回复
        let state = agent.handle_event(AgentEvent::FinalResponse).await.unwrap();
        assert_eq!(state, AgentState::Responding);
    }

    /// 测试带工具调用的流程：Deciding → Executing → BuildingPrompt → ...
    #[tokio::test]
    async fn test_tool_call_flow() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 快速推进到 Deciding
        agent
            .handle_event(AgentEvent::UserMessage("test".to_string()))
            .await
            .unwrap();
        agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        agent
            .handle_event(AgentEvent::InferenceComplete)
            .await
            .unwrap();

        // 模型请求工具调用
        let state = agent
            .handle_event(AgentEvent::ToolCallRequested)
            .await
            .unwrap();
        assert_eq!(state, AgentState::Executing);

        // 工具执行完成 → 回到 BuildingPrompt
        let state = agent
            .handle_event(AgentEvent::ToolExecutionComplete)
            .await
            .unwrap();
        assert_eq!(state, AgentState::BuildingPrompt);
        assert_eq!(agent.iteration(), 1);
    }

    /// 测试错误处理
    #[tokio::test]
    async fn test_error_handling() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 进入 BuildingPrompt
        agent
            .handle_event(AgentEvent::UserMessage("test".to_string()))
            .await
            .unwrap();

        // 触发错误
        let state = agent
            .handle_event(AgentEvent::ErrorOccurred("测试错误".to_string()))
            .await
            .unwrap();
        assert_eq!(state, AgentState::Error);
        assert_eq!(agent.error_message(), Some("测试错误"));

        // 从错误恢复
        let state = agent
            .handle_event(AgentEvent::UserMessage("retry".to_string()))
            .await
            .unwrap();
        assert_eq!(state, AgentState::BuildingPrompt);
        assert_eq!(agent.error_message(), None);
    }

    /// 测试非法状态转换
    #[tokio::test]
    async fn test_invalid_transition() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 在 Idle 状态下直接发送 PromptBuilt（非法）
        let result = agent.handle_event(AgentEvent::PromptBuilt).await;
        assert!(result.is_err());
    }

    /// 测试最大迭代次数限制
    #[tokio::test]
    async fn test_max_iterations() {
        let config = AgentLoopConfig {
            max_iterations: 3,
            ..Default::default()
        };
        let provider = MockProvider::new_with_text_response("你好");
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let mut agent = AgentLoop::new(config, Arc::new(provider), executor);

        // 初始 UserMessage 进入 BuildingPrompt
        agent
            .handle_event(AgentEvent::UserMessage("test".to_string()))
            .await
            .unwrap();

        // 模拟 3 次工具调用循环
        // 每次循环: BuildingPrompt → Inferring → Deciding → Executing → BuildingPrompt
        for _ in 0..3 {
            agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
            agent
                .handle_event(AgentEvent::InferenceComplete)
                .await
                .unwrap();
            agent
                .handle_event(AgentEvent::ToolCallRequested)
                .await
                .unwrap();
            agent
                .handle_event(AgentEvent::ToolExecutionComplete)
                .await
                .unwrap();
            // ToolExecutionComplete 后状态回到 BuildingPrompt，iteration +1
        }

        // 3 次循环后 iteration=3，下一次 PromptBuilt 检查应触发迭代限制
        let state = agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        assert_eq!(state, AgentState::Error);
    }

    /// 测试用户中断
    #[tokio::test]
    async fn test_user_interrupt() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        agent
            .handle_event(AgentEvent::UserMessage("test".to_string()))
            .await
            .unwrap();
        agent.handle_event(AgentEvent::PromptBuilt).await.unwrap();
        assert_eq!(agent.state(), AgentState::Inferring);

        // 在推理中中断
        let state = agent
            .handle_event(AgentEvent::UserInterrupt)
            .await
            .unwrap();
        assert_eq!(state, AgentState::Idle);
    }

    /// 测试等待审批流程
    #[tokio::test]
    async fn test_approval_flow() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);
        // 手动设置等待审批状态
        agent.state.state = AgentState::WaitingApproval;

        // 用户批准
        let state = agent
            .handle_event(AgentEvent::UserApproved)
            .await
            .unwrap();
        assert_eq!(state, AgentState::Executing);
    }

    /// 测试 run 方法：纯文本回复
    #[tokio::test]
    async fn test_run_text_response() {
        let provider = MockProvider::new_with_text_response("你好！我是 CnCoder。");
        let mut agent = create_test_agent(provider);

        // 获取事件接收器
        let mut event_rx = agent.subscribe().unwrap();

        // 运行 Agent
        let handle = tokio::spawn(async move { agent.run("你好".to_string()).await });

        // 收集事件
        let mut tokens = Vec::new();
        let mut done = false;
        while let Some(event) = event_rx.recv().await {
            match event {
                AgentStreamEvent::Token(t) => tokens.push(t),
                AgentStreamEvent::Done { .. } => {
                    done = true;
                    break;
                }
                _ => {}
            }
        }

        let result = handle.await.unwrap().unwrap();
        assert!(done);

        // 验证输出
        match result {
            AgentOutput::Text(text) => {
                assert!(text.contains("CnCoder"));
            }
            _ => panic!("期望 Text 输出，实际: {:?}", result),
        }
    }

    /// 测试 run 方法：工具调用后最终回复
    #[tokio::test]
    async fn test_run_tool_call_then_response() {
        // 第一次返回工具调用，第二次返回文本回复
        // 由于 MockProvider 只能返回固定响应，这里用两次调用的方式测试状态机
        let provider = MockProvider::new_with_tool_call(
            "read_file",
            r#"{"file_path": "/test.txt"}"#,
        );
        let mut agent = create_test_agent(provider);

        let event_rx = agent.subscribe().unwrap();

        // 运行 Agent（会执行工具调用，然后再次推理）
        // 由于 Mock 总是返回工具调用，Agent 会循环直到达到迭代限制
        // 这里只验证流程能正常启动
        let _handle = tokio::spawn(async move { agent.run("读取文件".to_string()).await });

        // 不等待完成，只验证事件通道正常工作
        drop(event_rx);
    }

    /// 测试 subscribe 方法
    #[test]
    fn test_subscribe() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 第一次调用应返回 Some
        let rx = agent.subscribe();
        assert!(rx.is_some());

        // 第二次调用应返回 None（receiver 只能被取出一次）
        let rx2 = agent.subscribe();
        assert!(rx2.is_none());
    }

    /// 测试 AgentOutput 序列化
    #[test]
    fn test_agent_output_serialization() {
        let output = AgentOutput::Text("你好".to_string());
        let json = serde_json::to_string(&output).unwrap();
        assert!(json.contains("Text"));

        let output = AgentOutput::Error("出错了".to_string());
        let json = serde_json::to_string(&output).unwrap();
        assert!(json.contains("Error"));
    }

    /// 测试 AgentStreamEvent 序列化
    #[test]
    fn test_agent_stream_event_serialization() {
        let event = AgentStreamEvent::Token("你好".to_string());
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Token"));

        let event = AgentStreamEvent::StateChanged {
            from: AgentState::Idle,
            to: AgentState::BuildingPrompt,
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("StateChanged"));
    }

    /// 测试扩展思考配置
    #[test]
    fn test_extended_thinking_config() {
        let provider = MockProvider::new_with_text_response("你好");
        let mut agent = create_test_agent(provider);

        // 默认未启用
        assert_eq!(agent.effort_level(), &EffortLevel::Medium);

        // 切换启用
        agent.toggle_thinking();
        assert!(agent.extended_thinking.enabled);

        // 设置级别
        agent.set_effort_level(EffortLevel::High);
        assert_eq!(agent.effort_level(), &EffortLevel::High);
    }

    /// 测试 Thinking 事件序列化
    #[test]
    fn test_thinking_event_serialization() {
        let event = AgentStreamEvent::Thinking {
            content: "让我分析一下...".to_string(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Thinking"));
        assert!(json.contains("让我分析一下"));
    }
}
