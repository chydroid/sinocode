import { describe, it, expect, beforeEach, vi } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { CompactionSummaryCard } from "./cards";
import { ThemeProvider } from "../../contexts/ThemeContext";
import type { ChatDisplayItem } from "../../utils/chatTransformers";

type CompactionItem = Extract<ChatDisplayItem, { type: "compaction_summary" }>;

const makeItem = (overrides: Partial<CompactionItem> = {}): CompactionItem => ({
  type: "compaction_summary",
  header: "会话上下文已自动压缩。",
  body: "压缩前完成了 A、B 两项工作。",
  readFiles: [],
  modifiedFiles: [],
  ...overrides,
});

// 展开后详情用 MarkdownContent（依赖 ThemeProvider）；jsdom 无 matchMedia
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

const renderCard = (item: CompactionItem) =>
  render(
    <ThemeProvider>
      <CompactionSummaryCard item={item} />
    </ThemeProvider>,
  );

describe("CompactionSummaryCard（v1.0.479 分隔提示样式）", () => {
  it("提示行不再带卡片外框，两侧渲染分隔线", () => {
    const { container } = renderCard(makeItem());
    // 整行是 button，热区覆盖整行宽度
    const row = screen.getByRole("button", { name: /会话上下文已自动压缩/ });
    expect(row).toHaveAttribute("aria-expanded", "false");
    expect(row.className).toContain("w-full");

    // 外层无边框/背景/圆角等容器感样式
    const root = container.firstElementChild as HTMLElement;
    expect(root.className).not.toContain("border");
    expect(root.className).not.toContain("bg-");
    expect(root.className).not.toContain("rounded");

    // 文字两侧各一条分隔线（h-px 的 aria-hidden span）
    const lines = row.querySelectorAll('span[aria-hidden="true"].h-px');
    expect(lines.length).toBe(2);
  });

  it("点击整行展开详情，再次点击收起", () => {
    renderCard(makeItem({ body: "压缩前完成了 A、B 两项工作。" }));
    const row = screen.getByRole("button", { name: /会话上下文已自动压缩/ });
    expect(screen.queryByText(/压缩前完成了/)).toBeNull();

    fireEvent.click(row);
    expect(row).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText(/压缩前完成了/)).toBeTruthy();

    fireEvent.click(row);
    expect(row).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText(/压缩前完成了/)).toBeNull();
  });

  it("有原始消息快照时可继续展开「查看被压缩的原始消息」", () => {
    renderCard(
      makeItem({
        source: [{ role: "user", content: "请把两份报送合并为一份" }],
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: /会话上下文已自动压缩/ }));

    const srcBtn = screen.getByRole("button", { name: "查看被压缩的原始消息" });
    expect(srcBtn).toHaveAttribute("aria-expanded", "false");

    fireEvent.click(srcBtn);
    expect(screen.getByText("请把两份报送合并为一份")).toBeTruthy();
  });
});
