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
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
// Windows 不开启 bracketed paste（见 `enter_tui_screen`），这两个命令只在
// 其它平台使用。
#[cfg(not(windows))]
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use futures::StreamExt;
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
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
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthChar;

use crate::tui_edit;

/// 渲染层（见文件头：只画不改）
mod chat_doc;
mod checkpoint_setup;
mod commands;
mod complete;
mod component;
pub(crate) mod engine_adapter;
// 引擎归一 B4：手写循环已删，测试通过 engine_adapter 的同签名兼容层驱动真实
// core 引擎（不再是第二套实现）。仅测试构建可见。
#[cfg(test)]
pub(crate) use engine_adapter::run_agent_loop;
mod input_draft;
pub(crate) mod keymap;
mod local_command;
mod render;
mod render_card;
mod rows;
mod selection;
mod session_tree;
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
/// 引擎归一 B4：`tui/engine_adapter.rs` 的 pub(crate) 配置需引用本类型，
/// 故从私有提升为 crate 可见（渲染/命令子模块仍只读，不改语义）。
pub(crate) enum AppEvent {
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
    /// 推理开始（core 每次推理迭代发 `InferenceStart`）
    ///
    /// 只服务插话锚点：这次回复还在流、尚未落进 `messages`，此时插话的注入点
    /// 在这条回复之后（见 `App::interject_message` 与 `build_live_tail`）。
    InferenceStarted,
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
    /// `call_id` 精确匹配卡片；`tool_name` 供轮次完成度量区分写文件类工具
    /// （engine_adapter 按 Started 的 call_id→name 配对补齐）。
    ToolCallResult {
        call_id: String,
        tool_name: String,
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
    /// 异步工具（并行子代理批次 / 后台命令）刚派发，结果稍后回填
    ///
    /// core 的 `ToolExecuted` 带 `async_pending=true` 是**占位**而非执行完成：
    /// TUI 不得把卡片标成完成、也不得提前定格「已完成」轮次摘要。
    /// 真实结果回填时走 `ToolCallResult`（同 call_id），到那时再收口本轮。
    AsyncToolDispatched {
        call_id: String,
        tool_name: String,
        placeholder: String,
    },
    /// 非流式推理完成
    InferenceComplete {
        content: String,
        tool_calls: Vec<ToolCall>,
    },
    /// 本轮用量回报（流式末块 / 非流式响应里的 usage）
    ///
    /// `cache_read_tokens` / `cache_creation_tokens` 来自 provider 的缓存字段
    /// （Anthropic 的 cache_read/cache_creation；OpenAI/DeepSeek 的
    /// cached_tokens / prompt_cache_hit_tokens 在 core 已归并到 cache_read）。
    /// 之前适配层用 `..` 丢弃它们，导致 TUI 完全看不到输入缓存命中率。
    Usage {
        prompt_tokens: u32,
        completion_tokens: u32,
        cache_read_tokens: u32,
        cache_creation_tokens: u32,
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
    /// 上下文压缩发生的提示（消息数变化），以系统提示行插入对话流压缩点。
    ///
    /// 与 [`AppEvent::MessagesArchived`] 分开：后者只在归档前缀非空时才有内容，
    /// 且归档排在对话最前；本事件保证每次压缩都在对话流里留下可见的一行，
    /// 落进 `compaction_notices`（不随 `MessagesSynced` 整体替换而丢失）。
    CompactionNotice(String),
    /// 本地斜杠命令的异步结果（保存/列表/撤销/诊断等），以系统通知入对话
    CommandNotice(String),
    /// DSH 插件安装 + 热重载完成（后台任务回投）：新运行时的 Skills 元数据与
    /// HookManager 句柄必须换进 App，下一轮 build_engine 才能拿到新装技能。
    /// 不复用 CommandNotice：它只带文本，无法回传运行时句柄。
    DshRuntimeReloaded {
        notice: String,
        skills_metadata: String,
        hook_manager: Arc<tokio::sync::RwLock<sinocode_plugins::hooks::HookManager>>,
    },
    /// 手动 `/compact` 完成（后台任务回投）：消息历史已整体替换，
    /// 同时带回最新的压缩状态快照。不复用 `MessagesSynced` 是因为它不是
    /// 引擎事件，且需要保留 App 侧已归档的前缀与压缩提示。
    ManualCompactDone {
        messages: Vec<ChatMessage>,
        archived: Vec<ChatMessage>,
        before: usize,
        after: usize,
        snapshot: Option<sinocode_core::context::ContextSnapshot>,
    },
    /// 空闲态 `/compact` 未产生新历史（无需压缩 / Hook 拦截 / LLM 失败）。
    ///
    /// 独立于 `CommandNotice` 的原因：压缩在途标记 `compact_inflight` 必须
    /// **确定性**清零，否则压缩失败后 App 会永久认为「正在压缩」，follow-up
    /// 队列再也不提交。`CommandNotice` 的来源太多，不能拿它当清零信号。
    ManualCompactFinished(String),
    /// 首轮 AI 概括会话名完成（后台任务回投）：更新标题栏会话名与终端标题。
    /// 失败/超时不发本事件（保留截取标题，零打扰）。
    SessionAutoTitled { session_id: String, title: String },
    /// 用户直连命令（`!` / `!!`）执行完毕
    ///
    /// `result` 是 `run_command` 的原始执行结果（`Box` 是因为错误分支较大，
    /// 直接内联会让 `AppEvent` 的每个实例都变大）；`exclude_from_context`
    /// 来自输入前缀，决定记录只做展示（`!!`）还是同时写入模型上下文（`!`）。
    LocalCommandFinished {
        exclude_from_context: bool,
        result: Box<sinocode_tools::error::ToolResult<sinocode_tools::types::ToolExecutionResult>>,
    },
    /// 打开期间周期检查已自动安装（staging 完成）：底栏提示「已装·重启可应用」，
    /// 同时推一条 toast（用户此刻在操作，必须有一次性可见确认）。
    UpdateInstalled { version: String },
    /// 打开期间周期检查发现新版本但自动安装失败（下载/校验/解包/权限）。
    /// 底栏保留「可用」提示并推一条带手动更新入口的 toast；下个周期自动重试。
    UpdateInstallFailed { version: String, reason: String },
    /// 打开期间周期检查本身失败（网络/TLS/限流，拿不到 release 列表）。
    /// v1.0.685：不再完全静默——首次失败推一条一次性系统通知，后续失败
    /// 只落日志；每个周期照常自动重试。不置底栏版本号（没有可用版本）。
    UpdateCheckFailed { reason: String },
    /// `todo_write` 维护的任务清单快照（引擎归一后 core 会发 TaskSteps 事件）。
    ///
    /// 只更新 App 里的展示快照，供只读 `/todolist`（别名 `/todo`）查阅：
    /// **不进对话历史、不触发推理、不打断当前工作进程**。空 `steps` 表示
    /// 新一轮任务开始/清单清空。
    TaskSteps { steps: Vec<String>, current: usize },
    /// 当前目标条件快照（core `GoalUpdated`）：`condition=None` 表示已清除。
    ///
    /// 只更新 App 的展示快照（任务清单弹窗底部的目标行 + `/goal status`），
    /// 不进对话历史、不触发推理。criteria 达成态权威来自 Goal Judge，
    /// 空 evaluations 表示尚未评估（不显示假勾选）。
    GoalUpdated {
        condition: Option<sinocode_core::goal_evaluator::GoalCondition>,
        criteria_evaluations: Vec<sinocode_core::goal_evaluator::JudgeCriterionEval>,
    },
    /// 并行子代理的运行期进展（core `SubagentStep`）：底部面板按 `name` 一行。
    ///
    /// `action` 是该子代理当前在做的事（工具名 + 目标，启动时为「启动」）；
    /// `completed`/`total` 是本批已完成数/总数（单任务 `task` 路径恒为 0/1）。
    /// 只喂展示：面板高度随行数变化，全部完成即收成 0 行、布局恢复原状。
    SubagentStep {
        name: String,
        action: String,
        completed: usize,
        total: usize,
    },
    /// 子代理完成（core `SubagentProgress`）：底部面板移除该行。
    ///
    /// 成败与结论由主流程的工具卡片承载，面板不重复展示——用户要求
    /// 「没有正在工作的子代理时恢复原状」，所以完成即移除而不是留一行。
    SubagentFinished { name: String },
    /// `/resume` 恢复了历史会话：整体替换对话与当前会话标识
    SessionLoaded {
        session_id: String,
        title: Option<String>,
        messages: Vec<ChatMessage>,
        /// 会话归属的项目根：`/resume` 后工作目录要跟着切过去。
        /// None = 会话文件没记录（旧文件），保持当前目录不动。
        project_root: Option<String>,
        /// 落盘的压缩状态：恢复后灌回下一轮引擎，避免 `--resume` 丢掉摘要。
        context_snapshot: Option<sinocode_core::context::ContextSnapshot>,
    },
    /// 「继续」命中的上一会话全文载入完毕：先接管会话，再重放被延后的用户输入。
    ///
    /// TUI 启动只保留候选元数据，不预读会话全文（大历史目录会拖慢首帧）。
    /// 真正发送「继续」时才后台读盘，本事件只读一次。
    ContinuationLoaded {
        session_id: String,
        title: Option<String>,
        messages: Vec<ChatMessage>,
    },
    /// 「继续」目标读取失败：回退成普通新消息，不再静默吞掉用户输入。
    ContinuationLoadFailed(String),
    /// `/resume`（无参）打开了会话选择器：列出历史会话，用户 ↑/↓/数字/回车选中后载入
    SessionPickerReady {
        sessions: Vec<sinocode_core::session_store::SessionMetadata>,
    },
    /// `/tree` 会话列表读取完毕：打开全屏会话树浏览器（异步 IO 不阻塞渲染）
    SessionTreeReady {
        sessions: Vec<sinocode_core::session_store::SessionMetadata>,
    },
    /// `/tree` 的消息正文索引就绪：会话 id → 小写化正文（type-to-search 可搜正文）
    SessionTreeMessagesReady {
        index: std::collections::HashMap<String, String>,
    },
    /// `@` 补全的目录扫描池就绪：后台 `spawn_blocking` 完成，主线程回填缓存
    /// 并按当前 token 补开/刷新补全菜单（见 `App::at_candidates_cached`）
    CompletionPoolReady {
        root: std::path::PathBuf,
        pool: complete::AtPool,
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

/// 一条待落位的插话回显：用户原话 + 插入时的展示下标锚点。
///
/// `anchor` = 插话发生时已展示的消息条数（[`App::display_message_count`] 口径）：
/// 历史段在渲染下标 `anchor` 的那条展示消息之前画出气泡，气泡停在用户说话的
/// 那一刻，后续输出在它下面继续长（自然上移），不再钉在对话区最底部
/// （2026-12-21 用户反馈）。锚点还没到位的（`anchor` 在实时段末尾之后）由
/// 流式尾部兜底，等新消息落进历史即自动归位。
#[derive(Debug, Clone)]
struct InterjectionEcho {
    text: String,
    anchor: usize,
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
    /// 压缩提示条数：提示只增不改，条数变化即需重建对话区（含归档段）。
    /// 不并入 `messages`——后者同时喂给 `LiveHistoryKey`，提示不该让实时
    /// 历史段重跑 markdown。
    compaction_notices: usize,
    /// 卡片摘要：(条数, 完成数, 成功数, 参数总长, 结果总长, diff 总长, 耗时之和,
    /// 行号之和, 增删统计之和, 目的总长, 输出尾部总长)
    ///
    /// 行号与增删统计单独入摘要：diff 内容长度不随它们变化（同一段文本换了
    /// 行号或统计值时内容总长可以完全相同），漏掉就会渲染旧行。目的同理：
    /// 流式阶段 intent 先到、参数长度可能还没变，漏掉会让目的行画不出来。
    /// 输出尾部同理：ToolOutputDelta 只改 output_tail，漏掉会让运行中卡片的
    /// 实时输出因脏标记判定「无变化」而永不重绘。
    cards: (
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        u64,
        usize,
        usize,
        usize,
        usize,
    ),
    /// 流式预览摘要：(条数, 名字总长, 参数总长, 目的总长)
    preview: (usize, usize, usize, usize),
    expanded: (usize, usize),
    focused: Option<String>,
    thinking_len: usize,
    output_len: usize,
    is_generating: bool,
    /// 空闲态手动压缩在途：压缩状态行/spinner 由它决定，漏列会让
    /// `/compact` 后对话区不出现「压缩上下文中」动画行。
    compact_inflight: bool,
    /// 上下文压缩在途（自动压缩 / 手动摘要都算）：状态行徽标改报
    /// 「压缩上下文中」并让 spinner 继续转，漏列会让压缩期间的状态行
    /// 冻结在上一帧（用户看到「静止」的根因之一）。
    compaction_inflight: bool,
    status: AppStatus,
    /// 本轮定格摘要：(耗时秒, 输入, 输出, 是否成功, 文案, 工具数, 失败数,
    /// 改动文件数, 新增行, 删除行, 待办完成, 待办总数)。
    ///
    /// 摘要行只在轮次结束后出现，且不再随动画帧变化；漏进签名会让「清空
    /// 摘要」（开新一轮 / `/clear`）后对话区仍挂着上一轮的定格行。
    /// 明细行读的字段（工具/文件/待办）也必须入签名——两轮耗时与 token
    /// 恰好相同时，漏列会让明细行渲染上一轮的旧值。
    #[allow(clippy::type_complexity)]
    turn_summary: Option<(
        u64,
        u64,
        u64,
        bool,
        &'static str,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
    )>,
    /// 排队 follow-up 摘要：(条数, 总长)——排队消息在对话区可见，变动要触发重建
    queued: (usize, usize),
    /// 本端插话回显摘要：(条数, 总字节, 锚点之和)——插话气泡在对话区可见，
    /// 变动要触发重建
    interjections: (usize, usize, usize),
    /// 本地命令记录摘要：(条数, 命令+输出总长)。`!` / `!!` 的记录渲染在对话区，
    /// 但内容变化不经 `messages`（`!!` 永不进请求），漏列会导致 `!!` 结果变
    /// 了而缓存键不变、对话区画的是上一轮的旧输出。
    local_commands: (usize, usize),
    /// 主题（明暗）——换主题要重建行（着色在构建期固化进 CachedRow）
    theme_light: bool,
    /// diff 全量开关（Ctrl+O）：卡片 diff 折叠态由它决定，漏列会让切换后
    /// 对话区仍渲染截断的旧行。
    diff_full: bool,
    /// 隐藏思考块（Ctrl+T）：实时思考区可见性由它决定
    hide_thinking: bool,
    /// 单条展开的思考消息下标（升序）：鼠标点开某条后历史段要重建
    expanded_thinking: Vec<usize>,
    /// 思考动画帧号：spinner 帧由它选取，生成期间每帧推进都要重建实时段。
    animation_frame: u64,
    /// 对话区内宽（折行宽度）：resize 触发一次重折，其余时候内容签名
    /// 未变即复用（§9.2 #6「resize 全量重绘」的正确形态）
    width: u16,
}

/// 实时段**历史部分**的缓存键（`chat_doc::build_live_history` 读到的状态快照）
///
/// 与 `ChatCacheKey` 分开：流式尾部的字段（输出长度、思考长度、动画帧、
/// 轮次摘要、排队）变化不该让历史段重跑 markdown 与语法高亮——那正是
/// 「每个 token 重建整段历史」的根因。
#[derive(Debug, Clone, PartialEq, Default)]
struct LiveHistoryKey {
    messages: (usize, usize, Option<(String, usize)>),
    cards: CardSignature,
    expanded: (usize, usize),
    focused: Option<String>,
    theme_light: bool,
    diff_full: bool,
    /// 隐藏思考块（Ctrl+T）：历史思考块可见性变化要重建行
    hide_thinking: bool,
    /// 单条展开的思考消息下标（升序）：与全局折叠正交，变了也要重建
    expanded_thinking: Vec<usize>,
    width: u16,
    /// 实时段首条展示消息的下标（= 归档段条数）：卡片挂靠位置由它换算
    msg_index_base: usize,
    /// 本端插话回显摘要：(条数, 总字节, 锚点之和)——回显气泡按锚点画在历史段
    /// 里，漏列会让新插话不落位、清掉回显后历史段仍挂着旧气泡
    interjections: (usize, usize, usize),
}

/// 对话区内容缓存：签名 + 上次构建的文档
struct ChatCache {
    key: ChatCacheKey,
    doc: chat_doc::ChatDocument,
    /// 归档段的构建缓存（压缩/换宽度才重建；流式 token 不重扫归档消息）
    archived: chat_doc::ChatDocument,
    /// 归档段签名：(条数, 末条文本长度, 压缩提示条数, 隐藏思考, 主题明暗, 宽度)
    ///
    /// 归档只增不改，条数 + 末条长度足以检测追加；宽度变化要重折行；
    /// `hide_thinking` 与主题明暗决定归档段里思考块的可见性与着色，必须入键，
    /// 否则 Ctrl+T / `/theme` 之后归档前缀仍是旧外观。
    archived_key: (usize, usize, usize, bool, bool, u16, Vec<usize>),
    /// 归档段展示消息条数（只数 user/assistant；实时段卡片下标基准）
    archived_count: usize,
    /// 实时段历史部分的构建缓存（新消息 / 卡片更新 / 换宽度才重建）
    live_history: chat_doc::ChatDocument,
    /// 实时段历史部分的签名
    live_history_key: LiveHistoryKey,
}

/// 从工具参数提取目标文件路径（§9.20 diff 卡片头；与轮次度量共用同一解析）
fn extract_file_path(name: &str, args: &str) -> Option<String> {
    crate::turn_metrics::write_target_path(name, args)
}

/// 结果文本里的 `--- 变更 diff ---` 段解析为着色行（§9.20 / §9.22）
///
/// 解析本身走 `sinocode_tools::diff_view`（与工具侧生成格式同一来源），
/// 这里只做「写文件类工具才解析」的白名单过滤与类型转换：别的工具结果里
/// 即使有 +/- 开头的行也不碰——避免误读。
fn extract_change_diff(name: &str, content: &str) -> Vec<DiffLine> {
    // v1.0.655：write_file 收编进 edit_file，保留 write_file 匹配历史会话事件。
    if !matches!(name, "edit_file" | "write_file") {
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
    // v1.0.655：保留 write_file 匹配历史会话事件。
    if !matches!(name, "edit_file" | "write_file") {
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

type CardSignature = (
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    u64,
    usize,
    usize,
    usize,
    usize,
);

/// 消息的思考内容长度：`message_sig` 的字节摘要必须包含它。
///
/// 思考只经 `reasoning_content` 进历史（正文长度不变），漏掉就会让
/// 「同一轮先无思考、后有思考」的替换命中旧签名，思考行永远画不出来。
fn reasoning_len(msg: &ChatMessage) -> usize {
    msg.reasoning_content.as_deref().map_or(0, str::len)
}

fn card_signature(cards: &[ToolCallStatus]) -> CardSignature {
    let mut sig: CardSignature = (cards.len(), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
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
        // 目的行也要进签名：流式阶段 intent 先于参数收全到达，漏掉会让
        // 「参数长度没变」的帧复用旧渲染、目的行迟迟画不出来
        sig.9 += c.intent.len();
        // 运行中工具卡片的实时输出尾部也进签名：ToolOutputDelta 只 push
        // output_tail，若签名不含它，脏标记渲染会判定「无变化」而跳过重绘，
        // 流式输出永远画不出来（render_card.rs 确实渲染 output_tail）。
        sig.10 += c
            .output_tail
            .iter()
            .map(|(stream_type, line)| stream_type.len() + line.len())
            .sum::<usize>();
    }
    sig
}

fn preview_signature(cards: &[ToolCallStatus]) -> (usize, usize, usize, usize) {
    let mut sig = (cards.len(), 0usize, 0usize, 0usize);
    for c in cards {
        sig.1 += c.name.len();
        sig.2 += c.args_summary.len();
        sig.3 += c.intent.len();
    }
    sig
}

/// 增量消息签名备忘（方案 1：流式/击键每帧把 O(n) 求和降为 O(1) 命中）
///
/// 缓存 `messages` 各条 `text_len()` 之和，以「条数 + 末条（角色/长度）」为
/// 命中键：`messages` 只追加或整体替换、中间元素从不就地改（见
/// `handle_app_event` 全部写点），追加会让条数或末条变化而命中失效重算（每轮
/// 一次），流式 token 期间条数与末条不变 → 直接复用求和值，不再每帧 O(n) 遍历。
#[derive(Debug, Default)]
struct MsgSigMemo {
    /// 缓存是否可信：整体替换 `messages` 的调用点会置 false 强制重扫
    /// （push/追加会让 count/last 变化而自然失效，无需置位）
    valid: bool,
    count: usize,
    live_bytes: usize,
    last_role: Option<String>,
    last_len: usize,
}

/// 输入框投影缓存：兜住所有影响 [`input_logical_rows`] 的输入侧状态。
///
/// key 全部内联（`input` 用 String 持有），命中路径只做等值比较不 clone；
/// 流式期间 `input` 完全不变却每帧重投影，此 memo 把同一帧的第二次调用与
/// 后续不变帧都命中为直接返回缓存行。
struct InputRowsMemo {
    input: String,
    mode: InputMode,
    theme: crate::tui::theme::Theme,
    selection: Option<(usize, usize)>,
    rows: Vec<rows::CachedRow>,
}

/// 底部「子代理工作」面板的一行：一个正在工作的子代理。
///
/// 只在 `App.subagents` 里存活于「工作中」区间：启动事件创建、完成事件移除。
/// 字段全部来自 core 的 `SubagentStep`（展示用），`started` 由本端记时，
/// 让每行的已耗时随时间跳动（配合 spinner 帧，面板才是「动态变化」的）。
#[derive(Debug, Clone)]
struct SubagentLine {
    /// 子代理名（如 `explore-2`；core 保证同批唯一）
    name: String,
    /// 当前动作（工具名 + 目标；启动阶段为「启动」）
    action: String,
    /// 本批已完成数（单任务路径恒 0）
    completed: usize,
    /// 本批总数（单任务路径恒 1）
    total: usize,
    /// 首次见到该子代理的时刻（行内「已耗时」基准）
    started: std::time::Instant,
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
    /// 权威对话消息列表（仅 user/assistant/tool，不含 system）
    ///
    /// 会被后台循环的自动压缩整体替换（旧消息折成摘要），因此它**不是**
    /// 展示历史的全部：压缩裁掉的旧消息进 [`Self::archived_messages`]，
    /// 渲染层按 `archived_messages` + `messages` 的拼接顺序显示。
    messages: Vec<ChatMessage>,
    /// 跨轮上下文压缩状态槽（摘要 / 压缩次数 / 冷却水位）。
    ///
    /// 每轮新建引擎 = 新的 `ContextManager`，而 `run_inner` 入口又按「新任务
    /// 隔离」清空压缩状态。TUI 同一会话的多轮并不都是新任务：长任务经常跨
    /// 多轮「继续」，若每轮清零就会反复烧 LLM 摘要、`/context` 水位也失真。
    /// 这里在轮前灌回、轮后回存，保证同一会话的压缩状态连续。
    context_snapshot: Option<sinocode_core::context::ContextSnapshot>,
    /// 压缩状态回写槽：引擎本轮结束发布最新状态，`MessagesSynced` 收口时取回。
    context_snapshot_store:
        std::sync::Arc<tokio::sync::RwLock<Option<sinocode_core::context::ContextSnapshot>>>,
    /// 检查点回调（run_tui 装配）：每轮经 EngineTurnConfig 注入新引擎，
    /// 轮次检查点 / 写前检查点才会创建；/rewind 据此只回滚本会话的检查点。
    /// None = 初始化失败降级（不建检查点，不阻断推理）。
    checkpoint_callback:
        Option<std::sync::Arc<sinocode_core::checkpoint::CheckpointCallbackWrapper>>,
    /// 上下文压缩归档：被 [`Self::messages`] 替换掉的旧消息（只增不减）
    ///
    /// 压缩只该影响发给模型的上下文，不该让用户上滚时“失忆”。压缩每次
    /// 裁掉的是 `messages` 的前缀，归档追加在展示序列之前，保留段的行号
    /// 与工具卡片下标因此完全不变（滚动位置也不会跳）。
    archived_messages: Vec<ChatMessage>,
    /// 本轮压缩产生、待 `MessagesSynced` 收口时并入 `archived_messages` 的旧消息。
    ///
    /// 压缩发生在轮次中途，而权威历史要到轮末 `MessagesSynced` 才整体替换
    /// `messages`：若收到 `MessagesArchived` 就立即追加到归档前缀，`messages`
    /// 里同一批消息仍在，展示序列会重复计数、之后创建的卡片 `msg_index` 偏大；
    /// 轮末替换后再漂到后面的消息（收尾总结）下。延迟到收口同帧并入，展示下标
    /// 全程稳定。
    pending_archived: Vec<ChatMessage>,
    /// 本地命令（`!` / `!!`）的执行记录（只增不减）
    ///
    /// 与 `messages` 分离是刻意的：模型每轮由 core 重新装配历史
    /// （`MessagesSynced` 整体替换 `messages`），若把记录塞进 `messages`，
    /// 波次结束后它就会被权威历史冲掉——`!!` 的「看得见但模型看不见」
    /// 也就无从保证。这里只做**本端展示**，渲染层按顺序插在实时段尾部；
    /// `!!` 的记录一次也不会进入请求（`!` 的记录另以注入消息进 `messages`）。
    /// 换会话/清屏时与 `messages` 一同清空。
    local_commands: Vec<local_command::LocalCommandRecord>,
    /// 是否有本地命令（`!` / `!!`）正在执行；用于拒绝并发，避免结果按末条串位
    local_command_inflight: bool,
    /// 上下文压缩提示（只增不减，随会话存在）：每次压缩在对话流压缩点插入
    /// 一行系统提示（如「⟳ 上下文已压缩：42 → 12 条消息」）。
    ///
    /// 独立于 `messages`：`MessagesSynced` 会用权威历史整体替换 `messages`，
    /// 提示放那里会被冲掉；放进这里由渲染层合成，用户上滚时能看见压缩记录。
    /// 换会话/清屏时清空，与 `archived_messages` 同步。
    compaction_notices: Vec<String>,
    /// 增量消息签名备忘（方案 1）：缓存 `live_bytes` 求和，流式每帧 O(1) 命中。
    /// `RefCell` 内部可变：`render_chat_area` 只持 `&App` 的 debug_assert 核对
    /// 也走同一份缓存（只读路径无互斥，受 RefCell 借用检查保护）。
    sig_memo: RefCell<MsgSigMemo>,
    /// 系统提示：不进入对话区渲染，每轮请求时置于 messages 最前
    system_prompt: Option<String>,
    /// 模型当前流式输出
    current_output: String,
    /// 模型当前思考（推理）内容——实时展示，正文出现后清空
    current_thinking: String,
    /// 是否正在推理中
    is_generating: bool,
    /// 是否有一次推理回复在飞（`InferenceStarted` 已到、回复还没落进 `messages`）
    ///
    /// 插话锚点据此 +1：core 先在历史里提交这条回复，下一个迭代边界才注入插话。
    reply_in_flight: bool,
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
    /// 插话和弦前缀态：编辑态按 `Ctrl+X`（且没有输入选区）后置位，
    /// 下一键 `Ctrl+S` 才真正插话；按其它键即撤销（恢复成普通发送/排队）。
    ///
    /// 「按两次」不是多余的仪式：`Ctrl+X` 单独已经是剪切、`Ctrl+S` 单独已经是发送——
    /// 只有当两者连起来、且任务正在跑时才表示「立刻注入」。不做前缀态就必然
    /// 要牺牲其中一个既有键位（Claude Code 的 interject 同样是 chord）。
    interject_armed: bool,
    /// 已插话（注入运行中任务）的正文，本端展示用。
    ///
    /// 权威历史里的插话是 `user_injected` 协议包装文本（`[用户补充信息]` +
    /// 指令 + 兜底），展示层按注入标记跳过、不能原样渲染。这里只存用户原话，
    /// 按普通用户气泡画出来——插话者必须看得见自己说了什么，否则会怀疑
    /// 「是不是没发出去」。与 `local_commands` 同属本端展示，换会话/清屏清空。
    interjections: Vec<InterjectionEcho>,
    /// 剪切环：`Ctrl+K` / `Ctrl+U` / `Ctrl+W` 剪掉的片段，`Ctrl+Y` 取回最近一条
    kill_ring: tui_edit::KillRing,
    /// 上一次输入框改动是否是「剪切」（Ctrl+W/U/K、Alt+D）：连续的剪切
    /// 合并成一条（Emacs / Pi kill-ring 语义），任何其它改动打断合并。
    last_kill: bool,
    /// 上一次 Ctrl+Y 插入的片段范围与剪切环下标（Alt+Y 轮换粘贴用）。
    /// 复用前会核对范围内容仍等于该片段，避免其它编辑后误替换。
    last_yank: Option<(std::ops::Range<usize>, usize)>,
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
    /// 首轮 AI 概括会话名：待处理的首条指令（submit_message 判定首轮+超长后
    /// 写入；InferenceComplete 收口时 spawn 概括任务并 take 消费，恰好一次）。
    pending_auto_title: Option<String>,
    /// AI 概括任务在途标记（防重复 spawn；SessionAutoTitled 回投时清零）
    auto_title_inflight: bool,
    /// 空闲态手动 `/compact` 在途标记（后台摘要任务运行期间为 true）。
    ///
    /// 压缩期间用户仍可回车：若放任新一轮推理启动，`ManualCompactDone` 回投时
    /// 会把 `messages` 整体替换成压缩结果，**覆盖掉用户新发的消息与本轮产出**。
    /// 因此压缩在途时按「生成中」处理——新输入进 follow-up 队列，等压缩结果
    /// 落地（成功/无需压缩/失败）后再由 `drain_follow_up` 提交。
    compact_inflight: bool,
    /// 上下文压缩在途（自动压缩 / 手动摘要都算）——**在途状态**，不是完成通知。
    ///
    /// 自动压缩发生在轮内（`is_generating` 为真），不能复用 `compact_inflight`
    /// （后者会挡新输入）。它只驱动状态行：徽标改报「压缩上下文中」+ braille
    /// spinner，并进 `ChatCacheKey`，帧号推进才能转起来。
    /// 清零点：CompactionNotice / InferenceStarted / MessagesSynced /
    /// InferenceError / ManualCompactDone / ManualCompactFinished /
    /// stop_generation / clear_screen / SessionLoaded——缺一个就会留下永久
    /// 转圈（压缩后没有下一轮推理时尤其明显）。
    compaction_inflight: bool,
    /// 是否 Plan 模式
    plan_mode: bool,
    /// 右侧面板
    side_panel: SidePanel,

    // ── 任务图消费端（规划 M5「对外暴露」→ TUI 接入）──
    /// 会话 ID（任务图面板标题用；None = 未启用会话保存）
    session_id: Option<String>,
    /// 「继续」类首句的接续目标：上一会话的 (id, 标题)。
    ///
    /// 新会话里用户只发一句「继续」时，语义是接着上一会话做，而不是从空白
    /// 历史重新开始。启动时预载最近一条可恢复会话，首句命中续跑提示就接管
    /// 它的消息与 ID，不再产生一条从中间开始的「继续」会话。
    continuation_candidate: Option<(String, Option<String>)>,
    /// 已开始后台载入、等待续接完成的用户输入 `(文本, 是否记入历史)`。
    pending_continuation: Option<(String, bool)>,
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
    /// 上滚时在首行固定显示「用户上一次输入指令」；下滚/回到底部即消失
    sticky_prompt: bool,
    /// 最近一帧对话区可见行数（渲染层 `ui` 回报，滚动边界/步进共用）
    chat_viewport: usize,
    /// 最近一帧对话区内容矩形（滚动条拖拽/搜索定位命中测试用）
    chat_inner: Option<Rect>,
    /// 最近一帧「回到底部」提示条矩形（渲染层回报；None = 本帧未展示。
    /// 点击命中与渲染同一来源，键位重绑/窄屏裁剪后命中范围自动跟随）
    jump_hint: Option<Rect>,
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
    /// 是否把每轮收尾的会话写盘（测试置 false：避免污染真实用户的
    /// `~/.sinocode/sessions/`；与 history_persist 同款隔离语义）
    session_persist: bool,

    // ── 未发送输入草稿（跨进程重启保留）──
    /// 草稿落盘位置；None 表示禁用（测试：不碰真实用户目录）
    draft_path: Option<std::path::PathBuf>,
    /// 上次落盘的时间（周期节流：变化后至少隔 [`input_draft::DRAFT_FLUSH_INTERVAL`] 再写）
    draft_flushed_at: std::time::Instant,
    /// 上次落盘时的草稿原文（内容没变就不重复写盘，方向键/滚轮触发的脏标记零成本）
    draft_saved_text: String,

    // ── Tab 补全 ──
    /// 当前补全会话（Tab 循环切换；输入变化即失效）
    completion: Option<complete::Completion>,
    /// `@` 递归附件扫描池缓存（root + 一次 `read_dir` 遍历产物）
    ///
    /// 同一工作目录内菜单实时过滤时复用内存池、跳过每键全扫目录树（大仓库下
    /// 主线程 `read_dir` 递归是输入卡顿源）。root 变化或无缓存时重扫。
    at_pool_cache: std::cell::RefCell<Option<(std::path::PathBuf, complete::AtPool)>>,
    /// `input_logical_rows` 的投影缓存（见 [`InputRowsMemo`]）；渲染子模块
    /// 只读 borrow，命中时跳过每帧重投影/折行。
    input_rows_memo: std::cell::RefCell<Option<InputRowsMemo>>,
    /// `@` 目录扫描在途标记：避免同一时刻重复 `spawn_blocking`；
    /// 由 `AppEvent::CompletionPoolReady` 收回时清零
    at_pool_scan_inflight: std::cell::Cell<bool>,
    /// 事件发送端（`run_tui` 建好 channel 后注入）；`None` = 测试/无后台能力，
    /// 补全回退同步扫描，保持原有同步语义
    event_tx: Option<mpsc::UnboundedSender<AppEvent>>,

    // ── 全文搜索 ──
    /// 当前搜索词（None = 未搜索）
    search_query: Option<String>,
    /// 命中的物理行下标（高亮 + n/N 导航）
    search_matches: Vec<usize>,
    /// 当前命中下标
    search_current: usize,
    /// `/find`（无参）交互式搜索 overlay；Some 时占用键盘
    search_overlay: Option<SearchOverlay>,
    /// `Ctrl+R` 反向历史搜索 overlay；Some 时占用键盘
    history_search: Option<HistorySearch>,

    // ── 瞬时状态反馈 ──
    /// 一次性提示（如「已复制 N 字符」）：显示在快捷栏，下次输入即清除。
    /// **不进对话历史**——复制/选区这类 UI 反馈不该污染发给模型的上下文。
    /// 定时到期（[`Self::STATUS_FLASH_TTL`]）后自动隐去，状态栏恢复常驻文字。
    status_flash: Option<String>,
    /// `status_flash` 的到期时刻（None = 非定时提示，或当前无提示）。
    status_flash_expires_at: Option<std::time::Instant>,

    // ── 版本检查 ──
    /// 启动期后台检查发现的最新版本号：底栏最右端常驻提示「重启升级」。
    /// None = 已是最新 / 检查未完成 / 检查失败（静默，不打扰用户）。
    update_notice: Option<String>,
    /// 打开期间周期检查已自动安装（staging 完成）的版本号：底栏常驻提示
    /// 「已装 · 重启可应用」。优先级高于 `update_notice`（装好了就不再提示
    /// 仅「可用」）。`UpdateInstalled` 事件置位，一次安装后常驻到重启。
    update_installed: Option<String>,
    /// 最近一次已提示过的安装失败 (版本, 原因)：同版本同原因的重报不再刷
    /// toast（持续断网时每个周期都失败）；版本或原因变化时重新提示。
    update_install_failure: Option<(String, String)>,

    // ── 任务清单（todo_write）展示快照 ──
    /// 由 core 的 `AgentStreamEvent::TaskSteps` 回灌的只读快照：
    /// `steps` 是有序步骤描述，`current` 是已完成/进行中的步骤数（前 N 项）。
    /// 与 GUI 的 taskSteps、REPL 的任务进度栏同源；**不进 App.messages**，
    /// 仅供 `/todolist`（别名 `/todo`）查阅，查看动作本身不触发任何推理或工具调用。
    task_steps: Vec<String>,
    task_current: usize,

    /// 当前目标条件快照（core `GoalUpdated` 事件 / `/goal set` 本地注册）。
    ///
    /// TUI 每轮重建引擎：宿主显式注册的目标经 `EngineTurnConfig.goal_condition`
    /// 跨轮注入（与 context_snapshot 同一手法）；模型 create_goal 创建的目标
    /// 由 core `restore_goal_condition_from_history` 从历史恢复。这里只存
    /// 展示快照：任务清单弹窗底部目标行（分隔线分开）+ `/goal status`。
    goal_condition: Option<sinocode_core::goal_evaluator::GoalCondition>,
    /// 最近一次 Goal Judge 的逐条达成态（index 为 success_criteria 的 0 基下标）
    goal_evaluations: Vec<sinocode_core::goal_evaluator::JudgeCriterionEval>,

    /// 底部「子代理工作」面板：正在工作的子代理（2026-12-20 用户要求）。
    ///
    /// 每行一个子代理（名字 + 当前动作 + 本批进度 + 已耗时），画在输入框
    /// 与状态栏之间；**空 = 面板收成 0 行、布局与原来完全一致**。
    /// 数据只来自 `SubagentStep`/`SubagentProgress` 两个展示事件，
    /// 不进 `messages`、不影响模型上下文。
    subagents: Vec<SubagentLine>,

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
    /// 隐藏思考块（Ctrl+T 切换）：开启后对话流与实时区不渲染思考内容，
    /// 只保留「思考中」状态行。模型仍照常推理，仅展示层折叠。
    hide_thinking: bool,
    /// 单条思考的展开状态（鼠标点击折叠行）：只在全局折叠时覆盖该条。
    /// 全局展开（Ctrl+T / `/thoughts` 关掉折叠）时无意义，切换全局即清空。
    expanded_thinking: std::collections::HashSet<usize>,

    /// 思考动画帧计数器（每帧递增，用于 spinner 帧选取）
    ///
    /// 生成中且无键盘/应用事件时，主循环仍按 80ms 推进此计数器并强制重绘，
    /// 让「🧠 思考中 ⠋」的 spinner 转起来——否则模型推理期间（尤其
    /// 不发 thinking token 的模型）界面零刷新，用户光标干等误以为卡死。
    animation_frame: u64,
    /// 上次推进动画帧的时刻（用于 80ms 节流）
    animation_clock: std::time::Instant,

    /// 启动徽标动画状态（马赛克→跳→眨眼；空态 3 分钟无输入重播）。
    /// 与 `animation_frame`（思考 spinner）互不干扰：一个在欢迎页、一个在生成中。
    splash: crate::pixel_logo::SplashAnim,

    // ── 本轮运行度量（状态行右侧括号内动态展示）──
    /// 本轮开始时刻；None 表示当前没有进行中的轮次
    turn_started_at: Option<std::time::Instant>,
    /// 本轮已回报的输入 token 累计（usage.prompt_tokens，账单口径）
    turn_prompt_tokens: u64,
    /// 本轮已回报的输出 token 累计（usage.completion_tokens）
    turn_completion_tokens: u64,
    /// 本轮已回报的缓存命中读取 token 累计（usage.cache_read_input_tokens）
    turn_cache_read_tokens: u64,
    /// 本轮已回报的缓存写入 token 累计（usage.cache_creation_input_tokens）
    turn_cache_creation_tokens: u64,
    /// 会话累计缓存命中读取 token（跨轮，Token 面板 / `/status` 用）
    total_cache_read_tokens: u64,
    /// 会话累计缓存写入 token
    total_cache_creation_tokens: u64,
    /// 本轮结束后的定格摘要；新一轮开始时清空
    turn_summary: Option<TurnSummary>,
    /// 本轮已发起的工具调用数（ToolCallStart 累计；新一轮清零）
    turn_tool_calls: u32,
    /// 本轮失败的工具调用数（ToolCallResult success=false 累计；新一轮清零）
    turn_tool_failures: u32,
    /// 本轮写入/编辑过的文件与增删行数（write/edit 类工具成功结果，按路径去重；
    /// 新一轮清零）。与 REPL 共用 `turn_metrics::TurnFileChanges` 口径，
    /// 对齐 GUI 总结卡片「文件变动条」的精简版。
    turn_files: crate::turn_metrics::TurnFileChanges,
    /// 本轮是否收到过 todo_write 快照（TaskSteps 事件）
    ///
    /// `task_steps` 跨轮保留，只能反映「当前清单」。若不区分本轮有没有动过
    /// 清单，历史任务的待办进度会挂到之后每一轮的完成摘要上（假进度）。
    turn_saw_task_steps: bool,
    /// 在飞的后台异步任务 call_id（`AsyncToolDispatched` 入、`ToolCallResult`
    /// 回填出）。非空时本轮不收尾、状态显示「等待子代理返回结果」（与 REPL
    /// 的「[⏳ 已转入后台]…完成后自动回填结果」同口径）。
    async_inflight: Vec<String>,

    /// `/resume`（无参）会话选择器：Some 时按键被选择器拦截，回车载入/ Esc 取消
    session_picker: Option<SessionPicker>,

    /// `/tree` 全屏会话树浏览器（对标 Pi tree-selector.ts）：type-to-search、
    /// 树形缩进/展开、光标保持。Some 时按键被它拦截。
    session_tree: Option<session_tree::SessionTreeBrowser>,

    /// `/model`（无参）模型选择器：Some 时按键被拦截，↑↓/数字/Enter 切换
    model_picker: Option<ModelPicker>,

    /// `/fork`（无参）用户消息选择器：Some 时按键被拦截，Enter 选中消息处派生
    fork_picker: Option<ForkPicker>,

    /// `/tasks`（别名 `/task` `/todos`）与 `/todolist` 的只读清单弹窗：
    /// Some 时按键全部归它（Esc/Ctrl+C 关闭、↑↓ 滚动），不写会话历史
    task_overlay: Option<TaskOverlay>,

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
    /// 模型路由器（引擎归一 B4：每轮 fork 一份交给 build_engine，获得 failover）
    router: sinocode_models::router::ModelRouter,
    /// Hook 管理器（引擎归一 B4：build_engine 强制注入，Gate deny/modify 生效）
    hook_manager: Arc<tokio::sync::RwLock<sinocode_plugins::hooks::HookManager>>,
    /// 子代理管理器（引擎归一 B4：run_subagents_parallel 由 core 派发）
    subagent_manager: Option<Arc<sinocode_core::subagent::SubagentManager>>,
    /// 定时任务调度器（用户级持久化，`/schedule` `/loop` 与模型 schedule_* 工具共用）
    ///
    /// `run_tui` 装配 `TaskScheduler::load_user()`；后台 watcher（`SchedulerRunner::start_dynamic`）
    /// 到点把任务载荷投递进 follow-up 队列（忙时排队、闲时执行），引擎注入让模型工具在 TUI 生效。
    /// 测试构造（`test_app`）默认 None，行为与「未装配调度器」一致。
    scheduler: Option<sinocode_core::scheduler::SharedTaskScheduler>,
    /// Skills 元数据（引擎归一 B4：交给 core 注入系统提示）
    skills_metadata: String,
    /// 插件运行时（DSH 兼容层：`dsh plugin add` 安装后热重载用，与 REPL
    /// `ReplSession.plugin_runtime` 同一个 Arc）。`run_tui` 装配；测试构造
    /// （`test_app`）默认 None，此时 dsh 安装降级为「落盘 + 提示重启生效」。
    plugin_runtime: Option<Arc<tokio::sync::RwLock<sinocode_plugins::PluginRuntime>>>,
    /// 当前轮次的取消令牌（替代 JoinHandle::abort()，见 stop_generation）
    engine_cancel: Option<tokio_util::sync::CancellationToken>,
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

/// 运行态 spinner 的 braille 帧（TUI 思考行与底部子代理面板共用同一份）。
///
/// 与 `spinner.rs`（REPL 的独立线程指示器）同源帧序；那边是私有常量，
/// TUI 侧统一引用这一份，避免两处各写一套后帧序分叉。
pub(super) const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone)]
pub struct ToolCallStatus {
    /// 模型给这次调用的标识（`ToolCall.id`）。引擎归一 B4 后由 core/provider
    /// 原样给出（旧手写循环曾重写为 `t{iteration}:{idx}`），卡片按它聚合。
    pub call_id: String,
    /// 发起本次调用的 assistant 消息在**展示消息序列**中的下标——渲染挂靠键。
    ///
    /// 展示序列 = `archived_messages` + `messages` 里只数 user/assistant
    /// （`App::display_messages` 口径）：tool 行与压缩摘要 system 不占位，
    /// 压缩归档追加在前缀也不移动保留段，所以这个下标不随同步/压缩漂移。
    /// 不用消息里的 `tool_calls[].id` 对齐：App 侧 StreamDone 组装消息与
    /// 引擎发出的 ToolCallStart 是两个时刻，靠 id 会吃两侧不同源的问题。
    pub msg_index: usize,
    /// 工具名称
    pub name: String,
    /// 工具参数（截断显示）
    pub args_summary: String,
    /// 模型生成的一句话调用目的（参数里的 `intent`）。
    ///
    /// 后端给所有工具（含 MCP）的参数 schema 注入了 `intent` 必填字段，
    /// 这里直接取自参数；流式预览阶段从半截 JSON 里先捞已写出的部分。
    /// 为空表示该调用没带 intent（旧会话 / 外部调用），卡片不额外占行。
    pub intent: String,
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
    /// 后台任务（并行子代理批次等）在飞，等待结果回填
    ///
    /// 与 `ToolCalling`（同步执行中）区分：派发占位已到、真实结果未回，
    /// 此时定格「已完成」会误导用户以为本轮结束（2026-12-05 用户反馈）。
    WaitingAsync,
}

/// 一轮运行结束后的定格度量（耗时 / 用量 / 结束原因 / 本轮做了什么）
///
/// 2026-11-16 用户反馈「完成任务的总结不到位、不全面」：原来的摘要只有
/// 耗时 + token，看不出这一轮究竟干了多少活。这里补齐本轮的工具调用数、
/// 失败数、写入文件数（含增删行数）与待办进度，由 [`chat_doc::summary_rows`]
/// 渲染成主行 + 明细行两段。字段全部是 Copy 的原始值，便于 `TurnSummary`
/// 保持 Copy。
#[derive(Debug, Clone, Copy)]
pub(super) struct TurnSummary {
    pub elapsed: std::time::Duration,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// 本轮缓存命中读取的输入 token（0 = provider 未上报缓存）
    pub cache_read_tokens: u64,
    /// 结束文案（已完成/已停止/已出错）
    pub label: &'static str,
    /// 成功路径着色用
    pub ok: bool,
    /// 本轮发起的工具调用数
    pub tool_calls: u32,
    /// 本轮失败的工具调用数
    pub tool_failures: u32,
    /// 本轮写入/编辑过的文件数（按路径去重）
    pub files_changed: u32,
    /// 本轮新增行数累计（结果统计行；旧结果按 diff 段计数兜底）
    pub lines_added: u32,
    /// 本轮删除行数累计
    pub lines_removed: u32,
    /// 待办清单已完成步数（本轮没有 todo 清单时为 0）
    pub task_done: u32,
    /// 待办清单总步数（0 表示本轮无清单）
    pub task_total: u32,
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
///
/// 对标 Pi `session-selector.ts` 的三项常用能力（此前只有纯列表）：
/// - **type-to-search**：可打印字符进查询串，按标题/ID/模型过滤；Esc 先清查询、
///   再按一次才关闭；
/// - **Ctrl+R 重命名**：内联输入新标题并立即落盘（当前会话同步窗口标题）；
/// - **Ctrl+D 删除**：内联确认（y/回车确认，n/Esc 取消），删完留在选择器里。
#[derive(Debug, Clone)]
struct SessionPicker {
    /// 全部会话（按 `updated_at` 降序，第 0 条即最近）
    sessions: Vec<sinocode_core::session_store::SessionMetadata>,
    /// 过滤后的可见会话（查询串为空时与 `sessions` 同序同长）
    visible: Vec<sinocode_core::session_store::SessionMetadata>,
    /// 光标下标（指向 `visible`）
    cursor: usize,
    /// 累积输入的数字（1 起）；按数字键即跳选，↑/↓/重置时清空
    num: u32,
    /// type-to-search 查询串（大小写不敏感，匹配标题/ID/模型）
    query: String,
    /// 内联输入态：重命名新标题 / 删除确认
    prompt: Option<SessionPickerPrompt>,
}

/// 会话选择器的内联输入态
#[derive(Debug, Clone, PartialEq, Eq)]
enum SessionPickerPrompt {
    /// 重命名：输入缓冲（回车提交、Esc 取消）
    Rename(String),
    /// 删除确认：待删除会话 ID
    ConfirmDelete(String),
}

impl SessionPicker {
    fn new(sessions: Vec<sinocode_core::session_store::SessionMetadata>) -> Self {
        let visible = sessions.clone();
        Self {
            sessions,
            visible,
            cursor: 0,
            num: 0,
            query: String::new(),
            prompt: None,
        }
    }

    /// 按查询串重建 `visible`，并尽量把光标停在原来那条会话上
    fn rebuild_visible(&mut self) {
        let previous = self.visible.get(self.cursor).map(|m| m.id.clone());
        let query = self.query.trim().to_lowercase();
        self.visible = if query.is_empty() {
            self.sessions.clone()
        } else {
            self.sessions
                .iter()
                .filter(|m| {
                    m.title
                        .as_deref()
                        .is_some_and(|t| t.to_lowercase().contains(&query))
                        || m.id.to_lowercase().contains(&query)
                        || m.model.to_lowercase().contains(&query)
                })
                .cloned()
                .collect()
        };
        self.cursor = previous
            .and_then(|id| self.visible.iter().position(|m| m.id == id))
            .unwrap_or(0)
            .min(self.visible.len().saturating_sub(1));
    }

    fn selected(&self) -> Option<&sinocode_core::session_store::SessionMetadata> {
        self.visible.get(self.cursor)
    }

    /// 把某条会话从列表里移除（删除成功后保持选择器打开）
    fn remove_session(&mut self, id: &str) {
        self.sessions.retain(|m| m.id != id);
        self.rebuild_visible();
    }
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

/// `Ctrl+R` 反向历史搜索（编辑态内联浮层，readline 风格）
///
/// 输入过滤 `App.history`（最新在前）；↑↓（或再按 Ctrl+R / Ctrl+S）切换命中，
/// Enter 填入输入框，Esc 还原进入搜索前的草稿。
#[derive(Debug, Clone)]
struct HistorySearch {
    /// 查询串（大小写不敏感子串）
    query: String,
    /// 命中的 `App.history` 下标（倒序：最新优先）
    matches: Vec<usize>,
    /// 当前选中（`matches` 下标）
    cursor: usize,
    /// 进入搜索前的输入与光标（Esc 取消时还原）
    saved_input: String,
    saved_cursor: usize,
}

/// 按查询串从新到旧过滤输入历史，返回 `history` 下标
fn history_matches(history: &[String], query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    history
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, entry)| q.is_empty() || entry.to_lowercase().contains(&q))
        .map(|(i, _)| i)
        .collect()
}

/// `/tasks`（别名 `/task` `/todos`）与 `/todolist`（别名 `/todo`）共用的
/// 任务清单只读弹窗（对标 Pi `examples/extensions/todo.ts` 的 `TodoListComponent`）。
///
/// **零副作用**：打开/关闭都不写 `App.messages`、不构造提示词、不调用
/// `submit_message`——查看清单不会排队一条消息、不惊动正在跑的推理任务。
/// `Some` 时占用键盘：Esc/Ctrl+C 关闭，↑↓/PgUp/PgDn 移动光标滚动长清单。
#[derive(Debug, Clone)]
struct TaskOverlay {
    /// 当前聚焦的步骤下标（只用于把该项滚进视口并加底色，不触发任何动作）
    cursor: usize,
}

/// `/model`（无参）模型选择器（Claude Code 同款交互）：↑↓/数字/Enter 切换
///
/// 对标 Pi `model-selector.ts` 的搜索：直接输入即可按模型名/提供商模糊过滤，
/// 光标落在过滤后的第一项；Esc 先清查询再关闭（分层退出）。
#[derive(Debug, Clone)]
struct ModelPicker {
    /// 候选模型名（各 provider 声明顺序，provider 名排序）
    models: Vec<String>,
    /// 与 `models` 一一对应的提供商注册名（支持跨 provider 选择）
    providers: Vec<String>,
    /// 当前模型的规范化限定名 `provider/model`（列表内标记 ✔）
    current: String,
    /// 过滤后的可见下标（指向 `models`/`providers`）；查询为空时即 `0..len`
    visible: Vec<usize>,
    /// 搜索查询串（大小写不敏感，匹配模型名与提供商名）
    query: String,
    /// 光标下标（指向 `visible`）
    cursor: usize,
    /// 累积输入的数字（1 起）；按数字键即跳选，↑/↓/重置时清空
    num: u32,
}

impl ModelPicker {
    fn new(models: Vec<String>, providers: Vec<String>, current: String) -> Self {
        let cursor = models
            .iter()
            .enumerate()
            .position(|(i, m)| qualified_name(&providers[i], m) == current)
            .unwrap_or(0);
        let visible = (0..models.len()).collect();
        Self {
            models,
            providers,
            current,
            visible,
            query: String::new(),
            cursor,
            num: 0,
        }
    }

    /// 按查询串重建可见下标，并把光标停在原来的模型上（找不到则回到首项）
    fn rebuild_visible(&mut self) {
        let previous = self.visible.get(self.cursor).copied();
        let query = self.query.trim().to_lowercase();
        self.visible = if query.is_empty() {
            (0..self.models.len()).collect()
        } else {
            (0..self.models.len())
                .filter(|&i| {
                    let model = self.models[i].to_lowercase();
                    let provider = self.providers[i].to_lowercase();
                    // 子序列匹配（`dsp` 能命中 `deepseek-v4-pro`），与补全同口径
                    complete::fuzzy_match(&model, &query)
                        || complete::fuzzy_match(&provider, &query)
                        || complete::fuzzy_match(&format!("{provider}/{model}"), &query)
                })
                .collect()
        };
        self.cursor = previous
            .and_then(|idx| self.visible.iter().position(|&v| v == idx))
            .unwrap_or(0)
            .min(self.visible.len().saturating_sub(1));
    }

    /// 光标处模型在 `models`/`providers` 里的真实下标
    fn selected_index(&self) -> Option<usize> {
        self.visible.get(self.cursor).copied()
    }
}

/// `provider/model` 规范化名（模型自带该前缀时不重复添加）
fn qualified_name(provider: &str, model: &str) -> String {
    if provider.is_empty() || model.starts_with(&format!("{provider}/")) {
        model.to_string()
    } else {
        format!("{provider}/{model}")
    }
}

/// `/fork`（无参）的用户消息选择器（对标 Pi `user-message-selector.ts`）
///
/// 列出当前会话里的用户消息（排除注入/本端通知），回车从该消息**之前**派生
/// 新会话，并把该消息正文填入输入框供修改重发（Pi 的 `/fork` `position: "before"`）。
#[derive(Debug, Clone)]
struct ForkPicker {
    /// (self.messages 下标, 单行预览)
    entries: Vec<(usize, String)>,
    /// 选中下标（默认最后一条 = 最近一条用户消息）
    cursor: usize,
}

/// `/fork` 派生新会话所需的快照（与 `App` 解耦，便于异步任务持有）
#[derive(Debug, Clone)]
pub(crate) struct ForkSnapshot {
    pub messages: Vec<ChatMessage>,
    pub parent_session_id: Option<String>,
    pub title: Option<String>,
    pub model: String,
    pub project_root: String,
    pub context_snapshot: Option<sinocode_core::context::ContextSnapshot>,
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

/// 本端展示通知的行前缀（`push_notice` 唯一来源）
const LOCAL_NOTICE_PREFIX: &str = "[系统] ";

/// 本端推理错误行的前缀（`InferenceError` 直接入列时用）
const LOCAL_ERROR_PREFIX: &str = "[错误] ";

/// 用户 Esc 停止本轮时插入的本端状态行（core 不会把它写进权威历史）
const LOCAL_STOP_TEXT: &str = "[本轮推理已被用户停止]";

/// 是否为本端展示专用消息（`push_notice` 通知 / 推理错误行）。
///
/// 这类 assistant 消息只活在 TUI 的 `messages` 里供本端渲染，权威历史
/// （`MessagesSynced` 整体替换的那份）里没有它们。一旦计入展示下标，
/// 同步替换后编号整体变小，此前创建的卡片 `msg_index` 偏大，会挂到**后面**
/// 的消息下——实测 2026-12-12（gifts_new 会话）：一轮内的 `[系统]` 警告之后
/// 创建的 edit_file 卡片，最终落在末尾 `<summary-start>` 总结消息下方，
/// 总结里凭空出现一次带 diff 的编辑调用。
///
/// 因此展示下标（以及 `/resume` 重建卡片时的编号）必须跳过这类消息；渲染
/// 层仍照常画它们，只是不推进编号。带 `tool_calls` 的 assistant 一律不算
/// ——模型自己以 `[系统]` 开头的回复不能被误吞。
pub(super) fn is_local_display_message(m: &ChatMessage) -> bool {
    if m.role != "assistant" || m.tool_calls.is_some() {
        return false;
    }
    let text = m.content.as_text();
    let t = text.trim_start();
    t.starts_with(LOCAL_NOTICE_PREFIX) || t.starts_with(LOCAL_ERROR_PREFIX) || t == LOCAL_STOP_TEXT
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
        // 引擎归一 B4：即使脱离 run_tui 装配（单元测试），也要有一个带
        // provider 的最小路由器，否则 core 的 route() 找不到 provider 会让
        // 整轮推理失败。run_tui 会用完整的 config.create_router 覆盖。
        let mut router = sinocode_models::router::ModelRouter::new();
        router.add_provider("tui".to_string(), provider.clone(), None);
        router.set_default_provider("tui".to_string());
        router.set_user_override(Some(model_name.clone()));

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
            pending_archived: Vec::new(),
            local_commands: Vec::new(),
            local_command_inflight: false,
            compaction_notices: Vec::new(),
            sig_memo: RefCell::new(MsgSigMemo::default()),
            // 引擎归一 B4：缓存路由键由 core `AgentLoop::prompt_cache_key()`
            // 按 session_id 生成（同会话稳定），不再由 TUI 自己生成。
            system_prompt: None,
            current_output: String::new(),
            current_thinking: String::new(),
            is_generating: false,
            reply_in_flight: false,
            inference_task: None,
            pending_approval: None,
            follow_ups: Arc::new(Mutex::new(VecDeque::new())),
            interject_armed: false,
            interjections: Vec::new(),
            kill_ring: tui_edit::KillRing::default(),
            last_kill: false,
            last_yank: None,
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
            pending_auto_title: None,
            auto_title_inflight: false,
            compact_inflight: false,
            compaction_inflight: false,
            plan_mode,
            side_panel: SidePanel::Hidden,
            session_id: None,
            context_snapshot: None,
            context_snapshot_store: std::sync::Arc::new(tokio::sync::RwLock::new(None)),
            checkpoint_callback: None,
            continuation_candidate: None,
            pending_continuation: None,
            task_consume: None,
            task_rx: None,
            task_host: None,
            current_task_id: None,
            scroll_offset: 0,
            follow_bottom: true,
            sticky_prompt: false,
            chat_viewport: 0,
            chat_inner: None,
            jump_hint: None,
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
            session_persist: true,
            draft_path: input_draft::input_draft_path(),
            draft_flushed_at: std::time::Instant::now(),
            draft_saved_text: String::new(),
            completion: None,
            at_pool_cache: std::cell::RefCell::new(None),
            input_rows_memo: std::cell::RefCell::new(None),
            at_pool_scan_inflight: std::cell::Cell::new(false),
            event_tx: None,
            search_query: None,
            search_matches: Vec::new(),
            search_current: 0,
            search_overlay: None,
            history_search: None,
            status_flash: None,
            status_flash_expires_at: None,
            update_notice: None,
            update_installed: None,
            update_install_failure: None,
            task_steps: Vec::new(),
            task_current: 0,
            goal_condition: None,
            goal_evaluations: Vec::new(),
            subagents: Vec::new(),
            last_osc_state: None,
            diff_full: false,
            hide_thinking: false,
            expanded_thinking: std::collections::HashSet::new(),
            animation_frame: 0,
            animation_clock: std::time::Instant::now(),
            splash: crate::pixel_logo::SplashAnim::new(std::time::Instant::now()),
            turn_started_at: None,
            turn_prompt_tokens: 0,
            turn_completion_tokens: 0,
            turn_cache_read_tokens: 0,
            turn_cache_creation_tokens: 0,
            total_cache_read_tokens: 0,
            total_cache_creation_tokens: 0,
            turn_summary: None,
            turn_tool_calls: 0,
            turn_tool_failures: 0,
            turn_files: crate::turn_metrics::TurnFileChanges::default(),
            turn_saw_task_steps: false,
            async_inflight: Vec::new(),
            session_picker: None,
            session_tree: None,
            model_picker: None,
            fork_picker: None,
            task_overlay: None,
            keymap: keymap::Keymap::default_map(),
            chat_cache: ChatCache {
                key: ChatCacheKey {
                    messages: (0, 0, None),
                    compaction_notices: 0,
                    cards: (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
                    preview: (0, 0, 0, 0),
                    expanded: (0, 0),
                    focused: None,
                    thinking_len: 0,
                    output_len: 0,
                    is_generating: false,
                    compact_inflight: false,
                    compaction_inflight: false,
                    status: AppStatus::Idle,
                    turn_summary: None,
                    queued: (0, 0),
                    interjections: (0, 0, 0),
                    local_commands: (0, 0),
                    theme_light: false,
                    // 与 App 自身的初始态同源（上方字段初始化处）：并发会话
                    // 为 Ctrl+O diff 全量开关与思考动画帧补的键位维度
                    diff_full: false,
                    hide_thinking: false,
                    expanded_thinking: Vec::new(),
                    animation_frame: 0,
                    width: 0,
                },
                doc: chat_doc::ChatDocument {
                    rows: Vec::new(),
                    card_rows: Vec::new(),
                    prompt_rows: Vec::new(),
                    thinking_rows: Vec::new(),
                },
                archived: chat_doc::ChatDocument {
                    rows: Vec::new(),
                    card_rows: Vec::new(),
                    prompt_rows: Vec::new(),
                    thinking_rows: Vec::new(),
                },
                archived_key: (0, 0, 0, false, false, 0, Vec::new()),
                archived_count: 0,
                live_history: chat_doc::ChatDocument {
                    rows: Vec::new(),
                    card_rows: Vec::new(),
                    prompt_rows: Vec::new(),
                    thinking_rows: Vec::new(),
                },
                live_history_key: LiveHistoryKey::default(),
            },
            provider,
            executor,
            tools,
            max_tool_iterations: 50,
            // 引擎归一 B4：默认空值，`run_tui` 装配后覆盖；单元测试不依赖引擎
            // 时保持零成本（test_app() 无需新增参数）。
            router,
            hook_manager: Arc::new(tokio::sync::RwLock::new(
                sinocode_plugins::hooks::HookManager::new(),
            )),
            subagent_manager: None,
            // 引擎归一 B4：默认未装配调度器，`run_tui` 用 `TaskScheduler::load_user()` 覆盖；
            // 单元测试不依赖定时任务时保持零成本。
            scheduler: None,
            skills_metadata: String::new(),
            // DSH 兼容层：默认未装配，`run_tui` 用与 REPL 同源的 PluginRuntime 覆盖
            plugin_runtime: None,
            engine_cancel: None,
            quit_requested: false,
        }
    }

    /// 底栏瞬时提示的最长展示时长：到期自动隐去，恢复原状态栏文字。
    const STATUS_FLASH_TTL: std::time::Duration = std::time::Duration::from_secs(10);

    /// 设置底栏瞬时提示，并记录 10 秒到期时刻。
    fn set_status_flash(&mut self, text: impl Into<String>) {
        self.status_flash = Some(text.into());
        self.status_flash_expires_at = Some(std::time::Instant::now() + Self::STATUS_FLASH_TTL);
    }

    /// 立即清除底栏瞬时提示（如任意按键打断）
    fn clear_status_flash(&mut self) {
        self.status_flash = None;
        self.status_flash_expires_at = None;
    }

    /// 到期清除底栏瞬时提示；返回是否发生变化（主循环据此置脏重绘）。
    fn expire_status_flash(&mut self, now: std::time::Instant) -> bool {
        if self.status_flash.is_none() {
            self.status_flash_expires_at = None;
            return false;
        }
        let Some(deadline) = self.status_flash_expires_at else {
            return false;
        };
        if now < deadline {
            return false;
        }
        self.status_flash = None;
        self.status_flash_expires_at = None;
        true
    }

    /// 距离底栏瞬时提示到期还剩多久（主循环用它压缩 poll 超时，保证准时恢复状态栏）。
    fn status_flash_timeout(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.status_flash.as_ref()?;
        self.status_flash_expires_at
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    /// 向对话区插入一条本地系统通知
    ///
    /// TUI 的对话区只渲染 user/assistant 两种角色，这里以带 `[系统]` 前缀的
    /// assistant 消息作为最低开销的本地回显通道；短文本随历史进入下一轮
    /// 上下文，模型也能看到此前命令的执行结果。
    ///
    /// 这类消息**只属于本端展示**（见 [`is_local_display_message`]）：权威历史
    /// 里没有它们，因此不得占用展示下标。
    fn push_notice(&mut self, text: &str) {
        self.messages
            .push(ChatMessage::assistant(format!("[系统] {}", text)));
        self.follow_to_bottom();
    }

    /// 对话区可显示的消息迭代器：压缩归档在前，权威历史在后
    ///
    /// 只放 user/assistant：tool 结果由工具卡片承担，system（含压缩摘要）
    /// 不进对话区；引擎注入的 user 消息（守卫提示/自动续跑/分支摘要等，
    /// 见 [`sinocode_core::agent::is_agent_injected_user_message`]）与本端通知
    /// 同样不进——它们在权威历史里不存在，若计入展示下标，MessagesSynced
    /// 整体替换后所有卡片的 `msg_index` 都会漂移，历史区成片显示
    /// 「工具调用准备中…」（实测 2026-11-16）。工具卡片的 `msg_index` 与这里
    /// enumerate 出的下标同源，因此归档前缀追加在 `messages` 之前不会移动
    /// 保留段的卡片位置。
    fn display_messages(&self) -> impl Iterator<Item = &ChatMessage> {
        self.archived_messages
            .iter()
            .chain(self.messages.iter())
            .filter(|m| {
                matches!(m.role.as_str(), "user" | "assistant")
                    && !sinocode_core::agent::is_agent_injected_user_message(m)
                    && !is_local_display_message(m)
            })
    }

    /// 展示用消息条数（`ToolCallStart` 给卡片算挂靠下标）
    fn display_message_count(&self) -> usize {
        self.display_messages().count()
    }

    /// 对话区是否处于空态欢迎页——与 `render::render_chat_area` 里画欢迎页的
    /// 判定同源（零物理行 / 无归档 / 非生成中 / 无流式输出与思考）。
    /// 徽标的空闲重播只在此时发生，避免任务中离开 3 分钟后动画凭空出现。
    fn is_welcome_state(&self) -> bool {
        self.display_message_count() == 0
            && self.archived_messages.is_empty()
            && !self.is_generating
            && self.current_output.is_empty()
            && self.current_thinking.is_empty()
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

    /// DSH 插件命令（`dsh plugin ...`）：与斜杠命令同一套「后台 + 事件回灌」形状。
    ///
    /// Usage/MissingSource/Unsupported 是纯文案，直接本地回显（不触网）；
    /// `add` 的安装（git clone / npm registry，可能几十秒）与热重载放进
    /// tokio 任务，绝不阻塞 UI 线程。热重载完全复用 REPL `/plugin install`
    /// 的步骤（`slash::reload_plugin_runtime`：SessionStop → 重建运行时 →
    /// register_sdk_extension_tools + Skills 元数据 + HookManager 换句柄 →
    /// SessionStart），完成后经 `DshRuntimeReloaded` 把新句柄换进 App，
    /// 下一轮 build_engine 即拿到新装技能——装完立即可用，不是只落盘。
    fn run_dsh_command(
        &mut self,
        cmd: sinocode_plugins::DshCommand,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) {
        if let Some(reply) = crate::slash::dsh_non_install_reply(&cmd) {
            self.push_notice(&reply);
            return;
        }
        let sinocode_plugins::DshCommand::Add { profile, source } = cmd else {
            return;
        };
        let Some(runtime) = self.plugin_runtime.clone() else {
            // 未装配运行时（测试构造）：无法热重载，如实降级为只落盘。
            let tx = tx.clone();
            let project_root = self.project_dir.clone();
            tokio::spawn(async move {
                let text = match sinocode_plugins::install_dsh_source(
                    &source,
                    "user",
                    Some(&project_root),
                )
                .await
                {
                    Ok(entry) => format!(
                        "✓ 已安装: {} → {}（未装配插件运行时，重启后生效）",
                        entry.name,
                        entry.path.display()
                    ),
                    Err(e) => format!("[错误] 安装失败: {e}"),
                };
                let _ = tx.send(AppEvent::CommandNotice(text));
            });
            return;
        };
        let project_root = self.project_dir.clone();
        let executor = self.executor.clone();
        let session_id = self.session_id.clone();
        let tx = tx.clone();
        self.push_notice(&format!("正在安装 {source} …（后台执行，不阻塞界面）"));
        tokio::spawn(async move {
            use sinocode_plugins::hooks::{HookContext, HookEvent};
            let entry =
                match sinocode_plugins::install_dsh_source(&source, "user", Some(&project_root))
                    .await
                {
                    Ok(entry) => entry,
                    Err(e) => {
                        let _ = tx.send(AppEvent::CommandNotice(format!("[错误] 安装失败: {e}")));
                        return;
                    }
                };

            // ── 热重载：与 slash/plugin.rs `reload_plugin_runtime` 同一套步骤 ──
            // TUI 没有 ReplSession/AgentLoop（引擎每轮由 build_engine 重建），
            // 因此 Skills 元数据与 HookManager 句柄经事件回投换进 App。
            let trusted = sinocode_core::is_workspace_trusted(&project_root);
            let lifecycle_ctx = |event: HookEvent| {
                let mut ctx = HookContext::new(event).with_user_input("reason=reload");
                if let Some(sid) = session_id.as_deref() {
                    ctx = ctx.with_session_id(sid.to_string());
                }
                ctx
            };
            let reload: anyhow::Result<(
                String,
                Arc<tokio::sync::RwLock<sinocode_plugins::hooks::HookManager>>,
            )> = async {
                // 1) 旧运行时：先给扩展一次清理机会（SessionStop）
                {
                    let old = runtime.read().await;
                    let _ = old
                        .execute_hooks(
                            HookEvent::SessionStop,
                            &lifecycle_ctx(HookEvent::SessionStop),
                        )
                        .await;
                }
                // 2) 重建运行时
                let new_runtime = sinocode_plugins::PluginRuntime::new(project_root, trusted)
                    .await
                    .map_err(|e| anyhow::anyhow!("重新加载插件运行时失败: {}", e))?;
                {
                    let mut guard = runtime.write().await;
                    *guard = new_runtime;
                }
                let guard = runtime.read().await;
                // 3) 重新接线 ext_<id>_ 工具（registry 是活的，下一轮引擎直接可用）
                let wiring = guard.register_sdk_extension_tools(executor.registry());
                for (id, name, reason) in &wiring.failures {
                    tracing::warn!("热重载：扩展 '{id}' 工具 '{name}' 注册失败: {reason}");
                }
                // 4) Skills 元数据 + HookManager 句柄回投给 App
                let skills = if guard.list_skill_metadata().is_empty() {
                    String::new()
                } else {
                    guard.skill_metadata_summary()
                };
                let hooks = guard.hook_manager().clone();
                // 5) 新运行时：允许扩展重建进程内状态（SessionStart）
                let _ = guard
                    .execute_hooks(
                        HookEvent::SessionStart,
                        &lifecycle_ctx(HookEvent::SessionStart),
                    )
                    .await;
                Ok((skills, hooks))
            }
            .await;

            match reload {
                Ok((skills_metadata, hook_manager)) => {
                    let ok: anyhow::Result<()> = Ok(());
                    let _ = tx.send(AppEvent::DshRuntimeReloaded {
                        notice: crate::slash::dsh_install_reply(&entry, profile.as_deref(), &ok),
                        skills_metadata,
                        hook_manager,
                    });
                }
                Err(e) => {
                    let err: anyhow::Result<()> = Err(e);
                    let _ = tx.send(AppEvent::CommandNotice(crate::slash::dsh_install_reply(
                        &entry,
                        profile.as_deref(),
                        &err,
                    )));
                }
            }
        });
    }

    /// 执行用户直连命令（`!` / `!!`），结果只落本端展示与（可选）模型上下文
    ///
    /// 同步等待在独立任务里跑（`spawn_local` 不行，这里用 `tokio::spawn` +
    /// 事件回送）：命令可能跑几十秒，阻塞主线程会让 TUI 卡死、Ctrl+C 无效。
    /// 因此走与斜杠命令同一套「后台 + 事件回灌」的形状，不新造一套生命周期。
    ///
    /// 审批：用户亲手敲下的命令即视为授权，临时置 `skip_approval` 并立即还原。
    /// 安全面不降级——执行层仍先做危险命令硬拦截与白名单/路径检查（见
    /// `local_command` 模块头注释）。
    fn run_bang_command(
        &mut self,
        cmd: local_command::LocalCommand,
        tx: mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        // 生成中不允许直连执行：本端命令会与后台轮次抢同一份输出/终端，
        // 且 `!!` 的「不进上下文」在轮次中途没有可靠的插入点。与 Pi 同口径
        // （它是「已有 bash 在跑就先提示取消」），这里更严格地要求先结束本轮。
        if self.is_generating {
            self.push_notice(
                "正在推理中，无法执行本地命令（`!` / `!!`）。请等本轮结束，或按 Esc 中断后再试。",
            );
            return false;
        }
        // Plan 模式只读：`!` 的语义是「动手」，与只读契约冲突，直接拒绝而不是
        // 悄悄执行（否则 Plan 模式形同虚设）。
        if self.plan_mode {
            self.push_notice("Plan 模式（只读）下不执行本地命令。按 Ctrl+P 退出 Plan 模式后再试。");
            return false;
        }
        if self.local_command_inflight {
            self.push_notice("已有本地命令正在执行，请等它结束再试。");
            return false;
        }
        self.local_command_inflight = true;

        let executor = self.executor.clone();
        let command = cmd.command.clone();
        let exclude = cmd.exclude_from_context;
        let session = cmd.session.clone();

        // 命令头先入对话流（与 Pi 同款：先看到 `$ cmd`，输出随后补上）
        self.local_commands.push(local_command::LocalCommandRecord {
            command: command.clone(),
            exclude_from_context: exclude,
            success: true,
            exit_code: None,
            output: String::new(),
            truncated: false,
            duration_ms: 0,
        });
        self.follow_to_bottom();

        tokio::spawn(async move {
            // 用户亲手敲下的命令即视为授权：用执行器现成的「本次允许」守卫，
            // 它同时处理工具级（runtime_overrides）与命令级
            // （session_allowed_commands）两道门，drop 时自动撤销——不能改成
            // 直接置 `skip_approval`，那会在会话里长期放宽后续模型调用的审批。
            // 危险命令硬拦截与沙箱/路径检查都在执行层，仍在守卫之外生效。
            let _grant = executor.approve_once("run_command", Some(&command));
            let result = if let Some(session_name) = session {
                // 持久终端：!@name / !!@name 在同一 shell 会话里执行，cwd/env 保持。
                // 复用执行器的 PTY 会话表；`!!` 的上下文排除由 exclude 在收尾处处理。
                let terminals = Arc::clone(executor.terminals());
                let cwd = executor.context().working_dir.clone();
                let owner = local_command::TERMINAL_USER_OWNER.to_string();
                let line = format!("{command}\n");
                tokio::task::spawn_blocking(move || {
                    let mut registry = terminals.lock().unwrap_or_else(|e| e.into_inner());
                    let id = registry
                        .list(&owner)
                        .into_iter()
                        .find(|s| s.name.as_deref() == Some(session_name.as_str()))
                        .map(|s| s.id)
                        .or_else(|| {
                            registry
                                .open(&owner, Some(session_name.clone()), &cwd, None, 24, 80)
                                .ok()
                                .map(|info| info.id)
                        });
                    let Some(id) = id else {
                        return sinocode_tools::types::ToolExecutionResult::failure(
                            "terminal_send",
                            format!("无法打开终端会话 {session_name}"),
                        );
                    };
                    match registry.send(&owner, &id, &line, 800) {
                        Ok((text, truncated)) => {
                            let mut result = sinocode_tools::types::ToolExecutionResult::success(
                                "terminal_send",
                                text,
                            );
                            if truncated {
                                result.error = Some("输出缓冲已淘汰部分旧内容".to_string());
                            }
                            result
                        }
                        Err(e) => {
                            sinocode_tools::types::ToolExecutionResult::failure("terminal_send", e)
                        }
                    }
                })
                .await
                .map_err(|e| sinocode_tools::error::ToolError::Internal(e.to_string()))
            } else {
                executor
                    .execute("run_command", &serde_json::json!({ "command": command }))
                    .await
            };
            let _ = tx.send(AppEvent::LocalCommandFinished {
                exclude_from_context: exclude,
                result: Box::new(result),
            });
        });
        true
    }

    /// 收尾一条本地命令：补全执行记录，并决定是否写入模型上下文
    ///
    /// 记录对象在提交时已入 `local_commands`（先显示 `$ cmd` 占位行），
    /// 这里按 `run_command` 的真实结果**原地更新末条**，而不是再 push 一条——
    /// 否则对话区会出现「命令头 + 命令头+输出」两条。
    fn finish_local_command(
        &mut self,
        exclude_from_context: bool,
        result: &sinocode_tools::error::ToolResult<sinocode_tools::types::ToolExecutionResult>,
    ) {
        self.local_command_inflight = false;
        let Some(record) = self.local_commands.last_mut() else {
            // 没有占位记录（理论上不会发生）：说明本端状态被清过，不再补写
            return;
        };
        match result {
            Ok(r) => {
                *record = local_command::LocalCommandRecord::from_result(
                    &record.command,
                    exclude_from_context,
                    r,
                );
            }
            Err(e) => {
                // 被安全门拒绝/执行失败：同样要如实展示，不能静默吞掉
                record.success = false;
                record.output = e.to_string();
            }
        }
        let record = record.clone();

        // `!` 才进模型上下文；`!!` 只留在本端（连注入消息都不生成）
        if !exclude_from_context {
            self.messages
                .push(local_command::to_context_message(&record));
            self.sig_memo.borrow_mut().valid = false;
        }
        self.follow_to_bottom();
        self.status = AppStatus::Idle;
        self.set_status_flash(if record.success {
            format!("本地命令完成（{} ms）", record.duration_ms)
        } else {
            "本地命令失败，详见输出".to_string()
        });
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
            self.clear_input_after_send();
            if quit {
                self.quit_requested = true;
            }
            return;
        }
        // DSH 插件命令兼容层：`dsh plugin ...` 是端上命令，不是聊天文本。
        // 安装/热重载在后台 tokio 任务里跑（与 spawn_notice 同机制），
        // 结果经 AppEvent 回灌主循环，绝不阻塞 UI 线程。
        if let Some(dsh_cmd) = sinocode_plugins::parse_dsh_command(&expanded) {
            self.run_dsh_command(dsh_cmd, &tx);
            self.clear_input_after_send();
            self.remember_history(expanded.trim());
            return;
        }
        // 本地命令拦截（`!` / `!!`）：用户直连执行，不占一轮推理。
        // 与斜杠命令同理——绝不把 "!xxx" 当普通文本发给模型（模型只会
        // 把它读成一句带感叹号的请求，而不是「请在本机跑这条命令」）。
        if let Some(cmd) = local_command::parse_local_command(&expanded) {
            // 先确认命令真的能启动，再清输入：推理中 / Plan 模式 / 已有命令在跑时
            // `run_bang_command` 会拒绝，提前清空会把用户刚敲的命令丢掉。
            if self.run_bang_command(cmd, tx) {
                self.clear_input_after_send();
                self.remember_history(expanded.trim());
            }
            return;
        }
        if self.local_command_inflight {
            self.push_notice("本地命令执行中，请等它结束再发送消息。");
            return;
        }
        let text = expanded.trim().to_string();
        self.clear_input_after_send();
        self.submit_message(text, true, tx);
    }

    /// 插话：把用户指令**立即注入正在运行的任务**（Ctrl+Enter / Ctrl+X → Ctrl+S）。
    ///
    /// 来源优先级：输入框有内容就插话它；**输入框为空时插话排队中最早的一条**。
    /// 后者是输入框标题承诺的路径（「排队 N 条…按 Ctrl+Enter 立即以插话形式
    /// 发送」）：用户按 Enter 排队后输入框已被清空，此前这里只读取输入框并
    /// 提前 return，于是两个快捷键都表现为「没反应」。
    ///
    /// 与 [`Self::send_message`] 的区别只在「生成中」：默认发送是 `queue_push`
    /// 等本轮结束再发一条新消息；插话走 core 的 soft_interrupt 队列，Agent 在
    /// 下一个迭代边界 / 工具执行后安全点把它作为 user 指令注入，**不打断当前
    /// 工具执行、不新起一轮**。空闲时两者等价（插话直接当普通发送处理）。
    ///
    /// 斜杠命令与 `!` 本地命令一律不插话：它们是端上操作（`/resume`、`!ls`），
    /// 当成文本注入只会让模型照字面回应，故与 GUI 同口径——排队到本轮结束后
    /// 按命令执行。
    fn interject_message(&mut self, tx: mpsc::UnboundedSender<AppEvent>) {
        let expanded = self.pasted.expand(&self.input);
        let typed = expanded.trim().to_string();
        let from_queue = typed.is_empty();

        // 空输入时取排队队头「升级」为插话，不再等本轮结束才发。
        // 空闲队列由 drain_follow_up 在下一轮收口，这里不能动它。
        let text = if from_queue {
            if !self.is_generating {
                return;
            }
            let Some(head) = self.queue().front().cloned() else {
                return;
            };
            let head = head.trim().to_string();
            // 命令类条目不能当聊天文本喂给模型，留在队列按命令执行
            if head.is_empty()
                || head.starts_with('/')
                || local_command::parse_local_command(&head).is_some()
                || sinocode_plugins::parse_dsh_command(&head).is_some()
            {
                self.set_status_flash("排队的第一条是命令，不能插话；仍在本轮结束后执行");
                return;
            }
            head
        } else {
            typed
        };

        // 键入的命令不能插话：交回默认发送路径（生成中 → 排队，
        // 空闲 → 立即执行），保证命令语义不被当成聊天文本。
        if !from_queue
            && (text.starts_with('/')
                || local_command::parse_local_command(&expanded).is_some()
                || sinocode_plugins::parse_dsh_command(&text).is_some())
        {
            self.send_message(tx);
            return;
        }

        // 空闲 + 有输入：没有可注入的任务，按普通发送处理
        if !self.is_generating {
            self.set_status_flash("当前无运行中的任务，已按普通消息发送");
            self.send_message(tx);
            return;
        }

        self.clear_input_after_send();

        // 会话 ID 缺失时 core 的迭代边界不会消费队列（与旧行为一致：无会话
        // 存储时零开销），此时退化为排队，避免消息静默丢失。排队来源不摘队头，
        // 免得改写相对顺序或被重复发送。
        let Some(sid) = self.session_id.clone() else {
            if !from_queue {
                self.queue_push(text);
            }
            self.set_status_flash("插话已排队（当前无会话标识，本轮结束后发送）");
            return;
        };

        if from_queue {
            // 从队头摘除：这条已被注入运行中任务，本轮结束后不能再发一次
            self.queue().pop_front();
        }
        self.remember_history(&text);

        sinocode_core::soft_interrupt::queue_soft_interrupt(
            &sid,
            text.clone(),
            false,
            sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
        );
        // 本端回显：插话者的原话必须看得见（权威历史里只是给模型的包装协议文本）。
        // 锚点记下插入时已展示的消息条数：气泡画在那个位置，后续输出在它下面
        // 继续长、自然上移，而不是一直钉在对话区最底。
        let mut anchor = self.display_message_count();
        if self.reply_in_flight {
            // 当前回复还在流（尚未落进 messages）：core 先提交它、下一个迭代
            // 边界才注入插话，气泡应排在这条回复之后。
            anchor += 1;
        }
        self.interjections.push(InterjectionEcho { text, anchor });
        self.set_status_flash(if from_queue {
            "已将排队指令插话：将在下一个安全点注入当前任务"
        } else {
            "已插话：将在下一个安全点注入当前任务"
        });
        self.follow_to_bottom();
    }

    /// 把一条用户文本发给模型（启动后台推理）
    ///
    /// `record`：是否记入输入历史——用户键入的消息记（↑↓ 可翻），斜杠命令生成的
    /// prompt 不记（那是自动构造的指令，不是用户敲的字）。生成中则入 steer 队列
    /// （工具边界注入），不直接丢弃。
    fn submit_message(&mut self, text: String, record: bool, tx: mpsc::UnboundedSender<AppEvent>) {
        // 先自检「上一轮引擎是否真的还在跑」，再决定是否排队。
        // 引擎任务已结束（正常返回或 panic）却仍 `is_generating=true` 时，若先
        // 判排队，下面的自愈分支永远走不到——界面会永久停在「等待子代理返回
        // 结果」，新消息全部入队（2026-12-06 会话实证：子代理批次 08:42 完成、
        // 09:00 收尾后收到真实结果事件失配，界面卡 WaitingAsync 28 分钟）。
        //
        // 通过非阻塞 poll 检测 JoinHandle 状态：
        // - 如果已结束且 is_generating 仍为 true：写 error 日志并强制重置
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
                    // 引擎已收口，在飞清单不可能再有结果回投；不清空的话下一轮
                    // InferenceComplete 仍会按「在飞」挂起，形成同样的死锁。
                    self.async_inflight.clear();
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

        // 空闲态 `/compact` 在途：此时 `is_generating` 仍为 false，但历史马上会被
        // 压缩结果整体替换。直接开新一轮会让 `ManualCompactDone` 覆盖掉本轮刚
        // 追加的消息，因此与「生成中」同处理——入队，等压缩收口后由
        // `drain_follow_up` 提交。
        if self.is_generating || self.compact_inflight {
            self.queue_push(text);
            return;
        }

        let user_message = text;
        // 终端窗口标题跟随当前会话标题；没有会话标题时保持 TUI 默认标题。
        crate::terminal_title::sync_terminal_title(
            crate::terminal_title::CliSurface::Tui,
            self.session_title.as_deref(),
        );
        // 「继续」不是新任务：新会话的首句是续跑提示时，接管上一会话的消息与 ID。
        // 否则用户看到的是一条从半截开始、模型也没有前文可接的新会话。
        // 会话全文改为异步加载：启动只留候选元数据，大历史目录不再拖慢首帧。
        if self.messages.is_empty()
            && sinocode_core::session_store::is_continuation_prompt(&user_message)
        {
            if let Some((session_id, _)) = self.continuation_candidate.take() {
                self.pending_continuation = Some((user_message.clone(), record));
                self.set_status_flash("正在载入上一会话…");

                let task_tx = tx.clone();
                tokio::spawn(async move {
                    let result: Result<(String, Option<String>, Vec<ChatMessage>), String> =
                        async {
                            let store = sinocode_core::session_store::SessionStore::default_path()
                                .map_err(|e| format!("无法初始化会话存储：{e}"))?;
                            let data = store
                                .load_with_continuations(&session_id)
                                .await
                                .map_err(|e| format!("恢复上一会话失败（{session_id}）：{e}"))?;
                            Ok((session_id, data.title, data.messages))
                        }
                        .await;

                    match result {
                        Ok((session_id, title, messages)) => {
                            let _ = task_tx.send(AppEvent::ContinuationLoaded {
                                session_id,
                                title,
                                messages,
                            });
                        }
                        Err(e) => {
                            let _ = task_tx.send(AppEvent::ContinuationLoadFailed(e));
                        }
                    }
                });
                return;
            }
        }
        if record {
            self.remember_history(&user_message);
        }
        // v1.0.692：@image:<路径> 多模态输入（REPL v1.0.463 同款解析，TUI 补齐）。
        // 任何加载/能力错误都中止本轮（消息不入历史、状态不置生成中），
        // 与 repl/run.rs 的口径一致；引用文本从消息里剥掉，图片走
        // EngineTurnConfig.initial_images → AgentLoop::set_initial_images。
        let (user_message, initial_images, image_errors) =
            crate::repl::ReplSession::extract_image_references(&user_message, &self.project_dir);
        if !image_errors.is_empty() {
            for err in &image_errors {
                self.push_notice(&format!("[图片错误] {err}"));
            }
            self.push_notice("请修正 @image: 引用后重发（本轮消息未发送）。");
            return;
        }
        if !initial_images.is_empty() {
            let bare = api_model_name(&self.provider, &self.provider_name, &self.model_name);
            let supported = self.router.supports_images(&bare).unwrap_or(true);
            if !supported {
                self.push_notice(&format!(
                    "[图片错误] 当前模型 {} 不支持图片输入，请用 /model 切换多模态模型后重发（本轮消息未发送）。",
                    self.model_name
                ));
                return;
            }
            self.push_notice(&format!("[图片] 已附带 {} 张图片", initial_images.len()));
        }
        // 首轮 AI 命名候选：本轮开始前无**真实对话正文**（首轮）且指令超长
        // （>30 汉字 / 60 英文字符）且未人工命名时记下首条指令，
        // MessagesSynced 收口落盘后 spawn 概括任务（与 GUI/REPL 同一 core 口径）。
        // 判定只看 user/assistant：与 REPL 同口径（system 记忆提示不算首轮前正文）。
        // 短指令零开销跳过。
        let has_prior_dialogue = self
            .messages
            .iter()
            .any(|m| matches!(m.role.as_str(), "user" | "assistant"));
        if !has_prior_dialogue
            && self.session_title.is_none()
            && sinocode_core::session_title_ai::needs_ai_summary(
                &sinocode_core::session_store::strip_retrieved_context_blocks(&user_message),
            )
        {
            self.pending_auto_title = Some(user_message.clone());
        }
        self.messages.push(ChatMessage::user(&user_message));
        self.is_generating = true;
        self.reply_in_flight = false;
        self.status = AppStatus::Generating;
        self.turn_started_at = Some(std::time::Instant::now());
        self.turn_prompt_tokens = 0;
        self.turn_completion_tokens = 0;
        self.turn_cache_read_tokens = 0;
        self.turn_cache_creation_tokens = 0;
        self.turn_summary = None;
        // 新的一轮开始：上一轮的子代理面板必须清空（正常情况下批次收口时
        // 已完成事件已逐行移除，这里兜住「完成事件在收尾竞态里丢失」）。
        self.subagents.clear();
        // 本轮摘要的「做了什么」计数同样归零（card 记录本身跨轮保留，见下）
        self.turn_tool_calls = 0;
        self.turn_tool_failures = 0;
        self.turn_files.clear();
        self.turn_saw_task_steps = false;
        self.current_output.clear();
        self.current_thinking.clear();
        // 流式预览区是临时态：正常已被 StreamDone 转正/清空，这里防御残留
        self.stream_tool_preview.clear();
        // tool_calls 不清：卡片挂在各自的 assistant 消息下按 msg_index 查表，
        // 清掉历史轮的记录，对话流里的工具调用就只剩当轮有痕迹。
        // 聚焦/展开态同理保留——用户翻历史时展开的卡片不该自己合上。

        // ── 引擎归一 B4：委托 core build_engine + run_turn ──
        // 旧实现在这里克隆 16 个参数喂给手写 run_agent_loop（流式/工具/审批/
        // 沙箱/压缩全自己拼，hooks 与 failover 不生效）。现在只组装一份
        // EngineTurnConfig，事件适配、审批回灌、取消、压缩归档全交给
        // tui/engine_adapter.rs，App/AppEvent/渲染层零改动。
        //
        // 历史：剥离 panic/取消轮残留的未配对 tool_calls + 去掉历史里的 system
        // （core 每轮由 PromptBuilder 自行注入系统层，不再重复带入）。
        // 引擎归一 B5 复查：`submit_message` 刚把本轮 user 消息 push 进
        // `self.messages`（:1155），而 core `run_turn` 会**自行再推一次**（
        // run_loop.rs:622）。若不摘掉，模型每轮看到两条相同 user 消息。
        // 同时过滤 core 注入的 fewshot / system 展示污染（见 adapter 的同款过滤）。
        // 压缩摘要不靠历史传递：它由 App 持有的 context_snapshot 灌回引擎，
        // 再由 `set_messages` 的 rehydrate 重建 builder 条目。
        let mut history = self.messages.clone();
        history.retain(|m| m.role != "system" && m.name.as_deref() != Some("fewshot"));
        // 摘掉刚 push 的末尾 user 消息（本轮 prompt 由 user_message 单独传入）。
        if history.last().is_some_and(|m| m.role == "user") {
            history.pop();
        }
        let messages = sanitize_history_for_api(history);

        // 任务图 sink（App 侧持有 host，显式 Arc<TaskEventHost> → dyn 强转）
        let task_sink: Option<std::sync::Arc<dyn sinocode_core::task::TaskEventSink>> =
            self.task_host.as_ref().map(|h| {
                let host_val: std::sync::Arc<sinocode_core::task::TaskEventHost> = h.clone();
                let sink: std::sync::Arc<dyn sinocode_core::task::TaskEventSink> = host_val;
                sink
            });
        // 任务 ID 仍由 App 侧分配：abort_inference_task 在取消时用它补发
        // Outcome(aborted)（core 的 run_turn 也会发一次，属幂等收口）。
        self.current_task_id = match self.task_host.as_deref() {
            Some(h) => sinocode_core::task::TaskEventSink::allocate_task_id(h),
            None => None,
        };

        // 排队插话改走 core 的 soft_interrupt 队列（run_turn 在迭代边界消费），
        // 替代旧手写循环对 follow_ups 的 drain。session_id 为空时 core 不消费，
        // 与旧行为（无会话存储时零开销）一致。
        if let Some(sid) = self.session_id.clone() {
            let queued: Vec<String> = self
                .follow_ups
                .lock()
                .map(|mut q| q.drain(..).collect())
                .unwrap_or_default();
            for text in queued {
                sinocode_core::soft_interrupt::queue_soft_interrupt(
                    &sid,
                    text,
                    false,
                    sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
                );
            }
        }

        // 发请求用剥掉提供商限定前缀后的裸名（与 GUI 同口径，Magpie 之类
        // 按目录精确匹配的网关不认 `provider/model` 形态）。`self.model_name`
        // 仍保留配置口径的限定名供标题栏/选择器/会话持久化使用。
        let bare_model = api_model_name(&self.provider, &self.provider_name, &self.model_name);
        let cfg = engine_adapter::EngineTurnConfig {
            provider: self.provider.clone(),
            executor: self.executor.clone(),
            router: sinocode_core::fork_router(&self.router, Some(&bare_model)),
            hook_manager: self.hook_manager.clone(),
            config: self.config.clone(),
            messages,
            system_prompt: self.system_prompt.clone(),
            model_name: bare_model,
            max_iterations: self.max_tool_iterations,
            session_id: self.session_id.clone(),
            sandbox_guard: self.sandbox_guard.clone(),
            task_sink,
            project_root: self.project_dir.clone(),
            subagent_manager: self.subagent_manager.clone(),
            scheduler: self.scheduler.clone(),
            user_message: user_message.clone(),
            tx: tx.clone(),
            skills_metadata: self.skills_metadata.clone(),
            reasoning_effort: self.reasoning_effort,
            context_snapshot: self.context_snapshot.clone(),
            context_snapshot_store: Some(self.context_snapshot_store.clone()),
            initial_images,
            // 宿主注册的目标跨轮注入：TUI 每轮重建引擎，不注入则 /goal set
            // 的目标在下一轮丢失（模型 create_goal 的目标由 core 按历史恢复，
            // 快照可能比这里新——以 GoalUpdated 回灌为准）。
            goal_condition: self.goal_condition.clone(),
            checkpoint_callback: self.checkpoint_callback.clone(),
        };
        let handle = engine_adapter::spawn_engine_turn(cfg);
        // 保存取消令牌供 stop_generation 优雅取消（替代 JoinHandle::abort()）。
        self.engine_cancel = Some(handle.cancel.clone());
        self.inference_task = Some(handle.run);
        // pump 独立跑：tokio JoinHandle 被 drop 时任务仍继续执行（不会 abort），
        // 主任务结束后事件泵自行排空尾事件并退出。
        drop(handle.pump);
    }

    /// 本轮推理结束后提交队列里的下一条
    ///
    /// 正在生成说明本轮没结束；待审批时后台循环只是**挂起**，同样不该被插队。
    /// 空闲态 `/compact` 在途时同理：压缩结果会整体替换 `messages`，此刻放行
    /// 新一轮会让压缩结果覆盖用户刚提交的消息。每次只提交一条，剩下的继续排队，
    /// 避免把队列一次性灌成并发任务。
    fn drain_follow_up(&mut self, tx: &mpsc::UnboundedSender<AppEvent>) {
        if self.is_generating || self.pending_approval.is_some() || self.compact_inflight {
            return;
        }
        let next = self.queue().pop_front();
        if let Some(next) = next {
            self.note_non_kill_edit();
            self.clear_input_selection();
            self.input = next;
            // cursor_position 是字节偏移：队列项长度与旧草稿不同，不同步会让
            // insert_char 的 self.input.insert(cursor_position, c) 落在非字符边界
            // 或越界 panic（recall_follow_up 同款口径）。
            self.cursor_position = self.input.len();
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

    /// 插话回显的缓存签名：(条数, 总字节, 锚点之和)
    ///
    /// 与 [`Self::queue_signature`] 同形——插话气泡是对话区可见内容，
    /// 新增一条必须让缓存失效，否则界面停在上一帧。锚点入签名：同一个
    /// 条数/正文长度下锚点不同，落位就不同（历史段 vs 流式尾部）。
    fn interjection_signature(&self) -> (usize, usize, usize) {
        (
            self.interjections.len(),
            self.interjections.iter().map(|e| e.text.len()).sum(),
            self.interjections.iter().map(|e| e.anchor).sum(),
        )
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
                self.note_non_kill_edit();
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
    /// 在 TUI 退出 / Esc 停止时调用。引擎归一 B4：改用 CancellationToken
    /// 优雅取消（core `run_turn` 在推理/工具/审批等待点检查并自行收口任务图
    /// 终态），不再 `JoinHandle::abort()` 硬杀——后者会让 core 来不及发
    /// Outcome、也来不及保存已产生的工具结果。
    pub fn abort_inference_task(&mut self) {
        let mut aborted = false;
        if let Some(cancel) = self.engine_cancel.take() {
            if !cancel.is_cancelled() {
                cancel.cancel();
                aborted = true;
                tracing::info!("已请求取消后台引擎推理");
            }
        }
        // B5 全量复查：拿到 `cancel()` 后**不能**再 `JoinHandle::abort()`——
        // core 的 `run_turn` 正是在下一个 await 点检查取消并走外层收口（发
        // AbortRequested / Outcome(aborted) / MessagesSynced / 保存部分工具结果）。
        // 硬杀会把这些都跳过。改为 detach（drop handle 不会取消 tokio 任务），
        // 让引擎自行优雅收尾；退出路径下进程即将结束，任务随运行时一并终止。
        if let Some(handle) = self.inference_task.take() {
            drop(handle);
        }
        // A1 任务图接线：core 的 run_turn 外层也会发一次 aborted Outcome，
        // 这里补发是幂等兜底（App 侧持有 host/task_id）。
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

    /// 本轮输入缓存命中率（无缓存信号时为 None）
    ///
    /// 与本轮 token 展示同源：分母是 provider 回报的账单口径输入 token，
    /// 分子是本轮累计的 cache_read。流式期间 usage 未到，故返回 None。
    fn live_turn_cache_hit(&self) -> Option<f64> {
        crate::turn_metrics::cache_hit_rate(self.turn_cache_read_tokens, self.turn_prompt_tokens)
    }

    /// 记录/更新底部面板里的一个子代理（同名只更新，保持首次出现顺序）。
    ///
    /// 事件侧保证同批 `name` 唯一；这里仍按名字去重，避免跨批重名
    /// （两批都派 `explore-1`）时叠出两行同名。
    fn upsert_subagent(&mut self, name: String, action: String, completed: usize, total: usize) {
        if let Some(row) = self.subagents.iter_mut().find(|r| r.name == name) {
            row.action = action;
            row.completed = completed;
            row.total = total;
            return;
        }
        self.subagents.push(SubagentLine {
            name,
            action,
            completed,
            total,
            started: std::time::Instant::now(),
        });
    }

    /// 定格本轮摘要；未处于进行中轮次时无操作
    fn finish_turn(&mut self, label: &'static str, ok: bool) {
        // 本轮已结束：子代理不可能还在工作（批次随轮收口）。清空是兜底——
        // 即便某个完成事件在收尾竞态里丢了，面板也不会永久留一行幽灵。
        self.subagents.clear();
        self.reply_in_flight = false;
        let Some(started) = self.turn_started_at.take() else {
            return;
        };
        let (prompt_tokens, completion_tokens) = self.live_turn_tokens();
        // 待办进度只在**本轮**收到过 TaskSteps 时才报：`task_steps` 跨轮保留，
        // 不设这个闸会把历史任务的清单挂到之后每一轮的摘要上。
        // 没有清单时总步数为 0，摘要行不显示这一段（不写「待办 0/0」）。
        let task_total = if self.turn_saw_task_steps {
            self.task_steps.len() as u32
        } else {
            0
        };
        self.turn_summary = Some(TurnSummary {
            elapsed: started.elapsed(),
            prompt_tokens,
            completion_tokens,
            cache_read_tokens: self.turn_cache_read_tokens,
            label,
            ok,
            tool_calls: self.turn_tool_calls,
            tool_failures: self.turn_tool_failures,
            files_changed: self.turn_files.files_changed(),
            lines_added: self.turn_files.line_stats().0,
            lines_removed: self.turn_files.line_stats().1,
            task_done: (self.task_current as u32).min(task_total),
            task_total,
        });
    }

    /// 每轮收尾把权威历史落盘（同步等待写盘完成，毫秒级本地 IO）。
    ///
    /// 与退出保存共用 load-merge-save 口径，但这里只能拿快照（`&mut self`
    /// 不能跨 await 借给渲染循环）。**必须同步完成**：随后的 AI 概括只认
    /// 已存在的会话文件，独立 spawn 无顺序保证会让概括偶发跳过。
    /// 空对话跳过；落盘失败仅记日志，不影响本轮收尾。
    fn persist_turn_blocking(&mut self) {
        if !self.session_persist || self.messages.is_empty() {
            return;
        }
        let Some(id) = self.session_id.clone() else {
            return;
        };
        let messages = self.messages.clone();
        let title = self.session_title.clone();
        let model = self.model_name.clone();
        let project_root = self.project_dir.to_string_lossy().into_owned();
        // 压缩状态随轮落盘：否则 --resume/崩溃恢复时 context_snapshot 恒为 None，
        // 摘要与压缩次数丢失（REPL 早已接线，TUI 此前一直是缺口）。
        let context_snapshot = self.context_snapshot.clone();
        // 与 tick_input_draft 同款：同步写盘走 spawn_blocking + 专用
        // current-thread runtime，不用 block_in_place（后者在 current_thread
        // runtime / 单测环境会 panic）。毫秒级本地 IO，join 等待保证顺序：
        // 随后的 AI 概括只认已存在的会话文件。
        let persist = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                tracing::warn!("TUI 本轮落盘：无法创建临时 runtime");
                return;
            };
            rt.block_on(async move {
                use crate::tui::commands::{default_title, make_session_data};
                use sinocode_core::session_store::SessionStore;
                let Ok(store) = SessionStore::default_path() else {
                    tracing::warn!("TUI 本轮落盘：无法初始化会话存储");
                    return;
                };
                // v1.0.662：load_existing 的 Err（文件损坏/IO 失败）不得当作
                // 「会话不存在」再用 make_session_data 整份覆盖——损坏数据会比
                // 无损保留更糟，与 REPL 侧护栏（slash/session.rs）同口径。
                let mut data = match store.load_existing(&id).await {
                    Ok(Some(data)) => data,
                    Ok(None) => make_session_data(
                        &id,
                        title.clone(),
                        messages.clone(),
                        &model,
                        &project_root,
                        None,
                    ),
                    Err(e) => {
                        tracing::warn!("TUI 本轮落盘：读取会话 {} 失败，放弃本轮保存: {}", id, e);
                        return;
                    }
                };
                data.messages = messages;
                // 已有会话保留原标题（含 AI 概括结果）；新会话用截取/人工标题。
                if data.title.is_none() {
                    data.title = title.or_else(|| default_title(&data.messages));
                }
                data.model = Some(model);
                if let Some(snapshot) = context_snapshot {
                    data.context_snapshot = Some(snapshot);
                }
                data.updated_at = chrono::Utc::now();
                if data.project_root.is_none() {
                    data.project_root = Some(project_root);
                }
                if let Err(e) = store.save_data(&data).await {
                    tracing::warn!("TUI 本轮落盘会话 {id} 失败: {e}");
                }
            });
        });
        let _ = persist.join();
        // 本轮落盘会给新会话生成标题（首条用户消息截取）。此前只写文件、
        // 不更新 self.session_title，窗口标题会一直停在默认值；这里同步一次。
        if self.session_title.is_none() {
            if let Some(title) = crate::tui::commands::default_title(&self.messages) {
                self.session_title = Some(title);
                crate::terminal_title::sync_terminal_title(
                    crate::terminal_title::CliSurface::Tui,
                    self.session_title.as_deref(),
                );
            }
        }
    }

    /// 首轮回复完成后 spawn AI 概括会话名（与 GUI/REPL 同一 core 口径）。
    ///
    /// 候选由 `submit_message` 判定（首轮 + 超长 + 未人工命名）；这里 take
    /// 消费保证恰好一次。后台任务经 `SessionAutoTitled` 回投主循环，渲染
    /// 不被模型调用阻塞；失败/超时静默保留截取标题。
    fn maybe_spawn_auto_title(&mut self) {
        if self.auto_title_inflight {
            return;
        }
        let Some(first_message) = self.pending_auto_title.take() else {
            return;
        };
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        let Some(tx) = self.event_tx.clone() else {
            return;
        };
        let router = self.router.clone();
        let hook_manager = self.hook_manager.clone();
        let model = api_model_name(&self.provider, &self.provider_name, &self.model_name);
        self.auto_title_inflight = true;
        tokio::spawn(async move {
            if let Some(title) = crate::session_auto_title::auto_title_after_first_turn(
                &router,
                Some(&hook_manager),
                Some(&session_id),
                &model,
                &first_message,
                false,
            )
            .await
            {
                let _ = tx.send(AppEvent::SessionAutoTitled { session_id, title });
            } else {
                // 失败/超时也要回投清 inflight（title 为空表示未命名成功，
                // 主循环只清标记不改标题）。
                let _ = tx.send(AppEvent::SessionAutoTitled {
                    session_id,
                    title: String::new(),
                });
            }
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
        self.reply_in_flight = false;
        // 用户中止本轮：压缩已随任务一起取消，状态行不能继续转。
        self.compaction_inflight = false;
        self.status = AppStatus::Idle;
        // 取消后引擎不会再回投任何异步结果，在飞清单必须一并清空，否则下一轮
        // InferenceComplete 仍按「在飞」挂起，界面再次卡在 WaitingAsync。
        self.async_inflight.clear();
        self.pending_approval = None;
        self.current_output.clear();
        self.current_thinking.clear();
        self.stream_tool_preview.clear();
        // 暂存的压缩归档**不在这里丢弃**：取消路径的引擎可能不再回投
        // `MessagesSynced`，而暂存里的消息仍留在 `messages` 里照常显示；
        // 下一次收口时 `flush_pending_archived` 会按「是否仍在历史里」剔除，
        // 提前丢弃会让真正被压缩掉的消息永久消失。

        // 中断后仍可能留着未被消费的插话（本轮已不会有迭代边界去取它）。
        // 这里只把它们并进本端回显，让用户立刻看见「这条还在」；真正落进
        // 对话历史由随后的 `MessagesSynced` 统一收口（那时才不会被整体替换冲掉）。
        if let Some(sid) = self.session_id.clone() {
            let leftover = sinocode_core::soft_interrupt::take_source_soft_interrupt(
                &sid,
                sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
            );
            let anchor = self.display_message_count();
            for it in &leftover {
                if !self.interjections.iter().any(|e| e.text == it.content) {
                    self.interjections.push(InterjectionEcho {
                        text: it.content.clone(),
                        anchor,
                    });
                }
            }
            // 已接管为插话缓冲（随后随 MessagesSynced 落进历史），必须从 in-flight
            // 结算掉：否则持久化快照长期保留它，重启恢复会再次注入同一条插话。
            if !leftover.is_empty() {
                sinocode_core::soft_interrupt::settle_taken(&sid, &leftover, &[]);
            }
        }
        self.messages
            .push(ChatMessage::assistant("[本轮推理已被用户停止]"));
        self.follow_to_bottom();
    }

    /// 收口插话：把「本轮没能注入成功」的插话落进对话历史，并清掉残留队列。
    ///
    /// 两个竞态窗口都要覆盖：
    /// 1. 插话落在最后一次迭代边界之后 —— core 已不会再进入新迭代去消费它，
    ///    消息会永远停在 soft_interrupt 队列里（与 GUI `preserve_unconsumed_steers`
    ///    同一成因）；
    /// 2. 用户按 Esc 停止本轮 —— 本轮直接取消，同样没有下一个消费点。
    ///
    /// 只在权威历史就位之后调用（`MessagesSynced`）：此处 `self.messages` 已是
    /// core 的终态副本，补写进去的内容不会再被覆盖。
    ///
    /// 只取 `UserMessage` 来源：系统通知/工具建议不归用户发送语义，留在队列里
    /// 交给下一个安全点自行消费。
    fn finalize_interjections(&mut self) {
        // 队列残留（用户来源）先整体取出：本轮已结束，再没有消费点会碰它们
        if let Some(sid) = self.session_id.clone() {
            let leftover = sinocode_core::soft_interrupt::take_source_soft_interrupt(
                &sid,
                sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
            );
            for it in &leftover {
                if !self.interjections.iter().any(|e| e.text == it.content) {
                    self.interjections.push(InterjectionEcho {
                        text: it.content.clone(),
                        anchor: self.display_message_count(),
                    });
                }
            }
            // 同上：内容已由本端接管并写入历史，in-flight 不结算会在重启后重复注入。
            if !leftover.is_empty() {
                sinocode_core::soft_interrupt::settle_taken(&sid, &leftover, &[]);
            }
        }
        if self.interjections.is_empty() {
            return;
        }

        // 历史里已经有的（被 core 正常注入成包装消息）不再补写
        let in_history: Vec<String> = self
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .filter_map(|m| {
                sinocode_core::soft_interrupt::parse_injected_message(&m.content.as_text())
            })
            .flatten()
            .collect();

        let pending = std::mem::take(&mut self.interjections);
        let mut appended = 0usize;
        for echo in pending {
            let text = echo.text;
            let already = in_history.contains(&text)
                || self
                    .messages
                    .iter()
                    .any(|m| m.role == "user" && m.content.as_text() == text);
            if already {
                continue;
            }
            // 以普通 user 消息补进历史：原话留在对话区可见，也进入下一轮上下文。
            // 不补成 `user_injected`——它不是引擎生成的提示，是用户真的说过的话。
            self.messages.push(ChatMessage::user(&text));
            appended += 1;
        }
        if appended > 0 {
            self.sig_memo.borrow_mut().valid = false;
            self.set_status_flash("未及注入的插话已保留在对话中");
        }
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
        self.sticky_prompt = false;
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
                self.sticky_prompt = false;
            }
        }
        if self.follow_bottom {
            self.sticky_prompt = false;
        }
    }

    /// 渲染层回报对话区几何（`render::ui` 的返回值）
    fn note_frame(&mut self, info: render::FrameInfo) {
        self.chat_viewport = info.viewport_rows as usize;
        self.chat_inner = Some(info.chat_inner);
        self.jump_hint = info.jump_hint;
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
            self.sticky_prompt = false;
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
        // 上滚即启用首行固定提示（具体显示哪条由渲染层按视口越过哪条用户指令决定）
        self.sticky_prompt = true;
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
        self.sticky_prompt = false;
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
        self.sticky_prompt = true;
        self.scroll_offset = 0;
    }

    /// 处理鼠标事件：滚轮滚动对话区，左键拖拽按行差滚动；
    /// 左键点「回到底部」提示条 = 按 ScrollToBottom（默认 Ctrl+End）
    ///
    /// 鼠标捕获开启后终端不再把拖拽交给原生文本选择（这是让滚轮/拖拽可用的
    /// 必要代价；多数终端可按住 Shift 临时恢复选择）。其它按钮与移动忽略。
    fn handle_mouse_event(&mut self, mouse: MouseEvent) {
        // 徽标空闲计时：滚动/点击也是用户输入，重置「3 分钟无输入」基准。
        self.splash.note_input(std::time::Instant::now());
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
                } else if self.on_jump_hint(mouse) {
                    // 「回到底部」提示条：点击 = 按 ScrollToBottom（默认
                    // Ctrl+End），与键盘走同一个 follow_to_bottom。提示条
                    // 压在滚动条底行之上，先判滚动条、后判提示条：点条身
                    // 回底，点最右列仍是滚动条拖拽（两套交互不打架）。
                    // 清掉进行中的选区状态，避免松键前残留拖选。
                    self.selection = None;
                    self.selecting = false;
                    self.clear_input_selection();
                    self.follow_to_bottom();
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
                } else if self.toggle_thinking_at_mouse(mouse) {
                    // 点「🧠 思考（已折叠…）」占位行或已展开的标题行：切换这一条
                    // 的展开状态。命中即消费这次按下，不再启动文本选区。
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

    /// 鼠标点击「思考」折叠行/已展开标题行：展开或收起这一条思考。
    ///
    /// 只在全局折叠（`hide_thinking`）时有意义——全局展开时思考本来就在，
    /// 没有可点的折叠目标。命中返回 true：这次按下被消费，不启动文本选区
    /// （否则点占位行会顺带拖出一个空选区）。行号来自文档的 `thinking_rows`
    /// （逻辑行 → 物理行映射与卡片同一套，见 `finish_document`）。
    fn toggle_thinking_at_mouse(&mut self, mouse: MouseEvent) -> bool {
        if !self.hide_thinking {
            return false;
        }
        let Some(pos) = self.sel_pos(mouse) else {
            return false;
        };
        let Some(msg_index) = self
            .chat_cache
            .doc
            .thinking_rows
            .iter()
            .find(|(_, row)| *row == pos.row)
            .map(|(msg, _)| *msg)
        else {
            return false;
        };
        if self.expanded_thinking.remove(&msg_index) {
            self.set_status_flash("已折叠这条思考");
        } else {
            self.expanded_thinking.insert(msg_index);
            self.set_status_flash("已展开这条思考（再次点击标题收起）");
        }
        true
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
            self.set_status_flash("选区为空");
            return;
        }
        let n = text.chars().count();
        self.set_status_flash(match copy_to_clipboard(&text) {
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
            self.set_status_flash("选区为空");
            return true;
        }
        let n = text.chars().count();
        self.set_status_flash(match copy_to_clipboard(&text) {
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
        self.note_non_kill_edit();
        self.record_undo();
        self.input.replace_range(range.clone(), "");
        self.cursor_position = range.start;
        self.clear_input_selection();
        if text.is_empty() {
            return;
        }
        let n = text.chars().count();
        self.kill_ring.push(text.clone());
        self.set_status_flash(match copy_to_clipboard(&text) {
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
        // 门控与 handle_paste 一致：模态/审批态下文本会被吞掉或改道搜索框，
        // 图片分支若不在这里同判，会把 @image: 引用漏进搜索串或白写临时文件。
        if self.session_tree.is_some()
            || self.search_overlay.is_some()
            || self.pending_approval.is_some()
            || self.input_mode != InputMode::Editing
        {
            match read_clipboard() {
                Ok(text) if !text.is_empty() => self.handle_paste(text),
                Ok(_) => {}
                Err(e) => self.set_status_flash(format!("读取剪贴板失败：{e}")),
            }
            return;
        }
        // 图片优先（对标 Pi clipboard-image.ts）：剪贴板有图时存临时 PNG，
        // 以 @image: 引用插入输入框，发送链与 REPL 共用同一套多模态解析。
        match read_clipboard_image() {
            Ok(Some(png)) => {
                let path = std::env::temp_dir()
                    .join(format!("sinocode-clipboard-{}.png", uuid::Uuid::new_v4()));
                if let Err(e) = std::fs::write(&path, &png) {
                    self.set_status_flash(format!("保存剪贴板图片失败：{e}"));
                    return;
                }
                self.handle_paste(format!("@image:{} ", path.display()));
                self.set_status_flash("已粘贴剪贴板图片（@image: 引用，发送时随消息附带）");
                return;
            }
            Ok(None) => {}
            Err(e) => tracing::debug!("读取剪贴板图片失败，回退文本粘贴: {e}"),
        }
        match read_clipboard() {
            Ok(text) if !text.is_empty() => self.handle_paste(text),
            Ok(_) => self.set_status_flash("剪贴板为空"),
            Err(e) => self.set_status_flash(format!("读取剪贴板失败：{e}")),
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

    /// 命中测试：鼠标是否落在「回到底部」提示条上
    ///
    /// 矩形由渲染层回报（`FrameInfo.jump_hint`，只在真的画出提示条的那帧
    /// 非 None）——命中与可见严格同源：跟随底部、内容不足一屏、窄屏放不下
    /// 提示条时都不会误拦截；键位重绑改变文案宽度后命中范围自动跟随。
    fn on_jump_hint(&self, mouse: MouseEvent) -> bool {
        let Some(hint) = self.jump_hint else {
            return false;
        };
        hint.width > 0
            && hint.height > 0
            && mouse.column >= hint.x
            && mouse.column < hint.x + hint.width
            && mouse.row >= hint.y
            && mouse.row < hint.y + hint.height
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

    // ── 未发送输入草稿（跨进程重启保留）──
    //
    // 输入历史只记「发出去过」的消息；还没发的那半句只活在 `input` 里，进程一
    // 退就没了（用户反馈「任务还没执行就重启，输入内容消失」）。这里给输入框
    // 单独做一份草稿落盘：主循环按 [`input_draft::DRAFT_FLUSH_INTERVAL`] 检查一次，
    // 内容与上次落盘不同才写，退出/发送时立即落盘或清除。
    //
    // 为什么不在每个「改动 input」的地方埋脏标记：这类调用点有十来处
    // （插入/粘贴/删除/撤销/历史还原/补全应用/编辑器回读……），漏一个就会
    // 静默丢草稿。改为「按内容比对」后，任何改动都自动覆盖，没有接入遗漏面。

    /// 当前输入框的草稿原文（折叠的粘贴在这里展开）
    ///
    /// 必须展开：缓冲里的占位标记带**会话随机口令**，重启后 `PasteStore` 是空的，
    /// 标记还原不成原文，会在输入框里留下一串私用区乱码。
    fn current_draft_text(&self) -> String {
        self.pasted.expand(&self.input)
    }

    /// 主循环周期调用：到间隔且内容有变化时落盘
    ///
    /// 50ms 轮询保证「最多等 DRAFT_FLUSH_INTERVAL」，不需要额外定时器。
    fn tick_input_draft(&mut self) {
        if self.draft_flushed_at.elapsed() < input_draft::DRAFT_FLUSH_INTERVAL {
            return;
        }
        let text = self.current_draft_text();
        if text == self.draft_saved_text {
            // 内容没变（方向键/滚轮/翻历史又还原）：不写盘，只重置节流时钟
            self.draft_flushed_at = std::time::Instant::now();
            return;
        }
        self.write_input_draft(&text);
    }

    /// 把给定草稿原文写盘（空内容 = 清空草稿文件）
    fn write_input_draft(&mut self, text: &str) {
        if let Some(path) = self.draft_path.clone() {
            if text.trim().is_empty() {
                input_draft::clear_draft_at(&path);
            } else {
                let project_root = self.project_dir.to_string_lossy().into_owned();
                input_draft::save_draft_to(
                    &path,
                    &input_draft::InputDraft::new(project_root, text),
                );
            }
        }
        // 无论是否真的写盘都要推进基线：测试/禁用场景（draft_path=None）靠它
        // 避免每帧重新展开粘贴并比对同一份内容。
        self.draft_saved_text = text.to_string();
        self.draft_flushed_at = std::time::Instant::now();
    }

    /// 立即落盘当前输入草稿（退出前 / 发送成功后 / 切换会话前调用）
    fn flush_input_draft(&mut self) {
        let text = self.current_draft_text();
        if text == self.draft_saved_text {
            self.draft_flushed_at = std::time::Instant::now();
            return;
        }
        self.write_input_draft(&text);
    }

    /// 启动时恢复上次未发送的输入（仅当草稿属于当前项目、且输入框还是空的）
    ///
    /// 返回是否恢复成功（供启动提示与测试断言）。
    fn restore_input_draft(&mut self) -> bool {
        if !self.input.is_empty() {
            return false;
        }
        let Some(path) = self.draft_path.clone() else {
            return false;
        };
        let Some(draft) = input_draft::load_draft_from(&path) else {
            return false;
        };
        let project_root = self.project_dir.to_string_lossy().into_owned();
        if !input_draft::draft_belongs_to(&draft, &project_root) {
            return false;
        }
        self.input = draft.text;
        self.note_non_kill_edit();
        // 光标落末尾（字节偏移；中文按字节，不能用字符数）
        self.cursor_position = self.input.len();
        // 记下基线：恢复出来的内容与磁盘一致，不该被下一轮节流再写一次
        self.draft_saved_text = self.input.clone();
        true
    }

    /// `/resume` 载入历史会话后，把工作根目录切到该会话所属项目。
    ///
    /// 返回是否真的切换了（供调用方决定是否追加提示）。切换必须成套做：
    /// 工作目录、路径白名单、沙箱守卫、子代理管理器、项目级键位表都是
    /// 「按项目根装配」的，只改 `project_dir` 会让后续工具调用仍落在旧仓库。
    ///
    /// 会话文件里的路径可能来自另一台机器/已删除目录：校验失败就保持当前
    /// 目录并提示，绝不把执行器指到一个不存在的根上。
    fn switch_project_root(&mut self, raw: Option<&str>) -> bool {
        let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let root = std::path::PathBuf::from(crate::absolutize_project_dir(raw));
        if !root.is_dir() {
            self.push_notice(&format!(
                "会话记录的项目目录不存在（{raw}），保持当前工作目录 {}。",
                self.project_dir.display()
            ));
            return false;
        }
        if root == self.project_dir {
            return false;
        }

        // 旧项目的草稿先按旧根落盘，再切根；切完不清新项目的草稿文件
        // （清空写盘会顺手删掉用户在新项目里的半句话）。
        self.flush_input_draft();

        let root_string = root.to_string_lossy().into_owned();
        // 克隆而不是就地改：正在跑的一轮可能还持有旧 Arc 的白名单句柄，
        // 就地清空会打断在途工具的路径判定。
        let mut executor = (*self.executor).clone();
        executor.context_mut().working_dir = root_string.clone();
        executor.context_mut().path_allowlist = Arc::new(std::sync::RwLock::new(Vec::new()));
        for pattern in sinocode_core::path_allowlist::load(&root) {
            executor.context().allow_path(&pattern);
        }
        self.executor = Arc::new(executor);

        self.project_dir = root.clone();
        self.git_branch = detect_git_branch(&root);

        if self.sandbox_guard.is_some() {
            self.sandbox_guard = Some(crate::runtime::create_sandbox_guard(
                &self.config,
                &root_string,
            ));
        }
        if self.subagent_manager.is_some() {
            self.subagent_manager = Some(Arc::new(
                sinocode_core::subagent::SubagentManager::with_router(
                    self.provider.clone(),
                    self.executor.clone(),
                    sinocode_core::fork_router(&self.router, None),
                ),
            ));
        }
        self.keymap = keymap::Keymap::load(dirs::home_dir().as_deref(), &root);

        // 检查点存储按项目根 hash 分目录：切根必须换 manager，否则新项目的
        // 写操作会把检查点写进旧项目的目录（回滚时找不到、还污染旧项目）。
        self.checkpoint_callback = checkpoint_setup::create_checkpoint_callback(&root);

        // 这些状态都绑定旧项目：续跑候选是旧项目的历史、补全池是旧目录树、
        // 待概括标题属于旧会话。
        self.continuation_candidate = None;
        self.pending_continuation = None;
        self.pending_auto_title = None;
        self.completion = None;
        *self.at_pool_cache.borrow_mut() = None;
        self.at_pool_scan_inflight.set(false);
        *self.input_rows_memo.borrow_mut() = None;

        self.input.clear();
        self.cursor_position = 0;
        self.clear_input_selection();
        self.note_non_kill_edit();
        // 新项目自己的草稿：恢复成功会同步基线；失败则把基线置空，
        // 避免下一次节流把空内容写盘删掉别的项目的草稿。
        if !self.restore_input_draft() {
            self.draft_saved_text.clear();
            self.draft_flushed_at = std::time::Instant::now();
        }

        self.set_status_flash(format!("工作目录已切换到 {}", self.project_dir.display()));
        true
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
        self.note_non_kill_edit();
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
            self.note_non_kill_edit();
            self.input = self.history[i + 1].clone();
        } else {
            self.history_index = None;
            self.note_non_kill_edit();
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
        } else if let Some(query) = token.strip_prefix('@') {
            // `@` 递归附件：走缓存扫描池，root 未变则跳过目录树重扫
            self.at_candidates_cached(query)
        } else {
            let cwd = std::path::PathBuf::from(&self.executor.context().working_dir);
            complete::token_candidates(token, &cwd)
        }
    }

    /// `@` 递归附件的候选：命中扫描池缓存时纯内存过滤；未命中时把目录扫描
    /// 丢到 `spawn_blocking` 后台（主线程立即返回空候选，完成后经
    /// `AppEvent::CompletionPoolReady` 回填并补开菜单），避免大仓库首扫卡住输入。
    ///
    /// 测试 / 无事件通道（`event_tx == None`）或不在 tokio runtime 内时回退
    /// 同步扫描——那些场景没有主循环可推送，保持原有同步语义。
    fn at_candidates_cached(&self, query: &str) -> Vec<complete::Candidate> {
        let cwd = std::path::PathBuf::from(&self.executor.context().working_dir);
        // 命中缓存：纯内存过滤，零 IO
        {
            let cache = self.at_pool_cache.borrow();
            if let Some((root, pool)) = cache.as_ref() {
                if root == &cwd {
                    return complete::at_candidates_from_pool(query, pool);
                }
            }
        }
        // 未命中：生产环境走后台扫描，主线程不阻塞
        if let Some(tx) = &self.event_tx {
            if self.at_pool_scan_inflight.get() {
                return Vec::new(); // 已有扫描在途，等 CompletionPoolReady 回填
            }
            if tokio::runtime::Handle::try_current().is_ok() {
                self.at_pool_scan_inflight.set(true);
                let root = cwd;
                let tx = tx.clone();
                tokio::task::spawn_blocking(move || {
                    let pool = complete::at_scan(&root);
                    let _ = tx.send(AppEvent::CompletionPoolReady { root, pool });
                });
                return Vec::new();
            }
        }
        // 同步兜底（测试 / 无 runtime）
        let pool = complete::at_scan(&cwd);
        let cands = complete::at_candidates_from_pool(query, &pool);
        *self.at_pool_cache.borrow_mut() = Some((cwd, pool));
        cands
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
        self.note_non_kill_edit();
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
                    self.note_non_kill_edit();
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
        // 徽标空闲计时：任意有效按键重置「3 分钟无输入」基准。
        self.splash.note_input(std::time::Instant::now());
        // 任意按键清除瞬时反馈（如「已复制」），提示栏回到快捷键
        self.clear_status_flash();

        // 任务清单弹窗（/tasks、/todolist）：最高优先级的只读浮层。
        // 所有按键都消费掉，绝不下沉到输入框——弹窗打开期间打出的字符
        // 不能变成用户消息（否则「查看清单」还是间接打扰了工作进程）。
        if self.task_overlay.is_some() {
            return self.handle_task_overlay_key(key);
        }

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

        // /fork（无参）用户消息选择器：占用键盘，回车在选中消息前派生
        if self.fork_picker.is_some() {
            return self.handle_fork_picker_key(key, tx);
        }

        // Ctrl+R 历史搜索浮层（编辑态）：自带查询缓冲，占用键盘直到 Enter/Esc
        if self.history_search.is_some() {
            return self.handle_history_search_key(key);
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
    /// 签名未变时零成本复用；内容变化时只重建**变化的那一段**：
    /// - 归档段（压缩 / 换宽度）——低频；
    /// - 实时历史段（新消息 / 卡片更新 / 换宽度）——中频；
    /// - 流式尾部（每个 token）——每帧，但代价只跟本轮增量有关。
    ///
    /// 渲染层只读 `chat_cache`，不改状态——缓存归属状态侧，分层约定不破。
    fn sync_chat_cache(&mut self, width: u16) {
        // 签名内部走增量备忘录（`message_sig` 的 RefCell 缓存），流式/击键 O(1)
        // 命中；注释见方法定义。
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
            // 压缩提示条数入键：即使归档前缀为空（首轮即压缩），新增提示也要
            // 让归档段重建，否则那一行永远不出现（用户报告的「压缩无记录」）。
            self.compaction_notices.len(),
            // 归档段同样渲染思考块（`push_message_rows` 读 `hide_thinking`）与
            // 主题着色：漏进签名会让 Ctrl+T / `/theme` 之后归档段仍画旧样式，
            // 只有实时段跟着变——同一屏两种外观。
            self.hide_thinking,
            self.theme == theme::Theme::light(),
            width,
            self.expanded_thinking_sig(),
        );
        let archived_changed = self.chat_cache.archived_key != archived_key;
        if archived_changed {
            // 归档变了（上下文压缩 / 换宽度）：重建归档段。
            // 这是低频路径——流式 token 不会进这里。
            let archived_count = chat_doc::display_message_count_in(&self.archived_messages);
            self.chat_cache.archived = chat_doc::build_archived(self, width as usize);
            self.chat_cache.archived_key = archived_key;
            self.chat_cache.archived_count = archived_count;
        }
        let archived_count = self.chat_cache.archived_count;
        let archived_rows = self.chat_cache.archived.rows.len();
        let archived_cards = self.chat_cache.archived.card_rows.len();
        let archived_prompts = self.chat_cache.archived.prompt_rows.len();

        // 实时历史段：只有历史消息 / 工具卡片 / 宽度变化时才重跑 markdown 与
        // 语法高亮。流式 token 只改尾部，不该让整段历史每帧重解析。
        let live_key = self.live_history_key(width, archived_count);
        let history_changed = archived_changed || self.chat_cache.live_history_key != live_key;
        if history_changed {
            self.chat_cache.live_history =
                chat_doc::build_live_history(self, width as usize, archived_count);
            self.chat_cache.live_history_key = live_key;
        }

        // 流式尾部：每个 token 都重建（只跟本轮增量有关，不随历史长度增长）。
        let tail = chat_doc::build_live_tail(self, width as usize);

        let history_len = archived_rows + self.chat_cache.live_history.rows.len();
        let history_cards = archived_cards + self.chat_cache.live_history.card_rows.len();
        let history_prompts = archived_prompts + self.chat_cache.live_history.prompt_rows.len();

        let doc = &mut self.chat_cache.doc;
        if history_changed {
            // 归档段 + 实时段整体重建，与 `chat_doc::combine()` 同口径。
            // 旧实现只 truncate 旧前缀再 extend live，从未把 archived.rows 拼进 doc：
            // resume 已压缩会话（archived 非空、doc 初始空）或 resize 时归档段整段丢失，
            // 且 doc 里残留的旧前缀行数即使碰巧相等内容也不对（bug-audit-2026-12-20 G）。
            // 归档/实时段都已是缓存好的 clone（低频），这里只做拼接。
            doc.rows.clear();
            doc.rows
                .extend(self.chat_cache.archived.rows.iter().cloned());
            doc.rows
                .extend(self.chat_cache.live_history.rows.iter().cloned());
            doc.card_rows.clear();
            doc.card_rows
                .extend(self.chat_cache.archived.card_rows.iter().cloned());
            doc.card_rows.extend(
                self.chat_cache
                    .live_history
                    .card_rows
                    .iter()
                    .cloned()
                    .map(|(id, row)| (id, row + archived_rows)),
            );
            doc.prompt_rows.clear();
            doc.prompt_rows
                .extend(self.chat_cache.archived.prompt_rows.iter().cloned());
            doc.prompt_rows.extend(
                self.chat_cache
                    .live_history
                    .prompt_rows
                    .iter()
                    .cloned()
                    .map(|row| row + archived_rows),
            );
            // 思考可点击行：消息下标是展示口径（归档/实时段各自连续），
            // 只有物理行要加上归档段的行偏移。
            doc.thinking_rows.clear();
            doc.thinking_rows
                .extend(self.chat_cache.archived.thinking_rows.iter().cloned());
            doc.thinking_rows.extend(
                self.chat_cache
                    .live_history
                    .thinking_rows
                    .iter()
                    .cloned()
                    .map(|(msg, row)| (msg, row + archived_rows)),
            );
        }
        // 尾部每帧替换：历史段原样保留，只截断旧尾部再追加新尾部。
        doc.rows.truncate(history_len);
        doc.rows.extend(tail);
        debug_assert_eq!(doc.card_rows.len(), history_cards);
        debug_assert_eq!(doc.prompt_rows.len(), history_prompts);
        debug_assert_eq!(
            doc.thinking_rows.len(),
            self.chat_cache.archived.thinking_rows.len()
                + self.chat_cache.live_history.thinking_rows.len()
        );

        self.chat_cache.key = key;
    }

    /// 增量 `messages` 签名，带计划备忘记（方案 1，最大收益项）
    ///
    /// 每帧（击键/流式 token/50ms dirty 帧）都会算一次签名，其中唯一 O(n)
    /// 项是 live 段的 `text_len()` 求和。`messages` 只追加或整体替换、从不
    /// 就地改中间元素，所以用「条数 + 末条（角色/长度）」做命中键：流式 token
    /// 期间条数与末条都不变 → 每帧 O(1) 复用求和值，不再 O(n) 遍历。
    ///
    /// 用 `RefCell` 内部可变：`render_chat_area` 只持 `&App` 的 debug_assert
    /// 核对也走这份缓存（只读路径无锁，受 RefCell 借用检查保护）。
    #[allow(clippy::type_complexity)]
    fn message_sig(&self) -> (usize, usize, Option<(String, usize)>) {
        let count = self.messages.len();
        let last_role = self.messages.last().map(|m| m.role.clone());
        let last_len = self
            .messages
            .last()
            .map(|m| m.content.text_len() + reasoning_len(m))
            .unwrap_or(0);
        let mut memo = self.sig_memo.borrow_mut();
        if !memo.valid
            || memo.count != count
            || memo.last_role != last_role
            || memo.last_len != last_len
        {
            memo.valid = true;
            memo.count = count;
            memo.live_bytes = self
                .messages
                .iter()
                .map(|m| m.content.text_len() + reasoning_len(m))
                .sum();
            memo.last_role = last_role;
            memo.last_len = last_len;
        }
        let archived_last = self
            .archived_messages
            .last()
            .map(|m| (m.role.clone(), m.content.text_len()));
        let archived_bytes = self
            .archived_messages
            .last()
            .map(|m| m.content.text_len())
            .unwrap_or(0);
        let last = self
            .messages
            .last()
            .map(|m| (m.role.clone(), m.content.text_len() + reasoning_len(m)))
            .or(archived_last);
        (
            self.archived_messages.len() + memo.count,
            archived_bytes + memo.live_bytes,
            last,
        )
    }

    /// 单条展开的思考消息下标（升序）：缓存键用（集合迭代顺序不稳定）。
    fn expanded_thinking_sig(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.expanded_thinking.iter().copied().collect();
        v.sort_unstable();
        v
    }

    /// 实时历史段的缓存键（`chat_doc::build_live_history` 读到的状态快照）
    ///
    /// 与 [`Self::chat_cache_key`] 分开：流式尾部的字段（输出长度、思考长度、
    /// 动画帧、轮次摘要、排队）变化不该让历史段重跑 markdown。
    fn live_history_key(&self, width: u16, msg_index_base: usize) -> LiveHistoryKey {
        LiveHistoryKey {
            messages: self.message_sig(),
            cards: card_signature(&self.tool_calls),
            expanded: (
                self.expanded_cards.len(),
                self.expanded_cards.iter().map(|s| s.len()).sum(),
            ),
            focused: self.focused_card.clone(),
            theme_light: self.theme == theme::Theme::light(),
            diff_full: self.diff_full,
            hide_thinking: self.hide_thinking,
            expanded_thinking: self.expanded_thinking_sig(),
            width,
            msg_index_base,
            interjections: self.interjection_signature(),
        }
    }

    /// 当前状态的内容签名（对照 `ChatCacheKey` 字段注释核对覆盖面）
    ///
    /// `width` 由调用方传（对话区内宽——布局的派生值，`App` 不持有终端尺寸）；
    /// 折行宽度变化本身就是重建信号（§9.2 #6 的 resize 语义）。
    fn chat_cache_key(&self, width: u16) -> ChatCacheKey {
        ChatCacheKey {
            messages: self.message_sig(),
            compaction_notices: self.compaction_notices.len(),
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
            compact_inflight: self.compact_inflight,
            compaction_inflight: self.compaction_inflight,
            status: self.status,
            turn_summary: self.turn_summary.as_ref().map(|s| {
                (
                    s.elapsed.as_secs(),
                    s.prompt_tokens,
                    s.completion_tokens,
                    s.ok,
                    s.label,
                    s.tool_calls,
                    s.tool_failures,
                    s.files_changed,
                    s.lines_added,
                    s.lines_removed,
                    s.task_done,
                    s.task_total,
                )
            }),
            queued: self.queue_signature(),
            interjections: self.interjection_signature(),
            local_commands: (
                self.local_commands.len(),
                self.local_commands
                    .iter()
                    .map(|r| r.command.len() + r.output.len())
                    .sum(),
            ),
            theme_light: self.theme == theme::Theme::light(),
            hide_thinking: self.hide_thinking,
            expanded_thinking: self.expanded_thinking_sig(),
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
        self.set_status_flash(format!("找到 {n} 处「{query}」 · n/N 跳转"));
    }

    /// 清除搜索高亮与状态
    fn clear_search(&mut self) {
        self.search_query = None;
        self.search_matches.clear();
        self.search_current = 0;
        self.search_overlay = None;
    }

    /// 打开任务清单只读弹窗（`/tasks`、`/todolist`）
    ///
    /// 光标落在「第一个未完成步骤」（全完成则最后一项），长清单打开时
    /// 直接把当前进度滚进视口。**不写 messages、不提交消息**——与
    /// `submit_message` 没有任何调用关系，打开动作对后台推理零打扰。
    fn open_task_overlay(&mut self) {
        let total = self.task_steps.len();
        let done = self.task_current.min(total);
        let cursor = if done < total {
            done
        } else {
            total.saturating_sub(1)
        };
        self.task_overlay = Some(TaskOverlay { cursor });
    }

    /// 任务清单弹窗的按键处理：Esc/Ctrl+C 关闭，↑↓/PgUp/PgDn/Home/End
    /// 移动只读光标（长清单滚动），其余按键一律吞掉。
    ///
    /// 按键绝不外泄：弹窗打开期间用户可能下意识继续打字，若漏进输入框，
    /// 回车后就会把「查看清单」变成一条真实的用户消息。
    fn handle_task_overlay_key(&mut self, key: KeyEvent) -> bool {
        use crossterm::event::KeyCode;
        let total = self.task_steps.len();
        let last = total.saturating_sub(1);
        match key.code {
            KeyCode::Esc => {
                self.task_overlay = None;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.task_overlay = None;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(o) = &mut self.task_overlay {
                    o.cursor = o.cursor.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(o) = &mut self.task_overlay {
                    o.cursor = o.cursor.saturating_add(1).min(last);
                }
            }
            KeyCode::PageUp => {
                if let Some(o) = &mut self.task_overlay {
                    o.cursor = o.cursor.saturating_sub(10);
                }
            }
            KeyCode::PageDown => {
                if let Some(o) = &mut self.task_overlay {
                    o.cursor = o.cursor.saturating_add(10).min(last);
                }
            }
            KeyCode::Home => {
                if let Some(o) = &mut self.task_overlay {
                    o.cursor = 0;
                }
            }
            KeyCode::End => {
                if let Some(o) = &mut self.task_overlay {
                    o.cursor = last;
                }
            }
            _ => {} // 吞掉其余按键（字符、Enter、Tab、其它 Ctrl 组合）
        }
        true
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
                    self.set_status_flash(format!(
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
        self.set_status_flash(format!("第 {} / {} 处", next + 1, n));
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

    /// 会话选择器（/resume 无参）的按键处理
    ///
    /// - ↑/↓/PgUp/PgDn 移动、数字直接跳选、回车载入、Esc 取消；
    /// - **type-to-search**：可打印字符进查询串按标题/ID/模型过滤，Esc 先清查询；
    /// - **Ctrl+R**：内联重命名选中会话（回车提交并落盘）；
    /// - **Ctrl+D**：内联确认删除（y/回车确认，n/Esc 取消），删完留在选择器。
    ///
    /// 默认光标第 0 条（最近），故不做任何移动直接回车即载入上一次最新会话。
    fn handle_session_picker_key(
        &mut self,
        key: KeyEvent,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        // 取出选择器再放回：处理过程中要调用 `self.push_notice` / 关闭模态，
        // 持有 `self.session_picker.as_mut()` 会与它们冲突。
        let Some(mut picker) = self.session_picker.take() else {
            return true;
        };
        // 仍在选择器内的分支统一 `self.session_picker = Some(picker)` 后返回。
        macro_rules! keep {
            () => {{
                self.session_picker = Some(picker);
                return true;
            }};
        }

        // ── 内联输入态优先：重命名 / 删除确认 ──
        if let Some(prompt) = picker.prompt.clone() {
            match prompt {
                SessionPickerPrompt::Rename(mut buffer) => match key.code {
                    KeyCode::Enter => {
                        let title = buffer.trim().to_string();
                        let Some(meta) = picker.selected().cloned() else {
                            picker.prompt = None;
                            keep!();
                        };
                        if title.is_empty() {
                            picker.prompt = None;
                            self.push_notice("标题不能为空，已取消重命名。");
                            keep!();
                        }
                        picker.prompt = None;
                        picker.num = 0;
                        if let Some(entry) = picker.sessions.iter_mut().find(|m| m.id == meta.id) {
                            entry.title = Some(title.clone());
                        }
                        picker.rebuild_visible();
                        // 当前会话改名：窗口标题同步
                        if self.session_id.as_deref() == Some(meta.id.as_str()) {
                            self.session_title = Some(title.clone());
                            crate::terminal_title::sync_terminal_title(
                                crate::terminal_title::CliSurface::Tui,
                                self.session_title.as_deref(),
                            );
                        }
                        let id = meta.id.clone();
                        let tx = tx.clone();
                        let title_for_save = title.clone();
                        // 单测 / 无 runtime 场景没有主循环可推送，跳过后台落盘
                        // （列表已就地更新；生产环境总有 tokio runtime）。
                        if tokio::runtime::Handle::try_current().is_ok() {
                            tokio::spawn(async move {
                                let notice = match rename_session(&id, &title_for_save).await {
                                    Ok(()) => format!("已重命名会话 {id} → 「{title_for_save}」。"),
                                    Err(e) => format!("重命名失败：{e}"),
                                };
                                let _ = tx.send(AppEvent::CommandNotice(notice));
                            });
                        }
                    }
                    KeyCode::Esc => {
                        picker.prompt = None;
                        self.push_notice("已取消重命名。");
                    }
                    KeyCode::Backspace => {
                        buffer.pop();
                        picker.prompt = Some(SessionPickerPrompt::Rename(buffer));
                    }
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        buffer.push(c);
                        picker.prompt = Some(SessionPickerPrompt::Rename(buffer));
                    }
                    _ => {}
                },
                SessionPickerPrompt::ConfirmDelete(id) => match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        picker.prompt = None;
                        picker.remove_session(&id);
                        let tx = tx.clone();
                        let id_for_delete = id.clone();
                        if tokio::runtime::Handle::try_current().is_ok() {
                            tokio::spawn(async move {
                                let notice = match delete_session(&id_for_delete).await {
                                    Ok(()) => format!("已删除会话 {id_for_delete}。"),
                                    Err(e) => format!("删除失败：{e}"),
                                };
                                let _ = tx.send(AppEvent::CommandNotice(notice));
                            });
                        }
                        // 删的是当前会话：App 状态必须一并清空，否则骨架（ titles）/
                        // 清理成功后，persist_session_to 会把新状态原样写回
                        // 复活文件（v1.0.669 修复）。删除失败也不复活——状态已清，
                        // 下一轮 /save 生成新 ID，与磁盘删除结果一致。
                        if self.session_id.as_deref() == Some(id.as_str()) {
                            self.reset_conversation_state();
                            self.session_id = None;
                            self.session_title = None;
                            crate::terminal_title::sync_terminal_title(
                                crate::terminal_title::CliSurface::Tui,
                                None,
                            );
                        }
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        picker.prompt = None;
                        self.push_notice("已取消删除。");
                    }
                    _ => {}
                },
            }
            keep!();
        }

        let n = picker.visible.len();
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
            KeyCode::Char(c @ ('0'..='9'))
                if picker.query.is_empty()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                // 无查询时数字才是跳选（有查询时数字是搜索词的一部分，
                // 标题里带日期的会话也能被搜到）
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
                // 有查询串时退格查询（与 type-to-search 对称），否则退数字
                if picker.query.pop().is_some() {
                    picker.num = 0;
                    picker.rebuild_visible();
                } else {
                    picker.num /= 10;
                }
            }
            KeyCode::Enter => {
                // 回车：优先用已输入的数字，否则用当前光标（默认第 0 = 最近）
                let idx = if picker.num >= 1 && (picker.num as usize) <= n {
                    picker.num as usize - 1
                } else {
                    picker.cursor
                };
                let Some(meta) = picker.visible.get(idx) else {
                    keep!();
                };
                let id = meta.id.clone();
                self.input_mode = InputMode::Normal;
                commands::spawn_load_session_into(tx, id);
                return true;
            }
            KeyCode::Esc => {
                // 有查询串先清查询，再按一次才关闭（Pi 同款分层退出）
                if !picker.query.is_empty() {
                    picker.query.clear();
                    picker.num = 0;
                    picker.rebuild_visible();
                    keep!();
                }
                self.input_mode = InputMode::Normal;
                self.push_notice("已取消 /resume。");
                return true;
            }
            // Ctrl+R：重命名选中会话（预填当前标题，便于小改）
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(meta) = picker.selected() {
                    let seed = meta.title.clone().unwrap_or_default();
                    picker.prompt = Some(SessionPickerPrompt::Rename(seed));
                    picker.num = 0;
                }
            }
            // Ctrl+D：删除选中会话（先内联确认，误删不可逆）
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(meta) = picker.selected() {
                    let id = meta.id.clone();
                    picker.prompt = Some(SessionPickerPrompt::ConfirmDelete(id));
                    picker.num = 0;
                }
            }
            // Ctrl+C 与 Esc 同义：取消选择器（否则模态会静默吞掉这个常用键）
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.input_mode = InputMode::Normal;
                self.push_notice("已取消 /resume。");
                return true;
            }
            // 其余可打印字符进查询串（type-to-search）
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                picker.query.push(c);
                picker.num = 0;
                picker.rebuild_visible();
            }
            _ => {}
        }
        keep!();
    }

    /// 模型选择器模态按键：↑↓ 移动 / PgUp·PgDn 翻页 / 数字累积跳选 /
    /// Enter 切换（数字优先，缺省光标位）/ Esc·q·Ctrl+C 取消。
    ///
    /// 直接输入即搜索（模型名/提供商的子序列匹配），Esc 先清查询再关闭。
    fn handle_model_picker_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut picker) = self.model_picker.take() else {
            return true;
        };
        macro_rules! keep {
            () => {{
                self.model_picker = Some(picker);
                return true;
            }};
        }
        let n = picker.visible.len();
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
            KeyCode::Char(c @ ('0'..='9'))
                if picker.query.is_empty()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                // 无查询时数字才是跳选（有查询时数字是搜索词的一部分）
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
                if picker.query.pop().is_some() {
                    picker.num = 0;
                    picker.rebuild_visible();
                } else {
                    picker.num /= 10;
                }
            }
            KeyCode::Enter => {
                // 回车：优先用已输入的数字（仅无查询时），否则用当前光标
                let idx = if picker.num >= 1 && (picker.num as usize) <= n {
                    picker.visible.get(picker.num as usize - 1).copied()
                } else {
                    picker.selected_index()
                };
                let Some(idx) = idx else {
                    keep!();
                };
                let model = picker.models[idx].clone();
                let provider = picker.providers.get(idx).cloned().unwrap_or_default();
                self.apply_picked_model(&provider, &model);
                return true;
            }
            KeyCode::Esc => {
                // 有查询先清查询，再按一次才关闭
                if !picker.query.is_empty() {
                    picker.query.clear();
                    picker.num = 0;
                    picker.rebuild_visible();
                    keep!();
                }
                self.push_notice("已取消 /model。");
                return true;
            }
            // Ctrl+C 与 Esc 同义
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.push_notice("已取消 /model。");
                return true;
            }
            // 其余可打印字符进查询串（搜索模型/提供商）
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                picker.query.push(c);
                picker.num = 0;
                picker.rebuild_visible();
            }
            _ => {}
        }
        keep!();
    }

    /// 打开 `Ctrl+R` 历史搜索浮层（编辑态）
    fn open_history_search(&mut self) {
        if self.history.is_empty() {
            self.set_status_flash("暂无输入历史");
            return;
        }
        let matches = history_matches(&self.history, "");
        self.history_search = Some(HistorySearch {
            query: String::new(),
            matches,
            cursor: 0,
            saved_input: self.input.clone(),
            saved_cursor: self.cursor_position,
        });
    }

    /// `Ctrl+R` 历史搜索浮层的按键处理
    ///
    /// - 可打印字符追加查询（实时过滤，最新优先）；Backspace 删查询字符；
    /// - ↑↓ 切换命中，Enter 填入输入框并关闭，Esc/Ctrl+C 还原草稿并关闭；
    /// - 再次 Ctrl+R 跳到更早一条命中。
    fn handle_history_search_key(&mut self, key: KeyEvent) -> bool {
        let Some(mut hs) = self.history_search.take() else {
            return true;
        };
        macro_rules! keep {
            () => {{
                self.history_search = Some(hs);
                return true;
            }};
        }
        match key.code {
            KeyCode::Esc => {
                self.input = hs.saved_input;
                self.cursor_position = hs.saved_cursor;
                self.note_non_kill_edit();
                self.set_status_flash("已取消历史搜索");
                return true;
            }
            KeyCode::Char('c') | KeyCode::Char('g')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.input = hs.saved_input;
                self.cursor_position = hs.saved_cursor;
                self.note_non_kill_edit();
                self.set_status_flash("已取消历史搜索");
                return true;
            }
            KeyCode::Enter => {
                if let Some(&idx) = hs.matches.get(hs.cursor) {
                    let entry = self.history[idx].clone();
                    self.note_non_kill_edit();
                    self.record_undo();
                    self.clear_input_selection();
                    self.input = entry;
                    self.cursor_position = self.input.len();
                    self.history_index = None;
                    self.history_draft.clear();
                    self.set_status_flash("已填入历史记录");
                }
                return true;
            }
            KeyCode::Up => {
                hs.cursor = hs.cursor.saturating_sub(1);
            }
            KeyCode::Down => {
                if hs.cursor + 1 < hs.matches.len() {
                    hs.cursor += 1;
                }
            }
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if !hs.matches.is_empty() {
                    hs.cursor = (hs.cursor + 1) % hs.matches.len();
                }
            }
            KeyCode::Backspace => {
                hs.query.pop();
                hs.matches = history_matches(&self.history, &hs.query);
                hs.cursor = 0;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                hs.query.push(c);
                hs.matches = history_matches(&self.history, &hs.query);
                hs.cursor = 0;
            }
            _ => {}
        }
        keep!();
    }

    /// 打开 `/fork`（无参）用户消息选择器：列出当前会话的用户消息
    ///
    /// 排除引擎注入消息（`[用户补充信息]` 包装）与本端通知，预览压成单行；
    /// 无用户消息时直接提示，不开空选择器。
    fn open_fork_picker(&mut self) {
        // 生成/压缩在途时不打开：选择器的「首条消息」路径会本地重置对话，
        // 那会在后台任务收尾时把旧历史整体灌回来（与 /clear 同一冲突）。
        if self.is_generating || self.compact_inflight {
            self.push_notice("当前仍在生成/压缩中：请等本轮结束（或 Esc 停止）后再 /fork。");
            return;
        }
        let entries: Vec<(usize, String)> = self
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                m.role == "user"
                    && !sinocode_core::agent::is_agent_injected_user_message(m)
                    && !is_local_display_message(m)
            })
            .map(|(i, m)| {
                let text = m.content.as_text();
                let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                (i, one_line)
            })
            .collect();
        if entries.is_empty() {
            self.push_notice("当前会话还没有用户消息，无可派生点。");
            return;
        }
        let cursor = entries.len() - 1;
        self.fork_picker = Some(ForkPicker { entries, cursor });
        self.input_mode = InputMode::Normal;
    }

    /// `/fork` 用户消息选择器按键：↑↓/PgUp/PgDn 移动、数字跳选、Enter 派生、Esc 取消
    fn handle_fork_picker_key(
        &mut self,
        key: KeyEvent,
        tx: &mpsc::UnboundedSender<AppEvent>,
    ) -> bool {
        let Some(mut picker) = self.fork_picker.take() else {
            return true;
        };
        let n = picker.entries.len();
        match key.code {
            KeyCode::Up => picker.cursor = picker.cursor.saturating_sub(1),
            KeyCode::Down => {
                if picker.cursor + 1 < n {
                    picker.cursor += 1;
                }
            }
            KeyCode::PageUp => {
                picker.cursor = picker.cursor.saturating_sub(5).min(n.saturating_sub(1))
            }
            KeyCode::PageDown => picker.cursor = (picker.cursor + 5).min(n.saturating_sub(1)),
            KeyCode::Home => picker.cursor = 0,
            KeyCode::End => picker.cursor = n.saturating_sub(1),
            KeyCode::Enter => {
                let Some(&(msg_index, _)) = picker.entries.get(picker.cursor) else {
                    return true;
                };
                // 「之前」派生：保留该用户消息之前的全部消息，并把该消息正文
                // 填回输入框（Pi `/fork` position=before 的 selectedText 语义）。
                let selected_text = self
                    .messages
                    .get(msg_index)
                    .map(|m| m.content.as_text())
                    .unwrap_or_default();
                let prefix: Vec<ChatMessage> = self
                    .messages
                    .iter()
                    .take(msg_index)
                    .filter(|m| !is_local_display_message(m))
                    .cloned()
                    .collect();
                self.input_mode = InputMode::Editing;
                self.note_non_kill_edit();
                self.input = selected_text;
                self.cursor_position = self.input.len();
                self.history_index = None;
                self.history_draft.clear();
                if prefix.is_empty() {
                    // 选的是**第一条**用户消息：之前没有任何内容可保留。
                    // 此时不落盘（0 条消息的会话文件会被 /resume 与 /sessions
                    // 的 `message_count > 0` 过滤掉，成为不可见的垃圾文件），
                    // 改为「本地清空 + 回填正文」，等价于从头开始重问这一句。
                    self.reset_conversation_state();
                    self.session_id = None;
                    self.session_title = None;
                    crate::terminal_title::sync_terminal_title(
                        crate::terminal_title::CliSurface::Tui,
                        None,
                    );
                    self.push_notice(
                        "已回到对话开头（未创建空会话文件）：正文已填入输入框，可直接修改后重发。",
                    );
                    return true;
                }
                commands::spawn_fork_at(&self.snapshot_for_fork(prefix), tx);
                return true;
            }
            KeyCode::Esc => {
                self.push_notice("已取消 /fork。");
                return true;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.push_notice("已取消 /fork。");
                return true;
            }
            KeyCode::Char(c @ ('1'..='9')) => {
                let idx = c as usize - '1' as usize;
                if idx < n {
                    picker.cursor = idx;
                }
            }
            _ => {}
        }
        self.fork_picker = Some(picker);
        true
    }

    /// `/fork` 派生所需的会话快照（消息前缀 + 标题/模型/压缩状态/父会话）
    fn snapshot_for_fork(&self, messages: Vec<ChatMessage>) -> ForkSnapshot {
        ForkSnapshot {
            messages,
            parent_session_id: self.session_id.clone(),
            title: self
                .session_title
                .clone()
                .or_else(|| commands::default_title(&self.messages))
                .map(|t| format!("{t} (fork)")),
            model: self.model_name.clone(),
            project_root: self.executor.context().working_dir.clone(),
            context_snapshot: self.context_snapshot.clone(),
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
        } else if self.keymap.is(&key, TuiAction::CyclePermission) {
            self.cycle_permission_mode();
        } else if self.keymap.is(&key, TuiAction::ToggleThinking) {
            self.toggle_thinking();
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
            // 插话和弦的第一键：Ctrl+X。有选区时它仍是剪切（既有语义不能丢）；
            // 没有选区时才进入前缀态，等下一个 Ctrl+S。
            if self.input_selection_range().is_none() {
                self.interject_armed = true;
                self.set_status_flash("插话：再按 Ctrl+S 立即注入当前任务（其它键取消）");
                return true;
            }
            self.interject_armed = false;
            self.cut_input_selection();
            return true;
        }
        // 插话和弦的第二键：Ctrl+S。仅在 Ctrl+X 之后成立——否则 Ctrl+S 保持
        // 既有「发送」语义（编辑态主发送键之一）。生成中 / 空闲、输入 / 排队
        // 四种情况统一交给 interject_message，避免两条分支语义漂移。
        if self.interject_armed
            && key.code == KeyCode::Char('s')
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT)
        {
            self.interject_armed = false;
            self.invalidate_completion();
            self.interject_message(tx.clone());
            return true;
        }
        // 前缀态是「一键有效」：任何其它按键都撤销它，恢复到普通编辑行为。
        if self.interject_armed {
            self.interject_armed = false;
        }

        if self.keymap.is(&key, TuiAction::Interject) {
            // 插话主键（Ctrl+Enter）：生成中立即注入运行中任务（输入空时取队头
            // 排队指令），空闲时退回普通发送——语义统一在 interject_message。
            self.invalidate_completion();
            self.interject_message(tx.clone());
        } else if self.keymap.is(&key, TuiAction::Send) {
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
        } else if self.keymap.is(&key, TuiAction::CyclePermission) {
            self.cycle_permission_mode();
        } else if self.keymap.is(&key, TuiAction::ToggleThinking) {
            self.toggle_thinking();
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
        } else if self.keymap.is(&key, TuiAction::DeleteWordForward) {
            self.invalidate_completion();
            self.delete_word_forward();
        } else if self.keymap.is(&key, TuiAction::DeleteForward) {
            self.invalidate_completion();
            self.delete_char_forward();
        } else if self.keymap.is(&key, TuiAction::KillToEnd) {
            self.invalidate_completion();
            self.kill_to_end();
        } else if self.keymap.is(&key, TuiAction::KillToStart) {
            self.invalidate_completion();
            self.kill_to_start();
        } else if self.keymap.is(&key, TuiAction::Yank) {
            self.invalidate_completion();
            self.yank();
        } else if self.keymap.is(&key, TuiAction::YankPop) {
            self.invalidate_completion();
            self.yank_pop();
        } else if self.keymap.is(&key, TuiAction::HistorySearch) {
            self.invalidate_completion();
            self.open_history_search();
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

    /// 非剪切类编辑收口：打断连续剪切的合并（打字/删字符/粘贴/撤销/历史
    /// 回填/补全写回都算），并作废 Alt+Y 轮换锚点。四个剪切动作不走这里。
    fn note_non_kill_edit(&mut self) {
        self.last_kill = false;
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
        // 连续 Ctrl+W 合并成一条（prepend：先剪的词排在前面），Ctrl+Y 一次贴回整段
        self.kill_ring.push_directed(cut, true, self.last_kill);
        self.last_kill = true;
    }

    /// Alt+D / Alt+Delete：删掉光标后一个词，剪下的内容进 kill ring
    fn delete_word_forward(&mut self) {
        self.clear_input_selection();
        let from = self.cursor_position;
        let to = tui_edit::snap_out_of_marker(
            &self.input,
            tui_edit::word_end(&self.input, self.cursor_position),
        );
        if from >= to {
            return;
        }
        self.record_undo();
        let cut = tui_edit::cut(&mut self.input, &mut self.cursor_position, from, to);
        self.kill_ring.push_directed(cut, false, self.last_kill);
        self.last_kill = true;
    }

    /// Delete / Shift+Delete / Ctrl+D：删除光标后的一个字符（有选区时删选区）。
    ///
    /// 此前编辑态完全没有前向删除键：Delete 在多数终端会落到字符分支被吞掉，
    /// 用户只能先把光标移到目标后面再 Backspace。
    fn delete_char_forward(&mut self) {
        self.note_non_kill_edit();
        if let Some(range) = self.take_input_selection() {
            self.record_undo();
            self.input.replace_range(range.clone(), "");
            self.cursor_position = range.start;
            return;
        }
        if self.cursor_position >= self.input.len() {
            return;
        }
        self.record_undo();
        let from = self.cursor_position;
        if let Some((_, end)) = tui_edit::marker_starting_at(&self.input, from) {
            self.input.drain(from..end);
            return;
        }
        let to = tui_edit::step_right(&self.input, from);
        self.input.drain(from..to);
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
        self.kill_ring.push_directed(cut, false, self.last_kill);
        self.last_kill = true;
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
        self.kill_ring.push_directed(cut, true, self.last_kill);
        self.last_kill = true;
    }

    /// Ctrl+Y：把最近剪掉的那段贴回光标处
    fn yank(&mut self) {
        self.note_non_kill_edit();
        self.clear_input_selection();
        let Some(chunk) = self.kill_ring.peek().map(str::to_string) else {
            return;
        };
        self.record_undo();
        let start = self.cursor_position;
        tui_edit::insert(&mut self.input, &mut self.cursor_position, &chunk);
        self.last_yank = Some((start..self.cursor_position, 0));
    }

    /// Alt+Y：轮换粘贴更早的剪切片段（Emacs `yank-pop`）
    ///
    /// 只有紧接 Ctrl+Y 之后、且那次插入的文本仍原样在缓冲里时才替换——用户
    /// 已经继续编辑过就当作普通按键，不误删无关文本。
    fn yank_pop(&mut self) {
        self.note_non_kill_edit();
        let Some((range, idx)) = self.last_yank.clone() else {
            self.set_status_flash("先 Ctrl+Y 粘贴，再用 Alt+Y 轮换");
            return;
        };
        // 两个端点都必须落在字符边界上：`yank` 记下的是插入前的字节区间，
        // 用户随后删除/编辑可能让区间末尾落进多字节字符内部（如先粘贴 "ab"
        // 再 Backspace 删掉 'b'，range.end 就指向中文字符的中间字节）。
        // 只校验 start 会在下面 `self.input[range.clone()]` 处 panic。
        if range.end > self.input.len()
            || !self.input.is_char_boundary(range.start)
            || !self.input.is_char_boundary(range.end)
        {
            self.last_yank = None;
            self.set_status_flash("已编辑过，Alt+Y 轮换不可用");
            return;
        }
        let current = self.kill_ring.get(idx).unwrap_or_default().to_string();
        if self.input[range.clone()] != current {
            self.last_yank = None;
            self.set_status_flash("已编辑过，Alt+Y 轮换不可用");
            return;
        }
        let total = self.kill_ring.len();
        if total <= 1 {
            self.set_status_flash("剪切环里没有更早的片段");
            return;
        }
        let next = (idx + 1) % total;
        let Some(replacement) = self.kill_ring.get(next).map(str::to_string) else {
            return;
        };
        self.clear_input_selection();
        self.record_undo();
        self.input.replace_range(range.clone(), &replacement);
        self.cursor_position = range.start + replacement.len();
        self.last_yank = Some((range.start..self.cursor_position, next));
    }

    /// Ctrl+Z：撤销上一次改动输入文本的操作
    fn undo_edit(&mut self) {
        self.note_non_kill_edit();
        if let Some((text, cursor)) = self.undo_stack.undo() {
            self.clear_input_selection();
            self.input = text;
            self.cursor_position = cursor;
        }
    }

    /// 发送成功后清空输入框，并同步清掉磁盘上的草稿
    ///
    /// 只把 `input` 清空还不够：节流窗口内的旧内容可能已经写进了草稿文件，
    /// 重启后会「恢复」一条早就发出去的指令。这里立即写空（= 删草稿文件）。
    fn clear_input_after_send(&mut self) {
        self.note_non_kill_edit();
        self.clear_input_selection();
        self.input.clear();
        self.cursor_position = 0;
        // 折叠粘贴的原文寄存同步丢弃：草稿已作废，占位块没有别处要用
        self.write_input_draft("");
    }

    /// 在光标位置插入字符（有选区时替换选区，单帧撤销）
    fn insert_char(&mut self, c: char) {
        self.note_non_kill_edit();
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
        // 徽标空闲计时：粘贴也是用户输入，重置「3 分钟无输入」基准。
        self.splash.note_input(std::time::Instant::now());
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
        self.note_non_kill_edit();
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

    /// 粘贴突发里的 Enter：插入换行，而不是提交消息。
    ///
    /// Windows 的 crossterm 没有 `Event::Paste`（Win32 控制台输入没有 ANSI
    /// 解析器），终端粘贴的每个换行都会作为 Enter 到达；[`PasteBurst`] 用
    /// 按键间隔识别出这类 Enter 后走这里。与 [`Self::handle_paste`] 的门控
    /// 一致：审批挂起 / 非编辑态一律吞掉。
    fn handle_pasted_newline(&mut self) {
        // 与 handle_paste 一致：粘贴也算用户输入，重置「3 分钟无输入」基准。
        self.splash.note_input(std::time::Instant::now());
        if self.pending_approval.is_some() || self.input_mode != InputMode::Editing {
            return;
        }
        self.invalidate_completion();
        self.note_non_kill_edit();
        self.record_undo();
        if let Some(range) = self.take_input_selection() {
            self.input.replace_range(range.clone(), "");
            self.cursor_position = range.start;
        }
        tui_edit::insert(&mut self.input, &mut self.cursor_position, "\n");
    }

    /// 删除光标前一个字符（有选区先删选区；占位符按整段删除）
    fn delete_char(&mut self) {
        self.note_non_kill_edit();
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
        // 同一开关同步派生 B：submit_message 每轮用 self.config 装配引擎，
        // engine_adapter 读 config.agent.plan_mode 决定提示词注入 / 批次拦截 /
        // 计划写盘。此前只写上面的 C（工具层），切换后 B 仍是启动旧值，
        // 与 REPL「一个开关同时派生 B+C」的口径不一致。
        self.config.agent.plan_mode = self.plan_mode;
    }

    /// 循环切换权限模式（Shift+Tab）：strict → recommended → relaxed → full → strict
    ///
    /// 只热切换本会话（executor 句柄 + config 副本），**不落盘**：快速试一档
    /// 放宽不该悄悄变成永久配置，尤其是 `full`（全自动放行）。要持久化仍走
    /// `/permissions mode`，它写 config.toml 并与 GUI 设置页互通。
    fn cycle_permission_mode(&mut self) {
        let next = match self.config.agent.permission_mode.as_str() {
            "strict" => "recommended",
            "recommended" => "relaxed",
            "relaxed" => "full",
            "full" => "strict",
            // 空串/未知值（旧配置或内存直构）先落回默认「推荐」，不跳到最严档
            _ => "recommended",
        };
        self.set_permission_mode(next);
    }

    /// 切换 Diff 面板「全量/截断」视图（Ctrl+O）
    ///
    /// 长 diff 被 `DIFF_CLIP`（24 行）折叠时，打开此开关让对话流与 Diff 面板
    /// 都渲染全量 diff；再按一次回到截断态。与单卡展开态正交：它只解
    /// 「diff 被折叠」这一件事，不影响非写文件类卡片。
    fn toggle_diff_full(&mut self) {
        self.diff_full = !self.diff_full;
        self.set_status_flash(if self.diff_full {
            "Diff 已切换为全量视图（再按一次回到截断）"
        } else {
            "Diff 已回到截断视图"
        });
    }

    /// 折叠/展开思考块（Ctrl+T 与 `/thoughts` 同源）
    ///
    /// 只影响展示层：模型照常推理、思考内容仍随消息持久化（`reasoning_content`），
    /// 只是对话流与实时区不再绘制它们，屏幕留给正文与工具卡片；历史消息保留
    /// 一行「已折叠」占位（字数 + 展开方式），实时段保留「思考中」状态行。
    fn toggle_thinking(&mut self) {
        self.hide_thinking = !self.hide_thinking;
        // 全局展开后单条展开状态无意义（都看得见）；全局折叠时从「全部收起」
        // 重新开始，避免上一轮的展开集合让新折叠看起来没生效。
        self.expanded_thinking.clear();
        self.set_status_flash(if self.hide_thinking {
            "已折叠思考块（Ctrl+T 或 /thoughts 展开）"
        } else {
            "已展开思考块"
        });
    }

    /// 清屏
    fn clear_screen(&mut self) {
        self.messages.clear();
        self.sig_memo.borrow_mut().valid = false;
        self.archived_messages.clear();
        self.pending_archived.clear();
        self.compaction_notices.clear();
        self.local_commands.clear();
        // 插话回显属于本端展示，清屏后不该继续挂在新对话上
        self.interjections.clear();
        self.reply_in_flight = false;
        // 清屏/换会话：压缩状态行属于旧对话的进行中状态，必须一起撤。
        self.compaction_inflight = false;
        self.current_output.clear();
        self.tool_calls.clear();
        self.focused_card = None;
        self.expanded_cards.clear();
        self.stream_tool_preview.clear();
        self.diff_content.clear();
        self.total_prompt_tokens = 0;
        self.total_completion_tokens = 0;
        self.total_cache_read_tokens = 0;
        self.total_cache_creation_tokens = 0;
        self.turn_started_at = None;
        self.turn_prompt_tokens = 0;
        self.turn_completion_tokens = 0;
        self.turn_cache_read_tokens = 0;
        self.turn_cache_creation_tokens = 0;
        self.turn_summary = None;
        self.expanded_thinking.clear();
        self.turn_tool_calls = 0;
        self.turn_tool_failures = 0;
        self.turn_files.clear();
        self.turn_saw_task_steps = false;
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
            AppEvent::InferenceStarted => {
                self.reply_in_flight = true;
                // 压缩已结束（core 压缩完紧接着进入下一轮推理）：撤掉压缩状态行。
                self.compaction_inflight = false;
                // 一轮内出现工具调用后，status 会停在 ToolCalling；下一次推理
                // 开始（模型继续生成 token）时必须复位回 Generating，否则实时
                // 状态行与底栏会一直误报「工具执行中」。子代理批次仍在飞时
                // 保持 WaitingAsync，等结果回填后的下一轮再复位。
                if self.async_inflight.is_empty() {
                    self.status = AppStatus::Generating;
                }
            }
            AppEvent::StreamToken(token) => {
                // 正文 token 不再清空思考区：思考要留到 StreamDone 时随
                // assistant 消息落进历史，中途清掉就永远丢了（用户实测：
                // 一结束只剩工具卡片，思考全消失）。思考行与正文行在尾部
                // 本来就分段渲染，同时可见是正确的展示形态。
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
                // ToolCallStart 创建（那时才有引擎给出的 call_id 与挂靠的
                // assistant 消息下标）。delta 的 index 是本轮响应内的序号，
                // 预览区按它对位。
                let id = id.filter(|s| !s.is_empty());
                while self.stream_tool_preview.len() <= index as usize {
                    self.stream_tool_preview.push(ToolCallStatus {
                        call_id: String::new(),
                        msg_index: 0,
                        name: String::new(),
                        args_summary: String::new(),
                        intent: String::new(),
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
                    // 流式预览也先显示目的：此时 JSON 还没收全，靠半截扫描
                    tc.intent = crate::tool_intent::extract(&tc.args_summary);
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
                // 思考内容转正：随本轮 assistant 消息落进展示历史。此前这里直接
                // 清空，思考只在流式阶段可见、结束时即消失（只有工具卡片留下）。
                // 权威历史里的 reasoning_content 由 core 另行写入；这里保证
                // `MessagesSynced` 之前界面也不丢。
                let reasoning = std::mem::take(&mut self.current_thinking);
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

                    let mut assistant_msg = if completed_tool_calls.is_empty() {
                        ChatMessage::assistant(&self.current_output)
                    } else {
                        ChatMessage::assistant_with_tools(
                            &self.current_output,
                            completed_tool_calls.clone(),
                        )
                    };
                    if !reasoning.trim().is_empty() {
                        assistant_msg.reasoning_content = Some(reasoning);
                    }
                    self.messages.push(assistant_msg);
                    self.reply_in_flight = false;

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
                self.turn_tool_calls += 1;
                self.turn_files.on_call_started(&call_id, &name, &args);
                // 挂靠键：此刻最后一条**展示消息**就是刚入列的 assistant
                //（StreamDone/InferenceComplete 先 push、ToolCallStart 后到）。
                // 口径只数 user/assistant（见 `display_messages`）：权威历史里的
                // tool 行、压缩摘要 system、本端通知都**不占下标**，压缩归档也不
                // 移动它。本端通知（`[系统]`）必须跳过——它常在两轮之间插入，
                // 若当成「刚入列的 assistant」，卡片会挂到上一条真实消息下。
                // 兜底：尾部不是 assistant（非流式回退补 push 前的间隙）时指向
                // 下一条的位置，与旧口径一致，保证卡片分组键稳定。
                let last_real = self
                    .messages
                    .iter()
                    .rev()
                    .find(|m| !is_local_display_message(m));
                let msg_index = match last_real {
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
                    intent: crate::tool_intent::extract(&args),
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
                tool_name,
                success,
                content,
                duration_ms,
            } => {
                // 尝试解析 Diff 内容（在移动 content 之前）
                self.try_parse_diff(&content);

                // 本轮摘要：失败计数与「改了几个文件/多少行」都按结果回填时收集。
                // 卡片本身跨轮保留（见 submit_message 注释），所以不能靠扫
                // `tool_calls` 反推本轮范围，必须在这里累计（与 REPL 共用口径）。
                if !success {
                    self.turn_tool_failures += 1;
                }
                self.turn_files
                    .on_call_finished(&call_id, &tool_name, success, &content);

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
                    // v1.0.655：保留 write_file 匹配历史会话事件。
                    if matches!(tc.name.as_str(), "edit_file" | "write_file") {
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
                // 后台异步任务（子代理批次）真实结果回填：从在飞清单移除；
                // 全部回填完，状态才离开 WaitingAsync。
                if self.async_inflight.iter().any(|id| id == &call_id) {
                    self.async_inflight.retain(|id| id != &call_id);
                    if self.async_inflight.is_empty() && self.status == AppStatus::WaitingAsync {
                        self.status = AppStatus::ToolCalling;
                    }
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
            AppEvent::AsyncToolDispatched {
                call_id,
                tool_name,
                placeholder,
            } => {
                // 占位结果不代表完成：卡片保持进行中，call_id 记入在飞清单；
                // 真实结果回填（ToolCallResult 同 call_id）时才移除，本轮才收尾。
                self.async_inflight.push(call_id.clone());
                if let Some(tc) = self
                    .tool_calls
                    .iter_mut()
                    .rev()
                    .find(|tc| tc.call_id == call_id)
                {
                    tc.output_tail
                        .push_back(("system".to_string(), placeholder.clone()));
                    while tc.output_tail.len() > OUTPUT_TAIL_MAX {
                        tc.output_tail.pop_front();
                    }
                }
                self.status = AppStatus::WaitingAsync;
                self.push_notice(&format!("⏳ 已派出 {tool_name}，正在等待子代理返回结果……"));
            }
            AppEvent::InferenceComplete {
                content,
                tool_calls,
            } => {
                // 后台异步任务（子代理批次）在飞时，本轮尚未真正结束：不提前
                // 定格「已完成」，等结果回填后的下一个 InferenceComplete 才收尾。
                let was_inflight = !self.async_inflight.is_empty();
                if !was_inflight {
                    self.finish_turn("已完成", true);
                }
                // 与 StreamDone 同口径：思考随消息留存，不能直接丢。
                // 非流式回退路径的 Thinking 事件同样会累进 `current_thinking`。
                let reasoning = std::mem::take(&mut self.current_thinking);
                // 非流式推理完成
                // 流式路径（StreamDone）已组装 assistant 消息，此处会收到空的 InferenceComplete，
                // 跳过空内容避免重复推入空气泡
                if !content.is_empty() || !tool_calls.is_empty() {
                    let mut assistant_msg = if tool_calls.is_empty() {
                        ChatMessage::assistant(&content)
                    } else {
                        ChatMessage::assistant_with_tools(&content, tool_calls)
                    };
                    if !reasoning.trim().is_empty() {
                        assistant_msg.reasoning_content = Some(reasoning);
                    }
                    self.messages.push(assistant_msg);
                }
                self.current_output.clear();
                self.reply_in_flight = false;
                if was_inflight {
                    // 挂起态：在飞任务未回填完，保持 WaitingAsync，本轮不收尾；
                    // is_generating 保持 true（后台批还在跑，用户不应发新消息）
                    self.status = AppStatus::WaitingAsync;
                } else {
                    self.is_generating = false;
                    self.status = AppStatus::Idle;
                }
            }
            AppEvent::SessionAutoTitled { session_id, title } => {
                self.auto_title_inflight = false;
                // 空 title = 后台失败/超时的清标记回投，不改标题。
                // 会话可能已切走：只认仍是当前会话的结果。
                if !title.is_empty() && self.session_id.as_deref() == Some(session_id.as_str()) {
                    self.session_title = Some(title.clone());
                    crate::terminal_title::sync_terminal_title(
                        crate::terminal_title::CliSurface::Tui,
                        self.session_title.as_deref(),
                    );
                    self.push_notice(&format!("✏️ 会话已命名：{title}"));
                }
            }
            AppEvent::Usage {
                prompt_tokens,
                completion_tokens,
                cache_read_tokens,
                cache_creation_tokens,
            } => {
                let prompt = u64::from(prompt_tokens);
                let completion = u64::from(completion_tokens);
                let cache_read = u64::from(cache_read_tokens);
                let cache_creation = u64::from(cache_creation_tokens);
                // 本轮用于完成总结，累计用于 Token 面板 / `/status`。
                // 之前只有 turn_* 被累加，total_* 初始化后从未更新——
                // Token 面板与实际会话统计因此恒为 0。
                self.turn_prompt_tokens += prompt;
                self.turn_completion_tokens += completion;
                self.turn_cache_read_tokens += cache_read;
                self.turn_cache_creation_tokens += cache_creation;
                self.total_prompt_tokens += prompt;
                self.total_completion_tokens += completion;
                self.total_cache_read_tokens += cache_read;
                self.total_cache_creation_tokens += cache_creation;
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
                self.reply_in_flight = false;
                // 本轮引擎已收口：压缩不可能还在飞，兜底撤掉压缩状态行。
                self.compaction_inflight = false;
                // 权威历史就位＝本轮引擎已收口（`MessagesSynced` 只在 run_turn
                // 返回后发一次，异步收尾/放弃都发生在这之前）。若在飞清单仍有
                // 条目，只能是完成事件丢失或 call_id 失配：这里强制清空并收尾，
                // 避免界面永久停在「等待子代理返回结果」把后续消息全推进队列。
                if !self.async_inflight.is_empty() {
                    tracing::warn!(
                        "MessagesSynced 时仍有 {} 个异步任务在飞，按已收口清空",
                        self.async_inflight.len()
                    );
                    self.async_inflight.clear();
                    if self.status == AppStatus::WaitingAsync {
                        self.finish_turn("已完成", true);
                        self.is_generating = false;
                        self.status = AppStatus::Idle;
                    }
                }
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
                // 与压缩摘要 system 都不计数。中途压缩会截掉前缀并可能改写保留段
                // 内容，原来按创建时刻记下的下标不再保证指向发起该调用的消息，
                // 故同步后按 `call_id` 对齐到权威历史（及本轮并入的归档）里的
                // assistant.tool_calls，避免旧卡片漂到收尾总结消息下面。
                self.messages = msgs;
                self.flush_pending_archived();
                self.remap_card_indices_to_display();
                self.sig_memo.borrow_mut().valid = false;
                // 压缩状态跨轮回存：引擎本轮结束已把最新快照发布到槽里，
                // 下一轮 `submit_message` 再灌回新引擎。若不取回，下一轮
                // 压缩水位与冷却闸门归零（长任务反复压缩 / 摘要反复重写）。
                if let Ok(guard) = self.context_snapshot_store.try_read() {
                    if guard.is_some() {
                        self.context_snapshot = guard.clone();
                    }
                }
                // 插话收口：权威历史刚刚替换完，这是唯一可靠的收口点
                // （core 在所有退出路径（含取消）之后只发一次 MessagesSynced）。
                self.finalize_interjections();
                // 每轮收尾落盘（权威历史就位后，成功/失败/取消都保存）：
                // 与 GUI/REPL 的轮次收尾保存同语义。此前 TUI 只在 /save 与
                // 退出时写盘，进程中途崩溃/被杀整轮对话全丢。
                // 必须 spawn_blocking + block_on 同步等写盘完成（与 REPL
                // 同序）：随后的 AI 概括 spawn 只认已存在的会话文件，
                // 两个独立 tokio::spawn 无顺序保证会让概括偶发跳过。
                // 写盘是毫秒级本地 IO，不显著阻塞渲染。
                self.persist_turn_blocking();
                // AI 概括会话名在落盘之后触发（而非 InferenceComplete）：
                // 权威历史已就位，会话文件已存在（首条 user 消息在压缩/
                // 续接场景下以权威历史为准）。
                self.maybe_spawn_auto_title();
            }
            AppEvent::MessagesArchived(dropped) => {
                // 压缩裁掉的旧消息只进展示归档：它们已经不在下一轮请求里，
                // 但用户上滚时仍应看得见。先暂存，等本轮 `MessagesSynced`
                // 收口、`messages` 真正去掉这批前缀时再并入归档（理由见
                // `pending_archived` 字段注释）。
                self.pending_archived.extend(dropped);
                // 压缩把实时消息挪进归档段后展示下标可能整体平移，单条展开的
                // 记账随之失效；统一收回「全部折叠」，避免展开到别的消息上。
                self.expanded_thinking.clear();
            }
            AppEvent::CompactionNotice(text) => {
                // 压缩提示独立保存：MessagesSynced 会整体替换 messages，放那里
                // 会被冲掉。渲染层把它插在归档段与实时段之间（压缩发生的时点）。
                // 压缩已完成 → 撤掉「⟳ 压缩上下文中」状态行（否则压缩后没有
                // 下一轮推理时会留下永久转圈）。
                self.compaction_inflight = false;
                self.compaction_notices.push(text);
            }
            AppEvent::CommandNotice(text) => {
                // 压缩进度是**在途状态**，不是完成通知：core 在压缩开始时发
                // `Warning("正在压缩上下文...")`，旧实现把它当系统通知落进对话区，
                // 得到一条永远静止的「[系统] 正在压缩上下文...」——压缩结束后还
                // 留在历史里。这里只置状态位，交给 `live_status_row` 画成
                // 「⟳ 压缩上下文中 ⠋」动画行（帧号推进即重绘）。
                if text.starts_with("正在压缩上下文") {
                    self.compaction_inflight = true;
                    self.follow_to_bottom();
                } else {
                    self.push_notice(&text);
                }
            }
            AppEvent::DshRuntimeReloaded {
                notice,
                skills_metadata,
                hook_manager,
            } => {
                // DSH 安装后热重载收口：换掉 Skills 元数据与 HookManager 句柄，
                // 下一轮 build_engine 即用新装技能/hooks（与 REPL
                // reload_plugin_runtime 对 AgentLoop 的 set_skills_metadata /
                // set_hook_manager 同义）。
                self.skills_metadata = skills_metadata;
                self.hook_manager = hook_manager;
                self.push_notice(&notice);
            }
            AppEvent::ManualCompactDone {
                messages,
                archived,
                before,
                after,
                snapshot,
            } => {
                self.compaction_inflight = false;
                // 手动压缩（空闲路径）收口：与引擎压缩 Keep 同一形状——
                // 旧前缀进归档（上滚可见），权威历史整体替换，压缩提示落
                // compaction_notices（不随 messages 替换丢失）。
                self.compact_inflight = false;
                // 展示层只要真实对话；system（含摘要信封）留在历史里供下一轮
                // `set_messages` 回填，不进入渲染。
                self.messages = messages;
                // 先去重暂存（必须用**替换后**的 messages 判定仍在历史里的项），
                // 再并入本次手动压缩的归档前缀。
                self.flush_pending_archived();
                if !archived.is_empty() {
                    self.archived_messages.extend(archived);
                }
                self.remap_card_indices_to_display();
                self.sig_memo.borrow_mut().valid = false;
                self.compaction_notices
                    .push(format!("⟳ 上下文已压缩：{before} → {after} 条消息"));
                if let Some(snap) = snapshot {
                    // 同步到槽：引擎下一轮会从这里灌回，压缩计数与摘要保持一致。
                    self.context_snapshot = Some(snap.clone());
                    if let Ok(mut guard) = self.context_snapshot_store.try_write() {
                        *guard = Some(snap);
                    }
                }
                self.persist_turn_blocking();
            }
            AppEvent::ManualCompactFinished(text) => {
                // 压缩未落地（无需压缩 / Hook 拒绝 / LLM 失败）：历史保持不变，
                // 但必须解除在途标记，让排队的 follow-up 能继续提交。
                self.compact_inflight = false;
                // 手动压缩的进度警告同样置了压缩在途位，这里一并撤掉。
                self.compaction_inflight = false;
                if !text.is_empty() {
                    self.push_notice(&text);
                }
            }
            AppEvent::LocalCommandFinished {
                exclude_from_context,
                result,
            } => {
                self.finish_local_command(exclude_from_context, &result);
            }
            AppEvent::UpdateInstalled { version } => {
                // 打开期间周期检查已自动装好（staging 完成）。底栏常驻「已装·
                // 重启可应用」，并推一次 toast——用户此刻在操作，必须有一次性
                // 可见确认，不能只改底栏（底栏在窄终端可能让位不可见）。
                if version.trim_start_matches('v') != env!("CARGO_PKG_VERSION") {
                    // 周期任务每轮重报同版本 Installed：不再重复刷 toast；
                    // 更高版本到达时覆盖旧快照（staging 多版本并存，apply 取最高）。
                    let version_changed =
                        self.update_installed.as_deref() != Some(version.as_str());
                    self.update_installed = Some(version.clone());
                    self.update_notice = None; // 已装就不再提示「仅可用」
                    self.update_install_failure = None; // 装好后失败快照作废
                    if version_changed {
                        self.push_notice(&format!("SinoCode v{version} 已装，重启可应用"));
                    }
                }
            }
            AppEvent::UpdateInstallFailed { version, reason } => {
                // 自动安装失败：底栏保留「可用」提示，toast 给失败原因 + 手动更新入口。
                // 下个周期（25 分钟）自动重试；用户也可自行从 release 页下载安装。
                if version.trim_start_matches('v') != env!("CARGO_PKG_VERSION") {
                    // 同版本+同原因的重报去重：持续断网时每个周期都会失败，
                    // 不能每 25 分钟刷一条一模一样的失败提示（口径对齐
                    // UpdateCheckFailed 的首次一次性提示）；原因变化仍要可见。
                    let failure_changed = self.update_install_failure.as_ref()
                        != Some(&(version.clone(), reason.clone()));
                    self.update_notice = Some(version.clone());
                    self.update_install_failure = Some((version.clone(), reason.clone()));
                    if failure_changed {
                        self.push_notice(&format!(
                            "SinoCode v{version} 自动安装失败（{reason}）。可手动更新：https://github.com/chydroid/sinocode/releases"
                        ));
                    }
                }
            }
            AppEvent::UpdateCheckFailed { reason } => {
                // 检查失败（拿不到 release 列表）：一次性对话区通知，让用户知道
                // 「自动更新没在工作」而不是误以为已是最新（2026-12-24 事故：
                // MITM 代理换发证书 → UnknownIssuer → 周期任务把 Err 静默吞掉，
                // 用户数周无感知）。发送侧只发首次失败，这里无需再去重。
                self.push_notice(&format!(
                    "更新检查失败（{reason}）。每 25 分钟自动重试；可手动更新：https://github.com/chydroid/sinocode/releases"
                ));
            }
            AppEvent::TaskSteps { steps, current } => {
                // 只回灌展示快照：todo_write 的状态权威在 core AgentLoop，
                // 这里的赋值不触碰 messages/推理任务，查看动作零副作用。
                // 空 steps 是 core 在「新任务/清空」时发的重置事件，照单全收。
                self.task_steps = steps;
                self.task_current = current;
                // 只有本轮真的收到过清单快照，完成摘要才报待办进度
                // （否则会把历史任务的清单当成本轮成果）
                self.turn_saw_task_steps = true;
            }
            AppEvent::GoalUpdated {
                condition,
                criteria_evaluations,
            } => {
                // 只回灌展示快照（弹窗底部目标行 + /goal status）。目标权威
                // 在 core：宿主 /goal set 的目标经 EngineTurnConfig 注入，
                // 模型 create_goal 的目标由 core 按历史恢复；None = 已清除。
                self.goal_condition = condition;
                self.goal_evaluations = criteria_evaluations;
            }
            AppEvent::SubagentStep {
                name,
                action,
                completed,
                total,
            } => {
                // 面板一行一个子代理：同名只更新（顺序按首次出现稳定），
                // 新名字追加。启动事件先到，所以行在子代理一开始工作就出现。
                self.upsert_subagent(name, action, completed, total);
            }
            AppEvent::SubagentFinished { name } => {
                // 完成即移除：没有正在工作的子代理时面板收成 0 行、恢复原状。
                // 成败与结论由主流程的工具卡片展示，这里不重复。
                self.subagents.retain(|r| r.name != name);
            }
            AppEvent::SessionLoaded {
                session_id,
                title,
                messages,
                project_root,
                context_snapshot,
            } => {
                self.messages = messages;
                self.sig_memo.borrow_mut().valid = false;
                // 换会话必须换压缩状态：旧会话的摘要/水位不能带进新会话，
                // 新会话落盘的快照要灌回下一轮引擎。
                self.context_snapshot = context_snapshot;
                if let Ok(mut guard) = self.context_snapshot_store.try_write() {
                    *guard = self.context_snapshot.clone();
                }
                // 换会话 = 换整套展示历史：上一个会话的压缩归档/提示不能带进来
                self.archived_messages.clear();
                self.pending_archived.clear();
                self.compaction_notices.clear();
                // 单条展开按「展示消息下标」记账，换会话后下标整体失效
                self.expanded_thinking.clear();
                // 本地命令记录属于上一个会话的本端展示，不跨会话携带
                self.local_commands.clear();
                // 插话回显同理：跨会话残留会让用户在新会话里看到自己没说过的话
                self.interjections.clear();
                self.reply_in_flight = false;
                // 压缩在途状态属于旧会话的进行中动作，不能带进新会话
                self.compaction_inflight = false;
                // 任务清单快照同样属于上一个会话；本会话下次 todo_write 会重灌
                self.task_steps.clear();
                self.task_current = 0;
                // 目标快照同理：本会话的目标由下一轮 run_turn 入口的
                // restore_goal_condition_from_history + GoalUpdated 重建
                self.goal_condition = None;
                self.goal_evaluations.clear();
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
                // 换会话后窗口标题立即跟随会话标题（无标题则回落到默认）。
                crate::terminal_title::sync_terminal_title(
                    crate::terminal_title::CliSurface::Tui,
                    self.session_title.as_deref(),
                );
                // 会话归属的项目根与当前目录不同时，整套运行时（executor /
                // 白名单 / 沙箱 / 子代理 / 键位）都要跟着切——否则恢复出来的
                // 历史属于 A 项目，后续工具调用却还落在 B 项目。
                let switched = self.switch_project_root(project_root.as_deref());
                let title = title.unwrap_or_else(|| "(无标题)".to_string());
                let mut notice = format!(
                    "已恢复会话 {session_id}（{title}，{} 条消息）。",
                    self.messages.len()
                );
                if switched {
                    notice.push_str(&format!(
                        "\n工作目录已切换到 {}。",
                        self.project_dir.display()
                    ));
                }
                self.push_notice(&notice);
            }
            AppEvent::ContinuationLoaded {
                session_id,
                title,
                messages,
            } => {
                self.continuation_candidate = None;
                self.messages = messages;
                self.sig_memo.borrow_mut().valid = false;
                self.archived_messages.clear();
                self.pending_archived.clear();
                self.compaction_notices.clear();
                self.local_commands.clear();
                self.interjections.clear();
                self.reply_in_flight = false;
                self.task_steps.clear();
                self.task_current = 0;
                self.goal_condition = None;
                self.goal_evaluations.clear();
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
                crate::terminal_title::sync_terminal_title(
                    crate::terminal_title::CliSurface::Tui,
                    self.session_title.as_deref(),
                );
                self.push_notice(&format!(
                    "已接续上一会话 {session_id}（{} 条消息）。",
                    self.messages.len()
                ));

                let Some((text, record)) = self.pending_continuation.take() else {
                    return;
                };
                let tx = match self.event_tx.clone() {
                    Some(tx) => tx,
                    None => return,
                };
                self.submit_message(text, record, tx);
            }
            AppEvent::ContinuationLoadFailed(error) => {
                self.push_notice(&format!(
                    "载入上一会话失败，已按新任务发送：{error}。可改用 /resume 手动恢复。"
                ));
                let Some((text, record)) = self.pending_continuation.take() else {
                    return;
                };
                let tx = match self.event_tx.clone() {
                    Some(tx) => tx,
                    None => return,
                };
                self.submit_message(text, record, tx);
            }
            AppEvent::SessionPickerReady { sessions } => {
                if sessions.is_empty() {
                    self.push_notice("暂无可恢复的历史会话。用 /save 保存当前会话后可再 /resume。");
                } else {
                    // 渲染按项目分组展示，光标/数字跳选/回车加载必须都按同一顺序：
                    // 这里先按分组扁平化重排，否则分组后高亮项与回车加载项错位。
                    let ordered: Vec<_> =
                        sinocode_core::session_store::group_sessions_by_project(&sessions)
                            .into_iter()
                            .flat_map(|g| g.sessions)
                            .collect();
                    self.session_picker = Some(SessionPicker::new(ordered));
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
            AppEvent::SessionTreeMessagesReady { index } => {
                // 消息正文索引异步回填：只影响 type-to-search 的过滤结果，
                // 树浏览器已打开时重建（光标按 id 保持），未打开则丢弃。
                if let Some(tree) = self.session_tree.as_mut() {
                    tree.set_message_index(index);
                }
            }
            AppEvent::CompletionPoolReady { root, pool } => {
                self.at_pool_scan_inflight.set(false);
                let cwd = std::path::PathBuf::from(&self.executor.context().working_dir);
                // 工作目录已变：丢弃过时结果，下次触发时按新 root 重扫
                if root == cwd {
                    *self.at_pool_cache.borrow_mut() = Some((root, pool));
                    // 用户仍停在 `@` token 上而菜单尚未打开 → 现在补开/刷新
                    let cursor = self.cursor_position.min(self.input.len());
                    let (start, end) = complete::token_span(&self.input, cursor);
                    if self.input[start..end].starts_with('@') {
                        if self.completion.is_some() {
                            self.refresh_completion();
                        } else {
                            self.open_completion_menu();
                        }
                    }
                }
            }
            AppEvent::ConversationRestored { messages } => {
                self.restore_conversation(messages);
            }
            AppEvent::InferenceError(err) => {
                // 推理出错＝本轮终止，压缩状态行必须一起撤（否则永久转圈）。
                self.compaction_inflight = false;
                // 推理出错＝本轮引擎已终止，后台异步任务不会再回填完成事件
                // （apply_async_completion 随 AgentLoop 一起收尾）。在飞清单不清
                // 会永久残留：WaitingAsync 状态与「等待子代理返回结果」提示卡住，
                // 后续输入全部被排队。与 MessagesSynced 的强制清空同口径。
                if !self.async_inflight.is_empty() {
                    tracing::warn!(
                        "推理出错时仍有 {} 个异步任务在飞，按已收口清空",
                        self.async_inflight.len()
                    );
                    self.async_inflight.clear();
                }
                self.finish_turn("已出错", false);
                self.current_thinking.clear();
                self.status = AppStatus::Error;
                self.is_generating = false;
                self.reply_in_flight = false;
                self.messages
                    .push(ChatMessage::assistant(format!("[错误] {}", err)));
                self.current_output.clear();
            }
        }
    }

    /// 把暂存的压缩归档并入展示归档段（只在权威历史就位后调用）。
    ///
    /// 暂存里可能混入「其实仍在权威历史里」的消息（压缩收尾改写保留段后，
    /// core 侧的移除判定偏保守）：这类消息再进归档就会与实时段重复、把展示
    /// 下标推大。这里以 `messages` 现值为准做最后一次去重——仍在历史里的一律
    /// 丢弃，只把真正消失的旧消息并进归档。
    fn flush_pending_archived(&mut self) {
        if self.pending_archived.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_archived);
        let kept: Vec<ChatMessage> = pending
            .into_iter()
            .filter(|msg| {
                !self.messages.iter().any(|m| {
                    sinocode_core::agent::CompactionArchivedMsg::display_message_related(msg, m)
                })
            })
            .collect();
        if kept.is_empty() {
            return;
        }
        self.archived_messages.extend(kept);
        // 归档段增长 = 展示下标整体平移，单条思考展开的记账随之失效。
        self.expanded_thinking.clear();
    }

    /// 按展示序列重新对齐工具卡片的 `msg_index`（权威历史整体替换后必调）。
    ///
    /// `msg_index` 是**展示下标**（`display_messages()` 的 enumerate 口径，只数
    /// user/assistant）。卡片创建时记的是「当时最后一条展示消息」，中途压缩会
    /// 截掉历史前缀、压缩收尾还可能改写保留段正文，创建时刻的下标就不再指向
    /// 发起该调用的 assistant 消息——卡片会漂到后面的消息（实测：收尾
    /// `<summary-start>` 总结下凭空出现一次 `search_files` 调用）。
    ///
    /// 权威历史里 `assistant.tool_calls[].id` 是会话唯一键，这里按它精确对齐；
    /// 对不上的（提升前被中断、压缩裁掉了发起消息）落到展示序列之外，渲染层
    /// 不画，绝不误挂到别的消息下。
    fn remap_card_indices_to_display(&mut self) {
        if self.tool_calls.is_empty() {
            return;
        }
        let mut index_by_call: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut display_idx = 0usize;
        for msg in self.archived_messages.iter().chain(self.messages.iter()) {
            if msg.role != "user" && msg.role != "assistant" {
                continue;
            }
            if sinocode_core::agent::is_agent_injected_user_message(msg)
                || is_local_display_message(msg)
            {
                continue;
            }
            let idx = display_idx;
            display_idx += 1;
            for tc in msg.tool_calls.iter().flatten() {
                if !tc.id.is_empty() {
                    index_by_call.insert(tc.id.clone(), idx);
                }
            }
        }
        let outside = display_idx;
        for card in &mut self.tool_calls {
            card.msg_index = index_by_call.get(&card.call_id).copied().unwrap_or(outside);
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
            // 与 display_messages 同口径：引擎注入的 user 消息与本端通知
            // 都不占展示下标（后者不在权威历史里，计入会让后续卡片错位）
            if sinocode_core::agent::is_agent_injected_user_message(m)
                || is_local_display_message(m)
            {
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
                    intent: crate::tool_intent::extract(&args),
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
// 引擎归一 B4：以下纯函数/快照/常量随手写循环退出生产路径，但保留给
// tui/tests.rs 的回归用例（钉住压缩归档/审批阈值/前缀剥离等口径，防止
// 将来有人「顺手」把这些语义改歪）。故统一 allow(dead_code)。
#[allow(dead_code)]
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
#[allow(dead_code)]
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
#[allow(dead_code)]
pub(crate) struct PermissionGateSettings {
    auto_approve_low_risk: bool,
    trusted_tools: std::collections::HashSet<String>,
    tool_permissions: std::collections::HashMap<String, sinocode_tools::types::PermissionPolicy>,
}

impl PermissionGateSettings {
    #[allow(dead_code)]
    fn from_agent_config(agent: &sinocode_core::agent::AgentLoopConfig) -> Self {
        Self {
            auto_approve_low_risk: agent.auto_approve_low_risk,
            trusted_tools: agent.trusted_tools.clone(),
            tool_permissions: agent.tool_permissions.clone(),
        }
    }
}

/// 安全门未拦、但执行器要求确认（Ask）时的自动裁决
#[allow(dead_code)]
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
#[allow(dead_code)]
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
#[allow(dead_code)]
const PENDING_ACTION_LIMIT: u32 = 3;

/// 尝试流式推理
#[allow(dead_code)]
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
    // 保留最后一个非 None 即可。(prompt, completion, cache_read, cache_creation)
    let mut usage: Option<(u32, u32, u32, u32)> = None;

    let mut stream = stream;
    while let Some(chunk_result) = stream.next().await {
        match chunk_result {
            Ok(chunk) => {
                if let Some(u) = chunk.usage {
                    usage = Some((
                        u.prompt_tokens,
                        u.completion_tokens,
                        u.cache_read_input_tokens,
                        u.cache_creation_input_tokens,
                    ));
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

    if let Some((prompt_tokens, completion_tokens, cache_read_tokens, cache_creation_tokens)) =
        usage
    {
        let _ = tx.send(AppEvent::Usage {
            prompt_tokens,
            completion_tokens,
            cache_read_tokens,
            cache_creation_tokens,
        });
    }

    Ok((content, tool_calls))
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

/// 重命名会话（会话选择器 Ctrl+R 用）：读盘 → 改标题 → 落盘。
///
/// 只改标题与 `updated_at`，消息与上下文快照原样保留；会话文件不存在时明确报错。
async fn rename_session(id: &str, title: &str) -> Result<(), String> {
    use sinocode_core::session_store::SessionStore;
    let store = SessionStore::default_path().map_err(|e| format!("无法初始化会话存储：{e}"))?;
    let mut data = store
        .load_existing(id)
        .await
        .map_err(|e| format!("读取会话失败：{e}"))?
        .ok_or_else(|| format!("会话 {id} 不存在"))?;
    data.title = Some(title.to_string());
    data.updated_at = chrono::Utc::now();
    store
        .save_data(&data)
        .await
        .map_err(|e| format!("保存失败：{e}"))
}

/// 删除会话（会话选择器 Ctrl+D 用）。调用前界面已做内联确认。
async fn delete_session(id: &str) -> Result<(), String> {
    use sinocode_core::session_store::SessionStore;
    let store = SessionStore::default_path().map_err(|e| format!("无法初始化会话存储：{e}"))?;
    store.delete(id).await.map_err(|e| format!("删除失败：{e}"))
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

/// kitty keyboard protocol 的 DISAMBIGUATE flag 的原生 ANSI 序列。
///
/// 与 crossterm `PushKeyboardEnhancementFlags(DISAMBIGUATE_ESCAPE_CODES)`
/// 的 `write_ansi` 完全等价（`csi!(">") + bits(=1) + "u"`）。
const KBD_PUSH_ANSI: &str = "\x1b[>1u";
const KBD_POP_ANSI: &str = "\x1b[<1u";

/// 推送/弹出 kitty keyboard enhancement flag（**best-effort，绝不让终端协商失败
/// 拖垮 TUI 启动**）。
///
/// 背景（v1.0.567 修复）：crossterm 0.28 的 `PushKeyboardEnhancementFlags` /
/// `PopKeyboardEnhancementFlags` 在 Windows 上把 `is_ansi_code_supported()`
/// 硬编码为 `false`，`execute_winapi()` 无条件返回
/// `Unsupported("Keyboard progressive enhancement not implemented for the
/// legacy Windows API.")`。`TerminalGuard::init()` 原先把它和其它命令塞在
/// 同一个 `execute!(...)?` 里，于是旧版 Windows 控制台 / 部分 GitBash 环境下
/// 这条**本该可选**的序列让整个 `run_tui` 返回 Err，用户在启动确认按完 Y 后
/// 程序直接退出。
///
/// 正确做法：这条协议协商只是为了让支持的终端区分 Shift+Enter，属纯增强；
/// 直接把 ANSI 序列写给 stdout——现代终端识别并启用，老终端忽略未知序列，
/// 两者都无副作用；任何写失败也只记 debug 日志，不向上抛。
///
/// 抽出可注入 writer 的内核，便于单测用「永远失败的 writer」钉住 best-effort
/// 语义（绝不 panic / 绝不向上抛错）。
fn write_keyboard_ansi(writer: &mut impl std::io::Write, bytes: &[u8]) {
    if let Err(e) = writer.write_all(bytes) {
        tracing::debug!("kitty keyboard enhancement 序列写入失败（已忽略）: {}", e);
    }
}

/// 是否启用 kitty keyboard DISAMBIGUATE。
///
/// crossterm 0.28.1 的 **Unix** 事件源会解析 `CSI … u`（Ctrl+P → `ESC[112;5u`），
/// 但 **Windows** 事件源走 Win32 `InputRecord`，完全没有 CSI-u 解码：开启该 flag 后
/// 终端按协议发出的 `ESC[112;5u` 会被拆成普通字符事件，编辑态把它们插进输入框，
/// 用户实测就是输入 `[112;5u` 且 Ctrl+P 不切换。故 Windows 下不启用，
/// 退回传统按键投递（Shift+Enter 降级为普通 Enter，与不支持该协议的终端一致）。
fn keyboard_enhancement_enabled() -> bool {
    !cfg!(windows)
}

fn push_keyboard_enhancement() {
    if keyboard_enhancement_enabled() {
        write_keyboard_ansi(&mut io::stdout(), KBD_PUSH_ANSI.as_bytes());
    }
}

fn pop_keyboard_enhancement() {
    if keyboard_enhancement_enabled() {
        write_keyboard_ansi(&mut io::stdout(), KBD_POP_ANSI.as_bytes());
    }
}

// =============================================================================
// 输入光标形状（DECSCUSR）：细竖线光标，接近普通插入光标
// =============================================================================
// 2026-11-16 曾按用户要求改成占满字符格的方块光标（Ps=1），但 2026-11-24 用户
// 反馈方块「太宽、像改写模式」，要求改回细光标、比普通插入光标略清晰即可。
// 终端原生光标宽度不可调（DECSCUSR 只有竖线/下划线/方块三档，没有中间宽度），
// 因此用「闪烁细竖线」（Ps=5）这一档——它就是现代终端标准的插入光标形状，
// 视觉上足够细、不会再用反显方块盖住字符，读作插入而非改写。
//
// 与 keyboard enhancement 同款 best-effort：现代终端（Windows Terminal /
// iTerm2 / kitty / xterm）识别 DECSCUSR，老控制台忽略未知序列，两者都无副作用。
// 退出 / 挂起 / panic 时恢复用户默认形状，避免污染 shell。
const CURSOR_THIN_ANSI: &str = "\x1b[5 q"; // 闪烁细竖线（DECSCUSR Ps=5，标准插入光标）
const CURSOR_DEFAULT_ANSI: &str = "\x1b[0 q"; // 恢复默认用户形状

/// 最佳努力地写光标形状序列（失败只记 debug，绝不 panic / 向上抛）
fn write_cursor_ansi(writer: &mut impl std::io::Write, bytes: &[u8]) {
    if let Err(e) = writer.write_all(bytes) {
        tracing::debug!("光标形状序列写入失败（已忽略）: {}", e);
    }
}

fn push_thin_cursor() {
    write_cursor_ansi(&mut io::stdout(), CURSOR_THIN_ANSI.as_bytes());
}

fn pop_thin_cursor() {
    write_cursor_ansi(&mut io::stdout(), CURSOR_DEFAULT_ANSI.as_bytes());
}

/// 同步输出（DEC 私有模式 2026，Pi `terminal.ts` 每帧包裹同款）：
/// 一帧的差分更新在 `?2026h`…`?2026l` 之间提交，支持的终端整帧原子刷新，
/// 消除流式高频重绘时的撕裂/闪烁。ratatui 的 backend 与本函数各持一个
/// `io::stdout()` 句柄，但同一物理终端按写入顺序消费字节，包裹即生效。
/// 与光标形状/OSC 同款 best-effort：老终端忽略未知私有模式，写失败不致命。
fn draw_synchronized(
    terminal: &mut ratatui::Terminal<CrosstermBackend<io::Stdout>>,
    render_frame: impl FnOnce(&mut ratatui::Frame<'_>),
) -> anyhow::Result<()> {
    use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
    let _ = execute!(io::stdout(), BeginSynchronizedUpdate);
    let result = terminal.draw(render_frame);
    // 无论成败都要收尾：失败路径直接向上抛，不能把终端留在同步模式里
    let _ = execute!(io::stdout(), EndSynchronizedUpdate);
    result?;
    Ok(())
}

/// 挂起 TUI：还原终端给外部编辑器/子进程接管
fn suspend_terminal() -> anyhow::Result<()> {
    // 交出终端前清掉进度环/标签状态，避免编辑器期间卡在「working」
    clear_program_status();
    pop_keyboard_enhancement();
    // 外部编辑器接管终端：把光标形状还给用户默认值，避免编辑器里也出现细竖线
    pop_thin_cursor();
    leave_tui_screen()?;
    disable_raw_mode()?;
    Ok(())
}

/// 恢复 TUI：重进备用屏 + raw 模式 + 鼠标捕获（外部编辑器退出后调用）
fn resume_terminal() -> anyhow::Result<()> {
    enable_raw_mode()?;
    enter_tui_screen()?;
    push_keyboard_enhancement();
    // 编辑器可能改过光标形状；回到 TUI 重新设成细竖线
    push_thin_cursor();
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
        AppStatus::Generating | AppStatus::ToolCalling | AppStatus::WaitingAsync => (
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
    // 必须走 `get_clipboard_string`：它先 `OpenClipboard`（带重试）再读。
    // 直接调 `formats::Unicode.read_clipboard` 只做 `GetClipboardData`，
    // 不先打开剪贴板 → 必然返回 1418「线程没有打开的剪贴板」。
    // 会话实证：WezTerm 把 Ctrl+V 原样送给应用（pwsh 由终端自己处理），
    // 旧实现因此只报错、贴不进来。
    clipboard_win::get_clipboard_string().map_err(|e| anyhow::anyhow!("{e:?}"))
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

/// 读取系统剪贴板里的图片，转成 PNG 字节（Ctrl+V 图片粘贴，对标 Pi）。
///
/// 返回 `Ok(None)` = 剪贴板没有图片（正常情况，回退文本粘贴）；
/// `Err` = 有图但读取/转码失败（调用方记日志后同样回退文本）。
#[cfg(windows)]
fn read_clipboard_image() -> anyhow::Result<Option<Vec<u8>>> {
    use clipboard_win::{formats, raw};
    // 与 get_clipboard_string 同款带重试打开：其它进程短暂持有剪贴板时
    // 直接 open 会失败（截图工具/浏览器复制瞬间尤其常见）。
    let _clip = clipboard_win::Clipboard::new_attempts(10)
        .map_err(|e| anyhow::anyhow!("打开剪贴板失败：{e:?}"))?;
    // 注册格式 "PNG"（浏览器复制图片时提供）优先：无需转码。
    if let Some(png_format) = raw::register_format("PNG") {
        if raw::is_format_avail(png_format.get()) {
            let mut data = Vec::new();
            raw::get_vec(png_format.get(), &mut data)
                .map_err(|e| anyhow::anyhow!("读取剪贴板 PNG 失败：{e:?}"))?;
            if !data.is_empty() {
                return Ok(Some(data));
            }
        }
    }
    // 截图/画图复制走 CF_DIBV5 / CF_DIB：BITMAPINFOHEADER + 像素，
    // 补上 14 字节 BMP 文件头即是完整 BMP，交给 image crate 解码转 PNG。
    for format in [formats::CF_DIBV5, formats::CF_DIB] {
        if !raw::is_format_avail(format) {
            continue;
        }
        let mut dib = Vec::new();
        raw::get_vec(format, &mut dib).map_err(|e| anyhow::anyhow!("读取剪贴板位图失败：{e:?}"))?;
        let Some(bmp) = dib_to_bmp(&dib) else {
            continue;
        };
        let img = image::load_from_memory(&bmp)
            .map_err(|e| anyhow::anyhow!("解码剪贴板位图失败：{e}"))?;
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| anyhow::anyhow!("编码剪贴板图片失败：{e}"))?;
        return Ok(Some(png));
    }
    Ok(None)
}

/// CF_DIB(V5) 裸字节 → 完整 BMP 文件（补 BITMAPFILEHEADER）。
///
/// 像素偏移必须按头算：BITMAPINFOHEADER(40) 后可能有调色板；
/// BI_BITFIELDS(3)/BI_ALPHABITFIELDS(6) 时 40 字节头后还跟着 3/4 个
/// u32 掩码（截图工具常见的 32 位 top-down DIB 即此形态）。
/// 偏移算错会把掩码/调色板当像素，解出整幅花屏。
#[cfg(windows)]
fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 12 {
        return None;
    }
    let read_u32 = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(dib.get(at..at + 4)?.try_into().ok()?))
    };
    let read_u16 = |at: usize| -> Option<u16> {
        Some(u16::from_le_bytes(dib.get(at..at + 2)?.try_into().ok()?))
    };
    let header_size = read_u32(0)? as usize;
    let pixel_offset = if header_size == 12 {
        // BITMAPCOREHEADER：调色板项 3 字节（RGBTRIPLE）
        let bits = read_u16(10)?;
        let colors = if bits <= 8 { 1usize << bits } else { 0 };
        header_size + colors * 3
    } else {
        if header_size < 40 || header_size > dib.len() || dib.len() < 40 {
            return None;
        }
        let bits = read_u16(14)?;
        let compression = read_u32(16)?;
        let mut colors = read_u32(32)? as usize;
        if colors == 0 && bits <= 8 {
            colors = 1usize << bits;
        }
        let mut offset = header_size + colors * 4;
        if header_size == 40 && compression == 3 {
            offset += 3 * 4;
        }
        if header_size == 40 && compression == 6 {
            offset += 4 * 4;
        }
        offset
    };
    if pixel_offset > dib.len() {
        return None;
    }
    let file_size = 14usize.checked_add(dib.len())?;
    if file_size > u32::MAX as usize {
        return None;
    }
    let mut bmp = Vec::with_capacity(file_size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(file_size as u32).to_le_bytes());
    bmp.extend_from_slice(&[0u8; 4]);
    bmp.extend_from_slice(&((14 + pixel_offset) as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

#[cfg(not(windows))]
fn read_clipboard_image() -> anyhow::Result<Option<Vec<u8>>> {
    // Wayland 优先（wl-paste 能列出类型，空剪贴板不会串到 X11 的旧内容），
    // 其次 X11 的 xclip；macOS 的 pbpaste 不支持图片，交由文本分支处理。
    let candidates: &[(&str, &[&str])] = &[
        ("wl-paste", &["--type", "image/png", "--no-newline"]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        ),
    ];
    for (cmd, args) in candidates {
        match std::process::Command::new(cmd).args(*args).output() {
            Ok(out) if out.status.success() && !out.stdout.is_empty() => {
                return Ok(Some(out.stdout));
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    Ok(None)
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

/// 粘贴突发检测：区分「终端粘贴产生的 Enter」与「键盘直接按的 Enter」。
///
/// crossterm 的 Windows 输入走 Win32 控制台 API，没有 ANSI 输入解析器：
/// `Event::Paste` 在 Windows 上永远不会出现，终端（Windows Terminal / WezTerm /
/// mintty）粘贴的文本会作为一连串按键到达，其中每个换行都是 Enter——若直接交给
/// [`App::handle_key_event`]，多行粘贴会逐行发送。
///
/// 一次粘贴的按键间隔通常 <5ms，人打字 ≥60ms、按键重复 ≥32ms；因此把「紧跟在
/// 按键之后的裸 Enter」识别为粘贴换行。只在按键之间计时，不延迟普通输入；唯一
/// 的代价是极端情况下人手在 30ms 内连按字符+Enter 会被当成换行（实际不可达）。
#[derive(Default)]
struct PasteBurst {
    last_press: Option<std::time::Instant>,
}

impl PasteBurst {
    fn last_press_elapsed(&self) -> Option<std::time::Duration> {
        self.last_press.map(|t| t.elapsed())
    }

    fn note(&mut self, key: &KeyEvent) {
        if key.kind == KeyEventKind::Press {
            self.last_press = Some(std::time::Instant::now());
        }
    }

    fn reset(&mut self) {
        self.last_press = None;
    }
}

/// 判断一个 Enter 是否属于粘贴突发（纯函数，便于跨平台单测）。
fn enter_is_paste_burst(last_press_elapsed: Option<std::time::Duration>, key: &KeyEvent) -> bool {
    key.code == KeyCode::Enter
        && key.kind == KeyEventKind::Press
        && key.modifiers == KeyModifiers::NONE
        && last_press_elapsed.is_some_and(|d| d <= crate::terminal::PASTE_BURST_WINDOW)
}

/// 进入 / 恢复 TUI 屏幕。
///
/// Windows 不开启 bracketed paste：crossterm 的 `EnableBracketedPaste` 在
/// Windows 上只有 ANSI 写序列、没有输入解析（Win32 控制台输入路径不产生
/// `Event::Paste`）；WezTerm 等终端按 bracketed paste 包裹后整段粘贴会丢失。
/// Windows 改由 [`PasteBurst`] 识别粘贴突发。
fn enter_tui_screen() -> std::io::Result<()> {
    #[cfg(windows)]
    {
        execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture)
    }
    #[cfg(not(windows))]
    {
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableBracketedPaste,
            EnableMouseCapture
        )
    }
}

/// 退出 / 挂起 TUI 屏幕（与 [`enter_tui_screen`] 对称）。
fn leave_tui_screen() -> std::io::Result<()> {
    #[cfg(windows)]
    {
        execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture)
    }
    #[cfg(not(windows))]
    {
        execute!(
            io::stdout(),
            LeaveAlternateScreen,
            DisableBracketedPaste,
            DisableMouseCapture
        )
    }
}

/// 终端状态恢复守卫
///
/// 使用 RAII 模式确保终端状态在退出时恢复。
struct TerminalGuard;

impl TerminalGuard {
    /// 初始化终端（进入 raw 模式和备用屏幕；开启 bracketed paste——
    /// 否则粘贴多行文本时每个 `\n` 都会变成 Enter 逐行发送；开启鼠标捕获——
    /// 否则滚轮/拖拽只会在终端本地生效，事件根本到不了对话区）。
    ///
    /// kitty keyboard protocol 的 DISAMBIGUATE flag（区分 Shift+Enter）由
    /// [`push_keyboard_enhancement`] 单独 best-effort 推送：crossterm 在
    /// Windows 旧版控制台上会让该命令返回 `Unsupported`，绝不能把它和这些
    /// 必需命令塞进同一个 `execute!(...)?`（v1.0.567 启动崩溃修复）。
    fn init() -> anyhow::Result<Self> {
        enable_raw_mode()?;
        // `execute!` 失败时 `Self` 尚未构造、`Drop` 不会执行：必须在此主动
        // 回滚 raw mode。否则 CLI 带着错误退出后终端留在 raw mode（无回显、
        // 无行缓冲），用户只能手敲 `reset` 恢复（v1.0.567 类启动崩溃的同类问题）。
        if let Err(e) = enter_tui_screen() {
            let _ = disable_raw_mode();
            return Err(e.into());
        }
        push_keyboard_enhancement();
        // 输入光标：设成细竖线/插入光标（DECSCUSR best-effort，见上方常量注释）
        push_thin_cursor();
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // 清进度/标签状态必须在 LeaveAlternateScreen 之前（部分终端在
        // 退出备用屏后丢弃 OSC）；与 panic hook 的清理同源
        clear_program_status();
        pop_keyboard_enhancement();
        pop_thin_cursor();
        // 恢复终端状态（顺序与 init 相反，鼠标捕获最后关闭）
        leave_tui_screen().unwrap_or_else(|e| {
            eprintln!("恢复终端失败: {}", e);
        });
        disable_raw_mode().unwrap_or_else(|e| {
            eprintln!("禁用 raw 模式失败: {}", e);
        });
    }
}

/// 把一条到点任务的载荷投递给主循环：可执行的入 follow-up 队列，会结束会话的挡掉。
///
/// 与 REPL 空闲泵共用 [`crate::repl::pump::plan_payload`]：`/schedule "*/5 * * * *" /quit`
/// 是合法登记，但到点照跑会让用户在某次操作前发现 TUI 自己关了。分类结果决定：
/// - `EndSession`：只推一条警告通知，**不**入队（否则 `send_message` → `/quit` 会置
///   `quit_requested`，界面在用户没操作时退出）；
/// - 其余（斜杠命令 / 自然语言）：推「到点了」通知并入队，忙时排队、闲时由
///   `drain_follow_up` 执行。
///
/// 用 `idle_wake = false`：TUI 的斜杠命令走自己的 `handle_tui_slash`，不存在 REPL
/// 里 rustyline 抢占控制台的问题，只有「结束会话」这一类需要挡。
fn enqueue_triggered_task(
    follow_ups: &Arc<Mutex<VecDeque<String>>>,
    tx: &mpsc::UnboundedSender<AppEvent>,
    scheduler: Option<&sinocode_core::scheduler::SharedTaskScheduler>,
    task_id: &str,
    command: &str,
    new_session: bool,
) {
    // 投递回执：入队即视为已交付（真正执行失败由后续轮次暴露），
    // 「结束会话被跳过」单独记 Skipped——否则任务表只显示「跑过 N 次」。
    let record = |outcome: sinocode_core::scheduler::DeliveryOutcome, detail: Option<String>| {
        if let Some(scheduler) = scheduler {
            let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
            guard.record_delivery(task_id, outcome, detail);
        }
    };
    match crate::repl::pump::plan_payload(command, false) {
        crate::repl::pump::Payload::EndSession => {
            let _ = tx.send(AppEvent::CommandNotice(format!(
                "⚠ 定时任务 {task_id} 的载荷「{command}」会结束会话，已跳过（下次到期仍会提示）"
            )));
            record(
                sinocode_core::scheduler::DeliveryOutcome::Skipped,
                Some("载荷会结束会话，已跳过".to_string()),
            );
        }
        _ => {
            let mut queue = follow_ups.lock().unwrap_or_else(|e| e.into_inner());
            // 「到点新建会话」：先入一条 `/new`，让 `drain_follow_up` 先走
            // TUI 自己的 `/new`（清空对话 + 新 ID），再执行真正的载荷。
            // 两条都进同一 FIFO，保证「新建会话 → 执行载荷」的先后顺序。
            if new_session {
                let _ = tx.send(AppEvent::CommandNotice(format!(
                    "🆕 定时任务 {task_id}：将在新会话中执行载荷"
                )));
                queue.push_back("/new".to_string());
            }
            let _ = tx.send(AppEvent::CommandNotice(format!(
                "⏰ 定时任务 {task_id} 触发：{command}"
            )));
            queue.push_back(command.to_string());
            drop(queue);
            record(
                sinocode_core::scheduler::DeliveryOutcome::Delivered,
                Some(if new_session {
                    "已入队（新建会话）".to_string()
                } else {
                    "已入队".to_string()
                }),
            );
        }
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
    // 引擎归一 B4：完整路由器（不再折成单 provider），获得 auto-select/failover
    router: sinocode_models::router::ModelRouter,
    // 引擎归一 B4：项目 HookManager（Gate deny/modify 生效）
    hook_manager: Arc<tokio::sync::RwLock<sinocode_plugins::hooks::HookManager>>,
    // DSH 兼容层：与 REPL 同源的插件运行时（`dsh plugin add` 安装后热重载）
    plugin_runtime: Arc<tokio::sync::RwLock<sinocode_plugins::PluginRuntime>>,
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

    // 检查点装配同样必须发生在这里（详见 tui/checkpoint_setup.rs）。
    checkpoint_setup::install_executor_checkpoint(&executor);

    // 键位表（§9.2 #4）：用户级 ~/.sinocode/keybindings.json +
    // 项目级 .sinocode/keybindings.json，项目覆盖用户。必须在 executor
    // 被 App 接管之前取项目根。
    let keymap = keymap::Keymap::load(
        dirs::home_dir().as_deref(),
        std::path::Path::new(&executor.context().working_dir),
    );
    let keymap_diagnostics = keymap.diagnostics.clone();
    sinocode_core::startup_profile::mark("tui_keymap_loaded");

    // 初始化终端
    let _guard = TerminalGuard::init()?;
    sinocode_core::startup_profile::mark("tui_terminal_ready");
    // 窗口标题：启动时还没有会话标题，显示 TUI 默认标题。
    crate::terminal_title::sync_terminal_title(crate::terminal_title::CliSurface::Tui, None);

    // panic hook：panic 报错默认打进备用屏，随后 LeaveAlternateScreen 一起被
    // 清掉——用户只看到"闪退"，线索全失。先恢复终端再走默认 hook，把 panic
    // 信息留在主屏。TerminalGuard 的 Drop 在 unwind 时还会再跑一次，幂等无害。
    {
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // 崩溃时先把进度环/标签状态清掉，再恢复终端（否则卡在 working）
            clear_program_status();
            pop_keyboard_enhancement();
            pop_thin_cursor();
            let _ = crossterm::execute!(
                std::io::stdout(),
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

    // 引擎归一 B4：系统提示不再由 TUI 手拼（build_tui_system_prompt 已删）。
    // core 的 set_project_root + PromptBuilder 每轮自行构建 Tier1/2/3 +
    // AGENTS.md 项目指令 + 技能元数据，与 GUI/REPL 完全同源。
    // 创建应用状态（executor 在此被 move 走，工作目录先取一份副本）
    // 规范化成绝对路径：默认 `--project` 可能是相对的 `.`，标题栏取 `file_name()`
    // 前需要绝对路径，否则显示成一个点。规范化失败（目录不存在）回退原始值。
    let working_dir = std::path::PathBuf::from(&executor.context().working_dir);
    let project_dir = working_dir
        .canonicalize()
        .unwrap_or_else(|_| working_dir.clone());
    let mut app = App::new(
        provider.clone(),
        executor.clone(),
        model_name,
        plan_mode,
        config.general.context_window,
    );
    // 引擎归一 B4：装配 router + hook_manager（build_engine 的构造不变量）。
    app.router = router;
    app.hook_manager = hook_manager;
    app.skills_metadata = skills_metadata;
    // DSH 兼容层：`dsh plugin add` 安装后在同一个运行时上热重载
    app.plugin_runtime = Some(plugin_runtime);
    // 子代理管理器：run_subagents_parallel 由 core 派发（with_router 让子代理
    // 与主会话走同一套 provider 解析链 / failover）。
    app.subagent_manager = Some(Arc::new(
        sinocode_core::subagent::SubagentManager::with_router(
            provider.clone(),
            executor.clone(),
            sinocode_core::fork_router(&app.router, None),
        ),
    ));
    // 定时任务调度器：用户级持久化（~/.sinocode/scheduled_tasks.json），/schedule、
    // /loop 与模型 schedule_* 工具共享同一份任务表；home 不可用时 load_user
    // 退回纯内存（启动不 fail），watcher 照常空转重查。
    app.scheduler = Some(Arc::new(std::sync::Mutex::new(
        sinocode_core::scheduler::TaskScheduler::load_user(),
    )));
    // 绑定提供商的注册名：发请求前用来剥掉模型限定名前缀（见 api_model_name）
    app.provider_name = provider_name;
    // 工作目录：标题栏显示其文件夹名，与系统提示/路径白名单同源
    app.project_dir = project_dir.clone();
    // git 分支：状态栏已按用户要求不显示（读 .git/HEAD 一次，不派生进程）；
    // 字段暂留供其它展示/诊断路径使用，渲染层不再消费。
    app.git_branch = detect_git_branch(&project_dir);
    // 权限设置互通：App 持有启动配置副本，`/permissions` 的修改经
    // `save_to_user_dir()` 落盘到 ~/.sinocode/config.toml，GUI 设置页读同一份
    app.config = config;
    // 主题跟随配置 `[general].theme`（GUI 设置页同一份）：此前 TUI 只读
    // 环境变量，用户在 GUI 里选的主题到终端不生效，`/theme` 切换也不落盘。
    // 环境变量 SINOCODE_THEME 仍作为未配置时的兜底（见 Theme::from_config_and_env）。
    app.theme = theme::Theme::from_config_and_env(Some(app.config.general.theme.as_str()));
    // 启动初值对齐：plan_mode 参数由 main 按 `--plan || config.agent.plan_mode`
    // 解析，可能与 app.config.agent.plan_mode 不同（例如仅 --plan 为真）。
    // 装配前统一到 app.plan_mode，保证首轮 B 与 C 同源。
    app.config.agent.plan_mode = app.plan_mode;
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

    // 引擎侧检查点回调：每轮经 EngineTurnConfig 注入新引擎，否则 TUI
    // 会话从不创建轮次检查点（详见 tui/checkpoint_setup.rs）。
    app.checkpoint_callback = checkpoint_setup::create_checkpoint_callback(&project_dir);

    // 恢复上次没发送出去的输入：任务还没执行就关闭/更新重启时，输入框里的
    // 半句话必须还在（用户反馈的问题 1，与 GUI 侧同一语义）。
    // 只在本项目、且输入框仍为空时恢复；必须有可见提示，否则用户会以为
    // 自己误触了什么（`status_flash` 走底栏，不占对话区）。
    if app.restore_input_draft() {
        app.set_status_flash("已恢复上次未发送的输入草稿");
    }

    // 任务图消费端（规划 M5「对外暴露」→ TUI 接入）。
    // 与 CLI 侧对齐：SessionStore + TaskEventHost + 订阅推送。
    // 事件生产侧由 core `run_turn` 经 `install_task_event_sink` 注入，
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
            app.continuation_candidate = Some((meta.id.clone(), meta.title.clone()));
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
    sinocode_core::startup_profile::mark("tui_app_assembled");

    // 创建事件 channel
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    // `@` 补全的目录扫描走 `spawn_blocking` 后台，完成后经该通道回推
    // `CompletionPoolReady`——注入后 `at_candidates_cached` 首扫不再阻塞主线程
    app.event_tx = Some(tx.clone());

    // 后台版本检查（2026-11-17 起：打开期间周期检查 + 自动安装，不再只查启动那一次）：
    // 首次检查立即执行，之后每 25 分钟一次（UPDATE_CHECK_INTERVAL_SECS）。
    // 发现更新即自动「下载 + SHA256 校验 + 解包到 exe 同目录 staging」，
    // 装好经 UpdateInstalled 回灌（底栏「已装·重启可应用」+ toast），重启时
    // main.rs 的 apply_pending_update 就地替换生效。安装失败回退 UpdateInstallFailed
    // 提示，下个周期自动重试。全程不阻塞首帧、不弹窗打断输入。
    {
        let update_tx = tx.clone();
        let current_version = env!("CARGO_PKG_VERSION").to_string();
        tokio::spawn(async move {
            use crate::updater::{check_and_auto_install, UPDATE_CHECK_INTERVAL_SECS};
            let mut interval =
                tokio::time::interval(std::time::Duration::from_secs(UPDATE_CHECK_INTERVAL_SECS));
            // 单轮检查最长受后端 30s 超时约束，远小于 1 小时周期；即使网络异常
            // 拖长，也不允许 tokio 补跑积压的 tick（默认 Burst 会连续触发多次检查）。
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // 首次 tick 立即返回 → 启动即检查一次（对齐旧启动检查时机）
            interval.tick().await;
            // 首次失败一次性提示；后续失败只落日志（25 分钟一条通知会刷屏）
            let mut check_failure_notified = false;
            loop {
                match check_and_auto_install(&current_version).await {
                    Ok(Some(crate::updater::AutoInstallOutcome::Installed { version })) => {
                        let _ = update_tx.send(AppEvent::UpdateInstalled { version });
                    }
                    Ok(Some(crate::updater::AutoInstallOutcome::InstallFailed {
                        version,
                        reason,
                    })) => {
                        let _ = update_tx.send(AppEvent::UpdateInstallFailed { version, reason });
                    }
                    // 确认无更新 → 保持沉默
                    Ok(None) => {}
                    // 检查失败（网络/TLS/限流）→ 落日志 + 首次失败一次性可见提示。
                    // v1.0.685 之前 Err 被静默吞掉，本机 MITM 代理导致 TLS 校验
                    // 失败时用户完全无感知，误以为「已是最新版本」。
                    Err(err) => {
                        tracing::warn!("周期更新检查失败: {err}");
                        if !check_failure_notified {
                            check_failure_notified = true;
                            let _ = update_tx.send(AppEvent::UpdateCheckFailed {
                                reason: err.to_string(),
                            });
                        }
                    }
                }
                interval.tick().await;
            }
        });
    }

    // 定时任务常驻 watcher（对标 DSH host-owned tasks）：用户级持久化任务表
    // 到点由本宿主触发——到点事件把载荷投递进 follow-up 队列（忙时排队、闲时
    // 由 drain_follow_up 执行；载荷是斜杠命令走命令分派，否则当一条用户消息发给
    // 模型），同时推一条系统通知让用户看见「到点了」。无任务时按 60s 分段空转
    // 重查（start_dynamic 的墙钟语义），新增任务下一分段即被发现。
    let mut scheduler_handle = None;
    if let Some(scheduler) = app.scheduler.clone() {
        let follow_ups = app.follow_ups.clone();
        let trigger_tx = tx.clone();
        let receipt_scheduler = app.scheduler.clone();
        let runner = sinocode_core::SchedulerRunner::new(scheduler);
        // 宿主感知版（start_dynamic_hosted）：TUI 与 GUI / REPL 是不同进程却共享
        // ~/.sinocode/scheduled_tasks.json，靠触发宿主锁保证「同一时刻只有一个宿主
        // tick」——抢到锁的宿主负责触发，其余宿主只 refresh_from_storage 只读刷新
        // + 节流重抢，同一到期任务不会被多个宿主各触发一次（模型不会跑 N 遍）。
        let handle = runner
            .start_dynamic_hosted(move |event| {
                let sinocode_core::SchedulerEvent::TaskTriggered {
                    task_id,
                    command,
                    new_session,
                    ..
                } = event
                else {
                    return;
                };
                enqueue_triggered_task(
                    &follow_ups,
                    &trigger_tx,
                    receipt_scheduler.as_ref(),
                    &task_id,
                    &command,
                    new_session,
                );
            })
            .await;
        scheduler_handle = Some(handle);
    }

    // 引擎归一 B4：输出回调不再由 TUI 自己装。core `build_engine` 在构造
    // AgentLoop 时把 executor.context().output_callback 设为发
    // `AgentStreamEvent::CommandOutput`，engine_adapter 把它翻译成
    // `AppEvent::ToolOutputDelta`——仍是「进行中」卡片的实时输出尾部，但只有
    // 一份回调实现（此前 TUI 与 core 各装一次，后者会静默覆盖前者）。
    // 注意：build_engine 每轮都重设回调，故这里不能也不必再抢先设置。

    // 事件循环
    //
    // 脏标记渲染（借鉴 Pi「无变化不重绘」）：只有状态真变了才 `terminal.draw`。
    // 空闲时主循环仍在 50ms 轮询等事件，但跳过整帧构建/draw，CPU 从「恒 20fps
    // 全量重建」降到「事件驱动」。触发重绘的时机：终端事件（键/粘贴/鼠标/resize）、
    // 应用事件（流式/工具/审批）、任务图推送、排队消息被提交。
    let mut dirty = true; // 首帧必画
    let mut first_frame_drawn = false;
    // Windows 终端粘贴的换行会作为 Enter 到达；见 `PasteBurst`。
    let mut paste_burst = PasteBurst::default();
    loop {
        // 底栏瞬时提示到期：清掉并重绘，让状态栏恢复常驻文字（如 Ctrl+Enter
        // 插话后的「已插话…」最多停留 10 秒）。
        if app.expire_status_flash(std::time::Instant::now()) {
            dirty = true;
        }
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
                jump_hint: None,
                input_view: render::InputView::default(),
            };
            draw_synchronized(&mut terminal, |f| {
                frame_info = render::ui(f, &app);
            })?;
            app.note_frame(frame_info);
            if !first_frame_drawn {
                first_frame_drawn = true;
                sinocode_core::startup_profile::mark("tui_first_frame");
                sinocode_core::startup_profile::report_to_log();
                sinocode_core::startup_profile::report_to_file();
            }
            dirty = false;
        }

        // 处理事件（键盘 + 粘贴 + 鼠标 + resize + 应用事件）
        // 使用 poll 避免阻塞，以便同时处理 channel 消息；poll 超时取 50ms
        // 与「瞬时提示到期剩余时间」的较小值，避免提示超时后再多等一轮周期。
        let poll_timeout = app
            .status_flash_timeout(std::time::Instant::now())
            .map_or(std::time::Duration::from_millis(50), |remaining| {
                remaining.min(std::time::Duration::from_millis(50))
            });
        if event::poll(poll_timeout)? {
            dirty = true;
            match event::read()? {
                Event::Key(key) => {
                    // 紧跟按键的裸 Enter = 终端粘贴的换行，插入换行而不是发送。
                    if enter_is_paste_burst(paste_burst.last_press_elapsed(), &key) {
                        app.handle_pasted_newline();
                        paste_burst.note(&key);
                        continue;
                    }
                    // Ctrl+V / Shift+Insert 是「读剪贴板粘贴」的按键：粘贴完成
                    // 后的 Enter 是用户发送，不能因为紧跟按键就被当成粘贴换行。
                    let clipboard_paste = key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V'))
                        || key.modifiers.contains(KeyModifiers::SHIFT)
                            && key.code == KeyCode::Insert;
                    if !app.handle_key_event(key, &tx) {
                        break; // 退出
                    }
                    if clipboard_paste {
                        paste_burst.reset();
                    } else {
                        paste_burst.note(&key);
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

        // 未发送输入草稿：按节流间隔检查变化并落盘（最多 800ms 一次同步写）。
        // 放在事件处理之后，保证「刚敲进去的这一帧」有机会被写下来。
        app.tick_input_draft();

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
        // `compaction_inflight` 必须同列：压缩在途（自动压缩结束到下一轮推理之间的
        // 间隙、或手动摘要）若只靠 is_generating 推帧，状态行会停在同一帧上不动。
        if app.is_generating || app.compact_inflight || app.compaction_inflight {
            let now = std::time::Instant::now();
            let elapsed_ms = now.duration_since(app.animation_clock).as_millis();
            if elapsed_ms >= 80 {
                app.animation_frame = app.animation_frame.wrapping_add(1);
                app.animation_clock = now;
                dirty = true;
            }
        }

        // 启动徽标动画 tick（欢迎页）：按 90ms 推进帧；静止后第 15 秒眼睛
        // 左右转一圈、第 30 秒重播整段动画（两者都要求空态无输入）。
        // `SplashAnim` 是纯状态机，这里只喂时钟与空态判定，
        // 状态变化即置 dirty 让下一帧重绘。与思考 spinner 并行、互不干扰。
        if app
            .splash
            .tick(std::time::Instant::now(), app.is_welcome_state())
        {
            dirty = true;
        }
    }

    // 退出时中止未完成的后台推理任务，避免任务在 TUI 结束后继续运行
    // （任务可能正在 await 模型响应或工具执行，abort 会让其下次 await 时返回 Cancelled）
    app.abort_inference_task();
    // 优雅停止定时任务 watcher：退出后任务表已随 tick 推进落盘，重启按「补射一次」
    // 语义继续；错过的周期不会打满欠账。
    if let Some(handle) = scheduler_handle.take() {
        handle.stop().await;
    }

    // 再落盘本轮对话：TUI 此前只有显式 /save 才写会话文件，退出即丢失，
    // 导致 /resume 里看不到 TUI 的聊天记录。空对话不写，避免产生空壳会话。
    app.persist_session_on_exit().await;

    // 未发送的输入草稿同理：退出是最后一道保障（节流期内没写到的改动在这里补齐）
    app.flush_input_draft();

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
