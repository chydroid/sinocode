import Layout from "./components/Layout";
import { ToastContainer } from "./components/Toast";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { useConfigReload } from "./hooks/useConfigReload";

export default function App() {
  // G6: 监听后端配置热重载事件（外部编辑 config.toml 触发），
  // 桥接为前端 "config-changed" DOM CustomEvent，统一刷新所有监听组件
  useConfigReload();

  return (
    <ErrorBoundary>
      <Layout />
      <ToastContainer />
    </ErrorBoundary>
  );
}
