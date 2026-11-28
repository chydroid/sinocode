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
    ["dark", "solarized-light", "sinocode-solarized-light"],
    ["light", "solarized-light", "sinocode-solarized-light"],
  ] as const)("%s + %s → %s", (appTheme, editorTheme, expected) => {
    expect(resolveMonacoTheme(appTheme, editorTheme)).toBe(expected);
  });

  it("只有三种编辑器主题选择", () => {
    expect(EDITOR_THEME_IDS).toEqual(["follow", "one-dark", "solarized-light"]);
  });
});

describe("registerEditorThemes", () => {
  it("注册两款固定主题，且名字不与内置主题冲突", () => {
    const defineTheme = vi.fn();
    registerEditorThemes({ editor: { defineTheme } } as unknown as Monaco);

    expect(defineTheme).toHaveBeenCalledTimes(2);
    const names = defineTheme.mock.calls.map((call) => call[0]);
    expect(names).toEqual([
      EDITOR_THEME_MONACO_NAMES["one-dark"],
      EDITOR_THEME_MONACO_NAMES["solarized-light"],
    ]);
    expect(names).not.toContain("vs");
    expect(names).not.toContain("vs-dark-black");
  });

  it("主题数据含 base / rules / colors，且深浅各一", () => {
    const defineTheme = vi.fn();
    registerEditorThemes({ editor: { defineTheme } } as unknown as Monaco);

    const [darkName, lightName] = defineTheme.mock.calls.map((call) => call[0]) as string[];
    const darkData = defineTheme.mock.calls[0][1] as {
      base: string;
      rules: { token: string; foreground?: string }[];
      colors: Record<string, string>;
    };
    const lightData = defineTheme.mock.calls[1][1] as typeof darkData;

    expect(darkName).toBe("sinocode-one-dark");
    expect(lightName).toBe("sinocode-solarized-light");
    expect(darkData.base).toBe("vs-dark");
    expect(lightData.base).toBe("vs");
    expect(darkData.colors["editor.background"]).toBe("#282c34");
    expect(lightData.colors["editor.background"]).toBe("#fdf6e3");
    // JSX 分词器产生的 token 也要有明确配色
    expect(darkData.rules.some((r) => r.token === "tag")).toBe(true);
    expect(lightData.rules.some((r) => r.token === "attribute.name")).toBe(true);
  });
});
