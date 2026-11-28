/**
 * 编辑器独立主题的状态（模块级 store + useSyncExternalStore）。
 *
 * 不需要 Provider：设置页修改后，所有订阅组件（编辑器、Diff 编辑器）同步更新。
 * 持久化键独立 `sinocode-editor-theme`，与应用主题 `sinocode-theme` 互不干扰。
 */
import { useSyncExternalStore } from "react";
import { EDITOR_THEME_IDS, type EditorThemeId } from "../utils/editorThemes";

const STORAGE_KEY = "sinocode-editor-theme";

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

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function getSnapshot(): EditorThemeId {
  return current;
}

export function useEditorTheme(): [EditorThemeId, (id: EditorThemeId) => void] {
  return [useSyncExternalStore(subscribe, getSnapshot, getSnapshot), setEditorTheme];
}
