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
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
        MouseButton, MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures::StreamExt;
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Clear, Gauge, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
        Wrap,
    },
    Frame, Terminal,
};
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::convert::tool_to_definition;
use sinocode_core::task::{TaskConsumeView, TaskEventHost, TaskGraphSnapshot};
use sinocode_models::provider::ModelProvider;
use sinocode_models::reasoning_effort::ReasoningEffort;
use sinocode_models::types::{ChatMessage, ChatRequest, ToolCall, ToolDefinition};
use sinocode_tools::diff_view::ChangeKind;
use sinocode_tools::executor::ToolExecutor;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthChar;

use crate::tui_edit;

/// 渲染层（见文件头：只画不改）
mod chat_doc;
mod commands;
mod complete;
mod component;
pub(crate) mod keymap;
mod render;
mod render_card;
mod rows;
mod selection;
mod session_tree;
mod subagent;
mod table;
mod textutil;
mod theme;
mod wheel;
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
    /// 同名工具的并发/连续调用不会互相串结果。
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
    /// 工具执行的**流式**输出增量（`output_callback` 逐行触发）
    ///
    /// `run_command`/`bash` 等命令类工具在执行中逐行产出 stdout/stderr，
    /// 通过执行器上下文的 `output_callback` 回调到此，让「进行中」卡片实时
    /// 显示输出尾部（Pi `tool-execution.ts` 的 partial 结果）。命令工具执行
    /// 时是**串行**的，故路由到「当前未完成」那张卡即可。
    ToolOutputDelta { stream_type: String, line: String },
    /// 非流式推理完成
    InferenceComplete {
        content: String,
        tool_calls: Vec<ToolCall>,
    },
    /// 本轮用量回报（流式末块 / 非流式响应里的 usage）
    Usage {
        prompt_tokens: u32,
        completion_tokens: u32,
    },
    /// 后台循环把权威会话历史同步回界面
    ///
    /// App 侧在流式过程中自行拼装的历史是**展示级**的：工具参数截断到 100 字符、
    /// tool_call_id 多为空、且缺少配对的 tool_result——直接用它开启下一轮会把
    /// 非法历史发给 API（400 "tool_calls must be followed by tool messages"）。
    /// 循环收尾时把带完整参数、会话唯一 id 与 tool_result 的权威历史推回来整体替换。
    MessagesSynced(Vec<ChatMessage>),
    /// 上下文压缩裁掉的旧消息（展示归档，不参与下一轮请求）
    ///
    /// 自动压缩把 `messages` 的旧前缀折成摘要后，这个事件把那批旧消息送回来；
    /// App 追加到 `archived_messages`，渲染层排在 `messages` 之前——压缩只让
    /// 模型忘掉旧上下文，用户在对话区仍能上滚看到完整聊天记录。
    MessagesArchived(Vec<ChatMessage>),
    /// 本地斜杠命令的异步结果（保存/列表/撤销/诊断等），以系统通知入对话
    CommandNotice(String),
    /// `/resume` 恢复了历史会话：整体替换对话与当前会话标识
    SessionLoaded {
        session_id: String,
        title: Option<String>,
        messages: Vec<ChatMessage>,
    },
    /// `/resume`（无参）打开了会话选择器：列出历史会话，用户 ↑/↓/数字/回车选中后载入
    SessionPickerReady {
        sessions: Vec<sinocode_core::session_store::SessionMetadata>,
    },
    /// `/tree` 会话列表读取完毕：打开全屏会话树浏览器（异步 IO 不阻塞渲染）
    SessionTreeReady {
        sessions: Vec<sinocode_core::session_store::SessionMetadata>,
    },
    /// `/rewind` 从检查点恢复了对话快照（文件回滚已在任务内完成）
    ConversationRestored { messages: Vec<ChatMessage> },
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
        /// 命令类工具的命令原文（§9.28 specifier 级细授权）
        ///
        /// `Some` 时审批条亮 `[c]`：只把**这一条命令**写成 `Tool(command)`
        /// 规则落 `permissions.json`，与 `[s]` 的工具名级宽授权区分。
        /// 非命令工具为 `None`——对它们 `[c]` 与 `[s]` 同义，不多亮一个键。
        command_target: Option<String>,
        respond: tokio::sync::oneshot::Sender<TuiApproval>,
    },
}

/// 用户对一次工具调用的选择
///
/// 语义与 core 的 `ApprovalDecision` 对齐：`Once`＝「本次允许」、`Session`＝
/// 「本会话都允许」、`Always`＝「始终允许」（`ApprovedAll`）、`Path`＝「允许该路径」
/// （`ApprovedWithPath`）、`AlwaysCommand`＝「始终允许这条命令」（specifier 级，
/// §9.28，载荷是命令原文）。规则本身由 `ToolExecutor::approve_once` /
/// `approve_for_session` / `allow_path` 与 `runtime::add_persistent_allow_rule` 承载，
/// TUI 只做选择与展示，不另立判定。
///
/// `Always` 与 core 的落点**不同**，是有意为之：core 写 `trusted_tools.json` +
/// 沙箱命令规则，而 TUI 既没有 `AgentLoop`（`load_trusted_tools` 够不着它）也没注入
/// `sandbox_guard`——写那两处对 TUI 就是「写了没人读」。`permissions.json` 才是
/// `create_executor` 每次启动都读的那一份，授权下次真的有效。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiApproval {
    /// 仅本次放行
    Once,
    /// 本会话内同类操作都放行
    Session,
    /// 始终允许：工具名写进 `permissions.json` 的 allow 列表，重启后仍有效
    Always,
    /// 始终允许**这一条命令**（§9.28）：`Tool(command)` 规则落
    /// `permissions.json`，载荷是命令原文
    AlwaysCommand(String),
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
    /// 命令类工具的命令原文（`[c]` specifier 授权亮键的依据；非命令工具为 None）
    command_target: Option<String>,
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
    /// 消息摘要：(条数, 字节摘要, 末条)。字节摘要 = 实时段全量 + 归档段末条
    /// （归档只增不改，见 `chat_doc::messages_signature`）。
    messages: (usize, usize, Option<(String, usize)>),
    /// 卡片摘要：(条数, 完成数, 成功数, 参数总长, 结果总长, diff 总长, 耗时之和,
    /// 行号之和, 增删统计之和)
    ///
    /// 行号与增删统计单独入摘要：diff 内容长度不随它们变化（同一段文本换了
    /// 行号或统计值时内容总长可以完全相同），漏掉就会渲染旧行。
    cards: (usize, usize, usize, usize, usize, usize, u64, usize, usize),
    /// 流式预览摘要：(条数, 名字总长, 参数总长)
    preview: (usize, usize, usize),
    expanded: (usize, usize),
    focused: Option<String>,
    thinking_len: usize,
    output_len: usize,
    is_generating: bool,
    status: AppStatus,
    /// 本轮定格摘要：(耗时秒, 输入, 输出, 是否成功, 文案)。
    ///
    /// 摘要行只在轮次结束后出现，且不再随动画帧变化；漏进签名会让「清空
    /// 摘要」（开新一轮 / `/clear`）后对话区仍挂着上一轮的定格行。
    turn_summary: Option<(u64, u64, u64, bool, &'static str)>,
    /// 排队 follow-up 摘要：(条数, 总长)——排队消息在对话区可见，变动要触发重建
    queued: (usize, usize),
    /// 主题（明暗）——换主题要重建行（着色在构建期固化进 CachedRow）
    theme_light: bool,
    /// diff 全量开关（Ctrl+O）：卡片 diff 折叠态由它决定，漏列会让切换后
    /// 对话区仍渲染截断的旧行。
    diff_full: bool,
    /// 思考动画帧号：spinner 帧由它选取，生成期间每帧推进都要重建实时段。
    animation_frame: u64,
    /// 对话区内宽（折行宽度）：resize 触发一次重折，其余时候内容签名
    /// 未变即复用（§9.2 #6「resize 全量重绘」的正确形态）
    width: u16,
}

/// 对话区内容缓存：签名 + 上次构建的文档
struct ChatCache {
    key: ChatCacheKey,
    doc: chat_doc::ChatDocument,
    /// 归档段的构建缓存（压缩/换宽度才重建；流式 token 不重扫归档消息）
    archived: chat_doc::ChatDocument,
    /// 归档段签名：(条数, 末条文本长度, 宽度)
    ///
    /// 归档只增不改，条数 + 末条长度足以检测追加；宽度变化要重折行。
    archived_key: (usize, usize, u16),
    /// 归档段展示消息条数（只数 user/assistant；实时段卡片下标基准）
    archived_count: usize,
}

/// 工具卡片的摘要 fold（`ChatCacheKey.cards` / `.preview` 的口径）
/// 写文件类工具从参数提取目标文件路径（§9.20 diff 卡片头）
fn extract_file_path(name: &str, args: &str) -> Option<String> {
    if !matches!(name, "write_file" | "edit_file") {
        return None;
    }
    let json: serde_json::Value = serde_json::from_str(args).ok()?;
    json.get("file_path")
        .or_else(|| json.get("path"))?
        .as_str()
        .map(str::to_string)
}

/// 结果文本里的 `--- 变更 diff ---` 段解析为着色行（§9.20 / §9.22）
///
/// 解析本身走 `sinocode_tools::diff_view`（与工具侧生成格式同一来源），
/// 这里只做「写文件类工具才解析」的白名单过滤与类型转换：别的工具结果里
/// 即使有 +/- 开头的行也不碰——避免误读。
fn extract_change_diff(name: &str, content: &str) -> Vec<DiffLine> {
    if !matches!(name, "write_file" | "edit_file") {
        return Vec::new();
    }
    sinocode_tools::diff_view::parse_change_diff_section(content)
        .into_iter()
        .map(|line| DiffLine {
            line_no: line.line_no,
            content: line.content,
            line_type: match line.kind {
                ChangeKind::Header => DiffLineType::Header,
                ChangeKind::Added => DiffLineType::Added,
                ChangeKind::Removed => DiffLineType::Removed,
                ChangeKind::Context => DiffLineType::Context,
                ChangeKind::Notice => DiffLineType::Notice,
            },
        })
        .collect()
}

/// 结果文本里的 `变更统计: 新增 N 行, 删除 M 行`（§9.22 增删计数）
///
/// diff 段本身有 30 行截断预算，数它得到的不是真实改动量，故统计走独立一行。
/// 旧结果（本版本之前产生的）没有该行，回退到按 diff 行数估算。
fn extract_change_stats(name: &str, content: &str, diff: &[DiffLine]) -> Option<(usize, usize)> {
    if !matches!(name, "write_file" | "edit_file") {
        return None;
    }
    if let Some(stats) = sinocode_tools::diff_view::parse_change_stats(content) {
        return Some(stats);
    }
    let added = diff
        .iter()
        .filter(|d| d.line_type == DiffLineType::Added)
        .count();
    let removed = diff
        .iter()
        .filter(|d| d.line_type == DiffLineType::Removed)
        .count();
    if added == 0 && removed == 0 {
        None
    } else {
        Some((added, removed))
    }
}

type CardSignature = (usize, usize, usize, usize, usize, usize, u64, usize, usize);

fn card_signature(cards: &[ToolCallStatus]) -> CardSignature {
    let mut sig: CardSignature = (cards.len(), 0, 0, 0, 0, 0, 0, 0, 0);
    for c in cards {
        sig.1 += c.completed as usize;
        sig.2 += c.success as usize;
        sig.3 += c.args_summary.len();
        sig.4 += c.result_full.len();
        sig.5 += c.diff.iter().map(|d| d.content.len()).sum::<usize>();
        sig.6 += c.duration_ms;
        sig.7 += c.diff.iter().filter_map(|d| d.line_no).sum::<usize>();
        // 增删计数：用滚动混合而不是 `a * K + r` 累加——后者会让
        // (新增 1, 删除 0) 与 (新增 0, 删除 K) 撞成同一个签名
        if let Some((added, removed)) = c.diff_stats {
            sig.8 = sig
                .8
                .wrapping_mul(31)
                .wrapping_add(added)
                .wrapping_mul(31)
                .wrapping_add(removed);
        }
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
    /// 缓存路由键（每实例稳定）：随请求发给 provider，把同会话请求路由到
    /// 同一缓存区（OpenAI prompt_cache_key / Anthropic metadata.user_id）
    cache_key: String,
    // ── 输入状态 ──
    /// 当前输入文本
    input: String,
    /// 输入模式
    input_mode: InputMode,
    /// 光标位置
    cursor_position: usize,

    // ── 对话历史 ──
    /// 权威对话消息列表（仅 user/assistant/tool，不含 system）
    ///
    /// 会被后台循环的自动压缩整体替换（旧消息折成摘要），因此它**不是**
    /// 展示历史的全部：压缩裁掉的旧消息进 [`Self::archived_messages`]，
    /// 渲染层按 `archived_messages` + `messages` 的拼接顺序显示。
    messages: Vec<ChatMessage>,
    /// 上下文压缩归档：被 [`Self::messages`] 替换掉的旧消息（只增不减）
    ///
    /// 压缩只该影响发给模型的上下文，不该让用户上滚时“失忆”。压缩每次
    /// 裁掉的是 `messages` 的前缀，归档追加在展示序列之前，保留段的行号
    /// 与工具卡片下标因此完全不变（滚动位置也不会跳）。
    archived_messages: Vec<ChatMessage>,
    /// 系统提示：不进入对话区渲染，每轮请求时置于 messages 最前
    system_prompt: Option<String>,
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
    /// 生成期排队/steer 队列（`Arc<Mutex<..>>` 共享给 agent 循环：工具边界拉取注入）。
    /// 单一事实源——App 侧渲染/取回读它，后台循环在工具边界 drain 它（Pi steering）。
    follow_ups: Arc<Mutex<VecDeque<String>>>,
    /// 剪切环：`Ctrl+K` / `Ctrl+U` / `Ctrl+W` 剪掉的片段，`Ctrl+Y` 取回最近一条
    kill_ring: tui_edit::KillRing,
    /// 撤销栈：每个会改动文本的操作前压一帧
    undo_stack: tui_edit::UndoStack,
    /// 粘贴折叠（§9.23）：大段粘贴的原文，缓冲里只留占位符标记
    ///
    /// 只增不删——撤销栈/剪切环可能把旧标记放回缓冲，删块会让标记失效。
    pasted: tui_edit::PasteStore,

    // ── Token 统计 ──
    /// 累计输入 Token
    total_prompt_tokens: u64,
    /// 累计输出 Token
    total_completion_tokens: u64,
    /// 上下文窗口大小
    context_window: usize,

    // ── 权限设置（与 GUI 设置页共用同一份 ~/.sinocode/config.toml）──
    /// 会话配置副本：`/permissions` 读写 `agent` 段（权限模式等）并经
    /// `save_to_user_dir()` 落盘，GUI 设置页读的是同一份文件，两端互通；
    /// 审批门在 spawn 后台循环时也从这里拷 GUI 同款判定快照。
    config: SinoCodeConfig,
    /// 沙箱守卫（与 GUI/REPL 同一份语义）：后台循环执行工具前做沙箱检查
    /// （网络访问禁用/严格模式/危险命令/受保护文件）。None = 未装配（测试）。
    sandbox_guard: Option<Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>>>,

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
    /// 绑定提供商的注册名（配置 `[general.providers]` 的 `name`）
    ///
    /// 只在发请求前剥掉模型限定名的提供商前缀时用到，见 [`api_model_name`]。
    provider_name: String,
    /// 当前工作目录（项目根）：标题栏显示其文件夹名，
    /// 系统提示构建与路径白名单加载共用同一份。
    project_dir: std::path::PathBuf,
    /// git 分支名（启动时从 `.git/HEAD` 读一次；非 git 目录为 None）。
    /// 标题栏显示用——Pi 的 footer 也带 git branch（footer.ts）。
    git_branch: Option<String>,
    /// 用户显式设置的推理强度（None = 跟随 provider 默认）
    reasoning_effort: Option<ReasoningEffort>,
    /// 会话标题（/name 设置，/save 持久化）
    session_title: Option<String>,
    /// 是否 Plan 模式
    plan_mode: bool,
    /// 右侧面板
    side_panel: SidePanel,

    // ── 任务图消费端（规划 M5「对外暴露」→ TUI 接入）──
    /// 会话 ID（任务图面板标题用；None = 未启用会话保存）
    session_id: Option<String>,
    /// 「继续」类首句的接续目标：上一会话的 (id, 标题, 消息)。
    ///
    /// 新会话里用户只发一句「继续」时，语义是接着上一会话做，而不是从空白
    /// 历史重新开始。启动时预载最近一条可恢复会话，首句命中续跑提示就接管
    /// 它的消息与 ID，不再产生一条从中间开始的「继续」会话。
    continuation_candidate: Option<(String, Option<String>, Vec<ChatMessage>)>,
    /// 只读消费视图（等价 Pi `watchTaskGraph`）；None = 未装配
    task_consume: Option<TaskConsumeView>,
    /// 增量流订阅接收端（规划 §M3 验收第 3 条：成功推进推新快照）
    task_rx: Option<tokio::sync::watch::Receiver<TaskGraphSnapshot>>,
    /// 宿主句柄（按引用计数挂图；必须存活整个事件循环，卸载后订阅自动失效）
    #[allow(dead_code)]
    task_host: Option<std::sync::Arc<sinocode_core::task::TaskEventHost>>,
    /// 本轮主任务 ID（App 侧分配，供 `abort_inference_task` 补发 `Outcome(aborted)`）
    current_task_id: Option<String>,

    // ── 滚动 ──
    /// 对话区滚动偏移（距文档顶部；仅在手动滚动时参与渲染）
    scroll_offset: usize,
    /// 是否跟随最新输出（默认开启）：流式输出只钉住底部，不覆盖用户的上滚
    follow_bottom: bool,
    /// 最近一帧对话区可见行数（渲染层 `ui` 回报，滚动边界/步进共用）
    chat_viewport: usize,
    /// 最近一帧对话区内容矩形（滚动条拖拽/搜索定位命中测试用）
    chat_inner: Option<Rect>,
    /// 正在拖动滚动条（右缘贴条）
    scrollbar_drag: bool,
    /// 文本选区（拖动选中；Ctrl+C/Ctrl+Insert 复制，None = 无选区）
    selection: Option<selection::Selection>,
    /// 正在拖选（按下 Shift+左键后未松开）
    selecting: bool,
    /// 输入框文本选区（Ctrl+A 全选 / 鼠标拖选 / Ctrl+X 剪切）
    input_selection: Option<InputSelection>,
    /// 正在拖选输入框（在输入框文本区按下后未松开）
    input_selecting: bool,
    /// 最近一帧输入框文本区几何（鼠标命中反查要加回滚动行）
    input_view: Option<render::InputView>,
    /// 滚轮速度加速（Pi `WheelScrollAccelerator`：孤立 1 行、快滚最多 6 行）
    wheel: wheel::WheelAccel,
    /// 滚轮加速的单调时钟起点（事件时刻 = 距起点毫秒）
    wheel_clock: std::time::Instant,

    /// 主题（语义配色表，明暗切换）
    theme: theme::Theme,

    // ── 输入历史 ──
    /// 已发送消息历史（最新在后，去重相邻重复，封顶 [`HISTORY_LIMIT`]）
    history: Vec<String>,
    /// 历史浏览位置：None = 不在浏览（输入框是用户自己的草稿）
    history_index: Option<usize>,
    /// 开始浏览前的草稿（浏览到尽头时还原）
    history_draft: String,
    /// 是否把历史写盘（测试置 false：避免污染真实用户的 tui_history.json）
    history_persist: bool,

    // ── Tab 补全 ──
    /// 当前补全会话（Tab 循环切换；输入变化即失效）
    completion: Option<complete::Completion>,

    // ── 全文搜索 ──
    /// 当前搜索词（None = 未搜索）
    search_query: Option<String>,
    /// 命中的物理行下标（高亮 + n/N 导航）
    search_matches: Vec<usize>,
    /// 当前命中下标
    search_current: usize,
    /// `/find`（无参）交互式搜索 overlay；Some 时占用键盘
    search_overlay: Option<SearchOverlay>,

    // ── 瞬时状态反馈 ──
    /// 一次性提示（如「已复制 N 字符」）：显示在快捷栏，下次输入即清除。
    /// **不进对话历史**——复制/选区这类 UI 反馈不该污染发给模型的上下文。
    status_flash: Option<String>,

    /// 上次已投递的终端程序状态（OSC 9;4 / 7501）映射名，用于去重：
    /// Generating 与 ToolCalling 都映射 working，工具密集轮次不重复写序列。
    last_osc_state: Option<&'static str>,

    /// Diff 面板「全量/截断」开关（Ctrl+O 切换）
    ///
    /// 长 diff 被 `DIFF_CLIP`（24 行）折叠时，打开此开关让对话流与
    /// Diff 面板都渲染全量 diff（`card_rows` 的 `diff_full` 参数走 `usize::MAX`）。
    /// 关闭即回到截断态。与单卡展开态正交：它只解「diff 被折叠」这一件事，
    /// 不影响非写文件类卡片（无 diff 段，零开销）。
    diff_full: bool,

    /// 思考动画帧计数器（每帧递增，用于 spinner 帧选取）
    ///
    /// 生成中且无键盘/应用事件时，主循环仍按 80ms 推进此计数器并强制重绘，
    /// 让「🧠 思考中 ⠋」的 spinner 转起来——否则模型推理期间（尤其
    /// 不发 thinking token 的模型）界面零刷新，用户光标干等误以为卡死。
    animation_frame: u64,
    /// 上次推进动画帧的时刻（用于 80ms 节流）
    animation_clock: std::time::Instant,

    // ── 本轮运行度量（状态行右侧括号内动态展示）──
    /// 本轮开始时刻；None 表示当前没有进行中的轮次
    turn_started_at: Option<std::time::Instant>,
    /// 本轮已回报的输入 token 累计（usage.prompt_tokens）
    turn_prompt_tokens: u64,
    /// 本轮已回报的输出 token 累计（usage.completion_tokens）
    turn_completion_tokens: u64,
    /// 本轮结束后的定格摘要；新一轮开始时清空
    turn_summary: Option<TurnSummary>,

    /// `/resume`（无参）会话选择器：Some 时按键被选择器拦截，回车载入/ Esc 取消
    session_picker: Option<SessionPicker>,

    /// `/tree` 全屏会话树浏览器（对标 Pi tree-selector.ts）：type-to-search、
    /// 树形缩进/展开、光标保持。Some 时按键被它拦截。
    session_tree: Option<session_tree::SessionTreeBrowser>,

    /// `/model`（无参）模型选择器：Some 时按键被拦截，↑↓/数字/Enter 切换
    model_picker: Option<ModelPicker>,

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
    /// 用户通过 /quit 请求退出（主循环在处理完本轮事件后检查并 break）
    quit_requested: bool,
}

/// 工具调用状态（对话流里的工具卡片）
///
/// 渲染时挂在**发起它的 assistant 消息**之下（按 `call_id` 与
/// `ChatMessage.tool_calls[].id` 对齐），不进入 `App.messages`——那个列表
/// 会整个克隆发给模型，显示用的记录混进去就是重复的 tool 消息。
///
/// 进行中卡片的流式输出尾部最多保留这么多行（命令类工具逐行产出，
/// 有界避免长输出撑爆内存；完整结果在 `result_full`）。
const OUTPUT_TAIL_MAX: usize = 8;

#[derive(Debug, Clone)]
pub struct ToolCallStatus {
    /// 模型给这次调用的标识（`ToolCall.id`，run_agent_loop 重写为
    /// `t{iteration}:{idx}` 会话唯一键，跨轮不撞）
    pub call_id: String,
    /// 发起本次调用的 assistant 消息在**展示消息序列**中的下标——渲染挂靠键。
    ///
    /// 展示序列 = `archived_messages` + `messages` 里只数 user/assistant
    /// （`App::display_messages` 口径）：tool 行与压缩摘要 system 不占位，
    /// 压缩归档追加在前缀也不移动保留段，所以这个下标不随同步/压缩漂移。
    /// 不用消息里的 `tool_calls[].id` 对齐：App 侧 StreamDone 组装消息与
    /// run_agent_loop 重写 id 是两个时刻，靠 id 会吃两侧不同源的问题。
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
    /// 目标文件路径（从参数提取，展开态 diff 卡片头用；非写文件类工具为 None）
    pub file_path: Option<String>,
    /// 变更 diff（§9.20：结果文本里 `--- 变更 diff ---` 段的解析产物，
    /// 卡片内联着色渲染；无 diff 段或非写文件类工具为空）
    pub diff: Vec<DiffLine>,
    /// 变更增删统计（§9.22 卡片头「Added N lines, removed M lines」）
    ///
    /// 取自结果文本的独立统计行而非数 `diff`：diff 段有截断预算，数它得到的
    /// 不是真实改动量。旧结果没有统计行时回退到数 diff 行数。
    pub diff_stats: Option<(usize, usize)>,
    /// 执行中的**流式输出尾部**（`output_callback` 逐行累积，仅保留末尾若干行）
    ///
    /// 命令类工具（`run_command`/`bash`）执行时逐行产出 stdout/stderr，
    /// 「进行中」卡片实时显示这个尾部；完成后的完整结果走 `result_full`。
    pub output_tail: VecDeque<(String, String)>,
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

/// 一轮运行结束后的定格度量（耗时 / 用量 / 结束原因）
#[derive(Debug, Clone, Copy)]
pub(super) struct TurnSummary {
    pub elapsed: std::time::Duration,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// 结束文案（已完成/已停止/已出错）
    pub label: &'static str,
    /// 成功路径着色用
    pub ok: bool,
}

/// 输入框文本选区（`App.input` 的字节偏移，anchor = 按下点，focus = 当前点）
///
/// 与对话区选区（`selection::Selection`，文档物理行 + 显示列）是两套坐标：
/// 输入框是**可编辑缓冲**，选中语义必须落在原始字节上才能剪切/替换。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InputSelection {
    anchor: usize,
    focus: usize,
}

impl InputSelection {
    /// 归一化为 (起点, 终点)，起点 ≤ 终点
    fn normalized(&self) -> (usize, usize) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }
}

/// `/resume`（无参）的会话选择器（模态覆盖层）
///
/// Claude 同款：列出历史会话，↑/↓ 移动光标、直接输数字跳转、回车载入选中项、
/// Esc 取消。默认光标落在第 0 条（最近会话），故「不做任何移动直接回车」即载入
/// 上一次最新会话。渲染层读 `App.session_picker`，键位在 `handle_key_event` 拦截。
#[derive(Debug, Clone)]
struct SessionPicker {
    /// 会话列表（按 `updated_at` 降序，第 0 条即最近）
    sessions: Vec<sinocode_core::session_store::SessionMetadata>,
    /// 光标下标
    cursor: usize,
    /// 累积输入的数字（1 起）；按数字键即跳选，↑/↓/重置时清空
    num: u32,
}

/// `/find`（无参）交互式搜索 overlay（对标 Pi `alt-screen-search.ts`）：
/// 自带查询缓冲，逐字实时重算命中；i/N 计数常驻（不靠会被按键清掉的
/// `status_flash`）。复用 `search_query/search_matches/search_current` 作为
/// 结果态，故 `render.rs` 的整行高亮与 Normal 态 n/N 导航零改动。
#[derive(Debug, Clone)]
struct SearchOverlay {
    /// 查询缓冲
    query: String,
    /// 字节光标（只在行尾追加/退格，但也支持左右移）
    cursor: usize,
}

/// `/model`（无参）模型选择器（Claude Code 同款交互）：↑↓/数字/Enter 切换
#[derive(Debug, Clone)]
struct ModelPicker {
    /// 候选模型（provider 配置的 available_models，声明顺序）
    models: Vec<String>,
    /// 当前模型（列表内标记 ✔）
    current: String,
    /// 光标下标
    cursor: usize,
    /// 累积输入的数字（1 起）；按数字键即跳选，↑/↓/重置时清空
    num: u32,
}

/// Diff 行
#[derive(Debug, Clone)]
pub struct DiffLine {
    /// 行内容（已去掉行号与符号前缀，保留原有缩进）
    pub content: String,
    /// 行类型
    pub line_type: DiffLineType,
    /// 行号（删除行是旧文件行号、新增行是新文件行号；段头/提示行为 None）
    pub line_no: Option<usize>,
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
    /// 提示行（截断说明等）
    Notice,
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
        let mut tools: Vec<ToolDefinition> = executor
            .registry()
            .all()
            .iter()
            .map(tool_to_definition)
            .collect();
        // TUI 无「延迟工具索引」：run_subagents_parallel 以延迟形式注册（`register_subagent_tools`
        // 用 `.with_deferred()`），不进 `all()` 活跃表。若不显式补进模型工具清单，TUI 模型
        // 根本看不到、派不出子代理。用 `get()`（覆盖延迟池）取出定义并入清单；已可见则去重。
        if let Some(sub_tool) = executor.registry().get("run_subagents_parallel") {
            let already_visible = tools.iter().any(|d| d.function.name == sub_tool.name);
            if !already_visible {
                tools.push(tool_to_definition(&sub_tool));
            }
        }

        Self {
            input: String::new(),
            input_mode: InputMode::Editing,
            cursor_position: 0,
            messages: Vec::new(),
            archived_messages: Vec::new(),
            cache_key: {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                format!("sinocode-tui-{nanos:x}")
            },
            system_prompt: None,
            current_output: String::new(),
            current_thinking: String::new(),
            is_generating: false,
            inference_task: None,
            pending_approval: None,
            follow_ups: Arc::new(Mutex::new(VecDeque::new())),
            kill_ring: tui_edit::KillRing::default(),
            undo_stack: tui_edit::UndoStack::default(),
            pasted: tui_edit::PasteStore::default(),
            total_prompt_tokens: 0,
            total_completion_tokens: 0,
            context_window,
            // 会话内被 run_tui 用真实启动配置覆盖；测试场景用默认值即可
            config: SinoCodeConfig::default(),
            sandbox_guard: None,
            tool_calls: Vec::new(),
            focused_card: None,
            expanded_cards: HashSet::new(),
            stream_tool_preview: Vec::new(),
            diff_content: Vec::new(),
            status: AppStatus::Idle,
            model_name,
            provider_name: String::new(),
            project_dir: std::path::PathBuf::from("."),
            git_branch: None,
            reasoning_effort: None,
            session_title: None,
            plan_mode,
            side_panel: SidePanel::Hidden,
            session_id: None,
            continuation_candidate: None,
            task_consume: None,
            task_rx: None,
            task_host: None,
            current_task_id: None,
            scroll_offset: 0,
            follow_bottom: true,
            chat_viewport: 0,
            chat_inner: None,
            scrollbar_drag: false,
            selection: None,
            selecting: false,
            input_selection: None,
            input_selecting: false,
            input_view: None,
            wheel: wheel::WheelAccel::default(),
            wheel_clock: std::time::Instant::now(),
            theme: theme::Theme::from_env(),
            history: load_tui_history(),
            history_index: None,
            history_draft: String::new(),
            history_persist: true,
            completion: None,
            search_query: None,
            search_matches: Vec::new(),
            search_current: 0,
            search_overlay: None,
            status_flash: None,
            last_osc_state: None,
            diff_full: false,
            animation_frame: 0,
            animation_clock: std::time::Instant::now(),
            turn_started_at: None,
            turn_prompt_tokens: 0,
            turn_completion_tokens: 0,
            turn_summary: None,
            session_picker: None,
            session_tree: None,
            model_picker: None,
            keymap: keymap::Keymap::default_map(),
            chat_cache: ChatCache {
                key: ChatCacheKey {
                    messages: (0, 0, None),
                    cards: (0, 0, 0, 0, 0, 0, 0, 0, 0),
                    preview: (0, 0, 0),
                    expanded: (0, 0),
                    focused: None,
                    thinking_len: 0,
                    output_len: 0,
                    is_generating: false,
                    status: AppStatus::Idle,
                    turn_summary: None,
                    queued: (0, 0),
                    theme_light: false,
                    // 与 App 自身的初始态同源（上方字段初始化处）：并发会话
                    // 为 Ctrl+O diff 全量开关与思考动画帧补的键位维度
                    diff_full: false,
                    animation_frame: 0,
                    width: 0,
                },
                doc: chat_doc::ChatDocument {
                    rows: Vec::new(),
                    card_rows: Vec::new(),
                    prompt_rows: Vec::new(),
                },
                archived: chat_doc::ChatDocument {
                    rows: Vec::new(),
                    card_rows: Vec::new(),
                    prompt_rows: Vec::new(),
                },
                archived_key: (0, 0, 0),
                archived_count: 0,
            },
            provider,
            executor,
            tools,
            max_tool_iterations: 50,
            quit_requested: false,
        }
    }

    /// 向对话区插入一条本地系统通知
    ///
    /// TUI 的对话区只渲染 user/assistant 两种角色，这里以带 `[系统]` 前缀的
    /// assistant 消息作为最低开销的本地回显通道；短文本随历史进入下一轮
    /// 上下文，模型也能看到此前命令的执行结果。
    fn push_notice(&mut self, text: &str) {
        self.messages
            .push(ChatMessage::assistant(format!("[系统] {}", text)));
        self.follow_to_bottom();
    }

    /// 对话区可显示的消息迭代器：压缩归档在前，权威历史在后
    ///
    /// 只放 user/assistant：tool 结果由工具卡片承担，system（含压缩摘要）
    /// 不进对话区。工具卡片的 `msg_index` 与这里 enumerate 出的下标同源，
    /// 因此归档前缀追加在 `messages` 之前不会移动保留段的卡片位置。
    fn display_messages(&self) -> impl Iterator<Item = &ChatMessage> {
        self.archived_messages
            .iter()
            .chain(self.messages.iter())
            .filter(|m| m.role == "user" || m.role == "assistant")
    }

    /// 展示用消息条数（`ToolCallStart` 给卡片算挂靠下标）
    fn display_message_count(&self) -> usize {
        self.display_messages().count()
    }

    /// TUI 斜杠命令入口（命令目录与分发见 `tui/commands.rs`）
    ///
    /// 此前 TUI 输入 "/xxx" 会作为普通文本发给模型——模型既不能执行本地操作，
    /// 又把命令文本污染进上下文。发送前在这里拦截：本地能执行的直接执行，
    /// 任务类命令构造提示词，需要 CLI 的命令给出精确指引。
    ///
    /// 返回 `false` 表示用户请求退出（/quit）。
    fn handle_tui_slash(&mut self, input: &str, tx: &mpsc::UnboundedSender<AppEvent>) -> bool {
        self.handle_slash_command(input, tx)
    }

    /// 发送用户消息，启动后台推理任务
    ///
    /// 生成期间的提交进 follow-up 队列（`drain_follow_up` 负责在本轮结束后提交），
    /// 不直接丢弃——用户不必等推理结束才能把下一件事说出口。
    fn send_message(&mut self, tx: mpsc::UnboundedSender<AppEvent>) {
        // 折叠的粘贴在这里展开：对话历史与模型看到的都是原文（§9.23）
        let expanded = self.pasted.expand(&self.input);
        if expanded.trim().is_empty() {
            return;
        }
        // 斜杠命令拦截：本地处理，绝不把 "/xxx" 当普通文本发给模型
        if expanded.trim_start().starts_with('/') {
            let quit = !self.handle_tui_slash(expanded.trim(), &tx);
            self.clear_input_selection();
            self.input.clear();
            self.cursor_position = 0;
            if quit {
                self.quit_requested = true;
            }
            return;
        }
        let text = expanded.trim().to_string();
        self.clear_input_selection();
        self.input.clear();
        self.cursor_position = 0;
        self.submit_message(text, true, tx);
    }

    /// 把一条用户文本发给模型（启动后台推理）
    ///
    /// `record`：是否记入输入历史——用户键入的消息记（↑↓ 可翻），斜杠命令生成的
    /// prompt 不记（那是自动构造的指令，不是用户敲的字）。生成中则入 steer 队列
    /// （工具边界注入），不直接丢弃。
    fn submit_message(&mut self, text: String, record: bool, tx: mpsc::UnboundedSender<AppEvent>) {
        if self.is_generating {
            self.queue_push(text);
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

        let user_message = text;
        // 「继续」不是新任务：新会话的首句是续跑提示时，接管上一会话的消息与 ID。
        // 否则用户看到的是一条从半截开始、模型也没有前文可接的新会话。
        if self.messages.is_empty()
            && sinocode_core::session_store::is_continuation_prompt(&user_message)
        {
            if let Some((id, title, messages)) = self.continuation_candidate.take() {
                self.messages = messages;
                self.session_id = Some(id);
                self.session_title = title;
                self.rebuild_tool_cards_from_messages();
                self.push_notice("已接续上一会话（「继续」= 延续前一任务，不新开会话）。");
            }
        }
        if record {
            self.remember_history(&user_message);
        }
        self.messages.push(ChatMessage::user(&user_message));
        self.is_generating = true;
        self.status = AppStatus::Generating;
        self.turn_started_at = Some(std::time::Instant::now());
        self.turn_prompt_tokens = 0;
        self.turn_completion_tokens = 0;
        self.turn_summary = None;
        self.current_output.clear();
        self.current_thinking.clear();
        // 流式预览区是临时态：正常已被 StreamDone 转正/清空，这里防御残留
        self.stream_tool_preview.clear();
        // tool_calls 不清：卡片挂在各自的 assistant 消息下按 msg_index 查表，
        // 清掉历史轮的记录，对话流里的工具调用就只剩当轮有痕迹。
        // 聚焦/展开态同理保留——用户翻历史时展开的卡片不该自己合上。

        // 克隆推理所需的状态（安全网：剥离 panic/abort 轮留下的未配对 tool_calls）
        let provider = self.provider.clone();
        let executor = self.executor.clone();
        let tools = self.tools.clone();
        // 系统提示单独存放，请求时再置于最前；先剥离历史里可能残留的
        // system，避免每轮重复注入。
        let mut history = self.messages.clone();
        history.retain(|m| m.role != "system");
        if let Some(ref sp) = self.system_prompt {
            history.insert(0, ChatMessage::system(sp.clone()));
        }
        let messages = sanitize_history_for_api(history);
        // 发请求用剥掉提供商前缀后的裸名；`self.model_name` 仍保留配置口径的
        // 限定名（标题栏显示、/model 列表、会话持久化都按它走）
        let model_name = api_model_name(&self.provider, &self.provider_name, &self.model_name);
        let max_output_tokens = self.provider.max_output_tokens();
        let max_iterations = self.max_tool_iterations;
        let reasoning_effort = self.reasoning_effort;

        // 启动后台推理任务并保存 JoinHandle
        // 任务 panic 会被 tokio 运行时捕获，存放在 JoinHandle 中
        // 下次 send_message / 状态重置时通过 is_finished() 暴露
        // TUI 任务图生产侧：把 task_host 转成 dyn sink 传给 run_agent_loop；
        // 未装配（无会话存储）时传 None，循环内静默跳过（零开销）。
        // 显式尺寸强制转换：Arc<TaskEventHost> → Arc<dyn TaskEventSink>
        // （必须用方法调用 + 绑定，泛型 Arc::clone(host) 的推断方向不支持）
        let task_sink: Option<std::sync::Arc<dyn sinocode_core::task::TaskEventSink>> =
            self.task_host.as_ref().map(|h| {
                // 先 clone 出 Arc<TaskEventHost> 值，再做 unsized coercion 到 dyn 对象
                let host_val: std::sync::Arc<sinocode_core::task::TaskEventHost> = h.clone();
                let sink: std::sync::Arc<dyn sinocode_core::task::TaskEventSink> = host_val;
                sink
            });
        // A1 任务图接线：任务 ID 在 App 侧分配（App 持有 task_host），
        // 循环只按此 ID 发事件；**中止**收尾时 App 也用它补发 Outcome(aborted)
        // （future 被 abort 后无从 emit，只能由 App 侧兜底，否则面板永久残留僵尸任务）。
        let task_id: Option<String> = match self.task_host.as_deref() {
            Some(h) => sinocode_core::task::TaskEventSink::allocate_task_id(h),
            None => None,
        };
        self.current_task_id = task_id.clone();
        // steer 队列共享给后台循环：工具边界拉取排队消息注入当前回合
        let steer_queue = self.follow_ups.clone();
        // 审批门的 GUI 同款判定快照：per-tool 策略/信任工具/低风险开关
        //（权限模式不进快照，门内从 executor 句柄现读，/permissions mode 热切换即时生效）
        let gate = PermissionGateSettings::from_agent_config(&self.config.agent);
        // 沙箱守卫随循环带入：执行前检查与 GUI 同一管线
        let sandbox_guard = self.sandbox_guard.clone();
        // 缓存路由键：spawn 块外克隆（async move 捕获 &mut self 会破坏 Send）
        let cache_key = self.cache_key.clone();
        let handle = tokio::spawn(async move {
            run_agent_loop(
                provider,
                executor,
                tools,
                messages,
                model_name,
                cache_key,
                max_output_tokens,
                max_iterations,
                reasoning_effort,
                tx,
                task_sink,
                task_id,
                steer_queue,
                gate,
                sandbox_guard,
                // TUI 正式路径启用 LLM 语义压缩；测试调用点显式关闭
                // （ScriptedProvider 没有编排第二次 provider 响应）。
                true,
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
        if self.is_generating || self.pending_approval.is_some() {
            return;
        }
        let next = self.queue().pop_front();
        if let Some(next) = next {
            self.input = next;
            self.send_message(tx.clone());
        }
    }

    /// steer 队列的互斥访问（毒化时取回数据，不 panic）
    fn queue(&self) -> std::sync::MutexGuard<'_, VecDeque<String>> {
        self.follow_ups.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 入队一条排队/steer 消息
    fn queue_push(&self, text: String) {
        self.queue().push_back(text);
    }

    /// 队尾一条（Esc 取回用；返回克隆避免借用临时 guard）
    #[cfg(test)]
    fn queue_back(&self) -> Option<String> {
        self.queue().back().cloned()
    }

    /// 队列长度
    fn queue_len(&self) -> usize {
        self.queue().len()
    }

    /// 队列是否为空
    fn queue_is_empty(&self) -> bool {
        self.queue().is_empty()
    }

    /// 队列签名：条数 + 总字节数，锁内一次 fold 完成，不克隆任何字符串。
    ///
    /// `chat_cache_key` 每帧都要算这个签名，此前走 `queue_snapshot()` 会把整个
    /// 队列复制成 `Vec<String>` 只为求和，属于 O(排队内容) 的纯浪费。
    fn queue_signature(&self) -> (usize, usize) {
        let q = self.queue();
        (q.len(), q.iter().map(|s| s.len()).sum())
    }

    /// 在持锁状态下只读访问队列，避免渲染时克隆整份队列。
    fn with_queue<R>(&self, f: impl FnOnce(&std::collections::VecDeque<String>) -> R) -> R {
        f(&self.queue())
    }

    /// 把队尾那条取回输入框（尚未提交的内容重新可编辑）
    fn recall_follow_up(&mut self) -> bool {
        let popped = self.queue().pop_back();
        match popped {
            Some(text) => {
                self.clear_input_selection();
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
        let mut aborted = false;
        if let Some(handle) = self.inference_task.take() {
            if !handle.is_finished() {
                handle.abort();
                aborted = true;
                tracing::info!("已中止未完成的后台推理任务");
            }
        }
        // A1 任务图接线：future 被 abort 后循环内无从 emit，只能由 App 侧补发，
        // 否则面板永久残留「运行中」的僵尸任务。
        if aborted {
            if let (Some(host), Some(tid)) = (&self.task_host, self.current_task_id.take()) {
                let _ = sinocode_core::task::TaskEventSink::emit_event(
                    host.as_ref(),
                    &tid,
                    &sinocode_core::task::TaskEvent::Outcome {
                        outcome: sinocode_core::task::TaskOutcome::aborted("用户中止本轮推理"),
                    },
                );
            }
        }
    }

    /// 本轮实时用量：已回报 usage + 生成中缓冲区的估算
    ///
    /// 流式 usage 通常只在末块下发，生成期间全靠估算让数字动起来；
    /// 完成后 `current_*` 已清空，只余权威回报值。
    fn live_turn_tokens(&self) -> (u64, u64) {
        let mut completion = self.turn_completion_tokens;
        if self.is_generating {
            completion += sinocode_core::TokenCounter::count_tokens(&self.current_output) as u64;
            completion += sinocode_core::TokenCounter::count_tokens(&self.current_thinking) as u64;
        }
        (self.turn_prompt_tokens, completion)
    }

    /// 定格本轮摘要；未处于进行中轮次时无操作
    fn finish_turn(&mut self, label: &'static str, ok: bool) {
        let Some(started) = self.turn_started_at.take() else {
            return;
        };
        let (prompt_tokens, completion_tokens) = self.live_turn_tokens();
        self.turn_summary = Some(TurnSummary {
            elapsed: started.elapsed(),
            prompt_tokens,
            completion_tokens,
            label,
            ok,
        });
    }

    /// 用户主动停止本轮推理（生成中在普通模式按 Esc），不退出 TUI
    ///
    /// 中止语义与退出路径的 [`Self::abort_inference_task`] 相同，另需复位
    /// 生成态并清掉可能挂着的审批（respond 发送端随 abort 一起消失，循环侧
    /// 按「拒绝」处理——但任务已中止，不会再走到那里）。停止通知入对话历史，
    /// 模型下一轮能看到上一轮被用户中断。
    fn stop_generation(&mut self) {
        self.finish_turn("已停止", false);
        self.abort_inference_task();
        self.is_generating = false;
        self.status = AppStatus::Idle;
        self.pending_approval = None;
        self.current_output.clear();
        self.current_thinking.clear();
        self.stream_tool_preview.clear();
        self.messages
            .push(ChatMessage::assistant("[本轮推理已被用户停止]"));
        self.follow_to_bottom();
    }

    // ── 对话区滚动 ──
    //
    // 两个口径分工：`scroll_offset` 是距文档顶部的物理行偏移（渲染层
    // `Paragraph::scroll` 用），`follow_bottom` 是「是否跟随最新输出」。
    // 流式输出期间只可能发生「底部在长高」，跟随态由渲染层直接取
    // `max_scroll`，绝不再把用户的 `scroll_offset` 清零——那会把视口钉回
    // 文档顶部，输出越多越看不到最新内容（原 bug）。

    /// 当前文档的最大滚动偏移（物理行口径）
    fn max_scroll(&self) -> usize {
        self.chat_cache
            .doc
            .rows
            .len()
            .saturating_sub(self.chat_viewport)
    }

    /// 回到并保持跟随最新输出
    fn follow_to_bottom(&mut self) {
        self.follow_bottom = true;
        self.scroll_offset = self.max_scroll();
    }

    /// 每帧渲染前校正滚动位置（跟随态取底部；手动态越界则夹住，回底恢复跟随）
    ///
    /// 选区进行中**不**恢复跟随——否则自动滚屏会把正在选的内容拖走。
    fn settle_scroll(&mut self) {
        let max = self.max_scroll();
        if self.follow_bottom {
            self.scroll_offset = max;
        } else {
            self.scroll_offset = self.scroll_offset.min(max);
            if self.selection.is_none() && self.scroll_offset >= max {
                self.follow_bottom = true;
            }
        }
    }

    /// 渲染层回报对话区几何（`render::ui` 的返回值）
    fn note_frame(&mut self, info: render::FrameInfo) {
        self.chat_viewport = info.viewport_rows as usize;
        self.chat_inner = Some(info.chat_inner);
        self.input_view = Some(info.input_view);
    }

    /// 已回到底部（或内容本来就不足一屏）时恢复跟随
    ///
    /// 在应用事件改写内容**之前**调用：此时 `max_scroll` 还是用户看到的
    /// 那一帧的口径，能正确判断「用户是否停在底部」。
    fn adopt_bottom_if_at_bottom(&mut self) {
        if self.selection.is_some() {
            return; // 选区进行中不恢复跟随，避免自动滚屏拖走选区
        }
        if !self.follow_bottom && self.scroll_offset >= self.max_scroll() {
            self.follow_bottom = true;
        }
    }

    /// 手动向上滚动 `lines` 行；从跟随态开始滚动时先锚定当前底部
    fn scroll_up(&mut self, lines: usize) {
        if lines == 0 {
            return;
        }
        let max = self.max_scroll();
        let current = if self.follow_bottom {
            max
        } else {
            self.scroll_offset.min(max)
        };
        self.scroll_offset = current.saturating_sub(lines);
        // 内容不足一屏时「上滚」没有意义，保持跟随
        self.follow_bottom = self.scroll_offset >= max;
    }

    /// 手动向下滚动 `lines` 行；到底后恢复跟随最新输出
    fn scroll_down(&mut self, lines: usize) {
        if lines == 0 {
            return;
        }
        let max = self.max_scroll();
        let current = if self.follow_bottom {
            max
        } else {
            self.scroll_offset.min(max)
        };
        self.scroll_offset = current.saturating_add(lines).min(max);
        self.follow_bottom = self.scroll_offset >= max;
    }

    /// 一页滚动步长：视口高度留 4 行上下文（Pi `PAGE_SCROLL_OVERLAP`）
    fn page_step(&self) -> usize {
        self.chat_viewport.saturating_sub(4).max(1)
    }

    /// 半页滚动步长
    fn half_page_step(&self) -> usize {
        (self.chat_viewport / 2).max(1)
    }

    /// 滚到对话开头（脱离跟随；滚回底部由 [`Self::scroll_down`] 恢复跟随）
    fn scroll_to_top(&mut self) {
        self.follow_bottom = false;
        self.scroll_offset = 0;
    }

    /// 处理鼠标事件：滚轮滚动对话区，左键拖拽按行差滚动
    ///
    /// 鼠标捕获开启后终端不再把拖拽交给原生文本选择（这是让滚轮/拖拽可用的
    /// 必要代价；多数终端可按住 Shift 临时恢复选择）。其它按钮与移动忽略。
    fn handle_mouse_event(&mut self, mouse: MouseEvent) {
        // 全屏模态打开时鼠标不碰背后的对话区
        if self.session_tree.is_some() || self.search_overlay.is_some() {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                let lines = self.wheel.next(-1, self.wheel_ms());
                self.scroll_up(lines);
            }
            MouseEventKind::ScrollDown => {
                let lines = self.wheel.next(1, self.wheel_ms());
                self.scroll_down(lines);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.on_scrollbar(mouse) {
                    // 右缘滚动条：拖拽滚动
                    self.selection = None;
                    self.clear_input_selection();
                    self.scrollbar_drag = true;
                    self.scrollbar_to_row(mouse.row);
                } else if let Some(offset) = self.input_offset_from_mouse(mouse, false) {
                    // 输入框文本区按下：开始输入选区（与对话选区互斥）。
                    // 点进输入框即聚焦编辑——否则用户点完还得再按 i 才能打字。
                    self.input_mode = InputMode::Editing;
                    self.selection = None;
                    self.selecting = false;
                    self.cursor_position = offset;
                    // 光标挪到别处，旧补全会话的 token 区间已失效
                    self.completion = None;
                    self.input_selection = Some(InputSelection {
                        anchor: offset,
                        focus: offset,
                    });
                    self.input_selecting = true;
                } else if let Some(pos) = self.sel_pos(mouse) {
                    // 内容区按下（普通/Shift 同效）= 开始选区；冻结自动跟随，
                    // 否则流式输出的自动滚屏会把正在选的内容拖走
                    self.clear_input_selection();
                    self.follow_bottom = false;
                    self.selection = Some(selection::Selection::new(pos, pos));
                    self.selecting = true;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.input_selecting {
                    if let Some(offset) = self.input_offset_from_mouse(mouse, true) {
                        self.cursor_position = offset;
                        if let Some(sel) = self.input_selection.as_mut() {
                            sel.focus = offset;
                        }
                    }
                } else if self.selecting {
                    if let Some(pos) = self.sel_pos(mouse) {
                        if let Some(sel) = self.selection.as_mut() {
                            sel.focus = pos;
                        }
                    }
                } else if self.scrollbar_drag {
                    self.scrollbar_to_row(mouse.row);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.scrollbar_drag = false;
                self.selecting = false;
                self.input_selecting = false;
                // 选区保留（Ctrl+C / Ctrl+Insert 复制），不在松开时自动复制
            }
            _ => {}
        }
    }

    /// 鼠标位置 → 对话文档 (物理行, 显示列)；在对话区外返回 None
    fn sel_pos(&self, mouse: MouseEvent) -> Option<selection::SelPos> {
        let inner = self.chat_inner?;
        if mouse.row < inner.y || mouse.row >= inner.y + inner.height {
            return None;
        }
        if mouse.column < inner.x || mouse.column >= inner.x + inner.width {
            return None;
        }
        let top = if self.follow_bottom {
            self.max_scroll()
        } else {
            self.scroll_offset.min(self.max_scroll())
        };
        Some(selection::SelPos {
            row: top + (mouse.row - inner.y) as usize,
            col: (mouse.column - inner.x) as usize,
        })
    }

    /// 复制当前选区到剪贴板（OSC52），**保留**选区（可 Ctrl+C 反复复制）
    ///
    /// 反馈走 `status_flash`（瞬时、不入对话历史）——复制是 UI 操作，不该把
    /// 「已复制…」写进发给模型的上下文，也不该 `follow_to_bottom` 跳走选区视图。
    fn copy_selection(&mut self) {
        let Some(sel) = self.selection else {
            return;
        };
        let text = selection::extract(&self.chat_cache.doc.rows, &sel, self.theme.user);
        if text.trim().is_empty() {
            self.status_flash = Some("选区为空".to_string());
            return;
        }
        let n = text.chars().count();
        self.status_flash = Some(match copy_to_clipboard(&text) {
            Ok(()) => format!("已复制 {n} 字符到剪贴板"),
            Err(e) => format!("复制失败：{e}"),
        });
    }

    // ── 输入框选区（Ctrl+A / 鼠标拖选 / Ctrl+C / Ctrl+X / Ctrl+V）──

    /// 输入框选区（夹到字符边界）；空选区视为没有
    fn input_selection_range(&self) -> Option<std::ops::Range<usize>> {
        let sel = self.input_selection?;
        let (a, b) = sel.normalized();
        let start = floor_char_boundary(&self.input, a);
        let end = floor_char_boundary(&self.input, b);
        if start >= end {
            None
        } else {
            Some(start..end)
        }
    }

    fn clear_input_selection(&mut self) {
        self.input_selection = None;
        self.input_selecting = false;
    }

    /// 取走当前选区并清空选中状态（调用方负责真正删除文本）
    fn take_input_selection(&mut self) -> Option<std::ops::Range<usize>> {
        let range = self.input_selection_range();
        self.clear_input_selection();
        range
    }

    /// Ctrl+A：全选输入框（空输入时无动作）
    fn select_all_input(&mut self) {
        if self.input.is_empty() {
            return;
        }
        self.input_selection = Some(InputSelection {
            anchor: 0,
            focus: self.input.len(),
        });
        self.cursor_position = self.input.len();
    }

    /// 选区文本（折叠的粘贴标记展开成原文，剪贴板里是用户看到的真实内容）
    fn selected_input_text(&self, range: &std::ops::Range<usize>) -> String {
        self.pasted.expand(&self.input[range.clone()])
    }

    /// Ctrl+C / Ctrl+Insert：复制输入框选区（保留选区），返回是否处理
    fn copy_input_selection(&mut self) -> bool {
        let Some(range) = self.input_selection_range() else {
            return false;
        };
        let text = self.selected_input_text(&range);
        if text.trim().is_empty() {
            self.status_flash = Some("选区为空".to_string());
            return true;
        }
        let n = text.chars().count();
        self.status_flash = Some(match copy_to_clipboard(&text) {
            Ok(()) => format!("已复制 {n} 字符到剪贴板"),
            Err(e) => format!("复制失败：{e}"),
        });
        true
    }

    /// Ctrl+X：剪切输入框选区（进剪贴板 + kill ring，可 Ctrl+Y 贴回）
    fn cut_input_selection(&mut self) {
        let Some(range) = self.input_selection_range() else {
            return;
        };
        let text = self.selected_input_text(&range);
        self.record_undo();
        self.input.replace_range(range.clone(), "");
        self.cursor_position = range.start;
        self.clear_input_selection();
        if text.is_empty() {
            return;
        }
        let n = text.chars().count();
        self.kill_ring.push(text.clone());
        self.status_flash = Some(match copy_to_clipboard(&text) {
            Ok(()) => format!("已剪切 {n} 字符"),
            Err(e) => format!("已剪切 {n} 字符（写入剪贴板失败：{e}）"),
        });
    }

    /// ←/→：有选区时收起选区（左到起点、右到终点），返回是否处理
    fn collapse_input_selection(&mut self, to_end: bool) -> bool {
        let Some(range) = self.input_selection_range() else {
            return false;
        };
        self.cursor_position = if to_end { range.end } else { range.start };
        self.clear_input_selection();
        true
    }

    /// Ctrl+V / Shift+Insert：从系统剪贴板粘贴（走与 bracketed paste 同一条入口）
    fn paste_from_clipboard(&mut self) {
        match read_clipboard() {
            Ok(text) if !text.is_empty() => self.handle_paste(text),
            Ok(_) => self.status_flash = Some("剪贴板为空".to_string()),
            Err(e) => self.status_flash = Some(format!("读取剪贴板失败：{e}")),
        }
    }

    /// 鼠标 → 输入缓冲的字节偏移；`clamp` 为真时（拖选中）越界按首/尾处理
    fn input_offset_from_mouse(&self, mouse: MouseEvent, clamp: bool) -> Option<usize> {
        let view = self.input_view?;
        let rect = view.text_rect;
        if rect.width == 0 || rect.height == 0 {
            return None;
        }
        if clamp {
            if mouse.row < rect.y {
                return Some(0);
            }
            if mouse.row >= rect.y + rect.height {
                return Some(self.input.len());
            }
            if mouse.column < rect.x {
                return Some(self.input_offset_at_phys(
                    view.scroll + (mouse.row - rect.y) as usize,
                    0,
                    rect.width as usize,
                ));
            }
        } else if mouse.row < rect.y
            || mouse.row >= rect.y + rect.height
            || mouse.column < rect.x
            || mouse.column >= rect.x + rect.width
        {
            return None;
        }
        let col = (mouse.column.saturating_sub(rect.x)) as usize;
        Some(self.input_offset_at_phys(
            view.scroll + (mouse.row - rect.y) as usize,
            col,
            rect.width as usize,
        ))
    }

    /// 输入框第 `phys_row` 个物理行、显示列 `col` → 输入缓冲字节偏移
    ///
    /// 走与渲染完全相同的折行管线（`wrap_row_indexed` + 显示投影），保证
    /// 鼠标选中的字符就是屏幕上那一个；占位符整体按标记处理（不选进内部）。
    fn input_offset_at_phys(&self, phys_row: usize, col: usize, width: usize) -> usize {
        let width = width.max(1);
        let mut row_base = 0usize;
        let mut line_base = 0usize;
        for line in self.input.split('\n') {
            let proj = self.pasted.project(line);
            let row = rows::CachedRow::styled(Style::default(), proj.text.clone());
            let pieces = wrap::wrap_row_indexed(&row, width);
            if phys_row < row_base + pieces.len() {
                let (_, start, end) = pieces[phys_row - row_base];
                let chars: Vec<char> = proj.text.chars().collect();
                let char_bytes: Vec<usize> = proj
                    .text
                    .char_indices()
                    .map(|(b, _)| b)
                    .chain(std::iter::once(proj.text.len()))
                    .collect();
                let mut idx = start.min(chars.len());
                let mut w = 0usize;
                while idx < end {
                    let cw = chars[idx].width().unwrap_or(0);
                    if w + cw > col {
                        break;
                    }
                    w += cw;
                    idx += 1;
                }
                let display_byte = char_bytes[idx.min(char_bytes.len() - 1)];
                let raw = line_base + proj.map[display_byte];
                return tui_edit::snap_out_of_marker(&self.input, raw);
            }
            row_base += pieces.len();
            line_base += line.len() + 1;
        }
        // 指针在已有内容之下（内容刚变短的一帧）：落到末尾
        self.input.len()
    }

    /// 命中测试：鼠标是否落在对话区滚动条（右缘贴条，且内容真溢出）
    fn on_scrollbar(&self, mouse: MouseEvent) -> bool {
        let Some(inner) = self.chat_inner else {
            return false;
        };
        if inner.width == 0 || inner.height == 0 {
            return false;
        }
        // 只有内容溢出视口时渲染层才画滚动条，命中口径与之一致
        let overflows = self.chat_cache.doc.rows.len() > self.chat_viewport;
        overflows
            && mouse.column == inner.x + inner.width - 1
            && mouse.row >= inner.y
            && mouse.row < inner.y + inner.height
    }

    /// 滚动条拖拽：把指针行映射到滚动比例（顶行=0，底行=max_scroll）
    fn scrollbar_to_row(&mut self, row: u16) {
        let Some(inner) = self.chat_inner else {
            return;
        };
        if inner.height == 0 {
            return;
        }
        let max = self.max_scroll();
        let span = inner.height.saturating_sub(1).max(1) as f64;
        let frac = (row.saturating_sub(inner.y) as f64) / span;
        self.scroll_offset = ((frac * max as f64).round() as usize).min(max);
        self.follow_bottom = self.scroll_offset >= max;
    }

    /// 滚轮加速的单调时钟（毫秒）
    fn wheel_ms(&self) -> u64 {
        self.wheel_clock.elapsed().as_millis() as u64
    }

    // ── 输入历史（借鉴 Pi editor-component 的 History 约定）──
    //
    // 编辑态在**首行 ↑ / 末行 ↓** 且输入框为空（或正在浏览历史）时翻历史；
    // 有正文时 ↑↓ 仍是移行/滚动——绝不覆盖用户正在打的字。浏览到尽头还原
    // 开始浏览前的草稿。

    /// 历史条数上限（超出淘汰最旧）
    const HISTORY_LIMIT: usize = 100;

    /// 发送成功后记入历史（相邻重复去重，超出上限淘汰最旧）
    fn remember_history(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if self.history.last().map(String::as_str) == Some(text) {
            self.history_index = None;
            self.history_draft.clear();
            return;
        }
        self.history.push(text.to_string());
        if self.history.len() > Self::HISTORY_LIMIT {
            self.history.remove(0);
        }
        self.history_index = None;
        self.history_draft.clear();
        if self.history_persist {
            save_tui_history(&self.history);
        }
    }

    /// ↑ 翻到更早一条历史；返回 false 表示无可翻（调用方回退成滚动）
    ///
    /// shell/readline 约定（Pi editor History 同）：光标已在首行时 ↑ 就翻历史，
    /// 当前输入作为草稿暂存，↓ 到尽头可完整还原——不丢用户正在打的字。
    fn recall_history_prev(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        let idx = match self.history_index {
            None => {
                self.history_draft = self.input.clone();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_index = Some(idx);
        self.input = self.history[idx].clone();
        self.cursor_position = self.input.len();
        true
    }

    /// ↓ 翻到更新一条历史；到尽头还原草稿。返回 false 表示未在浏览
    fn recall_history_next(&mut self) -> bool {
        let Some(i) = self.history_index else {
            return false;
        };
        if i + 1 < self.history.len() {
            self.history_index = Some(i + 1);
            self.input = self.history[i + 1].clone();
        } else {
            self.history_index = None;
            self.input = std::mem::take(&mut self.history_draft);
        }
        self.cursor_position = self.input.len();
        true
    }

    // ── 输入补全（借鉴 Pi autocomplete + SelectList）──
    //
    // 编辑态补全「斜杠命令 / 文件路径 / `@` 附件」，候选以**下拉列表**展示
    // （渲染层 `render_completion_menu`），不再只靠 Tab 盲循环：
    // - Tab（或输入 `@`）打开/循环；↑↓ 移动高亮；
    // - Enter 应用选中候选，斜杠 token 应用后放行给发送（Pi 同款 fall-through）；
    // - Esc 关闭；可打印字符与退格在菜单打开时**实时过滤**候选；
    // - 其余按键关闭菜单后落回编辑分发。
    // 菜单打开期间 ↑↓ 归候选导航，多行草稿的移行先按 Esc——与 Pi 一致。

    /// 构建光标前 token 的候选池（斜杠命令带描述，路径/`@` 走文件系统）
    fn build_candidates(&self, token: &str) -> Vec<complete::Candidate> {
        if token.starts_with('/') {
            complete::slash_candidates(token)
        } else {
            let cwd = std::path::PathBuf::from(&self.executor.context().working_dir);
            complete::token_candidates(token, &cwd)
        }
    }

    /// Tab：补全光标前 token；有候选时消费事件并返回 true
    ///
    /// 已有会话且 token 未变 → 应用当前候选并前进（循环）；否则重新构建。
    fn try_complete(&mut self) -> bool {
        let cursor = self.cursor_position.min(self.input.len());
        let (start, end) = complete::token_span(&self.input, cursor);
        // 同一 token 连续 Tab：应用当前候选并循环下一个
        if let Some(session) = self.completion.as_mut() {
            if session.span == (start, end) && !session.candidates.is_empty() {
                session.advance();
                let chosen = session.current().label.clone();
                self.apply_completion(start, end, &chosen);
                self.refresh_completion();
                return true;
            }
        }
        let token = self.input[start..end].to_string();
        let candidates = self.build_candidates(&token);
        if candidates.is_empty() {
            self.completion = None;
            return false;
        }
        let chosen = candidates[0].label.clone();
        self.apply_completion(start, end, &chosen);
        // 多候选才保留会话供下拉展示与 Tab 循环；单候选用完即弃，让下次 Tab 对
        // **新** token 重新补全（如目录 `sub/` → 列出其内容，连续补全更顺手）
        self.completion = if candidates.len() > 1 {
            Some(complete::Completion {
                span: (start, start + chosen.len()),
                candidates,
                index: 0,
            })
        } else {
            None
        };
        true
    }

    /// 菜单打开时的实时过滤：按当前光标 token 重建候选（输入变了仍可继续筛选）
    ///
    /// 返回 true 表示菜单还开着。token 变空或无候选时关闭菜单。
    fn refresh_completion(&mut self) -> bool {
        let cursor = self.cursor_position.min(self.input.len());
        let (start, end) = complete::token_span(&self.input, cursor);
        let token = self.input[start..end].to_string();
        if token.is_empty() {
            self.completion = None;
            return false;
        }
        let candidates = self.build_candidates(&token);
        if candidates.is_empty() {
            self.completion = None;
            return false;
        }
        let Some(session) = self.completion.as_mut() else {
            return false;
        };
        session.span = (start, end);
        session.candidates = candidates;
        session.index = session.index.min(session.candidates.len() - 1);
        true
    }

    /// 菜单打开期间的按键：`Some(true)` 已消费、`None` 关闭菜单并放行给编辑分发
    fn handle_completion_key(&mut self, key: KeyEvent) -> Option<bool> {
        let no_mods = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Up if no_mods => {
                if let Some(session) = self.completion.as_mut() {
                    if session.index == 0 {
                        session.index = session.candidates.len() - 1;
                    } else {
                        session.index -= 1;
                    }
                }
                Some(true)
            }
            KeyCode::Down if no_mods => {
                if let Some(session) = self.completion.as_mut() {
                    session.advance();
                }
                Some(true)
            }
            KeyCode::Tab if no_mods => {
                self.try_complete();
                Some(true)
            }
            KeyCode::Enter if no_mods => {
                // 应用当前候选；斜杠 token 应用后放行给发送（Pi fall-through）
                let falls_through = self.apply_selected_candidate();
                if falls_through {
                    None
                } else {
                    Some(true)
                }
            }
            KeyCode::Esc => {
                self.completion = None;
                Some(true)
            }
            KeyCode::Char(c) if no_mods => {
                self.insert_char(c);
                self.refresh_completion();
                Some(true)
            }
            KeyCode::Backspace => {
                self.delete_char();
                self.refresh_completion();
                Some(true)
            }
            // ←→ / Home / End 等移动光标的编辑动作：关闭菜单后照常分发
            KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End => {
                self.completion = None;
                None
            }
            _ => {
                self.completion = None;
                None
            }
        }
    }

    /// 应用当前选中的候选到输入框；返回是否放行给后续分发（斜杠 token → 发送）
    ///
    /// 应用即「选定」：菜单随之关闭（Tab 循环负责换下一个候选）。
    fn apply_selected_candidate(&mut self) -> bool {
        let (start, end, label) = {
            let Some(session) = self.completion.as_ref() else {
                return false;
            };
            let (start, end) = session.span;
            (start, end, session.current().label.clone())
        };
        let was_slash = label.starts_with('/');
        self.apply_completion(start, end, &label);
        self.completion = None;
        was_slash
    }

    /// 把 `[start, end)` 换成候选文本并把光标挪到末尾
    fn apply_completion(&mut self, start: usize, end: usize, chosen: &str) {
        self.clear_input_selection();
        self.record_undo();
        self.input.replace_range(start..end, chosen);
        self.cursor_position = start + chosen.len();
    }

    /// 任何改动输入的操作都先作废补全会话（避免旧候选写回新输入）
    fn invalidate_completion(&mut self) {
        self.completion = None;
    }

    // ── 外部编辑器（借鉴 Pi `external-editor.ts`）──
    //
    // 编辑态 Ctrl+G：把当前草稿写进临时文件，挂起 TUI（还原终端）→ 启动
    // `$VISUAL`/`$EDITOR` 编辑 → 读回全文替换草稿。长提示词用真正的编辑器写
    // 比在单行输入框里敲舒服得多。挂起/恢复成对出现，编辑器崩溃也照样恢复。

    /// 用 `$VISUAL`/`$EDITOR` 编辑当前输入（阻塞到编辑器退出）
    fn open_external_editor(&mut self) {
        let editor = std::env::var("VISUAL")
            .or_else(|_| std::env::var("EDITOR"))
            .unwrap_or_else(|_| {
                if cfg!(windows) {
                    "notepad".to_string()
                } else {
                    "vi".to_string()
                }
            });
        // 编辑器命令支持带参数（Pi 同款按空白切分，如 `code -w`）：
        // 整串当程序名会「找不到命令」。带引号路径不支持——Pi 同一限制。
        let mut parts = editor.split_whitespace();
        let program = parts.next().unwrap_or(&editor).to_string();
        let editor_args: Vec<String> = parts.map(str::to_string).collect();

        // 写入临时文件前先**展开粘贴标记**（对标 Pi 51313540a）：缓冲里的
        // `[粘贴 N 行]` 占位符是私用区标记，直接落盘用户会在编辑器里看到
        // 乱码字符。展开成原文交给编辑器，读回后即普通文本（占位符不再复原，
        // 与 Pi `setText` 清空 pastes Map 同语义）。
        let draft = self.pasted.expand(&self.input);
        self.completion = None;

        let mut tmp = match tempfile::Builder::new()
            .prefix("sinocode-edit-")
            .suffix(".md")
            .tempfile()
        {
            Ok(t) => t,
            Err(e) => {
                self.push_notice(&format!("无法创建临时文件：{e}"));
                return;
            }
        };
        if let Err(e) = std::io::Write::write_all(&mut tmp, draft.as_bytes()) {
            self.push_notice(&format!("无法写入临时文件：{e}"));
            return;
        }

        // 挂起 TUI：还原终端（离开备用屏 + 关 raw/鼠标），编辑器接管
        if let Err(e) = suspend_terminal() {
            self.push_notice(&format!("挂起 TUI 失败：{e}"));
            return;
        }
        let path = tmp.path().to_path_buf();
        let status = std::process::Command::new(&program)
            .args(&editor_args)
            .arg(&path)
            .status();
        if let Err(e) = resume_terminal() {
            eprintln!("恢复 TUI 失败: {e}");
        }
        // 备用屏重建后强制下一帧重发程序状态（suspend 时已清空）
        self.last_osc_state = None;

        match status {
            Ok(s) if s.success() => match std::fs::read_to_string(&path) {
                Ok(text) => {
                    self.invalidate_completion();
                    self.clear_input_selection();
                    self.input = tui_edit::normalize_editor_readback(&text);
                    self.cursor_position = self.input.len();
                }
                Err(e) => self.push_notice(&format!("读回编辑结果失败：{e}")),
            },
            Ok(s) => self.push_notice(&format!("编辑器退出码 {s}，草稿保持不变")),
            Err(e) => self.push_notice(&format!("启动编辑器 {program} 失败：{e}")),
        }
    }

    /// 处理键盘事件
    fn handle_key_event(&mut self, key: KeyEvent, tx: &mpsc::UnboundedSender<AppEvent>) -> bool {
        // Windows 终端（Windows Terminal/conpty）对每个键都会上报 Press 与 Release
        // 两种事件（crossterm 0.24+；macOS/Linux 只报 Press），不过滤时 Release 会被
        // 再处理一遍：字符插入两次（"你好"→"你你好好"）、发送/审批等动作触发两遍。
        // 只处理 Press 与按住不放的 Repeat，忽略 Release。
        if key.kind == KeyEventKind::Release {
            return true;
        }
        // 任意按键清除瞬时反馈（如「已复制」），提示栏回到快捷键
        self.status_flash = None;

        // 全屏会话树浏览器（/tree）：type-to-search/树形导航，优先级高于
        // 其它模态（与搜索 overlay 同级）；Enter 载入选中会话后关闭
        if self.session_tree.is_some() {
            return self.handle_session_tree_key(key, tx);
        }

        // 搜索 overlay（/find 无参）：优先级最高，自带文本输入缓冲，
        // 所有按键都在这里消费，绝不外泄到输入框或 Normal 态
        if self.search_overlay.is_some() {
            return self.handle_search_overlay_key(key);
        }

        // 会话选择器模态（/resume 无参打开）：占用键盘，优先于编辑/普通模式，
        // ↑↓/数字/回车/Esc 全归它，回车前不让任何字符漏进输入框。
        if self.session_picker.is_some() {
            return self.handle_session_picker_key(key, tx);
        }

        // 模型选择器模态（/model 无参打开）：同款占用键盘交互
        if self.model_picker.is_some() {
            return self.handle_model_picker_key(key);
        }

        // Ctrl+A：编辑态全选输入框（审批挂起时审批层吞掉一切，不抢）
        if self.input_mode == InputMode::Editing
            && self.pending_approval.is_none()
            && key.code == KeyCode::Char('a')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.select_all_input();
            return true;
        }
        // Ctrl+C / Ctrl+Insert 复制选区（跨模式优先）：输入框选区优先于对话
        // 选区；两者都没有时 Ctrl+C 仍走原语义（编辑态的「请使用 /exit」提示）。
        let is_copy = (key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL))
            || (key.code == KeyCode::Insert && key.modifiers.contains(KeyModifiers::CONTROL));
        if is_copy {
            if self.input_selection_range().is_some() {
                self.copy_input_selection();
                return true;
            }
            if self.selection.is_some() {
                self.copy_selection();
                return true;
            }
        }
        // 审批优先于一切输入模式：此时后台循环正挂起等待，
        // 任何按键都不应被当成编辑操作或退出指令。
        if self.pending_approval.is_some() {
            return self.handle_approval_key(key);
        }
        // 补全菜单打开期间，按键先归候选导航/应用（编辑分发前拦截）；
        // 未被菜单消费的键关闭菜单后照常分发。
        if self.input_mode == InputMode::Editing
            && self.pending_approval.is_none()
            && self.completion.is_some()
        {
            if let Some(handled) = self.handle_completion_key(key) {
                return handled;
            }
        }
        match self.input_mode {
            InputMode::Normal => self.handle_normal_mode(key, tx),
            InputMode::Editing => self.handle_editing_mode(key, tx),
        }
    }

    /// 处理审批等待期间的按键：`y` 本次 / `a` 本会话 / `s` 始终 / `c` 这条命令 /
    /// `p` 该路径 / `n`·`Esc` 拒绝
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
        let (can_grant, can_grant_path, can_persist_allow, command_target) = self
            .pending_approval
            .as_ref()
            .map(|pending| {
                (
                    pending.can_grant,
                    pending.path_target.is_some(),
                    pending.can_persist_allow,
                    pending.command_target.clone(),
                )
            })
            .unwrap_or((false, false, false, None));
        let decision = match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') if can_grant => Some(TuiApproval::Once),
            KeyCode::Char('a') | KeyCode::Char('A') if can_grant => Some(TuiApproval::Session),
            KeyCode::Char('s') | KeyCode::Char('S') if can_persist_allow => {
                Some(TuiApproval::Always)
            }
            // `[c]`：specifier 级细授权（§9.28）。可用性与 `[s]` 同门
            // （can_persist_allow——specifier 规则同在 allow 列表、同一位次），
            // 且只在命令类工具亮（command_target 由后台循环从参数里解析）。
            KeyCode::Char('c') | KeyCode::Char('C')
                if can_persist_allow && command_target.is_some() =>
            {
                Some(TuiApproval::AlwaysCommand(command_target.unwrap()))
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
    /// 签名未变时零成本复用；内容变化时也只重建**实时段**——压缩归档段
    /// 只在压缩/换宽度时重建，长会话流式输出的每帧成本不再随历史归档增长
    /// （「每帧全量重建 `Vec<Line>`」的根因见 §9.9 边界 1）。渲染层只读
    /// `chat_cache`，不改状态——缓存归属状态侧，分层约定不破。
    fn sync_chat_cache(&mut self, width: u16) {
        let key = self.chat_cache_key(width);
        if self.chat_cache.key == key {
            return;
        }

        let archived_key = (
            self.archived_messages.len(),
            self.archived_messages
                .last()
                .map(|m| m.content.text_len())
                .unwrap_or(0),
            width,
        );
        if self.chat_cache.archived_key != archived_key {
            // 归档变了（上下文压缩 / 换宽度）：重建归档段，再整体拼一次。
            // 这是低频路径——流式 token 不会进这里。
            let archived_count = chat_doc::display_message_count_in(&self.archived_messages);
            let archived = chat_doc::build_archived(self, width as usize);
            let live = chat_doc::build_live(self, width as usize, archived_count);
            self.chat_cache.doc = chat_doc::combine(&archived, live);
            self.chat_cache.archived = archived;
            self.chat_cache.archived_key = archived_key;
            self.chat_cache.archived_count = archived_count;
        } else {
            // 只重建实时段：保留归档前缀，truncate + extend 不重扫历史归档
            // （长会话流式输出的每帧成本只跟当前 `messages` 有关）。
            let archived_count = self.chat_cache.archived_count;
            let live = chat_doc::build_live(self, width as usize, archived_count);
            let archived_rows = self.chat_cache.archived.rows.len();
            let archived_cards = self.chat_cache.archived.card_rows.len();
            let archived_prompts = self.chat_cache.archived.prompt_rows.len();

            let doc = &mut self.chat_cache.doc;
            doc.rows.truncate(archived_rows);
            doc.rows.extend(live.rows);
            doc.card_rows.truncate(archived_cards);
            doc.card_rows.extend(
                live.card_rows
                    .into_iter()
                    .map(|(id, row)| (id, row + archived_rows)),
            );
            doc.prompt_rows.truncate(archived_prompts);
            doc.prompt_rows
                .extend(live.prompt_rows.into_iter().map(|row| row + archived_rows));
        }
        self.chat_cache.key = key;
    }

    /// 当前状态的内容签名（对照 `ChatCacheKey` 字段注释核对覆盖面）
    ///
    /// `width` 由调用方传（对话区内宽——布局的派生值，`App` 不持有终端尺寸）；
    /// 折行宽度变化本身就是重建信号（§9.2 #6 的 resize 语义）。
    fn chat_cache_key(&self, width: u16) -> ChatCacheKey {
        ChatCacheKey {
            messages: chat_doc::messages_signature(&self.archived_messages, &self.messages),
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
            turn_summary: self.turn_summary.as_ref().map(|s| {
                (
                    s.elapsed.as_secs(),
                    s.prompt_tokens,
                    s.completion_tokens,
                    s.ok,
                    s.label,
                )
            }),
            queued: self.queue_signature(),
            theme_light: self.theme == theme::Theme::light(),
            diff_full: self.diff_full,
            animation_frame: self.animation_frame,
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
            self.follow_bottom = false;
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

    /// 跳到上一条（`forward=false`）或下一条用户消息（Pi `scrollToPrompt`）
    ///
    /// 以当前视口顶行为基准找最近的用户消息行；跳转后脱离跟随（在历史里定位，
    /// 不是跟随最新）。无更早/更晚的用户消息时夹在首/末条不动。
    fn focus_prompt(&mut self, forward: bool) {
        let prompts = &self.chat_cache.doc.prompt_rows;
        if prompts.is_empty() {
            return;
        }
        let current = self.scroll_offset.min(self.max_scroll());
        let target = if forward {
            prompts.iter().copied().find(|&r| r > current)
        } else {
            prompts.iter().copied().filter(|&r| r < current).max()
        };
        if let Some(row) = target {
            self.follow_bottom = false;
            self.scroll_offset = row;
        }
    }

    // ── 全文搜索（借鉴 Pi transcript search）──
    //
    // `/find <词>` 高亮命中行并跳到第一处；`n`/`N`（Normal）循环跳转。
    // 搜索作用于当前对话文档（物理行口径），大小写不敏感子串匹配。

    /// 执行搜索：计算命中行、跳到第一处；无命中时提示并清除
    fn run_search(&mut self, query: &str) {
        let query = query.trim();
        if query.is_empty() {
            self.clear_search();
            return;
        }
        let matches = self.chat_cache.doc.search_rows(query);
        self.search_query = Some(query.to_string());
        if matches.is_empty() {
            self.search_matches.clear();
            self.search_current = 0;
            self.push_notice(&format!("未找到「{query}」"));
            return;
        }
        self.search_matches = matches;
        self.search_current = 0;
        let row = self.search_matches[0];
        self.follow_bottom = false;
        self.scroll_offset = row;
        // 命中计数走瞬时反馈（Pi 的搜索 overlay 有 i/N 指示，这里用快捷栏
        // 承载同一信息；任意按键清除，n/N 跳转时刷新）
        let n = self.search_matches.len();
        self.status_flash = Some(format!("找到 {n} 处「{query}」 · n/N 跳转"));
    }

    /// 清除搜索高亮与状态
    fn clear_search(&mut self) {
        self.search_query = None;
        self.search_matches.clear();
        self.search_current = 0;
        self.search_overlay = None;
    }

    /// 打开交互式搜索 overlay（`/find` 无参）。有参调用 `run_search` 兼容旧行为。
    ///
    /// overlay 的计数常驻在浮动框里，不依赖会被任意按键清掉的 `status_flash`；
    /// 打开时若有既有搜索词则预填，方便接着改词。
    fn open_search_overlay(&mut self) {
        let query = self.search_query.clone().unwrap_or_default();
        let cursor = query.len();
        self.search_overlay = Some(SearchOverlay { query, cursor });
        self.recompute_search_overlay();
    }

    /// overlay 内逐字实时重算：命中行、当前下标、视口定位全部刷新。
    /// 与 `run_search` 的区别是不 `push_notice`（不污染对话历史）、空查询
    /// 直接清空结果态（浮动框显示 0/0）。
    fn recompute_search_overlay(&mut self) {
        let Some(overlay) = &self.search_overlay else {
            return;
        };
        let query = overlay.query.trim().to_string();
        if query.is_empty() {
            self.search_query = None;
            self.search_matches.clear();
            self.search_current = 0;
            return;
        }
        let matches = self.chat_cache.doc.search_rows(&query);
        self.search_query = Some(query);
        self.search_matches = matches;
        self.search_current = 0;
        if let Some(&row) = self.search_matches.first() {
            self.follow_bottom = false;
            self.scroll_offset = row;
        }
    }

    /// 搜索 overlay 的按键处理：打印字符进查询缓冲、Backspace 删除、
    /// ←→ 移字节光标、n/N（或 ↑↓）跳转、Enter 关闭保留高亮、Esc/Ctrl+C
    /// 关闭并清除。所有其他按键吞掉，绝不下沉到输入框或 Normal 态。
    fn handle_search_overlay_key(&mut self, key: KeyEvent) -> bool {
        use crossterm::event::KeyCode;
        match key.code {
            KeyCode::Esc => {
                self.clear_search();
                self.input_mode = InputMode::Normal;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.clear_search();
                self.input_mode = InputMode::Normal;
            }
            KeyCode::Enter => {
                // 关闭 overlay，保留高亮与 n/N 导航结果；回到 Normal 态
                self.search_overlay = None;
                self.input_mode = InputMode::Normal;
                let n = self.search_matches.len();
                if n > 0 {
                    self.status_flash = Some(format!(
                        "找到 {n} 处「{}」 · n/N 跳转",
                        self.search_query.as_deref().unwrap_or("")
                    ));
                }
            }
            // 跳转用 ↑/↓ 与 Ctrl+n/Ctrl+N：字母 n/N 必须能作为搜索词输入
            // （Pi 的 overlay 用按钮，这里避开语义冲突）。Normal 态仍有 n/N。
            KeyCode::Down => self.search_step(true),
            KeyCode::Up => self.search_step(false),
            KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.search_step(true)
            }
            KeyCode::Char('N') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.search_step(false)
            }
            KeyCode::Backspace => {
                if let Some(o) = &mut self.search_overlay {
                    if o.cursor > 0 {
                        let mut pos = o.cursor - 1;
                        while pos > 0 && !o.query.is_char_boundary(pos) {
                            pos -= 1;
                        }
                        o.query.remove(pos);
                        o.cursor = pos;
                    }
                }
                self.recompute_search_overlay();
            }
            KeyCode::Left => {
                if let Some(o) = &mut self.search_overlay {
                    if o.cursor > 0 {
                        let mut pos = o.cursor - 1;
                        while pos > 0 && !o.query.is_char_boundary(pos) {
                            pos -= 1;
                        }
                        o.cursor = pos;
                    }
                }
            }
            KeyCode::Right => {
                if let Some(o) = &mut self.search_overlay {
                    if o.cursor < o.query.len() {
                        let mut pos = o.cursor + 1;
                        while pos < o.query.len() && !o.query.is_char_boundary(pos) {
                            pos += 1;
                        }
                        o.cursor = pos;
                    }
                }
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                // n/N 已在上面单独消费，这里只接其余可打印字符
                if let Some(o) = &mut self.search_overlay {
                    o.query.insert(o.cursor, c);
                    o.cursor += c.len_utf8();
                }
                self.recompute_search_overlay();
            }
            _ => {} // 吞掉其余按键（含 PgUp/PgDn/Tab/Ctrl 组合）
        }
        true
    }

    /// `n`（forward=true）/ `N`（forward=false）循环跳到上/下一处命中
    fn search_step(&mut self, forward: bool) {
        let n = self.search_matches.len();
        if n == 0 {
            return;
        }
        let next = if forward {
            (self.search_current + 1) % n
        } else {
            (self.search_current + n - 1) % n
        };
        self.search_current = next;
        let row = self.search_matches[next];
        self.follow_bottom = false;
        self.scroll_offset = row;
        self.status_flash = Some(format!("第 {} / {} 处", next + 1, n));
    }

    /// 全屏会话树浏览器（/tree）的按键处理：
    /// - 可打印字符 → type-to-search（实时过滤 + 光标保持）
    /// - ↑/↓/PgUp/PgDn/Home/End → 移动光标；←/→（或 h/l）→ 折叠/展开
    /// - Enter → 载入选中会话（复用 `spawn_load_session_into`，与 /resume 同路径）
    /// - Esc / Ctrl+C / q → 关闭。所有其他按键吞掉，不外泄。
    fn handle_session_tree_key(
        &mut self,
        key: KeyEvent,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        use crossterm::event::KeyCode;
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.session_tree = None;
            }
            KeyCode::Esc => {
                self.session_tree = None;
            }
            KeyCode::Enter => {
                if let Some(id) = self
                    .session_tree
                    .as_ref()
                    .and_then(|t| t.selected_id())
                    .map(str::to_string)
                {
                    self.session_tree = None;
                    commands::spawn_load_session_into(tx, id);
                }
            }
            KeyCode::Up => self.session_tree.as_mut().unwrap().move_cursor(-1),
            KeyCode::Down => self.session_tree.as_mut().unwrap().move_cursor(1),
            KeyCode::PageUp => self.session_tree.as_mut().unwrap().move_cursor(-10),
            KeyCode::PageDown => self.session_tree.as_mut().unwrap().move_cursor(10),
            KeyCode::Home => {
                let t = self.session_tree.as_mut().unwrap();
                t.cursor = 0;
            }
            KeyCode::End => {
                let t = self.session_tree.as_mut().unwrap();
                t.cursor = t.rows.len().saturating_sub(1);
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.session_tree.as_mut().unwrap().toggle_expand();
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.session_tree.as_mut().unwrap().toggle_expand();
            }
            KeyCode::Backspace => self.session_tree.as_mut().unwrap().backspace(),
            KeyCode::Char(c)
                if c != 'h'
                    && c != 'l'
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                // h/l 已在上面单独消费；其余字符进查询串
                self.session_tree.as_mut().unwrap().type_char(c);
            }
            _ => {} // 吞掉其余按键
        }
        true
    }

    /// 会话选择器（/resume 无参）的按键处理：↑/↓/PgUp/PgDn 移动、数字直接跳选、
    /// 回车载入选中项、Esc 取消。默认光标第 0 条（最近），故不做任何移动直接
    /// 回车即载入上一次最新会话。选中/取消后回到普通模式，键盘还给对话。
    fn handle_session_picker_key(
        &mut self,
        key: KeyEvent,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        let Some(picker) = self.session_picker.as_mut() else {
            return true;
        };
        let n = picker.sessions.len();
        match key.code {
            KeyCode::Up => {
                picker.num = 0;
                if picker.cursor > 0 {
                    picker.cursor -= 1;
                }
            }
            KeyCode::Down => {
                picker.num = 0;
                if picker.cursor + 1 < n {
                    picker.cursor += 1;
                }
            }
            KeyCode::PageUp => {
                picker.num = 0;
                picker.cursor = picker.cursor.saturating_sub(5).min(n.saturating_sub(1));
            }
            KeyCode::PageDown => {
                picker.num = 0;
                picker.cursor = (picker.cursor + 5).min(n.saturating_sub(1));
            }
            KeyCode::Char(c @ ('0'..='9')) => {
                // 累积数字（1 起）即跳选；封顶防溢出，数字越界时不动光标
                let d = c as u8 - b'0';
                picker.num = picker
                    .num
                    .saturating_mul(10)
                    .saturating_add(d as u32)
                    .min(9999);
                if picker.num >= 1 && (picker.num as usize) <= n {
                    picker.cursor = picker.num as usize - 1;
                }
            }
            KeyCode::Backspace => {
                picker.num /= 10;
            }
            KeyCode::Enter => {
                // 回车：优先用已输入的数字，否则用当前光标（默认第 0 = 最近）
                let idx = if picker.num >= 1 && (picker.num as usize) <= n {
                    picker.num as usize - 1
                } else {
                    picker.cursor
                };
                let id = picker.sessions[idx].id.clone();
                self.session_picker = None;
                self.input_mode = InputMode::Normal;
                commands::spawn_load_session_into(tx, id);
            }
            KeyCode::Esc => {
                self.session_picker = None;
                self.input_mode = InputMode::Normal;
                self.push_notice("已取消 /resume。");
            }
            // Ctrl+C 与 Esc 同义：取消选择器（否则模态会静默吞掉这个常用键）
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.session_picker = None;
                self.input_mode = InputMode::Normal;
                self.push_notice("已取消 /resume。");
            }
            _ => {}
        }
        true
    }

    /// 模型选择器模态按键：↑↓ 移动 / PgUp·PgDn 翻页 / 数字累积跳选 /
    /// Enter 切换（数字优先，缺省光标位）/ Esc·q·Ctrl+C 取消。
    fn handle_model_picker_key(&mut self, key: KeyEvent) -> bool {
        let Some(picker) = self.model_picker.as_mut() else {
            return true;
        };
        let n = picker.models.len();
        match key.code {
            KeyCode::Up => {
                picker.num = 0;
                picker.cursor = picker.cursor.saturating_sub(1);
            }
            KeyCode::Down => {
                picker.num = 0;
                if picker.cursor + 1 < n {
                    picker.cursor += 1;
                }
            }
            KeyCode::PageUp => {
                picker.num = 0;
                picker.cursor = picker.cursor.saturating_sub(5).min(n.saturating_sub(1));
            }
            KeyCode::PageDown => {
                picker.num = 0;
                picker.cursor = (picker.cursor + 5).min(n.saturating_sub(1));
            }
            KeyCode::Home => {
                picker.num = 0;
                picker.cursor = 0;
            }
            KeyCode::End => {
                picker.num = 0;
                picker.cursor = n.saturating_sub(1);
            }
            KeyCode::Char(c @ ('0'..='9')) => {
                // 累积数字（1 起）即跳选；越界不动光标
                let d = c as u8 - b'0';
                picker.num = picker
                    .num
                    .saturating_mul(10)
                    .saturating_add(d as u32)
                    .min(9999);
                if picker.num >= 1 && (picker.num as usize) <= n {
                    picker.cursor = picker.num as usize - 1;
                }
            }
            KeyCode::Backspace => {
                picker.num /= 10;
            }
            KeyCode::Enter => {
                // 回车：优先用已输入的数字，否则用当前光标
                let idx = if picker.num >= 1 && (picker.num as usize) <= n {
                    picker.num as usize - 1
                } else {
                    picker.cursor
                };
                let model = picker.models[idx].clone();
                self.model_picker = None;
                self.apply_model_choice(&model);
            }
            KeyCode::Esc => {
                self.model_picker = None;
                self.push_notice("已取消 /model。");
            }
            // Ctrl+C 与 Esc 同义；q 取消（选择器不收字符输入，单键安全）
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.model_picker = None;
                self.push_notice("已取消 /model。");
            }
            KeyCode::Char('q') => {
                self.model_picker = None;
                self.push_notice("已取消 /model。");
            }
            _ => {}
        }
        true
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
        } else if self.keymap.is(&key, TuiAction::Quit) {
            return false; // 退出
        } else if key.code == KeyCode::Esc {
            // Esc 是语义锚（§9.5）：有选区先清选区；否则生成中 = 停止本轮推理
            // （GUI 同款语义，不退出 TUI）；空闲 = 退出。聚焦卡片时已被上方分支拦截。
            if self.selection.is_some() {
                self.selection = None;
            } else if self.is_generating {
                self.stop_generation();
            } else {
                return false;
            }
        } else if self.keymap.is(&key, TuiAction::ScrollUp) {
            self.scroll_up(1);
        } else if self.keymap.is(&key, TuiAction::ScrollDown) {
            self.scroll_down(1);
        } else if self.keymap.is(&key, TuiAction::HalfPageUp) {
            self.scroll_up(self.half_page_step());
        } else if self.keymap.is(&key, TuiAction::HalfPageDown) {
            self.scroll_down(self.half_page_step());
        } else if self.keymap.is(&key, TuiAction::ScrollToTop) {
            self.scroll_to_top();
        } else if self.keymap.is(&key, TuiAction::ScrollToBottom) {
            self.follow_to_bottom();
        } else if self.keymap.is(&key, TuiAction::JumpPrevPrompt) {
            self.focus_prompt(false);
        } else if self.keymap.is(&key, TuiAction::JumpNextPrompt) {
            self.focus_prompt(true);
        } else if self.keymap.is(&key, TuiAction::SearchNext) {
            self.search_step(true);
        } else if self.keymap.is(&key, TuiAction::SearchPrev) {
            self.search_step(false);
        } else if self.keymap.is(&key, TuiAction::PageUp) {
            self.scroll_up(self.page_step());
        } else if self.keymap.is(&key, TuiAction::PageDown) {
            self.scroll_down(self.page_step());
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
        } else if self.keymap.is(&key, TuiAction::ToggleDiffFull) {
            self.toggle_diff_full();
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

        // Tab 补全优先（Pi Tab/autocomplete 语义）：光标前有可补全 token 时先补全
        // （无修饰的 Tab），无候选才回退成键位表原动作（默认 = 切换面板）。
        if key.code == KeyCode::Tab
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && self.try_complete()
        {
            return true;
        }

        // Ctrl+V / Shift+Insert：从系统剪贴板粘贴（与 bracketed paste 同一条
        // 入口，折叠/展开规则一致）；Ctrl+X 剪切选区
        if (key.code == KeyCode::Char('v') && key.modifiers.contains(KeyModifiers::CONTROL))
            || (key.code == KeyCode::Insert && key.modifiers.contains(KeyModifiers::SHIFT))
        {
            self.invalidate_completion();
            self.paste_from_clipboard();
            return true;
        }
        if key.code == KeyCode::Char('x') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.invalidate_completion();
            self.cut_input_selection();
            return true;
        }

        if self.keymap.is(&key, TuiAction::Send) {
            self.invalidate_completion();
            self.send_message(tx.clone());
        } else if self.keymap.is(&key, TuiAction::InsertNewline) {
            // 多行输入（§9.18）：换行是普通字符插入，undo 帧由 insert_char 压
            self.invalidate_completion();
            self.insert_char('\n');
        } else if self.keymap.is(&key, TuiAction::QuitEditing) {
            // Ctrl+C 不再直接退出 TUI：提示用户使用 /exit 退出
            self.push_notice("请使用/exit来退出");
            return true;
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
            self.invalidate_completion();
            self.delete_word_backward();
        } else if self.keymap.is(&key, TuiAction::KillToEnd) {
            self.invalidate_completion();
            self.kill_to_end();
        } else if self.keymap.is(&key, TuiAction::KillToStart) {
            self.invalidate_completion();
            self.kill_to_start();
        } else if self.keymap.is(&key, TuiAction::Yank) {
            self.invalidate_completion();
            self.yank();
        } else if self.keymap.is(&key, TuiAction::Undo) {
            self.invalidate_completion();
            self.undo_edit();
        } else if self.keymap.is(&key, TuiAction::ExternalEditor) {
            self.invalidate_completion();
            self.open_external_editor();
        } else if self.keymap.is(&key, TuiAction::WordLeft) {
            self.move_word_left();
        } else if self.keymap.is(&key, TuiAction::WordRight) {
            self.move_word_right();
        } else if self.keymap.is(&key, TuiAction::MoveLineUp) {
            self.move_line_or_scroll(-1);
        } else if self.keymap.is(&key, TuiAction::MoveLineDown) {
            self.move_line_or_scroll(1);
        } else if self.keymap.is(&key, TuiAction::PageUp) {
            self.scroll_up(self.page_step());
        } else if self.keymap.is(&key, TuiAction::PageDown) {
            self.scroll_down(self.page_step());
        } else if self.keymap.is(&key, TuiAction::LineStart) {
            self.move_line_start();
        } else if self.keymap.is(&key, TuiAction::LineEnd) {
            self.move_line_end();
        } else if self.keymap.is(&key, TuiAction::ScrollToTop) {
            // 编辑态下 Ctrl+Home / Ctrl+End 仍回到对话首尾；未加修饰的
            // Home/End 已交给 LineStart/LineEnd 处理输入行首尾。
            self.scroll_to_top();
        } else if self.keymap.is(&key, TuiAction::ScrollToBottom) {
            self.follow_to_bottom();
        } else if self.keymap.is(&key, TuiAction::JumpPrevPrompt) {
            self.focus_prompt(false);
        } else if self.keymap.is(&key, TuiAction::JumpNextPrompt) {
            self.focus_prompt(true);
        } else {
            match key.code {
                KeyCode::Char(c) => {
                    if !key.modifiers.contains(KeyModifiers::CONTROL) {
                        self.invalidate_completion();
                        self.insert_char(c);
                    }
                    // 未绑定的 Ctrl 组合必须吞掉：否则会往输入框里打进一个
                    // 字面字符（例如 Ctrl+A 变成 'a'），这是编辑器的假输入。
                }
                KeyCode::Backspace => {
                    self.invalidate_completion();
                    self.delete_char();
                }
                KeyCode::Left => {
                    // 有输入选区先收起到起点（编辑器通例）；带 Ctrl/Alt 却没命中
                    // WordLeft（例如被用户重绑掉）时不降级成逐字符移动。
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && !self.collapse_input_selection(false)
                    {
                        self.move_cursor_left();
                    }
                }
                KeyCode::Right => {
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && !self.collapse_input_selection(true)
                    {
                        self.move_cursor_right();
                    }
                }
                KeyCode::Esc => {
                    if self.input_selection_range().is_some() {
                        // Esc 先清输入选区（与普通模式「有对话选区先清选区」同构）
                        self.clear_input_selection();
                    } else if self.input.is_empty() && self.recall_follow_up() {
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

    /// ↑↓：编辑态在缓冲内上/下移一行（§9.18 边界①），已在首/末行时依次回退：
    /// ① 翻输入历史（空输入或正在浏览时，Pi editor History 约定）→ ② 滚动对话。
    /// 滚动与生成态无关：手动上滚由 `follow_bottom` 保护，不会被流式输出抢走。
    fn move_line_or_scroll(&mut self, delta: isize) {
        self.clear_input_selection();
        if let Some(pos) =
            tui_edit::move_line(&self.input, self.cursor_position, delta, &self.pasted)
        {
            self.cursor_position = pos;
            return;
        }
        if delta < 0 {
            if self.recall_history_prev() {
                return;
            }
        } else if self.recall_history_next() {
            return;
        }
        if delta < 0 {
            self.scroll_up(1);
        } else {
            self.scroll_down(1);
        }
    }

    /// Home：光标到当前逻辑行行首（多行输入按 `\n` 分界；行中时回到本行开头）
    fn move_line_start(&mut self) {
        self.clear_input_selection();
        let cursor = self.cursor_position.min(self.input.len());
        let start = self.input[..cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
        self.cursor_position = tui_edit::snap_out_of_marker(&self.input, start);
    }

    /// End：光标到当前逻辑行行尾（多行输入按 `\n` 分界；行中时到本行末尾）
    fn move_line_end(&mut self) {
        self.clear_input_selection();
        let cursor = self.cursor_position.min(self.input.len());
        let end = self.input[cursor..]
            .find('\n')
            .map(|i| cursor + i)
            .unwrap_or(self.input.len());
        self.cursor_position = tui_edit::snap_out_of_marker(&self.input, end);
    }

    /// Ctrl+←：退回上一个词的起点（落进占位符内部时收到标记起点）
    fn move_word_left(&mut self) {
        self.clear_input_selection();
        let pos = tui_edit::word_start(&self.input, self.cursor_position);
        self.cursor_position = tui_edit::snap_out_of_marker(&self.input, pos);
    }

    /// Ctrl+→：前进到下一个词的终点（落进占位符内部时收到标记起点）
    fn move_word_right(&mut self) {
        self.clear_input_selection();
        let pos = tui_edit::word_end(&self.input, self.cursor_position);
        self.cursor_position = tui_edit::snap_out_of_marker(&self.input, pos);
    }

    /// Ctrl+W：删掉光标前一个词，剪下的内容进 kill ring
    fn delete_word_backward(&mut self) {
        self.clear_input_selection();
        let from = tui_edit::snap_out_of_marker(
            &self.input,
            tui_edit::word_start(&self.input, self.cursor_position),
        );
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
    /// 连按两次清空当前行）
    fn kill_to_end(&mut self) {
        self.clear_input_selection();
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
        self.clear_input_selection();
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
        self.clear_input_selection();
        let Some(chunk) = self.kill_ring.peek().map(str::to_string) else {
            return;
        };
        self.record_undo();
        tui_edit::insert(&mut self.input, &mut self.cursor_position, &chunk);
    }

    /// Ctrl+Z：撤销上一次改动输入文本的操作
    fn undo_edit(&mut self) {
        if let Some((text, cursor)) = self.undo_stack.undo() {
            self.clear_input_selection();
            self.input = text;
            self.cursor_position = cursor;
        }
    }

    /// 在光标位置插入字符（有选区时替换选区，单帧撤销）
    fn insert_char(&mut self, c: char) {
        self.record_undo();
        if let Some(range) = self.take_input_selection() {
            self.input.replace_range(range.clone(), "");
            self.cursor_position = range.start;
        }
        self.input.insert(self.cursor_position, c);
        self.cursor_position += c.len_utf8();
        // `@` 在 token 起始处输入 → 打开附件补全菜单（Pi autocomplete 的触发方式；
        // token 中间的 `@`——如邮箱——不触发）
        if c == '@' {
            let cursor = self.cursor_position.min(self.input.len());
            let (start, _) = complete::token_span(&self.input, cursor);
            if start + 1 == cursor {
                self.open_completion_menu();
            }
        }
        // `/` 作为整行第一个字符输入 → 立即弹出斜杠命令菜单（Claude Code 同款）。
        // 后续字母走 `handle_completion_key` 的 Char 分支实时过滤；菜单默认选中
        // 第 1 项，Enter 应用并放行发送，即「回车直接执行第一项命令」。
        // 行中间的 `/`（如 `src/main`）不触发，避免打断路径输入。
        if c == '/' {
            let cursor = self.cursor_position.min(self.input.len());
            if cursor == 1 && self.input.starts_with('/') {
                self.open_completion_menu();
            }
        }
    }

    /// 打开当前 token 的补全菜单（不写输入；行首 `/` 与 `@` 是自动触发入口，
    /// Tab 走 `try_complete`）
    fn open_completion_menu(&mut self) {
        let cursor = self.cursor_position.min(self.input.len());
        let (start, end) = complete::token_span(&self.input, cursor);
        let token = self.input[start..end].to_string();
        let candidates = self.build_candidates(&token);
        if candidates.is_empty() {
            return;
        }
        self.completion = Some(complete::Completion {
            span: (start, end),
            candidates,
            index: 0,
        });
    }

    /// bracketed paste 粘贴（§9.19）：整段文本一次入缓冲
    ///
    /// 键盘事件路径里粘贴的每个 `\n` 都是 Enter——逐行发送是灾难，所以
    /// `TerminalGuard` 开启 bracketed paste，终端把整段粘贴合成一个
    /// `Event::Paste`。门控与按键一致：审批挂起与普通模式一律吞掉；
    /// 编辑态规范化（`\r\n` → `\n`、剥一个尾换行）后作为**单帧**插入——
    /// 一次粘贴一次撤销。
    ///
    /// 大段粘贴（§9.23）只入占位符：缓冲里留 `[粘贴 N 行]`（原文寄存在
    /// [`tui_edit::PasteStore`]），发送时才展开——否则一次日志粘贴会把输入
    /// 视口撑爆，编辑光标也找不到位置。
    fn handle_paste(&mut self, text: String) {
        // 会话树浏览器打开时，粘贴内容进搜索串（不漏进输入框）
        if let Some(t) = &mut self.session_tree {
            let text = text.replace("\r\n", "\n");
            let text = text.trim_end_matches('\n');
            for c in text.chars() {
                t.query.push(c);
            }
            t.rebuild();
            return;
        }
        // overlay 打开时粘贴内容进查询缓冲（不漏进输入框）；其它模态直接吞掉
        if let Some(o) = &mut self.search_overlay {
            let text = text.replace("\r\n", "\n");
            let text = text.trim_end_matches('\n');
            if !text.is_empty() {
                o.query.insert_str(o.cursor, text);
                o.cursor += text.len();
                self.recompute_search_overlay();
            }
            return;
        }
        if self.pending_approval.is_some() || self.input_mode != InputMode::Editing {
            return;
        }
        let text = text.replace("\r\n", "\n");
        let text = text.strip_suffix('\n').unwrap_or(&text);
        if text.is_empty() {
            return;
        }
        self.invalidate_completion();
        self.record_undo();
        if let Some(range) = self.take_input_selection() {
            self.input.replace_range(range.clone(), "");
            self.cursor_position = range.start;
        }
        if tui_edit::PasteStore::should_fold(text) {
            let marker = self.pasted.fold(text);
            tui_edit::insert(&mut self.input, &mut self.cursor_position, &marker);
        } else {
            tui_edit::insert(&mut self.input, &mut self.cursor_position, text);
        }
    }

    /// 删除光标前一个字符（有选区先删选区；占位符按整段删除）
    fn delete_char(&mut self) {
        if let Some(range) = self.take_input_selection() {
            self.record_undo();
            self.input.replace_range(range.clone(), "");
            self.cursor_position = range.start;
            return;
        }
        if self.cursor_position > 0 {
            self.record_undo();
            if let Some((start, _)) = tui_edit::marker_ending_at(&self.input, self.cursor_position)
            {
                self.input.drain(start..self.cursor_position);
                self.cursor_position = start;
                return;
            }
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

    /// 光标左移（占位符整体跨过）
    fn move_cursor_left(&mut self) {
        self.cursor_position = tui_edit::step_left(&self.input, self.cursor_position);
    }

    /// 光标右移（占位符整体跨过）
    fn move_cursor_right(&mut self) {
        self.cursor_position = tui_edit::step_right(&self.input, self.cursor_position);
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

    /// 切换 Diff 面板「全量/截断」视图（Ctrl+O）
    ///
    /// 长 diff 被 `DIFF_CLIP`（24 行）折叠时，打开此开关让对话流与 Diff 面板
    /// 都渲染全量 diff；再按一次回到截断态。与单卡展开态正交：它只解
    /// 「diff 被折叠」这一件事，不影响非写文件类卡片。
    fn toggle_diff_full(&mut self) {
        self.diff_full = !self.diff_full;
        self.status_flash = Some(if self.diff_full {
            "Diff 已切换为全量视图（再按一次回到截断）".to_string()
        } else {
            "Diff 已回到截断视图".to_string()
        });
    }

    /// 清屏
    fn clear_screen(&mut self) {
        self.messages.clear();
        self.archived_messages.clear();
        self.current_output.clear();
        self.tool_calls.clear();
        self.focused_card = None;
        self.expanded_cards.clear();
        self.stream_tool_preview.clear();
        self.diff_content.clear();
        self.total_prompt_tokens = 0;
        self.total_completion_tokens = 0;
        self.turn_started_at = None;
        self.turn_prompt_tokens = 0;
        self.turn_completion_tokens = 0;
        self.turn_summary = None;
        self.clear_search();
        self.selection = None;
        self.follow_to_bottom();
    }

    /// 处理应用事件
    fn handle_app_event(&mut self, event: AppEvent) {
        // 应用事件会改写对话内容：先按「用户看到的最后一帧」判断是否停在
        // 底部，停着就恢复跟随；用户上滚过则保持原位，不被新输出拖走。
        self.adopt_bottom_if_at_bottom();
        match event {
            AppEvent::StreamToken(token) => {
                // 首个**非空**正文 token 到达表示思考阶段结束，清空 thinking
                // 区块。空串增量不是正文开始（GLM 等会伴随工具调用发
                // `content: ""`），不清——否则思考内容一闪即逝。
                if !token.is_empty() && !self.current_thinking.is_empty() {
                    self.current_thinking.clear();
                }
                self.current_output.push_str(&token);
            }
            AppEvent::StreamThinking(thinking) => {
                self.current_thinking.push_str(&thinking);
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
                        file_path: None,
                        diff: Vec::new(),
                        diff_stats: None,
                        output_tail: std::collections::VecDeque::new(),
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
                // 流式块错误：本轮流式尝试已失败，后台任务会回退非流式重试。
                // 这里只清掉半截流式缓冲（thinking/正文），让回退路径的
                // StreamDone 从干净状态组装；**不能**动 is_generating/status——
                // 回退仍在跑，重置会让用户在回退期间再发消息、并发两个推理任务。
                // 最终态由 StreamDone / InferenceComplete / InferenceError 收口。
                tracing::warn!("流式尝试失败，等待非流式回退: {}", err);
                self.current_thinking.clear();
                self.current_output.clear();
                self.stream_tool_preview.clear();
            }
            AppEvent::ToolCallStart {
                call_id,
                name,
                args,
            } => {
                self.status = AppStatus::ToolCalling;
                // 挂靠键：此刻最后一条**展示消息**就是刚入列的 assistant
                //（StreamDone/InferenceComplete 先 push、ToolCallStart 后到）。
                // 口径只数 user/assistant（见 `display_messages`）：权威历史里的
                // tool 行、压缩摘要 system 都不占下标，压缩归档也不移动它。
                // 兜底：尾部不是 assistant（非流式回退补 push 前的间隙）时指向
                // 下一条的位置，与旧口径一致，保证卡片分组键稳定。
                let msg_index = match self.messages.last() {
                    Some(m) if m.role == "assistant" => {
                        self.display_message_count().saturating_sub(1)
                    }
                    _ => self.display_message_count(),
                };
                let file_path = extract_file_path(&name, &args);
                self.tool_calls.push(ToolCallStatus {
                    call_id,
                    msg_index,
                    name,
                    args_summary: if args.chars().count() > 100 {
                        format!("{}...", args.chars().take(97).collect::<String>())
                    } else {
                        args.clone()
                    },
                    completed: false,
                    success: false,
                    result_summary: String::new(),
                    result_full: String::new(),
                    duration_ms: 0,
                    file_path,
                    diff: Vec::new(),
                    diff_stats: None,
                    output_tail: std::collections::VecDeque::new(),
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
                    // §9.20：写文件类工具的结果挂变更 diff 段（先解析再 move）
                    if matches!(tc.name.as_str(), "write_file" | "edit_file") {
                        tc.diff = extract_change_diff(&tc.name, &content);
                        // §9.22：卡片头的增删计数
                        tc.diff_stats = extract_change_stats(&tc.name, &content, &tc.diff);
                    }
                    tc.result_summary = if content.chars().count() > 200 {
                        format!("{}...", content.chars().take(197).collect::<String>())
                    } else {
                        content.clone()
                    };
                    tc.result_full = content;
                    tc.duration_ms = duration_ms;
                }
            }
            AppEvent::ToolOutputDelta { stream_type, line } => {
                // 命令类工具串行执行，输出归属「当前未完成」那张卡；
                // 路由到最后一张未完成卡片，尾部有界（只留末尾若干行）。
                if let Some(tc) = self.tool_calls.iter_mut().rev().find(|tc| !tc.completed) {
                    tc.output_tail.push_back((stream_type, line));
                    while tc.output_tail.len() > OUTPUT_TAIL_MAX {
                        tc.output_tail.pop_front();
                    }
                }
            }
            AppEvent::InferenceComplete {
                content,
                tool_calls,
            } => {
                self.finish_turn("已完成", true);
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
            AppEvent::Usage {
                prompt_tokens,
                completion_tokens,
            } => {
                self.turn_prompt_tokens += u64::from(prompt_tokens);
                self.turn_completion_tokens += u64::from(completion_tokens);
            }
            AppEvent::ApprovalRequired {
                tool,
                args,
                reason,
                path_target,
                can_persist_allow,
                can_grant,
                command_target,
                respond,
            } => {
                self.pending_approval = Some(PendingApproval {
                    tool,
                    args,
                    reason,
                    path_target,
                    can_persist_allow,
                    can_grant,
                    command_target,
                    respond: Some(respond),
                });
                self.status = AppStatus::AwaitingApproval;
            }
            AppEvent::MessagesSynced(mut msgs) => {
                // 系统提示不进入对话区：从权威历史里取出单独保存，下一轮请求
                // 时再置于最前（避免渲染成气泡、避免重复注入）。
                if let Some(pos) = msgs.iter().position(|m| m.role == "system") {
                    self.system_prompt = Some(msgs.remove(pos).content.as_text().to_string());
                }
                // 用后台循环的权威历史替换展示级拼装（工具参数全文、会话唯一
                // call_id、配对的 tool_result）。工具消息在渲染端跳过——结果
                // 展示仍由工具卡片承担。
                //
                // 卡片 `msg_index` 是**展示下标**（`display_messages()` 的
                // enumerate 口径，只数 user/assistant）：权威历史多出的 tool 行
                // 与压缩摘要 system 都不计数，压缩前已归档的前缀又原样排在
                // `messages` 之前，所以保留段的下标天然不变，无需按 call_id
                // 重新对齐。
                self.messages = msgs;
            }
            AppEvent::MessagesArchived(dropped) => {
                // 压缩裁掉的旧消息只进展示归档：它们已经不在下一轮请求里，
                // 但用户上滚时仍应看得见。追加在 messages 之前，保留段的
                // 展示下标与滚动位置都不动。
                self.archived_messages.extend(dropped);
            }
            AppEvent::CommandNotice(text) => {
                self.push_notice(&text);
            }
            AppEvent::SessionLoaded {
                session_id,
                title,
                messages,
            } => {
                self.messages = messages;
                // 换会话 = 换整套展示历史：上一个会话的压缩归档不能带进来
                self.archived_messages.clear();
                // 历史 assistant 消息里的 tool_calls 没有运行时卡片，渲染层
                // 会把它们全部显示成「工具调用准备中…」。按 call_id 回填持久化
                // 结果，恢复后直接显示为已完成/已中断的真实卡片。
                self.rebuild_tool_cards_from_messages();
                self.stream_tool_preview.clear();
                self.diff_content.clear();
                self.current_output.clear();
                self.current_thinking.clear();
                self.clear_search();
                self.selection = None;
                self.session_id = Some(session_id.clone());
                self.session_title = title.clone();
                self.follow_to_bottom();
                let title = title.unwrap_or_else(|| "(无标题)".to_string());
                self.push_notice(&format!(
                    "已恢复会话 {session_id}（{title}，{} 条消息）。",
                    self.messages.len()
                ));
            }
            AppEvent::SessionPickerReady { sessions } => {
                if sessions.is_empty() {
                    self.push_notice("暂无可恢复的历史会话。用 /save 保存当前会话后可再 /resume。");
                } else {
                    self.session_picker = Some(SessionPicker {
                        sessions,
                        cursor: 0,
                        num: 0,
                    });
                }
            }
            AppEvent::SessionTreeReady { sessions } => {
                if sessions.is_empty() {
                    self.push_notice("暂无已保存会话。用 /save 保存当前会话后可再 /tree。");
                } else {
                    self.session_tree = Some(session_tree::SessionTreeBrowser::new(
                        sessions,
                        self.session_id.clone(),
                    ));
                    self.input_mode = InputMode::Normal;
                }
            }
            AppEvent::ConversationRestored { messages } => {
                self.messages = messages;
                self.archived_messages.clear();
                self.rebuild_tool_cards_from_messages();
                self.stream_tool_preview.clear();
                self.current_output.clear();
                self.current_thinking.clear();
                self.follow_to_bottom();
            }
            AppEvent::InferenceError(err) => {
                self.finish_turn("已出错", false);
                self.current_thinking.clear();
                self.status = AppStatus::Error;
                self.is_generating = false;
                self.messages
                    .push(ChatMessage::assistant(format!("[错误] {}", err)));
                self.current_output.clear();
            }
        }
    }

    /// 会话恢复时按持久化消息重建工具卡片。
    ///
    /// 卡片表只存在于运行时：`/resume` 只载入消息，历史 assistant 消息里的
    /// `tool_calls` 找不到对应卡片，渲染层于是统一显示「工具调用准备中…」。
    /// 这里按 `tool_call_id` 配对紧随其后的 tool 消息，回填结果与成败；
    /// 没有结果的调用（会话在调用途中结束）也标记为已结束并注明原因，
    /// 不再伪装成「准备中」。
    fn rebuild_tool_cards_from_messages(&mut self) {
        self.tool_calls.clear();

        // call_id -> (结果全文, 是否成功)
        let mut results: std::collections::HashMap<String, (String, bool)> =
            std::collections::HashMap::new();
        for m in &self.messages {
            if m.role != "tool" {
                continue;
            }
            let Some(id) = m.tool_call_id.as_deref() else {
                continue;
            };
            let text = m.content.as_text();
            let trimmed = text.trim_start();
            let failed = trimmed.starts_with("[错误]")
                || trimmed
                    .strip_prefix("命令退出码: ")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|code| code.parse::<i32>().ok())
                    .is_some_and(|code| code != 0);
            results.insert(id.to_string(), (text, !failed));
        }

        // 卡片挂靠下标与渲染层同源：只数 user/assistant（tool 行不占位）。
        let mut display_idx = 0usize;
        for m in &self.messages {
            if m.role != "user" && m.role != "assistant" {
                continue;
            }
            let idx = display_idx;
            display_idx += 1;
            if m.role != "assistant" {
                continue;
            }
            let Some(calls) = m.tool_calls.as_ref() else {
                continue;
            };
            for call in calls {
                let name = call.function.name.clone();
                let args = call.function.arguments.clone();
                let (success, result_full) = match results.get(&call.id) {
                    Some((text, ok)) => (*ok, text.clone()),
                    None => (
                        false,
                        "[会话恢复] 该工具调用没有记录结果（会话在调用途中结束）".to_string(),
                    ),
                };
                // 恢复出来的历史卡片同样要能显示变更 diff（§9.20/§9.22）：
                // 结果文本本来就在历史里，重新解析即可，不必落盘额外结构。
                let diff = extract_change_diff(&name, &result_full);
                let diff_stats = extract_change_stats(&name, &result_full, &diff);
                self.tool_calls.push(ToolCallStatus {
                    call_id: call.id.clone(),
                    msg_index: idx,
                    name: name.clone(),
                    args_summary: if args.chars().count() > 100 {
                        format!("{}...", args.chars().take(97).collect::<String>())
                    } else {
                        args.clone()
                    },
                    completed: true,
                    success,
                    result_summary: String::new(),
                    result_full,
                    duration_ms: 0,
                    file_path: extract_file_path(&name, &args),
                    diff,
                    diff_stats,
                    output_tail: std::collections::VecDeque::new(),
                });
            }
        }
    }

    /// 尝试从工具结果中解析 Diff 内容
    fn try_parse_diff(&mut self, content: &str) {
        self.diff_content.clear();

        for line in content.lines() {
            // 全局面板吃的是标准 unified diff 文本（`+++`/`---`/`@@`/`+`/`-`），
            // 行号由面板自己按顺序推算，这里不带（卡片内联 diff 才带真实行号）。
            let diff_line =
                if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
                    DiffLine {
                        content: line.to_string(),
                        line_type: DiffLineType::Header,
                        line_no: None,
                    }
                } else if line.starts_with('+') {
                    DiffLine {
                        content: line.to_string(),
                        line_type: DiffLineType::Added,
                        line_no: None,
                    }
                } else if line.starts_with('-') {
                    DiffLine {
                        content: line.to_string(),
                        line_type: DiffLineType::Removed,
                        line_no: None,
                    }
                } else {
                    DiffLine {
                        content: line.to_string(),
                        line_type: DiffLineType::Context,
                        line_no: None,
                    }
                };
            self.diff_content.push(diff_line);
        }
    }
}

// =============================================================================
// Agent 循环（后台任务）
// =============================================================================

/// 自动压缩从 `full` 里裁掉的旧前缀（展示归档用）。
///
/// 压缩保留的是 `full` 的**尾部**（`recent.iter().cloned()` 原样搬过去），
/// 所以从后往前逐条比对 `compacted` 就能算出保留了多长的后缀；剩下的前缀
/// 就是这次被折进摘要、即将从 `messages` 里消失的旧消息。只保留
/// user/assistant：system（系统提示/压缩摘要）与 tool 结果都不进对话区，
/// 归档它们只会白占内存（工具输出可能有几 MB）。
fn compacted_away_prefix(full: &[ChatMessage], compacted: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut keep = 0usize;
    while keep < full.len()
        && keep < compacted.len()
        && same_message(
            &full[full.len() - 1 - keep],
            &compacted[compacted.len() - 1 - keep],
        )
    {
        keep += 1;
    }
    full[..full.len().saturating_sub(keep)]
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .cloned()
        .collect()
}

/// 两条历史消息是否同一份内容（压缩保留段是 clone，逐字相等）
fn same_message(a: &ChatMessage, b: &ChatMessage) -> bool {
    if a.role != b.role || a.tool_call_id != b.tool_call_id {
        return false;
    }
    if a.content.as_text() != b.content.as_text() {
        return false;
    }
    match (&a.tool_calls, &b.tool_calls) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.len() == y.len()
                && x.iter().zip(y.iter()).all(|(p, q)| {
                    p.id == q.id
                        && p.function.name == q.function.name
                        && p.function.arguments == q.function.arguments
                })
        }
        _ => false,
    }
}

/// 把 App 侧历史整理成可发 API 的形态（发送前的安全网）。
///
/// 正常路径下后台循环收尾会发 [`AppEvent::MessagesSynced`] 用权威历史整体
/// 替换；但推理任务 panic / 被 abort 时没有同步事件，历史里会留下
/// 「assistant(tool_calls) 后面没有配对 tool_result」的非法序列——下一轮
/// 请求会被 OpenAI 兼容端点 400 拒绝。这里把没有紧跟配对 tool_result 的
/// tool_calls 从 assistant 消息上剥掉（保留正文，正文照常入上下文）。
fn sanitize_history_for_api(mut messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    for i in 0..messages.len() {
        let call_ids: Vec<String> = match messages.get(i) {
            Some(m) if m.role == "assistant" => match &m.tool_calls {
                Some(tcs) if !tcs.is_empty() => tcs.iter().map(|tc| tc.id.clone()).collect(),
                _ => continue,
            },
            _ => continue,
        };
        // 合法配对：assistant 之后**紧邻**的连续 tool 消息覆盖全部 call_id
        let mut j = i + 1;
        let mut paired: std::collections::HashSet<String> = std::collections::HashSet::new();
        while j < messages.len() && messages[j].role == "tool" {
            paired.insert(messages[j].tool_call_id.clone().unwrap_or_default());
            j += 1;
        }
        if !call_ids.iter().all(|id| paired.contains(id)) {
            if let Some(m) = messages.get_mut(i) {
                tracing::warn!(
                    "历史中 assistant 消息的 {} 个 tool_calls 缺少配对结果，发送前剥离",
                    call_ids.len()
                );
                m.tool_calls = None;
            }
        }
    }
    messages
}

// =============================================================================
// 审批门：GUI（core AgentLoop）同款的自动裁决
// =============================================================================

/// 审批门用的 GUI 同款设置快照（spawn 后台循环前从 `App.config.agent` 拷出）
///
/// `permission_mode` 不进快照：`/permissions mode` 热切换要即时生效，门在
/// 判定时从 executor 句柄现读（与 core `step_decide` 从实时上下文读同一口径）。
/// 快照只装 TUI 会话内不变的三项。
#[derive(Clone, Debug, Default)]
struct PermissionGateSettings {
    auto_approve_low_risk: bool,
    trusted_tools: std::collections::HashSet<String>,
    tool_permissions: std::collections::HashMap<String, sinocode_tools::types::PermissionPolicy>,
}

impl PermissionGateSettings {
    fn from_agent_config(agent: &sinocode_core::agent::AgentLoopConfig) -> Self {
        Self {
            auto_approve_low_risk: agent.auto_approve_low_risk,
            trusted_tools: agent.trusted_tools.clone(),
            tool_permissions: agent.tool_permissions.clone(),
        }
    }
}

/// 安全门未拦、但执行器要求确认（Ask）时的自动裁决
enum GateAutoBypass {
    /// 不弹条直接放行（策略 Auto / 已信任 / 风险低于模式阈值）
    Pass,
    /// 不弹条直接拒绝，附给模型的说明
    Reject(&'static str),
    /// 弹审批条（确认类策略且风险达到模式阈值）
    Ask,
}

/// GUI（core AgentLoop）同款的 per-tool 策略与风险阈值判定
///
/// 语义对齐 core `step_decide` 的两道口径，实现尽量复用：
/// - per-tool 策略读 `config.agent.tool_permissions`（GUI 设置页写的就是这份
///   映射）。缺省回退按注册表 `requires_approval` 折算，而不是照抄注册表默认
///   策略 Auto——全库工具默认策略都是 Auto，照抄会让空 config 的 TUI 连高风险
///   工具都不过问，比今天更不安全（GUI 侧靠设置页生成的映射兜住，TUI 的
///   config 常是空的）。
/// - 风险阈值直接调用 core 的 `AgentLoop::approval_threshold`，单一实现，
///   TUI 不抄第二份阈值表。
///
/// `check_permission` 的安全拒绝（危险命令/受保护文件/deny 规则）在调用方
/// 先行弹条，不经过本函数。
fn gate_auto_bypass(
    executor: &ToolExecutor,
    tool_name: &str,
    settings: &PermissionGateSettings,
) -> GateAutoBypass {
    use sinocode_tools::types::PermissionPolicy;

    let Some(tool) = executor.registry().get(tool_name) else {
        return GateAutoBypass::Ask;
    };
    // 信任工具与 core 同口径：跳过审批
    if settings.trusted_tools.contains(tool_name) {
        return GateAutoBypass::Pass;
    }
    let policy = settings
        .tool_permissions
        .get(tool_name)
        .copied()
        .unwrap_or({
            // 未配置的策略：需要审批的工具按 Confirm 处理（保持 TUI 现状的安全下限）
            if tool.requires_approval {
                PermissionPolicy::Confirm
            } else {
                PermissionPolicy::Auto
            }
        });
    match policy {
        PermissionPolicy::Deny => {
            GateAutoBypass::Reject("该工具在权限设置中被配置为 deny（自动拒绝）。")
        }
        PermissionPolicy::Auto => GateAutoBypass::Pass,
        PermissionPolicy::Confirm => {
            if !tool.requires_approval {
                return GateAutoBypass::Pass;
            }
            let mode = executor
                .permission_mode_handle()
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if mode == "full" {
                // full 模式不会走到这里（permission_decision 已 Allow），防御性兜底
                return GateAutoBypass::Pass;
            }
            let threshold = sinocode_core::agent::AgentLoop::approval_threshold(
                &mode,
                settings.auto_approve_low_risk,
            );
            if tool.risk_level < threshold {
                GateAutoBypass::Pass
            } else {
                GateAutoBypass::Ask
            }
        }
    }
}

/// 发给 API 的模型名：剥掉「绑定提供商自己的」`<name>/` 限定前缀
///
/// 设置页/聊天框为区分不同提供商的同名模型，持久化口径统一写成
/// `provider/model`（Magpie 即 `magpie/workbuddy/deepseek-v4.1-flash`）。
/// GUI 与 REPL 的主循环都过 `ModelRouter`，由它的 `api_model_name` 剥掉
/// 前缀；TUI 只绑定单个 provider、不过路由器，不剥就把限定名原样送上门 ——
/// Magpie 这类按目录名精确匹配的网关直接 404「knows no model」，
/// 而同一份配置在 GUI 里是正常的。
///
/// 只在剥完的名字确实被该提供商声明时才剥（`is_model_available`：空目录
/// 视为来者不拒）：模型身份本身带前缀的条目（如 `0.5折模型` 下的
/// `magpie/dots3/dots3-note-prev`）必须原样送达，否则会把请求劫持走。
fn api_model_name(provider: &Arc<dyn ModelProvider>, provider_name: &str, model: &str) -> String {
    if provider_name.is_empty() {
        return model.to_string();
    }
    match model.strip_prefix(&format!("{provider_name}/")) {
        Some(bare) if !bare.is_empty() && provider.is_model_available(bare) => bare.to_string(),
        _ => model.to_string(),
    }
}

/// 连续「只说不做」的续写提醒上限（与 headless 同值）；超过后如实结束，
/// 不把半截推演当产出。
const PENDING_ACTION_LIMIT: u32 = 3;

/// 后台 Agent 循环
///
/// 处理完整的推理 → 工具调用 → 推理循环，
/// 通过 channel 将事件发送回 TUI 主循环。
///
/// `task_sink`：可选的任务事件推进器（`TaskEventHost` 实现了 `TaskEventSink`）。
/// 非 `None` 时，循环入口发 `Created`，正常收尾 / 失败收尾各发 `Outcome`，
/// 使 TUI 任务图面板有事件流入（与 CLI 侧 `AgentLoop` 的接线对齐）。
#[allow(clippy::too_many_arguments)]
async fn run_agent_loop(
    provider: Arc<dyn ModelProvider>,
    executor: Arc<ToolExecutor>,
    tools: Vec<ToolDefinition>,
    mut messages: Vec<ChatMessage>,
    model_name: String,
    cache_key: String,
    max_output_tokens: u32,
    max_iterations: usize,
    reasoning_effort: Option<ReasoningEffort>,
    tx: mpsc::UnboundedSender<AppEvent>,
    task_sink: Option<std::sync::Arc<dyn sinocode_core::task::TaskEventSink>>,
    task_id: Option<String>,
    steer_queue: Arc<Mutex<VecDeque<String>>>,
    gate: PermissionGateSettings,
    sandbox_guard: Option<Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>>>,
    // 是否启用 LLM 语义压缩（确定性压缩仍作为兜底永远保留）。
    // 测试里的 ScriptedProvider 只编排主回合响应，不经由第二次 provider 调用，
    // 故该开关由 `run_tui` 按配置传入、`#[cfg(test)]` 调用点显式关闭。
    llm_compaction_enabled: bool,
) {
    // S6 同款（盲区 ④）：工具定义整轮不变，包成 Arc 后每轮迭代只做 O(1)
    // 引用克隆；此前 `with_tools(tools.clone())` 每轮深拷贝整表（MCP 场景
    // 可达数十 KB 描述与 schema）。
    let tools = std::sync::Arc::new(tools);
    // A1 任务图接线（TUI 侧）：任务创建事件边界。
    // 任务 ID 由 App 侧在 spawn 前分配（App 持有 `task_host`），循环只按此 ID 发事件；
    // 这样中止收尾时 App 也能用同一个 ID 补发 `Outcome(aborted)`。
    // 未装配（`None`）时静默跳过，零开销。
    let current_task_id = task_id;
    if let (Some(sink), Some(tid)) = (&task_sink, current_task_id.as_ref()) {
        if let Some(record) = sinocode_core::task::types::new_agent_run_record(tid) {
            let _ = sink.emit_event(
                tid,
                &sinocode_core::task::TaskEvent::Created {
                    record: Box::new(record),
                },
            );
        }
    }

    let mut iteration = 0;
    // 「只说不做」续写提醒计数：与 headless 同口径，达到上限后如实结束，
    // 不把半截推演当产出。
    let mut pending_nudges: u32 = 0;
    // 上下文压缩器：长会话每轮前检查，超阈值做确定性压缩（不调 LLM），
    // 避免撞上下文上限后直接报错中断。
    let mut context_manager = sinocode_core::context::ContextManager::new(
        sinocode_core::context::TokenBudget::for_model(provider.context_window().max(1)),
        sinocode_core::context::compaction_threshold_tokens(provider.context_window().max(1)),
    );

    // TUI 子代理管理器：循环内拦截 run_subagents_parallel 时派并行子代理。
    // 用 TUI 已有的 provider + executor 直接构造（无 router，鉴权与主会话一致），
    // 此前 TUI 从未接入管理器，run_subagents_parallel 会命中执行器的「未初始化」存根。
    let subagent_manager = subagent::new_manager(provider.clone(), executor.clone());

    loop {
        iteration += 1;
        if iteration > max_iterations {
            let _ = tx.send(AppEvent::MessagesSynced(messages.clone()));
            let _ = tx.send(AppEvent::InferenceError(format!(
                "达到最大工具调用迭代次数 ({})",
                max_iterations
            )));
            // A1 任务图接线：失败收尾事件边界。主任务 outcome → Terminal(failed)
            if let (Some(sink), Some(task_id)) = (&task_sink, current_task_id.clone()) {
                let _ = sink.emit_event(
                    &task_id,
                    &sinocode_core::task::TaskEvent::Outcome {
                        outcome: sinocode_core::task::TaskOutcome::failed(format!(
                            "达到最大工具调用迭代次数 ({max_iterations})"
                        )),
                    },
                );
            }
            return;
        }

        // 非流式回退标记（**每轮独立**）：回退路径的正文没经过
        // StreamToken/current_output，结束时要靠 InferenceComplete 载荷把正文
        // 带回 App.messages（流式路径 StreamDone 已组装，空载防重复）。
        // 此前标记跨迭代不重置：首轮回退成功、后续轮流式正常时，收尾仍把
        // 流式正文塞进 InferenceComplete，与 StreamDone 组装的气泡重复入列。
        let mut non_stream_fallback = false;

        // 构建推理请求
        // 工具边界注入 steer（Pi steering）：把排队的用户消息插进当前回合，
        // 让模型在下一次推理前就看到并调整，而非等整轮结束。iteration 1 之前
        // 队列为空（用户首条消息在 messages 里），故只在 2+ 注入 = 真工具边界。
        if iteration > 1 {
            let injected: Vec<String> = {
                let mut q = steer_queue.lock().unwrap_or_else(|e| e.into_inner());
                q.drain(..).collect()
            };
            if !injected.is_empty() {
                for steer_msg in injected {
                    messages.push(ChatMessage::user(steer_msg));
                }
                // 立即同步权威历史，让注入的用户消息出现在对话区（否则要等本轮收尾）
                let _ = tx.send(AppEvent::MessagesSynced(messages.clone()));
            }
        }

        // 长会话自动压缩：优先走 core 的 LLM 语义压缩（与 REPL/GUI 同源，
        // 摘要保留任务续点），失败/无摘要时回退确定性压缩（永不因压缩
        // 失败而中断回合）；再补一次确定性天花板，防止压完仍超阈值。
        if iteration > 1 && context_manager.needs_compaction_for_messages(&messages) {
            // 归档计算必须发生在任何压缩与 ceiling 之前：compacted_away_prefix
            // 靠尾部逐字比对，ceiling 截断内容会让比对提前断开、误归档仍保留的消息。
            // 这里先留一份原始历史，等压缩尘埃落定再按最终 messages 算归档。
            let before = messages.clone();
            let mut llm_compacted = false;
            if llm_compaction_enabled
                && matches!(
                    sinocode_core::context::ContextManager::compact_conversation_direct(
                        &mut messages,
                        provider.as_ref(),
                        "",
                    )
                    .await,
                    Ok(Some(_))
                )
            {
                llm_compacted = true;
                // 无摘要（无需压缩/摘要没生效）/ provider 报错：静默回退
                // 确定性路径。压缩是优化不是正确性前提，绝不打断回合。
            }
            if !llm_compacted {
                let compacted = context_manager.compact(&messages);
                if compacted.len() < messages.len() {
                    messages = compacted;
                }
            }
            if messages.len() < before.len() {
                // 压缩只该影响发给模型的上下文；对话区保留完整聊天记录。
                let archived = compacted_away_prefix(&before, &messages);
                if !archived.is_empty() {
                    let _ = tx.send(AppEvent::MessagesArchived(archived));
                }
                let _ = tx.send(AppEvent::MessagesSynced(messages.clone()));
            }
            // 盲区 ② 补齐：TUI 的规则压缩不走 finalize_llm_compaction，从不触发
            // enforce_context_ceiling（唯一生产调用点在 core LLM 压缩收尾）。
            // 这里补一次确定性天花板（B3 增量 token 表：1 次建表 + O(改变量)），
            // 防止「压完仍超阈值 → 下一轮立刻再压」。ceiling 各级都保护 system
            // 消息（messages[0] 即系统提示），整段传入安全。极小概率下 ceiling
            // 额外裁掉的尾部消息不再单独归档（罕见路径，撞上限报错更糟）。
            let ceiling = sinocode_core::context::post_compaction_ceiling_tokens(
                provider.context_window().max(1),
            );
            let ceiling_report = sinocode_core::context::ContextManager::enforce_context_ceiling(
                &mut messages,
                ceiling,
            );
            if ceiling_report.dropped_messages > 0 || ceiling_report.truncated_messages > 0 {
                let _ = tx.send(AppEvent::MessagesSynced(messages.clone()));
            }
        }

        let mut request = ChatRequest::new(&model_name, messages.clone());
        request = request.with_prompt_cache_key(cache_key.clone());
        if !tools.is_empty() && provider.supports_tools() {
            request = request.with_tools(std::sync::Arc::clone(&tools));
        }
        request = request.with_max_tokens(max_output_tokens);
        if reasoning_effort.is_some() {
            request.reasoning_effort = reasoning_effort;
        }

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
                    reasoning_effort,
                    &tx,
                )
                .await
                {
                    Ok(result) => result,
                    Err(e) => {
                        // A1 任务图接线：推理失败也是终态，必须收口，
                        // 否则面板会永久残留一个「运行中」的僵尸任务。
                        let _ = tx.send(AppEvent::MessagesSynced(messages.clone()));
                        if let (Some(sink), Some(tid)) = (&task_sink, current_task_id.as_ref()) {
                            let _ = sink.emit_event(
                                tid,
                                &sinocode_core::task::TaskEvent::Outcome {
                                    outcome: sinocode_core::task::TaskOutcome::failed(
                                        e.to_string(),
                                    ),
                                },
                            );
                        }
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

        // 如果没有工具调用，先做完成判定：空响应或正文停在「我这就去做」
        // 上时注入续写提示（与 headless/主循环同口径），避免任务半途而废。
        if tool_calls.is_empty() {
            let needs_nudge = content.trim().is_empty()
                || sinocode_core::agent::AgentLoop::content_ends_with_pending_action(&content);
            if needs_nudge && pending_nudges < PENDING_ACTION_LIMIT {
                pending_nudges += 1;
                messages.push(ChatMessage::user(
                    "你的回复为空或只是在描述下一步。请使用工具继续执行任务，完成后再输出总结。",
                ));
                let _ = tx.send(AppEvent::MessagesSynced(messages.clone()));
                continue;
            }
            let content = if non_stream_fallback {
                content
            } else {
                String::new()
            };
            // 权威历史回传：完整参数 + 会话唯一 call_id + 配对 tool_result，
            // 下一轮 send_message 不再基于展示级拼装拼出非法历史
            let _ = tx.send(AppEvent::MessagesSynced(messages.clone()));
            let _ = tx.send(AppEvent::InferenceComplete {
                content,
                tool_calls: Vec::new(),
            });
            // A1 任务图接线：正常收尾事件边界。主任务 outcome → Terminal(completed)
            if let (Some(sink), Some(task_id)) = (&task_sink, current_task_id.clone()) {
                let _ = sink.emit_event(
                    &task_id,
                    &sinocode_core::task::TaskEvent::Outcome {
                        outcome: sinocode_core::task::TaskOutcome::completed(),
                    },
                );
            }
            return;
        }

        // 执行工具调用
        for tc in &tool_calls {
            // 工具名规范化（与 core `step_decide` 同一份映射表）：**必须**在过审批门
            // 与沙箱门之前。两道门都按注册表规范名查工具/建沙箱操作请求，原始别名
            // （大小写、旧名、分隔符变体）会让 `build_operation_request` 返回 None
            // → 沙箱整段放行（绕过），而执行器要到 `execute` 内部才解析名字。
            let raw_name = tc.function.name.clone();
            let resolved_name = sinocode_tools::executor::sanitize_tool_name(&raw_name);
            let tool_name: &str = &resolved_name;
            if tool_name != raw_name {
                tracing::warn!("TUI 工具名规范化: {} → {}", raw_name, tool_name);
            }
            let call_id = &tc.id;

            // 通知工具调用开始
            let _ = tx.send(AppEvent::ToolCallStart {
                call_id: call_id.clone(),
                name: tool_name.to_string(),
                args: tc.function.arguments.clone(),
            });

            // 解析工具参数：失败显式回错给模型并配对 ToolCallResult（Started 已发），
            // 不允许静默回退空对象——空参数会让 read_file 等工具报
            // 「缺少必需的路径参数」症状错误，模型无从得知真正原因是参数
            // JSON 非法（v1.0.506 会话实测）。与主循环同口径：先尝试修复。
            let args: serde_json::Value = match serde_json::from_str(&tc.function.arguments) {
                Ok(v) => v,
                Err(e) => {
                    match sinocode_core::agent::try_fix_truncated_json(&tc.function.arguments)
                        .and_then(|fixed| serde_json::from_str::<serde_json::Value>(&fixed).ok())
                    {
                        Some(v) => v,
                        None => {
                            let parse_err = format!(
                                "工具参数 JSON 解析失败且无法修复: {}。请检查参数格式后重新调用。",
                                e
                            );
                            let _ = tx.send(AppEvent::ToolCallResult {
                                call_id: call_id.clone(),
                                success: false,
                                content: parse_err.clone(),
                                duration_ms: 0,
                            });
                            messages.push(ChatMessage::tool_result(call_id, &parse_err));
                            continue;
                        }
                    }
                }
            };

            // ── 审批门 ──
            // 执行器要么按权限规则要求确认（Ask），要么已准备以安全理由拒绝（Deny）。
            // 两种都先问一次用户，而不是像此前那样把错误文本塞回对话让模型反复重试。
            // 门槛用的就是执行器自己那一份规则（`check_permission` +
            // `permission_decision`），TUI 不另立一套判定。
            // 「本次允许」的临时授权：守卫在**本轮迭代结束**时 drop，
            // 不会把工具名长期留在执行器的放行集合里。
            let mut approval_grant: Option<sinocode_tools::executor::ApprovalGrant> = None;
            let mut gate_reason = executor.check_permission(tool_name, &args);
            // 安全门没拦、但权限规则要求确认（Ask）时，再过一遍 GUI（core
            // AgentLoop）同款的 per-tool 策略与风险阈值：GUI 设置页写进
            // config.toml 的权限模式/auto/deny 在 TUI 同样生效，两端口径一致
            // （阈值实现直接复用 core 的 `AgentLoop::approval_threshold`）。
            if gate_reason.is_none() && executor.needs_user_approval(tool_name, &args) {
                match gate_auto_bypass(&executor, tool_name, &gate) {
                    GateAutoBypass::Pass => {
                        // 不弹条直接放行：临时授权与「本次允许」同语义（守卫随后 drop）
                        approval_grant = Some(
                            executor.approve_once(tool_name, session_command(tool_name, &args)),
                        );
                    }
                    GateAutoBypass::Reject(reason) => {
                        let feedback = format!(
                            "用户拒绝执行工具 '{tool_name}'。{reason}请改用其他方式完成任务，不要重复同一调用。"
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
                    GateAutoBypass::Ask => {
                        gate_reason =
                            Some(format!("工具 '{}' 按权限规则需要你确认后执行", tool_name));
                    }
                }
            }
            // 「始终允许」是不是真的能一劳永逸，同样交给执行器判定：拦下这次的若是
            // 安全门（危险命令、受保护文件、沙箱外、deny 规则），allow 规则解不开，
            // 亮出 `[s]` 就是假承诺。命令白名单门（allowed_commands）allow 规则也
            // 解不开，一并算在判定里。
            let can_persist_allow =
                gate_reason.is_some() && executor.allow_rule_can_unblock(tool_name, &args);
            // 「本次/本会话允许」能不能解开，由执行器的授权短路语义回答：
            // 临时放行解不开短路之前的安全门时，`[y]`/`[a]` 同样不该亮。
            let can_grant = gate_reason.is_some() && executor.grant_can_unblock(tool_name, &args);

            if let Some(reason) = gate_reason {
                // 「允许该路径」这一档只在**路径放行真能解开这次拒绝**时才给出：
                // 判定权交给执行器（`path_grant_target`），TUI 不从参数文本里猜路径。
                let path_target = executor.path_grant_target(&args);
                // 命令类工具带上命令原文，审批条据此亮 `[c]`（specifier 级授权）；
                // 与 `[s]` 共用 can_persist_allow 这一门： specifier 规则同在 allow
                // 列表、同一位次——allow 解不开的拒绝，`Tool(command)` 同样解不开。
                let command_target = session_command(tool_name, &args).map(str::to_string);
                let (respond_tx, respond_rx) = tokio::sync::oneshot::channel();
                if tx
                    .send(AppEvent::ApprovalRequired {
                        tool: tool_name.to_string(),
                        args: tc.function.arguments.clone(),
                        reason,
                        path_target: path_target.clone(),
                        can_persist_allow,
                        can_grant,
                        command_target,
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
                    TuiApproval::AlwaysCommand(command) => {
                        // specifier 级细授权（§9.28）：`Tool(command)` 规则落
                        // permissions.json，只放开**这一条命令**——宽授权从「工具名级」
                        // 收窄到「命令级」，同一命令下次不再问，其它命令照常审批
                        // （Claude Code 的 `Bash(git status)` 形态；matches_specifier
                        // 的命令 glob 已在规则引擎里）。可用性门与 `[s]` 同一档
                        // （can_persist_allow）：allow 解不开的拒绝，specifier 同样解不开。
                        let rule = format!("{}({})", tool_name, command);
                        let rules = executor.permission_rules_handle();
                        if let Some(path) = crate::runtime::permissions_file_path() {
                            if let Err(e) =
                                crate::runtime::add_persistent_allow_rule(&path, &rules, &rule)
                            {
                                // 落盘失败不回滚本次会话的放行：同 `[s]` 的降级语义
                                tracing::warn!("保存权限规则失败: {}", e);
                            }
                        }
                        // 本次按会话级放行（specifier 规则下一次 decision 才生效）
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

            // ── 沙箱门（与 GUI/REPL 同一管线）──
            // 执行器门通过后再过一道沙箱（GUI process_tool_calls 的顺序一致）：
            // 网络访问禁用 / 严格模式白名单外命令 / 危险命令与黑名单 / 受保护文件。
            // 守卫未注入（旧配置/测试）时整段跳过，行为与旧版一致。
            // 必须走三端共享的 `check_sandbox_for_tool`（映射 + 路径白名单豁免 +
            // 错误分类都在里面）：绕开它直接调 guard_operation 会让 [p] 放行的
            // 路径被沙箱层再次硬拒——豁免失效正是首版踩过的坑。
            if let Some(ref sandbox_guard) = sandbox_guard {
                match sinocode_core::agent::AgentLoop::check_sandbox_for_tool(
                    &executor,
                    sandbox_guard,
                    tool_name,
                    &args,
                )
                .await
                {
                    sinocode_core::agent::SandboxVerdict::Allow => {}
                    sinocode_core::agent::SandboxVerdict::Ask(reason) => {
                        // 可询问（严格模式白名单外 / 黑名单非破坏性命令）→ 审批条。
                        // 只有 [s] 始终允许（命令级持久规则，落盘
                        // approval_rules.json，GUI 已信任命令列表共用）与
                        // [n]/Esc 拒绝两档真实可用：[y]/[a] 的执行器临时放行
                        // 解不开沙箱门，亮出来就是假承诺。
                        let (respond_tx, respond_rx) = tokio::sync::oneshot::channel();
                        if tx
                            .send(AppEvent::ApprovalRequired {
                                tool: tool_name.to_string(),
                                args: tc.function.arguments.clone(),
                                reason: format!("沙箱权限不足：{reason}"),
                                path_target: None,
                                can_persist_allow: true,
                                can_grant: false,
                                // 沙箱门的持久化走 approval_rules.json（`[s]` 分支），
                                // 不经 permissions.json 的 specifier 规则，不亮 `[c]`
                                command_target: None,
                                respond: respond_tx,
                            })
                            .is_err()
                        {
                            messages.push(ChatMessage::tool_result(
                                call_id,
                                format!("工具 '{}' 未执行：界面已退出，无法获得审批", tool_name),
                            ));
                            continue;
                        }
                        match respond_rx.await.unwrap_or(TuiApproval::Reject) {
                            TuiApproval::Always => {
                                // 命令级持久规则：内存立即生效 + 落盘跨会话。
                                // `session_command` 的命令类工具清单与
                                // build_operation_request 的 CommandExecute 映射一致。
                                if let Some(command) = session_command(tool_name, &args) {
                                    if !command.trim().is_empty() {
                                        let mut guard = sandbox_guard.write().await;
                                        guard.permissions_mut().add_persistent_rule(
                                            command.to_string(),
                                            "CommandExecute".to_string(),
                                            executor.context().working_dir.clone(),
                                        );
                                    }
                                }
                            }
                            _ => {
                                let feedback = format!(
                                    "用户拒绝执行工具 '{}'（沙箱权限不足）。请改用其他方式完成任务，不要重复同一调用。",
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
                    sinocode_core::agent::SandboxVerdict::Hard(reason) => {
                        // 硬性拒绝（网络禁用/受保护文件/路径越界/破坏性命令）→
                        // 直接反馈，绝不弹条（与 GUI SandboxDenial::Hard 同口径）
                        let feedback = format!(
                            "工具 '{}' 被沙箱拒绝：{reason}（可在 GUI 设置-安全与沙箱或 config.toml 的 sandbox 段调整）",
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

            // TUI 子代理派发：拦下 run_subagents_parallel，改走 SubagentManager。
            // 此前 TUI 从未接入管理器，该工具命中执行器的「未初始化」存根、派不出子代理。
            // 此处阻塞等全批收齐（TUI 循环本就是后台 task），结果一次到位回给模型。
            if tool_name == "run_subagents_parallel" {
                drop(approval_grant);
                let started = std::time::Instant::now();
                match subagent::run_parallel(&subagent_manager, &model_name, &args).await {
                    Ok(exec_result) => {
                        let _ = tx.send(AppEvent::ToolCallResult {
                            call_id: call_id.clone(),
                            success: exec_result.success,
                            content: exec_result.content.clone().unwrap_or_default(),
                            duration_ms: started.elapsed().as_millis() as u64,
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
                        continue;
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::ToolCallResult {
                            call_id: call_id.clone(),
                            success: false,
                            content: e.clone(),
                            duration_ms: started.elapsed().as_millis() as u64,
                        });
                        messages.push(ChatMessage::tool_result(
                            call_id,
                            format!("子代理派发失败: {e}"),
                        ));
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
    // 末块携带完整 usage（多数 OpenAI 兼容接口）或累计值（Bedrock 等），
    // 保留最后一个非 None 即可
    let mut usage: Option<(u32, u32)> = None;

    let mut stream = stream;
    while let Some(chunk_result) = stream.next().await {
        match chunk_result {
            Ok(chunk) => {
                if let Some(u) = chunk.usage {
                    usage = Some((u.prompt_tokens, u.completion_tokens));
                }
                for choice in chunk.choices {
                    // 处理思考（推理）增量——实时展示"模型正在思考"，
                    // 否则 DeepSeek 等模型长推理阶段 TUI 无输出、光标不动被误认为卡死
                    if let Some(thinking) = choice.delta.thinking {
                        if !thinking.is_empty() {
                            let _ = tx.send(AppEvent::StreamThinking(thinking));
                        }
                    }

                    // 处理文本增量。空串增量（GLM 等模型伴随工具调用发出的
                    // `content: ""`）必须拦截：零信息量，却会触达 StreamToken
                    // 处理器把思考区清空——「一上来全是工具调用、思考不显示」
                    // 的根因（2026-11-08 用户实测报告）。
                    if let Some(token) = choice.delta.content {
                        content.push_str(&token);
                        if !token.is_empty() {
                            let _ = tx.send(AppEvent::StreamToken(token));
                        }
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
                // 流中块错误（网络中断、SSE 断流）：本轮流式尝试作废。
                // 必须终止并交由调用方回退非流式——此前只是告警后继续消费，
                // 界面侧 StreamError 已重置 is_generating，循环却还在跑，
                // 用户此时再发消息会并发第二个推理任务、事件互相穿插。
                tracing::warn!("流式响应块错误，终止本轮流式尝试: {}", e);
                let _ = tx.send(AppEvent::StreamError(e.to_string()));
                return Err(anyhow::anyhow!("流式响应中断: {}", e));
            }
        }
    }

    // 按流式增量解析时的 index 键排序，恢复模型返回的工具调用原始顺序
    let mut tool_calls: Vec<(u32, ToolCall)> = tool_calls_map.into_iter().collect();
    tool_calls.sort_by_key(|(idx, _)| *idx);
    let tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();

    if let Some((prompt_tokens, completion_tokens)) = usage {
        let _ = tx.send(AppEvent::Usage {
            prompt_tokens,
            completion_tokens,
        });
    }

    Ok((content, tool_calls))
}

/// 尝试非流式推理
async fn try_non_stream_inference(
    provider: &Arc<dyn ModelProvider>,
    model_name: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    max_output_tokens: u32,
    reasoning_effort: Option<ReasoningEffort>,
    tx: &mpsc::UnboundedSender<AppEvent>,
) -> anyhow::Result<(String, Vec<ToolCall>)> {
    let mut request = ChatRequest::new(model_name, messages.to_vec());
    if !tools.is_empty() && provider.supports_tools() {
        request = request.with_tools(tools.to_vec());
    }
    request = request.with_max_tokens(max_output_tokens);
    if reasoning_effort.is_some() {
        request.reasoning_effort = reasoning_effort;
    }

    let response = provider
        .chat(request)
        .await
        .map_err(|e| anyhow::anyhow!("{}", e))?;

    let _ = tx.send(AppEvent::Usage {
        prompt_tokens: response.usage.prompt_tokens,
        completion_tokens: response.usage.completion_tokens,
    });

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
// 输入历史持久化（跨 /exit 与重启）
// =============================================================================
//
// 之前历史只在 `App.history` 里，退出即忘；用户重进 TUI 后 ↑ 翻不到上次输入。
// 用独立 JSON 文件而不是复用 rustyline 的 history：TUI 允许多行输入，rustyline
// 的「一行一条」格式会把换行拆成多条伪历史。写入量最多 100 条，同步落盘足够。

fn tui_history_path() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|home| home.join(".sinocode").join("tui_history.json"))
}

fn load_tui_history() -> Vec<String> {
    tui_history_path()
        .map(|path| load_history_file(&path))
        .unwrap_or_default()
}

/// 从指定文件读历史（测试可注入临时路径，避免触碰真实用户目录）
fn load_history_file(path: &std::path::Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

fn save_tui_history(entries: &[String]) {
    if let Some(path) = tui_history_path() {
        save_history_file(&path, entries);
    }
}

/// 写历史到指定文件（失败静默：历史不是关键数据，不能因落盘失败打断输入）
fn save_history_file(path: &std::path::Path, entries: &[String]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(entries) {
        let _ = std::fs::write(path, text);
    }
}

// =============================================================================
// 终端恢复守卫
// =============================================================================

/// 挂起 TUI：还原终端给外部编辑器/子进程接管
fn suspend_terminal() -> anyhow::Result<()> {
    // 交出终端前清掉进度环/标签状态，避免编辑器期间卡在「working」
    clear_program_status();
    execute!(
        io::stdout(),
        PopKeyboardEnhancementFlags,
        LeaveAlternateScreen,
        DisableBracketedPaste,
        DisableMouseCapture
    )?;
    disable_raw_mode()?;
    Ok(())
}

/// 恢复 TUI：重进备用屏 + raw 模式 + 鼠标捕获（外部编辑器退出后调用）
fn resume_terminal() -> anyhow::Result<()> {
    enable_raw_mode()?;
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    )?;
    Ok(())
}

/// 复制文本到系统剪贴板（OSC52）
///
/// 不依赖外部 `clip`/`pbcopy`：写 `ESC ] 52 ; c ; <base64> BEL`，Windows
/// Terminal / iTerm2 / kitty 等现代终端直接把 base64 解进系统剪贴板，SSH 会话
/// 也能透传（剪贴板在**本地**端，正是所求）。不支持的终端忽略序列，无副作用。
fn copy_to_clipboard(text: &str) -> anyhow::Result<()> {
    use base64::Engine;
    use std::io::Write;
    let b64 = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = io::stdout();
    write!(out, "\x1b]52;c;{}\x07", b64)?;
    out.flush()?;
    Ok(())
}

// =============================================================================
// 终端程序状态（OSC 9;4 任务栏进度 + OSC 7501 Ghostty/WezTerm 标签状态）
// =============================================================================
// 对标 Pi `program-status-reporter.ts` + `terminal.ts` 的 OSC 9;4 进度。
// 两者都是终端消费的零宽控制序列（不移动光标、不写单元格），与 OSC52
// 同款：只能在 `terminal.draw` 之外写（否则会与 ratatui 的差分缓冲竞争）。
// 不支持的终端忽略未知 OSC，无能力探测、无回退成本。

/// `AppStatus` → (状态名, OSC 9;4, OSC 7501) 的纯映射
///
/// 状态名用于去重：Generating 与 ToolCalling 同为 working，工具密集轮次
/// 不会反复写同样的字节。OSC 9;4: state 3=不确定进度、4=警告(阻塞)、
/// 2=错误、0=隐藏；OSC 7501 用 ST（`ESC \`）终止（Ghostty 规范）。
fn osc_sequences_for(status: AppStatus) -> (&'static str, &'static str, &'static str) {
    match status {
        AppStatus::Idle => ("idle", "\x1b]9;4;0;0\x07", "\x1b]7501;state=idle\x1b\\"),
        AppStatus::Generating | AppStatus::ToolCalling => (
            "working",
            "\x1b]9;4;3;0\x07",
            "\x1b]7501;state=working\x1b\\",
        ),
        AppStatus::AwaitingApproval => (
            "blocked",
            "\x1b]9;4;4;0\x07",
            "\x1b]7501;state=blocked\x1b\\",
        ),
        AppStatus::Error => ("error", "\x1b]9;4;2;0\x07", "\x1b]7501;state=error\x1b\\"),
    }
}

/// 写一对 OSC 序列（不在 draw 闭包内调用）
fn emit_osc(seq9: &str, seq7501: &str) {
    use std::io::Write;
    let mut out = io::stdout();
    let _ = write!(out, "{seq9}{seq7501}");
    let _ = out.flush();
}

/// 状态变化时投递终端程序状态；返回新的去重缓存值
fn emit_program_status(status: AppStatus, last: Option<&'static str>) -> Option<&'static str> {
    let (name, seq9, seq7501) = osc_sequences_for(status);
    if last != Some(name) {
        emit_osc(seq9, seq7501);
    }
    Some(name)
}

/// 退出/挂起前清空进度与标签状态（与 OSC 序列对称，必须写）
fn clear_program_status() {
    emit_osc("\x1b]9;4;0;0\x07", "\x1b]7501;state=idle\x1b\\");
}

/// 读取系统剪贴板（Ctrl+V / Shift+Insert）
///
/// 与 [`copy_to_clipboard`] 的 OSC52 对称：读的是**本地**终端所在机器的剪贴板。
/// SSH 会话下 OSC52 写的是客户端剪贴板、这里读的是远端剪贴板，两者不互通——
/// 这是终端协议的限制，不在此处兜底。
#[cfg(windows)]
fn read_clipboard() -> anyhow::Result<String> {
    use clipboard_win::{formats, Getter};
    let mut text = String::new();
    formats::Unicode
        .read_clipboard(&mut text)
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    Ok(text)
}

#[cfg(not(windows))]
fn read_clipboard() -> anyhow::Result<String> {
    // 依次尝试平台常见的剪贴板读取命令（首个成功即返回）
    let candidates: &[(&str, &[&str])] = &[
        ("pbpaste", &[]),
        ("wl-paste", &["--no-newline"]),
        ("xclip", &["-selection", "clipboard", "-o"]),
        ("xsel", &["--clipboard", "--output"]),
    ];
    let mut last_err = String::new();
    for (cmd, args) in candidates {
        match std::process::Command::new(cmd).args(*args).output() {
            Ok(out) if out.status.success() => {
                return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
            }
            Ok(out) => last_err = format!("{cmd} 退出码 {:?}", out.status.code()),
            Err(e) => last_err = format!("{cmd}: {e}"),
        }
    }
    Err(anyhow::anyhow!("没有可用的剪贴板读取工具（{last_err}）"))
}

/// 把偏移收到字符边界上（不越界、不 panic）
fn floor_char_boundary(s: &str, pos: usize) -> usize {
    let mut pos = pos.min(s.len());
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

/// 从项目根读当前 git 分支（`.git/HEAD`，支持 worktree 的 `.git` 文件指向）
///
/// 不派生 `git` 进程（启动路径要快）；detached HEAD 显示短哈希；
/// 非 git 目录返回 None。只显示，不做任何 git 操作。
fn detect_git_branch(dir: &std::path::Path) -> Option<String> {
    let git_path = dir.join(".git");
    let head = match std::fs::read_to_string(git_path.join("HEAD")) {
        Ok(s) => s,
        Err(_) => {
            // worktree/submodule：`.git` 是文件，内容 `gitdir: <路径>`
            let gitdir = std::fs::read_to_string(&git_path).ok()?;
            let p = gitdir.trim().strip_prefix("gitdir:")?.trim();
            let base = std::path::Path::new(p);
            let base = if base.is_absolute() {
                base.to_path_buf()
            } else {
                dir.join(base)
            };
            std::fs::read_to_string(base.join("HEAD")).ok()?
        }
    };
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => Some(branch.to_string()),
        None => Some(head.chars().take(7).collect()), // detached HEAD → 短哈希
    }
}

/// 终端状态恢复守卫
///
/// 使用 RAII 模式确保终端状态在退出时恢复。
struct TerminalGuard;

impl TerminalGuard {
    /// 初始化终端（进入 raw 模式和备用屏幕；开启 bracketed paste——
    /// 否则粘贴多行文本时每个 `\n` 都会变成 Enter 逐行发送；开启鼠标捕获——
    /// 否则滚轮/拖拽只会在终端本地生效，事件根本到不了对话区；推送 kitty
    /// keyboard protocol 的 DISAMBIGUATE flag——让支持的终端区分
    /// Shift+Enter 与 Enter（对标 Pi `terminal.ts` 的协议协商；只推这一个
    /// flag，不开 event types/release，避免事件洪水），不支持的终端忽略
    /// 该序列，行为不变）
    fn init() -> anyhow::Result<Self> {
        enable_raw_mode()?;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableBracketedPaste,
            EnableMouseCapture,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // 清进度/标签状态必须在 LeaveAlternateScreen 之前（部分终端在
        // 退出备用屏后丢弃 OSC）；与 panic hook 的清理同源
        clear_program_status();
        // 恢复终端状态（顺序与 init 相反，鼠标捕获最后关闭）
        execute!(
            io::stdout(),
            PopKeyboardEnhancementFlags,
            LeaveAlternateScreen,
            DisableBracketedPaste,
            DisableMouseCapture
        )
        .unwrap_or_else(|e| {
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
/// 构建 TUI 会话的系统提示。
///
/// TUI 走独立循环，不经过 `AgentLoop`；此前请求里完全没有 system 消息，
/// 模型看不到工作目录、工具规范、项目规则与 Skills，复杂任务行为明显退化。
/// 这里复用 core 的 `PromptBuilder`，与 GUI/REPL 的提示内容同源。
fn build_tui_system_prompt(
    executor: &ToolExecutor,
    project_dir: &std::path::Path,
    context_window: usize,
    skills_metadata: &str,
) -> String {
    let window = context_window.max(1);
    let mut builder = sinocode_core::context::PromptBuilder::new(
        sinocode_core::context::TokenBudget::for_model(window),
        sinocode_core::context::compaction_threshold_tokens(window),
    );
    builder.set_project_dir(project_dir.to_path_buf());
    builder.set_tools_prompt_section(executor.registry().system_prompt_section());
    let available: HashSet<String> = executor
        .registry()
        .all()
        .iter()
        .map(|t| t.name.clone())
        .collect();
    builder.set_available_tools(available);
    // 盲区 ③ 补齐：走进程级 project_context_cache（与 GUI/REPL 的
    // set_project_root 同一份快照与显式 reload 钩子）。TUI 每进程只构建一次
    // 系统提示，收益是路径统一 + 未来多轮构建时不重读盘；签名命中时只 stat。
    if let Some(instructions) = sinocode_core::load_project_instructions_cached(project_dir) {
        let _ = builder.add_project_instructions(instructions);
    }
    if !skills_metadata.trim().is_empty() {
        let _ = builder.add_skills_metadata(skills_metadata.to_string());
    }
    builder.build_system_message()
}

#[allow(clippy::too_many_arguments)]
pub async fn run_tui(
    provider: Arc<dyn ModelProvider>,
    provider_name: String,
    executor: Arc<ToolExecutor>,
    config: SinoCodeConfig,
    model_name: String,
    plan_mode: bool,
    max_iterations: usize,
    sandbox_guard: Option<Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>>>,
    skills_metadata: String,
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

    // panic hook：panic 报错默认打进备用屏，随后 LeaveAlternateScreen 一起被
    // 清掉——用户只看到"闪退"，线索全失。先恢复终端再走默认 hook，把 panic
    // 信息留在主屏。TerminalGuard 的 Drop 在 unwind 时还会再跑一次，幂等无害。
    {
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // 崩溃时先把进度环/标签状态清掉，再恢复终端（否则卡在 working）
            clear_program_status();
            let _ = crossterm::execute!(
                std::io::stdout(),
                crossterm::event::PopKeyboardEnhancementFlags,
                crossterm::terminal::LeaveAlternateScreen,
                crossterm::event::DisableBracketedPaste,
                crossterm::event::DisableMouseCapture
            );
            let _ = crossterm::terminal::disable_raw_mode();
            default_hook(info);
        }));
    }

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    // 系统提示必须在 executor 被 App 接管前构建（App::new 会 move 走 executor）。
    let system_prompt = build_tui_system_prompt(
        &executor,
        std::path::Path::new(&executor.context().working_dir),
        config.general.context_window,
        &skills_metadata,
    );

    // 创建应用状态（executor 在此被 move 走，工作目录先取一份副本）
    // 规范化成绝对路径：默认 `--project` 可能是相对的 `.`，标题栏取 `file_name()`
    // 前需要绝对路径，否则显示成一个点。规范化失败（目录不存在）回退原始值。
    let working_dir = std::path::PathBuf::from(&executor.context().working_dir);
    let project_dir = working_dir
        .canonicalize()
        .unwrap_or_else(|_| working_dir.clone());
    let mut app = App::new(
        provider,
        executor,
        model_name,
        plan_mode,
        config.general.context_window,
    );
    app.system_prompt = Some(system_prompt);
    // 绑定提供商的注册名：发请求前用来剥掉模型限定名前缀（见 api_model_name）
    app.provider_name = provider_name;
    // 工作目录：标题栏显示其文件夹名，与系统提示/路径白名单同源
    app.project_dir = project_dir.clone();
    // git 分支：标题栏展示（读 .git/HEAD 一次，不派生进程）
    app.git_branch = detect_git_branch(&project_dir);
    // 权限设置互通：App 持有启动配置副本，`/permissions` 的修改经
    // `save_to_user_dir()` 落盘到 ~/.sinocode/config.toml，GUI 设置页读同一份
    app.config = config;
    // 沙箱守卫（与 GUI/REPL 同一份语义）：挂到 App，send_message 时 clone 进
    // 后台循环做执行前沙箱检查。None = 未装配（测试），行为与旧版一致。
    app.sandbox_guard = sandbox_guard;
    // 迭代上限与 REPL/headless 同源：CLI --max-iterations > config.agent.max_iterations，
    // 由 main 解析后传入。此前 TUI 硬编码 50，GUI 改到 500 也不生效。
    app.max_tool_iterations = max_iterations.max(1);
    app.keymap = keymap;
    for d in &keymap_diagnostics {
        tracing::warn!("键位配置: {}", d);
    }

    // 任务图消费端（规划 M5「对外暴露」→ TUI 接入）。
    // 与 CLI 侧对齐：SessionStore + TaskEventHost + 订阅推送。
    // 事件生产侧同样接入 `run_agent_loop`（下方 spawn 前注入 sink），
    // 使 TUI 面板实时反映任务状态，而非永远显示空图。
    //
    // `task_host` 必须存活整个事件循环（`TaskGraphWatch` 按引用计数挂图，
    // 卸载后订阅自动失效），故存入 `app.task_host` 而非局部变量。
    if let Ok(store) = sinocode_core::session_store::SessionStore::default_path() {
        // 「继续」接续目标：本项最近一条可恢复会话（有内容、不是续跑片段）。
        // 只预载不接管——首句真是「继续」时才用，不影响正常新任务。
        let project_root = app.project_dir.to_string_lossy().into_owned();
        let mut candidates = store
            .list_by_project(&project_root)
            .await
            .unwrap_or_default();
        candidates.retain(|m| {
            m.message_count > 0
                && !sinocode_core::session_store::is_continuation_session_title(
                    m.title.as_deref().unwrap_or(""),
                )
        });
        candidates.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
        if let Some(meta) = candidates.first() {
            if let Ok(data) = store.load_with_continuations(&meta.id).await {
                app.continuation_candidate = Some((meta.id.clone(), data.title, data.messages));
            }
        }
        let session_id = sinocode_core::generate_session_id(None);
        // 不在启动期预落盘空会话文件：0 条消息的空壳会污染 /resume 列表并
        // 生成「怪名字」（memorable name）。会话文件改为首个任务事件
        // （append_task_event）或显式 /save 落盘时才创建；
        // TaskEventHost::open 对尚不存在的文件以空骨架接线，不报错。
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

    // 接上执行器的流式输出回调（核心 AgentLoop 同款，见 construct.rs）：命令类
    // 工具（run_command/bash）逐行产出 stdout/stderr 时回调到 ToolOutputDelta，
    // 让「进行中」卡片实时显示输出尾部（Pi tool-execution.ts 的 partial 结果）。
    // 用 RwLock 内部可变性设置（Arc 引用计数 > 1 时也能设，见 construct.rs 注释）。
    {
        let event_tx = tx.clone();
        #[allow(clippy::type_complexity)]
        let output_callback: std::sync::Arc<dyn Fn(&str, &str) + Send + Sync> =
            std::sync::Arc::new(move |stream_type: &str, line: &str| {
                // 流式输出丢失单条不影响正确性（channel 关闭时丢弃即可）
                let _ = event_tx.send(AppEvent::ToolOutputDelta {
                    stream_type: stream_type.to_string(),
                    line: line.to_string(),
                });
            });
        let mut cb_guard = app
            .executor
            .context()
            .output_callback
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *cb_guard = Some(output_callback);
    }

    // 事件循环
    //
    // 脏标记渲染（借鉴 Pi「无变化不重绘」）：只有状态真变了才 `terminal.draw`。
    // 空闲时主循环仍在 50ms 轮询等事件，但跳过整帧构建/draw，CPU 从「恒 20fps
    // 全量重建」降到「事件驱动」。触发重绘的时机：终端事件（键/粘贴/鼠标/resize）、
    // 应用事件（流式/工具/审批）、任务图推送、排队消息被提交。
    let mut dirty = true; // 首帧必画
    loop {
        if dirty {
            // 终端程序状态：只在状态映射变化时写 OSC（draw 之外，避免与
            // ratatui 差分缓冲竞争）。Generating↔ToolCalling 同为 working，
            // 工具密集轮次不会每帧重写。
            app.last_osc_state = emit_program_status(app.status, app.last_osc_state);
            // 内容变化才重建对话区文档（签名未变时复用缓存，§9.2 #5 增量渲染）；
            // 折行宽度与渲染布局共用同一来源（render::chat_area_width）
            let term_width = terminal.size()?.width;
            app.sync_chat_cache(render::chat_area_width(term_width, app.side_panel));
            // 跟随态把偏移钉到最新底部；手动态只夹住越界值（绝不清零）
            app.settle_scroll();
            // 渲染；`ui` 回报对话区实际可见行数与内容矩形，供滚动/滚动条/搜索定位
            let mut frame_info = render::FrameInfo {
                viewport_rows: 0,
                chat_inner: Rect::default(),
                input_view: render::InputView::default(),
            };
            terminal.draw(|f| {
                frame_info = render::ui(f, &app);
            })?;
            app.note_frame(frame_info);
            dirty = false;
        }

        // 处理事件（键盘 + 粘贴 + 鼠标 + resize + 应用事件）
        // 使用 poll 避免阻塞，以便同时处理 channel 消息
        if event::poll(std::time::Duration::from_millis(50))? {
            dirty = true;
            match event::read()? {
                Event::Key(key) => {
                    if !app.handle_key_event(key, &tx) {
                        break; // 退出
                    }
                }
                Event::Paste(text) => app.handle_paste(text),
                Event::Mouse(mouse) => app.handle_mouse_event(mouse),
                // Resize 落到这里：`dirty` 已置位，下一帧按新尺寸重建
                _ => {}
            }
        }

        // 处理应用事件
        let mut got_app_event = false;
        while let Ok(app_event) = rx.try_recv() {
            app.handle_app_event(app_event);
            got_app_event = true;
        }
        if got_app_event {
            dirty = true;
        }

        // /quit 请求：处理完本轮事件后退出（走统一的收尾：中止推理、恢复终端）
        if app.quit_requested {
            break;
        }

        // 订阅式推送实时刷新（规划 §M3 验收第 3 条）
        // `has_changed` 非阻塞：有变更才刷新，无变更走下一轮（50ms 轮询周期兜底）。
        // 渲染面板每次 `render` 都现算（pull 模式），所以这里只需让下一帧知道
        // 有新数据，`terminal.draw` 自动反映。
        if let Some(ref mut task_rx) = app.task_rx.as_mut() {
            match task_rx.has_changed() {
                Ok(true) => {
                    // 有新快照：consume 的底层图与 watch 共享，下一帧自然读到新图。
                    dirty = true;
                }
                Ok(false) => {}
                Err(_) => {
                    // 订阅已关闭（task_host 被 drop），停止轮询
                    app.task_rx = None;
                    continue;
                }
            }
        }

        // 本轮结束后提交排队的 follow-up 消息（提交即改变可见状态 → 重绘）
        let queued_before = app.queue_len();
        app.drain_follow_up(&tx);
        if app.queue_len() != queued_before {
            dirty = true;
        }

        // 思考动画 tick（§9.19）：生成中且本轮无任何事件时，按 80ms 推进
        // `animation_frame` 并强制下一帧重绘，让「🧠 思考中 ⠋」的 spinner 转起来。
        //
        // 为什么必须显式推进：`dirty` 只在键盘/应用事件/任务图变更时置位，
        // 而模型推理期间（尤其不发 thinking token 的模型）这些事件一个都不来，
        // 主循环会一直停在 `dirty=false` 的空转分支，spinner 帧永远不变——
        // 用户看到的仍是静止的「●」，误以为卡死。80ms 与 spinner.rs 同周期，
        // 既看得见动画又不至于每帧都重建对话文档（签名只在帧号变时才变）。
        if app.is_generating {
            let now = std::time::Instant::now();
            let elapsed_ms = now.duration_since(app.animation_clock).as_millis();
            if elapsed_ms >= 80 {
                app.animation_frame = app.animation_frame.wrapping_add(1);
                app.animation_clock = now;
                dirty = true;
            }
        }
    }

    // 退出时中止未完成的后台推理任务，避免任务在 TUI 结束后继续运行
    // （任务可能正在 await 模型响应或工具执行，abort 会让其下次 await 时返回 Cancelled）
    app.abort_inference_task();

    // 再落盘本轮对话：TUI 此前只有显式 /save 才写会话文件，退出即丢失，
    // 导致 /resume 里看不到 TUI 的聊天记录。空对话不写，避免产生空壳会话。
    app.persist_session_on_exit().await;

    // TerminalGuard 的 Drop 会自动恢复终端
    Ok(())
}

// =============================================================================
// 单元测试
// =============================================================================

// 单元测试与渲染快照声明：平移到 tui/tests.rs / tui/render_tests.rs（§9.18 批次），
// tui.rs 回到状态与事件分发本体（此前 3,128 行越过体积预警线）。
#[cfg(test)]
mod tests;

// 渲染快照测试（§9.2 #6 宽度/CJK 折行）：TestBackend 渲染真实 ui() 管线。
// 声明放在文件末尾，避免平移报告已引用的行号锚点。
#[cfg(test)]
mod render_tests;
