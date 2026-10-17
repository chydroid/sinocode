// =============================================================================
// SinoCode Models - 提供商：公共工具函数
// =============================================================================

/// 将 u64 安全转换为 u32：超 u32::MAX 时饱和到 u32::MAX，避免 wrap-around。
///
/// 模型用量统计通常远低于 u32::MAX，但服务端偶尔会返回非整型/异常大整数
/// （如某些 OpenAI 兼容代理的 `cached_tokens` 累加），用 saturating cast
/// 比 `as u32` 静默截断更安全。
#[inline]
pub(super) fn saturating_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// 将 temperature 四舍五入保留 2 位小数。
///
/// 部分 OpenAI 兼容网关（如 SCNet2、Agnes）严格要求 temperature 小数点位数
/// 不超过 2 位，超出即返回 HTTP 400（code 1210）。f32 在与 serde_json 序列化、
/// 或经由 f64 中间转换时可能产生浮点噪声（如 0.2 → 0.2000000029802322），
/// 因此在写入请求体前统一四舍五入到 2 位小数。
#[inline]
pub(super) fn round_temperature(t: f32) -> f32 {
    (t * 100.0).round() / 100.0
}

/// 从 serde Value 提取 u64 后做饱和 u32 转换。
/// 用于统一处理 provider 响应的 token 计数，避免重复的 `as_u64().unwrap_or(0) as u32` 模式。
#[inline]
pub(super) fn token_u32(value: Option<&serde_json::Value>, key: &str) -> u32 {
    saturating_u32(
        value
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
    )
}

/// 将 Anthropic 的 stop_reason 映射到 OpenAI 统一 finish_reason 格式。
///
/// 下游 `agent.rs` 通过检查 `finish_reason == Some("length")` 触发自动续写、
/// `Some("content_filter")` 触发错误处理、`Some("tool_calls")` 路由工具调用。
/// 若不映射，Anthropic 返回的 `max_tokens`/`tool_use`/`end_turn` 会导致这些逻辑失效。
pub(super) fn map_anthropic_finish_reason(stop_reason: Option<&str>) -> String {
    match stop_reason {
        Some("end_turn") => "stop".to_string(),
        Some("tool_use") => "tool_calls".to_string(),
        Some("max_tokens") => "length".to_string(),
        Some("stop_sequence") => "stop".to_string(),
        Some(other) => other.to_string(),
        None => "stop".to_string(),
    }
}

/// 将 Gemini 的 finishReason 映射到 OpenAI 统一 finish_reason 格式。
///
/// Gemini API 的 finishReason 取值：
/// - STOP: 自然结束
/// - MAX_TOKENS: 达到最大 token 限制
/// - SAFETY: 安全过滤
/// - RECITATION: 版权内容检测
/// - MALFORMED_FUNCTION_CALL: 格式错误的函数调用
/// - OTHER: 其他原因
pub(super) fn map_gemini_finish_reason(finish_reason: Option<&str>) -> String {
    match finish_reason {
        Some("STOP") => "stop".to_string(),
        Some("MAX_TOKENS") => "length".to_string(),
        Some("SAFETY") | Some("RECITATION") => "content_filter".to_string(),
        Some("MALFORMED_FUNCTION_CALL") => "tool_calls".to_string(),
        Some(other) => other.to_string(),
        None => "stop".to_string(),
    }
}
