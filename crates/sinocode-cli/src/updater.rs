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
    /// 随行的 `SHA256SUMS.txt` 清单文本（匿名兜底路径置 `Some`，U2）
    ///
    /// 匿名兜底的资产清单是从清单行反推的，而 `SHA256SUMS.txt` **不含自身行**
    /// （publish.ps1 / release.yml 的生成口径），`find_sha256_asset` 恒返回
    /// `None` → 校验被静默跳过。兜底路径把已下载的清单文本随行携带，
    /// staging 优先用它按行取哈希，不再二次下载。
    #[serde(default)]
    pub sha256sums: Option<String>,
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
        let include_prerelease = self.config.include_prerelease;

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
            // 首次立即触发
            interval.tick().await;

            loop {
                interval.tick().await;

                tracing::debug!("后台更新检查: 当前版本 {}", current_version);

                match check_for_updates(&current_version, include_prerelease).await {
                    Ok(Some(release)) => {
                        tracing::info!("发现新版本: {} -> {}", current_version, release.version);

                        if let Some(ref cb) = on_update_available {
                            cb(release.clone());
                        }

                        if auto_download {
                            // staging 体系：落 exe 同目录 pending，重启时应用
                            match stage_pending_update(&release).await {
                                Ok(v) => {
                                    tracing::info!("自动更新 v{v} 已暂存，重启应用");
                                }
                                Err(e) => {
                                    tracing::error!("自动下载更新失败: {}", e);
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
        let result =
            check_for_updates(&self.current_version, self.config.include_prerelease).await?;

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
                    // 预发布版本比较：先比标签等级（rc > beta > alpha），
                    // 再比数字后缀（rc10 > rc2），最后按剩余字符串兜底。
                    // 仅按字符串比较会把 rc10 判成比 rc2 旧。
                    let parse_pre = |pre: &str| -> (u32, Option<u64>, String) {
                        let lower = pre.to_lowercase();
                        let (rank, rest): (u32, &str) = if let Some(rest) = lower.strip_prefix("rc")
                        {
                            (3, rest)
                        } else if let Some(rest) = lower.strip_prefix("beta") {
                            (2, rest)
                        } else if let Some(rest) = lower.strip_prefix("alpha") {
                            (1, rest)
                        } else {
                            (0, lower.as_str())
                        };
                        let trimmed = rest.trim_start_matches('.');
                        let digits: String =
                            trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
                        let number = digits.parse::<u64>().ok();
                        (rank, number, trimmed[digits.len()..].to_string())
                    };
                    let (br, bn, bt) = parse_pre(&bp);
                    let (ar, an, at) = parse_pre(&ap);
                    if br != ar {
                        return br > ar;
                    }
                    match (bn, an) {
                        (Some(bn), Some(an)) if bn != an => return bn > an,
                        (Some(_), None) => return true,
                        (None, Some(_)) => return false,
                        _ => {}
                    }
                    bt > at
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

/// GitHub 镜像仓库：代码与 tag 由 Gitee 单向同步，release 由
/// `.github/workflows/release.yml` 在 tag 推送时构建发布。
const GITHUB_OWNER: &str = "chydroid";
const GITHUB_REPO: &str = "sinocode";

/// 当前编译目标 OS/ARCH（收成函数便于跨平台单测与契约 needle 定位）。
fn target_os() -> &'static str {
    std::env::consts::OS
}

fn target_arch() -> &'static str {
    std::env::consts::ARCH
}

/// Gitee `/releases` 单页大小。固定 20 且只取第 1 页时，仓库 release 总数
/// 超过 20 后最新版本落在第 2 页——「检查更新」永远看到最旧的一批
/// （v1.0.453 漏检 v1.0.455 的同款病灶，GUI 侧已修，CLI 侧同步）。
///
/// 分平台过滤后还需要**更多历史**：Windows 连发多版而 macOS 未跟随时，
/// macOS 能装的最新版可能在 20 条之外。因此按页拉全。
const RELEASES_PER_PAGE: usize = 100;
const MAX_RELEASE_PAGES: usize = 5;

/// 构造第 `page` 页的 /releases 请求 URL（拆出便于单测断言参数）。
fn releases_page_url(token: &str, page: usize) -> String {
    if token.is_empty() {
        format!(
            "https://gitee.com/api/v5/repos/{}/{}/releases?per_page={}&page={}",
            GITEE_OWNER, GITEE_REPO, RELEASES_PER_PAGE, page
        )
    } else {
        format!(
            "https://gitee.com/api/v5/repos/{}/{}/releases?access_token={}&per_page={}&page={}",
            GITEE_OWNER, GITEE_REPO, token, RELEASES_PER_PAGE, page
        )
    }
}

/// 拉取全部 release（页满才继续，尾页不满即停）。
async fn fetch_all_releases(
    client: &reqwest::Client,
    token: &str,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let mut all: Vec<serde_json::Value> = Vec::new();
    for page in 1..=MAX_RELEASE_PAGES {
        let resp = client.get(releases_page_url(token, page)).send().await?;
        if !resp.status().is_success() {
            anyhow::bail!("Gitee API returned HTTP {}", resp.status());
        }
        let items: Vec<serde_json::Value> = resp.json().await?;
        let is_full_page = items.len() >= RELEASES_PER_PAGE;
        all.extend(items);
        if !is_full_page {
            break;
        }
    }
    Ok(all)
}

// =============================================================================
// GitHub 源（2026-12-12 用户要求）：先查 Gitee，再查 GitHub；两边都有更新时
// 只取版本号更高的那个。GitHub release 的 JSON 与 Gitee 同构（tag_name /
// html_url / body / assets[{name,browser_download_url,size}]），可直接复用同一套
// 平台过滤与版本比较，不需要第二套解析逻辑。
// =============================================================================

/// GitHub 只读 token：优先 `GITHUB_TOKEN`（GitHub 官方惯例），回退本机约定的
/// `GITHUB_PAT`。两者都是可选：缺省则匿名只读（公开仓库可读，限 60 次/小时）。
/// 这里只用于提升限流额度，**不会**因为拿到 token 就改变发布行为（客户端全程只读）。
fn github_token() -> String {
    pick_github_token(
        std::env::var("GITHUB_TOKEN").ok(),
        std::env::var("GITHUB_PAT").ok(),
    )
}

/// 选择 GitHub 只读 token：**空串视同未设置**。
///
/// CI/容器常注入空的 `GITHUB_TOKEN`；`env::var` 对此返回 `Ok("")`，
/// 旧实现直接收下 → 有效 `GITHUB_PAT` 被忽略、走匿名限流。
fn pick_github_token(token: Option<String>, pat: Option<String>) -> String {
    token
        .filter(|t| !t.trim().is_empty())
        .or_else(|| pat.filter(|p| !p.trim().is_empty()))
        .unwrap_or_default()
}

/// 构造第 `page` 页的 GitHub `/releases` 请求 URL。
fn github_releases_page_url(page: usize) -> String {
    format!(
        "https://api.github.com/repos/{}/{}/releases?per_page={}&page={}",
        GITHUB_OWNER, GITHUB_REPO, RELEASES_PER_PAGE, page
    )
}

/// 拉取 GitHub release 列表（页满才继续，过滤草稿）。
///
/// 公开仓库匿名可读（限流 60 次/小时；本检查 25 分钟一次，远够）。
/// 设置 `GITHUB_TOKEN`（或本机约定的 `GITHUB_PAT`）可提升额度并看到草稿，
/// 因此这里显式过滤 `draft=true` —— 草稿对外不可见，装上去也没有意义。
async fn fetch_github_releases(client: &reqwest::Client) -> anyhow::Result<Vec<serde_json::Value>> {
    let token = github_token();
    let mut all: Vec<serde_json::Value> = Vec::new();
    for page in 1..=MAX_RELEASE_PAGES {
        let mut req = client
            .get(github_releases_page_url(page))
            .header("Accept", "application/vnd.github+json");
        if !token.is_empty() {
            req = req.bearer_auth(&token);
        }
        let resp = req.send().await?;
        if !resp.status().is_success() {
            anyhow::bail!("GitHub API returned HTTP {}", resp.status());
        }
        let items: Vec<serde_json::Value> = resp.json().await?;
        let is_full_page = items.len() >= RELEASES_PER_PAGE;
        all.extend(
            items
                .into_iter()
                .filter(|r| r["draft"].as_bool() != Some(true)),
        );
        if !is_full_page {
            break;
        }
    }
    Ok(all)
}

// =============================================================================
// 匿名兜底：Gitee API 对未认证请求限流（2026-11-18 实测匿名 403
// `Rate Limit Exceeded`，带 token 才 200）。而 `tags.atom` 与 release 附件
// 下载路径（含 SHA256SUMS.txt）匿名可读 —— 两者足以还原「版本 + 附件清单」。
// 没有 GITEE_TOKEN 的用户此前会静默地永远收不到更新提示，这里补上兜底。
// =============================================================================

/// `tags.atom` 地址：匿名可读的版本 tag 列表（XML）。
fn tags_atom_url() -> String {
    format!("https://gitee.com/{}/{}/tags.atom", GITEE_OWNER, GITEE_REPO)
}

/// 从 atom XML 中解析 `vX.Y.Z` 形式的 tag，按版本**降序**去重返回。
///
/// atom 里的 `<title>` 既有 feed 标题（"Releases&Tags from ..."）也有条目
/// 版本号；只认以 `v` 开头且纯数字点号构成的。不依赖 feed 顺序（与 API
/// 列表一样可能乱序），自行排序。
///
/// 注意：`<entry>` 与 `<title>` 可能在同一行（`<entry><title>v1.0.590</title>`），
/// 不能要求整行以 `<title>` 开头——按标签片段提取。
fn parse_versions_from_atom(xml: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for piece in xml.split("<title>").skip(1) {
        let Some(end) = piece.find("</title>") else {
            continue;
        };
        let inner = piece[..end].trim();
        let numeric = inner.trim_start_matches('v');
        if !inner.starts_with('v')
            || numeric.split('.').count() < 2
            || !numeric.chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            continue;
        }
        tags.push(inner.to_string());
    }
    tags.sort_by(|a, b| {
        if compare_versions_simple(a, b) {
            std::cmp::Ordering::Less // a 更新 → 排前面
        } else if compare_versions_simple(b, a) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    tags.dedup();
    tags
}

/// 把 SHA256SUMS.txt 的每一行转成 AssetInfo（下载 URL 按 Gitee 附件路径约定拼接）。
///
/// 清单行形如 `<hash>  <文件名>`；文件名可能带 `*` 前缀或相对路径。
/// size 未知记 0（staging 已能处理 size=0：不做缓存复用，直接全量下载）。
fn assets_from_sums(tag: &str, sums: &str) -> Vec<AssetInfo> {
    sums.lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let (_hash, name) = (it.next()?, it.next()?);
            let name = name.trim_start_matches('*');
            let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
            if name.is_empty() {
                return None;
            }
            Some(AssetInfo {
                name: name.to_string(),
                browser_download_url: format!(
                    "https://gitee.com/{}/{}/releases/download/{}/{}",
                    GITEE_OWNER, GITEE_REPO, tag, name
                ),
                size: 0,
            })
        })
        .collect()
}

/// 从 SHA256SUMS.txt 文本构造 release 资产清单（供匿名兜底使用）。
///
/// 这里不复用 `assets_of`（它读 JSON），而是直接从清单行拼装 —— 兜底路径
/// 拿不到 API 的 assets 数组，只能靠清单反推文件名与下载 URL。
fn release_from_sums(tag: &str, sums: &str) -> ReleaseInfo {
    ReleaseInfo {
        version: tag.trim_start_matches('v').to_string(),
        tag: tag.to_string(),
        url: format!(
            "https://gitee.com/{}/{}/releases/tag/{}",
            GITEE_OWNER, GITEE_REPO, tag
        ),
        notes: String::new(),
        sha256sums: Some(sums.to_string()),
        assets: assets_from_sums(tag, sums),
    }
}

/// 匿名兜底路径：`tags.atom` 取候选版本 → 逐个拉 `SHA256SUMS.txt`（匿名 302→200）
/// 还原附件清单 → 平台/形态过滤后返回最高可安装版本。
///
/// 只尝试比当前版本新的 tag，最多 [`ANON_FALLBACK_MAX_TAGS`] 个：每次 check 最多
/// 多发几个 ~200 字节的清单请求；正常路径（API 可用）不会走到这里。
async fn check_for_updates_via_atom(
    client: &reqwest::Client,
    current_version: &str,
) -> anyhow::Result<Option<ReleaseInfo>> {
    let resp = client.get(tags_atom_url()).send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("tags.atom returned HTTP {}", resp.status());
    }
    let xml = resp.text().await?;
    let candidates: Vec<String> = parse_versions_from_atom(&xml)
        .into_iter()
        .filter(|tag| compare_versions_simple(tag, current_version))
        .take(ANON_FALLBACK_MAX_TAGS)
        .collect();

    for tag in candidates {
        let sums_url = format!(
            "https://gitee.com/{}/{}/releases/download/{}/SHA256SUMS.txt",
            GITEE_OWNER, GITEE_REPO, tag
        );
        let sums = match client.get(&sums_url).send().await {
            Ok(r) if r.status().is_success() => match r.text().await {
                Ok(t) => t,
                Err(_) => continue,
            },
            // 该 tag 没有 release 附件（只有 tag）→ 继续看下一个版本
            _ => continue,
        };
        let info = release_from_sums(&tag, &sums);
        if find_platform_asset_for(&info, target_os(), target_arch()).is_ok() {
            return Ok(Some(info));
        }
    }
    Ok(None)
}

/// 匿名兜底最多尝试的候选版本数（均为比当前版本新的 tag，降序）。
const ANON_FALLBACK_MAX_TAGS: usize = 10;

/// 更新源：**Gitee 优先，GitHub 兜底**（2026-12-12 用户要求）。
///
/// 历史：此处曾指向 `api.github.com/repos/sinocode-community/sinocode/releases/latest`，
/// 该仓库 `releases/latest` 恒返回 404，而本函数遇到非 2xx 直接 `Ok(None)`（静默）
/// → CLI 的 `--check-update` / `--auto-update` 从未真正工作过。现在 GitHub 源指向
/// 真实镜像 `chydroid/sinocode`（代码与 tag 由 Gitee 单向同步，release 由 CI 发布）。
///
/// **两源合并**：Gitee 与 GitHub 的 release 列表都取回后合并，再按版本号取最高者。
/// 任一源失败不影响另一源；两源都没有更高版本才判定「无更新」。
///
/// **平台/形态感知**：只在「带本平台可安装 CLI 便携包」的 release 里选最高
/// 版本。Windows 连发新版而 macOS 还没跟上是常态；只看版本号会把装不上的
/// 版本提示给 macOS，直到安装阶段才报错。CLI 便携包与 GUI 安装器
/// （setup.exe / dmg / AppImage）互不通用，这里只认前者。
pub async fn check_for_updates(
    current_version: &str,
    include_prerelease: bool,
) -> anyhow::Result<Option<ReleaseInfo>> {
    // access_token 可选；不加时 Gitee API 会限流（匿名 403 Rate Limit Exceeded，
    // 2026-11-18 实测），此时走 tags.atom 匿名兜底。
    let token = std::env::var("GITEE_TOKEN").unwrap_or_default();
    let client = reqwest::Client::builder()
        .user_agent("sinocode")
        .timeout(std::time::Duration::from_secs(30))
        .build()?;

    let mut releases: Vec<serde_json::Value> = Vec::new();
    // 「本源完成过一次成功查询」：区别「查过且无更新」与「根本没查成」（U7）。
    let mut gitee_ok = false;

    match fetch_all_releases(&client, &token).await {
        Ok(v) => {
            gitee_ok = true;
            releases.extend(v);
        }
        Err(e) => {
            // API 不可用（匿名限流 / 网络故障）：改走 tags.atom + SHA256SUMS 兜底。
            // 旧实现这里直接 Ok(None) → 没有 GITEE_TOKEN 的用户**永远**收不到
            // 更新提示（2026-11-18 用户实测：1.0.583 的 TUI 一直不提示）。
            tracing::debug!("更新检查: Gitee API 不可用（{}），尝试 tags.atom 兜底", e);
            match check_for_updates_via_atom(&client, current_version).await {
                Ok(Some(info)) => {
                    tracing::info!("更新检查: API 限流，已通过 tags.atom 兜底发现新版本");
                    // 兜底结果已是「Gitee 侧最高可安装版本」，仍与 GitHub 比较后取更高者。
                    gitee_ok = true;
                    releases.push(release_info_to_value(&info));
                }
                Ok(None) => {
                    // atom 可达且确实没有更新 → 这也是一次「完成」的 Gitee 查询
                    gitee_ok = true;
                }
                Err(fallback_err) => {
                    tracing::debug!("更新检查: 匿名兜底也失败: {}", fallback_err);
                }
            }
        }
    }

    // GitHub 源：Gitee 已发现更新时也照查，因为 GitHub 可能已发布更高版本
    // （CI 构建完成即发布，不依赖本机）。失败只记日志，不影响 Gitee 结果。
    let mut github_ok = false;
    match fetch_github_releases(&client).await {
        Ok(v) => {
            github_ok = true;
            releases.extend(v);
        }
        Err(e) => tracing::debug!("更新检查: GitHub 源不可用: {}", e),
    }

    // U7：两个源都没查成 ≠ 「已是最新」。返回 Err 让调用方区分「检查未完成」
    // 与「确认无更新」（`--check-update` 此前谎报「当前已是最新版本」，与 GUI
    // 同场景返回 Err 的口径不一致）。
    if !gitee_ok && !github_ok {
        anyhow::bail!("更新检查未完成：Gitee 与 GitHub 两个更新源均不可用");
    }

    if releases.is_empty() {
        return Ok(None);
    }

    // Gitee /releases 不是按创建时间倒序（实测 v1.0.430 排在 v1.0.431 前面），
    // 因此不取 first()，改为自己挑版本号最高的那个；两源合并后同样适用。
    let Some(release) =
        pick_latest_installable_release(&releases, target_os(), target_arch(), include_prerelease)
    else {
        return Ok(None);
    };

    let latest_version = release["tag_name"]
        .as_str()
        .unwrap_or("")
        .trim_start_matches('v');

    if latest_version.is_empty() {
        return Ok(None);
    }

    if is_newer_version(latest_version, current_version) {
        Ok(Some(ReleaseInfo {
            version: latest_version.to_string(),
            tag: release["tag_name"].as_str().unwrap_or("").to_string(),
            url: release["html_url"].as_str().unwrap_or("").to_string(),
            notes: release["body"].as_str().unwrap_or("").to_string(),
            sha256sums: release["sha256sums"].as_str().map(|s| s.to_string()),
            assets: assets_of(release),
        }))
    } else {
        Ok(None)
    }
}

/// 把匿名兜底得到的 `ReleaseInfo` 还原成 release JSON 形状，便于与 GitHub
/// 结果一起走同一套 `pick_latest_installable_release` 比较。
fn release_info_to_value(info: &ReleaseInfo) -> serde_json::Value {
    serde_json::json!({
        "tag_name": info.tag,
        "html_url": info.url,
        "body": info.notes,
        // U2：随行 sums 文本必须无损过 JSON 往返（check_for_updates 胜出条目
        // 从 Value 重建 ReleaseInfo 时读回），否则兜底路径的校验又会被跳过。
        "sha256sums": info.sha256sums,
        "assets": info.assets.iter().map(|a| serde_json::json!({
            "name": a.name,
            "browser_download_url": a.browser_download_url,
            "size": a.size,
        })).collect::<Vec<_>>(),
    })
}

/// 解析 release JSON 的 assets 列表。
fn assets_of(release: &serde_json::Value) -> Vec<AssetInfo> {
    release["assets"]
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
        .unwrap_or_default()
}

/// 从 release 列表中挑出**版本号最高、且带本平台可安装 CLI 包**的那个。
///
/// Gitee `GET /releases` 返回顺序是「旧版在前、新版在后」，直接取 `first()`
/// 会拿到最旧的 release —— 见 `check_for_updates` 注释。这里不依赖接口排序。
///
/// 关键：**没有本平台可安装附件的 release 直接跳过**（不是报错）。这样
/// v1.0.600 只有 Windows 包时，macOS 用户仍能看到 v1.0.598（如果它有包），
/// 而不是被提示到一个装不上的版本。
fn pick_latest_installable_release<'a>(
    releases: &'a [serde_json::Value],
    os: &str,
    arch: &str,
    include_prerelease: bool,
) -> Option<&'a serde_json::Value> {
    let mut best: Option<&serde_json::Value> = None;
    for r in releases {
        let tag = r["tag_name"].as_str().unwrap_or("");
        // 版本号必须完整可解析（占位 tag "latest"、预发布 tag "v1.0.601-rc.1"）。
        // 预发布再按配置过滤：默认只推正式版，`include_prerelease=true` 才允许 rc。
        let Some((_, _, _, pre)) = parse_semver(tag) else {
            continue;
        };
        if pre.is_some() && !include_prerelease {
            continue;
        }
        // 平台/形态过滤：该 release 必须带本平台可安装的 CLI 便携包
        let info = ReleaseInfo {
            version: tag.trim_start_matches('v').to_string(),
            tag: tag.to_string(),
            url: String::new(),
            notes: String::new(),
            sha256sums: None,
            assets: assets_of(r),
        };
        if find_platform_asset_for(&info, os, arch).is_err() {
            continue;
        }
        // 注意参数顺序：compare_versions_simple(latest, current) 判断前者是否更新，
        // 这里要判断「新 tag 比当前 best 更新」，所以 (tag, best_tag)。
        let is_better = match best {
            None => true,
            // 用 semver 口径比较：`compare_versions_simple` 会把 "1.0.0-rc.5" 的
            // patch 段解析成 "0-rc" 后丢弃，再拿末尾 5 当 patch → 误判为更新。
            Some(b) => is_newer_version(tag, b["tag_name"].as_str().unwrap_or("")),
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

    // 自定义源同样要按平台/形态过滤：没有本平台可安装的 CLI 便携包就不提示
    // （与官方源同一口径；GUI 安装器不能当 CLI 更新包）。
    let info = ReleaseInfo {
        version: latest_version.to_string(),
        tag: release["tag_name"].as_str().unwrap_or("").to_string(),
        url: release["html_url"].as_str().unwrap_or("").to_string(),
        notes: release["body"].as_str().unwrap_or("").to_string(),
        sha256sums: release["sha256sums"].as_str().map(|s| s.to_string()),
        assets: assets_of(&release),
    };
    if find_platform_asset_for(&info, target_os(), target_arch()).is_err() {
        return Ok(None);
    }

    if is_newer_version(latest_version, current_version) {
        Ok(Some(info))
    } else {
        Ok(None)
    }
}

// =============================================================================
// 下载与安装
// =============================================================================

/// `--auto-update` 的安装入口：与 TUI/REPL 周期任务同一套 staging 体系
/// （下载 → SHA256 校验 → 解包到 exe 同目录 pending），下次启动由
/// [`apply_pending_update`] 应用。
///
/// 历史实现走 `install_update` 的 .bat 延迟替换：把**下载产物原样** move 成
/// sinocode.exe——真实发布的 Windows 附件是 zip（staging 体系上线后更是唯一
/// 形态），move 过去的是 zip 字节，重启即「不是有效的 Win32 应用程序」；
/// 且 bat 需要驻留一个等待主进程退出的 cmd（孤儿风险）。该路径已删除。
pub async fn download_and_install(
    release: &ReleaseInfo,
    _current_exe: &Path,
) -> anyhow::Result<()> {
    let version = stage_pending_update(release).await?;
    tracing::info!("更新 v{version} 已暂存，请重启程序以应用新版本");
    Ok(())
}

// =============================================================================
// 自动安装（staging 模式）：TUI / REPL 打开期间周期检查 → 下载校验解包到
// exe 同目录的 `.sinocode-update-pending/<version>/`，下次启动由
// [`apply_pending_update`] 就地替换生效。
//
// 为什么不用 `install_update` 的 .bat 延迟替换：bat 需要驻留一个等待主进程
// 退出的 cmd 进程（孤儿风险 + 退出即自动拉起新版的行为与「用户自行重启」
// 语义冲突）。staging 模式无进程驻留：安装完成（解包落位）即提示「新版已装，
// 重启可应用」，重启时 main.rs 第一步应用 pending，旧 exe 被 rename 挪开后
// 写新文件，全程不需要在旧进程退出后补跑任何脚本。
// =============================================================================

/// 打开期间的更新检查间隔（秒）。25 分钟一次（2026-11-28 用户要求，与 GUI 统一）：
/// 长期挂着的会话最迟约半小时内感知到新版本。Gitee 匿名请求有限流
/// （见 `check_for_updates` 的 403 兜底），25 分钟对单机单入口无压力，
/// 但不要更密——每小时 2.4 次已经是「发布当天想升级」场景的合理上限。
pub const UPDATE_CHECK_INTERVAL_SECS: u64 = 25 * 60;

/// 相对 exe 所在目录的 pending 暂存根目录名。
pub const PENDING_DIR_NAME: &str = ".sinocode-update-pending";

/// 自动安装结果（检查无新版本时 `check_and_auto_install` 返回 `Ok(None)`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoInstallOutcome {
    /// 已下载、SHA256 校验通过并解包到 staging 目录；重启应用新版。
    Installed { version: String },
    /// 发现新版本但自动安装失败（下载/校验/解包/权限）。
    InstallFailed { version: String, reason: String },
}

/// 检查并自动安装：发现更新即走完整安装流程，返回安装结果。
///
/// TUI / REPL 的周期检查任务每 [`UPDATE_CHECK_INTERVAL_SECS`] 调一次：
/// - 无更新（或网络静默失败）→ `Ok(None)`，调用方保持沉默；
/// - 安装成功 → `Installed`，宿主提示「新版已装，重启可应用」；
/// - 安装失败 → `InstallFailed`，宿主提示失败原因 + 手动更新入口，
///   下个周期自动重试。
pub async fn check_and_auto_install(
    current_version: &str,
) -> anyhow::Result<Option<AutoInstallOutcome>> {
    let Some(release) = check_for_updates(current_version, false).await? else {
        return Ok(None);
    };
    match stage_pending_update(&release).await {
        Ok(version) => Ok(Some(AutoInstallOutcome::Installed { version })),
        Err(e) => Ok(Some(AutoInstallOutcome::InstallFailed {
            version: release.version,
            reason: e.to_string(),
        })),
    }
}

/// 下载 + 校验 + 解包到 staging（「安装完成」的定义即此函数成功返回）。
///
/// 产物布局（与 publish.ps1 的 CLI zip 结构一致）：
/// ```text
/// <exe_dir>/.sinocode-update-pending/<version>/
/// ├── sinocode.exe      主程序
/// ├── bin/rg.exe        附带走 rg（若 zip 内存在）
/// ├── version.txt       版本号（apply 时回读）
/// └── source_exe.txt    staging 时刻的 current_exe（canonical）
/// ```
/// `source_exe.txt` 用于防止「装了 A 目录的 CLI 却把 pending 应用到 B 目录」
/// 的错配：exe 位置变化后旧 pending 直接清理。
pub async fn stage_pending_update(release: &ReleaseInfo) -> anyhow::Result<String> {
    // 1. 找平台附件（Windows → *_win64.zip）
    let asset = find_platform_asset(release)?;

    // 2. 下载（带断点缓存与文件名安全校验）——网络 I/O，留在 async
    let payload = download_asset_with_progress(asset, &release.version, None).await?;
    let version = release.version.clone();
    let kind = payload_kind(&asset.name);

    // 3. 预先取回期望 SHA256（网络），阻塞段只做盘 I/O 与解包。
    //    多行 SHA256SUMS 里按附件名选行；找不到本附件的行则跳过校验并告警
    //    （不能拿别的文件的哈希硬比，那会让每次安装都假失败）。
    // U2：匿名兜底的 ReleaseInfo 自带 sums 文本——其资产清单由清单行反推，
    // SHA256SUMS.txt 不含自身行，find_sha256_asset 恒 None，旧逻辑直接
    // 「跳过校验」。随行文本优先，其次才走「下载校验和附件」旧路径。
    let expected_sha = if let Some(inline) = release
        .sha256sums
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        match expected_sha256_for(inline, &asset.name) {
            Some(hash) => Some(hash),
            None => {
                tracing::warn!("SHA256SUMS 中未找到 {} 的校验和行，跳过校验", asset.name);
                None
            }
        }
    } else {
        match find_sha256_asset(release, &asset.name) {
            Some(sha_asset) => {
                let text = download_sha256_checksum(sha_asset).await?;
                match expected_sha256_for(&text, &asset.name) {
                    Some(hash) => Some(hash),
                    None => {
                        tracing::warn!("SHA256SUMS 中未找到 {} 的校验和行，跳过校验", asset.name);
                        None
                    }
                }
            }
            None => {
                tracing::warn!("未找到 SHA256 校验和文件，跳过校验");
                None
            }
        }
    };

    // 4-6. 同步盘 I/O（建目录 / 解包 / 落位 / 写元数据）走 spawn_blocking：
    // 解包 15MB zip 约 1-3s，直接在 async 执行器上跑会阻塞其它任务
    // （AGENTS.md §5 忌 async 执行器做同步阻塞 I/O）。
    let asset_name = asset.name.clone();
    tokio::task::spawn_blocking(move || {
        stage_files_blocking(
            &version,
            kind,
            &payload,
            &asset_name,
            expected_sha.as_deref(),
        )
    })
    .await
    .map_err(|e| anyhow::anyhow!("staging 阻塞任务 join 失败: {e}"))?
}

/// 附件载荷形态：zip / tar 系归档 / 裸二进制。
/// GitHub release 的 POSIX 资产是 `sinocode-<os>-<arch>.tar.gz`（内含 `sinocode`/`sino`），
/// Gitee/Windows 是 `.zip`。必须按形态分派解包——把 tar.gz 当裸二进制会把压缩包
/// 字节写进可执行文件（程序损坏）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PayloadKind {
    Zip,
    Tar,
    BareBinary,
}

fn payload_kind(asset_name: &str) -> PayloadKind {
    let l = asset_name.to_lowercase();
    if l.ends_with(".zip") {
        PayloadKind::Zip
    } else if l.ends_with(".tar.gz")
        || l.ends_with(".tgz")
        || l.ends_with(".tar.xz")
        || l.ends_with(".tar.bz2")
    {
        PayloadKind::Tar
    } else {
        PayloadKind::BareBinary
    }
}

/// staging 目录里的主程序文件名：Windows `sinocode.exe`、POSIX `sinocode`、
/// 裸二进制退化 `payload.bin`。staging 的「缺主程序」检查与 apply 的选取共用，
/// 保证 POSIX 解包结果（sinocode，无 .exe）不被误判为缺主程序。
fn staged_main_name(ver_dir: &Path) -> Option<&'static str> {
    if ver_dir.join("sinocode.exe").is_file() {
        Some("sinocode.exe")
    } else if ver_dir.join("sinocode").is_file() {
        Some("sinocode")
    } else if ver_dir.join("payload.bin").is_file() {
        Some("payload.bin")
    } else {
        None
    }
}

/// 解包 tar 系归档（tar.gz/tgz/tar.xz/tar.bz2）。GNU tar 与 bsdtar 的 `-xf`
/// 都自动识别压缩格式。Windows 走 System32 bsdtar 全路径（PATH 里可能有 GNU tar
/// 不认某些格式）；POSIX 直接用 `tar`。
fn extract_tar_to(archive: &Path, dest: &Path) -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let tar = Path::new(&system_root).join("System32").join("tar.exe");
        let mut c = std::process::Command::new(&tar);
        c.creation_flags(0x08000000);
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = std::process::Command::new("tar");
    let out = cmd
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .output()
        .map_err(|e| anyhow::anyhow!("启动 tar 解包失败: {e}"))?;
    if !out.status.success() {
        anyhow::bail!(
            "tar 解包失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// staging 的同步落盘段（由 `stage_pending_update` 经 spawn_blocking 调度）：
/// SHA256 校验 → 建 staging 目录 → 解包/落位 → 写 version.txt / source_exe.txt。
/// 成功后返回版本号。
fn stage_files_blocking(
    version: &str,
    kind: PayloadKind,
    payload: &Path,
    asset_name: &str,
    expected_sha: Option<&str>,
) -> anyhow::Result<String> {
    // SHA256 校验（发布侧 SHA256SUMS.txt 含 zip 自身哈希；失败即清临时文件）
    if let Some(expected) = expected_sha {
        if let Err(e) = verify_sha256_file(payload, expected, asset_name) {
            let _ = std::fs::remove_file(payload);
            return Err(e);
        }
    }

    // staging 目录（exe 同目录，保证 apply 时相对布局一致）
    let current_exe = std::env::current_exe()
        .map_err(|e| anyhow::anyhow!("无法定位当前可执行文件（staging 需要 exe 同目录）: {e}"))?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| anyhow::anyhow!("无法解析 exe 所在目录"))?;
    let staging_dir = exe_dir
        .join(PENDING_DIR_NAME)
        .join(sanitize_version_for_filename(version));
    let _ = std::fs::remove_dir_all(&staging_dir); // 重跑幂等
    std::fs::create_dir_all(&staging_dir)?;

    // 解包 / 落位：按附件形态分派。tar 系归档必须解包——当裸二进制会把压缩包
    // 字节写进可执行文件（程序损坏）。
    match kind {
        PayloadKind::Zip => {
            extract_zip_to(payload, &staging_dir).inspect_err(|_| {
                let _ = std::fs::remove_dir_all(&staging_dir);
            })?;
        }
        PayloadKind::Tar => {
            extract_tar_to(payload, &staging_dir).inspect_err(|_| {
                let _ = std::fs::remove_dir_all(&staging_dir);
            })?;
        }
        PayloadKind::BareBinary => {
            // 裸二进制附件：直接落位为 payload，apply 按原样替换
            std::fs::copy(payload, staging_dir.join("payload.bin"))?;
        }
    }
    if staged_main_name(&staging_dir).is_none() {
        let _ = std::fs::remove_dir_all(&staging_dir);
        anyhow::bail!("解包结果缺少主程序（sinocode.exe / sinocode / payload.bin），staging 失败");
    }

    // 元数据
    std::fs::write(staging_dir.join("version.txt"), version)?;
    let source = std::fs::canonicalize(&current_exe).unwrap_or(current_exe.clone());
    std::fs::write(
        staging_dir.join("source_exe.txt"),
        source.to_string_lossy().as_ref(),
    )?;

    // 暂存完成：原始下载包不再需要，避免在持久缓存目录里长期堆积旧安装包
    let _ = std::fs::remove_file(payload);

    tracing::info!(
        "v{version} 已安装到暂存目录 {}（重启应用新版）",
        staging_dir.display()
    );
    Ok(version.to_string())
}

/// 解包 zip 到目标目录。Windows 首选系统自带 PowerShell `Expand-Archive`
/// （显式按全路径加载 Archive 模块，不依赖 PSModulePath/模块自动加载——
/// 实测有进程环境会让自动加载报 CouldNotAutoloadMatchingModule），
/// 失败退化 System32 的 bsdtar（Win10 1803+ 自带，支持 zip）；
/// 非 Windows 退化 best-effort `unzip`，失败则把 zip 原样落为 payload.bin
/// （apply 按原样处理，仅提示）。
#[cfg(target_os = "windows")]
fn extract_zip_to(zip: &Path, dest: &Path) -> anyhow::Result<()> {
    let ps_err = match expand_archive_via_powershell(zip, dest) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    tracing::warn!("PowerShell 解包失败（{ps_err}），退化 System32 tar");
    extract_zip_via_system_tar(zip, dest).map_err(|tar_err| {
        anyhow::anyhow!("Expand-Archive 失败: {ps_err}；tar 回退亦失败: {tar_err}")
    })
}

#[cfg(not(target_os = "windows"))]
fn extract_zip_to(zip: &Path, dest: &Path) -> anyhow::Result<()> {
    match std::process::Command::new("unzip")
        .args([
            "-o",
            zip.to_str().unwrap_or_default(),
            "-d",
            dest.to_str().unwrap_or_default(),
        ])
        .output()
    {
        Ok(out) if out.status.success() => Ok(()),
        other => {
            let code = match &other {
                Ok(o) => o.status.code(),
                Err(_) => None,
            };
            // 不能把 zip 原样落为 payload.bin：apply 会把压缩包字节写进可执行
            // 文件、损坏程序。unzip 不可用时直接让 staging 失败（保留旧版），
            // 拒绝产出损坏的可执行文件。
            anyhow::bail!("unzip 不可用/失败（{code:?}），无法解包 zip；拒绝原样落位以免把压缩包字节写进可执行文件");
        }
    }
}

/// Windows 主路径：PowerShell `Expand-Archive`。模块按系统全路径显式
/// `Import-Module`（自动加载在部分进程环境下不可用）；输出编码设 UTF-8，
/// 否则 5.1 的中文 stderr 按 OEM 码页写出、按 UTF-8 读是乱码。
/// `-ErrorAction Stop` 不可省：非终止错误不会让 powershell 以非零码退出，
/// 会把「解包失败」伪装成成功、跳过 tar 回退。
#[cfg(target_os = "windows")]
fn expand_archive_via_powershell(zip: &Path, dest: &Path) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    let q = |s: &Path| {
        let t = s.to_string_lossy().replace('\'', "''");
        format!("'{t}'")
    };
    let cmd = format!(
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; \
         Import-Module \"$env:windir\\System32\\WindowsPowerShell\\v1.0\\Modules\\Microsoft.PowerShell.Archive\" -ErrorAction Stop; \
         Expand-Archive -LiteralPath {} -DestinationPath {} -Force -ErrorAction Stop",
        q(zip),
        q(dest)
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &cmd])
        .creation_flags(0x08000000) // CREATE_NO_WINDOW：后台安装不闪窗口
        .output()
        .map_err(|e| anyhow::anyhow!("启动 powershell 解包失败: {e}"))?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Windows 回退路径：System32 的 bsdtar（libarchive，支持 zip 解包）。
/// 必须走全路径——PATH 里可能有 GNU tar（如 Git 自带），它不认 zip。
#[cfg(target_os = "windows")]
fn extract_zip_via_system_tar(zip: &Path, dest: &Path) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let tar = Path::new(&system_root).join("System32").join("tar.exe");
    let out = std::process::Command::new(&tar)
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(dest)
        .creation_flags(0x08000000)
        .output()
        .map_err(|e| anyhow::anyhow!("启动 {} 失败: {e}", tar.display()))?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// 启动应用 pending 安装（main.rs 在所有模式进入前调用）。
///
/// 返回 `Some(version)` 表示已替换生效（可提示用户）；`None` = 无 pending
/// 或跳过/失败（日志说明）。进程自身的 exe 文件在 Windows 上被占用：
/// rename 挪开旧文件 + 写入新文件是安全的（内核继续持有旧映像），
/// 旧文件残留（`.old-*`）由下次启动顺手清理。
pub fn apply_pending_update() -> Option<String> {
    let current_exe = std::env::current_exe().ok()?;
    apply_pending_update_at(&current_exe)
}

/// 可测试入口：在 `current_exe` 路径上应用 pending 安装（staging 位于其
/// 同目录的 [`PENDING_DIR_NAME`]）。
pub(crate) fn apply_pending_update_at(current_exe: &Path) -> Option<String> {
    let exe_dir = current_exe.parent()?;
    let staging_root = exe_dir.join(PENDING_DIR_NAME);
    if !staging_root.is_dir() {
        return None;
    }

    // 候选版本目录：version.txt 必须可读；source_exe.txt（若存在）必须与
    // 当前 exe 匹配，错配的旧 staging 直接清理（exe 换过安装位置）。
    let mut candidates: Vec<(String, std::path::PathBuf)> = Vec::new();
    let source_canon =
        std::fs::canonicalize(current_exe).unwrap_or_else(|_| current_exe.to_path_buf());
    for entry in std::fs::read_dir(&staging_root).ok()? {
        let entry = match entry.ok() {
            Some(e) => e,
            None => continue,
        };
        let ver_dir = entry.path();
        if !ver_dir.is_dir() {
            continue;
        }
        let version = match std::fs::read_to_string(ver_dir.join("version.txt")).ok() {
            Some(v) => v.trim().to_string(),
            None => {
                let _ = std::fs::remove_dir_all(&ver_dir); // 残缺 staging 清理
                continue;
            }
        };
        if let Ok(src) = std::fs::read_to_string(ver_dir.join("source_exe.txt")) {
            let src_path = std::path::PathBuf::from(src.trim());
            if src_path != source_canon
                && (!cfg!(target_os = "windows") || !case_insensitive_eq(&src_path, &source_canon))
            {
                tracing::info!(
                    "pending 安装 {} 属于其它安装位置（{}），跳过并清理",
                    version,
                    src_path.display()
                );
                let _ = std::fs::remove_dir_all(&ver_dir);
                continue;
            }
        }
        candidates.push((version, ver_dir));
    }
    if candidates.is_empty() {
        let _ = std::fs::remove_dir_all(&staging_root); // 空根顺手清理
        return None;
    }

    // 多版本并存时取最高（compare_versions_simple(b, a) = "b 比 a 新"）
    let (_, ver_dir) = candidates
        .iter()
        .max_by(|(a, _), (b, _)| {
            if compare_versions_simple(a, b) {
                std::cmp::Ordering::Greater
            } else if compare_versions_simple(b, a) {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .cloned()?;
    let version = {
        let v = ver_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
        let v = std::fs::read_to_string(ver_dir.join("version.txt"))
            .map(|s| s.trim().to_string())
            .unwrap_or(v);
        v
    };

    // 主 payload：Windows sinocode.exe、POSIX sinocode、裸二进制退化 payload.bin
    let main_name = match staged_main_name(&ver_dir) {
        Some(n) => n,
        None => {
            tracing::warn!("pending {} 缺少主程序文件，跳过", version);
            let _ = std::fs::remove_dir_all(&ver_dir);
            return None;
        }
    };
    let staged_main = ver_dir.join(main_name);

    if cfg!(target_os = "windows") {
        // 1) 挪开在跑的 exe（rename 在 Windows 上对被占用文件安全）
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let old_bak = current_exe.with_file_name(format!(
            "{}.old-{ts}",
            current_exe
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("sinocode")
        ));
        if let Err(e) = std::fs::rename(current_exe, &old_bak) {
            tracing::error!(
                "pending 应用失败：无法挪开在跑的 exe {}: {e}",
                current_exe.display()
            );
            return None;
        }
        // 2) 写入新 exe
        if let Err(e) = std::fs::copy(&staged_main, current_exe) {
            // U4：copy 失败必须把旧 exe 挪回来。旧实现只打日志「请手动恢复」，
            // 磁盘上直接丢了 sinocode.exe。
            if let Err(rb) = std::fs::rename(&old_bak, current_exe) {
                tracing::error!(
                    "pending 应用失败：写入新 exe 失败 {e}；回滚也失败（{rb}），旧 exe 在 {}，请手动恢复",
                    old_bak.display()
                );
            } else {
                tracing::error!(
                    "pending 应用失败：写入新 exe 失败 {e}；已回滚旧 exe 到 {}",
                    current_exe.display()
                );
            }
            return None;
        }
        // 3) 附带 rg.exe（best-effort：被占用时下次再试）
        let staged_rg = ver_dir.join("bin").join("rg.exe");
        if staged_rg.is_file() {
            let rg_dir = exe_dir.join("bin");
            let _ = std::fs::create_dir_all(&rg_dir);
            let rg_dest = rg_dir.join("rg.exe");
            if let Err(e) = std::fs::copy(&staged_rg, &rg_dest) {
                let rg_bak = rg_dest.with_file_name(format!("rg.exe.old-{ts}"));
                if std::fs::rename(&rg_dest, &rg_bak).is_ok() {
                    let _ = std::fs::copy(&staged_rg, &rg_dest);
                } else {
                    tracing::warn!("附带 rg.exe 替换失败（可能被占用，下次启动再试）: {e}");
                }
            }
        }
        // 3.5) 附带 sino.exe 短命令启动器（best-effort，与 rg.exe 同口径）。
        // 老版本用户只凭自动更新升级时也能首次获得 `sino` 别名；升级包里的
        // sino.exe 是转发器而非 sinocode 副本，所以它不需要随每次版本更新，
        // 但保持与发布包同步可避免「以后改了转发逻辑却分发不到」的隐患。
        // 若 `sino --auto-update` 时 sinocode 正在替它运行，sino.exe 被映像占用：
        // 先 rename 再写新文件的路径与 sinocode.exe 本身一致（rename 对在跑文件安全）。
        let staged_sino = ver_dir.join("sino.exe");
        if staged_sino.is_file() {
            let sino_dest = exe_dir.join("sino.exe");
            if let Err(e) = std::fs::copy(&staged_sino, &sino_dest) {
                let sino_bak = sino_dest.with_file_name(format!("sino.exe.old-{ts}"));
                if std::fs::rename(&sino_dest, &sino_bak).is_ok() {
                    let _ = std::fs::copy(&staged_sino, &sino_dest);
                } else {
                    tracing::warn!("附带 sino.exe 替换失败（可能被占用，下次启动再试）: {e}");
                }
            }
        }
        // 4) 清理：pending 根 + 旧 .old-* 残留（在跑进程持有句柄的删不掉属正常）
        let _ = std::fs::remove_dir_all(&staging_root);
        for entry in std::fs::read_dir(exe_dir).into_iter().flatten().flatten() {
            let n = entry.file_name();
            let s = n.to_string_lossy();
            if s.contains(".old-") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        let rg_dir = exe_dir.join("bin");
        if rg_dir.is_dir() {
            for entry in std::fs::read_dir(&rg_dir).into_iter().flatten().flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with("rg.exe.old-") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    } else {
        // POSIX：运行中的二进制可被直接覆盖写。优先 rename 原子替换
        // （copy 到 .new 再 rename 覆盖），任一步失败退化为直接覆盖写。
        // v1.0.662 修复：写入结果必须检查——旧实现 copy/rename 全失败时仍
        // 走到 remove_dir_all，随后照常返回 Some(version)（「已应用」），权限
        // 不足等场景下静默失败且 staging 被删、丢掉下次启动的重试机会。
        // 口径对齐 Windows 分支：成功才清理 staging，失败保留并 warn。
        let tmp = current_exe.with_extension("new");
        let atomic_ok =
            std::fs::copy(&staged_main, &tmp).is_ok() && std::fs::rename(&tmp, current_exe).is_ok();
        // 原子替换或直接覆盖写任一成功即视为写入成功 → 清理 staging；
        // 两者皆失败 → 保留 staging 待下次启动重试。
        if atomic_ok || std::fs::copy(&staged_main, current_exe).is_ok() {
            let _ = std::fs::remove_dir_all(&staging_root);
        } else {
            tracing::warn!(
                "pending 更新 v{version} 应用失败（copy/rename 均失败），保留 staging 待下次启动重试"
            );
            // 与 Windows 分支口径对齐：写入失败必须返回 None，不能继续走到
            // 函数尾部的 Some(version) 误报「已应用」。staging 已保留，下次启动重试。
            return None;
        }
    }

    // 注意区分两个调用时机：退出钩子调用时，当前进程即将结束，下次启动即新版；
    // 启动兜底调用时，当前进程已映入旧 exe，需再启动一次才生效。
    tracing::info!("已应用 pending 更新 v{version}（当前进程仍是旧映像，下次启动加载新版）");
    Some(version)
}

/// Windows 路径比较（大小写不敏感）；非 Windows 返回 false 走精确比较
#[cfg(not(target_os = "windows"))]
fn case_insensitive_eq(_a: &Path, _b: &Path) -> bool {
    false
}
#[cfg(target_os = "windows")]
fn case_insensitive_eq(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

/// 在 Release 附件中查找匹配**当前**平台的二进制文件（生产入口）。
fn find_platform_asset(release: &ReleaseInfo) -> anyhow::Result<&AssetInfo> {
    find_platform_asset_for(release, target_os(), target_arch())
}

/// 在 Release 附件中查找匹配指定平台的 CLI 便携包（纯函数，便于跨平台单测）。
///
/// 只认「CLI 便携包」形态：归档（zip/tar）或裸二进制。
/// - 排除 NSIS 安装器（`*setup*.exe`）——它是 GUI 安装器，不能当 CLI payload；
/// - 排除 macOS `.dmg` / Linux `.AppImage/.deb/.rpm`——那是 GUI 形态；
/// - 排除校验和/文本。
///
/// 返回 Err 表示该 release **没有**本平台可安装的 CLI 包。`check_for_updates`
/// 用它过滤版本（找不到就跳过该版本），安装阶段用它最终定位 payload。
fn find_platform_asset_for<'a>(
    release: &'a ReleaseInfo,
    os: &str,
    arch: &str,
) -> anyhow::Result<&'a AssetInfo> {
    let platform_keywords = get_platform_keywords_for(os, arch);
    // 未知平台（`platform_keywords` 为空）必须显式拒绝，不能回退到「通用二进制」：
    // 那会把 Windows zip 装到不认识的系统上。
    if platform_keywords.is_empty() {
        anyhow::bail!(
            "不支持的平台 {os}/{arch}，无法判断 Release {} 中哪个附件可安装",
            release.version
        );
    }

    // 附件是否为「CLI 可直接落位的程序包」：便携 zip / 压缩包 / 裸二进制。
    let is_payload = |name_lower: &str| -> bool {
        if name_lower.ends_with(".sha256")
            || name_lower.ends_with(".sha512")
            || name_lower.ends_with(".md5")
            || name_lower.ends_with(".asc")
            || name_lower.ends_with(".txt")
        {
            return false;
        }
        // GUI 安装器形态：CLI 自动更新不能吃这些（安装方式完全不同）
        if name_lower.ends_with(".dmg")
            || name_lower.ends_with(".pkg")
            || name_lower.ends_with(".appimage")
            || name_lower.ends_with(".deb")
            || name_lower.ends_with(".rpm")
            || name_lower.ends_with(".msi")
        {
            return false;
        }
        // 排除安装器/卸载器（SinoCode_<v>_x64-setup.exe 等）
        if name_lower.contains("setup")
            || name_lower.contains("installer")
            || name_lower.contains("uninstall")
        {
            return false;
        }
        true
    };

    // 第一轮：平台关键词 + 便携包（zip/tar 等归档）。真实发布的 Windows 附件是
    // 「NSIS setup.exe + CLI win64.zip」两件套，旧实现按关键词命中即返回，
    // Gitee 附件序里 setup.exe 在前时会被选中——staging 把安装器当主程序落位。
    // 先找「平台 + 本架构」的包；找不到再放宽到「平台 + 任意架构」（Gitee 历史
    // 命名不带架构标记，或该平台只发了一种架构时靠 Rosetta 等兼容层运行）。
    let is_archive = |name_lower: &str| -> bool {
        name_lower.ends_with(".zip")
            || name_lower.ends_with(".tar.gz")
            || name_lower.ends_with(".tgz")
            || name_lower.ends_with(".tar.xz")
            || name_lower.ends_with(".tar.bz2")
    };
    let matches_platform =
        |name_lower: &str| platform_keywords.iter().any(|k| name_lower.contains(k));
    // 跨平台守卫：平台关键词里含裸架构词（如 Linux 的 `arm64`/`amd64`），而 GitHub
    // 的 `sinocode-macos-arm64.tar.gz` 也含 `arm64`——不加这道守卫，Linux 会先命中
    // macOS 包。前三轮统一要求「不带其它平台标记」。
    let matches_only_own_platform =
        |name_lower: &str| matches_platform(name_lower) && !mentions_other_platform(name_lower, os);

    for asset in &release.assets {
        let name_lower = asset.name.to_lowercase();
        if is_payload(&name_lower)
            && is_archive(&name_lower)
            && matches_only_own_platform(&name_lower)
            && !mentions_other_arch(&name_lower, arch)
        {
            return Ok(asset);
        }
    }

    // 第二轮：平台关键词 + 裸二进制（历史发布形态 sinocode-windows-x86_64.exe）
    for asset in &release.assets {
        let name_lower = asset.name.to_lowercase();
        if is_payload(&name_lower)
            && matches_only_own_platform(&name_lower)
            && !mentions_other_arch(&name_lower, arch)
        {
            return Ok(asset);
        }
    }

    // 第三轮：放宽架构——同平台但只提供了另一种架构的包（如 arm64 Mac 上只有
    // amd64 包，靠 Rosetta 2 运行）。宁可装可兼容的包，也不要误报「无更新」。
    for asset in &release.assets {
        let name_lower = asset.name.to_lowercase();
        if is_payload(&name_lower) && matches_only_own_platform(&name_lower) {
            return Ok(asset);
        }
    }

    // 第四轮（**仅无平台标记的通用文件名**）：`sinocode-cli.zip` 这类完全不带
    // 平台词的附件。旧实现这里是 `name.contains("sinocode")`，macOS 上会把
    // `SinoCode_CLI_<v>_win64.zip` 当成「通用二进制」选中（装错平台）。
    // 现在要求：文件名不含任何**其它**平台的标记词。
    for asset in &release.assets {
        let name_lower = asset.name.to_lowercase();
        if !is_payload(&name_lower) {
            continue;
        }
        if mentions_other_platform(&name_lower, os) {
            continue;
        }
        if name_lower.ends_with(".exe") || name_lower.contains("sinocode") {
            return Ok(asset);
        }
    }

    anyhow::bail!(
        "在 Release {} 中未找到适配 {}/{} 的 CLI 安装包。可用附件: {}",
        release.version,
        os,
        arch,
        release
            .assets
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// 文件名是否带有**其它**平台的标记（用于「通用文件名」回退时排除跨平台误选）。
///
/// 只用于回退判定，正常路径按本平台关键词精确匹配。
fn mentions_other_platform(name_lower: &str, os: &str) -> bool {
    let markers: &[(&str, &[&str])] = &[
        (
            "windows",
            &["windows", "win64", "win32", "win-x86_64", ".exe"],
        ),
        ("macos", &["macos", "darwin", "apple", ".dmg", ".pkg"]),
        (
            "linux",
            &[
                "linux",
                "appimage",
                ".deb",
                ".rpm",
                "x86_64-linux",
                "aarch64-linux",
            ],
        ),
    ];
    markers
        .iter()
        .filter(|(marker_os, _)| *marker_os != os)
        .any(|(_, words)| words.iter().any(|w| name_lower.contains(w)))
}

/// 获取指定平台的关键词列表（按 os/arch 参数化，便于跨平台单测）。
fn get_platform_keywords_for(os: &str, arch: &str) -> Vec<&'static str> {
    match os {
        "windows" => vec!["windows", "win64", "win32", "win-x86_64", "x86_64-windows"],
        "macos" => vec![
            "macos",
            "darwin",
            "mac",
            "apple",
            "x86_64-apple",
            "aarch64-apple",
        ],
        "linux" => {
            if arch == "aarch64" {
                vec!["linux", "aarch64-linux", "arm64", "linux-aarch64"]
            } else if arch == "x86_64" {
                vec!["linux", "x86_64-linux", "amd64", "linux-x86_64"]
            } else {
                vec!["linux"]
            }
        }
        _ => vec![],
    }
}

/// 文件名是否带有**其它**架构的标记（用于同一平台同时提供 amd64/arm64 包时
/// 避免错装架构包；不带架构标记的包对两种架构都放行）。
///
/// GitHub release 同时提供 `sinocode-macos-amd64.tar.gz` 与
/// `sinocode-macos-arm64.tar.gz`（Linux 同理），只按平台词匹配会先命中
/// 排在前面的 amd64 包，arm64 机器装错架构（无 Rosetta 直接 bad CPU type）。
/// Gitee 历史命名（`SinoCode_CLI_*_macos.tar.gz`）不含架构标记，仍两侧放行。
fn mentions_other_arch(name_lower: &str, arch: &str) -> bool {
    let (own, others): (&[&str], &[&str]) = match arch {
        "aarch64" => (&["arm64", "aarch64"], &["amd64", "x86_64", "x64"]),
        "x86_64" => (&["amd64", "x86_64", "x64"], &["arm64", "aarch64"]),
        _ => return false,
    };
    if own.iter().any(|k| name_lower.contains(k)) {
        return false;
    }
    others.iter().any(|k| name_lower.contains(k))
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

/// 从校验和文本中取出 `file_name` 对应的期望 SHA256。
///
/// 兼容两种发布格式：
/// - 单哈希 `.sha256` 文件：整个内容就是哈希（可带文件名后缀）；
/// - 多行 `SHA256SUMS.txt`（publish.ps1 实际上传的格式，每行 `<hash>  <文件名>`，
///   NSIS 安装包在前、CLI zip 在后）。必须按**本附件的文件名**选行——旧实现
///   拿整段文本的第一个 token 当期望值，永远命中第一行（安装包）的哈希，
///   CLI zip 的校验必然失败，v1.0.580/581 的自动更新因此从未成功过。
///
/// 多行清单里找不到本附件的行时返回 `None`（调用方跳过校验并告警），
/// 不能拿别的文件的哈希硬比。
fn expected_sha256_for(checksum_text: &str, file_name: &str) -> Option<String> {
    let lines: Vec<&str> = checksum_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() <= 1 {
        // 单哈希文件：首 token 即哈希（`<hash>` 或 `<hash>  <name>` 均可）
        return lines
            .first()
            .and_then(|l| l.split_whitespace().next())
            .map(|s| s.to_lowercase());
    }
    for line in lines {
        let mut it = line.split_whitespace();
        let (Some(hash), Some(name)) = (it.next(), it.next()) else {
            continue;
        };
        // sha256sum 二进制模式会写 `*filename`；文件名可能带相对路径前缀
        let name = name.trim_start_matches('*');
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        if base.eq_ignore_ascii_case(file_name) {
            return Some(hash.to_lowercase());
        }
    }
    None
}

/// 验证文件的 SHA256 校验和（`expected_checksum` 为完整校验和文本，
/// 按 [`expected_sha256_for`] 选出本文件的期望哈希）
fn verify_sha256_file(
    file_path: &Path,
    expected_checksum: &str,
    asset_name: &str,
) -> anyhow::Result<()> {
    let expected_clean = expected_sha256_for(expected_checksum, asset_name).ok_or_else(|| {
        anyhow::anyhow!("SHA256SUMS 中未找到 {} 的校验和行，无法校验", asset_name)
    })?;

    let data = std::fs::read(file_path)?;
    let mut hasher = Sha256::new();
    hasher.update(&data);
    let result = hasher.finalize();
    let actual = format!("{:x}", result);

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

/// 下载缓存决策（纯函数，便于对 Gitee `size=null` 场景做回归测试）。
///
/// 只有拿到**可信的期望大小**（`asset_size > 0`）且本地临时文件大小与之吻合时，
/// 才允许复用缓存 / 断点续传。Gitee 的 `GET /releases` 对附件返回的 `size` 为
/// `null`（2026-11-18 实测 v1.0.583 全部附件均为 null → 反序列化为 0）：旧实现
/// `downloaded_bytes >= asset.size` 在 `asset.size == 0` 时对**任何**残留临时文件
/// 都成立，会把截断/损坏的包当成「已下载完整」直接 return，进而 staged 到 pending
/// 目录、下次启动写进 sinocode.exe。校验行若恰好缺失还会跳过 SHA256，损坏无声落地。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DownloadCacheDecision {
    /// 本地文件与期望大小一致，直接复用
    UseComplete,
    /// 已有部分文件，从第 local_len 字节续传
    Resume(u64),
    /// 期望大小不可信或本地无有效数据，全新下载
    Restart,
}

fn decide_download_cache(local_len: u64, asset_size: u64) -> DownloadCacheDecision {
    if asset_size == 0 || local_len == 0 {
        DownloadCacheDecision::Restart
    } else if local_len >= asset_size {
        DownloadCacheDecision::UseComplete
    } else {
        DownloadCacheDecision::Resume(local_len)
    }
}

/// 单次下载最多尝试次数（断流/瞬时网络错误自动续传重试）
const DOWNLOAD_MAX_ATTEMPTS: u32 = 4;
/// 建连超时。不再设置覆盖整个请求（含响应体）的总超时：旧实现 `.timeout(600s)`
/// 会在慢速下载超过 10 分钟时中途掐断，表现为 `error decoding response body`。
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// 单次读取 chunk 的最长空闲等待（持续有数据就不算超时）
const DOWNLOAD_CHUNK_TIMEOUT: Duration = Duration::from_secs(60);

/// 更新包下载缓存目录。
///
/// 不放 `%TEMP%`：Windows 11 存储感知 / 清理工具会删除临时目录中的旧文件，
/// 导致跨会话的断点续传缓存（乃至下载完成的包）被清掉。与 GUI 更新器统一
/// 放在用户本地数据目录下（Windows: `%LOCALAPPDATA%\sinocode\updates`）。
fn download_cache_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("sinocode")
        .join("updates")
}

/// 下载附件（带进度回调）
async fn download_asset_with_progress(
    asset: &AssetInfo,
    version: &str,
    progress_callback: Option<&(dyn Fn(DownloadProgress) + Send + Sync)>,
) -> anyhow::Result<PathBuf> {
    download_asset_to_dir(asset, version, progress_callback, &download_cache_dir()).await
}

/// 同 [`download_asset_with_progress`]，但显式指定缓存目录（便于测试）。
///
/// 超时/重试策略：建连 30s、单次读块空闲 60s，取消整请求总超时；数据流中断
/// 或连接提前结束时保留已写入的部分文件，下一轮带 `Range` 续传，最多尝试
/// [`DOWNLOAD_MAX_ATTEMPTS`] 次。只有服务器真正返回 206 才追加写入，返回 200
/// （忽略 Range）必须截断重写，避免把完整响应追加到旧数据后面。
async fn download_asset_to_dir(
    asset: &AssetInfo,
    version: &str,
    progress_callback: Option<&(dyn Fn(DownloadProgress) + Send + Sync)>,
    cache_dir: &Path,
) -> anyhow::Result<PathBuf> {
    let client = reqwest::Client::builder()
        .user_agent("sinocode")
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .build()?;

    // R13-UPDATE-002 修复：asset.name 来自远端 Release 元数据（不可信），
    // 若包含路径分隔符或 ".."，join 到缓存目录会构成路径穿越，把文件写到
    // 目标目录之外（任意文件写入）。拒绝不安全的文件名。
    if asset.name.is_empty()
        || asset.name.contains('/')
        || asset.name.contains('\\')
        || asset.name.contains("..")
    {
        anyhow::bail!("无效的附件文件名（含路径分隔符）: {}", asset.name);
    }

    std::fs::create_dir_all(cache_dir)?;

    // 断点续传：检查是否有缓存文件。
    // 文件名带版本号：附件名跨版本复用（sinocode-windows-x86_64.exe），
    // 若只按附件名缓存，残留的旧版本完整文件会被当成“已下载完成”直接安装。
    let temp_path = cache_dir.join(format!(
        "sinocode_update_{}_{}",
        sanitize_version_for_filename(version),
        asset.name
    ));
    let mut resume_from: u64 = 0;

    if temp_path.exists() {
        if let Ok(meta) = std::fs::metadata(&temp_path) {
            match decide_download_cache(meta.len(), asset.size) {
                DownloadCacheDecision::UseComplete => {
                    tracing::info!(
                        "文件已完整下载（{}/{} bytes），跳过下载",
                        meta.len(),
                        asset.size
                    );
                    return Ok(temp_path);
                }
                DownloadCacheDecision::Resume(len) => {
                    resume_from = len;
                    tracing::info!(
                        "断点续传: 已下载 {}/{} bytes ({:.1}%)",
                        len,
                        asset.size,
                        (len as f64 / asset.size as f64) * 100.0
                    );
                }
                DownloadCacheDecision::Restart => {
                    // size 不可信（Gitee 返回 null/0）或本地空文件：从头全新下载。
                    // File::create 会截断旧文件，避免残留字节污染。
                    if asset.size == 0 && meta.len() > 0 {
                        tracing::info!(
                            "Gitee 未提供附件大小（size=0），忽略 {} 字节的残留缓存，全新下载",
                            meta.len()
                        );
                    }
                    resume_from = 0;
                }
            }
        }
    }

    let mut last_err = String::from("未知错误");

    for attempt in 1..=DOWNLOAD_MAX_ATTEMPTS {
        if attempt > 1 {
            tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt - 1))).await;
        }

        if asset.size > 0 && resume_from > asset.size {
            let _ = std::fs::remove_file(&temp_path);
            resume_from = 0;
        }

        let mut request = client.get(&asset.browser_download_url);
        if resume_from > 0 {
            request = request.header("Range", format!("bytes={}-", resume_from));
        }
        let resp = match request.send().await {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("下载请求失败: {e}");
                continue;
            }
        };

        let status = resp.status();
        if status.as_u16() == 416 {
            // Range 越界：丢弃本地残留，下一轮从头下载
            let _ = std::fs::remove_file(&temp_path);
            resume_from = 0;
            last_err = format!("下载失败: HTTP {status}");
            continue;
        }
        if status.is_client_error() {
            anyhow::bail!("下载失败: HTTP {}", status);
        }
        if !status.is_success() && status.as_u16() != 206 {
            last_err = format!("下载失败: HTTP {status}");
            continue;
        }

        let is_partial = status.as_u16() == 206;
        let content_len = resp.content_length().unwrap_or(0);
        let total_bytes = if is_partial && resume_from > 0 {
            if asset.size > 0 {
                asset.size
            } else {
                resume_from + content_len
            }
        } else if asset.size > 0 {
            asset.size
        } else {
            content_len
        };

        // R13-UPDATE-003 修复：断点续传的文件打开模式不应由"是否已有部分文件"
        // 决定，而应由服务器是否真正返回 206 分块响应决定。若服务器忽略 Range 头返回
        // 200 全量内容（部分旧服务器/CDN），此时若仍以 append 打开会把完整 body
        // 追加到已有部分文件之后，导致文件数据重复损坏（SHA256 必然校验失败）。
        // 仅在 206 时追加；否则一律新建/截断并从 0 开始写入。
        let (mut file, mut current_bytes) = if is_partial && resume_from > 0 {
            let f = std::fs::OpenOptions::new().append(true).open(&temp_path)?;
            (f, resume_from)
        } else {
            let f = std::fs::File::create(&temp_path)?;
            (f, 0u64)
        };

        let attempt_start = Instant::now();
        let attempt_start_bytes = current_bytes;
        let mut last_log_time = Instant::now();
        let mut bytes_since_last_log: u64 = 0;
        let mut stream = resp.bytes_stream();
        let mut attempt_error: Option<String> = None;

        // 流式读取：单次 chunk 设空闲超时，中断后进入下一轮续传重试
        loop {
            let next = tokio::time::timeout(
                DOWNLOAD_CHUNK_TIMEOUT,
                futures::StreamExt::next(&mut stream),
            )
            .await;
            match next {
                Ok(Some(Ok(chunk))) => {
                    if let Err(e) = file.write_all(&chunk) {
                        attempt_error = Some(format!("写入下载文件失败: {e}"));
                        break;
                    }
                    current_bytes += chunk.len() as u64;
                    bytes_since_last_log += chunk.len() as u64;

                    // 进度回调或日志
                    let elapsed = attempt_start.elapsed().as_secs_f64();
                    let attempt_bytes = current_bytes.saturating_sub(attempt_start_bytes);
                    let speed = if elapsed > 0.0 {
                        attempt_bytes as f64 / elapsed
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
                    if last_log_time.elapsed() >= Duration::from_secs(2)
                        || bytes_since_last_log >= 1024 * 1024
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
                Ok(Some(Err(e))) => {
                    attempt_error = Some(format!("下载数据流中断: {e}"));
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    attempt_error = Some(format!(
                        "下载停滞：{}s 未收到数据",
                        DOWNLOAD_CHUNK_TIMEOUT.as_secs()
                    ));
                    break;
                }
            }
        }

        let _ = file.flush();
        drop(file);
        drop(stream);

        // 以磁盘实际字节数为准（写入失败时可能只写了部分）
        let persisted_len = std::fs::metadata(&temp_path)
            .map(|m| m.len())
            .unwrap_or(current_bytes);

        if let Some(e) = attempt_error {
            last_err = e;
            resume_from = persisted_len;
            continue; // 保留已写入部分，下一轮 Range 续传
        }

        if total_bytes > 0 && persisted_len != total_bytes {
            last_err = format!(
                "下载不完整: 期望 {} 字节，实际 {} 字节",
                total_bytes, persisted_len
            );
            if persisted_len > total_bytes {
                let _ = std::fs::remove_file(&temp_path);
                resume_from = 0;
            } else {
                resume_from = persisted_len;
            }
            continue;
        }

        let total_elapsed = attempt_start.elapsed().as_secs_f64();
        let attempt_bytes = persisted_len.saturating_sub(attempt_start_bytes);
        let avg_speed = if total_elapsed > 0.0 {
            attempt_bytes as f64 / total_elapsed
        } else {
            0.0
        };

        tracing::info!(
            "下载完成: {} ({:.1} MB/s)",
            format_bytes(persisted_len),
            avg_speed / (1024.0 * 1024.0)
        );

        return Ok(temp_path);
    }

    anyhow::bail!(
        "下载失败（已尝试 {} 次）: {}",
        DOWNLOAD_MAX_ATTEMPTS,
        last_err
    )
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

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 周期检查间隔必须与 GUI 一致（25 分钟）。
    ///
    /// 这条断言的价值不在数字本身，而在「口径统一」：GUI 与 TUI/REPL 若各用
    /// 一个间隔，用户在不同入口感知更新的时效会不一致，而这类偏差没人会主动发现。
    #[test]
    fn test_update_check_interval_matches_gui() {
        assert_eq!(
            UPDATE_CHECK_INTERVAL_SECS,
            25 * 60,
            "周期检查间隔须为 25 分钟（与 GUI 的 UPDATE_CHECK_INTERVAL_MS 对齐）"
        );
    }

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
            sha256sums: None,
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
    fn test_find_platform_asset_for_each_os() {
        let release = ReleaseInfo {
            version: "1.0.0".to_string(),
            tag: "v1.0.0".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            sha256sums: None,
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

        // 平台参数化后可在任意宿主上断言三家平台的精确结果（旧测试只在 Windows 上跑）
        let win = find_platform_asset_for(&release, "windows", "x86_64").expect("Windows 应有包");
        assert!(win.name.contains("windows"));
        let mac = find_platform_asset_for(&release, "macos", "aarch64").expect("macOS 应有包");
        assert!(mac.name.contains("macos"));
        let linux = find_platform_asset_for(&release, "linux", "x86_64").expect("Linux 应有包");
        assert!(linux.name.contains("linux"));
    }

    /// 回归（2026-12-12 GitHub 源）：GitHub release 同时提供 `sinocode-macos-amd64.tar.gz`
    /// 与 `sinocode-macos-arm64.tar.gz`（Linux 同理）。只按平台词匹配会命中排在前面的
    /// amd64 包，arm64 机器装错架构。必须按架构精确选；只有单一架构包时再放宽。
    #[test]
    fn test_find_platform_asset_prefers_own_arch() {
        let release = ReleaseInfo {
            version: "1.0.650".to_string(),
            tag: "v1.0.650".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            sha256sums: None,
            assets: vec![
                AssetInfo {
                    name: "sinocode-macos-amd64.tar.gz".to_string(),
                    browser_download_url: "https://example.com/mac-amd64".to_string(),
                    size: 1024,
                },
                AssetInfo {
                    name: "sinocode-macos-arm64.tar.gz".to_string(),
                    browser_download_url: "https://example.com/mac-arm64".to_string(),
                    size: 1024,
                },
                AssetInfo {
                    name: "sinocode-linux-amd64.tar.gz".to_string(),
                    browser_download_url: "https://example.com/linux-amd64".to_string(),
                    size: 1024,
                },
                AssetInfo {
                    name: "sinocode-linux-arm64.tar.gz".to_string(),
                    browser_download_url: "https://example.com/linux-arm64".to_string(),
                    size: 1024,
                },
            ],
        };

        let mac_arm =
            find_platform_asset_for(&release, "macos", "aarch64").expect("arm64 应有 mac 包");
        assert_eq!(mac_arm.name, "sinocode-macos-arm64.tar.gz");
        let mac_amd =
            find_platform_asset_for(&release, "macos", "x86_64").expect("amd64 应有 mac 包");
        assert_eq!(mac_amd.name, "sinocode-macos-amd64.tar.gz");
        let linux_arm =
            find_platform_asset_for(&release, "linux", "aarch64").expect("arm64 应有 linux 包");
        assert_eq!(linux_arm.name, "sinocode-linux-arm64.tar.gz");
        let linux_amd =
            find_platform_asset_for(&release, "linux", "x86_64").expect("amd64 应有 linux 包");
        assert_eq!(linux_amd.name, "sinocode-linux-amd64.tar.gz");

        // 只有另一种架构的包时，宁可按平台放宽选中（靠 Rosetta 等兼容层），
        // 不要误报「无更新」
        let only_amd64 = ReleaseInfo {
            version: "1.0.650".to_string(),
            tag: "v1.0.650".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            sha256sums: None,
            assets: vec![AssetInfo {
                name: "sinocode-macos-amd64.tar.gz".to_string(),
                browser_download_url: "https://example.com/mac-amd64".to_string(),
                size: 1024,
            }],
        };
        assert_eq!(
            find_platform_asset_for(&only_amd64, "macos", "aarch64")
                .expect("只有 amd64 包时 arm64 也应放宽选中")
                .name,
            "sinocode-macos-amd64.tar.gz"
        );
    }

    /// 回归（2026-11-18）：旧 `find_platform_asset` 第三轮回退用
    /// `name.contains("sinocode")`，macOS/Linux 上遇到只有 Windows 包的 release
    /// 会选中 `SinoCode_CLI_*_win64.zip`——装错平台。现在必须报错。
    #[test]
    fn test_find_platform_asset_rejects_other_platform_generic() {
        let release = ReleaseInfo {
            version: "1.0.600".to_string(),
            tag: "v1.0.600".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            sha256sums: None,
            assets: vec![
                AssetInfo {
                    name: "SinoCode_CLI_1.0.600_win64.zip".to_string(),
                    browser_download_url: "https://example.com/zip".to_string(),
                    size: 1024,
                },
                AssetInfo {
                    name: "SinoCode_1.0.600_x64-setup.exe".to_string(),
                    browser_download_url: "https://example.com/setup".to_string(),
                    size: 2048,
                },
            ],
        };

        assert!(
            find_platform_asset_for(&release, "macos", "aarch64").is_err(),
            "只有 Windows 包时 macOS 不得选中 win64.zip"
        );
        assert!(
            find_platform_asset_for(&release, "linux", "x86_64").is_err(),
            "只有 Windows 包时 Linux 不得选中 win64.zip"
        );
        assert!(
            find_platform_asset_for(&release, "windows", "x86_64").is_ok(),
            "Windows 本身必须能选中"
        );
    }

    /// 回归：macOS 的 GUI 安装器（.dmg）不是 CLI 更新 payload；
    /// 只有 dmg 时 CLI 必须判定「没有可安装包」。
    #[test]
    fn test_gui_installer_is_not_cli_payload() {
        let release = ReleaseInfo {
            version: "1.0.600".to_string(),
            tag: "v1.0.600".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            sha256sums: None,
            assets: vec![
                AssetInfo {
                    name: "SinoCode_1.0.600_aarch64.dmg".to_string(),
                    browser_download_url: "https://example.com/dmg".to_string(),
                    size: 1024,
                },
                AssetInfo {
                    name: "SinoCode_1.0.600_amd64.AppImage".to_string(),
                    browser_download_url: "https://example.com/appimage".to_string(),
                    size: 2048,
                },
            ],
        };
        assert!(find_platform_asset_for(&release, "macos", "aarch64").is_err());
        assert!(find_platform_asset_for(&release, "linux", "x86_64").is_err());
    }

    /// 核心回归（用户 2026-11-18 指出）：新版本只发 Windows 包时，
    /// macOS 用户必须看到**自己平台**能装的最高版本（这里是 1.0.598），
    /// 而不是被提示 1.0.600（装不上）。Linux 完全没包时不提示。
    #[test]
    fn test_pick_latest_installable_release_filters_by_platform() {
        let releases: Vec<serde_json::Value> = vec![
            serde_json::json!({
                "tag_name": "v1.0.598",
                "assets": [
                    {"name": "SinoCode_CLI_1.0.598_win64.zip", "browser_download_url": "https://x/w598"},
                    {"name": "SinoCode_CLI_1.0.598_macos.tar.gz", "browser_download_url": "https://x/m598"}
                ]
            }),
            serde_json::json!({
                "tag_name": "v1.0.600",
                "assets": [
                    {"name": "SinoCode_CLI_1.0.600_win64.zip", "browser_download_url": "https://x/w600"},
                    {"name": "SinoCode_1.0.600_x64-setup.exe", "browser_download_url": "https://x/s600"}
                ]
            }),
        ];

        let win = pick_latest_installable_release(&releases, "windows", "x86_64", false)
            .expect("Windows 应看到 1.0.600");
        assert_eq!(win["tag_name"].as_str().unwrap(), "v1.0.600");

        let mac = pick_latest_installable_release(&releases, "macos", "aarch64", false)
            .expect("macOS 应回退到 1.0.598");
        assert_eq!(
            mac["tag_name"].as_str().unwrap(),
            "v1.0.598",
            "只有 Windows 包的更高版本必须被跳过，不能提示装不上的版本"
        );

        assert!(
            pick_latest_installable_release(&releases, "linux", "x86_64", false).is_none(),
            "没有任何 Linux 包时不得提示可升级"
        );
    }

    /// 全部 release 都带本平台包时，仍按版本号取最高（不被过滤逻辑打乱）。
    #[test]
    fn test_pick_latest_installable_release_keeps_max_version() {
        let releases: Vec<serde_json::Value> = vec![
            serde_json::json!({
                "tag_name": "v1.0.600",
                "assets": [{"name": "SinoCode_CLI_1.0.600_macos.tar.gz", "browser_download_url": "https://x/a"}]
            }),
            serde_json::json!({
                "tag_name": "v1.0.598",
                "assets": [{"name": "SinoCode_CLI_1.0.598_macos.tar.gz", "browser_download_url": "https://x/b"}]
            }),
        ];
        let best = pick_latest_installable_release(&releases, "macos", "x86_64", false).unwrap();
        assert_eq!(best["tag_name"].as_str().unwrap(), "v1.0.600");
    }

    #[test]
    fn test_find_sha256_asset() {
        let release = ReleaseInfo {
            version: "1.0.0".to_string(),
            tag: "v1.0.0".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            sha256sums: None,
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
            sha256sums: None,
            assets: vec![AssetInfo {
                name: "sinocode.exe".to_string(),
                browser_download_url: "https://example.com/exe".to_string(),
                size: 1024,
            }],
        };

        let result = find_sha256_asset(&release, "sinocode.exe");
        assert!(result.is_none());
    }

    /// 回归（2026-11-18）：Gitee `GET /releases` 对附件返回 `size: null`
    /// （反序列化为 0）。旧实现 `downloaded >= asset.size` 在 size==0 时对任何
    /// 残留临时文件都成立，会把截断/损坏的包当成「已完整下载」直接复用；
    /// SHA256 校验行若缺失还会跳过校验，损坏 payload 被 staged、重启写进 exe。
    /// size 不可信时必须全新下载（File::create 截断），不得复用缓存。
    #[test]
    fn test_decide_download_cache_gitee_null_size_never_reuses() {
        // size=0（Gitee null）：无论本地残留多少字节，一律 Restart
        assert_eq!(
            decide_download_cache(14_906_167, 0),
            DownloadCacheDecision::Restart,
            "size=0 时残留完整文件也不得复用（可能是上一次被掐断的坏包）"
        );
        assert_eq!(decide_download_cache(1, 0), DownloadCacheDecision::Restart);
        assert_eq!(decide_download_cache(0, 0), DownloadCacheDecision::Restart);
    }

    #[test]
    fn test_decide_download_cache_trusted_size() {
        // 期望大小可信时：完整→复用、部分→续传、空→重下
        assert_eq!(
            decide_download_cache(14_906_167, 14_906_167),
            DownloadCacheDecision::UseComplete
        );
        assert_eq!(
            decide_download_cache(5_000_000, 14_906_167),
            DownloadCacheDecision::Resume(5_000_000)
        );
        assert_eq!(
            decide_download_cache(0, 14_906_167),
            DownloadCacheDecision::Restart
        );
        // 本地超过期望（异常残留）也当完整复用，交给后续 SHA256 兜底
        assert_eq!(
            decide_download_cache(15_000_000, 14_906_167),
            DownloadCacheDecision::UseComplete
        );
    }

    /// 下载缓存目录必须持久化（不随 Windows 临时目录清理丢失）
    #[test]
    fn test_download_cache_dir_is_persistent_not_temp() {
        let dir = download_cache_dir();
        assert!(
            dir.ends_with(Path::new("sinocode").join("updates")),
            "缓存目录应在 <data_local_dir>/sinocode/updates 下，got: {dir:?}"
        );
        assert_ne!(
            dir,
            std::env::temp_dir().join("sinocode_update"),
            "不能落在会被清理的临时目录"
        );
    }

    #[test]
    fn test_payload_kind_detects_archives() {
        assert_eq!(
            payload_kind("sinocode-windows-x86_64.zip"),
            PayloadKind::Zip
        );
        assert_eq!(
            payload_kind("sinocode-linux-amd64.tar.gz"),
            PayloadKind::Tar
        );
        assert_eq!(
            payload_kind("sinocode-macos-arm64.tar.gz"),
            PayloadKind::Tar
        );
        assert_eq!(payload_kind("pkg.tgz"), PayloadKind::Tar);
        assert_eq!(payload_kind("pkg.tar.xz"), PayloadKind::Tar);
        assert_eq!(payload_kind("pkg.tar.bz2"), PayloadKind::Tar);
        assert_eq!(
            payload_kind("sinocode-windows-x86_64.exe"),
            PayloadKind::BareBinary
        );
        assert_eq!(
            payload_kind("SINOCODE-LINUX-AMD64.TAR.GZ"),
            PayloadKind::Tar
        );
    }

    #[test]
    fn test_staged_main_name_platform_fallback() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(staged_main_name(dir.path()), None);
        std::fs::write(dir.path().join("payload.bin"), b"x").unwrap();
        assert_eq!(staged_main_name(dir.path()), Some("payload.bin"));
        std::fs::write(dir.path().join("sinocode"), b"x").unwrap();
        assert_eq!(staged_main_name(dir.path()), Some("sinocode"));
        std::fs::write(dir.path().join("sinocode.exe"), b"x").unwrap();
        assert_eq!(staged_main_name(dir.path()), Some("sinocode.exe"));
    }

    /// 回归（POSIX 自动更新损坏）：GitHub 的 POSIX 资产是 tar.gz（内含 sinocode/sino），
    /// 必须解包出主程序，而不是把压缩包字节当裸二进制落位。用系统 tar 打包/解包，
    /// Windows 上经 System32 bsdtar 同样可跑。
    #[test]
    fn test_extract_tar_to_extracts_tar_gz() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("sinocode"), b"#!/bin/sh\necho new\n").unwrap();
        std::fs::write(src.join("sino"), b"#!/bin/sh\nexec sinocode \"$@\"\n").unwrap();
        let archive = dir.path().join("pkg.tar.gz");
        #[cfg(target_os = "windows")]
        let tar = {
            let system_root =
                std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
            Path::new(&system_root).join("System32").join("tar.exe")
        };
        #[cfg(not(target_os = "windows"))]
        let tar = PathBuf::from("tar");
        let out = std::process::Command::new(&tar)
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .arg("sinocode")
            .arg("sino")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tar 打包失败: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        extract_tar_to(&archive, &dest).unwrap();
        assert_eq!(
            std::fs::read(dest.join("sinocode")).unwrap(),
            b"#!/bin/sh\necho new\n"
        );
        assert!(dest.join("sino").is_file());
        assert_eq!(staged_main_name(&dest), Some("sinocode"));
    }

    fn test_asset(url: &str, size: u64) -> AssetInfo {
        AssetInfo {
            name: "sinocode-test.bin".to_string(),
            browser_download_url: url.to_string(),
            size,
        }
    }

    /// 回归：chunk 中途断开（error decoding response body）时自动重试，
    /// 第二轮带 Range 从断点续传，最终得到完整文件。
    #[tokio::test]
    async fn test_download_resumes_after_chunk_interruption() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body: &'static [u8] = b"0123456789";

        let server = tokio::spawn(async move {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if i == 0 {
                    // 声明 10 字节，只发 4 字节即断开
                    sock.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                    sock.write_all(&body[..4]).await.unwrap();
                } else {
                    assert!(
                        req.to_lowercase().contains("range: bytes=4-"),
                        "第二轮必须带 Range 续传，got: {req}"
                    );
                    sock.write_all(
                        b"HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nContent-Range: bytes 4-9/10\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                    sock.write_all(&body[4..]).await.unwrap();
                }
                sock.flush().await.unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let asset = test_asset(&format!("http://{addr}/sinocode-test.bin"), 10);
        let path = download_asset_to_dir(&asset, "1.0.999", None, dir.path())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        server.await.unwrap();
    }

    /// 回归：服务器忽略 Range 返回 200 全量内容时必须截断重写，
    /// 不能把完整响应追加到旧数据后（否则文件变成 4+10 字节损坏）。
    #[tokio::test]
    async fn test_download_restarts_when_server_ignores_range() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body: &'static [u8] = b"0123456789";

        let server = tokio::spawn(async move {
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await.unwrap();
                if i == 0 {
                    sock.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                    sock.write_all(&body[..4]).await.unwrap();
                } else {
                    // 忽略 Range，返回 200 全量
                    sock.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                    sock.write_all(body).await.unwrap();
                }
                sock.flush().await.unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let asset = test_asset(&format!("http://{addr}/sinocode-test.bin"), 10);
        let path = download_asset_to_dir(&asset, "1.0.998", None, dir.path())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), body);
        server.await.unwrap();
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
        assert!(verify_sha256_file(&file_path, &expected, "test.bin").is_ok());

        // 验证失败
        assert!(verify_sha256_file(&file_path, "deadbeef", "test.bin").is_err());
    }

    /// 回归（v1.0.580/581 自动更新从未成功的根因）：publish.ps1 上传的
    /// SHA256SUMS.txt 是**两行**（NSIS 安装包在前、CLI zip 在后）。旧实现拿
    /// 整段文本的第一个 token 当期望哈希，zip 永远对上安装包的哈希 → 校验
    /// 必失败。必须按附件名选行。
    #[test]
    fn test_verify_sha256_multiline_sums_picks_matching_line() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("SinoCode_CLI_1.0.999_win64.zip");
        std::fs::write(&zip_path, b"zip bytes").unwrap();
        let mut hasher = Sha256::new();
        hasher.update(b"zip bytes");
        let zip_hash = format!("{:x}", hasher.finalize());
        // 第一行是别的文件（安装包）的哈希——旧实现会错拿这一行
        let sums = format!(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  SinoCode_1.0.999_x64-setup.exe\n{zip_hash}  SinoCode_CLI_1.0.999_win64.zip\n"
        );
        assert!(
            verify_sha256_file(&zip_path, &sums, "SinoCode_CLI_1.0.999_win64.zip").is_ok(),
            "多行 SHA256SUMS 必须按附件名选行"
        );
        // 大小写不敏感 + sha256sum 二进制模式的 `*` 前缀 + 路径前缀
        let sums_star = format!(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  setup.exe\n{}  *dist/SinoCode_CLI_1.0.999_win64.zip\n",
            zip_hash.to_uppercase()
        );
        assert!(
            verify_sha256_file(&zip_path, &sums_star, "SinoCode_CLI_1.0.999_win64.zip").is_ok()
        );
        // 清单里没有本附件的行 → 报错（不能拿别的文件的哈希硬比）
        let sums_other = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  other.exe\nbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  another.bin\n";
        assert!(
            verify_sha256_file(&zip_path, sums_other, "SinoCode_CLI_1.0.999_win64.zip").is_err()
        );
        // 单哈希 .sha256 文件（带/不带文件名后缀）仍兼容
        assert!(verify_sha256_file(&zip_path, &zip_hash, "SinoCode_CLI_1.0.999_win64.zip").is_ok());
        assert!(verify_sha256_file(
            &zip_path,
            &format!("{zip_hash}  SinoCode_CLI_1.0.999_win64.zip"),
            "SinoCode_CLI_1.0.999_win64.zip"
        )
        .is_ok());
    }

    /// 回归：真实发布的 Windows 附件是「NSIS setup.exe + CLI win64.zip」，
    /// Gitee 附件序里 setup.exe 在前。旧实现按平台关键词命中即返回，会把
    /// 安装器当更新 payload（staging 落位后下次启动弹安装向导而非运行 CLI）。
    #[test]
    fn test_find_platform_asset_prefers_portable_zip_over_nsis_setup() {
        let release = ReleaseInfo {
            version: "1.0.999".to_string(),
            tag: "v1.0.999".to_string(),
            url: "https://example.com".to_string(),
            notes: "".to_string(),
            sha256sums: None,
            assets: vec![
                AssetInfo {
                    name: "SinoCode_1.0.999_x64-setup.exe".to_string(),
                    browser_download_url: "https://example.com/setup".to_string(),
                    size: 20_000_000,
                },
                AssetInfo {
                    name: "SinoCode_CLI_1.0.999_win64.zip".to_string(),
                    browser_download_url: "https://example.com/zip".to_string(),
                    size: 13_000_000,
                },
                AssetInfo {
                    name: "SHA256SUMS.txt".to_string(),
                    browser_download_url: "https://example.com/sums".to_string(),
                    size: 200,
                },
            ],
        };
        let asset =
            find_platform_asset_for(&release, "windows", "x86_64").expect("Windows 应找到平台附件");
        assert_eq!(asset.name, "SinoCode_CLI_1.0.999_win64.zip");
        // 任何平台都绝不能选安装器/校验和
        assert!(!asset.name.to_lowercase().contains("setup"));
        assert!(!asset.name.ends_with(".txt"));
    }

    #[test]
    fn test_pick_latest_release_ignores_gitee_order() {
        // 复现 Gitee /releases 的真实顺序：v1.0.430 排在 v1.0.431 前面。
        // 两个版本都带 Windows CLI 包，确保过滤逻辑不打乱「取最高版本」。
        let assets = |v: &str| {
            vec![serde_json::json!({
                "name": format!("SinoCode_CLI_{v}_win64.zip"),
                "browser_download_url": "https://x/zip"
            })]
        };
        let releases: Vec<serde_json::Value> = vec![
            serde_json::json!({"tag_name": "v1.0.430", "created_at": "2026-10-05T15:32:30+08:00", "assets": assets("1.0.430")}),
            serde_json::json!({"tag_name": "v1.0.431", "created_at": "2026-10-05T20:40:22+08:00", "assets": assets("1.0.431")}),
        ];
        let latest = pick_latest_installable_release(&releases, "windows", "x86_64", false)
            .expect("应有 release");
        assert_eq!(latest["tag_name"].as_str().unwrap(), "v1.0.431");

        // 乱序 + 三版本
        let mixed: Vec<serde_json::Value> = vec![
            serde_json::json!({"tag_name": "v1.0.429", "assets": assets("1.0.429")}),
            serde_json::json!({"tag_name": "v1.0.431", "assets": assets("1.0.431")}),
            serde_json::json!({"tag_name": "v1.0.430", "assets": assets("1.0.430")}),
        ];
        assert_eq!(
            pick_latest_installable_release(&mixed, "windows", "x86_64", false).unwrap()
                ["tag_name"]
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
            serde_json::json!({"tag_name": "v1.0.432", "assets": assets("1.0.432")}),
        ];
        assert_eq!(
            pick_latest_installable_release(&with_placeholder, "windows", "x86_64", false).unwrap()
                ["tag_name"]
                .as_str()
                .unwrap(),
            "v1.0.432"
        );
        assert!(pick_latest_installable_release(&[], "windows", "x86_64", false).is_none());
    }

    /// 空 GITHUB_TOKEN 不得屏蔽有效的 GITHUB_PAT（CI 常注入空变量）。
    #[test]
    fn test_pick_github_token_empty_token_falls_back_to_pat() {
        assert_eq!(
            pick_github_token(Some(String::new()), Some("pat".into())),
            "pat"
        );
        assert_eq!(
            pick_github_token(Some("  ".into()), Some("pat".into())),
            "pat"
        );
        assert_eq!(
            pick_github_token(Some("tok".into()), Some("pat".into())),
            "tok"
        );
        assert_eq!(pick_github_token(None, None), "");
    }

    /// 回归（2026-12-13 审计）：预发布 tag 默认不得作为更新候选；同版本 rc
    /// 也绝不能压过正式版（旧实现 `compare_versions_simple` 把 "1.0.0-rc.5"
    /// 解析成 [1,0,5]，误判为比 1.0.0 新）。
    #[test]
    fn test_pick_latest_installable_release_skips_prerelease_by_default() {
        let assets = |v: &str| {
            vec![serde_json::json!({
                "name": format!("SinoCode_CLI_{v}_win64.zip"),
                "browser_download_url": "https://x/zip"
            })]
        };
        let releases: Vec<serde_json::Value> = vec![
            serde_json::json!({"tag_name": "v1.0.601-rc.1", "assets": assets("1.0.601-rc.1")}),
            serde_json::json!({"tag_name": "v1.0.600", "assets": assets("1.0.600")}),
        ];
        let best = pick_latest_installable_release(&releases, "windows", "x86_64", false)
            .expect("应有正式版候选");
        assert_eq!(best["tag_name"].as_str().unwrap(), "v1.0.600");
        let best_pre = pick_latest_installable_release(&releases, "windows", "x86_64", true)
            .expect("显式开启预发布时应选 rc");
        assert_eq!(best_pre["tag_name"].as_str().unwrap(), "v1.0.601-rc.1");
        assert!(!is_newer_version("1.0.0-rc.5", "1.0.0"));
    }

    /// 翻页 URL 必须显式携带 page 与 per_page=100（旧 CLI 固定 per_page=20
    /// 只取一页，分平台过滤后可能看不到本平台的最新包）。
    #[test]
    fn test_releases_page_url_params() {
        let url = releases_page_url("", 2);
        assert!(url.contains("per_page=100"));
        assert!(url.contains("page=2"));
        assert!(!url.contains("access_token"));
        let url = releases_page_url("tok", 1);
        assert!(url.contains("access_token=tok"));
        assert!(url.contains("per_page=100"));
    }

    /// 回归（2026-11-18 用户实测）：Gitee API 匿名请求被限流（403 Rate Limit
    /// Exceeded），旧实现静默 `Ok(None)` → 没有 GITEE_TOKEN 的 TUI 永远收不到
    /// 更新提示。匿名兜底改从 tags.atom 取版本列表，必须能解析出降序版本号。
    #[test]
    fn test_parse_versions_from_atom() {
        // 真实 atom 形态：feed 标题 + 若干 entry 的 <title>vX.Y.Z</title>
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Releases&amp;Tags from sinocode</title>
  <entry>
    <title>v1.0.583</title>
  </entry>
  <entry>
    <title>v1.0.585</title>
  </entry>
  <entry>
    <title>v1.0.584</title>
  </entry>
  <entry>
    <title>latest</title>
  </entry>
</feed>"#;
        assert_eq!(
            parse_versions_from_atom(xml),
            vec!["v1.0.585", "v1.0.584", "v1.0.583"],
            "必须解析出版本号、按降序排列、忽略 feed 标题与占位 tag"
        );

        // 空/畸形输入不 panic
        assert!(parse_versions_from_atom("").is_empty());
        assert!(parse_versions_from_atom("<title></title>").is_empty());
        assert!(parse_versions_from_atom("<title>v1.x</title>").is_empty());
    }

    /// 匿名兜底从 SHA256SUMS.txt 反推附件清单：文件名 + 按 Gitee 附件路径
    /// 拼出的下载 URL（清单本身不含 URL）。兼容 `*` 前缀与路径前缀。
    #[test]
    fn test_assets_from_sums() {
        let sums = "aaaa  SinoCode_CLI_1.0.585_win64.zip\nbbbb  SinoCode_1.0.585_x64-setup.exe\ncccc  *dist/SinoCode_CLI_1.0.585_macos.tar.gz\n";
        let assets = assets_from_sums("v1.0.585", sums);
        assert_eq!(assets.len(), 3);
        assert_eq!(assets[0].name, "SinoCode_CLI_1.0.585_win64.zip");
        assert_eq!(
            assets[0].browser_download_url,
            "https://gitee.com/chydroid/sinocode/releases/download/v1.0.585/SinoCode_CLI_1.0.585_win64.zip"
        );
        assert_eq!(
            assets[0].size, 0,
            "兜底路径拿不到 size，保持 0（staging 会全量下载）"
        );
        // `*` 前缀 + 路径前缀都要去掉，只留文件名
        assert_eq!(assets[2].name, "SinoCode_CLI_1.0.585_macos.tar.gz");
        assert!(assets_from_sums("v1.0.585", "").is_empty());
    }

    /// 匿名兜底的选择语义必须与 API 路径一致：平台可安装才返回。
    #[test]
    fn test_release_from_sums_platform_filter() {
        let sums = "aaaa  SinoCode_CLI_1.0.585_win64.zip\nbbbb  SinoCode_1.0.585_x64-setup.exe\n";
        let info = release_from_sums("v1.0.585", sums);
        assert_eq!(info.version, "1.0.585");
        assert_eq!(info.tag, "v1.0.585");
        assert!(
            find_platform_asset_for(&info, "windows", "x86_64").is_ok(),
            "Windows 必须能从兜底清单里选中 CLI zip"
        );
        assert!(
            find_platform_asset_for(&info, "macos", "aarch64").is_err(),
            "只有 Windows 包时 macOS 不得判定可安装"
        );
    }

    /// 兜底候选过滤：只保留比当前版本新的（降序 + 上限），避免为老用户
    /// 逐个拉取大量 SHA256SUMS。
    #[test]
    fn test_anon_fallback_candidate_filter() {
        let xml = r#"<feed>
  <title>Releases&amp;Tags from sinocode</title>
  <entry><title>v1.0.590</title></entry>
  <entry><title>v1.0.585</title></entry>
  <entry><title>v1.0.583</title></entry>
  <entry><title>v1.0.582</title></entry>
</feed>"#;
        let candidates: Vec<String> = parse_versions_from_atom(xml)
            .into_iter()
            .filter(|tag| compare_versions_simple(tag, "1.0.583"))
            .take(ANON_FALLBACK_MAX_TAGS)
            .collect();
        assert_eq!(candidates, vec!["v1.0.590", "v1.0.585"]);
    }

    /// 真实网络冒烟（默认 `#[ignore]`，手动跑：
    /// `cargo test -p sinocode-cli --bin sinocode live_check_update_fallback -- --ignored --nocapture`）。
    ///
    /// 验证匿名 API 被限流（403）时，兜底能从 tags.atom + SHA256SUMS 找到
    /// 比 1.0.583 高的可安装版本。CI 不跑（依赖外网与 Gitee 限流状态）。
    #[test]
    #[ignore]
    fn live_check_update_fallback() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let client = reqwest::Client::builder()
            .user_agent("sinocode")
            .timeout(Duration::from_secs(30))
            .build()
            .expect("client");
        // 显式不设 token：模拟普通用户（匿名限流）场景
        let prev = std::env::var("GITEE_TOKEN").ok();
        std::env::remove_var("GITEE_TOKEN");
        let result = rt.block_on(check_for_updates_via_atom(&client, "1.0.583"));
        if let Some(v) = prev {
            std::env::set_var("GITEE_TOKEN", v);
        }
        let found = result.expect("兜底不应报错").expect("1.0.583 应能发现更新");
        assert!(
            compare_versions_simple(&found.version, "1.0.583"),
            "兜底发现的版本必须高于当前版本，实际: {}",
            found.version
        );
        assert!(
            find_platform_asset_for(&found, "windows", "x86_64").is_ok(),
            "兜底构造的资产清单必须能通过平台过滤"
        );
        println!(
            "live fallback OK: 发现 v{}，附件 {} 个",
            found.version,
            found.assets.len()
        );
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
    fn test_is_newer_version_prerelease_numeric_suffix() {
        // 同类预发布标签必须按数字后缀比较：rc10 > rc2（字符串序会得出相反结论）
        assert!(is_newer_version("1.0.0-rc10", "1.0.0-rc2"));
        assert!(is_newer_version("1.0.0-beta10", "1.0.0-beta2"));
        assert!(!is_newer_version("1.0.0-rc2", "1.0.0-rc10"));
        // 标签等级仍优先于数字：rc1 > beta99
        assert!(is_newer_version("1.0.0-rc1", "1.0.0-beta99"));
        // 正式版仍高于任何预发布
        assert!(is_newer_version("1.0.0", "1.0.0-rc10"));
        assert!(!is_newer_version("1.0.0-rc10", "1.0.0"));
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

    // ── staging / apply 回归（2026-11-17 自动安装：TUI/REPL 打开期间安装、重启应用）──

    /// POSIX 分支写盘失败必须返回 None（与 Windows 分支口径对齐）。旧实现
    /// 失败只 warn 却继续走到函数尾部 `Some(version)`，误报「已应用更新」。
    /// 用源码契约锁定：失败 warn 分支之后必须紧跟 return None。
    #[test]
    fn posix_apply_failure_returns_none() {
        let src = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/updater.rs"));
        // 拼接构造 needle 防自指：include_str! 读整个文件，含本测试。
        let warn = [
            "pending 更新 v{version} 应用失败（copy/rename 均失败）",
            "，保留 staging",
        ]
        .concat();
        let ret = ["return", " None;"].concat();
        let start = src.find(&warn).expect("POSIX 失败 warn 分支应存在");
        // 按字符取窗口，避免中文字符的字节边界 panic。
        let window: String = src[start..].chars().take(400).collect();
        assert!(
            window.contains(&ret),
            "POSIX 写盘失败分支必须 return None，不能误报已应用"
        );
    }

    fn make_fake_exe_dir() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = dir.path().join("sinocode.exe");
        std::fs::write(&exe, "OLD-EXE-BYTES").expect("write old exe");
        (dir, exe)
    }

    fn stage_version(
        exe_dir: &std::path::Path,
        version: &str,
        source_exe: Option<&std::path::Path>,
    ) {
        let ver_dir = exe_dir.join(PENDING_DIR_NAME).join(version);
        std::fs::create_dir_all(&ver_dir).expect("mkdir staging");
        std::fs::write(ver_dir.join("sinocode.exe"), "NEW-EXE-BYTES").expect("write staged exe");
        std::fs::write(ver_dir.join("version.txt"), version).expect("write version.txt");
        if let Some(src) = source_exe {
            std::fs::write(
                ver_dir.join("source_exe.txt"),
                src.to_string_lossy().as_ref(),
            )
            .expect("write source");
        }
    }

    #[test]
    fn test_apply_pending_update_at_replaces_exe() {
        let (_dir, exe) = make_fake_exe_dir();
        let exe_dir = exe.parent().unwrap();
        let source = std::fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
        stage_version(exe_dir, "1.0.999", Some(&source));

        let applied = apply_pending_update_at(&exe).expect("应应用 pending 安装");
        assert_eq!(applied, "1.0.999");
        assert_eq!(
            std::fs::read_to_string(&exe).expect("read exe"),
            "NEW-EXE-BYTES"
        );
        // staging 已清理
        assert!(!exe_dir.join(PENDING_DIR_NAME).exists());
        // 生产环境中旧 exe 被在跑进程持有句柄，.old-* 残留到进程退出（下次启动清理）；
        // 测试里旧文件无句柄，清理循环会删净——两种形态都合法，不断言其存在与否。
    }

    /// 升级包内含 `sino.exe` 时，apply 必须把它也落到 exe 同目录：
    /// 老用户只走自动更新也能获得短命令别名。Windows-only——POSIX 分支
    /// 不走 zip staging（发布 zip 仅 Windows 便携包）。
    #[test]
    #[cfg(target_os = "windows")]
    fn test_apply_pending_update_at_installs_sino_alias() {
        let (_dir, exe) = make_fake_exe_dir();
        let exe_dir = exe.parent().unwrap();
        let source = std::fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
        stage_version(exe_dir, "1.0.997", Some(&source));
        let ver_dir = exe_dir.join(PENDING_DIR_NAME).join("1.0.997");
        std::fs::write(ver_dir.join("sino.exe"), "NEW-SINO-BYTES").expect("write staged sino");
        // 旧别名已存在（模拟从旧版本升级），也必须被新版转发器替换。
        std::fs::write(exe_dir.join("sino.exe"), "OLD-SINO-BYTES").expect("write old sino");

        assert_eq!(apply_pending_update_at(&exe), Some("1.0.997".to_string()));
        assert_eq!(
            std::fs::read_to_string(exe_dir.join("sino.exe")).expect("read sino"),
            "NEW-SINO-BYTES"
        );
    }

    #[test]
    fn test_apply_pending_update_at_source_mismatch_skips_and_cleans() {
        let (_dir, exe) = make_fake_exe_dir();
        let exe_dir = exe.parent().unwrap();
        // source_exe 指向别的安装位置 → 错配 pending，必须跳过并清理
        stage_version(
            exe_dir,
            "1.0.998",
            Some(std::path::Path::new("C:/elsewhere/sinocode.exe")),
        );

        assert_eq!(apply_pending_update_at(&exe), None);
        assert!(
            !exe_dir.join(PENDING_DIR_NAME).exists(),
            "错配 staging 应被清理"
        );
        assert_eq!(
            std::fs::read_to_string(&exe).expect("read exe"),
            "OLD-EXE-BYTES"
        );
    }

    #[test]
    fn test_apply_pending_update_no_staging_is_none() {
        let (_dir, exe) = make_fake_exe_dir();
        assert_eq!(apply_pending_update_at(&exe), None);
    }

    #[test]
    fn test_apply_pending_update_picks_highest_version() {
        let (_dir, exe) = make_fake_exe_dir();
        let exe_dir = exe.parent().unwrap();
        let source = std::fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
        stage_version(exe_dir, "1.0.579", Some(&source));
        stage_version(exe_dir, "1.0.580", Some(&source));
        // 高版本的主程序内容不同，验证取的是 1.0.580
        std::fs::write(
            exe_dir
                .join(PENDING_DIR_NAME)
                .join("1.0.580")
                .join("sinocode.exe"),
            "NEWEST-BYTES",
        )
        .expect("overwrite staged 580");

        let applied = apply_pending_update_at(&exe).expect("应应用最高版本");
        assert_eq!(applied, "1.0.580");
        assert_eq!(
            std::fs::read_to_string(&exe).expect("read exe"),
            "NEWEST-BYTES"
        );
    }

    // ── zip 解包（Windows：PowerShell 主路径 + System32 tar 回退）──

    /// 用 System32 bsdtar 造一个真 zip（`-a` 按后缀推断格式），
    /// 内含 sinocode.exe，供解包测试断言字节一致。
    #[cfg(target_os = "windows")]
    fn make_test_zip(dir: &Path) -> std::path::PathBuf {
        std::fs::write(dir.join("sinocode.exe"), b"FAKE-EXE-BYTES").unwrap();
        let zip = dir.join("pkg.zip");
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let tar = Path::new(&system_root).join("System32").join("tar.exe");
        let out = std::process::Command::new(&tar)
            .args(["-a", "-cf"])
            .arg(&zip)
            .arg("-C")
            .arg(dir)
            .arg("sinocode.exe")
            .output()
            .expect("启动 tar 造 zip");
        assert!(
            out.status.success(),
            "tar 造 zip 失败: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        zip
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_expand_archive_via_powershell_extracts_zip() {
        let dir = tempfile::tempdir().unwrap();
        let zip = make_test_zip(dir.path());
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        expand_archive_via_powershell(&zip, &dest).expect("PowerShell 解包应成功");
        assert_eq!(
            std::fs::read(dest.join("sinocode.exe")).unwrap(),
            b"FAKE-EXE-BYTES"
        );
    }

    #[test]
    #[cfg(target_os = "windows")]
    fn test_extract_zip_via_system_tar_extracts_zip() {
        let dir = tempfile::tempdir().unwrap();
        let zip = make_test_zip(dir.path());
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        extract_zip_via_system_tar(&zip, &dest).expect("System32 tar 解包应成功");
        assert_eq!(
            std::fs::read(dest.join("sinocode.exe")).unwrap(),
            b"FAKE-EXE-BYTES"
        );
    }

    /// 端到端走 extract_zip_to；目录名含空格与单引号，
    /// 覆盖 PowerShell 单引号转义（q()）与 tar 参数传递。
    #[test]
    #[cfg(target_os = "windows")]
    fn test_extract_zip_to_with_space_and_quote_in_path() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("it's a dir");
        std::fs::create_dir_all(&sub).unwrap();
        let zip = make_test_zip(&sub);
        let dest = sub.join("out put");
        std::fs::create_dir_all(&dest).unwrap();
        extract_zip_to(&zip, &dest).expect("解包应成功");
        assert_eq!(
            std::fs::read(dest.join("sinocode.exe")).unwrap(),
            b"FAKE-EXE-BYTES"
        );
    }

    /// 坏 zip 必须报错而非假成功：Expand-Archive 的非终止错误若不升级为
    /// 终止错误（-ErrorAction Stop），powershell 仍以 0 退出，会跳过 tar 回退。
    #[test]
    #[cfg(target_os = "windows")]
    fn test_extract_zip_to_invalid_zip_reports_both_paths() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("bad.zip");
        std::fs::write(&zip, b"not a zip").unwrap();
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let err = extract_zip_to(&zip, &dest).expect_err("坏 zip 必须失败");
        let msg = format!("{err:#}");
        assert!(msg.contains("Expand-Archive 失败"), "缺主路径错误: {msg}");
        assert!(msg.contains("tar 回退亦失败"), "缺回退错误: {msg}");
    }

    /// 两源合并：Gitee 落后、GitHub 更新时，合并列表应选 GitHub 的更高版本。
    #[test]
    fn test_merged_sources_pick_higher_version() {
        let mut merged = vec![serde_json::json!({
            "tag_name": "v1.0.600",
            "assets": [{"name": "SinoCode_CLI_1.0.600_win64.zip", "browser_download_url": "https://gitee.com/600", "size": 1}],
        })];
        merged.push(serde_json::json!({
            "tag_name": "v1.0.601",
            "assets": [{"name": "sinocode-windows-amd64.exe.zip", "browser_download_url": "https://github.com/601", "size": 2}],
        }));
        let best = pick_latest_installable_release(&merged, "windows", "x86_64", false)
            .expect("应有可安装 release");
        assert_eq!(best["tag_name"], "v1.0.601");
    }

    /// GitHub 的 Windows CLI 资产（sinocode-windows-amd64.exe.zip）必须能被平台过滤识别。
    #[test]
    fn test_github_windows_asset_is_installable() {
        let gh = vec![serde_json::json!({
            "tag_name": "v1.0.601",
            "assets": [
                {"name": "SinoCode_1.0.601_x64-setup.exe", "browser_download_url": "https://github.com/setup", "size": 3},
                {"name": "sinocode-windows-amd64.exe.zip", "browser_download_url": "https://github.com/zip", "size": 2},
            ],
        })];
        let best = pick_latest_installable_release(&gh, "windows", "x86_64", false)
            .expect("应识别 GitHub 资产");
        let info = ReleaseInfo {
            version: best["tag_name"]
                .as_str()
                .unwrap_or("")
                .trim_start_matches('v')
                .to_string(),
            tag: best["tag_name"].as_str().unwrap_or("").to_string(),
            url: String::new(),
            notes: String::new(),
            sha256sums: None,
            assets: assets_of(best),
        };
        let asset = find_platform_asset_for(&info, "windows", "x86_64").expect("应找到 CLI 包");
        assert_eq!(asset.name, "sinocode-windows-amd64.exe.zip");
    }

    #[test]
    fn test_github_releases_page_url_params() {
        let url = github_releases_page_url(2);
        assert!(
            url.contains("api.github.com/repos/chydroid/sinocode/releases"),
            "{url}"
        );
        assert!(url.contains("per_page=100"), "{url}");
        assert!(url.contains("page=2"), "{url}");
    }

    /// 匿名兜底结果要能无损转回 release JSON，否则与 GitHub 结果合并后会丢附件。
    #[test]
    fn test_release_info_to_value_roundtrip() {
        let info = ReleaseInfo {
            version: "1.0.601".to_string(),
            tag: "v1.0.601".to_string(),
            url: "https://gitee.com/x/releases/tag/v1.0.601".to_string(),
            notes: "notes".to_string(),
            sha256sums: None,
            assets: vec![AssetInfo {
                name: "a.zip".to_string(),
                browser_download_url: "https://gitee.com/a.zip".to_string(),
                size: 7,
            }],
        };
        let v = release_info_to_value(&info);
        assert_eq!(v["tag_name"], "v1.0.601");
        let back = assets_of(&v);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].name, "a.zip");
        assert_eq!(back[0].browser_download_url, "https://gitee.com/a.zip");
        assert_eq!(back[0].size, 7);
    }

    /// U2 回归：匿名兜底的 ReleaseInfo 必须随行携带 SHA256SUMS 文本，并无损
    /// 过 JSON 往返（check_for_updates 从合并列表重建 ReleaseInfo 的通道）。
    /// 旧实现把已下载的清单文本丢弃，staging 时 find_sha256_asset 在反推的
    /// 资产清单里找不到校验和文件（SHA256SUMS.txt 不含自身行），校验被静默跳过。
    #[test]
    fn test_anon_fallback_release_carries_sums_and_survives_roundtrip() {
        let sums = "aaaa  SinoCode_1.0.999_x64-setup.exe\nbbbb  SinoCode_CLI_1.0.999_win64.zip\n";
        let info = release_from_sums("v1.0.999", sums);
        assert_eq!(
            info.sha256sums.as_deref(),
            Some(sums),
            "兜底 ReleaseInfo 必须随行携带 sums 文本"
        );
        // 反推的资产清单里没有 SHA256SUMS.txt 自身 → 旧路径恒跳过校验
        assert!(
            find_sha256_asset(&info, "SinoCode_CLI_1.0.999_win64.zip").is_none(),
            "反推清单不含校验和文件（这正是需要随行文本的原因）"
        );
        // 随行文本按附件名选行可用
        assert_eq!(
            expected_sha256_for(
                info.sha256sums.as_deref().unwrap(),
                "SinoCode_CLI_1.0.999_win64.zip"
            ),
            Some("bbbb".to_string())
        );
        // JSON 往返不得丢 sums
        let v = release_info_to_value(&info);
        assert_eq!(
            v["sha256sums"].as_str(),
            Some(sums),
            "release_info_to_value 必须无损携带 sums"
        );
    }
}
