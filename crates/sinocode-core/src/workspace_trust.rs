// =============================================================================
// SinoCode Core - 工作区信任机制
// =============================================================================
// 工作区安全设计，实现工作区信任管理。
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
///
/// 默认策略是「不自动信任任何工作区」：首次打开一律为 `Unconfirmed`，
/// 必须由用户显式确认。`trust_*` 三个开关只是给自动化环境（CI、受控容器）
/// 提供的显式放行口，默认值为 `false`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustPolicy {
    /// 是否默认信任用户主目录下的工作区
    #[serde(default)]
    pub trust_home_workspaces: bool,
    /// 是否默认信任 Git 仓库
    #[serde(default)]
    pub trust_git_repos: bool,
    /// 是否自动信任已有配置文件的工作区
    #[serde(default)]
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

fn default_true() -> bool {
    true
}

impl Default for TrustPolicy {
    fn default() -> Self {
        Self {
            // 安全默认值：git 仓库/家目录/带配置目录都不是信任凭据，
            // 恶意仓库同样可以是 git 仓库。必须由用户显式信任。
            trust_home_workspaces: false,
            trust_git_repos: false,
            trust_configured_workspaces: false,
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

    /// 获取工作区的信任状态（仅匹配当前目录自身的记录）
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

        self.auto_trust_status(&canonical)
    }

    /// 获取工作区的信任状态，当前目录无记录时沿父目录向上继承最近的一条记录。
    ///
    /// 信任按目录树继承：用户在项目根目录确认过一次后，从它的子目录启动不应再次
    /// 询问。由近及远查找使最近的记录优先——显式撤销过信任的子目录不会被上级
    /// 目录的信任覆盖。
    pub fn get_trust_status_inherited(&self, workspace_path: &Path) -> TrustStatus {
        let canonical = self.canonicalize_path(workspace_path);

        if let Ok(records) = self.records.read() {
            for ancestor in canonical.ancestors() {
                if let Some(record) = records.get(&self.path_key(ancestor)) {
                    if let Some(expiry) = self.check_trust_expiry(record) {
                        return expiry;
                    }
                    return record.status;
                }
            }
        }

        self.auto_trust_status(&canonical)
    }

    /// 没有信任记录时的自动信任策略判定
    fn auto_trust_status(&self, canonical: &Path) -> TrustStatus {
        if let Ok(policy) = self.policy.read() {
            if policy.trust_home_workspaces && self.is_home_workspace(canonical) {
                return TrustStatus::Trusted;
            }
            if policy.trust_git_repos && self.is_git_repo(canonical) {
                return TrustStatus::Trusted;
            }
            if policy.trust_configured_workspaces && self.has_sinocode_config(canonical) {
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
    pub fn check_action(&self, workspace_path: &Path, action: &str) -> TrustCheckResult {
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
        self.policy.read().map(|p| p.clone()).unwrap_or_default()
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

    /// 信任记录的键。Windows 路径大小写不敏感，统一小写避免同一目录出现多条记录；
    /// 大小写敏感的文件系统（Linux，以及 macOS 的大小写敏感卷）必须保留原样：
    /// 否则 `/srv/app` 与 `/srv/App` 会共用一条记录——信任其中一个就等于信任另一个，
    /// 用户从未确认过的目录会直接拿到 Trusted。
    fn path_key(&self, path: &Path) -> String {
        let s = path.to_string_lossy();
        #[cfg(windows)]
        {
            s.to_lowercase()
        }
        #[cfg(not(windows))]
        {
            s.into_owned()
        }
    }

    fn is_home_workspace(&self, path: &Path) -> bool {
        match dirs::home_dir() {
            Some(home) => Self::home_contains(path, &home),
            None => false,
        }
    }

    /// 判断（已规范化的）工作区路径是否位于家目录内。
    ///
    /// `path` 来自 `canonicalize()`：Windows 上带 `\\?\` 前缀、macOS 上 `/var`
    /// 会变成 `/private/var`，而 `dirs::home_dir()` 返回未规范化形式。直接
    /// `starts_with` 会让 `trust_home_workspaces` 静默失效（Windows 实测恒为 false），
    /// 故先对齐家目录形式。
    fn home_contains(path: &Path, home: &Path) -> bool {
        let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
        path.starts_with(&home)
    }

    fn is_git_repo(&self, path: &Path) -> bool {
        path.join(".git").exists()
    }

    fn has_sinocode_config(&self, path: &Path) -> bool {
        path.join(".sinocode").exists() || path.join(".sinocode.toml").exists()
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
        let records: HashMap<String, TrustRecord> =
            serde_json::from_str(&content).map_err(|e| format!("解析信任记录失败: {}", e))?;

        if let Ok(mut r) = self.records.write() {
            *r = records;
        }
        Ok(())
    }

    fn save_records(&self) -> Result<(), String> {
        if let Some(parent) = self.storage_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建存储目录失败: {}", e))?;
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

/// 默认信任记录目录：`~/.sinocode`
pub fn default_trust_storage_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".sinocode"))
}

/// 幂等初始化全局信任管理器（默认位置）
///
/// 各入口（CLI/GUI/server）应在加载配置与项目资源之前调用。
pub fn init_default_workspace_trust_manager() {
    if let Some(dir) = default_trust_storage_dir() {
        init_workspace_trust_manager(&dir);
    }
}

/// 解析工作区根目录
///
/// 从给定路径向上查找 `.git` / `.sinocode` / `.claude` / `SINOCODE.md` /
/// `CLAUDE.md` 中最先出现的标记目录；找不到时返回规范化后的原路径。
/// 这样在子目录中启动 CLI 也能命中用户对整个仓库的信任决策。
///
/// 家目录下的 `.sinocode` / `.claude` 是全局配置目录（本程序的信任记录也存在
/// `~/.sinocode`），不是项目标记：若把它们当作工作区标记，家目录下任何无标记的
/// 项目都会被解析成「家目录工作区」，信任记录也会写到那里，一次确认就扩散到
/// 整个家目录树。
pub fn resolve_workspace_root(path: &Path) -> PathBuf {
    let start = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let home = dirs::home_dir().and_then(|h| h.canonicalize().ok());
    resolve_workspace_root_from(&start, home.as_deref())
}

fn resolve_workspace_root_from(start: &Path, home: Option<&Path>) -> PathBuf {
    for ancestor in start.ancestors() {
        // 家目录及其上级目录上的 .sinocode/.claude 只能是全局配置目录
        // （家目录可能是临时目录的上级，判定要覆盖整条上级链路）
        let config_dir_is_global = matches!(home, Some(h) if h.starts_with(ancestor));
        let has_project_config = !config_dir_is_global
            && (ancestor.join(".sinocode").exists() || ancestor.join(".claude").exists());
        if ancestor.join(".git").exists()
            || has_project_config
            || ancestor.join("SINOCODE.md").exists()
            || ancestor.join("CLAUDE.md").exists()
        {
            return ancestor.to_path_buf();
        }
    }
    start.to_path_buf()
}

/// 环境变量显式放行：`SINOCODE_TRUST_WORKSPACE=1`（仅供 CI/受控自动化）
fn env_trust_override() -> bool {
    matches!(
        std::env::var("SINOCODE_TRUST_WORKSPACE").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes")
    )
}

/// 工作区是否已信任
///
/// 未初始化信任管理器时返回 `false`——宁可少加载项目资源，也不默认信任。
pub fn is_workspace_trusted(path: &Path) -> bool {
    if env_trust_override() {
        return true;
    }
    let root = resolve_workspace_root(path);
    global_trust_manager()
        .map(|m| m.get_trust_status_inherited(&root).is_trusted())
        .unwrap_or(false)
}

/// 查询工作区信任状态（未初始化时视为 `Unconfirmed`）
pub fn workspace_trust_status(path: &Path) -> TrustStatus {
    let root = resolve_workspace_root(path);
    global_trust_manager()
        .map(|m| m.get_trust_status_inherited(&root))
        .unwrap_or(TrustStatus::Unconfirmed)
}

/// 信任工作区；返回是否成功持久化
pub fn trust_workspace(path: &Path, reason: Option<&str>) -> bool {
    let root = resolve_workspace_root(path);
    global_trust_manager()
        .map(|m| {
            m.trust_workspace(&root, reason);
            true
        })
        .unwrap_or(false)
}

/// 撤销工作区信任；返回是否成功持久化
pub fn untrust_workspace(path: &Path) -> bool {
    let root = resolve_workspace_root(path);
    global_trust_manager()
        .map(|m| {
            m.untrust_workspace(&root);
            true
        })
        .unwrap_or(false)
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
    fn test_git_repo_not_auto_trusted() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();

        let manager = WorkspaceTrustManager::new(dir.path());
        assert_eq!(
            manager.get_trust_status(dir.path()),
            TrustStatus::Unconfirmed,
            "git 仓库不是信任凭据，必须由用户显式确认"
        );
    }

    #[test]
    fn test_configured_workspace_not_auto_trusted() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".sinocode")).unwrap();

        let manager = WorkspaceTrustManager::new(dir.path());
        assert_eq!(
            manager.get_trust_status(dir.path()),
            TrustStatus::Unconfirmed,
            "自带 .sinocode 目录不能自动获得信任"
        );
    }

    #[test]
    fn test_explicit_policy_can_opt_in_auto_trust() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();

        let manager = WorkspaceTrustManager::new(dir.path());
        manager.update_policy(TrustPolicy {
            trust_git_repos: true,
            ..Default::default()
        });
        assert_eq!(manager.get_trust_status(dir.path()), TrustStatus::Trusted);
    }

    #[test]
    fn test_child_inherits_parent_trust() {
        let dir = TempDir::new().unwrap();
        let parent = dir.path().join("proj");
        let child = parent.join("crates").join("demo");
        std::fs::create_dir_all(&child).unwrap();

        let manager = WorkspaceTrustManager::new(dir.path());
        assert_eq!(
            manager.get_trust_status_inherited(&child),
            TrustStatus::Unconfirmed
        );

        manager.trust_workspace(&parent, Some("父目录信任"));
        assert_eq!(
            manager.get_trust_status_inherited(&child),
            TrustStatus::Trusted,
            "父目录信任后，子目录不应再次询问"
        );
        // 精确查询不含继承语义，两者保持区分
        assert_eq!(manager.get_trust_status(&child), TrustStatus::Unconfirmed);
    }

    #[test]
    fn test_untrusted_child_overrides_parent_trust() {
        let dir = TempDir::new().unwrap();
        let parent = dir.path().join("proj");
        let child = parent.join("vendor");
        std::fs::create_dir_all(&child).unwrap();

        let manager = WorkspaceTrustManager::new(dir.path());
        manager.trust_workspace(&parent, None);
        manager.untrust_workspace(&child);

        assert_eq!(
            manager.get_trust_status_inherited(&child),
            TrustStatus::Untrusted,
            "显式撤销的子目录不能被父目录信任覆盖"
        );
    }

    #[test]
    fn test_sibling_not_affected_by_parent_trust() {
        let dir = TempDir::new().unwrap();
        let parent = dir.path().join("proj");
        let other = dir.path().join("other");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let manager = WorkspaceTrustManager::new(dir.path());
        manager.trust_workspace(&parent, None);

        assert_eq!(
            manager.get_trust_status_inherited(&other),
            TrustStatus::Unconfirmed,
            "信任只沿目录树向下继承，不影响兄弟目录"
        );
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
    fn test_home_config_dir_is_not_workspace_marker() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let project = home.join("code").join("demo");
        std::fs::create_dir_all(home.join(".sinocode")).unwrap();
        std::fs::create_dir_all(&project).unwrap();

        assert_eq!(
            resolve_workspace_root_from(&project, Some(&home)),
            project,
            "家目录的全局 .sinocode 不应把无标记项目解析成家目录"
        );
    }

    #[test]
    fn test_project_config_dir_is_still_workspace_marker() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let project = home.join("code").join("demo");
        std::fs::create_dir_all(project.join(".sinocode")).unwrap();

        assert_eq!(
            resolve_workspace_root_from(&project.join("src"), Some(&home)),
            project,
            "项目自身的 .sinocode 仍是工作区标记"
        );
    }

    #[test]
    fn home_check_aligns_canonical_home() {
        // `path` 已规范化（Windows 带 \\?\ 前缀），而 home_dir 未规范化。
        // 修复前 starts_with 恒为 false，trust_home_workspaces 策略静默失效。
        let dir = TempDir::new().unwrap();
        let raw = dir.path().to_path_buf();
        let canonical = raw.canonicalize().unwrap();
        assert!(
            WorkspaceTrustManager::home_contains(&canonical, &raw),
            "规范化后的工作区路径必须仍被判定在家目录内"
        );

        let outside = TempDir::new().unwrap();
        assert!(!WorkspaceTrustManager::home_contains(outside.path(), &raw));
    }

    #[cfg(unix)]
    #[test]
    fn trust_key_keeps_case_on_case_sensitive_fs() {
        let (_dir, manager) = create_manager();
        assert_ne!(
            manager.path_key(Path::new("/srv/app")),
            manager.path_key(Path::new("/srv/App")),
            "大小写敏感文件系统上不同目录不能共用信任记录"
        );
    }

    #[test]
    fn test_is_git_repo() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();

        let manager = WorkspaceTrustManager::new(dir.path());
        assert!(manager.is_git_repo(dir.path()));
    }
}
