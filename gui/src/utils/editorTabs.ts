// 标签页排序工具（从 Editor.tsx 抽取的纯函数，便于单元测试）

export interface SortableTab {
  path: string;
  isPinned?: boolean;
}

// 固定标签排在左侧，其余保持打开顺序（用于标签栏渲染与左右关闭操作）
export function sortTabsForDisplay<T extends SortableTab>(tabs: T[]): T[] {
  const pinned = tabs.filter((t) => t.isPinned);
  const unpinned = tabs.filter((t) => !t.isPinned);
  return [...pinned, ...unpinned];
}
