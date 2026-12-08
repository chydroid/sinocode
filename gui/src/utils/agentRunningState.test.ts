import { describe, it, expect } from "vitest";
import { shouldResumeRunning } from "./agentRunningState";

/// 回归：后端「先 error、后继续推理」时，停止按钮必须能回来。
///
/// 2026-12-08 21:2x 会话实证：后台看护 kill 后台 publish.ps1 后发了 `error`
/// 事件，前端据此 `setIsRunning(false)`，停止按钮（只在 isRunning 时渲染）
/// 随之消失；但后端 loop 继续跑了 20+ 轮工具调用，用户无法中止只能强杀进程。
/// 修复后 `inference_start` 会把运行态同步回来。
describe("shouldResumeRunning", () => {
  it("非终态 error 之后收到推理开始：恢复运行态（停止按钮回来）", () => {
    expect(shouldResumeRunning(false, false)).toBe(true);
  });

  it("已在运行时保持幂等，不重复 setState", () => {
    expect(shouldResumeRunning(true, false)).toBe(false);
  });

  it("用户点过停止后，迟到事件不得复活运行态", () => {
    expect(shouldResumeRunning(false, true)).toBe(false);
    expect(shouldResumeRunning(true, true)).toBe(false);
  });
});
