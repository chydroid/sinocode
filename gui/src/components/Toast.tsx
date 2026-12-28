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
  FiList,
  FiTarget,
} from 'react-icons/fi';
import { TaskStepsList } from "./chat/task-progress";
import { subscribeChatAreaTop, getChatAreaTop } from "../utils/chatAnchor";
import type { GoalSnapshot } from "../types";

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

/// 历史记录条目：在 ToastItem 基础上加上触发时间
export interface ToastRecord extends ToastItem {
  /** 触发时间（Unix 毫秒） */
  createdAt: number;
}

/// 任务进度快照：由 useAgent 发布，ToastContainer 订阅后在右上角常驻展示
export interface TaskProgressSnapshot {
  steps: string[];
  current: number;
  running: boolean;
  /** 当前目标（GoalUpdated）：固定显示在清单最下一行；可为空 */
  goal?: GoalSnapshot | null;
}

let addToastFn: ((toast: ToastItem) => void) | null = null;

// ── 提示历史（模块级 store）──
//
// 「帮助 → 提示记录」需要看到**已经消失**的提示，因此历史不能存在
// ToastContainer 的局部 state 里（组件卸载/提示超时都会丢）。
// 这里用模块级数组 + useSyncExternalStore 订阅：任何 toast 调用都会
// 立即写入历史并通知面板刷新，与提示本身的存活时长完全解耦。
const MAX_TOAST_HISTORY = 300;
let toastHistory: ToastRecord[] = [];
const toastHistoryListeners = new Set<() => void>();

function emitToastHistory() {
  toastHistoryListeners.forEach((listener) => listener());
}

/// 清空提示历史（面板上的「清空」按钮与测试使用）
export function clearToastHistory() {
  if (toastHistory.length === 0) return;
  toastHistory = [];
  emitToastHistory();
}

/// 订阅提示历史变化（供 useSyncExternalStore 使用）
export function subscribeToastHistory(listener: () => void): () => void {
  toastHistoryListeners.add(listener);
  return () => {
    toastHistoryListeners.delete(listener);
  };
}

/// 获取当前提示历史（最新一条在最前）
export function getToastHistory(): ToastRecord[] {
  return toastHistory;
}

/// React hook：订阅提示历史
export function useToastHistory(): ToastRecord[] {
  return React.useSyncExternalStore(
    subscribeToastHistory,
    getToastHistory,
    getToastHistory,
  );
}

/// 统一的 toast 出口：写入历史 + 推送到 ToastContainer
function emitToast(data: Omit<ToastItem, 'id'> & { id?: string }) {
  const id =
    data.id ?? `${Date.now().toString()}-${Math.random().toString(36).slice(2)}`;
  const item: ToastItem = { ...data, id };
  // 最新一条放最前，超出上限时丢弃最旧的，避免长时间运行后无限增长
  toastHistory = [
    { ...item, createdAt: Date.now() },
    ...toastHistory,
  ].slice(0, MAX_TOAST_HISTORY);
  emitToastHistory();
  addToastFn?.(item);
}

// ── 任务进度（模块级 store）──
//
// App 与 Layout 是兄弟节点，ToastContainer 挂在 App 上、taskSteps 状态在
// Layout 的 useAgent 里。为了不把 agent 状态层层透传，这里同样用模块级
// store：useAgent 在 taskSteps 变化时发布，ToastContainer 订阅即可。
let taskProgress: TaskProgressSnapshot | null = null;
const taskProgressListeners = new Set<() => void>();

function sameProgress(
  a: TaskProgressSnapshot | null,
  b: TaskProgressSnapshot | null,
): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  if (a.current !== b.current || a.running !== b.running) return false;
  if (!sameGoal(a.goal ?? null, b.goal ?? null)) return false;
  if (a.steps.length !== b.steps.length) return false;
  return a.steps.every((step, i) => step === b.steps[i]);
}

function sameGoal(a: GoalSnapshot | null, b: GoalSnapshot | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  if (
    a.description !== b.description ||
    a.completed !== b.completed ||
    a.phase !== b.phase ||
    (a.blockedReason?.message ?? null) !== (b.blockedReason?.message ?? null) ||
    a.criteria.length !== b.criteria.length
  ) {
    return false;
  }
  if (!a.criteria.every((criterion, i) => criterion === b.criteria[i])) return false;
  return a.evaluations.every((evaluation, i) => {
    const other = b.evaluations[i] ?? null;
    if (evaluation === null || other === null) return evaluation === other;
    return (
      evaluation.index === other.index &&
      evaluation.met === other.met &&
      evaluation.reason === other.reason
    );
  });
}

/// 发布当前任务进度（steps 与 goal 均为空时清空展示；仅 goal 也保留目标行）
export function setToastTaskProgress(
  next: TaskProgressSnapshot | null,
): void {
  const normalized =
    next && (next.steps.length > 0 || next.goal != null)
      ? {
          steps: [...next.steps],
          current: next.current,
          running: next.running,
          goal: next.goal ?? null,
        }
      : null;
  if (sameProgress(taskProgress, normalized)) return;
  taskProgress = normalized;
  taskProgressListeners.forEach((listener) => listener());
}

/// 读取当前任务进度（测试使用）
export function getToastTaskProgress(): TaskProgressSnapshot | null {
  return taskProgress;
}

function subscribeTaskProgress(listener: () => void): () => void {
  taskProgressListeners.add(listener);
  return () => {
    taskProgressListeners.delete(listener);
  };
}

function useToastTaskProgress(): TaskProgressSnapshot | null {
  return React.useSyncExternalStore(
    subscribeTaskProgress,
    getToastTaskProgress,
    getToastTaskProgress,
  );
}

// ── 停留时长（v1.0.429）──
//
// 用户反馈「错误提示显示时间太短，看不清就消失」，故在原值基础上**统一 +50%**。
//
// # 为什么要集中成常量而不是就地改数字
//
// 时长原先散落在本文件 11 处 + 5 个调用点（GitPanel / PluginManager / DiffViewer），
// 各自写着 3000 / 4000 / 5000 / 6000 / 8000。逐个 +50% 看着能解决问题，
// 但下次再调就得再翻一遍全部调用点，且很容易漏掉其中一处 ——
// 这正是「随版本变化的值」最常见的失配方式。
//
// 集中后：「整体时长」只有这一处定义；调用点按**语义**选档位
// （而不是随手写个数），档位含义也写在注释里。
// 注意：**不要加 `as const`**。
// 加了会把各档位推断成字面量类型（`4500` 而非 `number`），
// 于是 `toastApi.error(msg, 3000)` 这类显式传时长的调用点全部报
// "Argument of type '3000' is not assignable to parameter of type '4500'"。
// 这里要的是「可复用的数值」，不是「编译期常量」。
export const TOAST_DURATION = {
  /** 成功/信息等无需留意的提示：3000 → 4500 */
  brief: 4500,
  /** 警告/错误类，默认档：4000 → 6000 */
  normal: 6000,
  /** 网络/配置/Git 等需要用户去处理的：5000 → 7500 */
  action: 7500,
  /** 需要用户读完一整句长提示：6000 → 9000 */
  extended: 9000,
  /** 超长错误（如市场源拉取失败）：8000 → 12000 */
  persistent: 12000,
};

/// 通用 toast 函数（保持向后兼容）
export function toast(
  type: ToastType,
  message: string,
  duration = TOAST_DURATION.brief,
  category: ToastCategory = 'default',
) {
  emitToast({ type, message, duration, category });
}

/// 带操作按钮的 toast：用于引导用户前往某处修复问题
export function toastWithAction(
  type: ToastType,
  message: string,
  action: ToastAction,
  duration = TOAST_DURATION.action,
  category: ToastCategory = 'default',
) {
  emitToast({ type, message, duration, action, category });
}

// ── 便捷语义化 API ──
// 这些函数封装常见场景，让调用方更易使用，并自动归类 category
export const toastApi = {
  success: (msg: string, duration = TOAST_DURATION.brief) =>
    toast('success', msg, duration, 'default'),
  info: (msg: string, duration = TOAST_DURATION.brief) =>
    toast('info', msg, duration, 'default'),
  warning: (msg: string, duration = TOAST_DURATION.normal) =>
    toast('warning', msg, duration, 'default'),
  error: (msg: string, duration = TOAST_DURATION.normal) =>
    toast('error', msg, duration, 'default'),
  /// 网络错误（连接失败、超时、拉取远程清单失败等）
  network: (msg: string, duration = TOAST_DURATION.action) =>
    toast('error', msg, duration, 'network'),
  /// 配置缺失或无效（如未配置 API Key、未初始化某模块）
  config: (msg: string, duration = TOAST_DURATION.action) =>
    toast('warning', msg, duration, 'config'),
  /// Git 相关错误（非 Git 仓库、Git 未安装、分支不存在等）
  git: (msg: string, duration = TOAST_DURATION.action) =>
    toast('warning', msg, duration, 'git'),
  /// 检查点系统错误（管理器未初始化、加载检查点失败等）
  checkpoint: (msg: string, duration = TOAST_DURATION.normal) =>
    toast('error', msg, duration, 'checkpoint'),
  /// 带操作按钮的提示
  withAction: (
    type: ToastType,
    msg: string,
    action: ToastAction,
    duration = TOAST_DURATION.action,
    category: ToastCategory = 'default',
  ) => toastWithAction(type, msg, action, duration, category),
};

// R4.3f: Toast 堆叠上限，防止错误风暴时 Toast 遮挡全屏
const MAX_TOASTS = 5;

/// 提示容器固定贴在标题栏正下方（标题栏 h-11 = 44px + 4px 缓冲）
const TOAST_CONTAINER_TOP_PX = 48;
/// 聊天区锚点缺失时的任务进度卡片顶边（保持 v1.0.517 的 96px，不做惊喜式跳动）
const TASK_PROGRESS_FALLBACK_TOP_PX = 96;

/// 展开延迟：鼠标**停留**满这么久才展开完整清单
///
/// 旧实现 `onMouseEnter` 立刻 `setExpanded(true)`：鼠标在右上角只是路过/想点
/// 关闭按钮时，整份清单会瞬间弹出盖住聊天内容（用户反馈「展开太快」）。
/// 现在要求 hover-intent——进入后停留满 100ms 才展开；未满就离开不展开。
/// 与收起延迟（100ms）配合，形成「扫过不弹、停留要看、移出即收」的手感。
const EXPAND_DELAY_MS = 100;

/// 收起延迟：离开整个 hover 区域后等这么久开始收起（期间重新进入会取消）
const COLLAPSE_DELAY_MS = 100;
/// 收起动画时长：向上收缩 + 渐隐（tailwind `animate-collapse-up`），
/// 动画播完才把清单从 DOM 卸载。两处数值必须一致。
const COLLAPSE_ANIM_MS = 100;

/// 右上角常驻的任务进度卡片
///
/// 需求：把 todo_list（后端由 todo_write 同步为 task_steps）的完成情况
/// 纳入提示区域。默认只展示**已完成的条目**，避免右上角被整份清单撑满；
/// 鼠标停留满 [`EXPAND_DELAY_MS`] 后在下方展开完整步骤清单，离开
/// [`COLLAPSE_DELAY_MS`] 后以 [`COLLAPSE_ANIM_MS`] 的向上收缩动画收起
/// （可移入清单选中复制）。
///
/// `topOffset`：卡片相对提示容器顶部的偏移。容器钉在标题栏下方，偏移量由
/// 「聊天内容区上边缘」锚点算出——卡片顶边必须**刚好**贴齐聊天区上边缘，
/// 不能压住上面的会话标签行 / 对话名行，也不能与仪表盘的刷新/关闭按钮叠在
/// 一起（见 utils/chatAnchor.ts 的成因说明）。
const TaskProgressCard: React.FC<{
  progress: TaskProgressSnapshot;
  onDismiss: () => void;
  topOffset: number;
}> = ({ progress, onDismiss, topOffset }) => {
  const total = progress.steps.length;
  const done = Math.max(0, Math.min(progress.current, total));
  const completed = progress.steps.slice(0, done);
  const latestStep = completed.length > 0 ? completed[completed.length - 1] : null;
  // 全部步骤完成且任务已结束后显示「已完成」；中途结束（仍有未完成项）不显示，
  // 避免把中断/放弃的任务标成完成。
  const allDone = done >= total && (!progress.goal || progress.goal.completed);

  // 悬停展开：toast 条与下方清单同属一个 hover 区域，鼠标可在两者之间移动以选中复制；
  // 进入后**停留满 100ms 才展开**（hover-intent，避免鼠标路过就弹开整份清单），
  // 离开整个区域 100ms 后开始收起（向上收缩动画 100ms），期间重新进入会取消收起。
  const [expanded, setExpanded] = useState(false);
  // 收起动画进行中：清单仍在 DOM 里播 `animate-collapse-up`，播完才卸载
  const [closing, setClosing] = useState(false);
  const hideTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const expandTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const closeTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const cancelHide = () => {
    if (hideTimerRef.current !== null) {
      clearTimeout(hideTimerRef.current);
      hideTimerRef.current = null;
    }
  };
  const cancelExpand = () => {
    if (expandTimerRef.current !== null) {
      clearTimeout(expandTimerRef.current);
      expandTimerRef.current = null;
    }
  };
  const cancelClose = () => {
    if (closeTimerRef.current !== null) {
      clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
    setClosing(false);
  };
  // 卸载时清掉待执行的展开/隐藏/收起动画定时器，避免对已卸载组件 setState
  useEffect(() => {
    return () => {
      if (hideTimerRef.current !== null) {
        clearTimeout(hideTimerRef.current);
        hideTimerRef.current = null;
      }
      if (expandTimerRef.current !== null) {
        clearTimeout(expandTimerRef.current);
        expandTimerRef.current = null;
      }
      if (closeTimerRef.current !== null) {
        clearTimeout(closeTimerRef.current);
        closeTimerRef.current = null;
      }
    };
  }, []);

  const handleEnter = () => {
    cancelHide();
    // 收起动画中重新进入：撤销卸载定时器，清单立刻恢复完整显示
    cancelClose();
    // 已展开（或正在等展开）：无需重排定时器，避免在清单内移动鼠标反复触发
    if (expanded || expandTimerRef.current !== null) return;
    expandTimerRef.current = setTimeout(() => {
      expandTimerRef.current = null;
      setExpanded(true);
    }, EXPAND_DELAY_MS);
  };
  const handleLeave = () => {
    // 未满 100ms 就离开：撤销待展开，整份清单一次都不出现（这就是「路过不弹」）
    cancelExpand();
    cancelHide();
    hideTimerRef.current = setTimeout(() => {
      hideTimerRef.current = null;
      // 先播向上收缩动画，动画结束才真正卸载清单
      setClosing(true);
      closeTimerRef.current = setTimeout(() => {
        closeTimerRef.current = null;
        setClosing(false);
        setExpanded(false);
      }, COLLAPSE_ANIM_MS);
    }, COLLAPSE_DELAY_MS);
  };

  return (
    <div
      className="pointer-events-auto w-full max-w-[508px] flex flex-col"
      style={{ marginTop: topOffset }}
      onMouseEnter={handleEnter}
      onMouseLeave={handleLeave}
      data-testid="toast-task-progress-region"
    >
      <div
        className="px-3 py-1.5 rounded-lg shadow-lg text-sm bg-[#1f2937] text-white border-l-4 border-accent animate-slide-in"
        role="status"
        aria-label="任务进度"
        data-testid="toast-task-progress"
      >
        <div className="flex items-center gap-2">
          {total > 0 ? (
            <FiList className="w-4 h-4 flex-shrink-0 text-accent" />
          ) : (
            <FiTarget className="w-4 h-4 flex-shrink-0 text-accent" />
          )}
          {total > 0 && (
            <span className="text-xs opacity-80 tabular-nums">{done}/{total}</span>
          )}
          {(latestStep ?? (total === 0 ? progress.goal?.description : null)) && (
            // 截断阀值：max-w 较默认 +48px（≈ 4 汉字 / 8 英文显示宽），让最新步骤文本多露出一截
            <span className="text-xs opacity-90 truncate max-w-[308px]">
              {latestStep ?? progress.goal?.description}
            </span>
          )}
          {progress.running ? (
            <span className="ml-auto text-2xs opacity-70">执行中</span>
          ) : allDone ? (
            <span className="ml-auto text-2xs opacity-70">已完成</span>
          ) : null}
          <button
            onClick={onDismiss}
            className={`opacity-70 hover:opacity-100 transition-opacity flex-shrink-0 ${
              progress.running || allDone ? "" : "ml-auto"
            }`}
            aria-label="隐藏任务进度"
          >
            <FiX className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>
      {expanded && (
        <div
          className={`mt-1 rounded-lg shadow-lg bg-[#1f2937] text-white border border-white/10 origin-top ${
            closing ? "animate-collapse-up pointer-events-none" : "animate-expand-down"
          }`}
        >
          <TaskStepsList steps={progress.steps} done={done} goal={progress.goal} />
        </div>
      )}
    </div>
  );
};

export const ToastContainer: React.FC = () => {
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const timerIdsRef = useRef<Set<ReturnType<typeof setTimeout>>>(new Set());
  const progress = useToastTaskProgress();
  // 聊天内容区上边缘（视口坐标）：任务进度卡片的顶边必须贴齐它。
  // 订阅模块级锚点而非读 DOM——Toast 与 ChatPanel 是兄弟节点，不共享 ref。
  const chatTop = React.useSyncExternalStore(
    subscribeChatAreaTop,
    getChatAreaTop,
    getChatAreaTop,
  );
  // 用户手动隐藏后，只有任务进度本身发生变化才重新出现
  const [dismissedProgressKey, setDismissedProgressKey] = useState<string | null>(null);

  const removeToast = (id: string) => {
    setToasts(prev => prev.filter(t => t.id !== id));
  };

  useEffect(() => {
    addToastFn = (newToast) => {
      const { id } = newToast;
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
      }, newToast.duration || TOAST_DURATION.brief);
      timerIdsRef.current.add(timerId);
    };

    return () => {
      addToastFn = null;
      timerIdsRef.current.forEach(id => clearTimeout(id));
      timerIdsRef.current.clear();
    };
  }, []);

  const progressKey = progress
    ? `${progress.current}|${progress.steps.join('\u0001')}|${
        progress.goal
          ? `${progress.goal.description}\u0002${progress.goal.completed}\u0002${progress.goal.phase}\u0002${progress.goal.evaluations
              .map((evaluation) =>
                evaluation ? `${evaluation.index}:${evaluation.met}` : "-",
              )
              .join(",")}`
          : ""
      }`
    : '';
  const showProgress = progress !== null && dismissedProgressKey !== progressKey;

  // 卡片相对容器顶部的偏移：容器贴标题栏下方，锚点给出聊天区上边缘，
  // 两者相减即卡片应停的高度。锚点缺失（尚未测量/聊天面板从未挂载）时
  // 退回 96px（旧值），此时行为与 v1.0.517 完全一致。
  const progressTopOffset =
    chatTop !== null
      ? Math.max(0, chatTop - TOAST_CONTAINER_TOP_PX)
      : TASK_PROGRESS_FALLBACK_TOP_PX - TOAST_CONTAINER_TOP_PX;

  // 空容器也会渲染（aria-live 需要常驻）；无内容时不占位
  return (
    // R4.3f: 添加 aria-live 让屏幕阅读器能感知 Toast 内容变化
    <div
      className="fixed top-12 right-[8px] z-50 flex flex-col gap-2 pointer-events-none"
      role="alert"
      aria-live="polite"
      aria-atomic="false"
    >
      {/* 任务进度单独一层：`z-[80]` 高于右侧面板弹层，保证工具 Tab 打开时
          它仍在最上层。注意外层容器是 `fixed z-50`，z-[80] 只在该堆叠上下文
          内生效；仪表盘包装层用 `z-[55]`（Layout.tsx）整体盖过本容器，因此
          仪表盘打开时 TODO 条位于其下（用户要求：仪表盘不被 TODO 条遮挡）。
          容器本身 `pointer-events-none`，不拦截点击；卡片恢复
          `pointer-events-auto`（悬停展开需要）。 */}
      {showProgress && progress && (
        <div className="relative z-[80] flex flex-col">
          <TaskProgressCard
            progress={progress}
            onDismiss={() => setDismissedProgressKey(progressKey)}
            topOffset={progressTopOffset}
          />
        </div>
      )}
      {toasts.map(t => {
        const icon =
          (t.category && CATEGORY_ICONS[t.category]) || TOAST_ICONS[t.type];
        return (
          <div
            key={t.id}
            className={`px-3 py-2 rounded-lg shadow-lg text-sm flex items-start gap-2 pointer-events-auto animate-slide-in border-l-4 max-w-md ${TOAST_STYLES[t.type]}`}
          >
            <span className="mt-0.5">{icon}</span>
            <span className="flex-1 break-words whitespace-pre-line leading-snug max-h-[40vh] overflow-y-auto">{t.message}</span>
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
