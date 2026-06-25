import { useState, useRef, useEffect, useCallback } from "react";
import { FiX, FiPlus, FiTrash2, FiChevronDown } from "react-icons/fi";
import { useTerminal } from "../hooks/useTerminal";

// 终端标签页
interface TerminalTab {
  id: string;
  title: string;
}

interface TerminalProps {
  onClose: () => void;
}

export default function Terminal({ onClose }: TerminalProps) {
  // 多标签页支持
  const [tabs, setTabs] = useState<TerminalTab[]>([
    { id: "1", title: "终端 1" },
  ]);
  const [activeTabId, setActiveTabId] = useState("1");
  const tabCounterRef = useRef(1);

  // 每个标签页有独立的 terminal hook 实例
  // 为简化实现，当前使用单个终端实例
  const { outputs, isRunning, executeCommand, clearOutputs, navigateHistory } =
    useTerminal();

  const [input, setInput] = useState("");
  const outputRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  // 自动滚动到底部
  useEffect(() => {
    if (outputRef.current) {
      outputRef.current.scrollTop = outputRef.current.scrollHeight;
    }
  }, [outputs]);

  // 聚焦输入框
  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  // 执行命令
  const handleSubmit = useCallback(() => {
    const cmd = input.trim();
    if (!cmd || isRunning) return;
    setInput("");
    executeCommand(cmd);
  }, [input, isRunning, executeCommand]);

  // 键盘事件处理
  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLInputElement>) => {
      // Enter: 执行命令
      if (e.key === "Enter") {
        e.preventDefault();
        handleSubmit();
        return;
      }

      // Ctrl+C: 中断当前命令
      if (e.key === "c" && e.ctrlKey) {
        e.preventDefault();
        if (isRunning) {
          setInput("");
        }
        return;
      }

      // Ctrl+L: 清屏
      if (e.key === "l" && e.ctrlKey) {
        e.preventDefault();
        clearOutputs();
        return;
      }

      // 上箭头：历史导航（更早的命令）
      if (e.key === "ArrowUp") {
        e.preventDefault();
        const prev = navigateHistory("up");
        if (prev !== null) setInput(prev);
        return;
      }

      // 下箭头：历史导航（更新的命令）
      if (e.key === "ArrowDown") {
        e.preventDefault();
        const next = navigateHistory("down");
        if (next !== null) setInput(next);
        return;
      }
    },
    [handleSubmit, isRunning, clearOutputs, navigateHistory]
  );

  // 新建终端标签页
  const addTab = useCallback(() => {
    tabCounterRef.current += 1;
    const newId = String(tabCounterRef.current);
    setTabs((prev) => [...prev, { id: newId, title: `终端 ${newId}` }]);
    setActiveTabId(newId);
  }, []);

  // 关闭终端标签页
  const closeTab = useCallback(
    (id: string) => {
      if (tabs.length <= 1) {
        onClose();
        return;
      }
      const newTabs = tabs.filter((t) => t.id !== id);
      setTabs(newTabs);
      if (activeTabId === id) {
        setActiveTabId(newTabs[newTabs.length - 1].id);
      }
    },
    [tabs, activeTabId, onClose]
  );

  return (
    <div
      className="flex flex-col h-full font-mono text-sm"
      style={{
        backgroundColor: "var(--terminal-bg)",
        color: "var(--terminal-text)",
      }}
    >
      {/* 终端控制栏 */}
      <div
        className="flex items-center justify-between px-2 py-1 border-b"
        style={{
          backgroundColor: "var(--terminal-toolbar)",
          borderColor: "var(--terminal-border)",
        }}
      >
        {/* 标签页 */}
        <div className="flex items-center gap-1">
          {tabs.map((tab) => (
            <div
              key={tab.id}
              className={`flex items-center gap-1 px-3 py-1 rounded-t text-xs cursor-pointer transition-colors ${
                tab.id === activeTabId
                  ? "border-t-2 border-accent"
                  : "opacity-60 hover:opacity-100"
              }`}
              style={{
                backgroundColor:
                  tab.id === activeTabId
                    ? "var(--terminal-bg)"
                    : "var(--terminal-toolbar)",
                color: tab.id === activeTabId ? "var(--terminal-text)" : "var(--terminal-cursor)",
              }}
              onClick={() => setActiveTabId(tab.id)}
            >
              <span>{tab.title}</span>
              <button
                className="ml-1 hover:text-error transition-colors"
                onClick={(e) => {
                  e.stopPropagation();
                  closeTab(tab.id);
                }}
                title="关闭标签页"
              >
                <FiX className="w-3 h-3" />
              </button>
            </div>
          ))}
          <button
            className="p-1 opacity-60 hover:opacity-100 transition-opacity"
            onClick={addTab}
            title="新建终端 (Ctrl+Shift+`)"
          >
            <FiPlus className="w-3.5 h-3.5" />
          </button>
        </div>

        {/* 操作按钮 */}
        <div className="flex items-center gap-2">
          <button
            className="p-1 opacity-60 hover:opacity-100 transition-opacity"
            onClick={clearOutputs}
            title="清屏 (Ctrl+L)"
          >
            <FiTrash2 className="w-3.5 h-3.5" />
          </button>
          <button
            className="p-1 opacity-60 hover:opacity-100 transition-opacity"
            onClick={onClose}
            title="关闭终端"
          >
            <FiChevronDown className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>

      {/* 终端输出区域 */}
      <div
        ref={outputRef}
        className="flex-1 overflow-auto p-3 whitespace-pre-wrap break-all leading-5"
        onClick={() => inputRef.current?.focus()}
      >
        {outputs.length === 0 && (
          <div style={{ color: "var(--terminal-cursor)" }}>
            CnCoder 内置终端 v0.1.0{"\n"}
            输入命令并按 Enter 执行。{"\n"}
            提示：不支持交互式命令（如 vim, top）。{"\n\n"}
          </div>
        )}
        {outputs.map((output, index) => (
          <span
            key={index}
            style={{
              color:
                output.stream === "stderr"
                  ? "var(--terminal-red)"
                  : "var(--terminal-text)",
            }}
          >
            {output.data}
          </span>
        ))}
        {isRunning && (
          <span
            className="animate-pulse"
            style={{ color: "var(--terminal-cursor)" }}
          >
            ▌
          </span>
        )}
      </div>

      {/* 命令输入区域 */}
      <div
        className="flex items-center px-3 py-2 border-t"
        style={{
          borderColor: "var(--terminal-border)",
          backgroundColor: "var(--terminal-toolbar)",
        }}
      >
        <span
          className="mr-2 select-none"
          style={{ color: "var(--terminal-green)" }}
        >
          $
        </span>
        <input
          ref={inputRef}
          type="text"
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={handleKeyDown}
          disabled={isRunning}
          className="flex-1 bg-transparent outline-none placeholder:text-text-tertiary disabled:opacity-50"
          style={{ color: "var(--terminal-text)" }}
          placeholder={isRunning ? "命令执行中..." : "输入命令..."}
          spellCheck={false}
          autoComplete="off"
        />
      </div>
    </div>
  );
}
