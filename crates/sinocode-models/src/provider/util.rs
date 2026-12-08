// =============================================================================
// SinoCode Models - 提供商：公共工具函数
// =============================================================================

/// 旧版 SSE 字节追加逻辑，现仅作为解码语义的历史回归基准保留。
///
/// 生产路径已统一到 [`super::transport::SseBuffer::push_bytes`]（游标分帧 +
/// `Cow` 解码 + 无 CRLF 时零额外拷贝）；本函数只在 `cfg(test)` 下编译，供下方
/// 三个跨读/乱码回归用例继续守护「只消费完整 UTF-8 前缀、尾部裸 `\r` 留到
/// 下次」这两条语义。等价的生产侧用例见 `sse_buffer_tests`。
#[cfg(test)]
pub(super) fn push_sse_bytes(pending: &mut Vec<u8>, buffer: &mut String, bytes: &[u8]) {
    pending.extend_from_slice(bytes);
    // 决定本次可安全消费多少字节：
    // - 整段合法 → 全部消费
    // - 仅在末尾遇到「不完整序列」→ 消费其之前的部分，尾部留待下次
    // - 中间有真正的非法字节 → 整段按 lossy 处理（与原行为一致），不让缓冲区无限增长
    let take = match std::str::from_utf8(pending) {
        Ok(_) => pending.len(),
        Err(e) => match e.error_len() {
            None => e.valid_up_to(),
            Some(_) => pending.len(),
        },
    };
    if take == 0 {
        return;
    }
    // `\r\n` 被拆成两次读到时，逐段 replace 配不成对，会把裸 `\r` 留在缓冲区里
    // 干扰 `\n\n` 事件分隔符匹配——末尾的 `\r` 同样留到下次再消费。
    let take = if pending[take - 1] == b'\r' {
        take - 1
    } else {
        take
    };
    if take == 0 {
        return;
    }
    let text = match std::str::from_utf8(&pending[..take]) {
        Ok(s) => s.to_string(),
        Err(_) => String::from_utf8_lossy(&pending[..take]).into_owned(),
    };
    pending.drain(..take);
    buffer.push_str(&text.replace("\r\n", "\n"));
}

/// 「可选增强能力」探测降级后的**冷却时长**：冷却期内不发送，过期后自动放行一次
/// 重新探测。
///
/// 共用给 OpenAI 兼容协议的可选字段（`stream_options` / `prompt_cache_key`）与
/// Bedrock Converse 的 `cachePoint`——它们都是「网关/模型可能不支持、但支持时
/// 明显提升体验」的能力，用永久 bool 会让一次偶发 400 永久废掉能力。
pub(super) const OPTIONAL_FIELD_PROBE_COOLDOWN_SECS: u64 = 6 * 60 * 60;

/// 当前 Unix 秒（探测冷却时钟；取不到系统时间时返回 0，等价于「不冷却」）。
pub(super) fn probe_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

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
/// 下游 `agent/` 通过检查 `finish_reason == Some("length")` 触发自动续写、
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

#[cfg(test)]
mod tests {
    use super::*;

    fn push(pending: &mut Vec<u8>, buffer: &mut String, s: &[u8]) {
        push_sse_bytes(pending, buffer, s);
    }

    #[test]
    fn test_push_sse_bytes_keeps_split_multibyte_char() {
        // 「数据」= E6 95 B0 E6 8D AE；在字节流里被切成两段发送
        let bytes = "数据".as_bytes();
        let mut pending = Vec::new();
        let mut buffer = String::new();
        push(&mut pending, &mut buffer, &bytes[..1]);
        assert_eq!(buffer, "", "不完整的序列不应被解码成乱码");
        assert_eq!(pending.len(), 1);
        push(&mut pending, &mut buffer, &bytes[1..]);
        assert_eq!(buffer, "数据");
        assert!(pending.is_empty());
        assert!(!buffer.contains('\u{fffd}'), "不应出现 U+FFFD");
    }

    #[test]
    fn test_push_sse_bytes_normalizes_crlf_split_across_reads() {
        let mut pending = Vec::new();
        let mut buffer = String::new();
        push(&mut pending, &mut buffer, b"data: {} \r");
        push(&mut pending, &mut buffer, b"\n\ndata: {\"x\":1}\r\n");
        assert_eq!(buffer, "data: {} \n\ndata: {\"x\":1}\n");
        assert!(pending.is_empty());
    }

    #[test]
    fn test_push_sse_bytes_falls_back_on_invalid_bytes() {
        // 真正的非法字节（非末尾截断）：按 lossy 消费，不能把缓冲区卡住
        let mut pending = Vec::new();
        let mut buffer = String::new();
        push(&mut pending, &mut buffer, b"ab\xffcd");
        assert_eq!(buffer, "ab\u{fffd}cd");
        assert!(pending.is_empty());
    }
}
