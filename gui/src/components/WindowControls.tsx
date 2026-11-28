import { useState, useEffect, useCallback } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";

export default function WindowControls() {
  const [isMaximized, setIsMaximized] = useState(false);
  const appWindow = getCurrentWindow();

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const maximized = await appWindow.isMaximized();
        if (!cancelled) setIsMaximized(maximized);
      } catch { /* ignore */ }
    })();
    const unlisten = appWindow.onResized(async () => {
      if (cancelled) return;
      try {
        const maximized = await appWindow.isMaximized();
        if (!cancelled) setIsMaximized(maximized);
      } catch { /* ignore */ }
    });
    return () => {
      cancelled = true;
      unlisten.then((fn) => fn());
    };
  }, [appWindow]);

  const handleMinimize = useCallback(() => {
    appWindow.minimize().catch(() => {});
  }, [appWindow]);

  const handleToggleMaximize = useCallback(() => {
    appWindow.toggleMaximize().catch(() => {});
  }, [appWindow]);

  const handleClose = useCallback(() => {
    appWindow.close().catch(() => {});
  }, [appWindow]);

  const handleDoubleClick = useCallback(() => {
    appWindow.toggleMaximize().catch(() => {});
  }, [appWindow]);

  return (
    <div className="flex items-stretch h-full" onDoubleClick={handleDoubleClick}>
      <button
        onClick={handleMinimize}
        className="window-control-btn"
        data-window-control="minimize"
        aria-label="最小化"
      >
        <svg width="12" height="12" viewBox="0 0 12 12" fill="none">
          <rect x="1.5" y="5.5" width="9" height="1" rx="0.5" fill="currentColor" />
        </svg>
      </button>
      <button
        onClick={handleToggleMaximize}
        className="window-control-btn"
        data-window-control="maximize"
        aria-label={isMaximized ? "还原" : "最大化"}
      >
        {isMaximized ? (
          <svg width="12" height="12" viewBox="0 0 12 12" fill="none">
            <rect x="2.5" y="4.5" width="6" height="5" rx="0.5" stroke="currentColor" strokeWidth="1" fill="none" />
            <rect x="4" y="2" width="6" height="5" rx="0.5" fill="currentColor" opacity="0.3" />
            <rect x="4" y="2" width="6" height="5" rx="0.5" stroke="currentColor" strokeWidth="1" fill="none" />
          </svg>
        ) : (
          <svg width="12" height="12" viewBox="0 0 12 12" fill="none">
            <rect x="1.5" y="1.5" width="9" height="9" rx="0.5" stroke="currentColor" strokeWidth="1" fill="none" />
          </svg>
        )}
      </button>
      <button
        onClick={handleClose}
        className="window-control-btn hover:bg-error/80 hover:text-white"
        data-window-control="close"
        aria-label="关闭"
      >
        <svg width="12" height="12" viewBox="0 0 12 12" fill="none">
          <path d="M2.5 2.5L9.5 9.5M9.5 2.5L2.5 9.5" stroke="currentColor" strokeWidth="1.2" strokeLinecap="round" />
        </svg>
      </button>
    </div>
  );
}
