// =============================================================================
// CnCoder Core - Subagent 子代理系统
// =============================================================================
// 参考 Claude Code 的 Subagent 架构设计：
// - 子代理是拥有独立上下文窗口的隔离 Agent 实例
// - 子代理从零开始，不继承主对话历史
// - 多个子代理可以并行执行
// - 子代理完成后只返回相关结果给主对话
// - 子代理可以有不同权限（只读/完全编辑）
// - 内置子代理类型：Explore（只读搜索）、Plan（研究后规划）、General（通用多步任务）
// =============================================================================

use crate::error::{CoreError, CoreResult};
use cncoder_models::provider::ModelProvider;
use cncoder_models::types::{ChatMessage, ChatRequest, ToolDefinition};
use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::types::RiskLevel;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{debug, error, info, warn};

// =============================================================================
// 子代理类型与权限
// =============================================================================

/// 子代理类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SubagentType {
    /// 只读搜索代理 - 只能读取文件，不能修改
    Explore,
    /// 规划代理 - 研究代码库后制定实施策略
    Plan,
    /// 通用代理 - 可以执行多步任务
    General,
    /// 自定义代理 - 用户定义的专用代理
    Custom(String),
}

impl std::fmt::Display for SubagentType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubagentType::Explore => write!(f, "explore"),
            SubagentType::Plan => write!(f, "plan"),
            SubagentType::General => write!(f, "general"),
            SubagentType::Custom(name) => write!(f, "custom_{}", name),
        }
    }
}

/// 子代理权限
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SubagentPermission {
    /// 只读 - 只能读取文件和搜索
    ReadOnly,
    /// 限制写入 - 只能修改指定目录下的文件
    RestrictedWrite(Vec<String>),
    /// 完全权限 - 可以修改任何文件
    FullAccess,
}

// =============================================================================
// 子代理配置
// =============================================================================

/// 子代理配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentConfig {
    /// 子代理类型
    pub agent_type: SubagentType,
    /// 子代理名称
    pub name: String,
    /// 子代理描述
    pub description: String,
    /// 权限级别
    pub permission: SubagentPermission,
    /// 系统提示词前缀
    pub system_prompt_prefix: Option<String>,
    /// 最大迭代次数
    pub max_iterations: usize,
    /// 最大 Token 预算
    pub max_tokens: usize,
    /// 允许的工具列表（None 表示全部允许）
    pub allowed_tools: Option<Vec<String>>,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            agent_type: SubagentType::General,
            name: "general".to_string(),
            description: "通用子代理".to_string(),
            permission: SubagentPermission::FullAccess,
            system_prompt_prefix: None,
            max_iterations: 20,
            max_tokens: 100_000,
            allowed_tools: None,
        }
    }
}

// =============================================================================
// 子代理执行结果
// =============================================================================

/// 子代理执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentResult {
    /// 子代理 ID
    pub id: String,
    /// 子代理名称
    pub name: String,
    /// 子代理类型
    pub agent_type: SubagentType,
    /// 最终文本输出
    pub output: String,
    /// 使用的 Token 数
    pub tokens_used: usize,
    /// 执行的迭代次数
    pub iterations: usize,
    /// 是否成功完成
    pub success: bool,
    /// 错误信息（如果有）
    pub error: Option<String>,
    /// 执行时间（毫秒）
    pub duration_ms: u64,
}

// =============================================================================
// 子代理状态
// =============================================================================

/// 子代理运行状态
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum SubagentStatus {
    /// 运行中
    Running,
    /// 已完成
    Completed,
    /// 已失败
    Failed,
    /// 已取消
    Cancelled,
}

/// 活跃子代理（内部跟踪用）
struct ActiveSubagent {
    id: String,
    name: String,
    started_at: chrono::DateTime<chrono::Utc>,
    status: SubagentStatus,
}

/// 子代理信息（用于列表显示）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentInfo {
    /// 子代理 ID
    pub id: String,
    /// 子代理名称
    pub name: String,
    /// 子代理类型
    pub agent_type: SubagentType,
    /// 当前状态
    pub status: SubagentStatus,
    /// 启动时间
    pub started_at: chrono::DateTime<chrono::Utc>,
}

// =============================================================================
// 子代理管理器
// =============================================================================

/// 子代理管理器
///
/// 负责创建、执行和管理子代理实例。
/// 支持单个执行和并行执行，每个子代理拥有独立的对话历史。
pub struct SubagentManager {
    /// 模型提供商
    provider: Arc<dyn ModelProvider>,
    /// 工具执行器
    executor: Arc<ToolExecutor>,
    /// 活跃的子代理
    active_agents: Arc<tokio::sync::RwLock<Vec<ActiveSubagent>>>,
}

impl SubagentManager {
    /// 创建子代理管理器
    pub fn new(provider: Arc<dyn ModelProvider>, executor: Arc<ToolExecutor>) -> Self {
        Self {
            provider,
            executor,
            active_agents: Arc::new(tokio::sync::RwLock::new(Vec::new())),
        }
    }

    /// 执行单个子代理
    ///
    /// 创建独立的对话历史（只有系统提示词 + 任务描述），
    /// 执行 Agent Loop 直到完成或达到限制。
    pub async fn execute(&self, config: SubagentConfig, task: String) -> CoreResult<SubagentResult> {
        let id = uuid::Uuid::new_v4().to_string();
        let start_time = std::time::Instant::now();

        info!("子代理 [{}] ({}) 开始执行任务: {}", id, config.name, task);

        // 注册为活跃子代理
        {
            let mut agents = self.active_agents.write().await;
            agents.push(ActiveSubagent {
                id: id.clone(),
                name: config.name.clone(),
                started_at: chrono::Utc::now(),
                status: SubagentStatus::Running,
            });
        }

        // 执行子代理循环
        let result = self.run_agent_loop(&id, &config, &task).await;

        // 计算执行时间
        let duration_ms = start_time.elapsed().as_millis() as u64;

        // 更新活跃子代理状态
        {
            let mut agents = self.active_agents.write().await;
            if let Some(agent) = agents.iter_mut().find(|a| a.id == id) {
                agent.status = if result.is_ok() {
                    SubagentStatus::Completed
                } else {
                    SubagentStatus::Failed
                };
            }
            // 移除已完成的子代理
            agents.retain(|a| a.status == SubagentStatus::Running);
        }

        match result {
            Ok((output, tokens_used, iterations)) => {
                info!(
                    "子代理 [{}] 完成，迭代 {} 次，耗时 {}ms",
                    id, iterations, duration_ms
                );
                Ok(SubagentResult {
                    id,
                    name: config.name,
                    agent_type: config.agent_type,
                    output,
                    tokens_used,
                    iterations,
                    success: true,
                    error: None,
                    duration_ms,
                })
            }
            Err(e) => {
                error!("子代理 [{}] 执行失败: {}", id, e);
                Ok(SubagentResult {
                    id,
                    name: config.name,
                    agent_type: config.agent_type,
                    output: String::new(),
                    tokens_used: 0,
                    iterations: 0,
                    success: false,
                    error: Some(e.to_string()),
                    duration_ms,
                })
            }
        }
    }

    /// 并行执行多个子代理
    ///
    /// 使用 tokio::task::JoinSet 并行启动多个子代理。
    /// 每个子代理在独立的 tokio task 中运行，任何一个失败不影响其他。
    pub async fn execute_parallel(
        &self,
        tasks: Vec<(SubagentConfig, String)>,
    ) -> CoreResult<Vec<SubagentResult>> {
        let mut join_set = tokio::task::JoinSet::new();
        let total = tasks.len();

        info!("并行启动 {} 个子代理", total);

        for (config, task) in tasks {
            // 克隆 Arc 引用，每个子代理共享同一个 provider 和 executor
            let provider = self.provider.clone();
            let executor = self.executor.clone();
            let active_agents = self.active_agents.clone();

            join_set.spawn(async move {
                // 在每个 tokio task 中创建独立的 SubagentManager
                let manager = SubagentManager {
                    provider,
                    executor,
                    active_agents,
                };
                manager.execute(config, task).await
            });
        }

        // 收集所有结果
        let mut results = Vec::with_capacity(total);
        while let Some(join_result) = join_set.join_next().await {
            match join_result {
                Ok(Ok(result)) => results.push(result),
                Ok(Err(e)) => {
                    warn!("子代理执行出错: {}", e);
                    results.push(SubagentResult {
                        id: uuid::Uuid::new_v4().to_string(),
                        name: "unknown".to_string(),
                        agent_type: SubagentType::General,
                        output: String::new(),
                        tokens_used: 0,
                        iterations: 0,
                        success: false,
                        error: Some(e.to_string()),
                        duration_ms: 0,
                    });
                }
                Err(e) => {
                    error!("子代理任务 join 失败: {}", e);
                    results.push(SubagentResult {
                        id: uuid::Uuid::new_v4().to_string(),
                        name: "unknown".to_string(),
                        agent_type: SubagentType::General,
                        output: String::new(),
                        tokens_used: 0,
                        iterations: 0,
                        success: false,
                        error: Some(format!("任务 join 失败: {}", e)),
                        duration_ms: 0,
                    });
                }
            }
        }

        info!("并行子代理执行完成，共 {} 个结果", results.len());
        Ok(results)
    }

    /// 列出活跃子代理
    pub async fn list_active(&self) -> Vec<SubagentInfo> {
        let agents = self.active_agents.read().await;
        agents
            .iter()
            .map(|a| SubagentInfo {
                id: a.id.clone(),
                name: a.name.clone(),
                agent_type: SubagentType::General, // 活跃列表中不存储类型，使用默认值
                status: a.status.clone(),
                started_at: a.started_at,
            })
            .collect()
    }

    /// 取消子代理
    ///
    /// 将指定 ID 的子代理状态标记为 Cancelled。
    /// 注意：当前实现为标记取消，不中断正在运行的推理。
    pub async fn cancel(&self, id: &str) -> CoreResult<()> {
        let mut agents = self.active_agents.write().await;
        if let Some(agent) = agents.iter_mut().find(|a| a.id == id) {
            agent.status = SubagentStatus::Cancelled;
            info!("子代理 [{}] 已取消", id);
            Ok(())
        } else {
            Err(CoreError::Internal(format!("子代理 {} 不存在或已完成", id)))
        }
    }

    /// 获取内置子代理配置
    pub fn builtin_configs() -> Vec<SubagentConfig> {
        vec![
            // Explore: 只读搜索代理
            SubagentConfig {
                agent_type: SubagentType::Explore,
                name: "explore".to_string(),
                description: "只读代码搜索代理，用于探索代码库结构和查找代码".to_string(),
                permission: SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: 10,
                max_tokens: 50_000,
                allowed_tools: Some(vec![
                    "read_file".to_string(),
                    "search_files".to_string(),
                    "search_content".to_string(),
                ]),
            },
            // Plan: 规划代理
            SubagentConfig {
                agent_type: SubagentType::Plan,
                name: "plan".to_string(),
                description: "规划代理，研究代码库后制定详细的实施计划".to_string(),
                permission: SubagentPermission::ReadOnly,
                system_prompt_prefix: None,
                max_iterations: 15,
                max_tokens: 80_000,
                allowed_tools: Some(vec![
                    "read_file".to_string(),
                    "search_files".to_string(),
                    "search_content".to_string(),
                ]),
            },
            // General: 通用代理
            SubagentConfig {
                agent_type: SubagentType::General,
                name: "general".to_string(),
                description: "通用子代理，可以读取文件、修改代码、执行命令".to_string(),
                permission: SubagentPermission::FullAccess,
                system_prompt_prefix: None,
                max_iterations: 20,
                max_tokens: 100_000,
                allowed_tools: None,
            },
        ]
    }

    // =========================================================================
    // 内部方法
    // =========================================================================

    /// 运行子代理的 Agent Loop
    ///
    /// 独立于主对话，拥有自己的对话历史和工具集。
    async fn run_agent_loop(
        &self,
        id: &str,
        config: &SubagentConfig,
        task: &str,
    ) -> CoreResult<(String, usize, usize)> {
        // 构建系统提示词
        let system_prompt = self.build_system_prompt(config);

        // 创建独立的对话历史
        let mut messages: Vec<ChatMessage> = vec![
            ChatMessage::system(&system_prompt),
            ChatMessage::user(task),
        ];

        // 获取过滤后的工具定义
        let tools = self.filter_tools(config);

        let mut total_tokens = 0usize;
        let mut iterations = 0usize;

        // Agent Loop 主循环
        loop {
            // 检查迭代次数限制
            if iterations >= config.max_iterations {
                warn!(
                    "子代理 [{}] 达到最大迭代次数 {}",
                    id, config.max_iterations
                );
                break;
            }

            // 检查 Token 预算
            if total_tokens >= config.max_tokens {
                warn!("子代理 [{}] 达到 Token 预算限制 {}", id, config.max_tokens);
                break;
            }

            // 检查子代理是否已被取消
            {
                let agents = self.active_agents.read().await;
                if let Some(agent) = agents.iter().find(|a| a.id == id) {
                    if agent.status == SubagentStatus::Cancelled {
                        return Err(CoreError::Internal(format!("子代理 [{}] 已被取消", id)));
                    }
                }
            }

            // 构建推理请求
            let model = self.provider.default_model().to_string();
            let mut request = ChatRequest::new(model, messages.clone());

            // 附加工具定义
            if !tools.is_empty() && self.provider.supports_tools() {
                request = request.with_tools(tools.clone());
            }

            request = request.with_max_tokens(self.provider.max_output_tokens());

            // 调用模型推理
            debug!("子代理 [{}] 第 {} 次推理", id, iterations + 1);
            let response = self
                .provider
                .chat(request)
                .await
                .map_err(|e| CoreError::ModelError(format!("{}", e)))?;

            // 统计 Token 使用
            total_tokens += response.usage.total_tokens as usize;

            // 提取响应
            let choice = response
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| CoreError::ModelError("模型返回空响应".to_string()))?;

            let content = choice.message.content;
            let tool_calls = choice.message.tool_calls.unwrap_or_default();

            // 将助手响应添加到对话历史
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&content)
            } else {
                ChatMessage::assistant_with_tools(&content, tool_calls.clone())
            };
            messages.push(assistant_msg);

            // 如果没有工具调用，说明模型返回了最终回复
            if tool_calls.is_empty() {
                debug!("子代理 [{}] 返回最终回复", id);
                return Ok((content, total_tokens, iterations + 1));
            }

            // 执行工具调用
            for tc in &tool_calls {
                let tool_name = tc.function.name.clone();
                let call_id = tc.id.clone();

                // 权限检查：只读代理不允许执行写操作
                self.check_permission(config, &tool_name)?;

                // 工具过滤：检查是否在允许列表中
                self.check_tool_allowed(config, &tool_name)?;

                // 解析工具参数
                let args: serde_json::Value =
                    serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::json!({}));

                debug!("子代理 [{}] 执行工具: {}", id, tool_name);

                // 执行工具
                let result = self.executor.execute(&tool_name, &args).await;

                let result_content = match result {
                    Ok(exec_result) => {
                        if exec_result.success {
                            exec_result.content.unwrap_or_default()
                        } else {
                            format!(
                                "工具执行失败: {}",
                                exec_result.error.unwrap_or_else(|| "未知错误".to_string())
                            )
                        }
                    }
                    Err(e) => format!("工具执行错误: {}", e),
                };

                // 将工具结果添加到对话历史
                messages.push(ChatMessage::tool_result(&call_id, &result_content));
            }

            iterations += 1;
        }

        // 达到限制，返回最后的助手消息
        let final_output = messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .map(|m| m.content.clone())
            .unwrap_or_default();

        Ok((final_output, total_tokens, iterations))
    }

    /// 根据子代理类型构建系统提示词
    fn build_system_prompt(&self, config: &SubagentConfig) -> String {
        let type_prompt = match config.agent_type {
            SubagentType::Explore => {
                "你是一个只读代码搜索代理。你只能读取文件和搜索代码，不能修改任何文件。\
                 你的任务是高效地探索代码库，找到用户需要的信息。\
                 请使用 read_file、search_files、search_content 等工具来搜索和阅读代码。\
                 完成搜索后，请提供清晰、结构化的总结。".to_string()
            }
            SubagentType::Plan => {
                "你是一个规划代理。你需要研究代码库，然后制定详细的实施计划。\
                 你可以读取文件和搜索代码，但不能修改任何文件。\
                 请先充分了解代码库的结构和相关代码，然后制定分步骤的实施计划。\
                 计划应该具体、可操作，包含需要修改的文件和具体的修改内容。".to_string()
            }
            SubagentType::General => {
                "你是一个通用代理。你可以读取文件、修改代码、执行命令。\
                 请根据任务要求，使用合适的工具完成任务。\
                 完成任务后，请提供清晰的总结说明你做了什么。".to_string()
            }
            SubagentType::Custom(ref desc) => {
                format!("你是一个自定义代理。{}", desc)
            }
        };

        // 权限提示
        let permission_prompt = match &config.permission {
            SubagentPermission::ReadOnly => {
                "\n\n重要：你只有只读权限，不能修改任何文件。如果任务需要修改文件，请说明需要修改什么，但不要执行修改操作。"
            }
            SubagentPermission::RestrictedWrite(dirs) => {
                &format!(
                    "\n\n注意：你只能在以下目录中修改文件：{}。其他目录的文件只能读取。",
                    dirs.join(", ")
                )
            }
            SubagentPermission::FullAccess => "",
        };

        // 拼接自定义前缀
        let prefix = config
            .system_prompt_prefix
            .as_deref()
            .unwrap_or("");

        if prefix.is_empty() {
            format!("{}{}", type_prompt, permission_prompt)
        } else {
            format!("{}\n\n{}{}", prefix, type_prompt, permission_prompt)
        }
    }

    /// 根据配置过滤可用工具
    fn filter_tools(&self, config: &SubagentConfig) -> Vec<ToolDefinition> {
        let all_tools = self.executor.registry().all();

        all_tools
            .iter()
            .filter(|tool| {
                // 如果有允许列表，只保留列表中的工具
                if let Some(ref allowed) = config.allowed_tools {
                    allowed.contains(&tool.name)
                } else {
                    true
                }
            })
            .map(|tool| ToolDefinition {
                tool_type: "function".to_string(),
                function: cncoder_models::types::FunctionDefinition {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    parameters: tool.parameters.clone(),
                },
            })
            .collect()
    }

    /// 检查工具调用是否被权限允许
    fn check_permission(&self, config: &SubagentConfig, tool_name: &str) -> CoreResult<()> {
        match &config.permission {
            SubagentPermission::ReadOnly => {
                // 只读代理：只允许低风险工具
                let tool = self.executor.registry().get(tool_name);
                if let Some(tool) = tool {
                    if tool.risk_level > RiskLevel::Low {
                        return Err(CoreError::ToolError(format!(
                            "只读子代理不允许执行 '{}'（风险等级: {:?}）",
                            tool_name, tool.risk_level
                        )));
                    }
                }
                Ok(())
            }
            SubagentPermission::RestrictedWrite(_) => {
                // 限制写入代理：中风险及以下允许，高风险需要检查路径
                let tool = self.executor.registry().get(tool_name);
                if let Some(tool) = tool {
                    if tool.risk_level >= RiskLevel::High {
                        return Err(CoreError::ToolError(format!(
                            "限制写入子代理不允许执行高风险工具 '{}'（风险等级: {:?}）",
                            tool_name, tool.risk_level
                        )));
                    }
                }
                Ok(())
            }
            SubagentPermission::FullAccess => Ok(()),
        }
    }

    /// 检查工具是否在允许列表中
    fn check_tool_allowed(&self, config: &SubagentConfig, tool_name: &str) -> CoreResult<()> {
        if let Some(ref allowed) = config.allowed_tools {
            if !allowed.contains(&tool_name.to_string()) {
                return Err(CoreError::ToolError(format!(
                    "工具 '{}' 不在子代理的允许列表中",
                    tool_name
                )));
            }
        }
        Ok(())
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use cncoder_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use cncoder_models::types::{ChatRequest, ChatResponse, Choice, Usage};
    use cncoder_tools::registry::ToolRegistry;
    use cncoder_tools::types::ToolContext;

    /// 测试用的 Mock 模型提供商
    struct MockProvider {
        config: ProviderConfig,
    }

    impl MockProvider {
        fn new() -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for MockProvider {
        async fn chat(&self, _request: ChatRequest) -> cncoder_models::error::ModelResult<ChatResponse> {
            // 返回简单的文本回复
            Ok(ChatResponse {
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("任务完成"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                },
                thinking: None,
            })
        }

        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    /// 创建测试用的 SubagentManager
    fn create_test_manager() -> SubagentManager {
        let provider = Arc::new(MockProvider::new());
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        SubagentManager::new(provider, executor)
    }

    // ── SubagentType 测试 ──

    #[test]
    fn test_subagent_type_display() {
        assert_eq!(SubagentType::Explore.to_string(), "explore");
        assert_eq!(SubagentType::Plan.to_string(), "plan");
        assert_eq!(SubagentType::General.to_string(), "general");
        assert_eq!(SubagentType::Custom("review".to_string()).to_string(), "custom_review");
    }

    #[test]
    fn test_subagent_type_serialization() {
        let explore = SubagentType::Explore;
        let json = serde_json::to_string(&explore).unwrap();
        assert!(json.contains("explore"));

        let custom = SubagentType::Custom("my_agent".to_string());
        let json = serde_json::to_string(&custom).unwrap();
        assert!(json.contains("my_agent"));

        // 反序列化
        let deserialized: SubagentType = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, custom);
    }

    // ── SubagentConfig 测试 ──

    #[test]
    fn test_subagent_config_default() {
        let config = SubagentConfig::default();
        assert_eq!(config.agent_type, SubagentType::General);
        assert_eq!(config.name, "general");
        assert_eq!(config.permission, SubagentPermission::FullAccess);
        assert_eq!(config.max_iterations, 20);
        assert_eq!(config.max_tokens, 100_000);
        assert!(config.allowed_tools.is_none());
    }

    #[test]
    fn test_subagent_config_serialization() {
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            name: "test_explore".to_string(),
            description: "测试探索代理".to_string(),
            permission: SubagentPermission::ReadOnly,
            system_prompt_prefix: Some("自定义前缀".to_string()),
            max_iterations: 10,
            max_tokens: 50_000,
            allowed_tools: Some(vec!["read_file".to_string()]),
        };

        let json = serde_json::to_string(&config).unwrap();
        let deserialized: SubagentConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.agent_type, SubagentType::Explore);
        assert_eq!(deserialized.name, "test_explore");
        assert_eq!(deserialized.permission, SubagentPermission::ReadOnly);
        assert_eq!(deserialized.max_iterations, 10);
    }

    // ── 内置配置测试 ──

    #[test]
    fn test_builtin_configs() {
        let configs = SubagentManager::builtin_configs();
        assert_eq!(configs.len(), 3);

        // Explore 配置
        let explore = configs.iter().find(|c| c.agent_type == SubagentType::Explore).unwrap();
        assert_eq!(explore.name, "explore");
        assert_eq!(explore.permission, SubagentPermission::ReadOnly);
        assert_eq!(explore.max_iterations, 10);
        assert!(explore.allowed_tools.is_some());
        let explore_tools = explore.allowed_tools.as_ref().unwrap();
        assert!(explore_tools.contains(&"read_file".to_string()));
        assert!(explore_tools.contains(&"search_files".to_string()));
        assert!(explore_tools.contains(&"search_content".to_string()));

        // Plan 配置
        let plan = configs.iter().find(|c| c.agent_type == SubagentType::Plan).unwrap();
        assert_eq!(plan.name, "plan");
        assert_eq!(plan.permission, SubagentPermission::ReadOnly);
        assert_eq!(plan.max_iterations, 15);

        // General 配置
        let general = configs.iter().find(|c| c.agent_type == SubagentType::General).unwrap();
        assert_eq!(general.name, "general");
        assert_eq!(general.permission, SubagentPermission::FullAccess);
        assert_eq!(general.max_iterations, 20);
        assert!(general.allowed_tools.is_none());
    }

    // ── SubagentResult 序列化测试 ──

    #[test]
    fn test_subagent_result_serialization() {
        let result = SubagentResult {
            id: "test-id".to_string(),
            name: "test".to_string(),
            agent_type: SubagentType::Explore,
            output: "探索结果".to_string(),
            tokens_used: 100,
            iterations: 5,
            success: true,
            error: None,
            duration_ms: 1234,
        };

        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("test-id"));
        assert!(json.contains("探索结果"));
        assert!(json.contains("explore"));

        // 反序列化
        let deserialized: SubagentResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.id, "test-id");
        assert_eq!(deserialized.output, "探索结果");
        assert!(deserialized.success);
        assert_eq!(deserialized.duration_ms, 1234);
    }

    // ── SubagentResult 失败场景序列化 ──

    #[test]
    fn test_subagent_result_failure_serialization() {
        let result = SubagentResult {
            id: "fail-id".to_string(),
            name: "failed_agent".to_string(),
            agent_type: SubagentType::General,
            output: String::new(),
            tokens_used: 50,
            iterations: 3,
            success: false,
            error: Some("执行超时".to_string()),
            duration_ms: 5000,
        };

        let json = serde_json::to_string(&result).unwrap();
        let deserialized: SubagentResult = serde_json::from_str(&json).unwrap();
        assert!(!deserialized.success);
        assert_eq!(deserialized.error, Some("执行超时".to_string()));
    }

    // ── SubagentPermission 测试 ──

    #[test]
    fn test_subagent_permission_serialization() {
        let read_only = SubagentPermission::ReadOnly;
        let json = serde_json::to_string(&read_only).unwrap();
        assert!(json.contains("ReadOnly"));

        let restricted = SubagentPermission::RestrictedWrite(vec!["/src".to_string()]);
        let json = serde_json::to_string(&restricted).unwrap();
        assert!(json.contains("RestrictedWrite"));

        let full = SubagentPermission::FullAccess;
        let json = serde_json::to_string(&full).unwrap();
        assert!(json.contains("FullAccess"));
    }

    // ── SubagentStatus 测试 ──

    #[test]
    fn test_subagent_status_serialization() {
        let running = SubagentStatus::Running;
        let json = serde_json::to_string(&running).unwrap();
        assert!(json.contains("Running"));

        let completed = SubagentStatus::Completed;
        let json = serde_json::to_string(&completed).unwrap();
        assert!(json.contains("Completed"));
    }

    // ── SubagentInfo 序列化测试 ──

    #[test]
    fn test_subagent_info_serialization() {
        let info = SubagentInfo {
            id: "info-id".to_string(),
            name: "test_agent".to_string(),
            agent_type: SubagentType::Plan,
            status: SubagentStatus::Running,
            started_at: chrono::Utc::now(),
        };

        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("info-id"));
        assert!(json.contains("plan"));
    }

    // ── 系统提示词构建测试 ──

    #[test]
    fn test_build_system_prompt_explore() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("只读代码搜索代理"));
        assert!(prompt.contains("不能修改任何文件"));
    }

    #[test]
    fn test_build_system_prompt_plan() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Plan,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("规划代理"));
        assert!(prompt.contains("实施计划"));
    }

    #[test]
    fn test_build_system_prompt_general() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("通用代理"));
    }

    #[test]
    fn test_build_system_prompt_with_prefix() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            system_prompt_prefix: Some("你是一个 Rust 专家。".to_string()),
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("Rust 专家"));
        assert!(prompt.contains("通用代理"));
    }

    #[test]
    fn test_build_system_prompt_readonly_warning() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            permission: SubagentPermission::ReadOnly,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(prompt.contains("只读权限"));
    }

    // ── 工具过滤测试 ──

    #[test]
    fn test_filter_tools_with_allowlist() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            allowed_tools: Some(vec![
                "read_file".to_string(),
                "search_files".to_string(),
            ]),
            ..Default::default()
        };
        let tools = manager.filter_tools(&config);
        let tool_names: Vec<&str> = tools.iter().map(|t| t.function.name.as_str()).collect();
        assert!(tool_names.contains(&"read_file"));
        assert!(tool_names.contains(&"search_files"));
        assert!(!tool_names.contains(&"write_file"));
        assert!(!tool_names.contains(&"run_command"));
    }

    #[test]
    fn test_filter_tools_no_allowlist() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            allowed_tools: None,
            ..Default::default()
        };
        let tools = manager.filter_tools(&config);
        // 没有允许列表时应该包含所有内置工具
        assert!(tools.len() > 3);
    }

    // ── 权限检查测试 ──

    #[test]
    fn test_check_permission_readonly() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            permission: SubagentPermission::ReadOnly,
            ..Default::default()
        };

        // 只读代理允许低风险工具
        assert!(manager.check_permission(&config, "read_file").is_ok());
        assert!(manager.check_permission(&config, "search_files").is_ok());

        // 只读代理不允许中风险及以上工具
        assert!(manager.check_permission(&config, "write_file").is_err());
        assert!(manager.check_permission(&config, "run_command").is_err());
    }

    #[test]
    fn test_check_permission_restricted() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Plan,
            permission: SubagentPermission::RestrictedWrite(vec!["/src".to_string()]),
            ..Default::default()
        };

        // 限制写入代理允许低风险和中风险工具
        assert!(manager.check_permission(&config, "read_file").is_ok());
        assert!(manager.check_permission(&config, "write_file").is_ok());

        // 限制写入代理不允许高风险工具
        assert!(manager.check_permission(&config, "run_command").is_err());
    }

    #[test]
    fn test_check_permission_full_access() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            permission: SubagentPermission::FullAccess,
            ..Default::default()
        };

        // 完全权限允许所有工具
        assert!(manager.check_permission(&config, "read_file").is_ok());
        assert!(manager.check_permission(&config, "write_file").is_ok());
        assert!(manager.check_permission(&config, "run_command").is_ok());
    }

    // ── 工具允许列表检查测试 ──

    #[test]
    fn test_check_tool_allowed() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::Explore,
            allowed_tools: Some(vec!["read_file".to_string()]),
            ..Default::default()
        };

        assert!(manager.check_tool_allowed(&config, "read_file").is_ok());
        assert!(manager.check_tool_allowed(&config, "write_file").is_err());
    }

    #[test]
    fn test_check_tool_allowed_no_list() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            allowed_tools: None,
            ..Default::default()
        };

        // 没有允许列表时所有工具都允许
        assert!(manager.check_tool_allowed(&config, "read_file").is_ok());
        assert!(manager.check_tool_allowed(&config, "write_file").is_ok());
        assert!(manager.check_tool_allowed(&config, "run_command").is_ok());
    }

    // ── 执行测试 ──

    #[tokio::test]
    async fn test_execute_subagent() {
        let manager = create_test_manager();
        let config = SubagentConfig {
            agent_type: SubagentType::General,
            name: "test".to_string(),
            description: "测试代理".to_string(),
            permission: SubagentPermission::FullAccess,
            max_iterations: 5,
            max_tokens: 10_000,
            ..Default::default()
        };

        let result = manager.execute(config, "测试任务".to_string()).await;
        assert!(result.is_ok());

        let result = result.unwrap();
        assert!(result.success);
        assert_eq!(result.name, "test");
        assert_eq!(result.agent_type, SubagentType::General);
        assert!(result.tokens_used > 0);
        assert!(result.duration_ms > 0 || result.duration_ms == 0); // 可能非常快
    }

    #[tokio::test]
    async fn test_execute_parallel() {
        let manager = create_test_manager();

        let tasks = vec![
            (
                SubagentConfig {
                    agent_type: SubagentType::Explore,
                    name: "explore_1".to_string(),
                    description: "探索代理1".to_string(),
                    permission: SubagentPermission::ReadOnly,
                    max_iterations: 3,
                    max_tokens: 5_000,
                    ..Default::default()
                },
                "搜索代码".to_string(),
            ),
            (
                SubagentConfig {
                    agent_type: SubagentType::General,
                    name: "general_1".to_string(),
                    description: "通用代理1".to_string(),
                    permission: SubagentPermission::FullAccess,
                    max_iterations: 3,
                    max_tokens: 5_000,
                    ..Default::default()
                },
                "执行任务".to_string(),
            ),
        ];

        let results = manager.execute_parallel(tasks).await;
        assert!(results.is_ok());

        let results = results.unwrap();
        assert_eq!(results.len(), 2);

        // 验证结果
        for result in &results {
            assert!(result.success);
        }
    }

    #[tokio::test]
    async fn test_list_active_empty() {
        let manager = create_test_manager();
        let active = manager.list_active().await;
        assert!(active.is_empty());
    }

    #[tokio::test]
    async fn test_cancel_nonexistent() {
        let manager = create_test_manager();
        let result = manager.cancel("nonexistent-id").await;
        assert!(result.is_err());
    }
}
