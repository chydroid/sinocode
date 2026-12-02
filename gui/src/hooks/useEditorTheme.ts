/**
 * 编辑器独立主题的状态（模块级 store + useSyncExternalStore）。
 *
 * 不需要 Provider：设置页修改后，所有订阅组件（编辑器、Diff 编辑器）同步更新。
 * 持久化键独立 `sinocode-editor-theme`，与应用主题 `sinocode-theme` 互不干扰。
 */
import { useSyncExternalStore } from "react";
import {
  EDITOR_THEME_IDS,
  normalizeCustomThemeConfig,
  type CustomThemeConfig,
  type EditorThemeId,
} from "../utils/editorThemes";

const STORAGE_KEY = "sinocode-editor-theme";
const CUSTOM_STORAGE_KEY = "sinocode-editor-custom-theme";

function readStored(): EditorThemeId {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored && (EDITOR_THEME_IDS as readonly string[]).includes(stored)) {
      return stored as EditorThemeId;
    }
  } catch {}
  return "follow";
}

let current: EditorThemeId = readStored();
const listeners = new Set<() => void>();

function readCustomTheme(): CustomThemeConfig {
  try {
    const stored = localStorage.getItem(CUSTOM_STORAGE_KEY);
    if (stored) {
      return normalizeCustomThemeConfig(JSON.parse(stored));
    }
  } catch {}
  return { base: "one-dark", overrides: {} };
}

let customTheme: CustomThemeConfig = readCustomTheme();

function notify(): void {
  for (const listener of listeners) listener();
}

/** 设置编辑器主题（立即持久化并广播给所有订阅者）。 */
export function setEditorTheme(id: EditorThemeId): void {
  if (current === id) return;
  current = id;
  try {
    localStorage.setItem(STORAGE_KEY, id);
  } catch {}
  notify();
}

/** 更新自定义主题配置（立即持久化并广播给所有订阅者）。 */
export function setCustomTheme(config: CustomThemeConfig): void {
  const normalized = normalizeCustomThemeConfig(config);
  customTheme = normalized;
  try {
    localStorage.setItem(CUSTOM_STORAGE_KEY, JSON.stringify(normalized));
  } catch {}
  notify();
}

/** 只修改一个自定义颜色项（传入 null 删除该项覆盖）。 */
export function setCustomThemeColor(key: keyof CustomThemeConfig["overrides"], color: string | null): void {
  const overrides = { ...customTheme.overrides };
  if (color === null) {
    delete overrides[key];
  } else {
    overrides[key] = color;
  }
  setCustomTheme({ ...customTheme, overrides });
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function getSnapshot(): EditorThemeId {
  return current;
}

function getCustomThemeSnapshot(): CustomThemeConfig {
  return customTheme;
}

export function useEditorTheme(): [EditorThemeId, (id: EditorThemeId) => void] {
  return [useSyncExternalStore(subscribe, getSnapshot, getSnapshot), setEditorTheme];
}

export function useCustomEditorTheme(): [CustomThemeConfig, (config: CustomThemeConfig) => void] {
  return [
    useSyncExternalStore(subscribe, getCustomThemeSnapshot, getCustomThemeSnapshot),
    setCustomTheme,
  ];
}
