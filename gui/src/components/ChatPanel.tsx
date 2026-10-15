import { useState, useRef, useEffect, memo, useCallback, useMemo } from "react";
import type { ReactNode } from "react";
import { Virtuoso } from "react-virtuoso";
import {
  FiSend,
  FiCpu,
  FiChevronDown,
  FiChevronUp,
  FiChevronRight,
  FiMessageSquare,
  FiX,
  FiPlus,
  FiImage,
  FiSquare,
  FiRotateCcw,
  FiCheck,
  FiPlay,
  FiAtSign,
  FiLayers,
  FiTrash2,
  FiLoader,
  FiFile,
  FiMic,
  FiZap,
  FiClock,
  FiDownload,
  FiCopy,
  FiServer,
  FiMinimize2,
  FiLink,
  FiRefreshCw,
  FiMenu,
} from "react-icons/fi";
import { type AgentApi, type AgentStreamEvent } from "../hooks/useAgent";
import { toast } from "./Toast";
import type { SessionDetail, SessionMetadata, SymbolInfo, RefCandidate } from "../types";
import { AUTO_MODEL_SELECT, AUTO_MODEL_SELECT_LABEL } from "../types";
import { invoke } from "@tauri-apps/api/core";
import { emit, listen, type UnlistenFn } from "@tauri-apps/api/event";
import { accessibleClick } from "../utils/a11y";
import { mergeRefreshedCatalog, type ModelCatalogEntry } from "../utils/modelCatalog";
import {
  isTaskSummaryContent,
  isInterruptSummaryContent,
  splitSummaryContent,
  stripSummaryMarkers,
  stripLeadingDoneHeading,
  stripTaskStepMarkers,
  stripEmptyLinkRefs,
} from "../utils/summary";
import { extractFilePaths } from "./Editor";
import {
  type ChatDisplayItem,
  type AskUserDisplayItem,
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
  cleanToolErrorReason,
  fallbackToolErrorText,
  collapseCompletedProcesses,
  stampStableIds,
  type ToolCallDisplayItem,
} from "../utils/chatTransformers";
import {
  generateMockReasoningEvents,
  MOCK_INJECTION_INTERVAL_MS,
} from "../utils/mockStreamingReasoning";
import { detectAtReference, getTypeCandidates } from "../utils/refAutocomplete";
import {
  sessionToMarkdown,
  sessionToHtml,
  downloadSession,
} from "../utils/sessionExport";
import { useI18n } from "../i18n";
import { MarkdownRenderer } from "./MarkdownRenderer";
import { DiffPatchView } from "./DiffViewer";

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

/// 会修改文件的工具集合（用于显示 Accept/Reject 按钮）
const FILE_EDITING_TOOLS = new Set<string>([
  "write_file",
  "edit_file",
  "multi_edit",
  "multi_file_edit",
  "hash_edit",
  "syntax_aware_edit",
  "insert_at_line",
  "replace_lines",
  "delete_file",
]);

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

interface ChatSession {
  id: string;
  title: string;
  displayItems: ChatDisplayItem[];
  streamingAssistant: StreamingAssistant | null;
  isLoading: boolean;
}

/// 预处理 Markdown 内容（实现见 ../utils/summary）
const MarkdownContent = memo(({ content }: { content: string }) => (
  <MarkdownRenderer content={content} preprocess enableSkillInstall />
));

/// 默认思考过程段落折叠预览长度（字符数）
const DEFAULT_REASONING_PREVIEW_LEN = 150;

/// 单个思考段落：流式期间最近若干段全展开，更早的段落折叠为预览，
/// 回合整体完成后超长段自动折叠
///
/// 自定义比较器：ReasoningBlocks 每次 reasoning 变化都会重新 split 生成全新的
/// 字符串对象，默认 memo 的引用比较（Object.is）会全部失效，导致所有段落随每次
/// thinking 更新重渲染（DOM 爆炸 → 主线程冻结根因）。改为按内容比较，
/// 内容未变的段落跳过重渲染。
const ReasoningBlock = memo(
  function ReasoningBlock({
    block,
    showCursor,
  }: {
    block: string;
    showCursor: boolean;
  }) {
    // 单段思考始终全量展开，不再按长度单独折叠。
    // 折叠统一由父级 ReasoningBlocks 在"完整思考过程结束后"整轮折叠。
    // 内容用 MarkdownRenderer 渲染（支持思考里的列表/代码块/伪代码等），
    // 但不启 enableSkillInstall（思考里不会有 skill:// 链接）。
    return (
      <div className="reasoning-block border-l-2 border-accent/40 pl-2.5 py-1 text-xs text-text-secondary bg-surface-active/40 rounded-r-md">
        <div className="leading-[1.6]">
          {showCursor ? (
            <>
              <MarkdownRenderer content={block} preprocess streaming />
              <span className="md-cursor-line" aria-hidden>
                <span className="streaming-cursor" />
              </span>
            </>
          ) : (
            <MarkdownRenderer content={block} preprocess />
          )}
        </div>
      </div>
    );
  },
  // 内容级比较：block 字符串内容未变则跳过重渲染（split 每次生成新对象，引用比较会失效）
  (prev, next) => prev.block === next.block && prev.showCursor === next.showCursor
);

/// 思考过程渲染：按 \n\n 分段。流式期间展示最近若干段（DOM 安全防冻结）；
/// 完整思考过程结束后，若整轮超长则"整轮折叠"为单一预览块（保留字符数由
/// reasoningPreviewLen 控制），单段不再按长度单独折叠。最后一段显示流式光标。
///
/// 导出供单元测试直接验证「思考折叠预览字符数」设置（0=不折叠）。
export const ReasoningBlocks = memo(function ReasoningBlocks({
  reasoning,
  isStreaming,
  reasoningPreviewLen,
}: {
  reasoning: string;
  isStreaming: boolean;
  reasoningPreviewLen?: number;
}) {
  const blocks = useMemo(() => {
    return reasoning
      .split(/\n\n+/)
      .map((b) => b.trim())
      .filter((b) => b.length > 0);
  }, [reasoning]);

  // 预览长度为 0 表示永不折叠
  const noCollapse = reasoningPreviewLen === 0;
  const previewLen = reasoningPreviewLen ?? DEFAULT_REASONING_PREVIEW_LEN;
  // 整轮思考是否超长（决定完成态是否折叠整轮）
  const wholeLong = !noCollapse && reasoning.length > previewLen;
  // v1.0.387：流式期间同样尊重预览字符数。实时思考可能一次输出成千上万字，
  // 完整展开会把最新输出与任务过程挤出视口；超长时只保留最新的 previewLen 字符
  // （尾部 = 最新流出的内容），保证用户始终看到最新思考。previewLen=0 时不限。
  const streamingCapped = isStreaming && !noCollapse && reasoning.length > previewLen;

  // 整轮折叠开关：流式期间始终展开；完整思考过程结束且超长时折叠为整轮预览。
  const [collapsed, setCollapsed] = useState(false);
  useEffect(() => {
    if (!isStreaming && wholeLong) {
      setCollapsed(true);
    } else {
      setCollapsed(false);
    }
  }, [isStreaming, wholeLong, reasoningPreviewLen]);

  if (blocks.length === 0) return null;

  // 流式进行中且超出预览长度：只渲染最新的 previewLen 字符（尾部纯文本，
  // 与完成态折叠预览一致），顶部渐隐提示更早的实时思考已被收起；点击暂停跟随
  // 可滚动查看历史（完整思考在该轮结束后仍可展开）。previewLen=0 时不走此分支。
  if (streamingCapped) {
    const tail = stripEmptyLinkRefs(reasoning.slice(-previewLen));
    return (
      <div className="mb-2">
        <div className="reasoning-block border-l-2 border-accent/40 pl-2.5 py-1 text-xs text-text-secondary bg-surface-active/40 rounded-r-md">
          <div className="flex items-center gap-1 text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide mb-0.5">
            <FiChevronRight className="w-3 h-3" />
            <span>思考过程</span>
            <span className="normal-case tracking-normal text-text-tertiary/80">
              · 实时输出中，仅显示最新 {previewLen} 字
            </span>
            <span className="streaming-cursor" />
          </div>
          <div className="relative leading-[1.6] whitespace-pre-wrap break-words">
            <div className="absolute inset-x-0 top-0 h-3 bg-gradient-to-b from-surface-active/90 to-transparent pointer-events-none" />
            {tail}
          </div>
        </div>
      </div>
    );
  }

  // 流式期间仅展示最近若干段：防止思考内容无限增长时全量渲染导致
  // 主线程冻结（DOM 爆炸死亡螺旋）。非流式完成态也设上限防止超长一次性渲染。
  const STREAMING_EXPANDED_BLOCKS = 3;
  const MAX_FINAL_BLOCKS = 500;
  const renderStartEffective = isStreaming
    ? Math.max(0, blocks.length - STREAMING_EXPANDED_BLOCKS)
    : Math.max(0, blocks.length - MAX_FINAL_BLOCKS);
  const visibleBlocks = blocks.slice(renderStartEffective);
  const showCursor = isStreaming && visibleBlocks.length > 0;

  // 完成态 + 超长 + 收起 → 整轮折叠为单一预览块（保留字符数由设置控制）
  if (!isStreaming && wholeLong && collapsed) {
    const previewText = stripEmptyLinkRefs(reasoning.slice(0, previewLen) + "…");
    return (
      <div className="mb-2">
        <div className="reasoning-block border-l-2 border-accent/40 rounded-r-md flex items-start gap-1">
          <button
            type="button"
            className="mt-[7px] text-text-tertiary hover:text-accent transition-colors shrink-0"
            onClick={() => setCollapsed(false)}
            aria-label="展开此思考过程"
          >
            <FiChevronRight className="w-3 h-3" />
          </button>
          <div className="flex-1 min-w-0 py-1 pr-1">
            <div className="text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide mb-0.5">
              思考过程
            </div>
            <div className="whitespace-pre-wrap break-words text-text-secondary text-xs leading-[1.6]">
              {previewText}
            </div>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="mb-2 space-y-1.5">
      <div className="flex items-center gap-1 text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide">
        {!isStreaming && wholeLong ? (
          <button
            type="button"
            className="flex items-center gap-1 hover:text-accent transition-colors"
            onClick={() => setCollapsed(true)}
            aria-label="收起此思考过程"
          >
            <FiChevronDown className="w-3 h-3" />
            <span>思考过程</span>
          </button>
        ) : (
          <>
            <FiChevronRight className="w-3 h-3" />
            <span>思考过程</span>
          </>
        )}
      </div>
      {visibleBlocks.map((block, idx) => (
        <ReasoningBlock
          key={renderStartEffective + idx}
          block={block}
          showCursor={showCursor && idx === visibleBlocks.length - 1}
        />
      ))}
    </div>
  );
});

interface MessageItemProps {
  item: ChatDisplayItem;
  index: number;
  isStreaming: boolean;
  streamingLikelySummary?: boolean;
  /// 是否为其所在轮(到下一个 user 或列表末尾)的**终局**助手消息（其后无任何工具调用/助手消息）。
  /// 用于拦截模型在任务早期拿 `<summary-start>` 包装"计划/进展"导致误判"任务完成"。
  /// 缺省(undefined)时按旧行为放行，仅 ChatPanel 主渲染路径传入显式布尔。
  isFinalAssistantMessage?: boolean;
  isExpanded: boolean;
  onToggleExpand: (id: string) => void;
  onApproval: (approved: boolean, approveAll?: boolean, pathPattern?: string) => void;
  isRunning: boolean;
  onRetry?: () => void;
  onAccept?: () => void;
  onReject?: () => void;
  acceptRejectState?: "none" | "accepted" | "rejected";
  /// 用户消息可回退到的轮次序号（D1/D2/...，0 基准）；用户消息传入，其余类型为 undefined
  roundIndex?: number;
  /// 点击"回退到本轮聊天之前的状态"按钮时触发
  onRollback?: (roundIndex: number) => void;
  /// ask_user 交互卡片：用户选择某个选项时触发（参数为提问 call_id 与回答，可为字符串或结构化对象）
  onAskUserAnswer?: (callId: string, answer: string | Record<string, unknown>) => void;
  /// ask_user 交互卡片：该提问是否已被回答（用于禁用选项按钮）
  askUserAnswered?: boolean;
  /// 思考过程折叠预览字符数
  reasoningPreviewLen?: number;
  /// 消息锚点 ID（user/assistant 才有）：用于 `#msg-<id>` 定位跳转，渲染为 DOM id 与链接
  msgAnchorId?: string;
  /// 是否为 `#msg-<id>` 跳转目标（短暂高亮提示用户定位到哪条消息）
  msgFocused?: boolean;
  /// #5 编辑冲突检测：本编辑调用触及的、此前已被修改过的文件列表（重复/潜在冲突提示）
  conflictFiles?: Array<{ file: string; priorEditCount: number }>;
  /// LLM 自洽纠正：本工具调用虽失败，但同一回复中后续又用正确参数成功调用同一工具，故不作为醒目错误展示
  selfCorrected?: boolean;
  /// v1.0.320：该助手消息是否为「本轮 user 之后的第一条」，用于控制 logo + SinoCode 前缀每轮只出现一次
  isFirstAfterUser?: boolean;
  /// v1.0.324：task_summary 锚点处内联渲染的文件变更卡片（由主组件按轮次构造，
  /// 最新一轮可交互，历史轮次为只读留痕）
  summarySlot?: React.ReactNode;
  /// v1.0.343：process_collapse 容器是否展开（由主组件维护，避免在 switch case 内
  /// 调用 useState 造成 hooks 违规与虚拟化重挂状态丢失）
  processExpanded?: boolean;
  /// v1.0.343：process_collapse 容器展开/折叠回调
  onToggleProcessExpand?: (id: string) => void;
}

/// R20-FE-004: 可折叠的助手消息内容 — 长文本默认折叠，只显示首尾摘要
const COLLAPSE_LINE_THRESHOLD = 30;

/// 总结内容前的美化分隔线：左侧 16x16 logo + 渐变细线
function SummaryDivider() {
  return (
    <div className="flex items-center gap-2 my-3 select-none">
      <img
        src="/logo.png"
        alt=""
        className="w-4 h-4 object-contain shrink-0 opacity-80"
        draggable={false}
      />
      <div className="h-px flex-1 bg-gradient-to-r from-divider to-transparent" />
    </div>
  );
}

const CollapsibleAssistantContent = memo(function CollapsibleAssistantContent({
  content,
  isStreaming,
  streamingLikelySummary,
  isTurnFinal = false,
}: {
  content: string;
  isStreaming: boolean;
  streamingLikelySummary?: boolean;
  /**
   * 仅当该助手消息是本轮真正收尾总结（done/finalize 明确标记）才为 true。
   * 用于精确识别「任务完成」总结，避免模型在任务中段自己输出 `<summary-start>`
   * 包裹的进度/阶段性总结（progressive summary）被误渲染成「任务完成」卡片。
   */
  isTurnFinal?: boolean;
}) {
  const { t } = useI18n();
  // R-FIX(任务一启动即误判完成)：模型常拿 `<summary-start>` 包装任务**早期**的计划/进展
  // （如"## 全面代码审查计划"）。旧逻辑只看内容是否含该标签就渲染"任务完成"卡片。
  // v1.0.300 曾引入 isFinalAssistantMessage 守卫，但它在 renderItems 竞态下会误判，
  // 导致真正的总结消息被当成普通文本渲染（关闭重开才恢复）。
  // 本版（v1.0.305 起）改用「done/finalize 时显式打标 isTurnFinal」的稳定方案：
  //   只在收尾时对真正的最后一条助手消息设置 isTurnFinal=true，从而：
  //   - 中间模型自带的 `<summary-start>` 进度总结 → 不显示「任务完成」卡片（按普通文本）；
  //   - 真正的收尾总结 → 正常显示「任务完成」卡片，且不受渲染期竞态影响（标记提前打好）。
  const hasSummaryTag = isTaskSummaryContent(content);
  // 仅「真正收尾」的普通总结（isTurnFinal）或「中断总结」（interrupt-start 属终极停点）渲染为总结卡片；
  // 中间模型自带的 <summary-start> 进度总结不会误渲染成「任务完成」。
  const isInterruptContent = isInterruptSummaryContent(content);
  const isSummary = hasSummaryTag && (isTurnFinal || isInterruptContent);
  const isInterrupt = isSummary && isInterruptContent;
  const summaryParts = isSummary ? splitSummaryContent(content) : null;
  const lines = content.split("\n");

  // ⚠️ 硬性规则：总结内容绝对不可折叠
  // 总结内容（含 <summary-start> 或 <interrupt-start>）必须完整展示，
  // 任何情况下都不允许折叠。只有非总结的普通长文本才允许折叠。
  const [collapsed, setCollapsed] = useState(false);
  const isLong = !isStreaming && !isSummary && lines.length > COLLAPSE_LINE_THRESHOLD;
  // 流式阶段无法读取 <summary-start>（run 结束才注入），用 likelySummary 提前判定总结流式态
  const streamingSummary = isStreaming && (isSummary || streamingLikelySummary);

  // —— 总结流式态：实时渲染已生成的 Markdown（格式化），而非动画或原始文本，
  // 避免任务收尾时总结整段以「原生文本」出现（重开会话才格式化）的体验落差。
  if (streamingSummary) {
    return (
      <div className="py-1.5 fade-in">
        <MarkdownRenderer
          content={stripSummaryMarkers(stripTaskStepMarkers(stripEmptyLinkRefs(content)))}
          preprocess
          streaming
        />
        <span className="md-cursor-line" aria-hidden>
          <span className="streaming-cursor" />
        </span>
      </div>
    );
  }

  // —— 总结完成态 / 短文本 / 已展开：完整渲染
  // 总结内容走这条路（isSummary 为 true 时 isLong 必为 false）
  // 普通长文本：如果未展开则走折叠分支
  if (isSummary || !isLong || !collapsed) {
    return (
      <>
        {isStreaming ? (
          // 流式内容实时用 Markdown 渲染（而非 whitespace-pre-wrap 原生文本），
          // 保证即使总结的 likelySummary 判定未命中，收尾总结也以格式化呈现。
          <div className="fade-in">
            <MarkdownRenderer
              content={stripSummaryMarkers(stripTaskStepMarkers(stripEmptyLinkRefs(content)))}
              preprocess
              streaming
            />
            <span className="md-cursor-line" aria-hidden>
              <span className="streaming-cursor" />
            </span>
          </div>
        ) : isSummary && summaryParts ? (
          <>
            {summaryParts.leadIn && (
              // R40-FIX：leadIn 也剥离 summary/interrupt 标记（双保险，防标记裸露显示）
              <MarkdownContent content={stripSummaryMarkers(stripTaskStepMarkers(summaryParts.leadIn))} />
            )}
            <SummaryDivider />
            {/* 根据是否为中断总结显示不同的标题 */}
            {isInterrupt ? (
              <div className="text-lg font-semibold text-warning mb-2">
                ⚠️ {t("chat.summary.interrupt")}
              </div>
            ) : (
              <div className="text-lg font-semibold text-accent mb-2">
                ✅ {t("chat.summary.done")}
              </div>
            )}
            <MarkdownContent
              content={stripLeadingDoneHeading(
                stripSummaryMarkers(stripTaskStepMarkers(summaryParts.body))
              )}
            />
          </>
        ) : (
          <MarkdownContent content={stripSummaryMarkers(stripTaskStepMarkers(content))} />
        )}
        {/* 只有非总结的长文本才允许收起，总结内容无此按钮 */}
        {isLong && !collapsed && (
          <button
            type="button"
            className="mt-1.5 text-xs text-accent hover:underline flex items-center gap-0.5"
            onClick={() => setCollapsed(true)}
          >
            <FiChevronDown className="w-3 h-3" />
            收起
          </button>
        )}
      </>
    );
  }

  // ⚠️ 此分支仅用于非总结的普通长文本折叠
  // 总结内容（isSummary 为 true）永远不会进入这里
  const headLines = lines.slice(0, 10);
  const tailLines = lines.slice(-5);
  const headContent = stripSummaryMarkers(headLines.join("\n"));
  const tailContent = stripSummaryMarkers(tailLines.join("\n"));
  const hiddenCount = lines.length - headLines.length - tailLines.length;

  return (
    <div>
      <div className="opacity-95">
        <MarkdownContent content={headContent} />
      </div>
      <button
        type="button"
        className="my-1.5 w-full flex items-center justify-center gap-1 text-xs text-text-tertiary hover:text-accent transition-colors py-1"
        onClick={() => setCollapsed(false)}
      >
        <span className="h-px flex-1 bg-border/60" />
        <FiChevronRight className="w-3 h-3" />
        <span>已折叠 {hiddenCount} 行</span>
        <FiChevronRight className="w-3 h-3" />
        <span className="h-px flex-1 bg-border/60" />
      </button>
      <div className="opacity-95">
        <MarkdownContent content={tailContent} />
      </div>
    </div>
  );
});

/// 格式化消息时间戳为 HH:MM（本地时间），无效或缺失返回 null
function formatMessageTime(ts?: string): string | null {
  if (!ts) return null;
  const d = new Date(ts);
  if (isNaN(d.getTime())) return null;
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

/// 格式化会话更新时间为人性化相对时间（用于历史下拉列表）
function formatHistoryTime(ts?: string): string {
  if (!ts) return "";
  const d = new Date(ts);
  if (isNaN(d.getTime())) return "";
  const diffMs = Date.now() - d.getTime();
  const diffMin = Math.floor(diffMs / 60000);
  if (diffMin < 1) return "刚刚";
  if (diffMin < 60) return `${diffMin} 分钟前`;
  const diffHour = Math.floor(diffMin / 60);
  if (diffHour < 24) return `${diffHour} 小时前`;
  const diffDay = Math.floor(diffHour / 24);
  if (diffDay < 30) return `${diffDay} 天前`;
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

// =============================================================================
// 任务完成总结卡片
// =============================================================================
// 展示本次会话中被修改的文件列表，支持逐一查看 diff、
// 一键接受所有修改、一键撤销所有修改或单独撤销某个文件。
// 数据来自后端会话文件变更跟踪（checkpoint 基线对比）。

interface SessionFileChangeDto {
  filePath: string;
  baselineCheckpointId: string;
  diffType: string;
  linesAdded: number;
  linesRemoved: number;
}
interface SessionChangesDto {
  files: SessionFileChangeDto[];
  modifiedCount: number;
  addedCount: number;
  deletedCount: number;
}
interface SessionFileDiffDto {
  filePath: string;
  diffType: string;
  patch: string;
  linesAdded: number;
  linesRemoved: number;
}

const DIFF_TYPE_STYLE: Record<string, { label: string; cls: string }> = {
  Added: { label: "新增", cls: "bg-success/15 text-success" },
  Modified: { label: "修改", cls: "bg-warning/15 text-warning" },
  Deleted: { label: "删除", cls: "bg-error/15 text-error" },
};

/// 增删行数徽标：`+32 -14`，+ 绿色、- 红色；无变动（均为 0）时不显示
const LineCountBadge = memo(function LineCountBadge({
  added,
  removed,
}: {
  added: number;
  removed: number;
}) {
  if (!added && !removed) return null;
  return (
    <span className="shrink-0 whitespace-nowrap font-mono text-2xs tabular-nums text-text-tertiary">
      <span className="text-success">+{added}</span>
      <span> </span>
      <span className="text-error">-{removed}</span>
    </span>
  );
});

/// 单个文件变动行（内联列表与全量模态框共用）
const FileChangeRow = memo(function FileChangeRow({
  file,
  isOpen,
  diff,
  busy,
  onToggle,
  onRevert,
}: {
  file: SessionFileChangeDto;
  isOpen: boolean;
  diff?: SessionFileDiffDto;
  busy: boolean;
  onToggle: () => void;
  onRevert: () => void;
}) {
  const { t } = useI18n();
  const style = DIFF_TYPE_STYLE[file.diffType] || DIFF_TYPE_STYLE.Modified;
  return (
    <div className="border border-border rounded overflow-hidden">
      <div className="flex items-center gap-2 px-2 py-1.5 text-xs hover:bg-surface-hover/50 transition-colors">
        <button
          type="button"
          className="flex items-center gap-1 flex-1 min-w-0 text-left"
          onClick={onToggle}
          aria-expanded={isOpen}
        >
          {isOpen ? (
            <FiChevronDown className="w-3 h-3 text-text-tertiary shrink-0" />
          ) : (
            <FiChevronRight className="w-3 h-3 text-text-tertiary shrink-0" />
          )}
          <FiFile className="w-3 h-3 shrink-0 text-text-secondary" />
          <span className="font-mono truncate text-text">{file.filePath}</span>
        </button>
        <span className={`px-1.5 py-0.5 rounded text-2xs shrink-0 ${style.cls}`}>{style.label}</span>
        <LineCountBadge
          added={diff?.linesAdded ?? file.linesAdded}
          removed={diff?.linesRemoved ?? file.linesRemoved}
        />
        <button
          onClick={onRevert}
          disabled={busy}
          className="flex items-center justify-center w-5 h-5 rounded bg-error/15 text-error hover:bg-error/25 transition-colors shrink-0 disabled:opacity-50"
          title={t("chat.summary.revertFileTip")}
        >
          <FiRotateCcw className="w-3 h-3" />
        </button>
      </div>
      {isOpen && diff && (
        <div className="border-t border-border max-h-80 overflow-auto">
          <DiffPatchView patch={diff.patch} />
        </div>
      )}
    </div>
  );
});

/// v1.0.410：自动代码审查小结卡片（auto_review 回写）。
/// 默认展开——用户主动开启该功能，结论应直接可见；可折叠收起。
const ReviewSummaryCard = memo(function ReviewSummaryCard({
  item,
}: {
  item: ChatDisplayItem & { type: "review_summary" };
}) {
  const [open, setOpen] = useState(true);
  return (
    <div className="flex flex-col items-start max-w-[92%]">
      <div className="w-full border border-accent/40 rounded bg-accent/5">
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          className="w-full flex items-center gap-2 px-3 py-2 text-xs text-accent hover:bg-accent/10 rounded"
          aria-expanded={open}
        >
          <span
            className={`inline-block transition-transform text-2xs ${open ? "rotate-90" : ""}`}
            aria-hidden
          >
            ▶
          </span>
          <span className="font-medium">自动代码审查小结（交付前只读校验）</span>
        </button>
        {open && (
          <div className="border-t border-accent/30 px-3 py-2">
            <div className="text-xs text-text-secondary max-h-96 overflow-auto">
              <MarkdownContent content={item.body} />
            </div>
          </div>
        )}
      </div>
    </div>
  );
});

const CompactionSummaryCard = memo(function CompactionSummaryCard({
  item,
}: {
  item: ChatDisplayItem & { type: "compaction_summary" };
}) {
  const [open, setOpen] = useState(false);
  const [srcOpen, setSrcOpen] = useState(false);
  const { readFiles, modifiedFiles, source } = item;
  const hasFiles = readFiles.length + modifiedFiles.length > 0;
  const hasSource = Array.isArray(source) && source.length > 0;

  // 角色标签文案（与 ChatPanel 其他消息一致）
  const roleLabel = (role: string) =>
    role === "user" ? "你" : role === "assistant" ? "助手" : `[工具结果]`;

  return (
    <div className="flex flex-col items-start max-w-[92%]">
      <div className="w-full border border-border/60 rounded bg-surface/40">
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          className="w-full flex items-center gap-2 px-3 py-2 text-xs text-text-secondary hover:bg-border/20 rounded"
          aria-expanded={open}
        >
          <span
            className={`inline-block transition-transform text-2xs ${open ? "rotate-90" : ""}`}
            aria-hidden
          >
            ▶
          </span>
          <span className="font-medium">{item.header}</span>
        </button>
        {open && (
          <div className="border-t border-border/60 px-3 py-2">
            <div className="text-xs text-text-secondary max-h-64 overflow-auto">
              <MarkdownContent content={item.body} />
            </div>
            {hasSource && (
              <div className="mt-3">
                <button
                  type="button"
                  onClick={() => setSrcOpen((v) => !v)}
                  className="text-2xs text-primary underline decoration-dotted underline-offset-2 hover:text-primary/80"
                  aria-expanded={srcOpen}
                >
                  {srcOpen
                    ? `收起被压缩的原始消息（${source.length} 条）`
                    : "查看被压缩的原始消息"}
                </button>
                {srcOpen && (
                  <div className="mt-2 space-y-2 border border-border/40 rounded p-2 max-h-72 overflow-auto text-2xs">
                    {source.map((m, i) => (
                      <div key={i} className="flex flex-col gap-0.5">
                        <span className="text-2xs text-text-tertiary">{roleLabel(m.role)}</span>
                        <pre className="whitespace-pre-wrap font-mono text-text-secondary bg-border/10 p-1.5 rounded">
                          {m.content}
                        </pre>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
            {hasFiles && (
              <div className="mt-2 space-y-2">
                {modifiedFiles.length > 0 && (
                  <div>
                    <div className="text-2xs text-text-tertiary mb-1">
                      已修改 / 新增文件（{modifiedFiles.length}）
                    </div>
                    <div className="flex flex-wrap gap-1">
                      {modifiedFiles.map((f) => (
                        <code
                          key={f}
                          className="px-1 py-0.5 rounded bg-border/20 text-primary text-2xs"
                        >
                          {f}
                        </code>
                      ))}
                    </div>
                  </div>
                )}
                {readFiles.length > 0 && (
                  <div>
                    <div className="text-2xs text-text-tertiary mb-1">
                      已读取文件（{readFiles.length}）
                    </div>
                    <div className="flex flex-wrap gap-1">
                      {readFiles.map((f) => (
                        <code
                          key={f}
                          className="px-1 py-0.5 rounded bg-border/20 text-text-secondary text-2xs"
                        >
                          {f}
                        </code>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
});

/**
 * v1.0.324：文件变更卡片由「吸附聊天框底部固定」改为「消息流内联」——
 * 渲染在每轮任务完成总结（task_summary 锚点）之后，下一轮任务输入后随消息流自然上移。
 *
 * 两种模式：
 * - interactive=true（最新一轮的卡片）：实时拉取、可展开看 diff、可接受/还原，
 *   行为与历史上固定在底部的 TaskSummaryCard 完全一致；
 * - interactive=false（历史轮次留痕）：挂载时拉取一次并冻结为只读快照（由父级缓存，
 *   虚拟化卸载重挂不重复拉取、不随后续任务跳变），仅展示标题与统计，无操作按钮。
 */
const SummaryChangesCard = memo(function SummaryChangesCard({
  agent,
  interactive,
  cachedSnapshot,
  onSnapshotCached,
  onAcceptAllChanges,
}: {
  agent: AgentApi;
  interactive: boolean;
  cachedSnapshot?: SessionChangesDto | null;
  onSnapshotCached?: (s: SessionChangesDto) => void;
  onAcceptAllChanges?: () => void;
}) {
  const { t } = useI18n();
  const [changes, setChanges] = useState<SessionChangesDto | null>(
    // 历史留痕卡片直接用父级冻结的快写照常渲染，避免任何加载闪烁
    interactive ? null : (cachedSnapshot ?? null)
  );
  const [diffs, setDiffs] = useState<Record<string, SessionFileDiffDto>>({});
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [showAllFiles, setShowAllFiles] = useState(false);
  const [loading, setLoading] = useState(interactive && !cachedSnapshot);
  const [busy, setBusy] = useState(false);
  const [isFileListExpanded, setIsFileListExpanded] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const data = await invoke<SessionChangesDto>("get_session_changes");
      // 文件去重：对每个 filePath 做正斜杠规范化；用完整相对路径作 key（而非仅 basename），
      // 避免不同目录下同名文件被误合并；key 再统一小写以兼容 Windows 大小写不敏感文件系统。
      if (data.files.length > 1) {
        const seen = new Map<string, SessionFileChangeDto>();
        for (const f of data.files) {
          const normalized = f.filePath.replace(/\\/g, "/");
          const key = normalized.toLowerCase();
          const existing = seen.get(key);
          if (!existing) {
            seen.set(key, { ...f, filePath: normalized });
          } else {
            // 两个 path 键落到同一文件 → 保留 filePath 更"干净"的那条（优先相对路径）
            const keep = /^[A-Za-z]:\//.test(existing.filePath) && !/^[A-Za-z]:\//.test(normalized)
              ? { ...f, filePath: normalized }
              : existing;
            seen.set(key, keep);
          }
        }
        data.files = [...seen.values()];
        // 重新统计文件变更类型（因为合并了条目）
        data.modifiedCount = 0;
        data.addedCount = 0;
        data.deletedCount = 0;
        for (const f of data.files) {
          if (f.diffType === "Added") data.addedCount++;
          else if (f.diffType === "Deleted") data.deletedCount++;
          else data.modifiedCount++;
        }
      }
      setChanges(data);
      // 历史留痕卡片：首次拉取到数据后冻结到父级快照，后续不再变化
      if (!interactive) {
        onSnapshotCached?.(data);
      }
    } catch (e) {
      console.error("加载会话文件变更失败:", e);
    } finally {
      setLoading(false);
    }
  }, [interactive, onSnapshotCached]);

  useEffect(() => {
    // 历史留痕卡片：父级已有冻结快照时直接渲染，不再拉取/监听/刷新
    if (!interactive) {
      if (cachedSnapshot) {
        setChanges(cachedSnapshot);
        setLoading(false);
      } else {
        refresh();
      }
      return;
    }
    refresh();
    // 监听后端广播：会话文件变更发生变化时刷新（联动编辑器/其他入口的接受/还原操作）
    let unlisten: (() => void) | null = null;
    const setup = async () => {
      unlisten = await listen("session-changes-updated", () => {
        refresh();
      });
    };
    setup().catch(() => {});
    return () => {
      if (unlisten) unlisten();
    };
  }, [refresh, interactive, cachedSnapshot]);

  // R47-修复：后端只在「接受/还原」动作时才广播 session-changes-updated，
  // 而 Agent 正常运行中写入文件并不会触发该事件，导致文件变动框在任务跑了只写文件的
  // 对话里一直拿不到数据、显示不出来。这里在每一轮 Agent 运行结束（isRunning 变为
  // false）时主动重新拉取会话文件变更，确保任务完成瞬间框内即为最新文件列表。
  // 仅最新一轮（interactive）卡片需要，历史留痕卡片保持快照不变。
  const wasRunning = useRef(agent.isRunning);
  useEffect(() => {
    if (!interactive) return;
    const nowRunning = agent.isRunning;
    if (wasRunning.current && !nowRunning) {
      refresh();
    }
    wasRunning.current = nowRunning;
  }, [agent.isRunning, refresh, interactive]);

  const toggleFile = useCallback(async (filePath: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(filePath)) next.delete(filePath);
      else next.add(filePath);
      return next;
    });
    if (!diffs[filePath]) {
      try {
        const d = await invoke<SessionFileDiffDto>("diff_session_file", { filePath });
        setDiffs((prev) => ({ ...prev, [filePath]: d }));
      } catch (e) {
        console.error("加载文件 diff 失败:", e);
      }
    }
  }, [diffs]);

  const handleRevertFile = useCallback(async (filePath: string) => {
    setBusy(true);
    try {
      await invoke("revert_session_file", { filePath });
      toast("success", t("chat.summary.revertedFile"));
      await refresh();
    } catch (e) {
      toast("error", `${t("chat.summary.revertFailed")}: ${e}`);
    } finally {
      setBusy(false);
    }
  }, [refresh, t]);

  const handleAcceptAll = useCallback(async () => {
    setBusy(true);
    try {
      await invoke("accept_all_session_changes");
      toast("success", t("chat.summary.acceptedAll"));
      // 通知外部更新 toolCallDecisions 状态
      if (onAcceptAllChanges) {
        onAcceptAllChanges();
      }
      await refresh();
    } catch (e) {
      toast("error", `${t("chat.summary.acceptFailed")}: ${e}`);
    } finally {
      setBusy(false);
    }
  }, [refresh, t, onAcceptAllChanges]);

  const handleRevertAll = useCallback(async () => {
    setBusy(true);
    try {
      const reverted = await invoke<string[]>("revert_all_session_changes");
      toast("success", t("chat.summary.revertedAll", { count: reverted.length }));
      await refresh();
    } catch (e) {
      toast("error", `${t("chat.summary.revertFailed")}: ${e}`);
    } finally {
      setBusy(false);
    }
  }, [refresh, t]);

  if (loading) {
    return null;
  }
  if (!changes || changes.files.length === 0) {
    return null;
  }
  // 全部文件累计的增删行数（用于头部"文件变动条"汇总）
  const totalLinesAdded = changes.files.reduce((s, f) => s + (f.linesAdded || 0), 0);
  const totalLinesRemoved = changes.files.reduce((s, f) => s + (f.linesRemoved || 0), 0);

  // 历史轮次留痕：只读精简条（标题 + 统计 + 行数），无展开/接受/还原操作。
  // 它只记录"该轮任务完成时的变更概况"，交互操作统一由最新一轮的卡片承担。
  if (!interactive) {
    const segs: string[] = [];
    if (changes.modifiedCount > 0) segs.push(`${t("chat.summary.countModified")} ${changes.modifiedCount}`);
    if (changes.addedCount > 0) segs.push(`${t("chat.summary.countAdded")} ${changes.addedCount}`);
    if (changes.deletedCount > 0) segs.push(`${t("chat.summary.countDeleted")} ${changes.deletedCount}`);
    return (
      <div className="my-2 border rounded border-border/70 bg-surface/40 fade-in">
        <div className="px-3 py-2 flex items-center gap-2 text-xs">
          <FiLayers className="w-3.5 h-3.5 text-text-tertiary shrink-0" />
          <span className="font-medium text-text-secondary whitespace-nowrap">{t("chat.summary.title")}</span>
          <span className="text-text-tertiary whitespace-nowrap">
            {t("chat.summary.countsTotal", { total: changes.files.length })}
            {segs.length ? `（${segs.join(" · ")}）` : ""}
          </span>
          <LineCountBadge added={totalLinesAdded} removed={totalLinesRemoved} />
        </div>
      </div>
    );
  }

  return (
    <>
    <div className="my-2 border rounded border-border fade-in">
      {/* 头部：标题 + 统计 + 一键操作 */}
      <div className="px-3 py-2 border-b border-border flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 text-xs min-w-0">
          <FiLayers className="w-3.5 h-3.5 text-accent shrink-0" />
          <span className="font-medium text-text whitespace-nowrap">{t("chat.summary.title")}</span>
          <span className="text-text-tertiary whitespace-nowrap">
            {(() => {
              // 为 0 的统计项不显示，只保留不为零的类别（如：共 1 个文件（修改 1））
              const segs: string[] = [];
              if (changes.modifiedCount > 0) segs.push(`${t("chat.summary.countModified")} ${changes.modifiedCount}`);
              if (changes.addedCount > 0) segs.push(`${t("chat.summary.countAdded")} ${changes.addedCount}`);
              if (changes.deletedCount > 0) segs.push(`${t("chat.summary.countDeleted")} ${changes.deletedCount}`);
              const totalText = t("chat.summary.countsTotal", { total: changes.files.length });
              const segText = segs.length ? `（${segs.join(" · ")}）` : "";
              // 文件过多时，「共 XX 个文件」变为链接，点击弹出全量列表
              if (changes.files.length > 3) {
                return (
                  <>
                    <button
                      type="button"
                      onClick={() => setShowAllFiles(true)}
                      className="text-accent hover:underline underline-offset-2 font-medium"
                      title={t("chat.summary.viewAll")}
                    >
                      {totalText}
                    </button>
                    {segText}
                  </>
                );
              }
              return totalText + segText;
            })()}
          </span>
          <LineCountBadge added={totalLinesAdded} removed={totalLinesRemoved} />
        </div>
        <div className="flex gap-2 text-xs shrink-0">
          <button
            onClick={() => setIsFileListExpanded(!isFileListExpanded)}
            title={isFileListExpanded ? t("chat.summary.collapse") : t("chat.summary.expand")}
            className="flex items-center justify-center px-2 h-6 rounded bg-surface-hover text-text-secondary hover:text-text transition-colors"
          >
            {isFileListExpanded ? (
              <FiChevronUp className="w-3.5 h-3.5" />
            ) : (
              <FiChevronDown className="w-3.5 h-3.5" />
            )}
          </button>
          <button
            onClick={handleAcceptAll}
            disabled={busy}
            title={t("chat.summary.acceptAll")}
            className="flex items-center justify-center w-6 h-6 rounded bg-success/20 text-success hover:bg-success/30 transition-colors disabled:opacity-50"
          >
            <FiCheck className="w-3.5 h-3.5" />
          </button>
          <button
            onClick={handleRevertAll}
            disabled={busy}
            title={t("chat.summary.revertAll")}
            className="flex items-center justify-center w-6 h-6 rounded bg-error/20 text-error hover:bg-error/30 transition-colors disabled:opacity-50"
          >
            <FiRotateCcw className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>

      {/* 文件列表：默认折叠，点击展开按钮后显示 */}
      {isFileListExpanded && (
        <div className="px-3 py-2 border-t border-border">
          <div className="space-y-1">
            {changes.files.map((f) => (
              <FileChangeRow
                key={f.filePath}
                file={f}
                isOpen={expanded.has(f.filePath)}
                diff={diffs[f.filePath]}
                busy={busy}
                onToggle={() => toggleFile(f.filePath)}
                onRevert={() => handleRevertFile(f.filePath)}
              />
            ))}
          </div>
        </div>
      )}
    </div>

    {/* 全量文件变动模态框 */}
    {showAllFiles && (
      <div
        className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 animate-fade-in"
        onClick={() => setShowAllFiles(false)}
      >
        <div
          role="dialog"
          aria-modal="true"
          className="bg-surface border border-border rounded-xl shadow-2xl flex flex-col animate-slide-up"
          style={{
            width: 500,
            height: 800,
            maxWidth: "calc(100vw - 32px)",
            maxHeight: "calc(100vh - 64px)",
          }}
          onClick={(e) => e.stopPropagation()}
        >
          <div className="flex items-center justify-between px-4 py-3 border-b border-border shrink-0">
            <div className="flex items-center gap-2 text-sm min-w-0">
              <FiLayers className="w-4 h-4 text-accent shrink-0" />
              <span className="font-medium text-text whitespace-nowrap">{t("chat.summary.allChangesTitle")}</span>
              <span className="text-text-tertiary text-xs whitespace-nowrap">
                {t("chat.summary.countsTotal", { total: changes.files.length })}
              </span>
            </div>
            <button
              type="button"
              onClick={() => setShowAllFiles(false)}
              className="flex items-center justify-center w-7 h-7 rounded hover:bg-surface-hover text-text-secondary transition-colors shrink-0"
              title={t("settings.close")}
            >
              <FiX className="w-4 h-4" />
            </button>
          </div>
          <div className="flex-1 overflow-y-auto px-3 py-2">
            <div className="space-y-1">
              {changes.files.map((f) => (
                <FileChangeRow
                  key={f.filePath}
                  file={f}
                  isOpen={expanded.has(f.filePath)}
                  diff={diffs[f.filePath]}
                  busy={busy}
                  onToggle={() => toggleFile(f.filePath)}
                  onRevert={() => handleRevertFile(f.filePath)}
                />
              ))}
            </div>
          </div>
        </div>
      </div>
    )}
  </>
  );
});

/// ask_user 交互卡片：按 ask_kind 渲染不同输入 UI——
/// select=选项单选（默认），confirm=确认按钮，input=单行文本输入，editor=多行编辑。
/// 支持 submission_schema 结构化回填：提交字段化对象而非纯字符串（A3）。
const AskUserCard = memo(function AskUserCard({
  item,
  answered,
  onAnswer,
}: {
  item: AskUserDisplayItem;
  isRunning: boolean;
  answered: boolean;
  onAnswer: (answer: string | Record<string, unknown>) => void;
}) {
  const { t } = useI18n();
  const [customOpen, setCustomOpen] = useState(false);
  const [customText, setCustomText] = useState("");
  const [textValue, setTextValue] = useState("");
  // R-v1.0.309: select/confirm 两阶段交互 state
  // phase="choose"：展示选项按钮，等待用户选中
  // phase="confirm"：展示已选中项 + 补充输入框 + 提交按钮
  const [phase, setPhase] = useState<"choose" | "confirm">("choose");
  const [pendingChoice, setPendingChoice] = useState<string | Record<string, unknown>>("");
  const [extraNote, setExtraNote] = useState("");
  // Agent 暂停等待输入时 isRunning 为 true，但按钮应可点击；
  // 仅已回答或出错时禁用
  const disabled = answered || item.status === "error";
  const kind = item.kind ?? "select";
  const schemaEntries = item.submissionSchema
    ? Object.entries(item.submissionSchema).map(([key, label]) => ({ key, label: String(label) }))
    : [];

  // 是否启用"两阶段：选项→下一步补充→提交"
  // select（有 options）和 confirm 都走两阶段；input/editor 本身是单阶段输入，保持原样
  const useTwoPhase = (kind === "select" && item.options.length > 0) || kind === "confirm";

  // 两阶段：用户点击 select 选项按钮，先记录选择进入 confirm 阶段
  const handleSelectOption = (opt: string) => {
    const isCustom = /其它|其他|other/i.test(opt);
    if (isCustom) {
      setCustomOpen(true);
      return;
    }
    setPendingChoice(opt);
    setPhase("confirm");
  };

  // 两阶段：用户点击 confirm 的"确认"/"取消"按钮，先记录选择进入 confirm 阶段
  const handleConfirmChoice = (choice: string | Record<string, unknown>) => {
    setPendingChoice(choice);
    setPhase("confirm");
  };

  // 两阶段：用户点击"返回重选"
  const handleBackToChoose = () => {
    setPhase("choose");
    setPendingChoice("");
    setExtraNote("");
  };

  // 两阶段：统一拼 answer（纯文本 / schema 结构化对象）
  const buildTwoPhaseAnswer = (
    choice: string | Record<string, unknown>,
    note: string,
  ): string | Record<string, unknown> => {
    const trimmedNote = note.trim();
    // 结构化 schema 单字段（非 field 前缀）：返回对象 { [key]: choice, note?: note }
    if (schemaEntries.length === 1 && !schemaEntries[0].key.startsWith("field")) {
      const base =
        typeof choice === "string"
          ? { [schemaEntries[0].key]: choice.trim() }
          : (choice as Record<string, unknown>);
      if (trimmedNote) {
        return { ...base, note: trimmedNote };
      }
      return base;
    }
    // 多字段 schema / 非 schema：纯文本拼接
    const choiceText = typeof choice === "string" ? choice.trim() : JSON.stringify(choice);
    if (trimmedNote) {
      return `${choiceText}\n${t("chat.ask_user.note_label")}：${trimmedNote}`;
    }
    return choiceText;
  };

  const submitTwoPhase = (skipNote = false) => {
    const finalNote = skipNote ? "" : extraNote;
    if (!pendingChoice || (typeof pendingChoice === "string" && !pendingChoice.trim())) return;
    onAnswer(buildTwoPhaseAnswer(pendingChoice, finalNote));
  };

  const buildStructuredFromText = (text: string): string | Record<string, unknown> => {
    const value = text.trim();
    if (schemaEntries.length === 1 && !schemaEntries[0].key.startsWith("field")) {
      return { [schemaEntries[0].key]: value };
    }
    return value;
  };

  const submitCustom = () => {
    const text = customText.trim();
    if (!text) return;
    onAnswer(buildStructuredFromText(text));
  };

  const submitText = () => {
    const text = textValue.trim();
    if (!text) return;
    onAnswer(buildStructuredFromText(text));
  };

  const headerLabel = kind === "confirm" ? "chat.ask_user.title" : "chat.ask_user.title";

  return (
    <div className="flex flex-col items-start fade-in">
      <div className="my-1 border rounded bg-surface-active/50 border-accent/20 max-w-[90%] min-w-[280px]">
        <div className="flex items-center gap-2 px-3 py-2 text-xs border-b border-border/60">
          <FiMessageSquare className="w-3.5 h-3.5 text-accent shrink-0" />
          <span className="text-text-secondary font-medium">{t(headerLabel)}</span>
          {item.status === "running" && (
            <span className="text-warning subtle-pulse">{t("chat.tool.running")}</span>
          )}
          {item.status === "error" && <span className="text-error">{t("chat.tool.error")}</span>}
        </div>
        <div className="px-3 py-2.5">
          <div className="text-sm text-text mb-2 leading-relaxed prose-sm"><MarkdownRenderer content={item.question || t("chat.ask_user.empty_question")} preprocess /></div>

          {/* confirm + select：两阶段交互，phase 驱动 */}
          {useTwoPhase && phase === "choose" && (
            <>
              {/* confirm：确认/取消 —— 进入 confirm 阶段而非直接提交 */}
              {kind === "confirm" && (
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => handleConfirmChoice(
                      schemaEntries.length > 0
                        ? Object.fromEntries(schemaEntries.map((s) => [s.key, "是"]))
                        : "确认"
                    )}
                    className="px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {t("chat.ask_user.confirm")}
                  </button>
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => handleConfirmChoice(
                      schemaEntries.length > 0
                        ? Object.fromEntries(schemaEntries.map((s) => [s.key, "否"]))
                        : "取消"
                    )}
                    className="px-3 py-1.5 text-xs border border-border bg-surface rounded hover:bg-surface-hover disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {t("chat.ask_user.cancel")}
                  </button>
                </div>
              )}

              {/* select：选项按钮 + 其它自定义输入（默认） */}
              {kind === "select" && item.options.length > 0 && (
                <div className="flex flex-col gap-1.5">
                  {item.options.map((opt, i) => (
                    <button
                      key={i}
                      type="button"
                      disabled={disabled}
                      onClick={() => handleSelectOption(opt)}
                      className="text-left text-xs px-3 py-1.5 rounded border border-border bg-surface hover:border-accent/50 hover:bg-surface-hover disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                    >
                      {opt}
                    </button>
                  ))}
                  {customOpen && (
                    <div className="flex items-center gap-1.5 mt-1">
                      <input
                        autoFocus
                        value={customText}
                        onChange={(e) => setCustomText(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") submitCustom();
                        }}
                        placeholder={t("chat.ask_user.custom_placeholder")}
                        className="flex-1 min-w-0 text-xs px-2 py-1.5 rounded border border-accent/40 bg-surface text-text focus:outline-none focus:border-accent"
                      />
                      <button
                        type="button"
                        onClick={submitCustom}
                        disabled={!customText.trim()}
                        className="shrink-0 px-2.5 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 transition-colors"
                      >
                        {t("chat.ask_user.submit")}
                      </button>
                    </div>
                  )}
                </div>
              )}
            </>
          )}

          {/* confirm 阶段：已选中项高亮 + 补充输入 + 提交/返回 */}
          {useTwoPhase && phase === "confirm" && (
            <div className="flex flex-col gap-2">
              {/* 已选中项高亮 */}
              <div className="flex items-center gap-1.5">
                <span className="text-2xs text-text-secondary">{t("chat.ask_user.selected")}</span>
                <span className="text-xs px-2 py-0.5 rounded bg-accent/15 text-accent border border-accent/30 font-medium">
                  {typeof pendingChoice === "string"
                    ? pendingChoice
                    : JSON.stringify(pendingChoice)}
                </span>
              </div>

              {/* 补充内容 textarea */}
              <div className="flex flex-col gap-1">
                <label className="text-2xs text-text-secondary">
                  {t("chat.ask_user.note_optional")}
                </label>
                <textarea
                  autoFocus
                  value={extraNote}
                  onChange={(e) => setExtraNote(e.target.value)}
                  rows={3}
                  placeholder={t("chat.ask_user.note_placeholder")}
                  className="w-full text-xs px-2 py-1.5 rounded border border-accent/40 bg-surface text-text focus:outline-none focus:border-accent resize-y"
                />
              </div>

              {/* 提交按钮行 */}
              <div className="flex items-center justify-between gap-2">
                <button
                  type="button"
                  disabled={disabled}
                  onClick={handleBackToChoose}
                  className="px-2.5 py-1.5 text-xs text-text-secondary hover:text-text disabled:opacity-50 transition-colors"
                >
                  {t("chat.ask_user.back")}
                </button>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => submitTwoPhase(true)}
                    className="px-3 py-1.5 text-xs border border-border bg-surface rounded hover:bg-surface-hover disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {t("chat.ask_user.submit_without_note")}
                  </button>
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => submitTwoPhase(false)}
                    className="px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {t("chat.ask_user.submit")}
                  </button>
                </div>
              </div>
            </div>
          )}

          {/* input：单行文本输入 */}
          {kind === "input" && (
            <div className="flex items-center gap-1.5">
              <input
                autoFocus
                value={textValue}
                onChange={(e) => setTextValue(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") submitText();
                }}
                placeholder={item.placeholder || t("chat.ask_user.custom_placeholder")}
                className="flex-1 min-w-0 text-xs px-2 py-1.5 rounded border border-accent/40 bg-surface text-text focus:outline-none focus:border-accent"
              />
              <button
                type="button"
                onClick={submitText}
                disabled={!textValue.trim()}
                className="shrink-0 px-2.5 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 transition-colors"
              >
                {t("chat.ask_user.submit")}
              </button>
            </div>
          )}

          {/* editor：多行编辑 */}
          {kind === "editor" && (
            <div className="flex flex-col gap-1.5">
              <textarea
                autoFocus
                value={textValue}
                onChange={(e) => setTextValue(e.target.value)}
                rows={4}
                placeholder={item.placeholder || t("chat.ask_user.editor_placeholder")}
                className="w-full text-xs px-2 py-1.5 rounded border border-accent/40 bg-surface text-text focus:outline-none focus:border-accent resize-y"
              />
              <div className="flex justify-end">
                <button
                  type="button"
                  onClick={submitText}
                  disabled={!textValue.trim()}
                  className="shrink-0 px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 transition-colors"
                >
                  {t("chat.ask_user.submit")}
                </button>
              </div>
            </div>
          )}

          {/* 无可用输入方式（select 但无 options）兜底 */}
          {kind === "select" && item.options.length === 0 && (
            <p className="text-xs text-text-tertiary">{t("chat.ask_user.no_options")}</p>
          )}

          {answered && (
            <p className="mt-2 text-xs text-success flex items-center gap-1">
              <FiCheck className="w-3 h-3" /> {t("chat.ask_user.answered")}
            </p>
          )}
        </div>
      </div>
    </div>
  );
});

/**
 * v1.0.436：为「运行中」的工具卡片提供每秒递增的已用秒数。
 *
 * 需求：长耗时工具（`run_subagents_parallel` 实测 336~400s、`run_command` 编译类）
 * 在运行期间必须能看到「已用 Ns」且每秒变化，工具成功/失败/被**中断**后**冻结**
 * 不再跳动（被中断时不丢耗时：无真实 durationMs 时保留运行期最后一拍的秒数）。
 *
 * 实现要点：
 * - 仅在 `active === true` 时才启动 1s 定时器，停止后不残留（避免长会话里几十个
 *   定时器常驻）；冻结值靠 `frozenRef` 保留，定时器清理前把最后一秒写回。
 * - 全局共用一个「秒级心跳」更省资源，但会让所有卡片无差别重渲染；这里按需
 *   启停，定时器数量最多等于同时运行的工具数（通常 1~2 个），成本可忽略。
 * - 冻结时以工具真实的 `duration_ms` 为准（若可得），比定时器误差更可信。
 *
 * v1.0.439：改为**只有超过 3 秒还没完成**才显示用时。
 *   3 秒内完成的工具占绝大多数（读文件、列目录、grep…），给它们都挂一个
 *   「已用 Ns」是纯噪音：既占横向空间，又让眼睛在快速滚动的对话里不断被数字
 *   勾住。真正需要计时的是那种卡住、让人怀疑是不是死了的调用。
 *   实现上未达阈值前**不写 state**，因此短耗时工具连每秒重渲染都不会触发 ——
 *   省掉的是渲染开销，而不只是视觉噪音。
 */
const ELAPSED_VISIBLE_THRESHOLD_SEC = 3;

function useElapsedSeconds(
  startedAt: number | undefined,
  active: boolean,
  frozenMs?: number
): number | undefined {
  const [secs, setSecs] = useState<number | undefined>(undefined);

  useEffect(() => {
    if (startedAt === undefined) {
      setSecs(undefined);
      return;
    }
    // 冻结态：工具已结束（成功 / 失败 / 中断）。
    // - 优先用后端回填的真实耗时（durationMs）折算秒；
    // - 若未带真实耗时（典型如被「中断」：后端不发 finished、不回填 duration_ms，
    //   前端只在残留 running 卡片上打 interrupted 标记），则**保留运行期定时器
    //   最后一拍的已显示秒数** —— 让「已用 Ns」继续可见且不再跳动，
    //   而不是退回 undefined 导致长耗时命令被中断后只剩一句「已中断」、看不到耗时。
    //   定时器在下方不会重启，故该值自然冻结、不再增长。
    if (!active) {
      if (frozenMs !== undefined) {
        setSecs(Math.max(0, Math.round(frozenMs / 1000)));
      }
      // frozenMs 缺失时不做任何改写：secs 保留运行期最后一拍的值（prev），冻结展示。
      return;
    }
    // v1.0.439：未达阈值前不写入 state —— 短耗时工具因此完全不会触发重渲染
    const tick = () => {
      const s = Math.max(0, Math.floor((Date.now() - startedAt) / 1000));
      if (s >= ELAPSED_VISIBLE_THRESHOLD_SEC) {
        setSecs(s);
      }
    };
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [startedAt, active, frozenMs]);

  // v1.0.439：未达阈值一律不显示（含冻结态的短耗时工具）
  return secs !== undefined && secs >= ELAPSED_VISIBLE_THRESHOLD_SEC ? secs : undefined;
}

/**
 * v1.0.437：权限请求卡片。
 *
 * 三个选项对应用户诉求原文「不允许 / 本次允许 / 加入白名单」。
 * 其中「加入白名单」**必须做专门处理**，不能只按工具名放行 ——
 * 工具名粒度意味着「允许 read_file」会连带放开该工具触及的所有路径，
 * 远超用户意图。因此点击后展开路径模式输入框，由用户明确确认范围：
 *
 * - 留空并确认 → 等价于「对该工具永久放行」（保留旧行为）
 * - 填具体路径（如 `E:/proj/.env`）→ 只放行该文件
 * - 填目录通配（如 `E:/proj/**`）→ 放行该目录全部内容
 *
 * 默认预填从工具参数里解析出的目标路径，减少用户输入成本。
 */
const PermissionApprovalCard = ({
  item,
  isRunning,
  onApproval,
}: {
  item: Extract<ChatDisplayItem, { type: "permission" }>;
  isRunning: boolean;
  onApproval: (approved: boolean, approveAll?: boolean, pathPattern?: string) => void;
}) => {
  const { t } = useI18n();
  const [showWhitelistInput, setShowWhitelistInput] = useState(false);
  const [pathPattern, setPathPattern] = useState("");

  // 从首个工具参数里猜出目标路径，作为输入框的默认值
  // v1.0.442：把建议的单个文件路径**提升为其所在目录的通配**。
  //
  // 【为什么要改】此前 suggestedPath 直接取工具参数里的 `file_path`，即单个文件。
  // 用户点「加入白名单」后只放行了那一个文件，Agent 读下一个文件必然再弹一次 ——
  // 表现为「点了白名单还在反复申请」，实际是授权粒度太细，不是白名单失效。
  //
  // 提升到目录后，一次授权即可覆盖该目录下后续所有读写，符合用户点「白名单」
  // 的真实意图（免去反复确认）。用户仍可手动改回具体文件或 `*.ext` 后缀匹配。
  const suggestedPath = useMemo(() => {
    for (const tool of item.tools) {
      if (!tool.args) continue;
      try {
        const parsed = JSON.parse(tool.args);
        for (const key of ["file_path", "path", "filePath", "cwd"]) {
          const v = parsed?.[key];
          if (typeof v === "string" && v.trim()) {
            const raw = v.trim();
            // 已是通配（** 或 *）则原样保留，不做提升
            if (raw.includes("*")) return raw;
            const normalized = raw.replace(/\\/g, "/");
            const lastSlash = normalized.lastIndexOf("/");
            if (lastSlash <= 0) {
              // 没有目录部分（如 "foo.txt"）：退回原值，交给用户自己填
              return raw;
            }
            const dir = normalized.slice(0, lastSlash);
            return `${dir}/**`;
          }
        }
      } catch {
        // 参数不是合法 JSON（模型偶尔会输出残缺 JSON），忽略即可
      }
    }
    return "";
  }, [item.tools]);

  // 展开时若用户没改过，预填建议路径
  const effectivePattern = pathPattern.trim() || suggestedPath;

  return (
    <div className="flex flex-col items-start">
      <div className="my-2 border border-error/30 rounded bg-error/10 p-2 w-full">
        <div className="text-xs text-text-secondary mb-2">{t("chat.permission.title")}</div>
        {item.tools.map((tool, i) => (
          <div key={i} className="mb-1 text-xs">
            <span className="font-mono text-error">{tool.tool_name}</span>
            <div className="text-text-tertiary ml-2 mt-0.5">
              {t("chat.permission.reason")}: {tool.reason}
            </div>
            <pre className="mt-0.5 whitespace-pre-wrap text-text-secondary">{tool.args}</pre>
          </div>
        ))}

        {showWhitelistInput && (
          <div className="mt-2 p-2 rounded bg-surface-active/60 border border-border">
            <label className="block text-xs text-text-secondary mb-1">
              {t("chat.approval.path_pattern_label")}
            </label>
            <input
              type="text"
              value={pathPattern}
              onChange={(e) => setPathPattern(e.target.value)}
              placeholder={suggestedPath || "E:/proj/.env"}
              disabled={!isRunning}
              className="w-full px-2 py-1 text-xs font-mono bg-surface border border-border rounded
                         text-text-primary focus:outline-none focus:border-accent
                         disabled:opacity-50"
            />
            <div className="mt-1 text-2xs text-text-tertiary leading-relaxed">
              {t("chat.approval.path_pattern_hint")}
            </div>
            <div className="flex gap-2 mt-2">
              <button
                onClick={() => {
                  setShowWhitelistInput(false);
                  setPathPattern("");
                }}
                className="px-2 py-1 text-xs bg-surface-hover text-text-secondary rounded hover:bg-surface-hover/70"
              >
                {t("chat.approval.cancel")}
              </button>
              <button
                onClick={() => {
                  setShowWhitelistInput(false);
                  // 有路径 → 按路径授权（第三参数）；无路径 → 退回旧的工具名白名单
                  if (effectivePattern) {
                    onApproval(true, false, effectivePattern);
                  } else {
                    onApproval(true, true);
                  }
                  setPathPattern("");
                }}
                disabled={!isRunning}
                className="px-2 py-1 text-xs bg-primary/20 text-primary rounded hover:bg-primary/30 disabled:opacity-50"
              >
                {t("chat.approval.confirm_whitelist")}
              </button>
            </div>
          </div>
        )}

        {!showWhitelistInput && (
          <div className="flex gap-2 mt-2">
            <button
              onClick={() => onApproval(false)}
              disabled={!isRunning}
              title={!isRunning ? t("chat.approval.not_running_reject") : undefined}
              className="px-2 py-1 text-xs bg-error/20 text-error rounded hover:bg-error/30 disabled:opacity-50"
            >
              {t("chat.approval.reject")}
            </button>
            <button
              onClick={() => onApproval(true)}
              disabled={!isRunning}
              title={!isRunning ? t("chat.approval.not_running") : undefined}
              className="px-2 py-1 text-xs bg-success/20 text-success rounded hover:bg-success/30 disabled:opacity-50"
            >
              {t("chat.approval.approve")}
            </button>
            <button
              onClick={() => setShowWhitelistInput(true)}
              disabled={!isRunning}
              title={!isRunning ? t("chat.approval.not_running") : undefined}
              className="px-2 py-1 text-xs bg-primary/20 text-primary rounded hover:bg-primary/30 disabled:opacity-50"
            >
              {t("chat.approval.whitelist")}
            </button>
          </div>
        )}
      </div>
    </div>
  );
};

const MessageItem = memo(
  ({ item, index, isStreaming, streamingLikelySummary, isExpanded, onToggleExpand, onApproval, isRunning, onRetry, onAccept, onReject, acceptRejectState = "none", roundIndex, onRollback, onAskUserAnswer, askUserAnswered = false, reasoningPreviewLen, msgAnchorId, msgFocused = false, conflictFiles = [], selfCorrected = false, isFirstAfterUser = false, summarySlot, processExpanded = false, onToggleProcessExpand }: MessageItemProps) => {
    const { t } = useI18n();
    // v1.0.436：工具卡片的「已用 Ns」。**必须在组件顶层调用**——
    // 工具卡片的 JSX 位于 `if (item.type === "tool_call")` 分支内，
    // 把 hook 写进那里会违反 Hooks 规则（渲染顺序随 item 类型变化而错乱，
    // 直接导致运行时报错/状态错位）。这里无条件调用，再由 hook 内部按
    // startedAt 是否存在来决定是否启用。
    const isToolItem = item.type === "tool_call";
    const toolIsRunning = isToolItem && item.status === "running";
    const elapsedSecs = useElapsedSeconds(
      isToolItem ? (item as ToolCallDisplayItem).startedAt : undefined,
      toolIsRunning,
      isToolItem ? (item as ToolCallDisplayItem).durationMs : undefined
    );
    // 复制指向本条消息的 `#msg-<id>` 链接（供跨消息引用与定位跳转）
    const handleCopyLink = () => {
      if (!msgAnchorId) return;
      const url = `${location.origin}${location.pathname}#msg-${msgAnchorId}`;
      navigator.clipboard.writeText(url).then(() => {
        toast("success", t("chat.copy.link"));
      });
    };
    const LinkButton = (
      <button
        type="button"
        onClick={handleCopyLink}
        disabled={!msgAnchorId}
        title={msgAnchorId ? t("chat.copy-link.tooltip") : undefined}
        aria-label={t("chat.copy-link.tooltip")}
        className="shrink-0 flex items-center gap-0.5 text-2xs text-text-tertiary hover:text-accent transition-colors select-none disabled:opacity-40"
      >
        <FiLink className="w-3 h-3" />
      </button>
    );
    switch (item.type) {
      case "user": {
        const userTime = formatMessageTime(item.timestamp);
        const handleCopy = () => {
          navigator.clipboard.writeText(item.content).then(() => {
            toast("success", t("chat.copy.success"));
          });
        };
        return (
          <div
            className={`flex flex-col items-end fade-in ${
              index > 0 ? "mt-6" : ""
            } ${msgFocused ? "ring-2 ring-accent/70 rounded-xl" : ""}`}
            id={msgAnchorId ? `msg-${msgAnchorId}` : undefined}
          >
            <div className="flex items-start gap-2 max-w-[90%]">
              {/* 回退到本轮聊天之前的状态按钮（位于用户消息内容左侧） */}
              {typeof roundIndex === "number" && onRollback && (
                <button
                  type="button"
                  onClick={() => onRollback(roundIndex)}
                  title={t("chat.rollback.tooltip")}
                  aria-label={t("chat.rollback.tooltip")}
                  className="group mt-0.5 shrink-0 w-6 h-6 flex items-center justify-center rounded text-text-tertiary hover:text-accent hover:bg-surface-hover transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
                >
                  <FiRotateCcw className="w-3.5 h-3.5" />
                </button>
              )}
              <div className="text-sm border-2 border-accent rounded px-3 py-1.5">
                {item.images && item.images.length > 0 && (
                  <div className="flex flex-wrap gap-2 mb-2">
                    {item.images.map((img, i) => (
                      <img
                        key={i}
                        src={`data:${img.media_type};base64,${img.data}`}
                        alt={`${t("chat.images_attached")} ${i + 1}`}
                        className="max-w-[220px] max-h-[220px] rounded object-contain border border-border/40 bg-border/10"
                      />
                    ))}
                  </div>
                )}
                {/* 用户输入一律原文显示，不做 Markdown 格式化 */}
                <div className="whitespace-pre-wrap break-words leading-[1.6]">{item.content}</div>
              </div>
            </div>
            <div className="flex items-center gap-2 mt-0.5">
              <button
                type="button"
                onClick={handleCopy}
                title={t("chat.copy.tooltip")}
                aria-label={t("chat.copy.tooltip")}
                className="shrink-0 flex items-center gap-0.5 text-2xs text-text-tertiary hover:text-accent transition-colors select-none"
              >
                <FiCopy className="w-3 h-3" />
                <span>{t("chat.copy")}</span>
              </button>
              {LinkButton}
              {userTime && (
                <span className="text-2xs text-text-tertiary select-none">{userTime}</span>
              )}
            </div>
          </div>
        );
      }
      case "assistant": {
        const assistantTime = formatMessageTime(item.timestamp);
        return (
          <div
            className={`flex flex-col items-start fade-in ${
              // 与用户消息同一节奏（mt-6）：轮次之间保留一致呼吸区，
              // 原先用户侧是 mt-[70px] 而助手侧为 0，导致「70px 空洞 + 紧贴」割裂。
              isFirstAfterUser ? "" : "mt-6"
            } ${msgFocused ? "ring-2 ring-accent/70 rounded-xl" : ""}`}
            id={msgAnchorId ? `msg-${msgAnchorId}` : undefined}
          >
            <div className="max-w-[90%] text-sm">
              {/* v1.0.320：每轮 user 之后的第一条助手消息才显示 logo + SinoCode 前缀 */}
              {isFirstAfterUser && (
                <div className="flex items-center gap-1.5 mb-1.5 select-none">
                  <img
                    src="/logo.png"
                    alt=""
                    className="w-3.5 h-3.5 object-contain shrink-0 opacity-90"
                    draggable={false}
                  />
                  <span className="text-xs font-semibold text-accent tracking-wide">
                    SinoCode
                  </span>
                  {isStreaming && (
                    <span className="inline-block w-1.5 h-1.5 rounded-full bg-accent animate-pulse ml-0.5" />
                  )}
                </div>
              )}
              {item.reasoning && (
                <ReasoningBlocks
                  reasoning={item.reasoning}
                  isStreaming={!!isStreaming}
                  reasoningPreviewLen={reasoningPreviewLen}
                />
              )}
              <CollapsibleAssistantContent
                content={item.content}
                isStreaming={!!isStreaming}
                streamingLikelySummary={streamingLikelySummary}
                isTurnFinal={item.isTurnFinal}
              />
            </div>
            <div className="flex items-center gap-2 mt-0.5">
              {assistantTime && !isStreaming && (
                <span className="text-2xs text-text-tertiary select-none">{assistantTime}</span>
              )}
              {!isStreaming && LinkButton}
            </div>
          </div>
        );
      }
      case "tool_call": {
        const toggleId = item.call_id || String(index);
        const isFileEditing = FILE_EDITING_TOOLS.has(item.tool_name);
        const showAcceptReject =
          isFileEditing &&
          item.status === "success" &&
          !isRunning &&
          acceptRejectState === "none" &&
          !!onAccept &&
          !!onReject;
        // P3-盲区三：多文件编辑工具的文件列表（点击可跳转到 Editor 的 diff 标签）
        const multiFiles = item.tool_name === "multi_file_edit" && item.status === "success"
          ? extractFilePaths(item.tool_args)
          : [];
        const showMultiFileSummary = multiFiles.length > 1;
        // LLM 自洽纠正：被后续同工具成功重试覆盖的失败调用，不再作为醒目错误展示
        const treatedAsError = item.status === "error" && !selfCorrected;
        // 可恢复错误（参数无效/文件不存在/工具不存在/瞬时，模型可自我纠正）以中性样式展示并打印具体原因，
        // 避免醒目红色打断；致命错误（持久/未知/网络/超时等）仍保留红色警示。
        const softRecoverable = treatedAsError && item.recoverable === true;
        const hardError = treatedAsError && !softRecoverable;
        // 工具调用失败原因：始终优先打印后端透传的具体 error_message（已清洗掉冗余
        // 的「工具 X 执行失败」前缀与噪音行）；后端确无原因时回退"原因未知"，
        // 不再用文件路径兜底（用户要求：失败时显示原因，不要显示路径）。
        const errorReasonText = hardError || softRecoverable ? (item.errorReason || "") : "";
        const displayReason = cleanToolErrorReason(errorReasonText, item.tool_name);
        const getFallbackErrorText = () => {
          if (!treatedAsError) return "";
          return fallbackToolErrorText();
        };
        // #5 冲突悬停说明：不再显示可视化角标（避免与工具图标重复），仅在整行悬停时提示
        const conflictTooltip = conflictFiles
          .map((cf) => `${cf.file}：此前已被编辑 ${cf.priorEditCount} 次，注意修改位置是否重叠（潜在冲突）`)
          .join("\n");
        return (
          <div className="flex flex-col items-start fade-in">
            <div
              className={`my-1 border rounded bg-surface-active/50 transition-colors ${hardError ? "border-error/30" : isFileEditing ? "border-accent/20" : "border-border"}`}
              title={conflictFiles.length > 0 ? conflictTooltip : undefined}
            >
              <div
                className="flex items-center gap-2 px-2 py-1.5 cursor-pointer text-xs hover:bg-surface-hover/50 transition-colors rounded-t"
                aria-expanded={isExpanded}
                {...accessibleClick(() => onToggleExpand(toggleId))}
              >
                {isExpanded ? <FiChevronDown className="w-3 h-3 text-text-tertiary" /> : <FiChevronRight className="w-3 h-3 text-text-tertiary" />}
                <FiCpu className={`w-3 h-3 ${item.status === "error" ? (selfCorrected ? "text-success" : softRecoverable ? "text-text-tertiary" : "text-error") : item.status === "success" ? "text-success" : item.status === "interrupted" ? "text-text-tertiary" : "text-warning"}`} />
                <span className={`font-mono ${item.status === "error" ? (selfCorrected || softRecoverable ? "text-text-secondary" : "text-error") : item.status === "success" ? "text-text-secondary" : item.status === "interrupted" ? "text-text-tertiary line-through" : "text-warning"}`}>{item.tool_name}</span>
                {/* v1.0.467：后台任务「完成/失败」横幅——此前对 LLM 侧注入的 user nudge
                    消息统一着 warning 黄（含成功完成），观感上像出问题需介入；
                    现按结果分色：成功→success 绿、失败/放弃→error 红，去掉「黄色=成功」的误导。 */}
                {item.status === "running" && <span className="text-warning subtle-pulse">{t("chat.tool.running")}</span>}
                {/* v1.0.436：长耗时工具在「运行中...」后跟每秒递增的秒数；
                    工具成功/失败后按真实 duration_ms 冻结，不再变化。 */}
                {elapsedSecs !== undefined && (
                  <span
                    className={toolIsRunning ? "text-text-tertiary font-mono tabular-nums" : "text-text-tertiary font-mono tabular-nums"}
                    title={t("chat.tool.elapsed")}
                  >
                    {elapsedSecs}s
                  </span>
                )}
                {/* v1.0.433：并行子代理跑完一个就报一个数，别再只剩一句「运行中...」 */}
                {item.status === "running" && item.subagentProgress && item.subagentProgress.total > 0 && (
                  <span className="text-accent subtle-pulse">
                    {t("chat.tool.subagent_progress")} {item.subagentProgress.completed}/{item.subagentProgress.total}
                  </span>
                )}
                {item.status === "success" && <span className="text-success">{t("chat.tool.success")}</span>}
                {item.status === "error" &&
                  !selfCorrected &&
                  !displayReason && (
                    <span className="text-text-secondary">{getFallbackErrorText()}</span>
                  )}
                {item.status === "error" && selfCorrected && <span className="text-success">{t("chat.tool.retried")}</span>}
                {item.status === "interrupted" && <span className="text-text-tertiary">{t("chat.tool.interrupted")}</span>}
                {acceptRejectState === "accepted" && (
                  <span className="text-success flex items-center gap-0.5">
                    <FiCheck className="w-3 h-3" /> {t("chat.accepted")}
                  </span>
                )}
                {acceptRejectState === "rejected" && (
                  <span className="text-text-tertiary flex items-center gap-0.5">
                    <FiRotateCcw className="w-3 h-3" /> {t("chat.rejected")}
                  </span>
                )}
                {isFileEditing && item.tool_name !== "delete_file" && item.status === "success" && (
                  <span className="text-accent/70 text-2xs" title="Diff 预览已在编辑器中打开">
                    · Diff 预览
                  </span>
                )}
              </div>
              {!!displayReason && (
                <div className={`px-3 py-1.5 text-xs border-t whitespace-pre-wrap break-words ${softRecoverable ? "border-border text-text-secondary" : "border-error/20 text-error/90"}`}>
                  <span className="font-medium mr-1">{t("chat.tool.error_reason")}</span>
                  {displayReason}
                </div>
              )}
              {/* v1.0.436 P1：子代理运行期明细。
                  此前仅在 `status === "running"` 时渲染，导致批次一结束（无论成败）
                  这块明细立刻消失 —— 用户恰恰在这时最需要知道「哪个失败了、为什么」，
                  只能看到一句笼统的「已中断」。现改为只要有子代理明细就展示，
                  工具完成后作为「执行明细」保留在卡片里。 */}
              {item.subagentProgress && (item.subagentProgress.action?.action || item.subagentProgress.entries.length > 0) && (
                <div className="px-3 py-1.5 border-t border-border text-xs space-y-0.5">
                  {item.status === "running" && item.subagentProgress.action && item.subagentProgress.action.action && (
                    <div className="text-text-tertiary truncate flex items-center gap-1">
                      <FiLoader className="w-3 h-3 shrink-0 animate-spin" />
                      <span>{item.subagentProgress.action.name}</span>
                      <span className="truncate">{item.subagentProgress.action.action}</span>
                    </div>
                  )}
                  {item.subagentProgress.entries.length > 0 && (
                    <div className="space-y-0.5">
                      <div className="text-text-tertiary">
                        {item.status === "running" ? t("chat.tool.subagent_done") : t("chat.tool.subagent_summary")}：
                        {/* v1.0.436：明确「成功几个 / 失败几个」，不再让用户自己数 */}
                        {(() => {
                          const ok = item.subagentProgress!.entries.filter((e) => e.success).length;
                          const bad = item.subagentProgress!.entries.length - ok;
                          if (bad === 0) return ` ${ok} 成功`;
                          if (ok === 0) return ` ${bad} 失败`;
                          return ` ${ok} 成功 / ${bad} 失败`;
                        })()}
                      </div>
                      {item.subagentProgress.entries.map((e, i) => (
                        <div key={`${e.name}-${i}`} className="flex items-start gap-1 min-w-0">
                          {e.success ? (
                            <FiCheck className="w-3 h-3 shrink-0 mt-0.5 text-success" />
                          ) : (
                            <FiX className="w-3 h-3 shrink-0 mt-0.5 text-error" />
                          )}
                          <span className={e.success ? "text-text-secondary" : "text-error/90"}>
                            {e.name}
                          </span>
                          {e.detail && (
                            <span className="text-text-tertiary truncate min-w-0" title={e.detail}>{e.detail}</span>
                          )}
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              )}
              {isExpanded && (
                <div className="px-3 pb-2 text-xs font-mono text-text-secondary border-t border-border">
                  <div className="mt-1">
                    <span className="text-text-tertiary">{t("chat.tool.input")}</span>
                    <pre className="mt-0.5 whitespace-pre-wrap">
                      {typeof item.tool_args === "string"
                        ? item.tool_args
                        : JSON.stringify(item.tool_args, null, 2)}
                    </pre>
                  </div>
                  {showMultiFileSummary && (
                    <div className="mt-2 pt-2 border-t border-border">
                      <span className="text-text-tertiary">修改的文件 ({multiFiles.length}):</span>
                      <div className="mt-1 space-y-0.5">
                        {multiFiles.map((fp) => {
                          const fn = fp.split(/[/\\]/).pop() || fp;
                          return (
                            <button
                              key={fp}
                              onClick={() => emit("focus-editor-tab", { filePath: fp })}
                              className="flex items-center gap-1 text-text-secondary hover:text-text hover:bg-surface-hover rounded px-1 py-0.5 w-full text-left"
                            >
                              <FiFile className="w-3 h-3 shrink-0" />
                              <span>{fn}</span>
                              <span className="text-text-tertiary truncate ml-1 text-2xs">{fp}</span>
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  )}
                </div>
              )}
              {showAcceptReject && (
                <div className="flex gap-2 px-3 py-1.5 border-t border-border text-xs">
                  <button
                    onClick={onAccept}
                    className="flex items-center gap-1 px-2 py-1 rounded bg-success/20 text-success hover:bg-success/30 transition-colors"
                    aria-label={t("chat.accept.tooltip")}
                  >
                    <FiCheck className="w-3 h-3" />
                    {t("chat.accept")}
                  </button>
                  <button
                    onClick={onReject}
                    className="flex items-center gap-1 px-2 py-1 rounded bg-error/20 text-error hover:bg-error/30 transition-colors"
                    aria-label={t("chat.reject.tooltip")}
                  >
                    <FiRotateCcw className="w-3 h-3" />
                    {t("chat.reject")}
                  </button>
                </div>
              )}
            </div>
          </div>
        );
      }
      case "ask_user":
        return (
          <AskUserCard
            item={item}
            isRunning={isRunning}
            answered={askUserAnswered}
            onAnswer={(answer) => onAskUserAnswer?.(item.call_id, answer)}
          />
        );
      case "approval":
        return (
          <div className="flex flex-col items-start">
            <div className="my-2 border border-warning/30 rounded bg-warning/10 p-2">
              <div className="text-xs text-text-secondary mb-2">{t("chat.approval.title")}</div>
              {item.tools.map((tool, i) => (
                <div key={i} className="mb-1 text-xs">
                  <span className="font-mono text-warning">{tool.tool_name}</span>
                  <span className="text-text-tertiary ml-2">({tool.risk_level})</span>
                  <pre className="mt-0.5 whitespace-pre-wrap text-text-secondary">{tool.args}</pre>
                </div>
              ))}
              <div className="flex gap-2 mt-2">
                <button
                  onClick={() => onApproval(true)}
                  disabled={!isRunning}
                  title={!isRunning ? t("chat.approval.not_running") : undefined}
                  className="px-2 py-1 text-xs bg-success/20 text-success rounded hover:bg-success/30 disabled:opacity-50"
                >
                  {t("chat.approval.approve")}
                </button>
                <button
                  onClick={() => onApproval(true, true)}
                  disabled={!isRunning}
                  title={!isRunning ? t("chat.approval.not_running") : undefined}
                  className="px-2 py-1 text-xs bg-primary/20 text-primary rounded hover:bg-primary/30 disabled:opacity-50"
                >
                  {t("chat.approval.whitelist")}
                </button>
                <button
                  onClick={() => onApproval(false)}
                  disabled={!isRunning}
                  title={!isRunning ? t("chat.approval.not_running_reject") : undefined}
                  className="px-2 py-1 text-xs bg-error/20 text-error rounded hover:bg-error/30 disabled:opacity-50"
                >
                  {t("chat.approval.reject")}
                </button>
              </div>
            </div>
          </div>
        );
      case "permission":
        return (
          <PermissionApprovalCard
            item={item}
            isRunning={isRunning}
            onApproval={onApproval}
          />
        );
      case "compaction_summary": {
        // 压缩摘要独立卡片：默认折叠，点击展开查看压缩前进展与已读/已修改文件
        return <CompactionSummaryCard item={item} />;
      }
      case "review_summary": {
        // v1.0.410：自动代码审查小结卡片，默认展开
        return <ReviewSummaryCard item={item} />;
      }
      case "process_collapse": {
        // v1.0.343：展开状态提升到 ChatPanel 层（processExpanded / onToggleProcessExpand），
        // 不再在本 switch case 内调用 useState（旧写法违反 hooks 规则：按 case 分支
        // 差异调用、虚拟化卸载重挂后状态丢失，是圆点错位/重复渲染的根因之一）。
        // 子项用父项位置 index-1 作 key 基准：展开时子项与父项在虚拟化列表中互为
        // 相邻虚拟项，key 跨展开/折叠状态保持稳定。
        const processKey = getItemId(item, index);
        return (
          <div className="px-3 py-1">
            <button
              type="button"
              onClick={() => onToggleProcessExpand?.(processKey)}
              title={processExpanded ? t("chat.process.collapseTooltip") : t("chat.process.expandTooltip")}
              className="w-full flex items-center gap-2 px-2 py-1.5 rounded text-xs text-text-tertiary hover:text-text-secondary transition-colors group"
            >
              <span className={`transition-transform ${processExpanded ? "rotate-90" : ""}`}>
                <svg className="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path strokeLinecap="round" strokeLinejoin="round" strokeWidth="2" d="M9 5l7 7-7 7"/>
                </svg>
              </span>
              <span>执行过程（{item.stepCount} 步）</span>
              <span className="ml-auto text-2xs opacity-0 group-hover:opacity-100">
                {processExpanded ? "收起 (Ctrl+.)" : "展开 (Ctrl+.)"}
              </span>
            </button>
            {processExpanded ? (
              <div className="pl-4 border-l-2 border-border/40 mt-1 space-y-1">
                {item.children.map((child, ci) => (
                  <div key={getItemId(child, index - 1 + ci)} className="px-2 py-1">
                    <MessageItem
                      item={child}
                      index={-1}
                      isStreaming={false}
                      isExpanded={false}
                      onToggleExpand={() => {}}
                      onApproval={() => {}}
                      isRunning={false}
                      reasoningPreviewLen={reasoningPreviewLen}
                    />
                  </div>
                ))}
              </div>
            ) : (
              <div className="relative h-12 overflow-hidden mt-1 ml-4 border-l-2 border-border/40 pl-2">
                <div className="text-xs text-text-tertiary space-y-1">
                  {(() => {
                    // 预览取第一个 assistant 正文；折叠区常以工具卡片开头，需跳过
                    const firstAsst = item.children.find(
                      (c): c is Extract<typeof c, { type: "assistant" }> => c.type === "assistant",
                    );
                    return firstAsst ? (
                      <p>{firstAsst.content?.slice(0, 80) + "…"}</p>
                    ) : (
                      <p>…</p>
                    );
                  })()}
                  {item.children.length > 1 && <p className="text-text-tertiary/50">…{item.stepCount} 步执行记录…</p>}
                </div>
                <div className="absolute inset-x-0 bottom-0 h-8 bg-gradient-to-t from-surface to-transparent" />
              </div>
            )}
          </div>
        );
      }
      case "task_summary":
        // v1.0.324：文件变更卡片内联在消息流中（紧跟本轮任务完成总结），
        // 下一轮任务输入后随消息流自然上移。最新一轮可交互，历史轮次为只读留痕。
        return <>{summarySlot}</>;
      case "iteration_progress":
        return (
          <div className="flex flex-col items-start">
            <div className="max-w-[90%] px-3 py-1 text-xs text-text-tertiary italic">
              {item.content}
            </div>
          </div>
        );
      case "system":
        // 会话统计行（以 📊 开头）使用斜体无边框样式
        if (item.content.startsWith("📊")) {
          return (
            <div className="flex flex-col items-start">
              <div className="max-w-[90%] px-3 py-1 text-xs text-text-tertiary italic">
                {item.content}
              </div>
            </div>
          );
        }
        return (
          <div className="flex flex-col items-start">
            <div className="max-w-[90%] border rounded border-border px-3 py-2 text-xs text-text-secondary">
              <MarkdownContent content={item.content} />
            </div>
          </div>
        );
      case "error":
        return (
          <div className="flex flex-col items-start gap-1">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-error/15 text-error border border-error/30">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
            {onRetry && !isRunning && (
              <button
                onClick={onRetry}
                className="flex items-center gap-1 text-xs px-2 py-1 rounded bg-error/20 text-error hover:bg-error/30 transition-colors"
                aria-label={t("chat.retry.tooltip")}
              >
                <FiRotateCcw className="w-3 h-3" />
                {t("chat.retry")}
              </button>
            )}
          </div>
        );
      case "warning": {
        // R20-FE-003: 空响应/守门提示折叠显示 — 只显示首行摘要，详情可展开
        const lines = item.content.split("\n");
        const hasDetails = lines.length > 1;
        const summary = lines[0];
        const details = lines.slice(1).join("\n").trim();
        return (
          <div className="flex justify-start">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-xs bg-warning/15 text-warning border border-warning/30">
              <div className="flex items-start gap-1">
                <span className="whitespace-pre-wrap flex-1">{summary}</span>
                {hasDetails && (
                  <button
                    type="button"
                    className="flex-shrink-0 text-warning/70 hover:text-warning underline text-xs ml-1"
                    onClick={(e) => {
                      e.stopPropagation();
                      const el = (e.currentTarget.parentElement?.nextSibling as HTMLElement);
                      if (el) el.style.display = el.style.display === "none" ? "block" : "none";
                      e.currentTarget.textContent = e.currentTarget.textContent === "详情" ? "收起" : "详情";
                    }}
                  >
                    详情
                  </button>
                )}
              </div>
              {hasDetails && (
                <div className="mt-1 text-warning/80 text-xs whitespace-pre-wrap" style={{ display: "none" }}>
                  {details}
                </div>
              )}
            </div>
          </div>
        );
      }
      default:
        return null;
    }
  },
  (prevProps, nextProps) =>
    prevProps.item === nextProps.item &&
    prevProps.index === nextProps.index &&
    prevProps.isStreaming === nextProps.isStreaming &&
    prevProps.isExpanded === nextProps.isExpanded &&
    prevProps.isRunning === nextProps.isRunning &&
    prevProps.acceptRejectState === nextProps.acceptRejectState &&
    prevProps.askUserAnswered === nextProps.askUserAnswered &&
    // R-v1.0.384：必须比较 reasoningPreviewLen，否则用户修改「思考折叠预览
    // 字符数」后，已渲染消息项被 memo 拦截跳过重渲染，新值传不到 ReasoningBlocks，
    // 表现为"设置了没有效果"。
    prevProps.reasoningPreviewLen === nextProps.reasoningPreviewLen &&
    // v1.0.402：必须比较 processExpanded，否则点击「执行过程（N 步）」后
    // expandedProcessIds 虽已更新，但 item/index 等其余 props 未变 → memo
    // 拦截重渲染，折叠条永远展不开/收不起（手动展开/折叠失效）。
    prevProps.processExpanded === nextProps.processExpanded
);

/// 轻量级行内 Markdown 渲染：处理 **加粗**、*斜体*、`代码`，用于任务进度条步骤标签
const InlineMarkdown = memo(function InlineMarkdown({ text }: { text: string }) {
  const parts = useMemo(() => {
    const tokens: ReactNode[] = [];
    const regex = /(\*\*[^*]+\*\*|\*[^*]+\*|`[^`]+`)/g;
    let last = 0;
    let key = 0;
    let m: RegExpExecArray | null;
    while ((m = regex.exec(text)) !== null) {
      if (m.index > last) tokens.push(text.slice(last, m.index));
      const tok = m[0];
      if (tok.startsWith("**")) {
        tokens.push(
          <strong key={key++} className="font-semibold">
            {tok.slice(2, -2)}
          </strong>
        );
      } else if (tok.startsWith("`")) {
        tokens.push(
          <code key={key++} className="px-1 py-0.5 rounded bg-surface-hover text-accent text-[0.9em]">
            {tok.slice(1, -1)}
          </code>
        );
      } else {
        tokens.push(<em key={key++}>{tok.slice(1, -1)}</em>);
      }
      last = m.index + tok.length;
    }
    if (last < text.length) tokens.push(text.slice(last));
    return tokens;
  }, [text]);
  return <>{parts}</>;
});

/// 吸附在聊天窗口顶部的「任务进度」折叠条：一行显示总进度，点击展开勾选式步骤清单
const TaskProgressBar = memo(function TaskProgressBar({ agent }: { agent: AgentApi }) {
  const { taskSteps } = agent;
  const [expanded, setExpanded] = useState(false);
  const barRef = useRef<HTMLDivElement>(null);

  const steps = taskSteps?.steps ?? [];
  const done = Math.max(0, Math.min(taskSteps?.current ?? 0, steps.length));

  // 点击展开区域以外的区域时折叠
  useEffect(() => {
    if (!expanded) return;
    const onDown = (e: MouseEvent) => {
      if (barRef.current && !barRef.current.contains(e.target as Node)) {
        setExpanded(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [expanded]);

  // 尚无任务步骤计划时不显示
  if (steps.length === 0) return null;

  return (
    <div
      ref={barRef}
      className="shrink-0 border-t border-divider bg-surface z-10"
    >
      <button
        type="button"
        onClick={() => setExpanded((v) => !v)}
        aria-expanded={expanded}
        className="w-full flex items-center gap-2 px-4 py-1.5 text-xs text-text-secondary hover:text-text hover:bg-surface-active/40 transition-colors"
      >
        <span className="text-accent">
          {expanded ? (
            <FiChevronDown className="w-3.5 h-3.5" />
          ) : (
            <FiChevronRight className="w-3.5 h-3.5" />
          )}
        </span>
        <span className="font-medium">任务进度</span>
        <span className="ml-auto inline-flex items-center gap-1 text-text-tertiary tabular-nums">
          {done}/{steps.length} 步已完成
        </span>
      </button>
      {expanded && (
        <div className="max-h-[450px] overflow-y-auto border-t border-border/60 py-1 px-2">
          {steps.map((label, i) => {
            const isDone = i < done;
            return (
              <div
                key={`${i}-${label}`}
                className="flex items-start gap-2 px-2 py-1 text-xs leading-6"
              >
                <span
                  className={`inline-flex items-center justify-center w-3.5 h-3.5 shrink-0 mt-1 rounded border ${
                    isDone
                      ? "bg-accent border-accent text-white"
                      : "border-text-tertiary/60 text-transparent"
                  }`}
                >
                  <FiCheck className="w-3 h-3" strokeWidth={3} />
                </span>
                <span
                  className={`truncate ${
                    isDone ? "text-text-tertiary line-through" : "text-text"
                  }`}
                >
                  <InlineMarkdown text={label} />
                </span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
});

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
  const [input, setInput] = useState("");
  // R4.3g: 输入草稿，切换会话时保存/恢复未发送的输入，避免误清空
  // R16-DEEP-032: 持久化到 localStorage，切换面板（组件卸载）时也不丢失
  const INPUT_DRAFTS_KEY = "sinocode:input-drafts";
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
  useEffect(() => {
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
  const [refKind, setRefKind] = useState<"type" | "file" | "symbol" | "skill" | null>(null);
  const projectFilesRef = useRef<RefCandidate[] | null>(null);
  const [selectedModel, setSelectedModel] = useState("");
  const [availableModels, setAvailableModels] = useState<string[]>([]);
  // 提供商到模型列表的映射（用于分组显示）
  const [providerModelsMap, setProviderModelsMap] = useState<Map<string, string[]>>(new Map());
  // 底部模型选择下拉框
  const [modelDropdownOpen, setModelDropdownOpen] = useState(false);
  // P1-1：动态模型目录刷新中标志（禁用刷新按钮、显示 spinner）
  const [isRefreshingModels, setIsRefreshingModels] = useState(false);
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
  // 文件编辑工具调用的 Accept/Reject 状态（按 call_id 索引）
  const [toolCallDecisions, setToolCallDecisions] = useState<Map<string, "accepted" | "rejected">>(new Map());
  // 历史会话事件回放状态
  const [replay, setReplay] = useState<ReplayState | null>(null);
  // Virtuoso 重挂载纪元：回放开始时 displayItems 被清空、稳定 _id 重新编号，
  // 必须整体重挂载 Virtuoso，避免旧的条目测量缓存导致渲染窗口错乱
  const [virtuosoEpoch, setVirtuosoEpoch] = useState(0);
  // 每个会话存储的原始事件流（用于回放）
  const sessionEventsRef = useRef<Map<string, AgentStreamEvent[]>>(new Map());
  // 回放定时器引用
  const replayTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 对话历史下拉（第二行）：加载的会话历史列表与打开状态
  const [historyOpen, setHistoryOpen] = useState(false);
  const [historySessions, setHistorySessions] = useState<SessionMetadata[]>([]);
  const [historyLoading, setHistoryLoading] = useState(false);
  const historyRef = useRef<HTMLDivElement>(null);
  const [pastedImages, setPastedImages] = useState<PastedImage[]>([]);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  // 隐藏的"选择图片上传"文件输入：点击工具栏图片图标时触发，实现从本地选择图片
  const imageInputRef = useRef<HTMLInputElement>(null);
  const runningSessionIdRef = useRef<string | null>(null);
  const processedEventCountRef = useRef(0);
  const toolCallIndexRef = useRef<Map<string, number>>(new Map());
  // 已回答的 ask_user 提问（按 call_id 索引），用于禁用选项按钮避免重复回答
  const [answeredAskUserIds, setAnsweredAskUserIds] = useState<Set<string>>(new Set());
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
      const cur = (el as HTMLElement).scrollTop;
      if (cur !== lastScrollTopRef.current) {
        lastScrollTopRef.current = cur;
        // 程序贴底跟随产生的 scroll 事件在免疫窗口内不刷新惯性时间戳，
        // 切断 followOutput 的自我抑制环路（见 programmaticFollowUntilRef）。
        if (Date.now() >= programmaticFollowUntilRef.current) {
          lastScrollMoveAtRef.current = Date.now();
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
  // 已通过「插话」交付给软中断队列的指令文本（归一化），用于在 process-queued-message
  // 兜底重发时去重，避免重复发送（极少见的「插话恰在任务收尾才到达、运行期未被消费」场景）。
  const deliveredInterjectTextsRef = useRef<Set<string>>(new Set());
  // Agent 是否正在运行（镜像，供异步 flush 轮询使用）
  const agentRunningRef = useRef(false);
  useEffect(() => {
    agentRunningRef.current = agent.isRunning;
  }, [agent.isRunning]);
  // 自动发送队列的串行锁，防止 isRunning 多次翻转触发重入
  const flushLockRef = useRef(false);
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
            // 去重：若该指令已通过「插话」交付给软中断队列（运行期已被消费或正在消费），
            // 则此处 E4 兜底重发属于重复，跳过，避免同一条指令被发送两次。
            if (deliveredInterjectTextsRef.current.has(msg.trim())) {
              return;
            }
            const images = e.payload?.images ?? null;
            const model = e.payload?.model ?? undefined;
            agent.sendMessage(msg, model, images ?? []).catch(async (err) => {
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
        agent.clearEvents();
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

        agent.sendMessage(next.text, selectedModel, imagesToSend).catch((err) => {
          console.error("队列消息发送失败:", err);
          toast("error", `队列消息发送失败: ${err}`);
        });
      }
    }
  }, [agent.isRunning, agent, activeSessionId, selectedModel]);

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
          const reasoningAlreadyFlushed = saReasoning.length > 0 && lastReasoning.includes(saReasoning);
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

  // 右侧圆点导航：为每一轮用户消息记录其在 renderItems 中的索引、内容与前 15 字预览。
  // 悬停显示预览，点击可精准跳转到对应的聊天位置。
  const userMessagePositions = useMemo(() => {
    const positions: { index: number; content: string; preview: string }[] = [];
    renderItems.forEach((item, idx) => {
      if (item.type === "user") {
        const content = item.content;
        positions.push({
          index: idx,
          content,
          preview: content.replace(/\s+/g, " ").trim().slice(0, 15),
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
  // 返回 [{ provider: string, models: string[] }] 数组
  const groupedModels = useMemo(() => {
    const groups: { provider: string; models: string[] }[] = [];
    for (const [provider, models] of providerModelsMap) {
      // 过滤掉已不存在的模型（availableModels 是全集的真子集理论上不会出现此情况，但容错处理）
      const validModels = models.filter(m => availableModels.includes(m));
      if (validModels.length > 0) {
        groups.push({ provider, models: validModels });
      }
    }
    // 如果没有分组信息（providerModelsMap 为空），回退为单一"全部模型"组
    if (groups.length === 0 && availableModels.length > 0) {
      groups.push({ provider: "全部模型", models: availableModels });
    }
    return groups;
  }, [providerModelsMap, availableModels]);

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
        invoke<{ default_model?: string }>("get_config"),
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

      // 仅当默认模型存在于可用列表中时才选中，否则清空
      let initialModel = "";
      if (cfg.default_model === AUTO_MODEL_SELECT) {
        // 用户选择了"让AI自行选择"，保留该值
        initialModel = AUTO_MODEL_SELECT;
      } else if (cfg.default_model && models.includes(cfg.default_model)) {
        initialModel = cfg.default_model;
      } else if (models.length > 0) {
        // 默认选择第一个可用模型
        initialModel = models[0];
      }
      setSelectedModel(initialModel);
      onModelChange?.(initialModel);
    };
    loadModels();

    // 监听配置变更事件，重新加载模型列表（Settings保存后触发）
    const handler = () => loadModels();
    window.addEventListener("config-changed", handler);
    return () => window.removeEventListener("config-changed", handler);
  }, []);

  // P1-1：强制刷新动态模型目录（调用各 provider 的 /models 端点）
  const handleRefreshModels = useCallback(async () => {
    if (isRefreshingModels) return;
    setIsRefreshingModels(true);
    try {
      const entries = await invoke<ModelCatalogEntry[]>("refresh_model_catalog", {
        provider: null,
        force: true,
      });
      // 合并为不可变更新（纯函数，单测覆盖覆盖/保留/去重/过滤语义）
      const merged = mergeRefreshedCatalog(
        availableModels,
        providerModelsMap,
        entries,
      );
      setAvailableModels(merged.availableModels);
      setProviderModelsMap(merged.providerModelsMap);
      toast(
        "success",
        t("chat.model.refreshed", { count: merged.availableModels.length }),
        3000,
      );
    } catch (e) {
      console.error("刷新模型目录失败:", e);
      toast("error", t("chat.model.refresh_failed", { err: String(e) }), 4000);
    } finally {
      setIsRefreshingModels(false);
    }
  }, [
    isRefreshingModels,
    availableModels,
    providerModelsMap,
    t,
  ]);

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
          agent.clearEvents();
          processedEventCountRef.current = 0;
          runningSessionIdRef.current = null;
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
  }, [agent, t]);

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

  // 从事件流恢复任务进度（TaskProgressBar 数据源）：
  // 取最后一个 task_steps 事件，恢复步骤清单与完成数
  const restoreTaskStepsFromEvents = useCallback(
    (events: AgentStreamEvent[]) => {
      const lastTaskSteps = [...events].reverse().find((e) => e.type === "task_steps");
      if (lastTaskSteps && Array.isArray(lastTaskSteps.steps)) {
        agent.setTaskSteps({
          steps: lastTaskSteps.steps,
          current: lastTaskSteps.current ?? 0,
        });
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
      // 恢复会话的 tokenCount 和 contextUsage
      // 后端 get_session 返回 tokenCount 字段，用于恢复该会话的 Tokens 和 Ctx 使用率
      if (session.tokenCount !== undefined) {
        agent.setTokenCount(session.tokenCount);
        // 同时恢复 contextUsage（Ctx 使用率）
        const capacity = agent.contextCapacity ?? 300000;
        if (capacity > 0) {
          agent.setContextUsage(Math.min(1, session.tokenCount / capacity));
        }
      }
      // 从历史事件恢复任务步骤（TaskProgressBar 数据源）：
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

          // v1.0.159: 使用后端返回的 tokenCount 更新前端状态
          // 确保切换会话时 Tokens 和 Ctx 正确恢复
          if (resumeResult?.tokenCount !== undefined && resumeResult.tokenCount > 0) {
            agent.setTokenCount(resumeResult.tokenCount);
            const capacity = agent.contextCapacity ?? 300000;
            if (capacity > 0) {
              agent.setContextUsage(Math.min(1, resumeResult.tokenCount / capacity));
            }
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
    let active = true;
    let un: UnlistenFn | null = null;
    (async () => {
      try {
        un = await listen("reload-active-session", async () => {
          if (!active || !isMountedRef.current || agent.isRunning) return;
          try {
            const detail = await invoke<SessionDetail>("get_session", { id: activeSessionId });
            if (!active || !isMountedRef.current) return;
            latestLoadSessionIdRef.current = activeSessionId;
            await applyLoadedSession(detail);
          } catch (e) {
            console.error("重载当前会话失败:", e);
          }
        });
      } catch {
        // 监听失败静默（非关键路径）
      }
    })();
    return () => {
      active = false;
      un?.();
    };
  }, [activeSessionId, applyLoadedSession, agent.isRunning]);

  // 启动时恢复上次关闭时打开的会话标签页（从 localStorage 读取持久化 ID）
  // 仅恢复非当前会话的标签页，当前会话由 loadedSession 的 useEffect 处理
  useEffect(() => {
    let cancelled = false;
    const doRestore = async () => {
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

  // 从历史下拉中选择会话：拉取详情并加载到当前聊天窗口
  const handleLoadFromHistory = useCallback(
    async (meta: SessionMetadata) => {
      setHistoryOpen(false);
      try {
        const detail = await invoke<SessionDetail>("get_session", { id: meta.id });
        if (!isMountedRef.current) return;
        latestLoadSessionIdRef.current = meta.id;
        await applyLoadedSession(detail);
      } catch (e) {
        console.error("加载会话详情失败:", e);
        if (isMountedRef.current) toast("error", `${t("chat.session.resume_failed")}: ${e}`);
      }
    },
    [applyLoadedSession, t]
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

  // R4.3g: 切换会话时保存旧会话输入草稿，恢复新会话草稿
  // R16-DEEP-032: 持久化到 localStorage，组件卸载（切换到仪表盘等）也不丢失
  // 组件挂载时从 localStorage 恢复草稿 Map
  useEffect(() => {
    try {
      const saved = localStorage.getItem(INPUT_DRAFTS_KEY);
      if (saved) {
        const parsed = JSON.parse(saved) as Record<string, string>;
        inputDraftsRef.current = new Map(Object.entries(parsed));
        // 恢复当前会话的草稿
        const draft = inputDraftsRef.current.get(activeSessionId) ?? "";
        if (draft) setInput(draft);
      }
    } catch (e) {
      console.warn("恢复输入草稿失败:", e);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // input 变化时实时保存到 inputDraftsRef（不再等会话切换才保存）
  useEffect(() => {
    inputDraftsRef.current.set(activeSessionId, input);
  }, [input, activeSessionId]);

  // 会话切换时从 inputDraftsRef 恢复草稿
  useEffect(() => {
    const prevId = prevActiveSessionIdRef.current;
    const currId = activeSessionId;
    if (prevId !== currId) {
      const draft = inputDraftsRef.current.get(currId) ?? "";
      setInput(draft);
      prevActiveSessionIdRef.current = currId;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeSessionId]);

  // 组件卸载时持久化草稿到 localStorage（切换到仪表盘等场景）
  useEffect(() => {
    return () => {
      try {
        const obj = Object.fromEntries(inputDraftsRef.current);
        localStorage.setItem(INPUT_DRAFTS_KEY, JSON.stringify(obj));
      } catch (e) {
        console.warn("保存输入草稿失败:", e);
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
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

    // 缓存实时事件到 sessionEventsRef：切换标签/回放时恢复任务进度（TaskProgressBar 数据源）。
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
    deliveredInterjectTextsRef.current.clear();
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
    // 清空前端待发送队列
    if (pendingMessagesRef.current.length > 0) {
      pendingMessagesRef.current = [];
      setPendingMessages([]);
      toast("info", "已清空待发送消息队列");
    }
    // 会话切换时清空补充消息(steering)队列，避免串到其他会话
    if (steerItemsRef.current.length > 0) clearSteerItems();
    agent.stopInference();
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

  // 发送消息
  const handleSend = async () => {
    const trimmed = input.trim();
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
        // 运行中：加一条"压缩中"状态项，成功后由后端的 compaction 事件渲染摘要卡片
        updateSteerItems([
          ...steerItemsRef.current,
          {
            id: `compact-${Date.now()}`,
            text: t("chat.compact.requested") || "压缩中...",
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
      setInput("");
      setPastedImages([]);
      if (textareaRef.current) textareaRef.current.style.height = "auto";
      return;
    }

    // 空闲态发送：先清空上一轮残留的"已发送/失败"队列项（上一任务的插话记录），
    // 避免与新任务混在一起。
    clearSteerItems();

    // 捕获目标会话 ID，防止异步窗口内切换会话导致状态写入错误会话
    const targetSessionId = activeSessionId;
    const imagesToSend = pastedImages.map(({ media_type, data }) => ({ media_type, data }));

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
      await agent.sendMessage(trimmed, selectedModel, imagesToSend);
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
      const targetSessionId = activeSessionId;
      // 乐观渲染用户气泡
      setSessions((prev) =>
        prev.map((s) =>
          s.id === targetSessionId
            ? {
                ...s,
                displayItems: stampStableIds([
                  ...s.displayItems,
                  { type: "user" as const, content: item.text },
                ]),
              }
            : s
        )
      );
      // 从队列移除（已交付）
      updateSteerItems(steerItemsRef.current.filter((s) => s.id !== item.id));
      deliveredInterjectTextsRef.current.add(item.text.trim());
      try {
        await invoke("queue_user_steer", {
          sessionId: targetSessionId,
          content: item.text,
        });
      } catch (err) {
        console.error("插话失败:", err);
        toast("error", `插话发送失败：${String(err)}`);
        // 失败则退回队列，标为失败
        updateSteerItems([
          ...steerItemsRef.current,
          { ...item, status: "failed" as const },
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
      const waitIdle = () =>
        new Promise<void>((resolve) => {
          if (!agentRunningRef.current) return resolve();
          const iv = window.setInterval(() => {
            if (!agentRunningRef.current) {
              window.clearInterval(iv);
              resolve();
            }
          }, 250);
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
      flushLockRef.current = false;
    }
  }, [agent, selectedModel]);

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
    const cursorPos = textareaRef.current?.selectionStart ?? input.length;    const detection = detectAtReference(input, cursorPos);
    if (!detection) return;
    const before = input.slice(0, detection.atPos);
    const after = input.slice(cursorPos);
    const next = before + candidate.insertText + after;
    const pos = before.length + candidate.insertText.length;
    setInput(next);
    // 光标移到插入文本之后，并立即重检：
    // 选中一级类型（如「技能」）插入的是 `@skill:` 前缀，需立刻展开二级候选，
    // 形成「一级菜单 → 技能名列表」的连续二级菜单体验（程序化 setInput 不触发 onChange）。
    requestAnimationFrame(() => {
      if (textareaRef.current) {
        textareaRef.current.selectionStart = pos;
        textareaRef.current.selectionEnd = pos;
        textareaRef.current.focus();
      }
      openReferenceCandidates(next, pos);
    });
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
          setInput(`/${selected.name} `);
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

    // 发送快捷键：Enter 发送（与主流 AI Coding 工具一致）；Shift+Enter 换行。
    // 若 Shift 按下则不接管，textarea 走默认行为（插入换行）。
    // @引用 / 斜杠补全弹窗打开时，Enter 已在上面分支用于选中补全并 return，
    // 落到这里说明不在补全导航态，可安全发送。
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      handleSend();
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

    // 斜杠命令补全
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
  const handleNewSession = async () => {
    if (agent.isRunning) {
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
    agent.clearEvents();
    processedEventCountRef.current = 0;
    runningSessionIdRef.current = null;
    toolCallIndexRef.current = new Map();
    setToolCallDecisions(new Map());
  };

  // 关闭会话
  const handleCloseSession = (sessionId: string) => {
    if (sessions.length <= 1) return;
    if (runningSessionIdRef.current === sessionId) {
      toast("error", t("chat.session.close_running"));
      return;
    }
    // 清理该会话关联的 ref 数据，避免内存泄漏
    sessionEventsRef.current.delete(sessionId);
    inputDraftsRef.current.delete(sessionId);
    const remaining = sessions.filter((s) => s.id !== sessionId);
    setSessions(remaining);
    if (activeSessionId === sessionId && remaining.length > 0) {
      setActiveSessionId(remaining[0].id);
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
    pathPattern?: string
  ) => {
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
      await agent.submitUserInput(text);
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
        if (item.type === "tool_call" && FILE_EDITING_TOOLS.has(item.tool_name)) {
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
            [nextEvent]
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

  return (
    <div className="flex flex-col h-full">
      {/* 回放进度条：仅当回放激活且作用于当前会话时显示 */}
      {replay && replay.sessionId === activeSessionId && (
        <div className="flex items-center gap-3 px-3 py-1.5 border-b border-border bg-surface-active/50 text-xs">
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
      <div className="flex items-center overflow-x-auto">
        {sessions.map((session, tabIdx) => (
          <div
            key={session.id}
            className={`relative flex items-center gap-1.5 px-2.5 py-2 cursor-pointer ${
              session.id === activeSessionId
                ? "bg-surface text-text border-b-2 border-b-accent"
                : "text-text-secondary hover:bg-surface-hover"
            }`}
            aria-selected={session.id === activeSessionId}
            title={session.title}
            aria-label={session.title}
            onContextMenu={(e) => handleTabContextMenu(e, session)}
            {...accessibleClick(() => {
              setActiveSessionId(session.id);
              if (!agent.isRunning) {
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
          onClick={handleNewSession}
          className="px-3 py-2 text-text-tertiary hover:text-text rounded transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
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
              className="flex items-center gap-1 text-xs px-2 py-1 ml-auto rounded bg-surface-hover text-text-secondary hover:bg-surface-active hover:text-text transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
              title={t("chat.replay.tooltip")}
              aria-label={t("chat.replay.tooltip")}
            >
              <FiPlay className="w-3 h-3" />
              {t("chat.replay")}
            </button>
          )}
      </div>

      {/* 会话标签右键菜单（导出会话 + 停止生成） */}
      {tabContextMenu && (
        <>
          {/* 点击遮罩关闭菜单 */}
          <div
            className="fixed inset-0 z-[40]"
            onClick={() => setTabContextMenu(null)}
            onContextMenu={(e) => {
              e.preventDefault();
              setTabContextMenu(null);
            }}
          />
          <div
            className="fixed z-[41] min-w-[190px] rounded-md border border-border bg-surface shadow-lg py-1"
            style={{ left: tabContextMenu.x, top: tabContextMenu.y }}
          >
            <div className="px-3 py-1.5 text-xs text-text-tertiary border-b border-border">
              {t("chat.export.title").replace("{title}", tabContextMenu.session.title || "D")}
            </div>
            {/* 停止生成选项 - 只要 agent 正在运行就显示（不限定 activeSessionId）*/}
            {agent.isRunning && (
              <button
                onClick={(e) => {
                  e.stopPropagation();
                  handleStopInference();
                  setTabContextMenu(null);
                }}
                className="flex items-center gap-2 w-full text-left px-3 py-1.5 text-sm text-accent hover:bg-surface-hover transition-colors"
              >
                <FiSquare className="w-4 h-4" />
                {t("chat.tab_menu.stop")}
              </button>
            )}
            <button
              onClick={(e) => {
                e.stopPropagation();
                handleExportTab(tabContextMenu.session, "html");
              }}
              className="flex items-center gap-2 w-full text-left px-3 py-1.5 text-sm text-text hover:bg-surface-hover transition-colors"
            >
              <FiDownload className="w-4 h-4 text-accent" />
              {t("chat.export.html")}
            </button>
            <button
              onClick={(e) => {
                e.stopPropagation();
                handleExportTab(tabContextMenu.session, "markdown");
              }}
              className="flex items-center gap-2 w-full text-left px-3 py-1.5 text-sm text-text hover:bg-surface-hover transition-colors"
            >
              <FiDownload className="w-4 h-4 text-accent" />
              {t("chat.export.markdown")}
            </button>
          </div>
        </>
      )}

      {/* 第二行：当前对话名 + 右侧历史下拉箭头 */}
      <div className="flex items-center justify-between gap-2 pl-4 pr-2 py-1.5 border-b border-border bg-surface-active/30">
        <div className="flex items-center gap-2 min-w-0">
          <FiMessageSquare className="w-3.5 h-3.5 text-text-tertiary flex-shrink-0" />
          <span className="text-xs font-medium text-text truncate">{activeSession.title}</span>
        </div>
        <div className="relative flex-shrink-0" ref={historyRef}>
          <button
            type="button"
            onClick={() => {
              if (!historyOpen) loadHistory();
              setHistoryOpen((v) => !v);
            }}
            className="flex items-center gap-0.5 px-1.5 py-1 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent"
            aria-label={t("chat.history")}
            aria-expanded={historyOpen}
            title={t("chat.history")}
          >
            <FiClock className="w-3.5 h-3.5" />
            <FiChevronDown className={`w-3 h-3 transition-transform ${historyOpen ? "rotate-180" : ""}`} />
          </button>
          {historyOpen && (
            <div className="absolute right-0 top-full mt-1 z-50 w-72 max-h-80 overflow-y-auto rounded-lg border border-border bg-surface shadow-lg">
              <div className="px-3 py-1.5 text-xs font-medium text-text-secondary border-b border-border">
                {t("chat.history")}
              </div>
              {historyLoading ? (
                <div className="px-3 py-3 text-xs text-text-tertiary text-center">{t("chat.loading")}</div>
              ) : historySessions.length === 0 ? (
                <div className="px-3 py-3 text-xs text-text-tertiary text-center">{t("chat.history.empty")}</div>
              ) : (
                historySessions.map((meta) => (
                  <button
                    key={meta.id}
                    type="button"
                    onClick={() => handleLoadFromHistory(meta)}
                    className={`flex flex-col gap-0.5 w-full px-3 py-2 text-left hover:bg-surface-hover transition-colors ${
                      meta.id === activeSessionId ? "bg-surface-active" : ""
                    }`}
                  >
                    <span className="text-xs text-text truncate">{meta.title || t("chat.new_session")}</span>
                    <span className="text-2xs text-text-tertiary">
                      {meta.messageCount} {t("chat.history.messages")} · {formatHistoryTime(meta.updatedAt)}
                    </span>
                  </button>
                ))
              )}
            </div>
          )}
        </div>
      </div>

      {/* 消息列表（Virtuoso 虚拟化，支持长对话性能） */}
      <div className="relative flex-1">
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
          <div className="flex items-center justify-center h-full text-text-tertiary text-sm">
            <div className="text-center">
              <FiMessageSquare className="w-8 h-8 mx-auto mb-2 text-text-tertiary" />
              <p>{t("chat.placeholder")}</p>
              <p className="text-xs mt-1 text-text-tertiary">{t("chat.send.hint")}</p>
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
              // 仅当离底发生在用户真实滚动输入后 300ms 内，或滚动条拖拽按下中，
              // 才认定为"用户主动查看历史"并暂停跟随；程序跟随/高度增长造成的
              // 瞬时离底忽略，避免流式输出中途跟随被误杀。
              const recentUserInput =
                Date.now() - lastUserInteractAtRef.current < 300 ||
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
                    onApproval={handleApproval}
                    isRunning={agent.isRunning}
                    onRetry={typedItem.type === "error" ? () => handleRetry(index) : undefined}
                    onAccept={
                      typedItem.type === "tool_call" && FILE_EDITING_TOOLS.has(typedItem.tool_name)
                        ? () => handleAcceptToolCall(callId)
                        : undefined
                    }
                    onReject={
                      typedItem.type === "tool_call" && FILE_EDITING_TOOLS.has(typedItem.tool_name)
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
                    reasoningPreviewLen={effectiveReasoningPreviewLen}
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
                      <span className="text-sm font-medium text-warning">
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
                // 明确提示"正在自动审查：{dimension}"，避免用户误以为任务卡死
                // 在"思考中"（每维度一次 LLM 调用，期间不流出任何 token）。
                const review = agent.activeReview;
                const statusText = review
                  ? t("chat.review.running", {
                      dimension: review.dimension || "…",
                      index: review.index,
                    })
                  : t("chat.thinking");
                return (
                  <div className="px-3 py-2 flex items-start" role="status" aria-live="polite" aria-label={statusText}>
                    <div className={`rounded-lg px-3 py-2 text-sm flex items-center gap-2 ${review ? "bg-accent/10 text-accent" : "bg-surface-hover text-text-secondary"}`}>
                      <span className={`w-4 h-4 border-2 rounded-full animate-spin ${review ? "border-accent/30 border-t-accent" : "border-text-tertiary/30 border-t-text-secondary"}`} />
                      <span>{statusText}</span>
                    </div>
                  </div>
                );
              },
            }}
          />
        )}
        {/* 右侧纵向圆点导航：每一点对应一轮用户消息，悬停显示前 15 字预览，点击精准跳转 */}
        {userMessagePositions.length > 0 && (
          <div
            className="absolute right-1.5 top-1/2 -translate-y-1/2 z-10 flex flex-col items-center gap-1.5 select-none"
            aria-label={t("chat.nav.dots")}
          >
            {userMessagePositions.map((pos, i) => (
              <button
                key={i}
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
                className="group relative w-4 h-4 flex items-center justify-center focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent rounded"
                aria-label={pos.preview}
                title={pos.preview}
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
                {/* 悬停提示：前 15 字 */}
                <span className="pointer-events-none absolute right-full mr-2 whitespace-nowrap rounded bg-surface border border-border px-2 py-1 text-xs text-text shadow opacity-0 group-hover:opacity-100 transition-opacity max-w-[240px] truncate">
                  {pos.preview}
                </span>
              </button>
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
      <TaskProgressBar agent={agent} />
      {/* v1.0.324：文件变动卡片已移入消息流（每轮任务完成总结之后内联渲染），不再固定底部 */}
      <div className="flex flex-col p-2 min-h-0 overflow-visible">{/* QueuedMessages: 指令排队面板 —— Agent 运行中发送的消息在此排队，默认任务结束后按序自动发送；支持拖拽排序 / 插话(立即注入) / 撤回(退回编辑)；注意：不能 overflow-hidden，否则模型选择下拉（absolute bottom-full 向上弹出）会被裁掉 */}
        {steerItems.length > 0 && (
          <div className="mb-2 max-h-40 overflow-auto rounded border border-border/60 bg-surface/40">
            <div className="flex items-center gap-2 px-3 py-1.5 text-2xs text-text-secondary border-b border-border/40">
              <FiZap className="w-3 h-3 text-accent" />
              <span>指令排队（任务执行中发送，将按序自动发送；可拖拽排序、插话或撤回）</span>
              <span className="ml-auto text-text-tertiary">
                {steerItems.filter((s) => s.status === "pending").length} 排队中
              </span>
            </div>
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
                          disabled={!agent.isRunning}
                          className="px-1.5 py-0.5 rounded text-2xs text-accent hover:bg-accent/15 transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                          title="插话：立即发送给正在执行的任务"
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
            <div className="absolute bottom-full left-0 right-0 mb-1 max-h-48 overflow-auto bg-surface border border-border rounded shadow-lg z-50">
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
                      s.category === "prompt"
                        ? i === slashIndex ? "bg-white/20" : "bg-info/20 text-info"
                        : s.category === "workflow"
                        ? i === slashIndex ? "bg-white/20" : "bg-success/20 text-success"
                        : s.category === "mode"
                        ? i === slashIndex ? "bg-white/20" : "bg-warning/20 text-warning"
                        : i === slashIndex ? "bg-white/20" : "bg-surface-hover text-text-secondary"
                    }`}
                  >
                    {s.category === "prompt"
                      ? t("slash.category.prompt")
                      : s.category === "workflow"
                      ? t("slash.category.workflow")
                      : s.category === "mode"
                      ? t("slash.category.mode")
                      : t("slash.category.utility")}
                  </span>
                  <span className="text-text-tertiary truncate">{s.desc}</span>
                </div>
              ))}
            </div>
          )}
          {refOpen && refCandidates.length > 0 && (
            <div
              className={`absolute bottom-full left-0 right-0 mb-1 overflow-auto bg-surface border border-border rounded shadow-lg z-50 ${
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
          <div className="flex flex-col flex-1 min-h-0 rounded-lg border border-border bg-surface transition-colors focus-within:ring-1 focus-within:ring-accent/50">
            <textarea
              ref={textareaRef}
              value={input}
              onChange={handleInputChange}
              onKeyDown={handleKeyDown}
              onPaste={handlePaste}
              placeholder={t("chat.input.placeholder")}
              rows={1}
              className="w-full flex-1 min-h-0 resize-none overflow-y-auto bg-transparent px-3 pt-2.5 pb-1 leading-relaxed text-sm text-text outline-none placeholder:text-text-tertiary"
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
                      const detection = detectAtReference(newValue + after, newPos);
                      if (detection?.mode === "type") {
                        setRefCandidates(getTypeCandidates(detection.query).map((t) => ({
                          label: t.label,
                          detail: t.detail,
                          insertText: `@${t.prefix}:`,
                        })));
                        setRefIndex(0);
                        setRefOpen(true);
                      }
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
              {/* 手动上下文压缩：等价于在输入框输入 /compact，运行中入队软中断，空闲态直接压缩 */}
              <button
                type="button"
                onClick={() => {
                  setInput("/compact ");
                  setRefOpen(false);
                  if (textareaRef.current) {
                    textareaRef.current.focus();
                    const len = "/compact ".length;
                    textareaRef.current.selectionStart = len;
                    textareaRef.current.selectionEnd = len;
                  }
                }}
                className="p-1.5 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
                title="手动压缩上下文 (/compact)"
                aria-label="手动压缩上下文"
              >
                <FiMinimize2 className="w-4 h-4" />
              </button>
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
                    {availableModels.length === 0 ? "无可用模型" : (selectedModel === AUTO_MODEL_SELECT ? AUTO_MODEL_SELECT_LABEL : selectedModel)}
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
                    {/* 向上弹出的模型列表 */}
                     <div className="absolute bottom-full left-0 mb-1 z-[200] min-w-[200px] max-h-[260px] overflow-y-auto rounded-lg border border-border bg-surface shadow-lg">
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
                        className={`flex items-center gap-2 w-full px-3 py-1.5 text-left text-xs hover:bg-surface-hover transition-colors border-b border-border ${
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
                          {/* 分组内的模型选项 */}
                          {group.models.map((model) => (
                            <button
                              key={model}
                              type="button"
                              onClick={() => {
                                setSelectedModel(model);
                                setModelDropdownOpen(false);
                                onModelChange?.(model);
                                // 选中的模型持久化为默认大模型，下次打开仍保持该默认
                                invoke("set_config", { key: "default_model", value: model }).catch((e) => {
                                  console.error("持久化默认模型失败:", e);
                                  toast("error", `设置默认模型失败：${String(e)}`, 4000);
                                });
                              }}
                              className={`flex items-center gap-2 w-full px-3 py-1.5 text-left text-xs hover:bg-surface-hover transition-colors ${
                                model === selectedModel
                                  ? "text-accent font-medium bg-accent/5"
                                  : "text-text-secondary"
                              }`}
                            >
                              {model === selectedModel && <FiCheck className="w-3 h-3 flex-shrink-0" />}
                              <span className="truncate">{model}</span>
                            </button>
                          ))}
                        </div>
                      ))}
                    </div>
                  </>
                )}
              </div>
              {/* P1-1：动态模型目录刷新（强制调用各 provider 的 /models 端点） */}
              <button
                type="button"
                onClick={handleRefreshModels}
                disabled={availableModels.length === 0 || isRefreshingModels}
                className="p-1 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
                title={t("chat.model.refresh")}
                aria-label={t("chat.model.refresh")}
              >
                {isRefreshingModels ? (
                  <FiLoader className="w-3.5 h-3.5 animate-spin" />
                ) : (
                  <FiRefreshCw className="w-3.5 h-3.5" />
                )}
              </button>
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
                onClick={replay ? stopReplay : handleSend}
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


