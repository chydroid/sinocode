/**
 * 编辑器独立主题。
 *
 * 与应用主题（dark / light / high-contrast，决定整个 UI 的 CSS 变量）解耦：
 * 默认 `follow` 跟随应用主题（沿用 `vs-dark-black` / `vs`）；用户也可以固定选
 * `one-dark` 或 `solarized-light`，只改变 Monaco 编辑器 / Diff 编辑器的配色。
 *
 * 选择存在 localStorage，由 useEditorTheme 的模块级 store 广播给所有订阅者，
 * 因此设置页切换后编辑器无需刷新即可生效。
 */
import type { Monaco } from "@monaco-editor/react";
import type { editor } from "monaco-editor";
import type { Theme } from "../contexts/ThemeContext";

export const EDITOR_THEME_IDS = ["follow", "one-dark", "solarized-light"] as const;
export type EditorThemeId = (typeof EDITOR_THEME_IDS)[number];

/** 固定主题对应的 Monaco 主题名（须先经 registerEditorThemes 注册）。 */
export const EDITOR_THEME_MONACO_NAMES: Record<Exclude<EditorThemeId, "follow">, string> = {
  "one-dark": "sinocode-one-dark",
  "solarized-light": "sinocode-solarized-light",
};

/** 把「应用主题 + 编辑器主题选择」解析为最终传给 Monaco 的主题名。 */
export function resolveMonacoTheme(appTheme: Theme, editorTheme: EditorThemeId): string {
  if (editorTheme === "follow") {
    return appTheme === "light" ? "vs" : "vs-dark-black";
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

/** 注册两款固定编辑器主题。重复调用安全（defineTheme 幂等覆盖）。 */
export function registerEditorThemes(monaco: Monaco): void {
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["one-dark"], ONE_DARK);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["solarized-light"], SOLARIZED_LIGHT);
}
