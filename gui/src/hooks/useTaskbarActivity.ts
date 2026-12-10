import { useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";

/**
 * 把 Agent 运行态同步到当前窗口所在平台的任务栏活动动画。
 *
 * - 运行中：Windows 原生不确定进度条（图标底部来回扫），
 *   macOS Dock / Linux Unity 启动器由后端定时推进进度形成扫动；
 * - 运行结束：清除进度条，恢复普通图标。
 *
 * 任务栏动画只是状态提示，调用失败（非 Tauri 环境 / 平台不支持）时静默跳过，
 * 不影响对话主流程。
 */
export function useTaskbarActivity(isRunning: boolean): void {
  useEffect(() => {
    invoke("set_taskbar_activity", { active: isRunning }).catch(() => {});
  }, [isRunning]);
}
