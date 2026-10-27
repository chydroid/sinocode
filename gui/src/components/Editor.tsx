import { useState, useEffect, useCallback, useRef, useMemo, lazy, Suspense } from "react";
import Editor, { DiffEditor, OnMount, Monaco } from "@monaco-editor/react";
import type { editor, IRange } from "monaco-editor";

// 注意：Monaco Loader 配置已在 main.tsx 中全局完成（loader.config({ monaco })），
// 此处不再重复调用，避免潜在冲突。
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FiX, FiCircle, FiCode, FiCheck, FiXCircle, FiFolder, FiSearch, FiTerminal, FiZap, FiInfo, FiChevronRight, FiChevronLeft, FiColumns, FiAlignJustify, FiPlus, FiMinus, FiEye, FiSave, FiLock, FiUnlock, FiLink } from "react-icons/fi";
import { toast } from "./Toast";
import { ConfirmDialog } from "./ConfirmDialog";
import { useInlineCompletion } from "../hooks/useInlineCompletion";
import { useTheme } from "../hooks/useTheme";
import { accessibleClick } from "../utils/a11y";
import { InlineEditInput, InlineEditDiff } from "./InlineEditInput";
import { MarkdownRenderer } from "./MarkdownRenderer";
import ReferencesWidget, { type ReferenceItem } from "./ReferencesWidget";
import type { DiagnosticItem } from "./ProblemsPanel";
import { sortTabsForDisplay } from "../utils/editorTabs";

// R-v1.0.384：PluginManager/MemoryPanel/GitPanel/AgentViewPanel
// 已被 Layout.tsx 静态导入，这里再 lazy() 不会产生独立 chunk（vite 构建告警），
// 改为直接静态导入；仅保留真正可延迟的面板为懒加载。
import PluginManager from "./PluginManager";
import MemoryPanel from "./MemoryPanel";
import GitPanel from "./GitPanel";
import AgentViewPanel from "./AgentViewPanel";
import TaskGraphPanel from "./TaskGraphPanel";
import ToastHistory from "./ToastHistory";
const ToolBrowser = lazy(() => import("./ToolBrowser"));
const Settings = lazy(() => import("./Settings"));
const SessionHistory = lazy(() => import("./SessionHistory"));

// 标签页类型（"image" 为图片预览 Tab，渲染 <img> 而非编辑器/二进制文本）
type TabType = "file" | "tool" | "image";

// 打开的标签页
interface Tab {
  // 文件 Tab 的 path（文件路径）或工具 Tab 的唯一标识
  path: string;
  name: string;
  content: string;
  originalContent: string;
  language: string;
  diffOriginalContent?: string;  // AI 修改前的原始内容（用于 diff 预览）
  isDiffMode?: boolean;          // 是否处于 diff 模式
  isPinned?: boolean;            // 是否固定（固定标签排在左侧，不参与批量关闭）
  // 新增：Tab 类型（默认 "file"，工具 Tab 为 "tool"）
  tabType?: TabType;
  // 工具 Tab 的组件名（如 "PluginManager", "MemoryPanel", "TaskTree", "GitPanel", "AgentView"）
  toolComponent?: string;
  // 工具 Tab 的图标
  toolIcon?: string;
  // 图片预览 Tab 的 data URL（tabType === "image" 时使用）
  imageUrl?: string;
}

// 资源管理器中双击文件时的打开策略：
// - 图片  → GUI 内图片预览（避免二进制乱码）
// - 二进制文档 → 调用系统默认应用打开（Word/Excel/PPT/PDF/压缩包/音视频/可执行 等）
// - 其余文本/代码 → 在编辑器打开
const IMAGE_EXTS = new Set([
  "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tiff", "tif", "svg",
]);
const SYSTEM_OPEN_EXTS = new Set([
  // Office / 文档
  "doc", "docx", "xls", "xlsx", "ppt", "pptx", "pdf", "rtf",
  // 压缩包
  "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz",
  // 音频
  "mp3", "wav", "flac", "ogg", "aac", "m4a",
  // 视频
  "mp4", "mkv", "mov", "avi", "webm", "flv", "wmv",
  // 可执行 / 系统
  "exe", "msi", "dll", "iso", "apk",
]);

// 标签页右键菜单项
interface TabContextMenuItem {
  label?: string;
  icon?: React.ReactNode;
  onClick?: () => void;
  danger?: boolean;
  separator?: boolean;
  disabled?: boolean;
}

// 根据文件名推断 Monaco 语言（支持扩展名和常见点文件）
function detectLanguage(filename: string): string {
  const lower = filename.toLowerCase();
  const lastDot = filename.lastIndexOf(".");
  const ext = lastDot >= 0 ? filename.slice(lastDot + 1).toLowerCase() : "";

  // ── 组合扩展名 / 固定文件名特判（优先级最高）──
  // Kotlin DSL 的 Gradle（.gradle.kts）用 Kotlin 高亮；Groovy DSL 的 .gradle 用自定义 groovy tokenizer
  if (lower.endsWith(".gradle.kts")) return "kotlin";
  if (lower.endsWith(".gradle")) return "groovy";
  if (lower.endsWith(".kts")) return "kotlin";
  if (lower.endsWith(".blade.php")) return "php";
  if (lower.endsWith(".d.ts")) return "typescript";

  // 无扩展名 / 固定文件名
  if (lower === "dockerfile") return "dockerfile";
  if (lower === "makefile" || lower === "gnumakefile" || lower === "gmakefile") return "makefile";
  if (lower === "cmakelists.txt") return "cmake";
  if (lower === "gemfile" || lower === "rakefile" || lower === "podfile") return "ruby";
  if (lower === "pubspec.yaml" || lower === "pubspec.yml" || lower === "pubspec.lock") return "yaml";
  if (lower === "nginx.conf" || lower.endsWith(".nginx.conf")) return "nginx";

  // 常见点文件：Monaco 原生 ini 可识别 # 和 // 注释，用作各类配置文件近似高亮
  const dotfileLangMap: Record<string, string> = {
    ".gitignore": "ini",
    ".gitattributes": "ini",
    ".dockerignore": "ini",
    ".npmignore": "ini",
    ".eslintignore": "ini",
    ".prettierignore": "ini",
    ".editorconfig": "ini",
    ".gitmodules": "ini",
    ".env": "ini",
    ".env.local": "ini",
    ".env.example": "ini",
    ".env.development": "ini",
    ".env.production": "ini",
    ".properties": "ini",
  };
  if (dotfileLangMap[lower]) return dotfileLangMap[lower];

  // ── 扩展名 → Monaco 语言 ID 映射表 ──
  // 三类来源：(A) Monaco basic-languages 原生；(B) main.tsx 用 Monarch 自定义注册；(C) 近似回退
  const langMap: Record<string, string> = {
    // ── 核心编程语言（A）──
    rs: "rust",
    go: "go",
    java: "java",
    kt: "kotlin",
    py: "python",
    ts: "typescript", tsx: "typescriptreact", mts: "typescript", cts: "typescript",
    js: "javascript", jsx: "javascriptreact", mjs: "javascript", cjs: "javascript",
    c: "cpp", h: "cpp", cpp: "cpp", cxx: "cpp", cc: "cpp", hpp: "cpp", hh: "cpp", hxx: "cpp",
    cs: "csharp", csx: "csharp",
    rb: "ruby",
    php: "php", php4: "php", php5: "php", phtml: "php",
    swift: "swift",
    scala: "scala", sc: "scala",
    dart: "dart",
    elixir: "elixir", ex: "elixir", exs: "elixir",
    clj: "clojure", cljs: "clojure", cljc: "clojure",
    fsharp: "fsharp", fs: "fsharp", fsx: "fsharp", fsi: "fsharp",
    pascal: "pascal", pas: "pascal", p: "pascal", pp: "pascal",
    vb: "vb",
    lua: "lua",
    perl: "perl", pl: "perl", pm: "perl",
    r: "r",
    m: "objective-c", mm: "objective-c",
    cypher: "cypher",
    sol: "sol",

    // ── 脚本（A）──
    sh: "shell", bash: "shell", zsh: "shell",
    ps1: "powershell", psm1: "powershell", psd1: "powershell",
    bat: "bat", cmd: "bat",

    // ── 标记 / 样式 / 配置（A）──
    json: "json",
    yaml: "yaml", yml: "yaml",
    md: "markdown", markdown: "markdown", mdx: "mdx",
    html: "html", htm: "html", mdoc: "html",
    xml: "xml",
    cshtml: "razor",
    css: "css", scss: "scss", less: "less",
    graphql: "graphql", gql: "graphql",
    proto: "proto",
    dockerfile: "dockerfile",
    systemverilog: "systemverilog", sv: "systemverilog",
    verilog: "verilog", v: "verilog",

    // ── 基础 ini 配置（A）──
    ini: "ini", properties: "ini", cfg: "ini", conf: "ini",
    toml: "ini", gitconfig: "ini", gitattributes: "ini", editorconfig: "ini",

    // ── 模板语言（A）──
    handlebars: "handlebars", hbs: "handlebars",
    pug: "pug", jade: "pug",
    twig: "twig",
    liquid: "liquid",

    // ── 数据库（A）──
    sql: "sql", pgsql: "sql", mysql: "sql",

    // ── 文档（A）──
    rst: "restructuredtext",

    // ── B：Monaco 不原生支持，但 main.tsx 注册了 Monarch tokenizer ──
    // Groovy / Gradle DSL（Groovy tokenizer 同时覆盖 .gradle 文件）
    groovy: "groovy", gvy: "groovy",
    // 构建系统
    makefile: "makefile", mk: "makefile",
    cmake: "cmake", cmm: "cmake",
    // Zig 系统语言
    zig: "zig",
    // Nginx 配置
    nginx: "nginx",

    // ── C：近似回退 ──
    cu: "cpp", cuh: "cpp",          // CUDA 以 C++ 高亮
    vue: "html", svelte: "html",   // 单文件组件以 HTML 近似
  };

  if (ext && langMap[ext]) return langMap[ext];

  // 末位回退（组合扩展名已在上层处理）
  if (ext === "kts") return "kotlin";
  if (ext === "gradle") return "groovy";

  return "plaintext";
}

// 判断文件语言是否支持预览（HTML / Markdown）
function isPreviewable(language: string): boolean {
  return language === "markdown" || language === "html";
}

// 文件预览组件：Markdown 渲染 / HTML iframe 预览
function FilePreview({
  language,
  content,
  name,
  htmlPreviewUrl,
}: {
  language: string;
  content: string;
  name: string;
  htmlPreviewUrl: string | null;
}) {
  if (language === "markdown") {
    // 共享完整渲染管线（GFM 表格/任务列表/删除线 + 代码高亮 + Mermaid + 列表徽标），
    // 与聊天消息渲染质量一致；文件是真实 Markdown，不做 AI 输出格式修复（preprocess=false）
    return (
      <div className="h-full overflow-auto bg-surface px-6 py-4">
        <MarkdownRenderer content={content} />
      </div>
    );
  }
  // HTML：优先使用临时 http 服务器预览（JS/CSS 相对引用可正常加载），失败时降级为 srcDoc
  if (htmlPreviewUrl) {
    const encodedName = encodeURIComponent(name);
    return (
      <iframe
        title={`预览 ${name}`}
        src={`${htmlPreviewUrl}/${encodedName}`}
        sandbox="allow-scripts allow-modals allow-forms allow-popups allow-same-origin"
        className="w-full h-full bg-white"
      />
    );
  }
  // 降级：在沙箱 iframe 中渲染，限制脚本权限
  return (
    <iframe
      title={`预览 ${name}`}
      srcDoc={content}
      sandbox="allow-scripts allow-modals allow-forms allow-popups allow-same-origin"
      className="w-full h-full bg-white"
    />
  );
}

// 将本地文件路径转换为 Monaco 可用的 model URI
function toModelUri(path: string): string {
  let normalized = path.replace(/\\/g, "/");
  // 去除 Windows canonicalize 产生的 UNC/verbatim 前缀（如 \\?\E:\develop\... -> //?/E:/develop/...）
  if (normalized.startsWith("//?/")) {
    normalized = normalized.slice(4);
  }
  // 去除前导斜杠，避免 URI 中出现多余斜杠
  normalized = normalized.replace(/^\/+/, "");
  // 使用 inmemory:// scheme，避免 Monaco 把路径当作 file:// 资源去加载。
  // 在 Tauri WebView 中，file:// URI 可能触发安全限制或导致 model 无法 attach，
  // 从而编辑器一直显示 loading...。inmemory URI 仅作为 model 的唯一标识。
  return `inmemory://sinocode/${encodeURI(normalized)}`;
}

// 判断当前光标位置是否应该触发补全
function shouldTriggerCompletion(
  model: { getLineContent: (line: number) => string },
  lineNumber: number,
  column: number
): boolean {
  const lineContent = model.getLineContent(lineNumber);
  const textBeforeCursor = lineContent.substring(0, column - 1);
  const textAfterCursor = lineContent.substring(column - 1);

  // 空行不触发
  if (lineContent.trim().length === 0) return false;

  // 行末尾才触发（光标后只有空白）
  if (textAfterCursor.trim().length > 0) return false;

  // 注释行不触发
  const trimmed = lineContent.trimStart();
  if (trimmed.startsWith("//") || trimmed.startsWith("#") || trimmed.startsWith("/*")) return false;

  // 字符串内不触发（简单判断：引号数量为奇数）
  const singleQuotes = (textBeforeCursor.match(/'/g) || []).length;
  const doubleQuotes = (textBeforeCursor.match(/"/g) || []).length;
  if (singleQuotes % 2 !== 0 || doubleQuotes % 2 !== 0) return false;

  return true;
}

// 需要触发 diff 预览的编辑工具集合
const EDIT_TOOLS = new Set([
  "write_file",
  "edit_file",
  "multi_edit",
  "multi_file_edit",
  "hash_edit",
  "syntax_aware_edit",
  "insert_at_line",
  "replace_lines",
]);

// 文件操作工具集合（显示操作摘要通知，而非内容 diff）
const FILE_OP_TOOLS = new Set([
  "delete_file",
  "move_file",
  "copy_file",
  "create_directory",
]);

// 从工具参数中提取文件路径（支持单文件和多文件编辑）
// 导出供 ChatPanel 的多文件 diff 摘要使用
export function extractFilePaths(args: unknown): string[] {
  let obj: Record<string, unknown>;
  if (typeof args === "string") {
    try {
      obj = JSON.parse(args);
    } catch {
      return [];
    }
  } else if (args && typeof args === "object") {
    obj = args as Record<string, unknown>;
  } else {
    return [];
  }

  // Case 1: 顶层 file_path 或 path（write_file/edit_file/multi_edit 等）
  const singlePath = (obj.file_path as string) || (obj.path as string);
  if (singlePath) return [singlePath];

  // Case 2: edits 数组（multi_file_edit，每个 edit 有独立 file_path）
  if (Array.isArray(obj.edits)) {
    const paths = obj.edits
      .map((e: Record<string, unknown>) => (e?.file_path as string) || (e?.path as string))
      .filter((p): p is string => typeof p === "string");
    if (paths.length > 0) return [...new Set(paths)]; // 去重
  }

  // Case 3: source/destination（move_file/copy_file 使用此参数格式）
  const source = obj.source as string | undefined;
  const destination = obj.destination as string | undefined;
  if (source || destination) {
    return [source, destination].filter((p): p is string => typeof p === "string");
  }

  return [];
}

// 计算 diff 统计：新增行数和删除行数（LCS 行级 diff，O(n*m) 时间 / O(min(n,m)) 空间）
//
// v1.0.468 修复：原实现用「多重集合差集」（Map 计数）近似统计增删行，对**行尾符**
// 敏感：源文件是 CRLF、编辑器落盘成 LF 时，每行末尾多出的 `\r` 让集合里每一条
// 都判为「不同」，7000+ 行的 CHANGELOG 局部改动 50 行也会报成 +7000/-7000。
// 改为真正的 LCS（最长公共子序列）行级 diff：先归一化行尾符，再用 DP 求 LCS 长度，
// 新增 = |modified| - |LCS|、删除 = |original| - |LCS|，语义与 git 行级 diff 一致。
function computeDiffStats(original: string, modified: string): { additions: number; deletions: number } {
  if (!original && !modified) return { additions: 0, deletions: 0 };
  if (!original) return { additions: modified.split("\n").length, deletions: 0 };
  if (!modified) return { additions: 0, deletions: original.split("\n").length };

  // 归一化行尾符：CRLF / 孤立 CR 一律转 LF，避免行身份因换行符不同而误判
  const norm = (s: string) => s.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
  const origLines = norm(original).split("\n");
  const modLines = norm(modified).split("\n");

  // 超大文件（>4000 行）回退到归一化后的集合差集，避免 O(n*m) DP 阻塞 UI；
  // 归一化已消除行尾符差异，集合差集在常规编辑场景下与 LCS 结果一致。
  if (origLines.length > 4000 || modLines.length > 4000) {
    const origSet = new Map<string, number>();
    for (const line of origLines) {
      origSet.set(line, (origSet.get(line) || 0) + 1);
    }
    const modSet = new Map<string, number>();
    for (const line of modLines) {
      modSet.set(line, (modSet.get(line) || 0) + 1);
    }
    let additions = 0;
    let deletions = 0;
    for (const [line, count] of modSet) {
      const origCount = origSet.get(line) || 0;
      if (count > origCount) additions += count - origCount;
    }
    for (const [line, count] of origSet) {
      const modCount = modSet.get(line) || 0;
      if (count > modCount) deletions += count - modCount;
    }
    return { additions, deletions };
  }

  const lcs = longestCommonSubsequenceLength(origLines, modLines);
  return {
    additions: modLines.length - lcs,
    deletions: origLines.length - lcs,
  };
}

/**
 * 求两个字符串数组的最长公共子序列长度（LCS）
 * 使用滚动数组 DP，O(n*m) 时间、O(min(n,m)) 空间
 */
function longestCommonSubsequenceLength(a: string[], b: string[]): number {
  // 让 a 为较长者，保证内层 DP 数组长度为 min(n,m)+1
  if (a.length < b.length) return longestCommonSubsequenceLength(b, a);

  let prev = new Array<number>(b.length + 1).fill(0);
  for (let i = 1; i <= a.length; i++) {
    const curr = new Array<number>(b.length + 1).fill(0);
    const aLine = a[i - 1];
    for (let j = 1; j <= b.length; j++) {
      if (aLine === b[j - 1]) {
        curr[j] = prev[j - 1] + 1;
      } else {
        curr[j] = prev[j] > curr[j - 1] ? prev[j] : curr[j - 1];
      }
    }
    prev = curr;
  }
  return prev[b.length];
}

export default function EditorPanel() {
  const [tabs, setTabs] = useState<Tab[]>([]);
  const [activeTab, setActiveTab] = useState<string | null>(null);
  // 待关闭确认的标签页路径数组（用于弹窗确认未保存修改后再关闭，支持批量）
  const [pendingClosePaths, setPendingClosePaths] = useState<string[] | null>(null);
  // 标签页右键菜单状态
  const [tabContextMenu, setTabContextMenu] = useState<{ x: number; y: number; path: string } | null>(null);
  const editorRef = useRef<Parameters<OnMount>[0] | null>(null);
  const monacoRef = useRef<Monaco | null>(null);
  const providerRef = useRef<ReturnType<Monaco["languages"]["registerInlineCompletionsProvider"]> | null>(null);
  // 跟踪待处理的 diff 操作：call_id -> [{ filePath, originalContent }]（支持多文件编辑）
  const pendingDiffs = useRef<Map<string, Array<{ filePath: string; originalContent: string }>>>(new Map());
  // 使用 ref 持有最新 tabs，避免事件监听器频繁重建
  const tabsRef = useRef<Tab[]>([]);
  const activeTabRef = useRef<string | null>(null);

  // 工具 Tab 激活态上抛：工具面板已迁入 Editor Tab（handleOpenToolTab 不再设置
  // Layout 的 rightPanel），TitleBar 按钮原先读 rightPanel 得到的永远是 false，
  // 导致 5 个按钮永不亮起、aria-pressed 恒 false。这里把真实激活态广播出去。
  const notifyActiveToolTab = (path: string | null) => {
    window.dispatchEvent(
      new CustomEvent("active-tool-tab-change", { detail: { path } })
    );
  };
  const isSavingRef = useRef(false);
  const { requestCompletionDirect, dismissCompletion } =
    useInlineCompletion();
  const { isDark, isHighContrast } = useTheme();
  // 编辑器字号状态（支持 Ctrl+= / Ctrl+- / Ctrl+0 缩放）
  const [fontSize, setFontSize] = useState(14);
  // Diff 视图模式：split（分屏对比）或 inline（内联 +/- 标记）
  const [diffViewMode, setDiffViewMode] = useState<"split" | "inline">("split");
  // 光标位置（用于面包屑栏显示）
  const [cursorPosition, setCursorPosition] = useState<{ line: number; column: number }>({ line: 1, column: 1 });
  // Ctrl+K 内联编辑状态
  const [inlineEdit, setInlineEdit] = useState<{
    mode: "idle" | "input" | "diff";
    position: { top: number; left: number };
    loading: boolean;
    originalText: string;
    modifiedText: string;
    range: IRange | null;
  }>({ mode: "idle", position: { top: 0, left: 0 }, loading: false, originalText: "", modifiedText: "", range: null });
  // Shift+F12 引用列表状态
  const [refsWidget, setRefsWidget] = useState<{
    open: boolean;
    position: { top: number; left: number };
    references: ReferenceItem[];
  }>({ open: false, position: { top: 0, left: 0 }, references: [] });
  // 诊断列表（保存后更新，同时通过事件发送给 Layout 的 ProblemsPanel）
  const [, setDiagnostics] = useState<DiagnosticItem[]>([]);
  // HTML/Markdown 预览模式开关
  const [previewMode, setPreviewMode] = useState(false);
  // Python 运行输出面板（null=关闭）
  const [runOutput, setRunOutput] = useState<{ running: boolean; output: string } | null>(null);
  // R21: HTML 预览临时 http 服务器根地址（null=未启动）
  const [htmlPreviewUrl, setHtmlPreviewUrl] = useState<string | null>(null);

  // R21: 预览 HTML 时启动临时 http 服务器，关闭预览/切换标签时停止
  useEffect(() => {
    let cancelled = false;
    setHtmlPreviewUrl(null);
    if (previewMode && currentTab && currentTab.language === "html") {
      invoke<string>("start_preview_server", { path: currentTab.path })
        .then((base) => {
          if (!cancelled) setHtmlPreviewUrl(base);
        })
        .catch(() => {
          if (!cancelled) setHtmlPreviewUrl(null);
        });
    }
    return () => {
      cancelled = true;
      // 关闭预览或切换标签时关闭临时服务器
      invoke("stop_preview_server").catch(() => {});
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [previewMode, activeTab]);

  // 切换标签页时重置预览与运行状态，避免残留到其他文件
  useEffect(() => {
    setPreviewMode(false);
    setRunOutput(null);
  }, [activeTab]);

  // 工具 Tab 激活态上抛（统一在这里做，覆盖切换 / 关闭 / 恢复等全部路径）。
  // 仅当激活的是工具 Tab 时广播路径，切回文件 Tab 则广播 null。
  useEffect(() => {
    const active = tabsRef.current.find((t) => t.path === activeTab);
    notifyActiveToolTab(active && active.tabType === "tool" ? active.path : null);
  }, [activeTab, tabs]);

  // 字号缩放快捷键
  const handleZoomKeyDown = useCallback((e: KeyboardEvent) => {
    if (!e.ctrlKey) return;
    if (e.key === "=" || e.key === "+") {
      e.preventDefault();
      setFontSize((s) => Math.min(32, s + 1));
    } else if (e.key === "-") {
      e.preventDefault();
      setFontSize((s) => Math.max(8, s - 1));
    } else if (e.key === "0") {
      e.preventDefault();
      setFontSize(14);
    }
  }, []);

  useEffect(() => {
    window.addEventListener("keydown", handleZoomKeyDown);
    return () => window.removeEventListener("keydown", handleZoomKeyDown);
  }, [handleZoomKeyDown]);

  // 同步 tabsRef 和 activeTabRef
  useEffect(() => {
    tabsRef.current = tabs;
  }, [tabs]);
  useEffect(() => {
    activeTabRef.current = activeTab;
  }, [activeTab]);

  // 点击标签页右键菜单外部时关闭菜单
  useEffect(() => {
    const handleClick = () => setTabContextMenu(null);
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setTabContextMenu(null);
    };
    document.addEventListener("click", handleClick);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("click", handleClick);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, []);

  // 注册内联补全 Provider
  const registerInlineCompletionProvider = useCallback(
    (monacoInstance: Monaco, language: string) => {
      // 清除旧的 provider
      if (providerRef.current) {
        providerRef.current.dispose();
        providerRef.current = null;
      }

      providerRef.current =
        monacoInstance.languages.registerInlineCompletionsProvider(language, {
          provideInlineCompletions: async (
            model: editor.ITextModel,
            position: { lineNumber: number; column: number },
            context: { triggerKind: number },
            token: { isCancellationRequested: boolean }
          ) => {
            // 仅在触发模式为自动时请求补全
            if (context.triggerKind !== 0 && context.triggerKind !== 2) {
              return { items: [] };
            }

            const lineNumber = position.lineNumber;
            const column = position.column;

            // 检查是否应该触发补全
            if (!shouldTriggerCompletion(model, lineNumber, column)) {
              return { items: [] };
            }

            // 获取当前活动标签页信息
            const currentTab = tabsRef.current.find((t) => t.path === activeTabRef.current);
            if (!currentTab) return { items: [] };

            // 直接请求补全并获取结果
            const completion = await requestCompletionDirect(
              currentTab.path,
              model.getValue(),
              lineNumber - 1, // Monaco 行号从 1 开始，转为 0 开始
              column - 1, // Monaco 列号从 1 开始，转为 0 开始
              currentTab.language
            );

            if (token.isCancellationRequested || !completion) {
              return { items: [] };
            }

            return {
              items: [{
                insertText: completion,
                range: {
                  startLineNumber: lineNumber,
                  endLineNumber: lineNumber,
                  startColumn: column,
                  endColumn: column,
                },
              }],
            };
          },
          freeInlineCompletions: () => {},
        });
    },
    [requestCompletionDirect]
  );

  // 监听打开文件事件
  useEffect(() => {
    const handleOpenFile = async (e: Event) => {
      const path = (e as CustomEvent).detail as string;
      // 检查是否已打开
      const existing = tabsRef.current.find((t) => t.path === path);
      if (existing) {
        setActiveTab(path);
        return;
      }
      const name = path.split(/[\\/]/).pop() || path;
      const ext = path.toLowerCase().split(".").pop() || "";

      // 图片：GUI 内预览（避免把二进制读入编辑器变乱码）
      if (IMAGE_EXTS.has(ext)) {
        try {
          const imageUrl = await invoke<string>("read_image_data", { path });
          setTabs((prev) => {
            if (prev.find((t) => t.path === path)) return prev;
            return [
              ...prev,
              { path, name, content: "", originalContent: "", language: "", tabType: "image" as TabType, imageUrl },
            ];
          });
          setActiveTab(path);
        } catch (err) {
          console.error("图片预览失败:", err);
          toast("error", `图片预览失败: ${err}`);
        }
        return;
      }

      // 二进制文档（Word/Excel/PPT/PDF/压缩包/音视频/可执行）：调用系统默认应用打开，
      // 打不开时明确提示，避免在编辑器中显示为乱码。
      if (SYSTEM_OPEN_EXTS.has(ext)) {
        try {
          await invoke("open_path_external", { path });
          toast("success", "已调用系统默认应用打开该文件");
        } catch (err) {
          console.error("调用系统默认应用打开失败:", err);
          toast("error", `无法用系统应用打开该文件，可能未安装关联程序: ${err}`);
        }
        return;
      }

      // 文本 / 代码文件：在编辑器打开
      try {
        const content = await invoke<string>("read_file", { path });
        const language = detectLanguage(name);
        const newTab: Tab = {
          path,
          name,
          content,
          originalContent: content,
          language,
        };
        setTabs((prev) => {
          if (prev.find((t) => t.path === path)) return prev;
          return [...prev, newTab];
        });
        setActiveTab(path);
      } catch (err) {
        console.error("打开文件失败:", err);
        toast("error", `打开文件失败: ${err}`);
      }
    };

    window.addEventListener("open-file", handleOpenFile);
    return () => window.removeEventListener("open-file", handleOpenFile);
  }, []);

  // 监听打开工具面板事件（从右侧面板/标题栏触发，在 Editor Tab 中打开）
  useEffect(() => {
    const handleOpenToolTab = (e: Event) => {
      const { path, name, component } = (e as CustomEvent).detail as {
        path: string;       // 唯一标识，如 "__tool__pluginManager"
        name: string;       // Tab 显示名
        component: string;  // 工具组件名，如 "PluginManager"
      };
      // 检查是否已打开该工具 Tab
      const existing = tabsRef.current.find((t) => t.path === path);
      if (existing) {
        setActiveTab(path);
        return;
      }
      // 创建工具 Tab（content 为空字符串，实际由组件渲染）
      const newTab: Tab = {
        path,
        name,
        content: "",
        originalContent: "",
        language: "",
        tabType: "tool",
        toolComponent: component,
      };
      setTabs((prev) => {
        if (prev.find((t) => t.path === path)) return prev;
        return [...prev, newTab];
      });
      setActiveTab(path);
    };

    window.addEventListener("open-tool-tab", handleOpenToolTab);
    return () => window.removeEventListener("open-tool-tab", handleOpenToolTab);
  }, []);

  // 启动后是否已完成标签恢复：恢复完成前不写入持久化，避免清空上次记录
  const hydratedRef = useRef(false);

  // 恢复上次关闭前打开的编辑器标签（仅路径/元数据，正文启动时从磁盘读取）
  useEffect(() => {
    let active = true;
    (async () => {
      let saved: {
        activeTab?: string;
        tabs?: { path: string; name?: string; language?: string; isPinned?: boolean }[];
      } | null = null;
      try {
        const raw = localStorage.getItem("sinocode:openTabs");
        if (raw) saved = JSON.parse(raw);
      } catch {
        saved = null;
      }
      const restorable = saved?.tabs ?? [];
      if (restorable.length === 0) {
        hydratedRef.current = active;
        return;
      }
      for (const t of restorable) {
        if (!active) return;
        try {
          const content = await invoke<string>("read_file", { path: t.path });
          if (!active) return;
          const name = t.name || t.path.split(/[\\/]/).pop() || t.path;
          setTabs((prev) => {
            if (prev.find((x) => x.path === t.path)) return prev;
            return [
              ...prev,
              {
                path: t.path,
                name,
                content,
                originalContent: content,
                // 语言始终按文件名重新检测，避免使用 localStorage 里可能过期的旧值：
                // 例如 .gradle 在新增 groovy 高亮之前被缓存为 "plaintext"，直接沿用会导致全白无高亮
                language: detectLanguage(name),
                isPinned: !!t.isPinned,
              },
            ];
          });
        } catch {
          /* 文件已不存在则跳过该标签 */
        }
      }
      if (active) {
        if (saved?.activeTab) setActiveTab(saved.activeTab);
        hydratedRef.current = true;
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  // 编辑器标签变化时持久化（打开标签 + 活动标签），供下次启动恢复；不保存正文内容
  // 工具 Tab 不持久化（每次启动时通过用户操作重新打开）
  useEffect(() => {
    if (!hydratedRef.current) return;
    try {
      const fileTabs = tabs.filter((t) => t.tabType !== "tool");
      const activeIsTool = activeTab && tabs.find((t) => t.path === activeTab)?.tabType === "tool";
      localStorage.setItem(
        "sinocode:openTabs",
        JSON.stringify({
          activeTab: activeIsTool ? null : (activeTab || null),
          tabs: fileTabs.map((t) => ({
            path: t.path,
            name: t.name,
            language: t.language,
            isPinned: !!t.isPinned,
          })),
        })
      );
    } catch {
      /* localStorage 不可用时忽略 */
    }
  }, [tabs, activeTab]);

  // 监听 Agent 工具调用事件，自动进入 diff 模式
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let mounted = true;

    const setupListener = async () => {
      unlisten = await listen<{ event_type: string; data: Record<string, unknown> }>(
        "agent-event",
        async (event) => {
          const { event_type, data } = event.payload;

          // 工具调用开始：记录文件路径和当前内容
          if (event_type === "tool_call_started") {
            const toolName = data?.tool_name as string | undefined;
            if (toolName && EDIT_TOOLS.has(toolName)) {
              const callId = data?.call_id as string | undefined;
              const filePaths = extractFilePaths(data?.arguments);
              if (callId && filePaths.length > 0) {
                const entries: Array<{ filePath: string; originalContent: string }> = [];
                const unopenedPaths: string[] = [];

                // 第一遍：同步收集已打开标签的内容，立即设置 pendingDiffs 避免竞态
                for (const filePath of filePaths) {
                  const existingTab = tabsRef.current.find((t) => t.path === filePath);
                  if (existingTab) {
                    entries.push({ filePath, originalContent: existingTab.content });
                  } else {
                    unopenedPaths.push(filePath);
                  }
                }
                // 立即写入 pendingDiffs（即使部分条目尚未读取，避免 tool_call_finished 时竞态）
                pendingDiffs.current.set(callId, entries);

                // 第二遍：异步读取未打开文件的内容，追加到 pendingDiffs
                for (const filePath of unopenedPaths) {
                  try {
                    const content = await invoke<string>("read_file", { path: filePath });
                    const existing = pendingDiffs.current.get(callId);
                    if (existing) {
                      existing.push({ filePath, originalContent: content });
                    }
                  } catch {
                    const existing = pendingDiffs.current.get(callId);
                    if (existing) {
                      // 文件可能不存在（新建文件场景），originalContent 设为空字符串
                      existing.push({ filePath, originalContent: "" });
                    }
                  }
                }
              }
            }
          }

          // 工具调用结束：进入 diff 模式
          if (event_type === "tool_call_finished") {
            const callId = data?.call_id as string | undefined;
            const toolName = data?.tool_name as string | undefined;
            if (callId && toolName && EDIT_TOOLS.has(toolName)) {
              const pending = pendingDiffs.current.get(callId);
              if (pending) {
                pendingDiffs.current.delete(callId);
                if (!mounted) return;
                for (const entry of pending) {
                  try {
                    // 从磁盘读取修改后的内容
                    const newContent = await invoke<string>("read_file", {
                      path: entry.filePath,
                    });
                    if (!mounted) return;
                    const fileName = entry.filePath.split(/[/\\]/).pop() || entry.filePath;
                    setTabs((prev) => {
                      const existing = prev.find((t) => t.path === entry.filePath);
                      if (existing) {
                        // 更新已有标签：进入 diff 模式
                        return prev.map((tab) =>
                          tab.path === entry.filePath
                            ? {
                                ...tab,
                                content: newContent,
                                diffOriginalContent: entry.originalContent,
                                isDiffMode: true,
                              }
                            : tab
                        );
                      } else {
                        // P1-盲区二：为未打开的文件创建新标签并直接进入 diff 模式
                        return [...prev, {
                          path: entry.filePath,
                          name: fileName,
                          content: newContent,
                          originalContent: newContent,
                          language: detectLanguage(fileName),
                          diffOriginalContent: entry.originalContent,
                          isDiffMode: true,
                        }];
                      }
                    });
                    setActiveTab(entry.filePath);
                  } catch (e) {
                    // 回读失败**不应**弹红色错误提示（v1.0.426）
                    //
                    // 这里的 `read_file` 只服务于「工具改完后把新内容搬进编辑器做 diff 预览」
                    // 这一**辅助体验**，文件本身早已被工具成功写盘。
                    //
                    // 此前用 toast("error") 上报，导致两类完全不该打扰用户的情况
                    // 在右上角刷出刺眼红条：
                    //   1. 文件被工具删除/移动 → 回读必然失败（但操作本身是成功的）；
                    //   2. 根目录与实际会话不一致（见后端 get_project_root 的注释）→ 误报安全限制。
                    //
                    // 编辑器内容没更新只是预览缺失，用户可手动重新打开该文件看到真实内容；
                    // 而一条红色错误条会让用户误以为「工具改坏了文件」，进而重复操作或回滚。
                    // 故降级为 console 记录：保留可排查性，不制造虚假告警。
                    console.warn(
                      "[Editor] 回读已修改文件失败，diff 预览已跳过（不影响文件本身）:",
                      entry.filePath,
                      e
                    );
                  }
                }
              }
            }
            // 文件操作（删除/移动/复制/建目录）：显示操作摘要通知
            if (callId && toolName && FILE_OP_TOOLS.has(toolName)) {
              const filePaths = extractFilePaths(data?.arguments);
              if (filePaths.length > 0) {
                const opMap: Record<string, string> = {
                  delete_file: "删除文件",
                  move_file: "移动文件",
                  copy_file: "复制文件",
                  create_directory: "创建目录",
                };
                const opDesc = opMap[toolName] || toolName;
                toast("info", `${opDesc}: ${filePaths.join(", ")}`);
              }
            }
          }

          // Agent 结束或出错时清理未完成的 pendingDiffs，避免内存泄漏
          if (event_type === "done" || event_type === "error") {
            pendingDiffs.current.clear();
          }
        }
      );
    };

    setupListener().then(() => {
      if (!mounted && unlisten) {
        unlisten();
        unlisten = null;
      }
    }).catch((err) => {
      console.error("Failed to listen agent events in Editor:", err);
    });

    return () => {
      mounted = false;
      unlisten?.();
      // R9-BUG-001: 组件卸载时清理 pendingDiffs，防止内存泄漏。
      // 此前 cleanup 函数未清理 pendingDiffs，若组件在工具调用进行中卸载，
      // pendingDiffs 中的条目永远不会被清理。
      pendingDiffs.current.clear();
    };
  }, []);

  // 监听 focus-editor-tab 事件：ChatPanel 的多文件 diff 摘要点击文件时触发
  // 切换到对应文件的 diff 标签页
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    const setup = async () => {
      unlisten = await listen<{ filePath: string }>("focus-editor-tab", (event) => {
        const { filePath } = event.payload;
        if (filePath) {
          setActiveTab(filePath);
        }
      });
    };
    setup().catch((err) => {
      console.error("Failed to listen focus-editor-tab:", err);
    });
    return () => {
      unlisten?.();
    };
  }, []);

  // 监听 session-changes-updated 事件：会话文件变更发生变化时（聊天卡片或其他入口接受/还原后），
  // 同步清理对应 diff 标签，保持聊天卡片与编辑器按钮状态联动
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    const setup = async () => {
      unlisten = await listen<{ action: string; file_path?: string; files?: string[] }>(
        "session-changes-updated",
        (event) => {
          const { action, file_path, files } = event.payload;
          if (action === "accept_all" || action === "revert_all") {
            // 全部接受/全部还原：退出所有 diff 标签，还原内容（revert 时从磁盘重读取）
            setTabs((prev) =>
              prev.map((t) => {
                if (!t.isDiffMode) return t;
                return {
                  ...t,
                  isDiffMode: false,
                  diffOriginalContent: undefined,
                };
              })
            );
            // 若为还原，重新读取所有 diff 文件内容（accept 保留修改内容，无需重读）
            if (action === "revert_all" && files && files.length > 0) {
              (async () => {
                for (const fp of files) {
                  try {
                    const c = await invoke<string>("read_file", { path: fp });
                    setTabs((prev) =>
                      prev.map((t) =>
                        t.path === fp
                          ? { ...t, content: c, originalContent: c }
                          : t
                      )
                    );
                  } catch {
                    /* 忽略读取失败 */
                  }
                }
              })().catch(() => {});
            }
          } else if ((action === "accept_file" || action === "revert_file") && file_path) {
            // 单文件接受/还原：退出该文件的 diff 模式
            setTabs((prev) =>
              prev.map((t) =>
                t.path === file_path
                  ? { ...t, isDiffMode: false, diffOriginalContent: undefined }
                  : t
              )
            );
            if (action === "revert_file") {
              // 还原时重新从磁盘读取内容
              invoke<string>("read_file", { path: file_path })
                .then((c) => {
                  setTabs((prev) =>
                    prev.map((t) =>
                      t.path === file_path
                        ? { ...t, content: c, originalContent: c }
                        : t
                    )
                  );
                })
                .catch(() => {});
            }
          }
        }
      );
    };
    setup().catch((err) => {
      console.error("Failed to listen session-changes-updated:", err);
    });
    return () => {
      unlisten?.();
    };
  }, []);

  // 当活动标签页切换时，重新注册补全 Provider
  useEffect(() => {
    if (!monacoRef.current || !activeTab) return;
    const currentTab = tabsRef.current.find((t) => t.path === activeTab);
    if (currentTab) {
      registerInlineCompletionProvider(monacoRef.current, currentTab.language);
    }
    return () => {
      if (providerRef.current) {
        providerRef.current.dispose();
        providerRef.current = null;
      }
    };
  }, [activeTab, registerInlineCompletionProvider]);

  // 实际执行关闭一组标签页的逻辑（已通过未保存确认或无需确认）
  const confirmCloseTabs = useCallback((paths: string[]) => {
    if (paths.length === 0) return;
    const pathSet = new Set(paths);
    const active = activeTabRef.current;
    // 从 ref 同步计算 nextPath，避免 setState updater 异步执行导致 nextPath 仍为 null
    const activeIdx = tabsRef.current.findIndex((t) => t.path === active);
    const newTabs = tabsRef.current.filter((t) => !pathSet.has(t.path));
    if (active && !pathSet.has(active)) {
      // 当前活动标签未被关闭，保持激活
      setTabs(newTabs);
      return;
    }
    let nextPath: string | null = null;
    if (newTabs.length > 0) {
      const nextIdx = Math.min(Math.max(activeIdx, 0), newTabs.length - 1);
      nextPath = newTabs[nextIdx].path;
    }
    setTabs(newTabs);
    setActiveTab(nextPath);
  }, []);

  // 请求关闭一组标签页：存在未保存修改时弹出确认对话框，否则直接关闭
  const requestCloseTabs = useCallback(
    (paths: string[]) => {
      if (paths.length === 0) return;
      const dirty = paths.filter((p) => {
        const tab = tabsRef.current.find((t) => t.path === p);
        return tab && tab.content !== tab.originalContent;
      });
      if (dirty.length > 0) {
        setPendingClosePaths(paths);
        return;
      }
      confirmCloseTabs(paths);
    },
    [confirmCloseTabs]
  );

  // 关闭标签页（检测未保存修改时弹出确认对话框）
  const closeTab = useCallback(
    (path: string, e: React.MouseEvent) => {
      e.stopPropagation();
      requestCloseTabs([path]);
    },
    [requestCloseTabs]
  );

  // 编辑器内容变更
  const handleEditorChange = useCallback(
    (value: string | undefined) => {
      if (!activeTab || value === undefined) return;
      setTabs((prev) =>
        prev.map((t) =>
          t.path === activeTab ? { ...t, content: value } : t
        )
      );
    },
    [activeTab]
  );

  // 保存指定标签页（含可选自动格式化；诊断仅在保存的是当前活动标签时运行，避免批量保存重复触发）
  // 返回是否保存成功（供「保存关闭」判断是否继续关闭，避免保存失败时丢失未保存修改）
  const saveTab = useCallback(async (path: string): Promise<boolean> => {
    if (isSavingRef.current) return false;
    const currentTab = tabsRef.current.find((t) => t.path === path);
    if (!currentTab) return false;
    isSavingRef.current = true;
    try {
      await invoke("write_file", { path: currentTab.path, content: currentTab.content });

      // 自动格式化（如果启用）
      let autoFormat = false;
      try {
        autoFormat = localStorage.getItem("sinocode:autoFormat") === "true";
      } catch { /* localStorage 不可用时忽略 */ }
      if (autoFormat) {
        try {
          const formatted = await invoke<string | null>("format_file", { path: currentTab.path });
          if (formatted && formatted !== currentTab.content) {
            const fmtPath = currentTab.path;
            setTabs(prev => prev.map(t => t.path === fmtPath ? { ...t, content: formatted, originalContent: formatted } : t));
            await invoke("write_file", { path: fmtPath, content: formatted });
            toast("success", "已保存并格式化");
          } else {
            setTabs(prev => prev.map(t => t.path === path ? { ...t, originalContent: t.content } : t));
            toast("success", "文件已保存");
          }
        } catch (fmtErr) {
          setTabs(prev => prev.map(t => t.path === path ? { ...t, originalContent: t.content } : t));
          toast("warning", `格式化失败: ${fmtErr}（文件已保存）`);
        }
      } else {
        setTabs(prev => prev.map(t => t.path === path ? { ...t, originalContent: t.content } : t));
        toast("success", "文件已保存");
      }

      // 运行诊断（仅当前活动标签）
      if (path === activeTabRef.current) {
        try {
          const diags = await invoke<DiagnosticItem[]>("lint_file", { path: currentTab.path });
          const diagsWithPath = diags.map(d => ({ ...d, filePath: currentTab.path }));
          setDiagnostics(diagsWithPath);
          const model = editorRef.current?.getModel();
          const monacoInst = monacoRef.current;
          if (model && monacoInst) {
            monacoInst.editor.setModelMarkers(model, "sinocode", diags.map(d => ({
              severity: d.severity === "error" ? monacoInst.MarkerSeverity.Error : d.severity === "warning" ? monacoInst.MarkerSeverity.Warning : monacoInst.MarkerSeverity.Info,
              message: d.message + (d.code ? ` [${d.code}]` : ""),
              startLineNumber: d.line,
              startColumn: d.column,
              endLineNumber: d.endLine,
              endColumn: d.endColumn,
            })));
          }
          window.dispatchEvent(new CustomEvent("diagnostics-updated", { detail: diagsWithPath }));
        } catch {
          // 诊断失败静默处理
        }
      }
      return true;
    } catch (err) {
      toast("error", `保存文件失败: ${err}`);
      return false;
    } finally {
      isSavingRef.current = false;
    }
  }, []);

  // 保存当前活动标签页
  const handleSave = useCallback(async () => {
    const targetPath = activeTabRef.current;
    if (!targetPath) return;
    await saveTab(targetPath);
  }, [saveTab]);

  // 保存并关闭指定标签页（保存失败时不关闭，避免丢失未保存修改）
  const saveAndCloseTab = useCallback(
    async (path: string) => {
      const ok = await saveTab(path);
      if (ok) confirmCloseTabs([path]);
    },
    [saveTab, confirmCloseTabs]
  );

  // 全部保存（依次保存所有标签页），返回是否全部成功
  const saveAllTabs = useCallback(async (): Promise<boolean> => {
    const paths = tabsRef.current.map((t) => t.path);
    let allOk = true;
    for (const p of paths) {
      const ok = await saveTab(p);
      if (!ok) allOk = false;
    }
    return allOk;
  }, [saveTab]);

  // 全部保存并关闭（保留固定标签；仅当全部保存成功时才关闭，避免部分失败时丢失未保存修改）
  const saveAllAndCloseAll = useCallback(async () => {
    const allOk = await saveAllTabs();
    if (!allOk) {
      toast("warning", "部分文件保存失败，未关闭标签页");
      return;
    }
    const paths = tabsRef.current.filter((t) => !t.isPinned).map((t) => t.path);
    confirmCloseTabs(paths);
  }, [saveAllTabs, confirmCloseTabs]);

  // 关闭其它标签页（保留当前标签和固定标签）
  const closeOtherTabs = useCallback(
    (path: string) => {
      const paths = tabsRef.current
        .filter((t) => t.path !== path && !t.isPinned)
        .map((t) => t.path);
      requestCloseTabs(paths);
    },
    [requestCloseTabs]
  );

  // 关闭右侧标签页（按显示顺序，保留固定标签）
  const closeTabsToRight = useCallback(
    (path: string) => {
      const ordered = sortTabsForDisplay(tabsRef.current);
      const idx = ordered.findIndex((t) => t.path === path);
      if (idx < 0) return;
      const paths = ordered.slice(idx + 1).filter((t) => !t.isPinned).map((t) => t.path);
      requestCloseTabs(paths);
    },
    [requestCloseTabs]
  );

  // 关闭左侧标签页（按显示顺序，保留固定标签）
  const closeTabsToLeft = useCallback(
    (path: string) => {
      const ordered = sortTabsForDisplay(tabsRef.current);
      const idx = ordered.findIndex((t) => t.path === path);
      if (idx < 0) return;
      const paths = ordered.slice(0, idx).filter((t) => !t.isPinned).map((t) => t.path);
      requestCloseTabs(paths);
    },
    [requestCloseTabs]
  );

  // 关闭已保存的标签页（无未保存修改，保留固定标签）
  const closeSavedTabs = useCallback(() => {
    const paths = tabsRef.current
      .filter((t) => !t.isPinned && t.content === t.originalContent)
      .map((t) => t.path);
    confirmCloseTabs(paths);
  }, [confirmCloseTabs]);

  // 全部关闭（保留固定标签）
  const closeAllTabs = useCallback(() => {
    const paths = tabsRef.current.filter((t) => !t.isPinned).map((t) => t.path);
    requestCloseTabs(paths);
  }, [requestCloseTabs]);

  // 固定/取消固定标签页
  const togglePin = useCallback((path: string) => {
    setTabs((prev) =>
      prev.map((t) => (t.path === path ? { ...t, isPinned: !t.isPinned } : t))
    );
  }, []);

  // 复制标签页路径
  const copyTabPath = useCallback(async (path: string) => {
    try {
      await navigator.clipboard.writeText(path);
      toast("success", "路径已复制");
    } catch {
      toast("error", "复制路径失败");
    }
  }, []);

  // 在资源管理器中显示
  const openTabInExplorer = useCallback(async (path: string) => {
    try {
      await invoke("open_in_explorer", { path });
    } catch (e) {
      toast("error", `打开失败: ${e}`);
    }
  }, []);

  // 标签页右键菜单项
  const getTabContextMenuItems = useCallback(
    (path: string): TabContextMenuItem[] => {
      const tab = tabsRef.current.find((t) => t.path === path);
      if (!tab) return [];
      const isPinned = !!tab.isPinned;
      const ordered = sortTabsForDisplay(tabsRef.current);
      const idx = ordered.findIndex((t) => t.path === path);
      const closableCount = tabsRef.current.filter((t) => !t.isPinned).length;
      const hasModified = tabsRef.current.some((t) => t.content !== t.originalContent);
      const hasSaved = tabsRef.current.some((t) => !t.isPinned && t.content === t.originalContent);
      const hasRight = ordered.slice(idx + 1).some((t) => !t.isPinned);
      const hasLeft = ordered.slice(0, idx).some((t) => !t.isPinned);
      const unmodified = !tab.isDiffMode && tab.content === tab.originalContent;

      return [
        { label: "保存", icon: <FiSave className="w-3.5 h-3.5" />, onClick: () => saveTab(path), disabled: unmodified },
        { label: "保存关闭", icon: <FiSave className="w-3.5 h-3.5" />, onClick: () => saveAndCloseTab(path) },
        { label: "关闭", icon: <FiX className="w-3.5 h-3.5" />, onClick: () => requestCloseTabs([path]) },
        { separator: true },
        { label: "全部保存", icon: <FiSave className="w-3.5 h-3.5" />, onClick: () => saveAllTabs(), disabled: !hasModified },
        { label: "全部保存关闭", icon: <FiXCircle className="w-3.5 h-3.5" />, onClick: () => saveAllAndCloseAll(), disabled: closableCount === 0 },
        { label: "全部关闭", icon: <FiXCircle className="w-3.5 h-3.5" />, onClick: () => closeAllTabs(), disabled: closableCount === 0 },
        { separator: true },
        { label: "关闭其它", icon: <FiX className="w-3.5 h-3.5" />, onClick: () => closeOtherTabs(path), disabled: closableCount <= 1 },
        { label: "关闭右侧选项卡", icon: <FiChevronRight className="w-3.5 h-3.5" />, onClick: () => closeTabsToRight(path), disabled: !hasRight },
        { label: "关闭左侧选项卡", icon: <FiChevronLeft className="w-3.5 h-3.5" />, onClick: () => closeTabsToLeft(path), disabled: !hasLeft },
        { label: "关闭已经保存", icon: <FiCheck className="w-3.5 h-3.5" />, onClick: () => closeSavedTabs(), disabled: !hasSaved },
        { separator: true },
        isPinned
          ? { label: "取消固定", icon: <FiUnlock className="w-3.5 h-3.5" />, onClick: () => togglePin(path) }
          : { label: "固定", icon: <FiLock className="w-3.5 h-3.5" />, onClick: () => togglePin(path) },
        { separator: true },
        { label: "复制路径", icon: <FiLink className="w-3.5 h-3.5" />, onClick: () => copyTabPath(path) },
        { label: "在资源管理器中显示", icon: <FiFolder className="w-3.5 h-3.5" />, onClick: () => openTabInExplorer(path) },
      ];
    },
    [saveTab, saveAndCloseTab, requestCloseTabs, saveAllTabs, saveAllAndCloseAll, closeAllTabs, closeOtherTabs, closeTabsToRight, closeTabsToLeft, closeSavedTabs, togglePin, copyTabPath, openTabInExplorer]
  );

  // 运行当前 Python 文件（调用后端 run_python_file，输出显示在面板中）
  const handleRunPython = useCallback(async () => {
    const tab = tabsRef.current.find((t) => t.path === activeTabRef.current);
    if (!tab) return;
    setRunOutput({ running: true, output: "" });
    try {
      const output = await invoke<string>("run_python_file", { path: tab.path });
      setRunOutput({ running: false, output });
    } catch (e) {
      setRunOutput({ running: false, output: `运行失败: ${e}` });
    }
  }, []);

  // Ctrl+K 内联编辑提交
  const handleInlineEditSubmit = useCallback(async (instruction: string) => {
    const currentTab = tabsRef.current.find((t) => t.path === activeTabRef.current);
    if (!currentTab || !inlineEdit.range) return;
    setInlineEdit(prev => ({ ...prev, loading: true }));
    try {
      const result = await invoke<string>("inline_edit", {
        request: {
          file_path: currentTab.path,
          selected_text: inlineEdit.originalText,
          instruction,
          language: currentTab.language,
        }
      });
      setInlineEdit(prev => ({ ...prev, mode: "diff", loading: false, modifiedText: result }));
    } catch (e) {
      toast("error", `内联编辑失败: ${e}`);
      setInlineEdit(prev => ({ ...prev, loading: false }));
    }
  }, [inlineEdit.range, inlineEdit.originalText]);

  // Ctrl+K 接受修改
  const handleInlineEditAccept = useCallback(() => {
    const ed = editorRef.current;
    if (ed && inlineEdit.range) {
      ed.executeEdits("inline-edit", [{
        range: inlineEdit.range,
        text: inlineEdit.modifiedText,
        forceMoveMarkers: true,
      }]);
    }
    setInlineEdit({ mode: "idle", position: { top: 0, left: 0 }, loading: false, originalText: "", modifiedText: "", range: null });
  }, [inlineEdit.range, inlineEdit.modifiedText]);

  // Ctrl+K 拒绝修改
  const handleInlineEditReject = useCallback(() => {
    setInlineEdit({ mode: "idle", position: { top: 0, left: 0 }, loading: false, originalText: "", modifiedText: "", range: null });
  }, []);

  // Ctrl+S 保存快捷键
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key === "s") {
        e.preventDefault();
        handleSave();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [handleSave]);

  // 接受 diff：保存到磁盘并退出 diff 模式，同时通知后端清除该文件的会话变更记录
  const acceptDiff = useCallback(
    async (path: string) => {
      const tab = tabsRef.current.find((t) => t.path === path);
      if (!tab) return;

      // 保存到磁盘
      try {
        await invoke("write_file", { path: tab.path, content: tab.content });
      } catch (err) {
        console.error("保存文件失败:", err);
        toast("error", `保存文件失败: ${err}`);
        return;
      }

      // 退出 diff 模式
      setTabs((prev) =>
        prev.map((t) =>
          t.path === path
            ? {
                ...t,
                isDiffMode: false,
                diffOriginalContent: undefined,
                originalContent: t.content,
              }
            : t
        )
      );

      // 通知后端：该文件已接受，从会话变更记录中移除（后端会广播联动聊天卡片）
      try {
        await invoke("accept_session_file", { filePath: path });
      } catch (err) {
        console.error("标记文件已接受失败:", err);
      }
    },
    []
  );

  // 拒绝 diff：调用后端命令还原到基线检查点内容并退出 diff 模式
  const rejectDiff = useCallback(
    async (path: string) => {
      const tab = tabsRef.current.find((t) => t.path === path);
      if (!tab || tab.diffOriginalContent === undefined) return;
      try {
        // 后端会还原磁盘内容 + 移除会话变更记录 + 广播事件
        await invoke("revert_session_file", { filePath: path });
        // 重新读取还原后的内容并退出 diff 模式
        const reverted = await invoke<string>("read_file", { path });
        setTabs((prev) =>
          prev.map((t) =>
            t.path === path
              ? {
                  ...t,
                  content: reverted,
                  originalContent: reverted,
                  isDiffMode: false,
                  diffOriginalContent: undefined,
                }
              : t
          )
        );
      } catch (err) {
        console.error("恢复文件失败:", err);
        toast("error", `恢复文件失败: ${err}`);
      }
    },
    []
  );

  // 关闭 diff 模式（不保存也不恢复，仅退出 diff 视图）
  const toggleDiffMode = useCallback((path: string) => {
    setTabs((prev) =>
      prev.map((tab) =>
        tab.path === path
          ? { ...tab, isDiffMode: false, diffOriginalContent: undefined }
          : tab
      )
    );
  }, []);

  // 编辑器挂载
  const handleEditorMount: OnMount = useCallback(
    (editor, monacoInstance) => {
      editorRef.current = editor;
      monacoRef.current = monacoInstance;

      // 定义深色主题。颜色从 CSS 变量派生（而非硬编码十六进制），
      // 使编辑器与周边面板在深色 / 高对比度两套主题下保持同一套配色。
      // 高对比度主题的 --surface 为纯黑、--border 更亮，若仍复用普通深色值，
      // 编辑器区会与周边面板割裂成两种对比度。
      const cssVar = (name: string, fallback: string): string => {
        const v = getComputedStyle(document.documentElement)
          .getPropertyValue(name)
          .trim();
        return v || fallback;
      };
      monacoInstance.editor.defineTheme("vs-dark-black", {
        base: "vs-dark",
        inherit: true,
        rules: [],
        colors: {
          "editor.background": cssVar("--surface", "#1a1a1a"),
          "editorGutter.background": cssVar("--surface-secondary", "#141414"),
          "editor.lineHighlightBackground": cssVar("--surface-hover", "#262626"),
          "editor.lineHighlightBorder": cssVar("--surface", "#1a1a1a"),
        },
      });

      // Esc 拒绝补全
      editor.addCommand(
        monacoInstance.KeyCode.Escape,
        () => {
          dismissCompletion();
        },
        "!suggestWidgetVisible"
      );

      // Ctrl+K — 内联 AI 编辑
      editor.addCommand(monacoInstance.KeyMod.CtrlCmd | monacoInstance.KeyCode.KeyK, () => {
        const selection = editor.getSelection();
        if (!selection || selection.isEmpty()) {
          toast("warning", "请先选中要编辑的代码");
          return;
        }
        const model = editor.getModel();
        if (!model) return;
        const selectedText = model.getValueInRange(selection);
        const top = editor.getTopForLineNumber(selection.startLineNumber) + 60;
        const left = editor.getLayoutInfo().contentLeft + 20;
        setInlineEdit({ mode: "input", position: { top, left }, loading: false, originalText: selectedText, modifiedText: "", range: selection });
      });

      // F12 — 跳转定义（CodeGraph）
      editor.addCommand(monacoInstance.KeyCode.F12, async () => {
        const position = editor.getPosition();
        const model = editor.getModel();
        if (!position || !model) return;
        const word = model.getWordAtPosition(position);
        if (!word?.word) { toast("warning", "未找到符号"); return; }
        try {
          const result = await invoke<{ name: string; filePath: string; line: number; column: number; kind: string } | null>(
            "codegraph_find_definition", { symbol: word.word }
          );
          if (result) {
            window.dispatchEvent(new CustomEvent("open-file", { detail: result.filePath }));
            setTimeout(() => {
              const ed = editorRef.current;
              if (ed) ed.revealLineInCenter(result.line);
            }, 200);
          } else {
            toast("info", "未找到定义");
          }
        } catch (e) {
          toast("error", String(e));
        }
      });

      // Shift+F12 — 查找引用（CodeGraph）
      editor.addCommand(monacoInstance.KeyMod.Shift | monacoInstance.KeyCode.F12, async () => {
        const position = editor.getPosition();
        const model = editor.getModel();
        if (!position || !model) return;
        const word = model.getWordAtPosition(position);
        if (!word?.word) { toast("warning", "未找到符号"); return; }
        try {
          const refs = await invoke<ReferenceItem[]>("codegraph_find_references", { symbol: word.word });
          const top = editor.getTopForLineNumber(position.lineNumber) + 40;
          const left = editor.getLayoutInfo().contentLeft + 40;
          setRefsWidget({ open: true, position: { top, left }, references: refs });
        } catch (e) {
          toast("error", String(e));
        }
      });

      // 跟踪光标位置（用于面包屑栏显示）
      editor.onDidChangeCursorPosition((e) => {
        setCursorPosition({
          line: e.position.lineNumber,
          column: e.position.column,
        });
      });

      // 为当前语言注册补全 Provider
      const currentTab = tabsRef.current.find((t) => t.path === activeTabRef.current);
      if (currentTab) {
        registerInlineCompletionProvider(monacoInstance, currentTab.language);
      }
    },
    [registerInlineCompletionProvider, dismissCompletion]
  );

  // 监听 goto-line 事件（从 SymbolSearch / ReferencesWidget 跳转）
  useEffect(() => {
    const handleGotoLine = (e: Event) => {
      const { path, line } = (e as CustomEvent).detail as { path: string; line: number };
      // 如果文件已打开，直接跳转
      const tab = tabsRef.current.find((t) => t.path === path);
      if (tab) {
        setActiveTab(path);
        setTimeout(() => editorRef.current?.revealLineInCenter(line), 100);
      }
    };
    window.addEventListener("goto-line", handleGotoLine);
    return () => window.removeEventListener("goto-line", handleGotoLine);
  }, []);

  const currentTab = tabs.find((t) => t.path === activeTab);
  // 固定标签排在左侧，其余保持打开顺序
  const sortedTabs = useMemo(() => sortTabsForDisplay(tabs), [tabs]);

  // Monaco 主题跟随应用主题（深色 / 高对比度使用从 CSS 变量派生的自定义主题）
  const monacoTheme = isDark || isHighContrast ? "vs-dark-black" : "vs";

  // 主题切换后必须重新定义主题并通知 Monaco 重绘。
  // 主题只在 mount 时定义一次的话，切到高对比度后编辑器仍停留在旧的深色配色，
  // 与周边面板割裂成两种对比度（CSS 变量此时已经变了，编辑器却没跟上）。
  useEffect(() => {
    const monacoInstance = monacoRef.current;
    if (!monacoInstance) return;
    if (monacoTheme === "vs-dark-black") {
      const cssVar = (name: string, fallback: string): string => {
        const v = getComputedStyle(document.documentElement)
          .getPropertyValue(name)
          .trim();
        return v || fallback;
      };
      monacoInstance.editor.defineTheme("vs-dark-black", {
        base: "vs-dark",
        inherit: true,
        rules: [],
        colors: {
          "editor.background": cssVar("--surface", "#1a1a1a"),
          "editorGutter.background": cssVar("--surface-secondary", "#141414"),
          "editor.lineHighlightBackground": cssVar("--surface-hover", "#262626"),
          "editor.lineHighlightBorder": cssVar("--surface", "#1a1a1a"),
        },
      });
    }
    monacoInstance.editor.setTheme(monacoTheme);
  }, [monacoTheme, isDark, isHighContrast]);

  return (
    <div className="flex flex-col h-full">
      {/* 标签栏 —— 容器带 border-b，与 ChatPanel 会话标签栏 / Layout 底部面板
          保持同一条分隔线；标签激活态统一用 border-b-2 border-b-accent 叠加在其上 */}
      <div
        className="flex items-center bg-surface-secondary border-b border-divider overflow-x-auto"
        role="tablist"
        aria-label="打开的文件标签页"
      >
        {sortedTabs.map((tab) => {
          const isActive = tab.path === activeTab;
          const isToolTab = tab.tabType === "tool";
          const isModified = !isToolTab && tab.content !== tab.originalContent;
          return (
            <div
              key={tab.path}
              className={`flex items-center gap-1.5 px-3 py-1.5 text-sm cursor-pointer select-none whitespace-nowrap ${
                isActive
                  ? "bg-surface text-text border-b-2 border-b-accent"
                  : "bg-surface-secondary text-text-tertiary hover:bg-surface-hover"
              }`}
              aria-selected={isActive}
              title={isToolTab ? tab.name : tab.path}
              // 工具 Tab 不显示右键菜单
              onContextMenu={(e) => {
                if (isToolTab) return;
                e.preventDefault();
                e.stopPropagation();
                // 钳制菜单位置，避免靠近屏幕边缘时溢出（菜单约 190px 宽、最长约 460px 高）
                const x = Math.max(8, Math.min(e.clientX, window.innerWidth - 200));
                const y = Math.max(8, Math.min(e.clientY, window.innerHeight - 470));
                setTabContextMenu({ x, y, path: tab.path });
              }}
              {...accessibleClick(() => setActiveTab(tab.path), "tab")}
            >
              {!isToolTab && tab.isPinned && (
                <FiLock className="w-2.5 h-2.5 text-text-tertiary flex-shrink-0" />
              )}
              <span className="truncate max-w-[120px]">{tab.name}</span>
              {!isToolTab && tab.isDiffMode && (
                <span className="text-2xs px-1 py-0.5 bg-accent/20 text-accent rounded">
                  diff
                </span>
              )}
              {!isToolTab && !tab.isDiffMode && isModified && (
                <FiCircle className="w-2.5 h-2.5 text-accent flex-shrink-0 fill-current" />
              )}
              <button
                className="p-0.5 hover:bg-surface-active rounded ml-1"
                onClick={(e) => closeTab(tab.path, e)}
                aria-label={`关闭标签页 ${tab.name}`}
                title="关闭标签页"
              >
                <FiX className="w-3 h-3" />
              </button>
            </div>
          );
        })}
      </div>

      {/* 标签页右键菜单 */}
      {tabContextMenu && (
        <div
          className="fixed bg-surface-secondary border border-border rounded-lg shadow-lg py-1 z-50 min-w-[190px]"
          style={{ left: tabContextMenu.x, top: tabContextMenu.y }}
          onClick={(e) => e.stopPropagation()}
        >
          {getTabContextMenuItems(tabContextMenu.path).map((item, idx) =>
            item.separator ? (
              <div key={`sep-${idx}`} className="h-px bg-border my-1 mx-2" />
            ) : (
              <button
                key={item.label}
                onClick={() => {
                  if (!item.disabled && item.onClick) {
                    item.onClick();
                    setTabContextMenu(null);
                  }
                }}
                disabled={item.disabled}
                className={`flex items-center gap-2 w-full px-3 py-1.5 text-xs transition-colors ${
                  item.disabled
                    ? "text-text-tertiary cursor-not-allowed opacity-50"
                    : item.danger
                    ? "text-error hover:bg-surface-hover"
                    : "text-text hover:bg-surface-hover"
                }`}
              >
                {item.icon}
                {item.label}
              </button>
            )
          )}
        </div>
      )}

      {/* Diff 操作栏 */}
      {currentTab?.isDiffMode && (() => {
        const stats = computeDiffStats(currentTab.diffOriginalContent || "", currentTab.content);
        return (
        <div className="flex items-center gap-2 px-3 py-1.5 bg-surface-secondary border-b border-border">
          <span className="text-xs text-accent font-medium flex items-center gap-1">
            <FiCode className="w-3.5 h-3.5" />
            Diff
          </span>
          {/* Diff 统计 */}
          <span className="text-xs flex items-center gap-1.5">
            <span className="text-success flex items-center gap-0.5 font-mono">
              <FiPlus className="w-3 h-3" />{stats.additions}
            </span>
            <span className="text-error flex items-center gap-0.5 font-mono">
              <FiMinus className="w-3 h-3" />{stats.deletions}
            </span>
          </span>
          <div className="flex-1" />
          {/* 分屏/内联切换 */}
          <button
            onClick={() => setDiffViewMode(prev => prev === "split" ? "inline" : "split")}
            className="flex items-center gap-1 px-2 py-0.5 text-xs bg-surface-hover text-text-secondary rounded hover:bg-surface-active hover:text-text transition-all"
            aria-label={diffViewMode === "split" ? "切换到内联视图" : "切换到分屏视图"}
            title={diffViewMode === "split" ? "切换到内联视图" : "切换到分屏视图"}
          >
            {diffViewMode === "split" ? <FiAlignJustify className="w-3 h-3" /> : <FiColumns className="w-3 h-3" />}
            {diffViewMode === "split" ? "内联" : "分屏"}
          </button>
          <div className="w-px h-4 bg-border" />
          <button
            onClick={() => acceptDiff(currentTab.path)}
            className="flex items-center gap-1 px-2.5 py-0.5 text-xs bg-success/15 text-success rounded hover:bg-success/25 hover:shadow-sm transition-all font-medium"
            aria-label="接受全部 AI 修改"
          >
            <FiCheck className="w-3 h-3" />
            接受
          </button>
          <button
            onClick={() => rejectDiff(currentTab.path)}
            className="flex items-center gap-1 px-2.5 py-0.5 text-xs bg-error/15 text-error rounded hover:bg-error/25 hover:shadow-sm transition-all font-medium"
            aria-label="拒绝全部 AI 修改"
          >
            <FiXCircle className="w-3 h-3" />
            拒绝
          </button>
          <button
            onClick={() => toggleDiffMode(currentTab.path)}
            className="p-1 text-xs text-text-tertiary hover:text-text hover:bg-surface-active rounded transition-all"
            aria-label="关闭 Diff 视图"
            title="关闭 Diff"
          >
            <FiX className="w-3 h-3" />
          </button>
        </div>
        );
      })()}

      {/* 面包屑导航栏 + 字号控制 */}
      {currentTab && (
        <div className="flex items-center px-3 py-1 bg-surface-secondary border-b border-divider text-xs text-text-secondary overflow-x-auto">
          <div className="flex items-center gap-0.5 flex-1 min-w-0 overflow-hidden">
            {currentTab.path.split(/[/\\]/).map((segment, idx, arr) => (
              <span key={idx} className="flex items-center gap-0.5 whitespace-nowrap">
                {idx > 0 && <FiChevronRight className="w-3 h-3 text-text-tertiary flex-shrink-0" />}
                <span
                  className={idx === arr.length - 1 ? "text-text font-medium" : "text-text-tertiary hover:text-text cursor-pointer"}
                  onClick={() => {
                    if (idx < arr.length - 1) {
                      const folderPath = arr.slice(0, idx + 1).join("/");
                      window.dispatchEvent(new CustomEvent("open-folder", { detail: folderPath }));
                    }
                  }}
                >
                  {segment}
                </span>
              </span>
            ))}
            <span className="ml-2 text-text-tertiary whitespace-nowrap">
              : {cursorPosition.line} : {cursorPosition.column}
            </span>
          </div>
          {/* 预览 / 运行操作 */}
          {currentTab.language === "python" && (
            <button
              onClick={handleRunPython}
              disabled={runOutput?.running}
              className="flex items-center gap-1 px-2.5 py-0.5 text-xs bg-accent/15 text-accent rounded hover:bg-accent/25 transition-all font-medium ml-2 flex-shrink-0 disabled:opacity-60 disabled:cursor-wait"
              title="运行 Python 文件"
              aria-label="运行 Python 文件"
            >
              <FiZap className="w-3 h-3" />
              {runOutput?.running ? "运行中..." : "运行"}
            </button>
          )}
          {isPreviewable(currentTab.language) && (
            <button
              onClick={() => setPreviewMode((prev) => !prev)}
              className="flex items-center gap-1 px-2.5 py-0.5 text-xs bg-surface-hover text-text-secondary rounded hover:bg-surface-active hover:text-text transition-all ml-2 flex-shrink-0"
              title={previewMode ? "切换到代码视图" : "切换到预览视图"}
              aria-label={previewMode ? "切换到代码视图" : "切换到预览视图"}
            >
              {previewMode ? <FiCode className="w-3 h-3" /> : <FiEye className="w-3 h-3" />}
              {previewMode ? "代码" : "预览"}
            </button>
          )}
          {/* 字号控制 */}
          <div className="flex items-center gap-1 ml-2 flex-shrink-0">
            <button
              onClick={() => setFontSize((s) => Math.max(8, s - 1))}
              className="px-1.5 py-0.5 text-text-tertiary hover:text-text hover:bg-surface-hover rounded"
              title="缩小字体 (Ctrl+-)"
              aria-label="缩小字体"
            >
              <span className="text-sm font-bold">A−</span>
            </button>
            <button
              onClick={() => setFontSize(14)}
              className="px-1.5 py-0.5 text-text-tertiary hover:text-text hover:bg-surface-hover rounded min-w-[32px] text-center"
              title="重置字体 (Ctrl+0)"
              aria-label="重置字体"
            >
              {fontSize}px
            </button>
            <button
              onClick={() => setFontSize((s) => Math.min(32, s + 1))}
              className="px-1.5 py-0.5 text-text-tertiary hover:text-text hover:bg-surface-hover rounded"
              title="放大字体 (Ctrl+=)"
              aria-label="放大字体"
            >
              <span className="text-sm font-bold">A+</span>
            </button>
          </div>
        </div>
      )}

      {/* 编辑器 */}
      <div className="flex-1 flex flex-col min-h-0">
        <div className="flex-1 min-h-0">
        {currentTab ? (
          // 工具 Tab：根据 toolComponent 渲染对应的面板组件
          currentTab.tabType === "tool" ? (
            <Suspense fallback={<div className="flex items-center justify-center h-full text-text-tertiary">加载中...</div>}>
              <div className="h-full overflow-auto">
                {currentTab.toolComponent === "PluginManager" && (
                  <PluginManager onClose={() => requestCloseTabs([currentTab.path])} />
                )}
                {currentTab.toolComponent === "MemoryPanel" && (
                  <MemoryPanel onClose={() => requestCloseTabs([currentTab.path])} />
                )}
                {currentTab.toolComponent === "GitPanel" && (
                  <GitPanel onClose={() => requestCloseTabs([currentTab.path])} />
                )}
                {currentTab.toolComponent === "AgentViewPanel" && (
                  <AgentViewPanel onClose={() => requestCloseTabs([currentTab.path])} />
                )}
                {currentTab.toolComponent === "TaskGraphPanel" && (
                  <TaskGraphPanel onClose={() => requestCloseTabs([currentTab.path])} />
                )}
                {currentTab.toolComponent === "ToolBrowser" && (
                  <ToolBrowser onClose={() => requestCloseTabs([currentTab.path])} />
                )}
                {currentTab.toolComponent === "Settings" && (
                  <Settings onClose={() => requestCloseTabs([currentTab.path])} />
                )}
                {currentTab.toolComponent === "SessionHistory" && (
                  <SessionHistory
                    onClose={() => requestCloseTabs([currentTab.path])}
                    onSelectSession={(session) => {
                      // 选中会话：通过全局事件交给 Layout 加载，并关闭本工具 Tab
                      window.dispatchEvent(
                        new CustomEvent("select-session", { detail: session })
                      );
                      requestCloseTabs([currentTab.path]);
                    }}
                  />
                )}
                {currentTab.toolComponent === "ToastHistory" && (
                  <ToastHistory onClose={() => requestCloseTabs([currentTab.path])} />
                )}
              </div>
            </Suspense>
          ) : currentTab.tabType === "image" ? (
            // 图片预览 Tab：居中显示图片（而非编辑器中的二进制乱码）
            <div className="h-full w-full flex items-center justify-center bg-surface overflow-auto p-4">
              {currentTab.imageUrl ? (
                <img
                  src={currentTab.imageUrl}
                  alt={currentTab.name}
                  className="max-w-full max-h-full object-contain rounded shadow-lg shadow-black/20 select-none"
                  draggable={false}
                />
              ) : (
                <div className="text-text-tertiary">图片加载失败</div>
              )}
            </div>
          ) : previewMode && isPreviewable(currentTab.language) ? (
            <FilePreview
              language={currentTab.language}
              content={currentTab.content}
              name={currentTab.name}
              htmlPreviewUrl={htmlPreviewUrl}
            />
          ) : currentTab.isDiffMode && currentTab.diffOriginalContent !== undefined ? (
            <DiffEditor
              height="100%"
              original={currentTab.diffOriginalContent}
              modified={currentTab.content}
              language={currentTab.language}
              theme={monacoTheme}
              options={{
                // DiffEditor 仅用于审查变更，设为只读避免用户编辑丢失
                // （DiffEditor 未绑定 onChange，编辑不会回写到 tab.content）
                readOnly: true,
                renderSideBySide: diffViewMode === "split",
                fontSize,
                fontFamily: '"JetBrains Mono", "Fira Code", monospace',
                minimap: { enabled: true },
                scrollBeyondLastLine: false,
                wordWrap: "on",
                automaticLayout: true,
                padding: { top: 8 },
                lineNumbers: "on",
                renderLineHighlight: "line",
                bracketPairColorization: { enabled: true },
              }}
            />
          ) : (
            <Editor
              height="100%"
              path={toModelUri(currentTab.path)}
              language={currentTab.language}
              value={currentTab.content}
              onChange={handleEditorChange}
              onMount={handleEditorMount}
              theme={monacoTheme}
              options={{
                fontSize,
                fontFamily: '"JetBrains Mono", "Fira Code", monospace',
                minimap: { enabled: true },
                scrollBeyondLastLine: false,
                wordWrap: "on",
                automaticLayout: true,
                padding: { top: 8 },
                lineNumbers: "on",
                renderLineHighlight: "line",
                bracketPairColorization: { enabled: true },
                // 内联补全建议设置
                suggest: {
                  showInlineDetails: true,
                },
              }}
          />
          )
        ) : (
          <div className="flex items-center justify-center h-full text-text-tertiary overflow-auto">
            <div className="text-center max-w-md px-6 py-8">
              <FiCode className="w-16 h-16 mx-auto mb-6 text-primary" />
              <h1 className="text-2xl font-bold text-text mb-2">SinoCode</h1>
              <p className="text-sm text-text-secondary mb-8">中国人的编码神器 - AI 驱动的开发框架</p>

              {/* 快捷键 */}
              <div className="bg-surface-variant rounded-lg p-4 mb-6 text-left">
                <h2 className="text-sm font-semibold text-text mb-3 flex items-center gap-2">
                  <FiZap className="w-4 h-4 text-primary" />
                  快捷键
                </h2>
                <ul className="space-y-2 text-xs text-text-secondary">
                  <li className="flex justify-between">
                    <span>文件搜索</span>
                    <kbd className="px-2 py-0.5 bg-surface rounded text-text">Ctrl+P</kbd>
                  </li>
                  <li className="flex justify-between">
                    <span>内容搜索</span>
                    <kbd className="px-2 py-0.5 bg-surface rounded text-text">Ctrl+Shift+F</kbd>
                  </li>
                  <li className="flex justify-between">
                    <span>切换文件树</span>
                    <kbd className="px-2 py-0.5 bg-surface rounded text-text">Ctrl+B</kbd>
                  </li>
                  <li className="flex justify-between">
                    <span>切换终端</span>
                    <kbd className="px-2 py-0.5 bg-surface rounded text-text">Ctrl+`</kbd>
                  </li>
                </ul>
              </div>

              {/* 快速开始 */}
              <div className="bg-surface-variant rounded-lg p-4 mb-6 text-left">
                <h2 className="text-sm font-semibold text-text mb-3 flex items-center gap-2">
                  <FiInfo className="w-4 h-4 text-primary" />
                  快速开始
                </h2>
                <ul className="space-y-2 text-xs text-text-secondary">
                  <li className="flex items-start gap-2">
                    <FiFolder className="w-3.5 h-3.5 mt-0.5 flex-shrink-0 text-text-tertiary" />
                    <span>从左侧文件树点击文件打开</span>
                  </li>
                  <li className="flex items-start gap-2">
                    <FiSearch className="w-3.5 h-3.5 mt-0.5 flex-shrink-0 text-text-tertiary" />
                    <span>使用 Ctrl+P 快速搜索并打开文件</span>
                  </li>
                  <li className="flex items-start gap-2">
                    <FiTerminal className="w-3.5 h-3.5 mt-0.5 flex-shrink-0 text-text-tertiary" />
                    <span>拖放文件到窗口直接打开</span>
                  </li>
                </ul>
              </div>

              <p className="text-xs text-text-tertiary">
                打开文件或文件夹开始编码
              </p>
            </div>
          </div>
        )}
        </div>{/* 关闭编辑器/预览内容区 */}

        {/* Python 运行输出面板 */}
        {runOutput && (
          <div
            className="border-t border-divider bg-surface-secondary flex flex-col flex-shrink-0"
            style={{ height: 200 }}
          >
            <div className="flex items-center justify-between px-3 py-1 text-xs text-text-secondary border-b border-border flex-shrink-0">
              <span className="flex items-center gap-1.5">
                <FiTerminal className="w-3 h-3" />
                Python 输出
                {runOutput.running && <span className="text-accent">运行中...</span>}
              </span>
              <button
                onClick={() => setRunOutput(null)}
                className="p-0.5 hover:bg-surface-active rounded"
                aria-label="关闭运行输出"
                title="关闭"
              >
                <FiX className="w-3 h-3" />
              </button>
            </div>
            <div className="flex-1 overflow-auto px-3 py-2 text-xs font-mono text-text whitespace-pre-wrap">
              {runOutput.running ? "正在运行..." : runOutput.output}
            </div>
          </div>
        )}
      </div>

      {/* Ctrl+K 内联编辑输入框 */}
      {inlineEdit.mode === "input" && (
        <InlineEditInput
          position={inlineEdit.position}
          onSubmit={handleInlineEditSubmit}
          onCancel={handleInlineEditReject}
          loading={inlineEdit.loading}
        />
      )}
      {/* Ctrl+K 内联编辑 Diff 预览 */}
      {inlineEdit.mode === "diff" && (
        <InlineEditDiff
          position={inlineEdit.position}
          originalText={inlineEdit.originalText}
          modifiedText={inlineEdit.modifiedText}
          onAccept={handleInlineEditAccept}
          onReject={handleInlineEditReject}
        />
      )}
      {/* Shift+F12 引用列表 */}
      {refsWidget.open && (
        <ReferencesWidget
          position={refsWidget.position}
          references={refsWidget.references}
          onJumpTo={(filePath, line) => {
            window.dispatchEvent(new CustomEvent("open-file", { detail: filePath }));
            setTimeout(() => editorRef.current?.revealLineInCenter(line), 200);
          }}
          onClose={() => setRefsWidget(prev => ({ ...prev, open: false }))}
        />
      )}

      {/* 关闭未保存标签页的确认对话框 */}
      <ConfirmDialog
        open={pendingClosePaths !== null}
        title="确认关闭"
        message={(() => {
          const names = (pendingClosePaths ?? [])
            .map((p) => tabsRef.current.find((t) => t.path === p)?.name ?? "")
            .filter(Boolean);
          if (names.length <= 1) {
            return `"${names[0] ?? ""}" 有未保存的修改，确定要关闭吗？`;
          }
          return `"${names.join("、")}" 等 ${names.length} 个文件有未保存的修改，确定要关闭吗？`;
        })()}
        onConfirm={() => {
          const paths = pendingClosePaths ?? [];
          setPendingClosePaths(null);
          confirmCloseTabs(paths);
        }}
        onCancel={() => setPendingClosePaths(null)}
      />
    </div>
  );
}
