import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { ModelTestFailureBadge } from "./ModelTestFailureBadge";

describe("ModelTestFailureBadge", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("悬停 200ms 后才显示最近一次测试结果", () => {
    render(
      <ModelTestFailureBadge
        message="连接测试超时（30 秒未收到流式响应）"
        at={1766000000000}
      />,
    );
    const badge = screen.getByLabelText("该模型最近一次测试不可用");
    fireEvent.mouseEnter(badge);
    // 199ms 时还不显示
    act(() => {
      vi.advanceTimersByTime(199);
    });
    expect(screen.queryByRole("tooltip")).toBeNull();
    // 到 200ms 显示
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(screen.getByRole("tooltip")).toHaveTextContent("连接测试超时");
  });

  it("移出后立即隐藏", () => {
    render(<ModelTestFailureBadge message="失败" />);
    const badge = screen.getByLabelText("该模型最近一次测试不可用");
    fireEvent.mouseEnter(badge);
    act(() => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.getByRole("tooltip")).toBeInTheDocument();
    fireEvent.mouseLeave(badge);
    expect(screen.queryByRole("tooltip")).toBeNull();
  });
});
