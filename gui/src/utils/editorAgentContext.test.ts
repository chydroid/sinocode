import { describe, it, expect } from "vitest";
import {
  formatOpenFilesContext,
  formatProblemsContext,
  formatSelectionContext,
  relativeToRoot,
} from "./editorAgentContext";

describe("relativeToRoot", () => {
  it("把工作区绝对路径转成相对路径并统一分隔符", () => {
    expect(relativeToRoot("D:\\repo\\src\\main.rs", "D:/repo/")).toBe("src/main.rs");
  });

  it("工作区外的路径保持原样", () => {
    expect(relativeToRoot("D:/other/a.rs", "D:/repo")).toBe("D:/other/a.rs");
  });
});

describe("formatSelectionContext", () => {
  it("无选区或无内容时返回 null", () => {
    expect(formatSelectionContext(null)).toBeNull();
    expect(formatSelectionContext({ path: "a.rs", text: "  \n", startLine: 1, endLine: 1 })).toBeNull();
  });

  it("输出路径、行号与语言围栏", () => {
    const result = formatSelectionContext(
      { path: "D:/repo/src/a.rs", language: "rust", text: "fn main() {}", startLine: 3, endLine: 3 },
      "D:/repo"
    );
    expect(result).toContain("@selection src/a.rs（第 3 行）");
    expect(result).toContain("```rust\nfn main() {}\n```");
  });

  it("多行选区输出行范围", () => {
    const result = formatSelectionContext(
      { path: "a.ts", text: "a\nb", startLine: 2, endLine: 3 },
    );
    expect(result).toContain("第 2-3 行");
  });
});

describe("formatProblemsContext", () => {
  it("错误排在警告之前并格式化相对路径", () => {
    const result = formatProblemsContext(
      [
        { severity: "warning", message: "unused", line: 3, column: 1, filePath: "D:/repo/a.rs" },
        { severity: "error", message: "missing x", line: 10, column: 5, filePath: "D:/repo/b.rs" },
      ],
      "D:/repo"
    );
    expect(result).toBe(
      "b.rs:10:5: error: missing x\na.rs:3:1: warning: unused"
    );
  });

  it("只取首行诊断文本并忽略 info", () => {
    const result = formatProblemsContext([
      { severity: "error", message: "first\nsecond", line: 1, column: 2 },
      { severity: "info", message: "hint", line: 2, column: 1 },
    ]);
    expect(result).toBe("当前文件:1:2: error: first");
  });

  it("无 error/warning 时返回 null", () => {
    expect(formatProblemsContext([{ severity: "info", message: "hint", line: 1, column: 1 }])).toBeNull();
  });
});

describe("formatOpenFilesContext", () => {
  it("去重并输出可复用的 @file 引用", () => {
    expect(formatOpenFilesContext(["D:/repo/a.rs", "/repo/a.rs", "D:/repo/b.rs"], "D:/repo"))
      .toBe("@file:a.rs\n@file:/repo/a.rs\n@file:b.rs");
  });

  it("空列表返回 null", () => {
    expect(formatOpenFilesContext([])).toBeNull();
  });
});
