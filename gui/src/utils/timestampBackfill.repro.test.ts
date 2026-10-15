// 决定性复现测试：用真实会话数据复刻后端 get_session，验证恢复会话时时间是否稳定（不回落到"重开时刻"）。
// 仅用于调查，不作为永久回归测试（数据来源于开发者本机会话文件）。

import { readFileSync, existsSync } from "fs";
import { join } from "path";
import { rebuildDisplayItemsFromEvents, backfillOriginalTimestamps } from "./chatTransformers";
import type { ChatDisplayItem } from "./chatTransformers";

const SESSION_PATH = join(
  (process.env.USERPROFILE as string) || "",
  ".sinocode",
  "sessions",
  "session_202609101918149160000.json"
);

interface StoredMessage {
  role: string;
  content: string;
  timestamp_secs?: number;
}

interface StoredEvent {
  User?: { content: string; images?: unknown[] };
  InferenceStart?: Record<string, unknown>;
  Thinking?: { content: string };
  IterationProgress?: { current: number; max: number };
  ToolCallStarted?: { call_id?: string; tool_name?: string; arguments?: unknown };
  ToolCallFinished?: {
    call_id?: string;
    tool_name?: string;
    success?: boolean;
    duration_ms?: number;
    error_message?: string | null;
  };
  InferenceComplete?: { content?: string; model_name?: string };
  Warning?: { content: string } | string;
  SessionStats?: Record<string, unknown>;
  TaskSteps?: Record<string, unknown>;
  Done?: { output?: { kind?: string; text?: string } };
  [k: string]: unknown;
}

/** 复刻后端 map_session_messages（timestamp_secs → RFC3339） */
function mapMessages(data: {
  created_at: string;
  messages: StoredMessage[];
}): Array<{ role: string; content: string; timestamp: string }> {
  const base = Date.parse(data.created_at) / 1000;
  let parsedBase = 0;
  const baseDate = new Date(data.created_at);
  if (!isNaN(baseDate.getTime())) parsedBase = Math.floor(baseDate.getTime() / 1000);
  return data.messages.map((m, idx) => {
    const ts = m.timestamp_secs
      ? m.timestamp_secs
      : (parsedBase || base) + idx * 5;
    return {
      role: m.role,
      content: typeof m.content === "string" ? m.content : "",
      timestamp: new Date(ts * 1000).toISOString(),
    };
  });
}

/** 复刻后端 get_session 的事件→前端格式映射 + maxRounds 裁剪 */
function mapEvents(data: { events?: StoredEvent[] }, maxRounds?: number): any[] {
  let evs = data.events || [];
  if (maxRounds) {
    const userPos: number[] = [];
    evs.forEach((e, i) => {
      if (e.User) userPos.push(i);
    });
    if (userPos.length > maxRounds) {
      evs = evs.slice(userPos[userPos.length - maxRounds]);
    }
  }
  return evs.map((e) => {
    if (e.User !== undefined)
      return { type: "user", content: e.User.content, images: e.User.images, created_at: (e.User as any).created_at };
    if (e.InferenceStart !== undefined) return { type: "inference_start", model_name: (e.InferenceStart as any).model_name, iteration: (e.InferenceStart as any).iteration };
    if (e.Thinking !== undefined) return { type: "thinking", content: e.Thinking.content };
    if (e.IterationProgress !== undefined)
      return { type: "iteration_progress", content: `迭代 ${e.IterationProgress.current}/${e.IterationProgress.max}` };
    if (e.ToolCallStarted !== undefined)
      return { type: "tool_call_started", call_id: e.ToolCallStarted.call_id, tool_name: e.ToolCallStarted.tool_name, arguments: e.ToolCallStarted.arguments, tool_args: e.ToolCallStarted.arguments };
    if (e.ToolCallFinished !== undefined)
      return { type: "tool_call_finished", call_id: e.ToolCallFinished.call_id, tool_name: e.ToolCallFinished.tool_name, success: e.ToolCallFinished.success, duration_ms: e.ToolCallFinished.duration_ms, error_message: e.ToolCallFinished.error_message };
    if (e.InferenceComplete !== undefined)
      return { type: "inference_complete", content: e.InferenceComplete.content, model_name: e.InferenceComplete.model_name, created_at: (e.InferenceComplete as any).created_at };
    if (e.Warning !== undefined)
      return { type: "warning", content: typeof e.Warning === "string" ? e.Warning : (e.Warning as any).content };
    if (e.SessionStats !== undefined) return { type: "session_stats", content: "stats" };
    if (e.TaskSteps !== undefined) return { type: "task_steps", steps: [], current: 0 };
    if (e.Done !== undefined) return { type: "done", content: e.Done.output?.text || "" };
    return { type: "unknown" };
  });
}

describe("真实会话恢复时间稳定性（决定性复现）", () => {
  const beforeMs = Date.now();

  const raw = existsSync(SESSION_PATH) ? readFileSync(SESSION_PATH, "utf-8") : "";
  it.skipIf(!raw)("maxRounds=10 重开会话时 user/assistant 时间不为'重开时刻'", () => {
    const data = JSON.parse(raw);
    const messages = mapMessages(data as any);
    const events = mapEvents(data as any, 10);
    const items = rebuildDisplayItemsFromEvents(events as any);
    const backfilled = backfillOriginalTimestamps(items, messages as any, data.created_at);

    // 诊断统计
    const msgUsers = messages.filter((m) => m.role === "user").length;
    const msgAssts = messages.filter((m) => m.role === "assistant").length;
    const dispUsers = items.filter((it) => it.type === "user").length;
    const dispAssts = items.filter((it) => it.type === "assistant").length;
    const totalDisp = dispUsers + dispAssts;
    // 原始（回填前）时间是否就来自 new Date()/事件重建
    const asstHasReasoning = items.filter(
      (it) => it.type === "assistant" && (it as any).reasoning
    ).length;
    // 回填后仍留在"重开窗口"的条目类型分布
    const nowMs = Date.now();
    const reopenCandidates = backfilled.filter(
      (it) =>
        (it.type === "user" || it.type === "assistant") &&
        !isNaN(new Date((it as any).timestamp).getTime()) &&
        new Date((it as any).timestamp).getTime() >= beforeMs &&
        new Date((it as any).timestamp).getTime() <= nowMs
    );
    const reopenByType: Record<string, number> = {};
    for (const it of reopenCandidates) {
      reopenByType[it.type] = (reopenByType[it.type] || 0) + 1;
    }
    // eslint-disable-next-line no-console
    console.log("DIAG 消息数 user/assistant =", msgUsers + "/" + msgAssts,
      "| 展示 user/assistant =", dispUsers + "/" + dispAssts,
      "| 展示含reasoning的assistant =", asstHasReasoning,
      "| total(重开候选)", reopenCandidates.length,
      "| 分布", JSON.stringify(reopenByType));

    // 断言1：所有 user/assistant 条目都有时间戳（未落到 undefined）
    const missing = backfilled.filter(
      (it) =>
        (it.type === "user" || it.type === "assistant") && !(it as any).timestamp
    );
    expect(missing.length).toBe(0);

    // 断言2：没有任何 user/assistant 条目时间是"重开时刻"（落在本次运行时间窗口内）
    const reopenInWindow = backfilled.filter((it) => {
      if (it.type !== "user" && it.type !== "assistant") return false;
      const ts = (it as any).timestamp;
      const d = new Date(ts).getTime();
      return !isNaN(d) && d >= beforeMs && d <= nowMs;
    });
    const sample = backfilled
      .filter((it) => it.type === "user" || it.type === "assistant")
      .slice(0, 3)
      .map((it) => ({ type: it.type, ts: (it as any).timestamp }));

    expect(reopenInWindow.length).toBe(0);
    expect(sample.length).toBeGreaterThan(0);
  });
});