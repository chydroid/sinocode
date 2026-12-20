import { useState, useEffect, useCallback, memo, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { toast } from "./Toast";
import { ConfirmDialog } from "./ConfirmDialog";
import { accessibleClick } from "../utils/a11y";
import { extractFilePaths } from "../utils/editorFilePaths";
import { isFileEditingTool } from "../utils/toolRegistry";
import {
  ACTIVE_FILE_CHANGED_EVENT,
  ancestorChainOfPath,
  getActiveFileLink,
  normalizePathForCompare,
  relativePathUnderRoot,
  resolvePathForLink,
  setActiveFileLink,
} from "../utils/activeFileLink";
import {
  FiFolder,
  FiFile,
  FiFileText,
  FiCode,
  FiSettings,
  FiHash,
  FiChevronRight,
  FiChevronDown,
  FiPlus,
  FiTrash2,
  FiFolderPlus,
  FiRefreshCw,
  FiClock,
  FiEdit3,
  FiCopy,
  FiScissors,
  FiClipboard,
  FiExternalLink,
  FiLink,
  FiTerminal,
  FiDatabase,
  FiBox,
  FiLock,
  FiPackage,
  FiShield,
  FiImage,
  FiVideo,
  FiMusic,
  FiArchive,
  FiCpu,
  FiGitBranch,
  FiMessageSquare,
} from "react-icons/fi";
import type { FileEntry, AppConfig } from "../types";

const normalizeFileEntries = (value: unknown): FileEntry[] =>
  Array.isArray(value) ? (value as FileEntry[]) : [];

// 根据文件扩展名/文件名获取彩色图标
// 按文件类型分配鲜明颜色，便于在文件树中快速识别
function getFileIcon(filename: string) {
  const lower = filename.toLowerCase();
  const ext = lower.split(".").pop() || "";

  // 1) 特殊文件名（无扩展名或语义特殊的文件）
  switch (lower) {
    case "dockerfile":
      return <FiBox className="w-4 h-4 text-blue-400 flex-shrink-0" />;
    case "makefile":
      return <FiSettings className="w-4 h-4 text-amber-400 flex-shrink-0" />;
    case "license":
    case "license.md":
    case "license.txt":
      return <FiShield className="w-4 h-4 text-yellow-400 flex-shrink-0" />;
    case "readme":
    case "readme.md":
    case "readme.txt":
      return <FiFileText className="w-4 h-4 text-sky-300 flex-shrink-0" />;
    case "package.json":
      return <FiPackage className="w-4 h-4 text-red-400 flex-shrink-0" />;
    case "cargo.toml":
      return <FiPackage className="w-4 h-4 text-orange-400 flex-shrink-0" />;
    case "cargo.lock":
      return <FiLock className="w-4 h-4 text-orange-300 flex-shrink-0" />;
    case "package-lock.json":
    case "yarn.lock":
    case "pnpm-lock.yaml":
      return <FiLock className="w-4 h-4 text-gray-500 flex-shrink-0" />;
    case ".gitignore":
    case ".gitattributes":
      return <FiGitBranch className="w-4 h-4 text-orange-400 flex-shrink-0" />;
    case ".env":
    case ".env.local":
    case ".env.production":
    case ".env.development":
      return <FiSettings className="w-4 h-4 text-lime-400 flex-shrink-0" />;
  }

  // 2) 按扩展名匹配
  switch (ext) {
    // === 编程语言 ===
    case "rs":
      return <FiSettings className="w-4 h-4 text-orange-400 flex-shrink-0" />;
    case "ts":
    case "tsx":
      return <FiCode className="w-4 h-4 text-blue-400 flex-shrink-0" />;
    case "js":
    case "jsx":
    case "mjs":
    case "cjs":
      return <FiCode className="w-4 h-4 text-yellow-400 flex-shrink-0" />;
    case "py":
    case "pyw":
      return <FiCode className="w-4 h-4 text-green-400 flex-shrink-0" />;
    case "go":
      return <FiCode className="w-4 h-4 text-cyan-400 flex-shrink-0" />;
    case "java":
      return <FiCode className="w-4 h-4 text-red-400 flex-shrink-0" />;
    case "kt":
    case "kts":
      return <FiCode className="w-4 h-4 text-purple-400 flex-shrink-0" />;
    case "swift":
      return <FiCode className="w-4 h-4 text-orange-500 flex-shrink-0" />;
    case "c":
    case "h":
      return <FiCode className="w-4 h-4 text-blue-500 flex-shrink-0" />;
    case "cpp":
    case "cc":
    case "cxx":
    case "hpp":
    case "hxx":
      return <FiCode className="w-4 h-4 text-blue-400 flex-shrink-0" />;
    case "cs":
      return <FiCode className="w-4 h-4 text-purple-500 flex-shrink-0" />;
    case "php":
      return <FiCode className="w-4 h-4 text-indigo-400 flex-shrink-0" />;
    case "rb":
      return <FiCode className="w-4 h-4 text-red-500 flex-shrink-0" />;
    case "scala":
    case "sc":
      return <FiCode className="w-4 h-4 text-red-400 flex-shrink-0" />;
    case "lua":
      return <FiCode className="w-4 h-4 text-blue-400 flex-shrink-0" />;
    case "r":
      return <FiCode className="w-4 h-4 text-blue-500 flex-shrink-0" />;
    case "dart":
      return <FiCode className="w-4 h-4 text-cyan-500 flex-shrink-0" />;
    case "zig":
      return <FiCode className="w-4 h-4 text-orange-400 flex-shrink-0" />;
    case "ex":
    case "exs":
      return <FiCode className="w-4 h-4 text-purple-400 flex-shrink-0" />;
    case "clj":
    case "cljs":
      return <FiCode className="w-4 h-4 text-emerald-400 flex-shrink-0" />;
    case "hs":
      return <FiCode className="w-4 h-4 text-purple-500 flex-shrink-0" />;

    // === Shell / 脚本 ===
    case "sh":
    case "bash":
    case "zsh":
    case "fish":
      return <FiTerminal className="w-4 h-4 text-green-500 flex-shrink-0" />;
    case "ps1":
    case "psm1":
      return <FiTerminal className="w-4 h-4 text-blue-400 flex-shrink-0" />;
    case "bat":
    case "cmd":
      return <FiTerminal className="w-4 h-4 text-amber-500 flex-shrink-0" />;
    case "sql":
      return <FiDatabase className="w-4 h-4 text-pink-400 flex-shrink-0" />;
    case "pl":
    case "pm":
      return <FiCode className="w-4 h-4 text-indigo-500 flex-shrink-0" />;

    // === 配置 / 数据格式 ===
    case "json":
      return <FiHash className="w-4 h-4 text-amber-400 flex-shrink-0" />;
    case "yaml":
    case "yml":
      return <FiHash className="w-4 h-4 text-purple-300 flex-shrink-0" />;
    case "toml":
      return <FiHash className="w-4 h-4 text-orange-300 flex-shrink-0" />;
    case "xml":
    case "plist":
      return <FiHash className="w-4 h-4 text-green-300 flex-shrink-0" />;
    case "ini":
    case "cfg":
    case "conf":
    case "config":
      return <FiSettings className="w-4 h-4 text-gray-400 flex-shrink-0" />;
    case "csv":
    case "tsv":
      return <FiHash className="w-4 h-4 text-emerald-300 flex-shrink-0" />;
    case "lock":
      return <FiLock className="w-4 h-4 text-gray-500 flex-shrink-0" />;

    // === 文档 ===
    case "md":
    case "mdx":
    case "markdown":
      return <FiFileText className="w-4 h-4 text-sky-300 flex-shrink-0" />;
    case "txt":
    case "log":
      return <FiFileText className="w-4 h-4 text-text-secondary flex-shrink-0" />;
    case "pdf":
      return <FiFileText className="w-4 h-4 text-red-500 flex-shrink-0" />;
    case "rst":
    case "adoc":
      return <FiFileText className="w-4 h-4 text-sky-400 flex-shrink-0" />;
    case "rtf":
      return <FiFileText className="w-4 h-4 text-purple-300 flex-shrink-0" />;

    // === 前端 / 标记 ===
    case "html":
    case "htm":
      return <FiCode className="w-4 h-4 text-orange-400 flex-shrink-0" />;
    case "css":
      return <FiCode className="w-4 h-4 text-blue-400 flex-shrink-0" />;
    case "scss":
    case "sass":
      return <FiCode className="w-4 h-4 text-pink-400 flex-shrink-0" />;
    case "less":
      return <FiCode className="w-4 h-4 text-blue-300 flex-shrink-0" />;
    case "vue":
      return <FiCode className="w-4 h-4 text-green-400 flex-shrink-0" />;
    case "svelte":
      return <FiCode className="w-4 h-4 text-orange-500 flex-shrink-0" />;
    case "astro":
      return <FiCode className="w-4 h-4 text-purple-500 flex-shrink-0" />;

    // === 数据库 ===
    case "sqlite":
    case "sqlite3":
    case "db":
    case "mdb":
      return <FiDatabase className="w-4 h-4 text-indigo-300 flex-shrink-0" />;

    // === 图片 ===
    case "png":
    case "jpg":
    case "jpeg":
    case "gif":
    case "svg":
    case "webp":
    case "ico":
    case "bmp":
    case "tiff":
    case "tif":
      return <FiImage className="w-4 h-4 text-pink-400 flex-shrink-0" />;

    // === 视频 ===
    case "mp4":
    case "mkv":
    case "mov":
    case "avi":
    case "webm":
    case "flv":
    case "wmv":
      return <FiVideo className="w-4 h-4 text-purple-400 flex-shrink-0" />;

    // === 音频 ===
    case "mp3":
    case "wav":
    case "flac":
    case "ogg":
    case "aac":
    case "m4a":
      return <FiMusic className="w-4 h-4 text-purple-300 flex-shrink-0" />;

    // === 压缩包 ===
    case "zip":
    case "tar":
    case "gz":
    case "tgz":
    case "rar":
    case "7z":
    case "bz2":
    case "xz":
      return <FiArchive className="w-4 h-4 text-amber-500 flex-shrink-0" />;

    // === 字体 ===
    case "ttf":
    case "otf":
    case "woff":
    case "woff2":
      return <FiFileText className="w-4 h-4 text-gray-400 flex-shrink-0" />;

    // === 二进制 / 可执行 ===
    case "exe":
    case "dll":
    case "so":
    case "dylib":
    case "bin":
    case "obj":
    case "o":
    case "a":
    case "lib":
      return <FiCpu className="w-4 h-4 text-gray-500 flex-shrink-0" />;

    default:
      return <FiFile className="w-4 h-4 text-text-tertiary flex-shrink-0" />;
  }
}

// 右键菜单项
interface ContextMenuItem {
  label: string;
  icon: React.ReactNode;
  onClick: () => void;
  danger?: boolean;
  separator?: boolean; // R16-DEEP-037: 分隔符
  disabled?: boolean;  // R16-DEEP-037: 禁用状态
}

// 文件树节点组件（递归渲染，使用 memo 避免不必要的重渲染）
interface FileTreeNodeProps {
  entry: FileEntry;
  depth: number;
  expandedDirs: Set<string>;
  dirChildren: Map<string, FileEntry[]>;
  onToggleDir: (path: string) => void;
  onContextMenu: (e: React.MouseEvent, entry: FileEntry) => void;
  /// 当前联动文件（已归一化的比较键）；仅文件行高亮
  activeFileKey: string | null;
}

const FileTreeNode = memo(function FileTreeNode({
  entry,
  depth,
  expandedDirs,
  dirChildren,
  onToggleDir,
  onContextMenu,
  activeFileKey,
}: FileTreeNodeProps) {
  const isExpanded = expandedDirs.has(entry.path);
  const isActiveFile =
    !entry.is_dir &&
    activeFileKey !== null &&
    normalizePathForCompare(entry.path) === activeFileKey;
  const rowRef = useRef<HTMLDivElement | null>(null);

  // 当前文件行滚动到可见区域：目录展开后目标行可能在可视区外，
  // 仅靠展开 + 高亮仍要用户手动找，长目录尤其明显。
  useEffect(() => {
    if (isActiveFile) {
      rowRef.current?.scrollIntoView?.({ block: "nearest" });
    }
  }, [isActiveFile]);

  return (
    <div key={entry.path}>
      <div
        ref={rowRef}
        className={`group file-tree-row flex items-center gap-1.5 px-2 py-[2px] leading-[19px] cursor-pointer text-[13px] ${
          isActiveFile
            ? "file-tree-active-file"
            : "text-text-secondary hover:bg-surface-hover hover:text-text"
        } rounded-md mx-1 select-none transition-colors`}
        style={{ paddingLeft: `${depth * 16 + 8}px` }}
        aria-expanded={entry.is_dir ? isExpanded : undefined}
        aria-current={isActiveFile ? "true" : undefined}
        data-active-file={isActiveFile ? "true" : undefined}
        {...accessibleClick(() => {
          if (entry.is_dir) {
            onToggleDir(entry.path);
          } else {
            window.dispatchEvent(
              new CustomEvent("open-file", { detail: entry.path })
            );
          }
        })}
        onContextMenu={(e) => onContextMenu(e, entry)}
      >
        {entry.is_dir ? (
          <>
            {isExpanded ? (
              <FiChevronDown className="w-4 h-4 text-text-secondary flex-shrink-0" />
            ) : (
              <FiChevronRight className="w-4 h-4 text-text-secondary flex-shrink-0" />
            )}
            <FiFolder className="w-4 h-4 text-warning flex-shrink-0" />
          </>
        ) : (
          <>
            <span className="w-3 flex-shrink-0" />
            {getFileIcon(entry.name)}
          </>
        )}
        <span className="truncate ml-1">{entry.name}</span>
      </div>
      {/* 递归渲染子目录 */}
      {entry.is_dir && isExpanded && dirChildren.has(entry.path) && (
        <div>
          {dirChildren.get(entry.path)!.map((child) => (
            <FileTreeNode
              key={child.path}
              entry={child}
              depth={depth + 1}
              expandedDirs={expandedDirs}
              dirChildren={dirChildren}
              onToggleDir={onToggleDir}
              onContextMenu={onContextMenu}
              activeFileKey={activeFileKey}
            />
          ))}
        </div>
      )}
    </div>
  );
}, (prev, next) => {
  // R16-DEEP-036: 修复二级及更深目录无法展开的 bug
  // 原比较函数只检查当前节点的展开状态，不检查 expandedDirs/dirChildren 引用变化。
  // 当二级目录展开时，一级目录的展开状态和子目录列表未变，一级节点不重渲染，
  // 导致二级节点接收不到新的 expandedDirs prop，无法展开。
  // 修复：当 expandedDirs 或 dirChildren 引用变化时，所有节点都重渲染。
  // 对于中等规模文件树（几百个文件），性能开销可接受。
  return (
    prev.entry.path === next.entry.path &&
    prev.depth === next.depth &&
    prev.expandedDirs === next.expandedDirs &&
    prev.dirChildren === next.dirChildren &&
    prev.onToggleDir === next.onToggleDir &&
    prev.onContextMenu === next.onContextMenu &&
    prev.activeFileKey === next.activeFileKey
  );
});

export default function FileTree() {
  const [files, setFiles] = useState<FileEntry[]>([]);
  const filesRef = useRef(files);
  const [expandedDirs, setExpandedDirs] = useState<Set<string>>(new Set());
  const expandedDirsRef = useRef(expandedDirs);
  const [dirChildren, setDirChildren] = useState<Map<string, FileEntry[]>>(new Map());
  const dirChildrenRef = useRef(dirChildren);
  const [rootPath, setRootPath] = useState<string>("");
  const rootPathRef = useRef(rootPath);
  const [refreshing, setRefreshing] = useState(false);
  const refreshingRef = useRef(refreshing);
  const autoRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 当前联动高亮的文件（归一化比较键，null=无高亮）
  const [activeFileKey, setActiveFileKey] = useState<string | null>(null);
  // 快速连续切换文件时丢弃过期的异步展开结果
  const linkRequestSeqRef = useRef(0);

  // 保持 ref 与 state 同步，供稳定回调使用
  useEffect(() => { rootPathRef.current = rootPath; }, [rootPath]);
  useEffect(() => { filesRef.current = files; }, [files]);
  useEffect(() => { expandedDirsRef.current = expandedDirs; }, [expandedDirs]);
  useEffect(() => { dirChildrenRef.current = dirChildren; }, [dirChildren]);
  useEffect(() => { refreshingRef.current = refreshing; }, [refreshing]);

  // 启动时从配置恢复项目根目录
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const cfg = await invoke<AppConfig>("get_config");
        // 加载最近打开项目列表，供「从历史项目中打开」下拉菜单使用
        if (!cancelled) {
          setRecentProjects(cfg.recent_projects || []);
        }
        // 新窗口（第二个实例）在打开项目前 `project_root` 为空，后端按本窗口根
        // 的口径暴露（见 state::expose_project_root），这里自然就是空项目状态；
        // 一旦通过「从历史项目中打开」拿到项目，必须照常加载。旧实现用
        // `!cfg.is_second_instance` 一律跳过，导致新窗口文件树永远为空。
        if (!cancelled && cfg.project_root) {
          setRootPath(cfg.project_root);
        }
      } catch (e) {
        console.error("加载项目根目录失败:", e);
      }
    })();
    return () => { cancelled = true; };
  }, []);

  // 从历史项目中打开（下拉菜单）
  const [showHistory, setShowHistory] = useState(false);
  const [historyPos, setHistoryPos] = useState({ x: 0, y: 0 });
  const [recentProjects, setRecentProjects] = useState<string[]>([]);
  const historyBtnRef = useRef<HTMLButtonElement>(null);
  // 下拉菜单打开时，根据按钮位置计算浮动坐标
  useEffect(() => {
    if (!showHistory) return;
    const updatePos = () => {
      const btn = historyBtnRef.current;
      if (!btn) return;
      const rect = btn.getBoundingClientRect();
      setHistoryPos({ x: rect.left, y: rect.bottom + 4 });
    };
    updatePos();
    window.addEventListener("resize", updatePos);
    window.addEventListener("scroll", updatePos, true);
    return () => {
      window.removeEventListener("resize", updatePos);
      window.removeEventListener("scroll", updatePos, true);
    };
  }, [showHistory]);
  // 右键菜单
  const [contextMenu, setContextMenu] = useState<{
    x: number;
    y: number;
    entry: FileEntry;
  } | null>(null);

  // 新建文件/文件夹对话框
  const [newItemDialog, setNewItemDialog] = useState<{
    type: "file" | "folder";
    parentPath: string;
  } | null>(null);
  const [newItemName, setNewItemName] = useState("");
  const [deleteConfirm, setDeleteConfirm] = useState<{ path: string; name: string } | null>(null);
  // R16-DEEP-037: 剪贴板状态（复制/剪切）
  const [clipboard, setClipboard] = useState<{ path: string; operation: "copy" | "cut" } | null>(null);
  // R16-DEEP-037: 重命名对话框状态
  const [renameDialog, setRenameDialog] = useState<{ path: string; name: string; isDir: boolean } | null>(null);
  const [renameValue, setRenameValue] = useState("");

  // 加载根目录文件列表
  const loadRootFiles = useCallback(async (path: string) => {
    const entries = normalizeFileEntries(await invoke("list_files", { path }));
    // 类型守卫：后端契约变化或 mock 返回 null/对象时 setFiles 后 map 会崩
    setFiles(entries);
  }, []);

  // 刷新整棵树：根目录 + 所有已展开目录
  //
  // 根一律现取后端权威 project_root（state.project_root），不信任本地 rootPath：
  // 多窗口 / 从历史项目打开 / 配置热重载会让后端根随时切换，而前端 rootPath 靠
  // config-changed 异步同步，FileTree 在仪表盘 / 专注模式下被卸载时还会错过事件。
  // 二者一旦分叉，用陈旧 rootPath 调 list_files 就会被后端判为「逃逸项目根目录」
  //（util.rs validate_path_within_root，与权限模式无关），每次 agent 文件操作都弹红错。
  // manual=true（用户点刷新按钮）失败时才提示；后台自动刷新静默，避免反复打断用户。
  const refreshTree = useCallback(async (manual = false) => {
    if (refreshingRef.current) return;
    setRefreshing(true);
    try {
      const cfg = await invoke<AppConfig>("get_config");
      const authoritativeRoot: string = cfg.project_root || "";
      if (!authoritativeRoot) return;
      // 后端根已切换：同步本地 rootPath，并丢弃旧根下已失效的展开子目录路径。
      if (rootPathRef.current !== authoritativeRoot) {
        rootPathRef.current = authoritativeRoot;
        setRootPath(authoritativeRoot);
        setExpandedDirs(new Set());
        setDirChildren(new Map());
      }
      await loadRootFiles(authoritativeRoot);
      // 复制当前展开集合（清空后为空），避免在异步过程中状态变化导致问题
      const dirs = Array.from(expandedDirsRef.current);
      const results = await Promise.allSettled(
        dirs.map(async (dir) => {
          const entries = normalizeFileEntries(await invoke("list_files", { path: dir }));
          return { dir, entries } as { dir: string; entries: FileEntry[] };
        })
      );
      setDirChildren((prev) => {
        const next = new Map(prev);
        for (const result of results) {
          if (result.status === "fulfilled") {
            next.set(result.value.dir, result.value.entries);
          }
        }
        return next;
      });
    } catch (e) {
      console.error("刷新文件树失败:", e);
      if (manual) toast("error", `刷新文件树失败: ${e}`);
    } finally {
      setRefreshing(false);
    }
  }, [loadRootFiles]);

  // 手动刷新按钮：失败时保留错误提示，与后台静默刷新区分
  const manualRefresh = useCallback(() => {
    void refreshTree(true);
  }, [refreshTree]);

  // 资源管理器联动：展开目标文件所在目录分支（仅保留这一条分支，其它目录收起）
  // 并高亮该文件。嵌套目录会展开其祖先链，因为文件可见必须逐级展开。
  const linkToFile = useCallback(async (rawPath: string) => {
    const seq = ++linkRequestSeqRef.current;
    let root = rootPathRef.current;
    if (!root) {
      try {
        const cfg = await invoke<AppConfig>("get_config");
        root = cfg.project_root || "";
      } catch {
        return;
      }
      if (!root) return;
    }
    const targetAbs = resolvePathForLink(rawPath, root);
    if (!targetAbs) return;
    const relParts = relativePathUnderRoot(targetAbs, root);
    // 项目根之外的文件（其它项目 / 目录、全局配置）不在本树里：
    // 不展开任何目录、不拉它们的 list_files，并清掉此前可能残留的展开与高亮，
    // 避免树继续指着上一个文件所在的目录分支。
    if (!relParts) {
      setExpandedDirs(new Set());
      setActiveFileKey(null);
      return;
    }
    if (relParts.length === 0) return;
    const dirParts = relParts.slice(0, -1);
    const targetKey = normalizePathForCompare(targetAbs);
    // Windows 盘符路径大小写不敏感；Linux 路径按原名精确匹配
    const caseInsensitive =
      /^[A-Za-z]:\//.test(root.replace(/\\/g, "/")) || root.includes("\\");
    const namesMatch = (a: string, b: string) =>
      caseInsensitive ? a.toLowerCase() === b.toLowerCase() : a === b;

    // 关键：展开集合里存的必须是**后端返回的原始 entry.path**。
    // 后端 entry.path() 在 Windows 上是 `D:\proj\src`，与前端拼出的 `D:/proj/src`
    // 字节不同；若用字符串推导的路径入集合，`expandedDirs.has(entry.path)` 恒为假，
    // 目录根本不会展开。所以这里逐级下钻取真实条目：缓存缺失就现拉一次。
    const chainPaths: string[] = [];
    let levelEntries: FileEntry[] = filesRef.current;
    let levelPath = root;
    let levelLoaded = levelEntries.length > 0;
    let missing = false;
    for (const dirPart of dirParts) {
      if (seq !== linkRequestSeqRef.current) return;
      if (!levelLoaded) {
        try {
          levelEntries = normalizeFileEntries(await invoke("list_files", { path: levelPath }));
          if (seq !== linkRequestSeqRef.current) return;
          levelLoaded = true;
        } catch {
          missing = true;
          break;
        }
      }
      const matched =
        levelEntries.find((e) => e.is_dir && e.name === dirPart) ??
        levelEntries.find((e) => e.is_dir && namesMatch(e.name, dirPart));
      if (!matched) {
        missing = true;
        break;
      }
      chainPaths.push(matched.path);
      const cached = dirChildrenRef.current.get(matched.path);
      if (cached) {
        levelEntries = cached;
        levelLoaded = true;
      } else {
        try {
          const entries = normalizeFileEntries(await invoke("list_files", { path: matched.path }));
          if (seq !== linkRequestSeqRef.current) return;
          setDirChildren((prev) => {
            const next = new Map(prev);
            next.set(matched.path, entries);
            return next;
          });
          levelEntries = entries;
          levelLoaded = true;
        } catch {
          // 目录存在但读不到内容：仍展开它，子行稍后由树刷新补齐
          levelEntries = [];
          levelLoaded = true;
        }
      }
      levelPath = matched.path;
    }

    if (missing) {
      // 目录链还没落盘（LLM 正在新建目录）：只展开**已解析出的真实前缀**，
      // 未创建的部分没有行可显示，等 tool_call_finished 后的树刷新重放联动。
      // 不能整体丢弃 chainPaths：`src/newdir/file.rs` 里 `src` 已存在时必须保持展开。
      setExpandedDirs(new Set(chainPaths));
      setActiveFileKey(targetKey);
      return;
    }

    // 目标文件行不在父目录缓存里（新建文件 / 缓存落后）时补拉一次，
    // 否则会出现「目录展开了但文件行不存在」的空展开。
    const targetVisible = levelEntries.some(
      (e) => !e.is_dir && normalizePathForCompare(e.path) === targetKey
    );
    if (!targetVisible) {
      try {
        const entries = normalizeFileEntries(await invoke("list_files", { path: levelPath }));
        if (seq !== linkRequestSeqRef.current) return;
        if (dirParts.length === 0) {
          setFiles(entries);
        } else {
          setDirChildren((prev) => {
            const next = new Map(prev);
            next.set(levelPath, entries);
            return next;
          });
        }
      } catch {
        // 文件尚未落盘：保留展开与高亮键，等树刷新重放
      }
    }
    if (seq !== linkRequestSeqRef.current) return;

    // 同一时间只保留目标文件所在的目录分支（替代而非追加），其它目录全部收起
    setExpandedDirs(new Set(chainPaths));
    setActiveFileKey(targetKey);
  }, []);

  // 当前文件联动：响应编辑器/LLM 发出的切换信号，并在重新挂载时补齐最近状态
  useEffect(() => {
    const handler = (event: Event) => {
      const path = (event as CustomEvent<string | null>).detail;
      if (path) void linkToFile(path);
    };
    window.addEventListener(ACTIVE_FILE_CHANGED_EVENT, handler);
    const current = getActiveFileLink();
    if (current) void linkToFile(current);
    return () => window.removeEventListener(ACTIVE_FILE_CHANGED_EVENT, handler);
  }, [linkToFile]);

  // 初始加载：rootPath 变化时重置并加载根目录
  useEffect(() => {
    if (!rootPath) return;
    let cancelled = false;
    setExpandedDirs(new Set());
    setDirChildren(new Map());
    (async () => {
      try {
        const entries = normalizeFileEntries(await invoke("list_files", { path: rootPath }));
        if (!cancelled) setFiles(entries);
      } catch (e) {
        if (!cancelled) {
          console.error("加载文件列表失败:", e);
          toast("error", `加载文件列表失败: ${e}`);
        }
      }
      // 根目录刚就绪（首次挂载 / 切项目）时补一次联动：上面清空了 expandedDirs，
      // 若此时已有「当前文件」，需要重新展开其目录分支并高亮。
      const current = getActiveFileLink();
      if (!cancelled && current) void linkToFile(current);
    })();
    return () => { cancelled = true; };
  }, [rootPath, linkToFile]);

  // 监听 Agent 文件操作事件，自动刷新文件树
  useEffect(() => {
    let mounted = true;
    let unlisten: UnlistenFn | null = null;

    const setup = async () => {
      unlisten = await listen<{ event_type: string; data: Record<string, unknown> | null }>(
        "agent-event",
        (event) => {
          if (!mounted) return;
          const { event_type, data } = event.payload;
          const toolName = typeof data?.tool_name === "string" ? data.tool_name : "";
          // LLM 开始编辑文件：立即联动资源管理器展开目录并高亮文件
          if (
            event_type === "tool_call_started" &&
            toolName &&
            toolName !== "delete_file" &&
            isFileEditingTool(toolName)
          ) {
            const args = data?.arguments ?? data?.tool_args;
            const paths = extractFilePaths(args);
            // 多文件编辑只能高亮一个：取第一个（主目标）作为当前文件
            const target = paths[0];
            if (target) {
              const resolved = resolvePathForLink(target, rootPathRef.current) ?? target;
              // force：连续编辑同一个文件时路径没变，但树可能刚重建/刷新过，
              // 仍需重放一次展开与高亮。
              setActiveFileLink(resolved, true);
            }
          }
          const isFileOp =
            event_type === "tool_call_finished" &&
            ["edit_file", "create_dir", "delete_file", "move_file", "copy_file"].includes(toolName);
          if (isFileOp) {
            // 防抖：多个文件操作连续发生时只刷新一次
            if (autoRefreshTimerRef.current) {
              clearTimeout(autoRefreshTimerRef.current);
            }
            autoRefreshTimerRef.current = setTimeout(() => {
              autoRefreshTimerRef.current = null;
              // 刷新后重放联动：新建的目录/文件此刻才出现在树里，
              // 不重放就会停在「目录链已展开但目标文件行不存在」的状态。
              // 注意 refreshTree 在 refreshingRef 为真时会直接早退，
              // 因此重放不能挂在它的返回值上——无论如何都要再对齐一次。
              void refreshTree()
                .catch(() => {})
                .finally(() => {
                  const current = getActiveFileLink();
                  if (current) void linkToFile(current);
                });
            }, 300);
          }
        }
      );
    };

    // R11-F14: 补齐 .then 处理，防止组件在 listen() resolve 前已卸载导致监听器泄漏
    setup().then(() => {
      if (!mounted && unlisten) {
        unlisten();
        unlisten = null;
      }
    }).catch((e) => console.error("监听 Agent 事件失败:", e));

    return () => {
      mounted = false;
      if (autoRefreshTimerRef.current) {
        clearTimeout(autoRefreshTimerRef.current);
        autoRefreshTimerRef.current = null;
      }
      unlisten?.();
    };
  }, [refreshTree]);

  // 切换目录展开/折叠
  // R19-FE-001: 使用 ref 读取 expandedDirs/dirChildren，使回调引用稳定（依赖 []），
  // 避免 FileTreeNode 因 onToggleDir 引用变化而全树重渲染
  const toggleDir = useCallback(
    async (path: string) => {
      const isExpanded = expandedDirsRef.current.has(path);
      if (isExpanded) {
        // 折叠该目录及其后代分支，祖先目录仍保留（同一分支内可继续导航）
        const targetKey = normalizePathForCompare(path);
        setExpandedDirs((prev) => {
          const next = new Set<string>();
          for (const dir of prev) {
            const key = normalizePathForCompare(dir);
            if (key === targetKey || key.startsWith(`${targetKey}/`)) continue;
            next.add(dir);
          }
          return next;
        });
      } else {
        // 同一时间只展开一个文件夹分支：`path` 来自后端 entry.path（Windows 是反斜杠），
        // 按它自己的分隔符前缀推导祖先链，结果与后端返回值逐字节一致，
        // 才能命中 expandedDirs.has(entry.path)。
        const depth = relativePathUnderRoot(path, rootPathRef.current)?.length ?? 0;
        const chain = depth > 0 ? ancestorChainOfPath(path, depth) : [path];
        setExpandedDirs(new Set(chain));
      }
      // 展开时加载子目录内容
      if (!isExpanded && !dirChildrenRef.current.has(path)) {
        try {
          const entries = normalizeFileEntries(await invoke("list_files", { path }));
          setDirChildren((prev) => {
            const next = new Map(prev);
            next.set(path, entries);
            return next;
          });
        } catch (e) {
          console.error("加载子目录失败:", e);
        }
      }
    },
    []
  );

  // 右键菜单
  const handleContextMenu = useCallback(
    (e: React.MouseEvent, entry: FileEntry) => {
      e.preventDefault();
      setContextMenu({ x: e.clientX, y: e.clientY, entry });
    },
    []
  );

  // 点击其他区域关闭右键菜单
  useEffect(() => {
    const handleClick = () => { setContextMenu(null); setShowHistory(false); };
    document.addEventListener("click", handleClick);
    return () => document.removeEventListener("click", handleClick);
  }, []);

  // 新建文件
  const handleNewFile = (parentPath?: string) => {
    setNewItemDialog({ type: "file", parentPath: parentPath || rootPath });
    setNewItemName("");
  };

  // 新建文件夹
  const handleNewFolder = (parentPath?: string) => {
    setNewItemDialog({ type: "folder", parentPath: parentPath || rootPath });
    setNewItemName("");
  };

  // 确认新建
  const handleConfirmNew = async () => {
    if (!newItemDialog || !newItemName.trim()) return;
    const trimmedName = newItemName.trim();
    if (/[\\/:*?"<>|]/.test(trimmedName)) {
      toast("error", "文件名不能包含以下字符: \\ / : * ? \" < > |");
      return;
    }
    const parentPath = newItemDialog.parentPath
      ? newItemDialog.parentPath.replace(/[/\\]+$/, "")
      : "";
    const fullPath = parentPath ? `${parentPath}/${trimmedName}` : trimmedName;
    try {
      if (newItemDialog.type === "file") {
        // 新建文件绝不能截断同名已有文件：write_file 后端是裸写覆盖，先在
        // 父目录清单里查重（拿不到清单就放行，交由后端权限校验兜底）。
        try {
          const entries = await invoke<FileEntry[]>("list_files", { path: parentPath });
          // Windows/macOS 文件系统大小写不敏感：README.md 与 readme.md 是同一文件，
          // 大小写敏感查重会让 write_file 裸写覆盖已有文件（bug-audit-2026-12-20 E）。
          if (
            entries.some(
              e =>
                !e.is_dir &&
                e.name.toLowerCase() === trimmedName.toLowerCase(),
            )
          ) {
            toast("error", `文件「${trimmedName}」已存在，不能覆盖`);
            return;
          }
        } catch {
          /* 清单读取失败不阻断创建，与既有行为一致 */
        }
        // v1.0.662 修复：edit_file 命令后端从未注册，invoke 必失败。
        await invoke("write_file", { path: fullPath, content: "" });
      } else {
        await invoke("create_dir", { path: fullPath });
      }
      refreshTree();
      // 刷新父目录的子目录缓存
      setDirChildren(prev => {
        const next = new Map(prev);
        next.delete(newItemDialog.parentPath);
        return next;
      });
      setNewItemDialog(null);
      setNewItemName("");
    } catch (e) {
      // 失败必须可见：对话框保持打开且给出原因，不能只写 console
      //（用户会看到「点了没反应」）。
      toast("error", `创建失败: ${e}`);
    }
  };

  // 删除文件/文件夹（显示确认对话框）
  const handleDelete = (path: string) => {
    const name = path.split(/[/\\]/).pop() || path;
    setDeleteConfirm({ path, name });
  };

  // 确认删除后执行
  const handleDeleteConfirm = async () => {
    if (!deleteConfirm) return;
    const { path } = deleteConfirm;
    setDeleteConfirm(null);
    try {
      await invoke("delete_file", { path });
      toast("success", "删除成功");
      refreshTree();
      // 刷新所有已展开目录的缓存（删除可能影响多层目录）
      setDirChildren(prev => {
        const next = new Map(prev);
        next.clear();
        return next;
      });
      // 重新加载已展开的目录
      for (const dir of expandedDirs) {
        try {
          const entries = await invoke<FileEntry[]>("list_files", { path: dir });
          setDirChildren(prev => {
            const next = new Map(prev);
            next.set(dir, entries);
            return next;
          });
        } catch (e) {
          console.error("刷新目录失败:", e);
        }
      }
    } catch (e) {
      toast("error", `删除失败: ${e}`);
    }
  };

  // 跨窗口打开项目：三分支（后端 v1.0.371 返回字符串枚举）
  // "SAME_PROCESS" → 本窗口已打开 → toast 提示，不 reload 不开新窗口
  // "FOCUSED" → 其他窗口已打开 → 已把那个窗口拉到前台
  // "LAUNCHED" → 没有任何窗口打开 → spawn 新进程加载
  const openProjectAcrossWindows = async (path: string) => {
    const result = await invoke<string>("launch_new_window", { projectPath: path });
    if (result === "SAME_PROCESS") {
      toast("warning", "本项目已经在当前窗口中打开", 3000);
    } else if (result === "FOCUSED") {
      toast("info", "已将打开该项目的窗口切换到前台", 2500);
    } else if (result === "LAUNCHED") {
      toast("success", "已在新窗口中打开该项目", 2000);
    }
  };

  // 打开项目文件夹：与「从历史项目中打开」口径一致——
  // 本实例项目根为空 → 在本实例打开；已有项目 → 走 launch_new_window
  // 三分支（同项目提示 / 已有窗口拉前台 / 新实例加载），不覆盖当前项目。
  const handleOpenFolder = async () => {
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "选择项目文件夹",
      });
      if (selected && typeof selected === "string") {
        if (rootPathRef.current) {
          await openProjectAcrossWindows(selected);
        } else {
          // 必须等后端 project_root 落盘后再加载文件树：
          // list_files 会校验路径在 project_root 内，若先触发列表加载，
          // 可能读到旧根（路径逃逸校验失败）而显示"空目录"。
          await invoke("set_config", { key: "project_root", value: selected });
          setRootPath(selected);
        }
      }
    } catch (e) {
      const message = `打开文件夹失败: ${e}`;
      console.error(message);
      toast("error", message, 5000);
    }
  };

  // 从历史项目中打开
  const handleOpenHistoryProject = async (path: string) => {
    setShowHistory(false);
    try {
      await openProjectAcrossWindows(path);
    } catch (e: unknown) {
      toast("error", `打开历史项目失败: ${e}`, 5000);
    }
  };

  // v1.0.571：启动期项目根恢复（`app-start-open-project` 事件 + pending 兜底查询）
  // 已上移到常驻的 `useStartupProjectRoot`（挂在 Layout 上）。原因是 FileTree 在
  // 「隐藏文件树 / 仪表盘 / 专注模式」下会被整体卸载，恢复逻辑留在组件内会随之中断
  // —— 这正是「重开 App 后聊天记录在、项目根目录丢了」的直接成因。
  //
  // 这里只保留一件事：跟随 `config-changed` 事件同步本地 rootPath。
  // 项目根可能由启动恢复 hook 或设置页改写，FileTree 若已挂载必须跟着变，
  // 否则会继续显示旧根下的文件列表。
  useEffect(() => {
    let mounted = true;
    const syncRootPath = async () => {
      try {
        const cfg = await invoke<AppConfig>("get_config");
        if (!mounted) return;
        const root = cfg.project_root || "";
        setRootPath(prev => (prev === root ? prev : root));
      } catch (e) {
        console.error("同步项目根目录失败:", e);
      }
    };
    window.addEventListener("config-changed", syncRootPath);
    return () => {
      mounted = false;
      window.removeEventListener("config-changed", syncRootPath);
    };
  }, []);

  /// 截断项目显示名：
  /// - 包含中文字符时，最多显示前 15 个字符
  /// - 纯英文/数字时，最多显示前 28 个字符
  /// 超长时末尾追加省略号
  function truncateDisplayName(name: string): string {
    const hasCJK = /[一-鿿]/.test(name);
    const limit = hasCJK ? 15 : 28;
    const chars = Array.from(name);
    if (chars.length <= limit) return name;
    return chars.slice(0, limit).join("") + "…";
  }

  // R16-DEEP-037: 重命名文件/文件夹
  const handleRename = (entry: FileEntry) => {
    setRenameDialog({ path: entry.path, name: entry.name, isDir: entry.is_dir });
    setRenameValue(entry.name);
  };

  const handleRenameConfirm = async () => {
    if (!renameDialog || !renameValue.trim()) return;
    const trimmed = renameValue.trim();
    if (/[\\/:*?"<>|]/.test(trimmed)) {
      toast("error", "文件名不能包含以下字符: \\ / : * ? \" < > |");
      return;
    }
    const parentPath = renameDialog.path.replace(/[/\\]+$/, "").split(/[/\\]/).slice(0, -1).join("/");
    const newPath = `${parentPath}/${trimmed}`;
    if (newPath === renameDialog.path) {
      setRenameDialog(null);
      return;
    }
    try {
      await invoke("rename_file", { oldPath: renameDialog.path, newPath });
      toast("success", "重命名成功");
      refreshTree();
    } catch (e) {
      toast("error", `重命名失败: ${e}`);
    }
    setRenameDialog(null);
    setRenameValue("");
  };

  // R16-DEEP-037: 复制
  const handleCopy = (entry: FileEntry) => {
    setClipboard({ path: entry.path, operation: "copy" });
    toast("info", `已复制: ${entry.name}`);
  };

  // R16-DEEP-037: 剪切
  const handleCut = (entry: FileEntry) => {
    setClipboard({ path: entry.path, operation: "cut" });
    toast("info", `已剪切: ${entry.name}`);
  };

  // R16-DEEP-037: 粘贴
  const handlePaste = async (targetDir: string) => {
    if (!clipboard) return;
    const srcName = clipboard.path.split(/[/\\]/).pop() || "item";
    const destPath = `${targetDir.replace(/[/\\]+$/, "")}/${srcName}`;
    if (destPath === clipboard.path) {
      toast("warning", "源路径和目标路径相同");
      return;
    }
    try {
      if (clipboard.operation === "copy") {
        await invoke("copy_entry", { srcPath: clipboard.path, destPath });
        toast("success", "粘贴成功");
      } else {
        await invoke("rename_file", { oldPath: clipboard.path, newPath: destPath });
        toast("success", "移动成功");
        setClipboard(null);
      }
      refreshTree();
    } catch (e) {
      toast("error", `粘贴失败: ${e}`);
    }
  };

  // R16-DEEP-037: 复制路径到剪贴板
  const handleCopyPath = async (path: string) => {
    try {
      await navigator.clipboard.writeText(path);
      toast("success", "路径已复制到剪贴板");
    } catch (e) {
      toast("error", `复制路径失败: ${e}`);
    }
  };

  // 添加到对话：通过全局事件通知 ChatPanel 在输入框插入 @file 引用
  // 优先使用相对路径（相对于项目根目录），避免显示冗长的绝对路径
  const handleAddToConversation = (path: string) => {
    const relativePath = rootPath ? path.replace(rootPath, "").replace(/^[/\\]+/, "") : path;
    window.dispatchEvent(
      new CustomEvent("add-file-to-conversation", { detail: relativePath })
    );
    toast("success", `已添加到对话: ${relativePath.split(/[/\\]/).pop() || relativePath}`);
  };

  // R16-DEEP-037: 在系统文件资源管理器中打开
  const handleOpenInExplorer = async (path: string) => {
    try {
      await invoke("open_in_explorer", { path });
    } catch (e) {
      toast("error", `打开资源管理器失败: ${e}`);
    }
  };

  // 右键菜单项
  const getContextMenuItems = (): ContextMenuItem[] => {
    if (!contextMenu) return [];
    const entry = contextMenu.entry;
    const items: ContextMenuItem[] = [];

    if (entry.is_dir) {
      // 目录菜单
      items.push({
        label: "新建文件",
        icon: <FiPlus className="w-3 h-3" />,
        onClick: () => handleNewFile(entry.path),
      });
      items.push({
        label: "新建文件夹",
        icon: <FiFolderPlus className="w-3 h-3" />,
        onClick: () => handleNewFolder(entry.path),
      });
      // 粘贴（仅当剪贴板有内容时可用）
      items.push({
        label: "粘贴",
        icon: <FiClipboard className="w-3 h-3" />,
        onClick: () => handlePaste(entry.path),
        disabled: !clipboard,
      });
      items.push({ label: "", icon: <></>, onClick: () => {}, separator: true });
      items.push({
        label: "重命名",
        icon: <FiEdit3 className="w-3 h-3" />,
        onClick: () => handleRename(entry),
      });
      items.push({
        label: "复制",
        icon: <FiCopy className="w-3 h-3" />,
        onClick: () => handleCopy(entry),
      });
      items.push({
        label: "剪切",
        icon: <FiScissors className="w-3 h-3" />,
        onClick: () => handleCut(entry),
      });
      items.push({
        label: "复制路径",
        icon: <FiLink className="w-3 h-3" />,
        onClick: () => handleCopyPath(entry.path),
      });
      items.push({ label: "", icon: <></>, onClick: () => {}, separator: true });
      items.push({
        label: "在资源管理器中打开",
        icon: <FiExternalLink className="w-3 h-3" />,
        onClick: () => handleOpenInExplorer(entry.path),
      });
      items.push({
        label: "刷新",
        icon: <FiRefreshCw className="w-3 h-3" />,
        onClick: () => {
          if (!expandedDirs.has(entry.path)) {
            toggleDir(entry.path);
          } else {
            setDirChildren((prev) => {
              const next = new Map(prev);
              next.delete(entry.path);
              return next;
            });
            toggleDir(entry.path);
          }
        },
      });
      items.push({ label: "", icon: <></>, onClick: () => {}, separator: true });
      items.push({
        label: "删除",
        icon: <FiTrash2 className="w-3 h-3" />,
        onClick: () => handleDelete(entry.path),
        danger: true,
      });
    } else {
      // 文件菜单
      // 组1：编辑操作
      items.push({
        label: "重命名",
        icon: <FiEdit3 className="w-3 h-3" />,
        onClick: () => handleRename(entry),
      });
      items.push({
        label: "复制",
        icon: <FiCopy className="w-3 h-3" />,
        onClick: () => handleCopy(entry),
      });
      items.push({
        label: "剪切",
        icon: <FiScissors className="w-3 h-3" />,
        onClick: () => handleCut(entry),
      });
      items.push({
        label: "复制路径",
        icon: <FiLink className="w-3 h-3" />,
        onClick: () => handleCopyPath(entry.path),
      });
      // 组2：对话操作
      items.push({ label: "", icon: <></>, onClick: () => {}, separator: true });
      items.push({
        label: "添加到对话",
        icon: <FiMessageSquare className="w-3 h-3" />,
        onClick: () => handleAddToConversation(entry.path),
      });
      // 组3：危险操作
      items.push({ label: "", icon: <></>, onClick: () => {}, separator: true });
      items.push({
        label: "删除",
        icon: <FiTrash2 className="w-3 h-3" />,
        onClick: () => handleDelete(entry.path),
        danger: true,
      });
    }
    return items;
  };

  return (
    <div className="file-tree-panel flex flex-col h-full">
      {/* 标题栏（不显示「资源管理器」标题文字，只保留右侧操作按钮） */}
      <div className="panel-header">
        <div className="flex gap-1 ml-auto">
          <button
            className="rounded-md p-1.5 text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
            title="新建文件"
            aria-label="新建文件"
            onClick={() => handleNewFile()}
          >
            <FiPlus className="w-3.5 h-3.5" />
          </button>
          <button
            className="rounded-md p-1.5 text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
            title="新建文件夹"
            aria-label="新建文件夹"
            onClick={() => handleNewFolder()}
          >
            <FiFolderPlus className="w-3.5 h-3.5" />
          </button>
          <button
            className={`rounded-md p-1.5 text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors ${refreshing ? "opacity-50 cursor-not-allowed" : ""}`}
            title="刷新文件树"
            aria-label="刷新文件树"
            onClick={manualRefresh}
            disabled={refreshing}
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${refreshing ? "animate-spin" : ""}`} />
          </button>
          <button
            className="rounded-md p-1.5 text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
            title="打开项目文件夹"
            aria-label="打开项目"
            onClick={handleOpenFolder}
          >
            <FiFolder className="w-3.5 h-3.5" />
          </button>
          <button
            ref={historyBtnRef}
            className="relative rounded-md p-1.5 text-text-tertiary hover:text-text hover:bg-surface-hover transition-colors"
            title="从历史项目中打开"
            aria-label="从历史项目中打开"
            aria-expanded={showHistory}
            onClick={(e) => { e.stopPropagation(); setShowHistory((v) => !v); }}
          >
            <FiClock className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>
      {/* 文件树内容 */}
      <div className="flex-1 overflow-auto py-1.5">
        {/* 项目根目录路径（第一行） */}
        {rootPath && (
          <div
            className="mx-1 mb-1 flex items-center gap-2 rounded-md bg-surface/70 px-2.5 py-2 text-xs text-text-secondary cursor-default"
            title={rootPath}
          >
            <FiFolder className="w-3.5 h-3.5 text-accent shrink-0" />
            <span className="truncate flex-1">{rootPath}</span>
          </div>
        )}
        {files.length === 0 ? (
          <div className="px-3 py-4 text-sm text-text-tertiary text-center">
            {rootPath ? "空目录" : (
              <>
                <p>请打开项目文件夹</p>
                <button
                  className="mt-2 text-accent hover:text-accent-hover text-xs"
                  onClick={handleOpenFolder}
                >
                  点击打开
                </button>
              </>
            )}
          </div>
        ) : (
          files.map((entry) => (
            <FileTreeNode
              key={entry.path}
              entry={entry}
              depth={0}
              expandedDirs={expandedDirs}
              dirChildren={dirChildren}
              onToggleDir={toggleDir}
              onContextMenu={handleContextMenu}
              activeFileKey={activeFileKey}
            />
          ))
        )}
      </div>


      {/* 从历史项目中打开 下拉菜单 */}
      {showHistory && (
        <div
          className="fixed bg-surface/95 backdrop-blur border border-border rounded-xl shadow-floating py-1.5 z-50 min-w-[220px]"
          style={{ left: historyPos.x, top: historyPos.y }}
          onClick={(e) => e.stopPropagation()}
        >
          {recentProjects.length === 0 ? (
            <div className="px-3 py-2 text-xs text-text-tertiary">暂无历史项目</div>
          ) : (
            recentProjects.map((path) => {
              const parts = path.split(/[/\\]/);
              const name = parts.pop() || path;
              const parent = parts.pop() || "";
              // 重名时显示「上级文件夹/项目名」，否则只显示项目名
              const sameNameCount = recentProjects.filter(
                (p) => (p.split(/[/\\]/).pop() || "") === name
              ).length;
              let display = name;
              if (sameNameCount >= 2 && parent) {
                display = `${parent}/${name}`;
              }
              display = truncateDisplayName(display);
              return (
                <button
                  key={path}
                  className="flex items-center gap-2 w-full px-3.5 py-2 text-xs text-text hover:bg-surface-hover transition-colors text-left"
                  title={path}
                  onClick={() => handleOpenHistoryProject(path)}
                >
                  <FiFolder className="w-3.5 h-3.5 text-accent shrink-0" />
                  <span className="truncate flex-1">{display}</span>
                </button>
              );
            })
          )}
        </div>
      )}
      {/* 右键菜单 */}
      {contextMenu && (
        <div
          className="fixed bg-surface/95 backdrop-blur border border-border rounded-xl shadow-floating py-1.5 z-50 min-w-[180px]"
          style={{ left: contextMenu.x, top: contextMenu.y }}
        >
          {getContextMenuItems().map((item, idx) =>
            item.separator ? (
              <div key={`sep-${idx}`} className="h-px bg-border my-1 mx-2" />
            ) : (
              <button
                key={item.label}
                onClick={() => {
                  if (!item.disabled) {
                    item.onClick();
                    setContextMenu(null);
                  }
                }}
                disabled={item.disabled}
                className={`flex items-center gap-2 w-full px-3.5 py-2 text-xs transition-colors ${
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

      {/* 新建文件/文件夹对话框 */}
      {newItemDialog && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 animate-fade-in"
          onClick={() => setNewItemDialog(null)}
        >
          <div
            className="bg-surface/95 backdrop-blur border border-border rounded-2xl shadow-floating p-6 max-w-sm w-full mx-4 animate-slide-up"
            onClick={(e) => e.stopPropagation()}
          >
            <h3 className="text-text font-semibold text-base">
              新建{newItemDialog.type === "file" ? "文件" : "文件夹"}
            </h3>
            <input
              type="text"
              value={newItemName}
              onChange={(e) => setNewItemName(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") handleConfirmNew();
                if (e.key === "Escape") setNewItemDialog(null);
              }}
              placeholder={newItemDialog.type === "file" ? "文件名" : "文件夹名"}
              className="input w-full mt-3"
              autoFocus
            />
            <div className="flex justify-end gap-2 mt-4">
              <button
                className="btn-secondary"
                onClick={() => setNewItemDialog(null)}
              >
                取消
              </button>
              <button className="btn-primary" onClick={handleConfirmNew}>
                创建
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 重命名对话框 */}
      {renameDialog && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 animate-fade-in"
          onClick={() => setRenameDialog(null)}
        >
          <div
            className="bg-surface/95 backdrop-blur border border-border rounded-2xl shadow-floating p-6 max-w-sm w-full mx-4 animate-slide-up"
            onClick={(e) => e.stopPropagation()}
          >
            <h3 className="text-text font-semibold text-base">
              重命名{renameDialog.isDir ? "文件夹" : "文件"}
            </h3>
            <input
              type="text"
              value={renameValue}
              onChange={(e) => setRenameValue(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") handleRenameConfirm();
                if (e.key === "Escape") setRenameDialog(null);
              }}
              placeholder="新名称"
              className="input w-full mt-3"
              autoFocus
              onFocus={(e) => e.target.select()}
            />
            <div className="flex justify-end gap-2 mt-4">
              <button
                className="btn-secondary"
                onClick={() => setRenameDialog(null)}
              >
                取消
              </button>
              <button className="btn-primary" onClick={handleRenameConfirm}>
                确认
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 删除确认对话框 */}
      <ConfirmDialog
        open={deleteConfirm !== null}
        title="删除文件"
        message={`确定要删除「${deleteConfirm?.name}」吗？此操作不可撤销。`}
        confirmLabel="删除"
        cancelLabel="取消"
        variant="danger"
        onConfirm={handleDeleteConfirm}
        onCancel={() => setDeleteConfirm(null)}
      />
    </div>
  );
}
