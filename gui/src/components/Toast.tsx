import React, { useEffect, useRef, useState } from 'react';
import {
  FiCheckCircle,
  FiXCircle,
  FiAlertTriangle,
  FiInfo,
  FiX,
  FiWifiOff,
  FiSettings,
  FiGitBranch,
  FiRefreshCw,
} from 'react-icons/fi';

export type ToastType = 'success' | 'error' | 'warning' | 'info';

/// 语义分类：用于选择更精确的图标与配色
/// - default: 通用（按 type 决定图标）
/// - network: 网络相关错误（优先使用 FiWifiOff）
/// - config:  配置缺失/无效（优先使用 FiSettings）
/// - git:     Git 仓库/分支相关（优先使用 FiGitBranch）
/// - checkpoint: 检查点系统相关（按 type 决定图标，但配色偏 warning）
export type ToastCategory =
  | 'default'
  | 'network'
  | 'config'
  | 'git'
  | 'checkpoint';

export interface ToastAction {
  label: string;
  onClick: () => void;
}

export interface ToastItem {
  id: string;
  type: ToastType;
  message: string;
  duration?: number;
  action?: ToastAction;
  category?: ToastCategory;
}

// ── 样式与图标映射 ──
// 统一采用深底 + 白字，避免浅色背景 + 深字在暗色主题下不清晰或被误认为是错误。
// 语义色系（用户要求）：
// - 成功：深绿底 + 白字
// - 信息：深黄（琥珀）底 + 白字
// - 错误：深红底 + 白字
// - 警告：深橙黄底 + 白字（与信息同色系但更偏橙以区分）
const TOAST_STYLES: Record<ToastType, string> = {
  success: "bg-[#1e7d32] text-white border-[#1e7d32]",
  error: "bg-[#b91c1c] text-white border-[#b91c1c]",
  info: "bg-[#b45309] text-white border-[#b45309]",
  warning: "bg-[#ad7400] text-white border-[#ad7400]",
};

const TOAST_ICONS: Record<ToastType, React.ReactNode> = {
  success: <FiCheckCircle className="w-4 h-4 flex-shrink-0" />,
  error: <FiXCircle className="w-4 h-4 flex-shrink-0" />,
  info: <FiInfo className="w-4 h-4 flex-shrink-0" />,
  warning: <FiAlertTriangle className="w-4 h-4 flex-shrink-0" />,
};

// 按 category 覆盖图标，突出语义
const CATEGORY_ICONS: Partial<Record<ToastCategory, React.ReactNode>> = {
  network: <FiWifiOff className="w-4 h-4 flex-shrink-0" />,
  config: <FiSettings className="w-4 h-4 flex-shrink-0" />,
  git: <FiGitBranch className="w-4 h-4 flex-shrink-0" />,
  checkpoint: <FiRefreshCw className="w-4 h-4 flex-shrink-0" />,
};

let addToastFn: ((toast: Omit<ToastItem, 'id'>) => void) | null = null;

/// 通用 toast 函数（保持向后兼容）
export function toast(
  type: ToastType,
  message: string,
  duration = 3000,
  category: ToastCategory = 'default',
) {
  if (addToastFn) {
    addToastFn({ type, message, duration, category });
  }
}

/// 带操作按钮的 toast：用于引导用户前往某处修复问题
export function toastWithAction(
  type: ToastType,
  message: string,
  action: ToastAction,
  duration = 5000,
  category: ToastCategory = 'default',
) {
  if (addToastFn) {
    addToastFn({ type, message, duration, action, category });
  }
}

// ── 便捷语义化 API ──
// 这些函数封装常见场景，让调用方更易使用，并自动归类 category
export const toastApi = {
  success: (msg: string, duration = 3000) =>
    toast('success', msg, duration, 'default'),
  info: (msg: string, duration = 3000) =>
    toast('info', msg, duration, 'default'),
  warning: (msg: string, duration = 4000) =>
    toast('warning', msg, duration, 'default'),
  error: (msg: string, duration = 4000) =>
    toast('error', msg, duration, 'default'),
  /// 网络错误（连接失败、超时、拉取远程清单失败等）
  network: (msg: string, duration = 5000) =>
    toast('error', msg, duration, 'network'),
  /// 配置缺失或无效（如未配置 API Key、未初始化某模块）
  config: (msg: string, duration = 5000) =>
    toast('warning', msg, duration, 'config'),
  /// Git 相关错误（非 Git 仓库、Git 未安装、分支不存在等）
  git: (msg: string, duration = 5000) =>
    toast('warning', msg, duration, 'git'),
  /// 检查点系统错误（管理器未初始化、加载检查点失败等）
  checkpoint: (msg: string, duration = 4000) =>
    toast('error', msg, duration, 'checkpoint'),
  /// 带操作按钮的提示
  withAction: (
    type: ToastType,
    msg: string,
    action: ToastAction,
    duration = 5000,
    category: ToastCategory = 'default',
  ) => toastWithAction(type, msg, action, duration, category),
};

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
      {toasts.map(t => {
        const icon =
          (t.category && CATEGORY_ICONS[t.category]) || TOAST_ICONS[t.type];
        return (
          <div
            key={t.id}
            className={`px-3 py-2 rounded-lg shadow-lg text-sm flex items-start gap-2 pointer-events-auto animate-slide-in border-l-4 ${TOAST_STYLES[t.type]}`}
          >
            <span className="mt-0.5">{icon}</span>
            <span className="flex-1 break-words leading-snug">{t.message}</span>
            {/* 操作按钮 */}
            {t.action && (
              <button
                onClick={() => {
                  t.action?.onClick();
                  removeToast(t.id);
                }}
                className="ml-1 px-2 py-0.5 rounded text-xs font-medium bg-white/20 hover:bg-white/30 transition-colors flex-shrink-0"
              >
                {t.action.label}
              </button>
            )}
            {/* R4.3f: 手动关闭按钮 */}
            <button
              onClick={() => removeToast(t.id)}
              className="ml-1 opacity-70 hover:opacity-100 transition-opacity flex-shrink-0"
              aria-label="关闭通知"
            >
              <FiX className="w-3.5 h-3.5" />
            </button>
          </div>
        );
      })}
    </div>
  );
};
