//! 独立凭证存储（`<SINOCODE_HOME>/credentials.toml`）+ `.env` 分层（#13）
//!
//! # 为什么单独一份文件
//!
//! `config.toml` 会被 GUI/CLI 整份重写、也可能被提交进仓库；把明文 key 放在
//! `[api_keys]` 里既容易泄露，又没法只收紧凭证文件的权限。本模块把凭证集中到
//! `<SINOCODE_HOME>/credentials.toml` 的 `[keys]` 段：
//!
//! ```toml
//! [keys]
//! openai = "sk-..."
//! deepseek = ["sk-第一把", "sk-第二把"]   # 数组顺序 = 优先级
//! ```
//!
//! 格式与 `config.toml` 的 `[api_keys]` 完全同形（复用 [`ApiKeyValues`]），
//! 读旧写旧：只有一把时落盘仍是字符串。
//!
//! # 查找优先级（高 → 低）
//!
//! 1. `<SINOCODE_HOME>/credentials.toml` 的 `[keys]` 段 —— 本模块，每次按
//!    mtime + 文件长度判断是否需要重读，轮换 key 后**下一次解析即生效**
//! 2. 进程环境变量（`api_key_env` / `OPENAI_API_KEY` / `{PROVIDER}_API_KEY`）
//! 3. 项目 `.env`（`<cwd>/.env`）
//! 4. 用户 `.env`（`<SINOCODE_HOME>/.env`）
//! 5. 旧配置 `[api_keys]`（读时告警引导迁移）
//!
//! `.env` 只在内存里解析，**不写入进程环境**，避免污染子进程与并发会话。
//!
//! # 权限
//!
//! POSIX 上凭证文件必须是 `600`：权限过宽（group/other 任意位）时**拒载**并告警，
//! 写入时以 `600` 原子落盘。Windows 不做权限判断（与 `config.rs` 既有的
//! `check_config_permissions` 口径一致）。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::config::ApiKeyValues;

/// 凭证文件名（位于 `<SINOCODE_HOME>/` 下）
pub const CREDENTIALS_FILE_NAME: &str = "credentials.toml";

/// 用户级 `.env` 文件名（位于 `<SINOCODE_HOME>/` 下）
pub const USER_DOTENV_FILE_NAME: &str = ".env";

/// 项目级 `.env` 文件名（位于工作目录下）
pub const PROJECT_DOTENV_FILE_NAME: &str = ".env";

/// `credentials.toml` 的落盘结构：只有 `[keys]` 一段
#[derive(Debug, Default, Serialize, Deserialize)]
struct CredentialsFile {
    #[serde(default)]
    keys: BTreeMap<String, ApiKeyValues>,
}

/// 文件指纹：mtime 精度在部分文件系统上只有 1 秒，必须同时比长度，
/// 否则「同秒内改写成长度相同的 key」会漏掉热重载。
///
/// `mode`（POSIX 权限位）必须入指纹：`load_keys` 是否拒载取决于权限
/// （`insecure_permissions`），而不只是 mtime/len——`chmod 600` 只改 ctime
/// 不改 mtime，漏掉它会让「按告警收紧权限后同进程仍拒载」的错误结果
/// 被缓存。
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    mtime: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    mode: u32,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        mtime: meta.modified().ok(),
        len: meta.len(),
        #[cfg(unix)]
        mode: {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode()
        },
    })
}

/// SinoCode 主目录：`SINOCODE_HOME` 优先（测试/自定义安装），否则 `~/.sinocode`
pub fn sinocode_home() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("SINOCODE_HOME") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    dirs::home_dir().map(|home| home.join(".sinocode"))
}

/// 凭证文件路径：`<SINOCODE_HOME>/credentials.toml`
pub fn credentials_path() -> Option<PathBuf> {
    sinocode_home().map(|home| home.join(CREDENTIALS_FILE_NAME))
}

/// 项目级 `.env`：`<cwd>/.env`
pub fn project_dotenv_path() -> Option<PathBuf> {
    std::env::current_dir()
        .ok()
        .map(|dir| dir.join(PROJECT_DOTENV_FILE_NAME))
}

/// 用户级 `.env`：`<SINOCODE_HOME>/.env`
pub fn user_dotenv_path() -> Option<PathBuf> {
    sinocode_home().map(|home| home.join(USER_DOTENV_FILE_NAME))
}

// =============================================================================
// 凭证文件（mtime 热重读）
// =============================================================================

struct CachedCredentials {
    path: PathBuf,
    stamp: Option<FileStamp>,
    keys: BTreeMap<String, ApiKeyValues>,
}

static CREDENTIAL_CACHE: Mutex<Option<CachedCredentials>> = Mutex::new(None);

fn lock_cache() -> std::sync::MutexGuard<'static, Option<CachedCredentials>> {
    CREDENTIAL_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 清空缓存（写入后与测试隔离用）
pub fn invalidate_cache() {
    *lock_cache() = None;
}

/// POSIX 上检查凭证文件权限是否过宽；过宽返回实际 `mode`（八进制串）
#[cfg(unix)]
fn insecure_permissions(path: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path).ok()?.permissions().mode();
    if mode & 0o077 != 0 {
        Some(format!("{:o}", mode & 0o777))
    } else {
        None
    }
}

/// 非 POSIX 平台不做权限判断（Windows ACL 未接入，见模块文档）
#[cfg(not(unix))]
fn insecure_permissions(_path: &Path) -> Option<String> {
    None
}

fn load_keys(path: &Path, stamp: Option<&FileStamp>) -> BTreeMap<String, ApiKeyValues> {
    if stamp.is_none() {
        return BTreeMap::new();
    }
    if let Some(mode) = insecure_permissions(path) {
        warn!(
            "凭证文件 {} 权限过宽（{:o}），已拒载；请执行 chmod 600 后重试",
            path.display(),
            u32::from_str_radix(&mode, 8).unwrap_or(0)
        );
        return BTreeMap::new();
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            warn!("读取凭证文件 {} 失败: {}", path.display(), err);
            return BTreeMap::new();
        }
    };
    match toml::from_str::<CredentialsFile>(&text) {
        Ok(file) => file
            .keys
            .into_iter()
            .map(|(name, values)| (name.trim().to_lowercase(), values))
            .collect(),
        Err(err) => {
            warn!("解析凭证文件 {} 失败: {}", path.display(), err);
            BTreeMap::new()
        }
    }
}

/// 取凭证文件缓存（按 mtime + 长度热重读），再交给调用方读内容
fn with_credentials<R>(f: impl FnOnce(&BTreeMap<String, ApiKeyValues>) -> R) -> Option<R> {
    let path = credentials_path()?;
    let stamp = file_stamp(&path);
    let mut guard = lock_cache();
    let stale = match guard.as_ref() {
        Some(cached) => cached.path != path || cached.stamp != stamp,
        None => true,
    };
    if stale {
        let keys = load_keys(&path, stamp.as_ref());
        *guard = Some(CachedCredentials { path, stamp, keys });
    }
    guard.as_ref().map(|cached| f(&cached.keys))
}

/// 读取指定提供商在凭证文件里的 key 池（按 mtime + 长度热重读）
///
/// 返回空 = 凭证文件不存在 / 未配置该提供商 / 权限过宽被拒载 / 解析失败。
pub fn keys_for(provider: &str) -> Vec<String> {
    with_credentials(|keys| {
        keys.get(&provider.to_lowercase())
            .or_else(|| keys.get(provider))
            .map(ApiKeyValues::keys)
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

/// 凭证文件里**全部**提供商的 key 池快照（键为小写提供商名）
///
/// 供 `config show` 与 GUI 展示「已配置哪些密钥」；与 [`keys_for`] 共用同一份
/// mtime 缓存，轮换后同样即时可见。
pub fn all_keys() -> BTreeMap<String, Vec<String>> {
    with_credentials(|keys| {
        keys.iter()
            .map(|(name, values)| (name.clone(), values.keys()))
            .collect()
    })
    .unwrap_or_default()
}

/// 把 `config.api_keys` 里该提供商的明文池迁到凭证文件并从配置移除
///
/// 供所有写入口（GUI `save_provider` / `set_config`、CLI `provider add`）在
/// `upsert_provider` 之后调用：凭证文件优先级最高，若继续把新 key 留在
/// `config.api_keys`，用户刚写的值会被旧凭证盖住（「改了不生效」）。
///
/// 返回是否迁移了明文；`config.api_keys` 里没有该提供商时返回 `Ok(false)`。
pub fn adopt_plaintext(
    config: &mut crate::config::SinoCodeConfig,
    provider: &str,
) -> io::Result<bool> {
    let slot = provider.trim().to_lowercase();
    if slot.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "提供商名称不能为空",
        ));
    }
    let values = config
        .api_keys
        .remove(&slot)
        .or_else(|| config.api_keys.remove(provider));
    let Some(values) = values else {
        return Ok(false);
    };
    let keys = values.keys();
    save_keys(&slot, &keys)?;
    Ok(true)
}

/// `upsert_provider` 之后的凭证同步（GUI/CLI 共用）
///
/// - `plaintext_key_cleared`：改设环境变量后明文被清，凭证文件里的旧值也必须删掉，
///   否则「凭证文件优先级最高」会让环境变量配置永远不生效
/// - 改名：凭证文件里旧名的条目搬到新名（新名已有值则以新名/本次明文为准）
/// - 其余情况：把 `config.api_keys` 里的明文迁进凭证文件（见 [`adopt_plaintext`]）
pub fn sync_after_upsert(
    config: &mut crate::config::SinoCodeConfig,
    outcome: &crate::provider_config::ProviderUpsertOutcome,
) -> io::Result<()> {
    if outcome.plaintext_key_cleared {
        save_keys(&outcome.name, &[])?;
    } else {
        adopt_plaintext(config, &outcome.name)?;
    }
    if let Some(old) = outcome.renamed_from.as_deref() {
        let old_keys = keys_for(old);
        if !old_keys.is_empty() {
            // plaintext_key_cleared 时新名已被明确清空（改设环境变量），不能再把旧名
            // 明文搬回新名，否则「凭证文件优先级最高」让环境变量永远不生效
            // （bug-audit-2026-12-20 C）。旧名条目仍照常清理。
            if !outcome.plaintext_key_cleared && keys_for(&outcome.name).is_empty() {
                save_keys(&outcome.name, &old_keys)?;
            }
            save_keys(old, &[])?;
        }
    }
    Ok(())
}

fn read_credentials_file(path: &Path) -> io::Result<CredentialsFile> {
    if !path.exists() {
        return Ok(CredentialsFile::default());
    }
    let text = fs::read_to_string(path)?;
    toml::from_str(&text).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("凭证文件 {} 解析失败: {}", path.display(), err),
        )
    })
}

/// 原子写入凭证文件：先写同目录临时文件，再 rename 覆盖
///
/// POSIX 上临时文件以 `600` 创建，rename 后最终文件即为 `600`。
fn write_credentials_file(path: &Path, file: &CredentialsFile) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = toml::to_string_pretty(file)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))?;
    // 固定临时名在多进程并发保存时会共享同一路径，截断与写入交错，
    // 混合内容可能被 rename 成正式文件（同 `config.rs` 的并发修复口径）。
    let unique = format!(
        "{}.toml.tmp-{}-{}",
        path.file_stem()
            .map(std::path::Path::new)
            .and_then(std::path::Path::file_name)
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "credentials".to_string()),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp = path.with_file_name(unique);

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut handle = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        handle.write_all(body.as_bytes())?;
        handle.sync_all()?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, body.as_bytes())?;
    }

    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// 写入（或删除）某提供商的 key 池
///
/// `keys` 为空 = 从凭证文件删除该提供商。写入后清空缓存，下一次
/// [`keys_for`] 立即读回新值（热轮换）。
pub fn save_keys(provider: &str, keys: &[String]) -> io::Result<PathBuf> {
    let path = credentials_path().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "无法确定凭证文件位置（home 目录不可用）",
        )
    })?;
    let provider = provider.trim().to_lowercase();
    if provider.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "提供商名称不能为空",
        ));
    }

    let mut file = read_credentials_file(&path)?;
    match ApiKeyValues::from_keys(keys) {
        Some(values) => {
            file.keys.insert(provider, values);
        }
        None => {
            file.keys.remove(&provider);
        }
    }
    write_credentials_file(&path, &file)?;
    invalidate_cache();
    debug!("凭证文件已更新: {}", path.display());
    Ok(path)
}

// =============================================================================
// `.env` 分层（只读进内存，不写进程环境）
// =============================================================================

struct CachedDotenv {
    stamp: Option<FileStamp>,
    values: BTreeMap<String, String>,
}

static DOTENV_CACHE: Mutex<Option<HashMap<PathBuf, CachedDotenv>>> = Mutex::new(None);

fn lock_dotenv_cache() -> std::sync::MutexGuard<'static, Option<HashMap<PathBuf, CachedDotenv>>> {
    DOTENV_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 清空 `.env` 解析缓存（测试隔离用）
pub fn invalidate_dotenv_cache() {
    *lock_dotenv_cache() = None;
}

/// 解析 `.env` 文本：`KEY=VALUE` 行、`#` 注释、可选 `export ` 前缀、
/// 单/双引号包裹；双引号内支持 `\n` `\t` `\r` `\"` `\\` 转义。
///
/// **不做变量展开**（`$HOME` 之类保持字面量），也不写入进程环境。
pub fn parse_dotenv(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((raw_key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        out.insert(key.to_string(), unquote_dotenv(raw_value.trim()));
    }
    out
}

fn unquote_dotenv(value: &str) -> String {
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        let inner = &value[1..value.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => out.push(other),
                    None => {}
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn dotenv_file_values(path: &Path) -> Option<BTreeMap<String, String>> {
    let stamp = file_stamp(path)?;
    let mut guard = lock_dotenv_cache();
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(cached) = cache.get(path) {
        if cached.stamp == Some(stamp) {
            return Some(cached.values.clone());
        }
    }
    let values = match fs::read_to_string(path) {
        Ok(text) => parse_dotenv(&text),
        Err(err) => {
            warn!("读取 .env {} 失败: {}", path.display(), err);
            BTreeMap::new()
        }
    };
    cache.insert(
        path.to_path_buf(),
        CachedDotenv {
            stamp: Some(stamp),
            values: values.clone(),
        },
    );
    Some(values)
}

/// 按 `项目 .env → 用户 .env` 的顺序查一个变量名
///
/// 同名变量项目级优先；值会 trim，空值视为未设置。
pub fn dotenv_value(name: &str) -> Option<String> {
    dotenv_value_in(
        project_dotenv_path().as_deref(),
        user_dotenv_path().as_deref(),
        name,
    )
}

/// [`dotenv_value`] 的显式路径版本（测试用，生产走上面的默认路径）
pub(crate) fn dotenv_value_in(
    project: Option<&Path>,
    user: Option<&Path>,
    name: &str,
) -> Option<String> {
    for path in [project, user].into_iter().flatten() {
        if let Some(values) = dotenv_file_values(path) {
            if let Some(value) = values.get(name) {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SinoCodeConfig;

    /// 隔离 `SINOCODE_HOME`：持全局环境锁 + 临时目录，drop 时还原
    struct IsolatedHome {
        _guard: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
        dir: tempfile::TempDir,
    }

    impl IsolatedHome {
        fn new() -> Self {
            let guard = crate::test_env_lock();
            let previous = std::env::var_os("SINOCODE_HOME");
            let dir = tempfile::tempdir().expect("创建临时目录");
            std::env::set_var("SINOCODE_HOME", dir.path());
            invalidate_cache();
            invalidate_dotenv_cache();
            Self {
                _guard: guard,
                previous,
                dir,
            }
        }

        fn path(&self) -> std::path::PathBuf {
            self.dir.path().to_path_buf()
        }
    }

    impl Drop for IsolatedHome {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("SINOCODE_HOME", value),
                None => std::env::remove_var("SINOCODE_HOME"),
            }
            invalidate_cache();
            invalidate_dotenv_cache();
        }
    }

    #[test]
    fn parse_dotenv_handles_comments_export_and_quotes() {
        let text = r#"
# 注释行
export OPENAI_API_KEY=sk-plain
QUOTED="sk-quoted\nline"
SINGLE='sk-single'
EMPTY=
INVALID-LINE
  SPACED = value-with-spaces
"#;
        let values = parse_dotenv(text);
        assert_eq!(
            values.get("OPENAI_API_KEY").map(String::as_str),
            Some("sk-plain")
        );
        assert_eq!(
            values.get("QUOTED").map(String::as_str),
            Some("sk-quoted\nline")
        );
        assert_eq!(values.get("SINGLE").map(String::as_str), Some("sk-single"));
        assert_eq!(values.get("EMPTY").map(String::as_str), Some(""));
        assert_eq!(
            values.get("SPACED").map(String::as_str),
            Some("value-with-spaces")
        );
        assert!(!values.contains_key("INVALID-LINE"));
    }

    #[test]
    fn save_and_load_roundtrip() {
        let home = IsolatedHome::new();
        let path = save_keys("Acme", &["sk-a".to_string(), "sk-b".to_string()]).unwrap();
        assert!(path.starts_with(home.path()));
        assert!(path.ends_with(CREDENTIALS_FILE_NAME));
        assert_eq!(keys_for("acme"), vec!["sk-a", "sk-b"]);
        assert_eq!(keys_for("ACME"), vec!["sk-a", "sk-b"]);

        // 覆盖为单把：落盘仍是字符串（读旧写旧）
        save_keys("acme", &["sk-only".to_string()]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("acme = \"sk-only\""), "实际内容: {text}");
        assert_eq!(keys_for("acme"), vec!["sk-only"]);

        // 空列表 = 删除该提供商
        save_keys("acme", &[]).unwrap();
        assert!(keys_for("acme").is_empty());
    }

    #[test]
    fn keys_hot_reload_after_file_rewrite() {
        let _home = IsolatedHome::new();
        save_keys("acme", &["sk-first".to_string()]).unwrap();
        assert_eq!(keys_for("acme"), vec!["sk-first"]);

        // 直接改写文件（模拟运维轮换），长度不同以覆盖 mtime 精度问题
        save_keys("acme", &["sk-rotated-longer".to_string()]).unwrap();
        assert_eq!(keys_for("acme"), vec!["sk-rotated-longer"]);
    }

    #[test]
    fn project_dotenv_wins_over_user_dotenv() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project.env");
        let user = dir.path().join("user.env");
        fs::write(&project, "ACME_API_KEY=from-project\n").unwrap();
        fs::write(&user, "ACME_API_KEY=from-user\nONLY_USER=user-value\n").unwrap();

        assert_eq!(
            dotenv_value_in(Some(&project), Some(&user), "ACME_API_KEY").as_deref(),
            Some("from-project")
        );
        assert_eq!(
            dotenv_value_in(Some(&project), Some(&user), "ONLY_USER").as_deref(),
            Some("user-value")
        );
        assert_eq!(
            dotenv_value_in(Some(&project), Some(&user), "MISSING"),
            None
        );
    }

    #[test]
    fn credentials_file_wins_over_legacy_api_keys() {
        let _home = IsolatedHome::new();
        save_keys("acme", &["sk-from-credentials".to_string()]).unwrap();

        let mut config = SinoCodeConfig::default();
        config.api_keys.insert(
            "acme".to_string(),
            ApiKeyValues::Single("sk-from-legacy-config".to_string()),
        );
        assert_eq!(config.get_api_keys("acme"), vec!["sk-from-credentials"]);
    }

    #[cfg(unix)]
    #[test]
    fn insecure_permissions_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let _home = IsolatedHome::new();
        let mut config = SinoCodeConfig::default();
        config.api_keys.insert(
            "acme".to_string(),
            ApiKeyValues::Single("sk-from-legacy-config".to_string()),
        );

        let path = save_keys("acme", &["sk-from-credentials".to_string()]).unwrap();
        // 默认写入就是 600
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "凭证文件应以 600 创建");

        // 放宽到 644：拒载，回落到旧的 [api_keys]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        invalidate_cache();
        assert!(keys_for("acme").is_empty());
        assert_eq!(config.get_api_keys("acme"), vec!["sk-from-legacy-config"]);

        // 收紧回 600 后必须立即恢复加载：拒载与否取决于权限，而 chmod 只改
        // ctime —— 文件指纹必须含 mode，否则这条 chmod 修复等于没修（同进程
        // 仍按旧指纹拒载）。
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        invalidate_cache();
        assert_eq!(keys_for("acme"), vec!["sk-from-credentials"]);
    }

    #[test]
    fn adopt_plaintext_moves_legacy_keys_into_credentials_file() {
        let _home = IsolatedHome::new();
        let mut config = SinoCodeConfig::default();
        config.api_keys.insert(
            "acme".to_string(),
            ApiKeyValues::Single("sk-legacy".to_string()),
        );

        assert!(adopt_plaintext(&mut config, "Acme").unwrap());
        // config.toml 里的明文被移走，凭证文件成为唯一来源（优先级最高）
        assert!(config.api_keys.is_empty());
        assert_eq!(keys_for("acme"), vec!["sk-legacy"]);
        assert_eq!(config.get_api_keys("acme"), vec!["sk-legacy"]);

        // 无事可迁时不报错、不碰文件
        assert!(!adopt_plaintext(&mut config, "acme").unwrap());
    }

    #[test]
    fn sync_after_upsert_clears_credentials_when_plaintext_key_cleared() {
        let _home = IsolatedHome::new();
        save_keys("acme", &["sk-old".to_string()]).unwrap();
        let mut config = SinoCodeConfig::default();
        let outcome = crate::provider_config::ProviderUpsertOutcome {
            created: false,
            name: "acme".to_string(),
            renamed_from: None,
            plaintext_key_cleared: true,
        };

        sync_after_upsert(&mut config, &outcome).unwrap();
        // 否则凭证文件优先级最高，会让「改设环境变量」配置永远不生效
        assert!(keys_for("acme").is_empty());
    }

    #[test]
    fn sync_after_upsert_moves_renamed_credential_entry() {
        let _home = IsolatedHome::new();
        save_keys("old", &["sk-keep".to_string()]).unwrap();
        let mut config = SinoCodeConfig::default();
        let outcome = crate::provider_config::ProviderUpsertOutcome {
            created: false,
            name: "new".to_string(),
            renamed_from: Some("old".to_string()),
            plaintext_key_cleared: false,
        };

        sync_after_upsert(&mut config, &outcome).unwrap();
        assert_eq!(keys_for("new"), vec!["sk-keep"]);
        assert!(keys_for("old").is_empty());
    }

    /// 回归（bug-audit-2026-12-20 C）：改名且改设环境变量（明文被清）时，
    /// 旧名的明文绝不能搬回新名，否则凭证文件优先级最高，让环境变量永远不生效。
    #[test]
    fn sync_after_upsert_rename_never_restores_cleared_plaintext() {
        let _home = IsolatedHome::new();
        save_keys("old", &["sk-legacy".to_string()]).unwrap();
        let mut config = SinoCodeConfig::default();
        let outcome = crate::provider_config::ProviderUpsertOutcome {
            created: false,
            name: "new".to_string(),
            renamed_from: Some("old".to_string()),
            plaintext_key_cleared: true,
        };

        sync_after_upsert(&mut config, &outcome).unwrap();
        // 新名必须保持为空（走环境变量），旧名条目照常清理。
        assert!(
            keys_for("new").is_empty(),
            "改名+清明文时旧明文不得复活到新名"
        );
        assert!(keys_for("old").is_empty());
    }
}
