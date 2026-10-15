// =============================================================================
// SinoCode Core - 跨平台防休眠守卫 (Power Inhibitor)
// =============================================================================
// 借鉴 jcode `power_inhibit`：
// - 在 Agent 执行长任务期间，防止系统进入休眠/屏幕保护
// - 跨平台支持：Linux (systemd-inhibit) / macOS (caffeinate) / Windows (SetThreadExecutionState)
// - Drop 时自动释放 inhibit 锁
// - 支持环境变量 SINOCODE_DISABLE_POWER_INHIBIT 应急关闭
//
// 解决的问题：
//   夜间跑测试/构建/长会话推理时，系统休眠会导致任务中断。
//   本模块提供进程级防休眠守卫，确保长任务期间系统保持唤醒。
// =============================================================================

use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use tracing::{debug, info, warn};

/// 防休眠守卫的刷新间隔（秒）
/// systemd/caffeinate 的 inhibit 锁会过期，需定期 refresh
const REFRESH_INTERVAL_SECS: u64 = 1800; // 30 分钟

/// 进程级全局守卫：持有当前活跃的防休眠锁
static GUARD: Mutex<Option<PowerInhibitorInner>> = Mutex::new(None);

/// 防休眠锁的内部实现
struct PowerInhibitorInner {
    /// 平台特定的 inhibit 方式
    platform: InhibitPlatform,
    /// 子进程句柄（Linux/macOS 使用，Windows 为 None）
    child: Option<Child>,
    /// 上次刷新时间（用于判断是否需要 refresh）
    last_refresh: std::time::Instant,
    /// 守卫创建时的原因
    reason: String,
}

/// 平台特定的 inhibit 方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // 平台相关：当前平台只会构造其中一个变体
enum InhibitPlatform {
    /// Linux: 调用 systemd-inhibit 命令
    LinuxSystemd,
    /// macOS: 调用 caffeinate 命令
    MacosCaffeinate,
    /// Windows: 调用 SetThreadExecutionState API
    WindowsExecutionState,
    /// 不支持（无操作）
    Unsupported,
}

/// 检测当前平台支持的 inhibit 方式
fn detect_platform() -> InhibitPlatform {
    #[cfg(target_os = "linux")]
    {
        // 检查 systemd-inhibit 是否可用
        if std::process::Command::new("systemd-inhibit")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
        {
            return InhibitPlatform::LinuxSystemd;
        }
        return InhibitPlatform::Unsupported;
    }

    #[cfg(target_os = "macos")]
    {
        if std::process::Command::new("caffeinate")
            .arg("-?")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
        {
            return InhibitPlatform::MacosCaffeinate;
        }
        return InhibitPlatform::Unsupported;
    }

    #[cfg(target_os = "windows")]
    {
        InhibitPlatform::WindowsExecutionState
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        return InhibitPlatform::Unsupported;
    }
}

/// Windows SetThreadExecutionState 的常量定义
#[cfg(target_os = "windows")]
mod win32 {
    /// 强制系统保持工作状态（防止休眠）
    pub const ES_SYSTEM_REQUIRED: u32 = 0x00000001;
    /// 强制显示保持开启（防止屏幕保护）
    pub const ES_DISPLAY_REQUIRED: u32 = 0x00000002;
    /// 连续模式（直到显式清除）
    pub const ES_CONTINUOUS: u32 = 0x80000000;

    // 直接通过 FFI 调用 kernel32.dll 的 SetThreadExecutionState
    // 避免引入 windows-sys 依赖
    extern "system" {
        pub fn SetThreadExecutionState(es_flags: u32) -> u32;
    }
}

/// 在 Windows 上调用 SetThreadExecutionState
#[cfg(target_os = "windows")]
fn set_execution_state(es_flags: u32) -> bool {
    // SAFETY: SetThreadExecutionState 是线程安全的 API，传入合法的标志位
    let result = unsafe { win32::SetThreadExecutionState(es_flags) };
    if result == 0 {
        warn!("SetThreadExecutionState 调用失败");
        false
    } else {
        debug!("SetThreadExecutionState 调用成功: flags=0x{:x}", es_flags);
        true
    }
}

/// 启动防休眠守卫（借鉴 jcode `PowerInhibitor::start`）
///
/// 如果已有守卫在运行，会先停止旧的再启动新的。
///
/// # 参数
/// - `reason`: 防休眠的原因（用于日志和 systemd-inhibit 的 --why 参数）
///
/// # 返回
/// true 表示成功启动，false 表示不支持或失败
pub fn start(reason: impl Into<String>) -> bool {
    // 应急开关
    if let Ok(val) = std::env::var("SINOCODE_DISABLE_POWER_INHIBIT") {
        if !val.is_empty() && val != "0" && val.to_lowercase() != "false" {
            debug!("PowerInhibitor 被环境变量禁用");
            return false;
        }
    }

    let reason = reason.into();
    let platform = detect_platform();

    let child = match platform {
        InhibitPlatform::LinuxSystemd => {
            // systemd-inhibit --what=sleep:idle --mode=block --why=<reason> sleep infinity
            match Command::new("systemd-inhibit")
                .args([
                    "--what=sleep:idle",
                    "--mode=block",
                    "--why",
                    &reason,
                    "sleep",
                    "infinity",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(c) => Some(c),
                Err(e) => {
                    warn!("启动 systemd-inhibit 失败: {}，防休眠未生效", e);
                    return false;
                }
            }
        }
        InhibitPlatform::MacosCaffeinate => {
            // caffeinate -s（-s 防止系统休眠，-i 防止空闲休眠）
            match Command::new("caffeinate")
                .args(["-s", "-i"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(c) => Some(c),
                Err(e) => {
                    warn!("启动 caffeinate 失败: {}，防休眠未生效", e);
                    return false;
                }
            }
        }
        InhibitPlatform::WindowsExecutionState => {
            #[cfg(target_os = "windows")]
            {
                let flags =
                    win32::ES_SYSTEM_REQUIRED | win32::ES_DISPLAY_REQUIRED | win32::ES_CONTINUOUS;
                if !set_execution_state(flags) {
                    return false;
                }
            }
            None
        }
        InhibitPlatform::Unsupported => {
            debug!("当前平台不支持防休眠，跳过");
            return false;
        }
    };

    info!(
        "PowerInhibitor 已启动（平台={:?}，原因={}）",
        platform, reason
    );

    let inner = PowerInhibitorInner {
        platform,
        child,
        last_refresh: std::time::Instant::now(),
        reason,
    };

    let mut guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
    // 如果已有旧守卫，先停止
    if let Some(old) = guard.take() {
        stop_inner(old);
    }
    *guard = Some(inner);
    true
}

/// 停止防休眠守卫（借鉴 jcode `PowerInhibitor::stop`）
///
/// 释放 inhibit 锁，允许系统正常休眠。
pub fn stop() {
    let mut guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(inner) = guard.take() {
        stop_inner(inner);
        info!("PowerInhibitor 已停止");
    }
}

/// 停止内部实现
fn stop_inner(inner: PowerInhibitorInner) {
    match inner.platform {
        InhibitPlatform::LinuxSystemd | InhibitPlatform::MacosCaffeinate => {
            if let Some(mut child) = inner.child {
                // 终止 inhibit 子进程
                match child.kill() {
                    Ok(()) => {
                        let _ = child.wait();
                        debug!("已终止防休眠子进程");
                    }
                    Err(e) => {
                        warn!("终止防休眠子进程失败: {}", e);
                    }
                }
            }
        }
        InhibitPlatform::WindowsExecutionState => {
            #[cfg(target_os = "windows")]
            {
                // 清除连续模式，恢复正常休眠行为
                set_execution_state(win32::ES_CONTINUOUS);
            }
        }
        InhibitPlatform::Unsupported => {}
    }
}

/// 检查守卫是否需要刷新并执行刷新（借鉴 jcode `should_refresh`）
///
/// systemd/caffeinate 的 inhibit 锁可能过期，需定期 refresh。
/// Windows 的 SetThreadExecutionState(ES_CONTINUOUS) 不需要 refresh。
pub fn refresh_if_needed() {
    let mut guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let inner = match guard.as_mut() {
        Some(i) => i,
        None => return,
    };

    let elapsed = inner.last_refresh.elapsed();
    if elapsed.as_secs() < REFRESH_INTERVAL_SECS {
        return;
    }

    match inner.platform {
        InhibitPlatform::LinuxSystemd | InhibitPlatform::MacosCaffeinate => {
            // 终止旧子进程，启动新子进程
            if let Some(mut old_child) = inner.child.take() {
                let _ = old_child.kill();
                let _ = old_child.wait();
            }
            let new_child = match inner.platform {
                InhibitPlatform::LinuxSystemd => Command::new("systemd-inhibit")
                    .args([
                        "--what=sleep:idle",
                        "--mode=block",
                        "--why",
                        &inner.reason,
                        "sleep",
                        "infinity",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn(),
                InhibitPlatform::MacosCaffeinate => Command::new("caffeinate")
                    .args(["-s", "-i"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn(),
                // R15-DEEP-027: unreachable!() 改为提前 return。
                // 上方 match 已过滤 LinuxSystemd | MacosCaffeinate，分支仅包含这两种平台，
                // 但使用 unreachable!() 在未来新增 InhibitPlatform 变体时会导致 panic。
                // 改为返回 None 等价于"无可刷新子进程"，更安全。
                _ => {
                    debug!(
                        "PowerInhibitor: 当前平台 {:?} 不支持子进程刷新，跳过",
                        inner.platform
                    );
                    inner.last_refresh = std::time::Instant::now();
                    return;
                }
            };
            match new_child {
                Ok(c) => {
                    inner.child = Some(c);
                    inner.last_refresh = std::time::Instant::now();
                    debug!("PowerInhibitor 已刷新（平台={:?}）", inner.platform);
                }
                Err(e) => {
                    warn!("PowerInhibitor 刷新失败: {}", e);
                }
            }
        }
        InhibitPlatform::WindowsExecutionState | InhibitPlatform::Unsupported => {
            // Windows 不需要刷新
            inner.last_refresh = std::time::Instant::now();
        }
    }
}

/// 查询当前防休眠状态
pub fn is_active() -> bool {
    let guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
    guard.is_some()
}

/// 获取当前守卫的原因（用于日志/调试）
pub fn current_reason() -> Option<String> {
    let guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map(|i| i.reason.clone())
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 这几个测试共享进程级全局 `GUARD`，并行执行会互相踩踏：
    /// 例如 `test_restart_replaces_old` 在断言前被别的测试 `start()` 替换了
    /// 守卫 reason（或中途被 `stop()` 清空），就会随机变红。
    /// 另 `test_disable_via_env` 还会改进程级环境变量。
    /// 用一个测试内互斥锁把整个模块串行化。
    fn serial_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn test_detect_platform() {
        let _serial = serial_guard();
        // 仅验证不 panic，返回值依赖运行环境
        let platform = detect_platform();
        debug!("检测到平台: {:?}", platform);
    }

    #[test]
    fn test_start_stop_round_trip() {
        let _serial = serial_guard();
        // 启动-停止循环，验证状态正确
        // 注意：在 CI 环境中 systemd-inhibit/caffeinate 可能不存在，此时 start 返回 false
        let started = start("test_round_trip".to_string());
        if started {
            assert!(is_active());
            assert_eq!(current_reason(), Some("test_round_trip".to_string()));
            stop();
            assert!(!is_active());
        } else {
            // 不支持的平台，is_active 应为 false
            assert!(!is_active());
        }
    }

    #[test]
    fn test_disable_via_env() {
        let _serial = serial_guard();
        // 设置环境变量禁用
        std::env::set_var("SINOCODE_DISABLE_POWER_INHIBIT", "1");
        let started = start("test_disabled".to_string());
        assert!(!started, "环境变量禁用后不应启动");
        std::env::remove_var("SINOCODE_DISABLE_POWER_INHIBIT");
    }

    #[test]
    fn test_refresh_when_inactive() {
        let _serial = serial_guard();
        // 无活跃守卫时 refresh 应为 no-op
        stop(); // 确保无活跃守卫
        refresh_if_needed(); // 不应 panic
    }

    #[test]
    fn test_restart_replaces_old() {
        let _serial = serial_guard();
        // 再次启动应替换旧守卫
        let _ = start("first".to_string());
        let _ = start("second".to_string());
        if is_active() {
            assert_eq!(current_reason(), Some("second".to_string()));
        }
        stop();
    }
}
