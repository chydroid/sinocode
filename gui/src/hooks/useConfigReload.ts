import { useEffect } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

/**
 * G6: 监听后端配置热重载事件，桥接到前端 DOM CustomEvent。
 *
 * 后端 start_config_watcher 在用户外部编辑 config.toml 触发热重载后，
 * 通过 tauri 事件 "config-reloaded" 通知前端。此 hook 监听该事件，
 * 派发与 Settings.tsx 相同的 "config-changed" DOM CustomEvent，
 * 使所有监听该事件的组件（如 ChatPanel 的模型列表刷新）统一刷新状态。
 *
 * 应在顶层组件（如 App.tsx 或 Layout）中调用一次：
 *   useConfigReload();
 */
export function useConfigReload(): void {
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let cancelled = false;

    listen("config-reloaded", () => {
      // 派发与 Settings.tsx 相同的 DOM CustomEvent，
      // 让所有监听 "config-changed" 的组件统一刷新
      window.dispatchEvent(new CustomEvent("config-changed"));
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch((e) => {
        // 在浏览器环境（如 vitest jsdom）中 @tauri-apps/api/event 不可用，
        // 静默失败而非崩溃
        console.warn("useConfigReload: 无法监听 config-reloaded 事件", e);
      });

    return () => {
      cancelled = true;
      if (unlisten) {
        unlisten();
      }
    };
  }, []);
}
