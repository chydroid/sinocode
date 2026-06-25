import { useState } from "react";
import { FiZap, FiWifi, FiWifiOff, FiTerminal, FiSun, FiMoon } from "react-icons/fi";
import { useTheme } from "../hooks/useTheme";

type Mode = "plan" | "act";

interface StatusBarProps {
  isConnected?: boolean;
  tokenCount?: number;
  modelName?: string;
  cost?: number;
  contextUsage?: number;
  currentIteration?: number;
  maxIterations?: number;
  terminalOpen?: boolean;
  onToggleTerminal?: () => void;
}

export default function StatusBar({
  isConnected = false,
  tokenCount = 0,
  modelName,
  cost,
  contextUsage,
  currentIteration,
  maxIterations,
  terminalOpen = false,
  onToggleTerminal,
}: StatusBarProps) {
  const [mode, setMode] = useState<Mode>("act");
  const { theme, toggleTheme } = useTheme();

  return (
    <div className="flex items-center justify-between px-3 py-0.5 bg-surface-secondary border-t border-border text-xs text-text-secondary select-none">
      {/* 左侧信息 */}
      <div className="flex items-center gap-4">
        {/* 模式切换 */}
        <button
          onClick={() => setMode(mode === "plan" ? "act" : "plan")}
          className={`flex items-center gap-1 px-2 py-0.5 rounded transition-colors ${
            mode === "plan"
              ? "bg-warning/15 text-warning"
              : "bg-success/15 text-success"
          }`}
          title={mode === "plan" ? "Plan 模式：仅规划不执行" : "Act 模式：规划并执行"}
        >
          <FiZap className="w-3 h-3" />
          <span className="uppercase font-semibold">{mode}</span>
        </button>

        {/* 当前模型 */}
        {modelName && (
          <span className="flex items-center gap-1">
            <span className="text-text-tertiary">模型:</span>
            <span>{modelName}</span>
          </span>
        )}
      </div>

      {/* 右侧信息 */}
      <div className="flex items-center gap-4">
        {/* Token 使用量 */}
        <span className="flex items-center gap-1">
          <span className="text-text-tertiary">Tokens:</span>
          <span>{tokenCount.toLocaleString()}</span>
        </span>

        {/* 费用估算 */}
        {cost !== undefined && cost > 0 && (
          <span className="flex items-center gap-1">
            <span className="text-text-tertiary">费用:</span>
            <span>~${cost.toFixed(4)}</span>
          </span>
        )}

        {/* 上下文使用率 */}
        {contextUsage !== undefined && (
          <span
            className={`flex items-center gap-1 ${
              contextUsage > 0.8 ? "text-warning" : ""
            }`}
          >
            <span className="text-text-tertiary">Ctx:</span>
            <span>{Math.round(contextUsage * 100)}%</span>
          </span>
        )}

        {/* 迭代进度 */}
        {currentIteration !== undefined && maxIterations !== undefined && (
          <span className="flex items-center gap-1">
            <span className="text-text-tertiary">Iter:</span>
            <span>
              {currentIteration}/{maxIterations}
            </span>
          </span>
        )}

        {/* 终端切换按钮 */}
        {onToggleTerminal && (
          <button
            onClick={onToggleTerminal}
            className={`flex items-center gap-1 px-2 py-0.5 rounded transition-colors ${
              terminalOpen
                ? "bg-accent/15 text-accent"
                : "hover:bg-surface-hover"
            }`}
            title="切换终端 (Ctrl+`)"
          >
            <FiTerminal className="w-3 h-3" />
            <span>终端</span>
          </button>
        )}

        {/* 主题切换按钮 */}
        <button
          onClick={toggleTheme}
          className="flex items-center gap-1 px-2 py-0.5 rounded hover:bg-surface-hover transition-colors"
          title={`当前主题: ${theme === "dark" ? "深色" : theme === "light" ? "浅色" : "高对比度"}`}
        >
          {theme === "light" ? (
            <FiSun className="w-3 h-3" />
          ) : (
            <FiMoon className="w-3 h-3" />
          )}
          <span>
            {theme === "dark" ? "深色" : theme === "light" ? "浅色" : "高对比"}
          </span>
        </button>

        {/* 连接状态 */}
        <span className="flex items-center gap-1">
          {isConnected ? (
            <>
              <FiWifi className="w-3 h-3 text-success" />
              <span className="text-success">已连接</span>
            </>
          ) : (
            <>
              <FiWifiOff className="w-3 h-3 text-error" />
              <span className="text-error">未连接</span>
            </>
          )}
        </span>
      </div>
    </div>
  );
}
