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
use futures::StreamExt;
use sinocode_core::agent::{
    AgentLoop, AgentLoopConfig, AgentOutput, AgentStreamEvent, ApprovalDecision, ReviewDimension,
    ReviewResult, SimplifyResult,
};
use sinocode_core::ambient::{
    list_active_sessions, start_ambient, status_report, stop_ambient, AmbientConfig,
    AmbientSafetyLimits, AmbientSchedule,
};
use sinocode_core::checkpoint::CheckpointManager;
use sinocode_core::config::OutputStyle;
use sinocode_core::config::SinoCodeConfig;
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
use sinocode_plugins::marketplace::{MarketplaceClient, MarketplaceConfig, UpdateOutcome};
use sinocode_plugins::runtime::{PluginRuntime, PluginRuntimeSkillLoader};
use sinocode_plugins::subagents::CustomAgent;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::mcp::{McpClient, McpServerConfig, McpTransportConfig};
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::CustomToolConfig;
use sinocode_tools::types::PermissionRules;
use sinocode_tools::types::ToolContext;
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
mod headless_adapter;
mod input_reader;
mod pixel_logo;
mod provider_cmd;
mod provider_factory;
mod rpc_mode;
mod spinner;
mod subagent_worker;
mod tui;
mod tui_edit;
mod updater;

// =============================================================================
// 子模块组织（拆分自原单文件 main.rs，约 9700 行）
// =============================================================================

pub(crate) mod cli_args;
mod commands;
mod formatter;
mod interactive;
mod logging;
mod markdown_table;
mod repl;
mod runtime;
mod schedule_cmd;
mod session_auto_title;
mod slash;
mod syntax_highlight;
mod terminal;
mod terminal_title;
mod tool_intent;
mod turn_metrics;

use cli_args::*;
use commands::*;
use formatter::*;
use interactive::*;
use logging::*;
use repl::*;
use runtime::*;
use slash::*;
use terminal::*;

// 供既有子模块以 `crate::` 路径引用。
pub(crate) use runtime::load_permission_rules_with_settings;
pub(crate) use terminal::stdin_interactive;
pub(crate) use terminal::tty_enabled;
// =============================================================================
// 主函数
// =============================================================================

#[tokio::main]
async fn main() {
    // v1.0.388：CodeGraph 进程级 SQLite 连接池初始化已随 CodeGraph 整体下线移除。

    // ── Panic 钩子：捕获 panic 并暂停，防止双击闪退 ──
    let default_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_panic(info);
        pause_before_exit("程序发生严重错误，按 Enter 键退出...");
    }));

    let result = main_inner().await;

    // ── 正常退出时应用 staged 更新（让「重启生效」只需一次）──
    // 根因：旧实现只在**启动时** apply_pending_update——那次启动的进程已经把
    // 旧 exe 映进内存，替换磁盘文件不会改变当前进程的版本号/代码，于是用户
    // 退出再进仍是旧版，要再退一次才加载新版。改为在退出前（进程即将结束、
    // 终端已恢复）应用：用户 /exit 时新版就落到磁盘，下一次启动直接是新版。
    // 启动时的 apply 仍保留为崩溃/强杀兜底（那时没走到这里）。
    // 只对交互式入口应用：headless/rpc/mcp 的 stdout 是机器协议，一行提示会
    // 污染输出（口径与启动段同源，见 interactive_entry_for_update）。
    if result.is_ok() {
        if let Ok(cli) = Cli::try_parse() {
            if interactive_entry_for_update(&cli) {
                if let Some(applied) = updater::apply_pending_update() {
                    println!("✅ SinoCode 已应用更新到 v{applied}，本次退出后下次启动即为新版");
                }
            }
        }
    }

    if let Err(e) = result {
        eprintln!("\n[程序异常退出] {}", e);
        pause_before_exit("按 Enter 键退出...");
        std::process::exit(1);
    }
}

/// 解析 CLI 的项目根目录（沙箱根）。
///
/// 优先级：`--project` > `SINOCODE_PROJECT_ROOT` > 当前目录。
/// 刻意不读 `config.general.project_root`：该字段是 GUI 的「上次打开的项目」状态，
/// 每次在 GUI 里切换项目都会写回全局 config.toml。若 CLI 也跟随它，在任何目录
/// 执行 `sinocode` 都会被拉回上次 GUI 打开的项目，与用户所在目录不符。
fn resolve_project_dir(cli_project: Option<String>, env_project: Option<String>) -> String {
    let pick = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
    pick(cli_project)
        .or_else(|| pick(env_project))
        .unwrap_or_else(|| ".".to_string())
}

/// 把项目目录规范成**干净的绝对路径**（canonicalize + 去 Windows `\\?\` verbatim 前缀）
///
/// 为什么必须在启动时做（v1.0.540，TUI 实测「read_file 用绝对路径必失败」）：
/// 默认项目目录是 `.`（相对），`create_executor` 把它原样塞进
/// `ToolContext.working_dir`。`resolve_path` 对绝对路径的「项目内→转相对」分支里，
/// `normalize_path(".")` 过滤掉 CurDir 后根退化为**空路径**——绝对路径在空根下
/// `strip_prefix` 结果仍是自身（绝对），命中 R13-DEEP-004 的防递归闸门
/// 「工作目录配置异常（规范化后为空）」被硬拒：项目内的绝对路径读取无条件失败，
/// 且与 `check_path_permission`/沙箱白名单（进程 cwd 坐标系）口径不一致。
/// 相对路径不受影响（join 后归一仍是相对），所以症状恰好是「只有绝对路径失败」。
///
/// canonicalize 在 Windows 返回 `\\?\D:\...` 的 verbatim 形态：`std::fs` 认它，
/// 但沙箱 `check_file_path` 的前缀比较、`~/.sinocode/approval_rules.json` 的项目
/// 匹配等字符串口径不认——盘符路径（`\\?\D:\...`）剥掉前缀还原成普通形态；
/// UNC（`\\?\UNC\server\share`）保留原样。
fn absolutize_project_dir(dir: &str) -> String {
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| {
        // canonicalize 失败（目录尚不存在等）：词法绝对化，仍保证非相对
        let p = Path::new(dir);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_default().join(p)
        }
    });
    let s = canonical.to_string_lossy().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        // 盘符形态：`\\?\D:\...` → `D:\...`（第 2 字符是 `:` 才是盘符，UNC 不动）
        if rest.as_bytes().get(1) == Some(&b':') {
            return rest.to_string();
        }
    }
    s
}

/// 这次启动是否**真的**会进入 TUI 界面。
///
/// 默认入口改为 TUI：无任何模式参数的普通启动（`sinocode`）且 stdin 是终端时
/// 进入 TUI；stdin 被管道/重定向时保持 REPL（脚本输入依赖行读取）。显式
/// `--repl` 永远走 REPL；显式 `--tui` 保持旧语义。显式 `--resume <id>` 也走
/// REPL 恢复路径——TUI 分支会忽略该参数，吞进去等于让用户的恢复意图失效。
///
/// 日志层的挂载与 TUI 分支必须在同一个判据上：`main_inner` 里子命令、更新检查、
/// MCP Server、`--mode rpc`、headless 都在 TUI 分支之前 `return`，只看「想进 TUI」
/// 会把 `sinocode --tui doctor` 这类「带 --tui 但走别的分支」的启动也当成 TUI，
/// 连带关掉 stdout 日志（用户看不到 doctor 的 tracing 输出）。
fn wants_default_tui(cli: &Cli) -> bool {
    !cli.tui
        && !cli.repl
        && cli.resume.is_none()
        && cli.command.is_none()
        && cli.prompt.is_none()
        && cli.headless.is_none()
        && cli.message.is_none()
        && !cli.stdin
        && cli.mode.is_none()
        && !cli.check_update
        && !cli.auto_update
        && !cli.mcp_server
}

fn enters_tui(cli: &Cli) -> bool {
    let explicit_tui = cli.tui
        && !cli.stdin
        && cli.prompt.is_none()
        && cli.headless.is_none()
        && cli.command.is_none()
        && !cli.check_update
        && !cli.auto_update
        && !cli.mcp_server
        && cli.mode.is_none()
        && !cli.repl;
    explicit_tui || (wants_default_tui(cli) && std::io::stdin().is_terminal())
}

/// 本次启动是否交互式入口（REPL / `--tui`）——pending 更新的应用门控。
///
/// 启动段与退出段共用此判据：headless / rpc / mcp-server / `-m` 的 stdout 是
/// 机器协议或脚本可解析的输出，一行「已应用更新」提示会污染它；且这些模式
/// 常被脚本并发拉起，运行中替换 exe 目录风险大。与 `should_show_banner` 的
/// 口径一致，但不要求 tty（管道里的 REPL 也属交互会话）。
fn interactive_entry_for_update(cli: &Cli) -> bool {
    cli.tui
        || cli.repl
        || (cli.command.is_none()
            && cli.prompt.is_none()
            && cli.headless.is_none()
            && cli.message.is_none()
            && !cli.stdin
            && cli.mode.is_none()
            && !cli.mcp_server
            && !cli.check_update
            && !cli.auto_update)
}

/// 是否打印欢迎横幅（含像素徽标）。
///
/// 横幅是「给人看的品牌展示」，只在纯交互式 REPL 启动且 stdout 是终端时打印。
/// 子命令 / headless（-p、--headless、--stdin、-m）/ `--mode rpc` / MCP Server /
/// `--output` / JSON 输出 / 管道重定向 都必须保持 stdout 纯净——这些路径的输出
/// 会被脚本或 GUI 侧解析，混入 8 行徽标与边框会直接破坏 JSONL / JSON 协议。
/// TUI 有自己的空态欢迎页，主屏不必再打一次横幅（否则进 alternate screen 前
/// 会闪一屏，退出后还留在回滚缓冲区里）。
fn should_show_banner(cli: &Cli) -> bool {
    tty_enabled()
        && cli.command.is_none()
        && cli.prompt.is_none()
        && cli.headless.is_none()
        && cli.message.is_none()
        && !cli.stdin
        && !cli.tui
        && (cli.repl || !std::io::stdin().is_terminal())
        && cli.mode.is_none()
        && !cli.mcp_server
        && !cli.check_update
        && !cli.auto_update
        && cli.output.is_none()
        && cli.output_format.eq_ignore_ascii_case("text")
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

    // TUI 独占终端（alternate screen + raw mode）：终端光标停在输入框光标处，
    // 此时任何 tracing 输出都会以原始文本写进屏幕，而 ratatui 的差分并不知道
    // 这些格子被改过，日志行就永久留在输入框里——删不掉、不挡输入、随输入右移。
    // 因此 TUI 模式下不挂 stdout layer，日志只落文件。
    //
    // 判定走 `enters_tui()`：与「真正进入 TUI」的条件逐项一致（子命令、更新检查、
    // MCP Server、--mode rpc、headless 都先于 TUI 分支 return），只写 `cli.tui`
    // 会把 `sinocode --tui doctor` 这类组合的 stdout 日志一并关掉。
    let is_tui = matches!(&pre_cli, Ok(cli) if enters_tui(cli));
    let stdout_layer = (!is_tui).then(|| fmt::layer().with_target(false));
    let file_layer = log_file.map(|f| {
        fmt::layer()
            .with_target(true)
            .with_ansi(false)
            // v1.0.418：包一层 RedactingWriter，落盘前抹掉 URL 的整段 query。
            // 放在 LogWriter 之内、外层之外——这样脱敏发生在轮转检查之后、
            // 真正落盘之前，两者互不干扰。
            //
            // v1.0.685：LogWriter 增加跨天滚动——TUI/REPL 一挂数天，旧实现
            // 把全部日志写进启动那天的文件；其它短命进程每天新建当日文件
            //（error 级无事件时恒 0 字节），表现为「新日志恒空、旧日志疯长」，
            // 排查更新失败时当日日志完全无信息。跨天即在 write 边界换文件。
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
    // 启动流程：在日志系统就绪后、业务逻辑前执行一键加固和打点
    sinocode_core::init_runtime_prerequisites("cli");

    // 工作区信任管理器必须在配置加载与插件加载之前初始化：
    // 未信任工作区的项目级 config.toml / hooks / 扩展一律不加载。
    sinocode_core::init_default_workspace_trust_manager();

    // ── 设置进程标题 ──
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
        // 崩溃恢复提示走 stderr：stdout 在 --mode rpc / -p -o json 等机器协议下
        // 只允许结构化输出（docs/json.md §1、docs/rpc.md），交互模式下 stderr 同样
        // 显示在终端，不影响人类可读性。
        eprintln!("⚠️  检测到上次进程异常退出（崩溃恢复模式）");
        eprintln!("    可恢复的会话 ID: {}", sid);
        eprintln!(
            "    使用 /resume {} 或重新启动时加 --resume {} 恢复该会话",
            sid, sid
        );
        eprintln!();
    }

    // ── 加载配置（支持 --config 自定义路径） ──
    let mut config = if let Some(ref config_path) = cli.config {
        match SinoCodeConfig::load_from_file(Path::new(config_path)) {
            Ok(c) => c,
            Err(e) => {
                eprintln!(
                    "⚠ 加载 --config {} 失败（{}），回退到默认配置",
                    config_path, e
                );
                SinoCodeConfig::load()
            }
        }
    } else {
        SinoCodeConfig::load()
    };

    // M20: 初始化邮件通知器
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
    // 项目目录来源优先级：--project 参数 > SINOCODE_PROJECT_ROOT > 当前目录(".")。
    // 注意：不读 config.general.project_root——它是 GUI 的「上次打开的项目」，
    // 会把 CLI 的沙箱根拽到上次 GUI 打开的项目上（详见 resolve_project_dir 注释）。
    // R29-FIX：交互式标准终端启动时一律弹出"可信沙箱确认"（见下方），无论是否显式指定。
    let mut project_dir = resolve_project_dir(
        cli.project.clone(),
        std::env::var("SINOCODE_PROJECT_ROOT").ok(),
    );
    // v1.0.540：执行器/沙箱/AgentLoop 拿到的项目目录一律是干净绝对路径（见
    // absolutize_project_dir 注释）——保持 `.` 默认值会让 TUI/REPL 的绝对路径
    // 读取在 resolve_path 里被「规范化后为空」闸门硬拒。
    project_dir = absolutize_project_dir(&project_dir);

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

    // ── 打印欢迎信息（左右并排：像素机器人 + 右侧三行文案） ──
    // 借鉴 TUI 空态欢迎页的并排排版：左侧 8 行像素徽标，右侧三条提示垂直居中
    // 对准脸部，整体 8 行——比旧的「8 行徽标 + 3 行文案上下堆 11 行」紧凑。
    // 只在纯交互式 REPL 启动 + stdout 是终端时展示；headless / rpc / 子命令 /
    // 管道等路径一律不打，保证机器可读输出不被品牌横幅污染。
    if should_show_banner(&cli) {
        let version = env!("CARGO_PKG_VERSION");
        // 右侧三行：名称/版本（青）、主标语（琥珀）、副标语（暗）。
        let right = vec![
            cli_color(&format!("SinoCode  v{version}"), "\x1b[1;36m"),
            cli_color(pixel_logo::TAGLINE_MAIN, "\x1b[33m"),
            cli_color(pixel_logo::TAGLINE_SUB, "\x1b[2m"),
        ];
        let colored = pixel_logo::cli_colors_enabled();
        let skip_anim = std::env::var_os("SINOCODE_NO_ANIM").is_some();
        if skip_anim || !colored {
            // 无色彩终端（NO_COLOR / dumb）或显式关闭：静态横幅，避免光标控制
            // 在不认 ANSI 的终端上留下乱码。动画本身是纯展示，跳过不影响功能。
            for line in &pixel_logo::ansi_banner(colored, &right) {
                println!("{line}");
            }
        } else {
            // 启动动画：逐帧打印 BANNER_ROWS 行，用光标上移回到横幅首行覆盖，
            // 播完最后一帧（= 静态徽标）后光标自然停在横幅下方。总时长约 1.8s。
            // 光标控制只在 tty 分支（should_show_banner 已保证）执行，机器可读
            // 输出路径（headless/rpc/mcp/管道）一律不进这里。
            let frames = pixel_logo::ansi_animation_banners(colored, &right);
            let mut stdout = std::io::stdout();
            for (i, frame) in frames.iter().enumerate() {
                for line in frame {
                    println!("{line}");
                }
                let _ = std::io::Write::flush(&mut stdout);
                if i + 1 < frames.len() {
                    // \x1b[{n}A = 光标上移 n 行；每帧打印后光标在横幅下方一行。
                    print!("\x1b[{}A", pixel_logo::BANNER_ROWS);
                    let _ = std::io::Write::flush(&mut stdout);
                    std::thread::sleep(std::time::Duration::from_millis(pixel_logo::ANIM_FRAME_MS));
                }
            }
        }
        println!();
    }

    // ── 处理子命令 ──
    if let Some(command) = cli.command {
        match command {
            Commands::Config { action } => handle_config(action, false)?,
            Commands::Provider { action } => provider_cmd::handle_provider(action).await?,
            Commands::Plugin { action } => handle_plugin(action, &project_dir).await?,
            Commands::Session { action } => handle_session(action).await?,
            Commands::Schedule { action } => schedule_cmd::handle_schedule(action)?,
            Commands::Trace { action } => handle_trace(action).await?,
            Commands::Eval { action } => handle_eval(action).await?,
            Commands::Doctor => handle_doctor()?,
            Commands::Hotkeys => handle_hotkeys(&project_dir)?,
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

    // ── 应用 pending 自动更新（启动兜底；主路径在 main() 退出钩子）──
    // 子命令（config/provider/session...）是工具动作，提前 return，不需要应用。
    // 只在**交互式入口**（REPL / --tui）应用：headless / rpc / mcp-server / -m
    // 的 stdout 是机器协议或脚本能解析的输出，一行人类提示会污染它；且这些
    // 模式常被脚本并发拉起，运行中替换 exe 目录风险大。无 pending 时是 no-op
    // （目录不存在直接返回 None）。判据见 interactive_entry_for_update。
    // 启动时应用是**崩溃兜底**：上次会话被强杀没走退出钩子时，pending 会残留
    // 到这里。正常退出路径由 main() 的退出钩子应用（那里替换后下次启动即新版）。
    // 注意本路径应用的版本，当前进程内存里跑的仍是旧 exe——需再次启动才生效，
    // 因此提示文案与退出段不同。
    if interactive_entry_for_update(&cli) {
        if let Some(applied) = updater::apply_pending_update() {
            println!("✅ SinoCode 已自动更新到 v{applied}（上次异常退出遗留，请再次启动生效）");
            updater::refresh_staged_update_after_crash_apply(env!("CARGO_PKG_VERSION"), &applied)
                .await;
        }
    }

    // ── 检查更新 ──
    if cli.check_update || cli.auto_update {
        let current_version = env!("CARGO_PKG_VERSION");
        match updater::check_for_updates(current_version, false).await {
            Ok(Some(release)) => {
                println!("发现新版本: {}", release.version);
                println!("标签: {}", release.tag);
                println!("发布页面: {}", release.url);
                if !release.notes.is_empty() {
                    println!("更新说明:\n{}", release.notes);
                }

                // 如果指定了 --auto-update，自动下载并暂存（staging 体系，
                // 与 TUI/REPL 周期任务同一路径；下次启动 apply_pending_update 应用）
                if cli.auto_update {
                    match std::env::current_exe() {
                        Ok(exe_path) => {
                            println!("\n正在自动下载并安装更新...");
                            match updater::download_and_install(&release, &exe_path).await {
                                Ok(()) => {
                                    println!(
                                        "更新已安装到暂存目录，重启程序即应用新版本 v{}",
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
        // 与其它装配点同口径：对外暴露的工具表也必须包含一等扩展工具。
        // 此前这里用 McpServer::new() 自建一个只有 builtin 的 registry，
        // 是 SDK/WASM 扩展工具接线漏掉的第 6 个入口 —— 外部 Agent 看到的
        // 能力集与 REPL / headless / RPC / server / GUI 不一致。
        let plugin_root = std::path::PathBuf::from(&project_dir);
        let workspace_trusted = sinocode_core::is_workspace_trusted(&plugin_root);
        let plugin_runtime = PluginRuntime::new(plugin_root.clone(), workspace_trusted)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("插件运行时初始化失败，使用空实例: {}", e);
                PluginRuntime::empty(plugin_root)
            });

        let registry = Arc::new(ToolRegistry::default());
        let _ = plugin_runtime.register_sdk_extension_tools(&registry);
        let extension_tools = plugin_runtime.extension_tools();
        if !extension_tools.is_empty() {
            if let Err(e) = registry.register_custom_tools(&extension_tools) {
                tracing::warn!("注册宿主扩展自定义工具失败: {}", e);
            }
        }

        let config = sinocode_tools::mcp_server::McpServerRunConfig::default();
        let executor = Arc::new(ToolExecutor::new(
            registry.clone(),
            config.tool_context.clone(),
        ));
        let mut server =
            sinocode_tools::mcp_server::McpServer::with_executor(config, registry, executor);
        server
            .run()
            .await
            .map_err(|e| anyhow::anyhow!("MCP Server 错误: {}", e))?;
        return Ok(());
    }

    // ── RPC 控制面模式（§7.9：--mode rpc）──
    // stdin/stdout JSONL 双向：持久会话 + id 关联响应 + 全量事件流。
    // 放在 headless 之前：--mode rpc 是独立入口，不与 --headless/-p 叠加。
    if cli.mode.as_deref() == Some("rpc") {
        let permission_mode = headless::PermissionMode::from_str(&cli.permission_mode)
            .unwrap_or(headless::PermissionMode::AutoEdit);
        let config = headless::HeadlessConfig {
            prompt: String::new(),
            max_iterations,
            permission_mode,
            output_format: headless::OutputFormat::Quiet,
            working_dir: Some(project_dir.clone()),
            model: if !cli.model.is_empty() {
                Some(cli.model.clone())
            } else {
                None
            },
            effort: cli
                .effort
                .as_ref()
                .map(|e| match e.to_lowercase().as_str() {
                    "fast" => AgentEffortLevel::Fast,
                    "high" | "xhigh" | "x-high" => AgentEffortLevel::High,
                    "ultra" => AgentEffortLevel::Ultra,
                    _ => AgentEffortLevel::Normal,
                })
                .unwrap_or_default(),
        };
        rpc_mode::run_rpc(config).await?;
        return Ok(());
    }
    if let Some(other) = &cli.mode {
        anyhow::bail!("不支持的 --mode 值: {other:?}（当前仅支持 rpc）");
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
        // headless 分支先于 TUI return：--tui 与 -p/--headless/--stdin 同时给出时
        // --tui 被静默忽略，显式告警避免用户以为会进界面
        if cli.tui {
            eprintln!("⚠️  已指定 -p/--headless/--stdin，按 Headless 模式执行，忽略 --tui");
        }
        let permission_mode = headless::PermissionMode::from_str(&cli.permission_mode)
            .unwrap_or(headless::PermissionMode::AutoEdit);
        let output_format = headless::OutputFormat::from_str(&cli.output_format)
            .unwrap_or(headless::OutputFormat::Text);
        // 仅 text 模式由 main.rs 经 markdown 渲染器输出最终结果；json/json-stream/quiet
        // 的 stdout 已由 run_headless 写入结构化输出（或静默），不得再追加渲染文本，
        // 否则污染机器协议（docs/json.md §1）。output_format 会 move 进 config，先取值。
        let render_text_output = output_format == headless::OutputFormat::Text;

        let config = headless::HeadlessConfig {
            prompt,
            max_iterations,
            permission_mode,
            output_format,
            working_dir: Some(project_dir.clone()),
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
            std::fs::write(output_path, &output_json)
                .map_err(|e| anyhow::anyhow!("写入输出文件失败: {}", e))?;
            // stdout 只放结构化输出（docs/json.md §1）；提示走 stderr，
            // 避免 --output-format json/json-stream 时污染机器协议。
            eprintln!("[输出已写入] {}", output_path);
        } else if render_text_output {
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

    // ── 交互式启动确认（可信沙箱 + 工作区信任） ──
    // 放在路由器/插件运行时创建之前：用户确认信任后，项目配置与项目资源才可加载。
    sinocode_core::startup_profile::mark("before_startup_confirm");
    if std::io::stdin().is_terminal()
        && cli.message.is_none()
        && interactive_startup_confirm(&mut project_dir, &config)?
    {
        // 信任刚建立：重新加载配置，让项目级 config.toml 立即生效
        config = SinoCodeConfig::load();
    }
    sinocode_core::startup_profile::mark("after_startup_confirm");

    // ── 创建模型路由器 ──
    sinocode_core::startup_profile::mark("before_router");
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
    // 未信任工作区只加载全局 Skills/Hooks/插件，项目内可执行资源全部跳过。
    sinocode_core::startup_profile::mark("before_plugin_runtime");
    let plugin_root = std::path::PathBuf::from(&project_dir);
    let workspace_trusted = sinocode_core::is_workspace_trusted(&plugin_root);
    let plugin_runtime = PluginRuntime::new(plugin_root.clone(), workspace_trusted)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("插件运行时初始化失败，使用空实例: {}", e);
            PluginRuntime::empty(plugin_root)
        });
    sinocode_core::startup_profile::mark("after_plugin_runtime");
    let plugin_runtime: Arc<RwLock<PluginRuntime>> = Arc::new(RwLock::new(plugin_runtime));

    // ── 创建工具执行器 ──
    // 在 async 上下文中经 read().await 取出扩展工具，再同步传入 create_executor
    sinocode_core::startup_profile::mark("before_executor");
    let extension_tools = plugin_runtime.read().await.extension_tools();
    let media_tool_config = sinocode_core::media_tools::MediaToolConfig::from_config(&config);
    let executor = create_executor(
        cli.plan,
        &project_dir,
        &config.custom_tools,
        plugin_runtime.clone(),
        extension_tools,
        &config.agent,
        config.general.allowed_commands.clone(),
        Some(&media_tool_config),
        &config.lsp,
    );
    sinocode_core::startup_profile::mark("after_executor");

    // 一等扩展（SDK / WASM）工具接线：create_executor 内已建好 registry，
    // 这里在 async 上下文拿到 PluginRuntime 读锁后同步注册，无需改函数签名。
    let _ = plugin_runtime
        .read()
        .await
        .register_sdk_extension_tools(executor.registry());

    // ── 沙箱守卫装配（与 GUI 同一份语义）──
    // 设置页的「网络访问 / 沙箱严格模式」在此对 CLI/TUI 生效；REPL 挂到每次
    // 创建/重建的 AgentLoop，TUI 在 run_tui 内接到自己的审批门。TUI 分支在下方
    // return，所以装配必须发生在分支之前（config 此后仍被 TUI 分支按值消费）。
    let sandbox_guard = create_sandbox_guard(&config, &project_dir);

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
    if enters_tui(&cli) {
        // 互斥参数显式告警：以下参数的处理在 TUI 分支 return 之后，TUI 模式下
        // 不生效——静默忽略会让用户以为参数已起作用（--resume 进了空会话、
        // -m 消息被丢弃）。--max-iterations / --effort 已传入，不再告警。
        let mut ignored: Vec<&str> = Vec::new();
        if cli.resume.is_some() {
            ignored.push("--resume <id>（TUI 暂不支持会话恢复）");
        }
        if cli.message.is_some() {
            ignored.push("-m <消息>（TUI 暂不支持启动即发送，进入界面后手动输入）");
        }
        for hint in &ignored {
            eprintln!("⚠️  TUI 模式忽略参数：{hint}");
        }
        // `--effort` 在 TUI 下不再是「忽略参数」：映射到 agent_effort_level 后
        // 随 config 进引擎，由 `effective_reasoning_effort` 换算成 reasoning_effort
        //（Fast→Low / Normal→Medium / High→High / Ultra→Xhigh，此处 high 与 xhigh
        // 都落 High 档，与 REPL/headless 分支同一套映射，避免三处口径漂移）。
        if let Some(ref effort) = cli.effort {
            config.agent.agent_effort_level = match effort.to_lowercase().as_str() {
                "fast" => AgentEffortLevel::Fast,
                "high" | "xhigh" | "x-high" => AgentEffortLevel::High,
                "ultra" => AgentEffortLevel::Ultra,
                _ => AgentEffortLevel::Normal,
            };
        }
        // 引擎归一 B4：TUI 不再把 router 折成单 provider。bound provider 仍按
        // 显式前缀解析一份给 App 做能力探测/标题栏展示，但完整 router 一并交给
        // build_engine，于是 auto-select / failover / 模型恢复链全部生效。
        let (provider_name, current_model) = router
            .explicit_provider_binding(&current_model)
            .unwrap_or_else(|| {
                (
                    router.default_provider_name().unwrap_or("").to_string(),
                    current_model.clone(),
                )
            });
        let provider = router
            .get_provider(&provider_name)
            .ok_or_else(|| anyhow::anyhow!("没有可用的模型提供商"))?
            .clone();
        // 接线 TUI 子代理派发：register_subagent_tools 注册进模型工具清单（幂等）。
        // 引擎归一 B4 后实际派发由 core 的 tool_execution 走 SubagentManager，
        // 不再由 tui::run_agent_loop 拦截。
        if let Err(e) = executor.registry().register_subagent_tools() {
            tracing::warn!("注册 TUI 子代理工具失败: {}", e);
        }
        // 系统提示所需的 Skills 元数据（与 REPL 同源，交给 core 注入系统层）。
        let skills_metadata = plugin_runtime.read().await.skill_metadata_summary();
        // HookManager：build_engine 强制注入，Gate deny/modify 在 TUI 生效。
        let hook_manager = plugin_runtime.read().await.hook_manager().clone();
        // MCP 装配必须发生在 TUI 分支 return 之前：此前这里直接 return，
        // 项目级/用户级 MCP 都未连接（tui/commands.rs 的「启动时已连接」注释
        // 与实际不符）。装配后再建 App，工具清单快照才包含 mcp__* 工具。
        sinocode_core::startup_profile::mark("before_mcp");
        crate::repl::setup::load_tui_mcp(&executor, std::path::Path::new(&project_dir)).await;
        sinocode_core::startup_profile::mark("after_mcp");
        return tui::run_tui(
            provider,
            provider_name,
            executor,
            config,
            current_model,
            cli.plan,
            max_iterations,
            Some(sandbox_guard),
            skills_metadata,
            router.clone(),
            hook_manager,
            // DSH 兼容层：TUI 内 `dsh plugin add` 安装后在同一个运行时上热重载
            plugin_runtime.clone(),
        )
        .await;
    }

    // ── 创建 REPL 会话 ──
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
        Some(sandbox_guard),
    );

    // ── 接线 --yes / --no-save ──
    // 此前两个参数是死参数（ReplSession 构造时硬编码 false）：--no-save 下会话
    // 照常自动落盘（与用户"不落盘"的指令相反，有隐私含义），--yes 下审批提示
    // 照常弹出。
    session.auto_approve = cli.yes;
    session.no_save = cli.no_save;
    // Ambient 的单轮工具预算等默认值来自 config.toml [ambient]
    session.ambient_cfg = config.ambient.clone();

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
            let pointer = std::fs::read_to_string(&last_file)
                .ok()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty());
            // 0 条消息的空壳会话（旧版启动期预落盘遗留）不可恢复：
            // 指针指向空壳或失效时，回退到最近一条有内容的会话。
            match SessionStore::default_path() {
                Ok(store) => {
                    let mut list = store.list().await.unwrap_or_default();
                    list.retain(|m| {
                        m.message_count > 0
                            && !sinocode_core::session_store::is_continuation_session_title(
                                m.title.as_deref().unwrap_or(""),
                            )
                    });
                    list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
                    match pointer {
                        Some(id) if list.iter().any(|m| m.id == id) => {
                            println!("🔄 恢复最近一次会话 (ID: {})", id);
                            id
                        }
                        _ => match list.first() {
                            Some(m) => {
                                println!("🔄 恢复最近一次会话 (ID: {})", m.id);
                                m.id.clone()
                            }
                            None => {
                                println!("[警告] 没有可恢复的历史会话，将创建新会话");
                                String::new()
                            }
                        },
                    }
                }
                Err(e) => {
                    println!("[警告] 无法初始化会话存储: {e}，将创建新会话");
                    String::new()
                }
            }
        } else {
            resume_arg.clone()
        };

        if !session_id.is_empty() {
            match SessionStore::default_path() {
                Ok(store) => {
                    match store.load_with_continuations(&session_id).await {
                        Ok(data) => {
                            let restored_goal_state =
                                sinocode_core::session_store::SessionGoalState::from_session(&data);
                            // 恢复对话消息历史
                            session.messages = data.messages;
                            session.session_id = Some(session_id.clone());
                            session.session_title = data.title.clone();
                            // 更新进程标题为会话模式
                            sinocode_core::process_title::set_client_session_title(&session_id);
                            // 进程标题之后再写窗口标题（Windows 上 proctitle 会改控制台标题）
                            crate::terminal_title::sync_terminal_title(
                                crate::terminal_title::CliSurface::Repl,
                                session.session_title.as_deref(),
                            );
                            // 恢复会话后，尝试重建 AgentLoop，保留完整能力
                            // 引擎归一 B2：resume 路径同样注入 hook_manager。
                            let restore_hook_manager = session
                                .plugin_runtime
                                .try_read()
                                .map(|rt| rt.hook_manager().clone())
                                .unwrap_or_else(|_| {
                                    std::sync::Arc::new(RwLock::new(
                                        sinocode_plugins::hooks::HookManager::new(),
                                    ))
                                });
                            session.agent_loop =
                                match ReplSession::try_create_agent_loop_with_reason(
                                    &session.router,
                                    &session.executor,
                                    &session.agent_cfg,
                                    session.plan_mode,
                                    session.max_tool_iterations,
                                    session.context_window,
                                    restore_hook_manager,
                                ) {
                                    Ok(mut al) => {
                                        // v1.0.405：会话恢复重建引擎后重新注入子代理管理器
                                        if let Some(ref mgr) = session.subagent_manager {
                                            al.set_subagent_manager(mgr.clone());
                                        }
                                        al.set_messages(session.messages.clone());
                                        // P4：与 slash/session.rs 的 /resume 同口径恢复运行时条目树，
                                        // 否则退出保存会把磁盘上的分支树清空（/branch、/context-edit 结果丢失）。
                                        if let Some(tree) = data.entry_tree.clone() {
                                            al.set_entry_tree(tree);
                                        }
                                        // R-FIX-2026-10-26（CLI 补齐 GUI 同款接线）：
                                        // 恢复上下文快照，使压缩历史（压缩摘要 / 分层摘要树 /
                                        // 压缩次数）跨进程不丢。此前 CLI 只恢复消息，
                                        // 压缩信息全丢，resume 后上下文从零开始。
                                        if let Some(ref snapshot) = data.context_snapshot {
                                            al.restore_from_context_snapshot(snapshot);
                                            let mut guard = session.context_snapshot.write().await;
                                            *guard = Some(snapshot.clone());
                                            println!(
                                                "   [上下文] 已恢复压缩快照（压缩次数 {}，摘要层 {}）",
                                                snapshot.compaction_count,
                                                snapshot.summary_hierarchy.len()
                                            );
                                        }
                                        match restored_goal_state {
                                            Some(sinocode_core::session_store::SessionGoalState::Active {
                                                condition,
                                            }) => al.set_goal_condition(condition),
                                            Some(sinocode_core::session_store::SessionGoalState::Cleared) => {
                                                al.clear_goal_condition()
                                            }
                                            None => {}
                                        }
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
        // 加载用户确认过的路径白名单（<project>/.sinocode/path_allowlist.json）
        al.load_path_allowlist().await;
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
        // 快照与后续会话落盘必须使用同一个 id：新会话此前 session_id 为 None，
        // 若只把生成的 sid 写进快照，落盘时会再生成一个 id，--resume 快照 id 必失败。
        session.session_id = Some(sid.clone());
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
            std::fs::write(output_path, output_text)
                .map_err(|e| anyhow::anyhow!("写入输出文件失败: {}", e))?;
            // 同 headless 路径：stdout 只放结构化输出，提示走 stderr。
            eprintln!("[输出已写入] {}", output_path);
        }

        return Ok(());
    }

    // ── 交互模式 ──
    handle_interactive(&mut session).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // =================================================================
    // 项目根目录解析：CLI 不跟随 GUI 的 config.general.project_root
    // =================================================================

    #[test]
    fn resolve_project_dir_prefers_cli_project() {
        assert_eq!(
            resolve_project_dir(Some("D:/a".into()), Some("D:/b".into())),
            "D:/a"
        );
    }

    #[test]
    fn resolve_project_dir_falls_back_to_env() {
        assert_eq!(resolve_project_dir(None, Some("D:/b".into())), "D:/b");
    }

    #[test]
    fn resolve_project_dir_defaults_to_cwd() {
        assert_eq!(resolve_project_dir(None, None), ".");
    }

    #[test]
    fn resolve_project_dir_ignores_blank_values() {
        assert_eq!(
            resolve_project_dir(Some("  ".into()), Some(String::new())),
            "."
        );
    }

    // =================================================================
    // 项目目录绝对化：执行器 working_dir 不能停留在 "."（v1.0.540，
    // TUI 实测 read_file 用绝对路径必失败——见 absolutize_project_dir 注释）
    // =================================================================

    #[test]
    fn absolutize_project_dir_resolves_dot_to_clean_absolute() {
        let got = absolutize_project_dir(".");
        assert!(Path::new(&got).is_absolute(), "应为绝对路径: {got}");
        assert!(!got.starts_with(r"\\?\"), "不应保留 verbatim 前缀: {got}");
        // 与进程 cwd 指向同一目录（canonicalize 后比较，容忍大小写/短名差异）
        assert_eq!(
            std::fs::canonicalize(&got).unwrap(),
            std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap()
        );
    }

    #[test]
    fn absolutize_project_dir_handles_missing_dir_lexically() {
        // canonicalize 失败（目录不存在）时词法绝对化，仍保证非相对且保留末段
        let got = absolutize_project_dir("no_such_dir_absolutize_test");
        let p = Path::new(&got);
        assert!(p.is_absolute(), "应为绝对路径: {got}");
        assert!(p.ends_with("no_such_dir_absolutize_test"));
    }

    #[test]
    fn absolutize_project_dir_keeps_absolute_input_idempotent() {
        let cwd = std::env::current_dir().unwrap();
        let got = absolutize_project_dir(&cwd.to_string_lossy());
        assert!(
            !got.starts_with(r"\\?\"),
            "盘符路径不应带 verbatim 前缀: {got}"
        );
        assert_eq!(
            std::fs::canonicalize(&got).unwrap(),
            std::fs::canonicalize(&cwd).unwrap()
        );
    }

    // =================================================================
    // TUI 日志层判定：只有「真的会进 TUI」才关掉 stdout 日志
    // =================================================================

    /// 用真实参数解析构造 `Cli`，避免手写结构体时漏掉新字段。
    fn parse_cli(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("sinocode").chain(args.iter().copied()))
            .expect("参数应当解析成功")
    }

    #[test]
    fn update_apply_gate_matches_interactive_entry() {
        // pending 应用（启动兜底 + 退出主路径）只在交互式 REPL / --tui 上执行：
        // 机器协议路径不能混进「已应用更新」提示，也不能被并发脚本替换 exe。
        assert!(interactive_entry_for_update(&parse_cli(&[])));
        assert!(interactive_entry_for_update(&parse_cli(&["--tui"])));
        for args in [
            &["-p", "hi"][..],
            &["--headless", "hi"],
            &["--stdin"],
            &["-m", "hi"],
            &["--mode", "rpc"],
            &["--mcp-server"],
            &["--check-update"],
            &["--auto-update"],
            &["doctor"],
        ] {
            let cli = parse_cli(args);
            assert!(
                !interactive_entry_for_update(&cli),
                "{args:?} 不应应用 pending 更新"
            );
        }
    }

    #[test]
    fn enters_tui_only_for_a_plain_tui_launch() {
        assert!(enters_tui(&parse_cli(&["--tui"])));
    }

    #[test]
    fn default_launch_is_tui_when_stdin_is_a_terminal() {
        // 判定只关心参数形态；tty 分支在当前测试进程里必然不成立，这里
        // 只断言「无模式参数的启动不会被判成 REPL 专属形态」。
        assert!(wants_default_tui(&parse_cli(&[])));
        assert!(!wants_default_tui(&parse_cli(&["--repl"])));
        assert!(!wants_default_tui(&parse_cli(&["--tui"])));
        assert!(!wants_default_tui(&parse_cli(&["doctor"])));
        assert!(!wants_default_tui(&parse_cli(&["-p", "hi"])));
        assert!(!wants_default_tui(&parse_cli(&["--stdin"])));
        // 显式恢复会话不能被默认 TUI 吞掉（否则 --resume 进空会话）
        assert!(!wants_default_tui(&parse_cli(&["--resume", "last"])));
        assert!(!wants_default_tui(&parse_cli(&["--resume", "abc123"])));
    }

    #[test]
    fn enters_tui_is_false_when_another_mode_wins() {
        // 这些分支都在 TUI 分支之前 return：日志仍应走 stdout，
        // 否则 `sinocode --tui doctor` 的 tracing 输出会凭空消失。
        for args in [
            &["--tui", "--stdin"][..],
            &["--tui", "-p", "hi"],
            &["--tui", "--headless", "hi"],
            &["--tui", "doctor"],
            &["--tui", "--check-update"],
            &["--tui", "--auto-update"],
            &["--tui", "--mcp-server"],
            &["--tui", "--mode", "rpc"],
        ] {
            let cli = parse_cli(args);
            assert!(
                !enters_tui(&cli),
                "{args:?} 不应判定为进入 TUI（会误关 stdout 日志）"
            );
        }
    }

    #[test]
    fn explicit_repl_never_enters_tui() {
        assert!(!enters_tui(&parse_cli(&["--repl"])));
        // 组合参数同样不能误判（--tui 显式声明 + --repl 互相冲突时以 --repl 为准）
        assert!(!enters_tui(&parse_cli(&["--tui", "--repl"])));
    }

    #[test]
    fn banner_is_hidden_on_every_machine_readable_path() {
        // 这些路径的 stdout 会被脚本 / GUI 侧解析，混入横幅会直接破坏输出。
        // 注意 should_show_banner() 还要求 stdout 是 TTY；测试进程里不是 TTY，
        // 因此断言恒为 false——这里同时守住「纯交互启动也不该在这些参数下打」。
        for args in [
            &["-p", "hi"][..],
            &["--repl"],
            &["--headless", "hi"],
            &["--stdin"],
            &["-m", "hi"],
            &["--mode", "rpc"],
            &["--mcp-server"],
            &["--output", "out.json"],
            &["-o", "json"],
            &["--tui"],
            &["version"],
            &["doctor"],
            &["config"],
            &["--check-update"],
            &["--auto-update"],
        ] {
            let cli = parse_cli(args);
            assert!(
                !should_show_banner(&cli),
                "{args:?} 不应打印欢迎横幅（会污染 stdout）"
            );
        }
        // 纯交互启动：非 TTY 环境下同样不打印（管道重定向保持纯净）
        assert!(!should_show_banner(&parse_cli(&[])));
    }

    #[test]
    fn is_valid_iso_date_accepts_valid_dates() {
        assert!(is_valid_iso_date("2026-07-24"));
        assert!(is_valid_iso_date("2000-01-01"));
        assert!(is_valid_iso_date("9999-12-31"));
    }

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
        // 测试：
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
        assert!(
            out.contains("2026-10-02 request failed:"),
            "前缀应保留: {}",
            out
        );
    }

    #[test]
    fn redacting_writer_handles_split_writes_across_line_boundary() {
        // 这是「按 flush 而非按 write 脱敏」的核心理由：
        // URL 被切成两次 write，若按 write 处理就会漏掉密钥。
        let shared = SharedBuf::default();
        let mut w = RedactingWriter::new(SharedBuf(shared.0.clone()));
        w.write_all(b"url=https://api.example.com/v1/models?key=SPLIT-")
            .unwrap();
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
        assert!(
            out.contains("line1 plain text 中文日志"),
            "中文与普通文本应保留: {}",
            out
        );
        assert!(out.contains("line2 no url here"), "多行应逐行保留: {}", out);
        assert!(!out.contains("a=1&b=2"), "URL query 应被脱敏: {}", out);
        // 行数不应变化
        assert_eq!(out.lines().count(), 3, "行数不应改变: {}", out);
    }

    #[test]
    fn redacting_writer_keeps_url_without_query_intact() {
        let shared = SharedBuf::default();
        let mut w = RedactingWriter::new(SharedBuf(shared.0.clone()));
        w.write_all(b"see https://example.com/docs for details\n")
            .unwrap();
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
        let (text, images, errors) = ReplSession::extract_image_references(&msg, tmp.path());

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
        let (text, images, errors) = ReplSession::extract_image_references(msg, tmp.path());

        assert!(images.is_empty());
        assert_eq!(errors.len(), 2);
        assert!(errors[0].contains("读取失败"), "{}", errors[0]);
        assert!(errors[1].contains("不支持的图片格式"), "{}", errors[1]);
        // 两个标记都应从正文移除
        assert!(!text.contains("@image:"), "{}", text);
    }

    #[test]
    fn extract_image_references_handles_adjacent_text_and_punctuation() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("shot.png"), b"fake-png-bytes").unwrap();

        // 中文正文后直接粘贴（无空格）也能识别；标记后的中文标点保留在正文
        let msg = "看看这张图@image:shot.png，然后说结论".to_string();
        let (text, images, errors) = ReplSession::extract_image_references(&msg, tmp.path());
        assert!(errors.is_empty(), "不应有错误: {:?}", errors);
        assert_eq!(images.len(), 1);
        assert_eq!(text, "看看这张图，然后说结论", "{text}");

        // 英文标点紧跟裸路径同样不算文件名
        let msg = "see @image:shot.png. done";
        let (text, images, errors) = ReplSession::extract_image_references(msg, tmp.path());
        assert!(errors.is_empty(), "不应有错误: {:?}", errors);
        assert_eq!(images.len(), 1);
        assert_eq!(text, "see . done", "{text}");
    }

    #[test]
    fn extract_image_references_supports_quoted_paths_with_spaces() {
        use base64::Engine as _;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("my shots");
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("a b.png");
        std::fs::write(&png, b"fake-png-bytes").unwrap();

        // format_image_reference 生成的引用必须能被解析回同一路径
        let reference = ReplSession::format_image_reference(&png);
        assert!(reference.starts_with("@image:\""), "{reference}");
        let msg = format!("看图 {reference} 谢谢");
        let (text, images, errors) = ReplSession::extract_image_references(&msg, tmp.path());
        assert!(errors.is_empty(), "不应有错误: {:?}", errors);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].0, "image/png");
        assert_eq!(
            images[0].1,
            base64::engine::general_purpose::STANDARD.encode(b"fake-png-bytes")
        );
        assert_eq!(text, "看图 谢谢", "{text}");
        assert!(!text.contains("@image:"));
    }
}
