// =============================================================================
// SinoCode Sandbox - 沙箱守卫
// =============================================================================
// 统一的安全检查入口，整合权限管理和审计日志

use crate::audit::{ApprovalPhase, AuditEntry, AuditFilter, AuditLogger, DenyStats};
use crate::config::{ApprovalPolicy, SandboxConfig};
use crate::error::{SandboxError, SandboxResult};
use crate::permission::{
    ActionTier, ApprovalResult, OperationRequest, OperationType, PermissionManager,
    PermissionRequest, PermissionResult,
};

/// 环境变量覆盖：`SINOCODE_APPROVAL_POLICY=ask|never`
///
/// 只由生产入口 `SandboxGuard::new` 调用；`with_log_dir`（测试/显式日志目录）
/// 不读环境，保证单测结果与环境无关。配置文件的接线
/// （`[sandbox].approval_policy`）留待后续版本，避免为新增字段触发
/// `sinocode-core` 的级联重编。
fn apply_env_overrides(config: &mut SandboxConfig) {
    if let Ok(value) = std::env::var("SINOCODE_APPROVAL_POLICY") {
        match ApprovalPolicy::parse(&value) {
            Some(policy) => config.approval_policy = policy,
            None => tracing::warn!(
                "忽略未知的 SINOCODE_APPROVAL_POLICY 值 {:?}（仅支持 ask / never）",
                value
            ),
        }
    }
}

/// 沙箱守卫
/// 统一的安全检查入口，整合权限管理和审计日志
#[derive(Clone)]
pub struct SandboxGuard {
    permission_manager: PermissionManager,
    audit_logger: AuditLogger,
    config: SandboxConfig,
}

impl SandboxGuard {
    pub fn new(config: SandboxConfig) -> Self {
        // 使用配置中的日志目录，默认使用当前目录下的 .sinocode/sandbox/logs
        let log_dir = dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("sinocode")
            .join("sandbox")
            .join("logs");

        // 白名单绝对化后再交给权限管理器与 config()：两处必须是同一口径，
        // 否则 GUI/CLI 读 config() 展示的放行范围与实际判定不一致
        let mut config = config;
        config.absolutize_allowed_paths();
        apply_env_overrides(&mut config);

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
        let mut config = config;
        config.absolutize_allowed_paths();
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
    ///
    /// 审批流程设计，整合 ActionTier 分级和 PermissionRequest 通知：
    /// 1. 先进行硬性安全检查（危险命令、黑名单、路径越界等），任何拒绝直接终止
    /// 2. `approval_policy=never`：在派发应答者之前确定性拒绝所有需审批操作（权威策略）
    /// 3. 硬性检查通过后，调用 `classify_action` 推导 ActionTier：
    ///    - `AutoAllowed`：白名单内或低风险自动放行，记录审计 tier=AutoAllowed
    ///    - `RequiresPermission` 且已注入 notifier：构造 PermissionRequest 请求用户审批，
    ///      审计 tier=RequiresPermission 并关联 permission_request_id
    ///    - `RequiresPermission` 但未注入 notifier：回退到 check_operation 的结果
    ///      （保持向后兼容，避免未集成审批 UI 的调用方行为回退）
    /// 4. 所有路径均记录审计日志，便于后续审计分析
    pub async fn guard_operation(&mut self, request: OperationRequest) -> SandboxResult<()> {
        // 1. 先进行硬性安全检查（危险命令、黑名单、路径越界等）
        let check_result = self.permission_manager.check_operation(&request);

        // approval_policy=never 是权威策略：必须在任何应答者派发之前确定性拒绝
        // 所有需要审批的操作（对照 DSH 的审批子系统文档：never 先于 waterfall
        // 派发生效，后注册的 answerer 也绕不过）。此前 never 只在
        // `!has_notifier()` 分支里检查，GUI/CLI 注入 notifier 后会被完全忽略。
        // 边界：AutoAllowed 与不可询问的硬拒（破坏性命令/受保护文件）保持原语义。
        if self.config.approval_policy == ApprovalPolicy::Never {
            let would_ask = if check_result.is_allowed() {
                self.permission_manager.classify_action(&request) == ActionTier::RequiresPermission
            } else {
                // 硬性拒绝里「可询问命令」与「受保护文件（知情后按路径放行）」
                // 会进入审批链路；破坏性命令等不可询问。
                check_result.is_protected_file_denial()
                    || (matches!(request.operation, OperationType::CommandExecute)
                        && !self
                            .permission_manager
                            .is_destructive_command(&request.target))
            };
            if would_ask {
                let reason = "approval_policy=never：该操作需要审批，按策略确定性拒绝".to_string();
                let entry = AuditLogger::create_entry_with_tier(
                    request.operation.clone(),
                    request.target.clone(),
                    request.risk_level.clone(),
                    ApprovalResult::Denied {
                        reason: reason.clone(),
                    },
                    Some(reason.clone()),
                    Some(ActionTier::RequiresPermission),
                    None,
                )
                .with_phase(ApprovalPhase::Decided)
                .with_decided_by("policy.never");
                self.audit_logger.log(entry).await;
                return Err(SandboxError::PermissionDenied(reason));
            }
        }

        // 2. 硬性检查拒绝：区分"不可覆盖的破坏性命令"与"权限不足但可询问"两类。
        //    破坏性命令（rm -rf /、format、黑名单等）直接硬拒、绝不弹窗；
        //    其余权限不足的命令（白名单外、严格模式未知命令）返回 ApprovalRequired，
        //    由调用方汇入用户审批对话框（拒绝/本次允许/始终允许）。
        if !check_result.is_allowed() {
            let details = match &check_result {
                ApprovalResult::Denied { reason } => Some(reason.clone()),
                _ => None,
            };
            // 是否可询问：命令操作且非破坏性，或受保护文件/目录（用户知情后
            // 可按精确路径放行）。其余文件/网络操作保持原硬拒语义。
            // 受保护文件过去一律硬拒、连审批条都不弹，用户既看不到「为什么」也
            // 没有授权途径（2026-11-29 `.env` 实测）；现在改为可询问，由界面
            // 做敏感信息告知 + 二次确认后按路径放行。
            let is_askable_command = matches!(request.operation, OperationType::CommandExecute)
                && !self
                    .permission_manager
                    .is_destructive_command(&request.target);
            let is_protected_file = check_result.is_protected_file_denial();
            if is_askable_command || is_protected_file {
                // 用户在上一轮审批条里已经「本次允许」过同一操作：这次放行并消费授权。
                // 没有这一步，执行器的 approve_once 守卫解不开沙箱门，批准完下一轮
                // 还会再弹一遍（v1.0.538 修的死循环）。只覆盖可询问命令，
                // 受保护文件走按路径授权（持久化白名单），不走一次性授权。
                if is_askable_command
                    && self
                        .permission_manager
                        .take_once_grant(&request.operation, &request.target)
                {
                    let entry = AuditLogger::create_entry_with_tier(
                        request.operation.clone(),
                        request.target.clone(),
                        request.risk_level.clone(),
                        ApprovalResult::Approved,
                        Some("用户已批准本次操作（会话内一次性授权）".to_string()),
                        Some(ActionTier::RequiresPermission),
                        None,
                    )
                    .with_phase(ApprovalPhase::Decided)
                    .with_decided_by("once_grant");
                    self.audit_logger.log(entry).await;
                    return Ok(());
                }
                let reason = match &check_result {
                    ApprovalResult::Denied { reason } => reason.clone(),
                    _ => "权限不足，需要用户确认".to_string(),
                };
                let decided_by = if is_protected_file {
                    "protected_file.askable"
                } else {
                    "hard_deny"
                };
                let entry = AuditLogger::create_entry_with_tier(
                    request.operation.clone(),
                    request.target.clone(),
                    request.risk_level.clone(),
                    check_result.clone(),
                    Some(reason.clone()),
                    Some(ActionTier::RequiresPermission),
                    None,
                )
                .with_phase(ApprovalPhase::Decided)
                .with_decided_by(decided_by);
                self.audit_logger.log(entry).await;
                return Err(SandboxError::ApprovalRequired(reason));
            }

            // 破坏性命令（或非命令操作）：硬性拒绝并记录审计（无审批请求 ID）
            let entry = AuditLogger::create_entry_with_tier(
                request.operation.clone(),
                request.target.clone(),
                request.risk_level.clone(),
                check_result.clone(),
                details,
                Some(ActionTier::RequiresPermission),
                None,
            )
            .with_phase(ApprovalPhase::Decided)
            .with_decided_by("hard_deny");
            self.audit_logger.log(entry).await;

            return match check_result {
                ApprovalResult::Denied { reason } => Err(SandboxError::PermissionDenied(reason)),
                _ => Err(SandboxError::PermissionDenied("操作被拒绝".to_string())),
            };
        }

        // 3. 硬性检查通过，调用 classify_action 推导 ActionTier
        let tier = self.permission_manager.classify_action(&request);

        // 4. 根据 ActionTier 和 notifier 是否注入决定审批流程
        //    元组第三项是决定来源，写入审计的 `decided_by`（用于复盘"谁放行的"）。
        let (final_result, permission_request_id, decided_by) = match tier {
            ActionTier::AutoAllowed => (ApprovalResult::AutoApproved, None, "policy.auto_allowed"),
            ActionTier::RequiresPermission => {
                // 检查是否注入了 notifier
                // 未注入时按 approval_policy 决定：Ask 兼容回退，Never fail-closed
                if !self.permission_manager.has_notifier() {
                    // 兼容路径：回退到 check_operation 的结果（已通过硬性检查）
                    // 若 auto_approve_low_risk 也匹配，标记为 AutoApproved
                    let result = if self.permission_manager.auto_approve_low_risk(&request) {
                        ApprovalResult::AutoApproved
                    } else {
                        check_result.clone()
                    };
                    let by = if matches!(result, ApprovalResult::AutoApproved) {
                        "policy.auto_approve_low_risk"
                    } else {
                        // 这条路径没有人工参与：显式记成回退，避免审计看起来像"用户批准"
                        tracing::warn!(
                            "无审批应答者，按 check_operation 结果放行 {:?}: {}",
                            request.operation,
                            request.target
                        );
                        "policy.no_answerer_fallback"
                    };
                    (result, None, by)
                } else {
                    // 已注入 notifier：构造 PermissionRequest 并通过 notifier 请求用户审批
                    let action_desc = format!("{:?}: {}", request.operation, request.target);
                    let perm_request = PermissionRequest::new(
                        action_desc,
                        request.risk_level.clone(),
                        request.target.clone(),
                    );
                    let request_id = perm_request.id.clone();

                    // 先落 `asked`：崩溃/被杀时只留下这条，即可证明"请求已发出但未决定"
                    let asked = AuditLogger::create_entry_with_tier(
                        request.operation.clone(),
                        request.target.clone(),
                        request.risk_level.clone(),
                        ApprovalResult::Pending,
                        Some("已发起审批，等待应答者决定".to_string()),
                        Some(ActionTier::RequiresPermission),
                        Some(request_id.clone()),
                    )
                    .with_phase(ApprovalPhase::Asked);
                    self.audit_logger.log(asked).await;

                    let perm_result = self
                        .permission_manager
                        .request_permission(perm_request)
                        .await;

                    // 将 PermissionResult 转换为 ApprovalResult + 决定来源
                    let (approval, by) = match perm_result {
                        PermissionResult::Approved { message } => {
                            let _ = message; // 审批消息仅用于回显，不影响审计记录
                            (ApprovalResult::Approved, "user")
                        }
                        PermissionResult::Denied { reason } => {
                            (ApprovalResult::Denied { reason }, "user")
                        }
                        PermissionResult::Timeout => (
                            ApprovalResult::Denied {
                                reason: "审批超时，用户未响应".to_string(),
                            },
                            "timeout",
                        ),
                        PermissionResult::Queued { request_id } => {
                            // Queued 状态表示审批已入队但未决，在同步审批流程中视为拒绝
                            // （异步审批场景应由调用方轮询 check_approval 获取最终结果）
                            (
                                ApprovalResult::Denied {
                                    reason: format!(
                                        "审批请求已入队（id={}），但同步流程无法等待异步结果",
                                        request_id
                                    ),
                                },
                                "queued",
                            )
                        }
                    };
                    (approval, Some(request_id), by)
                }
            }
        };

        // 5. 创建审计日志条目（包含 action_tier 和 permission_request_id）
        let details = match &final_result {
            ApprovalResult::Denied { reason } => Some(reason.clone()),
            _ => None,
        };

        let entry = AuditLogger::create_entry_with_tier(
            request.operation.clone(),
            request.target.clone(),
            request.risk_level.clone(),
            final_result.clone(),
            details,
            Some(tier.clone()),
            permission_request_id,
        )
        .with_phase(ApprovalPhase::Decided)
        .with_decided_by(decided_by);

        // 6. 记录审计日志
        self.audit_logger.log(entry).await;

        // 7. 返回结果
        if final_result.is_allowed() {
            Ok(())
        } else {
            match final_result {
                ApprovalResult::Denied { reason } => Err(SandboxError::PermissionDenied(reason)),
                _ => Err(SandboxError::PermissionDenied("操作被拒绝".to_string())),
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

    /// 记一条会话内「本次允许」的一次性授权
    ///
    /// 供宿主在用户批准沙箱审批条后调用：下一轮同一操作（同类型 + 同目标）
    /// 由 `guard_operation` 命中并消费，不再重复弹窗。不落盘、不跨会话，
    /// 也不会放开硬拒类拒绝（破坏性命令、受保护文件、网络禁用）。
    pub fn grant_operation_once(&mut self, operation: &OperationType, target: &str) {
        self.permission_manager
            .grant_operation_once(operation, target);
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

    /// TT-002: 审计拒绝统计（「检查 N 次、拦截 M 次」口径）。
    ///
    /// 把长期「只写不读」的审计日志聚合成可消费的统计，供上层 CLI / hook /
    /// 报告展示。内存视图，进程重启后由 `load_audit` 从 JSONL 重建。
    pub fn query_deny_stats(&self) -> DenyStats {
        self.audit_logger.deny_stats()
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

    /// 2026-11-29：受保护类型文件不再是「硬拒且无途径」，而是可询问类拒绝——
    /// 界面先告知可能含敏感信息，再由用户二次确认按精确路径放行。
    #[tokio::test]
    async fn test_guard_protected_file_is_askable_denial() {
        use crate::error::SandboxError;
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::FileRead,
            "D:/proj/.env".to_string(),
            RiskLevel::Low,
        );
        match guard.guard_operation(request).await {
            Err(SandboxError::ApprovalRequired(reason)) => {
                assert!(
                    reason.starts_with("禁止访问受保护类型文件"),
                    "拒绝原因必须准确指向文件类型，实际: {reason}"
                );
            }
            other => panic!(
                "受保护类型文件应返回 ApprovalRequired（可询问），实际: {:?}",
                other
            ),
        }
    }

    /// v1.0.279 回归：破坏性命令 → 硬性 PermissionDenied（绝不弹窗审批）
    #[tokio::test]
    async fn test_guard_destructive_command_is_hard_denial() {
        use crate::error::SandboxError;
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "rm -rf /".to_string(),
            RiskLevel::Dangerous,
        );
        match guard.guard_operation(request).await {
            Err(SandboxError::PermissionDenied(_)) => {}
            other => panic!(
                "破坏性命令应返回 PermissionDenied（硬拒），实际: {:?}",
                other
            ),
        }
    }

    /// v1.0.279 回归：严格模式下未授权普通命令 → ApprovalRequired（可询问用户三选一）
    #[tokio::test]
    async fn test_guard_scrict_mode_unknown_command_is_approval() {
        use crate::error::SandboxError;
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.strict_mode = true;
        config.allowed_commands = vec!["echo".to_string()];
        let mut guard = SandboxGuard::with_log_dir(config, dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "ls -la".to_string(),
            RiskLevel::High,
        );
        let result = guard.guard_operation(request).await;
        assert!(
            matches!(result, Err(SandboxError::ApprovalRequired(_))),
            "严格模式未知命令应返回 ApprovalRequired，实际: {:?}",
            result
        );
    }

    /// v1.0.538：「本次允许」必须真解得开沙箱门。执行器的 `approve_once` 只解执行器
    /// 那道门，沙箱不认它——批准完下一轮原样再弹。宿主在用户批准后调
    /// [`SandboxGuard::grant_operation_once`]，命中一次即消费。
    #[tokio::test]
    async fn once_grant_unblocks_ask_and_is_consumed() {
        use crate::error::SandboxError;
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.strict_mode = true;
        config.allowed_commands = vec!["echo".to_string()];
        let mut guard = SandboxGuard::with_log_dir(config, dir.path().to_path_buf());

        let ask = || {
            OperationRequest::new(
                OperationType::CommandExecute,
                "ls -la".to_string(),
                RiskLevel::High,
            )
        };
        assert!(matches!(
            guard.guard_operation(ask()).await,
            Err(SandboxError::ApprovalRequired(_))
        ));

        guard.grant_operation_once(&OperationType::CommandExecute, "ls -la");
        guard.guard_operation(ask()).await.unwrap();

        // 一次性授权已被消费：下一轮重新要求审批，不留到以后自动生效
        assert!(matches!(
            guard.guard_operation(ask()).await,
            Err(SandboxError::ApprovalRequired(_))
        ));
    }

    /// 一次性授权只覆盖「可询问」类拒绝，硬拒照样拦得住
    #[tokio::test]
    async fn once_grant_does_not_unblock_hard_denials() {
        use crate::error::SandboxError;
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.strict_mode = true;
        let mut guard = SandboxGuard::with_log_dir(config, dir.path().to_path_buf());

        // 破坏性命令是硬拒，即便记了同键的一次性授权也不该放行
        guard.grant_operation_once(&OperationType::CommandExecute, "sudo rm -rf /");
        let result = guard
            .guard_operation(OperationRequest::new(
                OperationType::CommandExecute,
                "sudo rm -rf /".to_string(),
                RiskLevel::Dangerous,
            ))
            .await;
        assert!(
            matches!(result, Err(SandboxError::PermissionDenied(_))),
            "破坏性命令必须仍是硬拒，实际: {:?}",
            result
        );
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

    // =========================================================================
    // 新增测试：覆盖 ActionTier 分级和 PermissionRequest 审批流程审计
    // =========================================================================

    /// 构造一个始终返回指定 PermissionResult 的通知器
    fn make_notifier(result: PermissionResult) -> crate::permission::PermissionNotifier {
        Box::new(move |_req| {
            let result = result.clone();
            Box::pin(async move { result })
        })
    }

    /// 取最终决定的审计条目（跳过 `asked` 阶段的中间记录）
    fn decided(entries: &std::collections::VecDeque<AuditEntry>) -> &AuditEntry {
        entries
            .iter()
            .rev()
            .find(|e| e.approval_phase != Some(ApprovalPhase::Asked))
            .expect("必须存在 decided 审计条目")
    }

    /// 取 `asked` 阶段的审计条目
    fn asked(entries: &std::collections::VecDeque<AuditEntry>) -> &AuditEntry {
        entries
            .iter()
            .find(|e| e.approval_phase == Some(ApprovalPhase::Asked))
            .expect("必须存在 asked 审计条目")
    }

    /// 验证 AutoAllowed 路径的审计日志：tier=AutoAllowed 且无 permission_request_id
    #[tokio::test]
    async fn test_guard_audit_tier_auto_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
        );
        guard.guard_operation(request).await.unwrap();

        let entries = guard.audit_log().entries();
        assert_eq!(entries.len(), 1);
        let entry = decided(entries);
        assert_eq!(entry.action_tier, Some(ActionTier::AutoAllowed));
        assert!(entry.permission_request_id.is_none());
        assert!(matches!(entry.result, ApprovalResult::AutoApproved));
        assert_eq!(entry.decided_by.as_deref(), Some("policy.auto_allowed"));
        assert_eq!(entry.approval_phase, Some(ApprovalPhase::Decided));
    }

    /// 验证硬性拒绝路径的审计日志：tier=RequiresPermission 且无 permission_request_id
    #[tokio::test]
    async fn test_guard_audit_tier_hard_deny() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "sudo rm -rf /".to_string(),
            RiskLevel::Dangerous,
        );
        let _ = guard.guard_operation(request).await;

        let entries = guard.audit_log().entries();
        assert_eq!(entries.len(), 1);
        let entry = decided(entries);
        // 硬性拒绝归类为 RequiresPermission，但因未走审批流程故无 request_id
        assert_eq!(entry.action_tier, Some(ActionTier::RequiresPermission));
        assert!(entry.permission_request_id.is_none());
        assert!(matches!(entry.result, ApprovalResult::Denied { .. }));
        assert_eq!(entry.decided_by.as_deref(), Some("hard_deny"));
    }

    /// 验证注入审批器后审批通过的审计日志
    #[tokio::test]
    async fn test_guard_with_notifier_approved() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        // 注入始终批准的通知器
        guard
            .permissions_mut()
            .set_notifier(make_notifier(PermissionResult::Approved {
                message: Some("用户批准".to_string()),
            }));

        // 非严格模式下，未知命令 check_command 返回 Approved（白名单外但非严格模式允许）
        // classify_action 会因 RiskLevel::High 返回 RequiresPermission
        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "cargo build".to_string(),
            RiskLevel::High,
        );
        let result = guard.guard_operation(request).await;
        assert!(result.is_ok());

        let entries = guard.audit_log().entries();
        assert_eq!(entries.len(), 2);
        let entry = decided(entries);
        assert_eq!(entry.action_tier, Some(ActionTier::RequiresPermission));
        assert!(entry.permission_request_id.is_some());
        assert!(matches!(entry.result, ApprovalResult::Approved));
        assert_eq!(entry.decided_by.as_deref(), Some("user"));
        // asked / decided 必须共享同一个 request id
        assert_eq!(
            asked(entries).permission_request_id,
            entry.permission_request_id
        );
    }

    /// 验证注入审批器后审批拒绝的审计日志
    #[tokio::test]
    async fn test_guard_with_notifier_denied() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        guard
            .permissions_mut()
            .set_notifier(make_notifier(PermissionResult::Denied {
                reason: "用户拒绝执行".to_string(),
            }));

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "cargo build".to_string(),
            RiskLevel::High,
        );
        let result = guard.guard_operation(request).await;
        assert!(result.is_err());

        let entries = guard.audit_log().entries();
        assert_eq!(entries.len(), 2);
        let entry = decided(entries);
        assert_eq!(entry.action_tier, Some(ActionTier::RequiresPermission));
        assert!(entry.permission_request_id.is_some());
        assert!(matches!(entry.result, ApprovalResult::Denied { .. }));
        assert_eq!(entry.decided_by.as_deref(), Some("user"));
    }

    /// 验证注入审批器后审批超时的审计日志
    #[tokio::test]
    async fn test_guard_with_notifier_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        guard
            .permissions_mut()
            .set_notifier(make_notifier(PermissionResult::Timeout));

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "cargo build".to_string(),
            RiskLevel::High,
        );
        let result = guard.guard_operation(request).await;
        assert!(result.is_err());

        let entries = guard.audit_log().entries();
        assert_eq!(entries.len(), 2);
        let entry = decided(entries);
        assert_eq!(entry.action_tier, Some(ActionTier::RequiresPermission));
        assert!(entry.permission_request_id.is_some());
        // 超时转换为 Denied
        assert!(matches!(entry.result, ApprovalResult::Denied { .. }));
        assert_eq!(entry.decided_by.as_deref(), Some("timeout"));
    }

    /// 验证未注入通知器时 RequiresPermission 操作回退到 check_operation 结果
    ///
    /// 未注入 notifier 时，`guard_operation` 不会走审批流程，而是回退到
    /// `check_operation` 的结果（保持向后兼容）。
    /// 对于非严格模式下的未知命令 `cargo build`，`check_command` 返回 `Approved`，
    /// 因此操作被允许，审计 tier=RequiresPermission 但无 request_id。
    #[tokio::test]
    async fn test_guard_no_notifier_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        // 未注入通知器，RequiresPermission 操作回退到 check_operation 结果
        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "cargo build".to_string(),
            RiskLevel::High,
        );
        // 非严格模式下未知命令被 check_command 允许
        let result = guard.guard_operation(request).await;
        assert!(result.is_ok());

        let entries = guard.audit_log().entries();
        assert_eq!(entries.len(), 1);
        let entry = decided(entries);
        // tier 仍为 RequiresPermission（因 RiskLevel::High），但未走审批流程故无 request_id
        assert_eq!(entry.action_tier, Some(ActionTier::RequiresPermission));
        assert!(entry.permission_request_id.is_none());
        // 回退到 check_operation 的 Approved 结果
        assert!(matches!(entry.result, ApprovalResult::Approved));
        // 关键：必须显式标注这是"无应答者回退"，不能伪装成用户批准
        assert_eq!(
            entry.decided_by.as_deref(),
            Some("policy.no_answerer_fallback")
        );
    }

    /// `approval_policy = never` 时，无应答者必须 fail-closed
    #[tokio::test]
    async fn test_guard_no_notifier_never_policy_denies() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.approval_policy = ApprovalPolicy::Never;
        let mut guard = SandboxGuard::with_log_dir(config, dir.path().to_path_buf());

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "cargo build".to_string(),
            RiskLevel::High,
        );
        let result = guard.guard_operation(request).await;
        assert!(result.is_err(), "never 策略下无应答者必须拒绝");

        let entries = guard.audit_log().entries();
        assert_eq!(entries.len(), 1);
        let entry = decided(entries);
        assert_eq!(entry.action_tier, Some(ActionTier::RequiresPermission));
        assert!(matches!(entry.result, ApprovalResult::Denied { .. }));
        assert_eq!(entry.decided_by.as_deref(), Some("policy.never"));
        assert_eq!(entry.approval_phase, Some(ApprovalPhase::Decided));
    }

    /// DSH 语义对齐：`never` 必须先于应答者派发生效——即使 GUI/CLI 已注入
    /// notifier，也绝不能弹审批。旧实现只在 `!has_notifier()` 分支检查 never，
    /// 注入 notifier 后策略被完全忽略（不是 fail-closed）。
    #[tokio::test]
    async fn test_guard_never_policy_beats_injected_notifier() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.approval_policy = ApprovalPolicy::Never;
        let mut guard = SandboxGuard::with_log_dir(config, dir.path().to_path_buf());

        let called = Arc::new(AtomicBool::new(false));
        let called_clone = Arc::clone(&called);
        let notifier: crate::permission::PermissionNotifier = Box::new(move |_req| {
            called_clone.store(true, Ordering::SeqCst);
            // 即便应答者返回批准也不该被派发
            Box::pin(async move { PermissionResult::Approved { message: None } })
        });
        guard.permissions_mut().set_notifier(notifier);

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "cargo build".to_string(),
            RiskLevel::High,
        );
        let result = guard.guard_operation(request).await;
        assert!(result.is_err(), "never 策略下即使有 notifier 也必须拒绝");
        assert!(
            !called.load(Ordering::SeqCst),
            "never 策略下 notifier 绝不能被调用"
        );

        let entries = guard.audit_log().entries();
        assert_eq!(entries.len(), 1, "只应有一条 decided 审计，不应有 asked");
        let entry = decided(entries);
        assert_eq!(entry.decided_by.as_deref(), Some("policy.never"));
        assert_eq!(entry.approval_phase, Some(ApprovalPhase::Decided));
    }

    /// `ApprovalPolicy::parse` 只接受已知取值
    #[test]
    fn test_approval_policy_parse() {
        assert_eq!(ApprovalPolicy::parse("ask"), Some(ApprovalPolicy::Ask));
        assert_eq!(
            ApprovalPolicy::parse(" NEVER "),
            Some(ApprovalPolicy::Never)
        );
        assert_eq!(ApprovalPolicy::parse("auto"), None);
    }

    /// 验证审计日志的 permission_request_id 与 PermissionRequest.id 一致
    #[tokio::test]
    async fn test_guard_audit_request_id_consistency() {
        use std::sync::{Arc, Mutex};

        let dir = tempfile::tempdir().unwrap();
        let mut guard = SandboxGuard::with_log_dir(test_config(), dir.path().to_path_buf());

        // 用 Arc<Mutex> 捕获通知器收到的 PermissionRequest.id
        let captured_id = Arc::new(Mutex::new(None::<String>));
        let captured_id_clone = captured_id.clone();
        let notifier: crate::permission::PermissionNotifier = Box::new(move |req| {
            let id = req.id.clone();
            *captured_id_clone.lock().unwrap() = Some(id);
            Box::pin(async move { PermissionResult::Approved { message: None } })
        });
        guard.permissions_mut().set_notifier(notifier);

        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "cargo test".to_string(),
            RiskLevel::High,
        );
        guard.guard_operation(request).await.unwrap();

        let entries = guard.audit_log().entries();
        let entry = &entries[0];
        let captured = captured_id.lock().unwrap().clone();
        assert_eq!(entry.permission_request_id, captured);
    }
}
