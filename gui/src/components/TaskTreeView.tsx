import { useState, useEffect, useCallback, useMemo, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { toast } from "./Toast";
import { accessibleClick } from "../utils/a11y";
import {
  FiList,
  FiPlus,
  FiRefreshCw,
  FiAlertCircle,
  FiChevronRight,
  FiChevronDown,
  FiCircle,
  FiLoader,
  FiCheckCircle,
  FiXCircle,
} from "react-icons/fi";
import type { TaskNode, TaskStatus, TaskPriority } from "../types";

interface TaskTreeViewProps {
  onClose: () => void;
}

// 任务状态图标和颜色
function StatusIcon({ status }: { status: TaskStatus }) {
  switch (status) {
    case "pending":
      return <FiCircle className="w-3.5 h-3.5 text-text-tertiary" />;
    case "in_progress":
      return <FiLoader className="w-3.5 h-3.5 text-info animate-spin" />;
    case "completed":
      return <FiCheckCircle className="w-3.5 h-3.5 text-success" />;
    case "cancelled":
      return <FiXCircle className="w-3.5 h-3.5 text-text-tertiary" />;
    default:
      return <FiCircle className="w-3.5 h-3.5 text-text-tertiary" />;
  }
}

// 优先级颜色
const priorityColors: Record<TaskPriority, string> = {
  low: "text-text-tertiary",
  medium: "text-info",
  high: "text-warning",
  critical: "text-error",
};

const priorityLabels: Record<TaskPriority, string> = {
  low: "低",
  medium: "中",
  high: "高",
  critical: "紧急",
};

// 递归渲染任务节点
function TaskNodeItem({
  node,
  depth,
  onToggleStatus,
}: {
  node: TaskNode;
  depth: number;
  onToggleStatus: (id: string) => void;
}) {
  const [expanded, setExpanded] = useState(true);
  const hasChildren = node.children.length > 0;

  return (
    <li>
      <div
        className="flex items-center gap-1.5 px-2 py-1 hover:bg-surface-hover cursor-pointer rounded"
        style={{ paddingLeft: `${depth * 16 + 8}px` }}
        {...accessibleClick(() => onToggleStatus(node.id))}
      >
        {/* 展开/折叠按钮 */}
        {hasChildren ? (
          <button
            onClick={(e) => {
              e.stopPropagation();
              setExpanded(!expanded);
            }}
            className="p-0.5 text-text-tertiary hover:text-text"
          >
            {expanded ? (
              <FiChevronDown className="w-3 h-3" />
            ) : (
              <FiChevronRight className="w-3 h-3" />
            )}
          </button>
        ) : (
          <span className="w-4" />
        )}
        {/* 状态图标 */}
        <StatusIcon status={node.status} />
        {/* 任务 ID */}
        <span className="text-xs font-mono text-text-tertiary">
          {node.id}
        </span>
        {/* 任务标题 */}
        <span
          className={`text-sm flex-1 truncate ${
            node.status === "completed"
              ? "line-through text-text-tertiary"
              : node.status === "cancelled"
              ? "line-through text-text-tertiary"
              : "text-text"
          }`}
        >
          {node.title}
        </span>
        {/* 优先级标记 */}
        <span className={`text-[10px] ${priorityColors[node.priority]}`}>
          {priorityLabels[node.priority]}
        </span>
      </div>
      {/* 子任务 */}
      {expanded && hasChildren && (
        <ul>
          {node.children.map((child) => (
            <TaskNodeItem
              key={child.id}
              node={child}
              depth={depth + 1}
              onToggleStatus={onToggleStatus}
            />
          ))}
        </ul>
      )}
    </li>
  );
}

export default function TaskTreeView({ onClose }: TaskTreeViewProps) {
  const [roots, setRoots] = useState<TaskNode[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showAddForm, setShowAddForm] = useState(false);
  const [newTaskTitle, setNewTaskTitle] = useState("");
  const [newTaskDescription, setNewTaskDescription] = useState("");
  const [newTaskParent, setNewTaskParent] = useState<string>("");
  const [newTaskPriority, setNewTaskPriority] = useState<TaskPriority>("medium");

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  // 加载任务树
  const loadTasks = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const result = await invoke<TaskNode[]>("task_tree_list");
      if (!isMountedRef.current) return;
      setRoots(result || []);
    } catch (e) {
      // 后端可能尚未实现，使用空列表作为降级
      console.warn("加载任务树失败:", e);
      toast("warning", `加载任务树失败：${String(e)}`);
      if (!isMountedRef.current) return;
      setRoots([]);
      setError(`加载任务树失败：${String(e)}`);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    loadTasks();
  }, [loadTasks]);

  // R20-FE-005: 监听 agent-event 事件，自动刷新任务树（工具调用完成后任务状态可能变更）
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let debounceTimer: ReturnType<typeof setTimeout> | null = null;
    (async () => {
      try {
        unlisten = await listen<{ event_type: string }>("agent-event", (event) => {
          const eventType = event.payload?.event_type;
          // 工具调用完成或推理完成时刷新任务树
          if (eventType === "tool_call_finished" || eventType === "done" || eventType === "inference_complete") {
            // 防抖：连续事件只刷新一次
            if (debounceTimer) clearTimeout(debounceTimer);
            debounceTimer = setTimeout(() => {
              debounceTimer = null;
              if (isMountedRef.current) loadTasks();
            }, 500);
          }
        });
      } catch {
        // 监听失败不影响功能
      }
    })();
    return () => {
      unlisten?.();
      if (debounceTimer) clearTimeout(debounceTimer);
    };
  }, [loadTasks]);

  // 添加任务
  const handleAddTask = useCallback(async () => {
    if (!newTaskTitle.trim()) return;
    setLoading(true);
    setError(null);
    try {
      await invoke("task_tree_add", {
        parentId: newTaskParent || null,
        title: newTaskTitle,
        description: newTaskDescription,
        priority: newTaskPriority,
      });
      setNewTaskTitle("");
      setNewTaskDescription("");
      setNewTaskParent("");
      setShowAddForm(false);
      await loadTasks();
    } catch (e) {
      setError(`添加任务失败：${String(e)}`);
    } finally {
      setLoading(false);
    }
  }, [newTaskTitle, newTaskDescription, newTaskParent, newTaskPriority, loadTasks]);

  // 切换任务状态
  const handleToggleStatus = useCallback(
    async (id: string) => {
      setLoading(true);
      try {
        await invoke("task_tree_toggle_status", { id });
        await loadTasks();
      } catch (e) {
        setError(`切换状态失败：${String(e)}`);
      } finally {
        // R8.3h: 防止组件卸载后 setState
        if (isMountedRef.current) setLoading(false);
      }
    }, [loadTasks]
  );

  // 统计信息
  const stats = useMemo(() => {
    let total = 0;
    let completed = 0;
    let inProgress = 0;
    const countNode = (node: TaskNode) => {
      total += 1;
      if (node.status === "completed") completed += 1;
      else if (node.status === "in_progress") inProgress += 1;
      node.children.forEach(countNode);
    };
    roots.forEach(countNode);
    const rate = total > 0 ? Math.round((completed / total) * 100) : 0;
    return { total, completed, inProgress, rate };
  }, [roots]);

  // 收集所有任务 ID（用于父任务选择器）
  const allTaskIds = useMemo(() => {
    const ids: { id: string; title: string; depth: number }[] = [];
    const collect = (node: TaskNode, depth: number) => {
      ids.push({ id: node.id, title: node.title, depth });
      node.children.forEach((c) => collect(c, depth + 1));
    };
    roots.forEach((r) => collect(r, 0));
    return ids;
  }, [roots]);

  return (
    <div className="flex flex-col h-full bg-surface-secondary">
      {/* 顶部标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <div className="flex items-center gap-2">
          <FiList className="w-4 h-4 text-accent" />
          <span className="text-sm font-medium text-text">任务树</span>
          <span className="text-xs text-text-tertiary">
            ({stats.completed}/{stats.total})
          </span>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={loadTasks}
            disabled={loading}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors disabled:opacity-50"
            title="刷新"
            aria-label="刷新任务树"
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={() => setShowAddForm(!showAddForm)}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            title="添加任务"
            aria-label="添加任务"
          >
            <FiPlus className="w-3.5 h-3.5" />
          </button>
          <button
            onClick={onClose}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            title="关闭"
            aria-label="关闭任务树面板"
          >
            ✕
          </button>
        </div>
      </div>

      {/* 进度条 */}
      <div className="px-3 py-2 border-b border-border">
        <div className="flex items-center justify-between text-xs text-text-secondary mb-1">
          <span>总体进度</span>
          <span>
            {stats.completed}/{stats.total} · {stats.rate}%
          </span>
        </div>
        <div className="h-1.5 bg-surface rounded-full overflow-hidden">
          <div
            className="h-full bg-success transition-all duration-300"
            style={{ width: `${stats.rate}%` }}
          />
        </div>
        {stats.inProgress > 0 && (
          <div className="text-[10px] text-info mt-1">
            {stats.inProgress} 个任务进行中
          </div>
        )}
      </div>

      {/* 添加表单 */}
      {showAddForm && (
        <div className="px-3 py-2 border-b border-border bg-surface">
          <input
            type="text"
            value={newTaskTitle}
            onChange={(e) => setNewTaskTitle(e.target.value)}
            placeholder="任务标题"
            className="w-full px-2 py-1 mb-1 text-sm bg-surface-secondary text-text rounded border border-border focus:border-accent outline-none"
          />
          <textarea
            value={newTaskDescription}
            onChange={(e) => setNewTaskDescription(e.target.value)}
            placeholder="任务描述（可选）"
            rows={2}
            className="w-full px-2 py-1 mb-1 text-sm bg-surface-secondary text-text rounded border border-border focus:border-accent outline-none resize-none"
          />
          <div className="flex gap-1 mb-1">
            <select
              value={newTaskParent}
              onChange={(e) => setNewTaskParent(e.target.value)}
              className="flex-1 px-2 py-1 text-xs bg-surface-secondary text-text rounded border border-border outline-none"
            >
              <option value="">作为根任务</option>
              {allTaskIds.map((t) => (
                <option key={t.id} value={t.id}>
                  {"  ".repeat(t.depth)}↳ {t.id}: {t.title}
                </option>
              ))}
            </select>
            <select
              value={newTaskPriority}
              onChange={(e) => setNewTaskPriority(e.target.value as TaskPriority)}
              className="px-2 py-1 text-xs bg-surface-secondary text-text rounded border border-border outline-none"
            >
              <option value="low">低</option>
              <option value="medium">中</option>
              <option value="high">高</option>
              <option value="critical">紧急</option>
            </select>
          </div>
          <div className="flex gap-1 justify-end">
            <button
              onClick={() => setShowAddForm(false)}
              className="px-2 py-0.5 text-xs rounded text-text-secondary hover:bg-surface-hover"
            >
              取消
            </button>
            <button
              onClick={handleAddTask}
              disabled={!newTaskTitle.trim() || loading}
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

      {/* 任务列表 */}
      <div className="flex-1 overflow-auto">
        {roots.length === 0 && !loading ? (
          <div className="flex flex-col items-center justify-center h-full text-text-tertiary">
            <FiList className="w-8 h-8 mb-2 opacity-50" />
            <span className="text-xs">暂无任务</span>
            <button
              onClick={() => setShowAddForm(true)}
              className="mt-2 text-xs text-accent hover:underline"
            >
              + 添加第一个任务
            </button>
          </div>
        ) : (
          <ul className="py-1">
            {roots.map((root) => (
              <TaskNodeItem
                key={root.id}
                node={root}
                depth={0}
                onToggleStatus={handleToggleStatus}
              />
            ))}
          </ul>
        )}
      </div>

      {/* 底部提示 */}
      <div className="px-3 py-1.5 border-t border-border text-[10px] text-text-tertiary">
        点击任务可切换状态 · 借鉴 MiMo-Code 树形任务系统
      </div>
    </div>
  );
}
