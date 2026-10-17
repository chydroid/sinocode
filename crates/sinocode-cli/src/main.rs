// =============================================================================
// SinoCode CLI - 命令行入口
// =============================================================================
// SinoCode 的 CLI 入口，使用 clap 进行命令行参数解析。
// 实现完整的交互式 REPL，支持：
// - 流式模型推理
// - 工具调用与执行
// - 对话历史管理
// - 斜杠命令（/help, /exit, /model, /plan, /compact, /status）
// =============================================================================

use clap::{Parser, Subcommand};
use sinocode_core::agent::{
    AgentLoop, AgentLoopConfig, AgentOutput, AgentStreamEvent, ApprovalDecision, ReviewDimension,
    ReviewResult, SimplifyResult,
};
use sinocode_core::ambient::{
    list_active_sessions, start_ambient, status_report, stop_ambient, AmbientConfig,
    AmbientSafetyLimits, AmbientSchedule,
};
use sinocode_core::checkpoint::CheckpointManager;
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::config::OutputStyle;
use sinocode_core::convert::tool_to_definition;
use sinocode_core::dreaming::{DreamingConfig, DreamingEngine};
use sinocode_core::scheduler::TaskScheduler;
use sinocode_core::session_store::SessionStore;
use sinocode_core::slash_commands::SlashCommand;
use sinocode_core::subagent::SubagentManager;
use sinocode_models::effort::EffortLevel as AgentEffortLevel;
use sinocode_models::provider::ModelProvider;
use sinocode_models::router::ModelRouter;
use sinocode_models::types::{
    ChatMessage, ChatRequest, ChatStreamChunk, EffortLevel, ExtendedThinkingConfig, ToolCall,
    ToolDefinition,
};
use sinocode_plugins::commands::CustomCommand;
use sinocode_plugins::marketplace::{MarketplaceClient, MarketplaceConfig};
use sinocode_plugins::runtime::{PluginRuntime, PluginRuntimeSkillLoader};
use sinocode_plugins::subagents::CustomAgent;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::mcp::{McpClient, McpServerConfig, McpTransportConfig};
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::CustomToolConfig;
use sinocode_tools::types::PermissionRules;
use sinocode_tools::types::ToolContext;
use futures::StreamExt;
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::Editor;
use std::io::IsTerminal;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::RwLock as StdRwLock;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

mod completer;
mod diff_preview;
mod headless;
mod provider_cmd;
mod provider_factory;
mod spinner;
mod subagent_worker;
mod tui;
mod updater;

// =============================================================================
// MarkdownFormatter - 终端流式 markdown 渲染器
// =============================================================================
/// 把模型输出的 Markdown 源码转换为终端友好的格式化文本（ANSI 颜色）。
///
/// 交互模式采用真正的流式输出（Token 逐个到达），无法等整段结束再渲染，
/// 因此这里**按行缓冲**：Token 累积到换行即将该行排版输出，既保持实时性，
/// 又能正确处理标题、列表、引用、分割线与代码块等行级 markdown 结构。
struct MarkdownFormatter {
    /// 尚未遇到换行的缓冲内容
    buf: String,
    /// 是否处于代码块内（由 ``` 围栏切换）
    in_code: bool,
    /// 是否为纯文本模式（stdout 非终端/管道时开启：不输出 ANSI 转义，仅剥离 markdown 符号）
    plain: bool,
}

impl MarkdownFormatter {
    fn new() -> Self {
        Self {
            buf: String::new(),
            in_code: false,
            // 仅当 stdout 是真实终端时才注入 ANSI 颜色；管道/重定向时输出干净纯文本
            plain: !std::io::stdout().is_terminal(),
        }
    }

    /// 任意染色的通用包装：plain 时返回无 ANSI 版本
    fn paint(&self, ansi: &str, body: &str) -> String {
        if self.plain {
            body.to_string()
        } else {
            format!("{}{}\x1b[0m", ansi, body)
        }
    }

    /// 喂入流式 Token，返回可直接 `print!` 的格式化文本（可能为空）。
    /// 尚未形成完整行的内容先缓存在内部。
    fn feed(&mut self, text: &str) -> String {
        use std::fmt::Write as _;
        self.buf.push_str(text);
        let mut out = String::new();
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf.drain(..=pos).collect::<String>();
            let _ = writeln!(out, "{}", self.render_line(&line));
        }
        out
    }

    /// 刷新最后一段未换行的缓冲（通常在输出结束时调用）。
    fn flush(&mut self) -> String {
        if self.buf.is_empty() {
            return String::new();
        }
        let line = std::mem::take(&mut self.buf);
        format!("{}\n", self.render_line(&line))
    }

    /// 渲染完整的一行 markdown（字符串整体渲染时使用）。
    fn render_once(text: &str) -> String {
        let mut md = MarkdownFormatter::new();
        let mut out = md.feed(text);
        out.push_str(&md.flush());
        out
    }

    fn render_line(&mut self, line: &str) -> String {
        let raw = line.trim_end_matches(['\r', '\n']);
        let trim = raw.trim_start();

        // 代码围栏：切换代码块状态，围栏行本身不打印
        if trim.starts_with("```") || trim.starts_with("~~~") {
            self.in_code = !self.in_code;
            return String::new();
        }
        // 代码块内：整体变暗
        if self.in_code {
            return self.paint("\x1b[90m", raw);
        }
        // 空行
        if trim.is_empty() {
            return String::new();
        }
        // 标题：#+ 空格 + 内容 => 青蓝色加粗
        if trim.starts_with('#') {
            let heading = sanitize_inline(trim.trim_start_matches('#').trim_start());
            return self.paint("\x1b[1;36m", &heading.to_string());
        }
        // 分割线：仅由 -/*/_/= 组成且至少 3 个
        if trim.chars().next().is_some()
            && trim.len() >= 3
            && trim
                .chars()
                .all(|c| c == '-' || c == '*' || c == '_' || c == '=')
        {
            return self.paint("\x1b[90m", "────────────────────────");
        }
        // 引用：以 > 开头 => 灰色 ▍ 前缀
        if let Some(rest) = trim.strip_prefix('>') {
            return self.paint(
                "\x1b[90m",
                &format!("▍{}", sanitize_inline(rest.trim_start())),
            );
        }

        // 列表 / 有序列表：仅识别行首标记
        let indent = leading_spaces(raw);
        let body = &raw[indent..];
        let mut out = String::new();
        out.push_str(&" ".repeat(indent));

        if body.len() >= 2
            && (body.starts_with("- ") || body.starts_with("+ ") || body.starts_with("* "))
        {
            out.push_str(&self.paint(
                "",
                &format!("• {}", sanitize_inline(body[2..].trim_start())),
            ));
        } else if let Some((num, rest)) = ordered_head(body) {
            out.push_str(&self.paint("\x1b[1;33m", &format!("{}.", num)));
            out.push(' ');
            out.push_str(&sanitize_inline(rest.trim_start()));
        } else {
            // 普通文本行：直接清洗内联标记
            out.push_str(&sanitize_inline(raw));
        }
        out
    }
}

/// 计算行首空格数（字节）。
fn leading_spaces(s: &str) -> usize {
    s.bytes().take_while(|b| *b == b' ').count()
}

/// 识别有序列表前缀，如 `1. ` 或 `1) `，返回 (序号, 剩余内容)。
fn ordered_head(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() {
        return None;
    }
    let sep = bytes[i];
    if sep != b'.' && sep != b')' {
        return None;
    }
    if i + 1 >= bytes.len() {
        return None;
    }
    Some((s[..i].to_string(), &s[i + 1..]))
}

/// 清洗行内 markdown 标记符号，保留纯文本可读性。
/// - 移除加粗/斜体星号（`**`、`*`）与加税前导`__`、反引号 `` ` ``
/// - 移除链接方括号 `[]`（目标 URL 的括号保留，便于查看地址）
fn sanitize_inline(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '*' | '`' | '[' | ']' => {}
            _ => out.push(c),
        }
    }
    // 移除成对出现的 `__斜体/粗体__` 标记，但保留单个 `_`（下划线常出现在文件名中）
    out = out.replace("__", "");
    out
}

// =============================================================================
// CLI 参数定义
// =============================================================================

/// SinoCode - 中国人的编码神器
///
/// AI 开发框架，支持 GUI 和 CLI 双界面。
/// 完全兼容 Claude Code 插件生态，支持多模型调用。
#[derive(Parser, Debug)]
#[command(
    name = "sinocode",
    version = env!("CARGO_PKG_VERSION"),
    author = "SinoCode Team",
    about = "SinoCode - 中国人的编码神器",
    long_about = "AI 开发框架，支持 GUI 和 CLI 双界面。\n完全兼容 Claude Code 插件生态，支持多模型调用。",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// 用户消息（非交互模式）
    #[arg(short = 'm', long = "message")]
    pub message: Option<String>,

    /// 非交互模式：执行提示词后退出（对标 Claude Code -p）
    #[arg(short = 'p', long = "prompt")]
    pub prompt: Option<String>,

    /// 从标准输入读取提示词（用于管道，对标 Claude Code --stdin）
    #[arg(long = "stdin")]
    pub stdin: bool,

    /// 指定使用的模型（留空则使用配置默认模型）
    #[arg(long = "model", default_value = "")]
    pub model: String,

    /// 使用本地模型（Ollama / LM Studio）
    #[arg(long = "oss", default_value_t = false)]
    pub oss: bool,

    /// 项目路径
    #[arg(short = 'P', long = "project")]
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

    /// 调试输出（比 --verbose 更详细）
    #[arg(long, global = true, default_value_t = false)]
    pub debug: bool,

    /// 启动 TUI 界面
    #[arg(long = "tui", default_value_t = false)]
    pub tui: bool,

    /// Headless 模式：非交互式执行（用于 CI/CD）
    #[arg(long = "headless")]
    pub headless: Option<String>,

    /// 权限模式（配合 Headless 使用）：suggest, auto-edit, full-auto
    #[arg(long = "permission-mode", default_value = "auto-edit")]
    pub permission_mode: String,

    /// 输出格式：text, json, quiet
    #[arg(short = 'o', long = "output-format", default_value = "text")]
    pub output_format: String,

    /// 努力级别：fast, normal, high, ultra（对标 Claude Code /fast /xhigh）
    #[arg(short = 'e', long = "effort")]
    pub effort: Option<String>,

    /// 最大迭代次数（默认取 config 的 agent.max_iterations，未配置时回落到 200）
    #[arg(long = "max-iterations")]
    pub max_iterations: Option<usize>,

    /// 检查更新
    #[arg(long = "check-update", default_value_t = false)]
    pub check_update: bool,

    /// 自动下载并安装更新
    #[arg(long = "auto-update", default_value_t = false)]
    pub auto_update: bool,

    /// 以 MCP Server 模式运行（通过 stdio 暴露工具给外部 AI Agent）
    #[arg(long = "mcp-server", default_value_t = false)]
    pub mcp_server: bool,

    /// 自动确认所有操作（跳过权限提示，对标 --dangerously-skip-permissions）
    #[arg(long = "yes", default_value_t = false)]
    pub yes: bool,

    /// 退出时不自动保存会话
    #[arg(long = "no-save", default_value_t = false)]
    pub no_save: bool,

    /// 指定配置文件路径（默认: ~/.sinocode/config.toml）
    #[arg(long = "config")]
    pub config: Option<String>,

    /// 将非交互模式输出写入文件（而非 stdout）
    #[arg(long = "output")]
    pub output: Option<String>,

    /// 子命令
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// SinoCode CLI 子命令
#[derive(Subcommand, Debug)]
pub enum Commands {
    /// 配置管理
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },

    /// 大模型提供商（LLM Provider）配置管理
    ///
    /// v1.0.442 新增。此前 CLI 只能读配置、切默认模型，**无法创建任何
    /// provider 条目**，导致只安装 CLI 的用户根本配不出可用的大模型 ——
    /// 必须依赖 GUI 先配好。CLI 与 GUI 共享同一份 `~/.sinocode/config.toml`，
    /// 两边配置实时互通。
    Provider {
        #[command(subcommand)]
        action: provider_cmd::ProviderAction,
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

    /// 诊断检查（检查配置、API Key、网络、Git 等）
    Doctor,

    /// 列出可用模型
    Models,

    /// 列出已注册工具
    Tools,

    /// 显示版本信息
    Version,

    /// 显示帮助
    Help,

    /// 生成 Shell 补全脚本（支持 bash/zsh/fish/powershell）
    ///
    /// 示例：
    ///   sinocode completions bash > /etc/bash_completion.d/sinocode
    ///   sinocode completions zsh > "${fpath[1]}/_sinocode"
    ///   sinocode completions fish > ~/.config/fish/completions/sinocode.fish
    ///   sinocode completions powershell | Out-String | Invoke-Expression
    Completions {
        /// 目标 Shell 类型（bash/zsh/fish/powershell/elvish）
        shell: String,
    },

    /// 子代理 worker（内部命令，由 Fork 模式父进程派生）
    ///
    /// 不在帮助中显示，仅供 SubagentManager 调用。
    #[command(hide = true)]
    SubagentWorker {
        /// SubagentConfig JSON 文件路径
        config: String,
        /// 任务文本
        task: String,
    },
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
    /// 安装插件/技能（支持本地路径、git URL、市场名）
    Install {
        /// 要安装的名称（可以是本地路径、git URL，或 <skill>@<marketplace>）
        name: String,
        /// 从 git URL 安装
        #[arg(long)]
        git: bool,
        /// 从本地路径安装
        #[arg(long)]
        path: bool,
        /// 安装作用域：user 或 project
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// 卸载插件/技能
    Uninstall {
        name: String,
        /// 卸载作用域：user 或 project
        #[arg(long, default_value = "user")]
        scope: String,
    },
    /// 列出已安装插件
    List,
    /// 搜索市场中的技能
    Search { query: String },
    /// 市场管理
    Marketplace {
        #[command(subcommand)]
        action: MarketplaceAction,
    },
    /// 更新已安装的插件/技能
    Update { name: Option<String> },
    /// 启用插件/技能
    Enable { name: String },
    /// 禁用插件/技能
    Disable { name: String },
}

/// 市场管理子命令
#[derive(Subcommand, Debug)]
pub enum MarketplaceAction {
    /// 添加市场源
    Add { name: String, source: String },
    /// 列出已配置的市场源
    List,
    /// 移除市场源
    Remove { name: String },
    /// 更新市场清单缓存
    Update { name: Option<String> },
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

    /// Plan Mode 下记录的计划步骤
    planned_steps: Vec<sinocode_core::agent::PlannedStep>,

    /// 累计 Token 使用统计
    total_prompt_tokens: u64,
    total_completion_tokens: u64,

    /// 最大工具调用迭代次数
    max_tool_iterations: usize,

    /// 扩展思考配置
    extended_thinking: ExtendedThinkingConfig,

    /// 定时任务调度器（用于 /schedule 和 /loop 命令）
    scheduler: TaskScheduler,

    /// 输出风格
    output_style: OutputStyle,

    /// Agent 努力级别（Velocity 模式）
    /// 控制 Agent 的执行深度和成本
    agent_effort_level: AgentEffortLevel,

    /// Agent Loop 状态机引擎（核心执行引擎）
    /// 如果创建成功，process_user_message 将通过 AgentLoop 执行，
    /// 获得完整的审批、压缩、检查点等高级功能；
    /// 如果创建失败，降级为简化循环。
    agent_loop: Option<AgentLoop>,

    /// 子代理管理器（v1.0.405：CLI 接线）
    /// 存在时 task / run_subagents_parallel 由 AgentLoop 拦截并真正执行；
    /// 同时 run_subagents_parallel 已按需注册到 executor 的共享注册表。
    /// provider 未配置时为 None，对应工具不注册（避免注册即必败）。
    /// AgentLoop 重建（/model 切换、会话恢复）后需重新注入同一实例。
    subagent_manager: Option<Arc<SubagentManager>>,

    /// 审批决定的发送端（用于向 AgentLoop 发送审批结果）
    approval_tx: Option<tokio::sync::mpsc::Sender<ApprovalDecision>>,

    /// 项目根目录（用于 DreamingEngine 记忆提取等）
    project_dir: PathBuf,

    /// 用户级 MCP 按需中枢（v1.0.467：CLI 补齐 GUI 已有的用户 MCP 能力）
    /// GUI 设置页写入 `%APPDATA%\sinocode\mcp_servers.json` 的服务器（Tavily/Playwright 等）
    /// 此前 CLI 只读项目级 `.mcp.json`，用不上用户级配置。现挂 LazyUserMcpHub，
    /// 与 GUI 同款按需语义（冷启动 + schema 缓存暴露 + 空闲回收）。
    /// 会话结束需保留引用直到进程退出（Arc 内部持有 entries）。
    #[allow(dead_code)]
    lazy_user_mcp: Option<Arc<sinocode_tools::lazy_user_mcp::LazyUserMcpHub>>,

    /// Agent 是否正在运行（用于 Ctrl+C 中断判断）
    agent_running: Arc<AtomicBool>,

    /// 当前推理任务的取消令牌（仅在 agent_loop spawn 期间有效）
    ///
    /// Bug C1 修复：CLI Ctrl+C 之前只设 agent_running 标志，
    /// 但 run_single 循环从不读取此标志，导致中断信号被忽略。
    /// 现在在 spawn 前从 AgentLoop clone 一份令牌保存到这里，
    /// interrupt_agent 调用 token.cancel() 即可让 run_single 顶部
    /// 的 is_cancelled() 检查生效（见 agent.rs run_single / run 循环顶部）。
    agent_cancel_token: Option<CancellationToken>,

    /// 自定义斜杠命令（从 .sinocode/commands/*.md 加载）
    custom_commands: Vec<CustomCommand>,

    /// 自定义 Agent 配置（从 .sinocode/agents/*.md 加载）
    custom_agents: Vec<CustomAgent>,

    /// 插件运行时（用于 Skills 元数据注入和 Skill 加载）
    plugin_runtime: Arc<RwLock<PluginRuntime>>,

    /// 当前会话 ID（用于自动保存和恢复）
    session_id: Option<String>,

    /// 权限规则共享句柄（与 ToolExecutor 共享，支持运行时热更新）
    permission_rules: Arc<StdRwLock<PermissionRules>>,

    /// 自动确认模式（--yes 标志）
    auto_approve: bool,

    /// 退出时不自动保存会话（--no-save 标志）
    no_save: bool,

    /// 设置中的模型上下文窗口（token，general.context_window），
    /// 子代理 token 预算取其 90%
    context_window: usize,

    /// R-FIX-2026-10-12（CLI 补齐）：config.agent 全量快照（AgentLoopConfig）。
    /// AgentLoop 创建/重建时以此为基底，使 permission_mode、auto_approve_low_risk、
    /// 超时族、压缩阈值、output_style、tool_permissions、自动化开关等配置全部生效；
    /// /style、/permissions mode 等会话内切换也同步改这里再重建引擎。
    agent_cfg: AgentLoopConfig,

    /// R-FIX-2026-10-12（CLI 补齐）：Agent 任务模式（build/plan/compose/review/debug），
    /// 与 GUI 的模式状态机对齐（/mode 查看/切换，set_agent_mode 注入引擎）。
    agent_task_mode: sinocode_core::agent_mode::AgentMode,

    /// 详细输出模式（--verbose 标志）
    verbose: bool,
}

/// 批量任务执行结果
struct BatchTaskResult {
    /// 任务描述
    task: String,
    /// 是否成功
    success: bool,
    /// 输出内容
    output: String,
    /// 错误信息（失败时）
    error: String,
}

impl ReplSession {
    /// 创建新的 REPL 会话
    ///
    /// 尝试从路由器的默认提供商创建 AgentLoop。
    /// 如果创建成功，process_user_message 将通过 AgentLoop 执行；
    /// 如果创建失败，降级为简化循环。
    #[allow(clippy::too_many_arguments)]
    fn new(
        router: ModelRouter,
        executor: Arc<ToolExecutor>,
        current_model: String,
        plan_mode: bool,
        project_dir: PathBuf,
        max_iterations: usize,
        plugin_runtime: Arc<RwLock<PluginRuntime>>,
        verbose: bool,
        context_window: usize,
        agent_cfg: AgentLoopConfig,
    ) -> Self {
        // 从工具注册表导出工具定义
        let mut tools = executor
            .registry()
            .all()
            .iter()
            .map(tool_to_definition)
            .collect::<Vec<_>>();

        // 获取权限规则共享句柄（与 executor 共享，/permissions 命令可运行时修改）
        let permission_rules = executor.permission_rules_handle();

        // Claude Code 兼容环境变量
        // CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC：禁用网络类工具
        if std::env::var("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC").is_ok() {
            tools.retain(|t| !matches!(t.function.name.as_str(), "web_search" | "web_fetch"));
        }
        // MAX_THINKING_TOKENS：设置扩展思考预算上限
        let mut extended_thinking = ExtendedThinkingConfig::default();
        if let Ok(val) = std::env::var("MAX_THINKING_TOKENS") {
            if let Ok(tokens) = val.parse::<u32>() {
                extended_thinking.budget_tokens = Some(tokens);
                extended_thinking.enabled = true;
            }
        }

        // 尝试从路由器的默认提供商创建 AgentLoop
        let mut agent_loop = match Self::try_create_agent_loop_with_reason(
            &router,
            &executor,
            &agent_cfg,
            plan_mode,
            max_iterations,
            context_window,
        ) {
            Ok(al) => Some(al),
            Err(reason) => {
                println!("[AgentLoop] 核心引擎创建失败，将使用简化循环");
                println!("[AgentLoop] 原因: {}", reason);
                println!(
                    "[AgentLoop] 提示: 请通过 /config 配置模型提供商和 API 密钥以启用完整功能"
                );
                None
            }
        };

        // 注入 Skills 元数据到系统提示（让模型知道有哪些可用 Skill，以及**怎么用**）
        // v1.0.450：改用规范的 skill_metadata_summary()，它带「用 read_file 读取
        // skill://<技能名>」的加载说明；此前裸列表漏了这一步，Skill 从不被加载使用。
        if let Some(ref mut agent) = agent_loop {
            if let Ok(runtime) = plugin_runtime.try_read() {
                if !runtime.list_skill_metadata().is_empty() {
                    agent.set_skills_metadata(runtime.skill_metadata_summary());
                }
            }
        }

        // v1.0.405：AgentLoop 创建成功（provider 可用）时接线子代理——
        // ① 按需注册 run_subagents_parallel（幂等）；② 创建 SubagentManager
        // 并注入 AgentLoop，使 task / run_subagents_parallel 被拦截后真正执行。
        // 注册表层为 executor 共享，后续重建的 AgentLoop 与批量任务同样可见。
        let subagent_manager = match agent_loop.as_mut() {
            Some(agent) => {
                let mgr = Self::create_subagent_manager(&router, &executor, Some(agent.agent_effort_level().clone()));
                if let Some(ref m) = mgr {
                    agent.set_subagent_manager(m.clone());
                }
                mgr
            }
            None => None,
        };

        // 从 AgentLoop 获取审批 channel 的发送端
        let approval_tx = agent_loop.as_mut().and_then(|al| al.approval_sender());

        if agent_loop.is_some() {
            println!("[AgentLoop] 核心引擎已激活，将使用完整状态机执行");
        }

        // 从 DreamingEngine 加载相关记忆，注入到系统提示词
        let mut initial_messages: Vec<ChatMessage> = Vec::new();
        let mut dreaming = DreamingEngine::new(DreamingConfig::default(), &project_dir);
        let memories = dreaming.get_relevant_memories("", 5);
        if !memories.is_empty() {
            let memory_text = memories
                .iter()
                .map(|m| format!("- {}", m.content))
                .collect::<Vec<_>>()
                .join("\n");
            let memory_prompt = format!(
                "以下是之前会话中提取的重要记忆，请参考这些信息来更好地辅助用户:\n{}",
                memory_text
            );
            initial_messages.push(ChatMessage::system(&memory_prompt));
            println!("[Dreaming] 已加载 {} 条相关记忆", memories.len());
        }

        // 加载自定义斜杠命令（从 .sinocode/commands/*.md 和 .claude/commands/*.md）
        let custom_commands = sinocode_plugins::load_all_custom_commands(&project_dir);
        if !custom_commands.is_empty() {
            println!("[Commands] 已加载 {} 个自定义命令", custom_commands.len());
        }

        // 加载自定义 Agent（从 .sinocode/agents/*.md 和 .claude/agents/*.md）
        let custom_agents = sinocode_plugins::load_all_custom_agents(&project_dir);
        if !custom_agents.is_empty() {
            println!("[Agents] 已加载 {} 个自定义 Agent", custom_agents.len());
        }

        Self {
            messages: initial_messages,
            router,
            executor,
            tools,
            current_model,
            plan_mode,
            planned_steps: Vec::new(),
            total_prompt_tokens: 0,
            total_completion_tokens: 0,
            max_tool_iterations: max_iterations,
            extended_thinking,
            scheduler: TaskScheduler::new(),
            output_style: OutputStyle::Default,
            agent_effort_level: AgentEffortLevel::default(),
            agent_loop,
            subagent_manager,
            approval_tx,
            project_dir,
            lazy_user_mcp: None,
            agent_running: Arc::new(AtomicBool::new(false)),
            agent_cancel_token: None,
            custom_commands,
            custom_agents,
            plugin_runtime,
            session_id: None,
            permission_rules,
            auto_approve: false,
            no_save: false,
            context_window,
            agent_cfg,
            agent_task_mode: sinocode_core::agent_mode::AgentMode::Build,
            verbose,
        }
    }

    /// 尝试创建 AgentLoop 并返回失败原因（用于诊断降级根因）
    ///
    /// R-FIX-2026-10-12（CLI 补齐）：以 `config.agent`（完整 AgentLoopConfig，
    /// 与 GUI 设置页同一份 TOML）为基底，仅覆盖 CLI 运行时决定的字段。
    /// 此前硬编码 `auto_approve_low_risk: true` 且 `..Default()` 兜底，导致
    /// `permission_mode`、审批开关、推理/会话/流式超时、压缩阈值、输出风格、
    /// 逐工具权限、信任工具、自动化开关、cost/token 上限等 20+ 配置项
    /// 「config set 写得进、CLI 运行时不生效」（与 GUI 行为不一致）。
    fn try_create_agent_loop_with_reason(
        router: &ModelRouter,
        executor: &Arc<ToolExecutor>,
        agent_cfg: &AgentLoopConfig,
        plan_mode: bool,
        max_iterations: usize,
        context_window: usize,
    ) -> Result<AgentLoop, String> {
        // 优先绑定用户覆盖模型对应的提供商（如 /model 切换到的提供商），
        // 避免 AgentLoop 始终绑定固定默认提供商导致切模型后请求仍打到旧提供商
        let provider_name = router
            .resolve_agent_provider_name()
            .ok_or_else(|| "未配置默认模型提供商".to_string())?;
        let provider = router
            .get_provider(&provider_name)
            .ok_or_else(|| format!("提供商 '{}' 的 API 密钥未配置或无效", provider_name))?
            .clone();

        let mut config = agent_cfg.clone();
        config.max_iterations = max_iterations;
        config.plan_mode = plan_mode;
        // v1.0.412：子代理预算 = 设置中上下文窗口的 90%
        config.context_window_override = Some(context_window);

        Ok(AgentLoop::new(config, provider, executor.clone()))
    }

    /// v1.0.405：创建子代理管理器并按需注册 run_subagents_parallel。
    ///
    /// 必须在 provider 可用时调用：未接线时 tools crate 内只有
    /// 「子代理管理器未初始化」的失败存根，注册即必败，故 provider
    /// 不可用时返回 None 且不注册，模型不会收到必败工具 schema。
    fn create_subagent_manager(
        router: &ModelRouter,
        executor: &Arc<ToolExecutor>,
        effort: Option<sinocode_models::effort::EffortLevel>,
    ) -> Option<Arc<SubagentManager>> {
        let provider_name = router.resolve_agent_provider_name()?;
        let provider = router.get_provider(&provider_name)?.clone();
        if let Err(e) = executor.registry().register_subagent_tools() {
            tracing::warn!("子代理工具注册失败: {}", e);
        }
        let manager = SubagentManager::new(provider, executor.clone());

        // v1.0.425：创建时即按 effort 解析并发度，而不是等用户切档位才生效
        if let Some(level) = effort {
            // EffortLevel 不实现 Copy：解析与日志各用一次，故先 clone 给解析函数
            let resolved = sinocode_core::subagent::resolve_parallel_concurrency(
                level.clone(),
                Some(sinocode_core::perf::current_tier()),
            );
            manager.set_max_concurrent(resolved);
            tracing::info!("子代理并发度（按努力档位 {:?}）: {}", level, resolved);
        }

        // v1.0.425 P2：批内进度回调。并行批次可能跑数分钟，此前全程零反馈，
        // 用户无法区分"在跑"与"卡死"，也无法知道哪个区域已完成。
        // 这里逐个子代理完成即打印一行，让等待变成可感知的进度。
        manager.set_progress_callback(Some(Arc::new(|ev| {
            let mark = if ev.success { "✓" } else { "✗" };
            tracing::info!(
                "[并行子代理] {}/{} {} {} 完成（{} 轮/ {}ms，完整结论可用 read_tool_result 按 tool_call_id={} 取回）",
                ev.completed,
                ev.total,
                ev.name,
                mark,
                ev.result.iterations,
                ev.duration_ms,
                ev.result.id
            );
        })));

        // v1.0.425 P5：**逐轮**进度回调。只在完成时打一行，长任务中间仍是空白；
        // 这里每个子代理每轮工具调用都上报一次「正在读哪个文件/第几轮/已耗多少 token」，
        // 让几分钟的等待变成可读的流水。
        manager.set_step_callback(Some(Arc::new(|ev| {
            tracing::debug!(
                "[子代理进度] {} 第 {}/{} 轮 · {} → {}（已耗 {} token，本批已完成 {} 个）",
                ev.name,
                ev.iteration,
                ev.max_iterations,
                ev.tool,
                ev.target,
                ev.tokens_used,
                ev.completed_before
            );
        })));

        Some(Arc::new(manager))
    }

    /// 加载 MCP 服务器配置并启动客户端
    ///
    /// 按优先级搜索以下路径：
    /// 1. `{project_dir}/.mcp.json`（Claude Code 标准格式）
    /// 2. `{project_dir}/.sinocode/mcp.json`（SinoCode 格式）
    ///
    /// 两种格式均使用 `mcpServers`（camelCase）字段名，与 Claude Code 兼容。
    async fn load_mcp_clients(&mut self) {
        // 优先尝试 Claude Code 标准路径 .mcp.json
        let claude_path = self.project_dir.join(".mcp.json");
        let sinocode_path = self.project_dir.join(".sinocode").join("mcp.json");
        let config_path = if claude_path.exists() {
            claude_path
        } else if sinocode_path.exists() {
            sinocode_path
        } else {
            return;
        };

        let content = match std::fs::read_to_string(&config_path) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("读取 MCP 配置文件失败: {}", e);
                return;
            }
        };

        let config: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("解析 MCP 配置文件失败: {}", e);
                return;
            }
        };

        let mut clients = Vec::new();

        // 支持 mcpServers (camelCase, Claude Code 标准) 和 mcp_servers (snake_case, 向后兼容)
        let servers = config
            .get("mcpServers")
            .or_else(|| config.get("mcp_servers"))
            .and_then(|v| v.as_object());

        if let Some(servers) = servers {
            for (name, server_config) in servers {
                // auto_connect=false 的服务器跳过：不拉子进程、工具不进提示词，
                // 需要时改为 true 或删除该字段（缺省即自动连接）。
                if server_config.get("auto_connect").and_then(|v| v.as_bool()) == Some(false) {
                    tracing::info!("MCP 服务器 '{}' 已停用（auto_connect=false），跳过", name);
                    continue;
                }
                match Self::create_mcp_client(name, server_config).await {
                    Some(client) => clients.push(client),
                    None => {
                        tracing::warn!("MCP 服务器 '{}' 启动失败，已跳过", name);
                    }
                }
            }
        }

        if !clients.is_empty() {
            let client_count = clients.len();
            if let Some(ref mut al) = self.agent_loop {
                al.set_mcp_clients(clients).await;
                // 安全提示：MCP 服务器会作为子进程运行，可能执行任意代码。
                // 所有 MCP 工具默认标记为 High 风险，需要用户审批才能执行。
                println!(
                    "[MCP] 已启动 {} 个 MCP 服务器（安全提示：MCP 工具需用户审批后执行）",
                    client_count
                );
            } else {
                tracing::warn!("AgentLoop 未创建，MCP 客户端无法设置");
            }
        }
    }

    /// 根据配置创建单个 MCP 客户端
    async fn create_mcp_client(name: &str, config: &serde_json::Value) -> Option<McpClient> {
        // 优先使用 transport 配置（支持 stdio 和 http）
        let client = if let Some(transport) = config.get("transport") {
            let transport_config: McpTransportConfig = serde_json::from_value(transport.clone())
                .map_err(|e| {
                    tracing::warn!("MCP 服务器 '{}' transport 配置解析失败: {}", name, e);
                    e
                })
                .ok()?;
            McpClient::from_transport_config(&transport_config).ok()?
        } else {
            // 向后兼容：使用 command/args/env 格式
            let command = config.get("command").and_then(|v| v.as_str())?;
            let args: Vec<String> = config
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let env: std::collections::HashMap<String, String> = config
                .get("env")
                .and_then(|v| v.as_object())
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();

            let auto_connect = config
                .get("auto_connect")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let server_config = McpServerConfig {
                name: name.to_string(),
                command: command.to_string(),
                args,
                env,
                auto_connect,
            };
            McpClient::new(server_config)
        };

        // 启动并初始化客户端（借鉴 jcode `CONNECT_ON_CALL_TIMEOUT`：30 秒超时边界）
        let mut client = client;
        // 设置服务器名称（用于 MCP 工具名前缀）
        client.set_server_name(name.to_string());
        let start_timeout = std::time::Duration::from_secs(30);
        match tokio::time::timeout(start_timeout, client.start()).await {
            Ok(Ok(())) => {
                tracing::info!("MCP 服务器 '{}' 已启动", name);
                Some(client)
            }
            Ok(Err(e)) => {
                tracing::warn!("MCP 服务器 '{}' 启动失败: {}", name, e);
                let _ = client.stop().await;
                None
            }
            Err(_) => {
                tracing::warn!("MCP 服务器 '{}' 启动超时（30秒），跳过", name);
                let _ = client.stop().await;
                None
            }
        }
    }

    /// 加载用户级 MCP 配置（v1.0.467：CLI 补齐 GUI 已有的用户 MCP 能力）
    ///
    /// 读 `%APPDATA%\sinocode\mcp_servers.json`（与 GUI 设置页同一份文件，
    /// schema 一致），挂 LazyUserMcpHub，按需冷启动 + schema 缓存暴露。
    /// GUI 配的 Tavily/Playwright 在 CLI 也能直接调用。
    /// 与 `load_plugin_mcp` 共享同一个 `SharedMcpClients`（executor 级）。
    /// 文件不存在 / 空对象 → 跳过（不报错）。
    ///
    /// 在 `load_mcp_clients` / `load_plugin_mcp` 之后调用。
    async fn load_user_mcp(&mut self) {
        let path = match dirs::config_dir() {
            Some(d) => d.join("sinocode").join("mcp_servers.json"),
            None => return,
        };
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => return, // 文件不存在：用户未配置
        };
        let v: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("用户级 MCP 配置解析失败（{}）: {}", path.display(), e);
                return;
            }
        };

        let servers = match v.get("servers").cloned() {
            Some(s) => s,
            None => return,
        };

        // 解析服务器列表 → Vec<McpServerConfig>（set_configs 需要的形状）
        let mut configs: Vec<sinocode_tools::McpServerConfig> = Vec::new();
        if let Some(arr) = servers.as_array() {
            for item in arr {
                let raw_name = item.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                if raw_name.is_empty() {
                    continue;
                }
                let auto_connect = item
                    .get("auto_connect")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false);
                // command/args/env 三件套
                let command = item.get("command").and_then(|c| c.as_str()).unwrap_or("").to_string();
                let args: Vec<String> = item
                    .get("args")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| s.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let env: std::collections::HashMap<String, String> = item
                    .get("env")
                    .and_then(|e| e.as_object())
                    .map(|obj| {
                        obj.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                            .collect()
                    })
                    .unwrap_or_default();
                configs.push(sinocode_tools::McpServerConfig {
                    name: raw_name,
                    command,
                    args,
                    env,
                    auto_connect,
                });
            }
        }
        if configs.is_empty() {
            return;
        }

        // 取得（或创建）executor 与 agent 共享的客户端列表（与 load_plugin_mcp 同范式）
        let shared: sinocode_tools::mcp::SharedMcpClients = {
            let handle = self.executor.mcp_clients_handle();
            let existing = handle
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .cloned();
            match existing {
                Some(c) => c,
                None => {
                    let c: sinocode_tools::mcp::SharedMcpClients =
                        Arc::new(tokio::sync::Mutex::new(Vec::new()));
                    self.executor.set_mcp_clients(c.clone());
                    c
                }
            }
        };

        // 取 executor 共享的 ToolRegistry（set_configs 需要 &ToolRegistry）
        let registry: std::sync::Arc<sinocode_tools::ToolRegistry> =
            self.executor.registry().clone();

        // 建中枢（空闲 10 分钟后自动回收子进程）
        let hub = sinocode_tools::lazy_user_mcp::LazyUserMcpHub::new(std::time::Duration::from_secs(
            600,
        ));
        hub.set_configs(configs.clone(), &registry, &shared).await;
        self.lazy_user_mcp = Some(hub.clone());

        // 关键接线：把 hub 注入 executor，execute_mcp_tool 命中 mcp__{name}__ 前缀
        // 时经 executor.lazy_user_mcp_hub() → ensure_active 冷启动（差距 4 生效点）。
        // AgentLoop 经 executor 读同一份 hub（agent.rs:5702 self.executor.lazy_user_mcp_hub()），
        // 无需额外注入 AgentLoop。
        self.executor.set_lazy_user_mcp_hub(hub);

        tracing::info!(
            "已加载 {} 个用户级 MCP 服务器（LazyUserMcpHub，按需冷启动）",
            configs.len()
        );
    }

    /// 读取用户在 `.mcp.json` / `.sinocode/mcp.json` 中声明的 MCP 服务器名
    ///
    /// 包含 auto_connect=false 的条目：这些名字属于用户配置，插件包声明
    /// 同名服务器时用户配置优先（不自动连接、不进按需表）。
    fn user_mcp_server_names(&self) -> std::collections::HashSet<String> {
        let mut names = std::collections::HashSet::new();
        for path in [
            self.project_dir.join(".mcp.json"),
            self.project_dir.join(".sinocode").join("mcp.json"),
        ] {
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) else {
                continue;
            };
            if let Some(obj) = v
                .get("mcpServers")
                .or_else(|| v.get("mcp_servers"))
                .and_then(|x| x.as_object())
            {
                names.extend(obj.keys().cloned());
            }
        }
        names
    }

    /// 加载已安装插件包声明的 MCP 服务器
    ///
    /// - 非按需：宿主自动连接（trusted，允许 127.0.0.1），用户同名优先；
    /// - 按需：生成懒连接表注入会话级 OnDemandMcpHub，技能加载时才连接。
    ///
    /// 在 `load_mcp_clients` 之后调用，与其共享同一个 SharedMcpClients。
    async fn load_plugin_mcp(&mut self) {
        // 取得（或创建）executor 与 agent 共享的客户端列表
        let shared: sinocode_tools::mcp::SharedMcpClients = {
            let handle = self.executor.mcp_clients_handle();
            let existing = handle
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .cloned();
            match existing {
                Some(c) => c,
                None => {
                    let c: sinocode_tools::mcp::SharedMcpClients =
                        Arc::new(tokio::sync::Mutex::new(Vec::new()));
                    self.executor.set_mcp_clients(c.clone());
                    c
                }
            }
        };

        let user_names = self.user_mcp_server_names();
        let table = sinocode_core::on_demand_mcp::reconcile_plugin_transports(
            &self.project_dir,
            &user_names,
            self.executor.registry(),
            &shared,
        )
        .await;

        let Some(al) = self.agent_loop.as_mut() else {
            tracing::warn!("AgentLoop 未创建，插件 MCP 无法注入");
            return;
        };

        if !table.is_empty() {
            let hub = sinocode_core::on_demand_mcp::OnDemandMcpHub::new();
            hub.set_table(table).await;
            al.set_on_demand_hub(hub);
        }

        // 重新挂载共享列表，刷新 AgentLoop 的工具定义（含新连接的插件 MCP）
        al.set_mcp_clients_shared(shared).await;
    }

    /// 检查 Agent 是否正在运行
    fn is_agent_running(&self) -> bool {
        self.agent_running.load(Ordering::Relaxed)
    }

    /// R3b-10: agent_running RAII 守卫
    /// 确保 agent_running 在任何情况下（panic、future drop、正常返回）都被复位为 false。
    /// 此前若 process_user_message_inner panic 或被 tokio::select! 取消，
    /// agent_running 会卡在 true，导致后续 Ctrl+C 误判为"推理中"而非退出。
    /// 使用 Arc::clone 持有独立的 Arc<AtomicBool>，避免借用 &self 导致后续 &mut self 调用冲突。
    fn agent_running_guard(&self) -> impl Drop {
        struct Guard(Arc<AtomicBool>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Relaxed);
            }
        }
        Guard(self.agent_running.clone())
    }

    /// 中断当前正在运行的 Agent
    ///
    /// Bug C1 修复：此前仅设置 `agent_running` 标志，但 AgentLoop 的
    /// `run_single` / `run` 循环从不读取此标志，导致 Ctrl+C 完全无法
    /// 终止推理。现改为优先调用 `cancellation_token.cancel()`，
    /// 让循环顶部的 `is_cancelled()` 检查生效并优雅退出。
    fn interrupt_agent(&mut self) {
        // 优先触发取消令牌（让正在 run_single 中 await 的循环立即响应）
        if let Some(token) = self.agent_cancel_token.take() {
            token.cancel();
        }
        // 兼容标志：部分简化循环路径仍读取 agent_running
        self.agent_running.store(false, Ordering::Relaxed);
    }

    /// 处理用户输入，执行一轮 Agent 循环
    ///
    /// 优先通过 AgentLoop 状态机引擎执行，获得完整的审批、压缩、检查点功能。
    /// 如果 AgentLoop 不可用，降级为简化循环。
    async fn process_user_message(&mut self, user_message: &str) -> anyhow::Result<()> {
        // R3b-10: 使用 RAII 守卫确保 agent_running 在任何退出路径下都被复位
        self.agent_running.store(true, Ordering::Relaxed);
        let _guard = self.agent_running_guard();

        self.process_user_message_inner(user_message).await
    }

    /// 使用自定义 Agent 配置处理用户输入
    ///
    /// 与 `process_user_message` 的区别：
    /// 1. 将 Agent 的 system_prompt 注入为 system 角色消息（而非 user 消息前缀）
    /// 2. 如果 Agent 指定了 model，临时切换模型，执行后恢复
    /// 3. 如果 Agent 指定了 allowed_tools，临时过滤工具集，执行后恢复
    async fn process_with_agent(&mut self, agent: &CustomAgent, args: &str) -> anyhow::Result<()> {
        // 1. 渲染 system_prompt
        let system_prompt = agent.render_prompt(args);

        // 2. 构造用户消息
        let user_message = if args.is_empty() {
            "请根据上述指令开始工作。".to_string()
        } else {
            args.to_string()
        };

        // 3. 保存需要恢复的状态
        let saved_model = self.current_model.clone();
        let saved_tools = self.tools.clone();
        let saved_override = self.router.user_override();
        let messages_len_before = self.messages.len();

        // 4. 应用 Agent 配置
        // 4a. 注入 system 消息
        self.messages.push(ChatMessage::system(&system_prompt));

        // 4b. 切换模型（如果指定）
        if let Some(model) = &agent.model {
            self.current_model = model.clone();
            self.router.set_user_override(Some(model.clone()));
        }

        // 4c. 过滤工具集（如果指定）
        if let Some(allowed) = &agent.allowed_tools {
            if !allowed.is_empty() {
                self.tools = self
                    .tools
                    .iter()
                    .filter(|t| allowed.iter().any(|a| a == &t.function.name || a == "All"))
                    .cloned()
                    .collect::<Vec<_>>();
            }
        }

        // 5. 执行
        // R3b-10: 使用 RAII 守卫确保 agent_running 复位
        self.agent_running.store(true, Ordering::Relaxed);
        let _guard = self.agent_running_guard();
        let result = self.process_user_message_inner(&user_message).await;

        // 6. 恢复状态
        self.current_model = saved_model;
        self.tools = saved_tools;
        self.router.set_user_override(saved_override);

        // 7. 移除注入的 system 消息（避免污染后续对话历史）
        // 只移除我们注入的那一条，位置在 messages_len_before
        if self.messages.len() > messages_len_before {
            let idx = messages_len_before;
            if self.messages[idx].role == "system" {
                self.messages.remove(idx);
            }
        }

        result
    }

    /// 处理用户输入的内部实现
    /// v1.0.463：提取消息中的 `@image:<本地路径>` 引用并加载为多模态图片。
    ///
    /// GUI 通过文件选择/粘贴获得图片；CLI 唯一自然入口是与其它 @ 引用一致的
    /// 文本语法。返回 `(移除标记后的文本, (media_type, base64) 列表, 加载错误)`。
    /// 相对路径相对项目根解析；支持 png/jpeg/gif/webp；单张上限 20MB。
    /// 无任何 @image: 引用时原文返回（零拷贝路径不做无谓重建）。
    fn extract_image_references(
        message: &str,
        project_root: &std::path::Path,
    ) -> (String, Vec<(String, String)>, Vec<String>) {
        use base64::Engine as _;
        let re = regex::Regex::new(r"(?:^|\s)@image:(?P<path>[^\s]+)").expect("固定正则");
        if !message.contains("@image:") {
            return (message.to_string(), Vec::new(), Vec::new());
        }
        let mut images = Vec::new();
        let mut errors = Vec::new();
        let mut out = String::new();
        let mut last = 0usize;
        for caps in re.captures_iter(message) {
            let whole = caps.get(0).expect("整体匹配必存在");
            // 保留匹配之前的正文（含 @ 前的空白），仅丢弃 "@image:xxx" 本体
            out.push_str(&message[last..whole.start()]);
            last = whole.end();
            let raw = caps.name("path").expect("path 组必存在").as_str();
            let path = std::path::PathBuf::from(raw);
            let full = if path.is_absolute() {
                path
            } else {
                project_root.join(&path)
            };
            let ext = full
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let media = match ext.as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "gif" => "image/gif",
                "webp" => "image/webp",
                other => {
                    errors.push(format!(
                        "@image:{}：不支持的图片格式 .{}（仅支持 png/jpg/jpeg/gif/webp）",
                        raw, other
                    ));
                    continue;
                }
            };
            match std::fs::read(&full) {
                Ok(bytes) => {
                    const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
                    if bytes.len() > MAX_IMAGE_BYTES {
                        errors.push(format!(
                            "@image:{}：图片超过 20MB 上限（{} 字节）",
                            raw,
                            bytes.len()
                        ));
                        continue;
                    }
                    images.push((
                        media.to_string(),
                        base64::engine::general_purpose::STANDARD.encode(&bytes),
                    ));
                }
                Err(e) => errors.push(format!(
                    "@image:{}：读取失败：{}（解析路径 {}）",
                    raw,
                    e,
                    full.display()
                )),
            }
        }
        out.push_str(&message[last..]);
        (out, images, errors)
    }

    async fn process_user_message_inner(&mut self, user_message: &str) -> anyhow::Result<()> {
        // 检查 AgentLoop 是否可用
        let use_agent_loop = self.agent_loop.is_some();

        if use_agent_loop {
            // 取出 AgentLoop，执行后再放回
            // 使用 if let 而非 unwrap，避免因状态不一致导致 panic
            let mut agent_loop = match self.agent_loop.take() {
                Some(al) => al,
                None => {
                    anyhow::bail!("AgentLoop 状态异常：is_some() 为 true 但 take() 返回 None");
                }
            };

            // 在取出 AgentLoop 前获取审批 channel（用于事件处理）
            let approval_tx = agent_loop.approval_sender();

            // 显示路由信息（model 名复用于图片能力检测）
            let mut routed_model: Option<String> = None;
            if let Ok((provider_name, model_name)) = self.router.route_info(user_message) {
                println!("[路由] 提供商: {}, 模型: {}", provider_name, model_name);
                routed_model = Some(model_name);
            }

            // v1.0.463：CLI 多模态输入 @image:<路径>（对齐 GUI 的图片附件通道）。
            // 必须在 run_single 之前 set_initial_images（run_single 注入当轮 user 消息时
            // 消费）；任何加载/能力错误都中止本轮并把 agent_loop 放回，状态不丢。
            let (cleaned_message, images, image_errors) =
                Self::extract_image_references(user_message, &self.project_dir);
            if !image_errors.is_empty() {
                for err in &image_errors {
                    println!("[图片错误] {}", err);
                }
                println!("请修正 @image: 引用后重发（本轮消息未发送）。");
                self.agent_loop = Some(agent_loop);
                return Ok(());
            }
            if !images.is_empty() {
                let supported = routed_model
                    .as_deref()
                    .and_then(|m| self.router.supports_images(m))
                    .unwrap_or(true); // 能力位查不到（如本地 OSS）不拦，交由模型侧处理
                if !supported {
                    println!(
                        "[图片错误] 当前模型 {} 不支持图片输入，请用 /model 切换多模态模型后重发（本轮消息未发送）。",
                        routed_model.as_deref().unwrap_or("?")
                    );
                    self.agent_loop = Some(agent_loop);
                    return Ok(());
                }
                println!("[图片] 已附带 {} 张图片", images.len());
                agent_loop.set_initial_images(images);
            }

            // 订阅事件流，用于实时输出
            let event_rx = agent_loop.subscribe();

            // Bug C1 修复：在 spawn 前 clone cancellation_token 保存到 self，
            // Ctrl+C 时 interrupt_agent 可调用 token.cancel() 让 run_single
            // 顶部的 is_cancelled() 检查生效
            self.agent_cancel_token = Some(agent_loop.cancellation_token().clone());

            // 并发执行：run_single 在后台运行，process_agent_events 实时消费事件
            // Agent 完成后通知事件消费者进入“排空模式”。
            // 注意：event_tx 在 ToolExecutor 中有 clone，event channel 永远不会收到 None，
            // 若只等 rx.recv() 会永久阻塞 → 交互模式在“[路由]”后卡死无输出的根因。
            // 用 done 信号在 run_single 结束时唤醒事件消费并退出。
            let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
            // 使用移除 @image: 标记后的文本（图片已走多模态块注入）
            let user_msg_owned = cleaned_message;
            let agent_handle = tokio::spawn(async move {
                let result = agent_loop.run_single(user_msg_owned).await;
                let _ = done_tx.send(());
                // 将 agent_loop 和结果一起返回，避免丢失
                (agent_loop, result)
            });

            // 实时处理事件流输出（与 run_single 并发）
            let mut content_streamed = false; // 推理内容是否已通过事件流实时输出
            if let Some(rx) = event_rx {
                content_streamed = self
                    .process_agent_events(rx, approval_tx.as_ref(), done_rx)
                    .await;
            } else {
                // 没有事件流，仍需等待 agent_handle 完成
                drop(approval_tx);
            }

            // 等待 run_single 完成，取回 agent_loop 和结果
            let (mut returned_agent_loop, inner_result) = agent_handle
                .await
                .map_err(|e| anyhow::anyhow!("Agent 执行异常: {}", e))?;

            // Bug C1 修复：推理结束（无论成功失败）后清理取消令牌，
            // 避免下一轮 Ctrl+C 误触发已结束任务的 token
            self.agent_cancel_token = None;

            let result = inner_result;

            match result {
                Ok(run_result) => {
                    // 同步 AgentLoop 的对话历史到 ReplSession
                    self.messages = returned_agent_loop.messages().to_vec();

                    // 更新 Token 统计：用 agent 累计的输入/输出 token 精确累加，
                    // 而非把 totals 单值错误地塞入 prompt_tokens（修复 /cost 统计错乱）
                    self.total_prompt_tokens += run_result.input_tokens;
                    self.total_completion_tokens += run_result.output_tokens;

                    if !run_result.success {
                        println!("\n[AgentLoop] 执行未成功: {}", run_result.message);
                    } else if !content_streamed {
                        // 仅当推理内容未通过事件流实时输出时，才在此一次性兜底打印，
                        // 避免与已流式输出的内容重复。
                        let answer = run_result.message.trim();
                        if !answer.is_empty() {
                            println!();
                            print!("{}", MarkdownFormatter::render_once(answer));
                            println!();
                        }
                    }

                    // 显示执行统计
                    if run_result.tool_call_count > 0 {
                        let secs = run_result.duration_ms as f64 / 1000.0;
                        println!(
                            "[AgentLoop] 工具调用: {} 次, Token(入/出/总): {}/{}/{}, 耗时: {:.1}s",
                            run_result.tool_call_count,
                            run_result.input_tokens,
                            run_result.output_tokens,
                            run_result.tokens_used,
                            secs
                        );
                    }

                    // 将 AgentLoop 放回，并刷新审批 channel
                    self.approval_tx = returned_agent_loop.approval_sender();
                    self.agent_loop = Some(returned_agent_loop);
                }
                Err(e) => {
                    println!("\n[AgentLoop] 执行错误: {}", e);
                    // AgentLoop 执行失败，降级到简化循环重试
                    println!("[AgentLoop] 降级到简化循环重试...");
                    // 不放回 AgentLoop，后续使用简化循环
                    self.approval_tx = None;
                    return self.process_via_simple_loop(user_message).await;
                }
            }
            Ok(())
        } else {
            // 降级：使用简化循环
            self.process_via_simple_loop(user_message).await
        }
    }

    /// 处理 AgentLoop 的事件流，转换为 CLI 输出
    ///
    /// 将 AgentStreamEvent 转换为终端输出：
    /// - Token -> 流式文本输出
    /// - Thinking -> 灰色 ANSI 思考过程
    /// - ToolCallStarted -> 工具调用信息
    /// - ToolCallFinished -> 工具执行结果
    /// - CompactionPerformed -> 压缩通知
    /// - ApprovalRequired -> 审批提示
    /// - Done -> 完成通知
    /// - Error -> 错误输出
    pub async fn process_agent_events(
        &self,
        mut rx: tokio::sync::mpsc::Receiver<AgentStreamEvent>,
        approval_tx: Option<&tokio::sync::mpsc::Sender<ApprovalDecision>>,
        mut done_rx: tokio::sync::oneshot::Receiver<()>,
    ) -> bool {
        use std::io::Write;

        // 推理进度指示器：在 token 流式输出间隙显示 spinner
        let mut spinner: Option<spinner::Spinner> = None;
        let mut last_token_time = std::time::Instant::now();
        const SPINNER_IDLE_MS: u64 = 2000; // 2秒无输出时显示 spinner
        let mut has_output_content = false; // 跟踪是否已通过 Token 事件输出内容
        let mut md = MarkdownFormatter::new(); // 流式 markdown 渲染器（按行缓冲）

        'content_loop: loop {
            tokio::select! {
                    // Agent 已完成：进入排空模式，消费残余事件（2 秒超时）后退出
                    _ = &mut done_rx => {
                        self.drain_events(&mut rx, &mut spinner, &mut has_output_content, &mut md).await;
                        break 'content_loop;
                    }
                    event = rx.recv() => {
                // 收到事件：
                let event = match event {
                    Some(ev) => ev,
                    None => break 'content_loop,
                };
                // 检查中断标志
                if !self.agent_running.load(Ordering::Relaxed) {
                    if let Some(s) = spinner.take() {
                        s.stop();
                    }
                    println!("\n[中断] 推理已取消");
                    break 'content_loop;
                }

                match event {
                    AgentStreamEvent::User { .. } => {
                        // 用户消息已在 prompt 中显示，无需重复输出
                    }
                    AgentStreamEvent::Token(text) => {
                        // 收到 token 时停止 spinner
                        if let Some(s) = spinner.take() {
                            s.stop();
                        }
                        // 流式文本输出（经 markdown 渲染）
                        let rendered = md.feed(&text);
                        if !rendered.is_empty() {
                            print!("{}", rendered);
                            let _ = std::io::stdout().flush();
                        }
                        last_token_time = std::time::Instant::now();
                        has_output_content = true;
                    }
                    AgentStreamEvent::Thinking { content } => {
                        // 收到 thinking 时停止 spinner
                        if let Some(s) = spinner.take() {
                            s.stop();
                        }
                        // 灰色 ANSI 显示思考过程
                        // verbose 模式下显示完整思考内容，否则只显示前 200 字符
                        let display = if self.verbose {
                            content
                        } else {
                            let truncated: String = content.chars().take(200).collect();
                            if content.chars().count() > 200 {
                                format!("{}...（思考内容较长，使用 --verbose 查看完整内容）", truncated)
                            } else {
                                truncated
                            }
                        };
                        print!("\x1b[90m{}\x1b[0m", display);
                        let _ = std::io::stdout().flush();
                        last_token_time = std::time::Instant::now();
                    }
                    AgentStreamEvent::StateChanged { from, to } => {
                        // 状态变更（仅 verbose 模式显示）
                        if self.verbose {
                            println!("\x1b[2m[AgentLoop] 状态变更: {} -> {}\x1b[0m", from, to);
                        }
                        tracing::debug!("[AgentLoop] 状态变更: {} -> {}", from, to);
                    }
                    AgentStreamEvent::InferenceComplete { content, has_tool_calls, prompt_tokens, completion_tokens, .. } => {
                        // 如果没有通过 Token 事件输出过内容，且 content 不为空，则显示内容
                        if !has_output_content && !content.is_empty() {
                            let mut rendered = md.feed(&content);
                            rendered.push_str(&md.flush());
                            print!("{}", rendered);
                            let _ = std::io::stdout().flush();
                            has_output_content = true;
                        }
                        if has_tool_calls {
                            println!("\n[AgentLoop] 推理完成，检测到工具调用");
                        }
                        // 显示 Token 使用量（如果可用）
                        if let (Some(p), Some(c)) = (prompt_tokens, completion_tokens) {
                            println!("[Token 使用: {} 输入 + {} 输出 = {} 总计]", p, c, p + c);
                        }
                    }
                    AgentStreamEvent::ToolCallStarted { call_id: _, tool_name, arguments } => {
                        println!("\n[工具调用] {}({})", tool_name, truncate_str(&arguments, 100));
                    }
                    AgentStreamEvent::ToolCallFinished { call_id: _, tool_name, success, duration_ms, error_message, .. } => {
                        if success {
                            println!("[工具结果] {} 成功 (耗时: {:.1}s)", tool_name, duration_ms as f64 / 1000.0);
                        } else {
                            // R-v1.0.308：失败时打印具体失败原因（不再只有"失败"二字）
                            let reason = error_message.as_deref().unwrap_or("原因未知");
                            println!("[工具结果] {} 失败 (耗时: {:.1}s): {}", tool_name, duration_ms as f64 / 1000.0, reason);
                        }
                    }
                    AgentStreamEvent::CompactionPerformed { messages_before, messages_after, summary, .. } => {
                        println!("\n[AgentLoop] 上下文已压缩: {} → {} 条消息", messages_before, messages_after);
                        if let Some(s) = summary {
                            // 仅打印摘要头（首行），避免刷屏；摘要全文已持久化
                            let head = s.lines().next().unwrap_or(&s).trim();
                            println!("[AgentLoop] 压缩摘要: {}", head);
                        }
                    }
                    AgentStreamEvent::IterationProgress { current, max } => {
                        if self.verbose {
                            println!("\x1b[2m[AgentLoop] 迭代进度: {}/{}\x1b[0m", current, max);
                        }
                        tracing::debug!("[AgentLoop] 迭代进度: {}/{}", current, max);
                    }
                    AgentStreamEvent::ApprovalRequired { tools } => {
                        println!("\n━━━ 操作审批 ━━━");
                        for (name, risk, args) in &tools {
                            println!("工具: {}", name);
                            println!("风险: {}", risk);

                            // 解析参数 JSON，显示操作详情
                            let args_value: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
                            match name.as_str() {
                                "run_command" => {
                                    if let Some(cmd) = args_value.get("command").and_then(|v| v.as_str()) {
                                        diff_preview::print_diff_preview(
                                            &diff_preview::render_command_preview(cmd)
                                        );
                                    }
                                }
                                "edit_file" => {
                                    let path = args_value.get("file_path")
                                        .or_else(|| args_value.get("path"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("(未知路径)");
                                    let old_str = args_value.get("old_str")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let new_str = args_value.get("new_str")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    diff_preview::print_diff_preview(
                                        &diff_preview::render_edit_diff(path, old_str, new_str)
                                    );
                                }
                                "write_file" => {
                                    let path = args_value.get("file_path")
                                        .or_else(|| args_value.get("path"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("(未知路径)");
                                    let new_content = args_value.get("content")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let old_content = diff_preview::read_file_content(path);
                                    diff_preview::print_diff_preview(
                                        &diff_preview::render_write_diff(
                                            path,
                                            old_content.as_deref(),
                                            new_content,
                                        )
                                    );
                                }
                                "delete_file" => {
                                    if let Some(path) = args_value.get("file_path").or_else(|| args_value.get("path")).and_then(|v| v.as_str()) {
                                        println!("删除: {}", path);
                                    }
                                }
                                _ => {
                                    // 显示所有参数
                                    if !args_value.is_null() {
                                        println!("参数: {}", serde_json::to_string_pretty(&args_value).unwrap_or_default());
                                    }
                                }
                            }
                            println!("---");
                        }
                        println!("━━━━━━━━━━━━━━━");

                        // 交互式审批（--yes 标志自动批准）
                        if let Some(tx) = approval_tx {
                            if self.auto_approve {
                                // --yes 模式：自动批准
                                if let Err(e) = tx.send(ApprovalDecision::Approved).await {
                                    tracing::warn!("发送审批决定失败（agent 可能已退出）: {}", e);
                                }
                            } else {
                                print!("[y] 批准 [n] 拒绝 [a] 全部批准: ");
                                let _ = std::io::stdout().flush();

                                let mut input = String::new();
                                let _ = std::io::stdin().read_line(&mut input);
                                let answer = input.trim().to_lowercase();

                                let decision = match answer.as_str() {
                                    "y" | "yes" => ApprovalDecision::Approved,
                                    "a" | "all" => ApprovalDecision::ApprovedAll,
                                    _ => ApprovalDecision::Rejected { reason: "用户拒绝".to_string() },
                                };

                                // Bug L3 修复：审批决定丢失会导致 agent 永久阻塞，必须记录
                                if let Err(e) = tx.send(decision).await {
                                    tracing::warn!("发送审批决定失败（agent 可能已退出）: {}", e);
                                }
                            }
                        } else {
                            // 没有审批 channel，自动拒绝
                            println!("[审批] 无审批通道，自动拒绝");
                        }
                    }
                    AgentStreamEvent::Done { output } => {
                        // 如果之前没有通过 Token 或 InferenceComplete 输出内容，则显示最终输出
                        if !has_output_content {
                            match &output {
                                AgentOutput::Text(text) => {
                                    if !text.is_empty() {
                                        println!("{}", text);
                                    }
                                }
                                AgentOutput::ToolCalls(calls) => {
                                    if !calls.is_empty() {
                                        println!("\n[AgentLoop] 任务完成，共调用 {} 个工具", calls.len());
                                    }
                                }
                                AgentOutput::ToolResult { tool_name, result, .. } => {
                                    println!("\n[AgentLoop] 工具 {} 执行完成", tool_name);
                                    if result.success {
                                        if let Some(ref content) = result.content {
                                            let preview: String = content.chars().take(200).collect();
                                            println!("  结果: {}", preview);
                                        }
                                    } else if let Some(ref err) = result.error {
                                        println!("  错误: {}", err);
                                    }
                                }
                                AgentOutput::Error(err) => {
                                    println!("\n[AgentLoop] 错误: {}", err);
                                }
                            }
                        }
                        println!();
                    }
                    AgentStreamEvent::Error(msg) => {
                        println!("\n[AgentLoop] 错误: {}", msg);
                    }
                    AgentStreamEvent::Warning(msg) => {
                        println!("\n[AgentLoop] 警告: {}", msg);
                    }
                    AgentStreamEvent::System(msg) => {
                        // R-FIX-2026-10-12：斜杠系统命令（/clear /save /export 等）的执行回执
                        println!("\n[系统] {}", msg);
                    }
                    AgentStreamEvent::PermissionRequired { tools } => {
                        println!("\n━━━ 权限请求 ━━━");
                        for (name, reason, args) in &tools {
                            println!("工具: {}", name);
                            println!("原因: {}", reason);
                            let args_value: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
                            if let Some(cmd) = args_value.get("command").and_then(|v| v.as_str()) {
                                diff_preview::print_diff_preview(
                                    &diff_preview::render_command_preview(cmd)
                                );
                            }
                        }
                        println!("━━━━━━━━━━━━━━━");

                        // 交互式审批：本次允许 / 本项目始终允许 / 不允许 三选一。
                        // 之前此分支只打印不发送审批决定，导致 Agent 在 WaitingApproval 处
                        // 收不到决定而直接失败/挂起。
                        if let Some(tx) = approval_tx {
                            if self.auto_approve {
                                // --yes 模式：自动批准本次
                                if let Err(e) = tx.send(ApprovalDecision::Approved).await {
                                    tracing::warn!("发送权限审批决定失败（agent 可能已退出）: {}", e);
                                }
                            } else {
                                print!("[1] 本次允许  [a] 本项目始终允许  [n/其他] 不允许: ");
                                let _ = std::io::stdout().flush();
                                let mut input = String::new();
                                let _ = std::io::stdin().read_line(&mut input);
                                let answer = input.trim().to_lowercase();
                                let decision = match answer.as_str() {
                                    "1" | "y" | "yes" | "allow" => ApprovalDecision::Approved,
                                    "a" | "all" | "always" => ApprovalDecision::ApprovedAll,
                                    _ => ApprovalDecision::Rejected { reason: "用户不允许".to_string() },
                                };
                                if let Err(e) = tx.send(decision).await {
                                    tracing::warn!("发送权限审批决定失败（agent 可能已退出）: {}", e);
                                }
                            }
                        } else {
                            // 没有审批通道，拒绝本次但保持循环，避免 Agent 永久阻塞
                            println!("[权限] 无审批通道，自动拒绝本次");
                        }
                    }
                    AgentStreamEvent::PlanGenerated { plan_path, content } => {
                        println!("\n📋 计划已生成: {}", plan_path);
                        println!("{}", truncate_str(&content, 500));
                    }
                    AgentStreamEvent::PlanApproved { steps } => {
                        println!("\n✅ 计划已批准，共 {} 个步骤", steps);
                    }
                    AgentStreamEvent::PlanRejected => {
                        println!("\n❌ 计划已拒绝");
                    }
                    AgentStreamEvent::ReviewStarted { dimension } => {
                        println!("📋 审查维度: {} ...", dimension);
                    }
                    AgentStreamEvent::ReviewCompleted { dimension, score, issue_count } => {
                        println!("📋 审查完成: {} (评分: {}/10, 问题: {} 个)", dimension, score, issue_count);
                    }
                    AgentStreamEvent::ReviewSummary { markdown } => {
                        println!("\n{}\n", markdown);
                    }
                    AgentStreamEvent::SimplifyStarted { file_path } => {
                        println!("🔧 简化分析: {} ...", file_path);
                    }
                    AgentStreamEvent::SimplifyCompleted { file_path, suggestion_count, lines_savable } => {
                        println!("🔧 简化完成: {} ({} 个建议, 可节省 {} 行)", file_path, suggestion_count, lines_savable);
                    }
                    AgentStreamEvent::CommandOutput { stream_type, line } => {
                        // 流式命令输出：stdout 正常显示，stderr 用黄色提示
                        if stream_type == "stderr" {
                            println!("\x1b[33m{}\x1b[0m", line);
                        } else {
                            println!("{}", line);
                        }
                        let _ = std::io::stdout().flush();
                    }
                    AgentStreamEvent::RuleTriggered { rule_name, matched_text, reminder, trigger_count } => {
                        println!("\x1b[33m⚠ 流式规则 '{}' 触发（第{}次）\x1b[0m", rule_name, trigger_count);
                        println!("\x1b[33m  匹配: {}\x1b[0m", matched_text);
                        println!("\x1b[36m  提醒: {}\x1b[0m", reminder);
                        println!("\x1b[33m  正在注入规则并重试...\x1b[0m");
                    }
                    AgentStreamEvent::SessionStats { total_input_tokens, total_output_tokens, total_cost_usd, tool_call_count, per_tool_token_stats: _, iteration_count, elapsed_duration_ms } => {
                        let elapsed_str = if elapsed_duration_ms > 0 {
                            let total_secs = elapsed_duration_ms / 1000;
                            let mins = total_secs / 60;
                            let secs = total_secs % 60;
                            format!("，任务耗时：{}分{}秒", mins, secs)
                        } else {
                            String::new()
                        };
                        println!("\x1b[2m📊 会话统计: {} 入 / {} 出 tokens, ${:.4}, {} 次工具调用, {} 轮迭代{}\x1b[0m",
                            total_input_tokens, total_output_tokens, total_cost_usd, tool_call_count, iteration_count, elapsed_str);
                    }
                    AgentStreamEvent::InferenceStart { model_name, iteration, .. } => {
                        if let Some(m) = model_name {
                            println!("\x1b[2m🤖 推理开始: {} (第 {} 轮)\x1b[0m", m, iteration + 1);
                        } else {
                            println!("\x1b[2m🤖 推理开始 (第 {} 轮)\x1b[0m", iteration + 1);
                        }
                    }
                    AgentStreamEvent::TaskSteps { steps, current } => {
                        // 任务进度步骤（verbose 模式下显示）
                        if self.verbose {
                            println!("\x1b[2m📋 任务进度: {}/{} 步\x1b[0m", current, steps.len());
                            for (i, step) in steps.iter().enumerate() {
                                let marker = if i < current { "✅" } else { "⬜" };
                                println!("  {} {}. {}", marker, i + 1, step);
                            }
                        }
                    }
                    AgentStreamEvent::StreamKeepalive { .. } => {
                        // 流式心跳事件：CLI 无需处理，保持连接活跃即可
                    }
                    // v1.0.433：并行子代理（run_subagents_parallel）整批结束前不发 ToolCallFinished，
                    // 否则 CLI 上会出现长时间只有一行「工具调用」的空白。这里把运行期进度也打出来。
                    AgentStreamEvent::SubagentProgress { name, completed, total, success, detail } => {
                        let mark = if success { "✅" } else { "❌" };
                        let tail = if detail.is_empty() {
                            String::new()
                        } else {
                            format!(" — {}", truncate_str(&detail, 120))
                        };
                        println!("\x1b[2m{} 子代理 {} 完成 {}/{}{}\x1b[0m", mark, name, completed, total, tail);
                    }
                    AgentStreamEvent::SubagentStep { name, completed, total, action } => {
                        // 步骤事件频率较高（每子代理每轮一次），仅在 verbose 下展示
                        if self.verbose {
                            println!(
                                "\x1b[2m[子代理] {} 正在执行: {}/{} {}\x1b[0m",
                                name, completed, total, truncate_str(&action, 120)
                            );
                        }
                    }
                    AgentStreamEvent::ToolExecuted {
                        tool_name,
                        result,
                        is_error,
                        async_pending,
                    } => {
                        // v1.0.384：run_single 路径现在同时发 ToolCallFinished，
                        // 失败原因统一由 Finished 分支打印一次，此处错误时不再重复输出。
                        //
                        // v1.0.447：异步工具的**占位**结果不能报成「执行完成」——
                        // 它只是「已派出后台任务」，真正的结果会在完成时再发一条。
                        if async_pending {
                            let first_line: String = result
                                .lines()
                                .next()
                                .unwrap_or("")
                                .trim_end()
                                .chars()
                                .take(200)
                                .collect();
                            println!(
                                "\n\x1b[2m[⏳ 已转入后台] {tool_name} 正在后台运行，完成后自动回填结果\x1b[0m"
                            );
                            if !first_line.is_empty() {
                                println!("\x1b[90m  │ {}\x1b[0m", first_line);
                            }
                        } else if !is_error {
                            let total_chars = result.chars().count();
                            // 仅展示结果"第一行 + 字符数统计"（首行截断到 200 字符，UTF-8 安全）
                            let first_line: String = result
                                .lines()
                                .next()
                                .unwrap_or("")
                                .trim_end()
                                .chars()
                                .take(200)
                                .collect();
                            println!("\n\x1b[2m[✅ 成功] {tool_name} 执行完成 (输出 {total_chars} 字符)\x1b[0m");
                            if !first_line.is_empty() {
                                println!("\x1b[90m  │ {}\x1b[0m", first_line);
                            }
                        }
                    }
                }

                // 检查是否需要在无输出时显示 spinner
                if spinner.is_none() && last_token_time.elapsed().as_millis() as u64 > SPINNER_IDLE_MS {
                    spinner = Some(spinner::Spinner::start("思考中", true));
                }
                    } // 结束 select 的 rx.recv() 分支
            } // 结束 tokio::select!
        } // 结束 content_loop
          // 确保 spinner 在退出时停止
        if let Some(s) = spinner.take() {
            s.stop();
        }
        // 刷新最后一段未换行的 markdown 缓冲（drain 之后兜底）
        let tail = md.flush();
        if !tail.is_empty() {
            use std::io::Write as _;
            print!("{}", tail);
            let _ = std::io::stdout().flush();
        }
        // 返回推理内容是否已通过事件流实时输出，供调用方决定是否兜底打印
        has_output_content
    }

    /// Agent 运行完成后排空残余事件。
    ///
    /// 由于 event_tx 在 ToolExecutor 中有 clone，channel 永远不会关闭，
    /// 排空模式用 2 秒超时兜底，消费掉 agent 完成前后尚在队列中的关键事件
    /// （Token / Error / Done），避免 stdout 遗漏最终输出。
    async fn drain_events(
        &self,
        rx: &mut tokio::sync::mpsc::Receiver<AgentStreamEvent>,
        spinner: &mut Option<spinner::Spinner>,
        has_output_content: &mut bool,
        md: &mut MarkdownFormatter,
    ) {
        use std::io::Write;
        if let Some(s) = spinner.take() {
            s.stop();
        }
        while let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await
        {
            match event {
                AgentStreamEvent::Token(text) => {
                    let rendered = md.feed(&text);
                    if !rendered.is_empty() {
                        print!("{}", rendered);
                        let _ = std::io::stdout().flush();
                    }
                    *has_output_content = true;
                }
                AgentStreamEvent::Error(msg) => {
                    println!("\n[AgentLoop] 错误: {}", msg);
                }
                AgentStreamEvent::Done { output } => {
                    if !*has_output_content {
                        match &output {
                            AgentOutput::Text(text) => {
                                if !text.is_empty() {
                                    let mut rendered = md.feed(text);
                                    rendered.push_str(&md.flush());
                                    print!("{}", rendered);
                                    let _ = std::io::stdout().flush();
                                }
                            }
                            AgentOutput::ToolCalls(calls) => {
                                if !calls.is_empty() {
                                    println!(
                                        "\n[AgentLoop] 任务完成，共调用 {} 个工具",
                                        calls.len()
                                    );
                                }
                            }
                            AgentOutput::ToolResult {
                                tool_name, result, ..
                            } => {
                                println!("\n[AgentLoop] 工具 {} 执行完成", tool_name);
                                if result.success {
                                    if let Some(ref content) = result.content {
                                        let preview: String = content.chars().take(200).collect();
                                        println!("  结果: {}", preview);
                                    }
                                } else if let Some(ref err) = result.error {
                                    println!("  错误: {}", err);
                                }
                            }
                            AgentOutput::Error(err) => {
                                println!("\n[AgentLoop] 错误: {}", err);
                            }
                        }
                    }
                    println!();
                }
                _ => {} // 其余残余事件无需在 CLI 输出
            }
        }
        // 刷新最后一段未换行的 markdown 缓冲
        let tail = md.flush();
        if !tail.is_empty() {
            use std::io::Write as _;
            print!("{}", tail);
            let _ = std::io::stdout().flush();
        }
    }

    /// 简化循环执行用户消息（降级方案）
    ///
    /// 当 AgentLoop 不可用时使用此方法，
    /// 流程：
    /// 1. 添加用户消息到对话历史
    /// 2. 使用路由器自动选择模型，调用 route_and_chat() 或 route_and_chat_stream()
    /// 3. 如果响应包含工具调用，执行工具，添加工具结果到对话历史，回到步骤 2
    /// 4. 如果响应是纯文本，打印并添加到对话历史
    async fn process_via_simple_loop(&mut self, user_message: &str) -> anyhow::Result<()> {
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
                println!(
                    "\n[警告] 达到最大工具调用迭代次数 ({})，停止循环",
                    self.max_tool_iterations
                );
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
            let max_tokens = self
                .router
                .get_provider(self.router.default_provider_name().unwrap_or(""))
                .map(|p| p.max_output_tokens())
                .unwrap_or(4096);
            request = request.with_max_tokens(max_tokens);

            // 如果启用了扩展思考且提供商支持，附加思考配置
            if self.extended_thinking.enabled {
                if let Some(provider) = self
                    .router
                    .get_provider(self.router.default_provider_name().unwrap_or(""))
                {
                    if provider.supports_extended_thinking() {
                        request = request.with_extended_thinking(self.extended_thinking.clone());
                    }
                }
            }

            // 尝试路由流式推理
            let (content, tool_calls) =
                match self.try_route_stream_inference(user_message, request).await {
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
                println!(
                    "\n[工具调用] {}({})",
                    tool_name,
                    truncate_str(&tc.function.arguments, 100)
                );

                // Plan Mode：不执行工具，记录为计划步骤
                if self.plan_mode {
                    // 获取工具的风险等级
                    let risk_level = self
                        .executor
                        .registry()
                        .get(tool_name)
                        .map(|t| format!("{:?}", t.risk_level))
                        .unwrap_or_else(|| "Unknown".to_string());

                    self.planned_steps.push(sinocode_core::agent::PlannedStep {
                        tool_name: tool_name.clone(),
                        args: tc.function.arguments.clone(),
                        risk_level,
                    });

                    // 添加模拟工具结果
                    let plan_feedback = format!(
                        "[Plan Mode] 工具调用 '{}' 已记录为计划步骤，等待审批后执行。",
                        tool_name
                    );
                    println!("[Plan Mode] {}", plan_feedback);
                    self.messages
                        .push(ChatMessage::tool_result(call_id, &plan_feedback));
                    continue;
                }

                // 解析工具参数
                let args: serde_json::Value =
                    serde_json::from_str(&tc.function.arguments).unwrap_or(serde_json::json!({}));

                // 执行工具
                let result = self.executor.execute(tool_name, &args).await;

                match result {
                    Ok(exec_result) => {
                        if exec_result.success {
                            println!(
                                "[工具结果] 成功 (耗时: {:.1}s)",
                                exec_result.duration_ms as f64 / 1000.0
                            );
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
                        self.messages
                            .push(ChatMessage::tool_result(call_id, &result_content));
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
        let stream = self
            .router
            .route_and_chat_stream(user_input, request)
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?;
        self.collect_stream(stream).await
    }

    /// 尝试路由非流式推理
    async fn try_route_non_stream_inference(
        &mut self,
        user_input: &str,
    ) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let model = self.current_model.clone();
        let mut request = ChatRequest::new(&model, self.messages.clone());

        if !self.tools.is_empty() {
            request = request.with_tools(self.tools.clone());
        }
        let max_tokens = self
            .router
            .get_provider(self.router.default_provider_name().unwrap_or(""))
            .map(|p| p.max_output_tokens())
            .unwrap_or(4096);
        request = request.with_max_tokens(max_tokens);

        let response = self
            .router
            .route_and_chat(user_input, request)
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

        let content = choice.message.content.as_text();
        let tool_calls = choice.message.tool_calls.unwrap_or_default();

        // 非流式模式：一次性打印完整内容（经 markdown 渲染）
        print!("{}", MarkdownFormatter::render_once(&content));

        Ok((content, tool_calls))
    }

    /// 从流式响应中收集完整内容和工具调用
    async fn collect_stream(
        &mut self,
        mut stream: Box<
            dyn futures::Stream<Item = sinocode_models::error::ModelResult<ChatStreamChunk>>
                + Unpin
                + Send,
        >,
    ) -> anyhow::Result<(String, Vec<ToolCall>)> {
        let mut content = String::new();
        let mut tool_calls_map: std::collections::HashMap<u32, ToolCall> =
            std::collections::HashMap::new();
        let mut in_thinking = false;
        let mut last_usage: Option<sinocode_models::types::Usage> = None;
        let mut md = MarkdownFormatter::new(); // 流式 markdown 渲染器（按行缓冲）

        while let Some(chunk_result) = stream.next().await {
            match chunk_result {
                Ok(chunk) => {
                    // 提取 usage（最后一个 chunk 可能包含）
                    if let Some(usage) = chunk.usage {
                        last_usage = Some(usage);
                    }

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

                        // 处理文本增量：流式打印（经 markdown 渲染）
                        if let Some(token) = choice.delta.content {
                            content.push_str(&token);
                            let rendered = md.feed(&token);
                            if !rendered.is_empty() {
                                print!("{}", rendered);
                                // 刷新标准输出，确保实时显示
                                use std::io::Write;
                                let _ = std::io::stdout().flush();
                            }
                        }

                        // 处理工具调用增量
                        if let Some(deltas) = choice.delta.tool_calls {
                            for delta in deltas {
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
                    // 流式块错误，继续处理后续块
                    tracing::warn!("流式响应块错误: {}", e);
                }
            }
        }

        // 刷新最后一段未换行的 markdown 缓冲
        let tail = md.flush();
        if !tail.is_empty() {
            print!("{}", tail);
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }

        // 将工具调用按索引排序（按流式解析时的 index 键，而非 id 字符串）
        let mut tool_calls: Vec<(u32, ToolCall)> = tool_calls_map.into_iter().collect();
        tool_calls.sort_by_key(|(idx, _)| *idx);
        let tool_calls: Vec<ToolCall> = tool_calls.into_iter().map(|(_, tc)| tc).collect();

        // 更新 Token 统计（流式响应）
        if let Some(usage) = last_usage {
            self.total_prompt_tokens += usage.prompt_tokens as u64;
            self.total_completion_tokens += usage.completion_tokens as u64;
        }

        Ok((content, tool_calls))
    }

    /// 切换模型
    ///
    /// 支持切换到路由器中注册的任何模型。
    /// 切换模型后，AgentLoop 将被重建以使用新的提供商。
    fn switch_model(&mut self, raw_model: &str) -> anyhow::Result<()> {
        // 容错：自动去除用户误加的前导短横与空白（如 `--minimax-m2.5` → `minimax-m2.5`）
        let trimmed = raw_model.trim();
        let stripped = trimmed.trim_start_matches('-').trim();
        let corrected = stripped.len() != trimmed.len();
        let model_name = stripped;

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

        if corrected {
            println!("已移除模型名前的多余符号 \"-\"，实际切换为: {}", model_name);
        }

        if found {
            self.current_model = model_name.to_string();
            // 同时设置路由器的用户覆盖，确保路由到该模型
            self.router.set_user_override(Some(model_name.to_string()));
            println!("已切换模型到: {}", model_name);
        } else {
            // 即使不在列表中也允许切换（可能是自定义模型），但给出更明确的引导
            self.current_model = model_name.to_string();
            self.router.set_user_override(Some(model_name.to_string()));
            println!(
                "已切换模型到: {} ⚠️（该模型名不在任何提供商的可用列表中，若调用失败请用 /models 确认正确名称）",
                model_name
            );
        }

        // 尝试重建 AgentLoop 以使用新的模型提供商
        self.rebuild_agent_loop();

        Ok(())
    }

    /// 重建 AgentLoop
    ///
    /// 在模型切换或配置变更后调用，尝试用当前路由器状态重建 AgentLoop。
    /// 重建成功后，将现有对话历史同步到新的 AgentLoop。
    /// 如果重建失败，AgentLoop 将被设为 None，降级为简化循环。
    fn rebuild_agent_loop(&mut self) {
        match Self::try_create_agent_loop_with_reason(
            &self.router,
            &self.executor,
            &self.agent_cfg,
            self.plan_mode,
            self.max_tool_iterations,
            self.context_window,
        ) {
            Ok(mut new_agent_loop) => {
                // v1.0.405：重建后重新注入子代理管理器（注册表层共享无需重注册）
                if let Some(ref mgr) = self.subagent_manager {
                    new_agent_loop.set_subagent_manager(mgr.clone());
                }
                // R-FIX-2026-10-12（CLI 补齐）：重建后回灌对话历史——
                // run_single 只接收本轮 prompt，循环内历史存于 AgentLoop 内部状态；
                // 此前仅 --resume 路径调用 set_messages，/model /style 切换重建后
                // 模型丢失全部上文（GUI 切模型是保留历史的，行为不一致）
                new_agent_loop.set_messages(self.messages.clone());
                self.approval_tx = new_agent_loop.approval_sender();
                self.agent_loop = Some(new_agent_loop);
                println!("[AgentLoop] 核心引擎已重建");
            }
            Err(reason) => {
                self.agent_loop = None;
                self.approval_tx = None;
                println!("[AgentLoop] 核心引擎重建失败，将使用简化循环");
                println!("[AgentLoop] 原因: {}", reason);
            }
        }
    }

    /// 列出所有可用模型
    fn list_available_models(&self) {
        println!("可用模型:");
        for provider_name in self.router.list_providers() {
            println!("  [{}]", provider_name);
            if let Some(models) = self.router.list_models(provider_name) {
                for model in models {
                    let marker = if *model == self.current_model {
                        " ← 当前"
                    } else {
                        ""
                    };
                    println!("    - {}{}", model, marker);
                }
            }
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
        // 重建 AgentLoop 以同步 Plan Mode 配置
        // （AgentLoop 没有 set_plan_mode 方法，需要重建）
        self.rebuild_agent_loop();
        if self.plan_mode {
            println!("Plan 模式: 已启用（只读模式，不允许修改文件）");
        } else {
            println!("Plan 模式: 已关闭");
        }
    }

    /// 批准当前计划，逐步执行计划步骤
    async fn approve_plan(&mut self) -> anyhow::Result<()> {
        if self.planned_steps.is_empty() {
            println!("当前没有待审批的计划");
            return Ok(());
        }

        let steps_count = self.planned_steps.len();
        println!("✅ 批准计划，共 {} 个步骤", steps_count);

        // 临时退出 plan mode 执行计划
        self.plan_mode = false;
        *self
            .executor
            .context()
            .plan_mode
            .write()
            .unwrap_or_else(|e| e.into_inner()) = false;

        for (i, step) in self.planned_steps.drain(..).enumerate() {
            println!(
                "\n[{}/{}] 执行: {} (风险: {})",
                i + 1,
                steps_count,
                step.tool_name,
                step.risk_level
            );

            let args: serde_json::Value =
                serde_json::from_str(&step.args).unwrap_or(serde_json::json!({}));

            let result = self.executor.execute(&step.tool_name, &args).await;

            match result {
                Ok(exec_result) => {
                    if exec_result.success {
                        println!(
                            "  ✅ 成功 (耗时: {:.1}s)",
                            exec_result.duration_ms as f64 / 1000.0
                        );
                    } else {
                        println!(
                            "  ❌ 失败: {}",
                            exec_result.error.as_deref().unwrap_or("未知错误")
                        );
                    }
                }
                Err(e) => {
                    println!("  ❌ 执行错误: {}", e);
                }
            }
        }

        // 恢复 plan mode
        self.plan_mode = true;
        *self
            .executor
            .context()
            .plan_mode
            .write()
            .unwrap_or_else(|e| e.into_inner()) = true;

        println!("\n计划执行完毕");
        Ok(())
    }

    /// 拒绝当前计划，清空计划步骤
    fn reject_plan(&mut self) {
        if self.planned_steps.is_empty() {
            println!("当前没有待审批的计划");
            return;
        }

        let count = self.planned_steps.len();
        self.planned_steps.clear();
        println!("❌ 已拒绝计划，清空 {} 个步骤", count);
    }

    /// 显示当前计划
    fn show_plan(&self) {
        if self.planned_steps.is_empty() {
            println!("当前没有待审批的计划");
            return;
        }

        println!("📋 当前计划 (共 {} 个步骤):", self.planned_steps.len());
        println!("{}", "─".repeat(60));
        for (i, step) in self.planned_steps.iter().enumerate() {
            println!(
                "  {}. {} (风险: {})",
                i + 1,
                step.tool_name,
                step.risk_level
            );
            println!("     参数: {}", truncate_str(&step.args, 100));
        }
        println!("{}", "─".repeat(60));
        println!("使用 /approve 批准执行，/reject 拒绝计划");
    }

    /// 切换扩展思考模式
    fn toggle_thinking(&mut self) {
        self.extended_thinking.enabled = !self.extended_thinking.enabled;
        if self.extended_thinking.enabled && self.extended_thinking.budget_tokens.is_none() {
            self.extended_thinking.budget_tokens =
                Some(ExtendedThinkingConfig::default_budget_for_level(
                    &self.extended_thinking.effort_level,
                ));
        }
        // 同步到 AgentLoop
        if let Some(ref mut al) = self.agent_loop {
            al.toggle_thinking();
        }
        if self.extended_thinking.enabled {
            println!(
                "扩展思考: 已启用 (级别: {:?}, 预算: {:?} tokens)",
                self.extended_thinking.effort_level, self.extended_thinking.budget_tokens
            );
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
            self.extended_thinking.budget_tokens =
                Some(ExtendedThinkingConfig::default_budget_for_level(
                    &self.extended_thinking.effort_level,
                ));
        }
        // 同步到 AgentLoop
        if let Some(ref mut al) = self.agent_loop {
            al.set_effort_level(effort);
        }
        println!(
            "思考级别已设置为: {:?}",
            self.extended_thinking.effort_level
        );
    }

    /// 设置 Agent 努力级别（Velocity 模式）
    ///
    /// 对标 Claude Code 的 /fast、normal、/xhigh 和 Ultra Code。
    fn set_agent_effort_level(&mut self, level: &str) {
        let effort = match level.to_lowercase().as_str() {
            "fast" => AgentEffortLevel::Fast,
            "normal" | "default" => AgentEffortLevel::Normal,
            "high" | "xhigh" | "x-high" => AgentEffortLevel::High,
            "ultra" => AgentEffortLevel::Ultra,
            _ => {
                println!("未知努力级别: {}。可选: fast, normal, high, ultra", level);
                return;
            }
        };
        self.agent_effort_level = effort.clone();
        // 同步到 AgentLoop
        if let Some(ref mut al) = self.agent_loop {
            al.set_agent_effort_level(effort);
        }
        println!(
            "努力级别已设置为: {} ({})",
            self.agent_effort_level,
            self.agent_effort_level.model_suffix()
        );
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
        self.messages.push(ChatMessage::system(format!(
            "[上下文摘要] 已压缩 {} 条早期消息",
            compacted_count
        )));
        self.messages.extend(recent_msgs);

        println!(
            "上下文已压缩: {} → {} 条消息",
            msg_count,
            self.messages.len()
        );
    }

    /// 执行代码审查
    ///
    /// 通过路由器调用模型，对指定文件或项目进行多维度审查。
    async fn execute_review(&mut self, file_args: &str) -> anyhow::Result<()> {
        let file_paths: Vec<String> = if file_args.is_empty() {
            Vec::new()
        } else {
            file_args.split_whitespace().map(String::from).collect()
        };

        let dimensions = vec![
            ReviewDimension::Security,
            ReviewDimension::Performance,
            ReviewDimension::Maintainability,
            ReviewDimension::Style,
        ];

        println!("\n🔍 开始代码审查...");
        if file_paths.is_empty() {
            println!("   范围: 整个项目");
        } else {
            println!("   范围: {}", file_paths.join(", "));
        }
        println!(
            "   维度: {}\n",
            dimensions
                .iter()
                .map(|d| d.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );

        let file_paths_opt = if file_paths.is_empty() {
            None
        } else {
            Some(file_paths)
        };

        // 为每个维度调用模型进行审查
        let mut results: Vec<ReviewResult> = Vec::new();
        for dimension in &dimensions {
            println!("📋 审查维度: {} ...", dimension);

            let prompt = self.build_review_prompt(dimension, &file_paths_opt);
            self.messages.push(ChatMessage::user(&prompt));

            // 调用模型
            let model = self.current_model.clone();
            let mut request = ChatRequest::new(&model, self.messages.clone());
            if !self.tools.is_empty() {
                request = request.with_tools(self.tools.clone());
            }
            let max_tokens = self
                .router
                .get_provider(self.router.default_provider_name().unwrap_or(""))
                .map(|p| p.max_output_tokens())
                .unwrap_or(4096);
            request = request.with_max_tokens(max_tokens);

            let (content, tool_calls) =
                match self.try_route_stream_inference(&prompt, request).await {
                    Ok(result) => result,
                    Err(_) => {
                        match self.try_route_non_stream_inference(&prompt).await {
                            Ok(result) => result,
                            Err(e) => {
                                println!("   ❌ 审查失败: {}", e);
                                self.messages.pop(); // 移除用户消息
                                continue;
                            }
                        }
                    }
                };

            // 将助手响应添加到对话历史
            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&content)
            } else {
                ChatMessage::assistant_with_tools(&content, tool_calls)
            };
            self.messages.push(assistant_msg);

            // 解析审查结果
            let result = self.parse_review_output_from_text(dimension, &content);
            results.push(result);
            println!();
        }

        // 输出审查报告
        self.print_review_report(&results);

        Ok(())
    }

    /// D4: 测试驱动修复循环
    ///
    /// 对标 Claude Code 的 /test 命令。运行项目测试，若失败则将失败信息
    /// 注入 agent 上下文触发自动修复，循环直到测试通过或达到最大迭代次数。
    ///
    /// # 参数
    /// - `args`: 最大迭代次数（默认 3，范围 1-10）
    async fn execute_test_fix(&mut self, args: &str) -> anyhow::Result<()> {
        let max_iterations = if args.trim().is_empty() {
            3
        } else {
            args.trim().parse::<usize>().unwrap_or(3).clamp(1, 10)
        };

        println!("\n🧪 开始测试驱动修复循环（最多 {} 轮）", max_iterations);
        println!("   项目目录: {}", self.project_dir.display());

        // 首次运行测试
        let mut result = sinocode_core::post_edit::run_tests(&self.project_dir).await;

        if result.passed {
            println!("✓ 所有测试通过，无需修复");
            return Ok(());
        }

        // Bug C2 修复：测试被跳过（命令缺失/未知项目类型）时直接退出，
        // 避免进入无意义的"修复→仍然跳过"循环
        if result.skipped {
            println!("⚠️ 测试被跳过，无法执行测试驱动修复：");
            println!("   {}", result.output);
            println!("   提示：请安装对应测试工具或确认项目类型后重试");
            return Ok(());
        }

        // Bug M1 修复：测试首次失败时，先尝试 2 次纯测试执行重试，
        // 过滤瞬时失败（flaky test、文件锁、缓存陈旧），避免无谓消耗 LLM 调用。
        const MAX_TEST_RETRIES: u32 = 2;
        let mut test_retry = 0u32;
        while !result.passed && !result.skipped && test_retry < MAX_TEST_RETRIES {
            test_retry += 1;
            let backoff = std::time::Duration::from_millis(500u64 * (1u64 << (test_retry - 1)));
            println!(
                "   ⟳ 测试可能瞬时失败，{}ms 后重试 ({}/{})",
                backoff.as_millis(),
                test_retry,
                MAX_TEST_RETRIES
            );
            tokio::time::sleep(backoff).await;
            result = sinocode_core::post_edit::run_tests(&self.project_dir).await;
        }
        // 重试后再次检查
        if result.passed {
            println!("✓ 测试在重试后通过（瞬时失败已过滤）");
            return Ok(());
        }
        if result.skipped {
            println!("⚠️ 重试后测试仍被跳过：{}", result.output);
            return Ok(());
        }

        println!("❌ 测试失败，开始修复循环...");

        for iteration in 1..=max_iterations {
            println!("\n─── 第 {}/{} 轮修复 ───", iteration, max_iterations);

            // 构造修复 prompt：包含测试失败信息
            let feedback = sinocode_core::post_edit::format_feedback(&[result.clone()])
                .unwrap_or_else(|| "测试失败，但无法获取详细失败信息".to_string());
            let prompt = format!(
                "测试驱动修复循环（第 {}/{} 轮）\n\n\
                以下是测试失败信息，请分析失败原因并修复代码：\n\n{}\n\n\
                要求：\n\
                1. 定位失败的测试和对应的源代码\n\
                2. 分析失败根因（不要只修复症状）\n\
                3. 使用 edit_file 等工具修复\n\
                4. 修复后不要重新运行测试（外部循环会自动运行）",
                iteration, max_iterations, feedback
            );

            // 调用 agent 修复（经 AgentLoop 完整工具调用循环）
            println!("🤖 调用 Agent 修复...");
            if let Err(e) = self.process_user_message(&prompt).await {
                println!("[错误] Agent 修复失败: {}", e);
                return Err(e);
            }

            // 重新运行测试
            println!("🧪 重新运行测试...");
            result = sinocode_core::post_edit::run_tests(&self.project_dir).await;

            if result.passed {
                println!("\n✓ 所有测试通过！修复成功（第 {} 轮）", iteration);
                return Ok(());
            }

            // Bug C2 修复：重试后变成 skipped（如测试工具被误删）也直接退出
            if result.skipped {
                println!("\n⚠️ 第 {} 轮后测试被跳过：{}", iteration, result.output);
                return Ok(());
            }

            println!("❌ 第 {} 轮修复后测试仍未通过", iteration);
        }

        println!("\n⚠️ 达到最大迭代次数 {}，测试仍未通过", max_iterations);
        let remaining = sinocode_core::post_edit::format_feedback(&[result])
            .unwrap_or_else(|| "（无法获取详细失败信息）".to_string());
        println!("   剩余失败信息：\n{}", remaining);

        Ok(())
    }

    /// 构建审查提示词
    fn build_review_prompt(
        &self,
        dimension: &ReviewDimension,
        file_paths: &Option<Vec<String>>,
    ) -> String {
        let files_desc = match file_paths {
            Some(paths) => paths.join(", "),
            None => "整个项目".to_string(),
        };

        match dimension {
            ReviewDimension::Security => format!(
                "请对以下文件进行安全性审查: {}\n\n\
                 关注以下方面:\n\
                 1. SQL 注入、XSS、CSRF 等常见漏洞\n\
                 2. 敏感信息泄露（硬编码密钥、日志中的敏感数据）\n\
                 3. 不安全的加密算法或随机数生成器\n\
                 4. 路径遍历、命令注入等攻击向量\n\
                 5. 权限和认证问题\n\n\
                 请以结构化格式输出:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Performance => format!(
                "请对以下文件进行性能审查: {}\n\n\
                 关注以下方面:\n\
                 1. 不必要的内存分配和拷贝\n\
                 2. O(n²) 或更高复杂度的算法\n\
                 3. 阻塞 I/O 操作\n\
                 4. 缺少缓存或重复计算\n\
                 5. 资源泄露（未关闭的连接、文件句柄）\n\n\
                 请以结构化格式输出:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Maintainability => format!(
                "请对以下文件进行可维护性审查: {}\n\n\
                 关注以下方面:\n\
                 1. 过长的函数或方法（>50行）\n\
                 2. 过深的嵌套（>3层）\n\
                 3. 重复代码\n\
                 4. 缺少错误处理\n\
                 5. 不清晰的命名和注释\n\n\
                 请以结构化格式输出:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
            ReviewDimension::Style => format!(
                "请对以下文件进行代码风格审查: {}\n\n\
                 关注以下方面:\n\
                 1. 命名规范一致性\n\
                 2. 代码格式化问题\n\
                 3. 注释质量\n\
                 4. 模块组织\n\
                 5. API 设计一致性\n\n\
                 请以结构化格式输出:\n\
                 ## 评分: X/10\n\
                 ## 问题:\n\
                 - [严重程度] 文件:行号 - 描述 (修复建议)\n\
                 ## 建议:\n\
                 - 建议内容",
                files_desc
            ),
        }
    }

    /// 从模型输出文本中解析审查结果
    fn parse_review_output_from_text(
        &self,
        dimension: &ReviewDimension,
        output: &str,
    ) -> ReviewResult {
        let mut score: u8 = 8;
        let mut issues = Vec::new();
        let mut suggestions = Vec::new();

        // 提取评分
        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("## 评分") || trimmed.starts_with("# 评分") {
                if let Some(num_part) = trimmed.split(':').nth(1) {
                    let num_str: String = num_part
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(s) = num_str.parse::<u8>() {
                        if (1..=10).contains(&s) {
                            score = s;
                        }
                    }
                }
            }
        }

        // 解析问题行
        for line in output.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("- [") {
                if let Some(end_bracket) = trimmed.find(']') {
                    let severity = trimmed[3..end_bracket].trim().to_string();
                    let rest = trimmed[end_bracket + 1..]
                        .trim_start_matches('-')
                        .trim()
                        .to_string();

                    // 尝试提取修复建议
                    let (main_part, fix_suggestion) = if let Some(start) = rest.rfind('(') {
                        if let Some(end) = rest.rfind(')') {
                            if start < end {
                                (
                                    rest[..start].trim().to_string(),
                                    Some(rest[start + 1..end].trim().to_string()),
                                )
                            } else {
                                (rest.clone(), None)
                            }
                        } else {
                            (rest.clone(), None)
                        }
                    } else {
                        (rest.clone(), None)
                    };

                    // 尝试提取文件路径和行号
                    let (file_path, line_number, description) =
                        if let Some(pos) = main_part.find(" - ") {
                            let loc = main_part[..pos].trim().to_string();
                            let desc = main_part[pos + 3..].trim().to_string();
                            if let Some(colon_pos) = loc.rfind(':') {
                                let line_num = loc[colon_pos + 1..].trim().parse::<u32>().ok();
                                (Some(loc[..colon_pos].trim().to_string()), line_num, desc)
                            } else {
                                (Some(loc), None, desc)
                            }
                        } else {
                            (None, None, main_part)
                        };

                    issues.push(sinocode_core::agent::ReviewIssue {
                        severity,
                        file_path,
                        line_number,
                        description,
                        fix_suggestion,
                    });
                }
            } else if trimmed.starts_with("- ") && !trimmed.starts_with("- [") {
                suggestions.push(trimmed[2..].trim().to_string());
            }
        }

        ReviewResult {
            dimension: dimension.to_string(),
            issues,
            score,
            suggestions,
        }
    }

    /// 打印审查报告
    fn print_review_report(&self, results: &[ReviewResult]) {
        println!("\n{}", "═".repeat(60));
        println!("📋 代码审查报告");
        println!("{}", "═".repeat(60));

        let mut total_score: u32 = 0;
        let mut total_issues: usize = 0;

        for result in results {
            total_score += result.score as u32;
            total_issues += result.issues.len();

            println!(
                "\n┌─ {} 审查 (评分: {}/10) ─┐",
                result.dimension, result.score
            );

            if result.issues.is_empty() {
                println!("│ ✅ 未发现问题");
            } else {
                for issue in &result.issues {
                    let severity_icon = match issue.severity.as_str() {
                        "critical" => "🔴",
                        "high" => "🟠",
                        "medium" => "🟡",
                        "low" => "🟢",
                        _ => "ℹ️",
                    };
                    let location = match (&issue.file_path, &issue.line_number) {
                        (Some(f), Some(l)) => format!("{}:{}", f, l),
                        (Some(f), None) => f.clone(),
                        _ => "N/A".to_string(),
                    };
                    println!(
                        "│ {} [{}] {} - {}",
                        severity_icon, issue.severity, location, issue.description
                    );
                    if let Some(fix) = &issue.fix_suggestion {
                        println!("│    💡 修复: {}", fix);
                    }
                }
            }

            if !result.suggestions.is_empty() {
                println!("│");
                for suggestion in &result.suggestions {
                    println!("│ 💡 {}", suggestion);
                }
            }

            println!("└{}┘", "─".repeat(40));
        }

        let avg_score = if !results.is_empty() {
            total_score / results.len() as u32
        } else {
            0
        };
        println!(
            "\n📊 总体评分: {}/10 | 发现问题: {} 个",
            avg_score, total_issues
        );
        println!("{}", "═".repeat(60));
    }

    /// 执行代码简化分析
    ///
    /// 通过路由器调用模型，对指定文件进行简化分析。
    async fn execute_simplify(&mut self, file_args: &str) -> anyhow::Result<()> {
        let file_paths: Vec<String> = if file_args.is_empty() {
            println!("❌ 请指定要简化分析的文件路径: /simplify <文件路径>");
            return Ok(());
        } else {
            file_args.split_whitespace().map(String::from).collect()
        };

        println!("\n🔧 开始代码简化分析...");
        println!("   文件: {}\n", file_paths.join(", "));

        let mut results: Vec<SimplifyResult> = Vec::new();

        for file_path in &file_paths {
            println!("📄 分析: {} ...", file_path);

            let prompt = format!(
                "请分析以下文件的代码复杂性，并提出简化建议: {}\n\n\
                 关注以下方面:\n\
                 1. 过度抽象（不必要的 trait、泛型、设计模式）\n\
                 2. 冗余代码（重复逻辑、无用变量）\n\
                 3. 不必要的复杂性（过度嵌套、复杂条件）\n\
                 4. 可合并的函数或模块\n\
                 5. 可用标准库替代的自定义实现\n\n\
                 对每个简化建议，提供原始代码和简化后的代码。\n\
                 输出格式:\n\
                 ## 复杂性问题:\n\
                 - [类型] 位置 - 描述\n\
                 ## 简化建议:\n\
                 - [类型] 描述\n\
                   原始: `代码`\n\
                   简化: `代码`\n\
                 ## 可节省行数: X",
                file_path
            );

            self.messages.push(ChatMessage::user(&prompt));

            // 调用模型
            let model = self.current_model.clone();
            let mut request = ChatRequest::new(&model, self.messages.clone());
            if !self.tools.is_empty() {
                request = request.with_tools(self.tools.clone());
            }
            let max_tokens = self
                .router
                .get_provider(self.router.default_provider_name().unwrap_or(""))
                .map(|p| p.max_output_tokens())
                .unwrap_or(4096);
            request = request.with_max_tokens(max_tokens);

            let (content, tool_calls) =
                match self.try_route_stream_inference(&prompt, request).await {
                    Ok(result) => result,
                    Err(_) => match self.try_route_non_stream_inference(&prompt).await {
                        Ok(result) => result,
                        Err(e) => {
                            println!("   ❌ 简化分析失败: {}", e);
                            self.messages.pop();
                            continue;
                        }
                    },
                };

            let assistant_msg = if tool_calls.is_empty() {
                ChatMessage::assistant(&content)
            } else {
                ChatMessage::assistant_with_tools(&content, tool_calls)
            };
            self.messages.push(assistant_msg);

            // 解析简化结果
            let result = self.parse_simplify_output_from_text(file_path, &content);
            results.push(result);
            println!();
        }

        // 输出简化报告
        self.print_simplify_report(&results);

        Ok(())
    }

    /// 从模型输出文本中解析简化结果
    fn parse_simplify_output_from_text(&self, file_path: &str, output: &str) -> SimplifyResult {
        let mut complexities = Vec::new();
        let mut suggestions = Vec::new();
        let mut lines_savable: u32 = 0;

        for line in output.lines() {
            let trimmed = line.trim();

            // 解析复杂性问题
            if trimmed.starts_with("- [") && !trimmed.contains("简化建议") {
                if let Some(end_bracket) = trimmed.find(']') {
                    let issue_type = trimmed[3..end_bracket].trim().to_string();
                    let rest = trimmed[end_bracket + 1..]
                        .trim_start_matches('-')
                        .trim()
                        .to_string();

                    let (location, description) = if let Some(pos) = rest.find(" - ") {
                        (
                            rest[..pos].trim().to_string(),
                            rest[pos + 3..].trim().to_string(),
                        )
                    } else {
                        (String::new(), rest)
                    };

                    complexities.push(sinocode_core::agent::ComplexityIssue {
                        issue_type,
                        location,
                        description,
                    });
                }
            }

            // 解析可节省行数
            if trimmed.contains("可节省行数") {
                if let Some(num_str) = trimmed.split(':').nth(1) {
                    let num: String = num_str.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(n) = num.parse::<u32>() {
                        lines_savable = n;
                    }
                }
            }
        }

        // 解析简化建议
        let mut in_suggestions = false;
        let mut current: Option<sinocode_core::agent::SimplifySuggestion> = None;

        for line in output.lines() {
            let trimmed = line.trim();

            if trimmed.starts_with("## 简化建议") {
                in_suggestions = true;
                continue;
            }
            if trimmed.starts_with("## ") && in_suggestions {
                in_suggestions = false;
                if let Some(s) = current.take() {
                    suggestions.push(s);
                }
                continue;
            }

            if in_suggestions && trimmed.starts_with("- [") {
                if let Some(s) = current.take() {
                    suggestions.push(s);
                }
                if let Some(end_bracket) = trimmed.find(']') {
                    let suggestion_type = trimmed[3..end_bracket].trim().to_string();
                    let description = trimmed[end_bracket + 1..]
                        .trim_start_matches('-')
                        .trim()
                        .to_string();
                    current = Some(sinocode_core::agent::SimplifySuggestion {
                        suggestion_type,
                        description,
                        original: None,
                        simplified: None,
                    });
                }
            } else if in_suggestions {
                if let Some(ref mut s) = current {
                    if trimmed.starts_with("原始:") || trimmed.starts_with("原始：") {
                        let code = trimmed
                            .trim_start_matches("原始:")
                            .trim_start_matches("原始：")
                            .trim();
                        s.original = Some(
                            code.trim_start_matches('`')
                                .trim_end_matches('`')
                                .to_string(),
                        );
                    } else if trimmed.starts_with("简化:") || trimmed.starts_with("简化：") {
                        let code = trimmed
                            .trim_start_matches("简化:")
                            .trim_start_matches("简化：")
                            .trim();
                        s.simplified = Some(
                            code.trim_start_matches('`')
                                .trim_end_matches('`')
                                .to_string(),
                        );
                    }
                }
            }
        }

        if let Some(s) = current.take() {
            suggestions.push(s);
        }

        SimplifyResult {
            file_path: file_path.to_string(),
            complexities,
            suggestions,
            lines_savable,
        }
    }

    /// 打印简化报告
    fn print_simplify_report(&self, results: &[SimplifyResult]) {
        println!("\n{}", "═".repeat(60));
        println!("🔧 代码简化分析报告");
        println!("{}", "═".repeat(60));

        let mut total_savable: u32 = 0;
        let mut total_suggestions: usize = 0;

        for result in results {
            total_savable += result.lines_savable;
            total_suggestions += result.suggestions.len();

            println!("\n┌─ {} ─┐", result.file_path);

            if result.complexities.is_empty() {
                println!("│ ✅ 未发现复杂性问题");
            } else {
                println!("│ 复杂性问题:");
                for issue in &result.complexities {
                    println!(
                        "│   ⚠️ [{}] {} - {}",
                        issue.issue_type, issue.location, issue.description
                    );
                }
            }

            if !result.suggestions.is_empty() {
                println!("│");
                println!("│ 简化建议:");
                for suggestion in &result.suggestions {
                    println!(
                        "│   💡 [{}] {}",
                        suggestion.suggestion_type, suggestion.description
                    );
                    if let Some(ref original) = suggestion.original {
                        println!("│      原始: {}", truncate_str(original, 80));
                    }
                    if let Some(ref simplified) = suggestion.simplified {
                        println!("│      简化: {}", truncate_str(simplified, 80));
                    }
                }
            }

            if result.lines_savable > 0 {
                println!("│");
                println!("│ 📊 可节省行数: {}", result.lines_savable);
            }

            println!("└{}┘", "─".repeat(40));
        }

        println!(
            "\n📊 总计: {} 个简化建议, 可节省 {} 行代码",
            total_suggestions, total_savable
        );
        println!("{}", "═".repeat(60));
    }

    /// 显示当前状态
    fn show_status(&self) {
        let provider_count = self.router.provider_count();
        let checkpoint_count = self
            .agent_loop
            .as_ref()
            .map(|al| al.checkpoint_count())
            .unwrap_or(0);
        let task_count = self.scheduler.list_tasks().len();
        let agent_loop_status = if self.agent_loop.is_some() {
            "已激活"
        } else {
            "未激活"
        };
        let agent_loop_state = self
            .agent_loop
            .as_ref()
            .map(|al| format!("{}", al.state()))
            .unwrap_or_else(|| "N/A".to_string());
        // CLAUDE_CODE_HIDE_ACCOUNT_INFO 兼容：隐藏账户/模型/提供商信息
        let hide_account = std::env::var("CLAUDE_CODE_HIDE_ACCOUNT_INFO").is_ok();
        println!("╔════════════════════════════════════════╗");
        println!("║          SinoCode 当前状态               ║");
        println!("╠════════════════════════════════════════╣");
        if hide_account {
            println!("║ 模型: {:<32} ║", "（已隐藏）");
            println!("║ 已注册提供商: {:<25} ║", "（已隐藏）");
        } else {
            println!("║ 模型: {:<32} ║", self.current_model);
            println!("║ 已注册提供商: {:<25} ║", provider_count);
        }
        println!("║ AgentLoop: {:<28} ║", agent_loop_status);
        println!("║ AgentLoop 状态: {:<23} ║", agent_loop_state);
        println!(
            "║ Plan 模式: {:<28} ║",
            if self.plan_mode { "启用" } else { "关闭" }
        );
        println!("║ 待审批计划步骤: {:<22} ║", self.planned_steps.len());
        println!(
            "║ 扩展思考: {:<28} ║",
            if self.extended_thinking.enabled {
                "启用"
            } else {
                "关闭"
            }
        );
        println!(
            "║ 思考级别: {:<28} ║",
            format!("{:?}", self.extended_thinking.effort_level)
        );
        println!(
            "║ 努力级别: {:<28} ║",
            format!("{}", self.agent_effort_level)
        );
        println!("║ 输出风格: {:<28} ║", format!("{}", self.output_style));
        println!("║ 对话消息数: {:<25} ║", self.messages.len());
        println!("║ 累计输入 Token: {:<22} ║", self.total_prompt_tokens);
        println!("║ 累计输出 Token: {:<22} ║", self.total_completion_tokens);
        println!("║ 工具数量: {:<29} ║", self.tools.len());
        println!("║ 检查点数量: {:<26} ║", checkpoint_count);
        println!("║ 定时任务数: {:<26} ║", task_count);
        println!("╚════════════════════════════════════════╝");
    }

    /// 生成会话回顾摘要
    ///
    /// 参考 Claude Code 的 /recap 功能：返回会话时自动总结之前的内容。
    /// 使用模型生成摘要，如果模型不可用则降级为简单统计。
    async fn execute_recap(&mut self) -> anyhow::Result<()> {
        if self.messages.is_empty() {
            println!("这是一个新会话，没有历史消息。");
            return Ok(());
        }

        // 构建回顾提示词
        let conversation = self
            .messages
            .iter()
            .filter(|m| matches!(m.role.as_str(), "user" | "assistant"))
            .map(|m| {
                format!(
                    "{:?}: {}",
                    m.role,
                    m.content.chars().take(500).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");

        let recap_prompt = format!(
            "请为以下对话生成一个简洁的回顾摘要，包括：\n\
             1. 讨论的主要话题\n\
             2. 已完成的工作\n\
             3. 未完成的任务\n\
             4. 重要的决策和结论\n\n\
             对话内容:\n{}",
            conversation
        );

        println!("📋 正在生成会话回顾...");

        // 使用路由器调用模型生成摘要
        let model = self.current_model.clone();
        let request = ChatRequest::new(&model, vec![ChatMessage::user(&recap_prompt)]);

        match self.router.route_and_chat(&recap_prompt, request).await {
            Ok(response) => {
                self.total_prompt_tokens += response.usage.prompt_tokens as u64;
                self.total_completion_tokens += response.usage.completion_tokens as u64;

                if let Some(choice) = response.choices.into_iter().next() {
                    println!("\n📋 会话回顾:");
                    println!("{}", "─".repeat(60));
                    println!("{}", choice.message.content.as_text());
                    println!("{}", "─".repeat(60));
                } else {
                    println!("模型返回空响应。");
                }
            }
            Err(_) => {
                // 降级：使用简单统计摘要
                let user_count = self.messages.iter().filter(|m| m.role == "user").count();
                let assistant_count = self
                    .messages
                    .iter()
                    .filter(|m| m.role == "assistant")
                    .count();
                let tool_count = self.messages.iter().filter(|m| m.role == "tool").count();

                println!("\n📋 会话回顾 (简单统计):");
                println!("{}", "─".repeat(60));
                println!("  用户消息: {} 条", user_count);
                println!("  助手回复: {} 条", assistant_count);
                println!("  工具调用: {} 次", tool_count);
                println!("  总消息数: {} 条", self.messages.len());

                // 提取用户消息的前几条作为话题摘要
                let topics: Vec<String> = self
                    .messages
                    .iter()
                    .filter(|m| m.role == "user")
                    .take(3)
                    .map(|m| m.content.as_text().chars().take(80).collect::<String>())
                    .collect();
                if !topics.is_empty() {
                    println!("\n  早期话题:");
                    for (i, topic) in topics.iter().enumerate() {
                        println!("    {}. {}...", i + 1, topic);
                    }
                }
                println!("{}", "─".repeat(60));
            }
        }

        Ok(())
    }

    /// 列出检查点
    fn list_checkpoints(&self) {
        if let Some(ref al) = self.agent_loop {
            let checkpoints = al.list_checkpoints_snapshot();
            if al.checkpoint_callback().is_none() {
                println!("检查点功能未启用（AgentLoop 未初始化检查点管理器）");
                return;
            }
            if checkpoints.is_empty() {
                println!("暂无检查点");
                return;
            }
            println!("检查点列表 (共 {} 个):", checkpoints.len());
            println!(
                "{:<4} {:<36} {:<20} {:<15} 描述",
                "#", "ID", "时间", "触发原因"
            );
            println!("{}", "─".repeat(100));
            for (i, cp) in checkpoints.iter().enumerate() {
                let trigger_str = match &cp.trigger {
                    sinocode_core::checkpoint::CheckpointTrigger::FileCreated => "文件创建",
                    sinocode_core::checkpoint::CheckpointTrigger::FileModified => "文件修改",
                    sinocode_core::checkpoint::CheckpointTrigger::FileDeleted => "文件删除",
                    sinocode_core::checkpoint::CheckpointTrigger::CommandExecuted => "命令执行",
                    sinocode_core::checkpoint::CheckpointTrigger::Manual => "手动创建",
                    sinocode_core::checkpoint::CheckpointTrigger::SubagentStart => "子代理开始",
                    sinocode_core::checkpoint::CheckpointTrigger::PreCompaction => "压缩前",
                    sinocode_core::checkpoint::CheckpointTrigger::AutoBeforeWrite => "写操作前",
                };
                let time_str = cp.created_at.format("%m-%d %H:%M:%S").to_string();
                println!(
                    "{:<4} {:<36} {:<20} {:<15} {}",
                    i + 1,
                    cp.id,
                    time_str,
                    trigger_str,
                    cp.description
                );
            }
        } else {
            println!("简化循环模式下不支持检查点操作");
        }
    }

    /// 回滚到指定检查点
    async fn rewind_checkpoint(&mut self, target: &str) -> anyhow::Result<()> {
        if let Some(ref mut al) = self.agent_loop {
            // 解析回滚步数
            let steps = if target.is_empty() || target == "last" {
                1
            } else if let Ok(idx) = target.parse::<usize>() {
                idx
            } else {
                // 按 ID 查找：计算步数
                let checkpoints = al.list_checkpoints_snapshot();
                if let Some(pos) = checkpoints.iter().position(|cp| cp.id == target) {
                    checkpoints.len() - pos
                } else {
                    println!("未找到检查点: {}", target);
                    return Ok(());
                }
            };

            match al.rewind_checkpoint(steps).await {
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

                    // 同步 AgentLoop 的对话历史到 ReplSession
                    self.messages = al.messages().to_vec();
                }
                Err(e) => {
                    println!("❌ 回滚失败: {}", e);
                }
            }
        } else {
            println!("简化循环模式下不支持回滚操作");
        }
        Ok(())
    }

    /// 并行执行批量任务
    ///
    /// 为每个任务创建独立的 git worktree，使用 tokio 并行执行。
    /// 每个任务拥有独立的 ToolExecutor（工作目录指向 worktree）和 AgentLoop。
    ///
    /// R17-BUG-007: 引入 Semaphore 限制并发度，防止大量任务同时启动
    /// 导致 CPU 过载、文件句柄耗尽、provider 限流。默认上限 4。
    async fn execute_batch_tasks(&self, tasks: Vec<&str>) -> Vec<BatchTaskResult> {
        use std::sync::Arc;
        use tokio::sync::Semaphore;

        // R17-BUG-007: 并发度上限，可考虑未来从配置读取
        const MAX_CONCURRENT_BATCH_TASKS: usize = 4;
        let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_BATCH_TASKS));

        let mut handles = Vec::new();
        let provider = self
            .router
            .default_provider_name()
            .and_then(|name| self.router.get_provider(name))
            .cloned();
        let executor = self.executor.clone();
        let max_iterations = self.max_tool_iterations;
        let plan_mode = self.plan_mode;
        let context_window = self.context_window;
        // R-FIX-2026-10-12（CLI 补齐）：batch 子任务共用 config.agent 全量配置
        // （owned clone，避免 &self 借用逃逸进 tokio::spawn）
        let agent_cfg = self.agent_cfg.clone();

        for (i, task) in tasks.iter().enumerate() {
            let task = task.to_string();
            let project_dir = self.project_dir.clone();
            let provider = provider.clone();
            let executor = executor.clone();
            let agent_cfg = agent_cfg.clone();
            let permit_sem = semaphore.clone();

            let handle = tokio::spawn(async move {
                // R17-BUG-007: 获取信号量许可，限制并发度
                let _permit = match permit_sem.acquire().await {
                    Ok(p) => p,
                    Err(e) => {
                        return BatchTaskResult {
                            task: task.clone(),
                            success: false,
                            output: String::new(),
                            error: format!("获取并发许可失败: {}", e),
                        };
                    }
                };

                // 为每个任务创建独立的 worktree
                let worktree_name = format!("batch-{}", i);
                let worktree_path =
                    project_dir.join(format!(".sinocode/worktrees/{}", worktree_name));

                // 创建 worktree 目录
                if let Err(e) = tokio::fs::create_dir_all(&worktree_path).await {
                    return BatchTaskResult {
                        task: task.clone(),
                        success: false,
                        output: String::new(),
                        error: format!("创建 worktree 失败: {}", e),
                    };
                }

                // 在独立上下文中执行任务
                // R-FIX-2026-10-12（CLI 补齐）：batch 子任务同样以 config.agent 全量为基底，
                // CLI 运行时值（迭代数/计划模式/上下文窗口）在调用方一次性覆盖进 task_cfg，
                // execute_single_task 只收配置好的 AgentLoopConfig（收敛参数个数）。
                let mut task_cfg = agent_cfg.clone();
                task_cfg.max_iterations = max_iterations;
                task_cfg.plan_mode = plan_mode;
                // v1.0.412：子代理预算 = 设置中上下文窗口的 90%
                task_cfg.context_window_override = Some(context_window);
                let result = Self::execute_single_task(
                    &task,
                    &worktree_path,
                    provider.clone(),
                    &executor,
                    &task_cfg,
                )
                .await;

                // 清理 worktree
                let _ = tokio::fs::remove_dir_all(&worktree_path).await;

                result
            });
            handles.push(handle);
        }

        let mut results = Vec::new();
        for handle in handles {
            match handle.await {
                Ok(result) => results.push(result),
                Err(e) => results.push(BatchTaskResult {
                    task: "unknown".to_string(),
                    success: false,
                    output: String::new(),
                    error: format!("任务执行失败: {}", e),
                }),
            }
        }
        results
    }

    /// 在独立 worktree 中执行单个任务
    ///
    /// 使用独立的 AgentLoop 在 worktree 目录中执行完整的推理-执行循环。
    /// `task_cfg` 为调用方已覆盖好 CLI 运行时值（迭代数/计划模式/上下文窗口）的
    /// AgentLoopConfig（原 4 个散参数收敛于此，行为等价）。
    async fn execute_single_task(
        task: &str,
        worktree_path: &std::path::Path,
        provider: Option<Arc<dyn ModelProvider>>,
        executor: &Arc<ToolExecutor>,
        task_cfg: &AgentLoopConfig,
    ) -> BatchTaskResult {
        // 验证 worktree 路径存在
        if !worktree_path.exists() {
            return BatchTaskResult {
                task: task.to_string(),
                success: false,
                output: String::new(),
                error: format!("worktree 路径不存在: {}", worktree_path.display()),
            };
        }

        // 获取默认模型提供商
        let provider = match provider {
            Some(p) => p,
            None => {
                return BatchTaskResult {
                    task: task.to_string(),
                    success: false,
                    output: String::new(),
                    error: "未配置模型提供商".to_string(),
                };
            }
        };

        // 创建副本并修改工作目录为 worktree
        //
        // Bug Critical 修复：原先使用 `clone()` 浅克隆，由于 ToolExecutor 内部
        // 所有共享字段（undo_stack、redo_stack、background_processes、recent_calls、
        // result_cache）都是 `Arc<Mutex<...>>`，多个并发批量任务会污染彼此的状态：
        // - undo 操作会撤销错误任务的操作
        // - Doom Loop 检测会因其他任务的调用产生误判
        // - background_processes 表会累积所有任务的进程
        // 改用 `clone_isolated()` 隔离所有可变状态，仅共享只读部分（registry、
        // permission_rules）和 MCP 客户端连接。
        let mut task_executor = executor.as_ref().clone_isolated();
        task_executor.context_mut().working_dir = worktree_path.to_string_lossy().to_string();
        let task_executor = Arc::new(task_executor);

        // v1.0.405：批量任务同样注入子代理管理器。clone_isolated 共享注册表，
        // run_subagents_parallel 已由主 ReplSession 注册，此处仅绑定管理器。
        let subagent_manager = Arc::new(SubagentManager::new(
            provider.clone(),
            task_executor.clone(),
        ));

        // 创建 AgentLoop
        // R-FIX-2026-10-12（CLI 补齐）：batch 子任务同样以 config.agent 全量为基底。
        // CLI 运行时值已在调用方覆盖进 task_cfg，此处直接使用。
        let config = task_cfg.clone();
        let mut agent_loop = AgentLoop::new(config, provider, task_executor);
        agent_loop.set_subagent_manager(subagent_manager);

        // 执行单次任务
        match agent_loop.run_single(task.to_string()).await {
            Ok(result) => BatchTaskResult {
                task: task.to_string(),
                success: result.success,
                output: result.message,
                error: String::new(),
            },
            Err(e) => BatchTaskResult {
                task: task.to_string(),
                success: false,
                output: String::new(),
                error: format!("AgentLoop 执行失败: {}", e),
            },
        }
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

/// 对敏感信息进行掩码处理，防止明文泄露到终端/日志
fn mask_secret(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        "*".repeat(chars.len())
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{}****{}", prefix, suffix)
    }
}

/// 创建工具执行器
fn create_executor(
    plan_mode: bool,
    project_dir: &str,
    custom_tools: &[CustomToolConfig],
    plugin_runtime: Arc<RwLock<PluginRuntime>>,
    extension_tools: Vec<CustomToolConfig>,
    agent_cfg: &AgentLoopConfig,
    allowed_commands: Vec<String>,
) -> Arc<ToolExecutor> {
    let registry = Arc::new(ToolRegistry::default());

    // 注册配置文件中的自定义工具 + 运行时宿主扩展工具（差距 F）
    // 注：ext_tools 由调用方在 async 上下文中经 read().await 取出后传入，
    // 避免在 async 运行时内对 tokio RwLock 调用 blocking_read() 触发 panic。
    let mut all_tools = custom_tools.to_vec();
    let ext_count = extension_tools.len();
    all_tools.extend(extension_tools);
    if !all_tools.is_empty() {
        if let Err(e) = registry.register_custom_tools(&all_tools) {
            tracing::warn!("注册自定义工具失败: {}", e);
        } else {
            println!(
                "[自定义工具] 已注册 {} 个自定义工具（{} 个来自宿主扩展）",
                all_tools.len(),
                ext_count
            );
        }
    }

    // v1.0.440：接线会话历史检索器。
    //
    // 此前 CLI 与 GUI 不一致：GUI 注入了 `SessionStoreSearcher`，CLI 一直是
    // `None`。而 `list_sessions` / `read_session_history` 只在这两者注入时才
    // 能真正工作 —— 也就是说 CLI 用户从来没有这两个工具（registry 里干脆
    // 不注册，理由正是"未接线，注册即必败"）。
    //
    // v1.0.440 把这两个工具改成延迟工具（不占每轮上下文），"注册即必败"的
    // 顾虑消失，于是这里可以顺手把 CLI 的 searcher 也接上，两个入口一视同仁。
    //
    // 会话存储初始化失败时降级到临时目录（与 GUI 一致），不因存储不可用而
    // 拖垮整个 CLI 启动。
    let session_store = Arc::new(SessionStore::default_path().unwrap_or_else(|e| {
        eprintln!("[警告] 默认会话存储初始化失败，降级到系统临时目录: {}", e);
        let fallback_dir = std::env::temp_dir().join("sinocode_sessions_fallback");
        SessionStore::new(fallback_dir)
    }));

    let context = ToolContext {
        working_dir: project_dir.to_string(),
        plan_mode: Arc::new(StdRwLock::new(plan_mode)),
        skip_approval: false,
        // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，读 config.agent.permission_mode
        // （此前硬编码 "recommended"，/permissions mode 运行时可经句柄热切换）
        permission_mode: Arc::new(StdRwLock::new(agent_cfg.permission_mode.clone())),
        timeout_ms: 30_000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 120,
        // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，读 config.agent.command_idle_timeout_secs
        command_idle_timeout_secs: Arc::new(StdRwLock::new(agent_cfg.command_idle_timeout_secs)),
        os_sandbox_config: None,
        checkpoint_callback: Arc::new(StdRwLock::new(None)),
        session_history_searcher: Some(Arc::new(sinocode_core::session_store::SessionStoreSearcher::new(session_store))),
        skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime))),
        output_callback: Arc::new(StdRwLock::new(None)),
        // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，config.general.allowed_commands
        // 命令白名单生效（此前恒 None，设置页配的白名单对 CLI 无效）
        allowed_commands: if allowed_commands.is_empty() {
            None
        } else {
            Some(allowed_commands)
        },
        allowed_commands_override: Arc::new(StdRwLock::new(None)),
        session_allowed_commands: Arc::new(StdRwLock::new(std::collections::HashSet::new())),
        tool_timeouts: Default::default(),
        permission_rules: load_permission_rules_with_settings(Path::new(project_dir)),
        protected_files: Default::default(),
        runtime_overrides: Default::default(),
        // v1.0.437：调用方工具白名单（子代理隔离用，默认不限制）
        caller_tool_allowlist: Default::default(),
        // v1.0.437：路径白名单（用户逐条确认，默认空）
        path_allowlist: Default::default(),
        current_tool_name: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
    };
    // R13-DEP-009：应用入口显式开启 script store 的跨进程持久化。
    // 必须由应用层决定 —— 库层的 `ToolExecutor::new` 有 100+ 调用点
    // （含全部单元测试），默认落盘会污染开发者真实数据。
    let mut executor = ToolExecutor::new_with_policy(
        registry,
        context,
        // 严格校验开关本就取自 agent_cfg（调用方原样传入），直接读配置省一个参数
        if agent_cfg.strict_tool_param_validation {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Strict
        } else {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Lenient
        },
    );
    executor.enable_script_store_persistence();
    Arc::new(executor)
}

// =============================================================================
// 权限规则持久化（对标 Claude Code 的 /permissions 命令）
// =============================================================================

/// permissions.json 的默认路径：~/.sinocode/permissions.json
fn permissions_file_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".sinocode").join("permissions.json"))
}

/// 加载权限规则
///
/// 文件格式：`{"allow": [...], "deny": [...], "ask": [...]}`
/// 文件不存在时返回空规则集（全部使用默认行为）。
pub(crate) fn load_permission_rules() -> PermissionRules {
    let path = match permissions_file_path() {
        Some(p) => p,
        None => return PermissionRules::default(),
    };
    match std::fs::read_to_string(&path) {
        Ok(content) => {
            let value: serde_json::Value =
                serde_json::from_str(&content).unwrap_or(serde_json::Value::Null);
            PermissionRules::from_json(&value)
        }
        Err(_) => PermissionRules::default(),
    }
}

/// 加载权限规则并合并 .claude/settings.json / .sinocode/settings.json 的 permissions 字段
///
/// 优先级：~/.sinocode/permissions.json（用户级，/permissions 命令管理）
///       > .sinocode/settings.json（项目级）
///       > .claude/settings.json（Claude Code 兼容）
///
/// settings.json 的 permissions 格式：
/// `{"permissions": {"allow": [...], "deny": [...], "ask": [...]}}`
pub(crate) fn load_permission_rules_with_settings(project_dir: &Path) -> PermissionRules {
    let mut rules = load_permission_rules();

    // 合并 .claude/settings.json 和 .sinocode/settings.json 的 permissions 字段
    let settings_candidates = [
        project_dir.join(".claude").join("settings.json"),
        project_dir.join(".sinocode").join("settings.json"),
    ];
    for path in &settings_candidates {
        if let Ok(content) = std::fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(permissions) = value.get("permissions") {
                    let settings_rules = PermissionRules::from_json(permissions);
                    // 合并：settings.json 的规则追加到现有列表（去重）
                    for r in &settings_rules.allow {
                        if !rules.allow.contains(r) {
                            rules.allow.push(r.clone());
                        }
                    }
                    for r in &settings_rules.deny {
                        if !rules.deny.contains(r) {
                            rules.deny.push(r.clone());
                        }
                    }
                    for r in &settings_rules.ask {
                        if !rules.ask.contains(r) {
                            rules.ask.push(r.clone());
                        }
                    }
                }
            }
        }
    }

    rules
}

/// 保存权限规则到 ~/.sinocode/permissions.json
fn save_permission_rules(rules: &PermissionRules) -> anyhow::Result<()> {
    let path = permissions_file_path().ok_or_else(|| anyhow::anyhow!("无法获取用户主目录"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::json!({
        "allow": rules.allow,
        "deny": rules.deny,
        "ask": rules.ask,
    });
    let content = serde_json::to_string_pretty(&json)?;
    std::fs::write(&path, content)?;
    Ok(())
}

/// /permissions 斜杠命令处理
///
/// 用法：
/// - `/permissions` 或 `/permissions list`：显示所有规则
/// - `/permissions add allow <rule>`：添加允许规则
/// - `/permissions add deny <rule>`：添加拒绝规则
/// - `/permissions add ask <rule>`：添加询问规则
/// - `/permissions remove allow <rule>`：移除匹配的允许规则
/// - `/permissions clear allow`：清空允许列表
async fn handle_permissions_slash(args: &str, session: &mut ReplSession) {
    let parts: Vec<&str> = args.splitn(3, ' ').collect();
    let sub = parts.first().copied().unwrap_or("list");

    match sub {
        // R-FIX-2026-10-12（CLI 补齐）：权限模式运行时切换（与 GUI 安全页对齐）。
        // strict=全部确认 / recommended=高风险确认(默认) / relaxed=仅 Dangerous 确认 /
        // full=全自动。executor 侧经句柄即时生效，AgentLoop 审批阈值经重建生效。
        "mode" => {
            let target = parts.get(1).copied().unwrap_or("").trim().to_string();
            if target.is_empty() {
                let current = session
                    .executor
                    .permission_mode_handle()
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                println!("当前权限模式: {}", current);
                println!("用法: /permissions mode <strict|recommended|relaxed|full>");
                println!("  strict      全部工具调用需确认");
                println!("  recommended 高风险才确认（默认）");
                println!("  relaxed     仅 Dangerous 级确认");
                println!("  full        全自动放行（谨慎）");
            } else if matches!(target.as_str(), "strict" | "recommended" | "relaxed" | "full") {
                *session
                    .executor
                    .permission_mode_handle()
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = target.clone();
                session.agent_cfg.permission_mode = target.clone();
                // 同步 core 校验器认知的合法模式集合（agent.rs 2295-2298）
                session.rebuild_agent_loop();
                println!("权限模式已切换为: {}", target);
            } else {
                println!("[错误] 无效权限模式: {}（可选 strict/recommended/relaxed/full）", target);
            }
        }
        "list" | "" => {
            let rules = session
                .permission_rules
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            println!("📋 权限规则（持久化于 ~/.sinocode/permissions.json）");
            println!();
            print_permission_list("✅ Allow（自动通过）", &rules.allow);
            print_permission_list("⛔ Deny（自动拒绝）", &rules.deny);
            print_permission_list("❓ Ask（需要确认）", &rules.ask);
            if rules.allow.is_empty() && rules.deny.is_empty() && rules.ask.is_empty() {
                println!("  （无规则，全部使用默认行为）");
            }
        }
        "add" => {
            let list_name = match parts.get(1).copied() {
                Some(n) if n == "allow" || n == "deny" || n == "ask" => n,
                _ => {
                    println!("[错误] 用法: /permissions add <allow|deny|ask> <rule>");
                    println!("示例: /permissions add allow Bash(git push:*)");
                    return;
                }
            };
            let rule = parts.get(2).copied().unwrap_or("").trim();
            if rule.is_empty() {
                println!("[错误] 规则不能为空");
                println!("示例: /permissions add {} Bash(git status)", list_name);
                return;
            }
            {
                let mut rules = session
                    .permission_rules
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let target = match list_name {
                    "allow" => &mut rules.allow,
                    "deny" => &mut rules.deny,
                    _ => &mut rules.ask,
                };
                if target.iter().any(|r| r == rule) {
                    println!("ℹ️  规则已存在于 {} 列表: {}", list_name, rule);
                    return;
                }
                target.push(rule.to_string());
            }
            let rules = session
                .permission_rules
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Err(e) = save_permission_rules(&rules) {
                println!("[错误] 保存权限规则失败: {}", e);
            } else {
                println!("✓ 已添加 {} 规则: {}", list_name, rule);
                println!("  （立即生效）");
            }
        }
        "remove" => {
            let list_name = match parts.get(1).copied() {
                Some(n) if n == "allow" || n == "deny" || n == "ask" => n,
                _ => {
                    println!("[错误] 用法: /permissions remove <allow|deny|ask> <rule>");
                    return;
                }
            };
            let rule = parts.get(2).copied().unwrap_or("").trim();
            if rule.is_empty() {
                println!("[错误] 规则不能为空");
                return;
            }
            let removed = {
                let mut rules = session
                    .permission_rules
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let target = match list_name {
                    "allow" => &mut rules.allow,
                    "deny" => &mut rules.deny,
                    _ => &mut rules.ask,
                };
                let before = target.len();
                target.retain(|r| r != rule);
                before - target.len()
            };
            if removed > 0 {
                let rules = session
                    .permission_rules
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Err(e) = save_permission_rules(&rules) {
                    println!("[错误] 保存权限规则失败: {}", e);
                } else {
                    println!("✓ 已从 {} 列表移除 {} 条规则: {}", list_name, removed, rule);
                }
            } else {
                println!("ℹ️  未在 {} 列表中找到规则: {}", list_name, rule);
            }
        }
        "clear" => {
            let list_name = match parts.get(1).copied() {
                Some(n) if n == "allow" || n == "deny" || n == "ask" => n,
                None => {
                    // 清空全部
                    let mut rules = session
                        .permission_rules
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    rules.allow.clear();
                    rules.deny.clear();
                    rules.ask.clear();
                    drop(rules);
                    let rules = session
                        .permission_rules
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Err(e) = save_permission_rules(&rules) {
                        println!("[错误] 保存权限规则失败: {}", e);
                    } else {
                        println!("✓ 已清空所有权限规则");
                    }
                    return;
                }
                _ => {
                    println!("[错误] 用法: /permissions clear <allow|deny|ask>");
                    return;
                }
            };
            {
                let mut rules = session
                    .permission_rules
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let target = match list_name {
                    "allow" => &mut rules.allow,
                    "deny" => &mut rules.deny,
                    _ => &mut rules.ask,
                };
                target.clear();
            }
            let rules = session
                .permission_rules
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Err(e) = save_permission_rules(&rules) {
                println!("[错误] 保存权限规则失败: {}", e);
            } else {
                println!("✓ 已清空 {} 列表", list_name);
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: list, add, remove, clear");
        }
    }
}

/// 打印权限规则列表
fn print_permission_list(title: &str, rules: &[String]) {
    println!("{}", title);
    if rules.is_empty() {
        println!("  （空）");
    } else {
        for (i, r) in rules.iter().enumerate() {
            println!("  {}. {}", i + 1, r);
        }
    }
}

/// /memory 斜杠命令处理
///
/// 用法：
/// - `/memory` 或 `/memory show`：显示已加载的记忆文件路径及大小
/// - `/memory open`：用 $EDITOR（回退 notepad/vi）打开项目根记忆文件
/// - `/memory path`：仅打印记忆文件路径
async fn handle_memory_slash(args: &str, session: &mut ReplSession) {
    let sub = args.trim();
    match sub {
        "" | "show" => {
            println!("📝 记忆文件（SinoCode 兼容 CLAUDE.md / SINOCODE.md / AGENTS.md）");
            println!();
            // 全局记忆文件
            let global_candidates: Vec<(String, PathBuf)> = match dirs::home_dir() {
                Some(h) => vec![
                    (
                        "~/.sinocode/SINOCODE.md".to_string(),
                        h.join(".sinocode").join("SINOCODE.md"),
                    ),
                    (
                        "~/.claude/CLAUDE.md".to_string(),
                        h.join(".claude").join("CLAUDE.md"),
                    ),
                ],
                None => vec![],
            };
            println!("🌐 全局级（所有项目共享）:");
            for (label, path) in &global_candidates {
                print_memory_entry(label, path);
            }
            // 项目级记忆文件
            println!();
            println!("📂 项目级（团队共享，提交到 Git）:");
            let project_candidates = ["SINOCODE.md", "AGENTS.md", "CLAUDE.md"];
            for name in &project_candidates {
                let path = session.project_dir.join(name);
                let label = format!("./{}", name);
                print_memory_entry(&label, &path);
            }
            // 本地级
            println!();
            println!("🔒 本地级（个人覆盖，不提交 Git）:");
            let local_candidates = ["SINOCODE.local.md", "AGENTS.local.md", "CLAUDE.local.md"];
            for name in &local_candidates {
                let path = session.project_dir.join(name);
                let label = format!("./{}", name);
                print_memory_entry(&label, &path);
            }
        }
        "path" => {
            let project_memory = session.project_dir.join("SINOCODE.md");
            let global_memory = dirs::home_dir()
                .map(|h| h.join(".sinocode").join("SINOCODE.md"))
                .unwrap_or_else(|| PathBuf::from("~/.sinocode/SINOCODE.md"));
            println!("全局: {}", global_memory.display());
            println!("项目: {}", project_memory.display());
        }
        "open" => {
            // 优先打开项目级 SINOCODE.md，不存在则打开全局
            let project_memory = session.project_dir.join("SINOCODE.md");
            let target = if project_memory.exists() {
                project_memory
            } else if let Some(h) = dirs::home_dir() {
                let g = h.join(".sinocode").join("SINOCODE.md");
                if g.exists() {
                    g
                } else {
                    // 都不存在，创建项目级空文件
                    if let Err(e) = std::fs::write(&project_memory, "# SinoCode 项目记忆\n\n") {
                        println!("[错误] 创建记忆文件失败: {}", e);
                        return;
                    }
                    project_memory
                }
            } else {
                println!("[错误] 无法确定记忆文件路径");
                return;
            };
            println!("打开: {}", target.display());
            let editor = std::env::var("EDITOR")
                .or_else(|_| std::env::var("VISUAL"))
                .unwrap_or_else(|_| {
                    if cfg!(windows) {
                        "notepad".to_string()
                    } else {
                        "vi".to_string()
                    }
                });
            // R12-F9: 改用 tokio::process::Command 避免阻塞 tokio runtime worker 线程
            let mut cmd = tokio::process::Command::new(&editor);
            cmd.arg(&target);
            #[cfg(target_os = "windows")]
            {
                cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            match cmd.status().await {
                Ok(status) if status.success() => {
                    println!("✓ 编辑器已关闭，记忆文件已更新");
                }
                Ok(status) => {
                    println!("[警告] 编辑器退出码: {:?}", status.code());
                }
                Err(e) => {
                    println!("[错误] 启动编辑器 '{}' 失败: {}", editor, e);
                    println!("  手动编辑: {}", target.display());
                }
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: show, open, path");
        }
    }
}

/// 打印记忆文件条目（路径 + 大小/状态）
fn print_memory_entry(label: &str, path: &Path) {
    if path.exists() {
        match std::fs::metadata(path) {
            Ok(meta) => {
                let size_kb = meta.len() as f64 / 1024.0;
                println!(
                    "  ✓ {:<30} {:>8.1} KB  ({})",
                    label,
                    size_kb,
                    path.display()
                );
            }
            Err(_) => {
                println!("  ✓ {:<30}          {}", label, path.display());
            }
        }
    } else {
        println!("  ✗ {:<30}          （未创建）", label);
    }
}

/// /hooks 斜杠命令处理
///
/// 用法：
/// - `/hooks` 或 `/hooks list`：按事件分组显示所有已配置 hooks
/// - `/hooks event <EventName>`：只显示指定事件的 hooks
async fn handle_hooks_slash(args: &str, session: &mut ReplSession) {
    let parts: Vec<&str> = args.splitn(2, ' ').collect();
    let sub = parts.first().copied().unwrap_or("list");

    // 从项目根加载 hooks 配置（.sinocode/settings.json 和 .claude/settings.json）
    let mut hook_manager = sinocode_plugins::hooks::HookManager::new();
    hook_manager.set_project_root(session.project_dir.clone());
    let settings_candidates = [
        session.project_dir.join(".sinocode").join("settings.json"),
        session.project_dir.join(".claude").join("settings.json"),
    ];
    for path in &settings_candidates {
        if path.exists() {
            // R10-DEEP-024: 不再吞噬 hook 加载错误，输出警告便于用户排查配置问题
            if let Err(e) = hook_manager.load_from_settings(path).await {
                eprintln!("警告: 从 {} 加载 Hook 配置失败: {}", path.display(), e);
            }
        }
    }
    let all_hooks = hook_manager.list_hooks().to_vec();

    match sub {
        "list" | "" => {
            println!("🪝 Hooks 配置（从 .sinocode/settings.json 和 .claude/settings.json 加载）");
            println!();
            if all_hooks.is_empty() {
                println!("  （无已配置 hooks）");
                println!();
                println!("配置示例（.sinocode/settings.json）:");
                println!(
                    r#"  {{"hooks": {{"PreToolUse": [{{"type": "command", "command": "echo hook triggered"}}]}}}}"#
                );
                return;
            }
            // 按事件分组
            use sinocode_plugins::hooks::HookEvent;
            let events = [
                HookEvent::PreToolUse,
                HookEvent::PostToolUse,
                HookEvent::UserPromptSubmit,
                HookEvent::Stop,
                HookEvent::SessionStart,
                HookEvent::SessionStop,
                HookEvent::Notification,
                HookEvent::SubagentStart,
                HookEvent::SubagentStop,
                HookEvent::TaskCompleted,
                HookEvent::PreCompact,
                HookEvent::PreCheckpoint,
                HookEvent::PostRewind,
            ];
            for event in &events {
                let event_hooks: Vec<&sinocode_plugins::hooks::Hook> =
                    all_hooks.iter().filter(|h| &h.event == event).collect();
                if event_hooks.is_empty() {
                    continue;
                }
                println!("📌 {:?}（{} 个）:", event, event_hooks.len());
                for (i, hook) in event_hooks.iter().enumerate() {
                    let type_label = match &hook.hook_type {
                        sinocode_plugins::hooks::HookType::Command => "Command",
                        sinocode_plugins::hooks::HookType::Prompt => "Prompt",
                        sinocode_plugins::hooks::HookType::Agent => "Agent",
                    };
                    let detail = match &hook.hook_type {
                        sinocode_plugins::hooks::HookType::Command => {
                            hook.command.as_deref().unwrap_or("(no command)")
                        }
                        _ => hook.prompt.as_deref().unwrap_or("(no prompt)"),
                    };
                    let matcher = hook.matcher.as_deref().unwrap_or("*");
                    println!(
                        "  {}. [{}] matcher={} | {}",
                        i + 1,
                        type_label,
                        matcher,
                        detail
                    );
                }
                println!();
            }
            println!("共 {} 个 hooks", all_hooks.len());
        }
        "event" => {
            let event_name = parts.get(1).copied().unwrap_or("");
            if event_name.is_empty() {
                println!("[错误] 用法: /hooks event <EventName>");
                println!("支持的事件: PreToolUse, PostToolUse, UserPromptSubmit, Stop,");
                println!("  SessionStart, SessionStop, Notification, SubagentStart,");
                println!("  SubagentStop, TaskCompleted, PreCompact, PreCheckpoint, PostRewind");
                return;
            }
            // 用 serde 反序列化事件名
            let event_value = serde_json::Value::String(event_name.to_string());
            let event_key: sinocode_plugins::hooks::HookEvent =
                match serde_json::from_value(event_value) {
                    Ok(e) => e,
                    Err(_) => {
                        println!("[错误] 未知事件: {}", event_name);
                        return;
                    }
                };
            let event_hooks: Vec<&sinocode_plugins::hooks::Hook> =
                all_hooks.iter().filter(|h| h.event == event_key).collect();
            if event_hooks.is_empty() {
                println!("ℹ️  事件 {} 无已配置 hooks", event_name);
            } else {
                println!(
                    "🪝 事件 {} 的 hooks（{} 个）:",
                    event_name,
                    event_hooks.len()
                );
                for (i, hook) in event_hooks.iter().enumerate() {
                    let type_label = match &hook.hook_type {
                        sinocode_plugins::hooks::HookType::Command => "Command",
                        sinocode_plugins::hooks::HookType::Prompt => "Prompt",
                        sinocode_plugins::hooks::HookType::Agent => "Agent",
                    };
                    let detail = match &hook.hook_type {
                        sinocode_plugins::hooks::HookType::Command => {
                            hook.command.as_deref().unwrap_or("(no command)")
                        }
                        _ => hook.prompt.as_deref().unwrap_or("(no prompt)"),
                    };
                    let matcher = hook.matcher.as_deref().unwrap_or("*");
                    println!(
                        "  {}. [{}] matcher={} | {}",
                        i + 1,
                        type_label,
                        matcher,
                        detail
                    );
                }
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: list, event");
        }
    }
}

/// /mcp 斜杠命令处理
///
/// 用法：
/// - `/mcp` 或 `/mcp list`：列出已加载 MCP 服务器及状态
/// - `/mcp add <name> <command> [args...]`：添加 MCP 服务器到 .mcp.json
/// - `/mcp remove <name>`：从 .mcp.json 移除 MCP 服务器
async fn handle_mcp_slash(args: &str, session: &mut ReplSession) {
    let parts: Vec<&str> = args.splitn(2, ' ').collect();
    let sub = parts.first().copied().unwrap_or("list");

    match sub {
        "list" | "" => {
            let mcp_clients = {
                let handle = session.executor.mcp_clients_handle();
                let guard = handle.read().unwrap_or_else(|e| e.into_inner());
                guard.clone()
            };
            println!("🔌 MCP 服务器（配置文件：.mcp.json / .sinocode/mcp.json）");
            println!();
            match mcp_clients {
                Some(clients) => {
                    // 短暂持锁：clone 所有 client 的 Arc 副本后立即释放全局锁
                    let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
                        let guard = clients.lock().await;
                        if guard.is_empty() {
                            println!("  （无已加载 MCP 服务器）");
                            println!();
                            println!("添加: /mcp add <name> <command> [args...]");
                            return;
                        }
                        guard.iter().cloned().collect::<Vec<_>>()
                    };
                    let total = client_arcs.len();
                    for (i, client_arc) in client_arcs.iter().enumerate() {
                        let mut client = client_arc.lock().await;
                        let name = client.server_name().to_string();
                        let transport = client.transport_type();
                        // B4: 添加 30s timeout，避免无响应 MCP 服务器无限阻塞
                        let (status, tool_count) = match tokio::time::timeout(
                            std::time::Duration::from_secs(30),
                            client.list_tools(),
                        )
                        .await
                        {
                            Ok(Ok(tools)) => ("✓ 已连接".to_string(), tools.len()),
                            Ok(Err(e)) => (format!("✗ 错误: {}", e), 0),
                            Err(_) => ("✗ 超时（30s）".to_string(), 0),
                        };
                        println!(
                            "  {}. {} [{}] {} ({} 个工具)",
                            i + 1,
                            name,
                            transport,
                            status,
                            tool_count
                        );
                    }
                    println!();
                    println!("共 {} 个 MCP 服务器", total);
                }
                None => {
                    println!("  （MCP 未初始化）");
                }
            }
        }
        "add" => {
            let rest = parts.get(1).copied().unwrap_or("");
            let add_parts: Vec<&str> = rest.splitn(3, ' ').collect();
            let name = match add_parts.first().copied() {
                Some(n) if !n.is_empty() => n,
                _ => {
                    println!("[错误] 用法: /mcp add <name> <command> [args...]");
                    println!("示例: /mcp add github npx -- -y @modelcontextprotocol/server-github");
                    return;
                }
            };
            let command = match add_parts.get(1).copied() {
                Some(c) if !c.is_empty() => c,
                _ => {
                    println!("[错误] 必须指定启动命令");
                    println!(
                        "示例: /mcp add {} npx -- -y @modelcontextprotocol/server-github",
                        name
                    );
                    return;
                }
            };
            let extra_args = add_parts.get(2).copied().unwrap_or("");
            // 解析完整参数列表（command + extra_args 按空格分割）
            let mut full_args: Vec<String> = vec![command.to_string()];
            if !extra_args.is_empty() {
                // 支持 "--" 分隔符后的参数原样传递
                let cleaned = extra_args.strip_prefix("-- ").unwrap_or(extra_args);
                full_args.extend(cleaned.split_whitespace().map(String::from));
            }

            // 写入 .mcp.json
            let mcp_path = session.project_dir.join(".mcp.json");
            let mut config: serde_json::Value = match std::fs::read_to_string(&mcp_path) {
                Ok(content) => {
                    match serde_json::from_str(&content) {
                        Ok(v) => v,
                        Err(e) => {
                            // 解析失败不静默重置：备份损坏的文件并警告用户
                            // R13-DEEP-004: 不再丢弃备份写入错误并误导用户"已备份"。
                            let backup_path = mcp_path.with_extension("json.bak");
                            match std::fs::write(&backup_path, &content) {
                                Ok(()) => {
                                    println!("[警告] .mcp.json 解析失败: {}", e);
                                    println!("  已将原文件备份至: {}", backup_path.display());
                                    println!(
                                        "  将以空配置重新开始，原有 MCP 配置已保留在备份文件中"
                                    );
                                }
                                Err(backup_err) => {
                                    println!("[警告] .mcp.json 解析失败: {}", e);
                                    println!("  ⚠ 备份失败: {}，原文件内容可能丢失", backup_err);
                                    println!("  将以空配置重新开始");
                                }
                            }
                            serde_json::json!({})
                        }
                    }
                }
                Err(_) => serde_json::json!({}),
            };
            let servers = config
                .as_object_mut()
                .map(|o| {
                    o.entry("mcpServers")
                        .or_insert_with(|| serde_json::json!({}));
                    o.get_mut("mcpServers")
                        .expect("mcpServers 键应已由 or_insert_with 确保存在")
                })
                .and_then(|v| v.as_object_mut());
            match servers {
                Some(servers) => {
                    servers.insert(
                        name.to_string(),
                        serde_json::json!({
                            "command": full_args[0],
                            "args": full_args.get(1..).map(|s| s.to_vec()).unwrap_or_default(),
                        }),
                    );
                    let content =
                        serde_json::to_string_pretty(&config).unwrap_or_else(|_| "{}".to_string());
                    if let Err(e) = std::fs::write(&mcp_path, content) {
                        println!("[错误] 写入 .mcp.json 失败: {}", e);
                        return;
                    }
                    println!("✓ 已添加 MCP 服务器: {} → {}", name, mcp_path.display());
                    println!(
                        "  配置: command={}, args={:?}",
                        full_args[0],
                        full_args.get(1..).unwrap_or(&[])
                    );
                    println!();
                    println!("⚠️  新 MCP 服务器将在下次启动 SinoCode 时加载");
                }
                None => {
                    println!("[错误] .mcp.json 格式异常，无法写入");
                }
            }
        }
        "remove" => {
            let name = parts.get(1).copied().unwrap_or("").trim();
            if name.is_empty() {
                println!("[错误] 用法: /mcp remove <name>");
                return;
            }
            let mcp_path = session.project_dir.join(".mcp.json");
            let config: serde_json::Value = match std::fs::read_to_string(&mcp_path) {
                Ok(content) => serde_json::from_str(&content).unwrap_or(serde_json::json!({})),
                Err(_) => {
                    println!("ℹ️  .mcp.json 不存在，无可移除的 MCP 服务器");
                    return;
                }
            };
            let mut config = config;
            let removed = {
                let servers = config
                    .as_object_mut()
                    .and_then(|o| o.get_mut("mcpServers"))
                    .and_then(|v| v.as_object_mut());
                match servers {
                    Some(servers) => servers.remove(name).is_some(),
                    None => false,
                }
            };
            if removed {
                let content =
                    serde_json::to_string_pretty(&config).unwrap_or_else(|_| "{}".to_string());
                if let Err(e) = std::fs::write(&mcp_path, content) {
                    println!("[错误] 写入 .mcp.json 失败: {}", e);
                    return;
                }
                println!("✓ 已从 .mcp.json 移除 MCP 服务器: {}", name);
                println!("⚠️  变更将在下次启动 SinoCode 时生效");
            } else {
                println!("ℹ️  未在 .mcp.json 中找到 MCP 服务器: {}", name);
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: list, add, remove");
        }
    }
}

/// 重新加载 PluginRuntime 并刷新 AgentLoop 的 Skills 元数据
///
/// 在 REPL 内安装/卸载/启用/禁用插件后调用，使变更立即生效而无需重启。
async fn reload_plugin_runtime(session: &mut ReplSession) -> anyhow::Result<()> {
    let project_root = session.project_dir.clone();
    let new_runtime = PluginRuntime::new(project_root)
        .await
        .map_err(|e| anyhow::anyhow!("重新加载插件运行时失败: {}", e))?;
    {
        let mut guard = session.plugin_runtime.write().await;
        *guard = new_runtime;
    }
    // 重新注入 Skills 元数据到 AgentLoop（含「怎么用」的加载说明，见上）
    if let Some(ref mut agent) = session.agent_loop {
        if let Ok(runtime) = session.plugin_runtime.try_read() {
            if !runtime.list_skill_metadata().is_empty() {
                agent.set_skills_metadata(runtime.skill_metadata_summary());
            } else {
                agent.set_skills_metadata(String::new());
            }
        }
    }
    Ok(())
}

/// 处理 REPL 内 `/plugin` 斜杠命令
///
/// 支持的子命令（对标 Claude Code REPL `/plugin` 语法）：
/// - `/plugin` 或 `/plugin list` — 列出已安装插件/技能
/// - `/plugin install <name> [--git|--path] [--scope user|project]`
/// - `/plugin uninstall <name>`
/// - `/plugin search <query>`
/// - `/plugin marketplace add <name> <source>` / `list` / `remove <name>` / `update [name]`
/// - `/plugin enable <name>` / `/plugin disable <name>`
/// - `/plugin update [name]`
async fn handle_plugin_slash(args: &str, session: &mut ReplSession) {
    let client = MarketplaceClient::new();
    let project_root = session.project_dir.clone();
    let project_root_str = project_root.to_string_lossy().to_string();

    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.is_empty() {
        // 无参数：列出已安装
        let _ = handle_plugin_list(&project_root);
        println!("\n提示: 使用 /plugin install <name> 安装，/plugin search <q> 搜索市场");
        return;
    }

    let sub = tokens[0];
    let rest: Vec<&str> = tokens[1..].to_vec();

    match sub {
        "list" | "ls" => {
            let _ = handle_plugin_list(&project_root);
        }
        "install" | "add" => {
            if rest.is_empty() {
                println!("用法: /plugin install <name> [--git|--path] [--scope user|project]");
                println!("示例: /plugin install my-skill@anthropic-official");
                println!("      /plugin install https://github.com/owner/repo --git");
                println!("      /plugin install ./local/skill --path");
                return;
            }
            let mut git = false;
            let mut path = false;
            let mut scope = "user".to_string();
            let mut name_parts: Vec<&str> = Vec::new();
            let mut iter = rest.into_iter();
            while let Some(t) = iter.next() {
                match t {
                    "--git" => git = true,
                    "--path" => path = true,
                    "--scope" => {
                        if let Some(s) = iter.next() {
                            scope = s.to_string();
                        }
                    }
                    _ => name_parts.push(t),
                }
            }
            if name_parts.is_empty() {
                println!("[错误] 缺少插件名称");
                return;
            }
            let name = name_parts.join(" ");
            match handle_plugin_install(&client, &name, git, path, &scope, &project_root).await {
                Ok(entry) => {
                    println!("✓ 已安装: {} → {}", entry.name, entry.path.display());
                    // 热加载
                    if let Err(e) = reload_plugin_runtime(session).await {
                        println!("⚠ 热加载失败（需重启生效）: {}", e);
                    } else {
                        println!("✓ 已热加载，新插件立即可用");
                    }
                }
                Err(e) => println!("[错误] 安装失败: {}", e),
            }
        }
        "uninstall" | "remove" | "rm" => {
            if rest.is_empty() {
                println!("用法: /plugin uninstall <name>");
                return;
            }
            let name = rest[0];
            // 默认 user 作用域，失败再尝试 project
            if let Err(e) = handle_plugin_uninstall(name, "user", &project_root) {
                if let Err(e2) = handle_plugin_uninstall(name, "project", &project_root) {
                    println!("[错误] 卸载失败: user 作用域 {}；project 作用域 {}", e, e2);
                    return;
                }
            }
            if let Err(e) = reload_plugin_runtime(session).await {
                println!("⚠ 热加载失败（需重启生效）: {}", e);
            } else {
                println!("✓ 已热加载");
            }
        }
        "search" => {
            if rest.is_empty() {
                println!("用法: /plugin search <query>");
                return;
            }
            let query = rest.join(" ");
            if let Err(e) = handle_plugin_search(&client, &query).await {
                println!("[错误] 搜索失败: {}", e);
            }
        }
        "marketplace" => {
            if rest.is_empty() {
                println!("用法: /plugin marketplace <add|list|remove|update> [args]");
                return;
            }
            let mkt_sub = rest[0];
            let mkt_action = match mkt_sub {
                "add" => {
                    if rest.len() < 3 {
                        println!("用法: /plugin marketplace add <name> <source>");
                        return;
                    }
                    MarketplaceAction::Add {
                        name: rest[1].to_string(),
                        source: rest[2].to_string(),
                    }
                }
                "list" | "ls" => MarketplaceAction::List,
                "remove" | "rm" => {
                    if rest.len() < 2 {
                        println!("用法: /plugin marketplace remove <name>");
                        return;
                    }
                    MarketplaceAction::Remove {
                        name: rest[1].to_string(),
                    }
                }
                "update" => {
                    let name = rest.get(1).map(|s| s.to_string());
                    MarketplaceAction::Update { name }
                }
                _ => {
                    println!(
                        "未知 marketplace 子命令: {}（支持 add/list/remove/update）",
                        mkt_sub
                    );
                    return;
                }
            };
            if let Err(e) = handle_plugin_marketplace(&client, mkt_action).await {
                println!("[错误] 市场操作失败: {}", e);
            }
        }
        "enable" | "disable" => {
            if rest.is_empty() {
                println!("用法: /plugin {} <name>", sub);
                return;
            }
            let name = rest[0].to_string();
            let enable = sub == "enable";
            match handle_plugin_toggle(&name, enable).await {
                Ok(msg) => {
                    println!("{}", msg);
                    if let Err(e) = reload_plugin_runtime(session).await {
                        println!("⚠ 热加载失败（需重启生效）: {}", e);
                    }
                }
                Err(e) => println!("[错误] {}", e),
            }
        }
        "update" => {
            let name = rest.first().map(|s| s.to_string());
            if let Err(e) = handle_plugin_update(&client, name, &project_root).await {
                println!("[错误] 更新失败: {}", e);
            }
        }
        "info" => {
            if rest.is_empty() {
                println!("用法: /plugin info <name>");
                return;
            }
            let name = rest[0];
            // 尝试在已安装目录中查找并显示信息
            println!("插件 {} 的信息:", name);
            for scope in &["user", "project"] {
                for kind_dir in &["skills", "plugins"] {
                    let base = if *scope == "user" {
                        dirs::home_dir().map(|h| h.join(".sinocode"))
                    } else {
                        Some(project_root.join(".sinocode"))
                    };
                    if let Some(base) = base {
                        let dir = base.join(kind_dir).join(name);
                        if dir.exists() {
                            println!(
                                "  作用域: {}，类型: {}，路径: {}",
                                scope,
                                kind_dir,
                                dir.display()
                            );
                            if kind_dir == &"plugins" {
                                // R10-DEEP-024: load_from_dir 返回 PluginResult<Option<_>>
                                match sinocode_plugins::PluginManifest::load_from_dir(&dir) {
                                    Ok(Some(manifest)) => {
                                        println!("  名称: {} v{}", manifest.name, manifest.version);
                                        println!("  描述: {}", manifest.description);
                                        if let Some(a) = manifest.author {
                                            println!("  作者: {}", a);
                                        }
                                    }
                                    Ok(None) => {
                                        // 文件不存在，非错误，跳过
                                    }
                                    Err(e) => {
                                        eprintln!("  警告: 读取插件清单失败: {}", e);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        "help" => {
            println!("/plugin 子命令:");
            println!("  list                    列出已安装插件/技能");
            println!("  install <name> [--git|--path] [--scope X]  安装");
            println!("  uninstall <name>        卸载");
            println!("  search <query>          搜索市场");
            println!("  marketplace add/list/remove/update  市场管理");
            println!("  enable <name>           启用插件");
            println!("  disable <name>          禁用插件");
            println!("  update [name]           更新插件");
            println!("  info <name>             显示插件信息");
        }
        _ => {
            println!(
                "未知 /plugin 子命令: {}（使用 /plugin help 查看可用命令）",
                sub
            );
        }
    }
    let _ = project_root_str; // 保留以备未来扩展
}

/// 保存当前会话到 JSON 文件
async fn handle_save_session(session: &ReplSession) {
    match SessionStore::default_path() {
        Ok(_store) => {
            // 使用当前消息的第一条用户消息作为标题
            let title = session
                .messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| truncate_str(&m.content.as_text(), 50));
            let session_id = sinocode_core::generate_session_id(None);
            let now = chrono::Utc::now();
            let data = sinocode_core::session_store::SessionData {
                id: session_id.clone(),
                title,
                created_at: now,
                updated_at: now,
                status: sinocode_core::session::SessionStatus::WaitingForUser,
                config: sinocode_core::session::SessionConfig::default(),
                messages: session.messages.clone(),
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
                project_root: None,
            };
            match serde_json::to_string_pretty(&data) {
                Ok(json) => {
                    // 直接写入文件
                    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
                    let dir = home.join(".sinocode").join("sessions");
                    let _ = std::fs::create_dir_all(&dir);
                    let path = dir.join(format!("{}.json", session_id));
                    match std::fs::write(&path, json) {
                        Ok(_) => println!("✅ 会话已保存 (ID: {})", session_id),
                        Err(e) => println!("[错误] 保存会话失败: {}", e),
                    }
                }
                Err(e) => println!("[错误] 序列化会话失败: {}", e),
            }
        }
        Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
    }
}

/// 导出当前会话为 Markdown 或 JSON
async fn handle_export_session(session: &ReplSession, args: &str) {
    // 支持 /export --json [file] 和 /export [file]（默认 Markdown）
    let (use_json, filename) = if let Some(rest) = args.strip_prefix("--json") {
        let rest = rest.trim();
        let fname = if rest.is_empty() {
            format!(
                "sinocode_session_{}.json",
                chrono::Utc::now().format("%Y%m%d_%H%M%S")
            )
        } else {
            rest.to_string()
        };
        (true, fname)
    } else {
        let fname = if args.is_empty() {
            format!(
                "sinocode_session_{}.md",
                chrono::Utc::now().format("%Y%m%d_%H%M%S")
            )
        } else {
            args.to_string()
        };
        (false, fname)
    };

    // 构造 SessionData 以复用 SessionStore 的导出方法
    let session_id = session
        .session_id
        .clone()
        .unwrap_or_else(|| sinocode_core::generate_session_id(None));
    let now = chrono::Utc::now();
    let data = sinocode_core::session_store::SessionData {
        id: session_id,
        title: session
            .messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| truncate_str(&m.content.as_text(), 50)),
        created_at: now,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::WaitingForUser,
        config: sinocode_core::session::SessionConfig::default(),
        messages: session.messages.clone(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        model: Some(session.current_model.clone()),
        interrupt_reason: None,
        context_snapshot: None,

        iteration_count: 0,

        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        project_root: None,
    };

    if use_json {
        match SessionStore::export_json(&data) {
            Ok(json) => match std::fs::write(&filename, &json) {
                Ok(_) => println!("[完成] 已导出 JSON 到 {}", filename),
                Err(e) => println!("[错误] 写入文件失败: {}", e),
            },
            Err(e) => println!("[错误] JSON 导出失败: {}", e),
        }
    } else {
        let md = SessionStore::export_markdown(&data);
        match std::fs::write(&filename, &md) {
            Ok(_) => println!("[完成] 已导出 Markdown 到 {}", filename),
            Err(e) => println!("[错误] 导出失败: {}", e),
        }
    }
}

/// 处理斜杠命令，返回 true 表示继续 REPL，false 表示退出
async fn handle_slash_command(cmd: &str, session: &mut ReplSession) -> bool {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let command = parts[0];
    let args = parts.get(1).copied().unwrap_or("");

    // 统一复用核心 SlashCommand 解析，确保 CLI 与 GUI 命令源一致
    if let Some((slash_cmd, slash_args)) = SlashCommand::parse(cmd) {
        match slash_cmd {
            SlashCommand::Clear => {
                session.messages.clear();
                session.total_prompt_tokens = 0;
                session.total_completion_tokens = 0;
                println!("对话历史已清空");
                return true;
            }
            SlashCommand::Save => {
                handle_save_session(session).await;
                return true;
            }
            SlashCommand::Export => {
                handle_export_session(session, &slash_args).await;
                return true;
            }
            _ => {}
        }
    }

    match command {
        "/plugin" => {
            handle_plugin_slash(args, session).await;
        }
        "/permissions" => {
            handle_permissions_slash(args, session).await;
        }
        "/memory" => {
            handle_memory_slash(args, session).await;
        }
        "/hooks" => {
            handle_hooks_slash(args, session).await;
        }
        "/mcp" => {
            handle_mcp_slash(args, session).await;
        }
        "/history" => {
            // 显示最近使用的命令历史
            let history_path = dirs::config_dir()
                .map(|d| d.join("sinocode").join("history"))
                .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/history"));
            let count = args.trim().parse::<usize>().unwrap_or(30);

            match std::fs::read_to_string(&history_path) {
                Ok(content) => {
                    let lines: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
                    let total = lines.len();
                    let start = total.saturating_sub(count);
                    println!(
                        "📋 命令历史记录 (共 {} 条，显示最近 {} 条):",
                        total,
                        total.min(count)
                    );
                    println!("{}", "─".repeat(60));
                    for (i, line) in lines.iter().enumerate().skip(start) {
                        println!("  {:>4}. {}", i + 1, line);
                    }
                    println!("{}", "─".repeat(60));
                }
                Err(_) => {
                    println!("ℹ️  暂无命令历史记录。");
                }
            }
        }
        "/help" | "/h" | "/?" => {
            if args.is_empty() {
                // 通用帮助
                println!();
                println!("SinoCode 交互命令:");
                println!("  /help [command]   显示此帮助信息，或指定命令的详细帮助");
                println!("  /history          显示最近使用的命令历史");
                println!("  /exit             退出 SinoCode");
                println!("  /quit             退出 SinoCode");
                println!("  /model <name>     切换模型");
                println!("  /models           列出所有可用模型");
                println!("  /mode <mode>      Agent 任务模式 (build/plan/compose/review/debug)");
                println!("  /plan             切换 Plan 模式（只读）");
                println!("  /approve          批准当前计划并执行");
                println!("  /reject           拒绝当前计划");
                println!("  /showplan         显示当前计划步骤");
                println!("  /compact          手动压缩上下文（LLM 摘要）");
                println!("  /resume [last|id] 会话内恢复历史会话");
                println!("  /ambient          后台自主循环模式");
                println!("  /recap            生成会话回顾摘要");
                println!("  /think            切换扩展思考模式");
                println!("  /think <level>    设置思考级别 (low/medium/high/xhigh)");
                println!("  /fast             快速模式（更快、更便宜）");
                println!("  /normal           标准模式（默认）");
                println!("  /high             高级模式（更强、更全面）");
                println!("  /ultra            超级模式（动态工作流、并行子代理）");
                println!("  /review [files]   代码审查（安全性/性能/可维护性/风格）");
                println!("  /simplify <files> 代码简化分析");
                println!("  /init             生成 SINOCODE.md 项目指令初稿");
                println!("  /status           显示当前状态");
                println!("  /rewind [n|last]  回滚到指定检查点（默认回滚上一个）");
                println!("  /undo             撤销最近一次写操作（细粒度）");
                println!("  /redo             重做最近一次被撤销的操作");
                println!("  /checkpoints      列出所有检查点");
                println!("  /sessions         列出所有已保存的会话");
                println!("  /preview <id>     预览指定会话（不加载完整历史）");
                println!("  /schedule <cron> <cmd>   添加定时任务（cron 表达式）");
                println!("  /loop <interval> <cmd>   添加循环任务");
                println!("  /tasks            列出所有定时任务");
                println!("  /style <style>    设置输出风格 (default/explanatory/learning/自定义)");
                println!("  /batch t1 | t2    并行执行多个任务（在独立 worktree 中）");
                println!("  /context          显示上下文使用情况");
                println!("  /cost [--all]     显示 Token 用量与成本（--all 跨会话汇总）");
                println!("  /tools-audit      审计工具 Token 成本");
                println!("  /agents           列出自定义 Agent");
                println!("  /agent <name> [args]   调用自定义 Agent");
                println!("  /plugin [list|install|uninstall|search|marketplace|enable|disable|update|info]  插件/技能管理");
                println!(
                    "  /permissions [list|mode|add|remove|clear]  权限规则与权限模式管理"
                );
                println!("  /memory [show|open|path]  记忆文件管理");
                println!("  /hooks [list|event <EventName>]  Hooks 配置查看");
                println!("  /mcp [list|add|remove]  MCP 服务器管理");
                println!();
                println!("  内置斜杠命令（来自 slash_commands.rs，与 GUI 自动补全一致）:");
                for (cmd, desc) in sinocode_core::slash_commands::list_commands() {
                    println!("  /{:<16} {}", cmd.name(), desc);
                }
                // 列出自定义命令
                if !session.custom_commands.is_empty() {
                    println!();
                    println!("  自定义命令:");
                    for cmd in &session.custom_commands {
                        let hint = cmd.argument_hint.as_deref().unwrap_or("");
                        let desc = if cmd.description.is_empty() {
                            cmd.prompt
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(50)
                                .collect::<String>()
                        } else {
                            cmd.description.clone()
                        };
                        println!("  /{} {:<16} {}", cmd.name, hint, desc);
                    }
                }
                println!();
                println!("💡 提示: 使用 /help <command> 查看特定命令的详细帮助");
            } else {
                // 特定命令的详细帮助
                let cmd_name = args.trim().strip_prefix('/').unwrap_or(args.trim());
                match cmd_name {
                    "help" | "h" => {
                        println!("📖 /help [command] - 显示帮助信息");
                        println!("  用法: /help [command]");
                        println!("  示例: /help model");
                        println!("         /help /review");
                        println!(
                            "  说明: 不指定参数时显示所有命令列表，指定命令时显示其详细用法。"
                        );
                    }
                    "exit" | "quit" | "q" => {
                        println!("📖 /exit - 退出 SinoCode");
                        println!("  别名: /quit, /q");
                        println!("  说明: 退出当前交互式会话。未保存的会话会自动保存。");
                    }
                    "model" => {
                        println!("📖 /model - 切换当前使用的 AI 模型");
                        println!("  用法: /model <模型名称>");
                        println!("  示例: /model deepseek-v4-flash");
                        println!("         /model minimax-m2.5");
                        println!("         /model qwen3.7-max");
                        println!("  说明: 切换模型后，后续对话将使用新模型。");
                        println!("  提示: 使用 /models 查看所有可用模型。");
                    }
                    "models" => {
                        println!("📖 /models - 列出所有可用的 AI 模型");
                        println!("  用法: /models");
                        println!("  说明: 按提供商分组显示所有可用的模型列表。");
                    }
                    "plan" => {
                        println!("📖 /plan - 切换 Plan 模式（只读模式）");
                        println!("  用法: /plan");
                        println!("  说明: Plan 模式下，Agent 不会修改任何文件，");
                        println!("        只进行探索和分析，生成计划步骤。");
                        println!("  相关: /approve, /reject, /showplan");
                    }
                    "approve" => {
                        println!("📖 /approve - 批准当前计划并执行");
                        println!("  用法: /approve");
                        println!("  说明: 批准 Plan 模式下生成的计划，");
                        println!("        按顺序执行所有计划步骤。");
                    }
                    "reject" => {
                        println!("📖 /reject - 拒绝当前计划");
                        println!("  用法: /reject");
                        println!("  说明: 拒绝 Plan 模式下生成的计划，清空所有步骤。");
                    }
                    "showplan" => {
                        println!("📖 /showplan - 显示当前计划步骤");
                        println!("  用法: /showplan");
                        println!("  说明: 显示 Plan 模式下记录的待审批计划步骤。");
                    }
                    "compact" => {
                        println!("📖 /compact - 手动压缩对话上下文");
                        println!("  用法: /compact");
                        println!("  说明: 当对话历史过长时，压缩早期消息以节省 Token。");
                        println!("        保留系统消息和最近 4 条消息。");
                    }
                    "recap" => {
                        println!("📖 /recap - 生成会话回顾摘要");
                        println!("  用法: /recap");
                        println!("  说明: 使用当前模型生成对话的回顾摘要，");
                        println!("        包括已完成的工作和未完成的任务。");
                    }
                    "think" => {
                        println!("📖 /think - 切换扩展思考模式");
                        println!("  用法: /think [level]");
                        println!("  示例: /think");
                        println!("         /think high");
                        println!("  级别: low, medium, high, xhigh");
                        println!("  说明: 扩展思考模式让模型在回答前进行深度思考，");
                        println!("        适用于复杂问题。级别越高，思考预算越多。");
                    }
                    "fast" => {
                        println!("📖 /fast - 快速模式");
                        println!("  用法: /fast");
                        println!("  说明: 切换到快速模式（更快、更便宜），");
                        println!("        适用于简单任务。对标 Claude Code 的 /fast。");
                    }
                    "normal" => {
                        println!("📖 /normal - 标准模式（默认）");
                        println!("  用法: /normal");
                        println!("  说明: 切换到标准模式，平衡速度和质量。");
                    }
                    "high" => {
                        println!("📖 /high - 高级模式");
                        println!("  用法: /high");
                        println!("  说明: 切换到高级模式（更强、更全面），");
                        println!("        适用于复杂任务。对标 Claude Code 的 /xhigh。");
                    }
                    "ultra" => {
                        println!("📖 /ultra - 超级模式");
                        println!("  用法: /ultra");
                        println!("  说明: 切换到超级模式，使用动态工作流和并行子代理，");
                        println!("        适用于最复杂的任务。对标 Claude Code 的 Ultra。");
                    }
                    "review" => {
                        println!("📖 /review - 代码审查");
                        println!("  用法: /review [files]");
                        println!("  示例: /review");
                        println!("         /review src/main.rs src/lib.rs");
                        println!("  说明: 对指定文件或整个项目进行多维度审查，");
                        println!("  维度: 安全性、性能、可维护性、代码风格。");
                    }
                    "simplify" => {
                        println!("📖 /simplify - 代码简化分析");
                        println!("  用法: /simplify <文件路径>");
                        println!("  示例: /simplify src/main.rs");
                        println!("  说明: 分析代码复杂性，提出简化建议。");
                    }
                    "init" => {
                        println!("📖 /init - 生成 SINOCODE.md 项目指令初稿");
                        println!("  用法: /init");
                        println!("  说明: 根据项目结构生成 SINOCODE.md 文件，");
                        println!("        包含项目概述、技术栈、编码规范等。");
                        println!("  提示: 使用 /init! 强制覆盖已存在的文件。");
                    }
                    "status" => {
                        println!("📖 /status - 显示当前会话状态");
                        println!("  用法: /status");
                        println!("  说明: 显示当前模型、提供商、对话统计、工具等状态信息。");
                    }
                    "rewind" => {
                        println!("📖 /rewind - 回滚到指定检查点");
                        println!("  用法: /rewind [n|last|checkpoint_id]");
                        println!("  示例: /rewind       ← 回滚上一步");
                        println!("         /rewind 3     ← 回滚 3 步");
                        println!("         /rewind last  ← 回滚上一步");
                        println!("  说明: 回滚到指定检查点，恢复文件和对话历史。");
                    }
                    "undo" => {
                        println!("📖 /undo - 撤销最近一次写操作");
                        println!("  用法: /undo");
                        println!("  说明: 撤销最近一次文件写操作，支持多步撤销。");
                    }
                    "redo" => {
                        println!("📖 /redo - 重做最近一次被撤销的操作");
                        println!("  用法: /redo");
                        println!("  说明: 重做最近一次被撤销的写操作。");
                    }
                    "checkpoints" => {
                        println!("📖 /checkpoints - 列出所有检查点");
                        println!("  用法: /checkpoints");
                        println!("  说明: 显示所有保存的检查点列表，包括时间、触发原因等。");
                    }
                    "sessions" => {
                        println!("📖 /sessions - 列出所有已保存的会话");
                        println!("  用法: /sessions [search <关键词>]");
                        println!("  示例: /sessions");
                        println!("         /sessions search bug fix");
                        println!("  说明: 列出所有已保存的会话，支持搜索。");
                    }
                    "preview" => {
                        println!("📖 /preview - 预览指定会话");
                        println!("  用法: /preview <会话ID>");
                        println!("  示例: /preview abc12345");
                        println!("  说明: 预览指定会话的详细信息，不加载完整历史。");
                        println!("  提示: 使用 /sessions 查看所有会话及其 ID。");
                    }
                    "schedule" => {
                        println!("📖 /schedule - 添加定时任务");
                        println!("  用法: /schedule <cron表达式> <命令>");
                        println!("  示例: /schedule '0 9 * * 1-5' /review");
                        println!("  说明: 添加按 cron 表达式定时执行的命令。");
                    }
                    "loop" => {
                        println!("📖 /loop - 添加循环任务");
                        println!("  用法: /loop <间隔> <命令>");
                        println!("  示例: /loop 5m /review");
                        println!("         /loop 1h /status");
                        println!("  间隔: s(秒) m(分) h(时) d(天)");
                        println!("  说明: 添加按固定间隔循环执行的命令。");
                    }
                    "tasks" => {
                        println!("📖 /tasks - 列出所有定时任务");
                        println!("  用法: /tasks");
                        println!("  说明: 显示所有已配置的定时任务和循环任务。");
                    }
                    "style" => {
                        println!("📖 /style - 设置输出风格");
                        println!("  用法: /style <风格>");
                        println!("  示例: /style explanatory");
                        println!("         /style learning");
                        println!("  风格: default, explanatory, learning, <自定义指令>");
                        println!("  说明: 设置模型输出的风格偏好。");
                    }
                    "batch" => {
                        println!("📖 /batch - 并行执行多个任务");
                        println!("  用法: /batch task1 | task2 | task3");
                        println!("  示例: /batch add tests for utils | add tests for api");
                        println!("  说明: 在独立的 git worktree 中并行执行多个任务。");
                    }
                    "context" => {
                        println!("📖 /context - 显示上下文使用情况");
                        println!("  用法: /context");
                        println!("  说明: 显示当前对话的消息数、Token 使用量等信息。");
                    }
                    "cost" => {
                        println!("📖 /cost - 显示 Token 用量与成本估算");
                        println!("  用法: /cost [--all]");
                        println!("  示例: /cost");
                        println!("         /cost --all");
                        println!("  说明: --all 参数跨会话聚合显示历史总用量和成本。");
                    }
                    "tools-audit" => {
                        println!("📖 /tools-audit - 审计工具 Token 成本");
                        println!("  用法: /tools-audit");
                        println!("  说明: 按工具名聚合显示调用次数与 Token 消耗。");
                    }
                    "agents" => {
                        println!("📖 /agents - 列出自定义 Agent");
                        println!("  用法: /agents");
                        println!("  说明: 显示所有已加载的自定义 Agent 配置。");
                        println!("  提示: 在 .sinocode/agents/ 目录下创建 .md 文件定义 Agent。");
                    }
                    "agent" => {
                        println!("📖 /agent - 调用自定义 Agent");
                        println!("  用法: /agent <名称> [参数]");
                        println!("  示例: /agent architect design a new API");
                        println!("  说明: 调用指定名称的自定义 Agent 执行任务。");
                        println!("  提示: 使用 /agents 查看可用 Agent。");
                    }
                    "plugin" => {
                        println!("📖 /plugin - 插件/技能管理");
                        println!("  用法: /plugin <子命令> [参数]");
                        println!("  子命令:");
                        println!("    list                     列出已安装插件/技能");
                        println!("    install <name> [--git|--path] [--scope X]  安装");
                        println!("    uninstall <name>         卸载");
                        println!("    search <query>           搜索市场");
                        println!("    marketplace add/list/remove/update  市场管理");
                        println!("    enable <name>            启用插件");
                        println!("    disable <name>           禁用插件");
                        println!("    update [name]            更新插件");
                        println!("    info <name>              显示插件信息");
                    }
                    "permissions" => {
                        println!("📖 /permissions - 权限规则管理");
                        println!("  用法: /permissions <子命令> [参数]");
                        println!("  子命令:");
                        println!("    list               显示所有规则");
                        println!("    add allow|deny|ask <rule>  添加规则");
                        println!("    remove allow|deny|ask <rule>  移除规则");
                        println!("    clear [allow|deny|ask]  清空规则列表");
                        println!("  示例: /permissions add allow Bash(git status)");
                    }
                    "memory" => {
                        println!("📖 /memory - 记忆文件管理");
                        println!("  用法: /memory <子命令>");
                        println!("  子命令:");
                        println!("    show       显示已加载的记忆文件（默认）");
                        println!("    open       用编辑器打开项目记忆文件");
                        println!("    path       仅打印记忆文件路径");
                    }
                    "hooks" => {
                        println!("📖 /hooks - Hooks 配置查看");
                        println!("  用法: /hooks [list|event <EventName>]");
                        println!("  示例: /hooks");
                        println!("         /hooks event PreToolUse");
                        println!("  说明: 查看当前项目配置的 Hooks 触发器和事件。");
                    }
                    "mcp" => {
                        println!("📖 /mcp - MCP 服务器管理");
                        println!("  用法: /mcp <子命令> [参数]");
                        println!("  子命令:");
                        println!("    list                   列出已加载 MCP 服务器（默认）");
                        println!("    add <name> <command> [args...]  添加 MCP 服务器");
                        println!("    remove <name>          移除 MCP 服务器");
                        println!("  说明: 对标 Claude Code 的 MCP 服务器管理。");
                        println!("  配置文件: .mcp.json 或 .sinocode/mcp.json");
                    }
                    "history" => {
                        println!("📖 /history - 显示最近使用的命令历史");
                        println!("  用法: /history [n]");
                        println!("  示例: /history");
                        println!("         /history 20");
                        println!("  说明: 显示最近使用的命令历史记录。");
                    }
                    "diff" => {
                        println!("📖 /diff - 显示 Git 变更");
                        println!("  用法: /diff");
                        println!("  说明: 显示当前工作区的 Git 变更统计和完整 diff。");
                    }
                    "changes" => {
                        println!("📖 /changes - 显示当前会话修改的文件");
                        println!("  用法: /changes");
                        println!("  说明: 显示当前会话中修改的文件列表。");
                    }
                    "test" | "testfix" => {
                        println!("📖 /test - 测试驱动修复循环");
                        println!("  用法: /test [max_iterations]");
                        println!("  示例: /test");
                        println!("         /test 5");
                        println!("  说明: 运行测试，若失败则自动修复并重试，");
                        println!("        直到测试通过或达到最大迭代次数。");
                        println!("  默认迭代次数: 3，范围: 1-10");
                    }
                    "clear" => {
                        println!("📖 /clear - 清空对话历史");
                        println!("  用法: /clear");
                        println!("  说明: 清空当前对话历史，重置 Token 统计。");
                    }
                    "save" => {
                        println!("📖 /save - 保存当前会话");
                        println!("  用法: /save");
                        println!("  说明: 手动保存当前会话到持久化存储。");
                    }
                    "export" => {
                        println!("📖 /export - 导出当前会话");
                        println!("  用法: /export [--json] [file]");
                        println!("  示例: /export");
                        println!("         /export --json session.json");
                        println!("  说明: 导出当前会话为 Markdown 或 JSON 格式。");
                    }
                    _ => {
                        // 检查是否为自定义命令
                        if let Some(custom) =
                            session.custom_commands.iter().find(|c| c.name == cmd_name)
                        {
                            println!("📖 /{} - 自定义命令", custom.name);
                            if !custom.description.is_empty() {
                                println!("  描述: {}", custom.description);
                            }
                            if let Some(hint) = &custom.argument_hint {
                                println!("  参数: {}", hint);
                            }
                            if let Some(model) = &custom.model {
                                println!("  模型: {}", model);
                            }
                            println!("  提示内容: {}", truncate_str(&custom.prompt, 200));
                        } else {
                            println!("未知命令: /{}", cmd_name);
                            println!("使用 /help 查看所有可用命令。");
                        }
                    }
                }
            }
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
                println!("示例: /model deepseek-v4-flash, /model minimax-m2.5, /model qwen3.7-max");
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
        // v1.0.442：会话内管理 provider。与子命令 `sinocode provider ...` 同源，
        // 但这里针对「正在对话中想换个 provider」的场景。
        "/provider" => {
            // 本函数返回 bool（是否继续会话）而非 Result，故按打印错误处理
            if let Err(e) = provider_cmd::handle_slash(args).await {
                println!("[错误] {}", e);
            }
        }
        "/plan" => {
            session.toggle_plan_mode();
        }
        "/approve" => {
            if let Err(e) = session.approve_plan().await {
                println!("[错误] 批准计划失败: {}", e);
            }
        }
        "/reject" => {
            session.reject_plan();
        }
        "/showplan" => {
            session.show_plan();
        }
        "/compact" => {
            // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，优先走 core 的 LLM 摘要压缩
            // （ContextManager::compact_conversation_direct）；provider 不可用或压缩失败时
            // 降级为本地裁剪。此前 CLI 的 /compact 只做「保留 system + 最近 4 条」的
            // 粗暴裁剪，早期上下文信息全部丢失（GUI 用的是 LLM 摘要）。
            let running = session.agent_running.load(std::sync::atomic::Ordering::Relaxed);
            if running {
                println!("Agent 正在运行，请等待任务完成或按 Ctrl+C 中断后再压缩");
            } else if session.messages.len() <= 6 {
                println!(
                    "对话历史较短 ({} 条消息)，无需压缩",
                    session.messages.len()
                );
            } else {
                let provider = session
                    .router
                    .resolve_agent_provider_name()
                    .and_then(|n| session.router.get_provider(&n));
                match provider {
                    Some(p) => {
                        println!("正在用模型摘要压缩上下文（会调用一次 LLM）...");
                        let before_count = session.messages.len();
                        let mut msgs = std::mem::take(&mut session.messages);
                        match sinocode_core::context::ContextManager::compact_conversation_direct(
                            &mut msgs,
                            p.as_ref(),
                            "",
                        )
                        .await
                        {
                            Ok(_) => {
                                session.messages = msgs;
                                if let Some(ref mut al) = session.agent_loop {
                                    al.set_messages(session.messages.clone());
                                }
                                println!(
                                    "✓ 上下文已压缩（LLM 摘要）：{} 条 → {} 条",
                                    before_count,
                                    session.messages.len()
                                );
                            }
                            Err(e) => {
                                session.messages = msgs; // 还原，避免丢历史
                                println!("LLM 摘要压缩失败: {}，降级为本地裁剪", e);
                                session.compact_context();
                            }
                        }
                    }
                    None => {
                        println!("未配置模型提供商，降级为本地裁剪压缩");
                        session.compact_context();
                    }
                }
            }
        }
        "/ambient" => {
            let sub_cmd = if args.is_empty() {
                "help"
            } else {
                args.split_whitespace().next().unwrap_or("help")
            };
            match sub_cmd {
                "start" | "s" => {
                    // 默认配置：每 300 秒（5 分钟）循环一次，最多 10 次
                    let objective = if args.is_empty() {
                        "继续当前任务".to_string()
                    } else {
                        args.to_string()
                    };
                    let session_id = session
                        .session_id
                        .clone()
                        .unwrap_or_else(|| "ambient_default".to_string());
                    let config = AmbientConfig {
                        session_id: format!("{}_ambient", session_id),
                        objective,
                        schedule: AmbientSchedule::Fixed { interval_secs: 300 },
                        safety: AmbientSafetyLimits::default(),
                        started_at: chrono::Utc::now(),
                        tags: vec!["interactive".to_string()],
                    };
                    if start_ambient(config) {
                        println!("✅ Ambient 模式已启动（5 分钟/次，最多 10 轮）");
                        println!("💡 使用 /ambient stop 停止，/ambient status 查看状态");
                    } else {
                        println!("❌ Ambient 模式启动失败（可能已有同名会话）");
                    }
                }
                "stop" | "exit" => {
                    let session_id = session
                        .session_id
                        .clone()
                        .unwrap_or_else(|| "ambient_default".to_string());
                    if stop_ambient(&format!("{}_ambient", session_id)) {
                        println!("🛑 Ambient 模式已停止");
                    } else {
                        println!("⚠️ 未找到正在运行的 Ambient 会话");
                    }
                }
                "status" | "list" => {
                    let sessions = list_active_sessions();
                    if sessions.is_empty() {
                        println!("📭 当前没有活跃的 Ambient 会话");
                    } else {
                        println!("📊 活跃的 Ambient 会话:");
                        for sid in &sessions {
                            if let Some(report) = status_report(sid) {
                                println!("  {}", report);
                            }
                        }
                    }
                }
                _ => {
                    println!("Ambient 模式 - 后台自主循环");
                    println!("  /ambient start [objective]  - 启动后台自主循环");
                    println!("  /ambient stop               - 停止后台循环");
                    println!("  /ambient status             - 查看活跃会话");
                    println!();
                    println!("示例:");
                    println!("  /ambient start 等待构建完成");
                    println!("  /ambient start 监控日志变化");
                }
            }
        }
        "/recap" => {
            if let Err(e) = session.execute_recap().await {
                println!("[错误] 生成会话回顾失败: {}", e);
            }
        }
        "/think" => {
            if args.is_empty() {
                session.toggle_thinking();
            } else {
                session.set_effort_level(args);
            }
        }
        "/status" | "/progress" => {
            session.show_status();
        }
        "/rewind" => {
            let target = if args.is_empty() { "last" } else { args };
            if let Err(e) = session.rewind_checkpoint(target).await {
                println!("[错误] 回滚失败: {}", e);
            }
        }
        "/undo" => match session.executor.undo_last().await {
            Ok(desc) => {
                println!("[撤销] {}", desc);
            }
            Err(e) => {
                println!("[错误] 撤销失败: {}", e);
            }
        },
        "/redo" => {
            // C1: 重做最近一次被撤销的写操作
            match session.executor.redo_last().await {
                Ok(desc) => {
                    println!("[重做] {}", desc);
                }
                Err(e) => {
                    println!("[错误] 重做失败: {}", e);
                }
            }
        }
        "/test" | "/testfix" => {
            // D4: 测试驱动修复循环（运行测试→失败→修复→重试）
            if let Err(e) = session.execute_test_fix(args).await {
                println!("[错误] 测试修复循环失败: {}", e);
            }
        }
        "/checkpoints" => {
            session.list_checkpoints();
        }
        // R-FIX-2026-10-12（CLI 补齐）：会话内恢复历史会话——崩溃恢复提示文案
        // 一直引导用户「使用 /resume {id}」，但该命令此前并不存在（只能退出后
        // 加 --resume 重启）。语义与启动期 --resume 一致：/resume last 或 /resume <id>
        "/resume" => {
            let target = args.trim();
            if target.is_empty() {
                println!("用法: /resume last 或 /resume <会话ID>（/sessions 可列出全部）");
            } else {
                match SessionStore::default_path() {
                    Ok(store) => {
                        let session_id = if target == "last" {
                            let last_file = dirs::config_dir()
                                .map(|d| d.join("sinocode").join("last_session"))
                                .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/last_session"));
                            match std::fs::read_to_string(&last_file) {
                                Ok(id) if !id.trim().is_empty() => id.trim().to_string(),
                                _ => {
                                    println!("[警告] 未找到最近会话记录");
                                    String::new()
                                }
                            }
                        } else {
                            target.to_string()
                        };
                        if !session_id.is_empty() {
                            match store.load(&session_id).await {
                                Ok(data) => {
                                    session.messages = data.messages;
                                    session.session_id = Some(session_id.clone());
                                    sinocode_core::process_title::set_client_session_title(&session_id);
                                    // 重建引擎并回灌历史（复用 rebuild 的子代理重注入/审批通道重连）
                                    session.rebuild_agent_loop();
                                    if let Some(ref mut al) = session.agent_loop {
                                        al.set_messages(session.messages.clone());
                                    }
                                    match &data.title {
                                        Some(t) => println!(
                                            "📂 已恢复会话: {} (ID: {}, {} 条消息)",
                                            t,
                                            session_id,
                                            session.messages.len()
                                        ),
                                        None => println!(
                                            "📂 已恢复会话 (ID: {}, {} 条消息)",
                                            session_id,
                                            session.messages.len()
                                        ),
                                    }
                                }
                                Err(e) => {
                                    println!("恢复会话失败 (ID: {}): {}", session_id, e);
                                    println!("使用 /sessions 查看可用会话");
                                }
                            }
                        }
                    }
                    Err(e) => println!("[警告] 无法初始化会话存储: {}", e),
                }
            }
        }
        "/sessions" => {
            match SessionStore::default_path() {
                Ok(store) => {
                    // 支持 /sessions search <keyword> 子命令
                    if let Some(query) = args.strip_prefix("search ") {
                        let query = query.trim();
                        if query.is_empty() {
                            println!("用法: /sessions search <关键词>");
                            println!("搜索范围: 会话标题、ID、模型名（大小写不敏感）");
                            return true;
                        }
                        match store.search(query).await {
                            Ok(sessions) if sessions.is_empty() => {
                                println!("🔍 未找到匹配 '{}' 的会话", query);
                            }
                            Ok(sessions) => {
                                println!("🔍 搜索 '{}' 匹配 {} 个会话:", query, sessions.len());
                                println!("{}", "─".repeat(80));
                                for (i, meta) in sessions.iter().enumerate() {
                                    let title = meta.title.as_deref().unwrap_or("(未命名)");
                                    let time = meta.updated_at.format("%Y-%m-%d %H:%M");
                                    let preview_id = if meta.id.len() > 8 {
                                        &meta.id[..8]
                                    } else {
                                        &meta.id
                                    };
                                    println!(
                                        "  {:>3}. [{}] {} ({} 条消息, {:?}) {}",
                                        i + 1,
                                        preview_id,
                                        truncate_str(title, 40),
                                        meta.message_count,
                                        meta.status,
                                        time
                                    );
                                }
                                println!("{}", "─".repeat(80));
                                println!("💡 使用 /preview <id> 查看会话详情");
                            }
                            Err(e) => println!("[错误] 搜索会话失败: {}", e),
                        }
                    } else {
                        match store.list().await {
                            Ok(sessions) if sessions.is_empty() => {
                                println!("📭 暂无已保存的会话");
                            }
                            Ok(sessions) => {
                                println!("📂 已保存的会话 (共 {} 个):", sessions.len());
                                println!("{}", "─".repeat(80));
                                for (i, meta) in sessions.iter().enumerate() {
                                    let title = meta.title.as_deref().unwrap_or("(未命名)");
                                    let time = meta.updated_at.format("%Y-%m-%d %H:%M");
                                    let preview_id = if meta.id.len() > 8 {
                                        &meta.id[..8]
                                    } else {
                                        &meta.id
                                    };
                                    println!(
                                        "  {:>3}. [{}] {} ({} 条消息, {:?}) {}",
                                        i + 1,
                                        preview_id,
                                        truncate_str(title, 40),
                                        meta.message_count,
                                        meta.status,
                                        time
                                    );
                                }
                                println!("{}", "─".repeat(80));
                                println!("💡 使用 /preview <id> 查看会话详情");
                                println!("💡 使用 /sessions search <关键词> 搜索会话");
                            }
                            Err(e) => println!("[错误] 列出会话失败: {}", e),
                        }
                    }
                }
                Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
            }
        }
        "/preview" => {
            if args.is_empty() {
                println!("用法: /preview <会话ID>");
                println!("提示: 使用 /sessions 查看所有会话及其 ID 前缀");
            } else {
                match SessionStore::default_path() {
                    Ok(store) => {
                        // 支持用 ID 前缀匹配
                        let target_id = args.trim();
                        let session_id = match store.list().await {
                            Ok(list) => {
                                // 先尝试精确匹配
                                if list.iter().any(|m| m.id == target_id) {
                                    Some(target_id.to_string())
                                } else {
                                    // 尝试前缀匹配
                                    let matches: Vec<_> = list
                                        .iter()
                                        .filter(|m| m.id.starts_with(target_id))
                                        .collect();
                                    match matches.len() {
                                        0 => None,
                                        1 => Some(matches[0].id.clone()),
                                        _ => {
                                            println!("⚠️ ID 前缀 '{}' 匹配到多个会话:", target_id);
                                            for m in matches {
                                                println!(
                                                    "  - {} {}",
                                                    m.id,
                                                    m.title.as_deref().unwrap_or("(未命名)")
                                                );
                                            }
                                            None
                                        }
                                    }
                                }
                            }
                            Err(_) => None,
                        };

                        match session_id {
                            Some(id) => {
                                match store.load(&id).await {
                                    Ok(data) => {
                                        println!("{}", "═".repeat(80));
                                        println!("📋 会话预览");
                                        println!("{}", "═".repeat(80));
                                        println!("  ID:         {}", data.id);
                                        println!(
                                            "  标题:       {}",
                                            data.title.as_deref().unwrap_or("(未命名)")
                                        );
                                        println!(
                                            "  创建时间:   {}",
                                            data.created_at.format("%Y-%m-%d %H:%M:%S UTC")
                                        );
                                        println!(
                                            "  更新时间:   {}",
                                            data.updated_at.format("%Y-%m-%d %H:%M:%S UTC")
                                        );
                                        println!("  状态:       {:?}", data.status);
                                        println!("  消息数:     {}", data.messages.len());
                                        if let Some(parent) = &data.parent_session_id {
                                            println!("  父会话:     {}", parent);
                                        }
                                        println!("{}", "─".repeat(80));

                                        // 显示前 3 条消息预览
                                        let preview_count = data.messages.len().min(3);
                                        if preview_count > 0 {
                                            println!("  前 {} 条消息预览:", preview_count);
                                            for msg in data.messages.iter().take(preview_count) {
                                                let (icon, label) = match msg.role.as_str() {
                                                    "system" => ("⚙️", "System"),
                                                    "user" => ("👤", "User"),
                                                    "assistant" => ("🤖", "Assistant"),
                                                    "tool" => ("🔧", "Tool"),
                                                    other => ("❓", other),
                                                };
                                                let content = msg.content.as_text();
                                                let preview = truncate_str(&content, 100);
                                                println!("    {} {}: {}", icon, label, preview);
                                            }
                                            if data.messages.len() > 3 {
                                                println!(
                                                    "    ... 还有 {} 条消息",
                                                    data.messages.len() - 3
                                                );
                                            }
                                        }
                                        println!("{}", "═".repeat(80));
                                        println!("💡 使用 /load <id> 加载完整会话（如已实现）");
                                    }
                                    Err(e) => println!("[错误] 加载会话失败: {}", e),
                                }
                            }
                            None => println!("[错误] 未找到匹配的会话: {}", target_id),
                        }
                    }
                    Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
                }
            }
        }
        "/review" => {
            if let Err(e) = session.execute_review(args).await {
                println!("[错误] 代码审查失败: {}", e);
            }
        }
        "/diff" => {
            // 显示所有未提交的 Git 变更
            let mut cmd = tokio::process::Command::new("git");
            cmd.arg("diff")
                .arg("--stat")
                .current_dir(&session.project_dir);
            #[cfg(target_os = "windows")]
            {
                cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            let output = cmd.output().await;
            match output {
                Ok(o) if o.status.success() => {
                    let stat = String::from_utf8_lossy(&o.stdout);
                    if stat.trim().is_empty() {
                        println!("✅ 没有未提交的变更");
                    } else {
                        println!("📊 变更统计:\n{}", stat);
                        // 显示完整 diff
                        let mut cmd2 = tokio::process::Command::new("git");
                        cmd2.arg("diff").current_dir(&session.project_dir);
                        #[cfg(target_os = "windows")]
                        {
                            cmd2.creation_flags(0x08000000);
                        }
                        let full_diff = cmd2.output().await;
                        if let Ok(d) = full_diff {
                            let diff_text = String::from_utf8_lossy(&d.stdout);
                            if !diff_text.trim().is_empty() {
                                println!("\n{}", diff_text);
                            }
                        }
                    }
                }
                Ok(o) => {
                    let err = String::from_utf8_lossy(&o.stderr);
                    println!("[错误] git diff 失败: {}", err);
                }
                Err(e) => {
                    println!("[错误] 无法执行 git: {}", e);
                }
            }
        }
        "/changes" => {
            // 显示当前会话修改的文件列表
            let mut cmd = tokio::process::Command::new("git");
            cmd.args(["status", "--short"])
                .current_dir(&session.project_dir);
            #[cfg(target_os = "windows")]
            {
                cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            let output = cmd.output().await;
            match output {
                Ok(o) if o.status.success() => {
                    let status = String::from_utf8_lossy(&o.stdout);
                    if status.trim().is_empty() {
                        println!("✅ 工作区干净，没有未提交的变更");
                    } else {
                        println!("📂 已变更的文件:\n{}", status);
                        let modified_count = status.lines().filter(|l| !l.is_empty()).count();
                        println!("\n共 {} 个文件已变更", modified_count);
                    }
                }
                Ok(o) => {
                    let err = String::from_utf8_lossy(&o.stderr);
                    println!("[错误] git status 失败: {}", err);
                }
                Err(e) => {
                    println!("[错误] 无法执行 git: {}", e);
                }
            }
        }
        "/context" => {
            // 显示上下文使用情况
            let total_tokens = session.total_prompt_tokens + session.total_completion_tokens;
            println!("┌─ 上下文使用情况 ─────────────────────┐");
            println!("│ 对话消息数: {:<24} │", session.messages.len());
            println!("│ 累计输入 Token: {:<22} │", session.total_prompt_tokens);
            println!(
                "│ 累计输出 Token: {:<22} │",
                session.total_completion_tokens
            );
            println!("│ 总 Token: {:<27} │", total_tokens);
            println!("│ 当前模型: {:<25} │", session.current_model);
            println!(
                "│ Plan Mode: {:<25} │",
                if session.plan_mode { "是" } else { "否" }
            );
            println!("│ 工具数量: {:<26} │", session.tools.len());
            println!("└──────────────────────────────────────┘");
            if total_tokens > 100_000 {
                println!("💡 提示: 上下文较大，建议使用 /compact 压缩");
            }
        }
        "/cost" => {
            // /cost          显示当前会话用量
            // /cost --all    跨会话聚合显示历史总用量
            if args.trim() == "--all" {
                // 跨会话聚合
                match sinocode_core::session_store::SessionStore::default_path() {
                    Ok(store) => match store.aggregate_costs().await {
                        Ok(agg) => {
                            println!("┌─ 跨会话费用汇总（{} 个会话）────────┐", agg.session_count);
                            println!("│                                      │");
                            println!(
                                "│ 累计输入 Token:  {:>10}            │",
                                agg.total_input_tokens
                            );
                            println!(
                                "│ 累计输出 Token:  {:>10}            │",
                                agg.total_output_tokens
                            );
                            println!(
                                "│ 累计总 Token:    {:>10}            │",
                                agg.total_input_tokens + agg.total_output_tokens
                            );
                            println!("│                                      │");
                            println!("│ 累计成本:        ${:.6}            │", agg.total_cost_usd);
                            println!(
                                "│ 平均每会话:      ${:.6}            │",
                                agg.total_cost_usd / agg.session_count.max(1) as f64
                            );
                            println!("└──────────────────────────────────────┘");
                        }
                        Err(e) => println!("[错误] 聚合费用失败: {}", e),
                    },
                    Err(e) => println!("[错误] 无法定位会话存储目录: {}", e),
                }
            } else {
                // 显示当前会话 Token 用量与成本估算
                let prompt_tokens = session.total_prompt_tokens;
                let completion_tokens = session.total_completion_tokens;
                let total_tokens = prompt_tokens + completion_tokens;

                // 简单的成本估算（基于常见模型定价）
                let (input_rate, output_rate) = match session.current_model.to_lowercase().as_str()
                {
                    m if m.contains("gpt-4o") => (2.5, 10.0), // $/M tokens
                    m if m.contains("gpt-4") => (30.0, 60.0),
                    m if m.contains("claude-sonnet") => (3.0, 15.0),
                    m if m.contains("claude-opus") => (15.0, 75.0),
                    m if m.contains("claude-haiku") => (0.25, 1.25),
                    m if m.contains("deepseek") => (0.14, 0.28),
                    m if m.contains("qwen") => (0.5, 1.5),
                    _ => (3.0, 15.0), // 默认按 Sonnet 价格
                };

                let input_cost = (prompt_tokens as f64 / 1_000_000.0) * input_rate;
                let output_cost = (completion_tokens as f64 / 1_000_000.0) * output_rate;
                let total_cost = input_cost + output_cost;

                println!("┌─ Token 用量与成本（当前会话）──────┐");
                println!("│ 模型: {:<30} │", session.current_model);
                println!("│                                      │");
                println!(
                    "│ 输入 Token:  {:>10} (${:.6})      │",
                    prompt_tokens, input_cost
                );
                println!(
                    "│ 输出 Token:  {:>10} (${:.6})      │",
                    completion_tokens, output_cost
                );
                println!("│ 总 Token:    {:>10}                │", total_tokens);
                println!("│                                      │");
                println!("│ 总成本:      ${:.6}                │", total_cost);
                println!("│ 输入价格:    ${:.2}/M tokens       │", input_rate);
                println!("│ 输出价格:    ${:.2}/M tokens       │", output_rate);
                println!("│                                      │");
                println!("│ 提示: /cost --all 查看跨会话汇总    │");
                println!("└──────────────────────────────────────┘");
            }
        }
        "/tools-audit" => {
            // E3: 工具 Token 成本审计
            if let Some(ref al) = session.agent_loop {
                let stats = al.per_tool_token_stats();
                if stats.is_empty() {
                    println!("[信息] 当前会话尚未执行任何工具调用。");
                } else {
                    let total_calls: u64 = stats.iter().map(|s| s.call_count).sum();
                    let total_input: u64 = stats.iter().map(|s| s.input_tokens).sum();
                    let total_output: u64 = stats.iter().map(|s| s.output_tokens).sum();
                    let total_tokens = total_input + total_output;
                    let total_truncated: u64 = stats.iter().map(|s| s.truncated_count).sum();

                    println!(
                        "┌─ 工具 Token 成本审计（{} 个工具，{} 次调用）──────┐",
                        stats.len(),
                        total_calls
                    );
                    println!(
                        "│{:>20} │{:>6} │{:>10} │{:>10} │{:>10} │{:>8}│",
                        "工具", "调用", "输入T", "输出T", "总T", "截断"
                    );
                    println!(
                        "│{:─>20}─┼{:─>6}─┼{:─>10}─┼{:─>10}─┼{:─>10}─┼{:─>8}│",
                        "", "", "", "", "", ""
                    );
                    for s in &stats {
                        println!(
                            "│{:>20} │{:>6} │{:>10} │{:>10} │{:>10} │{:>8}│",
                            s.tool_name,
                            s.call_count,
                            s.input_tokens,
                            s.output_tokens,
                            s.total_tokens(),
                            s.truncated_count
                        );
                    }
                    println!(
                        "│{:─>20}─┼{:─>6}─┼{:─>10}─┼{:─>10}─┼{:─>10}─┼{:─>8}│",
                        "", "", "", "", "", ""
                    );
                    println!(
                        "│{:>20} │{:>6} │{:>10} │{:>10} │{:>10} │{:>8}│",
                        "合计",
                        total_calls,
                        total_input,
                        total_output,
                        total_tokens,
                        total_truncated
                    );
                    println!("└──────────────────────────────────────────────────────────────────────────────┘");
                    if total_truncated > 0 {
                        println!("[提示] {} 次工具结果被截断，考虑优化工具参数或分批处理以减少 token 浪费。", total_truncated);
                    }
                    // 高成本工具警告
                    if let Some(top) = stats.first() {
                        let avg = top.avg_tokens_per_call();
                        if avg > 2000.0 {
                            println!("[警告] 工具 '{}' 平均每次调用消耗 {:.0} tokens，建议评估是否可优化。", top.tool_name, avg);
                        }
                    }
                }
            } else {
                println!("[错误] AgentLoop 未创建，无法获取工具审计数据。");
            }
        }
        "/init" => {
            // 生成 SINOCODE.md 初稿
            let project_root =
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            match sinocode_core::generate_init_instructions(&project_root) {
                Ok(content) => {
                    let target = project_root.join("SINOCODE.md");
                    if target.exists() {
                        println!("[警告] SINOCODE.md 已存在。使用 /init! 覆盖。");
                    } else {
                        match std::fs::write(&target, &content) {
                            Ok(_) => {
                                println!("[完成] 已生成 {}", target.display());
                                println!("请根据项目实际情况修改内容。");
                            }
                            Err(e) => println!("[错误] 写入失败: {}", e),
                        }
                    }
                }
                Err(e) => println!("[错误] 生成失败: {}", e),
            }
        }
        "/init!" => {
            // 强制覆盖生成 SINOCODE.md
            let project_root =
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            match sinocode_core::generate_init_instructions(&project_root) {
                Ok(content) => {
                    let target = project_root.join("SINOCODE.md");
                    match std::fs::write(&target, &content) {
                        Ok(_) => {
                            println!("[完成] 已覆盖生成 {}", target.display());
                        }
                        Err(e) => println!("[错误] 写入失败: {}", e),
                    }
                }
                Err(e) => println!("[错误] 生成失败: {}", e),
            }
        }
        "/simplify" => {
            if let Err(e) = session.execute_simplify(args).await {
                println!("[错误] 代码简化分析失败: {}", e);
            }
        }
        "/schedule" => {
            // 格式: /schedule "0 9 * * 1-5" /review
            let rest = args.trim();
            if rest.is_empty() {
                println!("用法: /schedule <cron表达式> <命令>");
                println!("示例: /schedule \"0 9 * * 1-5\" /review");
                println!("      /schedule \"*/5 * * * *\" /review");
            } else {
                // 尝试解析带引号的 cron 表达式
                let (expression, command) = if let Some(rest) = rest.strip_prefix('"') {
                    // 带引号的 cron 表达式
                    if let Some(end_quote) = rest.find('"') {
                        let expr = &rest[..end_quote];
                        let cmd = rest[end_quote + 1..].trim();
                        (expr.to_string(), cmd.to_string())
                    } else {
                        println!("[错误] cron 表达式缺少闭合引号");
                        return true;
                    }
                } else {
                    // 不带引号：第一个空格前是 cron 表达式
                    let parts: Vec<&str> = rest.splitn(2, ' ').collect();
                    if parts.len() < 2 {
                        println!("用法: /schedule <cron表达式> <命令>");
                        println!("示例: /schedule \"0 9 * * 1-5\" /review");
                        return true;
                    }
                    (parts[0].to_string(), parts[1].to_string())
                };

                if command.is_empty() {
                    println!("[错误] 必须指定要执行的命令");
                    return true;
                }

                match session
                    .scheduler
                    .add_cron_task(command.clone(), &expression, command, None)
                {
                    Ok(id) => println!("已添加定时任务 (ID: {}, cron: {})", id, expression),
                    Err(e) => println!("添加定时任务失败: {}", e),
                }
            }
        }
        "/loop" => {
            // 格式: /loop 5m /review
            let rest = args.trim();
            if rest.is_empty() {
                println!("用法: /loop <间隔> <命令>");
                println!("示例: /loop 5m /review");
                println!("      /loop 1h /status");
                println!("间隔单位: s(秒) m(分) h(时) d(天)");
            } else {
                let parts: Vec<&str> = rest.splitn(2, ' ').collect();
                if parts.len() < 2 {
                    println!("用法: /loop <间隔> <命令>");
                    println!("示例: /loop 5m /review");
                    return true;
                }
                let interval = parts[0];
                let command = parts[1].to_string();
                match session
                    .scheduler
                    .add_interval_task(command.clone(), interval, command, None)
                {
                    Ok(id) => println!("已添加循环任务 (ID: {}, 间隔: {})", id, interval),
                    Err(e) => println!("添加循环任务失败: {}", e),
                }
            }
        }
        "/tasks" => {
            let tasks = session.scheduler.list_tasks();
            if tasks.is_empty() {
                println!("没有定时任务");
            } else {
                println!("定时任务列表 (共 {} 个):", tasks.len());
                println!("{}", "─".repeat(80));
                for task in tasks {
                    let status = if task.enabled { "启用" } else { "禁用" };
                    let schedule_desc = match &task.schedule {
                        sinocode_core::scheduler::ScheduleMode::Cron { expression } => {
                            format!("cron: {}", expression)
                        }
                        sinocode_core::scheduler::ScheduleMode::Interval {
                            seconds: _,
                            description,
                        } => format!("间隔: {}", description),
                        sinocode_core::scheduler::ScheduleMode::Once { delay_seconds } => {
                            format!("延迟: {}s", delay_seconds)
                        }
                    };
                    println!(
                        "[{}] {} - {} ({})",
                        task.id, status, task.command, schedule_desc
                    );
                    println!("  下次执行: {}", task.next_run.as_deref().unwrap_or("N/A"));
                }
                println!("{}", "─".repeat(80));
            }
        }
        "/style" => {
            let style_str = args.trim();
            if style_str.is_empty() {
                println!("当前输出风格: {}", session.output_style);
                println!("用法: /style <风格>");
                println!("可选: default, explanatory, learning, <自定义指令>");
            } else {
                let new_style = match style_str {
                    "default" => OutputStyle::Default,
                    "explanatory" => OutputStyle::Explanatory,
                    "learning" => OutputStyle::Learning,
                    other => OutputStyle::Custom {
                        instructions: other.to_string(),
                    },
                };
                session.output_style = new_style.clone();
                // R-FIX-2026-10-12（CLI 补齐）：同步进 AgentLoopConfig 并重建引擎——
                // 此前 /style 只改本地展示字段，output_style 从不进系统提示词，纯装饰
                session.agent_cfg.output_style = new_style.clone();
                session.rebuild_agent_loop();
                println!("输出风格已设置为: {}（已注入系统提示词）", new_style);
            }
        }
        // R-FIX-2026-10-12（CLI 补齐）：Agent 任务模式（与 GUI mode_get/mode_set 对齐）
        "/mode" => {
            let target = args.trim();
            if target.is_empty() {
                println!(
                    "当前 Agent 任务模式: {}",
                    session.agent_task_mode.display_name()
                );
                println!("用法: /mode <build|plan|compose|review|debug>");
                println!("  build   常规构建执行（默认）");
                println!("  plan    先规划后执行");
                println!("  compose 内容创作");
                println!("  review  代码/文档审查");
                println!("  debug   调试排障");
            } else {
                match sinocode_core::agent_mode::AgentMode::parse_str(target) {
                    Some(m) => {
                        session.agent_task_mode = m;
                        if let Some(ref mut al) = session.agent_loop {
                            al.set_agent_mode(session.agent_task_mode);
                        }
                        println!(
                            "Agent 任务模式已切换为: {}",
                            session.agent_task_mode.display_name()
                        );
                    }
                    None => {
                        println!(
                            "无效的任务模式: {}。可选: build, plan, compose, review, debug",
                            target
                        );
                    }
                }
            }
        }
        "/fast" => {
            session.set_agent_effort_level("fast");
        }
        "/normal" => {
            session.set_agent_effort_level("normal");
        }
        "/high" => {
            session.set_agent_effort_level("high");
        }
        "/ultra" => {
            session.set_agent_effort_level("ultra");
        }
        "/batch" => {
            // 格式: /batch task1 | task2 | task3
            // 或每行一个任务
            let tasks: Vec<&str> = args
                .split('|')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            if tasks.is_empty() {
                println!("用法: /batch task1 | task2 | task3");
                println!("每个任务将在独立的 git worktree 中并行执行");
                return true;
            }

            println!("启动 {} 个并行任务:", tasks.len());
            for (i, task) in tasks.iter().enumerate() {
                println!("  [{}] {}", i + 1, task);
            }

            // 使用 tokio 并行执行
            let results = session.execute_batch_tasks(tasks).await;

            println!("\n并行任务完成:");
            for (i, result) in results.iter().enumerate() {
                let status = if result.success { "✓" } else { "✗" };
                println!("  [{}] {} {}", i + 1, status, result.task);
                if result.success {
                    if !result.output.is_empty() {
                        println!("       输出: {}", result.output);
                    }
                } else {
                    println!("       错误: {}", result.error);
                }
            }
        }
        "/agents" => {
            // 列出所有自定义 Agent
            if session.custom_agents.is_empty() {
                println!("没有已加载的自定义 Agent");
                println!(
                    "提示: 在 .sinocode/agents/ 或 .claude/agents/ 目录下创建 .md 文件来定义 Agent"
                );
            } else {
                println!(
                    "已加载的自定义 Agent (共 {} 个):",
                    session.custom_agents.len()
                );
                println!("{}", "─".repeat(80));
                for agent in &session.custom_agents {
                    let model = agent.model.as_deref().unwrap_or("默认");
                    let tools = agent
                        .allowed_tools
                        .as_ref()
                        .map(|t| t.join(", "))
                        .unwrap_or_else(|| "所有".to_string());
                    println!("[{}] {}", agent.name, agent.description);
                    println!("  模型: {} | 工具: {}", model, tools);
                }
                println!("{}", "─".repeat(80));
                println!("使用 /agent <名称> [参数] 来调用 Agent");
            }
        }
        "/skills" => {
            // v1.0.463：CLI 技能发现入口（对齐 GUI @ 菜单的「技能」类）。
            //
            // 终端没有 @ 补全弹窗，用户无从知道已装技能的准确名称；这里以
            // PluginRuntime 的元数据为权威来源全量列出，并给出 CLI 唯一的
            // 显式调用语法 @skill:<名称>（run_single 自 v1.0.463 起会展开注入）。
            let runtime = session.plugin_runtime.read().await;
            let metadatas = runtime.list_skill_metadata();
            if metadatas.is_empty() {
                println!("没有已安装的技能。");
                println!("提示: /plugin search <关键词> 搜索市场，/plugin install <名称> 安装；");
                println!("      也可把技能目录放到 ~/.sinocode/skills/ 或项目 .sinocode/skills/。");
            } else {
                println!("已安装技能（共 {} 个）：", metadatas.len());
                println!("{}", "─".repeat(80));
                for m in &metadatas {
                    println!("• {}", m.name);
                    println!("    {}", m.description);
                    if !m.tags.is_empty() {
                        println!("    标签: {}", m.tags.join(", "));
                    }
                    if !m.triggers.is_empty() {
                        println!("    触发词: {}", m.triggers.join(", "));
                    }
                }
                println!("{}", "─".repeat(80));
                println!("显式调用：在消息中写 @skill:<名称>，该技能 SKILL.md 完整工作流会注入");
                println!("          当轮上下文，模型将严格按其执行（不依赖自动触发）。");
                println!("示例：按 @skill:{} 帮我处理这个任务", metadatas[0].name);
                println!("其它 @ 引用：@file:<路径> @folder:<路径> @symbol:<符号> @docs:<关键词> @url:<网址>");
            }
        }
        "/agent" => {
            // 调用自定义 Agent
            // 格式: /agent <name> [args...]
            let parts: Vec<&str> = args.splitn(2, ' ').collect();
            if parts.is_empty() || parts[0].is_empty() {
                println!("用法: /agent <名称> [参数]");
                println!("使用 /agents 查看可用的 Agent");
                return true;
            }
            let agent_name = parts[0];
            let agent_args = parts.get(1).copied().unwrap_or("");

            match session
                .custom_agents
                .iter()
                .find(|a| a.name == agent_name)
                .cloned()
            {
                Some(agent) => {
                    println!("[Agent /{}] 执行中...", agent.name);
                    if let Some(model) = &agent.model {
                        println!("[Agent] 使用模型: {}", model);
                    }
                    if let Some(tools) = &agent.allowed_tools {
                        if !tools.is_empty() {
                            println!("[Agent] 限制工具: {}", tools.join(", "));
                        }
                    }
                    if let Err(e) = session.process_with_agent(&agent, agent_args).await {
                        println!("[错误] 执行 Agent 失败: {}", e);
                    }
                }
                None => {
                    println!("[错误] 未找到 Agent: {}", agent_name);
                    println!("使用 /agents 查看可用的 Agent");
                }
            }
        }
        _ => {
            // 检查是否为自定义命令
            let cmd_name = command.strip_prefix('/').unwrap_or(command);
            // 尝试解析为内置 SlashCommand（/diagnostics、/verify、/security、/refactor、
            // /explain、/optimize、/tests、/docs、/fix、/commit 等 GUI 可用但此前
            // CLI 未实现分发、会误报"未知命令"的命令）
            if let Some((slash_cmd, _)) = SlashCommand::parse(command) {
                // Custom 表示未内置识别的命令（含用户配置的自定义命令）；将其留给
                // 下方的自定义命令逻辑判断，不能被当作"未知命令"误杀，也不能误触发
                // 通用 build_prompt 渲染（那样会绕过自定义命令自己的渲染模板）。
                let is_custom = matches!(&slash_cmd, SlashCommand::Custom(_));
                if !is_custom {
                    match &slash_cmd {
                        // 这组命令 CLI 有专门实现（在其它 match 分支处理），无需走到这里
                        SlashCommand::Review
                        | SlashCommand::Test
                        | SlashCommand::Compact
                        | SlashCommand::Cost
                        | SlashCommand::Progress
                        | SlashCommand::Clear
                        | SlashCommand::Save
                        | SlashCommand::Rewind
                        | SlashCommand::Undo
                        | SlashCommand::Redo => {
                            println!("未知命令: {}。输入 /help 查看可用命令", command);
                        }
                        // 其余内置命令：渲染为自然语言指令，交给完整 AgentLoop 执行
                        _ => {
                            let result =
                                sinocode_core::slash_commands::build_prompt(&slash_cmd, args, None);
                            println!("[{}] 执行中...", slash_cmd.name());
                            if let Err(e) = session.process_user_message(&result.prompt).await {
                                println!("[错误] 执行命令 /{} 失败: {}", slash_cmd.name(), e);
                            }
                        }
                    }
                }
            } else if let Some(custom_cmd) = session
                .custom_commands
                .iter()
                .find(|c| c.name == cmd_name)
                .cloned()
            {
                let rendered = custom_cmd.render_prompt(args);
                println!("[自定义命令 /{}] 执行中...", custom_cmd.name);

                // 保存状态
                let saved_model = session.current_model.clone();
                let saved_tools = session.tools.clone();
                let saved_override = session.router.user_override();

                // 应用命令配置
                if let Some(model) = &custom_cmd.model {
                    println!("[命令] 使用模型: {}", model);
                    session.current_model = model.clone();
                    session.router.set_user_override(Some(model.clone()));
                }
                if let Some(allowed) = &custom_cmd.allowed_tools {
                    if !allowed.is_empty() {
                        println!("[命令] 限制工具: {}", allowed.join(", "));
                        session.tools = session
                            .tools
                            .iter()
                            .filter(|t| allowed.iter().any(|a| a == &t.function.name || a == "All"))
                            .cloned()
                            .collect::<Vec<_>>();
                    }
                }

                let result = session.process_user_message(&rendered).await;

                // 恢复状态
                session.current_model = saved_model;
                session.tools = saved_tools;
                session.router.set_user_override(saved_override);

                if let Err(e) = result {
                    println!("[错误] 执行自定义命令失败: {}", e);
                }
            } else {
                println!("未知命令: {}。输入 /help 查看可用命令", command);
            }
        }
    }

    true
}

// ─────────────────────────────────────────────────────────────────────────────
// 辅助函数：退出前暂停，防止双击 exe 时窗口闪退
// ─────────────────────────────────────────────────────────────────────────────

/// 退出前暂停等待用户按键，防止双击 exe 时控制台窗口闪退
fn pause_before_exit(msg: &str) {
    use std::io::{stdin, Read};
    // 只在标准输入是终端时暂停（管道模式下不暂停）
    #[cfg(windows)]
    {
        // Windows 下始终暂停，因为双击时 stdin 是终端但用户看不到
        println!();
        println!("{}", msg);
        let _ = stdin().read(&mut [0u8; 1]);
    }
    #[cfg(not(windows))]
    {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() {
            println!();
            println!("{}", msg);
            let _ = stdin().read(&mut [0u8; 1]);
        }
    }
}

// 终端彩色输出（不得在管道/重定向时混入转义序列）
#[inline]
pub(crate) fn tty_enabled() -> bool {
    std::io::stdout().is_terminal()
}

/// 计算字符串在终端中的显示宽度（CJK/全角/emoji 占 2 格，ASCII 占 1 格）
fn cli_display_width(s: &str) -> usize {
    s.chars()
        .map(|c| if (c as u32) > 0x2E7F { 2 } else { 1 })
        .sum()
}

/// 将字符串居中填充到指定显示宽度（不足则右侧补空格）
fn cli_center(s: &str, width: usize) -> String {
    let w = cli_display_width(s);
    if w >= width {
        return s.to_string();
    }
    let total = width - w;
    let left = total / 2;
    let right = total - left;
    format!("{}{}{}", " ".repeat(left), s, " ".repeat(right))
}

/// 将字符串按指定显示宽度整体着色（转义序列不计入宽度，先定位后上色）
fn cli_color(s: &str, code: &str) -> String {
    if tty_enabled() && !code.is_empty() {
        format!("{code}{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

// =============================================================================
// 主函数
// =============================================================================

#[tokio::main]
async fn main() {
    // v1.0.388：CodeGraph 进程级 SQLite 连接池初始化已随 CodeGraph 整体下线移除。

    // CnCoder→SinoCode 更名迁移（env 回落 + 目录改名），必须最先执行
    sinocode_core::legacy_compat::run_startup_migrations();

    // ── Panic 钩子：捕获 panic 并暂停，防止双击闪退 ──
    let default_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_panic(info);
        pause_before_exit("程序发生严重错误，按 Enter 键退出...");
    }));

    if let Err(e) = main_inner().await {
        eprintln!("\n[程序异常退出] {}", e);
        pause_before_exit("按 Enter 键退出...");
        std::process::exit(1);
    }
}

async fn main_inner() -> anyhow::Result<()> {
    // ── 预解析命令行参数以获取 verbose/debug 标志 ──
    // 需要在正式 parse 之前知道日志级别，所以先做一次轻量解析
    let pre_cli = Cli::try_parse();
    // `--help` / `--version` 不是错误：clap 以 Err(DisplayHelp/DisplayVersion) 携带待显示文本。
    // 若放任其冒泡到 main()，帮助/版本文本会被冠以「[程序异常退出]」横幅、退出码变 1
    // （脚本/CI 误判为失败）。此处提前正常输出并零退出，也不初始化日志（不产生副作用）。
    if let Err(e) = &pre_cli {
        if matches!(
            e.kind(),
            clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
        ) {
            e.print().ok();
            std::process::exit(0);
        }
    }
    let (verbose, debug) = match &pre_cli {
        Ok(cli) => (cli.verbose, cli.debug),
        Err(_) => (false, false),
    };

    // ── 初始化日志系统 ──
    // 优先级：RUST_LOG 环境变量 > --debug > --verbose > 默认 error
    let log_level = if debug {
        "trace"
    } else if verbose {
        "debug"
    } else {
        "error"
    };

    // 创建日志目录
    let log_dir = dirs::home_dir()
        .unwrap_or_default()
        .join(".sinocode")
        .join("logs");
    std::fs::create_dir_all(&log_dir).ok();

    // M15 修复：日志大小限制 + 轮转 + 旧日志清理
    // 1. 当单日日志文件超过 MAX_LOG_SIZE（10MB）时，轮转为 .1.log / .2.log（最多保留 5 份）
    // 2. 启动时清理超过 MAX_LOG_FILES_DAYS（7 天）的旧日志文件
    const MAX_LOG_SIZE: u64 = 10 * 1024 * 1024; // 10 MB
    const MAX_LOG_ROTATIONS: usize = 5;
    const MAX_LOG_FILES_DAYS: i64 = 7;

    // 创建日志文件路径（按日期命名）
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let log_file_name = format!("sinocode-{}.log", today);
    let log_path = log_dir.join(&log_file_name);

    // 启动时清理超过 7 天的旧日志
    cleanup_old_logs(&log_dir, MAX_LOG_FILES_DAYS);

    // 若当前日志文件超过大小限制，执行轮转
    if let Ok(metadata) = std::fs::metadata(&log_path) {
        if metadata.len() >= MAX_LOG_SIZE {
            rotate_log(&log_dir, &log_file_name, MAX_LOG_ROTATIONS);
        }
    }

    // 打开日志文件（追加写入）
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();

    // 同时输出到 stdout 和文件
    let stdout_layer = fmt::layer().with_target(false);
    let file_layer = log_file.map(|f| {
        fmt::layer()
            .with_target(true)
            .with_ansi(false)
            // v1.0.418：包一层 RedactingWriter，落盘前抹掉 URL 的整段 query。
            // 放在 LogWriter 之内、外层之外——这样脱敏发生在轮转检查之后、
            // 真正落盘之前，两者互不干扰。
            .with_writer(std::sync::Mutex::new(RedactingWriter::new(LogWriter::new(
                f,
                log_path.clone(),
                MAX_LOG_SIZE,
                MAX_LOG_ROTATIONS,
            ))))
    });

    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(log_level));

    if let Some(file_layer) = file_layer {
        tracing_subscriber::registry()
            .with(stdout_layer)
            .with(file_layer)
            .with(env_filter)
            .init();
    } else {
        tracing_subscriber::registry()
            .with(stdout_layer)
            .with(env_filter)
            .init();
    }

    // ── 解析命令行参数 ──
    let cli = pre_cli?;

    // R4-BUG-010 修复：校验 max_iterations >= 1。
    // AgentLoopConfig::validate() 禁止 0，但 AgentLoop::new 不调用 validate，
    // 0 会静默通过导致空任务。此处提前拦截，给出明确错误。
    if cli.max_iterations == Some(0) {
        anyhow::bail!("--max-iterations 不能为 0，最小值为 1");
    }

    // ── 运行时前置初始化（G17 权限加固 + G18 启动打点 + G20 配置重载回调） ──
    // 借鉴 jcode 启动流程：在日志系统就绪后、业务逻辑前执行一键加固和打点
    sinocode_core::init_runtime_prerequisites("cli");

    // ── 设置进程标题（借鉴 jcode process_title） ──
    // 跨平台设置进程标题（Linux/macOS 修改 argv[0]，Windows 设置控制台窗口标题）
    // Linux 上额外通过 prctl(PR_SET_NAME) 设置 killall 名为 "sinocode"，让
    // `killall sinocode` 能精准匹配本进程；无会话时使用 "sinocode:client"
    sinocode_core::process_title::set_client_generic_title();

    // R3 接入 restart_snapshot（崩溃恢复）：
    // 启动时检测上次是否崩溃退出，若是则提示用户可恢复的会话 ID。
    // 注意：此处仅提示，不强制恢复——用户可能已经通过 --resume <id> 显式指定。
    // 真正的自动恢复逻辑在下方会话创建后判断（避免与 --resume 冲突）。
    let crash_recovery_session: Option<String> = if sinocode_core::is_crash_recovery() {
        sinocode_core::get_restorable_session()
    } else {
        None
    };
    if let Some(ref sid) = crash_recovery_session {
        println!("⚠️  检测到上次进程异常退出（崩溃恢复模式）");
        println!("    可恢复的会话 ID: {}", sid);
        println!(
            "    使用 /resume {} 或重新启动时加 --resume {} 恢复该会话",
            sid, sid
        );
        println!();
    }

    // ── 加载配置（支持 --config 自定义路径） ──
    let config = if let Some(ref config_path) = cli.config {
        SinoCodeConfig::load_from_file(Path::new(config_path))
            .unwrap_or_else(|_| SinoCodeConfig::load())
    } else {
        SinoCodeConfig::load()
    };

    // M20: 初始化邮件通知器（借鉴 jcode notify_email）
    // 若用户配置了 SMTP，则启动全局 email notifier；失败时静默忽略，不影响主流程
    if config.email.enabled && config.email.is_valid() {
        sinocode_core::notify_email::init_email_notifier(config.email.clone());
        tracing::info!("已初始化邮件通知器: {}", config.email.smtp_host);
    }

    // ── 解析 CLI 最大迭代次数 ──
    // 1) 用户显式 --max-iterations 时优先采用；
    // 2) 否则读取 GUI/CLI 共享配置的 agent.max_iterations（用户已自定义更高值时采用）；
    // 3) 仍为默认值（50）或未配置时，CLI 回落到 200，避免长任务过早中止。
    let max_iterations = match cli.max_iterations {
        Some(n) => n,
        None => {
            if config.agent.max_iterations > 50 {
                config.agent.max_iterations
            } else {
                200
            }
        }
    };

    // ── 确定项目目录（供子命令和主流程使用） ──
    // 项目目录来源优先级：--project 参数 > config.general.project_root > 当前目录(".")。
    // R29-FIX：交互式标准终端启动时一律弹出"可信沙箱确认"（见下方），无论是否显式指定。
    let mut project_dir = cli
        .project
        .clone()
        .or(config.general.project_root.clone())
        .unwrap_or_else(|| ".".to_string());
    // 项目内旧版 .cncoder/ 目录（含 CNCODER.md）一次性改名
    sinocode_core::legacy_compat::migrate_legacy_project_dir(std::path::Path::new(&project_dir));

    // ── 处理子命令 ──
    // Completions 子命令需要纯净的 stdout 输出（重定向到 Shell 补全脚本文件），
    // 因此在打印欢迎横幅之前处理。
    if let Some(Commands::Completions { ref shell }) = cli.command {
        let shell = shell.clone();
        handle_completions(shell)?;
        return Ok(());
    }

    // SubagentWorker 是内部命令，需要纯净 stdout 输出 SubagentResult JSON，
    // 不打印欢迎横幅。
    if let Some(Commands::SubagentWorker {
        ref config,
        ref task,
    }) = cli.command
    {
        let code = match subagent_worker::run_worker(PathBuf::from(config), task.clone()).await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[subagent-worker] 致命错误: {}", e);
                2
            }
        };
        std::process::exit(code as i32);
    }

    // ── 打印欢迎信息（美化彩色横幅：仅保留上下边框，避免左右框线在终端字体下对不齐） ──
    {
        let inner = 48usize; // 边框显示宽度
        let border = cli_color(&"═".repeat(inner), "\x1b[1;36m");
        let title_c = cli_color(
            &cli_center(
                &format!("🚀  SinoCode  v{}", env!("CARGO_PKG_VERSION")),
                inner,
            ),
            "\x1b[1;36m",
        );
        let tagline_c = cli_color(&cli_center("中国人的编码神器", inner), "\x1b[33m");
        let sub_c = cli_color(&cli_center("快 · 稳 · 懂你的编码伙伴", inner), "\x1b[2m");

        println!("{border}");
        println!("{title_c}");
        println!("{tagline_c}");
        println!("{sub_c}");
        println!("{border}");
        println!();
    }

    // ── 处理子命令 ──
    if let Some(command) = cli.command {
        match command {
            Commands::Config { action } => handle_config(action)?,
            Commands::Provider { action } => provider_cmd::handle_provider(action).await?,
            Commands::Plugin { action } => handle_plugin(action, &project_dir).await?,
            Commands::Session { action } => handle_session(action)?,
            Commands::Doctor => handle_doctor()?,
            Commands::Models => handle_models()?,
            Commands::Tools => handle_tools()?,
            Commands::Version => handle_version()?,
            Commands::Help => handle_help()?,
            Commands::Completions { shell } => handle_completions(shell)?,
            Commands::SubagentWorker { .. } => {
                // R14-F7: 已在前面处理，正常不会走到这里。
                // 改为安全返回而非 unreachable!，防止未来重构改变处理顺序时 panic。
                tracing::error!("SubagentWorker 未在欢迎横幅前处理，可能是代码逻辑错误");
                return Ok(());
            }
        }
        return Ok(());
    }

    // ── 检查更新 ──
    if cli.check_update || cli.auto_update {
        let current_version = env!("CARGO_PKG_VERSION");
        match updater::check_for_updates(current_version).await {
            Ok(Some(release)) => {
                println!("发现新版本: {}", release.version);
                println!("标签: {}", release.tag);
                println!("发布页面: {}", release.url);
                if !release.notes.is_empty() {
                    println!("更新说明:\n{}", release.notes);
                }

                // 如果指定了 --auto-update，自动下载并安装
                if cli.auto_update {
                    match std::env::current_exe() {
                        Ok(exe_path) => {
                            println!("\n正在自动下载并安装更新...");
                            match updater::download_and_install(&release, &exe_path).await {
                                Ok(()) => {
                                    println!(
                                        "更新安装完成！请重启程序以使用新版本 v{}",
                                        release.version
                                    );
                                }
                                Err(e) => {
                                    eprintln!("自动更新失败: {}", e);
                                    eprintln!("请手动从 {} 下载更新", release.url);
                                }
                            }
                        }
                        Err(e) => {
                            eprintln!("无法获取当前可执行文件路径: {}", e);
                        }
                    }
                } else {
                    println!("\n提示: 使用 --auto-update 参数可以自动下载并安装更新");
                }
            }
            Ok(None) => {
                println!("当前已是最新版本 (v{})", current_version);
            }
            Err(e) => {
                eprintln!("检查更新失败: {}", e);
            }
        }
        return Ok(());
    }

    // ── MCP Server 模式 ──
    if cli.mcp_server {
        tracing::info!("启动 MCP Server 模式");
        let config = sinocode_tools::mcp_server::McpServerRunConfig::default();
        let mut server = sinocode_tools::mcp_server::McpServer::new(config);
        server
            .run()
            .await
            .map_err(|e| anyhow::anyhow!("MCP Server 错误: {}", e))?;
        return Ok(());
    }

    // ── Headless 模式 ──
    // 支持 --headless <PROMPT>、-p/--prompt 和 --stdin
    let headless_prompt = if cli.stdin {
        // 从标准输入读取（管道模式）
        let mut input = String::new();
        std::io::stdin()
            .read_to_string(&mut input)
            .map_err(|e| anyhow::anyhow!("从标准输入读取失败: {}", e))?;
        if input.is_empty() {
            anyhow::bail!("标准输入为空，请通过管道提供内容");
        }
        Some(input.trim().to_string())
    } else if let Some(ref p) = cli.prompt {
        Some(p.clone())
    } else {
        cli.headless.clone()
    };

    if let Some(prompt) = headless_prompt {
        let permission_mode = headless::PermissionMode::from_str(&cli.permission_mode)
            .unwrap_or(headless::PermissionMode::AutoEdit);
        let output_format = headless::OutputFormat::from_str(&cli.output_format)
            .unwrap_or(headless::OutputFormat::Text);

        let config = headless::HeadlessConfig {
            prompt,
            max_iterations,
            permission_mode,
            output_format,
            working_dir: cli.project.clone(),
            model: if !cli.model.is_empty() {
                // 显式指定 --model 时使用该模型；否则交由 headless 走配置默认模型
                Some(cli.model.clone())
            } else {
                None
            },
            effort: cli
                .effort
                .as_ref()
                .map(|e| {
                    match e.to_lowercase().as_str() {
                        "fast" => AgentEffortLevel::Fast,
                        "high" | "xhigh" | "x-high" => AgentEffortLevel::High,
                        "ultra" => AgentEffortLevel::Ultra,
                        _ => AgentEffortLevel::Normal, // 默认
                    }
                })
                .unwrap_or_default(),
        };

        let result = headless::run_headless(config).await?;
        // --output 支持：将输出写入文件而非 stdout
        if let Some(ref output_path) = cli.output {
            let output_json =
                serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".to_string());
            if let Err(e) = std::fs::write(output_path, &output_json) {
                eprintln!("[错误] 写入输出文件失败: {}", e);
            } else {
                println!("[输出已写入] {}", output_path);
            }
        } else {
            // 正常显示结果（经 markdown 渲染，终端彩色 / 管道纯净文本）
            if !result.output.is_empty() {
                print!("{}", MarkdownFormatter::render_once(&result.output));
                println!();
            }
        }
        if !result.success {
            std::process::exit(1);
        }
        return Ok(());
    }

    // ── 创建模型路由器 ──
    let mut router = match config.create_router(&cli.model, cli.oss) {
        Ok(r) => r,
        Err(e) => {
            println!("[错误] 创建模型路由器失败: {}", e);
            println!();
            println!("提示: 请确保已设置相应的 API Key 环境变量");
            println!("  OpenAI:     设置 OPENAI_API_KEY");
            println!("  Anthropic:  设置 ANTHROPIC_API_KEY");
            println!("  DeepSeek:   设置 DEEPSEEK_API_KEY");
            println!("  通义千问:    设置 DASHSCOPE_API_KEY");
            println!("  智谱:       设置 ZHIPU_API_KEY");
            println!();
            println!("快速设置:");
            println!("  1. 设置环境变量: $env:OPENAI_API_KEY = \"sk-...\"");
            println!("  2. 或创建配置: sinocode config init");
            println!("  3. 运行诊断: sinocode doctor");
            pause_before_exit("按 Enter 键退出...");
            std::process::exit(1);
        }
    };

    // ── 创建插件运行时（需在 ToolContext 之前创建，以便注入 skill_loader） ──
    let plugin_runtime = PluginRuntime::new(std::path::PathBuf::from(&project_dir))
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("插件运行时初始化失败，使用空实例: {}", e);
            PluginRuntime::empty(std::path::PathBuf::from(&project_dir))
        });
    let plugin_runtime: Arc<RwLock<PluginRuntime>> = Arc::new(RwLock::new(plugin_runtime));

    // ── 创建工具执行器 ──
    // 在 async 上下文中经 read().await 取出扩展工具，再同步传入 create_executor
    let extension_tools = plugin_runtime.read().await.extension_tools();
    let executor = create_executor(
        cli.plan,
        &project_dir,
        &config.custom_tools,
        plugin_runtime.clone(),
        extension_tools,
        &config.agent,
        config.general.allowed_commands.clone(),
    );

    // ── 确定当前模型名称 ──
    // 显式指定 --model 时使用之；未指定时回退到配置默认提供商的默认模型
    let current_model = if !cli.model.is_empty() {
        cli.model.clone()
    } else {
        // 使用路由器默认提供商的默认模型
        router
            .get_provider(router.default_provider_name().unwrap_or(""))
            .map(|p| p.default_model().to_string())
            .unwrap_or_else(|| cli.model.clone())
    };

    // 如果用户指定了模型，设置路由器的 user_override
    if !cli.model.is_empty() {
        router.set_user_override(Some(current_model.clone()));
    }

    // ── TUI 模式 ──
    if cli.tui {
        // TUI 模式暂时仍使用单个 provider
        let provider = router
            .get_provider(router.default_provider_name().unwrap_or(""))
            .ok_or_else(|| anyhow::anyhow!("没有可用的模型提供商"))?
            .clone();
        return tui::run_tui(provider, executor, config, current_model, cli.plan).await;
    }

    // ── 创建 REPL 会话 ──
    // R29-FIX(可信沙箱启动确认)：在交互式标准终端（非管道/非单次 -m 任务）下，
    // 必然触发一次可信沙箱目录确认，让用户确认 OS + 绝对工作目录 + 沙箱内完全访问。
    // 此前仅在"未显式指定项目根目录"时才询问，显式 --project 会跳过，导致没有可靠的
    // 权威环境信号注入，模型可能臆造不存在的默认路径。现改为无论显式与否都先确认。
    if std::io::stdin().is_terminal() && cli.message.is_none() {
        interactive_startup_confirm(&mut project_dir, &config)?;
    }
    let mut session = ReplSession::new(
        router,
        executor,
        current_model,
        // R-FIX-2026-10-12（CLI 补齐）：--plan 标志或 config.agent.plan_mode 任一为真即进入
        // 计划模式（此前 config set agent.plan_mode 写了不生效，与 GUI 不一致）
        cli.plan || config.agent.plan_mode,
        PathBuf::from(&project_dir),
        max_iterations,
        plugin_runtime.clone(),
        cli.verbose,
        config.general.context_window,
        config.agent.clone(),
    );

    // ── 加载 MCP 服务器配置 ──
    session.load_mcp_clients().await;
    // ── 加载插件包声明的 MCP（非按需自动连接 / 按需懒连接表注入） ──
    session.load_plugin_mcp().await;
    // ── 加载用户级 MCP 配置（v1.0.467：CLI 补齐 GUI 用户 MCP 能力） ──
    // GUI 设置页写入 %APPDATA%\sinocode\mcp_servers.json 的服务器（Tavily/Playwright 等）
    // 在 CLI 也能直接调用；文件不存在则静默跳过。
    session.load_user_mcp().await;

    // ── 恢复会话 ──
    if let Some(ref resume_arg) = cli.resume {
        // R4-BUG-005 修复：空字符串 resume 参数应明确报错
        if resume_arg.trim().is_empty() {
            anyhow::bail!("--resume 参数不能为空");
        }
        // 支持 --resume last 恢复最近一次会话
        let session_id = if resume_arg == "last" {
            // 读取 last_session 文件
            let last_file = dirs::config_dir()
                .map(|d| d.join("sinocode").join("last_session"))
                .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/last_session"));
            match std::fs::read_to_string(&last_file) {
                Ok(id) if !id.trim().is_empty() => {
                    println!("🔄 恢复最近一次会话 (ID: {})", id.trim());
                    id.trim().to_string()
                }
                _ => {
                    println!("[警告] 未找到最近会话记录，将创建新会话");
                    String::new()
                }
            }
        } else {
            resume_arg.clone()
        };

        if !session_id.is_empty() {
            match SessionStore::default_path() {
                Ok(store) => {
                    match store.load(&session_id).await {
                        Ok(data) => {
                            // 恢复对话消息历史
                            session.messages = data.messages;
                            session.session_id = Some(session_id.clone());
                            // 更新进程标题为会话模式（借鉴 jcode set_client_session_title）
                            sinocode_core::process_title::set_client_session_title(&session_id);
                            // 恢复会话后，尝试重建 AgentLoop，保留完整能力
                            session.agent_loop =
                                match ReplSession::try_create_agent_loop_with_reason(
                                    &session.router,
                                    &session.executor,
                                    &session.agent_cfg,
                                    session.plan_mode,
                                    session.max_tool_iterations,
                                    session.context_window,
                                ) {
                                    Ok(mut al) => {
                                        // v1.0.405：会话恢复重建引擎后重新注入子代理管理器
                                        if let Some(ref mgr) = session.subagent_manager {
                                            al.set_subagent_manager(mgr.clone());
                                        }
                                        al.set_messages(session.messages.clone());
                                        session.approval_tx = al.approval_sender();
                                        if let Some(title) = &data.title {
                                            println!(
                                                "📂 已恢复会话: {} (ID: {})",
                                                title, session_id
                                            );
                                        } else {
                                            println!("📂 已恢复会话 (ID: {})", session_id);
                                        }
                                        println!("   消息数: {}", session.messages.len());
                                        println!(
                                            "   创建时间: {}",
                                            data.created_at.format("%Y-%m-%d %H:%M:%S UTC")
                                        );
                                        println!(
                                            "   [AgentLoop] 核心引擎已重建，将使用完整状态机执行"
                                        );
                                        Some(al)
                                    }
                                    Err(reason) => {
                                        session.approval_tx = None;
                                        if let Some(title) = &data.title {
                                            println!(
                                                "📂 已恢复会话: {} (ID: {})",
                                                title, session_id
                                            );
                                        } else {
                                            println!("📂 已恢复会话 (ID: {})", session_id);
                                        }
                                        println!("   消息数: {}", session.messages.len());
                                        println!(
                                            "   创建时间: {}",
                                            data.created_at.format("%Y-%m-%d %H:%M:%S UTC")
                                        );
                                        println!("   [AgentLoop] 核心引擎重建失败，将使用简化循环");
                                        println!("   [AgentLoop] 原因: {}", reason);
                                        None
                                    }
                                };
                        }
                        Err(e) => {
                            // R4-BUG-004 修复：显式 --resume <id> 加载失败应报错退出，
                            // 而非静默创建新会话。仅 --resume last 找不到记录时允许降级。
                            if resume_arg == "last" {
                                println!("[警告] 恢复最近会话失败: {}，将创建新会话", e);
                            } else {
                                anyhow::bail!(
                                    "恢复会话失败 (ID: {}): {}\n\
                                请检查会话 ID 是否正确，使用 /list 查看可用会话",
                                    session_id,
                                    e
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    println!("[警告] 无法初始化会话存储: {}，恢复功能不可用", e);
                }
            }
        }
    }

    // ── 初始化检查点管理器（统一使用 AgentLoop 内部的实例） ──
    let abs_project_dir =
        std::fs::canonicalize(&project_dir).unwrap_or_else(|_| PathBuf::from(&project_dir));
    if let Some(ref mut al) = session.agent_loop {
        al.set_project_root(abs_project_dir.clone());
        // 只为 AgentLoop 创建一个 CheckpointManager 实例
        // ReplSession 不再创建独立实例，通过 AgentLoop 统一访问
        match CheckpointManager::default_path(abs_project_dir.clone()) {
            Ok(manager) => {
                al.set_checkpoint_manager(manager);
            }
            Err(e) => {
                tracing::warn!(
                    "AgentLoop 检查点管理器初始化失败: {}，/rewind 命令将不可用",
                    e
                );
            }
        }
        // 设置上下文记忆 Checkpoint 管理器（对标 MiMo-Code 的 checkpoint 记忆系统）
        let memory_cp = sinocode_core::context::CheckpointManager::new(&abs_project_dir);
        al.set_memory_checkpoint(memory_cp);
        // 加载信任工具列表
        al.load_trusted_tools().await;
    }

    // ── 设置 Agent 努力级别 ──
    if let Some(ref effort) = cli.effort {
        session.set_agent_effort_level(effort);
    }

    // R3 接入 restart_snapshot（崩溃恢复）：
    // 会话完全初始化后，保存当前活跃会话快照。
    // 若进程崩溃，下次启动时可通过 is_crash_recovery() 检测并恢复此 session_id。
    // 此处保存的快照在 REPL 正常退出前会通过 clear_snapshot() 清除；
    // 仅当进程异常终止（崩溃/被 kill）时快照才会残留，触发下次启动恢复。
    {
        let sid = session
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        let display_name = session.messages.first().and_then(|m| match &m.content {
            sinocode_models::types::MessageContent::Text(t) => {
                Some(t.chars().take(80).collect::<String>())
            }
            _ => None,
        });
        // R13-DEEP-008: 不再静默丢弃重启快照保存失败。
        // 快照保存失败时崩溃后无法恢复会话，需记录警告。
        // save_current_snapshot 返回 Option<()>，None 表示失败（路径不可用或写入失败）。
        if sinocode_core::save_current_snapshot(vec![sinocode_core::RestartSnapshotSession {
            session_id: sid,
            display_name,
        }])
        .is_none()
        {
            eprintln!("[警告] 重启快照保存失败，崩溃后可能无法恢复会话");
        }
    }

    // ── 单次任务模式 ──
    // 支持 -m/--message, -p/--prompt, 和 --stdin
    let prompt = if cli.stdin {
        // 从标准输入读取（管道模式）
        let mut input = String::new();
        std::io::stdin()
            .read_to_string(&mut input)
            .map_err(|e| anyhow::anyhow!("从标准输入读取失败: {}", e))?;
        if input.is_empty() {
            anyhow::bail!("标准输入为空，请通过管道提供内容");
        }
        Some(input.trim().to_string())
    } else if let Some(ref p) = cli.prompt {
        Some(p.clone())
    } else {
        cli.message.clone()
    };

    if let Some(prompt) = prompt {
        println!("📝 执行任务: {}", truncate_str(&prompt, 100));
        println!("🤖 模型: {}", session.current_model);
        if session.plan_mode {
            println!("📋 Plan Mode: 已启用（只读模式）");
        }
        println!();

        // 单次执行模式
        session.process_user_message(&prompt).await?;

        // --output 支持：将对话历史写入文件
        if let Some(ref output_path) = cli.output {
            let output_text = session
                .messages
                .iter()
                .rfind(|m| m.role == "assistant")
                .map(|m| m.content.as_text())
                .unwrap_or_default();
            if let Err(e) = std::fs::write(output_path, output_text) {
                eprintln!("[错误] 写入输出文件失败: {}", e);
            } else {
                println!("[输出已写入] {}", output_path);
            }
        }

        return Ok(());
    }

    // ── 交互模式 ──
    handle_interactive(&mut session).await?;

    Ok(())
}

/// 交互模式启动确认：询问是否将当前目录作为项目根目录，并展示安全沙箱配置。
/// 仅在交互式标准终端、且用户未显式指定项目根目录时调用。
/// 用户拒绝当前目录时允许输入新的项目根目录路径，更新 `project_dir` 后供后续会话使用。
fn interactive_startup_confirm(
    project_dir: &mut String,
    config: &SinoCodeConfig,
) -> anyhow::Result<()> {
    use std::io::Write;

    // R29-FIX(可信沙箱确认)：向用户确认当前目录为可信沙箱根目录，并展示操作系统 +
    // 解析后的绝对工作目录。通过该确认，CLI 明确"当前操作系统 / 工作目录 / 沙箱内
    // 完全读-写-执行权限"，后续 Agent 在沙箱根目录内有完全访问权限。
    // 确认结果会同步到 AgentLoop（set_project_root），进而进入系统提示的环境块，
    // 杜绝模型臆造不存在的默认路径（如 macOS 的 /Users/jachy/Code/ExamPlus/）。
    let os_display = match std::env::consts::OS {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "macOS",
        other => other,
    };

    // 规范化显示路径（解析 "." 为绝对路径）；剥掉 Windows canonicalize 的
    // "\\?\"（或 "//?/"）扩展前缀，避免向用户展示/注入怪异路径。
    let project_path = std::path::PathBuf::from(project_dir.as_str());
    let mut display_path = std::fs::canonicalize(&project_path)
        .unwrap_or(project_path)
        .to_string_lossy()
        .into_owned();
    for prefix in ["\\\\?\\", "//?/"] {
        if let Some(rest) = display_path.strip_prefix(prefix) {
            display_path = rest.to_string();
            break;
        }
    }

    println!();
    println!("{}", cli_color("🔒 可信沙箱启动确认", "\x1b[1;36m"));
    println!("  操作系统: {}", os_display);
    println!("  项目根目录(沙箱根): {}", display_path);
    println!("  沙箱内授予: 文件的完全 读/写/执行 访问权限");
    println!("  （沙箱之外及网络访问受 config.toml [sandbox] 限制）");

    print!("  是否将当前目录作为可信项目根(沙箱根)目录？[Y/n]: ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let ans = line.trim().to_lowercase();
    if ans.starts_with('n') {
        print!("  请输入新的项目根目录路径（Enter 保持当前）: ");
        std::io::stdout().flush().ok();
        let mut path = String::new();
        std::io::stdin().read_line(&mut path)?;
        let path = path.trim().to_string();
        if !path.is_empty() {
            *project_dir = path;
            println!("  ✓ 已切换项目根目录: {}", project_dir);
        }
    } else {
        println!("  ✓ 已确认 {} 为可信项目根(沙箱根)", display_path);
    }

    // 安全沙箱配置展示（调整请运行 /config 或编辑 config.toml）
    let net = if config.sandbox.network_enabled {
        "允许"
    } else {
        "禁止"
    };
    let strict = if config.sandbox.strict_mode {
        "开启"
    } else {
        "关闭"
    };
    println!("    安全沙箱: 网络访问 {}，严格模式 {}", net, strict);
    println!("  （如需调整: 交互中运行 /config，或修改 config.toml 的 [sandbox]）");
    println!();
    Ok(())
}

/// 处理交互模式
async fn handle_interactive(session: &mut ReplSession) -> anyhow::Result<()> {
    let model_c = cli_color(&session.current_model.clone(), "\x1b[1;32m");
    println!("{}", cli_color("🔄 进入交互模式", "\x1b[1;36m"));
    println!("    模型:   {model_c}");
    println!("    提供商: {} 个", session.router.provider_count());
    if session.plan_mode {
        println!("    Plan:   已启用（只读模式）");
    }
    println!();
    println!(
        "    {} 查看可用命令    {} 退出",
        cli_color("/help", "\x1b[36m"),
        cli_color("/exit 或 Ctrl+C", "\x1b[36m")
    );
    println!();

    // 初始化 rustyline 编辑器（带斜杠命令 Tab 补全）
    let completer = completer::SlashCommandCompleter::new();
    // 注入自定义命令到补全器
    if !session.custom_commands.is_empty() {
        let names: Vec<String> = session
            .custom_commands
            .iter()
            .map(|c| c.name.clone())
            .collect();
        completer.set_custom_commands(names);
    }
    let mut rl = Editor::<completer::SlashCommandCompleter, DefaultHistory>::new()?;
    rl.set_helper(Some(completer));

    // 加载历史命令（跨会话持久化）
    let history_path = dirs::config_dir()
        .map(|d| d.join("sinocode").join("history"))
        .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/history"));
    // 确保目录存在
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if rl.load_history(&history_path).is_err() {
        // 首次使用，历史文件不存在是正常情况
        tracing::debug!("无历史命令文件可加载: {:?}", history_path);
    }

    // 多行输入模式状态
    let mut in_multiline = false;
    let mut multiline_buffer = String::new();

    // REPL 主循环
    loop {
        let prompt = if in_multiline {
            "sinocode.. "
        } else {
            "sinocode> "
        };
        let readline = rl.readline(prompt);

        match readline {
            Ok(line) => {
                let trimmed = line.trim_end();

                // 多行输入模式
                if in_multiline {
                    // 检测多行结束标记
                    if trimmed == "```" || trimmed == "'''" || trimmed == "--" {
                        in_multiline = false;
                        let full_input = std::mem::take(&mut multiline_buffer);
                        let full_input = full_input.trim().to_string();

                        if full_input.is_empty() {
                            continue;
                        }

                        // 整体添加到历史
                        let _ = rl.add_history_entry(&full_input);
                        let _ = rl.save_history(&history_path);

                        // 发送给 Agent
                        let msg_result = tokio::select! {
                            biased;
                            _ = tokio::signal::ctrl_c() => {
                                if session.is_agent_running() {
                                    session.interrupt_agent();
                                    println!("\n[中断] 正在取消当前推理...");
                                    while session.is_agent_running() {
                                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                                    }
                                    continue;
                                } else {
                                    println!("\n再见！");
                                    break;
                                }
                            }
                            r = session.process_user_message(&full_input) => r,
                        };
                        if let Err(e) = msg_result {
                            println!("[错误] 处理消息失败: {}", e);
                        }
                        continue;
                    }

                    // 累积多行内容
                    multiline_buffer.push_str(trimmed);
                    multiline_buffer.push('\n');
                    continue;
                }

                // 空输入跳过
                if trimmed.is_empty() {
                    continue;
                }

                // 检测多行输入开始（以 ``` 或 ''' 开头）
                if trimmed == "```" || trimmed == "'''" {
                    in_multiline = true;
                    multiline_buffer = String::new();
                    println!("[多行输入模式] 输入 ``` 或 ''' 或 -- 结束多行输入");
                    continue;
                }

                // 添加到历史并立即持久化（防止崩溃丢失）
                let _ = rl.add_history_entry(trimmed);
                let _ = rl.save_history(&history_path);

                // 处理斜杠命令
                if trimmed.starts_with('/') {
                    if !handle_slash_command(trimmed, session).await {
                        break; // 退出命令
                    }
                    continue;
                }

                // 普通文本：发送给 Agent
                //
                // R3a-4: Ctrl+C 在推理期间杀死进程的修复
                //
                // 原实现：`session.process_user_message(trimmed).await` 期间 rustyline
                // 不在 readline 状态，未安装 SIGINT handler，Ctrl+C 触发默认行为
                // 直接终止进程，导致未保存的对话丢失，与"Ctrl+C 中断推理"的提示矛盾。
                //
                // 修复：用 `tokio::select!` 同时等待消息处理和 ctrl_c 信号。
                // - ctrl_c 触发时：若推理运行中则 interrupt_agent 并 continue，
                //   否则退出 REPL
                // - 消息处理完成时：走原逻辑
                // tokio::signal::ctrl_c() future 可安全丢弃（cancel-safe）。
                let msg_result = tokio::select! {
                    biased;
                    _ = tokio::signal::ctrl_c() => {
                        if session.is_agent_running() {
                            session.interrupt_agent();
                            println!("\n[中断] 正在取消当前推理...");
                            // 等待推理真正停止，避免状态错乱
                            while session.is_agent_running() {
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            }
                            continue;
                        } else {
                            println!("\n再见！");
                            break;
                        }
                    }
                    r = session.process_user_message(trimmed) => r,
                };
                if let Err(e) = msg_result {
                    println!("[错误] 处理消息失败: {}", e);
                }
            }
            Err(ReadlineError::Interrupted) => {
                // Ctrl+C（readline 期间）：推理进行中则中断推理，否则退出
                if session.is_agent_running() {
                    session.interrupt_agent();
                    println!("[中断] 正在取消当前推理...");
                    continue;
                } else {
                    println!("\n再见！");
                    break;
                }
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

    // 会话结束，自动保存到持久化存储（防止数据丢失）
    // 仅在 --no-save 未设置时保存
    if !session.messages.is_empty() && !session.no_save {
        let session_id = session
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        match sinocode_core::session_store::SessionStore::default_path() {
            Ok(store) => {
                let now = chrono::Utc::now();
                let session_data = sinocode_core::session_store::SessionData {
                    id: session_id.clone(),
                    title: session
                        .messages
                        .first()
                        .and_then(|m| match &m.content {
                            sinocode_models::types::MessageContent::Text(t) => {
                                Some(t.chars().take(50).collect())
                            }
                            _ => None,
                        })
                        .or_else(|| Some("未命名会话".to_string())),
                    created_at: now,
                    updated_at: now,
                    status: sinocode_core::session::SessionStatus::Completed,
                    config: sinocode_core::session::SessionConfig::default(),
                    messages: session.messages.clone(),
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
                    project_root: None,
                };
                match store.save_data(&session_data).await {
                    Ok(_) => println!("[会话已自动保存，ID: {}]", session_id),
                    Err(e) => eprintln!("[警告] 自动保存会话失败: {}", e),
                }
                // 记录 session_id 供后续 --resume last 使用
                let last_file = dirs::config_dir()
                    .map(|d| d.join("sinocode").join("last_session"))
                    .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/last_session"));
                // R13-DEEP-008: 不再静默丢弃 last_session 写入失败。
                // 写入失败时 --resume last 功能不可用，需告知用户。
                if let Err(e) = std::fs::write(&last_file, &session_id) {
                    eprintln!(
                        "[警告] 无法保存 last_session: {}，--resume last 功能可能不可用",
                        e
                    );
                }
            }
            Err(e) => {
                eprintln!("[警告] 无法初始化会话存储: {}，自动保存跳过", e);
            }
        }
    }

    // 会话结束，提取记忆到 DreamingEngine
    if !session.messages.is_empty() && !session.no_save {
        let mut dreaming = DreamingEngine::new(DreamingConfig::default(), &session.project_dir);
        let session_id = sinocode_core::generate_session_id(None);
        let new_memories = dreaming.extract_from_session(&session.messages, &session_id);
        if !new_memories.is_empty() {
            println!("[Dreaming] 已从本次会话提取 {} 条记忆", new_memories.len());
        }
    }

    // R3 接入 restart_snapshot（崩溃恢复）：
    // 正常退出时清除快照，避免下次启动误触发恢复。
    // 仅当进程异常终止（panic/被 kill/断电）时快照才会残留，
    // 下次启动通过 is_crash_recovery() 检测残留快照的 PID 是否已不存活来判定崩溃。
    // --no-save 模式下不清除，以便后续可恢复
    if !session.no_save {
        sinocode_core::clear_snapshot();
    }

    Ok(())
}

/// 处理配置子命令
fn handle_config(action: Option<ConfigAction>) -> anyhow::Result<()> {
    match action {
        Some(ConfigAction::Show) => {
            let config = SinoCodeConfig::load();
            println!("📋 当前配置:");
            println!("   提供商: {}", config.general.default_provider);
            println!("   模型: {}", config.general.default_model);
            println!("   上下文窗口: {} tokens", config.general.context_window);
            println!(
                "   Plan Mode: {}",
                if config.agent.plan_mode {
                    "开启"
                } else {
                    "关闭"
                }
            );
            println!(
                "   自动审批低风险操作: {}",
                if config.agent.auto_approve_low_risk {
                    "开启"
                } else {
                    "关闭"
                }
            );
            println!("   最大迭代次数: {}", config.agent.max_iterations);
            println!(
                "   沙箱网络访问: {}",
                if config.sandbox.network_enabled {
                    "允许"
                } else {
                    "禁止"
                }
            );
            println!(
                "   沙箱严格模式: {}",
                if config.sandbox.strict_mode {
                    "开启"
                } else {
                    "关闭"
                }
            );

            // 显示配置的提供商列表
            if config.general.providers.is_empty() {
                println!("   已配置提供商: (无，使用默认)");
            } else {
                println!("   已配置提供商:");
                for entry in &config.general.providers {
                    println!(
                        "     - {} (类型: {}, 模型: {})",
                        entry.name, entry.provider_type, entry.model
                    );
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
            let mut config = SinoCodeConfig::load();
            // 根据键路径设置配置项
            match key.as_str() {
                "general.default_provider" => config.general.default_provider = value.clone(),
                "general.default_model" => config.general.default_model = value.clone(),
                "general.context_window" => {
                    config.general.context_window = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("context_window 必须是正整数"))?;
                }
                "agent.max_iterations" => {
                    config.agent.max_iterations = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("max_iterations 必须是正整数"))?;
                }
                "agent.plan_mode" => {
                    config.agent.plan_mode = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("plan_mode 必须是 true 或 false"))?;
                }
                "agent.auto_approve_low_risk" => {
                    config.agent.auto_approve_low_risk = value.parse().map_err(|_| {
                        anyhow::anyhow!("auto_approve_low_risk 必须是 true 或 false")
                    })?;
                }
                "sandbox.network_enabled" => {
                    config.sandbox.network_enabled = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("network_enabled 必须是 true 或 false"))?;
                }
                "sandbox.strict_mode" => {
                    config.sandbox.strict_mode = value
                        .parse()
                        .map_err(|_| anyhow::anyhow!("strict_mode 必须是 true 或 false"))?;
                }
                k if k.starts_with("api_keys.") => {
                    let provider_name = k
                        .strip_prefix("api_keys.")
                        .expect("starts_with 保证前缀存在");
                    // 统一小写存储，与 config 加载时的规范化逻辑和 GUI 的存储方式保持一致
                    config
                        .api_keys
                        .insert(provider_name.to_lowercase(), value.clone());
                }
                _ => {
                    println!("⚠️  未知配置项: {}", key);
                    println!("   支持的配置项:");
                    println!("   general.default_provider, general.default_model, general.context_window");
                    println!(
                        "   agent.max_iterations, agent.plan_mode, agent.auto_approve_low_risk"
                    );
                    println!("   sandbox.network_enabled, sandbox.strict_mode");
                    println!("   api_keys.<provider_name>");
                    return Ok(());
                }
            }

            config.save()?;
            // 安全：对 api_keys 等敏感值进行掩码输出，防止明文泄露到终端/日志
            let display_value = if key.starts_with("api_keys.")
                || key.contains("secret")
                || key.contains("token")
                || key.contains("password")
            {
                mask_secret(&value)
            } else {
                value.clone()
            };
            println!("⚙️  设置 {} = {}", key, display_value);
            println!("   配置已保存");
        }
        Some(ConfigAction::Init) => match SinoCodeConfig::init() {
            Ok(path) => {
                println!("🔧 配置文件已创建: {:?}", path);
                println!("   你可以编辑此文件来配置 API Keys 和其他选项");
            }
            Err(e) => {
                println!("⚠️  初始化配置失败: {}", e);
            }
        },
        None => {
            println!("📋 配置管理:");
            println!("   sinocode config show              - 显示当前配置");
            println!("   sinocode config set <key> <value> - 设置配置项");
            println!("   sinocode config init              - 初始化配置文件");
            println!();
            println!("   示例:");
            println!("   sinocode config set general.default_model deepseek-v4-flash");
            println!();
            println!("   大模型提供商建议用专门的子命令（更安全，不会在 shell history 留下密钥）:");
            println!("   sinocode provider list                          - 列出全部 provider");
            println!("   sinocode provider add --name <名> --base-url <地址> --model <模型> \\");
            println!("                      --api-key-env <环境变量名> --set-default");
            println!("   sinocode provider test <名>                     - 测试连通性");
        }
    }
    Ok(())
}

/// 处理插件子命令
async fn handle_plugin(action: PluginAction, project_dir: &str) -> anyhow::Result<()> {
    let client = MarketplaceClient::new();
    let project_root = std::path::PathBuf::from(project_dir);

    match action {
        PluginAction::Install {
            name,
            git,
            path,
            scope,
        } => {
            handle_plugin_install(&client, &name, git, path, &scope, &project_root).await?;
        }
        PluginAction::Uninstall { name, scope } => {
            handle_plugin_uninstall(&name, &scope, &project_root)?;
        }
        PluginAction::List => {
            handle_plugin_list(&project_root)?;
        }
        PluginAction::Search { query } => {
            handle_plugin_search(&client, &query).await?;
        }
        PluginAction::Marketplace { action } => {
            handle_plugin_marketplace(&client, action).await?;
        }
        PluginAction::Update { name } => {
            handle_plugin_update(&client, name, &project_root).await?;
        }
        PluginAction::Enable { name } => {
            let msg = handle_plugin_toggle(&name, true).await?;
            println!("{}", msg);
        }
        PluginAction::Disable { name } => {
            let msg = handle_plugin_toggle(&name, false).await?;
            println!("{}", msg);
        }
    }
    Ok(())
}

/// 启用/禁用插件或技能
///
/// 状态持久化到 `~/.sinocode/disabled_plugins.json`（格式 `{"disabled": [...]}`）。
/// 启用：从 disabled 列表移除；禁用：加入 disabled 列表（去重）。
/// 仅修改持久化状态，运行时热加载由调用方（REPL 通过 `reload_plugin_runtime`）负责。
async fn handle_plugin_toggle(name: &str, enable: bool) -> anyhow::Result<String> {
    let mut disabled = sinocode_plugins::compat::load_disabled_plugins().await;
    let msg = if enable {
        let before = disabled.len();
        disabled.retain(|n| n != name);
        if disabled.len() == before {
            format!("✓ {} 已是启用状态", name)
        } else {
            format!("✓ 已启用: {}", name)
        }
    } else {
        if disabled.iter().any(|n| n == name) {
            format!("✓ {} 已是禁用状态", name)
        } else {
            disabled.push(name.to_string());
            format!("✓ 已禁用: {}", name)
        }
    };
    sinocode_plugins::compat::save_disabled_plugins(&disabled)
        .await
        .map_err(|e| anyhow::anyhow!("保存禁用状态失败: {}", e))?;
    Ok(msg)
}

/// 安装插件/技能
async fn handle_plugin_install(
    client: &MarketplaceClient,
    name: &str,
    git: bool,
    path: bool,
    scope: &str,
    project_root: &std::path::Path,
) -> anyhow::Result<sinocode_plugins::InstalledEntry> {
    println!("📦 安装: {} (作用域: {})", name, scope);

    let entry = if git {
        if !MarketplaceClient::check_git_available() {
            anyhow::bail!("系统未安装 git，无法从 Git URL 安装");
        }
        println!("  → 从 Git 克隆: {}", name);
        client
            .install_from_git(name, scope, Some(project_root))
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?
    } else if path {
        let src = std::path::Path::new(name);
        println!("  → 从本地路径复制: {}", name);
        client
            .install_from_path(src, scope, Some(project_root))
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?
    } else {
        // 市场安装：解析 name@marketplace
        let (skill_name, marketplace_name) = parse_market_ref(name);
        let config = MarketplaceConfig::load().await;
        let source = config.find(&marketplace_name).cloned().ok_or_else(|| {
            anyhow::anyhow!(
                "未找到市场源: {}（请先使用 `sinocode plugin marketplace add` 添加）",
                marketplace_name
            )
        })?;

        println!("  → 从市场 '{}' 拉取清单...", marketplace_name);
        let manifest = client
            .fetch_manifest(&source)
            .await
            .map_err(|e| anyhow::anyhow!("拉取市场清单失败: {}", e))?;

        let entry = manifest
            .skills
            .iter()
            .find(|s| s.name == skill_name)
            .ok_or_else(|| anyhow::anyhow!("市场中未找到技能: {}", skill_name))?
            .clone();

        println!("  → 安装: {} v{}", entry.name, entry.version);
        client
            .install_skill(&source, &entry, scope, Some(project_root))
            .await
            .map_err(|e| anyhow::anyhow!("{}", e))?
    };

    match entry.kind {
        sinocode_plugins::InstalledKind::Plugin => {
            println!("✓ 插件包已安装: {} → {}", entry.name, entry.path.display());
        }
        sinocode_plugins::InstalledKind::Skill => {
            println!("✓ 技能已安装: {} → {}", entry.name, entry.path.display());
        }
    }

    Ok(entry)
}

/// 卸载插件/技能
fn handle_plugin_uninstall(
    name: &str,
    scope: &str,
    project_root: &std::path::Path,
) -> anyhow::Result<()> {
    println!("🗑️  卸载: {} (作用域: {})", name, scope);

    // 优先检查 plugins/ 目录（完整插件包），再检查 skills/ 目录（独立技能）
    let plugin_dir =
        sinocode_plugins::marketplace::get_plugin_install_dir(scope, name, Some(project_root))
            .map_err(|e| anyhow::anyhow!("{}", e))?;
    let skill_dir = sinocode_plugins::marketplace::get_install_dir(scope, name, Some(project_root))
        .map_err(|e| anyhow::anyhow!("{}", e))?;

    let (install_dir, kind_label) = if plugin_dir.exists() {
        (plugin_dir, "插件包")
    } else if skill_dir.exists() {
        (skill_dir, "技能")
    } else {
        anyhow::bail!(
            "未找到 {} 在 {} 作用域的安装目录（已检查 plugins/ 和 skills/）",
            name,
            scope
        );
    };

    std::fs::remove_dir_all(&install_dir).map_err(|e| anyhow::anyhow!("删除目录失败: {}", e))?;
    println!("✓ {}卸载成功: {}", kind_label, install_dir.display());
    Ok(())
}

/// 列出已安装插件/技能
fn handle_plugin_list(project_root: &std::path::Path) -> anyhow::Result<()> {
    println!("📋 已安装插件/技能:\n");

    let mut found = false;

    // 列出用户级插件包（~/.sinocode/plugins/）
    if let Some(home) = dirs::home_dir() {
        let user_plugins_dir = home.join(".sinocode").join("plugins");
        if user_plugins_dir.exists() {
            let mut plugin_count = 0;
            if let Ok(entries) = std::fs::read_dir(&user_plugins_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() && sinocode_plugins::is_plugin_package(&path) {
                        if !found {
                            println!("【用户级 ~/.sinocode/plugins/】");
                        }
                        found = true;
                        plugin_count += 1;
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                        // R10-DEEP-024: load_from_dir 返回 PluginResult<Option<_>>
                        let version = match sinocode_plugins::PluginManifest::load_from_dir(&path) {
                            Ok(Some(m)) => format!(" v{}", m.version),
                            Ok(None) => String::new(),
                            Err(e) => {
                                eprintln!("  警告: 读取 {} 清单失败: {}", name, e);
                                String::new()
                            }
                        };
                        println!("  • [插件包] {}{}", name, version);
                    }
                }
            }
            if plugin_count > 0 {
                println!();
            }
        }
    }

    // 列出项目级插件包（.sinocode/plugins/）
    let project_plugins_dir = project_root.join(".sinocode").join("plugins");
    if project_plugins_dir.exists() {
        let mut plugin_count = 0;
        if let Ok(entries) = std::fs::read_dir(&project_plugins_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && sinocode_plugins::is_plugin_package(&path) {
                    if plugin_count == 0 {
                        println!("【项目级 .sinocode/plugins/】");
                    }
                    found = true;
                    plugin_count += 1;
                    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    // R10-DEEP-024: load_from_dir 返回 PluginResult<Option<_>>
                    let version = match sinocode_plugins::PluginManifest::load_from_dir(&path) {
                        Ok(Some(m)) => format!(" v{}", m.version),
                        Ok(None) => String::new(),
                        Err(e) => {
                            eprintln!("  警告: 读取 {} 清单失败: {}", name, e);
                            String::new()
                        }
                    };
                    println!("  • [插件包] {}{}", name, version);
                }
            }
        }
        if plugin_count > 0 {
            println!();
        }
    }

    // 列出用户级 Skills
    if let Some(home) = dirs::home_dir() {
        let user_skills_dir = home.join(".sinocode").join("skills");
        if user_skills_dir.exists() {
            println!("【用户级 ~/.sinocode/skills/】");
            if let Ok(entries) = std::fs::read_dir(&user_skills_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() && path.join("SKILL.md").exists() {
                        found = true;
                        println!(
                            "  • [技能] {}",
                            path.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                        );
                    }
                }
            }
            println!();
        }
    }

    // 列出项目级 Skills
    let project_skills_dir = project_root.join(".sinocode").join("skills");
    if project_skills_dir.exists() {
        println!("【项目级 .sinocode/skills/】");
        if let Ok(entries) = std::fs::read_dir(&project_skills_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && path.join("SKILL.md").exists() {
                    found = true;
                    println!(
                        "  • [技能] {}",
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                    );
                }
            }
        }
        println!();
    }

    if !found {
        println!("  （暂无已安装插件/技能）");
    }

    Ok(())
}

/// 搜索市场中的技能
async fn handle_plugin_search(client: &MarketplaceClient, query: &str) -> anyhow::Result<()> {
    println!("🔍 搜索: {}\n", query);

    let config = MarketplaceConfig::load().await;
    if config.marketplaces.is_empty() {
        anyhow::bail!("未配置任何市场源，请先使用 `sinocode plugin marketplace add` 添加");
    }

    let mut total_found = 0;
    for source in &config.marketplaces {
        println!("【市场: {}】", source.name);
        match client.fetch_manifest(source).await {
            Ok(manifest) => {
                let query_lower = query.to_lowercase();
                let matches: Vec<_> = manifest
                    .skills
                    .iter()
                    .filter(|s| {
                        s.name.to_lowercase().contains(&query_lower)
                            || s.description.to_lowercase().contains(&query_lower)
                            || s.tags
                                .iter()
                                .any(|t| t.to_lowercase().contains(&query_lower))
                    })
                    .collect();

                if matches.is_empty() {
                    println!("  （无匹配结果）\n");
                } else {
                    for entry in matches {
                        total_found += 1;
                        println!("  • {} v{}", entry.name, entry.version);
                        if !entry.description.is_empty() {
                            println!("    {}", entry.description);
                        }
                        if !entry.tags.is_empty() {
                            println!("    标签: {}", entry.tags.join(", "));
                        }
                        println!(
                            "    安装: sinocode plugin install {}@{}\n",
                            entry.name, source.name
                        );
                    }
                }
            }
            Err(e) => {
                println!("  ⚠ 拉取清单失败: {}\n", e);
            }
        }
    }

    println!("共找到 {} 个匹配结果", total_found);
    Ok(())
}

/// 市场管理
async fn handle_plugin_marketplace(
    client: &MarketplaceClient,
    action: MarketplaceAction,
) -> anyhow::Result<()> {
    match action {
        MarketplaceAction::Add { name, source } => {
            println!("➕ 添加市场源: {} → {}", name, source);
            let parsed = MarketplaceClient::parse_source(&name, &source)
                .map_err(|e| anyhow::anyhow!("解析市场源失败: {}", e))?;
            let mut config = MarketplaceConfig::load().await;
            config.add(parsed);
            config
                .save()
                .await
                .map_err(|e| anyhow::anyhow!("保存配置失败: {}", e))?;
            println!("✓ 市场源已添加: {}", name);
        }
        MarketplaceAction::List => {
            println!("📋 已配置的市场源:\n");
            let config = MarketplaceConfig::load().await;
            if config.marketplaces.is_empty() {
                println!("  （暂无市场源，使用 `sinocode plugin marketplace add` 添加）");
            } else {
                for source in &config.marketplaces {
                    println!("  • {} ({})", source.name, source.source_type);
                    println!("    源: {}", source.source);
                    println!("    URL: {}", source.url);
                    if !source.branch.is_empty() {
                        println!("    分支: {}", source.branch);
                    }
                    println!();
                }
            }
        }
        MarketplaceAction::Remove { name } => {
            println!("➖ 移除市场源: {}", name);
            let mut config = MarketplaceConfig::load().await;
            if config.remove(&name) {
                config
                    .save()
                    .await
                    .map_err(|e| anyhow::anyhow!("保存配置失败: {}", e))?;
                println!("✓ 市场源已移除: {}", name);
            } else {
                anyhow::bail!("未找到市场源: {}", name);
            }
        }
        MarketplaceAction::Update { name } => {
            println!("🔄 更新市场清单缓存");
            let mut config = MarketplaceConfig::load().await;
            let sources_to_update: Vec<_> = match &name {
                Some(n) => config.find(n).into_iter().cloned().collect(),
                None => config.marketplaces.clone(),
            };

            if sources_to_update.is_empty() {
                println!("  （无市场源需要更新）");
            } else {
                for source in &sources_to_update {
                    match client.fetch_manifest(source).await {
                        Ok(manifest) => {
                            config.touch(&source.name);
                            println!("✓ {}: {} 个技能", source.name, manifest.skills.len());
                        }
                        Err(e) => {
                            println!("⚠ {}: {}", source.name, e);
                        }
                    }
                }
                config
                    .save()
                    .await
                    .map_err(|e| anyhow::anyhow!("保存配置失败: {}", e))?;
            }
        }
    }
    Ok(())
}

/// 更新已安装的插件/技能
///
/// 在所有已配置的市场源中搜索同名条目，找到后卸载旧版本并重新安装最新版本。
/// 若无法在任何市场找到，提示用户手动指定来源。
async fn handle_plugin_update(
    client: &MarketplaceClient,
    name: Option<String>,
    project_root: &std::path::Path,
) -> anyhow::Result<()> {
    let config = MarketplaceConfig::load().await;
    if config.marketplaces.is_empty() {
        anyhow::bail!("未配置任何市场源，无法更新");
    }

    let names_to_update: Vec<String> = match &name {
        Some(n) => vec![n.clone()],
        None => {
            // 收集所有已安装的插件包和技能名
            let mut names = Vec::new();
            for scope in &["user", "project"] {
                for kind_dir in &["plugins", "skills"] {
                    let base = if *scope == "user" {
                        dirs::home_dir().map(|h| h.join(".sinocode"))
                    } else {
                        Some(project_root.join(".sinocode"))
                    };
                    if let Some(base) = base {
                        let dir = base.join(kind_dir);
                        if dir.exists() {
                            if let Ok(entries) = std::fs::read_dir(&dir) {
                                for entry in entries.flatten() {
                                    if entry.path().is_dir() {
                                        if let Some(n) = entry.file_name().to_str() {
                                            names.push(n.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if names.is_empty() {
                println!("  （暂无已安装的插件/技能可更新）");
                return Ok(());
            }
            names
        }
    };

    for target_name in &names_to_update {
        println!("🔄 更新: {}", target_name);

        // 在所有市场源中搜索同名条目
        let mut found_entry: Option<(
            sinocode_plugins::MarketplaceSource,
            sinocode_plugins::MarketplaceSkillEntry,
        )> = None;
        for source in &config.marketplaces {
            match client.fetch_manifest(source).await {
                Ok(manifest) => {
                    if let Some(entry) = manifest.skills.iter().find(|s| s.name == *target_name) {
                        found_entry = Some((source.clone(), entry.clone()));
                        break;
                    }
                }
                Err(e) => {
                    println!("  ⚠ 无法从市场 {} 拉取清单: {}", source.name, e);
                }
            }
        }

        let (source, entry) = match found_entry {
            Some(found) => found,
            None => {
                println!("  ⚠ 未在任何市场源中找到 {}，无法自动更新", target_name);
                println!("    请手动卸载后用 /plugin install <name>@<marketplace> 重新安装");
                continue;
            }
        };

        // 卸载旧版本（尝试 user 和 project 作用域）
        let uninstalled = handle_plugin_uninstall(target_name, "user", project_root).is_ok()
            || handle_plugin_uninstall(target_name, "project", project_root).is_ok();

        if !uninstalled {
            println!("  ⚠ 旧版本卸载失败，跳过更新");
            continue;
        }

        // 重新安装最新版本
        match client
            .install_skill(&source, &entry, "user", Some(project_root))
            .await
        {
            Ok(installed) => {
                let kind_label = match installed.kind {
                    sinocode_plugins::InstalledKind::Plugin => "插件包",
                    sinocode_plugins::InstalledKind::Skill => "技能",
                };
                println!(
                    "  ✓ {}已更新: {} → {}",
                    kind_label,
                    installed.name,
                    installed.path.display()
                );
            }
            Err(e) => {
                println!("  ⚠ 重新安装失败: {}", e);
            }
        }
    }

    Ok(())
}

/// 解析 <skill>@<marketplace> 格式的引用
///
/// 返回 (skill_name, marketplace_name)
/// 如果没有 @，则默认使用 "anthropic-official" 市场
/// R16-DEEP-029: 默认市场从 sinocode-official（指向不存在的仓库）改为 anthropic-official
fn parse_market_ref(input: &str) -> (String, String) {
    if let Some(idx) = input.find('@') {
        let skill = input[..idx].to_string();
        let marketplace = input[idx + 1..].to_string();
        (skill, marketplace)
    } else {
        (input.to_string(), "anthropic-official".to_string())
    }
}

/// 处理会话子命令
fn handle_session(action: SessionAction) -> anyhow::Result<()> {
    match action {
        SessionAction::List => {
            match SessionStore::default_path() {
                Ok(store) => {
                    // 使用 block_on 来运行异步操作
                    let rt = tokio::runtime::Runtime::new()?;
                    match rt.block_on(store.list()) {
                        Ok(sessions) => {
                            if sessions.is_empty() {
                                println!("📋 历史会话: (暂无)");
                            } else {
                                println!("📋 历史会话 (共 {} 个):", sessions.len());
                                println!(
                                    "{:<36} {:<20} {:<8} {:<15} 标题",
                                    "ID", "更新时间", "消息数", "状态"
                                );
                                println!("{}", "─".repeat(100));
                                for s in &sessions {
                                    let time_str = s.updated_at.format("%m-%d %H:%M").to_string();
                                    let title = s.title.as_deref().unwrap_or("未命名");
                                    println!(
                                        "{:<36} {:<20} {:<8} {:<15} {}",
                                        s.id,
                                        time_str,
                                        s.message_count,
                                        format!("{:?}", s.status),
                                        title
                                    );
                                }
                                println!();
                                println!("使用 sinocode --resume <ID> 恢复会话");
                            }
                        }
                        Err(e) => println!("[错误] 列出会话失败: {}", e),
                    }
                }
                Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
            }
        }
        SessionAction::Delete { id } => match SessionStore::default_path() {
            Ok(store) => {
                let rt = tokio::runtime::Runtime::new()?;
                match rt.block_on(store.delete(&id)) {
                    Ok(()) => println!("🗑️ 已删除会话: {}", id),
                    Err(e) => println!("[错误] 删除会话失败: {}", e),
                }
            }
            Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
        },
        SessionAction::Export { id, format } => {
            let fmt = format.unwrap_or_else(|| "json".to_string());
            match SessionStore::default_path() {
                Ok(store) => {
                    let rt = tokio::runtime::Runtime::new()?;
                    match rt.block_on(store.load(&id)) {
                        Ok(data) => match fmt.as_str() {
                            "markdown" | "md" => {
                                let md = SessionStore::export_markdown(&data);
                                println!("{}", md);
                            }
                            _ => match SessionStore::export_json(&data) {
                                Ok(json) => println!("{}", json),
                                Err(e) => println!("[错误] 导出失败: {}", e),
                            },
                        },
                        Err(e) => println!("[错误] 加载会话失败: {}", e),
                    }
                }
                Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
            }
        }
    }
    Ok(())
}

/// 显示版本信息
fn handle_version() -> anyhow::Result<()> {
    println!("SinoCode v{}", env!("CARGO_PKG_VERSION"));
    println!("许可证: Apache License 2.0");
    println!();
    println!("核心引擎: sinocode-core v{}", env!("CARGO_PKG_VERSION"));
    println!("模型层: sinocode-models v{}", env!("CARGO_PKG_VERSION"));
    println!("工具系统: sinocode-tools v{}", env!("CARGO_PKG_VERSION"));
    println!("安全沙箱: sinocode-sandbox v{}", env!("CARGO_PKG_VERSION"));
    println!("插件系统: sinocode-plugins v{}", env!("CARGO_PKG_VERSION"));
    println!();
    println!("SinoCode - 中国人的编码神器");
    Ok(())
}

/// 显示帮助
fn handle_help() -> anyhow::Result<()> {
    println!("SinoCode - 使用帮助");
    println!();
    println!("基本用法:");
    println!("  sinocode                             交互模式");
    println!("  sinocode -p \"修复所有 clippy 警告\"   非交互模式");
    println!("  sinocode -m \"消息\"                  单次任务模式");
    println!("  sinocode --stdin                     从标准输入读取（管道模式）");
    println!("  sinocode -e fast -p \"解释这个函数\"  快速模式");
    println!("  sinocode --plan                      Plan 模式（只读）");
    println!("  sinocode --model minimax-m2.5          指定模型");
    println!("  sinocode --oss                       使用本地模型");
    println!("  sinocode -o json -p \"查询状态\"      JSON 输出");
    println!();
    println!("选项:");
    println!("  -m, --message <MSG>     用户消息（非交互模式）");
    println!("  -p, --prompt <MSG>      非交互模式，执行提示词后退出");
    println!("  --stdin                 从标准输入读取提示词（用于管道）");
    println!("  -o, --output-format <F> 输出格式: text | json | json-stream | quiet [默认: text]");
    println!("  -e, --effort <LEVEL>    努力级别: fast | normal | high | ultra");
    println!("  -P, --project <PATH>    项目路径");
    println!("  --model <MODEL>         指定模型");
    println!("  --plan                  Plan 模式（只读）");
    println!("  --headless <PROMPT>     Headless 非交互执行");
    println!("  --resume <SESSION>      恢复指定会话");
    println!("  -v, --verbose           详细输出");
    println!("  --version               版本信息");
    println!("  -h, --help              帮助信息");
    println!();
    println!("示例:");
    println!("  sinocode                             交互模式");
    println!("  sinocode -p \"修复所有 clippy 警告\"   非交互模式");
    println!("  git diff | sinocode --stdin          管道模式");
    println!("  sinocode -e fast -p \"解释这个函数\"   快速模式");
    println!();
    println!("子命令:");
    println!("  sinocode config             配置管理");
    println!("  sinocode plugin             插件管理");
    println!("  sinocode session            会话管理");
    println!("  sinocode doctor             诊断检查");
    println!("  sinocode models             列出可用模型");
    println!("  sinocode tools              列出已注册工具");
    println!("  sinocode completions <SHELL> 生成 Shell 补全脚本");
    println!();
    println!("交互命令:");
    println!("  /help            显示帮助");
    println!("  /exit            退出");
    println!("  /model <name>    切换模型");
    println!("  /models          列出所有可用模型");
    println!("  /plan            切换 Plan 模式");
    println!("  /fast            快速模式（更快、更便宜）");
    println!("  /normal          标准模式（默认）");
    println!("  /high            高级模式（更强、更全面）");
    println!("  /ultra           超级模式（动态工作流、并行子代理）");
    println!("  /compact         压缩上下文");
    println!("  /recap           生成会话回顾摘要");
    println!("  /status          显示状态");
    println!("  /clear           清空对话");
    println!("  /rewind [n|last] 回滚到指定检查点");
    println!("  /undo            撤销最近一次写操作");
    println!("  /redo            重做最近一次被撤销的操作");
    println!("  /batch t1 | t2   并行执行多个任务");
    println!("  /checkpoints     列出所有检查点");
    println!("  /skills          列出已安装技能");
    println!("  /plugin ...      插件/技能市场管理（search/install/list）");
    println!();
    println!("消息中的 @ 引用（发送时自动展开注入当轮上下文）:");
    println!("  @skill:<名称>    显式要求模型使用某技能（名称用 /skills 查询）");
    println!("  @file:<路径>     附带文件全文   @folder:<路径>  递归附带目录");
    println!("  @symbol:<符号>   附带符号定义   @docs:<关键词>  附带文档段落");
    println!("  @url:<网址>      抓取网页内容   @image:<路径>  附带图片（需多模态模型）");
    println!();
    println!("更多信息: https://github.com/sinocode-community/sinocode");
    Ok(())
}

/// 处理 completions 子命令：生成 Shell 补全脚本
///
/// 支持 bash、zsh、fish、powershell、elvish 五种 Shell。
/// 生成的脚本输出到标准输出，用户可重定向到对应 Shell 的补全脚本目录。
fn handle_completions(shell: String) -> anyhow::Result<()> {
    use clap::CommandFactory;
    use clap_complete::Shell;

    let shell_lower = shell.to_lowercase();
    let target_shell = match shell_lower.as_str() {
        "bash" => Shell::Bash,
        "zsh" => Shell::Zsh,
        "fish" => Shell::Fish,
        "powershell" | "pwsh" => Shell::PowerShell,
        "elvish" => Shell::Elvish,
        other => {
            anyhow::bail!(
                "不支持的 Shell 类型: {}\n支持的 Shell: bash, zsh, fish, powershell, elvish",
                other
            );
        }
    };

    let mut cmd = Cli::command();
    let bin_name = "sinocode".to_string();
    clap_complete::generate(target_shell, &mut cmd, &bin_name, &mut std::io::stdout());

    eprintln!();
    eprintln!("# ──────────────────────────────────────────────────────────");
    eprintln!("# Shell 补全脚本已生成（输出到 stdout）");
    eprintln!("# 安装方式（{shell}）：", shell = shell_lower);
    match shell_lower.as_str() {
        "bash" => {
            eprintln!("#   sinocode completions bash | sudo tee /etc/bash_completion.d/sinocode > /dev/null");
            eprintln!("#   或写入 ~/.local/share/bash-completion/completions/sinocode");
            eprintln!("#   然后执行: source ~/.bashrc  (或重新打开终端)");
        }
        "zsh" => {
            eprintln!("#   sinocode completions zsh > \"${{fpath[1]}}/_sinocode\"");
            eprintln!("#   或放入 ~/.zsh/completions/_sinocode 并确保该目录在 fpath 中");
            eprintln!("#   然后执行: exec zsh  (重启 shell)");
        }
        "fish" => {
            eprintln!("#   sinocode completions fish > ~/.config/fish/completions/sinocode.fish");
            eprintln!("#   然后执行: exec fish  (重启 shell)");
        }
        "powershell" | "pwsh" => {
            eprintln!("#   sinocode completions powershell | Out-String | Invoke-Expression");
            eprintln!("#   永久安装: 将上述输出追加到 $PROFILE 文件中");
        }
        "elvish" => {
            eprintln!("#   sinocode completions elvish >> ~/.config/elvish/rc.elv");
        }
        _ => {}
    }
    eprintln!("# ──────────────────────────────────────────────────────────");
    Ok(())
}

/// 处理 doctor 诊断命令
fn handle_doctor() -> anyhow::Result<()> {
    println!("SinoCode 诊断检查\n");

    let mut all_ok = true;
    let config = SinoCodeConfig::load();

    // 检查 1: 配置文件
    match SinoCodeConfig::find_config_file() {
        Some(path) => println!("[OK] 配置文件: {}", path.display()),
        None => {
            println!("[!!] 未找到配置文件，使用默认配置");
            all_ok = false;
        }
    }

    // 检查 2: API Key
    if config.general.providers.is_empty() {
        // 没有配置 providers，检查默认提供商的 API Key
        let key_status = config.get_api_key(&config.general.default_provider);
        match key_status {
            Some(_) => println!(
                "[OK] 提供商 {} API Key: 已设置",
                config.general.default_provider
            ),
            None => {
                println!(
                    "[!!] 提供商 {} API Key: 未设置",
                    config.general.default_provider
                );
                all_ok = false;
            }
        }
    } else {
        for p in &config.general.providers {
            let key_status = config.get_api_key(&p.name);
            match key_status {
                Some(_) => println!(
                    "[OK] 提供商 {} ({}) API Key: 已设置",
                    p.name, p.provider_type
                ),
                None => {
                    println!(
                        "[!!] 提供商 {} ({}) API Key: 未设置",
                        p.name, p.provider_type
                    );
                    all_ok = false;
                }
            }
        }
    }

    // 检查 3: 网络连通性 - 尝试创建 reqwest 客户端
    match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(_) => println!("[OK] HTTP 客户端可用"),
        Err(e) => {
            println!("[!!] HTTP 客户端创建失败: {}", e);
            all_ok = false;
        }
    }

    // 检查 4: Git
    // 使用同步方式检查，因为 handle_doctor 不是 async 函数
    let mut git_cmd = std::process::Command::new("git");
    git_cmd.arg("--version");
    // R8.3e: Windows 上隐藏控制台窗口
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        git_cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    match git_cmd.output() {
        Ok(output) => {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
            println!("[OK] Git: {}", version);
        }
        Err(_) => {
            println!("[!!] Git 未安装或不在 PATH 中");
            all_ok = false;
        }
    }

    // 检查 5: 工作目录
    println!(
        "[OK] 工作目录: {}",
        std::env::current_dir().unwrap_or_default().display()
    );

    // 检查 6: 工具注册
    let registry = ToolRegistry::default();
    println!("[OK] 已注册工具: {} 个", registry.all().len());

    // 检查 7: 默认模型
    println!("[OK] 默认模型: {}", config.general.default_model);

    println!();
    if all_ok {
        println!("所有检查通过！SinoCode 已准备就绪。");
    } else {
        println!("部分检查未通过，请根据上述提示修复。");
    }

    Ok(())
}

/// 处理 models 命令
fn handle_models() -> anyhow::Result<()> {
    let config = SinoCodeConfig::load();

    println!("可用模型:\n");

    if config.general.providers.is_empty() {
        // 没有配置 providers，显示默认提供商信息
        println!("  提供商: {} (默认)", config.general.default_provider);
        println!("    默认模型: {}", config.general.default_model);
        println!("\n切换模型命令: /model <模型名>");
    } else {
        for entry in &config.general.providers {
            println!("  提供商: {} (类型: {})", entry.name, entry.provider_type);
            println!("    默认模型: {}", entry.model);
            if let Some(ref base_url) = entry.base_url {
                println!("    基础 URL: {}", base_url);
            }
            // R21-CLI-FIX: 显示提供商可用的所有模型
            if !entry.available_models.is_empty() {
                println!("    可用模型:");
                for m in &entry.available_models {
                    let marker = if m == &entry.model { " (默认)" } else { "" };
                    println!("      - {}{}", m, marker);
                }
            }
        }
    }

    println!("\n默认模型: {}", config.general.default_model);
    println!("默认提供商: {}", config.general.default_provider);
    println!("\n切换模型命令示例:");
    println!("  /model minimax-m2.5        (设置当前会话使用的模型)");
    println!("  /set model glm-5-base      (永久修改默认模型)");
    Ok(())
}

/// 处理 tools 命令
fn handle_tools() -> anyhow::Result<()> {
    let registry = ToolRegistry::default();
    let all_tools = registry.all();

    println!("已注册工具 ({} 个):\n", all_tools.len());

    // 按分类分组
    let categories = [
        ("FileSystem", "文件系统"),
        ("Command", "命令执行"),
        ("Git", "Git 版本控制"),
        ("Network", "网络操作"),
        ("CodeAnalysis", "代码分析"),
        ("System", "系统信息"),
        ("ProjectManagement", "项目管理"),
        ("UserInteraction", "用户交互"),
    ];

    for (cat_key, cat_name) in &categories {
        let tools: Vec<_> = all_tools
            .iter()
            .filter(|t| format!("{:?}", t.category) == *cat_key)
            .collect();
        if !tools.is_empty() {
            println!("[{}]", cat_name);
            for tool in tools {
                let risk = format!("{:?}", tool.risk_level);
                let parallel = if tool.parallelizable {
                    "可并发"
                } else {
                    "串行"
                };
                println!(
                    "  {:<24} {:<10} {:<8} {}",
                    tool.name, risk, parallel, tool.description
                );
            }
            println!();
        }
    }

    // 显示自定义分类的工具（如果有）
    let custom_tools: Vec<_> = all_tools
        .iter()
        .filter(|t| matches!(t.category, sinocode_tools::types::ToolCategory::Custom(_)))
        .collect();
    if !custom_tools.is_empty() {
        println!("[自定义]");
        for tool in custom_tools {
            let risk = format!("{:?}", tool.risk_level);
            let parallel = if tool.parallelizable {
                "可并发"
            } else {
                "串行"
            };
            println!(
                "  {:<24} {:<10} {:<8} {}",
                tool.name, risk, parallel, tool.description
            );
        }
        println!();
    }

    Ok(())
}

// =============================================================================
// M15 修复：日志文件大小限制 + 轮转 + 旧日志清理
// =============================================================================

/// 清理超过指定天数的旧日志文件
///
/// 借鉴 jcode `cleanup_old_logs_in` 的安全策略：
/// 1. 严格限定文件名前缀 `sinocode-` 和扩展名 `.log`（含轮转后缀 `.log.N`）
/// 2. 验证日期部分为合法 `YYYY-MM-DD` 格式，避免误删非日志文件
/// 3. 验证条目为文件而非目录，避免误删同名子目录
/// 4. 使用日期字符串字典序比较（ISO 日期格式天然支持）
fn cleanup_old_logs(log_dir: &std::path::Path, max_age_days: i64) {
    let cutoff = chrono::Local::now() - chrono::Duration::days(max_age_days);
    let cutoff_str = cutoff.format("%Y-%m-%d").to_string();

    if let Ok(entries) = std::fs::read_dir(log_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();

            // 严格限定前缀：必须是 sinocode- 开头
            if !name_str.starts_with("sinocode-") {
                continue;
            }

            // 验证条目是文件而非目录
            // 借鉴 jcode：避免误删同目录下的 memory/ 等子目录
            if !entry.metadata().map(|m| m.is_file()).unwrap_or(false) {
                continue;
            }

            // 提取日期部分并验证格式
            if let Some(date_part) = name_str.strip_prefix("sinocode-") {
                let date_str: String = date_part.chars().take_while(|c| *c != '.').collect();
                // 验证日期格式为 YYYY-MM-DD（10 字符，第 5 和第 8 位为 '-'，其余为数字）
                // 这同时过滤掉非日志文件（如 events-*.jsonl、notes-*.txt 等）
                if !is_valid_iso_date(&date_str) {
                    continue;
                }
                // 字符串比较：YYYY-MM-DD 格式可直接字典序比较
                if date_str < cutoff_str {
                    let _ = std::fs::remove_file(entry.path());
                    tracing::debug!("清理旧日志: {}", name_str);
                }
            }
        }
    }
}

/// 验证字符串是否为合法的 ISO 日期格式 `YYYY-MM-DD`。
///
/// 仅做格式校验（4 位数字-2 位数字-2 位数字），不校验日期合法性
/// （如 2026-02-30 也会通过），因为清理逻辑用的是字典序比较，
/// 格式合法但日期非法的文件名不会影响正确文件的清理。
fn is_valid_iso_date(s: &str) -> bool {
    s.len() == 10
        && s.as_bytes()[4] == b'-'
        && s.as_bytes()[7] == b'-'
        && s.as_bytes()[0..4].iter().all(|b| b.is_ascii_digit())
        && s.as_bytes()[5..7].iter().all(|b| b.is_ascii_digit())
        && s.as_bytes()[8..10].iter().all(|b| b.is_ascii_digit())
}

/// 轮转日志文件：sinocode-YYYY-MM-DD.log → .1.log, .1.log → .2.log, ...
/// 保留最多 max_rotations 份轮转文件，超过的删除最旧的
fn rotate_log(log_dir: &std::path::Path, base_name: &str, max_rotations: usize) {
    // 从最旧的开始删除
    for i in (1..=max_rotations).rev() {
        let path = log_dir.join(format!("{}.{}", base_name, i));
        if path.exists() {
            if i == max_rotations {
                let _ = std::fs::remove_file(&path);
            } else {
                let next = log_dir.join(format!("{}.{}", base_name, i + 1));
                let _ = std::fs::rename(&path, &next);
            }
        }
    }
    // 当前日志文件轮转为 .1.log
    let current = log_dir.join(base_name);
    let rotated = log_dir.join(format!("{}.1", base_name));
    let _ = std::fs::rename(&current, &rotated);
}

/// 包装日志文件写入器，当文件超过大小限制时自动轮转
struct LogWriter {
    file: std::sync::Mutex<std::fs::File>,
    path: std::path::PathBuf,
    max_size: u64,
    max_rotations: usize,
}

impl LogWriter {
    fn new(
        file: std::fs::File,
        path: std::path::PathBuf,
        max_size: u64,
        max_rotations: usize,
    ) -> Self {
        Self {
            file: std::sync::Mutex::new(file),
            path,
            max_size,
            max_rotations,
        }
    }

    fn maybe_rotate(&self) {
        let Ok(file) = self.file.lock() else { return };
        if let Ok(metadata) = file.metadata() {
            if metadata.len() >= self.max_size {
                drop(file);
                // 释放锁后执行轮转
                let base_name = self
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("sinocode.log");
                let parent = self
                    .path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."));
                rotate_log(parent, base_name, self.max_rotations);
                // 重新打开文件
                if let Ok(new_file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                {
                    if let Ok(mut guard) = self.file.lock() {
                        *guard = new_file;
                    }
                }
            }
        }
    }
}

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // 检查是否需要轮转（每 4KB 检查一次以减少开销）
        if buf.len() >= 4096 {
            self.maybe_rotate();
        }
        let mut guard = self
            .file
            .lock()
            .map_err(|_| std::io::Error::other("日志锁获取失败"))?;
        guard.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut guard = self
            .file
            .lock()
            .map_err(|_| std::io::Error::other("日志锁获取失败"))?;
        guard.flush()
    }
}

// =============================================================================
// v1.0.418：日志落盘前的 URL query 脱敏
// =============================================================================
// 背景：`sinocode_models::provider::mask_url_secrets` 只在 provider 的**错误构造点**
// 调用，且依赖一份"已知敏感参数名"清单。任何新增 provider、或把 URL 塞进
// `tracing::info!("{:?}", …)` 的地方，都会绕过它。Gemini 的 `key=` 参数此前
// 就因此把真实 API Key 落进了 ~/.sinocode/logs/。
//
// 做法：在**日志写入层**统一抹掉 URL 的整段 query。`redact_url_queries` 不依赖
// 参数名清单，所以能兜住清单里没有、以后也不会加进去的所有敏感参数。
//
// 只做 URL 脱敏，**不**调用 `log_redact::sanitize_log_value`——它会把内容截断到
// 160 字符，那是给结构化字段值设计的，用在日志行上会毁掉诊断信息。
//
// 为什么按 flush 边界而不是 write 边界处理：tracing 的 fmt layer 在每个事件
// 写完后调用 flush，按 flush 冲刷能拿到**完整行**。若按 write 处理，缓冲区
// 恰好从 URL 中间切断时就会漏掉密钥（切在 `?` 之前则完全失效），
// 强行处理还会切坏跨块的多字节 UTF-8 字符。

/// 单次 flush 前最多缓冲的字节数。超过则强制冲刷，避免异常情况下无限增长。
const REDACT_BUFFER_MAX: usize = 64 * 1024;

/// 包装任意 writer，在冲刷前对完整行做 URL query 脱敏。
struct RedactingWriter<W> {
    inner: W,
    buf: Vec<u8>,
}

impl<W: std::io::Write> RedactingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            buf: Vec::new(),
        }
    }

    /// 对缓冲内容逐行脱敏后写入内层，并清空缓冲。
    fn flush_sanitized(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        // 非 UTF-8 用有损转换兜底：日志不应因为一个坏字节而整体丢失
        let text = String::from_utf8_lossy(&self.buf);
        let redacted: String = text
            .split_inclusive('\n')
            .map(sinocode_core::log_redact::redact_url_queries)
            .collect();
        self.buf.clear();
        self.inner.write_all(redacted.as_bytes())
    }
}

impl<W: std::io::Write> std::io::Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(buf);
        if self.buf.len() >= REDACT_BUFFER_MAX {
            self.flush_sanitized()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_sanitized()?;
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_valid_iso_date_accepts_valid_dates() {
        assert!(is_valid_iso_date("2026-07-24"));
        assert!(is_valid_iso_date("2000-01-01"));
        assert!(is_valid_iso_date("9999-12-31"));    }

    #[test]
    fn is_valid_iso_date_rejects_invalid_formats() {
        assert!(!is_valid_iso_date("2026-7-24")); // 月份不是 2 位
        assert!(!is_valid_iso_date("2026/07/24")); // 分隔符错误
        assert!(!is_valid_iso_date("20260724")); // 无分隔符
        assert!(!is_valid_iso_date("abcd-ef-gh")); // 非数字
        assert!(!is_valid_iso_date("")); // 空串
        assert!(!is_valid_iso_date("2026-07-24-extra")); // 过长
        assert!(!is_valid_iso_date("events-2026-07-24")); // 前缀不对
    }

    #[test]
    fn cleanup_old_logs_preserves_non_log_files() {
        // 借鉴 jcode cleanup_removes_only_old_jcode_logs 测试：
        // 验证清理逻辑不会误删同目录下的非日志数据
        use std::fs;
        use std::time::SystemTime;

        let dir = std::env::temp_dir().join(format!(
            "sinocode-log-cleanup-test-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("create temp log dir");

        // 旧日期格式的日志文件 - 应被删除
        let old_log = dir.join("sinocode-2000-01-01.log");
        fs::write(&old_log, "x").unwrap();

        // 新日期格式的日志文件 - 应保留
        let new_log = dir.join("sinocode-2099-01-01.log");
        fs::write(&new_log, "x").unwrap();

        // 非日志数据 - 应保留（即使日期很旧）
        let old_memory = dir.join("memory-events-2000-01-01.jsonl");
        fs::write(&old_memory, "x").unwrap();

        // 无效日期格式的 sinocode- 前缀文件 - 应保留
        let invalid = dir.join("sinocode-config.json");
        fs::write(&invalid, "x").unwrap();

        // 子目录 - 应保留
        let subdir = dir.join("sinocode-backup");
        fs::create_dir_all(&subdir).unwrap();

        // 用 7 天作为阈值
        cleanup_old_logs(&dir, 7);

        assert!(!old_log.exists(), "旧日志应被删除");
        assert!(new_log.exists(), "新日志应保留");
        assert!(old_memory.exists(), "memory-events 应保留");
        assert!(invalid.exists(), "非日期格式文件应保留");
        assert!(subdir.is_dir(), "子目录应保留");

        fs::remove_dir_all(&dir).ok();
    }

    // =================================================================
    // v1.0.418：RedactingWriter 日志落盘脱敏
    // =================================================================

    // 测试里要用 write_all/flush；main.rs 顶部未 `use std::io::Write`
    // （生产代码一律走全限定路径），故在此显式引入。
    use std::io::Write as _;

    /// 收集写入内容的测试用 writer。
    #[derive(Default)]
    struct SharedBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn drained(shared: &SharedBuf) -> String {
        String::from_utf8(shared.0.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn redacting_writer_strips_url_query_on_flush() {
        let shared = SharedBuf::default();
        let mut w = RedactingWriter::new(SharedBuf(shared.0.clone()));
        w.write_all(
            b"2026-10-02 request failed: https://generativelanguage.googleapis.com/v1?alt=sse&key=AIzaSyREAL\n",
        )
        .unwrap();
        w.flush().unwrap();

        let out = drained(&shared);
        assert!(
            !out.contains("AIzaSyREAL"),
            "Gemini key 不得原样落盘，实际: {}",
            out
        );
        assert!(
            out.contains("?<redacted>"),
            "应替换为整段 query 脱敏标记，实际: {}",
            out
        );
        assert!(out.contains("2026-10-02 request failed:"), "前缀应保留: {}", out);
    }

    #[test]
    fn redacting_writer_handles_split_writes_across_line_boundary() {
        // 这是「按 flush 而非按 write 脱敏」的核心理由：
        // URL 被切成两次 write，若按 write 处理就会漏掉密钥。
        let shared = SharedBuf::default();
        let mut w = RedactingWriter::new(SharedBuf(shared.0.clone()));
        w.write_all(b"url=https://api.example.com/v1/models?key=SPLIT-").unwrap();
        w.write_all(b"SECRET-TAIL rest\n").unwrap();
        w.flush().unwrap();

        let out = drained(&shared);
        assert!(
            !out.contains("SPLIT-") && !out.contains("SECRET-TAIL"),
            "跨 write 切开的 URL 仍必须被脱敏，实际: {}",
            out
        );
        assert!(out.contains("rest"), "URL 之后的正文应保留: {}", out);
    }

    #[test]
    fn redacting_writer_preserves_multi_line_and_non_url_text() {
        let shared = SharedBuf::default();
        let mut w = RedactingWriter::new(SharedBuf(shared.0.clone()));
        let msg = "line1 plain text 中文日志\nline2 no url here\nline3 https://h/x?a=1&b=2\n";
        w.write_all(msg.as_bytes()).unwrap();
        w.flush().unwrap();

        let out = drained(&shared);
        assert!(out.contains("line1 plain text 中文日志"), "中文与普通文本应保留: {}", out);
        assert!(out.contains("line2 no url here"), "多行应逐行保留: {}", out);
        assert!(!out.contains("a=1&b=2"), "URL query 应被脱敏: {}", out);
        // 行数不应变化
        assert_eq!(out.lines().count(), 3, "行数不应改变: {}", out);
    }

    #[test]
    fn redacting_writer_keeps_url_without_query_intact() {
        let shared = SharedBuf::default();
        let mut w = RedactingWriter::new(SharedBuf(shared.0.clone()));
        w.write_all(b"see https://example.com/docs for details\n").unwrap();
        w.flush().unwrap();

        let out = drained(&shared);
        assert_eq!(
            out.trim_end(),
            "see https://example.com/docs for details",
            "无 query 的 URL 不应被改动"
        );
    }

    // ── @image: 引用提取（v1.0.463 CLI 多模态输入）──

    #[test]
    fn extract_image_references_passes_through_plain_text() {
        let dir = std::env::temp_dir();
        let (text, images, errors) =
            ReplSession::extract_image_references("普通消息，没有图片引用", &dir);
        assert_eq!(text, "普通消息，没有图片引用");
        assert!(images.is_empty());
        assert!(errors.is_empty());
    }

    #[test]
    fn extract_image_references_loads_images_and_strips_markers() {
        use base64::Engine as _;
        let tmp = tempfile::tempdir().unwrap();
        // 造一张 1x1 png（任意字节即可，提取层不做图片解码校验）
        let png = tmp.path().join("shot.png");
        std::fs::write(&png, b"fake-png-bytes").unwrap();

        let msg = "请看 @image:shot.png 这张图".to_string();
        let (text, images, errors) =
            ReplSession::extract_image_references(&msg, tmp.path());

        assert!(errors.is_empty(), "不应有错误: {:?}", errors);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].0, "image/png");
        assert_eq!(
            images[0].1,
            base64::engine::general_purpose::STANDARD.encode(b"fake-png-bytes")
        );
        // 标记（连同其前导空格）被整体移除，正文文字保留
        assert_eq!(text, "请看 这张图");
        assert!(!text.contains("@image:"));
    }

    #[test]
    fn extract_image_references_reports_missing_file_and_bad_ext() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("notes.txt"), b"x").unwrap();

        let msg = "@image:missing.png @image:notes.txt";
        let (text, images, errors) =
            ReplSession::extract_image_references(msg, tmp.path());

        assert!(images.is_empty());
        assert_eq!(errors.len(), 2);
        assert!(errors[0].contains("读取失败"), "{}", errors[0]);
        assert!(errors[1].contains("不支持的图片格式"), "{}", errors[1]);
        // 两个标记都应从正文移除
        assert!(!text.contains("@image:"), "{}", text);
    }
}
