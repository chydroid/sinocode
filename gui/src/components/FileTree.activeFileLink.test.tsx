import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import FileTree from "./FileTree";
import { toast } from "./Toast";
import { setActiveFileLink } from "../utils/activeFileLink";

vi.mock("./Toast", () => ({ toast: vi.fn() }));

type AgentEventCb = (event: {
  payload: { event_type: string; data: Record<string, unknown> | null };
}) => void;

const ROOT = "D:/proj";

/// 极简虚拟文件系统：目录路径 → 条目列表
function makeFs(dirs: Record<string, Array<{ name: string; is_dir: boolean; path: string }>>) {
  return (cmd: string, args?: unknown) => {
    if (cmd === "get_config") return { project_root: ROOT, recent_projects: [] };
    if (cmd === "list_files") {
      const path = (args as { path?: string } | undefined)?.path ?? "";
      return dirs[path] ?? [];
    }
    return undefined;
  };
}

const file = (path: string) => ({ name: path.split("/").pop()!, is_dir: false, path });
const dir = (path: string) => ({ name: path.split("/").pop()!, is_dir: true, path });

/// 取某一行（文件/目录）的 DOM 节点：名字 span 挂在 role=button 的行内
function rowOf(name: string): HTMLElement {
  const row = screen.getByText(name).closest('[role="button"]');
  if (!row) throw new Error(`找不到文件树行: ${name}`);
  return row as HTMLElement;
}

function isRowActive(name: string): boolean {
  return rowOf(name).getAttribute("data-active-file") === "true";
}

describe("资源管理器与当前文件联动", () => {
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
    // 模块级「当前文件」在用例之间会残留，先清空
    setActiveFileLink(null);
  });

  const setupTree = () => {
    vi.mocked(invoke).mockImplementation(
      makeFs({
        [ROOT]: [dir("D:/proj/src"), dir("D:/proj/docs"), file("D:/proj/README.md")],
        "D:/proj/src": [file("D:/proj/src/run_command.rs"), file("D:/proj/src/main.rs")],
        "D:/proj/docs": [file("D:/proj/docs/guide.md")],
      }) as never
    );
  };

  it("LLM 开始编辑文件时展开其所在目录并高亮该文件", async () => {
    setupTree();
    render(<FileTree />);
    await screen.findByText("src");
    await waitFor(() => expect(agentEventCb).not.toBeNull());

    act(() => {
      agentEventCb!({
        payload: {
          event_type: "tool_call_started",
          data: {
            tool_name: "edit_file",
            arguments: { file_path: "D:/proj/src/run_command.rs" },
          },
        },
      });
    });

    await waitFor(() => expect(screen.getByText("run_command.rs")).toBeInTheDocument());
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "true");
    expect(isRowActive("run_command.rs")).toBe(true);
    expect(isRowActive("main.rs")).toBe(false);
  });

  it("改到另一个目录的文件时，旧目录收起、只展开新文件所在目录", async () => {
    setupTree();
    render(<FileTree />);
    await screen.findByText("src");
    await waitFor(() => expect(agentEventCb).not.toBeNull());

    act(() => {
      agentEventCb!({
        payload: {
          event_type: "tool_call_started",
          data: {
            tool_name: "edit_file",
            arguments: { file_path: "D:/proj/src/run_command.rs" },
          },
        },
      });
    });
    await waitFor(() => expect(screen.getByText("run_command.rs")).toBeInTheDocument());

    act(() => {
      agentEventCb!({
        payload: {
          event_type: "tool_call_started",
          data: {
            tool_name: "write_file",
            arguments: { file_path: "D:/proj/docs/guide.md" },
          },
        },
      });
    });

    await waitFor(() => expect(screen.getByText("guide.md")).toBeInTheDocument());
    // 同一时间只展开一个文件夹：src 已收起
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "false");
    expect(rowOf("docs")).toHaveAttribute("aria-expanded", "true");
    expect(screen.queryByText("run_command.rs")).not.toBeInTheDocument();
    expect(isRowActive("guide.md")).toBe(true);
  });

  it("用户在预览区切换当前文件时，文件树同样展开并高亮", async () => {
    setupTree();
    render(<FileTree />);
    await screen.findByText("docs");

    // Editor 切换标签时通过 activeFileLink 发出信号
    act(() => {
      setActiveFileLink("D:/proj/docs/guide.md");
    });

    await waitFor(() => expect(screen.getByText("guide.md")).toBeInTheDocument());
    expect(rowOf("docs")).toHaveAttribute("aria-expanded", "true");
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "false");
    expect(isRowActive("guide.md")).toBe(true);
  });

  it("嵌套目录只展开目标文件的祖先链，其它顶层目录保持收起", async () => {
    vi.mocked(invoke).mockImplementation(
      makeFs({
        [ROOT]: [dir("D:/proj/src"), dir("D:/proj/docs")],
        "D:/proj/src": [dir("D:/proj/src/components"), file("D:/proj/src/main.rs")],
        "D:/proj/src/components": [dir("D:/proj/src/components/chat")],
        "D:/proj/src/components/chat": [file("D:/proj/src/components/chat/message-item.tsx")],
        "D:/proj/docs": [file("D:/proj/docs/guide.md")],
      }) as never
    );
    render(<FileTree />);
    await screen.findByText("src");

    act(() => {
      setActiveFileLink("D:/proj/src/components/chat/message-item.tsx");
    });

    await waitFor(() =>
      expect(screen.getByText("message-item.tsx")).toBeInTheDocument()
    );
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "true");
    expect(rowOf("components")).toHaveAttribute("aria-expanded", "true");
    expect(rowOf("chat")).toHaveAttribute("aria-expanded", "true");
    expect(rowOf("docs")).toHaveAttribute("aria-expanded", "false");
    expect(isRowActive("message-item.tsx")).toBe(true);
  });

  it("手动点击另一个目录时只保留该目录分支", async () => {
    setupTree();
    render(<FileTree />);
    await screen.findByText("src");
    await waitFor(() => expect(agentEventCb).not.toBeNull());

    act(() => {
      agentEventCb!({
        payload: {
          event_type: "tool_call_started",
          data: {
            tool_name: "edit_file",
            arguments: { file_path: "D:/proj/src/run_command.rs" },
          },
        },
      });
    });
    await waitFor(() => expect(screen.getByText("run_command.rs")).toBeInTheDocument());

    act(() => {
      rowOf("docs").click();
    });

    await waitFor(() => expect(screen.getByText("guide.md")).toBeInTheDocument());
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "false");
    expect(rowOf("docs")).toHaveAttribute("aria-expanded", "true");
  });
});
