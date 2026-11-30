// =============================================================================
// 任务栏窗口名 = 当前会话名（前端侧判定）
// =============================================================================
//
// 需求（2026-11-30，Windows 11 实测反馈，其它平台同口径）：
// - 任务栏窗口名显示当前会话的名字，切换会话时跟着变；
// - 新会话还没有名字时**保持原来的窗口名**；
// - 原来也没有名字（启动基线）时默认「新会话」。
//
// 权威写入点在后端（gui/src-tauri/src/window_title.rs + AppState::
// sync_session_window_title）：send_message 首名产生、resume/switch 切换、
// /name 改名都会同步 OS 窗口标题。前端这份判定用于兜底覆盖两条后端拿不到
// 名字的路径：启动恢复的 loadedSession（skipResume，不走 resume_session）
// 与本地新建标签的占位名——占位名不是「会话的名字」，不得写进任务栏。

/// 前端占位标签名：这些不是用户/存储意义上的会话名，同步窗口标题时须忽略。
/// 与 i18n 的 chat.new_session / chat.restored_session / chat.empty_session
/// 文案保持一致（zh-CN 与 en 两套都要拦）。
const PLACEHOLDER_TITLES = new Set([
  "新对话",
  "新会话",
  "恢复会话",
  "New Chat",
  "New Session",
  "Restored Session",
]);

/// 原来也没有名字时的默认窗口名（用户指定，与后端 DEFAULT_WINDOW_TITLE 一致）
export const DEFAULT_WINDOW_SESSION_TITLE = "新会话";

/// 计算应写入窗口标题的会话名。
///
/// 返回 `null` 表示**保持现有窗口标题不变**（新会话还没名字 / 只有占位名）。
export function resolveWindowSessionTitle(
  sessionTitle: string | null | undefined,
): string | null {
  const name = (sessionTitle ?? "").trim();
  if (!name || PLACEHOLDER_TITLES.has(name)) return null;
  return name;
}