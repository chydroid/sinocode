import { describe, it, expect } from "vitest";
import {
  type ChatDisplayItem,
  appendEvents,
  rebuildDisplayItemsFromEvents,
} from "./chatTransformers";
import type { AgentStreamEvent } from "../hooks/useAgent";

const ev = (partial: Partial<AgentStreamEvent> & { type: string }): AgentStreamEvent =>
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
  }) as AgentStreamEvent;

const SUMMARY = `<summary-start>
## 任务完成

本轮修复了以下问题：

**P0-1（最严重越权）** ✅ 已确认修复
- \`ExerciseExamController::over()\` 增加归属校验

\`\`\`php
<?php
echo "code";
\`\`\`

### 验证
- 全部通过 \`php -l\`
</summary-end>`;

function buildEvents(): AgentStreamEvent[] {
  return [
    ev({ type: "user", content: "请修复 P0-1 越权问题" }),
    ev({ type: "tool_call_started", tool_name: "read_file", call_id: "c1" }),
    ev({ type: "tool_call_finished", tool_name: "read_file", call_id: "c1", success: true }),
    ev({ type: "token", content: "## 任务完成\n\n本轮修复了以下问题：\n\n**P0-1" }),
    ev({ type: "inference_complete", content: SUMMARY }),
    ev({ type: "session_stats", total_input_tokens: 100, total_output_tokens: 50, total_cost_usd: 0.01, tool_call_count: 1, iteration_count: 1 }),
    ev({ type: "done" }),
  ];
}

// ── 模拟 useAgent.events 数组截断（MAX_EVENTS=2000）与 ChatPanel 绝对位置切片 ──
// 复刻修复后的三方协作：eventsTotalRef(总数镜像) + droppedEventCount(截断量) +
// processedEventCountRef(已处理绝对位置)。真实时序：flush 与 effect 交替进行，
// 每批事件到达后 ChatPanel 在下一次 render 立即处理（processed 追上 total）。
function simulateTruncation(
  batchSizes: number[],
  maxEvents: number,
  fixApplied: boolean,
  effectRunsEveryBatch = true
): { delivered: number[]; total: number } {
  let total = 0; // eventsTotalRef 镜像
  let dropped = 0; // droppedEventCount（修复前恒为 0；修复后 = 总数 - 上限）
  let array: number[] = []; // events 数组（存放绝对位置编号）
  let processed = 0; // processedEventCountRef
  const delivered: number[] = [];
  for (const size of batchSizes) {
    // ── useAgent.flush() 内部 ──
    total += size;
    if (fixApplied) {
      dropped = Math.max(0, total - maxEvents); // 修复：updater 外部用 ref 镜像计算
    }
    // setEvents(prev => ...)：数组截断始终发生（slice 保留最近 maxEvents 条）
    for (let i = 0; i < size; i++) array.push(total - size + 1 + i);
    if (array.length > maxEvents) array = array.slice(-maxEvents);
    // ── ChatPanel effect 处理（每批后一次）──
    if (effectRunsEveryBatch) {
      const absoluteLength = array.length + dropped;
      if (absoluteLength > processed) {
        const sliceStart = Math.max(0, processed - dropped);
        delivered.push(...array.slice(sliceStart));
        processed = absoluteLength;
      }
    }
  }
  // 若未逐批处理，则最后统一处理一次（模拟 effect 被批量延迟）
  if (!effectRunsEveryBatch) {
    const absoluteLength = array.length + dropped;
    if (absoluteLength > processed) {
      const sliceStart = Math.max(0, processed - dropped);
      delivered.push(...array.slice(sliceStart));
      processed = absoluteLength;
    }
  }
  return { delivered, total };
}

// 额外复刻 useAgent.flush 三种 droppedEventCount 更新模式，供多批次长任务回归：
// - absolute（正确）：setDroppedEventCount(max(0, total - maxEvents))
// - zero（R-v1.0.308 前）：永不更新 → 后续事件丢失/冻结
// - incremental（三角数回归）：setDroppedEventCount(d => d + max(0, total-max))
//   把累计截断量逐批重复累加，dropped 按 1+2+3+… 爆炸 → ChatPanel 逐帧全量
//   重复 append 最近 maxEvents 条事件（v1.0.405「满屏小圆点」根因）。
function simulateDroppedModes(batches: number[], maxEvents: number, mode: "absolute" | "zero" | "incremental") {
  let total = 0;
  let dropped = 0;
  let array: number[] = [];
  let processed = 0;
  const delivered: number[] = [];
  for (const size of batches) {
    total += size;
    const dNow = Math.max(0, total - maxEvents);
    if (mode === "absolute") dropped = dNow;
    else if (mode === "incremental") dropped = dropped + dNow;
    // mode === "zero"：dropped 恒为 0
    for (let i = 0; i < size; i++) array.push(total - size + 1 + i);
    if (array.length > maxEvents) array = array.slice(-maxEvents);
    const absoluteLength = array.length + dropped;
    if (absoluteLength > processed) {
      const sliceStart = Math.max(0, processed - dropped);
      delivered.push(...array.slice(sliceStart));
      processed = absoluteLength;
    }
  }
  return { delivered, total, dropped, arrayLen: array.length };
}

describe("events 数组截断计数（useAgent flush + ChatPanel slice 协作）", () => {
  it("修复后：截断后所有后续事件仍被完整处理，无任何丢失", () => {
    // 模拟长任务：分批到达，多次跨越 2000 上限
    const batches = [
      1500, // 累计 1500（未截断）
      800, // 累计 2300 → 截断 300
      1200, // 累计 3500 → 截断 1500
      500, // 累计 4000 → 截断 2000
      100, // 累计 4100 → 截断 2100
    ];
    const { delivered, total } = simulateTruncation(batches, 2000, true);
    expect(delivered).toEqual(Array.from({ length: total }, (_, i) => i + 1));
    expect(delivered.length).toBe(total);
  });

  it("回归复现：修复前（dropped 恒为 0）截断后事件部分丢失+永久冻结", () => {
    const batches = [1500, 800, 1200, 500, 100];
    const { delivered, total } = simulateTruncation(batches, 2000, false);
    // 第一次截断时（累计 2300）：数组保留 [301..2300]，但 droppedEventCount 仍为 0，
    // sliceStart = processed(1500) - 0 = 1500 → 数组 index1500 = 绝对位置 1801，
    // 于是只交付 [1801..2300]，中间的 1501-1800（300 条）被跳过丢失；
    // 第二次截断后 absoluteLength(=2000) 恒 ≤ processed(2000) → 后续事件永久冻结。
    expect(delivered).toEqual([
      ...Array.from({ length: 1500 }, (_, i) => i + 1),
      ...Array.from({ length: 500 }, (_, i) => 1801 + i),
    ]);
    expect(delivered.length).toBeLessThan(total);
  });

  it("单批超过上限：修复后 effect 逐批处理时旧事件已处理，新事件不丢失", () => {
    // 真实时序下事件分批到达、effect 逐批处理，单批 5000 仅发生在模拟极端场景；
    // 此处验证即使极端场景，已处理部分之外的后续事件仍被正确切片交付。
    const { delivered, total } = simulateTruncation([5000], 2000, true, false);
    // effect 在整批到达后才运行：数组只保留最近 2000 条（3001..5000），全部交付
    expect(delivered).toEqual(Array.from({ length: 2000 }, (_, i) => 3001 + i));
    expect(total).toBe(5000);
  });

  it("未超过上限时零截断、零丢失", () => {
    const { delivered, total } = simulateTruncation([500, 700, 300], 2000, true);
    expect(delivered).toEqual(Array.from({ length: total }, (_, i) => i + 1));
  });

  it("长任务多批次（6600 事件）：绝对值模式交付零重复，增量模式三角数爆炸", () => {
    // 复刻 v1.0.405 事故：rAF 每帧一批（约 6 条），总 6600 条
    const batches = Array.from({ length: 1100 }, () => 6);
    const fixed = simulateDroppedModes(batches, 2000, "absolute");
    const buggy = simulateDroppedModes(batches, 2000, "incremental");
    // 修复：dropped = 6600-2000，恰交付 6600 条、严格 1..6600 无重复
    expect(fixed.dropped).toBe(4600);
    expect(fixed.delivered).toEqual(Array.from({ length: 6600 }, (_, i) => i + 1));
    // 旧增量式：dropped 爆炸到 176 万，切片起点恒为 0，最近 2000 条被
    // 逐帧重复交付（百万级重复事件 → 数万重复气泡/工具卡 = 满屏小圆点）
    expect(buggy.dropped).toBeGreaterThan(1_000_000);
    expect(buggy.delivered.length).toBeGreaterThan(1_000_000);
    expect(buggy.delivered.length).toBeGreaterThan(buggy.total);
  });
});

describe("realtime vs replay comparison", () => {
  it("标准流程：实时分批 appendEvents 与全量 rebuild 结果一致", () => {
    const all = buildEvents();

    // ── 实时路径：模拟 rAF 分批（token 一批，inference_complete+stats+done 一批）──
    let items: ChatDisplayItem[] = [];
    let streaming: { content: string; reasoning: string; likelySummary?: boolean } | null = null;
    const toolIdx = new Map<string, number>();
    for (const batch of [all.slice(0, 3), all.slice(3, 4), all.slice(4, 7)]) {
      const r = appendEvents(items, streaming, toolIdx, batch);
      items = r.items;
      streaming = r.streaming;
    }

    // ── 重放路径 ──
    const replay = rebuildDisplayItemsFromEvents(all);

    const realtimeLast = [...items].reverse().find((i) => i.type === "assistant");
    const replayLast = [...replay].reverse().find((i) => i.type === "assistant");

    expect(realtimeLast?.content).toBe(replayLast?.content);
    expect((realtimeLast as any)?.isTurnFinal).toBe((replayLast as any)?.isTurnFinal);
  });

  it("同批次实时处理与重放一致（inference_complete 与 done 同批）", () => {
    const all = buildEvents();
    let items: ChatDisplayItem[] = [];
    let streaming = null;
    const toolIdx = new Map<string, number>();
    const r = appendEvents(items, streaming, toolIdx, all);
    items = r.items;
    const replay = rebuildDisplayItemsFromEvents(all);
    const realtimeLast = [...items].reverse().find((i) => i.type === "assistant");
    const replayLast = [...replay].reverse().find((i) => i.type === "assistant");
    expect(realtimeLast?.content).toBe(replayLast?.content);
    expect((realtimeLast as any)?.isTurnFinal).toBe((replayLast as any)?.isTurnFinal);
  });
});
