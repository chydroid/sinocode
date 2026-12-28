import type { AgentStreamEvent, GoalSnapshot } from "../types";

/**
 * 把 goal_updated 事件归一成展示快照。
 * - condition 为 null/缺失 → null（目标已清除）。
 * - evaluations 与 criteria 等长；未评估的条目为 null（不显示假勾选）。
 * - 后端已把 judge 的 index 归一为 0 基；越界项丢弃（防御旧数据）。
 */
export function snapshotFromGoalEvent(
  event: Pick<AgentStreamEvent, "condition" | "criteria_evaluations">,
): GoalSnapshot | null {
  const condition = event.condition;
  if (!condition || !condition.description) return null;
  const criteria = Array.isArray(condition.success_criteria)
    ? condition.success_criteria
    : [];
  const evaluations: GoalSnapshot["evaluations"] = criteria.map(() => null);
  for (const evaluation of event.criteria_evaluations ?? []) {
    if (
      typeof evaluation?.index === "number" &&
      evaluation.index >= 0 &&
      evaluation.index < criteria.length
    ) {
      evaluations[evaluation.index] = evaluation;
    }
  }
  return {
    description: condition.description,
    criteria,
    evaluations,
    completed: condition.completed === true,
    phase: condition.phase ?? "active",
    blockedReason: condition.blocked_reason ?? null,
  };
}
