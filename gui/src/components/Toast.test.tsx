import { describe, it, expect, beforeEach, afterEach } from "vitest";
import { render, screen, act } from "@testing-library/react";
import { ToastContainer, toast } from "./Toast";

describe("Toast", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("toast() 调用后渲染对应消息", () => {
    render(<ToastContainer />);
    act(() => {
      toast("success", "操作成功");
    });
    expect(screen.getByText("操作成功")).toBeInTheDocument();
  });

  it("不同类型渲染对应图标", () => {
    render(<ToastContainer />);
    act(() => {
      toast("error", "失败提示");
    });
    expect(screen.getByText("✕")).toBeInTheDocument();
    expect(screen.getByText("失败提示")).toBeInTheDocument();
  });

  it("duration 后自动消失", () => {
    render(<ToastContainer />);
    act(() => {
      toast("info", "短暂提示", 1000);
    });
    expect(screen.getByText("短暂提示")).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(1100);
    });
    expect(screen.queryByText("短暂提示")).not.toBeInTheDocument();
  });
});
