// 会话标签右键「归档本对话 / 归档本对话左侧的全部对话」：
// 1. 归档写入后端标记（archive_session），并关闭对应标签；
// 2. 归档不删除会话 —— 仍可在对话历史中查到并重新加载（后端侧保证）；
// 3. 正在跑 LLM 的对话不能归档，且不显示「归档本对话」菜单项。
import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ChatPanel from "./ChatPanel";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";
import type { AgentApi } from "../hooks/useAgent";
import type { SessionDetail } from "../types";

// jsdom 下 Virtuoso 无法测量视口高度；用最小实现保证 ChatPanel 正常挂载。
vi.mock("react-virtuoso", () => ({
  Virtuoso: ({ data, itemContent }: never) => (
    <div data-testid="virtuoso">
      {Array.isArray(data)
        ? (data as unknown[]).map((item, i) => (
            <div key={i}>
              {(itemContent as ((i: number, item: unknown) => React.ReactNode))(i, item)}
            </div>
          ))
        : null}
    </div>
  ),
}));

const SESSION_A = "sess-A";
const SESSION_B = "sess-B";
const SESSION_C = "sess-C";

function makeSessionDetail(id: string, title: string): SessionDetail {
  return {
    id,
    title,
    createdAt: "2026-12-14T10:00:00Z",
    updatedAt: "2026-12-14T10:00:00Z",
    status: "Completed",
    messages: [],
    events: [],
  };
}

function makeAgent(isRunning = false): AgentApi {
  return {
    isRunning,
    events: [],
    droppedEventCount: 0,
    tokenCount: 0,
    inputTokenCount: 0,
    outputTokenCount: 0,
    cacheReadTokenCount: 0,
    cost: 0,
    contextUsage: 0,
    contextCapacity: 300000,
    currentIteration: 0,
    maxIterations: 200,
    taskSteps: { steps: [], current: 0 },
    modelName: "",
    toolCallCount: 0,
    interruptReason: null,
    activeReview: null,
    sendMessage: vi.fn(async () => undefined),
    clearEvents: vi.fn(),
    resetRunning: vi.fn(),
    setTokenCount: vi.fn(),
    setContextUsage: vi.fn(),
    setContextCapacity: vi.fn(),
    setCurrentIteration: vi.fn(),
    setInterruptReason: vi.fn(),
    setTaskSteps: vi.fn(),
    compressContext: vi.fn(async () => undefined),
    submitApproval: vi.fn(async () => undefined),
    submitUserInput: vi.fn(async () => undefined),
  } as unknown as AgentApi;
}

interface ArchiveCall {
  sessionId: string;
  archived: boolean;
}

function panelTree(
  agent: AgentApi,
  loadedSession: SessionDetail | null,
  onSessionLoaded: () => void
) {
  return (
    <I18nProvider>
      <ChatPanel
        agent={agent}
        loadedSession={loadedSession}
        onSessionLoaded={onSessionLoaded}
      />
    </I18nProvider>
  );
}

function renderPanel(opts: {
  agent: AgentApi;
  loadedSession: SessionDetail | null;
  onSessionLoaded: () => void;
}) {
  const view = render(panelTree(opts.agent, opts.loadedSession, opts.onSessionLoaded));
  // 真实 Layout 在 applyLoadedSession 走完后会清空 loadedSession；测试同样清空，
  // 否则切换标签时 effect 会按旧 loadedSession 把会话重新加载回来。
  const rerenderWith = (loaded: SessionDetail | null) =>
    view.rerender(panelTree(opts.agent, loaded, opts.onSessionLoaded));
  return { view, rerenderWith };
}

async function waitTabs(labels: string[]) {
  await waitFor(() => {
    for (const label of labels) {
      expect(screen.getByLabelText(label)).toBeTruthy();
    }
  });
}

describe("ChatPanel 标签归档", () => {
  let archiveCalls: ArchiveCall[];

  beforeEach(() => {
    vi.clearAllMocks();
    archiveCalls = [];
    localStorage.clear();
    Element.prototype.scrollIntoView = vi.fn();
    Element.prototype.scrollTo = vi.fn();
    localStorage.setItem(
      "sinocode:openSessions",
      JSON.stringify([SESSION_A, SESSION_B, SESSION_C])
    );
    localStorage.setItem("sinocode:lastProjectRoot", "D:/develop/sinocode");
    mockInvoke((cmd: string, args?: unknown) => {
      switch (cmd) {
        case "list_available_models":
          return ["gpt-4o"];
        case "list_configured_providers":
          return [
            {
              name: "openai",
              provider_type: "openai",
              model: "gpt-4o",
              available_models: ["gpt-4o"],
              is_active: true,
            },
          ];
        case "get_config":
          return {
            project_root: "D:/develop/sinocode",
            default_model: "gpt-4o",
            default_provider: "openai",
            language: "zh-CN",
            max_iterations: 200,
          };
        case "list_sessions":
          return [];
        case "get_session": {
          const id = (args as { id: string }).id;
          const titles: Record<string, string> = {
            [SESSION_A]: "会话A",
            [SESSION_B]: "会话B",
            [SESSION_C]: "会话C",
          };
          if (!titles[id]) throw new Error(`unknown session ${id}`);
          return makeSessionDetail(id, titles[id]);
        }
        case "archive_session": {
          archiveCalls.push(args as ArchiveCall);
          return null;
        }
        case "new_session":
          return "sess-new";
        case "switch_session":
        case "resume_session":
          return Promise.resolve(null);
        default:
          return undefined;
      }
    });
  });

  it("归档本对话：写后端标记并关闭该标签，其他标签不受影响", async () => {
    const onSessionLoaded = vi.fn();
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_C, "会话C"),
      onSessionLoaded,
    });
    await waitTabs(["会话A", "会话B", "会话C"]);
    rerenderWith(null);

    // 清空加载阶段可能产生的 switch/archive 记录，只看右键操作本身
    archiveCalls = [];
    fireEvent.contextMenu(screen.getByLabelText("会话B"));
    expect(screen.getByText("归档本对话")).toBeTruthy();
    fireEvent.click(screen.getByText("归档本对话"));

    await waitFor(() => {
      expect(archiveCalls).toEqual([{ sessionId: SESSION_B, archived: true }]);
      expect(screen.queryByLabelText("会话B")).toBeNull();
    });
    // 其余标签仍在，活动标签仍是 C
    expect(screen.getByLabelText("会话A")).toBeTruthy();
    expect(screen.getByLabelText("会话C")).toBeTruthy();
    expect(screen.getByLabelText("会话C").getAttribute("aria-selected")).toBe("true");
  });

  it("归档本对话左侧的全部对话：只归档左侧标签", async () => {
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_C, "会话C"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话A", "会话B", "会话C"]);
    rerenderWith(null);

    archiveCalls = [];
    fireEvent.contextMenu(screen.getByLabelText("会话C"));
    // 左侧是 A、B 两个可归档标签
    const leftItem = screen.getByText("归档本对话左侧的全部对话（2）");
    fireEvent.click(leftItem);

    await waitFor(() => {
      expect(archiveCalls.map((c) => c.sessionId).sort()).toEqual(
        [SESSION_A, SESSION_B].sort()
      );
      expect(screen.queryByLabelText("会话A")).toBeNull();
      expect(screen.queryByLabelText("会话B")).toBeNull();
    });
    expect(screen.getByLabelText("会话C")).toBeTruthy();
  });

  it("归档当前活动标签后切到左侧相邻标签", async () => {
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_C, "会话C"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话A", "会话B", "会话C"]);
    rerenderWith(null);

    archiveCalls = [];
    fireEvent.contextMenu(screen.getByLabelText("会话C"));
    fireEvent.click(screen.getByText("归档本对话"));

    await waitFor(() => {
      expect(screen.queryByLabelText("会话C")).toBeNull();
    });
    // C 左侧最近的剩余标签是 B
    await waitFor(() => {
      expect(screen.getByLabelText("会话B").getAttribute("aria-selected")).toBe("true");
    });
  });

  it("正在跑 LLM 的对话不显示归档项，其左侧仍可批量归档", async () => {
    renderPanel({
      agent: makeAgent(true),
      loadedSession: makeSessionDetail(SESSION_B, "会话B"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话A", "会话B"]);

    fireEvent.contextMenu(screen.getByLabelText("会话B"));
    // 运行中的对话：不出现「归档本对话」
    expect(screen.queryByText("归档本对话")).toBeNull();
    // 左侧 A 没有在运行，仍可批量归档
    expect(screen.getByText("归档本对话左侧的全部对话（1）")).toBeTruthy();
  });

  it("只剩一个标签时归档会补一个空白会话", async () => {
    localStorage.setItem("sinocode:openSessions", JSON.stringify([SESSION_B]));
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_B, "会话B"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话B"]);
    rerenderWith(null);

    archiveCalls = [];
    fireEvent.contextMenu(screen.getByLabelText("会话B"));
    fireEvent.click(screen.getByText("归档本对话"));

    await waitFor(() => {
      expect(archiveCalls).toEqual([{ sessionId: SESSION_B, archived: true }]);
      expect(screen.queryByLabelText("会话B")).toBeNull();
      // 全部归档后补一个空白会话，界面不会没有标签可用
      expect(screen.getByLabelText("新对话")).toBeTruthy();
    });
  });

  it("对话历史仍列出已归档会话，并标出「已归档」", async () => {
    // 历史下拉的数据源换成「含一条已归档会话」的列表
    mockInvoke((cmd: string, args?: unknown) => {
      switch (cmd) {
        case "get_config":
          return {
            project_root: "D:/develop/sinocode",
            default_model: "gpt-4o",
            default_provider: "openai",
            language: "zh-CN",
            max_iterations: 200,
          };
        case "list_available_models":
          return ["gpt-4o"];
        case "list_configured_providers":
          return [
            {
              name: "openai",
              provider_type: "openai",
              model: "gpt-4o",
              available_models: ["gpt-4o"],
              is_active: true,
            },
          ];
        case "list_sessions":
          return [
            {
              id: SESSION_B,
              title: "已归档的会话",
              createdAt: "2026-12-14T10:00:00Z",
              updatedAt: "2026-12-14T10:00:00Z",
              status: "Completed",
              messageCount: 3,
              model: "gpt-4o",
              projectFolder: "sinocode",
              archived: true,
            },
          ];
        case "get_session":
          return makeSessionDetail(SESSION_B, "已归档的会话");
        case "switch_session":
        case "resume_session":
          return Promise.resolve(null);
        case "archive_session":
          archiveCalls.push(args as ArchiveCall);
          return null;
        default:
          return undefined;
      }
    });

    renderPanel({
      agent: makeAgent(),
      loadedSession: null,
      onSessionLoaded: vi.fn(),
    });

    fireEvent.click(await screen.findByLabelText("对话历史"));
    // 已归档会话仍出现在历史下拉里，并带「已归档」标记
    expect(await screen.findByText("已归档的会话")).toBeTruthy();
    expect(screen.getByText("已归档")).toBeTruthy();
  });

  it("归档最左侧的活动标签后切到右侧相邻标签", async () => {
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_A, "会话A"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话A", "会话B", "会话C"]);
    rerenderWith(null);

    archiveCalls = [];
    fireEvent.contextMenu(screen.getByLabelText("会话A"));
    fireEvent.click(screen.getByText("归档本对话"));

    await waitFor(() => {
      expect(screen.queryByLabelText("会话A")).toBeNull();
      expect(screen.getByLabelText("会话B").getAttribute("aria-selected")).toBe("true");
    });
  });

  it("归档进行中并发新建的标签不被陈旧快照回滚", async () => {
    // 归档循环跨 await：期间用户新建标签（函数式 setSessions 追加）。
    // 旧实现用点击时的陈旧 sessions 快照整体覆盖，会把并发新建的标签丢掉；
    // 修复后归档收尾走函数式过滤，只移除被归档标签，保留并发更新。
    let resolveArchive: (v: unknown) => void = () => {};
    const archiveGate = new Promise((res) => {
      resolveArchive = res;
    });
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_C, "会话C"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话A", "会话B", "会话C"]);
    rerenderWith(null);

    mockInvoke((cmd: string) => {
      if (cmd === "archive_session") return archiveGate;
      if (cmd === "new_session") return Promise.resolve("sess-new");
      if (cmd === "switch_session") return Promise.resolve(null);
      return Promise.resolve(undefined);
    });
    fireEvent.contextMenu(screen.getByLabelText("会话B"));
    fireEvent.click(screen.getByText("归档本对话"));
    // 归档尚未完成时并发新建标签
    window.dispatchEvent(new Event("sinocode:new-session"));
    await waitFor(() => {
      expect(screen.getByLabelText("新对话")).toBeTruthy();
    });
    resolveArchive(null);
    await waitFor(() => {
      expect(screen.queryByLabelText("会话B")).toBeNull();
    });
    // 并发新建的标签仍在
    expect(screen.getByLabelText("新对话")).toBeTruthy();
  });

  it("右键菜单样式与标题栏菜单一致：紧凑字号/图标、归档与导出间有分隔线、关闭会话在最下面一项", async () => {
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_C, "会话C"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话A", "会话B", "会话C"]);
    rerenderWith(null);

    fireEvent.contextMenu(screen.getByLabelText("会话B"));
    const menu = screen.getByRole("menu");
    // 与 TitleBar 的 MenuItem 一致：text-xs 菜单项、w-3.5 图标
    const archiveItem = screen.getByText("归档本对话");
    expect(archiveItem.className).toContain("text-xs");
    expect(archiveItem.querySelector("svg")?.getAttribute("class") ?? "").toContain("w-3.5");
    const exportHtml = screen.getByText("导出为 HTML");
    expect(exportHtml.className).toContain("text-xs");
    // 分隔线：归档与导出之间恰好一条（上方归档、下方导出）
    const dividers = Array.from(menu.children).filter(
      (el) => el.tagName === "DIV" && el.className.includes("h-px")
    );
    expect(dividers).toHaveLength(2);
    expect(
      archiveItem.compareDocumentPosition(dividers[0]) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy();
    expect(
      dividers[0].compareDocumentPosition(exportHtml) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy();
    // 关闭会话固定为菜单最后一项，且位于导出菜单之下
    const closeItem = screen.getByText("关闭会话");
    expect(menu.lastElementChild).toBe(closeItem);
    expect(
      exportHtml.compareDocumentPosition(closeItem) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy();
  });

  it("关闭会话：点击最后一项后移除标签，仅剩一个标签时不显示", async () => {
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_C, "会话C"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话A", "会话B", "会话C"]);
    rerenderWith(null);

    fireEvent.contextMenu(screen.getByLabelText("会话B"));
    fireEvent.click(screen.getByText("关闭会话"));
    await waitFor(() => {
      expect(screen.queryByLabelText("会话B")).toBeNull();
    });
    expect(screen.getByLabelText("会话A")).toBeTruthy();
    expect(screen.getByLabelText("会话C")).toBeTruthy();
  });

  it("只剩一个标签时右键菜单不显示关闭会话", async () => {
    localStorage.setItem("sinocode:openSessions", JSON.stringify([SESSION_B]));
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_B, "会话B"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话B"]);
    rerenderWith(null);

    fireEvent.contextMenu(screen.getByLabelText("会话B"));
    expect(screen.queryByText("关闭会话")).toBeNull();
  });

  it("右键菜单层级高于 TODO 进度条：菜单 z-[60] > Toast 容器根层级 z-50", async () => {
    const { rerenderWith } = renderPanel({
      agent: makeAgent(),
      loadedSession: makeSessionDetail(SESSION_C, "会话C"),
      onSessionLoaded: vi.fn(),
    });
    await waitTabs(["会话A", "会话B", "会话C"]);
    rerenderWith(null);

    fireEvent.contextMenu(screen.getByLabelText("会话B"));
    const menu = screen
      .getByText("归档本对话")
      .closest("div[class*='fixed']") as HTMLElement;
    // TODO 进度条所在的 ToastContainer 是 `fixed z-50`（其内部 z-[80] 被困在
    // 该堆叠上下文内，根层级只有 50）；菜单必须 >50 才不被它遮挡。
    expect(menu.className).toContain("z-[60]");
    // 点击遮罩在菜单之下、TODO 条（z-50）与仪表盘包装层（z-[55]）之上
    const overlay = menu.previousElementSibling as HTMLElement;
    expect(overlay.className).toContain("fixed inset-0 z-[59]");
  });
});
