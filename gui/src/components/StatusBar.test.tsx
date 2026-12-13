import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, cleanup, fireEvent } from "@testing-library/react";
import StatusBar, { contextLevel, formatUsagePct, iterationLevel } from "./StatusBar";
import { ThemeProvider } from "../contexts/ThemeContext";
import { invoke } from "@tauri-apps/api/core";

function renderWithTheme(ui: React.ReactElement) {
  return render(<ThemeProvider>{ui}</ThemeProvider>);
}

describe("StatusBar", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    }));
  });

  afterEach(() => {
    cleanup();
  });

  it("模型名已在聊天框底部显示，状态栏不再重复渲染", () => {
    renderWithTheme(<StatusBar modelName="deepseek-chat" />);
    expect(screen.queryByText("deepseek-chat")).not.toBeInTheDocument();
  });

  it("渲染 Token 使用量", () => {
    renderWithTheme(<StatusBar tokenCount={12345} />);
    expect(screen.getByText("12,345")).toBeInTheDocument();
  });

  it("Tokens 悬停显示「本轮会话Token消耗」，且朝上弹出避免底缘裁切", () => {
    renderWithTheme(<StatusBar tokenCount={12345} />);
    const tip = screen.getByText("Tokens:").closest("[data-tooltip]");
    if (!tip) throw new Error("Tokens 项缺少悬停提示");
    expect(tip).toHaveAttribute("data-tooltip", "本轮会话Token消耗");
    expect(tip).toHaveAttribute("data-tooltip-pos", "top");
  });

  it("Ctx 百分比随上下文使用率变化", () => {
    renderWithTheme(<StatusBar contextUsage={0.5} />);
    expect(screen.getByText("50%")).toBeInTheDocument();
  });

  it("已连接状态显示绿色已连接", () => {
    renderWithTheme(<StatusBar isConnected={true} />);
    expect(screen.getByText("已连接")).toBeInTheDocument();
  });

  it("未连接状态显示红色未连接", () => {
    renderWithTheme(<StatusBar isConnected={false} />);
    expect(screen.getByText("未连接")).toBeInTheDocument();
  });

  it("已连接悬停显示「已连接到 + 当前模型」，朝上且右对齐避免底缘/右缘裁切", () => {
    renderWithTheme(<StatusBar isConnected={true} modelName="deepseek-chat" />);
    const tip = screen.getByText("已连接").closest("[data-tooltip]");
    if (!tip) throw new Error("连接状态项缺少悬停提示");
    expect(tip).toHaveAttribute("data-tooltip", "已连接到 deepseek-chat");
    expect(tip).toHaveAttribute("data-tooltip-pos", "top");
    expect(tip).toHaveAttribute("data-tooltip-align", "right");
  });

  it("已连接但模型名未知时悬停回退为「已连接到 大模型」", () => {
    renderWithTheme(<StatusBar isConnected={true} />);
    const tip = screen.getByText("已连接").closest("[data-tooltip]");
    expect(tip).toHaveAttribute("data-tooltip", "已连接到 大模型");
  });

  it("未连接悬停显示「当前未连接大模型」，同样朝上弹出", () => {
    renderWithTheme(<StatusBar isConnected={false} />);
    const tip = screen.getByText("未连接").closest("[data-tooltip]");
    if (!tip) throw new Error("连接状态项缺少悬停提示");
    expect(tip).toHaveAttribute("data-tooltip", "当前未连接大模型");
    expect(tip).toHaveAttribute("data-tooltip-pos", "top");
    expect(tip).toHaveAttribute("data-tooltip-align", "right");
  });

  it("未连接且有错误信息时悬停附带失败原因", () => {
    renderWithTheme(
      <StatusBar isConnected={false} connectionError="健康检查请求失败" />
    );
    const tip = screen.getByText("未连接").closest("[data-tooltip]");
    expect(tip).toHaveAttribute(
      "data-tooltip",
      "当前未连接大模型：健康检查请求失败"
    );
  });

  it("显示 Plan/Act 模式切换按钮", () => {
    renderWithTheme(<StatusBar planMode={false} />);
    expect(screen.getByText("act")).toBeInTheDocument();
  });

  it("有编辑器光标时显示 Ln/Col", () => {
    renderWithTheme(<StatusBar editorCursor={{ line: 12, column: 7 }} />);
    const status = screen.getByTestId("editor-cursor-status");
    expect(status).toHaveTextContent("Ln");
    expect(status).toHaveTextContent("12");
    expect(status).toHaveTextContent("Col");
    expect(status).toHaveTextContent("7");
  });

  it("没有活动编辑器时不显示 Ln/Col", () => {
    renderWithTheme(<StatusBar />);
    expect(screen.queryByTestId("editor-cursor-status")).not.toBeInTheDocument();
  });

  it("planMode=true 时显示 plan 模式", () => {
    renderWithTheme(<StatusBar planMode={true} />);
    expect(screen.getByText("plan")).toBeInTheDocument();
  });

  it("Agent 模式标签直接显示模式名（不带「模式」前缀）", () => {
    renderWithTheme(<StatusBar />);
    expect(screen.getByText("构建")).toBeInTheDocument();
  });

  it("点击模式芯片展开下拉，且已下线的「编排」不再出现", () => {
    renderWithTheme(<StatusBar />);
    fireEvent.click(screen.getByText("构建"));
    for (const label of ["计划", "审查", "调试"]) {
      expect(screen.getByText(label)).toBeInTheDocument();
    }
    expect(screen.queryByText("编排")).not.toBeInTheDocument();
    // 每个可见模式都要有简短说明，避免用户面对几个名字无从选择
    expect(screen.getByText(/只读分析，不改文件/)).toBeInTheDocument();
    expect(screen.getByText(/只做代码审查不改代码/)).toBeInTheDocument();
  });

  it("当前模式下不允许直接跳转的目标会被禁用（Plan→Debug）", () => {
    renderWithTheme(<StatusBar />);
    fireEvent.click(screen.getByText("构建"));
    fireEvent.click(screen.getByText("计划"));
    fireEvent.click(screen.getByText("计划"));
    const debug = screen.getByText("调试").closest("button") as HTMLButtonElement;
    expect(debug).toBeDisabled();
    const review = screen.getByText("审查").closest("button") as HTMLButtonElement;
    expect(review).not.toBeDisabled();
  });

  it("点击 ACT/PLAN 会把 plan_mode 持久化到后端", () => {
    renderWithTheme(<StatusBar planMode={false} />);
    fireEvent.click(screen.getByText("act"));
    expect(invoke).toHaveBeenCalledWith("set_config", {
      key: "plan_mode",
      value: "true",
    });
  });

  it("终端按钮切换状态并触发回调", () => {
    const onToggleTerminal = vi.fn();
    renderWithTheme(
      <StatusBar terminalOpen={false} onToggleTerminal={onToggleTerminal} />
    );
    const btn = screen.getByRole("button", { name: "终端" });
    expect(btn).toHaveAttribute("aria-pressed", "false");
    fireEvent.click(btn);
    expect(onToggleTerminal).toHaveBeenCalledTimes(1);
  });

  describe("Ctx 分级：>60% 深黄，>80% 红", () => {
    it("阈值是「超过」，恰好 60% 仍为常态、恰好 80% 已是深黄（尚未红）", () => {
      expect(contextLevel(0)).toBe("normal");
      expect(contextLevel(0.6)).toBe("normal");
      expect(contextLevel(0.8)).toBe("warning");
    });

    it("分级与显示的百分比同一口径，避免「显示 80% 却标红」", () => {
      // 80.01% 显示仍是「80%」，因此不能提前判红（80.5% 才越线）
      expect(formatUsagePct(0.8001)).toBe("80");
      expect(contextLevel(0.8001)).toBe("warning");
      expect(formatUsagePct(0.805)).toBe("80.5");
      expect(contextLevel(0.805)).toBe("danger");
    });

    it("60% 与 80% 之上逐级升高", () => {
      expect(contextLevel(0.605)).toBe("warning");
      expect(contextLevel(0.75)).toBe("warning");
      expect(contextLevel(0.805)).toBe("danger");
      expect(contextLevel(1)).toBe("danger");
    });

    it("渲染后项上带出对应分级（接线断言，非纯函数断言）", () => {
      renderWithTheme(<StatusBar contextUsage={0.65} />);
      const ctx = document.querySelector('[data-gauge="ctx"]');
      expect(ctx?.getAttribute("data-gauge-level")).toBe("warning");
      // 深黄是本项目独有的语义色，只有挂上 text-warning-strong 才会变深黄
      expect(ctx?.className).toContain("text-warning-strong");
      expect(ctx?.className).not.toContain("text-warning ");
    });

    it("超过 80% 的 Ctx 渲染为红色", () => {
      renderWithTheme(<StatusBar contextUsage={0.85} />);
      const ctx = document.querySelector('[data-gauge="ctx"]');
      expect(ctx?.getAttribute("data-gauge-level")).toBe("danger");
      expect(ctx?.className).toContain("text-error");
      expect(screen.getByText("85%")).toBeInTheDocument();
    });

    it("常态下不额外上色，保持次级文本色", () => {
      renderWithTheme(<StatusBar contextUsage={0.3} />);
      const ctx = document.querySelector('[data-gauge="ctx"]');
      expect(ctx?.getAttribute("data-gauge-level")).toBe("normal");
      expect(ctx?.className).not.toContain("text-error");
      expect(ctx?.className).not.toContain("text-warning-strong");
    });
  });

  describe("Iter 分级：>80% 深黄，>90% 红", () => {
    it("按 current/max 比例分级", () => {
      expect(iterationLevel(80, 100)).toBe("normal");
      expect(iterationLevel(81, 100)).toBe("warning");
      expect(iterationLevel(85, 100)).toBe("warning");
      expect(iterationLevel(90, 100)).toBe("warning");
      expect(iterationLevel(91, 100)).toBe("danger");
      expect(iterationLevel(200, 200)).toBe("danger");
      // 默认上限 200 时判级口径：160 仍是常态，162 进黄，181 进红
      expect(iterationLevel(160, 200)).toBe("normal");
      expect(iterationLevel(162, 200)).toBe("warning");
      expect(iterationLevel(181, 200)).toBe("danger");
    });

    it("max 非正时按常态，避免除零放大成误报红色", () => {
      expect(iterationLevel(5, 0)).toBe("normal");
      expect(iterationLevel(5, -1)).toBe("normal");
    });

    it("渲染后项上带出对应分级", () => {
      renderWithTheme(<StatusBar currentIteration={85} maxIterations={100} />);
      const iter = document.querySelector('[data-gauge="iter"]');
      expect(iter?.getAttribute("data-gauge-level")).toBe("warning");
      // Iter 与 Ctx 共用同一深黄，状态栏里两项变色语义一致
      expect(iter?.className).toContain("text-warning-strong");
      expect(iter?.className).not.toContain("text-warning ");
      expect(screen.getByText("85/100")).toBeInTheDocument();
    });

    it("超过 90% 的 Iter 渲染为红色", () => {
      renderWithTheme(<StatusBar currentIteration={95} maxIterations={100} />);
      const iter = document.querySelector('[data-gauge="iter"]');
      expect(iter?.getAttribute("data-gauge-level")).toBe("danger");
      expect(iter?.className).toContain("text-error");
    });
  });
});
