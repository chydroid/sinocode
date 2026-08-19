import { describe, it, expect } from "vitest";
import { sortTabsForDisplay } from "./editorTabs";

describe("sortTabsForDisplay", () => {
  it("无固定标签时保持原顺序", () => {
    const tabs = [
      { path: "a.rs", isPinned: false },
      { path: "b.rs" },
      { path: "c.rs", isPinned: false },
    ];
    expect(sortTabsForDisplay(tabs).map((t) => t.path)).toEqual(["a.rs", "b.rs", "c.rs"]);
  });

  it("固定标签排在左侧，且保持固定标签间的相对顺序", () => {
    const tabs = [
      { path: "a.rs" },
      { path: "b.rs", isPinned: true },
      { path: "c.rs" },
      { path: "d.rs", isPinned: true },
      { path: "e.rs" },
    ];
    expect(sortTabsForDisplay(tabs).map((t) => t.path)).toEqual(["b.rs", "d.rs", "a.rs", "c.rs", "e.rs"]);
  });

  it("全部固定时顺序不变", () => {
    const tabs = [
      { path: "a.rs", isPinned: true },
      { path: "b.rs", isPinned: true },
    ];
    expect(sortTabsForDisplay(tabs).map((t) => t.path)).toEqual(["a.rs", "b.rs"]);
  });

  it("空数组返回空数组", () => {
    expect(sortTabsForDisplay([])).toEqual([]);
  });
});
