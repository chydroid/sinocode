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
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::convert::tool_to_definition;
use sinocode_models::provider::ModelProvider;
use sinocode_models::types::{ChatMessage, ChatRequest, ToolCall, ToolDefinition};
use sinocode_tools::executor::ToolExecutor;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Arc;
use tokio::sync::mpsc;

use crate::tui_edit;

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
    /// 需要用户审批才能执行某个工具调用
    ///
    /// 后台循环发出后即挂起，直到 `respond` 收到选择；发送端被丢弃
    /// （退出 TUI / 推理任务被 abort）时按拒绝处理，绝不默认放行。
    ApprovalRequired {
        tool: String,
        args: String,
        reason: String,
        /// 本次拒绝若能被「允许该路径」解开，这里就是执行器认下的那个路径
        ///
        /// 由 `ToolExecutor::path_grant_target` 给出，不是从参数文本里猜的：
        /// `None` 表示路径放行解不开这次的拒绝（沙箱越界、路径遍历都不查白名单），
        /// 界面此时不该提供 `[p]` 按键。
        path_target: Option<String>,
        /// 「始终允许」这次能不能真的解开拒绝
        ///
        /// 只有「按权限规则需要确认」这一类能持久化。拦下它的是安全门时
        /// （危险命令、沙箱外、受保护文件、deny 规则）allow 规则一律解不开——
        /// `check_permission` 在规则判定**之前**就跑这些检查，给了 `[s]` 就是假承诺。
        can_persist_allow: bool,
        respond: tokio::sync::oneshot::Sender<TuiApproval>,
    },
}

/// 用户对一次工具调用的选择
///
/// 语义与 core 的 `ApprovalDecision` 对齐：`Once`＝「本次允许」、`Session`＝
/// 「本会话都允许」、`Always`＝「始终允许」（`ApprovedAll`）、`Path`＝「允许该路径」
/// （`ApprovedWithPath`）。规则本身由 `ToolExecutor::approve_once` /
/// `approve_for_session` / `allow_path` 与 `runtime::add_persistent_allow_rule` 承载，
/// TUI 只做选择与展示，不另立判定。
///
/// `Always` 与 core 的落点**不同**，是有意为之：core 写 `trusted_tools.json` +
/// 沙箱命令规则，而 TUI 既没有 `AgentLoop`（`load_trusted_tools` 够不着它）也没注入
/// `sandbox_guard`——写那两处对 TUI 就是「写了没人读」。`permissions.json` 才是
/// `create_executor` 每次启动都读的那一份，授权下次真的有效。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiApproval {
    /// 仅本次放行
    Once,
    /// 本会话内同类操作都放行
    Session,
    /// 始终允许：工具名写进 `permissions.json` 的 allow 列表，重启后仍有效
    Always,
    /// 放行本次调用，并把执行器给出的那个路径加入白名单（含落盘）
    Path,
    /// 拒绝
    Reject,
}

/// 待用户回答的审批请求
#[derive(Debug)]
struct PendingApproval {
    tool: String,
    args: String,
    reason: String,
    path_target: Option<String>,
    can_persist_allow: bool,
    respond: Option<tokio::sync::oneshot::Sender<TuiApproval>>,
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
    /// 等待用户回答的审批请求（同一时刻至多一个，后台循环会挂起等待）
    pending_approval: Option<PendingApproval>,
    /// 生成期间提交的后续消息（follow-up 队列）
    ///
    /// 推理进行中按 Enter 不再被吞掉：消息进队，本轮结束后按 FIFO 自动提交。
    /// 队列在输入框标题上可见，未提交的那条可以用 Esc 取回输入框。
    follow_ups: VecDeque<String>,
    /// 剪切环：`Ctrl+K` / `Ctrl+U` / `Ctrl+W` 剪掉的片段，`Ctrl+Y` 取回最近一条
    kill_ring: tui_edit::KillRing,
    /// 撤销栈：每个会改动文本的操作前压一帧
    undo_stack: tui_edit::UndoStack,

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
    /// 等待用户审批
    AwaitingApproval,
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
            pending_approval: None,
            follow_ups: VecDeque::new(),
            kill_ring: tui_edit::KillRing::default(),
            undo_stack: tui_edit::UndoStack::default(),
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
    ///
    /// 生成期间的提交进 follow-up 队列（`drain_follow_up` 负责在本轮结束后提交），
    /// 不直接丢弃——用户不必等推理结束才能把下一件事说出口。
    fn send_message(&mut self, tx: mpsc::UnboundedSender<AppEvent>) {
        if self.input.trim().is_empty() {
            return;
        }
        if self.is_generating {
            let queued = self.input.trim().to_string();
            self.input.clear();
            self.cursor_position = 0;
            self.follow_ups.push_back(queued);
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

    /// 本轮推理结束后提交队列里的下一条
    ///
    /// 正在生成说明本轮没结束；待审批时后台循环只是**挂起**，同样不该被插队。
    /// 每次只提交一条，剩下的继续排队，避免把队列一次性灌成并发任务。
    fn drain_follow_up(&mut self, tx: &mpsc::UnboundedSender<AppEvent>) {
        if self.is_generating || self.pending_approval.is_some() || self.follow_ups.is_empty() {
            return;
        }
        if let Some(next) = self.follow_ups.pop_front() {
            self.input = next;
            self.send_message(tx.clone());
        }
    }

    /// 把队尾那条取回输入框（尚未提交的内容重新可编辑）
    fn recall_follow_up(&mut self) -> bool {
        match self.follow_ups.pop_back() {
            Some(text) => {
                self.input = text;
                // cursor_position 是字节偏移，不是字符数：中文消息用字符数会落在
                // 非字符边界上，下一次 insert_char 直接 panic。
                self.cursor_position = self.input.len();
                true
            }
            None => false,
        }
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
        // 审批优先于一切输入模式：此时后台循环正挂起等待，
        // 任何按键都不应被当成编辑操作或退出指令。
        if self.pending_approval.is_some() {
            return self.handle_approval_key(key);
        }
        match self.input_mode {
            InputMode::Normal => self.handle_normal_mode(key, tx),
            InputMode::Editing => self.handle_editing_mode(key, tx),
        }
    }

    /// 处理审批等待期间的按键：`y` 本次 / `a` 本会话 / `s` 始终 / `p` 该路径 / `n`·`Esc` 拒绝
    ///
    /// 未命中上述按键时吞掉事件（不落入编辑模式），避免用户在待审批时
    /// 误把字符打进输入框。Esc 是拒绝而非退出。
    ///
    /// `p` 只在执行器给出了可放行路径时可按（`path_grant_target`）：路径白名单
    /// 只豁免「受保护文件」这一类拒绝，按下它却仍被拒等于界面给了个假承诺。
    ///
    /// `s` 同理，只是门是 `check_permission` 而不是白名单——它跑在 allow 规则判定
    /// **之前**，危险命令、沙箱外、受保护文件、deny 规则都解不开，此时只按一次
    /// 的路由（`y`）才是诚实选项。
    fn handle_approval_key(&mut self, key: KeyEvent) -> bool {
        let (can_grant_path, can_persist_allow) = self
            .pending_approval
            .as_ref()
            .map(|pending| (pending.path_target.is_some(), pending.can_persist_allow))
            .unwrap_or((false, false));
        let decision = match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => Some(TuiApproval::Once),
            KeyCode::Char('a') | KeyCode::Char('A') => Some(TuiApproval::Session),
            KeyCode::Char('s') | KeyCode::Char('S') if can_persist_allow => {
                Some(TuiApproval::Always)
            }
            KeyCode::Char('p') | KeyCode::Char('P') if can_grant_path => Some(TuiApproval::Path),
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Some(TuiApproval::Reject),
            _ => None,
        };
        let Some(decision) = decision else {
            return true;
        };
        if let Some(pending) = self.pending_approval.as_mut() {
            if let Some(respond) = pending.respond.take() {
                // 接收端可能已随推理任务结束而 drop；发送失败也要清掉待审批状态
                let _ = respond.send(decision);
            }
        }
        // 提前清空：后台循环收到决定后会继续发后续事件，此处不清会让审批条卡住
        self.pending_approval = None;
        self.status = if self.is_generating {
            AppStatus::ToolCalling
        } else {
            AppStatus::Idle
        };
        true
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
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.delete_word_backward();
            }
            KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.kill_to_end();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.kill_to_start();
            }
            KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.yank();
            }
            KeyCode::Char('z') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.undo_edit();
            }
            KeyCode::Char(c) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    // 未绑定的 Ctrl 组合必须吞掉：否则会往输入框里打进一个
                    // 字面字符（例如 Ctrl+A 变成 'a'），这是编辑器的假输入。
                } else {
                    self.insert_char(c);
                }
            }
            KeyCode::Backspace => {
                self.delete_char();
            }
            KeyCode::Left => {
                if key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                {
                    self.move_word_left();
                } else {
                    self.move_cursor_left();
                }
            }
            KeyCode::Right => {
                if key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                {
                    self.move_word_right();
                } else {
                    self.move_cursor_right();
                }
            }
            KeyCode::Esc => {
                if self.input.is_empty() && self.recall_follow_up() {
                    // 输入框是空的，先还给用户他排队还没发出去的那条
                } else if self.input.is_empty() {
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

    /// 压一帧撤销快照——所有会改动输入文本的操作都先过这里
    fn record_undo(&mut self) {
        self.undo_stack.record(&self.input, self.cursor_position);
    }

    /// Ctrl+←：退回上一个词的起点
    fn move_word_left(&mut self) {
        self.cursor_position = tui_edit::word_start(&self.input, self.cursor_position);
    }

    /// Ctrl+→：前进到下一个词的终点
    fn move_word_right(&mut self) {
        self.cursor_position = tui_edit::word_end(&self.input, self.cursor_position);
    }

    /// Ctrl+W：删掉光标前一个词，剪下的内容进 kill ring
    fn delete_word_backward(&mut self) {
        let from = tui_edit::word_start(&self.input, self.cursor_position);
        let to = self.cursor_position;
        if from == to {
            return;
        }
        self.record_undo();
        let cut = tui_edit::cut(&mut self.input, &mut self.cursor_position, from, to);
        self.kill_ring.push(cut);
    }

    /// Ctrl+K：剪掉光标到行尾（输入框当前是单行，即文本末尾）
    fn kill_to_end(&mut self) {
        let from = self.cursor_position;
        if from >= self.input.len() {
            return;
        }
        self.record_undo();
        let to = self.input.len();
        let cut = tui_edit::cut(&mut self.input, &mut self.cursor_position, from, to);
        self.kill_ring.push(cut);
    }

    /// Ctrl+U：剪掉光标到行首
    fn kill_to_start(&mut self) {
        if self.cursor_position == 0 {
            return;
        }
        self.record_undo();
        let to = self.cursor_position;
        let cut = tui_edit::cut(&mut self.input, &mut self.cursor_position, 0, to);
        self.kill_ring.push(cut);
    }

    /// Ctrl+Y：把最近剪掉的那段贴回光标处
    fn yank(&mut self) {
        let Some(chunk) = self.kill_ring.peek().map(str::to_string) else {
            return;
        };
        self.record_undo();
        tui_edit::insert(&mut self.input, &mut self.cursor_position, &chunk);
    }

    /// Ctrl+Z：撤销上一次改动输入文本的操作
    fn undo_edit(&mut self) {
        if let Some((text, cursor)) = self.undo_stack.undo() {
            self.input = text;
            self.cursor_position = cursor;
        }
    }

    /// 在光标位置插入字符
    fn insert_char(&mut self, c: char) {
        self.record_undo();
        self.input.insert(self.cursor_position, c);
        self.cursor_position += c.len_utf8();
    }

    /// 删除光标前一个字符
    fn delete_char(&mut self) {
        if self.cursor_position > 0 {
            self.record_undo();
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
            AppEvent::ApprovalRequired {
                tool,
                args,
                reason,
                path_target,
                can_persist_allow,
                respond,
            } => {
                self.pending_approval = Some(PendingApproval {
                    tool,
                    args,
                    reason,
                    path_target,
                    can_persist_allow,
                    respond: Some(respond),
                });
                self.status = AppStatus::AwaitingApproval;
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

            // ── 审批门 ──
            // 执行器要么按权限规则要求确认（Ask），要么已准备以安全理由拒绝（Deny）。
            // 两种都先问一次用户，而不是像此前那样把错误文本塞回对话让模型反复重试。
            // 门槛用的就是执行器自己那一份规则（`check_permission` +
            // `permission_decision`），TUI 不另立一套判定。
            let gate_reason = match executor.check_permission(tool_name, &args) {
                Some(reason) => Some(reason),
                None if executor.needs_user_approval(tool_name, &args) => {
                    Some(format!("工具 '{}' 按权限规则需要你确认后执行", tool_name))
                }
                None => None,
            };
            // 「始终允许」是不是真的能一劳永逸，同样交给执行器判定：拦下这次的若是
            // 安全门（危险命令、受保护文件、沙箱外、deny 规则），allow 规则解不开，
            // 亮出 `[s]` 就是假承诺。
            let can_persist_allow =
                gate_reason.is_some() && executor.allow_rule_can_unblock(tool_name, &args);

            // 「本次允许」的临时授权：守卫在**本轮迭代结束**时 drop，
            // 不会把工具名长期留在执行器的放行集合里。
            let mut approval_grant: Option<sinocode_tools::executor::ApprovalGrant> = None;
            if let Some(reason) = gate_reason {
                // 「允许该路径」这一档只在**路径放行真能解开这次拒绝**时才给出：
                // 判定权交给执行器（`path_grant_target`），TUI 不从参数文本里猜路径。
                let path_target = executor.path_grant_target(&args);
                let (respond_tx, respond_rx) = tokio::sync::oneshot::channel();
                if tx
                    .send(AppEvent::ApprovalRequired {
                        tool: tool_name.clone(),
                        args: tc.function.arguments.clone(),
                        reason,
                        path_target: path_target.clone(),
                        can_persist_allow,
                        respond: respond_tx,
                    })
                    .is_err()
                {
                    // 界面已退出，拿不到审批：按拒绝处理，绝不默认放行
                    messages.push(ChatMessage::tool_result(
                        call_id,
                        format!("工具 '{}' 未执行：界面已退出，无法获得审批", tool_name),
                    ));
                    continue;
                }
                // 挂起等待用户按键；接收端被 drop（退出 / abort）同样视为拒绝
                let decision = respond_rx.await.unwrap_or(TuiApproval::Reject);
                match decision {
                    TuiApproval::Once => {
                        approval_grant = Some(executor.approve_once(tool_name));
                    }
                    TuiApproval::Session => {
                        executor.approve_for_session(tool_name, session_command(tool_name, &args));
                    }
                    TuiApproval::Always => {
                        // 「始终」落在 permissions.json 的 allow 列表（工具名级），
                        // 那是 create_executor 每次启动都会读的一份，所以真的跨会话有效。
                        // 命令级规则不在这里：TUI 的 executor 没注入 sandbox_guard，
                        // core 那条 `add_persistent_command_rule` 的路走不通，
                        // 命令白名单仍由 /permissions add 或 config.general.allowed_commands 管。
                        let rules = executor.permission_rules_handle();
                        if let Some(path) = crate::runtime::permissions_file_path() {
                            if let Err(e) =
                                crate::runtime::add_persistent_allow_rule(&path, &rules, tool_name)
                            {
                                // 落盘失败不回滚本次会话的放行：内存规则已经改过，
                                // 这次调用照用户的意思执行，只是下次启动还要再问一遍。
                                tracing::warn!("保存权限规则失败: {}", e);
                            }
                        }
                        // 本次仍按会话级放行：allow 规则要在下一次 `permission_decision`
                        // 里才起作用，而执行前还得过一次 `check_permission`。
                        executor.approve_for_session(tool_name, session_command(tool_name, &args));
                    }
                    TuiApproval::Path => {
                        // 用的是执行器随请求给出的那一份，界面无法改写它：
                        // 显示的授权范围与实际生效的范围必然是同一个。
                        if let Some(pattern) = path_target {
                            let ctx = executor.context();
                            ctx.allow_path(&pattern);
                            // 落盘失败不回滚本次放行：内存里已经生效，只是下次启动要重新确认
                            let root = std::path::PathBuf::from(&ctx.working_dir);
                            if let Err(e) = sinocode_core::path_allowlist::save(
                                &root,
                                &ctx.path_allowlist_snapshot(),
                            ) {
                                tracing::warn!("保存路径白名单失败: {}", e);
                            }
                            // 工具级只放行本次调用（守卫随后 drop）：路径授权不等于
                            // 把该工具触及的所有路径一并放开，也不让工具名长期留在放行集合里。
                            approval_grant = Some(executor.approve_once(tool_name));
                        }
                        // 没有可授权的路径时不做任何放行，执行器会按原拒绝返回错误。
                        // 正常走不到这里：界面只在有路径时才给出 `[p]`。
                    }
                    TuiApproval::Reject => {
                        let feedback = format!(
                            "用户拒绝执行工具 '{}'。请改用其他方式完成任务，不要重复同一调用。",
                            tool_name
                        );
                        let _ = tx.send(AppEvent::ToolCallResult {
                            name: tool_name.clone(),
                            success: false,
                            content: feedback.clone(),
                            duration_ms: 0,
                        });
                        messages.push(ChatMessage::tool_result(call_id, &feedback));
                        continue;
                    }
                }
            }

            // 执行工具
            let result = executor.execute(tool_name, &args).await;
            // 立即撤销「本次允许」：下一次同名调用必须重新问用户
            drop(approval_grant);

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

/// 「本会话都允许」时随工具一并放行的具体命令
///
/// 工具级放行不等于命令级放行：执行器的白名单门 `is_command_allowed` 仍会拦下
/// 下一条命令，所以命令类工具要把用户刚确认过的那条命令一起写进会话放行集合
/// （对齐 core AgentLoop 的 `ApprovedAll` 分支，仅覆盖命令这一维度）。
fn session_command<'a>(tool_name: &str, args: &'a serde_json::Value) -> Option<&'a str> {
    if tool_name != "run_command" && tool_name != "bash" {
        return None;
    }
    args.get("command").and_then(|v| v.as_str())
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

    // 左侧布局：标题栏 + 对话区 + 审批条 + 输入框
    // 审批条只在有待批请求时占位，否则收成 0 行，不动其余渲染函数。
    let show_approval = app.pending_approval.is_some();
    // 审批条高度是定值，多一行内容就多留一行：有「可放行路径」时若仍给 6 行，
    // 最底下的按键提示会被裁掉，用户看不到 `[p]` 也就永远不会去按它。
    let has_path_target = app
        .pending_approval
        .as_ref()
        .map(|pending| pending.path_target.is_some())
        .unwrap_or(false);
    let left_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // 标题栏
            Constraint::Min(5),    // 对话区
            if show_approval {
                Constraint::Length(if has_path_target { 7 } else { 6 })
            } else {
                Constraint::Length(0)
            },
            Constraint::Length(3), // 输入框
            Constraint::Length(1), // 快捷键提示
        ])
        .split(left_area);

    render_title_bar(f, left_layout[0], app);
    render_chat_area(f, left_layout[1], app);
    if show_approval {
        render_approval_bar(f, left_layout[2], app);
    }
    render_input_box(f, left_layout[3], app);
    render_shortcut_bar(f, left_layout[4], app);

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
        AppStatus::AwaitingApproval => "等待审批...",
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
                AppStatus::AwaitingApproval => Color::LightRed,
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

/// 渲染审批条
///
/// 显示待批工具、参数摘要与被拦原因（原因来自执行器本身，不另立一套判定），
/// 并列出三个按键。参数与原因各自截断，避免长命令撑爆固定 6 行区块。
fn render_approval_bar(f: &mut Frame, area: Rect, app: &App) {
    let Some(pending) = app.pending_approval.as_ref() else {
        return;
    };
    let clip = |text: &str, max: usize| -> String {
        if text.chars().count() <= max {
            text.to_string()
        } else {
            format!(
                "{}…",
                text.chars().take(max.saturating_sub(1)).collect::<String>()
            )
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 需要你的确认 ")
        .style(Style::default().fg(Color::LightRed));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines = vec![
        Line::from(vec![
            Span::styled("工具: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                clip(&pending.tool, 60),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("参数: ", Style::default().fg(Color::DarkGray)),
            Span::raw(clip(&pending.args, inner.width.saturating_mul(2) as usize)),
        ]),
        Line::from(vec![
            Span::styled("原因: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                clip(&pending.reason, 120),
                Style::default().fg(Color::Yellow),
            ),
        ]),
    ];
    // 有可放行路径时才多一行：用户要看得见「这次授权到底放开哪个文件」
    if let Some(target) = pending.path_target.as_ref() {
        lines.push(Line::from(vec![
            Span::styled("可放行路径: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                clip(target, inner.width.saturating_mul(2) as usize),
                Style::default().fg(Color::Cyan),
            ),
        ]));
    }
    let mut keys = vec![
        Span::styled("[y] ", Style::default().fg(Color::Green)),
        Span::raw("本次允许  "),
        Span::styled("[a] ", Style::default().fg(Color::Green)),
        Span::raw("本会话都允许  "),
    ];
    // `[s]` 与 `[p]` 都是「按了就得管用」的档位，闸门由执行器给出（见
    // `AppEvent::ApprovalRequired` 的 `can_persist_allow` / `path_target`）。
    // 键位提示保持短标签：条高按「一行提示占一行」留白，提示折行就会被裁掉。
    if pending.can_persist_allow {
        keys.push(Span::styled("[s] ", Style::default().fg(Color::Green)));
        keys.push(Span::raw("始终允许  "));
    }
    if pending.path_target.is_some() {
        keys.push(Span::styled("[p] ", Style::default().fg(Color::Green)));
        keys.push(Span::raw("允许该路径  "));
    }
    keys.push(Span::styled("[n]/Esc ", Style::default().fg(Color::Red)));
    keys.push(Span::raw("拒绝"));
    lines.push(Line::from(keys));
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// 渲染输入框
fn render_input_box(f: &mut Frame, area: Rect, app: &App) {
    let input_style = match app.input_mode {
        InputMode::Normal => Style::default().fg(Color::DarkGray),
        InputMode::Editing => Style::default().fg(Color::White),
    };

    let mut title = match app.input_mode {
        InputMode::Normal => String::from(" 按 i 进入编辑模式 "),
        InputMode::Editing => String::from(" 输入消息 (Enter 发送，生成中则排队; Esc 退出编辑) "),
    };
    if !app.follow_ups.is_empty() {
        title.push_str(&format!(
            "· 排队 {} 条，空输入时 Esc 取回 ",
            app.follow_ups.len()
        ));
    }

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
        InputMode::Editing => {
            " Enter/Ctrl+S:发送  Ctrl+←→:按词  Ctrl+W/K/U/Y/Z:编辑  Tab:面板  Ctrl+P:Plan  Ctrl+L:清屏  Ctrl+C:退出"
        }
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
    // 读回用户此前逐条确认过的路径白名单。
    // TUI 有自己的 executor，且 main.rs 里 AgentLoop 的那套装配在本函数之前就已
    // return（够不着这个 executor），所以加载必须发生在这里。
    {
        let root = std::path::PathBuf::from(&executor.context().working_dir);
        let patterns = sinocode_core::path_allowlist::load(&root);
        if !patterns.is_empty() {
            let ctx = executor.context();
            for p in &patterns {
                ctx.allow_path(p);
            }
            tracing::info!("已加载路径白名单 {} 条", patterns.len());
        }
    }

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

        // 本轮结束后提交排队的 follow-up 消息
        app.drain_follow_up(&tx);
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
                thinking_signature: None,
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
                thinking_signature: None,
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

    // ── v1.0.505：TUI 内联审批 ──
    //
    // TUI 此前零审批分支：需确认的工具在执行器内部被拒后只把错误文本塞回对话，
    // 模型反复重试，用户无从放行。下面锁死界面侧的契约（放行语义本身由
    // sinocode-tools 的 approval 测试覆盖）。

    fn test_app() -> App {
        let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, Default::default()));
        App::new(
            Arc::new(FakeThinkingProvider),
            executor,
            "fake-model".to_string(),
            false,
            200_000,
        )
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// 推入一条审批请求，返回接收决策的一端
    fn push_approval(app: &mut App) -> tokio::sync::oneshot::Receiver<TuiApproval> {
        push_approval_with(app, None, false)
    }

    /// 同上，但带上执行器认定的「可放行路径」
    ///
    /// `None` 是常态（沙箱越界、危险命令这类拒绝放不开路径），此时 `[p]` 不该可用。
    fn push_approval_with_target(
        app: &mut App,
        path_target: Option<String>,
    ) -> tokio::sync::oneshot::Receiver<TuiApproval> {
        push_approval_with(app, path_target, false)
    }

    /// 再同上，加上「始终允许能不能解开这次拒绝」
    ///
    /// 两个闸门都由执行器给出，测试里手工设定正是为了把它们各自关掉一次。
    fn push_approval_with(
        app: &mut App,
        path_target: Option<String>,
        can_persist_allow: bool,
    ) -> tokio::sync::oneshot::Receiver<TuiApproval> {
        let (respond, answered) = tokio::sync::oneshot::channel();
        app.handle_app_event(AppEvent::ApprovalRequired {
            tool: "run_command".to_string(),
            args: r#"{"command":"rm -rf target"}"#.to_string(),
            reason: "命令包含危险操作".to_string(),
            path_target,
            can_persist_allow,
            respond,
        });
        answered
    }

    #[test]
    fn approval_request_pends_and_switches_status() {
        let mut app = test_app();
        assert_eq!(app.status, AppStatus::Idle);

        push_approval(&mut app);

        assert!(app.pending_approval.is_some(), "应记住待批请求");
        assert_eq!(
            app.status,
            AppStatus::AwaitingApproval,
            "标题栏应切到等待审批，否则用户看不出循环已挂起"
        );
    }

    #[test]
    fn approval_keys_map_to_their_decisions() {
        let cases = [
            (key(KeyCode::Char('y')), TuiApproval::Once),
            (key(KeyCode::Char('Y')), TuiApproval::Once),
            (key(KeyCode::Char('a')), TuiApproval::Session),
            (key(KeyCode::Char('A')), TuiApproval::Session),
            (key(KeyCode::Char('n')), TuiApproval::Reject),
            // Esc 是拒绝，不是退出界面
            (key(KeyCode::Esc), TuiApproval::Reject),
        ];

        for (pressed, expected) in cases {
            let mut app = test_app();
            app.is_generating = true;
            let mut answered = push_approval(&mut app);
            let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

            let keep_running = app.handle_key_event(pressed, &tx);

            assert!(keep_running, "审批按键不应退出 TUI");
            assert!(
                app.pending_approval.is_none(),
                "回答后应清掉待批状态，否则审批条会卡在屏上"
            );
            assert_eq!(
                answered.try_recv().ok(),
                Some(expected),
                "{:?} 应映射到 {:?}",
                pressed.code,
                expected
            );
        }
    }

    #[test]
    fn answered_status_returns_to_tool_calling_while_generating() {
        let mut app = test_app();
        app.is_generating = true;
        let _answered = push_approval(&mut app);
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

        app.handle_key_event(key(KeyCode::Char('y')), &tx);

        assert_eq!(
            app.status,
            AppStatus::ToolCalling,
            "批准后循环继续执行工具，不应显示成空闲"
        );
    }

    #[test]
    fn unrelated_keys_do_not_leak_into_input_while_awaiting_approval() {
        let mut app = test_app();
        let mut answered = push_approval(&mut app);
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

        // 'x' 是普通字符，'i' 在正常模式下会切编辑态——审批期间都不该生效
        app.handle_key_event(key(KeyCode::Char('x')), &tx);
        app.handle_key_event(key(KeyCode::Char('i')), &tx);

        assert!(app.input.is_empty(), "审批期间的按键不应打进输入框");
        assert!(
            app.pending_approval.is_some(),
            "未命中 y/a/n/Esc 不应算作回答"
        );
        assert!(answered.try_recv().is_err(), "不应把决策提前发给后台循环");
    }

    /// `[p]` 只在执行器给出过可放行路径时才算回答
    ///
    /// 反向用例是关键：危险命令、沙箱越界这类拒绝路径放行解不开，
    /// 此时按键必须被吞掉，否则用户按下「允许该路径」却仍被拒 ——
    /// 界面等于给了一个兑现不了的承诺。
    #[test]
    fn path_key_answers_only_when_a_grant_target_exists() {
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

        let mut app = test_app();
        let mut unanswered = push_approval(&mut app);
        app.handle_key_event(key(KeyCode::Char('p')), &tx);
        assert!(
            app.pending_approval.is_some(),
            "没有可放行路径时 p 不应被当成回答"
        );
        assert!(
            unanswered.try_recv().is_err(),
            "不应把 Path 决策发给后台循环"
        );

        let mut app = test_app();
        let mut answered = push_approval_with_target(&mut app, Some("/proj/.env".to_string()));
        app.handle_key_event(key(KeyCode::Char('p')), &tx);
        assert!(app.pending_approval.is_none(), "有路径时 p 应完成回答");
        assert_eq!(answered.try_recv().ok(), Some(TuiApproval::Path));
    }

    /// `[s]` 只在 allow 规则真能解开这次拒绝时才算回答
    ///
    /// 和 `[p]` 是同一类诚实性约束，只是闸门不同：`check_permission` 先跑安全门
    /// （危险命令、受保护文件、沙箱外、deny 规则）再跑 allow 规则，
    /// 那些拒绝写进 permissions.json 也照样被拦，给了 `[s]` 就是假承诺。
    #[test]
    fn always_key_answers_only_when_the_rule_can_unblock() {
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

        let mut app = test_app();
        let mut unanswered = push_approval(&mut app);
        app.handle_key_event(key(KeyCode::Char('s')), &tx);
        assert!(
            app.pending_approval.is_some(),
            "安全门拦下的拒绝靠 allow 规则解不开，此时 s 不应被当成回答"
        );
        assert!(
            unanswered.try_recv().is_err(),
            "不应把 Always 决策发给后台循环"
        );

        let mut app = test_app();
        let mut answered = push_approval_with(&mut app, None, true);
        app.handle_key_event(key(KeyCode::Char('S')), &tx);
        assert!(
            app.pending_approval.is_none(),
            "规则放行能解开时 s 应完成回答"
        );
        assert_eq!(answered.try_recv().ok(), Some(TuiApproval::Always));
    }

    // ── 编辑内核：词移动 / kill ring / undo ──

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    /// 直接铺好输入框内容与光标（字节偏移）
    fn set_input(app: &mut App, text: &str, cursor_byte: usize) {
        app.input = text.to_string();
        app.cursor_position = cursor_byte;
    }

    #[test]
    fn ctrl_w_cuts_the_word_and_ctrl_y_puts_it_back() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        set_input(&mut app, "fix the login", 13);

        app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
        assert_eq!(app.input, "fix the ", "Ctrl+W 应删掉整个词而不是一个字符");
        assert_eq!(app.cursor_position, "fix the ".len());

        app.handle_editing_mode(ctrl(KeyCode::Char('y')), &tx);
        assert_eq!(app.input, "fix the login", "yank 应贴回刚剪掉的词");
        assert_eq!(app.cursor_position, app.input.len());
    }

    #[test]
    fn ctrl_k_and_ctrl_u_fill_the_kill_ring_newest_first() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        set_input(&mut app, "中文abc尾巴", "中文abc".len());

        // Ctrl+K 剪掉光标之后，Ctrl+U 剪掉光标之前（此时已只剩前半段）
        app.handle_editing_mode(ctrl(KeyCode::Char('k')), &tx);
        assert_eq!(app.input, "中文abc");
        app.handle_editing_mode(ctrl(KeyCode::Char('u')), &tx);
        assert_eq!(app.input, "", "Ctrl+U 剪到行首");
        assert_eq!(app.cursor_position, 0);

        // 最近剪掉的是「中文abc」，yank 先贴它
        app.handle_editing_mode(ctrl(KeyCode::Char('y')), &tx);
        assert_eq!(app.input, "中文abc");
    }

    #[test]
    fn ctrl_arrows_move_by_word() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        set_input(&mut app, "one two three", 0);

        app.handle_editing_mode(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL), &tx);
        assert_eq!(app.cursor_position, "one".len(), "Ctrl+→ 应停在词尾");

        app.handle_editing_mode(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL), &tx);
        assert_eq!(app.cursor_position, 0, "Ctrl+← 应退回词首");

        // 不带修饰键仍是逐字符移动
        app.handle_editing_mode(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &tx);
        assert_eq!(app.cursor_position, 1, "裸 → 逐字符");
    }

    #[test]
    fn ctrl_z_undoes_the_last_text_change() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        set_input(&mut app, "keep", 4);

        app.handle_editing_mode(key(KeyCode::Char('!')), &tx);
        assert_eq!(app.input, "keep!");
        app.handle_editing_mode(key(KeyCode::Backspace), &tx);
        assert_eq!(app.input, "keep");

        app.handle_editing_mode(ctrl(KeyCode::Char('z')), &tx);
        assert_eq!(app.input, "keep!", "撤销应回到删除之前");
        assert_eq!(app.cursor_position, 5);

        app.handle_editing_mode(ctrl(KeyCode::Char('z')), &tx);
        assert_eq!(app.input, "keep", "再撤一步回到敲字之前");
        assert_eq!(app.cursor_position, 4);
    }

    /// 未绑定的 Ctrl 组合必须被吞掉——否则会往输入框打进一个字母
    #[test]
    fn unbound_ctrl_combos_do_not_leak_into_input() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        set_input(&mut app, "", 0);

        for ch in ['a', 'b', 'd', 'f', 'g', 'h', 'm', 'n', 'r', 't', 'v', 'x'] {
            app.handle_editing_mode(ctrl(KeyCode::Char(ch)), &tx);
        }
        assert_eq!(app.input, "", "控制字符不该被当成可打印字符插入");
        assert!(app.undo_stack.is_empty(), "被吞掉的按键也不该留下撤销帧");
    }

    #[test]
    fn session_command_only_covers_command_tools() {
        let cmd_args = serde_json::json!({"command": "ls -la"});
        assert_eq!(session_command("run_command", &cmd_args), Some("ls -la"));
        assert_eq!(session_command("bash", &cmd_args), Some("ls -la"));
        assert_eq!(session_command("write_file", &cmd_args), None);
        assert_eq!(
            session_command("run_command", &serde_json::json!({"path": "a.txt"})),
            None,
            "没有 command 字段时不应伪造一条放行命令"
        );
    }

    /// 脚本化 provider：`chat_stream` 一律失败，逼 `run_agent_loop` 走非流式分支，
    /// 再按预置顺序返回响应（先工具调用，后纯文本收尾）。
    struct ScriptedProvider {
        replies: std::sync::Mutex<std::collections::VecDeque<ChatResponse>>,
    }

    impl ScriptedProvider {
        fn new(replies: Vec<ChatResponse>) -> Self {
            Self {
                replies: std::sync::Mutex::new(replies.into()),
            }
        }

        fn response(message: ChatMessage) -> ChatResponse {
            ChatResponse {
                id: "scripted".to_string(),
                model: "fake-model".to_string(),
                choices: vec![sinocode_models::types::Choice {
                    index: 0,
                    message,
                    finish_reason: "stop".to_string(),
                }],
                usage: Default::default(),
                thinking: None,
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for ScriptedProvider {
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            fake_cfg()
        }
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| ModelError::UnsupportedFeature("脚本响应已用完".to_string()))
        }
        async fn chat_stream(
            &self,
            _request: ChatRequest,
        ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
        {
            // 故意失败：本用例只验证工具执行前的审批门，不走流式分支
            Err(ModelError::UnsupportedFeature("强制走非流式".to_string()))
        }
    }

    fn tool_call(name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: format!("call_{}", name),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: name.to_string(),
                arguments: args.to_string(),
            },
        }
    }

    /// 端到端：需审批的工具必须先问用户，批准后真的执行，且「本次允许」不残留
    #[tokio::test]
    async fn agent_loop_asks_before_running_an_ask_rule_tool() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "审批后可以读到").unwrap();

        let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
        let context = sinocode_tools::types::ToolContext {
            working_dir: dir.path().to_string_lossy().to_string(),
            permission_rules: sinocode_tools::types::PermissionRules {
                ask: vec!["read_file".to_string()],
                ..Default::default()
            },
            ..Default::default()
        };
        let executor = Arc::new(ToolExecutor::new(registry, context));

        let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
            "",
            vec![tool_call("read_file", r#"{"path":"notes.txt"}"#)],
        ));
        let second = ScriptedProvider::response(ChatMessage::assistant("收尾"));
        let provider = Arc::new(ScriptedProvider::new(vec![first, second]));

        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let loop_executor = executor.clone();
        let handle = tokio::spawn(run_agent_loop(
            provider,
            loop_executor,
            Vec::new(),
            vec![ChatMessage::user("读一下笔记")],
            "fake-model".to_string(),
            1024,
            5,
            tx,
        ));

        // 1) 工具调用被挂起等待审批——此时绝不能已经执行出结果
        let mut saw_start = false;
        let respond = loop {
            match rx.recv().await {
                Some(AppEvent::ToolCallStart { .. }) => saw_start = true,
                Some(AppEvent::ApprovalRequired { respond, .. }) => break respond,
                Some(AppEvent::ToolCallResult { content, .. }) => {
                    panic!("未获审批就执行了工具，结果: {}", content)
                }
                Some(other) => {
                    let _ = other;
                }
                None => panic!("后台循环提前结束，未发出审批请求"),
            }
        };
        assert!(saw_start, "应先看到 ToolCallStart，让用户知道卡在哪个工具");

        // 2) 批准本次 → 工具应真的执行成功
        respond.send(TuiApproval::Once).unwrap();
        let result = loop {
            match rx.recv().await {
                Some(AppEvent::ToolCallResult {
                    name,
                    success,
                    content,
                    ..
                }) => break (name, success, content),
                Some(AppEvent::InferenceComplete { .. }) => continue,
                Some(other) => {
                    let _ = other;
                }
                None => panic!("批准后循环提前结束"),
            }
        };
        assert_eq!(result.0, "read_file");
        assert!(result.1, "批准后应执行成功，实际内容: {}", result.2);
        assert!(
            !result.2.contains("需要审批"),
            "结果不应再是审批错误文本，实际: {}",
            result.2
        );

        handle.await.unwrap();

        // 3) 「本次允许」必须已撤销：否则批准一次等于永久放行
        let args = serde_json::json!({"path": "notes.txt"});
        assert!(
            executor.needs_user_approval("read_file", &args),
            "审批守卫 drop 后 read_file 应重新要求确认"
        );
    }

    /// 端到端：用户拒绝时工具不执行，且模型收到可自我纠正的拒绝反馈
    #[tokio::test]
    async fn agent_loop_feeds_rejection_back_to_the_model() {
        let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
        let context = sinocode_tools::types::ToolContext {
            permission_rules: sinocode_tools::types::PermissionRules {
                ask: vec!["read_file".to_string()],
                ..Default::default()
            },
            ..Default::default()
        };
        let executor = Arc::new(ToolExecutor::new(registry, context));

        let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
            "",
            vec![tool_call("read_file", r#"{"path":"nope.txt"}"#)],
        ));
        let provider = Arc::new(ScriptedProvider::new(vec![
            first,
            ScriptedProvider::response(ChatMessage::assistant("好的，不读了")),
        ]));

        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let loop_executor = executor.clone();
        let handle = tokio::spawn(run_agent_loop(
            provider,
            loop_executor,
            Vec::new(),
            vec![ChatMessage::user("读一下")],
            "fake-model".to_string(),
            1024,
            5,
            tx,
        ));

        let respond = loop {
            match rx.recv().await {
                Some(AppEvent::ApprovalRequired { respond, .. }) => break respond,
                Some(AppEvent::ToolCallResult { content, .. }) => {
                    panic!("未回答就执行了工具: {}", content)
                }
                Some(other) => {
                    let _ = other;
                }
                None => panic!("未发出审批请求"),
            }
        };
        respond.send(TuiApproval::Reject).unwrap();

        let mut rejection = None;
        while let Some(ev) = rx.recv().await {
            if let AppEvent::ToolCallResult {
                success, content, ..
            } = ev
            {
                assert!(!success, "拒绝后不应报成功");
                rejection = Some(content);
                break;
            }
        }
        let text = rejection.expect("拒绝应作为工具结果反馈给模型");
        assert!(
            text.contains("拒绝"),
            "反馈应说明是用户拒绝，实际: {}",
            text
        );

        handle.await.unwrap();

        assert!(
            executor
                .context()
                .runtime_overrides
                .read()
                .unwrap()
                .is_empty(),
            "拒绝不应留下任何放行"
        );
    }

    /// 端到端：`[p]` 放开的是执行器点名的那一个受保护文件，并且真的落盘
    ///
    /// 覆盖三件此前只在 core 审批分支里成立的事：可放行路径由执行器判定
    /// （`path_grant_target`，不是界面猜参数）、只放开这一个精确路径
    /// （同项目的另一个受保护文件仍被拒）、授权写进 `<project>/.sinocode/path_allowlist.json`
    /// （否则「这次允许」下次就忘）。
    #[tokio::test]
    async fn agent_loop_path_grant_unblocks_only_the_named_file() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join(".env"), "TOKEN=abc").unwrap();
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        std::fs::write(dir.path().join("config/secret.txt"), "其它密钥").unwrap();

        let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
        let context = sinocode_tools::types::ToolContext {
            working_dir: dir.path().to_string_lossy().to_string(),
            protected_files: vec![".env".to_string(), "config/secret.txt".to_string()],
            ..Default::default()
        };
        let executor = Arc::new(ToolExecutor::new(registry, context));

        let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
            "",
            vec![tool_call("read_file", r#"{"path":".env"}"#)],
        ));
        let provider = Arc::new(ScriptedProvider::new(vec![
            first,
            ScriptedProvider::response(ChatMessage::assistant("收尾")),
        ]));

        let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
        let loop_executor = executor.clone();
        let handle = tokio::spawn(run_agent_loop(
            provider,
            loop_executor,
            Vec::new(),
            vec![ChatMessage::user("读 .env")],
            "fake-model".to_string(),
            1024,
            5,
            tx,
        ));

        let (respond, target) = loop {
            match rx.recv().await {
                Some(AppEvent::ApprovalRequired {
                    respond,
                    path_target,
                    ..
                }) => break (respond, path_target),
                Some(AppEvent::ToolCallResult { content, .. }) => {
                    panic!("未获授权就执行了工具: {}", content)
                }
                Some(_) => {}
                None => panic!("未发出审批请求"),
            }
        };
        let target = target.expect("受保护文件的拒绝应给出可放行路径");
        assert!(
            target.replace('\\', "/").to_lowercase().ends_with(".env"),
            "路径应是执行器归一化后的那个受保护文件，实际: {}",
            target
        );

        respond.send(TuiApproval::Path).unwrap();
        let result = loop {
            match rx.recv().await {
                Some(AppEvent::ToolCallResult {
                    success, content, ..
                }) => break (success, content),
                Some(_) => continue,
                None => panic!("授权后循环提前结束"),
            }
        };
        assert!(result.0, "授权该路径后应执行成功，实际: {}", result.1);

        handle.await.unwrap();

        // 落盘：只有一条，且就是那个精确文件（不是 `目录/**`）
        let saved = sinocode_core::path_allowlist::load(dir.path());
        assert_eq!(
            saved.len(),
            1,
            "应只登记用户点名的那一条，实际: {:?}",
            saved
        );
        assert!(saved[0].replace('\\', "/").to_lowercase().ends_with(".env"));

        // 范围：同项目的另一个受保护文件不受影响
        assert!(
            executor
                .check_permission(
                    "read_file",
                    &serde_json::json!({"path": "config/secret.txt"})
                )
                .is_some(),
            "路径授权不应顺带放开项目里的其它受保护文件"
        );
    }

    // ── follow-up 队列：生成期间输入可用 ──

    /// Enter 在生成中不再被吞掉，而是入队并清空输入框
    #[tokio::test]
    async fn submit_while_generating_queues_the_message() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        app.is_generating = true;
        app.input = "顺便看下测试".to_string();
        app.cursor_position = app.input.len();

        app.send_message(tx.clone());

        assert_eq!(
            app.follow_ups.back().map(String::as_str),
            Some("顺便看下测试"),
            "生成中的提交必须排队而不是丢掉"
        );
        assert!(app.input.is_empty(), "入队后输入框应立刻可用");
        assert!(app.is_generating, "入队不应打断正在进行的推理");
        assert!(
            app.messages
                .iter()
                .all(|m| m.content.as_text() != "顺便看下测试"),
            "排队中的消息不该已经进入对话历史"
        );
    }

    /// 本轮结束后按 FIFO 提交，且一次只提交一条
    #[tokio::test]
    async fn follow_ups_drain_fifo_one_per_turn() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        app.follow_ups.push_back("第一条".to_string());
        app.follow_ups.push_back("第二条".to_string());
        app.is_generating = false;

        app.drain_follow_up(&tx);

        assert_eq!(
            app.messages.last().map(|m| m.content.as_text()),
            Some("第一条".to_string()),
            "应先提交队首"
        );
        assert_eq!(app.follow_ups.len(), 1, "一次只提交一条，其余继续排队");
        assert!(app.is_generating, "提交后应重新进入生成状态");

        app.is_generating = false;
        app.drain_follow_up(&tx);
        assert_eq!(
            app.messages.last().map(|m| m.content.as_text()),
            Some("第二条".to_string())
        );
        assert!(app.follow_ups.is_empty());
    }

    /// 生成中与待审批时都不插队
    #[tokio::test]
    async fn follow_ups_do_not_jump_the_running_turn() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        app.follow_ups.push_back("别插队".to_string());

        app.is_generating = true;
        app.drain_follow_up(&tx);
        assert_eq!(app.follow_ups.len(), 1, "推理未结束不得提交队列");
        assert!(app.messages.is_empty(), "推理未结束不得提交队列");

        app.is_generating = false;
        let _answered = push_approval(&mut app);
        app.drain_follow_up(&tx);
        assert_eq!(
            app.follow_ups.len(),
            1,
            "后台循环只是挂起等待审批，队列不该抢在审批前发出去"
        );
    }

    /// 空输入时 Esc 先把排队的那条取回来，而不是直接退出编辑
    #[test]
    fn esc_recalls_a_queued_message_before_leaving_editing() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        app.follow_ups.push_back("取回我".to_string());
        app.input.clear();

        app.handle_editing_mode(key(KeyCode::Esc), &tx);

        assert_eq!(app.input, "取回我", "Esc 应把队尾取回输入框");
        assert!(app.follow_ups.is_empty());
        assert_eq!(app.input_mode, InputMode::Editing, "取回后仍在编辑模式");
        assert_eq!(
            app.cursor_position,
            app.input.len(),
            "光标应落到末尾的字节偏移"
        );
        // 取回的若是中文，光标偏移必须落在字符边界上——这里真的敲一个字，
        // 字节/字符搞混会当场 panic
        app.insert_char('，');
        assert_eq!(app.input, "取回我，");

        // 输入框非空：Esc 保持原语义，不该顺手把用户刚拿回来的内容丢掉
        app.handle_editing_mode(key(KeyCode::Esc), &tx);
        assert_eq!(app.input_mode, InputMode::Editing);
        assert_eq!(app.input, "取回我，");

        // 输入框重新清空、队列也空了以后，Esc 恢复退出编辑的语义
        app.input.clear();
        app.cursor_position = 0;
        app.handle_editing_mode(key(KeyCode::Esc), &tx);
        assert_eq!(app.input_mode, InputMode::Normal);
    }
}
