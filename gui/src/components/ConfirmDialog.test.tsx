import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { ConfirmDialog } from "./ConfirmDialog";

describe("ConfirmDialog", () => {
  const defaultProps = {
    open: true,
    title: "确认操作",
    message: "确定要删除这个文件吗？",
    onConfirm: vi.fn(),
    onCancel: vi.fn(),
  };

  it("open=false 时不渲染任何内容", () => {
    const { container } = render(<ConfirmDialog {...defaultProps} open={false} />);
    expect(container.firstChild).toBeNull();
  });

  it("open=true 时渲染标题和消息", () => {
    render(<ConfirmDialog {...defaultProps} />);
    expect(screen.getByText("确认操作")).toBeInTheDocument();
    expect(screen.getByText("确定要删除这个文件吗？")).toBeInTheDocument();
  });

  it("点击确认按钮调用 onConfirm", () => {
    const onConfirm = vi.fn();
    render(<ConfirmDialog {...defaultProps} onConfirm={onConfirm} />);
    fireEvent.click(screen.getByText("确认"));
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("点击取消按钮调用 onCancel", () => {
    const onCancel = vi.fn();
    render(<ConfirmDialog {...defaultProps} onCancel={onCancel} />);
    fireEvent.click(screen.getByText("取消"));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("点击背景遮罩调用 onCancel", () => {
    const onCancel = vi.fn();
    const { container } = render(<ConfirmDialog {...defaultProps} onCancel={onCancel} />);
    const backdrop = container.querySelector(".fixed.inset-0");
    expect(backdrop).not.toBeNull();
    fireEvent.click(backdrop!);
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("variant=danger 渲染警告图标", () => {
    render(<ConfirmDialog {...defaultProps} variant="danger" />);
    expect(document.querySelector(".text-error")).not.toBeNull();
  });

  it("自定义 confirmLabel 和 cancelLabel 显示", () => {
    render(
      <ConfirmDialog
        {...defaultProps}
        confirmLabel="删除"
        cancelLabel="保留"
      />
    );
    expect(screen.getByText("删除")).toBeInTheDocument();
    expect(screen.getByText("保留")).toBeInTheDocument();
  });
});
