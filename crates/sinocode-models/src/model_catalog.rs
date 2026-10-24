//! Per-model 元数据目录（对标 Pi 的 `Model` schema）
//!
//! 此前只有 provider 级能力位，模型的上下文窗口硬编码在 `router::get_context_window`，
//! 价格表硬编码在 `sinocode-core`。同一个模型在不同位置可能给出不同答案，未知模型
//! 则静默落到 200K / 无价格。本模块提供唯一的静态目录：
//!
//! - 上下文窗口、最大输出 token（路由、压缩预算使用）
//! - 每百万 token 价格（成本估算使用，未知价格显式为 `None`，不编造）
//! - 是否支持推理强度（`reasoning`，为 ReasoningEffort 接线提供依据）
//!
//! 匹配规则：精确匹配优先；其次「前缀 + 分隔符」匹配，使带日期/版本后缀的
//! 模型名（`claude-sonnet-4-20250514`、`gpt-5-2025-08-07`）命中基础条目，
//! 同时避免 `gpt-4` 误匹配 `gpt-4o`。带 provider 前缀的写法（`openai/gpt-4o`）
//! 按最后一段路径匹配。表内条目按「具体 → 通用」排列，先命中者生效。

use crate::pricing::ModelCost;

/// 单个模型的静态元数据
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelMeta {
    /// 上下文窗口（token）
    pub context_window: usize,
    /// 最大输出 token
    pub max_output_tokens: usize,
    /// 价格（USD / 百万 token）；未知价格显式为 `None`
    pub pricing: Option<ModelCost>,
    /// 是否支持 extended thinking / reasoning effort
    pub reasoning: bool,
}

const fn priced(
    context_window: usize,
    max_output_tokens: usize,
    input_usd_per_mtok: f64,
    output_usd_per_mtok: f64,
    reasoning: bool,
) -> ModelMeta {
    ModelMeta {
        context_window,
        max_output_tokens,
        pricing: Some(ModelCost {
            input_usd_per_mtok,
            output_usd_per_mtok,
            cache_read_usd_per_mtok: None,
            cache_write_usd_per_mtok: None,
        }),
        reasoning,
    }
}

const fn unpriced(context_window: usize, max_output_tokens: usize, reasoning: bool) -> ModelMeta {
    ModelMeta {
        context_window,
        max_output_tokens,
        pricing: None,
        reasoning,
    }
}

/// 静态模型目录（按「具体 → 通用」降序排列）
pub const MODEL_CATALOG: &[(&str, ModelMeta)] = &[
    // ── OpenAI reasoning ──
    ("o1-pro", priced(200_000, 100_000, 150.0, 600.0, true)),
    ("o1-mini", priced(128_000, 65_536, 1.1, 4.4, true)),
    ("o1", priced(200_000, 100_000, 15.0, 60.0, true)),
    ("o3-mini", priced(200_000, 100_000, 1.1, 4.4, true)),
    ("o3", priced(200_000, 100_000, 10.0, 40.0, true)),
    ("o4-mini", priced(200_000, 100_000, 1.1, 4.4, true)),
    // ── OpenAI 通用 ──
    ("gpt-5.4", unpriced(1_000_000, 128_000, true)),
    ("gpt-5", priced(256_000, 128_000, 1.25, 10.0, true)),
    ("gpt-4.1", priced(1_000_000, 32_768, 2.0, 8.0, false)),
    ("gpt-4o-mini", priced(128_000, 16_384, 0.15, 0.6, false)),
    ("gpt-4o", priced(128_000, 16_384, 2.5, 10.0, false)),
    ("gpt-4-turbo", priced(128_000, 4_096, 10.0, 30.0, false)),
    ("gpt-4", priced(8_192, 8_192, 30.0, 60.0, false)),
    ("gpt-3.5", priced(16_385, 4_096, 0.5, 1.5, false)),
    // ── Anthropic ──
    ("claude-opus-4-6", unpriced(1_000_000, 64_000, true)),
    ("claude-opus-4", priced(200_000, 32_000, 15.0, 75.0, true)),
    (
        "claude-sonnet-4-5",
        priced(1_000_000, 64_000, 3.0, 15.0, true),
    ),
    ("claude-sonnet-4", priced(200_000, 64_000, 3.0, 15.0, true)),
    ("claude-haiku-3", priced(200_000, 8_192, 0.8, 4.0, false)),
    ("claude-4-opus", priced(200_000, 32_000, 15.0, 75.0, true)),
    ("claude-4-sonnet", priced(200_000, 64_000, 3.0, 15.0, true)),
    (
        "claude-3-7-sonnet",
        priced(200_000, 64_000, 3.0, 15.0, true),
    ),
    (
        "claude-3-5-sonnet",
        priced(200_000, 8_192, 3.0, 15.0, false),
    ),
    ("claude-3-5-haiku", priced(200_000, 8_192, 0.8, 4.0, false)),
    ("claude-3-opus", priced(200_000, 4_096, 15.0, 75.0, false)),
    ("claude-3-haiku", priced(200_000, 4_096, 0.25, 1.25, false)),
    // ── Gemini ──
    (
        "gemini-2.5-pro",
        priced(1_048_576, 65_536, 1.25, 10.0, true),
    ),
    (
        "gemini-2.5-flash",
        priced(1_048_576, 65_536, 0.3, 2.5, false),
    ),
    ("gemini-2", priced(1_048_576, 8_192, 1.25, 5.0, false)),
    ("gemini-1.5-pro", priced(2_097_152, 8_192, 1.25, 5.0, false)),
    (
        "gemini-1.5-flash",
        priced(1_048_576, 8_192, 0.075, 0.3, false),
    ),
    // ── DeepSeek ──
    (
        "deepseek-v4-pro",
        priced(1_000_000, 64_000, 0.417, 0.833, true),
    ),
    (
        "deepseek-v4-flash",
        priced(1_000_000, 64_000, 0.139, 0.278, false),
    ),
    (
        "deepseek-reasoner",
        priced(131_072, 65_536, 0.55, 2.19, true),
    ),
    ("deepseek-chat", priced(131_072, 8_192, 0.27, 1.1, false)),
    // ── Qwen ──
    ("qwen-max", priced(128_000, 8_192, 2.4, 9.6, false)),
    ("qwen-plus", priced(128_000, 8_192, 0.4, 1.2, false)),
    ("qwen-turbo", priced(128_000, 8_192, 0.05, 0.2, false)),
    // ── 智谱 GLM ──
    ("glm-4.6", priced(202_752, 131_072, 0.6, 2.2, true)),
    ("glm-4", priced(128_000, 4_096, 0.7, 0.7, false)),
    ("glm-3", priced(128_000, 4_096, 0.3, 0.3, false)),
    // ── Moonshot ──
    ("kimi-k2", unpriced(262_144, 8_192, false)),
    ("moonshot-v1", unpriced(128_000, 4_096, false)),
];

/// 查找模型的静态元数据（未登记返回 `None`）
pub fn lookup(model: &str) -> Option<ModelMeta> {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let base = lower.rsplit('/').next().unwrap_or(lower.as_str());
    for candidate in [base, lower.as_str()] {
        if let Some((_, meta)) = MODEL_CATALOG
            .iter()
            .find(|(pattern, _)| model_matches(candidate, pattern))
        {
            return Some(*meta);
        }
    }
    None
}

/// 模型上下文窗口（未登记返回 `None`，由调用方决定兜底值）
pub fn context_window(model: &str) -> Option<usize> {
    lookup(model).map(|meta| meta.context_window)
}

/// 模型最大输出 token（未登记返回 `None`）
pub fn max_output_tokens(model: &str) -> Option<u32> {
    lookup(model).map(|meta| meta.max_output_tokens as u32)
}

/// 模型是否支持推理强度 / extended thinking
pub fn supports_reasoning(model: &str) -> bool {
    lookup(model).is_some_and(|meta| meta.reasoning)
}

/// 精确匹配，或「前缀 + 分隔符」匹配
///
/// 分隔符限制用于区分 `gpt-4` 与 `gpt-4o`、`claude-3-5-sonnet` 与
/// `claude-3-5-sonnet-20241022`。
fn model_matches(model: &str, pattern: &str) -> bool {
    model == pattern
        || model.strip_prefix(pattern).is_some_and(|rest| {
            rest.starts_with('-') || rest.starts_with('.') || rest.starts_with('_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_entries_are_sane() {
        for (pattern, meta) in MODEL_CATALOG {
            assert!(
                !pattern.is_empty() && *pattern == pattern.to_ascii_lowercase(),
                "pattern 必须为非空小写: {pattern}"
            );
            assert!(
                meta.context_window >= 8_192,
                "{pattern} 上下文窗口异常: {}",
                meta.context_window
            );
            assert!(
                meta.max_output_tokens > 0 && meta.max_output_tokens <= meta.context_window,
                "{pattern} 输出上限不合理: {} > {}",
                meta.max_output_tokens,
                meta.context_window
            );
            if let Some(cost) = meta.pricing {
                assert!(cost.input_usd_per_mtok >= 0.0, "{pattern} 输入价非法");
                assert!(cost.output_usd_per_mtok >= 0.0, "{pattern} 输出价非法");
            }
        }
    }

    #[test]
    fn catalog_patterns_are_unique() {
        let mut seen = HashSet::new();
        for (pattern, _) in MODEL_CATALOG {
            assert!(seen.insert(*pattern), "重复的 pattern: {pattern}");
        }
    }

    #[test]
    fn lookup_prefers_specific_entries() {
        assert_eq!(lookup("gpt-5.4").unwrap().context_window, 1_000_000);
        assert_eq!(lookup("gpt-5").unwrap().context_window, 256_000);
        assert_eq!(lookup("gpt-4o").unwrap().context_window, 128_000);
        assert_eq!(
            lookup("gpt-4o-mini")
                .unwrap()
                .pricing
                .unwrap()
                .input_usd_per_mtok,
            0.15
        );
        assert_eq!(
            lookup("claude-sonnet-4-5").unwrap().context_window,
            1_000_000
        );
        assert_eq!(
            lookup("claude-sonnet-4-20250514").unwrap().context_window,
            200_000
        );
    }

    #[test]
    fn lookup_handles_dated_and_provider_qualified_names() {
        assert_eq!(
            lookup("openai/gpt-4o-2024-08-06").unwrap().context_window,
            128_000
        );
        assert_eq!(lookup("gpt-5-2025-08-07").unwrap().context_window, 256_000);
        assert_eq!(lookup("deepseek-v4-pro").unwrap().context_window, 1_000_000);
        assert!(lookup("unknown-model").is_none());
        assert!(lookup("").is_none());
    }

    #[test]
    fn reasoning_flags_match_capability() {
        assert!(supports_reasoning("o3-mini"));
        assert!(supports_reasoning("claude-opus-4-6"));
        assert!(supports_reasoning("gemini-2.5-pro"));
        assert!(!supports_reasoning("gpt-4o"));
        assert!(!supports_reasoning("unknown-model"));
    }
}
