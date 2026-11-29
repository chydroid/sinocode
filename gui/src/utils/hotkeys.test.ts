import { describe, it, expect } from "vitest";
import { HOTKEY_ACTIONS, HOTKEY_GROUPS } from "./hotkeys";

describe("终端快捷键分组", () => {
  it("terminal.toggle 是终端分组的第一项，默认键位不变", () => {
    const terminalActions = HOTKEY_ACTIONS.filter((a) => a.group === "terminal");
    expect(terminalActions[0]?.id).toBe("terminal.toggle");
    expect(terminalActions[0]?.default).toBe("Ctrl+`");
  });

  it("terminal.toggle 不再出现在搜索导航分组中", () => {
    const nav = HOTKEY_ACTIONS.filter((a) => a.group === "navigation");
    expect(nav.some((a) => a.id === "terminal.toggle")).toBe(false);
    expect(HOTKEY_GROUPS.some((g) => g.key === "terminal")).toBe(true);
  });
});
