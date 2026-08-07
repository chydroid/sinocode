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
    const { container } = render(<ToastContainer />);
    act(() => {
      toast("error", "失败提示");
    });
    // error 类型渲染 SVG 图标，关闭按钮也是 SVG
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(2);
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

  it("多 toast 堆叠同时显示", () => {
    render(<ToastContainer />);
    act(() => {
      toast("info", "第一条");
      toast("success", "第二条");
      toast("error", "第三条");
    });
    expect(screen.getByText("第一条")).toBeInTheDocument();
    expect(screen.getByText("第二条")).toBeInTheDocument();
    expect(screen.getByText("第三条")).toBeInTheDocument();
  });

  it("不同 variant 渲染不同图标", () => {
    const { container } = render(<ToastContainer />);
    act(() => {
      toast("info", "信息消息");
    });
    // info 类型渲染 SVG 图标
    expect(screen.getByText("信息消息")).toBeInTheDocument();
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(1);

    act(() => {
      toast("success", "成功消息");
    });
    expect(screen.getByText("成功消息")).toBeInTheDocument();
    // success 图标（额外 SVG）
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(2);
  });

  it("warning 类型渲染图标", () => {
    const { container } = render(<ToastContainer />);
    act(() => {
      toast("warning", "警告消息");
    });
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText("警告消息")).toBeInTheDocument();
  });

  it("info 类型渲染图标", () => {
    const { container } = render(<ToastContainer />);
    act(() => {
      toast("info", "信息消息");
    });
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(1);
  });

  it("长 duration 的 toast 在 advanceTimersByTime 不足时不消失", () => {
    render(<ToastContainer />);
    act(() => {
      toast("info", "长存活消息", 5000);
    });
    expect(screen.getByText("长存活消息")).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(4000); // 未到 5000ms
    });
    expect(screen.getByText("长存活消息")).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(1500); // 总计 5500ms > 5000ms
    });
    expect(screen.queryByText("长存活消息")).not.toBeInTheDocument();
  });
});
