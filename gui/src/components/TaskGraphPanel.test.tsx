import { render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import TaskGraphPanel from "./TaskGraphPanel";
import { mockInvoke } from "../test/setup";

// 回归：后端 TaskGraphLineDto.waiting_on 为空数组时带
// skip_serializing_if = "Vec::is_empty"，该字段不会出现在 JSON 中。
// 前端曾直接读 line.waitingOn.length，导致点击「任务图」后整屏
// "Cannot read properties of undefined (reading 'length')"。
describe("TaskGraphPanel", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("后端省略 waitingOn 字段时正常渲染且不崩溃", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "get_last_session_id") return Promise.resolve("sess-1");
      if (cmd === "get_task_graph") {
        return Promise.resolve({
          total: 1,
          pending: 0,
          running: 1,
          waiting: 0,
          sleeping: 0,
          completing: 0,
          terminal: 0,
          blocked: 0,
          skipped: 0,
          lines: [
            {
              id: "task-1",
              kind: "todo",
              state: "running",
              // 关键：非 waiting 状态没有 waitingOn 字段
              background: false,
              restarts: 0,
            },
          ],
        });
      }
      return Promise.resolve(undefined);
    });

    render(<TaskGraphPanel onClose={vi.fn()} />);

    await waitFor(() => {
      expect(screen.getByText("task-1")).toBeInTheDocument();
    });
    expect(screen.getByText("任务图")).toBeInTheDocument();
  });

  it("传入 sessionId 时用当前会话查任务图，不读全局 last-session", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "get_task_graph") {
        return Promise.resolve({
          total: 0, pending: 0, running: 0, waiting: 0, sleeping: 0,
          completing: 0, terminal: 0, blocked: 0, skipped: 0, lines: [],
        });
      }
      return Promise.resolve(undefined);
    });

    render(<TaskGraphPanel onClose={vi.fn()} sessionId="sess-active" />);

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith("get_task_graph", { sessionId: "sess-active" });
    });
    expect(invoke).not.toHaveBeenCalledWith("get_last_session_id");
  });
});
