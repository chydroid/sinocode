import { useState, useCallback, useRef, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, UnlistenFn } from "@tauri-apps/api/event";
import type {
  AgentStreamEvent as BaseAgentStreamEvent,
  AppConfig,
  GoalSnapshot,
} from "../types";
import { toast, setToastTaskProgress } from "../components/Toast";
import {
  notifyTaskComplete,
  notifyQuestion,
} from "../services/notification";
import { applyAccentColor } from "../services/accentColor";
import { shouldResumeRunning } from "../utils/agentRunningState";
import { snapshotFromGoalEvent } from "../utils/goalSnapshot";

// Agent event types matching backend AgentStreamEvent
export interface AgentEvent {
  event_type: string;
  session_id: string;
  data: Record<string, any> | null;
}

export interface AgentStreamEvent extends BaseAgentStreamEvent {
  type:
    | "user"
    | "token"
    | "thinking"
    | "inference_start"
    | "tool_call_started"
    | "tool_call_finished"
    | "compaction"
    | "iteration_progress"
    | "state_changed"
    | "inference_complete"
    | "approval_required"
    | "permission_required"
    | "plan_generated"
    | "plan_approved"
    | "plan_rejected"
    | "review_started"
    | "review_completed"
    | "review_summary"
    | "simplify_started"
    | "simplify_completed"
    | "command_output"
    | "system"
    | "session_stats"
    | "stream_keepalive"
    | "task_steps"
    | "goal_updated"
    // v1.0.433：并行子代理运行期进度（progress 报完成、step 报当前动作）
    | "subagent_progress"
    | "subagent_step"
    // 流式工具参数增量：在 tool_call_started 之前先渲染「调用中」预览卡片
    | "tool_call_delta"
    | "error"
    | "warning"
    | "done";
  /** 压缩事件的 LLM 摘要正文（若后端提供），供 ChatPanel 独立展示压缩进度 */
  summary?: string;
  /** 压缩事件是否手动触发（`/compact`）；缺省/false 为自动压缩 */
  manual?: boolean;
  /** 压缩时被移除的原始消息快照（懒加载"查看被压缩的原始消息"用） */
  source?: Array<{ role: string; content: string }>;
  /** 用户消息附带的多模态图像（media_type + base64 data），用于聊天 UI 缩略图展示 */
  images?: Array<{ media_type: string; data: string }>;
}

export type AgentApi = ReturnType<typeof useAgent>;

export function useAgent() {
  const [isRunning, setIsRunning] = useState(false);
  const isRunningRef = useRef(false);
  const [events, setEvents] = useState<AgentStreamEvent[]>([]);
  // R8.3b: 跟踪被截断丢弃的事件总数，供 ChatPanel 正确计算 slice 起点
  const [droppedEventCount, setDroppedEventCount] = useState(0);
  const [tokenCount, setTokenCount] = useState(0);
  // 输入/输出 token 独立跟踪：用于 session_stats 事件缺失时兜底构造统计行
  const [inputTokenCount, setInputTokenCount] = useState(0);
  const [outputTokenCount, setOutputTokenCount] = useState(0);
  // 本会话累计缓存命中读取的 token（inference_complete.cache_read_tokens 逐轮累加），
  // 供 ChatPanel/Dashboard 展示会话级缓存命中率
  const [cacheReadTokenCount, setCacheReadTokenCount] = useState(0);
  const [cost, setCost] = useState(0);
  const [contextUsage, setContextUsage] = useState(0);
  const [contextCapacity, setContextCapacity] = useState<number | null>(null);
  const [currentIteration, setCurrentIteration] = useState(0);
  const [maxIterations, setMaxIterations] = useState(200);
  const isMountedRef = useRef(true);
  // 从后端配置读取最大迭代次数（用户设置的值）
  const loadMaxIterFromConfig = useCallback(async () => {
    try {
      const cfg = await invoke<AppConfig>("get_config");
      // 高亮色属于全局外观：启动时按后端配置应用一次（空串 = 主题默认青色）。
      applyAccentColor(cfg.accent_color);
      if (isMountedRef.current && typeof cfg.max_iterations === "number" && cfg.max_iterations > 0) {
        setMaxIterations(cfg.max_iterations);
      }
    } catch {}
  }, []);
  // 任务步骤计划（任务进度栏的勾选式清单），随 TaskSteps 事件更新
  const [taskSteps, setTaskSteps] = useState<{ steps: string[]; current: number }>({
    steps: [],
    current: 0,
  });
  // 当前目标条件（GoalUpdated 事件），显示在 TODO 清单最下一行（分隔线分开）
  const [goal, setGoal] = useState<GoalSnapshot | null>(null);
  const [modelName, setModelName] = useState<string>("");
  const [toolCallCount, setToolCallCount] = useState(0);

  // 把任务进度同步到右上角提示区域（模块级 store，App 中的 ToastContainer 订阅）。
  // 放在这里而不是 Layout：ChatPanel 也会调用 setTaskSteps（会话恢复/回放），
  // 只要状态变化就应反映到提示区，无需各调用点手动通知。
  useEffect(() => {
    setToastTaskProgress({
      steps: taskSteps.steps,
      current: taskSteps.current,
      running: isRunning,
      goal,
    });
  }, [taskSteps, isRunning, goal]);

  // 本轮任务被中断的原因（如"用户手工中断"）；正常完成或新一轮开始时为 null
  const [interruptReason, setInterruptReason] = useState<string | null>(null);
  // 自动审查阶段状态：最终结论输出后，后端依次执行多维度（安全性/性能/可维护性）
  // LLM 审查，该阶段不流出任何 token/thinking，持续可达 1~3 分钟。此前界面只剩
  // 裸"思考中..."，用户误以为任务卡死（实际结论已输出、任务在收尾）。记录当前
  // 审查维度与序号，供 ChatPanel 显示明确的"自动审查中"提示。
  const [activeReview, setActiveReview] = useState<{ dimension: string; index: number } | null>(null);
  const reviewIndexRef = useRef(0);
  const unlistenRef = useRef<UnlistenFn | null>(null);
  const pendingRef = useRef<AgentStreamEvent[]>([]);
  const rafRef = useRef<number | null>(null);
  // 本轮是否被用户手工中断（stopInference 同步置位）。
  // 后端取消完成后仍会发 done 事件，若不区分会误弹"任务完成"通知。
  const manualStopRef = useRef(false);
  // events 数组保留上限：防止长会话事件无限增长导致内存膨胀（冻结诱因之一）。
  // 截断时丢弃数组头部最旧事件，仅保留最近 MAX_EVENTS 条。
  const MAX_EVENTS = 2000;
  // R-v1.0.308: 镜像「本运行周期（clearEvents 以来）已 push 的事件总数」。
  // React 18 的 setState updater 在 render 阶段异步执行——若在 updater 内部给外部
  // 局部变量赋值再同步读取，得到的恒是初始值（0），导致 droppedEventCount 永不更新、
  // events 数组被截断后 ChatPanel 的绝对位置计算彻底错位，长任务（单轮 >2000 事件）
  // 后续所有事件（含最终总结的 inference_complete/done）被永久跳过，实时总结残缺不渲染、
  // 重启重放才正常。用 ref 在 updater 外部同步计数，彻底消除该竞态。
  const eventsTotalRef = useRef(0);

  // rAF 批量 flush：token/thinking 延迟到下一帧，gating 事件立即 flush 保证顺序
  const flush = useCallback(() => {
    rafRef.current = null;
    if (pendingRef.current.length === 0) return;
    let batch = pendingRef.current;
    pendingRef.current = [];
    // 合并同一批内连续的 thinking 事件：thinking 洪泛时一帧内可能累积数十条，
    // 逐条 setEvents 会触发多次 React 渲染。合并为一条（内容拼接）既保留完整
    // 思考文本，又把事件条数降到每帧 1 条，显著降低渲染压力（冻结优化）。
    const merged: AgentStreamEvent[] = [];
    for (const ev of batch) {
      const last = merged[merged.length - 1];
      if (ev.type === "thinking" && last && last.type === "thinking") {
        last.content = (last.content || "") + (ev.content || "");
      } else {
        merged.push(ev);
      }
    }
    batch = merged;
    // 限制 events 数组大小，防止长会话内存泄漏
    // 保留最近 2000 条事件，旧事件已由 ChatPanel 的 processedEventCountRef 处理
    // R-v1.0.308 根因修复：截断计数必须在 updater 外部完成。React 18 的 setState
    // updater 异步执行（render 阶段才运行），在 updater 内部写入 dropped 再于外部
    // 同步读取恒为 0，导致 droppedEventCount 永不增长 → 数组截断后 ChatPanel 的
    // 绝对位置计算（events.length + droppedEventCount）错位，长任务后半段事件
    // （含总结 InferenceComplete 与 Done）被永久跳过，实时总结残缺/未格式化，
    // 重启重放才正常。现用 eventsTotalRef 镜像精确跟踪已推送总数。
    eventsTotalRef.current += batch.length;
    const dropped = Math.max(0, eventsTotalRef.current - MAX_EVENTS);
    // droppedEventCount 的语义是「当前 events 数组相对事件总流头部丢弃的条数」，
    // 它与数组长度满足不变式：eventsTotalRef === events.length + droppedEventCount。
    // 因此必须用绝对值赋值。此前写成 setDroppedEventCount(d => d + dropped)，
    // 把每次 flush 的累计截断量重复累加：事件总数超过 2000 后，存储值按
    // 1+2+3+… 三角数爆炸（6600 事件时正确值 4600 被累加到 176 万）。ChatPanel
    // 的切片起点 processed - dropped 因此迅速变成 0，导致最近 2000 条事件被
    // 逐帧全量重复 append，displayItems 膨胀到数万项（满屏重复气泡/工具卡，
    // 表现为聊天区数不清的小圆点）。绝对值赋值恒等于下方 slice(-MAX_EVENTS)
    // 的实际截断量，不变式始终成立。
    setDroppedEventCount(dropped);
    setEvents(prev => {
      const next = prev.concat(batch);
      if (next.length > MAX_EVENTS) {
        return next.slice(-MAX_EVENTS);
      }
      return next;
    });
  }, []);

  // R10-FREEZE: 所有事件统一走 rAF 批处理，移除 immediate 参数。
  //
  // 此前 immediate=true 的事件（tool_call_started/finished、state_changed 等）
  // 在 Tauri IPC 监听回调中同步调用 flush() → setEvents() → React 重渲染 →
  // ChatPanel useEffect 同步调用 setSessions() → 再次重渲染，形成同步级联链。
  // 事件洪泛时主线程被该级联完全阻塞，stopInference 的 invoke 无法派发。
  //
  // 统一走 rAF 后，flush() 最多每帧（16ms）调用一次，级联链被限制在帧率内，
  // 主线程在各帧之间有足够时间处理 paint 和 IPC 消息。
  const push = useCallback((ev: AgentStreamEvent) => {
    const contentTypes: AgentStreamEvent["type"][] = [
      "user", "token", "thinking", "system", "command_output",
      "compaction", "iteration_progress",
      "inference_complete", "error", "warning",
    ];
    // 无 content 字段的事件（state_changed / subagent_progress / subagent_step）
    // 不列入 contentTypes：它们走各自分支 push，列进来会被下面的空 content 守卫
    // 全部丢弃（state_changed 分支即死代码、子代理进度卡片永不更新）。
    if (contentTypes.includes(ev.type) && !(ev.content || "").trim()) {
      // v1.0.478：`inference_complete` 即使 content 为空也必须放行。
      // 消费端（chatTransformers 的 inference_complete 分支）会调用 flushAssistant()，
      // 而 flushAssistant 在「content 为空但 reasoning 非空」时仍会产出仅含思考的
      // 助手条目——这是工具调用轮次（模型只思考+调工具、不写正文）的常态。
      // 此前在这里整体丢弃该事件，导致这一轮的思考延迟到下一个 flush 触发点才落盘
      // （顺序错位、与后续轮次混并），即用户反馈的"很多工具调用之间缺少思考内容"。
      if (ev.type !== "inference_complete") {
        return;
      }
    }
    pendingRef.current.push(ev);
    if (rafRef.current === null) {
      rafRef.current = requestAnimationFrame(flush);
    }
  }, [flush]);

  // 记录上次发送时间，用于超时重置检测
  const lastSendTimeRef = useRef<number>(0);
  // isRunning 超时阈值：run_command 单次上限 8 小时，必须大于它，
  // 否则长构建跑到 1 小时就被前端判定「运行超时，任务已自动停止」，
  // 而后端其实还在正常执行。取 8h05m（后端 8h + 收尾余量）。
  const RUNNING_TIMEOUT_MS = 29_100_000; // 29100 秒
  // 首事件超时：invoke 成功后如果 30 秒内未收到任何事件，说明后端可能异常
  // R1.3i: 从 15 秒延长到 30 秒，慢模型/冷启动场景首 token 可能 >15s
  const NO_EVENT_TIMEOUT_MS = 30_000; // 30 秒
  const firstEventReceivedRef = useRef<boolean>(false);
  const noEventTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Subscribe to agent events
  useEffect(() => {
    let mounted = true;

    const setupListener = async () => {
      const unlisten = await listen<AgentEvent>("agent-event", (event) => {
        if (!mounted) return;

        // 首次收到事件：标记并清除"无事件超时"计时器
        if (!firstEventReceivedRef.current) {
          firstEventReceivedRef.current = true;
          if (noEventTimerRef.current) {
            clearTimeout(noEventTimerRef.current);
            noEventTimerRef.current = null;
          }
        }

        const agentEvent = event.payload;
        const streamEvent: AgentStreamEvent = {
          type: agentEvent.event_type as AgentStreamEvent["type"],
          session_id: agentEvent.session_id,
          content: agentEvent.data?.content || agentEvent.data?.text || agentEvent.data?.message,
          images: agentEvent.data?.images,
          tool_name: agentEvent.data?.tool_name,
          tool_args: agentEvent.data?.arguments || agentEvent.data?.tool_args,
          call_id: agentEvent.data?.call_id,
          success: agentEvent.data?.success,
          duration_ms: agentEvent.data?.duration_ms,
          error_message: agentEvent.data?.error_message,
          // v1.0.307: 透传后端 ToolCallFinished 的 recoverable 分类（可恢复错误中性展示）
          recoverable: agentEvent.data?.recoverable,
          stream_type: agentEvent.data?.stream_type,
          line: agentEvent.data?.line,
          messages_before: agentEvent.data?.messages_before,
          messages_after: agentEvent.data?.messages_after,
          manual: agentEvent.data?.manual,
          current: agentEvent.data?.current,
          max: agentEvent.data?.max,
          steps: agentEvent.data?.steps,
          input_tokens: agentEvent.data?.prompt_tokens ?? agentEvent.data?.input_tokens,
          output_tokens: agentEvent.data?.completion_tokens ?? agentEvent.data?.output_tokens,
          // 实时透传本轮缓存命中 token：后端 inference_complete 已带 cache_read_tokens，
          // 逐字段映射漏掉会使本会话缓存命中统计恒为 0。
          cache_read_tokens: agentEvent.data?.cache_read_tokens,
          // 2026-12-13 审计：session_stats 分支读的是 `cache_read_input_tokens`（后端
          // SessionStats 的权威累计字段），映射表漏透传会让该分支恒为 dead code，
          // 会话级缓存命中率永远停在前端估算值。
          cache_read_input_tokens: agentEvent.data?.cache_read_input_tokens,
          cost_usd: agentEvent.data?.cost_usd,
          context_usage_ratio: agentEvent.data?.context_usage_ratio,
          context_capacity: agentEvent.data?.context_capacity,
          model_name: agentEvent.data?.model_name,
          // R-v1.0.308: 透传 user/inference_complete 的真实创建时间（字段全集已统一，
          // 实时与重放路径一致），供会话重建显示项时还原真实时间戳
          created_at: agentEvent.data?.created_at,
          diff_preview: agentEvent.data?.diff_preview,
          // 自动审查小结只发 markdown（不发 content）：映射表漏透传会让实时卡片恒为空
          markdown: agentEvent.data?.markdown,
          tools: agentEvent.data?.tools,
          summary: agentEvent.data?.summary || agentEvent.data?.compacted_summary,
          source: agentEvent.data?.source,
          total_input_tokens: agentEvent.data?.total_input_tokens,
          total_output_tokens: agentEvent.data?.total_output_tokens,
          total_cost_usd: agentEvent.data?.total_cost_usd,
          tool_call_count: agentEvent.data?.tool_call_count,
          iteration_count: agentEvent.data?.iteration_count,
          // R-v1.0.308: 透传任务耗时毫秒（与 content 展示文案并存，字段全集实时/重放一致）
          elapsed_duration_ms: agentEvent.data?.elapsed_duration_ms,
          // 自动审查事件：维度名/评分/问题数（最终结论输出后的质量审查阶段）
          dimension: agentEvent.data?.dimension,
          score: agentEvent.data?.score,
          issue_count: agentEvent.data?.issue_count,
          // v1.0.433：并行子代理运行期进度（progress 报完成、step 报当前动作）
          subagent_name: agentEvent.data?.name,
          subagent_completed: agentEvent.data?.completed,
          subagent_total: agentEvent.data?.total,
          subagent_success: agentEvent.data?.success,
          subagent_detail: agentEvent.data?.detail,
          subagent_action: agentEvent.data?.action,
          // ToolCallDelta：index/id/name 供前端把片段归属到对应「调用中」卡片
          index: agentEvent.data?.index,
          id: agentEvent.data?.id,
          name: agentEvent.data?.name,
          arguments: agentEvent.data?.arguments,
        };

        switch (agentEvent.event_type) {
          case "user":
            push(streamEvent);
            break;
          case "inference_start":
            // 推理开始事件：仅用于状态指示，不产生显示项，无需 push。
            //
            // 但必须顺手把运行态**重新同步**为 true：后端存在「先发 error、
            // 随后继续下一轮推理」的可恢复路径（后台看护 kill 后台命令、单次
            // 推理超时、工具调用全无效、工具阶段兜底超时等）。`case "error"`
            // 会 `setIsRunning(false)`，而停止按钮只在 `isRunning` 时渲染
            // （ChatPanel 的「终止LLM执行」按钮），于是用户看到「后端还在跑、
            // 按钮却没了」，停不下来只能强杀进程。
            // 2026-12-08 21:2x 会话实证：看护 kill 后台 publish.ps1 后 UI 认为
            // 已停止，实际 loop 又跑了 20+ 轮工具调用。
            //
            // `manualStopRef` 门禁：用户点过停止后不得被迟到事件复活，
            // 否则 spinner 与按钮会永久挂在「运行中」。
            if (shouldResumeRunning(isRunningRef.current, manualStopRef.current)) {
              isRunningRef.current = true;
              lastSendTimeRef.current = Date.now();
              setIsRunning(true);
            }
            break;
          case "token":
            push(streamEvent);
            break;
          case "thinking":
            push(streamEvent);
            break;
          case "tool_call_started":
            push(streamEvent);
            break;
          // v1.0.433：子代理进度/步骤只更新卡片内部状态，不新增显示项
          case "subagent_progress":
          case "subagent_step":
            push(streamEvent);
            break;
          case "tool_call_finished":
            push(streamEvent);
            break;
          case "compaction":
            push(streamEvent);
            break;
          case "state_changed":
            push(streamEvent);
            break;
          case "inference_complete":
            push(streamEvent);
            if (typeof streamEvent.input_tokens === "number") {
              setTokenCount(prev => prev + streamEvent.input_tokens!);
              setInputTokenCount(prev => prev + streamEvent.input_tokens!);
            }
            if (typeof streamEvent.output_tokens === "number") {
              setTokenCount(prev => prev + streamEvent.output_tokens!);
              setOutputTokenCount(prev => prev + streamEvent.output_tokens!);
            }
            if (typeof streamEvent.cache_read_tokens === "number") {
              setCacheReadTokenCount(prev => prev + streamEvent.cache_read_tokens!);
            }
            if (typeof streamEvent.cost_usd === "number") {
              setCost(prev => prev + streamEvent.cost_usd!);
            }
            if (typeof streamEvent.context_usage_ratio === "number") {
              setContextUsage(streamEvent.context_usage_ratio!);
            }
            if (typeof streamEvent.context_capacity === "number") {
              setContextCapacity(streamEvent.context_capacity!);
            }
            if (streamEvent.model_name) {
              setModelName(streamEvent.model_name);
            }
            break;
          case "iteration_progress":
            push(streamEvent);
            if (typeof streamEvent.current === "number") {
              setCurrentIteration(streamEvent.current!);
            }
            if (typeof streamEvent.max === "number") {
              setMaxIterations(streamEvent.max!);
            }
            break;
          case "task_steps":
            if (Array.isArray(streamEvent.steps)) {
              setTaskSteps({
                steps: streamEvent.steps,
                current: streamEvent.current ?? 0,
              });
            }
            break;
          case "goal_updated":
            setGoal(snapshotFromGoalEvent(streamEvent));
            break;
          case "command_output":
            // 命令输出不产生显示项（appendEvents 仅冲刷流式缓冲），无需即时 flush。
            // 走 rAF 批处理可避免命令输出洪泛时逐条触发 React 渲染（冻结根因）。
            push(streamEvent);
            break;
          case "tool_call_delta":
            // 流式工具参数片段：与 token 同频（后端已在 100ms 窗口内合并），
            // 统一走 rAF 批处理，不在这里 setState。
            push(streamEvent);
            break;
          case "approval_required":
          case "permission_required":
            push(streamEvent);
            // 系统通知：需要用户回答/审批
            {
              const eventType = agentEvent.event_type;
              const tools = streamEvent.tools;
              let details = "";
              if (tools && tools.length > 0) {
                const toolNames = tools.map((t: any) => t.tool_name || "未知工具");
                details = `等待审批: ${toolNames.join(", ")}`;
              } else {
                details = eventType === "approval_required"
                  ? "需要您审批工具调用"
                  : "需要您授权权限";
              }
              // 异步发送通知，不阻塞事件流
              notifyQuestion(details).catch(() => {});
            }
            break;
          case "plan_generated":
          case "plan_approved":
          case "plan_rejected":
          case "review_started":
            // 立即更新审查状态（不经 rAF 延迟）：审查 LLM 调用期间无任何后续事件，
            // UI 需要马上从"思考中"切换为"自动审查中：{dimension}"。
            reviewIndexRef.current += 1;
            setActiveReview({
              dimension: streamEvent.dimension || "",
              index: reviewIndexRef.current,
            });
            push(streamEvent);
            break;
          case "review_completed":
            // 维度串行执行：completed 到达即当前维度审查结束
            setActiveReview(null);
            push(streamEvent);
            break;
          case "review_summary":
            // v1.0.410：全部维度完成后的 Markdown 小结（回写对话流）
            setActiveReview(null);
            push(streamEvent);
            break;
          case "simplify_started":
          case "simplify_completed":
            push(streamEvent);
            break;
          case "session_stats":
            // 用后端累计值覆盖前端估算（后端数据更准确）
            if (typeof streamEvent.total_input_tokens === "number") {
              setTokenCount(streamEvent.total_input_tokens + (streamEvent.total_output_tokens ?? 0));
              setInputTokenCount(streamEvent.total_input_tokens);
            }
            if (typeof streamEvent.total_output_tokens === "number") {
              setOutputTokenCount(streamEvent.total_output_tokens);
            }
            if (typeof streamEvent.total_cost_usd === "number") {
              setCost(streamEvent.total_cost_usd);
            }
            if (typeof streamEvent.cache_read_input_tokens === "number") {
              setCacheReadTokenCount(streamEvent.cache_read_input_tokens);
            }
            if (typeof streamEvent.tool_call_count === "number") {
              setToolCallCount(streamEvent.tool_call_count);
            }
            if (typeof streamEvent.iteration_count === "number") {
              setCurrentIteration(streamEvent.iteration_count);
            }
            push(streamEvent);
            break;
          case "stream_keepalive":
            // StreamKeepalive：应用层心跳，无需显示，仅保持连接活跃
            // 静默忽略，不 push 到事件列表
            break;
          case "error":
            isRunningRef.current = false;
            reviewIndexRef.current = 0;
            setActiveReview(null);
            // v1.0.533：error 终止也必须落中断原因——收官 finalize 的 interrupted
            // 口径是 interruptReason != null，漏设会把异常终止的轮次当正常完成，
            // 给出「✅ 任务完成」卡片（用户实测：任务中途断流仍显示任务完成）。
            // 原因截断到 200 字，避免超长错误刷爆 ⚠ 横幅。
            {
              const reason = String(streamEvent.content || "").trim() || "执行异常中断";
              const short = reason.length > 200 ? `${reason.slice(0, 200)}…` : reason;
              setInterruptReason(short);
              // 持久化中断原因，重开应用后仍能恢复提示（与超时路径同口径）
              invoke("set_session_interrupt", { reason: short }).catch(() => {});
            }
            // 同步冲刷 pending 事件（含 error）：确保终止事件在 isRunning=false 触发
            // 的前端清理（ChatPanel 会清空 streamingAssistant）之前被 appendEvents 处理，
            // 否则流式累积的正文会被丢弃——任务结束实时看不到总结，重开软件才可见。
            push(streamEvent);
            flush();
            setIsRunning(false);
            break;
          case "warning":
            push(streamEvent);
            break;
          // 斜杠命令回执（/model、/permissions、/doctor 等）走 system 事件。
          // 此前缺分支，事件落进 default 只 console.warn，前端表现为「输入命令毫无反应」。
          case "system":
            push(streamEvent);
            break;
          case "done":
            isRunningRef.current = false;
            reviewIndexRef.current = 0;
            setActiveReview(null);
            // 同上：done 事件必须与最后一批 token/InferenceComplete 一起在
            // streamingAssistant 被清理前冲刷，保证总结完整写入 displayItems。
            push(streamEvent);
            flush();
            setIsRunning(false);
            // 系统通知：任务完成（用户手工中断时不弹——中断不是完成）
            // 收集统计信息用于通知详情
            if (!manualStopRef.current) {
              notifyTaskComplete().catch(() => {});
            }
            break;
          default:
            console.warn("未知 agent 事件类型:", agentEvent.event_type);
            break;
        }
      });

      if (mounted) {
        unlistenRef.current = unlisten;
      } else {
        unlisten();
      }
    };

    setupListener().catch((err) => {
      console.error("Failed to setup agent event listener:", err);
    });

    return () => {
      mounted = false;
      if (rafRef.current !== null) {
        cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
      if (noEventTimerRef.current) {
        clearTimeout(noEventTimerRef.current);
        noEventTimerRef.current = null;
      }
      pendingRef.current = [];
      unlistenRef.current?.();
      unlistenRef.current = null;
    };
  }, [flush, push]);

  // 初始化：从配置加载用户设置的最大迭代次数
  useEffect(() => {
    isMountedRef.current = true;
    loadMaxIterFromConfig();
    return () => { isMountedRef.current = false; };
  }, [loadMaxIterFromConfig]);

  // 监听配置热重载：用户在设置中修改 max_iterations 后及时更新
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let mounted = true;
    (async () => {
      try {
        unlisten = await listen("config-reloaded", async () => {
          if (!mounted || !isMountedRef.current) return;
          loadMaxIterFromConfig();
        });
        // 2026-12-13 审计：卸载发生在 await 期间时 cleanup 里 unlisten 仍为 null，
        // 监听器随后 resolve 却无人注销 → 永久泄漏。resolve 后补挂载检查。
        if (!mounted) {
          unlisten();
          unlisten = null;
        }
      } catch {}
    })();
    return () => {
      mounted = false;
      if (unlisten) unlisten();
    };
  }, [loadMaxIterFromConfig]);

  const sendMessage = useCallback(async (
    message: string,
    model?: string,
    images?: { media_type: string; data: string }[]
  ) => {
    // 超时重置检测：如果 isRunning 为 true 但已超过阈值，说明之前的请求异常中断
    // （done/error 事件未到达），自动重置状态允许重新发送
    if (isRunningRef.current) {
      const elapsed = Date.now() - lastSendTimeRef.current;
      if (elapsed > RUNNING_TIMEOUT_MS) {
        console.warn(`isRunning 超时 (${elapsed}ms > ${RUNNING_TIMEOUT_MS}ms)，自动重置状态`);
        isRunningRef.current = false;
        setIsRunning(false);
        setInterruptReason("运行超时，任务已自动停止");
        // 持久化中断原因，重开应用后仍能恢复提示
        invoke("set_session_interrupt", { reason: "运行超时，任务已自动停止" }).catch(() => {});
      } else {
        // 不静默 return，而是 throw 错误让调用方能在对话窗口显示
        throw new Error("正在处理上一个请求，请稍候或点击停止按钮");
      }
    }
    isRunningRef.current = true;
    lastSendTimeRef.current = Date.now();
    firstEventReceivedRef.current = false;

    setIsRunning(true);
    setTokenCount(0);
    setInputTokenCount(0);
    setOutputTokenCount(0);
    setCacheReadTokenCount(0);
    setCost(0);
    // Ctx（contextUsage/contextCapacity）不在每轮发送时归零：它是**会话级**占用，
    // 同一会话续聊时必须保留上一轮结束时的值，只由会话切换/新建会话负责切换。
    // 此前这里清零，用户在同一会话里每发一句话 Ctx 就先掉到 0%，直到首次
    // inference_complete 才恢复，状态栏读数失去参考意义。
    setCurrentIteration(0);
    // 从配置读取用户设置的最大迭代次数，而非硬编码 50
    loadMaxIterFromConfig();
    setModelName("");
    setToolCallCount(0);
    // 新一轮开始：清除上一轮的中断提示
    setInterruptReason(null);
    // 新一轮开始：清除上一轮的手工中断标记，本轮正常完成仍可弹通知
    manualStopRef.current = false;

    // 注意：此处不再做前端"事件间超时"告警（旧逻辑每静默 120s 就向对话推送
    // 一条"已 N 秒未收到新事件，任务可能卡住了"，并重置计时导致每 120s 重复刷）。
    // 长推理、上下文压缩、慢模型首 token 等正常静默都会误报，干扰极大。真正的
    // 僵死由后端兜底：流式 chunk-idle、run_command 8 小时上限、agent 无产出 8 小时；
    // 前端仅保留 invoke 后 30s 首事件告警（后端事件流彻底无响应）与 8h05m
    // isRunning 硬兜底。

    try {
      const result = await invoke<string>("send_message", {
        message,
        model: model || null,
        images: images || null,
      });
      // 本地执行的斜杠命令：后端同步处理完就返回，没有 Agent 轮次也没有 done
      // 事件。不复位的话 isRunning 会一直停在 true，下一条输入（含 / 命令）
      // 被 handleSend 当成「运行中的新指令」塞进排队队列。
      // 类型守卫：invoke 在 mock/e2e 或后端契约变化下可能返回 null/对象，
      // 直接 startsWith 会抛 TypeError 导致 isRunning 永远卡 true。
      if (typeof result === "string" && result.startsWith("slash:")) {
        isRunningRef.current = false;
        setIsRunning(false);
        return result;
      }
      // invoke 成功后启动"无事件超时"检测
      // 如果 30 秒内没有收到任何 agent-event，说明后端事件流可能异常
      if (noEventTimerRef.current) clearTimeout(noEventTimerRef.current);
      noEventTimerRef.current = setTimeout(() => {
        if (!firstEventReceivedRef.current && isRunningRef.current) {
          const diagMsg = [
            "发送消息后 30 秒内未收到任何响应事件。可能的原因：",
            "1. 模型 API 返回了错误（请检查模型名是否正确、API Key 是否有效）",
            "2. 网络连接问题（请检查是否能访问模型 API 地址）",
            "3. 后端 Agent 异常（请查看日志：%APPDATA%\\sinocode\\logs\\app.log）",
            "",
            "请尝试：点击停止按钮，检查设置中的模型配置，或重启应用。",
          ].join("\n");
          push({ type: "error", content: diagMsg, session_id: "" } as AgentStreamEvent);
          isRunningRef.current = false;
          setIsRunning(false);
          setInterruptReason("长时间未收到响应，任务已停止");
          // 持久化中断原因，重开应用后仍能恢复提示
          invoke("set_session_interrupt", { reason: "长时间未收到响应，任务已停止" }).catch(() => {});
        }
      }, NO_EVENT_TIMEOUT_MS);
      return result;
    } catch (e) {
      push({ type: "error", content: String(e), session_id: "" } as AgentStreamEvent);
      isRunningRef.current = false;
      setIsRunning(false);
      // 与监听器 case "error" 同口径：invoke 失败也必须落中断原因，否则
      // ChatPanel 按 interruptReason != null 判 interrupted，误渲染「✅ 任务完成」。
      const reason = String((e as Error)?.message ?? e).trim() || "发送请求失败";
      const short = reason.length > 200 ? `${reason.slice(0, 200)}…` : reason;
      setInterruptReason(short);
      invoke("set_session_interrupt", { reason: short }).catch(() => {});
    }
  }, []);

  // 手动重置运行状态（供前端"停止"按钮或异常恢复使用）
  const resetRunning = useCallback(() => {
    isRunningRef.current = false;
    setIsRunning(false);
    if (noEventTimerRef.current) {
      clearTimeout(noEventTimerRef.current);
      noEventTimerRef.current = null;
    }
  }, []);

  const clearEvents = useCallback(() => {
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
    if (noEventTimerRef.current) {
      clearTimeout(noEventTimerRef.current);
      noEventTimerRef.current = null;
    }
    firstEventReceivedRef.current = false;
    pendingRef.current = [];
    reviewIndexRef.current = 0;
    setActiveReview(null);
    setEvents([]);
    setDroppedEventCount(0);
    eventsTotalRef.current = 0;
    setTokenCount(0);
    setToolCallCount(0);
    setInputTokenCount(0);
    setOutputTokenCount(0);
    setCacheReadTokenCount(0);
    setCost(0);
    // 同上：Ctx 是会话级状态，不随事件列表清空而归零。切换到无 Ctx 记录的新会话时，
    // 由 ChatPanel 的会话切换逻辑显式置 0；切回旧会话时由它恢复该会话自己的值。
    setCurrentIteration(0);
    loadMaxIterFromConfig();
    setModelName("");
    setInterruptReason(null);
    // 清空任务步骤：切换会话时避免残留上一个会话的进度条
    setTaskSteps({ steps: [], current: 0 });
    // 清空目标快照：由会话恢复逻辑（restoreTaskStepsFromEvents）重建
    setGoal(null);
    // 注意：不重置 isRunning，避免在 Agent 仍在运行时导致状态不一致。
    // isRunning 仅由 sendMessage(true) 和 done/error 事件(false) 控制。
  }, []);

  const stopInference = useCallback(async () => {
    // 乐观重置：立即停止 spinner，不等后端返回。
    // 此前先 await invoke("stop_inference") 再重置状态——若后端命令因 tokio worker
    // 被阻塞或 IPC 异常而挂起，isRunning 永远保持 true，spinner 永久旋转、停止按钮看似无效。
    // 现在点击停止立即退出「思考中」，后端 stop_inference 仍在后台执行（cancel + abort）。
    isRunningRef.current = false;
    setIsRunning(false);
    setInterruptReason("用户手工中断");
    // 同步标记本轮为手工中断：后端取消完成后仍会发 done，
    // done 处理器据此跳过"任务完成"通知（中断不是完成）。
    manualStopRef.current = true;
    if (noEventTimerRef.current) {
      clearTimeout(noEventTimerRef.current);
      noEventTimerRef.current = null;
    }
    try {
      await invoke("stop_inference");
    } catch (e) {
      console.error("停止推理失败:", e);
    }
  }, []);

  const submitApproval = useCallback(async (
    approved: boolean,
    reason?: string,
    approveAll?: boolean,
    pathPattern?: string
  ) => {
    try {
      await invoke("submit_approval", {
        approved,
        reason: reason || null,
        approveAll: approveAll || null,
        // v1.0.437：路径白名单模式。传入后按路径粒度授权，
        // 而非「整个工具名」放行（后者会连带放开该工具触及的所有路径）。
        pathPattern: pathPattern || null,
      });
    } catch (e) {
      console.error("提交审批失败:", e);
      toast("error", `提交审批失败: ${e}`);
    }
  }, []);

  // 提交 ask_user 用户回答：Agent 暂停等待输入时，将回答发送给后端恢复执行。
  // answer 支持字符串或结构化对象（A3：携带 submission_schema 的提问回填字段化对象）。
  const submitUserInput = useCallback(
    async (answer: string | Record<string, unknown>, callId?: string) => {
      try {
        await invoke("submit_user_input", { answer });
      } catch (err) {
        // 跨进程重启后 resumed 的 continued 问题没有存活的 user_input_tx。
        // 此时按 DSH `user-question-reply` 的口径把回答作为带标记的新一轮
        // 用户消息送出，让模型在同一会话里看到并继续，而不是静默丢答。
        if (!callId) throw err;
        const text = typeof answer === "string" ? answer : JSON.stringify(answer);
        await sendMessage(
          `[用户对之前超时的问题（call_id=${callId}）的迟到回答]\n${text}\n\
[指令] 这是用户对该问题的补充回答，请据此继续处理，不要重复提问。`,
        );
      }
    },
    [sendMessage],
  );

  // 手动上下文压缩（/compact 命令 + 压缩按钮）：
  // 统一走后端 compress_context——运行中的 Agent 入队 ManualCompact 软中断走 step_compact，
  // 空闲态直接压缩当前会话消息。directives 为可选的自定义压缩指令。
  const compressContext = useCallback(async (directives?: string) => {
    return invoke<string>("compress_context", {
      directives: directives || "",
      session_id: "",
    });
  }, []);

  return {
    isRunning,
    interruptReason,
    setInterruptReason,
    activeReview,
    events,
    droppedEventCount,
    tokenCount,
    setTokenCount,
    inputTokenCount,
    outputTokenCount,
    cacheReadTokenCount,
    cost,
    contextUsage,
    setContextUsage,
    contextCapacity,
    setContextCapacity,
    currentIteration,
    setCurrentIteration,
    maxIterations,
    taskSteps,
    setTaskSteps,
    goal,
    setGoal,
    modelName,
    toolCallCount,
    sendMessage,
    clearEvents,
    stopInference,
    submitApproval,
    submitUserInput,
    compressContext,
    resetRunning,
  };
}
