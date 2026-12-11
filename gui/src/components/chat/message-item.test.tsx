import React from "react";
import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { I18nProvider } from "../../i18n";
import type { ToolCallDisplayItem } from "../../utils/chatTransformers";
import { MessageItem } from "./message-item";

const makeItem = (overrides: Partial<ToolCallDisplayItem> = {}): ToolCallDisplayItem => ({
  type: "tool_call",
  call_id: "call-1",
  tool_name: "run_command",
  status: "running",
  tool_args: {},
  ...overrides,
});

/// 渲染折叠态（isExpanded=false）的工具卡片：intent 必须不依赖展开也能看到。
const renderCollapsed = (item: ToolCallDisplayItem) =>
  render(
    <I18nProvider>
      <MessageItem
        item={item}
        index={0}
        isStreaming={false}
        isExpanded={false}
        onToggleExpand={vi.fn()}
        onApproval={vi.fn()}
        isRunning
      />
    </I18nProvider>
  );

describe("工具卡片 intent 行", () => {
  it("运行中的卡片在工具名下一行显示 intent（无需展开）", () => {
    renderCollapsed(
      makeItem({
        tool_args: { command: "cargo test", intent: "跑一遍核心单测确认改动没回归" },
      })
    );
    expect(screen.getByText("跑一遍核心单测确认改动没回归")).toBeInTheDocument();
    expect(screen.getByText("意图：")).toBeInTheDocument();
  });

  it("已完成的卡片同样保留 intent 行", () => {
    renderCollapsed(
      makeItem({
        status: "success",
        tool_args: { file_path: "src/main.rs", intent: "查看入口文件" },
      })
    );
    expect(screen.getByText("查看入口文件")).toBeInTheDocument();
  });

  it("流式参数只有半截 JSON 时也能提前显示 intent", () => {
    renderCollapsed(
      makeItem({
        tool_name: "grep",
        streamingArgs: true,
        tool_args: '{"pattern": "main", "intent": "查找入口函数",',
      })
    );
    expect(screen.getByText("查找入口函数")).toBeInTheDocument();
  });

  it("intent 含换行/重复空白时压成一行显示", () => {
    renderCollapsed(
      makeItem({ tool_args: { intent: "  读取配置，\n  确认默认值  " } })
    );
    expect(screen.getByText("读取配置， 确认默认值")).toBeInTheDocument();
  });

  it("没有 intent 参数时不渲染多余的空行", () => {
    renderCollapsed(makeItem({ tool_args: { command: "git status" } }));
    expect(screen.queryByText("意图：")).toBeNull();
  });

  it("点击 intent 行仍可触发展开", () => {
    const onToggleExpand = vi.fn();
    render(
      <I18nProvider>
        <MessageItem
          item={makeItem({ tool_args: { intent: "跑测试" } })}
          index={0}
          isStreaming={false}
          isExpanded={false}
          onToggleExpand={onToggleExpand}
          onApproval={vi.fn()}
          isRunning
        />
      </I18nProvider>
    );
    fireEvent.click(screen.getByText("跑测试"));
    expect(onToggleExpand).toHaveBeenCalledWith("call-1");
  });

  it("点击 intent 行后展开态能显示参数详情", () => {
    const Wrapper = () => {
      const [expanded, setExpanded] = React.useState(false);
      return (
        <I18nProvider>
          <MessageItem
            item={makeItem({ tool_args: { command: "cargo test", intent: "跑测试" } })}
            index={0}
            isStreaming={false}
            isExpanded={expanded}
            onToggleExpand={() => setExpanded((v) => !v)}
            onApproval={vi.fn()}
            isRunning
          />
        </I18nProvider>
      );
    };
    render(<Wrapper />);
    expect(screen.queryByText("输入:")).toBeNull();
    fireEvent.click(screen.getByText("跑测试"));
    expect(screen.getByText("输入:")).toBeInTheDocument();
  });
});
