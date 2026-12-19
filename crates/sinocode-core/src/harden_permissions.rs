// =============================================================================
// SinoCode Core - 配置/密钥文件权限硬化 (File Permission Hardening)
// =============================================================================
// 对敏感文件（配置、密钥、凭据）设置严格权限
// 防止其他用户读取/修改。
//
// - Unix: chmod 600 (owner only read/write)
// - Windows: 限制 ACL 仅当前用户可访问
//
// 解决的问题：
//   API Key、OAuth Token 等敏感信息默认权限过宽，其他用户可读取。
//   本模块提供一键硬化函数，确保敏感文件仅所有者可访问。
// =============================================================================

use std::path::Path;
use tracing::debug;
#[cfg(not(windows))]
use tracing::warn;

/// 硬化结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardenResult {
    /// 成功硬化
    Hardened,
    /// 文件不存在（无需硬化）
    NotFound,
    /// 文件已是安全权限（无需修改）
    AlreadySecure,
    /// 平台不支持真正的硬化操作，已跳过（如 Windows 未引入 ACL 依赖）
    Skipped,
    /// 硬化失败
    Failed(String),
}

impl HardenResult {
    pub fn is_ok(&self) -> bool {
        matches!(
            self,
            Self::Hardened | Self::NotFound | Self::AlreadySecure | Self::Skipped
        )
    }
}

/// 硬化用户配置文件（~/.sinocode/ 目录下的 JSON/TOML 等）
///
/// 限制为仅所有者可读写（Unix 600，Windows 仅当前用户）。
pub fn harden_user_config(path: impl AsRef<Path>) -> HardenResult {
    let path = path.as_ref();
    if !path.exists() {
        return HardenResult::NotFound;
    }
    harden_file_owner_only(path)
}

/// 硬化密钥/凭据文件（API Key、OAuth Token 等）
///
/// 比 `harden_user_config` 更严格：Unix 400（仅所有者可读，不可写），
/// 用于纯读取的密钥文件。
pub fn harden_secret_file(path: impl AsRef<Path>) -> HardenResult {
    let path = path.as_ref();
    if !path.exists() {
        return HardenResult::NotFound;
    }

    #[cfg(unix)]
    {
        harden_unix(path, 0o400) // r-------- (owner read only)
    }

    #[cfg(windows)]
    {
        // Windows 不区分读/写权限粒度，复用 owner-only
        harden_windows_owner_only(path)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        HardenResult::Failed("unsupported platform".to_string())
    }
}

/// 硬化目录（递归设置权限）
///
/// 对目录本身和所有子文件设置 owner-only 权限。
pub fn harden_directory(path: impl AsRef<Path>) -> HardenResult {
    let path = path.as_ref();
    if !path.exists() {
        return HardenResult::NotFound;
    }
    if !path.is_dir() {
        return HardenResult::Failed(format!("{:?} 不是目录", path));
    }

    // 硬化目录本身
    let dir_result = harden_file_owner_only(path);
    if !dir_result.is_ok() {
        return dir_result;
    }

    // 递归硬化所有子项
    let mut failed: Vec<String> = Vec::new();
    // 聚合口径（v1.0.669）：目录本身与所有子项都未发生实际变更（没有任何
    // HardenResult::Hardened）时才返回 AlreadySecure，否则 HardenResult::Hardened。
    // 旧实现两轮聚合后恒返回 Hardened，AlreadySecure 在目录级不可达，
    // 调用方（lib.rs 的 debug 日志分支）永远走不到「已安全无需修改」分支。
    let mut changed = !matches!(dir_result, HardenResult::AlreadySecure);
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let entry_result = if entry_path.is_dir() {
                harden_directory(&entry_path)
            } else {
                harden_file_owner_only(&entry_path)
            };
            if let HardenResult::Failed(e) = entry_result {
                failed.push(format!("{:?}: {}", entry_path, e))
            } else if matches!(entry_result, HardenResult::Hardened) {
                changed = true;
            }
        }
    }

    if !failed.is_empty() {
        HardenResult::Failed(format!("部分子项硬化失败: {}", failed.join("; ")))
    } else if changed {
        HardenResult::Hardened
    } else {
        HardenResult::AlreadySecure
    }
}

/// 验证外部认证文件
///
/// 检查文件是否存在于指定路径，且权限是否安全。
/// 返回 (exists, is_secure)
pub fn validate_external_auth_file(path: impl AsRef<Path>) -> (bool, bool) {
    let path = path.as_ref();
    if !path.exists() {
        return (false, false);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(meta) => {
                let mode = meta.permissions().mode();
                // 检查是否有 group/other 权限
                let group_other = mode & 0o077;
                (true, group_other == 0)
            }
            Err(_) => (true, false),
        }
    }

    #[cfg(windows)]
    {
        // R10-DEEP-008: Windows 权限检查。
        // Windows 没有 Unix 的 stat 权限位模型，精确的 ACL 检查需要 windows-acl 或 windows-sys crate。
        // 当前做基本检查：文件必须存在，且位于用户主目录下（API Key 通常存于 ~/.sinocode/）。
        // 更严格的 ACL 检查留待未来引入 windows-sys 后实现。
        if !path.exists() {
            return (false, false);
        }
        // 检查文件是否位于用户主目录下（基本安全边界）
        let in_home = dirs::home_dir()
            .map(|home| path.starts_with(&home))
            .unwrap_or(false);
        (true, in_home)
    }

    #[cfg(not(any(unix, windows)))]
    {
        (true, false)
    }
}

/// 硬化 ~/.sinocode/ 目录下所有敏感文件
///
/// 典型用法：程序启动时调用，确保配置目录权限安全。
pub fn harden_sinocode_home() -> HardenResult {
    let home = match dirs::home_dir() {
        Some(h) => h,
        None => return HardenResult::Failed("无法获取 home 目录".to_string()),
    };
    let sinocode_dir = home.join(".sinocode");
    if !sinocode_dir.exists() {
        return HardenResult::NotFound;
    }

    // Windows：真正的 ACL 硬化未实现（见 `harden_windows_owner_only` 的注释），
    // 现有实现只对目录与每个文件做一次「可访问性探测」。`~/.sinocode/` 下几百个
    // 会话/用量文件时，这串 OpenOptions 探测要 0.4–0.6s，却**不改变任何权限**——
    // 纯开销。直接返回 Skipped，不做探测：探测失败也只会记一条 warn，而真正
    // 需要发现「目录不可读」的地方（会话读写）本来就会报错。
    #[cfg(windows)]
    {
        debug!(
            "Windows 平台权限硬化未实现（需要 windows-sys crate），跳过: {:?}",
            sinocode_dir
        );
        HardenResult::Skipped
    }

    #[cfg(not(windows))]
    {
        debug!("硬化 ~/.sinocode/ 目录权限");
        let dir_result = harden_directory(&sinocode_dir);

        // 单独硬化密钥文件（更严格权限）
        let secrets = [
            sinocode_dir.join("credentials.json"),
            sinocode_dir.join("secrets.json"),
            sinocode_dir.join("api_keys.json"),
            sinocode_dir.join("auth.json"),
            // #13：独立凭证文件（`[keys]` 段）
            sinocode_dir.join("credentials.toml"),
        ];
        // `.env` 是模块文档化的用户可编辑分层来源（不进 secrets 列表）：
        // harden_secret_file 会把 POSIX 文件锁成 400（r--------），用户此后
        // 无法直接编辑自己的密钥文件；600（rw-------）保持可编辑。
        let user_dotenv = sinocode_dir.join(".env");
        if user_dotenv.exists() {
            match harden_file_owner_only(&user_dotenv) {
                HardenResult::Hardened => debug!("已收紧用户 .env 权限: {:?}", user_dotenv),
                HardenResult::AlreadySecure => {
                    debug!("用户 .env 权限已安全: {:?}", user_dotenv)
                }
                HardenResult::Failed(e) => {
                    warn!("收紧用户 .env 权限失败 {:?}: {}", user_dotenv, e)
                }
                _ => {}
            }
        }
        for secret in &secrets {
            if secret.exists() {
                match harden_secret_file(secret) {
                    HardenResult::Hardened => debug!("已硬化密钥文件: {:?}", secret),
                    HardenResult::AlreadySecure => debug!("密钥文件已安全: {:?}", secret),
                    HardenResult::Skipped => {
                        debug!("密钥文件硬化已跳过（平台不支持）: {:?}", secret)
                    }
                    HardenResult::NotFound => {}
                    HardenResult::Failed(e) => warn!("硬化密钥文件失败 {:?}: {}", secret, e),
                }
            }
        }
        dir_result
    }
}

// -------------------- 平台实现 --------------------

/// 通用硬化：仅所有者可读写（Unix 600，Windows owner-only）
fn harden_file_owner_only(path: &Path) -> HardenResult {
    #[cfg(unix)]
    {
        harden_unix(path, 0o600) // rw-------
    }

    #[cfg(windows)]
    {
        harden_windows_owner_only(path)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        HardenResult::Failed("unsupported platform".to_string())
    }
}

#[cfg(unix)]
fn harden_unix(path: &Path, mode: u32) -> HardenResult {
    use std::os::unix::fs::PermissionsExt;

    // 检查当前权限
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return HardenResult::Failed(format!("读取元数据失败: {}", e)),
    };
    let current_mode = meta.permissions().mode();
    // R13-HP-001 修复：`Permissions::mode()` 返回完整 st_mode（含文件类型位，
    // 如普通文件 0o100644、目录 0o40755），而 target_mode 只含权限位（0o600/0o400），
    // 二者永远不会相等，导致 AlreadySecure 永不返回、每次调用都无条件 chmod 一次。
    // 掩去类型位/特殊位后与 target_mode 比较。
    let current_mode = current_mode & 0o7777;
    let target_mode = if path.is_dir() {
        // 目录需要执行权限才能进入
        mode | 0o100
    } else {
        mode
    };

    if current_mode == target_mode {
        return HardenResult::AlreadySecure;
    }

    // 设置权限
    match std::fs::set_permissions(path, std::fs::Permissions::from_mode(target_mode)) {
        Ok(()) => {
            debug!(
                "硬化 {:?}: 权限 {:o} -> {:o}",
                path, current_mode, target_mode
            );
            HardenResult::Hardened
        }
        Err(e) => HardenResult::Failed(format!("设置权限失败: {}", e)),
    }
}

#[cfg(windows)]
fn harden_windows_owner_only(path: &Path) -> HardenResult {
    // R10-DEEP-008: Windows 平台权限硬化未真正实现。
    // 真正的 ACL 硬化需要 windows-sys 或 windows-acl crate 调用 SetNamedSecurityInfo
    // 来限制 DACL 仅当前用户可访问。当前未引入该依赖，因此无法执行真正的硬化操作。
    // 此处仅做基本可访问性检查，并返回 Skipped 状态（而非 AlreadySecure，避免误导调用方）。
    // 未来引入 windows-sys 后，应在此处实现真正的 ACL 硬化逻辑。
    debug!(
        "Windows 平台权限硬化未实现（需要 windows-sys crate），跳过硬化: {:?}",
        path
    );

    // 目录使用 read_dir 验证可访问，文件用 OpenOptions 验证
    if path.is_dir() {
        match std::fs::read_dir(path) {
            Ok(_) => {
                debug!("Windows 目录可访问: {:?}", path);
                HardenResult::Skipped
            }
            Err(e) => HardenResult::Failed(format!("Windows 目录访问检查失败: {}", e)),
        }
    } else {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
        {
            Ok(_) => {
                debug!("Windows 文件可访问: {:?}", path);
                HardenResult::Skipped
            }
            Err(e) => HardenResult::Failed(format!("Windows 文件访问检查失败: {}", e)),
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_temp_file(name: &str, content: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("sinocode_harden_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn test_harden_result_is_ok() {
        assert!(HardenResult::Hardened.is_ok());
        assert!(HardenResult::NotFound.is_ok());
        assert!(HardenResult::AlreadySecure.is_ok());
        assert!(HardenResult::Skipped.is_ok());
        assert!(!HardenResult::Failed("err".to_string()).is_ok());
    }

    #[test]
    fn test_harden_user_config_not_found() {
        let result = harden_user_config("/nonexistent/path/to/config.json");
        assert_eq!(result, HardenResult::NotFound);
    }

    #[test]
    fn test_harden_secret_file_not_found() {
        let result = harden_secret_file("/nonexistent/secret.key");
        assert_eq!(result, HardenResult::NotFound);
    }

    #[test]
    fn test_harden_user_config_existing_file() {
        let path = make_temp_file("test_config.json", "{}");
        let result = harden_user_config(&path);
        assert!(result.is_ok(), "硬化应成功或已安全: {:?}", result);

        // 第二次调用应返回 AlreadySecure 或 Hardened
        let result2 = harden_user_config(&path);
        assert!(result2.is_ok());

        // 清理
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_harden_secret_file_existing() {
        let path = make_temp_file("test_secret.key", "api_key_12345");
        let result = harden_secret_file(&path);
        assert!(result.is_ok(), "密钥文件硬化应成功: {:?}", result);

        // 清理
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_harden_directory_not_found() {
        let result = harden_directory("/nonexistent/dir/");
        assert_eq!(result, HardenResult::NotFound);
    }

    #[test]
    fn test_harden_directory_not_a_directory() {
        let path = make_temp_file("not_a_dir.txt", "content");
        let result = harden_directory(&path);
        assert!(matches!(result, HardenResult::Failed(_)));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_harden_directory_with_files() {
        let dir = std::env::temp_dir().join("sinocode_harden_dir_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.json"), "{}").unwrap();
        std::fs::write(dir.join("b.txt"), "text").unwrap();
        std::fs::create_dir_all(dir.join("subdir")).unwrap();
        std::fs::write(dir.join("subdir/c.json"), "{}").unwrap();

        let result = harden_directory(&dir);
        assert!(result.is_ok(), "目录硬化应成功: {:?}", result);

        // 清理
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v1.0.669：目录级 AlreadySecure 聚合口径。旧实现第二轮聚合后恒返回
    /// Hardened，AlreadySecure 在目录级不可达（lib.rs 的 debug 日志分支死掉）。
    /// Unix 平台：第二轮调用时目录与子项都已 0o700/0o600，必须返回
    /// AlreadySecure；Windows 未实现真硬化，返回 Skipped，不适用本断言。
    #[cfg(unix)]
    #[test]
    fn test_harden_directory_second_call_already_secure() {
        let dir = std::env::temp_dir().join("sinocode_harden_idem_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.json"), "{}").unwrap();

        let first = harden_directory(&dir);
        assert!(first.is_ok(), "首次硬化应成功: {:?}", first);

        let second = harden_directory(&dir);
        assert_eq!(
            second,
            HardenResult::AlreadySecure,
            "二次调用应已安全返回 AlreadySecure 而非空转 Hardened: {:?}",
            second
        );

        // 清理
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_validate_external_auth_file_not_found() {
        let (exists, secure) = validate_external_auth_file("/nonexistent/auth.json");
        assert!(!exists);
        assert!(!secure);
    }

    #[test]
    fn test_validate_external_auth_file_exists() {
        let path = make_temp_file("test_auth.json", "{\"token\":\"abc\"}");
        let (exists, secure) = validate_external_auth_file(&path);
        assert!(exists);
        // 安全性取决于平台，只验证函数不 panic
        let _ = secure;
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_harden_sinocode_home_not_found() {
        // 设置一个不存在的 HOME（仅在测试中）
        // 注意：实际测试中无法修改 home_dir，这里只验证函数不 panic
        let _ = harden_sinocode_home();
    }

    /// Windows 上硬化是空操作：必须**直接返回 Skipped**，不做逐文件探测。
    ///
    /// 2026-12-18 实测：旧实现会对 `~/.sinocode/` 下每个文件做一次
    /// `OpenOptions` 可访问性探测（本机 656 个会话 + 若干 usage 文件），
    /// 阻塞启动 0.43–0.61s，却不改变任何权限。这条测试锁住「不再探测」。
    #[cfg(windows)]
    #[test]
    fn windows_hardening_skips_instead_of_probing_every_file() {
        // 该函数不接收路径参数，直接作用于真实 home；只断言返回值的语义：
        // 若 ~/.sinocode 存在 → Skipped（不是 Hardened/AlreadySecure）。
        let Some(home) = dirs::home_dir() else {
            return; // 无 home 环境（极端 CI），跳过
        };
        if !home.join(".sinocode").exists() {
            return;
        }
        assert_eq!(
            harden_sinocode_home(),
            HardenResult::Skipped,
            "Windows 未实现 ACL 硬化，必须直接 Skipped"
        );
    }

    #[test]
    fn test_harden_file_idempotent() {
        let path = make_temp_file("test_idempotent.json", "{}");

        // 第一次硬化
        let r1 = harden_user_config(&path);
        assert!(r1.is_ok());

        // 第二次硬化应返回 AlreadySecure 或 Hardened
        let r2 = harden_user_config(&path);
        assert!(r2.is_ok());

        let _ = std::fs::remove_file(&path);
    }
}
