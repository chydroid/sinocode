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

const file = (path: string) => ({
  name: path.split(/[\\/]/).pop()!,
  is_dir: false,
  path,
});
const dir = (path: string) => ({
  name: path.split(/[\\/]/).pop()!,
  is_dir: true,
  path,
});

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

  it("项目根之外的文件（其它项目 / 目录）不展开、不残留高亮", async () => {
    setupTree();
    render(<FileTree />);
    await screen.findByText("src");
    await waitFor(() => expect(agentEventCb).not.toBeNull());

    // 先在本项目内建立联动，确认高亮正常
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
    await waitFor(() => expect(isRowActive("run_command.rs")).toBe(true));

    // LLM 改到另一个项目里的文件：本项目的树不能展开别的目录，也不能留着旧高亮
    act(() => {
      agentEventCb!({
        payload: {
          event_type: "tool_call_started",
          data: {
            tool_name: "edit_file",
            arguments: { file_path: "E:/other-project/src/elsewhere.rs" },
          },
        },
      });
    });
    await waitFor(() => expect(screen.queryByText("run_command.rs")).not.toBeInTheDocument());
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "false");
    expect(rowOf("docs")).toHaveAttribute("aria-expanded", "false");
    expect(screen.getAllByRole("button").some((el) => el.getAttribute("data-active-file") === "true"))
      .toBe(false);
    // 也不应为了根外文件去拉它的目录
    expect(invoke).not.toHaveBeenCalledWith("list_files", { path: "E:/other-project/src" });
  });

  it("编辑区切到项目根外的文件时同样不展开", async () => {
    setupTree();
    render(<FileTree />);
    await screen.findByText("src");

    act(() => {
      setActiveFileLink("C:/outside/config.toml");
    });

    await new Promise((r) => setTimeout(r, 50));
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "false");
    expect(invoke).not.toHaveBeenCalledWith("list_files", { path: "C:/outside" });
  });

  it("文件树隐藏（卸载）期间不展开，重新显示时才补齐当前文件", async () => {
    setupTree();
    const { unmount } = render(<FileTree />);
    await screen.findByText("src");
    await waitFor(() => expect(agentEventCb).not.toBeNull());

    // 隐藏文件树 = Layout 不再渲染 <FileTree/>（不是 CSS 隐藏）
    unmount();
    vi.mocked(invoke).mockClear();

    // 隐藏期间 LLM 改文件：仍会更新「当前文件」信号，但没有任何树在工作
    act(() => {
      setActiveFileLink("D:/proj/docs/guide.md");
    });
    await new Promise((r) => setTimeout(r, 50));
    expect(invoke).not.toHaveBeenCalledWith("list_files", { path: "D:/proj/docs" });

    // 重新显示：挂载时从信号补齐，展开唯一分支并高亮
    render(<FileTree />);
    await screen.findByText("docs");
    await waitFor(() => expect(screen.getByText("guide.md")).toBeInTheDocument());
    expect(rowOf("docs")).toHaveAttribute("aria-expanded", "true");
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "false");
    expect(isRowActive("guide.md")).toBe(true);
  });

  it("后端返回反斜杠路径（Windows）时同样能展开并高亮", async () => {
    // 真实后端 entry.path() 在 Windows 上是 `D:\proj\src`，与前端拼出的
    // `D:/proj/src` 字节不同；展开集合必须存后端原始路径，否则 has() 恒为假。
    const dirs: Record<string, Array<{ name: string; is_dir: boolean; path: string }>> = {
      "D:\\proj": [
        dir("D:\\proj\\src"),
        dir("D:\\proj\\docs"),
        file("D:\\proj\\README.md"),
      ],
      "D:\\proj\\src": [file("D:\\proj\\src\\run_command.rs")],
      "D:\\proj\\docs": [file("D:\\proj\\docs\\guide.md")],
    };
    vi.mocked(invoke).mockImplementation(((cmd: string, args?: unknown) => {
      if (cmd === "get_config") return { project_root: ROOT, recent_projects: [] };
      if (cmd === "list_files") {
        const path = (args as { path?: string } | undefined)?.path ?? "";
        // 后端接受任一分隔符：查表时统一成反斜杠键
        return dirs[path.replace(/\//g, "\\")] ?? [];
      }
      return undefined;
    }) as never);

    render(<FileTree />);
    await screen.findByText("src");

    act(() => {
      setActiveFileLink("D:/proj/src/run_command.rs");
    });

    await waitFor(() => expect(screen.getByText("run_command.rs")).toBeInTheDocument());
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "true");
    expect(isRowActive("run_command.rs")).toBe(true);
  });

  it("后端返回 Windows verbatim 路径时，普通路径与 verbatim 路径都能展开并高亮", async () => {
    // 真实后端 list_files 经 validate_path_within_root canonicalize 后，
    // entry.path() 在 Windows 上是 `\\?\D:\proj\src`（带 verbatim 前缀），
    // 而项目根 / 编辑器标签可能是普通路径。两者必须归一化成同一个比较键。
    const dirs: Record<string, Array<{ name: string; is_dir: boolean; path: string }>> = {
      "D:/proj": [
        dir("\\\\?\\D:\\proj\\src"),
        dir("\\\\?\\D:\\proj\\docs"),
      ],
      "\\\\?\\D:\\proj\\src": [file("\\\\?\\D:\\proj\\src\\run_command.rs")],
      "\\\\?\\D:\\proj\\docs": [file("\\\\?\\D:\\proj\\docs\\guide.md")],
    };
    vi.mocked(invoke).mockImplementation(((cmd: string, args?: unknown) => {
      if (cmd === "get_config") return { project_root: ROOT, recent_projects: [] };
      if (cmd === "list_files") {
        const path = (args as { path?: string } | undefined)?.path ?? "";
        return dirs[path] ?? [];
      }
      return undefined;
    }) as never);

    render(<FileTree />);
    await screen.findByText("src");

    act(() => {
      setActiveFileLink("D:/proj/src/run_command.rs");
    });

    await waitFor(() => expect(screen.getByText("run_command.rs")).toBeInTheDocument());
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "true");
    expect(isRowActive("run_command.rs")).toBe(true);

    // 从文件树点击文件时编辑器标签带的就是 verbatim 路径
    act(() => {
      setActiveFileLink("\\\\?\\D:\\proj\\docs\\guide.md");
    });
    await waitFor(() => expect(screen.getByText("guide.md")).toBeInTheDocument());
    expect(rowOf("docs")).toHaveAttribute("aria-expanded", "true");
    expect(rowOf("src")).toHaveAttribute("aria-expanded", "false");
    expect(isRowActive("guide.md")).toBe(true);
  });

  it("目标目录尚未创建时仍展开已存在的祖先目录", async () => {
    // src 已存在、src/newdir 还没有：不能因为叶子目录缺失就整体丢弃展开集合，
    // 否则 src 也会被收起，用户看不到任何上下文。
    vi.mocked(invoke).mockImplementation(
      makeFs({
        [ROOT]: [dir("D:/proj/src"), dir("D:/proj/docs")],
        "D:/proj/src": [file("D:/proj/src/main.rs")],
        "D:/proj/docs": [file("D:/proj/docs/guide.md")],
      }) as never
    );
    render(<FileTree />);
    await screen.findByText("src");

    act(() => {
      setActiveFileLink("D:/proj/src/newdir/brand_new.rs");
    });

    await waitFor(() => expect(rowOf("src")).toHaveAttribute("aria-expanded", "true"));
    expect(rowOf("docs")).toHaveAttribute("aria-expanded", "false");
  });

  it("LLM 新建的文件在树刷新后仍能高亮（刷新后重放联动）", async () => {
    let hasNewFile = false;
    vi.mocked(invoke).mockImplementation(((cmd: string, args?: unknown) => {
      if (cmd === "get_config") return { project_root: ROOT, recent_projects: [] };
      if (cmd === "list_files") {
        const path = (args as { path?: string } | undefined)?.path ?? "";
        if (path === ROOT) return [dir("D:/proj/src")];
        if (path === "D:/proj/src") {
          return hasNewFile
            ? [file("D:/proj/src/brand_new.rs")]
            : [file("D:/proj/src/main.rs")];
        }
        return [];
      }
      return undefined;
    }) as never);

    render(<FileTree />);
    await screen.findByText("src");
    await waitFor(() => expect(agentEventCb).not.toBeNull());

    // LLM 开始创建新文件：此时树里还没有它
    act(() => {
      agentEventCb!({
        payload: {
          event_type: "tool_call_started",
          data: {
            tool_name: "write_file",
            arguments: { file_path: "D:/proj/src/brand_new.rs" },
          },
        },
      });
    });
    await waitFor(() => expect(rowOf("src")).toHaveAttribute("aria-expanded", "true"));

    // 写盘完成 → 树刷新后文件出现，联动被重放，新文件行高亮
    hasNewFile = true;
    act(() => {
      agentEventCb!({
        payload: { event_type: "tool_call_finished", data: { tool_name: "edit_file" } },
      });
    });

    await waitFor(
      () => expect(screen.getByText("brand_new.rs")).toBeInTheDocument(),
      { timeout: 3000 }
    );
    await waitFor(() => expect(isRowActive("brand_new.rs")).toBe(true), { timeout: 3000 });
  });
});
