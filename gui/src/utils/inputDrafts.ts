// =============================================================================
// SinoCode GUI - 输入草稿持久化
// =============================================================================
//
// 场景（用户反馈）：任务还没执行（只是打在输入框里没发出去）时，因为更新重启
// 或关闭再打开，输入内容消失了。
//
// 根因：旧实现只在**组件卸载**时（`useEffect` 的 cleanup）把 `inputDraftsRef`
// 写进 localStorage。而应用被关闭/更新重启/WebView 崩溃时不会走 React 卸载，
// 于是「刚敲完还没发」的那份草稿一次都没落盘。实测复现：输入后 reload，
// localStorage 里的 `sinocode:input-drafts` 仍是 `{"default":""}`。
//
// 现在的口径：
//   - 输入每次变化都更新内存 Map，并**防抖**落盘（避免大段粘贴逐字写同步存储）；
//   - `pagehide` / `visibilitychange`(hidden) / `blur` 时强制 flush —— 这三条是
//     窗口关闭与切后台前浏览器唯一保证会调用的钩子，覆盖「关闭再打开」；
//   - 仍在卸载时 flush 一次（切到仪表盘等面板卸载场景保持旧行为）。
//
// 为什么不用后端文件：草稿是纯前端瞬时状态，本地存储的读写成本与延迟都更低，
// 且每个 WebView 进程天然独立；TUI 侧另有一份文件实现（见 tui 的 input draft）。

export const INPUT_DRAFTS_KEY = "sinocode:input-drafts";

/// 防抖间隔：键盘连续输入时合并写入；粘贴大段文本不至于每个字符都写一次同步存储
const DRAFT_FLUSH_DELAY_MS = 300;

/// 安全读取草稿表；损坏/缺失一律退化为空表（草稿不是关键数据，绝不因此报错）
export function readInputDrafts(): Map<string, string> {
  try {
    const raw = localStorage.getItem(INPUT_DRAFTS_KEY);
    if (!raw) return new Map();
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const map = new Map<string, string>();
    for (const [key, value] of Object.entries(parsed)) {
      if (typeof value === "string" && value.length > 0) map.set(key, value);
    }
    return map;
  } catch (e) {
    console.warn("恢复输入草稿失败:", e);
    return new Map();
  }
}

/// 把草稿表整体写回存储（失败静默：草稿不能影响输入本身）
export function writeInputDrafts(drafts: Map<string, string>): void {
  try {
    const obj: Record<string, string> = {};
    for (const [key, value] of drafts) {
      if (value.length > 0) obj[key] = value;
    }
    localStorage.setItem(INPUT_DRAFTS_KEY, JSON.stringify(obj));
  } catch (e) {
    console.warn("保存输入草稿失败:", e);
  }
}

// ── 待落盘的草稿（模块级，供防抖与退出前 flush 共用）──
let pending: Map<string, string> | null = null;
let timer: ReturnType<typeof setTimeout> | null = null;
let hooksRegistered = false;

function flushNow(): void {
  if (timer !== null) {
    clearTimeout(timer);
    timer = null;
  }
  if (pending) {
    writeInputDrafts(pending);
    pending = null;
  }
}

/// 注册「关闭/切后台前强制落盘」钩子（只注册一次，幂等）
function registerExitHooks(): void {
  if (hooksRegistered || typeof window === "undefined") return;
  hooksRegistered = true;
  window.addEventListener("pagehide", flushNow);
  window.addEventListener("blur", flushNow);
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden") flushNow();
  });
}

/// 记录某会话的当前输入并（防抖）落盘
///
/// 传空字符串等价于「清空该会话草稿」：发送成功、清空输入框后不应残留旧文本，
/// 否则重启后会恢复一条早已发出去的指令。
export function saveInputDraft(drafts: Map<string, string>, sessionId: string, text: string): void {
  registerExitHooks();
  if (text.length > 0) drafts.set(sessionId, text);
  else drafts.delete(sessionId);

  pending = new Map(drafts);
  if (timer !== null) clearTimeout(timer);
  timer = setTimeout(() => {
    timer = null;
    if (pending) {
      writeInputDrafts(pending);
      pending = null;
    }
  }, DRAFT_FLUSH_DELAY_MS);
}

/// 立即落盘（退出/隐藏前调用；测试也用它避免等防抖）
export function flushInputDrafts(): void {
  flushNow();
}

/// 重置模块级状态（仅测试：防抖定时器与钩子标记不能跨用例泄漏）
export function resetInputDraftsForTest(): void {
  flushNow();
  hooksRegistered = false;
  pending = null;
}
