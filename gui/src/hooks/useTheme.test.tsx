import { describe, it, expect, beforeEach, afterEach } from "vitest";
import { renderHook, act } from "@testing-library/react";
import { ThemeProvider, useTheme } from "../contexts/ThemeContext";
import type { Theme } from "../contexts/ThemeContext";

function wrapper({ children }: { children: React.ReactNode }) {
  return <ThemeProvider>{children}</ThemeProvider>;
}

const THEME_KEY = "sinocode-theme";

describe("useTheme", () => {
  let originalMatchMedia: typeof window.matchMedia;

  beforeEach(() => {
    originalMatchMedia = window.matchMedia;
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));
    localStorage.clear();
  });

  afterEach(() => {
    window.matchMedia = originalMatchMedia;
  });

  it("无存储主题时回退到系统主题 (light)", () => {
    const { result } = renderHook(() => useTheme(), { wrapper });
    expect(result.current.theme).toBe("light");
    expect(result.current.isLight).toBe(true);
  });

  it("toggleTheme 从 light 切换到 high-contrast", () => {
    const { result } = renderHook(() => useTheme(), { wrapper });
    expect(result.current.theme).toBe("light");
    act(() => {
      result.current.toggleTheme();
    });
    expect(result.current.theme).toBe("high-contrast");
    expect(result.current.isHighContrast).toBe(true);
  });

  it("setTheme 持久化到 localStorage", () => {
    const { result } = renderHook(() => useTheme(), { wrapper });
    act(() => {
      result.current.setTheme("high-contrast");
    });
    expect(result.current.theme).toBe("high-contrast");
    expect(result.current.isHighContrast).toBe(true);
    expect(localStorage.getItem(THEME_KEY)).toBe("high-contrast");
  });

  it("toggleTheme 循环 light → high-contrast → dark → light", () => {
    const { result } = renderHook(() => useTheme(), { wrapper });
    const cycle: Theme[] = [];
    cycle.push(result.current.theme);
    act(() => result.current.toggleTheme());
    cycle.push(result.current.theme);
    act(() => result.current.toggleTheme());
    cycle.push(result.current.theme);
    act(() => result.current.toggleTheme());
    cycle.push(result.current.theme);
    expect(cycle).toEqual(["light", "high-contrast", "dark", "light"]);
  });

  it("从 localStorage 恢复已存储的主题", () => {
    localStorage.setItem(THEME_KEY, "dark");
    const { result } = renderHook(() => useTheme(), { wrapper });
    expect(result.current.theme).toBe("dark");
    expect(result.current.isDark).toBe(true);
  });

  it("未在 ThemeProvider 内使用时抛出错误", () => {
    expect(() => renderHook(() => useTheme())).toThrow("useTheme 必须在 ThemeProvider 内部使用");
  });
});
