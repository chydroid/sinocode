import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, fireEvent, act } from "@testing-library/react";
import { MarkdownRenderer } from "./MarkdownRenderer";
import { ThemeProvider } from "../contexts/ThemeContext";
import { I18nProvider } from "../i18n";

// 「代码卡片左下角复制按钮」回归契约。
//
// 需求：聊天里那张「新会话交接提示词」卡片（``` 围栏）只能鼠标拖选，长文本复制不便；
// 要求在卡片左下角（卡片边框**外部**、下方分隔线之上）加一键复制按钮。
//
// 这里锁的是三件事，任何一条被改回去都算破坏需求：
// 1. 结构：围栏代码块被 .md-code-card 包住，复制条是 pre 的兄弟、排在 pre 之后
//    （兄弟顺序 = 落在卡片边框外部，而不是压进代码区）；
// 2. 内容：复制的是原始代码文本（不是 Prism/shiki 高亮后的 token HTML）；
// 3. 边界：流式输出中、以及 mermaid 图（由 MermaidDiagram 自渲染）不出现复制条。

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

/// jsdom 没有 navigator.clipboard；按用例替换，避免跨用例串状态
function stubClipboard(writeText: (text: string) => Promise<void>) {
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });
}

afterEach(() => {
  // @ts-expect-error 清理测试期注入的伪 clipboard
  delete navigator.clipboard;
});

function renderMarkdown(content: string, streaming = false) {
  return render(
    <ThemeProvider>
      <I18nProvider>
        <MarkdownRenderer content={content} preprocess streaming={streaming} />
      </I18nProvider>
    </ThemeProvider>,
  );
}

/// 真实聊天里的那种卡片：``` 围栏、无语言标记、内容是多行中文交接提示词
const HANDOFF_CARD = [
  "【新会话交接提示词 — SinoCode 消息渠道补齐任务】",
"",
"## 原始任务目标",
'"其实我现在担心咱们的消息渠道还有连接不上的。"',
"",
"## 待做清单（按序）",
"1. 新建 gui/src-tauri/src/qq.rs",
"2. Cargo.toml 加 tokio-tungstenite 直接依赖",
].join("\n");

describe("MarkdownRenderer 代码卡片复制按钮", () => {
  it("围栏代码块渲染为「卡片 + 卡片外复制条」，复制条紧随 pre 之后", () => {
    const { container } = renderMarkdown("```\n" + HANDOFF_CARD + "\n```");

    const card = container.querySelector(".md-code-card");
    expect(card).not.toBeNull();
    const pre = card!.querySelector(".md-code-card-pre");
    expect(pre).not.toBeNull();

    const bar = card!.querySelector('[data-testid="md-code-card-bar"]');
    expect(bar).not.toBeNull();
    // 复制条必须是 pre 之后的兄弟节点：卡片边框内只有代码，按钮在其外部
    expect(pre!.nextElementSibling).toBe(bar);
    expect(pre!.contains(bar)).toBe(false);

    // 按钮在复制条内、靠左对齐由 CSS 负责（这里只锁结构与语义）
    const button = screen.getByRole("button", { name: "复制这段代码卡片的全部内容" });
    expect(bar!.contains(button)).toBe(true);
  });

  it("带语言高亮的围栏同样有复制条，且复制的是高亮前的原始代码", async () => {
    const written: string[] = [];
    stubClipboard(async (text: string) => {
      written.push(text);
    });

    const { container } = renderMarkdown("```ts\nconst a: number = 42;\n```");
    expect(container.querySelector(".md-code-card")).not.toBeNull();
    const button = screen.getByRole("button", { name: "复制这段代码卡片的全部内容" });

    await act(async () => {
      fireEvent.click(button);
    });
    // Prism 把代码拆成 <span class="token">，复制必须还原成纯文本
    expect(written[0]).toBe("const a: number = 42;");
  });

  it("点击复制的是原始代码文本（不含高亮 token 包装）", async () => {
    const written: string[] = [];
    stubClipboard(async (text: string) => {
      written.push(text);
    });

    renderMarkdown("```\n" + HANDOFF_CARD + "\n```");
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "复制这段代码卡片的全部内容" }));
    });

    expect(written).toHaveLength(1);
    // 原文逐字复制：中文、列表编号、文件路径都保留
    expect(written[0]).toContain("【新会话交接提示词 — SinoCode 消息渠道补齐任务】");
    expect(written[0]).toContain("2. Cargo.toml 加 tokio-tungstenite 直接依赖");
    // 不得把围栏符号/HTML 标签带进来
    expect(written[0]).not.toContain("```");
    expect(written[0]).not.toContain("<code");
    expect(written[0]).not.toContain("token");
    // 行结构与原文一致（换行未被压平）
    expect(written[0]!.split("\n").length).toBe(HANDOFF_CARD.split("\n").length);
  });

  it("复制成功后按钮切到「已复制」，随后恢复", async () => {
    stubClipboard(async () => {});
    vi.useFakeTimers();

    renderMarkdown("```\nhello\n```");
    const button = screen.getByRole("button", { name: "复制这段代码卡片的全部内容" });

    await act(async () => {
      fireEvent.click(button);
    });
    expect(button).toHaveTextContent("已复制");

    await act(async () => {
      vi.advanceTimersByTime(1600);
    });
    expect(button).toHaveTextContent("复制");
    vi.useRealTimers();
  });

  it("剪贴板被拒绝时提示失败，按钮不变", () => {
    stubClipboard(async () => {
      throw new Error("denied");
    });

    renderMarkdown("```\nabc\n```");
    const button = screen.getByRole("button", { name: "复制这段代码卡片的全部内容" });
    fireEvent.click(button);
    expect(button).toHaveTextContent("复制");
  });

  it("流式输出中不渲染复制条（内容还在变，且避免每帧重建按钮）", () => {
    const { container } = renderMarkdown("```\nstreaming\n```", true);
    expect(container.querySelector(".md-code-card")).not.toBeNull();
    expect(container.querySelector('[data-testid="md-code-card-bar"]')).toBeNull();
  });

  it("mermaid 图不追加复制条（由 MermaidDiagram 自己渲染）", () => {
    const { container } = renderMarkdown("```mermaid\ngraph TD; A-->B;\n```");
    expect(container.querySelector('[data-testid="md-code-card-bar"]')).toBeNull();
  });
});
