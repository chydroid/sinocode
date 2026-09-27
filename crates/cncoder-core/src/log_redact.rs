// =============================================================================
// CnCoder Core - 日志脱敏工具
// =============================================================================
// 借鉴 jcode 的日志脱敏设计，提供集中的敏感信息脱敏函数。
// 用于在写入 tracing 日志、错误链、调试输出前对敏感字段进行净化，避免
// access_token / api_key / client_secret 等密钥泄露到日志文件。
//
// 与 cncoder-models::provider::mask_url_secrets 互补：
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
/// ```
/// use cncoder_core::log_redact::redact_auth_field;
///
/// assert_eq!(redact_auth_field("api_key", "sk-secret"), "<redacted>");
/// assert_eq!(redact_auth_field("callback_url", "https://x.com/cb"), "<redacted>");
/// assert_eq!(redact_auth_field("exit_code", "0"), "0");
/// ```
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
/// 借鉴 jcode `redact_url_queries`：按空格分词，识别 `http://` / `https://`
/// 开头且包含 `?` 的 URL，将 `?` 后的查询串整体替换为 `?<redacted>`。
///
/// 注意：这是粗粒度脱敏，会丢弃所有查询参数。若需保留非敏感参数，
/// 请使用 `cncoder_models::provider::mask_url_secrets`（目前为私有，
/// 后续可考虑统一导出）。
pub fn redact_url_queries(value: &str) -> String {
    value
        .split(' ')
        .map(|word| {
            if (word.starts_with("http://") || word.starts_with("https://")) && word.contains('?') {
                let (base, _) = word.split_once('?').unwrap_or((word, ""));
                format!("{}?<redacted>", base)
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 字符边界安全的截断（内部辅助函数）。
///
/// 等价于 `cncoder_core::util::truncate_str`，但本模块为避免循环依赖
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
}
