// =============================================================================
// SinoCode GUI - ChatPanel 子模块：任务进度条
// =============================================================================

import { memo, useState, useRef, useEffect, useMemo } from "react";
import type { ReactNode } from "react";
import { FiChevronDown, FiChevronRight, FiCheck } from "react-icons/fi";
import { type AgentApi } from "../../hooks/useAgent";

/// 轻量级行内 Markdown 渲染：处理 **加粗**、*斜体*、`代码`，用于任务进度条步骤标签
const InlineMarkdown = memo(function InlineMarkdown({ text }: { text: string }) {
  const parts = useMemo(() => {
    const tokens: ReactNode[] = [];
    const regex = /(\*\*[^*]+\*\*|\*[^*]+\*|`[^`]+`)/g;
    let last = 0;
    let key = 0;
    let m: RegExpExecArray | null;
    while ((m = regex.exec(text)) !== null) {
      if (m.index > last) tokens.push(text.slice(last, m.index));
      const tok = m[0];
      if (tok.startsWith("**")) {
        tokens.push(
          <strong key={key++} className="font-semibold">
            {tok.slice(2, -2)}
          </strong>
        );
      } else if (tok.startsWith("`")) {
        tokens.push(
          <code key={key++} className="px-1 py-0.5 rounded bg-surface-hover text-accent text-[0.9em]">
            {tok.slice(1, -1)}
          </code>
        );
      } else {
        tokens.push(<em key={key++}>{tok.slice(1, -1)}</em>);
      }
      last = m.index + tok.length;
    }
    if (last < text.length) tokens.push(text.slice(last));
    return tokens;
  }, [text]);
  return <>{parts}</>;
});

/// 吸附在聊天窗口顶部的「任务进度」折叠条：一行显示总进度，点击展开勾选式步骤清单
export const TaskProgressBar = memo(function TaskProgressBar({ agent }: { agent: AgentApi }) {
  const { taskSteps } = agent;
  const [expanded, setExpanded] = useState(false);
  const barRef = useRef<HTMLDivElement>(null);

  const steps = taskSteps?.steps ?? [];
  const done = Math.max(0, Math.min(taskSteps?.current ?? 0, steps.length));

  // 点击展开区域以外的区域时折叠
  useEffect(() => {
    if (!expanded) return;
    const onDown = (e: MouseEvent) => {
      if (barRef.current && !barRef.current.contains(e.target as Node)) {
        setExpanded(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [expanded]);

  // 尚无任务步骤计划时不显示
  if (steps.length === 0) return null;

  return (
    <div
      ref={barRef}
      className="shrink-0 border-t border-divider bg-surface z-10"
    >
      <button
        type="button"
        onClick={() => setExpanded((v) => !v)}
        aria-expanded={expanded}
        className="w-full flex items-center gap-2 px-4 py-1.5 text-xs text-text-secondary hover:text-text hover:bg-surface-active/40 transition-colors"
      >
        <span className="text-accent">
          {expanded ? (
            <FiChevronDown className="w-3.5 h-3.5" />
          ) : (
            <FiChevronRight className="w-3.5 h-3.5" />
          )}
        </span>
        <span className="font-medium">任务进度</span>
        <span className="ml-auto inline-flex items-center gap-1 text-text-tertiary tabular-nums">
          {done}/{steps.length} 步已完成
        </span>
      </button>
      {expanded && (
        <div className="max-h-[450px] overflow-y-auto border-t border-border/60 py-1 px-2">
          {steps.map((label, i) => {
            const isDone = i < done;
            return (
              <div
                key={`${i}-${label}`}
                className="flex items-start gap-2 px-2 py-1 text-xs leading-6"
              >
                <span
                  className={`inline-flex items-center justify-center w-3.5 h-3.5 shrink-0 mt-1 rounded border ${
                    isDone
                      ? "bg-accent border-accent text-white"
                      : "border-text-tertiary/60 text-transparent"
                  }`}
                >
                  <FiCheck className="w-3 h-3" strokeWidth={3} />
                </span>
                <span
                  className={`truncate ${
                    isDone ? "text-text-tertiary line-through" : "text-text"
                  }`}
                >
                  <InlineMarkdown text={label} />
                </span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
});
