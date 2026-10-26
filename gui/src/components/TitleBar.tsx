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
  FiCpu,
  FiMaximize,
  FiChevronDown,
  FiFileText,
  FiHelpCircle,
  FiInfo,
  FiGithub,
  FiList,
} from "react-icons/fi";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { subscribeUpdate, getDownloadState } from "../services/update";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-shell";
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
  onToggleGitPanel: () => void;
  onToggleAgentView: () => void;
  onToggleTaskGraph: () => void;
  onToggleFocusMode: () => void;
  fileTreeCollapsed: boolean;
  chatPanelCollapsed: boolean;
  sessionHistoryActive: boolean;
  pluginManagerActive: boolean;
  diffViewerActive: boolean;
  dashboardVisible: boolean;
  memoryPanelActive: boolean;
  gitPanelActive: boolean;
  agentViewActive: boolean;
  taskGraphActive: boolean;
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
  onToggleGitPanel,
  onToggleAgentView,
  onToggleTaskGraph,
  onToggleFocusMode,
  fileTreeCollapsed,
  chatPanelCollapsed,
  sessionHistoryActive,
  pluginManagerActive,
  diffViewerActive,
  dashboardVisible,
  memoryPanelActive,
  gitPanelActive,
  agentViewActive,
  taskGraphActive,
  focusMode,
}: TitleBarProps) {
  const [appVersion, setAppVersion] = useState("");
  const [showHelpMenu, setShowHelpMenu] = useState(false);
  const [showAbout, setShowAbout] = useState(false);
  const helpMenuRef = useRef<HTMLDivElement>(null);
  const aboutRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    invoke<string>("get_version")
      .then((v) => setAppVersion("v" + v))
      .catch(() => setAppVersion(""));
  }, []);

  // 订阅更新状态，决定是否显示"帮助"按钮右侧徽章
  const [updateReady, setUpdateReady] = useState(false);
  const [hoverHelp, setHoverHelp] = useState(false);
  useEffect(() => {
    const unsub = subscribeUpdate((s) => {
      setUpdateReady(s.phase === "ready");
    });
    // 初始状态检查（如果应用启动时自动下载已经完成）
    const init = getDownloadState();
    if (init.phase === "ready") setUpdateReady(true);
    return unsub;
  }, []);

  // 点击外部关闭下拉菜单 + 关于弹窗
  useEffect(() => {
    const handleClickOutside = (e: MouseEvent) => {
      if (helpMenuRef.current && !helpMenuRef.current.contains(e.target as Node)) {
        setShowHelpMenu(false);
      }
      if (aboutRef.current && !aboutRef.current.contains(e.target as Node)) {
        setShowAbout(false);
      }
    };
    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, []);

  // 关闭菜单
  const closeMenus = useCallback(() => {
    setShowHelpMenu(false);
  }, []);

  // ---- 帮助菜单功能 ----
  const handleShowChangelog = useCallback(async () => {
    closeMenus();
    try {
      await open("https://gitee.com/chydroid/sinocode/blob/master/CHANGELOG.md");
    } catch { /* ignore */ }
  }, [closeMenus]);

  const handleCheckUpdate = useCallback(async () => {
    closeMenus();
    try {
      await open("https://gitee.com/chydroid/sinocode/releases");
    } catch { /* ignore */ }
  }, [closeMenus]);

  const handleHelpDocs = useCallback(async () => {
    closeMenus();
    try {
      await open("https://gitee.com/chydroid/sinocode");
    } catch { /* ignore */ }
  }, [closeMenus]);

  const handleAbout = useCallback(() => {
    closeMenus();
    setShowAbout(true);
  }, [closeMenus]);

  // 仪表盘入口已从工具栏移入帮助菜单：点击后先收起菜单再切换视图
  const handleToggleDashboard = useCallback(() => {
    closeMenus();
    onToggleDashboard();
  }, [closeMenus, onToggleDashboard]);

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

  // ---- 关于弹窗 ----
  const AboutDialog = appVersion ? (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 animate-fade-in"
      onClick={() => setShowAbout(false)}
    >
      <div
        ref={aboutRef}
        role="dialog"
        aria-modal="true"
        className="bg-surface border border-border rounded-xl shadow-2xl p-8 max-w-sm w-full mx-4 animate-slide-up text-center"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Logo */}
        <img src="/logo.png" alt="SinoCode" className="w-16 h-16 object-contain mx-auto mb-4" />
        <h2 className="text-xl font-bold text-text">SinoCode</h2>
        <p className="text-sm text-text-secondary mt-1">版本 {appVersion}</p>
        <p className="text-xs text-text-tertiary mt-4 leading-relaxed">
          开源 AI 编码助手
        </p>
        <p className="text-xs text-text-tertiary mt-1">
          基于 Rust + Tauri 构建
        </p>
        <div className="flex justify-center gap-3 mt-6">
          <button
            className="flex items-center gap-1.5 px-4 py-2 text-xs text-text-secondary hover:bg-surface-hover hover:text-text rounded-lg transition-colors border border-border"
            onClick={() => { open("https://gitee.com/chydroid/sinocode"); setShowAbout(false); }}
          >
            <FiGithub className="w-3.5 h-3.5" /> 项目主页
          </button>
          <button
            className="px-4 py-2 text-xs font-medium bg-accent text-white rounded-lg hover:bg-accent-hover transition-colors"
            onClick={() => setShowAbout(false)}
          >
            关闭
          </button>
        </div>
        <p className="text-2xs text-text-tertiary mt-4">
          Copyright &copy; 2026 SinoCode Team
        </p>
      </div>
    </div>
  ) : null;

  return (
    <>
      <div
        className="flex items-center h-9 bg-surface-secondary border-b border-divider select-none"
        onMouseDown={handleMouseDown}
        onDoubleClick={handleDoubleClick}
      >
        {/* 左侧：Logo + SinoCode */}
        <div className="flex items-center gap-2 shrink-0 pl-3 pr-0">
          <img src="/logo.png" alt="SinoCode" className="w-5 h-5 object-contain" />
          <span className="text-sm font-bold text-text tracking-wide">SinoCode</span>
        </div>

        {/* 品牌与工具栏之间的间隔：用常规间距档（原 w-[50px] 死白，
            把工具栏整体右推、右侧帮助菜单挤出可视区） */}
        <div className="w-4 shrink-0" />

        {/* 中间：工具栏按钮 */}
        <div className="flex items-center gap-1 shrink-0 px-2">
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
          <div className="w-px h-4 bg-divider mx-0.5" />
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
            onClick={onToggleTaskGraph}
            className={`p-1.5 rounded transition-colors ${
              taskGraphActive
                ? "bg-surface-active text-text"
                : "text-text-secondary hover:bg-surface-hover hover:text-text"
            }`}
            data-tooltip="任务图"
            aria-label="切换任务图面板"
            aria-pressed={taskGraphActive}
          >
            <FiList className="w-4 h-4" />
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
          <div className="w-px h-4 bg-divider mx-0.5" />
          <button
            onClick={handleOpenSettings}
            className="p-1.5 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            data-tooltip="设置"
            aria-label="设置"
          >
            <FiSettings className="w-4 h-4" />
          </button>
        </div>

        {/* 右侧：帮助菜单 + 窗口控件 */}
        <div className="flex items-center shrink-0 ml-auto">
          {/* 帮助菜单 */}
          <div className="relative" ref={helpMenuRef}>
            <div
              className="relative"
              onMouseEnter={() => setHoverHelp(true)}
              onMouseLeave={() => setHoverHelp(false)}
            >
              <button
                className="relative flex items-center gap-1 px-3 h-9 text-xs text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
                onClick={() => { setShowHelpMenu(!showHelpMenu); }}
                aria-label="帮助菜单"
                data-no-drag="true"
              >
                帮助
                {updateReady && (
                  <span
                    className="absolute -top-0.5 -right-0.5 w-4 h-4 bg-green-500 text-white text-2xs leading-4 rounded-full flex items-center justify-center font-bold shadow-sm ring-2 ring-surface"
                    title="更新已就绪，重启本项目更新"
                  >
                    1
                  </span>
                )}
                <FiChevronDown className="w-3 h-3" />
              </button>
              {/* hover 提示气泡 */}
              {updateReady && hoverHelp && !showHelpMenu && (
                <div className="absolute top-full left-1/2 -translate-x-1/2 mt-1 px-2.5 py-1 text-2xs bg-green-500 text-white rounded shadow-lg whitespace-nowrap z-40">
                  更新已就绪，重启本项目更新
                </div>
              )}
            </div>
            {showHelpMenu && (
              <div className="absolute top-full right-0 mt-0 bg-surface-secondary border border-border rounded-lg shadow-lg py-1 z-50 min-w-[200px]">
                <MenuItem icon={<FiGrid className="w-3.5 h-3.5" />} label={dashboardVisible ? "返回编辑器" : "打开仪表盘"} onClick={handleToggleDashboard} />
                <div className="h-px bg-border my-1 mx-2" />
                <MenuItem icon={<FiFileText className="w-3.5 h-3.5" />} label="显示更新日志" onClick={handleShowChangelog} />
                <MenuItem icon={<FiPackage className="w-3.5 h-3.5" />} label="检查更新..." onClick={handleCheckUpdate} />
                <div className="h-px bg-border my-1 mx-2" />
                <MenuItem icon={<FiHelpCircle className="w-3.5 h-3.5" />} label="帮助文档" onClick={handleHelpDocs} />
                <MenuItem icon={<FiInfo className="w-3.5 h-3.5" />} label="关于" onClick={handleAbout} />
              </div>
            )}
          </div>

          <WindowControls />
        </div>
      </div>

      {/* 关于弹窗 */}
      {showAbout && AboutDialog}
    </>
  );
}

/** 菜单项子组件 */
function MenuItem({ icon, label, shortcut, onClick }: {
  icon: React.ReactNode;
  label: string;
  shortcut?: string;
  onClick?: () => void;
}) {
  return (
    <button
      className="flex items-center gap-3 w-full px-3 py-1.5 text-xs text-text-secondary hover:bg-surface-hover hover:text-text transition-colors text-left"
      onClick={onClick}
    >
      <span className="shrink-0">{icon}</span>
      <span className="flex-1">{label}</span>
      {shortcut && <span className="text-text-tertiary text-2xs font-mono ml-auto">{shortcut}</span>}
    </button>
  );
}