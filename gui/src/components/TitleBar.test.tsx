import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, act, within } from "@testing-library/react";

// WindowControls 会在渲染时直接调用 Tauri window API，jsdom 里没有运行时，
// 这里给出最小可用替身；菜单本身与窗口控件无关。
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

vi.mock("@tauri-apps/plugin-shell", () => ({
  open: vi.fn().mockResolvedValue(undefined),
}));

import TitleBar, { formatVersionLabel } from "./TitleBar";

describe("formatVersionLabel", () => {
  it("带 v 前缀的 tag 不再拼出双 v", () => {
    expect(formatVersionLabel("v1.0.585")).toBe("v1.0.585");
    expect(formatVersionLabel("vvv1.0.585")).toBe("v1.0.585");
  });

  it("裸版本号补一个 v，空串保持空", () => {
    expect(formatVersionLabel("1.0.585")).toBe("v1.0.585");
    expect(formatVersionLabel("  v1.0.586  ")).toBe("v1.0.586");
    expect(formatVersionLabel("")).toBe("");
  });
});

function renderTitleBar(overrides: Record<string, unknown> = {}) {
  const props = {
    onToggleFileTree: vi.fn(),
    onToggleChatPanel: vi.fn(),
    onOpenSessionHistory: vi.fn(),
    onOpenPluginManager: vi.fn(),
    onOpenMemoryPanel: vi.fn(),
    onOpenGitPanel: vi.fn(),
    onOpenAgentView: vi.fn(),
    onOpenTaskGraph: vi.fn(),
    onOpenSchedule: vi.fn(),
    onOpenToastHistory: vi.fn(),
    onToggleDiffViewer: vi.fn(),
    onToggleDashboard: vi.fn(),
    onOpenSettings: vi.fn(),
    onToggleFocusMode: vi.fn(),
    fileTreeCollapsed: false,
    chatPanelCollapsed: false,
    diffViewerActive: false,
    focusMode: false,
    projectRoot: "",
    ...overrides,
  };
  render(<TitleBar {...(props as any)} />);
  return props;
}

async function openToolsMenu() {
  fireEvent.click(screen.getByLabelText("工具菜单"));
  return screen.getByRole("menu", { name: "工具" });
}

async function openHelpMenu() {
  fireEvent.click(screen.getByLabelText("帮助菜单"));
  return screen.getByRole("menu", { name: "帮助" });
}

describe("TitleBar 工具/帮助菜单", () => {
  beforeEach(async () => {
    vi.clearAllMocks();
  });

  it("不常用工具按钮已从工具栏移除，设置按钮保留", async () => {
    renderTitleBar();
    await act(async () => {});

    for (const label of [
      "会话历史",
      "插件管理",
      "持久化记忆",
      "Git 面板",
      "切换子智能体视图",
      "切换任务图面板",
      "检查点与 Diff 查看器",
    ]) {
      expect(screen.queryByLabelText(label)).not.toBeInTheDocument();
    }
    expect(screen.getByLabelText("设置")).toBeInTheDocument();
    expect(screen.getByLabelText("工具菜单")).toBeInTheDocument();
  });

  it("工具菜单第一项是仪表盘，最后一项是设置且与其它项分隔", async () => {
    renderTitleBar();
    await act(async () => {});
    const menu = await openToolsMenu();

    const buttons = within(menu).getAllByRole("button");
    expect(buttons[0]).toHaveTextContent("仪表盘");
    expect(buttons[buttons.length - 1]).toHaveTextContent("设置");

    // 设置前有一道分隔线
    const last = menu.lastElementChild!;
    expect(last).toHaveTextContent("设置");
    expect(last.previousElementSibling?.className).toContain("bg-border");

    // 需求里的七个工具都在
    for (const label of [
      "会话历史",
      "插件管理",
      "持久化记忆",
      "Git 面板",
      "子智能体视图",
      "任务图",
      "检查点 & Diff 查看器",
    ]) {
      expect(within(menu).getByText(label)).toBeInTheDocument();
    }
  });

  it("点击工具菜单项会收起菜单并调用对应回调", async () => {
    const props = renderTitleBar();
    await act(async () => {});
    const menu = await openToolsMenu();

    fireEvent.click(within(menu).getByText("仪表盘"));
    expect(props.onToggleDashboard).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("menu", { name: "工具" })).not.toBeInTheDocument();

    const menu2 = await openToolsMenu();
    fireEvent.click(within(menu2).getByText("会话历史"));
    expect(props.onOpenSessionHistory).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("menu", { name: "工具" })).not.toBeInTheDocument();
  });

  it("工具菜单打开设置", async () => {
    const props = renderTitleBar();
    await act(async () => {});
    const menu = await openToolsMenu();
    fireEvent.click(within(menu).getByText("设置"));
    expect(props.onOpenSettings).toHaveBeenCalledTimes(1);
  });

  it("帮助菜单包含提示记录，不再包含仪表盘与设置", async () => {
    const props = renderTitleBar();
    await act(async () => {});
    const menu = await openHelpMenu();

    expect(within(menu).getByText("提示记录")).toBeInTheDocument();
    expect(within(menu).queryByText("仪表盘")).not.toBeInTheDocument();
    expect(within(menu).queryByText("设置")).not.toBeInTheDocument();

    fireEvent.click(within(menu).getByText("提示记录"));
    expect(props.onOpenToastHistory).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("menu", { name: "帮助" })).not.toBeInTheDocument();
  });
});
