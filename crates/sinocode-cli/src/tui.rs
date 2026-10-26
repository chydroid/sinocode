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
//
// 本模块只管「状态、事件与审批」；每一帧怎么画在子模块 `tui/render.rs`。
// 拆出去的边界正好是职责边界：渲染层读 `App`，但不改它，也不写任何判定规则。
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
use sinocode_core::task::{TaskConsumeView, TaskEventHost, TaskGraphSnapshot};
use sinocode_models::provider::ModelProvider;
use sinocode_models::types::{ChatMessage, ChatRequest, ToolCall, ToolDefinition};
use sinocode_tools::executor::ToolExecutor;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::Arc;
use tokio::sync::mpsc;

use crate::tui_edit;

/// 渲染层（见文件头：只画不改）
mod chat_doc;
pub(crate) mod keymap;
mod render;
mod render_card;
mod rows;
mod wrap;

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
    ///
    /// `call_id` 是模型给这次调用的标识（`ToolCall.id`）：卡片按它聚合，
    /// 同名工具的并发/连续调用不会互相串结果（旧版按「名字 + 未完成」倒查，
    /// 连续两次同名调用会把结果记到第一条上）。
    ToolCallStart {
        call_id: String,
        name: String,
        args: String,
    },
    /// 工具调用结果
    ///
    /// 只带 `call_id`：卡片按它精确匹配，工具名等元数据都在卡片记录上。
    ToolCallResult {
        call_id: String,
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
        /// 「本次允许 / 本会话都允许」这次能不能真的解开拒绝
        ///
        /// 由 `ToolExecutor::grant_can_unblock` 回答（两档写的是同一类放行，
        /// 判定共用一条）：拦下它的是授权短路**之前**的安全门时——危险命令、
        /// 沙箱外、路径遍历、受保护文件——临时放行同样解不开（执行器仍会按
        /// 原拒绝失败），`[y]`/`[a]` 就不该亮。
        can_grant: bool,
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
    /// `[y]`/`[a]` 这次是否真能解开拒绝（执行器 `grant_can_unblock` 的结论）
    can_grant: bool,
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
    /// 任务图（规划 M5「对外暴露」→ TUI 消费入口）
    TaskGraph,
    /// 隐藏
    Hidden,
}

// =============================================================================
// 对话区内容缓存（§9.2 #5 渲染内核统一：增量渲染）
// =============================================================================

/// 对话区内容的缓存签名
///
/// 枚举 `chat_doc::build` 读到的**每一个** `App` 状态源：签名相等当且仅当
/// 重建产物相等。漏列一个字段就是「界面冻结」级别的 bug——新增渲染状态源
/// 时必须同步这里（`debug_assert` 会在开发构建里兜住漏网场景）。
///
/// 口径说明：历史消息与已完成卡片入列后不可变，只有末条随流式增长，所以
/// 消息用「条数 + 总字节 + 末条长度」、卡片用「摘要 fold」——任何中间条目
/// 被更新（`ToolCallResult` 按 `call_id` 精确匹配）都会改变摘要。
#[derive(Debug, Clone, PartialEq)]
struct ChatCacheKey {
    messages: (usize, usize, Option<(String, usize)>),
    /// 卡片摘要：(条数, 完成数, 成功数, 参数总长, 结果总长, 耗时之和)
    cards: (usize, usize, usize, usize, usize, u64),
    /// 流式预览摘要：(条数, 名字总长, 参数总长)
    preview: (usize, usize, usize),
    expanded: (usize, usize),
    focused: Option<String>,
    thinking_len: usize,
    output_len: usize,
    is_generating: bool,
    status: AppStatus,
    /// 对话区内宽（折行宽度）：resize 触发一次重折，其余时候内容签名
    /// 未变即复用（§9.2 #6「resize 全量重绘」的正确形态）
    width: u16,
}

/// 对话区内容缓存：签名 + 上次构建的文档
struct ChatCache {
    key: ChatCacheKey,
    doc: chat_doc::ChatDocument,
}

/// 工具卡片的摘要 fold（`ChatCacheKey.cards` / `.preview` 的口径）
fn card_signature(cards: &[ToolCallStatus]) -> (usize, usize, usize, usize, usize, u64) {
    let mut sig = (cards.len(), 0usize, 0usize, 0usize, 0usize, 0u64);
    for c in cards {
        sig.1 += c.completed as usize;
        sig.2 += c.success as usize;
        sig.3 += c.args_summary.len();
        sig.4 += c.result_full.len();
        sig.5 += c.duration_ms;
    }
    sig
}

fn preview_signature(cards: &[ToolCallStatus]) -> (usize, usize, usize) {
    let mut sig = (cards.len(), 0usize, 0usize);
    for c in cards {
        sig.1 += c.name.len();
        sig.2 += c.args_summary.len();
    }
    sig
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
    /// 工具调用卡片（本会话全部，按发生顺序；渲染时挂到各自的 assistant 消息下）
    ///
    /// 不随轮次清理：`send_message` 曾在开头 clear，历史工具调用在对话流里
    /// 就没有任何痕迹（当轮状态条也被清掉）。卡片化后卡片挂在 assistant
    /// 消息下按 `msg_index` 查表，必须保留全会话。只有 `clear_screen` 才清。
    tool_calls: Vec<ToolCallStatus>,
    /// 聚焦的卡片（`call_id`）：`o`/`O` 循环切换，聚焦时 Enter/Space 切展开
    focused_card: Option<String>,
    /// 展开中的卡片（`call_id` 集合）：折叠是一行摘要，展开显示完整结果
    expanded_cards: HashSet<String>,
    /// 流式增量阶段正在拼装的工具调用预览（`StreamToolCallDelta` 到
    /// `StreamDone` 之间的临时区）：对话区末尾显示「正在生成工具调用」，
    /// StreamDone 时转正合成进 assistant 消息并清空。
    stream_tool_preview: Vec<ToolCallStatus>,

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

    // ── 任务图消费端（规划 M5「对外暴露」→ TUI 接入）──
    /// 会话 ID（任务图面板标题用；None = 未启用会话保存）
    session_id: Option<String>,
    /// 只读消费视图（等价 Pi `watchTaskGraph`）；None = 未装配
    task_consume: Option<TaskConsumeView>,
    /// 增量流订阅接收端（规划 §M3 验收第 3 条：成功推进推新快照）
    task_rx: Option<tokio::sync::watch::Receiver<TaskGraphSnapshot>>,
    /// 宿主句柄（按引用计数挂图；必须存活整个事件循环，卸载后订阅自动失效）
    #[allow(dead_code)]
    task_host: Option<std::sync::Arc<sinocode_core::task::TaskEventHost>>,

    // ── 滚动 ──
    /// 对话区滚动偏移
    scroll_offset: usize,

    // ── 键位表（§9.2 #4 键位配置化）──
    /// 生效键位（默认表 + keybindings.json 覆盖）
    keymap: keymap::Keymap,

    // ── 对话区内容缓存（§9.2 #5 增量渲染）──
    /// 签名未变时复用上次构建的 `ChatDocument`，`draw` 之前由
    /// `sync_chat_cache` 刷新；渲染层只读它（「只画不改」的约定不破）。
    chat_cache: ChatCache,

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

/// 工具调用状态（对话流里的工具卡片）
///
/// 渲染时挂在**发起它的 assistant 消息**之下（按 `call_id` 与
/// `ChatMessage.tool_calls[].id` 对齐），不进入 `App.messages`——那个列表
/// 会整个克隆发给模型，显示用的记录混进去就是重复的 tool 消息。
#[derive(Debug, Clone)]
pub struct ToolCallStatus {
    /// 模型给这次调用的标识（`ToolCall.id`，run_agent_loop 重写为
    /// `t{iteration}:{idx}` 会话唯一键，跨轮不撞）
    pub call_id: String,
    /// 发起本次调用的 assistant 消息在 `App.messages` 中的下标——渲染挂靠键。
    ///
    /// 不用消息里的 `tool_calls[].id` 对齐：App 侧 StreamDone 组装消息与
    /// run_agent_loop 重写 id 是两个时刻，靠 id 会吃两侧不同源的问题；
    /// 卡片创建时最后一条消息就是刚入列的 assistant 消息，直接记下标。
    pub msg_index: usize,
    /// 工具名称
    pub name: String,
    /// 工具参数（截断显示）
    pub args_summary: String,
    /// 是否完成
    pub completed: bool,
    /// 是否成功
    pub success: bool,
    /// 结果摘要（折叠态不用它，保留给 diff 面板等旧消费方）
    pub result_summary: String,
    /// 结果全文（展开态显示，渲染层再做行数/字符上限）
    pub result_full: String,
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
            focused_card: None,
            expanded_cards: HashSet::new(),
            stream_tool_preview: Vec::new(),
            diff_content: Vec::new(),
            status: AppStatus::Idle,
            model_name,
            plan_mode,
            side_panel: SidePanel::Hidden,
            session_id: None,
            task_consume: None,
            task_rx: None,
            task_host: None,
            scroll_offset: 0,
            keymap: keymap::Keymap::default_map(),
            chat_cache: ChatCache {
                key: ChatCacheKey {
                    messages: (0, 0, None),
                    cards: (0, 0, 0, 0, 0, 0),
                    preview: (0, 0, 0),
                    expanded: (0, 0),
                    focused: None,
                    thinking_len: 0,
                    output_len: 0,
                    is_generating: false,
                    status: AppStatus::Idle,
                    width: 0,
                },
                doc: chat_doc::ChatDocument {
                    rows: Vec::new(),
                    card_rows: Vec::new(),
                },
            },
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
        // 流式预览区是临时态：正常已被 StreamDone 转正/清空，这里防御残留
        self.stream_tool_preview.clear();
        // tool_calls 不清：卡片挂在各自的 assistant 消息下按 msg_index 查表，
        // 清掉历史轮的记录，对话流里的工具调用就只剩当轮有痕迹。
        // 聚焦/展开态同理保留——用户翻历史时展开的卡片不该自己合上。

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
    /// 四个放行档位的可用性**全部由执行器回答**，按键按不了就吞掉，不给
    /// 「按了不生效」的假承诺：
    /// - `p` 只在执行器给出了可放行路径时可按（`path_grant_target`）：路径白名单
    ///   只豁免「受保护文件」这一类拒绝，按下它却仍被拒等于界面给了个假承诺。
    /// - `s` 的门是 `allow_rule_can_unblock`：allow 规则跑在安全门**之后**，
    ///   危险命令、沙箱外、受保护文件、deny 规则解不开；命令白名单门它也解不开。
    /// - `y`/`a` 的门是 `grant_can_unblock`（两档共用，差别只在生命周期）：
    ///   临时放行解不开授权短路**之前**的安全门。
    fn handle_approval_key(&mut self, key: KeyEvent) -> bool {
        let (can_grant, can_grant_path, can_persist_allow) = self
            .pending_approval
            .as_ref()
            .map(|pending| {
                (
                    pending.can_grant,
                    pending.path_target.is_some(),
                    pending.can_persist_allow,
                )
            })
            .unwrap_or((false, false, false));
        let decision = match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') if can_grant => Some(TuiApproval::Once),
            KeyCode::Char('a') | KeyCode::Char('A') if can_grant => Some(TuiApproval::Session),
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

    /// 刷新对话区内容缓存（每帧 `draw` 之前由主循环调用一次）
    ///
    /// 签名未变时零成本复用：长会话下「每帧全量重建 `Vec<Line>`」的根因
    /// （§9.9 边界 1）收敛为「内容变化才重建」。渲染层只读 `chat_cache`，
    /// 不改状态——缓存归属状态侧，分层约定不破。
    fn sync_chat_cache(&mut self, width: u16) {
        let key = self.chat_cache_key(width);
        if self.chat_cache.key != key {
            let doc = chat_doc::build(self, width as usize);
            self.chat_cache = ChatCache { key, doc };
        }
    }

    /// 当前状态的内容签名（对照 `ChatCacheKey` 字段注释核对覆盖面）
    ///
    /// `width` 由调用方传（对话区内宽——布局的派生值，`App` 不持有终端尺寸）；
    /// 折行宽度变化本身就是重建信号（§9.2 #6 的 resize 语义）。
    fn chat_cache_key(&self, width: u16) -> ChatCacheKey {
        ChatCacheKey {
            messages: chat_doc::messages_signature(&self.messages),
            cards: card_signature(&self.tool_calls),
            preview: preview_signature(&self.stream_tool_preview),
            expanded: (
                self.expanded_cards.len(),
                self.expanded_cards.iter().map(|s| s.len()).sum(),
            ),
            focused: self.focused_card.clone(),
            thinking_len: self.current_thinking.len(),
            output_len: self.current_output.len(),
            is_generating: self.is_generating,
            status: self.status,
            width,
        }
    }

    /// 处理普通模式按键
    /// 聚焦下一张（`o`）或上一张（`O`）工具卡片，循环
    ///
    /// 卡片顺序即 `tool_calls` 的发生顺序；没有卡片时聚焦自然清空。
    fn focus_card(&mut self, forward: bool) {
        if self.tool_calls.is_empty() {
            self.focused_card = None;
            return;
        }
        let ids: Vec<&String> = self.tool_calls.iter().map(|c| &c.call_id).collect();
        let next = match &self.focused_card {
            None => {
                if forward {
                    0
                } else {
                    ids.len() - 1
                }
            }
            Some(current) => {
                let idx = ids.iter().position(|id| *id == current).unwrap_or(0);
                if forward {
                    (idx + 1) % ids.len()
                } else {
                    (idx + ids.len() - 1) % ids.len()
                }
            }
        };
        self.focused_card = Some(ids[next].clone());
        // 聚焦滚动联动（§9.12 边界 1）：把卡片首行滚到视口顶部。
        // 口径是逻辑行——Paragraph 的滚动按 wrap 后物理行走，卡片上方内容
        // 折行时实际会滚过头（卡片更靠下），精确口径等折行归属定案
        // （复刻 wrap 或自管折行，§9.13 边界 1 同源）。行号来自上次构建的
        // 文档，流式变化期最多滞后一帧。
        if let Some(row) = self.chat_cache.doc.card_row(ids[next]) {
            self.scroll_offset = row;
        }
    }

    /// 切换聚焦卡片的展开/折叠（聚焦态按 Enter 或 Space）
    fn toggle_focused_card(&mut self) {
        if let Some(id) = &self.focused_card {
            let id = id.clone();
            if !self.expanded_cards.remove(&id) {
                self.expanded_cards.insert(id);
            }
        }
    }

    fn handle_normal_mode(&mut self, key: KeyEvent, _tx: &mpsc::UnboundedSender<AppEvent>) -> bool {
        use keymap::TuiAction;

        // 聚焦中的卡片先接管按键：Esc 是取消聚焦而不是退出（未聚焦时 Esc 仍退出），
        // Enter/Space 切展开而不是进编辑模式。Esc 是语义锚不可配置；
        // 展开键走键位表（ToggleCardExpand 与 EnterEdit 共享 enter 是
        // 状态相关的合法绑定，冲突检测按焦点分组隔离）。
        if self.focused_card.is_some() {
            if key.code == KeyCode::Esc {
                self.focused_card = None;
                return true;
            }
            if self.keymap.is(&key, TuiAction::ToggleCardExpand) {
                self.toggle_focused_card();
                return true;
            }
        }
        // 动作分发的顺序与原 match 分支一致（优先级不变量）
        if self.keymap.is(&key, TuiAction::EnterEdit) {
            self.input_mode = InputMode::Editing;
        } else if self.keymap.is(&key, TuiAction::Quit) || key.code == KeyCode::Esc {
            return false; // 退出（Esc 是语义锚，不进键位表）
        } else if self.keymap.is(&key, TuiAction::ScrollUp) {
            self.scroll_offset = self.scroll_offset.saturating_sub(1);
        } else if self.keymap.is(&key, TuiAction::ScrollDown) {
            self.scroll_offset = self.scroll_offset.saturating_add(1);
        } else if self.keymap.is(&key, TuiAction::PageUp) {
            self.scroll_offset = self.scroll_offset.saturating_sub(10);
        } else if self.keymap.is(&key, TuiAction::PageDown) {
            self.scroll_offset = self.scroll_offset.saturating_add(10);
        } else if self.keymap.is(&key, TuiAction::FocusNextCard) {
            self.focus_card(true);
        } else if self.keymap.is(&key, TuiAction::FocusPrevCard) {
            self.focus_card(false);
        } else if self.keymap.is(&key, TuiAction::CyclePanel) {
            self.side_panel = match self.side_panel {
                SidePanel::Token => SidePanel::Diff,
                SidePanel::Diff => SidePanel::TaskGraph,
                SidePanel::TaskGraph => SidePanel::Hidden,
                SidePanel::Hidden => SidePanel::Token,
            };
        } else if self.keymap.is(&key, TuiAction::TogglePlan) {
            self.toggle_plan_mode();
        } else if self.keymap.is(&key, TuiAction::ClearScreen) {
            self.clear_screen();
        }
        true
    }

    /// 处理编辑模式按键
    ///
    /// 与 Normal 模式共用一张键位表（§9.17）。动作分发顺序与原 `match`
    /// 分支一致，保证「先命中的动作优先」这一既有优先级不变。
    /// Esc（取回排队消息/退出编辑）是语义锚；字符输入、Backspace、
    /// 裸左右键是编辑器物理层——都不进键位表。
    fn handle_editing_mode(&mut self, key: KeyEvent, tx: &mpsc::UnboundedSender<AppEvent>) -> bool {
        use keymap::TuiAction;

        if self.keymap.is(&key, TuiAction::Send) {
            self.send_message(tx.clone());
        } else if self.keymap.is(&key, TuiAction::InsertNewline) {
            // 多行输入（§9.18）：换行是普通字符插入，undo 帧由 insert_char 压
            self.insert_char('\n');
        } else if self.keymap.is(&key, TuiAction::QuitEditing) {
            return false;
        } else if self.keymap.is(&key, TuiAction::ClearScreen) {
            self.clear_screen();
        } else if self.keymap.is(&key, TuiAction::TogglePlan) {
            self.toggle_plan_mode();
        } else if self.keymap.is(&key, TuiAction::CyclePanel) {
            self.side_panel = match self.side_panel {
                SidePanel::Token => SidePanel::Diff,
                SidePanel::Diff => SidePanel::TaskGraph,
                SidePanel::TaskGraph => SidePanel::Hidden,
                SidePanel::Hidden => SidePanel::Token,
            };
        } else if self.keymap.is(&key, TuiAction::DeleteWord) {
            self.delete_word_backward();
        } else if self.keymap.is(&key, TuiAction::KillToEnd) {
            self.kill_to_end();
        } else if self.keymap.is(&key, TuiAction::KillToStart) {
            self.kill_to_start();
        } else if self.keymap.is(&key, TuiAction::Yank) {
            self.yank();
        } else if self.keymap.is(&key, TuiAction::Undo) {
            self.undo_edit();
        } else if self.keymap.is(&key, TuiAction::WordLeft) {
            self.move_word_left();
        } else if self.keymap.is(&key, TuiAction::WordRight) {
            self.move_word_right();
        } else if self.keymap.is(&key, TuiAction::ScrollUp) {
            if !self.is_generating {
                self.scroll_offset = self.scroll_offset.saturating_sub(1);
            }
        } else if self.keymap.is(&key, TuiAction::ScrollDown) {
            if !self.is_generating {
                self.scroll_offset = self.scroll_offset.saturating_add(1);
            }
        } else if self.keymap.is(&key, TuiAction::PageUp) {
            self.scroll_offset = self.scroll_offset.saturating_sub(10);
        } else if self.keymap.is(&key, TuiAction::PageDown) {
            self.scroll_offset = self.scroll_offset.saturating_add(10);
        } else {
            match key.code {
                KeyCode::Char(c) => {
                    if !key.modifiers.contains(KeyModifiers::CONTROL) {
                        self.insert_char(c);
                    }
                    // 未绑定的 Ctrl 组合必须吞掉：否则会往输入框里打进一个
                    // 字面字符（例如 Ctrl+A 变成 'a'），这是编辑器的假输入。
                }
                KeyCode::Backspace => {
                    self.delete_char();
                }
                KeyCode::Left => {
                    // 带 Ctrl/Alt 却没命中 WordLeft（例如被用户重绑掉）时
                    // 不降级成逐字符移动——按住修饰键的按键不该改变语义。
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    {
                        self.move_cursor_left();
                    }
                }
                KeyCode::Right => {
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    {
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
                _ => {}
            }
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

    /// Ctrl+K：剪掉光标到行尾（多行输入下「行尾」= 本行 `\n` 之前；
    /// 光标恰在行尾时剪掉 `\n` 与下一行拼接——Emacs `kill-line` 语义，
    /// 连按两次清空当前行。单行输入下行为与旧实现完全一致）
    fn kill_to_end(&mut self) {
        let rest = &self.input[self.cursor_position..];
        let to = match rest.find('\n') {
            Some(0) => self.cursor_position + 1,
            Some(i) => self.cursor_position + i,
            None => self.input.len(),
        };
        if to <= self.cursor_position {
            return;
        }
        self.record_undo();
        let from = self.cursor_position;
        let cut = tui_edit::cut(&mut self.input, &mut self.cursor_position, from, to);
        self.kill_ring.push(cut);
    }

    /// Ctrl+U：剪掉光标到行首（多行输入下「行首」= 上一 `\n` 之后；
    /// 光标恰在行首时剪掉前面的 `\n`——与 kill_to_end 对称）
    fn kill_to_start(&mut self) {
        if self.cursor_position == 0 {
            return;
        }
        let head = &self.input[..self.cursor_position];
        let from = match head.rfind('\n') {
            Some(i) if i == head.len() - 1 => i,
            Some(i) => i + 1,
            None => 0,
        };
        if from >= self.cursor_position {
            return;
        }
        self.record_undo();
        let to = self.cursor_position;
        let cut = tui_edit::cut(&mut self.input, &mut self.cursor_position, from, to);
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
        self.focused_card = None;
        self.expanded_cards.clear();
        self.stream_tool_preview.clear();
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
                // 流式增量进**预览区**，不直接进卡片表：卡片的正式记录由
                // ToolCallStart 创建（那时才有 run_agent_loop 重写过的会话唯一
                // call_id 与挂靠的 assistant 消息下标）。delta 的 index 是本轮
                // 响应内的序号，预览区按它对位。
                let id = id.filter(|s| !s.is_empty());
                while self.stream_tool_preview.len() <= index as usize {
                    self.stream_tool_preview.push(ToolCallStatus {
                        call_id: String::new(),
                        msg_index: 0,
                        name: String::new(),
                        args_summary: String::new(),
                        completed: false,
                        success: false,
                        result_summary: String::new(),
                        result_full: String::new(),
                        duration_ms: 0,
                    });
                }
                let tc = &mut self.stream_tool_preview[index as usize];
                if let Some(id) = id {
                    tc.call_id = id;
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
                if !self.current_output.is_empty()
                    || self
                        .stream_tool_preview
                        .iter()
                        .any(|tc| !tc.name.is_empty())
                {
                    // 从预览区收集本轮工具调用。id 用占位合成值即可：消息里的
                    // tool_calls 只表达「这条回复发起了哪些调用」，渲染挂靠走
                    // 卡片的 msg_index，真正的会话唯一键由 ToolCallStart 带来。
                    let completed_tool_calls: Vec<ToolCall> = self
                        .stream_tool_preview
                        .iter()
                        .filter(|tc| !tc.name.is_empty())
                        .map(|tc| ToolCall {
                            id: String::new(),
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
                self.stream_tool_preview.clear();
                self.current_output.clear();
            }
            AppEvent::StreamError(err) => {
                self.current_thinking.clear();
                self.status = AppStatus::Error;
                self.is_generating = false;
                self.stream_tool_preview.clear();
                self.current_output = format!("[流式输出错误] {}", err);
            }
            AppEvent::ToolCallStart {
                call_id,
                name,
                args,
            } => {
                self.status = AppStatus::ToolCalling;
                // 挂靠键：此刻最后一条消息就是刚入列的 assistant 消息
                //（StreamDone/InferenceComplete 先 push、ToolCallStart 后到）。
                // 兜底：消息列表尾部不是 assistant 时指向下一条的位置（非流式
                // 回退补 push 前的间隙），保证卡片分组键的稳定性。
                let msg_index = match self.messages.last() {
                    Some(m) if m.role == "assistant" => self.messages.len() - 1,
                    _ => self.messages.len(),
                };
                self.tool_calls.push(ToolCallStatus {
                    call_id,
                    msg_index,
                    name,
                    args_summary: if args.chars().count() > 100 {
                        format!("{}...", args.chars().take(97).collect::<String>())
                    } else {
                        args
                    },
                    completed: false,
                    success: false,
                    result_summary: String::new(),
                    result_full: String::new(),
                    duration_ms: 0,
                });
            }
            AppEvent::ToolCallResult {
                call_id,
                success,
                content,
                duration_ms,
            } => {
                // 尝试解析 Diff 内容（在移动 content 之前）
                self.try_parse_diff(&content);

                // 按 call_id 精确匹配（同名工具的多次调用各归各的卡片）
                if let Some(tc) = self
                    .tool_calls
                    .iter_mut()
                    .rev()
                    .find(|tc| tc.call_id == call_id)
                {
                    tc.completed = true;
                    tc.success = success;
                    tc.result_summary = if content.chars().count() > 200 {
                        format!("{}...", content.chars().take(197).collect::<String>())
                    } else {
                        content.clone()
                    };
                    tc.result_full = content;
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
                can_grant,
                respond,
            } => {
                self.pending_approval = Some(PendingApproval {
                    tool,
                    args,
                    reason,
                    path_target,
                    can_persist_allow,
                    can_grant,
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
    // 非流式回退标记：回退路径的正文没经过 StreamToken/current_output，
    // 结束时要靠 InferenceComplete 载荷把正文带回 App.messages（流式路径
    // StreamDone 已组装，空载防重复）。
    let mut non_stream_fallback = false;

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
                non_stream_fallback = true;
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

        // 统一重写调用 id 为会话唯一键 `t{iteration}:{idx}`——卡片事件、局部
        // 消息的 tool_call_id 配对、渲染挂靠全部同源。provider 的 delta id
        // 可能为空串，按响应内 index 合成的键两轮就撞（跨轮 t0:0 == t1:0）。
        let tool_calls: Vec<ToolCall> = tool_calls
            .into_iter()
            .enumerate()
            .map(|(idx, mut tc)| {
                tc.id = format!("t{iteration}:{idx}");
                tc
            })
            .collect();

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
            let content = if non_stream_fallback {
                content
            } else {
                String::new()
            };
            let _ = tx.send(AppEvent::InferenceComplete {
                content,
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
                call_id: call_id.clone(),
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
            // 亮出 `[s]` 就是假承诺。命令白名单门（allowed_commands）allow 规则也
            // 解不开，一并算在判定里。
            let can_persist_allow =
                gate_reason.is_some() && executor.allow_rule_can_unblock(tool_name, &args);
            // 「本次/本会话允许」能不能解开，由执行器的授权短路语义回答：
            // 临时放行解不开短路之前的安全门时，`[y]`/`[a]` 同样不该亮。
            let can_grant = gate_reason.is_some() && executor.grant_can_unblock(tool_name, &args);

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
                        can_grant,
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
                        // 命令类工具连带临时放行确认过的那条命令：否则执行期的
                        // 命令白名单门（allowed_commands 启用时）照样拦下本次调用，
                        // 「本次允许」名不副实。守卫在本轮迭代结束时一并撤销。
                        approval_grant = Some(
                            executor.approve_once(tool_name, session_command(tool_name, &args)),
                        );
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
                            approval_grant = Some(executor.approve_once(tool_name, None));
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
                            call_id: call_id.clone(),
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
                        call_id: call_id.clone(),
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
                        call_id: call_id.clone(),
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

    // 键位表（§9.2 #4）：用户级 ~/.sinocode/keybindings.json +
    // 项目级 .sinocode/keybindings.json，项目覆盖用户。必须在 executor
    // 被 App 接管之前取项目根。
    let keymap = keymap::Keymap::load(
        dirs::home_dir().as_deref(),
        std::path::Path::new(&executor.context().working_dir),
    );
    let keymap_diagnostics = keymap.diagnostics.clone();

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
    app.keymap = keymap;
    for d in &keymap_diagnostics {
        tracing::warn!("键位配置: {}", d);
    }

    // 任务图消费端（规划 M5「对外暴露」→ TUI 接入）。
    // 与 CLI 侧对齐：SessionStore + TaskEventHost + 订阅推送。
    // TUI 的 run_agent_loop 走独立路径（不注入 TaskEventSink），
    // 因此本侧只做消费入口与订阅接线；事件生产侧见 CLI ReplSession。
    //
    // `task_host` 必须存活整个事件循环（`TaskGraphWatch` 按引用计数挂图，
    // 卸载后订阅自动失效），故存入 `app.task_host` 而非局部变量。
    if let Ok(store) = sinocode_core::session_store::SessionStore::default_path() {
        let session_id = sinocode_core::generate_session_id(None);
        // 新会话：创建空会话文件，任务事件才有落盘目标
        if let Ok(list) = store.list().await {
            if !list.iter().any(|m| m.id == session_id) {
                let now = chrono::Utc::now();
                let data = sinocode_core::session_store::SessionData {
                    id: session_id.clone(),
                    title: None,
                    created_at: now,
                    updated_at: now,
                    status: sinocode_core::session::SessionStatus::Completed,
                    config: sinocode_core::session::SessionConfig::default(),
                    messages: Vec::new(),
                    snapshots: Vec::new(),
                    snapshot_index: 0,
                    events: None,
                    parent_session_id: None,
                    agent_loop_state: None,
                    model: None,
                    interrupt_reason: None,
                    context_snapshot: None,
                    iteration_count: 0,
                    tool_call_decisions: std::collections::HashMap::new(),
                    rewind_undo_snapshot: None,
                    task_events: Vec::new(),
                    project_root: None,
                };
                let _ = store.save_data(&data).await;
            }
        }
        match TaskEventHost::open(std::sync::Arc::new(store), &session_id).await {
            Ok(host) => {
                let consume = host.consumption();
                let rx = consume.subscribe();
                app.session_id = Some(session_id);
                app.task_consume = Some(consume);
                app.task_rx = Some(rx);
                app.task_host = Some(std::sync::Arc::new(host));
            }
            Err(e) => {
                tracing::warn!("TUI 任务图装配失败: {e}");
            }
        }
    } else {
        tracing::warn!("TUI 无法初始化会话存储，跳过任务图");
    }

    // 创建事件 channel
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    // 事件循环
    loop {
        // 内容变化才重建对话区文档（签名未变时复用缓存，§9.2 #5 增量渲染）；
        // 折行宽度与渲染布局共用同一来源（render::chat_area_width）
        let term_width = terminal.size()?.width;
        app.sync_chat_cache(render::chat_area_width(term_width, app.side_panel));
        // 渲染
        terminal.draw(|f| render::ui(f, &app))?;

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

        // 订阅式推送实时刷新（规划 §M3 验收第 3 条）
        // `has_changed` 非阻塞：有变更才刷新，无变更走下一轮（50ms 轮询周期兜底）。
        // 渲染面板每次 `render` 都现算（pull 模式），所以这里只需让下一帧知道
        // 有新数据，`terminal.draw` 自动反映。
        if let Some(ref mut task_rx) = app.task_rx.as_mut() {
            match task_rx.has_changed() {
                Ok(true) => {
                    // 有新快照：consume 的底层图与 watch 共享，下一帧自然读到新图。
                }
                Ok(false) => {}
                Err(_) => {
                    // 订阅已关闭（task_host 被 drop），停止轮询
                    app.task_rx = None;
                    continue;
                }
            }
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
    ///
    /// 默认场景是「按权限规则需要确认」（`can_grant=true`）：y/a/n/Esc 都该有响应。
    fn push_approval(app: &mut App) -> tokio::sync::oneshot::Receiver<TuiApproval> {
        push_approval_with(app, None, false, true)
    }

    /// 同上，但带上执行器认定的「可放行路径」
    ///
    /// `None` 是常态（沙箱越界、危险命令这类拒绝放不开路径），此时 `[p]` 不该可用。
    fn push_approval_with_target(
        app: &mut App,
        path_target: Option<String>,
    ) -> tokio::sync::oneshot::Receiver<TuiApproval> {
        push_approval_with(app, path_target, false, false)
    }

    /// 再同上，加上两档「按了是否真的管用」的闸门
    ///
    /// 三个闸门（路径 / 始终 / 本次+会话）都由执行器给出，测试里手工设定
    /// 正是为了把它们各自关掉一次。
    fn push_approval_with(
        app: &mut App,
        path_target: Option<String>,
        can_persist_allow: bool,
        can_grant: bool,
    ) -> tokio::sync::oneshot::Receiver<TuiApproval> {
        let (respond, answered) = tokio::sync::oneshot::channel();
        app.handle_app_event(AppEvent::ApprovalRequired {
            tool: "run_command".to_string(),
            args: r#"{"command":"npm test"}"#.to_string(),
            reason: "工具 'run_command' 需要审批".to_string(),
            path_target,
            can_persist_allow,
            can_grant,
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
    /// 和 `[p]` 是同一类诚实性约束，只是闸门不同：allow 规则跑在安全门
    /// （危险命令、受保护文件、沙箱外、deny 规则）与命令白名单门之后，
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
        let mut answered = push_approval_with(&mut app, None, true, true);
        app.handle_key_event(key(KeyCode::Char('S')), &tx);
        assert!(
            app.pending_approval.is_none(),
            "规则放行能解开时 s 应完成回答"
        );
        assert_eq!(answered.try_recv().ok(), Some(TuiApproval::Always));
    }

    /// `[y]`/`[a]` 只在临时放行真能解开这次拒绝时才算回答
    ///
    /// 与 `[p]`/`[s]` 同一条诚实性原则补上最后两键：授权短路跑在安全门
    /// **之后**、规则判定**之前**，所以拦在短路之前的拒绝（危险命令、沙箱外、
    /// 路径遍历、受保护文件）批准了也照样失败——按键必须被吞掉。
    /// 拒绝键 `n`/`Esc` 永远可用，用户不能被锁死在审批条上。
    #[test]
    fn grant_keys_answer_only_when_the_grant_can_unblock() {
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

        // can_grant=false 的场景：安全门拦下的调用（如危险命令）
        let mut app = test_app();
        let mut unanswered = push_approval_with(&mut app, None, false, false);
        for pressed in ['y', 'a'] {
            app.handle_key_event(key(KeyCode::Char(pressed)), &tx);
            assert!(
                app.pending_approval.is_some(),
                "临时放行解不开这次拒绝，{pressed} 不应被当成回答"
            );
            assert!(
                unanswered.try_recv().is_err(),
                "不应把 {pressed} 的决策发给后台循环"
            );
        }
        // 拒绝键不受门控影响
        app.handle_key_event(key(KeyCode::Esc), &tx);
        assert!(app.pending_approval.is_none(), "Esc 拒绝必须始终可用");
        assert_eq!(unanswered.try_recv().ok(), Some(TuiApproval::Reject));

        // can_grant=true 的场景：规则 ask（push_approval 的默认场景）
        let mut app = test_app();
        let mut answered = push_approval(&mut app);
        app.handle_key_event(key(KeyCode::Char('y')), &tx);
        assert!(app.pending_approval.is_none(), "能解开时 y 应完成回答");
        assert_eq!(answered.try_recv().ok(), Some(TuiApproval::Once));
    }

    // ── 编辑内核：词移动 / kill ring / undo ──

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    // ── 工具卡片：聚合、挂靠与聚焦 ──

    fn card_event_start(call_id: &str, name: &str, args: &str) -> AppEvent {
        AppEvent::ToolCallStart {
            call_id: call_id.to_string(),
            name: name.to_string(),
            args: args.to_string(),
        }
    }

    fn card_event_result(call_id: &str, success: bool, content: &str) -> AppEvent {
        AppEvent::ToolCallResult {
            call_id: call_id.to_string(),
            success,
            content: content.to_string(),
            duration_ms: 42,
        }
    }

    /// 卡片按 `call_id` 各归各卡：同名工具连续两次调用不会把结果记到第一条上
    /// （旧版按「名字 + 未完成」倒查就会串）。
    #[test]
    fn tool_results_match_by_call_id_not_by_name() {
        let mut app = test_app();

        app.handle_app_event(card_event_start("t1:0", "read_file", r#"{"path":"a.txt"}"#));
        app.handle_app_event(card_event_start("t2:0", "read_file", r#"{"path":"b.txt"}"#));
        app.handle_app_event(card_event_result("t2:0", true, "第二个的结果"));
        app.handle_app_event(card_event_result("t1:0", false, "第一个的结果"));

        assert_eq!(app.tool_calls.len(), 2, "两次调用两张卡");
        let first = &app.tool_calls[0];
        let second = &app.tool_calls[1];
        assert_eq!(first.call_id, "t1:0");
        assert!(!first.success, "t1:0 的结果必须落在 t1:0 的卡上");
        assert_eq!(first.result_full, "第一个的结果");
        assert!(second.success, "t2:0 的结果必须落在 t2:0 的卡上");
        assert_eq!(second.result_full, "第二个的结果");
    }

    /// 卡片挂靠：`msg_index` 记的是发起调用的 assistant 消息下标
    #[test]
    fn cards_attach_to_the_assistant_message_that_started_them() {
        let mut app = test_app();

        app.messages.push(ChatMessage::user("跑一下"));
        app.messages.push(ChatMessage::assistant_with_tools(
            "",
            vec![sinocode_models::types::ToolCall {
                id: "t1:0".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "run_command".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        ));
        app.handle_app_event(card_event_start("t1:0", "run_command", "{}"));

        assert_eq!(
            app.tool_calls[0].msg_index,
            app.messages.len() - 1,
            "卡片应挂到刚入列的 assistant 消息上"
        );

        // 跨轮：下一条 assistant 消息（下标 2）发起的调用挂到 2
        app.messages.push(ChatMessage::assistant_with_tools(
            "",
            vec![sinocode_models::types::ToolCall {
                id: "t2:0".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "run_command".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        ));
        app.handle_app_event(card_event_start("t2:0", "run_command", "{}"));
        assert_eq!(app.tool_calls[1].msg_index, app.messages.len() - 1);
    }

    /// `o`/`O` 循环聚焦，聚焦态 Esc 取消聚焦而不是退出
    #[test]
    fn card_focus_cycles_and_esc_cancels_without_quitting() {
        let mut app = test_app();
        app.input_mode = InputMode::Normal;
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        app.handle_app_event(card_event_start("c1", "read_file", "{}"));
        app.handle_app_event(card_event_start("c2", "list_directory", "{}"));
        app.handle_app_event(card_event_start("c3", "run_command", "{}"));

        assert!(app.focused_card.is_none(), "初始不聚焦");

        // o 依次前进并回绕
        app.handle_key_event(key(KeyCode::Char('o')), &tx);
        assert_eq!(app.focused_card.as_deref(), Some("c1"));
        app.handle_key_event(key(KeyCode::Char('o')), &tx);
        assert_eq!(app.focused_card.as_deref(), Some("c2"));
        app.handle_key_event(key(KeyCode::Char('O')), &tx);
        assert_eq!(app.focused_card.as_deref(), Some("c1"));
        app.handle_key_event(key(KeyCode::Char('O')), &tx);
        assert_eq!(
            app.focused_card.as_deref(),
            Some("c3"),
            "O 在表头应回绕到最后一张"
        );

        // 聚焦态 Enter 切展开、Esc 取消聚焦且不退出
        app.handle_key_event(key(KeyCode::Enter), &tx);
        assert!(app.expanded_cards.contains("c3"), "聚焦时 Enter 应展开卡片");
        app.handle_key_event(key(KeyCode::Char(' ')), &tx);
        assert!(!app.expanded_cards.contains("c3"), "Space 再按应收起");
        app.handle_key_event(key(KeyCode::Enter), &tx);
        let keep_running = app.handle_key_event(key(KeyCode::Esc), &tx);
        assert!(keep_running, "聚焦态的 Esc 是取消聚焦，不是退出");
        assert!(app.focused_card.is_none());

        // 无卡片时 o 不 panic 也不产生聚焦
        let mut empty = test_app();
        empty.handle_key_event(key(KeyCode::Char('o')), &tx);
        assert!(empty.focused_card.is_none());
    }

    /// 未聚焦时 Esc 仍是退出、Enter 仍是进编辑模式——聚焦逻辑不得改变原键位
    #[test]
    fn card_keys_do_not_hijack_the_unfocused_normal_mode() {
        let mut app = test_app();
        app.input_mode = InputMode::Normal;
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

        let keep_running = app.handle_key_event(key(KeyCode::Esc), &tx);
        assert!(!keep_running, "未聚焦时 Esc 仍应退出 TUI");

        app.handle_key_event(key(KeyCode::Enter), &tx);
        assert_eq!(
            app.input_mode,
            InputMode::Editing,
            "未聚焦时 Enter 仍进编辑"
        );
    }

    /// 直接铺好输入框内容与光标（字节偏移）
    fn set_input(app: &mut App, text: &str, cursor_byte: usize) {
        app.input = text.to_string();
        app.cursor_position = cursor_byte;
    }

    // ── 多行输入（§9.18）──

    #[test]
    fn insert_newline_extends_the_buffer_and_alt_enter_is_configured() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        set_input(&mut app, "第一行", "第一行".len());

        // 默认表：Alt+Enter 与 Ctrl+J 都插换行；Enter 仍是发送
        assert!(app.keymap.is(
            &KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
            keymap::TuiAction::InsertNewline
        ));
        assert!(app
            .keymap
            .is(&ctrl(KeyCode::Char('j')), keymap::TuiAction::InsertNewline));
        assert!(!app
            .keymap
            .is(&key(KeyCode::Enter), keymap::TuiAction::InsertNewline));

        app.handle_editing_mode(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), &tx);
        assert_eq!(app.input, "第一行\n");
        assert_eq!(app.cursor_position, app.input.len());

        app.handle_editing_mode(key(KeyCode::Char('二')), &tx);
        assert_eq!(app.input, "第一行\n二");
        // Enter（无修饰）的归属仍是 Send——分发链里 Send 先于 InsertNewline，
        // 键位表层面钉住这个优先级（直接调用 send_message 会起 tokio 任务）
        assert!(app.keymap.is(&key(KeyCode::Enter), keymap::TuiAction::Send));
    }

    #[test]
    fn ctrl_k_at_line_end_joins_with_next_line_and_ctrl_u_mirrors_it() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        // "ab\ncd"，光标在 b 之后（本行行尾）
        set_input(&mut app, "ab\ncd", 2);

        // 行尾 Ctrl+K：剪掉 \n，两行拼接（Emacs kill-line 语义）
        app.handle_editing_mode(ctrl(KeyCode::Char('k')), &tx);
        assert_eq!(app.input, "abcd");
        assert_eq!(app.cursor_position, 2);

        // 对称：行首 Ctrl+U 剪掉前面的 \n
        set_input(&mut app, "ab\ncd", 3);
        app.handle_editing_mode(ctrl(KeyCode::Char('u')), &tx);
        assert_eq!(app.input, "abcd");
        assert_eq!(app.cursor_position, 2);
    }

    #[test]
    fn ctrl_k_and_ctrl_u_clip_within_the_current_line_only() {
        let mut app = test_app();
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
        // "ab\ncd"，光标在 c 之后——Ctrl+K 只剪本行剩余，不吃 \n
        set_input(&mut app, "ab\ncd", 4);
        app.handle_editing_mode(ctrl(KeyCode::Char('k')), &tx);
        assert_eq!(app.input, "ab\nc");

        // Ctrl+U 只剪本行行首之前，不跨行（光标在 c 之后 = 字节 4）
        set_input(&mut app, "ab\ncd", 4);
        app.handle_editing_mode(ctrl(KeyCode::Char('u')), &tx);
        assert_eq!(app.input, "ab\nd");

        // 行中 Ctrl+Y 贴回最近剪掉的整段
        app.handle_editing_mode(ctrl(KeyCode::Char('y')), &tx);
        assert_eq!(app.input, "ab\ncd");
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
        let mut started_name = String::new();
        let respond = loop {
            match rx.recv().await {
                Some(AppEvent::ToolCallStart { name, .. }) => {
                    saw_start = true;
                    started_name = name;
                }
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
                Some(AppEvent::ToolCallStart { name, .. }) => started_name = name,
                Some(AppEvent::ToolCallResult {
                    success, content, ..
                }) => break (started_name, success, content),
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

// 渲染快照测试（§9.2 #6 宽度/CJK 折行）：TestBackend 渲染真实 ui() 管线。
// 声明放在文件末尾，避免平移报告已引用的行号锚点。
#[cfg(test)]
mod render_tests;
