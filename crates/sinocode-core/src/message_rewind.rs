// =============================================================================
// SinoCode Core - 消息级 Rewind（/ `undo_rewind`）
// =============================================================================
// 提供对话消息级别的回滚能力：用户可以回退到历史某条消息，并支持一步 undo。
// 与文件级 checkpoint（`crates/sinocode-core/src/checkpoint.rs`）互补：
// - checkpoint 关注工作区文件状态的回滚
// - message_rewind 关注对话消息历史的回滚
//
// 设计要点：
// 1. 1-based 编号：只对 user/assistant 角色的消息编号，tool 消息不编号
// 2. 一步 undo：仅保留最近一次 rewind 前的快照（Option 包装）
// 3. 配对安全：截断时若目标消息是带 tool_calls 的 assistant 消息，
//    自动回退到前一条可回滚消息，避免留下未配对的 tool_calls（API 400 错误）
// 4. 纯函数设计：核心逻辑不持有状态，由调用方（Session）管理 undo 快照
// =============================================================================

use chrono::{DateTime, Utc};
use sinocode_models::types::ChatMessage;

/// 消息级 Rewind 快照
///
/// 保存回滚前的完整消息列表，用于一步 undo。
/// 仅保留最近一次 rewind 的快照（`Option<MessageRewindSnapshot>`）。
///
/// P1-2：实现 Serialize/Deserialize 并随 SessionData 持久化，重开应用后
/// 仍可 undo 最近一次 rewind（回放态与运行态一致）。字段全部为普通可序列化
/// 类型，旧会话文件中无此字段时由 `#[serde(default)]` 容错为 None。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MessageRewindSnapshot {
    /// 回滚前的完整消息列表（深拷贝）
    ///
    /// 与 `SessionData.messages` 共用带稳定 id 的持久化钩子：`ChatMessage` 的
    /// 自定义 `Serialize` 有意不输出 `id`，若这里走默认 serde，快照存盘后
    /// `undo_rewind` 会把历史恢复成一串无 id 消息（落盘时又按内容重新派生，
    /// id 全变），跨重开应用的一步 undo 就指向了不存在的条目。
    #[serde(
        serialize_with = "crate::session_store::serialize_messages_with_ids",
        deserialize_with = "crate::session_store::deserialize_messages_with_ids"
    )]
    pub messages: Vec<ChatMessage>,
    /// 回滚前的可见消息数（user/assistant 消息数）
    pub visible_message_count: usize,
    /// 快照创建时间
    pub created_at: DateTime<Utc>,
}

impl MessageRewindSnapshot {
    /// P1-2：持久化恢复时的基本一致性校验。
    ///
    /// 损坏/被手工篡改的快照应被丢弃（回放为 None）而非恢复出畸形消息历史：
    /// - 可见消息数不可能超过消息总数；
    /// - 快照构造时 `visible_message_count` 精确等于其消息的 user/assistant
    ///   计数（[`rewind_target_count`]），恢复后必须仍相等。
    pub fn is_consistent(&self) -> bool {
        self.visible_message_count <= self.messages.len()
            && self.visible_message_count == rewind_target_count(&self.messages)
    }
}

/// Rewind 操作结果
#[derive(Debug, Clone)]
pub struct RewindResult {
    /// 实际回滚后移除的消息数
    pub removed_count: usize,
    /// 回滚后剩余的可见消息数
    pub remaining_visible: usize,
    /// 实际回滚到的消息索引（1-based，可能与请求不同，因配对安全调整）
    pub actual_target: usize,
}

/// 计算可回滚的消息索引列表
///
/// 只对 `role == "user"` 或 `role == "assistant"` 的消息编号（1-based），
/// 返回这些消息在 `messages` 中的 0-based 索引列表。
///
/// tool 消息和 system 消息不编号，因为它们不构成对话的"可见"回合。
pub fn compute_rewind_targets(messages: &[ChatMessage]) -> Vec<usize> {
    messages
        .iter()
        .enumerate()
        .filter(|(_, msg)| {
            // 自动压缩提示是引擎留痕，不是可回滚的对话回合
            matches!(msg.role.as_str(), "user" | "assistant") && !msg.is_compaction_notice()
        })
        .map(|(i, _)| i)
        .collect()
}

/// 获取可回滚的消息数量（即 user/assistant 消息数）
pub fn rewind_target_count(messages: &[ChatMessage]) -> usize {
    compute_rewind_targets(messages).len()
}

/// 执行消息级 Rewind
///
/// 将消息列表回滚到第 `message_index` 条可见消息（1-based）。
/// 返回 `(截断后的消息列表, RewindResult)`。
///
/// # 配对安全
/// 如果目标消息是带 `tool_calls` 的 assistant 消息，直接截断会留下未配对的
/// tool_calls（API 期望后续有对应的 tool_result 消息）。此时自动回退到
/// 前一条可回滚消息，直到找到不带 tool_calls 的消息或回退到开头。
///
/// # 参数
/// - `messages`: 当前完整消息列表
/// - `message_index`: 1-based 可见消息编号（1 <= message_index <= visible_count）
///
/// # 返回
/// - `Ok((truncated_messages, result))` 成功
/// - `Err(reason)` 失败（索引越界）
pub fn rewind_to_message(
    messages: &[ChatMessage],
    message_index: usize,
) -> Result<(Vec<ChatMessage>, RewindResult), String> {
    let targets = compute_rewind_targets(messages);
    let visible_count = targets.len();

    if message_index == 0 {
        return Err(format!("无效的消息编号: 0。有效范围: 1-{}", visible_count));
    }
    if message_index > visible_count {
        return Err(format!(
            "无效的消息编号: {}。有效范围: 1-{}",
            message_index, visible_count
        ));
    }

    // 计算实际截断位置（0-based stored index + 1 = 截断长度）
    let mut target_idx = message_index - 1; // 转为 0-based
    let mut actual_target = message_index;

    // 配对安全：如果目标消息是带 tool_calls 的 assistant 消息，回退到前一条
    loop {
        let stored_idx = targets[target_idx];
        let target_msg = &messages[stored_idx];
        let has_tool_calls = target_msg
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty());

        if has_tool_calls && target_idx > 0 {
            // 回退到前一条可回滚消息
            target_idx -= 1;
            actual_target -= 1;
        } else {
            break;
        }
    }

    let stored_idx = targets[target_idx];
    let truncate_len = stored_idx + 1;
    let removed = messages.len() - truncate_len;

    let truncated: Vec<ChatMessage> = messages[..truncate_len].to_vec();
    let remaining_visible = compute_rewind_targets(&truncated).len();

    Ok((
        truncated,
        RewindResult {
            removed_count: removed,
            remaining_visible,
            actual_target,
        },
    ))
}

/// 列出可回滚的消息（用于 UI 显示回滚点列表）
///
/// 返回 `(1-based 编号, 消息索引, 角色摘要, 内容预览)` 列表。
pub fn list_rewind_points(messages: &[ChatMessage]) -> Vec<(usize, usize, String, String)> {
    let targets = compute_rewind_targets(messages);
    targets
        .iter()
        .enumerate()
        .map(|(i, &msg_idx)| {
            let msg = &messages[msg_idx];
            let preview = extract_message_preview(msg);
            (i + 1, msg_idx, msg.role.clone(), preview)
        })
        .collect()
}

/// 提取消息内容预览（前 80 字符）
fn extract_message_preview(msg: &ChatMessage) -> String {
    let text = match &msg.content {
        sinocode_models::types::MessageContent::Text(s) => s.clone(),
        sinocode_models::types::MessageContent::Blocks(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                if let sinocode_models::types::ContentBlock::Text { text } = block {
                    parts.push(text.clone());
                }
            }
            parts.join(" ")
        }
    };
    let preview: String = text.chars().take(80).collect();
    if text.len() > 80 {
        format!("{}...", preview)
    } else {
        preview
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::types::{ChatMessage, MessageContent, ToolCall};

    fn user_msg(content: &str) -> ChatMessage {
        ChatMessage {
            id: None,
            role: "user".to_string(),
            content: MessageContent::Text(content.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        }
    }

    fn assistant_msg(content: &str) -> ChatMessage {
        ChatMessage {
            id: None,
            role: "assistant".to_string(),
            content: MessageContent::Text(content.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        }
    }

    fn assistant_with_tools(content: &str, tool_calls: Vec<ToolCall>) -> ChatMessage {
        ChatMessage {
            id: None,
            role: "assistant".to_string(),
            content: MessageContent::Text(content.to_string()),
            tool_calls: Some(tool_calls),
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        }
    }

    fn tool_result(tool_call_id: &str, content: &str) -> ChatMessage {
        ChatMessage {
            id: None,
            role: "tool".to_string(),
            content: MessageContent::Text(content.to_string()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.to_string()),
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        }
    }

    fn system_msg(content: &str) -> ChatMessage {
        ChatMessage {
            id: None,
            role: "system".to_string(),
            content: MessageContent::Text(content.to_string()),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        }
    }

    #[test]
    fn test_compute_rewind_targets_filters_tool_messages() {
        let messages = vec![
            system_msg("system prompt"),
            user_msg("hello"),
            assistant_msg("hi"),
            tool_result("call_1", "result"),
            user_msg("next question"),
        ];

        let targets = compute_rewind_targets(&messages);
        // 只编号 user/assistant 消息：索引 1, 2, 4
        assert_eq!(targets, vec![1, 2, 4]);
        assert_eq!(rewind_target_count(&messages), 3);
    }

    #[test]
    fn test_rewind_to_message_basic() {
        let messages = vec![
            user_msg("question 1"),
            assistant_msg("answer 1"),
            user_msg("question 2"),
            assistant_msg("answer 2"),
            user_msg("question 3"),
        ];

        // 回滚到第 2 条可见消息（answer 1，索引 1）
        let (truncated, result) = rewind_to_message(&messages, 2).unwrap();
        assert_eq!(truncated.len(), 2); // 保留到 answer 1
        assert_eq!(result.removed_count, 3);
        assert_eq!(result.actual_target, 2);
        assert_eq!(result.remaining_visible, 2);
    }

    #[test]
    fn test_rewind_to_first_message() {
        let messages = vec![
            user_msg("question 1"),
            assistant_msg("answer 1"),
            user_msg("question 2"),
        ];

        let (truncated, result) = rewind_to_message(&messages, 1).unwrap();
        assert_eq!(truncated.len(), 1); // 只保留 question 1
        assert_eq!(result.removed_count, 2);
        assert_eq!(result.actual_target, 1);
    }

    #[test]
    fn test_rewind_invalid_index_zero() {
        let messages = vec![user_msg("hello")];
        let result = rewind_to_message(&messages, 0);
        assert!(result.is_err());
    }

    #[test]
    fn test_rewind_invalid_index_too_large() {
        let messages = vec![user_msg("hello"), assistant_msg("hi")];
        let result = rewind_to_message(&messages, 3);
        assert!(result.is_err());
    }

    #[test]
    fn test_rewind_with_tool_calls_pairing_safety() {
        let tool_call = ToolCall {
            id: "call_1".to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: "test_tool".to_string(),
                arguments: "{}".to_string(),
            },
        };

        let messages = vec![
            user_msg("question 1"),
            assistant_msg("answer 1"),
            user_msg("question 2"),
            assistant_with_tools("let me check", vec![tool_call.clone()]),
            tool_result("call_1", "result"),
            assistant_msg("based on the result..."),
        ];

        // 尝试回滚到第 4 条可见消息（带 tool_calls 的 assistant）
        // 应自动回退到第 3 条（question 2），避免留下未配对的 tool_calls
        let (truncated, result) = rewind_to_message(&messages, 4).unwrap();
        // 截断到 question 2（索引 2），长度 3
        assert_eq!(truncated.len(), 3);
        assert_eq!(result.actual_target, 3); // 实际回滚到第 3 条
        assert_eq!(result.removed_count, 3);
        // 验证截断后最后一条不是带 tool_calls 的 assistant
        let last = truncated.last().unwrap();
        assert_eq!(last.role, "user");
        assert!(last.tool_calls.is_none() || last.tool_calls.as_ref().unwrap().is_empty());
    }

    #[test]
    fn test_rewind_tool_call_at_first_position() {
        // 第一条可见消息就带 tool_calls（理论上不该出现，但要处理）
        let tool_call = ToolCall {
            id: "call_1".to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: "test_tool".to_string(),
                arguments: "{}".to_string(),
            },
        };

        let messages = vec![
            assistant_with_tools("let me check", vec![tool_call]),
            tool_result("call_1", "result"),
        ];

        // 尝试回滚到第 1 条（带 tool_calls 的 assistant）
        // 无法回退（已经是第一条），保留截断
        let (truncated, result) = rewind_to_message(&messages, 1).unwrap();
        assert_eq!(truncated.len(), 1);
        assert_eq!(result.actual_target, 1);
    }

    #[test]
    fn test_list_rewind_points() {
        let messages = vec![
            system_msg("system"),
            user_msg("question 1"),
            assistant_msg("answer 1"),
            tool_result("call_1", "result"),
            user_msg("question 2"),
        ];

        let points = list_rewind_points(&messages);
        assert_eq!(points.len(), 3); // 3 个 user/assistant 消息
        assert_eq!(points[0].0, 1); // 1-based 编号
        assert_eq!(points[0].1, 1); // 索引 1
        assert_eq!(points[0].2, "user");
        assert_eq!(points[0].3, "question 1");
        assert_eq!(points[1].0, 2);
        assert_eq!(points[1].2, "assistant");
        assert_eq!(points[2].0, 3);
        assert_eq!(points[2].2, "user");
    }

    #[test]
    fn test_list_rewind_points_preview_truncation() {
        let long_content = "a".repeat(200);
        let messages = vec![user_msg(&long_content)];

        let points = list_rewind_points(&messages);
        assert_eq!(points.len(), 1);
        // 预览应为 80 字符 + "..."
        assert_eq!(points[0].3.len(), 83);
        assert!(points[0].3.ends_with("..."));
    }

    #[test]
    fn test_rewind_empty_messages() {
        let messages: Vec<ChatMessage> = vec![];
        let targets = compute_rewind_targets(&messages);
        assert!(targets.is_empty());
        assert_eq!(rewind_target_count(&messages), 0);

        // 空消息列表无法回滚
        let result = rewind_to_message(&messages, 1);
        assert!(result.is_err());
    }

    #[test]
    fn test_message_rewind_snapshot_construction() {
        let messages = vec![user_msg("test"), assistant_msg("reply")];
        let snapshot = MessageRewindSnapshot {
            messages: messages.clone(),
            visible_message_count: rewind_target_count(&messages),
            created_at: Utc::now(),
        };
        assert_eq!(snapshot.messages.len(), 2);
        assert_eq!(snapshot.visible_message_count, 2);
    }

    #[test]
    fn test_rewind_preserves_message_integrity() {
        let messages = vec![
            user_msg("question 1"),
            assistant_msg("answer 1"),
            user_msg("question 2"),
            assistant_msg("answer 2"),
        ];

        let (truncated, _) = rewind_to_message(&messages, 2).unwrap();
        // 验证截断后的消息内容完整
        assert_eq!(truncated[0].role, "user");
        let text0 = match &truncated[0].content {
            MessageContent::Text(s) => s.clone(),
            _ => String::new(),
        };
        assert_eq!(text0, "question 1");
        assert_eq!(truncated[1].role, "assistant");
        let text1 = match &truncated[1].content {
            MessageContent::Text(s) => s.clone(),
            _ => String::new(),
        };
        assert_eq!(text1, "answer 1");
    }

    /// P1-2：快照可 JSON 序列化/反序列化（持久化回放前提）
    #[test]
    fn test_p1_2_snapshot_serde_roundtrip() {
        let messages = vec![
            user_msg("question 1"),
            assistant_msg("answer 1"),
            tool_result("call_1", "result"),
            user_msg("question 2"),
        ];
        let snapshot = MessageRewindSnapshot {
            messages: messages.clone(),
            visible_message_count: 3,
            created_at: Utc::now(),
        };

        let json = serde_json::to_string(&snapshot).unwrap();
        let back: MessageRewindSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(back.messages.len(), messages.len());
        assert_eq!(back.visible_message_count, 3);
        assert_eq!(back.messages[0].role, "user");
        assert_eq!(back.messages[2].role, "tool");
    }

    /// P1-2：一致性校验——正常快照通过，计数越界/不匹配被拒
    #[test]
    fn test_p1_2_snapshot_consistency_check() {
        let messages = vec![user_msg("q"), assistant_msg("a")];

        let ok = MessageRewindSnapshot {
            messages: messages.clone(),
            visible_message_count: 2,
            created_at: Utc::now(),
        };
        assert!(ok.is_consistent());

        let count_overflow = MessageRewindSnapshot {
            messages: messages.clone(),
            visible_message_count: 3,
            created_at: Utc::now(),
        };
        assert!(!count_overflow.is_consistent());

        let count_mismatch = MessageRewindSnapshot {
            messages: messages.clone(),
            visible_message_count: 1,
            created_at: Utc::now(),
        };
        assert!(!count_mismatch.is_consistent());

        // tool 消息不计入可见数：快照含 system/tool 时计数仍须精确
        let with_tool = MessageRewindSnapshot {
            messages: vec![
                ChatMessage::system("sys"),
                user_msg("q"),
                tool_result("c1", "r"),
            ],
            visible_message_count: 1,
            created_at: Utc::now(),
        };
        assert!(with_tool.is_consistent());
    }
}
