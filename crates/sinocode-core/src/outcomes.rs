// =============================================================================
// SinoCode Core - Outcomes 成功标准系统
// =============================================================================
// 参考 Claude Code 的 Outcomes 功能：定义成功标准，独立评分器评判结果。
//
// 设计理念：
//   - 定义任务成功的标准，使用独立评分器评判结果
//   - 支持多种预设标准（代码审查、功能实现等）
//   - 评分维度可配置，每个维度有权重
//   - 评分逻辑通过子代理实现，本模块只定义数据结构
//
// ⚠️ 状态：孤岛模块（R10-DEEP-016 标记）
// Outcome 的所有预设构造器（code_review / feature_implementation / bug_fix）
// 和 OutcomeGrade::evaluate 从未被项目内任何生产代码调用，仅在 lib.rs
// 通过 pub use 重新导出但无消费者。模块内部形成闭合调用链
// （evaluate 调用 calculate_weighted_score），但顶层入口从未被触发。
//
// 注意：dev_data.rs 中的 InteractionOutcome 是不同类型，与本模块无关。
// agent_mode.rs 中的 test_tool_whitelist_review_contains_code_review 是测试
// 函数名包含 "code_review" 字样，并非调用 Outcome::code_review()。
//
// 当前仅作为设计储备保留。如需启用，最自然的接入点是在 agent.rs
// 完成任务后调用 OutcomeGrade::evaluate 评判结果，并据此触发 retry 或
// 标记任务完成。
// =============================================================================

use serde::{Deserialize, Serialize};

/// 成功标准
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    /// 标准 ID
    pub id: String,
    /// 标准描述
    pub description: String,
    /// 评分维度
    pub criteria: Vec<Criterion>,
    /// 最低通过分数
    pub passing_score: f64,
    /// 最大修订次数
    pub max_revisions: u32,
}

/// 评分维度
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Criterion {
    /// 维度名称
    pub name: String,
    /// 维度描述
    pub description: String,
    /// 权重 (0.0-1.0)
    pub weight: f64,
}

/// 评分结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutcomeGrade {
    /// 标准 ID
    pub outcome_id: String,
    /// 总分 (0.0-1.0)
    pub score: f64,
    /// 是否通过
    pub passed: bool,
    /// 各维度评分
    pub criterion_scores: Vec<CriterionScore>,
    /// 改进建议
    pub improvement_suggestions: Vec<String>,
    /// 修订次数
    pub revision_count: u32,
}

/// 维度评分
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CriterionScore {
    /// 维度名称
    pub name: String,
    /// 分数 (0.0-1.0)
    pub score: f64,
    /// 评语
    pub comment: String,
}

impl Outcome {
    /// 创建代码审查标准
    pub fn code_review() -> Self {
        Self {
            id: "code_review".to_string(),
            description: "代码审查标准".to_string(),
            criteria: vec![
                Criterion {
                    name: "正确性".to_string(),
                    description: "代码是否正确实现了需求".to_string(),
                    weight: 0.4,
                },
                Criterion {
                    name: "安全性".to_string(),
                    description: "代码是否存在安全漏洞".to_string(),
                    weight: 0.25,
                },
                Criterion {
                    name: "可维护性".to_string(),
                    description: "代码是否易于理解和维护".to_string(),
                    weight: 0.2,
                },
                Criterion {
                    name: "性能".to_string(),
                    description: "代码是否有明显的性能问题".to_string(),
                    weight: 0.15,
                },
            ],
            passing_score: 0.7,
            max_revisions: 3,
        }
    }

    /// 创建功能实现标准
    pub fn feature_implementation() -> Self {
        Self {
            id: "feature_implementation".to_string(),
            description: "功能实现标准".to_string(),
            criteria: vec![
                Criterion {
                    name: "功能完整性".to_string(),
                    description: "所有需求是否都已实现".to_string(),
                    weight: 0.35,
                },
                Criterion {
                    name: "测试覆盖".to_string(),
                    description: "是否有足够的测试覆盖".to_string(),
                    weight: 0.25,
                },
                Criterion {
                    name: "代码质量".to_string(),
                    description: "代码是否符合项目规范".to_string(),
                    weight: 0.2,
                },
                Criterion {
                    name: "文档".to_string(),
                    description: "是否有必要的文档和注释".to_string(),
                    weight: 0.1,
                },
                Criterion {
                    name: "边界处理".to_string(),
                    description: "是否处理了边界情况和错误".to_string(),
                    weight: 0.1,
                },
            ],
            passing_score: 0.7,
            max_revisions: 3,
        }
    }

    /// 创建 Bug 修复标准
    pub fn bug_fix() -> Self {
        Self {
            id: "bug_fix".to_string(),
            description: "Bug 修复标准".to_string(),
            criteria: vec![
                Criterion {
                    name: "问题解决".to_string(),
                    description: "Bug 是否被完全修复".to_string(),
                    weight: 0.4,
                },
                Criterion {
                    name: "根因分析".to_string(),
                    description: "是否找到了根本原因而非只修复表面症状".to_string(),
                    weight: 0.25,
                },
                Criterion {
                    name: "回归风险".to_string(),
                    description: "修复是否引入了新的问题".to_string(),
                    weight: 0.2,
                },
                Criterion {
                    name: "测试验证".to_string(),
                    description: "是否有测试验证修复有效".to_string(),
                    weight: 0.15,
                },
            ],
            passing_score: 0.7,
            max_revisions: 2,
        }
    }

    /// 计算加权总分
    pub fn calculate_weighted_score(&self, scores: &[CriterionScore]) -> f64 {
        let mut total = 0.0;
        let mut total_weight = 0.0;

        for criterion in &self.criteria {
            if let Some(cs) = scores.iter().find(|s| s.name == criterion.name) {
                total += cs.score * criterion.weight;
                total_weight += criterion.weight;
            }
        }

        if total_weight > 0.0 {
            total / total_weight
        } else {
            0.0
        }
    }
}

impl OutcomeGrade {
    /// 根据评分和通过分数判断是否通过
    pub fn evaluate(
        outcome: &Outcome,
        criterion_scores: Vec<CriterionScore>,
        revision_count: u32,
    ) -> Self {
        let score = outcome.calculate_weighted_score(&criterion_scores);
        let passed = score >= outcome.passing_score;

        // 生成改进建议
        let mut improvement_suggestions = Vec::new();
        for cs in &criterion_scores {
            if cs.score < 0.7 {
                improvement_suggestions.push(format!(
                    "{}: 评分 {:.1}/1.0 - {}",
                    cs.name, cs.score, cs.comment
                ));
            }
        }

        Self {
            outcome_id: outcome.id.clone(),
            score,
            passed,
            criterion_scores,
            improvement_suggestions,
            revision_count,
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
    fn test_outcome_code_review() {
        let outcome = Outcome::code_review();
        assert_eq!(outcome.id, "code_review");
        assert_eq!(outcome.criteria.len(), 4);
        assert!((outcome.passing_score - 0.7).abs() < f64::EPSILON);

        // 验证权重总和为 1.0
        let total_weight: f64 = outcome.criteria.iter().map(|c| c.weight).sum();
        assert!((total_weight - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_outcome_feature_implementation() {
        let outcome = Outcome::feature_implementation();
        assert_eq!(outcome.id, "feature_implementation");
        assert_eq!(outcome.criteria.len(), 5);

        let total_weight: f64 = outcome.criteria.iter().map(|c| c.weight).sum();
        assert!((total_weight - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_outcome_bug_fix() {
        let outcome = Outcome::bug_fix();
        assert_eq!(outcome.id, "bug_fix");
        assert_eq!(outcome.criteria.len(), 4);

        let total_weight: f64 = outcome.criteria.iter().map(|c| c.weight).sum();
        assert!((total_weight - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_calculate_weighted_score() {
        let outcome = Outcome::code_review();
        let scores = vec![
            CriterionScore {
                name: "正确性".to_string(),
                score: 0.9,
                comment: "很好".to_string(),
            },
            CriterionScore {
                name: "安全性".to_string(),
                score: 0.8,
                comment: "基本安全".to_string(),
            },
            CriterionScore {
                name: "可维护性".to_string(),
                score: 0.7,
                comment: "一般".to_string(),
            },
            CriterionScore {
                name: "性能".to_string(),
                score: 0.6,
                comment: "有优化空间".to_string(),
            },
        ];

        let score = outcome.calculate_weighted_score(&scores);
        // 加权: 0.9*0.4 + 0.8*0.25 + 0.7*0.2 + 0.6*0.15 = 0.36 + 0.20 + 0.14 + 0.09 = 0.79
        assert!((score - 0.79).abs() < f64::EPSILON);
    }

    #[test]
    fn test_outcome_grade_evaluate_pass() {
        let outcome = Outcome::code_review();
        let scores = vec![
            CriterionScore {
                name: "正确性".to_string(),
                score: 0.9,
                comment: "很好".to_string(),
            },
            CriterionScore {
                name: "安全性".to_string(),
                score: 0.8,
                comment: "基本安全".to_string(),
            },
            CriterionScore {
                name: "可维护性".to_string(),
                score: 0.7,
                comment: "一般".to_string(),
            },
            CriterionScore {
                name: "性能".to_string(),
                score: 0.6,
                comment: "有优化空间".to_string(),
            },
        ];

        let grade = OutcomeGrade::evaluate(&outcome, scores, 0);
        assert!(grade.passed);
        assert!(grade.score >= 0.7);
    }

    #[test]
    fn test_outcome_grade_evaluate_fail() {
        let outcome = Outcome::code_review();
        let scores = vec![
            CriterionScore {
                name: "正确性".to_string(),
                score: 0.5,
                comment: "有多处错误".to_string(),
            },
            CriterionScore {
                name: "安全性".to_string(),
                score: 0.4,
                comment: "存在安全漏洞".to_string(),
            },
            CriterionScore {
                name: "可维护性".to_string(),
                score: 0.5,
                comment: "代码混乱".to_string(),
            },
            CriterionScore {
                name: "性能".to_string(),
                score: 0.3,
                comment: "性能很差".to_string(),
            },
        ];

        let grade = OutcomeGrade::evaluate(&outcome, scores, 1);
        assert!(!grade.passed);
        assert!(grade.score < 0.7);
        assert!(!grade.improvement_suggestions.is_empty());
    }

    #[test]
    fn test_outcome_serialization() {
        let outcome = Outcome::code_review();
        let json = serde_json::to_string(&outcome).unwrap();
        let deserialized: Outcome = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.id, "code_review");
        assert_eq!(deserialized.criteria.len(), 4);
    }

    #[test]
    fn test_criterion_serialization() {
        let criterion = Criterion {
            name: "测试".to_string(),
            description: "测试维度".to_string(),
            weight: 0.5,
        };
        let json = serde_json::to_string(&criterion).unwrap();
        let deserialized: Criterion = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.name, "测试");
        assert!((deserialized.weight - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn test_outcome_grade_serialization() {
        let grade = OutcomeGrade {
            outcome_id: "test".to_string(),
            score: 0.85,
            passed: true,
            criterion_scores: vec![CriterionScore {
                name: "正确性".to_string(),
                score: 0.9,
                comment: "很好".to_string(),
            }],
            improvement_suggestions: vec![],
            revision_count: 0,
        };
        let json = serde_json::to_string(&grade).unwrap();
        let deserialized: OutcomeGrade = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.outcome_id, "test");
        assert!(deserialized.passed);
        assert!((deserialized.score - 0.85).abs() < f64::EPSILON);
    }
}
