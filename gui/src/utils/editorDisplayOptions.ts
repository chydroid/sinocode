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
  };
}
