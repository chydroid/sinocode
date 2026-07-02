import { useState, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FiSearch, FiFile, FiAlignLeft } from "react-icons/fi";
import { toast } from "./Toast";
import { accessibleClick } from "../utils/a11y";

interface SearchPanelProps {
  isOpen: boolean;
  onClose: () => void;
  onOpenFile: (path: string) => void;
  projectRoot: string;
}

interface SearchResult {
  path: string;
  type: "file" | "content";
  line?: number;
  preview?: string;
}

export default function SearchPanel({
  isOpen,
  onClose,
  onOpenFile,
  projectRoot,
}: SearchPanelProps) {
  const [query, setQuery] = useState("");
  const [mode, setMode] = useState<"files" | "content">("files");
  const [results, setResults] = useState<SearchResult[]>([]);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [isSearching, setIsSearching] = useState(false);
  const [searchError, setSearchError] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  // 请求序号，防止旧请求结果覆盖新请求结果
  const requestSeqRef = useRef(0);

  // 打开时重置并聚焦
  useEffect(() => {
    if (isOpen) {
      setQuery("");
      setResults([]);
      setSelectedIndex(0);
      setTimeout(() => inputRef.current?.focus(), 50);
    }
  }, [isOpen]);

  // 防抖搜索
  useEffect(() => {
    if (!query.trim() || !projectRoot) {
      // 递增序列号使 in-flight 请求失效，防止旧结果闪现
      requestSeqRef.current++;
      setResults([]);
      setSearchError(false);
      setIsSearching(false);
      return;
    }

    const debounce = setTimeout(async () => {
      const seq = ++requestSeqRef.current;
      setIsSearching(true);
      setSearchError(false);
      try {
        if (mode === "files") {
          const files = await invoke<string[]>("search_files", {
            path: projectRoot,
            pattern: query,
          });
          // 丢弃过期请求结果
          if (seq !== requestSeqRef.current) return;
          setResults(files.map((f) => ({ path: f, type: "file" as const })));
        } else {
          const matches = await invoke<
            Array<{ path: string; line: number; preview: string }>
          >("grep_content", {
            path: projectRoot,
            pattern: query,
          });
          // 丢弃过期请求结果
          if (seq !== requestSeqRef.current) return;
          setResults(
            matches.map((m) => ({
              path: m.path,
              type: "content" as const,
              line: m.line,
              preview: m.preview,
            }))
          );
        }
        setSelectedIndex(0);
      } catch (e) {
        console.error("搜索失败:", e);
        toast("error", `搜索失败: ${String(e)}`);
        if (seq !== requestSeqRef.current) return;
        setResults([]);
        setSearchError(true);
      }
      if (seq === requestSeqRef.current) {
        setIsSearching(false);
      }
    }, 300);

    return () => clearTimeout(debounce);
  }, [query, mode, projectRoot]);

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === "ArrowDown" && results.length > 0) {
      e.preventDefault();
      setSelectedIndex((i) => Math.min(i + 1, results.length - 1));
    } else if (e.key === "ArrowUp" && results.length > 0) {
      e.preventDefault();
      setSelectedIndex((i) => Math.max(i - 1, 0));
    } else if (e.key === "Enter" && results[selectedIndex]) {
      onOpenFile(results[selectedIndex].path);
      onClose();
    } else if (e.key === "Escape") {
      onClose();
    }
  };

  if (!isOpen) return null;

  // 提取相对路径用于显示
  const formatPath = (fullPath: string) => {
    if (projectRoot && fullPath.startsWith(projectRoot)) {
      const rel = fullPath.slice(projectRoot.length).replace(/^[\\/]/, "");
      return rel || fullPath;
    }
    return fullPath;
  };

  // 提取文件名
  const getFileName = (fullPath: string) => {
    return fullPath.split(/[\\/]/).pop() || fullPath;
  };

  return (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center pt-[15vh]"
      onClick={onClose}
    >
      <div
        className="w-[600px] max-h-[500px] bg-surface-secondary border border-border rounded-lg shadow-2xl overflow-hidden flex flex-col"
        onClick={(e) => e.stopPropagation()}
      >
        {/* 搜索模式切换 + 输入框 */}
        <div className="flex items-center border-b border-border">
          <div className="flex">
            <button
              onClick={() => setMode("files")}
              className={`flex items-center gap-1 px-3 py-2 text-xs transition-colors ${
                mode === "files"
                  ? "bg-accent/20 text-accent"
                  : "text-text-secondary hover:bg-surface-hover"
              }`}
              aria-label="按文件名搜索"
              aria-pressed={mode === "files"}
            >
              <FiFile className="w-3 h-3" />
              文件
            </button>
            <button
              onClick={() => setMode("content")}
              className={`flex items-center gap-1 px-3 py-2 text-xs transition-colors ${
                mode === "content"
                  ? "bg-accent/20 text-accent"
                  : "text-text-secondary hover:bg-surface-hover"
              }`}
              aria-label="按文件内容搜索"
              aria-pressed={mode === "content"}
            >
              <FiAlignLeft className="w-3 h-3" />
              内容
            </button>
          </div>
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={handleKeyDown}
            placeholder={
              mode === "files" ? "搜索文件名..." : "搜索文件内容..."
            }
            className="flex-1 bg-transparent px-3 py-2 text-sm text-text placeholder-text-tertiary outline-none"
          />
          <FiSearch className="w-4 h-4 text-text-tertiary mr-3 flex-shrink-0" />
        </div>

        {/* 搜索结果 */}
        <div className="overflow-y-auto flex-1">
          {isSearching && (
            <div className="text-center text-text-tertiary text-sm py-4">
              搜索中...
            </div>
          )}
          {!isSearching && results.length === 0 && query.trim() && (
            <div className={`text-center text-sm py-4 ${searchError ? "text-error" : "text-text-tertiary"}`}>
              {searchError ? "搜索失败，请重试" : "无结果"}
            </div>
          )}
          {!isSearching && results.length === 0 && !query.trim() && (
            <div className="text-center text-text-tertiary text-sm py-4">
              {mode === "files"
                ? "输入文件名进行搜索 (Ctrl+P)"
                : "输入关键词搜索文件内容 (Ctrl+Shift+F)"}
            </div>
          )}
          {results.map((result, i) => (
            <div
              key={i}
              className={`flex items-start gap-2 px-3 py-2 cursor-pointer text-sm transition-colors ${
                i === selectedIndex
                  ? "bg-accent/20 text-accent"
                  : "text-text-secondary hover:bg-surface-hover"
              }`}
              aria-selected={i === selectedIndex}
              {...accessibleClick(() => {
                onOpenFile(result.path);
                onClose();
              })}
              onMouseEnter={() => setSelectedIndex(i)}
            >
              {result.type === "file" ? (
                <FiFile className="w-3.5 h-3.5 mt-0.5 flex-shrink-0" />
              ) : (
                <FiAlignLeft className="w-3.5 h-3.5 mt-0.5 flex-shrink-0" />
              )}
              <div className="flex-1 min-w-0">
                <div className="truncate">
                  <span className="font-medium">{getFileName(result.path)}</span>
                  <span className="text-text-tertiary ml-2 text-xs">
                    {formatPath(result.path)}
                  </span>
                </div>
                {result.preview && (
                  <div className="text-xs text-text-tertiary truncate mt-0.5">
                    行 {result.line}: {result.preview}
                  </div>
                )}
              </div>
            </div>
          ))}
        </div>

        {/* 底部提示 */}
        {results.length > 0 && (
          <div className="border-t border-border px-3 py-1.5 text-xs text-text-tertiary flex items-center justify-between">
            <span>{results.length} 个结果</span>
            <span>
              <kbd className="px-1 bg-surface-hover rounded">↑↓</kbd> 导航{" "}
              <kbd className="px-1 bg-surface-hover rounded ml-1">Enter</kbd>{" "}
              打开 <kbd className="px-1 bg-surface-hover rounded ml-1">Esc</kbd>{" "}
              关闭
            </span>
          </div>
        )}
      </div>
    </div>
  );
}
