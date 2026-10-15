// =============================================================================
// SinoCode Models - Agent 努力级别（Velocity 模式）
// =============================================================================
// 对标 Claude Code 的 /fast、normal、/xhigh 和 Ultra Code 动态工作流模式。
// 努力级别控制 Agent 的深度和成本，影响模型选择、验证深度、子代理并发数等。
// =============================================================================

use serde::{Deserialize, Serialize};

/// Agent 努力级别 - 控制 Agent 的深度和成本
///
/// 对标 Claude Code 的 effort levels：
/// - `/fast` (Fast): 2.5x faster, 3x cheaper，使用便宜模型，跳过详细验证
/// - `normal` (Normal): 默认模式，标准模型和流程
/// - `/xhigh` (High): 最强模型，全面验证
/// - `Ultra`: Claude Code 的 Ultra Code 模式，动态工作流，最多 100 个子代理并行
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "snake_case")]
pub enum EffortLevel {
    /// 快速模式 - 使用便宜的模型、跳过详细验证
    /// 对标 Claude Code 的 /fast (2.5x faster, 3x cheaper)
    Fast,
    /// 标准模式 - 默认
    #[default]
    Normal,
    /// 高级模式 - 使用最强模型、全面验证
    /// 对标 Claude Code 的 /xhigh
    High,
    /// 超级模式 - 动态工作流、多子代理并行
    /// 对标 Claude Code 的 Ultra Code
    Ultra,
}

impl EffortLevel {
    /// 根据努力级别选择模型名后缀
    /// Fast → haiku/cheaper model, Normal → sonnet, High/Ultra → opus
    pub fn model_suffix(&self) -> &str {
        match self {
            Self::Fast => "fast",
            Self::Normal => "default",
            Self::High => "high",
            Self::Ultra => "ultra",
        }
    }

    /// 是否跳过代码审查步骤
    pub fn skip_review(&self) -> bool {
        matches!(self, Self::Fast)
    }

    /// 子代理的最大并发数
    /// Fast: 1 (串行), Normal: 5, High: 10, Ultra: 100 (对标 Claude Code Dynamic Workflows)
    pub fn max_parallel_subagents(&self) -> usize {
        match self {
            Self::Fast => 1,
            Self::Normal => 5,
            Self::High => 10,
            Self::Ultra => 100,
        }
    }

    /// 是否使用工作区隔离（High 和 Ultra 模式使用 git worktree 隔离）
    pub fn use_worktree_isolation(&self) -> bool {
        matches!(self, Self::High | Self::Ultra)
    }
}

impl std::fmt::Display for EffortLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Fast => "快速",
            Self::Normal => "标准",
            Self::High => "高级",
            Self::Ultra => "超级",
        };
        write!(f, "{}", name)
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_effort_level_default() {
        let level = EffortLevel::default();
        assert_eq!(level, EffortLevel::Normal);
    }

    #[test]
    fn test_effort_level_model_suffix() {
        assert_eq!(EffortLevel::Fast.model_suffix(), "fast");
        assert_eq!(EffortLevel::Normal.model_suffix(), "default");
        assert_eq!(EffortLevel::High.model_suffix(), "high");
        assert_eq!(EffortLevel::Ultra.model_suffix(), "ultra");
    }

    #[test]
    fn test_effort_level_skip_review() {
        assert!(EffortLevel::Fast.skip_review());
        assert!(!EffortLevel::Normal.skip_review());
        assert!(!EffortLevel::High.skip_review());
        assert!(!EffortLevel::Ultra.skip_review());
    }

    #[test]
    fn test_effort_level_max_parallel_subagents() {
        assert_eq!(EffortLevel::Fast.max_parallel_subagents(), 1);
        assert_eq!(EffortLevel::Normal.max_parallel_subagents(), 5);
        assert_eq!(EffortLevel::High.max_parallel_subagents(), 10);
        assert_eq!(EffortLevel::Ultra.max_parallel_subagents(), 100);
    }

    #[test]
    fn test_effort_level_worktree_isolation() {
        assert!(!EffortLevel::Fast.use_worktree_isolation());
        assert!(!EffortLevel::Normal.use_worktree_isolation());
        assert!(EffortLevel::High.use_worktree_isolation());
        assert!(EffortLevel::Ultra.use_worktree_isolation());
    }

    #[test]
    fn test_effort_level_display() {
        assert_eq!(format!("{}", EffortLevel::Fast), "快速");
        assert_eq!(format!("{}", EffortLevel::Normal), "标准");
        assert_eq!(format!("{}", EffortLevel::High), "高级");
        assert_eq!(format!("{}", EffortLevel::Ultra), "超级");
    }

    #[test]
    fn test_effort_level_serialization() {
        let level = EffortLevel::Fast;
        let json = serde_json::to_string(&level).unwrap();
        assert_eq!(json, "\"fast\"");

        let deserialized: EffortLevel = serde_json::from_str("\"normal\"").unwrap();
        assert_eq!(deserialized, EffortLevel::Normal);
    }

    #[test]
    fn test_effort_level_all_variants_serialize() {
        let variants = vec![
            EffortLevel::Fast,
            EffortLevel::Normal,
            EffortLevel::High,
            EffortLevel::Ultra,
        ];
        for variant in variants {
            let json = serde_json::to_string(&variant).unwrap();
            let back: EffortLevel = serde_json::from_str(&json).unwrap();
            assert_eq!(variant, back);
        }
    }
}
