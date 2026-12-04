import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  FiClock,
  FiX,
  FiRefreshCw,
  FiPlus,
  FiTrash2,
  FiPower,
} from "react-icons/fi";

/**
 * 定时任务面板（对标 DSH host-owned tasks，GUI 侧管理面）。
 *
 * 数据来源：Tauri 命令 `list_scheduled_tasks`（用户级持久化任务表
 * `~/.sinocode/scheduled_tasks.json`，跨 GUI/TUI/REPL 共享）。到点触发由宿主
 * 感知版常驻调度器统一投递（抢到触发锁的那个宿主 `tick`），本面板只读展示 +
 * 提供新建 / 启停 / 改名改载荷 / 删除。
 * 实时更新：监听 `scheduled-task-triggered` 事件（触发后任务 nextRun 已重排，
 * 刷新一次看新时刻）；外加 10s 轮询兜底（别的宿主登记的任务靠轮询同步进来）。
 */

interface ScheduledTask {
  id: string;
  name: string;
  /** 调度模式序列化串，形如 cron 表达式的 JSON 表示 */
  schedule: string;
  command: string;
  args: string | null;
  enabled: boolean;
  lastRun: string | null;
  nextRun: string | null;
  runCount: number;
  createdAt: string;
  /** 到点是否在新会话执行 */
  newSession?: boolean;
}

interface SchedulerStatus {
  isTriggerHost: boolean;
  hasStorage: boolean;
  storagePath: string | null;
}

type TaskKind = "cron" | "interval" | "once";

function scheduleSummary(scheduleJson: string): string {
  try {
    const s = JSON.parse(scheduleJson);
    switch (s.type) {
      case "cron":
        return `cron ${s.expression}`;
      case "interval":
        return `间隔 ${s.description}`;
      case "once":
        return `一次性（延迟 ${s.delay_seconds}s）`;
      default:
        return scheduleJson;
    }
  } catch {
    return scheduleJson;
  }
}

function fmtTime(rfc3339: string | null | undefined): string {
  if (!rfc3339) return "—";
  const d = new Date(rfc3339);
  if (Number.isNaN(d.getTime())) return rfc3339;
  return d.toLocaleString();
}

interface SchedulePanelProps {
  onClose: () => void;
}

export default function SchedulePanel({ onClose }: SchedulePanelProps) {
  const [tasks, setTasks] = useState<ScheduledTask[]>([]);
  const [status, setStatus] = useState<SchedulerStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 新建表单
  const [showForm, setShowForm] = useState(false);
  const [formName, setFormName] = useState("");
  const [formKind, setFormKind] = useState<TaskKind>("interval");
  const [formNewSession, setFormNewSession] = useState(false);
  const [formExpr, setFormExpr] = useState(""); // cron 表达式 / interval 串 / once 秒数
  const [formCommand, setFormCommand] = useState("");

  // 编辑（改名 / 改载荷）
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editName, setEditName] = useState("");
  const [editCommand, setEditCommand] = useState("");

  const isMountedRef = useRef(true);
  const isRefreshingRef = useRef(false);

  const refresh = useCallback(async () => {
    if (isRefreshingRef.current) return;
    isRefreshingRef.current = true;
    setLoading(true);
    setError(null);
    try {
      const [list, st] = await Promise.all([
        invoke<ScheduledTask[]>("list_scheduled_tasks"),
        invoke<SchedulerStatus>("get_scheduler_status"),
      ]);
      if (isMountedRef.current) {
        setTasks(Array.isArray(list) ? list : []);
        setStatus(st);
      }
    } catch (e) {
      if (isMountedRef.current) setError(String(e));
    } finally {
      if (isMountedRef.current) setLoading(false);
      isRefreshingRef.current = false;
    }
  }, []);

  // 初次加载 + 10s 轮询兜底（别的宿主登记的任务靠这里同步进来）
  useEffect(() => {
    isMountedRef.current = true;
    refresh();
    const timer = setInterval(() => {
      if (isMountedRef.current) refresh();
    }, 10000);
    return () => {
      isMountedRef.current = false;
      clearInterval(timer);
    };
  }, [refresh]);

  // 事件驱动刷新：到点触发后 nextRun 已重排，刷一次看新时刻
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let disposed = false;
    const setup = async () => {
      try {
        unlisten = await listen("scheduled-task-triggered", () => {
          if (disposed || !isMountedRef.current) return;
          refresh();
        });
      } catch {
        /* 非 Tauri 环境忽略 */
      }
      if (disposed && unlisten) unlisten();
    };
    setup();
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [refresh]);

  const closeForm = () => {
    setShowForm(false);
    setFormName("");
    setFormExpr("");
    setFormCommand("");
    setFormKind("interval");
    setFormNewSession(false);
  };

  const submitCreate = async () => {
    setError(null);
    try {
      let id: string;
      if (formKind === "cron") {
        id = await invoke("create_cron_task", {
          name: formName || "未命名任务",
          expression: formExpr,
          command: formCommand,
          args: null,
          newSession: formNewSession,
        });
      } else if (formKind === "interval") {
        id = await invoke("create_interval_task", {
          name: formName || "未命名任务",
          interval: formExpr,
          command: formCommand,
          args: null,
          newSession: formNewSession,
        });
      } else {
        const seconds = Math.max(1, Number(formExpr) || 0);
        id = await invoke("create_once_task", {
          name: formName || "未命名任务",
          delaySeconds: seconds,
          command: formCommand,
          args: null,
          newSession: formNewSession,
        });
      }
      void id;
      closeForm();
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const startEdit = (task: ScheduledTask) => {
    setEditingId(task.id);
    setEditName(task.name);
    setEditCommand(task.command);
  };

  const saveEdit = async (id: string) => {
    setError(null);
    try {
      await invoke("update_scheduled_task", {
        taskId: id,
        name: editName,
        command: editCommand,
        enabled: null,
      });
      setEditingId(null);
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const toggleTask = async (id: string) => {
    setError(null);
    try {
      await invoke("toggle_scheduled_task", { taskId: id });
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const removeTask = async (id: string) => {
    setError(null);
    try {
      await invoke("remove_scheduled_task", { taskId: id });
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const enabledCount = tasks.filter((t) => t.enabled).length;

  return (
    <div className="flex flex-col h-full bg-surface-secondary">
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <div className="flex items-center gap-2">
          <FiClock className="w-4 h-4 text-accent" />
          <span className="text-sm font-medium text-text">定时任务</span>
          <span className="text-xs text-text-tertiary">
            {tasks.length} 个任务{enabledCount > 0 ? ` · ${enabledCount} 启用` : ""}
          </span>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={() => setShowForm((v) => !v)}
            className="p-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
            title="新建任务"
            aria-label="新建任务"
          >
            <FiPlus className="w-3.5 h-3.5" />
          </button>
          <button
            onClick={refresh}
            disabled={loading}
            className="p-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors disabled:opacity-50"
            title="刷新"
            aria-label="刷新定时任务"
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={onClose}
            className="p-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
            title="关闭"
            aria-label="关闭定时任务面板"
          >
            <FiX className="w-4 h-4" />
          </button>
        </div>
      </div>

      {status && (
        <div className="px-3 py-1.5 border-b border-border text-2xs text-text-tertiary flex items-center gap-3">
          <span>{status.hasStorage ? `落盘 ${status.storagePath ?? "（未知路径）"}` : "未落盘（home 不可用）"}</span>
          <span className={status.isTriggerHost ? "text-accent" : ""}>
            {status.isTriggerHost ? "本进程触发" : "跟随触发宿主"}
          </span>
        </div>
      )}

      {error && (
        <div className="px-3 py-2 text-xs text-error bg-error/10 border-b border-error/20">
          {error}
        </div>
      )}

      {showForm && (
        <div className="px-3 py-2 border-b border-border flex flex-col gap-2">
          <div className="flex gap-2">
            <input
              value={formName}
              onChange={(e) => setFormName(e.target.value)}
              placeholder="任务名（可选）"
              className="flex-1 px-2 py-1 text-xs bg-surface border border-border rounded text-text placeholder:text-text-tertiary focus:outline-none focus:border-accent"
            />
            <select
              value={formKind}
              onChange={(e) => setFormKind(e.target.value as TaskKind)}
              className="px-2 py-1 text-xs bg-surface border border-border rounded text-text focus:outline-none focus:border-accent"
            >
              <option value="interval">固定间隔</option>
              <option value="cron">按计划执行（Cron）</option>
              <option value="once">一次性延迟</option>
            </select>
          </div>
          <input
            value={formExpr}
            onChange={(e) => setFormExpr(e.target.value)}
            placeholder={
              formKind === "cron"
                ? "计划表达式：分 时 日 月 星期，如 0 9 * * 1-5"
                : formKind === "interval"
                  ? "间隔，如 30s / 5m / 1h"
                  : "延迟秒数，如 60"
            }
            className="px-2 py-1 text-xs bg-surface border border-border rounded text-text placeholder:text-text-tertiary focus:outline-none focus:border-accent"
          />
          {formKind === "cron" && (
            <p className="text-[11px] leading-relaxed text-text-tertiary">
              示例：<code className="font-mono">0 9 * * 1-5</code> 表示工作日早上 9:00 执行；
              <code className="mx-1 font-mono">*/5 * * * *</code> 表示每 5 分钟执行一次。
              五个字段依次是「分 时 日 月 星期」，<code className="font-mono">*</code> 表示任意值。按本地时间解释。
            </p>
          )}
          <textarea
            value={formCommand}
            onChange={(e) => setFormCommand(e.target.value)}
            placeholder="载荷：斜杠命令（/status）或一段提示词"
            rows={2}
            className="w-full px-2 py-1 text-xs bg-surface border border-border rounded text-text placeholder:text-text-tertiary focus:outline-none focus:border-accent resize-none"
          />
          <label className="flex items-center gap-1.5 text-[11px] text-text-secondary">
            <input
              type="checkbox"
              checked={formNewSession}
              onChange={(e) => setFormNewSession(e.target.checked)}
              className="accent-accent"
            />
            到点后新建会话再执行（不接着当前对话跑）
          </label>
          <div className="flex justify-end gap-2">
            <button
              onClick={closeForm}
              className="px-2 py-1 text-xs rounded text-text-tertiary hover:bg-surface-hover transition-colors"
            >
              取消
            </button>
            <button
              onClick={submitCreate}
              disabled={!formCommand.trim()}
              className="px-2 py-1 text-xs rounded bg-accent text-white hover:opacity-90 transition-colors disabled:opacity-40"
            >
              创建
            </button>
          </div>
        </div>
      )}

      <div className="flex-1 overflow-auto">
        {tasks.length === 0 && !showForm && !error && (
          <div className="flex flex-col items-center justify-center h-full text-text-tertiary text-xs">
            <FiClock className="w-6 h-6 mb-1 opacity-50" />
            暂无定时任务
            <button
              onClick={() => setShowForm(true)}
              className="mt-2 px-3 py-1 rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors text-2xs"
            >
              新建任务
            </button>
          </div>
        )}
        {tasks.length > 0 && (
          <div role="list" className="divide-y divide-border">
            {tasks.map((task) => (
              <div key={task.id} role="listitem" className="px-3 py-2 hover:bg-surface-hover transition-colors">
                {editingId === task.id ? (
                  <div className="flex flex-col gap-2">
                    <div className="flex gap-2">
                      <input
                        value={editName}
                        onChange={(e) => setEditName(e.target.value)}
                        placeholder="任务名"
                        className="flex-1 px-2 py-1 text-xs bg-surface border border-border rounded text-text focus:outline-none focus:border-accent"
                      />
                      <button
                        onClick={() => saveEdit(task.id)}
                        className="px-2 py-1 text-xs rounded bg-accent text-white hover:opacity-90 transition-colors"
                      >
                        保存
                      </button>
                      <button
                        onClick={() => setEditingId(null)}
                        className="px-2 py-1 text-xs rounded text-text-tertiary hover:bg-surface-hover transition-colors"
                      >
                        取消
                      </button>
                    </div>
                    <textarea
                      value={editCommand}
                      onChange={(e) => setEditCommand(e.target.value)}
                      rows={2}
                      placeholder="载荷"
                      className="w-full px-2 py-1 text-xs bg-surface border border-border rounded text-text focus:outline-none focus:border-accent resize-none"
                    />
                  </div>
                ) : (
                  <>
                    <div className="flex items-center gap-2">
                      <span className={`w-2 h-2 rounded-full flex-shrink-0 ${task.enabled ? "bg-success" : "bg-text-tertiary/40"}`} />
                      <span className={`text-xs font-medium flex-1 truncate ${task.enabled ? "text-text" : "text-text-tertiary"}`}>
                        {task.name || task.id}
                      </span>
                      <span className="text-2xs text-text-tertiary flex-shrink-0">
                        {scheduleSummary(task.schedule)}
                      </span>
                    </div>
                    <div className="mt-1 ml-4 text-2xs text-text-tertiary flex items-center gap-3">
                      <span className="truncate" title={task.command}>
                        载荷：{task.command}
                      </span>
                      {task.nextRun && <span>下次 {fmtTime(task.nextRun)}</span>}
                      <span>已跑 {task.runCount} 次</span>
                    </div>
                    <div className="mt-1.5 ml-4 flex items-center gap-1">
                      <button
                        onClick={() => toggleTask(task.id)}
                        className="p-0.5 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
                        title={task.enabled ? "停用" : "启用"}
                        aria-label={task.enabled ? "停用任务" : "启用任务"}
                      >
                        <FiPower className="w-3 h-3" />
                      </button>
                      <button
                        onClick={() => startEdit(task)}
                        className="px-1.5 py-0.5 text-2xs rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
                      >
                        编辑
                      </button>
                      <button
                        onClick={() => removeTask(task.id)}
                        className="p-0.5 rounded text-text-tertiary hover:bg-error/20 hover:text-error transition-colors"
                        title="删除"
                        aria-label="删除任务"
                      >
                        <FiTrash2 className="w-3 h-3" />
                      </button>
                    </div>
                  </>
                )}
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="px-3 py-1 border-t border-border text-2xs text-text-tertiary">
        事件驱动刷新 · 每 10s 轮询兜底 · 触发由宿主感知版常驻调度器统一投递
      </div>
    </div>
  );
}
