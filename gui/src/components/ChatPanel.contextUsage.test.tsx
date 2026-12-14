// Ctx（上下文占用）是会话级状态：
// 1. 打开不同会话要显示该会话自己最后一次推理的占用（切回旧会话不得显示 0%）；
// 2. 只有新建会话才是 0%。
// 旧实现在切标签时 clearEvents() 把 Ctx 清零且不恢复，等同于所有旧会话都显示 0%。
import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ChatPanel from "./ChatPanel";
import { I18nProvider } from "../i18n";
import { ThemeProvider } from "../contexts/ThemeContext";
import { mockInvoke } from "../test/setup";
import type { AgentApi, AgentStreamEvent } from "../hooks/useAgent";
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

function makeSessionDetail(
  id: string,
  title: string,
  ratio: number,
  capacity = 200000
): SessionDetail {
  const events: AgentStreamEvent[] = [
    {
      type: "inference_complete",
      content: "完成",
      has_tool_calls: false,
      context_usage_ratio: ratio,
      context_capacity: capacity,
    },
  ];
  return {
    id,
    title,
    createdAt: "2026-12-14T10:00:00Z",
    updatedAt: "2026-12-14T10:00:00Z",
    status: "completed",
    messages: [],
    events,
    tokenCount: 1000,
  };
}

function makeAgent() {
  const state = { contextUsage: 0, contextCapacity: null as number | null };
  const setContextUsage = vi.fn((v: number) => {
    state.contextUsage = v;
  });
  const setContextCapacity = vi.fn((v: number | null) => {
    state.contextCapacity = v;
  });
  const agent = {
    isRunning: false,
    events: [],
    droppedEventCount: 0,
    tokenCount: 0,
    inputTokenCount: 0,
    outputTokenCount: 0,
    cacheReadTokenCount: 0,
    cost: 0,
    contextUsage: 0,
    contextCapacity: null,
    currentIteration: 0,
    maxIterations: 200,
    taskSteps: { steps: [], current: 0 },
    modelName: "",
    toolCallCount: 0,
    interruptReason: null,
    activeReview: null,
    sendMessage: vi.fn(async () => "sess-A"),
    clearEvents: vi.fn(),
    resetRunning: vi.fn(),
    setTokenCount: vi.fn(),
    setContextUsage,
    setContextCapacity,
    setCurrentIteration: vi.fn(),
    setInterruptReason: vi.fn(),
    setTaskSteps: vi.fn(),
    compressContext: vi.fn(async () => undefined),
    submitApproval: vi.fn(async () => undefined),
    submitUserInput: vi.fn(async () => undefined),
  } as unknown as AgentApi;
  return { agent, state, setContextUsage };
}

describe("ChatPanel 会话级 Ctx", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    Element.prototype.scrollIntoView = vi.fn();
    Element.prototype.scrollTo = vi.fn();
    // jsdom 没有 matchMedia；ThemeProvider 启动时会读系统主题偏好
    window.matchMedia = vi.fn().mockReturnValue({
      matches: false,
      media: "",
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }) as unknown as typeof window.matchMedia;
    localStorage.setItem("sinocode:openSessions", JSON.stringify([SESSION_A, SESSION_B]));
    // 与 get_config 返回的 project_root 一致：避免挂载时被“项目根变更”逻辑重置会话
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
          if (id === SESSION_A) return makeSessionDetail(SESSION_A, "会话A", 0.25);
          if (id === SESSION_B) return makeSessionDetail(SESSION_B, "会话B", 0.62);
          throw new Error(`unknown session ${id}`);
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

  it("切回旧会话显示它自己的 Ctx，新建会话才是 0%", async () => {
    const { agent, state, setContextUsage } = makeAgent();
    const sessionA = makeSessionDetail(SESSION_A, "会话A", 0.25);
    // onSessionLoaded 必须保持同一引用：内联 vi.fn() 每次渲染都会换身份，
    // 会把 loadedSession 的 effect 反复触发、不断把 active 拉回会话 A。
    const onSessionLoaded = vi.fn();

    const view = render(
      <I18nProvider>
        <ThemeProvider>
          <ChatPanel agent={agent} loadedSession={sessionA} onSessionLoaded={onSessionLoaded} />
        </ThemeProvider>
      </I18nProvider>
    );

    await waitFor(() => {
      expect(screen.getByLabelText("会话A")).toBeTruthy();
      expect(screen.getByLabelText("会话B")).toBeTruthy();
    });

    // 打开会话 A 后 Ctx 应恢复为 A 的最后一次推理占用（25%）
    await waitFor(() => {
      expect(state.contextUsage).toBeCloseTo(0.25);
    });

    // 真实 Layout 在 applyLoadedSession 走完后会把 loadedSession 清空；
    // 测试里同样清空，避免切换标签时又按 A 重放一次加载。
    view.rerender(
      <I18nProvider>
        <ThemeProvider>
          <ChatPanel agent={agent} loadedSession={null} onSessionLoaded={onSessionLoaded} />
        </ThemeProvider>
      </I18nProvider>
    );

    setContextUsage.mockClear();
    // 切到会话 B：旧实现 clearEvents 后 Ctx 归 0；修复后恢复 B 自己的 62%
    fireEvent.click(screen.getByLabelText("会话B"));
    await waitFor(() => {
      expect(state.contextUsage).toBeCloseTo(0.62);
    });

    setContextUsage.mockClear();
    // 新建会话：真正没有历史推理，Ctx 归 0%
    window.dispatchEvent(new Event("sinocode:new-session"));
    await waitFor(() => {
      expect(setContextUsage).toHaveBeenCalledWith(0);
    });
    expect(state.contextUsage).toBe(0);
  });

  it("同一会话新推理更新 Ctx 后，切走再切回仍显示最新值", async () => {
    const { agent, state } = makeAgent();
    const onSessionLoaded = vi.fn();
    const tree = (loaded: SessionDetail | null) => (
      <I18nProvider>
        <ThemeProvider>
          <ChatPanel agent={agent} loadedSession={loaded} onSessionLoaded={onSessionLoaded} />
        </ThemeProvider>
      </I18nProvider>
    );
    const view = render(tree(null));

    await waitFor(() => {
      expect(screen.getByLabelText("会话A")).toBeTruthy();
      expect(screen.getByLabelText("会话B")).toBeTruthy();
    });

    fireEvent.click(screen.getByLabelText("会话A"));
    await waitFor(() => expect(state.contextUsage).toBeCloseTo(0.25));

    // 模拟本会话新一轮推理完成（useAgent 把事件推进 agent.events）
    const liveEvent: AgentStreamEvent = {
      type: "inference_complete",
      content: "继续",
      has_tool_calls: false,
      context_usage_ratio: 0.5,
      context_capacity: 200000,
    };
    (agent as unknown as { events: AgentStreamEvent[] }).events = [liveEvent];
    view.rerender(tree(null));

    // 切到 B 再切回 A：Ctx 必须是 A 的最新值 50%，而不是旧的 25% 或 0%
    // （真实 useAgent 会即时更新显示；这里断言的是切换时按会话缓存恢复的口径）
    fireEvent.click(screen.getByLabelText("会话B"));
    await waitFor(() => expect(state.contextUsage).toBeCloseTo(0.62));
    fireEvent.click(screen.getByLabelText("会话A"));
    await waitFor(() => expect(state.contextUsage).toBeCloseTo(0.5));
  });
});
