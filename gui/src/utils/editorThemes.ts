/**
 * 编辑器独立主题。
 *
 * 与应用主题（dark / light / high-contrast，决定整个 UI 的 CSS 变量）解耦：
 * 默认 `follow` 跟随应用主题（沿用 `vs-dark-black` / `vs`）；用户也可以固定选
 * 一款内置主题，或使用 `custom` 主题——以任意内置主题为基底，只覆盖自己想改的颜色。
 *
 * 选择存在 localStorage，由 useEditorTheme 的模块级 store 广播给所有订阅者，
 * 因此设置页切换后编辑器无需刷新即可生效。
 */
import type { Monaco } from "@monaco-editor/react";
import type { editor } from "monaco-editor";
import type { Theme } from "../contexts/ThemeContext";

export const EDITOR_THEME_IDS = [
  "follow",
  "one-dark",
  "github-dark",
  "dracula",
  "monokai",
  "night-owl",
  "tokyo-night",
  "solarized-light",
  "github-light",
  "quiet-light",
  "custom",
] as const;
export type EditorThemeId = (typeof EDITOR_THEME_IDS)[number];

/** 可作为自定义主题基底的内置主题（不含 follow / custom）。 */
export const CUSTOM_THEME_BASE_IDS = [
  "one-dark",
  "github-dark",
  "dracula",
  "monokai",
  "night-owl",
  "tokyo-night",
  "solarized-light",
  "github-light",
  "quiet-light",
] as const;
export type CustomThemeBaseId = (typeof CUSTOM_THEME_BASE_IDS)[number];

/** 判断某个编辑器主题 id 是否可作为自定义主题基底（排除 follow / custom）。 */
export function isCustomThemeBaseId(id: string): id is CustomThemeBaseId {
  return (CUSTOM_THEME_BASE_IDS as readonly string[]).includes(id);
}

/** 内置主题对应的 Monaco 主题名（须先经 registerEditorThemes 注册）。 */
export const EDITOR_THEME_MONACO_NAMES: Record<
  Exclude<EditorThemeId, "follow" | "custom">,
  string
> = {
  "one-dark": "sinocode-one-dark",
  "github-dark": "sinocode-github-dark",
  dracula: "sinocode-dracula",
  monokai: "sinocode-monokai",
  "night-owl": "sinocode-night-owl",
  "tokyo-night": "sinocode-tokyo-night",
  "solarized-light": "sinocode-solarized-light",
  "github-light": "sinocode-github-light",
  "quiet-light": "sinocode-quiet-light",
};

export const CUSTOM_THEME_MONACO_NAME = "sinocode-custom";

/** localStorage 键：自定义编辑器主题配置（与应用主题 `sinocode-theme` 解耦）。 */
export const CUSTOM_THEME_STORAGE_KEY = "sinocode-editor-custom-theme";

/** 把「应用主题 + 编辑器主题选择」解析为最终传给 Monaco 的主题名。 */
export function resolveMonacoTheme(appTheme: Theme, editorTheme: EditorThemeId): string {
  if (editorTheme === "follow") {
    return appTheme === "light" ? "vs" : "vs-dark-black";
  }
  if (editorTheme === "custom") {
    return CUSTOM_THEME_MONACO_NAME;
  }
  return EDITOR_THEME_MONACO_NAMES[editorTheme];
}

const tokenRule = (
  token: string,
  foreground: string,
  fontStyle?: "italic" | "bold"
): editor.ITokenThemeRule => ({ token, foreground, ...(fontStyle ? { fontStyle } : {}) });

/** Atom One Dark：深灰蓝底 + 柔和的紫/绿/蓝高亮。 */
const ONE_DARK: editor.IStandaloneThemeData = {
  base: "vs-dark",
  inherit: true,
  rules: [
    tokenRule("comment", "5c6370", "italic"),
    tokenRule("keyword", "c678dd"),
    tokenRule("string", "98c379"),
    tokenRule("number", "d19a66"),
    tokenRule("constant", "d19a66"),
    tokenRule("type", "e5c07b"),
    tokenRule("type.identifier", "e5c07b"),
    tokenRule("identifier", "e06c75"),
    tokenRule("variable", "e06c75"),
    tokenRule("delimiter", "56b6c2"),
    tokenRule("delimiter.bracket", "56b6c2"),
    tokenRule("operator", "56b6c2"),
    tokenRule("tag", "e06c75"),
    tokenRule("attribute.name", "d19a66"),
    tokenRule("attribute.value", "98c379"),
    tokenRule("metatag", "61afef"),
  ],
  colors: {
    "editor.background": "#282c34",
    "editor.foreground": "#abb2bf",
    "editorLineNumber.foreground": "#4b5263",
    "editorLineNumber.activeForeground": "#abb2bf",
    "editor.lineHighlightBackground": "#2c323b",
    "editor.selectionBackground": "#3e4451",
    "editor.inactiveSelectionBackground": "#3e445180",
    "editorCursor.foreground": "#528bff",
    "editorIndentGuide.background": "#3b4048",
    "editorGutter.background": "#282c34",
    "editorWidget.background": "#21252b",
    "editorWidget.border": "#3b4048",
    "editorSuggestWidget.background": "#21252b",
    "editorSuggestWidget.border": "#3b4048",
    "editorHoverWidget.background": "#21252b",
    "scrollbarSlider.background": "#4b526380",
    "scrollbarSlider.hoverBackground": "#4b5263aa",
  },
};

/** GitHub Dark：GitHub Primer 深色配色（#0d1117 底 + 蓝/绿/紫高亮）。 */
const GITHUB_DARK: editor.IStandaloneThemeData = {
  base: "vs-dark",
  inherit: true,
  rules: [
    tokenRule("comment", "8b949e", "italic"),
    tokenRule("keyword", "ff7b72"),
    tokenRule("string", "a5d6ff"),
    tokenRule("number", "79c0ff"),
    tokenRule("constant", "79c0ff"),
    tokenRule("type", "7ee787"),
    tokenRule("type.identifier", "ffa657"),
    tokenRule("identifier", "c9d1d9"),
    tokenRule("variable", "c9d1d9"),
    tokenRule("delimiter", "c9d1d9"),
    tokenRule("delimiter.bracket", "c9d1d9"),
    tokenRule("operator", "ff7b72"),
    tokenRule("tag", "7ee787"),
    tokenRule("attribute.name", "79c0ff"),
    tokenRule("attribute.value", "a5d6ff"),
    tokenRule("metatag", "d2a8ff"),
  ],
  colors: {
    "editor.background": "#0d1117",
    "editor.foreground": "#c9d1d9",
    "editorLineNumber.foreground": "#484f58",
    "editorLineNumber.activeForeground": "#c9d1d9",
    "editor.lineHighlightBackground": "#161b22",
    "editor.selectionBackground": "#1f6feb44",
    "editor.inactiveSelectionBackground": "#1f6feb22",
    "editorCursor.foreground": "#c9d1d9",
    "editorIndentGuide.background": "#30363d",
    "editorGutter.background": "#0d1117",
    "editorWidget.background": "#161b22",
    "editorWidget.border": "#30363d",
    "editorSuggestWidget.background": "#161b22",
    "editorSuggestWidget.border": "#30363d",
    "editorHoverWidget.background": "#161b22",
    "scrollbarSlider.background": "#484f5880",
    "scrollbarSlider.hoverBackground": "#484f58aa",
  },
};

/** Night Owl：冷蓝黑底 + 青绿/紫高亮，低刺激长时间阅读友好。 */
const NIGHT_OWL: editor.IStandaloneThemeData = {
  base: "vs-dark",
  inherit: true,
  rules: [
    tokenRule("comment", "637777", "italic"),
    tokenRule("keyword", "c792ea"),
    tokenRule("string", "ecc48d"),
    tokenRule("number", "f78c6c"),
    tokenRule("constant", "f78c6c"),
    tokenRule("type", "82aaff"),
    tokenRule("type.identifier", "7fdbca"),
    tokenRule("identifier", "d6deeb"),
    tokenRule("variable", "d6deeb"),
    tokenRule("delimiter", "d6deeb"),
    tokenRule("delimiter.bracket", "d6deeb"),
    tokenRule("operator", "89ddff"),
    tokenRule("tag", "7fdbca"),
    tokenRule("attribute.name", "82aaff"),
    tokenRule("attribute.value", "ecc48d"),
    tokenRule("metatag", "addb67"),
  ],
  colors: {
    "editor.background": "#011627",
    "editor.foreground": "#d6deeb",
    "editorLineNumber.foreground": "#4b6479",
    "editorLineNumber.activeForeground": "#d6deeb",
    "editor.lineHighlightBackground": "#12283b",
    "editor.selectionBackground": "#1d3b53",
    "editor.inactiveSelectionBackground": "#1d3b5399",
    "editorCursor.foreground": "#80cbc4",
    "editorIndentGuide.background": "#1d3b53",
    "editorGutter.background": "#011627",
    "editorWidget.background": "#0b2942",
    "editorWidget.border": "#1d3b53",
    "editorSuggestWidget.background": "#0b2942",
    "editorSuggestWidget.border": "#1d3b53",
    "editorHoverWidget.background": "#0b2942",
    "scrollbarSlider.background": "#4b647980",
    "scrollbarSlider.hoverBackground": "#4b6479aa",
  },
};

/** Tokyo Night：更明亮的蓝紫深色主题，层次分明。 */
const TOKYO_NIGHT: editor.IStandaloneThemeData = {
  base: "vs-dark",
  inherit: true,
  rules: [
    tokenRule("comment", "565f89", "italic"),
    tokenRule("keyword", "bb9af7"),
    tokenRule("string", "9ece6a"),
    tokenRule("number", "ff9e64"),
    tokenRule("constant", "ff9e64"),
    tokenRule("type", "2ac3de"),
    tokenRule("type.identifier", "7dcfff"),
    tokenRule("identifier", "c0caf5"),
    tokenRule("variable", "c0caf5"),
    tokenRule("delimiter", "a9b1d6"),
    tokenRule("delimiter.bracket", "a9b1d6"),
    tokenRule("operator", "89ddff"),
    tokenRule("tag", "f7768e"),
    tokenRule("attribute.name", "7dcfff"),
    tokenRule("attribute.value", "9ece6a"),
    tokenRule("metatag", "bb9af7"),
  ],
  colors: {
    "editor.background": "#1a1b26",
    "editor.foreground": "#c0caf5",
    "editorLineNumber.foreground": "#565f89",
    "editorLineNumber.activeForeground": "#c0caf5",
    "editor.lineHighlightBackground": "#24283b",
    "editor.selectionBackground": "#364a82",
    "editor.inactiveSelectionBackground": "#364a8299",
    "editorCursor.foreground": "#ff9e64",
    "editorIndentGuide.background": "#292e42",
    "editorGutter.background": "#1a1b26",
    "editorWidget.background": "#1f2335",
    "editorWidget.border": "#414868",
    "editorSuggestWidget.background": "#1f2335",
    "editorSuggestWidget.border": "#414868",
    "editorHoverWidget.background": "#1f2335",
    "scrollbarSlider.background": "#41486880",
    "scrollbarSlider.hoverBackground": "#414868aa",
  },
};

/** Dracula：紫灰底 + 粉/黄/紫高亮，辨识度高。 */
const DRACULA: editor.IStandaloneThemeData = {
  base: "vs-dark",
  inherit: true,
  rules: [
    tokenRule("comment", "6272a4", "italic"),
    tokenRule("keyword", "ff79c6"),
    tokenRule("string", "f1fa8c"),
    tokenRule("number", "bd93f9"),
    tokenRule("constant", "bd93f9"),
    tokenRule("type", "8be9fd"),
    tokenRule("type.identifier", "50fa7b"),
    tokenRule("identifier", "f8f8f2"),
    tokenRule("variable", "f8f8f2"),
    tokenRule("delimiter", "f8f8f2"),
    tokenRule("delimiter.bracket", "f8f8f2"),
    tokenRule("operator", "ff79c6"),
    tokenRule("tag", "ff79c6"),
    tokenRule("attribute.name", "50fa7b"),
    tokenRule("attribute.value", "f1fa8c"),
    tokenRule("metatag", "8be9fd"),
  ],
  colors: {
    "editor.background": "#282a36",
    "editor.foreground": "#f8f8f2",
    "editorLineNumber.foreground": "#6272a4",
    "editorLineNumber.activeForeground": "#f8f8f2",
    "editor.lineHighlightBackground": "#44475a",
    "editor.selectionBackground": "#44475a",
    "editor.inactiveSelectionBackground": "#44475a88",
    "editorCursor.foreground": "#f8f8f2",
    "editorIndentGuide.background": "#44475a",
    "editorGutter.background": "#282a36",
    "editorWidget.background": "#282a36",
    "editorWidget.border": "#44475a",
    "editorSuggestWidget.background": "#282a36",
    "editorSuggestWidget.border": "#44475a",
    "editorHoverWidget.background": "#282a36",
    "scrollbarSlider.background": "#6272a480",
    "scrollbarSlider.hoverBackground": "#6272a4aa",
  },
};

/** Monokai：经典橄榄黑底 + 粉/黄绿/紫高亮。 */
const MONOKAI: editor.IStandaloneThemeData = {
  base: "vs-dark",
  inherit: true,
  rules: [
    tokenRule("comment", "75715e", "italic"),
    tokenRule("keyword", "f92672"),
    tokenRule("string", "e6db74"),
    tokenRule("number", "ae81ff"),
    tokenRule("constant", "ae81ff"),
    tokenRule("type", "a6e22e"),
    tokenRule("type.identifier", "66d9ef"),
    tokenRule("identifier", "f8f8f2"),
    tokenRule("variable", "f8f8f2"),
    tokenRule("delimiter", "f8f8f2"),
    tokenRule("delimiter.bracket", "f8f8f2"),
    tokenRule("operator", "f92672"),
    tokenRule("tag", "f92672"),
    tokenRule("attribute.name", "a6e22e"),
    tokenRule("attribute.value", "e6db74"),
    tokenRule("metatag", "66d9ef"),
  ],
  colors: {
    "editor.background": "#272822",
    "editor.foreground": "#f8f8f2",
    "editorLineNumber.foreground": "#75715e",
    "editorLineNumber.activeForeground": "#f8f8f2",
    "editor.lineHighlightBackground": "#3e3d32",
    "editor.selectionBackground": "#49483e",
    "editor.inactiveSelectionBackground": "#49483e88",
    "editorCursor.foreground": "#f8f8f2",
    "editorIndentGuide.background": "#49483e",
    "editorGutter.background": "#272822",
    "editorWidget.background": "#272822",
    "editorWidget.border": "#49483e",
    "editorSuggestWidget.background": "#272822",
    "editorSuggestWidget.border": "#49483e",
    "editorHoverWidget.background": "#272822",
    "scrollbarSlider.background": "#75715e80",
    "scrollbarSlider.hoverBackground": "#75715eaa",
  },
};

/** Solarized Light：暖米色底 + 低饱和度的经典 Solarized 配色。 */
const SOLARIZED_LIGHT: editor.IStandaloneThemeData = {
  base: "vs",
  inherit: true,
  rules: [
    tokenRule("comment", "93a1a1", "italic"),
    tokenRule("keyword", "859900"),
    tokenRule("string", "2aa198"),
    tokenRule("number", "d33682"),
    tokenRule("constant", "d33682"),
    tokenRule("type", "b58900"),
    tokenRule("type.identifier", "b58900"),
    tokenRule("identifier", "657b83"),
    tokenRule("variable", "dc322f"),
    tokenRule("delimiter", "586e75"),
    tokenRule("delimiter.bracket", "586e75"),
    tokenRule("operator", "586e75"),
    tokenRule("tag", "268bd2"),
    tokenRule("attribute.name", "b58900"),
    tokenRule("attribute.value", "2aa198"),
    tokenRule("metatag", "268bd2"),
  ],
  colors: {
    "editor.background": "#fdf6e3",
    "editor.foreground": "#657b83",
    "editorLineNumber.foreground": "#93a1a1",
    "editorLineNumber.activeForeground": "#586e75",
    "editor.lineHighlightBackground": "#eee8d5",
    "editor.selectionBackground": "#d4c9a8",
    "editor.inactiveSelectionBackground": "#e9e2c9",
    "editorCursor.foreground": "#586e75",
    "editorIndentGuide.background": "#d6ceb4",
    "editorGutter.background": "#fdf6e3",
    "editorWidget.background": "#fdf6e3",
    "editorWidget.border": "#d6ceb4",
    "editorSuggestWidget.background": "#fdf6e3",
    "editorSuggestWidget.border": "#d6ceb4",
    "editorHoverWidget.background": "#fdf6e3",
    "scrollbarSlider.background": "#d6ceb480",
    "scrollbarSlider.hoverBackground": "#d6ceb4aa",
  },
};

/** GitHub Light：GitHub Primer 浅色配色（白底 + 红/蓝/绿高亮）。 */
const GITHUB_LIGHT: editor.IStandaloneThemeData = {
  base: "vs",
  inherit: true,
  rules: [
    tokenRule("comment", "6e7781", "italic"),
    tokenRule("keyword", "cf222e"),
    tokenRule("string", "0a3069"),
    tokenRule("number", "0550ae"),
    tokenRule("constant", "0550ae"),
    tokenRule("type", "116329"),
    tokenRule("type.identifier", "953800"),
    tokenRule("identifier", "24292f"),
    tokenRule("variable", "24292f"),
    tokenRule("delimiter", "24292f"),
    tokenRule("delimiter.bracket", "24292f"),
    tokenRule("operator", "cf222e"),
    tokenRule("tag", "116329"),
    tokenRule("attribute.name", "0550ae"),
    tokenRule("attribute.value", "0a3069"),
    tokenRule("metatag", "8250df"),
  ],
  colors: {
    "editor.background": "#ffffff",
    "editor.foreground": "#24292f",
    "editorLineNumber.foreground": "#8c959f",
    "editorLineNumber.activeForeground": "#24292f",
    "editor.lineHighlightBackground": "#f6f8fa",
    "editor.selectionBackground": "#0969da33",
    "editor.inactiveSelectionBackground": "#0969da1a",
    "editorCursor.foreground": "#24292f",
    "editorIndentGuide.background": "#d0d7de",
    "editorGutter.background": "#ffffff",
    "editorWidget.background": "#ffffff",
    "editorWidget.border": "#d0d7de",
    "editorSuggestWidget.background": "#ffffff",
    "editorSuggestWidget.border": "#d0d7de",
    "editorHoverWidget.background": "#ffffff",
    "scrollbarSlider.background": "#8c959f80",
    "scrollbarSlider.hoverBackground": "#8c959faa",
  },
};

/** Quiet Light：温暖纸白底 + 低饱和墨色高亮，长时间阅读不刺眼。 */
const QUIET_LIGHT: editor.IStandaloneThemeData = {
  base: "vs",
  inherit: true,
  rules: [
    tokenRule("comment", "8b949e", "italic"),
    tokenRule("keyword", "a626a4"),
    tokenRule("string", "407a52"),
    tokenRule("number", "b76b01"),
    tokenRule("constant", "b76b01"),
    tokenRule("type", "3b6ea5"),
    tokenRule("type.identifier", "3b6ea5"),
    tokenRule("identifier", "383a42"),
    tokenRule("variable", "383a42"),
    tokenRule("delimiter", "383a42"),
    tokenRule("delimiter.bracket", "383a42"),
    tokenRule("operator", "a626a4"),
    tokenRule("tag", "c18401"),
    tokenRule("attribute.name", "3b6ea5"),
    tokenRule("attribute.value", "407a52"),
    tokenRule("metatag", "a626a4"),
  ],
  colors: {
    "editor.background": "#faf9f5",
    "editor.foreground": "#383a42",
    "editorLineNumber.foreground": "#a8a8a8",
    "editorLineNumber.activeForeground": "#383a42",
    "editor.lineHighlightBackground": "#f0eee6",
    "editor.selectionBackground": "#dce6f0",
    "editor.inactiveSelectionBackground": "#e8edf2",
    "editorCursor.foreground": "#3b6ea5",
    "editorIndentGuide.background": "#dedbd2",
    "editorGutter.background": "#faf9f5",
    "editorWidget.background": "#ffffff",
    "editorWidget.border": "#dedbd2",
    "editorSuggestWidget.background": "#ffffff",
    "editorSuggestWidget.border": "#dedbd2",
    "editorHoverWidget.background": "#ffffff",
    "scrollbarSlider.background": "#a8a8a880",
    "scrollbarSlider.hoverBackground": "#a8a8a8aa",
  },
};

const BUILTIN_THEMES: Record<CustomThemeBaseId, editor.IStandaloneThemeData> = {
  "one-dark": ONE_DARK,
  "github-dark": GITHUB_DARK,
  dracula: DRACULA,
  monokai: MONOKAI,
  "night-owl": NIGHT_OWL,
  "tokyo-night": TOKYO_NIGHT,
  "solarized-light": SOLARIZED_LIGHT,
  "github-light": GITHUB_LIGHT,
  "quiet-light": QUIET_LIGHT,
};

/** 自定义主题可编辑的 Monaco 颜色项。 */
export const CUSTOM_THEME_COLOR_KEYS = [
  "editor.background",
  "editor.foreground",
  "editorLineNumber.foreground",
  "editorLineNumber.activeForeground",
  "editor.lineHighlightBackground",
  "editor.selectionBackground",
  "editor.inactiveSelectionBackground",
  "editorCursor.foreground",
  "editorIndentGuide.background",
  "editorGutter.background",
  "editorWidget.background",
  "editorWidget.border",
  "editorSuggestWidget.background",
  "editorSuggestWidget.border",
  "editorHoverWidget.background",
  "scrollbarSlider.background",
  "scrollbarSlider.hoverBackground",
  "minimap.background",
] as const;
export type CustomThemeColorKey = (typeof CUSTOM_THEME_COLOR_KEYS)[number];

const HEX_COLOR = /^#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?$/;

/** 基底主题里没有显式声明 `minimap.background` 等派生项时的兜底。 */
function baseColorOf(baseTheme: editor.IStandaloneThemeData, key: CustomThemeColorKey): string {
  const background = baseTheme.colors["editor.background"] ?? "#000000";
  if (key === "minimap.background") return background;
  return baseTheme.colors[key] ?? baseTheme.colors["editor.foreground"] ?? background;
}

/**
 * 列出某个基底主题下全部可编辑项的生效颜色（含派生项），与 buildCustomTheme 结果一致。
 *
 * 设置页用它把「尚未覆盖」的项初始化为基底主题的颜色（而不是黑色），
 * 用户只需要在 One Dark 等基底上小改几项即可，无需逐项重新填色。
 * 返回值可能是带 alpha 的 8 位十六进制，取色器展示时截取前 7 位。
 */
export function resolveCustomThemeBaseColors(
  base: CustomThemeBaseId
): Record<CustomThemeColorKey, string> {
  const baseTheme = BUILTIN_THEMES[base];
  const colors = {} as Record<CustomThemeColorKey, string>;
  for (const key of CUSTOM_THEME_COLOR_KEYS) {
    colors[key] = baseColorOf(baseTheme, key);
  }
  return colors;
}

/**
 * 把取色器选出的 6 位颜色写回覆盖项时，保留基底颜色的 alpha。
 *
 * `<input type="color">` 只认 `#rrggbb`，而选中区、滚动条这些项本身带透明度
 * （如 One Dark 的 `scrollbarSlider.background` = `#4b526380`）。若直接把
 * `#4b5263` 写死，用户只改一次色就会把滚动条从半透明变成不透明。
 */
export function preserveBaseAlpha(color: string, baseColor: string): string {
  const rgb = color.slice(0, 7).toLowerCase();
  const baseAlpha = baseColor.length === 9 ? baseColor.slice(7) : "";
  return baseAlpha ? `${rgb}${baseAlpha}` : rgb;
}

export interface CustomThemeConfig {
  base: CustomThemeBaseId;
  overrides: Partial<Record<CustomThemeColorKey, string>>;
}

function normalizeOverrides(
  overrides: Partial<Record<CustomThemeColorKey, string>>
): Partial<Record<CustomThemeColorKey, string>> {
  const result: Partial<Record<CustomThemeColorKey, string>> = {};
  for (const key of CUSTOM_THEME_COLOR_KEYS) {
    const value = overrides[key];
    if (typeof value === "string" && HEX_COLOR.test(value)) {
      result[key] = value.toLowerCase();
    }
  }
  return result;
}

export function normalizeCustomThemeConfig(value: unknown): CustomThemeConfig {
  if (!value || typeof value !== "object") {
    return { base: "one-dark", overrides: {} };
  }
  const raw = value as Partial<CustomThemeConfig>;
  const base =
    raw.base && (CUSTOM_THEME_BASE_IDS as readonly string[]).includes(raw.base)
      ? (raw.base as CustomThemeBaseId)
      : "one-dark";
  return {
    base,
    overrides: normalizeOverrides(raw.overrides ?? {}),
  };
}

/**
 * 从 localStorage 读取持久化的自定义主题配置。
 *
 * 非法/缺失时回退到 One Dark 基底。启动引导必须在任何 Monaco 实例创建前调用它，
 * 否则自定义主题名在首次 `setTheme` 时尚未注册（见 `bootstrapEditorThemes`）。
 */
export function loadPersistedCustomTheme(): CustomThemeConfig {
  try {
    const stored = localStorage.getItem(CUSTOM_THEME_STORAGE_KEY);
    if (stored) return normalizeCustomThemeConfig(JSON.parse(stored));
  } catch {}
  return { base: "one-dark", overrides: {} };
}

/** 以内置主题为基底叠加用户覆盖，生成可传给 Monaco 的完整主题数据。 */
export function buildCustomTheme(config: CustomThemeConfig): editor.IStandaloneThemeData {
  const normalized = normalizeCustomThemeConfig(config);
  const baseTheme = BUILTIN_THEMES[normalized.base];
  return {
    base: baseTheme.base,
    inherit: true,
    rules: baseTheme.rules.map((rule) => ({ ...rule })),
    colors: {
      ...baseTheme.colors,
      "minimap.background": baseColorOf(baseTheme, "minimap.background"),
      ...normalized.overrides,
    },
  };
}

/** 注册全部内置编辑器主题。重复调用安全（defineTheme 幂等覆盖）。 */
export function registerEditorThemes(monaco: Monaco): void {
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["one-dark"], ONE_DARK);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["github-dark"], GITHUB_DARK);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES.dracula, DRACULA);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES.monokai, MONOKAI);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["night-owl"], NIGHT_OWL);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["tokyo-night"], TOKYO_NIGHT);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["solarized-light"], SOLARIZED_LIGHT);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["github-light"], GITHUB_LIGHT);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["quiet-light"], QUIET_LIGHT);
}

/** 注册/重定义自定义主题，供设置页编辑后即时预览。 */
export function registerCustomTheme(monaco: Monaco, config: CustomThemeConfig): void {
  monaco.editor.defineTheme(CUSTOM_THEME_MONACO_NAME, buildCustomTheme(config));
}

/**
 * 启动引导：注册全部内置主题 + 持久化的自定义主题。
 *
 * 必须在任何 Monaco 实例创建**之前**完成（`main.tsx` 顶层）。原因：
 * `@monaco-editor/react` 在 `create()` 之后会立即 `editor.setTheme(theme)`，
 * 然后才回调 `onMount`。若此时 `sinocode-custom` 还未 `defineTheme`，Monaco 的
 * `setTheme` 会回退到内置浅色 `vs`；由于当前实际主题名已变成 `vs`，之后在
 * `onMount` 里补注册不会触发重绘，启动时自定义主题就显示为浅色，直到组件
 * 第二次挂载（此时主题已在 knownThemes 里）才恢复。
 */
export function bootstrapEditorThemes(monaco: Monaco): void {
  registerEditorThemes(monaco);
  registerCustomTheme(monaco, loadPersistedCustomTheme());
}
