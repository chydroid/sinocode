import { describe, it, expect } from "vitest";
import { render, screen } from "@testing-library/react";
import React from "react";
import { I18nProvider } from "../../i18n";
import { ToolDetailSlotView, registerToolDetailRenderer } from "./tool-details";
import type { ToolCallDisplayItem } from "../../utils/chatTransformers";

const makeItem = (overrides: Partial<ToolCallDisplayItem> = {}): ToolCallDisplayItem => ({
  type: "tool_call",
  call_id: "c1",
  tool_name: "read_file",
  status: "success",
  tool_args: {},
  ...overrides,
});

const renderSlot = (slot: "body" | "expanded", item: ToolCallDisplayItem) =>
  render(
    <I18nProvider>
      <ToolDetailSlotView slot={slot} item={item} />
    </I18nProvider>
  );

describe("ToolDetailSlotView：工具详情渲染注册表", () => {
  it("未注册的工具不渲染任何详情", () => {
    const { container } = renderSlot("body", makeItem({ tool_name: "__未注册工具__" }));
    expect(container.querySelector(".border-t")).toBeNull();
  });

  it("子代理工具在 body 插槽渲染执行明细（成败计数与逐项摘要）", () => {
    renderSlot(
      "body",
      makeItem({
        tool_name: "run_subagents_parallel",
        status: "success",
        subagentProgress: {
          entries: [
            { name: "审查 A", success: true, detail: "通过" },
            { name: "审查 B", success: false, detail: "编译失败" },
          ],
          completed: 2,
          total: 2,
        },
      })
    );
    expect(screen.getByText(/1 成功 \/ 1 失败/)).toBeInTheDocument();
    expect(screen.getByText("审查 A")).toBeInTheDocument();
    expect(screen.getByText("审查 B")).toBeInTheDocument();
    expect(screen.getByText("编译失败")).toBeInTheDocument();
  });

  it("运行中的子代理额外显示当前动作", () => {
    renderSlot(
      "body",
      makeItem({
        tool_name: "run_subagents_parallel",
        status: "running",
        subagentProgress: {
          entries: [{ name: "审查 A", success: true, detail: "" }],
          completed: 1,
          total: 3,
          action: { name: "审查 C", action: "正在读取文件" },
        },
      })
    );
    expect(screen.getByText("正在读取文件")).toBeInTheDocument();
    expect(screen.getByText(/1 成功/)).toBeInTheDocument();
  });

  it("没有明细时不渲染子代理区块", () => {
    const { container } = renderSlot(
      "body",
      makeItem({ tool_name: "run_subagents_parallel", subagentProgress: undefined })
    );
    expect(container.querySelector(".border-t")).toBeNull();
  });

  it("multi_file_edit 在 expanded 插槽列出改动文件（>1 个才显示）", () => {
    renderSlot(
      "expanded",
      makeItem({
        tool_name: "multi_file_edit",
        tool_args: { edits: [{ file_path: "a.ts" }, { file_path: "b.ts" }] },
      })
    );
    expect(screen.getByText("修改的文件 (2):")).toBeInTheDocument();
    // 每个文件一行：文件名 + 完整路径（短路径时两者相同）
    expect(screen.getAllByText("a.ts").length).toBe(2);
    expect(screen.getAllByText("b.ts").length).toBe(2);
  });

  it("multi_file_edit 只有单个文件时不显示列表", () => {
    const { container } = renderSlot(
      "expanded",
      makeItem({ tool_name: "multi_file_edit", tool_args: { edits: [{ file_path: "a.ts" }] } })
    );
    expect(container.querySelector(".border-t")).toBeNull();
  });

  it("未成功的 multi_file_edit 不显示文件列表", () => {
    const { container } = renderSlot(
      "expanded",
      makeItem({
        tool_name: "multi_file_edit",
        status: "error",
        tool_args: { edits: [{ file_path: "a.ts" }, { file_path: "b.ts" }] },
      })
    );
    expect(container.querySelector(".border-t")).toBeNull();
  });

  it("可注册自定义工具详情，仅影响对应插槽", () => {
    registerToolDetailRenderer("body", "__custom_tool__", () => <div>自定义详情</div>);
    renderSlot("body", makeItem({ tool_name: "__custom_tool__" }));
    expect(screen.getByText("自定义详情")).toBeInTheDocument();
  });
});
