import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ChatPanel from "./ChatPanel";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";
import type { AgentApi } from "../hooks/useAgent";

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

describe("ChatPanel 粘贴多行文本", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    Element.prototype.scrollIntoView = vi.fn();
    Element.prototype.scrollTo = vi.fn();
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
          };
        case "list_sessions":
          return [];
        default:
          return undefined;
      }
    });
  });

  async function renderPanel(agent: AgentApi) {
    render(
      <I18nProvider>
        <ChatPanel agent={agent} loadedSession={null} onSessionLoaded={vi.fn()} />
      </I18nProvider>
    );
    await waitFor(() => {
      expect((screen.getByLabelText("选择模型") as HTMLButtonElement).disabled).toBe(false);
    });
  }

  it("输入框是多行 textarea，粘贴换行不会触发发送", async () => {
    const agent = makeAgent();
    await renderPanel(agent);

    const textarea = document.querySelector("textarea") as HTMLTextAreaElement;
    expect(textarea).toBeTruthy();
    // 必须是 textarea：<input> 会丢弃/提交粘贴中的换行。
    expect(textarea.tagName).toBe("TEXTAREA");

    fireEvent.change(textarea, { target: { value: "第一行\n第二行" } });
    fireEvent.paste(textarea, {
      clipboardData: {
        items: [],
        getData: () => "第一行\n第二行",
      },
    });

    // 粘贴事件本身不产生 keydown；不能在这里调用发送。
    expect(agent.sendMessage).not.toHaveBeenCalled();
    expect(textarea.value).toBe("第一行\n第二行");

    // Shift+Enter 是换行，不是发送。
    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: true });
    expect(agent.sendMessage).not.toHaveBeenCalled();
  });
});
