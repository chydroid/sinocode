import { readFileSync } from "node:fs";
import { join } from "node:path";
import { beforeEach, describe, it, expect, vi } from "vitest";
import type { Monaco } from "@monaco-editor/react";
import {
  bootstrapEditorThemes,
  buildCustomTheme,
  CUSTOM_THEME_BASE_IDS,
  CUSTOM_THEME_COLOR_KEYS,
  CUSTOM_THEME_MONACO_NAME,
  CUSTOM_THEME_STORAGE_KEY,
  EDITOR_THEME_IDS,
  EDITOR_THEME_MONACO_NAMES,
  isCustomThemeBaseId,
  normalizeCustomThemeConfig,
  preserveBaseAlpha,
  registerEditorThemes,
  resolveCustomThemeBaseColors,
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

describe("bootstrapEditorThemes", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("启动时同时注册九款内置主题与持久化的自定义主题", () => {
    localStorage.setItem(
      CUSTOM_THEME_STORAGE_KEY,
      JSON.stringify({
        base: "github-dark",
        overrides: { "editor.background": "#010203" },
      })
    );
    const defineTheme = vi.fn();
    bootstrapEditorThemes({ editor: { defineTheme } } as unknown as Monaco);

    expect(defineTheme).toHaveBeenCalledTimes(10);
    const names = defineTheme.mock.calls.map((call) => call[0]);
    expect(names).toEqual([
      ...Object.values(EDITOR_THEME_MONACO_NAMES),
      CUSTOM_THEME_MONACO_NAME,
    ]);

    const custom = defineTheme.mock.calls.find(
      (call) => call[0] === CUSTOM_THEME_MONACO_NAME
    )?.[1] as { colors: Record<string, string> };
    expect(custom.colors["editor.background"]).toBe("#010203");
    // 未覆盖的语法色仍从基底继承
    expect(custom.colors["editor.foreground"]).toBe("#c9d1d9");
  });

  it("没有持久化配置时也注册默认基底的 custom 主题", () => {
    const defineTheme = vi.fn();
    bootstrapEditorThemes({ editor: { defineTheme } } as unknown as Monaco);
    const custom = defineTheme.mock.calls.find(
      (call) => call[0] === CUSTOM_THEME_MONACO_NAME
    )?.[1] as { colors: Record<string, string> };
    expect(custom.colors["editor.background"]).toBe("#282c34");
  });

  it("main.tsx 在渲染 React 树之前完成注册（否则首帧 setTheme 会回退浅色）", () => {
    // 回归：自定义主题只在 Editor onMount 里注册，而 @monaco-editor/react 在
    // create() 后、onMount 前就调用 setTheme → 启动首帧回退成内置浅色 vs。
    const source = readFileSync(join(__dirname, "../main.tsx"), "utf-8");
    const bootstrapAt = source.indexOf("bootstrapEditorThemes(monaco)");
    const renderAt = source.indexOf("ReactDOM.createRoot");
    expect(bootstrapAt).toBeGreaterThan(-1);
    expect(renderAt).toBeGreaterThan(-1);
    expect(bootstrapAt).toBeLessThan(renderAt);
  });
});

describe("isCustomThemeBaseId", () => {
  it("只认九款内置基底，follow / custom 一律不算", () => {
    for (const id of CUSTOM_THEME_BASE_IDS) expect(isCustomThemeBaseId(id)).toBe(true);
    expect(isCustomThemeBaseId("follow")).toBe(false);
    expect(isCustomThemeBaseId("custom")).toBe(false);
    expect(isCustomThemeBaseId("not-a-theme")).toBe(false);
  });
});

describe("preserveBaseAlpha", () => {
  it("写回覆盖项时保留基底的 8 位透明度", () => {
    // one-dark scrollbarSlider.background = #4b526380
    expect(preserveBaseAlpha("#123456", "#4b526380")).toBe("#12345680");
    expect(preserveBaseAlpha("#ABCDEF", "#0969da33")).toBe("#abcdef33");
  });

  it("基底不透明时按原样写入，并吃掉多余的 8 位输入", () => {
    expect(preserveBaseAlpha("#123456", "#282c34")).toBe("#123456");
    // 取色器理论上只输出 6 位，防御性截断，避免出现 #rrggbbaa+aa 这种非法色值
    expect(preserveBaseAlpha("#123456aa", "#282c34")).toBe("#123456");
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

  it("未覆盖项解析为基底主题的实际颜色，而不是黑色", () => {
    // 回归：设置页取色器曾对未覆盖项硬回退 #000000，导致「选自定义主题全黑」。
    const oneDark = resolveCustomThemeBaseColors("one-dark");
    expect(oneDark["editor.background"]).toBe("#282c34");
    expect(oneDark["editor.foreground"]).toBe("#abb2bf");
    expect(oneDark["editorCursor.foreground"]).toBe("#528bff");
    for (const key of CUSTOM_THEME_COLOR_KEYS) {
      expect(oneDark[key]).not.toBe("#000000");
    }
    const githubLight = resolveCustomThemeBaseColors("github-light");
    expect(githubLight["editor.background"]).toBe("#ffffff");
    expect(githubLight["editor.foreground"]).toBe("#24292f");
  });

  it("基底颜色映射与 buildCustomTheme 的生效颜色一致（含派生项）", () => {
    for (const base of CUSTOM_THEME_BASE_IDS) {
      const resolved = resolveCustomThemeBaseColors(base);
      const built = buildCustomTheme({ base, overrides: {} });
      expect(Object.keys(resolved).sort()).toEqual([...CUSTOM_THEME_COLOR_KEYS].sort());
      for (const key of CUSTOM_THEME_COLOR_KEYS) {
        expect(built.colors[key]).toBe(resolved[key]);
      }
      // 缩略图背景沿用编辑器背景，不应是透明黑
      expect(resolved["minimap.background"]).toBe(resolved["editor.background"]);
    }
  });

  it("未覆盖项的取色器值均是可用的 6 位十六进制", () => {
    for (const base of CUSTOM_THEME_BASE_IDS) {
      const colors = resolveCustomThemeBaseColors(base);
      for (const key of CUSTOM_THEME_COLOR_KEYS) {
        expect(colors[key]).toMatch(/^#[0-9a-f]{6}([0-9a-f]{2})?$/);
      }
    }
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
