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

impl ToolError {
    /// 稳定的机器可读错误码（对标 DSH `tool/result.error.code`）。
    ///
    /// 与展示文案解耦：文案可随时润色，码用于模型自纠与统计，承诺稳定。
    pub fn code(&self) -> &'static str {
        match self {
            Self::ToolNotFound(_) => "TOOL_NOT_FOUND",
            Self::InvalidArguments { .. } => "INVALID_ARGS",
            Self::TimeoutError(_) => "TIMEOUT",
            Self::PermissionDenied(_) | Self::RequiresApproval(_) => "PERMISSION_DENIED",
            Self::RequestNotFound(_) => "NOT_FOUND",
            Self::Cancelled => "CANCELLED",
            Self::NameConflict(_) => "NAME_CONFLICT",
            Self::ExecutionFailed { .. } | Self::Internal(_) => "EXECUTION_FAILED",
        }
    }

    /// 转成带显式错误码的失败结果。
    pub fn into_failure(self, tool_name: impl Into<String>) -> crate::types::ToolExecutionResult {
        crate::types::ToolExecutionResult::failure_with_code(
            tool_name,
            self.to_string(),
            self.code(),
        )
    }
}

/// 工具系统的 Result 类型别名
pub type ToolResult<T> = Result<T, ToolError>;
