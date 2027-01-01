import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { renderHook, act, waitFor } from "@testing-library/react";
import { useSessions } from "./useSessions";
import { mockInvoke } from "../test/setup";
import type { SessionMetadata } from "../types";

const mockSessions: SessionMetadata[] = [
  {
    id: "session-1",
    title: "第一会话",
    createdAt: "2026-07-01T09:00:00Z",
    updatedAt: "2026-07-01T10:00:00Z",
    status: "active",
    messageCount: 5,
    model: "deepseek-chat",
  },
  {
    id: "session-2",
    title: "第二会话",
    createdAt: "2026-07-02T09:00:00Z",
    updatedAt: "2026-07-02T10:00:00Z",
    status: "active",
    messageCount: 3,
    model: "claude-sonnet-4",
  },
];

describe("useSessions", () => {
  beforeEach(() => {
    mockInvoke((cmd: string, args?: unknown) => {
      if (cmd === "list_sessions") return Promise.resolve(mockSessions);
      if (cmd === "delete_session") return Promise.resolve(undefined);
      if (cmd === "search_sessions") return Promise.resolve([mockSessions[0]]);
      if (cmd === "get_session") {
        // branchSession 内部会先调用 branch_session 再调用 get_session 与 loadSessions
        const id = ((args as Record<string, unknown> | undefined)?.id as string) || "session-1";
        return Promise.resolve({ id, messages: [] });
      }
      if (cmd === "export_session") return Promise.resolve("exported content");
      if (cmd === "branch_session") return Promise.resolve("new-branch-id");
      return Promise.resolve(undefined);
    });
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("loadSessions 调用 invoke(list_sessions) 并填充 sessions", async () => {
    const { result } = renderHook(() => useSessions());
    await act(async () => {
      await result.current.loadSessions();
    });
    expect(result.current.sessions).toHaveLength(2);
    expect(result.current.sessions[0].id).toBe("session-1");
    expect(result.current.isLoading).toBe(false);
  });

  // v1.0.442：scope 决定后端命令 —— 这是两个历史入口行为分流的依据，
  // 必须钉死，否则改错命令会导致「工具栏看全部」失效或「下拉又混入别的项目」。
  it("scope=current（默认）走 list_sessions，保持按项目隔离", async () => {
    const spy = vi.fn();
    mockInvoke((cmd: string) => {
      spy(cmd);
      return Promise.resolve(mockSessions);
    });
    const { result } = renderHook(() => useSessions());
    await act(async () => {
      await result.current.loadSessions();
    });
    expect(spy).toHaveBeenCalledWith("list_sessions");
    expect(spy).not.toHaveBeenCalledWith("list_all_sessions");
  });

  it("scope=all 走 list_all_sessions，返回跨项目会话", async () => {
    const spy = vi.fn();
    const crossProject: SessionMetadata[] = [
      {
        ...mockSessions[0],
        id: "session-other-project",
        projectFolder: "csip-php",
      },
      { ...mockSessions[1], projectFolder: "novel_reader" },
    ];
    mockInvoke((cmd: string) => {
      spy(cmd);
      if (cmd === "list_all_sessions") return Promise.resolve(crossProject);
      return Promise.resolve([]);
    });
    const { result } = renderHook(() => useSessions("all"));
    await act(async () => {
      await result.current.loadSessions();
    });
    expect(spy).toHaveBeenCalledWith("list_all_sessions");
    expect(result.current.sessions).toHaveLength(2);
    // 项目文件夹名要透传到前端，供列表渲染前缀
    expect(result.current.sessions[0].projectFolder).toBe("csip-php");
  });

  it("loadSessions 失败时不崩溃且 isLoading 归位", async () => {
    mockInvoke(() => Promise.reject(new Error("网络错误")));
    const { result } = renderHook(() => useSessions());
    await act(async () => {
      await result.current.loadSessions();
    });
    expect(result.current.isLoading).toBe(false);
    expect(result.current.sessions).toHaveLength(0);
  });

  it("deleteSession 调用 invoke(delete_session) 并从列表移除", async () => {
    const { result } = renderHook(() => useSessions());
    await act(async () => {
      await result.current.loadSessions();
    });
    expect(result.current.sessions).toHaveLength(2);

    let success = false;
    await act(async () => {
      success = await result.current.deleteSession("session-1");
    });
    expect(success).toBe(true);
    expect(result.current.sessions).toHaveLength(1);
    expect(result.current.sessions.find((s) => s.id === "session-1")).toBeUndefined();
  });

  it("deleteSession 失败时返回 false", async () => {
    mockInvoke(() => Promise.reject(new Error("删除失败")));
    const { result } = renderHook(() => useSessions());
    let success = true;
    await act(async () => {
      success = await result.current.deleteSession("nonexistent");
    });
    expect(success).toBe(false);
  });

  it("setSearchQuery 触发搜索防抖（300ms 后填充 searchResults）", async () => {
    const { result } = renderHook(() => useSessions());
    act(() => {
      result.current.setSearchQuery("第一");
    });
    expect(result.current.isSearching).toBe(false);
    await waitFor(() => {
      expect(result.current.searchResults).toHaveLength(1);
      expect(result.current.searchResults[0].title).toBe("第一会话");
    }, { timeout: 2000 });
  });

  it("空搜索关键词清空搜索结果", async () => {
    const { result } = renderHook(() => useSessions());
    act(() => {
      result.current.setSearchQuery("第一");
    });
    await waitFor(() => {
      expect(result.current.searchResults).toHaveLength(1);
    }, { timeout: 2000 });
    act(() => {
      result.current.setSearchQuery("");
    });
    await waitFor(() => {
      expect(result.current.searchResults).toHaveLength(0);
    });
  });

  // 回归：清空搜索关键词后，先前在途的搜索请求即使晚到也不得回填旧结果。
  it("清空搜索关键词后在途请求返回旧结果不覆盖已清空状态", async () => {
    let resolveSearch: ((v: SessionMetadata[]) => void) | null = null;
    mockInvoke((cmd: string) => {
      if (cmd === "search_sessions") {
        return new Promise<SessionMetadata[]>((resolve) => {
          resolveSearch = resolve;
        });
      }
      return Promise.resolve([]);
    });
    const { result } = renderHook(() => useSessions());
    act(() => {
      result.current.setSearchQuery("第一");
    });
    // 等待防抖触发、请求进入在途（resolveSearch 被赋值）
    await waitFor(() => {
      expect(resolveSearch).not.toBeNull();
    }, { timeout: 2000 });
    // 清空关键词，使在途请求作废
    act(() => {
      result.current.setSearchQuery("");
    });
    // 旧请求晚到并 resolve
    await act(async () => {
      resolveSearch!([mockSessions[0]]);
    });
    // 结果应保持清空，不被旧请求覆盖
    expect(result.current.searchResults).toHaveLength(0);
  });

  it("branchSession 调用 invoke(branch_session) 并返回新 ID", async () => {
    const { result } = renderHook(() => useSessions());
    await act(async () => {
      await result.current.loadSessions();
    });
    expect(result.current.sessions).toHaveLength(2);

    let newId: string | null = null;
    await act(async () => {
      newId = await result.current.branchSession("session-1");
    });
    expect(newId).toBe("new-branch-id");
    // branchSession 内部会调用 loadSessions 刷新列表
    await waitFor(() => {
      expect(result.current.sessions).toHaveLength(2);
    });
  });

  it("branchSession 失败时返回 null", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "list_sessions") return Promise.resolve(mockSessions);
      if (cmd === "branch_session") return Promise.reject(new Error("分支失败"));
      return Promise.resolve(undefined);
    });
    const { result } = renderHook(() => useSessions());
    await act(async () => {
      await result.current.loadSessions();
    });

    let newId: string | null = "placeholder";
    await act(async () => {
      newId = await result.current.branchSession("session-1");
    });
    expect(newId).toBeNull();
  });

  it("并发 loadSessions 的旧响应不得覆盖新列表", async () => {
    // 回归：loadSessions 无请求序号，切换 scope 时旧响应晚到会盖掉新结果。
    let resolveOld: ((v: SessionMetadata[]) => void) | null = null;
    let call = 0;
    mockInvoke((cmd: string) => {
      if (cmd === "list_sessions") {
        call += 1;
        if (call === 1) {
          return new Promise<SessionMetadata[]>((resolve) => {
            resolveOld = resolve;
          });
        }
        return Promise.resolve(mockSessions);
      }
      return Promise.resolve(undefined);
    });

    const { result } = renderHook(() => useSessions());

    // 第一次加载在途
    act(() => {
      void result.current.loadSessions();
    });
    await waitFor(() => {
      expect(resolveOld).not.toBeNull();
    });

    // 第二次加载先完成，列表为新值
    await act(async () => {
      await result.current.loadSessions();
    });
    expect(result.current.sessions).toHaveLength(2);

    // 旧响应晚到，不得覆盖
    await act(async () => {
      resolveOld!([]);
    });
    expect(result.current.sessions).toHaveLength(2);
  });
});
