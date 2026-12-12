import { act, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ThinkingTip } from "./thinking-tip";
import {
  BUILTIN_THINKING_TIPS,
  DEFAULT_THINKING_TIPS_SETTINGS,
  __resetThinkingTipRotationForTest,
  saveThinkingTipsSettings,
  type ThinkingTipsSettings,
} from "../../services/thinkingTips";

const tipNode = (container: HTMLElement) => container.querySelector('[data-testid="thinking-tip"]');

/// 保存设置：未给出的字段用默认值补齐，测试只写关心的字段。
const save = (overrides: Partial<ThinkingTipsSettings>) =>
  saveThinkingTipsSettings({ ...DEFAULT_THINKING_TIPS_SETTINGS, ...overrides });

describe("ThinkingTip（思考中右侧轮换提示）", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
    __resetThinkingTipRotationForTest();
  });

  afterEach(() => {
    __resetThinkingTipRotationForTest();
    vi.useRealTimers();
  });

  it("按顺序模式显示自定义条目，默认字号 14px 且与状态文字间隔两个字", () => {
    save({ enabled: true, mode: "custom", customText: "第一条提示\n第二条提示", order: "sequential" });
    const { container } = render(<ThinkingTip />);
    const node = tipNode(container);
    expect(node).not.toBeNull();
    expect(node!.textContent).toBe("第一条提示");
    expect((node as HTMLElement).style.fontSize).toBe("14px");
    expect(node!.className).toContain("ml-[2rem]");
    expect(node!.getAttribute("aria-hidden")).toBe("true");
  });

  it("每 4.5 秒切换到下一条", () => {
    save({ enabled: true, mode: "custom", customText: "甲条\n乙条", order: "sequential" });
    const { container } = render(<ThinkingTip />);
    expect(tipNode(container)!.textContent).toBe("甲条");
    act(() => {
      vi.advanceTimersByTime(4500);
    });
    expect(tipNode(container)!.textContent).toBe("乙条");
  });

  it("关闭开关后不渲染任何提示", () => {
    save({ enabled: false });
    const { container } = render(<ThinkingTip />);
    expect(tipNode(container)).toBeNull();
  });

  it("自定义为空时回落到内置提示", () => {
    save({ enabled: true, mode: "custom", customText: "   ", order: "sequential" });
    const { container } = render(<ThinkingTip />);
    expect(tipNode(container)!.textContent).toBe(BUILTIN_THINKING_TIPS[0]);
  });

  it("设置变更即时生效（无需重开聊天面板）", () => {
    save({ enabled: true, mode: "custom", customText: "旧内容", order: "sequential" });
    const { container } = render(<ThinkingTip />);
    expect(tipNode(container)!.textContent).toBe("旧内容");
    act(() => {
      save({ enabled: true, mode: "custom", customText: "新内容", order: "sequential" });
    });
    expect(tipNode(container)!.textContent).toBe("新内容");
  });

  it("随机洗牌模式也会显示内容（且不因重渲染卡在空状态）", () => {
    save({ enabled: true, mode: "mixed", customText: "我的名言", order: "shuffle" });
    const { container } = render(<ThinkingTip />);
    const text = tipNode(container)?.textContent ?? "";
    expect(text.length).toBeGreaterThan(0);
    expect(BUILTIN_THINKING_TIPS.includes(text) || text === "我的名言").toBe(true);
  });

  it("默认斜体；自定义颜色以内联样式生效", () => {
    save({ enabled: true, mode: "custom", customText: "样式测试", order: "sequential" });
    const { container } = render(<ThinkingTip />);
    const node = tipNode(container)!;
    expect(node.className).toContain("italic");
    expect(node.className).toContain("thinking-tip");
    expect((node as HTMLElement).style.color).toBe("");

    act(() => {
      save({
        enabled: true,
        mode: "custom",
        customText: "样式测试",
        order: "sequential",
        fontStyle: "normal",
        color: "#22d3ee",
      });
    });
    const updated = tipNode(container)!;
    expect(updated.className).toContain("not-italic");
    expect((updated as HTMLElement).style.color).toBe("rgb(34, 211, 238)");
  });

  it("自定义字号与字体以内联样式生效", () => {
    save({
      enabled: true,
      mode: "custom",
      customText: "字号字体测试",
      order: "sequential",
      fontSize: 20,
      fontFamily: "Georgia, serif",
    });
    const { container } = render(<ThinkingTip />);
    const node = tipNode(container) as HTMLElement;
    expect(node.style.fontSize).toBe("20px");
    expect(node.style.fontFamily).toBe("Georgia, serif");
  });
});
