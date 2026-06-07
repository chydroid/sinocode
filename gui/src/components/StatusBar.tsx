import { useState } from "react";
import { FiZap, FiWifi, FiWifiOff, FiTerminal } from "react-icons/fi";

type Mode = "plan" | "act";

interface StatusBarProps {
  terminalOpen?: boolean;
  onToggleTerminal?: () => void;
}

export default function StatusBar({
  terminalOpen = false,
  onToggleTerminal,
}: StatusBarProps) {
  const [mode, setMode] = useState<Mode>("act");
  const [connected, setConnected] = useState(true);
  const currentModel = "DeepSeek Chat";
  const tokenCount = 0;

  return (
    <div className="flex items-center justify-between px-3 py-0.5 bg-surface-dark border-t border-border text-xs text-gray-400 select-none">
      {/* 左侧信息 */}
      <div className="flex items-center gap-4">
        {/* 模式切换 */}
        <button
          onClick={() => setMode(mode === "plan" ? "act" : "plan")}
          className={`flex items-center gap-1 px-2 py-0.5 rounded transition-colors ${
            mode === "plan"
              ? "bg-yellow-600/20 text-yellow-400"
              : "bg-green-600/20 text-green-400"
          }`}
          title={mode === "plan" ? "Plan 模式：仅规划不执行" : "Act 模式：规划并执行"}
        >
          <FiZap className="w-3 h-3" />
          <span className="uppercase font-semibold">{mode}</span>
        </button>

        {/* 当前模型 */}
        <span className="flex items-center gap-1">
          <span className="text-gray-500">模型:</span>
          <span>{currentModel}</span>
        </span>
      </div>

      {/* 右侧信息 */}
      <div className="flex items-center gap-4">
        {/* Token 使用量 */}
        <span className="flex items-center gap-1">
          <span className="text-gray-500">Tokens:</span>
          <span>{tokenCount.toLocaleString()}</span>
        </span>

        {/* 终端切换按钮 */}
        {onToggleTerminal && (
          <button
            onClick={onToggleTerminal}
            className={`flex items-center gap-1 px-2 py-0.5 rounded transition-colors ${
              terminalOpen
                ? "bg-primary-600/20 text-primary-400"
                : "hover:bg-gray-700/50"
            }`}
            title="切换终端 (Ctrl+`)"
          >
            <FiTerminal className="w-3 h-3" />
            <span>终端</span>
          </button>
        )}

        {/* 连接状态 */}
        <span className="flex items-center gap-1">
          {connected ? (
            <>
              <FiWifi className="w-3 h-3 text-green-400" />
              <span className="text-green-400">已连接</span>
            </>
          ) : (
            <>
              <FiWifiOff className="w-3 h-3 text-red-400" />
              <span className="text-red-400">未连接</span>
            </>
          )}
        </span>
      </div>
    </div>
  );
}
