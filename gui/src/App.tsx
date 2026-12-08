import { useEffect } from "react";
import Layout from "./components/Layout";
import { ToastContainer, toast } from "./components/Toast";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { NotificationToast } from "./components/NotificationToast";
import { WorkspaceTrustGate } from "./components/WorkspaceTrustGate";
import { useConfigReload } from "./hooks/useConfigReload";
import { useRepoMapInvalidation } from "./hooks/useRepoMapInvalidation";
import { ensureNotificationPermission } from "./services/notification";
import {
  runAutoUpdateFlow,
  startPeriodicUpdateCheck,
  readPending,
  clearPending,
  readSuccess,
  clearSuccess,
  readFailed,
  clearFailed,
} from "./services/update";

export default function App() {
  // G6: 监听后端配置热重载事件（外部编辑 config.toml 触发），
  // 桥接为前端 "config-changed" DOM CustomEvent，统一刷新所有监听组件
  useConfigReload();

  // #10: 监听 repo_map_invalidated，提示刷新 CodeGraph 符号索引
  useRepoMapInvalidation();

  // 应用启动时：通知权限 + 自动更新检查 + pending/success 标记处理
  useEffect(() => {
    // 1) 通知权限（静默，失败不阻塞）
    ensureNotificationPermission().catch(() => {});

    // 2) 先查"安装成功标记"。仅当安装引导脚本真实装完并启动了新版后，才会写入该标记，
    //    存在才提示"已成功更新到 vX"。绝不以 pending 标记（写在安装开始前）当成功凭证。
    readSuccess()
      .then((installedVersion) => {
        if (installedVersion) {
          toast("success", `已成功更新到 ${installedVersion}`, 3500);
          clearSuccess().catch(() => {});
          clearPending().catch(() => {}); // 顺手清理残留的 pending
        } else {
          // 3) 无成功标记但仍有 pending → 上次更新未真实完成（安装未跑/被打断）
          return readPending().then((pending) => {
            if (pending) {
              toast(
                "error",
                // pending.version 来自 check_update 返回的 tag（形如 "v1.0.585"），已自带 v 前缀
                `上次更新（${pending.version}）未完成，安装未成功，请重新下载更新`,
                4000,
              );
              clearPending().catch(() => {});
            }
          });
        }
      })
      .catch(() => {});

    // 2.5) 安装失败标记（v1.0.381 起引导脚本在确认"没装成"时写入）
    readFailed()
      .then((raw) => {
        if (!raw) return;
        let version = "";
        let exitCode = "";
        try {
          const obj = JSON.parse(raw) as { version?: string; exit_code?: number };
          version = obj.version ?? "";
          exitCode = obj.exit_code != null ? `（安装程序退出码 ${obj.exit_code}）` : "";
        } catch {
          // 标记不是合法 JSON 也不影响提示
        }
        toast(
          "error",
          `更新${version ? " " + version : ""}未安装成功${exitCode}，当前仍是旧版本，可重试或手动下载安装包`,
          5000,
        );
        clearFailed().catch(() => {});
      })
      .catch(() => {});

    // 4) 启动时自动更新检查 + 后台下载
    runAutoUpdateFlow().catch(() => {});

    // 5) 周期检测（25 分钟）：GUI 常开数天，启动那一次检查早就过期了。
    //    先跑启动检查再起定时器，避免两者同时请求同一接口。
    const stopPeriodic = startPeriodicUpdateCheck();
    return () => {
      stopPeriodic();
    };
  }, []);

  return (
    <ErrorBoundary>
      <Layout />
      <WorkspaceTrustGate />
      <ToastContainer />
      <NotificationToast />
    </ErrorBoundary>
  );
}
