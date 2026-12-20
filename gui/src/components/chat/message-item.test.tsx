import React from "react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { I18nProvider } from "../../i18n";
import { ThemeProvider } from "../../contexts/ThemeContext";
import type { ToolCallDisplayItem, ChatDisplayItem } from "../../utils/chatTransformers";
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

  it("点击卡片（工具名行或 intent 行）触发展开", () => {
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
    // 工具名行
    fireEvent.click(screen.getByText("run_command"));
    expect(onToggleExpand).toHaveBeenCalledWith("call-1");
    onToggleExpand.mockClear();
    // intent 行（无独立 onClick，点击落在外层热区上）
    fireEvent.click(screen.getByText("跑测试"));
    expect(onToggleExpand).toHaveBeenCalledWith("call-1");
  });

  it("点击后展开态能显示参数详情", () => {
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
    fireEvent.click(screen.getByText("run_command"));
    expect(screen.getByText("输入:")).toBeInTheDocument();
  });
});

/// 渲染一条用户消息，返回其最外层指令框（items-end 右对齐容器）。
const renderUserItem = (item: ChatDisplayItem, index: number) => {
  const r = render(
    <I18nProvider>
      <MessageItem
        item={item}
        index={index}
        isStreaming={false}
        isExpanded={false}
        onToggleExpand={vi.fn()}
        onApproval={vi.fn()}
        isRunning={false}
      />
    </I18nProvider>
  );
  const box = r.container.querySelector(".items-end");
  if (!box) throw new Error("未找到用户指令框容器");
  return box as HTMLElement;
};

describe("用户指令框上边距（避免右上角 TODO 任务条压住首行）", () => {
  it("首条用户消息（index=0）上方留 26px 外部 margin", () => {
    const box = renderUserItem({ type: "user", content: "帮我写个脚本" }, 0);
    expect(box.className).toContain("mt-[26px]");
  });

  it("非首条用户消息（index>0）上方同样留 26px 外部 margin", () => {
    const box = renderUserItem({ type: "user", content: "再改一下" }, 1);
    expect(box.className).toContain("mt-[26px]");
  });

  it("用户指令框使用 1px 细边框，不再用 2px 粗框", () => {
    const box = renderUserItem({ type: "user", content: "边框细一点" }, 0);
    const framed = box.querySelector(".border-accent");
    if (!framed) throw new Error("未找到用户指令框边框");
    expect(framed.className).toContain("border border-accent");
    expect(framed.className).not.toContain("border-2");
  });
});

describe("聊天内容显示框圆角与指令输入框一致（rounded-xl）", () => {
  it("用户输入内容显示框使用 rounded-xl", () => {
    const box = renderUserItem({ type: "user", content: "圆角大一点" }, 0);
    const framed = box.querySelector(".border-accent");
    if (!framed) throw new Error("未找到用户指令框边框");
    expect(framed.className).toContain("rounded-xl");
  });

  it("助手侧工具调用卡片使用 rounded-xl", () => {
    const r = renderCollapsed(makeItem());
    const card = r.container.querySelector(".my-1");
    if (!card) throw new Error("未找到工具调用卡片");
    expect(card.className).toContain("rounded-xl");
  });
});

describe("压缩进行中的临时提示（不套警告卡片框）", () => {
  const renderWarning = (content: string) =>
    render(
      <I18nProvider>
        <MessageItem
          item={{ type: "warning", content } as ChatDisplayItem}
          index={0}
          isStreaming={false}
          isExpanded={false}
          onToggleExpand={vi.fn()}
          onApproval={vi.fn()}
          isRunning
        />
      </I18nProvider>
    );

  /// 提示行外层（承载边框/底色的那个 div）
  const boxOf = (text: string) => {
    const node = screen.getByText(text).parentElement?.parentElement;
    if (!node) throw new Error("未找到提示行外层");
    return node as HTMLElement;
  };

  it("正在压缩上下文：无边框、无背景、无圆角且居中", () => {
    renderWarning("正在压缩上下文...");
    const box = boxOf("正在压缩上下文...");
    expect(box.dataset.compactionProgress).toBe("true");
    expect(box.className).not.toContain("border");
    expect(box.className).not.toContain("bg-warning");
    expect(box.className).not.toContain("rounded");
    // 文字仍按警告色提示，保证弱对比下可读
    expect(box.className).toContain("text-warning");
    // 居中：外层 justify-center + 文本 text-center
    expect(box.className).toContain("text-center");
    expect(box.parentElement?.className).toContain("justify-center");
    // 压缩进度文字左右滑动（5 秒一个循环：左 50px → 右 100px → 回原位，样式见 index.css）
    expect(box.className).toContain("compaction-progress-slide");
  });

  it("其它警告保持原有卡片样式（边框 + 底色）", () => {
    renderWarning("空响应，已自动重试");
    const box = boxOf("空响应，已自动重试");
    expect(box.dataset.compactionProgress).toBeUndefined();
    expect(box.className).toContain("border-warning/30");
    expect(box.className).toContain("bg-warning/15");
    // 普通警告不带压缩进度滑动动效
    expect(box.className).not.toContain("compaction-progress-slide");
  });
});

describe("系统消息（斜杠命令输出）保留换行与缩进", () => {
  const renderSystem = (content: string) =>
    render(
      <I18nProvider>
        <MessageItem
          item={{ type: "system", content } as ChatDisplayItem}
          index={0}
          isStreaming={false}
          isExpanded={false}
          onToggleExpand={vi.fn()}
          onApproval={vi.fn()}
          isRunning={false}
        />
      </I18nProvider>
    );

  it("多行输出用 pre-wrap 原样保留换行（不挤成一行似乱码）", () => {
    const content = "🧩 插件与技能\n  插件包：2 个\n    ▶ a：描述\n    ⏸ b：描述";
    const r = renderSystem(content);
    const box = r.container.querySelector(".whitespace-pre-wrap");
    expect(box).not.toBeNull();
    // 换行与缩进逐字保留；若走 Markdown 渲染，单个 \n 会被折叠成空格
    expect(box?.textContent).toBe(content);
  });

  it("📊 统计行仍走斜体无边框样式（不受影响）", () => {
    const r = renderSystem("📊 本轮对话：输入100 / 输出200 tokens");
    const box = r.container.querySelector(".italic");
    expect(box).not.toBeNull();
    expect(box?.textContent).toContain("📊");
    expect(box?.className).not.toContain("border");
  });
});

describe("process_collapse（执行过程）内的工具卡片可展开", () => {
  const twoCalls: ChatDisplayItem[] = [
    makeItem({ call_id: "call-a", status: "success", tool_args: { command: "cargo test", intent: "跑测试" } }),
    makeItem({ call_id: "call-b", status: "success", tool_args: { command: "git status", intent: "看状态" } }),
  ];
  // 引用稳定的容器项：memo 重渲染测试必须保证 item 不变，只有展开集合变化
  const processItem = {
    type: "process_collapse",
    children: twoCalls,
    stepCount: twoCalls.length,
  } as ChatDisplayItem;

  const processElement = (
    item: ChatDisplayItem,
    expandedToolIds: ReadonlySet<string>,
    onToggleExpand: (id: string) => void,
  ) => (
    <I18nProvider>
      <MessageItem
        item={item}
        index={1}
        isStreaming={false}
        isExpanded={false}
        onToggleExpand={onToggleExpand}
        onApproval={vi.fn()}
        isRunning={false}
        processExpanded
        expandedToolIds={expandedToolIds}
      />
    </I18nProvider>
  );

  it("点击子工具卡片触发真实展开回调（不再是 no-op）", () => {
    const onToggleExpand = vi.fn();
    render(processElement(processItem, new Set(), onToggleExpand));
    fireEvent.click(screen.getByText("跑测试"));
    expect(onToggleExpand).toHaveBeenCalledWith("call-a");
  });

  it("展开集合含子卡片 call_id 时显示参数详情，其余子卡片保持折叠", () => {
    render(processElement(processItem, new Set(["call-a"]), vi.fn()));
    expect(screen.getByText("输入:")).toBeInTheDocument();
    expect(screen.getByText(/cargo test/)).toBeInTheDocument();
    expect(screen.queryByText(/git status/)).toBeNull();
  });

  it("展开集合变化后容器重渲染（memo 不拦截，item 引用不变）", () => {
    const { rerender } = render(processElement(processItem, new Set(), vi.fn()));
    expect(screen.queryByText("输入:")).toBeNull();
    rerender(processElement(processItem, new Set(["call-a"]), vi.fn()));
    expect(screen.getByText("输入:")).toBeInTheDocument();
  });

  it("无 call_id 的子卡片用位置基准的唯一回退 key（不共享同一 key）", () => {
    const onToggleExpand = vi.fn();
    const noIdItem = {
      type: "process_collapse",
      children: [
        makeItem({ call_id: undefined, status: "success", tool_args: { intent: "第一步" } }),
        makeItem({ call_id: undefined, status: "success", tool_args: { intent: "第二步" } }),
      ],
      stepCount: 2,
    } as ChatDisplayItem;
    render(processElement(noIdItem, new Set(), onToggleExpand));
    fireEvent.click(screen.getByText("第一步"));
    expect(onToggleExpand).toHaveBeenLastCalledWith("0"); // index-1+ci = 1-1+0
    fireEvent.click(screen.getByText("第二步"));
    expect(onToggleExpand).toHaveBeenLastCalledWith("1");
  });
});

describe("消息级反馈按钮（#11）", () => {
  beforeEach(() => {
    // ThemeProvider 初始化会读系统主题，jsdom 没有 matchMedia，必须补桩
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
  const assistantItem = (messageId?: string): ChatDisplayItem =>
    ({ type: "assistant", content: "这是回答", messageId }) as ChatDisplayItem;

  const renderAssistant = (item: ChatDisplayItem) =>
    render(
      <ThemeProvider>
        <I18nProvider>
          <MessageItem
            item={item}
            index={0}
            isStreaming={false}
            isExpanded={false}
            onToggleExpand={vi.fn()}
            onApproval={vi.fn()}
            isRunning={false}
          />
        </I18nProvider>
      </ThemeProvider>
    );

  it("带 messageId 时渲染赞/踩按钮并调用 submit_message_feedback", () => {
    const mocked = invoke as unknown as ReturnType<typeof vi.fn>;
    mocked.mockClear();
    mocked.mockResolvedValue(undefined);
    renderAssistant(assistantItem("m-1"));
    fireEvent.click(screen.getByLabelText("这条回答有帮助"));
    expect(mocked).toHaveBeenCalledWith("submit_message_feedback", {
      messageId: "m-1",
      rating: "up",
    });
    fireEvent.click(screen.getByLabelText("这条回答不够好"));
    expect(mocked).toHaveBeenLastCalledWith("submit_message_feedback", {
      messageId: "m-1",
      rating: "down",
    });
  });

  it("没有 messageId 时不渲染反馈按钮", () => {
    renderAssistant(assistantItem(undefined));
    expect(screen.queryByLabelText("这条回答有帮助")).toBeNull();
    expect(screen.queryByLabelText("这条回答不够好")).toBeNull();
  });
});
