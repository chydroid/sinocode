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
// 设置约定：0 = 永不折叠；>0 = 思考结束后整轮超长时折叠并保留前 N 字符。
describe("ReasoningBlocks 思考折叠设置", () => {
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

  it("previewLen=20 时，完成态超长思考自动折叠为前 20 字符预览，点击可展开", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning={LONG} isStreaming={false} reasoningPreviewLen={20} />,
    );
    // 折叠态：仅保留前 20 字符 + 省略号，尾部内容不在 DOM 中
    expect(container.textContent).toContain(HEAD);
    expect(container.textContent).not.toContain(TAIL);

    // 点击展开按钮后全文出现
    const expandBtn = screen.getByLabelText("展开此思考过程");
    fireEvent.click(expandBtn);
    expect(container.textContent).toContain(TAIL);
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
    expect(container.textContent).toContain("实时输出中");
  });

  it("previewLen=0（不折叠）时流式进行中超长思考也完整展开", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning={LONG} isStreaming={true} reasoningPreviewLen={0} />,
    );
    expect(container.textContent).toContain(HEAD);
    expect(container.textContent).toContain(TAIL);
    expect(container.textContent).not.toContain("实时输出中");
  });

  it("流式内容未超过 previewLen 时正常展开，不显示实时折叠提示", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning="短思考" isStreaming={true} reasoningPreviewLen={200} />,
    );
    expect(container.textContent).toContain("短思考");
    expect(container.textContent).not.toContain("实时输出中");
  });

  it("思考长度未超过 previewLen 时不折叠，也不显示收起按钮", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning="短思考" isStreaming={false} reasoningPreviewLen={200} />,
    );
    expect(container.textContent).toContain("短思考");
    expect(screen.queryByLabelText("收起此思考过程")).toBeNull();
    expect(screen.queryByLabelText("展开此思考过程")).toBeNull();
  });

  it("未传 previewLen 时沿用默认值 150：超长完成态折叠", () => {
    const { container } = renderWithTheme(
      <ReasoningBlocks reasoning={LONG} isStreaming={false} />,
    );
    // 默认 150：尾部内容（TAIL 仅在 190 字符串末尾出现）应被折叠隐藏
    expect(container.textContent).not.toContain(TAIL);
    expect(screen.getByLabelText("展开此思考过程")).toBeTruthy();
  });
});
