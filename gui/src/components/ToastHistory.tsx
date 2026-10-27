// =============================================================================
// SinoCode GUI - 提示记录面板
// =============================================================================
//
// 「帮助 → 提示记录」打开的工具 Tab：以列表形式展示应用启动以来所有 toast
// 提示。提示本身会在几秒后消失，但这里保留完整历史（时间、类型、内容），
// 最新一条排在最上面。

import { useMemo, useState } from "react";
import {
  FiBell,
  FiCheckCircle,
  FiXCircle,
  FiAlertTriangle,
  FiInfo,
  FiTrash2,
} from "react-icons/fi";
import {
  clearToastHistory,
  useToastHistory,
  type ToastRecord,
  type ToastType,
} from "./Toast";

interface ToastHistoryProps {
  onClose?: () => void;
}

const TYPE_META: Record<
  ToastType,
  { label: string; icon: React.ReactNode; badge: string }
> = {
  success: {
    label: "成功",
    icon: <FiCheckCircle className="w-3.5 h-3.5" />,
    badge: "bg-green-500/10 text-green-500 border-green-500/30",
  },
  error: {
    label: "错误",
    icon: <FiXCircle className="w-3.5 h-3.5" />,
    badge: "bg-red-500/10 text-red-500 border-red-500/30",
  },
  warning: {
    label: "警告",
    icon: <FiAlertTriangle className="w-3.5 h-3.5" />,
    badge: "bg-amber-500/10 text-amber-500 border-amber-500/30",
  },
  info: {
    label: "信息",
    icon: <FiInfo className="w-3.5 h-3.5" />,
    badge: "bg-blue-500/10 text-blue-500 border-blue-500/30",
  },
};

const FILTERS: Array<{ value: ToastType | "all"; label: string }> = [
  { value: "all", label: "全部" },
  { value: "success", label: "成功" },
  { value: "error", label: "错误" },
  { value: "warning", label: "警告" },
  { value: "info", label: "信息" },
];

/// 时间显示：当天只显示时分秒，跨天补上日期
export function formatToastTime(timestamp: number): string {
  const date = new Date(timestamp);
  if (Number.isNaN(date.getTime())) return "";
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  return date.toLocaleString(
    "zh-CN",
    sameDay
      ? {
          hour12: false,
          hour: "2-digit",
          minute: "2-digit",
          second: "2-digit",
        }
      : {
          hour12: false,
          month: "2-digit",
          day: "2-digit",
          hour: "2-digit",
          minute: "2-digit",
          second: "2-digit",
        },
  );
}

function ToastRow({ record }: { record: ToastRecord }) {
  const meta = TYPE_META[record.type];
  return (
    <div
      className="flex items-start gap-3 px-3 py-2 border-b border-border/60 hover:bg-surface-hover/40 transition-colors"
      data-testid="toast-history-row"
    >
      <span className="w-[92px] shrink-0 pt-0.5 font-mono text-2xs text-text-tertiary tabular-nums">
        {formatToastTime(record.createdAt)}
      </span>
      <span
        className={`mt-0.5 inline-flex items-center gap-1 px-1.5 py-0.5 rounded border text-2xs shrink-0 ${meta.badge}`}
      >
        {meta.icon}
        {meta.label}
      </span>
      <div className="flex-1 min-w-0">
        <div className="text-xs text-text break-words whitespace-pre-line leading-relaxed">
          {record.message}
        </div>
        {record.action && (
          <div className="mt-0.5 text-2xs text-text-tertiary">
            操作：{record.action.label}
          </div>
        )}
      </div>
    </div>
  );
}

export default function ToastHistory({ onClose }: ToastHistoryProps) {
  const history = useToastHistory();
  const [filter, setFilter] = useState<ToastType | "all">("all");

  // 历史本身已按最新在前存储；这里只做筛选，不改变顺序。
  const filtered = useMemo(
    () => (filter === "all" ? history : history.filter((r) => r.type === filter)),
    [history, filter],
  );

  return (
    <div className="flex flex-col h-full bg-surface-secondary">
      {/* 顶部标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <div className="flex items-center gap-2">
          <FiBell className="w-4 h-4 text-accent" />
          <span className="text-sm font-medium text-text">提示记录</span>
          <span className="text-xs text-text-tertiary">
            ({filtered.length}/{history.length})
          </span>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={clearToastHistory}
            disabled={history.length === 0}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-red-500 transition-colors disabled:opacity-40 disabled:hover:bg-transparent disabled:hover:text-text-secondary"
            title="清空提示记录"
            aria-label="清空提示记录"
          >
            <FiTrash2 className="w-3.5 h-3.5" />
          </button>
          {onClose && (
            <button
              onClick={onClose}
              className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
              title="关闭"
              aria-label="关闭提示记录"
            >
              ✕
            </button>
          )}
        </div>
      </div>

      {/* 类型筛选 */}
      <div className="flex gap-1 px-3 py-2 border-b border-border flex-wrap">
        {FILTERS.map((f) => (
          <button
            key={f.value}
            onClick={() => setFilter(f.value)}
            className={`px-2 py-0.5 text-xs rounded border transition-colors ${
              filter === f.value
                ? "bg-accent text-white border-accent"
                : "border-border text-text-secondary hover:bg-surface-hover"
            }`}
          >
            {f.label}
          </button>
        ))}
      </div>

      {/* 列表 */}
      <div className="flex-1 overflow-y-auto" data-testid="toast-history-list">
        {filtered.length === 0 ? (
          <div className="flex flex-col items-center justify-center h-full text-text-tertiary text-sm gap-2">
            <FiBell className="w-8 h-8 opacity-40" />
            <span>{history.length === 0 ? "暂无提示记录" : "该类型暂无提示"}</span>
          </div>
        ) : (
          filtered.map((record) => <ToastRow key={record.id} record={record} />)
        )}
      </div>
    </div>
  );
}
