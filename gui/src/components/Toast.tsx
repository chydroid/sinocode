import React, { useEffect, useRef, useState } from 'react';

export interface ToastItem {
  id: string;
  type: 'success' | 'error' | 'info' | 'warning';
  message: string;
  duration?: number;
}

const TOAST_STYLES = {
  success: 'bg-success/90 text-black',
  error: 'bg-error/90 text-black',
  info: 'bg-accent-hover/90 text-white',
  warning: 'bg-warning/90 text-black',
};

const TOAST_ICONS = {
  success: '✓',
  error: '✕',
  info: 'ℹ',
  warning: '⚠',
};

let addToastFn: ((toast: Omit<ToastItem, 'id'>) => void) | null = null;

export function toast(type: ToastItem['type'], message: string, duration = 3000) {
  if (addToastFn) {
    addToastFn({ type, message, duration });
  }
}

// R4.3f: Toast 堆叠上限，防止错误风暴时 Toast 遮挡全屏
const MAX_TOASTS = 5;

export const ToastContainer: React.FC = () => {
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const timerIdsRef = useRef<Set<ReturnType<typeof setTimeout>>>(new Set());

  const removeToast = (id: string) => {
    setToasts(prev => prev.filter(t => t.id !== id));
  };

  useEffect(() => {
    addToastFn = (toastData) => {
      const id = Date.now().toString() + Math.random().toString(36).slice(2);
      const newToast: ToastItem = { ...toastData, id };
      // R4.3f: 限制堆叠数量，超过上限时丢弃最旧的
      setToasts(prev => {
        const next = [...prev, newToast];
        if (next.length > MAX_TOASTS) {
          next.shift();
        }
        return next;
      });

      const timerId = setTimeout(() => {
        setToasts(prev => prev.filter(t => t.id !== id));
        timerIdsRef.current.delete(timerId);
      }, toastData.duration || 3000);
      timerIdsRef.current.add(timerId);
    };

    return () => {
      addToastFn = null;
      timerIdsRef.current.forEach(id => clearTimeout(id));
      timerIdsRef.current.clear();
    };
  }, []);

  return (
    // R4.3f: 添加 aria-live 让屏幕阅读器能感知 Toast 内容变化
    <div
      className="fixed top-4 right-4 z-50 flex flex-col gap-2 pointer-events-none"
      role="alert"
      aria-live="polite"
      aria-atomic="false"
    >
      {toasts.map(t => (
        <div
          key={t.id}
          className={`px-4 py-2 rounded-lg shadow-lg text-sm flex items-center gap-2 pointer-events-auto animate-slide-in ${TOAST_STYLES[t.type]}`}
        >
          <span className="text-base">{TOAST_ICONS[t.type]}</span>
          <span>{t.message}</span>
          {/* R4.3f: 手动关闭按钮 */}
          <button
            onClick={() => removeToast(t.id)}
            className="ml-1 opacity-70 hover:opacity-100 transition-opacity"
            aria-label="关闭通知"
          >
            ✕
          </button>
        </div>
      ))}
    </div>
  );
};
