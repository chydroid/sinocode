import { describe, it, expect } from "vitest";
import { detectAtReference, getTypeCandidates } from "./refAutocomplete";

describe("detectAtReference", () => {
  it("@file:src/main 识别为 file 模式", () => {
    const result = detectAtReference("@file:src/main", 14);
    expect(result).toEqual({ mode: "file", query: "src/main", atPos: 0 });
  });

  it("@symbol:foo 识别为 symbol 模式", () => {
    const result = detectAtReference("@symbol:foo", 13);
    expect(result).toEqual({ mode: "symbol", query: "foo", atPos: 0 });
  });

  it("空 @ 识别为 type 模式且 query 为空", () => {
    const result = detectAtReference("@", 1);
    expect(result).toEqual({ mode: "type", query: "", atPos: 0 });
  });

  it("@fi 部分前缀识别为 type 模式", () => {
    const result = detectAtReference("@fi", 3);
    expect(result).toEqual({ mode: "type", query: "fi", atPos: 0 });
  });

  it("@docs: 自由文本不触发补全", () => {
    const result = detectAtReference("@docs:自由文本", 12);
    expect(result).toBeNull();
  });

  it("@url: 不触发补全", () => {
    const result = detectAtReference("@url:https://x", 14);
    expect(result).toBeNull();
  });

  it("邮箱 abc@example.com 不触发补全", () => {
    const result = detectAtReference("联系我 abc@example.com", 22);
    expect(result).toBeNull();
  });

  it("普通文本无 @ 不触发补全", () => {
    const result = detectAtReference("普通文本", 4);
    expect(result).toBeNull();
  });

  it("行中 @ 前有空格仍触发补全", () => {
    // 索引: 0=' ' 1='前' 2='缀' 3=' ' 4='@' 5='f'... 10='a'
    const result = detectAtReference(" 前缀 @file:a", 12);
    expect(result).toEqual({ mode: "file", query: "a", atPos: 4 });
  });

  it("@ 前为非空白字符不触发补全（避免误判 foo@bar）", () => {
    const result = detectAtReference("前缀@file:a", 10);
    expect(result).toBeNull();
  });

  it("@xyz 无效前缀不触发补全", () => {
    const result = detectAtReference("@xyz", 4);
    expect(result).toBeNull();
  });
});

describe("getTypeCandidates", () => {
  it("空 query 返回全部 5 项（含 R-FIX-2026-10-12 新增的技能）", () => {
    const result = getTypeCandidates("");
    expect(result).toHaveLength(5);
    expect(result.map((t) => t.prefix).sort()).toEqual([
      "docs",
      "file",
      "skill",
      "symbol",
      "url",
    ]);
  });

  it("'fi' 前缀只返回 file 项", () => {
    const result = getTypeCandidates("fi");
    expect(result).toHaveLength(1);
    expect(result[0].prefix).toBe("file");
  });

  it("'s' 前缀返回 symbol 与 skill 两项", () => {
    const result = getTypeCandidates("s");
    expect(result).toHaveLength(2);
    expect(result.map((t) => t.prefix).sort()).toEqual(["skill", "symbol"]);
  });

  it("'xyz' 无效前缀返回空数组", () => {
    const result = getTypeCandidates("xyz");
    expect(result).toEqual([]);
  });
});
