import { useEffect } from "react";
import Layout from "./components/Layout";
import { ToastContainer } from "./components/Toast";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { NotificationToast } from "./components/NotificationToast";
import { useConfigReload } from "./hooks/useConfigReload";
import { ensureNotificationPermission } from "./services/notification";

export default function App() {
  // G6: 监听后端配置热重载事件（外部编辑 config.toml 触发），
  // 桥接为前端 "config-changed" DOM CustomEvent，统一刷新所有监听组件
  useConfigReload();

  // 应用启动时检查通知权限
  useEffect(() => {
    ensureNotificationPermission().catch(() => {
      // 权限请求失败不阻塞应用启动
    });
  }, []);

  return (
    <ErrorBoundary>
      <Layout />
      <ToastContainer />
      <NotificationToast />
    </ErrorBoundary>
  );
}
