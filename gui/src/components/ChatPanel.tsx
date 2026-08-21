import { useState, useRef, useEffect, memo, useCallback, useMemo } from "react";
import type { ReactNode } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { Virtuoso } from "react-virtuoso";
import { Prism as SyntaxHighlighter } from "react-syntax-highlighter";
import { oneDark, oneLight } from "react-syntax-highlighter/dist/esm/styles/prism";
import {
  FiSend,
  FiCpu,
  FiChevronDown,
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
  FiRefreshCw,
  FiDownload,
  FiLoader,
  FiAlertCircle,
  FiExternalLink,
  FiFile,
  FiMic,
  FiZap,
  FiClock,
} from "react-icons/fi";
import { type AgentApi, type AgentStreamEvent } from "../hooks/useAgent";
import { toast } from "./Toast";
import type { SessionDetail, SessionMetadata, SymbolInfo, RefCandidate } from "../types";
import { AUTO_MODEL_SELECT, AUTO_MODEL_SELECT_LABEL } from "../types";
import { invoke } from "@tauri-apps/api/core";
import { emit, listen, type UnlistenFn } from "@tauri-apps/api/event";
import { accessibleClick } from "../utils/a11y";
import {
  preprocessMarkdown,
  isTaskSummaryContent,
  splitSummaryContent,
  stripSummaryMarkers,
  stripTaskStepMarkers,
} from "../utils/summary";
import { extractFilePaths } from "./Editor";
import {
  type ChatDisplayItem,
  type AskUserDisplayItem,
  getItemId,
  displayItemsFromMessages,
  rebuildDisplayItemsFromEvents,
  appendEvents,
  flushStreamingToItem,
  type StreamingAssistant,
} from "../utils/chatTransformers";
import {
  generateMockReasoningEvents,
  MOCK_INJECTION_INTERVAL_MS,
} from "../utils/mockStreamingReasoning";
import { detectAtReference, getTypeCandidates } from "../utils/refAutocomplete";
import { useI18n } from "../i18n";
import { useTheme } from "../hooks/useTheme";
import { MermaidDiagram } from "./MermaidDiagram";
import { DiffPatchView } from "./DiffViewer";

interface ChatPanelProps {
  loadedSession?: SessionDetail | null;
  onSessionLoaded?: () => void;
  agent: AgentApi;
  /** 模型选择变化时通知父组件（用于同步左下角状态栏显示） */
  onModelChange?: (model: string) => void;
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

/// 检测 Git 仓库 URL（支持 GitHub/GitLab/Bitbucket），返回可克隆的 URL（null 表示非仓库链接）
function extractGitRepoUrl(href: string): string | null {
  try {
    const url = new URL(href);
    const supportedHosts = new Set([
      "github.com", "www.github.com",
      "gitlab.com", "www.gitlab.com",
      "bitbucket.org", "www.bitbucket.org",
    ]);
    if (!supportedHosts.has(url.hostname)) return null;
    // 路径形如 /owner/repo 或 /owner/repo/...
    const parts = url.pathname.split("/").filter(Boolean);
    if (parts.length < 2) return null;
    const owner = parts[0];
    const repo = parts[1].replace(/\.git$/, "");
    if (!owner || !repo) return null;
    // 排除平台自身的非仓库页面
    const nonRepo = new Set([
      "settings", "notifications", "login", "signup", "explore",
      "marketplace", "pulls", "issues", "search", "trending",
      "collections", "events", "sponsors", "topics", "about",
      "pricing", "security", "customer-stories", "readme",
      "dashboard", "users", "org", "help", "contact",
    ]);
    if (nonRepo.has(owner.toLowerCase())) return null;
    return `${url.origin}/${owner}/${repo}`;
  } catch {
    return null;
  }
}

/// 从 git URL 中提取仓库名（用于已安装检测）
function deriveRepoName(gitUrl: string): string {
  const parts = gitUrl.split("/").filter(Boolean);
  const last = parts[parts.length - 1] || "";
  return last.replace(/\.git$/, "").toLowerCase();
}

/// 聊天消息中的 Git 链接旁显示「安装此 skill」按钮
const SkillInstallButton = memo(({ gitUrl }: { gitUrl: string }) => {
  const [status, setStatus] = useState<"idle" | "confirming" | "installing" | "success" | "error">("idle");
  const [skillInfo, setSkillInfo] = useState<{ name: string; description: string; triggers: string[] } | null>(null);
  const confirmTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // 检查是否已安装：通过 list_plugins 查找匹配仓库名的插件
  useEffect(() => {
    let cancelled = false;
    const repoName = deriveRepoName(gitUrl);
    invoke<Array<{ name: string; description: string }>>("list_plugins")
      .then(plugins => {
        if (cancelled) return;
        // 仅精确匹配仓库名，避免短仓库名（如 "core"/"ui"）被子串匹配误判为已安装，
        // 否则会阻止用户安装不相关的新 skill。漏判（假阴性）由后端"目录已存在"错误兜底。
        const installed = plugins.some(p => p.name.toLowerCase() === repoName);
        if (installed) {
          setStatus("success");
          setSkillInfo({ name: repoName, description: "", triggers: [] });
        }
      })
      .catch(() => { /* 检查失败不影响安装流程 */ });
    return () => { cancelled = true; };
  }, [gitUrl]);

  // 清理确认超时定时器
  useEffect(() => {
    return () => {
      if (confirmTimerRef.current) {
        clearTimeout(confirmTimerRef.current);
        confirmTimerRef.current = null;
      }
    };
  }, []);

  const handleInstall = async (e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    if (status === "installing" || status === "success") return;

    // 二次确认机制：首次点击进入确认态，3 秒内再次点击才执行安装
    if (status === "idle" || status === "error") {
      setStatus("confirming");
      // 3 秒后自动恢复，防止用户误点后卡在确认态
      if (confirmTimerRef.current) clearTimeout(confirmTimerRef.current);
      confirmTimerRef.current = setTimeout(() => {
        setStatus(prev => prev === "confirming" ? "idle" : prev);
      }, 3000);
      return;
    }

    // confirming 态：执行安装
    if (confirmTimerRef.current) clearTimeout(confirmTimerRef.current);
    setStatus("installing");
    toast("info", `正在从 ${gitUrl} 克隆并安装 skill...`, 3000);
    try {
      // install_skill_from_git 返回安装的 skill 名称
      const installedName = await invoke<string>("install_skill_from_git", { gitUrl, scope: "user" });
      setStatus("success");
      // 拉取已安装 skill 的元数据（触发词、描述），用于提示用户如何使用
      try {
        const results = await invoke<Array<{ name: string; description: string; tags: string[]; triggers: string[]; match_type: string }>>("search_skills", { query: installedName });
        // 仅取精确匹配的元数据；若无精确匹配则不显示触发词提示（避免取无关 skill 的元数据误导用户）
        const meta = results.find(r => r.name === installedName);
        if (meta) {
          setSkillInfo({ name: meta.name, description: meta.description, triggers: meta.triggers });
          const triggerHint = meta.triggers.length > 0
            ? `（触发词: ${meta.triggers.slice(0, 3).join(", ")}）`
            : "";
          toast("success", `「${meta.name}」安装成功${triggerHint}。在聊天中提及相关内容即可自动激活`, 6000);
        } else {
          toast("success", `Skill「${installedName}」安装成功，已可在当前会话中使用`, 4000);
        }
      } catch {
        toast("success", `Skill「${installedName}」安装成功，已可在当前会话中使用`, 4000);
      }
      // 通知插件列表刷新
      window.dispatchEvent(new CustomEvent("plugins-changed"));
    } catch (err) {
      setStatus("error");
      toast("error", `Skill 安装失败: ${String(err)}`, 6000);
    }
  };

  return (
    <button
      type="button"
      onClick={handleInstall}
      disabled={status === "installing" || status === "success"}
      className={`inline-flex items-center gap-1 ml-2 px-2 py-0.5 text-xs rounded border transition-colors align-middle ${
        status === "success"
          ? "border-success/40 bg-success/15 text-success"
          : status === "error"
          ? "border-error/40 bg-error/15 text-error hover:bg-error/25"
          : status === "confirming"
          ? "border-warning/50 bg-warning/15 text-warning hover:bg-warning/25 animate-pulse"
          : status === "installing"
          ? "border-accent/40 bg-accent/15 text-accent"
          : "border-accent/40 bg-accent/15 text-accent hover:bg-accent/25"
      } disabled:opacity-60 disabled:cursor-not-allowed`}
      title={
        status === "success" && skillInfo
          ? `已安装: ${skillInfo.name}${skillInfo.description ? " — " + skillInfo.description : ""}`
          : status === "success" ? "已安装"
          : status === "confirming" ? "再次点击确认安装（防止误操作）"
          : "将此仓库作为 skill 克隆并安装"
      }
    >
      {status === "installing" && <FiLoader className="w-3 h-3 animate-spin" />}
      {status === "success" && <FiCheck className="w-3 h-3" />}
      {status === "error" && <FiAlertCircle className="w-3 h-3" />}
      {status === "confirming" && <FiAlertCircle className="w-3 h-3" />}
      {status === "idle" && <FiDownload className="w-3 h-3" />}
      {status === "installing" ? "安装中..." : status === "success" ? "已安装" : status === "error" ? "重试" : status === "confirming" ? "确认安装?" : "安装 skill"}
    </button>
  );
});

interface ChatSession {
  id: string;
  title: string;
  displayItems: ChatDisplayItem[];
  streamingAssistant: StreamingAssistant | null;
  isLoading: boolean;
}

/// 预处理 Markdown 内容（实现见 ../utils/summary）
const MarkdownContent = memo(({ content }: { content: string }) => {
  const { isDark } = useTheme();
  const processed = useMemo(() => preprocessMarkdown(content), [content]);
  return (
  <div className="prose prose-invert prose-sm max-w-none
    font-light leading-[1.7]
    [&_p]:my-2.5 [&_p]:leading-[1.7]
    [&_ul]:my-2.5 [&_ol]:my-2.5
    [&_li]:my-1 [&_li]:leading-[1.6]
    [&_h1]:mt-4 [&_h1]:mb-2 [&_h1]:font-normal [&_h1]:text-base
    [&_h2]:mt-3.5 [&_h2]:mb-2 [&_h2]:font-normal [&_h2]:text-sm
    [&_h3]:mt-3 [&_h3]:mb-1.5 [&_h3]:font-medium [&_h3]:text-sm
    [&_pre]:my-3 [&_pre]:rounded-lg
    [&_code]:font-light
    [&_blockquote]:my-3 [&_blockquote]:leading-[1.7] [&_blockquote]:border-l-2 [&_blockquote]:border-accent/40 [&_blockquote]:pl-3 [&_blockquote]:text-text-secondary
    [&_a]:text-accent [&_a]:no-underline hover:[&_a]:underline
    [&_hr]:my-4 [&_hr]:border-border
  ">
    <style>{`
      /* 中文排版：text-wrap: pretty 减少孤字/孤行；CJK 保持默认按字符断行（keep-all 会因中文无空格而溢出） */
      .prose { text-wrap: pretty; overflow-wrap: break-word; }
      /* 带序号多步骤：ol 重置计数器，li::before 显示编号徽标 */
      .md-step-list { counter-reset: md-step; }
      .md-step-list > .md-list-li,
      .md-dot-list > .md-list-li {
        position: relative;
        padding-left: 1.75rem;
        margin: 0.375rem 0; line-height: 1.7;
      }
      /* li 内 p 标签（多段落列表项）不额外留边距 */
      .md-step-list > .md-list-li > p,
      .md-dot-list > .md-list-li > p {
        margin: 0;
      }
      .md-step-list > .md-list-li::before {
        counter-increment: md-step;
        content: counter(md-step);
        position: absolute; left: 0; top: 0.125rem;
        display: inline-flex; align-items: center; justify-content: center;
        width: 1.25rem; height: 1.25rem;
        border-radius: 0.375rem; font-size: 11px; font-weight: 500;
        color: var(--accent); background: rgba(var(--accent-rgb) / 0.15);
        border: 1px solid rgba(var(--accent-rgb) / 0.25);
      }
      .md-dot-list > .md-list-li::before {
        content: ""; position: absolute; left: 0.6875rem; top: 0.62em;
        width: 0.375rem; height: 0.375rem; border-radius: 9999px;
        background: var(--text-tertiary); opacity: 0.7;
      }
      /* Markdown 表格：细边框 + 交替行色 */
      .md-table { border-collapse: collapse; width: 100%; margin: 0.75rem 0; font-size: 0.8125rem; }
      .md-table th, .md-table td {
        border: 1px solid var(--border); padding: 0.4rem 0.6rem; text-align: left;
      }
      .md-table th {
        font-weight: 500; background: var(--surface-hover);
      }
      .md-table tbody tr:nth-child(even) { background: var(--surface-hover); }
      .md-table tbody tr:nth-child(odd) { background: transparent; }
    `}</style>
    <ReactMarkdown
      remarkPlugins={[remarkGfm]}
      components={{
        code({ className, children, ...props }) {
          const match = /language-(\w+)/.exec(className || "");
          if (match) {
            // mermaid 代码块：交给 MermaidDiagram 渲染为 SVG
            if (match[1] === "mermaid") {
              return <MermaidDiagram code={String(children).replace(/\n$/, "")} />;
            }
            return (
              <SyntaxHighlighter
                style={isDark ? oneDark : oneLight}
                language={match[1]}
                PreTag="div"
                {...props}
              >
                {String(children).replace(/\n$/, "")}
              </SyntaxHighlighter>
            );
          }
          return (
            <code className={className} {...props}>
              {children}
            </code>
          );
        },
        // 带序号的多步骤渲染：有序列表显示为带编号徽标的步骤，
        // 无序列表显示为圆点项目符。react-markdown v9 不向 li 传 ordered/index，
        // 因此使用 CSS 计数器（md-step）自动编号，支持嵌套列表逐级重新编号。
        ol(_props) {
          return (
            <ol className="md-step-list my-2.5 space-y-1 list-none pl-0">
              {_props.children}
            </ol>
          );
        },
        ul(_props) {
          return (
            <ul className="md-dot-list my-2.5 space-y-1 list-none pl-0">
              {_props.children}
            </ul>
          );
        },
        li(_props) {
          return <li className="md-list-li">{_props.children}</li>;
        },
        // Markdown 表格：细边框 + 交替行色
        table({ children, ...props }) {
          return (
            <div className="overflow-x-auto">
              <table className="md-table" {...props}>{children}</table>
            </div>
          );
        },
        // 检测 Git 仓库链接（GitHub/GitLab/Bitbucket），在链接旁渲染「安装 skill」按钮
        a({ href, children, ...props }) {
          const gitUrl = href ? extractGitRepoUrl(href) : null;
          if (gitUrl) {
            return (
              <span className="inline-flex items-center flex-wrap">
                <a href={href} target="_blank" rel="noopener noreferrer" {...props}>
                  {children}
                  <FiExternalLink className="inline w-3 h-3 ml-0.5 opacity-60" />
                </a>
                <SkillInstallButton gitUrl={gitUrl} />
              </span>
            );
          }
          return (
            <a href={href} target="_blank" rel="noopener noreferrer" {...props}>
              {children}
            </a>
          );
        },
      }}
    >
      {processed}
    </ReactMarkdown>
  </div>
  );
});

/// 思考过程段落折叠预览长度（字符数）：当前回合流式输出完成后，超长段落仅保留前 60 字
const REASONING_PREVIEW_LEN = 60;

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
    streaming,
    showCursor,
    forceCollapsed,
  }: {
    block: string;
    streaming: boolean;
    showCursor: boolean;
    forceCollapsed?: boolean;
  }) {
    // 初始即流式态，先展示完整内容
    const [expanded, setExpanded] = useState(streaming && !forceCollapsed);

    // 流式期间保持展开；仅在回合整体完成后（streaming 变 false）才按长度折叠
    useEffect(() => {
      if (streaming) {
        setExpanded(!forceCollapsed);
      } else if (block.length > REASONING_PREVIEW_LEN) {
        setExpanded(false);
      }
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [streaming, forceCollapsed]);

    const isLong = block.length > REASONING_PREVIEW_LEN;
    // 折叠的长段落显示展开按钮（流式期间被 forceCollapsed 的旧段也可手动展开）
    const showToggle = isLong && !expanded;
    const preview = isLong ? block.slice(0, REASONING_PREVIEW_LEN) + "…" : block;

    return (
      <div className="reasoning-block border-l-2 border-accent/40 pl-2.5 py-1 text-xs text-text-secondary bg-surface-active/40 rounded-r-md">
        <div className="flex items-start gap-1">
          {showToggle ? (
            <button
              type="button"
              className="mt-0.5 text-text-tertiary hover:text-accent transition-colors shrink-0"
              onClick={() => setExpanded((v) => !v)}
              aria-label={expanded ? "收起此段思考" : "展开此段思考"}
            >
              {expanded ? (
                <FiChevronDown className="w-3 h-3" />
              ) : (
                <FiChevronRight className="w-3 h-3" />
              )}
            </button>
          ) : (
            <span className="w-3 h-3 shrink-0 mt-0.5" />
          )}
          <div className="flex-1 min-w-0 whitespace-pre-wrap break-words leading-[1.6]">
            {expanded || !isLong ? (
              showCursor ? (
                <>
                  {block}
                  <span className="streaming-cursor" />
                </>
              ) : (
                block
              )
            ) : (
              preview
            )}
          </div>
        </div>
      </div>
    );
  },
  // 内容级比较：block 字符串内容未变则跳过重渲染（split 每次生成新对象，引用比较会失效）
  (prev, next) =>
    prev.block === next.block &&
    prev.streaming === next.streaming &&
    prev.showCursor === next.showCursor &&
    prev.forceCollapsed === next.forceCollapsed
);

/// 思考过程渲染：按 \n\n 分段。整轮流式期间所有段落全展开，回合完成后超长段自动折叠；最后一段显示流式光标
const ReasoningBlocks = memo(function ReasoningBlocks({
  reasoning,
  isStreaming,
}: {
  reasoning: string;
  isStreaming: boolean;
}) {
  const blocks = useMemo(() => {
    return reasoning
      .split(/\n\n+/)
      .map((b) => b.trim())
      .filter((b) => b.length > 0);
  }, [reasoning]);

  if (blocks.length === 0) return null;

  const lastIdx = blocks.length - 1;
  // 流式期间仅展开最近若干段，更早的段落折叠为预览：
  // 防止思考内容无限增长时全量展开渲染导致主线程冻结（DOM 爆炸死亡螺旋）
  const STREAMING_EXPANDED_BLOCKS = 3;
  const streamingCollapseBefore = isStreaming
    ? Math.max(0, blocks.length - STREAMING_EXPANDED_BLOCKS)
    : 0;

  // 流式期间仅渲染最近 MAX_STREAMING_BLOCKS 段：思考无限增长时 DOM 节点数被
  // 限制在常量级，配合 ReasoningBlock 的内容级 memo，每次 thinking 更新只重渲染
  // 新增的少量段落，主线程始终可响应（冻结根因的最终防线）。
  // 非流式完成态也设上限，防止超长思考一次性渲染过多 DOM 节点导致卡顿。
  const MAX_STREAMING_BLOCKS = 30;
  const MAX_FINAL_BLOCKS = 500;
  const renderStart = isStreaming
    ? Math.max(0, blocks.length - MAX_STREAMING_BLOCKS)
    : Math.max(0, blocks.length - MAX_FINAL_BLOCKS);
  const skippedCount = renderStart;
  const renderedBlocks = renderStart > 0 ? blocks.slice(renderStart) : blocks;

  return (
    <div className="mb-2 space-y-1.5">
      <div className="flex items-center gap-1 text-[11px] font-medium text-text-tertiary select-none uppercase tracking-wide">
        <FiChevronRight className="w-3 h-3" />
        <span>思考过程</span>
      </div>
      {skippedCount > 0 && (
        <div className="text-[11px] text-text-tertiary pl-2.5 select-none">
          {isStreaming
            ? `前 ${skippedCount} 段思考已折叠（流式期间仅展示最近 ${MAX_STREAMING_BLOCKS} 段）`
            : `前 ${skippedCount} 段思考已折叠（仅展示最近 ${MAX_FINAL_BLOCKS} 段）`}
        </div>
      )}
      {renderedBlocks.map((block, idx) => {
        const absIdx = renderStart + idx;
        return (
          <ReasoningBlock
            key={absIdx}
            block={block}
            streaming={isStreaming}
            showCursor={isStreaming && absIdx === lastIdx}
            forceCollapsed={absIdx < streamingCollapseBefore}
          />
        );
      })}
    </div>
  );
});

interface MessageItemProps {
  item: ChatDisplayItem;
  index: number;
  isStreaming: boolean;
  streamingLikelySummary?: boolean;
  isExpanded: boolean;
  onToggleExpand: (id: string) => void;
  onApproval: (approved: boolean, approveAll?: boolean) => void;
  isRunning: boolean;
  onRetry?: () => void;
  onAccept?: () => void;
  onReject?: () => void;
  acceptRejectState?: "none" | "accepted" | "rejected";
  /// 用户消息可回退到的轮次序号（D1/D2/...，0 基准）；用户消息传入，其余类型为 undefined
  roundIndex?: number;
  /// 点击"回退到本轮聊天之前的状态"按钮时触发
  onRollback?: (roundIndex: number) => void;
  /// ask_user 交互卡片：用户选择某个选项时触发（参数为提问 call_id 与选项文本）
  onAskUserAnswer?: (callId: string, answer: string) => void;
  /// ask_user 交互卡片：该提问是否已被回答（用于禁用选项按钮）
  askUserAnswered?: boolean;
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
      <div className="h-px flex-1 bg-gradient-to-r from-border to-transparent" />
    </div>
  );
}

const CollapsibleAssistantContent = memo(function CollapsibleAssistantContent({
  content,
  isStreaming,
  streamingLikelySummary,
}: {
  content: string;
  isStreaming: boolean;
  streamingLikelySummary?: boolean;
}) {
  const [collapsed, setCollapsed] = useState(true);
  const isSummary = isTaskSummaryContent(content);
  const summaryParts = isSummary ? splitSummaryContent(content) : null;
  const lines = content.split("\n");
  // 总结内容不折叠；其他长文本完成后才按行数折叠
  const isLong = !isStreaming && !isSummary && lines.length > COLLAPSE_LINE_THRESHOLD;
  // 流式阶段无法读取 <summary-start>（run 结束才注入），用 likelySummary 提前判定总结流式态
  const streamingSummary = isStreaming && (isSummary || streamingLikelySummary);

  // —— 总结流式态：显示「正在生成任务完成总结」动画，不展示原始文本
  if (streamingSummary) {
    return (
      <div className="flex items-center gap-2 text-xs text-text-secondary py-1.5 fade-in">
        <FiLoader className="w-3.5 h-3.5 text-accent animate-spin" />
        <span>正在生成任务完成总结…</span>
      </div>
    );
  }

  // —— 总结完成态 / 短文本 / 已展开：完整渲染
  if (!isLong || !collapsed) {
    return (
      <>
        {isStreaming ? (
          <p className="whitespace-pre-wrap">
            {stripTaskStepMarkers(content)}
            <span className="streaming-cursor" />
          </p>
        ) : isSummary && summaryParts ? (
          <>
            {summaryParts.leadIn && (
              <MarkdownContent content={stripTaskStepMarkers(summaryParts.leadIn)} />
            )}
            <SummaryDivider />
            <MarkdownContent
              content={stripSummaryMarkers(stripTaskStepMarkers(summaryParts.body))}
            />
          </>
        ) : (
          <MarkdownContent content={stripTaskStepMarkers(content)} />
        )}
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

  // 折叠状态：显示前 10 行 + 省略号 + 后 5 行
  const headLines = lines.slice(0, 10);
  const tailLines = lines.slice(-5);
  const headContent = headLines.join("\n");
  const tailContent = tailLines.join("\n");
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

const TaskSummaryCard = memo(function TaskSummaryCard() {
  const { t } = useI18n();
  const [changes, setChanges] = useState<SessionChangesDto | null>(null);
  const [diffs, setDiffs] = useState<Record<string, SessionFileDiffDto>>({});
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const data = await invoke<SessionChangesDto>("get_session_changes");
      // 文件去重：如果同一文件同时出现相对路径和绝对路径，保留相对路径
      if (data.files.length > 1) {
        const seen = new Set<string>();
        const deduped: SessionFileChangeDto[] = [];
        for (const f of data.files) {
          // 用正斜杠统一路径分隔符
          const normalized = f.filePath.replace(/\\/g, "/");
          // 提取最后一段作为 key（相同文件名视为同一文件）
          const key = normalized.split("/").filter(Boolean).pop() || normalized;
          if (!seen.has(key)) {
            seen.add(key);
            deduped.push({ ...f, filePath: normalized });
          }
        }
        data.files = deduped;
        // 重新统计文件变更类型
        data.modifiedCount = 0;
        data.addedCount = 0;
        data.deletedCount = 0;
        for (const f of deduped) {
          if (f.diffType === "Added") data.addedCount++;
          else if (f.diffType === "Deleted") data.deletedCount++;
          else data.modifiedCount++;
        }
      }
      setChanges(data);
    } catch (e) {
      console.error("加载会话文件变更失败:", e);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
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
  }, [refresh]);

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
      await refresh();
    } catch (e) {
      toast("error", `${t("chat.summary.acceptFailed")}: ${e}`);
    } finally {
      setBusy(false);
    }
  }, [refresh, t]);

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

  return (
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
              return segs.length
                ? t("chat.summary.countsFormat", { total: changes.files.length, segments: segs.join(" · ") })
                : t("chat.summary.countsTotal", { total: changes.files.length });
            })()}
          </span>
        </div>
        <div className="flex gap-2 text-xs shrink-0">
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

      {/* 文件列表 */}
      <div className="px-3 py-2">
        <div className="space-y-1">
          {changes.files.map((f) => {
            const style = DIFF_TYPE_STYLE[f.diffType] || DIFF_TYPE_STYLE.Modified;
            const isOpen = expanded.has(f.filePath);
            const d = diffs[f.filePath];
            return (
              <div key={f.filePath} className="border border-border rounded overflow-hidden">
                <div className="flex items-center gap-2 px-2 py-1.5 text-xs hover:bg-surface-hover/50 transition-colors">
                  <button
                    type="button"
                    className="flex items-center gap-1 flex-1 min-w-0 text-left"
                    onClick={() => toggleFile(f.filePath)}
                    aria-expanded={isOpen}
                  >
                    {isOpen ? (
                      <FiChevronDown className="w-3 h-3 text-text-tertiary shrink-0" />
                    ) : (
                      <FiChevronRight className="w-3 h-3 text-text-tertiary shrink-0" />
                    )}
                    <FiFile className="w-3 h-3 shrink-0 text-text-secondary" />
                    <span className="font-mono truncate text-text">{f.filePath}</span>
                  </button>
                  <span className={`px-1.5 py-0.5 rounded text-[10px] shrink-0 ${style.cls}`}>{style.label}</span>
                  <button
                    onClick={() => handleRevertFile(f.filePath)}
                    disabled={busy}
                    className="flex items-center justify-center w-5 h-5 rounded bg-error/15 text-error hover:bg-error/25 transition-colors shrink-0 disabled:opacity-50"
                    title={t("chat.summary.revertFileTip")}
                  >
                    <FiRotateCcw className="w-3 h-3" />
                  </button>
                </div>
                {isOpen && d && (
                  <div className="border-t border-border max-h-80 overflow-auto">
                    <DiffPatchView patch={d.patch} />
                  </div>
                )}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
});

/// ask_user 交互卡片：展示问题与选项按钮，用户点击选项后作为消息发送继续任务。
/// 「其它」类选项展开输入框让用户自行输入。
const AskUserCard = memo(function AskUserCard({
  item,
  answered,
  onAnswer,
}: {
  item: AskUserDisplayItem;
  isRunning: boolean;
  answered: boolean;
  onAnswer: (answer: string) => void;
}) {
  const { t } = useI18n();
  const [customOpen, setCustomOpen] = useState(false);
  const [customText, setCustomText] = useState("");
  // Agent 暂停等待输入时 isRunning 为 true，但按钮应可点击；
  // 仅已回答或出错时禁用
  const disabled = answered || item.status === "error";

  const handleOption = (opt: string) => {
    const isCustom = /其它|其他|other/i.test(opt);
    if (isCustom) {
      setCustomOpen(true);
      return;
    }
    onAnswer(opt);
  };

  const submitCustom = () => {
    const text = customText.trim();
    if (!text) return;
    onAnswer(text);
  };

  return (
    <div className="flex flex-col items-start fade-in">
      <div className="my-1 border rounded bg-surface-active/50 border-accent/20 max-w-[90%] min-w-[280px]">
        <div className="flex items-center gap-2 px-3 py-2 text-xs border-b border-border/60">
          <FiMessageSquare className="w-3.5 h-3.5 text-accent shrink-0" />
          <span className="text-text-secondary font-medium">{t("chat.ask_user.title")}</span>
          {item.status === "running" && (
            <span className="text-warning subtle-pulse">{t("chat.tool.running")}</span>
          )}
          {item.status === "error" && <span className="text-error">{t("chat.tool.error")}</span>}
        </div>
        <div className="px-3 py-2.5">
          <p className="text-sm text-text mb-2 leading-relaxed">{item.question || t("chat.ask_user.empty_question")}</p>
          {item.options.length > 0 ? (
            <div className="flex flex-col gap-1.5">
              {item.options.map((opt, i) => (
                <button
                  key={i}
                  type="button"
                  disabled={disabled}
                  onClick={() => handleOption(opt)}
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
          ) : (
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

const MessageItem = memo(
  ({ item, index, isStreaming, streamingLikelySummary, isExpanded, onToggleExpand, onApproval, isRunning, onRetry, onAccept, onReject, acceptRejectState = "none", roundIndex, onRollback, onAskUserAnswer, askUserAnswered = false }: MessageItemProps) => {
    const { t } = useI18n();
    switch (item.type) {
      case "user": {
        const userTime = formatMessageTime(item.timestamp);
        return (
          <div className="flex flex-col items-end fade-in">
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
              <div className="text-sm">
                <MarkdownContent content={item.content} />
              </div>
            </div>
            {userTime && (
              <span className="mt-0.5 text-[10px] text-text-tertiary select-none">{userTime}</span>
            )}
          </div>
        );
      }
      case "assistant": {
        const assistantTime = formatMessageTime(item.timestamp);
        return (
          <div className="flex flex-col items-start fade-in">
            <div className="max-w-[90%] text-sm">
              {item.reasoning && (
                <ReasoningBlocks
                  reasoning={item.reasoning}
                  isStreaming={!!isStreaming}
                />
              )}
              <CollapsibleAssistantContent
                content={item.content}
                isStreaming={!!isStreaming}
                streamingLikelySummary={streamingLikelySummary}
              />
            </div>
            {assistantTime && !isStreaming && (
              <span className="mt-0.5 text-[10px] text-text-tertiary select-none">{assistantTime}</span>
            )}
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
        return (
          <div className="flex flex-col items-start fade-in">
            <div className={`my-1 border rounded bg-surface-active/50 transition-colors ${item.status === "error" ? "border-error/30" : isFileEditing ? "border-accent/20" : "border-border"}`}>
              <div
                className="flex items-center gap-2 px-2 py-1.5 cursor-pointer text-xs hover:bg-surface-hover/50 transition-colors rounded-t"
                aria-expanded={isExpanded}
                {...accessibleClick(() => onToggleExpand(toggleId))}
              >
                {isExpanded ? <FiChevronDown className="w-3 h-3 text-text-tertiary" /> : <FiChevronRight className="w-3 h-3 text-text-tertiary" />}
                <FiCpu className={`w-3 h-3 ${item.status === "error" ? "text-error" : item.status === "success" ? "text-success" : item.status === "interrupted" ? "text-text-tertiary" : "text-warning"}`} />
                <span className={`font-mono ${item.status === "error" ? "text-error" : item.status === "success" ? "text-text-secondary" : item.status === "interrupted" ? "text-text-tertiary line-through" : "text-warning"}`}>{item.tool_name}</span>
                {item.status === "running" && <span className="text-warning subtle-pulse">{t("chat.tool.running")}</span>}
                {item.status === "success" && <span className="text-success">{t("chat.tool.success")}</span>}
                {item.status === "error" && <span className="text-error">{t("chat.tool.error")}</span>}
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
                  <span className="text-accent/70 text-[10px]" title="Diff 预览已在编辑器中打开">
                    · Diff 预览
                  </span>
                )}
              </div>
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
                              <span className="text-text-tertiary truncate ml-1 text-[10px]">{fp}</span>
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
          <div className="flex flex-col items-start">
            <div className="my-2 border border-error/30 rounded bg-error/10 p-2">
              <div className="text-xs text-text-secondary mb-2">{t("chat.permission.title")}</div>
              {item.tools.map((tool, i) => (
                <div key={i} className="mb-1 text-xs">
                  <span className="font-mono text-error">{tool.tool_name}</span>
                  <div className="text-text-tertiary ml-2 mt-0.5">{t("chat.permission.reason")}: {tool.reason}</div>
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
      case "task_summary":
        return <TaskSummaryCard />;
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
    prevProps.isStreaming === nextProps.isStreaming &&
    prevProps.isExpanded === nextProps.isExpanded &&
    prevProps.isRunning === nextProps.isRunning &&
    prevProps.acceptRejectState === nextProps.acceptRejectState &&
    prevProps.askUserAnswered === nextProps.askUserAnswered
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
      className="shrink-0 border-b border-border/60 bg-surface z-10"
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

export default function ChatPanel({ loadedSession, onSessionLoaded, agent, onModelChange }: ChatPanelProps) {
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
  const INPUT_DRAFTS_KEY = "cncoder:input-drafts";
  const inputDraftsRef = useRef<Map<string, string>>(new Map());
  const prevActiveSessionIdRef = useRef<string>(activeSessionId);
  // R16-DEEP-033: 历史输入记录，输入框为空时按上下箭头浏览
  const INPUT_HISTORY_KEY = "cncoder:input-history";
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
  const OPEN_SESSIONS_KEY = "cncoder:openSessions";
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
  const projectFilesRef = useRef<RefCandidate[] | null>(null);
  const [selectedModel, setSelectedModel] = useState("");
  const [availableModels, setAvailableModels] = useState<string[]>([]);
  // 底部模型选择下拉框
  const [modelDropdownOpen, setModelDropdownOpen] = useState(false);
  const [expandedTools, setExpandedTools] = useState<Set<string>>(new Set());
  // 文件编辑工具调用的 Accept/Reject 状态（按 call_id 索引）
  const [toolCallDecisions, setToolCallDecisions] = useState<Map<string, "accepted" | "rejected">>(new Map());
  // 历史会话事件回放状态
  const [replay, setReplay] = useState<ReplayState | null>(null);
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
  // 跟踪最新的 loadSession 请求，防止快速切换会话时旧请求的 resume_session 后端调用
  // 覆盖新请求的结果（竞态条件：A 先发起、后完成，但 B 已是当前会话）。
  const latestLoadSessionIdRef = useRef<string | null>(null);
  // 跟踪最新的 @/斜杠补全请求，防止旧请求结果覆盖当前输入。
  const autocompleteRequestIdRef = useRef(0);
  // R15-F1: 消息队列状态（推理期间发送的消息入队等待）
  const [pendingQueueCount, setPendingQueueCount] = useState(0);
  const pendingQueueCountRef = useRef(0);

  // 语音输入状态（Web Speech API）
  const [isListening, setIsListening] = useState(false);
  const speechRecognitionRef = useRef<any>(null);

  // 提示词优化状态
  const [isOptimizing, setIsOptimizing] = useState(false);

  // 右侧圆点导航当前高亮项：点击某圆点后高亮该项；随滚动实时更新；
  // 无点击或新增消息时默认高亮代表最新一轮（最后一个用户消息）的圆点。
  const [activeDot, setActiveDot] = useState(-1);

  const activeSession = sessions.find((s) => s.id === activeSessionId) || sessions[0] || {
    id: "empty",
    title: t("chat.empty_session"),
    displayItems: [],
    streamingAssistant: null,
    isLoading: false,
  };

  // 组件卸载时标记，防止异步回调 setState
  useEffect(() => {
    return () => { isMountedRef.current = false; };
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

        const up = await listen<{ queue_remaining: number }>("process-queued-message", (e) => {
          if (!active || !isMountedRef.current) return;
          // queue_remaining 是取出当前消息后剩余的数量
          const remaining = e.payload?.queue_remaining ?? 0;
          pendingQueueCountRef.current = remaining;
          setPendingQueueCount(remaining);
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

  // R15-F2: 会话消息刷新 — 利用之前未调用的 get_messages 命令，
  // 当前端显示与后端不同步时（如外部修改），允许用户手动刷新。
  const handleRefreshMessages = useCallback(async () => {
    try {
      const backendMessages = await invoke<Array<{
        role: string;
        content: string;
        tool_calls?: Array<{ id: string; name: string; arguments: string }>;
      }>>("get_messages");
      if (!isMountedRef.current) return;
      // 适配 SessionMessage 类型（get_messages 不返回 timestamp/model/tokensUsed，填默认值）
      const sessionMessages = backendMessages.map((m) => ({
        role: m.role,
        content: m.content,
        timestamp: new Date().toISOString(),
        model: null,
        tokensUsed: null,
        toolCalls: null,
      }));
      setSessions((prev) =>
        prev.map((s) =>
          s.id === activeSessionId
            ? {
                ...s,
                displayItems: displayItemsFromMessages(sessionMessages),
                isLoading: false,
                streamingAssistant: null,
              }
            : s
        )
      );
      toast("success", "已从后端刷新会话消息");
    } catch (e) {
      toast("error", `刷新消息失败: ${e}`);
    }
  }, [activeSessionId]);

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
      if (event.error === "not-allowed") {
        toast("error", "请允许浏览器使用麦克风权限");
      } else if (event.error !== "aborted" && event.error !== "no-speech") {
        toast("error", `语音识别错误: ${event.error}`);
      }
    };

    recognition.onend = () => {
      console.log("[VoiceInput] onend, 录音会话结束");
      setIsListening(false);
      speechRecognitionRef.current = null;
    };

    try {
      console.log("[VoiceInput] 调用 recognition.start()");
      recognition.start();
      speechRecognitionRef.current = recognition;
      setIsListening(true);
      console.log("[VoiceInput] 录音已启动, isListening=true");
    } catch (e) {
      console.error("[VoiceInput] recognition.start() 抛出异常:", e);
      toast("error", `启动语音识别失败: ${e}`);
    }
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
  const renderItems = useMemo<ChatDisplayItem[]>(() => {
    const sa = activeSession.streamingAssistant;
    if (sa && (sa.content || sa.reasoning)) {
      const item: ChatDisplayItem =
        sa.reasoning.trim().length > 0
          ? { type: "assistant", content: sa.content, reasoning: sa.reasoning }
          : { type: "assistant", content: sa.content };
      return [...activeSession.displayItems, item];
    }
    return activeSession.displayItems;
  }, [
    activeSession.displayItems,
    activeSession.streamingAssistant?.content,
    activeSession.streamingAssistant?.reasoning,
  ]);

  const streamingIdx =
    activeSession.streamingAssistant &&
    (activeSession.streamingAssistant.content || activeSession.streamingAssistant.reasoning)
      ? renderItems.length - 1
      : -1;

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

  // 用户消息轮次变化（新增/加载会话）时，默认高亮最新一轮（最后一个用户消息）的圆点。
  useEffect(() => {
    setActiveDot(Math.max(userMessagePositions.length - 1, -1));
  }, [userMessagePositions]);

  // 挂载时加载可用模型列表与默认模型
  useEffect(() => {
    const loadModels = async () => {
      // R12-F18: 使用 allSettled 避免单点失败导致模型列表与配置都无法加载
      const [modelsResult, cfgResult] = await Promise.allSettled([
        invoke<string[]>("list_available_models"),
        invoke<{ default_model?: string }>("get_config"),
      ]);
      if (!isMountedRef.current) return;
      const models = modelsResult.status === "fulfilled" ? modelsResult.value : [];
      const cfg = cfgResult.status === "fulfilled" ? cfgResult.value : {};
      if (modelsResult.status === "rejected") {
        console.error("加载模型列表失败:", modelsResult.reason);
      }
      if (cfgResult.status === "rejected") {
        console.error("加载配置失败:", cfgResult.reason);
      }
      setAvailableModels(models);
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
          await invoke("resume_session", { sessionId: session.id });
          if (latestLoadSessionIdRef.current !== session.id) return;
          if (!isMountedRef.current) return;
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

  // 独立处理 isRunning 变为 false 时的状态清理
  // 当 stopInference 被调用但后端未发出新事件时（如 abort 后无残余事件），
  // 上面的 useEffect 会因 events 无增长而早返回，导致 isLoading 永远为 true、spinner 永久旋转。
  // 此 effect 确保无论是否有新事件，isRunning=false 时都会清理 loading 状态。
  useEffect(() => {
    if (!agent.isRunning) {
      setSessions((prev) =>
        prev.map((session) =>
          session.isLoading
            ? { ...session, isLoading: false, streamingAssistant: null }
            : session
        )
      );
      runningSessionIdRef.current = null;
    }
  }, [agent.isRunning]);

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
          displayItems: [...session.displayItems, flushed],
          streamingAssistant: null,
        };
      })
    );
    agent.stopInference();
  }, [activeSessionId, agent]);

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
            ? { ...s, displayItems: [...s.displayItems, { type: "error" as const, content: msg }] }
            : s
        )
      );
    };

    // 正在运行时禁止发送，并在对话窗口显示提示
    if (agent.isRunning) {
      showErrorInChat("正在处理上一个请求，请稍候或点击停止按钮后再发送。");
      return;
    }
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

    // 捕获目标会话 ID，防止异步窗口内切换会话导致状态写入错误会话
    const targetSessionId = activeSessionId;
    const imagesToSend = pastedImages.map(({ media_type, data }) => ({ media_type, data }));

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
                displayItems: [...s.displayItems, { type: "error" as const, content: `${t("chat.send.failed")}: ${errMsg}` }],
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

  // 插入 @ 引用候选项到 textarea
  const insertRefCandidate = (candidate: RefCandidate) => {
    const cursorPos = textareaRef.current?.selectionStart ?? input.length;
    const detection = detectAtReference(input, cursorPos);
    if (!detection) return;
    const before = input.slice(0, detection.atPos);
    const after = input.slice(cursorPos);
    const next = before + candidate.insertText + after;
    setInput(next);
    setRefOpen(false);
    // 光标移到插入文本之后
    requestAnimationFrame(() => {
      if (textareaRef.current) {
        const pos = before.length + candidate.insertText.length;
        textareaRef.current.selectionStart = pos;
        textareaRef.current.selectionEnd = pos;
        textareaRef.current.focus();
      }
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

    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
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

  // 输入框自动调整高度
  const handleInputChange = (e: React.ChangeEvent<HTMLTextAreaElement>) => {
    const value = e.target.value;
    setInput(value);
    // R16-DEEP-033: 用户手动编辑时退出历史浏览模式
    historyNavIndexRef.current = -1;
    const textarea = e.target;
    textarea.style.height = "auto";
    const minHeight = 88;
    textarea.style.height = Math.min(Math.max(textarea.scrollHeight, minHeight), 150) + "px";

    // 斜杠命令补全
    if (value.startsWith("/")) {
      setRefOpen(false); // 互斥：斜杠命令打开时关闭 @ 引用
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
      // @ 引用补全检测
      const cursorPos = e.target.selectionStart ?? value.length;
      const detection = detectAtReference(value, cursorPos);
      if (!detection) {
        setRefOpen(false);
      } else if (detection.mode === "type") {
        // 类型选择模式：本地候选项
        const candidates = getTypeCandidates(detection.query).map((t) => ({
          label: t.label,
          detail: t.detail,
          insertText: `@${t.prefix}:`,
        }));
        setRefCandidates(candidates);
        setRefIndex(0);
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
          setRefOpen(filtered.length > 0);
        };
        loadFiles();
      } else if (detection.mode === "symbol") {
        // 符号模式：调用 search_symbols（依赖 CodeGraph）
        const q = detection.query;
        if (q.length === 0) {
          setRefOpen(false);
          return;
        }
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
          });
      }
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

  // 提交审批
  const handleApproval = useCallback(async (approved: boolean, approveAll?: boolean) => {
    try {
      await agent.submitApproval(approved, undefined, approveAll);
    } catch (e) {
      console.error("提交审批失败:", e);
      toast("error", `${t("chat.approval.failed")}: ${e}`);
    }
  }, [agent, t]);

  // ask_user 交互卡片：用户选择选项后作为消息发送，让 Agent 继续任务
  const handleAskUserAnswer = useCallback(async (callId: string, answer: string) => {
    const text = answer.trim();
    if (!text) return;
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

  // 接受文件修改：仅记录状态（修改已应用到磁盘）
  const handleAcceptToolCall = useCallback((callId: string) => {
    setToolCallDecisions((prev) => {
      const next = new Map(prev);
      next.set(callId, "accepted");
      return next;
    });
  }, []);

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
  }, [agent.isRunning, t, toolCallDecisions]);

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
      {/* R21：吸附于聊天窗口最上一行的「任务进度」折叠条 */}
      <TaskProgressBar agent={agent} />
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
      <div className="flex items-center border-b border-border overflow-x-auto">
        {sessions.map((session, tabIdx) => (
          <div
            key={session.id}
            className={`relative flex items-center gap-1.5 px-2.5 py-2 cursor-pointer border-r border-border ${
              session.id === activeSessionId
                ? "bg-surface text-text border-b-2 border-b-accent"
                : "text-text-secondary hover:bg-surface-hover"
            }`}
            aria-selected={session.id === activeSessionId}
            title={session.title}
            aria-label={session.title}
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
                    <span className="text-[10px] text-text-tertiary">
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
            ref={virtuosoRef}
            className="h-full"
            followOutput={(isAtBottom) => isAtBottom ? "smooth" : false}
            rangeChanged={({ startIndex }) => {
              // 随滚动实时更新高亮圆点：高亮当前视口顶部最近的一轮用户消息（其 index 最接近且不超过 startIndex）。
              // 滚到底部时该值即最新一轮，与"无点击默认高亮最新一轮"一致。
              let nearest = 0;
              userMessagePositions.forEach((p, idx) => {
                if (p.index <= startIndex) nearest = idx;
              });
              setActiveDot(userMessagePositions.length > 0 ? nearest : -1);
            }}
            data={renderItems}
            computeItemKey={(index, item) => getItemId(item as ChatDisplayItem, index)}
            itemContent={(index, item) => {
              const typedItem = item as ChatDisplayItem;
              const callId = typedItem.type === "tool_call" ? (typedItem.call_id || String(index)) : "";
              const decision = callId ? toolCallDecisions.get(callId) : undefined;
              return (
                <div className="px-3 py-1.5">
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
                      <span className="text-sm font-medium text-amber-500">
                        ⚠ {agent.interruptReason}
                      </span>
                    </div>
                  );
                }
                return activeSession.isLoading &&
                  !activeSession.streamingAssistant?.content &&
                  !activeSession.streamingAssistant?.reasoning ? (
                  <div className="px-3 py-2 flex items-start" role="status" aria-live="polite" aria-label={t("chat.thinking")}>
                    <div className="bg-surface-hover rounded-lg px-3 py-2 text-sm text-text-secondary flex items-center gap-2">
                      <span className="w-4 h-4 border-2 border-text-tertiary/30 border-t-text-secondary rounded-full animate-spin" />
                      <span>{t("chat.thinking")}</span>
                    </div>
                  </div>
                ) : null;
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
                  setActiveDot(i);
                  virtuosoRef.current?.scrollToIndex({ index: pos.index, align: "center" });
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
      </div>
      <div className="border-t border-border p-2">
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
        <div className="relative flex-1">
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
                    className={`px-1 rounded text-[10px] ${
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
              className="absolute bottom-full left-0 right-0 mb-1 max-h-48 overflow-auto bg-surface border border-border rounded shadow-lg z-50"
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
                  <span className="font-semibold truncate">{c.label}</span>
                  <span className={i === refIndex ? "text-white/70 truncate" : "text-text-tertiary truncate"}>
                    {c.detail}
                  </span>
                </div>
              ))}
            </div>
          )}
          <textarea
            ref={textareaRef}
            value={input}
            onChange={handleInputChange}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            placeholder={t("chat.input.placeholder")}
            rows={4}
            className="input w-full resize-none pb-9 min-h-[88px]"
          />
          {/* 底部工具栏：引用 / @ / 图片 / 模型选择 / 发送 */}
          <div className="absolute bottom-1.5 left-1.5 right-1.5 flex items-center justify-between">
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
                onClick={() => textareaRef.current?.focus()}
                className="p-1.5 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
                title="粘贴图片 (Ctrl+V)"
                aria-label="粘贴图片"
              >
                <FiImage className="w-4 h-4" />
              </button>
              {/* R15-F2: 刷新会话消息（从后端重新拉取，解决显示不同步问题） */}
              <button
                type="button"
                onClick={handleRefreshMessages}
                className="p-1.5 rounded text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
                title="从后端刷新会话消息"
                aria-label="刷新消息"
              >
                <FiRefreshCw className="w-4 h-4" />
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
                      className="fixed inset-0 z-40"
                      onClick={() => setModelDropdownOpen(false)}
                    />
                    {/* 向上弹出的模型列表 */}
                    <div className="absolute bottom-full left-0 mb-1 z-50 min-w-[200px] max-h-[240px] overflow-y-auto rounded-lg border border-border bg-surface shadow-lg">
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
                      {/* 实际模型列表 */}
                      {availableModels.map((model) => (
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
                              ? "text-accent font-medium"
                              : "text-text-secondary"
                          }`}
                        >
                          {model === selectedModel && <FiCheck className="w-3 h-3 flex-shrink-0" />}
                          <span className="truncate">{model}</span>
                        </button>
                      ))}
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
                    ? "text-red-500 bg-red-500/10 animate-pulse"
                    : "text-text-tertiary hover:text-text hover:bg-surface-hover"
                }`}
                title={isListening ? "停止语音输入" : "语音输入"}
                aria-label={isListening ? "停止语音输入" : "语音输入"}
              >
                <FiMic className="w-4 h-4" />
              </button>
              {/* 发送 / 停止按钮（右簇最右） */}
              {agent.isRunning ? (
                <button
                  onClick={handleStopInference}
                  className="btn-danger p-1.5"
                  title={t("chat.stop_generation")}
                  aria-label={t("chat.stop_generation")}
                >
                  <FiSquare className="w-4 h-4" />
                </button>
              ) : replay ? (
                <button
                  onClick={stopReplay}
                  className="btn-danger p-1.5"
                  title={t("chat.replay.stop_tooltip")}
                  aria-label={t("chat.replay.stop_tooltip")}
                >
                  <FiSquare className="w-4 h-4" />
                </button>
              ) : (
                <button
                  onClick={handleSend}
                  disabled={!input.trim() && pastedImages.length === 0}
                  className="btn-primary p-1.5"
                  title={!input.trim() && pastedImages.length === 0 ? t("chat.enter_message") : t("chat.send.tooltip")}
                  aria-label={!input.trim() && pastedImages.length === 0 ? t("chat.enter_message") : t("chat.send")}
                >
                  <FiSend className="w-4 h-4" />
                </button>
              )}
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
