import { describe, it, expect } from "vitest";
import {
  type ChatDisplayItem,
  type ToolCallDisplayItem,
  getItemId,
  hashString,
  getMessageAnchorId,
  computeFileEditWarnings,
  displayItemsFromMessages,
  rebuildDisplayItemsFromEvents,
  backfillOriginalTimestamps,
  appendEvents,
  markStaleRunningTools,
  cleanToolErrorReason,
  fallbackToolErrorText,
  formatElapsedSuffix,
  finalizeFinishedTurn,
  isTerminalCompletionContent,
  collapseCompletedProcesses,
  stampStableIds,
  mergePendingQuestions,
  toolIntentText,
  stripAnsiEscapes,
} from "./chatTransformers";
import { splitSummaryContent, stripSummaryMarkers } from "./summary";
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
    error_message: partial.error_message,
    recoverable: partial.recoverable,
    tools: partial.tools,
    line: partial.line,
    model_name: partial.model_name,
    total_input_tokens: partial.total_input_tokens,
    total_output_tokens: partial.total_output_tokens,
    total_cost_usd: partial.total_cost_usd,
    tool_call_count: partial.tool_call_count,
    iteration_count: partial.iteration_count,
    elapsed_duration_ms: partial.elapsed_duration_ms,
    // v1.0.436：透传 duration_ms，否则测试无法验证「已用 Ns」的冻结值
    duration_ms: partial.duration_ms,
    // R-插话-004：透传 created_at，用于验证 User 事件回执就地合并的时间戳回填
    created_at: partial.created_at,
    has_tool_calls: partial.has_tool_calls,
    // ToolCallDelta：流式工具参数增量字段（index/id/name/arguments）
    index: partial.index,
    id: partial.id,
    name: partial.name,
    arguments: partial.arguments,
    // 压缩事件：摘要正文 / 被压缩原始消息 / 是否手动触发
    summary: partial.summary,
    source: partial.source,
    manual: partial.manual,
  }) as AgentStreamEvent;

/** ChatDisplayItem 是判别联合：用例自己构造了 tool_call 形态，读取其字段前显式收窄 */
const asToolCall = (item: ChatDisplayItem): ToolCallDisplayItem => item as ToolCallDisplayItem;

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

  it("非 tool_call item 使用类型前缀的稳定 ID（user 内容 hash / assistant 流式气泡）", () => {
    // 现行实现：user → `u-<timestamp>-<content hash>`；无 timestamp 的 assistant 为流式气泡固定 key
    const userItem: ChatDisplayItem = {
      type: "user",
      content: "hi",
      timestamp: "2026-07-02T10:00:00Z",
    };
    expect(getItemId(userItem, 0)).toBe(
      `u-2026-07-02T10:00:00Z-${hashString("hi".slice(0, 200))}`,
    );
    const streamingAssistant: ChatDisplayItem = { type: "assistant", content: "hello" };
    expect(getItemId(streamingAssistant, 2)).toBe("streaming-bubble");
  });

  it("相同 item + 相同 index 返回相同 ID（稳定性）", () => {
    const item: ChatDisplayItem = { type: "user", content: "stable" };
    expect(getItemId(item, 3)).toBe(getItemId(item, 3));
  });
});

describe("getMessageAnchorId", () => {
  it("hashString 对相同输入返回相同值，对不同输入返回不同值", () => {
    expect(hashString("task-a")).toBe(hashString("task-a"));
    expect(hashString("task-a")).not.toBe(hashString("task-b"));
    expect(hashString("")).toBe(hashString(""));
  });

  it("user 消息返回 u- 前缀锚点且稳定", () => {
    const item: ChatDisplayItem = {
      type: "user",
      content: "请检查项目结构",
      timestamp: "2026-07-02T10:00:00Z",
    };
    expect(getMessageAnchorId(item)).toMatch(/^u-[0-9a-z]+$/);
    expect(getMessageAnchorId(item)).toBe(getMessageAnchorId(item));
  });

  it("assistant 消息返回 a- 前缀锚点且稳定", () => {
    const item: ChatDisplayItem = {
      type: "assistant",
      content: "已检查完毕",
      timestamp: "2026-07-02T10:00:05Z",
    };
    expect(getMessageAnchorId(item)).toMatch(/^a-[0-9a-z]+$/);
  });

  it("user 与 assistant 锚点前缀不同", () => {
    const u: ChatDisplayItem = { type: "user", content: "相同内容" };
    const a: ChatDisplayItem = { type: "assistant", content: "相同内容" };
    expect(getMessageAnchorId(u)).not.toBe(getMessageAnchorId(a));
  });

  it("内容相同但时间戳不同 → 锚点不同（保证会话内唯一）", () => {
    const a: ChatDisplayItem = { type: "user", content: "x", timestamp: "t1" };
    const b: ChatDisplayItem = { type: "user", content: "x", timestamp: "t2" };
    expect(getMessageAnchorId(a)).not.toBe(getMessageAnchorId(b));
  });

  it("非 user/assistant 类型（tool_call 等）返回 null", () => {
    const toolItem: ChatDisplayItem = {
      type: "tool_call",
      call_id: "c1",
      tool_name: "read_file",
      status: "success",
    };
    expect(getMessageAnchorId(toolItem)).toBeNull();
  });
});

describe("computeFileEditWarnings", () => {
  const editCall = (
    callId: string,
    tool_name: string,
    args: Record<string, unknown> | string
  ): ChatDisplayItem => ({
    type: "tool_call",
    call_id: callId,
    tool_name,
    tool_args: args,
    status: "success",
  });

  it("单文件单次修改 → 无警告", () => {
    const items = [editCall("c1", "edit_file", { file_path: "a.ts", old_str: "x", new_str: "y" })];
    expect(computeFileEditWarnings(items).size).toBe(0);
  });

  it("同一文件被编辑两次 → 无警告（正常迭代，prior=1 < 阈值2）", () => {
    const items = [
      editCall("c1", "edit_file", { file_path: "a.ts" }),
      editCall("c2", "edit_file", { file_path: "a.ts" }),
    ];
    const map = computeFileEditWarnings(items);
    // R41: 阈值从 prior>0 改为 prior>=2，第二次编辑不警告
    expect(map.size).toBe(0);
  });

  it("同一文件被编辑三次 → 第三次产生 priorEditCount=2 警告", () => {
    const items = [
      editCall("c1", "edit_file", { file_path: "a.ts" }),
      editCall("c2", "edit_file", { file_path: "a.ts" }),
      editCall("c3", "edit_file", { file_path: "a.ts" }),
    ];
    const map = computeFileEditWarnings(items);
    expect(map.has("c1")).toBe(false);
    expect(map.has("c2")).toBe(false);
    expect(map.has("c3")).toBe(true);
    const w = map.get("c3")!;
    expect(w).toHaveLength(1);
    expect(w[0]).toEqual({ callId: "c3", file: "a.ts", priorEditCount: 2 });
  });

  it("两文件分别编辑一次、某文件三次 → 只对重复≥2次的文件产生警告", () => {
    const items = [
      editCall("c1", "edit_file", { file_path: "a.ts" }),
      editCall("c2", "edit_file", { file_path: "b.ts" }),
      editCall("c3", "edit_file", { file_path: "a.ts" }),
      editCall("c4", "edit_file", { file_path: "c.ts" }),
      editCall("c5", "edit_file", { file_path: "a.ts" }),
    ];
    const map = computeFileEditWarnings(items);
    expect(map.has("c1")).toBe(false);
    expect(map.has("c2")).toBe(false);
    expect(map.has("c3")).toBe(false); // prior=1，不够阈值
    expect(map.has("c4")).toBe(false);
    expect(map.has("c5")).toBe(true);  // prior=2，触发警告
    expect(map.get("c5")![0].file).toBe("a.ts");
  });

  it("同一文件第三次编辑 → priorEditCount=2", () => {
    const items = [
      editCall("c1", "edit_file", { path: "f.ts" }),
      editCall("c2", "edit_file", { path: "f.ts" }),
      editCall("c3", "delete_file", { file_path: "f.ts" }),
    ];
    const map = computeFileEditWarnings(items);
    expect(map.get("c3")![0]).toEqual({ callId: "c3", file: "f.ts", priorEditCount: 2 });
  });

  it("multi_file_edit 一次改动多文件，各文件分别计数（≥3次才警告）", () => {
    // R41: prior>=2 才警告，此处 a.ts 只有 prior=1 不触发
    const items = [
      editCall("c1", "edit_file", { file_path: "a.ts" }),
      editCall("c2", "multi_file_edit", {
        edits: [
          { file_path: "a.ts", old_str: "1", new_str: "2" },
          { file_path: "b.ts", old_str: "3", new_str: "4" },
        ],
      }),
    ];
    const map = computeFileEditWarnings(items);
    expect(map.size).toBe(0); // prior=1 < 2，不警告

    // 第三次编辑 a.ts 才触发
    const items3 = [
      ...items,
      editCall("c3", "edit_file", { file_path: "a.ts" }),
    ];
    const map3 = computeFileEditWarnings(items3);
    expect(map3.size).toBe(1);
    expect(map3.get("c3")![0]).toEqual({ callId: "c3", file: "a.ts", priorEditCount: 2 });
  });

  it("非编辑工具与 tool 参数为空/非法 → 不参与追踪（≥3次编辑才警告）", () => {
    const items: ChatDisplayItem[] = [
      editCall("c1", "read_file", { file_path: "a.ts" }), // 非编辑工具
      editCall("c2", "edit_file", { file_path: "a.ts" }), // 合法编辑
      editCall("c3", "edit_file", { file_path: "a.ts" }), // prior=1，不警告
      editCall("c4", "edit_file", "not-json"), // 参数非法
      editCall("c5", "edit_file", { file_path: "a.ts" }), // prior=2，警告
    ];
    const map = computeFileEditWarnings(items);
    expect(map.has("c2")).toBe(false);
    expect(map.has("c3")).toBe(false);
    expect(map.has("c4")).toBe(false);
    expect(map.has("c5")).toBe(true);
  });
});

describe("displayItemsFromMessages", () => {
  it("空消息列表返回空数组", () => {
    expect(displayItemsFromMessages([])).toEqual([]);
  });

  it("单条 user 消息转换为 user item", () => {
    const items = displayItemsFromMessages([makeUserMsg("hello")]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual({ type: "user", content: "hello", timestamp: "2026-07-02T10:00:00Z", _id: "m0" });
  });

  it("单条 assistant 消息转换为 assistant item", () => {
    const items = displayItemsFromMessages([makeAssistantMsg("world")]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual({ type: "assistant", content: "world", timestamp: "2026-07-02T10:00:05Z", _id: "m0" });
  });

  it("自动压缩提示消息（compaction-notice）渲染为 system 行而非用户气泡", () => {
    const notice: SessionMessage = {
      ...makeUserMsg("会话上下文已自动压缩。"),
      name: "compaction-notice",
    };
    const items = displayItemsFromMessages([makeUserMsg("hi"), notice]);
    expect(items.map((it) => it.type)).toEqual(["user", "system"]);
    expect(items[1]).toEqual(
      expect.objectContaining({ type: "system", content: "会话上下文已自动压缩。" })
    );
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

  it("工具调用之后的最后一条助手消息注入 <summary-start>（v1.0.197 分隔线消失修复）", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("修复登录 bug"),
      { ...makeAssistantMsg(""), toolCalls: [{ name: "read_file" }] },
      makeAssistantMsg("## 任务完成\n已修复登录 bug"),
    ]);
    const last = items[items.length - 1] as Extract<ChatDisplayItem, { type: "assistant" }>;
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(true);
    expect(last.content).toContain("已修复登录 bug");
  });

  it("无工具调用的纯问答不注入标志", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("你好"),
      makeAssistantMsg("你好，有什么可以帮你？"),
    ]);
    const last = items[items.length - 1] as Extract<ChatDisplayItem, { type: "assistant" }>;
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(false);
  });

  it("已有 <summary-start> 标志（新版后端保留）不重复注入", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("修复 bug"),
      { ...makeAssistantMsg(""), toolCalls: [{ name: "edit_file" }] },
      makeAssistantMsg("<summary-start>\n## 任务完成\n完成"),
    ]);
    const last = items[items.length - 1] as Extract<ChatDisplayItem, { type: "assistant" }>;
    expect(last.content.match(/<summary-start>/g)?.length).toBe(1);
  });

  it("v1.0.322：上个任务的编号清单不污染新任务——总结后新轮无编号任务正常判终态", () => {
    // 旧任务：6 个编号项 + 已完成总结（总结边界，且其后还有新 user 消息）
    // 新任务：无编号的小请求，总结未提任何旧编号——旧实现覆盖率 0/6 永远拦截，
    // 分段后新任务段内无编号（<3），应正常注入终态标志。
    const oldTask = "请修复 P1-1、P1-2、P2-1、P2-2、P3-1、P3-2 这 6 个问题";
    const oldSummary =
      "<summary-start>\n## 任务完成\nP1-1、P1-2、P2-1、P2-2、P3-1、P3-2 全部完成";
    const items = displayItemsFromMessages([
      makeUserMsg(oldTask),
      { ...makeAssistantMsg(""), toolCalls: [{ name: "read_file" }] },
      makeAssistantMsg(oldSummary),
      makeUserMsg("帮我把 README 标题改一下"),
      { ...makeAssistantMsg(""), toolCalls: [{ name: "edit_file" }] },
      makeAssistantMsg("## 任务完成\nREADME 标题已修改"),
    ]);
    const last = items[items.length - 1] as Extract<ChatDisplayItem, { type: "assistant" }>;
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(true);
  });

  it("v1.0.322：同一任务段内只覆盖少量编号仍判选择性完成（门控不放松）", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("请修复 P1-1、P1-2、P2-1、P2-2、P3-1、P3-2 这 6 个问题"),
      { ...makeAssistantMsg(""), toolCalls: [{ name: "edit_file" }] },
      makeAssistantMsg("## 任务完成\n只完成了 P1-1，其余先这样"),
    ]);
    const last = items[items.length - 1] as Extract<ChatDisplayItem, { type: "assistant" }>;
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(false);
  });

  it("v1.0.322：本轮执行途中的阶段性 <summary-start> 不当作任务边界（不漏算本任务编号）", () => {
    // 模型中途自带 <summary-start> 小结，但其后没有 user 消息 → 不是上个任务结束边界；
    // 最终总结只覆盖 1/6 编号时仍应被门控拦截。
    const items = displayItemsFromMessages([
      makeUserMsg("请修复 P1-1、P1-2、P2-1、P2-2、P3-1、P3-2 这 6 个问题"),
      { ...makeAssistantMsg(""), toolCalls: [{ name: "read_file" }] },
      makeAssistantMsg("<summary-start>\n## 阶段性进展\nP1-1 已完成，继续其余项"),
      { ...makeAssistantMsg(""), toolCalls: [{ name: "edit_file" }] },
      makeAssistantMsg("## 任务完成\n完成 P1-1"),
    ]);
    const last = items[items.length - 1] as Extract<ChatDisplayItem, { type: "assistant" }>;
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(false);
  });

  // v1.0.688：无事件流会话（rewind 后 events 置空、老会话）恢复走本路径时，
  // 引擎注入的 user 消息（agent-injected 标记 / 旧数据文本前缀）不得渲染成
  // 用户气泡，否则 roundIndexByRenderIndex 错位、回退按钮传错轮次。
  it("agent-injected 标记的注入 user 消息不渲染成用户气泡", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("原始任务"),
      makeAssistantMsg("已完成"),
      makeUserMsg("继续"),
      { ...makeUserMsg("【Task Gate】请复核后继续"), name: "agent-injected" },
    ]);
    expect(items).toHaveLength(3);
    expect(items.filter((it) => it.type === "user").map((it) => it.content)).toEqual([
      "原始任务",
      "继续",
    ]);
  });

  it("旧数据无标记时按注入文本前缀兜底过滤（is_agent_hint 同表）", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("真实任务"),
      makeUserMsg("（系统提示）上下文即将耗尽"),
      makeUserMsg("<system-reminder>压缩续行提醒</system-reminder>"),
      makeUserMsg("请继续当前任务，不要重复已完成的步骤"),
      makeAssistantMsg("收到"),
    ]);
    expect(items.filter((it) => it.type === "user").map((it) => it.content)).toEqual([
      "真实任务",
    ]);
  });

  // session_202612271410466360000：确定性折叠摘要 / 文件读取汇总被渲染成用户气泡，
  // 折叠进来的助手结论/系统内容被误显示成「用户输入的任务总结」。新数据带标记、
  // 旧会话存量按文本前缀兜底，两者都必须过滤（与 core is_agent_hint 同表）。
  it("折叠摘要 / 文件读取汇总不渲染成用户输入（新标记 + 旧文本前缀）", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("真实任务"),
      { ...makeUserMsg("[历史消息摘要: 已折叠的历史区间]\n[历史发现/结论清单]\n- 某结论"), name: "agent-injected" },
      makeUserMsg("[历史消息摘要: 已折叠的历史区间]\n[历史发现/结论清单]\n- 某结论"),
      makeUserMsg("[文件读取记录汇总]:\n[FILE_READ_META: file='x.php']"),
      makeAssistantMsg("收到"),
    ]);
    expect(items.filter((it) => it.type === "user").map((it) => it.content)).toEqual([
      "真实任务",
    ]);
  });

  it("name 非 agent-injected 的 user 消息（如 fewshot 以外的具名消息）不受影响", () => {
    const items = displayItemsFromMessages([
      { ...makeUserMsg("用户输入"), name: "someone" },
    ]);
    expect(items).toHaveLength(1);
    expect(items[0].type).toBe("user");
  });

  // v1.0.700：JSONL 导入投影的压缩摘要 / 分支摘要（新数据带标记，旧导入存量
  // 无标记按前缀兜底，与 core is_agent_hint 同表）不得渲染成用户输入。
  it("导入投影的压缩摘要 / 分支摘要不渲染成用户输入（新标记 + 旧文本前缀）", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("[分支摘要]\n另一分支的结论"),
      { ...makeUserMsg("[上下文压缩摘要]\n早前对话摘要"), name: "agent-injected" },
      makeUserMsg("[上下文压缩摘要]\n早前对话摘要"),
      makeUserMsg("真实任务"),
      makeAssistantMsg("收到"),
    ]);
    expect(items.filter((it) => it.type === "user").map((it) => it.content)).toEqual([
      "真实任务",
    ]);
  });

  // v1.0.698：自愈/后台任务/续写类引擎注入 user 消息（新数据带标记，旧会话
  // 存量按文本前缀兜底，与 core is_agent_hint 同表）不得渲染成用户气泡。
  it("自愈与后台任务提醒不渲染成用户输入（新标记 + 旧文本前缀）", () => {
    const legacyNudges = [
      "[后台任务完成] 2 个子代理并行执行（run_subagents_parallel）\n结论：ok",
      "[后台任务未完成即放弃] 批次（run_subagents_parallel）：等待超时",
      "[后台任务失败] 后台命令 #1（run_command）：已终止",
      "请继续执行任务。若任务还未完成，请用工具继续工作。",
      "你前几次返回的响应都是空的、没有任何内容。请转变思路：",
      "你提到了要执行的操作，但没有实际调用工具。",
      "上次推理出错，请重新尝试执行任务。",
      "上次推理超时，请继续尝试，但简化你的方法。",
      "【系统纠正】你上一轮返回的工具调用全部无效。",
      "【最终纠正】你连续 3 次返回的工具名都不在可用工具列表中。",
      '{"pending":true,"callId":"c1"}\n[ask_user 等待超时]',
      "[read_file 返回的图片（共 1 张），请直接查看]",
      "[read_file 返回了 1 张图片，但当前模型 x 不支持图像输入，图片未注入上下文。]",
    ];
    const items = displayItemsFromMessages([
      makeUserMsg("真实任务"),
      { ...makeUserMsg("[后台任务完成] 批次（run_subagents_parallel）：ok"), name: "agent-injected" },
      ...legacyNudges.map((text) => makeUserMsg(text)),
      makeAssistantMsg("收到"),
    ]);
    expect(items.filter((it) => it.type === "user").map((it) => it.content)).toEqual([
      "真实任务",
    ]);
  });

  it("用户自带的方括号/相似开头文本不被误过滤", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("[附件] 我上传了一份日志，帮我分析"),
      makeUserMsg("请修复登录页面的样式问题"),
    ]);
    expect(items.filter((it) => it.type === "user")).toHaveLength(2);
  });

  it("注入消息位于末尾时不影响终态总结判定（最后一条用户消息定位不被污染）", () => {
    const items = displayItemsFromMessages([
      makeUserMsg("修复登录 bug"),
      { ...makeAssistantMsg(""), toolCalls: [{ name: "read_file" }] },
      makeAssistantMsg("## 任务完成\n已修复登录 bug"),
      { ...makeUserMsg("你已达到最大迭代次数，请总结当前进度"), name: "agent-injected" },
    ]);
    const last = items[items.length - 1] as Extract<ChatDisplayItem, { type: "assistant" }>;
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(true);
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
    // v1.0.404：历史重放缺 created_at 时保持 undefined，绝不用 new Date()（重开时刻）兜底
    expect((items[0] as { timestamp?: string }).timestamp).toBeUndefined();
  });

  // R-FIX-2026-10-12：重放路径与实时路径一致——system 事件也产生 system item
  it("system 事件转换为 system item（重放路径）", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "system", content: "⏪ 已回退：对话 12→10 条" }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual(
      expect.objectContaining({ type: "system", content: "⏪ 已回退：对话 12→10 条" })
    );
  });

  // 2026-12-13：「正在压缩上下文...」是纯实时进度行，重放时压缩早已结束；
  // 若进程在压缩中途被杀（没有 compaction 事件收尾），重放会出现永远「进行中」的假状态。
  it("压缩进度提示不在历史重放中残留", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "warning", content: "正在压缩上下文..." }),
      makeEvent({ type: "user", content: "继续" }),
    ]);
    expect(items.filter((i) => i.type === "warning")).toHaveLength(0);
    expect(items.some((i) => i.type === "user" && i.content === "继续")).toBe(true);
  });

  it("user 事件透传真实 created_at，且同序列两次重放时间一致（不随重开时刻变化）", () => {
    const realTs = "2026-09-27T10:31:47.214Z";
    const items = rebuildDisplayItemsFromEvents([
      { ...makeEvent({ type: "user", content: "hello" }), created_at: realTs } as AgentStreamEvent,
    ]);
    expect((items[0] as { timestamp?: string }).timestamp).toBe(realTs);
  });

  it("token 事件累积为 assistant item", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "token", content: "Hello" }),
      makeEvent({ type: "token", content: " world" }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual(expect.objectContaining({ type: "assistant", content: "Hello world" }));
    // 无 inference_complete.created_at 时保持 undefined（不得兜底重开时刻）
    expect((items[0] as { timestamp?: string }).timestamp).toBeUndefined();
  });

  it("inference_complete.created_at 成为 assistant item 的真实时间", () => {
    const realTs = "2026-09-27T10:32:10.001Z";
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "token", content: "answer" }),
      { ...makeEvent({ type: "inference_complete", content: "answer" }), created_at: realTs } as AgentStreamEvent,
    ]);
    expect(items).toHaveLength(1);
    expect((items[0] as { timestamp?: string }).timestamp).toBe(realTs);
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

  // 2026-11-27 复核发现的真实缺陷：历史重放（/resume 后从事件流重建）曾用
  // `Date.now() + timeout` 重算 ask_user 的 deadline，于是一个早已超时的历史问题
  // 会重新开始倒计时。重放路径必须不预设 deadline（由后端投影的
  // mergePendingQuestions 决定 open/continued 语义）。
  it("重放路径不为历史 ask_user 重算 deadline（避免已超时问题重新倒计时）", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({
        type: "tool_call_started",
        call_id: "ask-1",
        tool_name: "ask_user",
        tool_args: { question: "选一个？", options: ["A", "B"], timeout_secs: 30 },
      }),
    ]);
    const ask = items.find((it) => it.type === "ask_user") as
      | { deadlineMs?: number; timeoutSecs?: number }
      | undefined;
    expect(ask).toBeDefined();
    expect(ask!.timeoutSecs).toBe(30);
    expect(ask!.deadlineMs).toBeUndefined();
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

  it("tool_call_finished 失败时透传 errorReason 与 recoverable 分类", () => {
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
        success: false,
        error_message: "文件不存在: E:/a/b.txt",
        recoverable: true,
      }),
    ]);
    expect(items[0]).toMatchObject({
      type: "tool_call",
      status: "error",
      errorReason: "文件不存在: E:/a/b.txt",
      recoverable: true,
    });
  });

  it("tool_call_finished 失败且无 recoverable 时映射为 false（致命错误红色展示）", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({
        type: "tool_call_started",
        call_id: "call-1",
        tool_name: "run_command",
      }),
      makeEvent({
        type: "tool_call_finished",
        call_id: "call-1",
        tool_name: "run_command",
        success: false,
        error_message: "命令执行超时",
      }),
    ]);
    expect(items[0]).toMatchObject({
      type: "tool_call",
      status: "error",
      errorReason: "命令执行超时",
      recoverable: false,
    });
  });

  it("done 事件将残留 running 工具卡片标记为 interrupted", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({
        type: "tool_call_started",
        call_id: "call-1",
        tool_name: "read_file",
      }),
      makeEvent({ type: "done" }),
    ]);
    expect(items[0]).toMatchObject({ type: "tool_call", status: "interrupted" });
  });

  it("error 事件将残留 running 工具卡片标记为 interrupted", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({
        type: "tool_call_started",
        call_id: "call-1",
        tool_name: "read_file",
      }),
      makeEvent({ type: "error", content: "boom" }),
    ]);
    expect(items[0]).toMatchObject({ type: "tool_call", status: "interrupted" });
  });

  it("已完成的工具卡片不受 done 事件影响", () => {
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
      makeEvent({ type: "done" }),
    ]);
    expect(items[0]).toMatchObject({ type: "tool_call", status: "success" });
  });

  it("error 事件转换为 error item", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "error", content: "boom" }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual({ type: "error", content: "boom", _id: "m0" });
  });

  it("approval_required 事件转换为 approval item", () => {
    const tools = [
      { tool_name: "edit_file", risk_level: "high", args: "{}" },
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
  // 2026-12-13：压缩动作必须在进行中就可见（黄色居中一行），
  // 压缩摘要卡片出现 / 本轮结束时必须移除，不能留下永久「正在压缩上下文...」。
  it("压缩进度提示：压缩完成后被摘要卡片替换", () => {
    const r1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "warning", content: "正在压缩上下文..." }),
    ]);
    expect(r1.items).toHaveLength(1);
    expect(r1.items[0]).toEqual(
      expect.objectContaining({ type: "warning", content: "正在压缩上下文..." })
    );

    const r2 = appendEvents(r1.items, r1.streaming, new Map(), [
      makeEvent({ type: "compaction", content: "" }),
    ]);
    expect(r2.items.some((it) => it.type === "compaction_summary")).toBe(true);
    expect(
      r2.items.some((it) => it.type === "warning" && it.content.includes("正在压缩上下文"))
    ).toBe(false);
  });

  it("自动压缩卡片标题统一为「会话上下文已自动压缩。」，手动压缩不写「自动」", () => {
    const auto = appendEvents([], null, new Map(), [
      makeEvent({ type: "compaction", content: "", summary: "摘要" }),
    ]);
    const autoItem = auto.items.find((it) => it.type === "compaction_summary");
    if (!autoItem || autoItem.type !== "compaction_summary") {
      throw new Error("应生成 compaction_summary 卡片");
    }
    expect(autoItem.header).toBe("会话上下文已自动压缩。");

    const manual = appendEvents([], null, new Map(), [
      makeEvent({ type: "compaction", content: "", summary: "摘要", manual: true }),
    ]);
    const manualItem = manual.items.find((it) => it.type === "compaction_summary");
    if (!manualItem || manualItem.type !== "compaction_summary") {
      throw new Error("应生成 compaction_summary 卡片");
    }
    expect(manualItem.header).toBe("上下文已压缩");
  });

  it("压缩进度提示：本轮结束时兜底移除（压缩失败/取消不留残行）", () => {
    const r1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "warning", content: "正在压缩上下文..." }),
    ]);
    const r2 = appendEvents(r1.items, r1.streaming, new Map(), [
      makeEvent({ type: "done", content: "" }),
    ]);
    expect(
      r2.items.some((it) => it.type === "warning" && it.content.includes("正在压缩上下文"))
    ).toBe(false);
  });

  it("初始空 items + user 事件 → 1 个 user item", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "hi" }),
    ]);
    expect(result.items).toHaveLength(1);
    expect(result.items[0]).toEqual(expect.objectContaining({ type: "user", content: "hi" }));
    expect(result.streaming).toBeNull();
  });

  // v1.0.582：流式工具参数预览（ToolCallDelta）——片段先到时先建「调用中」卡片，
  // 参数按 index 归属并逐片拼接，不做 JSON 解析（半截 JSON 解析必失败）。
  it("tool_call_delta 先到 → 创建预览卡并逐片拼接参数", () => {
    const toolIdx = new Map<string, number>();
    const r1 = appendEvents([], null, toolIdx, [
      makeEvent({
        type: "tool_call_delta",
        index: 0,
        id: "call_1",
        name: "edit_file",
        arguments: '{"path":',
      }),
    ]);
    expect(r1.items).toHaveLength(1);
    expect(r1.items[0]).toEqual(
      expect.objectContaining({
        type: "tool_call",
        call_id: "call_1",
        tool_name: "edit_file",
        tool_args: '{"path":',
        status: "running",
        streamingArgs: true,
        streamIndex: 0,
      })
    );
    const r2 = appendEvents(r1.items, r1.streaming, toolIdx, [
      makeEvent({ type: "tool_call_delta", index: 0, arguments: '"a.txt"}' }),
    ]);
    expect(r2.items).toHaveLength(1);
    expect((r2.items[0] as ToolCallDisplayItem).tool_args).toBe('{"path":"a.txt"}');
  });

  it("tool_call_started 就地升级预览卡（权威参数覆盖半截 JSON），不产生第二张卡", () => {
    const toolIdx = new Map<string, number>();
    const r1 = appendEvents([], null, toolIdx, [
      makeEvent({
        type: "tool_call_delta",
        index: 0,
        id: "call_1",
        name: "edit_file",
        arguments: '{"path":',
      }),
    ]);
    const r2 = appendEvents(r1.items, r1.streaming, toolIdx, [
      makeEvent({
        type: "tool_call_started",
        call_id: "call_1",
        tool_name: "edit_file",
        tool_args: { path: "a.txt", content: "hi" },
      }),
    ]);
    expect(r2.items).toHaveLength(1);
    const card = r2.items[0] as ToolCallDisplayItem;
    expect(card.tool_args).toEqual({ path: "a.txt", content: "hi" });
    expect(card.streamingArgs).toBeUndefined();
    expect(toolIdx.get("call_1")).toBe(0);

    const r3 = appendEvents(r2.items, r2.streaming, toolIdx, [
      makeEvent({ type: "tool_call_finished", call_id: "call_1", tool_name: "edit_file", success: true }),
    ]);
    expect((r3.items[0] as ToolCallDisplayItem).status).toBe("success");
  });

  it("多个并行工具调用的增量片段按 index 归属各自预览卡，不串味", () => {
    const toolIdx = new Map<string, number>();
    const r = appendEvents([], null, toolIdx, [
      makeEvent({ type: "tool_call_delta", index: 0, id: "c0", name: "read_file", arguments: '{"p' }),
      makeEvent({ type: "tool_call_delta", index: 1, id: "c1", name: "grep", arguments: '{"q' }),
      makeEvent({ type: "tool_call_delta", index: 0, arguments: 'ath":"a"}' }),
    ]);
    expect(r.items).toHaveLength(2);
    expect((r.items[0] as ToolCallDisplayItem).tool_args).toBe('{"path":"a"}');
    expect((r.items[1] as ToolCallDisplayItem).tool_args).toBe('{"q');
  });

  // 2026-12-14（存疑项复核）：同名工具并行调用各有独立 call_id，去重必须按
  // call_id 而非 tool_name，否则第二张卡被丢弃、其 finished 经 name 回退串到第一张卡。
  it("同名工具并行调用（不同 call_id）各建一卡，finished 按 call_id 精确配对", () => {
    const toolIdx = new Map<string, number>();
    const r1 = appendEvents([], null, toolIdx, [
      makeEvent({ type: "tool_call_started", call_id: "c1", tool_name: "read_file", tool_args: { path: "a" } }),
      makeEvent({ type: "tool_call_started", call_id: "c2", tool_name: "read_file", tool_args: { path: "b" } }),
    ]);
    expect(r1.items).toHaveLength(2);
    expect((r1.items[0] as ToolCallDisplayItem).call_id).toBe("c1");
    expect((r1.items[1] as ToolCallDisplayItem).call_id).toBe("c2");

    const r2 = appendEvents(r1.items, r1.streaming, toolIdx, [
      makeEvent({ type: "tool_call_finished", call_id: "c2", tool_name: "read_file", success: true }),
    ]);
    expect((r2.items[0] as ToolCallDisplayItem).status).toBe("running");
    expect((r2.items[1] as ToolCallDisplayItem).status).toBe("success");
  });

  // 2026-12-14：finished 配对除 type 外还须校验 call_id。splice 移位后 toolIdx
  // 可能残留指向别卡的索引，只查 type 会把结果挂到错误的工具卡上。
  it("finished 配对校验 call_id：toolIdx 指向错误卡片时不串卡", () => {
    const toolIdx = new Map<string, number>();
    const r1 = appendEvents([], null, toolIdx, [
      makeEvent({ type: "tool_call_started", call_id: "c1", tool_name: "read_file", tool_args: {} }),
      makeEvent({ type: "tool_call_started", call_id: "c2", tool_name: "edit_file", tool_args: {} }),
    ]);
    // 模拟索引残留错误：c2 指向 c1 的卡（index 0）。
    toolIdx.set("c2", 0);
    const r2 = appendEvents(r1.items, r1.streaming, toolIdx, [
      makeEvent({ type: "tool_call_finished", call_id: "c2", tool_name: "edit_file", success: true }),
    ]);
    // c1（read_file）不应被误标；c2（write_file）才是成功者。
    expect((r2.items[0] as ToolCallDisplayItem).status).toBe("running");
    expect((r2.items[1] as ToolCallDisplayItem).status).toBe("success");
  });

  // R-插话-004：插话乐观气泡（无 timestamp）+ 注入点 User 事件回执 → 就地合并为一条
  it("插话乐观气泡（无 timestamp）与 User 事件回执就地合并，不产生重复气泡", () => {
    const optimistic: ChatDisplayItem[] = [
      { type: "user", content: "息县的两份合并为一份" },
    ];
    const result = appendEvents(optimistic, null, new Map(), [
      makeEvent({ type: "user", content: "息县的两份合并为一份", created_at: "2026-10-16T03:53:45Z" }),
    ]);
    expect(result.items).toHaveLength(1);
    expect(result.items[0]).toEqual(
      expect.objectContaining({
        type: "user",
        content: "息县的两份合并为一份",
        timestamp: "2026-10-16T03:53:45Z",
      })
    );
  });

  // 乐观气泡可能已被后续 tool/assistant 项埋住，合并须全列表扫描
  it("插话乐观气泡被后续项埋住时仍能合并（全列表扫描）", () => {
    const optimistic: ChatDisplayItem[] = [
      { type: "user", content: "原来的任务" },
      { type: "assistant", content: "执行中", timestamp: "2026-10-16T03:50:00Z" },
      { type: "user", content: "息县的两份合并为一份" },
      { type: "tool_call", call_id: "c1", tool_name: "read_file", status: "running" },
    ];
    const result = appendEvents(optimistic, null, new Map(), [
      makeEvent({ type: "user", content: "息县的两份合并为一份" }),
    ]);
    const users = result.items.filter((i) => i.type === "user");
    expect(users).toHaveLength(2);
    const merged = users.find((i) => i.content === "息县的两份合并为一份");
    expect(merged).toBeDefined();
    expect(merged!.timestamp).toBeTruthy();
  });

  // 已有 timestamp 的 user 气泡（正常消息）不与新 User 事件合并，各成一条
  it("已有 timestamp 的 user 气泡不被合并，新 User 事件独立成条", () => {
    const existing: ChatDisplayItem[] = [
      { type: "user", content: "你好", timestamp: "2026-10-16T03:50:00Z" },
    ];
    const result = appendEvents(existing, null, new Map(), [
      makeEvent({ type: "user", content: "你好" }),
    ]);
    expect(result.items).toHaveLength(2);
    expect(result.items.every((i) => i.type === "user")).toBe(true);
    const [first, second] = result.items as Array<Extract<ChatDisplayItem, { type: "user" }>>;
    expect(first.timestamp).toBe("2026-10-16T03:50:00Z");
    expect(second.timestamp).toBeTruthy();
  });

  // 正文不同不合并（防误吞两条不同插话）
  it("正文不同的乐观气泡不合并", () => {
    const optimistic: ChatDisplayItem[] = [
      { type: "user", content: "插话A" },
    ];
    const result = appendEvents(optimistic, null, new Map(), [
      makeEvent({ type: "user", content: "插话B" }),
    ]);
    expect(result.items).toHaveLength(2);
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

  // R-FIX-2026-10-12：斜杠系统命令（/clear /save /export /rewind /undo /redo /compact）
  // 的执行结果经 system 事件推送，必须渲染为灰色信息框（此前被归入「不产生展示项」）
  it("system 事件产生 system 展示项（斜杠系统命令回执）", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "system", content: "✅ 会话已保存。" }),
    ]);
    expect(result.items).toHaveLength(1);
    expect(result.items[0]).toEqual(
      expect.objectContaining({ type: "system", content: "✅ 会话已保存。" })
    );
  });

  it("空内容的 system 事件不产生展示项", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "system", content: "   " }),
    ]);
    expect(result.items).toHaveLength(0);
  });

  it("超长 thinking 累积时 reasoning 被截断到最近 200000 字符（防冻结）", () => {
    // 构造 3 段各 100k 字符的 thinking（内容互不相同），总长 300k > 200k 上限
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "thinking", content: "A".repeat(100_000) }),
      makeEvent({ type: "thinking", content: "B".repeat(100_000) }),
      makeEvent({ type: "thinking", content: "C".repeat(100_000) }),
    ]);
    expect(result.streaming).not.toBeNull();
    const reasoning = result.streaming!.reasoning;
    // 截断后仅保留最近 200k 字符（即后两段 B+C）
    expect(reasoning.length).toBe(200_000);
    expect(reasoning.endsWith("C".repeat(100_000))).toBe(true);
    expect(reasoning.startsWith("B".repeat(100_000))).toBe(true);
    // 最旧的一段 A 已被丢弃
    expect(reasoning.startsWith("A".repeat(100_000))).toBe(false);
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

  it("真实流式场景：工具调用与总结在不同批次，done 仍为最后一个 assistant 注入 <summary-start>", () => {
    // 模拟真实事件流：工具调用发生在较早的批次（rAF 分批 flush），
    // 总结正文 + session_stats + done 在最后一批到达。
    // 此时本批 sawToolCall 为 false，且 session_stats 已在 items 末尾插入统计行，
    // 旧实现会因「最后一项不是 assistant」而注入失败，导致总结无法识别。
    const batch1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "帮我修复 bug" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: "正在修复…" }),
    ]);
    const result = appendEvents(batch1.items, batch1.streaming, new Map(), [
      makeEvent({ type: "token", content: "Bug已修复！" }),
      makeEvent({ type: "session_stats", tool_call_count: 1, iteration_count: 3 }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    // 最后一个 assistant 消息（总结）应被注入 <summary-start>
    const last = assistants[assistants.length - 1];
    expect(last.content).toContain("Bug已修复！");
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(true);
    // session_stats 生成的统计行应保留
    const stats = result.items.filter((i) => i.type === "system" && i.content.startsWith("📊"));
    expect(stats).toHaveLength(1);
    expect((stats[0] as Extract<ChatDisplayItem, { type: "system" }>).content).toContain(
      "1 次工具调用"
    );
  });

  it("竞态回归：总结跨多批次累积时，done 批次保留完整总结而非截断", () => {
    // 模拟真实竞态：总结正文跨多个 rAF 批次流式累积在 streamingAssistant 中，
    // 最后一批含少量 token + inference_complete + session_stats + done。
    // 修复前若 streamingAssistant 被提前清空，最后一批只有末尾几个 token，
    // 且 inference_complete 因 hasPendingContent=true 跳过完整内容，总结被截断。
    // 修复后 streamingAssistant 原样传入，完整总结应保留为一条 assistant 消息。
    const batch1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "帮我完成重构" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: "## 任务完成\n\n**完成的功能**：重构核心模块" }),
      makeEvent({ type: "token", content: "\n**修改的文件**：src/core.rs、src/lib.rs" }),
    ]);
    // 此时 streamingAssistant 已累积大部分总结
    expect(batch1.streaming?.content).toContain("重构核心模块");

    // 最后一批：末尾 token + inference_complete（完整内容）+ session_stats + done
    const result = appendEvents(batch1.items, batch1.streaming, new Map(), [
      makeEvent({ type: "token", content: "\n**结论**：任务完成" }),
      makeEvent({
        type: "inference_complete",
        content: "## 任务完成\n\n**完成的功能**：重构核心模块\n**修改的文件**：src/core.rs、src/lib.rs\n**结论**：任务完成",
        has_tool_calls: false,
      }),
      makeEvent({ type: "session_stats", tool_call_count: 1, iteration_count: 2 }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    // 完整总结应合并为一条 assistant 消息，而非被截断成末尾碎片
    expect(assistants).toHaveLength(1);
    expect(assistants[0].content).toContain("重构核心模块");
    expect(assistants[0].content).toContain("**结论**：任务完成");
    expect(assistants[0].content.trimStart().startsWith("<summary-start>")).toBe(true);
    expect(result.streaming).toBeNull();
  });

  it("真实流式场景：多轮会话中纯问答轮次不注入 <summary-start>", () => {
    // 第一轮：工具调用式任务（含总结）
    const turn1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "帮我改功能" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: "功能已添加！" }),
      makeEvent({ type: "done" }),
    ]);
    // 第二轮：纯问答（无工具调用），不应把答案误判为总结
    const turn2 = appendEvents(turn1.items, null, new Map(), [
      makeEvent({ type: "user", content: "这个功能怎么用？" }),
      makeEvent({ type: "token", content: "点击按钮即可使用" }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = turn2.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    const last = assistants[assistants.length - 1];
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(false);
  });

  it("v1.0.202 回归：工具调用与总结跨批次，流式总结仍标记 likelySummary=true", () => {
    // 真实场景 rAF 批次切分：工具调用在前一批，总结正文 token 在后一批。
    // 修复前 appendEvents 每批把 sawToolCall 重置为 false，后一批总结 token 无法
    // 标记 likelySummary → 实时渲染把总结当普通正文以未格式化的纯文本显示（格式不对）。
    const batch1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
    ]);
    const batch2 = appendEvents(batch1.items, batch1.streaming, new Map(), [
      makeEvent({ type: "token", content: "<summary-start>\n## 任务完成\n**结论**：已完成" }),
    ]);
    expect(batch2.streaming?.likelySummary).toBe(true);
  });

  it("v1.0.202 回归：token 丢片导致残留缓冲不完整时，<summary-start> 总结用完整内容覆盖", () => {
    // 根因复现：长总结流式期间后端 Token 事件走 try_send，通道繁忙时丢片，导致
    // streamingAssistant 里的缓冲不完整（只到"重构核心模块"为止，缺后续段落）。
    // 修复前 keepPending 把 `<summary-start>` 与 `<interrupt-start>` 混为一谈，
    // 在内容以 `<summary-start>` 开头（正常完成）且缓冲有残留时误判 keepPending=true，
    // 保留不完整缓冲而不是用 InferenceComplete.content 权威完整正文覆盖——
    // 实时渲染因此只显示总结的一部分且未格式化。修复后仅 `<interrupt-start>` 触发保留。
    const partial = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "帮我重构" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: "好的，下面是最终总结：\n<summary-start>\n## 任务完成\n**完成的功能**：重构核心模块" }),
    ]);
    // 缓冲不完整（模拟丢片：没有后续的"**修改的文件**"和"**结论**"）
    expect(partial.streaming?.content).not.toContain("**修改的文件**");

    const full = "好的，下面是最终总结：\n<summary-start>\n## 任务完成\n**完成的功能**：重构核心模块\n**修改的文件**：src/core.rs、src/lib.rs\n**结论**：已完成\n</summary-end>";
    const result = appendEvents(partial.items, partial.streaming, new Map(), [
      makeEvent({ type: "inference_complete", content: full, has_tool_calls: false }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    // 关键断言：用权威完整正文覆盖，而不是保留缺片缓冲——实时渲染与重开一致
    expect(assistants[0].content).toContain("**修改的文件**");
    expect(assistants[0].content).toContain("**结论**：已完成");
    expect(assistants[0].content.trimStart().startsWith("<summary-start>")).toBe(true);
    expect(result.streaming).toBeNull();
  });

  it("v1.0.202 回归：中断总结（<interrupt-start>）仍保留用户已看到的正文，不覆盖", () => {
    // 确保修复没有破坏中断场景：内容以 <interrupt-start> 开头且缓冲为普通正文（非中断）
    // 时，应保留正文缓冲，不被中断总结覆盖。
    const batch1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "帮我写一个功能" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: "正在处理，功能部分功能已完成：" }),
    ]);
    const interrupt = "<interrupt-start>\n## ⚠ 用户手工中断\n\n任务在执行过程中被用户手工中断\n</interrupt-end>";
    const result = appendEvents(batch1.items, batch1.streaming, new Map(), [
      makeEvent({ type: "inference_complete", content: interrupt, has_tool_calls: false }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    // 保留用户已看到的正文，而非被中断总结覆盖（keepPending 行为在修复后仍成立）
    expect(assistants[0].content).toContain("正在处理，功能部分功能已完成");
    expect(assistants[0].content).not.toContain("用户手工中断");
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
    expect(original[0]).toEqual({ type: "user", content: "original" }); // 原对象不被突变（无 _id）
    expect(result.items).toHaveLength(2);
    expect(result.items[0]).toEqual({ type: "user", content: "original", _id: "m0" });
    expect(result.items[1]).toEqual(expect.objectContaining({ type: "user", content: "new", _id: "m1" }));
  });

  it("appendEvents：session_stats 事件生成「📊 本轮对话」统计行", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "任务完成" }),
      makeEvent({
        type: "session_stats",
        total_input_tokens: 1886828,
        total_output_tokens: 5382,
        total_cost_usd: 0.0,
        tool_call_count: 17,
        iteration_count: 17,
      }),
      makeEvent({ type: "done" }),
    ]);
    const stats = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> => i.type === "system"
    );
    expect(stats).toHaveLength(1);
    expect(stats[0].content).toContain("📊 本轮对话");
    expect(stats[0].content).toContain("输入1,886,828");
    expect(stats[0].content).toContain("17 次工具调用");
    expect(stats[0].content).toContain("17 轮迭代");
    // 统计行应位于 task_summary 卡片之前
    const statsIdx = result.items.findIndex((i) => i.type === "system");
    const summaryIdx = result.items.findIndex((i) => i.type === "task_summary");
    expect(statsIdx).toBeGreaterThan(-1);
    expect(summaryIdx).toBeGreaterThan(statsIdx);
  });

  it("rebuildDisplayItemsFromEvents：session_stats 事件生成统计行（会话重载路径）", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "user", content: "帮我改功能" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({
        type: "inference_complete",
        content: "<summary-start>\n## 任务完成\n功能已实现\n<summary-end>",
      }),
      makeEvent({
        type: "session_stats",
        total_input_tokens: 1234,
        total_output_tokens: 567,
        total_cost_usd: 0.0012,
        tool_call_count: 3,
        iteration_count: 5,
      }),
      makeEvent({ type: "done" }),
    ]);
    const stats = items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> => i.type === "system"
    );
    expect(stats).toHaveLength(1);
    expect(stats[0].content).toContain("📊 本轮对话");
    expect(stats[0].content).toContain("输入1,234");
    expect(stats[0].content).toContain("3 次工具调用");
    // 统计行在 task_summary 之前
    const statsIdx = items.findIndex((i) => i.type === "system");
    const summaryIdx = items.findIndex((i) => i.type === "task_summary");
    expect(statsIdx).toBeGreaterThan(-1);
    expect(summaryIdx).toBeGreaterThan(statsIdx);
  });

  it("appendEvents：无 session_stats 事件时不生成统计行", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "任务完成" }),
      makeEvent({ type: "done" }),
    ]);
    const stats = result.items.filter((i) => i.type === "system");
    expect(stats).toHaveLength(0);
  });

  it("真实 LIVE 流：session_stats 事件仅携带结构化字段（无 content），统计行仍应生成", () => {
    // 后端实时推送的 session_stats 事件只带结构化字段、不带 content（content 仅会话回放时补齐），
    // 前端必须用结构化字段组装统计行。
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "## 任务完成\n功能已实现" }),
      makeEvent({
        type: "session_stats",
        total_input_tokens: 1886828,
        total_output_tokens: 5382,
        total_cost_usd: 0.0,
        tool_call_count: 17,
        iteration_count: 17,
      }),
      makeEvent({ type: "done" }),
    ]);
    const stats = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> => i.type === "system"
    );
    expect(stats).toHaveLength(1);
    expect(stats[0].content).toContain("📊 本轮对话");
    expect(stats[0].content).toContain("输入1,886,828");
    expect(stats[0].content).toContain("输出5,382");
    expect(stats[0].content).toContain("17 次工具调用");
    expect(stats[0].content).toContain("17 轮迭代");
    // 统计行位于 assistant 总结与 task_summary 卡片之间
    const assistantIdx = result.items.findIndex((i) => i.type === "assistant");
    const statsIdx = result.items.findIndex((i) => i.type === "system");
    const summaryIdx = result.items.findIndex((i) => i.type === "task_summary");
    expect(assistantIdx).toBeGreaterThan(-1);
    expect(statsIdx).toBeGreaterThan(assistantIdx);
    expect(summaryIdx).toBeGreaterThan(statsIdx);
  });

  it("真实会话回放：InferenceComplete(总结) → session_stats → done 序列生成统计行", () => {
    // 模拟 get_session 从会话文件转换出的前端事件（session_stats 带 content）
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "user", content: "帮我修复 bug" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({
        type: "inference_complete",
        content: "<summary-start>\n\n## 任务完成\n\n功能已实现\n\n<summary-end>",
      }),
      makeEvent({
        type: "session_stats",
        content: "📊 本轮对话：输入4149157 / 输出6958 tokens，估费¥0.0000，92 次工具调用、50 轮迭代",
        total_input_tokens: 4149157,
        total_output_tokens: 6958,
        total_cost_usd: 0.0,
        tool_call_count: 92,
        iteration_count: 50,
      }),
      makeEvent({ type: "done" }),
    ]);
    const stats = items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> => i.type === "system"
    );
    expect(stats).toHaveLength(1);
    expect(stats[0].content).toContain("📊 本轮对话");
    expect(stats[0].content).toContain("输入4149157");
    expect(stats[0].content).toContain("92 次工具调用");
    const statsIdx = items.findIndex((i) => i.type === "system");
    const summaryIdx = items.findIndex((i) => i.type === "task_summary");
    expect(statsIdx).toBeGreaterThan(-1);
    expect(summaryIdx).toBeGreaterThan(statsIdx);
  });

  it("兜底：session_stats 事件缺失但传入 fallbackStats 时，done 生成统计行", () => {
    // 异常/竞态场景：session_stats 事件未到达，但 useAgent 已累计 token/费用/工具次数。
    // done 事件必须用 fallbackStats 兜底补出统计行，保证任务完成后统计始终可见。
    const result = appendEvents(
      [],
      null,
      new Map(),
      [
        makeEvent({ type: "user", content: "帮我修复 bug" }),
        makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
        makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
        makeEvent({ type: "token", content: "## 任务完成\n功能已实现" }),
        makeEvent({ type: "done" }),
      ],
      {
        total_input_tokens: 1886828,
        total_output_tokens: 5382,
        total_cost_usd: 0.0,
        tool_call_count: 17,
        iteration_count: 17,
      }
    );
    const stats = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> => i.type === "system"
    );
    expect(stats).toHaveLength(1);
    expect(stats[0].content).toContain("📊 本轮对话");
    expect(stats[0].content).toContain("输入1,886,828");
    expect(stats[0].content).toContain("输出5,382");
    expect(stats[0].content).toContain("17 次工具调用");
    expect(stats[0].content).toContain("17 轮迭代");
    // 统计行位于 assistant 总结与 task_summary 卡片之间
    const assistantIdx = result.items.findIndex((i) => i.type === "assistant");
    const statsIdx = result.items.findIndex((i) => i.type === "system");
    const summaryIdx = result.items.findIndex((i) => i.type === "task_summary");
    expect(assistantIdx).toBeGreaterThan(-1);
    expect(statsIdx).toBeGreaterThan(assistantIdx);
    expect(summaryIdx).toBeGreaterThan(statsIdx);
  });

  it("兜底：已有 session_stats 统计行时不重复补全", () => {
    // 正常路径：session_stats 已生成统计行，done 的 fallback 不应再重复添加
    const result = appendEvents(
      [],
      null,
      new Map(),
      [
        makeEvent({ type: "user", content: "帮我修复 bug" }),
        makeEvent({ type: "token", content: "## 任务完成\n功能已实现" }),
        makeEvent({
          type: "session_stats",
          total_input_tokens: 100,
          total_output_tokens: 200,
          total_cost_usd: 0.0,
          tool_call_count: 3,
          iteration_count: 5,
        }),
        makeEvent({ type: "done" }),
      ],
      {
        total_input_tokens: 999,
        total_output_tokens: 999,
        total_cost_usd: 0.0,
        tool_call_count: 99,
        iteration_count: 99,
      }
    );
    const stats = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> => i.type === "system"
    );
    expect(stats).toHaveLength(1);
    expect(stats[0].content).toContain("输入100");
    expect(stats[0].content).not.toContain("输入999");
  });

  it("v1.0.280：formatElapsedSuffix 输出 耗时：MM分SS秒（秒零填充）", () => {
    // 无耗时/0 → 空串
    expect(formatElapsedSuffix()).toBe("");
    expect(formatElapsedSuffix(0)).toBe("");
    // 25 分 3 秒 → 秒补零
    expect(formatElapsedSuffix(25 * 60 * 1000 + 3 * 1000)).toBe("，耗时：25分03秒");
    // 恰好 60 秒 → 1分00秒
    expect(formatElapsedSuffix(60 * 1000)).toBe("，耗时：1分00秒");
    // 纯秒不足 1 分
    expect(formatElapsedSuffix(9 * 1000)).toBe("，耗时：0分09秒");
  });

  it("v1.0.280：session_stats 带头耗时剔除；已有 content 未带耗时则追加", () => {
    // 结构化字段组装：耗时拼到统计行末尾
    const r1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "hi" }),
      makeEvent({
        type: "session_stats",
        total_input_tokens: 100,
        total_output_tokens: 200,
        total_cost_usd: 0.0,
        tool_call_count: 3,
        iteration_count: 5,
        elapsed_duration_ms: 1503000,
      }),
      makeEvent({ type: "done" }),
    ]);
    const s1 = r1.items.filter((i) => i.type === "system");
    expect(s1[0].content).toContain("5 轮迭代");
    expect(s1[0].content).toContain("，耗时：25分03秒");

    // 历史回放：content 已存在但未带耗时 → 追加耗时
    const r2 = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "hi" }),
      makeEvent({
        type: "session_stats",
        content: "📊 本轮对话：输入100 / 输出200 tokens，估费¥0.0000，3 次工具调用、5 轮迭代",
        total_input_tokens: 100,
        total_output_tokens: 200,
        total_cost_usd: 0.0,
        tool_call_count: 3,
        iteration_count: 5,
        elapsed_duration_ms: 1503000,
      }),
      makeEvent({ type: "done" }),
    ]);
    const s2 = r2.items.filter((i) => i.type === "system");
    expect(s2[0].content).toContain("，耗时：25分03秒");

    // 已带耗时 → 不重复追加
    const r3 = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "hi" }),
      makeEvent({
        type: "session_stats",
        content: "📊 本轮对话：3 次工具调用、5 轮迭代，耗时：25分03秒",
        total_input_tokens: 100,
        total_output_tokens: 200,
        total_cost_usd: 0.0,
        tool_call_count: 3,
        iteration_count: 5,
        elapsed_duration_ms: 1503000,
      }),
      makeEvent({ type: "done" }),
    ]);
    const s3 = r3.items.filter((i) => i.type === "system");
    expect(s3[0].content.match(/耗时：/g)).toHaveLength(1);
  });

  it("中断场景：inference_complete 携带总结内容且无残留 token 时渲染为 assistant 消息", () => {
    // 模拟 stop_inference 中断：后端推送带 <summary-start> 的 inference_complete，
    // 且当前无残留流式缓冲（前端已冲刷），总结应正常渲染为 assistant 消息
    const summary = "<summary-start>\n## 任务完成（已中断）\n\n任务被中断\n\n<summary-end>";
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "tool_call_started", tool_name: "read_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "read_file", success: true }),
      makeEvent({ type: "inference_complete", content: summary }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    expect(assistants[0].content).toContain("任务完成（已中断）");
    expect(assistants[0].content.trimStart().startsWith("<summary-start>")).toBe(true);
    expect(result.streaming).toBeNull();
  });

  it("R40 回归：中断总结（<interrupt-start>）不被 done 再前置 <summary-start> 标记", () => {
    // 真实 stop_inference 场景：后端推送 <interrupt-start> 中断总结 + done 事件。
    // done 分支此前只检查 <summary-start> 前缀，会给中断总结再前置 <summary-start>\n，
    // 该标记被 splitSummaryContent 切入 leadIn 后在渲染时裸露显示（用户实测泄露）。
    // 修复后不应注入，内容保持以 <interrupt-start> 开头。
    const interruptSummary = "<interrupt-start>\n## ⚠ 用户手工中断\n\n任务在执行过程中被用户手工中断\n</interrupt-end>";
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "tool_call_started", tool_name: "read_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "read_file", success: true }),
      makeEvent({ type: "inference_complete", content: interruptSummary }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants.length).toBeGreaterThanOrEqual(1);
    const last = assistants[assistants.length - 1];
    expect(last.content.trimStart().startsWith("<interrupt-start>")).toBe(true);
    // 关键断言：done 未给中断总结前置 <summary-start>（标记泄露根因）
    expect(last.content).not.toContain("<summary-start>");
  });

  it("R40 补充回归：正常完成总结（模型自带标记）经渲染管线无标记泄露", () => {
    // 正常完成场景 A：模型按系统提示输出 <summary-start> 前缀总结。
    // 验证 done 跳过注入 + splitSummaryContent/stripSummaryMarkers 渲染管线后无标记残留。
    const modelSummary = "<summary-start>\n## 任务完成\n**完成的功能**：修复路由\n**结论**：已完成\n</summary-end>";
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "修复路由问题" }),
      makeEvent({ type: "tool_call_started", tool_name: "read_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "read_file", success: true }),
      makeEvent({ type: "token", content: modelSummary }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants.length).toBeGreaterThanOrEqual(1);
    const last = assistants[assistants.length - 1];
    // done 未重复注入（模型已自带前缀，只保留一个 <summary-start>）
    expect(last.content.indexOf("<summary-start>")).toBe(last.content.lastIndexOf("<summary-start>"));
    // 渲染管线（ChatPanel 同款：split + strip）后无任何标记残留
    const { leadIn, body } = splitSummaryContent(last.content);
    expect(stripSummaryMarkers(leadIn)).not.toContain("<summary-start>");
    expect(stripSummaryMarkers(body)).not.toContain("<summary");
    expect(stripSummaryMarkers(body)).toContain("修复路由");
  });

  it("R40 补充回归：引导语+中部标记的正常总结（最坏双重标记情况）渲染后无泄露", () => {
    // 正常完成场景 C（最坏情况）：模型输出「引导语 + 中部 <summary-start>」（非前缀），
    // done 分支 startsWith 检查不命中 → 再前置注入一个 <summary-start>（双重标记）。
    // splitSummaryContent 以位置 0 的注入标记切分，leadIn 为空；
    // stripSummaryMarkers 全局剥离所有标记出现 → 渲染无泄露。
    const modelOutput = "前三个阶段已全部完成。下面是项目总结：\n\n<summary-start>\n\n## 任务完成\n\n功能已实现\n\n</summary-end>";
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "做三个阶段" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: modelOutput }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants.length).toBeGreaterThanOrEqual(1);
    const last = assistants[assistants.length - 1];
    // done 注入了前缀标记（此时内容含两个 <summary-start>）
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(true);
    // 渲染管线后：leadIn 与 body 均无任何 summary 标记残留，正文完整保留
    const { leadIn, body } = splitSummaryContent(last.content);
    const strippedLeadIn = stripSummaryMarkers(leadIn);
    const strippedBody = stripSummaryMarkers(body);
    expect(strippedLeadIn).not.toContain("<summary");
    expect(strippedBody).not.toContain("<summary");
    expect(strippedBody).toContain("前三个阶段已全部完成");
    expect(strippedBody).toContain("功能已实现");
  });

  it("v1.0.305：done 仅对真正的收尾助手消息打标 isTurnFinal=true", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "帮我重构" }),
      makeEvent({ type: "tool_call_started", tool_name: "read_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "read_file", success: true }),
      makeEvent({ type: "token", content: "第一阶段已核对" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c2" }),
      makeEvent({ type: "tool_call_finished", call_id: "c2", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: "<summary-start>\n## 任务完成\n重构完成\n</summary-end>" }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    // 有 2 条助手消息：中间进度陈述 + 收尾总结
    expect(assistants.length).toBeGreaterThanOrEqual(2);
    // 只有最后一条（收尾总结）被标记 isTurnFinal，中间进度陈述不被标记
    const last = assistants[assistants.length - 1];
    expect(last.isTurnFinal).toBe(true);
    assistants.slice(0, -1).forEach((m) => expect(m.isTurnFinal).not.toBe(true));
  });

  it("v1.0.305：rebuild 路径同样只对收尾助手消息打标 isTurnFinal", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "user", content: "帮我改功能" }),
      makeEvent({ type: "tool_call_started", tool_name: "edit_file", call_id: "c1" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "edit_file", success: true }),
      makeEvent({ type: "token", content: "中间进度…" }),
      makeEvent({ type: "inference_complete", content: "最后收尾总结，任务完成\n</summary-end>" }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    const last = assistants[assistants.length - 1];
    // 收尾助手消息被注入 <summary-start> 且打标 isTurnFinal
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(true);
    expect(last.isTurnFinal).toBe(true);
    // 中间进度陈述未被标记
    assistants.slice(0, -1).forEach((m) => expect(m.isTurnFinal).not.toBe(true));
  });

  it("v1.0.305：finalizeFinishedTurn 兜底路径为收尾助手消息打标 isTurnFinal", () => {
    // 模拟无 done 事件的收尾：工具调用 + 未带 summary 标记的总结文本已入 items
    const base: ChatDisplayItem[] = [
      { type: "user", content: "帮我修复 bug" },
      { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
      { type: "assistant", content: "bug 已修复" },
    ];
    const finalized = finalizeFinishedTurn(base);
    const assistants = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    const last = assistants[assistants.length - 1];
    expect(last.isTurnFinal).toBe(true);
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(true);
  });

  it("v1.0.533：finalizeFinishedTurn 中断轮打标 turnInterrupted 且不判任务完成", () => {
    // 模拟异常终止：模型断流前已自行输出 <summary-start>（摘要写到一半），
    // 收官时 interrupted=true——不得判完成，须标记 turnInterrupted
    const base: ChatDisplayItem[] = [
      { type: "user", content: "帮我修复 bug" },
      { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
      { type: "assistant", content: "<summary-start>\n## 任务完成\n主体功能已修复，剩余：…（断流）" },
    ];
    const finalized = finalizeFinishedTurn(base, undefined, { interrupted: true });
    const assistants = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    const last = assistants[assistants.length - 1];
    expect(last.turnInterrupted).toBe(true);
    expect(last.isTurnFinal).not.toBe(true);
    // 不重复注入 <summary-start>（模型已自带）
    expect(last.content.split("<summary-start>").length - 1).toBe(1);
    // 不追加 task_summary 卡片
    expect(finalized.some((i) => i.type === "task_summary")).toBe(false);
  });

  it("v1.0.533：事件流重载时 error 终止的最后一轮打标 turnInterrupted", () => {
    // 模拟重载：本轮以 error 事件终止（无正常 done 收尾），模型断流前已输出 summary 标志
    const events = [
      makeEvent({ type: "user", content: "帮我修复 bug" }),
      makeEvent({ type: "tool_call_started", call_id: "c1", tool_name: "edit_file" }),
      makeEvent({
        type: "token",
        content: "<summary-start>\n## 任务完成\n主体功能已修复（断流）",
      }),
      makeEvent({ type: "error", content: "provider stream dropped" }),
    ];
    const items = rebuildDisplayItemsFromEvents(events);
    const assistants = items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    const last = assistants[assistants.length - 1];
    expect(last.turnInterrupted).toBe(true);
    expect(last.isTurnFinal).not.toBe(true);
  });

  it("正常流式：inference_complete 内容已由 token 承载时不重复渲染", () => {
    // 正常流程中正文已通过 token 事件流式输出，inference_complete 只是标记，
    // 不应把完整正文再渲染一遍导致重复
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "## 任务完成\n功能已实现" }),
      makeEvent({
        type: "inference_complete",
        content: "## 任务完成\n功能已实现",
        has_tool_calls: false,
      }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    expect(assistants[0].content).toBe("## 任务完成\n功能已实现");
  });

  it("回归（实时分批）：state_changed 落在 token 与 inference_complete 之间时正文只渲染一条", () => {
    // 真实事件序：Token*（Inferring）→ StateChanged(Inferring→Deciding) →
    // InferenceComplete（完整正文）。旧实现 state_changed 会 flushStreaming，
    // 把累积正文提前落成 assistant，随后 inference_complete 又推一条，
    // 同一段非思考正文渲染两遍（用户截图 08:35 两份同文气泡）。
    let items: ChatDisplayItem[] = [];
    let streaming: { content: string; reasoning: string; likelySummary?: boolean } | null = null;
    const toolIdx = new Map<string, number>();
    const batches: AgentStreamEvent[][] = [
      [
        makeEvent({ type: "user", content: "看看这个" }),
        makeEvent({ type: "thinking", content: "先定位 VMT" }),
        makeEvent({ type: "token", content: "0x4ba508 指向 TStringList" }),
      ],
      [
        makeEvent({ type: "state_changed" }),
        makeEvent({ type: "token", content: " 的 VMT" }),
      ],
      [
        makeEvent({ type: "state_changed" }),
        makeEvent({
          type: "inference_complete",
          content: "0x4ba508 指向 TStringList 的 VMT",
          has_tool_calls: false,
        }),
        makeEvent({ type: "done" }),
      ],
    ];
    for (const batch of batches) {
      const r = appendEvents(items, streaming, toolIdx, batch);
      items = r.items;
      streaming = r.streaming;
    }
    const assistants = items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    expect(assistants[0].content).toBe("0x4ba508 指向 TStringList 的 VMT");
    expect(assistants[0].reasoning).toBe("先定位 VMT");
  });

  it("回归（重放重建）：state_changed 夹在 token 与 inference_complete 之间时不重复", () => {
    const events: AgentStreamEvent[] = [
      makeEvent({ type: "user", content: "看看这个" }),
      makeEvent({ type: "thinking", content: "先定位 VMT" }),
      makeEvent({ type: "token", content: "0x4ba508 指向 TStringList" }),
      makeEvent({ type: "state_changed" }),
      makeEvent({
        type: "inference_complete",
        content: "0x4ba508 指向 TStringList 的 VMT",
        has_tool_calls: false,
      }),
      makeEvent({ type: "done" }),
    ];
    const items = rebuildDisplayItemsFromEvents(events);
    const assistants = items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    expect(assistants[0].content).toBe("0x4ba508 指向 TStringList 的 VMT");
    expect(assistants[0].reasoning).toBe("先定位 VMT");
  });

  it("回归（兜底合并）：流式正文被 warning 提前 flush 后 inference_complete 就地合并而非重复", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "前半段正文" }),
      makeEvent({ type: "warning", content: "推理重试" }),
      makeEvent({
        type: "inference_complete",
        content: "前半段正文的后半段",
        has_tool_calls: false,
      }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    expect(assistants[0].content).toBe("前半段正文的后半段");
  });

  it("回归：1 字符 user 消息保留且阻断跨轮合并（不覆盖上一轮 assistant）", () => {
    // 旧实现 appendEvents 把 "(?/1/好)" 这类 1 字符 user 事件直接丢弃：既导致消息在
    // 实时路径消失，又让 inference_complete 的「提前 flush 合并」越过它命中上一轮
    // assistant 正文并就地改写。
    const first = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "第一轮问题" }),
      makeEvent({ type: "inference_complete", content: "好的", created_at: "2027-01-01T00:00:01Z" }),
      makeEvent({ type: "done" }),
    ]);
    expect(first.items.some((i) => i.type === "user" && i.content === "第一轮问题")).toBe(true);

    // 第二轮：1 字符 user "?" + 无 token 的 inference_complete，正文以上一轮 assistant 内容开头
    const second = appendEvents(first.items, null, new Map(), [
      makeEvent({ type: "user", content: "?", created_at: "2027-01-01T00:00:05Z" }),
      makeEvent({ type: "inference_complete", content: "好的，我来处理", created_at: "2027-01-01T00:00:06Z" }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = second.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(second.items.some((i) => i.type === "user" && i.content === "?")).toBe(true);
    expect(assistants.map((a) => a.content)).toEqual(["好的", "好的，我来处理"]);
  });

  it("回归：纯图片 user 消息（正文为空）不被过滤掉", () => {
    const event = makeEvent({
      type: "user",
      content: "",
      created_at: "2027-01-01T00:00:01Z",
    });
    (event as unknown as { images?: Array<{ media_type: string; data: string }> }).images = [
      { media_type: "image/png", data: "iVBORw0KGgo=" },
    ];

    const appended = appendEvents([], null, new Map(), [event]);
    const appendUser = appended.items.find((i) => i.type === "user");
    expect(appendUser && appendUser.type === "user" ? appendUser.images?.length : 0).toBe(1);

    const rebuilt = rebuildDisplayItemsFromEvents([event]);
    expect(rebuilt.some((i) => i.type === "user")).toBe(true);
  });

  it("回归：提前 flush 合并后时间戳采用权威事件 created_at", () => {
    const result = appendEvents([], null, new Map(), [
      makeEvent({ type: "token", content: "前半段正文" }),
      makeEvent({ type: "warning", content: "推理重试" }),
      makeEvent({
        type: "inference_complete",
        content: "前半段正文的后半段",
        has_tool_calls: false,
        created_at: "2027-01-01T12:34:56Z",
      }),
      makeEvent({ type: "done" }),
    ]);
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    expect(assistants[0].timestamp).toBe("2027-01-01T12:34:56Z");
  });

  it("中断场景：残留流式缓冲存在时 inference_complete 总结不重复渲染", () => {
    // 模型中断时残留部分输出在 streaming 中；此时后端注入以 <interrupt-start> 开头的中断总结，
    // 应跳过（避免与残留内容拼接重复），残留内容由 done 冲刷为 assistant 消息。
    // 注：真实中断标记是 <interrupt-start>；v1.0.202 起 <summary-start> 归为「正常完成」，
    // 必须用完整内容覆盖，不再作为中断保活信号。
    const result = appendEvents(
      [],
      { content: "项目的完整性验证已全面完成", reasoning: "" },
      new Map(),
      [
        makeEvent({
          type: "inference_complete",
          content: "<interrupt-start>\n## 任务完成（已中断）\n</interrupt-end>",
        }),
        makeEvent({ type: "done" }),
      ]
    );
    const assistants = result.items.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    expect(assistants[0].content).toBe("项目的完整性验证已全面完成");
  });

  it("markStaleRunningTools：超时的 running 工具卡片标记为 interrupted，未超时的不变", () => {
    const fresh: ChatDisplayItem = {
      type: "tool_call",
      call_id: "c1",
      tool_name: "read_file",
      status: "running",
      startedAt: Date.now(),
    };
    const stale: ChatDisplayItem = {
      type: "tool_call",
      call_id: "c2",
      tool_name: "browser_navigate",
      status: "running",
      startedAt: Date.now() - 200_000, // 超过 150s 阈值
    };
    const finished: ChatDisplayItem = {
      type: "tool_call",
      call_id: "c3",
      tool_name: "edit_file",
      status: "success",
      startedAt: Date.now() - 999_999,
    };

    const result = markStaleRunningTools(
      [fresh, stale, finished],
      150_000
    );

    expect(result[0]).toBe(fresh); // 未超时：引用不变
    expect(asToolCall(result[0]).status).toBe("running");
    expect(asToolCall(result[1]).status).toBe("interrupted"); // 超时：标记 interrupted
    expect(result[2]).toBe(finished); // 已完成：不变
  });

  // ── v1.0.436 P0 回归：长耗时子代理不得被 150s 阈值误判为「已中断」 ──
  //
  // 真实事故（2026-10-06 会话）：run_subagents_parallel 实际耗时
  // 336783ms / 400735ms，后端 ToolCallFinished success=true（子代理全部跑完），
  // 但前端 150s 兜底先把卡片标成「已中断」——用户看到的是全部中断且无原因。
  it("markStaleRunningTools：run_subagents_parallel 超 150s 仍在运行时不误判为中断", () => {
    const running400s: ChatDisplayItem = {
      type: "tool_call",
      call_id: "sub-1",
      tool_name: "run_subagents_parallel",
      status: "running",
      startedAt: Date.now() - 400_000, // 实测 400s，仍在正常执行
    };

    const result = markStaleRunningTools([running400s], 150_000);

    expect(asToolCall(result[0]).status).toBe("running");
    // 引用不变 → 不触发无谓重渲染
    expect(result[0]).toBe(running400s);
  });

  it("markStaleRunningTools：单任务 task 子代理同样豁免短阈值", () => {
    const running200s: ChatDisplayItem = {
      type: "tool_call",
      call_id: "task-1",
      tool_name: "task",
      status: "running",
      startedAt: Date.now() - 200_000,
    };
    const result = markStaleRunningTools([running200s], 150_000);
    expect(asToolCall(result[0]).status).toBe("running");
  });

  it("markStaleRunningTools：子代理批墙钟提高到 1800s 后，1600s 仍保持运行中", () => {
    const stillRunning: ChatDisplayItem = {
      type: "tool_call",
      call_id: "sub-2",
      tool_name: "run_subagents_parallel",
      status: "running",
      startedAt: Date.now() - 1_600_000, // < 1800s + 300s 余量
    };
    const result = markStaleRunningTools([stillRunning], 150_000);
    expect(asToolCall(result[0]).status).toBe("running");
  });

  it("markStaleRunningTools：子代理超过 2100s 硬上限才判定中断（兜底仍生效）", () => {
    const absurd: ChatDisplayItem = {
      type: "tool_call",
      call_id: "sub-3",
      tool_name: "run_subagents_parallel",
      status: "running",
      startedAt: Date.now() - 2_200_000, // 超过 1800s + 300s 硬上限
    };
    const result = markStaleRunningTools([absurd], 150_000);
    expect(asToolCall(result[0]).status).toBe("interrupted");
  });

  it("markStaleRunningTools：普通短工具的 150s 阈值行为不变（不回归）", () => {
    const staleNormal: ChatDisplayItem = {
      type: "tool_call",
      call_id: "n-1",
      tool_name: "read_file",
      status: "running",
      startedAt: Date.now() - 200_000,
    };
    const result = markStaleRunningTools([staleNormal], 150_000);
    expect(asToolCall(result[0]).status).toBe("interrupted");
  });

  // ── 回归：run_command 声明了 timeout_ms 时，150s 兜底不得提前标「已中断」 ──
  //
  // 真实事故（2026-10-21 会话）：run_command 传 timeout_ms=600000 +
  // timeout_to_background=true 跑嵌套 CLI 任务，后端合法地执行了约 9 分钟；
  // 前端 150s 兜底先把卡片标成「已中断」，但实际命令仍在跑（且最终
  // ToolCallFinished success=true）。判定阈值必须取自该次调用的 timeout_ms。
  it("markStaleRunningTools：run_command 按自身 timeout_ms 放宽，150s 仍运行时保持 running", () => {
    const longRun: ChatDisplayItem = {
      type: "tool_call",
      call_id: "rc-1",
      tool_name: "run_command",
      tool_args: JSON.stringify({ command: "cargo build", timeout_ms: 600_000 }),
      status: "running",
      startedAt: Date.now() - 400_000, // 400s < 600s + 余量
    };
    const result = markStaleRunningTools([longRun], 150_000);
    expect(asToolCall(result[0]).status).toBe("running");
    expect(result[0]).toBe(longRun); // 引用不变
  });

  it("markStaleRunningTools：run_command 声明短 timeout_ms 时，超过该值仍未被标中断", () => {
    // 声明 600s 只约束后端前台窗口；到点后端会「移交后台」并回 finished。
    // 在终态事件到达前，前端不能凭 150s/600s 自行判定中断。
    const overtime: ChatDisplayItem = {
      type: "tool_call",
      call_id: "rc-2",
      tool_name: "run_command",
      tool_args: JSON.stringify({ command: "cargo build", timeout_ms: 600_000 }),
      status: "running",
      startedAt: Date.now() - 700_000,
    };
    const result = markStaleRunningTools([overtime], 150_000);
    expect(asToolCall(result[0]).status).toBe("running");
  });

  it("markStaleRunningTools：run_command 未声明 timeout_ms 时也保持运行中（不再 150s 误判）", () => {
    const noTimeout: ChatDisplayItem = {
      type: "tool_call",
      call_id: "rc-3",
      tool_name: "run_command",
      tool_args: JSON.stringify({ command: "echo hi" }),
      status: "running",
      startedAt: Date.now() - 200_000,
    };
    const result = markStaleRunningTools([noTimeout], 150_000);
    expect(asToolCall(result[0]).status).toBe("running");
    expect(result[0]).toBe(noTimeout); // 引用不变：不触发无谓重渲染
  });

  it("markStaleRunningTools：run_command 超过 8 小时 + 余量后仍兜底标中断（兜底仍生效）", () => {
    const overtime: ChatDisplayItem = {
      type: "tool_call",
      call_id: "rc-4",
      tool_name: "run_command",
      tool_args: JSON.stringify({ command: "cargo build" }),
      status: "running",
      startedAt: Date.now() - (28_800_000 + 120_000),
    };
    const result = markStaleRunningTools([overtime], 150_000);
    expect(asToolCall(result[0]).status).toBe("interrupted");
  });

  // ── v1.0.436：工具完成时回填 durationMs，供「已用 Ns」冻结 ──
  it("tool_call_finished 回填 durationMs（供耗时秒数冻结）", () => {
    const events: AgentStreamEvent[] = [
      {
        type: "tool_call_started",
        call_id: "c1",
        tool_name: "run_subagents_parallel",
      } as AgentStreamEvent,
      {
        type: "tool_call_finished",
        call_id: "c1",
        tool_name: "run_subagents_parallel",
        success: true,
        duration_ms: 400735,
      } as AgentStreamEvent,
    ];
    const items = rebuildDisplayItemsFromEvents(events);
    const tool = items.find((i) => i.type === "tool_call") as any;
    expect(tool).toBeDefined();
    expect(tool.status).toBe("success");
    expect(tool.durationMs).toBe(400735);
  });

  it("markStaleRunningTools：无超时卡片时不返回新数组（避免无谓重渲染）", () => {
    const items: ChatDisplayItem[] = [
      { type: "user", content: "hi" },
      {
        type: "tool_call",
        call_id: "c1",
        tool_name: "read_file",
        status: "running",
        startedAt: Date.now(),
      },
    ];
    expect(markStaleRunningTools(items, 150_000)).toBe(items);
  });
});

// ============================================================================
// cleanToolErrorReason：工具调用失败原因清洗
// ============================================================================

// ============================================================================
// stripAnsiEscapes：system/warning 显示项的 ANSI 兜底剥离
// 2026-12-22 用户截图：后台命令完成回执的「[输出尾部]」出现 `[39m[1m[2m` 乱码。
// ============================================================================

describe("stripAnsiEscapes", () => {
  it("纯文本原样返回（含中文与换行）", () => {
    expect(stripAnsiEscapes("普通文本\n第二行")).toBe("普通文本\n第二行");
    expect(stripAnsiEscapes("")).toBe("");
  });

  it("剥离 SGR 颜色码（截图实况 [39m[1m[2m）", () => {
    expect(stripAnsiEscapes("\u001b[39m\u001b[1m\u001b[2m✓ built in 3.2s\u001b[22m")).toBe(
      "✓ built in 3.2s"
    );
    expect(stripAnsiEscapes("\u001b[31m失败\u001b[0m")).toBe("失败");
    expect(stripAnsiEscapes("\u001b[1;32m绿\u001b[m")).toBe("绿");
  });

  it("剥离光标/清屏 CSI、OSC 标题与超链接、字符集转义", () => {
    expect(stripAnsiEscapes("\u001b[2J\u001b[H正文")).toBe("正文");
    expect(stripAnsiEscapes("\u001b]0;标题\u0007正文")).toBe("正文");
    expect(stripAnsiEscapes("\u001b]8;;http://x\u001b\\链接\u001b]8;;\u001b\\")).toBe("链接");
    expect(stripAnsiEscapes("\u001b(Babc")).toBe("abc");
    expect(stripAnsiEscapes("\u001b7保存\u001b8")).toBe("保存");
  });

  it("system 事件重放路径剥离 ANSI（旧会话持久化的脏字节）", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({
        type: "system",
        content: "后台命令\"npm run build\"已执行完成（退出码 0）。\n[输出尾部]\n\u001b[39m\u001b[1mdone\u001b[0m",
      }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual(
      expect.objectContaining({
        type: "system",
        content: "后台命令\"npm run build\"已执行完成（退出码 0）。\n[输出尾部]\ndone",
      })
    );
  });

  it("system/warning 事件实时路径剥离 ANSI", () => {
    const r = appendEvents([], null, new Map(), [
      makeEvent({ type: "system", content: "\u001b[32mok\u001b[0m 完成" }),
      makeEvent({ type: "warning", content: "\u001b[33m警告\u001b[0m：磁盘空间不足" }),
    ]);
    const sys = r.items.find((i) => i.type === "system");
    const warn = r.items.find((i) => i.type === "warning");
    expect(sys && sys.type === "system" && sys.content).toBe("ok 完成");
    expect(warn && warn.type === "warning" && warn.content).toBe("警告：磁盘空间不足");
  });

  it("会话消息重放路径（displayItemsFromMessages）剥离 system 消息 ANSI", () => {
    const items = displayItemsFromMessages([
      { ...makeUserMsg("继续"), role: "system", content: "\u001b[2m已保存会话\u001b[22m" } as SessionMessage,
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toEqual(expect.objectContaining({ type: "system", content: "已保存会话" }));
  });
});

describe("cleanToolErrorReason", () => {
  it("去掉「工具 <tool> 执行失败」冗余前缀（避免与卡片工具名重复）", () => {
    expect(
      cleanToolErrorReason("工具 mcp__Playwright__browser_navigate 执行失败: 工具执行超时xxx", "mcp__Playwright__browser_navigate")
    ).toBe("工具执行超时xxx");
  });

  it("剥离 ANSI 控制码", () => {
    expect(cleanToolErrorReason("a\u001b[2mb\u001b[22m\nc", "x")).toBe("ab\nc");
  });

  it("丢弃「### Error」/「**Error**」表头噪音，但保留「Error: <详情>」并去掉其前缀", () => {
    const input =
      "### Error\n" +
      "Error: browserBackend.callTool: net::ERR_ABORTED at http://localhost:8099/_hover_test.html\n" +
      "Call log:\n" +
      "  - navigating to \"http://localhost:8099/_hover_test.html\"";
    expect(cleanToolErrorReason(input, "x")).toBe(
      "browserBackend.callTool: net::ERR_ABORTED at http://localhost:8099/_hover_test.html\nCall log:\n- navigating to \"http://localhost:8099/_hover_test.html\""
    );
  });

  it("空原因/纯噪音返回空串（前端此时改用「原因未知」兜底）", () => {
    expect(cleanToolErrorReason("", "x")).toBe("");
    expect(cleanToolErrorReason("### Error\nError\n", "x")).toBe("");
  });

  it("R-v1.0.308：剥离「工具参数错误 [read_file]: / 工具执行失败 [tool]:」前缀，只留具体原因", () => {
    expect(cleanToolErrorReason("工具参数错误 [read_file]: 读取范围：end_line 需要搭配 start_line（1-based）使用", "read_file")).toBe(
      "读取范围：end_line 需要搭配 start_line（1-based）使用"
    );
    expect(
      cleanToolErrorReason(
        "工具执行失败 [multi_file_edit]: 文件 'E:\\develop\\csip-php\\src\\Controllers\\Admin\\AdminController.php' 第 1 处编辑: 未找到 old_str。",
        "multi_file_edit"
      )
    ).toBe("文件 '.../Controllers/Admin/AdminController.php' 第 1 处编辑: 未找到 old_str。");
  });
});

// ============================================================================
// fallbackToolErrorText：工具调用失败时的兜底文案
// R-v1.0.308：不再用路径兜底——失败时优先显示具体原因；确无原因时固定"原因未知"。
// ============================================================================

describe("fallbackToolErrorText", () => {
  it("任何工具、无论是否携带路径，都固定返回「原因未知」", () => {
    expect(fallbackToolErrorText("read_file", "E:/a/b.php")).toBe("原因未知");
    expect(fallbackToolErrorText("read_file_lines", "")).toBe("原因未知");
    expect(fallbackToolErrorText("mcp__Playwright__browser_navigate", "")).toBe("原因未知");
    expect(fallbackToolErrorText("run_command", "E:/a/b.php")).toBe("原因未知");
    expect(fallbackToolErrorText()).toBe("原因未知");
  });
});

// ============================================================================
// backfillOriginalTimestamps：历史会话恢复时的原始时间戳回填
// ============================================================================

describe("backfillOriginalTimestamps", () => {
  it("事件真实 created_at 优先：messages 内容错配（压缩后）也不得覆盖（v1.0.404 重启时间修复）", () => {
    // 模拟会话被压缩后的真实故障：事件链保留全部 12 轮（含真实 created_at），
    // messages 只剩"摘要 + 最近几轮"。旧实现无条件用 messages 按序覆盖，把事件
    // 真实时间刷成会话创建时间，导致重启后所有消息时间变成打开时间。
    const items: ChatDisplayItem[] = [
      { type: "user", content: "第一轮问题", timestamp: "2026-07-02T10:00:00Z" },
      { type: "assistant", content: "第一轮回答", timestamp: "2026-07-02T10:00:05Z" },
      { type: "user", content: "第二轮问题", timestamp: "2026-07-02T10:05:00Z" },
      { type: "assistant", content: "第二轮回答", timestamp: "2026-07-02T10:05:10Z" },
    ];
    // 压缩后的 messages：只有摘要 user 与最近一轮，时间也完全不同
    const messages: SessionMessage[] = [
      {
        role: "user",
        content: "[历史消息摘要: 2 条用户消息, 20 条工具结果已压缩]",
        timestamp: "2026-07-02T09:00:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
      {
        role: "user",
        content: "第二轮问题",
        timestamp: "2026-07-02T10:05:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
    ];

    const out = backfillOriginalTimestamps(items, messages, "2026-07-02T09:00:00Z");

    // 所有事件真实 created_at 必须原样保留（含对象引用，不重建）
    expect(out[0]).toBe(items[0]);
    expect((out[0] as { timestamp?: string }).timestamp).toBe("2026-07-02T10:00:00Z");
    expect(out[1]).toBe(items[1]);
    expect((out[1] as { timestamp?: string }).timestamp).toBe("2026-07-02T10:00:05Z");
    expect(out[2]).toBe(items[2]);
    expect((out[2] as { timestamp?: string }).timestamp).toBe("2026-07-02T10:05:00Z");
    expect(out[3]).toBe(items[3]);
    expect((out[3] as { timestamp?: string }).timestamp).toBe("2026-07-02T10:05:10Z");
  });

  it("事件缺 created_at（旧会话）时才用 messages 匹配时间回填缺失项", () => {
    // rebuildDisplayItemsFromEvents v1.0.404 起对缺 created_at 的事件产出
    // timestamp=undefined（不再用 new Date() 兜底）；backfill 负责从 messages 补。
    const items: ChatDisplayItem[] = [
      { type: "user", content: "修复登录 bug" },
      { type: "assistant", content: "好的，我看看" },
      { type: "assistant", content: "已修复登录 bug", timestamp: "2026-07-02T10:01:00Z" },
    ];
    const messages: SessionMessage[] = [
      {
        role: "user",
        content: "修复登录 bug",
        timestamp: "2026-07-02T10:00:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
      {
        role: "assistant",
        content: "好的，我看看",
        timestamp: "2026-07-02T10:00:05Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
      {
        role: "assistant",
        content: "已修复登录 bug",
        timestamp: "2026-09-09T00:00:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
    ];

    const out = backfillOriginalTimestamps(items, messages);

    expect((out[0] as { timestamp?: string }).timestamp).toBe("2026-07-02T10:00:00Z");
    expect((out[1] as { timestamp?: string }).timestamp).toBe("2026-07-02T10:00:05Z");
    // 已有真实时间的项即便 messages 中有错配时间也保持不动
    expect(out[2]).toBe(items[2]);
    expect((out[2] as { timestamp?: string }).timestamp).toBe("2026-07-02T10:01:00Z");
  });

  it("空消息列表 / 空显示项时安全退化", () => {
    const items: ChatDisplayItem[] = [
      { type: "user", content: "hi", timestamp: "2026-07-02T20:00:00Z" },
    ];
    expect(backfillOriginalTimestamps(items, [])).toBe(items);

    const messages: SessionMessage[] = [
      {
        role: "user",
        content: "hi",
        timestamp: "2026-07-02T10:00:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
    ];
    expect(backfillOriginalTimestamps([], messages)).toEqual([]);
  });

  it("v1.0.688：agent-injected 注入消息不进入 user 时间匹配池", () => {
    // 事件重建出的 user 项缺时间；messages 里混有注入消息。
    // 旧实现按序兜底会把注入消息的时间/稳定 id 错配给真实用户气泡。
    const items: ChatDisplayItem[] = [
      { type: "user", content: "真实任务" },
    ];
    const messages: SessionMessage[] = [
      {
        role: "user",
        content: "【Task Gate】请复核后继续",
        name: "agent-injected",
        id: "inj-1",
        timestamp: "2026-07-02T11:00:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
      {
        role: "user",
        content: "真实任务",
        id: "real-1",
        timestamp: "2026-07-02T10:00:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
    ];
    const out = backfillOriginalTimestamps(items, messages);
    expect((out[0] as { timestamp?: string }).timestamp).toBe("2026-07-02T10:00:00Z");
    expect((out[0] as { messageId?: string }).messageId).toBe("real-1");
  });

  it("没有可用 user 项时保留 tool_call 等非时间项不受影响", () => {
    const items: ChatDisplayItem[] = [
      { type: "user", content: "帮我写个脚本" },
      {
        type: "tool_call",
        call_id: "c1",
        tool_name: "run_command",
        status: "success",
      },
      { type: "assistant", content: "脚本已写好" },
    ];
    const messages: SessionMessage[] = [
      {
        role: "user",
        content: "帮我写个脚本",
        timestamp: "2026-07-02T09:00:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
      {
        role: "assistant",
        content: "脚本已写好",
        timestamp: "2026-07-02T09:01:00Z",
        model: null,
        tokensUsed: null,
        toolCalls: null,
      },
    ];
    const out = backfillOriginalTimestamps(items, messages);
    expect((out[0] as { timestamp?: string }).timestamp).toBe("2026-07-02T09:00:00Z");
    // tool_call 项原样保留
    expect(out[1]).toBe(items[1]);
    expect((out[2] as { timestamp?: string }).timestamp).toBe("2026-07-02T09:01:00Z");
  });

  it("finalizeFinishedTurn：done 之外的收尾（无 done 事件）也能注入 <summary-start> 并补统计行", () => {
    // 模拟真实故障时序：流式总结 + 工具调用已入 items，但 run 以非 done 路径结束
    // （如后端 Error 只发 session_stats 不发 done、中止、超时重置）。
    // 此时 appendEvents 的 done 分支未执行 → 修复前总结未格式化、统计缺失。
    const base: ChatDisplayItem[] = [
      { type: "user", content: "帮我修复 bug" },
      { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
      { type: "assistant", content: "Bug已修复，问题已解决" },
    ];
    const finalized = finalizeFinishedTurn(base, {
      total_input_tokens: 1000,
      total_output_tokens: 500,
      total_cost_usd: 0.001,
      tool_call_count: 1,
      iteration_count: 3,
    });
    const assistants = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants).toHaveLength(1);
    // 总结被格式化（注入 <summary-start>）
    expect(assistants[0].content.trimStart().startsWith("<summary-start>")).toBe(true);
    // token 统计可见
    const stats = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> =>
        i.type === "system" && i.content.startsWith("📊")
    );
    expect(stats).toHaveLength(1);
    expect(stats[0].content).toContain("1 次工具调用");
    // 任务完成卡片存在
    expect(finalized.some((i) => i.type === "task_summary")).toBe(true);
  });

  it("finalizeFinishedTurn：done 已正常处理时是 no-op（不重复注入/统计）", () => {
    // 模拟 done 分支已工作的结果：最后一个 assistant 已带 <summary-start> 且已打标 isTurnFinal，
    // 且已有 📊 统计行与 task_summary 卡片 → finalize 应为真正 no-op。
    const base: ChatDisplayItem[] = [
      { type: "user", content: "帮我改功能" },
      { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
      { type: "assistant", content: "<summary-start>\n## 任务完成\n功能已实现", isTurnFinal: true },
      { type: "system", content: "📊 本轮对话：输入100 / 输出50 tokens，1 次工具调用" },
      { type: "task_summary" },
    ];
    const before = JSON.stringify(stampStableIds(base));
    const finalized = finalizeFinishedTurn(stampStableIds(base), {
      total_input_tokens: 100,
      total_output_tokens: 50,
      total_cost_usd: 0,
      tool_call_count: 1,
      iteration_count: 1,
    });
    expect(JSON.stringify(finalized)).toBe(before);
  });

  it("finalizeFinishedTurn：无工具调用的纯问答不注入 <summary-start>，但补统计行", () => {
    const base: ChatDisplayItem[] = [
      { type: "user", content: "2+2=?" },
      { type: "assistant", content: "答案是 4" },
    ];
    const finalized = finalizeFinishedTurn(base, {
      total_input_tokens: 88,
      total_output_tokens: 12,
      total_cost_usd: 0,
      tool_call_count: 0,
      iteration_count: 1,
    });
    const assistants = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants[0].content.trimStart().startsWith("<summary-start>")).toBe(false);
    expect(finalized.some((i) => i.type === "task_summary")).toBe(false);
    const stats = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> =>
        i.type === "system" && i.content.startsWith("📊")
    );
    expect(stats).toHaveLength(1);
    expect(stats[0].content).toContain("输入88");
  });
});

describe("isTerminalCompletionContent", () => {
  // 阶段性小结（仍要继续动手）→ 判定为非终态，避免误报「任务完成」
  it("英文延续意图（Let me verify/check …）判为非终态", () => {
    expect(
      isTerminalCompletionContent("All three items are complete. Let me verify the backup directory issue is actually correct")
    ).toBe(false);
    expect(isTerminalCompletionContent("Let me check the current file state first")).toBe(false);
    expect(isTerminalCompletionContent("Now I'll review the remaining references")).toBe(false);
    expect(isTerminalCompletionContent("I need to confirm __DIR resolves correctly")).toBe(false);
  });

  it("中文延续意图（接下来/现在处理/我还要…）判为非终态", () => {
    expect(isTerminalCompletionContent("P1-1 基本完成。现在处理 P1-2（备份目录多退一级）。")).toBe(false);
    expect(isTerminalCompletionContent("P2-1 done，接下来我要先验证一下逻辑。")).toBe(false);
    expect(isTerminalCompletionContent("我马上要去处理剩余的问题。")).toBe(false);
  });

  it("明确的未完成项信号判为非终态", () => {
    expect(isTerminalCompletionContent("已完成大部分，把剩下的 bug 修复完即可")).toBe(false);
    expect(isTerminalCompletionContent("All three P1/P2 items are complete. Let me run a final syntax check")).toBe(false);
  });

  it("真正的最终收尾总结判为终态", () => {
    expect(isTerminalCompletionContent("Bug 已修复，测试全部通过。")).toBe(true);
    expect(isTerminalCompletionContent("## 任务完成\n功能已实现并验证")).toBe(true);
    expect(isTerminalCompletionContent("全部完成，已提交。")).toBe(true);
    expect(isTerminalCompletionContent("答案是 42")).toBe(true);
  });
});

describe("finalizeFinishedTurn 防误报（v1.0.313）", () => {
  it("阶段性小结（仍要继续动手）不渲染任务完成卡片，但统计行仍补", () => {
    // 复现用户反馈：模型口称完成却又紧跟 "Let me verify..." 继续动手，
    // 旧逻辑把它打成 isTurnFinal 并弹「任务完成」卡片（实为误报）。
    const base: ChatDisplayItem[] = [
      { type: "user", content: "修复全部 P1/P2 bug" },
      { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
      { type: "assistant", content: "All three items are complete. Let me verify the backup directory issue is actually correct" },
    ];
    const finalized = finalizeFinishedTurn(base, {
      total_input_tokens: 900,
      total_output_tokens: 400,
      total_cost_usd: 0.0001,
      tool_call_count: 1,
      iteration_count: 5,
    });
    const assistants = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    const last = assistants[assistants.length - 1];
    // 不判为收尾：不注入 <summary-start>、不打 isTurnFinal → 不渲染「任务完成」标题（按普通文本展示）
    expect(last.isTurnFinal).toBeUndefined();
    expect(last.content.trimStart().startsWith("<summary-start>")).toBe(false);
    // 统计行仍补（不影响可用性）与文件变更卡片仍保留
    const stats = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> =>
        i.type === "system" && i.content.startsWith("📊")
    );
    expect(stats).toHaveLength(1);
  });

  it("轮次结束时遗留的「参数生成中」预览卡标为 interrupted，不再显示运行中", () => {
    const base: ChatDisplayItem[] = [
      { type: "user", content: "写一个文件" },
      {
        type: "tool_call",
        call_id: "delta-0",
        tool_name: "edit_file",
        tool_args: '{"path":"a',
        status: "running",
        streamIndex: 0,
        streamingArgs: true,
      },
    ];
    const finalized = finalizeFinishedTurn(base, undefined);
    const card = finalized.find(
      (i): i is ToolCallDisplayItem => i.type === "tool_call"
    );
    expect(card?.status).toBe("interrupted");
    expect(card?.streamingArgs).toBeUndefined();
  });

  it("手动终止（interrupted=true）的轮次不渲染任务完成，统计行仍补", () => {
    const base: ChatDisplayItem[] = [
      { type: "user", content: "修复所有 bug" },
      { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
      { type: "assistant", content: "已实现其中一部分逻辑" },
    ];
    const finalized = finalizeFinishedTurn(
      base,
      { total_input_tokens: 500, total_output_tokens: 200, total_cost_usd: 0.0001, tool_call_count: 1, iteration_count: 3 },
      { interrupted: true }
    );
    const assistants = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    // 不被判为任务完成：不打 isTurnFinal、不注入 <summary-start>、不添加 task_summary 卡片
    expect(assistants[assistants.length - 1].isTurnFinal).toBeUndefined();
    expect(assistants[assistants.length - 1].content.trimStart().startsWith("<summary-start>")).toBe(false);
    expect(finalized.some((i) => i.type === "task_summary")).toBe(false);
    // 统计行仍补
    const stats = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "system" }> =>
        i.type === "system" && i.content.startsWith("📊")
    );
    expect(stats).toHaveLength(1);
  });

  it("正常收尾（interrupted=false/未传）仍判为任务完成", () => {
    const base: ChatDisplayItem[] = [
      { type: "user", content: "修复所有 bug" },
      { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
      { type: "assistant", content: "全部完成，测试通过。" },
    ];
    const finalized = finalizeFinishedTurn(base, {
      total_input_tokens: 500,
      total_output_tokens: 200,
      total_cost_usd: 0.0001,
      tool_call_count: 1,
      iteration_count: 3,
    });
    const assistants = finalized.filter(
      (i): i is Extract<ChatDisplayItem, { type: "assistant" }> => i.type === "assistant"
    );
    expect(assistants[assistants.length - 1].isTurnFinal).toBe(true);
    expect(finalized.some((i) => i.type === "task_summary")).toBe(true);
  });
});

describe("collapseCompletedProcesses", () => {
  // ── 开关关闭（默认）：任何情况下都整体平铺，原样返回同一引用 ──
  describe("enabled=false（默认关闭）", () => {
    it("含工具/总结/task_summary 的完整已完成轮次仍整体平铺", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "帮我修 bug" },
        { type: "assistant", content: "好的，我先看看。" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
        {
          type: "assistant",
          content: "<summary-start>\n## 任务完成\n已修复全部 bug。",
          isTurnFinal: true,
        },
        { type: "task_summary" },
      ];
      const out = collapseCompletedProcesses(items, false, false);
      expect(out).toBe(items);
      expect(out.some((i) => i.type === "process_collapse")).toBe(false);
    });

    it("无总结条目的纯问答轮次原样返回", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "你是谁" },
        { type: "assistant", content: "我是助手。" },
        { type: "user", content: "再问一句" },
        { type: "assistant", content: "我是另一个回答。" },
      ];
      expect(collapseCompletedProcesses(items, false, false)).toBe(items);
    });

    it("运行中传入也原样返回", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "修 bug" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "running" },
      ];
      expect(collapseCompletedProcesses(items, true, false)).toBe(items);
    });
  });

  // ── 开关开启：仅折叠已完成轮次的「总结之前」的过程项，总结尾部绝不进折叠区 ──
  describe("enabled=true", () => {
    it("标准已完成轮次：过程合并为 process_collapse，收尾总结与 task_summary 独立保留", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "帮我修 bug" },
        { type: "assistant", content: "好的，我先看看。" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
        {
          type: "assistant",
          content: "<summary-start>\n## 任务完成\n已修复全部 bug。",
          isTurnFinal: true,
        },
        { type: "task_summary" },
      ];
      const out = collapseCompletedProcesses(items, false, true);
      expect(out).toHaveLength(4);
      expect(out[0]).toMatchObject({ type: "user" });
      const pc = out[1] as Extract<ChatDisplayItem, { type: "process_collapse" }>;
      expect(pc.type).toBe("process_collapse");
      expect(pc.stepCount).toBe(2);
      expect(pc.children).toHaveLength(2);
      expect(pc.children[0]).toMatchObject({ type: "assistant", content: "好的，我先看看。" });
      expect(pc.children[1]).toMatchObject({ type: "tool_call", call_id: "c1" });
      // 总结与 task_summary 必须在折叠区之外
      expect(out[2]).toMatchObject({ type: "assistant", isTurnFinal: true });
      expect(out[3]).toMatchObject({ type: "task_summary" });
    });

    it("v1.0.345 回归：task_summary 之后的 📊 统计行不会把总结卷进折叠区", () => {
      // 旧实现以「最后一个过程项」切分，统计行在 task_summary 之后被判为过程，
      // 导致收尾总结 + task_summary 全部被折进容器。新实现以「第一个总结项」为界。
      const items: ChatDisplayItem[] = [
        { type: "user", content: "修 bug" },
        { type: "assistant", content: "好的" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
        {
          type: "assistant",
          content: "<summary-start>\n修复完成。",
          isTurnFinal: true,
        },
        { type: "task_summary" },
        { type: "system", content: "📊 本轮对话：输入100 / 输出200 tokens，1 次工具调用、3 轮迭代" },
      ];
      const out = collapseCompletedProcesses(items, false, true);
      // user + process_collapse + 收尾总结 + task_summary + 统计行
      expect(out).toHaveLength(5);
      const pc = out[1] as Extract<ChatDisplayItem, { type: "process_collapse" }>;
      expect(pc.type).toBe("process_collapse");
      expect(pc.stepCount).toBe(2);
      expect(pc.children.some((c) => c.type === "task_summary")).toBe(false);
      expect(out[2]).toMatchObject({ type: "assistant", isTurnFinal: true });
      expect(out[3]).toMatchObject({ type: "task_summary" });
      expect(out[4]).toMatchObject({ type: "system" });
    });

    it("agent 运行中最新一轮不折叠（过程实时可见）", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "修 bug" },
        { type: "assistant", content: "好的" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
        {
          type: "assistant",
          content: "<summary-start>\n完成。",
          isTurnFinal: true,
        },
        { type: "task_summary" },
      ];
      expect(collapseCompletedProcesses(items, true, true)).toEqual(items);
    });

    it("运行中：历史已完成轮次折叠，最新进行中轮次保持平铺", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "第一个任务" },
        { type: "tool_call", call_id: "c1", tool_name: "read_file", status: "success" },
        {
          type: "assistant",
          content: "<summary-start>\n第一个任务完成。",
          isTurnFinal: true,
        },
        { type: "task_summary" },
        { type: "user", content: "第二个任务" },
        { type: "tool_call", call_id: "c2", tool_name: "edit_file", status: "running" },
      ];
      const out = collapseCompletedProcesses(items, true, true);
      // 历史轮折叠：user0 + process_collapse + 总结 + task_summary；最新轮原样 2 项
      expect(out).toHaveLength(6);
      expect(out[1]).toMatchObject({ type: "process_collapse" });
      expect(out[2]).toMatchObject({ type: "assistant", isTurnFinal: true });
      expect(out[3]).toMatchObject({ type: "task_summary" });
      expect(out[4]).toMatchObject({ type: "user", content: "第二个任务" });
      expect(out[5]).toMatchObject({ type: "tool_call", call_id: "c2", status: "running" });
    });

    it("非运行态多个已完成轮次全部折叠", () => {
      const mkRound = (q: string, cid: string): ChatDisplayItem[] => [
        { type: "user", content: q },
        { type: "tool_call", call_id: cid, tool_name: "edit_file", status: "success" },
        { type: "assistant", content: `<summary-start>\n${q}完成。`, isTurnFinal: true },
        { type: "task_summary" },
      ];
      const items: ChatDisplayItem[] = [...mkRound("任务一", "c1"), ...mkRound("任务二", "c2")];
      const out = collapseCompletedProcesses(items, false, true);
      const collapses = out.filter((i) => i.type === "process_collapse");
      expect(collapses).toHaveLength(2);
      // 两条收尾总结与两张 task_summary 均独立可见
      expect(out.filter((i) => i.type === "assistant")).toHaveLength(2);
      expect(out.filter((i) => i.type === "task_summary")).toHaveLength(2);
    });

    it("标志竞态兜底：末条 assistant 无 isTurnFinal，但 task_summary 存在时仍保留在折叠区外", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "修 bug" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
        { type: "assistant", content: "修复完成。接下来可以运行测试验证。" },
        { type: "task_summary" },
      ];
      const out = collapseCompletedProcesses(items, false, true);
      expect(out).toHaveLength(4);
      const pc = out[1] as Extract<ChatDisplayItem, { type: "process_collapse" }>;
      expect(pc.stepCount).toBe(1);
      expect(pc.children[0]).toMatchObject({ type: "tool_call", call_id: "c1" });
      expect(out[2]).toMatchObject({ type: "assistant", content: "修复完成。接下来可以运行测试验证。" });
      expect(out[3]).toMatchObject({ type: "task_summary" });
    });

    it("仅内容含 <summary-start> 标志（无 isTurnFinal/task_summary）也折叠，标志消息保留在外", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "修 bug" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
        { type: "assistant", content: "<summary-start>\n完成。" },
      ];
      const out = collapseCompletedProcesses(items, false, true);
      expect(out).toHaveLength(3);
      expect(out[1]).toMatchObject({ type: "process_collapse" });
      expect(out[2]).toMatchObject({ type: "assistant" });
    });

    it("中断轮次（无任何完成标志、有工具调用）不折叠", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "修 bug" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "interrupted" },
        { type: "assistant", content: "已停止。" },
      ];
      expect(collapseCompletedProcesses(items, false, true)).toEqual(items);
    });

    it("无完成标志的纯问答轮次不折叠", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "你是谁" },
        { type: "assistant", content: "我是 SinoCode。" },
        { type: "user", content: "帮我修 bug" },
        { type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" },
        { type: "assistant", content: "好的，我先看看代码。" },
      ];
      expect(collapseCompletedProcesses(items, false, true)).toEqual(items);
    });

    it("总结紧贴用户消息（无中间过程项）时不产生空折叠容器", () => {
      const items: ChatDisplayItem[] = [
        { type: "user", content: "你好" },
        { type: "assistant", content: "<summary-start>\n你好，有什么可以帮你？", isTurnFinal: true },
        { type: "task_summary" },
      ];
      const out = collapseCompletedProcesses(items, false, true);
      expect(out.some((i) => i.type === "process_collapse")).toBe(false);
      expect(out).toEqual(items);
    });
  });
});

describe("getItemId", () => {
  it("process_collapse 的 key 由内容派生，不随位置漂移", () => {
    const items: ChatDisplayItem[] = [
      { type: "user", content: "修 bug" },
      {
        type: "process_collapse",
        children: [{ type: "tool_call", call_id: "c1", tool_name: "edit_file", status: "success" }],
        stepCount: 1,
      },
      { type: "task_summary" },
    ];
    const pc = items[1] as Extract<ChatDisplayItem, { type: "process_collapse" }>;
    const keyAt1 = getItemId(pc, 1);
    // 位置变化（插入/移除其它项）时 key 不变
    const keyAt3 = getItemId(pc, 3);
    expect(keyAt1).toBe(keyAt3);
    expect(keyAt1).toMatch(/^pc-.*x1$/);
    // 不同子项序列 → 不同 key
    const other: ChatDisplayItem = {
      type: "process_collapse",
      children: [{ type: "tool_call", call_id: "c2", tool_name: "read_file", status: "success" }],
      stepCount: 1,
    };
    expect(getItemId(other, 1)).not.toBe(keyAt1);
  });
});

// ============================================================================
// v1.0.382：虚拟化稳定身份 _id —— 根治滚动时「同内容无限反复出现 / 抖动」
// 旧实现按内容 hash 生成 key，重复内容（同一句"继续"、重复统计行/错误提示）
// key 碰撞，Virtuoso 把同一 key 挂到多个滚动位置；task_summary 模块计数器在
// 重放时漂移。新实现由转换层按最终下标确定性盖戳。
// ============================================================================
describe("stampStableIds / 虚拟化稳定身份", () => {
  it("displayItemsFromMessages：内容与时间戳完全相同的消息，key 仍然全部唯一", () => {
    // 用户连发多句"继续"——旧实现 key=u-<ts>-<hash> 全部相同 → 滚动时重复出现
    const messages: SessionMessage[] = Array.from({ length: 6 }, () => ({
      ...makeUserMsg("继续"),
    }));
    const items = displayItemsFromMessages(messages);
    expect(items.length).toBe(6);
    const keys = items.map((it, i) => getItemId(it, i));
    expect(new Set(keys).size).toBe(keys.length);
    expect(keys).toEqual(["m0", "m1", "m2", "m3", "m4", "m5"]);
  });

  it("rebuildDisplayItemsFromEvents：同一事件序列重放两次，_id 序列逐项一致（跨重载稳定）", () => {
    const events: AgentStreamEvent[] = [
      makeEvent({ type: "user", content: "任务A" }),
      makeEvent({ type: "tool_call_started", call_id: "c1", tool_name: "read_file", tool_args: "{}" }),
      makeEvent({ type: "tool_call_finished", call_id: "c1", tool_name: "read_file", success: true }),
      makeEvent({ type: "token", content: "<summary-start>\n## 任务完成\nA 已完成\n<summary-end>" }),
      makeEvent({ type: "inference_complete", content: "<summary-start>\n## 任务完成\nA 已完成\n<summary-end>" }),
      makeEvent({ type: "done" }),
    ];
    const first = rebuildDisplayItemsFromEvents(events);
    const second = rebuildDisplayItemsFromEvents(events);
    expect(first.length).toBe(second.length);
    expect(first.map((it) => it._id)).toEqual(second.map((it) => it._id));
    // 全列表唯一
    const ids = first.map((it) => it._id!);
    expect(new Set(ids).size).toBe(ids.length);
    expect(ids[0]).toBe("m0");
  });

  it("appendEvents 分批追加：旧项 _id 保留不动，新项按最终下标续号，全列表唯一", () => {
    const batch1 = appendEvents(
      [],
      null,
      new Map(),
      [makeEvent({ type: "user", content: "第一批" })]
    );
    const beforeKeys = batch1.items.map((it) => it._id!);
    expect(beforeKeys).toEqual(["m0"]);

    const batch2 = appendEvents(
      batch1.items,
      batch1.streaming,
      new Map(),
      [
        makeEvent({ type: "token", content: "收到，开始处理。" }),
        makeEvent({ type: "inference_complete", content: "收到，开始处理。" }),
      ]
    );
    const afterKeys = batch2.items.map((it, i) => getItemId(it, i));
    // 旧项身份不变
    expect(afterKeys[0]).toBe("m0");
    // 新项续号
    expect(afterKeys[1]).toBe("m1");
    // 全列表唯一
    expect(new Set(afterKeys).size).toBe(afterKeys.length);
  });

  it("stampStableIds 幂等：全部已盖戳时返回同一数组引用（不触发无谓重渲染）", () => {
    const items = stampStableIds([
      { type: "system", content: "a" },
      { type: "system", content: "b" },
    ]);
    expect(stampStableIds(items)).toBe(items);
  });

  it("stampStableIds：只为本批新增项续号，已盖戳项保持同一对象引用", () => {
    const old = stampStableIds([
      { type: "system", content: "a" },
      { type: "system", content: "b" },
    ]);
    const merged = stampStableIds([...old, { type: "error", content: "失败" }]);
    expect(merged[0]).toBe(old[0]);
    expect(merged[1]).toBe(old[1]);
    expect(merged[2]._id).toBe("m2");
  });

  it("未盖戳的裸 item（测试/外部构造）仍回退到旧的内容派生 key，流式气泡保持固定 key", () => {
    const streaming: ChatDisplayItem = { type: "assistant", content: "流式中…" };
    expect(getItemId(streaming, 9)).toBe("streaming-bubble");
    const sys: ChatDisplayItem = { type: "system", content: "x" };
    expect(getItemId(sys, 2)).toBe(`sys-${hashString("x")}`);
  });

  it("v1.0.403 回归：task_summary 卡片搬到末尾后保留旧 _id，填入其旧下标的新项不再撞键", () => {
    // 复现真实增量序列：上一轮结束时卡片盖着其旧下标 m2；新一轮首批事件把它
    // splice 到末尾，新 user 项填入腾空的下标 2。修复前两者同为 m2 →
    // Virtuoso 滚动时同一条消息无限重复、圆点定位失效。
    const out = stampStableIds([
      { type: "user", content: "上一轮", _id: "m0" },
      { type: "assistant", content: "完成", timestamp: "1", _id: "m1" },
      { type: "user", content: "新一轮任务" }, // 填入卡片腾空的下标 2
      { type: "task_summary", id: 0, _id: "m2" }, // 从下标 2 搬到末尾、保留旧戳的卡片
    ]);
    const ids = out.map((it) => it._id!);
    expect(new Set(ids).size).toBe(ids.length);
    expect(ids[2]).toBe("m2"); // 留在原位置语义的新项拿到干净下标键
    expect(ids[3]).toBe("m2#2"); // 搬家的旧卡撞号后顺延，且位置就在其新下标处
  });

  it("v1.0.403 回归：升级前已损坏的内存状态（旧项之间重复 _id）经一次盖戳即时自愈", () => {
    const out = stampStableIds([
      { type: "user", content: "任务", _id: "m423" },
      { type: "task_summary", id: 0, _id: "m423" },
    ]);
    expect(out[0]._id).toBe("m423");
    expect(out[1]._id).toBe("m423#2");
  });

  it("v1.0.403 回归（端到端）：多轮 appendEvents 后所有项 key 唯一，卡片始终在末尾", () => {
    // 第一轮：纯问答（无工具调用），done 直接补 task_summary
    const turn1 = appendEvents([], null, new Map(), [
      makeEvent({ type: "user", content: "第一轮问题" }),
      makeEvent({ type: "token", content: "第一轮回答" }),
      makeEvent({ type: "done" }),
    ]);
    let keys = turn1.items.map((it, i) => getItemId(it, i));
    expect(new Set(keys).size).toBe(keys.length);
    expect(turn1.items[turn1.items.length - 1].type).toBe("task_summary");

    // 第二轮首批事件：旧卡被搬到新 user 之后（修复前在此撞键）
    const turn2 = appendEvents(turn1.items, null, new Map(), [
      makeEvent({ type: "user", content: "第二轮问题" }),
      makeEvent({ type: "token", content: "第二轮回答" }),
      makeEvent({ type: "done" }),
    ]);
    keys = turn2.items.map((it, i) => getItemId(it, i));
    expect(new Set(keys).size).toBe(keys.length);
    expect(turn2.items[turn2.items.length - 1].type).toBe("task_summary");

    // 第三轮：确保连续多轮不累积任何撞号
    const turn3 = appendEvents(turn2.items, null, new Map(), [
      makeEvent({ type: "user", content: "第三轮问题" }),
      makeEvent({ type: "token", content: "第三轮回答" }),
      makeEvent({ type: "done" }),
    ]);
    keys = turn3.items.map((it, i) => getItemId(it, i));
    expect(new Set(keys).size).toBe(keys.length);
    expect(turn3.items[turn3.items.length - 1].type).toBe("task_summary");
  });
});

// ============================================================================
// v1.0.433 并行子代理运行期进度挂载
// ============================================================================

const makeSubEvent = (
  type: "subagent_progress" | "subagent_step",
  p: {
    name: string;
    completed?: number;
    total?: number;
    success?: boolean;
    detail?: string;
    action?: string;
  }
): AgentStreamEvent =>
  ({
    type,
    subagent_name: p.name,
    subagent_completed: p.completed,
    subagent_total: p.total,
    subagent_success: p.success,
    subagent_detail: p.detail,
    subagent_action: p.action,
  }) as AgentStreamEvent;

describe("v1.0.433 子代理进度挂载到运行中的 run_subagents_parallel 卡片", () => {
  it("step 记动作、progress 记完成，且不新增显示项", () => {
    const toolIdx = new Map<string, number>();
    const turn = appendEvents([], null, toolIdx, [
      makeEvent({ type: "user", content: "并行调研" }),
      makeEvent({ type: "tool_call_started", tool_name: "run_subagents_parallel", call_id: "c1" }),
    ]);
    const out = appendEvents(turn.items, null, toolIdx, [
      makeSubEvent("subagent_step", { name: "调研A", action: "read_file main.go", total: 3 }),
      makeSubEvent("subagent_progress", {
        name: "调研A",
        completed: 1,
        total: 3,
        success: true,
        detail: "完成 main.go",
      }),
      makeSubEvent("subagent_step", { name: "调研B", action: "grep TODO", total: 3 }),
    ]);

    // 不新增显示项：仍是 user + 一张工具卡片
    expect(out.items.length).toBe(2);
    const card: any = out.items[1];
    expect(card.type).toBe("tool_call");
    expect(card.status).toBe("running");
    const prog = card.subagentProgress;
    expect(prog).toBeTruthy();
    expect(prog.total).toBe(3);
    expect(prog.completed).toBe(1);
    // 只有 1 次 progress（A）；step 不进已完成列表
    expect(prog.entries.length).toBe(1);
    expect(prog.entries[0]).toMatchObject({ name: "调研A", success: true, detail: "完成 main.go" });
    expect(prog.action).toMatchObject({ name: "调研B", action: "grep TODO" });
  });

  it("子代理全部完成时即使 tool_call_finished 丢失，卡片也收口且清掉当前动作", () => {
    const toolIdx = new Map<string, number>();
    let turn = appendEvents([], null, toolIdx, [
      makeEvent({ type: "tool_call_started", tool_name: "run_subagents_parallel", call_id: "c1" }),
    ]);
    turn = appendEvents(turn.items, null, toolIdx, [
      makeSubEvent("subagent_step", { name: "explore-1", action: "read_file a.php", total: 3 }),
      makeSubEvent("subagent_progress", { name: "explore-1", completed: 1, total: 3, success: true }),
      makeSubEvent("subagent_progress", { name: "explore-2", completed: 2, total: 3, success: true }),
      makeSubEvent("subagent_progress", { name: "explore-3", completed: 3, total: 3, success: true }),
    ]);
    const card: any = turn.items[0];
    expect(card.status).toBe("success");
    expect(card.subagentProgress.completed).toBe(3);
    expect(card.subagentProgress.action).toBeUndefined();
  });

  it("重放路径：progress 齐全时卡片不会停在 running", () => {
    const items = rebuildDisplayItemsFromEvents([
      makeEvent({ type: "tool_call_started", tool_name: "run_subagents_parallel", call_id: "c1" }),
      makeSubEvent("subagent_progress", { name: "explore-1", completed: 1, total: 3, success: true }),
      makeSubEvent("subagent_progress", { name: "explore-2", completed: 2, total: 3, success: true }),
      makeSubEvent("subagent_progress", { name: "explore-3", completed: 3, total: 3, success: true }),
    ]);
    const card: any = items[0];
    expect(card.type).toBe("tool_call");
    expect(card.status).toBe("success");
    expect(card.subagentProgress.entries).toHaveLength(3);
  });

  it("progress 事件补齐 completed；超过 30 条时只保留最近 30 条", () => {
    const toolIdx = new Map<string, number>();
    const turn = appendEvents([], null, toolIdx, [
      makeEvent({ type: "tool_call_started", tool_name: "run_subagents_parallel", call_id: "c1" }),
    ]);
    const events: AgentStreamEvent[] = [];
    for (let i = 0; i < 40; i++) {
      events.push(
        makeSubEvent("subagent_progress", {
          name: "子代理" + i,
          completed: i + 1,
          total: 40,
          success: i % 2 === 0,
          detail: "第" + (i + 1) + "个完成",
        })
      );
    }
    const out = appendEvents(turn.items, null, toolIdx, events);
    const card: any = out.items[0];
    const prog = card.subagentProgress;
    expect(prog.completed).toBe(40);
    expect(prog.total).toBe(40);
    expect(prog.entries.length).toBe(30);
    // 保留最近的
    expect(prog.entries[prog.entries.length - 1].name).toBe("子代理39");
  });

  it("事件未携带子代理名时不做任何挂载（不误伤其它卡片）", () => {
    const toolIdx = new Map<string, number>();
    const turn = appendEvents([], null, toolIdx, [
      makeEvent({ type: "tool_call_started", tool_name: "read_file", call_id: "r1" }),
    ]);
    const out = appendEvents(turn.items, null, toolIdx, [
      makeSubEvent("subagent_progress", { name: "", total: 2 }),
    ]);
    const card: any = out.items[0];
    expect(card.subagentProgress).toBeUndefined();
  });

  // ══════════════════════════════════════════════════════════════════════
  // v1.0.436 端到端回归：完整复现用户报告的四个问题
  // ══════════════════════════════════════════════════════════════════════

  it("【问题一】子代理派出后逐步显示进展：3 个代理跑 400s 期间卡片始终 running 且有进度", () => {
    // 复现真实事件序列：派发 3 个 → 陆续完成 → 整批结束
    const toolIdx = new Map<string, number>();
    let turn = appendEvents([], null, toolIdx, [
      makeEvent({
        type: "tool_call_started",
        tool_name: "run_subagents_parallel",
        call_id: "sub-batch",
      }),
    ]);

    // 整批尚未结束：卡片必须仍是 running（不能被判为 interrupted）
    expect(turn.items[0].type).toBe("tool_call");
    expect((turn.items[0] as any).status).toBe("running");

    // 代理 1 完成
    turn = appendEvents(turn.items, null, toolIdx, [
      makeSubEvent("subagent_progress", {
        name: "explore-1", completed: 1, total: 3, success: true,
        detail: "后端路由已排查（5 次迭代）",
      }),
    ]);
    let card: any = turn.items[0];
    expect(card.status).toBe("running");
    expect(card.subagentProgress.completed).toBe(1);
    expect(card.subagentProgress.total).toBe(3);
    expect(card.subagentProgress.entries).toHaveLength(1);

    // 代理 2 失败（带原因）—— 用户最需要看到的就是这条
    turn = appendEvents(turn.items, null, toolIdx, [
      makeSubEvent("subagent_progress", {
        name: "explore-2", completed: 2, total: 3, success: false,
        detail: "失败：第 3 次推理超时（240s 无响应），已中断。疑似 provider 限流",
      }),
    ]);
    card = turn.items[0];
    expect(card.subagentProgress.completed).toBe(2);
    const failed = card.subagentProgress.entries.find((e: any) => e.name === "explore-2");
    expect(failed).toBeDefined();
    expect(failed.success).toBe(false);
    // 失败原因必须完整保留，供 UI 直接展示
    expect(failed.detail).toContain("推理超时");
    expect(failed.detail).toContain("限流");

    // 代理 3 完成 → 整批结束
    turn = appendEvents(turn.items, null, toolIdx, [
      makeSubEvent("subagent_progress", {
        name: "explore-3", completed: 3, total: 3, success: true, detail: "前端已排查",
      }),
      makeEvent({
        type: "tool_call_finished",
        tool_name: "run_subagents_parallel",
        call_id: "sub-batch",
        success: true,
        duration_ms: 400735,
      }),
    ]);
    card = turn.items[0];
    expect(card.status).toBe("success");
    expect(card.subagentProgress.entries).toHaveLength(3);

    // 【问题三】关键：工具结束后子代理明细**不得消失**（含失败原因），
    // 且耗时按真实 duration_ms 冻结
    expect(card.subagentProgress).toBeDefined();
    expect(card.subagentProgress.entries).toHaveLength(3);
    expect(card.durationMs).toBe(400735);
    const stillThere = card.subagentProgress.entries.find((e: any) => e.name === "explore-2");
    expect(stillThere?.success).toBe(false);
    expect(stillThere?.detail).toContain("推理超时");
  });

  it("【问题三】400s 的 run_subagents_parallel 不被 150s 阈值误判为已中断", () => {
    // 直接构造一张「已跑 400s、仍在运行」的卡片（后端 ToolCallFinished 实测 400735ms）
    const running400s: any = {
      type: "tool_call",
      call_id: "sub-1",
      tool_name: "run_subagents_parallel",
      status: "running",
      startedAt: Date.now() - 400_000,
    };
    // 模拟 ChatPanel 每 10s 一次的兜底扫描
    const afterScan = markStaleRunningTools([running400s], 150_000);
    expect(asToolCall(afterScan[0]).status).toBe("running");
    // 引用不变 → 不产生无谓重渲染
    expect(afterScan[0]).toBe(running400s);
  });

  it("【问题二】工具开始时间被记录，供秒表按秒递增（startedAt 存在）", () => {
    const toolIdx = new Map<string, number>();
    const before = Date.now();
    const turn = appendEvents([], null, toolIdx, [
      makeEvent({
        type: "tool_call_started",
        tool_name: "run_subagents_parallel",
        call_id: "sub-1",
      }),
    ]);
    const card: any = turn.items[0];
    expect(typeof card.startedAt).toBe("number");
    expect(card.startedAt).toBeGreaterThanOrEqual(before);
    expect(card.startedAt).toBeLessThanOrEqual(Date.now());
  });

  it("【问题四】思考事件（reasoning）不被丢弃，计入助手消息的推理区", () => {
    // 复现「模型把内容放 reasoning_content」的场景：thinking 事件流式到达
    const turn = appendEvents([], null, new Map<string, number>(), [
      makeEvent({ type: "thinking", content: "先读后端路由文件，再核对 schema" }),
    ]);
    expect(turn.streaming?.reasoning).toContain("先读后端路由文件");
    expect(turn.streaming?.content ?? "").toBe("");
  });

  it("【问题四】思考 + 正文并存时两者都保留", () => {
    const toolIdx = new Map<string, number>();
    let turn = appendEvents([], null, toolIdx, [
      makeEvent({ type: "thinking", content: "分析中…" }),
    ]);
    turn = appendEvents(turn.items, turn.streaming, toolIdx, [
      makeEvent({ type: "token", content: "最终结论：已修复 3 处。" }),
    ]);
    expect(turn.streaming?.reasoning).toContain("分析中");
    expect(turn.streaming?.content).toContain("已修复 3 处");
  });
});

describe("timed ask_user 跨进程投影合并", () => {
  const pending = {
    call_id: "timed-1",
    question: "继续吗？",
    options: ["是", "否"],
    kind: "select",
    timeout_secs: 30,
    state: "continued" as const,
  };

  it("已有 ask_user 卡片时清掉倒计时并标记 continued", () => {
    const items: ChatDisplayItem[] = [
      {
        type: "ask_user",
        call_id: "timed-1",
        question: "继续吗？",
        options: ["是", "否"],
        status: "running",
        kind: "select",
        deadlineMs: Date.now() + 30_000,
      },
    ];
    const merged = mergePendingQuestions(items, [pending]);
    expect(merged).toHaveLength(1);
    const card = merged[0];
    expect(card.type).toBe("ask_user");
    if (card.type === "ask_user") {
      expect(card.continued).toBe(true);
      expect(card.deadlineMs).toBeUndefined();
    }
  });

  it("历史卡片缺失时补一张可回答卡片", () => {
    const merged = mergePendingQuestions([{ type: "user", content: "继续" }], [pending]);
    expect(merged).toHaveLength(2);
    const card = merged[1];
    expect(card.type).toBe("ask_user");
    if (card.type === "ask_user") {
      expect(card.call_id).toBe("timed-1");
      expect(card.status).toBe("running");
      expect(card.continued).toBe(true);
    }
  });

  it("无待回答问题与空投影时原样返回", () => {
    const items: ChatDisplayItem[] = [{ type: "user", content: "hi" }];
    expect(mergePendingQuestions(items, undefined)).toBe(items);
    expect(mergePendingQuestions(items, [])).toBe(items);
  });
});

describe("toolIntentText：工具卡片的一句话目的", () => {
  const makeTool = (overrides: Partial<ToolCallDisplayItem>): ToolCallDisplayItem => ({
    type: "tool_call",
    call_id: "c1",
    tool_name: "read_file",
    status: "running",
    ...overrides,
  });

  it("从已解析参数对象读取 intent", () => {
    expect(toolIntentText(makeTool({ tool_args: { intent: "读取配置" } }))).toBe("读取配置");
  });

  it("参数是 JSON 字符串时也能读取", () => {
    expect(toolIntentText(makeTool({ tool_args: '{"file_path":"a.txt","intent":"读取配置"}' }))).toBe(
      "读取配置"
    );
  });

  it("合法参数没有 intent 字段时，不会从 content 文本里误抓", () => {
    const content = '文档里的 "intent": "示例" 不算目的';
    expect(
      toolIntentText(makeTool({ tool_args: JSON.stringify({ file_path: "a.md", content }) }))
    ).toBe("");
  });

  it("半截 JSON 里已写出的 intent 也能读出来（流式预览）", () => {
    expect(toolIntentText(makeTool({ tool_args: '{"intent":"查找入口", "path":"src' }))).toBe(
      "查找入口"
    );
  });

  it("intent 还没开始写时返回空串，不显示空行", () => {
    expect(toolIntentText(makeTool({ tool_args: '{"file_path":"a.txt"' }))).toBe("");
    expect(toolIntentText(makeTool({ tool_args: {} }))).toBe("");
  });

  it("非字符串 intent 不当作目的展示", () => {
    expect(toolIntentText(makeTool({ tool_args: { intent: ["查找", "入口"] } }))).toBe("");
  });

  it("多行/重复空白压成一行", () => {
    expect(toolIntentText(makeTool({ tool_args: { intent: " 跑测试，\n 看结果 " } }))).toBe(
      "跑测试， 看结果"
    );
  });
});
