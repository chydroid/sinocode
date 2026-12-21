import { describe, it, expect, vi, beforeEach } from "vitest";
import { renderHook } from "@testing-library/react";
import { useHotkeys } from "./useHotkeys";
import { HOTKEY_ACTIONS, effectiveChord, findConflicts, loadHotkeys } from "../utils/hotkeys";

describe("终端快捷键", () => {
  it("Ctrl+` 在 TEXTAREA 聚焦时也能触发 handler（可关可开）", () => {
    const handler = vi.fn();
    renderHook(() =>
      useHotkeys({
        withDefaults: false,
        handlers: { "terminal.toggle": handler },
      })
    );

    const textarea = document.createElement("textarea");
    document.body.appendChild(textarea);
    textarea.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "`",
        code: "Backquote",
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      })
    );
    expect(handler).toHaveBeenCalledTimes(1);
    textarea.remove();
  });
});

describe("思考内容折叠快捷键（Ctrl+T，与 TUI 同源）", () => {
  beforeEach(() => {
    localStorage.clear();
    window.dispatchEvent(new CustomEvent("sinocode:hotkeys-changed"));
  });

  const pressCtrlT = (target: EventTarget = window) =>
    target.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "t",
        code: "KeyT",
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      })
    );

  it("旧配置迁移只清旧默认 search.symbols=Ctrl+T，用户自行改绑的符号搜索值不动", () => {
    // 用户把 search.symbols 改成了别的键：迁移不得碰它（更不能把用户自定义删掉）
    localStorage.setItem(
      "sinocode.guiHotkeys",
      JSON.stringify({ "search.symbols": "Ctrl+Alt+O", "chat.toggleProcess": "Ctrl+Alt+." }),
    );
    renderHook(() => useHotkeys({ withDefaults: true }));
    const saved = loadHotkeys();
    expect(saved["search.symbols"]).toBe("Ctrl+Alt+O");
    expect(saved["chat.toggleProcess"]).toBe("Ctrl+Alt+.");
  });

  it("Ctrl+T 默认绑定到 chat.toggleThinking，且不再被任何其它动作占用", () => {
    const action = HOTKEY_ACTIONS.find((a) => a.id === "chat.toggleThinking");
    expect(action).toBeDefined();
    expect(action?.default).toBe("Ctrl+T");

    const defaultBindings = {};
    const owners = HOTKEY_ACTIONS.filter(
      (a) => effectiveChord(a, defaultBindings)?.toUpperCase() === "CTRL+T",
    ).map((a) => a.id);
    expect(owners).toEqual(["chat.toggleThinking"]);
    expect(findConflicts(defaultBindings).size).toBe(0);
  });

  it("工作区符号搜索已让位，默认改为 Ctrl+Shift+O", () => {
    const action = HOTKEY_ACTIONS.find((a) => a.id === "search.symbols");
    expect(action?.default).toBe("Ctrl+Shift+O");
  });

  it("按下 Ctrl+T（含输入框聚焦）触发 sinocode:toggle-thinking 事件", () => {
    const onToggle = vi.fn();
    window.addEventListener("sinocode:toggle-thinking", onToggle);
    renderHook(() => useHotkeys({ withDefaults: true }));

    pressCtrlT(window);
    expect(onToggle).toHaveBeenCalledTimes(1);

    // 输入框聚焦时 Ctrl+T 同样生效（带修饰键不受 typing 守卫拦截）
    const textarea = document.createElement("textarea");
    document.body.appendChild(textarea);
    textarea.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "t",
        code: "KeyT",
        ctrlKey: true,
        bubbles: true,
        cancelable: true,
      })
    );
    expect(onToggle).toHaveBeenCalledTimes(2);
    textarea.remove();
    window.removeEventListener("sinocode:toggle-thinking", onToggle);
  });

  it("旧 gui_hotkeys 里的 search.symbols=Ctrl+T 会被迁移掉，升级后 Ctrl+T 仍归思考开关", () => {
    // 模拟老版本保存过 gui_hotkeys（存了旧默认 search.symbols=Ctrl+T）
    localStorage.setItem(
      "sinocode.guiHotkeys",
      JSON.stringify({ "search.symbols": "Ctrl+T", "chat.toggleProcess": "Ctrl+Alt+." }),
    );
    const onToggle = vi.fn();
    window.addEventListener("sinocode:toggle-thinking", onToggle);
    renderHook(() => useHotkeys({ withDefaults: true }));

    // 旧默认值被迁移掉，其它自定义保留
    const saved = loadHotkeys();
    expect(saved["search.symbols"]).toBeUndefined();
    expect(saved["chat.toggleProcess"]).toBe("Ctrl+Alt+.");

    // 按 Ctrl+T 派发的是思考开关，而不是被 search.symbols 抢走
    pressCtrlT(window);
    expect(onToggle).toHaveBeenCalledTimes(1);
    window.removeEventListener("sinocode:toggle-thinking", onToggle);
  });

  it("自定义改绑后 Ctrl+T 仍只派发思考开关（默认键位有效）", () => {
    // 模拟用户在设置页把 chat.toggleProcess 改到了别的键：不得抢走 Ctrl+T
    localStorage.setItem(
      "sinocode.guiHotkeys",
      JSON.stringify({ "chat.toggleProcess": "Ctrl+Alt+." }),
    );
    const bindings = loadHotkeys();
    const toggleThinking = HOTKEY_ACTIONS.find((a) => a.id === "chat.toggleThinking")!;
    const toggleProcess = HOTKEY_ACTIONS.find((a) => a.id === "chat.toggleProcess")!;
    expect(effectiveChord(toggleThinking, bindings)).toBe("Ctrl+T");
    expect(effectiveChord(toggleProcess, bindings)).toBe("Ctrl+Alt+.");
    expect(effectiveChord(toggleThinking, {})).toBe("Ctrl+T");
  });
});
