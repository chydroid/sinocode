// 全局快捷键注册表：GUI 中所有可绑定快捷键动作的统一事实源（精简版）。
//
// 设计说明：
// - 每个 action 有唯一 `id`；`default` 是出厂默认组合键（null = 「未设置」——
//   动作仍可通过菜单/命令面板/按钮触发，只是没有默认键位，用户可自行绑定）。
// - 用户自定义组合键持久化在 localStorage `sinocode.guiHotkeys`（action id →
//   组合键字符串；缺省/空串 = 未设置/解除绑定），并经后端 `set_config
//   ("gui_hotkeys", ...)` 落到 config.toml，跨机迁移。
// - `useHotkeys` 分发器（hooks/useHotkeys.ts）按「自定义 > 默认」优先级命中
//   action 并执行；同一组合键被两个 action 认领视为冲突，设置页高亮。
// - 清单原则（参考主流编码助手/IDE 布局并精简）：只列本项目真实存在的动作，
//   没有对应功能的（SSH、Pair device、审查视图、归档、多终端标签等）一律不列。
//   编辑器内置键位（撤销/重做/查找/格式化等）Monaco 已硬接管，不在 GUI
//   全局绑定范围，不列入。

export interface HotkeyAction {
  /** 唯一 id（也是持久化 key） */
  id: string;
  /** 分组 */
  group: "general" | "tools" | "navigation" | "chat" | "terminal";
  /** 动作名（中文展示；英文界面暂用同一中文名，后续可接 i18n） */
  label: string;
  /** 默认组合键；null = 未设置（动作可用，无默认键位，可绑定） */
  default: string | null;
  /** 说明（可选） */
  note?: string;
}

export type HotkeyBindings = Record<string, string>;

export const HOTKEY_ACTIONS: HotkeyAction[] = [
  // ── 通用 ──
  {
    id: "palette.open",
    group: "general",
    label: "打开命令面板",
    default: "Ctrl+Shift+P",
    note: "输入斜杠命令或搜索全部动作",
  },
  { id: "settings.open", group: "general", label: "打开设置", default: "Ctrl+," },
  {
    id: "session.new",
    group: "general",
    label: "新建会话",
    default: "Ctrl+N",
    note: "Mac 上为 Cmd+N",
  },
  {
    id: "focusmode.toggle",
    group: "general",
    label: "切换纯交互模式",
    default: "Ctrl+Shift+M",
    note: "隐藏文件树/编辑器，聊天面板全宽",
  },
  {
    id: "dashboard.toggle",
    group: "general",
    label: "仪表盘",
    default: null,
    note: "项目概览面板",
  },
  // ── 工具面板 ──
  { id: "tool.sessions", group: "tools", label: "会话历史", default: "Ctrl+Shift+E" },
  { id: "tool.plugins", group: "tools", label: "插件管理", default: "Ctrl+Shift+X" },
  { id: "tool.memory", group: "tools", label: "持久化记忆", default: "Ctrl+Shift+Y" },
  { id: "tool.git", group: "tools", label: "Git 面板", default: "Ctrl+Shift+G" },
  { id: "tool.agents", group: "tools", label: "子智能体视图", default: "Ctrl+Shift+A" },
  { id: "tool.taskgraph", group: "tools", label: "任务图", default: "Ctrl+Shift+T" },
  { id: "tool.schedule", group: "tools", label: "定时任务", default: null },
  { id: "tool.diff", group: "tools", label: "Diff 查看器", default: "Ctrl+Shift+K" },
  { id: "tool.toasts", group: "tools", label: "提示记录", default: "Ctrl+Shift+H" },
  // ── 搜索导航 ──
  { id: "search.files", group: "navigation", label: "文件搜索", default: "Ctrl+P" },
  { id: "search.content", group: "navigation", label: "内容搜索", default: "Ctrl+Shift+F" },
  { id: "search.symbols", group: "navigation", label: "工作区符号", default: "Ctrl+Shift+O" },
  { id: "search.replace", group: "navigation", label: "在文件中替换", default: "Ctrl+H" },
  { id: "sidenav.filetree", group: "navigation", label: "文件树", default: "Ctrl+B" },
  // ── 聊天 ──
  {
    id: "chat.toggleProcess",
    group: "chat",
    label: "折叠/展开执行过程",
    default: "Ctrl+.",
    note: "焦点不在输入框时生效，一键切换全部",
  },
  {
    id: "chat.toggleThinking",
    group: "chat",
    label: "折叠/展开思考内容",
    default: "Ctrl+T",
    note: "与 TUI 同源：全局收起/展开思考块（只影响展示，模型照常推理）；收起后亦可单独点击某条思考展开",
  },
  { id: "chat.stop", group: "chat", label: "停止当前任务", default: "Ctrl+Shift+S" },
  {
    id: "chat.compact",
    group: "chat",
    label: "压缩会话",
    default: null,
    note: "等价于在输入框发送 /compact",
  },
  {
    id: "chat.exportSession",
    group: "chat",
    label: "导出会话",
    default: null,
  },
  {
    id: "chat.copySessionId",
    group: "chat",
    label: "复制会话 ID",
    default: null,
  },
  // ── 终端 ──
  {
    id: "terminal.toggle",
    group: "terminal",
    label: "终端",
    default: "Ctrl+`",
    note: "打开/关闭终端（同一快捷键切换）",
  },
  {
    id: "terminal.copy",
    group: "terminal",
    label: "复制选中",
    default: "Ctrl+C",
    note: "终端选中态",
  },
  {
    id: "terminal.paste",
    group: "terminal",
    label: "粘贴",
    default: "Ctrl+V",
  },
  { id: "terminal.clear", group: "terminal", label: "清屏", default: "Ctrl+L" },
];

export const HOTKEY_GROUPS: Array<{ key: HotkeyAction["group"]; label: string }> = [
  { key: "general", label: "通用" },
  { key: "tools", label: "工具面板" },
  { key: "navigation", label: "搜索导航" },
  { key: "chat", label: "聊天" },
  { key: "terminal", label: "终端" },
];

// ── 组合键解析 ──

export interface ParsedChord {
  ctrl: boolean;
  shift: boolean;
  alt: boolean;
  /** 平台修饰键（Mac 上 Cmd，其他 Ctrl） */
  mod: boolean;
  /** 主键（大写或符号原样） */
  key: string;
}

/** 把 "Ctrl+Shift+P" / "Cmd+," / "Ctrl+`" 解析为匹配条件 */
export function parseChord(chord: string): ParsedChord | null {
  const parts = chord
    .split("+")
    .map((s) => s.trim())
    .filter(Boolean);
  if (parts.length < 2) return null; // 至少一个修饰键 + 一个主键
  const mods = parts.slice(0, -1);
  const key = parts[parts.length - 1];
  if (mods.length > 3) return null; // 最多三个修饰键
  const has = (n: string) => mods.some((x) => x.toLowerCase() === n.toLowerCase());
  const mod = has("ctrl") || has("cmd") || has("meta");
  if (!mod) return null; // 纯 Shift/Alt 组合不允许（易误触）
  return {
    ctrl: mod,
    shift: has("shift"),
    alt: has("alt"),
    mod,
    key,
  };
}

/** 键盘事件是否命中该组合键（忽略大小写；符号键用 e.code 兜底） */
export function eventMatchesChord(e: KeyboardEvent, chord: string): boolean {
  const p = parseChord(chord);
  if (!p) return false;
  // 主修饰键（Ctrl/Cmd）必须与组合键声明一致：parseChord 把 ctrl/cmd/meta 统一
  // 折叠成 p.ctrl，Mac 上按 Cmd 时 e.ctrlKey=false、e.metaKey=true，若只比 ctrlKey
  // 则所有 Cmd 组合（含录制得到的 Cmd+ 绑定）永远匹配不上。
  if ((e.ctrlKey || e.metaKey) !== p.ctrl || e.shiftKey !== p.shift || e.altKey !== p.alt) {
    return false;
  }
  if (p.key === " ") {
    if (e.key !== " ") return false;
  } else {
    const k = e.key.toUpperCase();
    if (k !== p.key.toUpperCase()) return false;
  }
  // 符号/数字键在不同键盘布局下 e.key 可能不同，用 code 兜底
  const codeFor = (k: string): string | null => {
    switch (k) {
      case "`":
        return "Backquote";
      case ",":
        return "Comma";
      case ".":
        return "Period";
      case "/":
        return "Slash";
      case ";":
        return "Semicolon";
      case "'":
        return "Quote";
      case "=":
        return "Equal";
      case "-":
        return "Minus";
      case "[":
        return "BracketLeft";
      case "]":
        return "BracketRight";
      case "\\":
        return "Backslash";
      default:
        return null;
    }
  };
  const expectedCode = codeFor(p.key);
  if (expectedCode && e.code !== expectedCode) return false;
  return true;
}

/** 把键盘事件（录制时）转成组合键字符串；无修饰键返回 null（裸键拒绝） */
export function chordFromEvent(e: KeyboardEvent): string | null {
  const key = normalizeChordKey(e.key, e.code);
  if (!key) return null;
  const parts: string[] = [];
  if (e.ctrlKey) parts.push("Ctrl");
  if (e.metaKey) parts.push("Cmd");
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");
  // 至少一个修饰键；Mac 上 Ctrl+Cmd 双修饰保留原样
  if (parts.length === 0) return null;
  return [...parts, key].join("+");
}

function normalizeChordKey(key: string, _code: string): string | null {
  if (key === "Control" || key === "Meta" || key === "Alt" || key === "Shift") return null;
  if (key === "Dead") return null;
  if (key === " ") return " ";
  if (key === "ArrowUp") return "↑";
  if (key === "ArrowDown") return "↓";
  if (key === "ArrowLeft") return "←";
  if (key === "ArrowRight") return "→";
  if (key === "Escape") return "Esc";
  if (key.length === 1) {
    // 字母/数字/符号统一原样（字母转大写便于展示）
    return key.length === 1 && key !== " " ? key.toUpperCase() : key;
  }
  // 其他命名键（F1..F12、Enter、Tab、Backspace 等）原样保留
  return key;
}

/** 显示用：Mac 上 Cmd 替代 Ctrl */
export function displayChord(chord: string, isMac: boolean): string {
  if (!isMac) return chord;
  return chord.replace(/^Ctrl\+/, "Cmd+");
}

// ── 持久化 ──

const STORAGE_KEY = "sinocode.guiHotkeys";

export function loadHotkeys(): HotkeyBindings {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const obj = JSON.parse(raw);
    if (obj && typeof obj === "object" && !Array.isArray(obj)) {
      const out: HotkeyBindings = {};
      for (const [k, v] of Object.entries(obj)) {
        if (typeof v === "string" && v !== "") out[k] = v;
      }
      return out;
    }
    return {};
  } catch {
    return {};
  }
}

export function saveHotkeys(bindings: HotkeyBindings): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(bindings));
  } catch {
    // 存储不可用时静默失败（仅内存态生效）
  }
}

/** 该 action 生效的组合键：自定义 > 默认 > null（未设置） */
export function effectiveChord(action: HotkeyAction, bindings: HotkeyBindings): string | null {
  const custom = bindings[action.id];
  if (custom) return custom;
  return action.default;
}

/** 检测冲突：两个 action 的生效组合键相同（均非 null） */
export function findConflicts(bindings: HotkeyBindings): Map<string, string[]> {
  const byChord = new Map<string, string[]>();
  for (const a of HOTKEY_ACTIONS) {
    const chord = effectiveChord(a, bindings);
    if (!chord) continue;
    const arr = byChord.get(chord) ?? [];
    arr.push(a.id);
    byChord.set(chord, arr);
  }
  const conflicts = new Map<string, string[]>();
  for (const [chord, ids] of byChord) {
    if (ids.length > 1) conflicts.set(chord, ids);
  }
  return conflicts;
}
