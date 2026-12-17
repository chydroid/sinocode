// 资源管理器 ↔ 编辑器/LLM 的「当前文件」联动信号。
//
// 单一事实来源放在模块级变量里（而不是只靠 window 事件）：
// FileTree 在隐藏文件树 / 仪表盘 / 专注模式下会被卸载，重新挂载时仍能从
// getActiveFileLink() 读到最近一次当前文件并补齐展开/高亮；事件只负责
// 通知已挂载的 FileTree 立即响应。

export const ACTIVE_FILE_CHANGED_EVENT = "active-file-changed";

let activeFileLink: string | null = null;

/// 通知资源管理器「当前文件」已切换（用户切换标签、编辑器自动进入 diff、LLM 开始编辑等）。
///
/// 同一路径重复调用默认是空操作（编辑器每个渲染周期都会调一次，去重避免白跑展开逻辑）；
/// `force=true` 用于「路径没变但树需要重新对齐」的场景——LLM 再次编辑同一个文件、
/// 或文件操作后树已刷新（新目录/新文件此前不在树里，必须重放一次联动才能展开并高亮）。
export function setActiveFileLink(path: string | null, force = false): void {
  const unchanged =
    path === null || activeFileLink === null
      ? path === activeFileLink
      : normalizePathForCompare(path) === normalizePathForCompare(activeFileLink);
  if (unchanged && !force) return;
  activeFileLink = path;
  window.dispatchEvent(new CustomEvent(ACTIVE_FILE_CHANGED_EVENT, { detail: path }));
}

export function getActiveFileLink(): string | null {
  return activeFileLink;
}

/// 去除 Windows canonicalize 产生的 verbatim 前缀（`\\?\D:\...` / `\\?\UNC\...`），
/// 统一成 `D:/...` / `//server/share/...` 形式。
function stripVerbatimPrefix(p: string): string {
  if (p.startsWith("//?/UNC/")) return `//${p.slice(8)}`;
  if (p.startsWith("//?/")) return p.slice(4);
  return p;
}

/// 比较用的路径归一化：统一分隔符、去掉重复/末尾斜杠、去 verbatim 前缀；
/// Windows 盘符路径按大小写不敏感处理（Linux 路径保留大小写敏感性）。
export function normalizePathForCompare(path: string): string {
  let p = path.trim().replace(/\\/g, "/").replace(/\/+/g, "/");
  p = stripVerbatimPrefix(p);
  if (p.length > 1 && p.endsWith("/")) p = p.slice(0, -1);
  if (/^[A-Za-z]:\//.test(p) || p.startsWith("//")) p = p.toLowerCase();
  return p;
}

export function sameFilePath(a: string, b: string): boolean {
  return normalizePathForCompare(a) === normalizePathForCompare(b);
}

function isAbsolutePath(path: string): boolean {
  return /^[A-Za-z]:\//.test(path) || path.startsWith("/");
}

/// 把任意路径解析成绝对路径（统一 `/` 分隔符并消解 `.` / `..`）。
/// 相对路径基于 basePath 解析；缺少 basePath 时返回 null。
export function resolvePathForLink(path: string, basePath?: string): string | null {
  let s = path.trim().replace(/\\/g, "/");
  if (!s) return null;
  if (!isAbsolutePath(s)) {
    if (!basePath) return null;
    s = `${basePath.trim().replace(/\\/g, "/").replace(/\/+$/, "")}/${s}`;
  }
  let prefix = "";
  if (/^[A-Za-z]:\//.test(s)) {
    prefix = s.slice(0, 2);
    s = s.slice(2);
  }
  const parts: string[] = [];
  for (const seg of s.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      parts.pop();
      continue;
    }
    parts.push(seg);
  }
  return `${prefix}/${parts.join("/")}`;
}

/// 返回 filePath 相对 rootPath 的路径段（含文件名）；不在根目录内时返回 null。
/// 例：("D:/proj/src/run_command.rs", "D:/proj") → ["src", "run_command.rs"]。
export function relativePathUnderRoot(
  filePath: string,
  rootPath: string
): string[] | null {
  const fileAbs = resolvePathForLink(filePath);
  const rootAbs = resolvePathForLink(rootPath);
  if (!fileAbs || !rootAbs) return null;
  const fileKey = normalizePathForCompare(fileAbs);
  const rootKey = normalizePathForCompare(rootAbs);
  if (fileKey === rootKey) return [];
  if (!fileKey.startsWith(`${rootKey}/`)) return null;
  const fileParts = fileAbs.split("/").filter(Boolean);
  const rootParts = rootAbs.split("/").filter(Boolean);
  return fileParts.slice(rootParts.length);
}

/// 取 path 的祖先链（含自身），depth 为它相对项目根的层数。
///
/// 直接对**路径字符串**做前缀推导，而不是遍历已加载的 `dirChildren` 缓存：
/// 缓存可能落后（LLM 刚建目录、树还没刷新），靠缓存遍历会拿不到祖先，
/// 展开集合里只剩目标目录本身，子行因为没有展开的父行而不可见。
///
/// 分隔符沿用 path 自身的写法（后端 `entry.path()` 在 Windows 上是 `\`），
/// 这样产出的字符串能直接命中 `expandedDirs.has(entry.path)`。
export function ancestorChainOfPath(path: string, depth: number): string[] {
  if (depth <= 0) return [];
  const sep = path.includes("\\") ? "\\" : "/";
  const parts = path.split(/[\\/]+/).filter(Boolean);
  if (parts.length < depth) return [];
  const splitAt = parts.length - depth;
  let acc = parts.slice(0, splitAt).join(sep);
  const chain: string[] = [];
  for (const seg of parts.slice(splitAt)) {
    acc = `${acc}${sep}${seg}`;
    chain.push(acc);
  }
  return chain;
}
