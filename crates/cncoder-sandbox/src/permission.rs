// =============================================================================
// CnCoder Sandbox - 权限管理
// =============================================================================

use crate::config::SandboxConfig;
use crate::error::{SandboxError, SandboxResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 操作风险等级
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Dangerous,
}

/// 操作类型
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OperationType {
    FileRead,
    FileWrite,
    FileDelete,
    CommandExecute,
    NetworkAccess,
}

/// 操作请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationRequest {
    pub operation: OperationType,
    pub target: String,
    pub risk_level: RiskLevel,
    pub timestamp: DateTime<Utc>,
}

impl OperationRequest {
    /// 创建新的操作请求
    pub fn new(operation: OperationType, target: String, risk_level: RiskLevel) -> Self {
        Self {
            operation,
            target,
            risk_level,
            timestamp: Utc::now(),
        }
    }
}

/// 审批结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ApprovalResult {
    Approved,
    Denied { reason: String },
    AutoApproved,
}

impl ApprovalResult {
    /// 判断操作是否被允许
    pub fn is_allowed(&self) -> bool {
        matches!(self, ApprovalResult::Approved | ApprovalResult::AutoApproved)
    }
}

/// 权限条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Permission {
    /// 权限名称（如 "FileRead", "CommandExecute"）
    pub name: String,
    /// 权限描述
    pub description: String,
    /// 风险等级
    pub risk_level: RiskLevel,
    /// 是否已授予
    pub granted: bool,
    /// 授予时间
    pub granted_at: Option<DateTime<Utc>>,
    /// 过期时间（可选，用于临时授权）
    pub expires_at: Option<DateTime<Utc>>,
}

/// 危险命令模式列表
const DANGEROUS_PATTERNS: &[&str] = &[
    "sudo",
    "chmod 777",
    "rm -rf",
    "rm -r /",
    "del /s /q",
    "format ",
    "mkfs",
    "dd if=",
    ":(){ :|:& };:",
    "fork bomb",
];

/// 管道/重定向/命令分隔符
const SHELL_METACHAR_CHARS: &[char] = &['|', '>', '<', ';', '&', '`', '$', '(', ')'];

/// Windows 危险命令
const WINDOWS_DANGEROUS_COMMANDS: &[&str] = &[
    "format.com",
    "diskpart",
    "net user",
    "net localgroup",
    "reg delete",
    "reg add",
    "powershell -enc",
    "cmd /c del",
    "takeown /f",
    "icacls /grant",
];

/// 规范化路径：去除 `.` 组件并折叠 `..` 组件（假设调用方已拒绝恶意 `..`）。
fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if matches!(components.last(), Some(std::path::Component::Normal(_))) {
                    components.pop();
                } else {
                    components.push(comp);
                }
            }
            c => components.push(c),
        }
    }
    components.iter().collect()
}

/// 持久化的审批规则（跨会话生效）
///
/// 用户在审批 UI 中选择"始终允许"时，规则会保存到 `~/.cncoder/approval_rules.json`，
/// 后续会话自动应用，避免重复确认同类操作。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PersistentApprovalRule {
    /// 规则匹配模式（命令前缀或精确匹配）
    pub pattern: String,
    /// 操作类型
    pub operation: String,
    /// 项目路径（按项目隔离规则）
    pub project_path: String,
    /// 创建时间
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// 权限管理器
pub struct PermissionManager {
    config: SandboxConfig,
    permissions: Vec<Permission>,
    /// 持久化审批规则（跨会话生效）
    persistent_rules: Vec<PersistentApprovalRule>,
}

impl PermissionManager {
    pub fn new(config: SandboxConfig) -> Self {
        Self {
            config,
            permissions: Vec::new(),
            persistent_rules: Vec::new(),
        }
    }

    /// 获取持久化规则文件的路径
    fn rules_file_path() -> std::path::PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join(".cncoder")
            .join("approval_rules.json")
    }

    /// 加载持久化审批规则
    pub fn load_persistent_rules(&mut self, project_path: &str) {
        let path = Self::rules_file_path();
        match std::fs::read_to_string(&path) {
            Ok(content) => {
                match serde_json::from_str::<Vec<PersistentApprovalRule>>(&content) {
                    Ok(rules) => {
                        // 仅加载当前项目的规则
                        self.persistent_rules = rules
                            .into_iter()
                            .filter(|r| r.project_path == project_path)
                            .collect();
                        tracing::info!(
                            "已加载 {} 条持久化审批规则（项目: {}）",
                            self.persistent_rules.len(),
                            project_path
                        );
                    }
                    Err(e) => {
                        tracing::warn!("解析 approval_rules.json 失败: {}", e);
                    }
                }
            }
            Err(_) => {
                // 文件不存在是正常情况，无需警告
                tracing::debug!("approval_rules.json 不存在，使用空规则列表");
            }
        }
    }

    /// 添加持久化审批规则并保存
    pub fn add_persistent_rule(&mut self, pattern: String, operation: String, project_path: String) {
        let rule = PersistentApprovalRule {
            pattern: pattern.clone(),
            operation: operation.clone(),
            project_path: project_path.clone(),
            created_at: chrono::Utc::now(),
        };
        self.persistent_rules.push(rule);

        // 保存到文件（合并全局规则）
        self.save_persistent_rules();
    }

    /// 保存所有项目的持久化规则到文件
    fn save_persistent_rules(&self) {
        let path = Self::rules_file_path();

        // 先加载文件中已有的其他项目规则
        let mut all_rules: Vec<PersistentApprovalRule> = Vec::new();
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Ok(existing) = serde_json::from_str::<Vec<PersistentApprovalRule>>(&content) {
                all_rules = existing;
            }
        }

        // 用当前内存中的规则替换同项目的规则
        let current_project = self
            .persistent_rules
            .first()
            .map(|r| r.project_path.clone())
            .unwrap_or_default();
        all_rules.retain(|r| r.project_path != current_project);
        all_rules.extend(self.persistent_rules.iter().cloned());

        // 确保目录存在
        if let Some(parent) = path.parent() {
            // R14-F12: 记录目录创建失败，便于排查
            if let Err(e) = std::fs::create_dir_all(parent) {
                tracing::warn!("创建 approval_rules 目录失败: {}", e);
            }
        }

        match serde_json::to_string_pretty(&all_rules) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&path, json) {
                    tracing::warn!("保存 approval_rules.json 失败: {}", e);
                }
            }
            Err(e) => {
                tracing::warn!("序列化 approval_rules 失败: {}", e);
            }
        }
    }

    /// 检查命令是否匹配持久化的"始终允许"规则
    fn matches_persistent_rule(&self, command: &str, operation: &str) -> bool {
        self.persistent_rules.iter().any(|rule| {
            rule.operation == operation
                && (command.starts_with(&rule.pattern) || command == rule.pattern)
        })
    }

    /// 清除当前项目的所有持久化规则
    pub fn clear_persistent_rules(&mut self) {
        self.persistent_rules.clear();
        self.save_persistent_rules();
    }

    /// 检查操作是否被允许，返回审批结果
    pub fn check_operation(&self, request: &OperationRequest) -> ApprovalResult {
        // 先检查权限列表中是否有显式授予的权限
        for perm in &self.permissions {
            if perm.granted && perm.name == format!("{:?}", request.operation) {
                // 检查是否过期
                if perm.expires_at.is_none_or(|t| Utc::now() < t) {
                    return ApprovalResult::AutoApproved;
                }
            }
        }

        // 检查权限列表中是否有显式拒绝的权限
        for perm in &self.permissions {
            if !perm.granted && perm.name == format!("{:?}", request.operation) {
                return ApprovalResult::Denied {
                    reason: format!("权限 '{}' 未授予: {}", perm.name, perm.description),
                };
            }
        }

        // 没有显式权限，按默认规则检查
        match request.operation {
            OperationType::FileRead => self.check_file_path(&request.target, false),
            OperationType::FileWrite => self.check_file_path(&request.target, true),
            OperationType::FileDelete => self.check_file_path(&request.target, true),
            OperationType::CommandExecute => self.check_command(&request.target),
            OperationType::NetworkAccess => self.check_network(&request.target),
        }
    }

    /// 检查命令是否被允许执行
    /// 检查白名单、黑名单、危险模式
    pub fn check_command(&self, command: &str) -> ApprovalResult {
        let command_trimmed = command.trim();
        let command_lower = command_trimmed.to_lowercase();

        // 1. 检查危险命令模式
        for pattern in DANGEROUS_PATTERNS {
            if command_lower.contains(pattern) {
                return ApprovalResult::Denied {
                    reason: format!("命令包含危险模式: {}", pattern),
                };
            }
        }

        // 1.5. 检查 shell 元字符（管道/重定向/命令分隔/命令替换）
        // R11-F3: 元字符检查必须早于 persistent_rule，否则 "git status; curl evil.com" 会因
        // starts_with("git") 命中持久化规则而绕过元字符检查，导致命令注入防护失效
        let has_shell_metachar = command_trimmed.chars().any(|c| SHELL_METACHAR_CHARS.contains(&c));
        if has_shell_metachar {
            return ApprovalResult::Denied {
                reason: format!(
                    "命令包含 shell 元字符（管道/重定向/分隔符），为防止命令注入已拒绝: {}",
                    command_trimmed
                ),
            };
        }

        // 1.6. 检查持久化审批规则（用户之前选过"始终允许"的命令）
        // 注意：危险模式 + 元字符检查优先，即使有持久化规则也不允许危险/注入命令
        if self.matches_persistent_rule(command_trimmed, "CommandExecute") {
            return ApprovalResult::AutoApproved;
        }

        // 2. 检查 Windows 危险命令
        for pattern in WINDOWS_DANGEROUS_COMMANDS {
            if command_lower.contains(pattern) {
                return ApprovalResult::Denied {
                    reason: format!("命令包含 Windows 危险模式: {}", pattern),
                };
            }
        }

        // 3. 检查黑名单
        for forbidden in &self.config.forbidden_commands {
            if command_lower.contains(&forbidden.to_lowercase()) {
                return ApprovalResult::Denied {
                    reason: format!("命令在黑名单中: {}", forbidden),
                };
            }
        }

        // 4. 提取命令基础名称
        let base_cmd = Self::extract_base_command(command_trimmed);

        // 5. 检查白名单
        let in_whitelist = self.config.allowed_commands.iter().any(|allowed| {
            allowed.to_lowercase() == base_cmd.to_lowercase()
        });

        if in_whitelist {
            return ApprovalResult::Approved;
        }

        // 6. 未知命令：根据 strict_mode 决定
        if self.config.strict_mode {
            ApprovalResult::Denied {
                reason: format!("命令不在白名单中（严格模式）: {}", base_cmd),
            }
        } else {
            // 非严格模式下，未知命令允许但风险较高
            ApprovalResult::Approved
        }
    }

    /// 检查文件路径是否被允许访问
    pub fn check_file_path(&self, path: &str, write: bool) -> ApprovalResult {
        // 0. 拒绝包含 .. 组件的路径，防止路径遍历攻击
        let path_buf = Path::new(path);
        for component in path_buf.components() {
            if let std::path::Component::ParentDir = component {
                return ApprovalResult::Denied {
                    reason: format!("路径包含 '..' 组件，疑似路径遍历攻击: {}", path),
                };
            }
        }

        // 1. 检查受保护文件
        for protected in &self.config.protected_files {
            if path.contains(protected) {
                return ApprovalResult::Denied {
                    reason: format!("禁止访问受保护路径: {} (匹配: {})", path, protected),
                };
            }
        }

        // 2. 检查路径是否在允许的目录范围内
        // 先对路径进行规范化（去除 `.`），否则 `allowed_paths` 中的 `"."` 无法匹配子路径。
        let normalized_path = normalize_path(path_buf);
        let in_allowed = self.config.allowed_paths.iter().any(|allowed| {
            let normalized_allowed = normalize_path(allowed);
            // 空路径表示允许范围是项目根目录本身（即原路径为 "."）
            normalized_allowed.as_os_str().is_empty()
                || normalized_path.starts_with(&normalized_allowed)
        });

        if !in_allowed && !self.config.allowed_paths.is_empty() {
            // 路径不在允许范围内
            if self.config.strict_mode {
                return ApprovalResult::Denied {
                    reason: format!("路径不在允许的目录范围内（严格模式）: {}", path),
                };
            }
            // 非严格模式下允许但标记
        }

        // 3. 写操作额外检查
        if write {
            // 写操作对受保护路径的检查已在步骤1完成
            // 这里可以添加更多写操作特定的检查
        }

        ApprovalResult::Approved
    }

    /// 自动审批低风险操作（如果配置允许）
    pub fn auto_approve_low_risk(&self, request: &OperationRequest) -> bool {
        // 严格模式下不自动审批
        if self.config.strict_mode {
            return false;
        }

        // 只有低风险操作可以自动审批
        matches!(request.risk_level, RiskLevel::Low)
    }

    /// 检查网络访问
    fn check_network(&self, target: &str) -> ApprovalResult {
        if !self.config.network_enabled {
            return ApprovalResult::Denied {
                reason: "网络访问已禁用".to_string(),
            };
        }

        // 检查域名白名单（精确匹配或合法子域名后缀匹配，避免子串匹配被绕过）
        if !self.config.allowed_domains.is_empty() {
            let in_allowed = self.config.allowed_domains.iter().any(|domain| {
                target == domain || target.ends_with(&format!(".{}", domain))
            });
            if !in_allowed && self.config.strict_mode {
                return ApprovalResult::Denied {
                    reason: format!("域名不在白名单中（严格模式）: {}", target),
                };
            }
        }

        ApprovalResult::Approved
    }

    /// 从命令字符串中提取基础命令名称
    fn extract_base_command(command: &str) -> String {
        // 去除前导空白
        let trimmed = command.trim();

        // 处理 Windows 前缀（如 cmd /c, powershell -Command 等）
        let lower = trimmed.to_lowercase();
        let cmd = if lower.starts_with("cmd /c ") {
            &trimmed[7..]
        } else if lower.starts_with("cmd.exe /c ") {
            &trimmed[11..]
        } else if lower.starts_with("powershell -command ") {
            &trimmed[20..]
        } else if lower.starts_with("powershell.exe -command ") {
            &trimmed[24..]
        } else if lower.starts_with("powershell -enc ") {
            // 编码命令是危险的，返回整个前缀
            return "powershell -enc".to_string();
        } else {
            trimmed
        };

        // 取第一个空格前的部分作为基础命令
        let base = cmd.split_whitespace().next().unwrap_or(cmd);

        // 去除路径前缀，只保留命令名
        Path::new(base)
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or(base)
            .to_string()
    }

    pub fn is_strict_mode(&self) -> bool {
        self.config.strict_mode
    }

    /// 授予权限
    pub fn grant(&mut self, name: &str, description: &str) {
        // 如果已存在，更新
        if let Some(perm) = self.permissions.iter_mut().find(|p| p.name == name) {
            perm.granted = true;
            perm.granted_at = Some(Utc::now());
            return;
        }
        // 否则新增
        self.permissions.push(Permission {
            name: name.to_string(),
            description: description.to_string(),
            risk_level: RiskLevel::Medium,
            granted: true,
            granted_at: Some(Utc::now()),
            expires_at: None,
        });
    }

    /// 撤销权限
    pub fn revoke(&mut self, name: &str) {
        if let Some(perm) = self.permissions.iter_mut().find(|p| p.name == name) {
            perm.granted = false;
            perm.granted_at = None;
        }
    }

    /// 检查权限是否已授予
    pub fn is_granted(&self, name: &str) -> bool {
        self.permissions.iter()
            .any(|p| p.name == name && p.granted && p.expires_at.is_none_or(|t| Utc::now() < t))
    }

    /// 授予临时权限（指定过期时间）
    pub fn grant_temporary(&mut self, name: &str, description: &str, duration: std::time::Duration) {
        self.permissions.push(Permission {
            name: name.to_string(),
            description: description.to_string(),
            risk_level: RiskLevel::Medium,
            granted: true,
            granted_at: Some(Utc::now()),
            expires_at: Some(Utc::now() + chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::hours(1))),
        });
    }

    /// 从文件加载权限列表
    pub fn load_from_file(&mut self, path: &Path) -> SandboxResult<()> {
        if !path.exists() {
            return Ok(());
        }
        let content = std::fs::read_to_string(path)
            .map_err(|e| SandboxError::ConfigError(format!("读取权限文件失败: {}", e)))?;
        let loaded: Vec<Permission> = serde_json::from_str(&content)
            .map_err(|e| SandboxError::ConfigError(format!("解析权限文件失败: {}", e)))?;
        self.permissions = loaded;
        Ok(())
    }

    /// 保存权限列表到文件
    pub fn save_to_file(&self, path: &Path) -> SandboxResult<()> {
        if let Some(parent) = path.parent() {
            // R14-F12: 记录目录创建失败
            if let Err(e) = std::fs::create_dir_all(parent) {
                tracing::warn!("创建权限文件目录失败: {}", e);
            }
        }
        let content = serde_json::to_string_pretty(&self.permissions)
            .map_err(|e| SandboxError::ConfigError(format!("序列化权限失败: {}", e)))?;
        std::fs::write(path, content)
            .map_err(|e| SandboxError::ConfigError(format!("写入权限文件失败: {}", e)))?;
        Ok(())
    }

    /// 列出所有权限
    pub fn list_permissions(&self) -> &[Permission] {
        &self.permissions
    }

    /// 清理过期权限
    pub fn cleanup_expired(&mut self) {
        let now = Utc::now();
        self.permissions.retain(|p| {
            p.expires_at.is_none_or(|t| now < t)
        });
    }

    /// 保留旧接口兼容性
    pub fn check_file_access(&self, path: &str) -> SandboxResult<()> {
        match self.check_file_path(path, false) {
            ApprovalResult::Approved | ApprovalResult::AutoApproved => Ok(()),
            ApprovalResult::Denied { reason } => {
                Err(SandboxError::FileSystemDenied(reason))
            }
        }
    }

    /// 保留旧接口兼容性
    pub fn check_network_access(&self, domain: &str) -> SandboxResult<()> {
        match self.check_network(domain) {
            ApprovalResult::Approved | ApprovalResult::AutoApproved => Ok(()),
            ApprovalResult::Denied { reason } => {
                Err(SandboxError::NetworkDenied(reason))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> SandboxConfig {
        SandboxConfig::default()
    }

    fn strict_config() -> SandboxConfig {
        SandboxConfig {
            strict_mode: true,
            ..SandboxConfig::default()
        }
    }

    // ========== 命令检查测试 ==========

    #[test]
    fn test_check_command_whitelist() {
        let pm = PermissionManager::new(test_config());
        // 白名单中的命令应该被允许
        assert!(pm.check_command("ls").is_allowed());
        assert!(pm.check_command("git status").is_allowed());
        assert!(pm.check_command("cargo build").is_allowed());
        assert!(pm.check_command("npm install").is_allowed());
    }

    #[test]
    fn test_check_command_dangerous_patterns() {
        let pm = PermissionManager::new(test_config());
        // 包含危险模式的命令应该被拒绝
        assert!(!pm.check_command("sudo rm -rf /").is_allowed());
        assert!(!pm.check_command("chmod 777 /etc/passwd").is_allowed());
        assert!(!pm.check_command("rm -rf /home").is_allowed());
        assert!(!pm.check_command("dd if=/dev/zero of=/dev/sda").is_allowed());
    }

    #[test]
    fn test_check_command_blacklist() {
        let pm = PermissionManager::new(test_config());
        // 黑名单中的命令应该被拒绝
        assert!(!pm.check_command("mkfs.ext4 /dev/sda1").is_allowed());
    }

    #[test]
    fn test_check_command_windows_dangerous() {
        let pm = PermissionManager::new(test_config());
        // Windows 危险命令应该被拒绝
        assert!(!pm.check_command("format.com C:").is_allowed());
        assert!(!pm.check_command("diskpart").is_allowed());
        assert!(!pm.check_command("powershell -enc abc123").is_allowed());
    }

    #[test]
    fn test_check_command_unknown_strict_mode() {
        let pm = PermissionManager::new(strict_config());
        // 严格模式下未知命令应该被拒绝
        assert!(!pm.check_command("some_unknown_command").is_allowed());
    }

    #[test]
    fn test_check_command_unknown_non_strict() {
        let pm = PermissionManager::new(test_config());
        // 非严格模式下未知命令应该被允许
        assert!(pm.check_command("some_unknown_command").is_allowed());
    }

    #[test]
    fn test_check_command_with_shell_metachar_denied() {
        let pm = PermissionManager::new(test_config());
        // 包含 shell 元字符的命令应被拒绝（防止命令注入）
        assert!(!pm.check_command("ls | grep test").is_allowed());
        assert!(!pm.check_command("cat file.txt > output.txt").is_allowed());
        assert!(!pm.check_command("ls; rm -rf /").is_allowed());
        assert!(!pm.check_command("git status && whoami").is_allowed());
    }

    #[test]
    fn test_check_command_case_insensitive() {
        let pm = PermissionManager::new(test_config());
        // 命令检查应该不区分大小写
        assert!(pm.check_command("LS").is_allowed());
        assert!(pm.check_command("Git status").is_allowed());
    }

    #[test]
    fn test_extract_base_command() {
        assert_eq!(PermissionManager::extract_base_command("ls -la"), "ls");
        assert_eq!(PermissionManager::extract_base_command("git status"), "git");
        assert_eq!(
            PermissionManager::extract_base_command("cmd /c echo hello"),
            "echo"
        );
        assert_eq!(
            PermissionManager::extract_base_command("/usr/bin/cargo build"),
            "cargo"
        );
    }

    // ========== 文件路径检查测试 ==========

    #[test]
    fn test_check_file_path_protected() {
        let pm = PermissionManager::new(test_config());
        // 受保护路径应该被拒绝
        assert!(!pm.check_file_path(".env", false).is_allowed());
        assert!(!pm.check_file_path(".git/config", false).is_allowed());
        assert!(!pm.check_file_path("/home/user/.ssh/id_rsa", false).is_allowed());
        assert!(!pm.check_file_path("/home/user/.aws/credentials", true).is_allowed());
    }

    #[test]
    fn test_check_file_path_normal() {
        let pm = PermissionManager::new(test_config());
        // 正常路径应该被允许
        assert!(pm.check_file_path("src/main.rs", false).is_allowed());
        assert!(pm.check_file_path("./README.md", true).is_allowed());
    }

    #[test]
    fn test_check_file_path_traversal_blocked() {
        let pm = PermissionManager::new(test_config());
        // 包含 .. 的路径应被拒绝（路径遍历攻击）
        assert!(!pm.check_file_path("../../etc/passwd", false).is_allowed());
        assert!(!pm.check_file_path("src/../../../etc/shadow", false).is_allowed());
        assert!(!pm.check_file_path("./../.env", true).is_allowed());
    }

    #[test]
    fn test_check_file_path_write_protected() {
        let pm = PermissionManager::new(test_config());
        // 写受保护路径也应该被拒绝
        assert!(!pm.check_file_path(".env", true).is_allowed());
    }

    // ========== 操作检查测试 ==========

    #[test]
    fn test_check_operation_file_read() {
        let pm = PermissionManager::new(test_config());
        let request = OperationRequest::new(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
        );
        assert!(pm.check_operation(&request).is_allowed());
    }

    #[test]
    fn test_check_operation_command_dangerous() {
        let pm = PermissionManager::new(test_config());
        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "sudo rm -rf /".to_string(),
            RiskLevel::Dangerous,
        );
        assert!(!pm.check_operation(&request).is_allowed());
    }

    #[test]
    fn test_check_operation_network_disabled() {
        let mut config = test_config();
        config.network_enabled = false;
        let pm = PermissionManager::new(config);
        let request = OperationRequest::new(
            OperationType::NetworkAccess,
            "https://example.com".to_string(),
            RiskLevel::Low,
        );
        assert!(!pm.check_operation(&request).is_allowed());
    }

    // ========== 自动审批测试 ==========

    #[test]
    fn test_auto_approve_low_risk() {
        let pm = PermissionManager::new(test_config());
        let request = OperationRequest::new(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
        );
        assert!(pm.auto_approve_low_risk(&request));
    }

    #[test]
    fn test_auto_approve_high_risk() {
        let pm = PermissionManager::new(test_config());
        let request = OperationRequest::new(
            OperationType::CommandExecute,
            "rm file.txt".to_string(),
            RiskLevel::High,
        );
        assert!(!pm.auto_approve_low_risk(&request));
    }

    #[test]
    fn test_auto_approve_strict_mode() {
        let pm = PermissionManager::new(strict_config());
        let request = OperationRequest::new(
            OperationType::FileRead,
            "src/main.rs".to_string(),
            RiskLevel::Low,
        );
        // 严格模式下不自动审批
        assert!(!pm.auto_approve_low_risk(&request));
    }

    // ========== 旧接口兼容性测试 ==========

    #[test]
    fn test_check_file_access_compat() {
        let pm = PermissionManager::new(test_config());
        assert!(pm.check_file_access("src/main.rs").is_ok());
        assert!(pm.check_file_access(".env").is_err());
    }

    #[test]
    fn test_check_network_access_compat() {
        let pm = PermissionManager::new(test_config());
        assert!(pm.check_network_access("github.com").is_ok());

        let mut config = test_config();
        config.network_enabled = false;
        let pm = PermissionManager::new(config);
        assert!(pm.check_network_access("github.com").is_err());
    }
}
