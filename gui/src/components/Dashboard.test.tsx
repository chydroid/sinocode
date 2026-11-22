import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, waitFor, fireEvent } from "@testing-library/react";
import Dashboard, { formatTokens, formatCost } from "./Dashboard";
import { mockInvoke } from "../test/setup";
import type { DashboardStats } from "../types";

const mockStats: DashboardStats = {
  token_usage: {
    today: 1500,
    week: 10500,
    month: 45000,
    today_input: 1000,
    today_output: 500,
    today_cache_read: 200,
    week_input: 7000,
    week_output: 3500,
    week_cache_read: 1000,
    month_input: 30000,
    month_output: 15000,
    month_cache_read: 6000,
    today_models: { "deepseek-chat": 1500 },
    week_models: { "deepseek-chat": 7000, "claude-sonnet-4": 3500 },
    month_models: { "deepseek-chat": 30000, "claude-sonnet-4": 15000 },
  },
  tasks: [
    {
      id: "task-1",
      description: "修复 Bug",
      status: "active",
      tokens_used: 500,
      created_at: "2026-07-02T10:00:00Z",
    },
  ],
  cost: {
    today: 0.15,
    week: 1.05,
    month: 4.50,
    budget: null,
    currency: "CNY",
  },
  recent_activities: [
    {
      id: "act-1",
      action: "文件修改",
      target: "src/main.rs",
      timestamp: "2026-07-02T10:00:00Z",
      tokens_used: 100,
    },
  ],
};

describe("formatTokens", () => {
  it("小于 1000 返回原数字字符串", () => {
    expect(formatTokens(999)).toBe("999");
    expect(formatTokens(0)).toBe("0");
  });

  it("1000-999999 返回 K 格式", () => {
    expect(formatTokens(1500)).toBe("1.5K");
    expect(formatTokens(10500)).toBe("10.5K");
  });

  it(">= 1000000 返回 M 格式", () => {
    expect(formatTokens(1_500_000)).toBe("1.5M");
    expect(formatTokens(2_000_000)).toBe("2.0M");
  });
});

describe("formatCost", () => {
  it("保留两位小数并带货币符号", () => {
    expect(formatCost(3.1415, "CNY")).toBe("¥3.14");
    expect(formatCost(0, "USD")).toBe("$0.00");
    expect(formatCost(0.000278, "USD")).toBe("$0.000278");
    expect(formatCost(0.00278, "USD")).toBe("$0.002780");
  });
});

describe("Dashboard 组件", () => {
  beforeEach(() => {
    mockInvoke((cmd: string) => {
      if (cmd === "get_dashboard_stats") return Promise.resolve(mockStats);
      if (cmd === "list_sessions") return Promise.resolve([]);
      return Promise.resolve(undefined);
    });
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("加载中显示 spinner", async () => {
    mockInvoke(() => new Promise(() => {})); // 永不 resolve
    render(<Dashboard />);
    expect(screen.getByText("加载仪表盘数据...")).toBeInTheDocument();
  });

  it("数据加载后显示 token 统计", async () => {
    render(<Dashboard />);
    await waitFor(() => {
      const elements = screen.getAllByText("1.5K");
      expect(elements.length).toBeGreaterThan(0);
    });
  });

  it("数据加载后显示成本信息", async () => {
    render(<Dashboard />);
    await waitFor(() => {
      expect(screen.getByText(/0\.15/)).toBeInTheDocument();
    });
  });

  it("点击今日/本周/本月卡片，下方输入/输出分配与按模型分类随区间联动", async () => {
    render(<Dashboard />);
    // 默认今日：输入 1,000 / 输出 500；今日仅 deepseek-chat
    await waitFor(() => {
      expect(screen.getByText("输入 1,000 / 输出 500")).toBeInTheDocument();
    });
    expect(screen.queryByText("claude-sonnet-4")).not.toBeInTheDocument();

    // 点击"本周"卡片 → 子面板联动为本周数据
    fireEvent.click(screen.getByRole("tab", { name: /本周/ }));
    await waitFor(() => {
      expect(screen.getByText("输入 7,000 / 输出 3,500")).toBeInTheDocument();
    });
    // 本周按模型出现 claude-sonnet-4
    expect(screen.getByText("claude-sonnet-4")).toBeInTheDocument();

    // 点击"本月"卡片 → 联动为本月数据
    fireEvent.click(screen.getByRole("tab", { name: /本月/ }));
    await waitFor(() => {
      expect(screen.getByText("输入 30,000 / 输出 15,000")).toBeInTheDocument();
    });
  });

  it("右上角关闭按钮点击时触发 onClose", async () => {
    const onClose = vi.fn();
    render(<Dashboard onClose={onClose} />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "关闭仪表盘" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "关闭仪表盘" }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("invoke 失败时显示错误信息", async () => {
    mockInvoke(() => Promise.reject(new Error("加载失败")));
    render(<Dashboard />);
    await waitFor(() => {
      expect(screen.getByText(/加载失败/)).toBeInTheDocument();
    });
  });

  it("用量核算接口返回数据时展示持久账本区块", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "get_dashboard_usage") {
        return Promise.resolve({
          today_input: 100,
          today_output: 50,
          today_cost: 0.001,
          month_date: "2026-09",
          month_input: 1000,
          month_output: 500,
          month_cost: 0.01,
          all_input: 2000,
          all_output: 1000,
          all_cost: 0.02,
          cache_hit: 500,
          cache_miss: 1500,
          by_model: [
            { model: "deepseek-chat", provider: "deepseek", prompt: 2000, completion: 1000, cost_usd: 0.02 },
          ],
        });
      }
      if (cmd === "get_dashboard_stats") return Promise.resolve(mockStats);
      if (cmd === "list_sessions") return Promise.resolve([]);
      return Promise.resolve(undefined);
    });
    render(<Dashboard />);
    await waitFor(() => {
      expect(screen.getByText("用量核算（持久账本）")).toBeInTheDocument();
    });
    // 总计 token = 2000 + 1000 = 3.0K
    await waitFor(() => {
      expect(screen.getByText("3.0K")).toBeInTheDocument();
    });
    // 按模型条目（用量核算区块出现 deepseek-chat）
    expect(screen.getAllByText("deepseek-chat").length).toBeGreaterThan(0);
  });

  it("安全摘要返回数据时展示三档计数与最近命中规则", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "get_security_summary") {
        return Promise.resolve({
          total: 3,
          suspicious: 1,
          flagged: 1,
          blocked: 1,
          recent: [
            { time: 1.0, tool: "run_command", verdict: "suspicious", signals: ["curl_pipe_shell"], session_id: "s1" },
            { time: 2.0, tool: "write_file", verdict: "flagged", signals: [], session_id: "s2" },
            { time: 3.0, tool: "write_file", verdict: "blocked", signals: ["self_protection"], session_id: "s3" },
          ],
        });
      }
      if (cmd === "get_dashboard_stats") return Promise.resolve(mockStats);
      if (cmd === "list_sessions") return Promise.resolve([]);
      return Promise.resolve(undefined);
    });
    render(<Dashboard />);
    await waitFor(() => {
      expect(screen.getByText("安全证据（近 3 条）")).toBeInTheDocument();
    });
    // 三档标签与中文映射（计数卡片与明细条目都会出现，故用 getAllByText）
    expect(screen.getAllByText("可疑").length).toBeGreaterThan(0);
    expect(screen.getAllByText("已标记").length).toBeGreaterThan(0);
    expect(screen.getAllByText("已阻断").length).toBeGreaterThan(0);
    // 命中规则 id 随条目展示
    expect(screen.getByText(/curl_pipe_shell/)).toBeInTheDocument();
    // 参数原文不入面板
    expect(
      screen.getByText(/参数原文不入面板/)
    ).toBeInTheDocument();
  });

  it("安全摘要为空时不渲染该区块（不占用版面）", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "get_security_summary") {
        return Promise.resolve({ total: 0, suspicious: 0, flagged: 0, blocked: 0, recent: [] });
      }
      if (cmd === "get_dashboard_stats") return Promise.resolve(mockStats);
      if (cmd === "list_sessions") return Promise.resolve([]);
      return Promise.resolve(undefined);
    });
    render(<Dashboard />);
    await waitFor(() => {
      expect(screen.getAllByText("1.5K").length).toBeGreaterThan(0);
    });
    expect(screen.queryByText(/安全证据/)).not.toBeInTheDocument();
  });

  it("安全摘要接口失败不影响仪表盘其它区块", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "get_security_summary") return Promise.reject(new Error("未注册"));
      if (cmd === "get_dashboard_stats") return Promise.resolve(mockStats);
      if (cmd === "list_sessions") return Promise.resolve([]);
      return Promise.resolve(undefined);
    });
    render(<Dashboard />);
    await waitFor(() => {
      expect(screen.getAllByText("1.5K").length).toBeGreaterThan(0);
    });
    // 不作为错误展示，也不渲染空区块
    expect(screen.queryByText(/未注册/)).not.toBeInTheDocument();
    expect(screen.queryByText(/安全证据/)).not.toBeInTheDocument();
  });
});
