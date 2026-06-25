import { useState, useEffect, useCallback } from "react";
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
} from "react-icons/fi";
import type { DashboardStats } from "../types";

// 格式化 Token 数量
function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return n.toString();
}

// 格式化成本
function formatCost(n: number, currency: string): string {
  return `${currency} $${n.toFixed(2)}`;
}

// 任务状态图标
function TaskStatusIcon({ status }: { status: string }) {
  switch (status) {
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
}: {
  data: { label: string; value: number }[];
  maxVal: number;
}) {
  return (
    <div className="flex items-end gap-2 h-32">
      {data.map((item) => {
        const height = maxVal > 0 ? (item.value / maxVal) * 100 : 0;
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
                className="absolute bottom-0 w-full rounded-t bg-accent/70 transition-all duration-500"
                style={{ height: `${height}%` }}
              />
            </div>
            <span className="text-xs text-text-tertiary">{item.label}</span>
          </div>
        );
      })}
    </div>
  );
}

// 进度条组件
function ProgressBar({ percent, color }: { percent: number; color: string }) {
  return (
    <div className="w-full h-2 bg-surface-active rounded-full overflow-hidden">
      <div
        className={`h-full rounded-full transition-all duration-500 ${color}`}
        style={{ width: `${Math.min(percent, 100)}%` }}
      />
    </div>
  );
}

export default function Dashboard() {
  const [stats, setStats] = useState<DashboardStats | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  const fetchStats = useCallback(async () => {
    try {
      setLoading(true);
      const data = await invoke<DashboardStats>("get_dashboard_stats");
      setStats(data);
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  // 刷新数据（不替换整个视图，仅显示按钮 loading 状态）
  const handleRefresh = useCallback(async () => {
    setRefreshing(true);
    try {
      const data = await invoke<DashboardStats>("get_dashboard_stats");
      setStats(data);
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    fetchStats();
  }, [fetchStats]);

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full text-text-secondary">
        <div className="text-center">
          <div className="animate-spin w-8 h-8 border-2 border-accent border-t-transparent rounded-full mx-auto mb-3" />
          <p>加载仪表盘数据...</p>
        </div>
      </div>
    );
  }

  if (error || !stats) {
    return (
      <div className="flex items-center justify-center h-full text-error">
        <p>加载失败: {error}</p>
      </div>
    );
  }

  const { token_usage, tasks, cost, recent_activities } = stats;

  // Token 使用柱状图数据
  const tokenChartData = [
    { label: "今日", value: token_usage.today },
    { label: "本周", value: token_usage.week / 7 },
    { label: "本月", value: token_usage.month / 30 },
  ];
  const tokenChartMax = Math.max(...tokenChartData.map((d) => d.value), 1);

  // 按模型分类的用量
  const modelEntries = Object.entries(token_usage.by_model);
  const modelMax = Math.max(...modelEntries.map(([, v]) => v), 1);

  // 输入/输出 Token 比例
  const totalTokens = token_usage.input_tokens + token_usage.output_tokens;
  const inputPercent =
    totalTokens > 0 ? (token_usage.input_tokens / totalTokens) * 100 : 0;

  // 预算使用百分比
  const budgetPercent =
    cost.budget && cost.budget > 0 ? (cost.month / cost.budget) * 100 : 0;

  return (
    <div className="h-full overflow-auto p-6 bg-surface">
      <div className="flex items-center justify-between mb-6">
        <h2 className="text-xl font-semibold text-text">项目仪表盘</h2>
        <button
          onClick={handleRefresh}
          disabled={refreshing}
          className="p-2 text-text-secondary hover:text-text hover:bg-surface-hover rounded-lg transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          title="刷新数据"
        >
          <FiRefreshCw className={`w-4 h-4 ${refreshing ? "animate-spin" : ""}`} />
        </button>
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
        {/* Token 使用统计 */}
        <div className="bg-surface-secondary rounded-lg border border-border p-4">
          <div className="flex items-center gap-2 mb-4">
            <FiTrendingUp className="w-5 h-5 text-accent" />
            <h3 className="text-base font-medium text-text">Token 使用统计</h3>
          </div>

          {/* 概览数字 */}
          <div className="grid grid-cols-3 gap-3 mb-4">
            <div className="bg-surface-active rounded p-3 text-center">
              <p className="text-xs text-text-secondary mb-1">今日</p>
              <p className="text-lg font-semibold text-text">
                {formatTokens(token_usage.today)}
              </p>
            </div>
            <div className="bg-surface-active rounded p-3 text-center">
              <p className="text-xs text-text-secondary mb-1">本周</p>
              <p className="text-lg font-semibold text-text">
                {formatTokens(token_usage.week)}
              </p>
            </div>
            <div className="bg-surface-active rounded p-3 text-center">
              <p className="text-xs text-text-secondary mb-1">本月</p>
              <p className="text-lg font-semibold text-text">
                {formatTokens(token_usage.month)}
              </p>
            </div>
          </div>

          {/* 柱状图 - 日均用量 */}
          <p className="text-xs text-text-tertiary mb-2">日均 Token 用量</p>
          <BarChart
            data={tokenChartData}
            maxVal={tokenChartMax}
          />

          {/* 输入/输出分配 */}
          <div className="mt-4">
            <p className="text-xs text-text-tertiary mb-2">
              输入/输出分配
            </p>
            <div className="flex items-center gap-3">
              <div className="flex-1">
                <ProgressBar
                  percent={inputPercent}
                  color="bg-accent"
                />
              </div>
              <span className="text-xs text-text-secondary w-24 text-right">
                输入 {formatTokens(token_usage.input_tokens)} / 输出{" "}
                {formatTokens(token_usage.output_tokens)}
              </span>
            </div>
          </div>

          {/* 按模型分类 */}
          {modelEntries.length > 0 && (
            <div className="mt-4">
              <p className="text-xs text-text-tertiary mb-2">按模型分类</p>
              <div className="space-y-2">
                {modelEntries.map(([model, tokens]) => (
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
                    />
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>

        {/* 任务进度 */}
        <div className="bg-surface-secondary rounded-lg border border-border p-4">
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

        {/* 成本估算 */}
        <div className="bg-surface-secondary rounded-lg border border-border p-4">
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
              />
            </div>
          )}
        </div>

        {/* 最近活动 */}
        <div className="bg-surface-secondary rounded-lg border border-border p-4">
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
    </div>
  );
}
