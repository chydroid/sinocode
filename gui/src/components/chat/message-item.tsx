// =============================================================================
// SinoCode GUI - ChatPanel 子模块：消息项渲染
// =============================================================================

import { useState, useEffect, memo } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  FiChevronDown,
  FiChevronRight,
  FiRotateCcw,
  FiCheck,
  FiCpu,
  FiLink,
  FiCopy,
  FiThumbsUp,
  FiThumbsDown,
} from "react-icons/fi";
import { useI18n } from "../../i18n";
import { toast } from "../Toast";
import { accessibleClick } from "../../utils/a11y";
import { isFileEditingTool, showsDiffHint } from "../../utils/toolRegistry";
import {
  type ChatDisplayItem,
  type ToolCallDisplayItem,
  COMPACTION_PROGRESS_PREFIX,
  getItemId,
  cleanToolErrorReason,
  fallbackToolErrorText,
  toolIntentText,
} from "../../utils/chatTransformers";
import {
  isTaskSummaryContent,
  isInterruptSummaryContent,
  splitSummaryContent,
  stripSummaryMarkers,
  stripLeadingDoneHeading,
  stripTaskStepMarkers,
  stripEmptyLinkRefs,
} from "../../utils/summary";
import { MarkdownRenderer } from "../MarkdownRenderer";
import { MarkdownContent, ReasoningBlocks } from "./markdown";
import { AskUserCard } from "./ask-user";
import { PermissionApprovalCard } from "./permission";
import { CompactionSummaryCard, ReviewSummaryCard } from "./cards";
import { ToolDetailSlotView } from "./tool-details";
import { formatMessageTime } from "./time";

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
  onApproval: (approved: boolean, approveAll?: boolean, pathPattern?: string, permissionId?: string) => void;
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
  /// 权限审批卡片：用户是否已就这张卡提交过审批决定（用于禁用按钮，避免重复提交）
  permissionResolved?: boolean;
  /// 思考过程折叠预览字符数
  reasoningPreviewLen?: number;
  /// 全局隐藏思考内容（Ctrl+T / `/thoughts` 折叠态；只影响展示）
  hideThinking?: boolean;
  /// 全局隐藏时被鼠标单独展开的思考所属消息 index 集合
  expandedReasoningIds?: ReadonlySet<number>;
  /// 点击某条思考的折叠占位行/标题行：切换该条单独展开状态
  onToggleReasoningExpand?: (index: number) => void;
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
  /// process_collapse 子项中工具卡片的展开状态集合（ChatPanel 的 expandedTools）。
  /// 仅 process_collapse 容器传入；其余项为 undefined，避免任意工具展开/折叠
  /// 触发全部消息项重渲染。
  expandedToolIds?: ReadonlySet<string>;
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
  turnInterrupted = false,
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
  /**
   * 本轮 run 以异常方式终止（error/手动终止/超时/断流）时由收官逻辑标记（chatTransformers）。
   * 为 true 时总结卡片标题显示「⚠ 任务已中断」而非「✅ 任务完成」——如实反映任务状态。
   */
  turnInterrupted?: boolean;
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
  // 仅「真正收尾」的普通总结（isTurnFinal）、「中断总结」（interrupt-start 属终极停点）
  // 或「异常终止轮的收尾」（turnInterrupted）渲染为总结卡片；
  // 中间模型自带的 <summary-start> 进度总结不会误渲染成「任务完成」。
  const isInterruptContent = isInterruptSummaryContent(content);
  const isSummary = hasSummaryTag && (isTurnFinal || isInterruptContent || turnInterrupted);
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
            {/* 正常完成总结显示「任务完成」标题；中断总结不显示标题，
                只渲染 body 一行「用户已主动终止」，避免多余输出；
                异常终止轮（turnInterrupted）如实显示「任务已中断」，不得沿用完成文案 */}
            {!isInterrupt && (
              <div
                className={`text-lg font-semibold mb-2 ${
                  turnInterrupted ? "text-warning" : "text-accent"
                }`}
              >
                {turnInterrupted ? `⚠ ${t("chat.summary.interrupt")}` : `✅ ${t("chat.summary.done")}`}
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

/// 冲突提示列表的**内容**比较（用于 memo 的 props 相等判定）。
///
/// 不能用引用比较：父组件 `ChatPanel` 的 `?? []` 在每次渲染都会新建空数组，
/// 引用比较会让 memo 永远判不等、整条消息每次都重渲染（虚拟列表下代价明显）。
/// 按 file/priorEditCount 逐项比对，长度与内容都相同才算相等。
function sameConflictFiles(
  a: MessageItemProps["conflictFiles"],
  b: MessageItemProps["conflictFiles"]
): boolean {
  if (a === b) return true;
  const left = a ?? [];
  const right = b ?? [];
  if (left.length !== right.length) return false;
  for (let i = 0; i < left.length; i++) {
    if (left[i].file !== right[i].file) return false;
    if (left[i].priorEditCount !== right[i].priorEditCount) return false;
  }
  return true;
}

export const MessageItem = memo(
  ({ item, index, isStreaming, streamingLikelySummary, isExpanded, onToggleExpand, onApproval, isRunning, onRetry, onAccept, onReject, acceptRejectState = "none", roundIndex, onRollback, onAskUserAnswer, askUserAnswered = false, permissionResolved = false, reasoningPreviewLen, hideThinking = false, expandedReasoningIds, onToggleReasoningExpand, msgAnchorId, msgFocused = false, conflictFiles = [], selfCorrected = false, isFirstAfterUser = false, summarySlot, processExpanded = false, onToggleProcessExpand, expandedToolIds }: MessageItemProps) => {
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
    // 复制消息正文：用户消息与助手消息共用；content 由调用处按已收窄的类型传入。
    const handleCopyContent = (content: string) => {
      navigator.clipboard.writeText(content).then(() => {
        toast("success", t("chat.copy.success"));
      });
    };
    // 消息级反馈（#11）：只写后端审计流（trajectory），不触发新一轮推理、不改消息历史。
    // 后端无活动会话或校验失败时按错误提示，绝不静默丢弃。
    const handleFeedback = (messageId: string, rating: "up" | "down") => {
      invoke("submit_message_feedback", { messageId, rating })
        .then(() => {
          toast("success", t("chat.feedback.saved"));
        })
        .catch((err) => {
          const msg = err instanceof Error ? err.message : String(err);
          toast("error", `${t("chat.feedback.failed")}: ${msg}`);
        });
    };
    switch (item.type) {
      case "user": {
        const userTime = formatMessageTime(item.timestamp);
        return (
          <div
            className={`flex flex-col items-end fade-in mt-[26px] ${
              // 右上角 TODO 任务条浮在聊天区上边缘（见 utils/chatAnchor.ts），
              // 每条用户指令框上方都须留 26px 外部 margin，避免首行被压住
              msgFocused ? "ring-2 ring-accent/70 rounded-xl" : ""
            }`}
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
              <div className="text-base border border-accent rounded-xl px-3 py-1.5">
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
                onClick={() => handleCopyContent(item.content)}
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
            <div className="max-w-[90%] text-base">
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
                  hidden={hideThinking}
                  expanded={expandedReasoningIds?.has(index) ?? false}
                  onToggleExpand={() => onToggleReasoningExpand?.(index)}
                />
              )}
              <CollapsibleAssistantContent
                content={item.content}
                isStreaming={!!isStreaming}
                streamingLikelySummary={streamingLikelySummary}
                isTurnFinal={item.isTurnFinal}
                turnInterrupted={item.turnInterrupted}
              />
            </div>
            <div className="flex items-center gap-2 mt-0.5">
              {assistantTime && !isStreaming && (
                <span className="text-2xs text-text-tertiary select-none">{assistantTime}</span>
              )}
              {!isStreaming && LinkButton}
              {!isStreaming && (
                <button
                  type="button"
                  onClick={() => handleCopyContent(item.content)}
                  data-tooltip={t("chat.copy-message")}
                  data-tooltip-pos="top"
                  aria-label={t("chat.copy-message")}
                  className="shrink-0 flex items-center text-text-tertiary hover:text-accent transition-colors select-none"
                >
                  <FiCopy className="w-3 h-3" />
                </button>
              )}
              {!isStreaming && item.messageId && (
                <>
                  <button
                    type="button"
                    onClick={() => handleFeedback(item.messageId!, "up")}
                    data-tooltip={t("chat.feedback.up")}
                    data-tooltip-pos="top"
                    aria-label={t("chat.feedback.up")}
                    className="shrink-0 flex items-center text-text-tertiary hover:text-accent transition-colors select-none"
                  >
                    <FiThumbsUp className="w-3 h-3" />
                  </button>
                  <button
                    type="button"
                    onClick={() => handleFeedback(item.messageId!, "down")}
                    data-tooltip={t("chat.feedback.down")}
                    data-tooltip-pos="top"
                    aria-label={t("chat.feedback.down")}
                    className="shrink-0 flex items-center text-text-tertiary hover:text-accent transition-colors select-none"
                  >
                    <FiThumbsDown className="w-3 h-3" />
                  </button>
                </>
              )}
            </div>
          </div>
        );
      }
      case "tool_call": {
        const toggleId = item.call_id || String(index);
        const isFileEditing = isFileEditingTool(item.tool_name);
        // 模型生成的一句话调用目的（后端给所有工具注入了 intent 必填参数）。
        // 展示在工具名下一行，折叠态也可见——此前目的只能点开「输入」才看得到。
        const intentText = toolIntentText(item);
        const showAcceptReject =
          isFileEditing &&
          item.status === "success" &&
          !isRunning &&
          acceptRejectState === "none" &&
          !!onAccept &&
          !!onReject;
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
              className={`my-1 border rounded-xl bg-surface-active/50 transition-colors ${hardError ? "border-error/30" : isFileEditing ? "border-accent/20" : "border-border"}`}
              title={conflictFiles.length > 0 ? conflictTooltip : undefined}
            >
              <div
                className="px-2 py-1.5 cursor-pointer text-xs hover:bg-surface-hover/50 transition-colors rounded-t-xl"
                aria-expanded={isExpanded}
                {...accessibleClick(() => onToggleExpand(toggleId))}
              >
                <div className="flex items-center gap-2">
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
                  {showsDiffHint(item.tool_name) && item.status === "success" && (
                    <span className="text-accent/70 text-2xs" title="Diff 预览已在编辑器中打开">
                      · Diff 预览
                    </span>
                  )}
                </div>
                {/* 调用目的（intent）：放在工具名下一行，折叠态也直接可见。
                    纯展示 + hover 提示，不独立绑 onClick。整个卡片（含工具名行和
                    intent 行）的点击展开/折叠由外层 accessibleClick 统一处理；
                    若在 intent 行再挂 onClick 调 onToggleExpand，会与外层 handler
                    形成「双触发→翻转两次=无变化」，表现为点不动。 */}
                {intentText && (
                  <div
                    className="mt-0.5 pl-5 text-xs leading-snug text-text-secondary break-words line-clamp-2 select-text"
                    data-tooltip={intentText}
                    data-tooltip-long="true"
                  >
                    <span className="text-text-tertiary">{t("chat.tool.intent")}</span>
                    {intentText}
                  </div>
                )}
              </div>
              {/* 流式工具参数预览：参数还在生成时先展示尾部片段（ToolCallDelta）。
                  write_file / edit_file 这类大参数工具不必等整段 JSON 收完才有反馈。
                  只显示末尾，避免长文件内容把卡片撑开。 */}
              {item.streamingArgs &&
                item.status === "running" &&
                typeof item.tool_args === "string" &&
                item.tool_args.length > 0 && (
                  <div className="px-3 py-1.5 text-2xs border-t border-border font-mono flex items-baseline gap-1 overflow-hidden">
                    <span className="text-text-tertiary shrink-0">
                      {t("chat.tool.streaming_args")} · {item.tool_args.length.toLocaleString()}
                    </span>
                    <span className="text-text-secondary truncate" dir="ltr">
                      {item.tool_args.slice(-160)}
                    </span>
                  </div>
                )}
              {!!displayReason && (
                <div className={`px-3 py-1.5 text-xs border-t whitespace-pre-wrap break-words ${softRecoverable ? "border-border text-text-secondary" : "border-error/20 text-error/90"}`}>
                  <span className="font-medium mr-1">{t("chat.tool.error_reason")}</span>
                  {displayReason}
                </div>
              )}
              {/* 工具专属详情（如子代理执行明细）由注册表按 tool_name 提供 */}
              <ToolDetailSlotView slot="body" item={item} />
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
                  {/* 展开态的工具专属详情（如多文件编辑的文件列表） */}
                  <ToolDetailSlotView slot="expanded" item={item} />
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
            <div className="my-2 border border-warning/30 rounded-xl bg-warning/10 p-2">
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
            resolved={permissionResolved}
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
                {item.children.map((child, ci) => {
                  // 子项 index 与 key 同基准（index-1+ci）：无 call_id 的工具卡片
                  // 回退展开 key 必须唯一且跨展开/折叠稳定，不能写死 -1（所有子项同 key）。
                  const childIndex = index - 1 + ci;
                  const childToggleId =
                    child.type === "tool_call" ? child.call_id || String(childIndex) : "";
                  return (
                    <div key={getItemId(child, childIndex)} className="px-2 py-1">
                      <MessageItem
                        item={child}
                        index={childIndex}
                        isStreaming={false}
                        isExpanded={expandedToolIds?.has(childToggleId) ?? false}
                        onToggleExpand={onToggleExpand}
                        onApproval={() => {}}
                        isRunning={false}
                        reasoningPreviewLen={reasoningPreviewLen}
                        hideThinking={hideThinking}
                        expandedReasoningIds={expandedReasoningIds}
                        onToggleReasoningExpand={onToggleReasoningExpand}
                      />
                    </div>
                  );
                })}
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
        // 系统消息是纯文本通知（/plugins、/mcp、/status 等斜杠命令输出）：单个 \n
        // 经 Markdown 会被折叠成空格，整段挤成一行似乱码。用 pre-wrap 原样保留
        // 换行与缩进（与 error/warning 一致），不走 Markdown 渲染。
        return (
          <div className="flex flex-col items-start">
            <div className="max-w-[90%] border rounded-xl border-border px-3 py-2 text-xs text-text-secondary whitespace-pre-wrap break-words">
              {item.content}
            </div>
          </div>
        );
      case "error":
        return (
          <div className="flex flex-col items-start gap-1">
            <div className="max-w-[90%] rounded-xl px-3 py-2 text-base bg-error/15 text-error border border-error/30">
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
        // 压缩进行中的临时提示只是一行状态文字：不画边框、不给底色
        // （2026-12-12 用户要求；压缩完成即被摘要卡片替换）。
        const isCompactionProgress = item.content.startsWith(
          COMPACTION_PROGRESS_PREFIX
        );
        // R20-FE-003: 空响应/守门提示折叠显示 — 只显示首行摘要，详情可展开
        const lines = item.content.split("\n");
        const hasDetails = lines.length > 1;
        const summary = lines[0];
        const details = lines.slice(1).join("\n").trim();
        return (
          <div
            className={`flex ${
              isCompactionProgress ? "justify-center" : "justify-start"
            }`}
          >
            <div
              className={
                isCompactionProgress
                  ? "max-w-[90%] text-sm text-warning whitespace-pre-wrap text-center compaction-progress-slide"
                  : "max-w-[90%] rounded-xl px-3 py-2 text-sm bg-warning/15 text-warning border border-warning/30"
              }
              data-compaction-progress={
                isCompactionProgress ? "true" : undefined
              }
            >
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
    // 权限卡片提交后必须重渲染，否则「已处理」状态传不到卡片（按钮仍是可点的）
    prevProps.permissionResolved === nextProps.permissionResolved &&
    // R-v1.0.384：必须比较 reasoningPreviewLen，否则用户修改「思考折叠预览
    // 字符数」后，已渲染消息项被 memo 拦截跳过重渲染，新值传不到 ReasoningBlocks，
    // 表现为"设置了没有效果"。
    prevProps.reasoningPreviewLen === nextProps.reasoningPreviewLen &&
    // 全局折叠思考（Ctrl+T）与单条展开集合属于思考可见性状态；不比较则 memo 拦截，
    // 已渲染消息项停在旧状态（与 reasoningPreviewLen 同一条教训）。
    prevProps.hideThinking === nextProps.hideThinking &&
    prevProps.expandedReasoningIds === nextProps.expandedReasoningIds &&
    // v1.0.402：必须比较 processExpanded，否则点击「执行过程（N 步）」后
    // expandedProcessIds 虽已更新，但 item/index 等其余 props 未变 → memo
    // 拦截重渲染，折叠条永远展不开/收不起（手动展开/折叠失效）。
    prevProps.processExpanded === nextProps.processExpanded &&
    // 必须比较 expandedToolIds：process_collapse 子项工具卡片的展开状态由它传入，
    // 不比较则点击子卡片后容器被 memo 拦截，子项永远展不开（同 v1.0.402 教训）。
    prevProps.expandedToolIds === nextProps.expandedToolIds &&
    // msgFocused：`#msg-<id>` 跳转高亮只改这个 prop，item 引用与 index 都不变，
    // 不比较则 memo 拦截，高亮环永远画不出来（跳转看起来"没反应"）。
    prevProps.msgFocused === nextProps.msgFocused &&
    // selfCorrected：失败工具被同工具成功调用覆盖后，`retriedToolCalls` 变化只
    // 影响这个 prop；item 仍是同一条 error 记录，不比较则错误卡片永远停在红色
    // 「失败」而不显示「已重试成功」（与 v1.0.402 的 processExpanded 同类）。
    prevProps.selfCorrected === nextProps.selfCorrected &&
    // conflictFiles：由 renderItems 派生的 `fileEditWarnings` 传入，同一条
    // tool_call 的冲突提示会随后续编辑增长，而 item 引用不变。这里按内容比较
    // （父级 `?? []` 每次渲染都新建空数组，用引用比较会让 memo 永远失效）。
    sameConflictFiles(prevProps.conflictFiles, nextProps.conflictFiles)
);
