import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import ChatPanel from "./ChatPanel";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";
import type { AgentApi } from "../hooks/useAgent";
import type { SessionDetail } from "../types";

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

const SESSION_ID = "sess-model";

function session(): SessionDetail {
  return {
    id: SESSION_ID,
    title: "模型测试",
    createdAt: "2026-11-30T10:00:00Z",
    updatedAt: "2026-11-30T10:00:00Z",
    status: "completed",
    messages: [],
    events: [],
  };
}

function agent(): AgentApi {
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
  } as unknown as AgentApi;
}

function selectionCalls(): unknown[][] {
  return vi
    .mocked(invoke)
    .mock.calls.filter((c) => c[0] === "select_model_provider") as unknown[][];
}

describe("ChatPanel 模型选择持久化", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    localStorage.setItem("sinocode:openSessions", JSON.stringify([SESSION_ID]));
    Element.prototype.scrollIntoView = vi.fn();
    Element.prototype.scrollTo = vi.fn();
    mockInvoke((cmd: string) => {
      switch (cmd) {
        case "list_available_models":
          return [
            "agnes-3.0-flash",
            "baidu/ernie-5.5-flash-preview:free",
            "dots3-note-prev",
          ];
        case "list_configured_providers":
          return [
            {
              name: "AGNES",
              provider_type: "custom",
              model: "agnes-3.0-flash",
              available_models: ["agnes-3.0-flash"],
              is_active: true,
            },
            {
              name: "OpenRouter",
              provider_type: "custom",
              model: "dots-studio/dots-3-note-preview:free",
              available_models: [
                "baidu/ernie-5.5-flash-preview:free",
                "dots-studio/dots-3-note-preview:free",
              ],
              is_active: true,
            },
            {
              name: "小红书dots",
              provider_type: "custom",
              model: "dots3-note-prev",
              available_models: ["dots3-note-prev"],
              is_active: true,
            },
          ];
        case "get_config":
          return {
            project_root: "D:/develop/sinocode",
            default_model: "AGNES/agnes-3.0-flash",
            default_provider: "AGNES",
            language: "zh-CN",
            max_iterations: 200,
          };
        case "list_sessions":
          return [];
        case "get_session":
          return session();
        case "select_model_provider":
          return Promise.resolve(null);
        default:
          return undefined;
      }
    });
  });

  it("选择其它分组的上游前缀模型时，只发一次原子写入，不并行写 default_model/default_provider", async () => {
    render(
      <I18nProvider>
        <ChatPanel agent={agent()} loadedSession={null} onSessionLoaded={vi.fn()} />
      </I18nProvider>,
    );

    const selector = await waitFor(() => {
      const button = screen.getByLabelText("选择模型");
      expect(button.textContent).toContain("agnes-3.0-flash");
      return button;
    });
    fireEvent.click(selector);
    const option = await screen.findByTitle(
      "OpenRouter/baidu/ernie-5.5-flash-preview:free",
    );
    fireEvent.click(option);

    await waitFor(() => expect(selectionCalls()).toHaveLength(1));
    expect(selectionCalls()[0][1]).toEqual({
      provider: "OpenRouter",
      model: "baidu/ernie-5.5-flash-preview:free",
    });
    const setConfigCalls = vi
      .mocked(invoke)
      .mock.calls.filter((c) => c[0] === "set_config") as unknown[][];
    expect(setConfigCalls).toHaveLength(0);
  });
});
