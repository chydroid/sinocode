// =============================================================================
// CnCoder Models - Provider 故障转移决策
// =============================================================================
// 借鉴 jcode `provider-core::failover`：基于错误文本分类的故障转移决策。
//
// 核心能力：
// 1. FailoverDecision 枚举：None / RetryNextProvider / RetryAndMarkUnavailable
// 2. classify_failover_error_message：按错误文本分类决策
// 3. should_mark_provider_unavailable：判断是否应标记 provider 不可用
//
// 决策矩阵：
// - 瞬时传输错误（connection reset / TLS / HTTP2）→ None（同 provider 重试）
// - 413 / 上下文超限 → RetryNextProvider（换更大上下文 provider）
// - 402 / 429 / 配额耗尽 → RetryAndMarkUnavailable（标记不可用并切换）
// - 401 / 403 / API key 无效 → None（确定性失败，交由上层处理）
// =============================================================================

use crate::network_retry::is_transient_transport_error;

/// 故障转移决策（借鉴 jcode `FailoverDecision`）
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

/// 按错误消息分类故障转移决策（借鉴 jcode `classify_failover_error_message`）
///
/// 根据错误文本中的标记词决定故障转移策略：
/// - 瞬时传输错误 → `None`（同 provider 重试，网络问题会自行恢复）
/// - 上下文超限 / 413 → `RetryNextProvider`（换更大上下文窗口的 provider）
/// - 配额耗尽 / 402 / 429 → `RetryAndMarkUnavailable`（标记不可用并切换）
/// - 认证失败 / 401 / 403 → `None`（确定性失败，不切换，交由上层处理）
/// - 其他未知错误 → `None`（保守策略，不切换）
pub fn classify_failover_error_message(error_message: &str) -> FailoverDecision {
    let lower = error_message.to_ascii_lowercase();

    // 1. 配额耗尽 / 付款失败 / 速率限制 → 标记不可用并切换
    // 借鉴 jcode `should_mark_provider_unavailable`
    let quota_markers = [
        "insufficient_quota",
        "insufficient quota",
        "quota exceeded",
        "quota_exceeded",
        "rate limit",
        "rate_limit",
        "429",
        "too many requests",
        "payment required",
        "402",
        "billing",
        "credit balance is too low",
        "exceeded your current quota",
    ];
    if quota_markers.iter().any(|m| lower.contains(m)) {
        return FailoverDecision::RetryAndMarkUnavailable;
    }

    // 2. 上下文超限 / payload 过大 → 换 provider（可能上下文窗口更大）
    // 借鉴 jcode `is_context_length_exceeded`
    let context_markers = [
        "context length exceeded",
        "context_length_exceeded",
        "maximum context length",
        "context window",
        "context length",
        "413",
        "payload too large",
        "request entity too large",
        "request too large",
    ];
    if context_markers.iter().any(|m| lower.contains(m)) {
        return FailoverDecision::RetryNextProvider;
    }

    // 3. 瞬时传输错误 → 同 provider 重试
    if is_transient_transport_error(error_message) {
        return FailoverDecision::None;
    }

    // 4. 认证失败 → 确定性失败，不切换（切换也无法解决）
    let auth_markers = [
        "401",
        "unauthorized",
        "403",
        "forbidden",
        "invalid api key",
        "invalid_api_key",
        "invalid x-api-key",
        "authentication failed",
        "permission_denied",
        "permission denied",
    ];
    if auth_markers.iter().any(|m| lower.contains(m)) {
        return FailoverDecision::None;
    }

    // 5. 模型不存在 → 换 provider（其他 provider 可能有此模型）
    let model_markers = [
        "model not found",
        "model_not_found",
        "model does not exist",
        "no such model",
    ];
    if model_markers.iter().any(|m| lower.contains(m)) {
        return FailoverDecision::RetryNextProvider;
    }

    // 6. 其他未知错误 → 保守策略，不切换
    FailoverDecision::None
}

/// 判断是否应标记 provider 不可用（借鉴 jcode `should_mark_provider_unavailable`）
///
/// 仅在配额耗尽、速率限制等确定性故障时返回 true。
pub fn should_mark_provider_unavailable(error_message: &str) -> bool {
    classify_failover_error_message(error_message).should_mark_unavailable()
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
    fn test_transient_error_no_switch() {
        let errors = [
            "connection reset by peer",
            "client error (Connect): operation timed out",
            "peer closed connection without sending TLS close_notify",
            "stream error received: server sent GOAWAY",
        ];
        for err in &errors {
            let decision = classify_failover_error_message(err);
            assert_eq!(
                decision,
                FailoverDecision::None,
                "should not switch: {err}"
            );
            assert!(!decision.should_switch_provider());
        }
    }

    #[test]
    fn test_auth_error_no_switch() {
        let errors = [
            "401 unauthorized",
            "403 forbidden: permission_denied",
            "invalid x-api-key",
            "invalid_api_key: Invalid API key",
        ];
        for err in &errors {
            let decision = classify_failover_error_message(err);
            assert_eq!(
                decision,
                FailoverDecision::None,
                "should not switch for auth error: {err}"
            );
        }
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
        assert!(!should_mark_provider_unavailable("401 unauthorized"));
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
}
