// =============================================================================
// SinoCode Core - 会话名 AI 概括（长首条指令 → 短会话名）
// =============================================================================
//
// 需求（2026-11-30，借鉴主流 AI Agent 的会话命名做法；同日按用户反馈调整字数）：
// - 首条用户指令**超过 30 个汉字或 60 个英文字母**时，不再用原文截取，
//   而是让模型把用户意图概括成短名：**15~25 个汉字或 30~50 个英文字母**；
// - 在**首轮回复完成后**确定会话名（GUI 首轮 Completed 保存后调用，
//   CLI/TUI 在轮次收尾落盘后调用，三端同一口径）；
// - 短指令（未超限）保持既有行为：原文（折叠空白后）直接作会话名。
//
// 本模块只做**纯函数**部分：超限判定、提示词构建、模型输出清洗与长度兜底。
// 真正的模型调用由 GUI（maybe_auto_title_session）与 CLI/TUI
// （session_auto_title::auto_title_after_first_turn）经 gated 直连口发起，
// 失败时保留既有截取标题，绝不阻塞首轮收尾。
//
// 长度口径与 task_title 一致用「显示单元」：ASCII = 1、非 ASCII = 2。
// - 触发阈值 60 单元 → 30 个汉字（60）或 60 个英文字符，超过才概括；
// - 名字上限 50 单元 → 25 个汉字（50）或 50 个英文字符（区间上沿）；
// - 下限（15 汉字 / 30 英文）是**提示词目标**：模型输出偏短时照常接受
//   （短名可用，不能因偏短丢弃整个命名），只做上限硬截断。

use crate::task_title::title_units;

/// 触发 AI 概括的输入长度阈值（显示单元）：30 汉字 / 60 英文字符。
pub const AI_SUMMARY_TRIGGER_UNITS: usize = 60;

/// 会话名最大显示单元数（25 汉字 / 50 英文字符，名字长度区间上沿）。
pub const MAX_SESSION_TITLE_UNITS: usize = 50;

/// 首条指令是否需要 AI 概括：显示单元超过触发阈值即超限。
///
/// 例：31 个汉字（62 单元）→ true；30 个汉字（60）→ false；
/// 61 个英文字母 → true；60 个 → false。
pub fn needs_ai_summary(first_user_text: &str) -> bool {
    let one_line = first_user_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    title_units(&one_line) > AI_SUMMARY_TRIGGER_UNITS
}

/// 构建「概括会话名」的一次性推理提示词（system + user 两段）。
///
/// 只传首条指令原文，不带工具结果/回复——会话名概括的是**用户的意图**。
pub fn summary_messages(first_user_text: &str) -> (String, String) {
    let system = "你是会话命名助手。把用户的首条指令概括成一个简短的会话名称。\n\
要求：\n\
1. 抓住核心任务意图，保留关键对象/模块名\n\
2. 中文用 15 到 25 个汉字；英文用 30 到 50 个字符（含空格）\n\
3. 使用与用户指令相同的语言\n\
4. 只输出名称本身：不加引号、标点结尾、解释或前后缀\n\
5. 不要换行"
        .to_string();
    (system, first_user_text.to_string())
}

/// 清洗模型输出并按上限截断，得到可落盘的会话名。
///
/// - 折叠空白为单行；剥掉模型偶发输出的包裹引号/书名号/代码反引号；
/// - 去掉结尾句读（。．.!！?？；;）；
/// - 按显示单元上限截断（英文不在单词中间断，口径同 task_title）；
/// - 下限不硬卡：偏短但非空的名字照常接受（提示词已引导目标区间）；
/// - 清洗后为空返回 `None`（调用方保留既有截取标题）。
pub fn sanitize_ai_title(raw: &str) -> Option<String> {
    let one_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = one_line
        .trim()
        .trim_matches(['"', '\'', '`', '「', '」', '『', '』', '《', '》', '“', '”'])
        .trim()
        .trim_end_matches(['。', '．', '.', '!', '！', '?', '？', '；', ';', '，', ','])
        .trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut used = 0usize;
    let mut out = String::with_capacity(trimmed.len());
    let mut hit_limit = false;
    for ch in trimmed.chars() {
        let units = if ch.is_ascii() { 1 } else { 2 };
        if used + units > MAX_SESSION_TITLE_UNITS {
            hit_limit = true;
            break;
        }
        out.push(ch);
        used += units;
    }
    // 英文不在单词中间截断（同 task_title 的判定）：截断处两侧都是 ASCII
    // 单词字符时回退到上一个空格。
    if hit_limit && out.contains(' ') {
        let cut_inside_ascii_word = trimmed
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
        None
    } else {
        Some(title)
    }
}

/// 标题是否仍是「自动命名」（可被 AI 概括替换）。
///
/// 三端（GUI / REPL / TUI）落盘时写入的自动标题形态各不相同，任何一处漏认
/// 都会把「自动截取」误判成「用户人工命名」而静默跳过改名：
/// - `raw_take50`：对**原始首条消息**按字符 take(50)（GUI send_message、
///   REPL 轮次落盘）；
/// - `folded_take50`：折叠空白后 take(50)（REPL 轮次落盘）；
/// - `folded_take48_ellipsis`：折叠空白后 take(48) + `…`（存储层
///   `title_from_messages`）；
/// - 随机可记忆名（`memorable_name`，惰性落盘的空壳会话旧名）。
///
/// 其余（用户 `/name`、`/save <标题>`、AI 已概括过的短名）一律视为人工命名，
/// 返回 false，绝不覆盖。
pub fn title_is_auto(
    title: Option<&str>,
    first_user_message: &str,
    cleaned_first_message: &str,
) -> bool {
    let Some(t) = title else {
        return true;
    };
    if crate::memorable_name::is_memorable_name(t) {
        return true;
    }
    let raw_trunc: String = first_user_message.chars().take(50).collect();
    if t == raw_trunc {
        return true;
    }
    let one_line = cleaned_first_message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let folded50: String = one_line.chars().take(50).collect();
    if t == folded50 {
        return true;
    }
    let mut folded48: String = one_line.chars().take(48).collect();
    if one_line.chars().count() > 48 {
        folded48.push('…');
    }
    t == folded48
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_thirty_chinese_chars() {
        let thirty = "汉".repeat(30);
        assert!(!needs_ai_summary(&thirty), "30 个汉字不超限");
        let thirty_one = "汉".repeat(31);
        assert!(needs_ai_summary(&thirty_one), "31 个汉字超限");
    }

    #[test]
    fn threshold_sixty_ascii_chars() {
        let sixty = "a".repeat(60);
        assert!(!needs_ai_summary(&sixty), "60 个英文字符不超限");
        let sixty_one = "a".repeat(61);
        assert!(needs_ai_summary(&sixty_one), "61 个英文字符超限");
    }

    #[test]
    fn threshold_counts_folded_whitespace() {
        // 多行/多空格折叠成单行后再判定（与截取标题同口径）
        assert!(!needs_ai_summary("修复登录崩溃\n补充回归测试"));
        // 37 个汉字（74 单元）> 60 → 超限
        assert!(needs_ai_summary(
            "请帮我修复登录接口在并发场景下偶发的空指针崩溃问题，并补充完整的回归测试用例"
        ));
        // 25 个汉字（50 单元）≤ 60 → 不超限（旧阈值 40 时会误触发）
        assert!(!needs_ai_summary(
            "修复登录接口在并发场景下偶发的空指针崩溃问题"
        ));
    }

    #[test]
    fn sanitize_keeps_short_clean_title() {
        assert_eq!(
            sanitize_ai_title("修复登录接口空指针崩溃"),
            Some("修复登录接口空指针崩溃".to_string())
        );
    }

    #[test]
    fn sanitize_accepts_below_target_range() {
        // 下限是提示词目标，不硬卡：偏短但非空的名字照常接受
        assert_eq!(
            sanitize_ai_title("修复登录崩溃"),
            Some("修复登录崩溃".to_string())
        );
        assert_eq!(
            sanitize_ai_title("Fix login crash"),
            Some("Fix login crash".to_string())
        );
    }

    #[test]
    fn sanitize_strips_wrapping_quotes_and_trailing_punct() {
        assert_eq!(
            sanitize_ai_title("「修复登录崩溃问题。」"),
            Some("修复登录崩溃问题".to_string())
        );
        assert_eq!(
            sanitize_ai_title("\"Fix login crash\""),
            Some("Fix login crash".to_string())
        );
        assert_eq!(
            sanitize_ai_title("  `优化构建速度`\n"),
            Some("优化构建速度".to_string())
        );
    }

    #[test]
    fn sanitize_folds_multiline_output() {
        assert_eq!(
            sanitize_ai_title("修复登录崩溃\n并补充测试"),
            Some("修复登录崩溃 并补充测试".to_string())
        );
    }

    #[test]
    fn sanitize_truncates_overlong_chinese_to_budget() {
        let long = "汉".repeat(40);
        let title = sanitize_ai_title(&long).expect("非空");
        assert_eq!(title.chars().count(), 25, "上限 25 个汉字");
        assert!(title_units(&title) <= MAX_SESSION_TITLE_UNITS);
    }

    #[test]
    fn sanitize_truncates_english_without_mid_word_cut() {
        let long =
            "Refactor the authentication module and add comprehensive regression tests for it";
        let title = sanitize_ai_title(long).expect("非空");
        assert!(title_units(&title) <= MAX_SESSION_TITLE_UNITS, "{title}");
        assert!(long.starts_with(&title), "{title}");
        // 截断处不得落在单词中间：若截断点末字符是 ASCII 单词字符，
        // 原文紧随其后的字符必须不是单词字符（即恰好断在词边界）。
        if title
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            let next = long[title.len()..].chars().next();
            assert!(
                next.is_none_or(|c| !c.is_ascii_alphanumeric()),
                "截断落在单词中间: {title}"
            );
        }
    }

    #[test]
    fn sanitize_empty_returns_none() {
        assert_eq!(sanitize_ai_title(""), None);
        assert_eq!(sanitize_ai_title("  \n\t "), None);
        assert_eq!(sanitize_ai_title("「」"), None);
        assert_eq!(sanitize_ai_title("。。"), None);
    }

    #[test]
    fn summary_messages_carry_original_instruction() {
        let (system, user) = summary_messages("请修复登录崩溃并补充测试");
        assert!(system.contains("15 到 25 个汉字"));
        assert!(system.contains("30 到 50 个字符"));
        assert_eq!(user, "请修复登录崩溃并补充测试");
    }

    /// 三端落盘写入的自动标题形态都必须被识别为「可改名」：漏认任何一种，
    /// 该端就会把自动截取误判成人工命名而永不更新会话名。
    #[test]
    fn title_is_auto_recognizes_all_auto_shapes() {
        let long = "请帮我修复登录接口在并发场景下偶发的空指针崩溃问题，并补充完整的回归测试用例，还要覆盖多窗口与会话恢复场景";
        let cleaned = strip_for(long);
        // 无标题（惰性落盘的空壳）：可改名
        assert!(title_is_auto(None, long, &cleaned));
        // raw take(50)
        assert!(title_is_auto(
            Some(&long.chars().take(50).collect::<String>()),
            long,
            &cleaned
        ));
        // folded take(50)
        assert!(title_is_auto(
            Some(&cleaned.chars().take(50).collect::<String>()),
            long,
            &cleaned
        ));
        // folded take(48) + …
        assert!(title_is_auto(
            Some(&format!(
                "{}…",
                cleaned.chars().take(48).collect::<String>()
            )),
            long,
            &cleaned
        ));
        // 随机可记忆名
        let name = crate::memorable_name::memorable_name_from_session_id("session_x");
        assert!(title_is_auto(Some(&name), long, &cleaned));
    }

    #[test]
    fn title_is_auto_rejects_user_named_and_ai_named() {
        let long = "请帮我修复登录接口在并发场景下偶发的空指针崩溃问题，并补充完整的回归测试用例";
        let cleaned = strip_for(long);
        // 用户 /name、/save <标题>
        assert!(!title_is_auto(Some("我的登录修复任务"), long, &cleaned));
        // AI 已概括过的短名（非自动截取形态）
        assert!(!title_is_auto(Some("修复登录并发崩溃"), long, &cleaned));
    }

    /// 与 GUI 侧 strip_retrieved_context_blocks + 折叠空白同口径的测试辅助。
    fn strip_for(text: &str) -> String {
        str::replace(text, "  ", " ")
    }
}
