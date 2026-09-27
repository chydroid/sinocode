// =============================================================================
// CnCoder Models - 错误类型
// =============================================================================

use thiserror::Error;

/// 模型层的错误类型
#[derive(Error, Debug)]
pub enum ModelError {
    /// API 调用失败
    #[error("API 调用失败: {0}")]
    ApiError(String),

    /// API Key 未配置
    #[error("未配置 API Key")]
    MissingApiKey(String),

    /// 认证失败
    #[error("认证失败: {0}")]
    AuthenticationError(String),

    /// 请求超时
    #[error("请求超时: {0}")]
    TimeoutError(String),

    /// 速率限制
    #[error("速率限制: {0}")]
    RateLimitError(String),

    /// 模型不支持请求的功能
    #[error("模型不支持: {0}")]
    UnsupportedFeature(String),

    /// 上下文窗口溢出
    #[error("上下文窗口溢出: {0}")]
    ContextOverflow(String),

    /// 响应解析失败
    #[error("响应解析失败: {0}")]
    ParseError(String),

    /// 请求构建失败
    #[error("请求错误: {0}")]
    RequestError(String),

    /// 流式响应错误
    #[error("流式响应错误: {0}")]
    StreamError(String),

    /// HTTP 请求错误
    #[error("HTTP 错误: {0}")]
    HttpError(#[from] reqwest::Error),

    /// JSON 序列化错误
    #[error("JSON 错误: {0}")]
    JsonError(#[from] serde_json::Error),

    /// 所有模型（含回退链）均请求失败
    #[error("所有模型均请求失败（主模型及回退链）")]
    AllModelsFailed,

    /// 请求被取消（停止任务打断重试退避/等待网络恢复）
    #[error("请求已取消")]
    Cancelled,
}

impl ModelError {
    /// 判断该错误是否为可重试的瞬时错误（对标 MiMo-Code `isRetryableTransientError`）
    ///
    /// 可重试：网络错误、超时、速率限制、5xx 服务器错误、流中断
    /// 不可重试：认证失败、API Key 缺失、功能不支持、上下文溢出、解析错误
    pub fn is_retryable(&self) -> bool {
        match self {
            ModelError::TimeoutError(_) => true,
            ModelError::RateLimitError(_) => true,
            ModelError::RequestError(_) => true,
            ModelError::HttpError(_) => true,
            ModelError::StreamError(_) => true,
            // API 错误需要检查状态码
            ModelError::ApiError(msg) => {
                // 检查是否包含可重试的 HTTP 状态码 (429/500/502/503/504/529)
                let lower = msg.to_lowercase();
                lower.contains("429")
                    || lower.contains("500")
                    || lower.contains("502")
                    || lower.contains("503")
                    || lower.contains("504")
                    || lower.contains("529")
                    || lower.contains("rate limit")
                    || lower.contains("overloaded")
                    || lower.contains("too many requests")
                    || lower.contains("service unavailable")
                    || lower.contains("bad gateway")
                    || lower.contains("internal server error")
                    || lower.contains("gateway timeout")
            }
            // 不可重试的错误
            ModelError::MissingApiKey(_) => false,
            ModelError::AuthenticationError(_) => false,
            ModelError::UnsupportedFeature(_) => false,
            ModelError::ContextOverflow(_) => false,
            ModelError::ParseError(_) => false,
            ModelError::JsonError(_) => false,
            ModelError::AllModelsFailed => false,
            ModelError::Cancelled => false,
        }
    }
}

/// 模型层的 Result 类型别名
pub type ModelResult<T> = Result<T, ModelError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retryable_errors() {
        // 可重试的瞬时错误
        assert!(ModelError::TimeoutError("请求超时".into()).is_retryable());
        assert!(ModelError::RateLimitError("速率限制".into()).is_retryable());
        assert!(ModelError::RequestError("connection reset".into()).is_retryable());
        assert!(ModelError::StreamError("stream interrupted".into()).is_retryable());
        assert!(ModelError::ApiError("HTTP 429: Too Many Requests".into()).is_retryable());
        assert!(ModelError::ApiError("HTTP 503: Service Unavailable".into()).is_retryable());
        assert!(ModelError::ApiError("rate limit exceeded".into()).is_retryable());
        assert!(ModelError::ApiError("Provider is overloaded".into()).is_retryable());
    }

    #[test]
    fn test_non_retryable_errors() {
        // 不可重试的永久错误
        assert!(!ModelError::MissingApiKey("openai".into()).is_retryable());
        assert!(!ModelError::AuthenticationError("无效的 API Key".into()).is_retryable());
        assert!(!ModelError::UnsupportedFeature("不支持的功能".into()).is_retryable());
        assert!(!ModelError::ContextOverflow("上下文过长".into()).is_retryable());
        assert!(!ModelError::ParseError("JSON 解析失败".into()).is_retryable());
        assert!(!ModelError::AllModelsFailed.is_retryable());
        // 400 客户端错误不含可重试状态码
        assert!(!ModelError::ApiError("HTTP 400: Bad Request".into()).is_retryable());
        assert!(!ModelError::ApiError("HTTP 404: Not Found".into()).is_retryable());
    }
}
