import { useCallback, useEffect, useRef, useState } from "react";
import {
  FiSidebar,
  FiMessageSquare,
  FiSettings,
  FiClock,
  FiPackage,
  FiGitCommit,
  FiGrid,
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
  FiBell,
} from "react-icons/fi";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { subscribeUpdate, getDownloadState } from "../services/update";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-shell";
import WindowControls from "./WindowControls";

/// 后端 check_update 返回的 latest_version 是 tag（形如 "v1.0.585"），
/// 已自带 v 前缀；旧版本可能返回裸版本号。统一成恰好一个 v，避免徽章出现 "vv1.0.x"。
export function formatVersionLabel(version: string): string {
  const trimmed = version.trim();
  if (!trimmed) return "";
  return `v${trimmed.replace(/^v+/i, "")}`;
}

interface TitleBarProps {
  onToggleFileTree: () => void;
  onToggleChatPanel: () => void;
  onOpenSessionHistory: () => void;
  onOpenPluginManager: () => void;
  onOpenMemoryPanel: () => void;
  onOpenGitPanel: () => void;
  onOpenAgentView: () => void;
  onOpenTaskGraph: () => void;
  onOpenSchedule: () => void;
  onOpenToastHistory: () => void;
  onToggleDiffViewer: () => void;
  onToggleDashboard: () => void;
  onOpenSettings: () => void;
  onToggleFocusMode: () => void;
  fileTreeCollapsed: boolean;
  chatPanelCollapsed: boolean;
  diffViewerActive: boolean;
  focusMode: boolean;
  projectRoot: string;
}

export default function TitleBar({
  onToggleFileTree,
  onToggleChatPanel,
  onOpenSessionHistory,
  onOpenPluginManager,
  onOpenMemoryPanel,
  onOpenGitPanel,
  onOpenAgentView,
  onOpenTaskGraph,
  onOpenSchedule,
  onOpenToastHistory,
  onToggleDiffViewer,
  onToggleDashboard,
  onOpenSettings,
  onToggleFocusMode,
  fileTreeCollapsed,
  chatPanelCollapsed,
  diffViewerActive,
  focusMode,
}: TitleBarProps) {
  const [appVersion, setAppVersion] = useState("");
  const [showHelpMenu, setShowHelpMenu] = useState(false);
  // 「工具」菜单与「帮助」菜单并列；两个下拉互斥打开
  const [showToolsMenu, setShowToolsMenu] = useState(false);
  const [showAbout, setShowAbout] = useState(false);
  const helpMenuRef = useRef<HTMLDivElement>(null);
  const toolsMenuRef = useRef<HTMLDivElement>(null);
  const aboutRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    invoke<string>("get_version")
      .then((v) => setAppVersion("v" + v))
      .catch(() => setAppVersion(""));
  }, []);

  // 订阅更新状态，决定是否显示"帮助"按钮右侧徽章
  // ready（已下载就绪）→ 绿色实心 1；仅发现新版未下载 → 青色描边 1。
  // 周期检测会让「仅发现」成为常见状态（自动更新关闭时），只认 ready
  // 就等于关掉开关的用户永远看不到提示。
  const [updateReady, setUpdateReady] = useState(false);
  const [updateAvailable, setUpdateAvailable] = useState(false);
  const [updateVersion, setUpdateVersion] = useState("");
  const [hoverHelp, setHoverHelp] = useState(false);
  useEffect(() => {
    const unsub = subscribeUpdate((s) => {
      setUpdateReady(s.phase === "ready");
      setUpdateAvailable(s.updateAvailable);
      setUpdateVersion(s.latestVersion);
    });
    // 初始状态检查（如果应用启动时自动下载已经完成）
    const init = getDownloadState();
    if (init.phase === "ready") setUpdateReady(true);
    setUpdateAvailable(init.updateAvailable);
    setUpdateVersion(init.latestVersion);
    return unsub;
  }, []);

  // 徽章是否显示 + 对应文案
  const showUpdateBadge = updateReady || updateAvailable;
  const versionLabel = formatVersionLabel(updateVersion);
  const updateBadgeHint = updateReady
    ? `更新 ${versionLabel ? versionLabel + " " : ""}已就绪，重启本项目更新`
    : `发现新版本${versionLabel ? " " + versionLabel : ""}，可在设置中下载安装`;

  // 点击外部关闭下拉菜单 + 关于弹窗
  useEffect(() => {
    const handleClickOutside = (e: MouseEvent) => {
      if (helpMenuRef.current && !helpMenuRef.current.contains(e.target as Node)) {
        setShowHelpMenu(false);
      }
      if (toolsMenuRef.current && !toolsMenuRef.current.contains(e.target as Node)) {
        setShowToolsMenu(false);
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
    setShowToolsMenu(false);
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
      await open("https://github.com/chydroid/sinocode/releases");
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

  // 工具菜单：先收起菜单再打开对应工具 Tab，避免下拉层残留在界面上
  const handleOpenSessionHistory = useCallback(() => {
    closeMenus();
    onOpenSessionHistory();
  }, [closeMenus, onOpenSessionHistory]);

  const handleOpenPluginManager = useCallback(() => {
    closeMenus();
    onOpenPluginManager();
  }, [closeMenus, onOpenPluginManager]);

  const handleOpenMemoryPanel = useCallback(() => {
    closeMenus();
    onOpenMemoryPanel();
  }, [closeMenus, onOpenMemoryPanel]);

  const handleOpenGitPanel = useCallback(() => {
    closeMenus();
    onOpenGitPanel();
  }, [closeMenus, onOpenGitPanel]);

  const handleOpenAgentView = useCallback(() => {
    closeMenus();
    onOpenAgentView();
  }, [closeMenus, onOpenAgentView]);

  const handleOpenTaskGraph = useCallback(() => {
    closeMenus();
    onOpenTaskGraph();
  }, [closeMenus, onOpenTaskGraph]);

  const handleOpenSchedule = useCallback(() => {
    closeMenus();
    onOpenSchedule();
  }, [closeMenus, onOpenSchedule]);

  const handleToggleDiffViewer = useCallback(() => {
    closeMenus();
    onToggleDiffViewer();
  }, [closeMenus, onToggleDiffViewer]);

  const handleOpenToastHistory = useCallback(() => {
    closeMenus();
    onOpenToastHistory();
  }, [closeMenus, onOpenToastHistory]);

  const handleOpenSettings = useCallback(() => {
    closeMenus();
    onOpenSettings();
  }, [closeMenus, onOpenSettings]);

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
        className="flex items-center h-11 bg-surface-secondary/95 border-b border-divider shadow-sm select-none"
        onMouseDown={handleMouseDown}
        onDoubleClick={handleDoubleClick}
      >
        {/* 左侧：Logo + SinoCode */}
        <div className="flex items-center gap-2.5 shrink-0 pl-3.5 pr-0">
          <img src="/logo.png" alt="SinoCode" className="w-5 h-5 object-contain" />
          <span className="text-[13px] font-semibold text-text tracking-[0.02em]">SinoCode</span>
        </div>

        {/* 品牌与工具栏之间的间隔：用常规间距档（原 w-[50px] 死白，
            把工具栏整体右推、右侧帮助菜单挤出可视区） */}
        <div className="w-4 shrink-0" />

        {/* 中间：工具栏按钮 */}
        <div className="flex items-center gap-1 shrink-0 px-2">
          <button
            onClick={onToggleFileTree}
            className={`rounded-md p-2 transition-colors ${
              !fileTreeCollapsed
                ? "bg-accent/15 text-accent"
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
            className={`rounded-md p-2 transition-colors ${
              !chatPanelCollapsed
                ? "bg-accent/15 text-accent"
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
            className={`rounded-md p-2 transition-colors ${
              focusMode
                ? "bg-accent/15 text-accent"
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
            onClick={handleOpenSettings}
            className="rounded-md p-2 text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            data-tooltip="设置 (Ctrl+,)"
            aria-label="设置"
          >
            <FiSettings className="w-4 h-4" />
          </button>
        </div>

        {/* 右侧：工具菜单 + 帮助菜单 + 窗口控件 */}
        <div className="flex items-center shrink-0 ml-auto">
          {/* 工具菜单：不常用工具统一收在这里，工具栏只保留高频开关 */}
          <div className="relative" ref={toolsMenuRef}>
            <button
              className="flex items-center gap-1.5 px-3.5 h-11 text-xs text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
              onClick={() => {
                setShowToolsMenu((v) => !v);
                setShowHelpMenu(false);
              }}
              aria-label="工具菜单"
              aria-haspopup="menu"
              aria-expanded={showToolsMenu}
              data-no-drag="true"
            >
              工具
              <FiChevronDown className="w-3 h-3" />
            </button>
            {showToolsMenu && (
              <div
                className="absolute top-full right-0 mt-1 bg-surface/95 backdrop-blur border border-border rounded-xl shadow-floating py-1.5 z-[60] min-w-[250px]"
                role="menu"
                aria-label="工具"
              >
                <MenuItem
                  icon={<FiGrid className="w-3.5 h-3.5" />}
                  label="仪表盘"
                  shortcut="Ctrl+Shift+D"
                  onClick={handleToggleDashboard}
                />
                <div className="h-px bg-border my-1 mx-2" />
                <MenuItem
                  icon={<FiClock className="w-3.5 h-3.5" />}
                  label="会话历史"
                  shortcut="Ctrl+Shift+E"
                  onClick={handleOpenSessionHistory}
                />
                <MenuItem
                  icon={<FiPackage className="w-3.5 h-3.5" />}
                  label="插件管理"
                  shortcut="Ctrl+Shift+X"
                  onClick={handleOpenPluginManager}
                />
                <MenuItem
                  icon={<FiDatabase className="w-3.5 h-3.5" />}
                  label="持久化记忆"
                  shortcut="Ctrl+Shift+Y"
                  onClick={handleOpenMemoryPanel}
                />
                <MenuItem
                  icon={<FiGitBranch className="w-3.5 h-3.5" />}
                  label="Git 面板"
                  shortcut="Ctrl+Shift+G"
                  onClick={handleOpenGitPanel}
                />
                <MenuItem
                  icon={<FiCpu className="w-3.5 h-3.5" />}
                  label="子智能体视图"
                  shortcut="Ctrl+Shift+A"
                  onClick={handleOpenAgentView}
                />
                <MenuItem
                  icon={<FiList className="w-3.5 h-3.5" />}
                  label="任务图"
                  shortcut="Ctrl+Shift+T"
                  onClick={handleOpenTaskGraph}
                />
                <MenuItem
                  icon={<FiClock className="w-3.5 h-3.5" />}
                  label="定时任务"
                  onClick={handleOpenSchedule}
                />
                <div className="h-px bg-border my-1 mx-2" />
                <MenuItem
                  icon={<FiGitCommit className="w-3.5 h-3.5" />}
                  label={diffViewerActive ? "关闭检查点 & Diff 查看器" : "检查点 & Diff 查看器"}
                  shortcut="Ctrl+Shift+K"
                  onClick={handleToggleDiffViewer}
                />
                <div className="h-px bg-border my-1 mx-2" />
                <MenuItem
                  icon={<FiSettings className="w-3.5 h-3.5" />}
                  label="设置"
                  shortcut="Ctrl+,"
                  onClick={handleOpenSettings}
                />
              </div>
            )}
          </div>

          {/* 帮助菜单 */}
          <div className="relative" ref={helpMenuRef}>
            <div
              className="relative"
              onMouseEnter={() => setHoverHelp(true)}
              onMouseLeave={() => setHoverHelp(false)}
            >
              <button
                className="relative flex items-center gap-1.5 px-3.5 h-11 text-xs text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
                onClick={() => {
                  setShowHelpMenu((v) => !v);
                  setShowToolsMenu(false);
                }}
                aria-label="帮助菜单"
                aria-haspopup="menu"
                aria-expanded={showHelpMenu}
                data-no-drag="true"
              >
                帮助
                {showUpdateBadge && (
                  <span
                    className={`absolute -top-0.5 -right-0.5 w-4 h-4 text-2xs leading-4 rounded-full flex items-center justify-center font-bold shadow-sm ring-2 ring-surface ${
                      updateReady
                        ? "bg-green-500 text-white"
                        : "bg-accent text-white"
                    }`}
                    title={updateBadgeHint}
                  >
                    1
                  </span>
                )}
                <FiChevronDown className="w-3 h-3" />
              </button>
              {/* hover 提示气泡 */}
              {showUpdateBadge && hoverHelp && !showHelpMenu && (
                <div
                  className={`absolute top-full left-1/2 -translate-x-1/2 mt-1 px-2.5 py-1 text-2xs text-white rounded shadow-lg whitespace-nowrap z-40 ${
                    updateReady ? "bg-green-500" : "bg-accent"
                  }`}
                >
                  {updateBadgeHint}
                </div>
              )}
            </div>
            {showHelpMenu && (
              <div
                className="absolute top-full right-0 mt-1 bg-surface/95 backdrop-blur border border-border rounded-xl shadow-floating py-1.5 z-[60] min-w-[210px]"
                role="menu"
                aria-label="帮助"
              >
                <MenuItem icon={<FiBell className="w-3.5 h-3.5" />} label="提示记录" shortcut="Ctrl+Shift+H" onClick={handleOpenToastHistory} />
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
  icon?: React.ReactNode;
  label: string;
  shortcut?: string;
  onClick?: () => void;
}) {
  return (
    <button
      className="flex items-center gap-3 w-full px-3.5 py-2 text-xs text-text-secondary hover:bg-surface-hover hover:text-text transition-colors text-left"
      onClick={onClick}
    >
      {icon && <span className="shrink-0">{icon}</span>}
      <span className="flex-1">{label}</span>
      {shortcut && <span className="text-text-tertiary text-2xs font-mono ml-auto">{shortcut}</span>}
    </button>
  );
}
