// =============================================================================
// SinoCode Core - 模型可见的目标工具（create_goal / get_goal / update_goal）
// =============================================================================
//
// 融合点：CLI 已有 `/goal set|clear|status`，core 已有 `root_goal` 与
// `GoalCondition`（GoalEvaluator + Goal Gate 的真实消费方）。
// 本模块只把「设置/读取目标」暴露给模型，不新造目标存储：
// - `create_goal` / `update_goal` → 同时写 `root_goal` 与 GoalCondition，
//   使 Goal Gate 的收尾仲裁真的按用户目标判定；
// - `get_goal` → 返回两者当前值。
//
// 边界：`create_goal` 不覆盖**已显式注册的** GoalCondition（避免模型静默改掉
// 用户通过 `/goal` 设置的目标）；`root_goal` 本身可能由首条用户消息自动派生，
// 因此 create/update 会把它替换为模型显式声明的目标，这是预期行为。
// 需要修改已有条件时走 `update_goal`。`clear: true` 与 `/goal clear` 同义：
// 只清 GoalCondition，保留 root_goal 作为会话上下文。
// =============================================================================

use super::goal_lifecycle::{apply_goal_operation, GoalAuthority, GoalOperation};
use super::*;
use sinocode_tools::error::ToolResult;
use sinocode_tools::types::ToolExecutionResult;

/// 是否是目标工具（AgentLoop 拦截分派用）
pub(crate) fn is_goal_tool(name: &str) -> bool {
    matches!(name, "create_goal" | "get_goal" | "update_goal")
}

impl AgentLoop {
    /// 执行目标工具
    pub(crate) async fn execute_goal_tool(
        &mut self,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> ToolResult<ToolExecutionResult> {
        // GUI 每轮重建引擎时 GoalEvaluator 不随会话恢复；在目标工具入口按
        // 历史里的 create_goal 成功记录恢复一次，避免 update_goal 误报
        // 「当前没有目标」。无历史目标时保持原行为。
        self.ensure_goal_state_restored();
        // 本轮权威按驱动消息判定：goal-round 注入前缀 → GoalRound（受限），
        // 其余（用户真实输入）→ DirectHuman。REPL 复用同一实例跨轮，
        // 不能只在续轮驱动里置位而不清位。
        // 从尾部找最近的「实质驱动」user 消息：跳过 Goal Gate 等 hint 注入
        // （它们不改变本轮权威），goal-round 驱动文本 → GoalRound（受限），
        // 真实用户输入 → DirectHuman。REPL 复用同一实例跨轮，权威必须逐次判定。
        self.goal_turn_authority = GoalAuthority::DirectHuman;
        for message in self.messages.iter().rev() {
            if message.role != "user" {
                continue;
            }
            let text = message.content.as_text();
            let text = text.trim_start();
            if text.starts_with(super::goal_lifecycle::GOAL_ROUND_MESSAGE_PREFIX) {
                self.goal_turn_authority = GoalAuthority::GoalRound;
                break;
            }
            // 引擎注入（name 标记）不改变本轮权威：新数据靠 `user_injected` 标记识别，
            // 文本前缀只是历史存量兜底。`[用户补充信息]` 是用户原话的包装，仍算真实输入。
            if message.is_user_injected()
                && !text.starts_with(crate::soft_interrupt::INJECTED_HEADER)
            {
                continue;
            }
            if text.is_empty() || Self::is_agent_hint(text) {
                continue;
            }
            break;
        }
        let normalized_args = sinocode_tools::normalize_goal_tool_args(args);
        let args = normalized_args.as_ref().unwrap_or(args);

        match tool_name {
            "get_goal" => {
                let root = self.root_goal().map(str::to_string);
                let condition = self.goal_condition().cloned();
                if root.is_none() && condition.is_none() {
                    return Ok(ToolExecutionResult::success(
                        tool_name,
                        "当前未注册目标。可用 create_goal 设置目标与成功条件。",
                    ));
                }
                let mut text = String::new();
                if let Some(root) = &root {
                    text.push_str(&format!("根目标：{root}\n"));
                }
                if let Some(goal) = &condition {
                    text.push_str(&format!("目标条件：{}\n", goal.description));
                    if !goal.success_criteria.is_empty() {
                        text.push_str(&format!("成功条件：{}\n", goal.success_criteria.join("；")));
                    }
                    text.push_str(&format!(
                        "类型：{:?}，已完成：{}，评估次数：{}\n",
                        goal.goal_type, goal.completed, goal.evaluation_count
                    ));
                    text.push_str(&format!(
                        "goal_id：{}，revision：{}，相位：{:?}\n",
                        goal.id, goal.revision, goal.phase
                    ));
                    if let Some(reason) = &goal.blocked_reason {
                        text.push_str(&format!(
                            "受阻原因：{}（{}）\n",
                            reason.message, reason.code
                        ));
                    }
                    if goal.auto_continue || goal.rounds_started > 0 {
                        text.push_str(&format!(
                            "自动续轮：{}，已续 {}/{} 轮\n",
                            if goal.auto_continue { "开" } else { "关" },
                            goal.rounds_started,
                            goal.max_goal_rounds
                                .map(|cap| cap.to_string())
                                .unwrap_or_else(|| "未设上限".to_string())
                        ));
                    }
                }
                Ok(
                    ToolExecutionResult::success(tool_name, text)
                        .with_structured_content(serde_json::json!({
                            "root_goal": root,
                            "description": condition.as_ref().map(|g| g.description.clone()),
                            "success_criteria": condition.as_ref().map(|g| g.success_criteria.clone()),
                            "completed": condition.as_ref().map(|g| g.completed),
                            "goal_id": condition.as_ref().map(|g| g.id.clone()),
                            "revision": condition.as_ref().map(|g| g.revision),
                            "phase": condition.as_ref().map(|g| g.phase),
                            "blocked_reason": condition.as_ref().and_then(|g| g.blocked_reason.clone()),
                            "rounds_started": condition.as_ref().map(|g| g.rounds_started),
                            "max_goal_rounds": condition.as_ref().and_then(|g| g.max_goal_rounds),
                            "auto_continue": condition.as_ref().map(|g| g.auto_continue),
                        })),
                )
            }
            "create_goal" => {
                let Some(operation) = super::goal_lifecycle::operation_from_args(tool_name, args)
                else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "create_goal 需要非空 description",
                    ));
                };
                self.apply_goal_tool_operation(tool_name, &operation)
            }
            "update_goal" => {
                let Some(mut operation) =
                    super::goal_lifecycle::operation_from_args(tool_name, args)
                else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "update_goal 参数不合法",
                    ));
                };
                if let GoalOperation::Update { authority, .. } = &mut operation {
                    *authority = self.goal_turn_authority;
                }
                self.apply_goal_tool_operation(tool_name, &operation)
            }
            other => Ok(ToolExecutionResult::failure(
                other,
                format!("未知的目标工具: {other}"),
            )),
        }
    }

    /// 应用一次目标操作：与历史重放共用同一折叠语义（goal_lifecycle）。
    /// 成功 = durable 变更 + 快照事件 + 回执；失败 = 状态不变 + 拒绝原因。
    fn apply_goal_tool_operation(
        &mut self,
        tool_name: &str,
        operation: &GoalOperation,
    ) -> ToolResult<ToolExecutionResult> {
        let mut state = self.goal_condition().cloned();
        match apply_goal_operation(&mut state, operation) {
            Ok(receipt) => {
                match state {
                    Some(goal) => {
                        self.set_root_goal(goal.description.clone());
                        self.set_goal_condition(goal);
                    }
                    None => self.clear_goal_condition(),
                }
                self.emit_goal_updated();
                Ok(ToolExecutionResult::success(tool_name, receipt))
            }
            Err(reason) => Ok(ToolExecutionResult::failure(tool_name, reason)),
        }
    }

    /// 宿主命令入口（/goal pause|resume|edit）：权威最高，可解除持久暂停。
    /// 返回执行为成功时的回执文本；失败返回拒绝原因（宿主原样展示）。
    pub fn apply_host_goal_action(
        &mut self,
        action: &str,
        description: Option<String>,
        criteria: Option<Vec<String>>,
        max_goal_rounds: Option<usize>,
    ) -> Result<String, String> {
        self.ensure_goal_state_restored();
        let action = super::goal_lifecycle::GoalAction::parse(action)
            .ok_or_else(|| format!("未知的目标动作: {action}"))?;
        let operation = GoalOperation::Update {
            action: Some(action),
            description,
            criteria,
            clear: false,
            blocked_reason: None,
            max_goal_rounds,
            auto_continue: None,
            goal_id: None,
            revision: None,
            authority: GoalAuthority::Host,
        };
        let mut state = self.goal_condition().cloned();
        let receipt = apply_goal_operation(&mut state, &operation)?;
        match state {
            Some(goal) => {
                self.set_root_goal(goal.description.clone());
                self.set_goal_condition(goal);
            }
            None => self.clear_goal_condition(),
        }
        self.emit_goal_updated();
        Ok(receipt)
    }

    /// 确保目标状态已恢复（历史折叠）。已有显式状态时不覆盖。
    /// 宿主快照（GUI 恢复 / TUI 跨轮注入）优先于历史重放：它携带真实的
    /// id/revision 与续轮计数（宿主命令的 durable 变更不在工具历史里）。
    pub(crate) fn ensure_goal_state_restored(&mut self) {
        self.restore_goal_condition_from_history();
    }

    /// 宿主注入持久化目标快照（GUI state.goal_condition / TUI 跨轮快照）。
    /// 仅在引擎尚无显式目标时生效；下一次目标操作/轮开头据此恢复。
    pub fn set_restored_goal_snapshot(&mut self, goal: crate::goal_evaluator::GoalCondition) {
        self.goal_restore_suppressed = false;
        self.restored_goal_snapshot = Some(goal);
    }
}
