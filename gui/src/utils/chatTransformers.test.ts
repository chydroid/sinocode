import { describe, it, expect } from "vitest";
import {
  type ChatDisplayItem,
  getItemId,
  displayItemsFromMessages,
  rebuildDisplayItemsFromEvents,
  appendEvents,
} from "./chatTransformers";
import type { AgentStreamEvent } from "../hooks/useAgent";
import type { SessionMessage } from "../types";

// ============================================================================
// 辅助构造函数
// ============================================================================

const makeUserMsg = (content: string): SessionMessage => ({
  role: "user",
  content,
  timestamp: "2026-07-02T10:00:00Z",
  model: null,
  tokensUsed: null,
  toolCalls: null,
});

const makeAssistantMsg = (content: string): SessionMessage => ({
  role: "assistant",
  content,
  timestamp: "2026-07-02T10:00:05Z",
  model: "gpt-5",
  tokensUsed: 100,
  toolCalls: null,
});

const makeEvent = (partial: Partial<AgentStreamEvent> & { type: string }): AgentStreamEvent =>
  ({
    type: partial.type,
    content: partial.content,
    tool_name: partial.tool_name,
    tool_args: partial.tool_args,
    call_id: partial.call_id,
    success: partial.success,
    tools: partial.tools,
    line: partial.line,
    model_name: partial.model_name,
  }) as AgentStreamEvent;

// ============================================================================
// getItemId
// ============================================================================

describe("getItemId", () => {
  it("tool_call item 使用 call_id 作为 ID", () => {
    const item: ChatDisplayItem = {
      type: "tool_call",
      call_id: "call-abc-123",
      tool_name: "read_file",
      status: "running",
    };
    expect(getItemId(item, 0)).toBe("tc-call-abc-123");
  });

  it("tool_call 无 call_id 时回退到 index", () => {
    const item: ChatDisplayItem = {
      type: "tool_call",
      call_id: "",
      tool_name: "read_file",
      status: "running",
    };
    expect(getItemId(item, 5)).toBe("tc-5");
  });

  it("非 tool_call item 使用 type-index 格式", () => {
    const userItem: ChatDisplayItem = { type: "user", content: "hi" };
    const assistantItem: ChatDisplayItem = { type: "assistant", content: "hello" };
    expect(getItemId(userItem, 0)).toBe("user-0");
    expect(getItemId(assistantItem, 2)).toBe("assistant-2");
  });

  it("相同 item + 相同 index 返回相同 ID（稳定性）", () => {
    const item: ChatDisplayItem = { type: "user", content: "stable" };
    expect(getItemId(item, 3)).toBe(getItemId(item, 3));
  });
});

// ============================================================================
// displayItemsFromMessages
// ============================================================================

describe("displayItemsFromMessages", () => {
  it("空消息列表返回空数组", () => {
    expect(displayItemsFromMessages([])).toEqual([]);
  });

  it("单条 user 消息转换为 user item", () => {
    const items = displayItemsFromMessages([makeUserMsg("hello")]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual({ type: "user", content: "hello", timestamp: "2026-07-02T10:00:00Z" });
  });

  it("单条 assistant 消息转换为 assistant item", () => {
    const items = displayItemsFromMessages([makeAssistantMsg("world")]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual({ type: "assistant", content: "world", timestamp: "2026-07-02T10:00:05Z" });
  });

  it("未知角色消息转换为 system item", () => {
    const items = displayItemsFromMessages([
      { ...makeUserMsg("system msg"), role: "tool" },
    ]);
    expect(items).toHaveLength(1);
    expect(items[0].type).toBe("system");
  });

  it("多消息保持顺序", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("first"),
      makeAssistantMsg("second"),
      makeUserMsg("third"),
    ]);
    expect(items).toHaveLength(3);
    expect(items[0].type).toBe("user");
    expect(items[1].type).toBe("assistant");
    expect(items[2].type).toBe("user");
  });
});

// ============================================================================
// rebuildDisplayItemsFromEvents
// ============================================================================

describe("rebuildDisplayItemsFromEvents", () => {
  it("空事件列表返回空数组", () => {
    expect(rebuildDisplayItemsFromEvents([])).toEqual([]);
  });

  it("user 事件转换为 user item", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "user", content: "hello" }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual(expect.objectContaining({ type: "user", content: "hello" }));
    expect(typeof (items[0] as any).timestamp).toBe("string");
  });

  it("token 事件累积为 assistant item", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "token", content: "Hello" }),
      makeEvent({ type: "token", content: " world" }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual(expect.objectContaining({ type: "assistant", content: "Hello world" }));
    expect(typeof (items[0] as any).timestamp).toBe("string");
  });

  it("tool_call_started 转换为 running tool_call item", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({
        type: "tool_call_started",
        call_id: "call-1",
        tool_name: "read_file",
        tool_args: { path: "/tmp" },
      }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({
      type: "tool_call",
      call_id: "call-1",
      tool_name: "read_file",
      status: "running",
    });
  });

  it("tool_call_finished 配对更新 tool_call 状态为 success", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({
        type: "tool_call_started",
        call_id: "call-1",
        tool_name: "read_file",
      }),
      makeEvent({
        type: "tool_call_finished",
        call_id: "call-1",
        tool_name: "read_file",
        success: true,
      }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({ type: "tool_call", status: "success" });
  });

  it("error 事件转换为 error item", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "error", content: "boom" }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual({ type: "error", content: "boom" });
  });

  it("approval_required 事件转换为 approval item", () => {
    const tools = [
      { tool_name: "write_file", risk_level: "high", args: "{}" },
    ];
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "approval_required", tools }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({ type: "approval", tools });
  });

  it("assistant 流式内容在 tool_call 前被 flush", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "token", content: "thinking..." }),
      makeEvent({
        type: "tool_call_started",
        call_id: "c1",
        tool_name: "search",
      }),
    ]);
    expect(items).toHaveLength(2);
    expect(items[0]).toEqual(expect.objectContaining({ type: "assistant", content: "thinking..." }));
    expect(items[1].type).toBe("tool_call");
  });

  it("thinking 与 token 分离为 reasoning 与 content", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "thinking", content: "Analyzing..." }),
      makeEvent({ type: "token", content: "Result" }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual(expect.objectContaining({
      type: "assistant",
      content: "Result",
      reasoning: "Analyzing...",
    }));
  });

  it("仅 thinking 无 token 时仍保留 assistant item（带 reasoning）", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "thinking", content: "Pure thought block" }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual(expect.objectContaining({
      type: "assistant",
      content: "",
      reasoning: "Pure thought block",
    }));
  });
});

// ============================================================================
// appendEvents
// ============================================================================

describe("appendEvents", () => {
  it("初始空 items + user 事件 → 1 个 user item", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "hi" }),
    ]);
    expect(result.items).toHaveLength(1);
    expect(result.items[0]).toEqual(expect.objectContaining({ type: "user", content: "hi" }));
    expect(result.streaming).toBeNull();
  });

  it("token 事件累积到 streaming 不立即生成 item", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "Hello" }),
      makeEvent({ type: "token", content: " world" }),
    ]);
    expect(result.items).toHaveLength(0);
    expect(result.streaming).toEqual({ content: "Hello world", reasoning: "" });
  });

  it("thinking 事件累积到 streaming.reasoning 与 token 分离", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "thinking", content: "Let me think" }),
      makeEvent({ type: "token", content: "Answer" }),
    ]);
    expect(result.items).toHaveLength(0);
    expect(result.streaming).toEqual({ content: "Answer", reasoning: "Let me think" });
  });

  it("done 事件 flush streaming 为 assistant item（无 reasoning 字段）", () => {
    const result = appendEvents(
      [],
      { content: "streaming content", reasoning: "" },
      new Map(),
      [makeEvent({ type: "done" })]
    );
    expect(result.items).toHaveLength(2);
    expect(result.items[0]).toEqual(expect.objectContaining({ type: "assistant", content: "streaming content" }));
    expect((result.items[0] as any).reasoning).toBeUndefined();
    expect(result.streaming).toBeNull();
  });

  it("done 事件 flush streaming 含 reasoning 时携带该字段", () => {
    const result = appendEvents(
      [],
      { content: "final answer", reasoning: "thought process" },
      new Map(),
      [makeEvent({ type: "done" })]
    );
    expect(result.items).toHaveLength(2);
    expect(result.items[0]).toEqual(expect.objectContaining({
      type: "assistant",
      content: "final answer",
      reasoning: "thought process",
    }));
  });

  it("工具调用式任务完成后，为最后一个 assistant 消息注入 <summary-start> 标志", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "tool_call_started", tool_name: "read_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "read_file", success: true }),
      makeEvent({ type: "token", content: "Bug已修复！问题已解决" }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    expect(assistants[0].content.trimStart().startsWith("<summary-start>")).toBe(true);
  });

  it("无工具调用的纯问答，done 不注入 <summary-start> 标志", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "答案是 42" }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter((i) => i.type === "assistant");
    expect(assistants).toHaveLength(1);
    expect((assistants[0] as Extract<ChatDisplayItem, { type: "assistant" }>).content.trimStart().startsWith("<summary-start>")).toBe(false);
  });

  it("流式阶段：工具调用后流出的正文以 likelySummary=true 标识（供总结动画显示）", () => {
    // 工具调用后正在流式输出总结正文（尚未 done），streaming 结果应带 likelySummary=true
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "tool_call_started", tool_name: "read_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "read_file", success: true }),
      makeEvent({ type: "token", content: "Bug已修复！" }),
      makeEvent({ type: "token", content: "问题已解决" }),
    ]);
    expect(result.streaming?.content).toContain("Bug已修复！");
    expect(result.streaming?.likelySummary).toBe(true);
  });

  it("流式阶段：无工具调用的纯问答，likelySummary 为 undefined（不误判为总结）", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "你好" }),
    ]);
    expect(result.streaming?.likelySummary).toBeUndefined();
  });

  it("rebuildDisplayItemsFromEvents：执行过工具调用的会话，最后一个助手消息注入 <summary-start>", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "user", content: "帮我改一个功能" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: "功能添加完成！" }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants.length).toBeGreaterThan(0);
    const last = assistants[assistants.length - 1];
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(true);
  });

  it("rebuildDisplayItemsFromEvents：纯问答会话不注入 <summary-start>", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "user", content: "2+2=?" }),
      makeEvent({ type: "token", content: "答案是 4" }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    const last = assistants[assistants.length - 1];
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(false);
  });

  it("tool_call_finished 通过 toolIdx 精确匹配更新状态", () => {
    const toolIdx = new Map<string, number>();
    const initial: ChatDisplayItem[] = [
      {
        type: "tool_call",
        call_id: "call-xyz",
        tool_name: "read_file",
        status: "running",
      },
    ];
    toolIdx.set("call-xyz", 0);
    const result = appendEvents(initial, null, toolIdx, [
      makeEvent({
        type: "tool_call_finished",
        call_id: "call-xyz",
        tool_name: "read_file",
        success: true,
      }),
    ]);
    expect(result.items).toHaveLength(1);
    expect(result.items[0]).toMatchObject({ status: "success" });
  });

  it("toolIdx 未命中时按 tool_name + running 回退匹配", () => {
    const initial: ChatDisplayItem[] = [
      {
        type: "tool_call",
        call_id: "",
        tool_name: "search_files",
        status: "running",
      },
    ];
    const result = appendEvents(initial, null, new Map(), [
      makeEvent({
        type: "tool_call_finished",
        call_id: "different-id",
        tool_name: "search_files",
        success: false,
      }),
    ]);
    expect(result.items).toHaveLength(1);
    expect(result.items[0]).toMatchObject({ status: "error" });
  });

  it("不修改原 items 数组（不可变性）", () => {
    const original: ChatDisplayItem[] = [
      { type: "user", content: "original" },
    ];
    const result = appendEvents(original, null, new Map(), [
      makeEvent({ type: "user", content: "new" }),
    ]);
    expect(original).toHaveLength(1); // 原数组不变
    expect(result.items).toHaveLength(2);
    expect(result.items[0]).toEqual({ type: "user", content: "original" });
    expect(result.items[1]).toEqual(expect.objectContaining({ type: "user", content: "new" }));
  });
});
