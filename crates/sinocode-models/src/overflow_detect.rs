// =============================================================================
// SinoCode Models - 上下文溢出（Context Overflow）检测
// =============================================================================
// 对标 Pi `packages/ai/src/utils/overflow.ts`（v1.0.0）：
//
// 三类溢出：
// 1. 错误型：provider 返回 stopReason=error + 特定错误文案。不同厂商措辞各异，
//    本模块用精确正则覆盖 20+ 种已知模式（Anthropic/OpenAI/Google/xAI/Groq/
//    OpenRouter/Together/llama.cpp/LM Studio/Copilot/MiniMax/Kimi/Cerebras/
//    Mistral/z.ai/Qwen/Ollama 等），替代上层宽泛的 `contains("too long")`。
// 2. 静默型：provider 接受超长请求并正常返回（z.ai 等），只能从
//    usage 判定：真实输入 token（含缓存读）> 上下文窗口。
// 3. Length 零输出型（小米 MiMo 等）：服务端把输入截断到正好填满窗口，
//    finish_reason=length、输出 0 token、输入 ≥99% 窗口。
//
// 另外提供 NON_OVERFLOW 排除：限流类文案（rate limit / too many requests /
// Throttling）即使碰巧含 "too many tokens" 等字样也不得判为溢出。
// =============================================================================

use std::sync::OnceLock;

use regex::Regex;

/// 编译并缓存一条大小写不敏感正则
fn re(pattern: &str) -> Regex {
    Regex::new(&format!("(?i){}", pattern)).expect("overflow 正则必须可编译")
}

fn overflow_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        // 与 Pi OVERFLOW_PATTERNS 对齐；Rust regex 语法（无回溯/环视），
        // `.` 默认不匹配换行，与 JS 正则语义一致。
        [
            r"prompt (?:is )?too long",
            r"prompt exceeds max length",
            r"request_too_large",
            r"input is too long for requested model",
            r"exceeds the context window",
            r"exceeds (?:the )?(?:model'?s )?maximum context length(?: of [0-9,]+ tokens?|\s*\([0-9,]+\))",
            r"input token count.*exceeds the maximum",
            r"maximum prompt length is [0-9]+",
            r"reduce the length of the messages",
            r"maximum context length is [0-9]+ tokens",
            r"exceeds (?:the )?maximum allowed input length of [0-9,]+ tokens?",
            r"input \([0-9]+ tokens\) is longer than the model'?s context length \([0-9]+ tokens\)",
            r"exceeds the limit of [0-9]+",
            r"exceeds the available context size",
            r"greater than the context length",
            r"context window exceeds limit",
            r"exceeded model token limit",
            r"too large for model with [0-9]+ maximum context length",
            r"prompt has [0-9,]+ tokens?, but the configured context size is [0-9,]+ tokens?",
            r"model_context_window_exceeded",
            r"prompt too long; exceeded (?:max )?context length",
            r"range of input length should be",
            r"context[_ ]length[_ ]exceeded",
            r"too many tokens",
            r"token limit exceeded",
            // 以下为 SinoCode 既有标记中仍有价值、Pi 表未显式覆盖的兼容模式
            r"context length exceeded",
            r"maximum context length",
            r"context[_ ]limit",
            // 裸 "token limit"（MiniMax 等 "token limit reached"）；限流文案由
            // NON_OVERFLOW 在更早阶段排除，不会误伤
            r"token[_ ]limit",
            r"request (?:entity )?too large",
            r"payload too large",
            r"exceeds? (?:the )?maximum (?:context|token|input|prompt|length)",
            r"over the context",
            r"exceeded the (?:context|token)",
        ]
        .iter()
        .map(|p| re(p))
        .collect()
    })
}

fn non_overflow_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            // Bedrock 限流的人类可读前缀（"Too many tokens, please wait..."）
            r"^(?:throttling error|service unavailable):",
            r"rate limit",
            r"too many requests",
            r"throttling",
        ]
        .iter()
        .map(|p| re(p))
        .collect()
    })
}

fn cerebras_bodyless() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| re(r"^4(?:00|13)\s*(?:status code)?\s*\(no body\)"))
}

/// SinoCode 既有中文错误标记（精确，不含过宽词）
const CN_OVERFLOW_MARKERS: &[&str] = &[
    "上下文长度",
    "上下文超限",
    "超出上下文",
    "上下文窗口",
    "token 超限",
    "输入过长",
    "内容过长",
    "超出最大长度",
    "超过最大长度",
    "上下文token",
    "上下文 token",
];

/// 英文裸 "too long" 的收窄判定：必须同时出现上下文窗口强语义词，
/// 避免 "audio input too long" / "waited too long" 之类误判。
/// （"input is too long for requested model" 等已知句式已由精确正则覆盖。）
fn too_long_with_context_word(lower: &str) -> bool {
    if !lower.contains("too long") {
        return false;
    }
    const CONTEXT_WORDS: &[&str] = &["context", "window", "prompt"];
    CONTEXT_WORDS.iter().any(|w| lower.contains(w))
}

/// 检测错误消息是否为上下文超限（错误型，Case 1）
///
/// 命中任一精确溢出模式、Cerebras 无 body 模式或中文标记，
/// 且不命中限流等 NON_OVERFLOW 排除模式时返回 true。
pub fn is_context_overflow_message(message: &str) -> bool {
    if message.trim().is_empty() {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    let excluded = non_overflow_patterns().iter().any(|p| p.is_match(&lower));
    if excluded {
        return false;
    }
    if overflow_patterns().iter().any(|p| p.is_match(&lower)) {
        return true;
    }
    if cerebras_bodyless().is_match(&lower) {
        return true;
    }
    if too_long_with_context_word(&lower) {
        return true;
    }
    CN_OVERFLOW_MARKERS.iter().any(|m| lower.contains(m))
}

/// 静默溢出（Case 2，z.ai 风格）：请求成功但真实输入 token 超过窗口。
///
/// `input_tokens_incl_cache` 必须是含缓存读的口径
/// （OpenAI 系 prompt_tokens 已含缓存；Anthropic 为 input+cache_read+cache_creation）。
/// 调用方可直接使用 `Usage::billable_input_tokens(provider)`。
pub fn is_silent_overflow(input_tokens_incl_cache: u64, context_window: u32) -> bool {
    context_window > 0 && input_tokens_incl_cache > context_window as u64
}

/// Length 零输出溢出（Case 3，小米 MiMo 风格）：
/// 服务端截断输入填满窗口，无空间生成 → length + 输出 0 + 输入 ≥99% 窗口。
pub fn is_length_zero_output(
    finish_reason: Option<&str>,
    completion_tokens: u32,
    input_tokens_incl_cache: u64,
    context_window: u32,
) -> bool {
    if context_window == 0 || completion_tokens != 0 {
        return false;
    }
    is_length_stop(finish_reason.unwrap_or(""))
        && input_tokens_incl_cache >= (context_window as u64 * 99 / 100)
}

/// finish_reason 是否表示输出在 token 上限处被截断
pub fn is_length_stop(reason: &str) -> bool {
    matches!(
        reason.to_ascii_lowercase().as_str(),
        "length" | "max_tokens" | "max_output_tokens" | "stop_sequence" | "stream_interrupted"
    )
}

/// 输出被长度上限/流中断截断的 finish_reason，用于决定「同批工具调用是否
/// 安全可执行」（对标 Pi `stopReason === "length"` 分支）。
///
/// 与 [`is_length_stop`] 的区别：**不含** `stop_sequence`——命中配置的停止
/// 串是模型按协议的正常结束，工具参数没有被长度切断；而 length /
/// max_tokens / max_output_tokens / stream_interrupted 意味着输出流可能在
/// 工具调用 JSON 中途断开，best-effort salvage 后 JSON 虽能解析却可能静默
/// 缺参，同批调用一个都不应执行。
// v1.0.457：新增 `stream_idle_timeout` —— `collect_stream` 在「连续空闲超时终止本轮流式
// 收集」时设置该哨兵（见 sinocode-core/agent/）。它与 `length` 同样是**输出被外力截断**，
// 但此前从未登记进本集合，导致：
//   ① 半截 assistant 文本被当成完整回复入库（会话实证：句子停在「现在改 handle_event：」）；
//   ② 流中途被打断的空/残缺工具调用没被过滤，照常执行并报错。
// 这两处的后果都是「模型以为自己说完/调用过了」，历史里留下与实际不符的记录。
// v1.0.547：新增 `tool_arguments_truncated` —— `collect_stream` 收尾处用
// `check_finished_tool_arguments` 判出「本轮工具调用的参数文本在流式传输中
// 被截断/损坏」时设置该哨兵。它与 length 同样是「输出被外力截断」，但更精确
// 地指向工具参数本身，让 `step_decide` 能给出针对性的失败反馈。
// 会话实证 session_202611042048359350000：write_file 的 content 被截断后被
// 旧 repair 补成合法却缺参的对象，模型连续 47 次原样重试。
pub const TRUNCATED_FINISH_REASONS: [&str; 6] = [
    "length",
    "max_tokens",
    "max_output_tokens",
    "stream_interrupted",
    "stream_idle_timeout",
    "tool_arguments_truncated",
];

/// 工具参数语义不完整（合法 JSON 缺业务必填字段）。
///
/// 与 `tool_arguments_truncated` 不同，这表示参数文本本身完整，只是模型把
/// 字段名写错/漏填。两者都要整批失败化，但只有前者属于流式传输截断；
/// 分开登记可避免把模型笔误误报成系统故障。
pub const TOOL_ARGUMENTS_INVALID_FINISH_REASON: &str = "tool_arguments_invalid";

pub fn is_output_truncated_stop(reason: Option<&str>) -> bool {
    let Some(reason) = reason.map(str::to_ascii_lowercase) else {
        return false;
    };
    TRUNCATED_FINISH_REASONS.contains(&reason.as_str())
}

pub fn is_tool_arguments_invalid(reason: Option<&str>) -> bool {
    reason
        .map(|value| value.eq_ignore_ascii_case(TOOL_ARGUMENTS_INVALID_FINISH_REASON))
        .unwrap_or(false)
}

/// 可恢复的 length 截断：输出在到达调用方期望的输出上限之前就被截断，
/// 可能由上下文压力导致，调用方可做一次有界的 compact-and-retry。
///
/// `desired_max_output` 为任何上下文钳制之前的原始输出上限。
pub fn is_recoverable_length(
    finish_reason: Option<&str>,
    completion_tokens: u32,
    desired_max_output: u32,
) -> bool {
    is_length_stop(finish_reason.unwrap_or(""))
        && desired_max_output > 0
        && completion_tokens < desired_max_output
}

/// 一次响应的溢出信号（由调用方从 usage/finish_reason 汇总）
#[derive(Debug, Clone, Default)]
pub struct OverflowSignals {
    /// 真实输入 token（含缓存读），建议取 `Usage::billable_input_tokens`
    pub input_tokens_incl_cache: u64,
    /// 输出 token
    pub completion_tokens: u32,
    /// finish_reason 原文
    pub finish_reason: Option<String>,
}

/// 综合判定：错误消息型 / 静默型 / length 零输出型，任一成立即溢出。
///
/// - `error_message`：模型返回 stopReason=error 时的错误文案（无则 None）
/// - `signals`：成功响应的 usage 与 finish_reason（无则 None）
/// - `context_window`：模型上下文窗口；未知传 None，则后两类检测自动跳过
pub fn is_context_overflow(
    error_message: Option<&str>,
    signals: Option<&OverflowSignals>,
    context_window: Option<u32>,
) -> bool {
    if let Some(msg) = error_message {
        if is_context_overflow_message(msg) {
            return true;
        }
    }
    if let (Some(sig), Some(window)) = (signals, context_window) {
        if is_silent_overflow(sig.input_tokens_incl_cache, window) {
            return true;
        }
        if is_length_zero_output(
            sig.finish_reason.as_deref(),
            sig.completion_tokens,
            sig.input_tokens_incl_cache,
            window,
        ) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_error_based_overflow_patterns() {
        let cases = [
            // Anthropic
            "prompt is too long: 213462 tokens > 200000 maximum",
            "413 {\"error\":{\"type\":\"request_too_large\",\"message\":\"Request exceeds the maximum size\"}}",
            // OpenAI
            "Your input exceeds the context window of this model",
            "Requested token count exceeds the model's maximum context length of 131072 tokens",
            "Input length (265330) exceeds model's maximum context length (262144).",
            // Google
            "The input token count (1196265) exceeds the maximum number of tokens allowed (1048575)",
            // xAI
            "This model's maximum prompt length is 131072 but the request contains 537812",
            // Groq
            "Please reduce the length of the messages or completion",
            // OpenRouter
            "This endpoint's maximum context length is 4096 tokens. However, you requested about 9000",
            // Together
            "The input (5000 tokens) is longer than the model's context length (4096 tokens).",
            // llama.cpp
            "the request exceeds the available context size, try increasing it",
            // LM Studio
            "tokens to keep from the initial prompt is greater than the context length",
            // Copilot
            "prompt token count of 300000 exceeds the limit of 200000",
            // MiniMax
            "invalid params, context window exceeds limit",
            // Kimi
            "Your request exceeded model token limit: 200000 (requested: 240000)",
            // Mistral
            "Prompt contains 500000 tokens which is too large for model with 131072 maximum context length",
            // z.ai
            "{\"code\":\"1261\",\"message\":\"Prompt too long\"}",
            "{\"code\":\"1261\",\"message\":\"Prompt exceeds max length\"}",
            // DS4
            "Prompt has 500,000 tokens, but the configured context size is 131,072 tokens",
            // Qwen
            "Range of input length should be [1, 131072]",
            // Ollama
            "prompt too long; exceeded max context length by 1234 tokens",
            // 通用
            "context_length_exceeded: too many tokens",
            "model_context_window_exceeded",
            // 中文
            "错误：输入内容过长，请缩短后重试",
            "上下文长度超过限制：当前 210000，上限 200000",
            "token 超限，请减少历史消息",
            // Cerebras 无 body
            "413 (no body)",
            "400 status code (no body)",
        ];
        for msg in cases {
            assert!(is_context_overflow_message(msg), "应判定为溢出: {msg}");
        }
    }

    #[test]
    fn excludes_rate_limit_and_benign_errors() {
        let cases = [
            // 限流即使含 "too many tokens" 也排除（Bedrock 风格）
            "Throttling error: Too many tokens, please wait before trying again.",
            "Service unavailable: too many tokens, retry later",
            "Rate limit reached for gpt-5 in organization xxx",
            "429 Too Many Requests: too many tokens per minute",
            "You exceeded your current quota, please check your plan",
            // 与上下文无关的 too long / maximum（配额、时长等）
            "audio input too long, maximum 10 minutes",
            "the operation waited too long and timed out",
            "usage exceeds the maximum monthly quota, please top up",
            "401 Unauthorized",
            "model not found: gpt-99",
            "",
            "   ",
        ];
        for msg in cases {
            assert!(!is_context_overflow_message(msg), "不应判定为溢出: {msg}");
        }
    }

    #[test]
    fn too_long_still_detected_with_context_word() {
        // 旧用例（agent/ 历史回归）必须保持命中
        assert!(is_context_overflow_message(
            "prompt is too long: context_window exceeded"
        ));
        assert!(is_context_overflow_message(
            "Context_Window too long for this request"
        ));
    }

    #[test]
    fn silent_and_length_zero_overflow() {
        // z.ai 静默型：200 成功但输入超窗
        assert!(is_context_overflow(
            None,
            Some(&OverflowSignals {
                input_tokens_incl_cache: 205_000,
                completion_tokens: 100,
                finish_reason: Some("stop".into()),
            }),
            Some(200_000),
        ));
        // 普通成功响应不触发
        assert!(!is_context_overflow(
            None,
            Some(&OverflowSignals {
                input_tokens_incl_cache: 199_999,
                completion_tokens: 500,
                finish_reason: Some("stop".into()),
            }),
            Some(200_000),
        ));
        // MiMo length 零输出
        assert!(is_length_zero_output(Some("length"), 0, 199_500, 200_000));
        // length 但有输出 → 不是零输出型（普通截断，走可恢复判定）
        assert!(!is_length_zero_output(Some("length"), 12, 199_500, 200_000));
        // 输入差得远 → 不是
        assert!(!is_length_zero_output(Some("length"), 0, 100_000, 200_000));
        // 窗口未知 → 两类检测都跳过
        assert!(!is_context_overflow(
            None,
            Some(&OverflowSignals {
                input_tokens_incl_cache: 999_999,
                completion_tokens: 0,
                finish_reason: Some("length".into()),
            }),
            None,
        ));
    }

    #[test]
    fn recoverable_length_rules() {
        // 输出 8k 在 16k 上限前被截断 → 可恢复
        assert!(is_recoverable_length(Some("max_tokens"), 8_000, 16_000));
        // 输出打满了期望上限 → 正常 length，不由上下文压力恢复
        assert!(!is_recoverable_length(Some("max_tokens"), 16_000, 16_000));
        // stop 正常结束
        assert!(!is_recoverable_length(Some("stop"), 100, 16_000));
        // 未知上限不判
        assert!(!is_recoverable_length(Some("length"), 100, 0));
    }

    #[test]
    fn length_stop_variants() {
        assert!(is_length_stop("length"));
        assert!(is_length_stop("MAX_TOKENS"));
        assert!(is_length_stop("max_output_tokens"));
        assert!(!is_length_stop("stop"));
        assert!(!is_length_stop(""));
    }

    #[test]
    fn output_truncated_stop_rules() {
        // 长度/中断截断 → 同批工具调用不得执行
        for r in [
            "length",
            "max_tokens",
            "max_output_tokens",
            "stream_interrupted",
        ] {
            assert!(is_output_truncated_stop(Some(r)), "{r} 应判为输出截断");
        }
        // 大小写不敏感
        assert!(is_output_truncated_stop(Some("LENGTH")));
        // stop_sequence 是协议内正常结束，不能失败化工具调用
        assert!(!is_output_truncated_stop(Some("stop_sequence")));
        // 正常 stop / tool_calls / None
        assert!(!is_output_truncated_stop(Some("stop")));
        assert!(!is_output_truncated_stop(Some("tool_calls")));
        assert!(!is_output_truncated_stop(None));
    }
    /// v1.0.457：`stream_idle_timeout` 必须被判定为「输出被截断」。
    ///
    /// # 这条在防什么
    /// `collect_stream` 连续空闲超时时会设置该哨兵，但此前本集合里没有它 ——
    /// 后果是：半截 assistant 文本被当成完整性回复入库（会话实证句子停在
    /// 「现在改 handle_event：」），且被打断的残缺 tool_call 不被清洗、照常执行。
    #[test]
    fn stream_idle_timeout_counts_as_truncation() {
        assert!(is_output_truncated_stop(Some("stream_idle_timeout")));
        // 大小写不敏感： provider 侧写法可能不同
        assert!(is_output_truncated_stop(Some("STREAM_IDLE_TIMEOUT")));
        // 常规取值不受影响
        assert!(is_output_truncated_stop(Some("length")));
        assert!(!is_output_truncated_stop(Some("stop")));
    }
}
