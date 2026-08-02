import { invoke } from "@tauri-apps/api/core";
import { useState, useCallback, useRef, useEffect } from "react";
import type { InlineCompletionResponse } from "../types";

// 简单哈希函数（djb2），用于生成内容指纹作为缓存键——快速、无 crypto 依赖
function contentHash(content: string): string {
  let hash = 5381;
  for (let i = 0; i < content.length; i++) {
    hash = ((hash << 5) + hash + content.charCodeAt(i)) | 0;
  }
  return hash.toString(36);
}

const CACHE_TTL = 60_000; // 缓存有效期 60 秒
const CACHE_MAX = 50;     // 最多缓存 50 条补全

export function useInlineCompletion() {
  const [isLoading, setIsLoading] = useState(false);
  const [lastCompletion, setLastCompletion] = useState<string | null>(null);
  const debounceTimer = useRef<number | null>(null);
  // 使用递增的请求 ID 替代布尔值，避免竞态条件
  const requestIdRef = useRef(0);
  const mountedRef = useRef(true);
  const lastCompletionRef = useRef<string | null>(null);
  // LRU 补全缓存：key = `${contentHash}:${line}:${col}`，避免同一位置重复请求
  const completionCache = useRef<Map<string, { completion: string; ts: number }>>(new Map());

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (debounceTimer.current) {
        clearTimeout(debounceTimer.current);
      }
      completionCache.current.clear();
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
      // 缓存命中检查：同一内容+同一光标位置在 TTL 内直接返回缓存结果
      const cacheKey = `${contentHash(content)}:${cursorLine}:${cursorColumn}`;
      const cached = completionCache.current.get(cacheKey);
      if (cached && Date.now() - cached.ts < CACHE_TTL) {
        setLastCompletion(cached.completion);
        return cached.completion;
      }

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
          // 写入缓存
          completionCache.current.set(cacheKey, {
            completion: result.completion,
            ts: Date.now(),
          });
          // LRU 淘汰：超过上限时删除最旧条目
          if (completionCache.current.size > CACHE_MAX) {
            const oldest = [...completionCache.current.entries()]
              .sort((a, b) => a[1].ts - b[1].ts)[0];
            if (oldest) completionCache.current.delete(oldest[0]);
          }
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
