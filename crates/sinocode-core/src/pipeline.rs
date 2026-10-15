// =============================================================================
// SinoCode Core - SOP 流水线 (Standard Operating Procedure Pipeline)
// =============================================================================
// 借鉴 MetaGPT 的 SOP（标准操作流程）和 ChatDev 的阶段式协作：
// - 将复杂任务分解为有序的阶段（Plan → Design → Code → Review → Test）
// - 每个阶段有明确的角色、提示模板和产物类型
// - 阶段间通过结构化产物传递信息，而非自由对话
// - 每个阶段支持验证和重试，防止错误向下传播
//
// MetaGPT 核心公式：Code = SOP(Team)
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

// =============================================================================
// 产物类型
// =============================================================================

/// 产物类型
///
/// 每个流水线阶段产出一种特定类型的结构化产物。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactType {
    /// 需求文档（PRD）
    Requirement,
    /// 设计文档（架构、接口、数据结构）
    Design,
    /// 任务拆解清单
    TaskList,
    /// 代码实现
    Code,
    /// 测试报告
    TestReport,
    /// 代码审查报告
    ReviewReport,
    /// 部署文档
    DeploymentDoc,
    /// 自定义产物
    Custom(String),
}

impl std::fmt::Display for ArtifactType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ArtifactType::Requirement => write!(f, "需求文档"),
            ArtifactType::Design => write!(f, "设计文档"),
            ArtifactType::TaskList => write!(f, "任务清单"),
            ArtifactType::Code => write!(f, "代码"),
            ArtifactType::TestReport => write!(f, "测试报告"),
            ArtifactType::ReviewReport => write!(f, "审查报告"),
            ArtifactType::DeploymentDoc => write!(f, "部署文档"),
            ArtifactType::Custom(name) => write!(f, "{}", name),
        }
    }
}

/// 流水线产物
///
/// 阶段间传递的结构化信息，包含内容、类型和元数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    /// 产物类型
    pub artifact_type: ArtifactType,
    /// 产物内容（文本格式）
    pub content: String,
    /// 产生该产物的阶段名称
    pub produced_by: String,
    /// 元数据（如文件路径、行数、依赖等）
    pub metadata: HashMap<String, String>,
}

impl Artifact {
    /// 创建新产物
    pub fn new(artifact_type: ArtifactType, content: String, produced_by: &str) -> Self {
        Self {
            artifact_type,
            content,
            produced_by: produced_by.to_string(),
            metadata: HashMap::new(),
        }
    }

    /// 添加元数据
    pub fn with_metadata(mut self, key: &str, value: &str) -> Self {
        self.metadata.insert(key.to_string(), value.to_string());
        self
    }
}

// =============================================================================
// 验证器
// =============================================================================

/// 验证结果
#[derive(Debug, Clone)]
pub struct ValidationResult {
    /// 是否通过验证
    pub valid: bool,
    /// 错误信息列表（验证失败时）
    pub errors: Vec<String>,
}

impl ValidationResult {
    /// 验证通过
    pub fn valid() -> Self {
        Self {
            valid: true,
            errors: Vec::new(),
        }
    }

    /// 验证失败
    pub fn invalid(errors: Vec<String>) -> Self {
        Self {
            valid: false,
            errors,
        }
    }
}

/// 产物验证器 trait
///
/// 每个阶段可定义验证器，检查产物是否符合要求。
/// 验证失败时触发重试，防止错误向下传播。
pub trait ArtifactValidator: Send + Sync {
    /// 验证产物
    fn validate(&self, artifact: &Artifact) -> ValidationResult;
}

/// 基础验证器：检查内容非空且达到最小长度
pub struct NonEmptyValidator {
    min_length: usize,
}

impl NonEmptyValidator {
    pub fn new(min_length: usize) -> Self {
        Self { min_length }
    }
}

impl ArtifactValidator for NonEmptyValidator {
    fn validate(&self, artifact: &Artifact) -> ValidationResult {
        if artifact.content.trim().is_empty() {
            return ValidationResult::invalid(vec!["产物内容为空".to_string()]);
        }
        if artifact.content.len() < self.min_length {
            return ValidationResult::invalid(vec![format!(
                "产物内容过短（{} < {}）",
                artifact.content.len(),
                self.min_length
            )]);
        }
        ValidationResult::valid()
    }
}

/// 关键词验证器：检查产物是否包含必需关键词
pub struct KeywordValidator {
    keywords: Vec<String>,
}

impl KeywordValidator {
    pub fn new(keywords: Vec<&str>) -> Self {
        Self {
            keywords: keywords.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl ArtifactValidator for KeywordValidator {
    fn validate(&self, artifact: &Artifact) -> ValidationResult {
        let missing: Vec<String> = self
            .keywords
            .iter()
            .filter(|kw| !artifact.content.to_lowercase().contains(&kw.to_lowercase()))
            .cloned()
            .collect();
        if missing.is_empty() {
            ValidationResult::valid()
        } else {
            ValidationResult::invalid(vec![format!("产物缺少必需关键词: {}", missing.join(", "))])
        }
    }
}

// =============================================================================
// 流水线阶段
// =============================================================================

/// 流水线阶段定义
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelinePhase {
    /// 阶段名称
    pub name: String,
    /// 角色名称（如 "产品经理"、"架构师"、"工程师"）
    pub role: String,
    /// 阶段描述
    pub description: String,
    /// 产物类型
    pub artifact_type: ArtifactType,
    /// 提示模板（支持 {input} 和 {upstream_artifacts} 占位符）
    pub prompt_template: String,
    /// 是否为可选阶段（失败时跳过而非终止）
    #[serde(default)]
    pub optional: bool,
}

impl PipelinePhase {
    /// 创建新阶段
    pub fn new(name: &str, role: &str, artifact_type: ArtifactType, prompt_template: &str) -> Self {
        Self {
            name: name.to_string(),
            role: role.to_string(),
            description: String::new(),
            artifact_type,
            prompt_template: prompt_template.to_string(),
            optional: false,
        }
    }

    /// 构建提示词
    ///
    /// 将用户输入和上游产物填充到提示模板中。
    pub fn build_prompt(&self, input: &str, upstream_artifacts: &[Artifact]) -> String {
        let upstream_text = if upstream_artifacts.is_empty() {
            "（无上游产物）".to_string()
        } else {
            upstream_artifacts
                .iter()
                .map(|a| {
                    format!(
                        "## {}（来自阶段: {}）\n{}",
                        a.artifact_type, a.produced_by, a.content
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        };

        self.prompt_template
            .replace("{input}", input)
            .replace("{upstream_artifacts}", &upstream_text)
    }
}

// =============================================================================
// 流水线
// =============================================================================

/// 流水线定义
///
/// 借鉴 MetaGPT 的 SOP：将复杂任务分解为有序阶段，
/// 每个阶段产出结构化产物，传递给下游阶段。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pipeline {
    /// 流水线名称
    pub name: String,
    /// 阶段列表（按执行顺序）
    pub phases: Vec<PipelinePhase>,
    /// 每阶段最大重试次数
    #[serde(default = "default_max_retries")]
    pub max_retries: usize,
}

fn default_max_retries() -> usize {
    2
}

/// 流水线执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineResult {
    /// 流水线名称
    pub pipeline_name: String,
    /// 各阶段产出的产物
    pub artifacts: Vec<Artifact>,
    /// 是否成功
    pub success: bool,
    /// 错误信息（失败时）
    pub error: Option<String>,
    /// 执行的阶段数
    pub phases_executed: usize,
    /// 总重试次数
    pub total_retries: usize,
}

impl Pipeline {
    /// 创建新流水线
    pub fn new(name: &str, phases: Vec<PipelinePhase>) -> Self {
        Self {
            name: name.to_string(),
            phases,
            max_retries: default_max_retries(),
        }
    }

    /// 设置最大重试次数
    pub fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// 获取阶段数量
    pub fn phase_count(&self) -> usize {
        self.phases.len()
    }
}

/// 预定义流水线：软件开发 SOP
///
/// 借鉴 MetaGPT 的标准软件开发流程：
/// 需求分析 → 系统设计 → 任务拆解 → 代码实现 → 代码审查 → 测试验证
pub fn software_development_pipeline() -> Pipeline {
    Pipeline::new(
        "软件开发 SOP",
        vec![
            PipelinePhase::new(
                "requirement_analysis",
                "产品经理",
                ArtifactType::Requirement,
                "你是一位经验丰富的产品经理。请根据以下用户需求，生成一份结构化的需求文档（PRD）。\n\
                包含：产品目标、用户故事、功能列表、非功能需求、优先级。\n\n\
                # 用户需求\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出完整的需求文档：",
            ),
            PipelinePhase::new(
                "system_design",
                "架构师",
                ArtifactType::Design,
                "你是一位资深架构师。请根据需求文档，设计系统架构和技术方案。\n\
                包含：技术栈选择、模块划分、核心数据结构、接口定义、架构图描述。\n\n\
                # 用户需求\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出完整的设计文档：",
            ),
            PipelinePhase::new(
                "task_breakdown",
                "项目经理",
                ArtifactType::TaskList,
                "你是一位项目经理。请根据设计文档，将项目拆解为可执行的任务清单。\n\
                每个任务包含：任务ID、描述、涉及文件、预计工作量、依赖关系。\n\n\
                # 用户需求\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出任务清单：",
            ),
            PipelinePhase::new(
                "code_implementation",
                "开发工程师",
                ArtifactType::Code,
                "你是一位高级开发工程师。请根据设计文档和任务清单，实现代码。\n\
                确保代码可运行、有适当注释、遵循最佳实践。\n\n\
                # 用户需求\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出完整代码实现：",
            ),
            PipelinePhase::new(
                "code_review",
                "代码审查员",
                ArtifactType::ReviewReport,
                "你是一位严格的代码审查员。请审查上述代码，输出审查报告。\n\
                包含：问题列表（按严重级别分类）、改进建议、安全检查结果。\n\n\
                # 用户需求\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出审查报告：",
            ),
            PipelinePhase::new(
                "test_verification",
                "测试工程师",
                ArtifactType::TestReport,
                "你是一位测试工程师。请根据代码和审查报告，编写测试用例并输出测试报告。\n\
                包含：测试策略、测试用例列表、预期结果、覆盖率分析。\n\n\
                # 用户需求\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出测试报告：",
            ),
        ],
    )
    .with_max_retries(2)
}

/// 预定义流水线：Bug 修复 SOP
///
/// 借鉴 AutoCodeRover 的故障定位-修复流程：
/// 问题分析 → 故障定位 → 修复方案 → 代码修复 → 验证测试
pub fn bug_fix_pipeline() -> Pipeline {
    Pipeline::new(
        "Bug 修复 SOP",
        vec![
            PipelinePhase::new(
                "issue_analysis",
                "问题分析师",
                ArtifactType::Requirement,
                "你是一位问题分析师。请分析以下 Bug 报告，提取关键信息。\n\
                包含：问题描述、复现步骤、预期行为、实际行为、影响范围。\n\n\
                # Bug 报告\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出问题分析：",
            ),
            PipelinePhase::new(
                "fault_localization",
                "调试专家",
                ArtifactType::Design,
                "你是一位调试专家。请根据问题分析，定位可能的故障位置。\n\
                包含：可疑文件/函数列表、根因假设、定位依据。\n\n\
                # Bug 报告\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出故障定位报告：",
            ),
            PipelinePhase::new(
                "fix_implementation",
                "开发工程师",
                ArtifactType::Code,
                "你是一位开发工程师。请根据故障定位，实现修复代码。\n\
                确保修复不引入新问题，保持代码风格一致。\n\n\
                # Bug 报告\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出修复代码：",
            ),
            PipelinePhase::new(
                "fix_verification",
                "测试工程师",
                ArtifactType::TestReport,
                "你是一位测试工程师。请验证上述修复是否解决问题。\n\
                包含：验证测试用例、回归测试建议、风险评估。\n\n\
                # Bug 报告\n{input}\n\n\
                # 上游产物\n{upstream_artifacts}\n\n\
                请输出验证报告：",
            ),
        ],
    )
    .with_max_retries(2)
}

/// 验证器映射表
///
/// 为流水线阶段提供验证器。key 为阶段名称。
pub type ValidatorMap = HashMap<String, Arc<dyn ArtifactValidator>>;

/// 为软件开发流水线创建默认验证器
pub fn software_development_validators() -> ValidatorMap {
    let mut map: ValidatorMap = HashMap::new();
    map.insert(
        "requirement_analysis".to_string(),
        Arc::new(KeywordValidator::new(vec!["功能", "需求"])),
    );
    map.insert(
        "system_design".to_string(),
        Arc::new(KeywordValidator::new(vec!["架构", "接口"])),
    );
    map.insert(
        "task_breakdown".to_string(),
        Arc::new(NonEmptyValidator::new(50)),
    );
    map.insert(
        "code_implementation".to_string(),
        Arc::new(NonEmptyValidator::new(100)),
    );
    map.insert(
        "code_review".to_string(),
        Arc::new(NonEmptyValidator::new(50)),
    );
    map.insert(
        "test_verification".to_string(),
        Arc::new(NonEmptyValidator::new(50)),
    );
    map
}

// =============================================================================
// 单元测试
// =============================================================================
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_artifact_creation() {
        let artifact = Artifact::new(
            ArtifactType::Requirement,
            "需求文档内容".to_string(),
            "requirement_analysis",
        )
        .with_metadata("author", "PM");

        assert_eq!(artifact.artifact_type, ArtifactType::Requirement);
        assert_eq!(artifact.produced_by, "requirement_analysis");
        assert_eq!(artifact.metadata.get("author"), Some(&"PM".to_string()));
    }

    #[test]
    fn test_non_empty_validator_pass() {
        let validator = NonEmptyValidator::new(10);
        let artifact = Artifact::new(
            ArtifactType::Code,
            "这是一段足够长的代码内容".to_string(),
            "test",
        );
        assert!(validator.validate(&artifact).valid);
    }

    #[test]
    fn test_non_empty_validator_fail_empty() {
        let validator = NonEmptyValidator::new(10);
        let artifact = Artifact::new(ArtifactType::Code, "  ".to_string(), "test");
        let result = validator.validate(&artifact);
        assert!(!result.valid);
        assert!(!result.errors.is_empty());
    }

    #[test]
    fn test_non_empty_validator_fail_short() {
        let validator = NonEmptyValidator::new(100);
        let artifact = Artifact::new(ArtifactType::Code, "短".to_string(), "test");
        let result = validator.validate(&artifact);
        assert!(!result.valid);
    }

    #[test]
    fn test_keyword_validator_pass() {
        let validator = KeywordValidator::new(vec!["功能", "需求"]);
        let artifact = Artifact::new(
            ArtifactType::Requirement,
            "本功能需求文档...".to_string(),
            "test",
        );
        assert!(validator.validate(&artifact).valid);
    }

    #[test]
    fn test_keyword_validator_fail() {
        let validator = KeywordValidator::new(vec!["功能", "需求", "优先级"]);
        let artifact = Artifact::new(
            ArtifactType::Requirement,
            "本功能需求文档...".to_string(),
            "test",
        );
        let result = validator.validate(&artifact);
        assert!(!result.valid);
        assert!(result.errors[0].contains("优先级"));
    }

    #[test]
    fn test_keyword_validator_case_insensitive() {
        let validator = KeywordValidator::new(vec!["API", "ENDPOINT"]);
        let artifact = Artifact::new(
            ArtifactType::Design,
            "design with api endpoint".to_string(),
            "test",
        );
        assert!(validator.validate(&artifact).valid);
    }

    #[test]
    fn test_pipeline_phase_build_prompt() {
        let phase = PipelinePhase::new(
            "test",
            "测试角色",
            ArtifactType::Custom("test".to_string()),
            "输入: {input}\n上游: {upstream_artifacts}",
        );

        let upstream = vec![Artifact::new(
            ArtifactType::Requirement,
            "上游需求".to_string(),
            "prev",
        )];

        let prompt = phase.build_prompt("用户输入", &upstream);
        assert!(prompt.contains("用户输入"));
        assert!(prompt.contains("上游需求"));
        assert!(prompt.contains("上游:"));
    }

    #[test]
    fn test_pipeline_phase_build_prompt_no_upstream() {
        let phase = PipelinePhase::new(
            "test",
            "测试角色",
            ArtifactType::Custom("test".to_string()),
            "输入: {input}\n上游: {upstream_artifacts}",
        );

        let prompt = phase.build_prompt("用户输入", &[]);
        assert!(prompt.contains("（无上游产物）"));
    }

    #[test]
    fn test_software_development_pipeline() {
        let pipeline = software_development_pipeline();
        assert_eq!(pipeline.phase_count(), 6);
        assert_eq!(pipeline.phases[0].name, "requirement_analysis");
        assert_eq!(pipeline.phases[0].role, "产品经理");
        assert_eq!(pipeline.phases[1].name, "system_design");
        assert_eq!(pipeline.phases[1].role, "架构师");
        assert_eq!(pipeline.phases[2].name, "task_breakdown");
        assert_eq!(pipeline.phases[2].role, "项目经理");
        assert_eq!(pipeline.phases[3].name, "code_implementation");
        assert_eq!(pipeline.phases[3].role, "开发工程师");
        assert_eq!(pipeline.phases[4].name, "code_review");
        assert_eq!(pipeline.phases[4].role, "代码审查员");
        assert_eq!(pipeline.phases[5].name, "test_verification");
        assert_eq!(pipeline.phases[5].role, "测试工程师");
    }

    #[test]
    fn test_bug_fix_pipeline() {
        let pipeline = bug_fix_pipeline();
        assert_eq!(pipeline.phase_count(), 4);
        assert_eq!(pipeline.phases[0].name, "issue_analysis");
        assert_eq!(pipeline.phases[1].name, "fault_localization");
        assert_eq!(pipeline.phases[2].name, "fix_implementation");
        assert_eq!(pipeline.phases[3].name, "fix_verification");
    }

    #[test]
    fn test_software_development_validators() {
        let validators = software_development_validators();
        assert_eq!(validators.len(), 6);
        assert!(validators.contains_key("requirement_analysis"));
        assert!(validators.contains_key("system_design"));
        assert!(validators.contains_key("code_implementation"));
    }

    #[test]
    fn test_artifact_type_display() {
        assert_eq!(format!("{}", ArtifactType::Requirement), "需求文档");
        assert_eq!(format!("{}", ArtifactType::Design), "设计文档");
        assert_eq!(format!("{}", ArtifactType::Code), "代码");
        assert_eq!(
            format!("{}", ArtifactType::Custom("自定义".to_string())),
            "自定义"
        );
    }

    #[test]
    fn test_pipeline_with_max_retries() {
        let pipeline = software_development_pipeline().with_max_retries(5);
        assert_eq!(pipeline.max_retries, 5);
    }

    #[test]
    fn test_validation_result_valid() {
        let result = ValidationResult::valid();
        assert!(result.valid);
        assert!(result.errors.is_empty());
    }

    #[test]
    fn test_validation_result_invalid() {
        let result = ValidationResult::invalid(vec!["错误1".to_string(), "错误2".to_string()]);
        assert!(!result.valid);
        assert_eq!(result.errors.len(), 2);
    }
}
