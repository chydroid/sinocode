import { invoke } from "@tauri-apps/api/core";
import { useState, useCallback, useRef, useEffect } from "react";
import type { InlineCompletionResponse } from "../types";

export function useInlineCompletion() {
  const [isLoading, setIsLoading] = useState(false);
  const [lastCompletion, setLastCompletion] = useState<string | null>(null);
  const debounceTimer = useRef<number | null>(null);
  const abortController = useRef<boolean>(false);

  // 请求补全
  const requestCompletion = useCallback(
    async (
      filePath: string,
      content: string,
      cursorLine: number,
      cursorColumn: number,
      language?: string
    ): Promise<string | null> => {
      // 取消之前的请求
      abortController.current = true;
      await new Promise((r) => setTimeout(r, 50));
      abortController.current = false;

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

        if (!abortController.current && result.completion) {
          setLastCompletion(result.completion);
          return result.completion;
        }
        return null;
      } catch (e) {
        console.error("内联补全失败:", e);
        return null;
      } finally {
        setIsLoading(false);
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
        requestCompletion(filePath, content, cursorLine, cursorColumn, language);
      }, 300);
    },
    [requestCompletion]
  );

  // 接受补全
  const acceptCompletion = useCallback(() => {
    const completion = lastCompletion;
    setLastCompletion(null);
    return completion;
  }, [lastCompletion]);

  // 拒绝补全
  const dismissCompletion = useCallback(() => {
    setLastCompletion(null);
  }, []);

  // 清理
  useEffect(() => {
    return () => {
      if (debounceTimer.current) {
        clearTimeout(debounceTimer.current);
      }
    };
  }, []);

  return {
    isLoading,
    lastCompletion,
    requestCompletion: debouncedRequest,
    acceptCompletion,
    dismissCompletion,
  };
}
