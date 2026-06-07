import { useState, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { ChatMessage, ToolCall } from "../types";

interface UseChatOptions {
  model?: string;
}

export function useChat(options: UseChatOptions = {}) {
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [isLoading, setIsLoading] = useState(false);
  const [selectedModel, setSelectedModel] = useState(
    options.model || "deepseek-chat"
  );

  // 发送消息
  const sendMessage = useCallback(
    async (content: string) => {
      if (!content.trim() || isLoading) return;

      // 添加用户消息
      const userMessage: ChatMessage = {
        id: crypto.randomUUID(),
        role: "user",
        content: content.trim(),
        timestamp: Date.now(),
      };
      setMessages((prev) => [...prev, userMessage]);
      setIsLoading(true);

      try {
        const response = await invoke<{
          reply: string;
          model: string;
          tokens_used: number;
        }>("chat", {
          request: { message: content.trim(), model: selectedModel },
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
        return assistantMessage;
      } catch (err) {
        const errorMessage: ChatMessage = {
          id: crypto.randomUUID(),
          role: "assistant",
          content: `错误: ${err}`,
          timestamp: Date.now(),
          isError: true,
        };
        setMessages((prev) => [...prev, errorMessage]);
        return errorMessage;
      } finally {
        setIsLoading(false);
      }
    },
    [isLoading, selectedModel]
  );

  // 清空对话
  const clearMessages = useCallback(() => {
    setMessages([]);
  }, []);

  // 计算总 token 使用量
  const totalTokens = messages.reduce(
    (sum, msg) => sum + (msg.tokensUsed || 0),
    0
  );

  return {
    messages,
    isLoading,
    selectedModel,
    setSelectedModel,
    sendMessage,
    clearMessages,
    totalTokens,
  };
}
