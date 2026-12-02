import { describe, it, expect, beforeEach, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import {
  setCustomTheme,
  setCustomThemeColor,
  setEditorTheme,
  useCustomEditorTheme,
  useEditorTheme,
} from "./useEditorTheme";

beforeEach(() => {
  localStorage.clear();
  setEditorTheme("follow");
  setCustomTheme({ base: "one-dark", overrides: {} });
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

describe("custom editor theme", () => {
  it("自定义配置持久化并在订阅者间同步", () => {
    const first = renderHook(() => useCustomEditorTheme());
    const second = renderHook(() => useCustomEditorTheme());

    act(() =>
      first.result.current[1]({
        base: "tokyo-night",
        overrides: { "editor.background": "#101010" },
      })
    );

    expect(second.result.current[0].base).toBe("tokyo-night");
    expect(second.result.current[0].overrides["editor.background"]).toBe("#101010");
    expect(localStorage.getItem("sinocode-editor-custom-theme")).toContain("tokyo-night");
  });

  it("单色修改与恢复基底覆盖", () => {
    const { result } = renderHook(() => useCustomEditorTheme());

    act(() => setCustomThemeColor("editor.background", "#abcdef"));
    expect(result.current[0].overrides["editor.background"]).toBe("#abcdef");

    act(() => setCustomThemeColor("editor.background", null));
    expect(result.current[0].overrides["editor.background"]).toBeUndefined();
  });

  it("刷新后恢复自定义配置并丢弃非法颜色", async () => {
    localStorage.setItem(
      "sinocode-editor-custom-theme",
      JSON.stringify({
        base: "quiet-light",
        overrides: { "editor.background": "#faf9f5", "editor.foreground": "red" },
      })
    );
    vi.resetModules();
    const { useCustomEditorTheme: restored } = await import("./useEditorTheme");
    const { result } = renderHook(() => restored());
    expect(result.current[0].base).toBe("quiet-light");
    expect(result.current[0].overrides).toEqual({ "editor.background": "#faf9f5" });
  });
});
