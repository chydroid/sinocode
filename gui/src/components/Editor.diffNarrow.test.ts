import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * Diff 预览窄容器行号回归（2026-12-20 用户反馈）。
 *
 * Monaco 在宽度 ≤ 900 时会把 split diff 自动降级为 inline；inline 视图默认
 * 并排画「原始 / 修改」两列行号，4~5 位行号在窄容器里会挤成一串甚至越界。
 * 修复依赖两条接线，缺一不可：
 *   1. Editor 量 DiffEditor 容器宽度，窄时置 diffNarrow；
 *   2. diffNarrow 传进 diffEditorDisplayOptions（映射为 Monaco compactMode，
 *      由它隐藏 inline 的原始侧行号）。
 * Editor.tsx 渲染需要大量 Tauri/Monaco mock（同 Editor.activeFileLink.test.tsx
 * 的理由），这里用静态源码断言守住接线。
 */
const source = readFileSync(join(__dirname, "Editor.tsx"), "utf-8").replace(/\r\n/g, "\n");

describe("Editor diff 窄容器行号接线", () => {
  it("量 DiffEditor 容器宽度并写入 diffNarrow", () => {
    expect(source).toContain("isDiffNarrow(el.clientWidth)");
    expect(source).toContain("new ResizeObserver(publish)");
    expect(source).toContain("ref={diffContainerRef}");
  });

  it("把 diffNarrow 传给 DiffEditor 的显示选项", () => {
    expect(source).toContain(
      "diffEditorDisplayOptions({ fontSize, diffViewMode, diffNarrow })"
    );
  });
});
