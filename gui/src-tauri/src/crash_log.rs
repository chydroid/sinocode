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
//   START / HEARTBEAT / MEMORY_PRESSURE / MEMORY_RECOVERED / PANIC /
//   NATIVE_CRASH / NATIVE_CONTEXT / NATIVE_PROBE / NATIVE_STACK_OVERFLOW /
//   ALLOC_RESERVE / ALLOC_FAIL / ALLOC_RESCUE / ALLOC_RECOVERED / ALLOC_FATAL /
//   ALLOC_BIG / ALLOC_DOUBLE_FREE /
//   EXIT_REQUESTED / EXIT / WINDOW_* / PREVIOUS_CRASH / UPDATE / WATCHDOG_*。
// 「有没有 EXIT 行」正是区分「程序自己退出」与「进程被打死」的判据。
//
// NATIVE_CRASH 由 SetUnhandledExceptionFilter 写入（Windows）：panic hook 收不到
// 访问违例、std::process::abort() 等原生异常，这里在进程死前把异常码/地址写进
// crash.log，并落一张 minidump（logs/minidumps/，保留最近 5 份）供事后分析。
//
// 0xC0000409（__fastfail，int 0x29）不走任何用户态异常分发：UEF / VEH /
// vectored-continue 实测全部收不到，WER 在本机也不落 dump。这条死法只剩两个
// 进程内取证点：分配器（ALLOC_*，见 alloc_guard.rs）与栈耗尽专用的 raw 通道
// （NATIVE_STACK_OVERFLOW，见 rawlog.rs）。
//
// WATCHDOG_ARMED / WATCHDOG_EXIT 来自独立进程 sinocode-watchdog.exe（见
// spawn_exit_watchdog）：fast-fail、外部 TerminateProcess、Job 整体终止这类
// 连未处理异常过滤器都绕过的死法，进程内无处落盘，只有外部见证者能记下退出码。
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
/// 上一次心跳是否处于「提交额度紧张」：只在边沿写 MEMORY_PRESSURE / MEMORY_RECOVERED
static MEMORY_PRESSURE: AtomicBool = AtomicBool::new(false);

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
        // 同一路径再开一条「不分配」的 raw 通道：分配失败 / 栈耗尽时
        // write_line 的 format! 与 Mutex 可能再次崩溃，只有 raw 通道还能落盘。
        crate::rawlog::init(&p);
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
    if let (Some(m), Ok(new_file)) = (
        FILE.get(),
        OpenOptions::new().create(true).append(true).open(file),
    ) {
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

/// 拉起外部退出码看门狗（sinocode-watchdog.exe）。
///
/// 上面的 spawn_watchdog 是进程内心跳线程，随进程一起消失；这里换成独立进程，
/// 在 GUI 消失后往 crash.log 写 WATCHDOG_EXIT（系统给出的退出码/异常码）。
/// 找不到可执行文件时只记一行 WATCHDOG_ARMED failed，不影响启动。
pub fn spawn_exit_watchdog() {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

        let Some(exe) = find_exit_watchdog() else {
            record("WATCHDOG_ARMED", "failed: 未找到 sinocode-watchdog.exe");
            return;
        };
        let started_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let pid_arg = std::process::id().to_string();
        let started_arg = started_ms.to_string();
        let build = |breakaway: bool| {
            let mut cmd = std::process::Command::new(&exe);
            cmd.arg("--watchdog")
                .arg(&pid_arg)
                .arg(&started_arg)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(
                    CREATE_NO_WINDOW
                        | if breakaway {
                            CREATE_BREAKAWAY_FROM_JOB
                        } else {
                            0
                        },
                );
            cmd
        };

        // 宿主若在 Job 对象里（某些终端/更新器），不 breakaway 会随 Job 一起被杀；
        // 但 Job 不允许 breakaway 时 CreateProcess 直接失败，故回退一次。
        let spawned = match build(true).spawn() {
            Ok(child) => Ok((child.id(), "")),
            Err(first) => match build(false).spawn() {
                Ok(child) => Ok((child.id(), " (no-breakaway)")),
                Err(second) => Err((first, second)),
            },
        };
        match spawned {
            Ok((child_pid, note)) => record(
                "WATCHDOG_ARMED",
                &format!("child_pid={} path={}{}", child_pid, exe.display(), note),
            ),
            Err((first, second)) => record(
                "WATCHDOG_ARMED",
                &format!("failed: {} / {} path={}", first, second, exe.display()),
            ),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {}
}

/// 查找看门狗：环境变量覆盖 → 与 GUI 同目录 → 向上 4 层的 resources/bin。
/// resources/bin 是 Tauri bundle.resources 的落点（与 rg.exe 同一约定）。
#[cfg(target_os = "windows")]
fn find_exit_watchdog() -> Option<PathBuf> {
    const NAME: &str = "sinocode-watchdog.exe";
    if let Ok(p) = std::env::var("SINOCODE_WATCHDOG_PATH") {
        let candidate = PathBuf::from(p);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?;
    let sibling = dir.join(NAME);
    if sibling.is_file() {
        return Some(sibling);
    }
    for _ in 0..4 {
        let candidate = dir.join("resources").join("bin").join(NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = dir.parent()?;
    }
    None
}

// =============================================================================
// 原生崩溃捕获（Windows）：顶层异常过滤器 + 向量化异常过滤器 + minidump
// =============================================================================
// 为什么必须单独做：
// - panic hook 只覆盖 Rust panic；SEH 访问违例、abort()、栈溢出等原生异常
//   直接跳过它，进程在无任何记录的情况下消失（2026-10-18 / 2026-10-20 闪退）；
// - SetErrorMode(SEM_NOGPFAULTERRORBOX)（见 lib.rs）又抑制了崩溃对话框，
//   WER 也不一定留 Application Error 记录，事后无从取证。
//
// 两条捕获通道的分工（2026-10-27 用故意破坏堆的独立进程实测确认）：
// - SetUnhandledExceptionFilter：访问违例等普通未处理异常，异常码可被 SEH 处理；
// - AddVectoredExceptionHandler：堆损坏 0xC0000374 / 快速失败 0xC0000409 这类
//   fail-fast 异常**不会**调用未处理异常过滤器，也不进 WER（实测无任何
//   Application Error 记录），只有 VEH 能在进程消失前拿到异常并落 dump。
//   实测在 VEH 内调用 MiniDumpWriteDump 可以成功写出完整内存快照。
//
// 实现用裸 FFI 而非 windows crate：与 lib.rs 的 SetErrorMode 同理，避免
// windows crate 版本间 API 位置差异。dbghelp.dll 由静态导入表在进程启动时
// 加载，过滤器中调用 MiniDumpWriteDump 不会触发运行时加载（避免 loader lock 死锁）。
//
// 过滤器只做一件事：同步写 NATIVE_* 行 + 落 minidump，然后返回
// EXCEPTION_CONTINUE_SEARCH 交还系统默认处理（进程仍按原语义终止）。
// 未处理异常过滤器额外先记录故障现场的寄存器（NATIVE_CONTEXT）；0xC000001D
// 还会把 Rax 指向的 Arc 头读出来（NATIVE_PROBE）并改落全内存 dump。
#[cfg(target_os = "windows")]
mod native_crash {
    use super::log_dir;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;

    /// minidump 保留数量：fail-fast 写的是全内存快照（单份可达数百 MB），只留最近 3 份
    const KEEP_DUMPS: usize = 3;
    /// MiniDumpWithThreadInfo：附带各线程信息，体积仍可控
    const MINIDUMP_WITH_THREAD_INFO: u32 = 0x0000_1000;
    const MINIDUMP_WITH_FULL_MEMORY: u32 = 0x0000_0002;
    const MINIDUMP_WITH_HANDLE_DATA: u32 = 0x0000_0004;
    const MINIDUMP_WITH_UNLOADED_MODULES: u32 = 0x0000_0020;
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    /// 绕过 SetUnhandledExceptionFilter 的 fail-fast 异常码。
    /// STATUS_HEAP_CORRUPTION / STATUS_STACK_BUFFER_OVERRUN / STATUS_FAIL_FAST_EXCEPTION
    const FAILFAST_CODES: [u32; 3] = [0xC000_0374, 0xC000_0409, 0xC000_0602];

    /// STATUS_ILLEGAL_INSTRUCTION：Arc 计数溢出保护（`lock incq (%rax); jle ud2`）
    /// 和 `debug_assert` 都用这条码。2026-10-30 两次闪退都是它。
    const STATUS_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;

    /// STATUS_STACK_OVERFLOW：栈耗尽。VEH 能拿到它（实测），但此时线程已没有
    /// 可用栈，write_line 的格式化/加锁都可能二次崩溃，必须走 raw 通道。
    const STATUS_STACK_OVERFLOW: u32 = 0xC000_00FD;

    /// x64 CONTEXT 中通用寄存器的偏移（winnt.h：ContextFlags@0x30 之后按序排列，
    /// Rax@0x88 … R15@0x100，Rip@0x108）。已按 2026-10-30 的 dump 实测校正。
    const CTX_CONTEXT_FLAGS: usize = 0x30;
    const CTX_RAX: usize = 0x88;
    const CTX_RCX: usize = 0x90;
    const CTX_RDX: usize = 0x98;
    const CTX_RBX: usize = 0xa0;
    const CTX_RSP: usize = 0xa8;
    const CTX_RBP: usize = 0xb0;
    const CTX_RSI: usize = 0xb8;
    const CTX_RDI: usize = 0xc0;
    const CTX_R8: usize = 0xc8;
    const CTX_R9: usize = 0xd0;
    const CTX_R10: usize = 0xd8;
    const CTX_R11: usize = 0xe0;
    const CTX_R12: usize = 0xe8;
    const CTX_R13: usize = 0xf0;
    const CTX_R14: usize = 0xf8;
    const CTX_R15: usize = 0x100;
    const CTX_RIP: usize = 0x108;

    /// 异常记录的前 32 字节布局（winnt.h 的 EXCEPTION_RECORD 前缀）。
    /// 只读取过滤判断需要的字段，ExceptionInformation 固定 15 项。
    #[repr(C)]
    struct ExceptionRecord {
        exception_code: u32,
        exception_flags: u32,
        exception_record: *mut ExceptionRecord,
        exception_address: *mut c_void,
        number_parameters: u32,
        exception_information: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        exception_record: *mut ExceptionRecord,
        context_record: *mut c_void,
    }

    /// dbghelp.h 在 pshpack4 下定义该结构：x64 上 sizeof=16、指针 offset=4。
    /// 用 repr(C) 会得到 24 字节（指针 offset=8），dbghelp 按错误偏移读指针后
    /// 直接返回 ERROR_NOACCESS（0x800703E6），dump 为空——必须 packed(4)。
    #[repr(C, packed(4))]
    struct MinidumpExceptionInformation {
        thread_id: u32,
        exception_pointers: *mut ExceptionPointers,
        client_pointers: i32,
    }

    #[allow(non_snake_case)]
    #[link(name = "kernel32")]
    extern "system" {
        fn SetUnhandledExceptionFilter(
            filter: Option<unsafe extern "system" fn(*mut ExceptionPointers) -> i32>,
        ) -> Option<unsafe extern "system" fn(*mut ExceptionPointers) -> i32>;
        fn AddVectoredExceptionHandler(
            first: u32,
            handler: Option<unsafe extern "system" fn(*mut ExceptionPointers) -> i32>,
        ) -> *mut c_void;
        fn GetCurrentThreadId() -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn ReadProcessMemory(
            process: *mut c_void,
            base_address: *const c_void,
            buffer: *mut c_void,
            size: usize,
            bytes_read: *mut usize,
        ) -> i32;
    }

    #[allow(non_snake_case)]
    #[link(name = "dbghelp")]
    extern "system" {
        fn MiniDumpWriteDump(
            process: *mut c_void,
            process_id: u32,
            file: *mut c_void,
            dump_type: u32,
            exception_param: *const MinidumpExceptionInformation,
            user_stream_param: *mut c_void,
            callback_param: *mut c_void,
        ) -> i32;
    }

    static DUMP_DIR: OnceLock<PathBuf> = OnceLock::new();
    /// 已损坏的堆上其它线程也可能触发同一异常；只允许一个线程落 dump，避免递归/踩踏
    static FAILFAST_DUMPING: AtomicBool = AtomicBool::new(false);

    pub(super) fn install() {
        let dir = log_dir().join("minidumps");
        match std::fs::create_dir_all(&dir) {
            Ok(()) => {
                prune_old_dumps(&dir, KEEP_DUMPS);
                let _ = DUMP_DIR.set(dir.clone());
                unsafe {
                    let previous = SetUnhandledExceptionFilter(Some(unhandled_filter));
                    let veh = AddVectoredExceptionHandler(1, Some(vectored_filter));
                    super::write_line(
                        "NATIVE_HANDLER",
                        format_args!(
                            "installed prev={} veh={} dump_dir={}",
                            previous.is_some(),
                            !veh.is_null(),
                            dir.display()
                        ),
                    );
                }
            }
            Err(e) => super::write_line(
                "NATIVE_HANDLER",
                format_args!("install failed: 无法创建 minidump 目录: {}", e),
            ),
        }
    }

    /// 未处理异常过滤：记录异常码/地址并落 minidump，然后交还系统默认处理。
    unsafe extern "system" fn unhandled_filter(info: *mut ExceptionPointers) -> i32 {
        let mut code = 0u32;
        let mut flags = 0u32;
        let mut address = 0usize;
        let mut params = 0u32;
        let mut p0 = 0usize;
        let mut p1 = 0usize;
        if !info.is_null() {
            let record = (*info).exception_record;
            if !record.is_null() {
                code = (*record).exception_code;
                flags = (*record).exception_flags;
                address = (*record).exception_address as usize;
                params = (*record).number_parameters;
                if params >= 1 {
                    p0 = (*record).exception_information[0];
                }
                if params >= 2 {
                    p1 = (*record).exception_information[1];
                }
            }
        }

        // 故障现场的寄存器必须先落盘：dump 里的 context 是 dbghelp 写 dump 时
        // （本过滤器内部）取得的，2026-10-30 两次崩溃的 dump 都没留下真正的 Rax/Rdx。
        log_fault_context(info);

        // 0xC000001D 来自 Arc 计数溢出保护：Rax 指向被破坏的 ArcInner 头。
        if code == STATUS_ILLEGAL_INSTRUCTION {
            probe_arc_header(info);
        }
        let dump = write_minidump(info, "crash", dump_type_for(code));
        super::write_line(
            "NATIVE_CRASH",
            format_args!(
                "code=0x{:08X} flags=0x{:08X} addr=0x{:016X} params={} p0=0x{:X} p1=0x{:X} thread={} dump={}",
                code,
                flags,
                address,
                params,
                p0,
                p1,
                GetCurrentThreadId(),
                dump
            ),
        );

        EXCEPTION_CONTINUE_SEARCH
    }

    /// 0xC000001D 一律落全内存快照：Arc 头只能证明「已经坏了」，要找回是谁多 drop
    /// 了一次，必须能扫描整个堆里的持有者。
    pub(super) fn dump_type_for(code: u32) -> u32 {
        if code == STATUS_ILLEGAL_INSTRUCTION {
            MINIDUMP_WITH_THREAD_INFO | MINIDUMP_WITH_FULL_MEMORY
        } else {
            MINIDUMP_WITH_THREAD_INFO
        }
    }

    /// 用 ReadProcessMemory 读自身进程内存：地址不可读时返回 false 而不是触发访问违例。
    /// 崩溃现场的裸解引用会把取证通道本身打死，探针的所有读取都必须走这里。
    unsafe fn read_self(addr: usize, out: &mut [u8]) -> bool {
        if addr == 0 || out.is_empty() {
            return false;
        }
        let mut read = 0usize;
        ReadProcessMemory(
            GetCurrentProcess(),
            addr as *const c_void,
            out.as_mut_ptr() as *mut c_void,
            out.len(),
            &mut read,
        ) != 0
            && read == out.len()
    }

    unsafe fn read_qword(addr: usize) -> Option<u64> {
        let mut raw = [0u8; 8];
        if read_self(addr, &mut raw) {
            Some(u64::from_le_bytes(raw))
        } else {
            None
        }
    }

    fn ctx_qword(ctx: &[u8], offset: usize) -> u64 {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&ctx[offset..offset + 8]);
        u64::from_le_bytes(raw)
    }

    /// 读失败显示 "?"：探针不能把「读不到」和「值是 0」混为一谈。
    struct HexOrUnknown(Option<u64>);

    impl std::fmt::Display for HexOrUnknown {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self.0 {
                Some(v) => write!(f, "0x{:X}", v),
                None => f.write_str("?"),
            }
        }
    }

    /// 把内核在故障现场保存的 CONTEXT 复制出来。除 null 外不信任任何字段。
    unsafe fn fault_context(info: *mut ExceptionPointers) -> Option<[u8; CTX_RIP + 8]> {
        let ctx_addr = if info.is_null() {
            0
        } else {
            (*info).context_record as usize
        };
        let mut ctx = [0u8; CTX_RIP + 8];
        if read_self(ctx_addr, &mut ctx) {
            Some(ctx)
        } else {
            None
        }
    }

    /// NATIVE_CONTEXT：故障瞬间的通用寄存器。
    ///
    /// 不能拿 minidump 里的 context 代替：那是 dbghelp 在写 dump 时（本过滤器内部）
    /// 取得的现场——2026-10-30 两次 0xC000001D 的 dump 里 rip=0、rsi=线程号，
    /// 真正的 Rax（被破坏的 Arc 头地址）根本没留下。
    unsafe fn log_fault_context(info: *mut ExceptionPointers) {
        let Some(ctx) = fault_context(info) else {
            super::write_line("NATIVE_CONTEXT", format_args!("unreadable"));
            return;
        };
        super::write_line(
            "NATIVE_CONTEXT",
            format_args!(
                "flags=0x{:08X} rip=0x{:016X} rsp=0x{:016X} rbp=0x{:016X} rax=0x{:016X} rbx=0x{:016X} rcx=0x{:016X} rdx=0x{:016X} rsi=0x{:016X} rdi=0x{:016X} r8=0x{:016X} r9=0x{:016X} r10=0x{:016X} r11=0x{:016X} r12=0x{:016X} r13=0x{:016X} r14=0x{:016X} r15=0x{:016X}",
                ctx_qword(&ctx, CTX_CONTEXT_FLAGS) as u32,
                ctx_qword(&ctx, CTX_RIP),
                ctx_qword(&ctx, CTX_RSP),
                ctx_qword(&ctx, CTX_RBP),
                ctx_qword(&ctx, CTX_RAX),
                ctx_qword(&ctx, CTX_RBX),
                ctx_qword(&ctx, CTX_RCX),
                ctx_qword(&ctx, CTX_RDX),
                ctx_qword(&ctx, CTX_RSI),
                ctx_qword(&ctx, CTX_RDI),
                ctx_qword(&ctx, CTX_R8),
                ctx_qword(&ctx, CTX_R9),
                ctx_qword(&ctx, CTX_R10),
                ctx_qword(&ctx, CTX_R11),
                ctx_qword(&ctx, CTX_R12),
                ctx_qword(&ctx, CTX_R13),
                ctx_qword(&ctx, CTX_R14),
                ctx_qword(&ctx, CTX_R15),
            ),
        );
    }

    /// NATIVE_PROBE：0xC000001D 来自 Arc 的计数溢出保护（`lock incq (%rax); jle ud2`）。
    /// 走到 ud2 时 Rax 指向 ArcInner 头，[Rax] 已是自增后的强计数——只有它 <= 0
    /// 才会进这里。把头部前后各 16 字节一起读出来，用来区分三种成因：
    /// 「多一次 drop 掉成 -1」「分配已释放/复用」「头被堆写坏」。
    unsafe fn probe_arc_header(info: *mut ExceptionPointers) {
        let Some(ctx) = fault_context(info) else {
            super::write_line("NATIVE_PROBE", format_args!("unreadable ctx"));
            return;
        };
        let rax = ctx_qword(&ctx, CTX_RAX) as usize;
        if rax == 0 {
            super::write_line("NATIVE_PROBE", format_args!("rax=0"));
            return;
        }
        // ArcInner { strong, weak, data }；strong 在 rax、weak 在 rax+8，
        // rax-16 起是 Windows 堆块头/前一个块的尾部，可用于判断是否已释放。
        let base = rax.wrapping_sub(16);
        let mut words = [None; 8];
        for (i, word) in words.iter_mut().enumerate() {
            *word = read_qword(base.wrapping_add(i * 8));
        }
        super::write_line(
            "NATIVE_PROBE",
            format_args!(
                "arc=0x{:X} pre=[{} {}] strong={} weak={} data=[{} {} {} {}]",
                rax,
                HexOrUnknown(words[0]),
                HexOrUnknown(words[1]),
                HexOrUnknown(words[2]),
                HexOrUnknown(words[3]),
                HexOrUnknown(words[4]),
                HexOrUnknown(words[5]),
                HexOrUnknown(words[6]),
                HexOrUnknown(words[7]),
            ),
        );
    }

    /// 向量化异常过滤：捕获未处理异常过滤器看不到的 fail-fast。
    ///
    /// 0xC0000374（堆损坏）由系统在任意一次堆操作中检测并直接 fail-fast，
    /// 既不通知 SetUnhandledExceptionFilter 也不一定进 WER；2026-10-26 的闪退
    /// 正是这条路径（看门狗只记到退出码，没有 dump）。这里拿到异常后落全内存
    /// dump——堆损坏的根因往往在几百毫秒之前，完整堆快照是唯一可回溯的现场。
    unsafe extern "system" fn vectored_filter(info: *mut ExceptionPointers) -> i32 {
        if info.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let record = (*info).exception_record;
        if record.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let code = (*record).exception_code;
        // 栈耗尽：这里线程已经没有可用栈，任何堆分配/加锁都可能二次崩溃。
        // 只用 raw 通道（定长栈缓冲 + WriteFile）落一行，再交还后续处理器
        // （Rust 的栈溢出处理器或 UEF 会尝试落 dump）。
        if code == STATUS_STACK_OVERFLOW {
            let mut rsp = 0u64;
            let mut rip = 0u64;
            if let Some(ctx) = fault_context(info) {
                rsp = ctx_qword(&ctx, CTX_RSP);
                rip = ctx_qword(&ctx, CTX_RIP);
            }
            crate::rawlog::line(
                "NATIVE_STACK_OVERFLOW",
                format_args!(
                    "thread={} rsp=0x{:016X} rip=0x{:016X}",
                    GetCurrentThreadId(),
                    rsp,
                    rip
                ),
            );
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if !FAILFAST_CODES.contains(&code) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // 堆已损坏时别的线程可能同时踩中；只让第一个线程落 dump，其余直接放行
        if FAILFAST_DUMPING.swap(true, Ordering::AcqRel) {
            return EXCEPTION_CONTINUE_SEARCH;
        }

        let address = (*record).exception_address as usize;
        let thread = GetCurrentThreadId();
        // 先写一条再落 dump：完整快照可能耗时数秒，且可能因磁盘/提交空间不足失败
        super::write_line(
            "NATIVE_FAILFAST",
            format_args!(
                "hit code=0x{:08X} addr=0x{:016X} thread={}",
                code, address, thread
            ),
        );
        let dump = write_minidump(
            info,
            "failfast",
            MINIDUMP_WITH_THREAD_INFO
                | MINIDUMP_WITH_FULL_MEMORY
                | MINIDUMP_WITH_HANDLE_DATA
                | MINIDUMP_WITH_UNLOADED_MODULES,
        );
        super::write_line(
            "NATIVE_FAILFAST",
            format_args!(
                "code=0x{:08X} addr=0x{:016X} thread={} dump={}",
                code, address, thread, dump
            ),
        );

        EXCEPTION_CONTINUE_SEARCH
    }

    /// 在崩溃现场落 dump。失败时返回简短的失败标记而非路径，不 panic、不重试。
    fn write_minidump(info: *mut ExceptionPointers, kind: &str, dump_type: u32) -> String {
        let Some(dir) = DUMP_DIR.get() else {
            return "(no-dump-dir)".to_string();
        };
        let path = dir.join(format!(
            "{}-{}-{}.dmp",
            kind,
            chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ"),
            std::process::id()
        ));
        let file = match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
        {
            Ok(f) => f,
            Err(_) => return "(dump-open-failed)".to_string(),
        };

        let exception_info = MinidumpExceptionInformation {
            thread_id: unsafe { GetCurrentThreadId() },
            exception_pointers: info,
            client_pointers: 0,
        };
        let exception_param = if info.is_null() {
            std::ptr::null()
        } else {
            &exception_info
        };
        let ok = unsafe {
            MiniDumpWriteDump(
                GetCurrentProcess(),
                std::process::id(),
                file.as_raw_handle(),
                dump_type,
                exception_param,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        drop(file);
        if ok == 0 {
            let _ = std::fs::remove_file(&path);
            return "(dump-write-failed)".to_string();
        }
        path.display().to_string()
    }

    /// 单测入口：合成一次 fail-fast 异常，走与真实 VEH 完全相同的处理路径。
    #[cfg(test)]
    pub(super) fn simulate_failfast(code: u32) {
        let mut record = ExceptionRecord {
            exception_code: code,
            exception_flags: 1,
            exception_record: std::ptr::null_mut(),
            exception_address: 0x1000usize as *mut c_void,
            number_parameters: 0,
            exception_information: [0usize; 15],
        };
        let mut info = ExceptionPointers {
            exception_record: &mut record,
            context_record: std::ptr::null_mut(),
        };
        unsafe {
            vectored_filter(&mut info);
        }
    }

    /// 单测入口：用伪造的 CONTEXT 走一遍故障现场探针（不触发真实崩溃、不写 dump）。
    /// rax 应指向一块 `[strong, weak, data…]` 布局的内存。
    #[cfg(test)]
    pub(super) fn simulate_illegal_instruction(rax: usize) {
        let mut ctx = [0u8; CTX_RIP + 8];
        ctx[CTX_CONTEXT_FLAGS..CTX_CONTEXT_FLAGS + 8]
            .copy_from_slice(&0x0010_005fu64.to_le_bytes());
        ctx[CTX_RAX..CTX_RAX + 8].copy_from_slice(&(rax as u64).to_le_bytes());
        ctx[CTX_RIP..CTX_RIP + 8].copy_from_slice(&0xdead_beefu64.to_le_bytes());
        let mut record = ExceptionRecord {
            exception_code: STATUS_ILLEGAL_INSTRUCTION,
            exception_flags: 1,
            exception_record: std::ptr::null_mut(),
            exception_address: 0x1000usize as *mut c_void,
            number_parameters: 0,
            exception_information: [0usize; 15],
        };
        let mut info = ExceptionPointers {
            exception_record: &mut record,
            context_record: ctx.as_mut_ptr() as *mut c_void,
        };
        unsafe {
            log_fault_context(&mut info);
            probe_arc_header(&mut info);
        }
    }

    /// 启动时清理旧 dump，只保留最近 `keep` 份（按修改时间倒序）。
    fn prune_old_dumps(dir: &Path, keep: usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut dumps: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "dmp"))
            .filter_map(|e| {
                let modified = e.metadata().ok()?.modified().ok()?;
                Some((modified, e.path()))
            })
            .collect();
        if dumps.len() <= keep {
            return;
        }
        dumps.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, path) in dumps.into_iter().skip(keep) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 安装 Windows 原生崩溃捕获（其他平台为空实现）。
pub fn install_native_crash_handler() {
    #[cfg(target_os = "windows")]
    native_crash::install();
}

/// Windows 进程内存计数（psapi.h 的 PROCESS_MEMORY_COUNTERS 前缀）。
/// 用 K32GetProcessMemoryInfo（kernel32 转发）而不是链接 psapi，避免额外导入库。
#[cfg(target_os = "windows")]
#[derive(Default)]
#[repr(C)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut std::ffi::c_void;
    fn K32GetProcessMemoryInfo(
        process: *mut std::ffi::c_void,
        counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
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
            // 进程自身占用：私有提交（pagefile_usage）与工作集，用于识别长期运行时的
            // 内存增长——堆损坏往往发生在持续膨胀的堆上，系统级水位看不出是谁在涨。
            let mut proc = ProcessMemoryCounters {
                cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
                ..Default::default()
            };
            let proc_ok = unsafe {
                K32GetProcessMemoryInfo(
                    GetCurrentProcess(),
                    &mut proc,
                    std::mem::size_of::<ProcessMemoryCounters>() as u32,
                )
            } != 0;
            // alloc_live_mb 是分配器自身记账的 Rust 堆活跃字节（见 alloc_guard.rs），
            // 可与 priv_mb 对照：差距大说明内存不在 Rust 堆上（WebView2/GPU/映射文件）。
            let (alloc_live, alloc_peak) = (
                crate::alloc_guard::live_bytes() as u64 / MB,
                crate::alloc_guard::peak_bytes() as u64 / MB,
            );
            let commit_avail_mb = status.ullAvailPageFile / MB;
            let priv_mb = if proc_ok {
                proc.pagefile_usage as u64 / MB
            } else {
                0
            };
            write_line(
                "HEARTBEAT",
                format_args!(
                    "up={}s commit_avail_mb={} commit_total_mb={} phys_avail_mb={} priv_mb={} ws_mb={} alloc_live_mb={} alloc_peak_mb={} reserve_armed={}",
                    uptime.as_secs(),
                    commit_avail_mb,
                    status.ullTotalPageFile / MB,
                    status.ullAvailPhys / MB,
                    priv_mb,
                    if proc_ok { proc.working_set_size as u64 / MB } else { 0 },
                    alloc_live,
                    alloc_peak,
                    crate::alloc_guard::reserve_armed(),
                ),
            );
            // 低水位边沿：这是下一次分配失败的前兆，记下当时谁在占内存
            let low = commit_avail_mb < crate::alloc_guard::PRESSURE_COMMIT_AVAIL_MB;
            if low && !MEMORY_PRESSURE.swap(true, Ordering::AcqRel) {
                write_line(
                    "MEMORY_PRESSURE",
                    format_args!(
                        "commit_avail_mb={} priv_mb={} alloc_live_mb={} reserve_armed={}",
                        commit_avail_mb,
                        priv_mb,
                        alloc_live,
                        crate::alloc_guard::reserve_armed()
                    ),
                );
            } else if !low && MEMORY_PRESSURE.swap(false, Ordering::AcqRel) {
                write_line(
                    "MEMORY_RECOVERED",
                    format_args!("commit_avail_mb={}", commit_avail_mb),
                );
            }
            // 水位健康且预留已被救援用掉 → 重新武装，保证下一次仍有余量可放
            if commit_avail_mb >= crate::alloc_guard::REARM_COMMIT_AVAIL_MB
                && !crate::alloc_guard::reserve_armed()
            {
                crate::alloc_guard::arm_reserve();
            }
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
        // init() 会把 raw 通道指向本用例的临时目录；与 alloc_guard 的单测串行
        let _serial = crate::rawlog::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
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

        // 原生崩溃捕获安装路径：Windows 上应成功装过滤器并留下 NATIVE_HANDLER 标记
        #[cfg(target_os = "windows")]
        {
            install_native_crash_handler();
            let content = std::fs::read_to_string(path()).expect("crash.log 应存在");
            assert!(
                content.contains("NATIVE_HANDLER installed prev="),
                "实际内容: {content}"
            );
            assert!(
                content.contains("veh=true"),
                "VEH 应安装成功（fail-fast 只能靠它捕获），实际内容: {content}"
            );

            // 合成 0xC0000374 走一遍真实处理器：必须留下 NATIVE_FAILFAST 且写出 dump
            native_crash::simulate_failfast(0xC000_0374);
            let content = std::fs::read_to_string(path()).expect("crash.log 应存在");
            assert!(
                content.contains("NATIVE_FAILFAST hit code=0xC0000374"),
                "实际内容: {content}"
            );
            let dumps: Vec<_> = std::fs::read_dir(dir.join("minidumps"))
                .expect("minidumps 目录应存在")
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|ext| ext == "dmp"))
                .collect();
            assert_eq!(dumps.len(), 1, "应恰好写出一个 fail-fast dump");
            assert!(
                dumps[0].metadata().expect("dump 应可读").len() > 0,
                "dump 不应为空"
            );

            // 0xC000001D 必须落全内存 dump（否则事后无法扫描 Arc 的持有者）
            assert_eq!(native_crash::dump_type_for(0xC000_001D), 0x1002);
            assert_eq!(native_crash::dump_type_for(0xC000_0374), 0x1000);

            // 合成 0xC000001D：故障现场探针必须原样读出 CONTEXT 与 Arc 头
            let mut arc = Box::new([0u64; 4]);
            arc[0] = 0; // 自增后的强计数：<=0 才会走到 ud2
            arc[1] = 2; // 弱计数
            arc[2] = 0x1234;
            arc[3] = 0x5678;
            let arc_ptr = arc.as_ptr() as usize;
            native_crash::simulate_illegal_instruction(arc_ptr);
            let content = std::fs::read_to_string(path()).expect("crash.log 应存在");
            assert!(
                content.contains("NATIVE_CONTEXT flags=0x0010005F"),
                "实际内容: {content}"
            );
            assert!(
                content.contains("rip=0x00000000DEADBEEF"),
                "探针必须记录故障瞬间的 RIP，实际内容: {content}"
            );
            assert!(
                content.contains(&format!("NATIVE_PROBE arc=0x{arc_ptr:X} ")),
                "实际内容: {content}"
            );
            assert!(
                content.contains("strong=0x0 weak=0x2 data=[0x1234 0x5678"),
                "Arc 头读错，实际内容: {content}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
        std::env::remove_var(ENV_DIR);
    }
}
