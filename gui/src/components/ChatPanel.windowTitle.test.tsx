import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ChatPanel from "./ChatPanel";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";
import type { AgentApi } from "../hooks/useAgent";
import type { SessionDetail } from "../types";

// 捕获前端兜底同步写入的 OS 窗口标题（任务栏窗口名）
const setTitleMock = vi.fn(async (_title: string) => undefined);
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ setTitle: setTitleMock }),
}));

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

function makeSessionDetail(id: string, title: string): SessionDetail {
  return {
    id,
    title,
    createdAt: "2026-11-30T10:00:00Z",
    updatedAt: "2026-11-30T10:00:00Z",
    status: "completed",
    messages: [],
    events: [],
  };
}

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
    setCurrentIteration: vi.fn(),
    setInterruptReason: vi.fn(),
    setTaskSteps: vi.fn(),
    compressContext: vi.fn(async () => undefined),
    submitApproval: vi.fn(async () => undefined),
    submitUserInput: vi.fn(async () => undefined),
    ...overrides,
  } as unknown as AgentApi;
}

describe("ChatPanel 任务栏窗口名 = 当前会话名", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    Element.prototype.scrollIntoView = vi.fn();
    Element.prototype.scrollTo = vi.fn();
    // 恢复两个已打开的标签页；恢复顺序的最后一个成为活动会话 → SESSION_A
    localStorage.setItem(
      "sinocode:openSessions",
      JSON.stringify([SESSION_B, SESSION_A])
    );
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
          return makeSessionDetail(id, id === SESSION_A ? "会话A" : "会话B");
        }
        case "new_session":
          return "sess-new";
        case "switch_session":
          return Promise.resolve(null);
        default:
          return undefined;
      }
    });
  });

  async function renderPanel() {
    const utils = render(
      <I18nProvider>
        <ChatPanel agent={makeAgent()} loadedSession={null} onSessionLoaded={vi.fn()} />
      </I18nProvider>
    );
    await waitFor(() => {
      expect(screen.getByLabelText("会话A")).toBeTruthy();
      expect(screen.getByLabelText("会话B")).toBeTruthy();
    });
    return utils;
  }

  it("启动恢复后窗口名同步为当前会话名", async () => {
    await renderPanel();
    await waitFor(() => {
      expect(setTitleMock).toHaveBeenCalledWith("会话A");
    });
  });

  it("切换会话标签时窗口名跟着变", async () => {
    await renderPanel();
    await waitFor(() => {
      expect(setTitleMock).toHaveBeenCalledWith("会话A");
    });
    setTitleMock.mockClear();
    fireEvent.click(screen.getByLabelText("会话B"));
    await waitFor(() => {
      expect(setTitleMock).toHaveBeenCalledWith("会话B");
    });
  });

  it("新建会话还没有名字时保持原窗口名（占位名不写进任务栏）", async () => {
    await renderPanel();
    await waitFor(() => {
      expect(setTitleMock).toHaveBeenCalledWith("会话A");
    });
    setTitleMock.mockClear();
    // 新建会话按钮（title = chat.new_session_short「新建会话」）
    fireEvent.click(screen.getByTitle("新建会话"));
    await waitFor(() => {
      expect(screen.getByLabelText("新对话")).toBeTruthy();
    });
    // 占位名「新对话」不是会话名：不得触发窗口标题写入
    expect(setTitleMock).not.toHaveBeenCalled();
  });
});