// =============================================================================
// SinoCode Core - Intelligent Context Management（智能上下文管理）
// =============================================================================
// 借鉴 MiMo-Code 的 Intelligent Context Management 设计：
// 1. 上下文重建：从检查点 + 持久化记忆重建压缩后的上下文
// 2. 预算注入：将相关记忆按 Token 预算注入到上下文
// 3. 自动检查点决策：根据上下文窗口使用率决定何时保存检查点
//
// 工作流程：
//   当上下文接近窗口上限触发压缩时：
//   a) 保存当前关键状态为检查点（写入 persistent_memory）
//   b) 压缩历史消息（已有 4 层管线）
//   c) 用当前用户查询检索相关记忆
//   d) 按预算将记忆注入到压缩后的上下文顶部
//
// ⚠️ 状态：孤岛模块（R10-DEEP-016 标记）
// ContextRebuilder 的所有公开 API（new / rebuild / decide_checkpoint）从未被
// 项目内任何生产代码调用，仅在 lib.rs 通过 pub use 重新导出但无消费者。
// 模块内部形成闭合调用链（rebuild 调用 allocated 等），但顶层入口
// ContextRebuilder::new 从未在生产路径被构造。
//
// 当前仅作为设计储备保留。如需启用，最自然的接入点是在 agent.rs
// force_compact_context / step_compact 完成后调用 ContextRebuilder::rebuild
// 从 persistent_memory 重建上下文，并在 step_build_prompt 之前调用
// decide_checkpoint 决定是否保存检查点。
// =============================================================================

use crate::error::CoreResult;
use crate::persistent_memory::PersistentMemoryStore;
use crate::token_counter::TokenCounter;
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

/// 上下文重建的预算分配策略
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextRebuildBudget {
    /// 总预算（tokens）
    pub total_budget: usize,
    /// 持久化记忆注入预算（占总预算的比例）
    pub memory_ratio: f64,
    /// 检查点摘要预算（占总预算的比例）
    pub checkpoint_ratio: f64,
    /// 最近对话保留预算（占总预算的比例）
    pub recent_ratio: f64,
}

impl Default for ContextRebuildBudget {
    fn default() -> Self {
        Self {
            total_budget: 8_000,
            memory_ratio: 0.25,     // 25% 给记忆
            checkpoint_ratio: 0.15, // 15% 给检查点摘要
            recent_ratio: 0.60,     // 60% 给最近对话
        }
    }
}

impl ContextRebuildBudget {
    /// 计算各部分的实际 Token 预算
    pub fn allocated(&self) -> BudgetAllocation {
        BudgetAllocation {
            memory: ((self.total_budget as f64 * self.memory_ratio) as usize).max(500),
            checkpoint: ((self.total_budget as f64 * self.checkpoint_ratio) as usize).max(300),
            recent: ((self.total_budget as f64 * self.recent_ratio) as usize).max(1000),
        }
    }
}

/// 预算分配结果
#[derive(Debug, Clone, Copy)]
pub struct BudgetAllocation {
    pub memory: usize,
    pub checkpoint: usize,
    pub recent: usize,
}

/// 重建的上下文片段
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebuiltContext {
    /// 注入的记忆文本（已按预算截断）
    pub memory_injection: String,
    /// 检查点摘要文本
    pub checkpoint_summary: String,
    /// 使用的 Token 数估算
    pub estimated_tokens: usize,
    /// 检索到的记忆条数
    pub memory_count: usize,
}

/// 自动检查点决策结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointDecision {
    /// 是否应该保存检查点
    pub should_save: bool,
    /// 触发原因
    pub reason: String,
    /// 当前上下文使用率（0.0 - 1.0）
    pub context_usage: f64,
    /// 建议的检查点标题
    pub suggested_title: String,
    /// 是否为增量更新（借鉴 MiMo-Code：非首次触发即为增量）
    ///
    /// 在 20%/45%/70% 三档中，首次触发为全量保存，后续为增量更新。
    /// 增量模式下只更新易变区段（当前工作/错误修复/运行时状态），
    /// 保留稳定区段（设计决策/跨任务知识等）。
    pub is_incremental: bool,
}

/// 上下文重建器
///
/// 结合 PersistentMemoryStore 和 TokenCounter，在上下文压缩后重建有用的上下文。
pub struct ContextRebuilder<'a> {
    memory_store: &'a PersistentMemoryStore,
}

impl<'a> ContextRebuilder<'a> {
    /// 创建上下文重建器
    pub fn new(memory_store: &'a PersistentMemoryStore) -> Self {
        Self { memory_store }
    }

    /// 重建上下文
    ///
    /// 在上下文压缩后调用，根据当前查询检索相关记忆并注入。
    ///
    /// # 参数
    /// - `query`: 当前用户查询（用于检索相关记忆）
    /// - `checkpoint_summary`: 最近检查点的摘要（可为空）
    /// - `budget`: 重建预算分配
    pub fn rebuild(
        &self,
        query: &str,
        checkpoint_summary: &str,
        budget: &ContextRebuildBudget,
    ) -> CoreResult<RebuiltContext> {
        let alloc = budget.allocated();
        debug!(
            "重建上下文: 总预算={}, 记忆={}, 检查点={}, 最近={}",
            budget.total_budget, alloc.memory, alloc.checkpoint, alloc.recent
        );

        // 1. 检索相关记忆并按预算截断
        let (memory_text, memory_count) = self.inject_memory(query, alloc.memory)?;

        // 2. 截断检查点摘要
        let checkpoint_text = Self::truncate_to_budget(checkpoint_summary, alloc.checkpoint);

        // 3. 估算总 Token 数
        let estimated_tokens =
            TokenCounter::count_tokens(&memory_text) + TokenCounter::count_tokens(&checkpoint_text);

        info!(
            "上下文重建完成: 注入 {} 条记忆, 估算 {} tokens",
            memory_count, estimated_tokens
        );

        Ok(RebuiltContext {
            memory_injection: memory_text,
            checkpoint_summary: checkpoint_text,
            estimated_tokens,
            memory_count,
        })
    }

    /// 注入相关记忆（按预算截断）
    fn inject_memory(&self, query: &str, budget_tokens: usize) -> CoreResult<(String, usize)> {
        if query.trim().is_empty() {
            return Ok((String::new(), 0));
        }

        // 先尝试用查询检索；仅注入与当前查询真正相关的记忆。
        // 原实现曾在无匹配时回退注入"最新的项目级/决策级记忆"——这与 inject_context 的兜底
        // 一样是错误思维：会把与当前任务无关的旧总结（如数小时前的 readme 修改）带进压缩后
        // 的上下文，导致压缩后模型误把旧总结当成当前任务的最终总结。此处不再兜底，无匹配即不注入。
        let results = self.memory_store.search(query, 10)?;
        if results.is_empty() {
            return Ok((String::new(), 0));
        }

        let mut parts = vec!["[相关记忆]".to_string()];
        let mut used_tokens = TokenCounter::count_tokens("[相关记忆]");
        let mut count = 0;

        for r in &results {
            let line = format!(
                "- [{}] {}: {}",
                r.entry.category.as_str(),
                r.entry.title,
                Self::truncate_to_budget(&r.entry.content, 200)
            );
            let line_tokens = TokenCounter::count_tokens(&line);
            if used_tokens + line_tokens > budget_tokens {
                break;
            }
            parts.push(line);
            used_tokens += line_tokens;
            count += 1;
            // 增加引用计数
            self.memory_store.increment_reference(&r.entry.id)?;
        }

        if count == 0 {
            return Ok((String::new(), 0));
        }

        Ok((parts.join("\n"), count))
    }

    /// 将文本截断到指定 Token 预算内
    fn truncate_to_budget(text: &str, budget_tokens: usize) -> String {
        if text.is_empty() {
            return String::new();
        }
        let total_tokens = TokenCounter::count_tokens(text);
        if total_tokens <= budget_tokens {
            return text.to_string();
        }

        // 按字符比例估算截断位置
        let ratio = budget_tokens as f64 / total_tokens as f64;
        let chars: Vec<char> = text.chars().collect();
        let target_chars = (chars.len() as f64 * ratio * 0.9) as usize; // 0.9 留安全余量
        let truncated: String = chars.iter().take(target_chars).collect();
        format!("{}...", truncated.trim_end())
    }

    /// 自动检查点决策
    ///
    /// 根据当前上下文使用率和上次检查点时间，决定是否应该保存检查点。
    ///
    /// # 参数
    /// - `current_tokens`: 当前已使用的 Token 数
    /// - `max_tokens`: 上下文窗口总容量
    /// - `messages_since_last_checkpoint`: 自上次检查点以来的消息数
    /// - `last_query`: 最近用户查询（用于生成检查点标题）
    pub fn decide_checkpoint(
        &self,
        current_tokens: usize,
        max_tokens: usize,
        messages_since_last_checkpoint: usize,
        last_query: &str,
    ) -> CheckpointDecision {
        let usage = if max_tokens > 0 {
            current_tokens as f64 / max_tokens as f64
        } else {
            0.0
        };

        // ── 多档位增量检查点触发（借鉴 MiMo-Code）──
        // MiMo-Code 的核心洞察："延迟提取是错误的"——在上下文 95% 满时才压缩，
        // 模型能力已经退化（lost-in-the-middle）。改用早提取策略：
        // 在 20%/45%/70% 三个固定位置触发，每次是增量更新前一个检查点。
        //
        // 档位 1：20% — 首次提取（全量保存）
        if (0.20..0.45).contains(&usage) {
            return CheckpointDecision {
                should_save: true,
                reason: format!(
                    "上下文使用率 {:.0}% 达到 20% 早提取档位（首次全量保存）",
                    usage * 100.0
                ),
                context_usage: usage,
                suggested_title: Self::make_title(last_query),
                is_incremental: false,
            };
        }

        // 档位 2：45% — 增量更新
        if (0.45..0.70).contains(&usage) {
            return CheckpointDecision {
                should_save: true,
                reason: format!(
                    "上下文使用率 {:.0}% 达到 45% 增量档位（增量更新易变区段）",
                    usage * 100.0
                ),
                context_usage: usage,
                suggested_title: Self::make_title(last_query),
                is_incremental: true,
            };
        }

        // 档位 3：70% — 最终增量更新（接近上限，为重建做准备）
        if usage >= 0.70 {
            return CheckpointDecision {
                should_save: true,
                reason: format!(
                    "上下文使用率 {:.0}% 达到 70% 最终档位（增量更新，准备重建）",
                    usage * 100.0
                ),
                context_usage: usage,
                suggested_title: Self::make_title(last_query),
                is_incremental: true,
            };
        }

        // 兜底条件：消息数超过 20 条（避免长对话无触发）
        if messages_since_last_checkpoint >= 20 {
            return CheckpointDecision {
                should_save: true,
                reason: format!(
                    "自上次检查点以来已有 {} 条消息（>=20 阈值）",
                    messages_since_last_checkpoint
                ),
                context_usage: usage,
                suggested_title: Self::make_title(last_query),
                is_incremental: true,
            };
        }

        CheckpointDecision {
            should_save: false,
            reason: format!(
                "上下文使用率 {:.0}%，消息数 {}（未达阈值）",
                usage * 100.0,
                messages_since_last_checkpoint
            ),
            context_usage: usage,
            suggested_title: String::new(),
            is_incremental: false,
        }
    }

    /// 从用户查询生成检查点标题
    fn make_title(query: &str) -> String {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return "未命名检查点".to_string();
        }
        let chars: Vec<char> = trimmed.chars().collect();
        if chars.len() <= 60 {
            return trimmed.to_string();
        }
        let truncated: String = chars.iter().take(60).collect();
        format!("{}...", truncated)
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistent_memory::MemoryCategory;
    use tempfile::TempDir;

    fn create_test_store() -> (TempDir, PersistentMemoryStore) {
        let temp_dir = TempDir::new().unwrap();
        let store = PersistentMemoryStore::open(temp_dir.path()).unwrap();
        (temp_dir, store)
    }

    #[test]
    fn test_budget_allocation_default() {
        let budget = ContextRebuildBudget::default();
        let alloc = budget.allocated();
        assert!(alloc.memory > 0);
        assert!(alloc.checkpoint > 0);
        assert!(alloc.recent > 0);
        assert!(alloc.recent > alloc.memory);
        assert!(alloc.recent > alloc.checkpoint);
    }

    #[test]
    fn test_budget_allocation_minimums() {
        let budget = ContextRebuildBudget {
            total_budget: 100,
            memory_ratio: 0.1,
            checkpoint_ratio: 0.1,
            recent_ratio: 0.1,
        };
        let alloc = budget.allocated();
        // 应该有最小值保证
        assert!(alloc.memory >= 500);
        assert!(alloc.checkpoint >= 300);
        assert!(alloc.recent >= 1000);
    }

    #[test]
    fn test_rebuild_with_matching_memory() {
        let (_tmp, store) = create_test_store();
        store
            .add(crate::persistent_memory::MemoryEntry::project(
                "架构决策",
                "采用分层架构，使用 PostgreSQL 数据库",
            ))
            .unwrap();

        let rebuilder = ContextRebuilder::new(&store);
        let result = rebuilder
            .rebuild("架构", "", &ContextRebuildBudget::default())
            .unwrap();

        assert!(result.memory_count > 0);
        assert!(result.memory_injection.contains("[相关记忆]"));
        assert!(result.memory_injection.contains("架构"));
        assert!(result.estimated_tokens > 0);
    }

    #[test]
    fn test_rebuild_with_checkpoint_summary() {
        let (_tmp, store) = create_test_store();
        let rebuilder = ContextRebuilder::new(&store);

        let checkpoint = "上次会话完成了用户认证模块，创建了 auth.rs 文件";
        let result = rebuilder
            .rebuild("继续开发", checkpoint, &ContextRebuildBudget::default())
            .unwrap();

        assert!(!result.checkpoint_summary.is_empty());
        assert!(result.checkpoint_summary.contains("用户认证"));
    }

    #[test]
    fn test_rebuild_empty_query() {
        let (_tmp, store) = create_test_store();
        store
            .add(crate::persistent_memory::MemoryEntry::project(
                "test", "content",
            ))
            .unwrap();

        let rebuilder = ContextRebuilder::new(&store);
        let result = rebuilder
            .rebuild("", "", &ContextRebuildBudget::default())
            .unwrap();

        assert_eq!(result.memory_count, 0);
        assert!(result.memory_injection.is_empty());
    }

    #[test]
    fn test_rebuild_no_matching_memory_injects_nothing() {
        let (_tmp, store) = create_test_store();
        // 只有不相关的记忆
        store
            .add(crate::persistent_memory::MemoryEntry::project(
                "无关项目",
                "完全无关的内容 xyz",
            ))
            .unwrap();

        let rebuilder = ContextRebuilder::new(&store);
        // 查询与记忆不匹配：不再兜底注入无关记忆，应返回空
        let result = rebuilder
            .rebuild("qqqzzz", "", &ContextRebuildBudget::default())
            .unwrap();

        // 无相关匹配时不注入任何内容（避免旧总结污染当前任务）
        assert_eq!(result.memory_count, 0);
        assert!(result.memory_injection.is_empty());
    }

    #[test]
    fn test_rebuild_budget_truncation() {
        let (_tmp, store) = create_test_store();
        // 添加大量记忆
        for i in 0..20 {
            store
                .add(crate::persistent_memory::MemoryEntry::project(
                    format!("项目 {}", i),
                    format!("这是项目 {} 的详细描述，包含大量内容用于测试预算截断", i),
                ))
                .unwrap();
        }

        let rebuilder = ContextRebuilder::new(&store);
        let budget = ContextRebuildBudget {
            total_budget: 500, // 很小的预算
            memory_ratio: 0.5,
            checkpoint_ratio: 0.1,
            recent_ratio: 0.4,
        };
        let result = rebuilder.rebuild("项目", "", &budget).unwrap();

        // 应该被预算截断，不会注入全部 20 条
        assert!(result.memory_count < 20);
        assert!(result.estimated_tokens < 1000); // 应该在预算范围内
    }

    #[test]
    fn test_decide_checkpoint_high_usage() {
        let (_tmp, store) = create_test_store();
        let rebuilder = ContextRebuilder::new(&store);

        // 75% 使用率触发 70% 最终档位（增量）
        let decision = rebuilder.decide_checkpoint(150_000, 200_000, 5, "实现登录功能");
        assert!(decision.should_save);
        assert!(decision.reason.contains("70%"));
        assert!(decision.context_usage > 0.70);
        assert!(decision.is_incremental);
        assert_eq!(decision.suggested_title, "实现登录功能");
    }

    #[test]
    fn test_decide_checkpoint_many_messages() {
        let (_tmp, store) = create_test_store();
        let rebuilder = ContextRebuilder::new(&store);

        // 25% 使用率触发 20% 早提取档位（首次全量保存）
        let decision = rebuilder.decide_checkpoint(50_000, 200_000, 25, "测试");
        assert!(decision.should_save);
        assert!(decision.reason.contains("20%"));
        assert!(!decision.is_incremental);
    }

    #[test]
    fn test_decide_checkpoint_double_condition() {
        let (_tmp, store) = create_test_store();
        let rebuilder = ContextRebuilder::new(&store);

        // 55% 使用率触发 45% 增量档位
        let decision = rebuilder.decide_checkpoint(110_000, 200_000, 12, "开发");
        assert!(decision.should_save);
        assert!(decision.reason.contains("45%"));
        assert!(decision.is_incremental);
    }

    #[test]
    fn test_decide_checkpoint_no_save() {
        let (_tmp, store) = create_test_store();
        let rebuilder = ContextRebuilder::new(&store);

        // 15% 使用率低于 20% 早提取档位，不应触发
        let decision = rebuilder.decide_checkpoint(30_000, 200_000, 5, "简单查询");
        assert!(!decision.should_save);
        assert!(decision.context_usage < 0.20);
    }

    #[test]
    fn test_decide_checkpoint_zero_max() {
        let (_tmp, store) = create_test_store();
        let rebuilder = ContextRebuilder::new(&store);

        // max_tokens=0 不应 panic
        let decision = rebuilder.decide_checkpoint(100, 0, 5, "test");
        assert!(!decision.should_save);
        assert_eq!(decision.context_usage, 0.0);
    }

    #[test]
    fn test_make_title_short() {
        let title = ContextRebuilder::make_title("短标题");
        assert_eq!(title, "短标题");
    }

    #[test]
    fn test_make_title_long() {
        let long = "a".repeat(100);
        let title = ContextRebuilder::make_title(&long);
        assert!(title.ends_with("..."));
        assert!(title.chars().count() <= 63);
    }

    #[test]
    fn test_make_title_empty() {
        let title = ContextRebuilder::make_title("");
        assert_eq!(title, "未命名检查点");
    }

    #[test]
    fn test_truncate_to_budget_short() {
        let text = "短文本";
        let result = ContextRebuilder::truncate_to_budget(text, 1000);
        assert_eq!(result, text);
    }

    #[test]
    fn test_truncate_to_budget_empty() {
        let result = ContextRebuilder::truncate_to_budget("", 1000);
        assert!(result.is_empty());
    }

    #[test]
    fn test_truncate_to_budget_long() {
        let long = "hello world ".repeat(100);
        let result = ContextRebuilder::truncate_to_budget(&long, 50);
        assert!(result.ends_with("..."));
        // 截断后应比原文短
        assert!(result.len() < long.len());
    }

    #[test]
    fn test_rebuild_increments_reference_count() {
        let (_tmp, store) = create_test_store();
        let entry = store
            .add(crate::persistent_memory::MemoryEntry::project(
                "测试",
                "采用分层架构",
            ))
            .unwrap();
        assert_eq!(entry.reference_count, 0);

        let rebuilder = ContextRebuilder::new(&store);
        let _ = rebuilder
            .rebuild("架构", "", &ContextRebuildBudget::default())
            .unwrap();

        let projects = store.list_by_category(MemoryCategory::Project, 10).unwrap();
        assert!(projects[0].reference_count > 0);
    }
}
