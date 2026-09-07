// =============================================================================
// CnCoder Core - Agent Skills 技能系统 (Agent Skills System)
// =============================================================================
// 借鉴 Claude Code 的 Skills 系统和 Cline 的 custom modes：
// - 支持从 Markdown 文件加载技能定义
// - 技能定义包含：系统提示、可用工具、触发条件、示例
// - 支持技能优先级和作用域
// - 支持技能组合（多个技能叠加）
// - 支持技能参数化（运行时调整技能行为）
// - 与插件系统集成（技能可打包为插件分发）
//
// 解决的问题：
//   1. 无法为特定任务类型定义专门的 Agent 行为
//   2. 用户无法创建和分享可复用的 Agent 技能
//   3. 缺乏从 distill 模块到实际使用的桥梁
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

// =============================================================================
// 技能定义
// =============================================================================

/// 技能触发策略
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SkillTrigger {
    /// 手动触发（用户通过命令或 UI 选择）
    #[default]
    Manual,
    /// 自动触发（基于关键词匹配）
    Auto,
    /// 总是激活（与其他技能叠加）
    AlwaysOn,
    /// 按需加载（Agent 判断需要时加载）
    OnDemand,
}

/// 技能参数定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillParam {
    /// 参数名
    pub name: String,
    /// 参数描述
    pub description: String,
    /// 默认值
    #[serde(default)]
    pub default: Option<String>,
    /// 是否必需
    #[serde(default)]
    pub required: bool,
    /// 可选值列表
    #[serde(default)]
    pub options: Option<Vec<String>>,
}

/// 技能定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    /// 技能名称（唯一标识）
    pub name: String,
    /// 技能描述
    pub description: String,
    /// 技能版本
    #[serde(default)]
    pub version: String,
    /// 作者
    #[serde(default)]
    pub author: String,
    /// 触发策略
    #[serde(default)]
    pub trigger: SkillTrigger,
    /// 触发关键词（Auto 模式时用于匹配用户消息）
    #[serde(default)]
    pub keywords: Vec<String>,
    /// 系统提示词（注入到 Agent 的系统提示中）
    pub system_prompt: String,
    /// 推荐的模型（可选）
    #[serde(default)]
    pub recommended_model: Option<String>,
    /// 推荐的温度（可选）
    #[serde(default)]
    pub recommended_temperature: Option<f32>,
    /// 禁用的工具（该技能激活时禁用这些工具）
    #[serde(default)]
    pub disabled_tools: Vec<String>,
    /// 启用的工具（该技能激活时额外启用的工具）
    #[serde(default)]
    pub enabled_tools: Vec<String>,
    /// 技能参数
    #[serde(default)]
    pub params: Vec<SkillParam>,
    /// 示例用法
    #[serde(default)]
    pub examples: Vec<String>,
    /// 依赖的其他技能
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// 优先级（数字越大越优先）
    #[serde(default)]
    pub priority: i32,
    /// 是否启用
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// 技能来源文件
    #[serde(default)]
    pub source_file: Option<PathBuf>,
    /// 标签
    #[serde(default)]
    pub tags: Vec<String>,
    /// 自定义元数据
    #[serde(default)]
    pub metadata: HashMap<String, String>,
    /// 技能分类
    #[serde(default)]
    pub category: String,
}

fn default_enabled() -> bool {
    true
}

impl Skill {
    /// 创建新技能
    pub fn new(name: impl Into<String>, system_prompt: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            version: "1.0.0".to_string(),
            author: String::new(),
            trigger: SkillTrigger::Manual,
            keywords: Vec::new(),
            system_prompt: system_prompt.into(),
            recommended_model: None,
            recommended_temperature: None,
            disabled_tools: Vec::new(),
            enabled_tools: Vec::new(),
            params: Vec::new(),
            examples: Vec::new(),
            dependencies: Vec::new(),
            priority: 0,
            enabled: true,
            source_file: None,
            tags: Vec::new(),
            metadata: HashMap::new(),
            category: String::new(),
        }
    }

    /// 设置触发策略
    pub fn with_trigger(mut self, trigger: SkillTrigger) -> Self {
        self.trigger = trigger;
        self
    }

    /// 设置关键词
    pub fn with_keywords(mut self, keywords: Vec<String>) -> Self {
        self.keywords = keywords;
        self
    }

    /// 设置优先级
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// 设置分类
    pub fn with_category(mut self, category: impl Into<String>) -> Self {
        self.category = category.into();
        self
    }

    /// 检查是否匹配用户消息（用于自动触发）
    pub fn matches_message(&self, message: &str) -> bool {
        if self.trigger != SkillTrigger::Auto {
            return false;
        }
        if self.keywords.is_empty() {
            return false;
        }
        let msg_lower = message.to_lowercase();
        self.keywords
            .iter()
            .any(|kw| msg_lower.contains(&kw.to_lowercase()))
    }

    /// 获取格式化的技能提示词
    pub fn to_prompt_text(&self) -> String {
        let mut text = format!(
            "<skill name=\"{}\" description=\"{}\">\n",
            self.name, self.description
        );
        text.push_str(&self.system_prompt);
        text.push_str("\n</skill>\n");
        text
    }

    /// 获取简短的技能描述
    pub fn short_description(&self) -> String {
        if self.description.is_empty() {
            format!("技能: {}", self.name)
        } else {
            format!("{}: {}", self.name, self.description)
        }
    }
}

// =============================================================================
// 技能管理器
// =============================================================================

/// 技能激活状态
#[derive(Debug, Clone)]
pub struct SkillActivation {
    /// 技能名称
    pub skill_name: String,
    /// 激活时间
    pub activated_at: chrono::DateTime<chrono::Utc>,
    /// 参数值
    pub params: HashMap<String, String>,
    /// 激活原因
    pub reason: String,
}

/// 技能管理器
pub struct SkillManager {
    /// 所有注册的技能
    skills: HashMap<String, Skill>,
    /// 当前激活的技能
    active_skills: Vec<SkillActivation>,
    /// 技能索引（关键词 -> 技能名列表）
    keyword_index: HashMap<String, Vec<String>>,
    /// 技能目录
    skills_dirs: Vec<PathBuf>,
}

impl SkillManager {
    /// 创建技能管理器
    pub fn new() -> Self {
        Self {
            skills: HashMap::new(),
            active_skills: Vec::new(),
            keyword_index: HashMap::new(),
            skills_dirs: Vec::new(),
        }
    }

    /// 添加技能目录
    pub fn add_skills_dir(&mut self, dir: PathBuf) {
        self.skills_dirs.push(dir);
    }

    /// 注册技能
    pub fn register(&mut self, skill: Skill) {
        let name = skill.name.clone();

        // 更新关键词索引
        for kw in &skill.keywords {
            let kw_lower = kw.to_lowercase();
            self.keyword_index
                .entry(kw_lower)
                .or_default()
                .push(name.clone());
        }

        self.skills.insert(name, skill);
    }

    /// 注册多个技能
    pub fn register_all(&mut self, skills: Vec<Skill>) {
        for skill in skills {
            self.register(skill);
        }
    }

    /// 移除技能
    pub fn remove(&mut self, name: &str) -> Option<Skill> {
        if let Some(skill) = self.skills.remove(name) {
            // 清理关键词索引
            for kw in &skill.keywords {
                let kw_lower = kw.to_lowercase();
                if let Some(entries) = self.keyword_index.get_mut(&kw_lower) {
                    entries.retain(|n| n != name);
                }
            }
            // 清理激活状态
            self.active_skills.retain(|a| a.skill_name != name);
            Some(skill)
        } else {
            None
        }
    }

    /// 获取技能
    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.get(name)
    }

    /// 获取所有技能
    pub fn all(&self) -> Vec<&Skill> {
        self.skills.values().collect()
    }

    /// 获取启用的技能
    pub fn enabled(&self) -> Vec<&Skill> {
        self.skills
            .values()
            .filter(|s| s.enabled)
            .collect()
    }

    /// 按分类获取技能
    pub fn by_category(&self, category: &str) -> Vec<&Skill> {
        self.skills
            .values()
            .filter(|s| s.enabled && s.category == category)
            .collect()
    }

    /// 按标签获取技能
    pub fn by_tag(&self, tag: &str) -> Vec<&Skill> {
        self.skills
            .values()
            .filter(|s| s.enabled && s.tags.iter().any(|t| t == tag))
            .collect()
    }

    /// 搜索技能（按名称和描述）
    pub fn search(&self, query: &str) -> Vec<&Skill> {
        let query_lower = query.to_lowercase();
        self.skills
            .values()
            .filter(|s| {
                s.enabled
                    && (s.name.to_lowercase().contains(&query_lower)
                        || s.description.to_lowercase().contains(&query_lower)
                        || s.tags.iter().any(|t| t.to_lowercase().contains(&query_lower)))
            })
            .collect()
    }

    /// 根据用户消息自动匹配技能
    pub fn match_skills(&self, message: &str) -> Vec<&Skill> {
        let msg_lower = message.to_lowercase();
        let mut matched: Vec<&Skill> = Vec::new();
        let mut seen = std::collections::HashSet::new();

        // 1. 通过关键词索引匹配
        for (kw, skill_names) in &self.keyword_index {
            if msg_lower.contains(kw) {
                for name in skill_names {
                    if seen.insert(name) {
                        if let Some(skill) = self.skills.get(name) {
                            if skill.enabled && skill.trigger == SkillTrigger::Auto {
                                matched.push(skill);
                            }
                        }
                    }
                }
            }
        }

        // 2. 通过技能自身的 matches_message 方法匹配
        for skill in self.skills.values() {
            if !seen.contains(&skill.name) && skill.matches_message(message) {
                matched.push(skill);
            }
        }

        // 按优先级排序
        matched.sort_by_key(|b| std::cmp::Reverse(b.priority));
        matched
    }

    /// 激活技能
    pub fn activate(
        &mut self,
        skill_name: &str,
        reason: &str,
        params: HashMap<String, String>,
    ) -> Result<(), String> {
        // R12-SKILL-001 修复：原实现先递归激活依赖、再压入 active_skills，
        // 若技能依赖存在环（a 依赖 b、b 依赖 a），激活在途技能因尚未进入
        // active_skills 而永远不会判定为已激活，导致无限自递归直至栈溢出。
        // 新增 activating 在途集合做环检测：凡当前调用链已出现的技能不再重复进入，
        // 命中环则返回错误而非崩溃。
        let mut activating = std::collections::HashSet::new();
        self.activate_inner(skill_name, reason, params, &mut activating)
    }

    /// 激活技能内部实现（带在途环检测）
    fn activate_inner(
        &mut self,
        skill_name: &str,
        reason: &str,
        params: HashMap<String, String>,
        activating: &mut std::collections::HashSet<String>,
    ) -> Result<(), String> {
        // 已激活则直接返回，避免重复激活（也是菱形依赖的收敛条件）
        if self.active_skills.iter().any(|a| a.skill_name == skill_name) {
            return Ok(());
        }
        // 环检测：技能已在当前激活调用链中 → 依赖成环
        if !activating.insert(skill_name.to_string()) {
            return Err(format!(
                "技能依赖存在循环依赖，无法激活: {}（形成环）",
                skill_name
            ));
        }

        let result = (|| {
            let deps_to_activate: Vec<String> = {
                let skill = self
                    .skills
                    .get(skill_name)
                    .ok_or_else(|| format!("技能不存在: {}", skill_name))?;
                if !skill.enabled {
                    return Err(format!("技能已禁用: {}", skill_name));
                }
                skill
                    .dependencies
                    .iter()
                    .filter(|dep| {
                        self.skills.contains_key(*dep)
                            && !self.active_skills.iter().any(|a| a.skill_name == **dep)
                    })
                    .cloned()
                    .collect()
            };

            // 激活依赖
            for dep in &deps_to_activate {
                self.activate_inner(
                    dep,
                    &format!("被 {} 依赖", skill_name),
                    HashMap::new(),
                    activating,
                )?;
            }

            self.active_skills.push(SkillActivation {
                skill_name: skill_name.to_string(),
                activated_at: chrono::Utc::now(),
                params,
                reason: reason.to_string(),
            });

            info!("技能已激活: {} (原因: {})", skill_name, reason);
            Ok(())
        })();

        // 无论成败，移除在途标记，释放本层对调用链的占用
        activating.remove(skill_name);
        result
    }

    /// 停用技能
    pub fn deactivate(&mut self, skill_name: &str) -> bool {
        let len_before = self.active_skills.len();
        self.active_skills
            .retain(|a| a.skill_name != skill_name);
        let removed = len_before > self.active_skills.len();
        if removed {
            info!("技能已停用: {}", skill_name);
        }
        removed
    }

    /// 停用所有技能
    pub fn deactivate_all(&mut self) {
        self.active_skills.clear();
    }

    /// 获取当前激活的技能
    pub fn active(&self) -> &[SkillActivation] {
        &self.active_skills
    }

    /// 获取激活技能的系统提示词（合并）
    pub fn active_system_prompt(&self) -> String {
        if self.active_skills.is_empty() {
            return String::new();
        }

        let mut prompt = String::from("<activated_skills>\n");
        prompt.push_str("当前激活的技能将指导你的行为：\n\n");

        for activation in &self.active_skills {
            if let Some(skill) = self.skills.get(&activation.skill_name) {
                prompt.push_str(&format!(
                    "### 技能: {} (激活原因: {})\n",
                    skill.name, activation.reason
                ));
                prompt.push_str(&skill.system_prompt);
                prompt.push_str("\n\n");
            }
        }

        prompt.push_str("</activated_skills>\n");
        prompt
    }

    /// 获取激活技能禁用的工具列表
    pub fn active_disabled_tools(&self) -> Vec<String> {
        let mut tools = Vec::new();
        for activation in &self.active_skills {
            if let Some(skill) = self.skills.get(&activation.skill_name) {
                tools.extend(skill.disabled_tools.clone());
            }
        }
        tools
    }

    /// 获取激活技能启用的工具列表
    pub fn active_enabled_tools(&self) -> Vec<String> {
        let mut tools = Vec::new();
        for activation in &self.active_skills {
            if let Some(skill) = self.skills.get(&activation.skill_name) {
                tools.extend(skill.enabled_tools.clone());
            }
        }
        tools
    }

    /// 从技能目录加载所有技能
    pub fn load_from_dirs(&mut self) -> usize {
        let mut loaded = 0usize;
        let dirs = self.skills_dirs.clone();
        for dir in &dirs {
            if !dir.exists() {
                continue;
            }
            loaded += self.load_from_dir(dir);
        }
        loaded
    }

    /// 从单个目录加载技能
    fn load_from_dir(&mut self, dir: &Path) -> usize {
        let mut loaded = 0usize;
        let valid_extensions = ["md", "markdown"];

        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("");
                    if valid_extensions.contains(&ext) {
                        match std::fs::read_to_string(&path) {
                            Ok(content) => match parse_skill_file(&content, Some(path.clone())) {
                                Ok(skill) => {
                                    debug!("加载技能: {} ({})", skill.name, path.display());
                                    self.register(skill);
                                    loaded = loaded.saturating_add(1);
                                }
                                Err(e) => {
                                    warn!("解析技能文件失败 {}: {}", path.display(), e);
                                }
                            },
                            Err(e) => {
                                warn!("读取技能文件失败 {}: {}", path.display(), e);
                            }
                        }
                    }
                }
            }
        }

        loaded
    }

    /// 获取技能数量
    pub fn count(&self) -> usize {
        self.skills.len()
    }

    /// 获取激活技能数量
    pub fn active_count(&self) -> usize {
        self.active_skills.len()
    }

    /// 获取所有分类
    pub fn categories(&self) -> Vec<String> {
        let mut cats: Vec<String> = self
            .skills
            .values()
            .filter(|s| !s.category.is_empty())
            .map(|s| s.category.clone())
            .collect();
        cats.sort();
        cats.dedup();
        cats
    }

    /// 获取所有标签
    pub fn all_tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = self
            .skills
            .values()
            .flat_map(|s| s.tags.clone())
            .collect();
        tags.sort();
        tags.dedup();
        tags
    }
}

impl Default for SkillManager {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 技能文件解析
// =============================================================================

/// 从 Markdown 文件解析技能定义
///
/// 技能文件格式：
/// ```markdown
/// ---
/// name: skill-name
/// description: 技能描述
/// version: 1.0.0
/// trigger: manual | auto | always_on | on_demand
/// keywords: [keyword1, keyword2]
/// priority: 10
/// category: coding
/// tags: [rust, refactor]
/// recommended_model: gpt-4
/// recommended_temperature: 0.7
/// disabled_tools: [tool1, tool2]
/// enabled_tools: [tool3]
/// dependencies: [other-skill]
/// params:
///   - name: param1
///     description: 参数描述
///     default: default_value
///     required: false
/// examples:
///   - 示例1
///   - 示例2
/// ---
///
/// # 技能系统提示词
/// 这里是技能的详细提示词...
/// ```
pub fn parse_skill_file(content: &str, source_file: Option<PathBuf>) -> Result<Skill, String> {
    if !content.starts_with("---") {
        // 无 front matter，使用文件名作为技能名，整篇内容作为提示词
        let name = source_file
            .as_ref()
            .and_then(|f| f.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed_skill");
        return Ok(Skill::new(name, content.trim().to_string()));
    }

    let parts: Vec<&str> = content.splitn(3, "---").collect();
    if parts.len() < 3 {
        let name = source_file
            .as_ref()
            .and_then(|f| f.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed_skill");
        return Ok(Skill::new(name, content.trim().to_string()));
    }

    let front_matter = parts[1].trim();
    let body = parts[2].trim();

    let meta: SkillMeta = serde_yaml::from_str(front_matter)
        .map_err(|e| format!("解析技能 front matter 失败: {}", e))?;

    let trigger = match meta.trigger.as_deref() {
        Some("auto") => SkillTrigger::Auto,
        Some("always_on") => SkillTrigger::AlwaysOn,
        Some("on_demand") => SkillTrigger::OnDemand,
        _ => SkillTrigger::Manual,
    };

    let mut skill = Skill::new(meta.name, body.to_string())
        .with_trigger(trigger)
        .with_priority(meta.priority.unwrap_or(0));

    skill.description = meta.description.unwrap_or_default();
    skill.version = meta.version.unwrap_or_else(|| "1.0.0".to_string());
    skill.author = meta.author.unwrap_or_default();
    skill.keywords = meta.keywords.unwrap_or_default();
    skill.recommended_model = meta.recommended_model;
    skill.recommended_temperature = meta.recommended_temperature;
    skill.disabled_tools = meta.disabled_tools.unwrap_or_default();
    skill.enabled_tools = meta.enabled_tools.unwrap_or_default();
    skill.params = meta.params.unwrap_or_default();
    skill.examples = meta.examples.unwrap_or_default();
    skill.dependencies = meta.dependencies.unwrap_or_default();
    skill.tags = meta.tags.unwrap_or_default();
    skill.category = meta.category.unwrap_or_default();
    skill.source_file = source_file;

    Ok(skill)
}

/// 技能元数据（从 front matter 解析）
#[derive(Debug, Clone, Default, Deserialize)]
struct SkillMeta {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    trigger: Option<String>,
    #[serde(default)]
    keywords: Option<Vec<String>>,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    recommended_model: Option<String>,
    #[serde(default)]
    recommended_temperature: Option<f32>,
    #[serde(default)]
    disabled_tools: Option<Vec<String>>,
    #[serde(default)]
    enabled_tools: Option<Vec<String>>,
    #[serde(default)]
    params: Option<Vec<SkillParam>>,
    #[serde(default)]
    examples: Option<Vec<String>>,
    #[serde(default)]
    dependencies: Option<Vec<String>>,
}

// =============================================================================
// 全局技能管理器
// =============================================================================

static GLOBAL_SKILL_MANAGER: std::sync::OnceLock<std::sync::RwLock<SkillManager>> =
    std::sync::OnceLock::new();

/// 获取全局技能管理器
pub fn global_skill_manager() -> &'static std::sync::RwLock<SkillManager> {
    GLOBAL_SKILL_MANAGER.get_or_init(|| std::sync::RwLock::new(SkillManager::new()))
}

/// 初始化全局技能（从技能目录加载）
pub fn init_skills(skills_dirs: Vec<PathBuf>) {
    if let Ok(mut manager) = global_skill_manager().write() {
        for dir in &skills_dirs {
            manager.add_skills_dir(dir.clone());
        }
        let count = manager.load_from_dirs();
        if count > 0 {
            info!("已加载 {} 个技能", count);
        }
    }
}

/// 注册技能
pub fn register_skill(skill: Skill) {
    if let Ok(mut manager) = global_skill_manager().write() {
        manager.register(skill);
    }
}

/// 激活技能
pub fn activate_skill(
    name: &str,
    reason: &str,
    params: HashMap<String, String>,
) -> Result<(), String> {
    if let Ok(mut manager) = global_skill_manager().write() {
        manager.activate(name, reason, params)
    } else {
        Err("无法获取技能管理器".to_string())
    }
}

/// 停用技能
pub fn deactivate_skill(name: &str) -> bool {
    if let Ok(mut manager) = global_skill_manager().write() {
        manager.deactivate(name)
    } else {
        false
    }
}

/// 获取匹配的技能
pub fn match_skills(message: &str) -> Vec<Skill> {
    if let Ok(manager) = global_skill_manager().read() {
        manager
            .match_skills(message)
            .into_iter()
            .cloned()
            .collect()
    } else {
        Vec::new()
    }
}

/// 获取激活技能的系统提示词
pub fn active_skills_prompt() -> String {
    if let Ok(manager) = global_skill_manager().read() {
        manager.active_system_prompt()
    } else {
        String::new()
    }
}

/// 搜索技能
pub fn search_skills(query: &str) -> Vec<Skill> {
    if let Ok(manager) = global_skill_manager().read() {
        manager
            .search(query)
            .into_iter()
            .cloned()
            .collect()
    } else {
        Vec::new()
    }
}

// =============================================================================
// 内置技能模板
// =============================================================================

/// 创建内置技能
pub fn create_builtin_skills() -> Vec<Skill> {
    vec![
        Skill {
            name: "code-reviewer".to_string(),
            description: "代码审查专家，专注于代码质量、安全性和最佳实践".to_string(),
            version: "1.0.0".to_string(),
            author: "CnCoder".to_string(),
            trigger: SkillTrigger::Auto,
            keywords: vec![
                "review".to_string(),
                "审查".to_string(),
                "检查代码".to_string(),
                "code review".to_string(),
            ],
            system_prompt: r#"你是一位资深的代码审查专家。当审查代码时，请关注以下方面：

## 审查清单

### 正确性
- 逻辑是否正确？
- 边界条件是否处理？
- 错误处理是否完善？

### 安全性
- 是否有 SQL 注入、XSS 等安全漏洞？
- 密钥和敏感信息是否硬编码？
- 输入验证是否充分？

### 性能
- 是否有不必要的循环或重复计算？
- 内存使用是否合理？
- 数据库查询是否优化？

### 可维护性
- 代码是否清晰易懂？
- 命名是否规范？
- 是否有适当的注释？

### 测试
- 是否覆盖了主要场景？
- 边界条件是否有测试？

请以结构化的方式提供审查意见，指出问题严重程度和修复建议。"#
                .to_string(),
            recommended_model: None,
            recommended_temperature: Some(0.3),
            disabled_tools: vec!["write_file".to_string(), "edit_file".to_string()],
            enabled_tools: vec![],
            params: vec![
                SkillParam {
                    name: "focus".to_string(),
                    description: "审查重点（security/performance/readability/all）".to_string(),
                    default: Some("all".to_string()),
                    required: false,
                    options: Some(vec![
                        "all".to_string(),
                        "security".to_string(),
                        "performance".to_string(),
                        "readability".to_string(),
                    ]),
                },
            ],
            examples: vec![
                "请审查这个文件的安全问题".to_string(),
                "帮我 review 最近的改动".to_string(),
            ],
            dependencies: vec![],
            priority: 10,
            enabled: true,
            source_file: None,
            tags: vec!["review".to_string(), "quality".to_string(), "builtin".to_string()],
            metadata: HashMap::new(),
            category: "quality".to_string(),
        },
        Skill {
            name: "refactor-expert".to_string(),
            description: "代码重构专家，专注于改善代码结构和可维护性".to_string(),
            version: "1.0.0".to_string(),
            author: "CnCoder".to_string(),
            trigger: SkillTrigger::Auto,
            keywords: vec![
                "refactor".to_string(),
                "重构".to_string(),
                "改善结构".to_string(),
                "优化代码".to_string(),
            ],
            system_prompt: r#"你是一位代码重构专家。进行重构时，遵循以下原则：

## 重构原则

1. **保持行为不变**：重构不改变外部行为
2. **小步前进**：每次只做一个小改动，确保测试通过
3. **先加测试**：重构前确保有足够的测试覆盖
4. **遵循设计模式**：使用合适的设计模式改善代码结构
5. **消除重复**：DRY 原则，提取公共逻辑
6. **简化复杂**：降低圈复杂度，拆分大函数
7. **改善命名**：使用清晰、有意义的名称
8. **移除死代码**：删除未使用的代码和注释

## 常用重构手法

- 提取函数/方法
- 提取变量/常量
- 内联函数/变量
- 移动函数/字段
- 封装字段
- 以多态取代条件表达式
- 引入参数对象"#
                .to_string(),
            recommended_model: None,
            recommended_temperature: Some(0.4),
            disabled_tools: vec![],
            enabled_tools: vec![],
            params: vec![],
            examples: vec![
                "重构这个函数，提取重复逻辑".to_string(),
                "改善这个类的结构".to_string(),
            ],
            dependencies: vec![],
            priority: 8,
            enabled: true,
            source_file: None,
            tags: vec!["refactor".to_string(), "quality".to_string(), "builtin".to_string()],
            metadata: HashMap::new(),
            category: "quality".to_string(),
        },
        Skill {
            name: "bug-hunter".to_string(),
            description: "Bug 排查专家，专注于定位和修复 Bug".to_string(),
            version: "1.0.0".to_string(),
            author: "CnCoder".to_string(),
            trigger: SkillTrigger::Auto,
            keywords: vec![
                "bug".to_string(),
                "fix".to_string(),
                "修复".to_string(),
                "报错".to_string(),
                "异常".to_string(),
                "debug".to_string(),
                "调试".to_string(),
            ],
            system_prompt: r#"你是一位 Bug 排查专家。排查 Bug 时，遵循以下流程：

## Bug 排查流程

### 1. 理解问题
- 仔细阅读错误信息和堆栈跟踪
- 理解预期的行为和实际的行为
- 确定 Bug 的影响范围

### 2. 复现问题
- 找到最小复现步骤
- 确认问题是否稳定复现

### 3. 定位根因
- 从错误发生点往回追踪
- 检查数据流和状态变化
- 使用二分法缩小问题范围

### 4. 修复方案
- 设计修复方案（不引入新问题）
- 考虑边界条件和异常情况
- 确保修复是最小化的

### 5. 验证修复
- 确认原问题已解决
- 运行相关测试
- 检查是否有回归

## 排查技巧
- 使用日志增加可见性
- 检查最近的变更（git log/diff）
- 验证假设（不要跳过验证步骤）
- 一次只改一个变量"#
                .to_string(),
            recommended_model: None,
            recommended_temperature: Some(0.3),
            disabled_tools: vec![],
            enabled_tools: vec![],
            params: vec![],
            examples: vec![
                "程序报 segmentation fault，帮我排查".to_string(),
                "这个函数返回了错误的结果，帮我 debug".to_string(),
            ],
            dependencies: vec![],
            priority: 9,
            enabled: true,
            source_file: None,
            tags: vec!["debug".to_string(), "bug".to_string(), "builtin".to_string()],
            metadata: HashMap::new(),
            category: "debug".to_string(),
        },
        Skill {
            name: "doc-writer".to_string(),
            description: "文档编写专家，专注于创建清晰的技术文档".to_string(),
            version: "1.0.0".to_string(),
            author: "CnCoder".to_string(),
            trigger: SkillTrigger::Auto,
            keywords: vec![
                "文档".to_string(),
                "doc".to_string(),
                "注释".to_string(),
                "README".to_string(),
                "说明".to_string(),
            ],
            system_prompt: r#"你是一位技术文档编写专家。编写文档时，遵循以下准则：

## 文档编写准则

1. **清晰简洁**：用简单明了的语言表达
2. **面向读者**：考虑读者的知识水平
3. **结构化**：使用标题、列表、代码块组织内容
4. **示例驱动**：提供实用的代码示例
5. **保持更新**：文档应与代码同步

## 文档类型

### API 文档
- 函数签名、参数说明、返回值
- 使用示例和注意事项

### README
- 项目简介、安装步骤、快速开始
- 主要功能、配置说明、贡献指南

### 代码注释
- 解释为什么（Why），而不是什么（What）
- 复杂逻辑必须注释
- 公共 API 必须有文档注释"#
                .to_string(),
            recommended_model: None,
            recommended_temperature: Some(0.5),
            disabled_tools: vec![],
            enabled_tools: vec![],
            params: vec![],
            examples: vec![
                "为这个函数添加文档注释".to_string(),
                "帮我写一个 README".to_string(),
            ],
            dependencies: vec![],
            priority: 5,
            enabled: true,
            source_file: None,
            tags: vec!["documentation".to_string(), "builtin".to_string()],
            metadata: HashMap::new(),
            category: "documentation".to_string(),
        },
        Skill {
            name: "test-writer".to_string(),
            description: "测试编写专家，专注于编写高质量的测试用例".to_string(),
            version: "1.0.0".to_string(),
            author: "CnCoder".to_string(),
            trigger: SkillTrigger::Auto,
            keywords: vec![
                "test".to_string(),
                "测试".to_string(),
                "单元测试".to_string(),
                "集成测试".to_string(),
                "unittest".to_string(),
            ],
            system_prompt: r#"你是一位测试编写专家。编写测试时，遵循以下原则：

## 测试原则

### 测试金字塔
1. **单元测试**（最多）：测试单个函数/方法
2. **集成测试**（适中）：测试模块间交互
3. **端到端测试**（最少）：测试完整流程

### 好的测试
- **独立**：每个测试不依赖其他测试
- **可重复**：每次运行结果一致
- **快速**：单元测试应在毫秒级完成
- **清晰**：测试名称描述测试场景

### 测试覆盖
- 正常路径（Happy Path）
- 边界条件（Boundary）
- 错误路径（Error Path）
- 空值/零值（Null/Zero）

### 测试命名
- 格式：`test_<功能>_<场景>_<预期结果>`
- 示例：`test_divide_by_zero_returns_error`"#
                .to_string(),
            recommended_model: None,
            recommended_temperature: Some(0.4),
            disabled_tools: vec![],
            enabled_tools: vec![],
            params: vec![],
            examples: vec![
                "为这个模块编写单元测试".to_string(),
                "补充边界条件测试".to_string(),
            ],
            dependencies: vec![],
            priority: 7,
            enabled: true,
            source_file: None,
            tags: vec!["testing".to_string(), "quality".to_string(), "builtin".to_string()],
            metadata: HashMap::new(),
            category: "testing".to_string(),
        },
    ]
}

// =============================================================================
// 测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_skill_with_front_matter() {
        let content = r#"---
name: test-skill
description: 测试技能
trigger: auto
keywords: [test, demo]
priority: 5
category: testing
tags: [unit-test]
---
# 技能提示词
这是测试技能的系统提示词。"#;

        let skill = parse_skill_file(content, None).unwrap();
        assert_eq!(skill.name, "test-skill");
        assert_eq!(skill.description, "测试技能");
        assert_eq!(skill.trigger, SkillTrigger::Auto);
        assert_eq!(skill.keywords, vec!["test", "demo"]);
        assert_eq!(skill.priority, 5);
        assert_eq!(skill.category, "testing");
        assert_eq!(skill.tags, vec!["unit-test"]);
        assert!(skill.system_prompt.contains("这是测试技能的系统提示词"));
    }

    #[test]
    fn test_skill_matches_message() {
        let skill = Skill::new("test", "系统提示词")
            .with_trigger(SkillTrigger::Auto)
            .with_keywords(vec!["bug".to_string(), "fix".to_string()]);

        assert!(skill.matches_message("我发现了一个 bug"));
        assert!(skill.matches_message("请帮我 fix 这个问题"));
        assert!(!skill.matches_message("添加新功能"));
    }

    #[test]
    fn test_skill_manager_register() {
        let mut manager = SkillManager::new();
        manager.register(
            Skill::new("test", "提示词")
                .with_trigger(SkillTrigger::Auto)
                .with_keywords(vec!["bug".to_string()]),
        );

        assert_eq!(manager.count(), 1);
        assert!(manager.get("test").is_some());
    }

    #[test]
    fn test_skill_manager_match() {
        let mut manager = SkillManager::new();
        manager.register(
            Skill::new("bug-hunter", "提示词")
                .with_trigger(SkillTrigger::Auto)
                .with_keywords(vec!["bug".to_string(), "fix".to_string()]),
        );
        manager.register(
            Skill::new("refactor", "重构提示词")
                .with_trigger(SkillTrigger::Auto)
                .with_keywords(vec!["refactor".to_string()]),
        );
        manager.register(
            Skill::new("manual-skill", "手动提示词")
                .with_trigger(SkillTrigger::Manual),
        );

        let matched = manager.match_skills("我发现了一个 bug");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].name, "bug-hunter");

        let matched = manager.match_skills("请帮我 refactor 这段代码");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].name, "refactor");

        // Manual 技能不应自动匹配
        let matched = manager.match_skills("manual skill");
        assert!(matched.is_empty());
    }

    #[test]
    fn test_skill_manager_activate_deactivate() {
        let mut manager = SkillManager::new();
        manager.register(Skill::new("test", "系统提示词"));
        manager.register(Skill::new("dep", "依赖提示词"));

        // 带依赖的激活
        let skill = Skill::new("main", "主提示词");
        manager.register(
            Skill {
                dependencies: vec!["dep".to_string()],
                ..skill
            },
        );

        assert!(manager.activate("main", "测试", HashMap::new()).is_ok());
        assert_eq!(manager.active_count(), 2); // main + dep

        manager.deactivate("main");
        assert_eq!(manager.active_count(), 1); // 只停用了 main，dep 还在
    }

    /// R12-SKILL-001 回归测试：技能依赖成环（a↔b）时 activate 必须返回错误
    /// 而不是无限自递归栈溢出。
    #[test]
    fn test_skill_manager_activate_cyclic_dependency_no_stack_overflow() {
        let mut manager = SkillManager::new();
        let mut skill_a = Skill::new("a", "技能A");
        skill_a.dependencies = vec!["b".to_string()];
        let mut skill_b = Skill::new("b", "技能B");
        skill_b.dependencies = vec!["a".to_string()];
        manager.register(skill_a);
        manager.register(skill_b);

        // 第一次激活 a → 依赖 b → 依赖 a 成环，应报错而非崩溃
        let err = manager.activate("a", "测试", HashMap::new()).unwrap_err();
        assert!(err.contains("循环"), "应报告循环依赖: {}", err);
        assert_eq!(manager.active_count(), 0); // 整个失败调用链不得残留半激活

        // 修复后再次调用也不得崩溃（确保不会留下在途标记污染后续调用）
        let err = manager.activate("a", "测试", HashMap::new()).unwrap_err();
        assert!(err.contains("循环"));
    }

    #[test]
    fn test_skill_manager_active_system_prompt() {
        let mut manager = SkillManager::new();
        manager.register(Skill::new("test", "这是测试提示词"));
        manager.activate("test", "测试", HashMap::new()).unwrap();

        let prompt = manager.active_system_prompt();
        assert!(prompt.contains("<activated_skills>"));
        assert!(prompt.contains("test"));
        assert!(prompt.contains("这是测试提示词"));
        assert!(prompt.contains("</activated_skills>"));
    }

    #[test]
    fn test_skill_manager_search() {
        let mut manager = SkillManager::new();
        let mut skill = Skill::new("bug-hunter", "提示词").with_category("debug");
        skill.tags = vec!["debug".to_string(), "builtin".to_string()];
        manager.register(skill);
        manager.register(
            Skill::new("refactor", "重构提示词").with_category("quality"),
        );

        let results = manager.search("bug");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "bug-hunter");

        let results = manager.search("refactor");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "refactor");

        let by_cat = manager.by_category("debug");
        assert_eq!(by_cat.len(), 1);
        assert_eq!(by_cat[0].name, "bug-hunter");

        let by_tag = manager.by_tag("builtin");
        assert_eq!(by_tag.len(), 1);
        assert_eq!(by_tag[0].name, "bug-hunter");
    }
}