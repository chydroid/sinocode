// =============================================================================
// SinoCode Core - 消息级反馈 (Message-level Feedback, #11)
// =============================================================================

// - 人工标注：评分（up/down）+ 可选分类 + 可选备注
// - 只写入轨迹审计流（trajectory JSONL 的 `message_feedback` kind）
// - **绝不进入模型历史**：本模块不接触 `messages`、不参与请求构建，零 token 影响
// - 备注做长度上限 + URL 脱敏（复用 `log_redact`），避免把密钥写进审计流

use crate::trajectory::{self, TrajectoryEvent};
use serde::{Deserialize, Serialize};

/// 备注最大字符数（按字符计，不是字节）。
///
/// 与 `log_redact::sanitize_log_value` 的 160 字符日志上限不同：反馈备注是
/// 人工输入的产品数据，放宽到 500 仍能防止单条记录把轨迹文件撑大。
pub const MAX_NOTE_CHARS: usize = 500;

/// 允许的分类（空 = 未分类）。
///
/// 与 DSH `message-feedback` 的分类口径对齐；新增分类必须同时更新本表与
/// `docs/rpc.md` 的字段说明，否则请求侧会因 `UnknownCategory` 被拒。
pub const FEEDBACK_CATEGORIES: &[&str] = &["accuracy", "style", "completeness", "safety", "other"];

/// 评分（二值）
///
/// 序列化为 `"up"` / `"down"`（与轨迹、RPC 回执同一字面量），不暴露 Rust 变体名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackRating {
    Up,
    Down,
}

impl Serialize for FeedbackRating {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for FeedbackRating {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("非法评分 `{raw}`（只接受 up/down）")))
    }
}

impl FeedbackRating {
    /// 解析评分。接受常见别名，便于 CLI/GUI 各自传参而不必统一字面量。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "up" | "good" | "positive" | "1" | "+1" => Some(Self::Up),
            "down" | "bad" | "negative" | "-1" => Some(Self::Down),
            _ => None,
        }
    }

    /// 落盘用的规范字面量
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

/// 一条消息级反馈
///
/// 会话侧持久化（`SessionData.message_feedback`）与轨迹读取共用同一形状；
/// 可选项为空时省略字段，保持旧文件/旧行字节紧凑。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageFeedback {
    pub session_id: String,
    pub message_id: String,
    pub rating: FeedbackRating,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 反馈校验失败原因
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackError {
    EmptySessionId,
    EmptyMessageId,
    InvalidRating(String),
    UnknownCategory(String),
}

impl std::fmt::Display for FeedbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptySessionId => write!(f, "session_id 不能为空"),
            Self::EmptyMessageId => write!(f, "message_id 不能为空"),
            Self::InvalidRating(r) => write!(f, "非法评分 `{r}`（只接受 up/down）"),
            Self::UnknownCategory(c) => write!(
                f,
                "未知分类 `{c}`（可选：{}）",
                FEEDBACK_CATEGORIES.join("/")
            ),
        }
    }
}

impl std::error::Error for FeedbackError {}

/// 备注清洗：替换控制字符 → URL query 脱敏 → 截断到 [`MAX_NOTE_CHARS`]。
///
/// 控制字符替换防止审计流被换行伪造（与日志注入同一风险）；URL 脱敏直接复用
/// `log_redact`，不另起一套参数名清单。
fn sanitize_note(note: &str) -> String {
    let cleaned = note.replace(['\n', '\r', '\t'], " ");
    let redacted = crate::log_redact::redact_url_queries(&cleaned);
    if redacted.chars().count() <= MAX_NOTE_CHARS {
        return redacted;
    }
    let truncated: String = redacted.chars().take(MAX_NOTE_CHARS).collect();
    format!("{truncated}…")
}

/// 校验并写入一条反馈（唯一的写入口）。
///
/// 只落轨迹，不返回任何可注入模型历史的文本——调用方拿到 `MessageFeedback`
/// 仅用于回执/UI 展示。
pub fn submit(
    session_id: &str,
    message_id: &str,
    rating: &str,
    category: Option<&str>,
    note: Option<&str>,
) -> Result<MessageFeedback, FeedbackError> {
    if session_id.trim().is_empty() {
        return Err(FeedbackError::EmptySessionId);
    }
    if message_id.trim().is_empty() {
        return Err(FeedbackError::EmptyMessageId);
    }
    let rating = FeedbackRating::parse(rating)
        .ok_or_else(|| FeedbackError::InvalidRating(rating.to_string()))?;
    let category = match category.map(str::trim).filter(|c| !c.is_empty()) {
        Some(raw) => {
            let normalized = raw.to_ascii_lowercase();
            if !FEEDBACK_CATEGORIES.contains(&normalized.as_str()) {
                return Err(FeedbackError::UnknownCategory(normalized));
            }
            Some(normalized)
        }
        None => None,
    };
    let note = note.map(sanitize_note).filter(|n| !n.trim().is_empty());

    let feedback = MessageFeedback {
        session_id: session_id.to_string(),
        message_id: message_id.to_string(),
        rating,
        category,
        note,
    };
    trajectory::record_message_feedback(
        &feedback.session_id,
        &feedback.message_id,
        feedback.rating.as_str(),
        feedback.category.as_deref(),
        feedback.note.as_deref(),
    );
    Ok(feedback)
}

/// 读取某会话的全部反馈（按写入顺序）。
///
/// 供 evals 按标注筛选样本：先 `for_session` 拿到被标注的 `message_id` 集合，
/// 再到样本里挑对应条目。未知/坏行由 `trajectory::read_session` 跳过。
pub fn for_session(session_id: &str) -> std::io::Result<Vec<MessageFeedback>> {
    Ok(trajectory::read_session(session_id)?
        .into_iter()
        .filter_map(|record| match record.event {
            TrajectoryEvent::MessageFeedback {
                session_id,
                message_id,
                rating,
                category,
                note,
            } => Some(MessageFeedback {
                session_id,
                message_id,
                rating: FeedbackRating::parse(&rating)?,
                category,
                note,
            }),
            _ => None,
        })
        .collect())
}

/// 每条消息只保留最新一条（后写覆盖先写），顺序按「最后一次写入」的先后。
///
/// 这是 `SessionData.message_feedback` 的规范形状：同一条消息反复改判时
/// 会话文件里不会堆历史，只留当前结论（历史仍在轨迹审计流里）。
pub fn latest_per_message(session_id: &str) -> std::io::Result<Vec<MessageFeedback>> {
    let mut latest: Vec<MessageFeedback> = Vec::new();
    for fb in for_session(session_id)? {
        if let Some(slot) = latest.iter_mut().find(|e| e.message_id == fb.message_id) {
            *slot = fb;
        } else {
            latest.push(fb);
        }
    }
    Ok(latest)
}

/// 某条消息的最新反馈（后写覆盖先写；没有则 `None`）。
pub fn latest_for_message(
    session_id: &str,
    message_id: &str,
) -> std::io::Result<Option<MessageFeedback>> {
    Ok(for_session(session_id)?
        .into_iter()
        .rfind(|fb| fb.message_id == message_id))
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (std::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
        let lock = crate::test_env_lock();
        let dir = tempfile::tempdir().expect("创建 tempdir 失败");
        std::env::set_var("SINOCODE_HOME", dir.path());
        trajectory::reset_writers();
        (lock, dir)
    }

    fn teardown() {
        trajectory::reset_writers();
        std::env::remove_var("SINOCODE_HOME");
    }

    #[test]
    fn rating_parses_aliases_and_rejects_unknown() {
        assert_eq!(FeedbackRating::parse("UP"), Some(FeedbackRating::Up));
        assert_eq!(FeedbackRating::parse("+1"), Some(FeedbackRating::Up));
        assert_eq!(FeedbackRating::parse("down"), Some(FeedbackRating::Down));
        assert_eq!(FeedbackRating::parse("-1"), Some(FeedbackRating::Down));
        assert_eq!(FeedbackRating::parse("meh"), None);
        assert_eq!(FeedbackRating::Up.as_str(), "up");
    }

    #[test]
    fn submit_persists_feedback_and_reads_back() {
        let _lock = setup().0;
        let fb = submit("s-fb", "m-1", "up", Some("accuracy"), Some("答案准确")).expect("提交反馈");
        assert_eq!(fb.rating, FeedbackRating::Up);

        let all = for_session("s-fb").expect("读取反馈");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].message_id, "m-1");
        assert_eq!(all[0].category.as_deref(), Some("accuracy"));
        assert_eq!(all[0].note.as_deref(), Some("答案准确"));

        let latest = latest_for_message("s-fb", "m-1").expect("读取最新");
        assert_eq!(latest.map(|f| f.rating), Some(FeedbackRating::Up));
        assert!(latest_for_message("s-fb", "m-404")
            .expect("读取最新")
            .is_none());
        teardown();
    }

    #[test]
    fn later_feedback_overrides_earlier_for_same_message() {
        let _lock = setup().0;
        submit("s-fb2", "m-1", "up", None, None).expect("首次");
        submit("s-fb2", "m-1", "down", Some("style"), None).expect("改判");
        let latest = latest_for_message("s-fb2", "m-1")
            .expect("读取")
            .expect("应有反馈");
        assert_eq!(latest.rating, FeedbackRating::Down);
        assert_eq!(latest.category.as_deref(), Some("style"));
        assert_eq!(for_session("s-fb2").expect("读取").len(), 2);
        let latest_list = latest_per_message("s-fb2").expect("读取最新集合");
        assert_eq!(latest_list.len(), 1, "同一条消息只保留最新一条");
        assert_eq!(latest_list[0].rating, FeedbackRating::Down);
        teardown();
    }

    #[test]
    fn session_side_roundtrip_keeps_optional_fields_compact() {
        let fb = MessageFeedback {
            session_id: "s".to_string(),
            message_id: "m-1".to_string(),
            rating: FeedbackRating::Down,
            category: None,
            note: None,
        };
        let json = serde_json::to_string(&fb).expect("序列化");
        assert_eq!(
            json, r#"{"session_id":"s","message_id":"m-1","rating":"down"}"#,
            "空可选字段必须省略，旧文件字节才不变"
        );
        let back: MessageFeedback = serde_json::from_str(&json).expect("反序列化");
        assert_eq!(back, fb);
    }

    #[test]
    fn invalid_inputs_are_rejected_without_writing() {
        let _lock = setup().0;
        assert_eq!(
            submit("", "m-1", "up", None, None),
            Err(FeedbackError::EmptySessionId)
        );
        assert_eq!(
            submit("s", "  ", "up", None, None),
            Err(FeedbackError::EmptyMessageId)
        );
        assert_eq!(
            submit("s", "m-1", "sideways", None, None),
            Err(FeedbackError::InvalidRating("sideways".to_string()))
        );
        assert_eq!(
            submit("s", "m-1", "up", Some("vibes"), None),
            Err(FeedbackError::UnknownCategory("vibes".to_string()))
        );
        assert!(
            for_session("s").expect("读取").is_empty(),
            "被拒的反馈不得落盘"
        );
        teardown();
    }

    #[test]
    fn note_is_redacted_and_truncated() {
        let _lock = setup().0;
        let fb = submit(
            "s-fb3",
            "m-1",
            "down",
            None,
            Some("看这个 https://example.com/cb?token=SECRET 的问题"),
        )
        .expect("提交");
        let note = fb.note.expect("备注");
        assert!(!note.contains("SECRET"), "URL query 必须脱敏：{note}");

        let long = "长".repeat(MAX_NOTE_CHARS + 50);
        let fb = submit("s-fb3", "m-2", "down", None, Some(&long)).expect("提交长备注");
        let note = fb.note.expect("备注");
        assert_eq!(
            note.chars().count(),
            MAX_NOTE_CHARS + 1,
            "超出上限应截断并追加省略号"
        );
        assert!(note.ends_with('…'));
        teardown();
    }
}
