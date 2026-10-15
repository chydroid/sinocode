// =============================================================================
// SinoCode Sandbox - 错误类型
// =============================================================================

use thiserror::Error;

#[derive(Error, Debug)]
pub enum SandboxError {
    #[error("权限不足: {0}")]
    PermissionDenied(String),

    /// 权限不足但可询问用户（区别于不可覆盖的 `PermissionDenied`）。
    /// 调用方应把此类操作汇入用户审批对话框（拒绝/本次允许/始终允许）。
    #[error("需要审批: {0}")]
    ApprovalRequired(String),

    #[error("沙箱配置错误: {0}")]
    ConfigError(String),

    #[error("文件系统访问被拒绝: {0}")]
    FileSystemDenied(String),

    #[error("网络访问被拒绝: {0}")]
    NetworkDenied(String),

    #[error("审计日志错误: {0}")]
    AuditError(String),
}

pub type SandboxResult<T> = Result<T, SandboxError>;
