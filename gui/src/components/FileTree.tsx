import { useState, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  FiFolder,
  FiFile,
  FiChevronRight,
  FiChevronDown,
  FiPlus,
  FiTrash2,
} from "react-icons/fi";
import type { FileEntry } from "../types";

export default function FileTree() {
  const [files, setFiles] = useState<FileEntry[]>([]);
  const [expandedDirs, setExpandedDirs] = useState<Set<string>>(new Set());
  const [rootPath, setRootPath] = useState<string>("");

  // 加载文件列表
  useEffect(() => {
    if (rootPath) {
      loadFiles(rootPath);
    }
  }, [rootPath]);

  const loadFiles = async (path: string) => {
    try {
      const entries = await invoke<FileEntry[]>("list_files", { path });
      setFiles(entries);
    } catch (e) {
      console.error("加载文件列表失败:", e);
    }
  };

  // 切换目录展开/折叠
  const toggleDir = (path: string) => {
    setExpandedDirs((prev) => {
      const next = new Set(prev);
      if (next.has(path)) {
        next.delete(path);
      } else {
        next.add(path);
      }
      return next;
    });
  };

  // 右键菜单
  const handleContextMenu = (e: React.MouseEvent, entry: FileEntry) => {
    e.preventDefault();
    // TODO: 实现右键菜单（新建文件/文件夹、删除、重命名）
    console.log("右键菜单:", entry.name);
  };

  // 递归渲染文件树节点
  const renderNode = (entry: FileEntry, depth: number = 0) => {
    const isExpanded = expandedDirs.has(entry.path);

    return (
      <div key={entry.path}>
        <div
          className="flex items-center gap-1 px-2 py-0.5 cursor-pointer hover:bg-surface-light text-sm select-none"
          style={{ paddingLeft: `${depth * 16 + 8}px` }}
          onClick={() => {
            if (entry.is_dir) {
              toggleDir(entry.path);
            } else {
              // 点击文件在编辑器中打开
              window.dispatchEvent(
                new CustomEvent("open-file", { detail: entry.path })
              );
            }
          }}
          onContextMenu={(e) => handleContextMenu(e, entry)}
        >
          {entry.is_dir ? (
            <>
              {isExpanded ? (
                <FiChevronDown className="w-4 h-4 text-gray-400 flex-shrink-0" />
              ) : (
                <FiChevronRight className="w-4 h-4 text-gray-400 flex-shrink-0" />
              )}
              <FiFolder className="w-4 h-4 text-yellow-400 flex-shrink-0" />
            </>
          ) : (
            <>
              <span className="w-4 flex-shrink-0" />
              <FiFile className="w-4 h-4 text-blue-400 flex-shrink-0" />
            </>
          )}
          <span className="truncate ml-1">{entry.name}</span>
        </div>
        {/* 递归渲染子目录 */}
        {entry.is_dir && isExpanded && entry.children && (
          <div>
            {entry.children.map((child) => renderNode(child, depth + 1))}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="flex flex-col h-full">
      {/* 标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border text-xs font-semibold text-gray-400 uppercase tracking-wider">
        <span>资源管理器</span>
        <div className="flex gap-1">
          <button className="p-1 hover:bg-surface-lighter rounded" title="新建文件">
            <FiPlus className="w-3.5 h-3.5" />
          </button>
          <button className="p-1 hover:bg-surface-lighter rounded" title="删除">
            <FiTrash2 className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>

      {/* 文件树内容 */}
      <div className="flex-1 overflow-auto py-1">
        {files.length === 0 ? (
          <div className="px-3 py-4 text-sm text-gray-500 text-center">
            {rootPath ? "空目录" : "请打开项目文件夹"}
          </div>
        ) : (
          files.map((entry) => renderNode(entry))
        )}
      </div>
    </div>
  );
}
