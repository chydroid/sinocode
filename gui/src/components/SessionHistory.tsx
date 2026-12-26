import { useState, useEffect, useMemo, useRef, memo } from "react";
import { Virtuoso } from "react-virtuoso";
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
  FiGitBranch,
  FiFileText,
  // v1.0.442：项目文件夹名前缀图标
  FiFolder,
} from "react-icons/fi";
import { useSessions } from "../hooks/useSessions";
import { ConfirmDialog } from "./ConfirmDialog";
import { isAgentInjectedMessage } from "../utils/chatTransformers";
import type { SessionMetadata, SessionDetail } from "../types";

/// 后端会话状态（Rust Debug 名，如 `Running`/`Completed`）→ 历史面板展示语义。
/// 归档是独立标记（后端 SessionStatus 没有 Archived），由 `SessionMetadata.archived`
/// 单独表达，不能靠 status 字符串判断，否则「已归档」筛选是死的。
function sessionStatusKind(status: string): "active" | "completed" | "other" {
  switch (status) {
    case "active":
    case "Running":
    case "WaitingForUser":
    case "WaitingForApproval":
      return "active";
    case "completed":
    case "Completed":
      return "completed";
    default:
      return "other";
  }
}

interface SessionHistoryProps {
  onSelectSession: (session: SessionDetail) => void;
  onClose: () => void;
}

// 日期范围筛选选项
type DateRange = "all" | "today" | "week" | "month" | "older";

// 格式化日期（已导出便于测试）
export function formatDate(dateStr: string): string {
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
}

// 从会话事件中提取使用的模型名称（取最近一次推理完成的模型）
export function extractUsedModel(detail: SessionDetail, fallback: string): string {
  if (detail.events && detail.events.length > 0) {
    for (let i = detail.events.length - 1; i >= 0; i--) {
      const ev = detail.events[i];
      if (ev.type === "inference_complete" && ev.model_name) {
        return ev.model_name;
      }
    }
  }
  return fallback;
}

// 会话预览组件：展示会话消息摘要、消息总数、时间和模型
// 已导出便于单元测试各状态分支
export const SessionPreview = memo(function SessionPreview({
  detail,
  fallbackModel,
  loading,
  error,
}: {
  detail: SessionDetail | null;
  fallbackModel: string;
  loading: boolean;
  error: string | null;
}) {
  // 加载中状态
  if (loading) {
    return (
      <div className="flex items-center justify-center py-3 text-text-tertiary text-xs">
        <div className="animate-spin w-3 h-3 border-2 border-accent border-t-transparent rounded-full mr-2" />
        加载中...
      </div>
    );
  }

  // 加载失败状态
  if (error) {
    return (
      <div className="py-3 text-xs text-error text-center">
        加载失败: {error}
      </div>
    );
  }

  // 无数据
  if (!detail) {
    return (
      <div className="py-3 text-xs text-text-tertiary text-center">
        暂无预览数据
      </div>
    );
  }

  // 最近 5 条消息（剔除引擎注入的 user 消息，避免把守卫/续跑提示标成「用户」）
  const recentMessages = detail.messages
    .filter((m) => !isAgentInjectedMessage(m))
    .slice(-5);
  // 使用的模型（优先从事件获取，回退到元数据）
  const usedModel = extractUsedModel(detail, fallbackModel);

  return (
    <div className="space-y-2">
      {/* 概览信息 */}
      <div className="grid grid-cols-2 gap-1.5 text-2xs">
        <div className="bg-surface-active/50 rounded px-2 py-1 flex items-center gap-1">
          <FiMessageSquare className="w-2.5 h-2.5 text-text-tertiary flex-shrink-0" />
          <span className="text-text-tertiary">消息:</span>
          <span className="text-text-secondary">{detail.messages.length}</span>
        </div>
        <div className="bg-surface-active/50 rounded px-2 py-1 flex items-center gap-1 min-w-0">
          <FiCpu className="w-2.5 h-2.5 text-text-tertiary flex-shrink-0" />
          <span className="text-text-tertiary">模型:</span>
          <span className="text-text-secondary truncate">{usedModel}</span>
        </div>
        <div className="bg-surface-active/50 rounded px-2 py-1 flex items-center gap-1">
          <FiCalendar className="w-2.5 h-2.5 text-text-tertiary flex-shrink-0" />
          <span className="text-text-tertiary">创建:</span>
          <span className="text-text-secondary">{formatDate(detail.createdAt)}</span>
        </div>
        <div className="bg-surface-active/50 rounded px-2 py-1 flex items-center gap-1">
          <FiCalendar className="w-2.5 h-2.5 text-text-tertiary flex-shrink-0" />
          <span className="text-text-tertiary">更新:</span>
          <span className="text-text-secondary">{formatDate(detail.updatedAt)}</span>
        </div>
      </div>

      {/* 最近消息预览 */}
      {recentMessages.length > 0 && (
        <div className="space-y-1">
          <p className="text-2xs text-text-tertiary uppercase tracking-wider">
            最近消息
          </p>
          {recentMessages.map((msg, i) => {
            // 每条消息内容截断至 100 字符
            const truncated =
              msg.content.length > 100
                ? msg.content.slice(0, 100) + "..."
                : msg.content;
            return (
              <div
                key={i}
                className="bg-surface-active/30 rounded px-2 py-1 text-2xs"
              >
                <span
                  className={`font-medium ${
                    msg.role === "user"
                      ? "text-info"
                      : msg.role === "assistant"
                      ? "text-success"
                      : "text-text-tertiary"
                  }`}
                >
                  {msg.role === "user"
                    ? "用户"
                    : msg.role === "assistant"
                    ? "助手"
                    : msg.role}
                  :
                </span>
                <span className="text-text-secondary ml-1 break-all">
                  {truncated}
                </span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
});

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
    getSession,
    deleteSession,
    exportSession,
    branchSession,
    setSearchQuery,
    // v1.0.442：顶部工具栏的「会话历史」面板要显示**全部**项目的会话
    // （用户诉求），而聊天面板的「对话历史」下拉保持按项目隔离。
    // 两者共用本组件，靠 scope 区分数据源。
  } = useSessions("all");

  // 筛选状态
  const [dateRange, setDateRange] = useState<DateRange>("all");
  const [modelFilter, setModelFilter] = useState<string>("all");
  const [statusFilter, setStatusFilter] = useState<string>("all");
  const [showFilters, setShowFilters] = useState(false);

  // 分支错误提示（3 秒后自动清除）
  const [branchError, setBranchError] = useState<string | null>(null);
  useEffect(() => {
    if (!branchError) return;
    const timer = setTimeout(() => setBranchError(null), 3000);
    return () => clearTimeout(timer);
  }, [branchError]);

  // 展开的会话预览
  const [expandedId, setExpandedId] = useState<string | null>(null);

  // 会话预览缓存与加载状态（避免重复加载）
  const [previewCache, setPreviewCache] = useState<Record<string, SessionDetail>>({});
  const [previewLoading, setPreviewLoading] = useState<Set<string>>(new Set());
  const [previewErrors, setPreviewErrors] = useState<Record<string, string>>({});

  // 右键菜单
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
    session: SessionMetadata;
  } | null>(null);

  // 删除确认对话框
  const [deleteConfirm, setDeleteConfirm] = useState<{
    open: boolean;
    sessionId: string;
    sessionTitle: string;
  }>({ open: false, sessionId: "", sessionTitle: "" });

  // 操作加载状态（防止重复触发）
  const [restoringId, setRestoringId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [branchingId, setBranchingId] = useState<string | null>(null);
  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);

  useEffect(() => {
    isMountedRef.current = true;
    return () => { isMountedRef.current = false; };
  }, []);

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

  // 会话展开时加载预览（带缓存，避免重复加载）
  // R8.3a: 修复 effect 依赖卡死 bug —— 原依赖 [expandedId, previewCache, previewLoading, getSession]
  // 导致 setPreviewLoading 触发 re-render → cleanup 设 cancelled=true → 新 effect 早返回
  // → finally 中 setPreviewLoading(delete) 被跳过 → previewLoading 永远包含 expandedId → 永久"加载中"
  // 修复：用 ref 读取 previewCache/previewLoading 最新值，依赖数组只保留 [expandedId, getSession]
  const previewCacheRef = useRef(previewCache);
  const previewLoadingRef = useRef(previewLoading);
  previewCacheRef.current = previewCache;
  previewLoadingRef.current = previewLoading;

  useEffect(() => {
    if (!expandedId) return;
    // 通过 ref 读取最新值，避免将 previewCache/previewLoading 放入依赖数组
    if (previewCacheRef.current[expandedId] || previewLoadingRef.current.has(expandedId)) return;

    let cancelled = false;
    const loadPreview = async () => {
      setPreviewLoading((prev) => new Set(prev).add(expandedId));
      setPreviewErrors((prev) => {
        const next = { ...prev };
        delete next[expandedId];
        return next;
      });
      try {
        const detail = await getSession(expandedId);
        if (cancelled) return;
        if (detail) {
          setPreviewCache((prev) => {
            const next = { ...prev, [expandedId]: detail };
            const keys = Object.keys(next);
            if (keys.length > 20) {
              delete next[keys[0]];
            }
            return next;
          });
        } else {
          setPreviewErrors((prev) => ({
            ...prev,
            [expandedId]: "无法加载会话详情",
          }));
        }
      } catch (e) {
        if (cancelled) return;
        setPreviewErrors((prev) => ({ ...prev, [expandedId]: String(e) }));
      } finally {
        if (!cancelled) {
          setPreviewLoading((prev) => {
            const next = new Set(prev);
            next.delete(expandedId);
            return next;
          });
        }
      }
    };
    loadPreview();
    return () => {
      cancelled = true;
    };
  }, [expandedId, getSession]);

  // 判断是否在搜索模式
  const isSearchMode = searchQuery.trim().length > 0;

  // 获取所有不重复的模型列表
  const modelOptions = useMemo(
    () => Array.from(new Set(sessions.map((s) => s.model))),
    [sessions]
  );

  // 搜索结果或普通列表
  const displayList = isSearchMode ? searchResults : sessions;

  // 按筛选条件过滤会话
  const filteredSessions = useMemo(
    () =>
      displayList.filter((s) => {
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
        // 状态筛选：归档按 archived 标记匹配（SessionStatus 枚举没有 archived），
        // 活跃/已完成按归一化后的状态语义匹配。
        if (statusFilter === "archived") {
          if (!s.archived) return false;
        } else if (statusFilter === "active" || statusFilter === "completed") {
          if (s.archived || sessionStatusKind(s.status) !== statusFilter) return false;
        } else if (statusFilter !== "all" && s.status !== statusFilter) {
          return false;
        }
        return true;
      }),
    [displayList, dateRange, modelFilter, statusFilter]
  );

  // 按更新时间排序
  const sortedSessions = useMemo(
    () =>
      [...filteredSessions].sort(
        (a, b) =>
          new Date(b.updatedAt).getTime() - new Date(a.updatedAt).getTime()
      ),
    [filteredSessions]
  );

  // 项目分组视图：保持会话按更新时间排序，仅按所属项目根折叠展示。
  // 无法归属（旧会话无 project_root）集中到「未知项目」。
  const projectGroups = useMemo(() => {
    const groups: { label: string; sessions: SessionMetadata[] }[] = [];
    const index = new Map<string, number>();
    for (const session of sortedSessions) {
      const raw = session.projectFolder ?? "未知项目";
      const key = raw.toLowerCase();
      const position = index.get(key);
      if (position !== undefined) {
        groups[position].sessions.push(session);
      } else {
        index.set(key, groups.length);
        groups.push({ label: raw, sessions: [session] });
      }
    }
    return groups;
  }, [sortedSessions]);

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
  const handleRestore = async (session: SessionMetadata) => {
    if (restoringId) return;
    setRestoringId(session.id);
    try {
      const detail = await getSession(session.id);
      if (detail) {
        onSelectSession(detail);
      }
    } catch (e) {
      if (isMountedRef.current) console.error("恢复会话失败:", e);
    } finally {
      if (isMountedRef.current) setRestoringId(null);
    }
  };

  // 删除会话（带确认）
  const handleDeleteRequest = (id: string, title: string) => {
    setDeleteConfirm({ open: true, sessionId: id, sessionTitle: title });
  };

  const handleDeleteConfirm = async () => {
    if (deletingId) return;
    setDeletingId(deleteConfirm.sessionId);
    const success = await deleteSession(deleteConfirm.sessionId);
    if (!isMountedRef.current) return;
    setDeletingId(null);
    if (!success) {
      setDeleteConfirm({ open: false, sessionId: "", sessionTitle: "" });
      return;
    }
    if (expandedId === deleteConfirm.sessionId) {
      setExpandedId(null);
    }
    // 清理已删除会话的预览缓存
    setPreviewCache((prev) => {
      const next = { ...prev };
      delete next[deleteConfirm.sessionId];
      return next;
    });
    setPreviewErrors((prev) => {
      const next = { ...prev };
      delete next[deleteConfirm.sessionId];
      return next;
    });
    setDeleteConfirm({ open: false, sessionId: "", sessionTitle: "" });
  };

  // 导出会话
  const handleExport = async (id: string, format: "json" | "markdown" = "json") => {
    const content = await exportSession(id, format);
    if (content) {
      const mimeType = format === "markdown" ? "text/markdown" : "application/json";
      const ext = format === "markdown" ? "md" : "json";
      const blob = new Blob([content], { type: mimeType });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `session-${id}.${ext}`;
      a.click();
      URL.revokeObjectURL(url);
    }
  };

  // 导出格式下拉菜单状态
  const [exportDropdownId, setExportDropdownId] = useState<string | null>(null);

  // 从现有会话创建分支
  const handleBranch = async (session: SessionMetadata) => {
    if (branchingId) return;
    if (session.status === "active" || session.status === "running") {
      setBranchError("运行中的会话无法分支，请先停止 Agent");
      return;
    }
    setBranchingId(session.id);
    try {
      const newId = await branchSession(session.id);
      if (newId) {
        // 自动加载新分支详情
        const detail = await getSession(newId);
        if (detail) onSelectSession(detail);
      } else {
        setBranchError("创建分支失败，请重试");
      }
    } catch (e) {
      if (isMountedRef.current) {
        console.error("创建分支失败:", e);
        setBranchError("创建分支失败，请重试");
      }
    } finally {
      if (isMountedRef.current) setBranchingId(null);
    }
  };

  // 预编译搜索高亮正则（避免在每次 map 内重复创建 RegExp）
  const highlightRegexes = useMemo(() => {
    const query = searchQuery.trim();
    if (!query) return null;
    try {
      const escaped = query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      return {
        splitRegex: new RegExp(`(${escaped})`, "gi"),
        testRegex: new RegExp(`^${escaped}$`, "i"),
      };
    } catch {
      return null;
    }
  }, [searchQuery]);

  // 高亮搜索匹配文本
  const highlightText = (text: string) => {
    if (!highlightRegexes) return text;
    const parts = text.split(highlightRegexes.splitRegex);
    return parts.map((part, i) =>
      highlightRegexes.testRegex.test(part) ? (
        <mark
          key={i}
          className="bg-warning/30 text-warning rounded px-0.5"
        >
          {part}
        </mark>
      ) : (
        part
      )
    );
  };

  // 渲染单个会话条目
  const renderSessionItem = (session: SessionMetadata) => {
    const statusKind = sessionStatusKind(session.status);
    return (
    <div key={session.id}>
      <div
        className="px-3 py-2 border-b border-border/50 hover:bg-surface-hover/50 cursor-pointer transition-colors"
        onClick={() => handleSessionClick(session)}
        onContextMenu={(e) => handleContextMenu(e, session)}
        onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); handleSessionClick(session); } }}
        tabIndex={0}
        role="button"
      >
        <div className="flex items-start gap-2">
          <FiMessageSquare className="w-3.5 h-3.5 text-accent flex-shrink-0 mt-0.5" />
          <div className="flex-1 min-w-0">
            {/* v1.0.442：项目文件夹名前缀。
                列表现在跨项目（用户要求显示全部会话），不加前缀就分不清
                哪几条属于当前项目、哪几条来自别处。 */}
            {session.projectFolder && (
              <div
                className="text-2xs text-text-tertiary truncate mb-0.5"
                title={`所属项目：${session.projectFolder}`}
              >
                <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-surface-hover text-text-secondary">
                  <FiFolder className="w-2.5 h-2.5 flex-shrink-0" />
                  {session.projectFolder}
                </span>
              </div>
            )}
            <div className="text-sm text-text truncate flex items-center gap-1">
              {isSearchMode
                ? highlightText(session.title || "未命名会话")
                : session.title || "未命名会话"}
              {session.parentSessionId && (
                <FiGitBranch
                  className="w-3 h-3 text-accent flex-shrink-0"
                  title={`分支自 ${session.parentSessionId.slice(0, 8)}`}
                  aria-label="分支会话"
                />
              )}
            </div>
            <div className="flex items-center gap-3 mt-1 text-2xs text-text-tertiary">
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
            className={`text-2xs px-1.5 py-0.5 rounded ${
              session.archived
                ? "bg-surface-active text-text-tertiary"
                : statusKind === "active"
                ? "bg-success/15 text-success"
                : statusKind === "completed"
                ? "bg-info/15 text-info"
                : "bg-surface-active text-text-tertiary"
            }`}
          >
            {session.archived
              ? "已归档"
              : statusKind === "active"
              ? "活跃"
              : statusKind === "completed"
              ? "已完成"
              : session.status}
          </span>
        </div>
      </div>

      {/* 展开预览 */}
      {expandedId === session.id && (
        <div className="px-3 py-2 bg-surface-active/30 border-b border-border/50">
          <SessionPreview
            detail={previewCache[session.id] || null}
            fallbackModel={session.model}
            loading={previewLoading.has(session.id)}
            error={previewErrors[session.id] || null}
          />
          <div className="flex items-center gap-2 mt-2">
            <button
              onClick={(e) => {
                e.stopPropagation();
                handleRestore(session);
              }}
              disabled={restoringId === session.id}
              className="flex items-center gap-1 text-xs text-accent hover:text-accent-hover transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
            >
              <FiRotateCcw className={`w-3 h-3 ${restoringId === session.id ? "animate-spin" : ""}`} />
              {restoringId === session.id ? "恢复中..." : "恢复"}
            </button>
            <div className="relative">
              <button
                onClick={(e) => {
                  e.stopPropagation();
                  setExportDropdownId(exportDropdownId === session.id ? null : session.id);
                }}
                className="flex items-center gap-1 text-xs text-text-secondary hover:text-text transition-colors"
              >
                <FiDownload className="w-3 h-3" />
                导出
              </button>
              {exportDropdownId === session.id && (
                <>
                <div className="fixed inset-0 z-[5]" onClick={(e) => { e.stopPropagation(); setExportDropdownId(null); }} />
                <div className="absolute top-full left-0 mt-1 bg-surface border border-border rounded shadow-lg z-10 min-w-[120px]">
                  <button
                    onClick={(e) => {
                      e.stopPropagation();
                      handleExport(session.id, "json");
                      setExportDropdownId(null);
                    }}
                    className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-text hover:bg-surface-hover transition-colors"
                  >
                    <FiFileText className="w-3 h-3" />
                    JSON
                  </button>
                  <button
                    onClick={(e) => {
                      e.stopPropagation();
                      handleExport(session.id, "markdown");
                      setExportDropdownId(null);
                    }}
                    className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-text hover:bg-surface-hover transition-colors"
                  >
                    <FiFileText className="w-3 h-3" />
                    Markdown
                  </button>
                </div>
                </>
              )}
            </div>
            <button
              onClick={(e) => {
                e.stopPropagation();
                handleBranch(session);
              }}
              disabled={branchingId === session.id}
              className="flex items-center gap-1 text-xs text-text-secondary hover:text-text transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
              title="从此会话创建分支"
              aria-label={`分支会话 ${session.title || "未命名会话"}`}
            >
              <FiGitBranch className={`w-3 h-3 ${branchingId === session.id ? "animate-spin" : ""}`} />
              {branchingId === session.id ? "分支中..." : "分支"}
            </button>
            <button
              onClick={(e) => {
                e.stopPropagation();
                handleDeleteRequest(session.id, session.title || "未命名会话");
              }}
              className="flex items-center gap-1 text-xs text-error hover:text-error/80 transition-colors"
            >
              <FiTrash2 className="w-3 h-3" />
              删除
            </button>
          </div>
        </div>
      )}
    </div>
    );
  };

  return (
    <div className="flex flex-col h-full">
      {/* 标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <span className="panel-title">
          会话历史
        </span>
        <button
          onClick={onClose}
          className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
          title="关闭"
        >
          <FiX className="w-4 h-4" />
        </button>
      </div>

      {/* 搜索框 */}
      <div className="px-3 py-2 border-b border-border">
        <div className="relative">
          <FiSearch className="absolute left-2.5 top-1/2 -translate-y-1/2 w-3.5 h-3.5 text-text-tertiary" />
          <input
            type="text"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="搜索会话内容..."
            className="input w-full pl-8 pr-8 py-1.5"
          />
          {searchQuery && (
            <button
              onClick={() => setSearchQuery("")}
              className="absolute right-2 top-1/2 -translate-y-1/2 text-text-tertiary hover:text-text-secondary"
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
          className="flex items-center gap-1 text-xs text-text-secondary hover:text-text transition-colors"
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
              className="bg-surface-active text-xs text-text-secondary border border-border rounded px-1.5 py-1 outline-none focus:border-accent"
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
              className="bg-surface-active text-xs text-text-secondary border border-border rounded px-1.5 py-1 outline-none focus:border-accent"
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
              className="bg-surface-active text-xs text-text-secondary border border-border rounded px-1.5 py-1 outline-none focus:border-accent"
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
      <div className="flex-1 flex flex-col overflow-hidden min-h-0">
        {isLoading && (
          <div className="flex items-center justify-center py-8 text-text-tertiary text-sm">
            加载中...
          </div>
        )}

        {!isLoading && sortedSessions.length === 0 && !isSearchMode && (
          <div className="flex items-center justify-center py-8 text-text-tertiary text-sm">
            暂无历史会话
          </div>
        )}

        {/* 搜索结果计数 */}
        {isSearchMode && (
          <div className="px-3 py-1.5 text-xs text-text-tertiary">
            {isSearching ? "搜索中..." : `${searchResults.length} 条结果`}
          </div>
        )}

        {sortedSessions.length > 0 && (
          <div className="flex-1 min-h-0">
            <Virtuoso
              data={projectGroups}
              itemContent={(_, group) => (
                <div>
                  <div className="px-3 py-1.5 text-2xs font-medium text-warning bg-surface-active/60 border-b border-border/40 flex items-center gap-1.5">
                    <FiFolder className="w-3 h-3 flex-shrink-0" />
                    <span className="truncate" title={`项目：${group.label}`}>
                      {group.label}
                    </span>
                    <span className="text-text-tertiary">({group.sessions.length})</span>
                  </div>
                  {group.sessions.map((session) => renderSessionItem(session))}
                </div>
              )}
              style={{ height: "100%" }}
            />
          </div>
        )}

        {/* 右键菜单（使用 position: fixed） */}
        {contextMenu && (
          <div
            className="fixed bg-surface-secondary border border-border rounded-lg shadow-lg py-1 z-50"
            style={{ left: contextMenu.x, top: contextMenu.y }}
          >
            <button
              onClick={() => {
                handleRestore(contextMenu.session);
                setContextMenu(null);
              }}
              className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-text hover:bg-surface-hover transition-colors"
            >
              <FiRotateCcw className="w-3 h-3" />
              恢复会话
            </button>
            <button
              onClick={() => {
                handleExport(contextMenu.session.id, "json");
                setContextMenu(null);
              }}
              className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-text hover:bg-surface-hover transition-colors"
            >
              <FiDownload className="w-3 h-3" />
              导出为 JSON
            </button>
            <button
              onClick={() => {
                handleExport(contextMenu.session.id, "markdown");
                setContextMenu(null);
              }}
              className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-text hover:bg-surface-hover transition-colors"
            >
              <FiFileText className="w-3 h-3" />
              导出为 Markdown
            </button>
            <button
              onClick={() => {
                handleBranch(contextMenu.session);
                setContextMenu(null);
              }}
              className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-text hover:bg-surface-hover transition-colors"
            >
              <FiGitBranch className="w-3 h-3" />
              从此点分支
            </button>
            <div className="border-t border-border my-1" />
            <button
              onClick={() => {
                handleDeleteRequest(contextMenu.session.id, contextMenu.session.title || "未命名会话");
                setContextMenu(null);
              }}
              className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-error hover:bg-surface-hover transition-colors"
            >
              <FiTrash2 className="w-3 h-3" />
              删除会话
            </button>
          </div>
        )}
      </div>

      {/* 删除确认对话框 */}
      <ConfirmDialog
        open={deleteConfirm.open}
        title="删除会话"
        message={`确定要删除会话「${deleteConfirm.sessionTitle}」吗？此操作不可撤销。`}
        confirmLabel={deletingId ? "删除中..." : "删除"}
        cancelLabel="取消"
        variant="danger"
        confirmDisabled={!!deletingId}
        onConfirm={handleDeleteConfirm}
        onCancel={() => setDeleteConfirm({ open: false, sessionId: "", sessionTitle: "" })}
      />

      {/* 分支错误提示 */}
      {branchError && (
        <div
          className="fixed bottom-4 left-1/2 -translate-x-1/2 bg-error text-white text-xs px-3 py-2 rounded shadow-lg z-50"
          role="alert"
          aria-live="assertive"
        >
          {branchError}
        </div>
      )}
    </div>
  );
}
