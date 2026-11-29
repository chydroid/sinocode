import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, act } from "@testing-library/react";
import { useState } from "react";
import Terminal from "./Terminal";

/** 模拟 Layout：Terminal 条件挂载，草稿由常驻父组件在内存中持有。 */
function Harness({ visible }: { visible: boolean }) {
  const [draft, setDraft] = useState("");
  return (
    <div>
      {visible && (
        <Terminal
          onClose={() => {}}
          input={draft}
          onInputChange={setDraft}
        />
      )}
    </div>
  );
}

describe("Terminal 输入草稿", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("关闭再打开时输入内容仍在，但不写入 localStorage", async () => {
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    const { rerender } = render(<Harness visible={true} />);
    // get_version 是异步 invoke，等它结算后再断言，避免 act 警告
    await act(async () => {
      await Promise.resolve();
    });

    const input = screen.getByPlaceholderText(/输入命令/) as HTMLTextAreaElement;
    fireEvent.change(input, { target: { value: "echo hello" } });
    expect(input.value).toBe("echo hello");

    // 关闭：Terminal 卸载；重开：父组件内存中的草稿回填
    await act(async () => {
      rerender(<Harness visible={false} />);
      rerender(<Harness visible={true} />);
      await Promise.resolve();
    });
    const reopened = screen.getByPlaceholderText(/输入命令/) as HTMLTextAreaElement;
    expect(reopened.value).toBe("echo hello");

    expect(
      setItem.mock.calls.some(([key]) => String(key).includes("terminal"))
    ).toBe(false);
    setItem.mockRestore();
  });
});
