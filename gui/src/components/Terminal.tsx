import { useState, useRef, useEffect, useCallback } from "react";
import { FiTrash2, FiChevronDown } from "react-icons/fi";
import { invoke } from "@tauri-apps/api/core";
import { useTerminal } from "../hooks/useTerminal";

interface TerminalProps {
  onClose: () => void;
  /** 终端输入草稿（由 Layout 在内存中持有，关闭面板后重开仍保留） */
  input: string;
  onInputChange: (value: string) => void;
}

export default function Terminal({ onClose, input, onInputChange }: TerminalProps) {
  // R14-F3: 移除多标签 UI（原实现所有标签共享同一 useTerminal 实例，
  // 切换标签时输出/历史/运行状态不会隔离，造成用户困惑）
  const [appVersion, setAppVersion] = useState("...");

  // 获取应用版本号
  useEffect(() => {
    invoke<string>("get_version")
      .then((v) => setAppVersion(v))
      .catch(() => setAppVersion("unknown"));
  }, []);

  const { outputs, isRunning, executeCommand, clearOutputs, navigateHistory } =
    useTerminal();

  const outputRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);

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
    onInputChange("");
    executeCommand(cmd);
  }, [input, isRunning, executeCommand, onInputChange]);

  // 键盘事件处理
  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      // Enter: 执行命令（Shift+Enter 换行）
      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        handleSubmit();
        return;
      }

      // Ctrl+C: 中断当前命令
      if (e.key === "c" && e.ctrlKey) {
        e.preventDefault();
        if (isRunning) {
          onInputChange("");
        }
        return;
      }

      // Ctrl+L: 清屏
      if (e.key === "l" && e.ctrlKey) {
        e.preventDefault();
        clearOutputs();
        return;
      }

      // 上箭头：历史导航（仅当光标在第一行时）
      if (e.key === "ArrowUp" && e.currentTarget.selectionStart === 0) {
        e.preventDefault();
        const prev = navigateHistory("up");
        if (prev !== null) onInputChange(prev);
        return;
      }

      // 下箭头：历史导航（仅当光标在最后一行时）
      if (e.key === "ArrowDown" && e.currentTarget.selectionStart === input.length) {
        e.preventDefault();
        const next = navigateHistory("down");
        if (next !== null) onInputChange(next);
        return;
      }
    },
    [handleSubmit, isRunning, clearOutputs, navigateHistory, input.length, onInputChange]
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
        {/* 终端标题 */}
        <div className="flex items-center gap-1 px-3 py-1 text-xs">
          <span style={{ color: "var(--terminal-text)" }}>终端</span>
        </div>

        {/* 操作按钮 */}
        <div className="flex items-center gap-2">
          <button
            className="p-1 opacity-60 hover:opacity-100 transition-opacity"
            onClick={clearOutputs}
            title="清屏 (Ctrl+L)"
            aria-label="清屏"
          >
            <FiTrash2 className="w-3.5 h-3.5" />
          </button>
          <button
            className="p-1 opacity-60 hover:opacity-100 transition-opacity"
            onClick={onClose}
            title="关闭终端"
            aria-label="关闭终端"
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
            SinoCode 内置终端 v{appVersion}{"\n"}
            使用宿主机原生 Shell（Windows: PowerShell / Linux·macOS: bash/zsh）{"\n"}
            输入命令并按 Enter 执行，Shift+Enter 换行。{"\n"}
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

      {/* 命令输入区域 - 至少三行 */}
      <div
        className="px-3 py-2 border-t flex gap-2 items-start"
        style={{
          borderColor: "var(--terminal-border)",
          backgroundColor: "var(--terminal-toolbar)",
        }}
      >
        <span
          className="select-none mt-1 flex-shrink-0"
          style={{ color: "var(--terminal-green)" }}
        >
          $
        </span>
        <textarea
          ref={inputRef}
          value={input}
          onChange={(e) => onInputChange(e.target.value)}
          onKeyDown={handleKeyDown}
          disabled={isRunning}
          rows={3}
          className="flex-1 bg-transparent outline-none placeholder:text-text-tertiary disabled:opacity-50 resize-none leading-5"
          style={{
            color: "var(--terminal-text)",
            minHeight: "4.5rem",
          }}
          placeholder={isRunning ? "命令执行中..." : "输入命令... (Shift+Enter 换行)"}
          spellCheck={false}
          autoComplete="off"
        />
      </div>
    </div>
  );
}
