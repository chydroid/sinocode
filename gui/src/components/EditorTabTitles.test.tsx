import { describe, expect, it, vi } from "vitest";
import { render, screen, within, act } from "@testing-library/react";
import { mockInvoke } from "../test/setup";
import { I18nProvider } from "../i18n";
import { ThemeProvider } from "../contexts/ThemeContext";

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

function editorTablist() {
  return screen.getByRole("tablist", { name: "打开的文件标签页" });
}

describe("Editor 重名标签消歧接线", () => {
  it("打开两个同名 lib.rs 后显示父目录后缀", async () => {
    mockInvoke(async (cmd: string) => {
      if (cmd === "get_config") return { is_second_instance: true, project_root: "C:/p" };
      if (cmd === "read_file") return "content";
      if (cmd === "list_checkpoints" || cmd === "list_sessions") return [];
      if (cmd === "get_version") return "0.0.0-test";
      return undefined;
    });

    render(
      <ThemeProvider>
        <I18nProvider>
          <Layout />
        </I18nProvider>
      </ThemeProvider>,
    );
    await act(async () => {});

    window.dispatchEvent(new CustomEvent("open-file", { detail: "C:/p/crates/ide-lsp/src/lib.rs" }));
    window.dispatchEvent(new CustomEvent("open-file", { detail: "C:/p/crates/ide-vcs/src/lib.rs" }));
    await act(async () => {});

    const tablist = editorTablist();
    expect(await within(tablist).findByText("lib.rs — ide-lsp")).toBeInTheDocument();
    expect(within(tablist).getByText("lib.rs — ide-vcs")).toBeInTheDocument();
    expect(within(tablist).getByRole("button", { name: "关闭标签页 lib.rs — ide-lsp" })).toBeInTheDocument();
  });
});
