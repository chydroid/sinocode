import { useState, useRef, useEffect, memo, useCallback, useMemo } from "react";
import ReactMarkdown from "react-markdown";
import { Virtuoso } from "react-virtuoso";
import { Prism as SyntaxHighlighter } from "react-syntax-highlighter";
import { oneDark } from "react-syntax-highlighter/dist/esm/styles/prism";
import {
  FiSend,
  FiCpu,
  FiChevronDown,
  FiChevronRight,
  FiMessageSquare,
  FiX,
  FiPlus,
  FiImage,
  FiSquare,
} from "react-icons/fi";
import { type AgentApi, type AgentStreamEvent } from "../hooks/useAgent";
import { toast } from "./Toast";
import type { SessionDetail, SessionMessage } from "../types";
import { invoke } from "@tauri-apps/api/core";
import { accessibleClick } from "../utils/a11y";

interface ChatPanelProps {
  loadedSession?: SessionDetail | null;
  onSessionLoaded?: () => void;
  agent: AgentApi;
}

/// 粘贴的图像（Base64 编码）
type PastedImage = {
  /// MIME 类型，如 "image/png"
  media_type: string;
  /// Base64 编码数据（不含 data: 前缀）
  data: string;
  /// 用于预览的 data URL
  preview_url: string;
};

type ToolCallDisplayItem = {
  type: "tool_call";
  call_id: string;
  tool_name: string;
  tool_args?: Record<string, unknown>;
  status: "running" | "success" | "error";
};

type ChatDisplayItem =
  | { type: "user"; content: string }
  | { type: "assistant"; content: string }
  | ToolCallDisplayItem
  | { type: "approval"; tools: Array<{ tool_name: string; risk_level: string; args: string }> }
  | { type: "system"; content: string }
  | { type: "error"; content: string };

interface ChatSession {
  id: string;
  title: string;
  displayItems: ChatDisplayItem[];
  streamingAssistant: { content: string } | null;
  isLoading: boolean;
}

/// 为 ChatDisplayItem 生成稳定 ID（用于 React key 和 Virtuoso）
function getItemId(item: ChatDisplayItem, index: number): string {
  if (item.type === "tool_call") {
    return `tc-${item.call_id || index}`;
  }
  // 使用 index + type 作为后备，保证跨流式追加时的稳定性
  return `${item.type}-${index}`;
}

function displayItemsFromMessages(messages: SessionMessage[]): ChatDisplayItem[] {
  return messages.map((m) => {
    if (m.role === "user") return { type: "user", content: m.content };
    if (m.role === "assistant") return { type: "assistant", content: m.content };
    return { type: "system", content: m.content };
  });
}

function rebuildDisplayItemsFromEvents(events: AgentStreamEvent[]): ChatDisplayItem[] {
  const items: ChatDisplayItem[] = [];
  let currentAssistantMessage: { type: "assistant"; content: string } | null = null;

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
        items.push({
          type: "tool_call",
          call_id: event.call_id || "",
          tool_name: event.tool_name || "",
          tool_args: event.tool_args,
          status: "running",
        });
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
            return it.type === "tool_call" && (callId ? it.call_id === callId : it.tool_name === event.tool_name && it.status === "running");
          });
        if (lastToolCallIdx !== undefined) {
          const oldItem = items[lastToolCallIdx] as ToolCallDisplayItem;
          items[lastToolCallIdx] = { ...oldItem, status: event.success ? "success" : "error" };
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
      case "error":
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        items.push({ type: "error", content: event.content || "未知错误" });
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
        if (currentAssistantMessage) {
          items.push(currentAssistantMessage);
          currentAssistantMessage = null;
        }
        items.push({ type: "system", content: event.content || event.line || "" });
        break;
      default:
        break;
    }
  }

  if (currentAssistantMessage) {
    items.push(currentAssistantMessage);
  }

  return items;
}

/// 增量追加事件到 displayItems（避免全量 rebuild 的 O(n²)）
function appendEvents(
  items: ChatDisplayItem[],
  streaming: { content: string } | null,
  toolIdx: Map<string, number>,
  newEvents: AgentStreamEvent[]
): { items: ChatDisplayItem[]; streaming: { content: string } | null } {
  const newItems = items.slice();
  let currentStreaming = streaming ? { content: streaming.content } : null;

  const flushStreaming = () => {
    if (currentStreaming) {
      newItems.push({ type: "assistant", content: currentStreaming.content });
      currentStreaming = null;
    }
  };

  for (const event of newEvents) {
    switch (event.type) {
      case "user":
        flushStreaming();
        newItems.push({ type: "user", content: event.content || "" });
        break;
      case "token":
      case "thinking":
        if (!currentStreaming) currentStreaming = { content: "" };
        currentStreaming.content += event.content || "";
        break;
      case "tool_call_started": {
        flushStreaming();
        const callId = event.call_id || "";
        toolIdx.set(callId, newItems.length);
        newItems.push({
          type: "tool_call",
          call_id: callId,
          tool_name: event.tool_name || "",
          tool_args: event.tool_args,
          status: "running",
        });
        break;
      }
      case "tool_call_finished": {
        flushStreaming();
        const finishedCallId = event.call_id || "";
        const idx = toolIdx.get(finishedCallId);
        if (idx !== undefined && newItems[idx]?.type === "tool_call") {
          newItems[idx] = { ...newItems[idx], status: event.success ? "success" : "error" } as ToolCallDisplayItem;
        } else {
          for (let i = newItems.length - 1; i >= 0; i--) {
            const item = newItems[i];
            if (item.type === "tool_call" && item.tool_name === event.tool_name && item.status === "running") {
              newItems[i] = { ...item, status: event.success ? "success" : "error" };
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
      case "error":
        flushStreaming();
        newItems.push({ type: "error", content: event.content || "未知错误" });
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
        flushStreaming();
        newItems.push({ type: "system", content: event.content || event.line || "" });
        break;
    }
  }

  return { items: newItems, streaming: currentStreaming };
}

const MarkdownContent = memo(({ content }: { content: string }) => (
  <div className="prose prose-invert prose-sm max-w-none">
    <ReactMarkdown
      components={{
        code({ className, children, ...props }) {
          const match = /language-(\w+)/.exec(className || "");
          return match ? (
            <SyntaxHighlighter
              style={oneDark}
              language={match[1]}
              PreTag="div"
              {...props}
            >
              {String(children).replace(/\n$/, "")}
            </SyntaxHighlighter>
          ) : (
            <code className={className} {...props}>
              {children}
            </code>
          );
        },
      }}
    >
      {content}
    </ReactMarkdown>
  </div>
));

interface MessageItemProps {
  item: ChatDisplayItem;
  index: number;
  isStreaming: boolean;
  isExpanded: boolean;
  onToggleExpand: (id: string) => void;
  onApproval: (approved: boolean) => void;
  isRunning: boolean;
}

const MessageItem = memo(
  ({ item, index, isStreaming, isExpanded, onToggleExpand, onApproval, isRunning }: MessageItemProps) => {
    switch (item.type) {
      case "user":
        return (
          <div className="flex flex-col items-end">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-accent text-white">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      case "assistant":
        return (
          <div className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-surface-hover text-text">
              {isStreaming ? (
                <p className="whitespace-pre-wrap">{item.content}</p>
              ) : (
                <MarkdownContent content={item.content} />
              )}
            </div>
          </div>
        );
      case "tool_call": {
        const toggleId = item.call_id || String(index);
        return (
          <div className="flex flex-col items-start">
            <div className="my-1 border border-border rounded bg-surface-active/50">
              <div
                className="flex items-center gap-2 px-2 py-1.5 cursor-pointer text-xs"
                aria-expanded={isExpanded}
                {...accessibleClick(() => onToggleExpand(toggleId))}
              >
                {isExpanded ? <FiChevronDown className="w-3 h-3" /> : <FiChevronRight className="w-3 h-3" />}
                <FiCpu className="w-3 h-3 text-warning" />
                <span className="font-mono text-warning">{item.tool_name}</span>
                {item.status === "running" && <span className="text-warning animate-pulse">运行中...</span>}
                {item.status === "success" && <span className="text-success">完成</span>}
                {item.status === "error" && <span className="text-error">失败</span>}
              </div>
              {isExpanded && (
                <div className="px-3 pb-2 text-xs font-mono text-text-secondary border-t border-border">
                  <div className="mt-1">
                    <span className="text-text-tertiary">输入:</span>
                    <pre className="mt-0.5 whitespace-pre-wrap">
                      {typeof item.tool_args === "string"
                        ? item.tool_args
                        : JSON.stringify(item.tool_args, null, 2)}
                    </pre>
                  </div>
                </div>
              )}
            </div>
          </div>
        );
      }
      case "approval":
        return (
          <div className="flex flex-col items-start">
            <div className="my-2 border border-warning/30 rounded bg-warning/10 p-2">
              <div className="text-xs text-text-secondary mb-2">需要审批的操作：</div>
              {item.tools.map((tool, i) => (
                <div key={i} className="mb-1 text-xs">
                  <span className="font-mono text-warning">{tool.tool_name}</span>
                  <span className="text-text-tertiary ml-2">({tool.risk_level})</span>
                  <pre className="mt-0.5 whitespace-pre-wrap text-text-secondary">{tool.args}</pre>
                </div>
              ))}
              <div className="flex gap-2 mt-2">
                <button
                  onClick={() => onApproval(true)}
                  disabled={!isRunning}
                  title={!isRunning ? "Agent 未运行，无法审批" : undefined}
                  className="px-2 py-1 text-xs bg-success/20 text-success rounded hover:bg-success/30 disabled:opacity-50"
                >
                  批准
                </button>
                <button
                  onClick={() => onApproval(false)}
                  disabled={!isRunning}
                  title={!isRunning ? "Agent 未运行，无法拒绝" : undefined}
                  className="px-2 py-1 text-xs bg-error/20 text-error rounded hover:bg-error/30 disabled:opacity-50"
                >
                  拒绝
                </button>
              </div>
            </div>
          </div>
        );
      case "system":
        return (
          <div className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-1.5 text-xs bg-surface-active text-text-tertiary">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      case "error":
        return (
          <div className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-error/15 text-error border border-error/30">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      default:
        return null;
    }
  },
  (prevProps, nextProps) =>
    prevProps.item === nextProps.item &&
    prevProps.isStreaming === nextProps.isStreaming &&
    prevProps.isExpanded === nextProps.isExpanded &&
    prevProps.isRunning === nextProps.isRunning
);

export default function ChatPanel({ loadedSession, onSessionLoaded, agent }: ChatPanelProps) {
  const [sessions, setSessions] = useState<ChatSession[]>([
    {
      id: "default",
      title: "新对话",
      displayItems: [],
      streamingAssistant: null,
      isLoading: false,
    },
  ]);
  const [activeSessionId, setActiveSessionId] = useState("default");
  const [input, setInput] = useState("");
  const [slashSuggestions, setSlashSuggestions] = useState<{ name: string; desc: string; category: string }[]>([]);
  const [slashOpen, setSlashOpen] = useState(false);
  const [slashIndex, setSlashIndex] = useState(0);
  const [selectedModel, setSelectedModel] = useState("deepseek-chat");
  const [availableModels, setAvailableModels] = useState<string[]>([]);
  const [expandedTools, setExpandedTools] = useState<Set<string>>(new Set());
  const [pastedImages, setPastedImages] = useState<PastedImage[]>([]);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const runningSessionIdRef = useRef<string | null>(null);
  const processedEventCountRef = useRef(0);
  const toolCallIndexRef = useRef<Map<string, number>>(new Map());
  const isNearBottomRef = useRef(true);
  const slashCommandsRef = useRef<{ name: string; desc: string; category: string }[] | null>(null);
  const isMountedRef = useRef(true);
  const virtuosoRef = useRef<React.ComponentRef<typeof Virtuoso> | null>(null);

  const activeSession = sessions.find((s) => s.id === activeSessionId) || sessions[0] || {
    id: "empty",
    title: "新会话",
    displayItems: [],
    streamingAssistant: null,
    isLoading: false,
  };

  // 组件卸载时标记，防止异步回调 setState
  useEffect(() => {
    return () => { isMountedRef.current = false; };
  }, []);

  // 自动滚动由 Virtuoso 的 followOutput 管理，无需手动 scrollIntoView
  // isNearBottomRef 由 Virtuoso atBottomStateChange 回调更新

  // 虚拟化渲染项：流式输出时追加临时 assistant 项
  const renderItems = useMemo<ChatDisplayItem[]>(() => {
    return activeSession.streamingAssistant?.content
      ? [...activeSession.displayItems, { type: "assistant" as const, content: activeSession.streamingAssistant.content }]
      : activeSession.displayItems;
  }, [activeSession.displayItems, activeSession.streamingAssistant?.content]);

  const streamingIdx = activeSession.streamingAssistant?.content
    ? renderItems.length - 1
    : -1;

  // 挂载时加载可用模型列表与默认模型
  useEffect(() => {
    (async () => {
      try {
        const [models, cfg] = await Promise.all([
          invoke<string[]>("list_available_models"),
          invoke<{ default_model?: string }>("get_config"),
        ]);
        if (models.length > 0) {
          setAvailableModels(models);
        }
        if (cfg.default_model) {
          setSelectedModel(cfg.default_model);
        }
      } catch (e) {
        console.error("加载模型列表失败:", e);
      }
    })();
  }, []);

  // 将从历史恢复的会话加载到当前 ChatPanel
  useEffect(() => {
    if (!loadedSession) return;

    const loadSession = async (session: SessionDetail) => {
      const events = (session.events || []) as AgentStreamEvent[];
      let displayItems: ChatDisplayItem[];
      if (events.length > 0) {
        displayItems = rebuildDisplayItemsFromEvents(events);
      } else {
        displayItems = displayItemsFromMessages(session.messages || []);
      }

      setSessions((prev) => {
        const existing = prev.find((s) => s.id === session.id);
        if (existing) {
          return prev.map((s) =>
            s.id === session.id
              ? { ...s, displayItems, streamingAssistant: null, title: session.title || s.title }
              : s
          );
        }
        return [
          ...prev,
          {
            id: session.id,
            title: session.title || "恢复会话",
            displayItems,
            streamingAssistant: null,
            isLoading: false,
          },
        ];
      });
      setActiveSessionId(session.id);
      agent.clearEvents();
      processedEventCountRef.current = 0;
      runningSessionIdRef.current = null;
      toolCallIndexRef.current = new Map();

      // 通知后端恢复会话
      try {
        await invoke("resume_session", { sessionId: session.id });
      } catch (e) {
        console.error("恢复会话失败:", e);
        toast("error", `恢复会话失败: ${e}`);
      }
    };

    loadSession(loadedSession);
    onSessionLoaded?.();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loadedSession, onSessionLoaded]);

  // 将 useAgent 的事件流分发到当前正在运行的会话
  useEffect(() => {
    if (agent.events.length <= processedEventCountRef.current) return;

    const newEvents = agent.events.slice(processedEventCountRef.current);
    processedEventCountRef.current = agent.events.length;

    const targetSessionId = runningSessionIdRef.current || activeSessionId;
    if (!targetSessionId) return;

    setSessions((prev) =>
      prev.map((session) => {
        if (session.id !== targetSessionId) return session;
        const result = appendEvents(
          session.displayItems,
          session.streamingAssistant,
          toolCallIndexRef.current,
          newEvents
        );
        return {
          ...session,
          displayItems: result.items,
          streamingAssistant: result.streaming,
          isLoading: agent.isRunning,
        };
      })
    );

    // Agent 完成时清理 runningSessionIdRef
    if (!agent.isRunning) {
      runningSessionIdRef.current = null;
    }
  }, [agent.events, agent.isRunning, activeSessionId]);

  // 发送消息
  const handleSend = async () => {
    const trimmed = input.trim();
    if ((!trimmed && pastedImages.length === 0) || agent.isRunning) return;

    const imagesToSend = pastedImages.map(({ media_type, data }) => ({ media_type, data }));

    agent.clearEvents();
    runningSessionIdRef.current = activeSessionId;
    processedEventCountRef.current = 0;
    toolCallIndexRef.current = new Map();

    setInput("");
    setPastedImages([]);
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
    }

    setSessions((prev) =>
      prev.map((s) => (s.id === activeSessionId ? { ...s, isLoading: true, streamingAssistant: null } : s))
    );

    try {
      await agent.sendMessage(trimmed, selectedModel, imagesToSend);
    } catch (err) {
      console.error("发送消息失败:", err);
      toast("error", `发送消息失败: ${err}`);
      setSessions((prev) =>
        prev.map((s) => (s.id === activeSessionId ? { ...s, isLoading: false } : s))
      );
      runningSessionIdRef.current = null;
    }
    // 注意：不在 finally 中清理 runningSessionIdRef，
    // 因为 sendMessage 在后端开始流式输出后就 resolve，Agent 仍在运行。
    // runningSessionIdRef 在 done/error 事件处理中通过 agent.isRunning=false 间接清理。
  };

  // 键盘事件处理
  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.nativeEvent.isComposing) return;
    // 斜杠补全导航
    if (slashOpen && slashSuggestions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setSlashIndex((prev) => (prev + 1) % slashSuggestions.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setSlashIndex((prev) => (prev - 1 + slashSuggestions.length) % slashSuggestions.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.ctrlKey && !e.metaKey)) {
        e.preventDefault();
        const selected = slashSuggestions[slashIndex];
        if (selected) {
          setInput(`/${selected.name} `);
          setSlashOpen(false);
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setSlashOpen(false);
        return;
      }
    }
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      handleSend();
    }
  };

  // 粘贴事件处理：检测剪贴板中的图像并添加到预览列表
  const handlePaste = (e: React.ClipboardEvent) => {
    const items = e.clipboardData?.items;
    if (!items) return;

    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      if (item.type.startsWith("image/")) {
        const file = item.getAsFile();
        if (!file) continue;

        // 同步读取文件为 Base64
        const reader = new FileReader();
        reader.onload = () => {
          if (!isMountedRef.current) return;
          const dataUrl = reader.result as string;
          // dataUrl 格式: "data:image/png;base64,xxxx"
          const match = dataUrl.match(/^data:(image\/[\w+]+);base64,(.+)$/);
          if (match) {
            const media_type = match[1];
            const data = match[2];
            setPastedImages((prev) => [
              ...prev,
              { media_type, data, preview_url: dataUrl },
            ]);
          }
        };
        reader.onerror = () => {
          console.error("读取剪贴板图片失败");
        };
        reader.readAsDataURL(file);
      }
    }
  };

  // 移除已粘贴的图像
  const handleRemoveImage = (index: number) => {
    setPastedImages((prev) => prev.filter((_, i) => i !== index));
  };

  // 输入框自动调整高度
  const handleInputChange = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    const value = e.target.value;
    setInput(value);
    const textarea = e.target;
    textarea.style.height = "auto";
    textarea.style.height = Math.min(textarea.scrollHeight, 150) + "px";

    // 斜杠命令补全
    if (value.startsWith("/")) {
      const query = value.slice(1).split(/\s/)[0].toLowerCase();
      const applyFilter = (cmds: { name: string; desc: string; category: string }[]) => {
        const filtered = cmds.filter((c) => c.name.toLowerCase().includes(query));
        setSlashSuggestions(filtered);
        setSlashOpen(filtered.length > 0);
        setSlashIndex(0);
      };
      if (slashCommandsRef.current === null) {
        invoke<{ name: string; description: string; category: string }[]>("slash_commands_list")
          .then((cmds) => {
            slashCommandsRef.current = cmds.map((c) => ({ name: c.name, desc: c.description, category: c.category }));
            applyFilter(slashCommandsRef.current);
          })
          .catch(() => {
            slashCommandsRef.current = [];
            setSlashOpen(false);
          });
      } else {
        applyFilter(slashCommandsRef.current);
      }
    } else {
      setSlashOpen(false);
    }
  };

  // 切换工具调用展开/折叠
  const toggleToolExpand = useCallback((id: string) => {
    setExpandedTools((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  // 新建会话
  const handleNewSession = async () => {
    if (agent.isRunning) {
      toast("error", "Agent 运行中，请等待完成或停止后再新建会话");
      return;
    }
    let backendId: string;
    try {
      backendId = await invoke<string>("new_session");
    } catch (e) {
      toast("error", `创建新会话失败: ${e}`);
      return;
    }
    const newSession: ChatSession = {
      id: backendId,
      title: "新对话",
      displayItems: [],
      streamingAssistant: null,
      isLoading: false,
    };
    setSessions((prev) => [...prev, newSession]);
    setActiveSessionId(newSession.id);
    agent.clearEvents();
    processedEventCountRef.current = 0;
    runningSessionIdRef.current = null;
    toolCallIndexRef.current = new Map();
  };

  // 关闭会话
  const handleCloseSession = (sessionId: string) => {
    if (sessions.length <= 1) return;
    if (runningSessionIdRef.current === sessionId) {
      toast("error", "Agent 运行中，无法关闭此会话");
      return;
    }
    const remaining = sessions.filter((s) => s.id !== sessionId);
    setSessions(remaining);
    if (activeSessionId === sessionId && remaining.length > 0) {
      setActiveSessionId(remaining[0].id);
    }
  };

  // 提交审批
  const handleApproval = useCallback(async (approved: boolean) => {
    try {
      await agent.submitApproval(approved);
    } catch (e) {
      console.error("提交审批失败:", e);
      toast("error", `提交审批失败: ${e}`);
    }
  }, [agent]);

  return (
    <div className="flex flex-col h-full">
      {/* 标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <span className="text-xs font-semibold text-text-secondary uppercase tracking-wider">
          AI 助手
        </span>
        <select
          value={selectedModel}
          onChange={(e) => setSelectedModel(e.target.value)}
          className="bg-surface-active text-xs text-text-secondary border border-border rounded px-2 py-1 outline-none focus:border-accent"
        >
          {availableModels.length > 0
            ? availableModels.map((m) => (
                <option key={m} value={m}>
                  {m}
                </option>
              ))
            : (
              <>
                <option value="deepseek-chat">DeepSeek Chat</option>
                <option value="deepseek-reasoner">DeepSeek Reasoner</option>
              </>
            )}
        </select>
      </div>

      {/* 会话标签栏 */}
      <div className="flex items-center border-b border-border overflow-x-auto">
        {sessions.map((session) => (
          <div
            key={session.id}
            className={`flex items-center gap-2 px-3 py-2 text-sm cursor-pointer border-r border-border whitespace-nowrap ${
              session.id === activeSessionId
                ? "bg-bg-primary text-text-primary"
                : "text-text-secondary hover:bg-bg-hover"
            }`}
            aria-selected={session.id === activeSessionId}
            {...accessibleClick(() => {
              setActiveSessionId(session.id);
              if (!agent.isRunning) {
                agent.clearEvents();
                processedEventCountRef.current = 0;
                runningSessionIdRef.current = null;
                toolCallIndexRef.current = new Map();
              }
            })}
          >
            <span>{session.title}</span>
            {sessions.length > 1 && (
              <button
                onClick={(e) => {
                  e.stopPropagation();
                  handleCloseSession(session.id);
                }}
                className="text-text-tertiary hover:text-text-primary"
              >
                <FiX className="w-3 h-3" />
              </button>
            )}
          </div>
        ))}
        <button
          onClick={handleNewSession}
          className="px-3 py-2 text-text-tertiary hover:text-text-primary"
          title="新建会话"
        >
          <FiPlus className="w-4 h-4" />
        </button>
      </div>

      {/* 消息列表（Virtuoso 虚拟化，支持长对话性能） */}
      <div className="flex-1">
        {activeSession.displayItems.length === 0 && !activeSession.streamingAssistant?.content ? (
          <div className="flex items-center justify-center h-full text-text-tertiary text-sm">
            <div className="text-center">
              <FiMessageSquare className="w-8 h-8 mx-auto mb-2 text-text-tertiary" />
              <p>向 AI 助手提问</p>
              <p className="text-xs mt-1 text-text-tertiary">Ctrl+Enter 发送消息</p>
            </div>
          </div>
        ) : (
          <Virtuoso
            ref={virtuosoRef}
            className="h-full"
            followOutput={(isAtBottom) => {
              isNearBottomRef.current = isAtBottom;
              return isAtBottom ? "smooth" : false;
            }}
            atBottomStateChange={(atBottom) => {
              isNearBottomRef.current = atBottom;
            }}
            data={renderItems}
            computeItemKey={(index, item) => getItemId(item as ChatDisplayItem, index)}
            itemContent={(index, item) => {
              const typedItem = item as ChatDisplayItem;
              return (
                <div className="px-3 py-1.5">
                  <MessageItem
                    item={typedItem}
                    index={index}
                    isStreaming={index === streamingIdx}
                    isExpanded={expandedTools.has(
                      typedItem.type === "tool_call" ? (typedItem.call_id || String(index)) : ""
                    )}
                    onToggleExpand={toggleToolExpand}
                    onApproval={handleApproval}
                    isRunning={agent.isRunning}
                  />
                </div>
              );
            }}
            components={{
              Footer: () => activeSession.isLoading && !activeSession.streamingAssistant?.content ? (
                <div className="px-3 py-2 flex items-start" role="status" aria-live="polite" aria-label="Agent 正在思考">
                  <div className="bg-surface-hover rounded-lg px-3 py-2 text-sm text-text-secondary flex items-center gap-2">
                    <span className="w-4 h-4 border-2 border-text-tertiary/30 border-t-text-secondary rounded-full animate-spin" />
                    <span>思考中...</span>
                  </div>
                </div>
              ) : null,
            }}
          />
        )}
      </div>

      {/* 输入区域 */}
      <div className="border-t border-border p-2">
        {/* 粘贴图像预览 */}
        {pastedImages.length > 0 && (
          <div className="flex flex-wrap gap-2 mb-2 p-2 bg-surface-active/50 rounded">
            {pastedImages.map((img, index) => (
              <div key={index} className="relative group">
                <img
                  src={img.preview_url}
                  alt={`粘贴图像 ${index + 1}`}
                  className="w-20 h-20 object-cover rounded border border-border"
                />
                <button
                  onClick={() => handleRemoveImage(index)}
                  className="absolute -top-1 -right-1 w-5 h-5 flex items-center justify-center bg-error text-white rounded-full opacity-0 group-hover:opacity-100 transition-opacity"
                  title="移除图像"
                  aria-label={`移除图像 ${index + 1}`}
                >
                  <FiX className="w-3 h-3" />
                </button>
              </div>
            ))}
          </div>
        )}
        <div className="flex items-end gap-2">
          <div className="relative flex-1">
            {slashOpen && slashSuggestions.length > 0 && (
              <div className="absolute bottom-full left-0 right-0 mb-1 max-h-48 overflow-auto bg-surface border border-border rounded shadow-lg z-50">
                {slashSuggestions.map((s, i) => (
                  <div
                    key={s.name}
                    className={`flex items-center gap-2 px-3 py-1.5 cursor-pointer text-xs ${
                      i === slashIndex ? "bg-accent text-white" : "text-text hover:bg-surface-hover"
                    }`}
                    onMouseEnter={() => setSlashIndex(i)}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      setInput(`/${s.name} `);
                      setSlashOpen(false);
                    }}
                  >
                    <span className="font-mono">/{s.name}</span>
                    <span
                      className={`px-1 rounded text-[10px] ${
                        s.category === "prompt"
                          ? i === slashIndex ? "bg-white/20" : "bg-info/20 text-info"
                          : s.category === "workflow"
                          ? i === slashIndex ? "bg-white/20" : "bg-success/20 text-success"
                          : s.category === "mode"
                          ? i === slashIndex ? "bg-white/20" : "bg-warning/20 text-warning"
                          : i === slashIndex ? "bg-white/20" : "bg-surface-hover text-text-secondary"
                      }`}
                    >
                      {s.category === "prompt"
                        ? "提示"
                        : s.category === "workflow"
                        ? "工作流"
                        : s.category === "mode"
                        ? "模式"
                        : "实用"}
                    </span>
                    <span className="text-text-tertiary truncate">{s.desc}</span>
                  </div>
                ))}
              </div>
            )}
            <textarea
              ref={textareaRef}
              value={input}
              onChange={handleInputChange}
              onKeyDown={handleKeyDown}
              onPaste={handlePaste}
              placeholder="输入消息... (Ctrl+Enter 发送，粘贴图像以附加)"
              rows={1}
              className="input w-full resize-none"
            />
          </div>
          {agent.isRunning ? (
            <button
              onClick={() => agent.stopInference()}
              className="btn-danger p-2"
              title="停止生成"
              aria-label="停止生成"
            >
              <FiSquare className="w-4 h-4" />
            </button>
          ) : (
            <button
              onClick={handleSend}
              disabled={!input.trim() && pastedImages.length === 0}
              className="btn-primary p-2"
              title={!input.trim() && pastedImages.length === 0 ? "请输入消息内容" : "发送消息 (Ctrl+Enter)"}
              aria-label={!input.trim() && pastedImages.length === 0 ? "请输入消息内容" : "发送消息"}
            >
              <FiSend className="w-4 h-4" />
            </button>
          )}
        </div>
        {pastedImages.length > 0 && (
          <div className="flex items-center gap-1 mt-1 text-xs text-text-tertiary">
            <FiImage className="w-3 h-3" />
            <span>{pastedImages.length} 张图像已附加</span>
          </div>
        )}
      </div>
    </div>
  );
}
