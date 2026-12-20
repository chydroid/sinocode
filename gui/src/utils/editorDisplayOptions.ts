/**
 * Monaco 显示选项的单一来源。
 *
 * 借鉴 OpenIDEA 把「外观开关」收敛成有名字的规则：这里集中定义编辑器与 diff
 * 视图共享的显示配置，避免两处 options 漂移，也方便后续接设置页。
 */
import type { editor } from "monaco-editor";

export interface EditorDisplayContext {
  fontSize: number;
  diffViewMode: "split" | "inline";
  /**
   * 容器宽度 ≤ [`DIFF_INLINE_BREAKPOINT`] 时为 true。
   *
   * 内联 diff 默认并排画「原始 / 修改」两列行号，窄容器里 4~5 位行号会挤成一串；
   * 此时开 `compactMode` 让 Monaco 只保留修改侧行号。
   */
  diffNarrow?: boolean;
}

/**
 * Monaco 在宽度 ≤ 该断点时把 split diff 自动降级为 inline（Monaco 默认值同为 900）。
 * 显式传给 DiffEditor，保证与 Editor 量容器宽度用的阈值一致。
 */
export const DIFF_INLINE_BREAKPOINT = 900;

/** 容器宽度是否已窄到 Monaco 会把 split diff 降级为 inline。 */
export function isDiffNarrow(width: number): boolean {
  // 0 常见于 display:none / 尚未布局：不切换，避免无谓重排。
  return width > 0 && width <= DIFF_INLINE_BREAKPOINT;
}

const FONT_FAMILY = '"JetBrains Mono", "Fira Code", monospace';

/** 常规编辑器与 DiffEditor 共用的显示语义。 */
export function editorDisplayOptions({
  fontSize,
}: EditorDisplayContext): editor.IStandaloneEditorConstructionOptions {
  return {
    fontSize,
    fontFamily: FONT_FAMILY,
    minimap: { enabled: true },
    scrollBeyondLastLine: false,
    wordWrap: "on",
    automaticLayout: true,
    padding: { top: 8 },
    lineNumbers: "on",
    renderLineHighlight: "line",
    bracketPairColorization: { enabled: true },
    stickyScroll: { enabled: true, maxLineCount: 5 },
    guides: { indentation: true, bracketPairs: true, highlightActiveIndentation: true },
    occurrencesHighlight: "singleFile",
    selectionHighlight: true,
    renderWhitespace: "selection",
  };
}

/** DiffEditor 的附加选项；不绑定 onChange，保持只读审查。 */
export function diffEditorDisplayOptions(
  context: EditorDisplayContext
): editor.IDiffEditorConstructionOptions {
  return {
    ...editorDisplayOptions(context),
    readOnly: true,
    renderSideBySide: context.diffViewMode === "split",
    renderSideBySideInlineBreakpoint: DIFF_INLINE_BREAKPOINT,
    // compactMode 是 Monaco 内联视图隐藏原始侧行号的开关
    // （diffEditorOptions.js: inlineViewHideOriginalLineNumbers = compactMode）。
    // 只在窄容器开：宽容器的手动内联视图仍保留左右两列行号。
    compactMode: context.diffNarrow ?? false,
  };
}
