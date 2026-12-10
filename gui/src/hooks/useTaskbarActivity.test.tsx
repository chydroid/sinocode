// 任务栏活动动画接线：Agent 运行态必须同步到 Tauri 命令 set_taskbar_activity。
//
// 命令本身（Windows 原生不确定进度 / macOS、Linux 的扫动线程）在 Rust 侧单测；
// 这里只锁「前端真的会调用」以及「运行/结束两个方向都传对」。
import { describe, it, expect, beforeEach, vi } from "vitest";
import { renderHook } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { mockInvoke } from "../test/setup";
import { useTaskbarActivity } from "./useTaskbarActivity";

const invokeMock = invoke as unknown as ReturnType<typeof vi.fn>;

describe("useTaskbarActivity", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("挂载时清除任务栏动画，运行中启动、结束后再次清除", async () => {
    mockInvoke(async () => undefined);

    const { rerender } = renderHook(
      ({ running }: { running: boolean }) => useTaskbarActivity(running),
      { initialProps: { running: false } }
    );

    expect(invokeMock).toHaveBeenCalledWith("set_taskbar_activity", {
      active: false,
    });

    rerender({ running: true });
    expect(invokeMock).toHaveBeenCalledWith("set_taskbar_activity", {
      active: true,
    });

    rerender({ running: false });
    expect(invokeMock).toHaveBeenLastCalledWith("set_taskbar_activity", {
      active: false,
    });
  });
});
