// =============================================================================
// SinoCode Core - 当前任务精简标题（TUI 终端标题 / GUI 窗口标题共用）
// =============================================================================
//
// 借鉴 DSH `session-title` 的**确定性 fallback**（清理控制字符 → 折叠空白 →
// 取首句 → 按上限截断）：不额外调用模型，不占推理 token，窗口标题在用户发出
// 消息的瞬间就能更新。
//
// 上限口径（用户指定）：最多 12 个汉字 **或** 25 个英文字母（含空格）。
// 用「显示单元」统一：ASCII 字符 = 1 单元，非 ASCII（汉字等）= 2 单元，
// 预算 25 单元 → 12 汉字（24）或 25 个英文字符，二者都满足。
// =============================================================================

/// 标题最大显示单元数：ASCII 1 / 非 ASCII 2。
pub const MAX_TITLE_UNITS: usize = 25;

/// 计算显示单元数（与标题截断同一口径）。
pub fn title_units(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

/// 去掉控制字符与 OSC/CSI 残留，折叠空白为单空格。
fn clean(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pending_space = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        // 完整吃掉 OSC（ESC ] ... BEL / ST）与 CSI（ESC [ ... 结束符），
        // 否则 `]0;old` 这类残留会混入标题，甚至被当成句读截断。
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some(']') => {
                    chars.next(); // ']'
                    for c in chars.by_ref() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            let _ = chars.next(); // ST 的 '\'
                            break;
                        }
                    }
                }
                Some('[') => {
                    chars.next(); // '['
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        // 换行是句子边界（取首句规则），保留为句读符号；在 first_sentence
        // 处被截断，不会出现在最终标题里。其余控制字符（含 \r）一律丢弃。
        if ch == '\n' {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push('。');
            continue;
        }
        if ch.is_control() {
            continue;
        }
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out.trim().to_string()
}

const POLITE_PREFIXES: &[&str] = &["请帮我", "麻烦帮我", "帮我", "请", "麻烦", "帮忙"];

/// 取首句：中句读立即断；英文 `. ! ?` 只在句末（后接空白或结尾）断，
/// 否则 `v1.0.2 的构建失败` 会被截成 `v1`。
fn first_sentence(input: &str) -> &str {
    for (i, ch) in input.char_indices() {
        if matches!(ch, '。' | '！' | '？' | '；' | ';' | '\n') {
            return input[..i].trim();
        }
        if matches!(ch, '.' | '!' | '?') {
            let after = &input[i + ch.len_utf8()..];
            if after.is_empty() || after.chars().next().is_some_and(char::is_whitespace) {
                return input[..i].trim();
            }
        }
    }
    input.trim()
}

/// 从用户输入推导当前任务的精简描述。
///
/// 规则：控制字符清理 → 取第一句（中英文句末/换行）→ 去客套前缀 →
/// 按显示单元截断（UTF-8 字符边界安全）。空输入返回「新任务」。
pub fn derive_task_title(input: &str) -> String {
    let cleaned = clean(input);
    if cleaned.is_empty() {
        return "新任务".to_string();
    }

    // 首句：标点或换行后的一段就是当前任务，后面的约束/补充不进标题。
    let first = first_sentence(&cleaned);

    let mut text = first;
    for prefix in POLITE_PREFIXES {
        if let Some(rest) = text.strip_prefix(prefix) {
            let rest = rest.trim_start_matches([':', '：', '，', ',', ' ']);
            if !rest.is_empty() {
                text = rest;
            }
            break;
        }
    }

    let mut used = 0usize;
    let mut out = String::with_capacity(text.len());
    let mut hit_limit = false;
    for ch in text.chars() {
        let units = if ch.is_ascii() { 1 } else { 2 };
        if used + units > MAX_TITLE_UNITS {
            hit_limit = true;
            break;
        }
        out.push(ch);
        used += units;
    }
    // 英文/混合文本不要在**单词中间**截断：只有截断处两侧都是 ASCII 单词字符
    // 时才回退到上一个空格。中文按显示单元逐字截断即可；此前无条件 rfind(' ')
    // 会把「修复 v1.0.2 的构建失败问题」砍成「修复 v1.0.2」，丢掉真正的任务描述。
    if hit_limit && out.contains(' ') {
        let cut_inside_ascii_word = text
            .chars()
            .nth(out.chars().count())
            .is_some_and(|c| c.is_ascii_alphanumeric())
            && out
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if cut_inside_ascii_word {
            if let Some(pos) = out.rfind(' ') {
                if pos > 0 {
                    out.truncate(pos);
                }
            }
        }
    }
    let title = out.trim_end().to_string();
    if title.is_empty() {
        "新任务".to_string()
    } else {
        title
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_title_within_twelve_characters() {
        let title = derive_task_title("请帮我修复登录接口的空指针崩溃问题，并补充回归测试");
        assert_eq!(title, "修复登录接口的空指针崩溃");
        assert!(title_units(&title) <= MAX_TITLE_UNITS);
        assert!(title.chars().count() <= 12);
    }

    #[test]
    fn english_title_within_twenty_five_characters() {
        let title = derive_task_title("Fix the login bug in the auth module. Then run tests.");
        assert!(title.chars().count() <= 25, "{title}");
        assert!(title_units(&title) <= MAX_TITLE_UNITS);
        assert!(title.starts_with("Fix the login"));
        assert_eq!(title, "Fix the login bug in the", "英文不应在单词中间截断");
    }

    #[test]
    fn mixed_title_and_controls_are_cleaned() {
        let title = derive_task_title("\x1b]0;old\x07请帮我 review 认证模块\n并修复问题");
        assert!(title.contains("review"));
        assert!(!title.chars().any(|c| c.is_control()));
        assert!(title_units(&title) <= MAX_TITLE_UNITS);
    }

    #[test]
    fn version_numbers_are_not_cut_at_the_dot() {
        let title = derive_task_title("帮我修复 v1.0.2 的构建失败问题");
        assert!(
            title.contains("v1.0.2"),
            "版本号不应被句读规则切断: {title}"
        );
        // 不能因为混排空格就回退到「修复 v1.0.2」，丢掉真正的任务描述。
        assert!(
            title.contains("构建失败"),
            "混排标题不应在 ASCII 单词边界被过度截断: {title}"
        );
    }

    #[test]
    fn newline_breaks_first_sentence() {
        let title = derive_task_title("修复登录崩溃\n补充回归测试");
        assert_eq!(title, "修复登录崩溃");
        assert!(!title.contains("补充"));
    }

    #[test]
    fn empty_input_gets_placeholder() {
        assert_eq!(derive_task_title("   \n\t "), "新任务");
    }
}
