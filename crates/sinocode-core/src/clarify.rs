// =============================================================================
// SinoCode Core - 提示词澄清分析 (Prompt Clarification Analysis)
// =============================================================================
// 借鉴 GPT Engineer 的交互式澄清能力：
// - 分析用户提示词的清晰度和完整性
// - 检测模糊、缺失关键信息、歧义等问题
// - 生成建议的澄清问题
// - 帮助 Agent 在执行前收集足够信息
//
// GPT Engineer 核心理念：宁可多问，不可错做
//
// ⚠️ 状态：孤岛模块（R10-DEEP-016 标记）
// 本模块的全部公开 API（analyze_clarity、ClarityReport::* 等）从未被
// 项目内任何生产代码调用，仅在 lib.rs 通过 pub use 重新导出但无消费者。
// 模块内部调用链是闭合的（analyze_clarity 调用 IssueType::description 等），
// 但顶层入口 analyze_clarity 从未在生产路径被触发。
//
// 当前仅作为设计储备保留。如需启用，最自然的接入点是在 agent.rs
// step_build_prompt 之前调用 analyze_clarity 检测用户提示词清晰度，
// 必要时通过 BusEvent::Custom 发布澄清建议。
// =============================================================================

use serde::{Deserialize, Serialize};

// =============================================================================
// 清晰度分析
// =============================================================================

/// 提示词清晰度级别
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ClarityLevel {
    /// 非常清晰，可以直接执行
    Clear,
    /// 基本清晰，但有一些可改进的地方
    Acceptable,
    /// 有些模糊，建议补充信息
    Ambiguous,
    /// 非常模糊，必须澄清才能执行
    Vague,
}

impl ClarityLevel {
    /// 是否需要澄清
    pub fn needs_clarification(&self) -> bool {
        matches!(self, Self::Ambiguous | Self::Vague)
    }

    /// 严重程度（0-3，越高越严重）
    pub fn severity(&self) -> u8 {
        match self {
            Self::Clear => 0,
            Self::Acceptable => 1,
            Self::Ambiguous => 2,
            Self::Vague => 3,
        }
    }
}

impl std::fmt::Display for ClarityLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Clear => write!(f, "清晰"),
            Self::Acceptable => write!(f, "基本清晰"),
            Self::Ambiguous => write!(f, "模糊"),
            Self::Vague => write!(f, "非常模糊"),
        }
    }
}

/// 清晰度问题类型
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum IssueType {
    /// 提示词过短
    TooShort,
    /// 缺少具体目标
    MissingGoal,
    /// 缺少技术栈信息
    MissingTechStack,
    /// 缺少文件路径/位置信息
    MissingFilePath,
    /// 包含模糊词汇
    VagueTerms,
    /// 缺少错误信息（修复类任务）
    MissingErrorInfo,
    /// 缺少上下文
    MissingContext,
    /// 请求过于宽泛
    TooBroad,
}

impl IssueType {
    /// 获取问题描述
    pub fn description(&self) -> &'static str {
        match self {
            Self::TooShort => "提示词过短，缺少足够信息",
            Self::MissingGoal => "缺少明确的实现目标",
            Self::MissingTechStack => "未指定技术栈或框架",
            Self::MissingFilePath => "未指定要操作的文件路径",
            Self::VagueTerms => "包含模糊词汇（如'优化'、'改进'但未说明具体方向）",
            Self::MissingErrorInfo => "修复类任务但未提供错误信息",
            Self::MissingContext => "缺少必要的上下文信息",
            Self::TooBroad => "请求过于宽泛，建议分解为具体任务",
        }
    }
}

/// 清晰度问题
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClarityIssue {
    /// 问题类型
    pub issue_type: IssueType,
    /// 问题描述
    pub description: String,
    /// 建议的澄清问题
    pub suggested_question: String,
}

/// 清晰度分析结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClarityReport {
    /// 提示词
    pub prompt: String,
    /// 清晰度级别
    pub level: ClarityLevel,
    /// 发现的问题列表
    pub issues: Vec<ClarityIssue>,
    /// 建议的澄清问题列表
    pub suggested_questions: Vec<String>,
    /// 提示词字数
    pub word_count: usize,
    /// 分数（0-100，越高越清晰）
    pub score: u32,
}

impl ClarityReport {
    /// 是否需要澄清
    pub fn needs_clarification(&self) -> bool {
        self.level.needs_clarification()
    }

    /// 获取澄清问题摘要
    pub fn clarification_summary(&self) -> Option<String> {
        if self.suggested_questions.is_empty() {
            return None;
        }
        let header = format!(
            "提示词清晰度: {}（{}/100）\n建议补充以下信息：",
            self.level, self.score
        );
        let questions: Vec<String> = self
            .suggested_questions
            .iter()
            .enumerate()
            .map(|(i, q)| format!("{}. {}", i + 1, q))
            .collect();
        Some(format!("{}\n{}", header, questions.join("\n")))
    }
}

// =============================================================================
// 分析器
// =============================================================================

/// 模糊词汇列表
const VAGUE_TERMS: &[&str] = &[
    "优化",
    "改进",
    "提升",
    "更好",
    "完善",
    "调整",
    "修改",
    "处理",
    "搞定",
    "弄一下",
    "弄个",
    "做个",
    "弄好",
    "fix",
    "improve",
    "optimize",
    "better",
    "enhance",
    "update",
    "refactor",
];

/// 目标关键词
const GOAL_KEYWORDS: &[&str] = &[
    "实现", "创建", "添加", "删除", "修复", "重构", "编写", "生成", "部署", "测试", "配置", "安装",
    "build", "create", "add", "delete", "remove", "fix", "refactor", "write", "generate", "deploy",
    "test", "config",
];

/// 技术栈关键词
const TECH_STACK_KEYWORDS: &[&str] = &[
    "rust",
    "python",
    "javascript",
    "typescript",
    "node",
    "react",
    "vue",
    "go",
    "java",
    "c++",
    "c#",
    "html",
    "css",
    "sql",
    "docker",
    "kubernetes",
    "aws",
    "cargo",
    "npm",
    "pip",
];

/// 分析提示词清晰度
///
/// 借鉴 GPT Engineer 的交互式澄清：
/// - 检测提示词长度
/// - 识别模糊词汇
/// - 检查必要信息是否齐全
/// - 生成澄清建议
pub fn analyze_clarity(prompt: &str) -> ClarityReport {
    let prompt_trimmed = prompt.trim();
    let word_count = prompt_trimmed.chars().count();
    let prompt_lower = prompt_trimmed.to_lowercase();

    let mut issues = Vec::new();
    let mut suggested_questions = Vec::new();

    // 1. 检查长度
    if word_count < 10 {
        issues.push(ClarityIssue {
            issue_type: IssueType::TooShort,
            description: IssueType::TooShort.description().to_string(),
            suggested_question: "请详细描述你的需求，包括目标、范围和预期结果".to_string(),
        });
    }

    // 2. 检查是否有明确目标
    let has_goal = GOAL_KEYWORDS.iter().any(|kw| prompt_lower.contains(kw));
    if !has_goal && word_count < 50 {
        issues.push(ClarityIssue {
            issue_type: IssueType::MissingGoal,
            description: IssueType::MissingGoal.description().to_string(),
            suggested_question: "你希望实现什么具体功能？请描述预期结果".to_string(),
        });
    }

    // 3. 检查技术栈（仅在提示词较短时才要求）
    let has_tech = TECH_STACK_KEYWORDS
        .iter()
        .any(|kw| prompt_lower.contains(kw));
    if !has_tech && word_count < 30 {
        issues.push(ClarityIssue {
            issue_type: IssueType::MissingTechStack,
            description: IssueType::MissingTechStack.description().to_string(),
            suggested_question: "你使用的是什么技术栈或编程语言？".to_string(),
        });
    }

    // 4. 检查文件路径（针对修改类任务）
    let is_modify_task = prompt_lower.contains("修改")
        || prompt_lower.contains("修复")
        || prompt_lower.contains("更新")
        || prompt_lower.contains("编辑")
        || prompt_lower.contains("fix")
        || prompt_lower.contains("modify")
        || prompt_lower.contains("update")
        || prompt_lower.contains("edit");
    let has_file_path = prompt.contains('/')
        || prompt.contains('\\')
        || prompt.contains(".rs")
        || prompt.contains(".py")
        || prompt.contains(".js")
        || prompt.contains(".ts")
        || prompt.contains(".go")
        || prompt.contains(".java")
        || prompt.contains(".cpp");
    if is_modify_task && !has_file_path && word_count < 80 {
        issues.push(ClarityIssue {
            issue_type: IssueType::MissingFilePath,
            description: IssueType::MissingFilePath.description().to_string(),
            suggested_question: "请指定要修改的文件路径".to_string(),
        });
    }

    // 5. 检查模糊词汇
    let vague_found: Vec<&str> = VAGUE_TERMS
        .iter()
        .filter(|term| prompt_lower.contains(*term))
        .copied()
        .collect();
    if !vague_found.is_empty() && word_count < 50 {
        let terms_str = vague_found
            .iter()
            .map(|t| format!("「{}」", t))
            .collect::<Vec<_>>()
            .join(", ");
        issues.push(ClarityIssue {
            issue_type: IssueType::VagueTerms,
            description: format!("{}: {}", IssueType::VagueTerms.description(), terms_str),
            suggested_question: format!(
                "你提到了{}，请具体说明期望的改进方向和衡量标准",
                terms_str
            ),
        });
    }

    // 6. 检查修复类任务是否包含错误信息
    let is_fix_task = prompt_lower.contains("修复")
        || prompt_lower.contains("解决")
        || prompt_lower.contains("bug")
        || prompt_lower.contains("error")
        || prompt_lower.contains("fix")
        || prompt_lower.contains("崩溃")
        || prompt_lower.contains("失败");
    let has_error_info = prompt_lower.contains("错误")
        || prompt_lower.contains("异常")
        || prompt_lower.contains("traceback")
        || prompt_lower.contains("stack trace")
        || prompt_lower.contains("panic")
        || prompt_lower.contains("报错")
        || prompt_lower.contains("cannot")
        || prompt_lower.contains("failed")
        || prompt_lower.contains("error:");
    if is_fix_task && !has_error_info && word_count < 60 {
        issues.push(ClarityIssue {
            issue_type: IssueType::MissingErrorInfo,
            description: IssueType::MissingErrorInfo.description().to_string(),
            suggested_question: "请提供具体的错误信息或堆栈跟踪".to_string(),
        });
    }

    // 7. 检查是否过于宽泛
    if word_count < 20
        && (prompt_lower.contains("所有")
            || prompt_lower.contains("全部")
            || prompt_lower.contains("系统")
            || prompt_lower.contains("整体"))
    {
        issues.push(ClarityIssue {
            issue_type: IssueType::TooBroad,
            description: IssueType::TooBroad.description().to_string(),
            suggested_question: "请求范围较广，建议先聚焦一个具体模块或功能".to_string(),
        });
    }

    // 生成建议问题列表
    for issue in &issues {
        suggested_questions.push(issue.suggested_question.clone());
    }

    // 计算分数（0-100）
    let base_score: u32 = if word_count >= 100 {
        80
    } else if word_count >= 50 {
        60
    } else if word_count >= 20 {
        40
    } else if word_count >= 10 {
        20
    } else {
        5
    };
    let penalty: u32 = issues.iter().map(|i| i.issue_type.severity_score()).sum();
    let score = base_score.saturating_sub(penalty).min(100);

    // 确定清晰度级别
    let level = if score >= 75 {
        ClarityLevel::Clear
    } else if score >= 50 {
        ClarityLevel::Acceptable
    } else if score >= 25 {
        ClarityLevel::Ambiguous
    } else {
        ClarityLevel::Vague
    };

    ClarityReport {
        prompt: prompt_trimmed.to_string(),
        level,
        issues,
        suggested_questions,
        word_count,
        score,
    }
}

impl IssueType {
    /// 获取严重度分数（用于扣分）
    fn severity_score(&self) -> u32 {
        match self {
            Self::TooShort => 25,
            Self::MissingGoal => 20,
            Self::MissingTechStack => 10,
            Self::MissingFilePath => 15,
            Self::VagueTerms => 15,
            Self::MissingErrorInfo => 20,
            Self::MissingContext => 15,
            Self::TooBroad => 15,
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
    fn test_clarity_level_needs_clarification() {
        assert!(!ClarityLevel::Clear.needs_clarification());
        assert!(!ClarityLevel::Acceptable.needs_clarification());
        assert!(ClarityLevel::Ambiguous.needs_clarification());
        assert!(ClarityLevel::Vague.needs_clarification());
    }

    #[test]
    fn test_clarity_level_severity() {
        assert_eq!(ClarityLevel::Clear.severity(), 0);
        assert_eq!(ClarityLevel::Acceptable.severity(), 1);
        assert_eq!(ClarityLevel::Ambiguous.severity(), 2);
        assert_eq!(ClarityLevel::Vague.severity(), 3);
    }

    #[test]
    fn test_clarity_level_display() {
        assert_eq!(ClarityLevel::Clear.to_string(), "清晰");
        assert_eq!(ClarityLevel::Vague.to_string(), "非常模糊");
    }

    #[test]
    fn test_analyze_clear_prompt() {
        let prompt = "请用 Rust 实现一个 HTTP 服务器，使用 axum 框架，监听 8080 端口，提供 /health 和 /api/users 两个端点。代码需要包含错误处理和日志记录。请创建 src/main.rs 和 src/handlers.rs 文件。";
        let report = analyze_clarity(prompt);

        assert!(report.score >= 60);
        assert!(matches!(
            report.level,
            ClarityLevel::Clear | ClarityLevel::Acceptable
        ));
    }

    #[test]
    fn test_analyze_vague_prompt() {
        let prompt = "优化一下";
        let report = analyze_clarity(prompt);

        assert!(report.score < 50);
        assert!(report.level.needs_clarification());
        assert!(!report.suggested_questions.is_empty());
    }

    #[test]
    fn test_analyze_too_short() {
        let prompt = "弄个";
        let report = analyze_clarity(prompt);

        assert!(report.word_count < 10);
        assert!(report
            .issues
            .iter()
            .any(|i| i.issue_type == IssueType::TooShort));
    }

    #[test]
    fn test_analyze_missing_goal() {
        let prompt = "这是一个关于系统的内容";
        let report = analyze_clarity(prompt);

        assert!(report
            .issues
            .iter()
            .any(|i| i.issue_type == IssueType::MissingGoal));
    }

    #[test]
    fn test_analyze_missing_tech_stack() {
        let prompt = "写个接口";
        let report = analyze_clarity(prompt);

        assert!(report
            .issues
            .iter()
            .any(|i| i.issue_type == IssueType::MissingTechStack));
    }

    #[test]
    fn test_analyze_missing_file_path() {
        let prompt = "修改函数，增加参数校验";
        let report = analyze_clarity(prompt);

        assert!(report
            .issues
            .iter()
            .any(|i| i.issue_type == IssueType::MissingFilePath));
    }

    #[test]
    fn test_analyze_vague_terms() {
        let prompt = "优化性能";
        let report = analyze_clarity(prompt);

        assert!(report
            .issues
            .iter()
            .any(|i| i.issue_type == IssueType::VagueTerms));
    }

    #[test]
    fn test_analyze_missing_error_info() {
        let prompt = "修复 bug，程序无法运行";
        let report = analyze_clarity(prompt);

        assert!(report
            .issues
            .iter()
            .any(|i| i.issue_type == IssueType::MissingErrorInfo));
    }

    #[test]
    fn test_analyze_fix_with_error_info() {
        let prompt = "修复 panic: index out of bounds，发生在 src/parser.rs 第 42 行的 parse_tokens 函数中。错误信息: thread 'main' panicked at 'index out of bounds: the len is 3 but the index is 5'";
        let report = analyze_clarity(prompt);

        // 包含错误信息，不应报 MissingErrorInfo
        assert!(!report
            .issues
            .iter()
            .any(|i| i.issue_type == IssueType::MissingErrorInfo));
    }

    #[test]
    fn test_analyze_too_broad() {
        let prompt = "处理所有";
        let report = analyze_clarity(prompt);

        assert!(report
            .issues
            .iter()
            .any(|i| i.issue_type == IssueType::TooBroad));
    }

    #[test]
    fn test_clarification_summary() {
        let prompt = "弄一下";
        let report = analyze_clarity(prompt);

        let summary = report.clarification_summary();
        assert!(summary.is_some());
        let summary = summary.unwrap();
        assert!(summary.contains("提示词清晰度"));
        assert!(summary.contains("建议补充"));
    }

    #[test]
    fn test_clarification_summary_clear() {
        let prompt = "请用 Rust 实现一个 HTTP 服务器，使用 axum 框架，监听 8080 端口，提供 /health 和 /api/users 两个端点。代码需要包含错误处理和日志记录。请创建 src/main.rs 和 src/handlers.rs 文件。";
        let report = analyze_clarity(prompt);

        // 清晰的提示词可能没有建议问题
        if report.suggested_questions.is_empty() {
            assert!(report.clarification_summary().is_none());
        }
    }

    #[test]
    fn test_score_decreases_with_issues() {
        let clear_prompt = "请用 Rust 实现一个 HTTP 服务器，使用 axum 框架，监听 8080 端口，提供 /health 和 /api/users 两个端点。代码需要包含错误处理和日志记录。请创建 src/main.rs 和 src/handlers.rs 文件。";
        let vague_prompt = "弄个";

        let clear_report = analyze_clarity(clear_prompt);
        let vague_report = analyze_clarity(vague_prompt);

        assert!(clear_report.score > vague_report.score);
    }

    #[test]
    fn test_word_count() {
        let report = analyze_clarity("hello world");
        assert_eq!(report.word_count, 11);
    }

    #[test]
    fn test_issue_type_description() {
        assert!(!IssueType::TooShort.description().is_empty());
        assert!(!IssueType::MissingGoal.description().is_empty());
        assert!(!IssueType::VagueTerms.description().is_empty());
    }
}
