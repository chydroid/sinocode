import { useState, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FiSearch, FiFile, FiAlignLeft, FiEdit2 } from "react-icons/fi";
import { toast } from "./Toast";
import { accessibleClick } from "../utils/a11y";

interface SearchPanelProps {
  isOpen: boolean;
  initialMode?: "files" | "content" | "replace";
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

interface ReplacePreview {
  filePath: string;
  line: number;
  oldText: string;
  newText: string;
}

export default function SearchPanel({
  isOpen,
  initialMode,
  onClose,
  onOpenFile,
  projectRoot,
}: SearchPanelProps) {
  const [query, setQuery] = useState("");
  const [mode, setMode] = useState<"files" | "content" | "replace">("files");
  const [results, setResults] = useState<SearchResult[]>([]);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [isSearching, setIsSearching] = useState(false);
  const [searchError, setSearchError] = useState(false);
  const [searchNonce, setSearchNonce] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  // 请求序号，防止旧请求结果覆盖新请求结果
  const requestSeqRef = useRef(0);
  // 替换预览请求序号，防止旧请求结果覆盖新请求结果
  const replaceSeqRef = useRef(0);
  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);

  // 替换模式状态
  const [replaceText, setReplaceText] = useState("");
  const [useRegex, setUseRegex] = useState(false);
  const [filePattern, setFilePattern] = useState("");
  const [replacePreviews, setReplacePreviews] = useState<ReplacePreview[]>([]);
  const [isReplacing, setIsReplacing] = useState(false);

  // 打开时重置并聚焦
  useEffect(() => {
    isMountedRef.current = true;
    let focusTimer: ReturnType<typeof setTimeout>;
    if (isOpen) {
      setQuery("");
      setResults([]);
      setSelectedIndex(0);
      setReplacePreviews([]);
      if (initialMode) setMode(initialMode);
      focusTimer = setTimeout(() => inputRef.current?.focus(), 50);
    }
    return () => {
      isMountedRef.current = false;
      clearTimeout(focusTimer);
    };
  }, [isOpen, initialMode]);

  // 防抖搜索（替换模式不自动搜索，需点击预览按钮）
  useEffect(() => {
    if (mode === "replace") {
      requestSeqRef.current++;
      setResults([]);
      setSearchError(false);
      setIsSearching(false);
      return;
    }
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
          // 丢弃过期请求结果，或组件已卸载
          if (seq !== requestSeqRef.current || !isMountedRef.current) return;
          setResults(files.map((f) => ({ path: f, type: "file" as const })));
        } else {
          const matches = await invoke<
            Array<{ path: string; line: number; preview: string }>
          >("grep_content", {
            path: projectRoot,
            pattern: query,
          });
          // 丢弃过期请求结果，或组件已卸载
          if (seq !== requestSeqRef.current || !isMountedRef.current) return;
          setResults(
            matches.map((m) => ({
              path: m.path,
              type: "content" as const,
              line: m.line,
              preview: m.preview,
            }))
          );
        }
        if (!isMountedRef.current) return;
        setSelectedIndex(0);
      } catch (e) {
        console.error("搜索失败:", e);
        toast("error", `搜索失败: ${String(e)}`);
        if (seq !== requestSeqRef.current || !isMountedRef.current) return;
        setResults([]);
        setSearchError(true);
      }
      if (seq === requestSeqRef.current && isMountedRef.current) {
        setIsSearching(false);
      }
    }, 300);

    return () => clearTimeout(debounce);
  }, [query, mode, projectRoot, searchNonce]);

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

  // 替换预览
  const handlePreviewReplace = async () => {
    if (!query.trim() || !projectRoot) return;
    const seq = ++replaceSeqRef.current;
    setIsReplacing(true);
    try {
      const previews = await invoke<ReplacePreview[]>(
        "replace_in_files",
        { path: projectRoot, pattern: query, replacement: replaceText, useRegex, filePattern: filePattern || null }
      );
      if (seq !== replaceSeqRef.current || !isMountedRef.current) return;
      setReplacePreviews(previews);
      if (previews.length === 0) {
        toast("info", "无匹配结果");
      }
    } catch (e) {
      if (seq !== replaceSeqRef.current || !isMountedRef.current) return;
      toast("error", `替换预览失败: ${e}`);
    }
    if (isMountedRef.current) setIsReplacing(false);
  };

  // 应用替换
  const handleApplyReplace = async () => {
    if (replacePreviews.length === 0) return;
    setIsReplacing(true);
    try {
      const count = await invoke<number>("apply_replacements", { replacements: replacePreviews });
      if (!isMountedRef.current) return;
      toast("success", `已替换 ${count} 个文件`);
      setReplacePreviews([]);
      setQuery("");
      onClose();
    } catch (e) {
      if (!isMountedRef.current) return;
      toast("error", `替换失败: ${e}`);
    }
    if (isMountedRef.current) setIsReplacing(false);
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
      className="fixed inset-0 z-50 flex items-start justify-center pt-[15vh] bg-black/50"
      onClick={onClose}
    >
      <div
        className="w-[600px] max-w-[90vw] max-h-[500px] bg-surface-secondary border border-border rounded-lg shadow-2xl overflow-hidden flex flex-col"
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
            <button
              onClick={() => setMode("replace")}
              className={`flex items-center gap-1 px-3 py-2 text-xs transition-colors ${
                mode === "replace"
                  ? "bg-accent/20 text-accent"
                  : "text-text-secondary hover:bg-surface-hover"
              }`}
              aria-label="在文件中替换"
              aria-pressed={mode === "replace"}
            >
              <FiEdit2 className="w-3 h-3" />
              替换
            </button>
          </div>
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={handleKeyDown}
            placeholder={
              mode === "files" ? "搜索文件名..." : mode === "content" ? "搜索文件内容..." : "搜索要替换的内容..."
            }
            className="flex-1 bg-transparent px-3 py-2 text-sm text-text placeholder-text-tertiary outline-none"
          />
          <FiSearch className="w-4 h-4 text-text-tertiary mr-3 flex-shrink-0" />
        </div>

        {/* 替换模式：替换输入框 + 选项 + 按钮 */}
        {mode === "replace" && (
          <div className="border-b border-border px-3 py-2 space-y-2">
            <div className="flex items-center gap-2">
              <FiEdit2 className="w-3.5 h-3.5 text-text-tertiary flex-shrink-0" />
              <input
                type="text"
                value={replaceText}
                onChange={(e) => setReplaceText(e.target.value)}
                placeholder="替换为..."
                className="flex-1 bg-transparent text-sm text-text placeholder-text-tertiary outline-none"
              />
            </div>
            <div className="flex items-center gap-3">
              <label className="flex items-center gap-1 text-xs text-text-secondary cursor-pointer">
                <input
                  type="checkbox"
                  checked={useRegex}
                  onChange={(e) => setUseRegex(e.target.checked)}
                  className="w-3 h-3"
                />
                正则表达式
              </label>
              <input
                type="text"
                value={filePattern}
                onChange={(e) => setFilePattern(e.target.value)}
                placeholder="文件过滤 (如 *.rs)"
                className="flex-1 bg-surface px-2 py-1 text-xs text-text placeholder-text-tertiary rounded outline-none border border-border"
              />
              <button
                onClick={handlePreviewReplace}
                disabled={!query.trim() || isReplacing}
                className="px-3 py-1 text-xs bg-accent/20 text-accent rounded hover:bg-accent/30 transition-colors disabled:opacity-40"
              >
                {isReplacing ? "预览中..." : "预览"}
              </button>
              <button
                onClick={handleApplyReplace}
                disabled={replacePreviews.length === 0 || isReplacing}
                className="px-3 py-1 text-xs bg-success/20 text-success rounded hover:bg-success/30 transition-colors disabled:opacity-40"
              >
                全部替换
              </button>
            </div>
          </div>
        )}

        {/* 搜索结果 / 替换预览 */}
        <div className="overflow-y-auto flex-1">
          {mode === "replace" ? (
            <>
              {isReplacing && (
                <div className="text-center text-text-tertiary text-sm py-4">
                  预览中...
                </div>
              )}
              {!isReplacing && replacePreviews.length === 0 && query.trim() && (
                <div className="text-center text-text-tertiary text-sm py-4">
                  点击"预览"查看替换结果
                </div>
              )}
              {!isReplacing && replacePreviews.length === 0 && !query.trim() && (
                <div className="text-center text-text-tertiary text-sm py-4">
                  输入搜索内容进行替换 (Ctrl+H)
                </div>
              )}
              {replacePreviews.map((preview) => (
                <div
                  key={`${preview.filePath}-${preview.line}`}
                  className="px-3 py-2 border-b border-border hover:bg-surface-hover transition-colors"
                >
                  <div className="flex items-center gap-2 mb-1">
                    <FiFile className="w-3 h-3 text-text-tertiary flex-shrink-0" />
                    <span className="text-xs text-text-secondary truncate">
                      {getFileName(preview.filePath)}
                    </span>
                    <span className="text-[10px] text-text-tertiary">
                      :{preview.line}
                    </span>
                  </div>
                  <div className="font-mono text-xs">
                    <div className="text-error line-through opacity-70 break-all">
                      {preview.oldText}
                    </div>
                    <div className="text-success break-all mt-0.5">
                      {preview.newText}
                    </div>
                  </div>
                </div>
              ))}
            </>
          ) : (
            <>
              {isSearching && (
                <div className="text-center text-text-tertiary text-sm py-4" role="status" aria-live="polite">
                  搜索中...
                </div>
              )}
              {!isSearching && results.length === 0 && query.trim() && (
                <div
                  className={`text-center text-sm py-4 ${searchError ? "text-error" : "text-text-tertiary"}`}
                  role={searchError ? "alert" : undefined}
                >
                  {searchError ? "搜索失败，请重试" : "无结果"}
                  {searchError && (
                    <button
                      onClick={() => { setSearchError(false); setSearchNonce((n) => n + 1); }}
                      className="ml-2 px-2 py-0.5 text-xs rounded bg-accent text-white hover:bg-accent/90 transition-colors"
                    >
                      重试
                    </button>
                  )}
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
                  key={`${result.path}-${result.line ?? ""}`}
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
            </>
          )}
        </div>

        {/* 底部提示 */}
        {(results.length > 0 || replacePreviews.length > 0) && (
          <div className="border-t border-border px-3 py-1.5 text-xs text-text-tertiary flex items-center justify-between">
            <span>
              {mode === "replace"
                ? `${replacePreviews.length} 个匹配`
                : `${results.length} 个结果`}
            </span>
            {mode !== "replace" && (
              <span>
                <kbd className="px-1 bg-surface-hover rounded">↑↓</kbd> 导航{" "}
                <kbd className="px-1 bg-surface-hover rounded ml-1">Enter</kbd>{" "}
                打开 <kbd className="px-1 bg-surface-hover rounded ml-1">Esc</kbd>{" "}
                关闭
              </span>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
