import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FiGitBranch, FiX, FiRefreshCw, FiCheckCircle } from "react-icons/fi";

/**
 * 任务图面板（M5 消费侧 GUI 入口）。
 *
 * 数据来源：Tauri command `get_task_graph`（后端优先走长期持有的
 * `TaskEventHost` 增量 watch，host 未创建时回退 SessionStore 全量回放）。
 * 实时更新：监听 `agent-event`，每收到一条相关事件防抖 500ms 刷新一次；
 * 外加 10s 轮询兜底（与 AgentViewPanel 同策略）。
 * 阻塞原因由后端 `Scheduler` 现算（无状态纯函数），前端只负责展示。
 */

interface TaskGraphLine {
  id: string;
  kind: string;
  state: string;
  phase?: string;
  // 后端 waiting_on 为空数组时 skip_serializing_if 会省略该字段
  waitingOn?: string[];
  sleepingUntilMs?: number;
  background: boolean;
  abortReason?: string;
  restarts: number;
  outcomeStatus?: string;
  outcomeMessage?: string;
  blocked?: string;
  parent?: string;
}

interface TaskGraphData {
  total: number;
  pending: number;
  running: number;
  waiting: number;
  sleeping: number;
  completing: number;
  terminal: number;
  blocked: number;
  lastSeq?: number;
  skipped: number;
  lines: TaskGraphLine[];
}

function stateIcon(state: string) {
  switch (state) {
    case "running":
      return <FiRefreshCw className="w-3.5 h-3.5 text-accent animate-spin flex-shrink-0" />;
    case "completing":
      return <FiCheckCircle className="w-3.5 h-3.5 text-success flex-shrink-0" />;
    case "terminal":
      return <FiCheckCircle className="w-3.5 h-3.5 text-text-tertiary flex-shrink-0" />;
    default:
      return <FiGitBranch className="w-3.5 h-3.5 text-text-tertiary flex-shrink-0" />;
  }
}

function stateLabel(state: string): string {
  const map: Record<string, string> = {
    pending: "待执行",
    running: "运行中",
    waiting: "等待依赖",
    sleeping: "休眠中",
    completing: "收尾中",
    terminal: "已结束",
  };
  return map[state] || state;
}

function blockedLabel(reason?: string): string {
  if (!reason) return "";
  const map: Record<string, string> = {
    missing_task: "依赖任务缺失",
    task_too_old: "任务版本过旧",
    migration_failed: "迁移失败",
    restart_limit: "重启次数超限",
  };
  return map[reason] || reason;
}

interface TaskGraphPanelProps {
  onClose: () => void;
  /** 当前打开会话；缺失时才回退到后端 last-session（启动恢复场景） */
  sessionId?: string | null;
}

export default function TaskGraphPanel({ onClose, sessionId }: TaskGraphPanelProps) {
  const [data, setData] = useState<TaskGraphData | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const isMountedRef = useRef(true);
  const isRefreshingRef = useRef(false);
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const refresh = useCallback(async () => {
    if (isRefreshingRef.current) return;
    isRefreshingRef.current = true;
    setLoading(true);
    setError(null);
    try {
      // 优先用当前标签页会话，而不是全局 last-session：后者在切换/恢复会话后
      // 可能仍指向旧会话，面板就会显示上一次会话里未收口的节点（看起来像
      // 「三个子代理还在 in-progress」）。
      const effectiveSessionId =
        sessionId || (await invoke<string | null>("get_last_session_id"));
      if (!effectiveSessionId) {
        if (isMountedRef.current) setData({ total: 0, pending: 0, running: 0, waiting: 0, sleeping: 0, completing: 0, terminal: 0, blocked: 0, skipped: 0, lines: [] });
      } else {
        const result = await invoke<TaskGraphData>("get_task_graph", { sessionId: effectiveSessionId });
        if (isMountedRef.current) setData(result);
      }
    } catch (e) {
      if (isMountedRef.current) setError(String(e));
    } finally {
      if (isMountedRef.current) setLoading(false);
      isRefreshingRef.current = false;
    }
  }, [sessionId]);

  // 初次加载 + 轮询兜底
  useEffect(() => {
    isMountedRef.current = true;
    refresh();
    const schedule = () => {
      if (!isMountedRef.current) return;
      pollTimerRef.current = setTimeout(async () => {
        if (!isMountedRef.current) return;
        await refresh();
        schedule();
      }, 10000);
    };
    schedule();
    return () => {
      isMountedRef.current = false;
      if (pollTimerRef.current) clearTimeout(pollTimerRef.current);
      if (refreshTimerRef.current) clearTimeout(refreshTimerRef.current);
    };
  }, [refresh]);

  // 事件驱动刷新：agent-event 到达时防抖 500ms 触发一次 get_task_graph
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let disposed = false;

    const setup = async () => {
      try {
        unlisten = await listen<Record<string, unknown>>("agent-event", () => {
          if (disposed || !isMountedRef.current) return;
          if (refreshTimerRef.current) clearTimeout(refreshTimerRef.current);
          refreshTimerRef.current = setTimeout(() => {
            if (isMountedRef.current) refresh();
          }, 500);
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
      if (refreshTimerRef.current) clearTimeout(refreshTimerRef.current);
    };
  }, [refresh]);

  const lineCount = data?.total ?? 0;
  const runningCount = data?.running ?? 0;

  return (
    <div className="flex flex-col h-full bg-surface-secondary">
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <div className="flex items-center gap-2">
          <FiGitBranch className="w-4 h-4 text-accent" />
          <span className="text-sm font-medium text-text">任务图</span>
          <span className="text-xs text-text-tertiary">
            {lineCount} 个任务{runningCount > 0 ? ` · ${runningCount} 运行中` : ""}
          </span>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={refresh}
            disabled={loading}
            className="p-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors disabled:opacity-50"
            title="刷新"
            aria-label="刷新任务图"
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={onClose}
            className="p-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
            title="关闭"
            aria-label="关闭任务图面板"
          >
            <FiX className="w-4 h-4" />
          </button>
        </div>
      </div>

      {error && (
        <div className="px-3 py-2 text-xs text-error bg-error/10 border-b border-error/20">
          {error}
        </div>
      )}

      {data && data.total > 0 && (
        <div className="px-3 py-1.5 border-b border-border flex flex-wrap gap-2 text-2xs text-text-tertiary">
          <span>待 {data.pending}</span>
          <span>运行 {data.running}</span>
          <span>等待 {data.waiting}</span>
          <span>休眠 {data.sleeping}</span>
          <span>收尾 {data.completing}</span>
          <span>终态 {data.terminal}</span>
          {data.blocked > 0 && <span className="text-error">阻塞 {data.blocked}</span>}
          {data.skipped > 0 && <span>跳过 {data.skipped}</span>}
          {data.lastSeq !== undefined && <span>seq {data.lastSeq}</span>}
        </div>
      )}

      <div className="flex-1 overflow-auto">
        {data && data.total === 0 && !error && (
          <div className="flex flex-col items-center justify-center h-full text-text-tertiary text-xs">
            <FiGitBranch className="w-6 h-6 mb-1 opacity-50" />
            暂无任务事件
          </div>
        )}
        {data && data.total > 0 && (
          <div role="list" className="divide-y divide-border">
            {data.lines.map((line) => {
              const hasBlock = !!line.blocked;
              const isChild = !!line.parent;
              const waitingOn = line.waitingOn ?? [];
              const detailParts: string[] = [];
              if (isChild && line.parent) detailParts.push(`父任务 ${line.parent}`);
              if (line.phase) detailParts.push(`阶段 ${line.phase}`);
              if (waitingOn.length > 0) detailParts.push(`等待 ${waitingOn.join(", ")}`);
              if (line.sleepingUntilMs) detailParts.push(`至 ${new Date(line.sleepingUntilMs).toLocaleTimeString()}`);
              if (line.outcomeStatus) detailParts.push(line.outcomeMessage ? `结果 ${line.outcomeStatus}: ${line.outcomeMessage}` : `结果 ${line.outcomeStatus}`);
              if (line.blocked) detailParts.push(`阻塞: ${blockedLabel(line.blocked)}`);
              const detail = detailParts.join(" · ");
              return (
                <div
                  key={line.id}
                  role="listitem"
                  className="px-3 py-2 hover:bg-surface-hover transition-colors"
                  style={isChild ? { paddingLeft: 28 } : undefined}
                >
                  <div className="flex items-center gap-2">
                    {stateIcon(line.state)}
                    <span className={`text-xs font-medium flex-1 truncate ${hasBlock ? "text-error" : "text-text"}`}>
                      {line.id}
                      <span className="ml-1.5 font-normal text-text-tertiary">[{line.kind}]</span>
                    </span>
                    <span className="text-2xs text-text-tertiary flex-shrink-0">
                      {stateLabel(line.state)}
                    </span>
                  </div>
                  {(detail || line.background) && (
                    <div className="mt-1 ml-5 flex items-center gap-2 text-2xs text-text-tertiary">
                      {line.background && <span className="text-accent">后台</span>}
                      {line.restarts > 0 && <span>重启 ×{line.restarts}</span>}
                      {detail && <span className="truncate" title={detail}>{detail}</span>}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {data && data.total > 0 && (
        <div className="px-3 py-1 border-t border-border text-2xs text-text-tertiary">
          事件驱动刷新 · 每 10s 轮询兜底
        </div>
      )}
    </div>
  );
}
