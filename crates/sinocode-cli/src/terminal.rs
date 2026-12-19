// =============================================================================
// SinoCode CLI - 终端辅助函数
// =============================================================================

use super::*;

/// 粘贴突发窗口：一次粘贴的按键间隔通常 <5ms；人打字 ≥60ms、按键重复 ≥32ms。
///
/// Windows 的 crossterm/rustyline 输入都走 Win32 控制台 API，没有 bracketed
/// paste 的 ANSI 输入解析；粘贴文本里的换行会作为 Enter 逐行提交。TUI 与 REPL
/// 共用这个窗口，把「紧跟在按键之后的 Enter」识别为粘贴换行。
pub(crate) const PASTE_BURST_WINDOW: std::time::Duration = std::time::Duration::from_millis(30);

/// 退出前暂停等待用户按键，防止双击 exe 时控制台窗口闪退
pub(crate) fn pause_before_exit(msg: &str) {
    use std::io::{stdin, IsTerminal, Read};
    // 仅在标准输入确实是终端时才暂停。
    // - 双击 exe 运行时 stdin 即终端，照常暂停以免控制台闪退；
    // - 管道/重定向/CI 场景 stdin 不是终端（或虽是管道但永不关闭），
    //   若在此阻塞读取会让进程永久挂起，故直接返回。
    //   （修复前 Windows 分支无条件 read，脚本化调用必挂死。）
    if !stdin().is_terminal() {
        return;
    }
    println!();
    println!("{}", msg);
    let _ = stdin().read(&mut [0u8; 1]);
}

// 终端彩色输出（不得在管道/重定向时混入转义序列）
#[inline]
pub(crate) fn tty_enabled() -> bool {
    std::io::stdout().is_terminal()
}

/// CLI 是否该上色：stdout 必须是终端，且尊重 `NO_COLOR` / `TERM=dumb` 惯例。
///
/// 横幅文字、像素徽标、状态提示统一走这里，避免「文字有色但徽标是单色剪影」
/// 这类半生效状态；所有需要纯净 stdout 的路径（headless / rpc / 管道）也依赖它。
#[inline]
pub(crate) fn cli_colors_enabled() -> bool {
    if !tty_enabled() {
        return false;
    }
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if std::env::var("TERM")
        .map(|t| t.eq_ignore_ascii_case("dumb"))
        .unwrap_or(false)
    {
        return false;
    }
    true
}

/// stdin 是否交互终端（`/resume` 选择器等需要读按键的场景）
///
/// 与 `tty_enabled()` 分开判断：`sinocode` 的 stdout 可以是终端而 stdin 被
/// 管道/重定向（或反之），只查 stdout 会在读键时立刻 EOF。
#[inline]
pub(crate) fn stdin_interactive() -> bool {
    std::io::stdin().is_terminal()
}

/// 将字符串按指定显示宽度整体着色（转义序列不计入宽度，先定位后上色）
pub(crate) fn cli_color(s: &str, code: &str) -> String {
    if cli_colors_enabled() && !code.is_empty() {
        format!("{code}{s}\x1b[0m")
    } else {
        s.to_string()
    }
}
