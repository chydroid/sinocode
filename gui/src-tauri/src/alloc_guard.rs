// =============================================================================
// 分配器级取证（GuardedAlloc）
// =============================================================================
// 2026-10-31 的闪退是 0xC0000409（`__fastfail`），看门狗只拿到退出码：
//   SetUnhandledExceptionFilter / AddVectoredExceptionHandler /
//   AddVectoredContinueHandler 都收不到这个异常（独立进程实测，见 crash_log.rs），
//   WER 在本机也没有任何 sinocode 记录（LocalDumps 需要 HKLM 管理员权限）。
// 也就是说：进程内唯一还能在「进程消失前」拿到信息的层，就是分配器本身。
//
// 这里包一层 System 分配器，记录三件在 fast-fail 现场仍然成立的事实：
// 1. ALLOC_FAIL：某次分配返回 null（Rust 随后调用 handle_alloc_error → abort）。
//    记下请求大小/对齐/线程/系统提交余量/返回值地址链，足以区分
//    「系统内存耗尽」与「某个功能申请了荒谬的大小」。
// 2. ALLOC_DOUBLE_FREE：同一地址被 dealloc 两次。本应用历史上的 0xC000001D
//    就是 Arc 计数被多减一次（use-after-free / 重复 drop），这种错误落到堆上
//    就是堆损坏 → 系统 fail-fast → 0xC0000409。在堆真的坏掉之前先把它记下来。
// 3. ALLOC_BIG：单次 ≥256MB 的分配（有上报上限），用来抓「心跳里 priv 突然
//    从 17MB 跳到 149MB」这类暴涨的来源。
//
// 除了取证，这一层还负责「内存耗尽不闪退」：
// - 启动时用 VirtualAlloc(MEM_COMMIT|MEM_RESERVE) 预占一段紧急预留（EMERGENCY_BYTES）。
//   它平时是死的（只是占着提交额度），一旦某次分配失败就整段 VirtualFree 释放，
//   立刻给系统腾出可提交空间——系统提交额度耗尽时，正是这一下让重试有机会成功。
// - 释放预留后按指数退避重试（ALLOC_RESCUE → ALLOC_RECOVERED）。内存压力往往是
//   瞬时的：2026-10-31 现场 194MB → 4.9GB 的波动在 30 秒内就出现过，重试窗口覆盖它。
// - 重试预算耗尽才记 ALLOC_FATAL 并返回 null（Rust 随后 abort）。用户态进程无法在
//   整机提交额度持续性归零时保证成功，这是最后的兜底而不是无解的死路。
// - 心跳发现水位健康时会重新 arm（见 crash_log::heartbeat），预留不是一次性的。
//
// 约束：上报走 rawlog（不分配、不加锁）。本模块自身绝不能再触发分配。
// =============================================================================

use crate::rawlog;
use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// 单次分配超过该阈值就记一条 ALLOC_BIG
const BIG_ALLOC_BYTES: usize = 256 * 1024 * 1024;
/// ALLOC_BIG 每进程最多记这么多条，避免刷爆日志
const BIG_REPORTS: usize = 64;
/// ALLOC_DOUBLE_FREE 每进程最多记这么多条
const DOUBLE_FREE_REPORTS: usize = 32;
/// 最近释放地址表容量（无锁、定长；碰撞只丢检测，不误报）
const FREED_SLOTS: usize = 4096;
/// 需要保留的返回地址个数
const BACKTRACE_FRAMES: usize = 12;
/// 紧急预留：分配失败时一次性释放，换取一次重试机会
const EMERGENCY_BYTES: usize = 64 * MB;
/// 预留一旦释放，心跳在水位恢复后重新 arm 的阈值
pub const REARM_COMMIT_AVAIL_MB: u64 = 2048;
/// 低于该剩余提交量时心跳记 MEMORY_PRESSURE
pub const PRESSURE_COMMIT_AVAIL_MB: u64 = 512;

const MB: usize = 1024 * 1024;

/// 分配失败后的重试节奏：20ms 起、翻倍到 500ms 封顶，共 120 次（约 58 秒）。
/// 2026-10-31 现场实测提交余量在 30 秒内从 194MB 回到 4.9GB，这个窗口覆盖
/// 已经出现过的瞬时耗尽；预算耗尽仍失败说明整机确实分不出来，才记 ALLOC_FATAL。
const RESCUE_POLICY: RetryPolicy = RetryPolicy {
    attempts: 120,
    initial: Duration::from_millis(20),
    max: Duration::from_millis(500),
};

pub struct GuardedAlloc;

/// Rust 堆上的活跃字节数与峰值（心跳里一并落盘）
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
static BIG_COUNT: AtomicUsize = AtomicUsize::new(0);
static DOUBLE_FREE_COUNT: AtomicUsize = AtomicUsize::new(0);
/// 上报期间的重入保护：上报路径若意外分配，直接丢弃而不是递归
static IN_REPORT: AtomicBool = AtomicBool::new(false);
/// 已释放地址表：alloc 清零、dealloc 置位；dealloc 时命中同址即为重复释放
static FREED: [AtomicUsize; FREED_SLOTS] = [const { AtomicUsize::new(0) }; FREED_SLOTS];
/// 紧急预留地址（0 = 未武装）。swapless 释放：CAS 到 0 的线程负责 VirtualFree，
/// 多线程同时失败时只有一个线程能拿到这段内存，不会重复释放。
static EMERGENCY: AtomicUsize = AtomicUsize::new(0);
/// 当前这段预留的字节数（只用于记账/日志；MEM_RELEASE 本身忽略 size）
static EMERGENCY_LEN: AtomicUsize = AtomicUsize::new(0);

pub fn live_bytes() -> usize {
    LIVE_BYTES.load(Ordering::Relaxed)
}

pub fn peak_bytes() -> usize {
    PEAK_BYTES.load(Ordering::Relaxed)
}

#[inline]
fn freed_slot(ptr: usize) -> &'static AtomicUsize {
    let h = ((ptr >> 4) ^ (ptr >> 20)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52;
    &FREED[h as usize % FREED_SLOTS]
}

#[inline]
fn current_tid() -> u32 {
    #[cfg(target_os = "windows")]
    {
        #[allow(non_snake_case)]
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentThreadId() -> u32;
        }
        unsafe { GetCurrentThreadId() }
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

fn commit_avail_mb() -> u64 {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
            return status.ullAvailPageFile / MB as u64;
        }
    }
    0
}

#[cfg(target_os = "windows")]
mod vm {
    use std::ffi::c_void;

    pub const MEM_COMMIT: u32 = 0x0000_1000;
    pub const MEM_RESERVE: u32 = 0x0000_2000;
    pub const MEM_RELEASE: u32 = 0x0000_8000;
    pub const PAGE_READWRITE: u32 = 0x04;

    #[allow(non_snake_case)]
    #[link(name = "kernel32")]
    extern "system" {
        pub fn VirtualAlloc(
            address: *mut c_void,
            size: usize,
            allocation_type: u32,
            protect: u32,
        ) -> *mut c_void;
        pub fn VirtualFree(address: *mut c_void, size: usize, free_type: u32) -> i32;
    }
}

/// 预留并提交（拿到的是可写的真实内存，而不是只占地址空间的 reserve）。
/// 返回 0 表示失败——预留不可用不应影响启动。
#[cfg(target_os = "windows")]
fn reserve_pages(bytes: usize) -> usize {
    let p = unsafe {
        vm::VirtualAlloc(
            std::ptr::null_mut(),
            bytes,
            vm::MEM_COMMIT | vm::MEM_RESERVE,
            vm::PAGE_READWRITE,
        )
    };
    if p.is_null() {
        return 0;
    }
    // 逐页触碰一遍：确认每个页都真的落地（延迟映射的页在真正写入时才可能失败），
    // 否则预留只是账面上的数字，救援时释放不出内存。
    let mut off = 0usize;
    while off < bytes {
        unsafe { std::ptr::write_volatile((p as *mut u8).add(off), 0u8) };
        off += 4096;
    }
    p as usize
}

#[cfg(not(target_os = "windows"))]
fn reserve_pages(_bytes: usize) -> usize {
    0
}

/// MEM_RELEASE 要求 size=0：VirtualFree 按预留时的整段释放
#[cfg(target_os = "windows")]
fn free_pages(p: usize, _bytes: usize) {
    unsafe {
        vm::VirtualFree(p as *mut std::ffi::c_void, 0, vm::MEM_RELEASE);
    }
}

#[cfg(not(target_os = "windows"))]
fn free_pages(_p: usize, _bytes: usize) {}

/// 武装紧急预留。启动时调用一次；释放后由心跳在水位健康时再调用。
/// 已武装时直接返回 true（重复调用不会泄漏第二段预留）。
pub fn arm_reserve() {
    let _ = arm_reserve_bytes(EMERGENCY_BYTES);
}

fn arm_reserve_bytes(bytes: usize) -> bool {
    if EMERGENCY.load(Ordering::Acquire) != 0 {
        return true;
    }
    let p = reserve_pages(bytes);
    if p == 0 {
        rawlog::line(
            "ALLOC_RESERVE",
            format_args!(
                "arm_failed_mb={} commit_avail_mb={}",
                bytes / MB,
                commit_avail_mb()
            ),
        );
        return false;
    }
    // 先写长度再挂地址：释放方只要 swap 到非 0 地址，长度就已经就位
    EMERGENCY_LEN.store(bytes, Ordering::Release);
    if EMERGENCY
        .compare_exchange(0, p, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        // 另一线程抢先武装：把自己这段还回去，不叠加占用
        free_pages(p, bytes);
        return true;
    }
    rawlog::line(
        "ALLOC_RESERVE",
        format_args!(
            "armed_mb={} addr=0x{:X} commit_avail_mb={}",
            bytes / MB,
            p,
            commit_avail_mb()
        ),
    );
    true
}

/// 尚未释放的预留是否还在（心跳据此决定要不要重新武装）
pub fn reserve_armed() -> bool {
    EMERGENCY.load(Ordering::Acquire) != 0
}

/// 释放紧急预留，返回释放的 MB（0 = 本来就没武装）。只有抢到地址的线程会释放。
fn release_reserve() -> usize {
    let p = EMERGENCY.swap(0, Ordering::AcqRel);
    if p == 0 {
        return 0;
    }
    let bytes = EMERGENCY_LEN.swap(0, Ordering::AcqRel);
    free_pages(p, bytes);
    bytes / MB
}

/// 重试节奏（单测用小预算，线上用 RESCUE_POLICY）
#[derive(Clone, Copy)]
struct RetryPolicy {
    attempts: u32,
    initial: Duration,
    max: Duration,
}

/// 分配失败后的抢救：先放掉紧急预留，再按指数退避重试到预算用完。
/// `attempt` 每次都必须是同一个分配请求（同一 layout / 同一 realloc）。
fn allocate_with_rescue(mut attempt: impl FnMut() -> *mut u8, policy: &RetryPolicy) -> *mut u8 {
    let freed_mb = release_reserve();
    rawlog::line(
        "ALLOC_RESCUE",
        format_args!(
            "freed_mb={} attempts={} commit_avail_mb={}",
            freed_mb,
            policy.attempts,
            commit_avail_mb()
        ),
    );

    let mut delay = policy.initial;
    let mut waited = Duration::ZERO;
    for i in 0..policy.attempts {
        if i > 0 {
            std::thread::sleep(delay);
            waited += delay;
            delay = (delay * 2).min(policy.max);
        }
        let ptr = attempt();
        if !ptr.is_null() {
            rawlog::line(
                "ALLOC_RECOVERED",
                format_args!(
                    "tries={} waited_ms={} commit_avail_mb={} live_mb={} peak_mb={}",
                    i + 1,
                    waited.as_millis(),
                    commit_avail_mb(),
                    LIVE_BYTES.load(Ordering::Relaxed) / MB,
                    PEAK_BYTES.load(Ordering::Relaxed) / MB
                ),
            );
            return ptr;
        }
    }

    // 预算耗尽：返回 null 后 Rust 会 abort，这是真正的最后兜底
    rawlog::line(
        "ALLOC_FATAL",
        format_args!(
            "tries={} waited_ms={} commit_avail_mb={} live_mb={} peak_mb={}",
            policy.attempts,
            waited.as_millis(),
            commit_avail_mb(),
            LIVE_BYTES.load(Ordering::Relaxed) / MB,
            PEAK_BYTES.load(Ordering::Relaxed) / MB
        ),
    );
    std::ptr::null_mut()
}

/// 返回地址链，供事后用同版本带符号构建反查（release 的 strip 不改代码布局）
struct HexList<'a>(&'a [usize]);

impl fmt::Display for HexList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, addr) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            write!(f, "{:X}", addr)?;
        }
        Ok(())
    }
}

fn exe_base() -> usize {
    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;
        #[allow(non_snake_case)]
        #[link(name = "kernel32")]
        extern "system" {
            fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        }
        unsafe { GetModuleHandleW(std::ptr::null()) as usize }
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

fn capture_frames(skip: u32) -> ([usize; BACKTRACE_FRAMES], usize) {
    let mut frames = [0usize; BACKTRACE_FRAMES];
    #[cfg(target_os = "windows")]
    let count = {
        use std::ffi::c_void;
        // 用 ntdll 的 RtlCaptureStackBackTrace：MinGW 的 libkernel32.a 没有
        // CaptureStackBackTrace 这个转发符号（release 链接会直接报 undefined
        // reference），ntdll 的原始导出则一直存在。
        #[allow(non_snake_case)]
        #[link(name = "ntdll")]
        extern "system" {
            fn RtlCaptureStackBackTrace(
                frames_to_skip: u32,
                frames_to_capture: u32,
                back_trace: *mut *mut c_void,
                back_trace_hash: *mut u32,
            ) -> u16;
        }
        let mut hash = 0u32;
        unsafe {
            RtlCaptureStackBackTrace(
                skip,
                BACKTRACE_FRAMES as u32,
                frames.as_mut_ptr() as *mut *mut c_void,
                &mut hash,
            ) as usize
        }
    };
    #[cfg(not(target_os = "windows"))]
    let count = 0usize;
    (frames, count)
}

fn with_report<F: FnOnce()>(f: F) {
    if IN_REPORT.swap(true, Ordering::AcqRel) {
        return;
    }
    f();
    IN_REPORT.store(false, Ordering::Release);
}

fn report_alloc_fail(size: usize, align: usize) {
    with_report(|| {
        let (frames, count) = capture_frames(2);
        rawlog::line(
            "ALLOC_FAIL",
            format_args!(
                "size={} size_mb={} align={} tid={} commit_avail_mb={} live_mb={} peak_mb={} base=0x{:X} rets={}",
                size,
                size / MB,
                align,
                current_tid(),
                commit_avail_mb(),
                LIVE_BYTES.load(Ordering::Relaxed) / MB,
                PEAK_BYTES.load(Ordering::Relaxed) / MB,
                exe_base(),
                HexList(&frames[..count])
            ),
        );
    });
}

fn report_big(size: usize) {
    let n = BIG_COUNT.fetch_add(1, Ordering::Relaxed);
    if n >= BIG_REPORTS {
        return;
    }
    with_report(|| {
        let (frames, count) = capture_frames(2);
        rawlog::line(
            "ALLOC_BIG",
            format_args!(
                "size={} size_mb={} tid={} live_mb={} peak_mb={} commit_avail_mb={} base=0x{:X} rets={}",
                size,
                size / MB,
                current_tid(),
                LIVE_BYTES.load(Ordering::Relaxed) / MB,
                PEAK_BYTES.load(Ordering::Relaxed) / MB,
                commit_avail_mb(),
                exe_base(),
                HexList(&frames[..count])
            ),
        );
    });
}

fn report_double_free(ptr: usize, size: usize) {
    let n = DOUBLE_FREE_COUNT.fetch_add(1, Ordering::Relaxed);
    if n >= DOUBLE_FREE_REPORTS {
        return;
    }
    with_report(|| {
        let (frames, count) = capture_frames(2);
        rawlog::line(
            "ALLOC_DOUBLE_FREE",
            format_args!(
                "addr=0x{:X} size={} tid={} live_mb={} base=0x{:X} rets={}",
                ptr,
                size,
                current_tid(),
                LIVE_BYTES.load(Ordering::Relaxed) / MB,
                exe_base(),
                HexList(&frames[..count])
            ),
        );
    });
}

#[inline]
fn note_alloc(ptr: usize, size: usize) {
    // 地址已在本轮被分配：清掉「已释放」标记，避免合法复用被误判成重复释放
    freed_slot(ptr).store(0, Ordering::Relaxed);
    let live = LIVE_BYTES.fetch_add(size, Ordering::Relaxed) + size;
    PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
    if size >= BIG_ALLOC_BYTES {
        report_big(size);
    }
}

#[inline]
fn note_dealloc(ptr: usize, size: usize) {
    if ptr == 0 {
        return;
    }
    let previous = freed_slot(ptr).swap(ptr, Ordering::Relaxed);
    let _ = LIVE_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |live| {
        Some(live.saturating_sub(size))
    });
    if previous == ptr {
        report_double_free(ptr, size);
    }
}

#[inline]
fn note_alloc_fail(size: usize, align: usize) {
    report_alloc_fail(size, align);
}

// SAFETY: 所有方法都只是转发给 System 分配器，不改变任何分配语义；
// 额外的记账全部是定长静态数据 + 无分配上报。
unsafe impl GlobalAlloc for GuardedAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut ptr = System.alloc(layout);
        if ptr.is_null() {
            note_alloc_fail(layout.size(), layout.align());
            ptr = allocate_with_rescue(|| unsafe { System.alloc(layout) }, &RESCUE_POLICY);
        }
        if !ptr.is_null() {
            note_alloc(ptr as usize, layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let mut ptr = System.alloc_zeroed(layout);
        if ptr.is_null() {
            note_alloc_fail(layout.size(), layout.align());
            ptr = allocate_with_rescue(|| unsafe { System.alloc_zeroed(layout) }, &RESCUE_POLICY);
        }
        if !ptr.is_null() {
            note_alloc(ptr as usize, layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note_dealloc(ptr as usize, layout.size());
        System.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let mut new_ptr = System.realloc(ptr, layout, new_size);
        if new_ptr.is_null() {
            // 失败时旧内存仍然有效，不能按已释放记账
            note_alloc_fail(new_size, layout.align());
            // realloc 失败后旧块不变，重试是安全的（同一 ptr/layout/new_size）
            new_ptr = allocate_with_rescue(
                || unsafe { System.realloc(ptr, layout, new_size) },
                &RESCUE_POLICY,
            );
            if new_ptr.is_null() {
                return new_ptr;
            }
        }
        // 旧块已被释放（地址可能与新块相同），再按新块记账
        note_dealloc(ptr as usize, layout.size());
        note_alloc(new_ptr as usize, new_size);
        new_ptr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_live_and_peak_bytes() {
        // LIVE_BYTES 是进程级全局：本模块用例之间靠 TEST_LOCK 串行，但 libtest 自己
        // 也会在线程外格式化结果、分配/释放字符串。所以只能断言「量与方向」，
        // 容差 1MB——真正的错误（压根没记账 / 记反了）远大于这个噪声。
        let _serial = crate::rawlog::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = live_bytes();
        let layout = Layout::from_size_align(4096, 8).unwrap();
        let ptr = unsafe { GuardedAlloc.alloc(layout) };
        assert!(!ptr.is_null());
        assert!(
            live_bytes().abs_diff(before + 4096) < MB,
            "before={before} after={}",
            live_bytes()
        );
        let peak = peak_bytes();
        unsafe { GuardedAlloc.dealloc(ptr, layout) };
        assert!(
            live_bytes().abs_diff(before) < MB,
            "before={before} after={}",
            live_bytes()
        );
        assert!(peak + MB >= before + 4096, "peak={peak} before={before}");
    }

    #[test]
    fn reports_failed_allocation_to_crash_log() {
        let _serial = crate::rawlog::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("sinocode_alloc_guard_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rawlog::init(&dir.join("crash.log"));

        note_alloc_fail(1usize << 46, 8);

        let content = std::fs::read_to_string(dir.join("crash.log")).unwrap();
        assert!(content.contains("ALLOC_FAIL"), "实际内容: {content}");
        assert!(
            content.contains("size=70368744177664"),
            "实际内容: {content}"
        );
        assert!(content.contains("rets="), "实际内容: {content}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_double_free_without_touching_the_heap() {
        let _serial = crate::rawlog::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("sinocode_alloc_df_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rawlog::init(&dir.join("crash.log"));

        // 用假地址走记账逻辑：不真正释放堆块，只验证检测表
        let fake = 0x1234_5678usize;
        note_alloc(fake, 64);
        note_dealloc(fake, 64);
        note_dealloc(fake, 64);

        let content = std::fs::read_to_string(dir.join("crash.log")).unwrap();
        assert!(
            content.contains("ALLOC_DOUBLE_FREE addr=0x12345678"),
            "实际内容: {content}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reserve_is_armed_once_and_released_whole() {
        let _serial = crate::rawlog::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("sinocode_alloc_res_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rawlog::init(&dir.join("crash.log"));

        assert!(arm_reserve_bytes(1 * MB));
        assert!(reserve_armed());
        // 重复武装不叠加：第二段预留应被立刻还回去
        assert!(arm_reserve_bytes(2 * MB));
        assert_eq!(release_reserve(), 1);
        assert!(!reserve_armed());

        let content = std::fs::read_to_string(dir.join("crash.log")).unwrap();
        assert!(
            content.contains("ALLOC_RESERVE armed_mb=1"),
            "实际内容: {content}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rescue_releases_reserve_and_recovers_after_retries() {
        let _serial = crate::rawlog::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("sinocode_alloc_ok_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rawlog::init(&dir.join("crash.log"));

        assert!(arm_reserve_bytes(1 * MB));
        let policy = RetryPolicy {
            attempts: 5,
            initial: Duration::from_millis(1),
            max: Duration::from_millis(2),
        };
        let mut calls = 0u32;
        let ptr = allocate_with_rescue(
            || {
                calls += 1;
                if calls < 3 {
                    std::ptr::null_mut()
                } else {
                    0x1000usize as *mut u8
                }
            },
            &policy,
        );

        assert_eq!(ptr as usize, 0x1000);
        assert_eq!(calls, 3);
        assert!(!reserve_armed(), "救援时应已释放预留");

        let content = std::fs::read_to_string(dir.join("crash.log")).unwrap();
        assert!(
            content.contains("ALLOC_RESCUE freed_mb=1"),
            "实际内容: {content}"
        );
        assert!(
            content.contains("ALLOC_RECOVERED tries=3"),
            "实际内容: {content}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rescue_gives_up_after_budget_and_reports_fatal() {
        let _serial = crate::rawlog::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("sinocode_alloc_dead_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rawlog::init(&dir.join("crash.log"));

        assert!(arm_reserve_bytes(1 * MB));
        let policy = RetryPolicy {
            attempts: 2,
            initial: Duration::from_millis(1),
            max: Duration::from_millis(1),
        };
        let mut calls = 0u32;
        let ptr = allocate_with_rescue(
            || {
                calls += 1;
                std::ptr::null_mut()
            },
            &policy,
        );

        assert!(ptr.is_null());
        assert_eq!(calls, 2);
        assert!(!reserve_armed());

        let content = std::fs::read_to_string(dir.join("crash.log")).unwrap();
        assert!(
            content.contains("ALLOC_FATAL tries=2"),
            "实际内容: {content}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reports_big_allocation() {
        let _serial = crate::rawlog::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("sinocode_alloc_big_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        rawlog::init(&dir.join("crash.log"));

        note_alloc(0x2000_0000usize, BIG_ALLOC_BYTES);
        let content = std::fs::read_to_string(dir.join("crash.log")).unwrap();
        assert!(
            content.contains("ALLOC_BIG size=268435456"),
            "实际内容: {content}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
