// =============================================================================
// 任务栏活动动画（Agent 运行中 → 任务栏图标下的横条扫动；结束 → 清除）
// =============================================================================
//
// 需求（2026-12-10）：大模型在跑时任务栏图标带活动动画，跑完停止。
// 参考 OpenCode 桌面端（Electron `BrowserWindow.setProgressBar`）：
// - Windows：`TBPF_INDETERMINATE` 由系统绘制图标底部的滚动绿条，无需自己驱动帧；
// - macOS / Linux：Tauri（tao）的进度指示不会自己滚动（macOS 画在 Dock 图标上，
//   Linux 走 Unity libunity），所以这里用后台线程让进度值 0→100→0 来回扫动。
//
// 平台差异均为 best-effort：Linux 仅 Unity 兼容启动器（libunity）有显示，其它
// 桌面环境会静默无效果，不影响主流程。多窗口各自独立进程，互不抢占。

use tauri::window::{ProgressBarState, ProgressBarStatus};
use tauri::{WebviewWindow, Wry};

/// 计算要下发给任务栏的进度状态。
///
/// - `active = false`：清除（`None` 状态）；
/// - Windows：始终用 `Indeterminate`，由系统绘制滚动动画，`progress` 不参与；
/// - macOS / Linux：用 `Normal` + 当前进度值，由调用方周期性更新形成扫动。
fn progress_state(active: bool, progress: Option<u64>) -> ProgressBarState {
    if !active {
        return ProgressBarState {
            status: Some(ProgressBarStatus::None),
            progress: None,
        };
    }
    #[cfg(target_os = "windows")]
    {
        let _ = progress; // Windows 的滚动条由系统绘制，进度值无意义
        ProgressBarState {
            status: Some(ProgressBarStatus::Indeterminate),
            progress: None,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        ProgressBarState {
            status: Some(ProgressBarStatus::Normal),
            progress,
        }
    }
}

fn apply(window: &WebviewWindow<Wry>, state: ProgressBarState) -> Result<(), String> {
    window.set_progress_bar(state).map_err(|e| e.to_string())
}

/// 把当前窗口的 Agent 运行态同步到任务栏动画。
///
/// 前端只在 `isRunning` 翻转时调用：true 开始，false 停止。
/// 命令失败（平台不支持 / 窗口正在销毁）只返回错误字符串，调用方静默忽略。
#[tauri::command]
pub fn set_taskbar_activity(window: WebviewWindow<Wry>, active: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        apply(&window, progress_state(active, None))
    }
    #[cfg(not(target_os = "windows"))]
    {
        if active {
            animate::start(&window)
        } else {
            animate::stop(&window);
            apply(&window, progress_state(false, None))
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod animate {
    use super::{apply, progress_state};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::thread;
    use std::time::Duration;
    use tauri::{Manager, WebviewWindow, Wry};

    /// 每个窗口一个停止标志；窗口关闭/重复 start 时用于收口后台线程。
    fn flags() -> &'static Mutex<HashMap<String, Arc<AtomicBool>>> {
        static FLAGS: OnceLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = OnceLock::new();
        FLAGS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) fn start(window: &WebviewWindow<Wry>) -> Result<(), String> {
        let label = window.label().to_string();
        let stop = {
            let mut map = flags().lock().map_err(|e| e.to_string())?;
            if map.contains_key(&label) {
                return Ok(()); // 已在动画中：isRunning 未变化时不应重复起线程
            }
            let stop = Arc::new(AtomicBool::new(false));
            map.insert(label.clone(), Arc::clone(&stop));
            stop
        };

        // 先给一个起点，避免线程首帧到达前任务栏还停留在旧状态
        apply(window, progress_state(true, Some(0)))?;

        let app = window.app_handle().clone();
        thread::Builder::new()
            .name("taskbar-activity".to_string())
            .spawn(move || {
                let mut pos: i64 = 0;
                let mut dir: i64 = 1;
                while !stop.load(Ordering::Relaxed) {
                    if let Some(win) = app.get_webview_window(&label) {
                        let _ = apply(&win, progress_state(true, Some(pos as u64)));
                    } else {
                        break; // 窗口已关闭
                    }
                    pos += dir * 5;
                    if pos >= 100 {
                        pos = 100;
                        dir = -1;
                    } else if pos <= 0 {
                        pos = 0;
                        dir = 1;
                    }
                    thread::sleep(Duration::from_millis(90));
                }

                // 仅当映射里仍是自己这一代时才清屏并移除；若用户已立刻重新开始，
                // 新线程负责动画，这里不能把它刚设置的进度清掉。
                let current = match flags().lock() {
                    Ok(mut map) => {
                        let is_current = map
                            .get(&label)
                            .map(|flag| Arc::ptr_eq(flag, &stop))
                            .unwrap_or(false);
                        if is_current {
                            map.remove(&label);
                        }
                        is_current
                    }
                    Err(_) => true,
                };
                if current {
                    if let Some(win) = app.get_webview_window(&label) {
                        let _ = apply(&win, progress_state(false, None));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 停止并立即从映射移除；后台线程下一轮看到标志后自行退出。
    pub(super) fn stop(window: &WebviewWindow<Wry>) {
        let label = window.label();
        if let Ok(mut map) = flags().lock() {
            if let Some(flag) = map.remove(label) {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{progress_state, ProgressBarStatus};

    /// 非 Windows 的扫动线程会捕获 AppHandle 与停止标志：这两个类型必须 Send，
    /// 否则 macOS/Linux 构建在 spawn 处编译失败（Windows 本机不编译那段代码，
    /// 用这条断言提前把约束钉住）。
    #[test]
    fn animation_thread_captures_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<tauri::AppHandle<tauri::Wry>>();
        assert_send::<std::sync::Arc<std::sync::atomic::AtomicBool>>();
    }

    #[test]
    fn inactive_clears_taskbar() {
        let state = progress_state(false, Some(50));
        assert!(matches!(state.status, Some(ProgressBarStatus::None)));
        assert_eq!(state.progress, None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn running_uses_native_indeterminate_animation() {
        // Windows 的 TBPF_INDETERMINATE 就是图标底部来回扫的系统动画
        let state = progress_state(true, None);
        assert!(matches!(
            state.status,
            Some(ProgressBarStatus::Indeterminate)
        ));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn running_sweeps_with_progress_on_other_platforms() {
        // macOS Dock / Linux Unity 不会自行滚动，必须由定时器推进 progress
        let state = progress_state(true, Some(40));
        assert!(matches!(state.status, Some(ProgressBarStatus::Normal)));
        assert_eq!(state.progress, Some(40));
    }
}
