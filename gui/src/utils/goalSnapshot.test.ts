import { describe, expect, it } from "vitest";
import { snapshotFromGoalEvent } from "./goalSnapshot";

describe("snapshotFromGoalEvent", () => {
  it("condition 为 null 时返回 null（目标已清除）", () => {
    expect(snapshotFromGoalEvent({ condition: null })).toBeNull();
    expect(snapshotFromGoalEvent({})).toBeNull();
  });

  it("无 judge 结果时 evaluations 全部为 null（未评估，不显示假勾选）", () => {
    const snapshot = snapshotFromGoalEvent({
      condition: {
        description: "修复主循环缺陷",
        success_criteria: ["测试通过", "已发布"],
        completed: false,
      },
    });
    expect(snapshot).not.toBeNull();
    expect(snapshot!.criteria).toHaveLength(2);
    expect(snapshot!.evaluations).toEqual([null, null]);
    expect(snapshot!.completed).toBe(false);
    expect(snapshot!.phase).toBe("active");
    expect(snapshot!.blockedReason).toBeNull();
  });

  it("judge 结果按 0 基 index 对位，缺项保持 null", () => {
    const snapshot = snapshotFromGoalEvent({
      condition: {
        description: "g",
        success_criteria: ["a", "b", "c"],
        completed: false,
      },
      criteria_evaluations: [
        { index: 0, met: true, reason: "已验证" },
        { index: 2, met: false, reason: "未完成" },
      ],
    });
    expect(snapshot!.evaluations[0]).toEqual({
      index: 0,
      met: true,
      reason: "已验证",
    });
    expect(snapshot!.evaluations[1]).toBeNull();
    expect(snapshot!.evaluations[2]?.met).toBe(false);
  });

  it("越界 index 丢弃（防御旧数据的 1 基 index）", () => {
    const snapshot = snapshotFromGoalEvent({
      condition: {
        description: "g",
        success_criteria: ["a"],
        completed: true,
      },
      criteria_evaluations: [
        { index: 1, met: true, reason: "1 基旧数据" },
        { index: -1, met: true, reason: "非法" },
      ],
    });
    expect(snapshot!.evaluations).toEqual([null]);
    expect(snapshot!.completed).toBe(true);
  });

  it("success_criteria 缺失时按空数组处理", () => {
    const snapshot = snapshotFromGoalEvent({
      condition: {
        description: "g",
        completed: false,
      } as never,
    });
    expect(snapshot!.criteria).toEqual([]);
    expect(snapshot!.evaluations).toEqual([]);
  });

  it("透传 phase 与 blocked_reason（paused/blocked 快照）", () => {
    const paused = snapshotFromGoalEvent({
      condition: {
        description: "g",
        success_criteria: ["a"],
        completed: false,
        phase: "paused",
      },
    });
    expect(paused!.phase).toBe("paused");
    expect(paused!.blockedReason).toBeNull();

    const blocked = snapshotFromGoalEvent({
      condition: {
        description: "g",
        success_criteria: ["a"],
        completed: false,
        phase: "blocked",
        blocked_reason: { code: "round-limit", message: "自动续轮达到上限" },
      },
    });
    expect(blocked!.phase).toBe("blocked");
    expect(blocked!.blockedReason).toEqual({
      code: "round-limit",
      message: "自动续轮达到上限",
    });
  });
});
