import { describe, it, expect, beforeEach, afterEach } from "vitest";
import { render, screen, act, fireEvent } from "@testing-library/react";
import ToastHistory from "./ToastHistory";
import { clearToastHistory, toastApi, toastWithAction } from "./Toast";

describe("ToastHistory", () => {
  beforeEach(() => {
    clearToastHistory();
  });

  afterEach(() => {
    clearToastHistory();
  });

  it("空历史展示空状态", () => {
    render(<ToastHistory />);
    expect(screen.getByText("暂无提示记录")).toBeInTheDocument();
    expect(screen.getByText("(0/0)")).toBeInTheDocument();
  });

  it("以列表展示时间、类型和内容，最新一条在最上面", () => {
    render(<ToastHistory />);
    act(() => {
      toastApi.success("第一条成功");
      toastApi.error("第二条失败");
      toastApi.warning("第三条警告");
    });

    const rows = screen.getAllByTestId("toast-history-row");
    expect(rows).toHaveLength(3);
    expect(rows[0]).toHaveTextContent("第三条警告");
    expect(rows[0]).toHaveTextContent("警告");
    expect(rows[1]).toHaveTextContent("第二条失败");
    expect(rows[1]).toHaveTextContent("错误");
    expect(rows[2]).toHaveTextContent("第一条成功");
    expect(rows[2]).toHaveTextContent("成功");
    // 每行都带时间（HH:MM:SS）
    expect(rows[0].textContent).toMatch(/\d{2}:\d{2}:\d{2}/);
    expect(screen.getByText("(3/3)")).toBeInTheDocument();
  });

  it("带操作按钮的提示会显示操作文案", () => {
    render(<ToastHistory />);
    act(() => {
      toastWithAction("info", "需要配置", {
        label: "去设置",
        onClick: () => {},
      });
    });
    const [row] = screen.getAllByTestId("toast-history-row");
    expect(row).toHaveTextContent("操作：去设置");
  });

  it("按类型筛选", () => {
    render(<ToastHistory />);
    act(() => {
      toastApi.success("成功消息");
      toastApi.error("错误消息");
    });
    fireEvent.click(screen.getByRole("button", { name: "错误" }));

    const rows = screen.getAllByTestId("toast-history-row");
    expect(rows).toHaveLength(1);
    expect(rows[0]).toHaveTextContent("错误消息");
    expect(screen.getByText("(1/2)")).toBeInTheDocument();
  });

  it("清空后回到空状态", () => {
    render(<ToastHistory />);
    act(() => {
      toastApi.info("待清空");
    });
    fireEvent.click(screen.getByLabelText("清空提示记录"));
    expect(screen.getByText("暂无提示记录")).toBeInTheDocument();
    expect(screen.queryAllByTestId("toast-history-row")).toHaveLength(0);
  });
});
