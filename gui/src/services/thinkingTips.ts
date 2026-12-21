// 等待提示（「思考中...」右侧每 4.5 秒轮换一条的提示语）的数据与设置。
//
// 设计要点：
// - 内置约 100 条短提示（10–25 字），覆盖提示词技巧 / 快捷键 / 使用技巧；
// - 用户在「设置 → 外观」可关闭、可自定义内容（考研词汇、名言等），
//   模式分「内置 / 我的内容 / 内置+我的」；
// - 轮播用洗牌袋（shuffle bag）：一轮内不重复，跨轮避免与上一条相同；
// - 设置落在 localStorage（纯展示偏好，与 autoFormat / layoutPrefs 同口径），
//   保存时派发事件，已挂载的提示组件即时生效。

export type ThinkingTipMode = "builtin" | "custom" | "mixed";
export type ThinkingTipOrder = "shuffle" | "sequential";
export type ThinkingTipFontStyle = "italic" | "normal";

export interface ThinkingTipsSettings {
  /** 是否在「思考中...」右侧显示轮换提示 */
  enabled: boolean;
  /** 提示来源：内置 / 自定义 / 混合 */
  mode: ThinkingTipMode;
  /** 自定义内容，每行一条 */
  customText: string;
  /** 轮换顺序：随机洗牌 / 顺序显示 */
  order: ThinkingTipOrder;
  /** 字体样式：斜体（默认）/ 常规 */
  fontStyle: ThinkingTipFontStyle;
  /** 字号（px），限制在 8–24，默认 14 */
  fontSize: number;
  /** 字体族（CSS font-family）；空 = 跟随界面字体 */
  fontFamily: string;
  /** 自定义颜色（#rrggbb）；留空 = 跟随主题默认（深色/高对比淡黄、浅色琥珀） */
  color: string;
}

/** 轮换周期：每 3.5 秒换一条 */
export const THINKING_TIP_INTERVAL_MS = 3500;
export const THINKING_TIP_FONT_SIZE_MIN = 8;
export const THINKING_TIP_FONT_SIZE_MAX = 24;
export const THINKING_TIP_FONT_SIZE_DEFAULT = 14;
/** 字体族输入长度上限：避免把超长字符串写进内联样式 */
const MAX_FONT_FAMILY_CHARS = 120;
export const THINKING_TIPS_STORAGE_KEY = "sinocode:thinkingTips";
/** 设置变更事件：同一窗口内即时生效（跨窗口另由 storage 事件兜底） */
export const THINKING_TIPS_CHANGED_EVENT = "sinocode:thinking-tips-changed";
/** 自定义条数上限，防止把 localStorage 写爆 */
export const MAX_CUSTOM_TIP_LINES = 200;
/** 单条自定义内容长度上限；超出部分截断，避免撑破等待区布局 */
export const MAX_CUSTOM_TIP_CHARS = 60;

export const DEFAULT_THINKING_TIPS_SETTINGS: ThinkingTipsSettings = {
  enabled: true,
  mode: "builtin",
  customText: "",
  order: "shuffle",
  fontStyle: "italic",
  fontSize: THINKING_TIP_FONT_SIZE_DEFAULT,
  fontFamily: "",
  color: "",
};

/// 内置提示：10–30 字为宜（过短没信息量，过长在等待区会换行；自定义单条上限 60 字）。
export const BUILTIN_THINKING_TIPS: readonly string[] = [
  // 提示词技巧
  "先讲清目标、范围与验收标准，再让 AI 动手。",
  "把大任务拆成小步骤，逐步确认比一口气更稳。",
  "给一个输入输出示例，比十句抽象描述更有效。",
  "要求先给方案再执行，能省下大量返工。",
  "明确说“不要改其他文件”，减少无关改动。",
  "贴上报错原文与堆栈，比描述“报错了”有用。",
  "指定语言与版本，别让 AI 猜环境。",
  "让 AI 先复述需求，确认理解一致再开工。",
  "一次只改一件事，出问题更容易定位。",
  "要求给出验证命令，改完就能自证没坏。",
  "用“必须/不要”写硬约束，比“尽量”更可靠。",
  "让 AI 解释关键取舍，避免留下看不懂的代码。",
  "提供项目背景与约束，回答会更贴合实际。",
  "把“更好”换成可度量的标准，比如快 20%。",
  "要求先列风险点，再决定要不要这么做。",
  "让 AI 标注不确定的地方，别把猜测当事实。",
  "需要审查时，让它只找问题、先别改代码。",
  "复杂重构先要计划，确认后再逐文件落地。",
  "把常用指令存成模板，下次直接套用。",
  "要求输出 diff 而不是整文件，审阅更省力。",
  "先让它读相关文件，再回答问题会更准。",
  "限定字数与格式，输出就不会又长又散。",
  "要求给出测试用例，边界条件不易漏。",
  "让它用表格对比方案，决策更快。",
  "明确“保留现有行为”，避免顺手重构。",
  "任务结束后要求总结改动与遗留问题。",
  "让它先问清缺失信息，别急着猜。",
  "长任务要求分段汇报，进度始终可见。",
  "要求引用文件与行号，结论方便核对。",
  "把验收条件写成清单，逐条打勾更安心。",
  "遇到幻觉时，让它给出依据或来源。",
  "让它解释为什么这样改，而不只是改了什么。",
  "先约定命名与目录，生成代码更统一。",
  "要求兼容旧数据，升级才不会翻车。",
  "让它扮演挑剔的评审，能提前发现漏洞。",
  "写清“禁止联网/安装”，边界更稳。",
  "多轮对话跑偏时，重述一次目标最有效。",
  "复杂问题先要最小可行方案，再谈优化。",
  "要求列出改动文件清单，提交时更好核对。",
  "让 AI 先写失败用例，再实现修复。",

  // 快捷键
  "Ctrl+Shift+P 打开命令面板",
  "Ctrl+, 直接打开设置",
  "Ctrl+N 新建会话",
  "Ctrl+P 按文件名快速跳转",
  "Ctrl+Shift+F 全局搜索内容",
  "Ctrl+T 折叠/展开思考内容",
  "Ctrl+H 在文件中替换",
  "Ctrl+B 收起或展开文件树",
  "Ctrl+` 开关底部终端",
  "Ctrl+. 折叠全部执行过程",
  "Ctrl+Shift+S 停止当前任务",
  "Ctrl+K 编辑器内联编辑",
  "Ctrl+S 保存并自动格式化",
  "Ctrl+= 放大编辑器字号",
  "Ctrl+- 缩小编辑器字号",
  "Ctrl+0 重置编辑器字号",
  "Ctrl+Shift+M 进入专注模式",
  "Ctrl+Shift+E 打开会话历史",
  "Ctrl+Shift+G 打开 Git 面板",
  "Ctrl+Shift+Y 打开记忆面板",
  "Ctrl+Shift+A 查看 Agent 视图",
  "Ctrl+Shift+T 打开任务图",
  "Ctrl+Shift+K 切换 Diff 视图",
  "Ctrl+Shift+H 查看通知历史",
  "Ctrl+Shift+X 打开插件管理器",
  "Ctrl+Shift+D 开关仪表盘",
  "Ctrl+Enter 也可发送消息",
  "Shift+Enter 换行不发送",

  // 本项目使用技巧
  "图片可直接 Ctrl+V 粘贴提问",
  "用户消息左侧按钮可回退本轮",
  "文件变更卡片可一键接受或还原",
  "每条用户消息都能复制链接",
  "会话可导出为 HTML 或 Markdown",
  "思考提示每 3.5 秒换一条",
  "外观设置可关闭或自定义提示",
  "这里的提示内容可改成你想展示的内容，如考研词汇或名言",
  "把项目约束写进 AGENTS.md",
  "上下文吃紧时先压缩再继续",
  "给会话起个清晰标题更好找",
  "执行过程折叠后仍可展开查看",
  "停止任务不会丢上下文可继续",
  "批量操作前先提交一次更安全",
  "提问时写清复现步骤更有效",
  "让 AI 用注释解释复杂逻辑",
  "界面问题最好截图说明",
  "右上角任务条显示整体进度",
  "代码审查小结默认展开",
  "历史轮次文件变更只读留痕",
  "新会话不污染旧上下文",
  "长日志放进文件再让 AI 读",
  "精确改动请给出路径与行号",
  "不确定需求时先要三套方案",
  "让 AI 先跑现有测试再改动",
  "小步提交、小步验证最稳",
  "反复失败时换个描述再试",
  "让 AI 复述结论可发现偏差",
  "收尾时要求自检能少踩坑",
  "环境与版本要先写清楚",
  "给示例文件路径比描述更直观",
  "让 AI 列出待确认问题再决策",
];

const VALID_MODES: readonly ThinkingTipMode[] = ["builtin", "custom", "mixed"];
const VALID_ORDERS: readonly ThinkingTipOrder[] = ["shuffle", "sequential"];
const VALID_FONT_STYLES: readonly ThinkingTipFontStyle[] = ["italic", "normal"];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/// 把用户输入按行拆成提示条目：去空白、去空行、去重（保持首次出现顺序）、
/// 单条截断到上限、总条数截断到上限。
export function parseCustomTips(text: string): string[] {
  if (typeof text !== "string" || text.length === 0) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of text.split(/\r?\n/)) {
    let line = raw.trim();
    if (!line) continue;
    if (line.length > MAX_CUSTOM_TIP_CHARS) {
      line = `${line.slice(0, MAX_CUSTOM_TIP_CHARS)}…`;
    }
    if (seen.has(line)) continue;
    seen.add(line);
    out.push(line);
    if (out.length >= MAX_CUSTOM_TIP_LINES) break;
  }
  return out;
}

/// 宽容归一化：损坏的 JSON / 非布尔开关 / 未知模式一律回落到默认值。
export function normalizeThinkingTipsSettings(raw: unknown): ThinkingTipsSettings {
  if (!isRecord(raw)) return { ...DEFAULT_THINKING_TIPS_SETTINGS };
  const enabled = typeof raw.enabled === "boolean" ? raw.enabled : DEFAULT_THINKING_TIPS_SETTINGS.enabled;
  const mode =
    typeof raw.mode === "string" && (VALID_MODES as readonly string[]).includes(raw.mode)
      ? (raw.mode as ThinkingTipMode)
      : DEFAULT_THINKING_TIPS_SETTINGS.mode;
  const customText = typeof raw.customText === "string" ? raw.customText : "";
  const order =
    typeof raw.order === "string" && (VALID_ORDERS as readonly string[]).includes(raw.order)
      ? (raw.order as ThinkingTipOrder)
      : DEFAULT_THINKING_TIPS_SETTINGS.order;
  const fontStyle =
    typeof raw.fontStyle === "string" && (VALID_FONT_STYLES as readonly string[]).includes(raw.fontStyle)
      ? (raw.fontStyle as ThinkingTipFontStyle)
      : DEFAULT_THINKING_TIPS_SETTINGS.fontStyle;
  const rawFontSize = typeof raw.fontSize === "number" ? raw.fontSize : NaN;
  const fontSize = Number.isFinite(rawFontSize)
    ? Math.min(
        THINKING_TIP_FONT_SIZE_MAX,
        Math.max(THINKING_TIP_FONT_SIZE_MIN, Math.round(rawFontSize)),
      )
    : THINKING_TIP_FONT_SIZE_DEFAULT;
  // 字体族只作为单条 CSS 值使用；去掉控制字符并限长，避免把超长/畸形字符串写进样式
  const fontFamily =
    typeof raw.fontFamily === "string"
      ? raw.fontFamily.replace(/[\u0000-\u001f]/g, "").trim().slice(0, MAX_FONT_FAMILY_CHARS)
      : "";
  // 颜色只接受 #rrggbb：既避免把任意字符串写进内联样式，也符合取色器输出
  const color = typeof raw.color === "string" && /^#[0-9a-fA-F]{6}$/.test(raw.color.trim()) ? raw.color.trim() : "";
  return { enabled, mode, customText, order, fontStyle, fontSize, fontFamily, color };
}

export function loadThinkingTipsSettings(): ThinkingTipsSettings {
  try {
    const raw = localStorage.getItem(THINKING_TIPS_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_THINKING_TIPS_SETTINGS };
    return normalizeThinkingTipsSettings(JSON.parse(raw));
  } catch {
    // localStorage 不可用（隐私模式）或内容损坏：按默认值降级，不影响聊天
    return { ...DEFAULT_THINKING_TIPS_SETTINGS };
  }
}

export function saveThinkingTipsSettings(settings: ThinkingTipsSettings): ThinkingTipsSettings {
  const next = normalizeThinkingTipsSettings(settings);
  try {
    localStorage.setItem(THINKING_TIPS_STORAGE_KEY, JSON.stringify(next));
  } catch {
    // 写失败不影响当前会话内的效果
  }
  try {
    window.dispatchEvent(new CustomEvent(THINKING_TIPS_CHANGED_EVENT, { detail: next }));
  } catch {
    // 无 window 环境（极端测试场景）忽略
  }
  return next;
}

/// 订阅设置变更：同窗口自定义事件 + 跨窗口 storage 事件。
export function subscribeThinkingTipsSettings(
  onChange: (settings: ThinkingTipsSettings) => void,
): () => void {
  const onLocal = (e: Event) => {
    const detail = (e as CustomEvent).detail;
    onChange(detail ? normalizeThinkingTipsSettings(detail) : loadThinkingTipsSettings());
  };
  const onStorage = (e: StorageEvent) => {
    if (e.key !== null && e.key !== THINKING_TIPS_STORAGE_KEY) return;
    onChange(loadThinkingTipsSettings());
  };
  window.addEventListener(THINKING_TIPS_CHANGED_EVENT, onLocal);
  window.addEventListener("storage", onStorage);
  return () => {
    window.removeEventListener(THINKING_TIPS_CHANGED_EVENT, onLocal);
    window.removeEventListener("storage", onStorage);
  };
}

/// 按模式组出候选池。自定义为空时回落到内置，避免模式切换后一片空白。
export function buildThinkingTipPool(settings: ThinkingTipsSettings): string[] {
  const custom = parseCustomTips(settings.customText);
  if (settings.mode === "custom") {
    return custom.length > 0 ? custom : [...BUILTIN_THINKING_TIPS];
  }
  if (settings.mode === "mixed") {
    return custom.length > 0 ? [...BUILTIN_THINKING_TIPS, ...custom] : [...BUILTIN_THINKING_TIPS];
  }
  return [...BUILTIN_THINKING_TIPS];
}

/// 洗牌袋取词：一轮内遍历全部条目后才重新洗牌；跨轮避免与上一条重复。
export function createTipPicker(
  pool: readonly string[],
  random: () => number = Math.random,
  order: ThinkingTipOrder = "shuffle",
): () => string | null {
  const items = pool.filter((s) => typeof s === "string" && s.length > 0);
  if (items.length === 0) return () => null;
  if (order === "sequential") {
    // 顺序显示：从第一条开始，循环到末尾后回到开头
    let cursor = 0;
    return () => {
      const next = items[cursor % items.length] ?? null;
      cursor = (cursor + 1) % items.length;
      return next;
    };
  }
  let bag: string[] = [];
  let last: string | null = null;
  return () => {
    if (bag.length === 0) {
      bag = [...items];
      for (let i = bag.length - 1; i > 0; i -= 1) {
        const j = Math.floor(random() * (i + 1));
        [bag[i], bag[j]] = [bag[j], bag[i]];
      }
      if (bag.length > 1 && bag[bag.length - 1] === last) {
        [bag[bag.length - 1], bag[0]] = [bag[0], bag[bag.length - 1]];
      }
    }
    const next = bag.pop() ?? null;
    last = next;
    return next;
  };
}

/// 预览用：从当前设置的候选池随机取一条。
export function pickPreviewTip(settings: ThinkingTipsSettings, random: () => number = Math.random): string | null {
  const pool = buildThinkingTipPool(settings);
  if (pool.length === 0) return null;
  const idx = Math.min(pool.length - 1, Math.floor(random() * pool.length));
  return pool[idx] ?? null;
}

// ── 轮播状态（模块级 store）────────────────────────────────────────────────
//
// 为什么不做在组件 useState 里：等待区由 Virtuoso 的 components.Footer 渲染，
// 每次 ChatPanel 重渲染都会传入新的内联函数（组件类型变化）→ Footer 被重挂，
// 组件内计时器随之重置，提示可能长期停在第一条。把计时器放在模块级 store，
// 组件只订阅快照，重挂不打断轮播；最后一个订阅者卸载时才停表省电。

type TipListener = () => void;

let tipSnapshot: string | null = null;
let rotationSignature: string | null = null;
let rotationPicker: (() => string | null) | null = null;
let rotationTimer: ReturnType<typeof setInterval> | null = null;
const tipListeners = new Set<TipListener>();

function notifyTipListeners() {
  for (const listener of tipListeners) listener();
}

function stopRotationTimer() {
  if (rotationTimer !== null) {
    clearInterval(rotationTimer);
    rotationTimer = null;
  }
}

function startRotationTimer() {
  if (rotationTimer !== null || !rotationPicker) return;
  rotationTimer = setInterval(() => {
    if (!rotationPicker) return;
    tipSnapshot = rotationPicker();
    notifyTipListeners();
  }, THINKING_TIP_INTERVAL_MS);
}

/// 应用最新设置：候选池没变就只补订阅，不打断当前节奏。
export function applyThinkingTipsSettings(settings: ThinkingTipsSettings): void {
  const normalized = normalizeThinkingTipsSettings(settings);
  const pool = normalized.enabled ? buildThinkingTipPool(normalized) : [];
  const signature = normalized.enabled
    ? `${normalized.mode}\u0000${normalized.order}\u0000${pool.join("\u0001")}`
    : "";
  if (signature === rotationSignature) {
    // 已启用但计时器因最后一个订阅者离开而停掉，重新挂载时补上
    if (normalized.enabled && tipListeners.size > 0) startRotationTimer();
    return;
  }
  const wasEnabled = rotationSignature !== "" && rotationSignature !== null;
  rotationSignature = signature;
  stopRotationTimer();
  if (!normalized.enabled || pool.length === 0) {
    rotationPicker = null;
    if (tipSnapshot !== null) {
      tipSnapshot = null;
      notifyTipListeners();
    }
    return;
  }
  rotationPicker = createTipPicker(pool, Math.random, normalized.order);
  tipSnapshot = rotationPicker();
  // 设置变化时立即开始新一轮（即便当前没有订阅者，首次订阅会重新挂表）
  if (wasEnabled || tipListeners.size > 0) startRotationTimer();
  notifyTipListeners();
}

export function getThinkingTipSnapshot(): string | null {
  return tipSnapshot;
}

export function subscribeThinkingTipRotation(listener: TipListener): () => void {
  tipListeners.add(listener);
  if (tipListeners.size === 1) startRotationTimer();
  return () => {
    tipListeners.delete(listener);
    if (tipListeners.size === 0) stopRotationTimer();
  };
}

/// 仅测试用：清空轮播状态与计时器。
export function __resetThinkingTipRotationForTest(): void {
  stopRotationTimer();
  tipSnapshot = null;
  rotationSignature = null;
  rotationPicker = null;
  tipListeners.clear();
}
