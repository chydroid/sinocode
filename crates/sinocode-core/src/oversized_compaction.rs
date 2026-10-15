// =============================================================================
// SinoCode Core - 超限压缩恢复 (Oversized Compaction Recovery)
// =============================================================================
// 借鉴 jcode `oversized_compaction.rs`：
// - 从 provider 的 context_length_exceeded 错误消息中解析实际 token 数和限制数
// - 计算溢出比例，指导压缩策略（保留更少消息、截断超大 tool_result）
// - 提供诊断信息，让用户了解压缩原因和效果
//
// 解决的问题：
//   现有 is_context_limit_error 只检测是否超限，不解析具体 token 数。
//   当实际 token 远超限制（如 2x）时，普通压缩（保留 4 条）可能仍然超限，
//   导致反复重试浪费 token。本模块提供精确的 token 数信息，支持定向压缩。
//
// OpenAI 错误消息格式示例：
//   "This model's maximum context length is 8192 tokens. However, your messages
//    resulted in 12345 tokens."
//   "This model's maximum context length is 8192 tokens. However, your messages
//    resulted in 12345 tokens. Please reduce the length of the messages."
// =============================================================================

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

/// 从错误消息中解析出的超限信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OversizedCompactionInfo {
    /// 模型最大上下文长度（token）
    pub max_tokens: u64,
    /// 实际请求的 token 数
    pub actual_tokens: u64,
    /// 溢出比例 = actual_tokens / max_tokens（如 1.5 表示超限 50%）
    pub overflow_ratio: f64,
    /// 建议保留的最近消息数（溢出越多，保留越少）
    pub suggested_keep_recent: usize,
}

/// 默认保留的最近消息数
const DEFAULT_KEEP_RECENT: usize = 4;
/// 最少保留的最近消息数（即使严重超限也保留 2 条，保证上下文连贯）
const MIN_KEEP_RECENT: usize = 2;
/// 严重超限阈值（actual_tokens > 1.5x max_tokens）
const SEVERE_OVERFLOW_RATIO: f64 = 1.5;
/// 极端超限阈值（actual_tokens > 2.0x max_tokens），需要最激进的压缩
const EXTREME_OVERFLOW_RATIO: f64 = 2.0;

/// 从错误消息中解析超限信息
///
/// 支持多种 provider 的错误消息格式：
/// - OpenAI: "maximum context length is 8192 tokens... resulted in 12345 tokens"
/// - 通用数字模式：包含两个 token 数字的错误消息
///
/// # 返回
/// - `Some(OversizedCompactionInfo)`: 解析成功
/// - `None`: 无法解析（错误消息格式不匹配）
pub fn parse_oversized_error(err_str: &str) -> Option<OversizedCompactionInfo> {
    let lower = err_str.to_ascii_lowercase();

    // 尝试匹配 "maximum context length is N tokens" 和 "resulted in M tokens"
    // 这是 OpenAI 的标准错误格式
    let max_tokens = extract_token_number(&lower, "maximum context length is")?;
    let actual_tokens = extract_token_number(&lower, "resulted in")
        .or_else(|| extract_token_number(&lower, "result in"))
        .or_else(|| extract_token_number(&lower, "tokens long"))?;

    if max_tokens == 0 || actual_tokens == 0 {
        return None;
    }

    // R8-BUG-012 修复：添加合理性校验。
    // 超限错误意味着 actual_tokens > max_tokens。若解析到 actual <= max，
    // 说明提取了错误的数字（如 "tokens long" 回退分支匹配到了 max_tokens 的数字），
    // 返回 None 让调用方走默认压缩路径，避免基于错误数据做激进压缩。
    if actual_tokens <= max_tokens {
        warn!(
            "解析超限错误但 actual({}) <= max({})，可能提取了错误数字，跳过定向压缩",
            actual_tokens, max_tokens
        );
        return None;
    }

    let overflow_ratio = actual_tokens as f64 / max_tokens as f64;
    let suggested_keep_recent = compute_keep_recent(overflow_ratio);

    let info = OversizedCompactionInfo {
        max_tokens,
        actual_tokens,
        overflow_ratio,
        suggested_keep_recent,
    };

    debug!(
        "解析超限错误: actual={}, max={}, ratio={:.2}, suggested_keep={}",
        info.actual_tokens, info.max_tokens, info.overflow_ratio, info.suggested_keep_recent
    );

    Some(info)
}

/// 从文本中提取 "prefix N tokens" 模式中的数字 N
///
/// 例如："maximum context length is 8192 tokens" → 8192
fn extract_token_number(text: &str, prefix: &str) -> Option<u64> {
    let pos = text.find(prefix)?;
    let after_prefix = &text[pos + prefix.len()..];

    // 跳过空格，提取连续数字
    let trimmed = after_prefix.trim_start();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();

    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

/// 根据溢出比例计算建议保留的最近消息数
///
/// - ratio <= 1.0: 未超限（理论上不会到这里），保留默认 4 条
/// - 1.0 < ratio <= 1.5: 轻微超限，保留 4 条
/// - 1.5 < ratio <= 2.0: 中度超限，保留 3 条
/// - ratio > 2.0: 严重超限，保留 2 条（最少）
fn compute_keep_recent(overflow_ratio: f64) -> usize {
    if overflow_ratio > EXTREME_OVERFLOW_RATIO {
        // ratio > 2.0
        MIN_KEEP_RECENT
    } else if overflow_ratio > SEVERE_OVERFLOW_RATIO {
        // 1.5 < ratio <= 2.0
        MIN_KEEP_RECENT + 1
    } else {
        // ratio <= 1.5
        DEFAULT_KEEP_RECENT
    }
}

/// 判断是否为严重超限（需要更激进的压缩）
///
/// 当 actual_tokens 超过 max_tokens 的 1.5 倍时，普通压缩可能不够，
/// 需要截断超大的 tool_result 或移除更多历史消息。
pub fn is_severe_oversize(info: &OversizedCompactionInfo) -> bool {
    info.overflow_ratio > SEVERE_OVERFLOW_RATIO
}

/// 生成诊断消息（用于发送给前端和日志）
pub fn diagnostic_message(info: &OversizedCompactionInfo) -> String {
    let severity = if is_severe_oversize(info) {
        "严重"
    } else {
        "轻微"
    };
    format!(
        "上下文超限({})：实际 {} tokens 超过模型上限 {} tokens（{:.0}%），将保留最近 {} 条消息重新压缩",
        severity,
        info.actual_tokens,
        info.max_tokens,
        (info.overflow_ratio - 1.0) * 100.0,
        info.suggested_keep_recent
    )
}

/// 记录超限诊断到日志
pub fn log_oversized_diagnostic(info: &OversizedCompactionInfo) {
    if is_severe_oversize(info) {
        warn!(
            "严重上下文超限: actual={} > max={} (ratio={:.2}), 建议保留 {} 条消息",
            info.actual_tokens, info.max_tokens, info.overflow_ratio, info.suggested_keep_recent
        );
    } else {
        debug!(
            "轻微上下文超限: actual={} > max={} (ratio={:.2}), 保留默认 {} 条消息",
            info.actual_tokens, info.max_tokens, info.overflow_ratio, info.suggested_keep_recent
        );
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_openai_standard_error() {
        let err = "This model's maximum context length is 8192 tokens. However, your messages resulted in 12345 tokens.";
        let info = parse_oversized_error(err).unwrap();
        assert_eq!(info.max_tokens, 8192);
        assert_eq!(info.actual_tokens, 12345);
        assert!((info.overflow_ratio - 1.508).abs() < 0.01);
    }

    #[test]
    fn test_parse_openai_with_plea() {
        let err = "This model's maximum context length is 8192 tokens. However, your messages resulted in 12345 tokens. Please reduce the length of the messages.";
        let info = parse_oversized_error(err).unwrap();
        assert_eq!(info.max_tokens, 8192);
        assert_eq!(info.actual_tokens, 12345);
    }

    #[test]
    fn test_parse_case_insensitive() {
        let err = "MAXIMUM CONTEXT LENGTH IS 4096 TOKENS. RESULTED IN 8192 TOKENS.";
        let info = parse_oversized_error(err).unwrap();
        assert_eq!(info.max_tokens, 4096);
        assert_eq!(info.actual_tokens, 8192);
    }

    #[test]
    fn test_parse_no_match() {
        assert!(parse_oversized_error("timeout").is_none());
        assert!(parse_oversized_error("authentication failed").is_none());
        assert!(parse_oversized_error("rate limit exceeded").is_none());
    }

    #[test]
    fn test_parse_missing_actual_tokens() {
        // 只有 max 没有 actual
        let err = "maximum context length is 8192 tokens";
        assert!(parse_oversized_error(err).is_none());
    }

    #[test]
    fn test_parse_missing_max_tokens() {
        // 只有 actual 没有 max
        let err = "resulted in 12345 tokens";
        assert!(parse_oversized_error(err).is_none());
    }

    #[test]
    fn test_compute_keep_recent_default() {
        // ratio <= 1.5
        assert_eq!(compute_keep_recent(1.0), DEFAULT_KEEP_RECENT);
        assert_eq!(compute_keep_recent(1.3), DEFAULT_KEEP_RECENT);
        assert_eq!(compute_keep_recent(1.5), DEFAULT_KEEP_RECENT);
    }

    #[test]
    fn test_compute_keep_recent_moderate() {
        // 1.5 < ratio <= 2.0
        assert_eq!(compute_keep_recent(1.6), MIN_KEEP_RECENT + 1);
        assert_eq!(compute_keep_recent(2.0), MIN_KEEP_RECENT + 1);
    }

    #[test]
    fn test_compute_keep_recent_severe() {
        // ratio > 2.0
        assert_eq!(compute_keep_recent(2.1), MIN_KEEP_RECENT);
        assert_eq!(compute_keep_recent(3.0), MIN_KEEP_RECENT);
        assert_eq!(compute_keep_recent(5.0), MIN_KEEP_RECENT);
    }

    #[test]
    fn test_is_severe_oversize() {
        let mild = OversizedCompactionInfo {
            max_tokens: 100,
            actual_tokens: 120,
            overflow_ratio: 1.2,
            suggested_keep_recent: 4,
        };
        assert!(!is_severe_oversize(&mild));

        let severe = OversizedCompactionInfo {
            max_tokens: 100,
            actual_tokens: 200,
            overflow_ratio: 2.0,
            suggested_keep_recent: 2,
        };
        assert!(is_severe_oversize(&severe));
    }

    #[test]
    fn test_diagnostic_message_contains_info() {
        let info = OversizedCompactionInfo {
            max_tokens: 8192,
            actual_tokens: 16384,
            overflow_ratio: 2.0,
            suggested_keep_recent: 2,
        };
        let msg = diagnostic_message(&info);
        assert!(msg.contains("16384"));
        assert!(msg.contains("8192"));
        assert!(msg.contains("严重"));
        assert!(msg.contains("2 条消息"));
    }

    #[test]
    fn test_parse_result_in_variant() {
        // 有些错误消息用 "result in" 而非 "resulted in"
        let err =
            "maximum context length is 4096 tokens, but the request would result in 8192 tokens";
        let info = parse_oversized_error(err).unwrap();
        assert_eq!(info.max_tokens, 4096);
        assert_eq!(info.actual_tokens, 8192);
    }
}
