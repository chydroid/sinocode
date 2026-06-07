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
          // 简单模式下无法真正中断，追加提示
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
    const newId = String(tabs.length + 1);
    setTabs((prev) => [...prev, { id: newId, title: `终端 ${newId}` }]);
    setActiveTabId(newId);
  }, [tabs.length]);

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
    <div className="flex flex-col h-full bg-[#1e1e1e] text-gray-200 font-mono text-sm">
      {/* 终端控制栏 */}
      <div className="flex items-center justify-between px-2 py-1 bg-[#252526] border-b border-[#3c3c3c]">
        {/* 标签页 */}
        <div className="flex items-center gap-1">
          {tabs.map((tab) => (
            <div
              key={tab.id}
              className={`flex items-center gap-1 px-3 py-1 rounded-t text-xs cursor-pointer transition-colors ${
                tab.id === activeTabId
                  ? "bg-[#1e1e1e] text-white border-t-2 border-primary-500"
                  : "bg-[#2d2d2d] text-gray-400 hover:text-gray-200"
              }`}
              onClick={() => setActiveTabId(tab.id)}
            >
              <span>{tab.title}</span>
              <button
                className="ml-1 hover:text-red-400 transition-colors"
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
            className="p-1 text-gray-400 hover:text-white transition-colors"
            onClick={addTab}
            title="新建终端 (Ctrl+Shift+`)"
          >
            <FiPlus className="w-3.5 h-3.5" />
          </button>
        </div>

        {/* 操作按钮 */}
        <div className="flex items-center gap-2">
          <button
            className="p-1 text-gray-400 hover:text-white transition-colors"
            onClick={clearOutputs}
            title="清屏 (Ctrl+L)"
          >
            <FiTrash2 className="w-3.5 h-3.5" />
          </button>
          <button
            className="p-1 text-gray-400 hover:text-white transition-colors"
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
          <div className="text-gray-500">
            CnCoder 内置终端 v0.1.0{"\n"}
            输入命令并按 Enter 执行。{"\n"}
            提示：不支持交互式命令（如 vim, top）。{"\n\n"}
          </div>
        )}
        {outputs.map((output, index) => (
          <span
            key={index}
            className={
              output.stream === "stderr" ? "text-red-400" : "text-gray-200"
            }
          >
            {output.data}
          </span>
        ))}
        {isRunning && (
          <span className="text-yellow-400 animate-pulse">▌</span>
        )}
      </div>

      {/* 命令输入区域 */}
      <div className="flex items-center px-3 py-2 border-t border-[#3c3c3c] bg-[#252526]">
        <span className="text-green-400 mr-2 select-none">$</span>
        <input
          ref={inputRef}
          type="text"
          value={input}
          onChange={(e) => setInput(e.target.value)}
          onKeyDown={handleKeyDown}
          disabled={isRunning}
          className="flex-1 bg-transparent outline-none text-gray-200 placeholder-gray-600 disabled:opacity-50"
          placeholder={isRunning ? "命令执行中..." : "输入命令..."}
          spellCheck={false}
          autoComplete="off"
        />
      </div>
    </div>
  );
}
