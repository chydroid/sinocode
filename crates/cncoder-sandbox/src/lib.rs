// =============================================================================
// CnCoder Sandbox - 安全沙箱
// =============================================================================
// 安全沙箱负责：
// 1. 文件系统隔离：限制 Agent 可读写的目录范围
// 2. 网络限制：可配置允许/禁止的域名和 IP
// 3. 权限管理：分级审批策略
// 4. 审计日志：完整的操作记录
// 5. 沙箱守卫：统一的安全检查入口
// =============================================================================

pub mod audit;
pub mod config;
pub mod error;
pub mod guard;
pub mod permission;

pub use audit::{AuditEntry, AuditFilter, AuditLogger};
pub use config::SandboxConfig;
pub use error::SandboxError;
pub use guard::SandboxGuard;
pub use permission::{ApprovalResult, OperationRequest, OperationType, Permission, PermissionManager, RiskLevel};
