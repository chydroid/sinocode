import { describe, it, expect } from "vitest";
import { computeDiffStats, longestCommonSubsequenceLength } from "./diffStats";

describe("computeDiffStats", () => {
  it("内容完全相同（含 CRLF）时增删均为 0", () => {
    const s = "a\r\nb\r\nc\r\n";
    expect(computeDiffStats(s, s)).toEqual({ additions: 0, deletions: 0 });
  });

  it("仅行尾符不同（CRLF → LF）不算改动", () => {
    // v1.0.468 事故：集合差集口径下这里会报成 +3/-3
    expect(computeDiffStats("a\r\nb\r\nc\r\n", "a\nb\nc\n")).toEqual({
      additions: 0,
      deletions: 0,
    });
  });

  it("混合换行文件只改一行，统计不受其它段落 EOL 影响", () => {
    // CRLF 段 + LF 段并存；只把 LF 段的 x1/x2 改成 y1/y2
    const original = "alpha\r\nx1\nx2\nomega\r\n";
    const modified = "alpha\r\ny1\ny2\nomega\r\n";
    expect(computeDiffStats(original, modified)).toEqual({ additions: 2, deletions: 2 });
  });

  it("混合换行文件里纯 EOL 变化不产生虚假增删", () => {
    // 同一份内容，两种换行风格混排方式不同但行文本一致
    const a = "a\r\nb\nc\r\nd\n";
    const b = "a\nb\r\nc\nd\r\n";
    expect(computeDiffStats(a, b)).toEqual({ additions: 0, deletions: 0 });
  });

  it("孤立 CR 也按行分隔归一化", () => {
    expect(computeDiffStats("a\rb\rc\r", "a\nb\nc\n")).toEqual({
      additions: 0,
      deletions: 0,
    });
  });

  it("真实新增/删除行被正确计数", () => {
    expect(computeDiffStats("a\nb\nc\n", "a\nB\nc\nd\n")).toEqual({
      additions: 2,
      deletions: 1,
    });
  });

  it("空原文视为全新增，空新文视为全删除", () => {
    expect(computeDiffStats("", "a\nb\n")).toEqual({ additions: 3, deletions: 0 });
    expect(computeDiffStats("a\nb\n", "")).toEqual({ additions: 0, deletions: 3 });
    expect(computeDiffStats("", "")).toEqual({ additions: 0, deletions: 0 });
  });

  it("超大文件走集合差集回退分支，仍对 EOL 免疫", () => {
    // >4000 行触发回退；行文本一致、仅换行风格不同 → 必须 0/0
    const lines = Array.from({ length: 4100 }, (_, i) => `line-${i}`);
    const crlf = lines.join("\r\n") + "\r\n";
    const lf = lines.join("\n") + "\n";
    expect(computeDiffStats(crlf, lf)).toEqual({ additions: 0, deletions: 0 });
  });

  it("超大文件回退分支能识别真实改动", () => {
    const lines = Array.from({ length: 4100 }, (_, i) => `line-${i}`);
    const original = lines.join("\r\n") + "\r\n";
    const changed = [...lines];
    changed[10] = "line-10-edited";
    const modified = changed.join("\n") + "\n";
    expect(computeDiffStats(original, modified)).toEqual({ additions: 1, deletions: 1 });
  });
});

describe("longestCommonSubsequenceLength", () => {
  it("空数组返回 0", () => {
    expect(longestCommonSubsequenceLength([], [])).toBe(0);
    expect(longestCommonSubsequenceLength(["a"], [])).toBe(0);
  });

  it("乱序公共子序列取最长而非交集大小", () => {
    expect(longestCommonSubsequenceLength(["a", "b", "c"], ["b", "a", "c"])).toBe(2);
  });

  it("两个入参顺序不影响结果", () => {
    const a = ["a", "b", "c", "d"];
    const b = ["b", "d"];
    expect(longestCommonSubsequenceLength(a, b)).toBe(longestCommonSubsequenceLength(b, a));
  });
});
