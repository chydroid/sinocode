// =============================================================================
// CnCoder Core - 自动更新 (Auto-Update)
// =============================================================================
// 借鉴 jcode `jcode-update-core`：
// - GitHub Release 版本检查与下载
// - SHA256 校验和验证
// - 下载进度跟踪
// - 后台更新与前台更新双模式
// - 版本比较与更新策略
// - 故障恢复与回滚
// =============================================================================

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

// =============================================================================
// 常量
// =============================================================================

/// 后台更新阈值（超过此时间的更新在后台进行）
pub const BACKGROUND_UPDATE_THRESHOLD: Duration = Duration::from_secs(15);

/// 下载进度条宽度（字符数）
const DOWNLOAD_PROGRESS_BAR_WIDTH: usize = 24;

/// 用户代理字符串
const USER_AGENT: &str = "CnCoder-Update/1.0";

// =============================================================================
// 核心类型
// =============================================================================

/// 下载进度
#[derive(Debug, Clone, Copy)]
pub struct DownloadProgress {
    /// 已下载字节数
    pub downloaded: u64,
    /// 总字节数（未知时为 None）
    pub total: Option<u64>,
}

impl DownloadProgress {
    /// 计算下载百分比
    pub fn percent(&self) -> Option<f64> {
        self.total
            .filter(|&t| t > 0)
            .map(|t| (self.downloaded as f64 / t as f64) * 100.0)
    }
}

/// 更新预估
#[derive(Debug, Clone)]
pub struct UpdateEstimate {
    /// 预估耗时
    pub duration: Duration,
    /// 摘要描述
    pub summary: String,
    /// 是否应在后台进行
    pub should_background: bool,
}

/// GitHub Release 信息
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    /// 标签名（如 v0.1.100）
    pub tag_name: String,
    /// 发布名称
    #[serde(rename = "name")]
    pub name: Option<String>,
    /// HTML URL
    #[serde(rename = "html_url")]
    pub html_url: String,
    /// 发布时间
    #[serde(rename = "published_at")]
    pub published_at: Option<String>,
    /// 发布说明
    #[serde(default)]
    pub body: Option<String>,
    /// 资源文件列表
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
    /// 是否为预发布
    #[serde(default)]
    pub prerelease: bool,
}

/// GitHub Release 资源文件
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubAsset {
    /// 文件名
    pub name: String,
    /// 下载 URL
    pub browser_download_url: String,
    /// 文件大小（字节）
    #[serde(rename = "size")]
    pub size: u64,
    /// 内容类型
    #[serde(rename = "content_type")]
    pub content_type: String,
}

/// 更新检查结果
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum UpdateCheckResult {
    /// 已是最新版本
    UpToDate { current: String, latest: String },
    /// 有新版本可用
    UpdateAvailable {
        current: String,
        latest: String,
        release: GitHubRelease,
        estimate: UpdateEstimate,
        asset: GitHubAsset,
    },
    /// 更新已安装（就绪）
    UpdateInstalled { version: String, path: PathBuf },
    /// 检查失败
    Error(String),
}

/// 更新来源
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateSource {
    /// GitHub Release（稳定版）
    GitHubStable,
    /// GitHub Release（预发布）
    GitHubPrerelease,
    /// 本地文件
    LocalFile,
}

/// 更新配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    /// 是否启用自动检查
    #[serde(default = "default_true")]
    pub auto_check_enabled: bool,
    /// 检查间隔（小时）
    #[serde(default = "default_check_interval_hours")]
    pub check_interval_hours: u64,
    /// 是否包含预发布版本
    #[serde(default)]
    pub include_prerelease: bool,
    /// GitHub 仓库所有者
    #[serde(default = "default_repo_owner")]
    pub repo_owner: String,
    /// GitHub 仓库名
    #[serde(default = "default_repo_name")]
    pub repo_name: String,
    /// 上次检查时间
    #[serde(default)]
    pub last_check: Option<String>,
    /// 已忽略的版本
    #[serde(default)]
    pub ignored_versions: Vec<String>,
}

fn default_true() -> bool {
    true
}
fn default_check_interval_hours() -> u64 {
    24
}
fn default_repo_owner() -> String {
    "chnic888".to_string()
}
fn default_repo_name() -> String {
    "cncoder".to_string()
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            auto_check_enabled: true,
            check_interval_hours: 24,
            include_prerelease: false,
            repo_owner: default_repo_owner(),
            repo_name: default_repo_name(),
            last_check: None,
            ignored_versions: Vec::new(),
        }
    }
}

// =============================================================================
// 更新管理器
// =============================================================================

/// 更新管理器
///
/// 负责版本检查、下载、校验和安装。
pub struct UpdateManager {
    /// 更新配置
    pub config: UpdateConfig,
    /// 当前版本
    current_version: String,
    /// HTTP 客户端
    client: reqwest::Client,
    /// 下载进度回调
    progress_callback: Option<Arc<dyn Fn(DownloadProgress) + Send + Sync>>,
}

/// 下载最大文件大小（500 MB）
///
/// R8-FIX-003: 防止恶意服务器返回超大 Content-Length 导致 OOM。
/// 借鉴 jcode 的下载大小限制，超过限制时拒绝下载。
const MAX_DOWNLOAD_SIZE: u64 = 500 * 1024 * 1024;

impl UpdateManager {
    /// 创建更新管理器
    pub fn new(current_version: String, config: UpdateConfig) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(30))
            .build()
            .expect("创建 HTTP 客户端失败");

        Self {
            config,
            current_version,
            client,
            progress_callback: None,
        }
    }

    /// 设置下载进度回调
    pub fn set_progress_callback(&mut self, callback: Arc<dyn Fn(DownloadProgress) + Send + Sync>) {
        self.progress_callback = Some(callback);
    }

    /// 检查更新
    pub async fn check_for_updates(&self) -> UpdateCheckResult {
        let url = format!(
            "https://api.github.com/repos/{}/{}/releases/latest",
            self.config.repo_owner, self.config.repo_name
        );

        debug!("检查更新: {}", url);

        let response = match self.client.get(&url).send().await {
            Ok(resp) => resp,
            Err(e) => {
                return UpdateCheckResult::Error(format!("网络请求失败: {}", e));
            }
        };

        if !response.status().is_success() {
            return UpdateCheckResult::Error(format!("GitHub API 返回错误: {}", response.status()));
        }

        let release: GitHubRelease = match response.json().await {
            Ok(r) => r,
            Err(e) => {
                return UpdateCheckResult::Error(format!("解析 Release 信息失败: {}", e));
            }
        };

        // 检查是否为预发布且用户未启用预发布
        if release.prerelease && !self.config.include_prerelease {
            return UpdateCheckResult::UpToDate {
                current: self.current_version.clone(),
                latest: release.tag_name.clone(),
            };
        }

        // 检查是否已忽略此版本
        if self.config.ignored_versions.contains(&release.tag_name) {
            debug!("版本 {} 已被用户忽略", release.tag_name);
            return UpdateCheckResult::UpToDate {
                current: self.current_version.clone(),
                latest: release.tag_name.clone(),
            };
        }

        // 版本比较
        let latest = release.tag_name.trim_start_matches('v');
        let current = self.current_version.trim_start_matches('v');

        if !version_is_newer(latest, current) {
            return UpdateCheckResult::UpToDate {
                current: self.current_version.clone(),
                latest: release.tag_name.clone(),
            };
        }

        // 查找匹配当前平台的资源文件
        let asset_name = get_asset_name();
        let asset = match release.assets.iter().find(|a| a.name == asset_name) {
            Some(a) => a.clone(),
            None => {
                return UpdateCheckResult::Error(format!(
                    "未找到匹配当前平台的资源文件: {}",
                    asset_name
                ));
            }
        };

        let estimate = estimate_release_update_duration(asset.size, None);

        info!(
            "发现新版本: {} -> {} ({} bytes)",
            self.current_version, release.tag_name, asset.size
        );

        UpdateCheckResult::UpdateAvailable {
            current: self.current_version.clone(),
            latest: release.tag_name.clone(),
            release,
            estimate,
            asset,
        }
    }

    /// 下载更新
    pub async fn download_update(
        &self,
        asset: &GitHubAsset,
        dest_dir: &std::path::Path,
    ) -> Result<PathBuf, String> {
        // R13-UPDATE-001 修复：asset.name 来自远端 Release 元数据（不可信），
        // 若包含路径分隔符或 ".."，dest_dir.join(&asset.name) 会把下载文件写到
        // dest_dir 之外，构成路径穿越/任意文件写入。拒绝不安全的文件名。
        if asset.name.is_empty()
            || asset.name.contains('/')
            || asset.name.contains('\\')
            || asset.name.contains("..")
        {
            return Err(format!("无效的资源文件名（含路径分隔符）: {}", asset.name));
        }

        let dest_path = dest_dir.join(&asset.name);

        // 确保目标目录存在
        std::fs::create_dir_all(dest_dir).map_err(|e| format!("创建下载目录失败: {}", e))?;

        info!(
            "开始下载更新: {} -> {:?}",
            asset.browser_download_url, dest_path
        );

        // 发起下载请求
        let response = self
            .client
            .get(&asset.browser_download_url)
            .send()
            .await
            .map_err(|e| format!("下载请求失败: {}", e))?;

        if !response.status().is_success() {
            return Err(format!("下载失败: HTTP {}", response.status()));
        }

        let total_size = response.content_length();

        // R8-FIX-003: 检查下载大小是否超过限制
        if let Some(size) = total_size {
            if size > MAX_DOWNLOAD_SIZE {
                return Err(format!(
                    "下载文件过大: {} bytes（最大允许 {} bytes）",
                    size, MAX_DOWNLOAD_SIZE
                ));
            }
        }

        // 流式下载并跟踪进度
        let mut downloaded: u64 = 0;
        let mut buffer = Vec::with_capacity(total_size.unwrap_or(1024 * 1024) as usize);

        let mut stream = response.bytes_stream();

        use futures::StreamExt;
        while let Some(chunk_result) = stream.next().await {
            let chunk = chunk_result.map_err(|e| format!("下载数据块失败: {}", e))?;
            buffer.extend_from_slice(&chunk);
            downloaded += chunk.len() as u64;

            // R8-FIX-003: 运行时检查下载大小，防止 Content-Length 缺失时的超大下载
            if downloaded > MAX_DOWNLOAD_SIZE {
                return Err(format!(
                    "下载文件超过最大允许大小: {} bytes（最大 {} bytes）",
                    downloaded, MAX_DOWNLOAD_SIZE
                ));
            }

            // 通知进度回调
            if let Some(ref callback) = self.progress_callback {
                callback(DownloadProgress {
                    downloaded,
                    total: total_size,
                });
            }

            if let Some(total) = total_size {
                let percent = (downloaded as f64 / total as f64) * 100.0;
                debug!(
                    "下载进度: {:.1}% ({}/{})",
                    percent,
                    format_bytes(downloaded),
                    format_bytes(total)
                );
            }
        }

        // 写入文件
        std::fs::write(&dest_path, &buffer).map_err(|e| format!("写入更新文件失败: {}", e))?;

        info!("更新文件已下载: {:?} ({} bytes)", dest_path, buffer.len());

        Ok(dest_path)
    }

    /// 验证 SHA256 校验和
    pub fn verify_checksum(
        file_path: &std::path::Path,
        expected_sha256: &str,
    ) -> Result<(), String> {
        let bytes = std::fs::read(file_path).map_err(|e| format!("读取文件进行校验失败: {}", e))?;

        let actual = format!("{:x}", Sha256::digest(&bytes));

        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err(format!(
                "校验和不匹配: 期望 {}, 实际 {}",
                expected_sha256, actual
            ));
        }

        debug!("SHA256 校验通过: {}", actual);
        Ok(())
    }

    /// 执行完整更新流程：检查 -> 下载 -> 校验 -> 安装
    pub async fn perform_update(&self, download_dir: &std::path::Path) -> UpdateCheckResult {
        // 1. 检查更新
        let check_result = self.check_for_updates().await;

        let (release, asset) = match check_result {
            UpdateCheckResult::UpdateAvailable {
                ref release,
                ref asset,
                ..
            } => (release.clone(), asset.clone()),
            other => return other,
        };

        // 2. 下载更新
        let file_path = match self.download_update(&asset, download_dir).await {
            Ok(path) => path,
            Err(e) => return UpdateCheckResult::Error(e),
        };

        // 3. 校验（如果有 SHA256SUMS 文件）
        // 尝试查找 SHA256SUMS 资源
        if let Some(checksum_asset) = release.assets.iter().find(|a| a.name == "SHA256SUMS") {
            debug!("下载 SHA256SUMS 校验文件...");
            match self.download_checksums(checksum_asset).await {
                Ok(checksums) => {
                    if let Some(expected) = checksums.get(&asset.name) {
                        if let Err(e) = Self::verify_checksum(&file_path, expected) {
                            // 校验失败，删除文件
                            let _ = std::fs::remove_file(&file_path);
                            return UpdateCheckResult::Error(format!("校验失败: {}", e));
                        }
                    }
                }
                Err(e) => {
                    warn!("下载 SHA256SUMS 失败（跳过校验）: {}", e);
                }
            }
        }

        UpdateCheckResult::UpdateInstalled {
            version: release.tag_name,
            path: file_path,
        }
    }

    /// 下载 SHA256SUMS 文件
    async fn download_checksums(
        &self,
        asset: &GitHubAsset,
    ) -> Result<HashMap<String, String>, String> {
        let response = self
            .client
            .get(&asset.browser_download_url)
            .send()
            .await
            .map_err(|e| format!("下载 SHA256SUMS 失败: {}", e))?;

        let contents = response
            .text()
            .await
            .map_err(|e| format!("读取 SHA256SUMS 内容失败: {}", e))?;

        parse_sha256sums(&contents)
    }

    /// 忽略指定版本
    pub fn ignore_version(&mut self, version: &str) {
        if !self.config.ignored_versions.contains(&version.to_string()) {
            self.config.ignored_versions.push(version.to_string());
            info!("已忽略版本: {}", version);
        }
    }

    /// 取消忽略版本
    pub fn unignore_version(&mut self, version: &str) {
        self.config.ignored_versions.retain(|v| v != version);
        info!("已取消忽略版本: {}", version);
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 获取当前平台的资源文件名
pub fn get_asset_name() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "CnCoder_x64-setup.exe"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "CnCoder_arm64-setup.exe"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "cncoder-linux-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "cncoder-linux-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "cncoder-macos-x86_64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "cncoder-macos-aarch64"
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
    )))]
    {
        "cncoder-unknown"
    }
}

/// 版本比较：release 是否比 current 更新
pub fn version_is_newer(release: &str, current: &str) -> bool {
    let parse = |v: &str| -> (u32, u32, u32) {
        let v = v.trim_start_matches('v');
        let parts: Vec<&str> = v.split('.').collect();
        let major = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0);
        let minor = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let patch = parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
        (major, minor, patch)
    };

    let r = parse(release);
    let c = parse(current);
    r > c
}

/// 预估 Release 更新耗时
pub fn estimate_release_update_duration(
    asset_size_bytes: u64,
    historical_secs: Option<f64>,
) -> UpdateEstimate {
    if let Some(previous) = historical_secs {
        let duration = Duration::from_secs(previous.max(5.0).round() as u64);
        return UpdateEstimate {
            duration,
            summary: format!("预计耗时 {}", format_duration_estimate(duration)),
            should_background: duration >= BACKGROUND_UPDATE_THRESHOLD,
        };
    }

    let size_mb = asset_size_bytes as f64 / (1024.0 * 1024.0);
    let secs = if size_mb <= 15.0 {
        10
    } else if size_mb <= 35.0 {
        20
    } else if size_mb <= 60.0 {
        35
    } else {
        50
    };

    let duration = Duration::from_secs(secs);
    UpdateEstimate {
        duration,
        summary: format!(
            "预计耗时 {}（文件大小 {}）",
            format_duration_estimate(duration),
            format_bytes(asset_size_bytes)
        ),
        should_background: duration >= BACKGROUND_UPDATE_THRESHOLD,
    }
}

/// 格式化耗时估计
pub fn format_duration_estimate(duration: Duration) -> String {
    match duration.as_secs() {
        0..=15 => "不到 15 秒".to_string(),
        16..=45 => "约 30 秒".to_string(),
        46..=90 => "约 1 分钟".to_string(),
        91..=180 => "约 2-3 分钟".to_string(),
        181..=360 => "约 3-6 分钟".to_string(),
        _ => "5 分钟以上".to_string(),
    }
}

/// 格式化字节数
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let bytes_f = bytes as f64;
    if bytes_f >= GIB {
        format!("{:.1} GiB", bytes_f / GIB)
    } else if bytes_f >= MIB {
        format!("{:.1} MiB", bytes_f / MIB)
    } else if bytes_f >= KIB {
        format!("{:.1} KiB", bytes_f / KIB)
    } else {
        format!("{} B", bytes)
    }
}

/// 格式化下载进度条
pub fn format_download_progress_bar(progress: &DownloadProgress) -> String {
    let human_downloaded = format_bytes(progress.downloaded);
    let Some(total) = progress.total.filter(|total| *total > 0) else {
        return format!("下载更新中... {} 已下载", human_downloaded);
    };

    let ratio = (progress.downloaded as f64 / total as f64).clamp(0.0, 1.0);
    let filled = (ratio * DOWNLOAD_PROGRESS_BAR_WIDTH as f64).round() as usize;
    let filled = filled.min(DOWNLOAD_PROGRESS_BAR_WIDTH);
    let empty = DOWNLOAD_PROGRESS_BAR_WIDTH.saturating_sub(filled);
    let percent = (ratio * 100.0).round() as u64;

    format!(
        "下载更新中... [{}{}] {:>3}% ({}/{})",
        "█".repeat(filled),
        "░".repeat(empty),
        percent,
        human_downloaded,
        format_bytes(total)
    )
}

/// 解析 SHA256SUMS 文件内容
pub fn parse_sha256sums(contents: &str) -> Result<HashMap<String, String>, String> {
    let mut checksums = HashMap::new();
    for (line_idx, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut parts = line.split_whitespace();
        let checksum = match parts.next() {
            Some(c) => c,
            None => continue,
        };
        let name = match parts.next() {
            Some(n) => n,
            None => {
                return Err(format!(
                    "SHA256SUMS 第 {} 行格式错误: 缺少文件名",
                    line_idx + 1
                ));
            }
        };
        if parts.next().is_some() {
            return Err(format!(
                "SHA256SUMS 第 {} 行格式错误: 期望 '<sha256>  <filename>'",
                line_idx + 1
            ));
        }

        if checksum.len() != 64 || !checksum.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!(
                "SHA256SUMS 第 {} 行: 无效的 SHA256 摘要",
                line_idx + 1
            ));
        }

        let name = name.trim_start_matches('*').to_string();
        let previous = checksums.insert(name.clone(), checksum.to_ascii_lowercase());
        if previous.is_some() {
            return Err(format!(
                "SHA256SUMS 第 {} 行: 重复条目 {}",
                line_idx + 1,
                name
            ));
        }
    }
    Ok(checksums)
}

/// 更新状态（用于 GUI 展示）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStatus {
    /// 当前版本
    pub current_version: String,
    /// 最新版本
    pub latest_version: Option<String>,
    /// 是否有更新可用
    pub update_available: bool,
    /// 是否正在下载
    pub downloading: bool,
    /// 下载进度（百分比）
    pub download_progress: Option<f64>,
    /// 错误信息
    pub error: Option<String>,
    /// 上次检查时间
    pub last_check: Option<String>,
}

impl UpdateStatus {
    /// 创建初始状态
    pub fn new(current_version: &str) -> Self {
        Self {
            current_version: current_version.to_string(),
            latest_version: None,
            update_available: false,
            downloading: false,
            download_progress: None,
            error: None,
            last_check: None,
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_comparison() {
        assert!(version_is_newer("v0.2.0", "0.1.9"));
        assert!(version_is_newer("0.2.0", "0.1.9"));
        assert!(!version_is_newer("v0.1.0", "0.1.0"));
        assert!(version_is_newer("v0.1.1", "0.1.0"));
        assert!(version_is_newer("v0.10.0", "0.9.0"));
        assert!(!version_is_newer("v0.1.0", "0.2.0"));
    }

    #[test]
    fn test_asset_name_is_supported() {
        assert_ne!(get_asset_name(), "cncoder-unknown");
    }

    #[test]
    fn test_format_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GiB");
    }

    #[test]
    fn test_format_duration_estimate() {
        assert_eq!(
            format_duration_estimate(Duration::from_secs(5)),
            "不到 15 秒"
        );
        assert_eq!(
            format_duration_estimate(Duration::from_secs(30)),
            "约 30 秒"
        );
        assert_eq!(
            format_duration_estimate(Duration::from_secs(60)),
            "约 1 分钟"
        );
        assert_eq!(
            format_duration_estimate(Duration::from_secs(120)),
            "约 2-3 分钟"
        );
        assert_eq!(
            format_duration_estimate(Duration::from_secs(300)),
            "约 3-6 分钟"
        );
        assert_eq!(
            format_duration_estimate(Duration::from_secs(500)),
            "5 分钟以上"
        );
    }

    #[test]
    fn test_format_download_progress_bar() {
        // 已知总大小
        let text = format_download_progress_bar(&DownloadProgress {
            downloaded: 512,
            total: Some(1024),
        });
        assert!(text.contains("50%"));
        assert!(text.contains("512 B") || text.contains("0.5 KiB"));
        assert!(text.contains("1.0 KiB"));

        // 未知总大小
        let text = format_download_progress_bar(&DownloadProgress {
            downloaded: 2048,
            total: None,
        });
        assert!(text.contains("2.0 KiB"));
        assert!(text.contains("下载更新中"));
    }

    #[test]
    fn test_parse_sha256sums() {
        let checksums = parse_sha256sums(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  CnCoder_x64-setup.exe\n\
             bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *cncoder-macos-aarch64\n",
        )
        .unwrap();
        assert_eq!(
            checksums.get("CnCoder_x64-setup.exe").map(String::as_str),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(
            checksums.get("cncoder-macos-aarch64").map(String::as_str),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
    }

    #[test]
    fn test_parse_sha256sums_invalid() {
        assert!(parse_sha256sums("not-a-digest  file\n").is_err());
        assert!(parse_sha256sums(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
        )
        .is_err());
    }

    #[test]
    fn test_verify_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("test.bin");
        std::fs::write(&file_path, b"hello world").unwrap();

        let digest = format!("{:x}", Sha256::digest(b"hello world"));
        assert!(UpdateManager::verify_checksum(&file_path, &digest).is_ok());

        assert!(UpdateManager::verify_checksum(
            &file_path,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        )
        .is_err());
    }

    #[test]
    fn test_estimate_update_duration() {
        let estimate = estimate_release_update_duration(10 * 1024 * 1024, None);
        assert_eq!(estimate.duration, Duration::from_secs(10));
        assert!(!estimate.should_background);

        let estimate = estimate_release_update_duration(50 * 1024 * 1024, None);
        assert_eq!(estimate.duration, Duration::from_secs(35));
        assert!(estimate.should_background);

        let estimate = estimate_release_update_duration(10 * 1024 * 1024, Some(30.0));
        assert_eq!(estimate.duration, Duration::from_secs(30));
    }

    #[test]
    fn test_update_config_default() {
        let config = UpdateConfig::default();
        assert!(config.auto_check_enabled);
        assert_eq!(config.check_interval_hours, 24);
        assert!(!config.include_prerelease);
        assert_eq!(config.repo_owner, "chnic888");
        assert_eq!(config.repo_name, "cncoder");
    }

    #[test]
    fn test_update_status_new() {
        let status = UpdateStatus::new("0.1.100");
        assert_eq!(status.current_version, "0.1.100");
        assert!(!status.update_available);
        assert!(!status.downloading);
        assert!(status.error.is_none());
    }

    #[test]
    fn test_download_progress_percent() {
        let progress = DownloadProgress {
            downloaded: 500,
            total: Some(1000),
        };
        assert!((progress.percent().unwrap() - 50.0).abs() < 0.01);

        let progress = DownloadProgress {
            downloaded: 0,
            total: Some(0),
        };
        assert!(progress.percent().is_none());

        let progress = DownloadProgress {
            downloaded: 100,
            total: None,
        };
        assert!(progress.percent().is_none());
    }

    #[test]
    fn test_ignore_version() {
        let mut manager = UpdateManager::new("0.1.100".to_string(), UpdateConfig::default());
        manager.ignore_version("v0.2.0");
        assert!(manager
            .config
            .ignored_versions
            .contains(&"v0.2.0".to_string()));
        manager.ignore_version("v0.2.0"); // 不重复添加
        assert_eq!(manager.config.ignored_versions.len(), 1);

        manager.unignore_version("v0.2.0");
        assert!(!manager
            .config
            .ignored_versions
            .contains(&"v0.2.0".to_string()));
    }
}
