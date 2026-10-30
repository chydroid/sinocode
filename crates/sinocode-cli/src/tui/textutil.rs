// =============================================================================
// SinoCode TUI - 文本工具（ANSI 剥离）
// =============================================================================
// 工具结果/粘贴内容常夹带 ANSI 转义（`\x1b[31m`、光标移动、清屏等）。这些序列
// 里混着「操作终端」的字节——直接渲进 buffer 不会炸，但会把控制序列原样画成
// 乱码占位，且其中的清屏/移动序列对滚动区是噪声。这里把转义序列剥掉，只留
// 可见文本（Pi 对 tool 结果同样做安全渲染）。
//
// 覆盖面按「够用 + 不误伤」取舍：
// - CSI 序列 `ESC [ ... 终止字母`（颜色、光标、清屏、SGR…）；
// - OSC 序列 `ESC ] ... BEL/ST`（标题、超链接、剪贴板 OSC52）；
// - 两个字符的转义 `ESC X`（如 `\x1b(B` 里的 `(` 之后还有一个字符）。
// 不做的事：解析 SGR 重新着色（渲染层已有自己的配色），只剥离。

/// 剥离 ANSI/VT 转义序列，返回纯可见文本
pub(super) fn strip_ansi(s: &str) -> String {
    if !s.contains('\x1b') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            // CSI：ESC [ 参数字节… 终止字母（@-~）
            Some('[') => {
                chars.next();
                for n in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&n) {
                        break;
                    }
                }
            }
            // OSC：ESC ] ... BEL 或 ESC \ (ST)
            Some(']') => {
                chars.next();
                while let Some(n) = chars.next() {
                    if n == '\x07' {
                        break;
                    }
                    if n == '\x1b' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            // 两字节转义：ESC + 中间字符 + 终止字符（如 ESC ( B ）
            Some('(') | Some(')') | Some('#') | Some('%') => {
                chars.next();
                chars.next();
            }
            // 其它单字节转义：ESC + 一个字符
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_untouched() {
        assert_eq!(strip_ansi("普通文本"), "普通文本");
    }

    #[test]
    fn sgr_color_codes_are_stripped() {
        assert_eq!(strip_ansi("\x1b[31m失败\x1b[0m"), "失败");
        assert_eq!(strip_ansi("\x1b[1;32m绿\x1b[m"), "绿");
    }

    #[test]
    fn cursor_and_clear_sequences_are_stripped() {
        assert_eq!(strip_ansi("\x1b[2J\x1b[H正文"), "正文");
        assert_eq!(strip_ansi("前\x1b[10;20H后"), "前后");
    }

    #[test]
    fn osc_title_and_hyperlink_are_stripped() {
        assert_eq!(strip_ansi("\x1b]0;标题\x07正文"), "正文");
        assert_eq!(
            strip_ansi("\x1b]8;;http://x\x1b\\链接\x1b]8;;\x1b\\"),
            "链接"
        );
    }

    #[test]
    fn two_byte_escapes_are_stripped() {
        assert_eq!(strip_ansi("\x1b(B文本"), "文本");
    }
}
