// =============================================================================
// SinoCode CLI - 终端辅助函数
// =============================================================================

use super::*;

/// 退出前暂停等待用户按键，防止双击 exe 时控制台窗口闪退
pub(crate) fn pause_before_exit(msg: &str) {
    use std::io::{stdin, Read};
    // 只在标准输入是终端时暂停（管道模式下不暂停）
    #[cfg(windows)]
    {
        // Windows 下始终暂停，因为双击时 stdin 是终端但用户看不到
        println!();
        println!("{}", msg);
        let _ = stdin().read(&mut [0u8; 1]);
    }
    #[cfg(not(windows))]
    {
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() {
            println!();
            println!("{}", msg);
            let _ = stdin().read(&mut [0u8; 1]);
        }
    }
}

// 终端彩色输出（不得在管道/重定向时混入转义序列）
#[inline]
pub(crate) fn tty_enabled() -> bool {
    std::io::stdout().is_terminal()
}

/// 计算字符串在终端中的显示宽度（CJK/全角/emoji 占 2 格，ASCII 占 1 格）
pub(crate) fn cli_display_width(s: &str) -> usize {
    s.chars()
        .map(|c| if (c as u32) > 0x2E7F { 2 } else { 1 })
        .sum()
}

/// 将字符串居中填充到指定显示宽度（不足则右侧补空格）
pub(crate) fn cli_center(s: &str, width: usize) -> String {
    let w = cli_display_width(s);
    if w >= width {
        return s.to_string();
    }
    let total = width - w;
    let left = total / 2;
    let right = total - left;
    format!("{}{}{}", " ".repeat(left), s, " ".repeat(right))
}

/// 将字符串按指定显示宽度整体着色（转义序列不计入宽度，先定位后上色）
pub(crate) fn cli_color(s: &str, code: &str) -> String {
    if tty_enabled() && !code.is_empty() {
        format!("{code}{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

