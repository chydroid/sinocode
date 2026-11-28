// =============================================================================
// SinoCode Core - timed ask_user 会话投影（跨进程可恢复）
// =============================================================================
//
// 对标 deepseek-harness 的 `userQuestions` Session projection：待回答问题不从
// 额外的「等待状态日志」恢复，而是由已持久化的消息流纯函数折叠得到。
// DSH 的规则（packages/interaction/user-questions/src/projection.ts）：
//   - `tool/call` 打开问题（state=open）；
//   - `tool/result` 携带 pending 载荷或 resume repair 的 TOOL_OUTCOME_UNKNOWN
//     → state=continued（仍可回答，但已无 foreground deadline）；
//   - 带 `user-question-reply` 来源的消息 / 真实答案 → settled（移出可答集合）。
//
// SinoCode 用消息而非事件日志承载同一信息：
//   - assistant 消息里的 `ask_user` tool_call（带 timeout_secs）→ 打开问题；
//   - tool_result 为 `[等待用户输入]` 占位 → open；
//   - tool_result 为 `{"pending":true,...}` → continued；
//   - tool_result 为答案正文，或带迟到回答标记的用户消息 → settled。
//
// 本模块是纯函数，不涉及 channel / 进程内状态，可在 `Session::from_data`
// 恢复路径与 GUI `get_session` 读取路径共用。

use serde::{Deserialize, Serialize};
use sinocode_models::types::ChatMessage;

/// 可回答状态（对标 DSH `UserQuestionState`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingQuestionState {
    /// 等待用户回答（foreground wait 仍在进行）。
    #[default]
    Open,
    /// 已超时但问题仍可回答（对标 DSH `continued`）。
    Continued,
}

/// 一条仍可回答的 timed ask_user 问题（跨进程投影结果）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingQuestion {
    /// ask_user 工具调用 id（用于回填迟到回答）。
    pub call_id: String,
    /// 问题正文。
    pub question: String,
    /// 选项列表（仅 select/confirm 有意义）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// 提问方式：select / confirm / input / editor。
    #[serde(default)]
    pub kind: String,
    /// 模型给的等待上限（秒）；`None` 表示阻塞式提问（不进投影）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// 当前可回答状态。
    #[serde(default)]
    pub state: PendingQuestionState,
}

/// `[等待用户输入]` 占位符：ask_user 拦截时写入，表示问题仍在等待。
const WAITING_PLACEHOLDER: &str = "[等待用户输入]";

/// 迟到回答的用户消息标记（与 `run_loop::drain_late_user_answers` 同口径）。
pub const LATE_ANSWER_MARKER: &str = "用户对之前超时的问题（call_id=";

/// 判断一段工具结果正文是否为 timed ask_user 的 pending 载荷。
///
/// 生产写入的载荷是「稳定 JSON + 换行 + 中文说明」（见 `run_loop` 的 pending_text），
/// 不能用 `from_str` 解析整段——尾部说明会让解析必然失败，导致超时问题在跨进程
/// 投影中被误判为「真实答案」而消失。这里只取首个 JSON 值。
pub fn is_pending_result(text: &str) -> bool {
    let first = serde_json::Deserializer::from_str(text)
        .into_iter::<serde_json::Value>()
        .next();
    match first {
        Some(Ok(value)) => matches!(value.get("pending"), Some(serde_json::Value::Bool(true))),
        _ => false,
    }
}

/// 从迟到回答消息里提取 call_id。
pub fn late_answer_call_id(text: &str) -> Option<&str> {
    let start = text.find(LATE_ANSWER_MARKER)? + LATE_ANSWER_MARKER.len();
    let rest = &text[start..];
    let end = rest.find('）')?;
    Some(&rest[..end])
}

/// 把消息流折叠为「仍可回答的 timed ask_user 问题」集合。
///
/// 顺序保持 ask 顺序；已 settled 的调用不出现在结果里。
pub fn project_pending_questions(messages: &[ChatMessage]) -> Vec<PendingQuestion> {
    let mut pending: Vec<PendingQuestion> = Vec::new();

    // 1) 从 assistant 消息的 tool_calls 里打开 timed ask_user 问题。
    for message in messages.iter().filter(|m| m.role == "assistant") {
        let Some(tool_calls) = &message.tool_calls else {
            continue;
        };
        for call in tool_calls {
            if call.function.name != "ask_user" {
                continue;
            }
            let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
            else {
                continue;
            };
            // 只有 timed 提问进入投影；阻塞式提问没有 foreground 超时语义。
            let Some(timeout_secs) = args
                .get("timeout_secs")
                .and_then(|n| n.as_u64())
                .filter(|n| *n > 0)
            else {
                continue;
            };
            let question = args
                .get("question")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let options = args
                .get("options")
                .and_then(|v| v.as_array())
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let kind = args
                .get("ask_kind")
                .and_then(|v| v.as_str())
                .unwrap_or("select")
                .to_string();
            pending.push(PendingQuestion {
                call_id: call.id.clone(),
                question,
                options,
                kind,
                timeout_secs: Some(timeout_secs),
                state: PendingQuestionState::Open,
            });
        }
    }

    if pending.is_empty() {
        return pending;
    }

    // 2) 用 tool_result / 迟到回答折叠状态；真实答案直接移出集合。
    for message in messages {
        if message.role == "tool" {
            let Some(call_id) = message.tool_call_id.as_deref() else {
                continue;
            };
            let Some(question) = pending.iter_mut().find(|q| q.call_id == call_id) else {
                continue;
            };
            let text = message.content.as_text();
            if is_pending_result(&text) {
                question.state = PendingQuestionState::Continued;
            }
            // 真实答案正文（正常回答路径回写）在步骤 3 统一移除。
        } else if message.role == "user" {
            let text = message.content.as_text();
            if let Some(call_id) = late_answer_call_id(&text) {
                pending.retain(|q| q.call_id != call_id);
            }
        }
    }

    // 3) 滤掉已真实回答的问题（tool_result 已被答案正文覆盖）。
    pending.retain(|q| {
        !messages.iter().any(|m| {
            m.role == "tool" && m.tool_call_id.as_deref() == Some(q.call_id.as_str()) && {
                let text = m.content.as_text();
                !text.trim().starts_with(WAITING_PLACEHOLDER) && !is_pending_result(&text)
            }
        })
    });

    pending
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::types::{ChatMessage, FunctionCall, MessageContent, ToolCall};

    fn assistant_ask(call_id: &str, args: &str) -> ChatMessage {
        let mut msg = ChatMessage::assistant("");
        msg.tool_calls = Some(vec![ToolCall {
            id: call_id.to_string(),
            call_type: "function".to_string(),
            function: FunctionCall {
                name: "ask_user".to_string(),
                arguments: args.to_string(),
            },
        }]);
        msg
    }

    fn tool_result(call_id: &str, content: &str) -> ChatMessage {
        let mut msg = ChatMessage::tool_result(call_id, content);
        msg.content = MessageContent::text(content);
        msg
    }

    const TIMED_ARGS: &str =
        r#"{"question":"选一个？","options":["A","B"],"ask_kind":"select","timeout_secs":30}"#;

    #[test]
    fn open_question_with_placeholder_is_answerable() {
        let messages = vec![
            assistant_ask("c1", TIMED_ARGS),
            tool_result("c1", WAITING_PLACEHOLDER),
        ];
        let pending = project_pending_questions(&messages);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].call_id, "c1");
        assert_eq!(pending[0].state, PendingQuestionState::Open);
        assert_eq!(pending[0].options, vec!["A".to_string(), "B".to_string()]);
        assert_eq!(pending[0].timeout_secs, Some(30));
    }

    #[test]
    fn pending_result_marks_continued() {
        let messages = vec![
            assistant_ask("c1", TIMED_ARGS),
            tool_result("c1", r#"{"pending":true,"callId":"c1"}"#),
        ];
        let pending = project_pending_questions(&messages);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].state, PendingQuestionState::Continued);
    }

    #[test]
    fn unanswered_unfinished_call_is_continued() {
        // 进程在进入等待前崩溃：只有 tool_call、没有 tool_result。
        let messages = vec![assistant_ask("c1", TIMED_ARGS)];
        let pending = project_pending_questions(&messages);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].state, PendingQuestionState::Open);
    }

    #[test]
    fn answered_question_is_settled() {
        let messages = vec![
            assistant_ask("c1", TIMED_ARGS),
            tool_result("c1", WAITING_PLACEHOLDER),
            tool_result("c1", "用户选择了 A"),
        ];
        assert!(project_pending_questions(&messages).is_empty());
    }

    #[test]
    fn late_answer_settles_continued_question() {
        let messages = vec![
            assistant_ask("c1", TIMED_ARGS),
            tool_result("c1", r#"{"pending":true,"callId":"c1"}"#),
            ChatMessage::user("[用户对之前超时的问题（call_id=c1）的迟到回答]\nA\n[指令] 请继续。"),
        ];
        assert!(project_pending_questions(&messages).is_empty());
    }

    #[test]
    fn blocking_question_is_not_projected() {
        let messages = vec![assistant_ask("c1", r#"{"question":"选一个？"}"#)];
        assert!(project_pending_questions(&messages).is_empty());
    }

    #[test]
    fn is_pending_result_and_late_answer_call_id() {
        assert!(is_pending_result(r#"{"pending":true,"callId":"c1"}"#));
        assert!(!is_pending_result(r#"{"answers":[]}"#));
        assert_eq!(
            late_answer_call_id("[用户对之前超时的问题（call_id=call-9）的迟到回答]\nA"),
            Some("call-9")
        );
    }

    #[test]
    fn pending_result_with_trailing_explanation_marks_continued() {
        // 回归：run_loop 生产写入的 pending_text 是「稳定 JSON + 换行 + 中文说明」。
        // 旧实现用 from_str 解析整段必然失败，超时问题在跨进程投影中被误判为
        // 「真实答案」而消失，GUI 重开会话后不再显示可回答卡片。
        let real_payload = "{\"pending\":true,\"callId\":\"c1\"}\n\
                            [ask_user 等待超时；问题仍可由用户稍后回答，模型应继续当前任务，不要重复提问。]";
        assert!(is_pending_result(real_payload));
        let messages = vec![
            assistant_ask("c1", TIMED_ARGS),
            tool_result("c1", real_payload),
        ];
        let pending = project_pending_questions(&messages);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].state, PendingQuestionState::Continued);
    }
}
