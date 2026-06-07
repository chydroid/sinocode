import { useState, useCallback, useRef, useEffect } from "react";
import FileTree from "./FileTree";
import Editor from "./Editor";
import ChatPanel from "./ChatPanel";
import StatusBar from "./StatusBar";
import TitleBar from "./TitleBar";
import SessionHistory from "./SessionHistory";
import PluginManager from "./PluginManager";
import Dashboard from "./Dashboard";
import type { SessionDetail } from "../types";

// 面板最小宽度
const MIN_PANEL_WIDTH = 200;
const FILE_TREE_DEFAULT_WIDTH = 260;
const CHAT_PANEL_DEFAULT_WIDTH = 360;

// 右侧面板类型
type RightPanel = "chat" | "sessionHistory" | "pluginManager";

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

  // 拖拽调整宽度
  const dragging = useRef<"fileTree" | "chatPanel" | null>(null);
  const startX = useRef(0);
  const startWidth = useRef(0);

  const handleMouseDown = useCallback(
    (panel: "fileTree" | "chatPanel", e: React.MouseEvent) => {
      e.preventDefault();
      dragging.current = panel;
      startX.current = e.clientX;
      startWidth.current =
        panel === "fileTree" ? fileTreeWidth : chatPanelWidth;
      document.body.style.cursor = "col-resize";
      document.body.style.userSelect = "none";
    },
    [fileTreeWidth, chatPanelWidth]
  );

  useEffect(() => {
    const handleMouseMove = (e: MouseEvent) => {
      if (!dragging.current) return;
      const delta = e.clientX - startX.current;
      if (dragging.current === "fileTree") {
        const newWidth = Math.max(MIN_PANEL_WIDTH, startWidth.current + delta);
        setFileTreeWidth(newWidth);
      } else {
        const newWidth = Math.max(MIN_PANEL_WIDTH, startWidth.current - delta);
        setChatPanelWidth(newWidth);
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
        // 面板已折叠，展开并切换到指定面板
        setRightPanelCollapsed(false);
        setRightPanel(panel);
      } else if (rightPanel === panel) {
        // 当前已显示该面板，折叠
        setRightPanelCollapsed(true);
      } else {
        // 切换到其他面板
        setRightPanel(panel);
      }
    },
    [rightPanel, rightPanelCollapsed]
  );

  // 会话恢复处理
  const handleSelectSession = useCallback(
    (_session: SessionDetail) => {
      // 切换到聊天面板并恢复会话
      setRightPanel("chat");
      setRightPanelCollapsed(false);
      // TODO: 将 session.messages 传递给 ChatPanel
    },
    []
  );

  // 渲染右侧面板内容
  const renderRightPanel = () => {
    switch (rightPanel) {
      case "chat":
        return <ChatPanel />;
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
    }
  };

  return (
    <div className="flex flex-col h-screen bg-surface text-gray-200">
      {/* 标题栏 */}
      <TitleBar
        onToggleFileTree={() => setFileTreeCollapsed(!fileTreeCollapsed)}
        onToggleChatPanel={() => handleToggleRightPanel("chat")}
        onToggleSessionHistory={() => handleToggleRightPanel("sessionHistory")}
        onTogglePluginManager={() => handleToggleRightPanel("pluginManager")}
        onToggleDashboard={() => setDashboardVisible(!dashboardVisible)}
        fileTreeCollapsed={fileTreeCollapsed}
        chatPanelCollapsed={rightPanelCollapsed || rightPanel !== "chat"}
        sessionHistoryActive={!rightPanelCollapsed && rightPanel === "sessionHistory"}
        pluginManagerActive={!rightPanelCollapsed && rightPanel === "pluginManager"}
        dashboardVisible={dashboardVisible}
      />

      {/* 主体区域 */}
      <div className="flex flex-1 overflow-hidden">
        {/* 左侧文件树（仪表盘模式下隐藏） */}
        {!dashboardVisible && !fileTreeCollapsed && (
          <>
            <div
              style={{ width: fileTreeWidth }}
              className="flex-shrink-0 border-r border-border bg-surface-dark overflow-auto"
            >
              <FileTree />
            </div>
            {/* 拖拽分隔条 */}
            <div
              className="w-1 cursor-col-resize bg-transparent hover:bg-primary-500/30 transition-colors flex-shrink-0"
              onMouseDown={(e) => handleMouseDown("fileTree", e)}
            />
          </>
        )}

        {/* 中间区域：编辑器或仪表盘 */}
        <div className="flex-1 overflow-hidden">
          {dashboardVisible ? <Dashboard /> : <Editor />}
        </div>

        {/* 右侧面板（仪表盘模式下隐藏） */}
        {!dashboardVisible && !rightPanelCollapsed && (
          <>
            {/* 拖拽分隔条 */}
            <div
              className="w-1 cursor-col-resize bg-transparent hover:bg-primary-500/30 transition-colors flex-shrink-0"
              onMouseDown={(e) => handleMouseDown("chatPanel", e)}
            />
            <div
              style={{ width: chatPanelWidth }}
              className="flex-shrink-0 border-l border-border bg-surface-dark overflow-hidden flex flex-col"
            >
              {renderRightPanel()}
            </div>
          </>
        )}
      </div>

      {/* 底部状态栏 */}
      <StatusBar />
    </div>
  );
}
