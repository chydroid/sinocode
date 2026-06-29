import { invoke } from "@tauri-apps/api/core";
import { useState, useCallback, useRef, useEffect } from "react";
import type { InlineCompletionResponse } from "../types";

export function useInlineCompletion() {
  const [isLoading, setIsLoading] = useState(false);
  const [lastCompletion, setLastCompletion] = useState<string | null>(null);
  const debounceTimer = useRef<number | null>(null);
  // 使用递增的请求 ID 替代布尔值，避免竞态条件
  const requestIdRef = useRef(0);
  const mountedRef = useRef(true);
  const lastCompletionRef = useRef<string | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (debounceTimer.current) {
        clearTimeout(debounceTimer.current);
      }
    };
  }, []);

  useEffect(() => {
    lastCompletionRef.current = lastCompletion;
  }, [lastCompletion]);

  // 请求补全（直接调用，非防抖）
  const requestCompletionDirect = useCallback(
    async (
      filePath: string,
      content: string,
      cursorLine: number,
      cursorColumn: number,
      language?: string
    ): Promise<string | null> => {
      const myId = ++requestIdRef.current;
      setIsLoading(true);
      try {
        const result = await invoke<InlineCompletionResponse>(
          "inline_completion",
          {
            request: {
              file_path: filePath,
              content,
              cursor_line: cursorLine,
              cursor_column: cursorColumn,
              language,
              context_lines: 20,
            },
          }
        );

        // 仅处理最新请求的结果，避免竞态
        if (myId !== requestIdRef.current || !mountedRef.current) return null;
        if (result.completion) {
          setLastCompletion(result.completion);
          return result.completion;
        }
        return null;
      } catch (e) {
        if (myId === requestIdRef.current && mountedRef.current) {
          console.error("内联补全失败:", e);
        }
        return null;
      } finally {
        if (myId === requestIdRef.current && mountedRef.current) {
          setIsLoading(false);
        }
      }
    },
    []
  );

  // 防抖请求（300ms 延迟）
  const debouncedRequest = useCallback(
    (
      filePath: string,
      content: string,
      cursorLine: number,
      cursorColumn: number,
      language?: string
    ) => {
      if (debounceTimer.current) {
        clearTimeout(debounceTimer.current);
      }
      debounceTimer.current = window.setTimeout(() => {
        requestCompletionDirect(filePath, content, cursorLine, cursorColumn, language);
      }, 300);
    },
    [requestCompletionDirect]
  );

  // 接受补全
  const acceptCompletion = useCallback(() => {
    const completion = lastCompletionRef.current;
    lastCompletionRef.current = null;
    setLastCompletion(null);
    return completion;
  }, []);

  // 拒绝补全
  const dismissCompletion = useCallback(() => {
    setLastCompletion(null);
  }, []);

  return {
    isLoading,
    lastCompletion,
    requestCompletion: debouncedRequest,
    requestCompletionDirect,
    acceptCompletion,
    dismissCompletion,
  };
}
