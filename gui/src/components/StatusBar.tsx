import { useState, useCallback, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { FiZap, FiTerminal, FiSun, FiMoon, FiCpu } from "react-icons/fi";
import { LuBrainCircuit } from "react-icons/lu";
import { useTheme } from "../hooks/useTheme";
import { toast } from "./Toast";

type Mode = "plan" | "act";

// Compose（编排）已从界面下线：其分阶段工作流未接线，仅剩一段提示词，
// 留着会让用户误以为有阶段推进能力。后端枚举仍保留它，故 mode_get 回传
// compose 时按「未知模式」回退到 Build（见 refreshAgentMode）。
type AgentMode = "Build" | "Plan" | "Review" | "Debug";

/** 进度提示分级：normal 常态 / warning 深黄 / danger 红 */
type GaugeLevel = "normal" | "warning" | "danger";

/**
 * 状态的百分比文本：保留一位小数，去掉多余的 .0（避免会话占比较小时被
 * Math.round 误显示为 0%）。分级也走这一口径，否则会出现「显示 80% 却标红」
 * 的错位——例如 80.04% 显示成「80%」但按精确值已经越过了 80% 的红线。
 */
export function formatUsagePct(usage: number): string {
  return String(Number((usage * 100).toFixed(1)));
}

/**
 * 上下文占用分级：>60% 深黄，>80% 红。
 * 阈值是「超过」而非「达到」：恰好 60% 仍是常态，恰好 80% 停在深黄。
 */
export function contextLevel(usage: number): GaugeLevel {
  const pct = Number((usage * 100).toFixed(1));
  if (pct > 80) return "danger";
  if (pct > 60) return "warning";
  return "normal";
}

/**
 * 迭代进度分级：>80% 深黄，>90% 红。
 * 同样按显示口径取整：max 非正（未取到配置）时比例失真，一律按常态处理。
 */
export function iterationLevel(current: number, max: number): GaugeLevel {
  if (!(max > 0)) return "normal";
  const pct = Number(((current / max) * 100).toFixed(1));
  if (pct > 90) return "danger";
  if (pct > 80) return "warning";
  return "normal";
}

/**
 * 分级 → 项文本色。Ctx 与 Iter 共用同一套配色：中间档统一是「深黄」，
 * 危险档是红。差异只在触发阈值，颜色本身就是同一个语义（偏高 / 危险）。
 * normal 档不覆盖色，沿用父容器的 text-text-secondary。
 */
const GAUGE_STYLE: Record<GaugeLevel, string> = {
  normal: "",
  warning: "text-warning-strong font-medium",
  danger: "text-error font-medium",
};

/** 分级 → 左侧标签色，让整项（标签+数值）一起变色，避免只有数字变色显得零散 */
const GAUGE_LABEL: Record<GaugeLevel, string> = {
  normal: "text-text-tertiary",
  warning: "text-warning-strong",
  danger: "text-error",
};

const AGENT_MODES: AgentMode[] = ["Build", "Plan", "Review", "Debug"];
const MODE_LABELS: Record<AgentMode, string> = {
  Build: "构建",
  Plan: "计划",
  Review: "审查",
  Debug: "调试",
};

/// 每种模式的简短说明，与内核 agent_mode.rs 的 system_prompt_segment /
/// tool_whitelist 语义保持一致。下拉里直接给出，省得用户猜各模式能做什么。
const MODE_DESCRIPTIONS: Record<AgentMode, string> = {
  Build: "读写文件、执行命令、跑测试；默认全功能，直接实现改动。",
  Plan: "只读分析，不改文件也不执行有副作用的命令；产出计划后再切回构建。",
  Review: "只做代码审查不改代码；按严重度给出问题位置、说明与修复建议。",
  Debug: "复现→定位→假设→验证→修复；小步改动、每改一步就验证，并补复现测试。",
};

/// 各模式允许直接切换到的目标，和内核 `agent_mode.rs::allowed_transitions` 一致。
/// 后端会拒绝不在此表中的跳转，界面上直接禁用，避免「点了没反应」。
// 这里只列界面可见的模式；后端仍保留 Compose，但从 Build 可直达其余四种，
// 从 Plan/Review/Debug 也都可直达 Build，因此隐藏 Compose 不会造成困在子模式。
const ALLOWED_MODE_TRANSITIONS: Record<AgentMode, AgentMode[]> = {
  Build: ["Plan", "Review", "Debug"],
  Plan: ["Build", "Review"],
  Review: ["Build", "Debug"],
  Debug: ["Build", "Review"],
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
  /** 编辑器光标位置：有活动文本编辑器时显示在左侧。 */
  editorCursor?: { line: number; column: number } | null;
}

export default function StatusBar({
  isConnected = false,
  connectionError = null,
  tokenCount = 0,
  modelName,
  cost,
  contextUsage,
  contextWindow = 200000,
  currentIteration,
  maxIterations,
  toolCallCount,
  terminalOpen = false,
  onToggleTerminal,
  planMode = false,
  editorCursor,
}: StatusBarProps) {
  const [mode, setMode] = useState<Mode>(planMode ? "plan" : "act");
  const { theme, toggleTheme } = useTheme();
  // R15-F6: AgentMode 状态
  const [agentMode, setAgentMode] = useState<AgentMode>("Build");
  const [showModePicker, setShowModePicker] = useState(false);
  // 模式切换历史（基于 mode_history 命令）
  const [modeHistory, setModeHistory] = useState<Array<{
    from: string;
    to: string;
    at: string;
    reason: string | null;
  }>>([]);
  const isMountedRef = useRef(true);
  const modeHistorySeqRef = useRef(0);
  const modePickerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    isMountedRef.current = true;
    return () => { isMountedRef.current = false; };
  }, []);

  // 同步外部 planMode prop 变化（如 Settings 中切换配置）
  useEffect(() => {
    setMode(planMode ? "plan" : "act");
  }, [planMode]);

  // R15-F6: 初始化时加载当前 AgentMode
  const refreshAgentMode = useCallback(() => {
    // 后端 mode_get 回的是 snake_case（"plan"），这里的键表是 PascalCase（"Plan"）。
    // 不规范化就查不到 MODE_LABELS，芯片直接空掉——状态栏从此看不出当前模式。
    invoke<string>("mode_get").then((m) => {
      if (!isMountedRef.current) return;
      const raw = m.replace(/["']/g, "");
      const label = (raw.charAt(0).toUpperCase() + raw.slice(1).toLowerCase()) as AgentMode;
      if (MODE_LABELS[label]) {
        setAgentMode(label);
      } else {
        // 后端仍在 compose（或未知值）而界面已下线该模式：回退到构建并同步后端，
        // 避免芯片停在旧模式、却没有任何可点选项能把它切回来。
        setAgentMode("Build");
        invoke("mode_set", { target: "build" }).catch(() => {});
      }
    }).catch(() => {});
  }, []);

  useEffect(() => {
    refreshAgentMode();
  }, [refreshAgentMode]);

  // 斜杠命令改到界面状态时同步回读/执行：级别回读，主题交给 ThemeContext
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let active = true;
    (async () => {
      try {
        unlisten = await listen<{ action: string }>("slash-ui", (e) => {
          if (!active || !isMountedRef.current) return;
          const action = e.payload?.action;
          if (action === "mode-changed") {
            // /plan 在后端改的是 mode_state（工具放行与否的唯一真相），
            // 这里只回读标签，否则模式芯片会一直显示切换前的模式。
            refreshAgentMode();
          } else if (action === "toggle-theme") {
            // 主题的真相在前端（渲染与 localStorage 都归 ThemeContext），后端只把
            // 动作送过来，走的是状态栏主题按钮同一个开关——自己算下一个主题会切劈。
            toggleTheme();
          }
        });
        // 卸载发生在 await 期间时，cleanup 里的 unlisten 仍为 null；监听一旦
        // 完成就必须在此立即注销，否则回调虽被 active 挡住，Tauri 侧监听器
        // 却永久残留（每次挂载/卸载累积一个）。
        if (!active) unlisten();
      } catch {
        // 监听失败静默（非关键路径）
      }
    })();
    return () => {
      active = false;
      unlisten?.();
    };
  }, [refreshAgentMode, toggleTheme]);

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

  // 点击外部关闭下拉框。必须排除下拉框自身：真实浏览器里打开它的那次点击
  // 也会冒泡到 document，若直接无条件关闭，下拉刚展开就被同一次点击收掉
  // （jsdom 的 effect 时序不同，单测看不出这个回归）。
  useEffect(() => {
    if (!showModePicker) return;
    const handleClickOutside = (e: MouseEvent) => {
      if (modePickerRef.current?.contains(e.target as Node)) return;
      setShowModePicker(false);
    };
    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, [showModePicker]);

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
    if (m !== agentMode && !ALLOWED_MODE_TRANSITIONS[agentMode].includes(m)) {
      toast("warning", `当前模式不能直接切换到${MODE_LABELS[m]}，请先切回构建模式。`);
      return;
    }
    const prev = agentMode;
    setAgentMode(m);
    setShowModePicker(false);
    invoke("mode_set", { target: m.toLowerCase() }).catch((e) => {
      console.error("切换 AgentMode 失败:", e);
      setAgentMode(prev);
      toast("error", `切换 AgentMode 失败：${String(e)}`);
    });
  }, [agentMode]);

  return (
    <div className="flex h-7 items-center justify-between px-3.5 bg-surface-secondary/95 border-t border-divider text-[11px] text-text-secondary select-none">
      {/* 左侧信息 */}
      <div className="flex items-center gap-4">
        {editorCursor && (
          <span className="flex items-center gap-1" data-testid="editor-cursor-status">
            <span className="text-text-tertiary">Ln</span>
            <span>{editorCursor.line}</span>
            <span className="text-text-tertiary">Col</span>
            <span>{editorCursor.column}</span>
          </span>
        )}
        {/* 模式切换 */}
        <button
          onClick={handleToggleMode}
          className={`flex items-center gap-1 px-2 py-0.5 rounded-md transition-colors ${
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
        <div className="relative" ref={modePickerRef}>
          <button
            onClick={() => { setShowModePicker(!showModePicker); }}
            className="flex items-center gap-1 px-2 py-0.5 rounded hover:bg-surface-hover transition-colors"
            title={`Agent 模式：${MODE_DESCRIPTIONS[agentMode]}`}
          >
            <FiCpu className="w-3 h-3" />
            <span>{MODE_LABELS[agentMode]}</span>
          </button>
          {showModePicker && (
            <div className="absolute bottom-full left-0 mb-1.5 bg-surface/95 backdrop-blur border border-border rounded-lg shadow-floating z-50 w-[290px] py-1">
              {AGENT_MODES.map((m) => {
                const reachable =
                  m === agentMode || ALLOWED_MODE_TRANSITIONS[agentMode].includes(m);
                return (
                  <button
                    key={m}
                    onClick={() => handleSetAgentMode(m)}
                    disabled={!reachable}
                    title={reachable ? undefined : "请先切回构建模式再切换"}
                    className={`block w-full text-left px-3 py-1.5 transition-colors ${
                      m === agentMode ? "bg-accent/10" : ""
                    } ${reachable ? "hover:bg-surface-hover" : "opacity-40 cursor-not-allowed"}`}
                  >
                    <span className={`block text-xs ${m === agentMode ? "text-accent font-semibold" : ""}`}>
                      {MODE_LABELS[m]}
                    </span>
                    <span className="block text-2xs text-text-tertiary leading-snug mt-0.5">
                      {MODE_DESCRIPTIONS[m]}
                    </span>
                  </button>
                );
              })}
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

        {/* 终端切换（放在 Agent 模式右侧，与模式切换相邻） */}
        {onToggleTerminal && (
          <button
            onClick={onToggleTerminal}
            className={`flex items-center gap-1 px-2 py-0.5 rounded-md transition-colors ${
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

        {/* 当前模型（已在聊天框底部显示，此处移除避免重复） */}
      </div>

      {/* 右侧信息 */}
      <div className="flex items-center gap-4">
        {/* Token 使用量：悬停提示「本轮会话Token消耗」。
            状态栏在窗口最底缘，默认向下弹出的 tooltip 会落到窗口外（此前
            这里虽有 data-tooltip 却看不见），因此必须朝上弹。 */}
        <span
          className="flex items-center gap-1"
          data-tooltip="本轮会话Token消耗"
          data-tooltip-pos="top"
        >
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

        {/* 上下文使用率：>60% 深黄、>80% 红 */}
        {contextUsage !== undefined && (() => {
          const level = contextLevel(contextUsage);
          return (
            <span
              className={`flex items-center gap-1 ${GAUGE_STYLE[level]}`}
              data-gauge="ctx"
              data-gauge-level={level}
              title={(() => {
                // 悬停显示具体 Token 用量，以 k 为单位，格式 "已用/总容量"
                const used = Math.round(contextUsage * contextWindow);
                const fmtK = (n: number) => (n / 1000).toFixed(1) + "k";
                const warn =
                  level === "danger"
                    ? "，已接近上限，建议压缩上下文"
                    : level === "warning"
                    ? "，上下文偏高"
                    : "";
                return `上下文: ${fmtK(used)} / ${fmtK(contextWindow)}${warn}`;
              })()}
            >
              <span className={GAUGE_LABEL[level]}>Ctx:</span>
              <span>{formatUsagePct(contextUsage)}%</span>
            </span>
          );
        })()}

        {/* 迭代进度：>80% 深黄、>90% 红 */}
        {currentIteration !== undefined && maxIterations !== undefined && (() => {
          const level = iterationLevel(currentIteration, maxIterations);
          return (
            <span
              className={`flex items-center gap-1 ${GAUGE_STYLE[level]}`}
              data-gauge="iter"
              data-gauge-level={level}
              title={`迭代次数：${currentIteration}/${maxIterations}${
                level === "danger"
                  ? "（接近上限，下一轮可能被强制收尾）"
                  : level === "warning"
                  ? "（迭代次数偏高）"
                  : ""
              }`}
            >
              <span className={GAUGE_LABEL[level]}>Iter:</span>
              <span>
                {currentIteration}/{maxIterations}
              </span>
            </span>
          );
        })()}

        {/* 主题切换按钮 */}
        <button
          onClick={toggleTheme}
          className="flex items-center gap-1 px-2 py-0.5 rounded-md hover:bg-surface-hover transition-colors"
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

        {/* 连接状态：悬停显示连接到的模型；未连接时提示「当前未连接大模型」。
            状态栏贴窗口底缘且本项在最右，tooltip 必须朝上 + 右对齐，否则被裁切。 */}
        <span
          className="flex items-center gap-1"
          data-tooltip={
            isConnected
              ? `已连接到 ${modelName || "大模型"}`
              : connectionError
                ? `当前未连接大模型：${connectionError}`
                : "当前未连接大模型"
          }
          data-tooltip-pos="top"
          data-tooltip-align="right"
        >
          {isConnected ? (
            <>
              <LuBrainCircuit className="w-3 h-3 text-success" />
              <span className="text-success">已连接</span>
            </>
          ) : (
            <>
              <LuBrainCircuit className="w-3 h-3 text-error opacity-60" />
              <span className="text-error">未连接</span>
            </>
          )}
        </span>
      </div>
    </div>
  );
}
