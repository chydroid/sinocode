// =============================================================================
// SinoCode Core - 压缩安全 (Compaction Safety)
// =============================================================================

// - 在截断对话历史时，确保保留段中不存在"悬空 ToolResult"
//   （即 ToolResult 引用的 tool_use_id 对应的 ToolUse 已被截断掉）
// - 悬空 ToolResult 会导致 OpenAI/Anthropic API 报错：
//   "An assistant message with 'tool_calls' must be followed by tool messages
//    responding to each 'tool_call_id'..."
// - 本模块在 cutoff 选择上向前回退，直到所有 ToolResult 都有匹配的 ToolUse
//
// 解决的问题：
//   force_compact_context 硬截断（保留最后 N 条）可能切断 ToolUse ↔ ToolResult
//   配对关系，导致后续 API 调用必失败。本模块提供 cutoff 安全检查，确保
//   压缩后的消息序列语义完整。
// =============================================================================

use sinocode_models::types::ChatMessage;
use std::collections::HashSet;
use tracing::debug;

/// 当保留段中存在无法通过回退修复的悬空 ToolResult（历史本身不完整）时，
/// 不同调用点的失败语义不同：
/// - [`Unresolvable::KeepOriginal`]：保持原 cutoff 继续压缩（悬空 ToolResult 交
///   `strip_dangling_tool_results` 兜底移除）。硬截断路径（`impl_step.rs`）使用。
/// - [`Unresolvable::Abort`]：返回 0，放弃本次压缩、整体保留。规则压缩路径
///   （`context/mod.rs` `compact`）使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unresolvable {
    /// 保持原 cutoff，继续压缩（悬空 ToolResult 由后续 `strip_dangling_tool_results` 兜底）
    KeepOriginal,
    /// 返回 0，放弃本次压缩
    Abort,
}

/// 计算安全的压缩截断点，避免悬空 ToolResult。
///
/// # 参数
/// - `messages`: 完整的对话历史
/// - `initial_cutoff`: 初始截断点（保留 `messages[cutoff..]`，丢弃 `messages[..cutoff]`）
/// - `on_unresolvable`: 历史本身不完整（回退到起点仍找不到全部配对 ToolUse）时的失败策略
///
/// # 返回
/// 调整后的安全截断点。如果保留段中存在引用了已丢弃 ToolUse 的 ToolResult，
/// 会向前回退 cutoff 直到所有 ToolResult 都有匹配的 ToolUse；无法修复时按
/// `on_unresolvable` 策略返回 `initial_cutoff`（KeepOriginal）或 `0`（Abort）。
///
/// 这是两处原同名函数（`compaction_safety::safe_compaction_cutoff` 与
/// `context::compaction::safe_compaction_cutoff`）的统一实现，失败语义由参数区分。
pub fn safe_compaction_cutoff_with_policy(
    messages: &[ChatMessage],
    initial_cutoff: usize,
    on_unresolvable: Unresolvable,
) -> usize {
    let mut cutoff = initial_cutoff.min(messages.len());

    loop {
        let (has_missing, missing_ids) = scan_for_dangling_tool_results(messages, cutoff);
        if !has_missing {
            return cutoff;
        }

        // 向前回退，直到找齐所有 missing ToolUse 或到达消息起点。
        // 关键：多个悬空 ToolResult 的 ToolUse 可能分散在**不同** assistant 消息里
        // （如 asst(tools=[A]), asst(tools=[B]), tool(A), tool(B)）。必须跨消息
        // 累积已找到的 id，而不是要求单条消息包含全部 missing。
        let mut new_cutoff = cutoff;
        let mut found: HashSet<String> = HashSet::new();
        let mut found_all = false;

        // 从 cutoff 向前扫描，找 missing_ids 对应的 ToolUse。
        // new_cutoff 取所有命中消息中**最靠前**的下标，保证保留段从最早的
        // ToolUse 开始，覆盖全部配对。
        for i in (0..cutoff).rev() {
            if let Some(tool_calls) = &messages[i].tool_calls {
                for tc in tool_calls {
                    if missing_ids.contains(&tc.id) {
                        found.insert(tc.id.clone());
                        new_cutoff = new_cutoff.min(i);
                    }
                }
                if found.len() == missing_ids.len() {
                    found_all = true;
                    break;
                }
            }
        }

        if !found_all {
            match on_unresolvable {
                Unresolvable::KeepOriginal => {
                    debug!(
                        "safe_compaction_cutoff: 无法为 {} 个悬空 ToolResult 找到对应的 ToolUse，\
                         保持原 cutoff={}",
                        missing_ids.len(),
                        cutoff
                    );
                    return cutoff;
                }
                Unresolvable::Abort => {
                    debug!(
                        "safe_compaction_cutoff: 无法为 {} 个悬空 ToolResult 找到对应的 ToolUse，\
                         放弃本次压缩（cutoff=0）",
                        missing_ids.len()
                    );
                    return 0;
                }
            }
        }

        if new_cutoff >= cutoff {
            // 没有回退空间，避免无限循环
            match on_unresolvable {
                Unresolvable::KeepOriginal => return cutoff,
                Unresolvable::Abort => return 0,
            }
        }

        debug!(
            "safe_compaction_cutoff: 检测到 {} 个悬空 ToolResult，cutoff 从 {} 回退到 {}",
            missing_ids.len(),
            cutoff,
            new_cutoff
        );
        cutoff = new_cutoff;
    }
}

/// 扫描保留段（messages[cutoff..]）中是否存在悬空 ToolResult。
///
/// 返回 (has_missing, missing_tool_use_ids)：
/// - has_missing: 是否存在引用了已丢弃 ToolUse 的 ToolResult
/// - missing_tool_use_ids: 这些悬空 ToolResult 引用的 tool_use_id 集合
fn scan_for_dangling_tool_results(
    messages: &[ChatMessage],
    cutoff: usize,
) -> (bool, HashSet<String>) {
    let mut available_tool_ids: HashSet<String> = HashSet::new();
    let mut missing_tool_ids: HashSet<String> = HashSet::new();

    for msg in &messages[cutoff..] {
        // 收集 ToolUse id（assistant 消息的 tool_calls）
        if let Some(tool_calls) = &msg.tool_calls {
            for tc in tool_calls {
                available_tool_ids.insert(tc.id.clone());
                // 如果之前标记为 missing，现在找到了，从 missing 中移除
                missing_tool_ids.remove(&tc.id);
            }
        }

        // 检查 ToolResult（tool 角色消息的 tool_call_id）
        if msg.role == "tool" {
            if let Some(ref tool_call_id) = msg.tool_call_id {
                if !available_tool_ids.contains(tool_call_id) {
                    missing_tool_ids.insert(tool_call_id.clone());
                }
            }
        }
    }

    (!missing_tool_ids.is_empty(), missing_tool_ids)
}

/// 移除保留段中所有悬空的 ToolResult 消息。
///
/// 当 `safe_compaction_cutoff` 无法通过回退修复（如历史本身就不完整）时，
/// 可调用此函数直接删除悬空的 ToolResult，避免 API 报错。
///
/// 返回新的消息 Vec（已移除悬空 ToolResult）。
pub fn strip_dangling_tool_results(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    // 先收集所有 ToolUse id
    let mut all_tool_use_ids: HashSet<String> = HashSet::new();
    for msg in &messages {
        if let Some(tool_calls) = &msg.tool_calls {
            for tc in tool_calls {
                all_tool_use_ids.insert(tc.id.clone());
            }
        }
    }

    // 过滤掉悬空的 ToolResult
    let original_len = messages.len();
    let filtered: Vec<ChatMessage> = messages
        .into_iter()
        .filter(|msg| {
            if msg.role == "tool" {
                if let Some(ref tool_call_id) = msg.tool_call_id {
                    return all_tool_use_ids.contains(tool_call_id);
                }
            }
            true
        })
        .collect();

    if filtered.len() < original_len {
        debug!(
            "strip_dangling_tool_results: 移除了 {} 条悬空 ToolResult",
            original_len - filtered.len()
        );
    }

    filtered
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::types::{ChatMessage, FunctionCall, ToolCall};

    /// 本模块的默认策略（KeepOriginal）在测试里的简称。
    /// 生产调用点一律显式写 `safe_compaction_cutoff_with_policy(..., 策略)`，
    /// 因为「无法配对时怎么办」是两个调用路径唯一的区别，不该藏在函数名里。
    fn cutoff(messages: &[ChatMessage], initial: usize) -> usize {
        safe_compaction_cutoff_with_policy(messages, initial, Unresolvable::KeepOriginal)
    }

    fn assistant_with_tool(id: &str, name: &str) -> ChatMessage {
        ChatMessage::assistant_with_tools(
            "",
            vec![ToolCall {
                id: id.to_string(),
                call_type: "function".to_string(),
                function: FunctionCall {
                    name: name.to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        )
    }

    fn tool_result(tool_call_id: &str, content: &str) -> ChatMessage {
        ChatMessage::tool_result(tool_call_id, content)
    }

    fn user(content: &str) -> ChatMessage {
        ChatMessage::user(content)
    }

    #[test]
    fn test_no_tool_calls_no_adjustment() {
        let messages = vec![user("hi"), user("hello"), user("world")];
        let cutoff = cutoff(&messages, 1);
        assert_eq!(cutoff, 1);
    }

    #[test]
    fn test_matched_tool_pair_no_adjustment() {
        // messages: [user, assistant(tool_use=A), tool(result=A), user]
        // cutoff=1: 保留 [assistant(tool_use=A), tool(result=A), user]
        // ToolResult A 有匹配的 ToolUse A，无需回退
        let messages = vec![
            user("before"),
            assistant_with_tool("A", "search"),
            tool_result("A", "result"),
            user("after"),
        ];
        let cutoff = cutoff(&messages, 1);
        assert_eq!(cutoff, 1);
    }

    #[test]
    fn test_dangling_tool_result_triggers_rollback() {
        // messages: [assistant(tool_use=A), tool(result=A), user, assistant(tool_use=B), tool(result=B)]
        // cutoff=4: 保留 [tool(result=B)]，但 B 的 ToolUse 在 cutoff 之前 → 悬空
        // 应回退到 cutoff=3（保留 [assistant(tool_use=B), tool(result=B)]）
        let messages = vec![
            assistant_with_tool("A", "search"),
            tool_result("A", "result A"),
            user("middle"),
            assistant_with_tool("B", "search"),
            tool_result("B", "result B"),
        ];
        let cutoff = cutoff(&messages, 4);
        assert_eq!(cutoff, 3);
    }

    #[test]
    fn test_multiple_dangling_triggers_rollback() {
        // messages: [asst(A), tool(A), asst(B), tool(B), asst(C), tool(C), user]
        // cutoff=6: 保留 [user]，无 ToolResult → 不回退
        // cutoff=5: 保留 [tool(C), user]，C 的 ToolUse(asst(C)@4) 已被截断 → 回退到 4
        // cutoff=4: 保留 [asst(C), tool(C), user]，无悬空 → 不回退
        // cutoff=3: 保留 [tool(B), asst(C), tool(C), user]，B 的 ToolUse(asst(B)@2) 已被截断 → 回退到 2
        // cutoff=2: 保留 [asst(B), tool(B), asst(C), tool(C), user]，无悬空 → 不回退
        let messages = vec![
            assistant_with_tool("A", "f"),
            tool_result("A", "r"),
            assistant_with_tool("B", "f"),
            tool_result("B", "r"),
            assistant_with_tool("C", "f"),
            tool_result("C", "r"),
            user("end"),
        ];
        assert_eq!(cutoff(&messages, 6), 6);
        // 修正：cutoff=5 时 tool(C) 的 ToolUse 在 index=4 已被截断，应回退到 4
        assert_eq!(cutoff(&messages, 5), 4);
        assert_eq!(cutoff(&messages, 4), 4);
        assert_eq!(cutoff(&messages, 2), 2);

        // cutoff=3: tool(B) 的 ToolUse 在 cutoff=3 之前（index=2）→ 悬空，回退到 2
        assert_eq!(cutoff(&messages, 3), 2);
    }

    #[test]
    fn test_multiple_dangling_across_separate_assistants_rolls_back() {
        // 两个悬空 ToolResult 的 ToolUse 分散在**不同** assistant 消息里：
        // [asst(A)@0, asst(B)@1, tool(A)@2, tool(B)@3, user@4]
        // cutoff=2 → 保留 [tool(A), tool(B), user]，missing={A,B}。
        // 旧实现要求单条 assistant 消息同时含 A 和 B 才认「找齐」，于是判定
        // unresolvable → KeepOriginal 返回 2（保留两个悬空结果）/ Abort 返回 0
        // 放弃压缩。正确行为：跨消息累积找到 A@0、B@1，回退到最靠前的 0，
        // 保留段 [asst(A), asst(B), tool(A), tool(B), user] 配对完整。
        let messages = vec![
            assistant_with_tool("A", "f"),
            assistant_with_tool("B", "f"),
            tool_result("A", "r"),
            tool_result("B", "r"),
            user("end"),
        ];
        assert_eq!(cutoff(&messages, 2), 0);
        // 回退后的保留段必须配对完整：两个 ToolUse 与两个 ToolResult 都在
        let kept = &messages[cutoff(&messages, 2)..];
        assert!(kept
            .iter()
            .any(|m| m.tool_calls.as_ref().is_some_and(|c| c[0].id == "A")));
        assert!(kept
            .iter()
            .any(|m| m.tool_calls.as_ref().is_some_and(|c| c[0].id == "B")));
    }

    #[test]
    fn test_cutoff_beyond_length_clamped() {
        let messages = vec![user("hi")];
        let cutoff = cutoff(&messages, 100);
        assert_eq!(cutoff, 1); // clamped to messages.len()
    }

    #[test]
    fn test_zero_cutoff_no_rollback() {
        // cutoff=0: 保留所有消息，无悬空
        let messages = vec![assistant_with_tool("A", "f"), tool_result("A", "r")];
        let cutoff = cutoff(&messages, 0);
        assert_eq!(cutoff, 0);
    }

    #[test]
    fn test_strip_dangling_removes_orphan_results() {
        // messages: [tool(result=A)] 但没有对应的 ToolUse
        let messages = vec![
            user("hi"),
            tool_result("ORPHAN", "no matching tool_use"),
            user("bye"),
        ];
        let filtered = strip_dangling_tool_results(messages);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].role, "user");
        assert_eq!(filtered[1].role, "user");
    }

    #[test]
    fn test_strip_dangling_keeps_matched_results() {
        let messages = vec![
            assistant_with_tool("A", "f"),
            tool_result("A", "result"),
            user("end"),
        ];
        let filtered = strip_dangling_tool_results(messages);
        assert_eq!(filtered.len(), 3);
    }

    #[test]
    fn test_strip_dangling_no_tool_messages() {
        let messages = vec![user("a"), user("b"), user("c")];
        let filtered = strip_dangling_tool_results(messages);
        assert_eq!(filtered.len(), 3);
    }
}
