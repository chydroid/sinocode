//! # SinoCode Sandbox - 安全沙箱
//!
//! 安全沙箱负责：
//! 1. 文件系统隔离：限制 Agent 可读写的目录范围
//! 2. 网络限制：可配置允许/禁止的域名和 IP
//! 3. 权限管理：分级审批策略
//! 4. 审计日志：完整的操作记录
//! 5. 沙箱守卫：统一的安全检查入口
//! 6. OS 级隔离：bubblewrap/sandbox-exec/进程级限制
//! 7. 审批队列：异步审批请求管理 + TTL 过期清理 + 磁盘持久化

pub mod approval_queue;
pub mod audit;
pub mod config;
pub mod error;
pub mod guard;
pub mod os_sandbox;
pub mod permission;
pub mod security;

pub use approval_queue::{ApprovalQueue, QueueEntry};
pub use audit::{ApprovalPhase, AuditEntry, AuditFilter, AuditLogger, DenyStats};
pub use config::{ApprovalPolicy, SandboxConfig};
pub use error::SandboxError;
pub use guard::SandboxGuard;
pub use os_sandbox::{
    execute_in_sandbox, NetworkPolicy, OsSandboxConfig, OsSandboxError, SandboxOutput,
};
pub use permission::{
    is_catastrophic_command, ActionTier, ApprovalResult, OperationRequest, OperationType,
    Permission, PermissionManager, PermissionNotifier, PermissionRequest, PermissionResult,
    RiskLevel,
};
pub use security::{
    evaluate_call, redact, GuardPolicy, Rule, RuleSet, SecurityJournal, SecurityMode,
    SecurityObservation, Severity, Signal, Verdict,
};
