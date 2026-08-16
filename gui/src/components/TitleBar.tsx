import { useCallback, useEffect, useRef, useState } from "react";
import {
  FiSidebar,
  FiMessageSquare,
  FiSettings,
  FiClock,
  FiPackage,
  FiGrid,
  FiGitCommit,
  FiGitBranch,
  FiDatabase,
  FiList,
  FiCpu,
  FiMaximize,
  FiChevronDown,
  FiFileText,
  FiHelpCircle,
  FiInfo,
  FiRotateCcw,
  FiRotateCw,
  FiCopy,
  FiScissors,
  FiClipboard,
} from "react-icons/fi";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { invoke } from "@tauri-apps/api/core";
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
}: TitleBarProps) {
  const [appVersion, setAppVersion] = useState("");
  const [showEditMenu, setShowEditMenu] = useState(false);
  const [showHelpMenu, setShowHelpMenu] = useState(false);
  const editMenuRef = useRef<HTMLDivElement>(null);
  const helpMenuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    invoke<string>("get_version")
      .then((v) => setAppVersion("v" + v))
      .catch(() => setAppVersion(""));
  }, []);

  // 点击外部关闭下拉菜单
  useEffect(() => {
    const handleClickOutside = (e: MouseEvent) => {
      if (editMenuRef.current && !editMenuRef.current.contains(e.target as Node)) {
        setShowEditMenu(false);
      }
      if (helpMenuRef.current && !helpMenuRef.current.contains(e.target as Node)) {
        setShowHelpMenu(false);
      }
    };
    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, []);

  const handleOpenSettings = () => {
    onOpenSettings();
  };

  const handleDoubleClick = useCallback(() => {
    getCurrentWindow().toggleMaximize();
  }, []);

  // 鼠标按下启动窗口拖拽（按钮等交互元素会被自动排除）
  const handleMouseDown = useCallback((e: React.MouseEvent) => {
    const target = e.target as HTMLElement;
    if (target.closest("button, [role='button'], input, select, textarea, a")) return;
    if (target.closest('[data-no-drag="true"]')) return;
    getCurrentWindow().startDragging();
  }, []);

  return (
    <div
      className="flex items-center h-9 bg-surface-secondary border-b border-border select-none"
      onMouseDown={handleMouseDown}
      onDoubleClick={handleDoubleClick}
    >
      {/* 左侧：Logo + CnCoder + 版本号 */}
      <div className="flex items-center gap-2 shrink-0 pl-3 pr-0">
        {/* Logo 图标 */}
        <svg className="w-5 h-5 text-accent" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <polyline points="16 18 22 12 16 6" />
          <polyline points="8 6 2 12 8 18" />
        </svg>
        <span className="text-sm font-bold text-text tracking-wide">CnCoder</span>
        <span className="text-xs text-text-tertiary font-mono">{appVersion}</span>
      </div>

      {/* 50px 间隔 */}
      <div className="w-[50px] shrink-0" />

      {/* 中间：工具栏按钮 */}
      <div className="flex items-center gap-1 shrink-0 px-2">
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

      {/* 右侧：编辑 + 帮助菜单 + 窗口控件 */}
      <div className="flex items-center shrink-0 ml-auto">
        {/* 编辑菜单 */}
        <div className="relative" ref={editMenuRef}>
          <button
            className="flex items-center gap-1 px-3 h-9 text-xs text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            onClick={() => { setShowEditMenu(!showEditMenu); setShowHelpMenu(false); }}
            aria-label="编辑菜单"
            data-no-drag="true"
          >
            编辑 <FiChevronDown className="w-3 h-3" />
          </button>
          {showEditMenu && (
            <div className="absolute top-full right-0 mt-0 bg-surface-secondary border border-border rounded-lg shadow-lg py-1 z-50 min-w-[200px]">
              <MenuItem icon={<FiRotateCcw className="w-3.5 h-3.5" />} label="撤销" shortcut="Ctrl+Z" />
              <MenuItem icon={<FiRotateCw className="w-3.5 h-3.5" />} label="重做" shortcut="Ctrl+Shift+Z" />
              <div className="h-px bg-border my-1 mx-2" />
              <MenuItem icon={<FiCopy className="w-3.5 h-3.5" />} label="复制" shortcut="Ctrl+C" />
              <MenuItem icon={<FiScissors className="w-3.5 h-3.5" />} label="剪切" shortcut="Ctrl+X" />
              <MenuItem icon={<FiClipboard className="w-3.5 h-3.5" />} label="粘贴" shortcut="Ctrl+V" />
            </div>
          )}
        </div>

        {/* 帮助菜单 */}
        <div className="relative" ref={helpMenuRef}>
          <button
            className="flex items-center gap-1 px-3 h-9 text-xs text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            onClick={() => { setShowHelpMenu(!showHelpMenu); setShowEditMenu(false); }}
            aria-label="帮助菜单"
            data-no-drag="true"
          >
            帮助 <FiChevronDown className="w-3 h-3" />
          </button>
          {showHelpMenu && (
            <div className="absolute top-full right-0 mt-0 bg-surface-secondary border border-border rounded-lg shadow-lg py-1 z-50 min-w-[200px]">
              <MenuItem icon={<FiFileText className="w-3.5 h-3.5" />} label="显示更新日志" />
              <MenuItem icon={<FiPackage className="w-3.5 h-3.5" />} label="检查更新..." />
              <div className="h-px bg-border my-1 mx-2" />
              <MenuItem icon={<FiHelpCircle className="w-3.5 h-3.5" />} label="帮助文档" />
              <MenuItem icon={<FiInfo className="w-3.5 h-3.5" />} label="关于" />
            </div>
          )}
        </div>

        <WindowControls />
      </div>
    </div>
  );
}

/** 菜单项子组件 */
function MenuItem({ icon, label, shortcut }: { icon: React.ReactNode; label: string; shortcut?: string }) {
  return (
    <button
      className="flex items-center gap-3 w-full px-3 py-1.5 text-xs text-text-secondary hover:bg-surface-hover hover:text-text transition-colors text-left"
      onClick={() => {}}
    >
      <span className="shrink-0">{icon}</span>
      <span className="flex-1">{label}</span>
      {shortcut && <span className="text-text-tertiary text-[10px] font-mono ml-auto">{shortcut}</span>}
    </button>
  );
}