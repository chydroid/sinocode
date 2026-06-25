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
}

/// 模型层的 Result 类型别名
pub type ModelResult<T> = Result<T, ModelError>;