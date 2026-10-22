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
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::{info, warn};

/// Windows 创建进程时隐藏控制台窗口的标志。
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// 创建 tokio 外部命令，Windows 平台自动附加 `CREATE_NO_WINDOW` 标志。
fn tokio_command_no_window(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 创建同步外部命令，Windows 平台自动附加 `CREATE_NO_WINDOW` 标志。
fn std_command_no_window(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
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
}

/// 市场配置文件（~/.sinocode/marketplaces.json）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MarketplaceConfig {
    /// 已注册的市场源列表
    #[serde(default)]
    pub marketplaces: Vec<MarketplaceSource>,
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

        // R16-DEEP-029: 自动迁移旧版配置，如有变更则保存
        if config.migrate_legacy().await {
            if let Err(e) = config.save().await {
                warn!("保存迁移后的市场配置失败: {}", e);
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
            ],
            manifest_cache: std::collections::HashMap::new(),
        }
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

        changed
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
#[derive(Debug, Clone, PartialEq, Eq)]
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
            format!(
                "https://cdn.jsdelivr.net/gh/{}/{}@{}/",
                source.source, source.branch, source.branch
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
                return Err(PluginError::Other(format!(
                    "市场清单不存在: {}",
                    source.name
                )));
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
                return Err(PluginError::Other(format!(
                    "本地市场清单不存在: {}",
                    source.source
                )));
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
    pub async fn install_skill(
        &self,
        source: &MarketplaceSource,
        entry: &MarketplaceSkillEntry,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        info!("安装: {} (来自市场 {})", entry.name, source.name);

        match source.source_type.as_str() {
            "local" => {
                let src_dir = if entry.path.is_empty() {
                    Path::new(&source.source).to_path_buf()
                } else {
                    // R14-DEEP-002: 路径遍历校验，与 Git 源类型一致。
                    // 防止恶意市场清单通过 entry.path="../../../.ssh" 逃逸源目录。
                    let candidate = Path::new(&source.source).join(&entry.path);
                    let base_canonical = Path::new(&source.source)
                        .canonicalize()
                        .unwrap_or_else(|_| Path::new(&source.source).to_path_buf());
                    let candidate_canonical = candidate
                        .canonicalize()
                        .unwrap_or_else(|_| candidate.clone());
                    if !candidate_canonical.starts_with(&base_canonical) {
                        return Err(PluginError::Other(format!(
                            "安全的路径遍历检测: entry.path '{}' 逃逸了源目录",
                            entry.path
                        )));
                    }
                    candidate
                };
                if !src_dir.exists() {
                    return Err(PluginError::Other(format!(
                        "源目录不存在: {}",
                        src_dir.display()
                    )));
                }
                // R-FIX-2026-10-12: 先把 src_dir 解析为「真正可安装的内容」再落盘。
                // 详见 resolve_installable_dir 的文档。
                let resolved = resolve_installable_dir(&src_dir, &entry.name)?;
                self.install_local_dir(&resolved, &entry.name, scope, project_root)
                    .await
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
                    let candidate = tmp.path().join(&entry.path);
                    let tmp_canonical = tmp
                        .path()
                        .canonicalize()
                        .unwrap_or_else(|_| tmp.path().to_path_buf());
                    let candidate_canonical = candidate
                        .canonicalize()
                        .unwrap_or_else(|_| candidate.clone());
                    if !candidate_canonical.starts_with(&tmp_canonical) {
                        return Err(PluginError::Other(format!(
                            "安全的路径遍历检测: entry.path '{}' 逃逸了临时目录",
                            entry.path
                        )));
                    }
                    candidate
                };
                if !src_dir.exists() {
                    return Err(PluginError::Other(format!(
                        "技能/插件目录在仓库中不存在: {}",
                        entry.path
                    )));
                }
                let resolved = resolve_installable_dir(&src_dir, &entry.name)?;
                self.install_local_dir(&resolved, &entry.name, scope, project_root)
                    .await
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

        // GitHub 页面 URL 解析：分离出可 clone 的仓库地址 + 可选子路径
        let parsed = parse_github_url(git_url);
        let entry_name = parsed.subpath.clone().unwrap_or_default();
        validate_git_url(&parsed.repo_url)?;

        let tmp = tempfile::tempdir()?;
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

        // 指定了子路径：先定位到该子目录，再按「子目录本身是插件包/技能/集合仓库」递归解析
        if !entry_name.is_empty() {
            let sub = tmp.path().join(&entry_name);
            if !sub.exists() {
                return Err(PluginError::Other(format!(
                    "仓库中不存在指定子路径: {}（可能是分支名或路径拼写有误）",
                    entry_name
                )));
            }
            // 子目录若是完整插件包 → 直接按插件包安装；否则按技能目录安装
            let resolved = resolve_installable_dir(&sub, "")?;
            let name = resolved
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            if is_plugin_package(&resolved) {
                let dest = get_plugin_install_dir(scope, &name, project_root)?;
                if dest.exists() {
                    return Err(PluginError::Other(format!(
                        "目标目录已存在: {}（请先卸载）",
                        dest.display()
                    )));
                }
                copy_dir_recursive(&resolved, &dest).await?;
                info!("Git 子路径插件包安装成功: {} → {}", name, dest.display());
                return Ok(InstalledEntry {
                    name,
                    kind: InstalledKind::Plugin,
                    path: dest,
                });
            }
            let dest = get_install_dir(scope, &name, project_root)?;
            if dest.exists() {
                return Err(PluginError::Other(format!(
                    "目标目录已存在: {}（请先卸载）",
                    dest.display()
                )));
            }
            copy_dir_recursive(&resolved, &dest).await?;
            info!("Git 子路径技能安装成功: {} → {}", name, dest.display());
            return Ok(InstalledEntry {
                name,
                kind: InstalledKind::Skill,
                path: dest,
            });
        }

        // 未指定子路径：原有逻辑——根目录是否为完整插件包
        // 优先检测：根目录是否为完整插件包
        if is_plugin_package(tmp.path()) {
            // R10-DEEP-024: load_from_dir 现在返回 PluginResult<Option<_>>
            // 解析失败时返回 Err，避免损坏的 plugin.json 被静默跳过
            let manifest = match PluginManifest::load_from_dir(tmp.path()) {
                Ok(Some(m)) => Some(m),
                Ok(None) => None,
                Err(e) => {
                    warn!("加载插件清单失败，将使用目录名作为名称: {}", e);
                    None
                }
            };
            let name = manifest
                .as_ref()
                .map(|m| m.name.clone())
                .or_else(|| {
                    parsed.repo_url
                        .trim_end_matches('/')
                        .trim_end_matches(".git")
                        .rsplit('/')
                        .next()
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| "unknown".to_string());
            let dest = get_plugin_install_dir(scope, &name, project_root)?;
            if dest.exists() {
                return Err(PluginError::Other(format!(
                    "目标目录已存在: {}（请先卸载）",
                    dest.display()
                )));
            }
            copy_dir_recursive(tmp.path(), &dest).await?;
            info!("Git 插件包安装成功: {} → {}", name, dest.display());
            return Ok(InstalledEntry {
                name,
                kind: InstalledKind::Plugin,
                path: dest,
            });
        }

        // 回退：解析可安装的技能目录。集合仓库（多个技能、无插件包）会明确报错
        // 并列出候选，不再用 find_skill_dir 静默装第一个（可能装错）。
        // entry_name 传空：Git URL 安装没有市场条目名，跳过条目名匹配。
        let skill_dir = resolve_installable_dir(tmp.path(), "")?;
        let skill_name = skill_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
        let dest = get_install_dir(scope, &skill_name, project_root)?;
        if dest.exists() {
            return Err(PluginError::Other(format!(
                "目标目录已存在: {}（请先卸载）",
                dest.display()
            )));
        }
        copy_dir_recursive(&skill_dir, &dest).await?;
        info!("Git 技能安装成功: {} → {}", skill_name, dest.display());
        Ok(InstalledEntry {
            name: skill_name,
            kind: InstalledKind::Skill,
            path: dest,
        })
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

        // 子路径限定：只在指定子目录范围内收集技能
        let search_root = if let Some(subpath) = &parsed.subpath {
            let sub = tmp.path().join(subpath);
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

        let all_dirs = collect_skill_dirs(&search_root, 0);
        if all_dirs.is_empty() {
            // 根目录本身含 SKILL.md 时 collect_skill_dirs 不会收录根目录（它只看子目录）
            if search_root.join("SKILL.md").exists() {
                let entries = self
                    .install_from_git_impl_single(&search_root, git_url, scope, project_root)
                    .await?;
                return Ok(vec![entries]);
            }
            return Err(PluginError::Other(format!(
                "仓库 {} 中未找到任何可安装的技能（无 SKILL.md）",
                git_url
            )));
        }

        let mut installed: Vec<InstalledEntry> = Vec::new();
        for dir in all_dirs {
            let name = dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            let dest = get_install_dir(scope, &name, project_root)?;
            if dest.exists() {
                tracing::info!("技能 {} 已存在，跳过", name);
                continue;
            }
            copy_dir_recursive(&dir, &dest).await?;
            installed.push(InstalledEntry {
                name,
                kind: InstalledKind::Skill,
                path: dest,
            });
        }
        info!("Git 集合仓库安装完成: 共 {} 个技能", installed.len());
        Ok(installed)
    }

    /// 内部辅助：把单个技能目录安装为目标条目（供 install_all_skills_from_git
    /// 处理"根目录本身就是一个技能"的退化场景）
    async fn install_from_git_impl_single(
        &self,
        src_dir: &Path,
        git_url: &str,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        let skill_name = src_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                parse_github_url(git_url)
                    .repo_url
                    .trim_end_matches('/')
                    .trim_end_matches(".git")
                    .rsplit('/')
                    .next()
                    .unwrap_or("unknown")
                    .to_string()
            });
        let dest = get_install_dir(scope, &skill_name, project_root)?;
        if dest.exists() {
            return Err(PluginError::Other(format!(
                "目标目录已存在: {}（请先卸载）",
                dest.display()
            )));
        }
        copy_dir_recursive(src_dir, &dest).await?;
        Ok(InstalledEntry {
            name: skill_name,
            kind: InstalledKind::Skill,
            path: dest,
        })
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
        let fallback_name = src_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
        self.install_local_dir(src_path, &fallback_name, scope, project_root)
            .await
    }

    /// 统一的本地目录安装逻辑
    ///
    /// 检测 src_dir 是否为完整插件包，决定目标目录并复制。
    async fn install_local_dir(
        &self,
        src_dir: &Path,
        fallback_name: &str,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        let (dest, kind, name) = if is_plugin_package(src_dir) {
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
            let dest = get_plugin_install_dir(scope, &name, project_root)?;
            (dest, InstalledKind::Plugin, name)
        } else {
            let dest = get_install_dir(scope, fallback_name, project_root)?;
            (dest, InstalledKind::Skill, fallback_name.to_string())
        };

        if dest.exists() {
            return Err(PluginError::Other(format!(
                "目标目录已存在: {}（请先卸载）",
                dest.display()
            )));
        }
        copy_dir_recursive(src_dir, &dest).await?;
        // R-FIX-2026-10-12: 落盘后验证「可加载性」，从机制上杜绝
        // 「安装成功提示 + 已安装列表永远看不到」的幽灵安装。
        // 校验失败则清理已复制内容并报错，让前端弹出红色失败而非绿色成功。
        let marker_ok = match kind {
            InstalledKind::Plugin => dest.join(".claude-plugin").join("plugin.json").exists(),
            InstalledKind::Skill => dest.join("SKILL.md").exists(),
        };
        if !marker_ok {
            let _ = tokio::fs::remove_dir_all(&dest).await;
            return Err(PluginError::Other(format!(
                "安装内容校验失败：{:?} 缺少 {}（已清理）。该市场条目的 path 可能指向了错误目录。",
                dest,
                match kind {
                    InstalledKind::Plugin => ".claude-plugin/plugin.json",
                    InstalledKind::Skill => "SKILL.md",
                }
            )));
        }
        match kind {
            InstalledKind::Plugin => {
                info!("插件包安装成功: {} → {}", name, dest.display());
            }
            InstalledKind::Skill => {
                info!("技能安装成功: {} → {}", name, dest.display());
            }
        }
        Ok(InstalledEntry {
            name,
            kind,
            path: dest,
        })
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
    match scope {
        "user" => {
            let home = dirs::home_dir()
                .ok_or_else(|| PluginError::Other("无法获取用户主目录".to_string()))?;
            Ok(home.join(".sinocode").join("skills").join(skill_name))
        }
        "project" => {
            let root =
                project_root.ok_or_else(|| PluginError::Other("项目根目录未指定".to_string()))?;
            Ok(root.join(".sinocode").join("skills").join(skill_name))
        }
        other => Err(PluginError::Other(format!(
            "无效的作用域: {}（支持 user / project）",
            other
        ))),
    }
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
    match scope {
        "user" => {
            let home = dirs::home_dir()
                .ok_or_else(|| PluginError::Other("无法获取用户主目录".to_string()))?;
            Ok(home.join(".sinocode").join("plugins").join(plugin_name))
        }
        "project" => {
            let root =
                project_root.ok_or_else(|| PluginError::Other("项目根目录未指定".to_string()))?;
            Ok(root.join(".sinocode").join("plugins").join(plugin_name))
        }
        other => Err(PluginError::Other(format!(
            "无效的作用域: {}（支持 user / project）",
            other
        ))),
    }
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
        // R16-DEEP-029: 验证默认配置包含 4 个真实存在的市场源
        let config = MarketplaceConfig::with_defaults();
        assert_eq!(config.marketplaces.len(), 4);
        assert_eq!(config.marketplaces[0].name, "anthropic-official");
        assert_eq!(config.marketplaces[1].name, "anthropic-skills");
        assert_eq!(config.marketplaces[2].name, "anthropic-claude-code");
        assert_eq!(config.marketplaces[3].name, "wshobson-agents");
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
            manifest_cache: std::collections::HashMap::new(),
        };
        let changed = config.migrate_legacy().await;
        assert!(changed);
        // 旧名应不存在
        assert!(config.find("claude-official").is_none());
        // 新名应存在（重命名而来，不会重复添加）
        assert!(config.find("anthropic-official").is_some());
        assert_eq!(config.marketplaces.len(), 4); // 1 重命名 + 3 补充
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
            manifest_cache: std::collections::HashMap::new(),
        };
        let _ = config.migrate_legacy().await;
        // 用户自定义源应保留
        assert!(config.find("my-custom").is_some());
        // 默认源应被补充
        assert!(config.find("anthropic-official").is_some());
        assert_eq!(config.marketplaces.len(), 5); // 1 自定义 + 4 默认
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
        // R16-DEEP-029: 默认市场源从 2 个变为 4 个
        assert_eq!(loaded.marketplaces.len(), 4);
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
        let p = parse_github_url(
            "https://github.com/mattpocock/skills/tree/main/agents-md/agent",
        );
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
        let p =
            parse_github_url("https://github.com/mattpocock/skills/tree/main/my-skill");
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
