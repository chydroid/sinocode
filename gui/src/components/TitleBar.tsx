import { useCallback } from "react";
import { FiSidebar,
  FiMessageSquare,
  FiSettings,
  FiFolder,
  FiClock,
  FiPackage,
  FiGrid,
  FiGitCommit,
  FiGitBranch,
  FiDatabase,
  FiList,
  FiCpu,
  FiMaximize,
} from "react-icons/fi";
import { getCurrentWindow } from "@tauri-apps/api/window";
import WindowControls from "./WindowControls";

interface TitleBarProps {
  onToggleFileTree: () => void;
  onToggleChatPanel: () => void;
  onToggleSessionHistory: () => void;
  onTogglePluginManager: () => void;
  onToggleDiffViewer: () => void;
  onToggleDashboard: () => void;
  onOpenSettings: () => void;
  onToggleMemoryPanel: () => void;
  onToggleTaskTree: () => void;
  onToggleGitPanel: () => void;
  onToggleAgentView: () => void;
  onToggleFocusMode: () => void;
  fileTreeCollapsed: boolean;
  chatPanelCollapsed: boolean;
  sessionHistoryActive: boolean;
  pluginManagerActive: boolean;
  diffViewerActive: boolean;
  dashboardVisible: boolean;
  memoryPanelActive: boolean;
  taskTreeActive: boolean;
  gitPanelActive: boolean;
  agentViewActive: boolean;
  focusMode: boolean;
  projectRoot: string;
}

export default function TitleBar({
  onToggleFileTree,
  onToggleChatPanel,
  onToggleSessionHistory,
  onTogglePluginManager,
  onToggleDiffViewer,
  onToggleDashboard,
  onOpenSettings,
  onToggleMemoryPanel,
  onToggleTaskTree,
  onToggleGitPanel,
  onToggleAgentView,
  onToggleFocusMode,
  fileTreeCollapsed,
  chatPanelCollapsed,
  sessionHistoryActive,
  pluginManagerActive,
  diffViewerActive,
  dashboardVisible,
  memoryPanelActive,
  taskTreeActive,
  gitPanelActive,
  agentViewActive,
  focusMode,
  projectRoot,
}: TitleBarProps) {
  const projectPath = projectRoot || "";

  const handleOpenSettings = () => {
    onOpenSettings();
  };

  const handleDoubleClick = useCallback(() => {
    getCurrentWindow().toggleMaximize();
  }, []);

  return (
    <div className="flex items-center h-9 bg-surface-secondary border-b border-border select-none" data-tauri-drag-region onDoubleClick={handleDoubleClick}>
      {/* 左侧：App 图标 + 项目路径 */}
      <div className="flex items-center gap-2 min-w-0 flex-1 px-3">
        <FiFolder className="w-4 h-4 text-accent shrink-0" />
        <span
          className="text-sm font-medium text-text truncate"
          title={projectPath}
        >
          {projectPath || "CnCoder - AI编码助手"}
        </span>
      </div>

      {/* 中间：工具栏按钮（非拖拽区域） */}
      <div className="flex items-center gap-1 shrink-0 px-2" data-tauri-drag-region="false">
        <button
          onClick={onToggleDashboard}
          className={`p-1.5 rounded transition-colors ${
            dashboardVisible
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip={dashboardVisible ? "返回编辑器" : "打开仪表盘"}
          aria-label={dashboardVisible ? "返回编辑器" : "打开仪表盘"}
          aria-pressed={dashboardVisible}
        >
          <FiGrid className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleFileTree}
          className={`p-1.5 rounded transition-colors ${
            !fileTreeCollapsed
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip={fileTreeCollapsed ? "显示文件树" : "隐藏文件树"}
          aria-label={fileTreeCollapsed ? "显示文件树" : "隐藏文件树"}
          aria-pressed={!fileTreeCollapsed}
        >
          <FiSidebar className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleChatPanel}
          className={`p-1.5 rounded transition-colors ${
            !chatPanelCollapsed
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip={chatPanelCollapsed ? "显示 AI 面板" : "隐藏 AI 面板"}
          aria-label={chatPanelCollapsed ? "显示 AI 面板" : "隐藏 AI 面板"}
          aria-pressed={!chatPanelCollapsed}
        >
          <FiMessageSquare className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleFocusMode}
          className={`p-1.5 rounded transition-colors ${
            focusMode
              ? "bg-accent/30 text-accent"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip={focusMode ? "退出纯交互模式 (Ctrl+Shift+M)" : "纯交互模式 (Ctrl+Shift+M)"}
          aria-label="切换纯交互模式"
          aria-pressed={focusMode}
        >
          <FiMaximize className="w-4 h-4" />
        </button>
        <div className="w-px h-4 bg-border mx-0.5" />
        <button
          onClick={onToggleSessionHistory}
          className={`p-1.5 rounded transition-colors ${
            sessionHistoryActive
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip="会话历史"
          aria-label="会话历史"
          aria-pressed={sessionHistoryActive}
        >
          <FiClock className="w-4 h-4" />
        </button>
        <button
          onClick={onTogglePluginManager}
          className={`p-1.5 rounded transition-colors ${
            pluginManagerActive
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip="插件管理"
          aria-label="插件管理"
          aria-pressed={pluginManagerActive}
        >
          <FiPackage className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleMemoryPanel}
          className={`p-1.5 rounded transition-colors ${
            memoryPanelActive
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip="持久化记忆"
          aria-label="持久化记忆"
          aria-pressed={memoryPanelActive}
        >
          <FiDatabase className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleTaskTree}
          className={`p-1.5 rounded transition-colors ${
            taskTreeActive
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip="任务树"
          aria-label="任务树"
          aria-pressed={taskTreeActive}
        >
          <FiList className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleGitPanel}
          className={`p-1.5 rounded transition-colors ${
            gitPanelActive
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip="Git 面板"
          aria-label="Git 面板"
          aria-pressed={gitPanelActive}
        >
          <FiGitBranch className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleAgentView}
          className={`p-1.5 rounded transition-colors ${
            agentViewActive
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip="子智能体视图"
          aria-label="切换子智能体视图"
          aria-pressed={agentViewActive}
        >
          <FiCpu className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleDiffViewer}
          className={`p-1.5 rounded transition-colors ${
            diffViewerActive
              ? "bg-surface-active text-text"
              : "text-text-secondary hover:bg-surface-hover hover:text-text"
          }`}
          data-tooltip="检查点 & Diff 查看器"
          aria-label="检查点与 Diff 查看器"
          aria-pressed={diffViewerActive}
        >
          <FiGitCommit className="w-4 h-4" />
        </button>
        <div className="w-px h-4 bg-border mx-0.5" />
        <button
          onClick={handleOpenSettings}
          className="p-1.5 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
          data-tooltip="设置"
          aria-label="设置"
        >
          <FiSettings className="w-4 h-4" />
        </button>
      </div>

      {/* 右侧：窗口控件 */}
      <WindowControls />
    </div>
  );
}