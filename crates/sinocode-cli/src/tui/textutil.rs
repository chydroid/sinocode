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

/// 内部调度文案的起/止标记（思考里若把模型调度指令复述进来，须挡在渲染外）。
/// 起标记是子代理并行占位/进度文案里「【内部调度提示 — …」的固定开头；
/// 止标记是「【给用户的回复】…」（给用户话术段，保留给用户看，不剥离）。
const SCHED_START: &str = "【内部调度提示";
const SCHED_END: &str = "【给用户的回复】";

/// 从思考/正文文本里剥离「内部调度提示」段落，只留给用户看的内容。
///
/// 模型有时会把发给它的调度指令（`【内部调度提示 — 只给你自己看…】`）原样
/// 复述进思考/正文。起标记 `【内部调度提示` 到止标记 `【给用户的回复】` 之间
/// （含起、不含止）是内部指令，剥掉；止标记起是允许对外的话术，保留。
/// 未出现起标记则原样返回（不误伤正常思考/正文）。
pub(super) fn strip_internal_scheduling(s: &str) -> String {
    let Some(start) = s.find(SCHED_START) else {
        return s.to_string();
    };
    // 起标记前可能夹带「按指示不空转轮询」之类复述，一并丢弃，只留止标记起。
    let tail = match s[start..].find(SCHED_END) {
        Some(end_off) => s[start + end_off + SCHED_END.len()..].to_string(),
        // 没有止标记：整段（含起）都是内部指令，全剥。
        None => String::new(),
    };
    tail.trim_start().to_string()
}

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

    #[test]
    fn plain_reasoning_is_untouched() {
        assert_eq!(
            strip_internal_scheduling("先读后端路由文件，再核对 schema"),
            "先读后端路由文件，再核对 schema"
        );
    }

    #[test]
    fn scheduling_hint_is_stripped_keeps_user_script() {
        let thinking = concat!(
            "思考了一会儿…\n",
            "【内部调度提示 — 只给你自己看，不要写进给用户的回复】\n",
            "立即结束本轮回复，不要用 Start-Sleep 轮询…\n",
            "【给用户的回复】只说一句简短进度说明，例如「已派出 2 个子代理在后台审查，结果稍后自动汇总」。"
        );
        let got = strip_internal_scheduling(thinking);
        assert!(!got.contains("只给你自己看"), "内部指令不得泄漏：{got}");
        assert!(!got.contains("Start-Sleep"), "轮询细节不得泄漏：{got}");
        assert!(
            got.contains("已派出 2 个子代理"),
            "给用户的话术应保留：{got}"
        );
    }

    #[test]
    fn no_end_marker_strips_whole_segment() {
        let thinking = concat!(
            "前文…\n",
            "【内部调度提示 — 只给你自己看】禁止 Start-Sleep 轮询；批次完成后自动回填。"
        );
        assert_eq!(strip_internal_scheduling(thinking), "");
    }
}
