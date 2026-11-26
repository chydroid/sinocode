// =============================================================================
// SinoCode CLI - 终端窗口标题（OSC 0）
// =============================================================================
// TUI 与 REPL 共用：收到新任务时把终端标签改成任务精简描述。OSC 0 同时设置
// 窗口标题与图标标题；不支持的终端会忽略该零宽控制序列，不影响渲染。
// 标题由 core 的 task_title 统一生成（12 汉字 / 25 英文字符上限）。
// =============================================================================

use std::io::Write;

/// 写 OSC 0 终端标题。过滤控制字符，避免注入 BEL/ST 提前终止序列。
pub(crate) fn set_terminal_title(title: &str) {
    let safe: String = title.chars().filter(|c| !c.is_control()).collect();
    if safe.is_empty() {
        return;
    }
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]0;{safe}\x07");
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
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
}
