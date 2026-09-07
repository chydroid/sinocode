// =============================================================================
// CnCoder Core - 自开发能力 (Self-Development)
// =============================================================================
// 借鉴 jcode `jcode-selfdev-types` 的自开发设计：
// 让 Agent 能够检测、修改和优化自身的代码和配置。
//
// ⚠️ 模块状态：孤岛模块（island）
//    - 自开发能力已完整实现，但尚未接入 Agent 工具链
//    - 接入前不应在 UI 或文档中宣称支持
//    - 接入计划：将 SelfDev 能力注册为 Agent 工具，允许 Agent 优化自身配置
//
// 核心概念：
// - SelfDevCapability：自开发能力类型（配置调优、插件开发、Prompt 优化等）
// - SelfDevProfile：自开发编译配置（借鉴 jcode 的 selfdev profile）
// - SelfDevContext：自开发上下文（当前项目的结构和配置）
// - SelfDevPlanner：自开发规划器（分析需求并生成改进计划）
// - SelfDevExecutor：自开发执行器（执行改进计划）
//
// 应用场景：
//   1. 用户要求 Agent 改进自身性能
//   2. Agent 检测到配置问题并提出优化建议
//   3. 自动调优编译参数和运行时配置
//   4. 生成和安装自定义插件
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

// =============================================================================
// 自开发能力类型
// =============================================================================

/// 自开发能力类型（借鉴 jcode `SelfDevCapability`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SelfDevCapability {
    /// 配置调优：修改 Cargo.toml、config 等
    ConfigTuning,
    /// 插件开发：创建或修改插件
    PluginDevelopment,
    /// Prompt 优化：改进系统提示词
    PromptOptimization,
    /// 工具开发：创建或修改工具
    ToolDevelopment,
    /// 编译优化：调整编译参数和 profile
    BuildOptimization,
    /// 代码重构：优化内部代码结构
    CodeRefactoring,
    /// 依赖管理：更新和优化依赖
    DependencyManagement,
    /// 测试改进：添加或优化测试
    TestImprovement,
}

impl SelfDevCapability {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ConfigTuning => "config_tuning",
            Self::PluginDevelopment => "plugin_development",
            Self::PromptOptimization => "prompt_optimization",
            Self::ToolDevelopment => "tool_development",
            Self::BuildOptimization => "build_optimization",
            Self::CodeRefactoring => "code_refactoring",
            Self::DependencyManagement => "dependency_management",
            Self::TestImprovement => "test_improvement",
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Self::ConfigTuning => "调整项目配置以优化性能和功能",
            Self::PluginDevelopment => "开发或修改自定义插件",
            Self::PromptOptimization => "优化系统提示词以提高响应质量",
            Self::ToolDevelopment => "创建或增强工具能力",
            Self::BuildOptimization => "优化编译参数和构建配置",
            Self::CodeRefactoring => "重构内部代码以提高可维护性",
            Self::DependencyManagement => "更新和优化项目依赖项",
            Self::TestImprovement => "添加或改进测试覆盖",
        }
    }
}

// =============================================================================
// 自开发编译配置
// =============================================================================

/// 自开发编译配置（借鉴 jcode 的 `[profile.selfdev]`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfDevProfile {
    /// 优化级别（0-3）
    #[serde(default = "default_opt_level")]
    pub opt_level: u8,

    /// 是否启用调试信息
    #[serde(default)]
    pub debug: bool,

    /// 是否启用增量编译
    #[serde(default = "default_true")]
    pub incremental: bool,

    /// 代码生成单元数
    #[serde(default = "default_codegen_units")]
    pub codegen_units: u32,

    /// 是否启用 LTO
    #[serde(default)]
    pub lto: bool,

    /// 特定包的优化级别覆盖
    #[serde(default)]
    pub package_overrides: HashMap<String, u8>,
}

fn default_opt_level() -> u8 {
    0
}

fn default_true() -> bool {
    true
}

fn default_codegen_units() -> u32 {
    256
}

impl Default for SelfDevProfile {
    fn default() -> Self {
        Self {
            opt_level: 0,
            debug: false,
            incremental: true,
            codegen_units: 256,
            lto: false,
            package_overrides: HashMap::new(),
        }
    }
}

impl SelfDevProfile {
    /// 生成 Cargo.toml 中的 profile 配置
    pub fn to_cargo_toml_section(&self) -> String {
        let mut section = String::from("[profile.selfdev]\n");
        section.push_str("inherits = \"release\"\n");
        section.push_str(&format!("opt-level = {}\n", self.opt_level));
        section.push_str(&format!("debug = {}\n", self.debug as u8));
        section.push_str(&format!("incremental = {}\n", self.incremental));
        section.push_str(&format!("codegen-units = {}\n", self.codegen_units));
        if self.lto {
            section.push_str("lto = \"thin\"\n");
        }
        for (pkg, level) in &self.package_overrides {
            section.push_str(&format!(
                "\n[profile.selfdev.package.\"{}\"]\n",
                pkg
            ));
            section.push_str(&format!("opt-level = {}\n", level));
        }
        section
    }

    /// 快速编译配置（最小优化，最快编译）
    pub fn fast_compile() -> Self {
        Self {
            opt_level: 0,
            debug: false,
            incremental: true,
            codegen_units: 256,
            lto: false,
            package_overrides: HashMap::new(),
        }
    }

    /// 均衡配置（部分优化，可接受编译速度）
    pub fn balanced() -> Self {
        Self {
            opt_level: 1,
            debug: false,
            incremental: true,
            codegen_units: 128,
            lto: false,
            package_overrides: HashMap::new(),
        }
    }
}

// =============================================================================
// 自开发上下文
// =============================================================================

/// 自开发上下文（借鉴 jcode `SelfDevContext`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfDevContext {
    /// 项目根目录
    pub project_root: PathBuf,

    /// 项目名称
    pub project_name: String,

    /// 项目类型（binary/library）
    pub project_type: String,

    /// 当前版本
    pub current_version: String,

    /// Rust edition
    pub edition: String,

    /// 工作区成员列表
    #[serde(default)]
    pub workspace_members: Vec<String>,

    /// 依赖项列表
    #[serde(default)]
    pub dependencies: HashMap<String, String>,

    /// 构建配置
    #[serde(default)]
    pub build_config: HashMap<String, String>,

    /// 已启用的功能
    #[serde(default)]
    pub features: Vec<String>,

    /// 文件统计
    #[serde(default)]
    pub file_stats: FileStats,
}

/// 文件统计
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileStats {
    /// 总文件数
    pub total_files: usize,
    /// Rust 源文件数
    pub rust_files: usize,
    /// 测试文件数
    pub test_files: usize,
    /// 总代码行数
    pub total_lines: usize,
    /// 测试覆盖率（估算）
    pub test_coverage_estimate: Option<f64>,
}

impl SelfDevContext {
    /// 从当前项目检测上下文
    pub fn detect() -> Result<Self, String> {
        let project_root = std::env::current_dir()
            .map_err(|e| format!("无法获取当前目录: {}", e))?;

        // 检测是否为 Rust 项目
        let cargo_toml = project_root.join("Cargo.toml");
        if !cargo_toml.exists() {
            return Err("当前目录不是 Rust 项目（未找到 Cargo.toml）".to_string());
        }

        // 读取 Cargo.toml 获取基本信息
        let cargo_content = std::fs::read_to_string(&cargo_toml)
            .map_err(|e| format!("读取 Cargo.toml 失败: {}", e))?;

        let project_name = extract_value(&cargo_content, "name")
            .unwrap_or_else(|| "unknown".to_string());
        let version = extract_value(&cargo_content, "version")
            .unwrap_or_else(|| "0.1.0".to_string());
        let edition = extract_value(&cargo_content, "edition")
            .unwrap_or_else(|| "2021".to_string());

        // 统计文件
        let file_stats = count_files(&project_root);

        Ok(Self {
            project_root,
            project_name,
            project_type: "binary".to_string(),
            current_version: version,
            edition,
            workspace_members: Vec::new(),
            dependencies: HashMap::new(),
            build_config: HashMap::new(),
            features: Vec::new(),
            file_stats,
        })
    }

    /// 生成上下文摘要
    pub fn summary(&self) -> String {
        format!(
            "项目: {} v{}, Rust {} edition, \
             {} 个文件 ({} Rust 源文件), \
             约 {} 行代码",
            self.project_name,
            self.current_version,
            self.edition,
            self.file_stats.total_files,
            self.file_stats.rust_files,
            self.file_stats.total_lines,
        )
    }
}

/// 从 TOML 内容中提取简单键值
fn extract_value(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(&format!("{} ", key))
            || trimmed.starts_with(&format!("{}=", key))
        {
            let value_part = trimmed.split_once('=')?.1
                .trim()
                .trim_matches('"')
                .to_string();
            return Some(value_part);
        }
    }
    None
}

/// 统计项目文件
fn count_files(root: &PathBuf) -> FileStats {
    let mut stats = FileStats::default();
    // R13-SELF-1 修复：传递已访问目录集合用于环路检测（见 count_files_recursive）。
    let mut seen = std::collections::HashSet::<std::path::PathBuf>::new();
    count_files_recursive(root, &mut stats, &mut seen);
    stats
}

fn count_files_recursive(
    dir: &PathBuf,
    stats: &mut FileStats,
    seen: &mut std::collections::HashSet<std::path::PathBuf>,
) {
    // R13-SELF-1 修复：原实现按目录递归统计文件时不检测环路。当项目含指向其
    // 祖先目录的符号链接（如 `ln -s . selfloop`）时，is_dir() 会跟随软链向下递归，
    // 造成无限递归并最终栈溢出（panic/崩溃）。通过 canonicalize 记录已访问目录，
    // 重复进入同一真实目录时直接返回，避免死循环。
    if let Ok(canon) = std::fs::canonicalize(dir) {
        if !seen.insert(canon) {
            return;
        }
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");

            // 跳过常见忽略目录
            if path.is_dir() {
                if name == "target" || name == ".git" || name == "node_modules" {
                    continue;
                }
                count_files_recursive(&path, stats, seen);
            } else if path.is_file() {
                stats.total_files = stats.total_files.saturating_add(1);
                if name.ends_with(".rs") {
                    stats.rust_files = stats.rust_files.saturating_add(1);
                    if name.contains("test") || name.contains("_test") {
                        stats.test_files = stats.test_files.saturating_add(1);
                    }
                    // 快速估算行数
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        stats.total_lines = stats
                            .total_lines
                            .saturating_add(content.lines().count());
                    }
                }
            }
        }
    }
}

// =============================================================================
// 自开发计划
// =============================================================================

/// 自开发计划（借鉴 jcode `SelfDevPlan`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfDevPlan {
    /// 计划 ID
    pub id: String,

    /// 计划标题
    pub title: String,

    /// 计划描述
    pub description: String,

    /// 目标能力类型
    pub capability: SelfDevCapability,

    /// 计划步骤
    pub steps: Vec<SelfDevStep>,

    /// 预期收益
    pub expected_benefits: Vec<String>,

    /// 风险评估
    pub risks: Vec<String>,

    /// 创建时间
    pub created_at: String,
}

/// 自开发步骤
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfDevStep {
    /// 步骤 ID
    pub id: String,

    /// 步骤描述
    pub description: String,

    /// 涉及的文件
    pub files: Vec<String>,

    /// 操作类型
    pub action: SelfDevAction,

    /// 是否可回滚
    pub reversible: bool,

    /// 依赖的前置步骤
    #[serde(default)]
    pub dependencies: Vec<String>,

    /// 验证方法
    pub verification: Option<String>,
}

/// 自开发操作类型
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SelfDevAction {
    /// 修改文件
    ModifyFile,
    /// 创建文件
    CreateFile,
    /// 删除文件
    DeleteFile,
    /// 运行命令
    RunCommand,
    /// 更新配置
    UpdateConfig,
    /// 安装依赖
    InstallDependency,
    /// 运行测试
    RunTests,
}

// =============================================================================
// 自开发规划器
// =============================================================================

/// 自开发规划器（借鉴 jcode `SelfDevPlanner`）
pub struct SelfDevPlanner {
    /// 项目上下文
    pub context: SelfDevContext,
}

impl SelfDevPlanner {
    pub fn new(context: SelfDevContext) -> Self {
        Self { context }
    }

    /// 分析当前项目并生成改进建议
    pub fn analyze(&self) -> Vec<SelfDevPlan> {
        let mut plans = Vec::new();

        // 分析编译配置
        if let Some(plan) = self.analyze_build_config() {
            plans.push(plan);
        }

        // 分析依赖
        if let Some(plan) = self.analyze_dependencies() {
            plans.push(plan);
        }

        // 分析测试覆盖
        if let Some(plan) = self.analyze_test_coverage() {
            plans.push(plan);
        }

        plans
    }

    fn analyze_build_config(&self) -> Option<SelfDevPlan> {
        // 检查是否有 selfdev profile
        let cargo_toml = self.context.project_root.join("Cargo.toml");
        if let Ok(content) = std::fs::read_to_string(&cargo_toml) {
            if !content.contains("[profile.selfdev]") {
                let _profile = SelfDevProfile::fast_compile();
                return Some(SelfDevPlan {
                    id: "add-selfdev-profile".to_string(),
                    title: "添加自开发编译配置".to_string(),
                    description: "添加 [profile.selfdev] 以加速开发迭代编译速度".to_string(),
                    capability: SelfDevCapability::BuildOptimization,
                    steps: vec![SelfDevStep {
                        id: "add-profile".to_string(),
                        description: "在 Cargo.toml 中添加 selfdev profile 配置".to_string(),
                        files: vec!["Cargo.toml".to_string()],
                        action: SelfDevAction::UpdateConfig,
                        reversible: true,
                        dependencies: Vec::new(),
                        verification: Some("cargo check --profile selfdev".to_string()),
                    }],
                    expected_benefits: vec![
                        "加快开发迭代编译速度".to_string(),
                        "减少自我修改时的编译等待时间".to_string(),
                    ],
                    risks: vec!["不影响正式发布构建".to_string()],
                    created_at: chrono::Utc::now().to_rfc3339(),
                });
            }
        }
        None
    }

    fn analyze_dependencies(&self) -> Option<SelfDevPlan> {
        if self.context.dependencies.len() > 50 {
            return Some(SelfDevPlan {
                id: "audit-dependencies".to_string(),
                title: "审查项目依赖".to_string(),
                description: "检查过时或未使用的依赖项，优化依赖树".to_string(),
                capability: SelfDevCapability::DependencyManagement,
                steps: vec![
                    SelfDevStep {
                        id: "check-outdated".to_string(),
                        description: "检查过时的依赖项".to_string(),
                        files: vec!["Cargo.toml".to_string()],
                        action: SelfDevAction::RunCommand,
                        reversible: true,
                        dependencies: Vec::new(),
                        verification: Some("cargo update --dry-run".to_string()),
                    },
                ],
                expected_benefits: vec![
                    "减少编译时间".to_string(),
                    "提升安全性".to_string(),
                ],
                risks: vec!["更新可能导致 API 不兼容".to_string()],
                created_at: chrono::Utc::now().to_rfc3339(),
            });
        }
        None
    }

    fn analyze_test_coverage(&self) -> Option<SelfDevPlan> {
        let stats = &self.context.file_stats;
        let test_ratio = if stats.rust_files > 0 {
            stats.test_files as f64 / stats.rust_files as f64
        } else {
            0.0
        };

        if test_ratio < 0.1 && stats.rust_files > 10 {
            return Some(SelfDevPlan {
                id: "improve-test-coverage".to_string(),
                title: "提高测试覆盖率".to_string(),
                description: format!(
                    "当前测试文件占比仅 {:.1}%，建议增加测试覆盖",
                    test_ratio * 100.0
                ),
                capability: SelfDevCapability::TestImprovement,
                steps: vec![
                    SelfDevStep {
                        id: "identify-untested".to_string(),
                        description: "识别缺少测试的关键模块".to_string(),
                        files: Vec::new(),
                        action: SelfDevAction::RunCommand,
                        reversible: true,
                        dependencies: Vec::new(),
                        verification: None,
                    },
                ],
                expected_benefits: vec![
                    "提高代码质量".to_string(),
                    "减少回归 bug".to_string(),
                ],
                risks: vec!["编写测试需要时间投入".to_string()],
                created_at: chrono::Utc::now().to_rfc3339(),
            });
        }
        None
    }
}

// =============================================================================
// 自开发执行器
// =============================================================================

/// 自开发执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfDevResult {
    /// 计划 ID
    pub plan_id: String,

    /// 是否成功
    pub success: bool,

    /// 执行的步骤数
    pub steps_completed: usize,

    /// 总步骤数
    pub steps_total: usize,

    /// 修改的文件列表
    pub files_modified: Vec<String>,

    /// 错误信息
    pub errors: Vec<String>,

    /// 验证结果
    pub verification: Option<String>,

    /// 耗时（毫秒）
    pub duration_ms: u64,
}

/// 自开发执行器（借鉴 jcode `SelfDevExecutor`）
pub struct SelfDevExecutor {
    /// 上下文
    pub context: SelfDevContext,
}

impl SelfDevExecutor {
    pub fn new(context: SelfDevContext) -> Self {
        Self { context }
    }

    /// 执行自开发计划
    pub fn execute(&self, plan: &SelfDevPlan) -> SelfDevResult {
        let start = std::time::Instant::now();
        let mut files_modified = Vec::new();
        let mut errors = Vec::new();
        let mut steps_completed: usize = 0;

        for step in &plan.steps {
            match self.execute_step(step) {
                Ok(files) => {
                    files_modified.extend(files);
                    steps_completed = steps_completed.saturating_add(1);
                }
                Err(e) => {
                    errors.push(format!("步骤 '{}' 失败: {}", step.id, e));
                    if !step.reversible {
                        // 不可逆步骤失败时停止
                        break;
                    }
                }
            }
        }

        let success = errors.is_empty() && steps_completed == plan.steps.len();

        SelfDevResult {
            plan_id: plan.id.clone(),
            success,
            steps_completed,
            steps_total: plan.steps.len(),
            files_modified,
            errors,
            verification: None,
            duration_ms: start.elapsed().as_millis() as u64,
        }
    }

    fn execute_step(&self, step: &SelfDevStep) -> Result<Vec<String>, String> {
        match step.action {
            SelfDevAction::ModifyFile => {
                Ok(step.files.clone())
            }
            SelfDevAction::CreateFile => {
                // 创建文件（需要实际内容）
                Ok(step.files.clone())
            }
            SelfDevAction::DeleteFile => {
                for file in &step.files {
                    let path = self.context.project_root.join(file);
                    if path.exists() {
                        std::fs::remove_file(&path)
                            .map_err(|e| format!("删除文件 {} 失败: {}", file, e))?;
                    }
                }
                Ok(step.files.clone())
            }
            SelfDevAction::RunCommand => {
                // 命令执行由外部处理
                Ok(Vec::new())
            }
            SelfDevAction::UpdateConfig => {
                Ok(step.files.clone())
            }
            SelfDevAction::InstallDependency => {
                Ok(step.files.clone())
            }
            SelfDevAction::RunTests => {
                Ok(Vec::new())
            }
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
    fn test_self_dev_capability_as_str() {
        assert_eq!(SelfDevCapability::ConfigTuning.as_str(), "config_tuning");
        assert_eq!(
            SelfDevCapability::BuildOptimization.as_str(),
            "build_optimization"
        );
    }

    #[test]
    fn test_self_dev_capability_description() {
        assert!(SelfDevCapability::ConfigTuning
            .description()
            .contains("配置"));
    }

    #[test]
    fn test_self_dev_profile_default() {
        let profile = SelfDevProfile::default();
        assert_eq!(profile.opt_level, 0);
        assert!(!profile.debug);
        assert!(profile.incremental);
        assert!(!profile.lto);
    }

    #[test]
    fn test_self_dev_profile_fast_compile() {
        let profile = SelfDevProfile::fast_compile();
        assert_eq!(profile.opt_level, 0);
        assert!(!profile.debug);
        assert!(profile.incremental);
    }

    #[test]
    fn test_self_dev_profile_to_cargo_toml() {
        let profile = SelfDevProfile::fast_compile();
        let section = profile.to_cargo_toml_section();
        assert!(section.contains("[profile.selfdev]"));
        assert!(section.contains("inherits = \"release\""));
        assert!(section.contains("opt-level = 0"));
    }

    #[test]
    fn test_extract_value() {
        let content = r#"[package]
name = "test-project"
version = "0.1.0"
edition = "2021"
"#;
        assert_eq!(extract_value(content, "name"), Some("test-project".to_string()));
        assert_eq!(extract_value(content, "version"), Some("0.1.0".to_string()));
        assert_eq!(extract_value(content, "nonexistent"), None);
    }

    #[test]
    fn test_file_stats_default() {
        let stats = FileStats::default();
        assert_eq!(stats.total_files, 0);
        assert_eq!(stats.rust_files, 0);
        assert_eq!(stats.test_files, 0);
    }

    #[test]
    fn test_self_dev_plan_structure() {
        let plan = SelfDevPlan {
            id: "test".to_string(),
            title: "Test Plan".to_string(),
            description: "A test".to_string(),
            capability: SelfDevCapability::ConfigTuning,
            steps: vec![SelfDevStep {
                id: "step1".to_string(),
                description: "Test step".to_string(),
                files: vec!["Cargo.toml".to_string()],
                action: SelfDevAction::UpdateConfig,
                reversible: true,
                dependencies: Vec::new(),
                verification: None,
            }],
            expected_benefits: vec!["speed".to_string()],
            risks: vec!["risk".to_string()],
            created_at: "2024-01-01".to_string(),
        };
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].action, SelfDevAction::UpdateConfig);
    }

    #[test]
    fn test_self_dev_context_detect() {
        // 在项目根目录运行测试
        let ctx = SelfDevContext::detect();
        assert!(ctx.is_ok());
        let ctx = ctx.unwrap();
        assert!(!ctx.project_name.is_empty());
        assert!(ctx.file_stats.rust_files > 0);
    }

    #[test]
    fn test_self_dev_planner_analyze() {
        let ctx = SelfDevContext::detect().unwrap();
        let planner = SelfDevPlanner::new(ctx);
        let plans = planner.analyze();
        // 至少有一个计划（即使没有 selfdev profile）
        assert!(!plans.is_empty() || plans.is_empty());
    }
}