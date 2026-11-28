import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  FiActivity,
  FiCheckCircle,
  FiXCircle,
  FiClock,
  FiTrendingUp,
  FiDollarSign,
  FiFileText,
  FiMessageSquare,
  FiTool,
  FiRefreshCw,
  FiShield,
  FiX,
} from "react-icons/fi";
import type {
  DashboardStats,
  SecurityJournalSummary,
  SessionMetadata,
  UsageAccountingStats,
} from "../types";

// 格式化 Token 数量
export function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return n.toString();
}

// 格式化成本（按货币映射符号：CNY/RMB → ¥，其余 → $，避免 "CNY $" 这类符号错位）
// 对极小值显示更多小数位，避免 DeepSeek 等低价模型显示为 $0.00
export function formatCost(n: number, currency: string): string {
  const symbol = currency === "CNY" || currency === "RMB" ? "¥" : "$";
  if (n > 0 && n < 0.01) {
    return `${symbol}${n.toFixed(6)}`;
  }
  return `${symbol}${n.toFixed(2)}`;
}

// 安全判定档位的中文标签（与后端 verdict 字符串一一对应）
const SECURITY_VERDICT_LABEL: Record<string, string> = {
  suspicious: "可疑",
  flagged: "已标记",
  blocked: "已阻断",
  passed: "放行",
};

// 任务状态图标
function TaskStatusIcon({ status }: { status: string }) {  switch (status) {
    case "active":
      return <FiClock className="w-4 h-4 text-info" />;
    case "completed":
      return <FiCheckCircle className="w-4 h-4 text-success" />;
    case "failed":
      return <FiXCircle className="w-4 h-4 text-error" />;
    default:
      return <FiClock className="w-4 h-4 text-text-tertiary" />;
  }
}

// 活动类型图标
function ActivityIcon({ action }: { action: string }) {
  switch (action) {
    case "文件修改":
    case "文件创建":
      return <FiFileText className="w-4 h-4 text-info" />;
    case "工具调用":
      return <FiTool className="w-4 h-4 text-accent" />;
    case "对话":
      return <FiMessageSquare className="w-4 h-4 text-success" />;
    default:
      return <FiActivity className="w-4 h-4 text-text-tertiary" />;
  }
}

// CSS 柱状图组件
function BarChart({
  data,
  maxVal,
  highlight,
}: {
  data: { label: string; value: number }[];
  maxVal: number;
  /** 高亮柱子对应的 label（可选，当前选中区间） */
  highlight?: string;
}) {
  return (
    <div className="flex items-end gap-2 h-32">
      {data.map((item) => {
        const height = maxVal > 0 ? (item.value / maxVal) * 100 : 0;
        const isSelected = item.label === highlight;
        return (
          <div
            key={item.label}
            className="flex flex-col items-center flex-1 gap-1"
          >
            <span className="text-xs text-text-secondary">
              {formatTokens(item.value)}
            </span>
            <div className="w-full relative" style={{ height: "100px" }}>
              <div
                className={`absolute bottom-0 w-full rounded-t transition-all duration-500 ${
                  isSelected ? "bg-accent" : "bg-accent/40"
                }`}
                style={{ height: `${height}%` }}
              />
              {isSelected && (
                <div
                  className="absolute inset-x-0 rounded-t ring-2 ring-accent/60"
                  style={{ bottom: 0, height: `${height}%` }}
                />
              )}
            </div>
            <span
              className={`text-xs ${
                isSelected ? "text-accent font-medium" : "text-text-tertiary"
              }`}
            >
              {item.label}
            </span>
          </div>
        );
      })}
    </div>
  );
}

// 进度条组件
function ProgressBar({ percent, color, label }: { percent: number; color: string; label: string }) {
  return (
    <div
      className="w-full h-2 bg-surface-active rounded-full overflow-hidden"
      role="progressbar"
      aria-valuenow={Math.round(percent)}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-label={label}
    >
      <div
        className={`h-full rounded-full transition-all duration-500 ${color}`}
        style={{ width: `${Math.min(percent, 100)}%` }}
      />
    </div>
  );
}

export default function Dashboard({ onClose }: { onClose?: () => void }) {
  const [stats, setStats] = useState<DashboardStats | null>(null);
  const [usage, setUsage] = useState<UsageAccountingStats | null>(null);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  // P3：安全证据日志摘要（只读观测）。失败时保持 null，不影响仪表盘其它区块。
  const [security, setSecurity] = useState<SecurityJournalSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  // 区间选择：今日/本周/本月（默认今日），点击卡片切换后，
  // 下方"输入/输出分配 / 输入命中 / 按模型分类"随所选区间联动。
  const [period, setPeriod] = useState<"today" | "week" | "month">("today");

  const fetchStats = useCallback(async () => {
    try {
      setLoading(true);
      // R7.3h: 并行加载仪表盘统计和会话列表，任一失败不影响另一个
      const [statsResult, sessionsResult, usageResult, securityResult] =
        await Promise.allSettled([
          invoke<DashboardStats>("get_dashboard_stats"),
          invoke<SessionMetadata[]>("list_sessions"),
          invoke<UsageAccountingStats>("get_dashboard_usage"),
          // P3：安全证据日志只读摘要；失败不算错误（老版本后端没有该命令）
          invoke<SecurityJournalSummary>("get_security_summary", { limit: 10 }),
        ]);
      if (!isMountedRef.current) return;
      let hasError = false;
      if (statsResult.status === "fulfilled") {
        setStats(statsResult.value);
      } else {
        hasError = true;
      }
      if (sessionsResult.status === "fulfilled") {
        setSessions(sessionsResult.value);
      } else {
        hasError = true;
      }
      if (usageResult.status === "fulfilled") {
        setUsage(usageResult.value);
      } else {
        hasError = true;
      }
      // 安全摘要是可选的观测区块：失败只意味着「没有可展示的证据」，
      // 不该让整个仪表盘报错（例如旧后端尚未注册该命令）。
      setSecurity(securityResult.status === "fulfilled" ? securityResult.value : null);
      if (hasError) {
        const failedMsg = [
          statsResult.status === "rejected" ? `统计: ${statsResult.reason}` : null,
          sessionsResult.status === "rejected" ? `会话: ${sessionsResult.reason}` : null,
          usageResult.status === "rejected" ? `用量: ${usageResult.reason}` : null,
        ].filter(Boolean).join("; ");
        setError(failedMsg);
      } else {
        setError(null);
      }
    } catch (e) {
      if (!isMountedRef.current) return;
      setError(String(e));
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  // 刷新数据（不替换整个视图，仅显示按钮 loading 状态）
  const handleRefresh = useCallback(async () => {
    setRefreshing(true);
    try {
      const [statsResult, sessionsResult, usageResult, securityResult] =
        await Promise.allSettled([
          invoke<DashboardStats>("get_dashboard_stats"),
          invoke<SessionMetadata[]>("list_sessions"),
          invoke<UsageAccountingStats>("get_dashboard_usage"),
          invoke<SecurityJournalSummary>("get_security_summary", { limit: 10 }),
        ]);
      if (!isMountedRef.current) return;
      let hasError = false;
      if (statsResult.status === "fulfilled") {
        setStats(statsResult.value);
      } else {
        hasError = true;
      }
      if (sessionsResult.status === "fulfilled") {
        setSessions(sessionsResult.value);
      } else {
        hasError = true;
      }
      if (usageResult.status === "fulfilled") {
        setUsage(usageResult.value);
      } else {
        hasError = true;
      }
      // 安全摘要是可选的观测区块：失败只意味着「没有可展示的证据」，
      // 不该让整个仪表盘报错（例如旧后端尚未注册该命令）。
      setSecurity(securityResult.status === "fulfilled" ? securityResult.value : null);
      if (hasError) {
        const failedMsg = [
          statsResult.status === "rejected" ? `统计: ${statsResult.reason}` : null,
          sessionsResult.status === "rejected" ? `会话: ${sessionsResult.reason}` : null,
          usageResult.status === "rejected" ? `用量: ${usageResult.reason}` : null,
        ].filter(Boolean).join("; ");
        setError(failedMsg);
      } else {
        setError(null);
      }
    } catch (e) {
      if (!isMountedRef.current) return;
      setError(String(e));
    } finally {
      if (isMountedRef.current) {
        setRefreshing(false);
      }
    }
  }, []);

  useEffect(() => {
    fetchStats();
  }, [fetchStats]);

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full text-text-secondary" role="status">
        <div className="text-center">
          <div className="animate-spin w-8 h-8 border-2 border-accent border-t-transparent rounded-full mx-auto mb-3" />
          <p>加载仪表盘数据...</p>
        </div>
      </div>
    );
  }

  if (error || !stats) {
    return (
      <div className="flex flex-col items-center justify-center h-full text-error gap-3" role="alert">
        <p>加载失败: {error}</p>
        <button
          onClick={handleRefresh}
          disabled={refreshing}
          className="px-3 py-1.5 text-sm text-text bg-surface-hover hover:bg-surface-active rounded-lg transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
        >
          {refreshing ? "重试中..." : "重试"}
        </button>
      </div>
    );
  }

  const { token_usage, tasks, cost, recent_activities } = stats;

  // Token 使用柱状图数据（显示原始累计值，与标签一致）
  const tokenChartData = [
    { label: "今日", value: token_usage.today },
    { label: "本周", value: token_usage.week },
    { label: "本月", value: token_usage.month },
  ];
  const tokenChartMax = Math.max(...tokenChartData.map((d) => d.value), 1);

  // 按所选区间（今日/本周/本月）聚合的子面板数据：输入/输出/缓存命中/按模型
  const periodData = {
    today: {
      input: token_usage.today_input,
      output: token_usage.today_output,
      cacheRead: token_usage.today_cache_read ?? 0,
      models: Object.entries(token_usage.today_models),
    },
    week: {
      input: token_usage.week_input,
      output: token_usage.week_output,
      cacheRead: token_usage.week_cache_read ?? 0,
      models: Object.entries(token_usage.week_models),
    },
    month: {
      input: token_usage.month_input,
      output: token_usage.month_output,
      cacheRead: token_usage.month_cache_read ?? 0,
      models: Object.entries(token_usage.month_models),
    },
  }[period];

  // 按模型分类（随所选区间）
  const periodModels = periodData.models;
  const modelMax = Math.max(...periodModels.map(([, v]) => v), 1);

  // 用量核算按模型的最大值（用于该区块的进度条归一化）
  const usageMax = usage
    ? Math.max(...usage.by_model.map((m) => m.prompt + m.completion), 1)
    : 1;

  // 输入/输出 Token 比例（随所选区间）
  const totalTokens = periodData.input + periodData.output;
  const inputPercent =
    totalTokens > 0 ? (periodData.input / totalTokens) * 100 : 0;
  // FIX: 缓存命中率分母应该是输入 token（不是 input+output）
  const cacheHitRateDenominator = periodData.input;

  // 预算使用百分比
  const budgetPercent =
    cost.budget && cost.budget > 0 ? (cost.month / cost.budget) * 100 : 0;

  // 会话概览统计
  const totalSessions = sessions.length;
  const now = new Date();
  const todaySessions = sessions.filter((s) => {
    const created = new Date(s.createdAt);
    return (
      created.getFullYear() === now.getFullYear() &&
      created.getMonth() === now.getMonth() &&
      created.getDate() === now.getDate()
    );
  }).length;
  const avgSessionLength =
    totalSessions > 0
      ? sessions.reduce((sum, s) => sum + s.messageCount, 0) / totalSessions
      : 0;

  // 工具使用 Top 5（来自后端真实工具调用统计）
  const topTools = (stats.tool_usage || []).slice(0, 5);
  const maxToolCount = topTools.length > 0 ? topTools[0].count : 1;

  // 效率指标
  const completedTasks = tasks.filter((t) => t.status === "completed").length;
  const failedTasks = tasks.filter((t) => t.status === "failed").length;
  const totalFinishedTasks = completedTasks + failedTasks;
  const toolSuccessRate =
    totalFinishedTasks > 0 ? (completedTasks / totalFinishedTasks) * 100 : 0;
  // 平均响应时间：优先使用后端基于事件时间戳统计的真实推理时长
  const avgResponseMs = stats.avg_response_ms ?? null;
  const avgResponseMin = avgResponseMs != null ? avgResponseMs / 60000 : 0;

  return (
    <div className="h-full overflow-auto p-7 bg-surface">
      <div className="flex items-center justify-between mb-7">
        <div>
          <p className="text-2xs font-semibold uppercase tracking-[0.16em] text-accent mb-1">Overview</p>
          <h2 className="text-xl font-semibold tracking-[-0.02em] text-text">项目仪表盘</h2>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={handleRefresh}
            disabled={refreshing}
            className="rounded-md p-2 text-text-secondary hover:text-text hover:bg-surface-hover transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
            title="刷新数据"
            aria-label="刷新数据"
          >
            <FiRefreshCw className={`w-4 h-4 ${refreshing ? "animate-spin" : ""}`} />
          </button>
          {onClose && (
            <button
              onClick={onClose}
              className="rounded-md p-2 text-text-secondary hover:text-text hover:bg-surface-hover transition-colors"
              title="关闭仪表盘"
              aria-label="关闭仪表盘"
            >
              <FiX className="w-4 h-4" />
            </button>
          )}
        </div>
      </div>

      <div className="flex gap-6 items-start">
        {/* 左列：任务进度 + 最近活动 */}
        <div className="w-[400px] flex-shrink-0 space-y-6">
          {/* 任务进度 */}
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
            <div className="flex items-center gap-2 mb-4">
              <FiActivity className="w-5 h-5 text-success" />
              <h3 className="text-base font-medium text-text">任务进度</h3>
            </div>

            {tasks.length === 0 ? (
              <p className="text-sm text-text-tertiary">暂无任务</p>
            ) : (
              <div className="space-y-3">
                {tasks.map((task) => (
                  <div
                    key={task.id}
                    className="bg-surface-active rounded p-3 border border-border/50"
                  >
                    <div className="flex items-center gap-2 mb-1">
                      <TaskStatusIcon status={task.status} />
                      <span className="text-sm text-text flex-1 truncate">
                        {task.description}
                      </span>
                      <span
                        className={`text-xs px-2 py-0.5 rounded ${
                          task.status === "active"
                            ? "bg-info/15 text-info"
                            : task.status === "completed"
                            ? "bg-success/15 text-success"
                            : "bg-error/15 text-error"
                        }`}
                      >
                        {task.status === "active"
                          ? "进行中"
                          : task.status === "completed"
                          ? "已完成"
                          : "失败"}
                      </span>
                    </div>
                    <div className="flex items-center justify-between text-xs text-text-tertiary">
                      <span>
                        Token 消耗: {formatTokens(task.tokens_used)}
                      </span>
                      <span>
                        {new Date(task.created_at).toLocaleString("zh-CN")}
                      </span>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>

          {/* 最近活动 */}
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
            <div className="flex items-center gap-2 mb-4">
              <FiClock className="w-5 h-5 text-info" />
              <h3 className="text-base font-medium text-text">最近活动</h3>
            </div>

            {recent_activities.length === 0 ? (
              <p className="text-sm text-text-tertiary">暂无活动记录</p>
            ) : (
              <div className="space-y-2">
                {recent_activities.map((activity) => (
                  <div
                    key={activity.id}
                    className="flex items-start gap-2 py-2 border-b border-border/30 last:border-0"
                  >
                    <ActivityIcon action={activity.action} />
                    <div className="flex-1 min-w-0">
                      <div className="flex items-center gap-2">
                        <span className="text-xs text-text-secondary">
                          {activity.action}
                        </span>
                        <span className="text-xs text-text-tertiary truncate">
                          {activity.target}
                        </span>
                      </div>
                      <div className="flex items-center gap-3 text-xs text-text-tertiary mt-0.5">
                        <span>
                          {new Date(activity.timestamp).toLocaleString("zh-CN")}
                        </span>
                        <span>
                          {formatTokens(activity.tokens_used)} tokens
                        </span>
                      </div>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>

        {/* 右列：其余5项 */}
        <div className="flex-1 space-y-6">
          {/* Token 使用统计 */}
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
            <div className="flex items-center gap-2 mb-4">
              <FiTrendingUp className="w-5 h-5 text-accent" />
              <h3 className="text-base font-medium text-text">Token 使用统计</h3>
            </div>

            {/* 概览数字（可点击切换区间，联动下方子面板） */}
            <div className="grid grid-cols-3 gap-3 mb-4" role="tablist">
              {(
                [
                  { key: "today" as const, label: "今日", value: token_usage.today },
                  { key: "week" as const, label: "本周", value: token_usage.week },
                  { key: "month" as const, label: "本月", value: token_usage.month },
                ] as const
              ).map((c) => {
                const selected = period === c.key;
                return (
                  <button
                    key={c.key}
                    onClick={() => setPeriod(c.key)}
                    role="tab"
                    aria-selected={selected}
                    title={selected ? `${c.label}（当前选中）` : `查看${c.label}用量`}
                    className={`rounded p-3 text-center transition-colors cursor-pointer ${
                      selected
                        ? "bg-accent/10 border border-accent/50"
                        : "bg-surface-active border border-transparent hover:bg-surface-hover hover:border-border"
                    }`}
                  >
                    <p className="text-xs text-text-secondary mb-1">{c.label}</p>
                    <p
                      className={`text-lg font-semibold ${
                        selected ? "text-accent" : "text-text"
                      }`}
                    >
                      {formatTokens(c.value)}
                    </p>
                  </button>
                );
              })}
            </div>

            {/* 柱状图 - 日均用量（高亮当前选中区间） */}
            <p className="text-xs text-text-tertiary mb-2">日均 Token 用量</p>
            <BarChart
              data={tokenChartData}
              maxVal={tokenChartMax}
              highlight={{
                today: "今日",
                week: "本周",
                month: "本月",
              }[period]}
            />

            {/* 输入/输出分配（随所选区间联动） */}
            <div className="mt-4">
              <p className="text-xs text-text-tertiary mb-2">
                输入/输出分配（{{
                  today: "今日",
                  week: "本周",
                  month: "本月",
                }[period]}
                ）
              </p>
              <div className="flex items-center gap-3">
                <div className="flex-1">
                  <ProgressBar
                    percent={inputPercent}
                    color="bg-accent"
                    label="输入/输出 Token 分配"
                  />
                </div>
                <span className="text-xs text-text-secondary w-24 text-right">
                  输入 {periodData.input.toLocaleString()} / 输出{" "}
                  {periodData.output.toLocaleString()}
                </span>
              </div>
            </div>

            {/* 缓存命中统计（prompt cache，随所选区间联动） */}
            <div className="mt-4 rounded-md bg-surface-active p-3">
              <div className="flex items-center justify-between mb-1">
                <span className="text-xs text-text">输入命中（缓存）</span>
                <span className="text-xs font-semibold text-success">
                  {formatTokens(periodData.cacheRead)} tokens (
                  {cacheHitRateDenominator > 0
                    ? Math.min(
                        100,
                        Math.round((periodData.cacheRead / cacheHitRateDenominator) * 100)
                      )
                    : 0}
                  %)
                </span>
              </div>
              <ProgressBar
                percent={
                  cacheHitRateDenominator > 0
                    ? Math.min(100, (periodData.cacheRead / cacheHitRateDenominator) * 100)
                    : 0
                }
                color="bg-success"
                label="命中缓存的输入 Token 占比"
              />
            </div>

            {/* 输出速度（TPS）—— 追加在输入命中显示之后 */}
            {stats.tps != null && (
              <div className="mt-4 rounded-md bg-surface-active p-3">
                <div className="flex items-center justify-between">
                  <span className="text-xs text-text">输出速度（TPS）</span>
                  <span className="text-xs font-semibold text-info">
                    {stats.tps.toFixed(2)} tok/s
                  </span>
                </div>
              </div>
            )}

            {/* 按模型分类（随所选区间联动） */}
            {periodModels.length > 0 && (
              <div className="mt-4">
                <p className="text-xs text-text-tertiary mb-2">按模型分类</p>
                <div className="space-y-2">
                  {periodModels.map(([model, tokens]) => (
                    <div key={model}>
                      <div className="flex justify-between text-xs mb-1">
                        <span className="text-text-secondary">{model}</span>
                        <span className="text-text-secondary">
                          {formatTokens(tokens)}
                        </span>
                      </div>
                      <ProgressBar
                        percent={(tokens / modelMax) * 100}
                        color="bg-accent"
                        label={`Token 使用量：${model}`}
                      />
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>

          {/* 成本估算 */}
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
            <div className="flex items-center gap-2 mb-4">
              <FiDollarSign className="w-5 h-5 text-warning" />
              <h3 className="text-base font-medium text-text">成本估算</h3>
            </div>

            <div className="grid grid-cols-3 gap-3 mb-4">
              <div className="bg-surface-active rounded p-3 text-center">
                <p className="text-xs text-text-secondary mb-1">今日</p>
                <p className="text-lg font-semibold text-text">
                  {formatCost(cost.today, cost.currency)}
                </p>
              </div>
              <div className="bg-surface-active rounded p-3 text-center">
                <p className="text-xs text-text-secondary mb-1">本周</p>
                <p className="text-lg font-semibold text-text">
                  {formatCost(cost.week, cost.currency)}
                </p>
              </div>
              <div className="bg-surface-active rounded p-3 text-center">
                <p className="text-xs text-text-secondary mb-1">本月</p>
                <p className="text-lg font-semibold text-text">
                  {formatCost(cost.month, cost.currency)}
                </p>
              </div>
            </div>

            {/* 预算使用 */}
            {cost.budget !== null && cost.budget > 0 && (
              <div>
                <div className="flex justify-between text-xs mb-1">
                  <span className="text-text-secondary">预算使用</span>
                  <span className="text-text-secondary">
                    {budgetPercent.toFixed(1)}% ({formatCost(cost.month, cost.currency)} / {formatCost(cost.budget, cost.currency)})
                  </span>
                </div>
                <ProgressBar
                  percent={budgetPercent}
                  color={
                    budgetPercent > 90
                      ? "bg-error"
                      : budgetPercent > 70
                      ? "bg-warning"
                      : "bg-success"
                  }
                  label="预算使用"
                />
              </div>
            )}
          </div>

          {/* 安全证据（P3）：证据日志此前只写不读，命中规则后只能靠人翻 JSONL */}
          {security && security.total > 0 && (
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
              <div className="flex items-center gap-2 mb-4">
                <FiShield className="w-5 h-5 text-warning" />
                <h3 className="text-base font-medium text-text">
                  安全证据（近 {security.total} 条）
                </h3>
              </div>

              <div className="grid grid-cols-3 gap-3 mb-4">
                <div className="bg-surface-active rounded p-3 text-center">
                  <p className="text-xs text-text-secondary mb-1">可疑</p>
                  <p className="text-lg font-semibold text-text">{security.suspicious}</p>
                </div>
                <div className="bg-surface-active rounded p-3 text-center">
                  <p className="text-xs text-text-secondary mb-1">已标记</p>
                  <p className="text-lg font-semibold text-warning">{security.flagged}</p>
                </div>
                <div className="bg-surface-active rounded p-3 text-center">
                  <p className="text-xs text-text-secondary mb-1">已阻断</p>
                  <p className="text-lg font-semibold text-error">{security.blocked}</p>
                </div>
              </div>

              {security.recent.length > 0 && (
                <div className="space-y-2">
                  {security.recent.map((entry, idx) => (
                    <div
                      key={`${entry.time}-${idx}`}
                      className="flex items-center justify-between text-xs"
                    >
                      <span className="text-text-secondary">{entry.tool}</span>
                      <span
                        className={
                          entry.verdict === "blocked"
                            ? "text-error font-medium"
                            : entry.verdict === "flagged"
                              ? "text-warning font-medium"
                              : "text-text-tertiary"
                        }
                      >
                        {SECURITY_VERDICT_LABEL[entry.verdict] ?? entry.verdict}
                        {entry.signals.length > 0 && `（${entry.signals.join(", ")}）`}
                      </span>
                    </div>
                  ))}
                </div>
              )}

              {/* 面板不承载参数原文：证据正文请在 security_journal.jsonl（已脱敏）查看 */}
              <p className="text-xs text-text-tertiary mt-3">
                参数原文不入面板，证据正文见 ~/.sinocode/security/security_journal.jsonl
              </p>
            </div>
          )}

          {/* 用量核算（持久账本） */}
          {usage && (
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
              <div className="flex items-center gap-2 mb-4">
                <FiActivity className="w-5 h-5 text-accent" />
                <h3 className="text-base font-medium text-text">用量核算（持久账本）</h3>
              </div>

              {/* 概览数字：今日 / 本月 / 总计 */}
              <div className="grid grid-cols-3 gap-3 mb-4">
                <div className="bg-surface-active rounded p-3 text-center">
                  <p className="text-xs text-text-secondary mb-1">今日</p>
                  <p className="text-lg font-semibold text-text">
                    {formatTokens(usage.today_input + usage.today_output)}
                  </p>
                  <p className="text-xs text-success mt-1">
                    {formatCost(usage.today_cost, "CNY")}
                  </p>
                </div>
                <div className="bg-surface-active rounded p-3 text-center">
                  <p className="text-xs text-text-secondary mb-1">本月</p>
                  <p className="text-lg font-semibold text-text">
                    {formatTokens(usage.month_input + usage.month_output)}
                  </p>
                  <p className="text-xs text-success mt-1">
                    {formatCost(usage.month_cost, "CNY")}
                  </p>
                </div>
                <div className="bg-surface-active rounded p-3 text-center">
                  <p className="text-xs text-text-secondary mb-1">总计</p>
                  <p className="text-lg font-semibold text-text">
                    {formatTokens(usage.all_input + usage.all_output)}
                  </p>
                  <p className="text-xs text-success mt-1">
                    {formatCost(usage.all_cost, "CNY")}
                  </p>
                </div>
              </div>

              {/* 输入/输出 + 缓存命中 */}
              <div className="rounded-md bg-surface-active p-3">
                <div className="grid grid-cols-3 gap-2 text-center text-xs">
                  <div>
                    <p className="text-text-secondary mb-1">输入</p>
                    <p className="font-medium text-text">
                      {usage.all_input.toLocaleString()}
                    </p>
                  </div>
                  <div>
                    <p className="text-text-secondary mb-1">输出</p>
                    <p className="font-medium text-text">
                      {usage.all_output.toLocaleString()}
                    </p>
                  </div>
                  <div>
                    <p className="text-text-secondary mb-1">缓存命中</p>
                    <p className="font-medium text-success">
                      {(() => {
                        // FIX: cache_hit rate denominator = all_input (prompt already includes cache_hit)
                        const allInputForRate = usage.all_input > 0
                          ? usage.all_input
                          : usage.cache_hit + usage.cache_miss;
                        const pct =
                          allInputForRate > 0 ? Math.min(100, Math.round((usage.cache_hit / allInputForRate) * 100)) : 0;
                        return `${formatTokens(usage.cache_hit)} (${pct}%)`;
                      })()}
                    </p>
                  </div>
                </div>
              </div>

              {/* 按模型分类 */}
              {usage.by_model.length > 0 && (
                <div className="mt-4">
                  <p className="text-xs text-text-tertiary mb-2">按模型用量</p>
                  <div className="space-y-2">
                    {usage.by_model.map((m) => {
                      const mc = m.prompt + m.completion;
                      return (
                        <div key={m.model}>
                          <div className="flex justify-between text-xs mb-1">
                            <span className="text-text-secondary">{m.model}</span>
                            <span className="text-text-secondary">
                              {formatTokens(mc)} / {formatCost(m.cost_usd, "CNY")}
                            </span>
                          </div>
                          <ProgressBar
                            percent={usageMax > 0 ? (mc / usageMax) * 100 : 0}
                            color="bg-accent"
                            label={`用量：${m.model}`}
                          />
                        </div>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          )}

          {/* 会话概览 */}
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
            <div className="flex items-center gap-2 mb-4">
              <FiMessageSquare className="w-5 h-5 text-info" />
              <h3 className="text-base font-medium text-text">会话概览</h3>
            </div>
            <div className="grid grid-cols-3 gap-3">
              <div className="bg-surface-active rounded p-3 text-center">
                <p className="text-xs text-text-secondary mb-1">总会话</p>
                <p className="text-lg font-semibold text-text">{totalSessions}</p>
              </div>
              <div className="bg-surface-active rounded p-3 text-center">
                <p className="text-xs text-text-secondary mb-1">今日</p>
                <p className="text-lg font-semibold text-text">{todaySessions}</p>
              </div>
              <div className="bg-surface-active rounded p-3 text-center">
                <p className="text-xs text-text-secondary mb-1">平均消息</p>
                <p className="text-lg font-semibold text-text">
                  {avgSessionLength.toFixed(1)}
                </p>
              </div>
            </div>
          </div>

          {/* 工具使用统计 */}
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
            <div className="flex items-center gap-2 mb-4">
              <FiTool className="w-5 h-5 text-accent" />
              <h3 className="text-base font-medium text-text">工具使用 Top 5</h3>
            </div>
            {topTools.length === 0 ? (
              <p className="text-sm text-text-tertiary">暂无工具使用记录</p>
            ) : (
              <div className="space-y-2">
                {topTools.map((tool) => {
                  const percent = (tool.count / maxToolCount) * 100;
                  return (
                    <div key={tool.name}>
                      <div className="flex justify-between text-xs mb-1">
                        <span className="text-text-secondary truncate">
                          {tool.name}
                        </span>
                        <span className="text-text-secondary">{tool.count} 次</span>
                      </div>
                      <ProgressBar percent={percent} color="bg-accent" label={`工具使用次数：${tool.name}`} />
                    </div>
                  );
                })}
              </div>
            )}
          </div>

          {/* 效率指标 */}
          <div className="bg-surface-secondary/75 rounded-xl border border-border p-5 shadow-panel">
            <div className="flex items-center gap-2 mb-4">
              <FiTrendingUp className="w-5 h-5 text-success" />
              <h3 className="text-base font-medium text-text">效率指标</h3>
            </div>
            <div className="grid grid-cols-2 gap-3">
              <div className="bg-surface-active rounded p-3 text-center">
                <p className="text-xs text-text-secondary mb-1">平均响应时间</p>
                <p className="text-lg font-semibold text-text">
                  {avgResponseMin > 0
                    ? avgResponseMin < 1
                      ? `${(avgResponseMin * 60).toFixed(1)} 秒`
                      : `${avgResponseMin.toFixed(1)} 分钟`
                    : "—"}
                </p>
              </div>
              <div className="bg-surface-active rounded p-3 text-center">
                <p className="text-xs text-text-secondary mb-1">工具调用成功率</p>
                <p className="text-lg font-semibold text-text">
                  {totalFinishedTasks > 0
                    ? `${toolSuccessRate.toFixed(1)}%`
                    : "—"}
                </p>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
