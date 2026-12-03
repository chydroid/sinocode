import { describe, expect, it } from "vitest";
import {
  contentVersion,
  decideExternalSync,
  normalizeLineEndings,
  positionFromUtf16Offset,
  versionFromSnapshot,
} from "./textVersionSync";

describe("normalizeLineEndings", () => {
  it("把 CRLF 与孤立 CR 都归一为 LF", () => {
    expect(normalizeLineEndings("a\r\nb\rc")).toBe("a\nb\nc");
  });
});

describe("contentVersion", () => {
  it("换行差异不改变版本，内容差异改变版本", () => {
    expect(contentVersion("a\r\nb")).toBe(contentVersion("a\nb"));
    expect(contentVersion("a\nb")).not.toBe(contentVersion("a\nc"));
  });
});

describe("decideExternalSync", () => {
  const baseline = contentVersion("let x = 1;\n");

  it("本地与磁盘都变化时拒绝静默覆盖", () => {
    const decision = decideExternalSync(
      { content: "let x = 2;\n", version: 0 },
      "let x = 3;\n",
      baseline,
    );
    expect(decision.changedSinceBaseline).toBe(true);
    expect(decision.diskChanged).toBe(true);
    expect(decision.safeApply).toBe(false);
  });

  it("无本地未保存编辑时允许应用磁盘内容", () => {
    const decision = decideExternalSync(
      { content: "let x = 1;\n", version: baseline },
      "let x = 3;\n",
      baseline,
    );
    expect(decision.safeApply).toBe(true);
  });

  it("version 字段存在时优先于内容扫描", () => {
    expect(versionFromSnapshot({ content: "a", version: 42 })).toBe(42);
  });
});

describe("positionFromUtf16Offset", () => {
  it("把 UTF-16 偏移转换为 Monaco 的 1-based 行列", () => {
    expect(positionFromUtf16Offset("ab\ncd", 3)).toEqual({ line: 2, column: 1 });
    expect(positionFromUtf16Offset("ab\ncd", 99)).toEqual({ line: 2, column: 3 });
  });
});
