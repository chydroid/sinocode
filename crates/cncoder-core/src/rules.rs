// =============================================================================
// CnCoder Core - 项目规则系统 (Project Rules System)
// =============================================================================
// 借鉴 Cursor 的 .cursorrules 和 Cline 的 .clinerules：
// - 从项目根目录加载 .cncoderrules 文件
// - 支持全局规则（~/.cncoder/rules/）和项目级规则（.cncoder/rules/）
// - 支持规则类型：always（始终注入）、manual（手动触发）、requested（按需）
// - 支持规则优先级和作用域
// - 支持规则条件（文件类型、AgentMode 等）
// - 支持 Markdown 格式的规则文件
//
// ⚠️ 模块状态：孤岛模块（island）
//    - 规则引擎已完整实现，但 agent.rs 使用的是 stream_rules 而非本模块
//    - 本模块与 stream_rules 功能重叠，需要统一
//    - 接入计划：将本模块的规则加载逻辑整合到 agent.rs 的系统提示词构建中
//
// 解决的问题：
//   1. 用户无法为项目设置持久化的 AI 行为规则
//   2. 团队无法共享一致的 AI 编码规范
//   3. 无法根据项目类型自动加载不同规则
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

// =============================================================================
// 规则类型和作用域
// =============================================================================

/// 规则类型（决定何时注入到上下文）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleType {
    /// 始终注入到系统提示（每次对话都包含）
    #[default]
    Always,
    /// 手动触发（用户通过 /rules 命令或按钮触发）
    Manual,
    /// 按需请求（Agent 判断需要时主动请求）
    Requested,
    /// Agent 请求时自动提供（Agent 可调用 get_rules 工具获取）
    AgentRequested,
}

impl RuleType {
    pub fn display_name(&self) -> &'static str {
        match self {
            RuleType::Always => "始终生效",
            RuleType::Manual => "手动触发",
            RuleType::Requested => "按需请求",
            RuleType::AgentRequested => "Agent 请求",
        }
    }
}

/// 规则作用域
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleScope {
    /// 项目级规则（.cncoder/rules/ 或 .cncoderrules）
    #[default]
    Project,
    /// 用户级规则（~/.cncoder/rules/）
    User,
    /// 全局规则（系统级）
    Global,
}

// =============================================================================
// 规则定义
// =============================================================================

/// 规则条件（决定规则何时生效）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuleCondition {
    /// 匹配的文件 glob 模式（逗号分隔）
    #[serde(default)]
    pub file_patterns: Option<String>,
    /// 匹配的 AgentMode（如 "plan", "compose", "debug"）
    #[serde(default)]
    pub agent_modes: Option<Vec<String>>,
    /// 匹配的语言（如 "rust", "python", "typescript"）
    #[serde(default)]
    pub languages: Option<Vec<String>>,
    /// 匹配的关键词（用户消息中包含这些关键词时触发）
    #[serde(default)]
    pub keywords: Option<Vec<String>>,
    /// 仅在存在特定文件时触发（如 "Cargo.toml", "package.json"）
    #[serde(default)]
    pub required_files: Option<Vec<String>>,
}

impl RuleCondition {
    /// 检查是否所有条件都满足
    pub fn is_satisfied(
        &self,
        user_message: Option<&str>,
        agent_mode: Option<&str>,
        project_root: Option<&Path>,
    ) -> bool {
        // 检查 AgentMode 条件
        if let Some(ref modes) = self.agent_modes {
            if let Some(mode) = agent_mode {
                if !modes.iter().any(|m| m.eq_ignore_ascii_case(mode)) {
                    return false;
                }
            }
        }

        // 检查关键词条件
        if let Some(ref keywords) = self.keywords {
            if let Some(msg) = user_message {
                let msg_lower = msg.to_lowercase();
                if !keywords
                    .iter()
                    .any(|k| msg_lower.contains(&k.to_lowercase()))
                {
                    return false;
                }
            } else {
                return false;
            }
        }

        // 检查必需文件条件
        if let Some(ref files) = self.required_files {
            if let Some(root) = project_root {
                if !files.iter().all(|f| root.join(f).exists()) {
                    return false;
                }
            }
        }

        true
    }
}

/// 单条规则定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    /// 规则名称（唯一标识）
    pub name: String,
    /// 规则描述
    #[serde(default)]
    pub description: String,
    /// 规则类型
    #[serde(default)]
    pub rule_type: RuleType,
    /// 规则作用域
    #[serde(default)]
    pub scope: RuleScope,
    /// 规则内容（Markdown 格式）
    pub content: String,
    /// 优先级（数字越大越靠前，默认 0）
    #[serde(default)]
    pub priority: i32,
    /// 是否启用
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// 触发条件（可选）
    #[serde(default)]
    pub condition: Option<RuleCondition>,
    /// 规则来源文件路径
    #[serde(default)]
    pub source_file: Option<PathBuf>,
    /// 标签（用于分类）
    #[serde(default)]
    pub tags: Vec<String>,
    /// 版本号
    #[serde(default)]
    pub version: Option<String>,
}

fn default_enabled() -> bool {
    true
}

impl Rule {
    /// 创建新规则
    pub fn new(name: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            rule_type: RuleType::Always,
            scope: RuleScope::Project,
            content: content.into(),
            priority: 0,
            enabled: true,
            condition: None,
            source_file: None,
            tags: Vec::new(),
            version: None,
        }
    }

    /// 设置规则类型
    pub fn with_type(mut self, rule_type: RuleType) -> Self {
        self.rule_type = rule_type;
        self
    }

    /// 设置优先级
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// 设置条件
    pub fn with_condition(mut self, condition: RuleCondition) -> Self {
        self.condition = Some(condition);
        self
    }

    /// 设置标签
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }

    /// 检查规则是否对当前上下文有效
    pub fn is_active_for(
        &self,
        user_message: Option<&str>,
        agent_mode: Option<&str>,
        project_root: Option<&Path>,
    ) -> bool {
        if !self.enabled {
            return false;
        }
        if let Some(ref condition) = self.condition {
            condition.is_satisfied(user_message, agent_mode, project_root)
        } else {
            true
        }
    }

    /// 获取格式化的规则文本（用于注入到系统提示）
    pub fn to_prompt_text(&self) -> String {
        let mut text = String::new();
        if !self.description.is_empty() {
            text.push_str(&format!("## {}\n", self.name));
            text.push_str(&format!("_{}_\n\n", self.description));
        } else {
            text.push_str(&format!("## {}\n\n", self.name));
        }
        text.push_str(&self.content);
        text.push('\n');
        text
    }
}

// =============================================================================
// 规则集
// =============================================================================

/// 规则集（管理一组规则）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuleSet {
    /// 规则列表
    rules: Vec<Rule>,
    /// 规则索引（name -> index）
    index: HashMap<String, usize>,
}

impl RuleSet {
    /// 创建空规则集
    pub fn new() -> Self {
        Self {
            rules: Vec::new(),
            index: HashMap::new(),
        }
    }

    /// 添加规则
    pub fn add(&mut self, rule: Rule) {
        let name = rule.name.clone();
        if let Some(&idx) = self.index.get(&name) {
            // 替换已有规则
            self.rules[idx] = rule;
            debug!("规则已更新: {}", name);
        } else {
            self.index.insert(name, self.rules.len());
            self.rules.push(rule);
        }
    }

    /// 添加多条规则
    pub fn add_all(&mut self, rules: Vec<Rule>) {
        for rule in rules {
            self.add(rule);
        }
    }

    /// 移除规则
    pub fn remove(&mut self, name: &str) -> bool {
        if let Some(idx) = self.index.remove(name) {
            self.rules.remove(idx);
            // 重建索引
            self.rebuild_index();
            true
        } else {
            false
        }
    }

    /// 重建索引
    fn rebuild_index(&mut self) {
        self.index.clear();
        for (i, rule) in self.rules.iter().enumerate() {
            self.index.insert(rule.name.clone(), i);
        }
    }

    /// 获取指定名称的规则
    pub fn get(&self, name: &str) -> Option<&Rule> {
        self.index.get(name).map(|&idx| &self.rules[idx])
    }

    /// 获取所有规则
    pub fn all(&self) -> &[Rule] {
        &self.rules
    }

    /// 获取所有启用的规则
    pub fn enabled(&self) -> Vec<&Rule> {
        self.rules.iter().filter(|r| r.enabled).collect()
    }

    /// 获取指定类型的规则
    pub fn by_type(&self, rule_type: RuleType) -> Vec<&Rule> {
        self.rules
            .iter()
            .filter(|r| r.enabled && r.rule_type == rule_type)
            .collect()
    }

    /// 获取 Always 类型的规则（始终注入）
    pub fn always_rules(&self) -> Vec<&Rule> {
        self.by_type(RuleType::Always)
    }

    /// 获取当前活跃的规则（根据上下文过滤）
    pub fn active_rules(
        &self,
        user_message: Option<&str>,
        agent_mode: Option<&str>,
        project_root: Option<&Path>,
    ) -> Vec<&Rule> {
        let mut rules: Vec<&Rule> = self
            .rules
            .iter()
            .filter(|r| r.is_active_for(user_message, agent_mode, project_root))
            .collect();
        // 按优先级排序（高优先级在前）
        rules.sort_by_key(|b| std::cmp::Reverse(b.priority));
        rules
    }

    /// 生成注入到系统提示的规则文本
    pub fn to_prompt_text(
        &self,
        user_message: Option<&str>,
        agent_mode: Option<&str>,
        project_root: Option<&Path>,
    ) -> String {
        let active = self.active_rules(user_message, agent_mode, project_root);
        if active.is_empty() {
            return String::new();
        }

        let mut text = String::from("<rules>\n");
        text.push_str("以下项目规则将指导 AI 的行为：\n\n");
        for rule in &active {
            if rule.rule_type == RuleType::Always {
                text.push_str(&rule.to_prompt_text());
                text.push_str("\n---\n\n");
            }
        }
        text.push_str("</rules>\n");
        text
    }

    /// 获取规则数量
    pub fn count(&self) -> usize {
        self.rules.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// 按标签过滤
    pub fn by_tag(&self, tag: &str) -> Vec<&Rule> {
        self.rules
            .iter()
            .filter(|r| r.enabled && r.tags.iter().any(|t| t == tag))
            .collect()
    }

    /// 获取所有标签
    pub fn all_tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = self
            .rules
            .iter()
            .flat_map(|r| r.tags.clone())
            .collect();
        tags.sort();
        tags.dedup();
        tags
    }
}

// =============================================================================
// 规则加载器
// =============================================================================

/// 从 Markdown 文件解析规则
///
/// 规则文件格式：
/// ```markdown
/// ---
/// name: rule-name
/// description: 规则描述
/// type: always | manual | requested | agent_requested
/// priority: 10
/// tags: [rust, coding-style]
/// condition:
///   languages: [rust]
///   agent_modes: [compose]
/// ---
///
/// # 规则内容
/// 这里是 Markdown 格式的规则内容...
/// ```
pub fn parse_rule_file(content: &str, source_file: Option<PathBuf>) -> Result<Rule, String> {
    // 检查是否有 YAML front matter
    if !content.starts_with("---") {
        // 无 front matter，整篇内容作为规则
        let name = source_file
            .as_ref()
            .and_then(|f| f.file_stem())
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed_rule");
        return Ok(Rule::new(name, content.trim().to_string()));
    }

    // 解析 front matter
    let parts: Vec<&str> = content.splitn(3, "---").collect();
    if parts.len() < 3 {
        return Ok(Rule::new(
            source_file
                .as_ref()
                .and_then(|f| f.file_stem())
                .and_then(|s| s.to_str())
                .unwrap_or("unnamed_rule"),
            content.trim().to_string(),
        ));
    }

    let front_matter = parts[1].trim();
    let body = parts[2].trim();

    // 解析 YAML front matter
    let meta: RuleMeta = serde_yaml::from_str(front_matter)
        .map_err(|e| format!("解析规则 front matter 失败: {}", e))?;

    let rule_type = match meta.rule_type.as_deref() {
        Some("manual") => RuleType::Manual,
        Some("requested") => RuleType::Requested,
        Some("agent_requested") => RuleType::AgentRequested,
        _ => RuleType::Always,
    };

    let mut rule = Rule::new(meta.name, body.to_string())
        .with_type(rule_type)
        .with_priority(meta.priority.unwrap_or(0));

    rule.description = meta.description.unwrap_or_default();
    rule.tags = meta.tags.unwrap_or_default();
    rule.source_file = source_file;
    rule.version = meta.version;

    if let Some(cond) = meta.condition {
        rule.condition = Some(RuleCondition {
            file_patterns: cond.file_patterns,
            agent_modes: cond.agent_modes,
            languages: cond.languages,
            keywords: cond.keywords,
            required_files: cond.required_files,
        });
    }

    Ok(rule)
}

/// 从 front matter 解析的元数据
#[derive(Debug, Clone, Default, Deserialize)]
struct RuleMeta {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "type")]
    rule_type: Option<String>,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    condition: Option<RuleConditionMeta>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RuleConditionMeta {
    #[serde(default)]
    file_patterns: Option<String>,
    #[serde(default)]
    agent_modes: Option<Vec<String>>,
    #[serde(default)]
    languages: Option<Vec<String>>,
    #[serde(default)]
    keywords: Option<Vec<String>>,
    #[serde(default)]
    required_files: Option<Vec<String>>,
}

/// 规则加载器
pub struct RuleLoader {
    /// 用户规则目录（~/.cncoder/rules/）
    user_rules_dir: Option<PathBuf>,
    /// 项目规则文件（.cncoderrules）
    project_rules_file: Option<PathBuf>,
    /// 项目规则目录（.cncoder/rules/）
    project_rules_dir: Option<PathBuf>,
}

impl RuleLoader {
    /// 创建规则加载器
    pub fn new(project_root: Option<&Path>) -> Self {
        let home = dirs::home_dir();

        let user_rules_dir = home.as_ref().map(|h| h.join(".cncoder").join("rules"));

        let (project_rules_file, project_rules_dir) = if let Some(root) = project_root {
            (
                Some(root.join(".cncoderrules")),
                Some(root.join(".cncoder").join("rules")),
            )
        } else {
            (None, None)
        };

        Self {
            user_rules_dir,
            project_rules_file,
            project_rules_dir,
        }
    }

    /// 从目录加载所有规则文件
    fn load_rules_from_dir(dir: &Path) -> Vec<Rule> {
        let mut rules = Vec::new();
        let valid_extensions = ["md", "markdown", "txt"];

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
                            Ok(content) => match parse_rule_file(&content, Some(path.clone())) {
                                Ok(rule) => {
                                    debug!("加载规则: {} ({})", rule.name, path.display());
                                    rules.push(rule);
                                }
                                Err(e) => {
                                    warn!("解析规则文件失败 {}: {}", path.display(), e);
                                }
                            },
                            Err(e) => {
                                warn!("读取规则文件失败 {}: {}", path.display(), e);
                            }
                        }
                    }
                }
            }
        }

        rules
    }

    /// 加载目录下的 .cncoderrules 文件
    fn load_single_rules_file(path: &Path) -> Vec<Rule> {
        if !path.exists() {
            return Vec::new();
        }

        match std::fs::read_to_string(path) {
            Ok(content) => {
                // .cncoderrules 文件可能包含多个规则（用分隔符分开）
                let rules: Vec<Rule> = if content.contains("\n---\n") && content.contains("name:") {
                    // 多个规则（由 --- 分隔）
                    let sections = content.split("\n---\n");
                    sections
                        .filter(|s| !s.trim().is_empty())
                        .filter_map(|s| {
                            match parse_rule_file(&format!("---\n{}\n---", s.trim()), Some(path.to_path_buf())) {
                                Ok(rule) => Some(rule),
                                Err(e) => {
                                    warn!("解析规则段失败: {}", e);
                                    None
                                }
                            }
                        })
                        .collect()
                } else {
                    // 单个规则
                    match parse_rule_file(&content, Some(path.to_path_buf())) {
                        Ok(rule) => vec![rule],
                        Err(e) => {
                            warn!("解析规则文件失败 {}: {}", path.display(), e);
                            Vec::new()
                        }
                    }
                };
                rules
            }
            Err(e) => {
                warn!("读取规则文件失败 {}: {}", path.display(), e);
                Vec::new()
            }
        }
    }

    /// 加载所有规则
    pub fn load_all(&self) -> RuleSet {
        let mut rule_set = RuleSet::new();

        // 1. 加载用户级规则
        if let Some(ref dir) = self.user_rules_dir {
            if dir.exists() {
                let rules = Self::load_rules_from_dir(dir);
                info!("加载了 {} 条用户级规则", rules.len());
                rule_set.add_all(rules);
            }
        }

        // 2. 加载项目级 .cncoderrules 文件
        if let Some(ref file) = self.project_rules_file {
            if file.exists() {
                let rules = Self::load_single_rules_file(file);
                info!("从 .cncoderrules 加载了 {} 条规则", rules.len());
                rule_set.add_all(rules);
            }
        }

        // 3. 加载项目级规则目录
        if let Some(ref dir) = self.project_rules_dir {
            if dir.exists() {
                let rules = Self::load_rules_from_dir(dir);
                info!("加载了 {} 条项目级规则", rules.len());
                rule_set.add_all(rules);
            }
        }

        rule_set
    }

    /// 仅加载 Always 类型的规则（用于启动时注入）
    pub fn load_always_rules(&self) -> String {
        let rule_set = self.load_all();
        rule_set.to_prompt_text(None, None, None)
    }

    /// 获取规则目录路径（用于创建）
    pub fn ensure_rules_dirs(&self) -> std::io::Result<()> {
        if let Some(ref dir) = self.user_rules_dir {
            std::fs::create_dir_all(dir)?;
        }
        if let Some(ref dir) = self.project_rules_dir {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

// =============================================================================
// 全局规则管理器
// =============================================================================

static GLOBAL_RULE_SET: std::sync::OnceLock<std::sync::RwLock<RuleSet>> =
    std::sync::OnceLock::new();

/// 获取全局规则集
pub fn global_rule_set() -> &'static std::sync::RwLock<RuleSet> {
    GLOBAL_RULE_SET.get_or_init(|| std::sync::RwLock::new(RuleSet::new()))
}

/// 初始化全局规则（从项目目录加载）
pub fn init_rules(project_root: Option<&Path>) {
    let loader = RuleLoader::new(project_root);
    let rule_set = loader.load_all();
    let count = rule_set.count();

    if let Ok(mut global) = global_rule_set().write() {
        *global = rule_set;
    }

    if count > 0 {
        info!("已加载 {} 条规则", count);
    }
}

/// 获取注入到系统提示的规则文本
pub fn get_rules_prompt(
    user_message: Option<&str>,
    agent_mode: Option<&str>,
    project_root: Option<&Path>,
) -> String {
    if let Ok(rule_set) = global_rule_set().read() {
        rule_set.to_prompt_text(user_message, agent_mode, project_root)
    } else {
        String::new()
    }
}

/// 获取所有规则
pub fn list_rules() -> Vec<Rule> {
    if let Ok(rule_set) = global_rule_set().read() {
        rule_set.all().to_vec()
    } else {
        Vec::new()
    }
}

/// 按标签搜索规则
pub fn search_rules_by_tag(tag: &str) -> Vec<Rule> {
    if let Ok(rule_set) = global_rule_set().read() {
        rule_set
            .by_tag(tag)
            .into_iter()
            .cloned()
            .collect()
    } else {
        Vec::new()
    }
}

/// 添加规则
pub fn add_rule(rule: Rule) {
    if let Ok(mut rule_set) = global_rule_set().write() {
        rule_set.add(rule);
    }
}

/// 移除规则
pub fn remove_rule(name: &str) -> bool {
    if let Ok(mut rule_set) = global_rule_set().write() {
        rule_set.remove(name)
    } else {
        false
    }
}

// =============================================================================
// 内置规则模板
// =============================================================================

/// 创建内置规则模板
pub fn create_builtin_rules() -> Vec<Rule> {
    vec![
        Rule {
            name: "coding-standards".to_string(),
            description: "通用编码规范（内置模板）".to_string(),
            rule_type: RuleType::Always,
            scope: RuleScope::Global,
            content: r#"## 编码规范

1. 使用有意义的变量名和函数名
2. 函数保持简短（不超过 50 行）
3. 添加必要的注释说明复杂逻辑
4. 遵循项目已有的代码风格
5. 优先使用不可变变量
6. 正确处理错误，不要吞噬异常
7. 编写可测试的代码"#
                .to_string(),
            priority: -100,
            enabled: false,
            condition: None,
            source_file: None,
            tags: vec!["coding-style".to_string(), "builtin".to_string()],
            version: None,
        },
        Rule {
            name: "security-checklist".to_string(),
            description: "安全检查清单（内置模板）".to_string(),
            rule_type: RuleType::Requested,
            scope: RuleScope::Global,
            content: r#"## 安全检查清单

在编写代码时，请注意以下安全事项：

1. 不要硬编码密钥、密码、Token
2. 使用参数化查询防止 SQL 注入
3. 验证和清理用户输入
4. 对敏感数据使用加密
5. 遵循最小权限原则
6. 记录安全相关事件
7. 定期更新依赖"#
                .to_string(),
            priority: -100,
            enabled: false,
            condition: None,
            source_file: None,
            tags: vec!["security".to_string(), "builtin".to_string()],
            version: None,
        },
        Rule {
            name: "rust-best-practices".to_string(),
            description: "Rust 最佳实践（内置模板）".to_string(),
            rule_type: RuleType::Always,
            scope: RuleScope::Global,
            content: r#"## Rust 最佳实践

1. 优先使用 `&str` 而非 `&String` 作为函数参数
2. 使用 `Result<T, E>` 和 `Option<T>` 而非 panic
3. 使用 `#[derive]` 减少样板代码
4. 使用 `cargo clippy` 检查代码质量
5. 使用 `cargo fmt` 保持代码格式一致
6. 编写单元测试覆盖核心逻辑
7. 使用 `tracing` 而非 `println!` 进行日志记录
8. 避免不必要的 clone，使用引用传递"#
                .to_string(),
            priority: -100,
            enabled: false,
            condition: Some(RuleCondition {
                file_patterns: None,
                agent_modes: None,
                languages: Some(vec!["rust".to_string()]),
                keywords: None,
                required_files: Some(vec!["Cargo.toml".to_string()]),
            }),
            source_file: None,
            tags: vec!["rust".to_string(), "best-practices".to_string(), "builtin".to_string()],
            version: None,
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
    fn test_parse_rule_with_front_matter() {
        let content = r#"---
name: test-rule
description: 测试规则
type: always
priority: 10
tags: [rust, test]
---
# 规则内容
这是一条测试规则。"#;

        let rule = parse_rule_file(content, None).unwrap();
        assert_eq!(rule.name, "test-rule");
        assert_eq!(rule.description, "测试规则");
        assert_eq!(rule.rule_type, RuleType::Always);
        assert_eq!(rule.priority, 10);
        assert_eq!(rule.tags, vec!["rust", "test"]);
        assert!(rule.content.contains("这是一条测试规则"));
    }

    #[test]
    fn test_parse_rule_without_front_matter() {
        let content = "# 简单规则\n这是一条简单规则。";
        let rule = parse_rule_file(content, None).unwrap();
        assert_eq!(rule.name, "unnamed_rule");
        assert_eq!(rule.rule_type, RuleType::Always);
    }

    #[test]
    fn test_rule_set_add_and_get() {
        let mut set = RuleSet::new();
        set.add(Rule::new("rule1", "content1"));
        set.add(Rule::new("rule2", "content2"));

        assert_eq!(set.count(), 2);
        assert!(set.get("rule1").is_some());
        assert!(set.get("rule2").is_some());
        assert!(set.get("rule3").is_none());
    }

    #[test]
    fn test_rule_set_remove() {
        let mut set = RuleSet::new();
        set.add(Rule::new("rule1", "content1"));
        assert!(set.remove("rule1"));
        assert_eq!(set.count(), 0);
    }

    #[test]
    fn test_rule_set_by_type() {
        let mut set = RuleSet::new();
        set.add(Rule::new("always1", "content").with_type(RuleType::Always));
        set.add(Rule::new("manual1", "content").with_type(RuleType::Manual));

        let always = set.by_type(RuleType::Always);
        assert_eq!(always.len(), 1);
        assert_eq!(always[0].name, "always1");

        let manual = set.by_type(RuleType::Manual);
        assert_eq!(manual.len(), 1);
        assert_eq!(manual[0].name, "manual1");
    }

    #[test]
    fn test_rule_is_active_with_condition() {
        let rule = Rule::new("test", "content")
            .with_condition(RuleCondition {
                file_patterns: None,
                agent_modes: Some(vec!["compose".to_string()]),
                languages: None,
                keywords: None,
                required_files: None,
            });

        assert!(rule.is_active_for(None, Some("compose"), None));
        assert!(!rule.is_active_for(None, Some("plan"), None));
    }

    #[test]
    fn test_rule_set_to_prompt_text() {
        let mut set = RuleSet::new();
        set.add(
            Rule::new("test-rule", "这是一条测试规则")
                .with_type(RuleType::Always),
        );

        let text = set.to_prompt_text(None, None, None);
        assert!(text.contains("<rules>"));
        assert!(text.contains("test-rule"));
        assert!(text.contains("这是一条测试规则"));
        assert!(text.contains("</rules>"));
    }

    #[test]
    fn test_rule_condition_keywords() {
        let rule = Rule::new("test", "content")
            .with_condition(RuleCondition {
                file_patterns: None,
                agent_modes: None,
                languages: None,
                keywords: Some(vec!["security".to_string(), "auth".to_string()]),
                required_files: None,
            });

        assert!(rule.is_active_for(Some("fix security issue"), None, None));
        assert!(rule.is_active_for(Some("add authentication"), None, None));
        assert!(!rule.is_active_for(Some("add feature"), None, None));
        assert!(!rule.is_active_for(None, None, None));
    }
}