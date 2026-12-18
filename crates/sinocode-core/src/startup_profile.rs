// =============================================================================
// SinoCode Core - 启动性能剖析 (Startup Profile)
// =============================================================================

// - 在启动过程的各个阶段打标记，生成启动性能报告
// - 用于回归检测和性能优化定位
// - 输出到日志，便于 CI 启动性能回归检测
//
// 使用方式：
//   1. 程序入口调用 startup_profile::init()
//   2. 启动关键节点调用 startup_profile::mark("config_loaded")
//   3. 启动完成后调用 startup_profile::report_to_log()
// =============================================================================

use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::info;

/// 启动性能剖析数据
struct StartupProfile {
    /// 启动开始时间
    start: Instant,
    /// 各阶段标记：(name, elapsed_from_start)
    marks: Vec<(String, Duration)>,
}

/// 进程级全局剖析实例
static PROFILE: Mutex<Option<StartupProfile>> = Mutex::new(None);

/// 初始化启动剖析
///
/// 在程序入口调用，记录启动开始时间。
pub fn init() {
    let mut profile = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    *profile = Some(StartupProfile {
        start: Instant::now(),
        marks: Vec::new(),
    });
}

/// 在启动关键节点打标记
///
/// # 参数
/// - `name`: 阶段名称（如 "config_loaded"、"mcp_connected"、"ui_ready"）
pub fn mark(name: &str) {
    let mut profile = PROFILE.lock().unwrap_or_else(|e| e.into_inner());

    if let Some(profile) = profile.as_mut() {
        let elapsed = profile.start.elapsed();
        profile.marks.push((name.to_string(), elapsed));
        info!(
            "[startup_profile] {:30} {:>8.3}s",
            name,
            elapsed.as_secs_f64()
        );
    }
}

/// 生成启动性能报告
///
/// # 返回
/// 格式化的报告文本，包含每个阶段的 delta 和 from_start
pub fn report() -> String {
    let profile = PROFILE.lock().unwrap_or_else(|e| e.into_inner());

    match profile.as_ref() {
        None => "启动剖析未初始化（请先调用 init()）".to_string(),
        Some(profile) => {
            let mut output = String::new();
            output.push_str("=== 启动性能报告 ===\n");

            let mut prev_elapsed = Duration::ZERO;
            for (name, elapsed) in &profile.marks {
                let delta = elapsed.saturating_sub(prev_elapsed);
                output.push_str(&format!(
                    "  [{:>7.3}s] {:30} (delta: {:.3}s)\n",
                    elapsed.as_secs_f64(),
                    name,
                    delta.as_secs_f64()
                ));
                prev_elapsed = *elapsed;
            }

            let total = profile.start.elapsed();
            output.push_str(&format!("  总耗时: {:.3}s\n", total.as_secs_f64()));

            output
        }
    }
}

/// 输出启动性能报告到日志
pub fn report_to_log() {
    let report = report();
    for line in report.lines() {
        info!("{}", line);
    }
}

/// 把启动性能报告写到一个文件（TUI 模式下日志缓冲可能因强杀丢失，
/// 启动耗时诊断需要一份确定落盘的副本）。
///
/// 路径固定 `~/.sinocode/startup-timing.log`，每次启动覆盖（只关心最近一次）。
pub fn report_to_file() {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let dir = home.join(".sinocode");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("startup-timing.log"), report());
}

/// 获取启动总耗时（秒）
pub fn total_elapsed_secs() -> Option<f64> {
    let profile = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    profile.as_ref().map(|p| p.start.elapsed().as_secs_f64())
}

/// 获取已记录的标记数量
pub fn mark_count() -> usize {
    let profile = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    profile.as_ref().map(|p| p.marks.len()).unwrap_or(0)
}

/// 清除剖析数据（仅用于测试）
#[cfg(test)]
pub fn reset() {
    let mut profile = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    *profile = None;
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;

    /// 全局串行化锁：所有测试都操作同一个进程级 PROFILE，
    /// 并行运行会导致 reset() 互相干扰。强制串行执行。
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn test_init_and_mark() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        init();

        sleep(Duration::from_millis(10));
        mark("stage1");

        sleep(Duration::from_millis(10));
        mark("stage2");

        assert_eq!(mark_count(), 2);
    }

    #[test]
    fn test_report_without_init() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let report = report();
        assert!(report.contains("未初始化"));
    }

    #[test]
    fn test_report_with_marks() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        init();

        mark("config_loaded");
        mark("mcp_connected");
        mark("ui_ready");

        let report = report();
        assert!(report.contains("config_loaded"));
        assert!(report.contains("mcp_connected"));
        assert!(report.contains("ui_ready"));
        assert!(report.contains("总耗时"));
    }

    #[test]
    fn test_total_elapsed() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        init();

        sleep(Duration::from_millis(50));

        let elapsed = total_elapsed_secs().unwrap();
        assert!(elapsed >= 0.05);
    }

    #[test]
    fn test_total_elapsed_without_init() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        assert!(total_elapsed_secs().is_none());
    }
}
