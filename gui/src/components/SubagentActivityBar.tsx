import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  FiCpu,
  FiRefreshCw,
  FiStopCircle,
  FiCheckCircle,
  FiClock,
  FiAlertCircle,
} from "react-icons/fi";

/**
 * 聊天框底部单行子智能体运行条。
 *
 * - 仅有子智能体处于运行中时显示，固定占一行；
 * - 行内按固定间隔轮流展示各运行中子智能体的当前动作；
 * - 鼠标在运行条上持续悬停达到 HOVER_EXPAND_DELAY_MS 后，向上展开完整列表
 *   （与「子智能体」菜单视图同源的运行情况：状态、类型、耗时、当前动作/结论）。
 *
 * 数据来源与 AgentViewPanel 一致：`list_subagents` 低频对账 +
 * `agent-event` 的 `subagent_step` / `subagent_progress` 实时驱动。
 */
export const HOVER_EXPAND_DELAY_MS = 100;
const ROTATE_INTERVAL_MS = 2500;

interface SubagentInfo {
  id: string;
  name: string;
  agentType: string;
  status: string;
  startedAt: string;
  elapsedSecs: number;
}

interface SubagentActivity {
  kind: "step" | "done";
  action?: string;
  detail?: string;
  success?: boolean;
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
  if (!Number.isFinite(secs) || secs < 0) return "0s";
  if (secs < 60) return `${secs}s`;
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  if (m < 60) return `${m}m${s}s`;
  const h = Math.floor(m / 60);
  return `${h}h${m % 60}m`;
}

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

function actionText(agent: SubagentInfo, act: SubagentActivity | undefined): string {
  if (act) {
    if (act.kind === "step") return `正在：${act.action || "处理中"}`;
    if (act.success === false) return `失败：${act.detail || "未完成"}`;
    return `完成：${act.detail || "已完成"}`;
  }
  return `运行中 ${formatElapsed(agent.elapsedSecs)}`;
}

function actionClass(act: SubagentActivity | undefined): string {
  if (!act) return "text-text-secondary";
  if (act.kind === "step") return "text-accent";
  return act.success === false ? "text-error" : "text-success";
}

export default function SubagentActivityBar() {
  const [subagents, setSubagents] = useState<SubagentInfo[]>([]);
  const [activity, setActivity] = useState<Record<string, SubagentActivity>>({});
  const [rotateIndex, setRotateIndex] = useState(0);
  const [expanded, setExpanded] = useState(false);

  const isMountedRef = useRef(true);
  const isRefreshingRef = useRef(false);
  const hasRunningRef = useRef(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const hoverTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const refresh = useCallback(async () => {
    if (isRefreshingRef.current) return;
    isRefreshingRef.current = true;
    try {
      const result = await invoke<SubagentInfo[]>("list_subagents");
      if (!isMountedRef.current) return;
      const list = Array.isArray(result) ? result : [];
      setSubagents(list);
      hasRunningRef.current = list.some((s) => s.status === "running" || s.status === "pending");
    } catch {
      // 非 Tauri 环境或后端暂不可用：保持空列表，不打扰聊天界面
      if (!isMountedRef.current) return;
      setSubagents([]);
      hasRunningRef.current = false;
    } finally {
      isRefreshingRef.current = false;
    }
  }, []);

  // 初次加载 + 低频对账轮询（与 AgentViewPanel 同节奏：运行中 5s，其余 10s）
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
      if (timerRef.current) clearTimeout(timerRef.current);
      if (refreshTimerRef.current) clearTimeout(refreshTimerRef.current);
    };
  }, [refresh]);

  // 实时订阅子代理事件（subagent_step / subagent_progress）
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

          setActivity((prev) => {
            const next = { ...prev };
            if (et === "subagent_step") {
              next[name] = {
                kind: "step",
                action: typeof d.action === "string" ? d.action : "",
                ts: Date.now(),
              };
            } else {
              next[name] = {
                kind: "done",
                detail: typeof d.detail === "string" ? d.detail : "",
                success: d.success !== false,
                ts: Date.now(),
              };
            }
            return next;
          });

          if (refreshTimerRef.current) clearTimeout(refreshTimerRef.current);
          refreshTimerRef.current = setTimeout(() => {
            if (isMountedRef.current) refresh();
          }, 400);
        });
      } catch {
        /* 非 Tauri 环境（测试/预览）无事件通道 */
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

  const running = subagents.filter((s) => s.status === "running" || s.status === "pending");
  const hidden = running.length === 0;
  const runningKey = running.map((s) => s.id).join("|");

  // 没有运行中的子智能体时：收起展开态并清理悬停计时
  useEffect(() => {
    if (hidden) {
      setExpanded(false);
      if (hoverTimerRef.current) {
        clearTimeout(hoverTimerRef.current);
        hoverTimerRef.current = null;
      }
    }
  }, [hidden]);

  // 轮流展示：按固定间隔切换到下一个运行中的子智能体
  useEffect(() => {
    if (running.length <= 1) {
      setRotateIndex(0);
      return;
    }
    const id = setInterval(() => {
      setRotateIndex((i) => (i + 1) % running.length);
    }, ROTATE_INTERVAL_MS);
    return () => clearInterval(id);
    // 依赖运行列表的身份集合：数量或成员变化时重建定时器
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [runningKey]);

  // 运行列表变化时把索引夹回合法范围
  useEffect(() => {
    if (running.length === 0) return;
    if (rotateIndex >= running.length) setRotateIndex(0);
  }, [running.length, rotateIndex]);

  // 卸载时清理悬停计时
  useEffect(() => {
    return () => {
      if (hoverTimerRef.current) clearTimeout(hoverTimerRef.current);
    };
  }, []);

  const handleMouseEnter = useCallback(() => {
    if (hoverTimerRef.current) clearTimeout(hoverTimerRef.current);
    hoverTimerRef.current = setTimeout(() => {
      hoverTimerRef.current = null;
      setExpanded(true);
    }, HOVER_EXPAND_DELAY_MS);
  }, []);

  const handleMouseLeave = useCallback(() => {
    if (hoverTimerRef.current) {
      clearTimeout(hoverTimerRef.current);
      hoverTimerRef.current = null;
    }
    setExpanded(false);
  }, []);

  const handleCancel = useCallback(
    async (id: string) => {
      try {
        await invoke("cancel_subagent", { id });
        await refresh();
      } catch {
        /* 取消失败不打断聊天界面；下次对账会刷新状态 */
      }
    },
    [refresh]
  );

  if (hidden) return null;

  const current = running[rotateIndex % running.length];
  const currentAct = activityFor(current.name, activity);
  const currentText = actionText(current, currentAct);

  return (
    <div
      className="relative mb-1.5"
      onMouseEnter={handleMouseEnter}
      onMouseLeave={handleMouseLeave}
      data-testid="subagent-activity-bar-wrapper"
    >
      {/* 展开面板：悬停满 100ms 后向上弹出，展示各子智能体运行情况。
          外层用 padding（pb-1.5）而非 margin（mb-1.5）留出 6px：margin 区不属于
          任何元素，鼠标从运行条移向面板会穿过空隙触发 wrapper 的 onMouseLeave
          把面板收起，面板内的取消按钮永远点不到。 */}
      {expanded && (
        <div className="absolute bottom-full left-0 right-0 z-30 pb-1.5">
          <div
            role="region"
            aria-label="子智能体运行情况"
            data-testid="subagent-activity-expanded"
            className="max-h-64 overflow-auto rounded-xl border border-border bg-surface/95 backdrop-blur shadow-floating"
          >
            <div className="flex items-center gap-2 px-3 py-1.5 border-b border-border text-2xs text-text-tertiary">
              <FiCpu className="w-3 h-3 text-accent" />
              <span>
                子智能体 {running.length} 个运行中 · 共 {subagents.length} 个
              </span>
            </div>
            <div role="list" className="divide-y divide-border">
              {subagents.map((agent) => {
                const act = activityFor(agent.name, activity);
                const text = actionText(agent, act);
                return (
                  <div key={agent.id} className="px-3 py-1.5">
                    <div className="flex items-center gap-2">
                      {statusIcon(agent.status)}
                      <span className="text-xs font-medium text-text flex-1 truncate">
                        {agent.name}
                      </span>
                      <span className="text-2xs text-text-tertiary flex-shrink-0">
                        {formatElapsed(agent.elapsedSecs)}
                      </span>
                      {agent.status === "running" && (
                        <button
                          type="button"
                          onClick={() => void handleCancel(agent.id)}
                          className="p-0.5 rounded text-error hover:bg-error/15 transition-colors flex-shrink-0"
                          title="取消"
                          aria-label={`取消子智能体 ${agent.name}`}
                        >
                          <FiStopCircle className="w-3.5 h-3.5" />
                        </button>
                      )}
                    </div>
                    <div className="flex items-center gap-1.5 mt-0.5 ml-5 text-2xs text-text-tertiary">
                      <span className="uppercase">{agent.agentType}</span>
                      <span>·</span>
                      <span>{statusLabel(agent.status)}</span>
                    </div>
                    <div className={`mt-0.5 ml-5 text-2xs truncate ${actionClass(act)}`} title={text}>
                      {text}
                    </div>
                  </div>
                );
              })}
            </div>
          </div>
        </div>
      )}

      {/* 单行运行条：固定一行，内容超过宽度时截断 */}
      <div
        role="status"
        aria-live="polite"
        data-testid="subagent-activity-bar"
        className="flex items-center gap-2 h-7 px-2.5 rounded-lg border border-border bg-surface text-xs text-text-secondary overflow-hidden"
      >
        {/* 动态图标：呼吸脉冲的 CPU 芯片，区别于「思考中...」的圆环转圈图标 */}
        <FiCpu
          data-testid="subagent-activity-icon"
          className="w-3.5 h-3.5 text-accent flex-shrink-0 animate-pulse"
        />
        <span className="text-text-tertiary flex-shrink-0">
          {running.length} 个子智能体运行中
        </span>
        <span className="text-text-tertiary flex-shrink-0">·</span>
        <span
          key={current.id}
          data-testid="subagent-activity-current"
          className="flex items-center gap-1.5 min-w-0 flex-1 truncate"
        >
          <span className="font-medium text-text flex-shrink-0">{current.name}</span>
          <span className={`truncate ${actionClass(currentAct)}`} title={currentText}>
            {currentText}
          </span>
        </span>
      </div>
    </div>
  );
}
