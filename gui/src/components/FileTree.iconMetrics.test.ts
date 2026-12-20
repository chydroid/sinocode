import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * 文件树图标/行距规格（2026-12-20 用户反馈）：
 * - 列表行图标 16px → 12px（约 -25%）；
 * - 描边 2 → 1.35（约 -1/3）；
 * - 行高 25.5px → 23px（约 -10%：py 3→2px + leading 19px）。
 *
 * 这些是纯样式值，没有行为分支可断言；用静态源码契约守住，避免后续调样式时
 * 无意回退到「大图标 + 粗描边 + 宽行距」。
 */
const source = readFileSync(join(__dirname, "FileTree.tsx"), "utf-8").replace(/\r\n/g, "\n");
const css = readFileSync(join(__dirname, "../index.css"), "utf-8").replace(/\r\n/g, "\n");

describe("FileTree 图标与行距规格", () => {
  it("列表行带 file-tree-row，并收紧到 py-2px / leading-19px", () => {
    expect(source).toContain("file-tree-row");
    expect(source).toContain("py-[2px] leading-[19px]");
  });

  it("列表行图标 12px，面板内图标描边 1.35", () => {
    expect(css).toContain(".file-tree-row > svg {\n  width: 12px;\n  height: 12px;\n}");
    expect(css).toContain(".file-tree-panel svg {\n  stroke-width: 1.35;\n}");
  });
});
