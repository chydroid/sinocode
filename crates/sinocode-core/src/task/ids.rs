// =============================================================================
// Task Graph - 强类型 ID（规划 §4.2 / §5）
// =============================================================================

use serde::{Deserialize, Serialize};

/// 会话内对话 ID。
///
/// `root` 为保留值，代表「会话主历史」；老会话加载时自动视为只有 root 对话，
/// 因此向后兼容、零迁移。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConversationId(String);

/// 根对话保留值：永不被任何任务拥有。
pub const ROOT_CONVERSATION_ID: &str = "root";

impl ConversationId {
    /// 用给定名称构造对话 ID。
    ///
    /// 空串与非 `root` 的空白名称返回 `None`——对话 ID 会成为索引键，
    /// 空键会让 `by_conversation` 无法区分「未初始化」与「已使用」。
    pub fn new(name: impl Into<String>) -> Option<Self> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(Self(trimmed.to_string()))
    }

    /// 保留的根对话 ID。
    pub fn root() -> Self {
        Self(ROOT_CONVERSATION_ID.to_string())
    }

    /// 是否为根对话。
    pub fn is_root(&self) -> bool {
        self.0 == ROOT_CONVERSATION_ID
    }

    /// 原始字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for ConversationId {
    fn default() -> Self {
        Self::root()
    }
}

impl std::fmt::Display for ConversationId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 任务 ID（带品牌的新类型，杜绝与 SessionId / ConversationId 混用）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TaskId(String);

impl TaskId {
    /// 用给定名称构造任务 ID；空串/纯空白返回 `None`。
    pub fn new(name: impl Into<String>) -> Option<Self> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(Self(trimmed.to_string()))
    }

    /// 原始字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TaskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_id_rejects_blank() {
        assert!(ConversationId::new("").is_none());
        assert!(ConversationId::new("   ").is_none());
        assert!(ConversationId::new("root").is_some());
    }

    #[test]
    fn conversation_id_trims_and_recognises_root() {
        let id = ConversationId::new("  root  ").unwrap();
        assert_eq!(id.as_str(), ROOT_CONVERSATION_ID);
        assert!(id.is_root());
        assert_eq!(ConversationId::default(), ConversationId::root());
    }

    #[test]
    fn task_id_rejects_blank() {
        assert!(TaskId::new("").is_none());
        assert_eq!(TaskId::new("t1").unwrap().as_str(), "t1");
    }

    #[test]
    fn ids_roundtrip_as_transparent_strings() {
        let id = ConversationId::new("chat-a").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"chat-a\"");
        let back: ConversationId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }
}
