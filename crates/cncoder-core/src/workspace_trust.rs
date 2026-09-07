// =============================================================================
// CnCoder Core - 工作区信任机制
// =============================================================================
// 借鉴 jcode 的工作区安全设计，实现工作区信任管理。
//
// 核心能力：
// 1. 工作区信任状态管理（受信任/不受信任/未确认）
// 2. 持久化存储信任决策
// 3. 自动检测工作区变更
// 4. 与权限系统集成（不受信任的工作区限制危险操作）
// 5. 支持信任策略配置
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

// =============================================================================
// 类型定义
// =============================================================================

/// 工作区信任状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustStatus {
    /// 受信任：允许所有操作
    Trusted,
    /// 不受信任：限制危险操作
    Untrusted,
    /// 未确认：首次打开，需要用户确认
    Unconfirmed,
}

impl TrustStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TrustStatus::Trusted => "trusted",
            TrustStatus::Untrusted => "untrusted",
            TrustStatus::Unconfirmed => "unconfirmed",
        }
    }

    pub fn is_trusted(&self) -> bool {
        matches!(self, TrustStatus::Trusted)
    }

    pub fn is_untrusted(&self) -> bool {
        matches!(self, TrustStatus::Untrusted)
    }
}

impl std::fmt::Display for TrustStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrustStatus::Trusted => write!(f, "受信任"),
            TrustStatus::Untrusted => write!(f, "不受信任"),
            TrustStatus::Unconfirmed => write!(f, "未确认"),
        }
    }
}

/// 工作区信任记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustRecord {
    /// 工作区路径
    pub path: String,
    /// 信任状态
    pub status: TrustStatus,
    /// 信任时间
    pub trusted_at: Option<u64>,
    /// 最后访问时间
    pub last_accessed: u64,
    /// 工作区标识（用于检测路径变更）
    pub workspace_id: Option<String>,
    /// 信任原因
    pub reason: Option<String>,
}

/// 工作区信任策略
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustPolicy {
    /// 是否默认信任用户主目录下的工作区
    #[serde(default = "default_true")]
    pub trust_home_workspaces: bool,
    /// 是否默认信任 Git 仓库
    #[serde(default = "default_true")]
    pub trust_git_repos: bool,
    /// 是否自动信任已有配置文件的工作区
    #[serde(default = "default_true")]
    pub trust_configured_workspaces: bool,
    /// 不受信任时禁止的操作列表
    #[serde(default)]
    pub untrusted_denied_actions: Vec<String>,
    /// 不受信任时需要确认的操作列表
    #[serde(default)]
    pub untrusted_confirm_actions: Vec<String>,
    /// 信任过期天数（0 表示永不过期）
    #[serde(default)]
    pub trust_expiry_days: u64,
    /// 是否在不受信任时显示警告
    #[serde(default = "default_true")]
    pub show_untrusted_warning: bool,
}

fn default_true() -> bool { true }

impl Default for TrustPolicy {
    fn default() -> Self {
        Self {
            trust_home_workspaces: true,
            trust_git_repos: true,
            trust_configured_workspaces: true,
            untrusted_denied_actions: vec![
                "execute_command".to_string(),
                "run_script".to_string(),
                "install_package".to_string(),
                "modify_system".to_string(),
            ],
            untrusted_confirm_actions: vec![
                "write_file".to_string(),
                "delete_file".to_string(),
                "git_push".to_string(),
                "git_commit".to_string(),
            ],
            trust_expiry_days: 0, // 永不过期
            show_untrusted_warning: true,
        }
    }
}

/// 工作区信任检查结果
#[derive(Debug, Clone)]
pub struct TrustCheckResult {
    /// 是否允许操作
    pub allowed: bool,
    /// 是否需要确认
    pub requires_confirmation: bool,
    /// 当前信任状态
    pub status: TrustStatus,
    /// 拒绝原因
    pub reason: Option<String>,
    /// 建议的操作
    pub suggestion: Option<String>,
}

// =============================================================================
// 工作区信任管理器
// =============================================================================

/// 工作区信任管理器
///
/// 管理工作区的信任状态，提供信任检查、信任决策持久化等功能。
pub struct WorkspaceTrustManager {
    /// 信任记录存储
    records: RwLock<HashMap<String, TrustRecord>>,
    /// 信任策略
    policy: RwLock<TrustPolicy>,
    /// 存储路径
    storage_path: PathBuf,
}

impl WorkspaceTrustManager {
    /// 创建新的信任管理器
    pub fn new(storage_dir: &Path) -> Self {
        let storage_path = storage_dir.join("workspace_trust.json");
        let manager = Self {
            records: RwLock::new(HashMap::new()),
            policy: RwLock::new(TrustPolicy::default()),
            storage_path,
        };
        // 加载已有记录
        if let Err(e) = manager.load_records() {
            tracing::warn!("加载工作区信任记录失败: {}", e);
        }
        manager
    }

    /// 获取工作区的信任状态
    pub fn get_trust_status(&self, workspace_path: &Path) -> TrustStatus {
        let canonical = self.canonicalize_path(workspace_path);
        let key = self.path_key(&canonical);

        // 检查是否有记录
        if let Ok(records) = self.records.read() {
            if let Some(record) = records.get(&key) {
                // 检查是否过期
                if let Some(expiry) = self.check_trust_expiry(record) {
                    return expiry;
                }
                return record.status;
            }
        }

        // 没有记录，检查自动信任策略
        if let Ok(policy) = self.policy.read() {
            if policy.trust_home_workspaces && self.is_home_workspace(&canonical) {
                return TrustStatus::Trusted;
            }
            if policy.trust_git_repos && self.is_git_repo(&canonical) {
                return TrustStatus::Trusted;
            }
            if policy.trust_configured_workspaces && self.has_cncoder_config(&canonical) {
                return TrustStatus::Trusted;
            }
        }

        TrustStatus::Unconfirmed
    }

    /// 信任工作区
    pub fn trust_workspace(&self, workspace_path: &Path, reason: Option<&str>) {
        let canonical = self.canonicalize_path(workspace_path);
        let key = self.path_key(&canonical);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let record = TrustRecord {
            path: canonical.to_string_lossy().to_string(),
            status: TrustStatus::Trusted,
            trusted_at: Some(now),
            last_accessed: now,
            workspace_id: self.generate_workspace_id(&canonical),
            reason: reason.map(|s| s.to_string()),
        };

        if let Ok(mut records) = self.records.write() {
            records.insert(key, record);
        }
        let _ = self.save_records();
    }

    /// 不信任工作区
    pub fn untrust_workspace(&self, workspace_path: &Path) {
        let canonical = self.canonicalize_path(workspace_path);
        let key = self.path_key(&canonical);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let record = TrustRecord {
            path: canonical.to_string_lossy().to_string(),
            status: TrustStatus::Untrusted,
            trusted_at: None,
            last_accessed: now,
            workspace_id: self.generate_workspace_id(&canonical),
            reason: None,
        };

        if let Ok(mut records) = self.records.write() {
            records.insert(key, record);
        }
        let _ = self.save_records();
    }

    /// 重置工作区信任状态（恢复为未确认）
    pub fn reset_trust(&self, workspace_path: &Path) {
        let canonical = self.canonicalize_path(workspace_path);
        let key = self.path_key(&canonical);

        if let Ok(mut records) = self.records.write() {
            records.remove(&key);
        }
        let _ = self.save_records();
    }

    /// 检查操作是否允许
    pub fn check_action(
        &self,
        workspace_path: &Path,
        action: &str,
    ) -> TrustCheckResult {
        let status = self.get_trust_status(workspace_path);

        match status {
            TrustStatus::Trusted => TrustCheckResult {
                allowed: true,
                requires_confirmation: false,
                status,
                reason: None,
                suggestion: None,
            },
            TrustStatus::Unconfirmed => {
                // 未确认的工作区：需要用户确认
                let policy = self.policy.read().unwrap_or_else(|e| e.into_inner());
                let is_dangerous = self.is_dangerous_action(action, &policy);

                TrustCheckResult {
                    allowed: !is_dangerous,
                    requires_confirmation: true,
                    status,
                    reason: Some(format!(
                        "工作区 '{}' 尚未确认信任状态",
                        workspace_path.display()
                    )),
                    suggestion: Some("请确认是否信任此工作区".to_string()),
                }
            }
            TrustStatus::Untrusted => {
                let policy = self.policy.read().unwrap_or_else(|e| e.into_inner());

                // 检查是否在禁止列表中
                if policy.untrusted_denied_actions.iter().any(|a| a == action) {
                    return TrustCheckResult {
                        allowed: false,
                        requires_confirmation: false,
                        status,
                        reason: Some(format!(
                            "工作区 '{}' 不受信任，禁止执行操作 '{}'",
                            workspace_path.display(),
                            action
                        )),
                        suggestion: Some("请信任此工作区后再执行此操作".to_string()),
                    };
                }

                // 检查是否需要确认
                if policy.untrusted_confirm_actions.iter().any(|a| a == action) {
                    return TrustCheckResult {
                        allowed: false,
                        requires_confirmation: true,
                        status,
                        reason: Some(format!(
                            "工作区 '{}' 不受信任，操作 '{}' 需要确认",
                            workspace_path.display(),
                            action
                        )),
                        suggestion: Some("请确认是否执行此操作".to_string()),
                    };
                }

                // 默认允许只读操作
                TrustCheckResult {
                    allowed: true,
                    requires_confirmation: false,
                    status,
                    reason: None,
                    suggestion: None,
                }
            }
        }
    }

    /// 更新策略
    pub fn update_policy(&self, policy: TrustPolicy) {
        if let Ok(mut p) = self.policy.write() {
            *p = policy;
        }
    }

    /// 获取当前策略
    pub fn get_policy(&self) -> TrustPolicy {
        self.policy
            .read()
            .map(|p| p.clone())
            .unwrap_or_default()
    }

    /// 获取所有信任记录
    pub fn get_all_records(&self) -> Vec<TrustRecord> {
        self.records
            .read()
            .map(|r| r.values().cloned().collect())
            .unwrap_or_default()
    }

    /// 清理过期的信任记录
    pub fn cleanup_expired_trusts(&self) -> usize {
        let policy = self.policy.read().unwrap_or_else(|e| e.into_inner());
        if policy.trust_expiry_days == 0 {
            return 0;
        }

        let expiry_secs = policy.trust_expiry_days * 86400;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let mut removed = 0;
        if let Ok(mut records) = self.records.write() {
            records.retain(|_, record| {
                if let Some(trusted_at) = record.trusted_at {
                    // R13-WT-001 修复：trusted_at 可能来自可被用户编辑的 JSON 文件。
                    // 若该时间戳晚于当前时刻（时钟回拨/数据被改大），`now - trusted_at`
                    // 在 debug 下会 overflow panic，release 下回绕成极大值导致误删信任记录。
                    // 改用 saturating_sub：now < trusted_at 时视为未过期。
                    if now.saturating_sub(trusted_at) > expiry_secs {
                        removed += 1;
                        return false;
                    }
                }
                true
            });
        }

        if removed > 0 {
            let _ = self.save_records();
        }
        removed
    }

    // ── 私有方法 ──

    fn canonicalize_path(&self, path: &Path) -> PathBuf {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    }

    fn path_key(&self, path: &Path) -> String {
        path.to_string_lossy().to_lowercase()
    }

    fn is_home_workspace(&self, path: &Path) -> bool {
        if let Some(home) = dirs::home_dir() {
            path.starts_with(&home)
        } else {
            false
        }
    }

    fn is_git_repo(&self, path: &Path) -> bool {
        path.join(".git").exists()
    }

    fn has_cncoder_config(&self, path: &Path) -> bool {
        path.join(".cncoder").exists() || path.join(".cncoder.toml").exists()
    }

    fn is_dangerous_action(&self, action: &str, policy: &TrustPolicy) -> bool {
        policy.untrusted_denied_actions.iter().any(|a| a == action)
            || policy.untrusted_confirm_actions.iter().any(|a| a == action)
    }

    fn check_trust_expiry(&self, record: &TrustRecord) -> Option<TrustStatus> {
        let policy = self.policy.read().ok()?;
        if policy.trust_expiry_days == 0 {
            return None;
        }

        if let Some(trusted_at) = record.trusted_at {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let expiry_secs = policy.trust_expiry_days * 86400;
            // R13-WT-001 修复：同 cleanup_expired_trusts，防 underflow panic /
            // release 回绕误判过期。
            if now.saturating_sub(trusted_at) > expiry_secs {
                return Some(TrustStatus::Unconfirmed);
            }
        }
        None
    }

    fn generate_workspace_id(&self, path: &Path) -> Option<String> {
        // 使用路径哈希作为工作区标识
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        path.to_string_lossy().hash(&mut hasher);
        Some(format!("{:x}", hasher.finish()))
    }

    fn load_records(&self) -> Result<(), String> {
        if !self.storage_path.exists() {
            return Ok(());
        }
        let content = std::fs::read_to_string(&self.storage_path)
            .map_err(|e| format!("读取信任记录文件失败: {}", e))?;
        let records: HashMap<String, TrustRecord> = serde_json::from_str(&content)
            .map_err(|e| format!("解析信任记录失败: {}", e))?;

        if let Ok(mut r) = self.records.write() {
            *r = records;
        }
        Ok(())
    }

    fn save_records(&self) -> Result<(), String> {
        if let Some(parent) = self.storage_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建存储目录失败: {}", e))?;
        }
        let records = self.records.read().map_err(|e| format!("{}", e))?;
        let content = serde_json::to_string_pretty(&*records)
            .map_err(|e| format!("序列化信任记录失败: {}", e))?;
        std::fs::write(&self.storage_path, content)
            .map_err(|e| format!("保存信任记录失败: {}", e))?;
        Ok(())
    }
}

// =============================================================================
// 全局实例
// =============================================================================

use std::sync::OnceLock;

static GLOBAL_TRUST_MANAGER: OnceLock<WorkspaceTrustManager> = OnceLock::new();

/// 初始化全局信任管理器
pub fn init_workspace_trust_manager(storage_dir: &Path) {
    GLOBAL_TRUST_MANAGER.get_or_init(|| WorkspaceTrustManager::new(storage_dir));
}

/// 获取全局信任管理器
pub fn global_trust_manager() -> Option<&'static WorkspaceTrustManager> {
    GLOBAL_TRUST_MANAGER.get()
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_manager() -> (TempDir, WorkspaceTrustManager) {
        let dir = TempDir::new().unwrap();
        let manager = WorkspaceTrustManager::new(dir.path());
        (dir, manager)
    }

    #[test]
    fn test_default_unconfirmed() {
        let (_dir, manager) = create_manager();
        let status = manager.get_trust_status(Path::new("/tmp/test-workspace"));
        assert_eq!(status, TrustStatus::Unconfirmed);
    }

    #[test]
    fn test_trust_and_untrust() {
        let (_dir, manager) = create_manager();
        let path = Path::new("/tmp/test-trust");

        manager.trust_workspace(path, Some("测试"));
        assert_eq!(manager.get_trust_status(path), TrustStatus::Trusted);

        manager.untrust_workspace(path);
        assert_eq!(manager.get_trust_status(path), TrustStatus::Untrusted);

        manager.reset_trust(path);
        assert_eq!(manager.get_trust_status(path), TrustStatus::Unconfirmed);
    }

    #[test]
    fn test_check_action_trusted() {
        let (_dir, manager) = create_manager();
        let path = Path::new("/tmp/test-action");

        manager.trust_workspace(path, None);
        let result = manager.check_action(path, "execute_command");
        assert!(result.allowed);
        assert!(!result.requires_confirmation);
    }

    #[test]
    fn test_check_action_untrusted_denied() {
        let (_dir, manager) = create_manager();
        let path = Path::new("/tmp/test-denied");

        manager.untrust_workspace(path);
        let result = manager.check_action(path, "execute_command");
        assert!(!result.allowed);
        assert!(!result.requires_confirmation);
    }

    #[test]
    fn test_check_action_untrusted_confirm() {
        let (_dir, manager) = create_manager();
        let path = Path::new("/tmp/test-confirm");

        manager.untrust_workspace(path);
        let result = manager.check_action(path, "write_file");
        assert!(!result.allowed);
        assert!(result.requires_confirmation);
    }

    #[test]
    fn test_check_action_untrusted_read_allowed() {
        let (_dir, manager) = create_manager();
        let path = Path::new("/tmp/test-read");

        manager.untrust_workspace(path);
        let result = manager.check_action(path, "read_file");
        assert!(result.allowed);
    }

    #[test]
    fn test_persistence() {
        let dir = TempDir::new().unwrap();
        let path = Path::new("/tmp/test-persist");

        {
            let manager = WorkspaceTrustManager::new(dir.path());
            manager.trust_workspace(path, Some("持久化测试"));
        }

        {
            let manager = WorkspaceTrustManager::new(dir.path());
            assert_eq!(manager.get_trust_status(path), TrustStatus::Trusted);
        }
    }

    #[test]
    fn test_get_all_records() {
        let (_dir, manager) = create_manager();
        manager.trust_workspace(Path::new("/tmp/a"), None);
        manager.untrust_workspace(Path::new("/tmp/b"));

        let records = manager.get_all_records();
        assert_eq!(records.len(), 2);
    }

    #[test]
    fn test_cleanup_expired() {
        let (_dir, manager) = create_manager();
        let policy = TrustPolicy {
            trust_expiry_days: 365, // 1 年
            ..Default::default()
        };
        manager.update_policy(policy);

        manager.trust_workspace(Path::new("/tmp/fresh"), None);
        let removed = manager.cleanup_expired_trusts();
        assert_eq!(removed, 0); // 刚信任的不会过期
    }

    #[test]
    fn test_is_git_repo() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();

        let manager = WorkspaceTrustManager::new(dir.path());
        assert!(manager.is_git_repo(dir.path()));
    }
}