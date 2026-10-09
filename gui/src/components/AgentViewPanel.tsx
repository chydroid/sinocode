import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  FiCpu,
  FiX,
  FiStopCircle,
  FiRefreshCw,
  FiCheckCircle,
  FiClock,
  FiAlertCircle,
} from "react-icons/fi";

interface SubagentInfo {
  id: string;
  name: string;
  agentType: string;
  status: string;
  startedAt: string;
  elapsedSecs: number;
}

/**
 * 单个子代理的最新运行期活动。
 *
 * v1.0.448：由 `agent-event` 的 `subagent_step` / `subagent_progress` 实时驱动，
 * 而非仅靠轮询 —— 此前面板只有「列表 + 耗时」，看不到每个子代理「在干什么 /
 * 跑完的结论」，也因轮询间隔（2~10s）有明显延迟。
 */
interface SubagentActivity {
  kind: "step" | "done";
  /** step：当前动作（如 "read_file main.go"） */
  action?: string;
  /** done：结论首行 */
  detail?: string;
  /** done：是否成功 */
  success?: boolean;
  /** 该事件携带的批次进度 */
  completed?: number;
  total?: number;
  /** 本地接收时间戳，用于展示新鲜度 */
  ts: number;
}

function statusIcon(status: string) {
  switch (status) {
    case "running":
      return <FiRefreshCw className="w-3.5 h-3.5 text-accent animate-spin flex-shrink-0" />;
    case "completed":
      return <FiCheckCircle className="w-3.5 h-3.5 text-success flex-shrink-0" />;
    case "failed":
    case "cancelled":
      return <FiAlertCircle className="w-3.5 h-3.5 text-error flex-shrink-0" />;
    default:
      return <FiClock className="w-3.5 h-3.5 text-text-tertiary flex-shrink-0" />;
  }
}

function statusLabel(status: string): string {
  const map: Record<string, string> = {
    running: "运行中",
    completed: "已完成",
    failed: "失败",
    cancelled: "已取消",
    pending: "等待中",
  };
  return map[status] || status;
}

function formatElapsed(secs: number): string {
  if (secs < 60) return `${secs}s`;
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  if (m < 60) return `${m}m${s}s`;
  const h = Math.floor(m / 60);
  return `${h}h${m % 60}m`;
}

/**
 * 取某子代理的最新活动。优先精确匹配事件名与列表名；
 * 找不到时退化为「包含关系」匹配（事件 name 与列表 name 偶尔不逐字一致）。
 */
function activityFor(
  name: string,
  activity: Record<string, SubagentActivity>
): SubagentActivity | undefined {
  if (activity[name]) return activity[name];
  if (!name) return undefined;
  for (const [k, v] of Object.entries(activity)) {
    if (k && (k.includes(name) || name.includes(k))) return v;
  }
  return undefined;
}

interface AgentViewPanelProps {
  onClose: () => void;
}

export default function AgentViewPanel({ onClose }: AgentViewPanelProps) {
  const [subagents, setSubagents] = useState<SubagentInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // 实时活动（key = 子代理名）
  const [activity, setActivity] = useState<Record<string, SubagentActivity>>({});
  // 批次进度（来自最近一条 subagent 事件）
  const [batch, setBatch] = useState<{ completed: number; total: number } | null>(null);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  // 防止轮询并发堆积
  const isRefreshingRef = useRef(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 事件驱动的防抖刷新定时器
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 跟踪是否有活跃子智能体，用于动态调整对账频率
  const hasRunningRef = useRef(false);

  const refresh = useCallback(async () => {
    if (isRefreshingRef.current) return;
    isRefreshingRef.current = true;
    setLoading(true);
    setError(null);
    try {
      const result = await invoke<SubagentInfo[]>("list_subagents");
      if (!isMountedRef.current) return;
      setSubagents(result || []);
      // 更新活跃状态：有 running 子智能体时高频对账，否则低频
      hasRunningRef.current = (result || []).some(s => s.status === "running" || s.status === "pending");
    } catch (e) {
      if (!isMountedRef.current) return;
      setError(String(e));
      setSubagents([]);
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
      isRefreshingRef.current = false;
    }
  }, []);

  // 初次加载 + 低频对账轮询。
  // v1.0.448：实时更新改由事件驱动（见下一个 effect），轮询退化为「对账兜底」，
  // 因此间隔放宽（运行中 5s、空闲 10s），不再依赖高频轮询换取实时性。
  useEffect(() => {
    isMountedRef.current = true;
    refresh();

    const scheduleNext = () => {
      if (!isMountedRef.current) return;
      const interval = hasRunningRef.current ? 5000 : 10000;
      timerRef.current = setTimeout(async () => {
        if (!isMountedRef.current) return;
        await refresh();
        scheduleNext();
      }, interval);
    };
    scheduleNext();

    return () => {
      isMountedRef.current = false;
      if (timerRef.current) {
        clearTimeout(timerRef.current);
      }
      if (refreshTimerRef.current) {
        clearTimeout(refreshTimerRef.current);
      }
    };
  }, [refresh]);

  // 实时订阅子代理事件：agent-event 中的 subagent_step / subagent_progress。
  // step 报「当前动作」，progress 报「某子代理完成 + 结论首行」，两者都带批次进度。
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let disposed = false;

    const setup = async () => {
      try {
        unlisten = await listen<{
          event_type?: string;
          data?: Record<string, unknown>;
        }>("agent-event", (event) => {
          if (disposed || !isMountedRef.current) return;
          const et = event.payload?.event_type;
          if (et !== "subagent_step" && et !== "subagent_progress") return;
          const d = event.payload?.data || {};
          const name = typeof d.name === "string" ? d.name : "";
          if (!name) return;
          const completed = typeof d.completed === "number" ? d.completed : undefined;
          const total = typeof d.total === "number" ? d.total : undefined;

          setActivity((prev) => {
            const next = { ...prev };
            if (et === "subagent_step") {
              next[name] = {
                kind: "step",
                action: typeof d.action === "string" ? d.action : "",
                completed,
                total,
                ts: Date.now(),
              };
            } else {
              next[name] = {
                kind: "done",
                detail: typeof d.detail === "string" ? d.detail : "",
                success: d.success !== false,
                completed,
                total,
                ts: Date.now(),
              };
            }
            return next;
          });

          if (typeof completed === "number" && typeof total === "number") {
            setBatch({ completed, total });
          }

          // 事件到达即防抖刷新列表（同步状态/耗时/新增子代理），
          // 省去「等下一次轮询」，又不会因事件洪泛反复 invoke。
          if (refreshTimerRef.current) clearTimeout(refreshTimerRef.current);
          refreshTimerRef.current = setTimeout(() => {
            if (isMountedRef.current) refresh();
          }, 400);
        });
      } catch {
        /* 非 Tauri 环境（测试/预览）无事件通道，忽略即可 */
      }
      if (disposed && unlisten) {
        unlisten();
        unlisten = null;
      }
    };
    setup();

    return () => {
      disposed = true;
      unlisten?.();
      if (refreshTimerRef.current) {
        clearTimeout(refreshTimerRef.current);
        refreshTimerRef.current = null;
      }
    };
  }, [refresh]);

  const handleCancel = useCallback(async (id: string) => {
    try {
      await invoke("cancel_subagent", { id });
      refresh();
    } catch (e) {
      if (!isMountedRef.current) return;
      setError(String(e));
    }
  }, [refresh]);

  const running = subagents.filter((s) => s.status === "running").length;
  const completed = subagents.filter((s) => s.status === "completed").length;

  return (
    <div className="flex flex-col h-full bg-surface-secondary">
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <div className="flex items-center gap-2">
          <FiCpu className="w-4 h-4 text-accent" />
          <span className="text-sm font-medium text-text">子智能体</span>
          <span className="text-xs text-text-tertiary">
            {subagents.length} 个 ({running} 运行 / {completed} 完成)
          </span>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={refresh}
            disabled={loading}
            className="p-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors disabled:opacity-50"
            title="刷新"
            aria-label="刷新子智能体列表"
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={onClose}
            className="p-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
            title="关闭"
            aria-label="关闭子智能体面板"
          >
            <FiX className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* 批次进度：来自 subagent_step / subagent_progress 事件 */}
      {batch && batch.total > 0 && (
        <div className="px-3 py-1.5 border-b border-border bg-surface">
          <div className="flex items-center justify-between text-[10px] text-text-tertiary mb-1">
            <span>本批并行进度</span>
            <span>
              {batch.completed}/{batch.total} 已完成
            </span>
          </div>
          <div className="h-1 rounded bg-surface-hover overflow-hidden">
            <div
              className="h-full bg-accent transition-all duration-300"
              style={{ width: `${Math.min(100, Math.round((batch.completed / batch.total) * 100))}%` }}
            />
          </div>
        </div>
      )}

      <div className="flex-1 overflow-auto">
        {error && (
          <div className="px-3 py-2 text-xs text-error bg-error/10 border-b border-error/20">
            {error}
          </div>
        )}
        {subagents.length === 0 && !error && (
          <div className="flex flex-col items-center justify-center h-full text-text-tertiary text-xs">
            <FiCpu className="w-6 h-6 mb-1 opacity-50" />
            暂无活跃子智能体
            <div className="text-[10px] mt-1">
              使用 task 工具或 /compose 工作流可启动子智能体
            </div>
          </div>
        )}
        {subagents.length > 0 && (
          <div role="list" className="divide-y divide-border">
            {subagents.map((agent) => {
              const act = activityFor(agent.name, activity);
              const actText = act
                ? act.kind === "step"
                  ? `正在：${act.action || "处理中"}`
                  : act.success === false
                  ? `失败：${act.detail || "未完成"}`
                  : `完成：${act.detail || "已完成"}`
                : "";
              const actClass = act
                ? act.kind === "step"
                  ? "text-accent"
                  : act.success === false
                  ? "text-error"
                  : "text-success"
                : "";
              return (
                <div
                  key={agent.id}
                  className="px-3 py-2 hover:bg-surface-hover transition-colors"
                >
                  <div className="flex items-center gap-2">
                    {statusIcon(agent.status)}
                    <span className="text-xs font-medium text-text flex-1 truncate">
                      {agent.name}
                    </span>
                    <span className="text-[10px] text-text-tertiary flex-shrink-0">
                      {formatElapsed(agent.elapsedSecs)}
                    </span>
                    {agent.status === "running" && (
                      <button
                        onClick={() => handleCancel(agent.id)}
                        className="p-0.5 rounded text-error hover:bg-error/15 transition-colors flex-shrink-0"
                        title="取消"
                        aria-label={`取消子智能体 ${agent.name}`}
                      >
                        <FiStopCircle className="w-3.5 h-3.5" />
                      </button>
                    )}
                  </div>
                  <div className="flex items-center gap-2 mt-1 ml-5">
                    <span className="text-[10px] text-text-tertiary uppercase">
                      {agent.agentType}
                    </span>
                    <span className="text-[10px] text-text-tertiary">·</span>
                    <span className="text-[10px] text-text-tertiary">
                      {statusLabel(agent.status)}
                    </span>
                    <span className="text-[10px] text-text-tertiary truncate">
                      · {agent.id.slice(0, 8)}
                    </span>
                  </div>
                  {act && (
                    <div
                      className={`mt-1 ml-5 text-[10px] truncate ${actClass}`}
                      title={actText}
                    >
                      {actText}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {subagents.length > 0 && (
        <div className="px-3 py-1 border-t border-border text-[10px] text-text-tertiary">
          实时更新（事件驱动）· 每 5-10 秒对账一次 · 点击停止按钮取消运行中的子智能体
        </div>
      )}
    </div>
  );
}
