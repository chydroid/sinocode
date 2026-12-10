import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import FileTree from "./FileTree";
import { toast } from "./Toast";

vi.mock("./Toast", () => ({ toast: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

// 契约：两个「打开项目」入口口径一致——
// 本实例项目根为空 → set_config 在本实例打开；
// 项目根非空 → launch_new_window 三分支（SAME_PROCESS/FOCUSED/LAUNCHED），
// 不覆盖当前实例的项目根。
describe("FileTree 打开项目文件夹", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
    vi.mocked(open).mockReset();
    vi.mocked(toast).mockReset();
  });

  const setupInvoke = (projectRoot: string, launchResult = "LAUNCHED") => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "get_config") return { project_root: projectRoot, recent_projects: [] };
      if (cmd === "list_files") return [];
      if (cmd === "launch_new_window") return launchResult;
      return undefined;
    });
  };

  it("项目根为空时在本实例打开（set_config，不开新窗口）", async () => {
    setupInvoke("");
    vi.mocked(open).mockResolvedValue("D:/new-project");
    render(<FileTree />);
    await screen.findByText("请打开项目文件夹");

    fireEvent.click(screen.getByRole("button", { name: "打开项目" }));

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith("set_config", {
        key: "project_root",
        value: "D:/new-project",
      });
    });
    expect(invoke).not.toHaveBeenCalledWith("launch_new_window", expect.anything());
  });

  it("项目根非空时走 launch_new_window 新实例打开，不改本实例项目根", async () => {
    setupInvoke("D:/current");
    vi.mocked(open).mockResolvedValue("D:/other-project");
    render(<FileTree />);
    await screen.findByTitle("D:/current");

    fireEvent.click(screen.getByRole("button", { name: "打开项目" }));

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith("launch_new_window", {
        projectPath: "D:/other-project",
      });
    });
    expect(invoke).not.toHaveBeenCalledWith("set_config", expect.anything());
    expect(toast).toHaveBeenCalledWith("success", "已在新窗口中打开该项目", 2000);
  });

  it("所选文件夹即当前项目时提示 SAME_PROCESS，不重复打开", async () => {
    setupInvoke("D:/current", "SAME_PROCESS");
    vi.mocked(open).mockResolvedValue("D:/current");
    render(<FileTree />);
    await screen.findByTitle("D:/current");

    fireEvent.click(screen.getByRole("button", { name: "打开项目" }));

    await waitFor(() => {
      expect(toast).toHaveBeenCalledWith("warning", "本项目已经在当前窗口中打开", 3000);
    });
    expect(invoke).not.toHaveBeenCalledWith("set_config", expect.anything());
  });
});
