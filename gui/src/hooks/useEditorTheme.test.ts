import { describe, it, expect, beforeEach, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { setEditorTheme, useEditorTheme } from "./useEditorTheme";

beforeEach(() => {
  localStorage.clear();
  setEditorTheme("follow");
});

describe("useEditorTheme", () => {
  it("默认跟随应用主题", () => {
    const { result } = renderHook(() => useEditorTheme());
    expect(result.current[0]).toBe("follow");
  });

  it("切换后持久化到 localStorage 并通知订阅者", () => {
    const { result } = renderHook(() => useEditorTheme());

    act(() => result.current[1]("one-dark"));
    expect(result.current[0]).toBe("one-dark");
    expect(localStorage.getItem("sinocode-editor-theme")).toBe("one-dark");

    act(() => result.current[1]("solarized-light"));
    expect(result.current[0]).toBe("solarized-light");
    expect(localStorage.getItem("sinocode-editor-theme")).toBe("solarized-light");
  });

  it("多个订阅者同步更新", () => {
    const first = renderHook(() => useEditorTheme());
    const second = renderHook(() => useEditorTheme());

    act(() => first.result.current[1]("one-dark"));
    expect(second.result.current[0]).toBe("one-dark");
  });

  it("刷新后从 localStorage 恢复选择", async () => {
    localStorage.setItem("sinocode-editor-theme", "solarized-light");
    vi.resetModules();
    const { useEditorTheme: restored } = await import("./useEditorTheme");
    const { result } = renderHook(() => restored());
    expect(result.current[0]).toBe("solarized-light");
  });

  it("非法存储值回退为 follow", async () => {
    localStorage.setItem("sinocode-editor-theme", "not-a-theme");
    vi.resetModules();
    const { useEditorTheme: restored } = await import("./useEditorTheme");
    const { result } = renderHook(() => restored());
    expect(result.current[0]).toBe("follow");
  });
});
