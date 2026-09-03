// 标签页排序工具（从 Editor.tsx 抽取的纯函数，便于单元测试）

export interface SortableTab {
  path: string;
  isPinned?: boolean;
  tabType?: "file" | "tool" | "image";
}

// 排序优先级：工具 Tab（tabType="tool"）排在最前面，然后是固定文件 Tab，最后是普通文件 Tab
export function sortTabsForDisplay<T extends SortableTab>(tabs: T[]): T[] {
  const toolTabs = tabs.filter((t) => t.tabType === "tool");
  const pinned = tabs.filter((t) => t.tabType !== "tool" && t.isPinned);
  const unpinned = tabs.filter((t) => t.tabType !== "tool" && !t.isPinned);
  return [...toolTabs, ...pinned, ...unpinned];
}
