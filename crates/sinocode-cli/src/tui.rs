// =============================================================================
// SinoCode TUI - 终端用户界面
// =============================================================================
// 基于 ratatui + crossterm 实现的 TUI 界面，包含：
// - 分屏布局（标题栏、对话区、输入框、右侧面板）
// - 对话消息渲染（用户/AI/工具调用/错误）
// - Token 监控面板
// - Diff 预览面板
// - 流式模型输出实时更新
// - 快捷键支持
// =============================================================================

use sinocode_core::config::SinoCodeConfig;
use sinocode_core::convert::tool_to_definition;
use sinocode_models::provider::ModelProvider;
use sinocode_models::types::{ChatMessage, ChatRequest, ToolCall, ToolDefinition};
use sinocode_tools::executor::ToolExecutor;
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures::StreamExt;
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Gauge, Paragraph, Wrap},
    Frame, Terminal,
};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use tokio::sync::mpsc;

// =============================================================================
// TUI 事件定义
// =============================================================================

/// TUI 内部事件
///
/// 用于模型推理任务与 TUI 主循环之间的通信。
enum AppEvent {
    /// 模型流式输出增量文本
    StreamToken(String),
    /// 模型思考（推理）增量文本——用于实时展示"模型正在思考"，
    /// 避免 DeepSeek 等模型长推理阶段 TUI 无输出、光标不动被误认为卡死。
    StreamThinking(String),
    /// 模型流式输出中的工具调用增量
    StreamToolCallDelta {
        index: u32,
        id: Option<String>,
        name: Option<String>,
        arguments: Option<String>,
    },
    /// 流式输出结束
    StreamDone,
    /// 流式输出错误
    StreamError(String),
    /// 工具调用开始
    ToolCallStart { name: String, args: String },
    /// 工具调用结果
    ToolCallResult {
        name: String,
        success: bool,
        content: String,
        duration_ms: u64,
    },
    /// 非流式推理完成
    InferenceComplete {
        content: String,
        tool_calls: Vec<ToolCall>,
    },
    /// 推理错误
    InferenceError(String),
}

// =============================================================================
// 应用状态
// =============================================================================

/// 输入模式
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputMode {
    /// 普通模式（快捷键导航）
    Normal,
    /// 编辑模式（输入文本）
    Editing,
}

/// 右侧面板类型
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SidePanel {
    /// Token 监控
    Token,
    /// Diff 预览
    Diff,
    /// 隐藏
    Hidden,
}

/// 应用状态
pub struct App {
    // ── 输入状态 ──
    /// 当前输入文本
    input: String,
    /// 输入模式
    input_mode: InputMode,
    /// 光标位置
    cursor_position: usize,

    // ── 对话历史 ──
    /// 对话消息列表
    messages: Vec<ChatMessage>,
    /// 模型当前流式输出
    current_output: String,
    /// 模型当前思考（推理）内容——实时展示，正文出现后清空
    current_thinking: String,
    /// 是否正在推理中
    is_generating: bool,
    /// 后台推理任务句柄（用于检测 panic 避免"幽灵 panic"）
    inference_task: Option<tokio::task::JoinHandle<()>>,

    // ── Token 统计 ──
    /// 累计输入 Token
    total_prompt_tokens: u64,
    /// 累计输出 Token
    total_completion_tokens: u64,
    /// 上下文窗口大小
    context_window: usize,

    // ── 工具调用状态 ──
    /// 当前工具调用列表
    tool_calls: Vec<ToolCallStatus>,

    // ── Diff 预览 ──
    /// Diff 内容
    diff_content: Vec<DiffLine>,

    // ── 状态栏 ──
    /// 应用状态
    status: AppStatus,
    /// 当前模型名称
    model_name: String,
    /// 是否 Plan 模式
    plan_mode: bool,
    /// 右侧面板
    side_panel: SidePanel,

    // ── 滚动 ──
    /// 对话区滚动偏移
    scroll_offset: usize,

    // ── 模型交互 ──
    /// 模型提供商
    provider: Arc<dyn ModelProvider>,
    /// 工具执行器
    executor: Arc<ToolExecutor>,
    /// 工具定义
    tools: Vec<ToolDefinition>,
    /// 最大工具调用迭代次数
    max_tool_iterations: usize,
}

/// 工具调用状态
#[derive(Debug, Clone)]
pub struct ToolCallStatus {
    /// 工具名称
    pub name: String,
    /// 工具参数（截断显示）
    pub args_summary: String,
    /// 是否完成
    pub completed: bool,
    /// 是否成功
    pub success: bool,
    /// 结果摘要
    pub result_summary: String,
    /// 耗时（毫秒）
    pub duration_ms: u64,
}

/// 应用状态枚举
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AppStatus {
    /// 空闲
    Idle,
    /// 推理中
    Generating,
    /// 工具调用中
    ToolCalling,
    /// 错误
    Error,
}

/// Diff 行
#[derive(Debug, Clone)]
pub struct DiffLine {
    /// 行内容
    pub content: String,
    /// 行类型
    pub line_type: DiffLineType,
}

/// Diff 行类型
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DiffLineType {
    /// 上下文行
    Context,
    /// 新增行
    Added,
    /// 删除行
    Removed,
    /// 文件头
    Header,
}

impl App {
    /// 创建新的 TUI 应用
    pub fn new(
        provider: Arc<dyn ModelProvider>,
        executor: Arc<ToolExecutor>,
        model_name: String,
        plan_mode: bool,
        context_window: usize,
    ) -> Self {
        // 从工具注册表导出工具定义
        let tools = executor
            .registry()
            .all()
            .iter()
            .map(tool_to_definition)
            .collect();

        Self {
            input: String::new(),
            input_mode: InputMode::Editing,
            cursor_position: 0,
            messages: Vec::new(),
            current_output: String::new(),
            current_thinking: String::new(),
            is_generating: false,
            inference_task: None,
            total_prompt_tokens: 0,
            total_completion_tokens: 0,
            context_window,
            tool_calls: Vec::new(),
            diff_content: Vec::new(),
            status: AppStatus::Idle,
            model_name,
            plan_mode,
            side_panel: SidePanel::Hidden,
            scroll_offset: 0,
            provider,
            executor,
            tools,
            max_tool_iterations: 50,
        }
    }

    /// 发送用户消息，启动后台推理任务
    fn send_message(&mut self, tx: mpsc::UnboundedSender<AppEvent>) {
        if self.input.trim().is_empty() || self.is_generating {
            return;
        }

        // 检查上一个后台推理任务是否 panic 终止（防止"幽灵 panic"）
        // 通过非阻塞 poll 检测 JoinHandle 状态：
        // - 如果已结束且 panic，写 error 日志并重置 is_generating
        if let Some(handle) = self.inference_task.take() {
            if handle.is_finished() {
                // R14-F1: 任务已结束（可能 panic），但若未通过正常事件流重置，
                // is_generating 仍为 true 会导致 TUI 死锁（无法发送新消息）。
                // 主动重置状态，让用户能继续操作。
                if self.is_generating {
                    tracing::error!(
                        "上一个推理任务已结束但 is_generating 未重置（可能 panic），强制重置"
                    );
                    self.is_generating = false;
                    self.status = AppStatus::Idle;
                    self.current_output =
                        "[推理任务异常终止（可能 panic），已强制重置状态]".to_string();
                } else {
                    tracing::debug!("上一个推理任务已正常结束");
                }
            } else {
                // 仍运行中：保留以供后续状态检查
                self.inference_task = Some(handle);
            }
        }

        let user_message = self.input.clone();
        self.messages.push(ChatMessage::user(&user_message));
        self.input.clear();
        self.cursor_position = 0;
        self.is_generating = true;
        self.status = AppStatus::Generating;
        self.current_output.clear();
        self.current_thinking.clear();
        self.tool_calls.clear();

        // 克隆推理所需的状态
        let provider = self.provider.clone();
        let executor = self.executor.clone();
        let tools = self.tools.clone();
        let messages = self.messages.clone();
        let model_name = self.model_name.clone();
        let max_output_tokens = self.provider.max_output_tokens();
        let max_iterations = self.max_tool_iterations;

        // 启动后台推理任务并保存 JoinHandle
        // 任务 panic 会被 tokio 运行时捕获，存放在 JoinHandle 中
        // 下次 send_message / 状态重置时通过 is_finished() 暴露
        let handle = tokio::spawn(async move {
            run_agent_loop(
                provider,
                executor,
                tools,
                messages,
                model_name,
                max_output_tokens,
                max_iterations,
                tx,
            )
            .await;
        });
        self.inference_task = Some(handle);
    }

    /// 中止未完成的后台推理任务
    ///
    /// 在 TUI 退出时调用，避免推理任务在终端恢复后继续运行。
    /// abort 会让任务在下次 await 点返回 Cancelled，不会立即终止正在执行的工具命令。
    pub fn abort_inference_task(&mut self) {
        if let Some(handle) = self.inference_task.take() {
            if !handle.is_finished() {
                handle.abort();
                tracing::info!("已中止未完成的后台推理任务");
            }
        }
    }

    /// 处理键盘事件
    fn handle_key_event(&mut self, key: KeyEvent, tx: &mpsc::UnboundedSender<AppEvent>) -> bool {
        match self.input_mode {
            InputMode::Normal => self.handle_normal_mode(key, tx),
            InputMode::Editing => self.handle_editing_mode(key, tx),
        }
    }

    /// 处理普通模式按键
    fn handle_normal_mode(&mut self, key: KeyEvent, _tx: &mpsc::UnboundedSender<AppEvent>) -> bool {
        match key.code {
            KeyCode::Char('i') | KeyCode::Enter => {
                self.input_mode = InputMode::Editing;
            }
            KeyCode::Char('q') | KeyCode::Esc => {
                return false; // 退出
            }
            KeyCode::Up => {
                self.scroll_offset = self.scroll_offset.saturating_sub(1);
            }
            KeyCode::Down => {
                self.scroll_offset = self.scroll_offset.saturating_add(1);
            }
            KeyCode::PageUp => {
                self.scroll_offset = self.scroll_offset.saturating_sub(10);
            }
            KeyCode::PageDown => {
                self.scroll_offset = self.scroll_offset.saturating_add(10);
            }
            KeyCode::Tab => {
                self.side_panel = match self.side_panel {
                    SidePanel::Token => SidePanel::Diff,
                    SidePanel::Diff => SidePanel::Hidden,
                    SidePanel::Hidden => SidePanel::Token,
                };
            }
            KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.toggle_plan_mode();
            }
            KeyCode::Char('l') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.clear_screen();
            }
            _ => {}
        }
        true
    }

    /// 处理编辑模式按键
    fn handle_editing_mode(&mut self, key: KeyEvent, tx: &mpsc::UnboundedSender<AppEvent>) -> bool {
        match key.code {
            KeyCode::Enter => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    // Ctrl+Enter: 发送消息
                    self.send_message(tx.clone());
                } else {
                    // Enter: 也发送消息（单行输入模式）
                    self.send_message(tx.clone());
                }
            }
            KeyCode::Char('s') => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    // Ctrl+S: 发送消息
                    self.send_message(tx.clone());
                } else {
                    self.insert_char('s');
                }
            }
            KeyCode::Char('c') => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    // Ctrl+C: 退出
                    return false;
                } else {
                    self.insert_char('c');
                }
            }
            KeyCode::Char('l') => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.clear_screen();
                } else {
                    self.insert_char('l');
                }
            }
            KeyCode::Char('p') => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.toggle_plan_mode();
                } else {
                    self.insert_char('p');
                }
            }
            KeyCode::Char(c) => {
                self.insert_char(c);
            }
            KeyCode::Backspace => {
                self.delete_char();
            }
            KeyCode::Left => {
                self.move_cursor_left();
            }
            KeyCode::Right => {
                self.move_cursor_right();
            }
            KeyCode::Esc => {
                if self.input.is_empty() {
                    self.input_mode = InputMode::Normal;
                }
            }
            KeyCode::Up => {
                if !self.is_generating {
                    self.scroll_offset = self.scroll_offset.saturating_sub(1);
                }
            }
            KeyCode::Down => {
                if !self.is_generating {
                    self.scroll_offset = self.scroll_offset.saturating_add(1);
                }
            }
            KeyCode::PageUp => {
                self.scroll_offset = self.scroll_offset.saturating_sub(10);
            }
            KeyCode::PageDown => {
                self.scroll_offset = self.scroll_offset.saturating_add(10);
            }
            KeyCode::Tab => {
                self.side_panel = match self.side_panel {
                    SidePanel::Token => SidePanel::Diff,
                    SidePanel::Diff => SidePanel::Hidden,
                    SidePanel::Hidden => SidePanel::Token,
                };
            }
            _ => {}
        }
        true
    }

    /// 在光标位置插入字符
    fn insert_char(&mut self, c: char) {
        self.input.insert(self.cursor_position, c);
        self.cursor_position += c.len_utf8();
    }

    /// 删除光标前一个字符
    fn delete_char(&mut self) {
        if self.cursor_position > 0 {
            // 找到前一个字符的起始位置
            let prev = self.input[..self.cursor_position]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.input.drain(prev..self.cursor_position);
            self.cursor_position = prev;
        }
    }

    /// 光标左移
    fn move_cursor_left(&mut self) {
        if self.cursor_position > 0 {
            let prev = self.input[..self.cursor_position]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.cursor_position = prev;
        }
    }

    /// 光标右移
    fn move_cursor_right(&mut self) {
        if self.cursor_position < self.input.len() {
            let next = self.input[self.cursor_position..]
                .char_indices()
                .nth(1)
                .map(|(i, _)| self.cursor_position + i)
                .unwrap_or(self.input.len());
            self.cursor_position = next;
        }
    }

    /// 切换 Plan 模式
    fn toggle_plan_mode(&mut self) {
        self.plan_mode = !self.plan_mode;
        // 直接通过 Arc<RwLock<bool>> 写入，避免 Arc::get_mut 在引用计数 > 1 时静默失败
        *self
            .executor
            .context()
            .plan_mode
            .write()
            .unwrap_or_else(|e| e.into_inner()) = self.plan_mode;
    }

    /// 清屏
    fn clear_screen(&mut self) {
        self.messages.clear();
        self.current_output.clear();
        self.tool_calls.clear();
        self.diff_content.clear();
        self.total_prompt_tokens = 0;
        self.total_completion_tokens = 0;
        self.scroll_offset = 0;
    }

    /// 处理应用事件
    fn handle_app_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::StreamToken(token) => {
                // 首个正文 token 到达表示思考阶段结束，清空 thinking 区块
                if !self.current_thinking.is_empty() {
                    self.current_thinking.clear();
                }
                self.current_output.push_str(&token);
                // 自动滚动到底部
                self.scroll_offset = 0;
            }
            AppEvent::StreamThinking(thinking) => {
                self.current_thinking.push_str(&thinking);
                // 自动滚动到底部
                self.scroll_offset = 0;
            }
            AppEvent::StreamToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => {
                // 确保工具调用列表有足够空间
                while self.tool_calls.len() <= index as usize {
                    self.tool_calls.push(ToolCallStatus {
                        name: String::new(),
                        args_summary: String::new(),
                        completed: false,
                        success: false,
                        result_summary: String::new(),
                        duration_ms: 0,
                    });
                }
                let tc = &mut self.tool_calls[index as usize];
                if let Some(id) = id {
                    // 不存储 id，仅用于内部
                    let _ = id;
                }
                if let Some(name) = name {
                    tc.name = name;
                }
                if let Some(arguments) = arguments {
                    tc.args_summary.push_str(&arguments);
                    // 截断显示
                    if tc.args_summary.chars().count() > 100 {
                        tc.args_summary = format!(
                            "{}...",
                            tc.args_summary.chars().take(97).collect::<String>()
                        );
                    }
                }
            }
            AppEvent::StreamDone => {
                self.current_thinking.clear();
                // 流式输出完成，将当前输出添加到消息历史
                if !self.current_output.is_empty() || !self.tool_calls.is_empty() {
                    // 收集工具调用
                    let completed_tool_calls: Vec<ToolCall> = self
                        .tool_calls
                        .iter()
                        .enumerate()
                        .filter(|(_, tc)| !tc.name.is_empty())
                        .map(|(idx, tc)| ToolCall {
                            // R14-F2: 使用索引+名称生成唯一 ID，避免同工具多次调用时 ID 冲突
                            id: format!("call_{}_{}", idx, tc.name),
                            call_type: "function".to_string(),
                            function: sinocode_models::types::FunctionCall {
                                name: tc.name.clone(),
                                arguments: tc.args_summary.clone(),
                            },
                        })
                        .collect();

                    let assistant_msg = if completed_tool_calls.is_empty() {
                        ChatMessage::assistant(&self.current_output)
                    } else {
                        ChatMessage::assistant_with_tools(
                            &self.current_output,
                            completed_tool_calls.clone(),
                        )
                    };
                    self.messages.push(assistant_msg);

                    // 如果有工具调用，需要执行工具并继续推理
                    // 但由于流式完成时工具调用参数可能不完整，
                    // 实际的 Agent 循环在后台任务中处理
                }
                self.current_output.clear();
            }
            AppEvent::StreamError(err) => {
                self.current_thinking.clear();
                self.status = AppStatus::Error;
                self.is_generating = false;
                self.current_output = format!("[流式输出错误] {}", err);
            }
            AppEvent::ToolCallStart { name, args } => {
                self.status = AppStatus::ToolCalling;
                self.tool_calls.push(ToolCallStatus {
                    name,
                    args_summary: if args.chars().count() > 100 {
                        format!("{}...", args.chars().take(97).collect::<String>())
                    } else {
                        args
                    },
                    completed: false,
                    success: false,
                    result_summary: String::new(),
                    duration_ms: 0,
                });
            }
            AppEvent::ToolCallResult {
                name,
                success,
                content,
                duration_ms,
            } => {
                // 尝试解析 Diff 内容（在移动 content 之前）
                self.try_parse_diff(&content);

                // 更新对应的工具调用状态
                if let Some(tc) = self
                    .tool_calls
                    .iter_mut()
                    .rev()
                    .find(|tc| tc.name == name && !tc.completed)
                {
                    tc.completed = true;
                    tc.success = success;
                    tc.result_summary = if content.chars().count() > 200 {
                        format!("{}...", content.chars().take(197).collect::<String>())
                    } else {
                        content
                    };
                    tc.duration_ms = duration_ms;
                }
            }
            AppEvent::InferenceComplete {
                content,
                tool_calls,
            } => {
                self.current_thinking.clear();
                // 非流式推理完成
                // 流式路径（StreamDone）已组装 assistant 消息，此处会收到空的 InferenceComplete，
                // 跳过空内容避免重复推入空气泡
                if !content.is_empty() || !tool_calls.is_empty() {
                    let assistant_msg = if tool_calls.is_empty() {
                        ChatMessage::assistant(&content)
                    } else {
                        ChatMessage::assistant_with_tools(&content, tool_calls)
                    };
                    self.messages.push(assistant_msg);
                }
                self.current_output.clear();
                self.is_generating = false;
                self.status = AppStatus::Idle;
            }
            AppEvent::InferenceError(err) => {
                self.current_thinking.clear();
                self.status = AppStatus::Error;
                self.is_generating = false;
                self.messages
                    .push(ChatMessage::assistant(format!("[错误] {}", err)));
                self.current_output.clear();
            }
        }
    }

    /// 尝试从工具结果中解析 Diff 内容
    fn try_parse_diff(&mut self, content: &str) {
        self.diff_content.clear();

        for line in content.lines() {
            let diff_line = if line.starts_with("+++") || line.starts_with("---") {
                DiffLine {
                    content: line.to_string(),
                    line_type: DiffLineType::Header,
                }
            } else if line.starts_with('+') {
                DiffLine {
                    content: line.to_string(),
                    line_type: DiffLineType::Added,
                }
            } else if line.starts_with('-') {
                DiffLine {
                    content: line.to_string(),
                    line_type: DiffLineType::Removed,
                }
            } else {
                DiffLine {
                    content: line.to_string(),
                    line_type: DiffLineType::Context,
                }
            };
            self.diff_content.push(diff_line);
        }
    }
}

// =============================================================================
// Agent 循环（后台任务）
// =============================================================================

/// 后台 Agent 循环
///
/// 处理完整的推理 → 工具调用 → 推理循环，
/// 通过 channel 将事件发送回 TUI 主循环。
#[allow(clippy::too_many_arguments)]
async fn run_agent_loop(
    provider: Arc<dyn ModelProvider>,
    executor: Arc<ToolExecutor>,
    tools: Vec<ToolDefinition>,
    mut messages: Vec<ChatMessage>,
    model_name: String,
    max_output_tokens: u32,
    max_iterations: usize,
    tx: mpsc::UnboundedSender<AppEvent>,
) {
    let mut iteration = 0;

    loop {
        iteration += 1;
        if iteration > max_iterations {
            let _ = tx.send(AppEvent::InferenceError(format!(
                "达到最大工具调用迭代次数 ({})",
                max_iterations
            )));
            return;
        }

        // 构建推理请求
        let mut request = ChatRequest::new(&model_name, messages.clone());
        if !tools.is_empty() && provider.supports_tools() {
            request = request.with_tools(tools.clone());
        }
        request = request.with_max_tokens(max_output_tokens);

        // 尝试流式推理
        let (content, tool_calls) = match try_stream_inference(&provider, request, &tx).await {
            Ok(result) => result,
            Err(_) => {
                // 流式失败，尝试非流式
                match try_non_stream_inference(
                    &provider,
                    &model_name,
                    &messages,
                    &tools,
                    max_output_tokens,
                )
                .await
                {
                    Ok(result) => result,
                    Err(e) => {
                        let _ = tx.send(AppEvent::InferenceError(e.to_string()));
                        return;
                    }
                }
            }
        };

        // 将助手响应添加到消息历史
        let assistant_msg = if tool_calls.is_empty() {
            ChatMessage::assistant(&content)
        } else {
            ChatMessage::assistant_with_tools(&content, tool_calls.clone())
        };
        messages.push(assistant_msg);

        // 通知流式输出完成
        let _ = tx.send(AppEvent::StreamDone);

        // 如果没有工具调用，结束循环
        if tool_calls.is_empty() {
            let _ = tx.send(AppEvent::InferenceComplete {
                content: String::new(),
                tool_calls: Vec::new(),
            });
            return;
        }

        // 执行工具调用
        for tc in &tool_calls {
            let tool_name = &tc.function.name;
            let call_id = &tc.id;

            // 通知工具调用开始
            let _ = tx.send(AppEvent::ToolCallStart {
                name: tool_name.clone(),
                args: tc.function.arguments.clone(),
            });

            // 解析工具参数
            let args: serde_json::Value =
                serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::json!({}));

            // 执行工具
            let result = executor.execute(tool_name, &args).await;

            match result {
                Ok(exec_result) => {
                    let _ = tx.send(AppEvent::ToolCallResult {
                        name: tool_name.clone(),
                        success: exec_result.success,
                        content: exec_result.content.clone().unwrap_or_default(),
                        duration_ms: exec_result.duration_ms,
                    });

                    let result_content = if exec_result.success {
                        exec_result.content.unwrap_or_default()
                    } else {
                        format!(
                            "工具执行失败: {}",
                            exec_result.error.as_deref().unwrap_or("未知错误")
                        )
                    };
                    messages.push(ChatMessage::tool_result(call_id, &result_content));
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::ToolCallResult {
                        name: tool_name.clone(),
                        success: false,
                        content: e.to_string(),
                        duration_ms: 0,
                    });
                    messages.push(ChatMessage::tool_result(
                        call_id,
                        format!("工具执行错误: {}", e),
                    ));
                }
            }
        }

        // 继续循环让模型处理工具结果
    }
}

/// 尝试流式推理
async fn try_stream_inference(
    provider: &Arc<dyn ModelProvider>,
    request: ChatRequest,
    tx: &mpsc::UnboundedSender<AppEvent>,
) -> anyhow::Result<(String, Vec<ToolCall>)> {
    let stream = provider
        .chat_stream(request)
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;

    let mut content = String::new();
    let mut tool_calls_map: HashMap<u32, ToolCall> = HashMap::new();

    let mut stream = stream;
    while let Some(chunk_result) = stream.next().await {
        match chunk_result {
            Ok(chunk) => {
                for choice in chunk.choices {
                    // 处理思考（推理）增量——实时展示"模型正在思考"，
                    // 否则 DeepSeek 等模型长推理阶段 TUI 无输出、光标不动被误认为卡死
                    if let Some(thinking) = choice.delta.thinking {
                        if !thinking.is_empty() {
                            let _ = tx.send(AppEvent::StreamThinking(thinking));
                        }
                    }

                    // 处理文本增量
                    if let Some(token) = choice.delta.content {
                        content.push_str(&token);
                        let _ = tx.send(AppEvent::StreamToken(token));
                    }

                    // 处理工具调用增量
                    if let Some(deltas) = choice.delta.tool_calls {
                        for delta in deltas {
                            let _ = tx.send(AppEvent::StreamToolCallDelta {
                                index: delta.index,
                                id: delta.id.clone(),
                                name: delta.name.clone(),
                                arguments: delta.arguments.clone(),
                            });

                            let entry =
                                tool_calls_map
                                    .entry(delta.index)
                                    .or_insert_with(|| ToolCall {
                                        id: String::new(),
                                        call_type: "function".to_string(),
                                        function: sinocode_models::types::FunctionCall {
                                            name: String::new(),
                                            arguments: String::new(),
                                        },
                                    });

                            if let Some(id) = delta.id {
                                if !id.is_empty() {
                                    entry.id = id;
                                }
                            }
                            if let Some(name) = delta.name {
                                if !name.is_empty() {
                                    entry.function.name = name;
                                }
                            }
                            if let Some(args) = delta.arguments {
                                entry.function.arguments.push_str(&args);
                            }
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!("流式响应块错误: {}", e);
                let _ = tx.send(AppEvent::StreamError(e.to_string()));
            }
        }
    }

    // 按流式增量解析时的 index 键排序，恢复模型返回的工具调用原始顺序
    // （原实现按 id 字符串排序，id 可能为空或非顺序，导致参数错位）
    let mut tool_calls: Vec<(u32, ToolCall)> = tool_calls_map.into_iter().collect();
    tool_calls.sort_by_key(|(idx, _)| *idx);
    let tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();

    Ok((content, tool_calls))
}

/// 尝试非流式推理
async fn try_non_stream_inference(
    provider: &Arc<dyn ModelProvider>,
    model_name: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    max_output_tokens: u32,
) -> anyhow::Result<(String, Vec<ToolCall>)> {
    let mut request = ChatRequest::new(model_name, messages.to_vec());
    if !tools.is_empty() && provider.supports_tools() {
        request = request.with_tools(tools.to_vec());
    }
    request = request.with_max_tokens(max_output_tokens);

    let response = provider
        .chat(request)
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;

    let choice = response
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("模型返回空响应"))?;

    Ok((
        choice.message.content.as_text(),
        choice.message.tool_calls.unwrap_or_default(),
    ))
}

// =============================================================================
// 渲染
// =============================================================================

/// 渲染 TUI 界面
fn ui(f: &mut Frame, app: &App) {
    // 根据右侧面板状态决定布局
    let right_constraint = match app.side_panel {
        SidePanel::Hidden => Constraint::Min(0),
        SidePanel::Token | SidePanel::Diff => Constraint::Length(35),
    };

    // 主布局：左侧主区域 + 右侧面板
    let main_layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(100), // 左侧主区域
            right_constraint,            // 右侧面板
        ])
        .split(f.area());

    let left_area = main_layout[0];
    let right_area = main_layout[1];

    // 左侧布局：标题栏 + 对话区 + 输入框
    let left_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // 标题栏
            Constraint::Min(5),    // 对话区
            Constraint::Length(3), // 输入框
            Constraint::Length(1), // 快捷键提示
        ])
        .split(left_area);

    render_title_bar(f, left_layout[0], app);
    render_chat_area(f, left_layout[1], app);
    render_input_box(f, left_layout[2], app);
    render_shortcut_bar(f, left_layout[3], app);

    // 右侧面板
    if app.side_panel != SidePanel::Hidden {
        match app.side_panel {
            SidePanel::Token => render_token_panel(f, right_area, app),
            SidePanel::Diff => render_diff_panel(f, right_area, app),
            SidePanel::Hidden => {}
        }
    }
}

/// 渲染标题栏
fn render_title_bar(f: &mut Frame, area: Rect, app: &App) {
    let mode_str = if app.plan_mode { "Plan" } else { "Code" };
    let status_str = match app.status {
        AppStatus::Idle => "就绪",
        AppStatus::Generating => "推理中...",
        AppStatus::ToolCalling => "工具调用中...",
        AppStatus::Error => "错误",
    };

    let title = Line::from(vec![
        Span::styled(
            " SinoCode",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" v{}", env!("CARGO_PKG_VERSION")),
            Style::default().fg(Color::DarkGray),
        ),
        Span::raw(" │ "),
        Span::styled(&app.model_name, Style::default().fg(Color::Yellow)),
        Span::raw(" │ "),
        Span::styled(
            mode_str,
            Style::default()
                .fg(if app.plan_mode {
                    Color::Magenta
                } else {
                    Color::Green
                })
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" │ "),
        Span::styled(
            status_str,
            Style::default().fg(match app.status {
                AppStatus::Idle => Color::Green,
                AppStatus::Generating | AppStatus::ToolCalling => Color::Yellow,
                AppStatus::Error => Color::Red,
            }),
        ),
    ]);

    let paragraph =
        Paragraph::new(title).style(Style::default().bg(Color::DarkGray).fg(Color::White));
    f.render_widget(paragraph, area);
}

/// 渲染对话区域
fn render_chat_area(f: &mut Frame, area: Rect, app: &App) {
    let mut lines: Vec<Line> = Vec::new();

    // 渲染历史消息
    for msg in &app.messages {
        match msg.role.as_str() {
            "user" => {
                // 用户消息：绿色背景标识
                lines.push(Line::from(vec![
                    Span::styled(
                        " 你 ",
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                ]));
                for text_line in msg.content.as_text().lines() {
                    lines.push(Line::from(Span::styled(
                        text_line.to_owned(),
                        Style::default().fg(Color::Green),
                    )));
                }
                lines.push(Line::from("")); // 空行分隔
            }
            "assistant" => {
                // AI 回复：白色文本
                lines.push(Line::from(vec![
                    Span::styled(
                        " AI ",
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                ]));
                // 简单 Markdown 渲染：代码块高亮
                let mut in_code_block = false;
                for text_line in msg.content.as_text().lines() {
                    if text_line.starts_with("```") {
                        in_code_block = !in_code_block;
                        if in_code_block {
                            // 代码块开始行
                            let lang = text_line.trim_start_matches('`').trim();
                            lines.push(Line::from(Span::styled(
                                format!("┌ {} ", lang),
                                Style::default().fg(Color::DarkGray),
                            )));
                        } else {
                            lines.push(Line::from(Span::styled(
                                "└──",
                                Style::default().fg(Color::DarkGray),
                            )));
                        }
                        continue;
                    }
                    if in_code_block {
                        lines.push(Line::from(Span::styled(
                            format!("│ {}", text_line),
                            Style::default().fg(Color::Yellow),
                        )));
                    } else {
                        lines.push(Line::from(Span::styled(
                            text_line.to_owned(),
                            Style::default().fg(Color::White),
                        )));
                    }
                }
                lines.push(Line::from("")); // 空行分隔
            }
            "tool" => {
                // 工具结果：灰色文本
                lines.push(Line::from(vec![
                    Span::styled(
                        " 结果 ",
                        Style::default().fg(Color::Black).bg(Color::DarkGray),
                    ),
                    Span::raw(" "),
                ]));
                for text_line in msg.content.as_text().lines() {
                    lines.push(Line::from(Span::styled(
                        text_line.to_owned(),
                        Style::default().fg(Color::DarkGray),
                    )));
                }
                lines.push(Line::from(""));
            }
            _ => {}
        }
    }

    // 渲染工具调用状态
    for tc in &app.tool_calls {
        if tc.completed {
            let status_icon = if tc.success { "✓" } else { "✗" };
            let status_color = if tc.success { Color::Green } else { Color::Red };
            lines.push(Line::from(vec![
                Span::styled(
                    " [工具] ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{} ", tc.name), Style::default().fg(Color::Yellow)),
                Span::styled(
                    format!("{} ", status_icon),
                    Style::default().fg(status_color),
                ),
                Span::styled(
                    format!("({}ms)", tc.duration_ms),
                    Style::default().fg(Color::DarkGray),
                ),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled(
                    " [工具] ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{}({})...", tc.name, tc.args_summary),
                    Style::default().fg(Color::Yellow),
                ),
            ]));
        }
    }

    // 渲染当前思考（推理）内容——用灰色/斜体区分于 AI 正文，实时展示模型在工作
    if !app.current_thinking.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                " 🧠 思考中 ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if app.is_generating { " ●" } else { "" },
                Style::default().fg(Color::Yellow),
            ),
            Span::raw(" "),
        ]));
        for line in app.current_thinking.lines() {
            if line.trim().is_empty() {
                continue;
            }
            // 思考内容单行截断到 ~600 字符，防止超长思考占据整屏
            let trimmed: String = line.chars().take(600).collect();
            lines.push(Line::from(Span::styled(
                trimmed,
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            )));
        }
    }

    // 渲染当前流式输出
    if !app.current_output.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                " AI ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if app.is_generating { " ●" } else { "" },
                Style::default().fg(Color::Yellow),
            ),
            Span::raw(" "),
        ]));

        let mut in_code_block = false;
        for text_line in app.current_output.lines() {
            if text_line.starts_with("```") {
                in_code_block = !in_code_block;
                if in_code_block {
                    let lang = text_line.trim_start_matches('`').trim();
                    lines.push(Line::from(Span::styled(
                        format!("┌ {} ", lang),
                        Style::default().fg(Color::DarkGray),
                    )));
                } else {
                    lines.push(Line::from(Span::styled(
                        "└──",
                        Style::default().fg(Color::DarkGray),
                    )));
                }
                continue;
            }
            if in_code_block {
                lines.push(Line::from(Span::styled(
                    format!("│ {}", text_line),
                    Style::default().fg(Color::Yellow),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    text_line,
                    Style::default().fg(Color::White),
                )));
            }
        }
    }

    // 错误状态
    if app.status == AppStatus::Error && app.current_output.is_empty() {
        lines.push(Line::from(Span::styled(
            "发生错误，请检查配置或重试",
            Style::default().fg(Color::Red),
        )));
    }

    // 计算滚动
    let visible_height = area.height.saturating_sub(2) as usize; // 减去边框
    let total_lines = lines.len();
    let max_scroll = total_lines.saturating_sub(visible_height);
    let effective_scroll = app.scroll_offset.min(max_scroll);

    let chat_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(Color::DarkGray));

    let paragraph = Paragraph::new(lines)
        .block(chat_block)
        .wrap(Wrap { trim: false })
        .scroll((effective_scroll as u16, 0));

    f.render_widget(paragraph, area);
}

/// 渲染输入框
fn render_input_box(f: &mut Frame, area: Rect, app: &App) {
    let input_style = match app.input_mode {
        InputMode::Normal => Style::default().fg(Color::DarkGray),
        InputMode::Editing => Style::default().fg(Color::White),
    };

    let title = match app.input_mode {
        InputMode::Normal => " 按 i 进入编辑模式 ",
        InputMode::Editing => " 输入消息 (Enter 发送, Esc 退出编辑) ",
    };

    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_style(match app.input_mode {
            InputMode::Normal => Style::default().fg(Color::DarkGray),
            InputMode::Editing => Style::default().fg(Color::Cyan),
        })
        .title(title);

    let input = Paragraph::new(app.input.as_str())
        .style(input_style)
        .block(input_block)
        .wrap(Wrap { trim: true });

    f.render_widget(input, area);

    // 显示光标（仅编辑模式）
    if app.input_mode == InputMode::Editing {
        // 计算光标在输入框内的位置
        let input_area = area.inner(Margin {
            vertical: 0,
            horizontal: 1,
        });
        let char_index = app.input[..app.cursor_position].chars().count();
        // 兜底防止终端宽度为 0 时除零 panic，并统一 row/col 使用同一除数
        let width = (input_area.width as usize).max(1);
        let row = char_index / width;
        let col = char_index % width;

        f.set_cursor_position((input_area.x + col as u16, input_area.y + row as u16));
    }
}

/// 渲染快捷键提示栏
fn render_shortcut_bar(f: &mut Frame, area: Rect, app: &App) {
    let shortcuts = match app.input_mode {
        InputMode::Normal => " ↑↓:滚动  Tab:面板  Ctrl+P:Plan  Ctrl+L:清屏  i:编辑  q:退出",
        InputMode::Editing => " Enter/Ctrl+S:发送  Tab:面板  Ctrl+P:Plan  Ctrl+L:清屏  Ctrl+C:退出",
    };

    let paragraph =
        Paragraph::new(shortcuts).style(Style::default().fg(Color::DarkGray).bg(Color::Black));
    f.render_widget(paragraph, area);
}

/// 渲染 Token 监控面板
fn render_token_panel(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Token 监控 ");

    let inner = block.inner(area);
    f.render_widget(block, area);

    let total_tokens = app.total_prompt_tokens + app.total_completion_tokens;
    let usage_ratio = if app.context_window > 0 {
        total_tokens as f64 / app.context_window as f64
    } else {
        0.0
    };

    let prompt_ratio = if app.context_window > 0 {
        app.total_prompt_tokens as f64 / app.context_window as f64
    } else {
        0.0
    };

    let completion_ratio = if app.context_window > 0 {
        app.total_completion_tokens as f64 / app.context_window as f64
    } else {
        0.0
    };

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // 总用量
            Constraint::Length(1), // 进度条
            Constraint::Length(1), // 空行
            Constraint::Length(2), // 输入 Token
            Constraint::Length(1), // 进度条
            Constraint::Length(1), // 空行
            Constraint::Length(2), // 输出 Token
            Constraint::Length(1), // 进度条
            Constraint::Length(1), // 空行
            Constraint::Length(1), // 上下文窗口
            Constraint::Length(1), // 消息数
            Constraint::Min(0),    // 剩余空间
        ])
        .split(inner);

    // 总用量
    let total_label = Paragraph::new(Line::from(vec![
        Span::styled("总用量: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", total_tokens),
            Style::default()
                .fg(if usage_ratio > 0.8 {
                    Color::Red
                } else if usage_ratio > 0.5 {
                    Color::Yellow
                } else {
                    Color::Green
                })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" / {}", app.context_window),
            Style::default().fg(Color::DarkGray),
        ),
    ]));
    f.render_widget(total_label, layout[0]);

    // 总用量进度条
    let gauge_color = if usage_ratio > 0.8 {
        Color::Red
    } else if usage_ratio > 0.5 {
        Color::Yellow
    } else {
        Color::Green
    };
    let total_gauge = Gauge::default()
        .gauge_style(Style::default().fg(gauge_color).bg(Color::DarkGray))
        .ratio(usage_ratio.min(1.0))
        .label(format!("{:.1}%", usage_ratio * 100.0));
    f.render_widget(total_gauge, layout[1]);

    // 输入 Token
    let prompt_label = Paragraph::new(Line::from(vec![
        Span::styled("输入: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", app.total_prompt_tokens),
            Style::default().fg(Color::Blue),
        ),
    ]));
    f.render_widget(prompt_label, layout[3]);

    let prompt_gauge = Gauge::default()
        .gauge_style(Style::default().fg(Color::Blue).bg(Color::DarkGray))
        .ratio(prompt_ratio.min(1.0));
    f.render_widget(prompt_gauge, layout[4]);

    // 输出 Token
    let completion_label = Paragraph::new(Line::from(vec![
        Span::styled("输出: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", app.total_completion_tokens),
            Style::default().fg(Color::Magenta),
        ),
    ]));
    f.render_widget(completion_label, layout[6]);

    let completion_gauge = Gauge::default()
        .gauge_style(Style::default().fg(Color::Magenta).bg(Color::DarkGray))
        .ratio(completion_ratio.min(1.0));
    f.render_widget(completion_gauge, layout[7]);

    // 上下文窗口
    let window_label = Paragraph::new(Line::from(vec![
        Span::styled("窗口: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", app.context_window),
            Style::default().fg(Color::DarkGray),
        ),
    ]));
    f.render_widget(window_label, layout[9]);

    // 消息数
    let msg_label = Paragraph::new(Line::from(vec![
        Span::styled("消息: ", Style::default().fg(Color::White)),
        Span::styled(
            format!("{}", app.messages.len()),
            Style::default().fg(Color::Cyan),
        ),
    ]));
    f.render_widget(msg_label, layout[10]);
}

/// 渲染 Diff 预览面板
fn render_diff_panel(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Diff 预览 ");

    let inner = block.inner(area);
    f.render_widget(block, area);

    if app.diff_content.is_empty() {
        let placeholder = Paragraph::new("暂无 Diff 内容\n\n工具修改文件后将在此显示")
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(placeholder, inner);
        return;
    }

    let lines: Vec<Line> = app
        .diff_content
        .iter()
        .map(|dl| {
            let style = match dl.line_type {
                DiffLineType::Added => Style::default().fg(Color::Green),
                DiffLineType::Removed => Style::default().fg(Color::Red),
                DiffLineType::Header => Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
                DiffLineType::Context => Style::default().fg(Color::White),
            };
            Line::from(Span::styled(&dl.content, style))
        })
        .collect();

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(paragraph, inner);
}

// =============================================================================
// 终端恢复守卫
// =============================================================================

/// 终端状态恢复守卫
///
/// 使用 RAII 模式确保终端状态在退出时恢复。
struct TerminalGuard;

impl TerminalGuard {
    /// 初始化终端（进入 raw 模式和备用屏幕）
    fn init() -> anyhow::Result<Self> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // 恢复终端状态
        execute!(io::stdout(), LeaveAlternateScreen).unwrap_or_else(|e| {
            eprintln!("恢复终端失败: {}", e);
        });
        disable_raw_mode().unwrap_or_else(|e| {
            eprintln!("禁用 raw 模式失败: {}", e);
        });
    }
}

// =============================================================================
// TUI 主入口
// =============================================================================

/// 启动 TUI 模式
///
/// 初始化 crossterm 终端，进入事件循环：
/// 处理键盘事件 → 更新状态 → 渲染。
/// 用户发送消息时，在后台任务中调用模型，
/// 模型响应通过 channel 传回主循环更新 UI。
pub async fn run_tui(
    provider: Arc<dyn ModelProvider>,
    executor: Arc<ToolExecutor>,
    config: SinoCodeConfig,
    model_name: String,
    plan_mode: bool,
) -> anyhow::Result<()> {
    // 初始化终端
    let _guard = TerminalGuard::init()?;

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    // 创建应用状态
    let mut app = App::new(
        provider,
        executor,
        model_name,
        plan_mode,
        config.general.context_window,
    );

    // 创建事件 channel
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    // 事件循环
    loop {
        // 渲染
        terminal.draw(|f| ui(f, &app))?;

        // 处理事件（键盘 + 应用事件）
        // 使用 poll 避免阻塞，以便同时处理 channel 消息
        if event::poll(std::time::Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if !app.handle_key_event(key, &tx) {
                    break; // 退出
                }
            }
        }

        // 处理应用事件
        while let Ok(app_event) = rx.try_recv() {
            app.handle_app_event(app_event);
        }
    }

    // 退出时中止未完成的后台推理任务，避免任务在 TUI 结束后继续运行
    // （任务可能正在 await 模型响应或工具执行，abort 会让其下次 await 时返回 Cancelled）
    app.abort_inference_task();

    // TerminalGuard 的 Drop 会自动恢复终端
    Ok(())
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::error::{ModelError, ModelResult};
    use sinocode_models::provider::ProviderConfig;
    use sinocode_models::provider::ProviderType;
    use sinocode_models::types::{ChatResponse, ChatStreamChunk, DeltaMessage, StreamChoice};

    /// 内置只读 fake provider：`chat_stream` 依次产出
    /// ① 带 thinking 的 chunk；② 带 content 的 chunk。
    /// 用于端到端验证 `try_stream_inference` 会把 `delta.thinking`
    /// 转发成 `AppEvent::StreamThinking`（否则 TUI 思考阶段无输出）。
    struct FakeThinkingProvider;

    static FAKE_CFG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();
    fn fake_cfg() -> &'static ProviderConfig {
        FAKE_CFG.get_or_init(|| ProviderConfig::openai("fake-key"))
    }

    #[async_trait::async_trait]
    impl ModelProvider for FakeThinkingProvider {
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            fake_cfg()
        }
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            Err(ModelError::UnsupportedFeature("测试用".to_string()))
        }
        async fn chat_stream(
            &self,
            _request: ChatRequest,
        ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
        {
            let thinking_chunk = ChatStreamChunk {
                id: "x".into(),
                model: "fake".into(),
                choices: vec![StreamChoice {
                    index: 0,
                    delta: DeltaMessage {
                        content: None,
                        tool_calls: None,
                        thinking: Some("正在思考如何回答…".into()),
                        reasoning_content: None,
                    },
                    finish_reason: None,
                }],
                usage: None,
            };
            let content_chunk = ChatStreamChunk {
                id: "x".into(),
                model: "fake".into(),
                choices: vec![StreamChoice {
                    index: 0,
                    delta: DeltaMessage {
                        content: Some("最终答案".into()),
                        tool_calls: None,
                        thinking: None,
                        reasoning_content: None,
                    },
                    finish_reason: None,
                }],
                usage: None,
            };
            let stream: Box<
                dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send,
            > = Box::new(futures::stream::iter(vec![
                Ok::<_, ModelError>(thinking_chunk),
                Ok::<_, ModelError>(content_chunk),
            ]));
            Ok(stream)
        }
    }

    /// 端到端验证：`try_stream_inference` 必须把 `delta.thinking`
    /// 转发成 `AppEvent::StreamThinking`，同时正文仍转发为 `StreamToken`。
    #[tokio::test]
    async fn test_try_stream_inference_forwards_thinking_to_streamthinking() {
        let provider: Arc<dyn ModelProvider> = Arc::new(FakeThinkingProvider);
        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

        let req = ChatRequest::new("fake-model", vec![ChatMessage::user("hi")]);
        let (content, tool_calls) = try_stream_inference(&provider, req, &tx).await.unwrap();

        assert_eq!(content, "最终答案");
        assert!(tool_calls.is_empty());

        let mut saw_thinking = false;
        let mut saw_token = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AppEvent::StreamThinking(t) => {
                    if t == "正在思考如何回答…" {
                        saw_thinking = true;
                    }
                }
                AppEvent::StreamToken(t) if t == "最终答案" => {
                    saw_token = true;
                }
                _ => {}
            }
        }

        assert!(saw_thinking, "try_stream_inference 必须把 delta.thinking 转发成 AppEvent::StreamThinking，否则 TUI 思考阶段无输出、光标不动");
        assert!(saw_token, "正文必须以 StreamToken 转发");
    }
}
