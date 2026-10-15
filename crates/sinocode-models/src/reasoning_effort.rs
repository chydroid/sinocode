// =============================================================================
// SinoCode Models - Reasoning Effort 推理努力阶梯
// =============================================================================
// 借鉴 jcode `reasoning.rs`：实现 OpenAI Responses API 的 reasoning_effort 阶梯，
// 支持 none/minimal/low/medium/high/xhigh/max 等多级推理预算控制。
//
// 与现有 EffortLevel（Fast/Normal/High/Ultra）的关系：
// - EffortLevel：Agent 级别的宏观工作流模式（影响模型选择、子代理并发、验证深度）
// - ReasoningEffort：Provider 级别的微观推理预算（控制 thinking tokens 数量）
// 两者正交：High EffortLevel 可搭配 low ReasoningEffort 使用强模型但减少思考。
// =============================================================================

use serde::{Deserialize, Serialize};

/// OpenAI Responses API 的推理努力级别（借鉴 jcode `reasoning_effort`）
///
/// 控制 thinking tokens 数量，影响推理深度和成本。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum ReasoningEffort {
    /// 不使用 thinking tokens
    None,
    /// 极少 thinking tokens（仅关键步骤）
    Minimal,
    /// 少量 thinking tokens
    Low,
    /// 中等 thinking tokens（默认）
    #[default]
    Medium,
    /// 大量 thinking tokens
    High,
    /// 超大量 thinking tokens（扩展推理）
    Xhigh,
    /// 最大 thinking tokens（极限推理）
    Max,
}

impl ReasoningEffort {
    /// OpenAI 原生支持的 effort 阶梯
    pub const OPENAI_LADDER: &'static [Self] = &[
        Self::None,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    /// 对应的字符串标识（用于 API 请求参数）
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// 从字符串解析（大小写不敏感，借鉴 jcode `canonical_reasoning_effort`）
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    /// 数值化等级（0-6），便于比较
    pub fn level(&self) -> u8 {
        match self {
            Self::None => 0,
            Self::Minimal => 1,
            Self::Low => 2,
            Self::Medium => 3,
            Self::High => 4,
            Self::Xhigh => 5,
            Self::Max => 6,
        }
    }

    /// 估算的 thinking tokens 预算（借鉴 jcode 推理预算控制）
    ///
    /// 返回该 effort 级别对应的大致 thinking tokens 上限。
    /// 实际值由 provider 决定，这里仅用于预算估算和 UI 展示。
    pub fn estimated_thinking_tokens(&self) -> u32 {
        match self {
            Self::None => 0,
            Self::Minimal => 512,
            Self::Low => 2048,
            Self::Medium => 8192,
            Self::High => 32768,
            Self::Xhigh => 65536,
            Self::Max => 131072,
        }
    }

    /// 从 EffortLevel 映射（sinocode 的宏观努力级别 → 推理预算）
    ///
    /// 默认映射：
    /// - Fast → Low（快速模式减少思考）
    /// - Normal → Medium
    /// - High → High
    /// - Ultra → Xhigh
    pub fn from_effort_level(effort: &crate::effort::EffortLevel) -> Self {
        use crate::effort::EffortLevel;
        match effort {
            EffortLevel::Fast => Self::Low,
            EffortLevel::Normal => Self::Medium,
            EffortLevel::High => Self::High,
            EffortLevel::Ultra => Self::Xhigh,
        }
    }

    /// 根据提供商和模型推断可用的 effort 阶梯
    /// （借鉴 jcode `inferred_reasoning_efforts`）
    ///
    /// 不同 provider 支持不同的 effort 阶梯：
    /// - OpenAI/OpenRouter: 完整阶梯
    /// - DeepSeek: 无 minimal/xhigh
    /// - Anthropic Claude: 取决于模型能力
    /// - 其他: 空阶梯（不支持 reasoning_effort）
    pub fn ladder_for(provider_name: Option<&str>, model_name: Option<&str>) -> Vec<Self> {
        let provider = provider_name.unwrap_or_default().to_ascii_lowercase();
        let model = model_name.unwrap_or_default().to_ascii_lowercase();

        // OpenRouter: 完整阶梯但 max 与 xhigh 同义（不含 max）
        if provider.contains("openrouter") {
            return vec![
                Self::None,
                Self::Minimal,
                Self::Low,
                Self::Medium,
                Self::High,
                Self::Xhigh,
            ];
        }

        // DeepSeek: 无 minimal/xhigh
        if provider.contains("deepseek") || model.contains("deepseek") {
            return vec![Self::None, Self::Low, Self::Medium, Self::High, Self::Max];
        }

        // OpenAI / OpenAI 兼容
        let is_openai_model = model.starts_with("gpt-")
            || model.starts_with("o1")
            || model.starts_with("o3")
            || model.starts_with("o4")
            || model.starts_with("o5");
        if provider.contains("openai") || provider.contains("codex") || is_openai_model {
            return Self::OPENAI_LADDER.to_vec();
        }

        // Anthropic Claude（简化处理：所有 Claude 模型都支持标准阶梯）
        let is_anthropic = provider.contains("anthropic")
            || provider.contains("claude")
            || model.starts_with("claude-");
        if is_anthropic {
            return vec![Self::None, Self::Low, Self::Medium, Self::High];
        }

        // 其他 provider 不支持 reasoning_effort
        Vec::new()
    }

    /// 是否为该 provider/model 支持的合法值
    pub fn is_supported_for(self, provider_name: Option<&str>, model_name: Option<&str>) -> bool {
        Self::ladder_for(provider_name, model_name).contains(&self)
    }
}

impl std::fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effort::EffortLevel;

    #[test]
    fn test_default_is_medium() {
        assert_eq!(ReasoningEffort::default(), ReasoningEffort::Medium);
    }

    #[test]
    fn test_as_str_and_from_str_roundtrip() {
        for &effort in ReasoningEffort::OPENAI_LADDER {
            let s = effort.as_str();
            assert_eq!(ReasoningEffort::from_str(s), Some(effort));
        }
    }

    #[test]
    fn test_from_str_case_insensitive() {
        assert_eq!(
            ReasoningEffort::from_str("HIGH"),
            Some(ReasoningEffort::High)
        );
        assert_eq!(
            ReasoningEffort::from_str("Medium"),
            Some(ReasoningEffort::Medium)
        );
        assert_eq!(
            ReasoningEffort::from_str("  none  "),
            Some(ReasoningEffort::None)
        );
    }

    #[test]
    fn test_from_str_invalid() {
        assert_eq!(ReasoningEffort::from_str("invalid"), None);
        assert_eq!(ReasoningEffort::from_str(""), None);
    }

    #[test]
    fn test_level_ordering() {
        assert!(ReasoningEffort::None.level() < ReasoningEffort::Minimal.level());
        assert!(ReasoningEffort::Minimal.level() < ReasoningEffort::Low.level());
        assert!(ReasoningEffort::Low.level() < ReasoningEffort::Medium.level());
        assert!(ReasoningEffort::Medium.level() < ReasoningEffort::High.level());
        assert!(ReasoningEffort::High.level() < ReasoningEffort::Xhigh.level());
        assert!(ReasoningEffort::Xhigh.level() < ReasoningEffort::Max.level());
    }

    #[test]
    fn test_estimated_thinking_tokens_monotonic() {
        let tokens: Vec<u32> = ReasoningEffort::OPENAI_LADDER
            .iter()
            .map(|e| e.estimated_thinking_tokens())
            .collect();
        for i in 1..tokens.len() {
            assert!(
                tokens[i - 1] < tokens[i],
                "tokens should be monotonic at index {}",
                i
            );
        }
    }

    #[test]
    fn test_from_effort_level_mapping() {
        assert_eq!(
            ReasoningEffort::from_effort_level(&EffortLevel::Fast),
            ReasoningEffort::Low
        );
        assert_eq!(
            ReasoningEffort::from_effort_level(&EffortLevel::Normal),
            ReasoningEffort::Medium
        );
        assert_eq!(
            ReasoningEffort::from_effort_level(&EffortLevel::High),
            ReasoningEffort::High
        );
        assert_eq!(
            ReasoningEffort::from_effort_level(&EffortLevel::Ultra),
            ReasoningEffort::Xhigh
        );
    }

    #[test]
    fn test_ladder_for_openai() {
        let ladder = ReasoningEffort::ladder_for(Some("openai"), Some("gpt-5"));
        assert_eq!(ladder, ReasoningEffort::OPENAI_LADDER.to_vec());
    }

    #[test]
    fn test_ladder_for_openrouter() {
        let ladder = ReasoningEffort::ladder_for(Some("openrouter"), None);
        assert!(ladder.contains(&ReasoningEffort::Minimal));
        assert!(ladder.contains(&ReasoningEffort::Xhigh));
        assert!(
            !ladder.contains(&ReasoningEffort::Max),
            "OpenRouter 不支持 max"
        );
    }

    #[test]
    fn test_ladder_for_deepseek() {
        let ladder = ReasoningEffort::ladder_for(Some("deepseek"), None);
        assert!(
            !ladder.contains(&ReasoningEffort::Minimal),
            "DeepSeek 无 minimal"
        );
        assert!(
            !ladder.contains(&ReasoningEffort::Xhigh),
            "DeepSeek 无 xhigh"
        );
        assert!(ladder.contains(&ReasoningEffort::Max));
    }

    #[test]
    fn test_ladder_for_anthropic() {
        let ladder = ReasoningEffort::ladder_for(Some("anthropic"), Some("claude-sonnet-4"));
        assert!(ladder.contains(&ReasoningEffort::None));
        assert!(ladder.contains(&ReasoningEffort::Low));
        assert!(ladder.contains(&ReasoningEffort::Medium));
        assert!(ladder.contains(&ReasoningEffort::High));
        assert!(!ladder.contains(&ReasoningEffort::Xhigh));
    }

    #[test]
    fn test_ladder_for_unknown_provider() {
        let ladder = ReasoningEffort::ladder_for(Some("unknown_provider"), Some("unknown-model"));
        assert!(ladder.is_empty(), "未知 provider 应返回空阶梯");
    }

    #[test]
    fn test_is_supported_for() {
        assert!(ReasoningEffort::High.is_supported_for(Some("openai"), Some("gpt-5")));
        assert!(!ReasoningEffort::Max.is_supported_for(Some("openrouter"), None));
        assert!(!ReasoningEffort::Minimal.is_supported_for(Some("deepseek"), None));
    }

    #[test]
    fn test_display() {
        assert_eq!(format!("{}", ReasoningEffort::None), "none");
        assert_eq!(format!("{}", ReasoningEffort::Medium), "medium");
        assert_eq!(format!("{}", ReasoningEffort::Xhigh), "xhigh");
    }

    #[test]
    fn test_serialization() {
        let effort = ReasoningEffort::High;
        let json = serde_json::to_string(&effort).unwrap();
        assert_eq!(json, "\"high\"");

        let back: ReasoningEffort = serde_json::from_str("\"high\"").unwrap();
        assert_eq!(back, ReasoningEffort::High);
    }

    #[test]
    fn test_all_variants_serialize_roundtrip() {
        for &effort in ReasoningEffort::OPENAI_LADDER {
            let json = serde_json::to_string(&effort).unwrap();
            let back: ReasoningEffort = serde_json::from_str(&json).unwrap();
            assert_eq!(back, effort);
        }
    }
}
