import { useState, useCallback, useRef, useEffect, useMemo } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FiTerminal, FiAlertCircle } from "react-icons/fi";
import FileTree from "./FileTree";
import Editor from "./Editor";
import ChatPanel from "./ChatPanel";
import StatusBar from "./StatusBar";
import TitleBar from "./TitleBar";

import PluginManager from "./PluginManager";
import Dashboard from "./Dashboard";
import Terminal from "./Terminal";
import SearchPanel from "./SearchPanel";
import { DiffViewer } from "./DiffViewer";
import MemoryPanel from "./MemoryPanel";
import GitPanel from "./GitPanel";
import ProblemsPanel, { type DiagnosticItem } from "./ProblemsPanel";
import SymbolSearch from "./SymbolSearch";
import AgentViewPanel from "./AgentViewPanel";
import { CommandPalette, type PaletteCommand } from "./CommandPalette";
import { useAgent } from "../hooks/useAgent";
import { useTaskbarActivity } from "../hooks/useTaskbarActivity";
import { useStartupProjectRoot } from "../hooks/useStartupProjectRoot";
import { useI18n } from "../i18n";
import type { SessionDetail, AppConfig } from "../types";
import { AUTO_MODEL_SELECT, AUTO_MODEL_SELECT_LABEL, SETTINGS_TAB_STORAGE_KEY } from "../types";
import { clampPref, loadStartupLayoutPrefs, saveLayoutPrefs } from "../services/layoutPrefs";
import { useHotkeys } from "../hooks/useHotkeys";

// 面板最小宽度
const MIN_PANEL_WIDTH = 200;
// 聊天窗口拖动调节时的最小宽度
const MIN_CHAT_PANEL_WIDTH = 460;
const FILE_TREE_DEFAULT_WIDTH = 260;
const CHAT_PANEL_DEFAULT_WIDTH = 520;
// v1.0.283：聊天交互窗口拖拽最大宽度 760px（纯交互/专注模式下分隔条隐藏、面板全宽，不受此上限）
const MAX_CHAT_PANEL_WIDTH = 760;
const TERMINAL_DEFAULT_HEIGHT = 200;

// 右侧面板类型
type RightPanel = "chat" | "sessionHistory" | "pluginManager" | "memory" | "git" | "agents";

export default function Layout() {
  // 布局偏好（localStorage）：文件树显隐/宽度、AI 面板宽度、终端高度。
  // AI 面板折叠状态也持久化，但启动时**不恢复**——初值恒为展开，
  // 无论上次是否隐藏（产品约定：打开 APP 必须看到 AI 面板）。
  const [savedLayout] = useState(loadStartupLayoutPrefs);
  // 面板宽度状态
  const [fileTreeWidth, setFileTreeWidth] = useState(() =>
    clampPref(
      savedLayout.fileTreeWidth,
      MIN_PANEL_WIDTH,
      Number.MAX_SAFE_INTEGER,
      FILE_TREE_DEFAULT_WIDTH
    )
  );
  const [chatPanelWidth, setChatPanelWidth] = useState(() =>
    clampPref(
      savedLayout.chatPanelWidth,
      MIN_CHAT_PANEL_WIDTH,
      MAX_CHAT_PANEL_WIDTH,
      CHAT_PANEL_DEFAULT_WIDTH
    )
  );
  // 面板折叠状态
  const [fileTreeCollapsed, setFileTreeCollapsed] = useState(
    savedLayout.fileTreeCollapsed ?? false
  );
  const [rightPanelCollapsed, setRightPanelCollapsed] = useState(false);
  // 纯交互模式：隐藏左侧文件树和中间编辑器，仅显示右侧交互面板（全宽）
  // 从 localStorage 恢复上次的模式状态
  const [focusMode, setFocusMode] = useState(() => {
    try {
      return localStorage.getItem("sinocode:focusMode") === "true";
    } catch { return false; }
  });
  // 右侧面板类型
  const [rightPanel, setRightPanel] = useState<RightPanel>("chat");
  // 仪表盘可见状态
  const [dashboardVisible, setDashboardVisible] = useState(false);
  // Diff 查看器可见状态（替换编辑器区域，类似仪表盘）
  const [diffViewerVisible, setDiffViewerVisible] = useState(false);
  // 底部面板状态（终端 / 问题）
  const [bottomPanel, setBottomPanel] = useState<"terminal" | "problems" | null>(null);
  // 终端输入草稿：只存在于本组件内存。面板关闭时 Terminal 会卸载，但草稿留在
  // Layout 中，重新打开时原样恢复；不写 localStorage / 不进 layoutPrefs，
  // 因此 App 重启后不会保留（用户明确要求）。
  const [terminalInput, setTerminalInput] = useState("");
  const [terminalHeight, setTerminalHeight] = useState(() =>
    clampPref(savedLayout.terminalHeight, 100, Number.MAX_SAFE_INTEGER, TERMINAL_DEFAULT_HEIGHT)
  );
  // 文件搜索面板状态
  const [showSearchPanel, setShowSearchPanel] = useState(false);
  // 搜索面板初始模式
  const [searchInitialMode, setSearchInitialMode] = useState<"files" | "content" | "replace">("files");
  // 符号搜索（Ctrl+Shift+O）
  const [showSymbolSearch, setShowSymbolSearch] = useState(false);
  // 诊断列表（从 Editor 通过事件接收）
  const [diagnostics, setDiagnostics] = useState<DiagnosticItem[]>([]);
  const [editorCursor, setEditorCursor] = useState<{ line: number; column: number } | null>(null);
  // 命令面板状态
  const [commandPaletteOpen, setCommandPaletteOpen] = useState(false);

  // 布局偏好写回：显隐/宽度一变即持久化（拖动时高频，但内容只有几十字节，
  // localStorage 同步写可接受）。AI 面板折叠状态同样写入，供下次启动判断。
  useEffect(() => {
    saveLayoutPrefs({
      fileTreeCollapsed,
      fileTreeWidth,
      chatPanelWidth,
      rightPanelCollapsed,
      terminalHeight,
    });
  }, [fileTreeCollapsed, fileTreeWidth, chatPanelWidth, rightPanelCollapsed, terminalHeight]);

  // 全局快捷键分发器：把按键命中 action 时派发的 sinocode:* 事件消费掉。
  // 增量层：未接管的动作仍走原硬编码监听（下方 useEffect）。
  // terminal.toggle 单独交给本 hook：它在 capture 阶段允许 Ctrl+ 在输入框内触发，
  // 这样终端 textarea 自动聚焦时同一个键既能打开也能关闭（硬编码监听在输入框
  // 守卫之后，之前关不掉）。handler 优先于内置默认动作，不会双触发。
  useHotkeys({
    withDefaults: false,
    onAction: () => {},
    handlers: {
      "terminal.toggle": () =>
        window.dispatchEvent(new CustomEvent("sinocode:toggle-terminal")),
      // withDefaults:false 下没有 handler 的默认动作会被 useHotkeys 直接跳过；
      // Ctrl+T 折叠思考的硬编码监听已移除，必须在此显式接管，否则出厂默认键位失灵。
      "chat.toggleThinking": () =>
        window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking")),
    },
  });

  // Agent 状态（单一实例，与 ChatPanel 共享，避免双实例状态不同步）
  const agent = useAgent();
  // 大模型运行期间任务栏图标显示扫动动画，结束后清除（与 ChatPanel 共用同一 isRunning）
  useTaskbarActivity(agent.isRunning);
  // 启动期项目根恢复必须挂在常驻的 Layout 上：FileTree 在隐藏/仪表盘/专注模式下
  // 会被卸载，若把恢复逻辑留在它内部，重开 App 就会「聊天记录在、项目根丢了」。
  useStartupProjectRoot();
  const { t } = useI18n();
  const {
    tokenCount,
    cost,
    contextUsage,
    setContextUsage,
    contextCapacity,
    setContextCapacity,
    currentIteration,
    maxIterations,
    modelName: agentModelName,
    toolCallCount,
  } = agent;

  // 配置与连接状态
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [isConnected, setIsConnected] = useState(false);
  const [connectionError, setConnectionError] = useState<string | null>(null);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  // 保存待清理的定时器，防止组件卸载后派发事件
  const jumpTimeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 上下文窗口总容量（Token）缺省值，与后端 TokenBudget::default 的 total_capacity 对齐
  const DEFAULT_CONTEXT_CAPACITY = 300_000;
  // 用会话已有消息的估算 Token 占用来初始化 Ctx 进度：打开软件时尚未发生推理，
  // contextUsage 默认 0% 显得不合理。加载到上次会话后，先用其消息 token 数设定初始占用
  // （会话 messages 文本 / 上下文容量），后续每次推理完成后会被 API 真实 prompt_tokens 覆盖。
  const initContextUsageFromSession = useCallback((session: SessionDetail | null) => {
    const tokenUse = session?.tokenCount ?? 0;
    if (tokenUse <= 0) return;
    const capacity = contextCapacity ?? DEFAULT_CONTEXT_CAPACITY;
    if (capacity <= 0) return;
    setContextCapacity(capacity);
    setContextUsage(Math.min(1, tokenUse / capacity));
  }, [contextCapacity, setContextCapacity, setContextUsage]);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
      if (jumpTimeoutRef.current) {
        clearTimeout(jumpTimeoutRef.current);
        jumpTimeoutRef.current = null;
      }
    };
  }, []);

  // 加载应用配置
  useEffect(() => {
    const loadConfig = async () => {
      try {
        const cfg = await invoke<AppConfig>("get_config");
        if (!isMountedRef.current) return;
        setConfig(cfg);
      } catch (e) {
        console.error("加载配置失败:", e);
      }
    };
    loadConfig();
  }, []);

  // 监听配置热重载事件：后端 ConfigWatcher 检测到配置文件变更后，
  // 会 emit "config-reloaded" 事件。前端收到后重新加载配置，
  // 这会触发健康检查 useEffect（依赖 config?.default_provider）重新执行。
  // R20-BUG-002: 同时监听前端 "config-changed" 事件（Settings 保存后发出），
  // 立即重新检查连接状态，避免右下角持续显示"未连接"。
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let mounted = true;
    (async () => {
      try {
        const fn = await listen("config-reloaded", async () => {
          if (!mounted || !isMountedRef.current) return;
          try {
            const cfg = await invoke<AppConfig>("get_config");
            if (mounted && isMountedRef.current) {
              setConfig(cfg);
            }
          } catch (e) {
            console.error("热重载后重新加载配置失败:", e);
          }
        });
        if (!mounted) {
          fn();
        } else {
          unlisten = fn;
        }
      } catch (e) {
        console.error("监听 config-reloaded 事件失败:", e);
      }
    })();
    // Settings 保存模型配置后触发连接状态刷新
    const handleConfigChanged = () => {
      if (!isMountedRef.current) return;
      (async () => {
        // 先重新加载配置，确保 Layout 的 config 状态与后端同步
        //（如 default_model 变更后状态栏显示正确的模型名）
        try {
          const cfg = await invoke<AppConfig>("get_config");
          if (isMountedRef.current) {
            setConfig(cfg);
          }
        } catch (e) {
          console.error("config-changed 后重新加载配置失败:", e);
        }
        // 再执行健康检查，同步右下角连接状态
        try {
          const result = await invoke<{ connected: boolean; error: string | null }>("health_check", { model: null });
          if (isMountedRef.current) {
            setIsConnected(result.connected);
            setConnectionError(result.error);
          }
        } catch {
          if (isMountedRef.current) {
            setIsConnected(false);
            setConnectionError("健康检查请求失败");
          }
        }
      })();
    };
    window.addEventListener("config-changed", handleConfigChanged);
    return () => {
      mounted = false;
      unlisten?.();
      window.removeEventListener("config-changed", handleConfigChanged);
    };
  }, []);

  // 健康检查（仅在配置加载后检查一次）
  // P5.1: 进一步简化 — 持续健康检查没必要：
  // - 配置变更由 ConfigWatcher 自动重载并通知前端
  // - API 临时故障会通过实际对话失败感知
  // - 启动时检查一次确认配置正确即可
  //
  // 重试策略：指数退避 + 有限次数（覆盖启动期较长的瞬时故障，如 VPN 预热、
  // 远程配置/API key 加载延迟、网络初始化），不引入永久轮询。
  //   尝试 1（立即）→ 失败 → 30s 后尝试 2 → 失败 → 60s 后尝试 3 → 失败 → 120s 后尝试 4 → 停止
  // 兜底恢复路径：切换模型时触发新检查；agent 收到 token/thinking 事件时同步为已连接。
  const MAX_HEALTH_RETRIES = 3;
  useEffect(() => {
    if (!config?.default_provider) return;

    let cancelled = false;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    const checkHealth = async (retryCount: number) => {
      try {
        const result = await invoke<{ connected: boolean; error: string | null; provider: string | null; model: string | null }>("health_check", { model: null });
        if (!cancelled && isMountedRef.current) {
          setIsConnected(result.connected);
          setConnectionError(result.error);
        }
      } catch {
        if (!cancelled && isMountedRef.current) {
          setIsConnected(false);
          setConnectionError("健康检查请求失败");
          // 指数退避：30s → 60s → 120s，达到 MAX_HEALTH_RETRIES 后停止
          if (retryCount < MAX_HEALTH_RETRIES) {
            const delay = 30000 * Math.pow(2, retryCount);
            console.warn(`[HealthCheck] 失败，${Math.round(delay / 1000)}s 后重试 (${retryCount + 1}/${MAX_HEALTH_RETRIES})`);
            retryTimer = setTimeout(() => checkHealth(retryCount + 1), delay);
          } else {
            console.warn(`[HealthCheck] 已达最大重试次数 ${MAX_HEALTH_RETRIES}，停止重试。可切换模型或发送消息触发重新检测。`);
          }
        }
      }
    };
    checkHealth(0);
    return () => {
      cancelled = true;
      if (retryTimer) clearTimeout(retryTimer);
    };
  }, [config?.default_provider]);

  // 修复"未连接"误报：当 agent 收到 token/thinking 事件时，说明对话已成功响应，
  // 即后端与 LLM 连接正常，立即同步状态栏为已连接。
  useEffect(() => {
    if (agent.events.length === 0) return;
    const last = agent.events[agent.events.length - 1];
    if (last.type === "token" || last.type === "thinking") {
      setIsConnected(true);
      setConnectionError(null);
    }
  }, [agent.events]);

  // 当前选中的模型（由 ChatPanel 模型选择器同步，用于左下角状态栏显示）
  const [currentModel, setCurrentModel] = useState("");
  const handleModelChange = useCallback((model: string) => {
    setCurrentModel(model);
    // 如果是"让AI自行选择"，跳过健康检查
    if (model === AUTO_MODEL_SELECT) {
      setIsConnected(true);
      setConnectionError(null);
      return;
    }
    // R20-BUG-002: 切换模型后立即检查该模型的可用性，同步右下角连接状态
    (async () => {
      try {
        const result = await invoke<{ connected: boolean; error: string | null }>("health_check", { model });
        if (isMountedRef.current) {
          setIsConnected(result.connected);
          setConnectionError(result.error);
        }
      } catch {
        if (isMountedRef.current) {
          setIsConnected(false);
          setConnectionError("健康检查请求失败");
        }
      }
    })();
  }, []);
  const displayModelName = currentModel === AUTO_MODEL_SELECT
    ? AUTO_MODEL_SELECT_LABEL
    : (currentModel || agentModelName || config?.default_model || config?.model || "");

  // 监听诊断更新事件（从 Editor 组件发出）
  useEffect(() => {
    const handler = (e: Event) => {
      const diags = (e as CustomEvent).detail as DiagnosticItem[];
      setDiagnostics(diags);
    };
    window.addEventListener("diagnostics-updated", handler);
    return () => window.removeEventListener("diagnostics-updated", handler);
  }, []);

  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ line: number; column: number }>).detail;
      if (detail?.line && detail?.column) {
        setEditorCursor({ line: detail.line, column: detail.column });
      }
    };
    window.addEventListener("editor-cursor-changed", handler);
    return () => window.removeEventListener("editor-cursor-changed", handler);
  }, []);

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
        const newWidth = Math.min(
          MAX_CHAT_PANEL_WIDTH,
          Math.max(MIN_CHAT_PANEL_WIDTH, startWidth.current - delta)
        );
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
        // 已折叠 → 展开并切到该面板
        setRightPanelCollapsed(false);
        setRightPanel(panel);
      } else if (rightPanel === panel) {
        // 点当前面板：chat 面板才折叠（非 focusMode 下）；其他面板回退到 chat（AI 面板优先保留）
        if (panel === "chat") {
          if (!focusMode) setRightPanelCollapsed(true);
        } else {
          setRightPanel("chat");
        }
      } else {
        setRightPanel(panel);
      }
    },
    [rightPanel, rightPanelCollapsed, focusMode]
  );

  // 在 Editor Tab 中打开工具面板（工具浏览器/MCP服务器/任务树/Git/子智能体等）
  // 这些面板从右侧覆盖层迁移到 Editor 中间区域的 Tab 栏中，排在文件 Tab 最前面
  const handleOpenToolTab = useCallback(
    (toolPath: string, toolName: string, toolComponent: string) => {
      // 纯交互模式下先退出，让中间编辑器区域可见
      if (focusMode) {
        setFocusMode(false);
        try { localStorage.setItem("sinocode:focusMode", "false"); } catch { /* ignore */ }
      }
      // 仪表盘 / Diff 查看器会**替换**整个中间区域，若不同时关闭，
      // 工具 Tab 虽然已经打开但用户看不到。菜单/快捷键必须保证「点了就有反应」。
      setDashboardVisible(false);
      setDiffViewerVisible(false);
      window.dispatchEvent(new CustomEvent("open-tool-tab", {
        detail: { path: toolPath, name: toolName, component: toolComponent },
      }));
    },
    [focusMode]
  );

  // 工具入口统一封装：工具栏（设置）、工具菜单、帮助菜单、快捷键、命令面板共用，
  // 避免同一个面板在不同入口用不同的 Tab 名称 / 组件名。
  const openSessionHistory = useCallback(
    () => handleOpenToolTab("__tool__sessionHistory", "会话历史", "SessionHistory"),
    [handleOpenToolTab]
  );
  const openPluginManager = useCallback(
    () => handleOpenToolTab("__tool__pluginManager", "插件管理", "PluginManager"),
    [handleOpenToolTab]
  );
  const openMemoryPanel = useCallback(
    () => handleOpenToolTab("__tool__memoryPanel", "持久化记忆", "MemoryPanel"),
    [handleOpenToolTab]
  );
  const openGitPanel = useCallback(
    () => handleOpenToolTab("__tool__gitPanel", "Git 面板", "GitPanel"),
    [handleOpenToolTab]
  );
  const openAgentView = useCallback(
    () => handleOpenToolTab("__tool__agentView", "子智能体视图", "AgentViewPanel"),
    [handleOpenToolTab]
  );
  const openTaskGraph = useCallback(
    () => handleOpenToolTab("__tool__taskGraph", "任务图", "TaskGraphPanel"),
    [handleOpenToolTab]
  );
  const openSchedule = useCallback(
    () => handleOpenToolTab("__tool__schedule", "定时任务", "SchedulePanel"),
    [handleOpenToolTab]
  );
  const openToastHistory = useCallback(
    () => handleOpenToolTab("__tool__toastHistory", "提示记录", "ToastHistory"),
    [handleOpenToolTab]
  );
  const openSettings = useCallback(
    () => handleOpenToolTab("__tool__settings", "设置", "Settings"),
    [handleOpenToolTab]
  );
  // Diff 查看器不是 Editor Tab，而是接管中间区域；打开前同样要关掉仪表盘
  const toggleDiffViewer = useCallback(() => {
    if (focusMode) {
      setFocusMode(false);
      try { localStorage.setItem("sinocode:focusMode", "false"); } catch { /* ignore */ }
    }
    setDashboardVisible(false);
    setDiffViewerVisible((prev) => !prev);
  }, [focusMode]);

  // 切换纯交互模式：隐藏左侧文件树和中间编辑器，右侧面板全宽显示
  const handleToggleFocusMode = useCallback(() => {
    setFocusMode((prev) => {
      const next = !prev;
      if (next) {
        // 进入纯交互模式：确保右侧面板可见，关闭 dashboard 避免白屏
        setRightPanelCollapsed(false);
        setDashboardVisible(false);
      }
      // 持久化模式状态
      try { localStorage.setItem("sinocode:focusMode", String(next)); } catch { /* ignore */ }
      return next;
    });
  }, []);

  // 消费 useHotkeys 分发器派发的全局事件（Layout 是这些事件的唯一常驻消费方；
  // 必须放在 toggleDiffViewer / handleToggleFocusMode 声明之后）
  useEffect(() => {
    const onOpenPalette = () => setCommandPaletteOpen(true);
    const onToggleFocusMode = () => handleToggleFocusMode();
    const onToggleDashboard = () => setDashboardVisible((prev) => !prev);
    const onToggleDiffViewer = () => toggleDiffViewer();
    const onToggleFileTree = () => setFileTreeCollapsed((prev) => !prev);
    const onToggleTerminal = () =>
      setBottomPanel((prev) => (prev === "terminal" ? null : "terminal"));
    const onSearch = (e: Event) => {
      const mode = (e as CustomEvent<{ mode: string }>).detail?.mode;
      if (mode === "files" || mode === "content" || mode === "replace") {
        setSearchInitialMode(mode);
      }
      setShowSearchPanel(true);
    };
    const onSymbolSearch = () => setShowSymbolSearch(true);
    window.addEventListener("sinocode:open-palette", onOpenPalette);
    window.addEventListener("sinocode:toggle-focus-mode", onToggleFocusMode);
    window.addEventListener("sinocode:toggle-dashboard", onToggleDashboard);
    window.addEventListener("sinocode:toggle-diff-viewer", onToggleDiffViewer);
    window.addEventListener("sinocode:toggle-filetree", onToggleFileTree);
    window.addEventListener("sinocode:toggle-terminal", onToggleTerminal);
    window.addEventListener("sinocode:search", onSearch);
    window.addEventListener("sinocode:symbol-search", onSymbolSearch);
    return () => {
      window.removeEventListener("sinocode:open-palette", onOpenPalette);
      window.removeEventListener("sinocode:toggle-focus-mode", onToggleFocusMode);
      window.removeEventListener("sinocode:toggle-dashboard", onToggleDashboard);
      window.removeEventListener("sinocode:toggle-diff-viewer", onToggleDiffViewer);
      window.removeEventListener("sinocode:toggle-filetree", onToggleFileTree);
      window.removeEventListener("sinocode:toggle-terminal", onToggleTerminal);
      window.removeEventListener("sinocode:search", onSearch);
      window.removeEventListener("sinocode:symbol-search", onSymbolSearch);
    };
  }, [handleToggleFocusMode, toggleDiffViewer]);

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

  // 会话历史嵌入 Editor 工具 Tab 后，选中会话通过全局事件回传加载到 Chat 面板
  useEffect(() => {
    const handler = (e: Event) => {
      handleSelectSession((e as CustomEvent).detail as SessionDetail);
    };
    window.addEventListener("select-session", handler);
    return () => window.removeEventListener("select-session", handler);
  }, [handleSelectSession]);

  // v1.0.367：依赖 config?.is_second_instance——config 为 null 时等待异步加载完成，
  // is_second_instance=true 时跳过整个会话恢复（第二个窗口显示空项目空聊天状态，
  // 用户从 FileTree 历史项目下拉选择后才加载该项目的最新会话）
  useEffect(() => {
    // config 还没从后端拉回来，等下一轮 effect
    if (!config) return;
    // 第二个窗口：不恢复任何项目/会话，显示空状态
    if (config.is_second_instance) return;

    const loadLastSession = async () => {
      try {
        // 优先使用持久化的上次活跃会话 ID（精确记录用户最后操作的会话）
        const lastSessionId = await invoke<string | null>("get_last_session_id");
        if (lastSessionId && isMountedRef.current) {
          try {
            const lastSession = await invoke<SessionDetail>("get_session", {
              id: lastSessionId,
              maxRounds: 10, // 只加载最近10轮，更早的轮次按需加载
            });
            if (isMountedRef.current) {
              initContextUsageFromSession(lastSession);
              setLoadedSession(lastSession);
              return;
            }
          } catch {
            // 持久化的会话可能已被删除，fallback 到列表排序逻辑
          }
        }

        // Fallback：按更新时间降序取最近的有消息的会话
        const sessions = await invoke<
          Array<{ id: string; updatedAt: string; messageCount: number }>
        >("list_sessions");
        if (!isMountedRef.current || sessions.length === 0) return;

        const sorted = sessions
          .filter((s) => s.messageCount > 0)
          .sort((a, b) => b.updatedAt.localeCompare(a.updatedAt));
        if (sorted.length === 0) return;

        const lastSession = await invoke<SessionDetail>("get_session", {
          id: sorted[0].id,
          maxRounds: 10, // 只加载最近10轮，更早的轮次按需加载
        });
        if (!isMountedRef.current) return;
        initContextUsageFromSession(lastSession);
        setLoadedSession(lastSession);
      } catch (e) {
        console.error("启动时加载最近会话失败:", e);
      }
    };
    loadLastSession();
  }, [config?.is_second_instance]);

  // 切换终端
  const handleToggleTerminal = useCallback(() => {
    setBottomPanel((prev) => (prev === "terminal" ? null : "terminal"));
  }, []);

  // 全局快捷键
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      // Ctrl+Shift+P - 命令面板（始终触发，即使焦点在编辑器内）
      if (e.ctrlKey && e.shiftKey && (e.key === "p" || e.key === "P")) {
        e.preventDefault();
        setCommandPaletteOpen(true);
        return;
      }
      // Ctrl+, - 打开设置（始终触发，在 Editor Tab 中打开）
      if (e.ctrlKey && e.key === ",") {
        e.preventDefault();
        openSettings();
        return;
      }
      // Ctrl+Shift+M - 切换纯交互模式（始终触发，即使焦点在输入框内）
      if (e.ctrlKey && e.shiftKey && (e.key === "m" || e.key === "M")) {
        e.preventDefault();
        handleToggleFocusMode();
        return;
      }
      // 新建会话：Ctrl+N（Win/Linux）或 Cmd+N（Mac），始终触发（即使在输入框内）；
      // 由 ChatPanel 监听 sinocode:new-session 事件执行
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && (e.key === "n" || e.key === "N")) {
        e.preventDefault();
        window.dispatchEvent(new CustomEvent("sinocode:new-session"));
        return;
      }

      // ── 工具菜单快捷键 ──
      // 与文件搜索类快捷键不同，这些是「打开某个面板」，在聊天输入框里也应生效
      // （用户常常正在输入时想切到记忆/Git 面板查东西），因此放在输入框判断之前。
      if (e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey) {
        const key = e.key.toLowerCase();
        const toolShortcuts: Record<string, (() => void) | undefined> = {
          e: openSessionHistory,
          x: openPluginManager,
          y: openMemoryPanel,
          g: openGitPanel,
          a: openAgentView,
          t: openTaskGraph,
          k: toggleDiffViewer,
          h: openToastHistory,
          d: () => setDashboardVisible((prev) => !prev),
        };
        const action = toolShortcuts[key];
        if (action) {
          e.preventDefault();
          action();
          return;
        }
      }

      // 以下快捷键在输入框/文本域内不触发，避免与编辑器冲突
      const target = e.target as HTMLElement;
      const isInInput =
        target.tagName === "INPUT" ||
        target.tagName === "TEXTAREA" ||
        target.isContentEditable;
      if (isInInput) return;

      // Ctrl+P - 文件搜索
      if (e.ctrlKey && e.key === "p" && !e.shiftKey) {
        e.preventDefault();
        setSearchInitialMode("files");
        setShowSearchPanel(true);
      }
      // Ctrl+Shift+F - 内容搜索
      if (e.ctrlKey && e.shiftKey && (e.key === "F" || e.key === "f")) {
        e.preventDefault();
        setSearchInitialMode("content");
        setShowSearchPanel(true);
      }
      // Ctrl+Shift+O - 工作区符号搜索（原 Ctrl+T 已让位给「折叠/展开思考内容」，与 TUI 对齐）
      if (e.ctrlKey && e.shiftKey && (e.key === "o" || e.key === "O")) {
        e.preventDefault();
        setShowSymbolSearch(true);
      }
      // Ctrl+H - 在文件中替换
      if (e.ctrlKey && e.key === "h" && !e.shiftKey) {
        e.preventDefault();
        setSearchInitialMode("replace");
        setShowSearchPanel(true);
      }
      // Ctrl+B - 切换文件树
      if (e.ctrlKey && e.key === "b" && !e.shiftKey) {
        e.preventDefault();
        setFileTreeCollapsed((prev) => !prev);
      }
      // Ctrl+` - 切换终端：已交给 useHotkeys 的 terminal.toggle handler 处理，
      // 此处不再重复，避免同一次按键触发两次开关。
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
    // v1.0.462 修复：补上 handleOpenToolTab 依赖。它随 focusMode 变化身份，缺失时
    // 监听器捕获首帧闭包（focusMode 恒 false）——纯交互模式下 Ctrl+, 打开设置页
    // 发生在被隐藏的编辑器区，用户看不到任何反应，快捷键形同虚设。
    // 工具快捷键同理：open* 均依赖 handleOpenToolTab，必须一并列入依赖。
  }, [
    handleToggleFocusMode,
    openSettings,
    openSessionHistory,
    openPluginManager,
    openMemoryPanel,
    openGitPanel,
    openAgentView,
    openTaskGraph,
    toggleDiffViewer,
    openToastHistory,
  ]);

  // 打开文件（通过事件分发到 Editor 组件）
  const handleOpenFile = useCallback((path: string) => {
    window.dispatchEvent(new CustomEvent("open-file", { detail: path }));
  }, []);

  // 跳转到文件:行:列（从 ProblemsPanel 点击诊断条目）
  const handleJumpTo = useCallback((filePath: string, line: number, _column: number) => {
    window.dispatchEvent(new CustomEvent("open-file", { detail: filePath }));
    if (jumpTimeoutRef.current) clearTimeout(jumpTimeoutRef.current);
    jumpTimeoutRef.current = setTimeout(() => {
      jumpTimeoutRef.current = null;
      window.dispatchEvent(new CustomEvent("goto-line", { detail: { path: filePath, line } }));
    }, 200);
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

  // R16-DEEP-031: 监听全局"打开设置"事件，供 toast 操作按钮等触发
  useEffect(() => {
    const handler = () => openSettings();
    window.addEventListener("sinocode:open-settings", handler);
    return () => window.removeEventListener("sinocode:open-settings", handler);
  }, [openSettings]);

  // 斜杠命令的面板动作：面板的开合状态只在这里有（设置页是编辑器里的标签、命令面板
  // 是 Layout 的 state），所以后端发过来的「开哪个面板/哪个标签」由这里接手。
  // 设置页是 lazy 挂载的，DOM 事件可能早于它出现，所以待切标签同时写进 sessionStorage
  // 供它挂载时消费；已经开着时走事件当场切。
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let mounted = true;
    (async () => {
      try {
        unlisten = await listen<{ action: string; value?: string }>("slash-ui", (e) => {
          if (!mounted || !isMountedRef.current) return;
          const { action, value } = e.payload;
          if (action === "open-settings-tab") {
            if (value) {
              try {
                sessionStorage.setItem(SETTINGS_TAB_STORAGE_KEY, value);
              } catch {
                // sessionStorage 不可用时仍然打开设置页，只是停在默认标签
              }
              window.dispatchEvent(new CustomEvent("sinocode:settings-tab", { detail: value }));
            }
            openSettings();
          } else if (action === "open-command-palette") {
            setCommandPaletteOpen(true);
          } else if (action === "config-changed") {
            // 后端已把新值写进 config.toml，但前端的 config 状态和连接灯还停在旧值上；
            // 走 Settings 保存后同一条事件，让所有监听方重新读配置。
            window.dispatchEvent(new CustomEvent("config-changed"));
          } else if (action === "open-panel") {
            // /plugins 这类命令只说「开哪个面板」，怎么开仍归工具入口那套（Tab 名与
            // 组件名只有一份定义），后端不另起一套开面板的方式。
            if (value === "plugins") openPluginManager();
            else if (value === "task-graph") openTaskGraph();
            else if (value === "schedule") openSchedule();
          }
        });
      } catch {
        // 监听失败静默（非关键路径）
      }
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
  }, [openSettings, openPluginManager, openTaskGraph, openSchedule]);

  // 命令面板命令列表
  const paletteCommands: PaletteCommand[] = useMemo(
    () => [
      // 文件
      {
        id: "open-file",
        label: t("cmd.palette.open_file"),
        shortcut: "Ctrl+P",
        group: t("cmd.palette.group.file"),
        action: () => { setSearchInitialMode("files"); setShowSearchPanel(true); },
      },
      {
        id: "search-content",
        label: t("cmd.palette.search_content"),
        shortcut: "Ctrl+Shift+F",
        group: t("cmd.palette.group.file"),
        action: () => { setSearchInitialMode("content"); setShowSearchPanel(true); },
      },
      {
        id: "symbol-search",
        label: "转到符号...",
        shortcut: "Ctrl+Shift+O",
        group: t("cmd.palette.group.file"),
        action: () => setShowSymbolSearch(true),
      },
      {
        id: "replace-in-files",
        label: "在文件中替换...",
        shortcut: "Ctrl+H",
        group: t("cmd.palette.group.file"),
        action: () => { setSearchInitialMode("replace"); setShowSearchPanel(true); },
      },
      // 视图
      {
        id: "toggle-file-tree",
        label: t("cmd.palette.toggle_file_tree"),
        shortcut: "Ctrl+B",
        group: t("cmd.palette.group.view"),
        action: () => setFileTreeCollapsed((prev) => !prev),
      },
      {
        id: "toggle-terminal",
        label: t("cmd.palette.toggle_terminal"),
        shortcut: "Ctrl+`",
        group: t("cmd.palette.group.view"),
        action: () => setBottomPanel((prev) => (prev === "terminal" ? null : "terminal")),
      },
      {
        id: "toggle-problems",
        label: "切换问题面板",
        group: t("cmd.palette.group.view"),
        action: () => setBottomPanel((prev) => (prev === "problems" ? null : "problems")),
      },
      {
        id: "toggle-chat",
        label: t("cmd.palette.toggle_chat"),
        group: t("cmd.palette.group.view"),
        action: () => handleToggleRightPanel("chat"),
      },
      {
        id: "toggle-focus-mode",
        label: t("cmd.palette.toggle_focus_mode"),
        shortcut: "Ctrl+Shift+M",
        group: t("cmd.palette.group.view"),
        action: () => handleToggleFocusMode(),
      },
      {
        id: "toggle-git-panel",
        label: t("cmd.palette.toggle_git_panel"),
        shortcut: "Ctrl+Shift+G",
        group: t("cmd.palette.group.view"),
        action: openGitPanel,
      },
      {
        id: "toggle-dashboard",
        label: t("cmd.palette.toggle_dashboard"),
        shortcut: "Ctrl+Shift+D",
        group: t("cmd.palette.group.view"),
        action: () => setDashboardVisible((prev) => !prev),
      },
      {
        id: "toggle-diff-viewer",
        label: t("cmd.palette.toggle_diff_viewer"),
        shortcut: "Ctrl+Shift+K",
        group: t("cmd.palette.group.view"),
        action: toggleDiffViewer,
      },
      // 会话
      {
        id: "session-history",
        label: t("cmd.palette.toggle_session_history"),
        shortcut: "Ctrl+Shift+E",
        group: t("cmd.palette.group.session"),
        action: openSessionHistory,
      },
      // 工具
      {
        id: "plugin-manager",
        label: t("cmd.palette.toggle_plugin_manager"),
        shortcut: "Ctrl+Shift+X",
        group: t("cmd.palette.group.tool"),
        action: openPluginManager,
      },
      {
        id: "memory-panel",
        label: t("cmd.palette.toggle_memory_panel"),
        shortcut: "Ctrl+Shift+Y",
        group: t("cmd.palette.group.tool"),
        action: openMemoryPanel,
      },
      {
        id: "agent-view",
        label: "打开子智能体视图",
        shortcut: "Ctrl+Shift+A",
        group: t("cmd.palette.group.tool"),
        action: openAgentView,
      },
      {
        id: "task-graph",
        label: "打开任务图面板",
        shortcut: "Ctrl+Shift+T",
        group: t("cmd.palette.group.tool"),
        action: openTaskGraph,
      },
      {
        id: "schedule",
        label: "打开定时任务面板",
        group: t("cmd.palette.group.tool"),
        action: openSchedule,
      },
      {
        id: "toast-history",
        label: t("cmd.palette.toast_history"),
        shortcut: "Ctrl+Shift+H",
        group: t("cmd.palette.group.tool"),
        action: openToastHistory,
      },
      {
        id: "open-settings",
        label: t("cmd.palette.open_settings"),
        shortcut: "Ctrl+,",
        group: t("cmd.palette.group.tool"),
        action: openSettings,
      },
    ],
    [
      t,
      handleToggleFocusMode,
      handleToggleRightPanel,
      openGitPanel,
      toggleDiffViewer,
      openSessionHistory,
      openPluginManager,
      openMemoryPanel,
      openAgentView,
      openTaskGraph,
      openSchedule,
      openToastHistory,
      openSettings,
    ]
  );

  // 关闭非 chat 面板时：回退到 AI 面板（chat），保持右侧可见
  const closeOverlayPanel = useCallback(() => {
    setRightPanel("chat");
  }, []);

  // 渲染右侧面板内容：ChatPanel 始终挂载（底层），其他面板作为覆盖层
  // —— 保证切换面板 / 关闭面板时 AI 面板状态不丢失
  const renderRightPanel = () => {
    const isOverlay = rightPanel !== "chat";
    return (
      <div className="relative flex-1 min-h-0">
        {/* 底层：AI 聊天面板，始终挂载（非 chat 时用 CSS 隐藏，不卸载） */}
        <div className={`absolute inset-0 ${isOverlay ? "invisible pointer-events-none" : ""}`}>
          <ChatPanel
            loadedSession={loadedSession}
            onSessionLoaded={handleSessionLoaded}
            agent={agent}
            onModelChange={handleModelChange}
            reasoningPreviewLen={config?.reasoning_preview_len}
            collapseCompletedProcessEnabled={config?.collapse_completed_process ?? false}
          />
        </div>
        {/* 覆盖层：其他右侧面板（Git / 会话历史 / 插件 / 记忆 / 任务树 / 子智能体） */}
        {isOverlay && (
          <div className="absolute inset-0 bg-surface-secondary">
            {rightPanel === "pluginManager" && (
              <PluginManager onClose={closeOverlayPanel} />
            )}
            {rightPanel === "memory" && (
              <MemoryPanel onClose={closeOverlayPanel} />
            )}
            {rightPanel === "git" && (
              <GitPanel onClose={closeOverlayPanel} />
            )}
            {rightPanel === "agents" && (
              <AgentViewPanel onClose={closeOverlayPanel} />
            )}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="flex flex-col h-screen bg-surface text-text">
      {/* 标题栏 */}
      <TitleBar
        onToggleFileTree={() => !dashboardVisible && !focusMode && setFileTreeCollapsed(!fileTreeCollapsed)}
        onToggleChatPanel={() => {
          if (focusMode) { setFocusMode(false); try { localStorage.setItem("sinocode:focusMode", "false"); } catch { /* ignore */ } }
          if (!dashboardVisible) handleToggleRightPanel("chat");
        }}
        // 工具面板统一在 Editor Tab 中打开（排在文件 Tab 最前面）
        onOpenSessionHistory={openSessionHistory}
        onOpenPluginManager={openPluginManager}
        onOpenMemoryPanel={openMemoryPanel}
        onOpenGitPanel={openGitPanel}
        onOpenAgentView={openAgentView}
        onOpenTaskGraph={openTaskGraph}
        onOpenSchedule={openSchedule}
        onOpenToastHistory={openToastHistory}
        onToggleDiffViewer={toggleDiffViewer}
        onToggleDashboard={() => setDashboardVisible(!dashboardVisible)}
        onToggleFocusMode={handleToggleFocusMode}
        onOpenSettings={openSettings}
        fileTreeCollapsed={fileTreeCollapsed || focusMode}
        chatPanelCollapsed={rightPanelCollapsed}
        diffViewerActive={diffViewerVisible}
        focusMode={focusMode}
        projectRoot={config?.project_root || ""}
      />

      {/* 主体区域 */}
      <div className="flex flex-1 overflow-hidden">
        {/* 左侧文件树（仪表盘模式和纯交互模式下隐藏） */}
        {!dashboardVisible && !focusMode && !fileTreeCollapsed && (
          <>
            <div
              style={{ width: fileTreeWidth }}
              className="flex-shrink-0 bg-surface-secondary/80 overflow-auto transition-all duration-200"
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

        {/* 中间区域：编辑器 / 仪表盘 / DiffViewer 三者**同时挂载**，用 CSS 切换显隐。
            Editor 绝不能条件卸载：open-tool-tab / open-file / agent diff 等 window
            事件监听都长在它内部，卸载期间派发的事件会静默丢失——曾导致「打开 Diff
            查看器后再点会话历史，只关掉了 Diff、目标面板没打开」。
            隐藏用 absolute + invisible（而非 display:none），保持布局尺寸，
            Monaco automaticLayout 不会把编辑器量成 0×0。
            focusMode 时整个中间区域同样只用 CSS 隐藏。 */}
        <div className={`flex-1 flex flex-col overflow-hidden bg-surface-middle ${focusMode ? "hidden" : ""}`}>
            <div className="flex-1 overflow-hidden relative">
              <div className={`absolute inset-0 ${dashboardVisible || diffViewerVisible ? "invisible pointer-events-none" : ""}`}>
                <Editor activeSessionId={loadedSession?.id} />
              </div>
              {dashboardVisible && (
                // z-[55]：高于 ToastContainer 的 `fixed z-50`（TODO 进度条的
                // z-[80] 被困在该容器堆叠上下文内，根层级只有 50），低于标题栏
                // 下拉菜单 z-[60]——仪表盘盖住 TODO 条，但帮助菜单仍可点开
                // 「返回编辑器」。祖先链（relative/flex 均 z-auto）不产生堆叠
                // 上下文，此 z 直接参与根层级比较。
                <div className="absolute inset-0 z-[55] bg-surface-middle">
                  <Dashboard onClose={() => setDashboardVisible(false)} />
                </div>
              )}
              {diffViewerVisible && (
                <div className="absolute inset-0 bg-surface-middle">
                  <DiffViewer />
                </div>
              )}
            </div>

            {/* 底部面板（终端 / 问题） */}
            {bottomPanel !== null && !dashboardVisible && !diffViewerVisible && (
              <>
                {/* 拖拽分隔条 */}
                <div
                  className="h-1.5 cursor-row-resize bg-transparent hover:bg-accent/30 transition-colors flex-shrink-0"
                  onMouseDown={(e) => handleMouseDown("terminal", e)}
                />
                <div
                  style={{ height: terminalHeight }}
                  className="flex-shrink-0 overflow-hidden flex flex-col transition-all duration-200"
                >
                  {/* 标签切换 */}
                  <div className="flex items-center border-b border-divider bg-surface-secondary/80 flex-shrink-0">
                    <button
                      onClick={() => setBottomPanel("terminal")}
                      className={`flex items-center gap-1 px-3 py-1 text-xs transition-colors ${
                        bottomPanel === "terminal"
                          ? "bg-surface text-accent border-b-2 border-b-accent"
                          : "text-text-secondary hover:bg-surface-hover"
                      }`}
                    >
                      <FiTerminal className="w-3 h-3" />
                      终端
                    </button>
                    <button
                      onClick={() => setBottomPanel("problems")}
                      className={`flex items-center gap-1 px-3 py-1 text-xs transition-colors ${
                        bottomPanel === "problems"
                          ? "bg-surface text-accent border-b-2 border-b-accent"
                          : "text-text-secondary hover:bg-surface-hover"
                      }`}
                    >
                      <FiAlertCircle className="w-3 h-3" />
                      问题
                      {diagnostics.length > 0 && (
                        <span className="ml-1 px-1 py-0.5 text-2xs bg-error/20 text-error rounded">
                          {diagnostics.length}
                        </span>
                      )}
                    </button>
                  </div>
                  {/* 面板内容 */}
                  <div className="flex-1 overflow-hidden">
                    {bottomPanel === "terminal" ? (
                      <Terminal
                        onClose={() => setBottomPanel(null)}
                        input={terminalInput}
                        onInputChange={setTerminalInput}
                      />
                    ) : (
                      <ProblemsPanel
                        diagnostics={diagnostics}
                        onJumpTo={handleJumpTo}
                        onClose={() => setBottomPanel(null)}
                      />
                    )}
                  </div>
                </div>
              </>
            )}
          </div>

        {/* 右侧面板：折叠 / 仪表盘模式都不卸载 ChatPanel，仅用 CSS 隐藏。
            此前折叠走条件渲染（整棵卸载），重挂载只能靠 OPEN_SESSIONS_KEY
            恢复真实 id 的标签，默认标签 "default" 的对话不在持久化名单里，
            表现为「隐藏 AI 面板再展开后内容消失」。与中间区域 Editor 同一
            策略：常驻挂载，CSS 切换显隐。 */}
        {/* 拖拽分隔条（纯交互 / 仪表盘 / 折叠模式下隐藏） */}
        {!focusMode && !dashboardVisible && !rightPanelCollapsed && (
          <div
            className="w-1.5 cursor-col-resize bg-transparent hover:bg-accent/30 transition-colors flex-shrink-0"
            onMouseDown={(e) => handleMouseDown("chatPanel", e)}
          />
        )}
        <div
          style={focusMode ? undefined : { width: chatPanelWidth }}
          className={`${
            dashboardVisible || rightPanelCollapsed ? 'hidden' : ''
          } ${
            focusMode
              ? "flex-1 overflow-hidden flex flex-col"
              : "flex-shrink-0 bg-surface-secondary/80 overflow-hidden flex flex-col transition-all duration-200"
          }`}
        >
          {renderRightPanel()}
        </div>
      </div>

      {/* 底部状态栏 */}
      <StatusBar
        isConnected={isConnected}
        connectionError={connectionError}
        tokenCount={tokenCount}
        modelName={displayModelName}
        cost={cost}
        contextUsage={contextUsage}
        contextWindow={contextCapacity ?? config?.context_window ?? 200000}
        currentIteration={currentIteration}
        maxIterations={maxIterations}
        toolCallCount={toolCallCount}
        terminalOpen={bottomPanel === "terminal"}
        onToggleTerminal={handleToggleTerminal}
        planMode={config?.plan_mode ?? false}
        editorCursor={editorCursor}
      />

      {/* 文件搜索面板 */}
      <SearchPanel
        isOpen={showSearchPanel}
        initialMode={searchInitialMode}
        onClose={() => setShowSearchPanel(false)}
        onOpenFile={handleOpenFile}
        projectRoot={config?.project_root || ""}
      />

      {/* 工作区符号搜索 (Ctrl+Shift+O) */}
      <SymbolSearch
        isOpen={showSymbolSearch}
        onClose={() => setShowSymbolSearch(false)}
        onOpenFile={(path, line) => {
          handleOpenFile(path);
          setTimeout(() => window.dispatchEvent(new CustomEvent("goto-line", { detail: { path, line } })), 200);
        }}
        workingDir={config?.project_root || ""}
      />

      {/* 命令面板 */}
      <CommandPalette
        open={commandPaletteOpen}
        onClose={() => setCommandPaletteOpen(false)}
        commands={paletteCommands}
      />
    </div>
  );
}
