// =============================================================================
// SinoCode Tools - 错误类型
// =============================================================================

use thiserror::Error;

/// 工具系统的错误类型
#[derive(Error, Debug)]
pub enum ToolError {
    /// 工具未注册
    #[error("工具未注册: {0}")]
    ToolNotFound(String),

    /// 工具执行失败
    #[error("工具执行失败 [{tool}]: {message}")]
    ExecutionFailed { tool: String, message: String },

    /// 工具参数错误
    #[error("工具参数错误 [{tool}]: {message}")]
    InvalidArguments { tool: String, message: String },

    /// 工具执行超时
    #[error("工具执行超时: {0}")]
    TimeoutError(String),

    /// 工具权限不足
    #[error("工具权限不足: {0}")]
    PermissionDenied(String),

    /// 需要审批
    #[error("需要审批: {0}")]
    RequiresApproval(String),

    /// 工具注册冲突
    #[error("工具名称冲突: {0}")]
    NameConflict(String),

    /// 内部错误
    #[error("工具内部错误: {0}")]
    Internal(String),

    /// 请求已取消
    #[error("请求已取消")]
    Cancelled,

    /// 请求未找到
    #[error("请求未找到: {0}")]
    RequestNotFound(String),
}

/// 工具系统的 Result 类型别名
pub type ToolResult<T> = Result<T, ToolError>;
