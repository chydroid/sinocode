import { describe, it, expect } from "vitest";
import { diffEditorDisplayOptions, editorDisplayOptions } from "./editorDisplayOptions";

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
});
