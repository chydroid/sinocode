import { useState, useCallback, useRef, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import type {
  SessionMetadata,
  SessionDetail,
} from "../types";

/**
 * v1.0.442：会话列表的数据源。
 *
 * - `current` → 只列当前项目（聊天面板第二行的「对话历史」下拉，v1.0.438 的按项目隔离）
 * - `all`    → 列全部项目（顶部工具栏的「会话历史」面板，用户要求能看到所有会话）
 */
export type SessionScope = "current" | "all";

export function useSessions(scope: SessionScope = "current") {
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  const [isLoading, setIsLoading] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchResults, setSearchResults] = useState<SessionMetadata[]>([]);
  const [isSearching, setIsSearching] = useState(false);

  // 搜索防抖定时器
  const searchTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 请求序列号，防止旧搜索结果覆盖新搜索结果（竞态条件）
  const searchSeqRef = useRef(0);
  // 列表加载序号，防止并发 loadSessions 的旧响应覆盖新列表
  const loadSeqRef = useRef(0);
  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);

  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
      if (searchTimerRef.current) {
        clearTimeout(searchTimerRef.current);
        searchTimerRef.current = null;
      }
    };
  }, []);

  // 加载会话列表
  // v1.0.442：按 scope 选择后端命令。`all` 走 list_all_sessions（跨项目全量），
  // `current` 走 list_sessions（v1.0.438 的按项目隔离）。scope 变化时组件会
  // 重新加载，无需手动刷新。
  const loadSessions = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    setIsLoading(true);
    try {
      const command = scope === "all" ? "list_all_sessions" : "list_sessions";
      const result = await invoke<SessionMetadata[]>(command);
      // 过期响应直接丢弃：并发加载时旧响应（如切 scope 前）不得覆盖新列表
      if (!isMountedRef.current || seq !== loadSeqRef.current) return;
      setSessions(result);
    } catch (err) {
      console.error("加载会话列表失败:", err);
    } finally {
      if (isMountedRef.current && seq === loadSeqRef.current) {
        setIsLoading(false);
      }
    }
  }, [scope]);

  // 搜索会话（带防抖）
  const searchSessions = useCallback(async (query: string) => {
    if (!query.trim()) {
      // 作废在途请求并清除待触发的防抖定时器：否则清空后旧请求 resolve 时
      // seq 仍等于当前值，会把已清空的结果覆盖回上一次查询的旧结果。
      searchSeqRef.current += 1;
      if (searchTimerRef.current) {
        clearTimeout(searchTimerRef.current);
        searchTimerRef.current = null;
      }
      setSearchResults([]);
      setIsSearching(false);
      return;
    }

    // 清除之前的定时器
    if (searchTimerRef.current) {
      clearTimeout(searchTimerRef.current);
    }

    // 300ms 防抖
    searchTimerRef.current = setTimeout(async () => {
      // 递增序列号，resolve 后校验以丢弃过期的搜索结果
      const seq = ++searchSeqRef.current;
      setIsSearching(true);
      try {
        // 后端 search_sessions 接受 query: String 参数
        const result = await invoke<SessionMetadata[]>("search_sessions", {
          query,
        });
        // 仅当当前请求仍是最新请求时才更新结果，避免旧结果覆盖新结果
        if (seq === searchSeqRef.current) {
          setSearchResults(result);
        }
      } catch (err) {
        console.error("搜索会话失败:", err);
        if (seq === searchSeqRef.current) {
          setSearchResults([]);
        }
      } finally {
        if (seq === searchSeqRef.current) {
          setIsSearching(false);
        }
      }
    }, 300);
  }, []);

  // 当搜索关键词变化时触发搜索
  useEffect(() => {
    searchSessions(searchQuery);
    // 组件卸载时清理定时器
    return () => {
      if (searchTimerRef.current) {
        clearTimeout(searchTimerRef.current);
        searchTimerRef.current = null;
      }
    };
  }, [searchQuery, searchSessions]);

  // 获取会话详情
  const getSession = useCallback(async (id: string) => {
    try {
      // 后端返回 serde_json::Value
      const data = await invoke<Record<string, unknown>>("get_session", { id });
      // 转换为 SessionDetail 格式
      return data as unknown as SessionDetail;
    } catch (err) {
      console.error("获取会话详情失败:", err);
      return null;
    }
  }, []);

  // 删除会话
  const deleteSession = useCallback(async (id: string) => {
    try {
      await invoke("delete_session", { id });
      // 从列表中移除
      setSessions((prev) => prev.filter((s) => s.id !== id));
      // 从搜索结果中移除
      setSearchResults((prev) => prev.filter((r) => r.id !== id));
      return true;
    } catch (err) {
      console.error("删除会话失败:", err);
      return false;
    }
  }, []);

  // 导出会话
  const exportSession = useCallback(async (id: string, format: string) => {
    try {
      const content = await invoke<string>("export_session", { id, format });
      return content;
    } catch (err) {
      console.error("导出会话失败:", err);
      return null;
    }
  }, []);

  // 从现有会话创建分支
  const branchSession = useCallback(async (id: string) => {
    try {
      const newId = await invoke<string>("branch_session", { sessionId: id });
      // 刷新会话列表以包含新分支
      await loadSessions();
      return newId;
    } catch (err) {
      console.error("分支会话失败:", err);
      return null;
    }
  }, [loadSessions]);

  return {
    sessions,
    isLoading,
    searchQuery,
    searchResults,
    isSearching,
    loadSessions,
    searchSessions,
    getSession,
    deleteSession,
    exportSession,
    branchSession,
    setSearchQuery,
  };
}
