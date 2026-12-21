import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ChatPanel from "./ChatPanel";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";
import type { AgentApi } from "../hooks/useAgent";
import type { SessionDetail } from "../types";

// jsdom 下 Virtuoso 无法测量视口高度，用最小实现保证 ChatPanel 正常挂载。
// 同时渲染 components.Footer，等待指示器（角色 status）就挂在 Footer 里。
vi.mock("react-virtuoso", () => ({
  Virtuoso: ({
    data,
    itemContent,
    components,
  }: {
    data?: unknown[];
    itemContent?: (i: number, item: unknown) => React.ReactNode;
    components?: { Footer?: () => React.ReactNode };
  }) => {
    const Footer = components?.Footer;
    return (
      <div data-testid="virtuoso">
        {Array.isArray(data)
          ? data.map((item, i) => <div key={i}>{itemContent?.(i, item)}</div>)
          : null}
        {Footer ? <Footer /> : null}
      </div>
    );
  },
}));

const SESSION_A = "sess-waiting-status";

function makeSessionDetail(): SessionDetail {
  return {
    id: SESSION_A,
    title: "等待状态测试",
    createdAt: "2026-12-21T10:00:00Z",
    updatedAt: "2026-12-21T10:00:00Z",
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

function toolStarted(toolName: string, callId: string) {
  return {
    type: "tool_call_started",
    session_id: SESSION_A,
    call_id: callId,
    tool_name: toolName,
    tool_args: toolName === "run_command" ? '{"command":"npm test"}' : '{"file_path":"a.ts"}',
  } as unknown as AgentApi["events"][number];
}

function toolFinished(toolName: string, callId: string) {
  return {
    type: "tool_call_finished",
    session_id: SESSION_A,
    call_id: callId,
    tool_name: toolName,
    success: true,
    duration_ms: 120,
  } as unknown as AgentApi["events"][number];
}

async function startRunningTool(toolName: string) {
  const idleAgent = makeAgent();
  const { container, rerender } = render(
    <I18nProvider>
      <ChatPanel agent={idleAgent} loadedSession={null} onSessionLoaded={vi.fn()} />
    </I18nProvider>
  );
  // 等启动期标签页恢复完成（会话标签渲染出来 + 模型列表就位）再发送，
  // 否则恢复流程的异步收尾会把运行中状态/事件计数复位。
  await waitFor(() => {
    expect(screen.getByLabelText("等待状态测试")).toBeTruthy();
    expect(container.querySelector('button[title="openai/gpt-4o"]')).not.toBeNull();
  });

  const textarea = container.querySelector("textarea");
  if (!textarea) throw new Error("未找到输入框");
  fireEvent.change(textarea, { target: { value: "跑一下测试" } });
  fireEvent.keyDown(textarea, { key: "Enter" });
  await waitFor(() => {
    expect(idleAgent.sendMessage).toHaveBeenCalledWith("跑一下测试", "openai/gpt-4o", []);
  });

  const started = toolStarted(toolName, "call-1");
  const runningAgent = makeAgent({ isRunning: true, events: [started] });
  rerender(
    <I18nProvider>
      <ChatPanel agent={runningAgent} loadedSession={null} onSessionLoaded={vi.fn()} />
    </I18nProvider>
  );
  return { rerender, runningAgent, started };
}

describe("ChatPanel 等待指示器：按真实阶段显示，不把工具/命令执行误报为思考中", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    Element.prototype.scrollIntoView = vi.fn();
    Element.prototype.scrollTo = vi.fn();
    localStorage.setItem("sinocode:openSessions", JSON.stringify([SESSION_A]));
    localStorage.setItem("sinocode:lastProjectRoot", "D:/develop/sinocode");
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
        case "get_session":
          return makeSessionDetail();
        case "slash_commands_list":
          return Promise.resolve([]);
        case "switch_session":
          return null;
        default:
          return undefined;
      }
    });
  });

  it("run_command 等待期间显示「正在执行命令...」，不再是「思考中...」", async () => {
    const { rerender, runningAgent, started } = await startRunningTool("run_command");

    await waitFor(() => {
      expect(screen.getByRole("status").getAttribute("aria-label")).toBe("正在执行命令...");
    });
    expect(screen.getByRole("status").textContent).toContain("正在执行命令...");
    expect(screen.getByRole("status").textContent).not.toContain("思考中...");

    // 工具结束、回到下一轮推理前，等待指示器恢复「思考中...」
    const finished = toolFinished("run_command", "call-1");
    rerender(
      <I18nProvider>
        <ChatPanel
          agent={{ ...runningAgent, events: [started, finished] }}
          loadedSession={null}
          onSessionLoaded={vi.fn()}
        />
      </I18nProvider>
    );
    await waitFor(() => {
      expect(screen.getByRole("status").getAttribute("aria-label")).toBe("思考中...");
    });
  });

  it("普通工具执行显示「正在执行工具：{name}...」", async () => {
    await startRunningTool("read_file");
    await waitFor(() => {
      expect(screen.getByRole("status").getAttribute("aria-label")).toBe(
        "正在执行工具：read_file..."
      );
    });
    expect(screen.getByRole("status").textContent).not.toContain("思考中...");
  });
});
