// =============================================================================
// SinoCode Models - Provider 故障转移决策
// =============================================================================
// 基于错误文本分类的故障转移决策。
//
// 核心能力：
// 1. FailoverDecision 枚举：None / RetryNextProvider / RetryAndMarkUnavailable
// 2. classify_failover_error_message：按错误文本分类决策
// 3. should_mark_provider_unavailable：判断是否应标记 provider 不可用
// 4. error_looks_like_credential_failure：识别凭据失败（J5-004 ）
//
// 决策矩阵：
// - 瞬时传输错误（connection reset / TLS / HTTP2）→ None（同 provider 重试）
// - 413 / 上下文超限 → RetryNextProvider（换更大上下文 provider）
// - 5xx 服务端错误（500/502/503/504）→ RetryNextProvider（provider 后端故障，换一个）
// - 402 / 429 / 配额耗尽 → RetryAndMarkUnavailable（标记不可用并切换）
// - 401 / 403 / 凭据失败 → RetryAndMarkUnavailable（J5-004：标记不可用并切换，
//   多 provider 配置时可降级到其他 provider；单 provider 时错误仍会传播）
// =============================================================================

use crate::network_retry::is_transient_transport_error;
use serde::{Deserialize, Serialize};

/// J5-004
/// 检测错误文本是否表示凭据失败（OAuth token 过期、API key 无效等）。
///
/// 凭据失败的关键特性：**同一 provider 的、共用这一份凭据的所有路由都会失败**。
/// 因此故障转移时应跳过同 provider 的全部路由，而非仅跳过失败的路由。
///
/// 注意：一个 provider 配了多把 API Key 时（[crate::provider::MultiKeyProvider]），
/// 各 key **不再共享凭据**，所以这个「整组跳过」的前提只在**池内全部 key 都试过**
/// 之后才成立 —— MultiKeyProvider 会先在池内轮换，坏 key 只冷却它自己。
///
/// 识别的关键词模式覆盖：
/// - OAuth 类：token refresh failed / refresh_token_invalidated / re-authenticate /
///   session has ended / invalid_grant
/// - API key 类：invalid api key / incorrect api key / invalid_api_key /
///   authentication_error
/// - Token 过期：token expired / oauth token expired
/// - 通用：unauthorized
pub fn error_looks_like_credential_failure(error_message: &str) -> bool {
    let lower = error_message.to_ascii_lowercase();
    const CREDENTIAL_MARKERS: &[&str] = &[
        "token refresh failed",
        "refresh_token_invalidated",
        "re-authenticate",
        "re-auth",
        "session has ended",
        "authentication_error",
        "invalid_grant",
        "invalid api key",
        "incorrect api key",
        "invalid_api_key",
        "token expired",
        "oauth token expired",
        "unauthorized",
    ];
    CREDENTIAL_MARKERS.iter().any(|m| lower.contains(m))
}

/// 检查错误文本中是否包含独立的状态码
///
/// 确保不把 "model version 4130 failed" 误判为 413 错误。
/// 独立 token 定义：状态码前后是非字母数字字符或字符串边界。
pub fn contains_independent_status_code(text: &str, code: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let code_lower = code.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let code_bytes = code_lower.as_bytes();

    let mut start = 0;
    while start + code_bytes.len() <= bytes.len() {
        if let Some(pos) = lower[start..].find(&code_lower) {
            let abs_pos = start + pos;
            let end_pos = abs_pos + code_bytes.len();

            // 检查前驱字符是否为非字母数字（或边界）
            let prefix_ok = abs_pos == 0 || {
                let prev = bytes[abs_pos - 1];
                !prev.is_ascii_alphanumeric()
            };

            // 检查后继字符是否为非字母数字（或边界）
            let suffix_ok = end_pos == bytes.len() || {
                let next = bytes[end_pos];
                !next.is_ascii_alphanumeric()
            };

            if prefix_ok && suffix_ok {
                return true;
            }

            start = abs_pos + 1;
        } else {
            break;
        }
    }
    false
}

/// 故障转移决策
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailoverDecision {
    /// 不切换 provider，同 provider 重试（适用于瞬时错误）
    None,
    /// 切换到下一个 provider，但不标记当前 provider 不可用
    /// （适用于上下文超限等可恢复场景）
    RetryNextProvider,
    /// 切换到下一个 provider，并标记当前 provider 不可用
    /// （适用于配额耗尽、认证失效等确定性故障）
    RetryAndMarkUnavailable,
}

impl FailoverDecision {
    /// 是否需要切换 provider
    pub fn should_switch_provider(&self) -> bool {
        matches!(
            self,
            FailoverDecision::RetryNextProvider | FailoverDecision::RetryAndMarkUnavailable
        )
    }

    /// 是否应标记当前 provider 不可用
    pub fn should_mark_unavailable(&self) -> bool {
        matches!(self, FailoverDecision::RetryAndMarkUnavailable)
    }
}

/// 判断错误文本是否属于「配额耗尽 / 速率限制」类。
///
/// 这类失败是**凭据作用域**的：同一提供商换一把 API Key 就可能立刻恢复，
/// 因此 [crate::provider::MultiKeyProvider] 据此决定「换 key 重试」而不是
/// 直接放弃整个提供商。抽成独立函数也是为了和
/// [error_looks_like_credential_failure]（凭据本身失效）区分开 —— 两者都
/// 该换 key，但坏凭据要多冷却一会儿，别反复去撞。
pub fn error_looks_like_quota_exhaustion(error_message: &str) -> bool {
    let lower = error_message.to_ascii_lowercase();
    const QUOTA_MARKERS: &[&str] = &[
        "insufficient_quota",
        "insufficient quota",
        "quota exceeded",
        "quota_exceeded",
        "rate limit",
        "rate_limit",
        "too many requests",
        "payment required",
        "billing",
        "credit balance is too low",
        "exceeded your current quota",
    ];
    QUOTA_MARKERS.iter().any(|m| lower.contains(m))
        || contains_independent_status_code(&lower, "429")
        || contains_independent_status_code(&lower, "402")
}

/// 按错误消息分类故障转移决策
///
/// 根据错误文本中的标记词决定故障转移策略：
/// - 瞬时传输错误 → `None`（同 provider 重试，网络问题会自行恢复）
/// - 上下文超限 / 413 → `RetryNextProvider`（换更大上下文窗口的 provider）
/// - 5xx 服务端错误 → `RetryNextProvider`（provider 后端故障，换一个 provider 重试）
/// - 配额耗尽 / 402 / 429 → `RetryAndMarkUnavailable`（标记不可用并切换）
/// - 认证/凭据失败 / 401 / 403 → `RetryAndMarkUnavailable`（J5-004：标记不可用并切换）
/// - 其他未知错误 → `None`（保守策略，不切换）
pub fn classify_failover_error_message(error_message: &str) -> FailoverDecision {
    let lower = error_message.to_ascii_lowercase();

    // 1. 配额耗尽 / 付款失败 / 速率限制 → 标记不可用并切换
    if error_looks_like_quota_exhaustion(error_message) {
        return FailoverDecision::RetryAndMarkUnavailable;
    }

    // 2. 上下文超限 / payload 过大 → 换 provider（可能上下文窗口更大）

    let context_markers = [
        "context length exceeded",
        "context_length_exceeded",
        "maximum context length",
        "context window",
        "context length",
        "payload too large",
        "request entity too large",
        "request too large",
        // Anthropic 超窗文案（overflow_detect 已覆盖，此前 failover 漏判，
        // 会把用户侧超窗累计成 provider 故障并触发冷却）。
        "prompt is too long",
        "prompt too long",
    ];
    if context_markers.iter().any(|m| lower.contains(m))
        || contains_independent_status_code(&lower, "413")
    {
        return FailoverDecision::RetryNextProvider;
    }

    // 3. 5xx 服务端错误 → 换 provider（provider 后端故障，不冷却但值得换个源）
    // 必须先于瞬时传输判断：`504 Gateway Timeout` 同时命中 "timeout"，
    // 若落在瞬时分支会返回 None，多 provider 冗余形同虚设。
    let server_markers = [
        "internal server error",
        "service unavailable",
        "bad gateway",
        "gateway timeout",
        "server overloaded",
    ];
    if server_markers.iter().any(|m| lower.contains(m))
        || ["500", "502", "503", "504"]
            .iter()
            .any(|code| contains_independent_status_code(&lower, code))
    {
        return FailoverDecision::RetryNextProvider;
    }

    // 4. 瞬时传输错误 → 同 provider 重试
    if is_transient_transport_error(error_message) {
        return FailoverDecision::None;
    }

    // 5. 认证/凭据失败 → 标记不可用并切换
    // 凭据失败时，同一 provider 的所有路由都会失败（共享凭据）。
    // 标记当前 provider 不可用并尝试下一个；只有一个 provider 时无 fallback，错误直接传播。
    let auth_markers = [
        "forbidden",
        "invalid x-api-key",
        "authentication failed",
        "permission_denied",
        "permission denied",
    ];
    if error_looks_like_credential_failure(error_message)
        || auth_markers.iter().any(|m| lower.contains(m))
        || contains_independent_status_code(&lower, "401")
        || contains_independent_status_code(&lower, "403")
    {
        return FailoverDecision::RetryAndMarkUnavailable;
    }

    // 6. 模型不存在 → 换 provider（其他 provider 可能有此模型）
    let model_markers = [
        "model not found",
        "model_not_found",
        "model does not exist",
        "no such model",
    ];
    if model_markers.iter().any(|m| lower.contains(m)) {
        return FailoverDecision::RetryNextProvider;
    }

    // 7. 其他未知错误 → 保守策略，不切换
    FailoverDecision::None
}

/// 判断是否应标记 provider 不可用
///
/// 仅在配额耗尽、速率限制等确定性故障时返回 true。
pub fn should_mark_provider_unavailable(error_message: &str) -> bool {
    classify_failover_error_message(error_message).should_mark_unavailable()
}

// =============================================================================
// Provider 故障转移用户提示
// =============================================================================
// 在 provider 切换前向用户展示成本估算，避免静默切换导致用户对 token 消耗无感知。
// 提示信息包含：源/目标 provider、失败原因、重发预估 input tokens。
// =============================================================================

/// 字符到 token 的粗略估算系数
///
/// 英文约 4 字符/token
/// 中文约 1.5 字符/token，混合内容取折中值 3.0 字符/token。
/// 此估算仅用于用户提示，不参与计费。
const CHARS_PER_TOKEN: f64 = 3.0;

/// 根据输入字符数粗略估算 token 数
///
/// 仅用于 provider 切换前的成本提示，不参与实际计费。
/// 向上取整以避免低估。
pub fn estimate_tokens_from_chars(input_chars: usize) -> u64 {
    if input_chars == 0 {
        return 0;
    }
    let tokens = (input_chars as f64) / CHARS_PER_TOKEN;
    tokens.ceil() as u64
}

/// Provider 故障转移用户提示
///
/// 在 provider 切换前构造此结构，序列化为带前缀的单行 JSON 用于日志/事件流，
/// 同时提供 `to_user_notice()` 生成中文用户友好提示（如 "将重发约 1200 input tokens"）。
///
/// # 设计目的
/// - 避免静默切换导致用户对 token 消耗无感知
/// - 让用户知道失败原因和切换目标，便于排查
/// - 在重试预算中提供可见的成本估算
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderFailoverPrompt {
    /// 源 provider 名称（发生故障的）
    pub from_provider: String,
    /// 目标 provider 名称（即将切换到的）
    pub to_provider: String,
    /// 失败原因（错误消息的摘要，可能截断）
    pub reason: String,
    /// 预估重发 input 字符数
    pub estimated_input_chars: u64,
    /// 预估重发 input token 数（由 `estimate_tokens_from_chars` 计算）
    pub estimated_input_tokens: u64,
}

impl ProviderFailoverPrompt {
    /// 构造一个新的故障转移提示
    ///
    /// # 参数
    /// - `from_provider`: 源 provider 名称
    /// - `to_provider`: 目标 provider 名称
    /// - `reason`: 失败原因（建议传入已截断的错误摘要，避免过长）
    /// - `estimated_input_chars`: 即将重发的 prompt 字符数
    pub fn new(
        from_provider: impl Into<String>,
        to_provider: impl Into<String>,
        reason: impl Into<String>,
        estimated_input_chars: u64,
    ) -> Self {
        let estimated_input_tokens = estimate_tokens_from_chars(estimated_input_chars as usize);
        Self {
            from_provider: from_provider.into(),
            to_provider: to_provider.into(),
            reason: reason.into(),
            estimated_input_chars,
            estimated_input_tokens,
        }
    }

    /// 生成带前缀的单行 JSON 错误消息
    ///
    /// 格式：`[provider_failover] {"from_provider":"...","to_provider":"...",...}`
    /// 便于日志解析和事件流过滤。
    pub fn to_error_message(&self) -> String {
        // 序列化为紧凑 JSON（无空白），并压平为单行
        // R13-DEEP-005: 序列化失败时不再返回 "{}"（丢失所有诊断信息），
        // 回退为 json! 宏构建（Value 永远可序列化），保留关键诊断字段。
        let json = match serde_json::to_string(self) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("ProviderFailoverPrompt 序列化失败: {}，回退为 json! 宏", e);
                serde_json::json!({
                    "from_provider": &self.from_provider,
                    "to_provider": &self.to_provider,
                    "reason": &self.reason,
                    "estimated_input_chars": self.estimated_input_chars,
                    "estimated_input_tokens": self.estimated_input_tokens,
                })
                .to_string()
            }
        };
        // 移除可能的换行（虽然 serde_json 默认不输出换行，但 reason 内可能含 \n）
        let single_line = json.replace(['\n', '\r'], " ");
        format!("[provider_failover] {}", single_line)
    }

    /// 生成中文用户友好提示
    ///
    /// 返回示例：`⚠ 模型/提供商切换：openai → anthropic（原因：429 Too Many Requests），将重发约 1200 input tokens`
    pub fn to_user_notice(&self) -> String {
        // 截断过长的 reason，避免提示框溢出
        // R12-DEEP-006: 修复 UTF-8 字符边界 panic。原 `&self.reason[..120]`
        // 在 reason 包含多字节字符（如中文）且字节 120 落在字符中间时会 panic。
        // 使用 is_char_boundary 向前回退到最近的字符边界。
        let reason_preview = if self.reason.len() > 120 {
            let mut end = 120;
            while !self.reason.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}...", &self.reason[..end])
        } else {
            self.reason.clone()
        };

        format!(
            "⚠ 模型/提供商切换：{} → {}（原因：{}），将重发约 {} input tokens",
            self.from_provider, self.to_provider, reason_preview, self.estimated_input_tokens
        )
    }

    /// 从带前缀的 JSON 消息解析回 `ProviderFailoverPrompt`
    ///
    /// 用于测试和日志回放。若前缀不匹配或解析失败返回 `None`。
    pub fn parse_error_message(message: &str) -> Option<Self> {
        let prefix = "[provider_failover] ";
        let json_str = message.strip_prefix(prefix)?;
        serde_json::from_str(json_str).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_quota_error_marks_unavailable() {
        let errors = [
            "insufficient_quota: your credit balance is too low",
            "429 Too Many Requests",
            "rate limit exceeded",
            "402 Payment Required",
            "exceeded your current quota",
        ];
        for err in &errors {
            let decision = classify_failover_error_message(err);
            assert_eq!(
                decision,
                FailoverDecision::RetryAndMarkUnavailable,
                "should mark unavailable: {err}"
            );
            assert!(decision.should_switch_provider());
            assert!(decision.should_mark_unavailable());
        }
    }

    #[test]
    fn test_context_error_switches_provider() {
        let errors = [
            "context length exceeded",
            "413 Payload Too Large",
            "maximum context length is 8192 tokens",
            "request entity too large",
        ];
        for err in &errors {
            let decision = classify_failover_error_message(err);
            assert_eq!(
                decision,
                FailoverDecision::RetryNextProvider,
                "should switch provider: {err}"
            );
            assert!(decision.should_switch_provider());
            assert!(!decision.should_mark_unavailable());
        }
    }

    #[test]
    fn test_server_error_switches_provider() {
        // 5xx 是 provider 后端故障：换一个 provider 重试，但不标记不可用
        let errors = [
            "500 Internal Server Error",
            "502 Bad Gateway",
            "503 Service Unavailable",
            "504 Gateway Timeout",
        ];
        for err in &errors {
            let decision = classify_failover_error_message(err);
            assert_eq!(
                decision,
                FailoverDecision::RetryNextProvider,
                "should switch provider on 5xx: {err}"
            );
            assert!(decision.should_switch_provider());
            assert!(!decision.should_mark_unavailable());
        }
    }

    #[test]
    fn test_transient_error_no_switch() {
        let errors = [
            "connection reset by peer",
            "client error (Connect): operation timed out",
            "peer closed connection without sending TLS close_notify",
            "stream error received: server sent GOAWAY",
        ];
        for err in &errors {
            let decision = classify_failover_error_message(err);
            assert_eq!(decision, FailoverDecision::None, "should not switch: {err}");
            assert!(!decision.should_switch_provider());
        }
    }

    #[test]
    fn test_auth_error_marks_unavailable() {
        // J5-004: 认证/凭据失败现在标记不可用并切换（原为 None 不切换）
        // 多 provider 配置时可降级到其他 provider；单 provider 时错误仍会传播
        let errors = [
            "401 unauthorized",
            "403 forbidden: permission_denied",
            "invalid x-api-key",
            "invalid_api_key: Invalid API key",
            "token refresh failed: re-authenticate required",
            "oauth token expired",
            "invalid_grant",
        ];
        for err in &errors {
            let decision = classify_failover_error_message(err);
            assert_eq!(
                decision,
                FailoverDecision::RetryAndMarkUnavailable,
                "should mark unavailable for auth error: {err}"
            );
            assert!(decision.should_switch_provider());
            assert!(decision.should_mark_unavailable());
        }
    }

    #[test]
    fn test_error_looks_like_credential_failure() {
        // J5-004: 测试凭据失败检测函数
        assert!(error_looks_like_credential_failure("token refresh failed"));
        assert!(error_looks_like_credential_failure(
            "refresh_token_invalidated"
        ));
        assert!(error_looks_like_credential_failure(
            "please re-authenticate"
        ));
        assert!(error_looks_like_credential_failure("session has ended"));
        assert!(error_looks_like_credential_failure("authentication_error"));
        assert!(error_looks_like_credential_failure("invalid_grant"));
        assert!(error_looks_like_credential_failure("invalid api key"));
        assert!(error_looks_like_credential_failure("incorrect api key"));
        assert!(error_looks_like_credential_failure("token expired"));
        assert!(error_looks_like_credential_failure("oauth token expired"));
        assert!(error_looks_like_credential_failure("401 unauthorized"));

        // 非凭据失败
        assert!(!error_looks_like_credential_failure(
            "connection reset by peer"
        ));
        assert!(!error_looks_like_credential_failure(
            "context length exceeded"
        ));
        assert!(!error_looks_like_credential_failure("rate limit exceeded"));
        assert!(!error_looks_like_credential_failure("model not found"));
    }

    #[test]
    fn test_model_not_found_switches() {
        let errors = [
            "model not found: claude-fable-5",
            "model_not_found_error",
            "no such model: gpt-99",
        ];
        for err in &errors {
            let decision = classify_failover_error_message(err);
            assert_eq!(
                decision,
                FailoverDecision::RetryNextProvider,
                "should switch for model not found: {err}"
            );
        }
    }

    #[test]
    fn test_unknown_error_no_switch() {
        let decision = classify_failover_error_message("some unknown error");
        assert_eq!(decision, FailoverDecision::None);
    }

    #[test]
    fn test_should_mark_provider_unavailable_helper() {
        assert!(should_mark_provider_unavailable("insufficient_quota"));
        assert!(should_mark_provider_unavailable("429 rate limit"));
        assert!(!should_mark_provider_unavailable("connection reset"));
        assert!(!should_mark_provider_unavailable("context length exceeded"));
        // J5-004: 认证失败现在也标记不可用
        assert!(should_mark_provider_unavailable("401 unauthorized"));
        assert!(should_mark_provider_unavailable("invalid api key"));
    }

    #[test]
    fn test_decision_should_switch_provider() {
        assert!(!FailoverDecision::None.should_switch_provider());
        assert!(FailoverDecision::RetryNextProvider.should_switch_provider());
        assert!(FailoverDecision::RetryAndMarkUnavailable.should_switch_provider());
    }

    #[test]
    fn test_decision_should_mark_unavailable() {
        assert!(!FailoverDecision::None.should_mark_unavailable());
        assert!(!FailoverDecision::RetryNextProvider.should_mark_unavailable());
        assert!(FailoverDecision::RetryAndMarkUnavailable.should_mark_unavailable());
    }

    // =========================================================================
    // ProviderFailoverPrompt 测试
    // =========================================================================

    #[test]
    fn test_estimate_tokens_from_chars() {
        // 0 字符 → 0 token
        assert_eq!(estimate_tokens_from_chars(0), 0);
        // 3 字符 → 1 token（精确）
        assert_eq!(estimate_tokens_from_chars(3), 1);
        // 4 字符 → 2 token（向上取整：4/3=1.33 → 2）
        assert_eq!(estimate_tokens_from_chars(4), 2);
        // 3000 字符 → 1000 token
        assert_eq!(estimate_tokens_from_chars(3000), 1000);
        // 3001 字符 → 1001 token（向上取整）
        assert_eq!(estimate_tokens_from_chars(3001), 1001);
    }

    #[test]
    fn test_provider_failover_prompt_new() {
        let prompt =
            ProviderFailoverPrompt::new("openai", "anthropic", "429 Too Many Requests", 3600);
        assert_eq!(prompt.from_provider, "openai");
        assert_eq!(prompt.to_provider, "anthropic");
        assert_eq!(prompt.reason, "429 Too Many Requests");
        assert_eq!(prompt.estimated_input_chars, 3600);
        // 3600 / 3.0 = 1200 token
        assert_eq!(prompt.estimated_input_tokens, 1200);
    }

    #[test]
    fn test_provider_failover_prompt_to_error_message_roundtrip() {
        let prompt =
            ProviderFailoverPrompt::new("openai", "deepseek", "context length exceeded", 9000);
        let msg = prompt.to_error_message();
        assert!(msg.starts_with("[provider_failover] {"));
        assert!(msg.contains("\"from_provider\":\"openai\""));
        assert!(msg.contains("\"to_provider\":\"deepseek\""));
        assert!(msg.contains("\"estimated_input_tokens\":3000"));
        // 单行：不应包含换行符
        assert!(!msg.contains('\n'));
        assert!(!msg.contains('\r'));

        // 往返解析
        let parsed = ProviderFailoverPrompt::parse_error_message(&msg);
        assert!(parsed.is_some());
        assert_eq!(parsed.unwrap(), prompt);
    }

    #[test]
    fn test_provider_failover_prompt_to_error_message_newlines_in_reason() {
        // reason 内含换行符时，应被替换为空格，保持单行
        let prompt = ProviderFailoverPrompt::new(
            "openai",
            "anthropic",
            "error:\nConnection reset\nby peer",
            100,
        );
        let msg = prompt.to_error_message();
        assert!(!msg.contains('\n'));
        assert!(!msg.contains('\r'));
        // 仍可成功解析
        let parsed = ProviderFailoverPrompt::parse_error_message(&msg);
        assert!(parsed.is_some());
        assert!(parsed.unwrap().reason.contains("Connection reset"));
    }

    #[test]
    fn test_provider_failover_prompt_to_user_notice() {
        let prompt =
            ProviderFailoverPrompt::new("openai", "anthropic", "429 Too Many Requests", 3600);
        let notice = prompt.to_user_notice();
        assert!(notice.contains("openai"));
        assert!(notice.contains("anthropic"));
        assert!(notice.contains("429 Too Many Requests"));
        assert!(notice.contains("1200"));
        assert!(notice.contains("input tokens"));
    }

    #[test]
    fn test_provider_failover_prompt_to_user_notice_truncates_long_reason() {
        let long_reason = "x".repeat(200);
        let prompt = ProviderFailoverPrompt::new("a", "b", long_reason.clone(), 100);
        let notice = prompt.to_user_notice();
        // reason 应被截断为 120 字符 + "..."
        assert!(notice.contains("..."));
        // 原始 reason 长度 200，截断后不应完整出现
        assert!(!notice.contains(&long_reason));
    }

    #[test]
    fn test_provider_failover_prompt_parse_invalid() {
        // 前缀不匹配
        assert!(ProviderFailoverPrompt::parse_error_message("not a failover message").is_none());
        // 前缀匹配但 JSON 无效
        assert!(
            ProviderFailoverPrompt::parse_error_message("[provider_failover] not json").is_none()
        );
        // 空字符串
        assert!(ProviderFailoverPrompt::parse_error_message("").is_none());
    }

    #[test]
    fn test_provider_failover_prompt_zero_chars() {
        let prompt = ProviderFailoverPrompt::new("a", "b", "test", 0);
        assert_eq!(prompt.estimated_input_tokens, 0);
        let notice = prompt.to_user_notice();
        assert!(notice.contains("0 input tokens"));
    }

    #[test]
    fn test_provider_failover_prompt_equality() {
        let p1 = ProviderFailoverPrompt::new("a", "b", "reason", 300);
        let p2 = ProviderFailoverPrompt::new("a", "b", "reason", 300);
        let p3 = ProviderFailoverPrompt::new("a", "c", "reason", 300);
        assert_eq!(p1, p2);
        assert_ne!(p1, p3);
    }

    // =========================================================================
    // P1-1：跨 Provider handoff 能力透传（Faux Provider）
    //
    // 验收③：handoff 到兼容 provider 后，工具/流式等能力不丢失。
    // 能力来自目标 provider 的 config（ModelProvider trait 既有契约），
    // 本测试用两个 Faux Provider 模拟"源失败 → 切到目标"的 handoff 路径，
    // 验证目标 provider 的能力查询结果独立于源 provider，handoff 决策
    // （classify_failover_error_message）与能力透传组合后不产生能力丢失。
    // =========================================================================

    use crate::provider::{ModelProvider, ProviderConfig, ProviderType};
    use crate::types::{ChatRequest, ChatResponse};

    /// P1-1 Faux Provider：可配置能力位（工具/图像/流式）与失败行为的测试 provider
    struct FauxProvider {
        config: ProviderConfig,
        /// 强制 chat 返回的错误消息（模拟源 provider 失败触发 handoff）
        force_error: Option<String>,
        /// 该 provider 支持的模型（动态目录）
        models: Vec<String>,
    }

    impl FauxProvider {
        fn new(
            _name: &str,
            supports_tools: bool,
            supports_images: bool,
            default_model: &str,
        ) -> Self {
            let mut config = ProviderConfig::openai("test-key");
            config.supports_tools = supports_tools;
            config.supports_images = supports_images;
            config.default_model = default_model.to_string();
            config.available_models = Vec::new();
            Self {
                config,
                force_error: None,
                models: vec![default_model.to_string()],
            }
        }

        fn failing(self, error: &str) -> Self {
            Self {
                force_error: Some(error.to_string()),
                ..self
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for FauxProvider {
        async fn chat(&self, _request: ChatRequest) -> crate::error::ModelResult<ChatResponse> {
            if let Some(ref err) = self.force_error {
                return Err(crate::error::ModelError::ApiError(err.clone()));
            }
            Ok(ChatResponse {
                capture: Default::default(),
                id: "faux-id".to_string(),
                model: self.config.default_model.clone(),
                choices: vec![],
                usage: Default::default(),
                thinking: None,
            })
        }

        fn provider_type(&self) -> ProviderType {
            self.config.provider_type.clone()
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }

        /// P1-1：Faux Provider 支持动态模型目录（返回预设 models）
        async fn list_models(&self) -> crate::error::ModelResult<Vec<String>> {
            Ok(self.models.clone())
        }
    }

    #[tokio::test]
    async fn test_p1_1_handoff_capabilities_not_lost() {
        // 源 provider：支持工具+图像，但配额耗尽（429）→ 触发 handoff
        let source = FauxProvider::new("source-faux", true, true, "source-model")
            .failing("429 Too Many Requests");
        // 目标 provider：支持工具+图像（兼容能力），模型目录可动态刷新
        let target = FauxProvider::new("target-faux", true, true, "target-model");

        // 1. handoff 决策：429 → RetryAndMarkUnavailable（应切换 provider）
        let decision = classify_failover_error_message("429 Too Many Requests");
        assert!(
            decision.should_switch_provider(),
            "429 应触发 provider 切换"
        );
        assert!(
            decision.should_mark_unavailable(),
            "429 应标记源 provider 不可用"
        );

        // 2. 源 provider 失败
        let req = ChatRequest::new("source-model", vec![]);
        assert!(
            source.chat(req.clone()).await.is_err(),
            "源 provider 应失败"
        );

        // 3. handoff 后目标 provider 能力不丢失（工具/图像由目标 config 独立提供）
        assert!(target.supports_tools(), "handoff 后工具能力不丢失");
        assert!(target.supports_images(), "handoff 后图像能力不丢失");
        assert_eq!(target.list_models().await.unwrap(), vec!["target-model"]);

        // 4. 能力不因源 provider 的失败而"传染"到目标
        assert!(source.supports_tools(), "源能力查询独立");
        assert!(target.chat(req).await.is_ok(), "目标 provider 正常响应");
    }

    #[tokio::test]
    async fn test_p1_1_handoff_to_degraded_provider_keeps_contract() {
        // 目标 provider 能力降级（不支持图像）时，handoff 契约仍成立：
        // 能力差异由目标 provider 的 config 如实反映，调用方据此降级行为，
        // 而非 handoff 逻辑掩盖/伪造能力。
        let target = FauxProvider::new("target-faux", true, false, "target-model");
        assert!(target.supports_tools(), "目标仍支持工具");
        assert!(!target.supports_images(), "目标明确不支持图像（如实降级）");
    }
}
