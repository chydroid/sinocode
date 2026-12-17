import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, within } from "@testing-library/react";
import { mockInvoke } from "../test/setup";
import { I18nProvider } from "../i18n";
import { ThemeProvider } from "../contexts/ThemeContext";
import { getActiveFileLink, setActiveFileLink } from "../utils/activeFileLink";

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    isMaximized: vi.fn().mockResolvedValue(false),
    onResized: vi.fn().mockResolvedValue(() => {}),
    minimize: vi.fn().mockResolvedValue(undefined),
    toggleMaximize: vi.fn().mockResolvedValue(undefined),
    close: vi.fn().mockResolvedValue(undefined),
    startDragging: vi.fn().mockResolvedValue(undefined),
  }),
}));

vi.mock("@monaco-editor/react", () => ({
  default: () => <div data-testid="monaco-stub" />,
  DiffEditor: () => <div data-testid="monaco-diff-stub" />,
}));

vi.mock("./ChatPanel", () => ({ default: () => null }));
vi.mock("./FileTree", () => ({ default: () => null }));
vi.mock("./Terminal", () => ({ default: () => null }));
vi.mock("./SearchPanel", () => ({ default: () => null }));
vi.mock("./SymbolSearch", () => ({ default: () => null }));
vi.mock("./StatusBar", () => ({ default: () => null }));

import Layout from "./Layout";

if (!window.matchMedia) {
  window.matchMedia = ((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia;
}

function tablist() {
  return screen.getByRole("tablist", { name: "打开的文件标签页" });
}

/// 编辑器 → 资源管理器联动契约：当前标签文件变化时，必须把该路径发布成
/// 「当前文件」信号（FileTree 据此展开唯一目录分支并高亮）。
describe("Editor 当前文件联动资源管理器", () => {
  beforeEach(() => {
    setActiveFileLink(null);
    mockInvoke(async (cmd: string) => {
      if (cmd === "get_config") return { is_second_instance: true, project_root: "C:/p" };
      if (cmd === "read_file") return "content";
      if (cmd === "list_checkpoints" || cmd === "list_sessions") return [];
      if (cmd === "get_version") return "0.0.0-test";
      return undefined;
    });
  });

  it("打开文件与切换标签都会发布当前文件信号", async () => {
    render(
      <ThemeProvider>
        <I18nProvider>
          <Layout />
        </I18nProvider>
      </ThemeProvider>,
    );
    await act(async () => {});

    window.dispatchEvent(new CustomEvent("open-file", { detail: "C:/p/src/a.ts" }));
    await act(async () => {});
    expect(getActiveFileLink()).toBe("C:/p/src/a.ts");

    window.dispatchEvent(new CustomEvent("open-file", { detail: "C:/p/src/deep/b.ts" }));
    await act(async () => {});
    expect(getActiveFileLink()).toBe("C:/p/src/deep/b.ts");

    // 用户点回第一个标签：联动信号跟随当前标签
    const list = tablist();
    const tabA = within(list).getByText("a.ts").closest('[role="tab"]');
    expect(tabA).not.toBeNull();
    await act(async () => {
      (tabA as HTMLElement).click();
    });
    expect(getActiveFileLink()).toBe("C:/p/src/a.ts");
  });

  it("工具类标签页不参与文件联动（不会把工具标识当成文件路径）", async () => {
    render(
      <ThemeProvider>
        <I18nProvider>
          <Layout />
        </I18nProvider>
      </ThemeProvider>,
    );
    await act(async () => {});

    window.dispatchEvent(new CustomEvent("open-file", { detail: "C:/p/src/a.ts" }));
    await act(async () => {});
    expect(getActiveFileLink()).toBe("C:/p/src/a.ts");

    // 打开工具面板标签（GitPanel）后，当前文件保持为最近的真实文件
    window.dispatchEvent(
      new CustomEvent("open-tool-tab", {
        detail: { path: "__tool__git", name: "Git", component: "GitPanel" },
      })
    );
    await act(async () => {});
    expect(getActiveFileLink()).toBe("C:/p/src/a.ts");
  });
});
