// =============================================================================
// GUI 闪退取证通道（crash.log）
// =============================================================================
// 为什么需要这一条独立通道：
// - release 构建带 `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`
//   （见 main.rs），stderr 直接丢失，panic 信息与 runtime 打印全部看不见；
// - tracing 文件层只收 error 级别，且只覆盖「Rust panic」这一种死法。
//   abort()（分配失败）、栈溢出、原生访问违例、被外部终止都不会经过 panic hook；
// - 启动阶段 tracing 尚未 init 时的失败同样无记录。
// 结果：历史上多次闪退（含 2026-10-18 09:58 那次）事后拿不到任何证据。
//
// 本模块提供一条与 tracing 完全解耦的同步落盘通道，记录：
//   START / HEARTBEAT / PANIC / EXIT_REQUESTED / EXIT / WINDOW_* / PREVIOUS_CRASH。
// 「有没有 EXIT 行」正是区分「程序自己退出」与「进程被打死」的判据。
//
// 安全性约束（hook 里再 panic 会把事情搞得更糟）：
// - init() 之后不再做路径解析，只 write + flush
// - write_line 走 `io::Write::write_fmt` 直落 File 句柄，格式化过程不做堆分配
// - 重入标志：通道内部再触发一次写入时直接丢弃，绝不自锁死
// - 互斥锁中毒后仍继续写（PoisonError::into_inner）
// =============================================================================

use std::fmt::Arguments;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// 单文件上限：超过则改名为 crash.log.old，保留一份旧档，避免无界增长。
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

/// crash_recovery 用的进程级标识（落盘为 ~/.sinocode/active_pids/gui.pid）
pub const PID_MARK_ID: &str = "gui";

/// 测试环境变量：覆盖 crash.log 目录，避免单测写进真实用户目录
/// （与 crash_recovery::SINOCODE_ACTIVE_PIDS_DIR 同一约定）
const ENV_DIR: &str = "SINOCODE_CRASH_LOG_DIR";

static FILE: OnceLock<Mutex<File>> = OnceLock::new();
static RECORDING: AtomicBool = AtomicBool::new(false);

/// crash.log 路径：与 tracing 日志同目录，便于和 app_YYYY-Www.log 对照排查
pub fn path() -> PathBuf {
    log_dir().join("crash.log")
}

fn log_dir() -> PathBuf {
    if let Ok(custom) = std::env::var(ENV_DIR) {
        if !custom.is_empty() {
            return PathBuf::from(custom);
        }
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("sinocode")
        .join("logs")
}

/// 打开（必要时建目录 + 轮转超限旧档）crash.log。
/// 必须在进程启动最早期调用；失败时静默降级为「无 crash.log」，不影响启动。
pub fn init() {
    let p = path();
    let Some(parent) = p.parent().map(PathBuf::from) else {
        return;
    };
    let _ = std::fs::create_dir_all(&parent);
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = FILE.set(Mutex::new(file));
    }
    rotate_if_oversized(&parent, &p);
}

/// 超过上限时改名保留旧档，并让常驻句柄指向新建的 crash.log
fn rotate_if_oversized(dir: &Path, file: &Path) {
    let Ok(meta) = std::fs::metadata(file) else {
        return;
    };
    if meta.len() <= MAX_LOG_BYTES {
        return;
    }
    let old = dir.join("crash.log.old");
    let _ = std::fs::remove_file(&old);
    if std::fs::rename(file, &old).is_err() {
        return;
    }
    if let (Some(m), Ok(new_file)) = (FILE.get(), OpenOptions::new().create(true).append(true).open(file))
    {
        let mut guard = m.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = new_file;
    }
}

/// 同步写一行取证记录：`[<UTC>] pid=<pid> <tag> <detail>`。
/// 未 init 或通道正在写入时为 no-op。
pub fn write_line(tag: &str, detail: Arguments<'_>) {
    // 重入保护：panic hook 与心跳线程彼此嵌套触发时丢弃后到的一条
    if RECORDING.swap(true, Ordering::AcqRel) {
        return;
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            RECORDING.store(false, Ordering::Release);
        }
    }
    let _reset = Reset;

    let Some(m) = FILE.get() else { return };
    let mut file = m.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = writeln!(
        file,
        "[{}] pid={} {} {}",
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"),
        std::process::id(),
        tag,
        detail
    );
    // 同步 flush：进程可能在下一微秒就被 abort/终止，缓冲留着等于没写
    let _ = file.flush();
}

/// 已持有 String 明细时的便捷入口
pub fn record(tag: &str, detail: &str) {
    write_line(tag, format_args!("{}", detail));
}

/// 启动期一次性写清进程身份，供事后与 WER / 会话文件时间戳对齐
pub fn record_startup() {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "(unknown)".to_string());
    record(
        "START",
        &format!(
            "pid={} version={} exe={}",
            std::process::id(),
            env!("CARGO_PKG_VERSION"),
            exe
        ),
    );
}

/// 心跳 + 提交内存水位采样线程。
///
/// 用途：闪退后看最后几行——
/// - 有 EXIT/EXIT_REQUESTED → 程序自己走了退出路径（不是崩溃）
/// - 无退出记录且 commit_avail_mb 持续走低 → 内存压力导致的 abort
/// - 无退出记录且内存水位正常 → 原生崩溃或被外部终止，需换 minidump 路线
///
/// 用裸 std 线程而非 tokio：tokio runtime 可能先于退出流程被丢弃，
/// 而这条通道要在最坏情况下仍然可用。
pub fn spawn_watchdog(interval: Duration) {
    let started = Instant::now();
    let log_file = path();
    let log_dir = log_file.parent().map(PathBuf::from);
    let _ = std::thread::Builder::new()
        .name("crash-watchdog".to_string())
        .spawn(move || loop {
            std::thread::sleep(interval);
            heartbeat(started.elapsed());
            if let Some(dir) = &log_dir {
                rotate_if_oversized(dir, &log_file);
            }
        });
}

fn heartbeat(uptime: Duration) {
    #[cfg(target_os = "windows")]
    {
        // ullTotalPageFile / ullAvailPageFile 是「提交 charge 上限 / 剩余量」，
        // 不是物理页文件；剩余提交空间归零时新分配即失败。
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
            const MB: u64 = 1024 * 1024;
            write_line(
                "HEARTBEAT",
                format_args!(
                    "up={}s commit_avail_mb={} commit_total_mb={} phys_avail_mb={}",
                    uptime.as_secs(),
                    status.ullAvailPageFile / MB,
                    status.ullTotalPageFile / MB,
                    status.ullAvailPhys / MB
                ),
            );
            return;
        }
    }
    write_line("HEARTBEAT", format_args!("up={}s", uptime.as_secs()));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// crash.log 必须同步落盘：进程下一秒就 abort 时，缓冲里的记录等于没有记录。
    #[test]
    fn writes_lines_immediately_to_configured_dir() {
        let dir = std::env::temp_dir().join(format!("sinocode_crash_log_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var(ENV_DIR, &dir);

        init();
        write_line("TAG_A", format_args!("detail={}", 1));
        record("TAG_B", "boom");

        let content = std::fs::read_to_string(path()).expect("init 应已创建 crash.log");
        assert!(content.contains("TAG_A detail=1"), "实际内容: {content}");
        assert!(content.contains("TAG_B boom"), "实际内容: {content}");
        assert!(
            content.contains(&format!("pid={}", std::process::id())),
            "每行应带 pid，实际内容: {content}"
        );
        assert_eq!(content.lines().count(), 2, "两条记录都应已 flush 落盘");

        let _ = std::fs::remove_dir_all(&dir);
        std::env::remove_var(ENV_DIR);
    }
}
