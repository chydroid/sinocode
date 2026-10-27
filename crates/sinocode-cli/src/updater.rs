// =============================================================================
// SinoCode CLI - 自动更新检查
// =============================================================================
// 从 GitHub API 获取最新 release 信息，与当前版本比较。
// 支持自动下载、SHA256 校验、平台适配安装。
// =============================================================================

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

// =============================================================================
// 数据结构
// =============================================================================

/// 版本信息
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ReleaseInfo {
    /// 版本号
    pub version: String,
    /// Git 标签
    pub tag: String,
    /// 发布页面 URL
    pub url: String,
    /// 更新说明
    pub notes: String,
    /// 发布附件列表
    pub assets: Vec<AssetInfo>,
}

/// 发布附件信息
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AssetInfo {
    /// 文件名
    pub name: String,
    /// 下载 URL
    pub browser_download_url: String,
    /// 文件大小（字节）
    pub size: u64,
}

/// 更新配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    /// 是否启用自动检查
    pub auto_check: bool,
    /// 检查间隔（小时）
    pub check_interval_hours: u64,
    /// 是否自动下载
    pub auto_download: bool,
    /// 是否在安装前提示
    pub prompt_before_install: bool,
    /// 是否包含预发布版本
    pub include_prerelease: bool,
    /// 自定义更新源 URL
    pub custom_update_url: Option<String>,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            auto_check: true,
            check_interval_hours: 24,
            auto_download: false,
            prompt_before_install: true,
            include_prerelease: false,
            custom_update_url: None,
        }
    }
}

/// 下载进度追踪
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    /// 文件总大小（字节）
    pub total_bytes: u64,
    /// 已下载大小（字节）
    pub downloaded_bytes: u64,
    /// 下载百分比
    pub percentage: f64,
    /// 下载速度（字节/秒）
    pub speed_bytes_per_sec: f64,
}

/// 更新检查器
///
/// 支持：
/// - 定时检查（可配置间隔）
/// - 启动时检查
/// - 静默检查（不打扰用户）
/// - 通知用户有新版本
pub struct UpdateChecker {
    /// 当前版本
    current_version: String,
    /// 检查间隔（秒）
    check_interval_secs: u64,
    /// 是否自动下载
    auto_download: bool,
    /// 是否自动安装
    auto_install: bool,
    /// 上次检查时间
    last_check: Arc<Mutex<Option<Instant>>>,
    /// 检查结果回调
    on_update_available: Option<Arc<dyn Fn(ReleaseInfo) + Send + Sync>>,
    /// 更新配置
    config: UpdateConfig,
}

impl UpdateChecker {
    /// 创建新的更新检查器
    pub fn new(current_version: &str) -> Self {
        Self {
            current_version: current_version.to_string(),
            check_interval_secs: 24 * 3600,
            auto_download: false,
            auto_install: false,
            last_check: Arc::new(Mutex::new(None)),
            on_update_available: None,
            config: UpdateConfig::default(),
        }
    }

    /// 设置是否自动下载
    pub fn with_auto_download(mut self, enabled: bool) -> Self {
        self.auto_download = enabled;
        self.config.auto_download = enabled;
        self
    }

    /// 设置是否自动安装
    pub fn with_auto_install(mut self, enabled: bool) -> Self {
        self.auto_install = enabled;
        self
    }

    /// 设置检查间隔（秒）
    pub fn with_interval(mut self, interval_secs: u64) -> Self {
        self.check_interval_secs = interval_secs;
        self
    }

    /// 设置更新配置
    pub fn with_config(mut self, config: UpdateConfig) -> Self {
        self.check_interval_secs = config.check_interval_hours * 3600;
        self.auto_download = config.auto_download;
        self.config = config;
        self
    }

    /// 设置更新可用回调
    pub fn on_update<F: Fn(ReleaseInfo) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_update_available = Some(Arc::new(f));
        self
    }

    /// 启动后台检查循环
    ///
    /// 返回 JoinHandle，调用方可持有以控制生命周期。
    pub async fn start_background_check(self) -> tokio::task::JoinHandle<()> {
        let current_version = self.current_version.clone();
        let interval_secs = self.check_interval_secs;
        let auto_download = self.auto_download;
        let _auto_install = self.auto_install;
        let last_check = self.last_check.clone();
        let on_update_available = self.on_update_available.clone();
        let _config = self.config.clone();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
            // 首次立即触发
            interval.tick().await;

            loop {
                interval.tick().await;

                tracing::debug!("后台更新检查: 当前版本 {}", current_version);

                match check_for_updates(&current_version).await {
                    Ok(Some(release)) => {
                        tracing::info!("发现新版本: {} -> {}", current_version, release.version);

                        if let Some(ref cb) = on_update_available {
                            cb(release.clone());
                        }

                        if auto_download {
                            match std::env::current_exe() {
                                Ok(exe_path) => {
                                    match download_and_install(&release, &exe_path).await {
                                        Ok(()) => {
                                            tracing::info!("自动更新完成");
                                        }
                                        Err(e) => {
                                            tracing::error!("自动下载更新失败: {}", e);
                                        }
                                    }
                                }
                                Err(e) => {
                                    tracing::error!("无法获取当前可执行文件路径: {}", e);
                                }
                            }
                        }

                        // 更新上次检查时间
                        let mut last = last_check.lock().await;
                        *last = Some(Instant::now());
                    }
                    Ok(None) => {
                        tracing::debug!("当前已是最新版本");
                        let mut last = last_check.lock().await;
                        *last = Some(Instant::now());
                    }
                    Err(e) => {
                        tracing::debug!("更新检查失败: {}", e);
                    }
                }
            }
        })
    }

    /// 立即检查一次
    pub async fn check_now(&self) -> anyhow::Result<Option<ReleaseInfo>> {
        let result = check_for_updates(&self.current_version).await?;

        if let Some(ref release) = result {
            if let Some(ref cb) = self.on_update_available {
                cb(release.clone());
            }
        }

        let mut last = self.last_check.lock().await;
        *last = Some(Instant::now());

        Ok(result)
    }
}

// =============================================================================
// 版本比较
// =============================================================================

/// 智能版本比较（支持 semver 和 pre-release）
/// 返回 true 如果 b > a
pub fn is_newer_version(b: &str, a: &str) -> bool {
    let parsed_b = parse_semver(b);
    let parsed_a = parse_semver(a);

    match (parsed_b, parsed_a) {
        (Some((bm, b_min, b_p, b_pre)), Some((am, a_min, a_p, a_pre))) => {
            // 比较主版本号
            if bm != am {
                return bm > am;
            }
            if b_min != a_min {
                return b_min > a_min;
            }
            if b_p != a_p {
                return b_p > a_p;
            }
            // 比较 pre-release 标签
            match (b_pre, a_pre) {
                (None, None) => false,    // 相等
                (None, Some(_)) => true,  // b 是正式版，a 是预发布版，b > a
                (Some(_), None) => false, // b 是预发布版，a 是正式版，b < a
                (Some(bp), Some(ap)) => {
                    // 预发布版本比较：按字母序
                    // 特殊处理：rc > beta > alpha
                    let rank = |pre: &str| -> u32 {
                        let lower = pre.to_lowercase();
                        if lower.starts_with("rc") {
                            3
                        } else if lower.starts_with("beta") {
                            2
                        } else if lower.starts_with("alpha") {
                            1
                        } else {
                            0
                        }
                    };
                    let br = rank(&bp);
                    let ar = rank(&ap);
                    if br != ar {
                        return br > ar;
                    }
                    bp > ap
                }
            }
        }
        _ => {
            // 解析失败时回退到简单字符串比较
            compare_versions_simple(b, a)
        }
    }
}

/// 解析 semver 版本号
/// 返回 (major, minor, patch, pre_release_suffix)
fn parse_semver(version: &str) -> Option<(u32, u32, u32, Option<String>)> {
    let version = version.trim_start_matches('v').trim_start_matches('V');

    // 分离 pre-release 后缀
    let (numeric_part, pre_release) = if let Some(pos) = version.find('-') {
        let (main, pre) = version.split_at(pos);
        (main, Some(pre[1..].to_string()))
    } else if let Some(pos) = version.find('+') {
        // 处理 build metadata (如 1.0.0+20130313144700)
        let (main, _) = version.split_at(pos);
        (main, None)
    } else {
        (version, None)
    };

    let parts: Vec<&str> = numeric_part.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }

    let major: u32 = parts[0].parse().ok()?;
    let minor: u32 = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch: u32 = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);

    Some((major, minor, patch, pre_release))
}

/// 简单的版本比较（按数字部分逐段比较）
///
/// 注意：`latest` / `current` 可能是形如 `v1.0.430` 的 tag，必须先去掉前导 `v` 再按
/// `.` 切分解析 —— 否则首段 `v1` 会因解析失败被 `filter_map` 丢弃，`v1.0.430`
/// 被当成 `[0, 430]`（丢掉 major=1）而 `1.0.430` 是 `[1, 0, 430]`，两者比较会错位
/// （实测 `compare_versions_simple("v1.0.430", "v1.0.431")` 返回 **false**）。
fn compare_versions_simple(latest: &str, current: &str) -> bool {
    let latest_parts: Vec<u32> = latest
        .trim_start_matches('v')
        .split('.')
        .filter_map(|s| s.parse().ok())
        .collect();
    let current_parts: Vec<u32> = current
        .trim_start_matches('v')
        .split('.')
        .filter_map(|s| s.parse().ok())
        .collect();

    let max_len = latest_parts.len().max(current_parts.len());
    let mut latest_extended = latest_parts.clone();
    let mut current_extended = current_parts.clone();

    while latest_extended.len() < max_len {
        latest_extended.push(0);
    }
    while current_extended.len() < max_len {
        current_extended.push(0);
    }

    for (l, c) in latest_extended.iter().zip(current_extended.iter()) {
        if l > c {
            return true;
        }
        if l < c {
            return false;
        }
    }

    false
}

// =============================================================================
// 更新检查
// =============================================================================

/// 检查更新
///
/// 从 **Gitee** API 获取最新 release，与当前版本比较。
/// 如果有新版本返回 Some(ReleaseInfo)，否则返回 None。
///
/// ## 为什么不是 GitHub
///
/// 更新源仓库（与 GUI 侧 `gui/src-tauri/src/update.rs` 保持一致）
const GITEE_OWNER: &str = "chydroid";
const GITEE_REPO: &str = "sinocode";

/// 我们的 release 只发在 Gitee（`chydroid/sinocode`）。此处曾指向
/// `api.github.com/repos/sinocode-community/sinocode/releases/latest`，
/// 该仓库 `releases/latest` 恒返回 404，而本函数遇到非 2xx 直接
/// `Ok(None)`（静默）→ CLI 的 `--check-update` / `--auto-update`
/// 从未真正工作过。改回 Gitee。
pub async fn check_for_updates(current_version: &str) -> anyhow::Result<Option<ReleaseInfo>> {
    // access_token 可选，公开仓库不加也能查（但有限速）
    let token = std::env::var("GITEE_TOKEN").unwrap_or_default();
    let url = if token.is_empty() {
        format!(
            "https://gitee.com/api/v5/repos/{}/{}/releases?per_page=20",
            GITEE_OWNER, GITEE_REPO
        )
    } else {
        format!(
            "https://gitee.com/api/v5/repos/{}/{}/releases?access_token={}&per_page=20",
            GITEE_OWNER, GITEE_REPO, token
        )
    };
    let client = reqwest::Client::builder()
        .user_agent("sinocode")
        .timeout(std::time::Duration::from_secs(30))
        .build()?;

    let resp = client.get(url).send().await;

    match resp {
        Ok(resp) => {
            if !resp.status().is_success() {
                return Ok(None);
            }

            let releases: Vec<serde_json::Value> = match resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::debug!("更新检查: Gitee API 响应 JSON 解析失败: {}", e);
                    return Ok(None);
                }
            };

            // Gitee /releases 不是按创建时间倒序（实测 v1.0.430 排在 v1.0.431 前面），
            // 因此不取 first()，改为自己挑版本号最高的那个。
            let Some(release) = pick_latest_release(&releases) else {
                return Ok(None);
            };

            let latest_version = release["tag_name"]
                .as_str()
                .unwrap_or("")
                .trim_start_matches('v');

            if latest_version.is_empty() {
                return Ok(None);
            }

            // 解析 assets
            let assets: Vec<AssetInfo> = release["assets"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| {
                            Some(AssetInfo {
                                name: a["name"].as_str()?.to_string(),
                                browser_download_url: a["browser_download_url"]
                                    .as_str()?
                                    .to_string(),
                                size: a["size"].as_u64().unwrap_or(0),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            if compare_versions_simple(latest_version, current_version) {
                Ok(Some(ReleaseInfo {
                    version: latest_version.to_string(),
                    tag: release["tag_name"].as_str().unwrap_or("").to_string(),
                    url: release["html_url"].as_str().unwrap_or("").to_string(),
                    notes: release["body"].as_str().unwrap_or("").to_string(),
                    assets,
                }))
            } else {
                Ok(None)
            }
        }
        Err(_) => {
            // 网络不可用，静默返回
            Ok(None)
        }
    }
}

/// 从 release 列表中挑出**版本号最高**的那个（纯函数，便于单测）。
///
/// Gitee `GET /releases` 返回顺序是「旧版在前、新版在后」，直接取 `first()`
/// 会拿到最旧的 release —— 见 `check_for_updates` 注释。这里不依赖接口排序。
fn pick_latest_release(releases: &[serde_json::Value]) -> Option<&serde_json::Value> {
    let mut best: Option<&serde_json::Value> = None;
    for r in releases {
        let tag = r["tag_name"].as_str().unwrap_or("");
        // 非版本号占位 tag（如 "latest"）跳过
        if tag.trim_start_matches('v').split('.').count() < 2 {
            continue;
        }
        // 注意参数顺序：compare_versions_simple(latest, current) 判断前者是否更新，
        // 这里要判断「新 tag 比当前 best 更新」，所以 (tag, best_tag)。
        let is_better = match best {
            None => true,
            Some(b) => compare_versions_simple(tag, b["tag_name"].as_str().unwrap_or("")),
        };
        if is_better {
            best = Some(r);
        }
    }
    best
}

/// 检查更新（使用自定义 URL）
pub async fn check_for_updates_with_url(
    current_version: &str,
    update_url: &str,
) -> anyhow::Result<Option<ReleaseInfo>> {
    let client = reqwest::Client::builder()
        .user_agent("sinocode")
        .timeout(std::time::Duration::from_secs(30))
        .build()?;

    let resp = match client.get(update_url).send().await {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };

    if !resp.status().is_success() {
        return Ok(None);
    }

    let release: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!("更新检查: API 响应 JSON 解析失败: {}", e);
            return Ok(None);
        }
    };

    let latest_version = release["tag_name"]
        .as_str()
        .unwrap_or("")
        .trim_start_matches('v');

    if latest_version.is_empty() {
        return Ok(None);
    }

    let assets: Vec<AssetInfo> = release["assets"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    Some(AssetInfo {
                        name: a["name"].as_str()?.to_string(),
                        browser_download_url: a["browser_download_url"].as_str()?.to_string(),
                        size: a["size"].as_u64().unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    if compare_versions_simple(latest_version, current_version) {
        Ok(Some(ReleaseInfo {
            version: latest_version.to_string(),
            tag: release["tag_name"].as_str().unwrap_or("").to_string(),
            url: release["html_url"].as_str().unwrap_or("").to_string(),
            notes: release["body"].as_str().unwrap_or("").to_string(),
            assets,
        }))
    } else {
        Ok(None)
    }
}

// =============================================================================
// 下载与安装
// =============================================================================

/// 下载并安装更新
///
/// 1. 从 GitHub Release 下载最新版本的可执行文件
/// 2. 验证下载文件的 SHA256 校验和
/// 3. 替换当前可执行文件（Windows 上使用 .bat 脚本延迟替换）
/// 4. 在 Linux/macOS 上使用原子重命名
pub async fn download_and_install(release: &ReleaseInfo, current_exe: &Path) -> anyhow::Result<()> {
    // 1. 找到匹配当前平台的附件
    let asset = find_platform_asset(release)?;

    tracing::info!(
        "开始下载更新: {} ({} bytes) 来自 {}",
        asset.name,
        asset.size,
        asset.browser_download_url
    );

    // 2. 下载文件
    let temp_file = download_asset_with_progress(asset, &release.version, None).await?;

    tracing::info!("下载完成: {}", temp_file.display());

    // 3. 验证 SHA256（如果存在对应的 .sha256 文件）
    let sha256_asset = find_sha256_asset(release, &asset.name);
    if let Some(sha_asset) = sha256_asset {
        tracing::info!("正在验证 SHA256 校验和...");
        let expected_sha256 = download_sha256_checksum(sha_asset).await?;
        if let Err(e) = verify_sha256_file(&temp_file, &expected_sha256) {
            // 校验失败必须清理临时文件：否则下次更新会命中“已完整下载”
            // 早退分支，永远复用坏包并反复失败。
            let _ = std::fs::remove_file(&temp_file);
            return Err(e);
        }
        tracing::info!("SHA256 校验通过");
    } else {
        tracing::warn!("未找到 SHA256 校验和文件，跳过校验");
    }

    // 4. 安装更新
    install_update(&temp_file, current_exe).await?;

    tracing::info!("更新安装完成，请重启程序以使用新版本");

    Ok(())
}

/// 在 Release 附件中查找匹配当前平台的二进制文件
fn find_platform_asset(release: &ReleaseInfo) -> anyhow::Result<&AssetInfo> {
    let platform_keywords = get_platform_keywords();

    // 优先精确匹配
    for asset in &release.assets {
        let name_lower = asset.name.to_lowercase();
        for keyword in &platform_keywords {
            if name_lower.contains(keyword) {
                // 排除 .sha256 等校验和文件
                if name_lower.ends_with(".sha256")
                    || name_lower.ends_with(".sha512")
                    || name_lower.ends_with(".md5")
                    || name_lower.ends_with(".asc")
                {
                    continue;
                }
                return Ok(asset);
            }
        }
    }

    // 如果没有找到平台特定文件，尝试找通用二进制
    for asset in &release.assets {
        let name_lower = asset.name.to_lowercase();
        if (name_lower.ends_with(".exe") || name_lower.contains("sinocode"))
            && !name_lower.ends_with(".sha256")
            && !name_lower.ends_with(".sha512")
            && !name_lower.ends_with(".md5")
        {
            return Ok(asset);
        }
    }

    anyhow::bail!(
        "在 Release {} 中未找到适配当前平台的二进制文件。可用附件: {}",
        release.version,
        release
            .assets
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// 获取当前平台的关键词列表
fn get_platform_keywords() -> Vec<&'static str> {
    if cfg!(target_os = "windows") {
        vec!["windows", "win64", "win32", "win-x86_64", "x86_64-windows"]
    } else if cfg!(target_os = "macos") {
        vec![
            "macos",
            "darwin",
            "mac",
            "apple",
            "x86_64-apple",
            "aarch64-apple",
        ]
    } else if cfg!(target_os = "linux") {
        if cfg!(target_arch = "x86_64") {
            vec!["linux", "x86_64-linux", "amd64", "linux-x86_64"]
        } else if cfg!(target_arch = "aarch64") {
            vec!["linux", "aarch64-linux", "arm64", "linux-aarch64"]
        } else {
            vec!["linux"]
        }
    } else {
        vec![]
    }
}

/// 在 Release 附件中查找 SHA256 校验和文件
fn find_sha256_asset<'a>(release: &'a ReleaseInfo, binary_name: &str) -> Option<&'a AssetInfo> {
    // 查找与二进制文件同名的 .sha256 文件
    let sha_name = format!("{}.sha256", binary_name);
    for asset in &release.assets {
        if asset.name == sha_name {
            return Some(asset);
        }
    }

    // 查找通用的 SHA256SUMS 文件
    for asset in &release.assets {
        let name_lower = asset.name.to_lowercase();
        if name_lower.contains("sha256") || name_lower == "checksums.txt" {
            return Some(asset);
        }
    }

    None
}

/// 下载 SHA256 校验和
async fn download_sha256_checksum(asset: &AssetInfo) -> anyhow::Result<String> {
    let client = reqwest::Client::builder()
        .user_agent("sinocode")
        .timeout(Duration::from_secs(60))
        .build()?;

    let resp = client.get(&asset.browser_download_url).send().await?;

    if !resp.status().is_success() {
        anyhow::bail!("下载 SHA256 校验和失败: HTTP {}", resp.status());
    }

    let body = resp.text().await?;
    Ok(body.trim().to_string())
}

/// 验证文件的 SHA256 校验和
fn verify_sha256_file(file_path: &Path, expected_checksum: &str) -> anyhow::Result<()> {
    let data = std::fs::read(file_path)?;
    let mut hasher = Sha256::new();
    hasher.update(&data);
    let result = hasher.finalize();
    let actual = format!("{:x}", result);

    // 支持多种校验和格式
    let expected_clean = expected_checksum
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase();

    if actual != expected_clean {
        anyhow::bail!(
            "SHA256 校验和不匹配\n  期望: {}\n  实际: {}",
            expected_clean,
            actual
        );
    }

    Ok(())
}

/// 把远端版本号收敛成文件名安全片段
///
/// `version` 来自 Gitee Release 的 `tag_name`（不可信）。附件名已做路径穿越
/// 校验，但版本号此前直接拼进临时文件名 —— 含 `/`、`\` 或 `..` 时会拼出一条
/// 意料之外的路径。这里只保留文件名安全字符。
fn sanitize_version_for_filename(version: &str) -> String {
    let cleaned: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        "unknown".to_string()
    } else {
        cleaned
    }
}

/// 下载附件（带进度回调）
async fn download_asset_with_progress(
    asset: &AssetInfo,
    version: &str,
    progress_callback: Option<&(dyn Fn(DownloadProgress) + Send + Sync)>,
) -> anyhow::Result<PathBuf> {
    let client = reqwest::Client::builder()
        .user_agent("sinocode")
        .timeout(Duration::from_secs(600)) // 10 分钟下载超时
        .build()?;

    // R13-UPDATE-002 修复：asset.name 来自远端 Release 元数据（不可信），
    // 若包含路径分隔符或 ".."，join 到 temp_dir 会构成路径穿越，把文件写到
    // 系统临时目录之外（任意文件写入）。拒绝不安全的文件名。
    if asset.name.is_empty()
        || asset.name.contains('/')
        || asset.name.contains('\\')
        || asset.name.contains("..")
    {
        anyhow::bail!("无效的附件文件名（含路径分隔符）: {}", asset.name);
    }

    let mut request = client.get(&asset.browser_download_url);

    // 断点续传：检查是否有临时文件。
    // 文件名带版本号：附件名跨版本复用（sinocode-windows-x86_64.exe），
    // 若只按附件名缓存，残留的旧版本完整文件会被当成“已下载完成”直接安装。
    let temp_dir = std::env::temp_dir();
    let temp_path = temp_dir.join(format!(
        "sinocode_update_{}_{}",
        sanitize_version_for_filename(version),
        asset.name
    ));
    let mut downloaded_bytes: u64 = 0;

    if temp_path.exists() {
        if let Ok(meta) = std::fs::metadata(&temp_path) {
            downloaded_bytes = meta.len();
            if downloaded_bytes > 0 && downloaded_bytes < asset.size {
                tracing::info!(
                    "断点续传: 已下载 {}/{} bytes ({:.1}%)",
                    downloaded_bytes,
                    asset.size,
                    (downloaded_bytes as f64 / asset.size as f64) * 100.0
                );
                request = request.header("Range", format!("bytes={}-", downloaded_bytes));
            } else if downloaded_bytes >= asset.size {
                // 文件已完整下载
                tracing::info!("文件已完整下载，跳过下载");
                return Ok(temp_path);
            } else {
                // 空文件，从头开始
                downloaded_bytes = 0;
            }
        }
    }

    let resp = request.send().await?;

    let status = resp.status();
    if !status.is_success() && status.as_u16() != 206 {
        anyhow::bail!("下载失败: HTTP {}", status);
    }

    let total_bytes = if status.as_u16() == 206 {
        // 断点续传响应
        asset.size
    } else {
        resp.content_length().unwrap_or(asset.size)
    };

    // R13-UPDATE-003 修复：断点续传的文件打开模式不应由"是否已有部分文件"决定，
    // 而应由服务器是否真正返回 206 分块响应决定。若服务器忽略 Range 头返回
    // 200 全量内容（部分旧服务器/CDN），此时若仍以 append 打开会把完整 body
    // 追加到已有部分文件之后，导致文件数据重复损坏（SHA256 必然校验失败）。
    // 仅在 206 时追加；否则一律新建/截断并从 0 开始写入。
    let is_partial = status.as_u16() == 206;
    let (mut file, mut current_bytes) = if is_partial && downloaded_bytes > 0 {
        let f = std::fs::OpenOptions::new().append(true).open(&temp_path)?;
        (f, downloaded_bytes)
    } else {
        let f = std::fs::File::create(&temp_path)?;
        (f, 0u64)
    };

    let start_time = Instant::now();
    let mut last_log_time = Instant::now();
    let mut bytes_since_last_log: u64 = 0;

    // 流式下载
    let mut stream = resp.bytes_stream();

    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        let chunk = chunk?;
        file.write_all(&chunk)?;
        current_bytes += chunk.len() as u64;
        bytes_since_last_log += chunk.len() as u64;

        // 进度回调或日志
        let elapsed = start_time.elapsed().as_secs_f64();
        let speed = if elapsed > 0.0 {
            current_bytes as f64 / elapsed
        } else {
            0.0
        };

        let progress = DownloadProgress {
            total_bytes,
            downloaded_bytes: current_bytes,
            percentage: if total_bytes > 0 {
                (current_bytes as f64 / total_bytes as f64) * 100.0
            } else {
                0.0
            },
            speed_bytes_per_sec: speed,
        };

        if let Some(ref cb) = progress_callback {
            cb(progress.clone());
        }

        // 每 2 秒或每 1MB 记录一次日志
        if last_log_time.elapsed() >= Duration::from_secs(2) || bytes_since_last_log >= 1024 * 1024
        {
            tracing::debug!(
                "下载进度: {:.1}% ({}/{}) - {:.1} MB/s",
                progress.percentage,
                format_bytes(current_bytes),
                format_bytes(total_bytes),
                speed / (1024.0 * 1024.0)
            );
            last_log_time = Instant::now();
            bytes_since_last_log = 0;
        }
    }

    file.flush()?;

    let total_elapsed = start_time.elapsed().as_secs_f64();
    let avg_speed = if total_elapsed > 0.0 {
        current_bytes as f64 / total_elapsed
    } else {
        0.0
    };

    tracing::info!(
        "下载完成: {} ({:.1} MB/s)",
        format_bytes(current_bytes),
        avg_speed / (1024.0 * 1024.0)
    );

    Ok(temp_path)
}

/// 格式化字节数
fn format_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB"];
    let mut size = bytes as f64;
    let mut unit_idx = 0;

    while size >= 1024.0 && unit_idx < UNITS.len() - 1 {
        size /= 1024.0;
        unit_idx += 1;
    }

    format!("{:.1} {}", size, UNITS[unit_idx])
}

/// 安装更新：将下载的文件替换当前可执行文件
async fn install_update(new_file: &Path, current_exe: &Path) -> anyhow::Result<()> {
    if cfg!(target_os = "windows") {
        install_update_windows(new_file, current_exe)?;
    } else {
        install_update_unix(new_file, current_exe)?;
    }

    Ok(())
}

/// Windows 上使用批处理脚本延迟替换
///
/// 因为 exe 正在运行不能直接替换，需要创建一个 .bat 脚本，
/// 在程序退出后运行脚本来替换文件。
fn install_update_windows(new_file: &Path, current_exe: &Path) -> anyhow::Result<()> {
    let bat_path = current_exe.with_extension("update.bat");
    let new_exe = current_exe.to_path_buf();

    // 确保目标路径存在
    if let Some(parent) = new_exe.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let bat_content = format!(
        r#"@echo off
chcp 65001 > nul
echo SinoCode 更新程序
echo.
echo 正在安装更新...

:wait_loop
timeout /t 2 /nobreak > nul
del /f "{}" 2>nul
if exist "{}" goto wait_loop

move /y "{}" "{}" > nul 2>&1
if errorlevel 1 (
    echo 更新失败，请手动替换文件
    echo 新文件: {}
    echo 目标: {}
    pause
    exit /b 1
)

echo 更新完成！
start "" "{}"
del "%~f0" 2>nul
exit /b 0
"#,
        new_exe.display(),
        new_exe.display(),
        new_file.display(),
        new_exe.display(),
        new_file.display(),
        new_exe.display(),
        new_exe.display(),
    );

    std::fs::write(&bat_path, bat_content)?;

    tracing::info!(
        "已创建更新脚本: {}。程序退出后将自动执行替换。",
        bat_path.display()
    );

    // 启动批处理脚本（在后台运行，等待主程序退出）
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd.exe")
            .args([
                "/C",
                "start",
                "",
                "cmd.exe",
                "/C",
                &bat_path.to_string_lossy(),
            ])
            .creation_flags(0x08000000)
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = std::process::Command::new("cmd.exe")
            .args([
                "/C",
                "start",
                "",
                "cmd.exe",
                "/C",
                &bat_path.to_string_lossy(),
            ])
            .spawn();
    }

    Ok(())
}

/// Linux/macOS 上使用原子重命名
#[cfg(unix)]
fn install_update_unix(new_file: &Path, current_exe: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    // 确保目标目录存在
    if let Some(parent) = current_exe.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // 保留原始文件权限
    let permissions = if current_exe.exists() {
        std::fs::metadata(current_exe)
            .ok()
            .map(|m| m.permissions().mode())
            .unwrap_or(0o755)
    } else {
        0o755
    };

    // 设置新文件为可执行
    let mut perms = std::fs::metadata(new_file)?.permissions();
    perms.set_mode(permissions);
    std::fs::set_permissions(new_file, perms)?;

    // 原子重命名
    std::fs::rename(new_file, current_exe)?;

    tracing::info!("已更新: {}", current_exe.display());

    Ok(())
}

/// 非 Unix 平台的占位实现（不应被调用）
#[cfg(not(unix))]
fn install_update_unix(_new_file: &Path, _current_exe: &Path) -> anyhow::Result<()> {
    // Windows 上不应调用此函数，install_update 会走 install_update_windows
    // R17-BUG-002: 改为返回错误而非 unreachable!，避免未来调用顺序变更时 panic
    anyhow::bail!("install_update_unix 不应在非 Unix 平台上被调用")
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_version_for_filename() {
        assert_eq!(sanitize_version_for_filename("1.0.510"), "1.0.510");
        assert_eq!(
            sanitize_version_for_filename("1.0.510-beta_1"),
            "1.0.510-beta_1"
        );
        // 路径分隔符与穿越片段必须被清掉
        assert_eq!(
            sanitize_version_for_filename("1.0/../../evil"),
            "1.0....evil"
        );
        assert_eq!(sanitize_version_for_filename("1.0\\..\\x"), "1.0..x");
        // 只剩点或空串时退化为固定值，避免生成 "." / ".." 之类的目录名
        assert_eq!(sanitize_version_for_filename(""), "unknown");
        assert_eq!(sanitize_version_for_filename(".."), "unknown");
    }

    // ── 版本比较测试 ──

    #[test]
    fn test_compare_versions_simple() {
        // 基本比较
        assert!(compare_versions_simple("0.2.0", "0.1.0"));
        assert!(compare_versions_simple("1.0.0", "0.9.9"));
        assert!(compare_versions_simple("0.1.1", "0.1.0"));

        // 相同版本
        assert!(!compare_versions_simple("0.1.0", "0.1.0"));

        // 旧版本
        assert!(!compare_versions_simple("0.1.0", "0.2.0"));
        assert!(!compare_versions_simple("0.9.9", "1.0.0"));

        // 不同长度但等价版本
        assert!(compare_versions_simple("1.0", "0.9"));
        assert!(!compare_versions_simple("0.1.0", "0.1")); // 0.1.0 不比 0.1 新
    }

    #[test]
    fn test_parse_semver() {
        // 标准 semver
        assert_eq!(parse_semver("1.2.3"), Some((1, 2, 3, None)));
        assert_eq!(parse_semver("0.1.0"), Some((0, 1, 0, None)));
        assert_eq!(parse_semver("10.20.30"), Some((10, 20, 30, None)));

        // 带 v 前缀
        assert_eq!(parse_semver("v1.2.3"), Some((1, 2, 3, None)));
        assert_eq!(parse_semver("V2.0.0"), Some((2, 0, 0, None)));

        // 两段版本号
        assert_eq!(parse_semver("1.2"), Some((1, 2, 0, None)));
        assert_eq!(parse_semver("1"), Some((1, 0, 0, None)));

        // pre-release
        assert_eq!(
            parse_semver("1.0.0-alpha"),
            Some((1, 0, 0, Some("alpha".to_string())))
        );
        assert_eq!(
            parse_semver("1.0.0-beta.1"),
            Some((1, 0, 0, Some("beta.1".to_string())))
        );
        assert_eq!(
            parse_semver("1.0.0-rc.2"),
            Some((1, 0, 0, Some("rc.2".to_string())))
        );

        // build metadata
        assert_eq!(parse_semver("1.0.0+20130313144700"), Some((1, 0, 0, None)));

        // 无效版本
        assert_eq!(parse_semver("abc"), None);
        assert_eq!(parse_semver(""), None);
    }

    #[test]
    fn test_is_newer_version() {
        // 基本比较
        assert!(is_newer_version("0.2.0", "0.1.0"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(is_newer_version("0.1.1", "0.1.0"));

        // 相同版本
        assert!(!is_newer_version("0.1.0", "0.1.0"));

        // 旧版本
        assert!(!is_newer_version("0.1.0", "0.2.0"));
        assert!(!is_newer_version("0.9.9", "1.0.0"));

        // 正式版 vs 预发布版
        assert!(is_newer_version("1.0.0", "1.0.0-rc.1"));
        assert!(!is_newer_version("1.0.0-rc.1", "1.0.0"));

        // pre-release 排序
        assert!(is_newer_version("1.0.0-rc.1", "1.0.0-beta.1"));
        assert!(is_newer_version("1.0.0-beta.2", "1.0.0-beta.1"));
        assert!(is_newer_version("1.0.0-beta.1", "1.0.0-alpha.1"));

        // 不同长度但等价版本
        assert!(is_newer_version("1.0", "0.9"));
        assert!(!is_newer_version("0.1.0", "0.1"));
    }

    #[test]
    fn test_release_info_serialization() {
        let info = ReleaseInfo {
            version: "0.2.0".to_string(),
            tag: "v0.2.0".to_string(),
            url: "https://github.com/sinocode-community/sinocode/releases/tag/v0.2.0".to_string(),
            notes: "新增 Hook 系统增强".to_string(),
            assets: vec![AssetInfo {
                name: "sinocode-windows-x86_64.exe".to_string(),
                browser_download_url: "https://example.com/sinocode.exe".to_string(),
                size: 1024000,
            }],
        };

        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("0.2.0"));
        assert!(json.contains("Hook"));
        assert!(json.contains("assets"));

        let deserialized: ReleaseInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.version, "0.2.0");
        assert_eq!(deserialized.tag, "v0.2.0");
        assert_eq!(deserialized.assets.len(), 1);
        assert_eq!(deserialized.assets[0].name, "sinocode-windows-x86_64.exe");
    }

    #[test]
    fn test_update_config_default() {
        let config = UpdateConfig::default();
        assert!(config.auto_check);
        assert_eq!(config.check_interval_hours, 24);
        assert!(!config.auto_download);
        assert!(config.prompt_before_install);
        assert!(!config.include_prerelease);
        assert!(config.custom_update_url.is_none());
    }

    #[test]
    fn test_update_config_serialization() {
        let config = UpdateConfig {
            auto_check: false,
            check_interval_hours: 12,
            auto_download: true,
            prompt_before_install: false,
            include_prerelease: true,
            custom_update_url: Some("https://custom.example.com/releases".to_string()),
        };

        let json = serde_json::to_string(&config).unwrap();
        assert!(json.contains("false"));
        assert!(json.contains("12"));
        assert!(json.contains("custom.example.com"));

        let deserialized: UpdateConfig = serde_json::from_str(&json).unwrap();
        assert!(!deserialized.auto_check);
        assert_eq!(deserialized.check_interval_hours, 12);
        assert!(deserialized.auto_download);
        assert!(!deserialized.prompt_before_install);
        assert!(deserialized.include_prerelease);
        assert_eq!(
            deserialized.custom_update_url,
            Some("https://custom.example.com/releases".to_string())
        );
    }

    #[test]
    fn test_format_bytes() {
        assert_eq!(format_bytes(0), "0.0 B");
        assert_eq!(format_bytes(500), "500.0 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(1048576), "1.0 MB");
        assert_eq!(format_bytes(1073741824), "1.0 GB");
    }

    #[test]
    fn test_find_platform_asset() {
        let release = ReleaseInfo {
            version: "1.0.0".to_string(),
            tag: "v1.0.0".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            assets: vec![
                AssetInfo {
                    name: "sinocode-linux-x86_64.tar.gz".to_string(),
                    browser_download_url: "https://example.com/linux".to_string(),
                    size: 1024,
                },
                AssetInfo {
                    name: "sinocode-windows-x86_64.exe".to_string(),
                    browser_download_url: "https://example.com/win".to_string(),
                    size: 2048,
                },
                AssetInfo {
                    name: "sinocode-macos-x86_64.tar.gz".to_string(),
                    browser_download_url: "https://example.com/mac".to_string(),
                    size: 3072,
                },
                AssetInfo {
                    name: "sinocode-windows-x86_64.exe.sha256".to_string(),
                    browser_download_url: "https://example.com/win.sha256".to_string(),
                    size: 64,
                },
            ],
        };

        let result = find_platform_asset(&release);
        // 在不同平台上会有不同结果，确保函数能正常执行
        if cfg!(target_os = "windows") {
            assert!(result.is_ok());
            let asset = result.unwrap();
            assert!(asset.name.contains("win"));
        }
    }

    #[test]
    fn test_find_sha256_asset() {
        let release = ReleaseInfo {
            version: "1.0.0".to_string(),
            tag: "v1.0.0".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            assets: vec![
                AssetInfo {
                    name: "sinocode.exe".to_string(),
                    browser_download_url: "https://example.com/exe".to_string(),
                    size: 1024,
                },
                AssetInfo {
                    name: "sinocode.exe.sha256".to_string(),
                    browser_download_url: "https://example.com/sha".to_string(),
                    size: 64,
                },
            ],
        };

        let result = find_sha256_asset(&release, "sinocode.exe");
        assert!(result.is_some());
        assert_eq!(result.unwrap().name, "sinocode.exe.sha256");
    }

    #[test]
    fn test_find_sha256_asset_not_found() {
        let release = ReleaseInfo {
            version: "1.0.0".to_string(),
            tag: "v1.0.0".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            assets: vec![AssetInfo {
                name: "sinocode.exe".to_string(),
                browser_download_url: "https://example.com/exe".to_string(),
                size: 1024,
            }],
        };

        let result = find_sha256_asset(&release, "sinocode.exe");
        assert!(result.is_none());
    }

    #[test]
    fn test_verify_sha256() {
        // 创建临时文件
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.bin");
        std::fs::write(&file_path, b"hello world").unwrap();

        // 计算正确的 SHA256
        let mut hasher = Sha256::new();
        hasher.update(b"hello world");
        let expected = format!("{:x}", hasher.finalize());

        // 验证通过
        assert!(verify_sha256_file(&file_path, &expected).is_ok());

        // 验证失败
        assert!(verify_sha256_file(&file_path, "deadbeef").is_err());
    }

    #[test]
    fn test_pick_latest_release_ignores_gitee_order() {
        // 复现 Gitee /releases 的真实顺序：v1.0.430 排在 v1.0.431 前面
        let releases: Vec<serde_json::Value> = vec![
            serde_json::json!({"tag_name": "v1.0.430", "created_at": "2026-10-05T15:32:30+08:00"}),
            serde_json::json!({"tag_name": "v1.0.431", "created_at": "2026-10-05T20:40:22+08:00"}),
        ];
        let latest = pick_latest_release(&releases).expect("应有 release");
        assert_eq!(latest["tag_name"].as_str().unwrap(), "v1.0.431");

        // 乱序 + 三版本
        let mixed: Vec<serde_json::Value> = vec![
            serde_json::json!({"tag_name": "v1.0.429"}),
            serde_json::json!({"tag_name": "v1.0.431"}),
            serde_json::json!({"tag_name": "v1.0.430"}),
        ];
        assert_eq!(
            pick_latest_release(&mixed).unwrap()["tag_name"]
                .as_str()
                .unwrap(),
            "v1.0.431"
        );

        // compare_versions_simple 必须能吃带 "v" 前缀的 tag
        // （回归：修前 v1.0.430 vs v1.0.431 会返回 false，因为 "v1" 被丢弃）
        assert!(compare_versions_simple("v1.0.431", "v1.0.430"));
        assert!(!compare_versions_simple("v1.0.430", "v1.0.431"));
        assert!(compare_versions_simple("1.0.431", "1.0.430"));

        // 占位 tag 跳过；空列表
        let with_placeholder: Vec<serde_json::Value> = vec![
            serde_json::json!({"tag_name": "latest"}),
            serde_json::json!({"tag_name": "v1.0.432"}),
        ];
        assert_eq!(
            pick_latest_release(&with_placeholder).unwrap()["tag_name"]
                .as_str()
                .unwrap(),
            "v1.0.432"
        );
        assert!(pick_latest_release(&[]).is_none());
    }

    #[test]
    fn test_update_checker_new() {
        let checker = UpdateChecker::new("1.0.0");
        assert_eq!(checker.current_version, "1.0.0");
        assert!(!checker.auto_download);
        assert!(!checker.auto_install);
    }

    #[test]
    fn test_update_checker_with_auto_download() {
        let checker = UpdateChecker::new("1.0.0").with_auto_download(true);
        assert!(checker.auto_download);
    }

    #[test]
    fn test_update_checker_with_auto_install() {
        let checker = UpdateChecker::new("1.0.0").with_auto_install(true);
        assert!(checker.auto_install);
    }

    #[test]
    fn test_update_checker_with_interval() {
        let checker = UpdateChecker::new("1.0.0").with_interval(3600);
        assert_eq!(checker.check_interval_secs, 3600);
    }

    #[test]
    fn test_update_checker_on_update_callback() {
        let checker = UpdateChecker::new("1.0.0").on_update(|_release| {
            // 回调被调用
        });
        assert!(checker.on_update_available.is_some());
    }

    #[test]
    fn test_download_progress() {
        let progress = DownloadProgress {
            total_bytes: 1000,
            downloaded_bytes: 500,
            percentage: 50.0,
            speed_bytes_per_sec: 1024.0,
        };

        assert_eq!(progress.total_bytes, 1000);
        assert_eq!(progress.downloaded_bytes, 500);
        assert_eq!(progress.percentage, 50.0);
        assert_eq!(progress.speed_bytes_per_sec, 1024.0);
    }

    #[test]
    fn test_is_newer_version_edge_cases() {
        // 主版本号跃升
        assert!(is_newer_version("2.0.0", "1.99.99"));
        assert!(is_newer_version("10.0.0", "9.9.9"));

        // 次版本号比较
        assert!(is_newer_version("1.10.0", "1.9.0"));
        assert!(is_newer_version("1.2.0", "1.1.99"));

        // 补丁版本比较
        assert!(is_newer_version("1.0.10", "1.0.9"));
        assert!(is_newer_version("1.0.100", "1.0.99"));
    }

    #[test]
    fn test_parse_semver_major_only() {
        assert_eq!(parse_semver("3"), Some((3, 0, 0, None)));
        assert_eq!(parse_semver("v2"), Some((2, 0, 0, None)));
    }
}
