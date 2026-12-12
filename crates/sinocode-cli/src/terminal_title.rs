// =============================================================================
// SinoCode CLI - 终端窗口标题（OSC 0）
// =============================================================================
// TUI 与 REPL 共用：有当前会话标题时显示会话标题；没有时显示各自默认标题
// （SinoCode:TUI / SinoCode:REPL）。OSC 0 同时设置窗口标题与图标标题；
// 不支持的终端会忽略该零宽控制序列，不影响渲染。
// =============================================================================

use std::io::Write;

/// 当前 CLI 界面形态：决定没有会话标题时的默认窗口标题。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CliSurface {
    Tui,
    Repl,
}

impl CliSurface {
    pub(crate) fn default_title(self) -> &'static str {
        match self {
            Self::Tui => "SinoCode:TUI",
            Self::Repl => "SinoCode:REPL",
        }
    }
}

/// 过滤控制字符并折叠首尾空白；空标题视为没有标题。
fn sanitize_terminal_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

/// 计算实际要写入终端的标题：会话标题优先，空/缺失时回落到界面默认标题。
pub(crate) fn effective_terminal_title(surface: CliSurface, session_title: Option<&str>) -> String {
    session_title
        .map(sanitize_terminal_title)
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| surface.default_title().to_string())
}

/// 写 OSC 0 终端标题。过滤控制字符，避免注入 BEL/ST 提前终止序列。
pub(crate) fn set_terminal_title(title: &str) {
    let safe = sanitize_terminal_title(title);
    if safe.is_empty() {
        return;
    }
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]0;{safe}\x07");
    let _ = out.flush();
    // Windows 控制台的窗口标题还受 SetConsoleTitle 影响；OSC 只在支持的终端
    // 模拟器生效。两者同步，避免 conhost / 旧终端仍显示进程标题。
    #[cfg(windows)]
    sinocode_core::process_title::set_title(&safe);
}

/// 按「当前会话标题优先、否则界面默认标题」刷新终端窗口标题。
pub(crate) fn sync_terminal_title(surface: CliSurface, session_title: Option<&str>) {
    set_terminal_title(&effective_terminal_title(surface, session_title));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_units_match_user_limits() {
        use sinocode_core::task_title::{derive_task_title, title_units, MAX_TITLE_UNITS};
        let cn = derive_task_title("请修复登录接口的空指针崩溃问题并补充测试");
        assert!(cn.chars().count() <= 12, "{cn}");
        assert!(title_units(&cn) <= MAX_TITLE_UNITS);
        let en = derive_task_title("Fix the login bug in the auth module and run all tests");
        assert!(en.chars().count() <= 25, "{en}");
        assert!(title_units(&en) <= MAX_TITLE_UNITS);
    }

    #[test]
    fn default_titles_match_surface() {
        assert_eq!(CliSurface::Tui.default_title(), "SinoCode:TUI");
        assert_eq!(CliSurface::Repl.default_title(), "SinoCode:REPL");
    }

    #[test]
    fn session_title_wins_and_falls_back_when_empty() {
        assert_eq!(
            effective_terminal_title(CliSurface::Tui, Some("修复登录崩溃")),
            "修复登录崩溃"
        );
        assert_eq!(
            effective_terminal_title(CliSurface::Repl, None),
            "SinoCode:REPL"
        );
        assert_eq!(
            effective_terminal_title(CliSurface::Tui, Some("   ")),
            "SinoCode:TUI"
        );
        // 控制字符被过滤（防止 OSC 注入），只剩空白时回落默认标题
        assert_eq!(
            effective_terminal_title(CliSurface::Repl, Some("会话\n标题")),
            "会话标题"
        );
        assert_eq!(
            effective_terminal_title(CliSurface::Repl, Some("\u{0007}\n")),
            "SinoCode:REPL"
        );
    }
}
