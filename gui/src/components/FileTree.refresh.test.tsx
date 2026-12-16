import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import FileTree from "./FileTree";
import { toast } from "./Toast";

vi.mock("./Toast", () => ({ toast: vi.fn() }));

type AgentEventCb = (event: {
  payload: { event_type: string; data: Record<string, unknown> | null };
}) => void;

/**
 * 回归：文件树刷新必须以「后端权威项目根」为准，而不是前端缓存的 rootPath。
 *
 * 事故场景：多窗口 / 从历史项目打开 / 配置热重载后，后端 state.project_root
 * 已切换到新项目，但前端 FileTree 仍持有旧根；agent 文件操作触发的自动刷新用
 * 旧根调 list_files，被后端 validate_path_within_root 判为「逃逸了项目根目录」，
 * 每次文件操作弹一次红色 toast。
 */
describe("FileTree 刷新使用后端权威项目根", () => {
  let agentEventCb: AgentEventCb | null = null;

  beforeEach(() => {
    agentEventCb = null;
    vi.mocked(invoke).mockReset();
    vi.mocked(toast).mockReset();
    vi.mocked(listen).mockReset();
    vi.mocked(listen).mockImplementation(async (event: string, cb: unknown) => {
      if (event === "agent-event") agentEventCb = cb as AgentEventCb;
      return () => Promise.resolve();
    });
  });

  it("agent 文件操作的后台刷新现取 get_config().project_root，不再用陈旧 rootPath", async () => {
    // 前端最初从配置拿到的旧根（事故里的 happy_balloon_quiz）
    let backendRoot = "E:\\develop\\happy_balloon_quiz";
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "get_config") return { project_root: backendRoot, recent_projects: [] };
      if (cmd === "list_files") return [];
      return undefined;
    });

    render(<FileTree />);
    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith("list_files", {
        path: "E:\\develop\\happy_balloon_quiz",
      });
    });
    await waitFor(() => expect(agentEventCb).not.toBeNull());

    // 后端权威根已切换到新项目（用户在另一窗口 / 历史项目打开）
    backendRoot = "E:\\develop\\novel-creator\\novel-writer";
    vi.mocked(invoke).mockClear();

    // agent 完成一次文件编辑，触发后台自动刷新（含 300ms 防抖）
    act(() => {
      agentEventCb!({
        payload: { event_type: "tool_call_finished", data: { tool_name: "edit_file" } },
      });
    });

    await waitFor(
      () => {
        expect(invoke).toHaveBeenCalledWith("list_files", {
          path: "E:\\develop\\novel-creator\\novel-writer",
        });
      },
      { timeout: 2000 }
    );
    // 绝不能再拿陈旧根去校验（这正是「逃逸项目根目录」报错的来源）
    expect(invoke).not.toHaveBeenCalledWith("list_files", {
      path: "E:\\develop\\happy_balloon_quiz",
    });
  });

  it("后台自动刷新失败静默，用户手动点刷新失败仍弹红色提示", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "get_config") return { project_root: "E:\\proj", recent_projects: [] };
      if (cmd === "list_files") {
        return Promise.reject(new Error("路径逃逸了项目根目录（安全限制）"));
      }
      return undefined;
    });

    render(<FileTree />);
    await waitFor(() => expect(agentEventCb).not.toBeNull());
    // 等待初始加载完成（初始加载的 useEffect 有独立的 toast，与本用例无关）
    await waitFor(() => expect(invoke).toHaveBeenCalled());
    await new Promise((r) => setTimeout(r, 50));
    vi.mocked(toast).mockClear();

    // 后台自动刷新失败：不弹「刷新文件树失败」
    act(() => {
      agentEventCb!({
        payload: { event_type: "tool_call_finished", data: { tool_name: "edit_file" } },
      });
    });
    await new Promise((r) => setTimeout(r, 500));
    expect(toast).not.toHaveBeenCalledWith("error", expect.stringContaining("刷新文件树失败"));

    // 手动点刷新按钮：失败仍提示用户
    vi.mocked(toast).mockClear();
    fireEvent.click(screen.getByRole("button", { name: "刷新文件树" }));
    await waitFor(
      () => {
        expect(toast).toHaveBeenCalledWith("error", expect.stringContaining("刷新文件树失败"));
      },
      { timeout: 2000 }
    );
  });
});
