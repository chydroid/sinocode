// =============================================================================
// SinoCode Core - 运行时条目树（Pi 风格 active leaf / 分支 / context_edit）
// =============================================================================
// P4 立项（AGENTS.md §6「context_edit 运行时化」）：稳定 id 存储前置完成后，
// 把条目树的**运行时**能力接进主循环：
//
// 1. 活动路径仍是 `AgentLoop.messages` 这条线性 `Vec<ChatMessage>`——它就是
//    「当前叶子」回溯出的投影，全部既有主循环/压缩/rewind 代码零改动；
// 2. 非活动分支（`OffPathBranch`）保存被放弃的消息链：从活动路径某条消息
//    （`root_parent`）长出的后缀，可随时切换回来（原位分支，不重建会话文件）；
// 3. `context_edit`（`ContextEditState`）是**追加式**编辑：不改写原始消息，
//    只改变目标消息对未来模型上下文的贡献（删除或替换内容），分支相对
//    （编辑只在创建时所在路径上生效）。
//
// 与 Pi（`session-format.md`）的对应关系：
// - `OffPathBranch` ↔ 树上非活动路径的 `message` 条目链；
// - 切换分支时注入的 `[分支摘要]` 用户消息 ↔ `BranchSummaryEntry`（本项目用
//   确定性摘要管线 `ContextManager::generate_branch_summary`，全程无 LLM 调用）；
// - `ContextEditState` ↔ `ContextEditEntry`（replacement 为 None 表示移除）。
//
// 关键边界（勿破坏）：
// - 投影**只在构建 provider 请求时**应用（`AgentLoop::project_context_edits`）；
//   `self.messages` / `SessionData.messages` 永远保存原始历史，UI / 导出 /
//   压缩 / rewind / checkpoint 全部看到未编辑的真实数据；
// - 移除带 `tool_calls` 的 assistant 消息或 tool 结果会破坏 API 配对（400），
//   投影对这两类目标降级为占位符替换而非真删除；
// - 编辑目标的定位依赖消息稳定 id：压缩（`carry_over_message_ids`）与
//   rewind/checkpoint 都保 id，编辑在压缩后对保留段仍然生效；目标被摘要
//   掉时编辑自然失活（投影找不到 id 即跳过）。

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sinocode_models::types::{ChatMessage, MessageContent};

/// tool_calls / tool 结果被「移除」时保留的占位符正文
///
/// 直接删除会破坏 API 对 tool_calls/tool 结果配对的要求（OpenAI/Anthropic
/// 均返回 400），因此降级为占位符替换，保留消息骨架。
pub const CONTEXT_EDIT_PLACEHOLDER: &str =
    "[context_edit] 该消息已被用户从模型上下文中移除；为保持 tool_calls/tool 结果配对，此处以占位符保留。";

/// 非活动分支：从活动路径某条消息长出的被放弃消息链
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OffPathBranch {
    /// 分支 ID（uuid；CLI /checkout 按此切换）
    pub id: String,
    /// 分支点消息的稳定 id（空串 = 会话开头，整条活动路径都被放弃）
    pub root_parent: String,
    /// 该分支的消息（按链顺序；条目 id 即消息稳定 id）
    ///
    /// 与 `SessionData.messages` / `MessageRewindSnapshot.messages` 同一套
    /// 持久化钩子：`ChatMessage` 的自定义 Serialize 不输出 id，直接走默认
    /// serde 会把分支消息落成一串无 id 历史（跨进程无法被 context_edit /
    /// 切换分支定位）。
    #[serde(
        serialize_with = "crate::session_store::serialize_messages_with_ids",
        deserialize_with = "crate::session_store::deserialize_messages_with_ids"
    )]
    pub messages: Vec<ChatMessage>,
    /// 离开该路径时对其生成的确定性摘要（`/tree` 展示 + 导出为
    /// Pi `BranchSummaryEntry`；切换分支时同样内容会以 `[分支摘要]`
    /// 用户消息注入新活动路径）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// 创建时间（Unix 毫秒）
    pub created_at_ms: i64,
}

/// 追加式上下文编辑（对标 Pi `ContextEditEntry`）
///
/// `replacement` 为 `None` 表示把目标消息从模型上下文中移除（tool 配对目标
/// 降级为占位符）；为 `Some` 时只替换目标消息的 content，角色/工具调用等
/// 元数据不变。原始消息永远不被改写。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextEditState {
    /// 编辑 ID（uuid；用于撤销单条编辑）
    pub id: String,
    /// 目标消息的稳定 id
    pub target_id: String,
    /// 替换内容；None = 从上下文移除
    pub replacement: Option<MessageContent>,
    /// 创建时的活动叶子消息 id（**分支相对锚点**）：只有该 id 仍在当前
    /// 活动路径上时编辑才生效；切到别的分支后自动失活，切回来恢复
    #[serde(default)]
    pub created_at_leaf: String,
    /// 创建时间（Unix 毫秒）
    pub created_at_ms: i64,
}

/// 运行时条目树状态：非活动分支 + 追加式上下文编辑
///
/// 活动路径本身不在此结构中（就是 `AgentLoop.messages` 的线性顺序），
/// 因此空树 = 纯线性会话，零额外开销。随 `SessionData.entry_tree` 持久化。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeEntryTree {
    /// 非活动分支列表
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<OffPathBranch>,
    /// 追加式上下文编辑（按创建顺序；同一目标后者覆盖前者）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<ContextEditState>,
}

impl RuntimeEntryTree {
    /// 是否为空树（纯线性会话；持久化时据此省略字段，旧会话零迁移成本）
    pub fn is_empty(&self) -> bool {
        self.branches.is_empty() && self.edits.is_empty()
    }

    /// 找出对当前消息列表生效的编辑列表（同目标后者覆盖前者）
    ///
    /// 分支相对性：编辑仅在 `created_at_leaf` 仍在消息列表 id 集合中时生效；
    /// 同一目标有多条编辑时，按创建顺序后者覆盖前者（Pi「latest edit wins」）。
    pub fn applicable_edits<'a>(
        &'a self,
        messages: &[ChatMessage],
    ) -> Vec<(&'a str, &'a ContextEditState)> {
        let ids: Vec<&str> = messages.iter().filter_map(|m| m.id.as_deref()).collect();
        let mut out: Vec<(&str, &ContextEditState)> = Vec::new();
        for edit in &self.edits {
            let anchored =
                edit.created_at_leaf.is_empty() || ids.contains(&edit.created_at_leaf.as_str());
            if !anchored {
                continue;
            }
            match out.iter_mut().find(|(t, _)| *t == edit.target_id) {
                Some(slot) => slot.1 = edit,
                None => out.push((edit.target_id.as_str(), edit)),
            }
        }
        out
    }
}

/// 投影结果：应用 context_edit 后的模型可见消息
///
/// 输入的原始列表不被修改（调用方传入 clone）。
pub fn project_messages_with_edits(
    messages: Vec<ChatMessage>,
    edits: &[ContextEditState],
) -> Vec<ChatMessage> {
    if edits.is_empty() {
        return messages;
    }

    // 生效编辑映射：锚点仍在路径上 + 同目标后者覆盖前者
    let ids: Vec<&str> = messages.iter().filter_map(|m| m.id.as_deref()).collect();
    let mut by_target: Vec<(&str, &ContextEditState)> = Vec::new();
    for edit in edits {
        let anchored =
            edit.created_at_leaf.is_empty() || ids.contains(&edit.created_at_leaf.as_str());
        if !anchored {
            continue;
        }
        match by_target.iter_mut().find(|(t, _)| *t == edit.target_id) {
            Some(slot) => slot.1 = edit,
            None => by_target.push((edit.target_id.as_str(), edit)),
        }
    }
    if by_target.is_empty() {
        return messages;
    }

    let mut out: Vec<ChatMessage> = Vec::with_capacity(messages.len());
    for msg in messages {
        let applied = msg
            .id
            .as_deref()
            .and_then(|id| by_target.iter().find(|(t, _)| *t == id))
            .map(|(_, edit)| edit);
        match applied {
            None => out.push(msg),
            Some(edit) => match &edit.replacement {
                Some(content) => {
                    // 替换只改 content，保留角色/tool_calls/工具配对元数据
                    let mut msg = msg;
                    msg.content = content.clone();
                    out.push(msg);
                }
                None => {
                    // 移除：tool 结果 / 带 tool_calls 的 assistant 降级为占位符，
                    // 其余真删除
                    let is_tool_result = msg.role == "tool";
                    let has_tool_calls = msg
                        .tool_calls
                        .as_ref()
                        .is_some_and(|calls| !calls.is_empty());
                    if is_tool_result || has_tool_calls {
                        let mut msg = msg;
                        msg.content = MessageContent::text(CONTEXT_EDIT_PLACEHOLDER);
                        // 必须保留 assistant 的 tool_calls：紧随其后的 tool 结果
                        // 仍以 tool_call_id 指向它，清掉会让该结果变成孤儿工具消息
                        // → provider 校验失败（OpenAI/Anthropic 要求每个 tool 结果
                        //   都有对应的 assistant tool_call）。请求历史里的 tool_calls
                        //   只是历史记录，不会触发二次执行。
                        out.push(msg);
                    } else {
                        // 真删除：不进入模型上下文
                    }
                }
            },
        }
    }
    out
}

/// `branch_at` 结果
#[derive(Debug, Clone)]
pub struct BranchOutcome {
    /// 新分支 ID
    pub branch_id: String,
    /// 移入分支的消息数
    pub moved_count: usize,
    /// 实际分支点的可见消息编号（1-based；与 rewind 配对安全语义一致）
    pub actual_target: usize,
}

/// `switch_branch` 结果
#[derive(Debug, Clone)]
pub struct SwitchOutcome {
    /// 被激活的分支 ID
    pub activated_branch_id: String,
    /// 恢复的消息数
    pub restored_count: usize,
    /// 被放弃的当前尾部消息数（保存为新分支）
    pub abandoned_count: usize,
    /// 新保存分支的 ID（当前尾部非空时才有）
    pub saved_branch_id: Option<String>,
    /// 是否注入了 `[分支摘要]` 用户消息
    pub summary_injected: bool,
}

fn new_tree_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub(crate) fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// 两条消息是否同一条（稳定 id 优先；都缺 id 时退化为角色 + 正文比较）
fn same_message(a: &ChatMessage, b: &ChatMessage) -> bool {
    match (a.id.as_deref(), b.id.as_deref()) {
        (Some(x), Some(y)) => x == y,
        _ => a.role == b.role && a.content.as_text() == b.content.as_text(),
    }
}

/// 两条消息链的公共前缀长度（按消息身份比较）。
///
/// `/rewind` 树化用它判断回滚到底丢弃了哪一段：回滚前的历史与回滚后的
/// 历史共同的前缀是仍然存活的路径，其余进入非活动分支。检查点快照带稳定
/// id（P3），因此正常路径上这一步就是 id 集合比较。
pub fn common_prefix_len(a: &[ChatMessage], b: &[ChatMessage]) -> usize {
    a.iter()
        .zip(b.iter())
        .take_while(|(x, y)| same_message(x, y))
        .count()
}

pub(crate) fn new_branch(
    root_parent: impl Into<String>,
    messages: Vec<ChatMessage>,
) -> OffPathBranch {
    OffPathBranch {
        id: new_tree_id(),
        root_parent: root_parent.into(),
        messages,
        summary: None,
        created_at_ms: now_ms(),
    }
}

pub(crate) fn new_edit(
    target_id: impl Into<String>,
    replacement: Option<MessageContent>,
    created_at_leaf: impl Into<String>,
) -> ContextEditState {
    ContextEditState {
        id: new_tree_id(),
        target_id: target_id.into(),
        replacement,
        created_at_leaf: created_at_leaf.into(),
        created_at_ms: now_ms(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::types::{FunctionCall, ToolCall};

    fn msg(id: &str, role: &str, text: &str) -> ChatMessage {
        ChatMessage {
            id: Some(id.into()),
            role: role.into(),
            content: MessageContent::text(text),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            thinking_signature: None,
            timestamp_secs: None,
        }
    }

    fn tool_msg(id: &str, call_id: &str, text: &str) -> ChatMessage {
        let mut m = msg(id, "tool", text);
        m.tool_call_id = Some(call_id.into());
        m
    }

    fn assistant_with_tools(id: &str, text: &str, call_id: &str) -> ChatMessage {
        let mut m = msg(id, "assistant", text);
        m.tool_calls = Some(vec![ToolCall {
            id: call_id.into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "bash".into(),
                arguments: "{}".into(),
            },
        }]);
        m
    }

    fn edit(target: &str, replacement: Option<&str>, leaf: &str) -> ContextEditState {
        new_edit(target, replacement.map(MessageContent::text), leaf)
    }

    #[test]
    fn empty_tree_projects_unchanged() {
        let messages = vec![msg("u1", "user", "hello"), msg("a1", "assistant", "hi")];
        let original = project_messages_with_edits(messages.clone(), &[]);
        assert_eq!(original.len(), 2);
        assert_eq!(original[0].content.as_text(), "hello");
    }

    #[test]
    fn removal_drops_plain_messages() {
        let messages = vec![
            msg("u1", "user", "big context"),
            msg("a1", "assistant", "answer"),
        ];
        let edits = vec![edit("u1", None, "a1")];
        let out = project_messages_with_edits(messages, &edits);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id.as_deref(), Some("a1"));
    }

    #[test]
    fn replacement_keeps_role_and_metadata() {
        let call = assistant_with_tools("a1", "running tool", "c1");
        let edits = vec![edit("a1", Some("修正后的说明"), "a1")];
        let out = project_messages_with_edits(vec![call], &edits);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].content.as_text(), "修正后的说明");
        assert!(
            out[0].tool_calls.as_ref().is_some_and(|c| c.len() == 1),
            "替换不得丢 tool_calls"
        );
    }

    #[test]
    fn tool_result_removal_degrades_to_placeholder() {
        let messages = vec![
            assistant_with_tools("a1", "", "c1"),
            tool_msg("t1", "c1", "huge output"),
        ];
        let edits = vec![edit("t1", None, "t1")];
        let out = project_messages_with_edits(messages, &edits);
        assert_eq!(out.len(), 2, "tool 结果不能真删除（破坏配对）");
        assert_eq!(out[1].content.as_text(), CONTEXT_EDIT_PLACEHOLDER);
        assert_eq!(out[1].tool_call_id.as_deref(), Some("c1"));
    }

    #[test]
    fn assistant_with_tool_calls_removal_degrades_to_placeholder() {
        let messages = vec![
            assistant_with_tools("a1", "let me check", "c1"),
            tool_msg("t1", "c1", "result"),
        ];
        let edits = vec![edit("a1", None, "t1")];
        let out = project_messages_with_edits(messages, &edits);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].content.as_text(), CONTEXT_EDIT_PLACEHOLDER);
        // 必须保留 tool_calls：其后的 tool 结果以 tool_call_id=c1 指向它，
        // 清掉会让 tool 结果变成孤儿消息 → provider 拒绝整个请求。
        let calls = out[0].tool_calls.as_ref().expect("占位符须保留 tool_calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "c1");
        assert_eq!(out[1].tool_call_id.as_deref(), Some("c1"));
    }

    #[test]
    fn unanchored_edit_is_inert() {
        // 编辑锚点不在当前路径（已切到别的分支）→ 不生效
        let messages = vec![msg("u1", "user", "kept"), msg("a1", "assistant", "ok")];
        let edits = vec![edit("u1", None, "missing-leaf")];
        let out = project_messages_with_edits(messages, &edits);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].content.as_text(), "kept");
    }

    #[test]
    fn latest_edit_wins_per_target() {
        let messages = vec![msg("u1", "user", "original")];
        let edits = vec![
            edit("u1", Some("first"), "u1"),
            edit("u1", Some("second"), "u1"),
        ];
        let out = project_messages_with_edits(messages, &edits);
        assert_eq!(out[0].content.as_text(), "second");
    }

    #[test]
    fn empty_anchor_applies_on_any_path() {
        // created_at_leaf 为空（会话开头创建的编辑）在任意路径生效
        let messages = vec![msg("u1", "user", "x")];
        let edits = vec![edit("u1", Some("edited"), "")];
        let out = project_messages_with_edits(messages, &edits);
        assert_eq!(out[0].content.as_text(), "edited");
    }

    #[test]
    fn missing_target_is_skipped() {
        let messages = vec![msg("u1", "user", "kept")];
        let edits = vec![edit("nope", None, "u1")];
        let out = project_messages_with_edits(messages, &edits);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].content.as_text(), "kept");
    }

    #[test]
    fn removal_unpairs_placeholder_keeps_tool_call_id() {
        // 端到端配对：assistant(tool_calls) → tool 占位符仍是合法请求序列
        let messages = vec![
            assistant_with_tools("a1", "", "c1"),
            tool_msg("t1", "c1", "out"),
            msg("a2", "assistant", "done"),
        ];
        let edits = vec![edit("t1", None, "a2"), edit("a2", None, "a2")];
        let out = project_messages_with_edits(messages, &edits);
        assert_eq!(out.len(), 2, "a2 是普通 assistant，可真删除");
        assert_eq!(out[0].role, "assistant");
        assert_eq!(out[1].content.as_text(), CONTEXT_EDIT_PLACEHOLDER);
    }

    // =========================================================================
    // common_prefix_len（/rewind 树化的切点判断）
    // =========================================================================

    #[test]
    fn common_prefix_by_stable_id() {
        let a = vec![msg("m1", "user", "q1"), msg("m2", "assistant", "r1")];
        let b = vec![msg("m1", "user", "q1")];
        assert_eq!(common_prefix_len(&a, &b), 1);
        assert_eq!(common_prefix_len(&b, &a), 1, "短链整体是长链前缀");
        assert_eq!(common_prefix_len(&a, &a), 2);
    }

    #[test]
    fn common_prefix_differs_when_id_differs_even_if_text_same() {
        // 同文本不同 id = 不同消息（压缩重写/分支复制后 id 才是身份）
        let a = vec![msg("m1", "user", "同一句话")];
        let b = vec![msg("m9", "user", "同一句话")];
        assert_eq!(common_prefix_len(&a, &b), 0);
    }

    #[test]
    fn common_prefix_falls_back_to_role_and_text_without_ids() {
        let mut a = msg("x", "user", "q1");
        a.id = None;
        let mut b = msg("y", "user", "q1");
        b.id = None;
        assert_eq!(
            common_prefix_len(&[a.clone()], &[b]),
            1,
            "都缺 id 时按正文判等"
        );
        let mut c = msg("z", "user", "q2");
        c.id = None;
        assert_eq!(common_prefix_len(&[a], &[c]), 0);
    }
}
