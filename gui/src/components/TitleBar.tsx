import {
  FiSidebar,
  FiMessageSquare,
  FiSettings,
  FiFolder,
  FiClock,
  FiPackage,
  FiGrid,
} from "react-icons/fi";

interface TitleBarProps {
  onToggleFileTree: () => void;
  onToggleChatPanel: () => void;
  onToggleSessionHistory: () => void;
  onTogglePluginManager: () => void;
  onToggleDashboard: () => void;
  fileTreeCollapsed: boolean;
  chatPanelCollapsed: boolean;
  sessionHistoryActive: boolean;
  pluginManagerActive: boolean;
  dashboardVisible: boolean;
}

export default function TitleBar({
  onToggleFileTree,
  onToggleChatPanel,
  onToggleSessionHistory,
  onTogglePluginManager,
  onToggleDashboard,
  fileTreeCollapsed,
  chatPanelCollapsed,
  sessionHistoryActive,
  pluginManagerActive,
  dashboardVisible,
}: TitleBarProps) {
  return (
    <div className="flex items-center justify-between h-9 px-3 bg-surface-dark border-b border-border select-none" data-tauri-drag-region>
      {/* 左侧：菜单和项目名 */}
      <div className="flex items-center gap-2" data-tauri-drag-region>
        {/* 项目图标和名称 */}
        <FiFolder className="w-4 h-4 text-primary-400" />
        <span className="text-sm font-medium text-gray-200">CnCoder</span>
        <span className="text-xs text-gray-500">v0.1.0-alpha</span>
      </div>

      {/* 右侧：工具栏按钮 */}
      <div className="flex items-center gap-1">
        <button
          onClick={onToggleDashboard}
          className={`p-1.5 rounded transition-colors ${
            dashboardVisible
              ? "bg-surface-lighter text-white"
              : "text-gray-400 hover:bg-surface-light hover:text-white"
          }`}
          title={dashboardVisible ? "返回编辑器" : "打开仪表盘"}
        >
          <FiGrid className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleFileTree}
          className={`p-1.5 rounded transition-colors ${
            !fileTreeCollapsed
              ? "bg-surface-lighter text-white"
              : "text-gray-400 hover:bg-surface-light hover:text-white"
          }`}
          title={fileTreeCollapsed ? "显示文件树" : "隐藏文件树"}
        >
          <FiSidebar className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleChatPanel}
          className={`p-1.5 rounded transition-colors ${
            !chatPanelCollapsed
              ? "bg-surface-lighter text-white"
              : "text-gray-400 hover:bg-surface-light hover:text-white"
          }`}
          title={chatPanelCollapsed ? "显示 AI 面板" : "隐藏 AI 面板"}
        >
          <FiMessageSquare className="w-4 h-4" />
        </button>
        <button
          onClick={onToggleSessionHistory}
          className={`p-1.5 rounded transition-colors ${
            sessionHistoryActive
              ? "bg-surface-lighter text-white"
              : "text-gray-400 hover:bg-surface-light hover:text-white"
          }`}
          title="会话历史"
        >
          <FiClock className="w-4 h-4" />
        </button>
        <button
          onClick={onTogglePluginManager}
          className={`p-1.5 rounded transition-colors ${
            pluginManagerActive
              ? "bg-surface-lighter text-white"
              : "text-gray-400 hover:bg-surface-light hover:text-white"
          }`}
          title="插件管理"
        >
          <FiPackage className="w-4 h-4" />
        </button>
        <button
          className="p-1.5 rounded text-gray-400 hover:bg-surface-light hover:text-white transition-colors"
          title="设置"
        >
          <FiSettings className="w-4 h-4" />
        </button>
      </div>
    </div>
  );
}
