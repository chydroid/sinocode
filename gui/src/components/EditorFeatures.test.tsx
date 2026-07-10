import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { InlineEditInput, InlineEditDiff } from "./InlineEditInput";
import ProblemsPanel, { type DiagnosticItem } from "./ProblemsPanel";
import ReferencesWidget, { type ReferenceItem } from "./ReferencesWidget";
import SymbolSearch from "./SymbolSearch";
import { mockInvoke } from "../test/setup";

// jsdom 未实现 scrollIntoView
beforeEach(() => {
  Element.prototype.scrollIntoView = vi.fn();
});

// =============================================================================
// InlineEditInput
// =============================================================================
describe("InlineEditInput", () => {
  it("渲染输入框并自动聚焦", () => {
    render(
      <InlineEditInput
        position={{ top: 100, left: 50 }}
        onSubmit={vi.fn()}
        onCancel={vi.fn()}
        loading={false}
      />
    );
    const input = screen.getByPlaceholderText("输入编辑指令...");
    expect(input).toBeInTheDocument();
  });

  it("Enter 键提交指令", () => {
    const onSubmit = vi.fn();
    render(
      <InlineEditInput
        position={{ top: 0, left: 0 }}
        onSubmit={onSubmit}
        onCancel={vi.fn()}
        loading={false}
      />
    );
    const input = screen.getByPlaceholderText("输入编辑指令...");
    fireEvent.change(input, { target: { value: "添加错误处理" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onSubmit).toHaveBeenCalledWith("添加错误处理");
  });

  it("Escape 键取消", () => {
    const onCancel = vi.fn();
    render(
      <InlineEditInput
        position={{ top: 0, left: 0 }}
        onSubmit={vi.fn()}
        onCancel={onCancel}
        loading={false}
      />
    );
    const input = screen.getByPlaceholderText("输入编辑指令...");
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onCancel).toHaveBeenCalled();
  });

  it("空输入时提交按钮禁用", () => {
    render(
      <InlineEditInput
        position={{ top: 0, left: 0 }}
        onSubmit={vi.fn()}
        onCancel={vi.fn()}
        loading={false}
      />
    );
    const submitBtn = screen.getByLabelText("提交编辑");
    expect(submitBtn).toBeDisabled();
  });

  it("loading 状态显示 spinner 并禁用输入", () => {
    render(
      <InlineEditInput
        position={{ top: 0, left: 0 }}
        onSubmit={vi.fn()}
        onCancel={vi.fn()}
        loading={true}
      />
    );
    const input = screen.getByPlaceholderText("输入编辑指令...");
    expect(input).toBeDisabled();
  });

  it("输入法组合时不触发提交", () => {
    const onSubmit = vi.fn();
    render(
      <InlineEditInput
        position={{ top: 0, left: 0 }}
        onSubmit={onSubmit}
        onCancel={vi.fn()}
        loading={false}
      />
    );
    const input = screen.getByPlaceholderText("输入编辑指令...");
    fireEvent.change(input, { target: { value: "测试" } });
    // jsdom 的 KeyboardEvent 支持 isComposing 初始化属性
    const event = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, isComposing: true });
    fireEvent(input, event);
    expect(onSubmit).not.toHaveBeenCalled();
  });
});

// =============================================================================
// InlineEditDiff
// =============================================================================
describe("InlineEditDiff", () => {
  it("渲染原文和修改后文本", () => {
    render(
      <InlineEditDiff
        position={{ top: 0, left: 0 }}
        originalText="old code"
        modifiedText="new code"
        onAccept={vi.fn()}
        onReject={vi.fn()}
      />
    );
    expect(screen.getByText("old code")).toBeInTheDocument();
    expect(screen.getByText("new code")).toBeInTheDocument();
  });

  it("点击接受按钮调用 onAccept", () => {
    const onAccept = vi.fn();
    render(
      <InlineEditDiff
        position={{ top: 0, left: 0 }}
        originalText="old"
        modifiedText="new"
        onAccept={onAccept}
        onReject={vi.fn()}
      />
    );
    fireEvent.click(screen.getByText("接受"));
    expect(onAccept).toHaveBeenCalled();
  });

  it("点击拒绝按钮调用 onReject", () => {
    const onReject = vi.fn();
    render(
      <InlineEditDiff
        position={{ top: 0, left: 0 }}
        originalText="old"
        modifiedText="new"
        onAccept={vi.fn()}
        onReject={onReject}
      />
    );
    fireEvent.click(screen.getByText("拒绝"));
    expect(onReject).toHaveBeenCalled();
  });
});

// =============================================================================
// ProblemsPanel
// =============================================================================
describe("ProblemsPanel", () => {
  const mockDiagnostics: DiagnosticItem[] = [
    { severity: "error", message: "未定义变量 x", line: 10, column: 5, endLine: 10, endColumn: 11, filePath: "src/main.rs" },
    { severity: "warning", message: "未使用导入", line: 3, column: 1, endLine: 3, endColumn: 10, filePath: "src/main.rs" },
    { severity: "info", message: "提示信息", line: 20, column: 1, endLine: 20, endColumn: 5, filePath: "src/util.rs" },
  ];

  it("显示诊断统计（1 错误 1 警告）", () => {
    render(
      <ProblemsPanel
        diagnostics={mockDiagnostics}
        onJumpTo={vi.fn()}
        onClose={vi.fn()}
      />
    );
    // "错误"和"警告"标签都应存在（统计 + 筛选按钮各一处）
    const errorLabels = screen.getAllByText("错误");
    expect(errorLabels.length).toBeGreaterThanOrEqual(1);
    const warningLabels = screen.getAllByText("警告");
    expect(warningLabels.length).toBeGreaterThanOrEqual(1);
  });

  it("点击诊断条目调用 onJumpTo", () => {
    const onJumpTo = vi.fn();
    render(
      <ProblemsPanel
        diagnostics={mockDiagnostics}
        onJumpTo={onJumpTo}
        onClose={vi.fn()}
      />
    );
    fireEvent.click(screen.getByText("未定义变量 x"));
    expect(onJumpTo).toHaveBeenCalledWith("src/main.rs", 10, 5);
  });

  it("按严重程度筛选", () => {
    render(
      <ProblemsPanel
        diagnostics={mockDiagnostics}
        onJumpTo={vi.fn()}
        onClose={vi.fn()}
      />
    );
    // 点击"错误"筛选按钮（getAllByText 因为"错误"同时出现在统计和筛选中）
    const errorBtns = screen.getAllByText("错误");
    const filterBtn = errorBtns.find(el => el.tagName === "BUTTON");
    fireEvent.click(filterBtn!);
    // 应该只显示错误条目
    expect(screen.getByText("未定义变量 x")).toBeInTheDocument();
    expect(screen.queryByText("未使用导入")).not.toBeInTheDocument();
  });

  it("空诊断列表显示占位文字", () => {
    render(
      <ProblemsPanel
        diagnostics={[]}
        onJumpTo={vi.fn()}
        onClose={vi.fn()}
      />
    );
    expect(screen.getByText("无诊断信息")).toBeInTheDocument();
  });

  it("关闭按钮调用 onClose", () => {
    const onClose = vi.fn();
    render(
      <ProblemsPanel
        diagnostics={mockDiagnostics}
        onJumpTo={vi.fn()}
        onClose={onClose}
      />
    );
    fireEvent.click(screen.getByLabelText("关闭问题面板"));
    expect(onClose).toHaveBeenCalled();
  });
});

// =============================================================================
// ReferencesWidget
// =============================================================================
describe("ReferencesWidget", () => {
  const mockRefs: ReferenceItem[] = [
    { name: "foo", filePath: "src/main.rs", line: 10, column: 5, kind: "function" },
    { name: "foo", filePath: "src/util.rs", line: 25, column: 1, kind: "function" },
  ];

  it("显示引用数量", () => {
    render(
      <ReferencesWidget
        position={{ top: 0, left: 0 }}
        references={mockRefs}
        onJumpTo={vi.fn()}
        onClose={vi.fn()}
      />
    );
    expect(screen.getByText(/引用 \(2\)/)).toBeInTheDocument();
  });

  it("点击引用条目调用 onJumpTo", () => {
    const onJumpTo = vi.fn();
    const onClose = vi.fn();
    render(
      <ReferencesWidget
        position={{ top: 0, left: 0 }}
        references={mockRefs}
        onJumpTo={onJumpTo}
        onClose={onClose}
      />
    );
    // 点击第一个引用
    const items = screen.getAllByText("foo");
    fireEvent.click(items[0]);
    expect(onJumpTo).toHaveBeenCalledWith("src/main.rs", 10);
    expect(onClose).toHaveBeenCalled();
  });

  it("空引用列表显示占位文字", () => {
    render(
      <ReferencesWidget
        position={{ top: 0, left: 0 }}
        references={[]}
        onJumpTo={vi.fn()}
        onClose={vi.fn()}
      />
    );
    expect(screen.getByText("无引用")).toBeInTheDocument();
  });
});

// =============================================================================
// SymbolSearch
// =============================================================================
describe("SymbolSearch", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("isOpen=false 时返回 null", () => {
    const { container } = render(
      <SymbolSearch
        isOpen={false}
        onClose={vi.fn()}
        onOpenFile={vi.fn()}
        workingDir="/project"
      />
    );
    expect(container.firstChild).toBeNull();
  });

  it("isOpen=true 时渲染搜索输入框", () => {
    render(
      <SymbolSearch
        isOpen={true}
        onClose={vi.fn()}
        onOpenFile={vi.fn()}
        workingDir="/project"
      />
    );
    expect(screen.getByPlaceholderText("搜索工作区符号...")).toBeInTheDocument();
  });

  it("空查询显示提示文字", () => {
    render(
      <SymbolSearch
        isOpen={true}
        onClose={vi.fn()}
        onOpenFile={vi.fn()}
        workingDir="/project"
      />
    );
    expect(screen.getByText(/输入符号名称进行搜索/)).toBeInTheDocument();
  });

  it("输入查询后调用 search_symbols", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "search_symbols") {
        return [
          { name: "execute", qualifiedName: "main::execute", filePath: "/project/src/main.rs", kind: "function", startLine: 15 },
        ];
      }
      return undefined;
    });

    render(
      <SymbolSearch
        isOpen={true}
        onClose={vi.fn()}
        onOpenFile={vi.fn()}
        workingDir="/project"
      />
    );
    const input = screen.getByPlaceholderText("搜索工作区符号...");
    fireEvent.change(input, { target: { value: "execute" } });

    await waitFor(() => {
      expect(screen.getByText("execute")).toBeInTheDocument();
    });
  });

  it("点击搜索结果调用 onOpenFile", async () => {
    mockInvoke((cmd: string) => {
      if (cmd === "search_symbols") {
        return [
          { name: "myFunc", qualifiedName: "mod::myFunc", filePath: "/project/src/lib.rs", kind: "function", startLine: 42 },
        ];
      }
      return undefined;
    });

    const onOpenFile = vi.fn();
    const onClose = vi.fn();
    render(
      <SymbolSearch
        isOpen={true}
        onClose={onClose}
        onOpenFile={onOpenFile}
        workingDir="/project"
      />
    );
    const input = screen.getByPlaceholderText("搜索工作区符号...");
    fireEvent.change(input, { target: { value: "myFunc" } });

    await waitFor(() => {
      expect(screen.getByText("myFunc")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText("myFunc"));
    expect(onOpenFile).toHaveBeenCalledWith("/project/src/lib.rs", 42);
    expect(onClose).toHaveBeenCalled();
  });

  it("Escape 键关闭", () => {
    const onClose = vi.fn();
    render(
      <SymbolSearch
        isOpen={true}
        onClose={onClose}
        onOpenFile={vi.fn()}
        workingDir="/project"
      />
    );
    const input = screen.getByPlaceholderText("搜索工作区符号...");
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onClose).toHaveBeenCalled();
  });
});
