// =============================================================================
// SinoCode GUI - 布局偏好持久化
// =============================================================================
// 「页面布局」类偏好（文件树显隐/宽度、AI 面板宽度与折叠、终端高度）落
// localStorage，下次启动恢复。唯一例外：AI 面板的折叠状态**不恢复**——
// 产品约定每次打开 APP 都要展开 AI 面板，因此 `loadStartupLayoutPrefs`
// 会丢弃持久化的折叠状态（用户本次的隐藏动作仍会写入，见 saveLayoutPrefs）。
//
// localStorage 可能不可用（隐私模式）或内容被改坏：读取一律宽容降级，
// 坏字段丢弃、坏 JSON 当空，绝不因为布局偏好阻断应用启动。

export const LAYOUT_STORAGE_KEY = "sinocode:layout";

/// 持久化的布局字段
export interface LayoutPrefs {
  /// 文件树是否折叠（隐藏）
  fileTreeCollapsed: boolean;
  /// 文件树宽度（px）
  fileTreeWidth: number;
  /// AI 面板宽度（px）
  chatPanelWidth: number;
  /// AI 面板是否折叠（只写入；启动恢复时被 `loadStartupLayoutPrefs` 丢弃）
  rightPanelCollapsed: boolean;
  /// 终端面板高度（px）
  terminalHeight: number;
}

export type LayoutPrefsPatch = Partial<LayoutPrefs>;

/// 读取已保存的布局片段。
///
/// 缺失或类型不对的字段不会出现在结果里，由调用方套用缺省值——这样
/// 「用户从未改过布局」与「某个字段后来新增」都能自然回落到缺省。
export function loadLayoutPrefs(): LayoutPrefsPatch {
  try {
    const raw = localStorage.getItem(LAYOUT_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null) return {};
    const value = parsed as Record<string, unknown>;
    const out: LayoutPrefsPatch = {};
    for (const key of ["fileTreeCollapsed", "rightPanelCollapsed"] as const) {
      if (typeof value[key] === "boolean") out[key] = value[key] as boolean;
    }
    for (const key of ["fileTreeWidth", "chatPanelWidth", "terminalHeight"] as const) {
      const n = value[key];
      if (typeof n === "number" && Number.isFinite(n)) out[key] = n;
    }
    return out;
  } catch {
    return {};
  }
}

/// 启动时用于恢复布局的片段：**丢弃 AI 面板折叠状态**（例外规则）。
///
/// 无论上次退出时 AI 面板是否隐藏，本次启动都必须展开；其它布局照常恢复。
export function loadStartupLayoutPrefs(): LayoutPrefsPatch {
  const { rightPanelCollapsed: _ignored, ...rest } = loadLayoutPrefs();
  return rest;
}

/// 合并写入（只覆盖传入字段，保留其它已保存字段）。
///
/// 写失败（localStorage 被禁用/配额满）静默忽略：布局偏好是锦上添花，
/// 不能影响主功能。
export function saveLayoutPrefs(patch: LayoutPrefsPatch): void {
  try {
    const merged = { ...loadLayoutPrefs(), ...patch };
    localStorage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify(merged));
  } catch {
    /* ignore */
  }
}

/// 把持久化数值夹到合法区间；非法值（缺失/NaN/Infinity）回落到缺省值。
///
/// 防止旧版本写入的宽度/高度越界（或手改 localStorage）后把面板撑坏。
export function clampPref(
  value: number | undefined,
  min: number,
  max: number,
  fallback: number
): number {
  if (typeof value !== "number" || !Number.isFinite(value)) return fallback;
  return Math.min(max, Math.max(min, value));
}
