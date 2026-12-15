// =============================================================================
// SinoCode Plugins - 市场系统（Marketplace）
// =============================================================================
// 插件市场机制：
// 1. 市场清单：兼容 .claude-plugin/marketplace.json 格式
// 2. 市场源管理：添加/移除/更新 GitHub 仓库作为市场源
// 3. 技能安装：从市场源 git clone 并安装到本地目录
// 4. 配置持久化：~/.sinocode/marketplaces.json
//
// 支持的源格式：
// - "owner/repo" → GitHub 仓库
// - "https://github.com/owner/repo" → GitHub URL
// - "/path/to/dir" → 本地路径
//
// 安装作用域：
// - user：~/.sinocode/skills/{name}/
// - project：.sinocode/skills/{name}/
// =============================================================================

use crate::error::{PluginError, PluginResult};
use crate::install_record::{
    now_iso8601, scope_base, InstallLock, InstallOrigin, InstallRecord, RecordKind,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{info, warn};

/// Windows 创建进程时隐藏控制台窗口的标志。
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// 创建 tokio 外部命令，Windows 平台自动附加 `CREATE_NO_WINDOW` 标志。
fn tokio_command_no_window(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    // Windows 分支需要 mut 以便调用 creation_flags；Unix 上该绑定不可变。
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 创建同步外部命令，Windows 平台自动附加 `CREATE_NO_WINDOW` 标志。
fn std_command_no_window(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    // Windows 分支需要 mut 以便调用 creation_flags；Unix 上该绑定不可变。
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut cmd = std::process::Command::new(program);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// git clone 超时秒数
const GIT_CLONE_TIMEOUT_SECS: u64 = 120;

/// 执行 git clone 并附加超时保护
///
/// 网络挂起、HTTPS 凭据提示、host key 验证等场景会导致 git clone 无限阻塞。
/// 超时后通过 `kill_on_drop` 自动 kill 子进程并返回错误，防止 tokio worker 线程被永久占用。
async fn git_clone_with_timeout(
    args: &[&str],
    dest: &std::path::Path,
) -> Result<std::process::Output, PluginError> {
    let child = tokio_command_no_window("git")
        .args(args)
        .arg(dest)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| PluginError::Other(format!("git clone 启动失败: {}", e)))?;

    let timeout = std::time::Duration::from_secs(GIT_CLONE_TIMEOUT_SECS);
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(result) => result.map_err(|e| PluginError::Other(format!("git clone 执行失败: {}", e))),
        Err(_) => {
            // 超时：wait_with_output 的 future 被 drop，child 也随之 drop，
            // kill_on_drop(true) 确保底层 git 进程被 kill
            Err(PluginError::Other(format!(
                "git clone 超时（{}秒），可能网络不通或需要凭据",
                GIT_CLONE_TIMEOUT_SECS
            )))
        }
    }
}

/// git 短操作（rev-parse / fetch / checkout / ls-remote）超时秒数
///
/// 与 clone 分开：这些命令在本地仓库上应当是毫秒级，卡住通常意味着网络抓取，
/// 30 秒以上没有意义。
const GIT_OPS_TIMEOUT_SECS: u64 = 60;

/// 执行一条 git 命令，`cwd` 为 None 时在进程当前目录执行
async fn git_run(args: &[&str], cwd: Option<&Path>) -> PluginResult<std::process::Output> {
    let mut cmd = tokio_command_no_window("git");
    cmd.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let child = cmd
        .spawn()
        .map_err(|e| PluginError::Other(format!("git {} 启动失败: {}", args.join(" "), e)))?;
    let timeout = std::time::Duration::from_secs(GIT_OPS_TIMEOUT_SECS);
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(result) => result
            .map_err(|e| PluginError::Other(format!("git {} 执行失败: {}", args.join(" "), e))),
        Err(_) => Err(PluginError::Other(format!(
            "git {} 超时（{}秒）",
            args.join(" "),
            GIT_OPS_TIMEOUT_SECS
        ))),
    }
}

/// 提交号合法性：只接受 7–40 位十六进制。
///
/// 记录里的 commit 会被拼进 `git fetch`/`git checkout` 参数，必须先确认它不是
/// `-` 开头的选项、也不是任意 ref 名。
fn is_commit_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// 读取仓库 HEAD 的提交号；不是 git 仓库、git 不可用或超时都返回 None
///
/// 提交号只用于诊断与回滚，取不到不该让安装失败。
async fn git_head_commit(repo: &Path) -> Option<String> {
    let out = git_run(&["rev-parse", "HEAD"], Some(repo)).await.ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if is_commit_sha(&sha) {
        Some(sha)
    } else {
        None
    }
}

/// 查询远端当前提交号（不下载内容），用于 `plugin update` 判断内容有没有变
async fn git_remote_commit(url: &str, branch: Option<&str>) -> PluginResult<String> {
    validate_git_url(url)?;
    let target = match branch {
        Some(b) => {
            validate_branch(b)?;
            format!("refs/heads/{}", b)
        }
        None => "HEAD".to_string(),
    };
    let out = git_run(&["ls-remote", url, &target], None).await?;
    if !out.status.success() {
        return Err(PluginError::Other(format!(
            "git ls-remote 失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let sha = stdout
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or_default()
        .to_string();
    if !is_commit_sha(&sha) {
        return Err(PluginError::Other(format!(
            "远端未给出可识别的提交号（{} {}）",
            url, target
        )));
    }
    Ok(sha)
}

/// 按提交号抓取仓库内容到 `dest`
///
/// 先浅克隆再精确 fetch 目标提交（快），失败退回完整克隆后 checkout（慢但通用：
/// 多数自建 Git 服务没开 `uploadpack.allowAnySHA1InWant`，本地路径仓库也常拒绝
/// 按 SHA 抓取）。
async fn git_clone_at_commit(url: &str, commit: &str, dest: &Path) -> PluginResult<()> {
    validate_git_url(url)?;
    if !is_commit_sha(commit) {
        return Err(PluginError::Other(format!(
            "无效的目标提交号: {}（应为 7–40 位十六进制）",
            commit
        )));
    }

    let shallow = git_clone_with_timeout(&["clone", "--quiet", "--depth", "1", url], dest).await;
    if let Ok(out) = &shallow {
        if out.status.success() {
            let fetched = git_run(&["fetch", "--depth", "1", "origin", commit], Some(dest)).await;
            if matches!(&fetched, Ok(o) if o.status.success()) {
                let checked_out = git_run(
                    &["checkout", "--force", "--quiet", "FETCH_HEAD"],
                    Some(dest),
                )
                .await;
                if matches!(&checked_out, Ok(o) if o.status.success()) {
                    return Ok(());
                }
            }
        }
    }
    // 快路径没成功：目录里是浅克隆的默认分支内容，必须清掉重来
    let _ = tokio::fs::remove_dir_all(dest).await;

    let full = git_clone_with_timeout(&["clone", "--quiet", url], dest).await?;
    if !full.status.success() {
        return Err(PluginError::Other(format!(
            "git clone 失败: {}",
            String::from_utf8_lossy(&full.stderr).trim()
        )));
    }
    let checked_out = git_run(&["checkout", "--force", "--quiet", commit], Some(dest)).await?;
    if !checked_out.status.success() {
        return Err(PluginError::Other(format!(
            "提交 {} 在仓库 {} 中不存在或不可检出: {}",
            commit,
            url,
            String::from_utf8_lossy(&checked_out.stderr).trim()
        )));
    }
    Ok(())
}

// =============================================================================
// 数据结构
// =============================================================================
/// 市场清单中的单个技能/插件条目
///
/// 兼容 .claude-plugin/marketplace.json 中的条目格式。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketplaceSkillEntry {
    /// 技能/插件名称（唯一标识）
    pub name: String,
    /// 简短描述
    #[serde(default)]
    pub description: String,
    /// 版本号
    #[serde(default = "default_version")]
    pub version: String,
    /// 在仓库中的相对路径（如 "skills/my-skill" 或 "plugins/my-plugin"）
    #[serde(default)]
    pub path: String,
    /// 作者
    #[serde(default)]
    pub author: Option<String>,
    /// 分类标签
    #[serde(default)]
    pub tags: Vec<String>,
    /// 触发词
    #[serde(default)]
    pub triggers: Vec<String>,
    /// 条目类型（skill / plugin / agent / command）
    #[serde(default = "default_entry_type")]
    pub entry_type: String,
    /// 图标（emoji / 图片 URL / 仓库相对路径；前端无图标时回退字母头像）
    #[serde(default)]
    pub icon: Option<String>,
}

fn default_version() -> String {
    "1.0.0".to_string()
}

fn default_entry_type() -> String {
    "skill".to_string()
}

/// 市场清单（对应 .claude-plugin/marketplace.json）
///
/// R17-DEEP-032: 支持两种清单格式：
/// - 旧格式：顶层直接是 `skills: [ {name, description, path, ...} ]`
/// - 新格式（Claude Code 现行）：顶层是 `plugins: [ {name, description, author
///   category, source:{path,...}} ]`，每个成员通过 `source.path` 指向仓库内目录。
///
/// 通过自定义 Deserialize 将两种格式统一归一化为 `skills` 列表。
#[derive(Debug, Clone, Serialize)]
pub struct MarketplaceManifest {
    /// 市场名称
    pub name: String,
    /// 市场描述
    #[serde(default)]
    pub description: String,
    /// 市场中的技能/插件列表
    #[serde(default)]
    pub skills: Vec<MarketplaceSkillEntry>,
}

/// 新格式（plugins）清单的原始条目，用于反序列化后归一化。
#[derive(Debug, Deserialize)]
struct MarketplacePluginEntryRaw {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: Option<serde_json::Value>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    source: Option<serde_json::Value>,
    #[serde(default)]
    icon: Option<String>,
}

impl<'de> Deserialize<'de> for MarketplaceManifest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            name: String,
            #[serde(default)]
            description: String,
            #[serde(default)]
            skills: Vec<MarketplaceSkillEntry>,
            #[serde(default)]
            plugins: Vec<MarketplacePluginEntryRaw>,
        }

        let raw = Raw::deserialize(deserializer)?;
        let mut skills = raw.skills;
        for p in raw.plugins {
            // 提取 source.path（新格式 git-subdir 的仓库内路径）；缺省用插件名
            let path = match &p.source {
                Some(serde_json::Value::Object(map)) => map
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&p.name)
                    .to_string(),
                Some(serde_json::Value::String(s)) => s.clone(),
                _ => p.name.clone(),
            };
            // author 既可能是字符串也可能是 { "name": ... }
            let author = match &p.author {
                Some(serde_json::Value::String(s)) => Some(s.to_string()),
                Some(serde_json::Value::Object(map)) => map
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                _ => None,
            };
            let tags = p.category.map(|c| vec![c]).unwrap_or_default();
            skills.push(MarketplaceSkillEntry {
                name: p.name,
                description: p.description,
                version: "1.0.0".to_string(),
                path,
                author,
                tags,
                triggers: Vec::new(),
                entry_type: "plugin".to_string(),
                icon: p.icon,
            });
        }
        Ok(MarketplaceManifest {
            name: raw.name,
            description: raw.description,
            skills,
        })
    }
}

/// 插件包清单（对应 .claude-plugin/plugin.json）
///
/// 插件作者信息
///
/// Claude Code 的 `plugin.json` 中 `author` 有两种写法：
/// - 字符串：`"author": "Matt Pocock"`
/// - 对象：`"author": { "name": "Matt Pocock", "url": "https://www.aihero.dev" }`
///
/// 官方插件包（mattpocock/skills 等）用的是对象写法。若把该字段硬声明为
/// `Option<String>`，serde 解析会整体失败 → 插件包被误判为"非插件包"，
/// 连带安装目录名降级成仓库名（如 `plugins/skills` 而非 `plugins/mattpocock-skills`）。
/// 这里用 untagged 枚举同时兼容两种写法。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PluginAuthor {
    /// 纯字符串写法
    Name(String),
    /// 对象写法（Claude Code 官方格式）
    Object {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        email: Option<String>,
    },
}

impl PluginAuthor {
    /// 取出可展示的作者名：对象写法优先 name，其次 url / email
    pub fn display_name(&self) -> String {
        match self {
            PluginAuthor::Name(s) => s.clone(),
            PluginAuthor::Object { name, url, email } => name
                .clone()
                .or_else(|| url.clone())
                .or_else(|| email.clone())
                .unwrap_or_else(|| "unknown".to_string()),
        }
    }
}

impl std::fmt::Display for PluginAuthor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

/// 兼容 插件包元数据格式。一个完整插件包至少包含
/// `.claude-plugin/plugin.json`，并可携带 commands/agents/skills/hooks/.mcp.json
/// 等多种组件目录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    /// 插件唯一标识（小写、允许连字符）
    pub name: String,
    /// 简短描述（缺省为空，避免缺少该字段时整个清单解析失败）
    #[serde(default)]
    pub description: String,
    /// 语义化版本号
    #[serde(default = "default_version")]
    pub version: String,
    /// 作者或组织（字符串 / 对象两种写法）
    #[serde(default)]
    pub author: Option<PluginAuthor>,
    /// 源码仓库 URL
    #[serde(default)]
    pub repository: Option<String>,
    /// 主页 URL
    #[serde(default)]
    pub homepage: Option<String>,
    /// 许可证标识
    #[serde(default)]
    pub license: Option<String>,
    /// 搜索标签
    #[serde(default)]
    pub keywords: Vec<String>,
    /// 插件依赖（插件名 → 版本约束）
    #[serde(default)]
    pub dependencies: std::collections::HashMap<String, String>,
    /// 插件包显式声明的技能路径（相对插件根目录，如 `./skills/engineering/tdd`）
    ///
    /// 声明存在时以清单为准（作者可借此排除实验性技能）；缺失时按目录结构自动发现。
    #[serde(default)]
    pub skills: Vec<String>,
}

impl PluginManifest {
    /// 从指定目录的 .claude-plugin/plugin.json 加载清单
    ///
    /// 返回值语义：
    /// - `Ok(Some(manifest))`：文件存在且解析成功
    /// - `Ok(None)`：文件不存在（视为非插件包，非错误）
    /// - `Err(e)`：文件存在但读取或解析失败（调用方应记录并处理）
    ///
    /// R10-DEEP-024: 修复错误吞噬。原实现用 `.ok()` 把解析失败静默转为 None，
    /// 与"文件不存在"不可区分，导致损坏的 plugin.json 被误判为"非插件包"，
    /// 安装流程静默走错分支（独立技能而非完整插件包），用户无法得到反馈。
    pub fn load_from_dir(dir: &Path) -> PluginResult<Option<Self>> {
        let path = dir.join(".claude-plugin").join("plugin.json");
        if !path.exists() {
            return Ok(None);
        }
        let content = std::fs::read_to_string(&path)
            .map_err(|e| PluginError::Other(format!("读取 plugin.json 失败 {:?}: {}", path, e)))?;
        let manifest: Self = serde_json::from_str(&content)
            .map_err(|e| PluginError::Other(format!("解析 plugin.json 失败 {:?}: {}", path, e)))?;
        Ok(Some(manifest))
    }
}

/// 已注册的市场源
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketplaceSource {
    /// 市场名称（用户自定义或默认）
    pub name: String,
    /// 源类型：github / git / local
    pub source_type: String,
    /// 原始源字符串（如 "owner/repo" 或 URL 或本地路径）
    pub source: String,
    /// 克隆/拉取 URL
    pub url: String,
    /// 默认分支
    #[serde(default = "default_branch")]
    pub branch: String,
    /// 添加时间（ISO 8601）
    pub added_at: String,
    /// 最后更新时间
    pub last_updated: String,
}

fn default_branch() -> String {
    "main".to_string()
}

/// 校验 Git 分支名，防止选项注入与路径遍历。
fn validate_branch(branch: &str) -> PluginResult<()> {
    if branch.is_empty() {
        return Err(PluginError::Other("分支名不能为空".to_string()));
    }
    if branch.starts_with('-') {
        return Err(PluginError::Other(format!(
            "分支名不能以 '-' 开头: {}",
            branch
        )));
    }
    if branch.contains("..") || branch.contains('\\') || branch.contains('/') {
        return Err(PluginError::Other(format!(
            "分支名包含非法字符: {}",
            branch
        )));
    }
    Ok(())
}

/// 校验 Git URL，防止选项注入、路径遍历及 file:// 协议。
fn validate_git_url(url: &str) -> PluginResult<()> {
    if url.is_empty() {
        return Err(PluginError::Other("Git URL 不能为空".to_string()));
    }
    if url.starts_with('-') {
        return Err(PluginError::Other(format!(
            "Git URL 不能以 '-' 开头: {}",
            url
        )));
    }
    if url.contains("..") {
        return Err(PluginError::Other(format!("Git URL 包含路径遍历: {}", url)));
    }
    let lower = url.to_lowercase();
    if lower.starts_with("file://") {
        return Err(PluginError::Other(
            "不允许使用 file:// 协议克隆 Git 仓库".to_string(),
        ));
    }
    Ok(())
}

impl MarketplaceSource {
    /// 创建 Anthropic 官方插件市场源（200+ 大厂插件）
    ///
    /// 实际仓库 anthropics/claude-plugins-official，已通过调研确认存在且活跃维护。
    /// 含 Adobe、Google、AWS、Microsoft、Shopify、Vercel、Stripe 等大厂插件。
    pub fn anthropic_official() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            name: "anthropic-official".to_string(),
            source_type: "github".to_string(),
            source: "anthropics/claude-plugins-official".to_string(),
            url: "https://github.com/anthropics/claude-plugins-official".to_string(),
            branch: "main".to_string(),
            added_at: now.clone(),
            last_updated: now,
        }
    }

    /// 创建 Anthropic Skills 市场源（官方 Skills 标准实现）
    ///
    /// 实际仓库 anthropics/skills，含 document-skills（pdf/xlsx/docx/pptx）、
    /// example-skills（12 个示例）、claude-api 等。
    pub fn anthropic_skills() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            name: "anthropic-skills".to_string(),
            source_type: "github".to_string(),
            source: "anthropics/skills".to_string(),
            url: "https://github.com/anthropics/skills".to_string(),
            branch: "main".to_string(),
            added_at: now.clone(),
            last_updated: now,
        }
    }

    /// 创建 Anthropic Claude Code 自带插件市场源（13 个官方插件）
    ///
    /// 实际仓库 anthropics/claude-code，含 agent-sdk-dev、code-review、
    /// commit-commands、feature-dev、frontend-design、hookify、plugin-dev 等。
    pub fn anthropic_claude_code() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            name: "anthropic-claude-code".to_string(),
            source_type: "github".to_string(),
            source: "anthropics/claude-code".to_string(),
            url: "https://github.com/anthropics/claude-code".to_string(),
            branch: "main".to_string(),
            added_at: now.clone(),
            last_updated: now,
        }
    }

    /// 创建社区市场源 wshobson/agents（94 个插件）
    ///
    /// 实际仓库 wshobson/agents，由 Seth Hobson 维护，覆盖文档、调试、Git PR、
    /// 安全、DevOps 等。已通过调研确认存在且活跃维护。
    pub fn wshobson_agents() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            name: "wshobson-agents".to_string(),
            source_type: "github".to_string(),
            source: "wshobson/agents".to_string(),
            url: "https://github.com/wshobson/agents".to_string(),
            branch: "main".to_string(),
            added_at: now.clone(),
            last_updated: now,
        }
    }

    /// OpenAI Codex 官方技能仓库源（openai/skills）。
    ///
    /// 技能在 `skills/.curated/<name>/SKILL.md`（44 个，与 Claude 同款 SKILL.md 标准），
    /// 无 marketplace.json，走 git clone + 技能扫描合成清单。
    /// 注意：openai/codex 是客户端本体仓库，不是技能仓库。
    pub fn codex_skills() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            name: "codex-skills".to_string(),
            source_type: "git".to_string(),
            source: "openai/skills".to_string(),
            url: "https://github.com/openai/skills".to_string(),
            branch: "main".to_string(),
            added_at: now.clone(),
            last_updated: now,
        }
    }

    /// DeepSeek Harness 官方仓库技能源（`.agents/skills` 目录式 + 包内扁平 .md）。
    ///
    /// 仓库 deepseek-ai/deepseek-harness（默认分支 master），无 marketplace.json，
    /// 走 git clone + 技能扫描合成清单（见 `synthesize_manifest`）。
    pub fn deepseek_harness() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            name: "deepseek-harness".to_string(),
            source_type: "git".to_string(),
            source: "deepseek-ai/deepseek-harness".to_string(),
            url: "https://github.com/deepseek-ai/deepseek-harness".to_string(),
            branch: "master".to_string(),
            added_at: now.clone(),
            last_updated: now,
        }
    }

    /// Pi 官方技能集合源（badlogic/pi-skills，Pi 官方文档唯一引用的技能仓库）。
    ///
    /// 根目录目录式 `<name>/SKILL.md`（8 个技能）；客户端本体仓 earendil-works/pi
    /// 只有 `.pi/skills` 少量扁平开发技能，不作为默认源。
    pub fn pi_skills() -> Self {
        let now = Utc::now().to_rfc3339();
        Self {
            name: "pi-skills".to_string(),
            source_type: "git".to_string(),
            source: "badlogic/pi-skills".to_string(),
            url: "https://github.com/badlogic/pi-skills".to_string(),
            branch: "main".to_string(),
            added_at: now.clone(),
            last_updated: now,
        }
    }

    /// 生态归属（供 UI 分组与入口链接），由 source/name 派生，无需额外字段。
    pub fn ecosystem(&self) -> &'static str {
        let s = self.source.to_lowercase();
        let n = self.name.to_lowercase();
        if s.starts_with("anthropics/") || n.starts_with("anthropic") || n.contains("claude") {
            "claude"
        } else if s.starts_with("openai/") || n.contains("codex") {
            "codex"
        } else if s.starts_with("deepseek-ai/") || n.contains("deepseek") || n.contains("dsh") {
            "dsh"
        } else if s.starts_with("badlogic/") || s.starts_with("earendil-works/") || n == "pi-skills"
        {
            "pi"
        } else {
            "community"
        }
    }
}

/// 默认源方案版本：v1 = 最初 4 源；v2 = 新增 Codex/DSH/Pi 生态技能源。
const DEFAULTS_VERSION: u32 = 2;

/// 市场配置文件（~/.sinocode/marketplaces.json）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MarketplaceConfig {
    /// 已注册的市场源列表
    #[serde(default)]
    pub marketplaces: Vec<MarketplaceSource>,
    /// 默认源方案版本：旧文件无此字段反序列化为 0，加载时一次性补齐
    /// 新生态默认源；补齐后用户删除的源不会被再次加回。
    #[serde(default)]
    defaults_version: u32,
    /// 市场清单缓存（市场名 → 最近一次成功拉取的清单）
    ///
    /// R17-DEEP-032: 网络不佳时（尤其是国内访问 GitHub），市场浏览可能全部拉取失败。
    /// 缓存上次成功的清单，网络失败时回退展示缓存，避免"一直转圈"空等。
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    manifest_cache: std::collections::HashMap<String, MarketplaceManifest>,
}

impl MarketplaceConfig {
    /// 写入某市场的清单缓存（成功拉取后调用）
    pub fn set_manifest_cache(&mut self, market_name: &str, manifest: MarketplaceManifest) {
        self.manifest_cache
            .insert(market_name.to_string(), manifest);
    }

    /// 读取某市场的清单缓存
    pub fn cached_manifest(&self, market_name: &str) -> Option<&MarketplaceManifest> {
        self.manifest_cache.get(market_name)
    }
    /// 默认配置路径: ~/.sinocode/marketplaces.json
    pub fn default_path() -> PluginResult<PathBuf> {
        let home =
            dirs::home_dir().ok_or_else(|| PluginError::Other("无法获取用户主目录".to_string()))?;
        Ok(home.join(".sinocode").join("marketplaces.json"))
    }

    /// 加载配置，如果不存在则用默认市场初始化
    ///
    /// R10-DEEP-024: 修复错误吞噬。原实现把所有 IO 错误（权限不足、磁盘错误等）
    /// 都当作"文件不存在"处理，静默用默认配置覆盖，可能丢失用户已有的市场配置。
    /// 现在区分 NotFound 与其他 IO 错误：仅 NotFound 时初始化默认配置，
    /// 其他错误返回默认配置但不尝试覆盖保存（避免损坏已有文件）。
    ///
    /// R16-DEEP-029: 加载后自动迁移旧版市场配置（清理不存在的源、补充新默认源）。
    pub async fn load() -> Self {
        let path = match Self::default_path() {
            Ok(p) => p,
            Err(e) => {
                warn!("获取市场配置路径失败: {}", e);
                return Self::with_defaults();
            }
        };

        let mut config = match tokio::fs::read_to_string(&path).await {
            Ok(content) => {
                serde_json::from_str(&content).unwrap_or_else(|e| {
                    // R10-DEEP-024: 解析失败时备份损坏文件，便于用户恢复
                    warn!(
                        "解析市场配置失败 {:?}: {}，备份损坏文件后使用默认配置",
                        path, e
                    );
                    let bak_path = path.with_extension("json.bak");
                    if let Err(rename_err) = std::fs::rename(&path, &bak_path) {
                        warn!("备份损坏的市场配置文件失败 {:?}: {}", path, rename_err);
                    }
                    Self::with_defaults()
                })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // 文件不存在，用默认配置初始化
                let config = Self::with_defaults();
                if let Err(save_err) = config.save().await {
                    warn!("保存默认市场配置失败: {}", save_err);
                }
                config
            }
            Err(e) => {
                // 其他 IO 错误（权限、磁盘等）：不覆盖已有文件
                warn!(
                    "读取市场配置失败 {:?}: {}，使用默认配置（不覆盖已有文件）",
                    path, e
                );
                Self::with_defaults()
            }
        };

        // R16-DEEP-029: 自动迁移旧版配置，如有变更则保存。
        // migrate_legacy 会补齐默认源；若每次加载都无条件执行，用户 remove 掉的
        // 默认源会在下次启动被加回。仅当配置仍含旧版遗留源时执行迁移。
        if config.needs_legacy_migration() && config.migrate_legacy().await {
            if let Err(e) = config.save().await {
                warn!("保存迁移后的市场配置失败: {}", e);
            }
        }

        // 已做过 legacy 迁移的存量配置不会再触发 migrate_legacy，
        // 新生态默认源（DSH/Pi）按 defaults_version 一次性补齐。
        if config.defaults_version < DEFAULTS_VERSION {
            config.supplement_new_defaults();
            if let Err(e) = config.save().await {
                warn!("保存补齐新生态默认源后的市场配置失败: {}", e);
            }
        }

        config
    }

    /// 保存配置到默认路径
    pub async fn save(&self) -> PluginResult<()> {
        let path = Self::default_path()?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let content = serde_json::to_string_pretty(self)?;
        // R15-DEEP-028: 改用原子写入（tempfile + persist），避免写入过程中崩溃
        // 导致 marketplaces.json 损坏为半截 JSON，下次启动时市场源配置丢失。
        // 对比：sinocode-server/src/handlers/files.rs:295 和 session.rs:80 已采用原子写入。
        sinocode_tools::atomic_write_file(&path, content.as_bytes())
            .await
            .map_err(|e| {
                crate::error::PluginError::Other(format!("原子写入市场配置失败: {}", e))
            })?;
        Ok(())
    }

    /// 使用默认市场源创建配置
    ///
    /// R16-DEEP-029: 替换原虚假市场源（claude-official/sinocode-official 指向不存在的仓库）
    /// 为 4 个经实际访问验证真实存在的市场源。详见调研报告。
    pub fn with_defaults() -> Self {
        Self {
            marketplaces: vec![
                MarketplaceSource::anthropic_official(),
                MarketplaceSource::anthropic_skills(),
                MarketplaceSource::anthropic_claude_code(),
                MarketplaceSource::wshobson_agents(),
                MarketplaceSource::codex_skills(),
                MarketplaceSource::deepseek_harness(),
                MarketplaceSource::pi_skills(),
            ],
            defaults_version: DEFAULTS_VERSION,
            manifest_cache: std::collections::HashMap::new(),
        }
    }

    /// 是否含需要迁移的旧版市场源标记。
    ///
    /// 迁移是升级期的一次性动作；已迁移配置（包括用户主动删除默认源后的状态）
    /// 不得再次触发默认源补回。
    fn needs_legacy_migration(&self) -> bool {
        self.marketplaces.iter().any(|m| {
            m.source == "sinocode-community/sinocode-skills-official"
                || (m.name == "claude-official" && m.source == "anthropics/claude-plugins-official")
        })
    }

    /// 迁移旧版市场配置
    ///
    /// R16-DEEP-029: 旧版本默认市场源 claude-official（指向 anthropics/claude-plugins-official）
    /// 和 sinocode-official（指向不存在的 sinocode-community/sinocode-skills-official）。
    /// 升级到新版本时，自动清理不存在的源并补充新的默认源，保留用户自定义源。
    pub async fn migrate_legacy(&mut self) -> bool {
        let mut changed = false;

        // 1. 移除指向不存在仓库的旧源（sinocode-community/sinocode-skills-official）
        let initial_len = self.marketplaces.len();
        self.marketplaces
            .retain(|m| m.source != "sinocode-community/sinocode-skills-official");
        if self.marketplaces.len() < initial_len {
            changed = true;
            info!("迁移：移除不存在的旧市场源 sinocode-official");
        }

        // 2. 将旧的 claude-official（指向 anthropics/claude-plugins-official）重命名为
        //    anthropic-official，避免与新的默认源重复
        for m in &mut self.marketplaces {
            if m.name == "claude-official" && m.source == "anthropics/claude-plugins-official" {
                m.name = "anthropic-official".to_string();
                changed = true;
                info!("迁移：将旧市场源 claude-official 重命名为 anthropic-official");
            }
        }

        // 3. 去重：确保不会有同名的市场源
        let mut seen = std::collections::HashSet::new();
        let mut deduped = Vec::new();
        for m in &self.marketplaces {
            if seen.insert(m.name.clone()) {
                deduped.push(m.clone());
            } else {
                changed = true;
                info!("迁移：移除重复的市场源 {}", m.name);
            }
        }
        self.marketplaces = deduped;

        // 4. 补充缺失的默认源（保留用户自定义源）
        let defaults = Self::with_defaults();
        for default in defaults.marketplaces {
            if !self.marketplaces.iter().any(|m| m.name == default.name) {
                self.marketplaces.push(default);
                changed = true;
                info!(
                    "迁移：补充默认市场源 {}",
                    self.marketplaces.last().unwrap().name
                );
            }
        }

        self.defaults_version = DEFAULTS_VERSION;
        changed
    }

    /// 一次性补齐新生态默认源（v2：Codex/DSH/Pi），保留用户自定义源与删除选择。
    ///
    /// 同时纠正早期 fallback 指向客户端本体仓库的源：openai/codex、earendil-works/pi
    /// 是客户端代码仓，真实技能仓应为 openai/skills、badlogic/pi-skills。
    fn supplement_new_defaults(&mut self) {
        for m in &mut self.marketplaces {
            if m.name == "codex-skills" && m.source == "openai/codex" {
                *m = MarketplaceSource::codex_skills();
            } else if m.name == "pi-skills" && m.source == "earendil-works/pi" {
                *m = MarketplaceSource::pi_skills();
            }
        }
        for default in [
            MarketplaceSource::codex_skills(),
            MarketplaceSource::deepseek_harness(),
            MarketplaceSource::pi_skills(),
        ] {
            if !self
                .marketplaces
                .iter()
                .any(|m| m.name == default.name || m.source == default.source)
            {
                info!("补齐新生态默认市场源 {}", default.name);
                self.marketplaces.push(default);
            }
        }
        self.defaults_version = DEFAULTS_VERSION;
    }

    /// 添加市场源
    pub fn add(&mut self, source: MarketplaceSource) {
        // 如果同名市场已存在，更新它
        if let Some(existing) = self.marketplaces.iter_mut().find(|m| m.name == source.name) {
            *existing = source;
        } else {
            self.marketplaces.push(source);
        }
    }

    /// 移除市场源
    pub fn remove(&mut self, name: &str) -> bool {
        let initial_len = self.marketplaces.len();
        self.marketplaces.retain(|m| m.name != name);
        self.marketplaces.len() < initial_len
    }

    /// 查找市场源
    pub fn find(&self, name: &str) -> Option<&MarketplaceSource> {
        self.marketplaces.iter().find(|m| m.name == name)
    }

    /// 更新市场源的最后更新时间
    pub fn touch(&mut self, name: &str) {
        if let Some(source) = self.marketplaces.iter_mut().find(|m| m.name == name) {
            source.last_updated = Utc::now().to_rfc3339();
        }
    }
}

// =============================================================================
// 安装结果类型
// =============================================================================

/// 已安装条目类型
///
/// 区分完整插件包与独立技能，便于调用方给出准确提示和后续加载。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstalledKind {
    /// 完整 Claude Code 插件包（含 .claude-plugin/plugin.json）
    Plugin,
    /// 独立技能（仅含 SKILL.md）
    Skill,
}

/// 安装结果
#[derive(Debug, Clone)]
pub struct InstalledEntry {
    /// 安装的名称（优先取 plugin.json 的 name，回退目录名）
    pub name: String,
    /// 安装类型
    pub kind: InstalledKind,
    /// 实际安装目录
    pub path: PathBuf,
    /// 落盘内容的提交号；本地源或抓取失败时为 None
    pub commit: Option<String>,
}

/// 一次安装落盘所需的全部上下文
///
/// 之前每个安装分支各自内联「dest 已存在就报错 + 复制 + 校验」，四份副本让原子性
/// 与安装记录很难对齐；收成一个结构后，落盘只有 [`MarketplaceClient::place`] 一条路径。
#[derive(Debug, Clone)]
struct InstallPlan<'a> {
    /// user / project
    scope: &'a str,
    project_root: Option<&'a Path>,
    /// 写进安装记录的来源（仓库/市场/本地路径 + 仓库内子路径）
    origin: InstallOrigin,
    /// true = 原子替换已存在目录（update / rollback）；false = 报错「请先卸载」
    overwrite: bool,
    /// 落盘内容的实际提交号
    commit: Option<String>,
    /// 版本声明（市场条目；插件包以内容自带的 plugin.json 为准）
    version: Option<String>,
}

/// `plugin update` 的结果
#[derive(Debug, Clone)]
pub enum UpdateOutcome {
    /// 上游提交与已安装记录一致，未动磁盘
    UpToDate { commit: String },
    /// 已原子替换；`previous_commit` 是被替换掉的版本（回滚目标）
    Updated {
        entry: InstalledEntry,
        previous_commit: Option<String>,
        /// 拉取市场清单失败的源
        warnings: Vec<String>,
    },
    /// 无法更新（无记录且市场里也找不到 / 本地源已消失）
    Skipped {
        reason: String,
        warnings: Vec<String>,
    },
}

impl From<InstalledKind> for RecordKind {
    fn from(k: InstalledKind) -> Self {
        match k {
            InstalledKind::Plugin => RecordKind::Plugin,
            InstalledKind::Skill => RecordKind::Skill,
        }
    }
}

impl From<RecordKind> for InstalledKind {
    fn from(k: RecordKind) -> Self {
        match k {
            RecordKind::Plugin => InstalledKind::Plugin,
            RecordKind::Skill => InstalledKind::Skill,
        }
    }
}

// =============================================================================
// 市场客户端
// =============================================================================

/// 市场客户端
///
/// 提供市场清单拉取和技能安装功能。
pub struct MarketplaceClient {
    http: reqwest::Client,
}

impl Default for MarketplaceClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketplaceClient {
    /// 创建市场客户端
    pub fn new() -> Self {
        // R11-DEEP-013: 之前 user_agent 硬编码 "sinocode-marketplace/0.1.10"，
        // 版本号不会随发布更新，导致服务端无法识别实际客户端版本用于兼容性判断。
        // 改为使用 CARGO_PKG_VERSION 宏，编译时自动注入当前 crate 版本。
        let user_agent = format!("sinocode-marketplace/{}", env!("CARGO_PKG_VERSION"));
        // R17-DEEP-032: 市场清单都是几 KB 的轻量 JSON，8s 超时足够；
        // 过长的超时（此前 30s）在多个源 × 多个 fallback URL 顺序尝试时，
        // 会让市场浏览长时间"转圈"，用户以为卡死。缩短后能快速失败并给出提示。
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(8))
            .user_agent(user_agent)
            .build()
            .unwrap_or_else(|e| {
                tracing::warn!("HTTP 客户端构建失败（{}），回退到仅保留超时的默认客户端", e);
                reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(8))
                    .build()
                    .unwrap_or_else(|e2| {
                        // R10-DEEP-024: 极端情况下两次构建都失败（如 TLS 后端不可用），
                        // 记 error 日志后返回默认客户端。默认客户端无超时配置，
                        // 可能在网络挂起时永久阻塞，但至少允许进程启动。
                        tracing::error!("默认 HTTP 客户端也构建失败（{}），网络功能可能不可用", e2);
                        reqwest::Client::new()
                    })
            });
        Self { http }
    }

    /// 解析源字符串为 MarketplaceSource
    ///
    /// 支持格式：
    /// - "owner/repo" → GitHub 源
    /// - "https://github.com/owner/repo" → GitHub 源
    /// - "https://gitee.com/owner/repo" → Gitee 源（国内加速）
    /// - "https://gitlab.com/owner/repo" → Git 源
    /// - "/path/to/dir" → 本地源
    pub fn parse_source(name: &str, source: &str) -> PluginResult<MarketplaceSource> {
        let now = Utc::now().to_rfc3339();
        let trimmed = source.trim();

        // 已知生态官方仓库：复用规范定义（source_type/branch 已实测），
        // 避免手动添加走 owner/repo 分支拿错分支（DSH 默认分支是 master）。
        let known = match trimmed.trim_end_matches(".git") {
            "deepseek-ai/deepseek-harness" | "https://github.com/deepseek-ai/deepseek-harness" => {
                Some(MarketplaceSource::deepseek_harness())
            }
            "openai/skills" | "https://github.com/openai/skills" => {
                Some(MarketplaceSource::codex_skills())
            }
            "badlogic/pi-skills" | "https://github.com/badlogic/pi-skills" => {
                Some(MarketplaceSource::pi_skills())
            }
            _ => None,
        };
        if let Some(mut canonical) = known {
            canonical.name = name.to_string();
            return Ok(canonical);
        }

        // 本地路径
        if trimmed.starts_with('/') || trimmed.starts_with('.') || Path::new(trimmed).is_absolute()
        {
            return Ok(MarketplaceSource {
                name: name.to_string(),
                source_type: "local".to_string(),
                source: trimmed.to_string(),
                url: trimmed.to_string(),
                branch: String::new(),
                added_at: now.clone(),
                last_updated: now,
            });
        }

        // GitHub URL
        if trimmed.starts_with("https://github.com/") {
            let url = trimmed.trim_end_matches(".git").to_string();
            let source_str = url
                .strip_prefix("https://github.com/")
                .unwrap_or(trimmed)
                .to_string();
            return Ok(MarketplaceSource {
                name: name.to_string(),
                source_type: "github".to_string(),
                source: source_str,
                url,
                branch: "main".to_string(),
                added_at: now.clone(),
                last_updated: now,
            });
        }

        // Gitee URL（国内可访问的 Git 托管平台）
        // R16-DEEP-030: 支持 gitee.com 源类型，方便国内用户使用 gitee 镜像
        if trimmed.starts_with("https://gitee.com/") {
            let url = trimmed.trim_end_matches(".git").to_string();
            let source_str = url
                .strip_prefix("https://gitee.com/")
                .unwrap_or(trimmed)
                .to_string();
            return Ok(MarketplaceSource {
                name: name.to_string(),
                source_type: "gitee".to_string(),
                source: source_str,
                url,
                branch: "master".to_string(), // gitee 默认分支多为 master
                added_at: now.clone(),
                last_updated: now,
            });
        }

        // 其他 Git URL
        if trimmed.starts_with("https://") || trimmed.starts_with("git@") {
            return Ok(MarketplaceSource {
                name: name.to_string(),
                source_type: "git".to_string(),
                source: trimmed.to_string(),
                url: trimmed.to_string(),
                branch: "main".to_string(),
                added_at: now.clone(),
                last_updated: now,
            });
        }

        // owner/repo 格式（GitHub 简写）
        if trimmed.matches('/').count() == 1 && !trimmed.contains(' ') {
            return Ok(MarketplaceSource {
                name: name.to_string(),
                source_type: "github".to_string(),
                source: trimmed.to_string(),
                url: format!("https://github.com/{}", trimmed),
                branch: "main".to_string(),
                added_at: now.clone(),
                last_updated: now,
            });
        }

        Err(PluginError::Other(format!(
            "无法解析市场源: {}（支持 owner/repo、GitHub URL、Gitee URL、本地路径）",
            source
        )))
    }

    /// 从市场源拉取清单
    ///
    /// 对于 GitHub 源：从 raw.githubusercontent.com 拉取，失败时尝试 jsdelivr CDN 等 fallback
    /// 对于 Gitee 源：从 gitee.com 拉取 raw 文件
    /// 对于 Git 源：git clone 后读取文件
    /// 对于本地源：直接读取文件
    pub async fn fetch_manifest(
        &self,
        source: &MarketplaceSource,
    ) -> PluginResult<MarketplaceManifest> {
        match source.source_type.as_str() {
            "github" => self.fetch_manifest_github(source).await,
            "gitee" => self.fetch_manifest_gitee(source).await,
            "git" => self.fetch_manifest_git(source).await,
            "local" => self.fetch_manifest_local(source).await,
            other => Err(PluginError::Other(format!("不支持的市场源类型: {}", other))),
        }
    }

    /// 尝试从指定 URL 列表中拉取并解析市场清单
    ///
    /// 按 urls 顺序尝试，第一个成功返回的响应用作解析。
    /// 用于 GitHub 直连失败时自动 fallback 到 jsdelivr CDN 等国内可访问镜像。
    async fn fetch_manifest_from_urls(
        &self,
        urls: &[String],
        source_name: &str,
    ) -> PluginResult<MarketplaceManifest> {
        let mut last_err: Option<PluginError> = None;
        for (idx, url) in urls.iter().enumerate() {
            info!("拉取市场清单 [{}/{}]: {}", idx + 1, urls.len(), url);
            match self.http.get(url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    return resp
                        .json::<MarketplaceManifest>()
                        .await
                        .map_err(|e| PluginError::Other(format!("解析市场清单失败: {}", e)));
                }
                Ok(resp) if resp.status() == 404 => {
                    // 404 不是网络错误，记日志后尝试下一个 URL
                    tracing::debug!("URL 返回 404: {}", url);
                    last_err = Some(PluginError::Other("市场清单不存在（HTTP 404）".to_string()));
                }
                Ok(resp) => {
                    tracing::debug!("URL 返回 HTTP {}: {}", resp.status(), url);
                    last_err = Some(PluginError::Other(format!(
                        "市场清单获取失败（HTTP {}）",
                        resp.status()
                    )));
                }
                Err(e) => {
                    // 网络错误（超时/连接失败）：尝试下一个 fallback URL
                    tracing::debug!("URL 网络错误 {}: {}", e, url);
                    last_err = Some(if e.is_timeout() {
                        PluginError::Other(format!("拉取市场清单超时: {}", e))
                    } else if e.is_connect() {
                        PluginError::Other(format!("无法连接: {}", e))
                    } else {
                        PluginError::Other(format!("获取市场清单失败: {}", e))
                    });
                }
            }
        }
        // 所有 URL 都失败，返回友好的综合错误
        let primary_url = urls.first().map(|u| u.as_str()).unwrap_or("(无)");
        Err(PluginError::Other(format!(
            "市场「{}」清单拉取失败：所有源均不可用（已尝试 {} 个地址）。最后一个错误：{}。建议：1) 检查网络；2) 在设置中改用 Gitee 镜像源；3) 配置系统代理。首个尝试地址: {}",
            source_name,
            urls.len(),
            last_err.map(|e| e.to_string()).unwrap_or_default(),
            primary_url
        )))
    }

    /// 从 GitHub 拉取清单（带国内 CDN fallback）
    ///
    /// R16-DEEP-030: 国内访问 raw.githubusercontent.com 经常超时或被屏蔽，
    /// 现按以下顺序尝试多个镜像：
    /// 1. raw.githubusercontent.com（直连）
    /// 2. jsdelivr CDN（cdn.jsdelivr.net，国内有节点）
    /// 3. gh-proxy.com 代理
    /// 4. ghproxy.net 代理（备用）
    /// 5. ghfast.top 代理（备用）
    ///
    /// 同时尝试 .claude-plugin/marketplace.json 和根目录 marketplace.json 两个路径。
    ///
    /// R17-DEEP-032: 候选 URL 较多，配合 8s 单请求超时与全局搜索超时，
    /// 即使全部失败也会在数秒内快速收敛，不会让市场浏览长时间转圈。
    async fn fetch_manifest_github(
        &self,
        source: &MarketplaceSource,
    ) -> PluginResult<MarketplaceManifest> {
        // 直连 + 各镜像的代理前缀（按成功率从高到低排列）
        let direct = format!(
            "raw.githubusercontent.com/{}/{}/",
            source.source, source.branch
        );
        let mirrors = [
            format!("https://{}", direct), // 直连
            // jsdelivr CDN 需要 owner/repo@branch，直接把 source.branch
            // 重复填到 repo 位置会得到 gh/owner/branch@branch/，永远 404。
            // 正确形态：gh/{owner}/{repo}@{branch}/，其中 owner/repo 取自
            // source.source（如 "anthropics/claude-plugins-official"）。
            format!(
                "https://cdn.jsdelivr.net/gh/{}@{}/",
                source.source, source.branch
            ),
            format!("https://gh-proxy.com/https://{}", direct),
            format!("https://ghproxy.net/https://{}", direct),
            format!("https://ghfast.top/https://{}", direct),
        ];

        // 两个候选路径：优先 .claude-plugin/marketplace.json，备选根目录 marketplace.json
        let paths: Vec<String> = [".claude-plugin/marketplace.json", "marketplace.json"]
            .iter()
            .flat_map(|p| mirrors.iter().map(move |base| format!("{}{}", base, p)))
            .collect();

        info!(
            "从 GitHub 拉取市场清单（含国内 CDN fallback）：{}（共 {} 个候选地址）",
            source.name,
            paths.len()
        );

        self.fetch_manifest_from_urls(&paths, &source.name).await
    }

    /// 从 Gitee 拉取清单（国内可访问）
    ///
    /// R16-DEEP-030: 支持 gitee.com 源类型，使用 gitee 的 raw 文件 URL。
    /// gitee raw URL 格式：https://gitee.com/{owner}/{repo}/raw/{branch}/{path}
    async fn fetch_manifest_gitee(
        &self,
        source: &MarketplaceSource,
    ) -> PluginResult<MarketplaceManifest> {
        let paths = [
            format!(
                "https://gitee.com/{}/raw/{}/.claude-plugin/marketplace.json",
                source.source, source.branch
            ),
            format!(
                "https://gitee.com/{}/raw/{}/marketplace.json",
                source.source, source.branch
            ),
        ];

        info!("从 Gitee 拉取市场清单: {}", source.name);
        self.fetch_manifest_from_urls(&paths, &source.name).await
    }

    /// 从 Git 仓库拉取清单
    async fn fetch_manifest_git(
        &self,
        source: &MarketplaceSource,
    ) -> PluginResult<MarketplaceManifest> {
        validate_branch(&source.branch)?;
        validate_git_url(&source.url)?;
        let tmp = tempfile::tempdir()?;
        let output = git_clone_with_timeout(
            &[
                "clone",
                "--depth",
                "1",
                "--branch",
                &source.branch,
                &source.url,
            ],
            tmp.path(),
        )
        .await?;

        if !output.status.success() {
            return Err(PluginError::Other(format!(
                "git clone 失败: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }

        // 优先读取 .claude-plugin/marketplace.json
        let manifest_path = tmp.path().join(".claude-plugin").join("marketplace.json");
        let path = if manifest_path.exists() {
            manifest_path
        } else {
            let alt_path = tmp.path().join("marketplace.json");
            if alt_path.exists() {
                alt_path
            } else {
                // 无 marketplace.json：从技能目录合成清单（Codex/DSH/Pi 集合仓库）
                let manifest = synthesize_manifest(tmp.path(), &source.name);
                if manifest.skills.is_empty() {
                    return Err(PluginError::Other(format!(
                        "市场清单不存在且仓库中未找到可安装技能: {}",
                        source.name
                    )));
                }
                return Ok(manifest);
            }
        };

        let content = tokio::fs::read_to_string(&path).await?;
        serde_json::from_str(&content)
            .map_err(|e| PluginError::Other(format!("解析市场清单失败: {}", e)))
    }

    /// 从本地路径读取清单
    async fn fetch_manifest_local(
        &self,
        source: &MarketplaceSource,
    ) -> PluginResult<MarketplaceManifest> {
        let manifest_path = Path::new(&source.source)
            .join(".claude-plugin")
            .join("marketplace.json");
        let path = if manifest_path.exists() {
            manifest_path
        } else {
            let alt_path = Path::new(&source.source).join("marketplace.json");
            if alt_path.exists() {
                alt_path
            } else {
                let manifest = synthesize_manifest(Path::new(&source.source), &source.name);
                if manifest.skills.is_empty() {
                    return Err(PluginError::Other(format!(
                        "本地市场清单不存在且未找到可安装技能: {}",
                        source.source
                    )));
                }
                return Ok(manifest);
            }
        };

        let content = tokio::fs::read_to_string(&path).await?;
        serde_json::from_str(&content)
            .map_err(|e| PluginError::Other(format!("解析市场清单失败: {}", e)))
    }

    /// 从市场安装技能/插件
    ///
    /// 策略：根据 source 类型拉取源 → 定位 entry.path 子目录 →
    /// 检测 `.claude-plugin/plugin.json` 决定安装类型与目标目录：
    /// - 完整插件包 → 复制到 `plugins/<name>/`
    /// - 独立技能 → 复制到 `skills/<name>/`
    ///
    /// 作用域由 `scope` 决定（user / project），项目级时需提供 project_root。
    /// 目标目录已存在时报错；要原子替换用 [`Self::update_skill_from_market`]。
    pub async fn install_skill(
        &self,
        source: &MarketplaceSource,
        entry: &MarketplaceSkillEntry,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        self.market_install_impl(source, entry, scope, project_root, false)
            .await
    }

    /// 从市场**原子替换**已安装的插件/技能（`plugin update` 用）
    ///
    /// 与 `install_skill` 的差别只在允许覆盖已存在目录，且旧内容不是先删后装：
    /// 新内容先在暂存区通过校验才换入，换入失败旧目录原样放回，
    /// 消灭「卸载成功 + 重装失败」的空窗。
    pub async fn update_skill_from_market(
        &self,
        source: &MarketplaceSource,
        entry: &MarketplaceSkillEntry,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        self.market_install_impl(source, entry, scope, project_root, true)
            .await
    }

    async fn market_install_impl(
        &self,
        source: &MarketplaceSource,
        entry: &MarketplaceSkillEntry,
        scope: &str,
        project_root: Option<&Path>,
        overwrite: bool,
    ) -> PluginResult<InstalledEntry> {
        info!(
            "{}: {} (来自市场 {})",
            if overwrite { "更新" } else { "安装" },
            entry.name,
            source.name
        );

        match source.source_type.as_str() {
            "local" => {
                let base = Path::new(&source.source);
                // R14-DEEP-002: 路径遍历校验，与 Git 源类型一致。
                // 防止恶意市场清单通过 entry.path="../../../.ssh" 逃逸源目录。
                let src_dir = if entry.path.is_empty() {
                    base.to_path_buf()
                } else {
                    join_within(base, &entry.path)?
                };
                if !src_dir.exists() {
                    return Err(PluginError::Other(format!(
                        "源目录不存在: {}",
                        src_dir.display()
                    )));
                }
                // 扁平 .md 技能（Pi/DSH）：归一化为 <name>/SKILL.md 再走统一安装
                let flat = self.materialize_flat_skill(&src_dir, &entry.name).await?;
                let src_dir = match &flat {
                    Some((_, d)) => d.clone(),
                    None => src_dir,
                };
                let resolved = resolve_installable_dir(&src_dir, &entry.name)?;
                let plan = InstallPlan {
                    scope,
                    project_root,
                    origin: InstallOrigin::Local {
                        path: src_dir.clone(),
                        marketplace: Some(source.name.clone()),
                        entry_path: entry.path.clone(),
                    },
                    overwrite,
                    // 本地市场目录常常本身就是 git 仓库：记下 HEAD 才答得出「装的是哪一版」
                    commit: git_head_commit(base).await,
                    version: Some(entry.version.clone()),
                };
                self.install_local_dir(&resolved, &entry.name, &plan).await
            }
            _ => {
                let tmp = tempfile::tempdir()?;
                let output = git_clone_with_timeout(
                    &[
                        "clone",
                        "--depth",
                        "1",
                        "--branch",
                        &source.branch,
                        &source.url,
                    ],
                    tmp.path(),
                )
                .await?;
                if !output.status.success() {
                    return Err(PluginError::Other(format!(
                        "git clone 失败: {}",
                        String::from_utf8_lossy(&output.stderr)
                    )));
                }

                let src_dir = if entry.path.is_empty() {
                    let fallback = tmp.path().join("skills").join(&entry.name);
                    if fallback.exists() {
                        fallback
                    } else {
                        tmp.path().to_path_buf()
                    }
                } else {
                    join_within(tmp.path(), &entry.path)?
                };
                if !src_dir.exists() {
                    return Err(PluginError::Other(format!(
                        "技能/插件目录在仓库中不存在: {}",
                        entry.path
                    )));
                }
                // 扁平 .md 技能（Pi/DSH）：归一化为 <name>/SKILL.md 再走统一安装
                let flat = self.materialize_flat_skill(&src_dir, &entry.name).await?;
                let src_dir = match &flat {
                    Some((_, d)) => d.clone(),
                    None => src_dir,
                };
                let resolved = resolve_installable_dir(&src_dir, &entry.name)?;
                let plan = InstallPlan {
                    scope,
                    project_root,
                    origin: InstallOrigin::Marketplace {
                        source: source.name.clone(),
                        url: source.url.clone(),
                        branch: Some(source.branch.clone()),
                        entry_path: entry.path.clone(),
                    },
                    overwrite,
                    commit: git_head_commit(tmp.path()).await,
                    version: Some(entry.version.clone()),
                };
                self.install_local_dir(&resolved, &entry.name, &plan).await
            }
        }
    }

    /// 从 Git URL 直接安装技能/插件
    ///
    /// git clone → 检测根目录是否为完整插件包 →
    /// - 是：复制根目录到 `plugins/<name>/`
    /// - 否：查找 SKILL.md 所在目录复制到 `skills/<name>/`
    ///
    /// 支持 GitHub 页面 URL（含 `/tree/`、`/blob/` 子路径形态）：
    /// 自动解析出可 clone 的仓库地址与子路径，子路径映射为集合仓库里要安装的技能目录。
    /// 例如 `https://github.com/mattpocock/skills/tree/main/agents-md/agent` 会先 clone
    /// `mattpocock/skills`，再定位 `agents-md/agent` 目录安装，等效于「用户丢一个
    /// GitHub 链接即可安装其中某个 skill」的体验。
    pub async fn install_from_git(
        &self,
        git_url: &str,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        info!("从 Git URL 安装: {}", git_url);
        self.git_install_impl(git_url, scope, project_root, false, None)
            .await
    }

    /// 按提交号从 Git 安装（`plugin rollback` 用）
    ///
    /// `commit` 走的是「浅抓取该提交，失败退回完整克隆后 checkout」，
    /// 并在检出后核对 HEAD，避免把「拿不到的提交」当成成功安装。
    pub async fn install_git_at_commit(
        &self,
        git_url: &str,
        commit: &str,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        info!("从 Git 按提交安装: {} @ {}", git_url, commit);
        self.git_install_impl(git_url, scope, project_root, true, Some(commit))
            .await
    }

    /// `git_url` 安装的统一实现
    ///
    /// `commit = Some(..)` 时按提交抓取并覆盖已存在目录；`overwrite` 控制
    /// 不带提交号的普通安装是否允许替换现有内容。
    async fn git_install_impl(
        &self,
        git_url: &str,
        scope: &str,
        project_root: Option<&Path>,
        overwrite: bool,
        commit: Option<&str>,
    ) -> PluginResult<InstalledEntry> {
        // GitHub 页面 URL 解析：分离出可 clone 的仓库地址 + 可选子路径
        let parsed = parse_github_url(git_url);
        let entry_name = parsed.subpath.clone().unwrap_or_default();
        validate_git_url(&parsed.repo_url)?;

        let tmp = tempfile::tempdir()?;
        match commit {
            Some(sha) => git_clone_at_commit(&parsed.repo_url, sha, tmp.path()).await?,
            None => {
                let output = git_clone_with_timeout(
                    &["clone", "--depth", "1", &parsed.repo_url],
                    tmp.path(),
                )
                .await?;
                if !output.status.success() {
                    return Err(PluginError::Other(format!(
                        "git clone 失败: {}",
                        String::from_utf8_lossy(&output.stderr)
                    )));
                }
            }
        }
        let actual_commit = git_head_commit(tmp.path()).await;
        if let Some(sha) = commit {
            if actual_commit.as_deref() != Some(sha) {
                return Err(PluginError::Other(format!(
                    "按提交抓取的内容与目标不一致（期望 {}，实得 {:?}）",
                    sha, actual_commit
                )));
            }
        }

        let plan = InstallPlan {
            scope,
            project_root,
            origin: InstallOrigin::Git {
                url: parsed.repo_url.clone(),
                branch: None,
                entry_path: entry_name.clone(),
            },
            overwrite,
            commit: actual_commit,
            // Git URL 安装没有市场条目，版本以内容自带的 plugin.json 为准
            version: None,
        };

        // 指定了子路径：先定位到该子目录，再按「子目录本身是插件包/技能/集合仓库」递归解析
        if !entry_name.is_empty() {
            let sub = join_within(tmp.path(), &entry_name)?;
            if !sub.exists() {
                return Err(PluginError::Other(format!(
                    "仓库中不存在指定子路径: {}（可能是分支名或路径拼写有误）",
                    entry_name
                )));
            }
            // 子目录若是完整插件包 → 直接按插件包安装；否则按技能目录安装
            let resolved = resolve_installable_dir(&sub, "")?;
            let name = dir_name(&resolved);
            let kind = if is_plugin_package(&resolved) {
                InstalledKind::Plugin
            } else {
                InstalledKind::Skill
            };
            return self.place(&resolved, kind, &name, &plan).await;
        }

        // 未指定子路径：优先检测根目录是否为完整插件包
        if is_plugin_package(tmp.path()) {
            // R10-DEEP-024: load_from_dir 现在返回 PluginResult<Option<_>>
            // 解析失败时返回 Err，避免损坏的 plugin.json 被静默跳过
            let manifest = match PluginManifest::load_from_dir(tmp.path()) {
                Ok(Some(m)) => Some(m),
                Ok(None) => None,
                Err(e) => {
                    warn!("加载插件清单失败，将使用仓库名作为名称: {}", e);
                    None
                }
            };
            let name = manifest
                .map(|m| m.name)
                .or_else(|| repo_name_from_url(&parsed.repo_url))
                .unwrap_or_else(|| "unknown".to_string());
            return self
                .place(tmp.path(), InstalledKind::Plugin, &name, &plan)
                .await;
        }

        // 回退：解析可安装的技能目录。集合仓库（多个技能、无插件包）会明确报错
        // 并列出候选，不再用 find_skill_dir 静默装第一个（可能装错）。
        // entry_name 传空：Git URL 安装没有市场条目名，跳过条目名匹配。
        let skill_dir = resolve_installable_dir(tmp.path(), "")?;
        // 根目录本身是技能时 skill_dir 就是随机暂存目录（.tmpXXXX），
        // 目录名不能当安装名（点开头会被 validate_plugin_name 拒绝）
        let skill_name = if skill_dir == tmp.path() {
            root_skill_install_name(&skill_dir, &parsed.repo_url)
        } else {
            dir_name(&skill_dir)
        };
        self.place(&skill_dir, InstalledKind::Skill, &skill_name, &plan)
            .await
    }

    /// 从 Git URL 安装「全部」技能（集合仓库场景）
    ///
    /// 对 GitHub 上的纯 skill 集合仓库（如 `mattpocock/skills`，根目录既不是
    /// 插件包也不是单个 SKILL.md，而是 N 个子目录各含一个 SKILL.md），
    /// 用户往往想一次性全部安装。本方法 clone 后用 `collect_skill_dirs`
    /// 收集全部技能目录，逐个安装到 `skills/<name>/`，已存在的目录自动跳过。
    ///
    /// 返回实际安装成功的条目列表（已跳过的不计入）。
    pub async fn install_all_skills_from_git(
        &self,
        git_url: &str,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<Vec<InstalledEntry>> {
        let parsed = parse_github_url(git_url);
        validate_git_url(&parsed.repo_url)?;
        info!("从 Git URL 安装全部技能: {}", git_url);

        let tmp = tempfile::tempdir()?;
        let output =
            git_clone_with_timeout(&["clone", "--depth", "1", &parsed.repo_url], tmp.path())
                .await?;
        if !output.status.success() {
            return Err(PluginError::Other(format!(
                "git clone 失败: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }

        let commit = git_head_commit(tmp.path()).await;

        // 子路径限定：只在指定子目录范围内收集技能
        let search_root = if let Some(subpath) = &parsed.subpath {
            let sub = join_within(tmp.path(), subpath)?;
            if !sub.exists() {
                return Err(PluginError::Other(format!(
                    "仓库中不存在指定子路径: {}",
                    subpath
                )));
            }
            sub
        } else {
            tmp.path().to_path_buf()
        };
        let search_rel = relative_within(tmp.path(), &search_root);

        let all_dirs = collect_skill_dirs(&search_root, 0);
        if all_dirs.is_empty() {
            // 根目录本身含 SKILL.md 时 collect_skill_dirs 不会收录根目录（它只看子目录）
            if search_root.join("SKILL.md").exists() {
                let entry = self
                    .install_single_skill_dir(
                        &search_root,
                        &parsed.repo_url,
                        &search_rel,
                        scope,
                        project_root,
                        commit.clone(),
                    )
                    .await?;
                return Ok(vec![entry]);
            }
            return Err(PluginError::Other(format!(
                "仓库 {} 中未找到任何可安装的技能（无 SKILL.md）",
                git_url
            )));
        }

        let mut installed: Vec<InstalledEntry> = Vec::new();
        for dir in all_dirs {
            let name = dir_name(&dir);
            let dest = get_install_dir(scope, &name, project_root)?;
            if dest.exists() {
                tracing::info!("技能 {} 已存在，跳过", name);
                continue;
            }
            let plan = InstallPlan {
                scope,
                project_root,
                origin: InstallOrigin::Git {
                    url: parsed.repo_url.clone(),
                    branch: None,
                    entry_path: relative_within(tmp.path(), &dir),
                },
                overwrite: false,
                commit: commit.clone(),
                version: None,
            };
            installed.push(self.place(&dir, InstalledKind::Skill, &name, &plan).await?);
        }
        info!("Git 集合仓库安装完成: 共 {} 个技能", installed.len());
        Ok(installed)
    }

    /// 内部辅助：把一个技能目录直接落盘（供 install_all_skills_from_git
    /// 处理"根目录本身就是一个技能"的退化场景）
    async fn install_single_skill_dir(
        &self,
        src_dir: &Path,
        repo_url: &str,
        entry_path: &str,
        scope: &str,
        project_root: Option<&Path>,
        commit: Option<String>,
    ) -> PluginResult<InstalledEntry> {
        // entry_path 为空 = 根目录本身是技能：src_dir 是随机暂存目录，
        // 目录名不能当安装名，改用 frontmatter 名 / 仓库名
        let skill_name = if entry_path.is_empty() {
            root_skill_install_name(src_dir, repo_url)
        } else {
            match src_dir.file_name().and_then(|n| n.to_str()) {
                Some(s) if !s.is_empty() => s.to_string(),
                _ => repo_name_from_url(repo_url).unwrap_or_else(|| "unknown".to_string()),
            }
        };
        let plan = InstallPlan {
            scope,
            project_root,
            origin: InstallOrigin::Git {
                url: repo_url.to_string(),
                branch: None,
                entry_path: entry_path.to_string(),
            },
            overwrite: false,
            commit,
            version: None,
        };
        self.place(src_dir, InstalledKind::Skill, &skill_name, &plan)
            .await
    }

    /// 从本地路径安装技能/插件
    ///
    /// 检测源目录是否含 `.claude-plugin/plugin.json` 决定安装类型，
    /// 自动选择 `plugins/<name>/` 或 `skills/<name>/` 作为目标。
    pub async fn install_from_path(
        &self,
        src_path: &Path,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        if !src_path.exists() || !src_path.is_dir() {
            return Err(PluginError::Other(format!(
                "源目录不存在或不是目录: {}",
                src_path.display()
            )));
        }
        let fallback_name = dir_name(src_path);
        let plan = InstallPlan {
            scope,
            project_root,
            origin: InstallOrigin::Local {
                path: src_path.to_path_buf(),
                marketplace: None,
                entry_path: String::new(),
            },
            overwrite: false,
            // 本地开发目录常常就是 git 仓库：记下 HEAD 才能回答「装的是哪一版」
            commit: git_head_commit(src_path).await,
            version: None,
        };
        self.install_local_dir(src_path, &fallback_name, &plan)
            .await
    }

    /// 按内容决定安装类型（完整插件包 / 独立技能），再交给 [`Self::place`] 落盘
    /// 扁平 .md 技能（Pi/DSH 生态）归一化：把 `<name>.md` 复制为临时目录下的
    /// `<name>/SKILL.md`，复用统一的目录式安装路径。非扁平（目录式）源返回 None。
    ///
    /// 返回的 TempDir 必须在安装完成前保持存活（技能文件落在其中）。
    async fn materialize_flat_skill(
        &self,
        src: &Path,
        name: &str,
    ) -> PluginResult<Option<(tempfile::TempDir, PathBuf)>> {
        if src.is_file() && src.extension().and_then(|e| e.to_str()) == Some("md") {
            let tmp = tempfile::tempdir()?;
            let skill_dir = tmp.path().join(name);
            tokio::fs::create_dir_all(&skill_dir).await?;
            tokio::fs::copy(src, skill_dir.join("SKILL.md")).await?;
            Ok(Some((tmp, skill_dir)))
        } else {
            Ok(None)
        }
    }

    async fn install_local_dir(
        &self,
        src_dir: &Path,
        fallback_name: &str,
        plan: &InstallPlan<'_>,
    ) -> PluginResult<InstalledEntry> {
        let (kind, name, content_version) = if is_plugin_package(src_dir) {
            // R10-DEEP-024: load_from_dir 返回 PluginResult<Option<_>>
            let manifest = match PluginManifest::load_from_dir(src_dir) {
                Ok(Some(m)) => Some(m),
                Ok(None) => None,
                Err(e) => {
                    warn!("加载插件清单失败，使用 fallback 名称: {}", e);
                    None
                }
            };
            let name = manifest
                .as_ref()
                .map(|m| m.name.clone())
                .unwrap_or_else(|| fallback_name.to_string());
            let content_version = manifest.map(|m| m.version);
            (InstalledKind::Plugin, name, content_version)
        } else {
            (InstalledKind::Skill, fallback_name.to_string(), None)
        };

        // 插件包自带的 plugin.json 版本是内容自身的声明，优先于市场清单的条目版本
        let mut effective = plan.clone();
        if content_version.is_some() {
            effective.version = content_version;
        }

        self.place(src_dir, kind, &name, &effective).await
    }

    /// 唯一的安装落盘路径：暂存 → 校验 → 交换 → 记录
    ///
    /// 三条不变量：
    /// 1. 新内容先在暂存目录里通过「可加载性」校验才换入，校验不过目标目录一个字节
    ///    都不动——继续杜绝 R-FIX-2026-10-12 的幽灵安装，且不再先删后装；
    /// 2. 换入失败尽力把旧内容放回；连放回也失败时，错误里给出旧内容的确切路径；
    /// 3. 记录写失败只 warn：记录服务诊断与回滚，不该反过来决定安装成败。
    async fn place(
        &self,
        src_dir: &Path,
        kind: InstalledKind,
        name: &str,
        plan: &InstallPlan<'_>,
    ) -> PluginResult<InstalledEntry> {
        let dest = match kind {
            InstalledKind::Plugin => get_plugin_install_dir(plan.scope, name, plan.project_root)?,
            InstalledKind::Skill => get_install_dir(plan.scope, name, plan.project_root)?,
        };
        if dest.exists() && !plan.overwrite {
            return Err(PluginError::Other(format!(
                "目标目录已存在: {}（请先卸载）",
                dest.display()
            )));
        }
        // rename 不会替你建父目录：首次装进某个作用域时 skills/、plugins/ 还不存在
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| {
                PluginError::Other(format!("创建安装目录失败 {}: {}", parent.display(), e))
            })?;
        }

        let staging_root = staging_dir(plan.scope, plan.project_root, name).await?;
        let staging = staging_root.join("content");
        let rollback = staging_root.join("rollback");
        tokio::fs::create_dir_all(&staging)
            .await
            .map_err(|e| PluginError::Other(format!("创建暂存目录失败: {}", e)))?;
        if let Err(e) = copy_dir_recursive(src_dir, &staging).await {
            let _ = tokio::fs::remove_dir_all(&staging_root).await;
            return Err(e);
        }

        let marker_missing = match kind {
            InstalledKind::Plugin => !staging.join(".claude-plugin").join("plugin.json").exists(),
            InstalledKind::Skill => !staging.join("SKILL.md").exists(),
        };
        if marker_missing {
            let _ = tokio::fs::remove_dir_all(&staging_root).await;
            return Err(PluginError::Other(format!(
                "安装内容校验失败：{} 缺少 {}（已丢弃暂存内容，目标目录未改动）。该市场条目的 path 可能指向了错误目录。",
                src_dir.display(),
                match kind {
                    InstalledKind::Plugin => ".claude-plugin/plugin.json",
                    InstalledKind::Skill => "SKILL.md",
                }
            )));
        }

        if dest.exists() {
            // 旧内容先让位，新内容再换入：两步之间目标目录不存在的时间窗口
            // 只有一次 rename，且失败时能原样放回
            tokio::fs::rename(&dest, &rollback).await.map_err(|e| {
                PluginError::Other(format!("旧目录让位失败 {}: {}", dest.display(), e))
            })?;
            if let Err(e) = tokio::fs::rename(&staging, &dest).await {
                return Err(match tokio::fs::rename(&rollback, &dest).await {
                    Ok(()) => PluginError::Other(format!(
                        "新内容换入 {} 失败，旧目录已原样保留: {}",
                        dest.display(),
                        e
                    )),
                    Err(revert_err) => PluginError::Other(format!(
                        "新内容换入 {} 失败，且旧目录未能放回：旧内容仍在 {}，请手工移回（换入错误 {} / 回滚错误 {}）",
                        dest.display(),
                        rollback.display(),
                        e,
                        revert_err
                    )),
                });
            }
        } else if let Err(e) = tokio::fs::rename(&staging, &dest).await {
            let _ = tokio::fs::remove_dir_all(&staging_root).await;
            return Err(PluginError::Other(format!(
                "新内容换入 {} 失败: {}",
                dest.display(),
                e
            )));
        }
        let _ = tokio::fs::remove_dir_all(&staging_root).await;

        let record = InstallRecord {
            name: name.to_string(),
            kind: kind.into(),
            path: dest.clone(),
            origin: plan.origin.clone(),
            version: plan.version.clone(),
            commit: plan.commit.clone(),
            previous_commit: None,
            installed_at: now_iso8601(),
        };
        if let Err(e) = write_install_record(plan.scope, plan.project_root, record).await {
            warn!("安装已生效但写入安装记录失败（更新/回滚信息不可用）: {}", e);
        }

        match kind {
            InstalledKind::Plugin => info!("插件包安装成功: {} → {}", name, dest.display()),
            InstalledKind::Skill => info!("技能安装成功: {} → {}", name, dest.display()),
        }
        Ok(InstalledEntry {
            name: name.to_string(),
            kind,
            path: dest,
            commit: plan.commit.clone(),
        })
    }

    /// 在所有已配置市场源中按名字搜索条目
    ///
    /// 同时返回拉取失败的源说明——「市场里没有」和「市场连不上」对用户是两件事。
    pub async fn find_market_entry(
        &self,
        name: &str,
    ) -> (
        Option<(MarketplaceSource, MarketplaceSkillEntry)>,
        Vec<String>,
    ) {
        let config = MarketplaceConfig::load().await;
        let mut warnings = Vec::new();
        for source in &config.marketplaces {
            match self.fetch_manifest(source).await {
                Ok(manifest) => {
                    if let Some(entry) = manifest.skills.iter().find(|s| s.name == name) {
                        return (Some((source.clone(), entry.clone())), warnings);
                    }
                }
                Err(e) => warnings.push(format!("无法从市场 {} 拉取清单: {}", source.name, e)),
            }
        }
        (None, warnings)
    }

    /// 更新一个已安装的插件/技能（原子替换）
    ///
    /// 判据来自安装记录：上游提交号与记录一致时 `UpToDate`，不动磁盘、不删目录。
    /// 没有记录（更早版本装的）时退回「在市场源里按名字找条目并覆盖安装」。
    /// 本地来源的安装从原路径再复制一次。
    pub async fn update_install(
        &self,
        name: &str,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<UpdateOutcome> {
        // 更新的前提是「这里已经装了东西」，否则没有记录时会把更新变成新装一份
        let already_installed = get_plugin_install_dir(scope, name, project_root)?.is_dir()
            || get_install_dir(scope, name, project_root)?.is_dir();
        if !already_installed {
            return Err(PluginError::Other(format!(
                "{} 在 {} 作用域没有已安装内容（更新不会替你新装一份）",
                name, scope
            )));
        }

        let lock = InstallLock::load(scope, project_root).await?;
        let Some(record) = lock.find_by_name(name).cloned() else {
            let (hit, warnings) = self.find_market_entry(name).await;
            return match hit {
                Some((source, entry)) => {
                    let entry = self
                        .update_skill_from_market(&source, &entry, scope, project_root)
                        .await?;
                    Ok(UpdateOutcome::Updated {
                        entry,
                        previous_commit: None,
                        warnings,
                    })
                }
                None => Ok(UpdateOutcome::Skipped {
                    reason: format!(
                        "没有 {} 在 {} 作用域的安装记录，且已配置市场源中也没有该条目",
                        name, scope
                    ),
                    warnings,
                }),
            };
        };

        let origin = record.origin.clone();
        let kind = record.kind.into();
        let url = match origin.url() {
            Some(url) => url.to_string(),
            None => {
                // 本地来源：没有「上游」可言，从记录的路径再复制一次
                let path = origin.local_path().map(|p| p.to_path_buf());
                let Some(path) = path.filter(|p| p.exists()) else {
                    return Ok(UpdateOutcome::Skipped {
                        reason: format!(
                            "{} 来自本地路径 {}，该目录已不存在，无法更新",
                            name,
                            origin
                                .local_path()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default()
                        ),
                        warnings: Vec::new(),
                    });
                };
                let resolved = resolve_installable_dir(&path, name)?;
                let plan = InstallPlan {
                    scope,
                    project_root,
                    origin,
                    overwrite: true,
                    commit: git_head_commit(&path).await,
                    version: version_for_update(&resolved, &record),
                };
                let entry = self.place(&resolved, kind, name, &plan).await?;
                return Ok(UpdateOutcome::Updated {
                    entry,
                    previous_commit: record.commit.clone(),
                    warnings: Vec::new(),
                });
            }
        };

        let latest = git_remote_commit(&url, origin.branch()).await?;
        if record.commit.as_deref() == Some(latest.as_str()) {
            return Ok(UpdateOutcome::UpToDate { commit: latest });
        }

        let tmp = tempfile::tempdir()?;
        let output = match origin.branch() {
            Some(branch) => {
                validate_branch(branch)?;
                git_clone_with_timeout(
                    &["clone", "--quiet", "--depth", "1", "--branch", branch, &url],
                    tmp.path(),
                )
                .await?
            }
            None => {
                git_clone_with_timeout(&["clone", "--quiet", "--depth", "1", &url], tmp.path())
                    .await?
            }
        };
        if !output.status.success() {
            return Err(PluginError::Other(format!(
                "git clone 失败: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let resolved = locate_for_origin(&origin, tmp.path(), name)?;
        let plan = InstallPlan {
            scope,
            project_root,
            origin,
            overwrite: true,
            commit: Some(latest.clone()),
            version: version_for_update(&resolved, &record),
        };
        let entry = self.place(&resolved, kind, name, &plan).await?;
        Ok(UpdateOutcome::Updated {
            entry,
            previous_commit: record.commit.clone(),
            warnings: Vec::new(),
        })
    }

    /// 回滚到安装记录里的上一版提交
    ///
    /// 回滚是「按目标提交重新抓取并原子替换」，不是在本地留副本：不留双份磁盘，
    /// 代价是目标提交必须还能从原仓库抓到（历史被 force-push 抹掉时会明确失败）。
    pub async fn rollback_install(
        &self,
        name: &str,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        let lock = InstallLock::load(scope, project_root).await?;
        let record = lock.find_by_name(name).cloned().ok_or_else(|| {
            PluginError::Other(format!(
                "未找到 {} 在 {} 作用域的安装记录，无法回滚",
                name, scope
            ))
        })?;
        let target = record.previous_commit.clone().ok_or_else(|| {
            PluginError::Other(format!(
                "{} 没有可回滚的上一版提交（当前提交 {:?}）",
                name, record.commit
            ))
        })?;
        let origin = record.origin.clone();
        let url = origin.url().ok_or_else(|| {
            PluginError::Other(format!(
                "{} 来自本地路径，没有提交历史，无法回滚；请重新从路径安装",
                name
            ))
        })?;
        validate_git_url(url)?;

        let tmp = tempfile::tempdir()?;
        git_clone_at_commit(url, &target, tmp.path()).await?;
        let resolved = locate_for_origin(&origin, tmp.path(), name)?;
        let plan = InstallPlan {
            scope,
            project_root,
            origin,
            overwrite: true,
            // place() 会把当前记录的提交结转成 previous_commit，因此可以再次 rollback 回来
            commit: Some(target),
            version: version_for_update(&resolved, &record),
        };
        self.place(&resolved, record.kind.into(), name, &plan).await
    }

    /// 卸载：删除安装目录并清掉安装记录
    ///
    /// 优先 plugins/（完整插件包）再 skills/，与 `plugin list` 的展示顺序一致。
    /// 返回被删除的目录与其类型（目录已不存在，类型只能在删除前判定）。
    pub async fn uninstall(
        &self,
        name: &str,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<(PathBuf, InstalledKind)> {
        let plugin_dir = get_plugin_install_dir(scope, name, project_root)?;
        let skill_dir = get_install_dir(scope, name, project_root)?;
        let (install_dir, kind) = if plugin_dir.exists() {
            (plugin_dir, InstalledKind::Plugin)
        } else if skill_dir.exists() {
            (skill_dir, InstalledKind::Skill)
        } else {
            return Err(PluginError::Other(format!(
                "未找到 {} 在 {} 作用域的安装目录（已检查 plugins/ 和 skills/）",
                name, scope
            )));
        };
        tokio::fs::remove_dir_all(&install_dir)
            .await
            .map_err(|e| PluginError::Other(format!("删除目录失败: {}", e)))?;

        // v1.0.662 修复：卸载只删除了 plugins/ 或 skills/ 其中一个目录，
        // 却按名字删掉该名字的**全部**锁记录——同名另一种（残留目录）会
        // 变成「无记录但在磁盘上仍存在」。改为只清记录路径已不存在的条目
        // （remove_dangling），仍指向存活目录的记录原样保留。
        let mut lock = InstallLock::load(scope, project_root)
            .await
            .unwrap_or_default();
        if lock.remove_dangling(name) > 0 {
            if let Err(e) = lock.save(scope, project_root).await {
                warn!("卸载 {} 后清理安装记录失败: {}", name, e);
            }
        }
        Ok((install_dir, kind))
    }

    /// 检查系统是否安装了 git
    pub fn check_git_available() -> bool {
        std_command_no_window("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// GitHub 页面 URL 解析结果
///
/// 用户直接丢给 CLI/GUI 的通常是 GitHub 页面地址（如
/// `https://github.com/mattpocock/skills` 或
/// `https://github.com/mattpocock/skills/tree/main/agents-md/agent`），
/// 而非裸 git URL。`git clone` 虽能接受 `https://github.com/{owner}/{repo}`
/// 这种页面 URL，但带 `/tree/`、`/blob/` 子路径的页面 URL 无法直接 clone，
/// 需要先解析出「仓库地址 + 子路径」，子路径再映射为集合仓库里的技能目录名。
///
/// 返回：
/// - `repo_url`：`https://github.com/{owner}/{repo}`（可 clone 的仓库地址）
/// - `subpath`：页面 URL 里指向的具体子目录/文件路径（如 `skills/my-skill`），
///   无子路径时为 `None`。`/blob/` 指向的是文件，取其父目录作为技能目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGithubUrl {
    /// 可克隆的仓库地址
    pub repo_url: String,
    /// 仓库内子路径（`/tree/...` 的目录部分，或 `/blob/...` 的父目录部分）
    pub subpath: Option<String>,
}

/// 解析 GitHub 页面 URL，分离出可 clone 的仓库地址与子路径。
///
/// 支持形态：
/// - `https://github.com/{owner}/{repo}` → 全仓，subpath=None
/// - `https://github.com/{owner}/{repo}.git` → 全仓，subpath=None
/// - `https://github.com/{owner}/{repo}/tree/{branch}/{path...}` → subpath=`{path...}`
/// - `https://github.com/{owner}/{repo}/blob/{branch}/{path...}` → subpath=父目录
/// - `https://github.com/{owner}/{repo}/tree/{branch}`（只到分支）→ subpath=None
///
/// 非 GitHub URL（如 git@ 协议、gitee）原样返回，subpath=None，由调用方按裸 git URL 处理。
pub fn parse_github_url(url: &str) -> ParsedGithubUrl {
    let trimmed = url.trim();

    // git@github.com:owner/repo[.git][/tree/...] → 归一化为 https://github.com/owner/...
    if let Some(rest) = trimmed
        .strip_prefix("git@github.com:")
        .map(|s| s.to_string())
    {
        return parse_github_url_normalized(&format!("https://github.com/{}", rest));
    }
    parse_github_url_normalized(trimmed)
}

fn parse_github_url_normalized(trimmed: &str) -> ParsedGithubUrl {
    // 快速判定：必须形如 https://github.com/{owner}/{repo}
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"));

    // 非 github.com 域（gitee/gitlab/scp 语法等）：原样返回，不解析子路径
    let rest = match rest {
        Some(r) => r,
        None => {
            return ParsedGithubUrl {
                repo_url: trimmed.to_string(),
                subpath: None,
            };
        }
    };

    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    // 不足 2 段（owner/repo）时按裸 git URL 处理
    if segments.len() < 2 {
        return ParsedGithubUrl {
            repo_url: trimmed.to_string(),
            subpath: None,
        };
    }

    let owner = segments[0];
    let repo = segments[1];
    // 归一化：统一为 https 页面 URL（去 .git 后缀）
    let repo_url = format!(
        "https://github.com/{}/{}",
        owner,
        repo.trim_end_matches(".git")
    );

    // 仅 owner/repo（或 owner/repo.git）→ 全仓
    if segments.len() == 2 {
        return ParsedGithubUrl {
            repo_url,
            subpath: None,
        };
    }

    // 第 3 段必须是 tree/blob，否则不是 GitHub 页面 URL 子路径形态，按裸 URL 处理
    let marker = segments[2].to_ascii_lowercase();
    if marker != "tree" && marker != "blob" {
        return ParsedGithubUrl {
            repo_url,
            subpath: None,
        };
    }

    // segments[3] 是分支名，segments[4..] 是子路径
    let path_parts: Vec<&str> = segments.iter().skip(4).copied().collect();
    if path_parts.is_empty() {
        // 只到分支：`.../tree/main` → 全仓
        return ParsedGithubUrl {
            repo_url,
            subpath: None,
        };
    }
    let mut sub_path = path_parts.join("/");
    if marker == "blob" {
        // /blob/ 指向文件（SKILL.md 等），技能目录是其父目录
        sub_path = path_parts
            .iter()
            .take(path_parts.len() - 1)
            .copied()
            .collect::<Vec<&str>>()
            .join("/");
    }
    ParsedGithubUrl {
        repo_url,
        subpath: if sub_path.is_empty() {
            None
        } else {
            Some(sub_path)
        },
    }
}

/// 把市场条目的源目录解析为「真正可安装的内容目录」。
///
/// R-FIX-2026-10-12（实测事故）：anthropic-skills 市场全部 5 个条目、
/// anthropic-official 部分条目的清单把 `path` 写成 `"./"`，指向仓库根目录，
/// 而仓库根是一个「技能集合」（每个子目录一个 SKILL.md）。旧逻辑直接整仓复制到
/// `~/.sinocode/skills/<条目名>/`——根目录没有 SKILL.md，加载器不认，于是出现
/// 「绿色安装成功提示 + 已安装列表永远看不到」的幽灵安装（用户 2026-10-12 19:4x
/// 连续实测复现：装了卸、卸了装）。
///
/// 解析顺序：
/// 1. 本身是完整插件包（`.claude-plugin/plugin.json`）→ 原样安装到 `plugins/`；
/// 2. 根本身含 SKILL.md → 原样安装到 `skills/`；
/// 3. 集合仓库：按条目名匹配 `<name>/`、`skills/<name>/`、`plugins/<name>/`
///    （先大小写敏感，后大小写不敏感兜底）；
/// 4. 集合仓库且全仓只有一个技能 → 安装该技能；
/// 5. 其余情况（多技能集合且条目名不匹配 / 什么都不含）→ 明确报错并列出候选，
///    绝不制造幽灵安装。
///
/// `entry_name` 为空（Git URL 直装路径）时跳过第 3 步。
fn resolve_installable_dir(src_dir: &Path, entry_name: &str) -> PluginResult<PathBuf> {
    // 1. 完整插件包
    if is_plugin_package(src_dir) {
        return Ok(src_dir.to_path_buf());
    }
    // 2. 根本身是技能
    if src_dir.join("SKILL.md").exists() {
        return Ok(src_dir.to_path_buf());
    }
    // 3. 集合仓库：条目名匹配子目录
    if !entry_name.is_empty() {
        for rel in [
            entry_name.to_string(),
            format!("skills/{}", entry_name),
            format!("plugins/{}", entry_name),
        ] {
            let cand = src_dir.join(&rel);
            if is_real_dir(&cand) {
                return Ok(cand);
            }
        }
        // 大小写不敏感兜底（清单条目名与目录名大小写不一致时）
        let lower = entry_name.to_lowercase();
        for sub in ["", "skills", "plugins"] {
            let base = if sub.is_empty() {
                src_dir.to_path_buf()
            } else {
                src_dir.join(sub)
            };
            if let Ok(entries) = std::fs::read_dir(&base) {
                for e in entries.flatten() {
                    if e.file_name().to_string_lossy().to_lowercase() == lower
                        && is_real_dir(&e.path())
                    {
                        return Ok(e.path());
                    }
                }
            }
        }
    }
    // 4. 全仓唯一技能 → 装它
    let all = collect_skill_dirs(src_dir, 0);
    if all.len() == 1 {
        return Ok(all.into_iter().next().unwrap());
    }
    if all.is_empty() {
        return Err(PluginError::Other(format!(
            "仓库中未找到可安装内容：{:?} 既不是插件包（无 .claude-plugin/plugin.json），也不含 SKILL.md。该市场条目的 path 可能指向了错误目录。",
            src_dir
        )));
    }
    // 5. 多技能集合且条目名不匹配 → 明确报错，列出候选
    let names: Vec<String> = all
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    Err(PluginError::Other(format!(
        "仓库 {:?} 是含多个技能的集合（共 {} 个），且没有与条目名 「{}」 匹配的子目录，无法确定要安装哪一个。候选技能: {}",
        src_dir,
        names.len(),
        entry_name,
        names.join(", ")
    )))
}

/// 收集目录树中所有含 SKILL.md 的目录（含 SKILL.md 的目录视为终端，不再下钻；
/// 跳过 .git 与符号链接，最多递归 3 层）。
fn collect_skill_dirs(root: &Path, depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if depth > 3 {
        return out;
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for e in entries.flatten() {
            let p = e.path();
            if !is_real_dir(&p) {
                continue;
            }
            if e.file_name() == ".git" {
                continue;
            }
            if p.join("SKILL.md").exists() {
                out.push(p);
            } else {
                out.extend(collect_skill_dirs(&p, depth + 1));
            }
        }
    }
    out
}

/// 从仓库技能目录合成市场清单（无 marketplace.json 时的回退）。
///
/// 同时扫描目录式 `<name>/SKILL.md`（collect_skill_dirs）与生态技能目录下的
/// 扁平 `<name>.md`（Pi/DSH），从 frontmatter 提取 name/description。条目 `path`
/// 为仓库相对路径（目录或 .md 文件）；扁平条目安装时由 materialize_flat_skill 归一化。
fn synthesize_manifest(root: &Path, market_name: &str) -> MarketplaceManifest {
    let mut skills: Vec<MarketplaceSkillEntry> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    // 1. 目录式 SKILL.md
    for dir in collect_skill_dirs(root, 0) {
        let name = dir_name(&dir);
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let (description, icon) = read_skill_meta(&dir.join("SKILL.md"));
        skills.push(MarketplaceSkillEntry {
            name,
            description,
            version: default_version(),
            path: relative_within(root, &dir),
            author: None,
            tags: Vec::new(),
            triggers: Vec::new(),
            entry_type: default_entry_type(),
            icon,
        });
    }

    // 2. 扁平 .md（生态技能目录）
    for sub in [
        ".pi/skills",
        ".dsh/skills",
        ".agents/skills",
        ".codex/skills",
        "skills",
    ] {
        let d = root.join(sub);
        let entries = match std::fs::read_dir(&d) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_file() || p.extension().and_then(|x| x.to_str()) != Some("md") {
                continue;
            }
            let name = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() || !seen.insert(name.clone()) {
                continue;
            }
            let (description, icon) = read_skill_meta(&p);
            skills.push(MarketplaceSkillEntry {
                name,
                description,
                version: default_version(),
                path: relative_within(root, &p),
                author: None,
                tags: Vec::new(),
                triggers: Vec::new(),
                entry_type: default_entry_type(),
                icon,
            });
        }
    }

    MarketplaceManifest {
        name: market_name.to_string(),
        description: format!("从仓库技能目录合成（共 {} 个技能）", skills.len()),
        skills,
    }
}

/// 读取技能文件 frontmatter 的 description 与 icon（合成清单卡片展示用）。
///
/// icon 依次取 frontmatter `icon` / `emoji` / `logo` 的首个非空字符串值。
fn read_skill_meta(md: &Path) -> (String, Option<String>) {
    let Ok(bytes) = std::fs::read(md) else {
        return (String::new(), None);
    };
    let content = sinocode_tools::decode_output(&bytes);
    let (fm, _body) = crate::skills::parse_front_matter(&content);
    if let Some(fm) = fm {
        if let Ok(v) = serde_yaml::from_str::<serde_yaml::Value>(&fm) {
            let description = v
                .get("description")
                .and_then(|d| d.as_str())
                .unwrap_or("")
                .to_string();
            let icon = ["icon", "emoji", "logo"]
                .iter()
                .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return (description, icon);
        }
    }
    (String::new(), None)
}

/// 递归复制目录
async fn copy_dir_recursive(src: &Path, dest: &Path) -> PluginResult<()> {
    tokio::fs::create_dir_all(dest).await?;

    let mut entries = tokio::fs::read_dir(src).await?;
    while let Some(entry) = entries.next_entry().await? {
        let src_path = entry.path();
        let dest_path = dest.join(entry.file_name());

        let file_type = entry.file_type().await?;
        // R4.3d: 拒绝符号链接，防止恶意插件包通过 symlink 进行路径穿越读取敏感文件
        if file_type.is_symlink() {
            tracing::warn!("跳过符号链接（潜在路径穿越风险）: {}", src_path.display());
            continue;
        }
        if file_type.is_dir() {
            // 跳过 .git 目录
            if entry.file_name() == ".git" {
                continue;
            }
            Box::pin(copy_dir_recursive(&src_path, &dest_path)).await?;
        } else if file_type.is_file() {
            tokio::fs::copy(&src_path, &dest_path).await?;
        }
    }

    Ok(())
}

/// 判断是否为非 symlink 的真实目录（不跟随符号链接）
fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

/// 把仓库内相对路径拼到抓取根目录，并拒绝逃逸
///
/// 市场清单的 `entry.path`（以及 GitHub 页面 URL 的子路径）是外部输入，
/// `../../../.ssh` 这类值必须先挡住，否则会把仓库外的目录装进插件目录。
fn join_within(base: &Path, rel: &str) -> PluginResult<PathBuf> {
    let candidate = base.join(rel);
    // 词法归一化后再比前缀：canonicalize 在「源目录或候选路径尚不存在」时会
    // 失败并回退到原始字符串，而 `Path::starts_with` 对**未归一化的 `..` 组件**
    // 是放行的——`base/../../../etc` 的组件序列前几个仍等于 base 的组件，
    // 于是逃逸成功（R-FIX-2026-11-06）。这里先把两侧都按组件折叠 `.`/`..`
    // （与 sandbox::permission::normalize_path 同一口径），再比前缀。
    let base_norm = normalize_path(base);
    let candidate_norm = normalize_path(&candidate);
    if !candidate_norm.starts_with(&base_norm) {
        return Err(PluginError::Other(format!(
            "安全的路径遍历检测: '{}' 逃逸了源目录 {}",
            rel,
            base.display()
        )));
    }
    Ok(candidate)
}

/// 词法归一化路径：去除 `.` 组件并折叠 `..` 组件。
///
/// 与 `sandbox::permission::normalize_path` 同一口径，但这里不假设调用方已拒绝
/// `..`——折叠后若仍以 `..` 开头（说明逃逸到了 base 之上），由 `join_within`
/// 的 `starts_with` 检查拦下。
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

/// 目录相对抓取根的路径（安装记录里的 `entry_path`，统一用 `/` 分隔）
fn relative_within(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

/// 目录名，作为安装名的回退
fn dir_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string()
}

/// 从仓库 URL 推出仓库名（`owner/repo.git` → `repo`）
fn repo_name_from_url(url: &str) -> Option<String> {
    let name = url
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .rsplit(['/', ':'])
        .next()?;
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

/// 「根目录本身是技能」时的安装名。
///
/// Git 安装把仓库 clone 进随机暂存目录（`.tmpXXXX`）；根目录即技能时
/// `dir_name` 取到的是暂存目录名，会被 `validate_plugin_name` 以「点开头」
/// 拒绝，导致整个安装失败（2026-12-12 实测：huashu-design 等根技能仓库，
/// DSH 技能包普遍是这种形态）。优先取 SKILL.md frontmatter 自声明的 name，
/// 缺失或非法时回退仓库名。
fn root_skill_install_name(skill_dir: &Path, repo_url: &str) -> String {
    if let Ok(bytes) = std::fs::read(skill_dir.join("SKILL.md")) {
        let content = sinocode_tools::decode_output(&bytes);
        let (fm, _body) = crate::skills::parse_front_matter(&content);
        if let Some(fm) = fm {
            if let Ok(v) = serde_yaml::from_str::<serde_yaml::Value>(&fm) {
                if let Some(name) = v.get("name").and_then(|n| n.as_str()) {
                    let name = name.trim();
                    if validate_plugin_name(name).is_ok() {
                        return name.to_string();
                    }
                }
            }
        }
    }
    repo_name_from_url(repo_url)
        .filter(|n| validate_plugin_name(n).is_ok())
        .unwrap_or_else(|| "unknown".to_string())
}

/// 暂存目录名：与 `plugins/`、`skills/` 平级
///
/// 刻意放在那两个目录之外——compat 层把 `plugins/` 的每个子目录都当插件包加载，
/// 暂存内容落在里面会被当成已安装资源。同时与目标目录同卷，`rename` 才是原子的。
const STAGING_DIR_NAME: &str = ".install-tmp";

/// 暂存目录视为崩溃残留的时间阈值
const STAGING_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// 建出本次安装的暂存根目录（内含 `content/` 与 `rollback/`）
async fn staging_dir(
    scope: &str,
    project_root: Option<&Path>,
    name: &str,
) -> PluginResult<PathBuf> {
    let parent = scope_base(scope, project_root)?.join(STAGING_DIR_NAME);
    tokio::fs::create_dir_all(&parent)
        .await
        .map_err(|e| PluginError::Other(format!("创建暂存根目录失败 {:?}: {}", parent, e)))?;
    prune_stale_staging(&parent).await;
    let dir = parent.join(format!("{}-{}", name, unique_suffix()));
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| PluginError::Other(format!("创建暂存目录失败 {:?}: {}", dir, e)))?;
    Ok(dir)
}

/// 唯一后缀：同一进程内并发安装也不会撞名
fn unique_suffix() -> String {
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    format!("{}-{:x}", nanos, std::process::id())
}

/// 清理崩溃/断电留下的暂存目录（尽力而为，读不到时间就不删）
async fn prune_stale_staging(parent: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(parent).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let age = std::fs::metadata(entry.path())
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .unwrap_or(std::time::Duration::ZERO);
        if age > STAGING_MAX_AGE {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

/// 更新与回滚的版本号以新内容声明为准，内容里没有 plugin.json 时沿用记录
fn version_for_update(resolved: &Path, record: &InstallRecord) -> Option<String> {
    PluginManifest::load_from_dir(resolved)
        .ok()
        .flatten()
        .map(|m| m.version)
        .or_else(|| record.version.clone())
}

/// 安装记录的唯一写入路径：读旧表 → 结转 previous_commit → 原子写回
async fn write_install_record(
    scope: &str,
    project_root: Option<&Path>,
    record: InstallRecord,
) -> PluginResult<()> {
    let mut lock = InstallLock::load(scope, project_root).await?;
    lock.record_install(record);
    lock.save(scope, project_root).await
}

/// 按安装记录定位「当初实际装的那部分内容」在重新抓取目录里的位置
///
/// 只用于 Git / 市场来源：本地来源记录的 `path` 已经是定位后的目录，不能再拼一次。
fn locate_for_origin(
    origin: &InstallOrigin,
    clone_root: &Path,
    name: &str,
) -> PluginResult<PathBuf> {
    let base = if origin.entry_path().is_empty() {
        // 集合类条目常见 `path=""` 或 `"./"`：优先 skills/<name>，否则整仓根目录
        let fallback = clone_root.join("skills").join(name);
        if fallback.exists() {
            fallback
        } else {
            clone_root.to_path_buf()
        }
    } else {
        join_within(clone_root, origin.entry_path())?
    };
    if !base.exists() {
        return Err(PluginError::Other(format!(
            "重新抓取后找不到原安装来源目录: {}（该提交里可能没有这个路径）",
            base.display()
        )));
    }
    resolve_installable_dir(&base, name)
}

/// 校验插件/技能名是否为单一路径组件，防止路径遍历攻击。
///
/// 拒绝包含路径分隔符、`..`、空字符或绝对路径前缀的名称，
/// 避免恶意市场条目将文件写入安装目录之外（如 `../../.ssh`）。
fn validate_plugin_name(name: &str) -> PluginResult<()> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name == ".."
        || name == "."
        || name.starts_with('.')
    {
        return Err(PluginError::Other(format!(
            "无效的插件/技能名（不允许路径分隔符、`..` 或以点开头）: {}",
            name
        )));
    }

    // Windows 保留设备名检查（CON, PRN, AUX, NUL, COM1-9, LPT1-9）
    // 这些名称在 Windows 上无法作为文件/目录名，会导致安装失败
    let upper = name.to_uppercase();
    let is_reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || upper.starts_with("COM")
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] >= b'1'
            && upper.as_bytes()[3] <= b'9'
        || upper.starts_with("LPT")
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] >= b'1'
            && upper.as_bytes()[3] <= b'9';
    if is_reserved {
        return Err(PluginError::Other(format!(
            "无效的插件/技能名（Windows 保留设备名）: {}",
            name
        )));
    }

    Ok(())
}

/// 根据作用域获取技能安装目录
///
/// - "user" → ~/.sinocode/skills/{name}/
/// - "project" → {project_root}/.sinocode/skills/{name}/
pub fn get_install_dir(
    scope: &str,
    skill_name: &str,
    project_root: Option<&Path>,
) -> PluginResult<PathBuf> {
    validate_plugin_name(skill_name)?;
    Ok(scope_base(scope, project_root)?
        .join("skills")
        .join(skill_name))
}

/// 根据作用域获取插件包安装目录
///
/// 完整插件包（含 .claude-plugin/plugin.json）安装到此目录，
/// 与 skills/ 平级，便于 compat 层扫描加载其中的 commands/agents/skills/hooks。
///
/// - "user" → ~/.sinocode/plugins/{name}/
/// - "project" → {project_root}/.sinocode/plugins/{name}/
pub fn get_plugin_install_dir(
    scope: &str,
    plugin_name: &str,
    project_root: Option<&Path>,
) -> PluginResult<PathBuf> {
    validate_plugin_name(plugin_name)?;
    Ok(scope_base(scope, project_root)?
        .join("plugins")
        .join(plugin_name))
}

/// 判断目录是否为完整 Claude Code 插件包
///
/// 判据：目录下存在 `.claude-plugin/plugin.json` 文件。
/// 纯 SKILL.md 目录（独立技能）返回 false。
pub fn is_plugin_package(dir: &Path) -> bool {
    dir.join(".claude-plugin").join("plugin.json").exists()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_source_github_shorthand() {
        let source = MarketplaceClient::parse_source("test", "owner/repo").unwrap();
        assert_eq!(source.source_type, "github");
        assert_eq!(source.source, "owner/repo");
        assert_eq!(source.url, "https://github.com/owner/repo");
        assert_eq!(source.branch, "main");
    }

    #[test]
    fn test_parse_source_github_url() {
        let source =
            MarketplaceClient::parse_source("test", "https://github.com/owner/repo").unwrap();
        assert_eq!(source.source_type, "github");
        assert_eq!(source.source, "owner/repo");
        assert_eq!(source.url, "https://github.com/owner/repo");
    }

    #[test]
    fn test_parse_source_github_url_with_git_suffix() {
        let source =
            MarketplaceClient::parse_source("test", "https://github.com/owner/repo.git").unwrap();
        assert_eq!(source.url, "https://github.com/owner/repo");
    }

    #[test]
    fn test_parse_source_other_git_url() {
        let source =
            MarketplaceClient::parse_source("test", "https://gitlab.com/owner/repo").unwrap();
        assert_eq!(source.source_type, "git");
        assert_eq!(source.url, "https://gitlab.com/owner/repo");
    }

    #[test]
    fn test_parse_source_local_path() {
        let source = MarketplaceClient::parse_source("test", "/path/to/dir").unwrap();
        assert_eq!(source.source_type, "local");
        assert_eq!(source.source, "/path/to/dir");
    }

    #[test]
    fn test_parse_source_local_relative() {
        let source = MarketplaceClient::parse_source("test", "./skills/my-skill").unwrap();
        assert_eq!(source.source_type, "local");
    }

    #[test]
    fn test_parse_source_gitee_url() {
        // R16-DEEP-030: 验证 gitee URL 解析
        let source =
            MarketplaceClient::parse_source("test", "https://gitee.com/owner/repo").unwrap();
        assert_eq!(source.source_type, "gitee");
        assert_eq!(source.source, "owner/repo");
        assert_eq!(source.url, "https://gitee.com/owner/repo");
        assert_eq!(source.branch, "master");
    }

    #[test]
    fn test_parse_source_gitee_url_with_git_suffix() {
        let source =
            MarketplaceClient::parse_source("test", "https://gitee.com/owner/repo.git").unwrap();
        assert_eq!(source.url, "https://gitee.com/owner/repo");
        assert_eq!(source.source_type, "gitee");
    }

    #[test]
    fn test_parse_source_invalid() {
        let result = MarketplaceClient::parse_source("test", "not a valid source");
        assert!(result.is_err());
    }

    #[test]
    fn test_default_marketplace_sources() {
        // R16-DEEP-029: 验证新的默认市场源
        let anthropic = MarketplaceSource::anthropic_official();
        assert_eq!(anthropic.name, "anthropic-official");
        assert_eq!(anthropic.source, "anthropics/claude-plugins-official");

        let skills = MarketplaceSource::anthropic_skills();
        assert_eq!(skills.name, "anthropic-skills");
        assert_eq!(skills.source, "anthropics/skills");

        let claude_code = MarketplaceSource::anthropic_claude_code();
        assert_eq!(claude_code.name, "anthropic-claude-code");
        assert_eq!(claude_code.source, "anthropics/claude-code");

        let wshobson = MarketplaceSource::wshobson_agents();
        assert_eq!(wshobson.name, "wshobson-agents");
        assert_eq!(wshobson.source, "wshobson/agents");
    }

    #[test]
    fn test_marketplace_config_with_defaults() {
        // 验证默认配置包含 7 个真实存在的市场源（Claude×4 + Codex + DSH + Pi）
        let config = MarketplaceConfig::with_defaults();
        assert_eq!(config.marketplaces.len(), 7);
        assert_eq!(config.marketplaces[0].name, "anthropic-official");
        assert_eq!(config.marketplaces[1].name, "anthropic-skills");
        assert_eq!(config.marketplaces[2].name, "anthropic-claude-code");
        assert_eq!(config.marketplaces[3].name, "wshobson-agents");
        assert_eq!(config.marketplaces[4].name, "codex-skills");
        assert_eq!(config.marketplaces[5].name, "deepseek-harness");
        assert_eq!(config.marketplaces[6].name, "pi-skills");
    }

    #[test]
    fn test_marketplace_config_add_remove() {
        let mut config = MarketplaceConfig::default();
        let source = MarketplaceSource::anthropic_official();
        config.add(source);
        assert_eq!(config.marketplaces.len(), 1);

        // 添加同名市场应更新
        let mut updated = MarketplaceSource::anthropic_official();
        updated.branch = "dev".to_string();
        config.add(updated);
        assert_eq!(config.marketplaces.len(), 1);
        assert_eq!(config.marketplaces[0].branch, "dev");

        // 移除
        assert!(config.remove("anthropic-official"));
        assert_eq!(config.marketplaces.len(), 0);
        assert!(!config.remove("nonexistent"));
    }

    #[test]
    fn test_marketplace_config_find() {
        let config = MarketplaceConfig::with_defaults();
        assert!(config.find("anthropic-official").is_some());
        assert!(config.find("anthropic-skills").is_some());
        assert!(config.find("anthropic-claude-code").is_some());
        assert!(config.find("wshobson-agents").is_some());
        assert!(config.find("nonexistent").is_none());
    }

    #[test]
    fn test_needs_legacy_migration_only_for_legacy_markers() {
        // 回归：已迁移配置（含用户主动删除默认源后的状态）不得再次触发迁移。
        let mut config = MarketplaceConfig::with_defaults();
        assert!(!config.needs_legacy_migration());
        config.remove("anthropic-official");
        assert!(!config.needs_legacy_migration());

        config.marketplaces.push(MarketplaceSource {
            name: "claude-official".to_string(),
            source_type: "github".to_string(),
            source: "anthropics/claude-plugins-official".to_string(),
            url: "https://github.com/anthropics/claude-plugins-official".to_string(),
            branch: "main".to_string(),
            added_at: "2026-01-01T00:00:00Z".to_string(),
            last_updated: "2026-01-01T00:00:00Z".to_string(),
        });
        assert!(config.needs_legacy_migration());
    }

    #[tokio::test]
    async fn test_migrate_legacy_removes_fake_source() {
        // R16-DEEP-029: 验证迁移逻辑能清理不存在的旧源
        let mut config = MarketplaceConfig {
            marketplaces: vec![MarketplaceSource {
                name: "sinocode-official".to_string(),
                source_type: "github".to_string(),
                source: "sinocode-community/sinocode-skills-official".to_string(),
                url: "https://github.com/sinocode-community/sinocode-skills-official".to_string(),
                branch: "main".to_string(),
                added_at: "2026-01-01T00:00:00Z".to_string(),
                last_updated: "2026-01-01T00:00:00Z".to_string(),
            }],
            defaults_version: 0,
            manifest_cache: std::collections::HashMap::new(),
        };
        let changed = config.migrate_legacy().await;
        assert!(changed, "迁移应检测到变更");
        // 不存在的源应被移除
        assert!(config.find("sinocode-official").is_none());
        // 默认源应被补充
        assert!(config.find("anthropic-official").is_some());
    }

    #[tokio::test]
    async fn test_migrate_legacy_renames_claude_official() {
        // R16-DEEP-029: 旧版 claude-official 应被重命名为 anthropic-official
        let mut config = MarketplaceConfig {
            marketplaces: vec![MarketplaceSource {
                name: "claude-official".to_string(),
                source_type: "github".to_string(),
                source: "anthropics/claude-plugins-official".to_string(),
                url: "https://github.com/anthropics/claude-plugins-official".to_string(),
                branch: "main".to_string(),
                added_at: "2026-01-01T00:00:00Z".to_string(),
                last_updated: "2026-01-01T00:00:00Z".to_string(),
            }],
            defaults_version: 0,
            manifest_cache: std::collections::HashMap::new(),
        };
        let changed = config.migrate_legacy().await;
        assert!(changed);
        // 旧名应不存在
        assert!(config.find("claude-official").is_none());
        // 新名应存在（重命名而来，不会重复添加）
        assert!(config.find("anthropic-official").is_some());
        assert_eq!(config.marketplaces.len(), 7); // 1 重命名 + 6 补充
    }

    #[tokio::test]
    async fn test_migrate_legacy_preserves_user_custom() {
        // R16-DEEP-029: 用户自定义源应被保留
        let mut config = MarketplaceConfig {
            marketplaces: vec![MarketplaceSource {
                name: "my-custom".to_string(),
                source_type: "gitee".to_string(),
                source: "myorg/myrepo".to_string(),
                url: "https://gitee.com/myorg/myrepo".to_string(),
                branch: "master".to_string(),
                added_at: "2026-01-01T00:00:00Z".to_string(),
                last_updated: "2026-01-01T00:00:00Z".to_string(),
            }],
            defaults_version: 0,
            manifest_cache: std::collections::HashMap::new(),
        };
        let _ = config.migrate_legacy().await;
        // 用户自定义源应保留
        assert!(config.find("my-custom").is_some());
        // 默认源应被补充
        assert!(config.find("anthropic-official").is_some());
        assert_eq!(config.marketplaces.len(), 8); // 1 自定义 + 7 默认
    }

    #[test]
    fn test_supplement_new_defaults_once() {
        // 回归：已 legacy 迁移的存量配置（defaults_version=0）应一次性补齐 Codex/DSH/Pi 源；
        // 补齐后版本置为最新，用户删除的源不会被再次加回。
        let mut config = MarketplaceConfig {
            marketplaces: vec![MarketplaceSource::anthropic_official()],
            defaults_version: 0,
            manifest_cache: std::collections::HashMap::new(),
        };
        config.supplement_new_defaults();
        assert_eq!(config.defaults_version, DEFAULTS_VERSION);
        let codex = config.find("codex-skills").expect("应补齐 Codex 源");
        assert_eq!(codex.source, "openai/skills");
        assert_eq!(codex.branch, "main");
        let dsh = config.find("deepseek-harness").expect("应补齐 DSH 源");
        assert_eq!(dsh.source_type, "git");
        assert_eq!(dsh.branch, "master");
        let pi = config.find("pi-skills").expect("应补齐 Pi 源");
        assert_eq!(pi.source, "badlogic/pi-skills");
        assert_eq!(pi.branch, "main");
        // 用户删除 DSH 源后版本已是最新，load 不会再触发补齐
        config.remove("deepseek-harness");
        assert!(config.find("deepseek-harness").is_none());
        assert_eq!(config.defaults_version, DEFAULTS_VERSION);
    }

    #[test]
    fn test_supplement_new_defaults_skips_existing_by_source() {
        // 用户已手动添加同仓库源（不同名）：按 source 去重，不重复补齐
        let mut config = MarketplaceConfig {
            marketplaces: vec![MarketplaceSource {
                name: "my-dsh".to_string(),
                source_type: "git".to_string(),
                source: "deepseek-ai/deepseek-harness".to_string(),
                url: "https://github.com/deepseek-ai/deepseek-harness".to_string(),
                branch: "master".to_string(),
                added_at: "2026-01-01T00:00:00Z".to_string(),
                last_updated: "2026-01-01T00:00:00Z".to_string(),
            }],
            defaults_version: 0,
            manifest_cache: std::collections::HashMap::new(),
        };
        config.supplement_new_defaults();
        assert!(config.find("deepseek-harness").is_none());
        assert!(config.find("my-dsh").is_some());
        assert!(config.find("pi-skills").is_some());
    }

    #[test]
    fn test_supplement_corrects_client_repo_sources() {
        // 回归：早期 fallback 把客户端本体仓当技能源（openai/codex、earendil-works/pi），
        // 补齐时应纠正为真实技能仓（openai/skills、badlogic/pi-skills），不产生重复条目。
        let mut config = MarketplaceConfig {
            marketplaces: vec![
                MarketplaceSource {
                    name: "codex-skills".to_string(),
                    source_type: "github".to_string(),
                    source: "openai/codex".to_string(),
                    url: "https://github.com/openai/codex".to_string(),
                    branch: "main".to_string(),
                    added_at: "2026-01-01T00:00:00Z".to_string(),
                    last_updated: "2026-01-01T00:00:00Z".to_string(),
                },
                MarketplaceSource {
                    name: "pi-skills".to_string(),
                    source_type: "git".to_string(),
                    source: "earendil-works/pi".to_string(),
                    url: "https://github.com/earendil-works/pi".to_string(),
                    branch: "main".to_string(),
                    added_at: "2026-01-01T00:00:00Z".to_string(),
                    last_updated: "2026-01-01T00:00:00Z".to_string(),
                },
            ],
            defaults_version: 0,
            manifest_cache: std::collections::HashMap::new(),
        };
        config.supplement_new_defaults();
        assert_eq!(config.find("codex-skills").unwrap().source, "openai/skills");
        assert_eq!(
            config.find("pi-skills").unwrap().source,
            "badlogic/pi-skills"
        );
        assert!(config.find("deepseek-harness").is_some());
        // 三个生态源各一条，无重复
        assert_eq!(config.marketplaces.len(), 3);
    }

    #[test]
    fn test_parse_source_known_ecosystem_repos_use_canonical_branch() {
        // DSH 默认分支是 master：手动添加（简写/URL）不得落到 github/main
        let dsh =
            MarketplaceClient::parse_source("deepseek-harness", "deepseek-ai/deepseek-harness")
                .unwrap();
        assert_eq!(dsh.source_type, "git");
        assert_eq!(dsh.branch, "master");
        let dsh_url = MarketplaceClient::parse_source(
            "dsh",
            "https://github.com/deepseek-ai/deepseek-harness",
        )
        .unwrap();
        assert_eq!(dsh_url.branch, "master");
        assert_eq!(dsh_url.name, "dsh");
        let pi = MarketplaceClient::parse_source("pi-skills", "badlogic/pi-skills").unwrap();
        assert_eq!(pi.source_type, "git");
        assert_eq!(pi.branch, "main");
        let codex = MarketplaceClient::parse_source("codex-skills", "openai/skills").unwrap();
        assert_eq!(codex.source_type, "git");
        assert_eq!(codex.branch, "main");
    }

    #[test]
    fn test_old_config_json_deserializes_defaults_version_zero() {
        // 旧文件无 defaults_version 字段应反序列化为 0，从而触发补齐
        let config: MarketplaceConfig = serde_json::from_str(r#"{"marketplaces":[]}"#).unwrap();
        assert_eq!(config.defaults_version, 0);
    }

    #[test]
    fn test_get_install_dir_user() {
        let dir = get_install_dir("user", "my-skill", None).unwrap();
        assert!(dir.to_string_lossy().contains(".sinocode"));
        assert!(dir.to_string_lossy().contains("skills"));
        assert!(dir.to_string_lossy().contains("my-skill"));
    }

    #[test]
    fn test_get_install_dir_project() {
        let project_root = Path::new("/tmp/project");
        let dir = get_install_dir("project", "my-skill", Some(project_root)).unwrap();
        assert_eq!(dir, Path::new("/tmp/project/.sinocode/skills/my-skill"));
    }

    #[test]
    fn test_get_install_dir_invalid_scope() {
        let result = get_install_dir("invalid", "my-skill", None);
        assert!(result.is_err());
    }

    #[test]
    fn test_marketplace_manifest_deserialize() {
        let json = r#"{
            "name": "test-market",
            "description": "Test marketplace",
            "skills": [
                {
                    "name": "my-skill",
                    "description": "A test skill",
                    "version": "2.0.0",
                    "path": "skills/my-skill",
                    "tags": ["test"],
                    "triggers": ["test"]
                }
            ]
        }"#;

        let manifest: MarketplaceManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.name, "test-market");
        assert_eq!(manifest.skills.len(), 1);
        assert_eq!(manifest.skills[0].name, "my-skill");
        assert_eq!(manifest.skills[0].version, "2.0.0");
        assert_eq!(manifest.skills[0].entry_type, "skill");
    }

    #[test]
    fn test_marketplace_manifest_minimal() {
        let json = r#"{"name": "minimal"}"#;
        let manifest: MarketplaceManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.name, "minimal");
        assert_eq!(manifest.skills.len(), 0);
    }

    #[tokio::test]
    async fn test_marketplace_config_save_load() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("marketplaces.json");
        let config = MarketplaceConfig::with_defaults();
        let content = serde_json::to_string_pretty(&config).unwrap();
        tokio::fs::write(&config_path, &content).await.unwrap();

        let loaded: MarketplaceConfig =
            serde_json::from_str(&tokio::fs::read_to_string(&config_path).await.unwrap()).unwrap();
        // 默认市场源 7 个（Claude×4 + Codex + DSH + Pi）
        assert_eq!(loaded.marketplaces.len(), 7);
    }

    #[test]
    fn test_synthesize_manifest_dir_and_flat() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // 目录式 SKILL.md
        let dir_skill = root.join("skills").join("dir-skill");
        std::fs::create_dir_all(&dir_skill).unwrap();
        std::fs::write(
            dir_skill.join("SKILL.md"),
            "---\nname: dir-skill\ndescription: A dir skill.\n---\nBody\n",
        )
        .unwrap();
        // 扁平 .pi/skills/x.md
        let pi = root.join(".pi").join("skills");
        std::fs::create_dir_all(&pi).unwrap();
        std::fs::write(
            pi.join("flat-skill.md"),
            "---\nname: flat-skill\ndescription: A flat skill.\n---\nBody\n",
        )
        .unwrap();
        let manifest = synthesize_manifest(root, "test-market");
        assert_eq!(manifest.skills.len(), 2);
        let dir = manifest
            .skills
            .iter()
            .find(|s| s.name == "dir-skill")
            .unwrap();
        assert_eq!(dir.description, "A dir skill.");
        assert_eq!(dir.path.replace('\\', "/"), "skills/dir-skill");
        let flat = manifest
            .skills
            .iter()
            .find(|s| s.name == "flat-skill")
            .unwrap();
        assert_eq!(flat.description, "A flat skill.");
        assert_eq!(flat.path.replace('\\', "/"), ".pi/skills/flat-skill.md");
    }

    #[test]
    fn test_skill_icon_from_frontmatter_and_manifest() {
        // frontmatter icon（目录式 SKILL.md）
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let skill = root.join("skills").join("icon-skill");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: icon-skill\ndescription: d\nicon: \"🧪\"\n---\nBody\n",
        )
        .unwrap();
        // 扁平 .md 用 emoji 键
        let pi = root.join(".pi").join("skills");
        std::fs::create_dir_all(&pi).unwrap();
        std::fs::write(
            pi.join("emoji-skill.md"),
            "---\nname: emoji-skill\ndescription: d\nemoji: 📦\n---\nBody\n",
        )
        .unwrap();
        let manifest = synthesize_manifest(root, "test-market");
        let a = manifest
            .skills
            .iter()
            .find(|s| s.name == "icon-skill")
            .unwrap();
        assert_eq!(a.icon.as_deref(), Some("🧪"));
        let b = manifest
            .skills
            .iter()
            .find(|s| s.name == "emoji-skill")
            .unwrap();
        assert_eq!(b.icon.as_deref(), Some("📦"));

        // 旧格式清单 icon 字段透传；缺省为 None
        let json = r#"{"name":"m","skills":[{"name":"a","icon":"https://example.com/a.png"},{"name":"b"}]}"#;
        let m: MarketplaceManifest = serde_json::from_str(json).unwrap();
        assert_eq!(
            m.skills[0].icon.as_deref(),
            Some("https://example.com/a.png")
        );
        assert_eq!(m.skills[1].icon, None);

        // 新格式 plugins 条目 icon
        let json2 =
            r#"{"name":"m","plugins":[{"name":"p","icon":"📦","source":{"path":"plugins/p"}}]}"#;
        let m2: MarketplaceManifest = serde_json::from_str(json2).unwrap();
        assert_eq!(m2.skills[0].icon.as_deref(), Some("📦"));
    }

    #[test]
    fn test_ecosystem_derivation() {
        assert_eq!(
            MarketplaceSource::anthropic_official().ecosystem(),
            "claude"
        );
        assert_eq!(MarketplaceSource::deepseek_harness().ecosystem(), "dsh");
        assert_eq!(MarketplaceSource::pi_skills().ecosystem(), "pi");
    }

    #[test]
    fn test_plugin_manifest_deserialize_full() {
        let json = r#"{
            "name": "my-plugin",
            "description": "A test plugin",
            "version": "2.1.0",
            "author": "tester",
            "repository": "https://github.com/tester/my-plugin",
            "keywords": ["test", "demo"],
            "dependencies": { "other-plugin": "^1.0.0" }
        }"#;
        let manifest: PluginManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.name, "my-plugin");
        assert_eq!(manifest.version, "2.1.0");
        assert_eq!(
            manifest.author.as_ref().map(|a| a.display_name()),
            Some("tester".to_string())
        );
        assert_eq!(manifest.keywords.len(), 2);
        assert_eq!(manifest.dependencies.len(), 1);
    }

    #[test]
    fn test_plugin_manifest_minimal() {
        let json = r#"{"name": "minimal", "description": "just a name"}"#;
        let manifest: PluginManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.name, "minimal");
        assert_eq!(manifest.version, "1.0.0");
        assert!(manifest.author.is_none());
        assert!(manifest.keywords.is_empty());
    }

    #[test]
    fn test_plugin_manifest_load_from_dir_present() {
        let tmp = tempfile::tempdir().unwrap();
        let plugin_dir = tmp.path();
        let claude_plugin_dir = plugin_dir.join(".claude-plugin");
        std::fs::create_dir_all(&claude_plugin_dir).unwrap();
        let json = r#"{"name": "dir-plugin", "description": "from dir", "version": "0.2.0"}"#;
        std::fs::write(claude_plugin_dir.join("plugin.json"), json).unwrap();

        // R10-DEEP-024: load_from_dir 现在返回 PluginResult<Option<_>>
        let manifest = PluginManifest::load_from_dir(plugin_dir).unwrap().unwrap();
        assert_eq!(manifest.name, "dir-plugin");
        assert_eq!(manifest.version, "0.2.0");
    }

    #[test]
    fn test_plugin_manifest_load_from_dir_missing() {
        let tmp = tempfile::tempdir().unwrap();
        // 文件不存在时返回 Ok(None)
        assert!(PluginManifest::load_from_dir(tmp.path()).unwrap().is_none());
    }

    /// R10-DEEP-024: 验证损坏的 plugin.json 返回 Err 而非静默 None
    #[test]
    fn test_plugin_manifest_load_from_dir_corrupt_returns_err() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_plugin_dir = tmp.path().join(".claude-plugin");
        std::fs::create_dir_all(&claude_plugin_dir).unwrap();
        // 写入无效 JSON
        std::fs::write(claude_plugin_dir.join("plugin.json"), "not a json").unwrap();
        // 应返回 Err，而不是静默返回 None
        let result = PluginManifest::load_from_dir(tmp.path());
        assert!(
            result.is_err(),
            "损坏的 plugin.json 应返回 Err，而非静默 None"
        );
    }

    #[test]
    fn test_is_plugin_package_true() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_plugin_dir = tmp.path().join(".claude-plugin");
        std::fs::create_dir_all(&claude_plugin_dir).unwrap();
        std::fs::write(claude_plugin_dir.join("plugin.json"), "{}").unwrap();
        assert!(is_plugin_package(tmp.path()));
    }

    #[test]
    fn test_is_plugin_package_false_skill_only() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("SKILL.md"), "# skill").unwrap();
        assert!(!is_plugin_package(tmp.path()));
    }

    #[test]
    fn test_get_plugin_install_dir_user() {
        let dir = get_plugin_install_dir("user", "my-plugin", None).unwrap();
        let s = dir.to_string_lossy();
        assert!(s.contains(".sinocode"));
        assert!(s.contains("plugins"));
        assert!(s.contains("my-plugin"));
    }

    #[test]
    fn test_get_plugin_install_dir_project() {
        let project_root = Path::new("/tmp/project");
        let dir = get_plugin_install_dir("project", "my-plugin", Some(project_root)).unwrap();
        assert_eq!(dir, Path::new("/tmp/project/.sinocode/plugins/my-plugin"));
    }

    #[test]
    fn test_get_plugin_install_dir_invalid_scope() {
        let result = get_plugin_install_dir("invalid", "my-plugin", None);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_plugin_name_valid() {
        assert!(validate_plugin_name("my-skill").is_ok());
        assert!(validate_plugin_name("my_skill_123").is_ok());
        assert!(validate_plugin_name("a").is_ok());
    }

    #[test]
    fn test_validate_plugin_name_traversal() {
        assert!(validate_plugin_name("").is_err());
        assert!(validate_plugin_name("../etc").is_err());
        assert!(validate_plugin_name("a/b").is_err());
        assert!(validate_plugin_name("a\\b").is_err());
        assert!(validate_plugin_name("..").is_err());
        assert!(validate_plugin_name(".").is_err());
        assert!(validate_plugin_name(".hidden").is_err());
        assert!(validate_plugin_name("a\0b").is_err());
    }

    #[test]
    fn test_validate_plugin_name_windows_reserved() {
        // Windows 保留设备名（不区分大小写）
        assert!(validate_plugin_name("CON").is_err());
        assert!(validate_plugin_name("con").is_err());
        assert!(validate_plugin_name("Con").is_err());
        assert!(validate_plugin_name("PRN").is_err());
        assert!(validate_plugin_name("AUX").is_err());
        assert!(validate_plugin_name("NUL").is_err());
        assert!(validate_plugin_name("COM1").is_err());
        assert!(validate_plugin_name("com9").is_err());
        assert!(validate_plugin_name("LPT1").is_err());
        assert!(validate_plugin_name("lpt9").is_err());
        // 非保留名应通过
        assert!(validate_plugin_name("COM10").is_ok());
        assert!(validate_plugin_name("LPT0").is_ok());
        assert!(validate_plugin_name("COMA").is_ok());
    }

    // =================================================================
    // parse_github_url
    // =================================================================

    #[test]
    fn test_parse_github_url_plain_repo() {
        let p = parse_github_url("https://github.com/mattpocock/skills");
        assert_eq!(p.repo_url, "https://github.com/mattpocock/skills");
        assert_eq!(p.subpath, None);
    }

    #[test]
    fn test_parse_github_url_repo_git_suffix() {
        let p = parse_github_url("https://github.com/mattpocock/skills.git");
        assert_eq!(p.repo_url, "https://github.com/mattpocock/skills");
        assert_eq!(p.subpath, None);
    }

    #[test]
    fn test_parse_github_url_tree_with_subpath() {
        let p = parse_github_url("https://github.com/mattpocock/skills/tree/main/agents-md/agent");
        assert_eq!(p.repo_url, "https://github.com/mattpocock/skills");
        assert_eq!(p.subpath.as_deref(), Some("agents-md/agent"));
    }

    #[test]
    fn test_parse_github_url_tree_branch_only() {
        let p = parse_github_url("https://github.com/mattpocock/skills/tree/main");
        assert_eq!(p.repo_url, "https://github.com/mattpocock/skills");
        assert_eq!(p.subpath, None);
    }

    #[test]
    fn test_parse_github_url_blob_takes_parent_dir() {
        let p = parse_github_url(
            "https://github.com/mattpocock/skills/blob/main/agents-md/agent/SKILL.md",
        );
        assert_eq!(p.repo_url, "https://github.com/mattpocock/skills");
        assert_eq!(p.subpath.as_deref(), Some("agents-md/agent"));
    }

    #[test]
    fn test_parse_github_url_top_level_skill_dir() {
        let p = parse_github_url("https://github.com/mattpocock/skills/tree/main/my-skill");
        assert_eq!(p.repo_url, "https://github.com/mattpocock/skills");
        assert_eq!(p.subpath.as_deref(), Some("my-skill"));
    }

    #[test]
    fn test_parse_github_url_non_github_passthrough() {
        // 非 github.com 域：原样返回，不解析子路径
        let p = parse_github_url("https://gitee.com/foo/bar");
        assert_eq!(p.repo_url, "https://gitee.com/foo/bar");
        assert_eq!(p.subpath, None);
    }

    #[test]
    fn test_parse_github_url_scp_syntax_normalized() {
        // git@github.com:owner/repo.git → 归一化为 https 页面 URL
        let p = parse_github_url("git@github.com:foo/bar.git");
        assert_eq!(p.repo_url, "https://github.com/foo/bar");
        assert_eq!(p.subpath, None);

        // 带 tree 子路径的 scp 语法（少见但合法）
        let p = parse_github_url("git@github.com:foo/bar.git/tree/main/x");
        assert_eq!(p.repo_url, "https://github.com/foo/bar");
        assert_eq!(p.subpath.as_deref(), Some("x"));
    }

    #[test]
    fn test_parse_github_url_http_scheme() {
        let p = parse_github_url("http://github.com/foo/bar/tree/main/x");
        assert_eq!(p.repo_url, "https://github.com/foo/bar");
        assert_eq!(p.subpath.as_deref(), Some("x"));
    }

    #[test]
    fn test_parse_github_url_non_tree_marker() {
        // 第 3 段不是 tree/blob（如 /issues、/settings）→ 按全仓处理
        let p = parse_github_url("https://github.com/foo/bar/issues/42");
        assert_eq!(p.repo_url, "https://github.com/foo/bar");
        assert_eq!(p.subpath, None);
    }
}
