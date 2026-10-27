// =============================================================================
// SinoCode GUI 外部退出码看门狗
// =============================================================================
// 为什么需要独立进程：
// GUI 内的 panic hook / SetUnhandledExceptionFilter 只能覆盖「进程还活着、
// 还能执行代码」的死法。以下情况进程内没有任何机会落盘：
// - RaiseFailFastException（部分 abort 路径绕过未处理异常过滤器）
// - 被外部 TerminateProcess（任务管理器结束任务、安装器杀进程）
// - 父 Job 对象整体终止
// 进程消失后，唯一还能记录事实的就是另一个进程。本程序在 GUI 启动时被拉起，
// 持有 GUI 进程句柄并阻塞等待；GUI 一死，立刻把系统给出的退出码追加进 crash.log。
//
// 调用方式（GUI 侧见 gui/src-tauri/src/crash_log.rs 的 spawn_exit_watchdog）：
//   sinocode-watchdog.exe --watchdog <gui_pid> <gui_started_unix_ms>
//
// 输出（与 crash_log.rs 完全同格式，pid 字段是 GUI 的 pid，便于按会话分组）：
//   [<UTC>] pid=<gui_pid> WATCHDOG_EXIT exit_code=0x... label=... uptime_s=... watchdog_pid=...
//   [<UTC>] pid=<gui_pid> WATCHDOG_ERROR <失败原因> watchdog_pid=...
// =============================================================================

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// 与 crash_log.rs 共用同一覆盖约定，便于测试与排障时重定向
const ENV_LOG_DIR: &str = "SINOCODE_CRASH_LOG_DIR";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some((gui_pid, started_ms)) = parse_args(&args) else {
        eprintln!("usage: sinocode-watchdog --watchdog <pid> <started_unix_ms>");
        std::process::exit(2);
    };

    match wait_for_exit(gui_pid) {
        Ok(code) => {
            append_line(
                gui_pid,
                &format!(
                    "WATCHDOG_EXIT exit_code=0x{:08X} label={} uptime_s={} watchdog_pid={}",
                    code,
                    exit_code_label(code),
                    uptime_secs(started_ms),
                    std::process::id()
                ),
            );
        }
        Err(reason) => {
            append_line(
                gui_pid,
                &format!(
                    "WATCHDOG_ERROR {} watchdog_pid={}",
                    reason,
                    std::process::id()
                ),
            );
            std::process::exit(1);
        }
    }
}

fn parse_args(args: &[String]) -> Option<(u32, u64)> {
    let pos = args.iter().position(|a| a == "--watchdog")?;
    let pid = args.get(pos + 1)?.parse().ok()?;
    let started = args.get(pos + 2)?.parse().ok()?;
    Some((pid, started))
}

/// 等目标进程结束并返回其退出码。崩溃时这里拿到的是异常码
/// （如 0xC0000005），被 TerminateProcess 时是调用方给的码。
#[cfg(target_os = "windows")]
fn wait_for_exit(pid: u32) -> Result<u32, String> {
    use std::ffi::c_void;

    const PROCESS_SYNCHRONIZE: u32 = 0x0010_0000;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_FAILED: u32 = 0xFFFF_FFFF;

    // 裸 FFI 与 crash_log.rs 的原生崩溃捕获同理：避免 windows crate 版本的
    // API 位置差异，链接器只需 kernel32 的静态导入表。
    #[allow(non_snake_case)]
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn GetExitCodeProcess(process: *mut c_void, exit_code: *mut u32) -> i32;
        fn CloseHandle(object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    // SAFETY: 句柄只在本函数内使用，成功路径与失败路径都配对 CloseHandle；
    // 所有指针要么为空（已在调用前判空），要么指向本栈上的有效变量。
    unsafe {
        let handle = OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if handle.is_null() {
            return Err(format!(
                "OpenProcess(pid={}) failed: GetLastError={}",
                pid,
                GetLastError()
            ));
        }

        let waited = WaitForSingleObject(handle, INFINITE);
        if waited == WAIT_FAILED {
            let err = GetLastError();
            CloseHandle(handle);
            return Err(format!("WaitForSingleObject failed: GetLastError={}", err));
        }

        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code);
        // CloseHandle 可能覆盖 last error，先取再关
        let err = GetLastError();
        CloseHandle(handle);
        if ok == 0 {
            return Err(format!("GetExitCodeProcess failed: GetLastError={}", err));
        }
        Ok(code)
    }
}

#[cfg(not(target_os = "windows"))]
fn wait_for_exit(_pid: u32) -> Result<u32, String> {
    Err("仅支持 Windows".to_string())
}

/// 常见 NTSTATUS 退出码 → 可读标签；未知码保留原始十六进制供事后查
fn exit_code_label(code: u32) -> &'static str {
    match code {
        0x0000_0000 => "clean",
        0x0000_0001 => "generic_error",
        0x8000_0003 => "breakpoint",
        0xC000_0005 => "access_violation",
        0xC000_0006 => "in_page_error",
        0xC000_0017 => "no_memory",
        0xC000_001D => "illegal_instruction",
        0xC000_00FD => "stack_overflow",
        0xC000_0135 => "dll_not_found",
        0xC000_0139 => "entrypoint_not_found",
        0xC000_013A => "control_c_exit",
        0xC000_0142 => "dll_init_failed",
        0xC000_0374 => "heap_corruption",
        0xC000_0409 => "stack_buffer_overrun",
        0xC000_041D => "fatal_user_callback_exception",
        0xC000_0602 => "fail_fast_exception",
        // PowerShell Stop-Process / 部分安装器的 TerminateProcess(-1) 签名
        0xFFFF_FFFF => "terminated",
        _ => "unknown",
    }
}

/// 与 crash_log.rs 相同的行格式；pid 字段写 GUI 的 pid（本进程只是见证者）
fn append_line(gui_pid: u32, detail: &str) {
    let path = log_dir().join("crash.log");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let _ = writeln!(
        file,
        "[{}] pid={} {}",
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"),
        gui_pid,
        detail
    );
    // 写完立刻 flush：安装器/系统可能下一瞬间就继续杀进程
    let _ = file.flush();
}

fn log_dir() -> PathBuf {
    if let Ok(custom) = std::env::var(ENV_LOG_DIR) {
        if !custom.is_empty() {
            return PathBuf::from(custom);
        }
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("sinocode")
        .join("logs")
}

fn uptime_secs(started_ms: u64) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    now.saturating_sub(started_ms) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_watchdog_args() {
        let args = vec![
            "sinocode-watchdog.exe".to_string(),
            "--watchdog".to_string(),
            "1234".to_string(),
            "1700000000000".to_string(),
        ];
        assert_eq!(parse_args(&args), Some((1234, 1_700_000_000_000)));
        assert_eq!(parse_args(&["sinocode-watchdog.exe".to_string()]), None);
        assert_eq!(
            parse_args(&["x".to_string(), "--watchdog".to_string(), "abc".to_string()]),
            None
        );
    }

    #[test]
    fn labels_known_exit_codes() {
        assert_eq!(exit_code_label(0), "clean");
        assert_eq!(exit_code_label(0xC000_0005), "access_violation");
        assert_eq!(exit_code_label(0xC000_0409), "stack_buffer_overrun");
        assert_eq!(exit_code_label(0x0000_0007), "unknown");
    }

    /// 真实等待一个子进程结束并拿到它的退出码，再验证落盘格式。
    #[cfg(target_os = "windows")]
    #[test]
    fn waits_child_and_records_exit_code() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let dir = std::env::temp_dir().join(format!("sinocode_watchdog_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var(ENV_LOG_DIR, &dir);

        let started_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 2 127.0.0.1 >nul & exit 7"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn cmd");

        let code = wait_for_exit(child.id()).expect("应能等到子进程退出");
        let _ = child.wait();
        assert_eq!(code, 7);

        append_line(
            child.id(),
            &format!(
                "WATCHDOG_EXIT exit_code=0x{:08X} label={} uptime_s={} watchdog_pid={}",
                code,
                exit_code_label(code),
                uptime_secs(started_ms),
                std::process::id()
            ),
        );

        let content = std::fs::read_to_string(log_dir().join("crash.log")).expect("日志应存在");
        assert!(
            content.contains("WATCHDOG_EXIT exit_code=0x00000007 label=unknown"),
            "实际内容: {content}"
        );
        assert!(
            content.contains(&format!("pid={} WATCHDOG_EXIT", child.id())),
            "pid 字段应为被监控进程，实际内容: {content}"
        );

        let _ = std::fs::remove_dir_all(&dir);
        std::env::remove_var(ENV_LOG_DIR);
    }
}
