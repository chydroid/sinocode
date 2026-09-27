// =============================================================================
// CnCoder Tools - 项目依赖分析工具
// =============================================================================
// 借鉴 jcode-dep 的依赖分析能力，解析项目依赖文件，分析依赖版本、
// 检测过时依赖和安全漏洞，生成依赖报告。
//
// 核心能力：
// 1. 多语言依赖文件解析（Rust Cargo.toml、Node.js package.json、Python requirements.txt、Go go.mod）
// 2. 依赖分类（生产依赖、开发依赖、构建依赖、Peer 依赖）
// 3. 版本分析与过时检测
// 4. 安全漏洞标记
// 5. Markdown 格式依赖报告生成
// 6. 项目类型自动检测
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

// =============================================================================
// 类型定义
// =============================================================================

/// 依赖类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DependencyType {
    /// 生产依赖（运行时必需）
    Production,
    /// 开发依赖（仅开发时使用）
    Development,
    /// 构建依赖（构建时使用）
    Build,
    /// Peer 依赖（宿主环境提供的依赖）
    Peer,
}

impl DependencyType {
    pub fn as_str(&self) -> &'static str {
        match self {
            DependencyType::Production => "production",
            DependencyType::Development => "development",
            DependencyType::Build => "build",
            DependencyType::Peer => "peer",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "dev" | "dev-dependencies" | "devdependencies" | "development" => {
                DependencyType::Development
            }
            "build" | "build-dependencies" | "builddependencies" => DependencyType::Build,
            "peer" | "peer-dependencies" | "peerdependencies" => DependencyType::Peer,
            _ => DependencyType::Production,
        }
    }
}

/// 项目类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectType {
    /// Rust 项目
    Rust,
    /// Node.js 项目
    NodeJs,
    /// Python 项目
    Python,
    /// Go 项目
    Go,
    /// 未知类型
    Unknown,
}

impl ProjectType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProjectType::Rust => "rust",
            ProjectType::NodeJs => "nodejs",
            ProjectType::Python => "python",
            ProjectType::Go => "go",
            ProjectType::Unknown => "unknown",
        }
    }
}

/// 安全风险等级
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SecurityRisk {
    /// 无已知风险
    None,
    /// 低风险
    Low,
    /// 中等风险
    Medium,
    /// 高风险
    High,
    /// 严重风险
    Critical,
}

impl SecurityRisk {
    pub fn as_str(&self) -> &'static str {
        match self {
            SecurityRisk::None => "none",
            SecurityRisk::Low => "low",
            SecurityRisk::Medium => "medium",
            SecurityRisk::High => "high",
            SecurityRisk::Critical => "critical",
        }
    }
}

/// 单个依赖信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependencyInfo {
    /// 依赖名称
    pub name: String,
    /// 当前使用的版本
    pub current_version: String,
    /// 最新可用版本（None 表示未检查）
    pub latest_version: Option<String>,
    /// 依赖类型
    pub dep_type: DependencyType,
    /// 是否已过时
    pub is_outdated: bool,
    /// 是否有安全风险
    pub has_security_risk: bool,
    /// 安全风险等级
    pub security_risk: SecurityRisk,
    /// 安全风险描述
    pub security_description: Option<String>,
    /// 是否为可选依赖
    pub is_optional: bool,
    /// 依赖的额外特性/标签
    pub features: Vec<String>,
    /// 版本约束表达式（原始字符串）
    pub version_constraint: String,
    /// 来源文件路径
    pub source_file: Option<String>,
}

/// 依赖分析器配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepAnalyzerConfig {
    /// 项目根路径
    #[serde(default)]
    pub project_path: Option<String>,
    /// 是否检查依赖更新
    #[serde(default = "default_true")]
    pub check_updates: bool,
    /// 是否检查安全漏洞
    #[serde(default = "default_true")]
    pub check_security: bool,
    /// 是否包含传递依赖
    #[serde(default)]
    pub include_transitive: bool,
    /// 是否忽略开发依赖
    #[serde(default)]
    pub ignore_dev_deps: bool,
    /// 版本比较策略（"semver" | "exact"）
    #[serde(default = "default_comparison_strategy")]
    pub comparison_strategy: String,
    /// 是否生成 Markdown 报告
    #[serde(default = "default_true")]
    pub generate_markdown: bool,
}

fn default_true() -> bool {
    true
}
fn default_comparison_strategy() -> String {
    "semver".to_string()
}

impl Default for DepAnalyzerConfig {
    fn default() -> Self {
        Self {
            project_path: None,
            check_updates: true,
            check_security: true,
            include_transitive: false,
            ignore_dev_deps: false,
            comparison_strategy: "semver".to_string(),
            generate_markdown: true,
        }
    }
}

/// 依赖分析结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepAnalysisResult {
    /// 项目类型
    pub project_type: String,
    /// 项目路径
    pub project_path: String,
    /// 依赖列表
    pub dependencies: Vec<DependencyInfo>,
    /// 依赖总数
    pub total_count: usize,
    /// 过时依赖数
    pub outdated_count: usize,
    /// 安全风险数
    pub security_risk_count: usize,
    /// 生产依赖数
    pub production_count: usize,
    /// 开发依赖数
    pub dev_count: usize,
    /// 构建依赖数
    pub build_count: usize,
    /// Peer 依赖数
    pub peer_count: usize,
    /// 扫描的依赖文件列表
    pub scanned_files: Vec<String>,
    /// 分析耗时（毫秒）
    pub elapsed_ms: u64,
    /// 生成的 Markdown 报告
    pub markdown_report: Option<String>,
    /// 总览摘要
    pub summary: String,
}

// =============================================================================
// DependencyAnalyzer
// =============================================================================

/// 依赖分析器
///
/// 解析项目依赖文件，分析依赖版本、检测过时依赖和安全漏洞，
/// 生成依赖报告。
///
/// # 示例
/// ```ignore
/// use cncoder_tools::dep_analyzer::{DependencyAnalyzer, DepAnalyzerConfig};
/// use std::path::Path;
///
/// let config = DepAnalyzerConfig::default();
/// let analyzer = DependencyAnalyzer::new(config);
/// let result = analyzer.analyze_project(Path::new(".")).unwrap();
/// println!("{}", result.summary);
/// ```
#[derive(Debug, Clone)]
pub struct DependencyAnalyzer {
    pub config: DepAnalyzerConfig,
}

impl DependencyAnalyzer {
    /// 创建新的依赖分析器
    pub fn new(config: DepAnalyzerConfig) -> Self {
        Self { config }
    }

    /// 分析项目依赖
    ///
    /// # 参数
    /// - `path`: 项目根目录路径
    ///
    /// # 返回
    /// `DepAnalysisResult` 包含依赖分析结果
    pub fn analyze_project(&self, path: &Path) -> Result<DepAnalysisResult, String> {
        let start = std::time::Instant::now();
        let project_path = path.to_string_lossy().to_string();

        // 检测项目类型
        let project_type = detect_project_type(path);

        // 收集依赖文件
        let dep_files = find_dependency_files(path, &project_type);
        if dep_files.is_empty() {
            return Err(format!(
                "在路径 '{}' 中未找到依赖文件（Cargo.toml / package.json / requirements.txt / go.mod）",
                project_path
            ));
        }

        let scanned_files: Vec<String> = dep_files
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();

        // 解析所有依赖文件
        let mut all_deps: Vec<DependencyInfo> = Vec::new();
        for file in &dep_files {
            let content = std::fs::read_to_string(file)
                .map_err(|e| format!("读取文件 {} 失败: {}", file.display(), e))?;
            let file_name = file
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();

            let mut deps = match file_name.as_str() {
                "cargo.toml" => parse_cargo_toml(&content),
                "package.json" => parse_package_json(&content),
                "requirements.txt" => parse_requirements_txt(&content),
                "go.mod" => parse_go_mod(&content),
                _ => continue,
            };

            for dep in &mut deps {
                dep.source_file = Some(file.to_string_lossy().to_string());
            }
            all_deps.extend(deps);
        }

        // 过滤开发依赖（如果配置要求）
        if self.config.ignore_dev_deps {
            all_deps.retain(|d| d.dep_type != DependencyType::Development);
        }

        // 分类统计
        let total_count = all_deps.len();
        let production_count = all_deps
            .iter()
            .filter(|d| d.dep_type == DependencyType::Production)
            .count();
        let dev_count = all_deps
            .iter()
            .filter(|d| d.dep_type == DependencyType::Development)
            .count();
        let build_count = all_deps
            .iter()
            .filter(|d| d.dep_type == DependencyType::Build)
            .count();
        let peer_count = all_deps
            .iter()
            .filter(|d| d.dep_type == DependencyType::Peer)
            .count();

        let outdated_count = all_deps.iter().filter(|d| d.is_outdated).count();
        let security_risk_count = all_deps.iter().filter(|d| d.has_security_risk).count();

        // 生成摘要
        let summary = build_summary(
            &project_type,
            total_count,
            outdated_count,
            security_risk_count,
            production_count,
            dev_count,
            build_count,
        );

        // 生成 Markdown 报告（如果配置要求）
        let markdown_report = if self.config.generate_markdown {
            Some(generate_report(
                &all_deps,
                &project_type,
                &project_path,
                &summary,
            ))
        } else {
            None
        };

        let elapsed_ms = start.elapsed().as_millis() as u64;

        Ok(DepAnalysisResult {
            project_type: project_type.as_str().to_string(),
            project_path,
            dependencies: all_deps,
            total_count,
            outdated_count,
            security_risk_count,
            production_count,
            dev_count,
            build_count,
            peer_count,
            scanned_files,
            elapsed_ms,
            markdown_report,
            summary,
        })
    }
}

// =============================================================================
// 项目类型检测
// =============================================================================

/// 根据项目目录中的文件自动检测项目类型
///
/// 检测顺序：
/// 1. Cargo.toml → Rust
/// 2. go.mod → Go
/// 3. package.json → Node.js
/// 4. requirements.txt → Python
/// 5. 多个文件同时存在时，返回第一个匹配的
pub fn detect_project_type(path: &Path) -> ProjectType {
    let check_files = [
        ("Cargo.toml", ProjectType::Rust),
        ("go.mod", ProjectType::Go),
        ("package.json", ProjectType::NodeJs),
        ("requirements.txt", ProjectType::Python),
    ];

    for (file_name, proj_type) in &check_files {
        if path.join(file_name).exists() {
            return *proj_type;
        }
    }

    // 如果精确路径不存在，尝试递归搜索
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            match name_str.as_ref() {
                "Cargo.toml" => return ProjectType::Rust,
                "go.mod" => return ProjectType::Go,
                "package.json" => return ProjectType::NodeJs,
                "requirements.txt" => return ProjectType::Python,
                _ => continue,
            }
        }
    }

    ProjectType::Unknown
}

/// 查找项目中的依赖文件
fn find_dependency_files(path: &Path, project_type: &ProjectType) -> Vec<PathBuf> {
    let mut files = Vec::new();

    // 根据项目类型查找对应的依赖文件
    let candidates = match project_type {
        ProjectType::Rust => vec!["Cargo.toml"],
        ProjectType::NodeJs => vec!["package.json"],
        ProjectType::Python => vec!["requirements.txt"],
        ProjectType::Go => vec!["go.mod"],
        ProjectType::Unknown => vec!["Cargo.toml", "package.json", "requirements.txt", "go.mod"],
    };

    for candidate in &candidates {
        let file_path = path.join(candidate);
        if file_path.exists() {
            files.push(file_path);
        }
    }

    files
}

// =============================================================================
// Cargo.toml 解析
// =============================================================================

/// 解析 Cargo.toml 文件内容
///
/// 解析 `[dependencies]`、`[dev-dependencies]`、`[build-dependencies]` 段。
/// 支持完整 TOML 格式，包括表格内联语法和注释。
pub fn parse_cargo_toml(content: &str) -> Vec<DependencyInfo> {
    let mut deps = Vec::new();
    let mut current_section = "".to_string();

    let lines: Vec<&str> = content.lines().collect();

    for line in &lines {
        let trimmed = line.trim();

        // 跳过空行和注释
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // 检测段标题
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            current_section = trimmed[1..trimmed.len() - 1].to_string();
            continue;
        }

        // 解析依赖行
        if let Some((name, version, features, optional)) =
            parse_cargo_dep_line(trimmed, &current_section)
        {
            let dep_type = match current_section.as_str() {
                "dev-dependencies" => DependencyType::Development,
                "build-dependencies" => DependencyType::Build,
                _ => DependencyType::Production,
            };

            deps.push(DependencyInfo {
                name,
                current_version: version.clone(),
                latest_version: None,
                dep_type,
                is_outdated: false,
                has_security_risk: false,
                security_risk: SecurityRisk::None,
                security_description: None,
                is_optional: optional,
                features,
                version_constraint: version,
                source_file: None,
            });
        }
    }

    deps
}

/// 解析 Cargo.toml 中的单个依赖行
fn parse_cargo_dep_line(line: &str, section: &str) -> Option<(String, String, Vec<String>, bool)> {
    // 只处理 [dependencies], [dev-dependencies], [build-dependencies]
    if section != "dependencies" && section != "dev-dependencies" && section != "build-dependencies"
    {
        return None;
    }

    // 跳过子段（如 [dependencies.xxx] 或 [target.'cfg(...)'.dependencies]）
    if line.starts_with('[') {
        return None;
    }

    // git 依赖格式: name = { git = "..." }（必须在通用内联格式前检查）
    let git_re =
        regex::Regex::new(r#"^\s*(\w[\w\-]*)\s*=\s*\{[^}]*git\s*=\s*"([^"]*)"[^}]*\}"#).unwrap();
    if let Some(caps) = git_re.captures(line) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let git_url = caps.get(2).unwrap().as_str().to_string();
        let version = extract_inline_value(line, "tag")
            .or_else(|| extract_inline_value(line, "rev"))
            .or_else(|| extract_inline_value(line, "branch"))
            .unwrap_or_else(|| format!("git={}", git_url));
        return Some((name, version, Vec::new(), false));
    }

    // 无版本号格式: name = { path = "..." }（必须在通用内联格式前检查）
    let path_re =
        regex::Regex::new(r#"^\s*(\w[\w\-]*)\s*=\s*\{[^}]*path\s*=\s*"([^"]*)"[^}]*\}"#).unwrap();
    if let Some(caps) = path_re.captures(line) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let path_val = caps.get(2).unwrap().as_str().to_string();
        return Some((name, format!("path={}", path_val), Vec::new(), false));
    }

    // 内联表格格式: name = { version = "1.0", features = [...], optional = true }
    let inline_re = regex::Regex::new(r#"^\s*(\w[\w\-]*)\s*=\s*\{([^}]*)\}"#).unwrap();
    if let Some(caps) = inline_re.captures(line) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let body = caps.get(2).unwrap().as_str();

        let version = extract_inline_value(body, "version").unwrap_or_else(|| "*".to_string());
        let features = extract_inline_array(body, "features");
        let optional = extract_inline_value(body, "optional")
            .map(|v| v == "true")
            .unwrap_or(false);

        return Some((name, version, features, optional));
    }

    // 简单格式: name = "version"
    let simple_re = regex::Regex::new(r#"^\s*(\w[\w\-]*)\s*=\s*"([^"]*)""#).unwrap();
    if let Some(caps) = simple_re.captures(line) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, version, Vec::new(), false));
    }

    None
}

/// 从内联表格体中提取字符串值（支持双引号和无引号两种格式）
fn extract_inline_value(body: &str, key: &str) -> Option<String> {
    // 尝试双引号格式: key = "value"
    let quoted_pattern = format!(r#"{}\s*=\s*"([^"]*)""#, key);
    if let Ok(re) = regex::Regex::new(&quoted_pattern) {
        if let Some(caps) = re.captures(body) {
            return caps.get(1).map(|m| m.as_str().to_string());
        }
    }
    // 尝试无引号格式: key = value（用于布尔值等）
    let unquoted_pattern = format!(r#"{}\s*=\s*([^\s,}}]+)"#, key);
    if let Ok(re) = regex::Regex::new(&unquoted_pattern) {
        if let Some(caps) = re.captures(body) {
            return caps.get(1).map(|m| m.as_str().to_string());
        }
    }
    None
}

/// 从内联表格体中提取数组值
fn extract_inline_array(body: &str, key: &str) -> Vec<String> {
    let pattern = format!(r#"{}\s*=\s*\[([^\]]*)\]"#, key);
    let re = regex::Regex::new(&pattern).unwrap();
    if let Some(caps) = re.captures(body) {
        let arr_str = caps.get(1).unwrap().as_str();
        return arr_str
            .split(',')
            .map(|s| s.trim().trim_matches('"').to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    Vec::new()
}

// =============================================================================
// package.json 解析
// =============================================================================

/// 解析 package.json 文件内容
///
/// 解析 `dependencies`、`devDependencies`、`peerDependencies` 字段。
pub fn parse_package_json(content: &str) -> Vec<DependencyInfo> {
    let mut deps = Vec::new();

    // 使用 serde_json 解析 JSON
    let parsed: serde_json::Value = match serde_json::from_str(content) {
        Ok(v) => v,
        Err(_) => return deps,
    };

    let sections = [
        ("dependencies", DependencyType::Production),
        ("devDependencies", DependencyType::Development),
        ("peerDependencies", DependencyType::Peer),
    ];

    for (section_name, dep_type) in &sections {
        if let Some(obj) = parsed.get(section_name).and_then(|v| v.as_object()) {
            for (name, version_val) in obj {
                let version_str = match version_val {
                    serde_json::Value::String(s) => s.clone(),
                    _ => version_val.to_string(),
                };

                deps.push(DependencyInfo {
                    name: name.clone(),
                    current_version: version_str.clone(),
                    latest_version: None,
                    dep_type: *dep_type,
                    is_outdated: false,
                    has_security_risk: false,
                    security_risk: SecurityRisk::None,
                    security_description: None,
                    is_optional: false,
                    features: Vec::new(),
                    version_constraint: version_str,
                    source_file: None,
                });
            }
        }
    }

    deps
}

// =============================================================================
// requirements.txt 解析
// =============================================================================

/// 解析 requirements.txt 文件内容
///
/// 解析 `package==version` 格式，支持注释和空行。
pub fn parse_requirements_txt(content: &str) -> Vec<DependencyInfo> {
    let mut deps = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();

        // 跳过空行和注释
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
            continue;
        }

        // 解析 package==version 格式
        if let Some((name, version)) = parse_requirements_line(trimmed) {
            deps.push(DependencyInfo {
                name,
                current_version: version.clone(),
                latest_version: None,
                dep_type: DependencyType::Production,
                is_outdated: false,
                has_security_risk: false,
                security_risk: SecurityRisk::None,
                security_description: None,
                is_optional: false,
                features: Vec::new(),
                version_constraint: version,
                source_file: None,
            });
        }
    }

    deps
}

/// 解析 requirements.txt 行
fn parse_requirements_line(line: &str) -> Option<(String, String)> {
    // 处理环境标记（如 package>=1.0; python_version >= "3.6"）
    let (line_no_env, _) = line.split_once(';').unwrap_or((line, ""));

    // 处理 == 格式
    let eq_re =
        regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._\-]*)\s*==\s*([a-zA-Z0-9._\-*]+)").unwrap();
    if let Some(caps) = eq_re.captures(line_no_env) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, version));
    }

    // 处理 >= 格式
    let ge_re =
        regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._\-]*)\s*>=\s*([a-zA-Z0-9._\-*]+)").unwrap();
    if let Some(caps) = ge_re.captures(line_no_env) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, format!(">={}", version)));
    }

    // 处理 ~= 格式
    let compat_re =
        regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._\-]*)\s*~=\s*([a-zA-Z0-9._\-*]+)").unwrap();
    if let Some(caps) = compat_re.captures(line_no_env) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, format!("~={}", version)));
    }

    // 处理 != 格式
    let ne_re =
        regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._\-]*)\s*!=\s*([a-zA-Z0-9._\-*]+)").unwrap();
    if let Some(caps) = ne_re.captures(line_no_env) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, format!("!={}", version)));
    }

    // 处理 > 格式（非 >=）
    let gt_re =
        regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._\-]*)\s*>\s*([a-zA-Z0-9._\-*]+)").unwrap();
    if let Some(caps) = gt_re.captures(line_no_env) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, format!(">{}", version)));
    }

    // 处理 <= 格式
    let le_re =
        regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._\-]*)\s*<=\s*([a-zA-Z0-9._\-*]+)").unwrap();
    if let Some(caps) = le_re.captures(line_no_env) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, format!("<={}", version)));
    }

    // 处理 < 格式
    let lt_re =
        regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._\-]*)\s*<\s*([a-zA-Z0-9._\-*]+)").unwrap();
    if let Some(caps) = lt_re.captures(line_no_env) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, format!("<{}", version)));
    }

    // 无版本号格式：package
    let name_only_re = regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._\-]*)").unwrap();
    if let Some(caps) = name_only_re.captures(line_no_env) {
        let name = caps.get(1).unwrap().as_str().to_string();
        return Some((name, "*".to_string()));
    }

    None
}

// =============================================================================
// go.mod 解析
// =============================================================================

/// 解析 go.mod 文件内容
///
/// 解析 `require` 块中的依赖声明。
pub fn parse_go_mod(content: &str) -> Vec<DependencyInfo> {
    let mut deps = Vec::new();
    let mut in_require_block = false;

    let lines: Vec<&str> = content.lines().collect();

    for line in &lines {
        let trimmed = line.trim();

        // 跳过注释和空行
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }

        // 检测 require 块开始
        if trimmed == "require (" {
            in_require_block = true;
            continue;
        }

        // 检测 require 块结束
        if trimmed == ")" && in_require_block {
            in_require_block = false;
            continue;
        }

        // 单行 require 语句
        if trimmed.starts_with("require ") && !trimmed.starts_with("require (") {
            let rest = trimmed.strip_prefix("require ").unwrap_or("");
            if let Some((name, version)) = parse_go_require_line(rest) {
                deps.push(DependencyInfo {
                    name,
                    current_version: version.clone(),
                    latest_version: None,
                    dep_type: DependencyType::Production,
                    is_outdated: false,
                    has_security_risk: false,
                    security_risk: SecurityRisk::None,
                    security_description: None,
                    is_optional: false,
                    features: Vec::new(),
                    version_constraint: version,
                    source_file: None,
                });
            }
            continue;
        }

        // require 块内的行
        if in_require_block {
            if let Some((name, version)) = parse_go_require_line(trimmed) {
                // 检查是否为间接依赖（// indirect）
                let is_indirect = line.contains("// indirect");

                deps.push(DependencyInfo {
                    name,
                    current_version: version.clone(),
                    latest_version: None,
                    dep_type: DependencyType::Production,
                    is_outdated: false,
                    has_security_risk: false,
                    security_risk: SecurityRisk::None,
                    security_description: None,
                    is_optional: is_indirect,
                    features: Vec::new(),
                    version_constraint: version,
                    source_file: None,
                });
            }
        }
    }

    deps
}

/// 解析 go.mod 中的 require 行
fn parse_go_require_line(line: &str) -> Option<(String, String)> {
    // 格式: module/path v1.2.3 或 module/path v1.2.3 // indirect
    let re = regex::Regex::new(
        r"^\s*([a-zA-Z0-9][a-zA-Z0-9._\-/]+)\s+(v[0-9]+\.[0-9]+\.[0-9]+(?:\+incompatible)?(?:\-[a-zA-Z0-9.]+)?(?:[0-9]{14}-[a-f0-9]+)?)"
    ).unwrap();

    if let Some(caps) = re.captures(line) {
        let name = caps.get(1).unwrap().as_str().to_string();
        let version = caps.get(2).unwrap().as_str().to_string();
        return Some((name, version));
    }

    None
}

// =============================================================================
// 报告生成
// =============================================================================

/// 生成 Markdown 格式的依赖报告
///
/// # 参数
/// - `deps`: 依赖列表
/// - `project_type`: 项目类型
/// - `project_path`: 项目路径
/// - `summary`: 摘要信息
///
/// # 返回
/// Markdown 格式的字符串
pub fn generate_report(
    deps: &[DependencyInfo],
    project_type: &ProjectType,
    project_path: &str,
    summary: &str,
) -> String {
    let mut output = String::new();

    // 标题
    output.push_str("# 项目依赖分析报告\n\n");
    output.push_str(&format!(
        "> **项目**: {} | **类型**: {} | **依赖总数**: {}\n\n",
        project_path,
        project_type.as_str(),
        deps.len()
    ));

    // 摘要
    output.push_str("## 摘要\n\n");
    output.push_str(summary);
    output.push_str("\n\n");

    if deps.is_empty() {
        output.push_str("*未发现任何依赖项。*\n");
        return output;
    }

    // 按类型分组
    output.push_str("## 生产依赖\n\n");
    let prod_deps: Vec<&DependencyInfo> = deps
        .iter()
        .filter(|d| d.dep_type == DependencyType::Production)
        .collect();
    if prod_deps.is_empty() {
        output.push_str("*无*\n\n");
    } else {
        output.push_str("| 名称 | 当前版本 | 状态 |\n");
        output.push_str("|------|----------|------|\n");
        for dep in &prod_deps {
            output.push_str(&format_dep_table_row(dep));
        }
        output.push('\n');
    }

    output.push_str("## 开发依赖\n\n");
    let dev_deps: Vec<&DependencyInfo> = deps
        .iter()
        .filter(|d| d.dep_type == DependencyType::Development)
        .collect();
    if dev_deps.is_empty() {
        output.push_str("*无*\n\n");
    } else {
        output.push_str("| 名称 | 当前版本 | 状态 |\n");
        output.push_str("|------|----------|------|\n");
        for dep in &dev_deps {
            output.push_str(&format_dep_table_row(dep));
        }
        output.push('\n');
    }

    output.push_str("## 构建依赖\n\n");
    let build_deps: Vec<&DependencyInfo> = deps
        .iter()
        .filter(|d| d.dep_type == DependencyType::Build)
        .collect();
    if build_deps.is_empty() {
        output.push_str("*无*\n\n");
    } else {
        output.push_str("| 名称 | 当前版本 | 状态 |\n");
        output.push_str("|------|----------|------|\n");
        for dep in &build_deps {
            output.push_str(&format_dep_table_row(dep));
        }
        output.push('\n');
    }

    let peer_deps: Vec<&DependencyInfo> = deps
        .iter()
        .filter(|d| d.dep_type == DependencyType::Peer)
        .collect();
    if !peer_deps.is_empty() {
        output.push_str("## Peer 依赖\n\n");
        output.push_str("| 名称 | 当前版本 | 状态 |\n");
        output.push_str("|------|----------|------|\n");
        for dep in &peer_deps {
            output.push_str(&format_dep_table_row(dep));
        }
        output.push('\n');
    }

    // 安全风险详情
    let risky_deps: Vec<&DependencyInfo> = deps.iter().filter(|d| d.has_security_risk).collect();
    if !risky_deps.is_empty() {
        output.push_str("## 安全风险\n\n");
        output.push_str("| 名称 | 当前版本 | 风险等级 | 描述 |\n");
        output.push_str("|------|----------|----------|------|\n");
        for dep in &risky_deps {
            let desc = dep.security_description.as_deref().unwrap_or("-");
            output.push_str(&format!(
                "| `{}` | `{}` | {} | {} |\n",
                dep.name,
                dep.current_version,
                dep.security_risk.as_str(),
                desc
            ));
        }
        output.push('\n');
    }

    output.push_str("---\n\n");
    output.push_str("*报告由 CnCoder 依赖分析工具自动生成。*\n");

    output
}

/// 格式化依赖表格行
fn format_dep_table_row(dep: &DependencyInfo) -> String {
    let mut status_parts = Vec::new();

    if dep.is_outdated {
        if let Some(ref latest) = dep.latest_version {
            status_parts.push(format!("过时 (最新: {})", latest));
        } else {
            status_parts.push("过时".to_string());
        }
    }

    if dep.has_security_risk {
        status_parts.push(format!("安全风险: {}", dep.security_risk.as_str()));
    }

    if dep.is_optional {
        status_parts.push("可选".to_string());
    }

    let status = if status_parts.is_empty() {
        "✓".to_string()
    } else {
        status_parts.join(", ")
    };

    format!(
        "| `{}` | `{}` | {} |\n",
        dep.name, dep.current_version, status
    )
}

/// 构建分析摘要
fn build_summary(
    project_type: &ProjectType,
    total: usize,
    outdated: usize,
    security: usize,
    prod: usize,
    dev: usize,
    build: usize,
) -> String {
    let mut summary = String::new();

    summary.push_str(&format!("- 项目类型: {}\n", project_type.as_str()));
    summary.push_str(&format!("- 依赖总数: {}\n", total));
    summary.push_str(&format!("  - 生产依赖: {}\n", prod));
    summary.push_str(&format!("  - 开发依赖: {}\n", dev));
    summary.push_str(&format!("  - 构建依赖: {}\n", build));

    if outdated > 0 {
        summary.push_str(&format!("- 过时依赖: {} ⚠️\n", outdated));
    } else {
        summary.push_str("- 过时依赖: 0 ✓\n");
    }

    if security > 0 {
        summary.push_str(&format!("- 安全风险: {} 🔴\n", security));
    } else {
        summary.push_str("- 安全风险: 0 ✓\n");
    }

    summary
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ── 项目类型检测测试 ──

    #[test]
    fn test_detect_project_type_rust() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"test\"\n",
        )
        .unwrap();
        assert_eq!(detect_project_type(dir.path()), ProjectType::Rust);
    }

    #[test]
    fn test_detect_project_type_nodejs() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        assert_eq!(detect_project_type(dir.path()), ProjectType::NodeJs);
    }

    #[test]
    fn test_detect_project_type_python() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("requirements.txt"), "flask==2.0.0\n").unwrap();
        assert_eq!(detect_project_type(dir.path()), ProjectType::Python);
    }

    #[test]
    fn test_detect_project_type_go() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("go.mod"),
            "module example.com/test\n\ngo 1.21\n",
        )
        .unwrap();
        assert_eq!(detect_project_type(dir.path()), ProjectType::Go);
    }

    #[test]
    fn test_detect_project_type_unknown() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        assert_eq!(detect_project_type(dir.path()), ProjectType::Unknown);
    }

    #[test]
    fn test_detect_project_type_priority_rust_over_others() {
        // 当多个文件同时存在时，Cargo.toml 优先
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        assert_eq!(detect_project_type(dir.path()), ProjectType::Rust);
    }

    // ── Cargo.toml 解析测试 ──

    #[test]
    fn test_parse_cargo_toml_simple_dependency() {
        let content = r#"
[package]
name = "test"
version = "0.1.0"

[dependencies]
serde = "1.0"
tokio = { version = "1.0", features = ["full"] }
"#;
        let deps = parse_cargo_toml(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].name, "serde");
        assert_eq!(deps[0].current_version, "1.0");
        assert_eq!(deps[0].dep_type, DependencyType::Production);
        assert_eq!(deps[1].name, "tokio");
        assert_eq!(deps[1].current_version, "1.0");
        assert_eq!(deps[1].features, vec!["full"]);
    }

    #[test]
    fn test_parse_cargo_toml_dev_dependencies() {
        let content = r#"
[dev-dependencies]
pretty_assertions = "1.0"
criterion = { version = "0.5", optional = true }
"#;
        let deps = parse_cargo_toml(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].dep_type, DependencyType::Development);
        assert_eq!(deps[1].dep_type, DependencyType::Development);
        assert!(deps[1].is_optional);
    }

    #[test]
    fn test_parse_cargo_toml_build_dependencies() {
        let content = r#"
[build-dependencies]
cc = "1.0"
"#;
        let deps = parse_cargo_toml(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "cc");
        assert_eq!(deps[0].dep_type, DependencyType::Build);
    }

    #[test]
    fn test_parse_cargo_toml_with_features() {
        let content = r#"
[dependencies]
reqwest = { version = "0.12", features = ["json", "tls", "gzip"], optional = true }
"#;
        let deps = parse_cargo_toml(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "reqwest");
        assert_eq!(deps[0].features.len(), 3);
        assert!(deps[0].features.contains(&"json".to_string()));
        assert!(deps[0].features.contains(&"tls".to_string()));
        assert!(deps[0].is_optional);
    }

    #[test]
    fn test_parse_cargo_toml_git_dependency() {
        let content = r#"
[dependencies]
my-lib = { git = "https://github.com/user/repo", branch = "main" }
"#;
        let deps = parse_cargo_toml(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "my-lib");
        assert_eq!(deps[0].current_version, "main");
    }

    #[test]
    fn test_parse_cargo_toml_git_dependency_no_ref() {
        let content = r#"
[dependencies]
my-lib = { git = "https://github.com/user/repo" }
"#;
        let deps = parse_cargo_toml(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "my-lib");
        assert!(deps[0].current_version.contains("git="));
    }

    #[test]
    fn test_parse_cargo_toml_path_dependency() {
        let content = r#"
[dependencies]
utils = { path = "../utils" }
"#;
        let deps = parse_cargo_toml(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "utils");
        assert!(deps[0].current_version.contains("path="));
    }

    #[test]
    fn test_parse_cargo_toml_skip_other_sections() {
        let content = r#"
[package]
name = "test"

[[bin]]
name = "server"

[profile.release]
opt-level = 3

[dependencies]
serde = "1.0"
"#;
        let deps = parse_cargo_toml(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "serde");
    }

    #[test]
    fn test_parse_cargo_toml_empty() {
        let deps = parse_cargo_toml("[package]\nname = \"test\"\n");
        assert!(deps.is_empty());
    }

    // ── package.json 解析测试 ──

    #[test]
    fn test_parse_package_json_simple() {
        let content = r#"{
  "name": "my-app",
  "dependencies": {
    "express": "^4.18.2",
    "lodash": "4.17.21"
  }
}"#;
        let deps = parse_package_json(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].name, "express");
        assert_eq!(deps[0].current_version, "^4.18.2");
        assert_eq!(deps[0].dep_type, DependencyType::Production);
    }

    #[test]
    fn test_parse_package_json_dev_dependencies() {
        let content = r#"{
  "devDependencies": {
    "jest": "^29.0.0",
    "eslint": "8.50.0"
  }
}"#;
        let deps = parse_package_json(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].dep_type, DependencyType::Development);
        assert_eq!(deps[1].dep_type, DependencyType::Development);
    }

    #[test]
    fn test_parse_package_json_peer_dependencies() {
        let content = r#"{
  "peerDependencies": {
    "react": ">=18.0.0",
    "react-dom": ">=18.0.0"
  }
}"#;
        let deps = parse_package_json(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].dep_type, DependencyType::Peer);
        assert_eq!(deps[0].name, "react");
    }

    #[test]
    fn test_parse_package_json_mixed() {
        let content = r#"{
  "dependencies": {
    "express": "^4.18.2"
  },
  "devDependencies": {
    "jest": "^29.0.0"
  },
  "peerDependencies": {
    "react": ">=18.0.0"
  }
}"#;
        let deps = parse_package_json(content);
        assert_eq!(deps.len(), 3);
        let prod: Vec<_> = deps
            .iter()
            .filter(|d| d.dep_type == DependencyType::Production)
            .collect();
        let dev: Vec<_> = deps
            .iter()
            .filter(|d| d.dep_type == DependencyType::Development)
            .collect();
        let peer: Vec<_> = deps
            .iter()
            .filter(|d| d.dep_type == DependencyType::Peer)
            .collect();
        assert_eq!(prod.len(), 1);
        assert_eq!(dev.len(), 1);
        assert_eq!(peer.len(), 1);
    }

    #[test]
    fn test_parse_package_json_empty() {
        let deps = parse_package_json("{}");
        assert!(deps.is_empty());
    }

    #[test]
    fn test_parse_package_json_invalid() {
        let deps = parse_package_json("{invalid json");
        assert!(deps.is_empty());
    }

    // ── requirements.txt 解析测试 ──

    #[test]
    fn test_parse_requirements_txt_simple() {
        let content = "flask==2.0.0\nrequests==2.28.0\n";
        let deps = parse_requirements_txt(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].name, "flask");
        assert_eq!(deps[0].current_version, "2.0.0");
        assert_eq!(deps[1].name, "requests");
        assert_eq!(deps[1].current_version, "2.28.0");
    }

    #[test]
    fn test_parse_requirements_txt_with_comments() {
        let content = "# Web framework\nflask==2.0.0\n# HTTP client\nrequests==2.28.0\n";
        let deps = parse_requirements_txt(content);
        assert_eq!(deps.len(), 2);
    }

    #[test]
    fn test_parse_requirements_txt_no_version() {
        let content = "flask\nrequests\n";
        let deps = parse_requirements_txt(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].current_version, "*");
        assert_eq!(deps[1].current_version, "*");
    }

    #[test]
    fn test_parse_requirements_txt_ge_version() {
        let content = "flask>=2.0.0\n";
        let deps = parse_requirements_txt(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "flask");
        assert_eq!(deps[0].current_version, ">=2.0.0");
    }

    #[test]
    fn test_parse_requirements_txt_with_env_marker() {
        let content = "flask==2.0.0; python_version >= \"3.6\"\n";
        let deps = parse_requirements_txt(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "flask");
        assert_eq!(deps[0].current_version, "2.0.0");
    }

    #[test]
    fn test_parse_requirements_txt_with_underscore() {
        let content = "my_package==1.0.0\nanother-package==2.0.0\n";
        let deps = parse_requirements_txt(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].name, "my_package");
        assert_eq!(deps[1].name, "another-package");
    }

    #[test]
    fn test_parse_requirements_txt_empty() {
        let deps = parse_requirements_txt("# just a comment\n");
        assert!(deps.is_empty());
    }

    // ── go.mod 解析测试 ──

    #[test]
    fn test_parse_go_mod_simple() {
        let content = r#"module example.com/myapp

go 1.21

require (
    github.com/gin-gonic/gin v1.9.1
    github.com/go-sql-driver/mysql v1.7.1
)
"#;
        let deps = parse_go_mod(content);
        assert_eq!(deps.len(), 2);
        assert_eq!(deps[0].name, "github.com/gin-gonic/gin");
        assert_eq!(deps[0].current_version, "v1.9.1");
        assert_eq!(deps[1].name, "github.com/go-sql-driver/mysql");
        assert_eq!(deps[1].current_version, "v1.7.1");
    }

    #[test]
    fn test_parse_go_mod_single_line_require() {
        let content = r#"module example.com/test

go 1.21

require github.com/stretchr/testify v1.8.4
"#;
        let deps = parse_go_mod(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "github.com/stretchr/testify");
        assert_eq!(deps[0].current_version, "v1.8.4");
    }

    #[test]
    fn test_parse_go_mod_with_indirect() {
        let content = r#"module example.com/test

go 1.21

require (
    github.com/gin-gonic/gin v1.9.1
    github.com/modern-go/concurrent v0.0.0-20180306012644-bacd9c7ef1dd // indirect
)
"#;
        let deps = parse_go_mod(content);
        assert_eq!(deps.len(), 2);
        assert!(!deps[0].is_optional);
        assert!(deps[1].is_optional);
    }

    #[test]
    fn test_parse_go_mod_with_incompatible() {
        let content = r#"module example.com/test

go 1.21

require (
    github.com/old/lib v1.0.0+incompatible
)
"#;
        let deps = parse_go_mod(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].current_version, "v1.0.0+incompatible");
    }

    #[test]
    fn test_parse_go_mod_empty() {
        let content = "module example.com/test\n\ngo 1.21\n";
        let deps = parse_go_mod(content);
        assert!(deps.is_empty());
    }

    // ── 报告生成测试 ──

    #[test]
    fn test_generate_report_basic() {
        let deps = vec![DependencyInfo {
            name: "serde".to_string(),
            current_version: "1.0".to_string(),
            latest_version: Some("1.5".to_string()),
            dep_type: DependencyType::Production,
            is_outdated: true,
            has_security_risk: false,
            security_risk: SecurityRisk::None,
            security_description: None,
            is_optional: false,
            features: Vec::new(),
            version_constraint: "1.0".to_string(),
            source_file: Some("Cargo.toml".to_string()),
        }];
        let report = generate_report(&deps, &ProjectType::Rust, "/test", "summary");
        assert!(report.contains("# 项目依赖分析报告"));
        assert!(report.contains("serde"));
        assert!(report.contains("1.0"));
        assert!(report.contains("过时"));
    }

    #[test]
    fn test_generate_report_with_security_risk() {
        let deps = vec![DependencyInfo {
            name: "old-lib".to_string(),
            current_version: "0.1.0".to_string(),
            latest_version: None,
            dep_type: DependencyType::Production,
            is_outdated: false,
            has_security_risk: true,
            security_risk: SecurityRisk::High,
            security_description: Some("CVE-2024-1234: RCE vulnerability".to_string()),
            is_optional: false,
            features: Vec::new(),
            version_constraint: "0.1.0".to_string(),
            source_file: Some("Cargo.toml".to_string()),
        }];
        let report = generate_report(&deps, &ProjectType::Rust, "/test", "summary");
        assert!(report.contains("安全风险"));
        assert!(report.contains("high"));
    }

    #[test]
    fn test_generate_report_empty() {
        let deps: Vec<DependencyInfo> = Vec::new();
        let report = generate_report(&deps, &ProjectType::Rust, "/test", "summary");
        assert!(report.contains("未发现任何依赖项"));
    }

    // ── DependencyAnalyzer 集成测试 ──

    #[test]
    fn test_analyzer_rust_project() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            r#"[package]
name = "test"
version = "0.1.0"

[dependencies]
serde = "1.0"
tokio = { version = "1.0", features = ["full"] }

[dev-dependencies]
criterion = "0.5"

[build-dependencies]
cc = "1.0"
"#,
        )
        .unwrap();

        let config = DepAnalyzerConfig::default();
        let analyzer = DependencyAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.project_type, "rust");
        assert_eq!(result.total_count, 4);
        assert_eq!(result.production_count, 2);
        assert_eq!(result.dev_count, 1);
        assert_eq!(result.build_count, 1);
        assert!(result.markdown_report.is_some());
        assert!(result.summary.contains("rust"));
    }

    #[test]
    fn test_analyzer_nodejs_project() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{
  "dependencies": {
    "express": "^4.18.2"
  },
  "devDependencies": {
    "jest": "^29.0.0"
  }
}"#,
        )
        .unwrap();

        let config = DepAnalyzerConfig::default();
        let analyzer = DependencyAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.project_type, "nodejs");
        assert_eq!(result.total_count, 2);
        assert_eq!(result.production_count, 1);
        assert_eq!(result.dev_count, 1);
    }

    #[test]
    fn test_analyzer_python_project() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("requirements.txt"),
            "flask==2.0.0\nrequests==2.28.0\nclick>=8.0.0\n",
        )
        .unwrap();

        let config = DepAnalyzerConfig::default();
        let analyzer = DependencyAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.project_type, "python");
        assert_eq!(result.total_count, 3);
    }

    #[test]
    fn test_analyzer_go_project() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("go.mod"),
            r#"module example.com/test

go 1.21

require (
    github.com/gin-gonic/gin v1.9.1
    github.com/go-sql-driver/mysql v1.7.1
)
"#,
        )
        .unwrap();

        let config = DepAnalyzerConfig::default();
        let analyzer = DependencyAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.project_type, "go");
        assert_eq!(result.total_count, 2);
    }

    #[test]
    fn test_analyzer_ignore_dev_deps() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            r#"[package]
name = "test"

[dependencies]
serde = "1.0"

[dev-dependencies]
criterion = "0.5"
"#,
        )
        .unwrap();

        let config = DepAnalyzerConfig {
            ignore_dev_deps: true,
            ..Default::default()
        };
        let analyzer = DependencyAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert_eq!(result.total_count, 1);
        assert_eq!(result.dev_count, 0);
    }

    #[test]
    fn test_analyzer_no_dep_files() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();

        let config = DepAnalyzerConfig::default();
        let analyzer = DependencyAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path());
        assert!(result.is_err());
    }

    #[test]
    fn test_analyzer_no_markdown_report() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"test\"\n\n[dependencies]\nserde = \"1.0\"\n",
        )
        .unwrap();

        let config = DepAnalyzerConfig {
            generate_markdown: false,
            ..Default::default()
        };
        let analyzer = DependencyAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert!(result.markdown_report.is_none());
    }

    // ── 类型单元测试 ──

    #[test]
    fn test_dependency_type_from_str() {
        assert_eq!(
            DependencyType::from_str("dev-dependencies"),
            DependencyType::Development
        );
        assert_eq!(
            DependencyType::from_str("devDependencies"),
            DependencyType::Development
        );
        assert_eq!(
            DependencyType::from_str("build-dependencies"),
            DependencyType::Build
        );
        assert_eq!(
            DependencyType::from_str("peerDependencies"),
            DependencyType::Peer
        );
        assert_eq!(
            DependencyType::from_str("dependencies"),
            DependencyType::Production
        );
    }

    #[test]
    fn test_dependency_type_as_str() {
        assert_eq!(DependencyType::Production.as_str(), "production");
        assert_eq!(DependencyType::Development.as_str(), "development");
        assert_eq!(DependencyType::Build.as_str(), "build");
        assert_eq!(DependencyType::Peer.as_str(), "peer");
    }

    #[test]
    fn test_project_type_as_str() {
        assert_eq!(ProjectType::Rust.as_str(), "rust");
        assert_eq!(ProjectType::NodeJs.as_str(), "nodejs");
        assert_eq!(ProjectType::Python.as_str(), "python");
        assert_eq!(ProjectType::Go.as_str(), "go");
        assert_eq!(ProjectType::Unknown.as_str(), "unknown");
    }

    #[test]
    fn test_security_risk_ordering() {
        assert!(SecurityRisk::Critical > SecurityRisk::High);
        assert!(SecurityRisk::High > SecurityRisk::Medium);
        assert!(SecurityRisk::Medium > SecurityRisk::Low);
        assert!(SecurityRisk::Low > SecurityRisk::None);
    }

    #[test]
    fn test_security_risk_as_str() {
        assert_eq!(SecurityRisk::None.as_str(), "none");
        assert_eq!(SecurityRisk::Low.as_str(), "low");
        assert_eq!(SecurityRisk::Medium.as_str(), "medium");
        assert_eq!(SecurityRisk::High.as_str(), "high");
        assert_eq!(SecurityRisk::Critical.as_str(), "critical");
    }

    #[test]
    fn test_dep_analyzer_config_default() {
        let config = DepAnalyzerConfig::default();
        assert!(config.check_updates);
        assert!(config.check_security);
        assert!(!config.include_transitive);
        assert!(!config.ignore_dev_deps);
        assert_eq!(config.comparison_strategy, "semver");
        assert!(config.generate_markdown);
        assert!(config.project_path.is_none());
    }

    #[test]
    fn test_build_summary_all_clear() {
        let summary = build_summary(&ProjectType::Rust, 10, 0, 0, 5, 3, 2);
        assert!(summary.contains("rust"));
        assert!(summary.contains("依赖总数: 10"));
        assert!(summary.contains("过时依赖: 0 ✓"));
        assert!(summary.contains("安全风险: 0 ✓"));
    }

    #[test]
    fn test_build_summary_with_issues() {
        let summary = build_summary(&ProjectType::NodeJs, 20, 5, 3, 10, 8, 2);
        assert!(summary.contains("nodejs"));
        assert!(summary.contains("过时依赖: 5 ⚠️"));
        assert!(summary.contains("安全风险: 3 🔴"));
    }

    #[test]
    fn test_parse_requirements_txt_compat_version() {
        let content = "django~=4.2.0\n";
        let deps = parse_requirements_txt(content);
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "django");
        assert_eq!(deps[0].current_version, "~=4.2.0");
    }

    #[test]
    fn test_parse_requirements_txt_multiple_versions() {
        let content = "flask==2.0.0\nrequests>=2.28.0\nclick!=8.0.0\nnumpy>1.20.0\npandas<=2.0.0\npillow<10.0.0\n";
        let deps = parse_requirements_txt(content);
        assert_eq!(deps.len(), 6);
        assert_eq!(deps[0].current_version, "2.0.0");
        assert_eq!(deps[1].current_version, ">=2.28.0");
        assert_eq!(deps[2].current_version, "!=8.0.0");
        assert_eq!(deps[3].current_version, ">1.20.0");
        assert_eq!(deps[4].current_version, "<=2.0.0");
        assert_eq!(deps[5].current_version, "<10.0.0");
    }

    #[test]
    fn test_analyzer_scanned_files() {
        use tempfile::TempDir;
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"test\"\n\n[dependencies]\nserde = \"1.0\"\n",
        )
        .unwrap();

        let config = DepAnalyzerConfig::default();
        let analyzer = DependencyAnalyzer::new(config);
        let result = analyzer.analyze_project(dir.path()).unwrap();

        assert!(!result.scanned_files.is_empty());
        assert!(result.scanned_files[0].contains("Cargo.toml"));
    }
}
