// =============================================================================
// SinoCode 自动更新模块
// =============================================================================
// 单一状态源设计：
//   仅靠 update_pending.json 一个文件标记更新状态，避免锁文件/多种状态打架。
//
// 下载落盘完成态：
//   下载到 .part 临时文件，HTTP 200 + 文件大小 + SHA256（拉同目录 SHA256SUMS.txt
//   按基名选行比对）校验通过后才 rename 为 .exe，防止“文件尚未完整写入就触发安装”。
//
// 外部安装引导（跨平台）：
//   所有复杂逻辑（自杀退出 → 拉起安装器）由各平台的独立引导脚本处理
//   （Windows: cmd 批处理；macOS/Linux: sh 脚本），Rust 端只负责：检查、下载、写标记、
//   启动脚本后退出。
//   安装走"正常图形化安装体验"，非静默命令行列式：
//     Windows → NSIS GUI 安装向导；macOS → 挂载 dmg 并打开 Finder；Linux → 运行 AppImage /
//     以系统软件中心安装 deb/rpm。
//
// 版本比较：
//   tag_name 形如 "v1.0.168" → 去掉 v 前缀后按 . 分割为 [major, minor, patch] 数字
// =============================================================================

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::Emitter;

/// Gitee 仓库（可硬编码，后续如需配置化再迁移）
const GITEE_OWNER: &str = "chydroid";
const GITEE_REPO: &str = "sinocode";

/// GitHub 镜像仓库：代码与 tag 由 Gitee 单向同步，release 由
/// `.github/workflows/release.yml` 在 tag 推送时构建发布。
const GITHUB_OWNER: &str = "chydroid";
const GITHUB_REPO: &str = "sinocode";

/// /releases 单页大小。Gitee /releases 按**创建时间升序**返回（最新在列表尾部）。
/// 旧实现固定 per_page=20：仓库 release 总数超过 20 后（v1.0.453 时已达 22 个），
/// 最新版本落在第 2 页，检查更新只能看到最旧的 20 个 → 永远提示「已是最新」。
/// （v1.0.453 检测不到 v1.0.455 的根因。）
const RELEASES_PER_PAGE: u32 = 100;
/// 翻页上限（防御性：100×5=500 个 release 封顶，正常远达不到）
const MAX_RELEASE_PAGES: u32 = 5;

/// 持久化更新目录名（位于用户本地数据目录下，不再是易被清理的临时目录）
const UPDATE_DIR_NAME: &str = "updates";

/// pending 标记文件名（放安装目录旁边，重启后可读取）
const PENDING_MARKER: &str = "update_pending.json";

/// 安装成功标记文件名。仅由安装引导脚本在**确认安装成功并启动新版后**写入，
/// 前端只在读到它时才提示"已成功更新"，避免自然失败时误报成功。
const SUCCESS_MARKER: &str = "update_success.json";

/// 安装失败标记文件名（v1.0.381）。引导脚本在确认"安装包退出码非 0 或文件未替换"时写入，
/// 前端据此明确提示"更新失败"，而不是静默回到旧版让用户误以为已更新。
const FAILED_MARKER: &str = "update_failed.json";

// =============================================================================
// 数据结构
// =============================================================================

/// 版本比较结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub body: String,
    /// EXE 资产下载 URL（GUI 安装包）
    pub exe_url: String,
    /// CLI zip 资产下载 URL
    pub cli_zip_url: String,
    /// 资产大小（字节），0 表示未知
    pub exe_size: u64,
    pub cli_zip_size: u64,
}

/// 下载进度事件（通过 tauri emit 推送到前端）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub percent: f64,
}

/// pending 标记内容
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePending {
    pub version: String,
    pub exe_path: String,
    pub exe_size: u64,
    /// 安装目录（用于静默安装）
    pub install_dir: String,
    /// 是否需要更新 GUI（安装包路径有效）
    pub need_gui: bool,
    pub need_cli: bool,
    pub cli_zip_path: String,
    pub cli_zip_size: u64,
    /// 创建时间戳（毫秒）
    pub created_at: u64,
}

// =============================================================================
// 版本解析与比较
// =============================================================================

fn parse_version(tag: &str) -> Option<Vec<u64>> {
    let t = tag.trim_start_matches('v');
    let parts: Vec<&str> = t.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    parts.iter().map(|p| p.parse::<u64>().ok()).collect()
}

/// `latest > current` → true
pub fn is_newer(current: &str, latest: &str) -> bool {
    let cur = match parse_version(current) {
        Some(v) => v,
        None => return false,
    };
    let lat = match parse_version(latest) {
        Some(v) => v,
        None => return false,
    };
    let n = cur.len().max(lat.len());
    for i in 0..n {
        let a = cur.get(i).copied().unwrap_or(0);
        let b = lat.get(i).copied().unwrap_or(0);
        if b > a {
            return true;
        }
        if b < a {
            return false;
        }
    }
    false
}

/// 更新决策（纯函数，供 `check_update` 复用且便于单测）。
///
/// 返回 `(选中 release, 最新 tag, 是否有更新)`；列表里没有可识别版本号、
/// 或没有任何版本带本平台 GUI 安装器时返回 `None`（→ 不提示升级）。
///
/// ## 为什么不能直接用 `releases.first()`
///
/// Gitee `GET /releases` 返回的顺序**不是**创建时间倒序。实测
/// `chydroid/sinocode`：
///
/// ```text
/// [0] v1.0.430  created_at=2026-10-05T15:32:30   ← 更早，却排在第 0 位
/// [1] v1.0.431  created_at=2026-10-05T20:40:22   ← 更新，却排在第 1 位
/// ```
///
/// 即「旧版在前、新版在后」。此前 `check_update` 直接取 `first()`，拿到的
/// 永远是列表里**最旧**的 release：
///
/// - 用户已装 v1.0.430 时，`is_newer("1.0.430", "v1.0.430")` 为 false
///   → 检查更新**永远提示「已是最新」**，v1.0.431 形同虚设（本例故障）。
/// - 落后两个以上版本的同理，还可能"倒退"到比当前更旧的 release。
///
/// 因此这里不依赖接口排序，自行比较版本号取最大者。
///
/// **平台形态感知**：只在「带当前 OS 可安装 GUI 安装器」的 release 里选最高
/// 版本。Windows 连续发版而 macOS/Linux 未跟上是常态；只看版本号会让
/// macOS 用户看到「发现新版本、可升级」，点下载才报「未找到 GUI 安装包资源」。
/// GUI 安装器与 CLI 便携包互不通用，这里只认前者。
pub fn decide_update_for_os<'a>(
    current_version: &str,
    releases: &'a [serde_json::Value],
    os: &str,
) -> Option<(&'a serde_json::Value, String, bool)> {
    let latest = pick_latest_installable_release(releases, os)?;
    let tag = latest["tag_name"].as_str()?.to_string();
    let update_available = is_newer(current_version, &tag);
    Some((latest, tag, update_available))
}

/// 该文件名是否为指定 OS 的 **GUI 安装器**。
///
/// 与 CLI 便携包严格区分：NSIS setup.exe / dmg / AppImage·deb·rpm 是 GUI 形态，
/// CLI 便携 zip 不是。自动更新在「检测」阶段就要用同一判定，否则会提示一个
/// 本平台没有安装器的版本。
pub fn is_gui_installer_for_os(name: &str, os: &str) -> bool {
    match os {
        "windows" => name.ends_with("setup.exe") && !name.contains("CLI"),
        "macos" => name.ends_with(".dmg"),
        "linux" => name.ends_with(".AppImage") || name.ends_with(".deb") || name.ends_with(".rpm"),
        _ => false,
    }
}

/// release 是否带指定 OS 的 GUI 安装器。
fn release_has_gui_installer(release: &serde_json::Value, os: &str) -> bool {
    release["assets"].as_array().is_some_and(|assets| {
        assets.iter().any(|a| {
            let name = a["name"].as_str().unwrap_or("");
            is_gui_installer_for_os(name, os)
        })
    })
}

/// 从 release 列表里挑出**版本号最高、且带指定 OS GUI 安装器**的那个。
///
/// 没有本平台安装器的 release 直接跳过（不是报错）：这样 v1.0.600 只发
/// Windows 安装包时，macOS 用户仍能看到 v1.0.598（若它有 dmg），而不是被
/// 提示到一个装不上的版本。全部都不适配时返回 `None` → 不提示升级。
pub fn pick_latest_installable_release<'a>(
    releases: &'a [serde_json::Value],
    os: &str,
) -> Option<&'a serde_json::Value> {
    let mut best: Option<&serde_json::Value> = None;
    for r in releases {
        let tag = r["tag_name"].as_str().unwrap_or("");
        // 版本号必须完整可解析：占位 tag（"latest"）与预发布 tag（"v1.0.601-rc.1"）
        // 一律跳过。预发布 tag 在 `is_newer` 里解析失败恒返回 false，一旦它先
        // 占住 best，后续正式版就永远无法替换 → 正式版更新被永久隐身。
        if parse_version(tag).is_none() {
            continue;
        }
        if !release_has_gui_installer(r, os) {
            continue;
        }
        let is_better = match best {
            None => true,
            Some(b) => is_newer(b["tag_name"].as_str().unwrap_or(""), tag),
        };
        if is_better {
            best = Some(r);
        }
    }
    best
}

// =============================================================================
// 路径帮助
// =============================================================================

/// 更新包与安装引导脚本的存放目录。
///
/// **不能放 `%TEMP%`**（旧实现 `temp_dir()/sinocode_update`）：Windows 11 的
/// 存储感知（Storage Sense）/ 清理工具会自动删除临时目录里的旧文件。用户
/// 自动下载完成、隔几个小时再点「立即安装并重启」时，安装包和引导脚本都已
/// 被清掉 → 安装失败（脚本找不到 setup，重启回旧版）。
///
/// 改放用户本地数据目录（Windows: `%LOCALAPPDATA%\sinocode\updates`，
/// macOS: `~/Library/Application Support/sinocode/updates`，
/// Linux: `~/.local/share/sinocode/updates`），不受临时文件清理影响。
pub fn get_update_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("sinocode")
        .join(UPDATE_DIR_NAME)
}

/// pending 标记放安装目录旁边：
/// 安装目录可在 Windows 注册表 HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{GUID}
/// 查到，但更简单的方式是：让前端在 install_update 时传入 install_dir。
pub fn get_pending_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join(PENDING_MARKER)
}

/// 安装成功标记路径（与 pending 同目录）
pub fn get_success_marker_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join(SUCCESS_MARKER)
}

/// 安装失败标记路径
pub fn get_failed_marker_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join(FAILED_MARKER)
}

// =============================================================================
// check_update：查 Gitee latest release
// =============================================================================

/// 构造第 `page` 页的 /releases 请求 URL（拆出便于单测断言参数）。
fn releases_page_url(token: &str, page: u32) -> String {
    let page_q = format!("page={}&per_page={}", page, RELEASES_PER_PAGE);
    if token.is_empty() {
        format!(
            "https://gitee.com/api/v5/repos/{}/{}/releases?{}",
            GITEE_OWNER, GITEE_REPO, page_q
        )
    } else {
        format!(
            "https://gitee.com/api/v5/repos/{}/{}/releases?access_token={}&{}",
            GITEE_OWNER, GITEE_REPO, token, page_q
        )
    }
}

/// 翻页拉取全部 release。
///
/// ## 为什么必须翻页（v1.0.453 检测不到 v1.0.455 的根因）
///
/// Gitee `GET /releases` 按**创建时间升序**返回（最新在列表尾部）。旧实现固定
/// `per_page=20` 只请求第 1 页：仓库 release 总数达到 22 个后，第 1 页只有
/// v1.0.430~v1.0.453，`pick_latest_installable_release` 在其中选出的最高版本
/// ≤ 当前版本 → 永远提示「已是最新」，新版本形同隐身。
///
/// 这里以 per_page=100 翻页拉全（页满才继续，尾页不满即停，最多
/// [`MAX_RELEASE_PAGES`] 页防御性封顶），再交由
/// `pick_latest_installable_release` 取「本平台可安装」的最大版本号。
async fn fetch_all_releases(
    client: &reqwest::Client,
    token: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let mut all: Vec<serde_json::Value> = Vec::new();
    for page in 1..=MAX_RELEASE_PAGES {
        let resp = client
            .get(releases_page_url(token, page))
            .send()
            .await
            .map_err(|e| format!("Gitee API request failed: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("Gitee API returned HTTP {}", resp.status()));
        }
        let items: Vec<serde_json::Value> = resp
            .json()
            .await
            .map_err(|e| format!("Failed to parse releases JSON: {}", e))?;
        let is_full_page = items.len() as u32 >= RELEASES_PER_PAGE;
        all.extend(items);
        if !is_full_page {
            break; // 尾页不满 → 后面没有更多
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
/// 只用于提升限流额度，客户端对 GitHub 全程只读。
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
fn github_releases_page_url(page: u32) -> String {
    format!(
        "https://api.github.com/repos/{}/{}/releases?per_page={}&page={}",
        GITHUB_OWNER, GITHUB_REPO, RELEASES_PER_PAGE, page
    )
}

/// 翻页拉取 GitHub release 列表（页满才继续，过滤草稿）。
///
/// 公开仓库匿名可读（限流 60 次/小时；本检查 25 分钟一次，远够）。
/// 设置 `GITHUB_TOKEN`（或本机约定的 `GITHUB_PAT`）可提升额度并看到草稿，
/// 因此这里显式过滤 `draft=true` —— 草稿对外不可见，装上去也没有意义。
async fn fetch_github_releases(client: &reqwest::Client) -> Result<Vec<serde_json::Value>, String> {
    let token = github_token();
    let mut all: Vec<serde_json::Value> = Vec::new();
    for page in 1..=MAX_RELEASE_PAGES {
        let mut req = client
            .get(github_releases_page_url(page))
            .header("Accept", "application/vnd.github+json");
        if !token.is_empty() {
            req = req.bearer_auth(&token);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("GitHub API request failed: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("GitHub API returned HTTP {}", resp.status()));
        }
        let items: Vec<serde_json::Value> = resp
            .json()
            .await
            .map_err(|e| format!("Failed to parse GitHub releases JSON: {}", e))?;
        let is_full_page = items.len() as u32 >= RELEASES_PER_PAGE;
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
// `Rate Limit Exceeded`，带 token 才 200）。而 `tags.atom` 与 release 附件
// 下载路径（含 SHA256SUMS.txt）匿名可读 —— 两者足以还原「版本 + 附件清单」。
// 没有 GITEE_TOKEN 的用户此前会静默地永远收不到更新提示，这里补上兜底。
// =============================================================================

/// `tags.atom` 地址：匿名可读的版本 tag 列表（XML）。
fn tags_atom_url() -> String {
    format!("https://gitee.com/{}/{}/tags.atom", GITEE_OWNER, GITEE_REPO)
}

/// 从 atom XML 中解析 `vX.Y.Z` 形式的 tag，按版本**降序**去重返回。
fn parse_versions_from_atom(xml: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    // `<entry>` 与 `<title>` 可能在同一行（`<entry><title>v1.0.590</title>`），
    // 不能要求整行以 `<title>` 开头——按标签片段提取。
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
        if is_newer(b, a) {
            std::cmp::Ordering::Less
        } else if is_newer(a, b) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    tags.dedup();
    tags
}

/// 把 SHA256SUMS.txt 的每一行转成资产 JSON（下载 URL 按 Gitee 附件路径约定拼接）。
/// size 记 0（兜底路径拿不到 size；下载侧完整性由 `download_to_file` 拉同目录
/// SHA256SUMS.txt 按基名校验保证，失败不落地、不进安装）。
fn release_json_from_sums(tag: &str, sums: &str) -> serde_json::Value {
    let assets: Vec<serde_json::Value> = sums
        .lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            let (_hash, name) = (it.next()?, it.next()?);
            let name = name.trim_start_matches('*');
            let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
            if name.is_empty() {
                return None;
            }
            Some(serde_json::json!({
                "name": name,
                "browser_download_url": format!(
                    "https://gitee.com/{}/{}/releases/download/{}/{}",
                    GITEE_OWNER, GITEE_REPO, tag, name
                ),
                "size": 0,
            }))
        })
        .collect();
    serde_json::json!({
        "tag_name": tag,
        "html_url": format!(
            "https://gitee.com/{}/{}/releases/tag/{}",
            GITEE_OWNER, GITEE_REPO, tag
        ),
        "body": "",
        "assets": assets,
    })
}

/// 匿名兜底最多尝试的候选版本数（取 `tags.atom` 降序前 N 个）。
const ANON_FALLBACK_MAX_TAGS: usize = 10;

/// 匿名兜底：`tags.atom` 取候选版本 → 逐个拉 `SHA256SUMS.txt`（匿名 302→200）
/// 还原附件清单，返回可参与既有版本选择/平台过滤的 release JSON 列表。
///
/// 候选集不预先按“比当前版本更新”过滤：兜底路径必须让
/// `pick_latest_installable_release` 能选出本平台**最高可安装**版本（含与当前
/// 相等的最新版）。若只保留更新 tag，已装最新版时列表会为空，被误报成
/// `No valid releases found`，而不是 `update_available=false`（已是最新）。
async fn fetch_releases_via_atom(
    client: &reqwest::Client,
) -> Result<Vec<serde_json::Value>, String> {
    let resp = client
        .get(tags_atom_url())
        .send()
        .await
        .map_err(|e| format!("tags.atom request failed: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("tags.atom returned HTTP {}", resp.status()));
    }
    let xml = resp.text().await.map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for tag in parse_versions_from_atom(&xml)
        .into_iter()
        .take(ANON_FALLBACK_MAX_TAGS)
    {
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
        out.push(release_json_from_sums(&tag, &sums));
    }
    Ok(out)
}

/// 版本为空/不可解析时兜底为编译期版本：前端 VITE_APP_VERSION 缺失时传空串，
/// 空串会让 is_newer 恒 false、静默恒报「已是最新」；兜底 CARGO_PKG_VERSION 恢复比较。
fn effective_current_version(current: &str) -> &str {
    if parse_version(current).is_some() {
        current
    } else {
        env!("CARGO_PKG_VERSION")
    }
}

pub async fn check_update(current_version: &str) -> Result<UpdateCheckResult, String> {
    let current_version = effective_current_version(current_version);
    // access_token 从环境变量读取，未设置时省略（Gitee 对匿名请求限流，
    // 2026-11-18 实测匿名 403 Rate Limit Exceeded → 走 tags.atom 兜底）
    let token = std::env::var("GITEE_TOKEN").unwrap_or_default();

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("SinoCode-AutoUpdate/1.0")
        .build()
        .map_err(|e| format!("HTTP client init failed: {}", e))?;

    // Gitee 双通道都失败时**不能提前返回**：GitHub 源可能可达且已发布更高版本。
    // 「任一源失败不影响另一源」必须在两侧都成立（CLI `updater.rs` 同场景即如此）。
    // 失败原因留到「两源都没有结果」时再报，保留可操作的中文提示。
    let mut gitee_failure: Option<String> = None;
    let mut releases = match fetch_all_releases(&client, &token).await {
        Ok(v) => v,
        Err(e) => {
            // API 不可用（匿名限流 / 网络故障）：改走 tags.atom + SHA256SUMS 兜底。
            // 旧实现直接返回 Err → GUI 只在手动检查时弹「检查更新失败」，
            // 自动更新流程静默跳过；没有 GITEE_TOKEN 的用户永远收不到更新。
            match fetch_releases_via_atom(&client).await {
                Ok(v) => v,
                Err(fallback_err) => {
                    gitee_failure = Some(format!(
                        "Gitee 接口不可用：{e}；匿名兜底也失败：{fallback_err}"
                    ));
                    Vec::new()
                }
            }
        }
    };

    // GitHub 源（2026-12-12 用户要求）：先查 Gitee，再查 GitHub，两边合并后取版本号
    // 更高的那个。GitHub 不可用只记日志，不影响 Gitee 结果（反之亦然）。
    match fetch_github_releases(&client).await {
        Ok(v) => releases.extend(v),
        Err(e) => crate::crash_log::record("UPDATE", &format!("GitHub 更新源不可用: {e}")),
    }

    if releases.is_empty() {
        // Gitee 双通道都失败且 GitHub 也没有可用 release：此时才报错。
        if let Some(reason) = gitee_failure {
            // 不再把 "HTTP 403" 原文甩给用户：说明是限流 + 给出可操作建议
            return Err(format!(
                "更新检查失败（{reason}）。可稍后重试，或设置 GITEE_TOKEN 环境变量后重启"
            ));
        }
        // 走到这里说明 Gitee 上确实没有任何带 release 附件的版本（API 返回空，
        // 或匿名兜底没拉到任何 SHA256SUMS）。注意与另一种情况区分：releases
        // 非空但都不带本平台安装器（macOS/Linux 首版前是常态）由下方
        // decide_update_for_os 的 None 分支返回「已是最新」，不是错误。
        // 这里给可操作的中文文案，别再把英文原文甩给用户。
        return Err(
            "未找到可安装的更新版本：Gitee 上没有带 release 附件的版本。可稍后重试，或设置 GITEE_TOKEN 环境变量后重启"
                .to_string(),
        );
    }

    // 取「版本号最高 + 带本平台 GUI 安装器」的 release，并判断它是否比当前版本新。
    // 注意：Gitee /releases 列表并非按创建时间倒序（旧版在前，见
    // pick_latest_installable_release 注释），直接取 first() 会永远拿到最旧版本。
    // 平台过滤同时保证：只在 Windows 发版、macOS 没包时，macOS 用户看到的是
    // 自己平台能装的最高版本，而不是一个没有 dmg 的版本。
    let os = std::env::consts::OS;
    let Some((latest, tag, update_available)) =
        decide_update_for_os(current_version, &releases, os)
    else {
        // 有 release，但没有任何一个带本平台 GUI 安装器：这是「本平台暂时没有
        // 可升级版本」，不是错误（macOS/Linux 尚未发首版时是常态）。返回
        // update_available=false，让 UI 显示「已是最新」而不是错误弹窗。
        return Ok(UpdateCheckResult {
            current_version: current_version.to_string(),
            latest_version: current_version.to_string(),
            update_available: false,
            release_url: format!("https://gitee.com/{}/{}/releases", GITEE_OWNER, GITEE_REPO),
            body: String::new(),
            exe_url: String::new(),
            cli_zip_url: String::new(),
            exe_size: 0,
            cli_zip_size: 0,
        });
    };

    let release_url = latest["html_url"]
        .as_str()
        .unwrap_or(&format!(
            "https://gitee.com/{}/{}/releases/tag/{}",
            GITEE_OWNER, GITEE_REPO, tag
        ))
        .to_string();

    let body = latest["body"].as_str().unwrap_or("").to_string();

    // 没有更新时不要让 UI 显示一个比当前更旧的「最新版本」：
    // 例：macOS 用户已装 1.0.599，但 macOS 侧最高可装是 1.0.598。
    let display_latest = if update_available {
        tag.clone()
    } else {
        current_version.to_string()
    };

    // 找当前平台的 GUI 安装包资产 + 同平台 CLI zip 资产。
    // exe_url/exe_size 语义=当前平台的安装包（Windows: setup.exe；macOS: .dmg；Linux: AppImage/deb/rpm）。
    let assets = latest["assets"].as_array().cloned().unwrap_or_default();
    let mut exe_url = String::new();
    let mut exe_size = 0u64;
    let mut cli_zip_url = String::new();
    let mut cli_zip_size = 0u64;

    for asset in &assets {
        let name = asset["name"].as_str().unwrap_or("");
        let dl = asset["browser_download_url"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let size = asset["size"].as_u64().unwrap_or(0);

        // 当前平台的 GUI 安装包（注意结尾是 -setup.exe，此前用 ends_with("_setup.exe") 永不匹配）
        if is_gui_installer_for_os(name, os) && exe_url.is_empty() {
            exe_url = dl.clone();
            exe_size = size;
        }
        // 同平台 CLI zip（GUI 也提供 CLI 便携包下载入口；跨平台 zip 不选）
        if is_cli_zip_for_os(name, os) && cli_zip_url.is_empty() {
            cli_zip_url = dl.clone();
            cli_zip_size = size;
        }
    }

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version: display_latest,
        update_available,
        release_url,
        body,
        exe_url,
        cli_zip_url,
        exe_size,
        cli_zip_size,
    })
}

/// 该文件名是否为指定 OS 的 **CLI 便携包**（GUI 侧同时提供 CLI 下载入口）。
///
/// 两源命名不同：Gitee 用 `SinoCode_CLI_<v>_win64.zip`，GitHub CI 用
/// `sinocode-windows-amd64.exe.zip` / `sinocode-linux-amd64.tar.gz`（不带 “CLI”）。
/// 旧实现只认「含 CLI 且 .zip」，GitHub release 胜出时这个入口会静默变空。
fn is_cli_zip_for_os(name: &str, os: &str) -> bool {
    let n = name.to_lowercase();
    // 只认归档形态；GUI 安装器（setup.exe / dmg）走 exe_url，不能混当 CLI 包
    let is_archive = n.ends_with(".zip") || n.ends_with(".tar.gz") || n.ends_with(".tgz");
    if !is_archive || n.contains("setup") || n.contains("installer") || n.contains(".dmg") {
        return false;
    }
    // 必须带本平台标记，避免 Windows 上选到 linux/macos 包
    match os {
        "windows" => n.contains("win64") || n.contains("win32") || n.contains("windows"),
        "macos" => n.contains("macos") || n.contains("darwin") || n.contains("apple"),
        "linux" => n.contains("linux"),
        _ => false,
    }
}

// =============================================================================
// download_update：后台下载（带事件推送）
// =============================================================================

/// 从下载 URL 提取安全的附件文件名（与 CLI R13-UPDATE-002 同款拒绝规则）。
///
/// 文件名取自 URL 末段（远端元数据，不可信）：含路径分隔符（`/`、`\`）、`..`
/// 或盘符/ADS 冒号（`C:x.exe` 是盘符相对路径，`x.exe:stream` 是 NTFS ADS）时
/// `dest_dir.join` 会逃出目标目录；空名会把目录本身当目标。不安全一律 `None`。
fn safe_update_filename(url: &str) -> Option<String> {
    let filename = url
        .split('/')
        .next_back()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || filename.contains(':')
    {
        return None;
    }
    Some(filename.to_string())
}

/// 附件 URL 同目录的 `SHA256SUMS.txt` 地址（publish.ps1 / release.yml 均以
/// 兄弟资产发布校验清单，`SHA256SUMS.txt` 不含自身行）。
fn sha256_sums_url_for(asset_url: &str) -> Option<String> {
    let (base, _tail) = asset_url.rsplit_once('/')?;
    if base.is_empty() {
        return None;
    }
    Some(format!("{}/SHA256SUMS.txt", base))
}

/// 从 SHA256SUMS.txt 文本选出 `file_name` 的期望哈希（与 CLI
/// `updater.rs::expected_sha256_for` 同语义）：
/// 单行清单取首个 token；多行按基名匹配（`*` 二进制前缀与相对路径前缀剥掉，
/// 大小写不敏感）。找不到本文件的行返回 `None`，不能拿别的文件的哈希硬比。
fn expected_sha256_for(checksum_text: &str, file_name: &str) -> Option<String> {
    let lines: Vec<&str> = checksum_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() <= 1 {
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
        let name = name.trim_start_matches('*');
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        if base.eq_ignore_ascii_case(file_name) {
            return Some(hash.to_lowercase());
        }
    }
    None
}

/// 流式计算文件 SHA256（hex 小写）。
fn sha256_hex_of_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("打开文件计算 SHA256 失败: {}", e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读文件计算 SHA256 失败: {}", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 下载完整性校验（U1）：拉同目录 `SHA256SUMS.txt` 按基名选行，比对文件 SHA256。
///
/// 校验未通过（拉清单失败 / 清单无此文件行 / 哈希不匹配）一律 Err、不进安装——
/// 下载产物会经 `install_update.cmd` 的 `"%SETUP%" /S` 以用户权限静默执行，
/// 未校验的包不得落地（「失败不进安装」）。哈希不匹配即文件被篡改/截断/
/// 旧版同名残留，当场删除；清单暂不可用时保留文件（可能瞬时网络故障，重试续用）。
async fn verify_downloaded_sha256(
    file_path: &Path,
    logical_name: &str,
    asset_url: &str,
) -> Result<(), String> {
    let sums_url = sha256_sums_url_for(asset_url)
        .ok_or_else(|| format!("无法从下载 URL 推导 SHA256SUMS.txt 地址: {}", asset_url))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("SinoCode-AutoUpdate/1.0")
        .build()
        .map_err(|e| format!("HTTP client init failed: {}", e))?;
    let resp = client
        .get(&sums_url)
        .send()
        .await
        .map_err(|e| format!("拉取 SHA256SUMS.txt 失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("拉取 SHA256SUMS.txt 失败: HTTP {}", resp.status()));
    }
    let text = resp
        .text()
        .await
        .map_err(|e| format!("读取 SHA256SUMS.txt 失败: {}", e))?;
    let expected = expected_sha256_for(&text, logical_name)
        .ok_or_else(|| format!("SHA256SUMS.txt 中未找到 {} 的校验行", logical_name))?;

    let path_buf = file_path.to_path_buf();
    let actual = tokio::task::spawn_blocking(move || sha256_hex_of_file(&path_buf))
        .await
        .map_err(|e| format!("计算 SHA256 失败: {}", e))??;

    if actual != expected {
        let _ = std::fs::remove_file(file_path);
        return Err(format!(
            "SHA256 校验失败（文件已删除）：期望 {}，实际 {}",
            expected, actual
        ));
    }
    Ok(())
}

/// 单次下载最多尝试次数（断点续传 + 断流/瞬时网络错误自动重试）
const DOWNLOAD_MAX_ATTEMPTS: u32 = 4;
/// 建连超时（不限制整个请求总时长：旧实现 `.timeout(30s)` 覆盖响应体读取，
/// 安装包 15MB+ 稍慢就会被中途掐断，表现为 `error decoding response body`）
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// 单次读取 chunk 的最长空闲等待（卡死才重试；持续有数据就不算超时）
const DOWNLOAD_CHUNK_TIMEOUT: Duration = Duration::from_secs(60);

pub async fn download_to_file(
    url: &str,
    dest_dir: &Path,
    expected_size: u64,
    emit_fn: Option<impl Fn(DownloadProgress) + Send + Sync + 'static>,
) -> Result<PathBuf, String> {
    // 准备目录
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("Create update dir failed: {}", e))?;

    // 从 URL 推断文件名（远端元数据不可信：分隔符/`..`/盘符冒号一律拒绝，U3）
    let filename = safe_update_filename(url)
        .ok_or_else(|| format!("不安全的下载文件名，已拒绝下载: {}", url))?;

    let final_path = dest_dir.join(&filename);
    let part_path = dest_dir.join(format!("{}.part", filename));

    // 如果目标文件已经存在且大小匹配，SHA256 校验通过才复用（断点续传简化版）。
    // 复用失败继续走下载流程（不匹配的残留已被删除，重试会全新下载）。
    if final_path.exists() && expected_size > 0 {
        if let Ok(meta) = std::fs::metadata(&final_path) {
            if meta.len() == expected_size
                && verify_downloaded_sha256(&final_path, &filename, url)
                    .await
                    .is_ok()
            {
                return Ok(final_path);
            }
        }
    }

    let client = reqwest::Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .user_agent("SinoCode-AutoUpdate/1.0")
        .build()
        .map_err(|e| format!("HTTP client init failed: {}", e))?;

    use tokio::io::AsyncWriteExt;
    let mut last_err = String::new();

    for attempt in 1..=DOWNLOAD_MAX_ATTEMPTS {
        if attempt > 1 {
            // 线性退避：给瞬时断网/限流一点恢复时间
            tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt - 1))).await;
        }

        // .part 已存在：上次中断留下的部分数据，尝试 Range 续传。
        // 已写满（例如上次校验时 SHA256SUMS 拉取失败）则直接重试校验，不重下 15MB。
        let existing = tokio::fs::metadata(&part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if expected_size > 0 && existing == expected_size {
            match verify_downloaded_sha256(&part_path, &filename, url).await {
                Ok(()) => {
                    std::fs::rename(&part_path, &final_path)
                        .map_err(|e| format!("Rename .part to final failed: {}", e))?;
                    if let Some(ref emit) = emit_fn {
                        emit(DownloadProgress {
                            total_bytes: expected_size,
                            downloaded_bytes: expected_size,
                            percent: 100.0,
                        });
                    }
                    return Ok(final_path);
                }
                Err(e) => {
                    last_err = e;
                    continue;
                }
            }
        }
        if expected_size > 0 && existing > expected_size {
            // 残留比期望还大：损坏/旧文件，丢弃后重下
            let _ = std::fs::remove_file(&part_path);
        }
        let resume_from = if existing > 0 && (expected_size == 0 || existing < expected_size) {
            existing
        } else {
            0
        };

        let mut req = client.get(url);
        if resume_from > 0 {
            req = req.header("Range", format!("bytes={}-", resume_from));
        }
        let mut resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("Download request failed: {}", e);
                continue;
            }
        };

        let status = resp.status();
        let is_partial = status.as_u16() == 206;
        if status.as_u16() == 416 {
            // Range 越界（本地残留与远端不一致）：清掉残留，下一轮从头下载
            let _ = std::fs::remove_file(&part_path);
            last_err = format!("Download returned HTTP {}", status);
            continue;
        }
        if status.is_client_error() {
            return Err(format!("Download returned HTTP {}", status));
        }
        if !status.is_success() && !is_partial {
            // 5xx 等可重试
            last_err = format!("Download returned HTTP {}", status);
            continue;
        }

        // 仅在服务器真正返回 206 时追加；返回 200 说明忽略了 Range，必须截断重写
        let (mut file, mut downloaded) = if is_partial && resume_from > 0 {
            match tokio::fs::OpenOptions::new()
                .append(true)
                .open(&part_path)
                .await
            {
                Ok(f) => (f, resume_from),
                Err(e) => {
                    last_err = format!("Open part file failed: {}", e);
                    continue;
                }
            }
        } else {
            match tokio::fs::File::create(&part_path).await {
                Ok(f) => (f, 0u64),
                Err(e) => {
                    last_err = format!("Create part file failed: {}", e);
                    continue;
                }
            }
        };

        let content_len = resp.content_length().unwrap_or(0);
        let total = if expected_size > 0 {
            expected_size
        } else if is_partial && resume_from > 0 {
            resume_from + content_len
        } else {
            content_len
        };

        let mut last_percent: i32 = -1;
        let mut attempt_err: Option<String> = None;
        loop {
            // 只有「连续 60s 没收到任何数据」才算超时；慢速但持续传输不会被掐断
            let next = tokio::time::timeout(DOWNLOAD_CHUNK_TIMEOUT, resp.chunk()).await;
            match next {
                Ok(Ok(Some(chunk))) => {
                    if let Err(e) = file.write_all(&chunk).await {
                        attempt_err = Some(format!("Write chunk failed: {}", e));
                        break;
                    }
                    downloaded += chunk.len() as u64;

                    // 每 2% 或前 10% 每 1% 推送一次进度
                    if let Some(ref emit) = emit_fn {
                        let percent = if total > 0 {
                            ((downloaded as f64) / (total as f64) * 100.0).min(100.0)
                        } else {
                            0.0
                        };
                        let p_int = percent as i32;
                        let should_emit = if total == 0 {
                            downloaded.is_multiple_of(1024 * 512)
                        } else if p_int < 10 {
                            p_int != last_percent
                        } else {
                            p_int / 2 != last_percent / 2
                        };
                        if should_emit {
                            last_percent = p_int;
                            emit(DownloadProgress {
                                total_bytes: total,
                                downloaded_bytes: downloaded,
                                percent,
                            });
                        }
                    }
                }
                Ok(Ok(None)) => break,
                Ok(Err(e)) => {
                    // 对流中途断开 / 解码失败（偶发网络抖动）：保留已写入的 .part，
                    // 下一轮带 Range 续传，而不是直接把错误甩给用户。
                    attempt_err = Some(format!("Download chunk failed: {}", e));
                    break;
                }
                Err(_) => {
                    attempt_err = Some(format!(
                        "Download stalled: no data received for {}s",
                        DOWNLOAD_CHUNK_TIMEOUT.as_secs()
                    ));
                    break;
                }
            }
        }

        file.flush().await.ok();
        drop(file);

        if let Some(e) = attempt_err {
            last_err = e;
            continue; // 保留 .part 供下一轮续传
        }

        // 大小校验
        if total > 0 {
            let actual = std::fs::metadata(&part_path)
                .map_err(|e| format!("Read part file metadata failed: {}", e))?
                .len();
            if actual != total {
                last_err = format!("Download size mismatch: expected {}, got {}", total, actual);
                if actual > total {
                    let _ = std::fs::remove_file(&part_path);
                }
                continue;
            }
        }

        // SHA256 校验（U1）：.part 校验通过才 rename 落地，失败不进安装
        if let Err(e) = verify_downloaded_sha256(&part_path, &filename, url).await {
            last_err = e;
            continue;
        }

        // 原子 rename
        if let Err(e) = std::fs::rename(&part_path, &final_path) {
            last_err = format!("Rename .part to final failed: {}", e);
            continue;
        }

        // 100% 完成事件
        if let Some(ref emit) = emit_fn {
            emit(DownloadProgress {
                total_bytes: total,
                downloaded_bytes: if total > 0 { total } else { downloaded },
                percent: 100.0,
            });
        }

        return Ok(final_path);
    }

    Err(format!(
        "Download failed after {} attempts: {}",
        DOWNLOAD_MAX_ATTEMPTS, last_err
    ))
}

// =============================================================================
// 写 pending 标记
// =============================================================================

pub fn write_pending(pending: &UpdatePending) -> Result<PathBuf, String> {
    let dir = Path::new(&pending.install_dir);
    let marker = get_pending_path(dir);
    let json = serde_json::to_string_pretty(pending)
        .map_err(|e| format!("Serialize pending failed: {}", e))?;
    std::fs::write(&marker, json.as_bytes())
        .map_err(|e| format!("Write pending marker failed: {}", e))?;
    Ok(marker)
}

pub fn read_pending(exe_dir: &Path) -> Option<UpdatePending> {
    let marker = get_pending_path(exe_dir);
    if !marker.exists() {
        return None;
    }
    let json = std::fs::read_to_string(&marker).ok()?;
    serde_json::from_str(&json).ok()
}

pub fn clear_pending(exe_dir: &Path) -> Result<(), String> {
    let marker = get_pending_path(exe_dir);
    if marker.exists() {
        std::fs::remove_file(&marker)
            .map_err(|e| format!("Remove pending marker failed: {}", e))?;
    }
    Ok(())
}

/// 读取安装成功标记（安装引导脚本在确认成功后写入的版本号文本）
pub fn read_success_marker(exe_dir: &Path) -> Option<String> {
    let marker = get_success_marker_path(exe_dir);
    if !marker.exists() {
        return None;
    }
    std::fs::read_to_string(&marker)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 清除安装成功标记
pub fn clear_success_marker(exe_dir: &Path) -> Result<(), String> {
    let marker = get_success_marker_path(exe_dir);
    if marker.exists() {
        std::fs::remove_file(&marker)
            .map_err(|e| format!("Remove success marker failed: {}", e))?;
    }
    Ok(())
}

/// 读取安装失败标记（引导脚本确认安装失败时写入的 JSON 原文）
pub fn read_failed_marker(exe_dir: &Path) -> Option<String> {
    let marker = get_failed_marker_path(exe_dir);
    if !marker.exists() {
        return None;
    }
    std::fs::read_to_string(&marker)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 清除安装失败标记
pub fn clear_failed_marker(exe_dir: &Path) -> Result<(), String> {
    let marker = get_failed_marker_path(exe_dir);
    if marker.exists() {
        std::fs::remove_file(&marker).map_err(|e| format!("Remove failed marker failed: {}", e))?;
    }
    Ok(())
}

// =============================================================================
// 生成安装引导脚本（按平台：cmd / sh）
// =============================================================================

/// 生成一个自包含的、当前平台对应的安装引导脚本：
///
/// - Windows：.cmd 批处理（原生 cmd，无 pwsh 依赖）。等待主进程退出 → taskkill 兜底
///   → 以 **NSIS 静默模式**（`/S /D=目录`，无向导窗口）原地覆盖安装 → 校验新文件确实
///   落盘后启动新版；失败则写失败标记并重启旧版。
/// - macOS：.sh。卸载 dmg 并以 Finder 打开挂载卷（标准 Mac 安装体验，用户拖入 Applications）。
/// - Linux：.sh。AppImage → 结束旧进程后直接运行新包；deb/rpm → `xdg-open` 交给系统软件中心。
///
/// 说明：旧逻辑先是 `unins000 /S` 静默卸载 + `setup.exe /S /D=` 静默安装，后来改用
/// `pwsh -File install_update.ps1` 拉起 GUI——都只考虑 Windows 且依赖 PowerShell/pwsh，
/// 而最终用户机器未必安装 PowerShell 7，导致安装环节无反应/失败高。现改为各平台原生方式，
/// Windows 用 cmd 必装的批处理，mac/Linux 用 sh 脚本，均无第三方运行时依赖。
///
/// 脚本写入 update 目录，主进程 spawn 执行后立即退出。
pub fn generate_install_script(
    pending: &UpdatePending,
    script_path: &Path,
    current_pid: u32,
) -> Result<(), String> {
    // 当前可执行文件名：mac 判断 .app、Linux 判断 pkill/路径探测用；Windows 内部派生 exe 名。
    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "SinoCode".to_string());

    let content: String = match std::env::consts::OS {
        "windows" => windows_install_cmd(pending, current_pid),
        "macos" => macos_install_sh(pending),
        "linux" => linux_install_sh(pending, &exe_name),
        other => {
            return Err(format!(
                "Auto-update install is not supported on OS {}",
                other
            ))
        }
    };

    std::fs::write(script_path, content.as_bytes())
        .map_err(|e| format!("Write install script failed: {}", e))?;

    Ok(())
}

/// Windows：原生 .cmd 批处理。全程无窗口（NSIS 静默安装）。
///
/// v1.0.381 修复（此前"只重启、没装上"的根因）：
///   旧脚本执行 `start "" /wait "setup.exe" /D="D:\path"`，有两个致命问题：
///   1) **NSIS 的 /D 规则：必须是最后一个参数、绝不能带引号**（/D 取命令行末尾原文，
///      连空格也合法）。带引号时 NSIS 解析出非法 INSTDIR，静默安装直接 exit 1。
///   2) `start` 命令自己也有 `/D` 开关（指定启动目录），会吞掉本应传给 NSIS 的参数。
///
///   实测：`/S /D="path"` → exit 1 什么都不装；`/S /D=path`（含空格也可）→ exit 0 成功。
///
/// 新流程：
///   1) 等旧进程自然退出 → taskkill 按 PID + 按映像名兜底
///   2) 记录安装前 exe 签名（大小+时间戳）
///   3) 直接调用 `setup /S /D=<dir>`（不加 start、不加引号；批处理直接调用会等待退出）
///   4) 只有 exit code=0 **且** exe 签名确实变了才算成功：启动新版 + 写 success 标记；
///      否则写 failed 标记并重启旧版，绝不再"没装成也报成功"
///   5) 全程追加写 install_update.log（与脚本同目录）
fn windows_install_cmd(pending: &UpdatePending, current_pid: u32) -> String {
    let install_dir = &pending.install_dir;
    let exe_path = &pending.exe_path;
    let current_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "sinocode-gui.exe".to_string());
    let launch_exe = std::path::Path::new(install_dir)
        .join(&current_name)
        .to_string_lossy()
        .to_string();
    let log_path = get_update_dir()
        .join("install_update.log")
        .to_string_lossy()
        .to_string();
    format!(
        r#"@echo off
setlocal enabledelayedexpansion
rem SinoCode Auto-Update Bootstrap. Auto-generated. DO NOT EDIT.

set "LOG={log_path}"
set "INSTALL_DIR={install_dir}"
set "SETUP={exe_path}"
set "LAUNCH={launch_exe}"
set "VERSION={version}"
set "OLDPID={pid}"

echo [%date% %time%] === bootstrap START version=%VERSION% === >> "%LOG%"
echo setup=%SETUP% >> "%LOG%"
echo install_dir=%INSTALL_DIR% >> "%LOG%"

rem Clear stale markers from previous runs
del /q "%INSTALL_DIR%\update_success.json" >nul 2>&1
del /q "%INSTALL_DIR%\update_failed.json" >nul 2>&1

rem === Stage 1: stop every old instance (graceful wait, then kill by PID and image name) ===
ping -n 4 127.0.0.1 >nul 2>&1
taskkill /PID %OLDPID% /F >nul 2>&1
taskkill /IM {current_name} /F >nul 2>&1
ping -n 3 127.0.0.1 >nul 2>&1
echo [%date% %time%] [1] old processes killed >> "%LOG%"

rem Snapshot the old exe signature (size_timestamp) BEFORE install
set "BEFORE=missing"
if exist "%LAUNCH%" for %%F in ("%LAUNCH%") do set "BEFORE=%%~zF_%%~tF"
echo [%date% %time%] [2] before=%BEFORE% >> "%LOG%"

rem Installer missing (e.g. deleted by disk cleanup): fail cleanly instead of
rem letting cmd report a bogus NSIS exit code, and bring the old app back.
if not exist "%SETUP%" (
  (echo {{"version":"%VERSION%","exit_code":-2}})> "%INSTALL_DIR%\update_failed.json"
  echo [%date% %time%] [2] FAILED setup missing: %SETUP% >> "%LOG%"
  if exist "%LAUNCH%" start "" "%LAUNCH%"
  exit /b 0
)

rem === Stage 2: SILENT install ===
rem NSIS rules: /S silent; /D must be the LAST argument and MUST NOT be quoted
rem (it consumes the raw tail of the command line, spaces are allowed).
rem Direct invocation (no `start`) so cmd blocks until the installer exits.
"%SETUP%" /S /D=%INSTALL_DIR%
set NSIS_EXIT=%ERRORLEVEL%
ping -n 3 127.0.0.1 >nul 2>&1
echo [%date% %time%] [3] nsis_exit=%NSIS_EXIT% >> "%LOG%"

rem Snapshot AFTER install
set "AFTER=missing"
if exist "%LAUNCH%" for %%F in ("%LAUNCH%") do set "AFTER=%%~zF_%%~tF"
echo [%date% %time%] [4] after=%AFTER% >> "%LOG%"

rem === Stage 3: success requires exit 0 AND a genuinely replaced exe ===
set "OK=0"
if %NSIS_EXIT%==0 if not "!AFTER!"=="missing" if not "!AFTER!"=="!BEFORE!" set "OK=1"

if "!OK!"=="1" (
  start "" "%LAUNCH%"
  echo %VERSION% > "%INSTALL_DIR%\update_success.json"
  del /q "%INSTALL_DIR%\update_pending.json" >nul 2>&1
  echo [%date% %time%] [5] SUCCESS - new version started >> "%LOG%"
) else (
  (echo {{"version":"%VERSION%","exit_code":%NSIS_EXIT%}})> "%INSTALL_DIR%\update_failed.json"
  echo [%date% %time%] [5] FAILED exit=%NSIS_EXIT% before=!BEFORE! after=!AFTER! >> "%LOG%"
  rem relaunch the OLD app so the user is never left with nothing
  if exist "%LAUNCH%" start "" "%LAUNCH%"
)

echo [%date% %time%] === bootstrap END === >> "%LOG%"
exit /b 0
"#,
        pid = current_pid,
        install_dir = install_dir,
        exe_path = exe_path,
        launch_exe = launch_exe,
        current_name = current_name,
        version = pending.version,
        log_path = log_path,
    )
}

/// macOS：全自动安装 + 自动重启。挂载 dmg → 拷贝 .app 到用户 Applications（免 root）
/// → 结束旧实例 → 打开新版。真实实现"自动下载→自动安装→自动重启"。
fn macos_install_sh(pending: &UpdatePending) -> String {
    let install_dir = &pending.install_dir;
    let pkg_path = &pending.exe_path;
    format!(
        r#"#!/bin/sh
# SinoCode Auto-Update Bootstrap (macOS). Auto-generated. DO NOT EDIT.

sleep 2
set +e

# 1. 挂载 dmg，并从 plist 输出中提取挂载点
INFO=$(hdiutil attach -nobrowse -plist -quiet "{pkg_path}" 2>/dev/null)
RC=$?
if [ $RC -ne 0 ]; then
  echo "[Update] Failed to mount dmg: {pkg_path}" >&2
  rm -f "{install_dir}/update_pending.json"
  exit 1
fi
VOL=$(echo "$INFO" | grep -A1 'mount-point' | grep '<string>' | sed 's/.*<string>\(.*\)<\/string>.*/\1/' | head -1)
if [ -z "$VOL" ]; then
  echo "[Update] Cannot locate mounted volume" >&2
  rm -f "{install_dir}/update_pending.json"
  exit 1
fi

# 2. 定位卷根下的 .app
APP=$(find "$VOL" -maxdepth 2 -name "*.app" -print 2>/dev/null | head -1)
if [ -z "$APP" ]; then
  echo "[Update] No .app found in volume $VOL" >&2
  hdiutil detach "$VOL" -quiet 2>/dev/null
  rm -f "{install_dir}/update_pending.json"
  exit 1
fi
APPNAME=$(basename "$APP")

# 3. 结束旧实例（避免旧版占用资源 / 混淆）
pkill -f "$APPNAME" 2>/dev/null
sleep 1

# 4. 安装到用户 Applications（$HOME/Applications，免 root 权限）；先移除旧版再拷贝新版
DEST="$HOME/Applications/$APPNAME"
mkdir -p "$HOME/Applications"
rm -rf "$DEST"
cp -R "$APP" "$DEST"
if [ ! -d "$DEST" ]; then
  echo "[Update] Copy .app failed" >&2
  hdiutil detach "$VOL" -quiet 2>/dev/null
  rm -f "{install_dir}/update_pending.json"
  exit 1
fi

# 5. 卸载挂载卷
hdiutil detach "$VOL" -quiet 2>/dev/null

# 6. 确认新版 .app 就绪 → 写成功标记 → 自动重启新版
if [ -d "$DEST" ]; then
  echo "{version}" > "{install_dir}/update_success.json"
  rm -f "{install_dir}/update_pending.json"
  open "$DEST"
  exit 0
fi

rm -f "{install_dir}/update_pending.json"
exit 1
"#,
        install_dir = install_dir,
        pkg_path = pkg_path,
        version = pending.version,
    )
}

/// Linux：AppImage 结束旧进程后直接运行新版；deb/rpm 交给系统软件中心安装，
/// 装完后轮询探测安装产物并自动启动新版（补全"自动重启"）。
fn linux_install_sh(pending: &UpdatePending, exe_name: &str) -> String {
    let install_dir = &pending.install_dir;
    let pkg_path = &pending.exe_path;
    format!(
        r#"#!/bin/sh
# SinoCode Auto-Update Bootstrap (Linux). Auto-generated. DO NOT EDIT.

sleep 2
set +e

EXE="{exe_name}"

# 结束旧实例（AppImage 或已安装二进制同名进程）
pkill -f "$EXE" 2>/dev/null
sleep 1

case "{pkg_path}" in
  *.AppImage)
    # AppImage 自行解压到 /tmp 运行
    chmod +x "{pkg_path}"
    "{pkg_path}" &
    echo "{version}" > "{install_dir}/update_success.json"
    rm -f "{install_dir}/update_pending.json"
    exit 0
    ;;
  *.deb|*.rpm)
    # 交给系统软件中心/自带安装器，走"正常图形化安装"
    xdg-open "{pkg_path}" 2>/dev/null

    # 软件中心为异步安装，轮询常见安装产物路径（最多等 120s），就绪后自动启动新版
    tries=0
    while [ $tries -lt 120 ]; do
      # Tauri deb/rpm 默认安装到 /usr/bin 下的可执行文件；兼容 ~/.local/bin 与 /opt 目录
      for cand in /usr/bin/$EXE "$HOME/.local/bin/$EXE" /opt/*/$EXE; do
        if [ -x "$cand" ]; then
          "$cand" &
          echo "{version}" > "{install_dir}/update_success.json"
          rm -f "{install_dir}/update_pending.json"
          exit 0
        fi
      done
      tries=$((tries+1))
      sleep 1
    done
    ;;
  *)
    echo "[Update] Unknown package: {pkg_path}" >&2
    ;;
esac

rm -f "{install_dir}/update_pending.json"
exit 0
"#,
        install_dir = install_dir,
        pkg_path = pkg_path,
        exe_name = exe_name,
        version = pending.version,
    )
}

// =============================================================================
// 跨平台 spawn 安装引导脚本
// =============================================================================

/// 以独立/隐藏窗口进程 spawn 安装引导脚本，主进程 exit 后它接管安装并继续运行。
///
/// R34→R35-FIX（v1.0.375→v1.0.377）：
///   原实现走 PowerShell Start-Process，再由它转调 ShellExecute。PowerShell 5.1 在某些
///   Windows 环境下 Start-Process 的 WindowStyle Hidden 行为不稳定（可能闪一下 cmd 窗口）。
///   现**直接调 ShellExecuteW Win32 API**，完全绕过 PowerShell，零外部依赖：
///     - ShellExecuteW 启动的进程天然脱离父进程 Job Object（CreateProcess 则需要
///       CREATE_BREAKAWAY_FROM_JOB，且父 Job 未设 BREAKAWAY_OK 时会被静默忽略）
///     - 不需要 PowerShell、不需要 cmd /c 包装——ShellExecute 直接调脚本，系统自动用
///       cmd.exe 解释 .cmd 文件
///     - SW_HIDE 确保 cmd 窗口不闪
///
///   加 debug 日志：每次调用前后写 sinocode_install_debug.log，再失败看日志就知道卡在哪。
#[cfg(windows)]
fn spawn_install_script(script_path: &Path) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let log_path = std::env::temp_dir().join("sinocode_install_debug.log");
    let now = || {
        chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S%.3f")
            .to_string()
    };

    let write_log = |msg: &str| {
        let entry = format!("[{}] {}\n", now(), msg);
        // 追加而非覆盖：多次尝试的记录都保留，便于诊断"最后一次成功但其实是前几次失败"
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let _ = f.write_all(entry.as_bytes());
        }
    };

    write_log(&format!(
        "spawn_install_script called. script={}",
        script_path.display()
    ));

    // 宽字符串转换：OsStr → Vec<u16> → PCWSTR（末尾补 \0）
    let to_wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };

    let script_path_w = to_wide(&script_path.to_string_lossy());
    let script_dir_w = script_path
        .parent()
        .and_then(|p| p.to_str())
        .map(to_wide)
        .unwrap_or_else(|| to_wide("."));
    let open_w = to_wide("open");

    unsafe {
        // ShellExecuteW：open 动词 + .cmd 文件 → 系统自动关联 cmd.exe 执行
        // hwnd=None, lpVerb="open", lpFile=script.cmd, lpParams=None, lpDirectory=script_dir, nShowCmd=SW_HIDE
        let result = ShellExecuteW(
            None,
            PCWSTR(open_w.as_ptr()),
            PCWSTR(script_path_w.as_ptr()),
            PCWSTR::null(), // 参数（脚本不需要额外参数）
            PCWSTR(script_dir_w.as_ptr()),
            SW_HIDE,
        );

        // ShellExecute 返回值 >= 32 表示成功（成功时返回的是假 HINSTANCE，值 >= 32）
        let result_i32 = result.0 as i32;
        if result_i32 >= 32 {
            write_log(&format!("ShellExecuteW OK (hInst={})", result_i32));
            Ok(())
        } else {
            // 失败时 result 值是错误码（= SE_ERR_* 系列）
            let err_msg = match result_i32 {
                2 => "SE_ERR_FILE_NOT_FOUND — 脚本文件不存在".to_string(),
                3 => "SE_ERR_PATH_NOT_FOUND — 脚本目录不存在".to_string(),
                5 => "SE_ERR_ACCESSDENIED — 访问被拒绝".to_string(),
                8 => "SE_ERR_OOM — 内存不足".to_string(),
                26 => "SE_ERR_SHARE — 共享冲突".to_string(),
                27 => "SE_ERR_ASSOCINCOMPLETE — 文件关联不完整".to_string(),
                28 => "SE_ERR_DDETIMEOUT — DDE 超时".to_string(),
                29 => "SE_ERR_DDEFAIL — DDE 失败".to_string(),
                30 => "SE_ERR_DDEBUSY — DDE 忙".to_string(),
                31 => "SE_ERR_NOASSOC — 没有关联程序".to_string(),
                32 => "SE_ERR_DLLNOTFOUND — DLL 未找到".to_string(),
                _ => format!("ShellExecuteW 错误码={}", result_i32),
            };
            write_log(&format!("ShellExecuteW FAILED: {}", err_msg));
            Err(err_msg)
        }
    }
}

#[cfg(not(windows))]
fn spawn_install_script(script_path: &Path) -> Result<(), String> {
    use std::process::Command;

    // 用 sh 执行 .sh 引导脚本（无需 chmod，直接 sh 显式调用）
    let child = Command::new("sh")
        .arg(script_path)
        .spawn()
        .map_err(|e| format!("Spawn install script failed: {}", e))?;
    // drop 后即 detach，父进程 exit 后脚本由 init 接管继续运行
    drop(child);
    Ok(())
}

// =============================================================================
// 获取安装目录（通过进程路径推断）
// =============================================================================

pub fn get_current_install_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    Some(dir)
}

/// 校验已下载的安装包仍在本地且大小符合预期（`expected_size == 0` 表示大小未知，只查存在）。
///
/// 若用户下载后隔了很久才点安装，文件可能已被磁盘清理工具/手动删除；这里在
/// 写 pending 标记、重启进程前就拦住，避免「退出后才失败、重启回旧版」。
fn verify_downloaded_installer(exe_path: &str, expected_size: u64) -> Result<(), String> {
    let path = Path::new(exe_path);
    let meta = std::fs::metadata(path)
        .map_err(|_| format!("安装包不存在或已被系统清理（{}），请重新下载更新", exe_path))?;
    if !meta.is_file() {
        return Err(format!(
            "安装包路径不是文件（{}），请重新下载更新",
            exe_path
        ));
    }
    if expected_size > 0 && meta.len() != expected_size {
        return Err(format!(
            "安装包大小不匹配（期望 {} 字节，实际 {} 字节），可能下载不完整，请重新下载更新",
            expected_size,
            meta.len()
        ));
    }
    Ok(())
}

/// 检查本地已下载的安装包是否仍然有效（存在且大小一致）。
/// 供前端恢复「已下载就绪」状态与点击安装前校验。
#[tauri::command]
pub fn update_verify_download(exe_path: String, exe_size: u64) -> bool {
    verify_downloaded_installer(&exe_path, exe_size).is_ok()
}

// =============================================================================
// Tauri Commands（前端可调用）
// =============================================================================

/// 检查 Gitee 上的最新 release 与当前版本是否一致
#[tauri::command]
pub async fn update_check(current_version: String) -> Result<UpdateCheckResult, String> {
    check_update(&current_version).await
}

/// 下载更新（带进度事件 `update://download-progress`）
///
/// 返回最终下载文件的绝对路径。同时后台会下载 CLI zip（如果有）。
#[tauri::command]
pub async fn update_download(
    app: tauri::AppHandle,
    url: String,
    expected_size: u64,
) -> Result<String, String> {
    let dest = get_update_dir();
    if !dest.exists() {
        std::fs::create_dir_all(&dest).map_err(|e| format!("Create update dir failed: {}", e))?;
    }

    // 用 clone 让 emit_fn 和后续代码都能使用 AppHandle
    let app_clone = app.clone();
    let emit_fn = move |p: DownloadProgress| {
        let _ = app_clone.emit("update://download-progress", p);
    };

    let path = download_to_file(&url, &dest, expected_size, Some(emit_fn)).await?;

    // 下载成功事件
    let _ = app.emit(
        "update://download-complete",
        serde_json::json!({"file": path.to_string_lossy().to_string()}),
    );

    Ok(path.to_string_lossy().to_string())
}

/// 触发安装流程：写 pending 标记 → 生成当前平台安装引导脚本 → spawn 执行（脱离父 Job）→ 立即退出
/// 脚本会等待安装向导装完并自动重启新版本。
///
/// 调用前前端应确保没有进行中的 agent 任务（主动 stop）。
#[tauri::command]
pub async fn update_install(
    app: tauri::AppHandle,
    version: String,
    exe_path: String,
    exe_size: u64,
) -> Result<(), String> {
    let install_dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;

    // 0) 安装包必须仍然存在且大小匹配（防止被系统清理后还去启动引导脚本）
    verify_downloaded_installer(&exe_path, exe_size)?;

    let pending = UpdatePending {
        version: version.clone(),
        exe_path: exe_path.clone(),
        exe_size,
        install_dir: install_dir.to_string_lossy().to_string(),
        need_gui: true,
        need_cli: false,
        cli_zip_path: String::new(),
        cli_zip_size: 0,
        created_at: chrono::Utc::now().timestamp_millis() as u64,
    };

    // 1) 写 pending 标记
    write_pending(&pending)?;

    // 2) 生成当前平台对应的安装引导脚本（Windows: .cmd，macOS/Linux: .sh）
    let update_dir = get_update_dir();
    std::fs::create_dir_all(&update_dir).map_err(|e| format!("Create update dir failed: {}", e))?;
    let script_ext = if cfg!(windows) { "cmd" } else { "sh" };
    let script_path = update_dir.join(format!("install_update.{}", script_ext));
    let current_pid = std::process::id();
    generate_install_script(&pending, &script_path, current_pid)?;

    // 3) spawn 执行引导脚本（独立/隐藏窗口进程，主进程退出后它接管安装）
    spawn_install_script(&script_path)?;

    // 4) 发送事件通知前端即将退出
    let _ = app.emit(
        "update://about-to-exit",
        serde_json::json!({"version": version}),
    );

    // 5) 立即退出当前进程（让已 detach 的 .cmd 引导脚本接管）
    //    Windows 上 exit 会关闭进程，此时 install_update.cmd 已独立运行，会拉起 GUI 安装向导
    // 取证：主动退出也必须留痕，否则 crash.log 停在 HEARTBEAT，事后无法区分
    // 「更新器退出」与「闪退」。
    crate::crash_log::record("UPDATE", "安装引导已启动，进程主动退出等待替换");
    std::process::exit(0);
}

/// 读取 pending 标记（应用启动时调用，判断是否需要提示"更新成功"）
#[tauri::command]
pub fn update_pending_status() -> Result<Option<UpdatePending>, String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    Ok(read_pending(&dir))
}

/// 清除 pending 标记（更新成功提示后调用）
#[tauri::command]
pub fn update_clear_pending() -> Result<(), String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    clear_pending(&dir)
}

/// 读取安装成功标记（仅装完且启动新版后由安装脚本写入）。返回成功安装的版本号文本。
#[tauri::command]
pub fn update_success_status() -> Result<Option<String>, String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    Ok(read_success_marker(&dir))
}

/// 清除安装成功标记（成功提示展示后调用）
#[tauri::command]
pub fn update_clear_success() -> Result<(), String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    clear_success_marker(&dir)
}

/// 读取安装失败标记（引导脚本确认安装失败时写入，JSON 原文）
#[tauri::command]
pub fn update_failed_status() -> Result<Option<String>, String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    Ok(read_failed_marker(&dir))
}

/// 清除安装失败标记（失败提示展示后调用）
#[tauri::command]
pub fn update_clear_failed() -> Result<(), String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    clear_failed_marker(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pending() -> UpdatePending {
        UpdatePending {
            version: "v1.0.381".to_string(),
            exe_path:
                r"C:\Users\tester\AppData\Local\Temp\sinocode_update\SinoCode_1.0.381_x64-setup.exe"
                    .to_string(),
            exe_size: 15_600_000,
            install_dir: r"D:\Program Files\SinoCode".to_string(),
            need_gui: true,
            need_cli: false,
            cli_zip_path: String::new(),
            cli_zip_size: 0,
            created_at: 0,
        }
    }

    #[test]
    fn test_windows_cmd_uses_silent_nsis_with_unquoted_d() {
        let script = windows_install_cmd(&sample_pending(), 1234);

        // 必须静默安装
        assert!(script.contains("/S"), "installer must run silently with /S");

        // 安装行必须是直接调用 + 静默 + 裸 /D 变量（cmd 运行时展开为路径）
        assert!(
            script.contains(r#""%SETUP%" /S /D=%INSTALL_DIR%"#),
            "install line must be direct call with /S and unquoted /D, got:\n{script}"
        );
        assert!(
            !script.contains("/D=\""),
            "/D must never be quoted (NSIS exits 1), got:\n{script}"
        );

        // 不能再用 start 调安装器（start 自带 /D 开关会吞参）
        assert!(
            !script.contains("start \"\" /wait"),
            "must not invoke installer via `start /wait`, got:\n{script}"
        );

        // 成功标记只在校验通过后写
        assert!(script.contains("update_success.json"));
        assert!(script.contains("update_failed.json"));
        // 必须对比安装前后的 exe 签名，防止"没装成也报成功"
        assert!(script.contains("BEFORE"));
        assert!(script.contains("AFTER"));
    }

    #[test]
    fn test_effective_current_version_falls_back_when_empty() {
        assert_eq!(effective_current_version("1.0.600"), "1.0.600");
        assert_eq!(effective_current_version(""), env!("CARGO_PKG_VERSION"));
        assert_eq!(
            effective_current_version("garbage"),
            env!("CARGO_PKG_VERSION")
        );
    }

    #[test]
    fn test_is_newer() {
        assert!(is_newer("1.0.378", "v1.0.380"));
        assert!(is_newer("1.0.379", "1.0.381"));
        assert!(!is_newer("1.0.380", "1.0.380"));
        assert!(!is_newer("1.0.381", "1.0.380"));
    }

    /// 回归（v1.0.453 检测不到 v1.0.455 的根因）：Gitee /releases 按创建时间**升序**
    /// 返回，仓库 release 总数达 22 个时，旧实现固定 per_page=20 的第 1 页只含
    /// 最旧的 20 个（v1.0.430~v1.0.453）——挑版本时在其中得到的最高版本恰为
    /// 当前版本 → 永远提示「已是最新」，新版本形同隐身。
    /// 修复后翻页拉全量列表，必须能选出 v1.0.455 并正确提示更新。
    #[test]
    fn test_per_page_truncation_hides_newest_release() {
        // 复刻真实仓库形态：22 个 release，升序（430..455 区间跳 4 个号）。
        // 每个都带 Windows GUI 安装器，确保平台过滤不参与本次翻页回归的判定。
        let releases: Vec<serde_json::Value> = (430u32..=455)
            .filter(|n| !matches!(n, 432 | 436 | 437 | 438))
            .map(|n| {
                serde_json::json!({
                    "tag_name": format!("v1.0.{}", n),
                    "assets": [{"name": format!("SinoCode_1.0.{}_x64-setup.exe", n)}]
                })
            })
            .collect();
        assert_eq!(releases.len(), 22);

        // 旧实现：只看第 1 页（前 20 个，即 v1.0.430~v1.0.453）→ 误判「已是最新」
        let old_first_page = &releases[..20];
        let (_, tag, available) =
            decide_update_for_os("1.0.453", old_first_page, "windows").unwrap();
        assert_eq!(tag, "v1.0.453", "第 1 页最高版本恰为当前版本");
        assert!(!available, "旧实现必然漏检（本回归的病灶）");

        // 修复后：翻页拉全 22 个 → 选出 v1.0.455，正确提示更新
        let (_, tag, available) = decide_update_for_os("1.0.453", &releases, "windows").unwrap();
        assert_eq!(tag, "v1.0.455");
        assert!(available);
    }

    /// 翻页 URL 参数必须显式携带 page 与 per_page=100（旧实现写死 per_page=20）。
    #[test]
    fn test_releases_page_url_params() {
        let url = releases_page_url("", 2);
        assert!(url.contains("page=2"));
        assert!(url.contains("per_page=100"));
        assert!(!url.contains("access_token"));
        let url = releases_page_url("tok", 1);
        assert!(url.contains("access_token=tok"));
        assert!(url.contains("page=1"));
    }

    /// 回归（2026-11-18 用户实测）：Gitee API 匿名请求被限流（403 Rate Limit
    /// Exceeded），旧实现直接 Err → 自动更新静默跳过。匿名兜底从 tags.atom
    /// 取版本列表，必须能解析出降序版本号。
    #[test]
    fn test_parse_versions_from_atom() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Releases&amp;Tags from sinocode</title>
  <entry><title>v1.0.583</title></entry>
  <entry><title>v1.0.585</title></entry>
  <entry><title>v1.0.584</title></entry>
  <entry><title>latest</title></entry>
</feed>"#;
        assert_eq!(
            parse_versions_from_atom(xml),
            vec!["v1.0.585", "v1.0.584", "v1.0.583"],
            "必须解析出版本号、按降序排列、忽略 feed 标题与占位 tag"
        );
        assert!(parse_versions_from_atom("").is_empty());
    }

    /// 匿名兜底从 SHA256SUMS.txt 还原 assets：文件名 + Gitee 附件路径拼 URL。
    #[test]
    fn test_release_json_from_sums() {
        let sums = "aaaa  SinoCode_CLI_1.0.585_win64.zip\nbbbb  SinoCode_1.0.585_x64-setup.exe\n";
        let rel = release_json_from_sums("v1.0.585", sums);
        assert_eq!(rel["tag_name"].as_str().unwrap(), "v1.0.585");
        let assets = rel["assets"].as_array().unwrap();
        assert_eq!(assets.len(), 2);
        assert_eq!(
            assets[0]["name"].as_str().unwrap(),
            "SinoCode_CLI_1.0.585_win64.zip"
        );
        assert_eq!(
            assets[0]["browser_download_url"].as_str().unwrap(),
            "https://gitee.com/chydroid/sinocode/releases/download/v1.0.585/SinoCode_CLI_1.0.585_win64.zip"
        );

        // 兜底构造的 release 必须能通过既有的平台过滤：Windows 可安装，
        // macOS 不可（没有 dmg）
        assert!(release_has_gui_installer(&rel, "windows"));
        assert!(!release_has_gui_installer(&rel, "macos"));

        let rels = [rel];
        let info = pick_latest_installable_release(&rels, "windows").expect("Windows 应可选");
        assert_eq!(info["tag_name"].as_str().unwrap(), "v1.0.585");
    }

    /// 兜底候选取前 N：不能预先只保留“比当前版本新”的 tag，否则已装最新版时列表为空并误报。
    #[test]
    fn test_anon_fallback_candidate_limit() {
        let xml = r#"<feed>
  <title>Releases&amp;Tags from sinocode</title>
  <entry><title>v1.0.590</title></entry>
  <entry><title>v1.0.585</title></entry>
  <entry><title>v1.0.583</title></entry>
</feed>"#;
        let candidates: Vec<String> = parse_versions_from_atom(xml)
            .into_iter()
            .take(ANON_FALLBACK_MAX_TAGS)
            .collect();
        assert_eq!(candidates, vec!["v1.0.590", "v1.0.585", "v1.0.583"]);
    }

    #[test]
    fn test_pick_latest_installable_release_ignores_gitee_order() {
        // 复现 Gitee /releases 的真实返回顺序：旧版在前、新版在后
        // （v1.0.430 @15:32:30 排在 v1.0.431 @20:40:22 前面）。
        // 每个都带 Windows GUI 安装器，聚焦版本排序本身。
        let win_setup = |v: &str| {
            serde_json::json!({
                "tag_name": format!("v1.0.{v}"),
                "assets": [{"name": format!("SinoCode_1.0.{v}_x64-setup.exe")}]
            })
        };
        let releases: Vec<serde_json::Value> = vec![
            serde_json::json!({
                "tag_name": "v1.0.430",
                "created_at": "2026-10-05T15:32:30+08:00",
                "assets": [{"name": "SinoCode_1.0.430_x64-setup.exe"}]
            }),
            serde_json::json!({
                "tag_name": "v1.0.431",
                "created_at": "2026-10-05T20:40:22+08:00",
                "assets": [{"name": "SinoCode_1.0.431_x64-setup.exe"}]
            }),
        ];
        let latest = pick_latest_installable_release(&releases, "windows").expect("应有 release");
        assert_eq!(
            latest["tag_name"].as_str().unwrap(),
            "v1.0.431",
            "Gitee 把旧版排在前，也必须选到版本号最高的 v1.0.431"
        );

        // 乱序 + 三版本：必须稳定选到最大号
        let mixed: Vec<serde_json::Value> =
            vec![win_setup("429"), win_setup("431"), win_setup("430")];
        assert_eq!(
            pick_latest_installable_release(&mixed, "windows").unwrap()["tag_name"]
                .as_str()
                .unwrap(),
            "v1.0.431"
        );

        // 非版本号的占位 tag 必须被跳过，不能把 "latest" 当版本号
        let with_placeholder: Vec<serde_json::Value> = vec![
            serde_json::json!({"tag_name": "latest", "assets": [{"name": "SinoCode_latest_x64-setup.exe"}]}),
            win_setup("432"),
        ];
        assert_eq!(
            pick_latest_installable_release(&with_placeholder, "windows").unwrap()["tag_name"]
                .as_str()
                .unwrap(),
            "v1.0.432"
        );

        // 空列表
        assert!(pick_latest_installable_release(&[], "windows").is_none());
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

    /// 回归（2026-12-13 审计）：预发布 tag 排在正式版前面时不得被选成 best。
    ///
    /// 旧实现 `None => true` 先收下 `v1.0.601-rc.1`，随后 `is_newer` 对解析
    /// 失败的 tag 恒 false → 正式版 v1.0.600 永远替换不了它；已装 v1.0.599 的
    /// 用户最终被告知「已是最新」，正式版更新被永久隐身。
    #[test]
    fn test_pick_skips_prerelease_tags() {
        let setup = |v: &str| {
            serde_json::json!({
                "tag_name": format!("v1.0.{v}"),
                "assets": [{"name": format!("SinoCode_1.0.{v}_x64-setup.exe")}]
            })
        };
        let releases: Vec<serde_json::Value> = vec![setup("601-rc.1"), setup("600")];
        let (_, tag, available) = decide_update_for_os("1.0.599", &releases, "windows").unwrap();
        assert_eq!(tag, "v1.0.600", "预发布 tag 不得压制正式版");
        assert!(available);
    }

    /// 核心回归（用户 2026-11-18 指出）：新版本只发 Windows 安装包时，
    /// macOS 用户必须看到自己平台能装的最高版本（1.0.598），而不是 1.0.600。
    #[test]
    fn test_decide_update_filters_by_platform() {
        let releases: Vec<serde_json::Value> = vec![
            serde_json::json!({
                "tag_name": "v1.0.598",
                "assets": [
                    {"name": "SinoCode_1.0.598_x64-setup.exe"},
                    {"name": "SinoCode_1.0.598_aarch64.dmg"}
                ]
            }),
            serde_json::json!({
                "tag_name": "v1.0.600",
                "assets": [
                    {"name": "SinoCode_1.0.600_x64-setup.exe"},
                    {"name": "SinoCode_CLI_1.0.600_win64.zip"}
                ]
            }),
        ];

        let (_, tag, available) = decide_update_for_os("1.0.590", &releases, "windows").unwrap();
        assert_eq!(tag, "v1.0.600");
        assert!(available, "Windows 有 1.0.600 安装包，应提示");

        let (_, tag, available) = decide_update_for_os("1.0.590", &releases, "macos").unwrap();
        assert_eq!(
            tag, "v1.0.598",
            "只有 Windows 包时 macOS 不得被提示到 1.0.600"
        );
        assert!(available, "macOS 仍有可装的 1.0.598");

        // 本平台已是最新的可安装版本 → 不提示（哪怕有更高版本的别家包）
        let (_, tag, available) = decide_update_for_os("1.0.598", &releases, "macos").unwrap();
        assert_eq!(tag, "v1.0.598");
        assert!(!available);

        // 完全没有本平台安装器 → None（不提示升级）
        assert!(decide_update_for_os("1.0.590", &releases, "linux").is_none());
    }

    /// GUI 安装器形态判定：CLI 便携 zip 不是 GUI 安装器，反之亦然。
    #[test]
    fn test_is_gui_installer_for_os() {
        assert!(is_gui_installer_for_os(
            "SinoCode_1.0.600_x64-setup.exe",
            "windows"
        ));
        assert!(!is_gui_installer_for_os(
            "SinoCode_CLI_1.0.600_win64.zip",
            "windows"
        ));
        assert!(is_gui_installer_for_os(
            "SinoCode_1.0.600_aarch64.dmg",
            "macos"
        ));
        assert!(!is_gui_installer_for_os(
            "SinoCode_CLI_1.0.600_macos.tar.gz",
            "macos"
        ));
        assert!(is_gui_installer_for_os(
            "SinoCode_1.0.600_amd64.AppImage",
            "linux"
        ));
        assert!(!is_gui_installer_for_os(
            "SinoCode_1.0.600_x64-setup.exe",
            "macos"
        ));
    }

    #[test]
    fn test_decide_update_on_gitee_order() {
        // 端到端守门：v1.0.430 用户（installed 430）在 Gitee 返回 [430, 431] 的顺序下，
        // 必须得到 latest=v1.0.431 + update_available=true。
        // 修复前取 first() → latest=v1.0.430 + update_available=false → 永远提示「已是最新」。
        let releases: Vec<serde_json::Value> = vec![
            serde_json::json!({"tag_name": "v1.0.430", "assets": []}),
            serde_json::json!({
                "tag_name": "v1.0.431",
                "html_url": "https://gitee.com/chydroid/sinocode/releases/tag/v1.0.431",
                "body": "## SinoCode v1.0.431",
                "assets": [{
                    "name": "SinoCode_1.0.431_x64-setup.exe",
                    "browser_download_url": "https://gitee.com/att/0",
                    "size": 20_773_183u64
                }]
            }),
        ];

        let (_latest, tag, available) =
            decide_update_for_os("1.0.430", &releases, "windows").expect("应有有效 release");
        assert_eq!(tag, "v1.0.431");
        assert!(available, "v1.0.430 用户必须能看到 v1.0.431 的更新");

        // 已是最新版 → 不提示
        let (_l, tag2, available2) = decide_update_for_os("1.0.431", &releases, "windows").unwrap();
        assert_eq!(tag2, "v1.0.431");
        assert!(!available2);

        // 落后两版 → 依然只提示最新那版（不能"倒退"到中间的 430）
        let (_l, tag3, available3) = decide_update_for_os("1.0.429", &releases, "windows").unwrap();
        assert_eq!(tag3, "v1.0.431");
        assert!(available3);
    }

    /// 两源合并：Gitee 落后、GitHub 更新时，合并列表应选 GitHub 的更高版本，
    /// 且 release_url 指向 GitHub（用户要求：两边都有更新只装更新的那个）。
    #[test]
    fn test_merged_sources_pick_higher_version() {
        let mut releases = vec![serde_json::json!({
            "tag_name": "v1.0.600",
            "html_url": "https://gitee.com/x/releases/tag/v1.0.600",
            "assets": [{"name": "SinoCode_1.0.600_x64-setup.exe", "browser_download_url": "https://gitee.com/setup", "size": 1}],
        })];
        releases.push(serde_json::json!({
            "tag_name": "v1.0.601",
            "html_url": "https://github.com/x/releases/tag/v1.0.601",
            "assets": [{"name": "SinoCode_1.0.601_x64-setup.exe", "browser_download_url": "https://github.com/setup", "size": 2}],
        }));
        let (latest, tag, available) =
            decide_update_for_os("1.0.600", &releases, "windows").expect("应有可安装 release");
        assert_eq!(tag, "v1.0.601");
        assert!(available);
        assert_eq!(
            latest["html_url"],
            "https://github.com/x/releases/tag/v1.0.601"
        );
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

    /// 回归：GitHub CI 的 CLI 包不带 “CLI” 字样（`sinocode-windows-amd64.exe.zip`），
    /// 旧实现要求 `name.contains("CLI")` → GitHub release 胜出时 CLI 下载入口静默为空。
    #[test]
    fn test_is_cli_zip_accepts_github_asset_names() {
        assert!(
            is_cli_zip_for_os("sinocode-windows-amd64.exe.zip", "windows"),
            "GitHub Windows CLI 包必须被识别"
        );
        assert!(is_cli_zip_for_os("sinocode-linux-amd64.tar.gz", "linux"));
        assert!(is_cli_zip_for_os(
            "SinoCode_CLI_1.0.650_win64.zip",
            "windows"
        ));
        // 跨平台不得命中
        assert!(!is_cli_zip_for_os("sinocode-linux-amd64.tar.gz", "windows"));
        assert!(!is_cli_zip_for_os("sinocode-macos-arm64.tar.gz", "windows"));
        // GUI 安装器不是 CLI 便携包
        assert!(!is_cli_zip_for_os(
            "SinoCode_1.0.650_x64-setup.exe",
            "windows"
        ));
    }

    /// U3：URL 末段是远端不可信元数据，路径分隔符 / `..` / 盘符与 ADS 冒号
    /// 一律拒绝，防止 `dest_dir.join` 逃出下载目录；查询串必须剥掉。
    #[test]
    fn test_safe_update_filename_rejects_traversal() {
        // 正常文件名与带查询串：剥离 ?query 后返回基名
        assert_eq!(
            safe_update_filename("https://h/d/SinoCode_1.0.650_x64-setup.exe").as_deref(),
            Some("SinoCode_1.0.650_x64-setup.exe")
        );
        assert_eq!(
            safe_update_filename("https://h/d/setup.exe?x=1").as_deref(),
            Some("setup.exe")
        );

        // 反斜杠分隔符（Windows 路径注入）
        assert_eq!(safe_update_filename(r"https://h/d/..\evil.exe"), None);
        assert_eq!(safe_update_filename(r"https://h/d/a\b.exe"), None);
        // `..` 上跳
        assert_eq!(safe_update_filename("https://h/d/..evil.exe"), None);
        // 盘符相对路径 `C:x.exe` 与 NTFS ADS `x.exe:stream`
        assert_eq!(safe_update_filename("https://h/d/C:x.exe"), None);
        assert_eq!(safe_update_filename("https://h/d/x.exe:ads"), None);
        // URL 末段为空：会把目录本身当目标
        assert_eq!(safe_update_filename("https://h/dir/"), None);
        assert_eq!(safe_update_filename(""), None);
    }

    /// U1：SHA256SUMS.txt 是附件的同目录兄弟资产；URL 无斜杠无法推导 → None。
    #[test]
    fn test_sha256_sums_url_sibling_derivation() {
        assert_eq!(
            sha256_sums_url_for("https://gitee.com/chydroid/sinocode/att/123").as_deref(),
            Some("https://gitee.com/chydroid/sinocode/att/SHA256SUMS.txt")
        );
        assert_eq!(
            sha256_sums_url_for("https://h/d/setup.exe?x=1").as_deref(),
            Some("https://h/d/SHA256SUMS.txt")
        );
        // 无斜杠 / 斜杠前为空：推导不出同目录地址
        assert_eq!(sha256_sums_url_for("setup.exe"), None);
        assert_eq!(sha256_sums_url_for("/setup.exe"), None);
    }

    /// U1：多行清单必须按**本附件基名**选行（CLI updater.rs 同语义），
    /// 不能拿首行（安装包）的哈希硬比 CLI zip；`*` 二进制前缀与相对路径
    /// 前缀剥掉、大小写不敏感；找不到本文件的行 → None。
    #[test]
    fn test_expected_sha256_for_multiline_picks_basename() {
        let sums = "AAAA  SinoCode_1.0.650_x64-setup.exe\nBBBB  SinoCode_CLI_1.0.650_win64.zip\n";
        // 按基名各取各的哈希（旧实现恒取首 token → CLI zip 校验必败）
        assert_eq!(
            expected_sha256_for(sums, "SinoCode_1.0.650_x64-setup.exe").as_deref(),
            Some("aaaa")
        );
        assert_eq!(
            expected_sha256_for(sums, "SinoCode_CLI_1.0.650_win64.zip").as_deref(),
            Some("bbbb")
        );
        // 基名匹配大小写不敏感，哈希统一小写
        assert_eq!(
            expected_sha256_for(sums, "sinocode_cli_1.0.650_WIN64.zip").as_deref(),
            Some("bbbb")
        );
        // 清单里没有本文件的行 → None，不得借用别的文件的哈希
        assert_eq!(expected_sha256_for(sums, "other.exe"), None);

        // sha256sum 二进制模式的 `*` 前缀 + 相对路径前缀都要剥掉
        let sums_prefixed = "CCCC  *./dist/sinocode-windows-amd64.exe.zip\nDDDD  other.tar.gz\n";
        assert_eq!(
            expected_sha256_for(sums_prefixed, "sinocode-windows-amd64.exe.zip").as_deref(),
            Some("cccc")
        );
        // 反斜杠相对路径前缀同样按基名匹配
        let sums_backslash = "EEEE  dist\\win\\setup.exe\nFFFF  x.zip\n";
        assert_eq!(
            expected_sha256_for(sums_backslash, "setup.exe").as_deref(),
            Some("eeee")
        );

        // 单行裸哈希清单：首 token 即期望值（可带文件名后缀），小写化
        assert_eq!(
            expected_sha256_for("ABCD\n", "any.exe").as_deref(),
            Some("abcd")
        );
        assert_eq!(
            expected_sha256_for("ABCD  any.exe", "any.exe").as_deref(),
            Some("abcd")
        );
        // 空清单
        assert_eq!(expected_sha256_for("", "x.exe"), None);
        assert_eq!(expected_sha256_for("\n  \n", "x.exe"), None);
    }

    /// U1：流式 SHA256 用 NIST 已知向量验证（"abc" 的标准 SHA256）。
    #[test]
    fn test_sha256_hex_of_file_known_vector() {
        let dir =
            std::env::temp_dir().join(format!("sinocode_update_sha256_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("abc.txt");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256_hex_of_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// U3：download_to_file 必须在发起任何网络请求前拒绝不安全文件名。
    #[tokio::test]
    async fn test_download_to_file_rejects_unsafe_filename() {
        let dir =
            std::env::temp_dir().join(format!("sinocode_update_reject_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // 路径穿越（反斜杠 + `..`）与空末段：一律 Err，不落任何文件
        for url in [r"https://h/d/..\evil.exe", "https://h/dir/"] {
            let err = download_to_file(url, &dir, 0, None::<fn(DownloadProgress)>)
                .await
                .expect_err("不安全文件名必须被拒绝");
            assert!(
                err.contains("不安全的下载文件名"),
                "应为文件名拒绝错误，got: {err}"
            );
        }
        // 目录可能被创建，但不得有任何下载产物（含 .part）
        if dir.exists() {
            assert_eq!(
                std::fs::read_dir(&dir).unwrap().count(),
                0,
                "拒绝后不得留下任何文件"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 回归（用户反馈：Windows 11 自动下载后数小时再点「立即安装并重启」失败）：
    /// 更新目录必须在持久化的本地数据目录下，不能再放会被存储感知清理的 %TEMP%。
    #[test]
    fn test_update_dir_is_persistent_not_temp() {
        let dir = get_update_dir();
        assert!(
            dir.ends_with(Path::new("sinocode").join(UPDATE_DIR_NAME)),
            "更新目录应在 <data_local_dir>/sinocode/updates 下，got: {dir:?}"
        );
        assert_ne!(
            dir,
            std::env::temp_dir().join("sinocode_update"),
            "更新目录不能是旧的 %TEMP%/sinocode_update"
        );
    }

    /// 引导脚本必须在跑安装器前检查安装包存在，缺失时写失败标记并重启旧版。
    #[test]
    fn test_windows_cmd_guards_missing_setup() {
        let script = windows_install_cmd(&sample_pending(), 1234);
        assert!(
            script.contains(r#"if not exist "%SETUP%""#),
            "must check installer exists before running NSIS, got:\n{script}"
        );
        assert!(
            script.contains("FAILED setup missing"),
            "missing installer must be logged, got:\n{script}"
        );
    }

    /// 安装前校验：文件不存在 / 不是文件 / 大小不符都拒绝，且错误信息可操作。
    #[test]
    fn test_verify_downloaded_installer_checks_presence_and_size() {
        let dir =
            std::env::temp_dir().join(format!("sinocode_update_verify_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("setup.exe");
        std::fs::write(&file, b"12345").unwrap();
        let p = file.to_string_lossy().to_string();

        assert!(verify_downloaded_installer(&p, 5).is_ok());
        assert!(verify_downloaded_installer(&p, 0).is_ok(), "0 表示大小未知");
        let err = verify_downloaded_installer(&p, 99).unwrap_err();
        assert!(err.contains("大小不匹配"), "{err}");

        let missing = dir.join("gone.exe").to_string_lossy().to_string();
        let err = verify_downloaded_installer(&missing, 5).unwrap_err();
        assert!(err.contains("不存在或已被系统清理"), "{err}");

        let dir_str = dir.to_string_lossy().to_string();
        let err = verify_downloaded_installer(&dir_str, 0).unwrap_err();
        assert!(err.contains("不是文件"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
