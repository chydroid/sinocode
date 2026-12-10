import { describe, it, expect } from "vitest";
import { deriveSessionTitle } from "./sessionTitle";

describe("deriveSessionTitle：新会话标签即时标题", () => {
  it("短输入原样使用", () => {
    expect(deriveSessionTitle("修复登录崩溃")).toBe("修复登录崩溃");
  });

  it("最多 27 个汉字，超出补省略号", () => {
    expect(deriveSessionTitle("中".repeat(27))).toBe("中".repeat(27));
    expect(deriveSessionTitle("中".repeat(28))).toBe(`${"中".repeat(27)}…`);
  });

  it("最多 52 个英文字母，超出补省略号", () => {
    expect(deriveSessionTitle("a".repeat(52))).toBe("a".repeat(52));
    expect(deriveSessionTitle("a".repeat(53))).toBe(`${"a".repeat(52)}…`);
  });

  it("中英混合按 52:27 折算：10 汉字 + 32 字母满额", () => {
    const exact = "中".repeat(10) + "a".repeat(32);
    expect(deriveSessionTitle(exact)).toBe(exact);
    expect(deriveSessionTitle(`${exact}a`)).toBe(`${exact}…`);
  });

  it("空白折叠为单个空格并去掉首尾空白", () => {
    expect(deriveSessionTitle("  修复\n\n登录\t崩溃  ")).toBe("修复 登录 崩溃");
  });

  it("空输入返回空串（不产生空标签）", () => {
    expect(deriveSessionTitle("")).toBe("");
    expect(deriveSessionTitle(" \n\t ")).toBe("");
  });
});
