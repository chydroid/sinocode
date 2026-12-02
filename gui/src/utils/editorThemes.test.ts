import { describe, it, expect, vi } from "vitest";
import type { Monaco } from "@monaco-editor/react";
import {
  buildCustomTheme,
  CUSTOM_THEME_COLOR_KEYS,
  CUSTOM_THEME_MONACO_NAME,
  EDITOR_THEME_IDS,
  EDITOR_THEME_MONACO_NAMES,
  normalizeCustomThemeConfig,
  registerEditorThemes,
  resolveMonacoTheme,
} from "./editorThemes";

describe("resolveMonacoTheme", () => {
  it.each([
    ["dark", "follow", "vs-dark-black"],
    ["high-contrast", "follow", "vs-dark-black"],
    ["light", "follow", "vs"],
    ["dark", "one-dark", "sinocode-one-dark"],
    ["light", "one-dark", "sinocode-one-dark"],
    ["dark", "github-dark", "sinocode-github-dark"],
    ["light", "github-dark", "sinocode-github-dark"],
    ["light", "dracula", "sinocode-dracula"],
    ["dark", "monokai", "sinocode-monokai"],
    ["dark", "night-owl", "sinocode-night-owl"],
    ["light", "tokyo-night", "sinocode-tokyo-night"],
    ["dark", "solarized-light", "sinocode-solarized-light"],
    ["light", "solarized-light", "sinocode-solarized-light"],
    ["dark", "github-light", "sinocode-github-light"],
    ["light", "github-light", "sinocode-github-light"],
    ["dark", "quiet-light", "sinocode-quiet-light"],
    ["light", "custom", "sinocode-custom"],
  ] as const)("%s + %s → %s", (appTheme, editorTheme, expected) => {
    expect(resolveMonacoTheme(appTheme, editorTheme)).toBe(expected);
  });

  it("十一种编辑器主题可选（跟随 + 六深 + 三浅 + 自定义）", () => {
    expect(EDITOR_THEME_IDS).toEqual([
      "follow",
      "one-dark",
      "github-dark",
      "dracula",
      "monokai",
      "night-owl",
      "tokyo-night",
      "solarized-light",
      "github-light",
      "quiet-light",
      "custom",
    ]);
  });
});

describe("registerEditorThemes", () => {
  it("注册九款固定主题，且名字不与内置主题冲突", () => {
    const defineTheme = vi.fn();
    registerEditorThemes({ editor: { defineTheme } } as unknown as Monaco);

    expect(defineTheme).toHaveBeenCalledTimes(9);
    const names = defineTheme.mock.calls.map((call) => call[0]);
    expect(names).toEqual(Object.values(EDITOR_THEME_MONACO_NAMES));
    expect(names).not.toContain("vs");
    expect(names).not.toContain("vs-dark-black");
    expect(names).not.toContain(CUSTOM_THEME_MONACO_NAME);
  });

  it("每款主题数据都含 base / rules / colors，深浅 base 正确", () => {
    const defineTheme = vi.fn();
    registerEditorThemes({ editor: { defineTheme } } as unknown as Monaco);

    type ThemeData = {
      base: string;
      rules: { token: string; foreground?: string }[];
      colors: Record<string, string>;
    };
    const themeData = new Map<string, ThemeData>();
    for (const call of defineTheme.mock.calls) {
      themeData.set(call[0] as string, call[1] as ThemeData);
    }

    const expected: [string, string, string][] = [
      ["sinocode-one-dark", "vs-dark", "#282c34"],
      ["sinocode-github-dark", "vs-dark", "#0d1117"],
      ["sinocode-dracula", "vs-dark", "#282a36"],
      ["sinocode-monokai", "vs-dark", "#272822"],
      ["sinocode-night-owl", "vs-dark", "#011627"],
      ["sinocode-tokyo-night", "vs-dark", "#1a1b26"],
      ["sinocode-solarized-light", "vs", "#fdf6e3"],
      ["sinocode-github-light", "vs", "#ffffff"],
      ["sinocode-quiet-light", "vs", "#faf9f5"],
    ];
    for (const [name, base, background] of expected) {
      const data = themeData.get(name);
      expect(data, `${name} 未注册`).toBeDefined();
      expect(data!.base).toBe(base);
      expect(data!.colors["editor.background"]).toBe(background);
      // JSX 分词器产生的 token 在每款主题里都要有明确配色
      expect(data!.rules.some((r) => r.token === "tag")).toBe(true);
      expect(data!.rules.some((r) => r.token === "attribute.name")).toBe(true);
    }
  });
});

describe("custom editor theme", () => {
  it("提供 18 项可编辑颜色", () => {
    expect(CUSTOM_THEME_COLOR_KEYS).toHaveLength(18);
    expect(CUSTOM_THEME_COLOR_KEYS).toContain("editor.background");
    expect(CUSTOM_THEME_COLOR_KEYS).toContain("minimap.background");
  });

  it("从基底继承语法规则和颜色，并应用用户覆盖", () => {
    const theme = buildCustomTheme({
      base: "github-dark",
      overrides: { "editor.background": "#123456", "editor.foreground": "#abcdef" },
    });
    expect(theme.base).toBe("vs-dark");
    expect(theme.inherit).toBe(true);
    expect(theme.colors["editor.background"]).toBe("#123456");
    expect(theme.colors["editor.foreground"]).toBe("#abcdef");
    expect(theme.colors["editorCursor.foreground"]).toBe("#c9d1d9");
    expect(theme.rules.some((rule) => rule.token === "tag")).toBe(true);
  });

  it("换基底后未覆盖元素随基底变化", () => {
    const theme = buildCustomTheme({ base: "quiet-light", overrides: {} });
    expect(theme.base).toBe("vs");
    expect(theme.colors["editor.background"]).toBe("#faf9f5");
  });

  it("归一化时丢弃非法颜色和未知基底", () => {
    const normalized = normalizeCustomThemeConfig({
      base: "not-a-theme",
      overrides: {
        "editor.background": "#123456",
        "editor.foreground": "red",
      },
    });
    expect(normalized.base).toBe("one-dark");
    expect(normalized.overrides).toEqual({ "editor.background": "#123456" });
  });
});
