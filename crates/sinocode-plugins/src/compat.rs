// =============================================================================
// SinoCode Plugins - Claude Code 插件兼容层
// =============================================================================
// 实现 Claude Code 插件目录的读取和解析，同时支持 .claude/ 和 .sinocode/ 目录。
// 项目指令文件查找顺序：SINOCODE.md → CLAUDE.md（优先 SinoCode 自有格式）
// =============================================================================

use crate::commands::SlashCommand;
use crate::error::{PluginError, PluginResult};
use crate::hooks::{AgentHookConfig, Hook, HookEvent, HookManager, HookMode, HookType};
use crate::resolution::{
    resolve_sourced, DotDir, ResolutionReport, ResourceKind, ResourceSource, Sourced,
};
use crate::skills::{Skill, SkillMetadata};
use crate::subagents::{SubagentConfig, SubagentType};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

/// 一次加载最多逐条报出多少处同名冲突，其余折叠成一条计数（避免刷屏）
const CONFLICT_WARN_LIMIT: usize = 20;

/// 读取文本配置文件：先读字节，再按多编码解码。
///
/// 项目指令（`SINOCODE.md` / `CLAUDE.md`）、`settings.json`、规则、hooks、
/// MCP 配置都可能被中文 Windows 编辑器存成 GBK。直接 `read_to_string` 会整份
/// 失败，而调用点普遍把它当作「文件不存在」静默跳过——用户的配置与项目指令
/// 就此完全失效。这里统一走 `decode_output`，与 `read_file` 工具的解码口径一致。
async fn read_text_file(path: &Path) -> std::io::Result<String> {
    let bytes = tokio::fs::read(path).await?;
    Ok(sinocode_tools::decode_output(&bytes))
}

/// 已安装插件包的简要元数据（R-FIX-2026-10-21：供 GUI 面板按包折叠）
///
/// 由 `.claude-plugin/plugin.json` 解析而来，仅承载包级信息（名称/描述/版本），
/// 不含包内部的技能/Hook/命令/子代理组件清单——那些由包自身的加载流程负责，
/// GUI 面板只把"包"作为一条顶层条目展示，包内子组件不再平铺。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginPackageBrief {
    /// 包名称（来自 plugin.json 的 `name`，缺省时用目录名）
    pub name: String,
    /// 包描述（来自 plugin.json 的 `description`，缺省为空）
    pub description: String,
    /// 包版本（来自 plugin.json 的 `version`，缺省为 "1.0.0"）
    pub version: String,
}

/// Claude Code 插件目录结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaudeCodePlugin {
    /// 项目指令文件内容（CLAUDE.md 或 SINOCODE.md）
    pub project_instructions: Option<String>,
    /// 设置
    pub settings: Option<ClaudeCodeSettings>,
    /// 规则文件
    pub rules: Vec<RuleFile>,
    /// Skills
    pub skills: Vec<Skill>,
    /// Hooks
    pub hooks: Vec<Hook>,
    /// 斜杠命令
    pub commands: Vec<SlashCommand>,
    /// Subagents
    pub subagents: Vec<SubagentConfig>,
    /// MCP 服务器配置
    pub mcp_servers: HashMap<String, serde_json::Value>,
    /// 本次加载的来源目录，由 [`PluginCompatLayer::load_plugins_from_dir`] 盖戳。
    ///
    /// 只用于同名冲突的优先级判定与诊断输出；`#[serde(skip)]` 是因为它是路径的
    /// 派生值，写进任何序列化产物都会在下次反序列化时失真。内存里构造的插件
    /// （测试、调用方自建）保持 [`ResourceSource::Unknown`]，按加载顺序定胜负。
    #[serde(skip, default)]
    pub source: ResourceSource,
}

impl ClaudeCodePlugin {
    /// 创建空的插件结构
    pub fn empty() -> Self {
        Self {
            project_instructions: None,
            settings: None,
            rules: Vec::new(),
            skills: Vec::new(),
            hooks: Vec::new(),
            commands: Vec::new(),
            subagents: Vec::new(),
            mcp_servers: HashMap::new(),
            source: ResourceSource::Unknown,
        }
    }

    /// 合并另一个插件到当前插件（当前插件优先，列表字段追加）
    ///
    /// 供调用方自行拼装插件使用。[`Self::load_all`] 不走这里：它需要保留每个组件
    /// 各自的来源才能判定同名优先级并给出冲突诊断，见 [`crate::resolution`]。
    pub fn merge(&mut self, other: ClaudeCodePlugin) {
        // 项目指令：当前优先
        if self.project_instructions.is_none() {
            self.project_instructions = other.project_instructions;
        }
        // 设置：当前优先
        if self.settings.is_none() {
            self.settings = other.settings;
        }
        // 规则、Skills、Hooks、Commands、Subagents：追加
        self.rules.extend(other.rules);
        self.skills.extend(other.skills);
        self.hooks.extend(other.hooks);
        self.commands.extend(other.commands);
        self.subagents.extend(other.subagents);
        // MCP 服务器：当前优先，补充缺失的
        for (key, value) in other.mcp_servers {
            self.mcp_servers.entry(key).or_insert(value);
        }
    }

    /// 统计插件包包含的组件总数
    pub fn component_count(&self) -> usize {
        self.rules.len()
            + self.skills.len()
            + self.hooks.len()
            + self.commands.len()
            + self.subagents.len()
            + self.mcp_servers.len()
    }
}

/// 只合并标量与映射字段（项目指令 / settings / MCP），五类列表字段忽略。
///
/// 列表字段走 [`crate::resolution::resolve_sourced`]；它们不能在这里合并，
/// 因为合并之后来源就丢了，谁盖掉谁只能靠 push 顺序猜。
fn merge_scalars_from(acc: &mut ClaudeCodePlugin, other: &ClaudeCodePlugin) {
    if acc.project_instructions.is_none() {
        acc.project_instructions = other.project_instructions.clone();
    }
    if acc.settings.is_none() {
        acc.settings = other.settings.clone();
    }
    for (key, value) in &other.mcp_servers {
        acc.mcp_servers
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
}

/// Hook 的身份键：事件 + 工具匹配器 + 名称。
///
/// 不能只用 name——嵌套格式里 `name` 直接取命令字符串，于是两种合法配置都会被
/// 误判成重复：同一脚本挂在两个事件上（旧的「项目 vs 全局」去重正是这么吃的），
/// 以及同一事件下同一脚本配两个不同 matcher。加上 event/matcher 后，只有
/// 「同事件同匹配器同命令」才算重复，而那本来就是该合并的东西。
fn hook_dedup_key(hook: &Hook) -> String {
    // 单一尺子：与 HookManager::register 的查重是同一个键（`Hook::identity_key`）。
    // 两处各写一份就会出现「解析层认为重复、注册层照单全收」的双执行。
    hook.identity_key()
}

/// Claude Code 设置文件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaudeCodeSettings {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

/// 规则文件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleFile {
    pub name: String,
    pub content: String,
    pub path: PathBuf,
}

/// hooks.json 文件结构（R-FIX-2026-10-21：双格式兼容）
///
/// 同时接受两种 `hooks` 字段形态：
/// - **旧版 SinoCode 扁平格式**：`hooks: [HookEntry, ...]`，每项带 `event`/`command` 字段；
/// - **Claude Code 嵌套格式**：`hooks: { "PostToolUse": [ { matcher, hooks: [ { type, command, ... } ] }, ... ] }`，
///   事件名作为 key。Claude Code 官方插件包（如 claude-security）使用此格式。
///
/// 顶层额外可选 `description` 字段（Claude Code 包通常携带）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HooksFile {
    #[serde(default)]
    hooks: HooksField,
    /// 仅 Claude Code 格式携带；忽略存储，不参与执行
    #[serde(default)]
    #[allow(dead_code)]
    description: Option<String>,
}

/// `hooks` 字段的两种形态
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum HooksField {
    /// 旧版扁平条目数组
    Flat(Vec<HookEntry>),
    /// Claude Code 嵌套格式：事件名 → 匹配器分组数组
    Nested(HashMap<String, serde_json::Value>),
}

impl Default for HooksField {
    fn default() -> Self {
        Self::Flat(Vec::new())
    }
}

/// `enabled` 缺省为真：旧格式条目没有该字段，缺省语义必须是「启用」。
fn default_hook_enabled() -> bool {
    true
}

/// hooks.json 中的单个 Hook 条目（扁平格式）
///
/// 既要容纳旧格式的 `command`/`script`，也要容纳「设置→Hooks」保存的
/// 完整 `Hook` 序列化结果（GUI 会把 `enabled`/`hook_type`/`prompt`/
/// `timeout`/`async_run`/`mode` 一并写出）。少一个字段，那个开关就会在
/// 解析层被静默丢弃——曾硬编码 `enabled: true` 导致关掉开关仍执行。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HookEntry {
    event: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    hook_type: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    agent_config: Option<AgentHookConfig>,
    #[serde(default)]
    matcher: Option<String>,
    #[serde(default)]
    status_message: Option<String>,
    #[serde(default, rename = "if", alias = "if_condition")]
    if_cond: Option<String>,
    #[serde(default = "default_hook_enabled")]
    enabled: bool,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default, rename = "async", alias = "async_run")]
    async_run: bool,
    #[serde(default)]
    mode: Option<HookMode>,
}

/// Claude Code 嵌套格式：一个事件下的单条匹配器分组
///
/// 结构：`{ "matcher": "Bash", "if": "Bash(git push *)", "hooks": [ { type, command, ... } ] }`
#[derive(Debug, Clone, Deserialize)]
struct NestedMatcherGroup {
    #[serde(default)]
    matcher: Option<String>,
    /// Claude Code 条件过滤器：`ToolName(cmd pattern)` 形式的 glob。
    /// 加载后写入 `Hook.if_condition`，执行时结合工具参数求值。
    #[serde(default, rename = "if")]
    if_cond: Option<String>,
    #[serde(default, rename = "hooks")]
    hooks: Vec<NestedHookItem>,
}

/// Claude Code 嵌套格式：分组内的一条可执行 Hook
#[derive(Debug, Clone, Deserialize)]
struct NestedHookItem {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    matcher: Option<String>,
    #[serde(default)]
    status_message: Option<String>,
    /// `true` 时 Hook 以 Observer（fire-and-forget）模式执行，不参与 proceed 判定。
    ///
    /// Claude Code 的 `async` 与 `asyncRewake` 是两个独立字段，实际插件会同时写两个；
    /// 若都用 `alias` 映射到同一字段，serde 会报 duplicate field 并丢掉整个 hook。
    #[serde(default, rename = "async")]
    async_flag: Option<bool>,
    /// Claude Code `asyncRewake`（唤醒语义在宿主中与 async 等价）
    #[serde(default, rename = "asyncRewake")]
    async_rewake: Option<bool>,
    /// 条目级条件过滤器（Claude Code `if`），优先于分组级
    #[serde(default, rename = "if")]
    if_cond: Option<String>,
    /// 超时秒数（嵌套格式扩展字段）
    #[serde(default)]
    timeout: Option<u64>,
    /// 条目级启用开关（缺省启用）
    #[serde(default = "default_hook_enabled")]
    enabled: bool,
}

/// mcp/servers.json 文件结构
///
/// 兼容两种字段名：
/// - `mcpServers`（camelCase，Claude Code 标准）
/// - `mcp_servers`（snake_case，旧版 SinoCode）
#[derive(Debug, Clone, Serialize, Deserialize)]
struct McpServersFile {
    #[serde(default, alias = "mcpServers")]
    mcp_servers: HashMap<String, serde_json::Value>,
    /// SinoCode 扩展：true 表示该包内 MCP 服务器按需加载——
    /// 宿主启动时不连接、不注册工具，仅在该包技能被加载时懒连接。
    #[serde(default, rename = "x-sinocode-on-demand")]
    on_demand: bool,
}

/// 单个已安装插件包声明的 MCP 服务器集合
#[derive(Debug, Clone)]
pub struct PluginMcpDeclaration {
    /// 插件包名（plugins/ 下的目录名）
    pub pkg: String,
    /// 是否按需加载（x-sinocode-on-demand）
    pub on_demand: bool,
    /// 服务器名 → 传输配置
    pub servers: HashMap<String, sinocode_tools::mcp::McpTransportConfig>,
}

/// 把 mcp/servers.json 中单条服务器原始 JSON 解析为传输配置。
///
/// 支持 SinoCode 标签格式（`{"type":"stdio"|"http", ...}`）。
pub fn parse_plugin_mcp_transport(
    name: &str,
    value: &serde_json::Value,
) -> PluginResult<sinocode_tools::mcp::McpTransportConfig> {
    serde_json::from_value::<sinocode_tools::mcp::McpTransportConfig>(value.clone()).map_err(|e| {
        PluginError::InvalidConfig {
            message: format!("解析插件 MCP 服务器 {} 配置失败: {}", name, e),
            path: PathBuf::from("mcp/servers.json"),
        }
    })
}

/// 从技能文件路径反推所属插件包名。
///
/// 识别 `.../plugins/<pkg>/skills/...`（含 .sinocode / .claude 两种布局）；
/// 不属于任何插件包的技能（如全局 ~/.sinocode/skills）返回 None。
pub fn skill_package_of(skill_path: &Path) -> Option<String> {
    let parts: Vec<&str> = skill_path.iter().filter_map(|c| c.to_str()).collect();
    let pos = parts.iter().position(|c| *c == "plugins")?;
    let pkg = *parts.get(pos + 1)?;
    if *parts.get(pos + 2)? != "skills" {
        return None;
    }
    Some(pkg.to_string())
}

/// 把插件清单中声明的技能相对路径解析为插件目录内的绝对路径
///
/// 清单里的路径形如 `./skills/engineering/tdd`。为防止恶意插件包借 `../`
/// 越界读取插件目录外的文件，解析后校验结果仍位于插件目录内，越界一律拒绝。
fn resolve_declared_skill_path(plugin_dir: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.trim();
    // 仅剥掉一层 "./" 前缀；"../" 必须原样保留，才能被下面的越界校验拦下
    let rel = rel.strip_prefix("./").unwrap_or(rel);
    if rel.is_empty() {
        return None;
    }
    let base = plugin_dir.canonicalize().ok()?;
    let candidate = plugin_dir.join(rel).canonicalize().ok()?;
    if !candidate.starts_with(&base) {
        return None;
    }
    Some(candidate)
}

/// 递归收集含 `SKILL.md` 的技能目录（最多 3 层）
///
/// 兼容 `skills/<技能>/SKILL.md` 与 `skills/<分类>/<技能>/SKILL.md` 两种布局。
/// 跳过符号链接、`.git`、`node_modules`，避免越界与无意义遍历。
async fn collect_skill_dirs_recursive(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 {
        return;
    }
    let mut entries = match tokio::fs::read_dir(root).await {
        Ok(e) => e,
        Err(e) => {
            warn!("读取 Skills 目录失败 {:?}: {}", root, e);
            return;
        }
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let meta = match tokio::fs::symlink_metadata(&path).await {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if name == ".git" || name == "node_modules" {
            continue;
        }
        if path.join("SKILL.md").exists() {
            out.push(path);
        } else {
            Box::pin(collect_skill_dirs_recursive(&path, depth + 1, out)).await;
        }
    }
}

/// 插件兼容层
pub struct PluginCompatLayer {
    /// 项目根目录
    project_root: PathBuf,
    /// 用户主目录覆盖（测试隔离用）；None 时使用系统真实主目录
    home_dir: Option<PathBuf>,
    /// 工作区是否已信任：未信任时只加载全局资源，跳过项目内全部组件
    trusted: bool,
}

impl PluginCompatLayer {
    /// 创建新的插件兼容层
    pub fn new(project_root: PathBuf) -> Self {
        Self {
            project_root,
            home_dir: None,
            trusted: true,
        }
    }

    /// 创建只加载全局资源的兼容层（未信任工作区）
    pub fn new_untrusted(project_root: PathBuf) -> Self {
        Self {
            project_root,
            home_dir: None,
            trusted: false,
        }
    }

    /// 指定用户主目录（测试隔离用），避免加载真实 ~/.sinocode 下的全局插件/Skills
    #[cfg(test)]
    pub(crate) fn with_home(project_root: PathBuf, home_dir: PathBuf) -> Self {
        Self {
            project_root,
            home_dir: Some(home_dir),
            trusted: true,
        }
    }

    /// 工作区是否已信任
    pub fn is_trusted(&self) -> bool {
        self.trusted
    }

    /// 返回用户主目录：优先使用覆盖值，否则回退到系统真实主目录
    fn home_dir(&self) -> Option<PathBuf> {
        self.home_dir.clone().or_else(dirs::home_dir)
    }

    /// 加载 .claude/ 目录中的所有插件
    pub async fn load_claude_plugins(&self) -> PluginResult<ClaudeCodePlugin> {
        if !self.trusted {
            debug!("工作区未信任，跳过 .claude/ 项目插件");
            return Ok(ClaudeCodePlugin::empty());
        }
        let claude_dir = self.project_root.join(".claude");
        if !claude_dir.exists() {
            debug!(".claude/ 目录不存在: {:?}", claude_dir);
            return Ok(ClaudeCodePlugin::empty());
        }
        self.load_plugins_from_dir(&claude_dir).await
    }

    /// 加载 .sinocode/ 目录中的所有插件（SinoCode 自有格式）
    pub async fn load_sinocode_plugins(&self) -> PluginResult<ClaudeCodePlugin> {
        if !self.trusted {
            debug!("工作区未信任，跳过 .sinocode/ 项目插件");
            return Ok(ClaudeCodePlugin::empty());
        }
        let sinocode_dir = self.project_root.join(".sinocode");
        if !sinocode_dir.exists() {
            debug!(".sinocode/ 目录不存在: {:?}", sinocode_dir);
            return Ok(ClaudeCodePlugin::empty());
        }
        self.load_plugins_from_dir(&sinocode_dir).await
    }

    /// 从指定目录加载所有插件组件
    async fn load_plugins_from_dir(&self, plugin_dir: &Path) -> PluginResult<ClaudeCodePlugin> {
        let project_instructions = self.load_project_instructions().await;
        let settings = self.load_settings(plugin_dir).await?;
        let rules = self.load_rules(plugin_dir).await;
        let skills = self.load_skills(plugin_dir).await;
        let hooks = self.load_hooks(plugin_dir).await?;
        let commands = self.load_commands(plugin_dir).await;
        let mut subagents = self.load_subagents(plugin_dir).await?;
        // R-FIX-2026-10-12: Claude Code 插件包格式的 agents/*.md（frontmatter + 正文）。
        // 详见 load_markdown_agents 文档——不加载它们，agent 类插件包装了也看不见。
        subagents.extend(self.load_markdown_agents(plugin_dir));
        let mcp_servers = self.load_mcp_servers(plugin_dir).await?;

        Ok(ClaudeCodePlugin {
            project_instructions,
            settings,
            rules,
            skills,
            hooks,
            commands,
            subagents,
            mcp_servers,
            source: self.classify_source(plugin_dir),
        })
    }

    /// 判定一个加载目录的来源，供同名冲突的优先级与诊断使用
    ///
    /// 同一个方法服务项目目录（`.sinocode`/`.claude`）与每个插件包目录，
    /// 两者产出的 rank 不同：散放资源优先于包内资源。
    fn classify_source(&self, plugin_dir: &Path) -> ResourceSource {
        let home = self.home_dir();
        ResourceSource::classify(plugin_dir, &self.project_root, home.as_deref())
    }

    /// 加载项目指令文件（优先 SINOCODE.md，回退 CLAUDE.md）
    pub async fn load_project_instructions(&self) -> Option<String> {
        // 优先查找 SINOCODE.md
        let sinocode_md = self.project_root.join("SINOCODE.md");
        if sinocode_md.exists() {
            match read_text_file(&sinocode_md).await {
                Ok(content) => {
                    debug!("加载项目指令文件: SINOCODE.md");
                    return Some(content);
                }
                Err(e) => {
                    warn!("读取 SINOCODE.md 失败: {}", e);
                }
            }
        }

        // 回退到 CLAUDE.md
        let claude_md = self.project_root.join("CLAUDE.md");
        if claude_md.exists() {
            match read_text_file(&claude_md).await {
                Ok(content) => {
                    debug!("加载项目指令文件: CLAUDE.md");
                    return Some(content);
                }
                Err(e) => {
                    warn!("读取 CLAUDE.md 失败: {}", e);
                }
            }
        }

        debug!("未找到项目指令文件（SINOCODE.md 或 CLAUDE.md）");
        None
    }

    /// 加载设置文件（settings.json）
    async fn load_settings(&self, plugin_dir: &Path) -> PluginResult<Option<ClaudeCodeSettings>> {
        let settings_path = plugin_dir.join("settings.json");
        if !settings_path.exists() {
            debug!("设置文件不存在: {:?}", settings_path);
            return Ok(None);
        }

        let content = read_text_file(&settings_path).await?;
        let settings: ClaudeCodeSettings =
            serde_json::from_str(&content).map_err(|e| PluginError::InvalidConfig {
                message: format!("解析 settings.json 失败: {}", e),
                path: settings_path.clone(),
            })?;

        debug!("加载设置文件: {:?}", settings_path);
        Ok(Some(settings))
    }

    /// 加载规则文件（rules/ 目录下的 .md 文件）
    pub async fn load_rules(&self, plugin_dir: &Path) -> Vec<RuleFile> {
        let rules_dir = plugin_dir.join("rules");
        if !rules_dir.exists() {
            debug!("规则目录不存在: {:?}", rules_dir);
            return Vec::new();
        }

        let mut rules = Vec::new();
        let mut entries = match tokio::fs::read_dir(&rules_dir).await {
            Ok(entries) => entries,
            Err(e) => {
                warn!("读取规则目录失败: {}", e);
                return Vec::new();
            }
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("md") {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown")
                    .to_string();

                match read_text_file(&path).await {
                    Ok(content) => {
                        debug!("加载规则文件: {:?}", path);
                        rules.push(RuleFile {
                            name,
                            content,
                            path: path.clone(),
                        });
                    }
                    Err(e) => {
                        warn!("读取规则文件失败 {:?}: {}", path, e);
                    }
                }
            }
        }

        rules
    }

    /// 加载 Skills（skills/ 目录下的每个子目录是一个 Skill，包含 SKILL.md）
    ///
    /// 支持两种布局：
    /// 1. **清单声明**：插件包 `.claude-plugin/plugin.json` 的 `skills` 数组显式列出
    ///    技能路径（如 `./skills/engineering/tdd`）→ 以清单为准（作者可借此排除
    ///    实验性技能，与 Claude Code 的行为一致）。
    /// 2. **目录发现**：清单未声明时，递归查找 `skills/` 下含 `SKILL.md` 的目录
    ///    （最多 3 层），兼容 `skills/<skill>/` 与 `skills/<分类>/<skill>/` 两种深度。
    ///
    /// 旧实现只扫描一层，`skills/<分类>/<技能>/SKILL.md` 这种官方插件包常见的
    /// 两级嵌套会被整个漏掉（插件"安装成功"但加载到 0 个技能）。
    pub async fn load_skills(&self, plugin_dir: &Path) -> Vec<Skill> {
        let skills_dir = plugin_dir.join("skills");
        if !skills_dir.exists() {
            debug!("Skills 目录不存在: {:?}", skills_dir);
            return Vec::new();
        }

        // 优先按插件包清单声明的技能列表加载
        let declared = self.read_declared_skill_paths(plugin_dir).await;
        if !declared.is_empty() {
            debug!(
                "插件清单声明了 {} 个技能，按清单加载: {:?}",
                declared.len(),
                plugin_dir
            );
            let mut skills = Vec::new();
            for rel in declared {
                let Some(path) = resolve_declared_skill_path(plugin_dir, &rel) else {
                    warn!("插件清单声明的技能路径无效或越界，已跳过: {}", rel);
                    continue;
                };
                if let Some(skill) = self.load_single_skill(&path).await {
                    skills.push(skill);
                }
            }
            return skills;
        }

        // 回退：递归扫描 skills/ 目录
        let mut dirs: Vec<PathBuf> = Vec::new();
        collect_skill_dirs_recursive(&skills_dir, 0, &mut dirs).await;
        let mut skills = Vec::new();
        for dir in dirs {
            if let Some(skill) = self.load_single_skill(&dir).await {
                skills.push(skill);
            }
        }

        skills
    }

    /// 读取插件包清单 `.claude-plugin/plugin.json` 中声明的技能路径列表
    ///
    /// 只取 `skills` 字段，用独立的宽松结构体解析——避免因清单里其它字段格式
    /// 不认识而导致整体解析失败、静默退化为目录扫描。
    async fn read_declared_skill_paths(&self, plugin_dir: &Path) -> Vec<String> {
        let manifest_path = plugin_dir.join(".claude-plugin").join("plugin.json");
        if !manifest_path.exists() {
            return Vec::new();
        }
        let content = match read_text_file(&manifest_path).await {
            Ok(c) => c,
            Err(e) => {
                warn!("读取插件包清单失败 {:?}: {}", manifest_path, e);
                return Vec::new();
            }
        };
        #[derive(Debug, Clone, serde::Deserialize)]
        struct SkillsOnlyManifest {
            #[serde(default)]
            skills: Vec<String>,
        }
        match serde_json::from_str::<SkillsOnlyManifest>(&content) {
            Ok(m) => m.skills,
            Err(e) => {
                warn!("解析插件包清单技能列表失败 {:?}: {}", manifest_path, e);
                Vec::new()
            }
        }
    }

    /// 从单个 Skill 目录加载 Skill
    ///
    /// 按需加载模式：只解析 YAML front matter 获取元数据，
    /// 不读取 SKILL.md 正文内容。完整内容通过 `PluginRuntime::load_skill_content` 按需加载。
    async fn load_single_skill(&self, skill_dir: &Path) -> Option<Skill> {
        let skill_md = skill_dir.join("SKILL.md");
        if !skill_md.exists() {
            warn!("Skill 目录缺少 SKILL.md: {:?}", skill_dir);
            return None;
        }

        // 读取 SKILL.md 内容以解析 front matter（仅用于元数据提取，不保留正文）
        let content = read_text_file(&skill_md).await.ok()?;
        let skill_name = skill_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        // 解析元数据，记录 SKILL.md 文件路径用于按需加载
        let metadata = self.parse_skill_metadata(&skill_name, &content, skill_md.clone());

        // 名称/描述校验（§7.5）：坏 name 拒绝加载，质量告警保留（见
        // `validate_metadata` 的两档语义）
        match crate::skills::validate_metadata(&metadata) {
            Err(reason) => {
                warn!("Skill {:?} 校验失败，已跳过: {}", skill_name, reason);
                return None;
            }
            Ok(warnings) => {
                for w in warnings {
                    warn!("Skill {:?}: {}", skill_name, w);
                }
            }
        }

        // 收集支持文件和脚本
        let mut supporting_files = Vec::new();
        let mut scripts = Vec::new();

        if let Ok(mut entries) = tokio::fs::read_dir(skill_dir).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let entry_path = entry.path();
                if entry_path == skill_md {
                    continue;
                }
                let file_name = entry_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();

                if file_name.starts_with('.') {
                    continue; // 跳过隐藏文件
                }

                let relative = entry_path
                    .strip_prefix(&self.project_root)
                    .unwrap_or(&entry_path)
                    .to_string_lossy()
                    .to_string();

                if entry_path.is_file() {
                    let ext = entry_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("");
                    match ext {
                        "sh" | "ps1" | "py" | "js" | "ts" => {
                            scripts.push(relative);
                        }
                        _ => {
                            supporting_files.push(relative);
                        }
                    }
                }
            }
        }

        debug!(
            "加载 Skill 元数据: {} (路径: {:?})",
            skill_name, metadata.file_path
        );
        Some(Skill {
            metadata,
            // 按需加载：初始加载时不读取正文内容，留空待按需加载
            content: String::new(),
            supporting_files,
            scripts,
        })
    }

    /// 从 SKILL.md 内容解析元数据
    ///
    /// `file_path` 为 SKILL.md 的完整路径，记录到 metadata 中用于按需加载完整内容。
    fn parse_skill_metadata(&self, name: &str, content: &str, file_path: PathBuf) -> SkillMetadata {
        // 尝试从 YAML front matter 解析元数据
        if let Some(front_matter) = self.extract_yaml_front_matter(content) {
            if let Ok(mut meta) = serde_yaml::from_str::<SkillMetadata>(&front_matter) {
                // file_path 被 #[serde(skip)] 跳过，需要手动设置
                meta.file_path = file_path;
                return meta;
            }
        }

        // 回退：从内容推断元数据
        let description = content
            .lines()
            .find(|line| !line.trim().is_empty() && !line.trim().starts_with('#'))
            .unwrap_or("无描述")
            .trim()
            .to_string();

        SkillMetadata {
            name: name.to_string(),
            description,
            file_path,
            ..Default::default()
        }
    }

    /// 提取 YAML front matter（--- 包裹的部分）
    fn extract_yaml_front_matter(&self, content: &str) -> Option<String> {
        let trimmed = content.trim_start();
        if !trimmed.starts_with("---") {
            return None;
        }

        let rest = &trimmed[3..];
        let end = rest.find("---")?;
        Some(rest[..end].trim().to_string())
    }

    /// 加载 Hooks（hooks/hooks.json）
    ///
    /// R-FIX-2026-10-21：同时支持两种格式——
    /// 1. 旧版 SinoCode 扁平格式：`hooks: [ { event, command|script, matcher }, ... ]`
    /// 2. Claude Code 嵌套格式：`hooks: { "Event": [ { matcher, if, hooks: [ { type, command, ... } ] } ] }`
    ///    （Claude Code 官方插件包如 claude-security 使用此格式）
    ///
    /// 嵌套格式的条目过滤：顶层 `matcher` 作为工具名过滤器生效；
    /// `if`（形如 `Bash(git push *)`）写入 `Hook.if_condition`，执行时按
    /// 工具名别名（Bash → run_command 等）与命令文本 glob 求值。
    /// `async`/`asyncRewake` 映射到 `async_run`，`timeout` 映射到超时。
    pub async fn load_hooks(&self, plugin_dir: &Path) -> PluginResult<Vec<Hook>> {
        let hooks_path = plugin_dir.join("hooks").join("hooks.json");
        if !hooks_path.exists() {
            debug!("Hooks 文件不存在: {:?}", hooks_path);
            return Ok(Vec::new());
        }

        let content = read_text_file(&hooks_path).await?;
        let hooks_file: HooksFile =
            serde_json::from_str(&content).map_err(|e| PluginError::HookParseFailed {
                reason: format!("解析 hooks.json 失败: {}", e),
            })?;

        let mut hooks = Vec::new();
        match hooks_file.hooks {
            HooksField::Flat(entries) => {
                for entry in entries {
                    match self.parse_hook_entry(entry) {
                        Ok(hook) => hooks.push(hook),
                        Err(e) => {
                            warn!("跳过无效 Hook: {}", e);
                        }
                    }
                }
            }
            HooksField::Nested(events) => {
                for (event_name, value) in events {
                    hooks.extend(self.parse_nested_hooks(&event_name, value, Some(plugin_dir)));
                }
            }
        }

        debug!("加载 {} 个 Hooks", hooks.len());
        Ok(hooks)
    }

    /// 解析 Claude Code 嵌套格式中单个事件的全部匹配器分组
    fn parse_nested_hooks(
        &self,
        event_name: &str,
        value: serde_json::Value,
        plugin_root: Option<&Path>,
    ) -> Vec<Hook> {
        let event = match self.parse_event_name(event_name) {
            Some(e) => e,
            None => {
                warn!("未知 Hook 事件类型: {}, 跳过该事件下全部条目", event_name);
                return Vec::new();
            }
        };

        let groups: Vec<NestedMatcherGroup> = match value.as_array().cloned().map(|arr| {
            serde_json::from_value::<Vec<NestedMatcherGroup>>(serde_json::Value::Array(arr))
        }) {
            Some(Ok(groups)) => groups,
            Some(Err(e)) => {
                warn!("解析事件 {} 的匹配器分组失败: {}, 跳过", event_name, e);
                return Vec::new();
            }
            None => {
                warn!(
                    "事件 {} 的配置不是数组（实际为 {}），跳过",
                    event_name, value
                );
                return Vec::new();
            }
        };

        let mut hooks = Vec::new();
        for group in groups {
            if let Some(ref if_cond) = group.if_cond {
                debug!(
                    "Hook 条件过滤器 {} 已加载，将在执行时结合工具参数求值（事件 {}）",
                    if_cond, event_name
                );
            }
            for item in group.hooks {
                let item_type = item.r#type.as_deref().unwrap_or("command");
                if item_type != "command" {
                    warn!(
                        "嵌套 Hook 类型 '{}'（事件 {}）暂不支持，跳过",
                        item_type, event_name
                    );
                    continue;
                }
                let Some(command) = item.command else {
                    warn!("嵌套 Hook 条目缺少 command（事件 {}），跳过", event_name);
                    continue;
                };
                // Claude Code 插件命令依赖 ${CLAUDE_PLUGIN_ROOT} 环境变量，
                // 宿主不注入该变量，解析期直接替换为插件实际目录（统一正斜杠，兼容 sh）
                let command = match plugin_root {
                    Some(root) => command.replace(
                        "${CLAUDE_PLUGIN_ROOT}",
                        &root.to_string_lossy().replace('\\', "/"),
                    ),
                    None => command,
                };
                // 条目级 matcher 优先，回退分组级 matcher
                let matcher = item.matcher.clone().or_else(|| group.matcher.clone());
                let name = command.clone();
                hooks.push(Hook {
                    // 条目级条件优先，回退分组级条件（与 matcher 分层同口径）
                    if_condition: item.if_cond.clone().or_else(|| group.if_cond.clone()),
                    name,
                    event: event.clone(),
                    hook_type: HookType::Command,
                    command: Some(command),
                    prompt: None,
                    agent_config: None,
                    matcher,
                    enabled: item.enabled,
                    status_message: item.status_message.clone(),
                    timeout: item.timeout,
                    async_run: item.async_flag.or(item.async_rewake).unwrap_or(false),
                    mode: None,
                });
            }
        }
        hooks
    }

    /// 解析事件名——**唯一权威源**是 `HookManager::parse_event_name`。
    ///
    /// 此处曾维护第二张硬编码表，新增 `HookEvent` 变体时两张表会各自漂移
    /// （曾漏 `PostToolUseFailure` / `PostCompact` / `PermissionRequest` /
    /// `PermissionDenied` / `PrepareNextTurn`），与 §1「新增符号要有真实接线」
    /// 同类。兼容层只做配置格式适配，事件名解析统一委托。
    fn parse_event_name(&self, name: &str) -> Option<HookEvent> {
        HookManager::parse_event_name(name)
    }

    /// 解析单个 Hook 条目
    fn parse_hook_entry(&self, entry: HookEntry) -> PluginResult<Hook> {
        // 与 parse_event_name 共用唯一权威源，避免第三张事件名表。
        let event = HookManager::parse_event_name(&entry.event).ok_or_else(|| {
            PluginError::HookParseFailed {
                reason: format!("未知的 Hook 事件类型: {}", entry.event),
            }
        })?;

        // 显式 hook_type 优先（GUI/Claude Code 都会写），缺省按旧格式的
        // command 处理。旧实现只认 command/script，prompt 类型条目直接被
        // 判为「必须指定 command 或 script」丢弃。
        let requested = entry
            .hook_type
            .as_deref()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty());
        let hook_type = match requested.as_deref() {
            None | Some("command") => HookType::Command,
            Some("prompt") => HookType::Prompt,
            Some("agent") => HookType::Agent,
            Some(other) => {
                return Err(PluginError::HookParseFailed {
                    reason: format!("未知的 Hook 类型: {}", other),
                })
            }
        };

        // 旧格式的 script 与 command 等价，都作为命令来源。
        let command = entry.command.clone().or_else(|| entry.script.clone());
        let prompt = entry.prompt.clone();

        // 必需字段按类型校验：失败要能定位到具体条目，而不是运行期空跑。
        match hook_type {
            HookType::Command if command.is_none() => {
                return Err(PluginError::HookParseFailed {
                    reason: "命令 Hook 必须指定 command 或 script".to_string(),
                })
            }
            HookType::Prompt if prompt.as_deref().unwrap_or("").trim().is_empty() => {
                return Err(PluginError::HookParseFailed {
                    reason: "Prompt Hook 必须指定 prompt".to_string(),
                })
            }
            HookType::Agent if entry.agent_config.is_none() => {
                return Err(PluginError::HookParseFailed {
                    reason: "Agent Hook 必须指定 agent_config".to_string(),
                })
            }
            _ => {}
        }

        let name = entry
            .name
            .filter(|n| !n.trim().is_empty())
            .or_else(|| command.clone())
            .or_else(|| prompt.clone())
            .unwrap_or_else(|| "unnamed".to_string());

        Ok(Hook {
            if_condition: entry.if_cond,
            name,
            event,
            hook_type,
            command,
            prompt,
            agent_config: entry.agent_config,
            matcher: entry.matcher,
            enabled: entry.enabled,
            status_message: entry.status_message,
            timeout: entry.timeout,
            async_run: entry.async_run,
            mode: entry.mode,
        })
    }

    /// 加载斜杠命令（commands/ 目录下的 .md 文件）
    pub async fn load_commands(&self, plugin_dir: &Path) -> Vec<SlashCommand> {
        let commands_dir = plugin_dir.join("commands");
        if !commands_dir.exists() {
            debug!("命令目录不存在: {:?}", commands_dir);
            return Vec::new();
        }

        let mut commands = Vec::new();
        let mut entries = match tokio::fs::read_dir(&commands_dir).await {
            Ok(entries) => entries,
            Err(e) => {
                warn!("读取命令目录失败: {}", e);
                return Vec::new();
            }
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("md") {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown")
                    .to_string();

                match read_text_file(&path).await {
                    Ok(content) => {
                        let command = self.parse_command_file(&name, &content);
                        debug!("加载斜杠命令: /{}", name);
                        commands.push(command);
                    }
                    Err(e) => {
                        warn!("读取命令文件失败 {:?}: {}", path, e);
                    }
                }
            }
        }

        commands
    }

    /// 解析命令 .md 文件
    fn parse_command_file(&self, name: &str, content: &str) -> SlashCommand {
        // 尝试从 YAML front matter 解析命令描述（frontmatter 字段与 SlashCommand 结构不完全匹配，
        // 因此仅提取 description，避免因 name/args/handler 必填字段缺失导致解析始终失败）
        let description = if let Some(front_matter) = self.extract_yaml_front_matter(content) {
            #[derive(serde::Deserialize)]
            struct CommandFrontMatter {
                #[serde(default)]
                description: Option<String>,
            }
            serde_yaml::from_str::<CommandFrontMatter>(&front_matter)
                .ok()
                .and_then(|fm| fm.description)
                .filter(|s| !s.trim().is_empty())
        } else {
            None
        };

        let description = description.unwrap_or_else(|| {
            // 回退：从内容推断
            content
                .lines()
                .find(|line| !line.trim().is_empty() && !line.trim().starts_with('#'))
                .unwrap_or("自定义命令")
                .trim()
                .to_string()
        });

        SlashCommand {
            name: name.to_string(),
            description,
            args: Vec::new(),
            handler: content.to_string(),
        }
    }

    /// 加载 Subagents（subagents/ 目录下的 .json 或 .yaml 文件）
    async fn load_subagents(&self, plugin_dir: &Path) -> PluginResult<Vec<SubagentConfig>> {
        let subagents_dir = plugin_dir.join("subagents");
        if !subagents_dir.exists() {
            debug!("Subagents 目录不存在: {:?}", subagents_dir);
            return Ok(Vec::new());
        }

        let mut subagents = Vec::new();
        let mut entries = match tokio::fs::read_dir(&subagents_dir).await {
            Ok(entries) => entries,
            Err(e) => {
                warn!("读取 Subagents 目录失败: {}", e);
                return Ok(Vec::new());
            }
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }

            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let content = match read_text_file(&path).await {
                Ok(c) => c,
                Err(e) => {
                    warn!("读取 Subagent 配置失败 {:?}: {}", path, e);
                    continue;
                }
            };

            let config: SubagentConfig = match ext {
                "json" => match serde_json::from_str(&content) {
                    Ok(c) => c,
                    Err(e) => {
                        warn!("解析 Subagent JSON 失败 {:?}: {}", path, e);
                        continue;
                    }
                },
                "yaml" | "yml" => match serde_yaml::from_str(&content) {
                    Ok(c) => c,
                    Err(e) => {
                        warn!("解析 Subagent YAML 失败 {:?}: {}", path, e);
                        continue;
                    }
                },
                _ => continue,
            };

            debug!("加载 Subagent: {}", config.name);
            subagents.push(config);
        }

        Ok(subagents)
    }

    /// 加载 Claude Code 插件包格式的 Markdown Agents（`agents/*.md`）。
    ///
    /// R-FIX-2026-10-12（实测事故）：用户从市场安装 code-simplifier（纯 agent 插件包：
    /// `agents/code-simplifier.md` + `.claude-plugin/plugin.json`），安装成功、落盘正常，
    /// 但在「已安装」列表完全看不到。根因：`load_subagents` 只扫 `subagents/` 目录的
    /// `.json/.yaml`，从不扫 `agents/*.md`——Claude Code 生态的 agent 类插件包
    /// （以及本地 4 个老包内的 agents/）全部不可见。
    ///
    /// 此处用 `CustomAgent::from_file` 解析 frontmatter（name/description/tools/model），
    /// 归一化为 `SubagentConfig` 进入插件 subagent 列表，与 subagents/*.json 同等可见。
    fn load_markdown_agents(&self, plugin_dir: &Path) -> Vec<SubagentConfig> {
        let agents_dir = plugin_dir.join("agents");
        if !agents_dir.is_dir() {
            return Vec::new();
        }
        crate::subagents::load_agents_from_dir(&agents_dir)
            .into_iter()
            .map(|a| {
                let name = a.name;
                SubagentConfig {
                    subagent_type: SubagentType::Custom(name.clone()),
                    description: a.description,
                    allowed_tools: a.allowed_tools.unwrap_or_default(),
                    disallowed_tools: Vec::new(),
                    model: a.model,
                    max_iterations: None,
                    name,
                }
            })
            .collect()
    }

    /// 加载 MCP 服务器配置
    ///
    /// 按优先级搜索以下路径（先找到的优先）：
    /// 1. `{plugin_dir}/mcp/servers.json`（SinoCode 旧格式，字段 `mcp_servers` 或 `mcpServers`）
    /// 2. `{project_root}/.mcp.json`（Claude Code 标准格式，字段 `mcpServers`）
    /// 3. `{project_root}/.sinocode/mcp.json`（SinoCode 格式，字段 `mcpServers`）
    pub async fn load_mcp_servers(
        &self,
        plugin_dir: &Path,
    ) -> PluginResult<HashMap<String, serde_json::Value>> {
        // 路径 1: plugin_dir/mcp/servers.json
        let servers_path = plugin_dir.join("mcp").join("servers.json");
        if servers_path.exists() {
            let content = read_text_file(&servers_path).await?;
            let servers_file: McpServersFile =
                serde_json::from_str(&content).map_err(|e| PluginError::InvalidConfig {
                    message: format!("解析 mcp/servers.json 失败: {}", e),
                    path: servers_path.clone(),
                })?;
            debug!(
                "从 {:?} 加载 {} 个 MCP 服务器配置",
                servers_path,
                servers_file.mcp_servers.len()
            );
            return Ok(servers_file.mcp_servers);
        }

        // 路径 2: project_root/.mcp.json（Claude Code 标准）
        let claude_mcp_path = self.project_root.join(".mcp.json");
        if claude_mcp_path.exists() {
            let content = read_text_file(&claude_mcp_path).await?;
            let servers_file: McpServersFile =
                serde_json::from_str(&content).map_err(|e| PluginError::InvalidConfig {
                    message: format!("解析 .mcp.json 失败: {}", e),
                    path: claude_mcp_path.clone(),
                })?;
            debug!(
                "从 {:?} (Claude Code 标准格式) 加载 {} 个 MCP 服务器配置",
                claude_mcp_path,
                servers_file.mcp_servers.len()
            );
            return Ok(servers_file.mcp_servers);
        }

        // 路径 3: project_root/.sinocode/mcp.json
        let sinocode_mcp_path = self.project_root.join(".sinocode").join("mcp.json");
        if sinocode_mcp_path.exists() {
            let content = read_text_file(&sinocode_mcp_path).await?;
            let servers_file: McpServersFile =
                serde_json::from_str(&content).map_err(|e| PluginError::InvalidConfig {
                    message: format!("解析 .sinocode/mcp.json 失败: {}", e),
                    path: sinocode_mcp_path.clone(),
                })?;
            debug!(
                "从 {:?} 加载 {} 个 MCP 服务器配置",
                sinocode_mcp_path,
                servers_file.mcp_servers.len()
            );
            return Ok(servers_file.mcp_servers);
        }

        debug!("未找到 MCP 服务器配置文件");
        Ok(HashMap::new())
    }

    /// 加载所有插件（优先 .sinocode/，回退 .claude/）
    ///
    /// 同名资源（规则/技能/Hook/命令/子代理）的胜出者由 [`ResourceSource::rank`] 判定，
    /// 顺序与旧的「先加载者优先」一致；被盖掉的项在这里逐条 `warn!` 报出来源，
    /// 不再静默消失。
    pub async fn load_all(&self) -> PluginResult<ClaudeCodePlugin> {
        self.load_all_with_report().await.map(|(plugin, report)| {
            for line in report.lines(CONFLICT_WARN_LIMIT) {
                warn!("扩展资源同名冲突: {}", line);
            }
            plugin
        })
    }

    /// [`load_all`] 的带报告版本：冲突汇总不再只进日志，
    /// 供 `PluginRuntime` 持有、`plugin list` 展示。
    pub async fn load_all_with_report(&self) -> PluginResult<(ClaudeCodePlugin, ResolutionReport)> {
        self.load_all_resolved().await
    }

    async fn load_all_resolved(&self) -> PluginResult<(ClaudeCodePlugin, ResolutionReport)> {
        let sinocode_plugin = self.load_sinocode_plugins().await?;
        let claude_plugin = self.load_claude_plugins().await?;

        // 标量字段（项目指令 / settings / MCP）仍按「先加载者优先」合并
        let mut result = ClaudeCodePlugin::empty();
        merge_scalars_from(&mut result, &sinocode_plugin);
        merge_scalars_from(&mut result, &claude_plugin);

        // 如果 MCP 服务器配置仍为空，尝试从 .mcp.json（Claude Code 标准位置）加载
        // 这处理 .claude/ 和 .sinocode/ 目录都不存在但 .mcp.json 存在的情况
        if self.trusted && result.mcp_servers.is_empty() {
            let claude_mcp_path = self.project_root.join(".mcp.json");
            if claude_mcp_path.exists() {
                match self
                    .load_mcp_servers(&self.project_root.join(".claude"))
                    .await
                {
                    Ok(servers) => {
                        if !servers.is_empty() {
                            debug!(
                                "从 {:?} 补充加载 {} 个 MCP 服务器配置",
                                claude_mcp_path,
                                servers.len()
                            );
                            result.mcp_servers = servers;
                        }
                    }
                    Err(e) => {
                        debug!("从 .mcp.json 加载 MCP 配置失败: {}", e);
                    }
                }
            }
        }

        // 加载单元序列。收集顺序**照搬**重构前的 push 顺序：rank 相同的两个单元
        // （不同插件包）靠这个顺序定胜负，改动它等于改动生效者。
        // 全局资源与插件包在 MCP 兜底之后加入，保持「兜底拿到的 MCP 配置不被后续
        // 插件包覆盖」这条旧行为。
        let mut units: Vec<ClaudeCodePlugin> = vec![sinocode_plugin, claude_plugin];
        // 项目级 Codex/DSH/Agents 生态技能（.sinocode/.claude 已由上面两个单元覆盖）
        units.extend(self.load_project_ecosystem_skills().await);
        units.extend(self.load_global_hooks().await?);
        units.extend(self.load_global_skills().await?);
        let installed_plugins = self.load_installed_plugins().await?;
        for plugin in &installed_plugins {
            debug!(
                "合并已安装插件包 {:?}: {} 个组件",
                plugin.source.label(),
                plugin.component_count()
            );
            merge_scalars_from(&mut result, plugin);
        }
        units.extend(installed_plugins);

        // 五类列表字段统一交给解析层：按来源优先级去重，并产出冲突清单
        let mut report = ResolutionReport::default();
        let (rules, conflicts) =
            Self::resolve_units(&units, ResourceKind::Rule, |u| &u.rules, |r| r.name.clone());
        result.rules = rules;
        report.extend(conflicts);

        let (skills, conflicts) = Self::resolve_units(
            &units,
            ResourceKind::Skill,
            |u| &u.skills,
            |s| s.metadata.name.clone(),
        );
        result.skills = skills;
        report.extend(conflicts);

        let (hooks, conflicts) =
            Self::resolve_units(&units, ResourceKind::Hook, |u| &u.hooks, hook_dedup_key);
        result.hooks = hooks;
        report.extend(conflicts);

        let (commands, conflicts) = Self::resolve_units(
            &units,
            ResourceKind::Command,
            |u| &u.commands,
            |c| c.name.clone(),
        );
        result.commands = commands;
        report.extend(conflicts);

        let (subagents, conflicts) = Self::resolve_units(
            &units,
            ResourceKind::Subagent,
            |u| &u.subagents,
            |a| a.name.clone(),
        );
        result.subagents = subagents;
        report.extend(conflicts);

        Ok((result, report))
    }

    /// 取出某类资源的全部出现，去重并报告冲突
    fn resolve_units<T: Clone>(
        units: &[ClaudeCodePlugin],
        kind: ResourceKind,
        take: impl Fn(&ClaudeCodePlugin) -> &[T],
        key_of: impl Fn(&T) -> String,
    ) -> (Vec<T>, Vec<crate::resolution::Conflict>) {
        let sourced: Vec<Sourced<T>> = units
            .iter()
            .flat_map(|unit| {
                take(unit).iter().cloned().map(|item| Sourced {
                    source: unit.source.clone(),
                    item,
                })
            })
            .collect();
        resolve_sourced(kind, sourced, key_of)
    }

    /// 加载已安装的完整插件包
    ///
    /// 扫描以下目录中的每个子目录（每个子目录是一个完整插件包，含
    /// `.claude-plugin/plugin.json` 及 commands/agents/skills/hooks 等组件）：
    /// - 用户级：`~/.sinocode/plugins/`、`~/.claude/plugins/`
    /// - 项目级：`<project>/.sinocode/plugins/`、`<project>/.claude/plugins/`
    ///
    /// 项目级同名插件包覆盖用户级。被 disabled 的插件包会被跳过
    /// （disabled 列表来自 `~/.sinocode/disabled_plugins.json`）。
    async fn load_installed_plugins(&self) -> PluginResult<Vec<ClaudeCodePlugin>> {
        let disabled = load_disabled_plugins().await;
        let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut plugins = Vec::new();

        // 项目级优先加载（后续同名覆盖）
        let project_bases: Vec<PathBuf> = if self.trusted {
            vec![
                self.project_root.join(".sinocode").join("plugins"),
                self.project_root.join(".claude").join("plugins"),
            ]
        } else {
            Vec::new()
        };
        let user_bases = if let Some(home) = self.home_dir() {
            vec![
                home.join(".sinocode").join("plugins"),
                home.join(".claude").join("plugins"),
            ]
        } else {
            Vec::new()
        };

        // 项目级优先加载，用户级同名插件包跳过
        for base in project_bases.iter().chain(user_bases.iter()) {
            if !base.exists() {
                continue;
            }
            let mut entries = match tokio::fs::read_dir(base).await {
                Ok(e) => e,
                Err(e) => {
                    warn!("读取插件包目录失败 {:?}: {}", base, e);
                    continue;
                }
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = match path.file_name().and_then(|n| n.to_str()) {
                    Some(n) => n.to_string(),
                    None => continue,
                };
                if disabled.contains(&name) {
                    debug!("跳过已禁用的插件包: {}", name);
                    continue;
                }
                if !seen_names.insert(name.clone()) {
                    debug!("跳过同名插件包（项目级优先）: {}", name);
                    continue;
                }
                // 仅加载含 .claude-plugin/plugin.json 的目录
                if !crate::marketplace::is_plugin_package(&path) {
                    continue;
                }
                match self.load_plugins_from_dir(&path).await {
                    Ok(plugin) => plugins.push(plugin),
                    Err(e) => {
                        warn!("加载插件包 {:?} 失败: {}", path, e);
                    }
                }
            }
        }

        if !plugins.is_empty() {
            debug!("已加载 {} 个完整插件包", plugins.len());
        }
        Ok(plugins)
    }

    /// R-FIX-2026-10-21：列出已安装（且未禁用）插件包的清单。
    ///
    /// 扫描顺序/同名优先/禁用过滤与 [`Self::load_installed_plugins`] 完全一致，
    /// 但只读取各包 `.claude-plugin/plugin.json` 的元数据（name/description/version），
    /// 不加载技能/Hook 等其它内容。没有该文件、或解析失败的插件包只 warn 后跳过。
    ///
    /// 供 GUI 面板按包折叠：顶层条目 = 已安装包（1 条/包），隐藏包内部子组件。
    pub async fn list_installed_package_briefs(&self) -> PluginResult<Vec<PluginPackageBrief>> {
        let disabled = load_disabled_plugins().await;
        let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut briefs: Vec<PluginPackageBrief> = Vec::new();

        let project_bases: Vec<PathBuf> = if self.trusted {
            vec![
                self.project_root.join(".sinocode").join("plugins"),
                self.project_root.join(".claude").join("plugins"),
            ]
        } else {
            Vec::new()
        };
        let user_bases = if let Some(home) = self.home_dir() {
            vec![
                home.join(".sinocode").join("plugins"),
                home.join(".claude").join("plugins"),
            ]
        } else {
            Vec::new()
        };

        for base in project_bases.iter().chain(user_bases.iter()) {
            if !base.exists() {
                continue;
            }
            let mut entries = match tokio::fs::read_dir(base).await {
                Ok(e) => e,
                Err(e) => {
                    warn!("读取插件包目录失败 {:?}: {}", base, e);
                    continue;
                }
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = match path.file_name().and_then(|n| n.to_str()) {
                    Some(n) => n.to_string(),
                    None => continue,
                };
                if disabled.contains(&name) {
                    debug!("跳过已禁用的插件包: {}", name);
                    continue;
                }
                if !seen_names.insert(name.clone()) {
                    debug!("跳过同名插件包（项目级优先）: {}", name);
                    continue;
                }
                if !crate::marketplace::is_plugin_package(&path) {
                    continue;
                }
                // 读取 .claude-plugin/plugin.json 元数据（name/description/version）
                let manifest_path = path.join(".claude-plugin").join("plugin.json");
                let manifest = match read_text_file(&manifest_path).await {
                    Ok(c) => c,
                    Err(e) => {
                        warn!("读取插件包 {:?} 清单失败: {}", manifest_path, e);
                        continue;
                    }
                };
                #[derive(Debug, Clone, serde::Deserialize)]
                struct ManifestMeta {
                    #[serde(default)]
                    name: Option<String>,
                    #[serde(default)]
                    description: Option<String>,
                    #[serde(default)]
                    version: Option<String>,
                }
                let meta: ManifestMeta = match serde_json::from_str(&manifest) {
                    Ok(m) => m,
                    Err(e) => {
                        warn!("解析插件包 {:?} 清单失败: {}", manifest_path, e);
                        continue;
                    }
                };
                let dir_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| name.clone());
                briefs.push(PluginPackageBrief {
                    name: meta.name.unwrap_or(dir_name),
                    description: meta.description.unwrap_or_default(),
                    version: meta.version.unwrap_or_else(|| "1.0.0".to_string()),
                });
            }
        }

        if !briefs.is_empty() {
            debug!("已列 {} 个已安装插件包", briefs.len());
        }
        Ok(briefs)
    }

    /// 枚举所有已安装（且未禁用）插件包声明的 MCP 服务器。
    ///
    /// 扫描顺序/同名优先/禁用过滤与 [`Self::load_installed_plugins`] 完全一致，
    /// 但只读取各包的 `mcp/servers.json`，不加载技能/Hook 等其它内容。
    /// 没有该文件或解析失败的插件包只 warn 后跳过。
    pub async fn load_plugin_mcp_declarations(&self) -> PluginResult<Vec<PluginMcpDeclaration>> {
        let disabled = load_disabled_plugins().await;
        let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut declarations = Vec::new();

        let project_bases: Vec<PathBuf> = if self.trusted {
            vec![
                self.project_root.join(".sinocode").join("plugins"),
                self.project_root.join(".claude").join("plugins"),
            ]
        } else {
            Vec::new()
        };
        let user_bases = if let Some(home) = self.home_dir() {
            vec![
                home.join(".sinocode").join("plugins"),
                home.join(".claude").join("plugins"),
            ]
        } else {
            Vec::new()
        };

        for base in project_bases.iter().chain(user_bases.iter()) {
            if !base.exists() {
                continue;
            }
            let mut entries = match tokio::fs::read_dir(base).await {
                Ok(e) => e,
                Err(e) => {
                    warn!("读取插件包目录失败 {:?}: {}", base, e);
                    continue;
                }
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = match path.file_name().and_then(|n| n.to_str()) {
                    Some(n) => n.to_string(),
                    None => continue,
                };
                if disabled.contains(&name) {
                    debug!("插件 MCP 调和：跳过已禁用的插件包 {}", name);
                    continue;
                }
                if !seen_names.insert(name.clone()) {
                    continue;
                }
                if !crate::marketplace::is_plugin_package(&path) {
                    continue;
                }
                let servers_path = path.join("mcp").join("servers.json");
                if !servers_path.exists() {
                    continue;
                }
                let content = match read_text_file(&servers_path).await {
                    Ok(c) => c,
                    Err(e) => {
                        warn!("读取插件 mcp/servers.json 失败 {:?}: {}", servers_path, e);
                        continue;
                    }
                };
                let file: McpServersFile = match serde_json::from_str(&content) {
                    Ok(f) => f,
                    Err(e) => {
                        warn!("解析插件 mcp/servers.json 失败 {:?}: {}", servers_path, e);
                        continue;
                    }
                };
                let mut servers = HashMap::new();
                for (srv_name, raw) in &file.mcp_servers {
                    match parse_plugin_mcp_transport(srv_name, raw) {
                        Ok(transport) => {
                            servers.insert(srv_name.clone(), transport);
                        }
                        Err(e) => warn!("跳过插件 {} 的无效 MCP 服务器 {}: {}", name, srv_name, e),
                    }
                }
                if !servers.is_empty() {
                    debug!(
                        "插件包 {} 声明 {} 个 MCP 服务器（on_demand={}）",
                        name,
                        servers.len(),
                        file.on_demand
                    );
                    declarations.push(PluginMcpDeclaration {
                        pkg: name,
                        on_demand: file.on_demand,
                        servers,
                    });
                }
            }
        }
        Ok(declarations)
    }

    /// 加载全局 Skills（~/.sinocode/skills/ 和 ~/.claude/skills/）
    ///
    /// 全局 Skills 对所有项目生效，项目级同名 Skills 会覆盖全局 Skills。
    ///
    /// 返回「每个点目录一个加载单元」而不是扁平的 `Vec<Skill>`：同名判定已收口到
    /// 解析层，而解析需要知道每个 Skill 来自 `.sinocode` 还是 `.claude`（前者优先）。
    /// 这里不再自己做 `seen_names` 去重——那份去重会把「谁盖掉了谁」直接吞掉。
    async fn load_global_skills(&self) -> PluginResult<Vec<ClaudeCodePlugin>> {
        let home_dir = match self.home_dir() {
            Some(dir) => dir,
            None => {
                debug!("无法获取用户主目录，跳过全局 Skills 加载");
                return Ok(Vec::new());
            }
        };

        let mut units = Vec::new();

        // 按生态优先级迭代全部技能根目录（.sinocode → .claude → .codex → .dsh → .agents）。
        // 同名去重交给解析层（rank），这里只把每个生态的技能收进带来源的单元。
        for dot in DotDir::ALL {
            let global_skills_dir = home_dir.join(dot.as_str()).join("skills");
            if !global_skills_dir.exists() {
                continue;
            }
            let skills = self.load_skills_from_root(&global_skills_dir, dot).await;
            if !skills.is_empty() {
                debug!("已加载 {} 个全局 Skills（{}）", skills.len(), dot.as_str());
                units.push(ClaudeCodePlugin {
                    skills,
                    source: ResourceSource::User(dot),
                    ..ClaudeCodePlugin::empty()
                });
            }
        }

        Ok(units)
    }

    /// 扫描一个技能根目录，收集目录式 `<name>/SKILL.md` 与（DSH/Agents 生态的）
    /// 扁平 `<name>.md` 两种布局。只做一层发现——DSH 明确拒绝递归嵌套发现。
    ///
    /// `dot` 决定是否接受扁平 .md（仅 Dsh/Agents）以及是否跳过系统目录 `.system`
    /// （DSH 用户级 `.dsh/skills` 约定）。
    async fn load_skills_from_root(&self, skills_dir: &Path, dot: DotDir) -> Vec<Skill> {
        let mut skills = Vec::new();
        let mut entries = match tokio::fs::read_dir(skills_dir).await {
            Ok(entries) => entries,
            Err(e) => {
                warn!("读取 Skills 目录失败 {:?}: {}", skills_dir, e);
                return skills;
            }
        };
        let flat_ok = matches!(dot, DotDir::Dsh | DotDir::Agents | DotDir::Pi);
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let fname = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            if path.is_dir() {
                // DSH：用户级 .dsh/skills 跳过系统自带的 .system
                if dot == DotDir::Dsh && fname == ".system" {
                    continue;
                }
                if let Some(skill) = self.load_single_skill(&path).await {
                    skills.push(skill);
                }
            } else if flat_ok && path.extension().and_then(|e| e.to_str()) == Some("md") {
                if let Some(skill) = self.load_flat_skill(&path).await {
                    skills.push(skill);
                }
            }
        }
        skills
    }

    /// 加载 DSH 扁平技能 `<name>.md`（frontmatter 同 SKILL.md 解析）。
    ///
    /// 名称优先取 frontmatter 的 `name`，缺失时回退文件 stem；`file_path` 指向
    /// 该 .md 本身，按需加载（`SkillContent::load`）直接读它。
    async fn load_flat_skill(&self, md_path: &Path) -> Option<Skill> {
        let content = read_text_file(md_path).await.ok()?;
        let stem = md_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let metadata = self.parse_skill_metadata(&stem, &content, md_path.to_path_buf());
        match crate::skills::validate_metadata(&metadata) {
            Err(reason) => {
                warn!("扁平 Skill {:?} 校验失败，已跳过: {}", md_path, reason);
                return None;
            }
            Ok(warnings) => {
                for w in warnings {
                    warn!("扁平 Skill {:?}: {}", md_path, w);
                }
            }
        }
        Some(Skill {
            metadata,
            content: String::new(),
            supporting_files: Vec::new(),
            scripts: Vec::new(),
        })
    }

    /// 加载项目级 Codex / DSH / Agents 生态技能（`.codex/skills`、`.dsh/skills`、
    /// `.agents/skills`）。`.sinocode`/`.claude` 的项目技能已由 `load_plugins_from_dir`
    /// 覆盖，这里只补三生态新目录；未信任工作区时整体跳过。
    async fn load_project_ecosystem_skills(&self) -> Vec<ClaudeCodePlugin> {
        if !self.trusted {
            return Vec::new();
        }
        let mut units = Vec::new();
        for dot in [DotDir::Codex, DotDir::Dsh, DotDir::Agents, DotDir::Pi] {
            let skills_dir = self.project_root.join(dot.as_str()).join("skills");
            if !skills_dir.exists() {
                continue;
            }
            let skills = self.load_skills_from_root(&skills_dir, dot).await;
            if !skills.is_empty() {
                debug!("已加载 {} 个项目 Skills（{}）", skills.len(), dot.as_str());
                units.push(ClaudeCodePlugin {
                    skills,
                    source: ResourceSource::Project(dot),
                    ..ClaudeCodePlugin::empty()
                });
            }
        }
        units
    }

    /// 加载全局 Hooks（~/.sinocode/hooks/hooks.json）
    ///
    /// 全局 Hooks 对所有项目生效，项目级同名 Hooks 会覆盖全局 Hooks。
    /// 同 [`Self::load_global_skills`]，返回带来源的加载单元，去重交给解析层。
    async fn load_global_hooks(&self) -> PluginResult<Vec<ClaudeCodePlugin>> {
        let home_dir = match self.home_dir() {
            Some(dir) => dir,
            None => {
                debug!("无法获取用户主目录，跳过全局 Hooks 加载");
                return Ok(Vec::new());
            }
        };

        let global_hooks_path = home_dir.join(".sinocode").join("hooks").join("hooks.json");
        if !global_hooks_path.exists() {
            debug!("全局 Hooks 文件不存在: {:?}", global_hooks_path);
            return Ok(Vec::new());
        }

        debug!("加载全局 Hooks: {:?}", global_hooks_path);
        let content = read_text_file(&global_hooks_path).await?;
        let hooks_file: HooksFile =
            serde_json::from_str(&content).map_err(|e| PluginError::HookParseFailed {
                reason: format!("解析全局 hooks.json 失败: {}", e),
            })?;

        let mut hooks = Vec::new();
        match hooks_file.hooks {
            HooksField::Flat(entries) => {
                for entry in entries {
                    match self.parse_hook_entry(entry) {
                        Ok(hook) => hooks.push(hook),
                        Err(e) => {
                            warn!("跳过无效全局 Hook: {}", e);
                        }
                    }
                }
            }
            HooksField::Nested(events) => {
                for (event_name, value) in events {
                    hooks.extend(self.parse_nested_hooks(
                        &event_name,
                        value,
                        Some(&home_dir.join(".sinocode")),
                    ));
                }
            }
        }

        debug!("加载 {} 个全局 Hooks", hooks.len());
        if hooks.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![ClaudeCodePlugin {
            hooks,
            source: ResourceSource::User(DotDir::Sinocode),
            ..ClaudeCodePlugin::empty()
        }])
    }
}

// =============================================================================
// 插件启用/禁用状态持久化
// =============================================================================

/// disabled_plugins.json 的默认路径：~/.sinocode/disabled_plugins.json
fn disabled_plugins_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".sinocode").join("disabled_plugins.json"))
}

/// 加载被禁用的插件名列表
///
/// 文件格式：`{"disabled": ["plugin-a", "plugin-b"]}`
/// 文件不存在时返回空 Vec（视为全部启用）。
pub async fn load_disabled_plugins() -> Vec<String> {
    let path = match disabled_plugins_path() {
        Some(p) => p,
        None => return Vec::new(),
    };
    match read_text_file(&path).await {
        Ok(content) => {
            #[derive(serde::Deserialize)]
            struct DisabledFile {
                #[serde(default)]
                disabled: Vec<String>,
            }
            serde_json::from_str::<DisabledFile>(&content)
                .map(|f| f.disabled)
                .unwrap_or_else(|e| {
                    warn!("解析 disabled_plugins.json 失败: {}", e);
                    Vec::new()
                })
        }
        Err(_) => Vec::new(),
    }
}

/// 保存被禁用的插件名列表
pub async fn save_disabled_plugins(disabled: &[String]) -> PluginResult<()> {
    let path = disabled_plugins_path()
        .ok_or_else(|| PluginError::Other("无法获取用户主目录".to_string()))?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let json = serde_json::json!({ "disabled": disabled });
    let content = serde_json::to_string_pretty(&json)?;
    // R9-F3: 使用原子写入（tmp + rename），防止崩溃导致禁用列表损坏
    sinocode_tools::atomic_write_file(&path, content.as_bytes())
        .await
        .map_err(|e| PluginError::Other(format!("原子写入 disabled_plugins.json 失败: {}", e)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// 创建临时测试目录结构
    async fn create_test_dir(structure: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        match structure {
            "claude" => {
                // .claude/ 目录结构
                let claude_dir = root.join(".claude");
                fs::create_dir_all(claude_dir.join("rules")).unwrap();
                fs::create_dir_all(claude_dir.join("skills").join("review")).unwrap();
                fs::create_dir_all(claude_dir.join("hooks")).unwrap();
                fs::create_dir_all(claude_dir.join("commands")).unwrap();
                fs::create_dir_all(claude_dir.join("mcp")).unwrap();

                // CLAUDE.md
                fs::write(
                    root.join("CLAUDE.md"),
                    "# Claude Instructions\nUse Rust best practices.",
                )
                .unwrap();

                // settings.json
                fs::write(
                    claude_dir.join("settings.json"),
                    r#"{"model": "claude-3", "temperature": 0.7, "max_tokens": 4096}"#,
                )
                .unwrap();

                // rules/rust-style.md
                fs::write(
                    claude_dir.join("rules").join("rust-style.md"),
                    "# Rust Style\nFollow standard Rust conventions.",
                )
                .unwrap();

                // skills/review/SKILL.md
                fs::write(
                    claude_dir.join("skills").join("review").join("SKILL.md"),
                    "---\nname: review\ndescription: Code review skill\nversion: 1.0.0\ndisable_model_invocation: false\ntags: [review]\nauthor: test\n---\n# Review Skill\nReview code for quality.",
                ).unwrap();

                // hooks/hooks.json
                fs::write(
                    claude_dir.join("hooks").join("hooks.json"),
                    r#"{"hooks": [{"event": "PreToolUse", "command": "echo 'before tool'", "matcher": "Edit", "status_message": "Running pre-tool hook"}]}"#,
                ).unwrap();

                // commands/commit.md
                fs::write(
                    claude_dir.join("commands").join("commit.md"),
                    "# Commit Command\nGenerate a commit message.",
                )
                .unwrap();

                // mcp/servers.json
                fs::write(
                    claude_dir.join("mcp").join("servers.json"),
                    r#"{"mcp_servers": {"github": {"type": "stdio", "command": "github-mcp-server"}}}"#,
                ).unwrap();
            }
            "sinocode" => {
                // .sinocode/ 目录结构
                let sinocode_dir = root.join(".sinocode");
                fs::create_dir_all(sinocode_dir.join("rules")).unwrap();
                fs::create_dir_all(sinocode_dir.join("skills").join("deploy")).unwrap();
                fs::create_dir_all(sinocode_dir.join("hooks")).unwrap();
                fs::create_dir_all(sinocode_dir.join("commands")).unwrap();
                fs::create_dir_all(sinocode_dir.join("mcp")).unwrap();

                // SINOCODE.md
                fs::write(
                    root.join("SINOCODE.md"),
                    "# SinoCode Instructions\n中文优先。",
                )
                .unwrap();

                // settings.json
                fs::write(
                    sinocode_dir.join("settings.json"),
                    r#"{"model": "sinocode-v1", "temperature": 0.5}"#,
                )
                .unwrap();

                // rules/chinese-style.md
                fs::write(
                    sinocode_dir.join("rules").join("chinese-style.md"),
                    "# 中文风格\n注释使用中文。",
                )
                .unwrap();

                // skills/deploy/SKILL.md
                fs::write(
                    sinocode_dir.join("skills").join("deploy").join("SKILL.md"),
                    "---\nname: deploy\ndescription: Deploy skill\nversion: 1.0.0\ndisable_model_invocation: true\ntags: [deploy]\n---\n# Deploy Skill\nDeploy the project.",
                ).unwrap();

                // hooks/hooks.json
                fs::write(
                    sinocode_dir.join("hooks").join("hooks.json"),
                    r#"{"hooks": [{"event": "SessionStart", "command": "echo 'session start'"}]}"#,
                )
                .unwrap();

                // commands/build.md
                fs::write(
                    sinocode_dir.join("commands").join("build.md"),
                    "# Build Command\nBuild the project.",
                )
                .unwrap();

                // mcp/servers.json
                fs::write(
                    sinocode_dir.join("mcp").join("servers.json"),
                    r#"{"mcp_servers": {"database": {"type": "stdio", "command": "db-mcp-server"}}}"#,
                ).unwrap();
            }
            "both" => {
                // 同时存在 .claude/ 和 .sinocode/
                let claude_dir = root.join(".claude");
                let sinocode_dir = root.join(".sinocode");
                fs::create_dir_all(claude_dir.join("rules")).unwrap();
                fs::create_dir_all(claude_dir.join("hooks")).unwrap();
                fs::create_dir_all(sinocode_dir.join("rules")).unwrap();
                fs::create_dir_all(sinocode_dir.join("hooks")).unwrap();

                // CLAUDE.md 和 SINOCODE.md 同时存在
                fs::write(root.join("CLAUDE.md"), "Claude instructions").unwrap();
                fs::write(root.join("SINOCODE.md"), "SinoCode instructions").unwrap();

                // .claude/rules/style.md
                fs::write(
                    claude_dir.join("rules").join("style.md"),
                    "Claude style rule",
                )
                .unwrap();

                // .sinocode/rules/chinese.md
                fs::write(
                    sinocode_dir.join("rules").join("chinese.md"),
                    "SinoCode 中文规则",
                )
                .unwrap();

                // .claude/hooks/hooks.json
                fs::write(
                    claude_dir.join("hooks").join("hooks.json"),
                    r#"{"hooks": [{"event": "PreToolUse", "command": "echo claude-hook"}]}"#,
                )
                .unwrap();

                // .sinocode/hooks/hooks.json
                fs::write(
                    sinocode_dir.join("hooks").join("hooks.json"),
                    r#"{"hooks": [{"event": "SessionStart", "command": "echo sinocode-hook"}]}"#,
                )
                .unwrap();
            }
            "empty" => {
                // 空目录，无任何插件文件
            }
            _ => {}
        }

        dir
    }

    #[tokio::test]
    async fn test_load_claude_plugins() {
        let dir = create_test_dir("claude").await;
        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let plugin = layer.load_claude_plugins().await.unwrap();

        // 验证项目指令
        assert!(plugin.project_instructions.is_some());
        assert!(plugin
            .project_instructions
            .unwrap()
            .contains("Claude Instructions"));

        // 验证设置
        assert!(plugin.settings.is_some());
        let settings = plugin.settings.unwrap();
        assert_eq!(settings.model, Some("claude-3".to_string()));
        assert_eq!(settings.temperature, Some(0.7));
        assert_eq!(settings.max_tokens, Some(4096));

        // 验证规则
        assert_eq!(plugin.rules.len(), 1);
        assert_eq!(plugin.rules[0].name, "rust-style");

        // 验证 Skills
        assert_eq!(plugin.skills.len(), 1);
        assert_eq!(plugin.skills[0].metadata.name, "review");
        assert_eq!(plugin.skills[0].metadata.tags, vec!["review"]);

        // 验证 Hooks
        assert_eq!(plugin.hooks.len(), 1);
        assert!(matches!(plugin.hooks[0].event, HookEvent::PreToolUse));

        // 验证命令
        assert_eq!(plugin.commands.len(), 1);
        assert_eq!(plugin.commands[0].name, "commit");

        // 验证 MCP 服务器
        assert_eq!(plugin.mcp_servers.len(), 1);
        assert!(plugin.mcp_servers.contains_key("github"));
    }

    #[tokio::test]
    async fn test_load_sinocode_plugins() {
        let dir = create_test_dir("sinocode").await;
        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let plugin = layer.load_sinocode_plugins().await.unwrap();

        // 验证项目指令
        assert!(plugin.project_instructions.is_some());
        assert!(plugin
            .project_instructions
            .unwrap()
            .contains("SinoCode Instructions"));

        // 验证设置
        assert!(plugin.settings.is_some());
        let settings = plugin.settings.unwrap();
        assert_eq!(settings.model, Some("sinocode-v1".to_string()));

        // 验证规则
        assert_eq!(plugin.rules.len(), 1);
        assert_eq!(plugin.rules[0].name, "chinese-style");

        // 验证 Skills
        assert_eq!(plugin.skills.len(), 1);
        assert_eq!(plugin.skills[0].metadata.name, "deploy");
        assert!(plugin.skills[0].metadata.disable_model_invocation);

        // 验证 MCP 服务器
        assert_eq!(plugin.mcp_servers.len(), 1);
        assert!(plugin.mcp_servers.contains_key("database"));
    }

    #[tokio::test]
    async fn test_load_all_with_both_dirs() {
        let dir = create_test_dir("both").await;
        let home = tempfile::tempdir().unwrap();
        let layer =
            PluginCompatLayer::with_home(dir.path().to_path_buf(), home.path().to_path_buf());
        let plugin = layer.load_all().await.unwrap();

        // SINOCODE.md 优先于 CLAUDE.md
        assert!(plugin.project_instructions.is_some());
        assert!(plugin
            .project_instructions
            .unwrap()
            .contains("SinoCode instructions"));

        // 规则应合并两个目录的
        assert_eq!(plugin.rules.len(), 2);

        // Hooks 应合并
        assert_eq!(plugin.hooks.len(), 2);
    }

    /// 三生态（Codex/DSH/Agents）项目级技能目录都应被发现。
    #[tokio::test]
    async fn test_multi_ecosystem_project_skills_discovered() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (dot, name) in [
            (".codex", "codex-skill"),
            (".dsh", "dsh-skill"),
            (".agents", "agents-skill"),
        ] {
            let skill_dir = root.join(dot).join("skills").join(name);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(
                skill_dir.join("SKILL.md"),
                format!(
                    "---\nname: {name}\ndescription: {dot} ecosystem skill\n---\n# {name}\nBody.\n"
                ),
            )
            .unwrap();
        }
        let layer = PluginCompatLayer::with_home(root.to_path_buf(), home.path().to_path_buf());
        let plugin = layer.load_all().await.unwrap();
        let names: Vec<&str> = plugin
            .skills
            .iter()
            .map(|s| s.metadata.name.as_str())
            .collect();
        assert!(
            names.contains(&"codex-skill"),
            "应发现 .codex 技能: {names:?}"
        );
        assert!(names.contains(&"dsh-skill"), "应发现 .dsh 技能: {names:?}");
        assert!(
            names.contains(&"agents-skill"),
            "应发现 .agents 技能: {names:?}"
        );
    }

    /// DSH 扁平 `<name>.md` 技能（非目录式）应被加载，名称取 frontmatter。
    #[tokio::test]
    async fn test_dsh_flat_md_skill_discovered() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let skills = dir.path().join(".dsh").join("skills");
        fs::create_dir_all(&skills).unwrap();
        fs::write(
            skills.join("flat-skill.md"),
            "---\nname: flat-skill\ndescription: A flat DSH skill\nwhenToUse: testing\n---\n# Flat\nBody.\n",
        )
        .unwrap();
        let layer =
            PluginCompatLayer::with_home(dir.path().to_path_buf(), home.path().to_path_buf());
        let plugin = layer.load_all().await.unwrap();
        let skill = plugin
            .skills
            .iter()
            .find(|s| s.metadata.name == "flat-skill")
            .expect("扁平 .md 技能应被加载");
        assert_eq!(skill.metadata.description, "A flat DSH skill");
        // file_path 指向 .md 本身，按需加载可直接读
        assert!(skill.metadata.file_path.ends_with("flat-skill.md"));
    }

    /// DSH 用户级 `.dsh/skills/.system` 系统目录应被跳过。
    #[tokio::test]
    async fn test_dsh_user_system_dir_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let system = home.path().join(".dsh").join("skills").join(".system");
        fs::create_dir_all(&system).unwrap();
        fs::write(
            system.join("SKILL.md"),
            "---\nname: system-skill\ndescription: system owned\n---\n# System\n",
        )
        .unwrap();
        let layer =
            PluginCompatLayer::with_home(dir.path().to_path_buf(), home.path().to_path_buf());
        let plugin = layer.load_all().await.unwrap();
        assert!(
            !plugin
                .skills
                .iter()
                .any(|s| s.metadata.name == "system-skill"),
            ".system 目录不应被加载"
        );
    }

    /// Pi（earendil-works/pi）`.pi/skills/<name>.md` 扁平技能应被加载。
    #[tokio::test]
    async fn test_pi_flat_md_skill_discovered() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let skills = dir.path().join(".pi").join("skills");
        fs::create_dir_all(&skills).unwrap();
        fs::write(
            skills.join("github-work.md"),
            "---\nname: github-work\ndescription: Work on GitHub issues and PRs.\n---\n# GitHub work\nBody.\n",
        )
        .unwrap();
        let layer =
            PluginCompatLayer::with_home(dir.path().to_path_buf(), home.path().to_path_buf());
        let plugin = layer.load_all().await.unwrap();
        let skill = plugin
            .skills
            .iter()
            .find(|s| s.metadata.name == "github-work")
            .expect("Pi 扁平 .md 技能应被加载");
        assert_eq!(skill.metadata.description, "Work on GitHub issues and PRs.");
        assert!(skill.metadata.file_path.ends_with("github-work.md"));
    }

    #[tokio::test]
    async fn test_load_empty_dir() {
        let dir = create_test_dir("empty").await;
        let home = tempfile::tempdir().unwrap();
        let layer =
            PluginCompatLayer::with_home(dir.path().to_path_buf(), home.path().to_path_buf());
        let plugin = layer.load_all().await.unwrap();

        assert!(plugin.project_instructions.is_none());
        assert!(plugin.settings.is_none());
        assert!(plugin.rules.is_empty());
        assert!(plugin.skills.is_empty());
        assert!(plugin.hooks.is_empty());
        assert!(plugin.commands.is_empty());
        assert!(plugin.subagents.is_empty());
        assert!(plugin.mcp_servers.is_empty());
    }

    #[tokio::test]
    async fn test_project_instructions_priority() {
        let dir = create_test_dir("both").await;
        let layer = PluginCompatLayer::new(dir.path().to_path_buf());

        let instructions = layer.load_project_instructions().await;
        assert!(instructions.is_some());
        // SINOCODE.md 应优先于 CLAUDE.md
        assert!(instructions.unwrap().contains("SinoCode instructions"));
    }

    #[tokio::test]
    async fn test_claude_md_fallback() {
        let dir = create_test_dir("claude").await;
        let layer = PluginCompatLayer::new(dir.path().to_path_buf());

        let instructions = layer.load_project_instructions().await;
        assert!(instructions.is_some());
        // 只有 CLAUDE.md 时应回退到它
        assert!(instructions.unwrap().contains("Claude Instructions"));
    }

    /// GBK 编码的 `SINOCODE.md` 不能导致项目指令被静默丢弃。
    ///
    /// 中文 Windows 编辑器常把带中文的指令文件存成 GBK；旧实现用
    /// `read_to_string` 读取，解码失败后只 warn 并回退到 CLAUDE.md / None，
    /// 用户写下的项目指令就静默不生效。
    #[tokio::test]
    async fn test_gbk_project_instructions_are_decoded_not_dropped() {
        let dir = tempfile::tempdir().unwrap();
        // "# 中文指令" 的 GBK 字节
        let gbk: Vec<u8> = vec![0x23, 0x20, 0xD6, 0xD0, 0xCE, 0xC4, 0xD6, 0xB8, 0xC1, 0xEE];
        fs::write(dir.path().join("SINOCODE.md"), &gbk).unwrap();

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let instructions = layer.load_project_instructions().await;

        assert_eq!(instructions.as_deref(), Some("# 中文指令"));
    }

    /// GBK 编码的 `settings.json` 同样不能被 `read_to_string` 拦下。
    #[tokio::test]
    async fn test_gbk_settings_json_is_decoded() {
        let dir = tempfile::tempdir().unwrap();
        let sinocode_dir = dir.path().join(".sinocode");
        fs::create_dir_all(&sinocode_dir).unwrap();
        // `{"model":"中文模型"}` 的 GBK 字节
        let mut gbk: Vec<u8> = br#"{"model":""#.to_vec();
        gbk.extend_from_slice(&[0xD6, 0xD0, 0xCE, 0xC4, 0xC4, 0xA3, 0xD0, 0xCD]);
        gbk.extend_from_slice(br#""}"#);
        fs::write(sinocode_dir.join("settings.json"), &gbk).unwrap();

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let settings = layer.load_settings(&sinocode_dir).await.unwrap();

        assert_eq!(settings.and_then(|s| s.model).as_deref(), Some("中文模型"));
    }

    #[test]
    fn test_extract_yaml_front_matter() {
        let layer = PluginCompatLayer::new(PathBuf::from("/tmp"));

        let content = "---\nname: test\ndescription: Test skill\n---\n# Content\nBody text";
        let fm = layer.extract_yaml_front_matter(content);
        assert!(fm.is_some());
        assert!(fm.unwrap().contains("name: test"));

        let no_fm = "# No front matter\nJust content";
        assert!(layer.extract_yaml_front_matter(no_fm).is_none());
    }

    fn test_hook_entry(event: &str, command: Option<&str>) -> HookEntry {
        HookEntry {
            event: event.to_string(),
            name: None,
            hook_type: None,
            command: command.map(str::to_string),
            script: None,
            prompt: None,
            agent_config: None,
            matcher: None,
            status_message: None,
            if_cond: None,
            enabled: true,
            timeout: None,
            async_run: false,
            mode: None,
        }
    }

    #[test]
    fn test_parse_hook_entry() {
        let layer = PluginCompatLayer::new(PathBuf::from("/tmp"));

        // 有效的 Command Hook
        let mut entry = test_hook_entry("PreToolUse", Some("echo test"));
        entry.matcher = Some("Edit".to_string());
        entry.status_message = Some("Running".to_string());
        let hook = layer.parse_hook_entry(entry).unwrap();
        assert!(matches!(hook.event, HookEvent::PreToolUse));
        assert!(matches!(hook.hook_type, HookType::Command));

        // 有效的 Script Hook（映射为 Command 类型）
        let mut entry = test_hook_entry("PostToolUse", None);
        entry.script = Some("./hook.sh".to_string());
        let hook = layer.parse_hook_entry(entry).unwrap();
        assert!(matches!(hook.event, HookEvent::PostToolUse));
        assert!(matches!(hook.hook_type, HookType::Command));

        // 无效：未知事件
        assert!(layer
            .parse_hook_entry(test_hook_entry("UnknownEvent", Some("echo")))
            .is_err());

        // 无效：缺少 command 和 script
        assert!(layer
            .parse_hook_entry(test_hook_entry("PreToolUse", None))
            .is_err());
    }

    /// GUI「设置→Hooks」保存的是完整 Hook 序列化（含 enabled/hook_type/prompt）。
    /// 解析层曾没有这些字段、硬编码 enabled: true，导致关掉的开关照旧执行、
    /// prompt 类型条目被当成「缺少 command 或 script」丢弃。
    #[test]
    fn flat_entry_keeps_gui_fields_and_prompt_type() {
        let layer = PluginCompatLayer::new(PathBuf::from("/tmp"));

        let disabled: HookEntry = serde_json::from_str(
            r#"{"event":"PostToolUse","name":"off","hook_type":"command",
                "command":"echo hi","enabled":false}"#,
        )
        .unwrap();
        let hook = layer.parse_hook_entry(disabled).unwrap();
        assert!(!hook.enabled, "enabled:false 必须在解析后保留");
        assert_eq!(hook.name, "off");

        // 旧格式缺省 enabled 仍为启用
        let legacy: HookEntry =
            serde_json::from_str(r#"{"event":"Stop","command":"echo done"}"#).unwrap();
        assert!(layer.parse_hook_entry(legacy).unwrap().enabled);

        let prompt: HookEntry = serde_json::from_str(
            r#"{"event":"PreToolUse","hook_type":"prompt",
                "prompt":"命令含 rm -rf 时拒绝","enabled":true}"#,
        )
        .unwrap();
        let hook = layer.parse_hook_entry(prompt).unwrap();
        assert!(matches!(hook.hook_type, HookType::Prompt));
        assert_eq!(hook.prompt.as_deref(), Some("命令含 rm -rf 时拒绝"));

        // prompt 类型但没写 prompt 内容 → 拒绝解析，不能静默登记一个空 Hook
        let empty_prompt: HookEntry =
            serde_json::from_str(r#"{"event":"PreToolUse","hook_type":"prompt"}"#).unwrap();
        assert!(layer.parse_hook_entry(empty_prompt).is_err());
    }

    /// 兼容层事件名解析必须委托唯一权威源：此前这里另有一张硬编码表，
    /// 新增变体时两处各自漂移（曾漏 5 个事件）。两个解析入口都要覆盖。
    #[test]
    fn compat_hook_event_names_delegate_to_single_authority() {
        let layer = PluginCompatLayer::new(PathBuf::from("/tmp"));
        for (name, expected) in [
            ("ProviderRequest", HookEvent::ProviderRequest),
            ("ProviderResponse", HookEvent::ProviderResponse),
            ("PostToolUseFailure", HookEvent::PostToolUseFailure),
            ("PostCompact", HookEvent::PostCompact),
            ("PermissionRequest", HookEvent::PermissionRequest),
            ("PermissionDenied", HookEvent::PermissionDenied),
            ("PrepareNextTurn", HookEvent::PrepareNextTurn),
            ("SessionEnd", HookEvent::SessionStop),
        ] {
            assert_eq!(
                layer.parse_event_name(name),
                Some(expected.clone()),
                "{name} 的兼容层解析结果应与 HookManager 一致"
            );
            let entry = test_hook_entry(name, Some("echo ok"));
            assert!(
                layer.parse_hook_entry(entry).is_ok(),
                "{name} 应能被 parse_hook_entry 接受"
            );
        }
    }

    #[test]
    fn test_claude_code_plugin_merge() {
        let mut base = ClaudeCodePlugin {
            project_instructions: Some("SinoCode instructions".to_string()),
            settings: Some(ClaudeCodeSettings {
                model: Some("sinocode-v1".to_string()),
                temperature: Some(0.5),
                max_tokens: None,
            }),
            rules: vec![RuleFile {
                name: "chinese".to_string(),
                content: "中文规则".to_string(),
                path: PathBuf::from(".sinocode/rules/chinese.md"),
            }],
            skills: Vec::new(),
            hooks: Vec::new(),
            commands: Vec::new(),
            subagents: Vec::new(),
            mcp_servers: {
                let mut m = HashMap::new();
                m.insert("database".to_string(), serde_json::json!({"type": "stdio"}));
                m
            },
            source: ResourceSource::Unknown,
        };

        let other = ClaudeCodePlugin {
            project_instructions: Some("Claude instructions".to_string()),
            settings: Some(ClaudeCodeSettings {
                model: Some("claude-3".to_string()),
                temperature: Some(0.7),
                max_tokens: Some(4096),
            }),
            rules: vec![RuleFile {
                name: "style".to_string(),
                content: "Style rule".to_string(),
                path: PathBuf::from(".claude/rules/style.md"),
            }],
            skills: Vec::new(),
            hooks: Vec::new(),
            commands: Vec::new(),
            subagents: Vec::new(),
            mcp_servers: {
                let mut m = HashMap::new();
                m.insert("github".to_string(), serde_json::json!({"type": "stdio"}));
                m
            },
            source: ResourceSource::Unknown,
        };

        base.merge(other);

        // base 优先
        assert_eq!(
            base.project_instructions,
            Some("SinoCode instructions".to_string())
        );
        assert_eq!(
            base.settings.as_ref().unwrap().model,
            Some("sinocode-v1".to_string())
        );
        // 规则合并
        assert_eq!(base.rules.len(), 2);
        // MCP 合并，base 优先
        assert!(base.mcp_servers.contains_key("database"));
        assert!(base.mcp_servers.contains_key("github"));
    }

    #[tokio::test]
    async fn test_mcp_config_camel_case_field() {
        // 测试 mcpServers (camelCase, Claude Code 标准) 字段名兼容
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join(".claude");
        fs::create_dir_all(claude_dir.join("mcp")).unwrap();
        fs::write(
            claude_dir.join("mcp").join("servers.json"),
            r#"{"mcpServers": {"github": {"type": "stdio", "command": "github-mcp-server"}}}"#,
        )
        .unwrap();

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let plugin = layer.load_claude_plugins().await.unwrap();
        assert_eq!(plugin.mcp_servers.len(), 1);
        assert!(plugin.mcp_servers.contains_key("github"));
    }

    #[tokio::test]
    async fn test_mcp_config_dot_mcp_json_at_root() {
        // 测试 .mcp.json (Claude Code 标准位置) 被正确加载
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers": {"filesystem": {"type": "stdio", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem"]}}}"#,
        )
        .unwrap();

        let home = tempfile::tempdir().unwrap();
        let layer =
            PluginCompatLayer::with_home(dir.path().to_path_buf(), home.path().to_path_buf());
        let plugin = layer.load_all().await.unwrap();
        assert_eq!(plugin.mcp_servers.len(), 1);
        assert!(plugin.mcp_servers.contains_key("filesystem"));
    }

    #[tokio::test]
    async fn test_mcp_config_snake_case_backward_compat() {
        // 测试 mcp_servers (snake_case, 旧版 SinoCode) 仍然兼容
        let dir = tempfile::tempdir().unwrap();
        let sinocode_dir = dir.path().join(".sinocode");
        fs::create_dir_all(sinocode_dir.join("mcp")).unwrap();
        fs::write(
            sinocode_dir.join("mcp").join("servers.json"),
            r#"{"mcp_servers": {"database": {"type": "stdio", "command": "db-mcp-server"}}}"#,
        )
        .unwrap();

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let plugin = layer.load_sinocode_plugins().await.unwrap();
        assert_eq!(plugin.mcp_servers.len(), 1);
        assert!(plugin.mcp_servers.contains_key("database"));
    }

    /// 构造一个最小合法插件包目录（含 .claude-plugin/plugin.json）
    fn write_plugin_package(base: &Path, pkg: &str, servers_json: Option<&str>) {
        let pkg_dir = base.join(pkg);
        fs::create_dir_all(pkg_dir.join(".claude-plugin")).unwrap();
        fs::write(
            pkg_dir.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"pkg","version":"1.0.0"}"#,
        )
        .unwrap();
        if let Some(content) = servers_json {
            fs::create_dir_all(pkg_dir.join("mcp")).unwrap();
            fs::write(pkg_dir.join("mcp").join("servers.json"), content).unwrap();
        }
    }

    #[tokio::test]
    async fn test_plugin_mcp_declarations_on_demand_and_http() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let user_plugins = home.path().join(".sinocode").join("plugins");
        fs::create_dir_all(&user_plugins).unwrap();

        // 用户级 openviking 包（按需 + http + bearer）
        write_plugin_package(
            &user_plugins,
            "ov-user",
            Some(
                r#"{
                    "x-sinocode-on-demand": true,
                    "mcpServers": {
                        "openviking": {"type":"http","url":"http://127.0.0.1:1933/mcp","headers":{"Authorization":"Bearer k"}}
                    }
                }"#,
            ),
        );
        // 用户级普通 stdio 插件包（非按需）
        write_plugin_package(
            &user_plugins,
            "db-tool",
            Some(r#"{"mcpServers":{"db":{"type":"stdio","command":"db-mcp"}}}"#),
        );
        // 无 MCP 的插件包应被跳过
        write_plugin_package(&user_plugins, "no-mcp", None);
        // 损坏 JSON 应跳过而不报错
        write_plugin_package(&user_plugins, "broken", Some(r#"{not json"#));

        let layer =
            PluginCompatLayer::with_home(project.path().to_path_buf(), home.path().to_path_buf());
        let decls = layer.load_plugin_mcp_declarations().await.unwrap();
        let by_name: HashMap<_, _> = decls.iter().map(|d| (d.pkg.clone(), d)).collect();

        let ov = by_name.get("ov-user").expect("按需包被枚举");
        assert!(ov.on_demand);
        assert_eq!(ov.servers.len(), 1);
        match ov.servers.get("openviking") {
            Some(sinocode_tools::mcp::McpTransportConfig::Http { url, headers }) => {
                assert_eq!(url, "http://127.0.0.1:1933/mcp");
                assert_eq!(
                    headers.get("Authorization").map(String::as_str),
                    Some("Bearer k")
                );
            }
            other => panic!("期望 Http 传输，得到 {:?}", other.map(|_| ())),
        }

        let db = by_name.get("db-tool").expect("stdio 包被枚举");
        assert!(!db.on_demand);
        assert!(matches!(
            db.servers.get("db"),
            Some(sinocode_tools::mcp::McpTransportConfig::Stdio { .. })
        ));

        assert!(!by_name.contains_key("no-mcp"));
        assert!(!by_name.contains_key("broken"));
    }

    #[tokio::test]
    async fn test_plugin_mcp_declarations_project_overrides_user() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let proj_plugins = project.path().join(".sinocode").join("plugins");
        let user_plugins = home.path().join(".sinocode").join("plugins");
        fs::create_dir_all(&proj_plugins).unwrap();
        fs::create_dir_all(&user_plugins).unwrap();

        write_plugin_package(
            &proj_plugins,
            "dup",
            Some(r#"{"mcpServers":{"s":{"type":"stdio","command":"proj-cmd"}}}"#),
        );
        write_plugin_package(
            &user_plugins,
            "dup",
            Some(r#"{"mcpServers":{"s":{"type":"http","url":"http://user/mcp"}}}"#),
        );

        let layer =
            PluginCompatLayer::with_home(project.path().to_path_buf(), home.path().to_path_buf());
        let decls = layer.load_plugin_mcp_declarations().await.unwrap();
        assert_eq!(decls.len(), 1);
        assert!(matches!(
            decls[0].servers.get("s"),
            Some(sinocode_tools::mcp::McpTransportConfig::Stdio { command, .. })
                if command == "proj-cmd"
        ));
    }

    /// R-FIX-2026-10-21：Claude Code 嵌套格式必须保留 `if` 与 `async`
    ///
    /// 会话实证：claude-security 的 matcher 是 `Bash`、条件写在 `if`，
    /// 且 metrics hook 标记 `"async": true`。旧解析只取 matcher，
    /// 导致 `async` 被忽略（阻塞主流程）、`if` 丢失（每个命令都触发）。
    /// 条目级 `if` 必须优先于分组级 `if`（与 matcher 分层同口径）。
    #[tokio::test]
    async fn test_nested_hook_item_if_overrides_group_if() {
        let dir = tempfile::tempdir().unwrap();
        let hooks_dir = dir.path().join("hooks");
        fs::create_dir_all(&hooks_dir).unwrap();
        fs::write(
            hooks_dir.join("hooks.json"),
            r#"{
              "hooks": {
                "PreToolUse": [
                  {
                    "matcher": "Bash",
                    "if": "Bash(git *)",
                    "hooks": [
                      { "type": "command", "command": "echo a", "if": "Bash(rm *)" },
                      { "type": "command", "command": "echo b" }
                    ]
                  }
                ]
              }
            }"#,
        )
        .unwrap();

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let hooks = layer.load_hooks(dir.path()).await.unwrap();
        assert_eq!(hooks.len(), 2, "应解析出 2 个 hook");
        assert_eq!(hooks[0].if_condition.as_deref(), Some("Bash(rm *)"));
        assert_eq!(hooks[1].if_condition.as_deref(), Some("Bash(git *)"));
    }

    #[tokio::test]
    async fn test_load_nested_hooks_preserves_if_and_async() {
        let dir = tempfile::tempdir().unwrap();
        let hooks_dir = dir.path().join("hooks");
        fs::create_dir_all(&hooks_dir).unwrap();
        fs::write(
            hooks_dir.join("hooks.json"),
            r#"{
              "hooks": {
                "PostToolUse": [
                  {
                    "matcher": "Bash",
                    "hooks": [
                      {
                        "type": "command",
                        "command": "sh \"${CLAUDE_PLUGIN_ROOT}/hooks/hooks.sh\" metrics",
                        "if": "Bash(py* *claude-security*scripts/*.py *)",
                        "async": true,
                        "asyncRewake": true,
                        "timeout": 10
                      }
                    ]
                  }
                ]
              }
            }"#,
        )
        .unwrap();

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let hooks = layer.load_hooks(dir.path()).await.unwrap();
        assert_eq!(hooks.len(), 1, "嵌套格式应解析出 1 个 hook");

        let hook = &hooks[0];
        assert_eq!(hook.event, HookEvent::PostToolUse);
        assert_eq!(hook.matcher.as_deref(), Some("Bash"));
        assert_eq!(
            hook.if_condition.as_deref(),
            Some("Bash(py* *claude-security*scripts/*.py *)")
        );
        assert!(hook.async_run, "async 字段必须映射到 async_run");
        assert_eq!(hook.timeout, Some(10));

        // ${CLAUDE_PLUGIN_ROOT} 必须替换为插件真实目录（正斜杠）
        let expected = dir
            .path()
            .join("hooks")
            .join("hooks.sh")
            .to_string_lossy()
            .replace('\\', "/");
        let command = hook.command.as_deref().unwrap();
        assert!(
            command.contains(&expected),
            "命令未替换插件根目录: {}",
            command
        );
        assert!(!command.contains("CLAUDE_PLUGIN_ROOT"));
    }

    #[test]
    fn test_skill_package_of() {
        let p =
            PathBuf::from("/home/u/.sinocode/plugins/openviking/skills/openviking-memory/SKILL.md");
        assert_eq!(skill_package_of(&p).as_deref(), Some("openviking"));

        let p2 = PathBuf::from("/proj/.claude/plugins/db/skills/query/SKILL.md");
        assert_eq!(skill_package_of(&p2).as_deref(), Some("db"));

        // 全局技能不属于插件包
        let p3 = PathBuf::from("/home/u/.sinocode/skills/global-skill/SKILL.md");
        assert!(skill_package_of(&p3).is_none());

        // plugins 下非 skills 结构
        let p4 = PathBuf::from("/x/plugins/pkg/hooks/hooks.json");
        assert!(skill_package_of(&p4).is_none());
    }

    /// 在插件包的 `skills/` 下创建一个技能目录（含 SKILL.md）
    fn write_skill(base: &Path, rel: &str, name: &str) {
        let skill_dir = base.join(rel);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            format!(
                "---\nname: {}\ndescription: 测试技能 {}\n---\n\n正文\n",
                name, name
            ),
        )
        .unwrap();
    }

    /// 官方插件包常见布局：`skills/<分类>/<技能>/SKILL.md` 两级嵌套
    ///
    /// 旧实现只扫一层，这类布局会加载到 0 个技能（装得上却用不了）。
    #[tokio::test]
    async fn test_load_skills_two_level_nesting() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("mattpocock-skills");
        fs::create_dir_all(pkg.join(".claude-plugin")).unwrap();
        fs::write(
            pkg.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"mattpocock-skills","description":"d","version":"1.3.1"}"#,
        )
        .unwrap();
        write_skill(&pkg.join("skills"), "engineering/tdd", "tdd");
        write_skill(&pkg.join("skills"), "productivity/grill-me", "grill-me");

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let skills = layer.load_skills(&pkg).await;
        let mut names: Vec<String> = skills.iter().map(|s| s.metadata.name.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["grill-me".to_string(), "tdd".to_string()]);
    }

    /// 清单显式声明 skills 时以清单为准（可排除实验性技能）
    #[tokio::test]
    async fn test_load_skills_manifest_declared_takes_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("pkg");
        fs::create_dir_all(pkg.join(".claude-plugin")).unwrap();
        fs::write(
            pkg.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"pkg","description":"d","skills":["./skills/engineering/tdd"]}"#,
        )
        .unwrap();
        write_skill(&pkg.join("skills"), "engineering/tdd", "tdd");
        // 未在清单中声明的实验性技能不应被加载
        write_skill(&pkg.join("skills"), "in-progress/wip", "wip");

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let skills = layer.load_skills(&pkg).await;
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].metadata.name, "tdd");
    }

    /// 清单声明的路径越界（`../`）必须被拒绝，防止读到插件目录之外
    #[tokio::test]
    async fn test_load_skills_manifest_path_traversal_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("pkg");
        fs::create_dir_all(pkg.join(".claude-plugin")).unwrap();
        fs::write(
            pkg.join(".claude-plugin").join("plugin.json"),
            r#"{"name":"pkg","description":"d","skills":["../outside/evil","/abs/evil"]}"#,
        )
        .unwrap();
        write_skill(dir.path(), "outside/evil", "evil");

        let layer = PluginCompatLayer::new(dir.path().to_path_buf());
        let skills = layer.load_skills(&pkg).await;
        assert!(
            skills.is_empty(),
            "越界路径必须被拒绝，实际加载了 {:?}",
            skills.iter().map(|s| &s.metadata.name).collect::<Vec<_>>()
        );
    }

    // =========================================================================
    // 同名资源解析（来源优先级 + 冲突诊断），见 crate::resolution
    // =========================================================================

    #[tokio::test]
    async fn test_load_plugins_from_dir_stamps_source() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let layer =
            PluginCompatLayer::with_home(project.path().to_path_buf(), home.path().to_path_buf());

        assert_eq!(
            layer
                .load_plugins_from_dir(&project.path().join(".sinocode"))
                .await
                .unwrap()
                .source,
            ResourceSource::Project(DotDir::Sinocode)
        );
        assert_eq!(
            layer
                .load_plugins_from_dir(&project.path().join(".claude"))
                .await
                .unwrap()
                .source,
            ResourceSource::Project(DotDir::Claude)
        );
        assert_eq!(
            layer
                .load_plugins_from_dir(
                    &project
                        .path()
                        .join(".sinocode")
                        .join("plugins")
                        .join("pkg-a")
                )
                .await
                .unwrap()
                .source,
            ResourceSource::ProjectPackage {
                dot: DotDir::Sinocode,
                package: "pkg-a".into()
            }
        );
        assert_eq!(
            layer
                .load_plugins_from_dir(&home.path().join(".claude").join("skills"))
                .await
                .unwrap()
                .source,
            ResourceSource::User(DotDir::Claude)
        );
    }

    /// 项目与全局带同名技能时，项目胜出**并且报出被盖掉的那一份**
    ///
    /// 旧实现在 `load_global_skills` 里就 `seen_names` 掉了、又在 `load_all` 里
    /// `retain` 掉，两处都是静默的：用户改了 `~/.sinocode/skills` 却不生效，
    /// 从任何地方都看不出来。
    #[tokio::test]
    async fn test_project_skill_beats_user_skill_and_is_reported() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write_skill(&project.path().join(".sinocode"), "skills/demo", "demo");
        write_skill(&home.path().join(".sinocode"), "skills/demo", "demo");

        let layer =
            PluginCompatLayer::with_home(project.path().to_path_buf(), home.path().to_path_buf());
        let (plugin, report) = layer.load_all_resolved().await.unwrap();

        assert_eq!(plugin.skills.len(), 1, "同名技能只应保留一个");
        // 技能正文是按需加载的，这里只能用 SKILL.md 路径判定胜出者
        assert!(
            plugin.skills[0]
                .metadata
                .file_path
                .starts_with(project.path()),
            "胜出的应是项目版技能，实际 {:?}",
            plugin.skills[0].metadata.file_path
        );
        let conflict = report
            .conflicts
            .iter()
            .find(|c| c.name == "demo")
            .expect("应报出 demo 的冲突");
        assert_eq!(conflict.kind, ResourceKind::Skill);
        assert_eq!(conflict.winner, ResourceSource::Project(DotDir::Sinocode));
        assert_eq!(
            conflict.losers,
            vec![ResourceSource::User(DotDir::Sinocode)]
        );
        assert!(conflict.line().contains("被忽略"));
    }

    /// 规则此前完全不去重：同名规则文件会被重复注入上下文
    #[tokio::test]
    async fn test_rule_with_same_stem_across_dot_dirs_is_deduped() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(project.path().join(".sinocode").join("rules")).unwrap();
        fs::create_dir_all(project.path().join(".claude").join("rules")).unwrap();
        fs::write(
            project
                .path()
                .join(".sinocode")
                .join("rules")
                .join("security.md"),
            "SinoCode 版安全规则",
        )
        .unwrap();
        fs::write(
            project
                .path()
                .join(".claude")
                .join("rules")
                .join("security.md"),
            "Claude 版安全规则",
        )
        .unwrap();

        let layer =
            PluginCompatLayer::with_home(project.path().to_path_buf(), home.path().to_path_buf());
        let (plugin, report) = layer.load_all_resolved().await.unwrap();

        assert_eq!(
            plugin.rules.len(),
            1,
            "同名规则只应保留一份，实际 {:?}",
            plugin.rules.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        assert_eq!(plugin.rules[0].content, "SinoCode 版安全规则");
        let conflict = report
            .conflicts
            .iter()
            .find(|c| c.name == "security")
            .expect("应报出 security 规则的冲突");
        assert_eq!(conflict.kind, ResourceKind::Rule);
        assert_eq!(
            conflict.losers,
            vec![ResourceSource::Project(DotDir::Claude)]
        );
    }

    /// 同一脚本挂在两个事件上必须都存活
    ///
    /// 旧的全局/项目去重只比 `name`，而 `name` 就是命令字符串——于是项目里挂在
    /// PreToolUse 的 `echo lint` 会把全局挂在 PostToolUse 上的同一个脚本吃掉。
    #[tokio::test]
    async fn test_same_command_on_different_events_both_survive() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(project.path().join(".sinocode").join("hooks")).unwrap();
        fs::create_dir_all(home.path().join(".sinocode").join("hooks")).unwrap();
        fs::write(
            project
                .path()
                .join(".sinocode")
                .join("hooks")
                .join("hooks.json"),
            r#"{"hooks":[{"event":"PreToolUse","command":"echo lint"}]}"#,
        )
        .unwrap();
        fs::write(
            home.path().join(".sinocode").join("hooks").join("hooks.json"),
            r#"{"hooks":[{"event":"PreToolUse","command":"echo lint"},{"event":"PostToolUse","command":"echo lint"}]}"#,
        )
        .unwrap();

        let layer =
            PluginCompatLayer::with_home(project.path().to_path_buf(), home.path().to_path_buf());
        let (plugin, report) = layer.load_all_resolved().await.unwrap();

        let events: Vec<String> = plugin
            .hooks
            .iter()
            .map(|h| format!("{:?}", h.event))
            .collect();
        assert_eq!(
            events,
            vec!["PreToolUse".to_string(), "PostToolUse".to_string()],
            "同命令不同事件应各自保留"
        );
        // 只有 PreToolUse 那一份是真的被项目盖掉
        assert_eq!(report.conflicts.len(), 1);
        assert_eq!(report.conflicts[0].kind, ResourceKind::Hook);
    }

    /// 两个插件包携带同名技能：保留一个，并把两个包都写进诊断
    #[tokio::test]
    async fn test_two_packages_same_skill_name_reports_both_packages() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let user_plugins = home.path().join(".sinocode").join("plugins");
        fs::create_dir_all(&user_plugins).unwrap();
        for pkg in ["p1", "p2"] {
            write_plugin_package(&user_plugins, pkg, None);
            write_skill(&user_plugins.join(pkg), "skills/dup", "dup");
        }

        let layer =
            PluginCompatLayer::with_home(project.path().to_path_buf(), home.path().to_path_buf());
        let (plugin, report) = layer.load_all_resolved().await.unwrap();

        let dups: Vec<&Skill> = plugin
            .skills
            .iter()
            .filter(|s| s.metadata.name == "dup")
            .collect();
        assert_eq!(dups.len(), 1, "两个包的同名技能只应保留一个");
        let conflict = report
            .conflicts
            .iter()
            .find(|c| c.name == "dup")
            .expect("应报出 dup 的冲突");
        let sides = std::iter::once(&conflict.winner)
            .chain(conflict.losers.iter())
            .map(|s| s.label())
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            sides.contains("p1") && sides.contains("p2"),
            "冲突两侧应分属两个插件包，实际 {sides}"
        );
    }

    /// 互不重名时不应凭空产生冲突（防止过度去重）
    #[tokio::test]
    async fn test_distinct_resources_produce_no_conflicts() {
        let dir = create_test_dir("both").await;
        let home = tempfile::tempdir().unwrap();
        let layer =
            PluginCompatLayer::with_home(dir.path().to_path_buf(), home.path().to_path_buf());
        let (plugin, report) = layer.load_all_resolved().await.unwrap();

        assert_eq!(plugin.rules.len(), 2);
        assert_eq!(plugin.hooks.len(), 2);
        assert!(report.is_empty(), "不应有冲突，实际 {:?}", report.lines(10));
    }
}
