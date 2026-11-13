import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { renderHook, act } from "@testing-library/react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { useStartupProjectRoot } from "./useStartupProjectRoot";
import { mockInvoke } from "../test/setup";

// Toast 会操作全局 DOM 队列，与本次断言无关
vi.mock("../components/Toast", () => ({ toast: vi.fn() }));

const listenMock = listen as unknown as ReturnType<typeof vi.fn>;
const invokeMock = invoke as unknown as ReturnType<typeof vi.fn>;

type Handler = (event: { payload: string }) => void;

describe("useStartupProjectRoot", () => {
  let handlers: Record<string, Handler>;
  let setConfigCalls: unknown[];

  beforeEach(() => {
    vi.useFakeTimers();
    handlers = {};
    setConfigCalls = [];

    listenMock.mockImplementation(async (name: string, cb: Handler) => {
      handlers[name] = cb;
      return () => {};
    });

    mockInvoke((cmd: string, args?: unknown) => {
      if (cmd === "get_pending_project_root") return null;
      if (cmd === "set_config") setConfigCalls.push(args);
      return undefined;
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
  });

  it("pending 查询命中后写入 project_root 并广播 config-changed", async () => {
    mockInvoke((cmd: string, args?: unknown) => {
      if (cmd === "get_pending_project_root") return "D:/proj/alpha";
      if (cmd === "set_config") setConfigCalls.push(args);
      return undefined;
    });

    const onConfigChanged = vi.fn();
    window.addEventListener("config-changed", onConfigChanged);

    renderHook(() => useStartupProjectRoot());
    await act(async () => {
      await vi.advanceTimersByTimeAsync(900);
    });

    expect(setConfigCalls).toEqual([
      { key: "project_root", value: "D:/proj/alpha" },
    ]);
    expect(onConfigChanged).toHaveBeenCalled();

    window.removeEventListener("config-changed", onConfigChanged);
  });

  it("事件路径与兜底查询命中同一路径时只写一次（幂等）", async () => {
    mockInvoke((cmd: string, args?: unknown) => {
      if (cmd === "get_pending_project_root") return "D:/proj/beta";
      if (cmd === "set_config") setConfigCalls.push(args);
      return undefined;
    });

    renderHook(() => useStartupProjectRoot());
    // 先把 listen 注册的 async IIFE flush 掉，拿到回调
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10);
    });

    await act(async () => {
      handlers["app-start-open-project"]?.({ payload: "D:/proj/beta" });
      handlers["app-start-open-project"]?.({ payload: "D:/proj/beta" });
      await vi.advanceTimersByTimeAsync(10);
    });

    // 事件两次 + 800ms 兜底一次，全部指向同一路径 → 只应产生一次 set_config
    await act(async () => {
      await vi.advanceTimersByTimeAsync(900);
    });

    expect(setConfigCalls).toHaveLength(1);
    expect(setConfigCalls[0]).toEqual({
      key: "project_root",
      value: "D:/proj/beta",
    });
  });

  it("没有 pending 项目时不写配置（普通重启不重置会话）", async () => {
    renderHook(() => useStartupProjectRoot());
    await act(async () => {
      await vi.advanceTimersByTimeAsync(900);
    });

    expect(setConfigCalls).toHaveLength(0);
    expect(invokeMock).toHaveBeenCalledWith("get_pending_project_root");
  });

  it("set_config 失败后允许重试（不会永久卡在已处理状态）", async () => {
    let attempt = 0;
    mockInvoke((cmd: string, args?: unknown) => {
      if (cmd === "get_pending_project_root") return "D:/proj/gamma";
      if (cmd === "set_config") {
        setConfigCalls.push(args);
        attempt += 1;
        if (attempt === 1) throw new Error("boom");
      }
      return undefined;
    });

    renderHook(() => useStartupProjectRoot());
    await act(async () => {
      await vi.advanceTimersByTimeAsync(900);
    });
    // 第一次失败
    expect(setConfigCalls).toHaveLength(1);

    await act(async () => {
      handlers["app-start-open-project"]?.({ payload: "D:/proj/gamma" });
      await vi.advanceTimersByTimeAsync(10);
    });
    // 失败已释放占位，事件重试成功
    expect(setConfigCalls).toHaveLength(2);
  });
});
