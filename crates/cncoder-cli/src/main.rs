// =============================================================================
// CnCoder CLI - 命令行入口
// =============================================================================
// CnCoder 的 CLI 入口，使用 clap 进行命令行参数解析。
// 实现完整的交互式 REPL，支持：
// - 流式模型推理
// - 工具调用与执行
// - 对话历史管理
// - 斜杠命令（/help, /exit, /model, /plan, /compact, /status）
// =============================================================================

use clap::{Parser, Subcommand};
use cncoder_core::checkpoint::CheckpointManager;
use cncoder_core::config::CnCoderConfig;
use cncoder_models::provider::{AnthropicProvider, ModelProvider, OpenAiProvider, ProviderConfig};
use cncoder_models::router::{ModelRouter, RouterConfig};
use cncoder_models::types::{
    ChatMessage, ChatRequest, ChatStreamChunk, EffortLevel, ExtendedThinkingConfig, ToolCall, ToolDefinition,
};
use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::registry::ToolRegistry;
use cncoder_tools::types::ToolContext;
use futures::StreamExt;
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::Editor;
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

mod tui;
mod headless;
mod updater;

// =============================================================================
// CLI 参数定义
// =============================================================================

/// CnCoder - 中国人的编码神器
///
/// AI 开发框架，支持 GUI 和 CLI 双界面。
/// 完全兼容 Claude Code 插件生态，支持多模型调用。
#[derive(Parser, Debug)]
#[command(
    name = "cncoder",
    version = "0.1.0-alpha",
    author = "CnCoder Team",
    about = "CnCoder - 中国人的编码神器",
    long_about = "AI 开发框架，支持 GUI 和 CLI 双界面。\n完全兼容 Claude Code 插件生态，支持多模型调用。"
)]
pub struct Cli {
    /// 用户消息（非交互模式）
    #[arg(short = 'm', long = "message")]
    pub message: Option<String>,

    /// 指定使用的模型
    #[arg(long = "model", default_value = "gpt-5")]
    pub model: String,

    /// 使用本地模型（Ollama / LM Studio）
    #[arg(long = "oss", default_value_t = false)]
    pub oss: bool,

    /// 项目路径
    #[arg(short = 'p', long = "project")]
    pub project: Option<String>,

    /// Plan 模式：只读探索，不修改文件
    #[arg(long = "plan", default_value_t = false)]
    pub plan: bool,

    /// 恢复之前的会话
    #[arg(long = "resume")]
    pub resume: Option<String>,

    /// 详细输出
    #[arg(short = 'v', long = "verbose", default_value_t = false)]
    pub verbose: bool,

    /// 启动 TUI 界面
    #[arg(long = "tui", default_value_t = false)]
    pub tui: bool,

    /// Headless 模式：非交互式执行（用于 CI/CD）
    #[arg(long = "headless")]
    pub headless: Option<String>,

    /// 权限模式（配合 Headless 使用）：suggest, auto-edit, full-auto
    #[arg(long = "permission-mode", default_value = "auto-edit")]
    pub permission_mode: String,

    /// 输出格式（配合 Headless 使用）：text, json, quiet
    #[arg(long = "output-format", default_value = "text")]
    pub output_format: String,

    /// 最大迭代次数
    #[arg(long = "max-iterations", default_value_t = 50)]
    pub max_iterations: usize,

    /// 检查更新
    #[arg(long = "check-update", default_value_t = false)]
    pub check_update: bool,

    /// 子命令
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// CnCoder CLI 子命令
#[derive(Subcommand, Debug)]
pub enum Commands {
    /// 配置管理
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },

    /// 插件管理
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },

    /// 会话管理
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },

    /// 显示版本信息
    Version,

    /// 显示帮助
    Help,
}

/// 配置子命令
#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// 显示当前配置
    Show,
    /// 设置配置项
    Set { key: String, value: String },
    /// 初始化配置
    Init,
}

/// 插件子命令
#[derive(Subcommand, Debug)]
pub enum PluginAction {
    /// 安装插件
    Install { name: String },
    /// 卸载插件
    Uninstall { name: String },
    /// 列出已安装插件
    List,
    /// 搜索插件
    Search { query: String },
}

/// 会话子命令
#[derive(Subcommand, Debug)]
pub enum SessionAction {
    /// 列出历史会话
    List,
    /// 删除会话
    Delete { id: String },
    /// 导出会话
    Export { id: String, format: Option<String> },
}

// =============================================================================
// REPL 会话状态
// =============================================================================

/// REPL 会话状态
///
/// 维护交互式会话的所有运行时状态，包括对话历史、
/// 模型路由器、工具执行器、配置等。
struct ReplSession {
    /// 对话历史
    messages: Vec<ChatMessage>,

    /// 模型路由器（替代单个 provider，支持多模型智能路由）
    router: ModelRouter,

    /// 工具执行器
    executor: Arc<ToolExecutor>,

    /// 工具定义列表（发送给模型用）
    tools: Vec<ToolDefinition>,

    /// 当前使用的模型名（用于显示）
    current_model: String,

    /// 是否 Plan 模式
    plan_mode: bool,

    /// 累计 Token 使用统计
    total_prompt_tokens: u64,
    total_completion_tokens: u64,

    /// 最大工具调用迭代次数
    max_tool_iterations: usize,

    /// 扩展思考配置
    extended_thinking: ExtendedThinkingConfig,

    /// 检查点管理器（可选，用于 /rewind 回滚）
    checkpoint_manager: Option<CheckpointManager>,
}

impl ReplSession {
    /// 创建新的 REPL 会话
    fn new(
        router: ModelRouter,
        executor: Arc<ToolExecutor>,
        current_model: String,
        plan_mode: bool,
    ) -> Self {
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

        Self {
            messages: Vec::new(),
            router,
            executor,
            tools,
            current_model,
            plan_mode,
            total_prompt_tokens: 0,
            total_completion_tokens: 0,
            max_tool_iterations: 50,
            extended_thinking: ExtendedThinkingConfig::default(),
            checkpoint_manager: None,
        }
    }

    /// 处理用户输入，执行一轮 Agent 循环
    ///
    /// 流程：
    /// 1. 添加用户消息到对话历史
    /// 2. 使用路由器自动选择模型，调用 route_and_chat() 或 route_and_chat_stream()
    /// 3. 如果响应包含工具调用，执行工具，添加工具结果到对话历史，回到步骤 2
    /// 4. 如果响应是纯文本，打印并添加到对话历史
    async fn process_user_message(&mut self, user_message: &str) -> anyhow::Result<()> {
        // 添加用户消息
        self.messages.push(ChatMessage::user(user_message));

        // 显示路由信息
        if let Ok((provider_name, model_name)) = self.router.route_info(user_message) {
            println!("[路由] 提供商: {}, 模型: {}", provider_name, model_name);
        }

        // Agent 循环：推理 → 工具调用 → 推理 → ... 直到无工具调用
        let mut iteration = 0;

        loop {
            iteration += 1;
            if iteration > self.max_tool_iterations {
                println!("\n[警告] 达到最大工具调用迭代次数 ({})，停止循环", self.max_tool_iterations);
                break;
            }

            // 构建推理请求
            let model = self.current_model.clone();
            let mut request = ChatRequest::new(&model, self.messages.clone());

            // 附加工具定义
            if !self.tools.is_empty() {
                request = request.with_tools(self.tools.clone());
            }

            // 设置最大输出 Token（使用默认 provider 的配置）
            let max_tokens = self.router.get_provider(
                self.router.default_provider_name().unwrap_or("")
            ).map(|p| p.max_output_tokens()).unwrap_or(4096);
            request = request.with_max_tokens(max_tokens);

            // 如果启用了扩展思考且提供商支持，附加思考配置
            if self.extended_thinking.enabled {
                if let Some(provider) = self.router.get_provider(
                    self.router.default_provider_name().unwrap_or("")
                ) {
                    if provider.supports_extended_thinking() {
                        request = request.with_extended_thinking(self.extended_thinking.clone());
                    }
                }
            }

            // 尝试路由流式推理
            let (content, tool_calls) = match self.try_route_stream_inference(user_message, request).await {
                Ok(result) => result,
                Err(_) => {
                    // 路由流式失败，尝试路由非流式
                    match self.try_route_non_stream_inference(user_message).await {
                        Ok(result) => result,
                        Err(e2) => {
                            println!("\n[错误] 模型推理失败: {}", e2);
                            // 移除最后添加的用户消息，避免历史污染
                            self.messages.pop();
                            return Ok(());
                        }
                    }
                }
            };

            // 将助手响应添加到对话历史
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&content)
            } else {
                ChatMessage::assistant_with_tools(&content, tool_calls.clone())
            };
            self.messages.push(assistant_msg);

            // 如果没有工具调用，打印最终回复并结束
            if tool_calls.is_empty() {
                // 流式模式下文本已在过程中打印，这里只需换行
                println!();
                break;
            }

            // 有工具调用，执行工具
            for tc in &tool_calls {
                let tool_name = &tc.function.name;
                let call_id = &tc.id;

                // 显示工具调用信息
                println!("\n[工具调用] {}({})", tool_name, truncate_str(&tc.function.arguments, 100));

                // 解析工具参数
                let args: serde_json::Value =
                    serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::json!({}));

                // 执行工具
                let result = self.executor.execute(tool_name, &args).await;

                match result {
                    Ok(exec_result) => {
                        if exec_result.success {
                            println!("[工具结果] 成功 (耗时: {}ms)", exec_result.duration_ms);
                        } else {
                            println!(
                                "[工具结果] 失败: {}",
                                exec_result.error.as_deref().unwrap_or("未知错误")
                            );
                        }

                        // 将工具结果添加到对话历史
                        let result_content = if exec_result.success {
                            exec_result.content.unwrap_or_default()
                        } else {
                            format!(
                                "工具执行失败: {}",
                                exec_result.error.as_deref().unwrap_or("未知错误")
                            )
                        };
                        self.messages.push(ChatMessage::tool_result(call_id, &result_content));
                    }
                    Err(e) => {
                        println!("[工具结果] 执行错误: {}", e);
                        self.messages.push(ChatMessage::tool_result(
                            call_id,
                            format!("工具执行错误: {}", e),
                        ));
                    }
                }
            }

            // 工具执行完毕，继续循环让模型处理工具结果
        }

        Ok(())
    }

    /// 尝试路由流式推理，返回 (内容文本, 工具调用列表)
    async fn try_route_stream_inference(
        &mut self,
        user_input: &str,
        request: ChatRequest,
    ) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let stream = self.router.route_and_chat_stream(user_input, request)
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?;
        self.collect_stream(stream).await
    }

    /// 尝试路由非流式推理
    async fn try_route_non_stream_inference(&mut self, user_input: &str) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let model = self.current_model.clone();
        let mut request = ChatRequest::new(&model, self.messages.clone());

        if !self.tools.is_empty() {
            request = request.with_tools(self.tools.clone());
        }
        let max_tokens = self.router.get_provider(
            self.router.default_provider_name().unwrap_or("")
        ).map(|p| p.max_output_tokens()).unwrap_or(4096);
        request = request.with_max_tokens(max_tokens);

        let response = self.router.route_and_chat(user_input, request)
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?;

        // 更新 Token 统计
        self.total_prompt_tokens += response.usage.prompt_tokens as u64;
        self.total_completion_tokens += response.usage.completion_tokens as u64;

        let choice = response
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("模型返回空响应"))?;

        let content = choice.message.content;
        let tool_calls = choice.message.tool_calls.unwrap_or_default();

        // 非流式模式：一次性打印完整内容
        print!("{}", content);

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
    ) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let mut content = String::new();
        let mut tool_calls_map: std::collections::HashMap<u32, ToolCall> =
            std::collections::HashMap::new();
        let mut in_thinking = false;

        while let Some(chunk_result) = stream.next().await {
            match chunk_result {
                Ok(chunk) => {
                    for choice in chunk.choices {
                        // 处理思考增量（灰色缩进显示）
                        if let Some(thinking_delta) = choice.delta.thinking {
                            if !in_thinking {
                                in_thinking = true;
                                // 使用 ANSI 灰色显示思考过程
                                print!("\x1b[90m  💭 ");
                            }
                            print!("{}", thinking_delta);
                            use std::io::Write;
                            let _ = std::io::stdout().flush();
                        } else if in_thinking {
                            // 思考结束，恢复正常颜色
                            in_thinking = false;
                            println!("\x1b[0m");
                            use std::io::Write;
                            let _ = std::io::stdout().flush();
                        }

                        // 处理文本增量：流式打印
                        if let Some(token) = choice.delta.content {
                            content.push_str(&token);
                            print!("{}", token);
                            // 刷新标准输出，确保实时显示
                            use std::io::Write;
                            let _ = std::io::stdout().flush();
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
                    // 流式块错误，继续处理后续块
                    tracing::warn!("流式响应块错误: {}", e);
                }
            }
        }

        // 将工具调用按索引排序
        let mut tool_calls: Vec<ToolCall> = tool_calls_map.into_values().collect();
        tool_calls.sort_by_key(|tc| tc.id.clone());

        Ok((content, tool_calls))
    }

    /// 切换模型
    ///
    /// 支持切换到路由器中注册的任何模型。
    fn switch_model(&mut self, model_name: &str) -> anyhow::Result<()> {
        // 检查模型是否在路由器的某个提供商中可用
        let mut found = false;
        for provider_name in self.router.list_providers() {
            if let Some(models) = self.router.list_models(provider_name) {
                if models.contains(&model_name.to_string()) {
                    found = true;
                    break;
                }
            }
        }

        if found {
            self.current_model = model_name.to_string();
            // 同时设置路由器的用户覆盖，确保路由到该模型
            self.router.set_user_override(Some(model_name.to_string()));
            println!("已切换模型到: {}", model_name);
        } else {
            // 即使不在列表中也允许切换（可能是自定义模型）
            self.current_model = model_name.to_string();
            self.router.set_user_override(Some(model_name.to_string()));
            println!("已切换模型到: {} (注意: 该模型不在提供商的默认可用列表中)", model_name);
        }
        Ok(())
    }

    /// 列出所有可用模型
    fn list_available_models(&self) {
        println!("可用模型:");
        for provider_name in self.router.list_providers() {
            println!("  [{}]", provider_name);
            if let Some(models) = self.router.list_models(provider_name) {
                for model in models {
                    let marker = if *model == self.current_model { " ← 当前" } else { "" };
                    println!("    - {}{}", model, marker);
                }
            }
        }
    }

    /// 切换 Plan 模式
    fn toggle_plan_mode(&mut self) {
        self.plan_mode = !self.plan_mode;
        // 同步更新工具执行上下文
        if let Some(ctx) = Arc::get_mut(&mut self.executor) {
            ctx.context_mut().plan_mode = self.plan_mode;
        }
        if self.plan_mode {
            println!("Plan 模式: 已启用（只读模式，不允许修改文件）");
        } else {
            println!("Plan 模式: 已关闭");
        }
    }

    /// 切换扩展思考模式
    fn toggle_thinking(&mut self) {
        self.extended_thinking.enabled = !self.extended_thinking.enabled;
        if self.extended_thinking.enabled && self.extended_thinking.budget_tokens.is_none() {
            self.extended_thinking.budget_tokens = Some(
                ExtendedThinkingConfig::default_budget_for_level(&self.extended_thinking.effort_level)
            );
        }
        if self.extended_thinking.enabled {
            println!("扩展思考: 已启用 (级别: {:?}, 预算: {:?} tokens)",
                self.extended_thinking.effort_level, self.extended_thinking.budget_tokens);
        } else {
            println!("扩展思考: 已关闭");
        }
    }

    /// 设置思考级别
    fn set_effort_level(&mut self, level: &str) {
        let effort = match level.to_lowercase().as_str() {
            "low" => EffortLevel::Low,
            "medium" | "med" => EffortLevel::Medium,
            "high" => EffortLevel::High,
            "xhigh" | "x-high" | "extreme" => EffortLevel::XHigh,
            _ => {
                println!("未知思考级别: {}。可选: low, medium, high, xhigh", level);
                return;
            }
        };
        self.extended_thinking.effort_level = effort.clone();
        if self.extended_thinking.enabled {
            self.extended_thinking.budget_tokens = Some(
                ExtendedThinkingConfig::default_budget_for_level(&self.extended_thinking.effort_level)
            );
        }
        println!("思考级别已设置为: {:?}", effort);
    }

    /// 手动压缩上下文
    fn compact_context(&mut self) {
        let msg_count = self.messages.len();
        if msg_count <= 6 {
            println!("对话历史较短 ({} 条消息)，无需压缩", msg_count);
            return;
        }

        // 简化压缩：保留系统消息 + 最近 4 条消息
        let system_msgs: Vec<ChatMessage> = self
            .messages
            .iter()
            .filter(|m| m.role == "system")
            .cloned()
            .collect();

        let recent_msgs: Vec<ChatMessage> = self
            .messages
            .iter()
            .rev()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();

        let compacted_count = msg_count - system_msgs.len() - recent_msgs.len();
        self.messages = system_msgs;
        self.messages.push(ChatMessage::system(
            format!("[上下文摘要] 已压缩 {} 条早期消息", compacted_count),
        ));
        self.messages.extend(recent_msgs);

        println!("上下文已压缩: {} → {} 条消息", msg_count, self.messages.len());
    }

    /// 显示当前状态
    fn show_status(&self) {
        let provider_count = self.router.provider_count();
        let checkpoint_count = self.checkpoint_manager.as_ref().map(|m| m.checkpoint_count()).unwrap_or(0);
        println!("╔════════════════════════════════════════╗");
        println!("║          CnCoder 当前状态               ║");
        println!("╠════════════════════════════════════════╣");
        println!("║ 模型: {:<32} ║", self.current_model);
        println!("║ 已注册提供商: {:<25} ║", provider_count);
        println!("║ Plan 模式: {:<28} ║", if self.plan_mode { "启用" } else { "关闭" });
        println!("║ 扩展思考: {:<28} ║", if self.extended_thinking.enabled { "启用" } else { "关闭" });
        println!("║ 思考级别: {:<28} ║", format!("{:?}", self.extended_thinking.effort_level));
        println!("║ 对话消息数: {:<25} ║", self.messages.len());
        println!("║ 累计输入 Token: {:<22} ║", self.total_prompt_tokens);
        println!("║ 累计输出 Token: {:<22} ║", self.total_completion_tokens);
        println!("║ 工具数量: {:<29} ║", self.tools.len());
        println!("║ 检查点数量: {:<26} ║", checkpoint_count);
        println!("╚════════════════════════════════════════╝");
    }

    /// 列出检查点
    fn list_checkpoints(&self) {
        match &self.checkpoint_manager {
            Some(manager) => {
                let checkpoints = manager.list_checkpoints();
                if checkpoints.is_empty() {
                    println!("暂无检查点");
                    return;
                }
                println!("检查点列表 (共 {} 个):", checkpoints.len());
                println!("{:<4} {:<36} {:<20} {:<15} 描述", "#", "ID", "时间", "触发原因");
                println!("{}", "─".repeat(100));
                for (i, cp) in checkpoints.iter().enumerate() {
                    let trigger_str = match &cp.trigger {
                        cncoder_core::checkpoint::CheckpointTrigger::FileCreated => "文件创建",
                        cncoder_core::checkpoint::CheckpointTrigger::FileModified => "文件修改",
                        cncoder_core::checkpoint::CheckpointTrigger::FileDeleted => "文件删除",
                        cncoder_core::checkpoint::CheckpointTrigger::CommandExecuted => "命令执行",
                        cncoder_core::checkpoint::CheckpointTrigger::Manual => "手动创建",
                        cncoder_core::checkpoint::CheckpointTrigger::SubagentStart => "子代理开始",
                        cncoder_core::checkpoint::CheckpointTrigger::PreCompaction => "压缩前",
                    };
                    let time_str = cp.created_at.format("%m-%d %H:%M:%S").to_string();
                    println!("{:<4} {:<36} {:<20} {:<15} {}", i + 1, cp.id, time_str, trigger_str, cp.description);
                }
            }
            None => {
                println!("检查点功能未启用（未设置项目目录）");
            }
        }
    }

    /// 回滚到指定检查点
    async fn rewind_checkpoint(&self, target: &str) -> anyhow::Result<()> {
        match &self.checkpoint_manager {
            Some(manager) => {
                let checkpoints = manager.list_checkpoints();
                if checkpoints.is_empty() {
                    println!("暂无检查点可回滚");
                    return Ok(());
                }

                // 尝试按序号或 ID 查找检查点
                let checkpoint_id = if let Ok(idx) = target.parse::<usize>() {
                    // 按序号查找（1-based）
                    if idx == 0 || idx > checkpoints.len() {
                        println!("无效的检查点序号: {} (有效范围: 1-{})", idx, checkpoints.len());
                        return Ok(());
                    }
                    checkpoints[idx - 1].id.clone()
                } else if target == "last" || target.is_empty() {
                    // 回滚到上一个
                    checkpoints.last()
                        .map(|c| c.id.clone())
                        .ok_or_else(|| anyhow::anyhow!("没有可用的检查点"))?
                } else {
                    // 按 ID 查找
                    target.to_string()
                };

                // 显示回滚目标信息
                if let Ok(cp) = manager.get_checkpoint(&checkpoint_id).await {
                    println!("即将回滚到检查点:");
                    println!("  ID: {}", cp.meta.id);
                    println!("  时间: {}", cp.meta.created_at.format("%Y-%m-%d %H:%M:%S"));
                    println!("  描述: {}", cp.meta.description);
                    println!("  受影响文件: {:?}", cp.meta.affected_files);
                    println!();

                    // 执行回滚
                    match manager.rewind(&checkpoint_id).await {
                        Ok(result) => {
                            println!("✅ 回滚成功!");
                            if !result.restored_files.is_empty() {
                                println!("  恢复的文件:");
                                for f in &result.restored_files {
                                    println!("    - {}", f);
                                }
                            }
                            if !result.deleted_files.is_empty() {
                                println!("  删除的文件:");
                                for f in &result.deleted_files {
                                    println!("    - {}", f);
                                }
                            }
                            println!("  对话历史恢复到 {} 条消息", result.restored_message_count);
                        }
                        Err(e) => {
                            println!("❌ 回滚失败: {}", e);
                        }
                    }
                } else {
                    println!("未找到检查点: {}", checkpoint_id);
                }
            }
            None => {
                println!("检查点功能未启用（未设置项目目录）");
            }
        }
        Ok(())
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 截断字符串到指定长度（字符级别，UTF-8 安全）
fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max_len).collect::<String>())
    }
}

/// 根据配置创建模型路由器
///
/// 从 CnCoderConfig 的 providers 配置创建所有可用的 provider，
/// 注册到 ModelRouter 中，支持同时注册多个 provider。
fn create_router(config: &CnCoderConfig, cli_model: &str, oss: bool) -> anyhow::Result<ModelRouter> {
    let mut router = ModelRouter::new();

    // 如果配置了 providers 列表，优先使用配置中的提供商
    if !config.general.providers.is_empty() {
        for entry in &config.general.providers {
            match create_provider_from_entry(config, entry) {
                Ok(provider) => {
                    // 根据提供商类型选择路由配置
                    let route_config = match entry.provider_type.as_str() {
                        "anthropic" => Some(RouterConfig::anthropic()),
                        _ => None,
                    };
                    router.add_provider(&entry.name, provider, route_config);
                    tracing::info!("已注册提供商: {} (类型: {}, 模型: {})", entry.name, entry.provider_type, entry.model);
                }
                Err(e) => {
                    tracing::warn!("注册提供商 {} 失败: {}，跳过", entry.name, e);
                }
            }
        }
    }

    // 如果没有配置 providers 列表或列表为空，根据 CLI 参数创建默认提供商
    if router.provider_count() == 0 {
        let provider_name = if oss {
            "ollama".to_string()
        } else {
            match cli_model {
                m if m.starts_with("claude") || m.starts_with("anthropic") => "anthropic".to_string(),
                m if m.starts_with("deepseek") => "deepseek".to_string(),
                m if m.starts_with("qwen") => "qwen".to_string(),
                m if m.starts_with("glm") => "zhipu".to_string(),
                _ => config.general.default_provider.clone(),
            }
        };

        let provider: Arc<dyn ModelProvider> = match provider_name.to_lowercase().as_str() {
            "anthropic" => {
                let api_key = config.get_api_key("anthropic")
                    .ok_or_else(|| anyhow::anyhow!("Anthropic API Key 未配置。请设置 ANTHROPIC_API_KEY 环境变量或在配置文件中添加。"))?;
                let mut provider_config = ProviderConfig::anthropic(&api_key);
                provider_config.default_model = cli_model.to_string();
                Arc::new(AnthropicProvider::new(provider_config)?)
            }
            "ollama" => {
                let provider_config = ProviderConfig::ollama(cli_model);
                Arc::new(OpenAiProvider::new(provider_config)?)
            }
            _ => {
                // 默认使用 OpenAI 兼容接口
                let api_key = config.get_api_key(&provider_name)
                    .or_else(|| config.get_api_key("openai"))
                    .ok_or_else(|| anyhow::anyhow!("API Key 未配置。请设置 OPENAI_API_KEY 环境变量或在配置文件中添加。"))?;
                let mut provider_config = ProviderConfig::openai(&api_key);
                provider_config.default_model = cli_model.to_string();
                Arc::new(OpenAiProvider::new(provider_config)?)
            }
        };

        let route_config = match provider_name.as_str() {
            "anthropic" => Some(RouterConfig::anthropic()),
            _ => None,
        };
        router.add_provider(&provider_name, provider, route_config);
    }

    // 设置默认提供商
    if router.default_provider_name().is_none() {
        router.set_default_provider(&config.general.default_provider);
    }

    Ok(router)
}

/// 根据 ProviderEntry 创建 ModelProvider
fn create_provider_from_entry(
    config: &CnCoderConfig,
    entry: &cncoder_core::config::ProviderEntry,
) -> anyhow::Result<Arc<dyn ModelProvider>> {
    // 获取 API Key：优先从 api_key_env 环境变量获取，然后从配置的 api_keys 获取
    let api_key = entry.api_key_env.as_ref()
        .and_then(|env_var| std::env::var(env_var).ok())
        .or_else(|| config.get_api_key(&entry.name));

    let provider: Arc<dyn ModelProvider> = match entry.provider_type.as_str() {
        "openai" => {
            let key = api_key.ok_or_else(|| anyhow::anyhow!("提供商 {} 的 API Key 未配置", entry.name))?;
            let mut provider_config = ProviderConfig::openai(&key);
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(OpenAiProvider::new(provider_config)?)
        }
        "anthropic" => {
            let key = api_key.ok_or_else(|| anyhow::anyhow!("提供商 {} 的 API Key 未配置", entry.name))?;
            let mut provider_config = ProviderConfig::anthropic(&key);
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(AnthropicProvider::new(provider_config)?)
        }
        "ollama" => {
            let mut provider_config = ProviderConfig::ollama(&entry.model);
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(OpenAiProvider::new(provider_config)?)
        }
        _ => {
            // 其他类型默认使用 OpenAI 兼容接口
            let key = api_key.unwrap_or_default();
            let mut provider_config = ProviderConfig::openai(&key);
            provider_config.default_model = entry.model.clone();
            if let Some(ref base_url) = entry.base_url {
                provider_config.base_url = base_url.clone();
            }
            Arc::new(OpenAiProvider::new(provider_config)?)
        }
    };

    Ok(provider)
}

/// 创建工具执行器
fn create_executor(plan_mode: bool, project_dir: &str) -> Arc<ToolExecutor> {
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: project_dir.to_string(),
        plan_mode,
        skip_approval: false,
        timeout_ms: 30_000,
    };
    Arc::new(ToolExecutor::new(registry, context))
}

/// 处理斜杠命令，返回 true 表示继续 REPL，false 表示退出
async fn handle_slash_command(cmd: &str, session: &mut ReplSession) -> bool {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let command = parts[0];
    let args = parts.get(1).copied().unwrap_or("");

    match command {
        "/help" | "/h" | "/?" => {
            println!();
            println!("CnCoder 交互命令:");
            println!("  /help            显示此帮助信息");
            println!("  /exit            退出 CnCoder");
            println!("  /quit            退出 CnCoder");
            println!("  /model <name>    切换模型");
            println!("  /models          列出所有可用模型");
            println!("  /plan            切换 Plan 模式（只读）");
            println!("  /compact         手动压缩上下文");
            println!("  /think           切换扩展思考模式");
            println!("  /think <level>   设置思考级别 (low/medium/high/xhigh)");
            println!("  /status          显示当前状态");
            println!("  /clear           清空对话历史");
            println!("  /rewind [n|last] 回滚到指定检查点（默认回滚上一个）");
            println!("  /checkpoints     列出所有检查点");
            println!();
        }
        "/exit" | "/quit" | "/q" => {
            println!("再见！");
            return false;
        }
        "/model" => {
            if args.is_empty() {
                println!("当前模型: {}", session.current_model);
                println!("用法: /model <模型名称>");
                println!("示例: /model gpt-5, /model claude-sonnet-4-20250514, /model deepseek-v3");
                println!("使用 /models 查看所有可用模型");
            } else {
                    if let Err(e) = session.switch_model(args) {
                    println!("[错误] 切换模型失败: {}", e);
                }
            }
        }
        "/models" => {
            session.list_available_models();
        }
        "/plan" => {
            session.toggle_plan_mode();
        }
        "/compact" => {
            session.compact_context();
        }
        "/think" => {
            if args.is_empty() {
                session.toggle_thinking();
            } else {
                session.set_effort_level(args);
            }
        }
        "/status" => {
            session.show_status();
        }
        "/clear" => {
            session.messages.clear();
            session.total_prompt_tokens = 0;
            session.total_completion_tokens = 0;
            println!("对话历史已清空");
        }
        "/rewind" => {
            let target = if args.is_empty() { "last" } else { args };
            if let Err(e) = session.rewind_checkpoint(target).await {
                println!("[错误] 回滚失败: {}", e);
            }
        }
        "/checkpoints" => {
            session.list_checkpoints();
        }
        _ => {
            println!("未知命令: {}。输入 /help 查看可用命令", command);
        }
    }

    true
}

// =============================================================================
// 主函数
// =============================================================================

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // ── 初始化日志系统 ──
    tracing_subscriber::registry()
        .with(fmt::layer().with_target(false))
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")))
        .init();

    // ── 解析命令行参数 ──
    let cli = Cli::parse();

    // ── 打印欢迎信息 ──
    println!("╔══════════════════════════════════════════════════╗");
    println!("║          CnCoder v0.1.0-alpha                    ║");
    println!("║          中国人的编码神器                           ║");
    println!("╚══════════════════════════════════════════════════╝");
    println!();

    // ── 处理子命令 ──
    if let Some(command) = cli.command {
        match command {
            Commands::Config { action } => handle_config(action)?,
            Commands::Plugin { action } => handle_plugin(action)?,
            Commands::Session { action } => handle_session(action)?,
            Commands::Version => handle_version()?,
            Commands::Help => handle_help()?,
        }
        return Ok(());
    }

    // ── 检查更新 ──
    if cli.check_update {
        match updater::check_for_updates(env!("CARGO_PKG_VERSION")).await {
            Ok(Some(release)) => {
                println!("发现新版本: {}", release.version);
                println!("标签: {}", release.tag);
                println!("发布页面: {}", release.url);
                if !release.notes.is_empty() {
                    println!("更新说明:\n{}", release.notes);
                }
            }
            Ok(None) => {
                println!("当前已是最新版本 (v{})", env!("CARGO_PKG_VERSION"));
            }
            Err(e) => {
                eprintln!("检查更新失败: {}", e);
            }
        }
        return Ok(());
    }

    // ── Headless 模式 ──
    if let Some(prompt) = cli.headless {
        let permission_mode = headless::PermissionMode::from_str(&cli.permission_mode)
            .unwrap_or(headless::PermissionMode::AutoEdit);
        let output_format = headless::OutputFormat::from_str(&cli.output_format)
            .unwrap_or(headless::OutputFormat::Text);

        let config = headless::HeadlessConfig {
            prompt,
            max_iterations: cli.max_iterations,
            permission_mode,
            output_format,
            working_dir: cli.project.clone(),
            model: if cli.model != "gpt-5" {
                Some(cli.model.clone())
            } else {
                None
            },
        };

        let result = headless::run_headless(config).await?;
        if !result.success {
            std::process::exit(1);
        }
        return Ok(());
    }

    // ── 加载配置 ──
    let config = CnCoderConfig::load();

    // ── 确定项目目录 ──
    let project_dir = cli.project
        .clone()
        .or(config.general.project_root.clone())
        .unwrap_or_else(|| ".".to_string());

    // ── 创建模型路由器 ──
    let router = match create_router(&config, &cli.model, cli.oss) {
        Ok(r) => r,
        Err(e) => {
            println!("[错误] 创建模型路由器失败: {}", e);
            println!("提示: 请确保已设置相应的 API Key 环境变量");
            println!("  OpenAI:     设置 OPENAI_API_KEY");
            println!("  Anthropic:  设置 ANTHROPIC_API_KEY");
            println!("  或在 ~/.cncoder/config.toml 中配置 api_keys 或 [[general.providers]]");
            return Ok(());
        }
    };

    // ── 创建工具执行器 ──
    let executor = create_executor(cli.plan, &project_dir);

    // ── 确定当前模型名称 ──
    let current_model = if cli.model != "gpt-5" {
        cli.model.clone()
    } else {
        // 使用路由器默认提供商的默认模型
        router.get_provider(router.default_provider_name().unwrap_or(""))
            .map(|p| p.default_model().to_string())
            .unwrap_or_else(|| cli.model.clone())
    };

    // ── TUI 模式 ──
    if cli.tui {
        // TUI 模式暂时仍使用单个 provider
        let provider = router.get_provider(router.default_provider_name().unwrap_or(""))
            .ok_or_else(|| anyhow::anyhow!("没有可用的模型提供商"))?
            .clone();
        return tui::run_tui(provider, executor, config, current_model, cli.plan).await;
    }

    // ── 创建 REPL 会话 ──
    let mut session = ReplSession::new(router, executor, current_model, cli.plan);

    // ── 初始化检查点管理器 ──
    let abs_project_dir = std::fs::canonicalize(&project_dir)
        .unwrap_or_else(|_| PathBuf::from(&project_dir));
    match CheckpointManager::default_path(abs_project_dir) {
        Ok(manager) => {
            session.checkpoint_manager = Some(manager);
        }
        Err(e) => {
            tracing::warn!("检查点管理器初始化失败: {}，/rewind 命令将不可用", e);
        }
    }

    // ── 单次任务模式 ──
    if let Some(message) = cli.message {
        println!("📝 执行任务: {}", message);
        println!("🤖 模型: {}", session.current_model);
        if session.plan_mode {
            println!("📋 Plan Mode: 已启用（只读模式）");
        }
        println!();

        session.process_user_message(&message).await?;
        return Ok(());
    }

    // ── 交互模式 ──
    handle_interactive(&mut session).await?;

    Ok(())
}

/// 处理交互模式
async fn handle_interactive(session: &mut ReplSession) -> anyhow::Result<()> {
    println!("🔄 进入交互模式");
    println!("   模型: {}", session.current_model);
    println!("   已注册提供商: {}", session.router.provider_count());
    if session.plan_mode {
        println!("   Plan Mode: 已启用（只读模式）");
    }
    println!("   输入 /help 查看可用命令");
    println!("   输入 /exit 或按 Ctrl+C 退出");
    println!();

    // 初始化 rustyline 编辑器
    let mut rl = Editor::<(), DefaultHistory>::new()?;
    rl.set_helper(None);

    // REPL 主循环
    loop {
        let readline = rl.readline("cncoder> ");

        match readline {
            Ok(line) => {
                let trimmed = line.trim();

                // 空输入跳过
                if trimmed.is_empty() {
                    continue;
                }

                // 添加到历史
                let _ = rl.add_history_entry(trimmed);

                // 处理斜杠命令
                if trimmed.starts_with('/') {
                    if !handle_slash_command(trimmed, session).await {
                        break; // 退出命令
                    }
                    continue;
                }

                // 普通文本：发送给 Agent
                if let Err(e) = session.process_user_message(trimmed).await {
                    println!("[错误] 处理消息失败: {}", e);
                }
            }
            Err(ReadlineError::Interrupted) => {
                // Ctrl+C：退出
                println!("\n再见！");
                break;
            }
            Err(ReadlineError::Eof) => {
                // Ctrl+D：退出
                println!("\n再见！");
                break;
            }
            Err(err) => {
                println!("输入错误: {:?}", err);
                break;
            }
        }
    }

    Ok(())
}

/// 处理配置子命令
fn handle_config(action: Option<ConfigAction>) -> anyhow::Result<()> {
    match action {
        Some(ConfigAction::Show) => {
            let config = CnCoderConfig::load();
            println!("📋 当前配置:");
            println!("   提供商: {}", config.general.default_provider);
            println!("   模型: {}", config.general.default_model);
            println!("   上下文窗口: {} tokens", config.general.context_window);
            println!("   Plan Mode: {}", if config.agent.plan_mode { "开启" } else { "关闭" });
            println!("   自动审批低风险操作: {}", if config.agent.auto_approve_low_risk { "开启" } else { "关闭" });
            println!("   最大迭代次数: {}", config.agent.max_iterations);
            println!("   沙箱网络访问: {}", if config.sandbox.network_enabled { "允许" } else { "禁止" });
            println!("   沙箱严格模式: {}", if config.sandbox.strict_mode { "开启" } else { "关闭" });

            // 显示配置的提供商列表
            if config.general.providers.is_empty() {
                println!("   已配置提供商: (无，使用默认)");
            } else {
                println!("   已配置提供商:");
                for entry in &config.general.providers {
                    println!("     - {} (类型: {}, 模型: {})", entry.name, entry.provider_type, entry.model);
                }
            }

            // 显示 API Key 配置状态（不显示实际值）
            println!("   API Keys:");
            if config.api_keys.is_empty() {
                println!("     (未在配置文件中设置，使用环境变量)");
            } else {
                for key in config.api_keys.keys() {
                    println!("     {}: 已配置", key);
                }
            }
        }
        Some(ConfigAction::Set { key, value }) => {
            let mut config = CnCoderConfig::load();
            // 根据键路径设置配置项
            match key.as_str() {
                "general.default_provider" => config.general.default_provider = value.clone(),
                "general.default_model" => config.general.default_model = value.clone(),
                "general.context_window" => {
                    config.general.context_window = value.parse().map_err(|_| {
                        anyhow::anyhow!("context_window 必须是正整数")
                    })?;
                }
                "agent.max_iterations" => {
                    config.agent.max_iterations = value.parse().map_err(|_| {
                        anyhow::anyhow!("max_iterations 必须是正整数")
                    })?;
                }
                "agent.plan_mode" => {
                    config.agent.plan_mode = value.parse().map_err(|_| {
                        anyhow::anyhow!("plan_mode 必须是 true 或 false")
                    })?;
                }
                "agent.auto_approve_low_risk" => {
                    config.agent.auto_approve_low_risk = value.parse().map_err(|_| {
                        anyhow::anyhow!("auto_approve_low_risk 必须是 true 或 false")
                    })?;
                }
                "sandbox.network_enabled" => {
                    config.sandbox.network_enabled = value.parse().map_err(|_| {
                        anyhow::anyhow!("network_enabled 必须是 true 或 false")
                    })?;
                }
                "sandbox.strict_mode" => {
                    config.sandbox.strict_mode = value.parse().map_err(|_| {
                        anyhow::anyhow!("strict_mode 必须是 true 或 false")
                    })?;
                }
                k if k.starts_with("api_keys.") => {
                    let provider_name = k.strip_prefix("api_keys.").unwrap();
                    config.api_keys.insert(provider_name.to_string(), value.clone());
                }
                _ => {
                    println!("⚠️  未知配置项: {}", key);
                    println!("   支持的配置项:");
                    println!("   general.default_provider, general.default_model, general.context_window");
                    println!("   agent.max_iterations, agent.plan_mode, agent.auto_approve_low_risk");
                    println!("   sandbox.network_enabled, sandbox.strict_mode");
                    println!("   api_keys.<provider_name>");
                    return Ok(());
                }
            }

            config.save()?;
            println!("⚙️  设置 {} = {}", key, value);
            println!("   配置已保存");
        }
        Some(ConfigAction::Init) => {
            match CnCoderConfig::init() {
                Ok(path) => {
                    println!("🔧 配置文件已创建: {:?}", path);
                    println!("   你可以编辑此文件来配置 API Keys 和其他选项");
                }
                Err(e) => {
                    println!("⚠️  初始化配置失败: {}", e);
                }
            }
        }
        None => {
            println!("📋 配置管理:");
            println!("   cncoder config show              - 显示当前配置");
            println!("   cncoder config set <key> <value> - 设置配置项");
            println!("   cncoder config init              - 初始化配置文件");
            println!();
            println!("   示例:");
            println!("   cncoder config set general.default_model claude-sonnet-4-20250514");
            println!("   cncoder config set api_keys.openai sk-your-key");
        }
    }
    Ok(())
}

/// 处理插件子命令
fn handle_plugin(action: PluginAction) -> anyhow::Result<()> {
    match action {
        PluginAction::Install { name } => {
            println!("📦 安装插件: {}", name);
            println!("   (插件市场将在后续版本上线)");
        }
        PluginAction::Uninstall { name } => {
            println!("🗑️  卸载插件: {}", name);
        }
        PluginAction::List => {
            println!("📋 已安装插件:");
            println!("   (暂无已安装插件)");
        }
        PluginAction::Search { query } => {
            println!("🔍 搜索插件: {}", query);
            println!("   (插件搜索将在后续版本上线)");
        }
    }
    Ok(())
}

/// 处理会话子命令
fn handle_session(action: SessionAction) -> anyhow::Result<()> {
    match action {
        SessionAction::List => {
            println!("📋 历史会话:");
            println!("   (暂无历史会话)");
        }
        SessionAction::Delete { id } => {
            println!("🗑️  删除会话: {}", id);
        }
        SessionAction::Export { id, format } => {
            let fmt = format.unwrap_or_else(|| "json".to_string());
            println!("📤 导出会话 {} 为 {} 格式", id, fmt);
        }
    }
    Ok(())
}

/// 显示版本信息
fn handle_version() -> anyhow::Result<()> {
    println!("CnCoder v0.1.0-alpha");
    println!("构建时间: {}", env!("CARGO_PKG_VERSION"));
    println!("许可证: Apache License 2.0");
    println!();
    println!("核心引擎: cncoder-core v0.1.0-alpha");
    println!("模型层: cncoder-models v0.1.0-alpha");
    println!("工具系统: cncoder-tools v0.1.0-alpha");
    println!("安全沙箱: cncoder-sandbox v0.1.0-alpha");
    println!("插件系统: cncoder-plugins v0.1.0-alpha");
    println!();
    println!("CnCoder - 中国人的编码神器");
    Ok(())
}

/// 显示帮助
fn handle_help() -> anyhow::Result<()> {
    println!("CnCoder - 使用帮助");
    println!();
    println!("基本用法:");
    println!("  cncoder                    进入交互模式");
    println!("  cncoder -m \"消息\"         单次任务模式");
    println!("  cncoder --plan             Plan 模式（只读）");
    println!("  cncoder --model gpt-5.4    指定模型");
    println!("  cncoder --oss              使用本地模型");
    println!();
    println!("子命令:");
    println!("  cncoder config             配置管理");
    println!("  cncoder plugin             插件管理");
    println!("  cncoder session            会话管理");
    println!();
    println!("交互命令:");
    println!("  /help            显示帮助");
    println!("  /exit            退出");
    println!("  /model <name>    切换模型");
    println!("  /models          列出所有可用模型");
    println!("  /plan            切换 Plan 模式");
    println!("  /compact         压缩上下文");
    println!("  /status          显示状态");
    println!("  /clear           清空对话");
    println!("  /rewind [n|last] 回滚到指定检查点");
    println!("  /checkpoints     列出所有检查点");
    println!();
    println!("更多信息: https://github.com/cncoder-community/cncoder");
    Ok(())
}
