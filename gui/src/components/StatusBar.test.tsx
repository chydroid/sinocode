import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, cleanup } from "@testing-library/react";
import StatusBar from "./StatusBar";
import { ThemeProvider } from "../contexts/ThemeContext";

function renderWithTheme(ui: React.ReactElement) {
  return render(<ThemeProvider>{ui}</ThemeProvider>);
}

describe("StatusBar", () => {
  beforeEach(() => {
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

  it("显示 Plan/Act 模式切换按钮", () => {
    renderWithTheme(<StatusBar planMode={false} />);
    expect(screen.getByText("act")).toBeInTheDocument();
  });

  it("planMode=true 时显示 plan 模式", () => {
    renderWithTheme(<StatusBar planMode={true} />);
    expect(screen.getByText("plan")).toBeInTheDocument();
  });
});
