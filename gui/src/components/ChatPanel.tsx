import { useState, useRef, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import ReactMarkdown from "react-markdown";
// @ts-expect-error react-syntax-highlighter 没有类型声明
import { Prism as SyntaxHighlighter } from "react-syntax-highlighter";
// @ts-expect-error react-syntax-highlighter 没有类型声明
import { oneDark } from "react-syntax-highlighter/dist/esm/styles/prism";
import { FiSend, FiCpu, FiChevronDown, FiChevronRight, FiMessageSquare } from "react-icons/fi";
import type { ChatMessage, ToolCall } from "../types";

export default function ChatPanel() {
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [input, setInput] = useState("");
  const [isLoading, setIsLoading] = useState(false);
  const [selectedModel, setSelectedModel] = useState("deepseek-chat");
  const [expandedTools, setExpandedTools] = useState<Set<string>>(new Set());
  const messagesEndRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  // 自动滚动到底部
  useEffect(() => {
    messagesEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [messages]);

  // 发送消息
  const handleSend = async () => {
    const trimmed = input.trim();
    if (!trimmed || isLoading) return;

    // 添加用户消息
    const userMessage: ChatMessage = {
      id: crypto.randomUUID(),
      role: "user",
      content: trimmed,
      timestamp: Date.now(),
    };
    setMessages((prev) => [...prev, userMessage]);
    setInput("");
    setIsLoading(true);

    // 自动调整输入框高度
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
    }

    try {
      const response = await invoke<{
        reply: string;
        model: string;
        tokens_used: number;
      }>("chat", {
        request: { message: trimmed, model: selectedModel },
      });

      const assistantMessage: ChatMessage = {
        id: crypto.randomUUID(),
        role: "assistant",
        content: response.reply,
        timestamp: Date.now(),
        model: response.model,
        tokensUsed: response.tokens_used,
      };
      setMessages((prev) => [...prev, assistantMessage]);
    } catch (err) {
      const errorMessage: ChatMessage = {
        id: crypto.randomUUID(),
        role: "assistant",
        content: `错误: ${err}`,
        timestamp: Date.now(),
        isError: true,
      };
      setMessages((prev) => [...prev, errorMessage]);
    } finally {
      setIsLoading(false);
    }
  };

  // 键盘事件处理
  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      handleSend();
    }
  };

  // 输入框自动调整高度
  const handleInputChange = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    setInput(e.target.value);
    // 自动调整高度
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

  // 渲染工具调用
  const renderToolCall = (toolCall: ToolCall) => {
    const isExpanded = expandedTools.has(toolCall.id);
    return (
      <div
        key={toolCall.id}
        className="my-1 border border-border rounded bg-surface-active/50"
      >
        <div
          className="flex items-center gap-2 px-2 py-1.5 cursor-pointer text-xs"
          onClick={() => toggleToolExpand(toolCall.id)}
        >
          {isExpanded ? (
            <FiChevronDown className="w-3 h-3" />
          ) : (
            <FiChevronRight className="w-3 h-3" />
          )}
          <FiCpu className="w-3 h-3 text-warning" />
          <span className="font-mono text-warning">{toolCall.name}</span>
          {toolCall.status === "running" && (
            <span className="text-warning animate-pulse">运行中...</span>
          )}
          {toolCall.status === "completed" && (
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
                {JSON.stringify(toolCall.arguments, null, 2)}
              </pre>
            </div>
            {toolCall.result !== undefined && (
              <div className="mt-1">
                <span className="text-text-tertiary">输出:</span>
                <pre className="mt-0.5 whitespace-pre-wrap">
                  {typeof toolCall.result === "string"
                    ? toolCall.result
                    : JSON.stringify(toolCall.result, null, 2)}
                </pre>
              </div>
            )}
          </div>
        )}
      </div>
    );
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

      {/* 消息列表 */}
      <div className="flex-1 overflow-auto px-3 py-2 space-y-3">
        {messages.length === 0 && (
          <div className="flex items-center justify-center h-full text-text-tertiary text-sm">
            <div className="text-center">
              <FiMessageSquare className="w-8 h-8 mx-auto mb-2 text-text-tertiary" />
              <p>向 AI 助手提问</p>
              <p className="text-xs mt-1 text-text-tertiary">
                Ctrl+Enter 发送消息
              </p>
            </div>
          </div>
        )}

        {messages.map((msg) => (
          <div
            key={msg.id}
            className={`flex flex-col ${
              msg.role === "user" ? "items-end" : "items-start"
            }`}
          >
            <div
              className={`max-w-[90%] rounded-lg px-3 py-2 text-sm ${
                msg.role === "user"
                  ? "bg-accent text-white"
                  : msg.isError
                  ? "bg-error/15 text-error border border-error/30"
                  : "bg-surface-hover text-text"
              }`}
            >
              {msg.role === "assistant" ? (
                <div className="prose prose-invert prose-sm max-w-none">
                  <ReactMarkdown
                    components={{
                      code({ className, children, ...props }) {
                        const match = /language-(\w+)/.exec(className || "");
                        // 有语言标记的代码块使用语法高亮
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
                    {msg.content}
                  </ReactMarkdown>
                </div>
              ) : (
                <p className="whitespace-pre-wrap">{msg.content}</p>
              )}

              {/* 工具调用 */}
              {msg.toolCalls?.map(renderToolCall)}
            </div>

            {/* 元信息 */}
            <div className="flex items-center gap-2 mt-0.5 text-[10px] text-text-tertiary">
              {msg.model && <span>{msg.model}</span>}
              {msg.tokensUsed !== undefined && (
                <span>{msg.tokensUsed} tokens</span>
              )}
              <span>{new Date(msg.timestamp).toLocaleTimeString()}</span>
            </div>
          </div>
        ))}

        {/* 加载指示器 */}
        {isLoading && (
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
        <div className="flex items-end gap-2">
          <textarea
            ref={textareaRef}
            value={input}
            onChange={handleInputChange}
            onKeyDown={handleKeyDown}
            placeholder="输入消息... (Ctrl+Enter 发送)"
            rows={1}
            className="input flex-1 resize-none"
          />
          <button
            onClick={handleSend}
            disabled={!input.trim() || isLoading}
            className="btn-primary p-2"
          >
            <FiSend className="w-4 h-4" />
          </button>
        </div>
      </div>
    </div>
  );
}
