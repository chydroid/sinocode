// =============================================================================
// SinoCode Core - 通用工具函数
// =============================================================================
// 借鉴 jcode 的 util 设计，提供跨模块复用的通用工具函数。
// =============================================================================

/// 格式化 anyhow 错误，保留完整的 cause chain。
///
/// 借鉴 jcode `format_error_chain`：遍历 `anyhow::Error` 的 cause chain，
/// 去重并 trim 空串，最终以 `: ` 拼接。避免仅展示最外层 context 而丢失
/// 上游可操作细节（如 HTTP status/body）。
///
/// # 示例
///
/// ```text
/// use sinocode_core::util::format_error_chain;
///
/// let err = anyhow::anyhow!("HTTP 400: invalid argument")
///     .context("provider call failed");
/// assert_eq!(
///     format_error_chain(&err),
///     "provider call failed: HTTP 400: invalid argument"
/// );
/// ```
///
/// 该示例行为由 `mod tests::format_error_chain_includes_nested_causes` 单测覆盖，
/// 此处改为 `text` 以避免每个 doctest 单独编译成 crate 在本机触发
/// Windows `ERROR_PIPE_BUSY`（Os code 231）导致编译失败。
pub fn format_error_chain(err: &anyhow::Error) -> String {
    let mut parts = Vec::new();
    for cause in err.chain() {
        let text = cause.to_string();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        // 去重：若与上一条完全相同则跳过（anyhow context 常出现重复消息）
        if parts.last().is_some_and(|prev: &String| prev == trimmed) {
            continue;
        }
        parts.push(trimmed.to_string());
    }

    match parts.len() {
        0 => "unknown error".to_string(),
        1 => parts.remove(0),
        _ => parts.join(": "),
    }
}

/// 字符边界安全的字符串截断。
///
/// 借鉴 jcode `truncate_str`：按字符（而非字节）截断，避免切到多字节字符
/// 中间产生乱码。返回的字符串长度不超过 `max_chars` 个字符。
pub fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

/// 为日志截断字符串，附带原始长度标记。
///
/// 借鉴 jcode `truncate_for_log`：当字符串超出 `max_chars` 时，截断后追加
/// `… [N chars total]` 标记原始长度，便于日志排查。字符边界安全。
pub fn truncate_for_log(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let truncated: String = value.chars().take(max_chars).collect();
    format!("{}… [{} chars total]", truncated, value.chars().count())
}

/// 简单的 token 数估算（已废弃）。
///
/// R10-DEEP-021: 项目中存在 4 套 token 计数实现，本函数是其中最简陋的
/// `chars / 4` 版本，在中文/代码场景下严重低估（中文每字符约 1.5 token，
/// 而非 0.25），导致依赖它的启发式判断失效。
///
/// 现已废弃，委托给 `token_counter::TokenCounter::count_tokens`（BPE 模拟）
/// 统一实现。新代码应直接使用 `TokenCounter::count_tokens`。
///
/// # 已知调用方
///
/// 当前无外部调用方（仅 doctest 和单元测试引用），保留是为了向后兼容。
#[deprecated(note = "使用 `token_counter::TokenCounter::count_tokens` 代替")]
pub fn estimate_tokens(s: &str) -> usize {
    crate::token_counter::TokenCounter::count_tokens(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_error_chain_includes_nested_causes() {
        let err = anyhow::anyhow!("HTTP 400: invalid argument").context("provider call failed");
        assert_eq!(
            format_error_chain(&err),
            "provider call failed: HTTP 400: invalid argument"
        );
    }

    #[test]
    fn format_error_chain_deduplicates_repeated_messages() {
        let err = anyhow::anyhow!("same").context("same");
        assert_eq!(format_error_chain(&err), "same");
    }

    #[test]
    fn format_error_chain_handles_empty_chain() {
        // 构造一个 trim 后为空的错误消息
        let err = anyhow::anyhow!("   ");
        assert_eq!(format_error_chain(&err), "unknown error");
    }

    #[test]
    fn truncate_str_respects_char_boundaries() {
        // 中文每字符 3 字节，确保不切到字节中间
        let s = "你好世界测试";
        assert_eq!(truncate_str(s, 3), "你好世");
        assert_eq!(truncate_str(s, 10), s);
    }

    #[test]
    fn truncate_for_log_appends_original_length() {
        let s = "abcdefghij"; // 10 chars
        assert_eq!(truncate_for_log(s, 5), "abcde… [10 chars total]");
        assert_eq!(truncate_for_log(s, 20), s);
    }

    #[test]
    fn token_counter_counts_reasonably() {
        // token 计数统一走 TokenCounter::count_tokens（历史 estimate_tokens 已废弃）
        let s = "hello world";
        assert!(
            crate::token_counter::TokenCounter::count_tokens(s) > 0,
            "英文 token 计数应 > 0"
        );
        // 中文应给出更准确的计数（每字符约 1.5 token，4 字符约 6-8 token）
        let cn = "你好世界";
        let cn_tokens = crate::token_counter::TokenCounter::count_tokens(cn);
        assert!(
            cn_tokens >= 5,
            "中文 token 计数应 >= 5（每字符约 1.5 token），实际: {}",
            cn_tokens
        );
    }
}
