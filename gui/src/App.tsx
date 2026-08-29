import { useEffect } from "react";
import Layout from "./components/Layout";
import { ToastContainer, toast } from "./components/Toast";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { NotificationToast } from "./components/NotificationToast";
import { useConfigReload } from "./hooks/useConfigReload";
import { useRepoMapInvalidation } from "./hooks/useRepoMapInvalidation";
import { ensureNotificationPermission } from "./services/notification";
import { runAutoUpdateFlow, readPending, clearPending } from "./services/update";

export default function App() {
  // G6: 监听后端配置热重载事件（外部编辑 config.toml 触发），
  // 桥接为前端 "config-changed" DOM CustomEvent，统一刷新所有监听组件
  useConfigReload();

  // #10: 监听 repo_map_invalidated，提示刷新 CodeGraph 符号索引
  useRepoMapInvalidation();

  // 应用启动时：通知权限 + 自动更新检查 + pending 标记处理
  useEffect(() => {
    // 1) 通知权限（静默，失败不阻塞）
    ensureNotificationPermission().catch(() => {});

    // 2) 检查 pending 标记（上次更新是否成功完成）
    readPending()
      .then((pending) => {
        if (pending) {
          toast(
            "success",
            `已成功更新到 ${pending.version}`,
            3500,
          );
          clearPending().catch(() => {});
        }
      })
      .catch(() => {});

    // 3) 自动更新检查 + 后台下载
    runAutoUpdateFlow().catch(() => {});
  }, []);

  return (
    <ErrorBoundary>
      <Layout />
      <ToastContainer />
      <NotificationToast />
    </ErrorBoundary>
  );
}
