import { describe, it, expect, vi } from "vitest";
import { renderHook } from "@testing-library/react";
import { useHotkeys } from "./useHotkeys";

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
