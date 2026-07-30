import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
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

interface AgentViewPanelProps {
  onClose: () => void;
}

export default function AgentViewPanel({ onClose }: AgentViewPanelProps) {
  const [subagents, setSubagents] = useState<SubagentInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  // 防止轮询并发堆积
  const isRefreshingRef = useRef(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 跟踪是否有活跃子智能体，用于动态调整轮询频率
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
      // 更新活跃状态：有 running 子智能体时高频轮询，否则低频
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

  useEffect(() => {
    isMountedRef.current = true;
    refresh();

    const scheduleNext = () => {
      if (!isMountedRef.current) return;
      // 有活跃子智能体时 2 秒轮询，无活跃时 10 秒轮询以减少资源消耗
      const interval = hasRunningRef.current ? 2000 : 10000;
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
            {subagents.map((agent) => (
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
              </div>
            ))}
          </div>
        )}
      </div>

      {subagents.length > 0 && (
        <div className="px-3 py-1 border-t border-border text-[10px] text-text-tertiary">
          每 2 秒自动刷新 · 点击停止按钮取消运行中的子智能体
        </div>
      )}
    </div>
  );
}
