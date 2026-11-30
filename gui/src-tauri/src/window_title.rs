// =============================================================================
// 窗口标题（任务栏窗口名 = 当前会话名）
// =============================================================================
//
// 需求（2026-11-30，Windows 11 实测反馈，其它平台同口径）：
// - 任务栏上的窗口名显示**当前会话的名字**，切换会话时跟着变；
// - 新会话还没有名字时保持原来的窗口名不动；
// - 原来也没有名字（启动/切项目后的基线）时默认显示「新会话」。
//
// 旧实现把「最近一次用户输入」派生的任务标题写进窗口名（send_message 里的
// derive_task_title），用户反馈这不是想要的效果，已移除；TUI/REPL 的终端
// 标题仍走 derive_task_title，口径不变。
//
// 所有 OS 窗口标题写入都收口到本模块（state.rs 的 sync_session_window_title
// 与 lib.rs 的启动基线），保证「无名保持原名」的判定只有一处。

use tauri::Manager;

/// 无会话名时的默认窗口名（用户指定）
pub(crate) const DEFAULT_WINDOW_TITLE: &str = "新会话";

/// 计算会话切换/产生新名字时应写入的窗口标题。
///
/// `Some(非空白名字)` → 用会话名；`None`/空白 → 返回 `None` 表示**保持现有
/// 窗口标题不变**（新会话还没名字时不要闪回默认值）。
pub(crate) fn session_window_title(session_title: Option<&str>) -> Option<String> {
    let name = session_title?.trim();
    if name.is_empty() {
        return None;
    }
    Some(name.to_string())
}

/// 把会话名应用到主窗口标题；无名字时不动现有标题。
///
/// best-effort：窗口不存在（启动早期/已关闭）时静默跳过，不影响会话流程。
pub(crate) fn apply_session_window_title(app: &tauri::AppHandle, session_title: Option<&str>) {
    let Some(title) = session_window_title(session_title) else {
        return;
    };
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_title(&title);
    }
}

/// 设置基线窗口标题（启动 / 切换项目后的「原来的名字」）。
///
/// 有有效项目根 → `文件夹名-SinoCode`；没有 → [`DEFAULT_WINDOW_TITLE`]。
/// 第二实例打开项目前根是占位临时目录，调用方须先经
/// `state::expose_project_root` 过滤，不能拿占位目录当项目名。
pub(crate) fn apply_base_window_title(app: &tauri::AppHandle, display_root: &str) {
    let title = if display_root.is_empty() {
        DEFAULT_WINDOW_TITLE.to_string()
    } else {
        let folder = std::path::Path::new(display_root)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("项目");
        format!("{}-SinoCode", folder)
    };
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.set_title(&title);
    }
}

#[cfg(test)]
mod tests {
    use super::{session_window_title, DEFAULT_WINDOW_TITLE};

    #[test]
    fn named_session_uses_session_name() {
        assert_eq!(
            session_window_title(Some("修复登录崩溃")),
            Some("修复登录崩溃".to_string())
        );
        // 名字两侧空白剔除后使用
        assert_eq!(
            session_window_title(Some("  会话A  ")),
            Some("会话A".to_string())
        );
    }

    #[test]
    fn unnamed_session_keeps_previous_title() {
        // None / 空串 / 纯空白都视为「还没有名字」→ 不改动现有窗口标题
        assert_eq!(session_window_title(None), None);
        assert_eq!(session_window_title(Some("")), None);
        assert_eq!(session_window_title(Some("   \t ")), None);
    }

    #[test]
    fn default_title_is_new_session() {
        assert_eq!(DEFAULT_WINDOW_TITLE, "新会话");
    }
}
