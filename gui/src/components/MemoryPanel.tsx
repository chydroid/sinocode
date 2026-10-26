import { useState, useEffect, useCallback, useMemo, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  FiDatabase,
  FiSearch,
  FiPlus,
  FiTrash2,
  FiTag,
  FiRefreshCw,
  FiAlertCircle,
  FiEdit2,
  FiSave,
  FiDownload,
} from "react-icons/fi";
import type { MemoryEntry, MemoryCategory } from "../types";
import { ConfirmDialog } from "./ConfirmDialog";
import { toast } from "./Toast";

interface MemoryPanelProps {
  onClose: () => void;
}

interface MemorySyncStats {
  scannedFiles: number;
  imported: number;
  updated: number;
  unchanged: number;
  skipped: number;
}

// 分类标签颜色 - 使用主题语义色，适配深色/浅色/高对比度主题
const categoryColors: Record<MemoryCategory, string> = {
  project: "bg-info/15 text-info border-info/30",
  checkpoint: "bg-accent/15 text-accent border-accent/30",
  note: "bg-success/15 text-success border-success/30",
  task_progress: "bg-warning/15 text-warning border-warning/30",
  decision: "bg-error/15 text-error border-error/30",
};

// 分类显示名
const categoryNames: Record<MemoryCategory, string> = {
  project: "项目",
  checkpoint: "检查点",
  note: "笔记",
  task_progress: "任务进度",
  decision: "决策",
};

/** 标签输入统一支持中英文逗号、分号与空白分隔，并去重 */
function parseTags(raw: string): string[] {
  const tags = raw
    .split(/[,，;；\s]+/)
    .map((t) => t.trim())
    .filter((t) => t.length > 0);
  return Array.from(new Set(tags));
}

export default function MemoryPanel({ onClose }: MemoryPanelProps) {
  const [entries, setEntries] = useState<MemoryEntry[]>([]);
  const [searchQuery, setSearchQuery] = useState("");
  const [filterCategory, setFilterCategory] = useState<MemoryCategory | "all">("all");
  const [loading, setLoading] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedEntry, setSelectedEntry] = useState<MemoryEntry | null>(null);
  const [showAddForm, setShowAddForm] = useState(false);
  // 新条目表单
  const [newTitle, setNewTitle] = useState("");
  const [newContent, setNewContent] = useState("");
  const [newCategory, setNewCategory] = useState<MemoryCategory>("note");
  const [newTags, setNewTags] = useState("");
  // 编辑现有条目（标题/正文/标签；类别变更需新建后删除）
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editTitle, setEditTitle] = useState("");
  const [editContent, setEditContent] = useState("");
  const [editTags, setEditTags] = useState("");
  const [confirmAction, setConfirmAction] = useState<
    | { type: "delete"; id: string; title: string }
    | null
  >(null);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  // 加载所有记忆
  const loadEntries = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const result = await invoke<MemoryEntry[]>("memory_list", { category: null });
      if (!isMountedRef.current) return;
      setEntries(result || []);
    } catch (e) {
      // 后端可能尚未实现 memory_list 命令，使用空列表作为降级
      console.warn("加载记忆失败:", e);
      toast("warning", `加载记忆失败：${String(e)}`);
      if (!isMountedRef.current) return;
      setEntries([]);
      setError(`加载记忆失败：${String(e)}`);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    loadEntries();
  }, [loadEntries]);

  // 搜索记忆
  const handleSearch = useCallback(async () => {
    if (!searchQuery.trim()) {
      await loadEntries();
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const result = await invoke<MemoryEntry[]>("memory_search", { query: searchQuery });
      if (!isMountedRef.current) return;
      setEntries(result || []);
    } catch (e) {
      console.warn("搜索记忆失败:", e);
      if (!isMountedRef.current) return;
      setError(`搜索失败：${String(e)}`);
      setEntries([]);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, [searchQuery, loadEntries]);

  // 刷新当前视图：有搜索词时保持搜索结果，否则重新加载全部
  const reloadCurrentView = useCallback(async () => {
    if (searchQuery.trim()) {
      await handleSearch();
    } else {
      await loadEntries();
    }
  }, [searchQuery, handleSearch, loadEntries]);

  // 添加新条目
  const handleAdd = useCallback(async () => {
    if (!newTitle.trim() || !newContent.trim()) {
      return;
    }
    setLoading(true);
    setError(null);
    try {
      await invoke("memory_add", {
        category: newCategory,
        title: newTitle,
        content: newContent,
        tags: parseTags(newTags),
      });
      if (!isMountedRef.current) return;
      setNewTitle("");
      setNewContent("");
      setNewTags("");
      setShowAddForm(false);
      toast("success", "记忆已添加", 2000);
      await reloadCurrentView();
    } catch (e) {
      if (!isMountedRef.current) return;
      setError(`添加失败：${String(e)}`);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, [newTitle, newContent, newCategory, newTags, reloadCurrentView]);

  // 进入编辑
  const startEdit = useCallback((entry: MemoryEntry) => {
    setEditingId(entry.id);
    setEditTitle(entry.title);
    setEditContent(entry.content);
    setEditTags(entry.tags.join(", "));
  }, []);

  const cancelEdit = useCallback(() => {
    setEditingId(null);
  }, []);

  // 保存编辑
  const handleSaveEdit = useCallback(async () => {
    if (!editingId) return;
    if (!editTitle.trim() || !editContent.trim()) {
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const updated = await invoke<MemoryEntry>("memory_update", {
        id: editingId,
        title: editTitle,
        content: editContent,
        tags: parseTags(editTags),
      });
      if (!isMountedRef.current) return;
      setEditingId(null);
      setSelectedEntry(updated);
      toast("success", "记忆已更新", 2000);
      await reloadCurrentView();
    } catch (e) {
      if (!isMountedRef.current) return;
      setError(`更新失败：${String(e)}`);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, [editingId, editTitle, editContent, editTags, reloadCurrentView]);

  // 删除条目
  const handleDelete = useCallback((id: string, title: string) => {
    setConfirmAction({ type: "delete", id, title });
  }, []);

  const executeDelete = useCallback(async () => {
    if (!confirmAction) return;
    const { id } = confirmAction;
    setConfirmAction(null);
    setLoading(true);
    try {
      await invoke("memory_delete", { id });
      if (!isMountedRef.current) return;
      if (selectedEntry?.id === id) {
        setSelectedEntry(null);
      }
      if (editingId === id) {
        setEditingId(null);
      }
      toast("success", "记忆已删除", 2000);
      await reloadCurrentView();
    } catch (e) {
      if (!isMountedRef.current) return;
      setError(`删除失败：${String(e)}`);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, [confirmAction, selectedEntry, editingId, reloadCurrentView]);

  // 从 Markdown 反向同步（手工编辑 MEMORY.md / notes.md 后使用）
  const handleSync = useCallback(async () => {
    if (syncing) return;
    setSyncing(true);
    setError(null);
    try {
      const stats = await invoke<MemorySyncStats>("memory_sync_from_markdown");
      if (!isMountedRef.current) return;
      toast(
        "success",
        `已从 Markdown 同步：新增 ${stats.imported}，更新 ${stats.updated}，未变 ${stats.unchanged}`,
        3500
      );
      await reloadCurrentView();
    } catch (e) {
      if (!isMountedRef.current) return;
      setError(`从 Markdown 同步失败：${String(e)}`);
      toast("error", `同步失败：${String(e)}`, 4000);
    } finally {
      if (isMountedRef.current) {
        setSyncing(false);
      }
    }
  }, [syncing, reloadCurrentView]);

  // 过滤显示的条目
  const filteredEntries = useMemo(
    () =>
      filterCategory === "all"
        ? entries
        : entries.filter((e) => e.category === filterCategory),
    [entries, filterCategory]
  );

  // 格式化日期
  const formatDate = (iso: string): string => {
    try {
      const d = new Date(iso);
      if (Number.isNaN(d.getTime())) return iso;
      return d.toLocaleString("zh-CN", {
        year: "numeric",
        month: "2-digit",
        day: "2-digit",
        hour: "2-digit",
        minute: "2-digit",
      });
    } catch {
      return iso;
    }
  };

  return (
    <div className="flex flex-col h-full bg-surface-secondary">
      {/* 顶部标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <div className="flex items-center gap-2">
          <FiDatabase className="w-4 h-4 text-accent" />
          <span className="text-sm font-medium text-text">持久化记忆</span>
          <span className="text-xs text-text-tertiary">
            ({filteredEntries.length}/{entries.length})
          </span>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={handleSync}
            disabled={syncing || loading}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors disabled:opacity-50"
            title="从 Markdown 同步（手工编辑 .sinocode/memory/MEMORY.md 后使用）"
            aria-label="从 Markdown 同步记忆"
          >
            <FiDownload className={`w-3.5 h-3.5 ${syncing ? "animate-pulse" : ""}`} />
          </button>
          <button
            onClick={reloadCurrentView}
            disabled={loading}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors disabled:opacity-50"
            title="刷新"
            aria-label="刷新记忆列表"
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={() => setShowAddForm(!showAddForm)}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            title="添加记忆"
            aria-label="添加记忆"
          >
            <FiPlus className="w-3.5 h-3.5" />
          </button>
          <button
            onClick={onClose}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            title="关闭"
            aria-label="关闭记忆面板"
          >
            ✕
          </button>
        </div>
      </div>

      {/* 搜索栏 */}
      <div className="px-3 py-2 border-b border-border">
        <div className="flex gap-1">
          <div className="flex-1 flex items-center gap-2 px-2 py-1 bg-surface rounded border border-border focus-within:border-accent">
            <FiSearch className="w-3.5 h-3.5 text-text-tertiary" />
            <input
              type="text"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && handleSearch()}
              placeholder="搜索记忆..."
              className="flex-1 bg-transparent text-sm text-text outline-none placeholder:text-text-tertiary"
            />
          </div>
          <button
            onClick={handleSearch}
            disabled={loading}
            className="px-2 py-1 text-xs rounded bg-accent text-white hover:bg-accent-hover transition-colors disabled:opacity-50"
          >
            搜索
          </button>
        </div>
        {/* 分类筛选 */}
        <div className="flex gap-1 mt-2 flex-wrap">
          <button
            onClick={() => setFilterCategory("all")}
            className={`px-2 py-0.5 text-xs rounded border transition-colors ${
              filterCategory === "all"
                ? "bg-accent text-white border-accent"
                : "border-border text-text-secondary hover:bg-surface-hover"
            }`}
          >
            全部
          </button>
          {(Object.keys(categoryNames) as MemoryCategory[]).map((cat) => (
            <button
              key={cat}
              onClick={() => setFilterCategory(cat)}
              className={`px-2 py-0.5 text-xs rounded border transition-colors ${
                filterCategory === cat
                  ? categoryColors[cat]
                  : "border-border text-text-secondary hover:bg-surface-hover"
              }`}
            >
              {categoryNames[cat]}
            </button>
          ))}
        </div>
      </div>

      {/* 添加表单 */}
      {showAddForm && (
        <div className="px-3 py-2 border-b border-border bg-surface">
          <input
            type="text"
            value={newTitle}
            onChange={(e) => setNewTitle(e.target.value)}
            placeholder="标题"
            className="w-full px-2 py-1 mb-1 text-sm bg-surface-secondary text-text rounded border border-border focus:border-accent outline-none"
          />
          <textarea
            value={newContent}
            onChange={(e) => setNewContent(e.target.value)}
            placeholder="内容..."
            rows={3}
            className="w-full px-2 py-1 mb-1 text-sm bg-surface-secondary text-text rounded border border-border focus:border-accent outline-none resize-none"
          />
          <div className="flex gap-1 mb-1">
            <select
              value={newCategory}
              onChange={(e) => setNewCategory(e.target.value as MemoryCategory)}
              className="px-2 py-1 text-xs bg-surface-secondary text-text rounded border border-border outline-none"
            >
              {(Object.keys(categoryNames) as MemoryCategory[]).map((cat) => (
                <option key={cat} value={cat}>
                  {categoryNames[cat]}
                </option>
              ))}
            </select>
            <input
              type="text"
              value={newTags}
              onChange={(e) => setNewTags(e.target.value)}
              placeholder="标签(逗号分隔)"
              className="flex-1 px-2 py-1 text-xs bg-surface-secondary text-text rounded border border-border outline-none"
            />
          </div>
          <div className="flex gap-1 justify-end">
            <button
              onClick={() => setShowAddForm(false)}
              className="px-2 py-0.5 text-xs rounded text-text-secondary hover:bg-surface-hover"
            >
              取消
            </button>
            <button
              onClick={handleAdd}
              disabled={!newTitle.trim() || !newContent.trim() || loading}
              className="px-2 py-0.5 text-xs rounded bg-accent text-white hover:bg-accent-hover disabled:opacity-50"
            >
              添加
            </button>
          </div>
        </div>
      )}

      {/* 错误提示 */}
      {error && (
        <div className="px-3 py-2 border-b border-border bg-error/10 text-error text-xs flex items-center gap-2">
          <FiAlertCircle className="w-3.5 h-3.5 flex-shrink-0" />
          <span className="flex-1 truncate">{error}</span>
          <button onClick={() => setError(null)} className="text-error hover:underline">
            ✕
          </button>
        </div>
      )}

      {/* 条目列表 */}
      <div className="flex-1 overflow-auto">
        {filteredEntries.length === 0 && !loading ? (
          <div className="flex flex-col items-center justify-center h-full text-text-tertiary">
            <FiDatabase className="w-8 h-8 mb-2 opacity-50" />
            <span className="text-xs">
              {searchQuery
                ? "无搜索结果"
                : filterCategory !== "all"
                  ? "该分类暂无记忆条目"
                  : "暂无记忆条目"}
            </span>
          </div>
        ) : (
          <ul className="divide-y divide-border">
            {filteredEntries.map((entry) => (
              <li
                key={entry.id}
                onClick={() => setSelectedEntry(entry)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    setSelectedEntry(entry);
                  }
                }}
                tabIndex={0}
                role="button"
                className={`px-3 py-2 cursor-pointer transition-colors ${
                  selectedEntry?.id === entry.id
                    ? "bg-surface-active"
                    : "hover:bg-surface-hover"
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="flex-1 min-w-0">
                    <div className="flex items-center gap-1.5 mb-0.5">
                      <span
                        className={`px-1.5 py-0.5 text-2xs rounded border ${categoryColors[entry.category]}`}
                      >
                        {categoryNames[entry.category]}
                      </span>
                      <span className="text-sm font-medium text-text truncate">
                        {entry.title}
                      </span>
                    </div>
                    <p className="text-xs text-text-secondary line-clamp-2">
                      {entry.content}
                    </p>
                    <div className="flex items-center gap-2 mt-1">
                      <span
                        className="text-2xs text-text-tertiary"
                        title={
                          entry.updated_at !== entry.created_at
                            ? `创建于 ${formatDate(entry.created_at)}`
                            : undefined
                        }
                      >
                        {formatDate(entry.updated_at)}
                      </span>
                      {entry.tags.length > 0 && (
                        <div className="flex items-center gap-0.5">
                          <FiTag className="w-2.5 h-2.5 text-text-tertiary" />
                          {entry.tags.slice(0, 3).map((tag) => (
                            <span key={tag} className="text-2xs text-text-tertiary">
                              #{tag}
                            </span>
                          ))}
                          {entry.tags.length > 3 && (
                            <span className="text-2xs text-text-tertiary">
                              +{entry.tags.length - 3}
                            </span>
                          )}
                        </div>
                      )}
                      {entry.reference_count > 0 && (
                        <span className="text-2xs text-accent">
                          引用 {entry.reference_count} 次
                        </span>
                      )}
                    </div>
                  </div>
                  <div className="flex items-center gap-0.5">
                    <button
                      onClick={(e) => {
                        e.stopPropagation();
                        setSelectedEntry(entry);
                        startEdit(entry);
                      }}
                      className="p-1 text-text-tertiary hover:text-accent transition-colors"
                      title="编辑"
                      aria-label={`编辑记忆：${entry.title}`}
                    >
                      <FiEdit2 className="w-3 h-3" />
                    </button>
                    <button
                      onClick={(e) => {
                        e.stopPropagation();
                        handleDelete(entry.id, entry.title);
                      }}
                      className="p-1 text-text-tertiary hover:text-error transition-colors"
                      title="删除"
                      aria-label={`删除记忆：${entry.title}`}
                    >
                      <FiTrash2 className="w-3 h-3" />
                    </button>
                  </div>
                </div>
              </li>
            ))}
          </ul>
        )}
      </div>

      {/* 详情 / 编辑（底部展开） */}
      {selectedEntry && (
        <div className="border-t border-border bg-surface p-3 max-h-80 overflow-auto">
          {editingId === selectedEntry.id ? (
            <>
              <div className="flex items-center justify-between mb-1">
                <span className="text-sm font-medium text-text">编辑记忆</span>
                <button
                  onClick={cancelEdit}
                  className="text-text-tertiary hover:text-text"
                >
                  ✕
                </button>
              </div>
              <input
                type="text"
                value={editTitle}
                onChange={(e) => setEditTitle(e.target.value)}
                placeholder="标题"
                className="w-full px-2 py-1 mb-1 text-sm bg-surface-secondary text-text rounded border border-border focus:border-accent outline-none"
              />
              <textarea
                value={editContent}
                onChange={(e) => setEditContent(e.target.value)}
                rows={5}
                placeholder="内容..."
                className="w-full px-2 py-1 mb-1 text-sm bg-surface-secondary text-text rounded border border-border focus:border-accent outline-none resize-y"
              />
              <input
                type="text"
                value={editTags}
                onChange={(e) => setEditTags(e.target.value)}
                placeholder="标签(逗号分隔)"
                className="w-full px-2 py-1 mb-1 text-xs bg-surface-secondary text-text rounded border border-border outline-none"
              />
              <div className="flex justify-end gap-1">
                <button
                  onClick={cancelEdit}
                  className="px-2 py-0.5 text-xs rounded text-text-secondary hover:bg-surface-hover"
                >
                  取消
                </button>
                <button
                  onClick={handleSaveEdit}
                  disabled={!editTitle.trim() || !editContent.trim() || loading}
                  className="inline-flex items-center gap-1 px-2 py-0.5 text-xs rounded bg-accent text-white hover:bg-accent-hover disabled:opacity-50"
                >
                  <FiSave className="w-3 h-3" />
                  保存
                </button>
              </div>
            </>
          ) : (
            <>
              <div className="flex items-center justify-between mb-1">
                <span className="text-sm font-medium text-text">
                  {selectedEntry.title}
                </span>
                <div className="flex items-center gap-1">
                  <button
                    onClick={() => startEdit(selectedEntry)}
                    className="inline-flex items-center gap-1 px-1.5 py-0.5 text-2xs rounded text-text-secondary hover:bg-surface-hover hover:text-text"
                    title="编辑"
                  >
                    <FiEdit2 className="w-3 h-3" />
                    编辑
                  </button>
                  <button
                    onClick={() => setSelectedEntry(null)}
                    className="text-text-tertiary hover:text-text"
                  >
                    ✕
                  </button>
                </div>
              </div>
              <div className="text-xs text-text-tertiary mb-2">
                {categoryNames[selectedEntry.category]} ·{" "}
                {formatDate(selectedEntry.created_at)}
                {selectedEntry.updated_at !== selectedEntry.created_at &&
                  ` · 更新于 ${formatDate(selectedEntry.updated_at)}`}
                {selectedEntry.reference_count > 0 &&
                  ` · 引用 ${selectedEntry.reference_count} 次`}
              </div>
              <pre className="text-xs text-text whitespace-pre-wrap break-words">
                {selectedEntry.content}
              </pre>
              {selectedEntry.tags.length > 0 && (
                <div className="flex gap-1 mt-2 flex-wrap">
                  {selectedEntry.tags.map((tag) => (
                    <span
                      key={tag}
                      className="px-1.5 py-0.5 text-2xs rounded bg-surface-hover text-text-secondary"
                    >
                      #{tag}
                    </span>
                  ))}
                </div>
              )}
            </>
          )}
        </div>
      )}

      <ConfirmDialog
        open={!!confirmAction}
        title="确认删除记忆"
        message={
          confirmAction
            ? `确定删除记忆 "${confirmAction.title}" 吗？此操作不可恢复。`
            : ""
        }
        confirmLabel="删除"
        cancelLabel="取消"
        variant="danger"
        onConfirm={executeDelete}
        onCancel={() => setConfirmAction(null)}
      />
    </div>
  );
}
