/**
 * 设置页左栏标签的记忆。
 *
 * 设置页不是常驻挂载的：它以「工具标签」的形式活在编辑器里，切到文件预览等其它
 * 编辑器标签时组件会被卸载，切回来是全新的挂载。若只靠组件内 useState，每次回来
 * 都会跳回默认的「模型设置」，用户刚停留的位置就丢了。
 *
 * 这里把最近停留的标签写进 localStorage（与会话无关，属用户界面偏好），挂载时恢复；
 * 存储不可用（隐私模式 / 配额满）时静默降级为默认标签，不影响设置页使用。
 */

/** Storage 的最小接口，便于单测注入假存储。 */
export interface StringStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

/** 最近停留的设置主标签（对应左侧菜单项）。 */
export const SETTINGS_LAST_TAB_STORAGE_KEY = "sinocode:settingsLastTab";
/** 最近停留的模型设置页子标签（文本 / 生图 / 视频）。 */
export const SETTINGS_LAST_MODEL_SUBTAB_STORAGE_KEY = "sinocode:settingsLastModelSubTab";

function defaultStorage(): StringStorage | null {
  try {
    return typeof localStorage !== "undefined" ? localStorage : null;
  } catch {
    return null;
  }
}

/**
 * 读取上次停留的标签。
 *
 * 值必须仍在合法标签名单内，否则回退 fallback：旧版本删掉的标签 id 或手改的脏值
 * 最多停在默认标签，不会切到不存在的标签上。
 */
export function loadStoredTab<T extends string>(
  key: string,
  validTabs: readonly T[],
  fallback: T,
  storage: StringStorage | null = defaultStorage()
): T {
  try {
    const stored = storage?.getItem(key) ?? null;
    if (stored && (validTabs as readonly string[]).includes(stored)) {
      return stored as T;
    }
  } catch {
    // 读失败按「无记忆」处理
  }
  return fallback;
}

/** 记住当前标签；写失败（隐私模式 / 配额满）静默忽略，不阻断设置页操作。 */
export function storeTab(
  key: string,
  value: string,
  storage: StringStorage | null = defaultStorage()
): void {
  try {
    storage?.setItem(key, value);
  } catch {
    /* ignore */
  }
}
