import { useState, useRef, useEffect } from "react";
import ReactMarkdown from "react-markdown";
// @ts-expect-error react-syntax-highlighter 没有类型声明
import { Prism as SyntaxHighlighter } from "react-syntax-highlighter";
// @ts-expect-error react-syntax-highlighter 没有类型声明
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
  tool_args: any;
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
  events: AgentStreamEvent[];
  isLoading: boolean;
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
        const lastToolCall = [...items]
          .reverse()
          .find((i): i is ToolCallDisplayItem =>
            i.type === "tool_call" && (callId ? i.call_id === callId : i.tool_name === event.tool_name && i.status === "running")
          );
        if (lastToolCall) {
          lastToolCall.status = event.success ? "success" : "error";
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
    }
  }

  if (currentAssistantMessage) {
    items.push(currentAssistantMessage);
  }

  return items;
}

export default function ChatPanel({ loadedSession, onSessionLoaded, agent }: ChatPanelProps) {
  const [sessions, setSessions] = useState<ChatSession[]>([
    {
      id: "default",
      title: "新对话",
      displayItems: [],
      events: [],
      isLoading: false,
    },
  ]);
  const [activeSessionId, setActiveSessionId] = useState("default");
  const [input, setInput] = useState("");
  const [selectedModel, setSelectedModel] = useState("deepseek-chat");
  const [expandedTools, setExpandedTools] = useState<Set<string>>(new Set());
  const [pastedImages, setPastedImages] = useState<PastedImage[]>([]);
  const messagesEndRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const runningSessionIdRef = useRef<string | null>(null);
  const processedEventCountRef = useRef(0);

  const activeSession = sessions.find((s) => s.id === activeSessionId) || sessions[0] || {
    id: "empty",
    title: "新会话",
    events: [],
    displayItems: [],
    isLoading: false,
  };

  // 自动滚动到底部
  useEffect(() => {
    messagesEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [activeSession.displayItems]);

  // 将从历史恢复的会话加载到当前 ChatPanel
  useEffect(() => {
    if (!loadedSession) return;

    const loadSession = (session: SessionDetail) => {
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
              ? { ...s, displayItems, events, title: session.title || s.title }
              : s
          );
        }
        return [
          ...prev,
          {
            id: session.id,
            title: session.title || "恢复会话",
            displayItems,
            events,
            isLoading: false,
          },
        ];
      });
      setActiveSessionId(session.id);
      agent.clearEvents();
      processedEventCountRef.current = 0;
      runningSessionIdRef.current = null;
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
        const updatedEvents = [...session.events, ...newEvents];
        return {
          ...session,
          events: updatedEvents,
          displayItems: rebuildDisplayItemsFromEvents(updatedEvents),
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

    setInput("");
    setPastedImages([]);
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
    }

    setSessions((prev) =>
      prev.map((s) => (s.id === activeSessionId ? { ...s, isLoading: true } : s))
    );

    try {
      await agent.sendMessage(trimmed, selectedModel, imagesToSend);
    } catch (err) {
      console.error("发送消息失败:", err);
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
    setInput(e.target.value);
    const textarea = e.target;
    textarea.style.height = "auto";
    textarea.style.height = Math.min(textarea.scrollHeight, 150) + "px";
  };

  // 切换工具调用展开/折叠
  const toggleToolExpand = (id: string) => {
    setExpandedTools((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  // 新建会话
  const handleNewSession = () => {
    if (agent.isRunning) {
      toast("error", "Agent 运行中，请等待完成或停止后再新建会话");
      return;
    }
    const newSession: ChatSession = {
      id: Date.now().toString(),
      title: "新对话",
      displayItems: [],
      events: [],
      isLoading: false,
    };
    setSessions((prev) => [...prev, newSession]);
    setActiveSessionId(newSession.id);
    agent.clearEvents();
    processedEventCountRef.current = 0;
    runningSessionIdRef.current = null;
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
  const handleApproval = async (approved: boolean) => {
    try {
      await agent.submitApproval(approved);
    } catch (e) {
      console.error("提交审批失败:", e);
    }
  };

  // 渲染工具调用
  const renderToolCall = (toolCall: ToolCallDisplayItem, index: number) => {
    const isExpanded = expandedTools.has(toolCall.call_id || String(index));
    return (
      <div
        key={`${toolCall.call_id}-${index}`}
        className="my-1 border border-border rounded bg-surface-active/50"
      >
        <div
          className="flex items-center gap-2 px-2 py-1.5 cursor-pointer text-xs"
          onClick={() => toggleToolExpand(toolCall.call_id || String(index))}
        >
          {isExpanded ? (
            <FiChevronDown className="w-3 h-3" />
          ) : (
            <FiChevronRight className="w-3 h-3" />
          )}
          <FiCpu className="w-3 h-3 text-warning" />
          <span className="font-mono text-warning">{toolCall.tool_name}</span>
          {toolCall.status === "running" && (
            <span className="text-warning animate-pulse">运行中...</span>
          )}
          {toolCall.status === "success" && (
            <span className="text-success">完成</span>
          )}
          {toolCall.status === "error" && (
            <span className="text-error">失败</span>
          )}
        </div>
        {isExpanded && (
          <div className="px-3 pb-2 text-xs font-mono text-text-secondary border-t border-border">
            <div className="mt-1">
              <span className="text-text-tertiary">输入:</span>
              <pre className="mt-0.5 whitespace-pre-wrap">
                {typeof toolCall.tool_args === "string"
                  ? toolCall.tool_args
                  : JSON.stringify(toolCall.tool_args, null, 2)}
              </pre>
            </div>
          </div>
        )}
      </div>
    );
  };

  // 渲染审批项
  const renderApproval = (
    approval: { type: "approval"; tools: Array<{ tool_name: string; risk_level: string; args: string }> },
    index: number
  ) => {
    return (
      <div
        key={`approval-${index}`}
        className="my-2 border border-warning/30 rounded bg-warning/10 p-2"
      >
        <div className="text-xs text-text-secondary mb-2">需要审批的操作：</div>
        {approval.tools.map((tool, i) => (
          <div key={i} className="mb-1 text-xs">
            <span className="font-mono text-warning">{tool.tool_name}</span>
            <span className="text-text-tertiary ml-2">({tool.risk_level})</span>
            <pre className="mt-0.5 whitespace-pre-wrap text-text-secondary">
              {tool.args}
            </pre>
          </div>
        ))}
        <div className="flex gap-2 mt-2">
          <button
            onClick={() => handleApproval(true)}
            disabled={!agent.isRunning}
            className="px-2 py-1 text-xs bg-success/20 text-success rounded hover:bg-success/30 disabled:opacity-50"
          >
            批准
          </button>
          <button
            onClick={() => handleApproval(false)}
            disabled={!agent.isRunning}
            className="px-2 py-1 text-xs bg-error/20 text-error rounded hover:bg-error/30 disabled:opacity-50"
          >
            拒绝
          </button>
        </div>
      </div>
    );
  };

  // 渲染单条展示项
  const renderDisplayItem = (item: ChatDisplayItem, index: number) => {
    switch (item.type) {
      case "user":
        return (
          <div key={`user-${index}`} className="flex flex-col items-end">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-accent text-white">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      case "assistant":
        return (
          <div key={`assistant-${index}`} className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-surface-hover text-text">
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
                  {item.content}
                </ReactMarkdown>
              </div>
            </div>
          </div>
        );
      case "tool_call":
        return (
          <div key={`tool-${index}`} className="flex flex-col items-start">
            {renderToolCall(item, index)}
          </div>
        );
      case "approval":
        return (
          <div key={`approval-${index}`} className="flex flex-col items-start">
            {renderApproval(item, index)}
          </div>
        );
      case "system":
        return (
          <div key={`system-${index}`} className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-1.5 text-xs bg-surface-active text-text-tertiary">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      case "error":
        return (
          <div key={`error-${index}`} className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-error/15 text-error border border-error/30">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      default:
        return null;
    }
  };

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
          <option value="deepseek-chat">DeepSeek Chat</option>
          <option value="deepseek-reasoner">DeepSeek Reasoner</option>
          <option value="gpt-4o">GPT-4o</option>
          <option value="claude-3.5-sonnet">Claude 3.5 Sonnet</option>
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
            onClick={() => {
              setActiveSessionId(session.id);
              if (!agent.isRunning) {
                agent.clearEvents();
                processedEventCountRef.current = 0;
                runningSessionIdRef.current = null;
              }
            }}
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

      {/* 消息列表 */}
      <div className="flex-1 overflow-auto px-3 py-2 space-y-3">
        {activeSession.displayItems.length === 0 && (
          <div className="flex items-center justify-center h-full text-text-tertiary text-sm">
            <div className="text-center">
              <FiMessageSquare className="w-8 h-8 mx-auto mb-2 text-text-tertiary" />
              <p>向 AI 助手提问</p>
              <p className="text-xs mt-1 text-text-tertiary">Ctrl+Enter 发送消息</p>
            </div>
          </div>
        )}

        {activeSession.displayItems.map((item, index) => renderDisplayItem(item, index))}

        {/* 加载指示器 */}
        {activeSession.isLoading && (
          <div className="flex items-start">
            <div className="bg-surface-hover rounded-lg px-3 py-2 text-sm text-text-secondary">
              <span className="animate-pulse">思考中...</span>
            </div>
          </div>
        )}

        <div ref={messagesEndRef} />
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
                >
                  <FiX className="w-3 h-3" />
                </button>
              </div>
            ))}
          </div>
        )}
        <div className="flex items-end gap-2">
          <textarea
            ref={textareaRef}
            value={input}
            onChange={handleInputChange}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            placeholder="输入消息... (Ctrl+Enter 发送，粘贴图像以附加)"
            rows={1}
            className="input flex-1 resize-none"
          />
          {agent.isRunning ? (
            <button
              onClick={() => agent.stopInference()}
              className="btn-danger p-2"
              title="停止生成"
            >
              <FiSquare className="w-4 h-4" />
            </button>
          ) : (
            <button
              onClick={handleSend}
              disabled={!input.trim() && pastedImages.length === 0}
              className="btn-primary p-2"
              title="发送消息 (Ctrl+Enter)"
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
