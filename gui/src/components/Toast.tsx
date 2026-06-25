import React, { useEffect, useRef, useState } from 'react';

export interface ToastItem {
  id: string;
  type: 'success' | 'error' | 'info' | 'warning';
  message: string;
  duration?: number;
}

const TOAST_STYLES = {
  success: 'bg-green-600/90 text-white',
  error: 'bg-red-600/90 text-white',
  info: 'bg-blue-600/90 text-white',
  warning: 'bg-yellow-600/90 text-black',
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

export const ToastContainer: React.FC = () => {
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const timerIdsRef = useRef<Set<ReturnType<typeof setTimeout>>>(new Set());

  useEffect(() => {
    addToastFn = (toastData) => {
      const id = Date.now().toString() + Math.random().toString(36).slice(2);
      const newToast: ToastItem = { ...toastData, id };
      setToasts(prev => [...prev, newToast]);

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
    <div className="fixed top-4 right-4 z-50 flex flex-col gap-2 pointer-events-none">
      {toasts.map(t => (
        <div
          key={t.id}
          className={`px-4 py-2 rounded-lg shadow-lg text-sm flex items-center gap-2 pointer-events-auto animate-slide-in ${TOAST_STYLES[t.type]}`}
        >
          <span className="text-base">{TOAST_ICONS[t.type]}</span>
          <span>{t.message}</span>
        </div>
      ))}
    </div>
  );
};
