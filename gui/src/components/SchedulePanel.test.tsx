import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import SchedulePanel from "./SchedulePanel";
import { mockInvoke } from "../test/setup";

// 回归：SchedulePanel 挂载期并行 invoke list_scheduled_tasks / get_scheduler_status。
// 后端 ScheduledTaskView 走 camelCase，字段缺一个就会 null.length 崩到错误边界；
// 这里断言「列表 + 状态」两条路都能正常渲染且不调到未 mock 的 create_* 命令。
describe("SchedulePanel", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("空任务表渲染占位并显示状态条", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "list_scheduled_tasks") return Promise.resolve([]);
      if (cmd === "get_scheduler_status") {
        return Promise.resolve({
          isTriggerHost: true,
          hasStorage: true,
          storagePath: "C:\\Users\\test\\.sinocode\\scheduled_tasks.json",
        });
      }
      return Promise.resolve(undefined);
    });

    render(<SchedulePanel onClose={vi.fn()} />);

    await waitFor(() => {
      expect(screen.getByText("暂无定时任务")).toBeInTheDocument();
    });
    expect(screen.getByText("定时任务")).toBeInTheDocument();
    // 状态条：本进程是触发宿主
    expect(screen.getByText("本进程触发")).toBeInTheDocument();
    expect(invoke).toHaveBeenCalledWith("list_scheduled_tasks");
  });

  it("有任务时按 name / scheduleSummary / 启停态 渲染", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "list_scheduled_tasks") {
        return Promise.resolve([
          {
            id: "interval_1",
            name: "构建巡检",
            schedule: JSON.stringify({ type: "interval", seconds: 300, description: "5m" }),
            command: "/status",
            args: null,
            enabled: true,
            lastRun: null,
            nextRun: "2026-12-02T10:00:00Z",
            runCount: 3,
            createdAt: "2026-12-01T00:00:00Z",
          },
        ]);
      }
      if (cmd === "get_scheduler_status") {
        return Promise.resolve({ isTriggerHost: false, hasStorage: false, storagePath: null });
      }
      return Promise.resolve(undefined);
    });

    render(<SchedulePanel onClose={vi.fn()} />);

    await waitFor(() => {
      expect(screen.getByText("构建巡检")).toBeInTheDocument();
    });
    expect(screen.getByText("间隔 5m")).toBeInTheDocument();
    expect(screen.getByText(/已跑 3 次/)).toBeInTheDocument();
    // 非触发宿主
    expect(screen.getByText("跟随触发宿主")).toBeInTheDocument();
  });

  it("计划模式使用中文下拉项并解释表达式", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "list_scheduled_tasks") return Promise.resolve([]);
      if (cmd === "get_scheduler_status") {
        return Promise.resolve({ isTriggerHost: true, hasStorage: false, storagePath: null });
      }
      return Promise.resolve(undefined);
    });

    render(<SchedulePanel onClose={vi.fn()} />);
    fireEvent.click(screen.getAllByRole("button", { name: "新建任务" })[0]);
    const kind = screen.getByRole("combobox");
    expect(screen.getByRole("option", { name: "按计划执行（Cron）" })).toBeInTheDocument();
    fireEvent.change(kind, { target: { value: "cron" } });
    expect(screen.getByText(/五个字段依次是/)).toBeInTheDocument();
    expect(screen.getByText(/工作日早上 9:00 执行/)).toBeInTheDocument();
  });
});
