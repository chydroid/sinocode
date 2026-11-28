/**
 * 编辑器独立主题。
 *
 * 与应用主题（dark / light / high-contrast，决定整个 UI 的 CSS 变量）解耦：
 * 默认 `follow` 跟随应用主题（沿用 `vs-dark-black` / `vs`）；用户也可以固定选
 * One Dark / GitHub Dark / Dracula / Monokai / Solarized Light / GitHub Light 中的一款，
 * 只改变 Monaco 编辑器 / Diff 编辑器的配色。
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
  "solarized-light",
  "github-light",
] as const;
export type EditorThemeId = (typeof EDITOR_THEME_IDS)[number];

/** 固定主题对应的 Monaco 主题名（须先经 registerEditorThemes 注册）。 */
export const EDITOR_THEME_MONACO_NAMES: Record<Exclude<EditorThemeId, "follow">, string> = {
  "one-dark": "sinocode-one-dark",
  "github-dark": "sinocode-github-dark",
  dracula: "sinocode-dracula",
  monokai: "sinocode-monokai",
  "solarized-light": "sinocode-solarized-light",
  "github-light": "sinocode-github-light",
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

/** 注册六款固定编辑器主题。重复调用安全（defineTheme 幂等覆盖）。 */
export function registerEditorThemes(monaco: Monaco): void {
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["one-dark"], ONE_DARK);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["github-dark"], GITHUB_DARK);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES.dracula, DRACULA);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES.monokai, MONOKAI);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["solarized-light"], SOLARIZED_LIGHT);
  monaco.editor.defineTheme(EDITOR_THEME_MONACO_NAMES["github-light"], GITHUB_LIGHT);
}
