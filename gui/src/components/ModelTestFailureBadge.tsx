import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { FiX } from "react-icons/fi";

interface ModelTestFailureBadgeProps {
  /** 最近一次测试失败的错误信息 */
  message: string;
  /** 测试时间（Unix 毫秒） */
  at?: number;
}

/**
 * 模型「不可用」标记：灰色 X，悬停 200ms 后显示最近一次测试结果。
 *
 * 原生 `title` 的悬停延迟不可控（约 0.5–1s），故用受控 tooltip；
 * tooltip 通过 portal 挂到 body，避免被模型列表的 `overflow-y-auto` 裁剪。
 */
export function ModelTestFailureBadge({ message, at }: ModelTestFailureBadgeProps) {
  const anchorRef = useRef<HTMLSpanElement>(null);
  const timerRef = useRef<number | null>(null);
  const [tooltipPos, setTooltipPos] = useState<{ left: number; top: number } | null>(null);

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const hide = useCallback(() => {
    clearTimer();
    setTooltipPos(null);
  }, [clearTimer]);

  const scheduleShow = useCallback(() => {
    clearTimer();
    timerRef.current = window.setTimeout(() => {
      const rect = anchorRef.current?.getBoundingClientRect();
      if (!rect) return;
      // 右边界收口，避免 tooltip 超出窗口
      const left = Math.min(rect.left, Math.max(8, window.innerWidth - 288));
      setTooltipPos({ left, top: rect.bottom + 4 });
    }, 200);
  }, [clearTimer]);

  // 卸载时清掉未触发的定时器，避免对已卸载组件 setState
  useEffect(() => clearTimer, [clearTimer]);

  return (
    <span
      ref={anchorRef}
      className="inline-flex items-center mr-1 align-middle"
      onMouseEnter={scheduleShow}
      onMouseLeave={hide}
      onFocus={scheduleShow}
      onBlur={hide}
      tabIndex={0}
      aria-label="该模型最近一次测试不可用"
    >
      <FiX className="w-3 h-3 text-text-tertiary" aria-hidden="true" />
      {tooltipPos &&
        createPortal(
          <div
            role="tooltip"
            className="fixed z-[9999] w-72 max-w-[calc(100vw-16px)] rounded-lg border border-border bg-surface px-2.5 py-2 text-2xs text-text-secondary shadow-xl whitespace-pre-wrap break-all"
            style={{ left: tooltipPos.left, top: tooltipPos.top }}
          >
            <div className="font-medium text-text mb-1">最近一次测试结果</div>
            <div>{message}</div>
            {at ? (
              <div className="mt-1 text-text-tertiary">{new Date(at).toLocaleString()}</div>
            ) : null}
          </div>,
          document.body,
        )}
    </span>
  );
}
