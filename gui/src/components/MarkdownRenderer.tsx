import { isValidElement, memo, useEffect, useMemo, useRef, useState, type MouseEvent, type ReactNode } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { Prism as SyntaxHighlighter } from "react-syntax-highlighter";
import { oneDark, oneLight } from "react-syntax-highlighter/dist/esm/styles/prism";
import {
  FiDownload,
  FiLoader,
  FiAlertCircle,
  FiCheck,
  FiCopy,
  FiExternalLink,
} from "react-icons/fi";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "./Toast";
import { preprocessMarkdown, stripEmptyLinkRefs } from "../utils/summary";
import { useTheme } from "../hooks/useTheme";
import { MermaidDiagram } from "./MermaidDiagram";
import { useI18nOptional } from "../i18n";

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

/// Markdown 中的 Git 链接旁显示「安装此 skill」按钮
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

  const handleInstall = async (e: MouseEvent) => {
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

/// 判断列表项是否为 GFM 任务列表项（首个子元素是 checkbox input）
function isTaskListItem(children: ReactNode): boolean {
  const first = Array.isArray(children) ? children[0] : children;
  return (
    isValidElement(first) &&
    (first.props as { type?: string } | undefined)?.type === "checkbox"
  );
}

/// 从 hast 节点里递归取出纯文本（用于 Prism 高亮后代码块的原样复制）。
/// 高亮子节点是 `<span class="token">` 嵌套，直接读 children 拿不到字符串，
/// 必须递归到做高亮的原始文本，否则复制出来是空串或丢字。
function hastToText(node: unknown): string {
  if (!node || typeof node !== "object") return "";
  const n = node as { type?: string; value?: string; children?: unknown[] };
  if (n.type === "text") return n.value ?? "";
  if (!Array.isArray(n.children)) return "";
  return n.children.map(hastToText).join("");
}

/// 围栏代码块原文：Markdown 的围栏内容天然以换行结尾，直接复制会在剪贴板里多出
/// 一个空行；去掉尾部的这一处换行，粘贴到新会话开头时不多空一行。
export function extractFencedCodeText(node: unknown): string {
  return hastToText(node).replace(/\n$/, "");
}

/// mermaid 围栏：它的 `<pre><code class="language-mermaid">` 由 MermaidDiagram
/// 渲染成图，不能再套「代码卡片 + 复制按钮」（复制一段 mermaid 源码没有意义，
/// 也会把图表框进一个空卡片）。
function isMermaidPre(node: unknown): boolean {
  const first = (node as { children?: unknown[] } | undefined)?.children?.[0] as
    | { tagName?: string; properties?: { className?: unknown } }
    | undefined;
  if (!first || first.tagName !== "code") return false;
  const cls = first.properties?.className;
  const classes = Array.isArray(cls) ? cls.join(" ") : String(cls ?? "");
  return classes.includes("language-mermaid");
}

/// 代码卡片左下角的复制条（位于卡片边框**外部**、下方紧跟的 `---` 分隔线之上）。
///
/// 需求来源：聊天里像「新会话交接提示词」这种整段交给用户复制的 Markdown 卡片，
/// 原文只能靠鼠标拖选，长文本极难复制干净。这里给每个代码卡片补一个一键复制按钮，
/// 复制的内容是**未做任何高亮包装的原始代码文本**（不是 DOM 里 token 拼接的 HTML）。
const CodeCardCopyBar = memo(function CodeCardCopyBar({ text }: { text: string }) {
  const { t } = useI18nOptional();
  const [copied, setCopied] = useState(false);
  const resetTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (resetTimerRef.current) clearTimeout(resetTimerRef.current);
    };
  }, []);

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      toast("success", t("chat.code.copy.success"));
      if (resetTimerRef.current) clearTimeout(resetTimerRef.current);
      resetTimerRef.current = setTimeout(() => setCopied(false), 1500);
    } catch {
      toast("error", t("chat.code.copy.failed"), 3000);
    }
  };

  return (
    <div className="md-code-card-bar select-none" data-testid="md-code-card-bar">
      <button
        type="button"
        onClick={handleCopy}
        title={t("chat.code.copy.tooltip")}
        aria-label={t("chat.code.copy.tooltip")}
        className="md-code-card-copy"
      >
        {copied ? <FiCheck className="w-3 h-3" /> : <FiCopy className="w-3 h-3" />}
        <span>{copied ? t("chat.code.copy.done") : t("chat.code.copy")}</span>
      </button>
    </div>
  );
});

export interface MarkdownRendererProps {
  content: string;
  /** 对 AI 输出做格式修复（标题空格/中文序号/断行），聊天消息用 true，文件预览用 false */
  preprocess?: boolean;
  /** 在 Git 仓库链接旁渲染「安装 skill」按钮（聊天场景） */
  enableSkillInstall?: boolean;
  /** 附加到渲染容器的外层类名 */
  className?: string;
  /**
   * 流式输出中：启用渲染降频（约 20fps 节拍，避免每个 token 都对全量累积文本
   * 做一次 preprocess + remark 解析 + Prism 全量高亮导致单帧超 16ms、贴底跟随
   * 一卡一卡）与流式排版稳定（text-wrap:auto 防整段重新断行、尾块 margin 归零
   * 防光标尾行高度跳变）。结束当帧自动同步完整内容，无尾差。
   */
  streaming?: boolean;
}

/// 流式渲染节拍（ms）：20fps。人眼阅读打字机输出足够顺滑，而 parse/高亮预算
/// 相对 60fps 降到 1/3，显著减少长输出时的主线程占用与画面抖动。
const STREAMING_RENDER_INTERVAL_MS = 50;

/// 统一 Markdown 渲染组件：GFM（表格/任务列表/删除线）+ 代码高亮 + Mermaid + 列表徽标。
/// 聊天消息（ChatPanel）与 Markdown 文件预览（Editor FilePreview）共用，
/// 保证两处渲染质量一致（此前文件预览用裸 ReactMarkdown，表格等 GFM 语法完全不支持）。
export const MarkdownRenderer = memo(function MarkdownRenderer({
  content,
  preprocess = false,
  enableSkillInstall = false,
  className = "",
  streaming = false,
}: MarkdownRendererProps) {
  const { isDark } = useTheme();

  // 流式降频：content prop 以约 60fps 变化，最新值先存 ref，仅在节拍点同步到
  // state 触发真正的解析渲染；非流式直接渲染 content，零延迟。
  const latestContentRef = useRef(content);
  latestContentRef.current = content;
  const [renderedContent, setRenderedContent] = useState(content);
  useEffect(() => {
    if (!streaming) {
      // 流式结束（或普通场景）：当帧立即同步完整内容，不留尾差
      setRenderedContent(latestContentRef.current);
      return;
    }
    const timer = setTimeout(() => {
      setRenderedContent(latestContentRef.current);
    }, STREAMING_RENDER_INTERVAL_MS);
    return () => clearTimeout(timer);
  }, [content, streaming]);

  const effectiveContent = streaming ? renderedContent : content;
  const processed = useMemo(() => {
    // 先清洗模型退化输出的空链接引用伪语法（`[](file_path:)` 等）与 U+FFFC 占位符，
    // 再对 AI 输出做格式修复（标题空格/中文序号/断行）。文件预览同样清洗，
    // 保证聊天与预览渲染一致且不产生空 <a> 占位。
    const cleaned = stripEmptyLinkRefs(effectiveContent);
    return preprocess ? preprocessMarkdown(cleaned) : cleaned;
  }, [effectiveContent, preprocess]);

  // components 映射 memo 化：仅在主题/skill 开关变化时重建。流式每帧 re-render
  // 时引用稳定，配合 MarkdownBody 的 memo 让 react-markdown 整棵子树跳过重渲染。
  const markdownComponents = useMemo<Components>(
    () => ({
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
      li({ children, ...props }) {
        // GFM 任务列表项（children 首元素是 checkbox）：去掉圆点/编号徽标
        const taskCls = isTaskListItem(children) ? " md-task-item" : "";
        return (
          <li className={`md-list-li${taskCls}`} {...props}>
            {children}
          </li>
        );
      },
      // Markdown 表格：细边框 + 交替行色 + 横向滚动（宽表不撑破布局）
      table({ children, ...props }) {
        return (
          <div className="overflow-x-auto">
            <table className="md-table" {...props}>{children}</table>
          </div>
        );
      },
      // 代码围栏卡片：默认的 `<pre><code>` 外面包一层「卡片 + 卡片外复制条」。
      //
      // 结构（对应需求里的「卡片边框外部、分隔线上面」）：
      //   <div class="md-code-card">              ← 卡片本体（仍是 .prose pre 的背景/边框/圆角）
      //     <pre class="md-code-card-pre">…</pre>  ← 原样渲染 react-markdown/SyntaxHighlighter
      //     <div class="md-code-card-bar">…</div> ← 卡片下边框之外、靠左的复制条（左下角）
      //   </div>
      //
      // 复制条是 pre 的兄弟元素、排在它后面，因此天然落在卡片边框外部；
      // 它只占原正文中那段行距（`margin: 2px 0 0`），不会挤压代码区，
      // 下方紧跟的 `---` 分隔线仍在它下面。流式输出中不渲染（内容还在变，
      // 复制半截没有意义，也避免每帧给每个代码块重建按钮）。
      pre({ node, children, ...props }) {
        // mermaid：保留原 `pre`（MermaidDiagram 渲染 readiness/错误态时用得到），
        // 不追加复制条，也不包卡片。
        if (isMermaidPre(node)) {
          return <pre {...props}>{children}</pre>;
        }
        return (
          <div className="md-code-card">
            <pre className="md-code-card-pre" {...props}>{children}</pre>
            {streaming ? null : <CodeCardCopyBar text={extractFencedCodeText(node)} />}
          </div>
        );
      },
      // 链接：Git 仓库链接旁渲染「安装 skill」按钮（聊天场景）
      a({ href, children, ...props }) {
        const gitUrl = href ? extractGitRepoUrl(href) : null;
        if (gitUrl && enableSkillInstall) {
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
    }),
    [isDark, enableSkillInstall, streaming]
  );

  return (
    <div
      className={`prose prose-invert prose-sm max-w-none
        font-light leading-[1.7]
        [&_p]:my-2.5 [&_p]:leading-[1.7]
        [&_ul]:my-2.5 [&_ol]:my-2.5
        [&_li]:my-1 [&_li]:leading-[1.6]
        [&_h1]:mt-4 [&_h1]:mb-2 [&_h1]:font-normal [&_h1]:text-lg
        [&_h2]:mt-3.5 [&_h2]:mb-2 [&_h2]:font-normal [&_h2]:text-base
        [&_h3]:mt-3 [&_h3]:mb-1.5 [&_h3]:font-medium [&_h3]:text-base
        [&_pre]:my-3 [&_pre]:rounded-lg
        [&_code]:font-light
        [&_blockquote]:my-3 [&_blockquote]:leading-[1.7] [&_blockquote]:border-l-2 [&_blockquote]:border-accent/40 [&_blockquote]:pl-3 [&_blockquote]:text-text-secondary
        [&_a]:text-accent [&_a]:no-underline hover:[&_a]:underline
        [&_hr]:my-4 [&_hr]:border-border
        ${streaming ? "md-streaming" : ""}
        ${className}
      `}
    >
      <style>{`
        /* 中文排版：text-wrap: pretty 减少孤字/孤行；CJK 保持默认按字符断行（keep-all 会因中文无空格而溢出） */
        .prose { text-wrap: pretty; overflow-wrap: break-word; }
        /* 流式输出：pretty 会在每次文本变化时重新平衡整段断行点，已输出的前行
           也随之水平/垂直重排，表现为整区闪烁抖动；流式期间退回 auto，结束后
           再恢复 pretty。最后一个块的 margin-bottom 归零，尾部间距交给固定的
           光标行，避免末块在 p/ul/pre/标题间切换时尾部高度跳变。 */
        .prose.md-streaming { text-wrap: auto; }
        .prose.md-streaming > :last-child { margin-bottom: 0; }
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
        /* GFM 任务列表：去掉圆点/编号，checkbox 与文本对齐 */
        .md-dot-list > .md-list-li.md-task-item { padding-left: 0.25rem; }
        .md-dot-list > .md-list-li.md-task-item::before { content: none; }
        .md-step-list > .md-list-li.md-task-item { padding-left: 0.25rem; }
        .md-step-list > .md-list-li.md-task-item::before { content: none; }
        .md-list-li.md-task-item input[type="checkbox"] {
          width: 0.875rem; height: 0.875rem; margin-right: 0.5rem;
          vertical-align: middle; accent-color: var(--accent);
        }
        /* Markdown 表格：细边框 + 交替行色；长单元格内容自动换行避免撑破 */
        .md-table { border-collapse: collapse; width: 100%; margin: 0.75rem 0; font-size: 0.8125rem; }
        .md-table th, .md-table td {
          border: 1px solid var(--border); padding: 0.4rem 0.6rem; text-align: left;
          overflow-wrap: anywhere;
        }
        .md-table th {
          font-weight: 500; background: var(--surface-hover);
          white-space: nowrap;
        }
        .md-table tbody tr:nth-child(even) { background: var(--surface-hover); }
        .md-table tbody tr:nth-child(odd) { background: transparent; }
        /* 图片：圆角 + 边框，限制在容器内 */
        .prose img { border-radius: 0.5rem; border: 1px solid var(--border); max-width: 100%; margin: 0.5rem 0; }
      `}</style>
      <MarkdownBody processed={processed} components={markdownComponents} />
    </div>
  );
});

/// remark 插件数组必须是模块级稳定引用：react-markdown v9 在 useEffect 中
/// 异步解析，依赖数组包含 remarkPlugins，内联 `[remarkGfm]` 每次渲染都是新
/// 引用，会让流式期间每帧（~60fps）都重跑一次全量 parse。
const REMARK_PLUGINS = [remarkGfm];

/// memo 隔离的 Markdown 正文：流式时外层 MarkdownRenderer 仍随 token 每帧
/// re-render（做 50ms 节拍判定），但 processed/components 未到节拍点时引用
/// 不变，memo 直接跳过，react-markdown 的解析、整树 post 转换与代码块 Prism
/// 高亮全部只在节拍点（~20fps）执行，消除单帧超 16ms 引起的跟随卡顿/抖动。
const MarkdownBody = memo(function MarkdownBody({
  processed,
  components,
}: {
  processed: string;
  components: Components;
}) {
  return (
    <ReactMarkdown remarkPlugins={REMARK_PLUGINS} components={components}>
      {processed}
    </ReactMarkdown>
  );
});
