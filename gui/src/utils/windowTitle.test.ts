import { describe, it, expect } from "vitest";
import { resolveWindowSessionTitle, DEFAULT_WINDOW_SESSION_TITLE } from "./windowTitle";

describe("resolveWindowSessionTitle：任务栏窗口名 = 当前会话名", () => {
  it("有会话名时用会话名（两侧空白剔除）", () => {
    expect(resolveWindowSessionTitle("修复登录崩溃")).toBe("修复登录崩溃");
    expect(resolveWindowSessionTitle("  会话A  ")).toBe("会话A");
  });

  it("新会话还没有名字时保持原来的窗口名", () => {
    // 前端占位标签名不算「会话的名字」：不能把占位文案写进任务栏
    expect(resolveWindowSessionTitle("新对话")).toBeNull();
    expect(resolveWindowSessionTitle("恢复会话")).toBeNull();
    expect(resolveWindowSessionTitle("新会话")).toBeNull();
    expect(resolveWindowSessionTitle("")).toBeNull();
    expect(resolveWindowSessionTitle("   ")).toBeNull();
    expect(resolveWindowSessionTitle(null)).toBeNull();
    expect(resolveWindowSessionTitle(undefined)).toBeNull();
  });

  it("原来也没有名字时默认「新会话」", () => {
    expect(DEFAULT_WINDOW_SESSION_TITLE).toBe("新会话");
  });
});