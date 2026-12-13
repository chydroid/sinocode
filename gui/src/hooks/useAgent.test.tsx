// useAgent 事件监听：config-reloaded 的卸载竞态修复 + session_stats 缓存字段透传。
//
// 两条回归分别锁住 2026-12-13 审计确认的两个 bug：
// 1. `listen()` 的 Promise 在 await 期间组件卸载 → 旧实现 cleanup 时
//    `unlisten` 仍为 null，resolve 后无人注销，Tauri 监听器永久泄漏；
// 2. `session_stats` 分支读 `cache_read_input_tokens`，但事件映射表漏透传
//    → 后端权威缓存命中值永远无法覆盖前端估算。
import { describe, it, expect, beforeEach, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { listen } from "@tauri-apps/api/event";
import { mockInvoke } from "../test/setup";
import { useAgent } from "./useAgent";

describe("useAgent 事件监听", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("监听在 await 期间卸载时必须立即注销，不得泄漏", async () => {
    const unlisten = vi.fn();
    const handlers: Record<string, (e: { payload: unknown }) => void> = {};
    // 让 config-reloaded 的 listen 停在一个挂起的 Promise 上，
    // 复现「卸载发生在 await 期间」的窗口。
    let resolveListen: (fn: () => void) => void;
    const listenPromise = new Promise<() => void>((resolve) => {
      resolveListen = resolve;
    });
    const listenMock = listen as unknown as ReturnType<typeof vi.fn>;
    listenMock.mockImplementation(
      (event: string, handler: (e: { payload: unknown }) => void) => {
        handlers[event] = handler;
        return listenPromise;
      }
    );
    mockInvoke(async () => undefined);

    const { unmount } = renderHook(() => useAgent());
    unmount();
    resolveListen!(unlisten);

    await act(async () => {
      await listenPromise;
    });

    expect(unlisten).toHaveBeenCalled();
    listenMock.mockReset();
    listenMock.mockResolvedValue(() => Promise.resolve());
  });

  it("session_stats 的 cache_read_input_tokens 必须透传进缓存命中统计", async () => {
    const handlers: Record<string, (e: { payload: unknown }) => void> = {};
    const listenMock = listen as unknown as ReturnType<typeof vi.fn>;
    listenMock.mockImplementation((event: string, handler: (e: { payload: unknown }) => void) => {
      handlers[event] = handler;
      return Promise.resolve(() => Promise.resolve());
    });
    mockInvoke(async () => undefined);

    const { result } = renderHook(() => useAgent());

    await act(async () => {
      handlers["agent-event"]({
        payload: {
          event_type: "session_stats",
          session_id: "s1",
          data: { cache_read_input_tokens: 4321 },
        },
      });
      await Promise.resolve();
    });

    expect(result.current.cacheReadTokenCount).toBe(4321);
  });
});
