// =============================================================================
// SinoCode Core - Agent Loop: 运行时条目树操作（P4）
// =============================================================================
// branch_at（原位分支，保留被放弃后缀）/ switch_branch（切换分支，注入
// 确定性分支摘要）/ context_edit（追加式上下文编辑）。
//
// 边界（AGENTS.md §5 运行时条目树契约）：
// - `messages` 永远保存**原始**历史；context_edit 投影只在构建 provider
//   请求时应用（`project_context_edits`，见 step_infer / tool_execution
//   的请求构造点），UI / 导出 / 压缩 / rewind / checkpoint 全部看到未编辑数据；
// - 切换分支的确定性摘要复用 `ContextManager::generate_branch_summary`
//   （与 `Session::branch()` 同一管线，全程无 LLM 调用）；
// - 目标定位依赖消息稳定 id：压缩（`carry_over_message_ids`）与
//   rewind/checkpoint 都保 id；目标被压缩摘要掉后编辑自然失活（不报错）。

use super::*;

impl AgentLoop {
    // =========================================================================
    // 条目树视图
    // =========================================================================

    /// 运行时条目树（非活动分支 + 追加式编辑）
    pub fn entry_tree(&self) -> &crate::session_tree::RuntimeEntryTree {
        &self.entry_tree
    }

    /// 恢复持久化的条目树（会话回放；空树 = 纯线性会话）
    pub fn set_entry_tree(&mut self, tree: crate::session_tree::RuntimeEntryTree) {
        self.entry_tree = tree;
    }

    /// 清空条目树（/clear 等整体重置语义；分支与编辑全部丢弃）
    pub fn reset_entry_tree(&mut self) {
        self.entry_tree = crate::session_tree::RuntimeEntryTree::default();
    }

    /// 非活动分支列表
    pub fn list_branches(&self) -> &[crate::session_tree::OffPathBranch] {
        &self.entry_tree.branches
    }

    /// 追加式上下文编辑列表
    pub fn list_context_edits(&self) -> &[crate::session_tree::ContextEditState] {
        &self.entry_tree.edits
    }

    // =========================================================================
    // context_edit（追加式，只在 provider 请求投影中生效）
    // =========================================================================

    /// 追加一条上下文编辑，返回编辑 ID（供撤销）。
    ///
    /// - `target_id`：目标消息的稳定 id，必须存在于当前活动路径；
    /// - `replacement = None`：从模型上下文中移除目标（tool 结果 /
    ///   带 tool_calls 的 assistant 在投影时降级为占位符以保 API 配对）；
    /// - `replacement = Some(content)`：只替换 content，角色与元数据不变。
    ///
    /// 原始 `messages` 不被改写；编辑是分支相对的（锚定创建时的活动叶子）。
    pub fn context_edit(
        &mut self,
        target_id: &str,
        replacement: Option<sinocode_models::types::MessageContent>,
    ) -> CoreResult<String> {
        if self
            .messages
            .iter()
            .all(|m| m.id.as_deref() != Some(target_id))
        {
            return Err(CoreError::SessionError(format!(
                "context_edit 目标消息不存在: {}（按消息稳定 id 定位，可用 /tree 查看当前路径）",
                target_id
            )));
        }
        let created_at_leaf = self
            .messages
            .last()
            .and_then(|m| m.id.clone())
            .unwrap_or_default();
        let edit = crate::session_tree::new_edit(target_id, replacement, created_at_leaf);
        let id = edit.id.clone();
        info!(
            "context_edit: target={} mode={} edit_id={}（只影响未来请求，原始历史不变）",
            target_id,
            if edit.replacement.is_some() {
                "replace"
            } else {
                "remove"
            },
            id
        );
        self.entry_tree.edits.push(edit);
        Ok(id)
    }

    /// 撤销一条上下文编辑（精确 id 或唯一前缀），返回被撤销的编辑 id。
    pub fn remove_context_edit(&mut self, edit_id: &str) -> CoreResult<String> {
        let pos = resolve_id_prefix(
            self.entry_tree
                .edits
                .iter()
                .map(|e| e.id.as_str())
                .collect(),
            edit_id,
        )
        .ok_or_else(|| {
            CoreError::SessionError(format!(
                "context_edit 编辑不存在: {}（可用 /tree 查看编辑列表）",
                edit_id
            ))
        })?;
        let removed = self.entry_tree.edits.remove(pos);
        info!(
            "context_edit 撤销: edit_id={} target={}",
            removed.id, removed.target_id
        );
        Ok(removed.id)
    }

    /// 应用 context_edit 投影（构建 provider 请求前调用）。
    ///
    /// 无编辑时原样返回（零开销）；有编辑时按稳定 id 删除/替换目标消息，
    /// tool 配对目标降级为占位符（见 `session_tree` 模块头注释）。
    pub fn project_context_edits(&self, messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
        crate::session_tree::project_messages_with_edits(messages, &self.entry_tree.edits)
    }

    // =========================================================================
    // 分支（branch_at / switch_branch）
    // =========================================================================

    /// 在第 `message_index` 条可见消息处开分支（1-based，user/assistant 编号，
    /// 与 /rewind 同一套配对安全语义）。
    ///
    /// 与 `rewind_to_message` 的区别：rewind **销毁**后缀（仅一步 undo），
    /// branch_at 把后缀保存为可切换的非活动分支（原位分支，Pi /tree 语义）。
    /// `summary` 为该分支记录的可读说明（`/tree` 展示与导出用，可为 None）。
    pub fn branch_at(
        &mut self,
        message_index: usize,
        summary: Option<String>,
    ) -> CoreResult<crate::session_tree::BranchOutcome> {
        let (truncated, result) =
            crate::message_rewind::rewind_to_message(&self.messages, message_index)
                .map_err(CoreError::SessionError)?;
        if result.removed_count == 0 {
            return Err(CoreError::SessionError(
                "分支点之后没有消息，无可保留的后缀（如需清空请用 /clear）".into(),
            ));
        }

        let mut moved: Vec<ChatMessage> =
            self.messages[self.messages.len() - result.removed_count..].to_vec();
        // 防御：后缀消息必须有稳定 id（正常路径早经 ensure_message_ids 回填）
        for m in &mut moved {
            if m.id.is_none() {
                m.id = Some(uuid::Uuid::new_v4().simple().to_string());
            }
        }
        let root_parent = truncated
            .last()
            .and_then(|m| m.id.clone())
            .unwrap_or_default();

        let mut branch = crate::session_tree::new_branch(root_parent, moved);
        branch.summary = summary;
        let branch_id = branch.id.clone();
        let moved_count = branch.messages.len();

        self.entry_tree.branches.push(branch);
        self.set_messages(truncated);

        info!(
            "branch_at: 分支 {} 保存 {} 条消息（分支点可见消息 #{}, root_parent）",
            branch_id, moved_count, result.actual_target
        );
        Ok(crate::session_tree::BranchOutcome {
            branch_id,
            moved_count,
            actual_target: result.actual_target,
        })
    }

    /// 切换到指定分支（精确 id 或唯一前缀）。
    ///
    /// 语义（对标 Pi /tree）：
    /// 1. 当前活动路径上分歧点之后的后缀保存为新分支（可随时切回）；
    /// 2. 对被放弃的后缀生成**确定性分支摘要**并以 `[分支摘要]` 用户消息
    ///    注入新活动路径（复用 `generate_branch_summary`，无 LLM 调用）；
    /// 3. 目标分支的消息恢复到活动路径末尾。
    ///
    /// 目标分支的分支点不在当前路径上时，自动先切到包含它的中间分支
    /// （最多 8 层，防环）。
    pub fn switch_branch(
        &mut self,
        branch_id: &str,
    ) -> CoreResult<crate::session_tree::SwitchOutcome> {
        let idx = resolve_id_prefix(
            self.entry_tree
                .branches
                .iter()
                .map(|b| b.id.as_str())
                .collect(),
            branch_id,
        )
        .ok_or_else(|| {
            let ids: Vec<String> = self
                .entry_tree
                .branches
                .iter()
                .map(|b| format!("{}({}条消息)", b.id, b.messages.len()))
                .collect();
            CoreError::SessionError(format!(
                "分支不存在: {}（可用分支: {}）",
                branch_id,
                if ids.is_empty() {
                    "无".into()
                } else {
                    ids.join(", ")
                }
            ))
        })?;

        // 解析分歧点：目标分支点不在当前路径时，先切到包含它的中间分支
        let mut hops = 0usize;
        loop {
            let root_parent = self.entry_tree.branches[idx].root_parent.clone();
            let on_path = root_parent.is_empty()
                || self
                    .messages
                    .iter()
                    .any(|m| m.id.as_deref() == Some(root_parent.as_str()));
            if on_path {
                break;
            }
            let mid = self.entry_tree.branches.iter().position(|b| {
                b.id != self.entry_tree.branches[idx].id
                    && b.messages
                        .iter()
                        .any(|m| m.id.as_deref() == Some(root_parent.as_str()))
            });
            let Some(mid) = mid else {
                return Err(CoreError::SessionError(format!(
                    "分支 {} 的分支点 {} 既不在当前活动路径上，也找不到可先切换的中间分支",
                    self.entry_tree.branches[idx].id, root_parent
                )));
            };
            hops += 1;
            if hops > 8 {
                return Err(CoreError::SessionError(
                    "分支切换嵌套过深（>8 层中间分支），已中止以防环".into(),
                ));
            }
            // 中间跳转不注入摘要（摘要只对最终目标分支的放弃路径生成）
            self.activate_branch_inner(mid, false)?;
        }

        self.activate_branch_inner(idx, true)
    }

    /// 激活指定下标的分支（内部实现）。
    ///
    /// `with_summary`：为被放弃的当前尾部生成确定性摘要并注入新路径；
    /// 中间跳转传 false，避免链式切换时注入多条摘要。
    fn activate_branch_inner(
        &mut self,
        idx: usize,
        with_summary: bool,
    ) -> CoreResult<crate::session_tree::SwitchOutcome> {
        let branch = self.entry_tree.branches[idx].clone();
        let div = if branch.root_parent.is_empty() {
            0usize
        } else {
            self.messages
                .iter()
                .position(|m| m.id.as_deref() == Some(branch.root_parent.as_str()))
                .map(|p| p + 1)
                .ok_or_else(|| {
                    CoreError::SessionError(format!(
                        "分支点 {} 不在当前活动路径上，无法切换分支 {}",
                        branch.root_parent, branch.id
                    ))
                })?
        };

        let abandoned_count = self.messages.len() - div;
        let tail: Vec<ChatMessage> = self.messages.split_off(div);

        let mut saved_branch_id = None;
        let mut summary_injected = false;
        if !tail.is_empty() {
            let summary_text = if with_summary {
                let parent = if div == 0 {
                    "session-start".to_string()
                } else {
                    branch.root_parent.clone()
                };
                Some(self.context.generate_branch_summary(&parent, &tail))
            } else {
                None
            };
            let mut saved = crate::session_tree::new_branch(branch.root_parent.clone(), tail);
            saved.summary = summary_text.clone();
            if let Some(text) = summary_text {
                // Pi 语义：被放弃路径的摘要在新路径上可见（作为用户消息进入上下文）
                self.messages
                    .push(ChatMessage::user(format!("[分支摘要]\n{}", text)));
                summary_injected = true;
            }
            saved_branch_id = Some(saved.id.clone());
            self.entry_tree.branches.push(saved);
        }

        let restored_count = branch.messages.len();
        self.messages.extend(branch.messages);

        // 先移除已激活分支再落新分支，避免下标偏移
        self.entry_tree.branches.remove(idx);
        self.invalidate_token_anchor();

        info!(
            "switch_branch: 激活 {}（恢复 {} 条），放弃 {} 条（新分支 {:?}，摘要注入 {}）",
            branch.id, restored_count, abandoned_count, saved_branch_id, summary_injected
        );
        Ok(crate::session_tree::SwitchOutcome {
            activated_branch_id: branch.id,
            restored_count,
            abandoned_count,
            saved_branch_id,
            summary_injected,
        })
    }
}

/// 精确 id 优先、唯一前缀兜底的 id 解析（CLI 手感）
fn resolve_id_prefix(ids: Vec<&str>, query: &str) -> Option<usize> {
    if let Some(pos) = ids.iter().position(|id| *id == query) {
        return Some(pos);
    }
    let matches: Vec<usize> = ids
        .iter()
        .enumerate()
        .filter(|(_, id)| id.starts_with(query))
        .map(|(i, _)| i)
        .collect();
    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::error::ModelResult;
    use sinocode_models::provider::ProviderConfig;
    use sinocode_models::provider::ProviderType;
    use sinocode_models::types::{ChatResponse, FunctionCall, MessageContent, ToolCall};
    use sinocode_tools::executor::ToolExecutor;
    use sinocode_tools::registry::ToolRegistry;
    use sinocode_tools::types::ToolContext;

    /// 永不联网的空响应 provider（本模块测试不发真实推理请求）
    struct NullProvider {
        config: ProviderConfig,
    }

    impl NullProvider {
        fn new() -> Self {
            Self {
                config: ProviderConfig::openai("mock-key"),
            }
        }
    }

    #[async_trait::async_trait]
    impl ModelProvider for NullProvider {
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            Err(sinocode_models::error::ModelError::ApiError(
                "entry_tree 测试不应发起推理".to_string(),
            ))
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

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

    fn loop_with(messages: Vec<ChatMessage>) -> AgentLoop {
        let registry = Arc::new(ToolRegistry::default());
        let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
        let config = AgentLoopConfig::default();
        let mut loop_ = AgentLoop::new(config, Arc::new(NullProvider::new()), executor);
        loop_.set_messages(messages);
        loop_
    }

    fn tool_call(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            call_type: "function".into(),
            function: FunctionCall {
                name: "bash".into(),
                arguments: "{}".into(),
            },
        }
    }

    #[test]
    fn branch_at_preserves_tail_and_switch_back_restores() {
        let mut l = loop_with(vec![
            msg("u1", "user", "q1"),
            msg("a1", "assistant", "r1"),
            msg("u2", "user", "q2"),
            msg("a2", "assistant", "r2"),
        ]);

        // 在第 2 条可见消息（a1）处开分支：u2/a2 进入分支
        let out = l.branch_at(2, Some("探索另一条路".into())).unwrap();
        assert_eq!(out.moved_count, 2);
        assert_eq!(l.messages().len(), 2);
        assert_eq!(l.list_branches().len(), 1);
        let branch_id = out.branch_id;

        // 切回去：当前尾部为空，直接恢复
        let sw = l.switch_branch(&branch_id).unwrap();
        assert_eq!(sw.restored_count, 2);
        assert_eq!(l.messages().len(), 4);
        assert!(l.list_branches().is_empty(), "切回后分支应清空");
        let texts: Vec<String> = l.messages().iter().map(|m| m.content.as_text()).collect();
        assert_eq!(texts, vec!["q1", "r1", "q2", "r2"]);
    }

    #[test]
    fn switch_branch_saves_abandoned_tail_with_summary() {
        let mut l = loop_with(vec![
            msg("u1", "user", "q1"),
            msg("a1", "assistant", "r1"),
            msg("u2", "user", "q2"),
            msg("a2", "assistant", "r2"),
        ]);
        // 在 a1（第 2 条可见消息）处开分支：u2/a2 进入分支
        let out = l.branch_at(2, None).unwrap();
        let branch_id = out.branch_id;

        // 主线继续新方向（新消息用全新 id，与分支内消息不冲突），然后切回分支：
        // 当前尾部应保存为新分支并注入摘要
        l.set_messages(vec![
            msg("u1", "user", "q1"),
            msg("a1", "assistant", "r1"),
            msg("u3", "user", "新方向的问题"),
            msg("a3", "assistant", "新方向的回答"),
        ]);
        let sw = l.switch_branch(&branch_id).unwrap();
        assert_eq!(sw.restored_count, 2, "u2/a2 应被恢复");
        assert_eq!(sw.abandoned_count, 2, "u3/a3 应被保存为分支");
        assert!(sw.saved_branch_id.is_some());
        assert!(sw.summary_injected, "应注入确定性分支摘要");

        // 活动路径 = [u1, a1, 摘要, q2, r2]：摘要消息描述被放弃的路径
        assert_eq!(l.messages().len(), 5);
        assert!(
            l.messages()[2].content.as_text().contains("[分支摘要]"),
            "第 3 条应是分支摘要消息"
        );
        assert_eq!(l.list_branches().len(), 1, "被放弃的新方向应可切换");

        // 再切回「新方向」：当前尾部（摘要+q2+r2）保存，恢复 u3/a3
        let other = l.list_branches()[0].id.clone();
        let sw2 = l.switch_branch(&other).unwrap();
        assert_eq!(sw2.restored_count, 2);
        let last = l.messages().last().unwrap().content.as_text();
        assert_eq!(last, "新方向的回答");
    }

    #[test]
    fn branch_at_pairing_safety_moves_whole_tool_round() {
        let mut l = loop_with(vec![
            msg("u1", "user", "q1"),
            msg("a1", "assistant", "r1"),
            {
                let mut m = msg("a2", "assistant", "");
                m.tool_calls = Some(vec![tool_call("c1")]);
                m
            },
            tool_msg("t1", "c1", "result"),
        ]);
        // a2 带 tool_calls：branch_at 应自动回退到前一条可回滚消息（a1）
        let out = l.branch_at(3, None).unwrap();
        assert_eq!(out.actual_target, 2, "配对安全应回退到 a1");
        assert_eq!(out.moved_count, 2, "a2 + t1 一起进分支");
        let last = l.messages().last().unwrap().content.as_text();
        assert_eq!(last, "r1");
    }

    #[test]
    fn context_edit_applies_to_provider_request_only() {
        let mut l = loop_with(vec![
            msg("u1", "user", "huge tool output"),
            msg("a1", "assistant", "answer"),
        ]);
        // 原始历史不变
        let edit_id = l.context_edit("u1", None).unwrap();
        assert_eq!(l.messages().len(), 2);
        assert_eq!(l.messages()[0].content.as_text(), "huge tool output");

        // provider 请求投影生效
        let projected = l.project_context_edits(l.messages().to_vec());
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].id.as_deref(), Some("a1"));

        // 撤销后投影恢复
        l.remove_context_edit(&edit_id).unwrap();
        let projected = l.project_context_edits(l.messages().to_vec());
        assert_eq!(projected.len(), 2);
    }

    #[test]
    fn context_edit_tool_result_keeps_pairing_in_request() {
        let mut l = loop_with(vec![
            {
                let mut m = msg("a1", "assistant", "");
                m.tool_calls = Some(vec![tool_call("c1")]);
                m
            },
            tool_msg("t1", "c1", "giant output"),
            msg("a2", "assistant", "done"),
        ]);
        l.context_edit("t1", None).unwrap();
        let projected = l.project_context_edits(l.messages().to_vec());
        assert_eq!(projected.len(), 3, "tool 结果降级为占位符，不破坏配对");
        assert_eq!(
            projected[1].content.as_text(),
            crate::session_tree::CONTEXT_EDIT_PLACEHOLDER
        );
        assert_eq!(projected[1].tool_call_id.as_deref(), Some("c1"));
    }

    #[test]
    fn context_edit_requires_existing_target() {
        let mut l = loop_with(vec![msg("u1", "user", "hi")]);
        let err = l.context_edit("missing", None).unwrap_err();
        assert!(err.to_string().contains("目标消息不存在"));
    }

    #[test]
    fn context_edit_is_branch_relative() {
        let mut l = loop_with(vec![
            msg("u1", "user", "q1"),
            msg("a1", "assistant", "r1"),
            msg("u2", "user", "q2"),
        ]);
        // 在主线尾部（u2）创建的编辑
        l.context_edit("u1", Some(MessageContent::text("edited")))
            .unwrap();

        // 切到分支（u2 被放弃）后，编辑锚点 u2 不在新路径上 → 失活
        let out = l.branch_at(2, None).unwrap();
        let projected = l.project_context_edits(l.messages().to_vec());
        assert_eq!(projected[0].content.as_text(), "q1", "分支上编辑应失活");

        // 切回主线（u2 所在分支）后编辑恢复生效
        l.switch_branch(&out.branch_id).unwrap();
        let projected = l.project_context_edits(l.messages().to_vec());
        assert_eq!(
            projected
                .iter()
                .find(|m| m.id.as_deref() == Some("u1"))
                .unwrap()
                .content
                .as_text(),
            "edited",
            "切回原路径后编辑应恢复"
        );
    }

    #[test]
    fn branch_ids_resolve_by_prefix() {
        let mut l = loop_with(vec![msg("u1", "user", "q1"), msg("a1", "assistant", "r1")]);
        let out = l.branch_at(1, None).unwrap();
        let full = out.branch_id;
        let prefix = &full[..6.min(full.len())];
        let sw = l.switch_branch(prefix).unwrap();
        assert_eq!(sw.activated_branch_id, full);
    }

    #[test]
    fn reset_entry_tree_clears_everything() {
        let mut l = loop_with(vec![msg("u1", "user", "q1"), msg("a1", "assistant", "r1")]);
        l.branch_at(1, None).unwrap();
        l.context_edit("u1", None).unwrap();
        assert!(!l.entry_tree().is_empty());
        l.reset_entry_tree();
        assert!(l.entry_tree().is_empty());
    }
}
