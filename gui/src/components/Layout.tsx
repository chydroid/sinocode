import { useState, useCallback, useRef, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import FileTree from "./FileTree";
import Editor from "./Editor";
import ChatPanel from "./ChatPanel";
import StatusBar from "./StatusBar";
import TitleBar from "./TitleBar";
import SessionHistory from "./SessionHistory";
import PluginManager from "./PluginManager";
import Dashboard from "./Dashboard";
import Terminal from "./Terminal";
import SearchPanel from "./SearchPanel";
import Settings from "./Settings";
import { DiffViewer } from "./DiffViewer";
import MemoryPanel from "./MemoryPanel";
import TaskTreeView from "./TaskTreeView";
import GitPanel from "./GitPanel";
import { useAgent } from "../hooks/useAgent";
import type { SessionDetail, AppConfig } from "../types";

// 面板最小宽度
const MIN_PANEL_WIDTH = 200;
const FILE_TREE_DEFAULT_WIDTH = 260;
const CHAT_PANEL_DEFAULT_WIDTH = 360;
const TERMINAL_DEFAULT_HEIGHT = 200;

// 右侧面板类型
type RightPanel = "chat" | "sessionHistory" | "pluginManager" | "memory" | "taskTree" | "git";

export default function Layout() {
  // 面板宽度状态
  const [fileTreeWidth, setFileTreeWidth] = useState(FILE_TREE_DEFAULT_WIDTH);
  const [chatPanelWidth, setChatPanelWidth] = useState(CHAT_PANEL_DEFAULT_WIDTH);
  // 面板折叠状态
  const [fileTreeCollapsed, setFileTreeCollapsed] = useState(false);
  const [rightPanelCollapsed, setRightPanelCollapsed] = useState(false);
  // 右侧面板类型
  const [rightPanel, setRightPanel] = useState<RightPanel>("chat");
  // 仪表盘可见状态
  const [dashboardVisible, setDashboardVisible] = useState(false);
  // Diff 查看器可见状态（替换编辑器区域，类似仪表盘）
  const [diffViewerVisible, setDiffViewerVisible] = useState(false);
  // 终端面板状态
  const [terminalOpen, setTerminalOpen] = useState(false);
  const [terminalHeight, setTerminalHeight] = useState(TERMINAL_DEFAULT_HEIGHT);
  // 文件搜索面板状态
  const [showSearchPanel, setShowSearchPanel] = useState(false);
  // 设置面板状态
  const [settingsOpen, setSettingsOpen] = useState(false);

  // Agent 状态（单一实例，与 ChatPanel 共享，避免双实例状态不同步）
  const agent = useAgent();
  const {
    tokenCount,
    cost,
    contextUsage,
    currentIteration,
    maxIterations,
    modelName: agentModelName,
  } = agent;

  // 配置与连接状态
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [isConnected, setIsConnected] = useState(false);

  // 加载应用配置
  useEffect(() => {
    const loadConfig = async () => {
      try {
        const cfg = await invoke<AppConfig>("get_config");
        setConfig(cfg);
      } catch (e) {
        console.error("加载配置失败:", e);
      }
    };
    loadConfig();
  }, []);

  // 定期健康检查
  useEffect(() => {
    if (!config?.default_provider) return;

    const checkHealth = async () => {
      try {
        const healthy = await invoke<boolean>("health_check");
        setIsConnected(healthy);
      } catch {
        setIsConnected(false);
      }
    };

    checkHealth();
    const interval = setInterval(checkHealth, 30000);
    return () => clearInterval(interval);
  }, [config?.default_provider]);

  const displayModelName = agentModelName || config?.default_model || config?.model || "";

  // 拖拽调整宽度
  const dragging = useRef<"fileTree" | "chatPanel" | "terminal" | null>(null);
  const startX = useRef(0);
  const startY = useRef(0);
  const startWidth = useRef(0);
  const startHeight = useRef(0);

  const handleMouseDown = useCallback(
    (panel: "fileTree" | "chatPanel" | "terminal", e: React.MouseEvent) => {
      e.preventDefault();
      dragging.current = panel;
      startX.current = e.clientX;
      startY.current = e.clientY;
      if (panel === "fileTree") {
        startWidth.current = fileTreeWidth;
      } else if (panel === "chatPanel") {
        startWidth.current = chatPanelWidth;
      } else {
        startHeight.current = terminalHeight;
      }
      document.body.style.cursor = panel === "terminal" ? "row-resize" : "col-resize";
      document.body.style.userSelect = "none";
    },
    [fileTreeWidth, chatPanelWidth, terminalHeight]
  );

  useEffect(() => {
    const handleMouseMove = (e: MouseEvent) => {
      if (!dragging.current) return;
      if (dragging.current === "fileTree") {
        const delta = e.clientX - startX.current;
        const newWidth = Math.max(MIN_PANEL_WIDTH, startWidth.current + delta);
        setFileTreeWidth(newWidth);
      } else if (dragging.current === "chatPanel") {
        const delta = e.clientX - startX.current;
        const newWidth = Math.max(MIN_PANEL_WIDTH, startWidth.current - delta);
        setChatPanelWidth(newWidth);
      } else if (dragging.current === "terminal") {
        const delta = e.clientY - startY.current;
        const newHeight = Math.max(100, startHeight.current - delta);
        setTerminalHeight(newHeight);
      }
    };

    const handleMouseUp = () => {
      dragging.current = null;
      document.body.style.cursor = "";
      document.body.style.userSelect = "";
    };

    document.addEventListener("mousemove", handleMouseMove);
    document.addEventListener("mouseup", handleMouseUp);
    return () => {
      document.removeEventListener("mousemove", handleMouseMove);
      document.removeEventListener("mouseup", handleMouseUp);
    };
  }, []);

  // 切换右侧面板
  const handleToggleRightPanel = useCallback(
    (panel: RightPanel) => {
      if (rightPanelCollapsed) {
        setRightPanelCollapsed(false);
        setRightPanel(panel);
      } else if (rightPanel === panel) {
        setRightPanelCollapsed(true);
      } else {
        setRightPanel(panel);
      }
    },
    [rightPanel, rightPanelCollapsed]
  );

  // 会话恢复处理
  const [loadedSession, setLoadedSession] = useState<SessionDetail | null>(null);
  const handleSelectSession = useCallback(
    (session: SessionDetail) => {
      setRightPanel("chat");
      setRightPanelCollapsed(false);
      setLoadedSession(session);
    },
    []
  );
  const handleSessionLoaded = useCallback(() => setLoadedSession(null), []);

  // 切换终端
  const handleToggleTerminal = useCallback(() => {
    setTerminalOpen((prev) => !prev);
  }, []);

  // 全局快捷键：文件搜索 (Ctrl+P) 和内容搜索 (Ctrl+Shift+F)
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      // Ctrl+P - 文件搜索
      if (e.ctrlKey && e.key === "p" && !e.shiftKey) {
        e.preventDefault();
        setShowSearchPanel(true);
      }
      // Ctrl+Shift+F - 内容搜索
      if (e.ctrlKey && e.shiftKey && (e.key === "F" || e.key === "f")) {
        e.preventDefault();
        setShowSearchPanel(true);
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);

  // 打开文件（通过事件分发到 Editor 组件）
  const handleOpenFile = useCallback((path: string) => {
    window.dispatchEvent(new CustomEvent("open-file", { detail: path }));
  }, []);

  // 监听拖放文件事件（Tauri 2.x drag-drop）
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let mounted = true;
    (async () => {
      unlisten = await listen<{ paths: string[] }>("tauri://drag-drop", (event) => {
        const paths = event.payload?.paths;
        if (paths && paths.length > 0) {
          // 打开第一个拖入的文件
          handleOpenFile(paths[0]);
        }
      });
      // 处理在 listen resolve 前组件已卸载的情况
      if (!mounted && unlisten) {
        unlisten();
        unlisten = null;
      }
    })();
    return () => {
      mounted = false;
      unlisten?.();
    };
  }, [handleOpenFile]);

  // 渲染右侧面板内容
  const renderRightPanel = () => {
    switch (rightPanel) {
      case "chat":
        return (
          <ChatPanel
            loadedSession={loadedSession}
            onSessionLoaded={handleSessionLoaded}
            agent={agent}
          />
        );
      case "sessionHistory":
        return (
          <SessionHistory
            onSelectSession={handleSelectSession}
            onClose={() => setRightPanelCollapsed(true)}
          />
        );
      case "pluginManager":
        return (
          <PluginManager onClose={() => setRightPanelCollapsed(true)} />
        );
      case "memory":
        return (
          <MemoryPanel onClose={() => setRightPanelCollapsed(true)} />
        );
      case "taskTree":
        return (
          <TaskTreeView onClose={() => setRightPanelCollapsed(true)} />
        );
      case "git":
        return (
          <GitPanel onClose={() => setRightPanelCollapsed(true)} />
        );
    }
  };

  return (
    <div className="flex flex-col h-screen bg-surface text-text">
      {/* 标题栏 */}
      <TitleBar
        onToggleFileTree={() => !dashboardVisible && setFileTreeCollapsed(!fileTreeCollapsed)}
        onToggleChatPanel={() => !dashboardVisible && handleToggleRightPanel("chat")}
        onToggleSessionHistory={() => !dashboardVisible && handleToggleRightPanel("sessionHistory")}
        onTogglePluginManager={() => !dashboardVisible && handleToggleRightPanel("pluginManager")}
        onToggleMemoryPanel={() => !dashboardVisible && handleToggleRightPanel("memory")}
        onToggleTaskTree={() => !dashboardVisible && handleToggleRightPanel("taskTree")}
        onToggleGitPanel={() => !dashboardVisible && handleToggleRightPanel("git")}
        onToggleDiffViewer={() => !dashboardVisible && setDiffViewerVisible(!diffViewerVisible)}
        onToggleDashboard={() => setDashboardVisible(!dashboardVisible)}
        onToggleTerminal={handleToggleTerminal}
        onOpenSettings={() => setSettingsOpen(true)}
        fileTreeCollapsed={fileTreeCollapsed}
        chatPanelCollapsed={rightPanelCollapsed || rightPanel !== "chat"}
        sessionHistoryActive={!rightPanelCollapsed && rightPanel === "sessionHistory"}
        pluginManagerActive={!rightPanelCollapsed && rightPanel === "pluginManager"}
        memoryPanelActive={!rightPanelCollapsed && rightPanel === "memory"}
        taskTreeActive={!rightPanelCollapsed && rightPanel === "taskTree"}
        gitPanelActive={!rightPanelCollapsed && rightPanel === "git"}
        diffViewerActive={diffViewerVisible}
        dashboardVisible={dashboardVisible}
        terminalOpen={terminalOpen}
      />

      {/* 主体区域 */}
      <div className="flex flex-1 overflow-hidden">
        {/* 左侧文件树（仪表盘模式下隐藏） */}
        {!dashboardVisible && !fileTreeCollapsed && (
          <>
            <div
              style={{ width: fileTreeWidth }}
              className="flex-shrink-0 border-r border-border bg-surface-secondary overflow-auto transition-all duration-200"
            >
              <FileTree />
            </div>
            {/* 拖拽分隔条 */}
            <div
              className="w-1.5 cursor-col-resize bg-transparent hover:bg-accent/30 transition-colors flex-shrink-0"
              onMouseDown={(e) => handleMouseDown("fileTree", e)}
            />
          </>
        )}

        {/* 中间区域：编辑器或仪表盘或 DiffViewer + 终端 */}
        <div className="flex-1 flex flex-col overflow-hidden">
          <div className="flex-1 overflow-hidden">
            {dashboardVisible ? (
              <Dashboard />
            ) : diffViewerVisible ? (
              <DiffViewer />
            ) : (
              <Editor />
            )}
          </div>

          {/* 底部终端面板 */}
          {terminalOpen && !dashboardVisible && !diffViewerVisible && (
            <>
              {/* 终端拖拽分隔条 */}
              <div
                className="h-1.5 cursor-row-resize bg-transparent hover:bg-accent/30 transition-colors flex-shrink-0"
                onMouseDown={(e) => handleMouseDown("terminal", e)}
              />
              <div
                style={{ height: terminalHeight }}
                className="flex-shrink-0 overflow-hidden transition-all duration-200"
              >
                <Terminal onClose={() => setTerminalOpen(false)} />
              </div>
            </>
          )}
        </div>

        {/* 右侧面板（仪表盘模式下隐藏） */}
        {!dashboardVisible && !rightPanelCollapsed && (
          <>
            {/* 拖拽分隔条 */}
            <div
              className="w-1.5 cursor-col-resize bg-transparent hover:bg-accent/30 transition-colors flex-shrink-0"
              onMouseDown={(e) => handleMouseDown("chatPanel", e)}
            />
            <div
              style={{ width: chatPanelWidth }}
              className="flex-shrink-0 border-l border-border bg-surface-secondary overflow-hidden flex flex-col transition-all duration-200"
            >
              {renderRightPanel()}
            </div>
          </>
        )}
      </div>

      {/* 底部状态栏 */}
      <StatusBar
        isConnected={isConnected}
        tokenCount={tokenCount}
        modelName={displayModelName}
        cost={cost}
        contextUsage={contextUsage}
        currentIteration={currentIteration}
        maxIterations={maxIterations}
        terminalOpen={terminalOpen}
        onToggleTerminal={handleToggleTerminal}
        planMode={config?.plan_mode ?? false}
      />

      {/* 文件搜索面板 */}
      <SearchPanel
        isOpen={showSearchPanel}
        onClose={() => setShowSearchPanel(false)}
        onOpenFile={handleOpenFile}
        projectRoot={config?.project_root || ""}
      />

      {/* 设置面板 */}
      {settingsOpen && <Settings onClose={() => setSettingsOpen(false)} />}
    </div>
  );
}
