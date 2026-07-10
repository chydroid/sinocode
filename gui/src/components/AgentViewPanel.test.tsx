import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import AgentViewPanel from "./AgentViewPanel";
import { mockInvoke } from "../test/setup";

describe("AgentViewPanel", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.scrollIntoView = vi.fn();
  });

  it("renders header with correct title", async () => {
    mockInvoke(() => Promise.resolve([]));
    render(<AgentViewPanel onClose={vi.fn()} />);
    expect(screen.getByText("子智能体")).toBeTruthy();
  });

  it("shows empty state when no subagents", async () => {
    mockInvoke(() => Promise.resolve([]));
    render(<AgentViewPanel onClose={vi.fn()} />);
    await waitFor(() => {
      expect(screen.getByText("暂无活跃子智能体")).toBeTruthy();
    });
  });

  it("displays subagent list when subagents exist", async () => {
    const subagents = [
      {
        id: "agent-12345678",
        name: "代码审查员",
        agentType: "reviewer",
        status: "running",
        startedAt: "2026-07-10T10:00:00Z",
        elapsedSecs: 30,
      },
      {
        id: "agent-87654321",
        name: "测试生成器",
        agentType: "general",
        status: "completed",
        startedAt: "2026-07-10T09:50:00Z",
        elapsedSecs: 120,
      },
    ];
    mockInvoke(() => Promise.resolve(subagents));
    render(<AgentViewPanel onClose={vi.fn()} />);
    await waitFor(() => {
      expect(screen.getByText("代码审查员")).toBeTruthy();
      expect(screen.getByText("测试生成器")).toBeTruthy();
    });
  });

  it("shows running and completed counts", async () => {
    const subagents = [
      {
        id: "a1",
        name: "Agent A",
        agentType: "general",
        status: "running",
        startedAt: "2026-07-10T10:00:00Z",
        elapsedSecs: 5,
      },
      {
        id: "a2",
        name: "Agent B",
        agentType: "general",
        status: "completed",
        startedAt: "2026-07-10T09:00:00Z",
        elapsedSecs: 60,
      },
    ];
    mockInvoke(() => Promise.resolve(subagents));
    render(<AgentViewPanel onClose={vi.fn()} />);
    await waitFor(() => {
      expect(screen.getByText(/1 运行/)).toBeTruthy();
      expect(screen.getByText(/1 完成/)).toBeTruthy();
    });
  });

  it("calls cancel_subagent when stop button clicked", async () => {
    const subagents = [
      {
        id: "agent-cancel-test",
        name: "可取消的Agent",
        agentType: "general",
        status: "running",
        startedAt: "2026-07-10T10:00:00Z",
        elapsedSecs: 10,
      },
    ];
    const invokeMock = vi.fn().mockResolvedValue(subagents);
    mockInvoke(invokeMock);
    render(<AgentViewPanel onClose={vi.fn()} />);
    await waitFor(() => {
      expect(screen.getByText("可取消的Agent")).toBeTruthy();
    });

    const cancelButton = screen.getByLabelText("取消子智能体 可取消的Agent");
    fireEvent.click(cancelButton);

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("cancel_subagent", { id: "agent-cancel-test" });
    });
  });

  it("calls onClose when close button clicked", async () => {
    mockInvoke(() => Promise.resolve([]));
    const onClose = vi.fn();
    render(<AgentViewPanel onClose={onClose} />);
    const closeButton = screen.getByLabelText("关闭子智能体面板");
    fireEvent.click(closeButton);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("formats elapsed time correctly", async () => {
    const subagents = [
      {
        id: "a1",
        name: "短任务",
        agentType: "general",
        status: "running",
        startedAt: "2026-07-10T10:00:00Z",
        elapsedSecs: 45,
      },
      {
        id: "a2",
        name: "长任务",
        agentType: "general",
        status: "running",
        startedAt: "2026-07-10T09:00:00Z",
        elapsedSecs: 3725,
      },
    ];
    mockInvoke(() => Promise.resolve(subagents));
    render(<AgentViewPanel onClose={vi.fn()} />);
    await waitFor(() => {
      expect(screen.getByText("45s")).toBeTruthy();
      expect(screen.getByText("1h2m")).toBeTruthy();
    });
  });

  it("displays error message when invoke fails", async () => {
    mockInvoke(() => Promise.reject(new Error("连接失败")));
    render(<AgentViewPanel onClose={vi.fn()} />);
    await waitFor(() => {
      expect(screen.getByText(/连接失败/)).toBeTruthy();
    });
  });

  it("shows refresh button", async () => {
    mockInvoke(() => Promise.resolve([]));
    render(<AgentViewPanel onClose={vi.fn()} />);
    expect(screen.getByLabelText("刷新子智能体列表")).toBeTruthy();
  });

  it("does not show cancel button for completed subagents", async () => {
    const subagents = [
      {
        id: "a1",
        name: "已完成Agent",
        agentType: "general",
        status: "completed",
        startedAt: "2026-07-10T10:00:00Z",
        elapsedSecs: 30,
      },
    ];
    mockInvoke(() => Promise.resolve(subagents));
    render(<AgentViewPanel onClose={vi.fn()} />);
    await waitFor(() => {
      expect(screen.getByText("已完成Agent")).toBeTruthy();
    });
    expect(screen.queryByLabelText("取消子智能体 已完成Agent")).toBeNull();
  });
});
