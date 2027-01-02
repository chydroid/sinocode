// =============================================================================
// SinoCode GUI - Tauri 库入口
// =============================================================================
// Tauri 2.x 要求将命令定义在 lib.rs 中，main.rs 仅调用 lib::run()
// 本模块负责：
// 1. 定义 Tauri Commands（前端可调用的后端接口）
// 2. 管理应用状态（AppState）
// 3. 连接核心引擎（sinocode-core, sinocode-models, sinocode-tools 等）
// =============================================================================

use chrono::Datelike;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager};
use tracing_subscriber::prelude::*;

// 自动更新模块（单一状态源 + 原子 rename 下载落盘 + PowerShell 外部安装脚本）
mod alloc_guard;
mod channel_connectors;
mod commands;
mod config_store;
mod crash_log;
mod dto;
mod events;
mod feishu;
mod fs_watch;
mod identifier_migration;
mod instance;
mod message_channels;
mod persistence;
mod plugin_catalog;
mod qq;
mod rawlog;
mod secret_store;
mod state;
mod taskbar_activity;
mod update;
mod window_registry;
mod window_title;

/// 分配器级取证：0xC0000409 这类 fast-fail 绕过全部异常处理器与 WER，
/// 只有分配器自身还能在进程消失前留下 ALLOC_FAIL / ALLOC_DOUBLE_FREE 证据。
#[global_allocator]
static GLOBAL_ALLOCATOR: alloc_guard::GuardedAlloc = alloc_guard::GuardedAlloc;

pub(crate) use persistence::{clean_persist_events, compact_large_session_files};
pub use state::AppState;
pub use update::*;

use commands::mcp::load_mcp_configs;
use commands::plugins::reconcile_plugin_mcp;
#[cfg(test)]
use commands::terminal::encode_powershell_command;

// 核心引擎导入
use sinocode_tools::mcp::McpClient;

// =============================================================================
// 共享输出/文件编码工具
// =============================================================================

/// 解码终端输出
///
/// 优先使用 UTF-8 解码。如果 UTF-8 解码失败（含替换字符），尝试使用系统编码解码。
pub(crate) fn decode_terminal_output(bytes: &[u8]) -> String {
    // 先尝试 UTF-8
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }

    // UTF-8 解码失败，尝试使用 encoding_rs 解码常见编码
    #[cfg(windows)]
    {
        // Windows 中文系统常用 GBK (Codepage 936)
        let (s, _, had_errors) = encoding_rs::GBK.decode(bytes);
        if !had_errors {
            return s.into_owned();
        }
        // 尝试 Shift_JIS (日文)
        let (s, _, had_errors) = encoding_rs::SHIFT_JIS.decode(bytes);
        if !had_errors {
            return s.into_owned();
        }
        // 尝试 Big5 (繁体中文)
        let (s, _, had_errors) = encoding_rs::BIG5.decode(bytes);
        if !had_errors {
            return s.into_owned();
        }
    }

    // 最终回退：使用 lossy 解码
    String::from_utf8_lossy(bytes).into_owned()
}

/// 解码文件内容字节为字符串
///
/// 在 `decode_terminal_output` 多编码兜底之外，额外处理常见的 BOM：
/// - UTF-8 BOM (`EF BB BF`)：剥离后再解码
/// - UTF-16 LE (`FF FE`) / UTF-16 BE (`FE FF`)：按字节序解码（用户文件可能由
///   Windows 记事本以"Unicode"另存，实为 UTF-16 LE）
///   无 BOM 时按“UTF-8 → GBK → Shift_JIS → Big5 → lossy”顺序兜底，避免中文
///   代码文件以 GBK 编码保存时在编辑器中显示乱码。
pub(crate) fn decode_file_content(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        // UTF-8 BOM：剥离 BOM，再走多编码兜底
        return decode_terminal_output(&bytes[3..]);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], false);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], true);
    }
    decode_terminal_output(bytes)
}

/// GUI 文件编辑链路的写回编码（与 `decode_file_content` 读侧口径对称）。
///
/// 在 tools 侧 `FileEncoding`（UTF-8 / GBK / Shift_JIS / Big5 + UTF-8 BOM）之外，
/// GUI 读侧额外支持 UTF-16 LE/BE（记事本「Unicode」另存），写回必须同样支持。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GuiWriteEncoding {
    Tools(sinocode_tools::FileEncoding, bool),
    Utf16 { big_endian: bool },
}

/// 探测磁盘原文件的编码，供 GUI 写回链路保持「编码往返一致」（H2 契约）。
///
/// UTF-16 BOM 优先（与 `decode_file_content` 同序），其余复用 tools 侧
/// `decode_with_encoding`：UTF-8 BOM → UTF-8 → GBK → Shift_JIS → Big5 → lossy。
pub(crate) fn detect_write_encoding(bytes: &[u8]) -> GuiWriteEncoding {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return GuiWriteEncoding::Utf16 { big_endian: false };
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return GuiWriteEncoding::Utf16 { big_endian: true };
    }
    let (_, encoding, has_bom) = sinocode_tools::decode_with_encoding(bytes);
    GuiWriteEncoding::Tools(encoding, has_bom)
}

/// 按探测到的编码把文本编回字节（与 `decode_file_content` / `detect_write_encoding` 配对）。
///
/// 返回 `(字节, 是否无损)`。Legacy 编码无法表示新内容中的字符时返回 `false`
/// 且不产出字节——GUI 写回是用户显式保存，静默写成 `&#NNNN;` 实体会损坏源码，
/// 调用方必须把 `false` 转成用户可见错误并拒写。
pub(crate) fn encode_for_gui_write(content: &str, encoding: GuiWriteEncoding) -> (Vec<u8>, bool) {
    match encoding {
        GuiWriteEncoding::Tools(enc, has_bom) => {
            sinocode_tools::encode_with_encoding(content, enc, has_bom)
        }
        GuiWriteEncoding::Utf16 { big_endian } => {
            let mut out = Vec::with_capacity(content.len() * 2 + 2);
            let bom: [u8; 2] = if big_endian {
                [0xFE, 0xFF]
            } else {
                [0xFF, 0xFE]
            };
            out.extend_from_slice(&bom);
            for unit in content.encode_utf16() {
                let bytes = if big_endian {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                };
                out.extend_from_slice(&bytes);
            }
            (out, true)
        }
    }
}

/// Legacy 编码无法无损表示内容时的统一拒写错误（用户可见，指导转 UTF-8）。
pub(crate) fn lossy_encoding_error(path: &std::path::Path) -> String {
    format!(
        "文件 {} 的原编码无法表示新内容中的部分字符，已取消写入以避免损坏文件。\
         请先将文件转换为 UTF-8 再保存，或移除无法用原编码表示的字符。",
        path.display()
    )
}

/// GUI 写回链路的统一编码入口：按磁盘原字节保持编码/BOM 往返一致（H2）。
///
/// `original` 为写回前读到的磁盘原字节；`None`（新建文件或旧内容不可读）
/// 保持既往行为——按 UTF-8 无 BOM 写出。原编码无法无损表示新内容时报错拒写。
pub(crate) fn encode_gui_write_bytes(
    original: Option<&[u8]>,
    content: &str,
    path: &std::path::Path,
) -> Result<Vec<u8>, String> {
    let Some(original) = original else {
        return Ok(content.as_bytes().to_vec());
    };
    let encoding = detect_write_encoding(original);
    let (bytes, lossless) = encode_for_gui_write(content, encoding);
    if !lossless {
        return Err(lossy_encoding_error(path));
    }
    Ok(bytes)
}

/// 按 16-bit code unit 解码 UTF-16 内容（不处理 BOM，由调用方剥离）
fn decode_utf16(data: &[u8], big_endian: bool) -> String {
    let mut units: Vec<u16> = Vec::with_capacity(data.len() / 2);
    let mut i = 0;
    while i + 1 < data.len() {
        units.push(if big_endian {
            u16::from_be_bytes([data[i], data[i + 1]])
        } else {
            u16::from_le_bytes([data[i], data[i + 1]])
        });
        i += 2;
    }
    String::from_utf16_lossy(&units)
}

// =============================================================================
// Tauri 应用入口
// =============================================================================

/// 格式化当前 ISO 周为 "YYYY-Www" 字符串（如 "2026-W28"）
fn format_current_week() -> String {
    let now = chrono::Utc::now();
    let iso_week = now.iso_week();
    format!("{}-W{:02}", iso_week.year(), iso_week.week())
}

/// 清理超过指定周数的旧日志文件
///
/// 扫描日志目录，解析文件名中的 ISO 周份信息（app_YYYY-Www.log），
/// 删除超过 `max_weeks` 周的日志文件。
/// 同时也清理旧的 app.log 文件（无周份信息的旧格式日志）。
fn clean_old_logs(log_dir: &std::path::Path, max_weeks: u32) {
    let now = chrono::Utc::now();
    let current_iso = now.iso_week();
    let current_year = current_iso.year();
    let current_week = current_iso.week() as i32;

    let mut cleaned = 0;
    if let Ok(entries) = std::fs::read_dir(log_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // 匹配 app_YYYY-Www.log 格式
            if let Some(week_part) = name
                .strip_prefix("app_")
                .and_then(|s| s.strip_suffix(".log"))
            {
                // 解析 YYYY-Www
                let parts: Vec<&str> = week_part.split('-').collect();
                if parts.len() == 2 {
                    if let (Ok(year), Ok(week)) = (
                        parts[0].parse::<i32>(),
                        parts[1].trim_start_matches('W').parse::<i32>(),
                    ) {
                        // 计算与当前周的差值
                        let week_diff = (current_year - year) * 52 + (current_week - week);
                        if week_diff > max_weeks as i32 {
                            if let Err(e) = std::fs::remove_file(entry.path()) {
                                eprintln!("清理旧日志失败 {:?}: {}", entry.path(), e);
                            } else {
                                cleaned += 1;
                            }
                        }
                    }
                }
            }
            // 清理旧格式日志文件（app.log，无周份前缀）
            else if name == "app.log" {
                // 检查文件修改时间，超过 max_weeks 周的删除
                if let Ok(metadata) = entry.metadata() {
                    if let Ok(modified) = metadata.modified() {
                        let modified_chrono: chrono::DateTime<chrono::Utc> = modified.into();
                        let age = now.signed_duration_since(modified_chrono);
                        if age.num_seconds() > (max_weeks as i64) * 7 * 24 * 3600 {
                            let _ = std::fs::remove_file(entry.path());
                            cleaned += 1;
                        }
                    }
                }
            }
        }
    }
    if cleaned > 0 {
        eprintln!("已清理 {} 个超过 {} 周的旧日志文件", cleaned, max_weeks);
    }
}

/// 安装全局 panic hook。
///
/// 默认情况下，release 模式（`windows_subsystem = "windows"`）的 panic 信息只输出到
/// stderr，而无控制台窗口时 stderr 直接丢失，导致闪退无任何记录。
/// 关键：即使 `panic = "unwind"`，主线程 panic 仍会终止进程。
///
/// 必须在 crash_log::init() 之后、任何业务代码之前调用：
/// tracing 缓冲可能来不及刷盘，因此同时用同步 I/O 写 crash.log；而 hook 若装在
/// 日志系统之后，参数解析/AppState 构建这段启动期的 panic 就仍然无人记录。
///
/// 重要：panic hook 中必须避免任何可能导致二次 panic 的操作：
/// - 使用 catch_unwind 包裹所有可能 panic 的代码
/// - 不使用 Backtrace::capture()（堆分配可能在已损坏的堆上 panic）
/// - 在 catch_unwind 外部不使用任何堆分配操作（如 format!）
/// - 双重 panic 的回退路径使用栈上固定缓冲区
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // 使用 catch_unwind 包裹可能 panic 的代码（如 format!、to_string() 等堆分配操作）
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let loc = info.location();
            let payload = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "(non-string panic payload)".to_string());

            if let Some(loc) = loc {
                eprintln!(
                    "PANIC: {}:{}:{} {}",
                    loc.file(),
                    loc.line(),
                    loc.column(),
                    payload
                );
                tracing::error!(
                    "PANIC: {}:{}:{} {}",
                    loc.file(),
                    loc.line(),
                    loc.column(),
                    payload
                );
                crash_log::write_line(
                    "PANIC",
                    format_args!(
                        "thread={:?} {}:{}:{} {}",
                        std::thread::current().name(),
                        loc.file(),
                        loc.line(),
                        loc.column(),
                        payload
                    ),
                );
            } else {
                eprintln!("PANIC: {}", payload);
                tracing::error!("PANIC: {}", payload);
                crash_log::write_line("PANIC", format_args!("{}", payload));
            }

            // v1.0.323：强制捕获 backtrace 写入日志。release 构建默认无 RUST_BACKTRACE，
            // 此前时间类 panic（如 "overflow when subtracting duration from instant"）
            // 只能看到 std 库帧、无法定位用户代码调用点，排查极困难。
            // force_capture 不依赖环境变量；整体已在 catch_unwind 内，截断长度防日志爆炸。
            let bt = std::backtrace::Backtrace::force_capture().to_string();
            const MAX_BT_CHARS: usize = 6000;
            let bt: String = bt.chars().take(MAX_BT_CHARS).collect();
            eprintln!("PANIC backtrace:\n{}", bt);
            tracing::error!("PANIC backtrace:\n{}", bt);
            crash_log::write_line("PANIC_BACKTRACE", format_args!("{}", bt));
        }));

        // 如果 panic hook 内部发生了 panic（双重 panic），使用 eprintln 输出回退消息
        if result.is_err() {
            eprintln!("DOUBLE_PANIC: panic hook crashed");
        }

        // 安全地调用默认 hook（如果失败则忽略）
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            default_hook(info);
        }));
    }));
    tracing::debug!("全局 panic hook 已安装");
}

/// 把安装包自带的 CLI 目录前置到本进程 PATH（仅 Windows 安装形态需要）。
///
/// Tauri `bundle.resources` 把 `cli-sidecar/sinocode.exe` 放到
/// `<安装目录>/resources/bin/sinocode.exe`。子进程（Git Bash / PowerShell）继承
/// 本进程环境，因此这里改一次 `PATH`，`run_command` 里的裸 `sinocode` 就会
/// 解析到随包版本，而不是用户机器上碰巧存在的旧版。
///
/// 找不到随包 CLI（开发态 / 旧安装包）时静默跳过：此时行为与改动前一致，
/// 不能因为缺文件让 GUI 起不来。
///
/// 纯函数：把 `bundled` 前置到 `current` 的 PATH。
///
/// 拆出来是为了可单测（`install_bundled_cli_on_path` 直接改进程环境，测试里
/// 改全局 PATH 会污染同进程其它用例）。已在 PATH 中（忽略大小写与尾部分隔符）
/// 时返回 `None`，避免每次启动叠加同一条、把 PATH 越滚越长。
fn prefix_path_with_bundled(current: &str, bundled: &Path) -> Option<String> {
    let needle = bundled.to_string_lossy().to_ascii_lowercase();
    let trimmed = needle.trim_end_matches('\\');
    let already = current
        .split(';')
        .any(|p| p.trim_end_matches('\\').to_ascii_lowercase() == trimmed);
    if already {
        return None;
    }
    Some(format!("{};{}", bundled.display(), current))
}

/// 在 `dir` 及其向上 4 层里找 `resources/bin/sinocode.exe`（Tauri bundle 落点）。
fn find_bundled_cli(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("resources").join("bin");
    if direct.join("sinocode.exe").is_file() {
        return Some(direct);
    }
    let mut probe = dir.to_path_buf();
    for _ in 0..4 {
        let parent = probe.parent()?.to_path_buf();
        probe = parent;
        let candidate = probe.join("resources").join("bin");
        if candidate.join("sinocode.exe").is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn install_bundled_cli_on_path() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let Some(bundled) = find_bundled_cli(dir) else {
        tracing::debug!("未找到随包 CLI，run_command 沿用用户 PATH");
        return;
    };
    let current = std::env::var("PATH").unwrap_or_default();
    let Some(next) = prefix_path_with_bundled(&current, &bundled) else {
        return;
    };
    // SAFETY 说明：Windows 下 set_var 在进程内单线程启动阶段被调用（setup 之前），
    // 此时不存在并发读 PATH 的工具子进程。
    std::env::set_var("PATH", next);
    tracing::info!("随包 CLI 已前置到 PATH：{}", bundled.display());
}

#[cfg(not(target_os = "windows"))]
fn install_bundled_cli_on_path() {}

pub fn run() {
    // Tauri identifier 切换后的数据迁移，必须早于 `tauri::Builder`（WebView2 启动前）。
    identifier_migration::run();

    // ── 闪退取证通道（crash.log）──
    // 早于 tracing init：日志系统本身起不来时，这条通道仍然可用。
    crash_log::init();
    // 紧急预留必须赶在任何业务分配之前：系统提交额度耗尽时，分配失败 →
    // 释放这段预留 → 退避重试（见 alloc_guard.rs），避免重演 0xC0000409。
    alloc_guard::arm_reserve();
    crash_log::record_startup();
    // 原生异常（访问违例 / abort / 栈溢出）不经过 panic hook：
    // 顶层异常过滤器负责在进程死前写 NATIVE_CRASH + 落 minidump。
    crash_log::install_native_crash_handler();
    // 外部见证者：UEF 绕过的死法（fast-fail / 外部 TerminateProcess / Job 终止）
    // 由它记录退出码。尽早拉起，覆盖后续全部启动阶段。
    crash_log::spawn_exit_watchdog();
    install_panic_hook();
    // 随包 CLI 前置到 PATH：GUI 里的模型用 `run_command` 调 `sinocode schedule`
    // 建定时任务时，必须命中与本 GUI 同版本的 CLI；否则命中用户 PATH 上的旧版
    // 会报「不认识 schedule 子命令」，模型只能退回 Start-Sleep 这类假方案。
    install_bundled_cli_on_path();
    // 上次运行残留的 active_pids 且 PID 已死 → 上次是异常退出（崩溃/被终止），
    // 而不是走过退出流程的正常关闭。
    for crashed in sinocode_core::crash_recovery::find_crashed_sessions() {
        crash_log::write_line(
            "PREVIOUS_CRASH",
            format_args!(
                "mark={} dead_pid={} started_at={:?}",
                crashed.session_id, crashed.pid, crashed.started_at
            ),
        );
    }
    // 本次运行开始持有 PID 标记；正常退出时由 RunEvent::Exit 清除，
    // 残留即等价于「这次又闪退了」。
    sinocode_core::crash_recovery::mark_active(crash_log::PID_MARK_ID, std::process::id());
    crash_log::spawn_watchdog(std::time::Duration::from_secs(30));

    // v1.0.369: 解析命令行参数 --project-root PATH，用于"在新窗口中打开历史项目"。
    // 新进程启动时带此参数，跳过"second_instance 不恢复项目"的空态，直接加载目标项目。
    let cli_project_root: Option<String> = std::env::args()
        .collect::<Vec<_>>()
        .windows(2)
        .find(|w| w[0] == "--project-root")
        .map(|w| w[1].clone());
    if let Some(p) = &cli_project_root {
        tracing::info!("命令行 --project-root: {}", p);
    }

    // 修正代理环境变量：系统代理环境变量可能存在格式错误（如 http://http://127.0.0.1:port），
    // reqwest 会读取这些变量并失败，需要在应用启动时修正
    for key in &["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
        if let Ok(val) = std::env::var(key) {
            let fixed = val
                .replace("http://http://", "http://")
                .replace("https://https://", "https://");
            if fixed != val {
                std::env::set_var(key, &fixed);
                tracing::warn!("修正代理环境变量 {}: {} -> {}", key, val, fixed);
            }
        }
    }

    // ── Windows 错误模式设置 ──
    // 设置 SEM_NOGPFAULTERRORBOX 防止 Windows 显示"程序已停止工作"对话框。
    // 这不会阻止进程崩溃，但会阻止用户看到错误对话框。
    // 必须在任何可能崩溃的代码之前设置。
    // 使用直接 FFI 而非 windows crate，因为不同版本的 windows crate 中 API 位置不同。
    #[cfg(target_os = "windows")]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetErrorMode(uMode: u32) -> u32;
        }
        const SEM_NOGPFAULTERRORBOX: u32 = 0x0002;
        // SAFETY: SetErrorMode 是线程安全的 Windows API 调用
        unsafe {
            SetErrorMode(SEM_NOGPFAULTERRORBOX);
        }
    }

    // ── WebView2 稳定化配置（v4 精简方案） ──
    //
    // v1.0.19~v1.0.24 反复验证：无论是否安装 VEH、无论参数如何组合，
    // 程序仍会在约 50 秒发生 0xE0000008 (EXCEPTION_ABORT) 崩溃。
    // 崩溃日志始终是固定模式：0x8001010D (RPC_E_SERVERCALL_RETRYLATER)
    // → 0xE0000008，即 WebView2 渲染进程无响应 → COM RPC 超时 → abort。
    //
    // 根因：渲染进程不稳定。v3 方案中 --disable-features=VizDisplayCompositor
    // 在较新 WebView2 中会破坏显示合成（该特性已是 Chromium 核心，不可禁用），
    // 配合 --num-raster-threads=1、--renderer-process-limit=1、Crashpad/
    // RendererCodeIntegrity 禁用等激进参数，进一步削弱渲染/崩溃处理，导致
    // 渲染进程卡死、RPC 超时、最后 abort。
    //
    // 修复策略（v4）：
    // 1. 移除 --disable-features=VizDisplayCompositor（Chromium 核心，禁用会崩塌）
    // 2. 移除 --disable-features=Crashpad / RendererCodeIntegrity（崩溃处理必须保留）
    // 3. 移除 --num-raster-threads=1 / --renderer-process-limit=1（过度限制渲染能力）
    // 4. 移除 --disable-backgrounding-occluded-windows / --disable-renderer-backgrounding
    //    / --disable-background-networking（不必要的限制）
    // 5. 移除 --no-experiments / --disable-field-trial-config（不影响稳定性）
    // 6. 保留 --disable-gpu + --disable-accelerated-2d-canvas +
    //    --disable-accelerated-video-decode（防 GPU 驱动崩溃）
    // 7. 保留 --disable-sync / --disable-extensions / --disable-component-update
    //    （降低后台网络与扩展风险）
    //
    // 使用 WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS 环境变量。
    {
        let additional_flags = "--disable-gpu --disable-accelerated-2d-canvas --disable-accelerated-video-decode --disable-sync --disable-extensions --disable-component-update --disable-background-networking";
        let existing = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
        if !existing.contains("--disable-gpu") {
            let new_val = if existing.is_empty() {
                additional_flags.to_string()
            } else {
                format!("{} {}", existing, additional_flags)
            };
            std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", new_val);
            eprintln!(
                "[sinocode] WebView2 稳定化配置 v4 已启用: {}",
                additional_flags
            );
        }
    }

    // 初始化日志系统：按周轮转日志文件，保留最近 30 周
    // 日志文件命名：app_YYYY-Www.log（如 app_2026-W28.log）
    // 启动时自动清理超过 30 周的旧日志文件
    //
    // 日志级别说明：
    // - 使用 "error" 级别：只记录 ERROR 和更高级别的日志
    // - 普通 DEBUG/INFO/WARN 日志不记录，避免日志文件膨胀
    // - 程序崩溃等关键问题通过 panic hook 和 VEH 直接写入 crash.log
    {
        let log_dir = dirs::data_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("sinocode")
            .join("logs");
        let _ = std::fs::create_dir_all(&log_dir);

        // 清理超过 30 周的旧日志文件
        clean_old_logs(&log_dir, 30);

        // 当前周的日志文件名
        let week_str = format_current_week();
        let log_path = log_dir.join(format!("app_{}.log", week_str));

        let log_path_for_writer = log_path.clone();
        let file_appender = tracing_subscriber::fmt::layer()
            .with_writer(move || -> Box<dyn std::io::Write + Send + 'static> {
                match std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path_for_writer)
                {
                    Ok(file) => Box::new(file),
                    Err(e) => {
                        eprintln!(
                            "无法打开日志文件 {:?}: {}，回退到 stderr",
                            log_path_for_writer, e
                        );
                        Box::new(std::io::stderr())
                    }
                }
            })
            .with_ansi(false)
            .with_target(true);

        // 使用环境变量 RUST_LOG 控制日志级别，默认为 ERROR 级别
        // - ERROR: 记录错误日志
        // - WARN: 记录警告
        // - INFO: 记录关键运行信息
        // - DEBUG/TRACE: 通过 RUST_LOG=debug 或 trace 开启
        let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("error"));

        // 使用 per-layer filtering 确保每个 layer 都按环境变量过滤
        tracing_subscriber::registry()
            .with(file_appender.with_filter(env_filter.clone()))
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_target(false)
                    .with_filter(env_filter),
            )
            .init();
        tracing::info!("日志系统已初始化，当前日志文件: {:?}", log_path);
        // 全局 panic hook 已在 crash.log 通道就绪后立即安装（见 install_panic_hook），
        // 这里不再重复安装——否则启动期（参数解析/AppState 构建）的 panic 会无人记录。
    }

    // ── 运行时前置初始化（G17 权限加固 + G18 启动打点 + G20 配置重载回调） ──
    // 在日志系统就绪后、业务逻辑前执行一键加固和打点
    sinocode_core::init_runtime_prerequisites("gui");

    // ── 启动后台会话备份清理任务（G19） ──
    // 每小时清理一次 ~/.sinocode/sessions/ 下的过期 .bak 备份
    // 注意：必须在 Tauri setup 钩子内通过 tauri::async_runtime::spawn 启动，
    // 因为 setup 钩子是同步闭包，不在 Tokio runtime guard 上下文中，
    // 直接调用 tokio::spawn 会 panic（"there is no reactor running"）。
    let sessions_dir_for_setup = dirs::home_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".sinocode")
        .join("sessions");

    // 在阻塞上下文中初始化 AppState
    //
    // Bug Critical 修复：原先 `AppState::new()` 失败时调用 `std::process::exit(1)`
    // 会让 GUI 直接崩溃。`AppState::new()` 内部所有可失败点都已添加降级兜底
    // （SessionStore 降级到 temp_dir、PersistentMemoryStore 降级到内存模式等），
    // 理论上不再返回 Err。
    //
    // R11-F6: 若未来代码改动引入新的失败路径导致 Err 返回，此处 panic 会让进程崩溃。
    // 这是故意的开发期诊断手段：比静默 exit 更易定位（panic 带完整 backtrace）。
    // 生产环境若触发此路径，用户需查看日志文件排查根因。
    // 检测是否为第二个窗口实例：若已有窗口在运行，本次启动不恢复其项目，
    // 直接显示空项目状态（仅第一个窗口恢复上一次关闭时的项目）
    let is_second_instance = instance::is_second_instance();
    let app_state = tauri::async_runtime::block_on(async {
        AppState::new(is_second_instance).await.unwrap_or_else(|e| {
            tracing::error!("AppState::new() 返回错误（理论上不应发生）: {}", e);
            panic!("AppState::new() 返回错误且未走降级路径: {}", e);
        })
    });

    // R-v1.0.309: 启动时自动初始化飞书（配置已启用则连接 WS）
    {
        let bridge = app_state.feishu_bridge.clone();
        let cfg = tauri::async_runtime::block_on(async { app_state.config.read().await.clone() });
        let fc = feishu::FeishuConfig {
            enabled: cfg.general.feishu_enabled,
            app_id: cfg.general.feishu_app_id.clone(),
            app_secret: cfg.general.feishu_app_secret.clone(),
            target_open_id: cfg.general.feishu_target_open_id.clone(),
            timeout_minutes: cfg.general.feishu_timeout_minutes,
        };
        if fc.enabled && !fc.app_id.is_empty() && !fc.app_secret.is_empty() {
            // v1.0.410：此处仍在 Tauri setup 同步闭包内，裸 tokio::spawn 没有
            // reactor guard 会 panic（与 1.0.409 闪退同根；飞书启用用户必现）。
            tauri::async_runtime::spawn(async move {
                bridge.reload_config(fc).await;
                tracing::info!("[feishu] auto-init on app start");
            });
        }
    }

    // QQ 官方机器人：同飞书，启动时自动初始化（配置已启用则连 WS 网关）
    {
        let bridge = app_state.qq_bridge.clone();
        let cfg = tauri::async_runtime::block_on(async { app_state.config.read().await.clone() });
        let qc = qq::QQConfig {
            enabled: cfg.general.qq_enabled,
            app_id: cfg.general.qq_app_id.clone(),
            app_secret: cfg.general.qq_app_secret.clone(),
            timeout_minutes: 30,
        };
        if qc.enabled && !qc.app_id.is_empty() && !qc.app_secret.is_empty() {
            tauri::async_runtime::spawn(async move {
                bridge.reload_config(qc).await;
                tracing::info!("[qq] auto-init on app start");
            });
        }
    }

    // =============================================================================
    // 系统通知与声音提醒（v1.0.376：统一后端命令，绕过 tauri-plugin-notification 的静默失败）
    // =============================================================================

    /// 发送系统通知 + 播放声音（一个命令搞定两件事）
    ///
    /// Windows：通过 PowerShell 内联脚本调用 WinRT ToastNotificationManager 发 toast
    ///         + System.Media.SystemSounds 播系统提示音
    ///         AUMID 统一为 com.sinocode.app（与 setup 里 SetCurrentProcessExplicitAppUserModelID 一致）
    /// 把文本安全嵌进 toast 的 XML（WinRT ToastNotificationManager 要求合法 XML）。
    /// 只转义 `&` `<` `>`：单引号在双引号文本节点里无需转义，且本函数调用方
    /// 已先用 `replace('\'', "''")` 处理 PowerShell 单引号字符串断裂。
    /// 转义后 title/body 里的 `&`/`<`/`>` 不再让 `XmlDocument.LoadXml` 抛异常，
    /// 避免通知静默失败（原实现直接插值，含 `A & B` 时 toast 不弹）。
    fn escape_xml_text(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    /// macOS：  osascript + afplay
    /// Linux：  notify-send + paplay
    ///
    /// 为什么绕过 tauri-plugin-notification：
    ///   实测发现 plugin:notification|notify 在 Windows 上调用时静默失败（不弹 toast，
    ///   也不报错）。根因可能是 plugin 内部对 WinRT toast 的模板选择或图标加载有兼容性问题。
    ///   直接调用 WinRT ToastNotificationManager.CreateToastNotifier(AUMID).Show(toast)
    ///   在 PowerShell 里已验证可靠工作，且可与声音播放合并为一条命令。
    #[tauri::command]
    async fn show_system_notification(
        title: String,
        body: String,
        sound_type: Option<String>,
    ) -> Result<(), String> {
        let sound = sound_type.unwrap_or_else(|| "beep".to_string());

        #[cfg(target_os = "windows")]
        {
            // 构建 PowerShell 内联命令：WinRT toast + System.Media 声音
            // 注意：title/body 里的单引号要转义，避免 PowerShell 字符串断裂；
            // 同时 title/body 会嵌进 toast 的 XML（:561），含 & < > 时
            // LoadXml(:563) 直接抛异常、通知静默失败——这里按 XML 规则
            // 先做实体转义（单引号在双引号属性/文本里无需转义，故不处理）。
            let title_escaped = escape_xml_text(&title.replace('\'', "''"));
            let body_escaped = escape_xml_text(&body.replace('\'', "''"));
            let sound_ps = match sound.as_str() {
                "task_complete" => "[System.Media.SystemSounds]::Asterisk.Play()",
                "question" => "[System.Media.SystemSounds]::Question.Play()",
                _ => "[System.Media.SystemSounds]::Beep.Play()",
            };
            let ps = format!(
                r#"
Add-Type -AssemblyName System.Runtime.WindowsRuntime
[Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument,Windows.Data.Xml.Dom,ContentType=WindowsRuntime] | Out-Null
$t = '<toast><visual><binding template="ToastText02"><text id="1">{title}</text><text id="2">{body}</text></binding></visual></toast>'
$x = [Windows.Data.Xml.Dom.XmlDocument]::new()
$x.LoadXml($t)
$toast = [Windows.UI.Notifications.ToastNotification]::new($x)
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('com.sinocode.app').Show($toast)
Start-Sleep -Milliseconds 300
{sound}
"#,
                title = title_escaped,
                body = body_escaped,
                sound = sound_ps,
            );

            // spawn 子进程异步执行，不阻塞前端
            // R-v1.0.384：必须附加 CREATE_NO_WINDOW，否则每次通知都会先闪一个
            // PowerShell 控制台黑窗再弹 Toast（用户明确反馈）。
            #[cfg(target_os = "windows")]
            use std::os::windows::process::CommandExt;
            match std::process::Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    &ps,
                ])
                .creation_flags(0x08000000) // CREATE_NO_WINDOW
                .spawn()
            {
                Ok(_) => {
                    tracing::info!("show_system_notification: toast + sound({}) sent OK", sound)
                }
                Err(e) => {
                    tracing::warn!("show_system_notification: spawn failed: {}", e);
                    return Err(format!("spawn PowerShell 失败: {}", e));
                }
            }
        }

        #[cfg(target_os = "macos")]
        {
            // macOS: osascript 发通知 + afplay 播声音
            //
            // R-FIX-2026-11-06：title/body 直接拼进 AppleScript 字符串字面量，
            // 不做转义时用户/插件塞入的 `"` 会提前闭合字符串、`;` 会跳出
            // display notification 语句执行任意 osascript——典型的命令注入。
            //
            // 用 Rust `std::process::Command::args` 传参（不经过 shell），所以
            // 注入面只剩 AppleScript 一层：只需把 title/body 里的 `\` 与 `"` 按
            // AppleScript 字面量规则转义后嵌进脚本即可，不存在 shell 层二次
            // 解释的风险。转义顺序必须先 `\` 后 `"`（否则 `\"` 会被二次处理）。
            let title_escaped = title.replace('\\', "\\\\").replace('"', "\\\"");
            let body_escaped = body.replace('\\', "\\\\").replace('"', "\\\"");
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                body_escaped, title_escaped
            );
            let _ = std::process::Command::new("osascript")
                .args(["-e", &script])
                .spawn();
            let sound_file = match sound.as_str() {
                "task_complete" => "/System/Library/Sounds/Glass.aiff",
                "question" => "/System/Library/Sounds/Question.aiff",
                _ => "/System/Library/Sounds/Blow.aiff",
            };
            let _ = std::process::Command::new("afplay").arg(sound_file).spawn();
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            // Linux: notify-send + paplay
            let _ = std::process::Command::new("notify-send")
                .args(["-u", "normal", &title, &body])
                .spawn();
            let sound_file = match sound.as_str() {
                "task_complete" => "/usr/share/sounds/freedesktop/stereo/complete.oga",
                "question" => "/usr/share/sounds/freedesktop/stereo/question.oga",
                _ => "/usr/share/sounds/freedesktop/stereo/bell.oga",
            };
            let _ = std::process::Command::new("paplay").arg(sound_file).spawn();
        }

        Ok(())
    }

    /// 播放系统提示音（保留兼容，内部转调 show_system_notification）
    #[tauri::command]
    async fn play_system_sound(sound_type: String) -> Result<(), String> {
        show_system_notification("".to_string(), "".to_string(), Some(sound_type)).await
    }

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        // G6: 在 setup 钩子中延迟注入 AppHandle 到 AppState，
        // 使配置热重载任务可以 emit "config-reloaded" 事件到前端
        .setup({
            let app_state_for_setup = app_state.clone();
            let sessions_dir = sessions_dir_for_setup.clone();
            let cli_open_path = cli_project_root.clone();
            move |app| {
                app_state_for_setup.set_app_handle(app.handle().clone());

                // 消息渠道连接状态事件：把 AppHandle 注入飞书/QQ 桥与渠道连接器，
                // 使它们能在连接建立/断开时 emit 事件到前端（前端监听
                // feishu-conn-state / qq-conn-state / channel-status-changed）。
                {
                    let handle = app.handle().clone();
                    let state_arc: std::sync::Arc<crate::AppState> =
                        app.state::<std::sync::Arc<crate::AppState>>().inner().clone();
                    let setup_state = app_state_for_setup.clone();
                    tauri::async_runtime::block_on(async move {
                        setup_state.feishu_bridge.set_app_handle(handle.clone()).await;
                        setup_state.qq_bridge.set_app_handle(handle.clone()).await;
                        crate::channel_connectors::set_app_handle(handle);
                        crate::channel_connectors::set_app_state(state_arc);
                    });
                }

                // v1.0.371: 注册本窗口到跨进程注册表
                // 初始 project_root 从 AppState 读（第一实例为上次打开的项目，
                // 第二实例为占位临时目录），set_config("project_root") 时会 update
                {
                    let current_root = app_state_for_setup.project_root.blocking_read().clone();
                    if let Some(win) = app.get_webview_window("main") {
                        #[cfg(target_os = "windows")]
                        let hwnd = win.hwnd().map(|h| h.0 as isize).unwrap_or(0);
                        #[cfg(not(target_os = "windows"))]
                        let hwnd = 0isize;
                        window_registry::register_window(
                            current_root.clone(),
                            hwnd,
                            "main".to_string(),
                        );
                        tracing::info!(
                            "窗口已注册: pid={} project_root={} hwnd={}",
                            std::process::id(),
                            current_root,
                            hwnd
                        );

                        // 启动基线窗口标题（「原来的名字」）：
                        // 有有效项目路径 → 文件夹名-SinoCode；没有 → 新会话。
                        // 之后当前会话有名字时由 sync_session_window_title 覆盖为会话名。
                        // 标题与 get_config 的暴露口径保持一致：第二实例打开项目前
                        // 根是占位临时目录，不能拿它当项目名显示。
                        let display_root = crate::state::expose_project_root(
                            app_state_for_setup.is_second_instance,
                            &current_root,
                        );
                        crate::window_title::apply_base_window_title(app.handle(), &display_root);
                    }
                }

                // v1.0.369: 如果启动时带了 --project-root 参数（由 launch_new_window command 启动的新进程），
                // emit event 让前端启动后自动调 set_config("project_root")，复用完整的项目切换逻辑。
                // 这样后端 0 代码重复，set_config 里的 reload_plugin_runtime / 清空会话 / 重置 sandbox 全部复用。
                // 注意：Tauri setup 钩子 emit 发生在 React useEffect 注册 listener 之前，会丢失事件！
                // 解决方案：① 存到 AppState 作为兜底 ② spawn 异步任务延迟发送 + 重发。
                if let Some(path) = cli_open_path.as_ref() {
                    let handle = app.handle().clone();
                    let p = path.clone();
                    let app_state = app_state_for_setup.clone();

                    // 兜底：存到 AppState，前端 mount 后可主动 query
                    // 注意：AppState::cli_pending_project_root 是 Arc<RwLock<Option<String>>>
                    {
                        let mut pending = app_state.cli_pending_project_root.blocking_write();
                        *pending = Some(p.clone());
                    }

                    tracing::info!(
                        "setup 发现 --project-root，已写入 AppState 并将延迟 emit: {}",
                        p
                    );
                    tauri::async_runtime::spawn(async move {
                        // 1.5s 后第一次 emit（给 React useEffect listen 注册时间）
                        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                        tracing::info!("emit app-start-open-project (1/2): {}", p);
                        let _ = handle.emit("app-start-open-project", p.clone());
                        // 2.5s 后再 emit 一次（防止第一次因初始化时序问题丢包）
                        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
                        tracing::info!("emit app-start-open-project (2/2): {}", p);
                        let _ = handle.emit("app-start-open-project", p.clone());
                    });
                }

                // #10 索引失效事件：订阅 fs 变更，repo_map 变化时 emit "repo_map_invalidated"
                fs_watch::spawn_repo_map_watcher(
                    app.handle().clone(),
                    std::sync::Arc::new(app_state_for_setup.clone()),
                );

                // 用户 MCP 空闲回收任务：每 20s 扫描，空闲超时自动停用子进程。
                // 关键：Tauri setup 闭包内没有 Tokio reactor guard，直接 tokio::spawn
                // 会 panic（"there is no reactor running"）导致 GUI 打开即闪退，
                // 必须用 tauri::async_runtime::spawn 派发到 Tauri 内部 runtime。
                let lazy_reaper = app_state_for_setup.lazy_mcp.clone();
                let lazy_registry = app_state_for_setup.executor.registry().clone();
                let lazy_clients = app_state_for_setup.mcp_clients.clone();
                tauri::async_runtime::spawn(async move {
                    lazy_reaper.reap_loop(lazy_registry, lazy_clients).await;
                });

                // 加载持久化的 MCP 服务器配置（按需模式：启动不拉起子进程）
                let app_state_mcp = app_state_for_setup.clone();
                tauri::async_runtime::spawn(async move {
                    let configs = load_mcp_configs().await;
                    tracing::info!(
                        "加载 {} 个持久化 MCP 服务器配置（按需模式：启用项不启动，首次调用冷启动）",
                        configs.len()
                    );
                    // 全量同步到按需中枢（停用项不入表；已删除项若运行中会被停止）
                    app_state_mcp
                        .lazy_mcp
                        .set_configs(
                            configs.clone(),
                            app_state_mcp.executor.registry(),
                            &app_state_mcp.mcp_clients,
                        )
                        .await;

                    // 缓存预热：启用但本地无新鲜 schema 缓存的服务器，一次性
                    // 拉起 → list_tools → 写缓存 → 立即停止，让首轮对话就能看到工具。
                    // 预热失败只 warn（服务器未运行时模型看不到其工具，不阻断启动）。
                    for config in configs.into_iter().filter(|c| c.auto_connect) {
                        let cache = sinocode_tools::mcp::McpSchemaCache::load();
                        if cache.get(&config.name).is_some() {
                            continue;
                        }
                        tracing::info!("按需 MCP '{}' 无 schema 缓存，后台预热中…", config.name);
                        let mut client = McpClient::new(config.clone());
                        client.set_server_name(config.name.clone());
                        let warmed = match tokio::time::timeout(
                            std::time::Duration::from_secs(30),
                            client.start(),
                        )
                        .await
                        {
                            Ok(Ok(())) => {
                                match tokio::time::timeout(
                                    std::time::Duration::from_secs(30),
                                    client.list_tools(),
                                )
                                .await
                                {
                                    Ok(Ok(tools)) => {
                                        let count = tools.len();
                                        let mut cache = sinocode_tools::mcp::McpSchemaCache::load();
                                        cache.set(&config.name, tools);
                                        cache.save();
                                        tracing::info!(
                                            "按需 MCP '{}' schema 预热完成（{} 个工具），已停止",
                                            config.name,
                                            count
                                        );
                                        true
                                    }
                                    Ok(Err(e)) => {
                                        tracing::warn!(
                                            "按需 MCP '{}' 预热 list_tools 失败: {}",
                                            config.name,
                                            e
                                        );
                                        false
                                    }
                                    Err(_) => {
                                        tracing::warn!(
                                            "按需 MCP '{}' 预热 list_tools 超时",
                                            config.name
                                        );
                                        false
                                    }
                                }
                            }
                            Ok(Err(e)) => {
                                tracing::warn!("按需 MCP '{}' 预热启动失败: {}", config.name, e);
                                false
                            }
                            Err(_) => {
                                tracing::warn!("按需 MCP '{}' 预热启动超时", config.name);
                                false
                            }
                        };
                        let _ = warmed;
                        let _ = client.stop().await;
                    }
                });

                // 插件包声明的 MCP 服务器调和（非按需自动连接 / 按需生成懒连接表）。
                // 在内置 MCP 配置连接任务之后执行，确保用户同名配置优先判定准确。
                let app_state_plugin_mcp = app_state_for_setup.clone();
                tauri::async_runtime::spawn(async move {
                    let project_root = app_state_plugin_mcp.project_root.read().await.clone();
                    reconcile_plugin_mcp(&app_state_plugin_mcp, &project_root).await;
                });

                // G19: 启动会话备份清理任务（每小时一次）
                //
                // 注意：Tauri setup 钩子是同步闭包，不在 Tokio runtime guard 上下文中，
                // 直接调用 tokio::spawn 会 panic（"there is no reactor running"）。
                // 必须使用 tauri::async_runtime::spawn，它通过全局 runtime handle
                // 在任意上下文中派发任务到 Tauri 内部的 Tokio runtime。
                if sessions_dir.exists() {
                    tauri::async_runtime::spawn(async move {
                        let interval_secs = 3600u64;
                        // 启动时先清理一次（强制清理，跳过速率限制）
                        let pruned =
                            sinocode_core::session_backup_pruning::force_prune(&sessions_dir);
                        if pruned > 0 {
                            tracing::info!(
                                "[session_backup_pruning] 启动清理: 删除 {} 个过期备份",
                                pruned
                            );
                        }
                        loop {
                            tokio::time::sleep(std::time::Duration::from_secs(interval_secs)).await;
                            // 周期清理使用带速率限制的版本
                            let pruned =
                                sinocode_core::session_backup_pruning::prune_old_session_backups(
                                    &sessions_dir,
                                );
                            if pruned > 0 {
                                tracing::info!(
                                    "[session_backup_pruning] 周期清理: 删除 {} 个过期备份",
                                    pruned
                                );
                            }
                        }
                    });
                    tracing::debug!("会话备份清理任务已启动（每小时一次）");
                }

                // 后台会话维护：压缩超大历史会话文件（消除历史的 StateChanged 事件膨胀
                // 导致的 258MB 级文件，使启动时 get_session/get_dashboard_stats 不再全量
                // 反序列化海量事件），并把存量的随机会话名回填为首条用户请求的摘要。
                if sessions_dir_for_setup.exists() {
                    let compact_store = app_state_for_setup.session_store.clone();
                    let compact_dir = sessions_dir_for_setup.clone();
                    tauri::async_runtime::spawn(async move {
                        // 延迟 1.5s，让窗口/UI 先完成首帧渲染，避免与启动抢 CPU
                        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                        compact_large_session_files(compact_store.clone(), &compact_dir).await;
                        match compact_store.backfill_auto_titles().await {
                            Ok(0) => {}
                            Ok(n) => tracing::info!("已回填 {} 个随机会话名为首条用户请求摘要", n),
                            Err(e) => tracing::warn!("回填会话标题失败: {}", e),
                        }
                    });
                    tracing::debug!("后台会话维护任务已启动（压缩超大文件 + 回填随机名）");
                }

                // 定时任务常驻 watcher（对标 DSH host-owned tasks）：用户级持久化任务表
                // （~/.sinocode/scheduled_tasks.json，跨 GUI/TUI/REPL 共享）。宿主感知版
                // start_dynamic_hosted 靠触发宿主锁保证「同一时刻只有一个宿主 tick」——
                // 抢到锁的宿主负责触发，GUI 的其它 Tauri 进程只读刷新 + 节流重抢，
                // 同一到期任务不会被多进程各触发一次。到点触发 emit scheduled-task-triggered
                // （面板即时刷新 + 通知）并 emit process-queued-message（复用 E4 派发通道：
                // 前端收到后调 sendMessage——空闲即跑、忙则「正在处理上一个请求」→ 前端
                // 再 invoke send_message → 后端 try_lock 失败入队 → Agent 完成时 E4 弹出，
                // 与用户手动插话同一套链路，天然「忙排闲跑」且不会重复发送）。
                {
                    let scheduler = app_state_for_setup.scheduler.clone();
                    // 回执写回用：投递回调里按实际结果调用 `record_delivery`
                    let receipt_scheduler = scheduler.clone();
                    let app_handle = app.handle().clone();
                    let runner = sinocode_core::SchedulerRunner::new(scheduler);
                    // setup 闭包无 reactor，必须走 tauri::async_runtime::spawn 派发（见上方
                    // G19 注释）；回调在 spawned 任务里同步执行，emit 需回到 async 上下文。
                    // 回调是 `Fn`（会被循环反复调用）：把 AppHandle 用 `Arc` 包起来共享给
                    // 每次 spawn 的子任务，避免「move 进 spawn」在第二次调用时报 E0507。
                    let shared_handle = std::sync::Arc::new(app_handle);
                    // 渠道任务回渠道路径需要 AppState（复用渠道会话视图 + 出站回发）
                    // 渠道回调需要 Arc<AppState>（与 Tauri manage 的同一份状态）；
                    // `AppState` 内部字段都是 Arc，clone 是浅拷贝。
                    let shared_state = std::sync::Arc::new(app_state_for_setup.clone());
                    tauri::async_runtime::spawn(async move {
                        let handle = runner
                            .start_dynamic_hosted(move |event| {
                                let sinocode_core::SchedulerEvent::TaskTriggered {
                                    task_id,
                                    command,
                                    new_session,
                                    channel,
                                } = event
                                else {
                                    return;
                                };
                                // 渠道创建的任务：回渠道执行（否则会在 GUI 窗口里跑，
                                // 用户根本看不到，且后续对话也被串到窗口会话）。
                                if let Some(channel) = channel {
                                    let shared_state = shared_state.clone();
                                    let app_handle = shared_handle.clone();
                                    let receipt_scheduler = receipt_scheduler.clone();
                                    let receipt_task_id = task_id.clone();
                                    let receipt_channel = channel.clone();
                                    drop(tauri::async_runtime::spawn(async move {
                                        tracing::info!(
                                            "定时任务 {task_id} 触发（来源渠道 {channel}）：{command}"
                                        );
                                        let (outcome, detail) = match crate::commands::session::run_channel_scheduled_task(
                                            shared_state,
                                            (*app_handle).clone(),
                                            channel,
                                            new_session,
                                            command,
                                        )
                                        .await
                                        {
                                            Ok(()) => (
                                                sinocode_core::scheduler::DeliveryOutcome::Delivered,
                                                Some(format!("渠道 {receipt_channel}")),
                                            ),
                                            Err(e) => {
                                                tracing::warn!("渠道定时任务执行失败: {e}");
                                                (
                                                    sinocode_core::scheduler::DeliveryOutcome::Failed,
                                                    Some(e.to_string()),
                                                )
                                            }
                                        };
                                        let mut guard = receipt_scheduler
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner());
                                        guard.record_delivery(&receipt_task_id, outcome, detail);
                                    }));
                                    return;
                                }
                                let app_handle = shared_handle.clone();
                                let receipt_scheduler = receipt_scheduler.clone();
                                let receipt_task_id = task_id.clone();
                                drop(tauri::async_runtime::spawn(async move {
                                    tracing::info!(
                                        "定时任务 {task_id} 触发：{command}（emit 给前端派发）"
                                    );
                                    let _ = app_handle.emit(
                                        "scheduled-task-triggered",
                                        serde_json::json!({
                                            "task_id": task_id,
                                            "command": command,
                                        }),
                                    );
                                    // 复用 E4 的 process-queued-message 派发通道把载荷发给
                                    // 前端（前端调 sendMessage：空闲即跑、忙则再入队）
                                    let queued = app_handle.emit(
                                        "process-queued-message",
                                        serde_json::json!({
                                            "message": format!(
                                                "⏰ 定时任务 {task_id} 到点，请执行：{command}"
                                            ),
                                            "images": serde_json::json!(null),
                                            "model": serde_json::json!(null),
                                            "queue_remaining": 0,
                                            // 前端据此先调 `new_session` 再发载荷；
                                            // 缺省（旧任务）为 false → 沿用当前会话。
                                            "new_session": new_session,
                                        }),
                                    );
                                    let (outcome, detail) = match queued {
                                        Ok(()) => (
                                            sinocode_core::scheduler::DeliveryOutcome::Delivered,
                                            Some("已下发给前端派发".to_string()),
                                        ),
                                        Err(e) => (
                                            sinocode_core::scheduler::DeliveryOutcome::Failed,
                                            Some(format!("前端事件派发失败: {e}")),
                                        ),
                                    };
                                    let mut guard = receipt_scheduler
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner());
                                    guard.record_delivery(&receipt_task_id, outcome, detail);
                                }));
                            })
                            .await;
                        // 常驻：setup 闭包无自然「退出」点，handle 必须活到进程退出。
                        // drop(handle) 会 drop stop_tx → 后台循环 stop_rx 收到 Canceled 而
                        // 立即退出，故用 forget 保持存活；Tauri 进程退出时 runtime 关闭，
                        // 任务随之终止。
                        std::mem::forget(handle);
                    });
                    tracing::debug!("定时任务常驻 watcher 已启动（宿主感知版）");
                }

                // 窗口标题不再写「SinoCode - AI编码助手-v版本号」：任务栏窗口名
                // 由上方基线（项目名/新会话）+ 会话名同步（window_title）接管，
                // 这里再写品牌名会把基线覆盖掉（历史遗留的第二处写入）。

                // Windows：为 toast 通知显式设置进程 AppUserModelID（AUMID）。
                // Tauri 的通知插件在 Windows 上调用 WinRT ToastNotificationManager 时，
                // 要求进程已设置 AUMID，否则 toast 通知静默失败（不弹出右下角气泡）。
                #[cfg(target_os = "windows")]
                {
                    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
                    // 与 tauri.conf.json 中安装后注册的 AUMID 保持一致
                    let aumid = "com.sinocode.app";
                    // 编码为 UTF-16 空结尾字符串
                    let mut utf16: Vec<u16> = aumid.encode_utf16().collect();
                    utf16.push(0);
                    let hr = unsafe {
                        SetCurrentProcessExplicitAppUserModelID(windows::core::PCWSTR::from_raw(
                            utf16.as_ptr(),
                        ))
                    };
                    if hr.is_ok() {
                        tracing::info!("已设置 Windows toast 通知 AUMID: {}", aumid);
                    } else {
                        tracing::warn!("设置 Windows toast 通知 AUMID 失败: {}", hr.err().unwrap());
                    }
                }
                Ok(())
            }
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Focused(focused) = event {
                tracing::debug!("窗口焦点变化: focused={}", focused);
            }
            // 拦截窗口关闭事件，弹出确认对话框
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let win = window.clone();
                use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
                // .dialog().message() 返回 MessageDialogBuilder，其 .show() 是回调式（非 async）
                window
                    .dialog()
                    .message("确定要关闭 SinoCode 吗？")
                    .title("确认关闭")
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "关闭".to_string(),
                        "取消".to_string(),
                    ))
                    .kind(MessageDialogKind::Warning)
                    .show(move |confirmed| {
                        if confirmed {
                            // v1.0.371: 先从跨进程注册表反注册
                            window_registry::unregister_window();
                            tracing::info!("窗口已从注册表反注册");

                            // 先 abort 推理任务，避免任务在窗口销毁后继续运行
                            // 可能导致半写入文件或未完成的 git 操作
                            // 获取 Arc 的克隆，确保在 spawn 中不会借用 win
                            let app_state: Arc<AppState> = (*win.state::<Arc<AppState>>()).clone();

                            // G4: 停止配置热重载监听，释放 ConfigWatcher 及其 reload 任务
                            // 必须在清理 agent_handle / mcp_clients 之前调用，确保
                            // reload 任务不再持有 Arc<AppState> 引用，使 AppState 可被释放
                            app_state.stop_config_watcher();

                            // 保存当前会话的 context_snapshot
                            // 在窗口关闭前保存，确保下次打开时能恢复上下文状态
                            let app_state_clone = app_state.clone();
                            let current_session_id = app_state.current_session_id.clone();
                            let current_messages = app_state.current_messages.clone();
                            let current_events = app_state.current_events.clone();
                            let session_store = app_state.session_store.clone();
                            let mcp_clients = app_state.mcp_clients.clone();
                            let agent_handle_for_close = app_state.agent_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Some(sid) = current_session_id.read().await.clone() {
                                    if !sid.is_empty() {
                                        let ctx_snapshot = {
                                            let ctx_guard =
                                                app_state_clone.context_snapshot.read().await;
                                            ctx_guard.clone()
                                        };
                                        let messages_snapshot =
                                            current_messages.read().await.clone();
                                        let events_snapshot = current_events.read().await.clone();
                                        let existing = match session_store.load(&sid).await {
                                            Ok(d) => Some(d),
                                            Err(e) => {
                                                tracing::warn!("窗口关闭时加载会话数据失败: {}", e);
                                                None
                                            }
                                        };
                                        let runtime_goal_state =
                                            sinocode_core::session_store::SessionGoalState::from_runtime(
                                                app_state_clone
                                                    .goal_condition
                                                    .read()
                                                    .await
                                                    .as_ref(),
                                                *app_state_clone
                                                    .goal_restore_suppressed
                                                    .read()
                                                    .await,
                                            );
                                        let goal_state = runtime_goal_state.or_else(|| {
                                            existing.as_ref().and_then(
                                                sinocode_core::session_store::SessionGoalState::from_session,
                                            )
                                        });
                                        // v1.0.438：项目根在闭包外取好（`or_else` 内不能 await）。
                                        // 用 app_state_clone —— 直接用 app_state 会把整个
                                        // Arc 移进闭包，导致后续 app_state 的使用全部报错。
                                        let close_project_root = {
                                            let n =
                                                sinocode_core::session_store::normalize_project_root(
                                                    app_state_clone.project_root.read().await.as_str(),
                                                );
                                            if n.is_empty() { None } else { Some(n) }
                                        };
                                        let session_data =
                                            sinocode_core::session_store::SessionData {
                                                id: sid,
                                                title: existing
                                                    .as_ref()
                                                    .and_then(|d| d.title.clone()),
                                                created_at: existing
                                                    .as_ref()
                                                    .map(|d| d.created_at)
                                                    .unwrap_or_else(chrono::Utc::now),
                                                updated_at: chrono::Utc::now(),
                                                status:
                                                    sinocode_core::session::SessionStatus::Completed,
                                                config: existing
                                                    .as_ref()
                                                    .map(|d| d.config.clone())
                                                    .unwrap_or_default(),
                                                messages: messages_snapshot,
                                                snapshots: existing
                                                    .as_ref()
                                                    .map(|d| d.snapshots.clone())
                                                    .unwrap_or_default(),
                                                snapshot_index: existing
                                                    .as_ref()
                                                    .map(|d| d.snapshot_index)
                                                    .unwrap_or(0),
                                                events: if events_snapshot.is_empty() {
                                                    None
                                                } else {
                                                    Some(clean_persist_events(events_snapshot))
                                                },
                                                parent_session_id: existing
                                                    .as_ref()
                                                    .and_then(|d| d.parent_session_id.clone()),
                                                agent_loop_state: None,
                                                goal_state,
                                                model: existing
                                                    .as_ref()
                                                    .and_then(|d| d.model.clone()),
                                                interrupt_reason: existing
                                                    .as_ref()
                                                    .and_then(|d| d.interrupt_reason.clone()),
                                                context_snapshot: ctx_snapshot,
                                                iteration_count: existing
                                                    .as_ref()
                                                    .map(|d| d.iteration_count)
                                                    .unwrap_or(0),
                                                tool_call_decisions: existing
                                                    .as_ref()
                                                    .map(|d| d.tool_call_decisions.clone())
                                                    .unwrap_or_default(),
                                                rewind_undo_snapshot: existing
                                                    .as_ref()
                                                    .and_then(|d| d.rewind_undo_snapshot.clone()),
                                                // 保留已有任务事件流，避免关窗保存时丢失
                                                task_events: existing
                                                    .as_ref()
                                                    .map(|d| d.task_events.clone())
                                                    .unwrap_or_default(),
                                                // P4：保留已有条目树（GUI UI 未接线先透传保真）
                                                entry_tree: existing
                                                    .as_ref()
                                                    .and_then(|d| d.entry_tree.clone()),
                                                // v1.0.438：已有会话沿用原项目；
                                                // 新会话记录当前项目（窗口关闭时保存）。
                                                // 注意 `or_else` 闭包里不能 await，
                                                // 故项目根在闭包外先取好。
                                                project_root: existing
                                                    .as_ref()
                                                    .and_then(|d| d.project_root.clone())
                                                    .or(close_project_root),
                                                message_feedback: Vec::new(),
                                            };
                                        if let Err(e) = session_store.save_data(&session_data).await
                                        {
                                            tracing::warn!("窗口关闭时保存会话失败: {}", e);
                                        } else {
                                            tracing::info!("窗口关闭时已保存会话 context_snapshot");
                                        }
                                    }
                                }
                            });

                            if let Ok(mut guard) = agent_handle_for_close.try_write() {
                                if let Some(handle) = guard.take() {
                                    handle.abort();
                                    tracing::info!("窗口关闭时已中止推理任务");
                                }
                            }

                            // 清理 MCP 子进程，防止孤儿进程持续占用资源
                            // R16-DEEP-035: 用 tauri::async_runtime::spawn 代替 tokio::spawn，
                            // 窗口关闭回调不在 Tokio runtime guard 上下文中，tokio::spawn 会 panic
                            let lazy_mcp_for_close = app_state.lazy_mcp.clone();
                            let registry_for_close = app_state.executor.registry().clone();
                            tauri::async_runtime::spawn(async move {
                                // 先统一停用按需 MCP（含从共享列表摘除/注销/停止）
                                lazy_mcp_for_close
                                    .deactivate_all(&registry_for_close, &mcp_clients)
                                    .await;
                                // 再兜底停止其余客户端（插件 MCP 等非按需连接）
                                let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
                                    let clients = mcp_clients.lock().await;
                                    clients.iter().cloned().collect()
                                };
                                for client_arc in client_arcs {
                                    if let Ok(mut guard) = client_arc.try_lock() {
                                        let _ = guard.stop().await;
                                    }
                                }
                                tracing::info!("窗口关闭时已清理 MCP 子进程（含按需 MCP）");
                            });

                            // 短暂延迟让 MCP 清理任务启动，避免窗口立即销毁导致 tokio runtime 提前关闭
                            // 注意：这是尽力而为，MCP 子进程的 Drop 也有兜底清理
                            win.destroy().unwrap_or_else(|e| {
                                tracing::warn!("关闭窗口失败: {}", e);
                            });
                        }
                    });
            }
        })
        .manage(Arc::new(app_state))
        .invoke_handler(tauri::generate_handler![
            // 系统通知与声音提醒（v1.0.376：show_system_notification 统一通知+声音）
            show_system_notification,
            play_system_sound,
            // 任务栏活动动画（Agent 运行中 → 图标下横条扫动；结束 → 清除）
            taskbar_activity::set_taskbar_activity,
            // 对话（Agent 集成）
            commands::chat::send_message,
            commands::chat::get_messages,
            commands::chat::submit_message_feedback,
            commands::chat::stop_inference,
            commands::chat::set_session_interrupt,
            commands::chat::health_check,
            commands::chat::optimize_prompt,
            // E4: Queued Prompts 消息队列管理
            commands::chat::get_pending_messages,
            commands::chat::clear_pending_messages,
            // 聊天（兼容旧接口）
            commands::chat::chat,
            // 定时任务管理（对标 DSH host-owned tasks；到点触发由宿主感知版 watcher 统一投递）
            commands::scheduler::list_scheduled_tasks,
            commands::scheduler::create_cron_task,
            commands::scheduler::create_interval_task,
            commands::scheduler::create_once_task,
            commands::scheduler::update_scheduled_task,
            commands::scheduler::toggle_scheduled_task,
            commands::scheduler::remove_scheduled_task,
            commands::scheduler::get_scheduler_status,
            commands::editor::inline_completion,
            // 内联 AI 编辑（Ctrl+K）
            commands::editor::inline_edit,
            // 编辑器诊断 + 格式化
            commands::editor::lint_file,
            commands::editor::format_file,
            // 项目级查找替换
            commands::editor::replace_in_files,
            commands::editor::apply_replacements,
            // 文件系统
            commands::fs::list_directory,
            commands::fs::list_files,
            commands::fs::read_file_content,
            commands::fs::read_file,
            commands::fs::start_preview_server,
            commands::fs::stop_preview_server,
            commands::fs::write_file_content,
            commands::fs::write_file,
            commands::fs::project_prompt_load,
            commands::fs::project_prompt_save,
            commands::fs::create_dir,
            commands::fs::delete_file,
            commands::fs::rename_file,
            commands::fs::copy_entry,
            commands::fs::open_in_explorer,
            commands::fs::open_path_external,
            commands::fs::read_image_data,
            commands::fs::search_files,
            commands::fs::grep_content,
            commands::fs::search_symbols,
            commands::fs::list_project_files,
            // 配置
            commands::config::get_config,
            commands::config::get_version,
            commands::config::set_config,
            commands::config::set_auto_select_models,
            commands::config::launch_new_window,
            commands::config::get_pending_project_root,
            commands::config::list_available_models,
            commands::config::refresh_model_catalog,
            commands::config::list_configured_providers,
            commands::config::select_model_provider,
            commands::config::model_supports_images,
            commands::config::reorder_providers,
            commands::config::remove_custom_provider,
            commands::config::save_provider,
            commands::config::test_connection,
            commands::config::fetch_provider_models,
            commands::config::get_env_var,
            // 生图 / 视频模型配置测试
            commands::media::test_media_model,
            // Hooks
            commands::config::list_hooks,
            commands::config::save_hooks,
            // Git
            commands::git::git_is_repo,
            commands::git::git_init,
            commands::git::git_status,
            commands::git::git_diff,
            commands::git::git_diff_all,
            commands::git::git_diff_files,
            commands::git::compare_files,
            commands::git::git_commit,
            commands::git::git_branch,
            commands::git::git_branch_list,
            commands::git::git_push,
            commands::git::git_pull,
            commands::git::git_checkout,
            commands::git::git_stash,
            commands::git::git_log,
            // 会话
            commands::session::list_sessions,
            commands::session::list_all_sessions,
            commands::session::get_session,
            commands::session::delete_session,
            commands::session::archive_session,
            commands::session::search_sessions,
            commands::session::export_session,
            commands::session::resume_session,
            commands::session::switch_session,
            commands::session::save_tool_call_decisions,
            commands::session::get_task_graph,
            commands::session::new_session,
            commands::session::branch_session,
            commands::session::get_last_session_id,
            // 工具
            commands::tools::list_tools,
            commands::tools::list_available_tools,
            commands::tools::execute_tool,
            // 审批
            commands::approval::submit_approval,
            commands::approval::get_approval_rules,
            commands::approval::remove_approval_rule,
            // ask_user 用户输入
            commands::approval::submit_user_input,
            // QueuedMessages: Agent 运行中发送补充消息（steering）
            commands::approval::queue_user_steer,
            // 手动上下文压缩（/compact 命令 + 前端压缩按钮）
            commands::context::compress_context,
            // 扩展思考
            commands::effort::set_effort_level,
            commands::effort::get_effort_level,
            // 思考强度六档（v1.0.647 五档；v1.0.650 增 xhigh，模型弹出窗固定行）
            commands::effort::set_thinking_strength,
            commands::effort::get_thinking_strength,
            // 插件
            commands::plugins::list_plugins,
            commands::plugins::list_installed_packages,
            commands::plugins::list_installed_skills,
            commands::plugins::toggle_plugin,
            commands::plugins::install_plugin,
            commands::plugins::uninstall_plugin,
            commands::plugins::rollback_plugin,
            commands::catalog::get_plugin_config,
            commands::catalog::update_plugin_config,
            // 内置插件目录（catalog）
            commands::catalog::plugin_catalog_list,
            commands::catalog::plugin_catalog_install,
            commands::catalog::plugin_catalog_uninstall,
            commands::catalog::plugin_catalog_set_enabled,
            commands::catalog::plugin_catalog_test_connection,
            commands::catalog::memory_stats,
            // 工作区信任
            commands::plugins::get_workspace_trust,
            commands::plugins::trust_current_workspace,
            commands::plugins::untrust_current_workspace,
            // Skill 搜索
            commands::plugins::search_skills,
            // 市场系统
            commands::marketplace::marketplace_list,
            commands::marketplace::marketplace_add,
            commands::marketplace::marketplace_remove,
            commands::marketplace::marketplace_update,
            commands::marketplace::marketplace_search,
            commands::marketplace::install_skill_from_marketplace,
            commands::marketplace::install_skill_from_git,
            // 终端
            commands::terminal::execute_terminal_command,
            // Python 文件运行
            commands::terminal::run_python_file,
            // 仪表盘
            commands::dashboard::get_dashboard_stats,
            commands::dashboard::get_dashboard_usage,
            commands::dashboard::get_security_summary,
            // MCP 服务器管理
            commands::mcp::get_mcp_server_status,
            commands::mcp::get_mcp_configs,
            commands::mcp::install_mcp_skill,
            commands::mcp::reload_mcp_servers,
            commands::mcp::uninstall_mcp_server,
            commands::mcp::set_mcp_enabled,
            // 检查点 / Diff / 回滚
            commands::changes::list_checkpoints,
            commands::changes::diff_with_current,
            commands::changes::diff_checkpoints,
            commands::changes::rewind_checkpoint,
            commands::changes::rewind_last_checkpoint,
            commands::changes::rewind_to_round,
            // 会话文件变更（任务完成总结）
            commands::changes::get_session_changes,
            commands::changes::diff_session_file,
            commands::changes::revert_session_file,
            commands::changes::revert_all_session_changes,
            commands::changes::accept_all_session_changes,
            commands::changes::accept_session_file,
            commands::changes::clear_session_changes,
            // 持久化记忆
            commands::memory::memory_list,
            commands::memory::memory_search,
            commands::memory::memory_add,
            commands::memory::memory_update,
            commands::memory::memory_delete,
            commands::memory::memory_sync_from_markdown,
            // Agent 模式状态机
            commands::memory::mode_get,
            commands::memory::mode_set,
            commands::memory::mode_history,
            // 斜杠命令
            commands::memory::slash_commands_list,
            // 子代理管理（对标 Claude Code Agent View）
            commands::chat::list_subagents,
            commands::chat::cancel_subagent,
            // 自动更新
            update_check,
            update_download,
            update_install,
            update_verify_download,
            update_pending_status,
            update_clear_pending,
            update_success_status,
            update_clear_success,
            update_failed_status,
            update_clear_failed,
            commands::feishu::feishu_test_connection,
            commands::feishu::feishu_last_sender_open_id,
            commands::feishu::feishu_send_test_message,
            commands::qq::qq_test_connection,
            commands::qq::qq_last_sender_open_id,
            commands::qq::qq_send_test_message,
            commands::channels::message_channel_test,
            commands::channels::message_channel_notify,
            commands::channels::message_channel_connect,
            commands::channels::message_channel_disconnect,
            commands::channels::message_channel_status,
            commands::channels::clawbot_start_login,
        ])
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(e) => {
            // 注意：此处使用 eprintln! 而非 tracing::error!，因为 tracing 可能已关闭
            eprintln!("启动 Tauri 应用失败: {}", e);
            // 也尝试写入 tracing 日志（如果 tracing 还在运行）
            tracing::error!("启动 Tauri 应用失败: {}", e);
            crash_log::write_line("BUILD_ERROR", format_args!("{}", e));
            std::process::exit(1);
        }
    };
    // ── 退出路径打点 ──
    // 关键判据：crash.log 里若停在 HEARTBEAT/PANIC 而没有 EXIT_REQUESTED/EXIT，
    // 说明进程不是自己退出的（原生崩溃 / abort / 被外部终止）；
    // 若只有 EXIT_REQUESTED 没有 PANIC，则是 Tauri 因最后一个窗口销毁而正常收尾。
    app.run(|_app_handle, event| match event {
        tauri::RunEvent::ExitRequested { code, .. } => {
            crash_log::write_line("EXIT_REQUESTED", format_args!("code={:?}", code));
        }
        tauri::RunEvent::Exit => {
            crash_log::record("EXIT", "事件循环结束，正常退出");
            // 清除 PID 标记：残留即等价于「这次是闪退」，下次启动会记 PREVIOUS_CRASH
            sinocode_core::crash_recovery::mark_closed(crash_log::PID_MARK_ID);
        }
        tauri::RunEvent::WindowEvent {
            ref label,
            ref event,
            ..
        } => match event {
            // CloseRequested 由 on_window_event 拦截并弹确认框，这里只记录事实；
            // Destroyed 才是「窗口真没了」的时刻——它直接驱动上面的退出流程。
            tauri::WindowEvent::CloseRequested { .. } => {
                crash_log::write_line("WINDOW_CLOSE_REQUESTED", format_args!("label={}", label));
            }
            tauri::WindowEvent::Destroyed => {
                crash_log::write_line("WINDOW_DESTROYED", format_args!("label={}", label));
            }
            _ => {}
        },
        _ => {}
    });
    tracing::info!("Tauri 应用正常退出");
}

#[cfg(test)]
mod terminal_command_tests {
    use super::*;

    /// Bug Critical 回归测试：PowerShell -EncodedCommand 编码
    /// 验证脚本经 UTF-16LE + Base64 编码后，可被 PowerShell 直接执行。
    #[test]
    fn test_encode_powershell_command_ascii() {
        let script = "Write-Output 'hello'";
        let encoded = encode_powershell_command(script);
        // Base64 字符串只含 ASCII 可打印字符
        assert!(encoded.is_ascii(), "Base64 输出应为纯 ASCII");
        assert!(!encoded.is_empty());

        // 解码验证：先 Base64 decode，再按 UTF-16LE 解析
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let bytes = STANDARD.decode(&encoded).expect("Base64 应可解码");
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let restored = String::from_utf16_lossy(&u16s);
        assert_eq!(restored, script, "解码后应与原脚本一致");
    }

    /// 验证包含 shell 元字符的脚本不会被错误处理（仅校验编码层）
    #[test]
    fn test_encode_powershell_command_with_metacharacters() {
        // 含 PowerShell 元字符的脚本：原拼接方式会被二次解析；EncodedCommand 不会
        let script = "$x = 'a'; Write-Output $x; & { Get-Date } | Select-Object -First 1";
        let encoded = encode_powershell_command(script);
        // 编码后是纯 Base64，不含任何 shell 元字符，PowerShell 不会再解析
        assert!(encoded
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '='));
    }

    /// 中文字符的 UTF-16LE 编码应保持完整往返
    #[test]
    fn test_encode_powershell_command_unicode() {
        let script = "Write-Output '你好，世界'";
        let encoded = encode_powershell_command(script);
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let bytes = STANDARD.decode(&encoded).expect("Base64 应可解码");
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let restored = String::from_utf16_lossy(&u16s);
        assert_eq!(restored, script, "Unicode 解码后应与原脚本一致");
    }
}

#[cfg(test)]
mod agent_event_data_tests {
    use std::collections::HashMap;

    use crate::events::{agent_stream_event_json, build_agent_event_data};
    use sinocode_core::agent::AgentStreamEvent;

    /// R-v1.0.308 根因回归：实时事件（build_agent_event_data）必须携带 error_message，
    /// 否则前端实时看到工具失败时 errorReason 为空，只能显示路径兜底文案。
    #[test]
    fn test_live_tool_call_finished_carries_error_message() {
        let event = AgentStreamEvent::ToolCallFinished {
            call_id: "call-1".to_string(),
            tool_name: "read_file".to_string(),
            success: false,
            duration_ms: 42,
            error_message: Some(
                "工具参数错误 [read_file]: 读取范围：end_line 需要搭配 start_line（1-based）使用"
                    .to_string(),
            ),
            recoverable: true,
        };
        let data = build_agent_event_data("s1", &event);
        assert_eq!(data.event_type, "tool_call_finished");
        let obj = data.data.as_object().expect("data 应为 JSON 对象");
        assert_eq!(
            obj.get("error_message").and_then(|v| v.as_str()),
            Some("工具参数错误 [read_file]: 读取范围：end_line 需要搭配 start_line（1-based）使用"),
            "实时事件必须透传 error_message"
        );
        assert_eq!(obj.get("success").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(obj.get("recoverable").and_then(|v| v.as_bool()), Some(true));
    }

    /// 成功路径不应携带 error_message（保持 None 语义）
    #[test]
    fn test_live_tool_call_finished_success_no_error() {
        let event = AgentStreamEvent::ToolCallFinished {
            call_id: "call-2".to_string(),
            tool_name: "run_command".to_string(),
            success: true,
            duration_ms: 10,
            error_message: None,
            recoverable: false,
        };
        let data = build_agent_event_data("s1", &event);
        let obj = data.data.as_object().unwrap();
        assert!(obj.get("error_message").and_then(|v| v.as_str()).is_none());
        assert_eq!(obj.get("success").and_then(|v| v.as_bool()), Some(true));
    }

    // ── R-v1.0.308 字段一致性回归：实时（build_agent_event_data）与重放
    //    （agent_stream_event_json 扁平输出）两条序列化路径字段全集必须一致，
    //    防止"同一事件两路径字段不一致"类问题再次出现 ──

    /// 关键事件在两路径下的字段键集合与值完全一致（重放=扁平 {type,...}；实时=data）
    #[test]
    fn test_live_and_replay_field_sets_identical() {
        let events: Vec<AgentStreamEvent> = vec![
            AgentStreamEvent::User {
                content: "你好".to_string(),
                images: vec![("image/png".to_string(), "BASE64".to_string())],
                created_at: Some(chrono::Utc::now()),
            },
            AgentStreamEvent::InferenceComplete {
                content: "总结".to_string(),
                has_tool_calls: false,
                prompt_tokens: Some(10),
                completion_tokens: Some(20),
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: Some(0.001),
                context_usage_ratio: Some(0.5),
                context_capacity: Some(300000),
                model_name: Some("test-model".to_string()),
                created_at: Some(chrono::Utc::now()),
            },
            AgentStreamEvent::ToolCallFinished {
                call_id: "c1".to_string(),
                tool_name: "read_file".to_string(),
                success: false,
                duration_ms: 5,
                error_message: Some("文件不存在: xxx".to_string()),
                recoverable: true,
            },
            AgentStreamEvent::CompactionPerformed {
                messages_before: 20,
                messages_after: 8,
                summary: Some("压缩摘要".to_string()),
                source: vec![sinocode_core::agent::CompactionSourceMsg {
                    role: "user".to_string(),
                    content: "原始消息".to_string(),
                }],
                archived: Vec::new(),
                manual: false,
            },
            AgentStreamEvent::IterationProgress {
                current: 3,
                max: 10,
            },
            AgentStreamEvent::TaskSteps {
                steps: vec!["a".to_string(), "b".to_string()],
                current: 1,
            },
            AgentStreamEvent::GoalUpdated {
                condition: Some(sinocode_core::goal_evaluator::GoalCondition::custom(
                    "修复登录",
                    vec!["测试通过".to_string()],
                )),
                criteria_evaluations: vec![sinocode_core::goal_evaluator::JudgeCriterionEval {
                    index: 0,
                    met: true,
                    reason: "回归通过".to_string(),
                }],
            },
            AgentStreamEvent::GoalUpdated {
                condition: None,
                criteria_evaluations: Vec::new(),
            },
            AgentStreamEvent::Error("出错了".to_string()),
            AgentStreamEvent::Warning("注意".to_string()),
            AgentStreamEvent::PlanApproved { steps: 3 },
            AgentStreamEvent::PlanRejected,
            AgentStreamEvent::ReviewCompleted {
                dimension: "安全".to_string(),
                score: 92,
                issue_count: 2,
            },
            AgentStreamEvent::RuleTriggered {
                rule_name: "rule-1".to_string(),
                matched_text: "match".to_string(),
                reminder: "提醒".to_string(),
                trigger_count: 2,
            },
            AgentStreamEvent::SessionStats {
                total_input_tokens: 100,
                total_output_tokens: 200,
                total_cost_usd: 0.01,
                tool_call_count: 3,
                per_tool_token_stats: HashMap::new(),
                iteration_count: 2,
                elapsed_duration_ms: 65000,
            },
        ];
        for ev in &events {
            let flat = agent_stream_event_json(ev);
            let flat_obj = flat.as_object().expect("重放应为 JSON 对象");
            let event_type = flat_obj
                .get("type")
                .and_then(|t| t.as_str())
                .expect("应有 type");
            let flat_keys: std::collections::BTreeSet<&str> = flat_obj
                .keys()
                .map(|s| s.as_str())
                // 重放扁平对象含 type；实时路径把 type 拆到 event_type，故比较时剔除
                .filter(|k| *k != "type")
                .collect();
            let live = build_agent_event_data("s1", ev);
            assert_eq!(live.event_type, event_type, "event_type 一致: {event_type}");
            let live_obj = live.data.as_object().expect("实时 data 应为 JSON 对象");
            let live_keys: std::collections::BTreeSet<&str> =
                live_obj.keys().map(|s| s.as_str()).collect();
            assert_eq!(
                flat_keys, live_keys,
                "字段全集实时与重放必须一致: {event_type}"
            );
            for k in &flat_keys {
                if *k == "type" {
                    continue;
                }
                assert_eq!(
                    flat_obj.get(*k),
                    live_obj.get(*k),
                    "字段值实时与重放必须一致: {event_type}.{k}"
                );
            }
        }
    }

    /// 压缩事件必须携带 source / messages_before / messages_after / summary / content，
    /// 重开会话后"查看被压缩的原始消息"才能恢复（此前重放路径丢失这些字段）
    #[test]
    fn test_compaction_carries_source_and_counts() {
        let event = AgentStreamEvent::CompactionPerformed {
            messages_before: 30,
            messages_after: 10,
            summary: Some("摘要".to_string()),
            source: vec![sinocode_core::agent::CompactionSourceMsg {
                role: "assistant".to_string(),
                content: "被压缩的原文".to_string(),
            }],
            archived: Vec::new(),
            manual: false,
        };
        let flat = agent_stream_event_json(&event);
        assert_eq!(
            flat.get("messages_before").and_then(|v| v.as_u64()),
            Some(30)
        );
        assert_eq!(
            flat.get("messages_after").and_then(|v| v.as_u64()),
            Some(10)
        );
        assert_eq!(flat.get("summary").and_then(|v| v.as_str()), Some("摘要"));
        assert!(
            flat.get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .contains("压缩"),
            "content 展示文案应存在"
        );
        let src = flat
            .get("source")
            .and_then(|v| v.as_array())
            .expect("source 应为数组");
        assert_eq!(src.len(), 1);
        assert_eq!(
            src[0].get("role").and_then(|v| v.as_str()),
            Some("assistant")
        );
        assert_eq!(
            src[0].get("content").and_then(|v| v.as_str()),
            Some("被压缩的原文")
        );
    }

    /// user 事件两路径均带 created_at 与 images（此前实时路径缺 created_at，重放缺 images）
    #[test]
    fn test_user_carries_created_at_and_images() {
        let event = AgentStreamEvent::User {
            content: "hi".to_string(),
            images: vec![("image/jpeg".to_string(), "DATA".to_string())],
            created_at: Some(chrono::Utc::now()),
        };
        let flat = agent_stream_event_json(&event);
        assert!(flat.get("created_at").and_then(|v| v.as_str()).is_some());
        let imgs = flat
            .get("images")
            .and_then(|v| v.as_array())
            .expect("images 数组");
        assert_eq!(imgs.len(), 1);
        assert_eq!(
            imgs[0].get("media_type").and_then(|v| v.as_str()),
            Some("image/jpeg")
        );
    }

    /// error/warning 统一使用 content 键（此前实时用 message、重放用 content 造成键名漂移）
    #[test]
    fn test_error_warning_use_content_key() {
        let e = agent_stream_event_json(&AgentStreamEvent::Error("错误正文".to_string()));
        assert_eq!(e.get("content").and_then(|v| v.as_str()), Some("错误正文"));
        assert!(e.get("message").is_none(), "不应再使用 message 键");
        let w = agent_stream_event_json(&AgentStreamEvent::Warning("警告正文".to_string()));
        assert_eq!(w.get("content").and_then(|v| v.as_str()), Some("警告正文"));
        assert!(w.get("message").is_none(), "不应再使用 message 键");
    }

    /// session_stats 必须同时携带展示文案 content 与结构化字段（前端优先 content，字段作兜底）
    #[test]
    fn test_session_stats_carries_structured_fields() {
        let event = AgentStreamEvent::SessionStats {
            total_input_tokens: 1000,
            total_output_tokens: 500,
            total_cost_usd: 0.1234,
            tool_call_count: 7,
            per_tool_token_stats: HashMap::new(),
            iteration_count: 3,
            elapsed_duration_ms: 125000,
        };
        let flat = agent_stream_event_json(&event);
        assert_eq!(
            flat.get("total_input_tokens").and_then(|v| v.as_u64()),
            Some(1000)
        );
        assert_eq!(
            flat.get("total_output_tokens").and_then(|v| v.as_u64()),
            Some(500)
        );
        assert_eq!(
            flat.get("tool_call_count").and_then(|v| v.as_u64()),
            Some(7)
        );
        assert_eq!(
            flat.get("iteration_count").and_then(|v| v.as_u64()),
            Some(3)
        );
        assert_eq!(
            flat.get("elapsed_duration_ms").and_then(|v| v.as_u64()),
            Some(125000)
        );
        let content = flat
            .get("content")
            .and_then(|v| v.as_str())
            .expect("content 展示文案");
        assert!(
            content.contains("任务耗时：2分5秒"),
            "耗时文案应格式化: {content}"
        );
    }

    /// plan_approved 带 content 展示文案 + steps 数字；plan_rejected 带 content
    #[test]
    fn test_plan_approved_carries_steps_and_content() {
        let a = agent_stream_event_json(&AgentStreamEvent::PlanApproved { steps: 5 });
        assert_eq!(a.get("steps").and_then(|v| v.as_u64()), Some(5));
        assert!(a
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("5"));
        let r = agent_stream_event_json(&AgentStreamEvent::PlanRejected);
        assert!(r.get("content").and_then(|v| v.as_str()).is_some());
    }

    /// rule_triggered 带 reminder / trigger_count 结构化字段（此前重放只内嵌进 content 文案）
    #[test]
    fn test_rule_triggered_carries_reminder_and_count() {
        let event = AgentStreamEvent::RuleTriggered {
            rule_name: "no_emoji".to_string(),
            matched_text: "😀".to_string(),
            reminder: "请勿使用 emoji".to_string(),
            trigger_count: 3,
        };
        let flat = agent_stream_event_json(&event);
        assert_eq!(
            flat.get("rule_name").and_then(|v| v.as_str()),
            Some("no_emoji")
        );
        assert_eq!(
            flat.get("matched_text").and_then(|v| v.as_str()),
            Some("😀")
        );
        assert_eq!(
            flat.get("reminder").and_then(|v| v.as_str()),
            Some("请勿使用 emoji")
        );
        assert_eq!(flat.get("trigger_count").and_then(|v| v.as_u64()), Some(3));
    }

    /// inference_complete 重放/实时均带 context_capacity 与 created_at（此前各缺其一）
    #[test]
    fn test_inference_complete_carries_capacity_and_created_at() {
        let event = AgentStreamEvent::InferenceComplete {
            content: "c".to_string(),
            has_tool_calls: false,
            prompt_tokens: Some(1),
            completion_tokens: Some(2),
            cache_read_tokens: None,
            cache_creation_tokens: None,
            cost_usd: Some(0.0),
            context_usage_ratio: Some(0.1),
            context_capacity: Some(200000),
            model_name: Some("m".to_string()),
            created_at: Some(chrono::Utc::now()),
        };
        let flat = agent_stream_event_json(&event);
        assert_eq!(
            flat.get("context_capacity").and_then(|v| v.as_u64()),
            Some(200000)
        );
        assert!(flat.get("created_at").and_then(|v| v.as_str()).is_some());
    }
}

#[cfg(test)]
mod bundled_cli_path_tests {
    /// 随包 CLI 前置 PATH：首次插入到最前，重复插入返回 None（防 PATH 越滚越长）。
    #[test]
    fn prefix_path_prepends_once_and_ignores_case() {
        let bundled = std::path::Path::new("D:/Program Files/SinoCode/resources/bin");
        let base = "C:/Windows/system32;D:/other";

        let next = crate::prefix_path_with_bundled(base, bundled).expect("首次应前置");
        assert!(next.starts_with("D:/Program Files/SinoCode/resources/bin"));
        assert!(next.ends_with(base), "原有 PATH 必须完整保留");

        // 已在 PATH 中（大小写不同 + 尾部多一个分隔符）→ 不再重复插入
        let with = format!("{}{}", bundled.display(), ";").to_lowercase();
        assert!(
            crate::prefix_path_with_bundled(&format!("{};{}", with, base), bundled).is_none(),
            "同一目录不得重复前置（否则 PATH 会越来越长）"
        );
    }

    /// 随包 CLI 的查找：同级 resources/bin 命中即止；都没有时返回 None（不阻塞启动）。
    #[test]
    fn find_bundled_cli_prefers_sibling_resources_bin() {
        let dir = std::env::temp_dir().join(format!(
            "sinocode-cli-lookup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("resources").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("sinocode.exe"), b"stub").unwrap();

        assert_eq!(
            crate::find_bundled_cli(&dir).as_deref(),
            Some(bin.as_path())
        );

        // 子目录自身没有 resources/bin 时，按约定向上找（安装目录的常见布局）：
        // Tauri 把 exe 放在 <安装目录>/，resources 与之同级。
        let sub = dir.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(
            crate::find_bundled_cli(&sub).as_deref(),
            Some(bin.as_path()),
            "子目录应向上命中父级的 resources/bin"
        );

        // 完全无关的目录（不含 resources/bin，也不在它下面）→ None，不阻塞启动
        let unrelated = std::env::temp_dir().join(format!(
            "sinocode-cli-none-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&unrelated).unwrap();
        assert!(crate::find_bundled_cli(&unrelated).is_none());

        let _ = std::fs::remove_dir_all(&unrelated);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod gui_write_encoding_tests {
    use super::{
        decode_file_content, detect_write_encoding, encode_for_gui_write, encode_gui_write_bytes,
        GuiWriteEncoding,
    };
    use std::path::Path;

    fn roundtrip(original: &[u8], new_content: &str) -> Vec<u8> {
        let bytes = encode_gui_write_bytes(Some(original), new_content, Path::new("t.txt"))
            .expect("编码应无损");
        assert_eq!(
            decode_file_content(&bytes),
            new_content,
            "写回字节经读侧解码必须还原新内容"
        );
        bytes
    }

    #[test]
    fn gbk_file_roundtrip_preserves_encoding() {
        let (original, _, had_errors) = encoding_rs::GBK.encode("echo 你好\r\nrem 旧行\r\n");
        assert!(!had_errors);
        let bytes = roundtrip(&original, "echo 你好\r\nrem 新行\r\n");
        assert!(
            std::str::from_utf8(&bytes).is_err(),
            "含中文的 GBK 写回字节不应是合法 UTF-8（否则已被静默转码）"
        );
        let (decoded, _, had_errors) = encoding_rs::GBK.decode(&bytes);
        assert!(!had_errors);
        assert_eq!(decoded, "echo 你好\r\nrem 新行\r\n");
    }

    #[test]
    fn utf16_le_and_be_roundtrip_preserve_bom() {
        for (bom, big_endian) in [([0xFFu8, 0xFEu8], false), ([0xFE, 0xFF], true)] {
            let mut original = bom.to_vec();
            for unit in "Write-Host 你好\r\n".encode_utf16() {
                let bytes = if big_endian {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                };
                original.extend_from_slice(&bytes);
            }
            assert_eq!(
                detect_write_encoding(&original),
                GuiWriteEncoding::Utf16 { big_endian }
            );
            let bytes = roundtrip(&original, "Write-Host 世界\r\n");
            assert_eq!(&bytes[..2], &bom, "UTF-16 BOM 必须原样保留");
        }
    }

    #[test]
    fn utf8_bom_is_preserved_on_write_back() {
        let mut original = vec![0xEF, 0xBB, 0xBF];
        original.extend_from_slice("line1\nline2\n".as_bytes());
        let bytes = roundtrip(&original, "line1\nline2-changed\n");
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF], "UTF-8 BOM 必须保留");
    }

    #[test]
    fn plain_utf8_and_new_file_stay_utf8_without_bom() {
        let bytes = roundtrip("hello\n".as_bytes(), "hello world\n");
        assert_eq!(bytes, b"hello world\n");
        // 新建文件（无磁盘原字节）：保持既往 UTF-8 无 BOM 行为，中文也不转 GBK。
        let bytes = encode_gui_write_bytes(None, "新文件 中文\n", Path::new("new.txt"))
            .expect("新建应成功");
        assert_eq!(bytes, "新文件 中文\n".as_bytes());
    }

    #[test]
    fn legacy_encoding_rejects_unrepresentable_chars() {
        let (original, _, _) = encoding_rs::GBK.encode("echo 你好\r\n");
        let err = encode_gui_write_bytes(Some(&original), "echo 😀\r\n", Path::new("a.bat"))
            .expect_err("GBK 无法表示 emoji，必须拒写而非写成实体");
        assert!(err.contains("UTF-8"), "错误须指导用户转 UTF-8: {err}");
        // 直接配对 API 的 lossless 标记同样为 false（调用方契约）。
        let (_, lossless) = encode_for_gui_write(
            "😀",
            GuiWriteEncoding::Tools(
                sinocode_tools::FileEncoding::Legacy(encoding_rs::GBK),
                false,
            ),
        );
        assert!(!lossless);
    }

    #[test]
    fn crlf_and_lf_survive_encoding_roundtrip() {
        let (original, _, _) = encoding_rs::GBK.encode("行一\r\n行二");
        let bytes = roundtrip(&original, "行一\r\n行二改");
        let text = decode_file_content(&bytes);
        assert!(text.contains("\r\n"), "CRLF 不得在编码往返中被改写");
        assert!(!text.ends_with('\n'), "无结尾换行的文件不得被追加换行");
    }
}
