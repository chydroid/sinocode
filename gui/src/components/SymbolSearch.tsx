import { useState, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FiSearch, FiX } from "react-icons/fi";
import { toast } from "./Toast";
import { accessibleClick } from "../utils/a11y";

interface SymbolSearchResult {
  name: string;
  qualifiedName: string;
  filePath: string;
  kind: string;
  startLine: number;
}

interface SymbolSearchProps {
  isOpen: boolean;
  onClose: () => void;
  onOpenFile: (path: string, line: number) => void;
  workingDir: string;
}

function kindIcon(kind: string): string {
  if (kind.includes("function")) return "ƒ";
  if (kind.includes("class")) return "C";
  if (kind.includes("struct")) return "S";
  if (kind.includes("trait") || kind.includes("interface")) return "T";
  if (kind.includes("enum")) return "E";
  if (kind.includes("module")) return "M";
  return "•";
}

function kindColor(kind: string): string {
  if (kind.includes("function")) return "text-info";
  if (kind.includes("class")) return "text-accent";
  if (kind.includes("struct")) return "text-success";
  if (kind.includes("trait") || kind.includes("interface")) return "text-warning";
  if (kind.includes("enum")) return "text-error";
  if (kind.includes("module")) return "text-info";
  return "text-text-tertiary";
}

export default function SymbolSearch({ isOpen, onClose, onOpenFile, workingDir }: SymbolSearchProps) {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<SymbolSearchResult[]>([]);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [isSearching, setIsSearching] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const requestSeqRef = useRef(0);
  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);

  useEffect(() => {
    isMountedRef.current = true;
    let focusTimer: ReturnType<typeof setTimeout>;
    if (isOpen) {
      setQuery("");
      setResults([]);
      setSelectedIndex(0);
      focusTimer = setTimeout(() => inputRef.current?.focus(), 50);
    }
    return () => {
      isMountedRef.current = false;
      clearTimeout(focusTimer);
    };
  }, [isOpen]);

  useEffect(() => {
    if (!query.trim()) {
      requestSeqRef.current++;
      setResults([]);
      setIsSearching(false);
      return;
    }

    const debounce = setTimeout(async () => {
      const seq = ++requestSeqRef.current;
      setIsSearching(true);
      try {
        const symbols = await invoke<SymbolSearchResult[]>("search_symbols", {
          query,
        });
        if (seq !== requestSeqRef.current || !isMountedRef.current) return;
        setResults(symbols || []);
        setSelectedIndex(0);
      } catch (e) {
        if (seq !== requestSeqRef.current || !isMountedRef.current) return;
        toast("warning", `搜索符号失败: ${String(e)}`);
        setResults([]);
      }
      if (seq === requestSeqRef.current && isMountedRef.current) {
        setIsSearching(false);
      }
    }, 300);

    return () => clearTimeout(debounce);
  }, [query, workingDir]);

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === "ArrowDown" && results.length > 0) {
      e.preventDefault();
      setSelectedIndex((i) => Math.min(i + 1, results.length - 1));
    } else if (e.key === "ArrowUp" && results.length > 0) {
      e.preventDefault();
      setSelectedIndex((i) => Math.max(i - 1, 0));
    } else if (e.key === "Enter" && results[selectedIndex]) {
      e.preventDefault();
      onOpenFile(results[selectedIndex].filePath, results[selectedIndex].startLine);
      onClose();
    } else if (e.key === "Escape") {
      onClose();
    }
  };

  const formatPath = (fullPath: string) => {
    if (workingDir && fullPath.startsWith(workingDir)) {
      return fullPath.slice(workingDir.length).replace(/^[\\/]/, "");
    }
    return fullPath;
  };

  if (!isOpen) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center pt-[15vh] bg-black/50"
      onClick={onClose}
    >
      <div
        className="w-[560px] max-w-[90vw] max-h-[500px] bg-surface-secondary border border-border rounded-lg shadow-2xl overflow-hidden flex flex-col"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center border-b border-border">
          <FiSearch className="w-4 h-4 text-text-tertiary ml-3 flex-shrink-0" />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={handleKeyDown}
            placeholder="搜索工作区符号..."
            className="flex-1 bg-transparent px-3 py-2 text-sm text-text placeholder-text-tertiary outline-none"
          />
          <button
            onClick={onClose}
            className="p-1 mr-2 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
            aria-label="关闭符号搜索"
          >
            <FiX className="w-4 h-4" />
          </button>
        </div>
        <div className="overflow-y-auto flex-1">
          {isSearching && (
            <div className="text-center text-text-tertiary text-sm py-4" role="status" aria-live="polite">搜索中...</div>
          )}
          {!isSearching && results.length === 0 && query.trim() && (
            <div className="text-center text-text-tertiary text-sm py-4">
              无匹配符号
              <div className="text-[10px] mt-1">
                提示: 确保已初始化 CodeGraph
              </div>
            </div>
          )}
          {!isSearching && results.length === 0 && !query.trim() && (
            <div className="text-center text-text-tertiary text-sm py-4">
              输入符号名称进行搜索 (Ctrl+T)
            </div>
          )}
          {results.map((symbol, i) => (
            <div
              key={`${symbol.qualifiedName}-${symbol.filePath}-${symbol.startLine}`}
              className={`flex items-center gap-2 px-3 py-2 cursor-pointer text-sm transition-colors ${
                i === selectedIndex
                  ? "bg-accent/20 text-accent"
                  : "text-text-secondary hover:bg-surface-hover"
              }`}
              {...accessibleClick(() => {
                onOpenFile(symbol.filePath, symbol.startLine);
                onClose();
              })}
              onMouseEnter={() => setSelectedIndex(i)}
            >
              <span className={`text-sm font-mono w-5 text-center flex-shrink-0 ${kindColor(symbol.kind)}`}>
                {kindIcon(symbol.kind)}
              </span>
              <div className="flex-1 min-w-0">
                <div className="truncate">
                  <span className="font-medium">{symbol.name}</span>
                </div>
                <div className="text-xs text-text-tertiary truncate">
                  {formatPath(symbol.filePath)}:{symbol.startLine}
                </div>
              </div>
              <span className="text-[10px] text-text-tertiary flex-shrink-0">
                {symbol.kind}
              </span>
            </div>
          ))}
        </div>
        {results.length > 0 && (
          <div className="border-t border-border px-3 py-1.5 text-xs text-text-tertiary flex items-center justify-between">
            <span>{results.length} 个符号</span>
            <span>
              <kbd className="px-1 bg-surface-hover rounded">↑↓</kbd> 导航{" "}
              <kbd className="px-1 bg-surface-hover rounded ml-1">Enter</kbd> 跳转{" "}
              <kbd className="px-1 bg-surface-hover rounded ml-1">Esc</kbd> 关闭
            </span>
          </div>
        )}
      </div>
    </div>
  );
}
