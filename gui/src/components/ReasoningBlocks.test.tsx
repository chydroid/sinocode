import { describe, it, expect, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { ReasoningBlocks } from "./ChatPanel";
import { ThemeProvider } from "../contexts/ThemeContext";

// MarkdownRenderer 依赖 ThemeProvider；用 wrapper 包裹被测组件
function renderWithTheme(ui: React.ReactElement) {
  return render(<ThemeProvider>{ui}</ThemeProvider>);
}

// jsdom 不提供 matchMedia，ThemeProvider 初始化主题时需要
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
  localStorage.clear();
});

// 「思考折叠预览字符数」设置（reasoning_preview_len）的回归测试。
// 设置约定：0 = 永不折叠；>0 = 流式期间超出只显示尾部 N 字；完成态超长思考
// 由全局开关（Ctrl+T / /thoughts，hidden 属性）统一收起/展开，不再按长度自动折叠。
// 与 TUI 同源：全局收起后每条只显示一行折叠占位，点击可单独展开。
describe("ReasoningBlocks 思考显示控制", () => {
  // 用 0..99 拼接的数字串（190 字符）：任意 10 字符窗口唯一，
  // 避免重复文本让「头部包含尾部」类断言失真。
  const LONG = Array.from({ length: 100 }, (_, i) => String(i)).join("");
  const HEAD = LONG.slice(0, 20); // "01234567891011121314"
  const TAIL = LONG.slice(-10); // "9596979899"，仅末尾出现

  it("previewLen=0（设置为不折叠）时，完成态超长思考也完整展开", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning={LONG} isStreaming={false} reasoningPreviewLen={0} />,
    );
    expect(container.textContent).toContain(HEAD);
    expect(container.textContent).toContain(TAIL);
    // 不应出现折叠态的「展开此思考过程」按钮
    expect(screen.queryByLabelText("展开此思考过程")).toBeNull();
  });

  it("默认展开态：完成态超长思考也完整显示（折叠统一走 Ctrl+T 全局开关，与 TUI 一致）", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning={LONG} isStreaming={false} reasoningPreviewLen={20} />,
    );
    expect(container.textContent).toContain(HEAD);
    expect(container.textContent).toContain(TAIL);
    // 展开态没有可点的收起按钮：收起只能由全局 Ctrl+T 触发
    expect(screen.queryByLabelText("展开此思考过程")).toBeNull();
    expect(screen.queryByLabelText("收起此思考过程")).toBeNull();
  });

  it("流式进行中设置同样生效：超长时只显示最新 previewLen 字符（尾部），头部不渲染", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning={LONG} isStreaming={true} reasoningPreviewLen={20} />,
    );
    // 流式期间保留尾部（最新流出的内容）
    expect(container.textContent).toContain(TAIL);
    // 头部被实时折叠，不在 DOM 中
    expect(container.textContent).not.toContain(HEAD);
    // 流式态不出现完成态的"展开此思考过程"按钮
    expect(screen.queryByLabelText("展开此思考过程")).toBeNull();
    // 有实时折叠提示
    expect(container.textContent).toContain("仅显示最新 20 字");
  });

  it("previewLen=0（不折叠）时流式进行中超长思考也完整展开", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning={LONG} isStreaming={true} reasoningPreviewLen={0} />,
    );
    expect(container.textContent).toContain(HEAD);
    expect(container.textContent).toContain(TAIL);
    expect(container.textContent).not.toContain("仅显示最新");
  });

  it("流式内容未超过 previewLen 时正常展开，不显示实时折叠提示", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning="短思考" isStreaming={true} reasoningPreviewLen={200} />,
    );
    expect(container.textContent).toContain("短思考");
    expect(container.textContent).not.toContain("仅显示最新");
  });

  it("思考内容为空时不渲染占位行（与 TUI 一致）", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning="   " isStreaming={false} reasoningPreviewLen={150} hidden />,
    );
    expect(container.textContent).toBe("");
  });

  it("全局折叠（hidden）：完成态只显示一行折叠占位，正文不在 DOM 中", () => {
    const onToggleExpand = vi.fn();
    const { container } = renderWithTheme(
      <ReasoningBlocks
        reasoning={LONG}
        isStreaming={false}
        reasoningPreviewLen={20}
        hidden
        onToggleExpand={onToggleExpand}
      />,
    );
    // 占位行带字数（非空白字符数），正文头部/尾部都不渲染
    expect(container.textContent).toContain("已折叠思考");
    expect(container.textContent).toContain("190 字");
    expect(container.textContent).not.toContain(TAIL);
    expect(container.textContent).not.toContain(HEAD);
    // 点击占位行：请求展开这一条
    const expandBtn = screen.getByLabelText("展开此思考过程");
    fireEvent.click(expandBtn);
    expect(onToggleExpand).toHaveBeenCalledTimes(1);
  });

  it("全局折叠（hidden）：流式进行中连标题/正文一起隐藏（「思考中」状态行由 Footer 保留）", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning={LONG} isStreaming={true} reasoningPreviewLen={20} hidden />,
    );
    expect(container.textContent).toBe("");
  });

  it("全局折叠 + 单条点开（expanded）：显示完整思考，点标题收起这一条", () => {
    const onToggleExpand = vi.fn();
    const { container } = renderWithTheme(
      <ReasoningBlocks
        reasoning={LONG}
        isStreaming={false}
        reasoningPreviewLen={20}
        hidden
        expanded
        onToggleExpand={onToggleExpand}
      />,
    );
    expect(container.textContent).toContain(HEAD);
    expect(container.textContent).toContain(TAIL);
    expect(container.textContent).toContain("已展开思考");
    const collapseBtn = screen.getByLabelText("收起此思考过程");
    fireEvent.click(collapseBtn);
    expect(onToggleExpand).toHaveBeenCalledTimes(1);
  });
});
