// 全局快捷键分发器：把 utils/hotkeys.ts 注册表变成「按键 → action」执行。
//
// 用法：在 App 顶层（或 Layout）调用一次 useHotkeys(handlers)。
// - 按键命中某 action 的生效组合键（自定义 > 默认）时，调用对应 handler。
// - 内置默认 handler 已覆盖大部分动作（经 window 事件分发，与现有
//   硬编码监听等价但可被自定义键位驱动）；自定义 handler 优先。
// - 与现有硬编码监听的关系：本 hook 是**增量**接管，未接管的动作仍走
//   原监听（避免一次动 6 个文件引入回归）；逐步迁移后删除原监听。
// - 命中判定用 eventMatchesChord（含 code 兜底），录制裸键被 chordFromEvent 拒绝。

import { useEffect, useRef } from "react";
import {
  HOTKEY_ACTIONS,
  eventMatchesChord,
  effectiveChord,
  loadHotkeys,
  saveHotkeys,
  type HotkeyBindings,
} from "../utils/hotkeys";

export type HotkeyHandler = (e: KeyboardEvent) => void;

export interface UseHotkeysOptions {
  /** 当前生效的组合键绑定（含默认）；缺省从 localStorage 加载 */
  bindings?: HotkeyBindings;
  /** 额外 handler（优先于内置默认动作） */
  handlers?: Record<string, HotkeyHandler>;
  /** 是否启用内置默认动作（文件搜索/面板开关等），默认 true */
  withDefaults?: boolean;
  /** 按键命中 action 时回调（可用于 toast 提示），默认 noop */
  onAction?: (actionId: string, e: KeyboardEvent) => void;
}

/**
 * 在 window 上挂 keydown 监听，把按键分发到 action handler。
 * 返回「重新加载绑定」用的 reload 函数（设置页改键后调用立即生效）。
 */
export function useHotkeys(opts: UseHotkeysOptions = {}): () => void {
  const { handlers = {}, withDefaults = true, onAction = () => {} } = opts;
  const bindingsRef = useRef<HotkeyBindings>(opts.bindings ?? loadHotkeys());
  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;

  // 旧配置迁移：本次改动之前保存过 gui_hotkeys 的用户，若里面仍带着旧的出厂
  // 默认 search.symbols=Ctrl+T，它会覆盖新的默认 Ctrl+Shift+O，且按注册表顺序
  // 排在 chat.toggleThinking 之前抢走 Ctrl+T（升级后按 Ctrl+T 打开的是符号搜索
  // 而不是折叠思考）。仅在值仍是旧默认 Ctrl+T 时移除该条（用户自行改过的值
  // 不动）。注意不能用自己派发的 sinocode:hotkeys-changed 通知本 hook：
  // 本 hook 关闭 withDefaults 时也会在 Layout 挂载，需同步写 ref。
  useEffect(() => {
    const raw = loadHotkeys();
    if (raw["search.symbols"] === "Ctrl+T") {
      const migrated = { ...raw };
      delete migrated["search.symbols"];
      saveHotkeys(migrated);
      if (!opts.bindings) bindingsRef.current = migrated;
      window.dispatchEvent(new CustomEvent("sinocode:hotkeys-changed"));
    }
    // 只在挂载时迁移一次；opts.bindings 显式传入时由调用方自行管理。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const reload = () => {
    bindingsRef.current = opts.bindings ?? loadHotkeys();
  };

  // 设置页改键后通过事件通知这里立即生效（不重新挂载组件）
  useEffect(() => {
    const listener = () => {
      bindingsRef.current = loadHotkeys();
    };
    window.addEventListener("sinocode:hotkeys-changed", listener);
    return () => window.removeEventListener("sinocode:hotkeys-changed", listener);
  }, []);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      // 在输入框/文本域内不触发（避免打字误触；命令面板/设置录制态由面板自行处理）
      const target = e.target as HTMLElement | null;
      const typing =
        !!target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable);
      if (typing && !e.ctrlKey && !e.metaKey && !e.altKey) return;

      const bindings = bindingsRef.current;
      // 按注册表顺序匹配（靠前的 action 优先），命中即停
      for (const action of HOTKEY_ACTIONS) {
        const chord = effectiveChord(action, bindings);
        if (!chord || !eventMatchesChord(e, chord)) continue;
        const handler = handlersRef.current[action.id];
        // 自定义改绑（生效组合键与出厂默认不同）必须由本 hook 接管：默认键位由
        // Layout 的硬编码监听处理，改绑后没有硬编码兜底，若不在此派发默认动作，
        // 用户自定义快捷键将完全失效。
        const custom = bindings[action.id];
        const isCustom = !!custom && custom !== action.default;
        // 无 handler、非自定义改绑、且未启用默认动作时，本 hook 不拦截该按键：
        // 否则 terminal.copy/paste/clear（Ctrl+C/V/L）会被静默 preventDefault，
        // 吞掉浏览器原生的复制/粘贴/清屏。
        if (!handler && !isCustom && !withDefaults) continue;
        e.preventDefault();
        onAction(action.id, e);
        if (handler) {
          handler(e);
          return;
        }
        runDefaultAction(action.id);
        return;
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [onAction, withDefaults]);

  return reload;
}

/** 内置默认动作：经 window CustomEvent 分发，与现有组件监听点解耦 */
function runDefaultAction(id: string): void {
  switch (id) {
    case "palette.open":
      window.dispatchEvent(new CustomEvent("sinocode:open-palette"));
      break;
    case "settings.open":
      window.dispatchEvent(new CustomEvent("sinocode:open-settings"));
      break;
    case "session.new":
      window.dispatchEvent(new CustomEvent("sinocode:new-session"));
      break;
    case "focusmode.toggle":
      window.dispatchEvent(new CustomEvent("sinocode:toggle-focus-mode"));
      break;
    case "dashboard.toggle":
      window.dispatchEvent(new CustomEvent("sinocode:toggle-dashboard"));
      break;
    case "tool.sessions":
    case "tool.plugins":
    case "tool.memory":
    case "tool.git":
    case "tool.agents":
    case "tool.taskgraph":
    case "tool.schedule":
    case "tool.toasts": {
      const map: Record<string, { path: string; name: string; component: string }> = {
        "tool.sessions": { path: "__tool__sessionHistory", name: "会话历史", component: "SessionHistory" },
        "tool.plugins": { path: "__tool__pluginManager", name: "插件管理", component: "PluginManager" },
        "tool.memory": { path: "__tool__memoryPanel", name: "持久化记忆", component: "MemoryPanel" },
        "tool.git": { path: "__tool__gitPanel", name: "Git 面板", component: "GitPanel" },
        "tool.agents": { path: "__tool__agentView", name: "子智能体视图", component: "AgentViewPanel" },
        "tool.taskgraph": { path: "__tool__taskGraph", name: "任务图", component: "TaskGraphPanel" },
        "tool.schedule": { path: "__tool__schedule", name: "定时任务", component: "SchedulePanel" },
        "tool.toasts": { path: "__tool__toastHistory", name: "提示记录", component: "ToastHistory" },
      };
      const detail = map[id];
      if (detail) window.dispatchEvent(new CustomEvent("open-tool-tab", { detail }));
      break;
    }
    case "tool.diff":
      window.dispatchEvent(new CustomEvent("sinocode:toggle-diff-viewer"));
      break;
    case "search.files":
      window.dispatchEvent(new CustomEvent("sinocode:search", { detail: { mode: "files" } }));
      break;
    case "search.content":
      window.dispatchEvent(new CustomEvent("sinocode:search", { detail: { mode: "content" } }));
      break;
    case "search.symbols":
      window.dispatchEvent(new CustomEvent("sinocode:symbol-search"));
      break;
    case "chat.toggleThinking":
      window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking"));
      break;
    case "search.replace":
      window.dispatchEvent(new CustomEvent("sinocode:search", { detail: { mode: "replace" } }));
      break;
    case "sidenav.filetree":
      window.dispatchEvent(new CustomEvent("sinocode:toggle-filetree"));
      break;
    case "terminal.toggle":
      window.dispatchEvent(new CustomEvent("sinocode:toggle-terminal"));
      break;
    case "chat.toggleProcess":
      window.dispatchEvent(new CustomEvent("sinocode:toggle-all-processes"));
      break;
    case "chat.stop":
      window.dispatchEvent(new CustomEvent("sinocode:stop-inference"));
      break;
    case "chat.compact":
      window.dispatchEvent(new CustomEvent("sinocode:compact-session"));
      break;
    default:
      // 未实现的 action：静默忽略（设置页可绑定但无内置行为，handler 可接管）
      break;
  }
}

/** 设置页改键后调用：写 localStorage + 通知分发器立即生效 */
export function commitHotkeyBindings(bindings: HotkeyBindings): void {
  saveHotkeys(bindings);
  window.dispatchEvent(new CustomEvent("sinocode:hotkeys-changed"));
}


