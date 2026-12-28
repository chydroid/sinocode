// =============================================================================
// SinoCode GUI - 任务步骤清单
// =============================================================================
//
// 原「输入框上方任务进度条」已移至聊天区右上角的任务进度 toast，
// 由鼠标悬停 toast 条时展开（见 Toast.tsx 的 TaskProgressCard）。
// 本文件只负责清单的纯展示：勾选状态 + 行内 Markdown，不持有数据源。

import { memo, useMemo } from "react";
import type { ReactNode } from "react";
import { FiCheck, FiTarget, FiX, FiMinus } from "react-icons/fi";
import type { GoalSnapshot } from "../../types";

/// 轻量级行内 Markdown 渲染：处理 **加粗**、*斜体*、`代码`，用于任务步骤标签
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
          <code key={key++} className="px-1 py-0.5 rounded bg-white/15 text-white text-[0.9em]">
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

/// 目标行下方的 criteria 达成态（鼠标悬停目标文本时显示）。
/// 权威来源是 Goal Judge：met=✓、未 met=✗、null=未评估（不显示假勾选）。
const GoalCriteria = memo(function GoalCriteria({ goal }: { goal: GoalSnapshot }) {
  if (goal.criteria.length === 0) return null;
  return (
    <div
      className="hidden group-hover:block mt-1 ml-5 space-y-0.5 border-l border-white/15 pl-2"
      data-testid="task-goal-criteria"
    >
      {goal.criteria.map((criterion, i) => {
        const evaluation = goal.evaluations[i] ?? null;
        return (
          <div key={`${i}-${criterion}`} className="flex items-start gap-1.5 text-2xs leading-5">
            {evaluation === null ? (
              <span className="inline-flex items-center gap-0.5 shrink-0 mt-0.5 text-white/40">
                <FiMinus className="w-3 h-3" />
                <span>未评估</span>
              </span>
            ) : evaluation.met ? (
              <span className="inline-flex items-center gap-0.5 shrink-0 mt-0.5 text-emerald-400">
                <FiCheck className="w-3 h-3" strokeWidth={3} />
                <span>已达成</span>
              </span>
            ) : (
              <span className="inline-flex items-center gap-0.5 shrink-0 mt-0.5 text-red-400">
                <FiX className="w-3 h-3" strokeWidth={3} />
                <span>未达成</span>
              </span>
            )}
            <span className="break-words text-white/70">
              {criterion}
              {evaluation?.reason ? (
                <span className="text-white/45">（{evaluation.reason}）</span>
              ) : null}
            </span>
          </div>
        );
      })}
    </div>
  );
});

/// 勾选式任务步骤清单（纯展示，文本可选中复制）。
/// done 为已完成步数，前 done 项显示勾选与删除线。
/// goal 非空时固定显示在清单最下一行，与正常步骤用一条分隔线分开；
/// criteria 达成态在鼠标悬停目标文本时显示。
export const TaskStepsList = memo(function TaskStepsList({
  steps,
  done,
  goal,
}: {
  steps: string[];
  done: number;
  goal?: GoalSnapshot | null;
}) {
  return (
    <div className="max-h-[450px] overflow-y-auto py-1 px-2" data-testid="task-steps-list">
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
                  : "border-white/40 text-transparent"
              }`}
            >
              <FiCheck className="w-3 h-3" strokeWidth={3} />
            </span>
            <span
              className={`break-words ${
                isDone ? "text-white/50 line-through" : "text-white/90"
              }`}
            >
              <InlineMarkdown text={label} />
            </span>
          </div>
        );
      })}
      {goal && (
        <div
          className={`group px-2 py-1 ${steps.length > 0 ? "mt-1 border-t border-white/20 pt-1.5" : ""}`}
          data-testid="task-goal-row"
        >
          <div className="flex items-start gap-2 text-xs leading-6">
            <FiTarget className="w-3.5 h-3.5 shrink-0 mt-1 text-accent" />
            <span className="break-words text-white/90" data-testid="task-goal-text">
              <InlineMarkdown text={goal.description} />
            </span>
            {goal.phase === "paused" ? (
              <span className="shrink-0 ml-auto text-2xs text-yellow-400" data-testid="task-goal-phase">
                已暂停
              </span>
            ) : goal.phase === "blocked" ? (
              <span
                className="shrink-0 ml-auto text-2xs text-red-400"
                data-testid="task-goal-phase"
                title={goal.blockedReason?.message ?? undefined}
              >
                受阻
              </span>
            ) : goal.completed ? (
              <span className="shrink-0 ml-auto text-2xs text-emerald-400">已完成</span>
            ) : null}
          </div>
          <GoalCriteria goal={goal} />
        </div>
      )}
    </div>
  );
});
