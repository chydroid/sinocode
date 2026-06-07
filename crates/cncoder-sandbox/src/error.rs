// =============================================================================
// CnCoder Sandbox - 错误类型
// =============================================================================

use thiserror::Error;

#[derive(Error, Debug)]
pub enum SandboxError {
    #[error("权限不足: {0}")]
    PermissionDenied(String),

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