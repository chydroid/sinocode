import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import ChatPanel from "./ChatPanel";
import { getToastHistory, clearToastHistory } from "./Toast";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";
import type { AgentApi } from "../hooks/useAgent";
import type { SessionDetail } from "../types";

// jsdom 下 Virtuoso 无法测量视口高度，会渲染不出任何条目；此处用最小实现替代，
// 只保证 ChatPanel 正常挂载（本用例的断言都在消息区之外的排队面板里）。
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
    createdAt: "2026-10-27T10:00:00Z",
    updatedAt: "2026-10-27T10:00:00Z",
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

function steerCalls(): unknown[][] {
  return vi
    .mocked(invoke)
    .mock.calls.filter((c) => c[0] === "queue_user_steer") as unknown[][];
}

describe("ChatPanel 指令排队：插话投递到运行中的会话", () => {
  /** 由各用例覆盖：queue_user_steer 是否抛错 */
  let steerShouldFail = false;

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    steerShouldFail = false;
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
          return makeSessionDetail(
            id,
            id === SESSION_A ? "会话A" : "会话B"
          );
        }
        case "queue_user_steer":
          if (steerShouldFail) throw new Error("后端不可用");
          return 1;
        case "slash_commands_list":
          // /dsh 输入会触发斜杠补全拉取命令目录；handleInputChange 直接 .then，
          // 必须返回 Promise（同步值会 undefined.then 崩溃）
          return Promise.resolve([]);
        case "switch_session":
          return null;
        default:
          return undefined;
      }
    });
  });

  async function renderPanel(agent: AgentApi) {
    const utils = render(
      <I18nProvider>
        <ChatPanel agent={agent} loadedSession={null} onSessionLoaded={vi.fn()} />
      </I18nProvider>
    );
    // 等待标签页恢复完成（活动会话 = SESSION_A）
    await waitFor(() => {
      expect(screen.getByLabelText("会话A")).toBeTruthy();
      expect(screen.getByLabelText("会话B")).toBeTruthy();
    });
    // 模型列表是异步加载的。发送前必须等默认模型就位：否则 handleSend 会走
    // 「无可用模型」分支直接 return，sendMessage 的调用次数为 0。本机快、
    // CI 慢机器上首次发送恰好落在这个窗口里（Linux runner 实测稳定复现）。
    await waitFor(() => {
      expect(utils.container.querySelector('button[title="openai/gpt-4o"]')).not.toBeNull();
    });
    return utils;
  }

  function textareaOf(container: HTMLElement): HTMLTextAreaElement {
    const el = container.querySelector("textarea");
    if (!el) throw new Error("未找到输入框");
    return el;
  }

  /** 发一条消息：空闲时直接发出，运行中则进入指令排队 */
  async function sendOrQueue(container: HTMLElement, text: string) {
    const ta = textareaOf(container);
    fireEvent.change(ta, { target: { value: text } });
    fireEvent.keyDown(ta, { key: "Enter" });
  }

  /** 启动一轮任务：先在 SESSION_A 发出第一条消息，再把 Agent 切到运行态 */
  async function startRunningTask(
    container: HTMLElement,
    idleAgent: AgentApi,
    rerender: (ui: React.ReactElement) => void
  ): Promise<AgentApi> {
    await sendOrQueue(container, "第一条指令");
    await waitFor(() => {
      // 选中值升级为带提供商前缀的新格式（区分不同提供商的同名模型）
      expect(idleAgent.sendMessage).toHaveBeenCalledWith(
        "第一条指令",
        "openai/gpt-4o",
        []
      );
    });
    const runningAgent = makeAgent({ isRunning: true });
    rerender(
      <I18nProvider>
        <ChatPanel
          agent={runningAgent}
          loadedSession={null}
          onSessionLoaded={vi.fn()}
        />
      </I18nProvider>
    );
    return runningAgent;
  }

  it("运行中切到别的标签后点插话，仍投递给正在运行的任务所在会话", async () => {
    const idleAgent = makeAgent();
    const { container, rerender } = await renderPanel(idleAgent);
    await startRunningTask(container, idleAgent, rerender);

    // 运行中切到 SESSION_B（后端 current_session_id 仍指向 SESSION_A）
    fireEvent.click(screen.getByLabelText("会话B"));
    await waitFor(() => {
      expect(screen.getByLabelText("会话B")).toBeTruthy();
    });

    // 在 SESSION_B 里再输入一条 → 运行中进入指令排队
    await sendOrQueue(container, "第二条指令");
    await waitFor(() => {
      expect(screen.getByTitle("插话：立即发送给正在执行的任务")).toBeTruthy();
    });

    // 点「插话」
    fireEvent.click(screen.getByTitle("插话：立即发送给正在执行的任务"));

    await waitFor(() => {
      expect(steerCalls()).toHaveLength(1);
    });
    // 关键断言：插话必须投递给「正在运行的任务」所在的 SESSION_A，
    // 而不是当前正在看的 SESSION_B —— 否则运行中的 Agent 永远收不到这条指令。
    expect(steerCalls()[0][1]).toMatchObject({
      sessionId: SESSION_A,
      content: "第二条指令",
    });
  });

  it("不切标签时，插话投递给当前会话", async () => {
    const idleAgent = makeAgent();
    const { container, rerender } = await renderPanel(idleAgent);
    await startRunningTask(container, idleAgent, rerender);

    await sendOrQueue(container, "第二条指令");
    await waitFor(() => {
      expect(screen.getByTitle("插话：立即发送给正在执行的任务")).toBeTruthy();
    });
    fireEvent.click(screen.getByTitle("插话：立即发送给正在执行的任务"));

    await waitFor(() => {
      expect(steerCalls()).toHaveLength(1);
    });
    expect(steerCalls()[0][1]).toMatchObject({
      sessionId: SESSION_A,
      content: "第二条指令",
    });
  });

  it("插话投递失败时回滚乐观气泡，并把该条按原位置标为失败", async () => {
    const idleAgent = makeAgent();
    const { container, rerender } = await renderPanel(idleAgent);
    await startRunningTask(container, idleAgent, rerender);

    await sendOrQueue(container, "第二条指令");
    await waitFor(() => {
      expect(screen.getByTitle("插话：立即发送给正在执行的任务")).toBeTruthy();
    });

    steerShouldFail = true;
    fireEvent.click(screen.getByTitle("插话：立即发送给正在执行的任务"));

    // 该条回到队列并标为失败
    await waitFor(() => {
      expect(screen.getByText("发送失败")).toBeTruthy();
    });
    // 乐观气泡必须回滚：投递失败时界面不能显示"已送达"。
    // 回滚后对话区恢复空态（消息列表不再渲染任何气泡）。
    await waitFor(() => {
      expect(screen.getByText("向 AI 助手提问")).toBeTruthy();
      expect(screen.queryByTestId("virtuoso")).toBeNull();
    });
  });

  it("dsh 命令排队后「插话」禁用：端上命令不能发给模型（裸写法与 / 写法）", async () => {
    const idleAgent = makeAgent();
    const { container, rerender } = await renderPanel(idleAgent);
    await startRunningTask(container, idleAgent, rerender);

    const dshText = "dsh plugin --profile web add github:alchaincyf/huashu-design";
    await sendOrQueue(container, dshText);
    const disabledTitle = "斜杠 / dsh 命令是端上操作，不能插话给模型；本轮结束后按命令执行";
    await waitFor(() => {
      expect(screen.getByTitle(disabledTitle)).toBeTruthy();
    });
    const btn = screen.getByTitle(disabledTitle) as HTMLButtonElement;
    expect(btn.disabled).toBe(true);
    // 禁用按钮点击不投递：dsh 文本绝不能经 queue_user_steer 发给模型
    fireEvent.click(btn);
    expect(steerCalls()).toHaveLength(0);

    // /dsh 写法同样禁用
    await sendOrQueue(container, "/dsh plugin add ds-harness-remote");
    await waitFor(() => {
      expect(screen.getAllByTitle(disabledTitle)).toHaveLength(2);
    });
    for (const b of screen.getAllByTitle(disabledTitle)) {
      expect((b as HTMLButtonElement).disabled).toBe(true);
    }
    expect(steerCalls()).toHaveLength(0);
  });

  it("普通聊天排队后「插话」仍可用（守卫不误伤非命令文本）", async () => {
    const idleAgent = makeAgent();
    const { container, rerender } = await renderPanel(idleAgent);
    await startRunningTask(container, idleAgent, rerender);

    // 句中提及 dsh 的普通聊天不是命令，必须仍可插话
    await sendOrQueue(container, "请帮我运行 dsh plugin add x");
    await waitFor(() => {
      expect(screen.getByTitle("插话：立即发送给正在执行的任务")).toBeTruthy();
    });
    const btn = screen.getByTitle("插话：立即发送给正在执行的任务") as HTMLButtonElement;
    expect(btn.disabled).toBe(false);
    fireEvent.click(btn);
    await waitFor(() => {
      expect(steerCalls()).toHaveLength(1);
    });
    expect(steerCalls()[0][1]).toMatchObject({
      content: "请帮我运行 dsh plugin add x",
    });
  });

  it("首条指令入队弹绿色提示，第二条起不再提示；排队面板不再渲染说明表头", async () => {
    const idleAgent = makeAgent();
    const { container, rerender } = await renderPanel(idleAgent);
    await startRunningTask(container, idleAgent, rerender);

    const queueToasts = () =>
      getToastHistory().filter((t) => t.message.includes("指令排队"));

    // 首条进入排队：弹一条绿色（success）提示，内容为原表头信息的精简版
    clearToastHistory();
    await sendOrQueue(container, "第二条指令");
    await waitFor(() => {
      expect(screen.getByTitle("插话：立即发送给正在执行的任务")).toBeTruthy();
    });
    expect(queueToasts()).toHaveLength(1);
    expect(queueToasts()[0].type).toBe("success");
    expect(queueToasts()[0].message).toBe(
      "已加入指令排队，任务结束后将按序自动发送"
    );
    // 表头说明行已移除，只保留消息行
    expect(
      screen.queryByText(
        "指令排队（任务执行中发送，将按序自动发送；可拖拽排序、插话或撤回）"
      )
    ).toBeNull();

    // 第二条进入排队（前面已有排队消息）：不再重复弹提示
    await sendOrQueue(container, "第三条指令");
    await waitFor(() => {
      expect(screen.getAllByTitle("插话：立即发送给正在执行的任务")).toHaveLength(2);
    });
    expect(queueToasts()).toHaveLength(1);
  });

  it("有 compact 项排队时，首条用户消息入队仍弹绿色提示", async () => {
    const idleAgent = makeAgent();
    const { container, rerender } = await renderPanel(idleAgent);
    const runningAgent = await startRunningTask(container, idleAgent, rerender);
    // /compact 挂起：compact- 项停在 pending，模拟压缩进行中用户又发了消息
    runningAgent.compressContext = vi.fn(() => new Promise<string>(() => {}));
    clearToastHistory();

    await sendOrQueue(container, "/compact");
    await waitFor(() => {
      expect(screen.getByText("已排队压缩，将在迭代边界执行")).toBeTruthy();
    });

    // compact- 项不是用户排队指令，不得吞掉首条真实指令的绿色提示
    await sendOrQueue(container, "第一条真实排队指令");
    await waitFor(() => {
      expect(screen.getByTitle("插话：立即发送给正在执行的任务")).toBeTruthy();
    });
    const queueToasts = getToastHistory().filter((t) =>
      t.message.includes("指令排队")
    );
    expect(queueToasts).toHaveLength(1);
    expect(queueToasts[0].type).toBe("success");
  });

  it("空闲 /compact 失败时清除「正在压缩上下文」进度行", async () => {
    // 后端在压缩开始时发进度 Warning（动画行），失败路径不发 error 事件；
    // 前端 catch 必须清除该行，否则动画永久悬挂。
    const idleAgent = makeAgent({
      events: [
        {
          type: "warning",
          content: "正在压缩上下文...",
          session_id: SESSION_A,
        },
      ] as AgentApi["events"],
      compressContext: vi.fn(async () => {
        throw new Error("LLM 摘要失败");
      }),
    });
    const { container } = await renderPanel(idleAgent);
    await waitFor(() => {
      expect(screen.getByText("正在压缩上下文...")).toBeTruthy();
    });

    await sendOrQueue(container, "/compact");
    await waitFor(() => {
      expect(idleAgent.compressContext).toHaveBeenCalled();
      expect(screen.queryByText("正在压缩上下文...")).toBeNull();
    });
  });
});
