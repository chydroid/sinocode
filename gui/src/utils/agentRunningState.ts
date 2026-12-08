// =============================================================================
// 运行态（isRunning）同步判定
// =============================================================================
//
// 背景（2026-12-08 21:2x 会话实证）：后端存在「先发 `error`、随后继续下一轮
// 推理」的可恢复路径（后台看护 kill 后台命令、单次推理超时、工具调用全无效、
// 工具阶段兜底超时等）。前端把任何 `error` 当终态处理（`useAgent` 的
// `case "error"` 会 `setIsRunning(false)`），而「终止LLM执行」按钮只在
// `isRunning` 时渲染，于是用户看到「后端还在跑、停止按钮却没了」，只能强杀
// 进程。修复有两半：后端非终态不再发 `Error`（根治），前端在 `inference_start`
// 到达时把运行态重新同步回 true（兜底，防未来再出现同类错配）。

/// `inference_start` 到达时是否应把运行态重新置为 true。
///
/// - 已在运行：无需重复 setState（幂等，避免每轮推理都触发一次渲染）；
/// - 用户刚点过停止（`manualStop`）：不得被迟到事件复活，否则 spinner 与
///   停止按钮会永久挂在「运行中」。
export function shouldResumeRunning(
  isRunning: boolean,
  manualStop: boolean
): boolean {
  return !isRunning && !manualStop;
}
