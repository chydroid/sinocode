import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import FileTree from "./FileTree";
import { toast } from "./Toast";

vi.mock("./Toast", () => ({ toast: vi.fn() }));

/**
 * 回归：新建文件前的同名查重必须大小写无关（bug-audit-2026-12-20 E）。
 *
 * 事故场景：Windows / macOS 文件系统大小写不敏感，`README.md` 与 `readme.md`
 * 是同一个文件。旧实现用大小写敏感比较，`readme.md` 通过查重后走 write_file
 * 裸写覆盖，用户的 README 被静默清空。
 */
describe("FileTree 新建文件同名查重大小写无关", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
    vi.mocked(toast).mockReset();
    vi.mocked(listen).mockReset();
    vi.mocked(listen).mockImplementation(async () => () => Promise.resolve());
  });

  const setup = async (entries: Array<{ name: string; is_dir: boolean }>) => {
    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === "get_config")
        return { project_root: "E:\\proj", recent_projects: [] };
      if (cmd === "list_files") {
        const p = (args as { path?: string } | undefined)?.path ?? "";
        if (p === "E:\\proj") return entries;
        return [];
      }
      return undefined;
    });

    render(<FileTree />);
    await waitFor(() => expect(invoke).toHaveBeenCalled());
  };

  it("新建 readme.md 不得覆盖已存在的 README.md", async () => {
    await setup([{ name: "README.md", is_dir: false }]);

    fireEvent.click(screen.getByRole("button", { name: "新建文件" }));
    const input = await screen.findByPlaceholderText("文件名");
    fireEvent.change(input, { target: { value: "readme.md" } });
    fireEvent.click(screen.getByRole("button", { name: "创建" }));

    await waitFor(() => {
      expect(toast).toHaveBeenCalledWith(
        "error",
        expect.stringContaining("已存在")
      );
    });
    // 关键：绝不能落到 write_file（后端是裸写覆盖）
    expect(invoke).not.toHaveBeenCalledWith(
      "write_file",
      expect.anything()
    );
  });

  it("同名文件夹不算文件冲突，不阻断创建", async () => {
    await setup([{ name: "docs", is_dir: true }]);

    fireEvent.click(screen.getByRole("button", { name: "新建文件" }));
    const input = await screen.findByPlaceholderText("文件名");
    fireEvent.change(input, { target: { value: "docs" } });
    fireEvent.click(screen.getByRole("button", { name: "创建" }));

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith(
        "write_file",
        expect.objectContaining({ path: expect.stringContaining("docs") })
      );
    });
    expect(toast).not.toHaveBeenCalledWith(
      "error",
      expect.stringContaining("已存在")
    );
  });
});