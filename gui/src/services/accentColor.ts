// =============================================================================
// SinoCode GUI - 自定义高亮色
// =============================================================================
// 默认高亮色是主题 CSS 里已有的青色 #0d9488；用户留空/点「恢复默认」时
// 直接移除内联覆盖，回到各主题（dark/light/high-contrast）原有变量，避免
// 把某一套主题的 hover/muted 值硬套到另一套主题。
// =============================================================================

export const DEFAULT_ACCENT = "#0d9488";
const HEX = /^#[0-9a-fA-F]{6}$/;

export interface AccentVars {
  accent: string;
  accentRgb: string;
  accentHover: string;
  accentMuted: string;
}

/** 规范化用户输入：合法 #RRGGBB 返回小写形式，空/非法返回空串。 */
export function normalizeAccent(input: string | undefined | null): string {
  const value = (input ?? "").trim();
  return HEX.test(value) ? value.toLowerCase() : "";
}

/** 由主色派生 hover / muted 变量（hover 加深 20%，muted 为 15% 透明度）。 */
export function deriveAccentVars(color: string): AccentVars | null {
  const hex = normalizeAccent(color);
  if (!hex) return null;
  const r = parseInt(hex.slice(1, 3), 16);
  const g = parseInt(hex.slice(3, 5), 16);
  const b = parseInt(hex.slice(5, 7), 16);
  const dark = (n: number) => Math.round(n * 0.8).toString(16).padStart(2, "0");
  return {
    accent: hex,
    accentRgb: `${r} ${g} ${b}`,
    accentHover: `#${dark(r)}${dark(g)}${dark(b)}`,
    accentMuted: `rgba(${r}, ${g}, ${b}, 0.15)`,
  };
}

/** 应用高亮色；传空串 = 恢复主题默认值。 */
export function applyAccentColor(color: string | undefined | null): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  const vars = deriveAccentVars(normalizeAccent(color));
  if (!vars) {
    for (const name of ["--accent", "--accent-rgb", "--accent-hover", "--accent-muted"]) {
      root.style.removeProperty(name);
    }
    return;
  }
  root.style.setProperty("--accent", vars.accent);
  root.style.setProperty("--accent-rgb", vars.accentRgb);
  root.style.setProperty("--accent-hover", vars.accentHover);
  root.style.setProperty("--accent-muted", vars.accentMuted);
}
