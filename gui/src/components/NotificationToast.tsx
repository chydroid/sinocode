import { useEffect, useState, useCallback } from "react";

interface NotificationItem {
  id: string;
  title: string;
  body: string;
  type: "task_complete" | "question" | "info";
  createdAt: number;
}

/**
 * 应用内通知弹窗组件
 *
 * 当系统通知不可用时（如权限被拒绝、平台不支持），
 * 通过此组件在应用内右下角显示通知弹窗。
 * 同时作为系统通知的视觉补充——即使系统通知成功显示，
 * 应用内弹窗也能确保用户不错过重要提醒。
 */
export function NotificationToast() {
  const [notifications, setNotifications] = useState<NotificationItem[]>([]);

  const addNotification = useCallback((detail: any) => {
    const { title, body, type = "info" } = detail;
    const id = `notif-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    const item: NotificationItem = {
      id,
      title: title || "SinoCode 通知",
      body: body || "",
      type,
      createdAt: Date.now(),
    };

    setNotifications((prev) => [...prev, item]);

    // 自动移除：任务完成通知 12 秒（8s × 1.5），其他 7.5 秒（5s × 1.5）
    //
    // v1.0.429：与 Toast 的 +50% 调整保持一致。
    // 【为什么不用 TOAST_DURATION 常量】本组件是**通知**而非 toast，
    // 生命周期与视觉都不同（右下角、有标题、可持续多条）；
    // 强行共用一套档位会让「两条提示该有多久」耦在一起，反而难调。
    // 但**调整幅度**必须同步，否则同一屏里两种提示消失时间不一致，
    // 用户会以为其中一种更重要。
    const timeout = type === "task_complete" ? 12000 : 7500;
    setTimeout(() => {
      setNotifications((prev) => prev.filter((n) => n.id !== id));
    }, timeout);
  }, []);

  const removeNotification = useCallback((id: string) => {
    setNotifications((prev) => prev.filter((n) => n.id !== id));
  }, []);

  useEffect(() => {
    // 监听来自 notification service 的降级通知事件
    const handler = (e: Event) => {
      const customEvent = e as CustomEvent;
      if (customEvent.detail) {
        addNotification(customEvent.detail);
      }
    };

    window.addEventListener("sinocode:notification", handler);
    return () => {
      window.removeEventListener("sinocode:notification", handler);
    };
  }, [addNotification]);

  if (notifications.length === 0) return null;

  return (
    <div className="fixed bottom-4 right-4 z-[9999] flex flex-col gap-2 max-w-sm">
      {notifications.map((notif) => (
        <div
          key={notif.id}
          className={`
            rounded-lg shadow-xl border backdrop-blur-sm
            p-4 pr-10 cursor-pointer transition-all duration-300
            animate-slide-in
            ${
              notif.type === "task_complete"
                ? "bg-success/90 border-success text-white"
                : notif.type === "question"
                ? "bg-warning/90 border-warning text-white"
                : "bg-info/90 border-info text-white"
            }
          `}
          onClick={() => removeNotification(notif.id)}
        >
          <div className="flex items-start gap-3">
            <div className="flex-shrink-0 mt-0.5">
              {notif.type === "task_complete" ? (
                <svg className="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z" />
                </svg>
              ) : notif.type === "question" ? (
                <svg className="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M8.228 9c.549-1.165 2.03-2 3.772-2 2.21 0 4 1.343 4 3 0 1.4-1.278 2.575-3.006 2.907-.542.104-.994.54-.994 1.093m0 3h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z" />
                </svg>
              ) : (
                <svg className="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z" />
                </svg>
              )}
            </div>
            <div className="flex-1 min-w-0">
              <p className="font-semibold text-sm truncate">{notif.title}</p>
              <p className="text-xs mt-0.5 opacity-90 line-clamp-2">{notif.body}</p>
            </div>
            <button
              className="absolute top-1 right-2 opacity-70 hover:opacity-100 transition-opacity"
              onClick={(e) => {
                e.stopPropagation();
                removeNotification(notif.id);
              }}
            >
              <svg className="w-4 h-4" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M6 18L18 6M6 6l12 12" />
              </svg>
            </button>
          </div>
        </div>
      ))}
    </div>
  );
}
