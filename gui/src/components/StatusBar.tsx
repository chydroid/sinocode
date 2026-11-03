import { useState, useCallback, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { FiZap, FiWifi, FiWifiOff, FiTerminal, FiSun, FiMoon, FiCpu, FiActivity } from "react-icons/fi";
import { useTheme } from "../hooks/useTheme";

type Mode = "plan" | "act";

type AgentMode = "Build" | "Plan" | "Compose" | "Review" | "Debug";
type EffortLevel = "None" | "Low" | "Medium" | "High" | "XHigh";

const AGENT_MODES: AgentMode[] = ["Build", "Plan", "Compose", "Review", "Debug"];
const EFFORT_LEVELS: EffortLevel[] = ["None", "Low", "Medium", "High"];
const EFFORT_LABELS: Record<EffortLevel, string> = {
  None: "不推理",
  Low: "浅推理",
  Medium: "中等推理",
  High: "深度推理",
  XHigh: "极限推理",
};
const MODE_LABELS: Record<AgentMode, string> = {
  Build: "构建",
  Plan: "计划",
  Compose: "编排",
  Review: "审查",
  Debug: "调试",
};

interface StatusBarProps {
  isConnected?: boolean;
  /** 连接失败时的错误信息（连接成功时为 null） */
  connectionError?: string | null;
  tokenCount?: number;
  modelName?: string;
  cost?: number;
  contextUsage?: number;
  /** 上下文窗口总容量（Token），用于在 Ctx 悬停时展示 "已用/总容量" */
  contextWindow?: number;
  currentIteration?: number;
  maxIterations?: number;
  toolCallCount?: number;
  terminalOpen?: boolean;
  onToggleTerminal?: () => void;
  /** 初始 plan_mode 状态（来自后端配置） */
  planMode?: boolean;
}

export default function StatusBar({
  isConnected = false,
  connectionError = null,
  tokenCount = 0,
  cost,
  contextUsage,
  contextWindow = 200000,
  currentIteration,
  maxIterations,
  toolCallCount,
  terminalOpen = false,
  onToggleTerminal,
  planMode = false,
}: StatusBarProps) {
  const [mode, setMode] = useState<Mode>(planMode ? "plan" : "act");
  const { theme, toggleTheme } = useTheme();
  // R15-F6: AgentMode 和 EffortLevel 状态
  const [agentMode, setAgentMode] = useState<AgentMode>("Build");
  const [effortLevel, setEffortLevel] = useState<EffortLevel>("Medium");
  const [showModePicker, setShowModePicker] = useState(false);
  const [showEffortPicker, setShowEffortPicker] = useState(false);
  // 模式切换历史（基于 mode_history 命令）
  const [modeHistory, setModeHistory] = useState<Array<{
    from: string;
    to: string;
    at: string;
    reason: string | null;
  }>>([]);
  const isMountedRef = useRef(true);
  const modeHistorySeqRef = useRef(0);

  useEffect(() => {
    isMountedRef.current = true;
    return () => { isMountedRef.current = false; };
  }, []);

  // 同步外部 planMode prop 变化（如 Settings 中切换配置）
  useEffect(() => {
    setMode(planMode ? "plan" : "act");
  }, [planMode]);

  // 回读后端的思考级别。唯一写入口是 effort::set_effort_level（含落盘与预算换算），
  // 这里只负责让标签不落后于后端——/think 与 /ultra 那类斜杠命令也在后端改。
  const refreshEffortLevel = useCallback(() => {
    invoke<string>("get_effort_level").then((e) => {
      if (!isMountedRef.current) return;
      // 后端返回 "Low" / "Medium" / "High" / "XHigh"
      const level = e.replace(/["']/g, "") as EffortLevel;
      // 用标签表而不是 EFFORT_LEVELS 判定：后者是下拉候选，不含 XHigh，
      // 否则 /ultra 改成功后状态栏仍显示旧档位。
      if (EFFORT_LABELS[level]) setEffortLevel(level);
    }).catch(() => {});
  }, []);

  // R15-F6: 初始化时加载当前 AgentMode 和 EffortLevel
  const refreshAgentMode = useCallback(() => {
    // 后端 mode_get 回的是 snake_case（"plan"），这里的键表是 PascalCase（"Plan"）。
    // 不规范化就查不到 MODE_LABELS，芯片直接空掉——状态栏从此看不出当前模式。
    invoke<string>("mode_get").then((m) => {
      if (!isMountedRef.current) return;
      const raw = m.replace(/["']/g, "");
      const label = (raw.charAt(0).toUpperCase() + raw.slice(1).toLowerCase()) as AgentMode;
      if (MODE_LABELS[label]) setAgentMode(label);
    }).catch(() => {});
  }, []);

  useEffect(() => {
    refreshAgentMode();
    refreshEffortLevel();
  }, [refreshAgentMode, refreshEffortLevel]);

  // 斜杠命令改到界面状态时同步回读/执行：级别回读，主题交给 ThemeContext
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let active = true;
    (async () => {
      try {
        unlisten = await listen<{ action: string }>("slash-ui", (e) => {
          if (!active || !isMountedRef.current) return;
          const action = e.payload?.action;
          if (action === "effort-changed") {
            refreshEffortLevel();
          } else if (action === "mode-changed") {
            // /plan 在后端改的是 mode_state（工具放行与否的唯一真相），
            // 这里只回读标签，否则模式芯片会一直显示切换前的模式。
            refreshAgentMode();
          } else if (action === "toggle-theme") {
            // 主题的真相在前端（渲染与 localStorage 都归 ThemeContext），后端只把
            // 动作送过来，走的是状态栏主题按钮同一个开关——自己算下一个主题会切劈。
            toggleTheme();
          }
        });
      } catch {
        // 监听失败静默（非关键路径）
      }
    })();
    return () => {
      active = false;
      unlisten?.();
    };
  }, [refreshEffortLevel, refreshAgentMode, toggleTheme]);

  // R15-F3: 打开模式选择器时加载切换历史（带 seq 保护防止旧结果覆盖新请求）
  useEffect(() => {
    if (showModePicker) {
      const seq = ++modeHistorySeqRef.current;
      invoke<Array<{ from: string; to: string; at: string; reason: string | null }>>("mode_history")
        .then((h) => {
          if (seq !== modeHistorySeqRef.current || !isMountedRef.current) return;
          // 仅保留最近 5 条，倒序展示（最新在上）
          setModeHistory(h.slice(-5).reverse());
        })
        .catch(() => {
          if (seq !== modeHistorySeqRef.current || !isMountedRef.current) return;
          setModeHistory([]);
        });
    }
  }, [showModePicker]);

  // 点击外部关闭下拉框
  useEffect(() => {
    if (!showModePicker && !showEffortPicker) return;
    const handleClickOutside = () => {
      setShowModePicker(false);
      setShowEffortPicker(false);
    };
    document.addEventListener('click', handleClickOutside);
    return () => document.removeEventListener('click', handleClickOutside);
  }, [showModePicker, showEffortPicker]);

  // 切换 Plan/Act 模式并同步到后端配置（下一条消息生效）
  const handleToggleMode = useCallback(() => {
    const newMode: Mode = mode === "plan" ? "act" : "plan";
    setMode(newMode);
    invoke("set_config", {
      key: "plan_mode",
      value: String(newMode === "plan"),
    }).catch((e) => {
      console.error("同步 plan_mode 到后端失败:", e);
      // 使用函数式更新避免闭包陈旧值
      setMode((prev) => (prev === newMode ? mode : prev));
    });
  }, [mode]);

  // R15-F6: 切换 AgentMode
  const handleSetAgentMode = useCallback((m: AgentMode) => {
    const prev = agentMode;
    setAgentMode(m);
    setShowModePicker(false);
    invoke("mode_set", { target: m.toLowerCase() }).catch((e) => {
      console.error("切换 AgentMode 失败:", e);
      setAgentMode(prev);
    });
  }, [agentMode]);

  // R15-F6: 切换 EffortLevel
  const handleSetEffortLevel = useCallback((l: EffortLevel) => {
    const prev = effortLevel;
    setEffortLevel(l);
    setShowEffortPicker(false);
    const apiLevel = l === "XHigh" ? "xhigh" : l.toLowerCase();
    invoke("set_effort_level", { level: apiLevel }).catch((e) => {
      console.error("切换 EffortLevel 失败:", e);
      setEffortLevel(prev);
    });
  }, [effortLevel]);

  return (
    <div className="flex items-center justify-between px-3 py-0.5 bg-surface-secondary border-t border-divider text-xs text-text-secondary select-none">
      {/* 左侧信息 */}
      <div className="flex items-center gap-4">
        {/* 模式切换 */}
        <button
          onClick={handleToggleMode}
          className={`flex items-center gap-1 px-2 py-0.5 rounded transition-colors ${
            mode === "plan"
              ? "bg-warning/15 text-warning"
              : "bg-success/15 text-success"
          }`}
          title={mode === "plan" ? "Plan 模式：仅规划不执行（点击切换）" : "Act 模式：规划并执行（点击切换）"}
          aria-pressed={mode === "act"}
        >
          <FiZap className="w-3 h-3" />
          <span className="uppercase font-semibold">{mode}</span>
        </button>

        {/* R15-F6: AgentMode 选择器 */}
        <div className="relative">
          <button
            onClick={() => { setShowModePicker(!showModePicker); setShowEffortPicker(false); }}
            className="flex items-center gap-1 px-2 py-0.5 rounded hover:bg-surface-hover transition-colors"
            title="Agent 模式（影响工具白名单）"
          >
            <FiCpu className="w-3 h-3" />
            <span>{MODE_LABELS[agentMode]}</span>
          </button>
          {showModePicker && (
            <div className="absolute bottom-full left-0 mb-1 bg-surface border border-border rounded shadow-lg z-50 min-w-[120px]">
              {AGENT_MODES.map((m) => (
                <button
                  key={m}
                  onClick={() => handleSetAgentMode(m)}
                  className={`block w-full text-left px-3 py-1 hover:bg-surface-hover transition-colors ${
                    m === agentMode ? "text-accent font-semibold" : ""
                  }`}
                >
                  {MODE_LABELS[m]}
                </button>
              ))}
              {/* R15-F3: 模式切换历史 */}
              {modeHistory.length > 0 && (
                <div className="border-t border-border mt-1 pt-1 px-3 py-1">
                  <div className="text-text-tertiary text-2xs mb-0.5">最近切换</div>
                  {modeHistory.map((h, i) => {
                    const fromLabel = MODE_LABELS[h.from as AgentMode] || h.from;
                    const toLabel = MODE_LABELS[h.to as AgentMode] || h.to;
                    const time = (() => {
                      try {
                        const d = new Date(h.at);
                        return d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
                      } catch {
                        return "";
                      }
                    })();
                    return (
                      <div key={`${h.at}-${i}`} className="text-2xs text-text-tertiary py-0.5">
                        <span>{time}</span> <span>{fromLabel}</span> → <span className="text-text-secondary">{toLabel}</span>
                        {h.reason && <span className="text-text-tertiary"> ({h.reason})</span>}
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </div>

        {/* R15-F6: EffortLevel 选择器 */}
        <div className="relative">
          <button
            onClick={() => { setShowEffortPicker(!showEffortPicker); setShowModePicker(false); }}
            className="flex items-center gap-1 px-2 py-0.5 rounded hover:bg-surface-hover transition-colors"
            title="扩展思考级别（下一条消息生效）"
          >
            <FiActivity className="w-3 h-3" />
            <span>思考:{EFFORT_LABELS[effortLevel]}</span>
          </button>
          {showEffortPicker && (
            <div className="absolute bottom-full left-0 mb-1 bg-surface border border-border rounded shadow-lg z-50 min-w-[80px]">
              {EFFORT_LEVELS.map((l) => (
                <button
                  key={l}
                  onClick={() => handleSetEffortLevel(l)}
                  className={`block w-full text-left px-3 py-1 hover:bg-surface-hover transition-colors ${
                    l === effortLevel ? "text-accent font-semibold" : ""
                  }`}
                >
                  {EFFORT_LABELS[l]}
                </button>
              ))}
            </div>
          )}
        </div>

        {/* 当前模型（已在聊天框底部显示，此处移除避免重复） */}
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
            <span>~¥{cost.toFixed(4)}</span>
          </span>
        )}

        {/* 工具调用次数 */}
        {toolCallCount !== undefined && toolCallCount > 0 && (
          <span className="flex items-center gap-1">
            <span className="text-text-tertiary">工具:</span>
            <span>{toolCallCount}</span>
          </span>
        )}

        {/* 上下文使用率 */}
        {contextUsage !== undefined && (
          <span
            className={`flex items-center gap-1 ${
              contextUsage > 0.8 ? "text-warning" : ""
            }`}
            title={(() => {
              // 悬停显示具体 Token 用量，以 k 为单位，格式 "已用/总容量"
              const used = Math.round(contextUsage * contextWindow);
              const fmtK = (n: number) => (n / 1000).toFixed(1) + "k";
              return `上下文: ${fmtK(used)} / ${fmtK(contextWindow)}`;
            })()}
          >
            <span className="text-text-tertiary">Ctx:</span>
          {(() => {
            // 保留一位小数，避免会话占比较小时（<0.5%）被 Math.round 误显示为 0%
            const pct = (contextUsage * 100).toFixed(1).replace(/\.0$/, "");
            return <span>{pct}%</span>;
          })()}
          </span>
        )}

        {/* 迭代进度 */}
        {currentIteration !== undefined && maxIterations !== undefined && (
          <span
            className="flex items-center gap-1"
            title={`迭代次数：${currentIteration}/${maxIterations}`}
          >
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
            aria-pressed={terminalOpen}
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
        <span
          className="flex items-center gap-1"
          data-tooltip={isConnected ? "已连接到模型 API" : (connectionError || "未连接")}
          data-tooltip-long={isConnected || !connectionError || connectionError.length <= 30 ? undefined : "true"}
        >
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
