import { useState, useEffect, useRef, useCallback } from "react";
import { FiX, FiFileText } from "react-icons/fi";
import { accessibleClick } from "../utils/a11y";

export interface ReferenceItem {
  name: string;
  filePath: string;
  line: number;
  column: number;
  kind: string;
}

interface ReferencesWidgetProps {
  position: { top: number; left: number };
  references: ReferenceItem[];
  onJumpTo: (filePath: string, line: number) => void;
  onClose: () => void;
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

export default function ReferencesWidget({ position, references, onJumpTo, onClose }: ReferencesWidgetProps) {
  const [selectedIndex, setSelectedIndex] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);

  const getFileName = (path: string) => path.split(/[\\/]/).pop() || path;

  const handleKeyDown = useCallback((e: KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      onClose();
    } else if (e.key === "ArrowDown" && selectedIndex < references.length - 1) {
      e.preventDefault();
      setSelectedIndex(selectedIndex + 1);
    } else if (e.key === "ArrowUp" && selectedIndex > 0) {
      e.preventDefault();
      setSelectedIndex(selectedIndex - 1);
    } else if (e.key === "Enter" && references[selectedIndex]) {
      e.preventDefault();
      onJumpTo(references[selectedIndex].filePath, references[selectedIndex].line);
      onClose();
    }
  }, [selectedIndex, references, onJumpTo, onClose]);

  useEffect(() => {
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [handleKeyDown]);

  useEffect(() => {
    const el = listRef.current?.children[selectedIndex] as HTMLElement;
    el?.scrollIntoView({ block: "nearest" });
  }, [selectedIndex]);

  return (
    <div
      className="fixed z-50 bg-surface-secondary border border-accent rounded-lg shadow-2xl overflow-hidden flex flex-col"
      style={{ top: position.top, left: position.left, minWidth: 420, maxWidth: 600, maxHeight: 320 }}
    >
      <div className="flex items-center justify-between px-3 py-1.5 border-b border-border bg-surface">
        <span className="text-xs font-medium text-text">
          引用 ({references.length})
        </span>
        <button
          onClick={onClose}
          className="p-1 rounded text-text-tertiary hover:bg-surface-hover hover:text-text transition-colors"
          aria-label="关闭引用列表"
        >
          <FiX className="w-3.5 h-3.5" />
        </button>
      </div>
      <div ref={listRef} className="flex-1 overflow-auto">
        {references.length === 0 ? (
          <div className="text-center text-text-tertiary text-xs py-4">无引用</div>
        ) : (
          references.map((ref, i) => (
            <div
              key={i}
              className={`flex items-start gap-2 px-3 py-1.5 cursor-pointer transition-colors ${
                i === selectedIndex ? "bg-accent/20" : "hover:bg-surface-hover"
              }`}
              {...accessibleClick(() => {
                onJumpTo(ref.filePath, ref.line);
                onClose();
              })}
              onMouseEnter={() => setSelectedIndex(i)}
            >
              <span className="text-xs font-mono text-accent w-4 text-center flex-shrink-0">
                {kindIcon(ref.kind)}
              </span>
              <FiFileText className="w-3 h-3 mt-0.5 text-text-tertiary flex-shrink-0" />
              <div className="flex-1 min-w-0">
                <span className="text-xs text-text font-medium">{ref.name}</span>
                <div className="text-[10px] text-text-tertiary truncate">
                  {getFileName(ref.filePath)}:{ref.line}
                </div>
              </div>
            </div>
          ))
        )}
      </div>
      {references.length > 0 && (
        <div className="px-3 py-1 border-t border-border text-[10px] text-text-tertiary">
          <kbd className="px-1 bg-surface-hover rounded">↑↓</kbd> 导航{" "}
          <kbd className="px-1 bg-surface-hover rounded ml-1">Enter</kbd> 跳转{" "}
          <kbd className="px-1 bg-surface-hover rounded ml-1">Esc</kbd> 关闭
        </div>
      )}
    </div>
  );
}
