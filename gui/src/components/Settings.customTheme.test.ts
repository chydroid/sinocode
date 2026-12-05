import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const source = readFileSync(join(__dirname, "Settings.tsx"), "utf-8");

describe("设置页自定义主题取色器", () => {
  const start = source.indexOf("CUSTOM_THEME_COLOR_KEYS.map(");

  it("自定义颜色项在生产代码里渲染", () => {
    expect(start).toBeGreaterThan(-1);
  });

  it("未覆盖项展示基底主题颜色，不再硬回退黑色", () => {
    // 回归：曾写作 `overridden?.slice(0, 7) ?? "#000000"`，导致选择自定义主题后全部元素显示黑色。
    expect(source).toContain("resolveCustomThemeBaseColors(customTheme.base)");
    const block = source.slice(start, start + 3000);
    expect(block).not.toContain('"#000000"');
    expect(block).toContain("overridden ?? baseColor");
    expect(block).toContain("value={effectiveColor.slice(0, 7)}");
    // 取色器只输出 6 位，写回时必须补回基底的 alpha，否则半透明的滚动条/选中区会变成不透明
    expect(block).toContain("preserveBaseAlpha(e.target.value, baseColor)");
  });

  it("渲染内嵌实时预览并传入当前自定义配置", () => {
    // 设置页是工具 Tab，打开时主编辑器已卸载；没有预览时改色看不到效果，
    // 用户会误以为「缺一个保存并应用按钮」。预览必须与取色器同源。
    expect(source).toContain("<EditorThemePreview config={customTheme} />");
  });

  it("切到自定义时沿用当前基底，但只在没有覆盖项时自动改基底", () => {
    const selectStart = source.indexOf('aria-label={t("settings.appearance.editor_theme")}');
    expect(selectStart).toBeGreaterThan(-1);
    const block = source.slice(selectStart - 800, selectStart);
    expect(block).toContain("isCustomThemeBaseId(editorTheme)");
    // 缺少覆盖项守卫时，用户调好的配色会在主题往返中被重置
    expect(block).toContain("Object.keys(customTheme.overrides).length === 0");
  });
});
