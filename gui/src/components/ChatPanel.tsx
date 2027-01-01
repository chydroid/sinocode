import { useState, useRef, useEffect, useCallback, useMemo } from "react";
import { Virtuoso } from "react-virtuoso";
import {
  FiSend,
  FiCpu,
  FiChevronDown,
  FiChevronUp,
  FiMessageSquare,
  FiX,
  FiPlus,
  FiImage,
  FiSquare,
  FiCheck,
  FiPlay,
  FiAtSign,
  FiLayers,
  FiTrash2,
  FiLoader,
  FiMic,
  FiZap,
  FiClock,
  FiDownload,
  FiServer,
  FiMenu,
  FiFolder,
  FiArchive,
} from "react-icons/fi";
import { type AgentApi, type AgentStreamEvent } from "../hooks/useAgent";
import SubagentActivityBar from "./SubagentActivityBar";
import { toast } from "./Toast";
import type { SessionDetail, SessionMetadata, SymbolInfo, RefCandidate } from "../types";
import { AUTO_MODEL_SELECT, AUTO_MODEL_SELECT_LABEL } from "../types";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { accessibleClick } from "../utils/a11y";
import {
  type ChatDisplayItem,
  getItemId,
  getMessageAnchorId,
  computeFileEditWarnings,
  displayItemsFromMessages,
  rebuildDisplayItemsFromEvents,
  backfillOriginalTimestamps,
  appendEvents,
  flushStreamingToItem,
  finalizeFinishedTurn,
  type StreamingAssistant,
  markStaleRunningTools,
  collapseCompletedProcesses,
  stampStableIds,
  mergePendingQuestions,
  clearCompactionProgress,
} from "../utils/chatTransformers";
import {
  generateMockReasoningEvents,
  MOCK_INJECTION_INTERVAL_MS,
} from "../utils/mockStreamingReasoning";
import { detectAtReference, getTypeCandidates } from "../utils/refAutocomplete";
import { decideFollowOnScroll } from "../utils/chatScrollFollow";
import {
  sessionToMarkdown,
  sessionToHtml,
  downloadSession,
} from "../utils/sessionExport";
import { useI18n, type TranslationKey } from "../i18n";
import { MessageItem } from "./chat/message-item";
import { ThinkingTip } from "./chat/thinking-tip";
import { SummaryChangesCard, type SessionChangesDto } from "./chat/cards";
import { formatHistoryTime } from "./chat/time";
import { isFileEditingTool } from "../utils/toolRegistry";
import { DEFAULT_REASONING_PREVIEW_LEN } from "./chat/markdown";
import { setChatAreaTop } from "../utils/chatAnchor";
import {
  readInputDrafts,
  saveInputDraft,
  flushInputDrafts,
} from "../utils/inputDrafts";
import { resolveWindowSessionTitle } from "../utils/windowTitle";
import { deriveSessionTitle } from "../utils/sessionTitle";
import { isLocalCommand } from "../utils/dshCommand";
import { snapshotFromGoalEvent } from "../utils/goalSnapshot";
import { getCurrentWindow } from "@tauri-apps/api/window";

// 供既有测试与外部使用方从 ChatPanel 导入。
export { ReasoningBlocks } from "./chat/markdown";

// 手势有效期：触控板惯性减速期间不再产生输入事件，但 scrollTop 仍会继续变化
// （「暂停/恢复跟随」的判定见 utils/chatScrollFollow.ts）
const USER_SCROLL_GESTURE_MS = 1200;

// 斜杠命令补全的分类徽标。分类串由后端 `slash_commands_list` 给出：core 枚举列表
// 用 prompt/workflow/mode/utility，命令目录的 GUI 追加项用 session/model/context/
// workspace/config/info。表里没有的值统一按 utility 渲染，新增分类只需各加一行。
const SLASH_CATEGORY_LABEL: Record<string, TranslationKey> = {
  prompt: "slash.category.prompt",
  workflow: "slash.category.workflow",
  mode: "slash.category.mode",
  utility: "slash.category.utility",
  custom: "slash.category.custom",
  session: "slash.category.session",
  model: "slash.category.model",
  context: "slash.category.context",
  workspace: "slash.category.workspace",
  config: "slash.category.config",
  info: "slash.category.info",
};

// 只有需要强调的分类有独立配色，其余（含选中态以外的 utility）走中性底色。
const SLASH_CATEGORY_TONE: Record<string, string> = {
  prompt: "bg-info/20 text-info",
  workflow: "bg-success/20 text-success",
  mode: "bg-warning/20 text-warning",
};

interface ChatPanelProps {
  loadedSession?: SessionDetail | null;
  onSessionLoaded?: () => void;
  agent: AgentApi;
  /** 模型选择变化时通知父组件（用于同步左下角状态栏显示） */
  onModelChange?: (model: string) => void;
  /** 思考过程折叠预览字符数（0 表示不折叠，最大 1000） */
  reasoningPreviewLen?: number;
  /** 任务完成后是否自动折叠本轮执行过程（仅保留任务完成总结），默认关闭 */
  collapseCompletedProcessEnabled?: boolean;
}

/// 粘贴的图像（Base64 编码）
type PastedImage = {
  /// 唯一标识，用于 React key 稳定化
  id: string;
  /// MIME 类型，如 "image/png"
  media_type: string;
  /// Base64 编码数据（不含 data: 前缀）
  data: string;
  /// 用于预览的 data URL
  preview_url: string;
};


/// 回放状态：用于历史会话事件回放
type ReplayState = {
  sessionId: string;
  current: number;
  total: number;
  speed: 1 | 2 | 4;
};

/// 不同回放速度对应的延迟（毫秒）
const REPLAY_SPEED_MS: Record<1 | 2 | 4, number> = {
  1: 500,
  2: 200,
  4: 80,
};

/// 输入框自动展开的内容行数阈值：> 4 行自动展开，< 4 行自动收起，
/// == 4 行保持当前状态不变（避免在阈值边界反复抖动）。
export const INPUT_AUTO_EXPAND_LINE_THRESHOLD = 4;

interface ChatSession {
  id: string;
  title: string;
  displayItems: ChatDisplayItem[];
  streamingAssistant: StreamingAssistant | null;
  isLoading: boolean;
}

/// 会话的 Ctx（上下文占用）：后端最后一次 inference_complete 的权威值
type SessionContextUsage = { ratio: number; capacity: number | null };

/// 从事件流取该会话最后一个 inference_complete 的上下文占用。
/// Ctx 是会话级状态：切回旧会话必须恢复它自己最后一次推理的真实占用，
/// 而不是沿用/清零别的会话的值。
export function lastContextUsageFromEvents(
  events: readonly AgentStreamEvent[] | undefined
): SessionContextUsage | null {
  if (!events) return null;
  for (let i = events.length - 1; i >= 0; i--) {
    const e = events[i];
    if (e.type === "inference_complete" && typeof e.context_usage_ratio === "number") {
      return {
        ratio: e.context_usage_ratio,
        capacity: typeof e.context_capacity === "number" ? e.context_capacity : null,
      };
    }
  }
  return null;
}


export default function ChatPanel({ loadedSession, onSessionLoaded, agent, onModelChange, reasoningPreviewLen, collapseCompletedProcessEnabled = false }: ChatPanelProps) {
  // 思考过程折叠预览字符数：优先使用配置值，否则使用默认值
  const effectiveReasoningPreviewLen = reasoningPreviewLen ?? DEFAULT_REASONING_PREVIEW_LEN;
  const { t } = useI18n();
  const [sessions, setSessions] = useState<ChatSession[]>([
    {
      id: "default",
      title: t("chat.new_session"),
      displayItems: [],
      streamingAssistant: null,
      isLoading: false,
    },
  ]);
  const [activeSessionId, setActiveSessionId] = useState("default");
  // 最新值镜像：异步回调（如归档循环）在 await 之后读当前 sessions/活动标签，
  // 避免用点击时的陈旧闭包快照回滚并发更新、或误判活动标签。
  const sessionsRef = useRef(sessions);
  sessionsRef.current = sessions;
  const activeSessionIdRef = useRef(activeSessionId);
  activeSessionIdRef.current = activeSessionId;
  const [input, setInput] = useState("");
  // 发送键模式：enter = Enter 发送、Shift+Enter 换行（默认）；ctrl_enter = Ctrl/Cmd+Enter 发送、Enter 换行。
  // 从 localStorage 读取（由设置页保存时写入），支持热切换（sinocode:config-changed 事件）。
  const [sendEnterMode, setSendEnterMode] = useState<"enter" | "ctrl_enter">(() => {
    try {
      const v = localStorage.getItem("sinocode:send_enter_mode");
      return v === "ctrl_enter" ? "ctrl_enter" : "enter";
    } catch {
      return "enter";
    }
  });
  useEffect(() => {
    const sync = () => {
      try {
        const v = localStorage.getItem("sinocode:send_enter_mode");
        setSendEnterMode(v === "ctrl_enter" ? "ctrl_enter" : "enter");
      } catch {
        /* ignore */
      }
    };
    window.addEventListener("sinocode:config-changed", sync);
    return () => window.removeEventListener("sinocode:config-changed", sync);
  }, []);
  // R4.3g: 输入草稿，切换会话时保存/恢复未发送的输入，避免误清空
  // R16-DEEP-032: 持久化到 localStorage，切换面板（组件卸载）时也不丢失
  // v1.0.609: 改为**实时+退出前 flush**落盘（见 utils/inputDrafts.ts）。
  // 旧实现只在卸载时写盘，「敲完还没发就关闭/更新重启」的草稿从未落盘，
  // 重启后必然丢（用户反馈的问题 1）。
  const inputDraftsRef = useRef<Map<string, string>>(new Map());
  const prevActiveSessionIdRef = useRef<string>(activeSessionId);
  // R16-DEEP-033: 历史输入记录，输入框为空时按上下箭头浏览
  const INPUT_HISTORY_KEY = "sinocode:input-history";
  const MAX_INPUT_HISTORY = 50;
  const [inputHistory, setInputHistory] = useState<string[]>(() => {
    try {
      const saved = localStorage.getItem(INPUT_HISTORY_KEY);
      return saved ? JSON.parse(saved) : [];
    } catch {
      return [];
    }
  });
  const historyNavIndexRef = useRef(-1); // -1 表示不在历史浏览模式
  const [slashSuggestions, setSlashSuggestions] = useState<{ name: string; desc: string; category: string }[]>([]);

  // 持久化当前打开的会话标签页 ID 列表（排除默认空标签），用于下次启动时恢复
  const OPEN_SESSIONS_KEY = "sinocode:openSessions";
  // 启动恢复完成前禁止持久化：挂载时 sessions 只有空白默认标签，
  // 若此时写入会把上次保存的打开列表清空，后面的恢复 effect 读到空数组，
  // 表现为「重启后标签页全部丢失」。
  const openSessionsRestoredRef = useRef(false);
  useEffect(() => {
    if (!openSessionsRestoredRef.current) return;
    const openIds = sessions
      .filter((s) => s.id !== "default")
      .map((s) => s.id);
    try {
      localStorage.setItem(OPEN_SESSIONS_KEY, JSON.stringify(openIds));
    } catch { /* ignore */ }
  }, [sessions]);
  const [slashOpen, setSlashOpen] = useState(false);
  const [slashIndex, setSlashIndex] = useState(0);
  // @ 引用补全状态
  const [refOpen, setRefOpen] = useState(false);
  const [refIndex, setRefIndex] = useState(0);
  const [refCandidates, setRefCandidates] = useState<RefCandidate[]>([]);
  // 当前候选类别：技能列表条目多、描述长，菜单用 650px 高；其余保持 192px
  const [refKind, setRefKind] = useState<"type" | "file" | "symbol" | "skill" | "problems" | "selection" | "open-files" | null>(null);
  const projectFilesRef = useRef<RefCandidate[] | null>(null);
  const [selectedModel, setSelectedModel] = useState("");
  const [availableModels, setAvailableModels] = useState<string[]>([]);
  // 提供商到模型列表的映射（用于分组显示）
  const [providerModelsMap, setProviderModelsMap] = useState<Map<string, string[]>>(new Map());
  // 底部模型选择下拉框
  const [modelDropdownOpen, setModelDropdownOpen] = useState(false);
  // v1.0.647：思考强度五档；v1.0.650 增 xhigh（超高，模型最高推理档），模型弹出窗口最下行固定显示
  const [thinkingStrength, setThinkingStrength] = useState<"off" | "auto" | "low" | "medium" | "high" | "xhigh">("auto");
  // 输入框展开状态（false=默认约5行，true=展开至约12行/400px）
  const [inputExpanded, setInputExpanded] = useState(false);
  const [expandedTools, setExpandedTools] = useState<Set<string>>(new Set());
  // v1.0.343：process_collapse 容器展开状态（按容器 key 索引）。
  // 旧实现在 MessageItem 的 switch case 内调用 useState（hooks 违规 + 虚拟化卸载
  // 重挂时状态丢失 + 渲染树深度随滚动变化），导致滚动时圆点与内容错位（Bug D）。
  // 状态提升到 ChatPanel 层，key 用 process_collapse 的 getItemId（内容派生、跨渲染稳定）。
  const [expandedProcessIds, setExpandedProcessIds] = useState<Set<string>>(new Set());
  const toggleProcessExpand = useCallback((id: string) => {
    setExpandedProcessIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);
  // 切换会话时清空展开状态（新会话的 process_collapse 从折叠态开始）
  useEffect(() => {
    setExpandedProcessIds(new Set());
  }, [activeSessionId]);

  // 全局折叠思考内容（Ctrl+T 或 /thoughts，与 TUI 同源）。只影响展示：
  // 模型照常推理、思考仍随消息持久化；开启后已完成的思考只留一行占位，流式中的
  // 思考标题/正文不画（「思考中」状态行保留）。跨会话切换保留，与 TUI 的
  // app.hide_thinking 一致。
  const [hideThinking, setHideThinking] = useState(false);
  // 全局折叠时被鼠标单独展开的思考条目（按 renderItems 里的消息下标索引，对应
  // TUI 的 expanded_thinking: HashSet<usize>）。全局切换（Ctrl+T / /thoughts）、
  // 换会话、清屏、回滚都会清空；虚拟化卸载重挂由 ChatPanel 层状态兜住。
  const [expandedReasoningIds, setExpandedReasoningIds] = useState<Set<number>>(new Set());
  const toggleThinking = useCallback(() => {
    // 清空单条展开集合放在状态更新函数之外：全局展开后单条展开状态无意义（都看得见），
    // 全局折叠时从「全部收起」重新开始，避免上一轮的展开集合让新折叠看起来没生效；
    // 放外面可保证 StrictMode 下纯 updater 不被重复执行带来副作用。
    setExpandedReasoningIds(new Set());
    setHideThinking((prev) => !prev);
  }, []);
  const toggleReasoningExpand = useCallback((index: number) => {
    setExpandedReasoningIds((prev) => {
      const next = new Set(prev);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  }, []);
  // 切会话 / 换会话加载：单条展开还原为「全部收起」（TUI 同口径）
  useEffect(() => {
    setExpandedReasoningIds(new Set());
  }, [activeSessionId, loadedSession]);
  // 文件编辑工具调用的 Accept/Reject 状态（按 call_id 索引）
  const [toolCallDecisions, setToolCallDecisions] = useState<Map<string, "accepted" | "rejected">>(new Map());
  // 历史会话事件回放状态
  const [replay, setReplay] = useState<ReplayState | null>(null);
  // Virtuoso 重挂载纪元：回放开始时 displayItems 被清空、稳定 _id 重新编号，
  // 必须整体重挂载 Virtuoso，避免旧的条目测量缓存导致渲染窗口错乱
  const [virtuosoEpoch, setVirtuosoEpoch] = useState(0);
  // 每个会话存储的原始事件流（用于回放）
  const sessionEventsRef = useRef<Map<string, AgentStreamEvent[]>>(new Map());
  // 每个会话的 Ctx 占用（按标签 id 索引）：Ctx 是会话级状态，切换标签时必须
  // 恢复该会话自己的值，只有从未产生过推理的新会话才是 0%。
  // 此前切标签调用 clearEvents() 直接把 Ctx 清零且不恢复，用户切回旧会话
  // 看到 Ctx 0%，在同一会话里长时间工作就彻底失去上下文占用的参考。
  const sessionContextRef = useRef<Map<string, SessionContextUsage>>(new Map());
  // 记录/覆盖某个会话的 Ctx（来源：最后一次 inference_complete 或旧会话的消息估算）
  const rememberSessionContext = useCallback(
    (sessionId: string, usage: SessionContextUsage) => {
      sessionContextRef.current.set(sessionId, usage);
    },
    []
  );
  // 切换当前显示的 Ctx：有记录就恢复该会话的值，无记录（真正的新会话）才归零
  const applySessionContext = useCallback(
    (sessionId: string) => {
      const saved = sessionContextRef.current.get(sessionId);
      agent.setContextUsage(saved ? saved.ratio : 0);
      if (saved?.capacity != null) agent.setContextCapacity(saved.capacity);
    },
    [agent]
  );
  // 标签/会话切换后显示该会话自己的 Ctx（含关闭标签后自动切到相邻会话、
  // 启动时批量恢复多个标签等所有改 activeSessionId 的路径）。没有 Ctx 记录的
  // 才是真正的新会话，此时归零。
  useEffect(() => {
    const saved = sessionContextRef.current.get(activeSessionId);
    agent.setContextUsage(saved ? saved.ratio : 0);
    if (saved?.capacity != null) agent.setContextCapacity(saved.capacity);
    // agent 的 setter 为稳定引用；这里只跟随会话切换。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeSessionId]);
  // 回放定时器引用
  const replayTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 对话历史下拉（第二行）：加载的会话历史列表与打开状态
  const [historyOpen, setHistoryOpen] = useState(false);
  const [historySessions, setHistorySessions] = useState<SessionMetadata[]>([]);
  const [historyLoading, setHistoryLoading] = useState(false);
  const historyRef = useRef<HTMLDivElement>(null);
  const [pastedImages, setPastedImages] = useState<PastedImage[]>([]);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  // 聊天内容区（消息列表容器）的引用：右上角任务进度条按它的上边缘定位
  const chatAreaRef = useRef<HTMLDivElement>(null);
  // 隐藏的"选择图片上传"文件输入：点击工具栏图片图标时触发，实现从本地选择图片
  const imageInputRef = useRef<HTMLInputElement>(null);
  const runningSessionIdRef = useRef<string | null>(null);
  // 默认空白标签（id="default"）在后端首条消息时才生成真实会话 id；记下来，
  // 供 rename-session（AI 概括名）兜底匹配。
  const defaultTabBackendSessionIdRef = useRef<string | null>(null);
  const processedEventCountRef = useRef(0);
  // 默认空白标签被关闭或替换后，清掉它对应的后端会话 id，避免后续改名事件误匹配。
  useEffect(() => {
    if (!sessions.some((s) => s.id === "default")) {
      defaultTabBackendSessionIdRef.current = null;
    }
  }, [sessions]);
  const toolCallIndexRef = useRef<Map<string, number>>(new Map());
  // 已回答的 ask_user 提问（按 call_id 索引），用于禁用选项按钮避免重复回答
  const [answeredAskUserIds, setAnsweredAskUserIds] = useState<Set<string>>(new Set());
  // 已提交审批决定的权限卡片（按卡片 id 索引），用于禁用按钮避免重复提交
  const [resolvedPermissionIds, setResolvedPermissionIds] = useState<Set<string>>(new Set());
  // DEV-only: mock 流式推理注入定时器（用于本地测试思考过程折叠/展开流畅性）
  const mockInjectionTimerRef = useRef<ReturnType<typeof setInterval> | null>(null);
  const slashCommandsRef = useRef<{ name: string; desc: string; category: string }[] | null>(null);
  const isMountedRef = useRef(true);
  const virtuosoRef = useRef<React.ComponentRef<typeof Virtuoso> | null>(null);
  // v1.0.387 流式自动跟随修复
  // ─────────────────────────────────────────────────────────────────────
  // v1.0.366 的旧逻辑：流式期间 atBottomStateChange 一旦报 false 就认定用户滚离
  // 底部，永久停止 followOutput。但流式追加时内容高度持续增长，smooth 跟随动画
  // 会短暂落后于增长，Virtuoso 据此算出 atBottom=false（SIZE_INCREASED）——这并非
  // 用户操作，跟随却被误杀，表现为"流式输出看不到，每次都要点回到底部"。
  // 新逻辑：只有【用户真实滚动输入（滚轮 / 触摸 / 键盘 / 拖滚动条）之后短时间内】
  // 发生的离底，才判定为"用户主动查看聊天历史"并暂停跟随；程序跟随、高度重算
  // 造成的瞬时离底一律忽略，followOutput 不中断。用户自然滚回底部即恢复跟随。
  const isUserAwayFromBottomRef = useRef(false);
  const [showScrollBottomBtn, setShowScrollBottomBtn] = useState(false);
  // 真实任务运行 或 事件流回放，都属于"内容在流式增长"，共用跟随逻辑
  const streamActive = agent.isRunning || !!replay;
  // v1.0.387：流式结束后短暂保持"全量挂载实测"窗口，待精确落底后再收缩回常规
  // 虚拟化（缓冲一收缩，卸载条目立即改按估算高度占位，此时贴底定位会失准）
  const [viewportPinnedExpanded, setViewportPinnedExpanded] = useState(false);
  // 最近一次用户真实滚动输入的时间戳；滚动条按下中（拖拽可能超过时间窗）另行标记
  const lastUserInteractAtRef = useRef(0);
  const scrollerPointerDownRef = useRef(false);
  // 实际滚动元素（scrollerRef 回调中记录），供定时钉底使用
  const scrollerElRef = useRef<HTMLElement | null>(null);
  // 最近一次滚动位置（scrollTop）与最近一次位置变化的时间戳。
  // 快速滚轮/触控板惯性减速可持续 0.5~1.5s 且期间不再产生 wheel 事件，
  // 钉底定时器与 followOutput 必须据此识别"滚动尚未静止"，避免在惯性中途
  // 强制跳底——程序化滚动与惯性竞争、叠加流式追加增高列表会损坏 Virtuoso 的
  // 动态高度窗口状态，表现为同一气泡视觉重复、列表反向乱跳（仅快速滚动时偶发）。
  const lastScrollTopRef = useRef(0);
  const lastScrollMoveAtRef = useRef(0);
  // followOutput 程序贴底跟随的"免疫窗口"截止时间：窗口内 Virtuoso 写入 scrollTop
  // 产生的 scroll 事件视为程序滚动，不得刷新 lastScrollMoveAtRef。否则会形成
  // 自我抑制环路——auto 跟随→scroll 事件刷新惯性时间戳→下一帧 300ms 判定误判为
  // "用户惯性滚动中"而停止跟随→内容持续增长攒一大段→再一次性猛跳，表现为流式时
  // 整区一窜一停地抖动。用户真实输入（wheel/触摸/键盘/滚动条拖拽）另有
  // lastUserInteractAtRef 与 atBottomStateChange 双保险，不依赖此时间戳。
  const programmaticFollowUntilRef = useRef(0);
  // 右侧圆点推导所需数据的 ref 镜像（scroller 监听只在挂载时绑定一次，须读 ref）
  const userMessagePositionsRef = useRef<{ index: number; content: string; preview: string }[]>([]);
  const activeDotRef = useRef(-1);
  const dotComputeRafRef = useRef<number | null>(null);
  // 由 scroll 事件驱动的"视口中心 → 当前圆点"推导函数（后文定义），
  // 用 ref 桥接，保证 scroller 监听器调用的永远是最新闭包。
  const computeDotFromScrollRef = useRef<(() => void) | null>(null);
  // Virtuoso scrollerRef 回调：在实际滚动容器上绑定用户输入监听。
  // 元素被 Virtuoso 替换/卸载时先解绑旧监听，避免重复绑定与 window 监听泄漏。
  const scrollerCleanupRef = useRef<(() => void) | null>(null);
  const bindScrollerListeners = useCallback((el: HTMLElement | Window | null) => {
    scrollerCleanupRef.current?.();
    scrollerCleanupRef.current = null;
    scrollerElRef.current = null;
    if (!el) return;
    scrollerElRef.current = el as HTMLElement;
    const mark = () => {
      lastUserInteractAtRef.current = Date.now();
    };
    const onKey = (e: Event) => {
      const key = (e as KeyboardEvent).key;
      if (
        key === "ArrowUp" || key === "ArrowDown" || key === "ArrowLeft" || key === "ArrowRight" ||
        key === "PageUp" || key === "PageDown" || key === "Home" || key === "End" || key === " "
      ) {
        mark();
      }
    };
    // 滚动条点击/拖拽时 mousedown 的目标是滚动容器本身（内容区点击命中子元素）
    const onMouseDown = (e: Event) => {
      if (e.target === el) {
        mark();
        scrollerPointerDownRef.current = true;
      }
    };
    const onMouseUp = () => {
      scrollerPointerDownRef.current = false;
    };
    // scroll 监听有两个职责（均 rAF/读 ref，不在滚动热路径里做重活）：
    // 1) 记录最后一次 scrollTop 变化时刻，供钉底定时器/followOutput 识别惯性滚动；
    // 2) 按视口中心实际命中的 DOM 行推导当前圆点。流式期挂载缓冲达 100k px，
    //    Virtuoso 的 rangeChanged 在整个滚动过程中区间不变、根本不触发，圆点推导
    //    只能改由原生 scroll 事件驱动。
    const onScroll = () => {
      const scroller = el as HTMLElement;
      const cur = scroller.scrollTop;
      if (cur !== lastScrollTopRef.current) {
        const prevScrollTop = lastScrollTopRef.current;
        lastScrollTopRef.current = cur;
        // 程序贴底跟随产生的 scroll 事件在免疫窗口内不刷新惯性时间戳，
        // 切断 followOutput 的自我抑制环路（见 programmaticFollowUntilRef）。
        const programmatic = Date.now() < programmaticFollowUntilRef.current;
        if (!programmatic) {
          lastScrollMoveAtRef.current = Date.now();
        }
        // 用户主动上翻 → 暂停跟随。不能只依赖 Virtuoso 的 atBottomStateChange：
        // 流式增长早已把它的内部 atBottom 变成 false，用户随后上翻不会产生
        // 「状态变化」回调，away 标记永远立不起来；等手势停止后，定时钉底与
        // followOutput 又把视口拽回最新——正是「往上看历史就被抢回去」的根因。
        const decision = decideFollowOnScroll({
          scrollTop: cur,
          previousScrollTop: prevScrollTop,
          scrollHeight: scroller.scrollHeight,
          clientHeight: scroller.clientHeight,
          programmatic,
          gestureActive:
            scrollerPointerDownRef.current ||
            Date.now() - lastUserInteractAtRef.current < USER_SCROLL_GESTURE_MS,
          paused: isUserAwayFromBottomRef.current,
        });
        if (decision === "pause") {
          isUserAwayFromBottomRef.current = true;
          setShowScrollBottomBtn(true);
        } else if (decision === "resume") {
          isUserAwayFromBottomRef.current = false;
          setShowScrollBottomBtn(false);
        }
      }
      if (dotComputeRafRef.current === null) {
        dotComputeRafRef.current = requestAnimationFrame(() => {
          dotComputeRafRef.current = null;
          computeDotFromScrollRef.current?.();
        });
      }
    };
    el.addEventListener("wheel", mark, { passive: true });
    el.addEventListener("touchmove", mark, { passive: true });
    el.addEventListener("keydown", onKey);
    el.addEventListener("mousedown", onMouseDown);
    el.addEventListener("scroll", onScroll, { passive: true });
    window.addEventListener("mouseup", onMouseUp);
    scrollerCleanupRef.current = () => {
      el.removeEventListener("wheel", mark);
      el.removeEventListener("touchmove", mark);
      el.removeEventListener("keydown", onKey);
      el.removeEventListener("mousedown", onMouseDown);
      el.removeEventListener("scroll", onScroll);
      window.removeEventListener("mouseup", onMouseUp);
      if (dotComputeRafRef.current !== null) {
        cancelAnimationFrame(dotComputeRafRef.current);
        dotComputeRafRef.current = null;
      }
    };
  }, []);
  // 流式/回放结束时重置滚离标记，为下一轮准备干净状态
  useEffect(() => {
    if (streamActive) return;
    const wasAway = isUserAwayFromBottomRef.current;
    isUserAwayFromBottomRef.current = false;
    setShowScrollBottomBtn(false);
    const pin = () =>
      virtuosoRef.current?.scrollToIndex({
        index: "LAST",
        align: "end",
        behavior: "auto",
      });
    if (wasAway) {
      // 用户正在翻看历史：直接收缩，不打扰其位置
      setViewportPinnedExpanded(false);
      return;
    }
    // 结束后先保持全量挂载，条目全部实测期间贴底定位精确；约 0.8s 后收缩回
    // 常规虚拟化，再补落两次（实测尺寸缓存仍在），消除收缩产生的残余缺口。
    const timers = [50, 250, 600].map((delay) => setTimeout(pin, delay));
    timers.push(
      setTimeout(() => setViewportPinnedExpanded(false), 850),
      setTimeout(pin, 1000),
      setTimeout(pin, 1300)
    );
    return () => timers.forEach(clearTimeout);
  }, [streamActive]);
  // v1.0.387：任务启动瞬间强制钉住底部。
  // 背景：用户点发送后，用户气泡/运行占位先撑高列表，此刻 isRunning 可能还没变 true，
  // followOutput 返回 false、Virtuoso 不会跟随 → 视口与底部出现小缺口；
  // 等 isRunning 变 true 时 atBottomState 已是 false，而 Virtuoso 的 followOutput
  // 只能在"已在底部"时维持跟随，无法从离底状态启动跟随 → 整轮流式都看不到。
  // 用户主动发送消息（或开始回放）本身即表示关注最新输出，因此启动时无条件
  // 清标记 + 钉底，后续交给 followOutput 与定时钉底持续跟随。
  const streamActivePrevRef = useRef(false);
  useEffect(() => {
    const risingEdge = streamActive && !streamActivePrevRef.current;
    streamActivePrevRef.current = streamActive;
    if (!risingEdge) return;
    isUserAwayFromBottomRef.current = false;
    setShowScrollBottomBtn(false);
    setViewportPinnedExpanded(true);
    const timers: ReturnType<typeof setTimeout>[] = [];
    [0, 80, 250].forEach((delay) => {
      timers.push(setTimeout(() => {
        // 程序钉底：打开免疫窗口，其 scroll 事件不得被记为惯性滚动
        programmaticFollowUntilRef.current = Date.now() + 150;
        // 流式期间全量挂载实测（见 increaseViewportBy 说明），scrollToIndex
        // 定位即真实底部；裸 scrollTo 会损坏 Virtuoso 窗口状态，不可用。
        virtuosoRef.current?.scrollToIndex({
          index: "LAST",
          align: "end",
          behavior: "auto",
        });
      }, delay));
    });
    return () => timers.forEach(clearTimeout);
  }, [streamActive]); // eslint-disable-line react-hooks/exhaustive-deps
  // v1.0.387：流式期间的定时钉底（最终保险，不依赖 Virtuoso 内部跟随状态）。
  // Virtuoso 的 followOutput 只能在"已在底部"时维持跟随，而流式追加的高度增长、
  // smooth 动画滞后、虚拟化条目测量等都会让内部 atBottomState 在跟随中途变 false，
  // 一旦变 false 跟随就再也无法自行恢复（实测多种内部自愈路径均不可靠）。
  // 因此运行期间每 150ms 主动检查：用户没有滚离（away 标记）且没有正在进行的
  // 滚动输入手势时，离底超过 100px 就用 scrollToIndex 重新贴底。
  // v1.0.387 方案说明（全部经真实构建 + CDP 实测筛选）：
  //  - 裸写 el.scrollTop / handle.scrollTo：快速追加时会破坏 Virtuoso 的窗口/尺寸
  //    内部状态（反复渲染同一个中间 index），不可用；
  //  - scrollToIndex 是唯一不破坏窗口的手段，但未测量条目按默认高度估算，定位位置
  //    偏小；配合 increaseViewportBy.bottom=4000 的大底部缓冲，末尾条目在离底
  //    两屏内就已挂载并完成实测，此时 scrollToIndex 算出的目标即真实底部。
  useEffect(() => {
    if (!streamActive) return;
    // 惯性静止判定：快速滚轮/触控板松手后惯性期不再产生 wheel 事件，但 scrollTop
    // 仍在变化（onScroll 持续刷新 lastScrollMoveAtRef）。只有位置也静止 300ms 才
    // 允许程序化钉底，否则 scrollToIndex 会拦腰打断惯性，与流式追加竞争导致
    // Virtuoso 渲染窗口撕裂（同一气泡视觉重复、列表乱跳）。
    const SCROLL_SETTLE_MS = 300;
    const canPin = () =>
      !isUserAwayFromBottomRef.current &&
      !scrollerPointerDownRef.current &&
      Date.now() - lastUserInteractAtRef.current >= 300 &&
      Date.now() - lastScrollMoveAtRef.current >= SCROLL_SETTLE_MS;
    const timer = setInterval(() => {
      const el = scrollerElRef.current;
      if (!el || !canPin()) return;
      const gap = el.scrollHeight - el.scrollTop - el.clientHeight;
      // 小缺口交给 followOutput 平滑跟随；只有真正脱离底部（>100px）才介入
      if (gap <= 100) return;
      // 流式期间全量挂载实测（见 increaseViewportBy 说明），align:"end" 的目标
      // 即真实底部；裸写 scrollTop / handle.scrollTo / 大 offset 实测都会破坏
      // Virtuoso 的窗口状态（反复渲染同一个中间 index），绝不可用。
      // 程序钉底同样打开免疫窗口，避免自身 scroll 事件让 canPin 白等一个周期。
      programmaticFollowUntilRef.current = Date.now() + 150;
      virtuosoRef.current?.scrollToIndex({
        index: "LAST",
        align: "end",
        behavior: "auto",
      });
    }, 150);
    return () => clearInterval(timer);
  }, [streamActive]);
  // v1.0.199：上滚加载历史消息占位提示——Virtuoso 向上滚动渲染未测量的旧消息时
  // 高度未定导致视觉抖动；期间在顶部显示"正在加载历史聊天内容…"动画占位，
  // 渲染稳定（startIndex 停止减小）后短暂延时隐藏，掩盖抖动。
  const [loadingOlderMessages, setLoadingOlderMessages] = useState(false);
  const prevStartIndexRef = useRef<number | null>(null);
  const loadingOlderTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 待发送消息队列（Agent运行时可继续发送消息，按顺序排队等待）
  const [pendingMessages, setPendingMessages] = useState<{ text: string; images: PastedImage[] }[]>([]);
  void pendingMessages;
  const pendingMessagesRef = useRef<{ text: string; images: PastedImage[] }[]>([]);
  // QueuedMessages: Agent 运行中发送的"指令排队"状态列表（前端为唯一可信源）。
  // 设计：运行中发送的消息默认进入队列（status=pending），等待当前任务结束后按序自动发送；
  // 用户可随时「插话」把某条立即注入运行中的 Agent（status=received，已交付软中断队列），
  // 或「撤回」把某条退回输入框重新编辑（从队列移除）。
  // status: pending=排队中(等待任务结束自动发送) / sending=正在自动发送 / received=已交付(插话已注入) / failed=发送失败
  type SteerItem = {
    id: string;
    text: string;
    images?: { media_type: string; data: string }[];
    sentAtEventCount: number;
    status: "pending" | "sending" | "received" | "failed";
  };
  const [steerItems, setSteerItems] = useState<SteerItem[]>([]);
  const steerItemsRef = useRef<SteerItem[]>([]);
  const updateSteerItems = (next: SteerItem[]) => {
    steerItemsRef.current = next;
    setSteerItems(next);
  };
  const clearSteerItems = () => updateSteerItems([]);
  // agent 由 useAgent() 每次渲染返回新对象，直接作为 effect 依赖会导致每次渲染重跑；
  // 用 ref 镜像最新实例，effect 内通过 agentRef.current 访问。
  const agentRef = useRef(agent);
  agentRef.current = agent;
  // Agent 是否正在运行（镜像，供异步 flush 轮询使用）
  const agentRunningRef = useRef(false);
  useEffect(() => {
    agentRunningRef.current = agent.isRunning;
  }, [agent.isRunning]);
  // 手工停止正在进行中（等待后端 stop_inference 完成 abort / 落盘）。
  // 队列续跑必须等它归零：否则 send_message 会撞上仍持有 send_lock 的旧任务，
  // 被后端降级为 E4 排队且无人消费。
  const stopInFlightRef = useRef(false);
  // 自动发送队列的串行锁，防止 isRunning 多次翻转触发重入
  const flushLockRef = useRef(false);
  // 队列续跑等待空闲的轮询定时器句柄，flush 结束（含卸载/失败退出）时统一清理
  const flushTimerRef = useRef<number | null>(null);
  // HTML5 拖拽排序：记录被拖动项的索引
  const dragIndexRef = useRef<number | null>(null);
  // 跟踪最新的 loadSession 请求，防止快速切换会话时旧请求的 resume_session 后端调用
  // 覆盖新请求的结果（竞态条件：A 先发起、后完成，但 B 已是当前会话）。
  const latestLoadSessionIdRef = useRef<string | null>(null);
  // 跟踪最新的 @/斜杠补全请求，防止旧请求结果覆盖当前输入。
  const autocompleteRequestIdRef = useRef(0);
  // R15-F1: 消息队列状态（推理期间发送的消息入队等待）
  const [pendingQueueCount, setPendingQueueCount] = useState(0);
  const pendingQueueCountRef = useRef(0);

  // 会话标签（D1/D2）右键导出菜单状态
  const [tabContextMenu, setTabContextMenu] = useState<{
    x: number;
    y: number;
    session: ChatSession;
  } | null>(null);

  // 语音输入状态（Web Speech API）
  const [isListening, setIsListening] = useState(false);
  const speechRecognitionRef = useRef<any>(null);
  const micStreamRef = useRef<MediaStream | null>(null);

  // 提示词优化状态
  const [isOptimizing, setIsOptimizing] = useState(false);

  // 右侧圆点导航当前高亮项：点击某圆点后高亮该项；随滚动实时更新；
  // 无点击或新增消息时默认高亮代表最新一轮（最后一个用户消息）的圆点。
  const [activeDot, setActiveDot] = useState(-1);
  // activeDot 是否由「显式交互」（点击圆点 / 消息引用跳转）设置。
  // 显式设置期间，滚动推导不得覆盖用户选择；用户一旦滚离目标位置（rangeChanged
  // 推导出的圆点不再等于显式值）即视为放弃显式定位，恢复跟随滚动。
  const explicitDotRef = useRef(false);

  // 视口中心 → 当前圆点（滚动驱动，补充 rangeChanged）。
  // 流式期挂载缓冲达 100k px，Virtuoso 的 rangeChanged 在整个滚动过程中报告区间
  // 不变、完全不触发，圆点会冻结。改由原生 scroll 事件 rAF 调度本函数：直接读取
  // 视口中心实际命中的 user 行 DOM（itemContent 上标了 data-user-dot），
  // 推导规则与 rangeChanged 版一致——中心带（±40% 视口高度）内优先取中心上方
  // 最靠近中心的一轮，中心带内上方无候选时才取下方最近一轮（回滞防抖）。
  const computeDotFromScroll = useCallback(() => {
    const el = scrollerElRef.current;
    const positions = userMessagePositionsRef.current;
    if (!el || positions.length === 0) return;
    const sr = el.getBoundingClientRect();
    if (sr.height <= 0) return;
    const cy = sr.top + sr.height / 2;
    const band = sr.height * 0.4;
    // 显式定位（圆点点击 / #msg 锚点跳转）期间：目标轮次仍位于中心带内时维持
    // 用户选择；一旦滚出中心带即释放显式态并按当前视口重新推导（原由
    // rangeChanged 承担，随圆点推导一并迁移到此处）。
    if (explicitDotRef.current) {
      const target = activeDotRef.current;
      if (target >= 0) {
        const targetNode = el.querySelector<HTMLElement>(`[data-user-dot="${target}"]`);
        if (targetNode) {
          const r = targetNode.getBoundingClientRect();
          if (r.height > 0) {
            const d = r.top + r.height / 2 - cy;
            if (Math.abs(d) <= band) return;
          }
        }
      }
      explicitDotRef.current = false;
    }
    let above = -1;
    let aboveBest = -Infinity;
    let below = -1;
    let belowBest = Infinity;
    el.querySelectorAll<HTMLElement>("[data-user-dot]").forEach((n) => {
      const r = n.getBoundingClientRect();
      if (r.height === 0) return;
      const d = r.top + r.height / 2 - cy;
      if (Math.abs(d) > band) return;
      const dot = Number(n.dataset.userDot);
      if (Number.isNaN(dot)) return;
      if (d <= 0) {
        if (d > aboveBest) {
          aboveBest = d;
          above = dot;
        }
      } else if (d < belowBest) {
        belowBest = d;
        below = dot;
      }
    });
    const hit = above >= 0 ? above : below;
    if (hit >= 0 && hit !== activeDotRef.current) {
      activeDotRef.current = hit;
      setActiveDot(hit);
    }
  }, []);
  computeDotFromScrollRef.current = computeDotFromScroll;
  // activeDot 外部变更（点击圆点/引用跳转/新轮次默认高亮）同步到 ref，
  // 供滚动推导去重判断。
  useEffect(() => {
    activeDotRef.current = activeDot;
  }, [activeDot]);

  const activeSession = sessions.find((s) => s.id === activeSessionId) || sessions[0] || {
    id: "empty",
    title: t("chat.empty_session"),
    displayItems: [],
    streamingAssistant: null,
    isLoading: false,
  };

  // 任务栏窗口名 = 当前会话名（需求见 utils/windowTitle.ts 模块头）。
  // 后端在 resume/switch/send_message//name 已同步 OS 标题；这里兜底覆盖
  // 后端拿不到名字的路径（启动恢复 skipResume 的标签、本地占位名过滤）。
  // 会话还没有名字（占位名/空名）时保持原窗口标题；切换会话时标题跟着变。
  useEffect(() => {
    const name = resolveWindowSessionTitle(activeSession.title);
    if (!name) return;
    try {
      void getCurrentWindow().setTitle(name).catch(() => {
        // 非 Tauri 环境（测试/纯浏览器）静默忽略
      });
    } catch {
      // getCurrentWindow 在无 Tauri internals 时可能同步抛错，忽略
    }
  }, [activeSession.title, activeSessionId]);

  // 组件卸载时标记，防止异步回调 setState
  useEffect(() => {
    return () => {
      isMountedRef.current = false;
      // v1.0.199：清理历史消息加载提示的防抖定时器
      if (loadingOlderTimerRef.current) clearTimeout(loadingOlderTimerRef.current);
    };
  }, []);

  // R15-F1: 消息队列指示器 — 监听 message-queued / process-queued-message 事件，
  // 并通过 get_pending_messages 同步初始状态。利用之前未被前端调用的命令。
  const refreshQueueCount = useCallback(async () => {
    try {
      const queue = await invoke<Array<unknown>>("get_pending_messages");
      if (!isMountedRef.current) return;
      const count = queue.length;
      pendingQueueCountRef.current = count;
      setPendingQueueCount(count);
    } catch {
      // 后端未就绪或命令不可用时静默忽略
    }
  }, []);

  useEffect(() => {
    // 初始同步队列状态
    refreshQueueCount();
    // R7-FIX-003: 使用 ref 对象存储 unlisten 函数，避免组件卸载时 async IIFE
    // 尚未完成导致 unlisten 变量为 null 而无法清理监听器（内存泄漏）。
    // 修复：IIFE 每完成一个 await listen 后立即检查 active 标志，若组件已卸载
    // 则立即 unlisten；cleanup 函数通过 ref 对象访问已注册的 unlisten 函数。
    const unlistenRef: { queued: UnlistenFn | null; processed: UnlistenFn | null } = {
      queued: null,
      processed: null,
    };
    let active = true;

    (async () => {
      try {
        const uq = await listen<{ queue_position: number }>("message-queued", () => {
          if (!active || !isMountedRef.current) return;
          const next = pendingQueueCountRef.current + 1;
          pendingQueueCountRef.current = next;
          setPendingQueueCount(next);
        });
        // 组件可能在 await 期间卸载，立即清理
        if (!active) {
          uq();
          return;
        }
        unlistenRef.queued = uq;

        const up = await listen<
          {
            message?: string;
            images?: { media_type: string; data: string }[] | null;
            model?: string | null;
            queue_remaining: number;
            /// 定时任务「到点新建会话」：先建新会话再发载荷（缺省 false）
            new_session?: boolean;
          }
        >("process-queued-message", (e) => {
          if (!active || !isMountedRef.current) return;
          // queue_remaining 是取出当前消息后剩余的数量
          const remaining = e.payload?.queue_remaining ?? 0;
          pendingQueueCountRef.current = remaining;
          setPendingQueueCount(remaining);
          // R15-F2: 真正发送排队消息给 LLM（此前该监听只更新队列计数，
          // 消息从未真正发出 → "排队了但没发给 LLM"）。payload 携带
          // message/images/model，直接调用 agent.sendMessage。
          const msg = e.payload?.message;
          if (msg) {
            // R-插话-003（根因3）：E4 残留转交只发生在插话**未被运行中的 Agent 消费**
            // （soft_interrupt take 是原子排空，已消费的不会再进 E4 队列）的场景。
            // 旧实现命中 deliveredInterjectTextsRef 就 return，把这条从未送达 LLM 的
            // 插话整个吞掉——「显示已发送却无对话」的直接元凶。现在必须真正重发。
            // 重复气泡由 appendEvents 的 user 事件就地合并（无状态内容匹配）抑制，
            // 无需也不应在此拦截发送。
            const images = e.payload?.images ?? null;
            const model = e.payload?.model ?? undefined;
            // 定时任务要求「到点新建会话」：先真正建一个新会话（与 Ctrl+N 同一条
            // 后端命令），再把载荷发进新会话。失败时不阻断发送——宁可在当前
            // 会话执行，也不要让任务静默丢掉。
            const deliver = async () => {
              const needsNew = e.payload?.new_session === true;
              if (needsNew) {
                try {
                  await handleNewSessionRef.current(true);
                } catch (err) {
                  console.error("定时任务新建会话失败，改在当前会话执行:", err);
                }
              }
              await agent.sendMessage(msg, model, images ?? []);
            };
            deliver().catch(async (err) => {
              // Agent 仍运行中（连续消息场景）：sendMessage 会抛出
              // "正在处理上一个请求"，此时重新 invoke send_message 让后端
              // 再次入队，Agent 完成后会再次 emit process-queued-message。
              if (String(err).includes("正在处理上一个请求")) {
                try {
                  await invoke("send_message", {
                    message: msg,
                    model: model || null,
                    images: images || null,
                  });
                } catch (e2) {
                  console.error("重新入队排队消息失败:", e2);
                }
              } else {
                console.error("处理排队消息失败:", err);
              }
            });
          }
        });
        // 组件可能在 await 期间卸载，立即清理
        if (!active) {
          up();
          unlistenRef.queued?.();
          return;
        }
        unlistenRef.processed = up;
      } catch {
        // 事件监听失败时静默忽略（非关键路径）
      }
    })();

    return () => {
      active = false;
      unlistenRef.queued?.();
      unlistenRef.processed?.();
    };
  }, [refreshQueueCount]);

  // R15-F1: 清空消息队列
  const handleClearQueue = useCallback(async () => {
    try {
      const cleared = await invoke<number>("clear_pending_messages");
      if (!isMountedRef.current) return;
      pendingQueueCountRef.current = 0;
      setPendingQueueCount(0);
      if (cleared > 0) {
        toast("success", `已清空 ${cleared} 条排队消息`);
      }
    } catch (e) {
      toast("error", `清空队列失败: ${e}`);
    }
  }, []);

  // 语音输入切换（Web Speech API，中文识别）
  const handleToggleVoiceInput = useCallback(() => {
    console.log("[VoiceInput] 按钮点击, isListening=", isListening);
    const SpeechRecognitionCtor =
      (window as any).SpeechRecognition ||
      (window as any).webkitSpeechRecognition;

    if (!SpeechRecognitionCtor) {
      console.warn("[VoiceInput] 当前浏览器不支持 SpeechRecognition API");
      toast("error", "当前浏览器不支持语音识别，请使用 Chrome/Edge");
      return;
    }

    // 已在录音 → 停止
    if (speechRecognitionRef.current && isListening) {
      console.log("[VoiceInput] 停止录音");
      speechRecognitionRef.current.stop();
      // 释放麦克风资源
      micStreamRef.current?.getTracks().forEach((t) => t.stop());
      micStreamRef.current = null;
      return;
    }

    const recognition = new SpeechRecognitionCtor();
    recognition.lang = "zh-CN";
    recognition.continuous = true;
    recognition.interimResults = false;
    console.log("[VoiceInput] 创建 recognition, lang=zh-CN continuous=true interimResults=false");

    recognition.onresult = (event: any) => {
      let transcript = "";
      for (let i = event.resultIndex; i < event.results.length; i++) {
        if (event.results[i].isFinal) {
          transcript += event.results[i][0].transcript;
        }
      }
      console.log("[VoiceInput] onresult, finalResults=", event.results.length - event.resultIndex, "transcriptLen=", transcript.length, "transcript=", JSON.stringify(transcript));
      if (transcript) {
        setInput((prev) => {
          const sep = prev.length > 0 && !/\s$/.test(prev) ? " " : "";
          const next = prev + sep + transcript;
          console.log("[VoiceInput] 追加到输入框, prevLen=", prev.length, "nextLen=", next.length);
          return next;
        });
      } else {
        console.log("[VoiceInput] onresult 无 final transcript，跳过追加");
      }
    };

    recognition.onerror = (event: any) => {
      console.error("[VoiceInput] onerror, error=", event.error, "message=", event.message ?? "");
      setIsListening(false);
      // 出错时也释放麦克风资源
      micStreamRef.current?.getTracks().forEach((t) => t.stop());
      micStreamRef.current = null;
      if (event.error === "not-allowed") {
        toast(
          "info",
          "麦克风权限被拒绝，请在系统隐私设置中允许本应用使用麦克风后重试。",
          4500
        );
      } else if (event.error !== "aborted" && event.error !== "no-speech") {
        toast("error", `语音识别错误: ${event.error}`);
      }
    };

    recognition.onend = () => {
      console.log("[VoiceInput] onend, 录音会话结束");
      setIsListening(false);
      speechRecognitionRef.current = null;
      // 释放麦克风资源
      micStreamRef.current?.getTracks().forEach((t) => t.stop());
      micStreamRef.current = null;
    };

    // 先主动请求系统麦克风权限（会弹出系统权限弹窗），成功后再启动识别
    const startWithPermission = async () => {
      try {
        console.log("[VoiceInput] 请求麦克风权限...");
        const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        micStreamRef.current = stream;
        console.log("[VoiceInput] 麦克风权限已授予，启动 recognition");
        recognition.start();
        speechRecognitionRef.current = recognition;
        setIsListening(true);
      } catch (err: any) {
        console.error("[VoiceInput] 麦克风权限请求失败:", err?.name || err);
        if (err?.name === "NotAllowedError" || err?.name === "PermissionDeniedError") {
          toast(
            "info",
            "麦克风权限被拒绝，请在系统隐私设置中允许本应用使用麦克风后重试。",
            4500
          );
        } else {
          toast("error", `无法访问麦克风: ${err?.message ?? err}`);
        }
      }
    };

    startWithPermission();
  }, [isListening]);

  // 组件卸载时停止语音识别
  useEffect(() => {
    return () => {
      if (speechRecognitionRef.current) {
        try {
          speechRecognitionRef.current.stop();
        } catch {
          // 忽略停止错误
        }
        speechRecognitionRef.current = null;
      }
    };
  }, []);

  // 监控 Agent 状态：当 Agent 完成任务时，自动发送队列中的下一条消息
  useEffect(() => {
    if (!agent.isRunning && pendingMessagesRef.current.length > 0) {
      const next = pendingMessagesRef.current.shift();
      if (next) {
        pendingMessagesRef.current = [...pendingMessagesRef.current];
        setPendingMessages([...pendingMessagesRef.current]);
        // 自动发送下一条
        agentRef.current.clearEvents();
        const targetSessionId = activeSessionId;
        const imagesToSend = next.images.map(({ media_type, data }) => ({ media_type, data }));
        
        // 清空输入框
        setInput("");
        setPastedImages([]);
        if (textareaRef.current) {
          textareaRef.current.style.height = "auto";
        }

        setSessions((prev) =>
          prev.map((s) => (s.id === targetSessionId ? { ...s, isLoading: true, streamingAssistant: null } : s))
        );

        agentRef.current.sendMessage(next.text, selectedModel, imagesToSend).catch((err) => {
          console.error("队列消息发送失败:", err);
          toast("error", `队列消息发送失败: ${err}`);
        });
      }
    }
  }, [agent.isRunning, activeSessionId, selectedModel]);

  // 提示词优化：调用后端 optimize_prompt，用 LLM 重写当前输入
  const handleOptimizePrompt = useCallback(async () => {
    const trimmed = input.trim();
    console.log("[OptimizePrompt] 按钮点击, inputLen=", input.length, "trimmedLen=", trimmed.length, "isRunning=", agent.isRunning, "isOptimizing=", isOptimizing);
    if (!trimmed) {
      console.log("[OptimizePrompt] 输入为空，跳过");
      toast("warning", "请先输入需要优化的提示词");
      return;
    }
    if (agent.isRunning || isOptimizing) {
      console.log("[OptimizePrompt] 忙碌中（推理或优化进行中），跳过");
      return;
    }

    setIsOptimizing(true);
    const t0 = performance.now();
    console.log("[OptimizePrompt] 调用 invoke('optimize_prompt'), input=", JSON.stringify(trimmed));
    try {
      const optimized = await invoke<string>("optimize_prompt", { input: trimmed });
      const elapsed = Math.round(performance.now() - t0);
      if (!isMountedRef.current) {
        console.log("[OptimizePrompt] 组件已卸载，丢弃结果, elapsedMs=", elapsed);
        return;
      }
      console.log("[OptimizePrompt] 收到结果, elapsedMs=", elapsed, "resultLen=", optimized.length, "result=", JSON.stringify(optimized));
      if (optimized.trim()) {
        setInput(optimized);
        console.log("[OptimizePrompt] 已用优化结果替换输入框内容");
        toast("success", "提示词已优化");
      } else {
        console.warn("[OptimizePrompt] 优化结果为空字符串");
        toast("warning", "优化结果为空");
      }
    } catch (e) {
      const elapsed = Math.round(performance.now() - t0);
      console.error("[OptimizePrompt] invoke 失败, elapsedMs=", elapsed, "error=", e);
      if (isMountedRef.current) {
        toast("error", `提示词优化失败: ${e}`);
      }
    } finally {
      if (isMountedRef.current) {
        setIsOptimizing(false);
        console.log("[OptimizePrompt] 完成, isOptimizing=false");
      }
    }
  }, [input, agent.isRunning, isOptimizing]);

  // 自动滚动由 Virtuoso 的 followOutput 管理，无需手动 scrollIntoView

  // 虚拟化渲染项：流式输出时追加临时 assistant 项
  // ⚠️ R1.0.246 关键修复：flushStreaming() 已经把内容写入 displayItems，
  // 但 React 状态批处理导致 streamingAssistant 在一帧内尚未被清空，
  // renderItems 会错误地在 displayItems 末尾再追加一份流式气泡，
  // 造成任务完成瞬间 "两份总结同时出现（一份已格式化 + 一份原始未格式化）"。
  // 修复：检测 displayItems 最后一条 assistant 的内容是否已包含流式内容，
  // 已包含则跳过 streaming bubble，避免重复渲染。
  const renderItems = useMemo<ChatDisplayItem[]>(() => {
    // v1.0.324：task_summary 保留在消息流中内联渲染文件变更卡片（紧跟本轮总结，
    // 新任务输入后随消息流上移），不再固定吸附在聊天框底部。
    const sa = activeSession.streamingAssistant;
    const base = activeSession.displayItems;
    // 「折叠完成任务过程」开启时，先折叠已完成轮次；运行中的最新一轮会被
    // 折叠函数跳过，因此流式路径也可安全复用（历史轮次保持折叠、不闪跳）。
    const collapsedBase = collapseCompletedProcesses(
      base,
      agent.isRunning,
      collapseCompletedProcessEnabled,
    );
    if (sa && (sa.content || sa.reasoning)) {
      // 已 flush 到 displayItems → 跳过 streaming bubble
      const saContent = (sa.content || "").trim();
      const saReasoning = (sa.reasoning || "").trim();
      if (saContent || saReasoning) {
        const lastIdx = base.length - 1;
        const last = lastIdx >= 0 ? base[lastIdx] : null;
        if (last && last.type === "assistant") {
          const lastContent = (last.content || "").trim();
          const lastReasoning = (last as any).reasoning || "";
          // 流式内容是已 flush 内容的子串（done 注入 <summary-start> 会加长）
          const contentAlreadyFlushed = saContent.length > 0 && lastContent.includes(saContent.slice(0, Math.min(40, saContent.length))) && lastContent.length >= saContent.length;
          // 与 content 判定对齐：reasoning 流式期持续增长，lastReasoning 是上次
          // flush 的快照；若快照已包含本次新增片段但比它短，说明只是中间片段
          // 重叠（"已 flush" 误判），不应把整条 reasoning 气泡吞掉。
          const reasoningAlreadyFlushed = saReasoning.length > 0 && lastReasoning.includes(saReasoning) && lastReasoning.length >= saReasoning.length;
          if ((saContent && contentAlreadyFlushed) || (saReasoning && reasoningAlreadyFlushed)) {
            return collapsedBase;
          }
        }
      }
      const item: ChatDisplayItem =
        saReasoning.length > 0
          ? { type: "assistant", content: sa.content, reasoning: sa.reasoning }
          : { type: "assistant", content: sa.content };
      return [...collapsedBase, item];
    }
    // sa 为 null/空时直接走折叠后的 base
    return collapsedBase;
  }, [
    activeSession.displayItems,
    activeSession.streamingAssistant?.content,
    activeSession.streamingAssistant?.reasoning,
    agent.isRunning,
    collapseCompletedProcessEnabled,
  ]);

  // 正在执行中的工具（排除参数仍在流式生成的预览卡）：底部等待提示据此显示
  // 「执行命令中... / 执行工具中：...」，避免等待命令执行时误显示「思考中...」。
  const activeRunningTool = useMemo(() => {
    const items = activeSession.displayItems;
    for (let i = items.length - 1; i >= 0; i--) {
      const it = items[i];
      if (it.type === "tool_call" && it.status === "running" && !it.streamingArgs) {
        return it;
      }
    }
    return null;
  }, [activeSession.displayItems]);

  // v1.0.454：Ctrl+. 一键切换所有 process_collapse 的折叠/展开状态。
  // 当前可见的 process_collapse 容器 key 列表（内容派生，跨渲染稳定）。
  const currentProcessKeys = useMemo(
    () =>
      renderItems
        .filter((it) => it.type === "process_collapse")
        .map((it) => getItemId(it, 0)),
    [renderItems],
  );
  const toggleAllProcesses = useCallback(() => {
    setExpandedProcessIds((prev) => {
      if (currentProcessKeys.length === 0) return prev;
      const allExpanded = currentProcessKeys.every((k) => prev.has(k));
      const next = new Set(prev);
      if (allExpanded) {
        // 全部已展开 → 全部收起
        currentProcessKeys.forEach((k) => next.delete(k));
      } else {
        // 否则全部展开
        currentProcessKeys.forEach((k) => next.add(k));
      }
      return next;
    });
  }, [currentProcessKeys]);

  // 全局快捷键 Ctrl+. / Cmd+. ：一键切换全部执行过程的折叠/展开（不在输入框内时生效）
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && (e.key === "." || e.code === "Period")) {
        const el = document.activeElement as HTMLElement | null;
        const typing =
          !!el &&
          (el.tagName === "INPUT" ||
            el.tagName === "TEXTAREA" ||
            el.isContentEditable);
        if (typing) return;
        e.preventDefault();
        toggleAllProcesses();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [toggleAllProcesses]);


  // 跳过了 streaming bubble（返回原 displayItems），streamingIdx 必须为 -1，
  // 否则会错误地把 task_summary / system 行当成正在流式输出。
  // 注意：不能用「renderItems 比 displayItems 长」判断——「折叠完成任务过程」
  // 开启时历史已完成轮次会被折叠缩短，长度比较会失效。合成气泡的充要特征：
  // 末尾 assistant 无 timestamp 且内容/思考与 streamingAssistant 全等。
  const streamingSA = activeSession.streamingAssistant;
  const lastRenderItem = renderItems[renderItems.length - 1];
  const hasStreamingBubble =
    !!streamingSA &&
    !!(streamingSA.content || streamingSA.reasoning) &&
    lastRenderItem?.type === "assistant" &&
    !lastRenderItem.timestamp &&
    lastRenderItem.content === streamingSA.content &&
    ((lastRenderItem as { reasoning?: string }).reasoning ?? "") ===
      (streamingSA.reasoning ?? "");
  const streamingIdx = hasStreamingBubble ? renderItems.length - 1 : -1;

  // v1.0.324：消息流内联文件变更卡片的支撑数据
  // ① summaryIndices：renderItems 中各轮 task_summary 的位置（顺序即轮次序号），
  //    最后一个为"最新一轮"（可交互），其余为历史留痕（只读快照）；
  // ② summarySnapshots：历史卡片首次挂载时拉取并冻结的快照，key=`${sessionId}#${轮次序号}`，
  //    虚拟化卸载重挂不重复拉取、也不随后续任务的文件变化而跳变。
  const summaryIndices = useMemo(() => {
    const out: number[] = [];
    renderItems.forEach((it, i) => {
      if (it.type === "task_summary") out.push(i);
    });
    return out;
  }, [renderItems]);
  const latestSummaryIndex = summaryIndices.length > 0 ? summaryIndices[summaryIndices.length - 1] : -1;
  const [summarySnapshots, setSummarySnapshots] = useState<Record<string, SessionChangesDto>>({});
  // 切换会话时清空快照（轮次序号在新会话中重新计数）
  useEffect(() => {
    setSummarySnapshots({});
  }, [activeSessionId]);
  const cacheSummarySnapshot = useCallback((key: string, snapshot: SessionChangesDto) => {
    setSummarySnapshots((prev) => (prev[key] ? prev : { ...prev, [key]: snapshot }));
  }, []);

  // LLM 自洽纠正：若某个失败的 tool_call 之后（同一次渲染序列中）紧邻的关键重试调用同一工具并成功，
  // 则该失败不显示为醒目错误，而显示为"已重试成功"。取"其后最近的一个同工具调用"判断，避免跨轮误覆盖。
  const retriedToolCalls = useMemo(() => {
    const covered = new Set<string>();
    for (let i = 0; i < renderItems.length; i++) {
      const it = renderItems[i];
      if (it.type !== "tool_call" || it.status !== "error") continue;
      const callId = it.call_id || String(i);
      for (let j = i + 1; j < renderItems.length; j++) {
        const jt = renderItems[j];
        if (jt.type !== "tool_call") continue;
        // 找到其后最近的一次同工具调用
        if (jt.tool_name === it.tool_name) {
          if (jt.status === "success") covered.add(callId);
          break;
        }
      }
    }
    return covered;
  }, [renderItems]);

  // 右侧圆点导航：为每一轮用户消息记录其在 renderItems 中的索引、内容与前 100 字预览。
  // 悬停显示预览（最多 7 行的悬浮标签，可选中文本复制），点击可精准跳转到对应的聊天位置。
  const userMessagePositions = useMemo(() => {
    const positions: { index: number; content: string; preview: string }[] = [];
    renderItems.forEach((item, idx) => {
      if (item.type === "user") {
        const content = item.content;
        positions.push({
          index: idx,
          content,
          preview: content.replace(/\s+/g, " ").trim().slice(0, 100),
        });
      }
    });
    return positions;
  }, [renderItems]);
  // 镜像到 ref：scroller 原生 scroll 监听（挂载时绑定一次）靠它读最新轮次位置
  useEffect(() => {
    userMessagePositionsRef.current = userMessagePositions;
  }, [userMessagePositions]);

  // renderItems 索引 -> 轮次序号（第 N 条用户消息对应第 N 轮，0 基准），用于回退按钮
  const roundIndexByRenderIndex = useMemo(() => {
    const map = new Map<number, number>();
    renderItems.forEach((item, idx) => {
      if (item.type === "user") {
        map.set(idx, map.size);
      }
    });
    return map;
  }, [renderItems]);

  // #8 消息引用跳转：锚点 ID -> renderItems 索引 的映射，供 `#msg-<id>` 定位
  const anchorIndexMap = useMemo(() => {
    const map = new Map<string, number>();
    renderItems.forEach((item, idx) => {
      const anchorId = getMessageAnchorId(item as ChatDisplayItem);
      if (anchorId) map.set(anchorId, idx);
    });
    return map;
  }, [renderItems]);

  // #5 编辑冲突检测：file→edits 追踪，检测同一文件被重复/潜在冲突修改
  const fileEditWarnings = useMemo(
    () => computeFileEditWarnings(renderItems as ChatDisplayItem[]),
    [renderItems]
  );

  // 当前被 `#msg-<id>` 跳转定位到的消息锚点，用于短暂高亮
  const [focusedMsgAnchor, setFocusedMsgAnchor] = useState<string | null>(null);

  // #8：监听 URL hash（如 `window.location.hash === "#msg-u-xxx"`），滚动定位并高亮对应消息。
  // 打开会话后 displayItems 可能尚未加载，因此在 hashchange 与列表变化时都会重新尝试。
  const pendingAnchorRef = useRef<string | null>(null);
  const attemptAnchorJump = useCallback((anchorId: string) => {
    const index = anchorIndexMap.get(anchorId);
    if (index === undefined) return false;
    pendingAnchorRef.current = null;
    setFocusedMsgAnchor(anchorId);
    // 跳转目标若是某轮 user 消息，显式定位到对应圆点（滚离后自动恢复滚动跟随）
    const posIdx = userMessagePositions.findIndex((p) => p.index === index);
    if (posIdx >= 0) {
      explicitDotRef.current = true;
      setActiveDot(posIdx);
    }
    // Virtuoso 虚拟化渲染可能需多帧完成，多次尝试滚动
    [30, 120, 300].forEach((d) => {
      setTimeout(() => { virtuosoRef.current?.scrollToIndex({ index, align: "center" }); }, d);
    });
    // 高亮 2.2s 后淡出
    window.setTimeout(() => setFocusedMsgAnchor((cur) => (cur === anchorId ? null : cur)), 2200);
    return true;
  }, [anchorIndexMap, userMessagePositions]);

  useEffect(() => {
    const parseAndJump = () => {
      const m = /#msg-(.+)$/.exec(window.location.hash);
      const anchorId = m ? decodeURIComponent(m[1]) : null;
      if (!anchorId) {
        pendingAnchorRef.current = null;
        return;
      }
      if (!attemptAnchorJump(anchorId)) {
        pendingAnchorRef.current = anchorId; // 列表尚未就绪，待后续重试
      }
    };
    parseAndJump();
    window.addEventListener("hashchange", parseAndJump);
    return () => window.removeEventListener("hashchange", parseAndJump);
  }, [attemptAnchorJump]);

  // 会话列表加载完成但仍未找到目标时重试一次
  useEffect(() => {
    if (!pendingAnchorRef.current) return;
    const anchorId = pendingAnchorRef.current;
    attemptAnchorJump(anchorId);
  }, [renderItems.length, attemptAnchorJump]);

  // 按提供商分组的模型列表（用于下拉框分组显示）
  const groupedModels = useMemo(() => {
    const groups: {
      provider: string;
      models: string[];
    }[] = [];
    for (const [provider, models] of providerModelsMap) {
      // 过滤掉已不存在的模型（availableModels 是全集的真子集理论上不会出现此情况，但容错处理）
      const validModels = models.filter(m => availableModels.includes(m));
      if (validModels.length === 0) continue;
      groups.push({
        provider,
        models: validModels,
      });
    }
    // 如果没有分组信息（providerModelsMap 为空），回退为单一"全部模型"组
    if (groups.length === 0 && availableModels.length > 0) {
      groups.push({ provider: "全部模型", models: availableModels });
    }
    return groups;
  }, [providerModelsMap, availableModels]);

  // v1.0.536：跨分组同名的**显示标签**集合——裸名显示后，同一模型名出现在多个
  // 提供商分组时必须在选项上补回提供商标识，否则分不清（用户明确要求）。
  // 高亮不受此影响：active 一直按完整 value（provider/model）比较，同名项各自
  // 的 value 不同，绝不互相高亮。
  const ambiguousModelLabels = useMemo(() => {
    const counts = new Map<string, number>();
    for (const group of groupedModels) {
      if (group.provider === "全部模型") continue;
      for (const m of group.models) {
        counts.set(m, (counts.get(m) ?? 0) + 1);
      }
    }
    return new Set([...counts.entries()].filter(([, c]) => c > 1).map(([l]) => l));
  }, [groupedModels]);

  // v1.0.536：选中模型的**显示**口径——分组内剥掉提供商前缀，其余原样显示
  //（目录名自带的上游前缀保留）。仅显示层：selectedModel 的值与
  // 持久化/路由口径（provider/model）不变；找不到归属分组（如历史遗留值）
  // 时原样显示；显示名跨分组同名时补回提供商标识。
  const selectedModelDisplay = useMemo(() => {
    if (!selectedModel || selectedModel === AUTO_MODEL_SELECT) return selectedModel;
    for (const group of groupedModels) {
      if (group.provider === "全部模型") continue;
      for (const m of group.models) {
        if (`${group.provider}/${m}` !== selectedModel) continue;
        return ambiguousModelLabels.has(m) ? `${m}（${group.provider}）` : m;
      }
    }
    return selectedModel;
  }, [selectedModel, groupedModels, ambiguousModelLabels]);

  // 仅在切换会话时重置圆点到最新一轮；流式追加消息不触发，避免圆点乱跳。
  const prevSessionIdRef = useRef<string>("");
  useEffect(() => {
    const sid = activeSession.id;
    if (prevSessionIdRef.current !== sid) {
      prevSessionIdRef.current = sid;
      explicitDotRef.current = false;
      setActiveDot(Math.max(userMessagePositions.length - 1, -1));
    }
    // 仅依赖 session id，不依赖 userMessagePositions（后者流式更新频繁）
  }, [activeSession.id]);

  // 挂载时加载可用模型列表与默认模型
  useEffect(() => {
    const loadModels = async () => {
      // R12-F18: 使用 allSettled 避免单点失败导致模型列表与配置都无法加载
      const [modelsResult, cfgResult, providersResult] = await Promise.allSettled([
        invoke<string[]>("list_available_models"),
        invoke<{ default_model?: string; default_provider?: string }>("get_config"),
        invoke<Array<{ name: string; provider_type: string; model: string; available_models: string[]; is_active: boolean; base_url?: string }>>("list_configured_providers"),
      ]);
      if (!isMountedRef.current) return;
      const models = modelsResult.status === "fulfilled" ? modelsResult.value : [];
      const cfg = cfgResult.status === "fulfilled" ? cfgResult.value : {};
      const providers = providersResult.status === "fulfilled" ? providersResult.value : [];
      if (modelsResult.status === "rejected") {
        console.error("加载模型列表失败:", modelsResult.reason);
      }
      if (cfgResult.status === "rejected") {
        console.error("加载配置失败:", cfgResult.reason);
      }
      if (providersResult.status === "rejected") {
        console.error("加载提供商列表失败:", providersResult.reason);
      }
      setAvailableModels(models);

      // 构建提供商->模型列表映射（用于模型选择下拉框分组显示）
      const mapping = new Map<string, string[]>();
      for (const p of providers) {
        const cleanModels = (p.available_models || []).filter(m => m !== "__sinocode_auto__");
        if (cleanModels.length > 0) {
          mapping.set(p.name, cleanModels);
        } else if (p.model && p.model !== "__sinocode_auto__") {
          mapping.set(p.name, [p.model]);
        }
      }
      setProviderModelsMap(mapping);

      // 选项值统一为 `provider/model`（区分不同提供商的同名模型，后端按前缀精确路由）；
      // 该映射用于把持久化值解析回所属提供商
      const qualifiedProvider = new Map<string, string>();
      for (const [p, pModels] of mapping) {
        for (const m of pModels) qualifiedProvider.set(`${p}/${m}`, p);
      }

      // 仅当默认模型存在于可用列表中时才选中，否则清空
      let initialModel = "";
      let initialProvider = "";
      if (cfg.default_model === AUTO_MODEL_SELECT) {
        // 用户选择了"让AI自行选择"，保留该值
        initialModel = AUTO_MODEL_SELECT;
      } else if (cfg.default_model && qualifiedProvider.has(cfg.default_model)) {
        // 新格式：值自带提供商前缀，直接采用
        initialModel = cfg.default_model;
        initialProvider = qualifiedProvider.get(cfg.default_model) ?? "";
      } else if (cfg.default_model && models.includes(cfg.default_model)) {
        // 旧格式裸模型名：按持久化的 default_provider 优先定位归属，并升级为
        // 带前缀的新格式，路由不再依赖提供商注册顺序
        initialModel = cfg.default_model;
        const preferred = cfg.default_provider;
        if (preferred && (mapping.get(preferred)?.includes(initialModel) ?? false)) {
          initialProvider = preferred;
        } else {
          for (const [provider, pModels] of mapping) {
            if (pModels.includes(initialModel)) { initialProvider = provider; break; }
          }
        }
        if (initialProvider) initialModel = `${initialProvider}/${initialModel}`;
      } else if (models.length > 0) {
        // 未持久化默认模型：选第一个可用模型，归属到第一个包含它的提供商
        const bare = models[0];
        for (const [provider, pModels] of mapping) {
          if (pModels.includes(bare)) { initialProvider = provider; break; }
        }
        initialModel = initialProvider ? `${initialProvider}/${bare}` : bare;
      }
      setSelectedModel(initialModel);
      onModelChange?.(initialModel);
    };
    loadModels();

    // v1.0.647：回显思考强度档位（与模型加载同一挂载期读取一次）；v1.0.650 增 xhigh。
    // 用 Promise.resolve 包裹：单测里 invoke 被 mock 成返回普通值（非 Promise），
    // 直接 .then 会崩（与 loadModels 用 Promise.allSettled 的防御口径一致）。
    Promise.resolve(
      invoke<string>("get_thinking_strength")
    )
      .then((v) => {
        if (v === "off" || v === "auto" || v === "low" || v === "medium" || v === "high" || v === "xhigh") {
          setThinkingStrength(v);
        }
      })
      .catch(() => {});

    // 监听配置变更事件，重新加载模型列表（Settings保存后触发）
    const handler = () => loadModels();
    window.addEventListener("config-changed", handler);
    return () => window.removeEventListener("config-changed", handler);
  }, []);

  // 把选中值同时落到 UI 与配置（default_model + 归属 provider）。下拉点击与
  // /model 共用这一条路径；后端一次原子落盘，绝不并行写两个 set_config。
  const applyModelSelection = useCallback(
    (value: string, provider: string) => {
      setSelectedModel(value);
      setModelDropdownOpen(false);
      onModelChange?.(value);
      if (!provider || value === AUTO_MODEL_SELECT) {
        invoke("set_config", { key: "default_model", value }).catch((e) => {
          console.error("持久化默认模型失败:", e);
          toast("error", `设置默认模型失败：${String(e)}`, 4000);
        });
        return;
      }
      const bare = value.startsWith(`${provider}/`)
        ? value.slice(provider.length + 1)
        : value;
      Promise.resolve(invoke("select_model_provider", { provider, model: bare }))
        .then(() => window.dispatchEvent(new CustomEvent("config-changed")))
        .catch((e) => {
          console.error("持久化模型与分组失败:", e);
          toast("error", `设置默认模型失败：${String(e)}`, 4000);
        });
    },
    [onModelChange]
  );

  // /model 的参数 → 下拉的选项值（`provider/model`）。名字存在性已由后端核对，
  // 这里只把它翻译成前端自己的取值口径；同名跨提供商时取第一个包含它的提供商，
  // 与启动时恢复默认模型的规则一致。
  const resolveModelChoice = useCallback(
    (raw: string): { value: string; provider: string } | null => {
      if (raw === AUTO_MODEL_SELECT) return { value: raw, provider: "" };
      // 只把第一段精确等于已配置分组名的斜杠串解释为限定值；
      // `baidu/ernie-...` 这类上游前缀必须留给分组目录去匹配。
      const slash = raw.indexOf("/");
      if (slash > 0) {
        const provider = raw.slice(0, slash);
        const bare = raw.slice(slash + 1);
        if (providerModelsMap.has(provider) && providerModelsMap.get(provider)?.includes(bare)) return { value: raw, provider };
      }
      for (const [provider, models] of providerModelsMap) {
        if (models.includes(raw)) return { value: `${provider}/${raw}`, provider };
      }
      if (availableModels.includes(raw)) return { value: raw, provider: "" };
      return null;
    },
    [providerModelsMap, availableModels]
  );

  // /find：在当前对话的用户/助手正文里找关键词，命中即复用锚点跳转（居中滚动 +
  // 高亮 2.2s），与右侧圆点导航同一套定位机制。
  const findInConversation = useCallback(
    (keyword: string) => {
      const needle = keyword.toLowerCase();
      const matches = activeSession.displayItems.filter(
        (it) =>
          (it.type === "user" || it.type === "assistant") &&
          it.content.toLowerCase().includes(needle)
      );
      if (matches.length === 0) {
        toast("info", `当前对话里没有包含「${keyword}」的消息。`, 3000);
        return;
      }
      const anchorId = getMessageAnchorId(matches[0]);
      if (!anchorId || !attemptAnchorJump(anchorId)) {
        toast("info", `找到 ${matches.length} 条包含「${keyword}」的消息，但暂时无法定位。`, 3000);
        return;
      }
      toast("info", `命中 ${matches.length} 条，已跳到第一条：${keyword}`, 3000);
    },
    [activeSession.displayItems, attemptAnchorJump]
  );

  // `/copy`：剪贴板 API 只在 WebView 里有，正文也是前端渲染的那份，所以后端把动作
  // 送过来、这里找当前会话最后一条助手回复。
  const copyLastReply = useCallback(async () => {
    const items = activeSession.displayItems;
    for (let i = items.length - 1; i >= 0; i--) {
      const item = items[i];
      if (item.type !== "assistant" || !item.content.trim()) continue;
      try {
        await navigator.clipboard.writeText(item.content);
        toast("info", `已复制最近一条助手回复（${item.content.length} 字符）。`, 2500);
      } catch {
        toast("error", "复制失败：界面拒绝了剪贴板访问。", 3000);
      }
      return;
    }
    toast("info", "当前对话里还没有可复制的助手回复。", 2500);
  }, [activeSession.displayItems]);

  // 关键修复：监听项目根目录变更，自动重置会话状态
  // 当用户在 Settings 或 FileTree 中切换项目后，后端已重置 session_id 和消息历史，
  // 这里同步清空前端 UI 的会话列表和事件缓存，避免旧会话内容残留
  useEffect(() => {
    let mounted = true;
    let lastRoot = localStorage.getItem("sinocode:lastProjectRoot") || "";
    const checkAndResetOnProjectChange = async () => {
      if (!mounted) return;
      try {
        const cfg = await invoke<{ project_root?: string }>("get_config");
        if (!mounted) return;
        const currentRoot = cfg.project_root || "";
        if (currentRoot !== lastRoot) {
          // 项目根目录已变更，清空前端会话 UI
          lastRoot = currentRoot;
          localStorage.setItem("sinocode:lastProjectRoot", currentRoot);
          // 清空会话列表和事件
          setSessions([{
            id: "default",
            title: t("chat.new_session"),
            displayItems: [],
            streamingAssistant: null,
            isLoading: false,
          }]);
          setActiveSessionId("default");
          agentRef.current.clearEvents();
          // 换了项目等于换了会话集合：旧的会话级 Ctx 全部作废，当前空白会话从 0% 开始。
          sessionContextRef.current.clear();
          agentRef.current.setContextUsage(0);
          agentRef.current.setContextCapacity(null);
          processedEventCountRef.current = 0;
          runningSessionIdRef.current = null;
          defaultTabBackendSessionIdRef.current = null;
          sessionEventsRef.current.clear();
          setToolCallDecisions(new Map());
          console.log("[ChatPanel] 检测到项目根目录变更，已重置会话状态:", currentRoot);
        }
      } catch (e) {
        console.error("检测项目根目录变更失败:", e);
      }
    };
    // 首次挂载时记录当前 project_root
    checkAndResetOnProjectChange();
    // 监听 config-changed 事件进行后续检测
    const configHandler = () => checkAndResetOnProjectChange();
    window.addEventListener("config-changed", configHandler);
    return () => {
      mounted = false;
      window.removeEventListener("config-changed", configHandler);
    };
    // agent 经 agentRef 镜像访问，仅挂载时执行一次；t 为稳定引用。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 监听"添加到对话"事件（FileTree 右键菜单触发），在输入框追加 @file 引用
  useEffect(() => {
    const handler = (e: Event) => {
      const path = (e as CustomEvent<string>).detail;
      if (!path) return;
      const ref = `@file:${path} `;
      setInput((prev) => {
        // 输入框为空直接追加；已有内容则在末尾补一个空格（若需要）后追加
        if (prev.length === 0) return ref;
        const sep = /\s$/.test(prev) ? "" : " ";
        return prev + sep + ref;
      });
      // 异步聚焦并把光标移到末尾
      setTimeout(() => {
        if (textareaRef.current) {
          const len = textareaRef.current.value.length;
          textareaRef.current.selectionStart = len;
          textareaRef.current.selectionEnd = len;
          textareaRef.current.focus();
        }
      }, 0);
    };
    window.addEventListener("add-file-to-conversation", handler);
    return () => window.removeEventListener("add-file-to-conversation", handler);
  }, []);

  // 从事件流恢复任务进度（任务进度清单数据源）：
  // 取最后一个 task_steps 事件，恢复步骤清单与完成数；
  // 同理取最后一个 goal_updated 事件恢复目标快照（null condition = 已清除）
  const restoreTaskStepsFromEvents = useCallback(
    (events: AgentStreamEvent[]) => {
      const lastTaskSteps = [...events].reverse().find((e) => e.type === "task_steps");
      if (lastTaskSteps && Array.isArray(lastTaskSteps.steps)) {
        agent.setTaskSteps({
          steps: lastTaskSteps.steps,
          current: lastTaskSteps.current ?? 0,
        });
      }
      const lastGoalUpdated = [...events].reverse().find((e) => e.type === "goal_updated");
      if (lastGoalUpdated) {
        agent.setGoal(snapshotFromGoalEvent(lastGoalUpdated));
      }
    },
    [agent]
  );

  // 将从历史恢复的会话加载到当前 ChatPanel
  // 抽出为可复用回调：既响应 loadedSession（启动/外部导航），也供对话历史下拉使用
  const applyLoadedSession = useCallback(
    async (session: SessionDetail, skipResume = false) => {
      const events = (session.events || []) as AgentStreamEvent[];
      // 保存原始事件流用于后续回放
      if (events.length > 0) {
        sessionEventsRef.current.set(session.id, events);
      } else {
        sessionEventsRef.current.delete(session.id);
      }
      let displayItems: ChatDisplayItem[];
      if (events.length > 0) {
        displayItems = rebuildDisplayItemsFromEvents(events);
      } else {
        displayItems = displayItemsFromMessages(session.messages || []);
      }
      // timed ask_user：跨进程投影出的待回答问题在 /resume 后仍可回答，
      // 且不再有前台倒计时（continued 语义）。
      displayItems = mergePendingQuestions(displayItems, session.pendingQuestions);
      // 恢复已回答的 ask_user：后端投影只保留「待回答」问题，历史中不在投影里的
      // ask_user 卡片即已 settled（用户已回答/失败）。answeredAskUserIds 是内存态，
      // 重开会话后为空，若不恢复，历史卡片按钮可再次点击重复提交。
      if (session.pendingQuestions) {
        const pendingIds = new Set(session.pendingQuestions.map((q) => q.call_id));
        const answeredIds: string[] = [];
        for (const it of displayItems) {
          if (it.type === "ask_user" && !pendingIds.has(it.call_id)) {
            answeredIds.push(it.call_id);
          }
        }
        if (answeredIds.length > 0) {
          setAnsweredAskUserIds((prev) => {
            const next = new Set(prev);
            for (const id of answeredIds) next.add(id);
            return next;
          });
        }
      }
      // v1.0.404：历史消息时间回填。事件重建只透传后端 created_at 真实时间，
      // 缺失（旧会话事件）时为 undefined；本回填仅给缺失项从持久化 messages
      // （timestamp_secs 已映射为真实 RFC3339）补时间，已有事件真实 created_at
      // 的项绝不覆盖（压缩后 messages 与事件项错配，旧实现无条件覆盖曾导致重启后
      // 所有消息时间塌缩成会话创建/打开时间）；fallbackTs=会话创建时间，保证
      // 补不到时也落到跨重开稳定的固定时间，而非"重开时刻"。两条分支均可安全套用。
      displayItems = backfillOriginalTimestamps(
        displayItems,
        session.messages || [],
        session.createdAt
      );

      setSessions((prev) => {
        const existing = prev.find((s) => s.id === session.id);
        if (existing) {
          return prev.map((s) =>
            s.id === session.id
              ? { ...s, displayItems, streamingAssistant: null, isLoading: false, title: session.title || s.title }
              // 切换会话时清掉其他会话残留的 streaming/loading 状态，
              // 防止切回旧会话时显示陈旧的流式态或永久旋转的 spinner
              : { ...s, streamingAssistant: null, isLoading: false }
          );
        }
        // 仅当本地只有一个空的初始会话（启动时默认的空白 D1）时，
        // 用加载到的会话替换它，而不是新增标签——
        // 保证启动时与上次关闭一致，避免"空白 D1 + 历史变 D2"的错误。
        const onlyEmptyDefault =
          prev.length === 1 &&
          prev[0].id === "default" &&
          prev[0].displayItems.length === 0;
        const loadedTab: ChatSession = {
          id: session.id,
          title: session.title || t("chat.restored_session"),
          displayItems,
          streamingAssistant: null,
          isLoading: false,
        };
        if (onlyEmptyDefault) {
          return [loadedTab];
        }
        return [
          ...prev.map((s) => ({ ...s, streamingAssistant: null, isLoading: false })),
          loadedTab,
        ];
      });
      setActiveSessionId(session.id);
      agent.clearEvents();
      // 后端 resume 会 abort 正在运行的回合，但被 abort 的回合不会补发
      // done/error 事件，isRunning 会永远停在 true（spinner 永转、输入被锁）。
      // 载入历史即代表当前回合已被放弃，这里同步复位运行态。
      agent.resetRunning();
      // 恢复会话的 tokenCount（Tokens 展示）
      if (session.tokenCount !== undefined) {
        agent.setTokenCount(session.tokenCount);
      }
      // 恢复该会话自己的 Ctx：优先取持久化事件流里最后一次 inference_complete
      // 的后端权威占用（压缩/长会话下比消息估算准确）；旧会话没有该字段时，
      // 才退回按消息 tokenCount / 容量估算。恢复后写入会话级缓存，
      // 之后切走再切回都显示同一个值。
      {
        const fromEvents = lastContextUsageFromEvents(events);
        if (fromEvents) {
          rememberSessionContext(session.id, fromEvents);
        } else if (session.tokenCount !== undefined && session.tokenCount > 0) {
          const capacity = agent.contextCapacity ?? 300000;
          if (capacity > 0) {
            rememberSessionContext(session.id, {
              ratio: Math.min(1, session.tokenCount / capacity),
              capacity,
            });
          }
        }
        applySessionContext(session.id);
      }
      // 从历史事件恢复任务步骤（任务进度清单数据源）：
      // 会话持久化时 task_steps 事件已入库，取最后一个恢复步骤清单与完成数
      restoreTaskStepsFromEvents(events);
      // 恢复该会话持久化的中断提示（clearEvents 会重置 interruptReason）
      if (session.interruptReason) {
        agent.setInterruptReason(session.interruptReason);
      }
      processedEventCountRef.current = 0;
      runningSessionIdRef.current = null;
      toolCallIndexRef.current = new Map();
      setToolCallDecisions(new Map());
      // 停止任何正在进行的回放
      if (replayTimerRef.current) {
        clearTimeout(replayTimerRef.current);
        replayTimerRef.current = null;
      }
      setReplay(null);
      // 清理 DEV mock 注入定时器：旧会话若在 mock 流式注入中，切换后定时器
      // 会继续往新会话注入事件，导致显示混乱与卡顿。
      if (mockInjectionTimerRef.current) {
        clearInterval(mockInjectionTimerRef.current);
        mockInjectionTimerRef.current = null;
      }

      // 通知后端恢复会话（skipResume=true 时跳过，用于批量恢复多个标签页）
      if (!skipResume) {
        try {
          const resumeResult = await invoke<{
            tokenCount: number;
            iterationCount?: number;
            toolCallDecisions?: Record<string, string>;
          }>("resume_session", { sessionId: session.id });
          if (latestLoadSessionIdRef.current !== session.id) return;
          if (!isMountedRef.current) return;

          // v1.0.159: 使用后端返回的 tokenCount 更新前端状态（Tokens 展示）。
          // Ctx 不再用 tokenCount 覆盖：那只是整段历史的累计估算，会把上面从
          // inference_complete 恢复的真实上下文占用改成一个偏大的近似值。
          if (resumeResult?.tokenCount !== undefined && resumeResult.tokenCount > 0) {
            agent.setTokenCount(resumeResult.tokenCount);
          }

          // R21-FIX-004: 恢复 iterationCount 到状态栏
          if (typeof resumeResult?.iterationCount === "number" && resumeResult.iterationCount > 0) {
            agent.setCurrentIteration(resumeResult.iterationCount);
          }

          // R21-FIX-001: 恢复 toolCallDecisions（accept/reject 状态）
          if (resumeResult?.toolCallDecisions && Object.keys(resumeResult.toolCallDecisions).length > 0) {
            const decisionsMap = new Map<string, "accepted" | "rejected">();
            for (const [callId, decision] of Object.entries(resumeResult.toolCallDecisions)) {
              if (decision === "accepted" || decision === "rejected") {
                decisionsMap.set(callId, decision);
              }
            }
            setToolCallDecisions(decisionsMap);
          }
        } catch (e) {
          if (latestLoadSessionIdRef.current !== session.id) return;
          if (!isMountedRef.current) return;
          console.error("恢复会话失败:", e);
          toast("error", `${t("chat.session.resume_failed")}: ${e}`);
        }
      }

      // 必须在异步操作完成后才通知 Layout 清空 loadedSession
      if (!skipResume) {
        onSessionLoaded?.();
      }
    },
    [agent, t, onSessionLoaded]
  );

  useEffect(() => {
    if (!loadedSession) return;

    const sessionId = loadedSession.id;
    latestLoadSessionIdRef.current = sessionId;

    // 如果当前已经是该会话且已存在于本地状态，避免重复清空事件和重置状态。
    // 这能防止文件树刷新、面板重渲染等无关操作意外清除当前聊天记录。
    if (activeSessionId === sessionId) {
      onSessionLoaded?.();
      return;
    }

    applyLoadedSession(loadedSession);
  }, [loadedSession, onSessionLoaded, activeSessionId, applyLoadedSession]);

  // R-FIX-2026-10-12：/rewind 斜杠命令回滚后，重载当前会话使对话视图
  // 与回退后的历史/文件状态保持一致（复用回退按钮同一套加载逻辑）。
  useEffect(() => {
    let disposed = false;
    let un: UnlistenFn | null = null;
    (async () => {
      try {
        const fn = await listen("reload-active-session", async () => {
          if (disposed || !isMountedRef.current || agent.isRunning) return;
          try {
            const detail = await invoke<SessionDetail>("get_session", { id: activeSessionId });
            if (disposed || !isMountedRef.current) return;
            latestLoadSessionIdRef.current = activeSessionId;
            await applyLoadedSession(detail);
          } catch (e) {
            console.error("重载当前会话失败:", e);
          }
        });
        if (disposed) {
          fn();
        } else {
          un = fn;
        }
      } catch {
        // 监听失败静默（非关键路径）
      }
    })();
    return () => {
      disposed = true;
      un?.();
    };
  }, [activeSessionId, applyLoadedSession, agent.isRunning]);

  // 启动时恢复上次关闭时打开的会话标签页（从 localStorage 读取持久化 ID）
  // 仅恢复非当前会话的标签页，当前会话由 loadedSession 的 useEffect 处理
  useEffect(() => {
    let cancelled = false;
    const doRestore = async () => {
      try {
        let openIds: string[];
        try {
          const raw = localStorage.getItem(OPEN_SESSIONS_KEY);
          openIds = raw ? JSON.parse(raw) : [];
        } catch {
          return;
        }
        if (openIds.length === 0) return;

        // 当前会话由 loadedSession 处理，跳过它（避免重复加载）
        const currentId = loadedSession?.id;
        const toRestore = currentId
          ? openIds.filter((id) => id !== currentId)
          : openIds;

        for (const id of toRestore) {
          if (cancelled) return;
          try {
            const detail = await invoke<SessionDetail>("get_session", { id });
            if (cancelled) return;
            await applyLoadedSession(detail, true);
          } catch {
            // 会话可能已被删除，忽略
          }
        }
        if (cancelled) return;

        // 恢复标签顺序：localStorage 里保存的 openIds 顺序就是用户关闭前的标签顺序。
        // 当前会话（loadedSession，通常是最近活跃的最后一个标签）由上面的 effect
        // 先加载，如果把其余标签依次 append，它就会被挤到 D2，最新的会话看起来
        // 反而比 D1 还旧。这里按保存列表重排一次，未保存的新标签保持相对顺序排尾。
        const rank = new Map(openIds.map((id, idx) => [id, idx]));
        setSessions((prev) =>
          prev
            .map((session, idx) => ({ session, idx }))
            .sort((a, b) => {
              const ra = rank.get(a.session.id) ?? Number.MAX_SAFE_INTEGER;
              const rb = rank.get(b.session.id) ?? Number.MAX_SAFE_INTEGER;
              return ra === rb ? a.idx - b.idx : ra - rb;
            })
            .map(({ session }) => session)
        );
        // 启动时仍停在旧的活动标签（最后活跃会话），不因恢复顺序漂移。
        // 批量恢复时每个标签都会短暂成为 active，Ctx 会被最后一个恢复的标签覆盖；
        // 这里把 Ctx 显式切回真正的活动标签（同一次批处理里 setActiveSessionId
        // 可能不产生新的提交，不能只依赖 [activeSessionId] 的 effect 兜底）。
        if (currentId) {
          setActiveSessionId(currentId);
          applySessionContext(currentId);
        }
      } finally {
        // 恢复结束（含无数据/失败）后才允许持久化，否则会把刚读到的列表清空
        openSessionsRestoredRef.current = true;
      }
    };
    doRestore();
    return () => { cancelled = true; };
    // 只执行一次，loadedSession 稳定后触发
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 加载对话历史列表（用于第二行右侧的历史下拉）
  const loadHistory = useCallback(async () => {
    setHistoryLoading(true);
    try {
      const list = await invoke<SessionMetadata[]>("list_sessions");
      if (!isMountedRef.current) return;
      setHistorySessions(list);
    } catch (e) {
      console.error("加载对话历史失败:", e);
      if (isMountedRef.current) toast("error", `${t("chat.history.load_failed")}: ${e}`);
    } finally {
      if (isMountedRef.current) setHistoryLoading(false);
    }
  }, [t]);

  // 把指定会话载入聊天窗口。历史下拉与 /resume 的后端分发共用这条路径，
  // 避免两处各自维护「运行中不能切会话」的规则。
  const loadSessionById = useCallback(
    async (id: string) => {
      // 运行中不允许载入：后端 resume 会 abort 当前回合，但不会补发
      // done/快照事件，前端 isRunning 永远保持 true（spinner 永久旋转、
      // 输入被锁、本轮输出直接丢失）。先让用户停止当前运行。
      if (agent.isRunning) {
        toast("warning", t("chat.history.running_blocked"));
        return;
      }
      try {
        const detail = await invoke<SessionDetail>("get_session", { id });
        if (!isMountedRef.current) return;
        latestLoadSessionIdRef.current = id;
        await applyLoadedSession(detail);
      } catch (e) {
        console.error("加载会话详情失败:", e);
        if (isMountedRef.current) toast("error", `${t("chat.session.resume_failed")}: ${e}`);
      }
    },
    [applyLoadedSession, t, agent.isRunning]
  );

  // /resume 从后端事件里进来，用 ref 持有最新实现，监听器只注册一次
  const loadSessionByIdRef = useRef(loadSessionById);
  loadSessionByIdRef.current = loadSessionById;

  // 从历史下拉中选择会话：拉取详情并加载到当前聊天窗口
  const handleLoadFromHistory = useCallback(
    async (meta: SessionMetadata) => {
      setHistoryOpen(false);
      await loadSessionById(meta.id);
    },
    [loadSessionById]
  );

  // 点击历史下拉外部时关闭下拉
  useEffect(() => {
    if (!historyOpen) return;
    const onDocClick = (e: MouseEvent) => {
      if (historyRef.current && !historyRef.current.contains(e.target as Node)) {
        setHistoryOpen(false);
      }
    };
    document.addEventListener("mousedown", onDocClick);
    return () => document.removeEventListener("mousedown", onDocClick);
  }, [historyOpen]);

  // 历史下拉按项目分组：后端已按项目隔离，这里只是把「当前项目」的
  // 会话按 folder 折叠展示（一般只有一组），旧会话无 projectFolder 时
  // 归入「未知项目」，避免直接平铺成一长串。
  const groupedHistorySessions = useMemo(() => {
    const groups: { label: string; sessions: SessionMetadata[] }[] = [];
    const index = new Map<string, number>();
    for (const meta of historySessions) {
      const raw = meta.projectFolder ?? "未知项目";
      const key = raw.toLowerCase();
      const position = index.get(key);
      if (position !== undefined) {
        groups[position].sessions.push(meta);
      } else {
        index.set(key, groups.length);
        groups.push({ label: raw, sessions: [meta] });
      }
    }
    return groups;
  }, [historySessions]);

  // R4.3g: 切换会话时保存旧会话输入草稿，恢复新会话草稿
  // R16-DEEP-032: 持久化到 localStorage，组件卸载（切换到仪表盘等）也不丢失
  // 组件挂载时从 localStorage 恢复草稿 Map
  useEffect(() => {
    inputDraftsRef.current = readInputDrafts();
    // 恢复当前会话的草稿。必须在 sessions/activeSessionId 初始化之前不覆盖
    // 已有内容：只在输入框还是空的时候回填，避免与「启动恢复历史会话」竞争。
    const draft = inputDraftsRef.current.get(activeSessionId) ?? "";
    if (draft) setInput((prev) => prev || draft);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 输入变化时实时保存草稿；会话切换时先把旧会话的输入写回旧 ID，再恢复新 ID 的草稿。
  // 必须放在同一个 effect 里：拆成两个时保存 effect 会先于恢复执行，把旧会话的
  // 输入写到新会话 ID 下，造成草稿串台。
  useEffect(() => {
    const prevId = prevActiveSessionIdRef.current;
    if (prevId !== activeSessionId) {
      saveInputDraft(inputDraftsRef.current, prevId, input);
      const draft = inputDraftsRef.current.get(activeSessionId) ?? "";
      setInput(draft);
      prevActiveSessionIdRef.current = activeSessionId;
    } else {
      saveInputDraft(inputDraftsRef.current, activeSessionId, input);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [input, activeSessionId]);

  // 组件卸载时也立即落盘（切换到仪表盘等面板会卸载聊天面板，不等防抖）
  useEffect(() => {
    return () => {
      flushInputDrafts();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 输入框高度自动感知：内容行数 > 4 行自动展开，< 4 行自动收起，
  // == 4 行保持不变。覆盖键入、粘贴、历史浏览、草稿恢复等所有 setInput 路径；
  // 发送后 setInput("") 会回到 1 行，因此也会自动收起。
  useEffect(() => {
    const lines = input.split("\n").length;
    if (lines > INPUT_AUTO_EXPAND_LINE_THRESHOLD) {
      setInputExpanded(true);
    } else if (lines < INPUT_AUTO_EXPAND_LINE_THRESHOLD) {
      setInputExpanded(false);
    }
  }, [input]);

  // 发布「聊天内容区上边缘」给右上角任务进度条（utils/chatAnchor.ts）。
  // 位置依赖多种布局变化：会话标签行高度、对话名行、回放进度条出现/消失、
  // 右侧面板折叠、窗口缩放/DPI 变化。元素自身的 ResizeObserver 覆盖高度变化，
  // window resize 覆盖等比缩放；两者都只是「重新量一次 top」。
  useEffect(() => {
    const el = chatAreaRef.current;
    if (!el) return;

    const publish = () => {
      const rect = el.getBoundingClientRect();
      // display:none / 面板被隐藏时 rect 退化为全 0，setChatAreaTop 会忽略，
      // 保留上一次的有效值（否则卡片会跳到标题栏下方盖住菜单）。
      setChatAreaTop(rect.height > 0 ? rect.top : null);
    };

    publish();
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(publish) : null;
    ro?.observe(el);
    window.addEventListener("resize", publish);
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", publish);
    };
  }, []);

  // 会话切换/加载时自动滚动到底部
  // 使用 ref 标记 + 多次延迟尝试，确保 Virtuoso 完成渲染后再滚动
  const needsScrollToBottomRef = useRef(false);
  useEffect(() => {
    if (activeSession.displayItems.length > 0) {
      needsScrollToBottomRef.current = true;
    }
  }, [activeSessionId]);

  useEffect(() => {
    if (!needsScrollToBottomRef.current || activeSession.displayItems.length === 0) return;
    needsScrollToBottomRef.current = false;
    const idx = activeSession.displayItems.length - 1;
    // 多次尝试：Virtuoso 虚拟化渲染可能需要多帧才能完成
    // R7-FIX-005: 捕获 timeout ID 并在 cleanup 中清除，防止组件卸载后触发
    const timers: ReturnType<typeof setTimeout>[] = [];
    const scroll = (delay: number) => {
      timers.push(setTimeout(() => {
        // 程序定位：打开免疫窗口，scroll 事件不被误记为用户惯性滚动
        programmaticFollowUntilRef.current = Date.now() + 150;
        virtuosoRef.current?.scrollToIndex({ index: idx, behavior: "auto" });
      }, delay));
    };
    scroll(50);
    scroll(200);
    return () => timers.forEach(clearTimeout);
  }, [activeSession.displayItems.length, activeSessionId]);

  // 将 useAgent 的事件流分发到当前正在运行的会话
  useEffect(() => {
    // R8.3b: 考虑 useAgent events 截断导致的 droppedEventCount 偏移
    // events 数组最多保留 2000 条，旧事件被丢弃时 droppedEventCount 累加
    // 绝对位置 = 数组索引 + droppedEventCount
    const absoluteLength = agent.events.length + agent.droppedEventCount;
    if (absoluteLength <= processedEventCountRef.current) return;

    // slice 起点 = 已处理的绝对位置 - droppedEventCount（转换为数组索引）
    const sliceStart = Math.max(0, processedEventCountRef.current - agent.droppedEventCount);
    const newEvents = agent.events.slice(sliceStart);
    processedEventCountRef.current = absoluteLength;

    const targetSessionId = runningSessionIdRef.current || activeSessionId;
    if (!targetSessionId) return;

    // 缓存实时事件到 sessionEventsRef：切换标签/回放时恢复任务进度（任务进度清单数据源）。
    // 仅缓存运行中会话的事件；从历史加载的会话已由 applyLoadedSession 写入完整事件流。
    // 设上限防止长任务事件无限增长导致内存膨胀（冻结诱因之一）。
    const MAX_CACHED_EVENTS = 5000;
    const existingCached = sessionEventsRef.current.get(targetSessionId) || [];
    const mergedCached = [...existingCached, ...newEvents];
    sessionEventsRef.current.set(
      targetSessionId,
      mergedCached.length > MAX_CACHED_EVENTS
        ? mergedCached.slice(-MAX_CACHED_EVENTS)
        : mergedCached
    );

    // 记下本会话最新的 Ctx（含后台运行、用户已切走的情况）：切回该标签时按它恢复。
    const ctxUpdate = lastContextUsageFromEvents(newEvents);
    if (ctxUpdate) {
      rememberSessionContext(targetSessionId, ctxUpdate);
      // 运行中切到别的标签时，后台会话的推理不能改写当前标签的 Ctx：
      // useAgent 会把最新 ratio 写进共享状态，这里按当前标签自己的记录覆盖回去。
      if (targetSessionId !== activeSessionId) {
        const activeCtx = sessionContextRef.current.get(activeSessionId);
        agent.setContextUsage(activeCtx ? activeCtx.ratio : 0);
        if (activeCtx?.capacity != null) agent.setContextCapacity(activeCtx.capacity);
      }
    }

    setSessions((prev) =>
      prev.map((session) => {
        if (session.id !== targetSessionId) return session;
        const result = appendEvents(
          session.displayItems,
          session.streamingAssistant,
          toolCallIndexRef.current,
          newEvents,
          {
            total_input_tokens: agent.inputTokenCount,
            total_output_tokens: agent.outputTokenCount,
            cache_read_input_tokens: agent.cacheReadTokenCount,
            total_cost_usd: agent.cost,
            tool_call_count: agent.toolCallCount,
            iteration_count: agent.currentIteration,
          }
        );
        return {
          ...session,
          displayItems: result.items,
          streamingAssistant: result.streaming,
          isLoading: agent.isRunning,
        };
      })
    );

    // Agent 完成时清理 runningSessionIdRef
    if (!agent.isRunning) {
      runningSessionIdRef.current = null;
    }
  }, [agent.events, agent.droppedEventCount, agent.isRunning, activeSessionId]);

  // 独立处理 isRunning 从 true 变为 false 时的状态清理。
  //
  // 背景：上一 effect（agent.events 驱动）只在收到新事件时才 appendEvents；一旦本轮
  // 以 done 之外的方式收尾（后端 Error 只发 SessionStats 不发 Done、用户中止、超时自动
  // 重置、rAF 批量边界、Tauri drain 模式 2 秒超时竞态等），或 done 事件虽到达却因竞态
  // 未被上一 effect 正常注入，就会出现「任务总结未格式化 + 本轮 token 统计缺失」。
  //
  // 本 effect 采用 running→done 迁移检测，对真正结束的那一轮进行【确定性收官】：
  //   - 把残留的流式内容冲刷为正式消息（复用 alreadyFlushed 防重复，避免与 done 分支重复）；
  //   - 无条件调用 finalizeFinishedTurn，保证最后一个助手消息被格式化（注入 <summary-start>）
  //     且本轮 token 统计行始终可见。
  // 因此无论 done/SessionStats 事件是否已正确处理，收尾必定发生；finalizeFinishedTurn 的
  // 内建去重守卫使它在 done 已正确处理时是纯 no-op，不会重复注入。
  const prevRunningRef = useRef(agent.isRunning);
  useEffect(() => {
    const wasRunning = prevRunningRef.current;
    prevRunningRef.current = agent.isRunning;
    // 仅在「曾经运行 → 现在结束」的迁移时收尾；挂载/会话加载时 isRunning 恒为 false，不处理。
    if (!wasRunning || agent.isRunning) return;

    const runId = runningSessionIdRef.current || activeSessionId;
    const fallbackStats = {
      total_input_tokens: agent.inputTokenCount,
      total_output_tokens: agent.outputTokenCount,
      cache_read_input_tokens: agent.cacheReadTokenCount,
      total_cost_usd: agent.cost,
      tool_call_count: agent.toolCallCount,
      iteration_count: agent.currentIteration,
    };
    setSessions((prev) =>
      prev.map((session) => {
        // 只收官本轮实际运行的会话；其他会话保持原样。
        if (session.id !== runId) return session;
        const sa = session.streamingAssistant;
        let nextItems = session.displayItems;
        if (sa && (sa.content || sa.reasoning)) {
          // R1.0.246：防重复 flush（done 事件已在 appendEvents 里 flush）
          // 检查 displayItems 末尾是否已包含相同流式内容
          const saContent = (sa.content || "").trim();
          const saReasoning = (sa.reasoning || "").trim();
          const lastIdx = session.displayItems.length - 1;
          const last = lastIdx >= 0 ? session.displayItems[lastIdx] : null;
          let alreadyFlushed = false;
          if (last && last.type === "assistant") {
            const lastContent = (last.content || "").trim();
            const lastReasoning = (last as any).reasoning || "";
            if (saContent.length > 0 && lastContent.includes(saContent.slice(0, Math.min(40, saContent.length))) && lastContent.length >= saContent.length) {
              alreadyFlushed = true;
            }
            if (saReasoning.length > 0 && lastReasoning.includes(saReasoning)) {
              alreadyFlushed = true;
            }
          }
          if (!alreadyFlushed) {
            const flushed = flushStreamingToItem(sa, new Date().toISOString());
            nextItems = [...session.displayItems, flushed];
          }
        }
        // 确定性收官：即使 done/SessionStats 事件缺失或未被上一 effect 正常处理，
        // 也确保总结被格式化且本轮 token 统计始终可见（内建去重，done 已处理时为 no-op）。
        // v1.0.314：手动终止/超时/长时间无响应（agent.interruptReason 非空）的轮次不判为任务完成。
        const finalized = finalizeFinishedTurn(nextItems, fallbackStats, {
          interrupted: agent.interruptReason != null,
        });
        return {
          ...session,
          isLoading: false,
          streamingAssistant: null,
          displayItems: finalized,
        };
      })
    );
    runningSessionIdRef.current = null;
  }, [agent.isRunning, activeSessionId]);

  // QueuedMessages: 指令队列生命周期管理
  // - 关键修复：不再依据 Agent 运行期事件"是否已推进"来把 pending 误判为 received
  //   （Agent 一直在产出事件 → 任何 pending 都会被误标"已发送"，但实际从未真正发送，
  //   造成"显示已发送却无对话、LLM 无响应"的假象）。
  // - status 现在只由真实动作驱动：插话成功→received；自动发送中→sending；
  //   发送失败→failed；任务结束自动发送队列→pending 被逐条发送后移除。
  // - 仅在「切换会话」时清空队列，避免串到其他会话。
  useEffect(() => {
    if (steerItemsRef.current.length > 0) clearSteerItems();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeSessionId]);

  // 前端超时兜底：定期将运行时长超过阈值的 running 工具卡片标记为 interrupted，
  // 杜绝「MCP 工具调用事件丢失/后端无 tool_call_finished」导致的永久"运行中"。
  // 不依赖 isLoading 门槛：即使任务早已结束（loading 已清除），残留的 running 卡片
  // 也会在超过阈值后被清理。MCP 工具后端超时默认 120s，此处取 150s 给足往返余量。
  const STALE_TOOL_MAX_AGE_MS = 150_000;
  useEffect(() => {
    const timer = window.setInterval(() => {
      setSessions((prev) =>
        prev.map((session) => {
          const next = markStaleRunningTools(
            session.displayItems,
            STALE_TOOL_MAX_AGE_MS
          );
          return next === session.displayItems
            ? session
            : { ...session, displayItems: next };
        })
      );
    }, 10_000);
    return () => window.clearInterval(timer);
  }, []);

  // DEV-only: 注入模拟流式推理事件，本地测试思考过程折叠/展开流畅性。
  // 走真实 appendEvents 管道 → renderItems → ReasoningBlocks，验证：
  //   - 流式态最后一段展开 + streaming-cursor 光标
  //   - 完成态长段（>50 字）折叠为预览 + 箭头，短段直接展开
  //   - 用户可点击箭头手动展开/收起
  // 仅在 import.meta.env.DEV 时渲染入口按钮。
  const handleInjectMockStreaming = useCallback(() => {
    // 正在运行或已有 mock 注入进行中时禁止重复触发
    if (agent.isRunning) return;
    if (mockInjectionTimerRef.current) return;

    const targetSessionId = activeSessionId;
    if (!targetSessionId) return;

    const events = generateMockReasoningEvents();
    let i = 0;
    // 先标记 loading，重置 streaming
    setSessions((prev) =>
      prev.map((s) =>
        s.id === targetSessionId ? { ...s, isLoading: true, streamingAssistant: { content: "", reasoning: "" } } : s
      )
    );

    mockInjectionTimerRef.current = setInterval(() => {
      if (i >= events.length) {
        // 注入完毕：清理定时器与 loading/streaming 状态
        if (mockInjectionTimerRef.current) {
          clearInterval(mockInjectionTimerRef.current);
          mockInjectionTimerRef.current = null;
        }
        setSessions((prev) =>
          prev.map((s) =>
            s.id === targetSessionId
              ? { ...s, isLoading: false, streamingAssistant: null }
              : s
          )
        );
        return;
      }
      const ev = events[i++];
      setSessions((prev) =>
        prev.map((s) => {
          if (s.id !== targetSessionId) return s;
          const result = appendEvents(
            s.displayItems,
            s.streamingAssistant,
            toolCallIndexRef.current,
            [ev]
          );
          return {
            ...s,
            displayItems: result.items,
            streamingAssistant: result.streaming,
          };
        })
      );
    }, MOCK_INJECTION_INTERVAL_MS);
  }, [activeSessionId, agent.isRunning]);

  // 组件卸载时清理 mock 注入定时器
  useEffect(() => {
    return () => {
      if (mockInjectionTimerRef.current) {
        clearInterval(mockInjectionTimerRef.current);
        mockInjectionTimerRef.current = null;
      }
    };
  }, []);

  // 停止推理：先冲刷当前会话残留的流式缓冲（模型中断时可能留下部分输出），
  // 再调用后端 stop_inference。后端随后会推送中断总结（inference_complete 事件），
  // 冲刷后其内容不会被残留缓冲挡住，能正常渲染为结构化总结。
  const handleStopInference = useCallback(() => {
    // 连点停止：第一次调用尚未完成时直接忽略，避免第二次 invoke 提前
    // 解除 stopInFlight 让队列抢跑。
    if (stopInFlightRef.current) return;
    const sid = activeSessionId;
    setSessions((prev) =>
      prev.map((session) => {
        if (session.id !== sid || !session.streamingAssistant) return session;
        const flushed = flushStreamingToItem(
          session.streamingAssistant,
          new Date().toISOString()
        );
        return {
          ...session,
          displayItems: stampStableIds([...session.displayItems, flushed]),
          streamingAssistant: null,
        };
      })
    );
    // 中断只结束当前正在运行的一轮：指令排队面板里的 pending 项必须保留，
    // 由 isRunning true→false 触发的 flushQueuedOnIdle 按序开启下一轮。
    // 此前这里把 steerItems 一并清空，用户点停止会连带丢掉尚未执行的指令。
    stopInFlightRef.current = true;
    agent
      .stopInference()
      .catch(() => {})
      .finally(() => {
        stopInFlightRef.current = false;
      });
  }, [activeSessionId, agent]);

  // 全局快捷键 Ctrl+Shift+S：随时一键停止当前任务（代替 Tab 右键菜单中消失的"停止生成"）
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      // Ctrl+Shift+S (Windows/Linux) 或 Cmd+Shift+S (Mac)
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && (e.key === "s" || e.key === "S")) {
        // 阻止浏览器默认"另存为"
        e.preventDefault();
        if (agent.isRunning) handleStopInference();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [agent.isRunning, handleStopInference]);

  // 发送消息。textOverride：非输入框来源（如快捷键派发 /compact）直接指定发送文本，
  // 避免与输入框 state 竞态；缺省时从 input state 读取（正常 Enter 发送路径）。
  const handleSend = async (textOverride?: string) => {
    const source = textOverride !== undefined ? textOverride : input;
    const trimmed = source.trim();
    if (!trimmed && pastedImages.length === 0) return;

    // 辅助函数：在对话窗口中显示错误消息（不仅仅是 toast）
    const showErrorInChat = (msg: string) => {
      const sid = activeSessionId;
      setSessions((prev) =>
        prev.map((s) =>
          s.id === sid
            ? { ...s, displayItems: stampStableIds([...s.displayItems, { type: "error" as const, content: msg }]) }
            : s
        )
      );
    };

    // 回放进行中禁止发送
    if (replay) {
      toast("warning", t("chat.replay.in_progress"));
      return;
    }
    // 无可用模型时禁止发送，在对话窗口显示明确错误
    if (!selectedModel || availableModels.length === 0) {
      showErrorInChat(
        "无配置好的大模型提供商。请先在设置中配置一个提供商并点击「测试连接」成功后再发送消息。"
      );
      return;
    }

    // /compact 手动上下文压缩：统一走后端 compress_context。
    // 运行中 → 入队 ManualCompact 软中断，由 Agent 走 step_compact；
    // 空闲 → 直接压缩当前会话消息。可选跟随压缩指令（directives）。
    const compactMatch = trimmed.match(/^\/compact(?:\s+([\s\S]*))?$/i);
    if (compactMatch) {
      const directives = (compactMatch[1] || "").trim();
      const compactSessionId = activeSessionId;
      setInput("");
      setPastedImages([]);
      if (textareaRef.current) textareaRef.current.style.height = "auto";
      if (agent.isRunning) {
        // 运行中：加一条「已排队」队列条（纯排队回执，不是动画进度行——
        // 「正在压缩上下文」动画由 core 安全点的进度 Warning 触发，
        // 成功后由后端的 compaction 事件渲染摘要卡片）。
        updateSteerItems([
          ...steerItemsRef.current,
          {
            id: `compact-${Date.now()}`,
            text: t("chat.compact.requested") || "已排队压缩，将在迭代边界执行",
            sentAtEventCount: agent.events.length,
            status: "pending",
          },
        ]);
      } else {
        // 空闲：回显一条用户消息，避免"点了没反应"
        setSessions((prev) =>
          prev.map((s) =>
            s.id === compactSessionId
              ? { ...s, displayItems: stampStableIds([...s.displayItems, { type: "user" as const, content: trimmed }]) }
              : s
          )
        );
      }
      try {
        await agent.compressContext(directives);
        if (agent.isRunning) {
          updateSteerItems(
            steerItemsRef.current.map((s) =>
              s.id.startsWith("compact-") ? { ...s, status: "received" } : s
            )
          );
        }
      } catch (err) {
        console.error("手动压缩失败:", err);
        toast("error", `手动压缩失败：${String(err)}`);
        updateSteerItems(
          steerItemsRef.current.map((s) =>
            s.id.startsWith("compact-") ? { ...s, status: "failed" } : s
          )
        );
        // 空闲压缩失败时后端不发 error 事件（避免中断横幅副作用），
        // 「正在压缩上下文...」进度行必须在这里清除，否则动画行永久悬挂。
        setSessions((prev) =>
          prev.map((s) => {
            if (s.id !== compactSessionId) return s;
            const items = s.displayItems.slice();
            const before = items.length;
            clearCompactionProgress(items);
            return items.length === before ? s : { ...s, displayItems: items };
          })
        );
      }
      return;
    }

    // 如果 Agent 正在运行：本条消息默认进入「指令排队」队列（status=pending），
    // 等待当前任务结束后按序自动发送（默认行为，无需按钮）。
    // 用户可在队列条上随时「插话」(立即注入运行中的 Agent) 或「撤回」(退回输入框重新编辑)。
    // 注意：此处只入前端队列、不立即发给后端，避免被运行期事件误判为"已发送"。
    if (agent.isRunning) {
      const steerId = `steer-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      const sentAt = agent.events.length;
      // 首条入队才弹绿色提示：队列里已有 pending 时用户已知道排队机制，
      // 第二条起不再重复提示（排队面板本身只显示消息行，不再带说明表头）。
      const hadQueued = steerItemsRef.current.some(
        (s) => s.status === "pending" && !s.id.startsWith("compact-")
      );
      updateSteerItems([
        ...steerItemsRef.current,
        {
          id: steerId,
          text: trimmed,
          images: pastedImages.map(({ media_type, data }) => ({ media_type, data })),
          sentAtEventCount: sentAt,
          status: "pending",
        },
      ]);
      if (!hadQueued) {
        toast("success", "已加入指令排队，任务结束后将按序自动发送");
      }
      setInput("");
      setPastedImages([]);
      if (textareaRef.current) textareaRef.current.style.height = "auto";
      return;
    }

    // 空闲态发送：只清理上一轮残留的"已发送/失败"项（插话记录），
    // 保留 pending/sending —— 它们代表尚未执行、不能因手动发送新消息而丢失的指令。
    const keptQueue = steerItemsRef.current.filter(
      (s) => s.status === "pending" || s.status === "sending"
    );
    if (keptQueue.length !== steerItemsRef.current.length) updateSteerItems(keptQueue);

    // 捕获目标会话 ID，防止异步窗口内切换会话导致状态写入错误会话
    const targetSessionId = activeSessionId;
    const imagesToSend = pastedImages.map(({ media_type, data }) => ({ media_type, data }));

    // 新会话首条消息：标签名立即从占位「新对话」换成输入摘要（27 汉字 / 52 英文字母）。
    // 只对仍是占位名的标签生效；后续 AI 概括出更准确的名字时，后端 rename-session
    // 事件会覆盖这里（见下方 slash-ui 监听）。斜杠命令与 dsh 命令都不当作任务描述。
    if (trimmed && !isLocalCommand(trimmed)) {
      const derivedTitle = deriveSessionTitle(trimmed);
      if (derivedTitle) {
        const placeholder = t("chat.new_session");
        setSessions((prev) =>
          prev.map((s) =>
            s.id === targetSessionId && s.title === placeholder
              ? { ...s, title: derivedTitle }
              : s
          )
        );
      }
    }

    // 多模态能力检查：当前模型不支持图像输入时，给出明确提示并忽略图片（仅发送文本），
    // 避免图片被后端静默丢弃、用户误以为大模型已收到图片。
    if (imagesToSend.length > 0) {
      let supportsImages = true;
      try {
        supportsImages = await invoke<boolean>("model_supports_images", { model: selectedModel });
      } catch (e) {
        console.warn("查询模型图像能力失败，默认允许发送图片:", e);
      }
      if (!supportsImages) {
        const hint =
          `当前模型（${selectedModel}）为非多模态模型，不支持图片输入，已忽略所附图片，仅发送文字。\n` +
          `如需发送图片，请在设置中切换到支持图片的多模态模型（如 GPT-4o、Qwen-VL、Claude 等）。`;
        setSessions((prev) =>
          prev.map((s) =>
            s.id === targetSessionId
              ? { ...s, displayItems: stampStableIds([...s.displayItems, { type: "warning" as const, content: hint }]) }
              : s
          )
        );
        toast("warning", hint, 6000);
        setPastedImages([]);
        // 忽略图片，仅发送文字
        if (!trimmed) return;
        imagesToSend.length = 0;
      }
    }

    agent.clearEvents();
    setExpandedReasoningIds(new Set());
    runningSessionIdRef.current = targetSessionId;
    processedEventCountRef.current = 0;
    toolCallIndexRef.current = new Map();
    // 清除上一轮的工具调用决策状态
    setToolCallDecisions(new Map());

    // R16-DEEP-033: 记录到历史输入（去重最新一条，限制最大数量）
    if (trimmed) {
      setInputHistory((prev) => {
        if (prev[prev.length - 1] === trimmed) return prev;
        const next = [...prev, trimmed].slice(-MAX_INPUT_HISTORY);
        try {
          localStorage.setItem(INPUT_HISTORY_KEY, JSON.stringify(next));
        } catch (e) {
          console.warn("保存历史输入失败:", e);
        }
        return next;
      });
    }
    // 重置历史导航索引
    historyNavIndexRef.current = -1;

    setInput("");
    setPastedImages([]);
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
    }

    setSessions((prev) =>
      prev.map((s) => (s.id === targetSessionId ? { ...s, isLoading: true, streamingAssistant: null } : s))
    );

    try {
      const backendSessionId = await agent.sendMessage(trimmed, selectedModel, imagesToSend);
      // 默认空白标签在后端首条消息时才生成真实会话 id；记下来供改名事件兜底匹配。
      if (
        targetSessionId === "default" &&
        typeof backendSessionId === "string" &&
        backendSessionId &&
        !backendSessionId.startsWith("slash:")
      ) {
        defaultTabBackendSessionIdRef.current = backendSessionId;
      }
    } catch (err) {
      if (!isMountedRef.current) return;
      console.error("发送消息失败:", err);
      // R9-BUG-004: 使用 instanceof Error 提取错误消息，处理非 Error 类型的异常
      const errMsg = err instanceof Error ? err.message : String(err);
      // 在对话窗口显示错误（不仅仅依赖 toast）
      setSessions((prev) =>
        prev.map((s) =>
          s.id === targetSessionId
            ? {
                ...s,
                isLoading: false,
                displayItems: stampStableIds([...s.displayItems, { type: "error" as const, content: `${t("chat.send.failed")}: ${errMsg}` }]),
              }
            : s
        )
      );
      toast("error", `${t("chat.send.failed")}: ${errMsg}`);
      runningSessionIdRef.current = null;
    }
    // 注意：不在 finally 中清理 runningSessionIdRef，
    // 因为 sendMessage 在后端开始流式输出后就 resolve，Agent 仍在运行。
    // runningSessionIdRef 在 done/error 事件处理中通过 agent.isRunning=false 间接清理。
  };

  // ── 指令排队：插话 / 撤回 / 拖拽排序 / 任务结束后自动发送 ────────────────

  // 插话：把某条排队指令立即注入运行中的 Agent（非中断式软中断，当前任务继续执行）。
  // 立即在对话区乐观渲染一条用户气泡（确保"发送出的显示"可见），并标为已交付；
  // 运行期 Agent 在下一个迭代边界消费该消息并回应。
  const handleInterject = useCallback(
    async (item: SteerItem) => {
      if (!agent.isRunning) return;
      // 「发送中」的条目正在作为新一轮对话发出（任务结束自动发送路径），
      // 再插话会让同一条指令被投递两次（一次新轮次 + 一次软中断）。
      if (item.status === "sending") {
        toast("info", "该条正在发送中，无需插话");
        return;
      }
      // 目标必须是「正在运行的任务」所属会话，而不是当前正在看的标签：
      // 运行中切标签不会同步后端 current_session_id（switch_session 在 Agent
      // 运行时被拒绝），Agent 仍在原会话里跑。若按 activeSessionId 投递，插话会
      // 进到另一个会话的队列，运行中的 Agent 永远收不到 —— 表现为「点了插话没反应」。
      const targetSessionId = runningSessionIdRef.current || activeSessionId;
      // 乐观气泡带唯一 _id：投递失败时要精确回滚，重试才不会多出一条重复气泡
      const bubbleId = `steer-bubble-${item.id}`;
      // 乐观渲染用户气泡
      setSessions((prev) =>
        prev.map((s) =>
          s.id === targetSessionId
            ? {
                ...s,
                displayItems: stampStableIds([
                  ...s.displayItems,
                  { type: "user" as const, content: item.text, _id: bubbleId },
                ]),
              }
            : s
        )
      );
      // 从队列移除（已交付）；记住原位置，失败时原位退回
      const originIndex = steerItemsRef.current.findIndex((s) => s.id === item.id);
      updateSteerItems(steerItemsRef.current.filter((s) => s.id !== item.id));
      try {
        await invoke("queue_user_steer", {
          sessionId: targetSessionId,
          content: item.text,
        });
      } catch (err) {
        console.error("插话失败:", err);
        toast("error", `插话发送失败：${String(err)}`);
        // 投递失败：回滚乐观气泡 —— 否则界面显示"已送达"，而 Agent 从未收到；
        // 该条按原位置退回队列并标为失败。
        setSessions((prev) =>
          prev.map((s) =>
            s.id === targetSessionId
              ? {
                  ...s,
                  displayItems: s.displayItems.filter((it) => it._id !== bubbleId),
                }
              : s
          )
        );
        const rest = steerItemsRef.current;
        const at =
          originIndex >= 0 && originIndex <= rest.length ? originIndex : rest.length;
        updateSteerItems([
          ...rest.slice(0, at),
          { ...item, status: "failed" as const },
          ...rest.slice(at),
        ]);
      }
    },
    [activeSessionId, agent.isRunning]
  );

  // 撤回：把某条排队指令退回输入框重新编辑（仅 pending/sending 可撤回）
  const handleWithdraw = useCallback(
    (item: SteerItem) => {
      // 仅当输入框当前为空时覆盖，避免误删用户正在编辑的内容
      if (input.trim().length === 0) {
        setInput(item.text);
        if (item.images && item.images.length > 0) {
          setPastedImages(
            item.images.map((im) => ({
              id: `withdrawn-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
              media_type: im.media_type,
              data: im.data,
              preview_url: `data:${im.media_type};base64,${im.data}`,
            }))
          );
        }
        if (textareaRef.current) textareaRef.current.style.height = "auto";
      } else {
        toast("info", "输入框已有内容，撤回内容未填入（避免覆盖）");
      }
      updateSteerItems(steerItemsRef.current.filter((s) => s.id !== item.id));
    },
    [input]
  );

  // 拖拽排序：把 from 位置的项移动到 to 位置（仅对 pending 排序有意义）
  const handleReorder = useCallback((from: number, to: number) => {
    if (from === to || from < 0 || to < 0) return;
    const list = steerItemsRef.current;
    if (from >= list.length || to >= list.length) return;
    const next = [...list];
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);
    updateSteerItems(next);
  }, []);

  // 任务结束后自动发送队列：按序把 pending（非 compact）指令逐条发送，
  // 每条等待上一轮结束再发下一条（send_message 会中断上一轮 Agent）。
  const flushQueuedOnIdle = useCallback(async () => {
    if (flushLockRef.current) return;
    flushLockRef.current = true;
    try {
      // 轮询直到 Agent 空闲
      // 空闲 = Agent 已停 且 手工停止流程已结束（stop_inference 返回）。
      // 后者保证后端 send_lock 已释放，下一条不会在旧任务收尾时被误排队。
      const idle = () => !agentRunningRef.current && !stopInFlightRef.current;
      const waitIdle = () =>
        new Promise<void>((resolve) => {
          if (idle()) return resolve();
          const iv = window.setInterval(() => {
            if (idle()) {
              window.clearInterval(iv);
              flushTimerRef.current = null;
              resolve();
            }
          }, 250);
          flushTimerRef.current = iv;
        });
      for (;;) {
        await waitIdle();
        const pending = steerItemsRef.current.filter(
          (s) => s.status === "pending" && !s.id.startsWith("compact-")
        );
        if (pending.length === 0) break;
        const it = pending[0];
        updateSteerItems(
          steerItemsRef.current.map((s) =>
            s.id === it.id ? { ...s, status: "sending" as const } : s
          )
        );
        try {
          await agent.sendMessage(it.text, selectedModel, it.images ?? []);
          // 发送成功：从队列移除（已作为新一轮对话发出）
          updateSteerItems(steerItemsRef.current.filter((s) => s.id !== it.id));
        } catch (err) {
          console.error("自动发送排队指令失败:", err);
          updateSteerItems(
            steerItemsRef.current.map((s) =>
              s.id === it.id ? { ...s, status: "failed" as const } : s
            )
          );
          toast("error", `自动发送排队指令失败：${String(err)}`);
          // 失败则停止后续发送，避免连环失败
          break;
        }
      }
    } finally {
      if (flushTimerRef.current !== null) {
        window.clearInterval(flushTimerRef.current);
        flushTimerRef.current = null;
      }
      flushLockRef.current = false;
    }
  }, [agent, selectedModel]);

  // 卸载时清理队列等待空闲的轮询定时器：waitIdle 的 setInterval 只在 idle 命中
  // 时自清，组件在 Agent 仍忙时卸载会残留定时器，进而对已卸载组件 setState/误发消息。
  useEffect(() => {
    return () => {
      if (flushTimerRef.current !== null) {
        window.clearInterval(flushTimerRef.current);
        flushTimerRef.current = null;
      }
    };
  }, []);

  // 监听 Agent 运行态翻转：true→false（任务结束）时自动发送队列；
  // false→true（新任务开始）时清理上一轮残留的 received/failed 项。
  const prevRunningForFlushRef = useRef(false);
  useEffect(() => {
    if (prevRunningForFlushRef.current && !agent.isRunning) {
      // 任务刚结束：自动发送排队指令
      void flushQueuedOnIdle();
    } else if (!prevRunningForFlushRef.current && agent.isRunning) {
      // 新任务开始：清理上一轮已交付/失败的残留项（pending 不应残留，保险移除）
      updateSteerItems(
        steerItemsRef.current.filter(
          (s) => s.status === "pending" && !s.id.startsWith("compact-")
        )
      );
    }
    prevRunningForFlushRef.current = agent.isRunning;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [agent.isRunning]);

  // 插入 @ 引用候选项到 textarea
  const insertRefCandidate = (candidate: RefCandidate) => {
    const cursorPos = textareaRef.current?.selectionStart ?? input.length;
    const detection = detectAtReference(input, cursorPos);
    if (!detection) return;
    const before = input.slice(0, detection.atPos);
    const after = input.slice(cursorPos);
    const commit = (insertText: string) => {
      const next = before + insertText + after;
      const pos = before.length + insertText.length;
      setInput(next);
      // 光标移到插入文本之后，并立即重检：
      // 选中一级类型（如「技能」）插入的是 `@skill:` 前缀，需立刻展开二级候选。
      requestAnimationFrame(() => {
        if (textareaRef.current) {
          textareaRef.current.selectionStart = pos;
          textareaRef.current.selectionEnd = pos;
          textareaRef.current.focus();
        }
        openReferenceCandidates(next, pos);
      });
    };

    if (detection.mode === "problems" || detection.mode === "selection" || detection.mode === "open-files") {
      setRefOpen(false);
      setRefKind(null);
      const contextKind = detection.mode;
      const requestId = `chat:${contextKind}:${Date.now()}:${Math.random().toString(36).slice(2, 8)}`;
      const timeout = window.setTimeout(() => {
        window.removeEventListener("editor-context-resolved", onResolved);
      }, 3000);
      const onResolved = (event: Event) => {
        const detail = (event as CustomEvent<{ requestId: string; text: string | null }>).detail;
        if (detail?.requestId !== requestId) return;
        window.clearTimeout(timeout);
        window.removeEventListener("editor-context-resolved", onResolved);
        const text = detail.text?.trim();
        if (!text) {
          toast("info", contextKind === "selection" ? "编辑器中没有选中代码" : "当前没有可引用的内容", 2500);
          return;
        }
        commit(`${text}\n\n`);
      };
      window.addEventListener("editor-context-resolved", onResolved);
      window.dispatchEvent(new CustomEvent("editor-context-request", { detail: { requestId } }));
      return;
    }

    commit(candidate.insertText);
  };

  // 键盘事件处理
  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.nativeEvent.isComposing) return;
    // @ 引用补全导航（优先级高于斜杠命令，两者互斥）
    if (refOpen && refCandidates.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setRefIndex((prev) => (prev + 1) % refCandidates.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setRefIndex((prev) => (prev - 1 + refCandidates.length) % refCandidates.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.ctrlKey && !e.metaKey)) {
        e.preventDefault();
        const selected = refCandidates[refIndex];
        if (selected) insertRefCandidate(selected);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setRefOpen(false);
        return;
      }
    }
    // 斜杠补全导航
    if (slashOpen && slashSuggestions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setSlashIndex((prev) => (prev + 1) % slashSuggestions.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setSlashIndex((prev) => (prev - 1 + slashSuggestions.length) % slashSuggestions.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.ctrlKey && !e.metaKey)) {
        e.preventDefault();
        const selected = slashSuggestions[slashIndex];
        if (selected) {
          // 只替换第一个空白前的命令 token，保留用户已输入的参数——
          // 此前整体覆盖成 `/${name} `，输入 `/cost detail` 后按 Enter
          // 会把参数抹掉
          const sp = input.indexOf(" ");
          const rest = sp >= 0 ? input.slice(sp + 1) : "";
          setInput(rest ? `/${selected.name} ${rest}` : `/${selected.name} `);
          setSlashOpen(false);
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setSlashOpen(false);
        return;
      }
    }
    // R16-DEEP-033: 输入框为空且无补全弹窗时，按上下箭头浏览历史输入
    if (!slashOpen && !refOpen && input === "" && inputHistory.length > 0) {
      if (e.key === "ArrowUp") {
        e.preventDefault();
        if (historyNavIndexRef.current === -1) {
          // 首次按上箭头：跳到最新一条
          historyNavIndexRef.current = inputHistory.length - 1;
        } else {
          historyNavIndexRef.current = Math.max(0, historyNavIndexRef.current - 1);
        }
        setInput(inputHistory[historyNavIndexRef.current]);
        // 将光标移到末尾
        requestAnimationFrame(() => {
          if (textareaRef.current) {
            const len = textareaRef.current.value.length;
            textareaRef.current.selectionStart = len;
            textareaRef.current.selectionEnd = len;
          }
        });
        return;
      }
      if (e.key === "ArrowDown" && historyNavIndexRef.current !== -1) {
        e.preventDefault();
        if (historyNavIndexRef.current < inputHistory.length - 1) {
          historyNavIndexRef.current += 1;
          setInput(inputHistory[historyNavIndexRef.current]);
        } else {
          // 到达最新一条之后，清空输入框并退出历史浏览
          historyNavIndexRef.current = -1;
          setInput("");
        }
        requestAnimationFrame(() => {
          if (textareaRef.current) {
            const len = textareaRef.current.value.length;
            textareaRef.current.selectionStart = len;
            textareaRef.current.selectionEnd = len;
          }
        });
        return;
      }
    }

    // 发送快捷键：按 send_enter_mode 配置决定。
    // enter 模式：Enter 发送、Shift+Enter 换行；ctrl_enter 模式：Ctrl/Cmd+Enter 发送、Enter 换行。
    // 若 @ 引用 / 斜杠补全弹窗打开，Enter 已在上面分支用于选中补全并 return，
    // 落到这里说明不在补全导航态，可安全发送。
    //
    // 粘贴产生的换行不会触发 keydown（textarea 原生插入文本），因此这里只处理
    // 真实按键；不要拦截 paste 的换行，否则多行粘贴会被误发送。
    if (sendEnterMode === "enter") {
      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        handleSend();
      }
    } else {
      // ctrl_enter 模式：Ctrl/Cmd+Enter 发送；裸 Enter 走默认行为（换行）
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
        e.preventDefault();
        handleSend();
      }
    }
  };

  // 粘贴事件处理：检测剪贴板中的图像并添加到预览列表
  const handlePaste = (e: React.ClipboardEvent) => {
    const items = e.clipboardData?.items;
    if (!items) return;

    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      if (item.type.startsWith("image/")) {
        const file = item.getAsFile();
        if (!file) continue;

        // 同步读取文件为 Base64
        const reader = new FileReader();
        reader.onload = () => {
          if (!isMountedRef.current) return;
          const dataUrl = reader.result as string;
          // dataUrl 格式: "data:image/png;base64,xxxx"
          const match = dataUrl.match(/^data:(image\/[\w+]+);base64,(.+)$/);
          if (match) {
            const media_type = match[1];
            const data = match[2];
            setPastedImages((prev) => [
              ...prev,
              { id: crypto.randomUUID(), media_type, data, preview_url: dataUrl },
            ]);
          }
        };
        reader.onerror = () => {
          console.error("读取剪贴板图片失败");
          toast("error", "读取剪贴板图片失败，请重试", 3000);
        };
        reader.readAsDataURL(file);
      }
    }
  };

  // 移除已粘贴的图像
  const handleRemoveImage = (index: number) => {
    setPastedImages((prev) => prev.filter((_, i) => i !== index));
  };

  // 点击工具栏图片图标：触发隐藏的文件选择框，从本地选择图片上传
  const handleImageUploadClick = () => {
    imageInputRef.current?.click();
  };

  // 文件选择完成：读取选中图片为 Base64 并加入待发送图片列表（复用剪贴板图片的解析逻辑）
  const handleImageFileChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    // 重置 input 值，允许重复选择同一文件触发 change
    e.target.value = "";
    if (!file) return;
    if (!file.type.startsWith("image/")) {
      toast("warning", "请选择图片文件（png / jpg / jpeg / gif 等）", 3000);
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      if (!isMountedRef.current) return;
      const dataUrl = reader.result as string;
      const match = dataUrl.match(/^data:(image\/[\w+]+);base64,(.+)$/);
      if (match) {
        const media_type = match[1];
        const data = match[2];
        setPastedImages((prev) => [
          ...prev,
          { id: crypto.randomUUID(), media_type, data, preview_url: dataUrl },
        ]);
      } else {
        toast("error", "读取图片失败，请重试", 3000);
      }
    };
    reader.onerror = () => {
      console.error("读取图片文件失败");
      toast("error", "读取图片文件失败，请重试", 3000);
    };
    reader.readAsDataURL(file);
  };

  // 按当前文本/光标位置打开对应的 @ 引用候选（输入与插入补全后共用）。
  //
  // 抽成独立函数的原因：选中一级类型（如「技能」）会程序化插入 `@skill:`，
  // 这不会触发 textarea 的 onChange —— 若不在插入后主动重检，二级候选
  // （全部技能名）要等用户再敲一个字符才出现，「二级菜单」体验断裂。
  const openReferenceCandidates = (value: string, cursorPos: number) => {
    const detection = detectAtReference(value, cursorPos);
    if (!detection) {
      setRefOpen(false);
      setRefKind(null);
      return;
    }
    if (detection.mode === "type") {
      // 类型选择模式：本地候选项
      const candidates = getTypeCandidates(detection.query).map((t) => ({
        label: t.label,
        detail: t.detail,
        insertText: `@${t.prefix}:`,
      }));
      setRefCandidates(candidates);
      setRefIndex(0);
      setRefKind("type");
      setRefOpen(candidates.length > 0);
    } else if (detection.mode === "file") {
      // 文件模式：调用 list_project_files（首次加载缓存）
      const requestId = ++autocompleteRequestIdRef.current;
      const loadFiles = async () => {
        if (projectFilesRef.current === null) {
          try {
            const files = await invoke<{ path: string; name: string }[]>("list_project_files");
            projectFilesRef.current = files.map((f) => ({
              label: f.name,
              detail: f.path,
              insertText: `@file:${f.path} `,
            }));
          } catch {
            projectFilesRef.current = [];
          }
        }
        if (requestId !== autocompleteRequestIdRef.current || !isMountedRef.current) return;
        const q = detection.query.toLowerCase();
        const filtered = (projectFilesRef.current || [])
          .filter((c) => c.detail.toLowerCase().includes(q))
          .slice(0, 50);
        setRefCandidates(filtered);
        setRefIndex(0);
        setRefKind("file");
        setRefOpen(filtered.length > 0);
      };
      loadFiles();
    } else if (detection.mode === "symbol") {
      // 符号模式：调用 search_symbols（依赖 CodeGraph）
      const q = detection.query;
      if (q.length === 0) {
        setRefOpen(false);
        setRefKind(null);
        return;
      }
      setRefKind("symbol");
      const requestId = ++autocompleteRequestIdRef.current;
      invoke<SymbolInfo[]>("search_symbols", { query: q })
        .then((symbols) => {
          if (requestId !== autocompleteRequestIdRef.current || !isMountedRef.current) return;
          const candidates: RefCandidate[] = symbols.map((s) => ({
            label: s.name,
            detail: `${s.kind} · ${s.filePath}:${s.startLine}`,
            insertText: `@symbol:${s.qualifiedName} `,
          }));
          setRefCandidates(candidates);
          setRefIndex(0);
          setRefOpen(candidates.length > 0);
        })
        .catch(() => {
          if (requestId !== autocompleteRequestIdRef.current || !isMountedRef.current) return;
          setRefOpen(false);
          setRefKind(null);
        });
    } else if (detection.mode === "problems" || detection.mode === "selection" || detection.mode === "open-files") {
      const labels = {
        problems: "项目错误与警告",
        selection: "编辑器当前选区",
        "open-files": "当前打开的文件",
      };
      const details = {
        problems: "把当前诊断整理成问题列表",
        selection: "把选中的代码连同路径和行号加入输入",
        "open-files": "把打开的文件作为 @file 引用加入输入",
      };
      setRefCandidates([{
        label: labels[detection.mode],
        detail: details[detection.mode],
        insertText: `@${detection.mode}`,
      }]);
      setRefIndex(0);
      setRefKind(detection.mode);
      setRefOpen(true);
    } else if (detection.mode === "skill") {
      // 技能模式（R-FIX-2026-10-12）：调用 list_installed_skills，@ 已安装技能
      const requestId = ++autocompleteRequestIdRef.current;
      const loadSkills = async () => {
        let skills: { name: string; description: string }[] = [];
        try {
          skills = await invoke<{ name: string; description: string }[]>("list_installed_skills");
        } catch {
          skills = [];
        }
        if (requestId !== autocompleteRequestIdRef.current || !isMountedRef.current) return;
        const q = detection.query.toLowerCase();
        // 技能要求全部展示（菜单自身 650px 内滚动），不做数量截断；
        // 仅按名称/描述过滤，无过滤词时列出全部已安装技能。
        const filtered = skills
          .filter((s) => s.name.toLowerCase().includes(q) || s.description.toLowerCase().includes(q))
          .map((s) => ({
            label: s.name,
            detail: s.description,
            insertText: `@skill:${s.name} `,
          }));
        setRefCandidates(filtered);
        setRefIndex(0);
        setRefKind("skill");
        setRefOpen(filtered.length > 0);
      };
      loadSkills();
    }
  };

  // 输入框：高度由 flex 布局自动分配（父容器 min-h-0 + flex-1 + overflow-y-auto），
  // 不再需要手动 autoResize。展开/收起通过 min-height 控制最小高度。
  const handleInputChange = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    const value = e.target.value;
    setInput(value);
    // R16-DEEP-033: 用户手动编辑时退出历史浏览模式
    historyNavIndexRef.current = -1;

    // 斜杠命令补全（仅 / 前缀触发；裸 dsh 命令无补全目录，仍走 @ 引用检测，
    // 命令/聊天区分由 isLocalCommand 在标题与插话守卫处承担）
    if (value.startsWith("/")) {
      setRefOpen(false); // 互斥：斜杠命令打开时关闭 @ 引用
      setRefKind(null);
      const query = value.slice(1).split(/\s/)[0].toLowerCase();
      const applyFilter = (cmds: { name: string; desc: string; category: string }[]) => {
        const filtered = cmds.filter((c) => c.name.toLowerCase().includes(query));
        setSlashSuggestions(filtered);
        setSlashOpen(filtered.length > 0);
        setSlashIndex(0);
      };
      if (slashCommandsRef.current === null) {
        const requestId = ++autocompleteRequestIdRef.current;
        invoke<{ name: string; description: string; category: string }[]>("slash_commands_list")
          .then((cmds) => {
            if (requestId !== autocompleteRequestIdRef.current || !isMountedRef.current) return;
            slashCommandsRef.current = cmds.map((c) => ({ name: c.name, desc: c.description, category: c.category }));
            applyFilter(slashCommandsRef.current);
          })
          .catch(() => {
            if (requestId !== autocompleteRequestIdRef.current || !isMountedRef.current) return;
            slashCommandsRef.current = [];
            setSlashOpen(false);
          });
      } else {
        applyFilter(slashCommandsRef.current);
      }
    } else {
      setSlashOpen(false);
      // @ 引用补全检测（与插入补全后的重检共用 openReferenceCandidates）
      const cursorPos = e.target.selectionStart ?? value.length;
      openReferenceCandidates(value, cursorPos);
    }
  };

  // 切换工具调用展开/折叠
  const toggleToolExpand = useCallback((id: string) => {
    setExpandedTools((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }, []);

  // 新建会话
  // `force` 供定时任务使用：用户点「新建会话」时若正在跑任务应当拒绝，
  // 但到点任务的语义是「先在干净会话里执行」，让位给用户的手动操作会导致
  // 整个任务静默跳过。后端 `new_session` 自己会 abort 当前 Agent 并落盘历史，
  // 不存在数据丢失。
  const handleNewSession = async (force = false) => {
    if (agent.isRunning && !force) {
      toast("error", t("chat.session.create_running"));
      return;
    }
    let backendId: string;
    try {
      backendId = await invoke<string>("new_session");
    } catch (e) {
      toast("error", `${t("chat.session.create_failed")}: ${e}`);
      return;
    }
    const newSession: ChatSession = {
      id: backendId,
      title: t("chat.new_session"),
      displayItems: [],
      streamingAssistant: null,
      isLoading: false,
    };
    setSessions((prev) => [...prev, newSession]);
    setActiveSessionId(newSession.id);
    // 真正的新会话 Ctx 从 0% 开始（clearEvents 不再负责清零 Ctx）。
    sessionContextRef.current.delete(newSession.id);
    applySessionContext(newSession.id);
    agent.clearEvents();
    processedEventCountRef.current = 0;
    runningSessionIdRef.current = null;
    toolCallIndexRef.current = new Map();
    setToolCallDecisions(new Map());
  };

  // 监听全局「新建会话」事件（Ctrl+N 快捷键由 Layout 派发）。
  // 用 ref 持有最新的 handleNewSession，避免闭包捕获过期引用，且只注册一次监听器。
  const handleNewSessionRef = useRef(handleNewSession);
  handleNewSessionRef.current = handleNewSession;
  useEffect(() => {
    const handler = () => {
      void handleNewSessionRef.current(false);
    };
    window.addEventListener("sinocode:new-session", handler);
    return () => window.removeEventListener("sinocode:new-session", handler);
  }, []);

  // 消费 useHotkeys 分发器派发的聊天动作事件（快捷键绑定的消费方）：
  // - sinocode:toggle-all-processes：一键切换全部执行过程折叠/展开
  // - sinocode:toggle-thinking：折叠/展开思考内容（Ctrl+T，与 TUI 同源）
  // - sinocode:stop-inference：停止当前任务（让用户可改绑；硬编码
  //   Ctrl+Shift+S 监听保留，两者并存不冲突）
  // - sinocode:compact-session：等价于在输入框输入 /compact 并发送
  // 用 ref 持有最新闭包，监听器只注册一次（与上方 new-session 同模式）。
  const hotkeyActionsRef = useRef({
    toggleAllProcesses,
    toggleThinking,
    handleStopInference,
    isRunning: agent.isRunning,
    handleSend,
    resetExpandedReasoning: () => setExpandedReasoningIds(new Set()),
  });
  hotkeyActionsRef.current = {
    toggleAllProcesses,
    toggleThinking,
    handleStopInference,
    isRunning: agent.isRunning,
    handleSend,
    resetExpandedReasoning: () => setExpandedReasoningIds(new Set()),
  };
  useEffect(() => {
    const onToggleAll = () => hotkeyActionsRef.current.toggleAllProcesses();
    const onToggleThinking = () => hotkeyActionsRef.current.toggleThinking();
    const onStop = () => {
      if (hotkeyActionsRef.current.isRunning) {
        hotkeyActionsRef.current.handleStopInference();
      }
    };
    const onClear = () => hotkeyActionsRef.current.resetExpandedReasoning();
    const onCompact = () => {
      // 等价于在输入框输入 /compact 并发送：用 textOverride 直接传 "/compact"，
      // 不碰输入框 state（避免与用户已输入内容竞态）；走正常 compact 分支
      // （回显、运行中排队、空闲压缩），并由该分支清理输入框/图片。
      void hotkeyActionsRef.current.handleSend("/compact");
    };
    window.addEventListener("sinocode:toggle-all-processes", onToggleAll);
    window.addEventListener("sinocode:toggle-thinking", onToggleThinking);
    window.addEventListener("sinocode:stop-inference", onStop);
    // 清屏（TUI 同口径：清屏/回滚后单条思考展开状态一并清空）
    window.addEventListener("sinocode:clear-chat", onClear);
    window.addEventListener("sinocode:compact-session", onCompact);
    return () => {
      window.removeEventListener("sinocode:toggle-all-processes", onToggleAll);
      window.removeEventListener("sinocode:toggle-thinking", onToggleThinking);
      window.removeEventListener("sinocode:stop-inference", onStop);
      window.removeEventListener("sinocode:clear-chat", onClear);
      window.removeEventListener("sinocode:compact-session", onCompact);
    };
  }, []);

  // 斜杠命令的后端分发需要前端接手时的动作总线。会话标签、历史面板只在前端有
  // 唯一真相：后端自己切会话会让标签停在源会话上，下一句话就写进了错的会话。
  // 处理函数用 ref 持有最新闭包（displayItems 在流式期间每个 token 都变），
  // 监听器本身只注册一次。
  const slashUiActionsRef = useRef({ loadHistory, setModelDropdownOpen, resolveModelChoice, applyModelSelection, findInConversation, copyLastReply });
  slashUiActionsRef.current = { loadHistory, setModelDropdownOpen, resolveModelChoice, applyModelSelection, findInConversation, copyLastReply };
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let active = true;
    (async () => {
      try {
        unlisten = await listen<{
          action: string;
          sessionId?: string;
          title?: string;
        }>("slash-ui", async (e) => {
          if (!active || !isMountedRef.current) return;
          const { action, sessionId, title } = e.payload;
          const actions = slashUiActionsRef.current;
          if (action === "new-session") {
            await handleNewSessionRef.current(false);
          } else if (action === "open-history") {
            void actions.loadHistory();
            setHistoryOpen(true);
          } else if (action === "resume-session" && sessionId) {
            await loadSessionByIdRef.current(sessionId);
          } else if (action === "rename-session" && sessionId && title) {
            const defaultBackendId = defaultTabBackendSessionIdRef.current;
            setSessions((prev) => {
              if (prev.some((s) => s.id === sessionId)) {
                return prev.map((s) => (s.id === sessionId ? { ...s, title } : s));
              }
              // 默认空白标签在后端首条消息时才生成真实会话 id；AI 概括名带的是
              // 真实 id，用发送时记下的映射兜底，保证标签仍能更新。
              if (defaultBackendId === sessionId) {
                return prev.map((s) => (s.id === "default" ? { ...s, title } : s));
              }
              return prev;
            });
          } else if (action === "open-model-menu") {
            actions.setModelDropdownOpen(true);
          } else if (action === "set-model" && title) {
            const choice = actions.resolveModelChoice(title);
            if (choice) actions.applyModelSelection(choice.value, choice.provider);
            else toast("error", `找不到模型「${title}」，可用 /models 打开选择器查看。`, 4000);
          } else if (action === "find-in-chat" && title) {
            actions.findInConversation(title);
          } else if (action === "copy-last-reply") {
            await actions.copyLastReply();
          } else if (action === "clear-chat") {
            // 清屏（TUI 同口径）：单条思考展开集合一并清空
            window.dispatchEvent(new CustomEvent("sinocode:clear-chat"));
          } else if (action === "toggle-thinking") {
            // `/thoughts` 与 Ctrl+T 同源：折叠/展开思考内容（只影响展示）
            window.dispatchEvent(new CustomEvent("sinocode:toggle-thinking"));
          } else if (action === "refresh-plugins") {
            // 聊天 /plugin install 装完后，与面板安装同事件刷新插件列表
            window.dispatchEvent(new CustomEvent("plugins-changed"));
          }
        });
      } catch {
        // 监听失败静默（非关键路径）
      }
    })();
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  // ── 会话归档（标签右键菜单）──────────────────────────────────────────────
  // TAB 对应的后端会话 id：默认空白标签（id="default"）在后端首条消息时才生成
  // 真实 id，归档/切换都必须用它，否则归档不到任何会话。
  const backendSessionIdOf = (session: ChatSession): string | null =>
    session.id === "default" ? defaultTabBackendSessionIdRef.current : session.id;

  // 是否正在跑 LLM：runningSessionIdRef 记录发送时所属标签；极端情况下回退到当前标签。
  const isTabRunning = (sessionId: string): boolean => {
    if (!agent.isRunning) return false;
    const runningId = runningSessionIdRef.current ?? activeSessionId;
    return runningId === sessionId;
  };

  /**
   * 归档并关闭若干标签。
   *
   * 归档只写后端的 archived 标记（不删除会话），随后把标签从界面移除：
   * 归档的对话仍出现在对话历史里，点开即可重新加载。正在运行推理的标签
   * 会被跳过（菜单项本身也已隐藏）。
   */
  const handleArchiveTabs = async (targets: ChatSession[]) => {
    const archivable = targets.filter(
      (s) => !isTabRunning(s.id) && backendSessionIdOf(s)
    );
    if (archivable.length === 0) {
      toast("info", t("chat.archive.none"));
      return;
    }

    const archivedIds: string[] = [];
    for (const tab of archivable) {
      const backendId = backendSessionIdOf(tab);
      if (!backendId) continue;
      try {
        await invoke("archive_session", { sessionId: backendId, archived: true });
        archivedIds.push(tab.id);
      } catch (e) {
        console.error("归档会话失败:", e);
        toast("error", `${t("chat.archive.failed")}: ${e}`);
      }
    }
    if (archivedIds.length === 0) return;

    const doneSet = new Set(archivedIds);
    // 清理被关闭标签的缓存与草稿（与关闭标签同口径）
    for (const id of archivedIds) {
      sessionEventsRef.current.delete(id);
      sessionContextRef.current.delete(id);
      inputDraftsRef.current.delete(id);
      saveInputDraft(inputDraftsRef.current, id, "");
    }
    flushInputDrafts();

    // 归档循环跨多个 await，期间运行中标签持续更新、用户可能切换/新建标签：
    // 必须读最新的 sessions/活动标签（ref 镜像），不能用点击时的陈旧闭包快照，
    // 否则会整体回滚并发更新、或让活动标签指向已移除的标签。
    const currentSessions = sessionsRef.current;
    const currentActive = activeSessionIdRef.current;
    const remaining = currentSessions.filter((s) => !doneSet.has(s.id));
    if (remaining.length === 0) {
      // 全部标签都被归档：补一个空白会话，避免界面没有可用标签。
      // 运行中的标签不会被归档，正常情况下这里已无 Agent 在跑；
      // 仍按 isRunning 兜底，绝不在任务运行时抢占会话。
      if (!agent.isRunning) {
        try {
          const backendId = await invoke<string>("new_session");
          const fresh: ChatSession = {
            id: backendId,
            title: t("chat.new_session"),
            displayItems: [],
            streamingAssistant: null,
            isLoading: false,
          };
          setSessions([fresh]);
          setActiveSessionId(fresh.id);
          agent.clearEvents();
          processedEventCountRef.current = 0;
          runningSessionIdRef.current = null;
          toolCallIndexRef.current = new Map();
          setToolCallDecisions(new Map());
        } catch (e) {
          console.error("归档后新建会话失败:", e);
          toast("error", `${t("chat.session.create_failed")}: ${e}`);
        }
      }
    } else {
      // 函数式更新：只移除被归档标签，保留期间运行中标签的并发更新。
      setSessions((prev) => prev.filter((s) => !doneSet.has(s.id)));
      if (doneSet.has(currentActive)) {
        // 优先切到被归档标签左侧最近的剩余标签，没有则取右侧最近的一个
        // （都按原标签顺序取「相邻」的，而不是列表末尾）。
        const firstArchivedIdx = currentSessions.findIndex((s) => doneSet.has(s.id));
        const leftNeighbor =
          firstArchivedIdx > 0
            ? [...currentSessions.slice(0, firstArchivedIdx)]
                .reverse()
                .find((s) => !doneSet.has(s.id))
            : undefined;
        const next =
          leftNeighbor ??
          currentSessions.slice(firstArchivedIdx + 1).find((s) => !doneSet.has(s.id)) ??
          remaining[0];
        setActiveSessionId(next.id);
        applySessionContext(next.id);
        // 与标签点击切换同口径：任务运行中不清事件流/运行指针，否则后台推理
        // 的输出会被清空或串路由到新活动标签。
        if (!agent.isRunning) {
          // 占位标签（id="default"）在后端尚无会话 id：传空串让后端复位为「无当前会话」，
          // 否则后端会把占位 id 当成真实会话 id。
          void invoke("switch_session", { sessionId: backendSessionIdOf(next) ?? "" }).catch((e) => {
            console.warn("切换后端会话失败:", e);
          });
          agent.clearEvents();
          const cached = sessionEventsRef.current.get(next.id);
          if (cached) restoreTaskStepsFromEvents(cached);
          processedEventCountRef.current = 0;
          runningSessionIdRef.current = null;
          toolCallIndexRef.current = new Map();
        }
      }
    }

    toast("success", t("chat.archive.done", { count: archivedIds.length }));
  };

  // 关闭会话
  const handleCloseSession = (sessionId: string) => {
    if (sessions.length <= 1) return;
    if (runningSessionIdRef.current === sessionId) {
      toast("error", t("chat.session.close_running"));
      return;
    }
    // 清理该会话关联的 ref 数据，避免内存泄漏。
    // 草稿同样删掉并立即落盘：标签关闭后重启再把那段文字恢复出来是错的
    // （对应的会话已经不存在，用户会以为草稿被丢到了别的对话里）。
    sessionEventsRef.current.delete(sessionId);
    sessionContextRef.current.delete(sessionId);
    inputDraftsRef.current.delete(sessionId);
    saveInputDraft(inputDraftsRef.current, sessionId, "");
    flushInputDrafts();
    const remaining = sessions.filter((s) => s.id !== sessionId);
    setSessions(remaining);
    if (activeSessionId === sessionId && remaining.length > 0) {
      setActiveSessionId(remaining[0].id);
      // 同标签切换：关闭当前标签后必须让后端指针指向新的活动会话，
      // 否则后续消息会被写进刚关闭的会话。
      if (!agent.isRunning) {
        void invoke("switch_session", {
          sessionId: backendSessionIdOf(remaining[0]) ?? "",
        }).catch((e) => {
          console.warn("切换后端会话失败:", e);
        });
      }
    }
  };

  // 会话标签右键：记录弹出位置与目标会话
  const handleTabContextMenu = (
    e: React.MouseEvent,
    session: ChatSession
  ) => {
    e.preventDefault();
    e.stopPropagation();
    // 菜单紧凑贴近标签，避免超出视口底部被裁剪
    const menu = 190;
    const viewportH = window.innerHeight;
    const x = Math.min(e.clientX, window.innerWidth - menu - 8);
    const y = Math.min(e.clientY, viewportH - 150);
    setTabContextMenu({ x: Math.max(0, x), y: Math.max(0, y), session });
  };

  // 导出当前打开会话
  const handleExportTab = (
    target: ChatSession,
    format: "html" | "markdown"
  ) => {
    setTabContextMenu(null);
    const items = target.displayItems;
    if (!items || items.length === 0) {
      toast("warning", t("chat.export.empty"));
      return;
    }
    try {
      const title = target.title || `会话-${target.id.slice(0, 8)}`;
      const content =
        format === "html"
          ? sessionToHtml(title, items)
          : sessionToMarkdown(title, items);
      downloadSession(title, content, format === "html" ? "html" : "md");
      toast("success", t("chat.export.done"));
    } catch (err) {
      console.error("导出会话失败:", err);
      toast("error", `${t("chat.export.failed")}: ${err}`);
    }
  };

  // 提交审批
  const handleApproval = useCallback(async (
    approved: boolean,
    approveAll?: boolean,
    pathPattern?: string,
    permissionId?: string
  ) => {
    // 先把卡片标记为「已处理」：同一张卡重复提交的决定会被 Agent
    // 当成下一次审批的答复（批准了不相干的请求）。
    if (permissionId) {
      setResolvedPermissionIds((prev) => {
        if (prev.has(permissionId)) return prev;
        const next = new Set(prev);
        next.add(permissionId);
        return next;
      });
    }
    try {
      // v1.0.437：传入 pathPattern 时后端按路径粒度授权（第三参数）
      await agent.submitApproval(approved, undefined, approveAll, pathPattern);
    } catch (e) {
      console.error("提交审批失败:", e);
      toast("error", `${t("chat.approval.failed")}: ${e}`);
    }
  }, [agent, t]);

  // ask_user 交互卡片：用户提交回答后作为消息发送，让 Agent 继续任务。
  // answer 可为字符串或结构化对象（携带 submission_schema 时回填字段化对象）
  const handleAskUserAnswer = useCallback(async (callId: string, answer: string | Record<string, unknown>) => {
    const text = typeof answer === "string" ? answer.trim() : JSON.stringify(answer);
    if (!text || text === "{}") return;
    // 标记该提问已回答，禁用选项按钮避免重复回答
    if (callId) {
      setAnsweredAskUserIds((prev) => {
        if (prev.has(callId)) return prev;
        const next = new Set(prev);
        next.add(callId);
        return next;
      });
    }
    try {
      // Agent 正暂停在 WaitingApproval 等待输入，直接提交回答让其恢复执行
      await agent.submitUserInput(text, callId);
    } catch (err) {
      console.error("发送 ask_user 回答失败:", err);
      const errMsg = err instanceof Error ? err.message : String(err);
      toast("error", `${t("chat.ask_user.send_failed")}: ${errMsg}`);
      // 发送失败时允许重新回答
      if (callId) {
        setAnsweredAskUserIds((prev) => {
          const next = new Set(prev);
          next.delete(callId);
          return next;
        });
      }
    }
  }, [agent, t]);

  // 重试：找到错误之前的最后一条用户消息，重新发送
  const handleRetry = useCallback(async (errorIndex: number) => {
    if (agent.isRunning) return;
    // 无可用模型时禁止重试
    if (!selectedModel || availableModels.length === 0) {
      toast("warning", "无配置好的大模型提供商，请先在设置中配置并测试通过一个提供商");
      return;
    }
    const items = activeSession.displayItems;
    // 从错误位置向前搜索最后一条用户消息
    let lastUserMsg: string | null = null;
    for (let i = errorIndex - 1; i >= 0; i--) {
      const it = items[i];
      if (it.type === "user") {
        lastUserMsg = it.content;
        break;
      }
    }
    if (!lastUserMsg) {
      toast("error", t("chat.retry.no_message"));
      return;
    }
    // 捕获目标会话 ID，防止异步窗口内切换会话导致状态写入错误会话
    const targetSessionId = activeSessionId;
    // 直接发送，不经过 input 状态
    agent.clearEvents();
    runningSessionIdRef.current = targetSessionId;
    processedEventCountRef.current = 0;
    toolCallIndexRef.current = new Map();
    setToolCallDecisions(new Map());
    setSessions((prev) =>
      prev.map((s) => (s.id === targetSessionId ? { ...s, isLoading: true, streamingAssistant: null } : s))
    );
    try {
      await agent.sendMessage(lastUserMsg, selectedModel, []);
    } catch (err) {
      console.error("重试发送失败:", err);
      const errMsg = err instanceof Error ? err.message : String(err);
      toast("error", `${t("chat.retry.failed")}: ${errMsg}`);
      // R9-BUG-002: 重试失败时清理 runningSessionIdRef 和 loading 状态，
      // 同时确保在会话可能已切换的情况下仍正确更新目标会话。
      runningSessionIdRef.current = null;
      setSessions((prev) =>
        prev.map((s) => (s.id === targetSessionId ? { ...s, isLoading: false } : s))
      );
    }
  }, [agent, activeSession.displayItems, activeSessionId, selectedModel, availableModels]);

  // R21-FIX-001: 保存工具调用决策到后端持久化
  const saveToolCallDecisions = useCallback(
    async (decisions: Map<string, "accepted" | "rejected">) => {
      try {
        const record: Record<string, string> = {};
        for (const [k, v] of decisions.entries()) {
          record[k] = v;
        }
        await invoke("save_tool_call_decisions", {
          toolCallDecisions: record,
          iterationCount: agent.currentIteration,
        });
      } catch (e) {
        console.warn("保存工具决策状态失败:", e);
      }
    },
    [agent.currentIteration]
  );

  // 接受文件修改：仅记录状态（修改已应用到磁盘）
  const handleAcceptToolCall = useCallback(
    (callId: string) => {
      setToolCallDecisions((prev) => {
        const next = new Map(prev);
        next.set(callId, "accepted");
        // R21-FIX-001: 持久化到后端
        saveToolCallDecisions(next);
        return next;
      });
    },
    [saveToolCallDecisions]
  );

  // 全部接受文件变更：更新所有文件编辑工具调用的状态为 accepted
  const handleAcceptAllToolCalls = useCallback(() => {
    setToolCallDecisions((prev) => {
      const next = new Map(prev);
      // 遍历所有显示项，找到文件编辑工具调用并标记为 accepted
      activeSession.displayItems.forEach((item) => {
        if (item.type === "tool_call" && isFileEditingTool(item.tool_name)) {
          const callId = item.call_id;
          if (callId) {
            next.set(callId, "accepted");
          }
        }
      });
      // R21-FIX-001: 持久化到后端
      saveToolCallDecisions(next);
      return next;
    });
  }, [activeSession.displayItems, saveToolCallDecisions]);

  // 拒绝文件修改：回滚到上一个检查点（即该工具调用之前的状态），并记录状态
  // isRejectingRef 防止双击"Reject"触发两次 rewind_last_checkpoint：
  // 第一次回滚后检查点已变更，第二次会撤销更早的编辑，误伤已接受的修改。
  // hasRejected 检查无效，因为 setToolCallDecisions 在 await invoke 之后才执行。
  const isRejectingRef = useRef(false);
  const handleRejectToolCall = useCallback(async (callId: string) => {
    if (agent.isRunning) {
      toast("error", t("chat.rollback.agent_running"));
      return;
    }
    if (isRejectingRef.current) {
      return; // 回滚进行中，忽略重复点击
    }
    // 防止连续多次拒绝：第一次回滚后检查点已变更，再次回滚会撤销更早的编辑，
    // 可能误伤已接受的修改。要求用户重新加载会话后再操作。
    const hasRejected = Array.from(toolCallDecisions.values()).some((v) => v === "rejected");
    if (hasRejected) {
      toast("warning", "已有一次回滚操作，请重新加载会话后再拒绝其他修改，以免撤销过多内容");
      return;
    }
    isRejectingRef.current = true;
    try {
      const result = await invoke<{
        success: boolean;
        checkpointId: string;
        restoredFiles: string[];
        deletedFiles: string[];
        message: string;
      }>("rewind_last_checkpoint");
      if (result.success) {
        setToolCallDecisions((prev) => {
          const next = new Map(prev);
          next.set(callId, "rejected");
          // R21-FIX-001: 持久化到后端
          saveToolCallDecisions(next);
          return next;
        });
        toast("success", result.message);
      } else {
        toast("error", result.message || t("chat.rollback.failed"));
      }
    } catch (err) {
      console.error("回滚失败:", err);
      toast("error", `${t("chat.rollback.failed")}: ${err}`);
    } finally {
      isRejectingRef.current = false;
    }
  }, [agent.isRunning, t, toolCallDecisions, saveToolCallDecisions]);

  // 回退到"本轮聊天之前的状态"（用户消息左侧回退按钮）
  // 对接后端 rewind_to_round：回滚文件 + 截断对话历史到该轮之前，随后重新加载会话。
  const isRollingBackRef = useRef(false);
  const handleRollbackRound = useCallback(
    async (roundIndex: number) => {
      if (agent.isRunning) {
        toast("error", t("chat.rollback.agent_running"));
        return;
      }
      if (isRollingBackRef.current) return; // 防止重复点击
      isRollingBackRef.current = true;
      const targetSessionId = activeSessionId;
      try {
        const result = await invoke<{
          success: boolean;
          roundIndex: number;
          restoredMessageCount: number;
          restoredFiles: string[];
          deletedFiles: string[];
          message: string;
        }>("rewind_to_round", { sessionId: targetSessionId, roundIndex });
        if (result.success) {
          // 回滚重载会话：单条思考展开集合一并清空（TUI 同口径：回滚清空）
          setExpandedReasoningIds(new Set());
          toast("success", result.message);
          // 重新加载会话，使对话历史与文件状态保持一致
          const detail = await invoke<SessionDetail>("get_session", { id: targetSessionId });
          if (!isMountedRef.current) return;
          latestLoadSessionIdRef.current = targetSessionId;
          await applyLoadedSession(detail);
        } else {
          toast("error", result.message || t("chat.rollback.failed"));
        }
      } catch (err) {
        console.error("回退到本轮聊天之前失败:", err);
        toast("error", `${t("chat.rollback.failed")}: ${err}`);
      } finally {
        isRollingBackRef.current = false;
      }
    },
    [agent.isRunning, t, activeSessionId, applyLoadedSession]
  );

  // 开始回放当前会话的事件流
  const startReplay = useCallback((sessionId: string) => {
    const events = sessionEventsRef.current.get(sessionId);
    if (!events || events.length === 0) {
      toast("error", t("chat.replay.no_events"));
      return;
    }
    if (agent.isRunning) {
      toast("error", t("chat.replay.agent_running"));
      return;
    }
    // 重置目标会话的显示状态以便从头回放
    setSessions((prev) =>
      prev.map((s) =>
        s.id === sessionId
          ? { ...s, displayItems: [], streamingAssistant: null, isLoading: false }
          : s
      )
    );
    toolCallIndexRef.current = new Map();
    processedEventCountRef.current = 0;
    agent.clearEvents();
    // v1.0.387：displayItems 清空后 _id 会从 m0 重新编号，Virtuoso 内部按 key
    // 缓存的条目测量/偏移是旧会话的，直接复用会导致渲染窗口错乱（反复挂载同一条
    // 历史 index、流式思考/工具卡片不渲染）。用 epoch 强制 Virtuoso 整体重挂载，
    // 以干净状态开始回放。
    setVirtuosoEpoch((n) => n + 1);
    setExpandedReasoningIds(new Set());
    // 回放也恢复任务进度（clearEvents 会清空 taskSteps）
    restoreTaskStepsFromEvents(events);
    setReplay({ sessionId, current: 0, total: events.length, speed: 1 });
  }, [agent, t, restoreTaskStepsFromEvents]);

  // 停止回放
  const stopReplay = useCallback(() => {
    if (replayTimerRef.current) {
      clearTimeout(replayTimerRef.current);
      replayTimerRef.current = null;
    }
    setReplay(null);
  }, []);

  // 调整回放速度
  const setReplaySpeed = useCallback((speed: 1 | 2 | 4) => {
    setReplay((prev) => (prev ? { ...prev, speed } : prev));
  }, []);

  // 回放事件流驱动器：当 replay.current 变化时，调度下一次事件追加
  useEffect(() => {
    if (!replay) return;
    const events = sessionEventsRef.current.get(replay.sessionId);
    if (!events) {
      setReplay(null);
      return;
    }
    if (replay.current >= replay.total) {
      // 回放完成
      setReplay(null);
      return;
    }
    const delay = REPLAY_SPEED_MS[replay.speed];
    const nextEvent = events[replay.current];
    replayTimerRef.current = setTimeout(() => {
      setSessions((prev) =>
        prev.map((session) => {
          if (session.id !== replay.sessionId) return session;
          const result = appendEvents(
            session.displayItems,
            session.streamingAssistant,
            toolCallIndexRef.current,
            [nextEvent],
            undefined,
            true // 回放历史提问不重算 deadline，避免重新倒计时
          );
          return {
            ...session,
            displayItems: result.items,
            streamingAssistant: result.streaming,
          };
        })
      );
      setReplay((prev) => (prev ? { ...prev, current: prev.current + 1 } : prev));
    }, delay);
    return () => {
      if (replayTimerRef.current) {
        clearTimeout(replayTimerRef.current);
        replayTimerRef.current = null;
      }
    };
  }, [replay]);

  // 组件卸载时清理回放定时器
  useEffect(() => {
    return () => {
      if (replayTimerRef.current) {
        clearTimeout(replayTimerRef.current);
        replayTimerRef.current = null;
      }
    };
  }, []);

  // 模型下拉的单行选项：选项值统一为 `provider/model`（区分不同提供商的同名模型，
  // 后端按前缀精确路由）；provider 为空（无分组信息的回退列表）时退回裸模型名。
  // v1.0.536：**显示**口径——分组内剥掉提供商前缀，其余原样展示；
  // 分组标题已标明提供商，选项里再带一遍
  // provider/ 长前缀会把真正的模型名挤到后面。仅显示层：value 与持久化/路由
  // 口径不变；title 悬浮保留完整选项值供核对；ambiguousHint 非空表示该显示名
  // 跨分组同名，补回「（提供商）」尾巴以满足同名可辨识（用户明确要求）。
  const renderModelOption = (
    model: string,
    provider: string,
    ambiguousHint?: string,
  ) => {
    const value = provider ? `${provider}/${model}` : model;
    let label = provider ? model : value;
    if (ambiguousHint && label !== value) {
      label = `${label}（${ambiguousHint}）`;
    }
    // 高亮判定始终用完整 value：同名不同提供商的项 value 不同，绝不互相高亮
    const active = value === selectedModel;
    return (
      <button
        key={value}
        type="button"
        title={label !== value ? value : undefined}
        onClick={() => applyModelSelection(value, provider)}
        className={`flex items-center gap-2 w-full px-3.5 py-2 text-left text-xs hover:bg-surface-hover transition-colors ${
          active
            ? "text-accent font-medium bg-accent/5"
            : "text-text-secondary"
        }`}
      >
        {active && <FiCheck className="w-3 h-3 flex-shrink-0" />}
        <span className="truncate">{label}</span>
      </button>
    );
  };

  return (
    <div className="flex flex-col h-full">
      {/* 回放进度条：仅当回放激活且作用于当前会话时显示 */}
      {replay && replay.sessionId === activeSessionId && (
        <div className="flex items-center gap-3 px-3.5 py-2 border-b border-divider bg-surface/70 text-xs">
          <span className="text-text-secondary whitespace-nowrap">
            {t("chat.replay.progress")} {replay.current}/{replay.total}
          </span>
          <div className="flex-1 h-1.5 bg-border rounded overflow-hidden">
            <div
              className="h-full bg-accent transition-all"
              style={{
                width: `${replay.total > 0 ? (replay.current / replay.total) * 100 : 0}%`,
              }}
            />
          </div>
          <div className="flex items-center gap-1">
            {([1, 2, 4] as const).map((s) => (
              <button
                key={s}
                onClick={() => setReplaySpeed(s)}
                className={`px-1.5 py-0.5 rounded ${
                  replay.speed === s
                    ? "bg-accent text-white"
                    : "bg-surface-hover text-text-secondary hover:bg-surface-active"
                }`}
                aria-label={`${t("chat.replay.speed")} ${s}x`}
                aria-pressed={replay.speed === s}
              >
                {s}x
              </button>
            ))}
          </div>
          <button
            onClick={stopReplay}
            className="flex items-center gap-1 px-2 py-0.5 rounded bg-error/20 text-error hover:bg-error/30 transition-colors"
            aria-label={t("chat.replay.stop_tooltip")}
          >
            <FiSquare className="w-3 h-3" />
            {t("chat.replay.stop")}
          </button>
        </div>
      )}

      {/* 第一行：会话标签栏（会话标签 + 新建 + 回放） */}
      <div className="flex items-center overflow-x-auto bg-surface-secondary/70 border-b border-divider">
        {sessions.map((session, tabIdx) => (
          <div
            key={session.id}
            className={`relative flex items-center gap-1.5 px-3 py-2.5 cursor-pointer text-xs transition-colors ${
              session.id === activeSessionId
                ? "bg-surface text-accent border-b-2 border-b-accent"
                : "text-text-secondary hover:bg-surface-hover"
            }`}
            aria-selected={session.id === activeSessionId}
            title={session.title}
            aria-label={session.title}
            onContextMenu={(e) => handleTabContextMenu(e, session)}
            {...accessibleClick(() => {
              setActiveSessionId(session.id);
              // 先把 Ctx 切到目标会话自己的值（无记录的真正新会话才归零），
              // 不能等事件流刷新：非运行态切换不会重新 get_session。
              applySessionContext(session.id);
              if (!agent.isRunning) {
                // 同步后端「当前会话」指针：send_message / 历史镜像 / 审批通道
                // 都以它为准，不同步会把切换后发的消息写进上一个会话。
                // 占位标签在后端尚无会话 id：传空串复位后端指针（旧实现把 "default"
                // 直接当会话 id 写进后端，后续消息全落进固定 id 的会话文件）。
                void invoke("switch_session", {
                  sessionId: backendSessionIdOf(session) ?? "",
                }).catch((e) => {
                  console.warn("切换后端会话失败:", e);
                });
                agent.clearEvents();
                // 恢复该会话的任务进度（clearEvents 会清空 taskSteps）：
                // 标签切换不重新 get_session，直接从缓存事件流恢复
                const cachedEvents = sessionEventsRef.current.get(session.id);
                if (cachedEvents) restoreTaskStepsFromEvents(cachedEvents);
                processedEventCountRef.current = 0;
                runningSessionIdRef.current = null;
                toolCallIndexRef.current = new Map();
              }
            })}
          >
            {/* 用 D1/D2 文字区分不同对话标签；悬停时通过原生 title 显示对话名；当前对话加粗 */}
            <span
              className={`select-none leading-none ${
                session.id === activeSessionId
                  ? "font-bold text-text"
                  : "font-medium text-text-secondary"
              }`}
            >
              D{tabIdx + 1}
            </span>
            {sessions.length > 1 && (
              <button
                onClick={(e) => {
                  e.stopPropagation();
                  handleCloseSession(session.id);
                }}
                className="text-text-tertiary hover:text-text rounded p-0.5 transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
              >
                <FiX className="w-3 h-3" />
              </button>
            )}
          </div>
        ))}
        <button
          onClick={() => void handleNewSession(false)}
          className="mx-1 rounded-md px-2.5 py-2 text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
          title={t("chat.new_session_short")}
        >
          <FiPlus className="w-4 h-4" />
        </button>
        {/* 回放按钮：仅当当前会话有可回放事件、Agent 未运行、未在回放中时显示 */}
        {sessionEventsRef.current.has(activeSessionId) &&
          !agent.isRunning &&
          !replay && (
            <button
              onClick={() => startReplay(activeSessionId)}
              className="flex items-center gap-1 text-xs px-2.5 py-1.5 ml-auto mr-1 rounded-md bg-surface-hover text-text-secondary hover:bg-surface-active hover:text-text transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
              title={t("chat.replay.tooltip")}
              aria-label={t("chat.replay.tooltip")}
            >
              <FiPlay className="w-3 h-3" />
              {t("chat.replay")}
            </button>
          )}
      </div>

      {/* 会话标签右键菜单（归档 + 停止生成 / 导出 / 关闭会话）
          样式与标题栏「工具 / 帮助」菜单保持一致：text-xs 菜单项、w-3.5 图标、
          px-3.5 py-2、h-px 分隔线。 */}
      {tabContextMenu && (() => {
        const target = tabContextMenu.session;
        const targetIdx = sessions.findIndex((s) => s.id === target.id);
        const leftTabs = targetIdx > 0 ? sessions.slice(0, targetIdx) : [];
        // 运行中的对话不能归档，菜单项也不显示（左侧批量只统计可归档的）
        const targetArchivable = !isTabRunning(target.id) && !!backendSessionIdOf(target);
        const archivableLeft = leftTabs.filter(
          (s) => !isTabRunning(s.id) && backendSessionIdOf(s)
        );
        // 关闭会话：至少保留一个标签，且运行中的标签不能关闭（与标签上的 X 按钮同口径）
        const canCloseTarget = sessions.length > 1 && !isTabRunning(target.id);
        const menuItemClass =
          "flex items-center gap-3 w-full px-3.5 py-2 text-left text-xs text-text hover:bg-surface-hover transition-colors";
        const menuIconClass = "shrink-0 w-3.5 h-3.5";
        return (
        <>
          {/* 点击遮罩关闭菜单。遮罩 z-[59] / 菜单 z-[60]：TODO 进度条所在的
              ToastContainer 是根层级 `fixed z-50`（其内部 z-[80] 被困在该堆叠
              上下文内，根层级只有 50），菜单必须 >50 才不被它遮挡；与标题栏
              下拉菜单同用 z-[60]，也高于仪表盘包装层 z-[55]。祖先链
              （relative/flex 均 z-auto）不产生堆叠上下文，此 z 直接参与根层级比较。 */}
          <div
            className="fixed inset-0 z-[59]"
            onClick={() => setTabContextMenu(null)}
            onContextMenu={(e) => {
              e.preventDefault();
              setTabContextMenu(null);
            }}
          />
          <div
            role="menu"
            aria-label={t("chat.tab_menu.menu_label")}
            className="fixed z-[60] min-w-[240px] max-w-[320px] rounded-xl border border-border bg-surface/95 backdrop-blur shadow-floating py-1.5"
            style={{ left: tabContextMenu.x, top: tabContextMenu.y }}
          >
            {/* 停止生成选项 - 只要 agent 正在运行就显示（不限定 activeSessionId）*/}
            {agent.isRunning && (
              <button
                role="menuitem"
                onClick={(e) => {
                  e.stopPropagation();
                  handleStopInference();
                  setTabContextMenu(null);
                }}
                className={`${menuItemClass} text-accent`}
              >
                <FiSquare className={`${menuIconClass} text-accent`} />
                {t("chat.tab_menu.stop")}
              </button>
            )}
            {targetArchivable && (
              <button
                role="menuitem"
                onClick={(e) => {
                  e.stopPropagation();
                  setTabContextMenu(null);
                  void handleArchiveTabs([target]);
                }}
                className={menuItemClass}
              >
                <FiArchive className={menuIconClass} />
                {t("chat.tab_menu.archive")}
              </button>
            )}
            {archivableLeft.length > 0 && (
              <button
                role="menuitem"
                onClick={(e) => {
                  e.stopPropagation();
                  setTabContextMenu(null);
                  void handleArchiveTabs(archivableLeft);
                }}
                className={menuItemClass}
              >
                <FiArchive className={menuIconClass} />
                {t("chat.tab_menu.archive_left", { count: archivableLeft.length })}
              </button>
            )}
            {/* 分隔线：上方归档菜单，下方导出菜单 */}
            <div className="h-px bg-border my-1 mx-2" />
            <div className="px-3.5 py-1 text-2xs text-text-tertiary truncate">
              {t("chat.export.title").replace("{title}", target.title || "D")}
            </div>
            <button
              role="menuitem"
              onClick={(e) => {
                e.stopPropagation();
                handleExportTab(target, "html");
              }}
              className={menuItemClass}
            >
              <FiDownload className={menuIconClass} />
              {t("chat.export.html")}
            </button>
            <button
              role="menuitem"
              onClick={(e) => {
                e.stopPropagation();
                handleExportTab(target, "markdown");
              }}
              className={menuItemClass}
            >
              <FiDownload className={menuIconClass} />
              {t("chat.export.markdown")}
            </button>
            {canCloseTarget && (
              <>
                {/* 分隔线：结束（关闭）会话固定放最下面一项 */}
                <div className="h-px bg-border my-1 mx-2" />
                <button
                  role="menuitem"
                  onClick={(e) => {
                    e.stopPropagation();
                    setTabContextMenu(null);
                    handleCloseSession(target.id);
                  }}
                  className={menuItemClass}
                >
                  <FiX className={menuIconClass} />
                  {t("chat.tab_menu.close")}
                </button>
              </>
            )}
          </div>
        </>
        );
      })()}

      {/* 第二行：当前对话名 + 右侧历史下拉箭头 */}
      <div className="flex items-center justify-between gap-2 pl-4 pr-2.5 py-2 border-b border-divider bg-surface/55">
        <div className="flex items-center gap-2 min-w-0">
          <FiMessageSquare className="w-3.5 h-3.5 text-text-tertiary flex-shrink-0" />
          <span className="text-xs font-semibold text-text truncate">{activeSession.title}</span>
        </div>
        <div className="relative flex-shrink-0" ref={historyRef}>
          <button
            type="button"
            onClick={() => {
              // 每次展开都重新拉取：列表须反映"当前项目"的最新会话。
              // 旧逻辑只在首次展开时加载一次，切项目/新对话后再展开仍显示
              // 旧集合（或启动时 project_root 未就绪导致的空列表），表现为
              // "看不到最近同项目的对话历史"。
              if (!historyOpen) loadHistory();
              setHistoryOpen((v) => !v);
            }}
            className="flex items-center gap-0.5 rounded-md px-2 py-1.5 text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
            aria-label={t("chat.history")}
            aria-expanded={historyOpen}
            title={t("chat.history")}
          >
            <FiClock className="w-3.5 h-3.5" />
            <FiChevronDown className={`w-3 h-3 transition-transform ${historyOpen ? "rotate-180" : ""}`} />
          </button>
          {historyOpen && (
            <div className="absolute right-0 top-full mt-1.5 z-[60] w-72 max-h-80 overflow-y-auto rounded-xl border border-border bg-surface/95 backdrop-blur shadow-floating">
              <div className="px-3 py-1.5 text-xs font-medium text-text-secondary border-b border-border">
                {t("chat.history")}
              </div>
              {historyLoading ? (
                <div className="px-3 py-3 text-xs text-text-tertiary text-center">{t("chat.loading")}</div>
              ) : historySessions.length === 0 ? (
                <div className="px-3 py-3 text-xs text-text-tertiary text-center">{t("chat.history.empty")}</div>
              ) : (
                groupedHistorySessions.map((group) => (
                  <div key={group.label}>
                    <div className="px-3 py-1 text-2xs font-medium text-warning bg-surface-active/60 border-b border-border/40 flex items-center gap-1.5">
                      <FiFolder className="w-3 h-3 flex-shrink-0" />
                      <span className="truncate" title={`项目：${group.label}`}>
                        {group.label}
                      </span>
                      <span className="text-text-tertiary">({group.sessions.length})</span>
                    </div>
                    {group.sessions.map((meta) => (
                      <button
                        key={meta.id}
                        type="button"
                        onClick={() => handleLoadFromHistory(meta)}
                        className={`flex flex-col gap-0.5 w-full px-3 py-2 text-left hover:bg-surface-hover transition-colors ${
                          meta.id === activeSessionId ? "bg-surface-active" : ""
                        }`}
                      >
                        <span className="text-xs text-text truncate">
                          {meta.title || t("chat.new_session")}
                          {meta.archived && (
                            <span className="ml-1 rounded bg-surface-active px-1 text-2xs text-text-tertiary">
                              {t("chat.history.archived")}
                            </span>
                          )}
                        </span>
                        <span className="text-2xs text-text-tertiary">
                          {meta.messageCount} {t("chat.history.messages")} · {formatHistoryTime(meta.updatedAt)}
                        </span>
                      </button>
                    ))}
                  </div>
                ))
              )}
            </div>
          )}
        </div>
      </div>

      {/* 消息列表（Virtuoso 虚拟化，支持长对话性能）
          ref 供发布「聊天内容区上边缘」锚点：右上角任务进度条用它定位，
          保证顶边刚好贴齐而不会压住上面的标签行（见 utils/chatAnchor.ts） */}
      <div ref={chatAreaRef} className="relative flex-1">
        {/* v1.0.199：上滚渲染历史消息时的顶部占位提示（动态图标 + 文案），掩盖虚拟化测量抖动 */}
        {loadingOlderMessages && (
          <div
            className="absolute top-2 left-1/2 -translate-x-1/2 z-20 pointer-events-none fade-in"
            role="status"
            aria-live="polite"
          >
            <div className="flex items-center gap-2 px-3 py-1.5 rounded-full bg-surface-active/90 border border-border shadow-sm text-xs text-text-secondary">
              <FiLoader className="w-3.5 h-3.5 animate-spin text-accent" />
              <span>正在加载历史聊天内容…</span>
            </div>
          </div>
        )}
        {activeSession.displayItems.length === 0 &&
        !activeSession.streamingAssistant?.content &&
        !activeSession.streamingAssistant?.reasoning ? (
          <div className="flex items-center justify-center h-full text-text-tertiary text-base">
            <div className="text-center">
              <FiMessageSquare className="w-8 h-8 mx-auto mb-2 text-text-tertiary" />
              <p>{t("chat.placeholder")}</p>
              <p className="text-xs mt-1 text-text-tertiary">
                {sendEnterMode === "enter" ? t("chat.send.hint_enter") : t("chat.send.hint_ctrl_enter")}
              </p>
            </div>
          </div>
        ) : (
          <Virtuoso
            key={`chat-virtuoso-${virtuosoEpoch}`}
            ref={virtuosoRef}
            className="h-full"
            scrollerRef={bindScrollerListeners}
            // v1.0.387：流式期间只要用户没有主动滚离底部（滚轮/触摸/键盘/滚动条），
            // 就持续跟随最新输出。流式追加导致的高度重算、smooth 动画滞后由
            // atBottomStateChange 侧忽略，不会再误停跟随。
            followOutput={() => {
              if (!streamActive || isUserAwayFromBottomRef.current) return false;
              // 惯性滚动未静止前不自动跟随：新 token 到达触发的 instant 跳底
              // 同样会拦腰打断用户的快速滚动并造成渲染窗口错乱。
              if (Date.now() - lastScrollMoveAtRef.current < 300) return false;
              // 宣告接下来的 scroll 事件是程序贴底：打开免疫窗口，阻止
              // onScroll 把本次跟随误记为"用户/惯性滚动"而锁死后续跟随。
              programmaticFollowUntilRef.current = Date.now() + 150;
              return "auto";
            }}
            atBottomStateChange={(isAtBottom) => {
              if (isAtBottom) {
                // 用户回到底部（显式点击或自然滚回）→ 解除标记
                isUserAwayFromBottomRef.current = false;
                setShowScrollBottomBtn(false);
                return;
              }
              if (!streamActive) return;
              // 仅当离底发生在用户真实滚动输入的手势有效期内，或滚动条拖拽按下中，
              // 才认定为"用户主动查看历史"并暂停跟随；程序跟随/高度增长造成的
              // 瞬时离底忽略，避免流式输出中途跟随被误杀。
              // （主判定已改到 onScroll 里按真实上移判定，这里是双保险。）
              const recentUserInput =
                Date.now() - lastUserInteractAtRef.current < USER_SCROLL_GESTURE_MS ||
                scrollerPointerDownRef.current;
              if (recentUserInput) {
                isUserAwayFromBottomRef.current = true;
                setShowScrollBottomBtn(true);
              }
            }}
            // 给 Virtuoso 一个最小条目高度估算，减少可变高度消息导致的滚动位置跳变

            // v1.0.382：未测量条目（快速滚轮时刚进入渲染窗口的历史消息）的高度估算。
            // 缺省值偏小（约 0~元素初始高度）会让 Virtuoso 先按错误高度排版、实测后
            // 再整体修正，快速滚动时表现为列表上下猛跳/抖动。消息气泡多为 50~200px，
            // 取 120 作为先验，实测高度到达后 Virtuoso 会自动平滑修正。
            defaultItemHeight={120}

            // 滚动抖动：预渲染视口上/下方缓冲区的条目，让条目在被滚入视口
            // 之前就已挂载并完成高度测量，避免虚拟化"滚到边缘才临时挂载 → 测量 → 布局
            // 跳动"导致的空白/闪烁/抖动。
            // v1.0.387：流式/回放期间给极大缓冲（等价于全量挂载）。Virtuoso 对已
            // 卸载的条目只能按 defaultItemHeight 估算，长会话里工具卡片真实高度
            // 远大于估算值，内部总高与真实高度持续偏差上千 px，导致一切贴底定位
            // API 都停在距底部一大截的位置。全量挂载/实测后定位即真实底部；流式
            // 结束自动恢复 800px 常规虚拟化（聊天条目轻量，几百个全挂载无压力）。
            increaseViewportBy={
              streamActive || viewportPinnedExpanded
                ? { top: 100_000, bottom: 100_000 }
                : { top: 800, bottom: 800 }
            }
            rangeChanged={({ startIndex }) => {
              // 圆点高亮不再由本回调推导：流式期 increaseViewportBy 达 100k px，
              // 挂载窗口远大于视口，视口内滚动时本回调根本不触发（圆点会冻结）。
              // 已改为 scroller 原生 scroll 事件 + 视口中心 DOM 命中（见
              // computeDotFromScroll），任何挂载缓冲下都能实时跟随。
              // 此处仅保留"上滚渲染未测量历史条目"的占位动画。

              // v1.0.199：startIndex 减小 = 正在向上滚动渲染更早的历史消息
              const prev = prevStartIndexRef.current;
              prevStartIndexRef.current = startIndex;
              if (prev !== null && startIndex < prev) {
                setLoadingOlderMessages(true);
                if (loadingOlderTimerRef.current) clearTimeout(loadingOlderTimerRef.current);
                // startIndex 稳定 400ms 后视为渲染完成，隐藏占位提示
                loadingOlderTimerRef.current = setTimeout(() => {
                  setLoadingOlderMessages(false);
                  loadingOlderTimerRef.current = null;
                }, 400);
              }
            }}
            data={renderItems}
            computeItemKey={(index, item) => getItemId(item as ChatDisplayItem, index)}
            itemContent={(index, item) => {
              const typedItem = item as ChatDisplayItem;
              const callId = typedItem.type === "tool_call" ? (typedItem.call_id || String(index)) : "";
              const decision = callId ? toolCallDecisions.get(callId) : undefined;              // v1.0.300: isFinalAssistantMessage 已废弃。
              // 历史上用于检查助手消息后是否还有 tool_call/assistant 来防止模型早期
              // 用 <summary-start> 包装计划导致误判。但 renderItems 竞态下会误判为 false，
              // 导致总结不格式化（关 APP 重开才恢复）。现在由 finalizeFinishedTurn 兜底。

              return (
                <div
                  className="px-3 py-1.5"
                  // 供原生 scroll 监听按视口中心反推当前圆点（流式期
                  // rangeChanged 不触发，见 computeDotFromScroll）
                  data-item-index={index}
                  data-user-dot={
                    typedItem.type === "user"
                      ? roundIndexByRenderIndex.get(index)
                      : undefined
                  }
                >
                  <MessageItem
                    item={typedItem}
                    index={index}
                    isStreaming={index === streamingIdx}
                    streamingLikelySummary={
                      index === streamingIdx
                        ? activeSession.streamingAssistant?.likelySummary
                        : undefined
                    }
                                        isExpanded={expandedTools.has(
                      typedItem.type === "tool_call" ? callId : ""
                    )}
                    onToggleExpand={toggleToolExpand}
                    expandedToolIds={
                      typedItem.type === "process_collapse" ? expandedTools : undefined
                    }
                    onApproval={handleApproval}
                    isRunning={agent.isRunning}
                    onRetry={typedItem.type === "error" ? () => handleRetry(index) : undefined}
                    onAccept={
                      typedItem.type === "tool_call" && isFileEditingTool(typedItem.tool_name)
                        ? () => handleAcceptToolCall(callId)
                        : undefined
                    }
                    onReject={
                      typedItem.type === "tool_call" && isFileEditingTool(typedItem.tool_name)
                        ? () => handleRejectToolCall(callId)
                        : undefined
                    }
                    acceptRejectState={decision ?? "none"}
                    roundIndex={
                      typedItem.type === "user"
                        ? roundIndexByRenderIndex.get(index)
                        : undefined
                    }
                    onRollback={typedItem.type === "user" ? handleRollbackRound : undefined}
                    onAskUserAnswer={handleAskUserAnswer}
                    askUserAnswered={
                      typedItem.type === "ask_user"
                        ? answeredAskUserIds.has(typedItem.call_id)
                        : false
                    }
                    permissionResolved={
                      typedItem.type === "permission" && typedItem.id
                        ? resolvedPermissionIds.has(typedItem.id)
                        : false
                    }
                    reasoningPreviewLen={effectiveReasoningPreviewLen}
                    hideThinking={hideThinking}
                    expandedReasoningIds={expandedReasoningIds}
                    onToggleReasoningExpand={toggleReasoningExpand}
                    selfCorrected={
                      typedItem.type === "tool_call" && typedItem.status === "error"
                        ? retriedToolCalls.has(typedItem.call_id || String(index))
                        : false
                    }
                    msgAnchorId={getMessageAnchorId(typedItem) ?? undefined}
                    msgFocused={!!focusedMsgAnchor && focusedMsgAnchor === getMessageAnchorId(typedItem)}
                    conflictFiles={
                      typedItem.type === "tool_call" && typedItem.call_id
                        ? fileEditWarnings.get(typedItem.call_id) ?? []
                        : []
                    }
                    isFirstAfterUser={
                      typedItem.type === "assistant" &&
                      index > 0 &&
                      renderItems[index - 1]?.type === "user"
                    }
                    summarySlot={
                      typedItem.type === "task_summary"
                        ? (() => {
                            // 该 task_summary 在本会话中的轮次序号（0 起，跨渲染稳定）
                            const ordinal = summaryIndices.indexOf(index);
                            const snapshotKey = `${activeSessionId}#${ordinal}`;
                            const isLatest = index === latestSummaryIndex;
                            return (
                              <SummaryChangesCard
                                key={snapshotKey}
                                agent={agent}
                                interactive={isLatest}
                                cachedSnapshot={summarySnapshots[snapshotKey] ?? null}
                                onSnapshotCached={(s) => cacheSummarySnapshot(snapshotKey, s)}
                                onAcceptAllChanges={handleAcceptAllToolCalls}
                              />
                            );
                          })()
                        : undefined
                    }
                    processExpanded={
                      typedItem.type === "process_collapse"
                        ? expandedProcessIds.has(getItemId(typedItem, index))
                        : false
                    }
                    onToggleProcessExpand={
                      typedItem.type === "process_collapse" ? toggleProcessExpand : undefined
                    }
                  />
                </div>
              );
            }}
            components={{
              Footer: () => {
                // 任务被中断提醒：输出停止后，在内容之后另起一行显示深黄字提示
                if (agent.interruptReason && !agent.isRunning) {
                  return (
                    <div className="px-4 py-2">
                      <span className="text-base font-medium text-warning">
                        ⚠ {agent.interruptReason}
                      </span>
                    </div>
                  );
                }
                const showWaitingIndicator =
                  activeSession.isLoading &&
                  !activeSession.streamingAssistant?.content &&
                  !activeSession.streamingAssistant?.reasoning;
                if (!showWaitingIndicator) return null;
                // 最终结论已输出、后端正在做无输出流的多维度自动审查时，
                // 明确提示"自动审查中：{dimension}"，避免用户误以为任务卡死
                // 在"思考中"（每维度一次 LLM 调用，期间不流出任何 token）。
                const review = agent.activeReview;
                const toolStatusText = activeRunningTool
                  ? activeRunningTool.tool_name === "run_command"
                    ? t("chat.tool.running_command")
                    : t("chat.tool.running_tool", { name: activeRunningTool.tool_name })
                  : null;
                const statusText = review
                  ? t("chat.review.running", {
                      dimension: review.dimension || "…",
                      index: review.index,
                    })
                  : toolStatusText || t("chat.thinking");
                return (
                  <div className="px-3 py-2 flex items-start" role="status" aria-live="polite" aria-label={statusText}>
                    {/* 思考状态不再包一层背景框，让「状态 + 提示」保持沉浸感；
                        自动审查仍是独立状态，保留浅色底以区分。 */}
                    <div className={`min-w-0 text-base flex items-center gap-2 ${review ? "rounded-lg bg-accent/10 px-3 py-2 text-accent" : "text-text-secondary"}`}>
                      <span className={`w-4 h-4 border-2 rounded-full animate-spin ${review ? "border-accent/30 border-t-accent" : "border-text-tertiary/30 border-t-text-secondary"}`} />
                      <span className="shrink-0">{statusText}</span>
                      {/* 状态文字右侧轮换提示：每 3.5 秒一条，可在设置→外观关闭、自定义内容与字号字体；
                          无论当前是思考中/执行命令中/执行工具中/自动审查中都显示 */}
                      <ThinkingTip />
                    </div>
                  </div>
                );
              },
            }}
          />
        )}
        {/* 右侧纵向圆点导航：每一点对应一轮用户消息，悬停显示前 100 字预览（最多 7 行），点击精准跳转 */}
        {userMessagePositions.length > 0 && (
          <div
            className="absolute right-1.5 top-1/2 -translate-y-1/2 z-10 flex flex-col items-center gap-1.5 select-none"
            aria-label={t("chat.nav.dots")}
          >
            {userMessagePositions.map((pos, i) => (
              <div key={i} className="group relative">
                <button
                  type="button"
                  onClick={() => {
                    // 点击圆点 = 显式定位：抑制后续滚动推导覆盖，直到用户滚离目标位置
                    explicitDotRef.current = true;
                    setActiveDot(i);
                    // 立即跳一次，先给出视觉反馈
                    virtuosoRef.current?.scrollToIndex({ index: pos.index, align: "center" });
                    // v1.0.343：Virtuoso 虚拟化下首次跳转常因未测量条目的高度估算偏差而
                    // 定位不准（表现为"展开过程后圆点位置不准确"）。分帧重发滚动指令，
                    // 让条目完成高度测量后再次校正到精确中心；
                    // 重发期间 explicitDotRef 保持 true，防止中间态触发滚动推导覆盖。
                    [30, 150, 400].forEach((d) => {
                      setTimeout(() => {
                        virtuosoRef.current?.scrollToIndex({ index: pos.index, align: "center" });
                        if (d >= 400) {
                          explicitDotRef.current = false;
                          // 释放显式定位后按实际落点校准一次（程序化滚动期间
                          // scroll 事件可能因 rAF 合并而漏掉最后一帧）
                          computeDotFromScroll();
                        }
                      }, d);
                    });
                  }}
                  className="relative w-4 h-4 flex items-center justify-center focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent rounded"
                  aria-label={pos.preview}
                >
                  {/* 圆点：全不透明度 + 描边，保证在三种主题下都清晰可见；悬停放大并高亮。
                      高亮项 = 当前 activeDot（点击或滚动到对应轮次），无点击时默认高亮最新一轮。 */}
                  <span
                    className={`w-2 h-2 rounded-full border transition-all ${
                      i === activeDot
                        ? "bg-accent border-accent"
                        : "bg-transparent border-accent/60"
                    } group-hover:bg-accent group-hover:border-accent group-hover:scale-150`}
                  />
                </button>
                {/* 过桥热区：盖住圆点与标签之间的 4px 空隙，鼠标从圆点滑入标签全程悬停不中断。
                    必须放在 button 之外（本 wrapper 之内）：桥上按下/松开不会触发跳转点击。
                    高度与按钮同高（16px < 22px 圆点间距）：相邻圆点的桥互不重叠，
                    否则在圆点上/下沿悬停会命中邻居的桥、误触发邻居的标签。 */}
                <span
                  aria-hidden
                  className="absolute right-full top-1/2 -translate-y-1/2 h-4 w-1"
                />
                {/* 悬停标签：前 100 字，-webkit-line-clamp 硬截断最多 7 行。
                    在 button 之外故可拖选文字且不会误触跳转；选后用系统快捷键（Ctrl+C）复制。
                    隐藏态必须 pointer-events-none：相邻标签的盒子垂直方向大量重叠，
                    若隐藏标签仍可命中，悬停会被 DOM 更靠后的邻居标签截走，
                    表现为「当前标签消失、其它圆点的标签弹出」。仅在显示后（group-hover）才可交互。
                    w-max + max-w-[200px]：短文本按内容收缩，长文本按 ~15 字/行折行（100 字 ≈ 7 行）；
                    mr-1 = 标签右缘离按钮盒 4px；标签仅在悬停可见，此时圆点放大到 12px
                    （可见边缘距按钮盒 2px），故标签右缘离小圆点恰为 6px。 */}
                <span className="absolute right-full top-1/2 -translate-y-1/2 mr-1 w-max max-w-[200px] rounded bg-surface border border-border px-2 py-1 text-xs text-text shadow select-text break-words opacity-0 pointer-events-none group-hover:opacity-100 group-hover:pointer-events-auto transition-opacity [display:-webkit-box] [-webkit-box-orient:vertical] [-webkit-line-clamp:7] overflow-hidden">
                  {pos.preview}
                </span>
              </div>
            ))}
          </div>
        )}
        {/* v1.0.387：流式/回放期间仅当用户主动滚离底部（滚轮/触摸/键盘/滚动条）时
            才显示"回到底部"浮动按钮；程序跟随滞后不再误触发。
            - 点击后：回到底部 + 重置滚离标记，让 followOutput 恢复正常跟随 */}
        {showScrollBottomBtn && streamActive && (
          <button
            type="button"
            onClick={() => {
              isUserAwayFromBottomRef.current = false;
              setShowScrollBottomBtn(false);
              // 流式期间全量挂载实测，scrollToIndex 定位即真实底部
              virtuosoRef.current?.scrollToIndex({
                index: "LAST",
                align: "end",
                behavior: "smooth",
              });
            }}
            className="absolute bottom-4 left-1/2 -translate-x-1/2 z-20
                       flex items-center gap-1.5 px-3 py-1.5 rounded-full
                       bg-surface border border-border shadow-lg
                       text-xs text-text-secondary hover:text-text hover:bg-surface-hover
                       transition-all duration-150 hover:scale-105"
            aria-label="回到底部"
            title="回到底部（流式输出中已停止自动跟随）"
          >
            <FiChevronDown className="w-3.5 h-3.5" />
            <span>回到底部</span>
            {activeSession.streamingAssistant?.content && (
              <span className="w-2 h-2 rounded-full bg-accent animate-pulse" />
            )}
          </button>
        )}
      </div>
      {/* v1.0.324：文件变动卡片已移入消息流（每轮任务完成总结之后内联渲染），不再固定底部 */}
      <div className="flex flex-col p-2 min-h-0 overflow-visible">{/* QueuedMessages: 指令排队面板 —— Agent 运行中发送的消息在此排队，默认任务结束后按序自动发送；支持拖拽排序 / 插话(立即注入) / 撤回(退回编辑)；注意：不能 overflow-hidden，否则模型选择下拉（absolute bottom-full 向上弹出）会被裁掉 */}
        {/* 子智能体运行条：有子智能体运行时固定显示在聊天框底部一行，轮播各子智能体动作 */}
        <SubagentActivityBar />
        {steerItems.length > 0 && (
          <div className="mb-2 max-h-40 overflow-auto rounded border border-border/60 bg-surface/40">
            <ul className="divide-y divide-border/40">
              {steerItems.map((s, idx) => {
                const isCompact = s.id.startsWith("compact-");
                const statusText =
                  s.status === "pending"
                    ? "排队中"
                    : s.status === "sending"
                    ? "发送中…"
                    : s.status === "received"
                    ? "已发送"
                    : "发送失败";
                const statusColor =
                  s.status === "pending"
                    ? "text-warning"
                    : s.status === "sending"
                    ? "text-info"
                    : s.status === "received"
                    ? "text-success"
                    : "text-error";
                const dotColor =
                  s.status === "pending"
                    ? "bg-warning"
                    : s.status === "sending"
                    ? "bg-info"
                    : s.status === "received"
                    ? "bg-success"
                    : "bg-error";
                return (
                  <li
                    key={s.id}
                    draggable={!isCompact && (s.status === "pending" || s.status === "sending")}
                    onDragStart={() => {
                      dragIndexRef.current = idx;
                    }}
                    onDragOver={(e) => {
                      if (!isCompact) e.preventDefault();
                    }}
                    onDrop={(e) => {
                      if (isCompact) return;
                      e.preventDefault();
                      const from = dragIndexRef.current;
                      dragIndexRef.current = null;
                      if (from != null) handleReorder(from, idx);
                    }}
                    className={`flex items-center gap-1.5 px-2 py-1.5 text-xs ${
                      !isCompact ? "cursor-grab active:cursor-grabbing" : ""
                    }`}
                  >
                    {!isCompact && (
                      <FiMenu
                        className="w-3.5 h-3.5 text-text-tertiary shrink-0"
                        aria-hidden
                      />
                    )}
                    <span className={`w-1.5 h-1.5 rounded-full shrink-0 ${dotColor}`} aria-hidden />
                    <span className="flex-1 truncate text-text-secondary" title={s.text}>
                      {s.text}
                      {s.images && s.images.length > 0 && (
                        <span className="ml-1 text-text-tertiary">[图]</span>
                      )}
                    </span>
                    {isCompact ? (
                      <span className={`shrink-0 text-2xs ${statusColor}`}>{statusText}</span>
                    ) : s.status === "pending" || s.status === "sending" ? (
                      <span className="flex items-center gap-1 shrink-0">
                        <button
                          type="button"
                          onClick={() => handleInterject(s)}
                          disabled={!agent.isRunning || isLocalCommand(s.text)}
                          className="px-1.5 py-0.5 rounded text-2xs text-accent hover:bg-accent/15 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                          title={
                            isLocalCommand(s.text)
                              ? "斜杠 / dsh 命令是端上操作，不能插话给模型；本轮结束后按命令执行"
                              : "插话：立即发送给正在执行的任务"
                          }
                        >
                          插话
                        </button>
                        <button
                          type="button"
                          onClick={() => handleWithdraw(s)}
                          className="px-1.5 py-0.5 rounded text-2xs text-text-secondary hover:bg-surface-hover transition-colors"
                          title="撤回：退回输入框重新编辑"
                        >
                          撤回
                        </button>
                      </span>
                    ) : (
                      <span className="flex items-center gap-1 shrink-0">
                        <span className={`text-2xs ${statusColor}`}>{statusText}</span>
                        <button
                          type="button"
                          onClick={() =>
                            updateSteerItems(steerItemsRef.current.filter((x) => x.id !== s.id))
                          }
                          className="p-0.5 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
                          title="移除"
                          aria-label="移除"
                        >
                          <FiX className="w-3 h-3" />
                        </button>
                      </span>
                    )}
                  </li>
                );
              })}
            </ul>
          </div>
        )}
        {/* 粘贴图像预览 */}
        {pastedImages.length > 0 && (
          <div className="flex flex-wrap gap-2 mb-2 p-2 bg-surface-active/50 rounded">
            {pastedImages.map((img, index) => (
              <div key={img.id} className="relative group">
                <img
                  src={img.preview_url}
                  alt={`${t("chat.paste_image")} ${index + 1}`}
                  className="w-20 h-20 object-cover rounded border border-border"
                />
                <button
                  onClick={() => handleRemoveImage(index)}
                  className="absolute -top-1 -right-1 w-5 h-5 flex items-center justify-center bg-error text-white rounded-full opacity-0 group-hover:opacity-100 transition-opacity"
                  title={t("chat.remove_image")}
                  aria-label={`${t("chat.remove_image")} ${index + 1}`}
                >
                  <FiX className="w-3 h-3" />
                </button>
              </div>
            ))}
          </div>
        )}
        <div className={`relative flex-1 min-h-0 flex flex-col ${inputExpanded ? "min-h-[235px]" : "min-h-[135px]"}`}>
          {slashOpen && slashSuggestions.length > 0 && (
            <div className="absolute bottom-full left-0 right-0 mb-1.5 max-h-48 overflow-auto bg-surface/95 backdrop-blur border border-border rounded-xl shadow-floating z-50 py-1">
              {slashSuggestions.map((s, i) => (
                <div
                  key={s.name}
                  className={`flex items-center gap-2 px-3 py-1.5 cursor-pointer text-xs ${
                    i === slashIndex ? "bg-accent text-white" : "text-text hover:bg-surface-hover"
                  }`}
                  onMouseEnter={() => setSlashIndex(i)}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    setInput(`/${s.name} `);
                    setSlashOpen(false);
                  }}
                >
                  <span className="font-mono">/{s.name}</span>
                  <span
                    className={`px-1 rounded text-2xs ${
                      i === slashIndex
                        ? "bg-white/20"
                        : SLASH_CATEGORY_TONE[s.category] ?? "bg-surface-hover text-text-secondary"
                    }`}
                  >
                    {t(SLASH_CATEGORY_LABEL[s.category] ?? "slash.category.utility")}
                  </span>
                  <span className="text-text-tertiary truncate">{s.desc}</span>
                </div>
              ))}
            </div>
          )}
          {refOpen && refCandidates.length > 0 && (
            <div
              className={`absolute bottom-full left-0 right-0 mb-1.5 overflow-auto bg-surface/95 backdrop-blur border border-border rounded-xl shadow-floating z-50 py-1 ${
                refKind === "skill" ? "max-h-[70vh]" : "max-h-48"
              }`}
              role="listbox"
              aria-label="@ 引用候选"
            >
              {refCandidates.map((c, i) => (
                <div
                  key={`${c.label}-${i}`}
                  role="option"
                  aria-selected={i === refIndex}
                  className={`flex items-center gap-2 px-3 py-1.5 cursor-pointer text-xs ${
                    i === refIndex ? "bg-accent text-white" : "text-text hover:bg-surface-hover"
                  }`}
                  onMouseEnter={() => setRefIndex(i)}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    insertRefCandidate(c);
                  }}
                >
                  {/* 名称列：完整显示（shrink-0 不被压缩），描述列占剩余空间截断 */}
                  <span className="font-semibold shrink-0">{c.label}</span>
                  <span className={`shrink min-w-0 truncate ${i === refIndex ? "text-white/70" : "text-text-tertiary"}`}>
                    {c.detail}
                  </span>
                </div>
              ))}
            </div>
          )}
          {/* 展开/收起按钮：位于输入框右上角 */}
          <button
            type="button"
            onClick={() => {
              setInputExpanded(!inputExpanded);
            }}
            className="absolute top-1 right-1 z-10 p-1 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
            title={inputExpanded ? "收起输入框" : "展开输入框"}
            aria-label={inputExpanded ? "收起输入框" : "展开输入框"}
          >
            {inputExpanded ? (
              <FiChevronDown className="w-3.5 h-3.5" />
            ) : (
              <FiChevronUp className="w-3.5 h-3.5" />
            )}
          </button>
          {/* v1.0.460：输入区边框容器——文字区与底部工具/模型/发送收进同一边框（对标主流
              code 工具）。边框用 1px（不再是 .input 的 border-2 粗边）；文字区透明、无
              自身边框，多行文字在区内滚动，不会压到最下方的工具栏行 */}
          <div className="flex flex-col flex-1 min-h-0 rounded-xl border border-border bg-surface shadow-sm transition-colors focus-within:border-accent/50 focus-within:ring-2 focus-within:ring-accent/10">
            {/* 右侧 pr = 12px 常规内边距 + 15px，避开右上角约 26px 宽的展开按钮 */}
            <textarea
              ref={textareaRef}
              value={input}
              onChange={handleInputChange}
              onKeyDown={handleKeyDown}
              onPaste={handlePaste}
              placeholder={t("chat.input.placeholder")}
              rows={1}
              className="w-full flex-1 min-h-0 resize-none overflow-y-auto bg-transparent pl-3 pr-[27px] pt-2.5 pb-1 leading-relaxed text-sm text-text outline-none placeholder:text-text-tertiary"
            />
            {/* 底部工具栏：引用 / @ / 图片 / 模型选择 / 发送 */}
            <div className="flex items-center justify-between shrink-0 px-2 pt-1 pb-1.5">
            <div className="flex items-center gap-1">
              <button
                type="button"
                onClick={() => {
                  const pos = textareaRef.current?.selectionStart ?? input.length;
                  const before = input.slice(0, pos);
                  const after = input.slice(pos);
                  const newValue = `${before}@`;
                  setInput(newValue + after);
                  setTimeout(() => {
                    if (textareaRef.current) {
                      const newPos = pos + 1;
                      textareaRef.current.selectionStart = newPos;
                      textareaRef.current.selectionEnd = newPos;
                      textareaRef.current.focus();
                      openReferenceCandidates(newValue + after, newPos);
                    }
                  }, 0);
                }}
                className="p-1.5 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
                title="@ 引用"
                aria-label="@ 引用"
              >
                <FiAtSign className="w-4 h-4" />
              </button>
              <button
                type="button"
                onClick={handleImageUploadClick}
                className="p-1.5 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
                title="选择图片上传（也可直接 Ctrl+V 粘贴）"
                aria-label="选择图片上传"
              >
                <FiImage className="w-4 h-4" />
              </button>
              {/* 隐藏文件输入：供"选择图片上传"按钮触发本地选图 */}
              <input
                ref={imageInputRef}
                type="file"
                accept="image/*"
                multiple={false}
                style={{ display: "none" }}
                onChange={handleImageFileChange}
              />
              {/* 手动终止 LLM 执行：仅在 Agent 运行中显示，点击立即中断当前推理 */}
              {agent.isRunning && (
                <button
                  type="button"
                  onClick={handleStopInference}
                  className="p-1.5 rounded text-error hover:text-error hover:bg-error/10 transition-colors"
                  title="终止LLM执行"
                  aria-label="终止LLM执行"
                >
                  <FiSquare className="w-4 h-4" />
                </button>
              )}
              {/* DEV-only: 注入模拟流式推理事件，测试思考过程折叠/展开流畅性 */}
              {import.meta.env.DEV && (
                <button
                  type="button"
                  onClick={handleInjectMockStreaming}
                  disabled={agent.isRunning || !!mockInjectionTimerRef.current}
                  className="p-1.5 rounded text-text-tertiary hover:text-accent hover:bg-surface-hover transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                  title="注入模拟流式推理（仅开发期可见，测试折叠/展开）"
                  aria-label="注入模拟流式推理"
                >
                  <FiPlay className="w-4 h-4" />
                </button>
              )}
              {/* R15-F1: 消息队列指示器 — 推理期间发送的消息会入队，显示队列长度和清空按钮 */}
              {pendingQueueCount > 0 && (
                <div
                  className="flex items-center gap-1 px-2 py-0.5 rounded bg-warning/15 text-warning text-xs"
                  title={`有 ${pendingQueueCount} 条消息排队等待推理完成后自动处理`}
                >
                  <FiLayers className="w-3 h-3" />
                  <span>{pendingQueueCount} 排队</span>
                  <button
                    type="button"
                    onClick={handleClearQueue}
                    className="ml-0.5 p-0.5 rounded hover:bg-warning/25 transition-colors"
                    title="清空排队消息"
                    aria-label="清空排队消息"
                  >
                    <FiTrash2 className="w-3 h-3" />
                  </button>
                </div>
              )}
            </div>
            <div className="flex items-center gap-1.5">
              {/* 模型选择下拉框：向上弹出（右簇最左） */}
              <div className="relative">
                <button
                  type="button"
                  onClick={() => availableModels.length > 0 && setModelDropdownOpen((v) => !v)}
                  disabled={availableModels.length === 0}
                  className="flex items-center gap-1 px-2 py-1 rounded text-xs text-text-secondary hover:text-text hover:bg-surface-hover transition-colors max-w-[180px] truncate disabled:opacity-60 disabled:cursor-not-allowed"
                  title={availableModels.length === 0 ? "无配置好的大模型提供商" : (selectedModel === AUTO_MODEL_SELECT ? AUTO_MODEL_SELECT_LABEL : selectedModel)}
                  aria-label="选择模型"
                >
                  <FiCpu className="w-3.5 h-3.5 flex-shrink-0" />
                  <span className="truncate">
                    {/* v1.0.536：显示剥前缀的裸模型名（selectedModelDisplay），悬浮 title 保留完整 provider/model 值 */}
                    {availableModels.length === 0 ? "无可用模型" : (selectedModel === AUTO_MODEL_SELECT ? AUTO_MODEL_SELECT_LABEL : selectedModelDisplay)}
                  </span>
                  {availableModels.length > 0 && <FiChevronDown className="w-3 h-3 flex-shrink-0" />}
                </button>
                {availableModels.length === 0 && (
                  <span className="ml-2 text-xs text-warning whitespace-nowrap">
                    无配置好的大模型提供商
                  </span>
                )}
                {modelDropdownOpen && availableModels.length > 0 && (
                  <>
                    {/* 点击外部关闭 */}
                    <div
                       className="fixed inset-0 z-[199]"
                       onClick={() => setModelDropdownOpen(false)}
                     />
                    {/* 向上弹出的模型列表（v1.0.647：外层不再整体滚动，
                        思考强度行固定在弹出窗口最下行，模型列表内部滚动） */}
                     <div className="absolute bottom-full left-0 mb-1.5 z-[200] min-w-[200px] rounded-xl border border-border bg-surface/95 backdrop-blur shadow-floating">
                      <div className="max-h-[260px] overflow-y-auto py-1">
                      {/* "让AI自行选择" 选项（固定在顶部） */}
                      <button
                        key={AUTO_MODEL_SELECT}
                        type="button"
                        onClick={() => {
                          setSelectedModel(AUTO_MODEL_SELECT);
                          setModelDropdownOpen(false);
                          onModelChange?.(AUTO_MODEL_SELECT);
                          invoke("set_config", { key: "default_model", value: AUTO_MODEL_SELECT }).catch((e) => {
                            console.error("持久化默认模型失败:", e);
                            toast("error", `设置默认模型失败：${String(e)}`, 4000);
                          });
                        }}
                        className={`flex items-center gap-2 w-full px-3.5 py-2 text-left text-xs hover:bg-surface-hover transition-colors border-b border-border ${
                          selectedModel === AUTO_MODEL_SELECT
                            ? "text-accent font-medium"
                            : "text-text-secondary"
                        }`}
                      >
                        {selectedModel === AUTO_MODEL_SELECT && <FiCheck className="w-3 h-3 flex-shrink-0" />}
                        <span className="flex items-center gap-1">
                          <FiCpu className="w-3 h-3 opacity-70" />
                          {AUTO_MODEL_SELECT_LABEL}
                        </span>
                      </button>
                      {/* 按提供商分组的模型列表 */}
                      {groupedModels.map((group, groupIdx) => (
                        <div key={group.provider}>
                          {/* 分组标题（非第一个分组时显示分隔线） */}
                          {groupIdx > 0 && (
                            <div className="border-t border-border/60 my-0" />
                          )}
                          <div className="flex items-center gap-1.5 px-3 py-1 bg-surface-hover/40">
                            <FiServer className="w-3 h-3 text-text-tertiary" />
                            <span className="text-2xs font-medium text-text-tertiary uppercase tracking-wide">
                              {group.provider}
                            </span>
                          </div>
                          {/* 分组内的模型选项；
                              无分组信息时的回退列表（"全部模型"）没有提供商归属，
                              选项值退回裸模型名。跨分组同名的项补回「（提供商）」
                              尾巴（用户要求同名可辨识），高亮不受影响 */}
                          {group.models.map((model) => {
                            const provider =
                              group.provider === "全部模型" ? "" : group.provider;
                            return renderModelOption(
                              model,
                              provider,
                              provider && ambiguousModelLabels.has(model)
                                ? provider
                                : undefined,
                            );
                          })}
                        </div>
                      ))}
                      </div>
                      {/* v1.0.647：思考强度五档；v1.0.650 增 xhigh（超高），固定显示在弹出窗口最下行。
                          悬停文案逐档写明思考深度与代价；顶档附 Token 消耗与反复思考提醒
                          （依据：estimated_thinking_tokens Xhigh/Max 为 High 的 2–4 倍；
                          core 检测到思考空转时 last_assistant_overthought 会自动临时降档） */}
                      <div className="flex items-center gap-1 px-3 pt-2 pb-1.5 mt-1 border-t border-border/60">
                        <span className="text-2xs font-medium text-text-tertiary uppercase tracking-wide mr-1">
                          思考强度
                        </span>
                        {([
                          ["off", "关闭", "关闭思考：模型不经过推理直接作答。速度最快、Token 消耗最少；复杂任务可能欠考虑。"],
                          ["auto", "自动", "自动（默认）：按任务难度自动定档——简单任务浅思考快答，复杂任务自动加深推理。"],
                          ["low", "低", "低强度：少量思考（预算约 2K–4K Token），只推理关键步骤。适合简单问答、小改动；响应快、消耗低。"],
                          ["medium", "中", "中强度：中等深度思考（预算约 8K–10K Token），兼顾速度与质量。大多数日常任务的均衡档。"],
                          ["high", "高", "高强度：深入多步思考（预算约 32K Token），适合复杂调试、架构设计等难题；耗时与 Token 消耗明显增加。"],
                          ["xhigh", "超高", "超高强度：启用模型支持的最高推理档（xhigh/Ultra/Max，预算 64K Token 起）。适合最难的推理任务；Token 消耗与耗时最高，可能反复思考——检测到思考空转会自动临时降档。"],
                        ] as const).map(([value, label, tip]) => (
                          <button
                            key={value}
                            type="button"
                            onClick={() => {
                              setThinkingStrength(value);
                              invoke("set_thinking_strength", { level: value }).catch((e) => {
                                console.error("设置思考强度失败:", e);
                                toast("error", `设置思考强度失败：${String(e)}`, 4000);
                              });
                            }}
                            className={`px-1.5 py-0.5 rounded text-2xs transition-colors ${
                              thinkingStrength === value
                                ? "bg-accent/15 text-accent font-medium"
                                : "text-text-tertiary hover:text-text hover:bg-surface-hover"
                            }`}
                            title={tip}
                          >
                            {label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </>
                )}
              </div>
              {/* 提示词优化按钮：调用 LLM 重写当前输入 */}
              <button
                type="button"
                onClick={handleOptimizePrompt}
                disabled={!input.trim() || agent.isRunning || isOptimizing}
                className={`p-1.5 rounded transition-colors disabled:opacity-50 disabled:cursor-not-allowed ${
                  isOptimizing
                    ? "text-accent bg-accent/10"
                    : "text-text-tertiary hover:text-text hover:bg-surface-hover"
                }`}
                title="优化提示词"
                aria-label="优化提示词"
              >
                {isOptimizing ? (
                  <FiLoader className="w-4 h-4 animate-spin" />
                ) : (
                  <FiZap className="w-4 h-4" />
                )}
              </button>
              {/* 语音输入按钮：Web Speech API 中文识别 */}
              <button
                type="button"
                onClick={handleToggleVoiceInput}
                className={`p-1.5 rounded transition-colors ${
                  isListening
                    ? "text-error bg-error/10 animate-pulse"
                    : "text-text-tertiary hover:text-text hover:bg-surface-hover"
                }`}
                title={isListening ? "停止语音输入" : "语音输入"}
                aria-label={isListening ? "停止语音输入" : "语音输入"}
              >
                <FiMic className="w-4 h-4" />
              </button>
              {/* 发送按钮（始终显示） */}
              <button
                onClick={replay ? stopReplay : () => void handleSend()}
                disabled={!replay && !input.trim() && pastedImages.length === 0}
                className={replay ? "btn-danger p-1.5" : "btn-primary p-1.5"}
                title={
                  replay
                    ? t("chat.replay.stop_tooltip")
                    : !input.trim() && pastedImages.length === 0
                    ? t("chat.enter_message")
                    : t("chat.send.tooltip")
                }
                aria-label={
                  replay
                    ? t("chat.replay.stop_tooltip")
                    : !input.trim() && pastedImages.length === 0
                    ? t("chat.enter_message")
                    : t("chat.send")
                }
              >
                {replay ? <FiSquare className="w-4 h-4" /> : <FiSend className="w-4 h-4" />}
              </button>
            </div>
          </div>
          </div>
        </div>
        {pastedImages.length > 0 && (
          <div className="flex items-center gap-1 mt-1 text-xs text-text-tertiary">
            <FiImage className="w-3 h-3" />
            <span>{pastedImages.length} {t("chat.images_attached")}</span>
          </div>
        )}
      </div>
    </div>
  );
}


