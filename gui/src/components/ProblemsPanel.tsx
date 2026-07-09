import { useState, useMemo, useCallback } from "react";
import { FiAlertCircle, FiAlertTriangle, FiInfo, FiX, FiFilter } from "react-icons/fi";
import { accessibleClick } from "../utils/a11y";

export interface DiagnosticItem {
  severity: string;
  message: string;
  line: number;
  column: number;
  endLine: number;
  endColumn: number;
  code?: string | null;
  filePath: string;
}

interface ProblemsPanelProps {
  diagnostics: DiagnosticItem[];
  onJumpTo: (filePath: string, line: number, column: number) => void;
  onClose: () => void;
}

type SeverityFilter = "all" | "error" | "warning" | "info";

function SeverityIcon({ severity }: { severity: string }) {
  switch (severity) {
    case "error":
      return <FiAlertCircle className="w-3.5 h-3.5 text-error flex-shrink-0" />;
    case "warning":
      return <FiAlertTriangle className="w-3.5 h-3.5 text-warning flex-shrink-0" />;
    default:
      return <FiInfo className="w-3.5 h-3.5 text-info flex-shrink-0" />;
  }
}

export default function ProblemsPanel({ diagnostics, onJumpTo, onClose }: ProblemsPanelProps) {
  const [filter, setFilter] = useState<SeverityFilter>("all");

  const stats = useMemo(() => {
    let errors = 0;
    let warnings = 0;
    let infos = 0;
    for (const d of diagnostics) {
      if (d.severity === "error") errors++;
      else if (d.severity === "warning") warnings++;
      else infos++;
    }
    return { errors, warnings, infos, total: diagnostics.length };
  }, [diagnostics]);

  const filtered = useMemo(() => {
    if (filter === "all") return diagnostics;
    return diagnostics.filter((d) => d.severity === filter);
  }, [diagnostics, filter]);

  const getFileName = useCallback((path: string) => {
    return path.split(/[\\/]/).pop() || path;
  }, []);

  return (
    <div className="flex flex-col h-full bg-surface-secondary">
      <div className="flex items-center justify-between px-3 py-1.5 border-b border-border">
        <div className="flex items-center gap-3 text-xs">
          <span className="flex items-center gap-1">
            <FiAlertCircle className="w-3.5 h-3.5 text-error" />
            <span className="text-text-secondary">{stats.errors}</span>
            <span className="text-text-tertiary">错误</span>
          </span>
          <span className="flex items-center gap-1">
            <FiAlertTriangle className="w-3.5 h-3.5 text-warning" />
            <span className="text-text-secondary">{stats.warnings}</span>
            <span className="text-text-tertiary">警告</span>
          </span>
          {stats.infos > 0 && (
            <span className="flex items-center gap-1">
              <FiInfo className="w-3.5 h-3.5 text-info" />
              <span className="text-text-secondary">{stats.infos}</span>
            </span>
          )}
        </div>
        <div className="flex items-center gap-1">
          <FiFilter className="w-3 h-3 text-text-tertiary" />
          {(["all", "error", "warning", "info"] as SeverityFilter[]).map((f) => (
            <button
              key={f}
              onClick={() => setFilter(f)}
              className={`px-1.5 py-0.5 text-[10px] rounded transition-colors ${
                filter === f
                  ? "bg-accent/20 text-accent"
                  : "text-text-tertiary hover:bg-surface-hover"
              }`}
            >
              {f === "all" ? "全部" : f === "error" ? "错误" : f === "warning" ? "警告" : "信息"}
            </button>
          ))}
          <button
            onClick={onClose}
            className="p-1 ml-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
            title="关闭"
            aria-label="关闭问题面板"
          >
            <FiX className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>
      <div className="flex-1 overflow-auto">
        {filtered.length === 0 ? (
          <div className="flex flex-col items-center justify-center h-full text-text-tertiary text-xs">
            <FiAlertCircle className="w-6 h-6 mb-1 opacity-50" />
            {stats.total === 0 ? "无诊断信息" : "无匹配的诊断"}
          </div>
        ) : (
          <div role="list" className="divide-y divide-border">
            {filtered.map((d, i) => (
              <div
                key={i}
                className="flex items-start gap-2 px-3 py-1.5 hover:bg-surface-hover cursor-pointer transition-colors"
                {...accessibleClick(() => onJumpTo(d.filePath, d.line, d.column))}
              >
                <SeverityIcon severity={d.severity} />
                <div className="flex-1 min-w-0">
                  <span className="text-xs text-text break-all">{d.message}</span>
                  <div className="flex items-center gap-2 mt-0.5">
                    <span className="text-[10px] text-text-tertiary truncate">
                      {getFileName(d.filePath)}
                    </span>
                    <span className="text-[10px] text-text-tertiary">
                      :{d.line}:{d.column}
                    </span>
                    {d.code && (
                      <span className="text-[10px] text-accent">{d.code}</span>
                    )}
                  </div>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
