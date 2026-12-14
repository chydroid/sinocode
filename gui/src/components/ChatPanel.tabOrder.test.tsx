import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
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
    createdAt: "2026-11-30T10:00:00Z",
    updatedAt: "2026-11-30T10:00:00Z",
    status: "completed",
    messages: [],
    events: [],
  };
}

function makeAgent(): AgentApi {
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

/// 标签栏顺序（按渲染出的 D1/D2/… 编号与 aria-label 读取）
function renderedTabs(): { label: string; numbered: string; active: boolean }[] {
  return Array.from(document.querySelectorAll("[aria-selected]")).map((el) => ({
    label: el.getAttribute("aria-label") ?? "",
    numbered: el.querySelector("span")?.textContent ?? "",
    active: el.getAttribute("aria-selected") === "true",
  }));
}

describe("ChatPanel 重启后会话标签顺序", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    Element.prototype.scrollIntoView = vi.fn();
    Element.prototype.scrollTo = vi.fn();
    // 关闭前的标签顺序：A(D1) → B(D2) → C(D3)，最后活跃的是 C
    localStorage.setItem(
      "sinocode:openSessions",
      JSON.stringify([SESSION_A, SESSION_B, SESSION_C])
    );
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
          const titles: Record<string, string> = {
            [SESSION_A]: "会话A",
            [SESSION_B]: "会话B",
            [SESSION_C]: "会话C",
          };
          return makeSessionDetail(id, titles[id] ?? id);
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

  it("最后活跃的会话不会被挪到 D2，标签保持关闭前的顺序", async () => {
    render(
      <I18nProvider>
        <ChatPanel
          agent={makeAgent()}
          loadedSession={makeSessionDetail(SESSION_C, "会话C")}
          onSessionLoaded={vi.fn()}
        />
      </I18nProvider>
    );

    await waitFor(() => {
      expect(screen.getByLabelText("会话A")).toBeTruthy();
      expect(screen.getByLabelText("会话B")).toBeTruthy();
      expect(screen.getByLabelText("会话C")).toBeTruthy();
    });

    const tabs = renderedTabs();
    expect(tabs.map((t) => t.label)).toEqual(["会话A", "会话B", "会话C"]);
    expect(tabs.map((t) => t.numbered)).toEqual(["D1", "D2", "D3"]);
    // 启动时仍停在最后活跃的会话 C，而不是恢复批次里的最后一个
    expect(tabs.filter((t) => t.active).map((t) => t.label)).toEqual(["会话C"]);
  });

  it("没有 loadedSession 时也按保存顺序恢复标签", async () => {
    render(
      <I18nProvider>
        <ChatPanel agent={makeAgent()} loadedSession={null} onSessionLoaded={vi.fn()} />
      </I18nProvider>
    );

    await waitFor(() => {
      expect(screen.getByLabelText("会话A")).toBeTruthy();
      expect(screen.getByLabelText("会话C")).toBeTruthy();
    });

    expect(renderedTabs().map((t) => t.numbered)).toEqual(["D1", "D2", "D3"]);
  });
});
