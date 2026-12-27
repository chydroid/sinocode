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
        self.restore_goal_condition_from_history();
        let normalized_args = sinocode_tools::normalize_goal_tool_args(args);
        let args = normalized_args.as_ref().unwrap_or(args);
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let criteria: Option<Vec<String>> = args
            .get("criteria")
            .and_then(|value| value.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect()
            });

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
                }
                Ok(
                    ToolExecutionResult::success(tool_name, text)
                        .with_structured_content(serde_json::json!({
                            "root_goal": root,
                            "description": condition.as_ref().map(|g| g.description.clone()),
                            "success_criteria": condition.as_ref().map(|g| g.success_criteria.clone()),
                            "completed": condition.as_ref().map(|g| g.completed),
                        })),
                )
            }
            "create_goal" => {
                if self.goal_condition().is_some() {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "已有显式目标条件；请用 update_goal 修改，避免静默覆盖用户设置",
                    ));
                }
                let Some(description) = description else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "create_goal 需要非空 description",
                    ));
                };
                let goal = crate::goal_evaluator::GoalCondition::custom(
                    description,
                    criteria.unwrap_or_default(),
                );
                self.set_root_goal(description);
                self.set_goal_condition(goal);
                self.emit_goal_updated();
                Ok(ToolExecutionResult::success(
                    tool_name,
                    format!("已创建目标：{description}"),
                ))
            }
            "update_goal" => {
                if args.get("clear").and_then(|v| v.as_bool()) == Some(true) {
                    self.clear_goal_condition();
                    self.emit_goal_updated();
                    return Ok(ToolExecutionResult::success(tool_name, "已清除目标条件。"));
                }
                let Some(existing) = self.goal_condition().cloned() else {
                    return Ok(ToolExecutionResult::failure(
                        tool_name,
                        "当前没有目标；请先用 create_goal 创建",
                    ));
                };
                let description = description
                    .map(str::to_string)
                    .unwrap_or_else(|| existing.description.clone());
                let criteria = criteria.unwrap_or_else(|| existing.success_criteria.clone());
                let goal = crate::goal_evaluator::GoalCondition::custom(&description, criteria);
                self.set_root_goal(&description);
                self.set_goal_condition(goal);
                self.emit_goal_updated();
                Ok(ToolExecutionResult::success(
                    tool_name,
                    format!("已更新目标：{description}"),
                ))
            }
            other => Ok(ToolExecutionResult::failure(
                other,
                format!("未知的目标工具: {other}"),
            )),
        }
    }
}
