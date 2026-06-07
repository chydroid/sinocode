import { useState, useEffect } from "react";
import {
  FiSearch,
  FiX,
  FiTrash2,
  FiDownload,
  FiRotateCcw,
  FiMessageSquare,
  FiCalendar,
  FiCpu,
  FiFilter,
  FiChevronDown,
  FiChevronRight,
} from "react-icons/fi";
import { useSessions } from "../hooks/useSessions";
import type { SessionMetadata, SessionDetail } from "../types";

interface SessionHistoryProps {
  onSelectSession: (session: SessionDetail) => void;
  onClose: () => void;
}

// 日期范围筛选选项
type DateRange = "all" | "today" | "week" | "month" | "older";

export default function SessionHistory({
  onSelectSession,
  onClose,
}: SessionHistoryProps) {
  const {
    sessions,
    isLoading,
    searchQuery,
    searchResults,
    isSearching,
    loadSessions,
    deleteSession,
    exportSession,
    setSearchQuery,
  } = useSessions();

  // 筛选状态
  const [dateRange, setDateRange] = useState<DateRange>("all");
  const [modelFilter, setModelFilter] = useState<string>("all");
  const [statusFilter, setStatusFilter] = useState<string>("all");
  const [showFilters, setShowFilters] = useState(false);

  // 展开的会话预览
  const [expandedId, setExpandedId] = useState<string | null>(null);

  // 右键菜单
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
    session: SessionMetadata;
  } | null>(null);

  // 初始化加载
  useEffect(() => {
    loadSessions();
  }, [loadSessions]);

  // 点击其他区域关闭右键菜单
  useEffect(() => {
    const handleClick = () => setContextMenu(null);
    document.addEventListener("click", handleClick);
    return () => document.removeEventListener("click", handleClick);
  }, []);

  // 判断是否在搜索模式
  const isSearchMode = searchQuery.trim().length > 0;

  // 获取所有不重复的模型列表
  const modelOptions = Array.from(new Set(sessions.map((s) => s.model)));

  // 按筛选条件过滤会话
  const filterSessions = (list: SessionMetadata[]) =>
    list.filter((s) => {
      // 日期筛选
      if (dateRange !== "all") {
        const updated = new Date(s.updatedAt);
        const now = new Date();
        const dayMs = 86400000;
        switch (dateRange) {
          case "today":
            if (now.getTime() - updated.getTime() > dayMs) return false;
            break;
          case "week":
            if (now.getTime() - updated.getTime() > 7 * dayMs) return false;
            break;
          case "month":
            if (now.getTime() - updated.getTime() > 30 * dayMs) return false;
            break;
          case "older":
            if (now.getTime() - updated.getTime() <= 30 * dayMs) return false;
            break;
        }
      }
      // 模型筛选
      if (modelFilter !== "all" && s.model !== modelFilter) return false;
      // 状态筛选
      if (statusFilter !== "all" && s.status !== statusFilter) return false;
      return true;
    });

  // 搜索结果或普通列表
  const displayList = isSearchMode ? searchResults : sessions;
  const filteredSessions = filterSessions(displayList);

  // 按更新时间排序
  const sortedSessions = [...filteredSessions].sort(
    (a, b) =>
      new Date(b.updatedAt).getTime() - new Date(a.updatedAt).getTime()
  );

  // 处理会话点击展开预览
  const handleSessionClick = (session: SessionMetadata) => {
    if (expandedId === session.id) {
      setExpandedId(null);
    } else {
      setExpandedId(session.id);
    }
  };

  // 处理右键菜单
  const handleContextMenu = (
    e: React.MouseEvent,
    session: SessionMetadata
  ) => {
    e.preventDefault();
    setContextMenu({ x: e.clientX, y: e.clientY, session });
  };

  // 恢复会话到 ChatPanel
  const handleRestore = (session: SessionMetadata) => {
    onSelectSession({
      id: session.id,
      title: session.title,
      createdAt: session.createdAt,
      updatedAt: session.updatedAt,
      status: session.status,
      messages: [],
    });
  };

  // 删除会话
  const handleDelete = async (id: string) => {
    await deleteSession(id);
    if (expandedId === id) {
      setExpandedId(null);
    }
  };

  // 导出会话
  const handleExport = async (id: string) => {
    const content = await exportSession(id, "json");
    if (content) {
      const blob = new Blob([content], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `session-${id}.json`;
      a.click();
      URL.revokeObjectURL(url);
    }
  };

  // 高亮搜索匹配文本
  const highlightText = (text: string, query: string) => {
    if (!query.trim()) return text;
    try {
      const regex = new RegExp(
        `(${query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")})`,
        "gi"
      );
      const parts = text.split(regex);
      return parts.map((part, i) =>
        regex.test(part) ? (
          <mark
            key={i}
            className="bg-yellow-500/30 text-yellow-200 rounded px-0.5"
          >
            {part}
          </mark>
        ) : (
          part
        )
      );
    } catch {
      return text;
    }
  };

  // 格式化日期
  const formatDate = (dateStr: string) => {
    try {
      const date = new Date(dateStr);
      return date.toLocaleDateString("zh-CN", {
        month: "2-digit",
        day: "2-digit",
        hour: "2-digit",
        minute: "2-digit",
      });
    } catch {
      return dateStr;
    }
  };

  // 渲染单个会话条目
  const renderSessionItem = (session: SessionMetadata) => (
    <div key={session.id}>
      <div
        className="px-3 py-2 border-b border-border/50 hover:bg-surface-light/50 cursor-pointer transition-colors"
        onClick={() => handleSessionClick(session)}
        onContextMenu={(e) => handleContextMenu(e, session)}
      >
        <div className="flex items-start gap-2">
          <FiMessageSquare className="w-3.5 h-3.5 text-primary-400 flex-shrink-0 mt-0.5" />
          <div className="flex-1 min-w-0">
            <div className="text-sm text-gray-200 truncate">
              {isSearchMode
                ? highlightText(session.title || "未命名会话", searchQuery)
                : session.title || "未命名会话"}
            </div>
            <div className="flex items-center gap-3 mt-1 text-[10px] text-gray-500">
              <span className="flex items-center gap-1">
                <FiCalendar className="w-2.5 h-2.5" />
                {formatDate(session.updatedAt)}
              </span>
              <span>{session.messageCount} 条消息</span>
              <span className="flex items-center gap-1">
                <FiCpu className="w-2.5 h-2.5" />
                {session.model}
              </span>
            </div>
          </div>
          <span
            className={`text-[10px] px-1.5 py-0.5 rounded ${
              session.status === "active"
                ? "bg-green-900/30 text-green-400"
                : session.status === "completed"
                ? "bg-blue-900/30 text-blue-400"
                : "bg-gray-700/30 text-gray-400"
            }`}
          >
            {session.status === "active"
              ? "活跃"
              : session.status === "completed"
              ? "已完成"
              : "已归档"}
          </span>
        </div>
      </div>

      {/* 展开预览 */}
      {expandedId === session.id && (
        <div className="px-3 py-2 bg-surface-lighter/30 border-b border-border/50">
          <div className="text-xs text-gray-500 text-center py-1">
            预览暂不可用
          </div>
          <div className="flex items-center gap-2 mt-2">
            <button
              onClick={(e) => {
                e.stopPropagation();
                handleRestore(session);
              }}
              className="flex items-center gap-1 text-xs text-primary-400 hover:text-primary-300 transition-colors"
            >
              <FiRotateCcw className="w-3 h-3" />
              恢复
            </button>
            <button
              onClick={(e) => {
                e.stopPropagation();
                handleExport(session.id);
              }}
              className="flex items-center gap-1 text-xs text-gray-400 hover:text-gray-300 transition-colors"
            >
              <FiDownload className="w-3 h-3" />
              导出
            </button>
            <button
              onClick={(e) => {
                e.stopPropagation();
                handleDelete(session.id);
              }}
              className="flex items-center gap-1 text-xs text-red-400 hover:text-red-300 transition-colors"
            >
              <FiTrash2 className="w-3 h-3" />
              删除
            </button>
          </div>
        </div>
      )}
    </div>
  );

  return (
    <div className="flex flex-col h-full">
      {/* 标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <span className="text-xs font-semibold text-gray-400 uppercase tracking-wider">
          会话历史
        </span>
        <button
          onClick={onClose}
          className="p-1 rounded text-gray-400 hover:bg-surface-light hover:text-white transition-colors"
          title="关闭"
        >
          <FiX className="w-4 h-4" />
        </button>
      </div>

      {/* 搜索框 */}
      <div className="px-3 py-2 border-b border-border">
        <div className="relative">
          <FiSearch className="absolute left-2.5 top-1/2 -translate-y-1/2 w-3.5 h-3.5 text-gray-500" />
          <input
            type="text"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="搜索会话内容..."
            className="w-full bg-surface-light text-sm text-gray-200 border border-border rounded-lg pl-8 pr-8 py-1.5 outline-none focus:border-primary-500 placeholder-gray-600"
          />
          {searchQuery && (
            <button
              onClick={() => setSearchQuery("")}
              className="absolute right-2 top-1/2 -translate-y-1/2 text-gray-500 hover:text-gray-300"
            >
              <FiX className="w-3.5 h-3.5" />
            </button>
          )}
        </div>
      </div>

      {/* 筛选器 */}
      <div className="px-3 py-1.5 border-b border-border">
        <button
          onClick={() => setShowFilters(!showFilters)}
          className="flex items-center gap-1 text-xs text-gray-400 hover:text-gray-200 transition-colors"
        >
          <FiFilter className="w-3 h-3" />
          <span>筛选</span>
          {showFilters ? (
            <FiChevronDown className="w-3 h-3" />
          ) : (
            <FiChevronRight className="w-3 h-3" />
          )}
        </button>
        {showFilters && (
          <div className="flex flex-wrap gap-2 mt-1.5">
            {/* 日期筛选 */}
            <select
              value={dateRange}
              onChange={(e) => setDateRange(e.target.value as DateRange)}
              className="bg-surface-lighter text-xs text-gray-300 border border-border rounded px-1.5 py-1 outline-none focus:border-primary-500"
            >
              <option value="all">全部日期</option>
              <option value="today">今天</option>
              <option value="week">最近一周</option>
              <option value="month">最近一月</option>
              <option value="older">更早</option>
            </select>
            {/* 模型筛选 */}
            <select
              value={modelFilter}
              onChange={(e) => setModelFilter(e.target.value)}
              className="bg-surface-lighter text-xs text-gray-300 border border-border rounded px-1.5 py-1 outline-none focus:border-primary-500"
            >
              <option value="all">全部模型</option>
              {modelOptions.map((m) => (
                <option key={m} value={m}>
                  {m}
                </option>
              ))}
            </select>
            {/* 状态筛选 */}
            <select
              value={statusFilter}
              onChange={(e) => setStatusFilter(e.target.value)}
              className="bg-surface-lighter text-xs text-gray-300 border border-border rounded px-1.5 py-1 outline-none focus:border-primary-500"
            >
              <option value="all">全部状态</option>
              <option value="active">活跃</option>
              <option value="completed">已完成</option>
              <option value="archived">已归档</option>
            </select>
          </div>
        )}
      </div>

      {/* 会话列表 */}
      <div className="flex-1 overflow-auto">
        {isLoading && (
          <div className="flex items-center justify-center py-8 text-gray-500 text-sm">
            加载中...
          </div>
        )}

        {!isLoading && sortedSessions.length === 0 && !isSearchMode && (
          <div className="flex items-center justify-center py-8 text-gray-500 text-sm">
            暂无历史会话
          </div>
        )}

        {/* 搜索结果计数 */}
        {isSearchMode && (
          <div className="px-3 py-1.5 text-xs text-gray-500">
            {isSearching ? "搜索中..." : `${searchResults.length} 条结果`}
          </div>
        )}

        {sortedSessions.map(renderSessionItem)}

        {/* 右键菜单 */}
        {contextMenu && (
          <div
            className="fixed bg-surface-dark border border-border rounded-lg shadow-lg py-1 z-50"
            style={{ left: contextMenu.x, top: contextMenu.y }}
          >
            <button
              onClick={() => {
                handleRestore(contextMenu.session);
                setContextMenu(null);
              }}
              className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-gray-200 hover:bg-surface-light transition-colors"
            >
              <FiRotateCcw className="w-3 h-3" />
              恢复会话
            </button>
            <button
              onClick={() => {
                handleExport(contextMenu.session.id);
                setContextMenu(null);
              }}
              className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-gray-200 hover:bg-surface-light transition-colors"
            >
              <FiDownload className="w-3 h-3" />
              导出会话
            </button>
            <div className="border-t border-border my-1" />
            <button
              onClick={() => {
                handleDelete(contextMenu.session.id);
                setContextMenu(null);
              }}
              className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-red-400 hover:bg-surface-light transition-colors"
            >
              <FiTrash2 className="w-3 h-3" />
              删除会话
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
