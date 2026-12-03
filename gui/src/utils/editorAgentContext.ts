/**
 * 编辑器上下文 → Agent 输入的格式化工具。
 *
 * 借鉴 OpenIDEA 的 `AgentContextSource`：上下文来源只负责在用户选择的时刻
 * 解析出可粘贴的块，不直接改写模型请求。SinoCode 仍沿用 textarea 的 `@` 引用
 * 协议，因此这里输出的是 Markdown 文本块，由 ChatPanel 插入输入框。
 */

export interface DiagnosticContextItem {
  severity: string;
  message: string;
  line: number;
  column: number;
  filePath?: string;
}

export interface SelectionContext {
  path: string;
  language?: string;
  text: string;
  startLine: number;
  endLine: number;
}

const MAX_BLOCK_CHARS = 24_000;
const MAX_DIAGNOSTICS = 60;

function truncate(text: string): string {
  if (text.length <= MAX_BLOCK_CHARS) return text;
  return `${text.slice(0, MAX_BLOCK_CHARS)}\n…（已截断，原始 ${text.length} 字符）`;
}

/** 把绝对路径转成更适合模型引用的工作区相对路径。 */
export function relativeToRoot(path: string, root: string): string {
  const normalizedPath = path.replace(/\\/g, "/");
  const normalizedRoot = root.replace(/\\/g, "/").replace(/\/+$/, "");
  if (!normalizedRoot) return normalizedPath;
  const prefix = `${normalizedRoot}/`;
  return normalizedPath.startsWith(prefix) ? normalizedPath.slice(prefix.length) : normalizedPath;
}

function fenced(text: string, language?: string): string {
  const trimmed = text.trimEnd();
  const lang = language?.replace(/[^a-zA-Z0-9+#-]/g, "") || "";
  const fence = trimmed.includes("```") ? "````" : "```";
  return `${fence}${lang}\n${trimmed}\n${fence}`;
}

/** 当前选区 → 带路径/行号的 Markdown 块；无内容时返回 null。 */
export function formatSelectionContext(
  selection: SelectionContext | null,
  root = ""
): string | null {
  if (!selection || !selection.text.trim()) return null;
  const path = relativeToRoot(selection.path, root);
  const location = selection.startLine === selection.endLine
    ? `第 ${selection.startLine} 行`
    : `第 ${selection.startLine}-${selection.endLine} 行`;
  return truncate(`@selection ${path}（${location}）：\n${fenced(selection.text, selection.language)}`);
}

/** 项目诊断 → `path:line:col: severity: message` 行，错误优先。 */
export function formatProblemsContext(
  diagnostics: DiagnosticContextItem[],
  root = "",
  max = MAX_DIAGNOSTICS
): string | null {
  const rows = diagnostics
    .filter((item) => item.severity === "error" || item.severity === "warning")
    .map((item) => {
      const path = item.filePath ? relativeToRoot(item.filePath, root) : "当前文件";
      const message = item.message.split("\n")[0] || item.message;
      return {
        severity: item.severity,
        text: `${path}:${item.line}:${item.column}: ${item.severity}: ${message}`,
      };
    });
  if (!rows.length) return null;
  rows.sort((a, b) => Number(a.severity !== "error") - Number(b.severity !== "error"));
  const shown = rows.slice(0, max).map((row) => row.text);
  if (rows.length > max) shown.push(`…（另有 ${rows.length - max} 条）`);
  return truncate(shown.join("\n"));
}

/** 打开文件列表 → 逐行 `@file:path` 引用，可直接复用现有文件引用解析。 */
export function formatOpenFilesContext(paths: string[], root = ""): string | null {
  const unique = [...new Set(paths.map((path) => relativeToRoot(path, root)).filter(Boolean))];
  if (!unique.length) return null;
  return truncate(unique.map((path) => `@file:${path}`).join("\n"));
}
