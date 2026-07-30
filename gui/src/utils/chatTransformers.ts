// ChatPanel 显示项转换工具（从 ChatPanel.tsx 抽取的纯函数）
//
// 这些函数原本内联在 ChatPanel.tsx 中，为便于单元测试而抽取到此模块。
// 行为与原实现完全一致，仅文件位置变更。

import type { AgentStreamEvent } from "../hooks/useAgent";
import type { SessionMessage } from "../types";

export type ToolCallDisplayItem = {
  type: "tool_call";
  call_id: string;
  tool_name: string;
  tool_args?: Record<string, unknown>;
  status: "running" | "success" | "error";
};

export type ChatDisplayItem =
  | { type: "user"; content: string }
  | { type: "assistant"; content: string }
  | ToolCallDisplayItem
  | {
      type: "approval";
      tools: Array<{ tool_name: string; risk_level: string; args: string }>;
    }
  | {
      type: "permission";
      tools: Array<{ tool_name: string; reason: string; args: string }>;
    }
  | { type: "system"; content: string }
  | { type: "error"; content: string }
  | { type: "warning"; content: string };

/// 为 ChatDisplayItem 生成稳定 ID（用于 React key 和 Virtuoso）
export function getItemId(item: ChatDisplayItem, index: number): string {
  if (item.type === "tool_call") {
    return `tc-${item.call_id || index}`;
  }
  // 使用 index + type 作为后备，保证跨流式追加时的稳定性
  return `${item.type}-${index}`;
}

export function displayItemsFromMessages(
  messages: SessionMessage[]
): ChatDisplayItem[] {
  return messages
    .filter((m) => m.content.trim().length > 0)
    .map((m) => {
      if (m.role === "user") return { type: "user", content: m.content };
      if (m.role === "assistant") return { type: "assistant", content: m.content };
      return { type: "system", content: m.content };
    });
}

export function rebuildDisplayItemsFromEvents(
  events: AgentStreamEvent[]
): ChatDisplayItem[] {
  const items: ChatDisplayItem[] = [];
  let currentAssistantMessage: { type: "assistant"; content: string } | null =
    null;

  for (const event of events) {
    switch (event.type) {
      case "user":
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        items.push({ type: "user", content: event.content || "" });
        break;
      case "token":
      case "thinking":
        if (!currentAssistantMessage) {
          currentAssistantMessage = { type: "assistant", content: "" };
        }
        currentAssistantMessage.content += event.content || "";
        break;
      case "tool_call_started": {
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        const toolName = event.tool_name || "";
        const hasRunningSameTool = items.some(
          (it) => it.type === "tool_call" && it.tool_name === toolName && it.status === "running"
        );
        if (!hasRunningSameTool) {
          items.push({
            type: "tool_call",
            call_id: event.call_id || "",
            tool_name: toolName,
            tool_args: event.tool_args,
            status: "running",
          });
        }
        break;
      }
      case "tool_call_finished": {
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        const callId = event.call_id || "";
        const lastToolCallIdx = [...items.keys()]
          .reverse()
          .find((i) => {
            const it = items[i];
            return (
              it.type === "tool_call" &&
              (callId
                ? it.call_id === callId
                : it.tool_name === event.tool_name && it.status === "running")
            );
          });
        if (lastToolCallIdx !== undefined) {
          const oldItem = items[lastToolCallIdx] as ToolCallDisplayItem;
          items[lastToolCallIdx] = {
            ...oldItem,
            status: event.success ? "success" : "error",
          };
        }
        break;
      }
      case "approval_required":
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        items.push({ type: "approval", tools: event.tools || [] });
        break;
      case "permission_required":
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        items.push({
          type: "permission",
          tools: (event.tools as unknown as Array<{ tool_name: string; reason: string; args: string }>) || [],
        });
        break;
      case "error":
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        items.push({ type: "error", content: event.content || "未知错误" });
        break;
      case "warning":
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        items.push({ type: "warning", content: event.content || "" });
        break;
      case "system":
      case "command_output":
      case "compaction":
      case "iteration_progress":
      case "state_changed":
      case "inference_complete":
      case "plan_generated":
      case "plan_approved":
      case "plan_rejected":
      case "review_started":
      case "review_completed":
      case "simplify_started":
      case "simplify_completed":
      case "session_stats":
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        items.push({ type: "system", content: event.content || event.line || "" });
        break;
      case "inference_start":
        // 推理开始事件：仅用于状态指示，不产生显示项
        break;
      default:
        break;
    }
  }

  if (currentAssistantMessage) {
    items.push(currentAssistantMessage);
  }

  return items.filter((item) => {
    if (item.type === "user" || item.type === "assistant" || item.type === "system" || item.type === "error" || item.type === "warning") {
      return item.content.trim().length >= 2;
    }
    return true;
  });
}

/// 增量追加事件到 displayItems（避免全量 rebuild 的 O(n²)）
export function appendEvents(
  items: ChatDisplayItem[],
  streaming: { content: string } | null,
  toolIdx: Map<string, number>,
  newEvents: AgentStreamEvent[]
): { items: ChatDisplayItem[]; streaming: { content: string } | null } {
  const newItems = items.slice();
  let currentStreaming = streaming ? { content: streaming.content } : null;

  const flushStreaming = () => {
    if (currentStreaming && currentStreaming.content.trim().length >= 2) {
      newItems.push({ type: "assistant", content: currentStreaming.content });
      currentStreaming = null;
    } else if (currentStreaming) {
      currentStreaming = null;
    }
  };

  for (const event of newEvents) {
    switch (event.type) {
      case "user":
        flushStreaming();
        if ((event.content || "").trim().length >= 2) {
          newItems.push({ type: "user", content: event.content || "" });
        }
        break;
      case "token":
      case "thinking":
        if (!currentStreaming) currentStreaming = { content: "" };
        currentStreaming.content += event.content || "";
        break;
      case "tool_call_started": {
        flushStreaming();
        const toolName = event.tool_name || "";
        const hasRunningSameTool = newItems.some(
          (it) => it.type === "tool_call" && it.tool_name === toolName && it.status === "running"
        );
        if (!hasRunningSameTool) {
          const callId = event.call_id || "";
          toolIdx.set(callId, newItems.length);
          newItems.push({
            type: "tool_call",
            call_id: callId,
            tool_name: toolName,
            tool_args: event.tool_args,
            status: "running",
          });
        }
        break;
      }
      case "tool_call_finished": {
        flushStreaming();
        const finishedCallId = event.call_id || "";
        const idx = toolIdx.get(finishedCallId);
        if (idx !== undefined && newItems[idx]?.type === "tool_call") {
          newItems[idx] = {
            ...newItems[idx],
            status: event.success ? "success" : "error",
          } as ToolCallDisplayItem;
        } else {
          for (let i = newItems.length - 1; i >= 0; i--) {
            const item = newItems[i];
            if (
              item.type === "tool_call" &&
              item.tool_name === event.tool_name &&
              item.status === "running"
            ) {
              newItems[i] = {
                ...item,
                status: event.success ? "success" : "error",
              };
              break;
            }
          }
        }
        break;
      }
      case "approval_required":
        flushStreaming();
        newItems.push({ type: "approval", tools: event.tools || [] });
        break;
      case "permission_required": {
        flushStreaming();
        const permTools = (event.tools as unknown as Array<{ tool_name: string; reason: string; args: string }>) || [];
        newItems.push({ type: "permission", tools: permTools });
        break;
      }
      case "error":
        flushStreaming();
        const errorContent = event.content || "未知错误";
        if (errorContent.trim().length >= 2) {
          newItems.push({ type: "error", content: errorContent });
        }
        break;
      case "warning":
        flushStreaming();
        const warningContent = event.content || "";
        if (warningContent.trim().length >= 2) {
          newItems.push({ type: "warning", content: warningContent });
        }
        break;
      case "done":
        flushStreaming();
        break;
      case "system":
      case "command_output":
      case "compaction":
      case "iteration_progress":
      case "state_changed":
      case "inference_complete":
      case "plan_generated":
      case "plan_approved":
      case "plan_rejected":
      case "review_started":
      case "review_completed":
      case "simplify_started":
      case "simplify_completed":
      case "session_stats":
        flushStreaming();
        const systemContent = event.content || event.line || "";
        if (systemContent.trim().length >= 2) {
          newItems.push({ type: "system", content: systemContent });
        }
        break;
    }
  }

  return { items: newItems, streaming: currentStreaming };
}
