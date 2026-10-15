// =============================================================================
// SinoCode Core - 日志脱敏工具
// =============================================================================
// 借鉴 jcode 的日志脱敏设计，提供集中的敏感信息脱敏函数。
// 用于在写入 tracing 日志、错误链、调试输出前对敏感字段进行净化，避免
// access_token / api_key / client_secret 等密钥泄露到日志文件。
//
// 与 sinocode-models::provider::mask_url_secrets 互补：
// - mask_url_secrets：精细脱敏 URL 中的特定敏感参数（保留非敏感参数）
// - redact_url_queries：粗粒度脱敏整个 URL query（用于非结构化日志文本）
// - redact_auth_field：基于字段名关键词的脱敏（用于结构化字段）
// - sanitize_log_value：控制字符 + URL query 的综合净化
// =============================================================================

/// 基于字段名关键词脱敏。
///
/// 借鉴 jcode `redact_auth_field`：若字段名（不区分大小写）包含以下关键词之一，
/// 则将值替换为 `<redacted>`：
/// - `token`、`secret`、`key`、`credential`、`callback`
/// - `authorization`、`auth_code`、`oauth_code`
/// - `code_verifier`、`code_challenge`
///
/// 否则进入 [`sanitize_log_value`] 做控制字符与 URL query 净化。
///
/// # 示例
///
/// ```text
/// use sinocode_core::log_redact::redact_auth_field;
///
/// assert_eq!(redact_auth_field("api_key", "sk-secret"), "<redacted>");
/// assert_eq!(redact_auth_field("callback_url", "https://x.com/cb"), "<redacted>");
/// assert_eq!(redact_auth_field("exit_code", "0"), "0");
/// ```
///
/// 上述三种情况分别由 `mod tests::redacts_secret_like_fields` 与
/// `mod tests::keeps_non_secret_fields` 单测覆盖。此处改为 `text` 以避免
/// 每个 doctest 单独编译成 crate 在本机触发 Windows `ERROR_PIPE_BUSY`（Os code 231）。
pub fn redact_auth_field(key: &str, value: &str) -> String {
    let key = key.to_ascii_lowercase();
    // R13-REDACT-001 修复：原列表遗漏 password/passwd/pwd，导致含密码的字段
    // 走 sanitize_log_value 仅做 URL 脱敏+截断，真实密码值会原样写入日志。
    if key.contains("token")
        || key.contains("password")
        || key.contains("passwd")
        || key.contains("pwd")
        || key.contains("secret")
        || key.contains("key")
        || key.contains("credential")
        || key.contains("callback")
        || key.contains("authorization")
        || key.contains("auth_code")
        || key.contains("oauth_code")
        || key.contains("code_verifier")
        || key.contains("code_challenge")
    {
        return "<redacted>".to_string();
    }
    sanitize_log_value(value)
}

/// 净化日志值：替换控制字符 + 脱敏 URL query + 截断。
///
/// 借鉴 jcode `sanitize_log_value`：
/// 1. 将 `\n`、`\r`、`\t` 替换为空格，防止日志注入（换行伪造新日志条目）
/// 2. 调用 [`redact_url_queries`] 脱敏 URL 查询参数
/// 3. 截断到 160 字符（字符边界安全），避免单条日志过长
pub fn sanitize_log_value(value: &str) -> String {
    let value = value.replace(['\n', '\r', '\t'], " ");
    let value = redact_url_queries(&value);
    truncate_chars(&value, 160)
}

/// 脱敏 URL 查询参数。
///
/// **把 URL 的整段 query 抹成 `?<redacted>`**，不依赖参数名清单，因此能兜住
/// 清单里没有、以后也不会加进去的敏感参数。这正是 `mask_url_secrets` 的短板——
/// 它只认 `api_key`/`token` 等固定名单，Gemini 的 `key=` 曾因此把真实 API Key
/// 落进日志。代价是丢弃该 URL 的全部 query 参数（错误信息的可读性会下降）。
///
/// v1.0.418 修正实现：原实现按空格分词、只对**整词**以 `http://`/`https://`
/// 开头的 token 生效。但实际日志里 URL 极少是独立一词——常见形态是
/// `url=https://…`、`failed: https://…`、`("https://…")`，前缀粘着别的字符时
/// 原实现**完全失效**（接线到日志层时由回归测试暴露）。
///
/// 现改为在整串中扫描 scheme 出现位置；query 终点遇空白或常见包裹字符
/// （`"` `'` `)` `,` `}`）即止，以免把紧随的标点也吃掉。
///
/// **终止符里刻意不含 `>`**：脱敏标记本身就是 `?<redacted>`，若把 `>` 当终止符，
/// 第二次处理同一串时会停在 `<redacted` 之后、留下一个孤立的 `>`，
/// 导致脱敏不幂等（日志写入器每次 flush 都会调用，必须幂等）。
pub fn redact_url_queries(value: &str) -> String {
    /// query 段的终止字符：空白或常见包裹/分隔符。
    /// 多脱敏是安全方向，少脱敏才是风险；但吃掉标点会影响可读性。
    fn is_query_end(c: char) -> bool {
        c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ',' | '}')
    }

    let mut out = String::with_capacity(value.len());
    let mut cursor = 0usize;

    while cursor < value.len() {
        let rest = &value[cursor..];
        // "https://" 不包含 "http://"（"http" 之后是 's' 而非 ':'），
        // 故比较两者位置即可，无需额外处理重叠。
        let (scheme_len, found) = match (rest.find("https://"), rest.find("http://")) {
            (Some(p), Some(q)) if q < p => (7usize, Some(q)),
            (Some(p), _) => (8usize, Some(p)),
            (None, Some(q)) => (7usize, Some(q)),
            (None, None) => (0, None),
        };
        let Some(pos) = found else {
            out.push_str(rest);
            break;
        };

        out.push_str(&rest[..pos]);
        let url_start = cursor + pos;
        let after_scheme = url_start + scheme_len;

        let after = &value[after_scheme..];
        let Some(q_rel) = after.find('?') else {
            // 该 URL 没有 query，原样输出剩余全部
            out.push_str(&value[url_start..]);
            break;
        };
        // 若 '?' 之前已出现终止字符，说明这个 '?' 属于别的 token，不属于本 URL
        if after[..q_rel].chars().any(is_query_end) {
            out.push_str(&value[url_start..after_scheme]);
            cursor = after_scheme;
            continue;
        }

        let q_start = after_scheme + q_rel;
        let q_end = value[q_start..]
            .find(is_query_end)
            .map(|p| q_start + p)
            .unwrap_or(value.len());

        out.push_str(&value[url_start..q_start]);
        out.push_str("?<redacted>");
        cursor = q_end;
    }

    out
}

/// 字符边界安全的截断（内部辅助函数）。
///
/// 等价于 `sinocode_core::util::truncate_str`，但本模块为避免循环依赖
/// 内部使用而单独实现。截断到 `max_chars` 个 Unicode 标量值。
fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secret_like_fields() {
        assert_eq!(redact_auth_field("api_key", "sk-secret"), "<redacted>");
        assert_eq!(redact_auth_field("access_token", "abc123"), "<redacted>");
        assert_eq!(redact_auth_field("client_secret", "s"), "<redacted>");
        assert_eq!(
            redact_auth_field("callback_url", "https://example.com/?code=secret"),
            "<redacted>"
        );
        assert_eq!(
            redact_auth_field("authorization", "Bearer xxx"),
            "<redacted>"
        );
        assert_eq!(redact_auth_field("code_verifier", "xyz"), "<redacted>");
    }

    #[test]
    fn keeps_non_secret_fields() {
        assert_eq!(redact_auth_field("exit_code", "0"), "0");
        assert_eq!(
            redact_auth_field("env_var", "OPENAI_API_KEY"),
            "OPENAI_API_KEY"
        );
        assert_eq!(redact_auth_field("input_len", "42"), "42");
        assert_eq!(redact_auth_field("provider", "openai"), "openai");
        // 注意：包含 "key" 子串的字段名也会被脱敏（如 keyboat），这是
        // jcode 的启发式行为，接受这种保守倾向以避免漏脱敏。
    }

    #[test]
    fn sanitizes_control_characters() {
        assert_eq!(
            sanitize_log_value("line1\nline2\ttabbed\rcarriage"),
            "line1 line2 tabbed carriage"
        );
    }

    #[test]
    fn sanitizes_url_queries() {
        assert_eq!(
            sanitize_log_value("failed https://login.example.com/cb?code=secret&state=abc"),
            "failed https://login.example.com/cb?<redacted>"
        );
    }

    #[test]
    fn sanitize_truncates_long_values() {
        let long = "a".repeat(200);
        let result = sanitize_log_value(&long);
        assert_eq!(result.chars().count(), 160);
    }

    #[test]
    fn redact_url_queries_preserves_non_url_tokens() {
        assert_eq!(
            redact_url_queries("visit https://x.com/a?b=c now"),
            "visit https://x.com/a?<redacted> now"
        );
        assert_eq!(redact_url_queries("plain text no url"), "plain text no url");
    }

    #[test]
    fn redact_url_queries_handles_multiple_urls() {
        assert_eq!(
            redact_url_queries("https://a.com/x?y=1 https://b.com/z?w=2"),
            "https://a.com/x?<redacted> https://b.com/z?<redacted>"
        );
    }

    #[test]
    fn diagnostic_field_names_not_redacted() {
        // 借鉴 jcode：守护诊断字段名不被误脱敏
        for name in [
            "env_var",
            "input_len",
            "optional",
            "session_provider",
            "routes_in",
            "by_provider",
            "requested_model",
            "route_provider",
        ] {
        assert_eq!(
            redact_auth_field(name, "value"),
            "value",
            "diagnostic field `{name}` should not be redacted",
        );
        }
    }

    // =================================================================
    // v1.0.418：redact_url_queries 重写后的回归
    // =================================================================

    #[test]
    fn redacts_url_glued_to_other_text() {
        // 原实现只处理"整词以 scheme 开头"，以下三种真实日志形态全部漏脱敏。
        // 这是接线到日志层时由 CLI 侧回归测试暴露出来的实际缺陷。
        for input in [
            "url=https://api.example.com/v1/models?key=SECRET",
            "request to https://api.example.com/v1?key=SECRET failed",
            r#"called ("https://api.example.com/v1?key=SECRET")"#,
        ] {
            let out = redact_url_queries(input);
            assert!(
                !out.contains("SECRET"),
                "粘连形态必须脱敏，否则真实 Key 会落盘。input={} out={}",
                input,
                out
            );
            assert!(
                out.contains("?<redacted>"),
                "应保留 scheme 与路径，input={} out={}",
                input,
                out
            );
        }
    }

    #[test]
    fn preserves_url_without_query() {
        for input in [
            "see https://example.com/docs for details",
            "http://localhost:8080/health",
        ] {
            assert_eq!(redact_url_queries(input), input, "无 query 的 URL 不应改动");
        }
    }

    #[test]
    fn redacts_up_to_delimiter_not_beyond() {
        // query 终点应在空白/包裹符处停住，不能把后面的正文或标点一起吃掉
        assert_eq!(
            redact_url_queries("GET https://h.io/v1?a=1&b=2 done"),
            "GET https://h.io/v1?<redacted> done"
        );
        assert_eq!(
            redact_url_queries(r#"("https://h.io/v1?a=1")"#),
            r#"("https://h.io/v1?<redacted>")"#
        );
    }

    #[test]
    fn handles_multiple_urls_in_one_line() {
        let out = redact_url_queries("a https://a.io/x?k=1 b https://b.io/y?k=2 c");
        assert!(!out.contains("k=1"), "第一个 URL 应脱敏: {}", out);
        assert!(!out.contains("k=2"), "第二个 URL 应脱敏: {}", out);
        assert!(out.contains("a https://a.io/x?<redacted> b "), "实际: {}", out);
        assert!(out.ends_with(" c"), "尾部正文应保留: {}", out);
    }

    #[test]
    fn leaves_question_mark_of_unrelated_token_alone() {
        // "http://" 后面没有 '?' 时不应把更后面的 '?' 误当成本 URL 的 query
        let input = "http://host/path then what? yes";
        assert_eq!(redact_url_queries(input), input);
    }

    #[test]
    fn preserves_multibyte_and_is_idempotent() {
        let input = "前缀中文 https://h.io/v1?token=秘密 后缀中文";
        let once = redact_url_queries(input);
        assert!(!once.contains("秘密"), "query 应被脱敏: {}", once);
        assert!(once.contains("前缀中文"), "前缀中文应保留: {}", once);
        assert!(once.contains("后缀中文"), "后缀中文应保留: {}", once);
        let twice = redact_url_queries(&once);
        assert_eq!(once, twice, "脱敏应幂等");
    }
}
