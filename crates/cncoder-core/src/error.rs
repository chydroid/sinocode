// =============================================================================
// CnCoder Core - 错误类型定义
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
}

impl CoreError {
    /// 判断该错误是否为可重试的瞬时错误（对标 MiMo-Code `isRetryableTransientError`）
    ///
    /// 用于 Layer 2 持久重试机制：只有瞬时错误（网络/超时/限流/5xx）才重试，
    /// 永久错误（认证/配置/不支持）直接失败。
    pub fn is_retryable(&self) -> bool {
        match self {
            CoreError::TimeoutError(_) => true,
            CoreError::ModelError(msg) => {
                let lower = msg.to_lowercase();
                lower.contains("timeout")
                    || lower.contains("超时")
                    || lower.contains("429")
                    || lower.contains("rate limit")
                    || lower.contains("速率限制")
                    || lower.contains("too many requests")
                    || lower.contains("overloaded")
                    || lower.contains("500")
                    || lower.contains("502")
                    || lower.contains("503")
                    || lower.contains("504")
                    || lower.contains("529")
                    || lower.contains("internal server error")
                    || lower.contains("bad gateway")
                    || lower.contains("service unavailable")
                    || lower.contains("gateway timeout")
                    || lower.contains("connection")
                    || lower.contains("eof")
                    || lower.contains("reset")
                    || lower.contains("broken pipe")
                    || lower.contains("stream")
                    || lower.contains("network")
            }
            // IO 错误中只有部分可重试（连接重置等）
            CoreError::IoError(e) => {
                let msg = e.to_string().to_lowercase();
                msg.contains("connection reset")
                    || msg.contains("broken pipe")
                    || msg.contains("timed out")
                    || msg.contains("temporarily unavailable")
            }
            // 不可重试的错误
            _ => false,
        }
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
}