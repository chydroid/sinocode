import { describe, it, expect, beforeEach, vi } from "vitest";
import { render } from "@testing-library/react";
import { MarkdownRenderer } from "./MarkdownRenderer";
import { ThemeProvider } from "../contexts/ThemeContext";

// 本文件最初是「代码卡片 DOM 结构」的探针（用真实渲染 dump 结构确认卡片挂在哪个节点）。
// 探针产物被会话保护机制留在原地、不能改名，因此这里保留一条同样有价值、
// 且与 codeCard.test.tsx 不重复的守卫用例外：
//   MarkdownRenderer 被聊天消息与 Markdown 文件预览共用，而历史单测普遍只包
//   ThemeProvider，不包 I18nProvider。新增文案若直接调必抛的 useI18n()，会把这些
//   既有渲染测试全部打挂。因此复制按钮的文案必须走 useI18nOptional()（缺 Provider
//   时回退中文静态字典）。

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

describe("MarkdownRenderer 无 I18nProvider 时的兼容性", () => {
  it("只包 ThemeProvider 也能渲染，复制按钮回退中文文案", () => {
    const { container } = render(
      <ThemeProvider>
        <MarkdownRenderer content={"```\nhello\n```"} />
      </ThemeProvider>,
    );

    const button = container.querySelector(".md-code-card-copy");
    expect(button).not.toBeNull();
    expect(button!.textContent).toContain("复制");
    expect(button!.getAttribute("aria-label")).toBe("复制这段代码卡片的全部内容");
  });
});
