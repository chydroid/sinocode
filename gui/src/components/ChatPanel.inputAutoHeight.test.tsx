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

const LINES_3 = "1\n2\n3";
const LINES_4 = "1\n2\n3\n4";
const LINES_5 = "1\n2\n3\n4\n5";

describe("ChatPanel 输入框高度自动感知", () => {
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

  async function renderPanel() {
    const utils = render(
      <I18nProvider>
        <ChatPanel agent={makeAgent()} loadedSession={null} onSessionLoaded={vi.fn()} />
      </I18nProvider>
    );
    await waitFor(() => {
      expect((screen.getByLabelText("选择模型") as HTMLButtonElement).disabled).toBe(false);
    });
    return utils;
  }

  function getTextarea(): HTMLTextAreaElement {
    const el = document.querySelector("textarea");
    expect(el).toBeTruthy();
    return el as HTMLTextAreaElement;
  }

  const isExpanded = () => screen.queryByLabelText("收起输入框") !== null;

  it("内容大于 4 行自动展开，删除到 4 行保持不变，小于 4 行自动收起", async () => {
    await renderPanel();
    const textarea = getTextarea();
    expect(isExpanded()).toBe(false);

    // 3 行：保持收起
    fireEvent.change(textarea, { target: { value: LINES_3 } });
    expect(isExpanded()).toBe(false);

    // 4 行：状态不变（仍收起）
    fireEvent.change(textarea, { target: { value: LINES_4 } });
    expect(isExpanded()).toBe(false);

    // 5 行：自动展开
    fireEvent.change(textarea, { target: { value: LINES_5 } });
    expect(isExpanded()).toBe(true);

    // 5 → 4 行：保持不变（仍展开）
    fireEvent.change(textarea, { target: { value: LINES_4 } });
    expect(isExpanded()).toBe(true);

    // 4 → 3 行：自动收起
    fireEvent.change(textarea, { target: { value: LINES_3 } });
    expect(isExpanded()).toBe(false);
  });

  it("等于 4 行时保持手动展开状态不变", async () => {
    await renderPanel();
    const textarea = getTextarea();

    // 3 行时手动点击展开
    fireEvent.change(textarea, { target: { value: LINES_3 } });
    fireEvent.click(screen.getByLabelText("展开输入框"));
    expect(isExpanded()).toBe(true);

    // 内容变为 4 行：保持展开（不因等于阈值而收起）
    fireEvent.change(textarea, { target: { value: LINES_4 } });
    expect(isExpanded()).toBe(true);

    // 内容变为 3 行：自动收起
    fireEvent.change(textarea, { target: { value: LINES_3 } });
    expect(isExpanded()).toBe(false);
  });

  it("粘贴多行内容（大于 4 行）自动展开", async () => {
    await renderPanel();
    const textarea = getTextarea();
    // 文本粘贴走原生输入 → onChange，与键入共用同一 setInput 路径
    fireEvent.change(textarea, { target: { value: LINES_5 } });
    expect(isExpanded()).toBe(true);
  });

  it("发送后自动收起输入框", async () => {
    const agent = makeAgent();
    render(
      <I18nProvider>
        <ChatPanel agent={agent} loadedSession={null} onSessionLoaded={vi.fn()} />
      </I18nProvider>
    );
    await waitFor(() => {
      expect((screen.getByLabelText("选择模型") as HTMLButtonElement).disabled).toBe(false);
    });
    const textarea = getTextarea();
    fireEvent.change(textarea, { target: { value: LINES_5 } });
    expect(isExpanded()).toBe(true);

    fireEvent.click(screen.getByLabelText("发送消息"));
    await waitFor(() => {
      expect(agent.sendMessage).toHaveBeenCalled();
    });
    await waitFor(() => {
      expect(textarea.value).toBe("");
      expect(isExpanded()).toBe(false);
    });
  });
});
