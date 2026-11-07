// =============================================================================
// SinoCode GUI - 任务步骤清单
// =============================================================================
//
// 原「输入框上方任务进度条」已移至聊天区右上角的任务进度 toast，
// 由鼠标悬停 toast 条时展开（见 Toast.tsx 的 TaskProgressCard）。
// 本文件只负责清单的纯展示：勾选状态 + 行内 Markdown，不持有数据源。

import { memo, useMemo } from "react";
import type { ReactNode } from "react";
import { FiCheck } from "react-icons/fi";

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

/// 勾选式任务步骤清单（纯展示，文本可选中复制）。
/// done 为已完成步数，前 done 项显示勾选与删除线。
export const TaskStepsList = memo(function TaskStepsList({
  steps,
  done,
}: {
  steps: string[];
  done: number;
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
    </div>
  );
});