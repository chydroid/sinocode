// =============================================================================
// CnCoder Sandbox - 沙箱守卫
// =============================================================================
// 统一的安全检查入口，整合权限管理和审计日志

use crate::audit::{AuditEntry, AuditFilter, AuditLogger};
use crate::config::SandboxConfig;
use crate::error::{SandboxError, SandboxResult};
use crate::permission::{ApprovalResult, OperationRequest, PermissionManager};

/// 沙箱守卫
/// 统一的安全检查入口，整合权限管理和审计日志
pub struct SandboxGuard {
    permission_manager: PermissionManager,
    audit_logger: AuditLogger,
    config: SandboxConfig,
}

impl SandboxGuard {
    pub fn new(config: SandboxConfig) -> Self {
        // 使用配置中的日志目录，默认使用当前目录下的 .cncoder/sandbox/logs
        let log_dir = dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("cncoder")
            .join("sandbox")
            .join("logs");

        let audit_logger = AuditLogger::new(log_dir);
        let permission_manager = PermissionManager::new(config.clone());

        Self {
            permission_manager,
            audit_logger,
            config,
        }
    }

    /// 使用自定义日志目录创建
    pub fn with_log_dir(config: SandboxConfig, log_dir: std::path::PathBuf) -> Self {
        let audit_logger = AuditLogger::new(log_dir);
        let permission_manager = PermissionManager::new(config.clone());

        Self {
            permission_manager,
            audit_logger,
            config,
        }
    }

    /// 检查并记录操作
    /// 如果操作被拒绝，记录审计日志并返回错误
    pub async fn guard_operation(&mut self, request: OperationRequest) -> SandboxResult<()> {
        // 1. 先进行权限检查
        let check_result = self.permission_manager.check_operation(&request);

        // 2. 如果权限检查通过且可以自动审批，标记为自动审批
        let result = if check_result.is_allowed() && self.permission_manager.auto_approve_low_risk(&request) {
            ApprovalResult::AutoApproved
        } else {
            check_result
        };

        // 3. 创建审计日志条目
        let details = if !result.is_allowed() {
            if let ApprovalResult::Denied { ref reason } = result {
                Some(reason.clone())
            } else {
                None
            }
        } else {
            None
        };

        let entry = AuditEntry {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: chrono::Utc::now(),
            operation: request.operation.clone(),
            target: request.target.clone(),
            risk_level: request.risk_level.clone(),
            result: result.clone(),
            details,
        };

        // 4. 记录审计日志
        self.audit_logger.log(entry).await;

        // 5. 返回结果
        if result.is_allowed() {
            Ok(())
        } else {
            match result {
                ApprovalResult::Denied { reason } => {
                    Err(SandboxError::PermissionDenied(reason))
                }
                _ => {
                    Err(SandboxError::PermissionDenied("操作被拒绝".to_string()))
                }
            }
        }
    }

    /// 获取审计日志
    pub fn audit_log(&self) -> &AuditLogger {
        &self.audit_logger
    }

    /// 获取权限管理器
    pub fn permissions(&self) -> &PermissionManager {
        &self.permission_manager
    }

    /// 获取权限管理器的可变引用（用于授予/撤销权限）
    pub fn permissions_mut(&mut self) -> &mut PermissionManager {
        &mut self.permission_manager
    }

    /// 获取配置
    pub fn config(&self) -> &SandboxConfig {
        &self.config
    }

    /// 持久化审计日志到磁盘
    pub async fn flush_audit(&self) -> SandboxResult<()> {
        self.audit_logger.flush().await
    }

    /// 加载历史审计日志
    pub async fn load_audit(&mut self) -> SandboxResult<()> {
        self.audit_logger.load().await
    }

    /// 查询审计日志
    pub fn query_audit(&self, filter: AuditFilter) -> Vec<&AuditEntry> {
        self.audit_logger.query(filter)
    }

    /// 获取最近的高风险操作
    pub fn recent_high_risk(&self, count: usize) -> Vec<&AuditEntry> {
        self.audit_logger.recent_high_risk(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::{OperationType, RiskLevel};

    fn test_config() -> SandboxConfig {
        SandboxConfig::default()
    }

    #[tokio::test]
    async fn test_guard_approve_file_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
        );
        assert!(guard.guard_operation(request).await.is_ok());
    }

    #[tokio::test]
    async fn test_guard_deny_dangerous_command() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "sudo rm -rf /".to_string(),
            RiskLevel::Dangerous,
        );
        assert!(guard.guard_operation(request).await.is_err());
    }

    #[tokio::test]
    async fn test_guard_deny_protected_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::FileRead,
            ".env".to_string(),
            RiskLevel::Medium,
        );
        assert!(guard.guard_operation(request).await.is_err());
    }

    #[tokio::test]
    async fn test_guard_audit_logging() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        // 允许的操作
        let request1 = OperationRequest::new(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
        );
        guard.guard_operation(request1).await.unwrap();

        // 拒绝的操作
        let request2 = OperationRequest::new(
            OperationType::CommandExecute,
            "sudo rm -rf /".to_string(),
            RiskLevel::Dangerous,
        );
        guard.guard_operation(request2).await.unwrap_err();

        // 应该有 2 条审计日志
        assert_eq!(guard.audit_log().count(), 2);

        // 查询被拒绝的操作
        let filter = AuditFilter {
            denied_only: true,
            ..Default::default()
        };
        let denied = guard.query_audit(filter);
        assert_eq!(denied.len(), 1);
    }

    #[tokio::test]
    async fn test_guard_network_disabled() {
        let mut config = test_config();
        config.network_enabled = false;
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(config, dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::NetworkAccess,
            "https://example.com".to_string(),
            RiskLevel::Low,
        );
        assert!(guard.guard_operation(request).await.is_err());
    }

    #[tokio::test]
    async fn test_guard_flush_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();

        // 写入
        let mut guard = SandboxGuard::with_log_dir(test_config(), path.clone());
        let request = OperationRequest::new(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
        );
        guard.guard_operation(request).await.unwrap();
        guard.flush_audit().await.unwrap();

        // 重新加载
        let mut guard2 = SandboxGuard::with_log_dir(test_config(), path);
        guard2.load_audit().await.unwrap();
        assert_eq!(guard2.audit_log().count(), 1);
    }

    #[tokio::test]
    async fn test_guard_auto_approve_low_risk() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
        );
        // 非严格模式下低风险操作应该被自动审批
        assert!(guard.guard_operation(request).await.is_ok());
    }
}
