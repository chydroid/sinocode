import { useState, useEffect, useCallback, memo, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { toast } from "./Toast";
import { ConfirmDialog } from "./ConfirmDialog";
import { accessibleClick } from "../utils/a11y";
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
}

const FileTreeNode = memo(function FileTreeNode({
  entry,
  depth,
  expandedDirs,
  dirChildren,
  onToggleDir,
  onContextMenu,
}: FileTreeNodeProps) {
  const isExpanded = expandedDirs.has(entry.path);

  return (
    <div key={entry.path}>
      <div
        className="flex items-center gap-1 px-2 py-0.5 cursor-pointer hover:bg-surface-hover text-sm select-none"
        style={{ paddingLeft: `${depth * 16 + 8}px` }}
        aria-expanded={entry.is_dir ? isExpanded : undefined}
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
            <span className="w-4 flex-shrink-0" />
            {getFileIcon(entry.name)}
          </>
        )}
        <span className="truncate ml-1 text-text">{entry.name}</span>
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
    prev.onContextMenu === next.onContextMenu
  );
});

export default function FileTree() {
  const [files, setFiles] = useState<FileEntry[]>([]);
  const [expandedDirs, setExpandedDirs] = useState<Set<string>>(new Set());
  const expandedDirsRef = useRef(expandedDirs);
  const [dirChildren, setDirChildren] = useState<Map<string, FileEntry[]>>(new Map());
  const dirChildrenRef = useRef(dirChildren);
  const [rootPath, setRootPath] = useState<string>("");
  const rootPathRef = useRef(rootPath);
  const [refreshing, setRefreshing] = useState(false);
  const refreshingRef = useRef(refreshing);
  const autoRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // 保持 ref 与 state 同步，供稳定回调使用
  useEffect(() => { rootPathRef.current = rootPath; }, [rootPath]);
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
        // 仅第一个窗口实例恢复上一次的项目；第二个实例（已在运行的窗口）
        // 不自动加载项目，显示空项目状态
        if (!cancelled && !cfg.is_second_instance && cfg.project_root) {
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
    const entries = await invoke<FileEntry[]>("list_files", { path });
    setFiles(entries);
  }, []);

  // 刷新整棵树：根目录 + 所有已展开目录
  const refreshTree = useCallback(async () => {
    const currentRoot = rootPathRef.current;
    if (!currentRoot || refreshingRef.current) return;
    setRefreshing(true);
    try {
      await loadRootFiles(currentRoot);
      // 复制当前展开集合，避免在异步过程中状态变化导致问题
      const dirs = Array.from(expandedDirsRef.current);
      const results = await Promise.allSettled(
        dirs.map(async (dir) => {
          const entries = await invoke<FileEntry[]>("list_files", { path: dir });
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
      toast("error", `刷新文件树失败: ${e}`);
    } finally {
      setRefreshing(false);
    }
  }, [loadRootFiles]);

  // 初始加载：rootPath 变化时重置并加载根目录
  useEffect(() => {
    if (!rootPath) return;
    let cancelled = false;
    setExpandedDirs(new Set());
    setDirChildren(new Map());
    (async () => {
      try {
        const entries = await invoke<FileEntry[]>("list_files", { path: rootPath });
        if (!cancelled) setFiles(entries);
      } catch (e) {
        if (!cancelled) {
          console.error("加载文件列表失败:", e);
          toast("error", `加载文件列表失败: ${e}`);
        }
      }
    })();
    return () => { cancelled = true; };
  }, [rootPath]);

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
          const isFileOp =
            event_type === "tool_call_finished" &&
            ["write_file", "edit_file", "create_dir", "delete_file", "move_file", "copy_file"].includes(toolName);
          if (isFileOp) {
            // 防抖：多个文件操作连续发生时只刷新一次
            if (autoRefreshTimerRef.current) {
              clearTimeout(autoRefreshTimerRef.current);
            }
            autoRefreshTimerRef.current = setTimeout(() => {
              autoRefreshTimerRef.current = null;
              refreshTree();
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
      setExpandedDirs((prev) => {
        const next = new Set(prev);
        if (next.has(path)) {
          next.delete(path);
        } else {
          next.add(path);
        }
        return next;
      });
      // 展开时加载子目录内容
      if (!isExpanded && !dirChildrenRef.current.has(path)) {
        try {
          const entries = await invoke<FileEntry[]>("list_files", { path });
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
    try {
      const fullPath = newItemDialog.parentPath
        ? `${newItemDialog.parentPath.replace(/[/\\]+$/, "")}/${newItemName.trim()}`
        : newItemName.trim();
      if (newItemDialog.type === "file") {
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
    } catch (e) {
      console.error("创建失败:", e);
    }
    setNewItemDialog(null);
    setNewItemName("");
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

  // 打开项目文件夹
  const handleOpenFolder = async () => {
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "选择项目文件夹",
      });
      if (selected && typeof selected === "string") {
        // 必须等后端 project_root 落盘后再加载文件树：
        // list_files 会校验路径在 project_root 内，若先触发列表加载，
        // 可能读到旧根（路径逃逸校验失败）而显示"空目录"。
        await invoke("set_config", { key: "project_root", value: selected });
        setRootPath(selected);
      }
    } catch (e) {
      const message = `打开文件夹失败: ${e}`;
      console.error(message);
      toast("error", message, 5000);
    }
  };

  // 从历史项目中打开：三分支（后端 v1.0.371 返回字符串枚举）
  // "SAME_PROCESS" → 本窗口已打开 → toast 提示，不 reload 不开新窗口
  // "FOCUSED" → 其他窗口已打开 → 已把那个窗口拉到前台
  // "LAUNCHED" → 没有任何窗口打开 → spawn 新进程加载
  const handleOpenHistoryProject = async (path: string) => {
    setShowHistory(false);
    try {
      const result = await invoke<string>("launch_new_window", { projectPath: path });
      if (result === "SAME_PROCESS") {
        toast("warning", "本项目已经在当前窗口中打开", 3000);
      } else if (result === "FOCUSED") {
        toast("info", "已将打开该项目的窗口切换到前台", 2500);
      } else if (result === "LAUNCHED") {
        toast("success", "已在新窗口中打开该项目", 2000);
      }
    } catch (e: unknown) {
      toast("error", `打开历史项目失败: ${e}`, 5000);
    }
  };

  // v1.0.370: 双重保险自动加载 --project-root
  // 保险 A：setup 延迟 1.5s/2.5s emit 事件，React useEffect 监听
  // 保险 B：mount 后主动 query get_pending_project_root（兜底）
  // 启动期同一路径会有三路自动加载触发（800ms 兜底查询 / 1.5s 事件 / 2.5s 重发事件），
  // 用 ref 做幂等去重：同一项目只真正加载并提示一次，避免连弹三条
  // 「已加载项目」以及重复 set_config 反复重置会话。
  const autoLoadHandledRef = useRef<string | null>(null);
  const autoLoadCliProject = async (path: string) => {
    if (autoLoadHandledRef.current === path) {
      console.log("[autoLoadCliProject] 该项目已处理过，跳过重复触发:", path);
      return;
    }
    // 同步占位，防并发触发（兜底查询与事件时间接近）双跑
    autoLoadHandledRef.current = path;
    console.log("[autoLoadCliProject] loading:", path);
    try {
      // 先让后端 project_root 落盘，再切换前端根路径触发文件树加载，
      // 避免列表校验读到旧根而显示"空目录"。
      await invoke("set_config", { key: "project_root", value: path });
      setRootPath(path);
      toast("success", `已加载项目: ${path.split(/[/\\]/).pop() || path}`, 3000);
    } catch (err) {
      // 加载失败时放行，允许后续事件/兜底重试
      autoLoadHandledRef.current = null;
      console.error("[autoLoadCliProject] failed:", err);
      toast("error", `自动加载项目失败: ${err}`, 5000);
    }
  };

  // 保险 A：事件监听
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    (async () => {
      unlisten = await listen<string>("app-start-open-project", (event) => {
        autoLoadCliProject(event.payload);
      });
    })();
    return () => { unlisten?.(); };
  }, []);

  // 保险 B：mount 后主动 query（兜底，setup emit 可能早于 useEffect 注册）
  useEffect(() => {
    const t = setTimeout(async () => {
      try {
        const pending = await invoke<string | null>("get_pending_project_root");
        if (pending) {
          console.log("[mount] get_pending_project_root 命中:", pending, "(兜底加载)");
          await autoLoadCliProject(pending);
        } else {
          console.log("[mount] 无 pending 项目");
        }
      } catch (e) {
        console.warn("[mount] get_pending_project_root 异常:", e);
      }
    }, 800);
    return () => clearTimeout(t);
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
    <div className="flex flex-col h-full">
      {/* 标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border text-xs font-semibold text-text-secondary uppercase tracking-wider">
        <span>资源管理器</span>
        <div className="flex gap-1">
          <button
            className="p-1 hover:bg-surface-active rounded"
            title="新建文件"
            aria-label="新建文件"
            onClick={() => handleNewFile()}
          >
            <FiPlus className="w-3.5 h-3.5" />
          </button>
          <button
            className="p-1 hover:bg-surface-active rounded"
            title="新建文件夹"
            aria-label="新建文件夹"
            onClick={() => handleNewFolder()}
          >
            <FiFolderPlus className="w-3.5 h-3.5" />
          </button>
          <button
            className={`p-1 hover:bg-surface-active rounded ${refreshing ? "opacity-50 cursor-not-allowed" : ""}`}
            title="刷新文件树"
            aria-label="刷新文件树"
            onClick={refreshTree}
            disabled={refreshing}
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${refreshing ? "animate-spin" : ""}`} />
          </button>
          <button
            className="p-1 hover:bg-surface-active rounded"
            title="打开项目文件夹"
            aria-label="打开项目"
            onClick={handleOpenFolder}
          >
            <FiFolder className="w-3.5 h-3.5" />
          </button>
          <button
            ref={historyBtnRef}
            className="p-1 hover:bg-surface-active rounded relative"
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
      <div className="flex-1 overflow-auto py-1">
        {/* 项目根目录路径（第一行） */}
        {rootPath && (
          <div
            className="flex items-center gap-2 px-3 py-1.5 text-xs text-text-secondary mb-1 cursor-default"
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
            />
          ))
        )}
      </div>


      {/* 从历史项目中打开 下拉菜单 */}
      {showHistory && (
        <div
          className="fixed bg-surface-secondary border border-border rounded-lg shadow-lg py-1 z-50 min-w-[220px]"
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
                  className="flex items-center gap-2 w-full px-3 py-1.5 text-xs text-text hover:bg-surface-hover transition-colors text-left"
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
          className="fixed bg-surface-secondary border border-border rounded-lg shadow-lg py-1 z-50 min-w-[180px]"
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

      {/* 新建文件/文件夹对话框 */}
      {newItemDialog && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 animate-fade-in"
          onClick={() => setNewItemDialog(null)}
        >
          <div
            className="bg-surface border border-border rounded-xl shadow-2xl p-6 max-w-sm w-full mx-4 animate-slide-up"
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
            className="bg-surface border border-border rounded-xl shadow-2xl p-6 max-w-sm w-full mx-4 animate-slide-up"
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
