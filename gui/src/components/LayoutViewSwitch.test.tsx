// 回归测试：中间区域视图切换（Editor / 仪表盘 / Diff 查看器）
//
// 事故背景：Editor 曾被条件渲染（dashboardVisible / diffViewerVisible 时卸载），
// 而 open-tool-tab 等 window 事件监听长在 Editor 内部。于是「打开 Diff 查看器后
// 再点会话历史」时：Layout 先把 diffViewerVisible 置 false 并同步派发 open-tool-tab，
// 此刻 Editor 尚未重挂载、无人监听，事件静默丢失——表现为只关掉了 Diff、目标面板
// 没打开。修复后 Editor 常驻挂载，仅用 CSS 切换显隐。
//
// 这里 mock 掉重型子组件（Monaco / ChatPanel / 文件树等），只保留真实的
// Layout + TitleBar + Editor 事件接线，验证「点了就有反应」这条契约。
import { describe, it, expect, vi, beforeEach } from "vitest";
import { useEffect } from "react";
import { render, screen, fireEvent, act, within, waitFor } from "@testing-library/react";
import { I18nProvider } from "../i18n";
import { ThemeProvider } from "../contexts/ThemeContext";
import { mockInvoke } from "../test/setup";
import { invoke } from "@tauri-apps/api/core";

// jsdom 没有 matchMedia（ThemeProvider 初始化需要）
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

// WindowControls / TitleBar 直接调用 Tauri window API，jsdom 无运行时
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

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn().mockResolvedValue(null),
}));

// Monaco 编辑器与 Diff 视图替换为空壳（本测试只关心 Tab 栏与事件接线）
vi.mock("@monaco-editor/react", () => ({
  default: () => <div data-testid="monaco-stub" />,
  DiffEditor: () => <div data-testid="monaco-diff-stub" />,
}));

// 重型面板桩：保留可识别文本，便于断言"哪个视图可见"。
// chatPanelMounts 记录挂载次数：折叠 AI 面板若走条件卸载会 +1，
// 「常驻挂载」契约要求它始终为 1。
const { chatPanelMounts } = vi.hoisted(() => ({
  chatPanelMounts: { count: 0 },
}));
vi.mock("./ChatPanel", () => ({
  default: () => {
    useEffect(() => {
      chatPanelMounts.count += 1;
    }, []);
    return <div data-testid="chat-panel-stub" />;
  },
}));
vi.mock("./FileTree", () => ({
  default: () => <div data-testid="file-tree-stub" />,
}));
vi.mock("./Terminal", () => ({
  default: () => <div data-testid="terminal-stub" />,
}));
vi.mock("./SearchPanel", () => ({
  default: () => null,
}));
vi.mock("./SymbolSearch", () => ({
  default: () => null,
}));
vi.mock("./Dashboard", () => ({
  default: () => <div data-testid="dashboard-stub">项目仪表盘</div>,
}));
vi.mock("./StatusBar", () => ({
  default: () => null,
}));

import Layout from "./Layout";

// DiffViewer 不 mock：真实组件挂载即调用 list_checkpoints，
// mockInvoke 返回 []，渲染出「暂无检查点」，用它作为 Diff 视图可见的标记。

function renderLayout() {
  return render(
    <ThemeProvider>
      <I18nProvider>
        <Layout />
      </I18nProvider>
    </ThemeProvider>
  );
}

async function openToolsMenu() {
  fireEvent.click(screen.getByLabelText("工具菜单"));
  return screen.getByRole("menu", { name: "工具" });
}

/** Editor 常驻挂载的标记：文件 Tab 栏（role=tablist）始终在 DOM 中 */
function editorTablist() {
  return screen.getByRole("tablist", { name: "打开的文件标签页" });
}

/** 判断某元素是否处于「CSS 隐藏」包装层内（invisible / hidden） */
function isCssHidden(el: HTMLElement): boolean {
  let node: HTMLElement | null = el;
  while (node) {
    if (
      node.classList.contains("invisible") ||
      node.classList.contains("hidden")
    ) {
      return true;
    }
    node = node.parentElement;
  }
  return false;
}

describe("Layout 中间区域视图切换（Diff 查看器 ↔ 工具 Tab）", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    chatPanelMounts.count = 0;
    // get_config 返回二实例标记，跳过启动期会话恢复；其余命令给空数据。
    // 必须返回 Promise：部分调用点直接 .catch()
    mockInvoke(async (cmd: string) => {
      switch (cmd) {
        case "get_config":
          return { is_second_instance: true, project_root: "" };
        case "list_checkpoints":
          return [];
        case "list_sessions":
        case "list_all_sessions":
        case "search_sessions":
        case "list_plugins":
        case "list_installed_packages":
          return [];
        case "get_version":
          return "0.0.0-test";
        default:
          return undefined;
      }
    });
  });

  it("挂载即把 Agent 运行状态接到任务栏动画命令", async () => {
    renderLayout();
    await act(async () => {});

    // 接线点：Layout 使用 useTaskbarActivity(agent.isRunning)；挂载时先下发 false，
    // 运行中翻转为 true（翻转路径由 useTaskbarActivity.test.tsx 覆盖）。
    const invokeMock = invoke as unknown as ReturnType<typeof vi.fn>;
    expect(
      invokeMock.mock.calls.some(
        ([cmd, args]) =>
          cmd === "set_taskbar_activity" &&
          (args as { active?: boolean } | undefined)?.active === false
      )
    ).toBe(true);
  });

  it("打开 Diff 查看器后，Editor 仍挂载（事件监听不丢失）", async () => {
    renderLayout();
    await act(async () => {});

    const menu = await openToolsMenu();
    fireEvent.click(within(menu).getByText("检查点 & Diff 查看器"));
    await act(async () => {});

    // Diff 视图可见
    expect(await screen.findByText("暂无检查点")).toBeInTheDocument();
    // Editor 没有被卸载，只是 CSS 隐藏
    const tablist = editorTablist();
    expect(tablist).toBeInTheDocument();
    expect(isCssHidden(tablist)).toBe(true);
  });

  it("Diff 查看器打开时点「会话历史」：关掉 Diff 且会话历史 Tab 真正打开", async () => {
    renderLayout();
    await act(async () => {});

    // 1. 打开 Diff 查看器
    const menu1 = await openToolsMenu();
    fireEvent.click(within(menu1).getByText("检查点 & Diff 查看器"));
    await act(async () => {});
    expect(await screen.findByText("暂无检查点")).toBeInTheDocument();

    // 2. 再点「会话历史」——事故场景：此前这里只关掉 Diff，Tab 不出现
    const menu2 = await openToolsMenu();
    fireEvent.click(within(menu2).getByText("会话历史"));
    await act(async () => {});

    // Diff 视图已关闭
    expect(screen.queryByText("暂无检查点")).not.toBeInTheDocument();
    // Editor 可见，且「会话历史」工具 Tab 已创建并激活
    const tablist = editorTablist();
    expect(isCssHidden(tablist)).toBe(false);
    const toolTab = await within(tablist).findByText("会话历史");
    expect(toolTab.closest("[aria-selected]")).toHaveAttribute(
      "aria-selected",
      "true"
    );
  });

  it("Diff 查看器打开时按 Ctrl+Shift+E：同样能打开会话历史", async () => {
    renderLayout();
    await act(async () => {});

    const menu = await openToolsMenu();
    fireEvent.click(within(menu).getByText("检查点 & Diff 查看器"));
    await act(async () => {});
    expect(await screen.findByText("暂无检查点")).toBeInTheDocument();

    fireEvent.keyDown(window, { key: "E", ctrlKey: true, shiftKey: true });
    await act(async () => {});

    expect(screen.queryByText("暂无检查点")).not.toBeInTheDocument();
    const tablist = editorTablist();
    const toolTab = await within(tablist).findByText("会话历史");
    expect(toolTab.closest("[aria-selected]")).toHaveAttribute(
      "aria-selected",
      "true"
    );
  });

  it("符号搜索快捷键改为 Ctrl+Shift+O，Ctrl+T 由 useHotkeys 接管派发思考开关", async () => {
    renderLayout();
    await act(async () => {});

    // Ctrl+Shift+O 打开符号搜索输入框（SymbolSearch 真实组件不被 mock 时才会出现；
    // 本测试 mock 了 SymbolSearch 为 null，改为验证事件接线：Layout 监听 keydown 后
    // 展示状态切换无异常）
    const event = new KeyboardEvent("keydown", {
      key: "o",
      code: "KeyO",
      ctrlKey: true,
      shiftKey: true,
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(event);
    await act(async () => {});
    expect(event.defaultPrevented).toBe(true);

    // 回归点：withDefaults:false 下 Ctrl+T 必须在 Layout 显式挂 handler，否则
    // useHotkeys 第 101 行 `if (!handler && !isCustom && !withDefaults) continue`
    // 直接跳过——出厂默认键位失灵。修复后命中 handler 会 preventDefault 并派发
    // sinocode:toggle-thinking；Layout 的硬编码监听不再把它当符号搜索。
    const toggleThinking = vi.fn();
    window.addEventListener("sinocode:toggle-thinking", toggleThinking);
    const ctrlT = new KeyboardEvent("keydown", {
      key: "t",
      code: "KeyT",
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(ctrlT);
    await act(async () => {});
    window.removeEventListener("sinocode:toggle-thinking", toggleThinking);
    expect(ctrlT.defaultPrevented).toBe(true);
    expect(toggleThinking).toHaveBeenCalledTimes(1);
  });

  it("仪表盘打开时点「插件管理」：关掉仪表盘且插件管理 Tab 打开", async () => {
    renderLayout();
    await act(async () => {});

    const menu1 = await openToolsMenu();
    fireEvent.click(within(menu1).getByText("仪表盘"));
    await act(async () => {});
    expect(screen.getByTestId("dashboard-stub")).toBeInTheDocument();

    const menu2 = await openToolsMenu();
    fireEvent.click(within(menu2).getByText("插件管理"));
    await act(async () => {});

    expect(screen.queryByTestId("dashboard-stub")).not.toBeInTheDocument();
    const tablist = editorTablist();
    expect(isCssHidden(tablist)).toBe(false);
    const toolTab = await within(tablist).findByText("插件管理");
    expect(toolTab.closest("[aria-selected]")).toHaveAttribute(
      "aria-selected",
      "true"
    );
  });

  it("仪表盘包装层 z-[55]：盖过 TODO 条所在的 Toast 容器（z-50），但低于标题栏菜单（z-60）", async () => {
    renderLayout();
    await act(async () => {});

    const menu = await openToolsMenu();
    fireEvent.click(within(menu).getByText("仪表盘"));
    await act(async () => {});

    const wrapper = screen.getByTestId("dashboard-stub").parentElement!;
    // ToastContainer 是 `fixed z-50`（TODO 条的 z-[80] 被困在其堆叠上下文内，
    // 根层级只有 50），仪表盘必须 >50 才能盖住它；标题栏下拉菜单 z-[60]
    // 必须仍高于仪表盘，否则仪表盘打开时帮助菜单被压住、无法点「返回编辑器」。
    expect(wrapper.className).toContain("z-[55]");
    const z = Number(/z-\[(\d+)\]/.exec(wrapper.className)?.[1]);
    expect(z).toBeGreaterThan(50);
    expect(z).toBeLessThan(60);
  });

  it("隐藏 AI 面板再展开：ChatPanel 不卸载（折叠只是 CSS 隐藏）", async () => {
    renderLayout();
    await act(async () => {});

    const stub = screen.getByTestId("chat-panel-stub");
    expect(chatPanelMounts.count).toBe(1);
    expect(isCssHidden(stub)).toBe(false);

    // 折叠：条件卸载会让 ChatPanel 内部会话态（含默认标签 "default" 的
    // 对话，它不在 OPEN_SESSIONS_KEY 持久化名单里）丢失——事故场景
    fireEvent.click(screen.getByLabelText("隐藏 AI 面板"));
    await act(async () => {});
    expect(screen.getByTestId("chat-panel-stub")).toBe(stub);
    expect(chatPanelMounts.count).toBe(1);
    expect(isCssHidden(stub)).toBe(true);

    // 展开：同一实例直接可见，内容不丢
    fireEvent.click(screen.getByLabelText("显示 AI 面板"));
    await act(async () => {});
    expect(screen.getByTestId("chat-panel-stub")).toBe(stub);
    expect(chatPanelMounts.count).toBe(1);
    expect(isCssHidden(stub)).toBe(false);
  });

  it("折叠 AI 面板期间打开工具 Tab 再展开：ChatPanel 全程同一实例", async () => {
    renderLayout();
    await act(async () => {});

    const stub = screen.getByTestId("chat-panel-stub");
    fireEvent.click(screen.getByLabelText("隐藏 AI 面板"));
    await act(async () => {});
    expect(isCssHidden(stub)).toBe(true);

    // 折叠态打开中间区域的工具 Tab，再展开 AI 面板：
    // ChatPanel 是同一实例，未经历卸载重挂（会话内容不丢）
    const menu = await openToolsMenu();
    fireEvent.click(within(menu).getByText("会话历史"));
    await act(async () => {});
    await within(editorTablist()).findByText("会话历史");
    expect(chatPanelMounts.count).toBe(1);
    expect(isCssHidden(stub)).toBe(true);

    fireEvent.click(screen.getByLabelText("显示 AI 面板"));
    await act(async () => {});
    expect(chatPanelMounts.count).toBe(1);
    expect(screen.getByTestId("chat-panel-stub")).toBe(stub);
    expect(isCssHidden(stub)).toBe(false);
  });

  it("工具 Tab 打开后再开 Diff 查看器、再关 Diff：工具 Tab 状态保留", async () => {
    renderLayout();
    await act(async () => {});

    // 先开会话历史
    const menu1 = await openToolsMenu();
    fireEvent.click(within(menu1).getByText("会话历史"));
    await act(async () => {});
    await within(editorTablist()).findByText("会话历史");

    // 开 Diff（Editor 隐藏但未卸载）
    const menu2 = await openToolsMenu();
    fireEvent.click(within(menu2).getByText("检查点 & Diff 查看器"));
    await act(async () => {});
    expect(await screen.findByText("暂无检查点")).toBeInTheDocument();

    // 再点一次 Diff 菜单（此时文案是「关闭检查点 & Diff 查看器」）→ 回到 Editor
    const menu3 = await openToolsMenu();
    fireEvent.click(within(menu3).getByText("关闭检查点 & Diff 查看器"));
    await act(async () => {});

    expect(screen.queryByText("暂无检查点")).not.toBeInTheDocument();
    // 会话历史 Tab 仍在且保持激活（不丢状态）
    await waitFor(() => {
      const toolTab = within(editorTablist()).getByText("会话历史");
      expect(toolTab.closest("[aria-selected]")).toHaveAttribute(
        "aria-selected",
        "true"
      );
    });
  });
});
