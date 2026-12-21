import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, act, waitFor } from "@testing-library/react";
import { listen } from "@tauri-apps/api/event";
import ChatPanel from "./ChatPanel";
import { I18nProvider } from "../i18n";
import { ThemeProvider } from "../contexts/ThemeContext";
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

const REASONING_LONG = "开头分析根因然后逐步验证修复方案".repeat(6);
const REASONING_SECOND = "第二条思考内容先读文件再改代码".repeat(4);

const SESSION: SessionDetail = {
  id: "sess-thinking",
  title: "思考折叠测试",
  createdAt: "2026-11-30T10:00:00Z",
  updatedAt: "2026-11-30T10:00:00Z",
  status: "completed",
  // 思考内容取自事件流（displayItemsFromMessages 不携带 reasoning）
  messages: [
    { role: "user", content: "帮我修这个 bug" },
    { role: "assistant", content: "已经修复。" },
    { role: "user", content: "再看下另一个文件" },
    { role: "assistant", content: "也看过了。" },
  ],
  events: [
    { type: "user", content: "帮我修这个 bug" },
    { type: "thinking", content: REASONING_LONG },
    { type: "token", content: "已经修复。" },
    { type: "done" },
    { type: "user", content: "再看下另一个文件" },
    { type: "thinking", content: REASONING_SECOND },
    { type: "token", content: "也看过了。" },
    { type: "done" },
  ],
} as unknown as SessionDetail;

function makeAgent(overrides: Partial<AgentApi> = {}): AgentApi {
  return {
    isRunning: false,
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
    ...overrides,
  } as unknown as AgentApi;
}

function emitSlashUi(payload: { action: string; sessionId?: string; title?: string }) {
  const calls = (listen as unknown as ReturnType<typeof vi.fn>).mock.calls;
  const listener = calls.find((c) => c[0] === "slash-ui")?.[1] as
    | ((e: { payload: unknown }) => void)
    | undefined;
  if (!listener) throw new Error("ChatPanel 未注册 slash-ui 监听");
  listener({ payload });
}

describe("ChatPanel 思考内容折叠（Ctrl+T / /thoughts 同源）", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));
    localStorage.setItem(
      "sinocode:openSessions",
      JSON.stringify([SESSION.id]),
    );
    mockInvoke((cmd: string) => {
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
            reasoning_preview_len: 200,
          };
        case "list_sessions":
          return [{ id: SESSION.id, title: SESSION.title, updatedAt: "2026-11-30T10:00:00Z", messageCount: 2 }];
        case "get_session":
          return SESSION;
        case "get_session_changes":
          return { files: [], modifiedCount: 0, addedCount: 0, deletedCount: 0 };
        // 会话标签页/历史提示按后端的近期会话列表推导（loadHistory 等）
        case "list_history_sessions":
        case "get_open_sessions":
        case "get_active_session":
          return ["sess-thinking"];
        case "switch_session":
          return Promise.resolve(null);
        default:
          return undefined;
      }
    });
  });

  async function renderPanel() {
    render(
      <ThemeProvider>
        <I18nProvider>
          <ChatPanel agent={makeAgent()} loadedSession={null} onSessionLoaded={vi.fn()} />
        </I18nProvider>
      </ThemeProvider>,
    );
    await waitFor(() => {
      expect(screen.getByText("也看过了。")).toBeTruthy();
    });
  }

  it("Ctrl+T 事件（sinocode:toggle-thinking）折叠全部思考，再按一次展开", async () => {
    await renderPanel();
    // 默认展开：两条思考正文都可见
    expect(screen.getByText(/开头分析根因/)).toBeTruthy();
    expect(screen.getByText(/第二条思考内容/)).toBeTruthy();

    await act(async () => {
      window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking"));
    });
    // 折叠：每条思考只留一行折叠占位，思考正文从 DOM 移除
    const placeholders = screen.getAllByLabelText("展开此思考过程");
    expect(placeholders).toHaveLength(2);
    expect(placeholders[0].textContent).toContain("已折叠思考");
    expect(screen.getByText("已经修复。")).toBeTruthy();
    expect(screen.getByText("也看过了。")).toBeTruthy();
    expect(screen.queryByText(/开头分析根因/)).toBeNull();
    expect(screen.queryByText(/第二条思考内容/)).toBeNull();

    await act(async () => {
      window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking"));
    });
    expect(screen.getByText(/开头分析根因/)).toBeTruthy();
    expect(screen.getByText(/第二条思考内容/)).toBeTruthy();
    expect(screen.queryByLabelText("展开此思考过程")).toBeNull();
  });

  it("折叠态下鼠标点击某条占位行只展开这一条，点标题收起", async () => {
    await renderPanel();
    await act(async () => {
      window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking"));
    });
    const placeholders = screen.getAllByLabelText("展开此思考过程");
    await act(async () => {
      placeholders[0].click();
    });
    // 只展开第 1 条：第 1 条思考正文回来、标题提示点击收起；第 2 条仍是折叠占位
    expect(screen.getByText(/开头分析根因/)).toBeTruthy();
    expect(screen.queryByText(/第二条思考内容/)).toBeNull();
    expect(screen.getAllByLabelText("展开此思考过程")).toHaveLength(1);
    const collapseBtn = screen.getByLabelText("收起此思考过程");
    await act(async () => {
      collapseBtn.click();
    });
    expect(screen.queryByText(/开头分析根因/)).toBeNull();
    expect(screen.getAllByLabelText("展开此思考过程")).toHaveLength(2);
  });

  it("斜杠命令 /thoughts（slash-ui action=toggle-thinking）与 Ctrl+T 同源", async () => {
    await renderPanel();
    act(() => emitSlashUi({ action: "toggle-thinking" }));
    expect(screen.getAllByLabelText("展开此思考过程")).toHaveLength(2);
    expect(screen.queryByText(/开头分析根因/)).toBeNull();
  });

  it("单条展开后全局切换/清屏事件都会清空单条展开集合", async () => {
    await renderPanel();
    await act(async () => {
      window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking"));
    });
    const placeholders = screen.getAllByLabelText("展开此思考过程");
    await act(async () => {
      placeholders[0].click();
    });
    expect(screen.getByLabelText("收起此思考过程")).toBeTruthy();

    // 全局切换（展开）后单条集合无意义：再折叠回来应回到「全部收起」
    await act(async () => {
      window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking"));
    });
    await act(async () => {
      window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking"));
    });
    expect(screen.queryByLabelText("收起此思考过程")).toBeNull();
    expect(screen.getAllByLabelText("展开此思考过程")).toHaveLength(2);

    // 单独点开一条后收到清屏/回滚事件：回到全部收起
    await act(async () => {
      screen.getAllByLabelText("展开此思考过程")[1].click();
    });
    expect(screen.getByLabelText("收起此思考过程")).toBeTruthy();
    await act(async () => {
      window.dispatchEvent(new CustomEvent("sinocode:clear-chat"));
    });
    expect(screen.queryByLabelText("收起此思考过程")).toBeNull();
    expect(screen.getAllByLabelText("展开此思考过程")).toHaveLength(2);
  });
});
