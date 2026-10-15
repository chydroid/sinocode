// =============================================================================
// SinoCode Core - 错误类型定义
// =============================================================================
// 定义核心引擎中所有可能的错误类型，使用 thiserror 派生宏简化错误处理。
// 每个错误变体都包含明确的上下文信息，便于调试和用户提示。
// =============================================================================

use thiserror::Error;

/// 核心引擎的所有错误类型
#[derive(Error, Debug)]
pub enum CoreError {
    /// Agent Loop 状态转换错误
    /// 当尝试执行非法的状态转换时触发（例如从 IDLE 直接跳到 EXECUTING）
    #[error("无效的状态转换: 从 {from:?} 到 {to:?}")]
    InvalidStateTransition {
        from: crate::agent::AgentState,
        to: crate::agent::AgentState,
    },

    /// 上下文管理错误
    /// Token 预算超限、Prompt 构建失败等
    #[error("上下文管理错误: {0}")]
    ContextError(String),

    /// 会话管理错误
    /// 会话创建失败、读写错误、会话不存在等
    #[error("会话错误: {0}")]
    SessionError(String),

    /// 模型调用错误
    /// 模型 API 调用失败、超时、返回异常等
    #[error("模型调用错误: {0}")]
    ModelError(String),

    /// 工具执行错误
    /// 工具调用失败、参数错误、工具不存在等
    #[error("工具执行错误: {0}")]
    ToolError(String),

    /// 沙箱安全错误
    /// 权限不足、操作被沙箱拦截等
    #[error("安全沙箱错误: {0}")]
    SandboxError(String),

    /// 超时错误
    /// Agent Loop 执行超时
    #[error("操作超时: {0}")]
    TimeoutError(String),

    /// 输入/输出错误
    #[error("IO 错误: {0}")]
    IoError(#[from] std::io::Error),

    /// 序列化/反序列化错误
    #[error("序列化错误: {0}")]
    SerializationError(#[from] serde_json::Error),

    /// 通用错误
    #[error("内部错误: {0}")]
    Internal(String),

    /// P0-1：PrepareRequest 钩子在 Gate 模式下显式拒绝本轮请求
    ///
    /// 这是**策略性控制流**（语义等同用户主动终止本轮），不是系统故障：
    /// 不可重试、不触发 provider 故障转移、不以红色错误呈现给用户。
    #[error("请求已被钩子拦截: {0}")]
    HookGateDenied(String),
}

impl CoreError {
    /// 取出去掉本变体 Display 前缀后的**原始消息**（v1.0.457）
    ///
    /// # 为什么需要
    ///
    /// 错误沿调用链上抛时，每层都习惯用 `CoreError::ModelError(format!("...: {}", e))`
    /// 补一层上下文。若 `e` 自己已经是 `ModelError`，前缀就会叠加两次 ——
    /// 会话实证文案：
    /// `模型调用错误: 模型推理失败: 模型调用错误: 流式推理失败: API 调用失败: HTTP 403 …`
    /// 同一个「模型调用错误」出现两次，既难读，也让「到底是哪一层出的错」判断失焦。
    ///
    /// 包装方用本方法取代 `format!("{}", e)`，即可只加一层语义、不重复分类前缀。
    pub fn message_without_kind(&self) -> String {
        match self {
            CoreError::ModelError(msg)
            | CoreError::ToolError(msg)
            | CoreError::ContextError(msg)
            | CoreError::SessionError(msg)
            | CoreError::SandboxError(msg)
            | CoreError::TimeoutError(msg) => msg.clone(),
            CoreError::SerializationError(e) => e.to_string(),
            other => other.to_string(),
        }
    }

    /// 判断该错误是否为可重试的瞬时错误（对标 MiMo-Code `isRetryableTransientError`）
    ///
    /// 用于 Layer 2 持久重试机制：只有瞬时错误（网络/超时/限流/5xx）才重试，
    /// 永久错误（认证/配置/不支持）直接失败。
    pub fn is_retryable(&self) -> bool {
        self.category().is_retryable()
    }

    /// 错误分类（借鉴 jcode `ErrorCategory`）
    ///
    /// 将错误映射到语义类别，用于遥测统计、重试决策和用户提示。
    /// `Transient` 类别可重试，其他类别为确定性失败。
    pub fn category(&self) -> ErrorCategory {
        match self {
            CoreError::TimeoutError(_) => ErrorCategory::ProviderTimeout,
            CoreError::ModelError(msg) => {
                let lower = msg.to_lowercase();
                // 认证失败
                if lower.contains("401")
                    || lower.contains("unauthorized")
                    || lower.contains("invalid api key")
                    || lower.contains("invalid x-api-key")
                    || lower.contains("authentication")
                {
                    return ErrorCategory::AuthFailed;
                }
                // 限流
                if lower.contains("429")
                    || lower.contains("rate limit")
                    || lower.contains("速率限制")
                    || lower.contains("too many requests")
                    || lower.contains("overloaded")
                {
                    return ErrorCategory::RateLimited;
                }
                // 5xx 服务器错误
                if lower.contains("500")
                    || lower.contains("502")
                    || lower.contains("503")
                    || lower.contains("504")
                    || lower.contains("529")
                    || lower.contains("internal server error")
                    || lower.contains("bad gateway")
                    || lower.contains("service unavailable")
                    || lower.contains("gateway timeout")
                {
                    return ErrorCategory::ProviderError;
                }
                // 4xx 客户端错误（除 401/403/429 外，如 400/404/422）
                // 这类错误重试无意义，应直接失败
                if lower.contains("400")
                    || lower.contains("404")
                    || lower.contains("422")
                    || lower.contains("not found")
                    || lower.contains("bad request")
                    || lower.contains("invalid request")
                    || lower.contains("validation")
                {
                    return ErrorCategory::ClientError;
                }
                // 网络错误
                if lower.contains("timeout")
                    || lower.contains("超时")
                    || lower.contains("connection")
                    || lower.contains("eof")
                    || lower.contains("reset")
                    || lower.contains("broken pipe")
                    || lower.contains("stream")
                    || lower.contains("network")
                {
                    return ErrorCategory::Transient;
                }
                // 其他模型错误（无法分类，保守归为客户端错误，不可重试）
                ErrorCategory::ClientError
            }
            CoreError::ToolError(_) => ErrorCategory::ToolError,
            CoreError::SandboxError(_) => ErrorCategory::PermissionDenied,
            CoreError::IoError(e) => {
                let msg = e.to_string().to_lowercase();
                if msg.contains("connection reset")
                    || msg.contains("broken pipe")
                    || msg.contains("timed out")
                    || msg.contains("temporarily unavailable")
                {
                    ErrorCategory::Transient
                } else {
                    ErrorCategory::Internal
                }
            }
            CoreError::ContextError(_) => ErrorCategory::ContextLimit,
            CoreError::SessionError(_) => ErrorCategory::Internal,
            CoreError::InvalidStateTransition { .. } => ErrorCategory::Internal,
            CoreError::Internal(_) => ErrorCategory::Internal,
            CoreError::SerializationError(_) => ErrorCategory::Internal,
            // P0-1：钩子门控拒绝归属权限拒绝类：确定性失败，不重试、不故障转移
            CoreError::HookGateDenied(_) => ErrorCategory::PermissionDenied,
        }
    }
}

/// 错误类别（借鉴 jcode `ErrorCategory`）
///
/// 用于遥测分类和重试决策。`Transient` 可重试，其他为确定性失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    /// Provider 超时
    ProviderTimeout,
    /// 认证失败（401/403/API Key 无效）
    AuthFailed,
    /// 限流（429）
    RateLimited,
    /// Provider 服务器错误（5xx）
    ProviderError,
    /// 客户端错误（4xx，除 401/403/429 外，如 400/404/422）
    ClientError,
    /// 瞬时网络错误（连接重置/断流/DNS）
    Transient,
    /// 工具执行错误
    ToolError,
    /// MCP 协议错误
    McpError,
    /// 权限不足
    PermissionDenied,
    /// 上下文超限
    ContextLimit,
    /// 内部错误（状态/序列化/会话）
    Internal,
}

impl ErrorCategory {
    /// 是否可重试
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            ErrorCategory::Transient
                | ErrorCategory::ProviderTimeout
                | ErrorCategory::RateLimited
                | ErrorCategory::ProviderError
        )
    }

    /// 是否应触发 provider 故障转移
    pub fn should_failover(&self) -> bool {
        matches!(
            self,
            ErrorCategory::ProviderTimeout
                | ErrorCategory::ProviderError
                | ErrorCategory::Transient
        )
    }
}

/// 核心引擎的 Result 类型别名
pub type CoreResult<T> = Result<T, CoreError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_core_error_retryable() {
        // 可重试
        assert!(CoreError::TimeoutError("推理超时".into()).is_retryable());
        assert!(CoreError::ModelError("429 Too Many Requests".into()).is_retryable());
        assert!(CoreError::ModelError("503 Service Unavailable".into()).is_retryable());
        assert!(CoreError::ModelError("connection reset by peer".into()).is_retryable());
        assert!(CoreError::ModelError("stream interrupted".into()).is_retryable());
        assert!(CoreError::ModelError("网络连接超时".into()).is_retryable());
    }

    #[test]
    fn test_core_error_non_retryable() {
        // 不可重试
        assert!(!CoreError::ModelError("401 Unauthorized".into()).is_retryable());
        assert!(!CoreError::ModelError("404 Not Found".into()).is_retryable());
        assert!(!CoreError::ToolError("工具不存在".into()).is_retryable());
        assert!(!CoreError::ContextError("上下文过长".into()).is_retryable());
        assert!(!CoreError::SessionError("会话不存在".into()).is_retryable());
        assert!(!CoreError::Internal("内部错误".into()).is_retryable());
    }

    /// P0-1：钩子门控拒绝是策略性终止——归类 PermissionDenied，不可重试
    #[test]
    fn test_hook_gate_denied_is_non_retryable_permission() {
        let err = CoreError::HookGateDenied("策略不允许".into());
        assert_eq!(err.category(), ErrorCategory::PermissionDenied);
        assert!(!err.is_retryable(), "门控拒绝不得触发任务重试");
        let rendered = format!("{err}");
        assert!(rendered.contains("策略不允许"), "错误展示应携带原因: {rendered}");
    }

    #[test]
    fn test_error_category_classification() {
        // 超时
        assert_eq!(
            CoreError::TimeoutError("推理超时".into()).category(),
            ErrorCategory::ProviderTimeout
        );
        // 认证失败
        assert_eq!(
            CoreError::ModelError("401 Unauthorized".into()).category(),
            ErrorCategory::AuthFailed
        );
        assert_eq!(
            CoreError::ModelError("invalid api key".into()).category(),
            ErrorCategory::AuthFailed
        );
        // 限流
        assert_eq!(
            CoreError::ModelError("429 Too Many Requests".into()).category(),
            ErrorCategory::RateLimited
        );
        // 5xx
        assert_eq!(
            CoreError::ModelError("503 Service Unavailable".into()).category(),
            ErrorCategory::ProviderError
        );
        // 4xx 客户端错误
        assert_eq!(
            CoreError::ModelError("404 Not Found".into()).category(),
            ErrorCategory::ClientError
        );
        assert_eq!(
            CoreError::ModelError("400 Bad Request".into()).category(),
            ErrorCategory::ClientError
        );
        // 瞬时网络错误
        assert_eq!(
            CoreError::ModelError("connection reset by peer".into()).category(),
            ErrorCategory::Transient
        );
        assert_eq!(
            CoreError::ModelError("stream interrupted".into()).category(),
            ErrorCategory::Transient
        );
        // 工具错误
        assert_eq!(
            CoreError::ToolError("工具不存在".into()).category(),
            ErrorCategory::ToolError
        );
        // 上下文超限
        assert_eq!(
            CoreError::ContextError("上下文过长".into()).category(),
            ErrorCategory::ContextLimit
        );
    }

    #[test]
    fn test_error_category_retryable_and_failover() {
        // 可重试
        assert!(ErrorCategory::Transient.is_retryable());
        assert!(ErrorCategory::ProviderTimeout.is_retryable());
        assert!(ErrorCategory::RateLimited.is_retryable());
        assert!(ErrorCategory::ProviderError.is_retryable());
        // 不可重试
        assert!(!ErrorCategory::AuthFailed.is_retryable());
        assert!(!ErrorCategory::ClientError.is_retryable());
        assert!(!ErrorCategory::ToolError.is_retryable());
        assert!(!ErrorCategory::PermissionDenied.is_retryable());
        assert!(!ErrorCategory::ContextLimit.is_retryable());
        assert!(!ErrorCategory::Internal.is_retryable());

        // 故障转移
        assert!(ErrorCategory::ProviderTimeout.should_failover());
        assert!(ErrorCategory::ProviderError.should_failover());
        assert!(ErrorCategory::Transient.should_failover());
        assert!(!ErrorCategory::AuthFailed.should_failover());
        assert!(!ErrorCategory::RateLimited.should_failover());
    }
}
