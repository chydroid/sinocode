import { useState, useRef, useEffect, useCallback } from "react";
import { FiCheck, FiX, FiLoader } from "react-icons/fi";

interface InlineEditInputProps {
  position: { top: number; left: number };
  onSubmit: (instruction: string) => void;
  onCancel: () => void;
  loading: boolean;
}

export function InlineEditInput({ position, onSubmit, onCancel, loading }: InlineEditInputProps) {
  const [instruction, setInstruction] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === "Escape") {
      e.preventDefault();
      onCancel();
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (instruction.trim() && !loading) {
        onSubmit(instruction.trim());
      }
    }
  };

  return (
    <div
      className="fixed z-50 flex items-center gap-1 bg-surface-secondary border border-accent rounded-lg shadow-2xl px-2 py-1.5"
      style={{ top: position.top, left: position.left, minWidth: 360 }}
    >
      <input
        ref={inputRef}
        type="text"
        value={instruction}
        onChange={(e) => setInstruction(e.target.value)}
        onKeyDown={handleKeyDown}
        placeholder="输入编辑指令..."
        disabled={loading}
        className="flex-1 bg-transparent text-sm text-text placeholder-text-tertiary outline-none"
      />
      {loading ? (
        <FiLoader className="w-4 h-4 text-accent animate-spin flex-shrink-0" />
      ) : (
        <>
          <button
            onClick={() => instruction.trim() && onSubmit(instruction.trim())}
            disabled={!instruction.trim()}
            className="p-1 rounded text-success hover:bg-success/15 transition-colors disabled:opacity-30"
            title="提交 (Enter)"
            aria-label="提交编辑"
          >
            <FiCheck className="w-4 h-4" />
          </button>
          <button
            onClick={onCancel}
            className="p-1 rounded text-error hover:bg-error/15 transition-colors"
            title="取消 (Esc)"
            aria-label="取消编辑"
          >
            <FiX className="w-4 h-4" />
          </button>
        </>
      )}
    </div>
  );
}

interface InlineEditDiffProps {
  position: { top: number; left: number };
  originalText: string;
  modifiedText: string;
  onAccept: () => void;
  onReject: () => void;
}

export function InlineEditDiff({ position, originalText, modifiedText, onAccept, onReject }: InlineEditDiffProps) {
  const handleKeyDown = useCallback((e: KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      onReject();
    } else if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      onAccept();
    }
  }, [onAccept, onReject]);

  useEffect(() => {
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [handleKeyDown]);

  return (
    <div
      className="fixed z-50 bg-surface-secondary border border-border rounded-lg shadow-2xl overflow-hidden"
      style={{ top: position.top, left: position.left, minWidth: 400, maxWidth: 600 }}
    >
      <div className="max-h-60 overflow-auto">
        <pre className="text-xs font-mono p-2">
          <div className="text-error line-through opacity-70 whitespace-pre-wrap break-all">
            {originalText}
          </div>
          <div className="text-success whitespace-pre-wrap break-all mt-1">
            {modifiedText}
          </div>
        </pre>
      </div>
      <div className="flex items-center justify-between px-2 py-1 border-t border-border bg-surface">
        <span className="text-[10px] text-text-tertiary">
          <kbd className="px-1 bg-surface-hover rounded">Ctrl+Enter</kbd> 接受{" "}
          <kbd className="px-1 bg-surface-hover rounded ml-1">Esc</kbd> 拒绝
        </span>
        <div className="flex gap-1">
          <button
            onClick={onReject}
            className="flex items-center gap-1 px-2 py-1 text-xs rounded text-error hover:bg-error/15 transition-colors"
          >
            <FiX className="w-3 h-3" />
            拒绝
          </button>
          <button
            onClick={onAccept}
            className="flex items-center gap-1 px-2 py-1 text-xs rounded text-success hover:bg-success/15 transition-colors"
          >
            <FiCheck className="w-3 h-3" />
            接受
          </button>
        </div>
      </div>
    </div>
  );
}
