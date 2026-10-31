// =============================================================================
// 无堆分配的取证落盘（rawlog）
// =============================================================================
// 为什么不能复用 crash_log::write_line：
// - 它走 `format_args!` + `File` + `Mutex`，**会分配**。分配失败（ALLOC_FAIL）
//   与栈耗尽（0xC00000FD）这两种死法恰恰发生在分配器/栈已经不可用的时刻，
//   在 hook 里再分配会立刻二次崩溃，取证通道把自己写死。
// - 更关键：2026-10-31 的 0xC0000409 是 `__fastfail`（int 0x29），实测
//   SetUnhandledExceptionFilter / AddVectoredExceptionHandler /
//   AddVectoredContinueHandler 全部收不到（详见 crash_log.rs 注释），
//   只会在分配失败的现场还留得住证据。
//
// 约束：本模块的 line() 只做三件事——栈上定长缓冲格式化、CreateFileW 追加、
// WriteFile 落盘，全程不调用全局分配器。
// =============================================================================

use std::fmt::{self, Write as FmtWrite};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// crash.log 的 UTF-16 路径：init 时算一次，之后每次写都重新打开，
/// 这样 crash.log 被轮转成 .old 后新行仍然落在当前文件里。
/// 用 RwLock 而不是 OnceLock：单测要在同一进程里指向不同临时目录。
static PATH_UTF16: RwLock<Vec<u16>> = RwLock::new(Vec::new());
/// 重入保护：格式化过程若意外触发分配，不让它递归回来
static RAW_RECORDING: AtomicBool = AtomicBool::new(false);

/// 单行上限：12 个返回地址 + 内存水位足够，超出部分直接截断（绝不扩容）
const LINE_CAPACITY: usize = 1024;

/// 单测串行锁：PATH_UTF16 是进程级全局，而 cargo test 默认多线程并行，
/// 多个用例各自 init 到不同临时目录会互相覆盖，导致断言读到别人的文件。
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::c_void;

    pub const FILE_APPEND_DATA: u32 = 0x0000_0004;
    pub const FILE_SHARE_READ: u32 = 0x0000_0001;
    pub const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    pub const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    pub const OPEN_ALWAYS: u32 = 4;
    pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    pub const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;

    #[allow(non_snake_case)]
    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *mut c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: *mut c_void,
        ) -> *mut c_void;
        pub fn WriteFile(
            file: *mut c_void,
            buffer: *const u8,
            bytes_to_write: u32,
            bytes_written: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        pub fn CloseHandle(object: *mut c_void) -> i32;
    }
}

/// 定长栈缓冲：实现 fmt::Write 后 `write!` 直接往里写，不产生堆分配
struct FixedBuf<'a> {
    buf: &'a mut [u8],
    len: usize,
    truncated: bool,
}

impl<'a> FixedBuf<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self {
            buf,
            len: 0,
            truncated: false,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl fmt::Write for FixedBuf<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let room = self.buf.len().saturating_sub(self.len);
        if bytes.len() > room {
            self.buf[self.len..].copy_from_slice(&bytes[..room]);
            self.len = self.buf.len();
            self.truncated = true;
            return Ok(());
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

/// 初始化 raw 通道。必须在 crash.log 正常打开之后调用；失败时静默降级。
#[cfg(target_os = "windows")]
pub fn init(path: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    *PATH_UTF16.write().unwrap_or_else(PoisonError::into_inner) = wide;
}

#[cfg(not(target_os = "windows"))]
pub fn init(_path: &std::path::Path) {}

/// 写一行：`[<UTC ISO8601>] pid=<pid> <tag> <detail>`，与 crash.log 其余行同格式。
/// 未 init / 正在写 / 非 Windows 时静默丢弃。
pub fn line(tag: &str, detail: fmt::Arguments<'_>) {
    if RAW_RECORDING.swap(true, Ordering::AcqRel) {
        return;
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            RAW_RECORDING.store(false, Ordering::Release);
        }
    }
    let _reset = Reset;

    let Some(path) = PATH_UTF16.try_read().ok() else {
        return;
    };
    if path.is_empty() {
        return;
    }

    let mut buf = [0u8; LINE_CAPACITY];
    let mut out = FixedBuf::new(&mut buf);
    let _ = out.write_str("[");
    write_utc_now(&mut out);
    let _ = write!(out, "] pid={} {} ", std::process::id(), tag);
    let _ = fmt::write(&mut out, detail);
    let _ = out.write_str("\n");

    write_all(&path, out.as_bytes());
}

#[cfg(target_os = "windows")]
fn write_all(path: &[u16], bytes: &[u8]) {
    use std::ptr;

    // SAFETY: path 已在 init 时补齐 NUL；句柄只在本函数内使用且成对 CloseHandle。
    unsafe {
        let handle = win::CreateFileW(
            path.as_ptr(),
            win::FILE_APPEND_DATA,
            win::FILE_SHARE_READ | win::FILE_SHARE_WRITE | win::FILE_SHARE_DELETE,
            ptr::null_mut(),
            win::OPEN_ALWAYS,
            win::FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        );
        if handle == win::INVALID_HANDLE_VALUE {
            return;
        }
        let mut written = 0u32;
        win::WriteFile(
            handle,
            bytes.as_ptr(),
            bytes.len() as u32,
            &mut written,
            ptr::null_mut(),
        );
        win::CloseHandle(handle);
    }
}

#[cfg(not(target_os = "windows"))]
fn write_all(_path: &[u16], _bytes: &[u8]) {}

fn write_utc_now(out: &mut FixedBuf<'_>) {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    write_utc(out, dur.as_secs(), dur.subsec_millis());
}

/// 手写 UTC 时间（不依赖 chrono 的格式化器，避免任何潜在分配）。
fn write_utc(out: &mut FixedBuf<'_>, secs: u64, millis: u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let _ = write!(
        out,
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem / 60) % 60,
        rem % 60,
        millis
    );
}

/// 公历转换（Howard Hinnant 的 civil_from_days），处理 1970 年前后的日期
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_utc_instants() {
        // 2026-10-31T06:11:36.057Z = 1793427096 s
        let mut buf = [0u8; 64];
        let mut out = FixedBuf::new(&mut buf);
        write_utc(&mut out, 1_793_427_096, 57);
        assert_eq!(out.as_bytes(), b"2026-10-31T06:11:36.057Z");

        // 2000-01-01T00:00:00.000Z = 946684800 s
        let mut buf = [0u8; 64];
        let mut out = FixedBuf::new(&mut buf);
        write_utc(&mut out, 946_684_800, 0);
        assert_eq!(out.as_bytes(), b"2000-01-01T00:00:00.000Z");
    }

    #[test]
    fn fixed_buffer_truncates_instead_of_growing() {
        let mut buf = [0u8; 8];
        let mut out = FixedBuf::new(&mut buf);
        let _ = out.write_str("0123456789abcdef");
        assert_eq!(out.as_bytes(), b"01234567");
        assert!(out.truncated);
    }
}
