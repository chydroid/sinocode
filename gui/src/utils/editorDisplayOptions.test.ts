import { describe, it, expect } from "vitest";
import {
  DIFF_INLINE_BREAKPOINT,
  diffEditorDisplayOptions,
  editorDisplayOptions,
  isDiffNarrow,
} from "./editorDisplayOptions";

describe("editorDisplayOptions", () => {
  it("启用 IDE 常用的视觉辅助但不干扰输入", () => {
    const options = editorDisplayOptions({ fontSize: 16, diffViewMode: "split" });
    expect(options.fontSize).toBe(16);
    expect(options.stickyScroll).toEqual({ enabled: true, maxLineCount: 5 });
    expect(options.guides).toMatchObject({ indentation: true, bracketPairs: true });
    expect(options.occurrencesHighlight).toBe("singleFile");
    expect(options.selectionHighlight).toBe(true);
    expect(options.readOnly).toBeUndefined();
  });
});

describe("diffEditorDisplayOptions", () => {
  it("继承共用选项并强制只读", () => {
    const options = diffEditorDisplayOptions({ fontSize: 14, diffViewMode: "inline" });
    expect(options.fontSize).toBe(14);
    expect(options.readOnly).toBe(true);
    expect(options.renderSideBySide).toBe(false);
    expect(options.wordWrap).toBe("on");
  });

  it("宽度不足时开 compactMode，隐藏内联视图的原始侧行号", () => {
    const narrow = diffEditorDisplayOptions({
      fontSize: 14,
      diffViewMode: "split",
      diffNarrow: true,
    });
    expect(narrow.compactMode).toBe(true);
    // 仍保留 split 语义：Monaco 依据自身断点自动降级为 inline
    expect(narrow.renderSideBySide).toBe(true);
    expect(narrow.renderSideBySideInlineBreakpoint).toBe(DIFF_INLINE_BREAKPOINT);
  });

  it("宽度足够时不开 compactMode，保留左右两列行号", () => {
    const wide = diffEditorDisplayOptions({
      fontSize: 14,
      diffViewMode: "inline",
      diffNarrow: false,
    });
    expect(wide.compactMode).toBe(false);
    expect(wide.renderSideBySide).toBe(false);
  });
});

describe("isDiffNarrow", () => {
  it("按 Monaco 内联断点判定，0 宽度（未布局/隐藏）不算窄", () => {
    expect(isDiffNarrow(0)).toBe(false);
    expect(isDiffNarrow(DIFF_INLINE_BREAKPOINT - 1)).toBe(true);
    expect(isDiffNarrow(DIFF_INLINE_BREAKPOINT)).toBe(true);
    expect(isDiffNarrow(DIFF_INLINE_BREAKPOINT + 1)).toBe(false);
  });
});
