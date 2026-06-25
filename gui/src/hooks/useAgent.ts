import { useState, useCallback, useRef, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, UnlistenFn } from "@tauri-apps/api/event";
import type { AgentStreamEvent as BaseAgentStreamEvent } from "../types";

// Agent event types matching backend AgentStreamEvent
export interface AgentEvent {
  event_type: string;
  session_id: string;
  data: any;
}

export interface AgentStreamEvent extends BaseAgentStreamEvent {
  type:
    | "user"
    | "token"
    | "thinking"
    | "tool_call_started"
    | "tool_call_finished"
    | "compaction"
    | "iteration_progress"
    | "state_changed"
    | "inference_complete"
    | "approval_required"
    | "plan_generated"
    | "plan_approved"
    | "plan_rejected"
    | "review_started"
    | "review_completed"
    | "simplify_started"
    | "simplify_completed"
    | "command_output"
    | "system"
    | "error"
    | "done";
}

export function useAgent() {
  const [isRunning, setIsRunning] = useState(false);
  const isRunningRef = useRef(false);
  const [events, setEvents] = useState<AgentStreamEvent[]>([]);
  const [tokenCount, setTokenCount] = useState(0);
  const [cost, setCost] = useState(0);
  const [contextUsage, setContextUsage] = useState(0);
  const [currentIteration, setCurrentIteration] = useState(0);
  const [maxIterations, setMaxIterations] = useState(50);
  const [modelName, setModelName] = useState<string>("");
  const unlistenRef = useRef<UnlistenFn | null>(null);
  const currentTokensRef = useRef<string>("");

  // Subscribe to agent events
  useEffect(() => {
    let mounted = true;

    const setupListener = async () => {
      const unlisten = await listen<AgentEvent>("agent-event", (event) => {
        if (!mounted) return;

        const agentEvent = event.payload;
        const streamEvent: AgentStreamEvent = {
          type: agentEvent.event_type as AgentStreamEvent["type"],
          session_id: agentEvent.session_id,
          content: agentEvent.data?.content || agentEvent.data?.text,
          tool_name: agentEvent.data?.tool_name,
          tool_args: agentEvent.data?.arguments || agentEvent.data?.tool_args,
          call_id: agentEvent.data?.call_id,
          success: agentEvent.data?.success,
          duration_ms: agentEvent.data?.duration_ms,
          stream_type: agentEvent.data?.stream_type,
          line: agentEvent.data?.line,
          messages_before: agentEvent.data?.messages_before,
          messages_after: agentEvent.data?.messages_after,
          current: agentEvent.data?.current,
          max: agentEvent.data?.max,
          input_tokens: agentEvent.data?.prompt_tokens ?? agentEvent.data?.input_tokens,
          output_tokens: agentEvent.data?.completion_tokens ?? agentEvent.data?.output_tokens,
          cost_usd: agentEvent.data?.cost_usd,
          context_usage_ratio: agentEvent.data?.context_usage_ratio,
          model_name: agentEvent.data?.model_name,
          diff_preview: agentEvent.data?.diff_preview,
          tools: agentEvent.data?.tools,
        };

        switch (agentEvent.event_type) {
          case "token":
            currentTokensRef.current += streamEvent.content || "";
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "thinking":
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "tool_call_started":
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "tool_call_finished":
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "compaction":
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "state_changed":
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "inference_complete":
            setEvents(prev => [...prev, streamEvent]);
            if (typeof streamEvent.input_tokens === "number") {
              setTokenCount(prev => prev + streamEvent.input_tokens!);
            }
            if (typeof streamEvent.output_tokens === "number") {
              setTokenCount(prev => prev + streamEvent.output_tokens!);
            }
            if (typeof streamEvent.cost_usd === "number") {
              setCost(prev => prev + streamEvent.cost_usd!);
            }
            if (typeof streamEvent.context_usage_ratio === "number") {
              setContextUsage(streamEvent.context_usage_ratio!);
            }
            if (streamEvent.model_name) {
              setModelName(streamEvent.model_name);
            }
            break;
          case "iteration_progress":
            setEvents(prev => [...prev, streamEvent]);
            if (typeof streamEvent.current === "number") {
              setCurrentIteration(streamEvent.current!);
            }
            if (typeof streamEvent.max === "number") {
              setMaxIterations(streamEvent.max!);
            }
            break;
          case "command_output":
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "approval_required":
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "plan_generated":
          case "plan_approved":
          case "plan_rejected":
          case "review_started":
          case "review_completed":
          case "simplify_started":
          case "simplify_completed":
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "error":
            isRunningRef.current = false;
            setIsRunning(false);
            // Flush accumulated tokens before error
            if (currentTokensRef.current) {
              const tokens = currentTokensRef.current;
              setEvents(prevEvents => [...prevEvents, { type: "token", content: tokens }]);
            }
            currentTokensRef.current = "";
            setEvents(prev => [...prev, streamEvent]);
            break;
          case "done":
            isRunningRef.current = false;
            setIsRunning(false);
            // Flush accumulated tokens
            if (currentTokensRef.current) {
              const tokens = currentTokensRef.current;
              setEvents(prevEvents => [...prevEvents, { type: "token", content: tokens }]);
            }
            currentTokensRef.current = "";
            break;
        }
      });

      if (mounted) {
        unlistenRef.current = unlisten;
      } else {
        unlisten();
      }
    };

    setupListener().catch((err) => {
      console.error("Failed to setup agent event listener:", err);
    });

    return () => {
      mounted = false;
      unlistenRef.current?.();
      unlistenRef.current = null;
    };
  }, []);

  const sendMessage = useCallback(async (
    message: string,
    model?: string,
    images?: { media_type: string; data: string }[]
  ) => {
    // 使用 ref 进行同步检查，防止快速双击发送
    if (isRunningRef.current) return;
    isRunningRef.current = true;

    setIsRunning(true);
    currentTokensRef.current = "";
    setTokenCount(0);
    setCost(0);
    setContextUsage(0);
    setCurrentIteration(0);
    setMaxIterations(50);
    setModelName("");

    try {
      await invoke<string>("send_message", {
        message,
        model: model || null,
        images: images || null,
      });
    } catch (e) {
      setEvents(prev => [...prev, { type: "error", content: String(e) }]);
      isRunningRef.current = false;
      setIsRunning(false);
    }
  }, []);

  const clearEvents = useCallback(() => {
    setEvents([]);
    currentTokensRef.current = "";
    setTokenCount(0);
    setCost(0);
    setContextUsage(0);
    setCurrentIteration(0);
    setMaxIterations(50);
    setModelName("");
    isRunningRef.current = false;
    setIsRunning(false);
  }, []);

  const stopInference = useCallback(async () => {
    try {
      await invoke("stop_inference");
    } catch (e) {
      console.error("停止推理失败:", e);
    }
  }, []);

  const submitApproval = useCallback(async (approved: boolean, reason?: string, approveAll?: boolean) => {
    try {
      await invoke("submit_approval", { approved, reason: reason || null, approveAll: approveAll || null });
    } catch (e) {
      console.error("提交审批失败:", e);
    }
  }, []);

  return {
    isRunning,
    events,
    tokenCount,
    cost,
    contextUsage,
    currentIteration,
    maxIterations,
    modelName,
    sendMessage,
    clearEvents,
    stopInference,
    submitApproval,
  };
}
