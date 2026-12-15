import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor, act } from "@testing-library/react";
import SubagentActivityBar, { HOVER_EXPAND_DELAY_MS } from "./SubagentActivityBar";
import { listen } from "@tauri-apps/api/event";
import { mockInvoke } from "../test/setup";

const runningAgents = [
  {
    id: "agent-1",
    name: "代码审查员",
    agentType: "reviewer",
    status: "running",
    startedAt: "2026-12-15T10:00:00Z",
    elapsedSecs: 30,
  },
  {
    id: "agent-2",
    name: "测试生成器",
    agentType: "general",
    status: "running",
    startedAt: "2026-12-15T10:00:05Z",
    elapsedSecs: 12,
  },
];

describe("SubagentActivityBar", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useRealTimers();
    vi.mocked(listen).mockImplementation(async () => () => {});
  });

  it("没有运行中的子智能体时不渲染", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "list_subagents") {
        return [
          {
            id: "done-1",
            name: "已完成任务",
            agentType: "general",
            status: "completed",
            startedAt: "2026-12-15T09:00:00Z",
            elapsedSecs: 60,
          },
        ];
      }
      return undefined;
    });
    render(<SubagentActivityBar />);
    await waitFor(() => {
      expect(screen.queryByTestId("subagent-activity-bar")).toBeNull();
    });
  });

  it("有运行中的子智能体时显示单行运行条并带数量", async () => {
    mockInvoke((cmd: string) => (cmd === "list_subagents" ? runningAgents : undefined));
    render(<SubagentActivityBar />);
    await waitFor(() => {
      expect(screen.getByTestId("subagent-activity-bar")).toBeTruthy();
    });
    expect(screen.getByText("2 个子智能体运行中")).toBeTruthy();
    // 运行中图标为动态律动图标，且不能与「思考中...」的转圈图标（animate-spin）相同
    const iconClass = screen.getByTestId("subagent-activity-icon").getAttribute("class") || "";
    expect(iconClass).toContain("animate-pulse");
    expect(iconClass).not.toContain("animate-spin");
    // 默认展示第一个运行中的子智能体
    const current = screen.getByTestId("subagent-activity-current");
    expect(current.textContent).toContain("代码审查员");
  });

  it("行内按间隔轮流显示各个子智能体的动作", async () => {
    mockInvoke((cmd: string) => (cmd === "list_subagents" ? runningAgents : undefined));
    vi.useFakeTimers();
    render(<SubagentActivityBar />);
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(screen.getByTestId("subagent-activity-current").textContent).toContain("代码审查员");

    await act(async () => {
      vi.advanceTimersByTime(2500);
    });
    expect(screen.getByTestId("subagent-activity-current").textContent).toContain("测试生成器");

    await act(async () => {
      vi.advanceTimersByTime(2500);
    });
    expect(screen.getByTestId("subagent-activity-current").textContent).toContain("代码审查员");
  });

  it("悬停不足 100ms 不展开，满 100ms 后展开各项运行情况", async () => {
    mockInvoke((cmd: string) => (cmd === "list_subagents" ? runningAgents : undefined));
    render(<SubagentActivityBar />);
    await waitFor(() => {
      expect(screen.getByTestId("subagent-activity-bar")).toBeTruthy();
    });

    vi.useFakeTimers();
    const wrapper = screen.getByTestId("subagent-activity-bar-wrapper");
    fireEvent.mouseEnter(wrapper);

    await act(async () => {
      vi.advanceTimersByTime(HOVER_EXPAND_DELAY_MS - 1);
    });
    expect(screen.queryByTestId("subagent-activity-expanded")).toBeNull();

    await act(async () => {
      vi.advanceTimersByTime(1);
    });
    const panel = screen.getByTestId("subagent-activity-expanded");
    expect(panel).toBeTruthy();
    expect(panel.textContent).toContain("代码审查员");
    expect(panel.textContent).toContain("测试生成器");

    // 鼠标离开后收起
    fireEvent.mouseLeave(wrapper);
    expect(screen.queryByTestId("subagent-activity-expanded")).toBeNull();
  });

  it("悬停中途离开会重置计时，不会提前展开", async () => {
    mockInvoke((cmd: string) => (cmd === "list_subagents" ? runningAgents : undefined));
    render(<SubagentActivityBar />);
    await waitFor(() => {
      expect(screen.getByTestId("subagent-activity-bar")).toBeTruthy();
    });

    vi.useFakeTimers();
    const wrapper = screen.getByTestId("subagent-activity-bar-wrapper");
    fireEvent.mouseEnter(wrapper);
    await act(async () => {
      vi.advanceTimersByTime(HOVER_EXPAND_DELAY_MS - 10);
    });
    fireEvent.mouseLeave(wrapper);
    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    expect(screen.queryByTestId("subagent-activity-expanded")).toBeNull();
  });

  it("子智能体动作去掉“正在”但保留冒号", async () => {
    mockInvoke((cmd: string) => (cmd === "list_subagents" ? runningAgents : undefined));
    let handler: ((event: { payload: unknown }) => void) | null = null;
    vi.mocked(listen).mockImplementation(async (_event, cb) => {
      handler = cb as (event: { payload: unknown }) => void;
      return () => {};
    });
    render(<SubagentActivityBar />);
    await waitFor(() => {
      expect(screen.getByTestId("subagent-activity-bar")).toBeTruthy();
    });
    await waitFor(() => expect(handler).not.toBeNull());
    await act(async () => {
      handler!({
        payload: {
          event_type: "subagent_step",
          data: { name: "代码审查员", action: "read_file a.rs" },
        },
      });
    });
    const current = screen.getByTestId("subagent-activity-current");
    expect(current.textContent).toContain("代码审查员：read_file a.rs");
    expect(current.textContent).not.toContain("正在");
  });
});
