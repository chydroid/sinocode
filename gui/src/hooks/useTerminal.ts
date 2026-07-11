import { invoke } from "@tauri-apps/api/core";
import { useState, useCallback, useRef, useEffect } from "react";

// 终端输出条目
export interface TerminalOutput {
  data: string;
  stream: "stdout" | "stderr";
}

export function useTerminal() {
  const [outputs, setOutputs] = useState<TerminalOutput[]>([]);
  const [isRunning, setIsRunning] = useState(false);
  const [history, setHistory] = useState<string[]>([]);
  const historyIndex = useRef(-1);
  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);

  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  // 执行终端命令
  const executeCommand = useCallback(
    async (command: string) => {
      if (!command.trim() || isRunning) return;

      // 添加到历史（保留最近 500 条）
      setHistory((prev) => [...prev, command].slice(-500));
      historyIndex.current = -1;

      setIsRunning(true);
      // 显示输入的命令（保留最近 1000 条输出）
      setOutputs((prev) => [
        ...prev,
        { data: `$ ${command}\n`, stream: "stdout" as const },
      ].slice(-1000));

      try {
        const result = await invoke<string>("execute_terminal_command", {
          command,
          cwd: null,
        });
        if (!isMountedRef.current) return;
        setOutputs((prev) => [
          ...prev,
          { data: result + "\n", stream: "stdout" as const },
        ].slice(-1000));
      } catch (e) {
        if (!isMountedRef.current) return;
        setOutputs((prev) => [
          ...prev,
          { data: `${e}\n`, stream: "stderr" as const },
        ].slice(-1000));
      } finally {
        if (isMountedRef.current) {
          setIsRunning(false);
        }
      }
    },
    [isRunning]
  );

  // 清屏
  const clearOutputs = useCallback(() => setOutputs([]), []);

  // 命令历史导航
  const navigateHistory = useCallback(
    (direction: "up" | "down") => {
      if (history.length === 0) return null;

      if (direction === "up") {
        // 向上导航：更早的命令
        const newIndex =
          historyIndex.current === -1
            ? history.length - 1
            : Math.max(0, historyIndex.current - 1);
        historyIndex.current = newIndex;
        return history[newIndex];
      } else {
        // 向下导航：更新的命令
        if (historyIndex.current === -1) return null;
        const newIndex = historyIndex.current + 1;
        if (newIndex >= history.length) {
          historyIndex.current = -1;
          return "";
        }
        historyIndex.current = newIndex;
        return history[newIndex];
      }
    },
    [history]
  );

  return {
    outputs,
    isRunning,
    executeCommand,
    clearOutputs,
    navigateHistory,
  };
}
