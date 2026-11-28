import { describe, it, expect, vi } from "vitest";
import type { Monaco } from "@monaco-editor/react";
import {
  EDITOR_THEME_IDS,
  EDITOR_THEME_MONACO_NAMES,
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
    ["dark", "solarized-light", "sinocode-solarized-light"],
    ["light", "solarized-light", "sinocode-solarized-light"],
    ["dark", "github-light", "sinocode-github-light"],
    ["light", "github-light", "sinocode-github-light"],
  ] as const)("%s + %s → %s", (appTheme, editorTheme, expected) => {
    expect(resolveMonacoTheme(appTheme, editorTheme)).toBe(expected);
  });

  it("七种编辑器主题可选（跟随 + 四深 + 两浅）", () => {
    expect(EDITOR_THEME_IDS).toEqual([
      "follow",
      "one-dark",
      "github-dark",
      "dracula",
      "monokai",
      "solarized-light",
      "github-light",
    ]);
  });
});

describe("registerEditorThemes", () => {
  it("注册六款固定主题，且名字不与内置主题冲突", () => {
    const defineTheme = vi.fn();
    registerEditorThemes({ editor: { defineTheme } } as unknown as Monaco);

    expect(defineTheme).toHaveBeenCalledTimes(6);
    const names = defineTheme.mock.calls.map((call) => call[0]);
    expect(names).toEqual(Object.values(EDITOR_THEME_MONACO_NAMES));
    expect(names).not.toContain("vs");
    expect(names).not.toContain("vs-dark-black");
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
      ["sinocode-solarized-light", "vs", "#fdf6e3"],
      ["sinocode-github-light", "vs", "#ffffff"],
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
