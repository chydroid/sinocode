// ChatPanel 显示项转换工具（从 ChatPanel.tsx 抽取的纯函数）
//
// 这些函数原本内联在 ChatPanel.tsx 中，为便于单元测试而抽取到此模块。
// 行为与原实现完全一致，仅文件位置变更。

import type { AgentStreamEvent } from "../hooks/useAgent";
import type { PendingQuestion, SessionMessage } from "../types";
import {
  parseCompactionSummary,
  isTaskSummaryContent,
  isInterruptSummaryContent,
} from "./summary";
import { isFileEditingTool, toolRunningTimeoutMs } from "./toolRegistry";

/// 剥离 ANSI/VT 转义序列（CSI 颜色/光标、OSC 标题/超链接、两字节转义），
/// 返回纯可见文本。后端捕获链路已在源头剥离（sinocode-tools strip_ansi_escapes），
/// 这里兜底两类残余：①旧会话持久化的 system/warning 消息仍含转义字节；
/// ②第三方扩展/插件直接发来的 system 事件未经捕获链路。
/// 2026-12-22 用户截图：后台命令完成回执的「[输出尾部]」出现 `[39m[1m[2m` 乱码。
export function stripAnsiEscapes(text: string): string {
  if (!text || !text.includes("\u001b")) return text;
  return text.replace(
    // CSI：ESC [ 参数字节(0x30-0x3f)* 中间字节(0x20-0x2f)* 终止字节(0x40-0x7e)
    // OSC：ESC ] … BEL 或 ST(ESC \)
    // Fp 单字节转义 ESC 0-~（ESC 7/8 保存恢复光标等）
    // 中间字符(0x20-0x2f)+ 终止字符(0x30-0x7e)（ESC ( B 字符集等）
    /\u001b(?:\[[0-?]*[ -/]*[@-~]|\][^\u0007\u001b]*(?:\u0007|\u001b\\)|[0-~]|[\u0020-\u002f]+[0-~])/g,
    ""
  );
}

/// v1.0.280：将耗时毫秒格式化为 `，耗时：MM分SS秒`（秒零填充两位，便于读秒）。
/// 无耗时或为 0 时返回空串，不追加任何后缀。
export function formatElapsedSuffix(ms?: number): string {
  if (!ms || ms <= 0) return "";
  const totalSecs = Math.floor(ms / 1000);
  const minutes = Math.floor(totalSecs / 60);
  const seconds = totalSecs % 60;
  return `，耗时：${minutes}分${String(seconds).padStart(2, "0")}秒`;
}

/// 缓存命中片段：`，缓存命中 1,234 tokens（命中率 45%）`。
///
/// 无缓存命中（0 / 未上报）时返回空串，不在统计行里制造噪音。
/// 命中率口径 = 缓存命中 token / 累计输入 token（与后端 RuntimeMetrics::cache_hit_rate 一致）。
export function formatCacheSuffix(cacheRead?: number, totalInput?: number): string {
  if (!cacheRead || cacheRead <= 0) return "";
  const rate =
    totalInput && totalInput > 0
      ? `（命中率 ${Math.round((cacheRead / totalInput) * 100)}%）`
      : "";
  return `，缓存命中 ${cacheRead.toLocaleString()} tokens${rate}`;
}

/// 权限卡片里的单条工具信息（后端 `AgentStreamEvent::PermissionRequired` 序列化结果）
///
/// `can_grant` / `path_target` 由执行器判定（core 的 `PermissionGrant`）：
/// 前端据此门控按钮，不自己猜「点了允许能不能生效」「该放行哪个路径」。
export type PermissionToolInfo = {
  tool_name: string;
  reason: string;
  args: string;
  can_grant?: boolean;
  path_target?: string | null;
};

/// 权限卡片唯一 id 计数器
///
/// 卡片 id 用于记录「已处理」（用户已提交审批决定），
/// 避免同一张卡被重复提交——第二次提交的决定会被 Agent 当成下一次审批的答复。
let permissionItemCounter = 0;
function nextPermissionId(): string {
  permissionItemCounter += 1;
  return `perm-${permissionItemCounter}`;
}

export type ToolCallDisplayItem = {
  type: "tool_call";
  call_id: string;
  tool_name: string;
  /** 后端可能发已解析对象，也可能发 JSON 字符串（见 toolArgsObject / parseToolArgs） */
  tool_args?: Record<string, unknown> | string;
  status: "running" | "success" | "error" | "interrupted";
  /** 工具调用失败时的具体失败原因（后端 ToolCallFinished.error_message 透传）；
   *  为空时表示无法提供原因，前端固定展示"原因未知"（不用路径兜底，R-v1.0.308）。 */
  errorReason?: string;
  /** 是否为可恢复错误（后端按 ToolErrorClass.is_recoverable 分类：参数无效/文件不存在/工具不存在/瞬时）。
   *  可恢复错误可由模型自我纠正，前端以中性样式展示并打印原因；false/未定义表示致命错误，保留红色警示。 */
  recoverable?: boolean;
  /** 卡片进入 running 状态的时间戳（毫秒），用于前端超时兜底 */
  startedAt?: number;
  /** v1.0.436：后端 ToolCallFinished.duration_ms 回填的工具真实耗时（毫秒）。
   *  工具结束后用它冻结「已用 Ns」，比前端定时器误差更可信。 */
  durationMs?: number;
  /** v1.0.433：run_subagents_parallel 期间子代理的运行期进度。
   *  entries 记录每个跑完的子代理（成败 + 一句话摘要），
   *  action 记录当前还在跑的子代理在做什么（每轮工具调用刷新）。 */
  subagentProgress?: {
    entries: Array<{ name: string; success: boolean; detail: string }>;
    completed: number;
    total: number;
    action?: { name: string; action: string };
  };
  /** 流式参数预览：ToolCallDelta 的 index（仅 tool_call_started 前存在）。
   *  多个并行工具调用的片段可交错到达，靠它归属到各自卡片；started 后清除。 */
  streamIndex?: number;
  /** true = 参数仍在流式生成中（卡片显示"调用中"预览），tool_call_started 到达后清除。 */
  streamingArgs?: boolean;
};

export type AskUserKind = "select" | "confirm" | "input" | "editor";

export type AskUserDisplayItem = {
  type: "ask_user";
  call_id: string;
  question: string;
  options: string[];
  status: "running" | "success" | "error";
  /** 提问方式：select=选项单选（默认）/ confirm=确认 / input=单行输入 / editor=多行编辑 */
  kind: AskUserKind;
  /** 输入框占位提示（input/editor 使用） */
  placeholder?: string;
  /** 结构化回填 schema（可选），提交时回填字段化对象 */
  submissionSchema?: Record<string, unknown>;
  /** timed ask_user 的等待上限（秒）；超时后问题仍可回答 */
  timeoutSecs?: number;
  /** 动态倒计时截止时间（epoch ms）。仅当前台等待正在进行时设置。 */
  deadlineMs?: number;
  /** 已超时但仍可回答（对标 DSH `continued`）：不再倒计时，保留交互。 */
  continued?: boolean;
};

export type ChatDisplayItem = (
  | {
      type: "user";
      content: string;
      timestamp?: string;
      /** 持久化消息稳定 id（#11 消息级反馈定位键）；仅从会话消息映射来的项才有 */
      messageId?: string;
      /** 用户消息附带的多模态图像（media_type + base64 data），UI 展示缩略图 */
      images?: Array<{ media_type: string; data: string }>;
    }
  | {
      type: "assistant";
      content: string;
      reasoning?: string;
      timestamp?: string;
      /** 持久化消息稳定 id（#11 消息级反馈定位键）；仅从会话消息映射来的项才有 */
      messageId?: string;
      /**
       * 仅当该助手消息是**本轮真正的最后一条总结**（run 结束/收官时由 done/finalize 明确标记）为 true。
       * 用途：防止模型在任务中段自行输出 `<summary-start>`（如逐阶段进度总结）被误渲染成「任务完成」卡片。
       * 只有在显示为 true 的收尾总结上才显示「任务完成」标题/分隔线，中间消息一律按普通文本渲染。
       */
      isTurnFinal?: boolean;
      /**
       * 本轮 run 以**异常方式终止**（error 事件收尾 / 手动终止 / 超时 / 断流）时由收官逻辑标记。
       * 渲染层据此把带 `<summary-start>` 的收尾消息显示为「⚠ 任务已中断」而非「✅ 任务完成」——
       * 任务没做完就是没做完，不得沿用完成文案（2026-10-31 用户实测反馈）。
       * 与 isTurnFinal 互斥：finalize/rebuild 在中断路径只打本标志、不打 isTurnFinal。
       */
      turnInterrupted?: boolean;
    }
  | ToolCallDisplayItem
  | AskUserDisplayItem
  | {
      type: "approval";
      tools: Array<{ tool_name: string; risk_level: string; args: string }>;
    }
  | {
      type: "permission";
      tools: Array<{
        tool_name: string;
        reason: string;
        args: string;
        /** 执行器判定：这次拒绝能否被「授权」解开（false → 「允许」按钮无效） */
        can_grant?: boolean;
        /** 执行器判定：可按路径放行的目标路径（缺省 → 不提供路径授权） */
        path_target?: string | null;
      }>;
      /** 卡片唯一 id：用于记录「已处理」，避免同一张卡重复提交审批 */
      id?: string;
    }
  | { type: "system"; content: string }
  | { type: "error"; content: string }
  | { type: "warning"; content: string }
  | { type: "task_summary"; id?: number }
  | { type: "iteration_progress"; content: string; current: number; max: number }
  | {
      // v1.0.410：自动代码审查小结卡片（auto_review 回写），body 为 Markdown
      type: "review_summary";
      body: string;
    }
  | {
      // 压缩摘要独立卡片：压缩前进展、已读/已改文件分层展示
      type: "compaction_summary";
      header: string;
      body: string;
      readFiles: string[];
      modifiedFiles: string[];
      /** 压缩时被移除的原始消息快照（懒加载"查看被压缩的原始消息"用） */
      source?: Array<{ role: string; content: string }>;
    }
  | {
      /** 已完成任务的过程折叠容器（3 行渐隐，可展开） */
      type: "process_collapse";
      /** 折叠的子项列表 */
      children: ChatDisplayItem[];
      /** 步骤数（用于显示"共 N 步"） */
      stepCount: number;
    }) & {
  /**
   * 虚拟化稳定身份（v1.0.382）：由转换层（displayItemsFromMessages /
   * rebuildDisplayItemsFromEvents / appendEvents / finalizeFinishedTurn）
   * 在出口统一盖戳，格式 `m<最终数组下标>`。
   *
   * 为什么必须存在（历史教训）：
   * - 旧 key 用内容 hash（且只取前 100~200 字符），长会话中重复的统计行、
   *   错误提示、同秒同前缀的消息会产生**相同 key**。Virtuoso 按 key 跟踪行，
   *   快速滚动时同一 key 被挂到多个滚动位置，表现为「同一条内容无限反复出现」。
   * - task_summary 旧用模块级自增计数器，事件重放/会话重载时重新发号，
   *   已挂载行的 key 漂移 → DOM 复用错乱 → 滚动抖动、内容重叠。
   *
   * 稳定性论证：全量构建是事件/消息序列的确定性纯函数，最终下标即稳定身份，
   * 同输入跨次重放得到完全相同的 _id；流式增量只在末尾追加（旧项下标永不变），
   * 新项从「最终下标」续号，保证同一列表内唯一。
   */
  _id?: string;
};

// 压缩进行中的临时提示（core 侧文案前缀）：只在压缩进行中展示，压缩摘要
// 卡片出现后由 pushCompactionItem 清除；压缩失败/本轮结束时由
// clearCompactionProgress 兜底清除。GUI 把它渲染成一行状态文字，
// 不套警告卡片的边框/底色（2026-12-12 用户要求）。
// 文案与 `step_compact_with` 里发出的进度 Warning 保持一致。
export const COMPACTION_PROGRESS_PREFIX = "正在压缩上下文";

/// 移除「正在压缩上下文...」临时提示行（压缩结束/失败/本轮结束时兜底）。
export function clearCompactionProgress(items: ChatDisplayItem[]): void {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it.type === "warning" && it.content.startsWith(COMPACTION_PROGRESS_PREFIX)) {
      items.splice(i, 1);
    }
  }
}

// 从 compaction 事件生成可折叠的摘要显示项。
// 优先使用后端 LLM 摘要（summary 字段）并结构化解析 read-files/modified-files；
// 摘要缺失时降级为事件的简短提示文本。
function pushCompactionItem(items: ChatDisplayItem[], event: AgentStreamEvent): void {
  const summary = event.summary?.trim() || event.content?.trim() || "";
  const parsed = summary ? parseCompactionSummary(summary) : null;
  const manual = event.manual === true;
  // 压缩已完成后，移除压缩开始时的临时「正在压缩上下文...」提示，
  // 该提示仅在压缩进行中展示，压缩摘要卡片出现后不再有意义。
  clearCompactionProgress(items);
  items.push({
    type: "compaction_summary",
    // 自动压缩提示文案与 TUI/REPL 统一为「会话上下文已自动压缩。」；
    // 手动 `/compact` 不写「自动」。
    header: manual ? "上下文已压缩" : "会话上下文已自动压缩。",
    body: parsed?.body || summary || "（无可用的压缩摘要）",
    readFiles: parsed?.readFiles ?? [],
    modifiedFiles: parsed?.modifiedFiles ?? [],
    // R23(#7): 透传被压缩的原始消息快照，卡片内"查看被压缩的原始消息"时懒加载展示
    source: event.source,
  });
}

/// 为 ChatDisplayItem 生成稳定 ID（用于 React key 和 Virtuoso）
///
/// v1.0.349 重写：彻底消除 index 依赖。
/// 旧实现对 user/assistant/error/warning 等全部用 `${type}-${index}`，
/// Virtuoso 虚拟化卸载/重挂时配合流式 token 高频更新导致 key 漂移，
/// 触发滚轮滚动时内容无限重复。
/// 新实现对每种 item 用其固有字段生成稳定 key：
///  - assistant 无 timestamp → streaming bubble，固定 key（renderItems 末尾临时项）
///  - assistant 有 timestamp → timestamp + content hash
///  - user → timestamp + content hash
///  - task_summary / compaction_summary / iteration_progress → 内容 hash
///  - tool_call / ask_user → call_id（已有）
///  - process_collapse → 子项级联哈希（已有）
///  - 其余（error/warning/system/approval/permission）→ 内容 hash
/// v1.0.379：task_summary 全局计数器——为每个 task_summary 分配稳定唯一 id，
/// 使 getItemId 的 key 与位置解耦（旧实现用 index，滚动加载历史消息时
/// 索引整体前移 → key 漂移 → Virtuoso 无法正确复用 DOM 节点 → 内容重复/重叠）。
let taskSummaryIdCounter = 0;
export function getTaskSummaryId(): number {
  return taskSummaryIdCounter++;
}

/// 为显示项列表盖上虚拟化稳定身份 _id（见 ChatDisplayItem._id 的设计说明）。
///
/// - 已有 _id 的项原样保留（流式增量场景：旧项身份不动）；
/// - 缺失的项按**当前最终下标**盖 `m<i>`；
/// - 任一项缺失才重建数组，否则原样返回（保持引用稳定，避免无谓重渲染）。
///
/// 调用时机：必须在每个转换函数的**最终出口**调用——过滤/移动完成之后，
/// 这样下标与最终渲染顺序一致；同输入跨次重放产生的 _id 序列完全相同。
///
/// v1.0.403：唯一性兜底。增量追加场景下，task_summary 卡片会被「移动到末尾」
/// 逻辑搬到新位置，但它保留着旧位置盖的 `m<i>`；新填入其旧下标的项若再盖
/// 同一个 `m<i>`，列表内就出现两个相同 key——Virtuoso/React 对重复 key 的
/// 协调会在滚动窗口回收复用时把同一行渲染成多个副本（表现为：任务完成后
/// 上下滚动出现无数个用户消息气泡、圆点定位失效，重启后因一次性重放重建而
/// 暂时恢复）。此处保证：同列表内任何两个项的 _id 绝不相同，新项与旧项
/// 撞号时新项顺延 `#n` 后缀；若发现旧项之间已经撞号（升级前已损坏的内存
/// 状态），也给后出现的旧项改盖带后缀的新 id，使其即时自愈、无需重启。
export function stampStableIds(items: ChatDisplayItem[]): ChatDisplayItem[] {
  const used = new Set<string>();
  let changed = false;
  const stamped = items.map((it, i) => {
    if (it._id !== undefined) {
      if (!used.has(it._id)) {
        used.add(it._id);
        return it;
      }
      // 旧项之间已撞号：后出现者改号自愈
      let n = 2;
      let id = `${it._id}#${n}`;
      while (used.has(id)) {
        n += 1;
        id = `${it._id}#${n}`;
      }
      used.add(id);
      changed = true;
      return { ...it, _id: id };
    }
    changed = true;
    let id = `m${i}`;
    if (used.has(id)) {
      let n = 2;
      id = `m${i}#${n}`;
      while (used.has(id)) {
        n += 1;
        id = `m${i}#${n}`;
      }
    }
    used.add(id);
    return { ...it, _id: id };
  });
  return changed ? stamped : items;
}

export function getItemId(item: ChatDisplayItem, index: number): string {
  // v1.0.382：优先使用转换层盖的稳定身份。它由最终下标确定性生成，
  // 同一列表内绝对唯一、跨渲染/重放稳定，根治内容 hash 碰撞导致的
  // 「滚动时同一条内容无限反复出现」与计数器漂移导致的抖动。
  if (item._id !== undefined) return item._id;
  switch (item.type) {
    case "tool_call":
      return `tc-${item.call_id || index}`;
    case "ask_user":
      return `ask-${item.call_id || index}`;
    case "process_collapse": {
      const childSig = item.children.map((c) => getItemId(c, 0)).join("|");
      return `pc-${hashString(childSig)}x${item.children.length}`;
    }
    case "assistant":
      // 无 timestamp = 流式阶段临时 bubble（renderItems 末尾追加），用固定 key
      if (!item.timestamp) return "streaming-bubble";
      // 有 timestamp = 已 flush 的正式消息，timestamp + content hash 稳定
      return `a-${item.timestamp}-${hashString(item.content.slice(0, 200))}`;
    case "user": {
      const ts = item.timestamp ?? "";
      return `u-${ts}-${hashString(item.content.slice(0, 200))}`;
    }
    case "error":
      return `err-${hashString(item.content.slice(0, 200))}`;
    case "warning":
      return `warn-${hashString(item.content.slice(0, 200))}`;
    case "system":
      return `sys-${hashString(item.content.slice(0, 200))}`;
    case "approval":
      return `appr-${hashString(JSON.stringify(item.tools.slice(0, 3)))}`;
    case "permission":
      return `perm-${hashString(JSON.stringify(item.tools.slice(0, 3)))}`;
    case "task_summary":
      // v1.0.379：用稳定唯一 id（创建时分配）代替 index，避免滚动加载历史消息
      // 时索引整体前移导致 key 漂移 → Virtuoso DOM 节点复用错乱 → 内容重复/重叠。
      return `summary-${item.id ?? index}`;
    case "iteration_progress":
      return `iter-${item.current}/${item.max}-${hashString(item.content.slice(0, 100))}`;
    case "compaction_summary":
      return `compact-${hashString(item.header + "|" + item.body.slice(0, 200))}`;
    default:
      return `${(item as any).type}-${index}`;
  }
}

/// 稳定字符串哈希（djb2，base36 输出）——用于生成消息锚点 ID，跨渲染保持稳定
export function hashString(str: string): string {
  let h = 5381;
  for (let i = 0; i < str.length; i++) {
    // << 5 与 +h 组合为 h*33，>>> 0 保持 32 位无符号
    h = ((h << 5) + h + str.charCodeAt(i)) >>> 0;
  }
  return h.toString(36);
}

/// 为 user / assistant 消息计算稳定的锚点 ID（用于 `#msg-<id>` 定位与跳转）。
/// 锚点基于角色 + 时间戳 + 内容推导，同一消息跨渲染稳定；其余类型无锚点返回 null。
export function getMessageAnchorId(item: ChatDisplayItem): string | null {
  if (item.type !== "user" && item.type !== "assistant") return null;
  const raw = `${item.type}|${item.timestamp ?? ""}|${item.content}`;
  return `${item.type === "user" ? "u" : "a"}-${hashString(raw)}`;
}

// ============================================================================
// #5 编辑冲突检测：file→edits 追踪
// ============================================================================

export interface FileEditWarning {
  /// 触发警告的编辑工具调用的 call_id
  callId: string;
  /// 被重复/冲突修改的文件路径
  file: string;
  /// 在该次修改之前，同一文件已被修改的次数
  priorEditCount: number;
}

/// 从 edit 类工具参数中提取其会写入/删除的文件路径（支持单文件与 multi_file_edit 的 edits/files 数组）
function filePathsOfTool(item: ToolCallDisplayItem): string[] {
  let obj: Record<string, unknown>;
  if (typeof item.tool_args === "string") {
    try {
      obj = JSON.parse(item.tool_args) as Record<string, unknown>;
    } catch {
      return [];
    }
  } else if (item.tool_args && typeof item.tool_args === "object") {
    obj = item.tool_args as Record<string, unknown>;
  } else {
    return [];
  }

  const paths: string[] = [];
  // Case 1: 顶层单文件路径参数（write_file / edit_file / multi_edit 等）
  for (const k of ["file_path", "path", "file"] as const) {
    const v = obj[k];
    if (typeof v === "string" && v.trim()) paths.push(v);
  }
  // Case 2: edit 数组，每个元素可能带独立 file_path/path（multi_file_edit）
  const collectEntries = (arr: unknown) => {
    if (!Array.isArray(arr)) return;
    for (const e of arr) {
      if (e && typeof e === "object") {
        for (const k of ["file_path", "path", "file"] as const) {
          const v = (e as Record<string, unknown>)[k];
          if (typeof v === "string" && v.trim()) paths.push(v);
        }
      }
    }
  };
  collectEntries(obj.edits);
  collectEntries(obj.files);
  collectEntries(obj.operations);
  // 去重并保序
  return [...new Set(paths)];
}

/// 在给定显示项序列中追踪 file→edits，检测同一文件被多次（潜在冲突）修改。
/// 返回 `Map<callId, FileEditWarning[]>`：一个编辑调用可能一次触及多个文件，故每个文件一个警告。
export function computeFileEditWarnings(
  items: ChatDisplayItem[]
): Map<string, FileEditWarning[]> {
  const fileCallIds = new Map<string, string[]>(); // file -> 有序的 callId 列表
  const seenCallFile = new Set<string>(); // 去重同一 call+file
  const result = new Map<string, FileEditWarning[]>();

  for (const item of items) {
    if (item.type !== "tool_call") continue;
    if (!isFileEditingTool(item.tool_name)) continue;
    const callId = item.call_id || "";
    const files = filePathsOfTool(item);
    for (const file of files) {
      const key = `${callId}::${file}`;
      if (seenCallFile.has(key)) continue;
      seenCallFile.add(key);
      const prior = fileCallIds.get(file) ?? [];
      // R41-FIX(减少噪音): 同一文件被编辑 2 次是正常迭代（第一次写、第二次修 bug），
      // 只有 prior >= 2（加上这次是第 3 次）才提示潜在冲突。避免每次编辑都弹黄色警告。
      if (prior.length >= 2) {
        const warnings = result.get(callId) ?? [];
        warnings.push({ callId, file, priorEditCount: prior.length });
        result.set(callId, warnings);
      }
      prior.push(callId);
      fileCallIds.set(file, prior);
    }
  }
  return result;
}

/// 从 ask_user 工具参数中解析 question / options / kind / placeholder / submissionSchema
///（参数可能是 JSON 字符串或对象）
export function parseAskUserArgs(
  args: unknown
): { question: string; options: string[]; kind: AskUserKind; placeholder?: string; submissionSchema?: Record<string, unknown>; timeoutSecs?: number } {
  let obj: Record<string, unknown> = {};
  if (typeof args === "string") {
    try {
      obj = JSON.parse(args) as Record<string, unknown>;
    } catch {
      obj = {};
    }
  } else if (args && typeof args === "object") {
    obj = args as Record<string, unknown>;
  }
  const question = typeof obj.question === "string" ? obj.question : "";
  const options = Array.isArray(obj.options)
    ? obj.options.filter((o): o is string => typeof o === "string")
    : [];
  const rawKind = typeof obj.ask_kind === "string" ? obj.ask_kind : "";
  const kind: AskUserKind =
    rawKind === "confirm" || rawKind === "input" || rawKind === "editor" ? rawKind : "select";
  const placeholder = typeof obj.placeholder === "string" ? obj.placeholder : undefined;
  const submissionSchema =
    obj.submission_schema && typeof obj.submission_schema === "object"
      ? (obj.submission_schema as Record<string, unknown>)
      : undefined;
  const timeoutSecs =
    typeof obj.timeout_secs === "number" && obj.timeout_secs > 0
      ? Math.floor(obj.timeout_secs)
      : undefined;
  return { question, options, kind, placeholder, submissionSchema, timeoutSecs };
}

/// 判断持久化消息是否为引擎注入的 user 消息（不是用户真实输入）。
///
/// 与 core `is_agent_injected_user_message` 同源双轨：
/// 1. 新数据按 `name === "agent-injected"` 标记（ChatMessage::user_injected 写入，
///    随会话持久化，map_session_messages 透传）；
/// 2. 旧会话存量消息无标记，按已知注入文本前缀兜底（与 AgentLoop::is_agent_hint 同表）。
///
/// 注入消息不渲染成用户气泡、不计入轮次编号：否则无事件流会话（rewind 后
/// events 置空、老会话）恢复时，续跑护栏/守卫提示会被当作用户输入展示，
/// 且 roundIndexByRenderIndex 整体错位——回退按钮把错误轮次传给后端。
export function isAgentInjectedMessage(m: SessionMessage): boolean {
  if (m.role !== "user") return false;
  if (m.name === "agent-injected") return true;
  const t = m.content.trim();
  return (
    t.startsWith("（系统提示）") ||
    t.startsWith("(系统提示)") ||
    t.startsWith("[系统提示") ||
    t.startsWith("进度检查：") ||
    t.startsWith("请继续当前任务") ||
    t.startsWith("你已达到最大迭代次数") ||
    t.startsWith("【Task Gate】") ||
    t.startsWith("【Goal Gate】") ||
    t.startsWith("[分支摘要]") ||
    t.startsWith("[上下文压缩摘要]") ||
    // 确定性折叠摘要 / 文件读取记录汇总（与 core is_agent_hint 同表）：
    // 新数据带 agent-injected 标记，旧会话存量按文本前缀兜底，避免把折叠进来的
    // 助手结论/系统内容渲染成「用户输入的任务总结」。
    t.startsWith("[历史消息摘要: ") ||
    t.startsWith("[文件读取记录汇总]") ||
    t.startsWith("<prepare-next-turn-context>") ||
    t.startsWith("[Text Loop Recovery]") ||
    t.startsWith("=== 原始用户任务目标 ===") ||
    t.startsWith("<system-reminder>") ||
    t.startsWith("[后台任务完成]") ||
    t.startsWith("[后台任务未完成即放弃]") ||
    t.startsWith("[后台任务失败]") ||
    t.startsWith("请继续执行任务") ||
    t.startsWith("你前几次") ||
    t.startsWith("你提到了要执行的操作") ||
    t.startsWith("上次推理出错") ||
    t.startsWith("上次推理超时") ||
    t.startsWith("【系统纠正】") ||
    t.startsWith("【最终纠正】") ||
    t.startsWith('{"pending":true') ||
    (t.startsWith("[") && t.includes("返回的图片（共")) ||
    (t.startsWith("[") && t.includes("张图片，但当前模型"))
  );
}

export function displayItemsFromMessages(
  messages: SessionMessage[]
): ChatDisplayItem[] {
  // 注入消息（agent-injected / 旧数据文本前缀）不是用户输入：剔除后再装配，
  // 避免渲染成用户气泡并污染轮次编号与「最后一条用户消息」定位。
  const visibleMessages = messages.filter((m) => !isAgentInjectedMessage(m));
  const items: ChatDisplayItem[] = visibleMessages
    .filter((m) => m.content.trim().length > 0)
    .map((m): ChatDisplayItem => {
      const messageId = m.id ?? undefined;
      // 自动压缩留痕（core 写入权威历史的提示消息）：渲染成一行系统提示，
      // 不渲染成用户气泡（无事件流的会话打开时也能看到压缩痕迹）。
      if (m.name === "compaction-notice") {
        return { type: "system", content: m.content };
      }
      if (m.role === "user") return { type: "user", content: m.content, timestamp: m.timestamp, messageId };
      if (m.role === "assistant") return { type: "assistant", content: m.content, timestamp: m.timestamp, messageId };
      return { type: "system", content: stripAnsiEscapes(m.content) };
    });
  // v1.0.197：为「工具调用之后流出」的最后一条助手消息补 <summary-start> 标志。
  // 会话重载（无事件流、仅消息列表）时，历史消息里的总结标志可能已被早期版本
  // 后端剥离（v1.0.160 误伤），导致总结退化成普通消息——分隔线/标题/卡片全部丢失。
  // v1.0.313：仅「真正的收尾总结」才注入；阶段性小结（仍要继续动手）不注入。
  // v1.0.315：同时检查「选择性完成」门控。
  const lastUserMsgIdx = visibleMessages.map((m) => m.role).lastIndexOf("user");
  const hadToolCalls = visibleMessages.some(
    (m, i) =>
      Array.isArray(m.toolCalls) &&
      m.toolCalls.length > 0 &&
      (lastUserMsgIdx === -1 || i > lastUserMsgIdx)
  );
  if (hadToolCalls) {
    const lastAssistantIdx = [...items.keys()].reverse().find((i) => items[i].type === "assistant");
    if (lastAssistantIdx !== undefined) {
      const last = items[lastAssistantIdx];
      if (last.type === "assistant") {
        // v1.0.313：检查是否为真正的终态总结
        const terminal = isTerminalCompletionContent(last.content);
        // v1.0.315：选择性完成检查（v1.0.322：仅统计当前任务段内的 user 编号）
        const allUserTexts = currentTaskUserTexts(items);
        const isPartial = isPartialCompletionClaim(last.content, allUserTexts);
        const actuallyTerminal = terminal && !isPartial;
        if (
          actuallyTerminal &&
          !last.content.trimStart().startsWith("<summary-start>") &&
          !last.content.trimStart().startsWith("<interrupt-start>")
        ) {
          items[lastAssistantIdx] = {
            ...last,
            isTurnFinal: true,
            content: `<summary-start>\n${last.content}`,
          };
        }
      }
    }
  }
  return stampStableIds(items);
}

/// 历史会话恢复时的原始时间戳回填。
///
/// 会话详情同时携带 `events`（用于重建结构化对话：推理、工具卡片、总结分隔线等）
/// 与 `messages`（后端 `map_session_messages` 已用每条消息持久化的 `timestamp_secs`
/// 生成真实的 RFC3339 时间戳）。事件携带的 created_at 是第一权威时间源；
/// 旧事件可能缺 created_at，此时从 messages 按"角色 + 内容匹配"关联持久化时间。
///
/// v1.0.404 关键修复（重启后所有消息时间变成"打开时刻"）：
/// 1. `rebuildDisplayItemsFromEvents` 不再用 `new Date()` 兜底，缺时间即为 undefined；
/// 2. **本函数只回填 timestamp 缺失的项，已有真实时间（事件 created_at）的项原样保留**。
///    旧实现无条件覆盖：会话压缩后 messages 只剩摘要+少量消息，与事件重建出的完整
///    项大量错配，顺序兜底会把真实 created_at 覆盖成会话创建时间/错配时间；
/// 3. 匹配策略：user 内容精确匹配；assistant 前缀/包含匹配；匹配不到取同角色下一条
///    未使用消息；仍无则保留 undefined（不显示时间），**绝不写入重开时刻**。
export function backfillOriginalTimestamps(
  items: ChatDisplayItem[],
  messages: SessionMessage[],
  /** 会话创建时间（get_session 的 createdAt，固定不变）。仅当同角色消息池耗尽时
   *  作为最后兜底，保证跨重开稳定（不随打开时间变化）。 */
  fallbackTs?: string
): ChatDisplayItem[] {
  /* 安全退化：无显示项可回填，直接返回原数组（保持引用，避免无谓重建） */
  if (items.length === 0) {
    return items;
  }
  // 没有可匹配消息时：唯一能做的是给缺失项一个跨重开稳定的会话创建时间，
  // 避免它们以 undefined 形态永远无时间。
  if (!messages || messages.length === 0) {
    if (!fallbackTs) return items;
    let changed = false;
    const out = items.map((it) => {
      if ((it.type === "user" || it.type === "assistant") && !it.timestamp) {
        changed = true;
        return { ...it, timestamp: fallbackTs };
      }
      return it;
    });
    return changed ? out : items;
  }
  const userMsgs = (messages || []).filter(
    (m) =>
      m.role === "user" &&
      m.name !== "compaction-notice" &&
      !isAgentInjectedMessage(m) &&
      m.content.trim().length > 0 &&
      Boolean(m.timestamp)
  );
  const asstMsgs = (messages || []).filter(
    (m) => m.role === "assistant" && Boolean(m.timestamp)
  );
  const usedUser = new Set<number>();
  const usedAsst = new Set<number>();

  const nextUnused = (pool: { timestamp: string }[], used: Set<number>): number => {
    for (let i = 0; i < pool.length; i++) if (!used.has(i)) return i;
    return -1;
  };

  const matchIn = (
    content: string,
    pool: SessionMessage[],
    used: Set<number>,
    exact: boolean
  ): number => {
    const c = content.trim();
    for (let i = 0; i < pool.length; i++) {
      if (used.has(i)) continue;
      const m = pool[i].content.trim();
      if (m.length === 0) continue;
      if (exact) {
        if (m === c) return i;
      } else if (m.startsWith(c) || c.startsWith(m) || m.includes(c.slice(0, 40))) {
        return i;
      }
    }
    return -1;
  };

  // 记录最近一条拥有真实时间（事件 created_at 或成功匹配 messages）的时间戳，
  // 供其后无法匹配的缺失项复用，保证它们落到固定历史时间而非重开时刻。
  let lastTs: string | undefined;
  const result: ChatDisplayItem[] = [];

  for (const item of items) {
    // v1.0.404：已有真实时间（事件 created_at）的项原样保留——不覆盖、不消耗
    // messages 匹配名额，仅更新时间锚点。旧实现无条件覆盖是本次 bug 的直接根因。
    if ((item.type === "user" || item.type === "assistant") && item.timestamp) {
      lastTs = item.timestamp;
      result.push(item);
      continue;
    }
    if (item.type === "user") {
      let idx = matchIn(item.content, userMsgs, usedUser, true);
      if (idx < 0) idx = nextUnused(userMsgs, usedUser);
      if (idx >= 0) {
        usedUser.add(idx);
        lastTs = userMsgs[idx].timestamp;
        const mid = userMsgs[idx].id ?? undefined;
        result.push({ ...item, timestamp: lastTs, messageId: item.messageId ?? mid });
      } else {
        result.push({ ...item, timestamp: lastTs ?? fallbackTs });
      }
    } else if (item.type === "assistant") {
      let idx = matchIn(item.content, asstMsgs, usedAsst, false);
      if (idx < 0) idx = nextUnused(asstMsgs, usedAsst);
      if (idx >= 0) {
        usedAsst.add(idx);
        lastTs = asstMsgs[idx].timestamp;
        const mid = asstMsgs[idx].id ?? undefined;
        result.push({ ...item, timestamp: lastTs, messageId: item.messageId ?? mid });
      } else {
        result.push({ ...item, timestamp: lastTs ?? fallbackTs });
      }
    } else {
      result.push(item);
    }
  }
  return result;
}

/// 任务终止（done/error）时，将仍处于 running 状态的工具调用卡片标记为 interrupted，
/// 避免工具调用被中断（无 tool_call_finished 事件）后卡片永久显示"运行中"。
function markRunningToolsInterrupted(items: ChatDisplayItem[]): void {
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    if (it.type === "tool_call" && it.status === "running") {
      items[i] = { ...it, status: "interrupted" };
    }
  }
}

/// 前端超时兜底：将运行时长超过 maxAgeMs 的 running 工具卡片标记为 interrupted。
/// 后端工具调用可能因事件丢失/执行挂起而永不发送 tool_call_finished，导致卡片永久"运行中"。
/// 无变化时返回原数组引用，避免触发不必要的重渲染。
/** 读取工具调用参数（tool_args 可能是 JSON 字符串或已解析对象）。 */
export function toolArgsObject(item: ToolCallDisplayItem): Record<string, unknown> | null {
  if (typeof item.tool_args === "string") {
    try {
      const parsed = JSON.parse(item.tool_args);
      return parsed && typeof parsed === "object" ? (parsed as Record<string, unknown>) : null;
    } catch {
      return null;
    }
  }
  return item.tool_args && typeof item.tool_args === "object"
    ? (item.tool_args as Record<string, unknown>)
    : null;
}

/**
 * 工具卡片的 intent：模型生成的一句话调用目的（如「查找 main 函数」）。
 *
 * 字段来源：`sinocode-core::convert::ensure_intent_in_schema` 已给**所有**工具
 * （含 MCP 工具）的参数 schema 注入 `intent` 必填字段，所以这里只读工具参数，
 * 不需要新增事件字段或后端改动。
 *
 * 为什么要容错半截 JSON：`tool_call_delta` 阶段卡片里只有逐片累计的参数片段，
 * `JSON.parse` 必然失败；用正则先把 `intent` 字段捞出来，用户在第一眼就能看出
 * 这次调用的目的，而不是只看到「工具名 + 运行中」。
 */
export function toolIntentText(item: ToolCallDisplayItem): string {
  const args = toolArgsObject(item);
  if (args) {
    // 参数已是合法 JSON 对象：以对象的 intent 为准，不去字符串里猜
    const direct = args.intent;
    return typeof direct === "string" ? normalizeIntentText(direct) : "";
  }
  if (typeof item.tool_args === "string") {
    // 走到这里说明 JSON 还没收全（流式片段）：从半截文本里把 intent 捞出来
    const partial = intentFromRawJson(item.tool_args);
    if (partial) return normalizeIntentText(partial);
  }
  return "";
}

/** intent 是一句话：模型偶尔写多行/重复空白，压平避免把卡片撑高。 */
function normalizeIntentText(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

/** 从（可能是半截的）参数 JSON 文本里抓 `intent` 字符串。 */
function intentFromRawJson(raw: string): string {
  // 结束引号优先；抓不到时 `$` 兜底匹配「还没吐完」的片段
  const match = /"intent"\s*:\s*"((?:[^"\\]|\\.)*)(?:"|$)/.exec(raw);
  if (!match) return "";
  const captured = match[1];
  try {
    const parsed: unknown = JSON.parse(`"${captured}"`);
    return typeof parsed === "string" ? parsed : captured;
  } catch {
    // 片段可能停在转义符中间（如 `\"` 尚未成对），按原文近似展示
    return captured
      .replace(/\\[nrt]/g, " ")
      .replace(/\\"/g, '"')
      .replace(/\\\\/g, "\\")
      .replace(/\\$/, "");
  }
}

/**
 * 单次工具调用允许的最长 running 时长。
 *
 * 各工具的差异（子代理批级墙钟 1800s、`run_command` 的 8 小时执行上限）
 * 由展示注册表（`utils/toolRegistry`）提供，此处只负责「未注册则用默认值」。
 */
function staleMaxAgeMsOf(item: ToolCallDisplayItem, defaultMaxAgeMs: number): number {
  return (
    toolRunningTimeoutMs(item.tool_name, toolArgsObject(item), defaultMaxAgeMs) ?? defaultMaxAgeMs
  );
}

type SubagentProgressView = NonNullable<ToolCallDisplayItem["subagentProgress"]>;

/** 工具终态到达后，清掉不再准确的「某子代理正在做 X」动作提示。 */
function clearSubagentAction(item: ToolCallDisplayItem): ToolCallDisplayItem {
  if (!item.subagentProgress?.action) return item;
  return {
    ...item,
    subagentProgress: { ...item.subagentProgress, action: undefined },
  };
}

/**
 * 子代理全部完成时把仍 running 的批次卡片就地收口，并清掉「当前动作」。
 *
 * 后端对异步批次只在整批收尾时发一次 ToolCallFinished；若该事件丢失 / 落在
 * GUI 事件收集窗口之外，卡片会一直停在 running，且 subagent_step 记下的
 * action 从不被清空 —— 看起来就是「三个子代理还在 in-progress」。
 * SubagentProgress 本身已持久化且带 completed/total，足以独立判定终态。
 */
function settleSubagentProgress(
  item: ToolCallDisplayItem,
  entries: SubagentProgressView["entries"],
  completed: number,
  total: number,
  action: SubagentProgressView["action"],
): ToolCallDisplayItem {
  const allDone = total > 0 && completed >= total;
  const allSucceeded = entries.length > 0 && entries.every((e) => e.success);
  return {
    ...item,
    ...(allDone && item.status === "running"
      ? { status: allSucceeded ? ("success" as const) : ("error" as const) }
      : {}),
    subagentProgress: {
      entries,
      completed,
      total,
      action: allDone ? undefined : action,
    },
  };
}

export function markStaleRunningTools(
  items: ChatDisplayItem[],
  maxAgeMs: number
): ChatDisplayItem[] {
  const now = Date.now();
  let changed = false;
  const result = items.map((it) => {
    if (
      it.type === "tool_call" &&
      it.status === "running" &&
      it.startedAt !== undefined &&
      now - it.startedAt > staleMaxAgeMsOf(it, maxAgeMs)
    ) {
      changed = true;
      return { ...it, status: "interrupted" as const };
    }
    return it;
  });
  return changed ? result : items;
}

export function rebuildDisplayItemsFromEvents(
  events: AgentStreamEvent[]
): ChatDisplayItem[] {
  const items: ChatDisplayItem[] = [];
  // 迭代计数器：每5次显示一条
  let iterationCounter = 0;
  // 用数组累积 token/thinking 文本，避免 += 在长会话上的 O(n²) 字符串复制。
  // flush 时一次性 join 为最终字符串。
  let currentBuilder: StreamingBuilder | null = null;
  // 待写入下一条助手消息的真实创建时间（来自 inference_complete 事件的 created_at，后端
  // 由持久化的 InferenceComplete.created_at 透传）。inference_complete 到来时记录，flush 时
  // 优先使用。
  //
  // v1.0.404：历史重放路径**不再用 `new Date()`（=重新打开软件的时刻）兜底**。
  // 旧做法让每个缺失 created_at 的项都带上"重开时刻"，重启后历史消息时间全部变成
  // 打开时间；现在无真实时间时保持 undefined，由 backfillOriginalTimestamps
  // 从持久化 messages 的稳定时间戳兜底（匹配不到则不显示时间，绝不显示重开时刻）。
  let pendingAssistantTs: string | undefined = undefined;
  // 会话范围内是否执行过工具调用：用于把工具调用之后的助手消息判定为「任务完成总结」
  let sawToolCall = false;
  // 记录「工具调用之后流出」的助手消息在 items 中的索引（即任务总结），用于结束时光注 <summary-start>
  let summaryAssistantIdx = -1;
  // 最后一个 user 之后是否出现过 error 终止事件。前端语义里 error 即本轮终止
  // （useAgent 收到 error 立即 isRunning=false），重载时据此把最后一轮标记为
  // 「中断」而非「任务完成」，与实时 finalize 的 interrupted 口径对齐。
  // 手动终止走 <interrupt-start> 内容标记（isInterruptSummaryContent），不依赖此标志。
  let errorAfterLastUser = false;

  const flushAssistant = () => {
    if (!currentBuilder) return;
    const content = currentBuilder.contentParts.join("");
    const reasoning = currentBuilder.reasoningParts.join("");
    const isLikelySummary = !!currentBuilder.likelySummary;
    currentBuilder = null;
    const hasContent = content.trim().length >= 2;
    const hasReasoning = reasoning.trim().length >= 2;
    if (hasContent || hasReasoning) {
      // 无 created_at 时保持 undefined（v1.0.404：历史重放不得用重开时刻兜底）
      const ts = pendingAssistantTs;
      // 已消费，重置以免后续 flush 复用陈旧时间
      pendingAssistantTs = undefined;
      items.push(flushStreamingToItem({ content, reasoning }, ts));
      // 该助手消息出现在工具调用之后 → 它就是任务总结
      if (isLikelySummary) summaryAssistantIdx = items.length - 1;
    }
  };

  for (const event of events) {
    switch (event.type) {
      case "user":
        flushAssistant();
        errorAfterLastUser = false;
        items.push({
          type: "user",
          content: event.content || "",
          images: event.images,
          // v1.0.404：只用后端透传的真实创建时间；旧事件无该字段时保持 undefined，
          // 绝不用 new Date()（=重开时刻）兜底——缺失时间由 backfill 用持久化
          // messages 的稳定时间补齐，补不到则不显示时间。
          timestamp: event.created_at,
        });
        break;
      case "token":
        if (!currentBuilder) {
          currentBuilder = { contentParts: [], reasoningParts: [] };
        }
        if (sawToolCall) currentBuilder.likelySummary = true;
        currentBuilder.contentParts.push(event.content || "");
        break;
      case "thinking":
        if (!currentBuilder) {
          currentBuilder = { contentParts: [], reasoningParts: [] };
        }
        currentBuilder.reasoningParts.push(event.content || "");
        break;
      case "tool_call_started": {
        flushAssistant();
        sawToolCall = true;
        const toolName = event.tool_name || "";
        const callId = event.call_id || "";
        if (toolName === "ask_user") {
          // ask_user 渲染为交互式提问卡片（含选项按钮），不再显示普通工具调用卡片
          const { question, options, kind, placeholder, submissionSchema, timeoutSecs } = parseAskUserArgs(
            (event as any).tool_args ?? (event as any).arguments
          );
          items.push({
            type: "ask_user",
            call_id: callId,
            question,
            options,
            kind,
            placeholder,
            submissionSchema,
            timeoutSecs,
            // 历史重放（/resume 后从事件流重建）不得用 `Date.now()` 重算 deadline：
            // 那会让一个早已超时的问题重新开始倒计时（真实缺陷，2026-11-27 复核发现）。
            // 重放时无法知原始墙钟时刻，故不预设 deadline —— 后台投影会把仍可回答
            // 的问题覆盖成 `continued`（mergePendingQuestions），已 settled 的则由
            // mergePendingQuestions 过滤掉，都不会错误显示倒计时。
            deadlineMs: undefined,
            status: "running",
          });
          break;
        }
        // 与实时路径同口径：按 call_id 去重，避免同名并行工具丢卡（见上）。
        const hasDuplicate = callId
          ? items.some((it) => it.type === "tool_call" && it.call_id === callId)
          : items.some(
              (it) => it.type === "tool_call" && it.tool_name === toolName && it.status === "running"
            );
        if (!hasDuplicate) {
          items.push({
            type: "tool_call",
            call_id: callId,
            tool_name: toolName,
            tool_args: event.tool_args,
            status: "running",
            startedAt: Date.now(),
          });
        }
        break;
      }

      // v1.0.436 P1：子代理完成事件在**重放路径**也必须被消费。
      // 后端自 v1.0.436 起会持久化 SubagentProgress（每子代理一条、量级很小），
      // 若重放路径不处理，重开会话后「哪几个失败、原因是什么」又会消失，
      // 用户依旧只看到一句笼统结论。step 事件仍不落盘，故此处只处理 progress。
      case "subagent_progress": {
        const subName = event.subagent_name || "";
        if (!subName) break;
        // 挂到最近一张 run_subagents_parallel 卡片（不论是否仍 running：
        // 重放时 progress 与 tool_call_finished 顺序可能交错）
        for (let i = items.length - 1; i >= 0; i--) {
          const it = items[i];
          if (it.type !== "tool_call" || it.tool_name !== "run_subagents_parallel") {
            continue;
          }
          const prev = (it as ToolCallDisplayItem).subagentProgress;
          const prevEntries = prev?.entries ?? [];
          const entries = [
            ...prevEntries.filter((e) => e.name !== subName),
            { name: subName, success: event.subagent_success !== false, detail: event.subagent_detail || "" },
          ];
          const total =
            typeof event.subagent_total === "number"
              ? event.subagent_total
              : (prev?.total ?? entries.length);
          const completed =
            typeof event.subagent_completed === "number"
              ? event.subagent_completed
              : entries.length;
          items[i] = settleSubagentProgress(
            it as ToolCallDisplayItem,
            entries,
            completed,
            total,
            prev?.action,
          );
          break;
        }
        break;
      }
      case "tool_call_finished": {
        flushAssistant();
        const callId = event.call_id || "";
        if (event.tool_name === "ask_user") {
          const askIdx = [...items.keys()]
            .reverse()
            .find((i) => {
              const it = items[i];
              return (
                it.type === "ask_user" &&
                (callId ? it.call_id === callId : true)
              );
            });
          if (askIdx !== undefined && items[askIdx].type === "ask_user") {
            // 成功既可能是用户回答，也可能是 timed 超时。真正的「已回答」由
            // ChatPanel 的 answeredAskUserIds 驱动；这里只在失败时标记 error，
            // 否则保留 running 让倒计时/continued 徽标接管，避免超时被误画成已回答。
            if (!event.success) {
              items[askIdx] = {
                ...(items[askIdx] as AskUserDisplayItem),
                status: "error",
              };
            }
          }
          break;
        }
        const lastToolCallIdx = [...items.keys()]
          .reverse()
          .find((i) => {
            const it = items[i];
            return (
              it.type === "tool_call" &&
              (callId
                ? it.call_id === callId
                : it.tool_name === event.tool_name && it.status === "running")
            );
          });
        if (lastToolCallIdx !== undefined) {
          const oldItem = items[lastToolCallIdx] as ToolCallDisplayItem;
          items[lastToolCallIdx] = clearSubagentAction({
            ...oldItem,
            status: event.success ? "success" : "error",
            // 失败时透传后端失败原因；成功时清空
            errorReason: event.success ? undefined : (event.error_message || "").trim() || undefined,
            recoverable: event.success ? undefined : (event.recoverable === true),
            // v1.0.436：重放路径同步回填真实耗时（与实时路径 appendEvents 对齐），
            // 否则重开会话后工具卡片丢失「已用 Ns」。
            durationMs: typeof event.duration_ms === "number" ? event.duration_ms : undefined,
          });
        }
        break;
      }
      case "approval_required":
        flushAssistant();
        items.push({ type: "approval", tools: event.tools || [] });
        break;
      case "permission_required":
        flushAssistant();
        items.push({
          type: "permission",
          tools: (event.tools as unknown as PermissionToolInfo[]) || [],
          id: nextPermissionId(),
        });
        break;
      case "error":
        flushAssistant();
        // 任务终止：将残留的 running 工具卡片标记为 interrupted
        markRunningToolsInterrupted(items);
        // 压缩失败/中止时不留下「正在压缩上下文...」临时行
        clearCompactionProgress(items);
        errorAfterLastUser = true;
        items.push({ type: "error", content: event.content || "未知错误" });
        break;
      case "warning":
        flushAssistant();
        // 「正在压缩上下文...」是纯实时进度行：重放历史时压缩早已结束，
        // 若照原样重放（尤其是进程在压缩中途被杀、没有 compaction 事件收尾的会话），
        // 会在历史末尾留下一条永远「进行中」的假状态，故不入显示项。
        if (!(event.content || "").startsWith(COMPACTION_PROGRESS_PREFIX)) {
          items.push({ type: "warning", content: stripAnsiEscapes(event.content || "") });
        }
        break;
      // R-FIX-2026-10-12：斜杠系统命令的执行结果回执（灰色信息框）。
      // 原与 command_output 等一同「不产生展示项」，导致后端发出的 system 事件
      // （已清空/已保存/已导出/已撤销等）在前端完全不可见。
      case "system":
        flushAssistant();
        if ((event.content || "").trim()) {
          items.push({ type: "system", content: stripAnsiEscapes(event.content || "") });
        }
        break;
      case "session_stats":
        flushAssistant();
        // 格式化会话统计：优先使用已有 content（来自会话历史），否则用结构化字段组装
        {
          const elapsedMs = event.elapsed_duration_ms ?? 0;
          const elapsedStr = formatElapsedSuffix(elapsedMs);
          const statsContent = event.content
            ? event.content.includes("耗时")
              ? event.content
              : `${event.content}${formatElapsedSuffix(elapsedMs)}`
            : `📊 本轮对话：输入${(event.total_input_tokens ?? 0).toLocaleString()} / 输出${(event.total_output_tokens ?? 0).toLocaleString()} tokens${formatCacheSuffix(event.cache_read_input_tokens, event.total_input_tokens)}，估费¥${(event.total_cost_usd ?? 0).toFixed(4)}，${event.tool_call_count ?? 0} 次工具调用、${event.iteration_count ?? 0} 轮迭代${elapsedStr}`;
          items.push({ type: "system", content: statsContent });
        }
        break;
      case "inference_complete": {
        // v1.0.202 修复：仅 `<interrupt-start>`（后端注入的中断总结）触发「保留已读正文」；
        // 正常完成总结（`<summary-start>`）一律用完整 InferenceComplete.content 覆盖，
        // 避免长总结流式 token 丢片导致实时只显示部分且未格式化（详见 appendEvents 同分支）。
        const content = event.content || "";
        pendingAssistantTs = event.created_at;
        const pendingReasoning: string[] = currentBuilder?.reasoningParts ?? [];
        if (content.trim().length >= 2) {
          const hasPending = !!currentBuilder && currentBuilder.contentParts.join("").trim().length > 0;
          const pendingBody = hasPending ? currentBuilder!.contentParts.join("").trim() : "";
          const isInterruptSummary = content.trimStart().startsWith("<interrupt-start>");
          const pendingIsInterrupt = pendingBody.trimStart().startsWith("<interrupt-start>");
          // 仅当有残留 token 且 InferenceComplete 是中断总结时才保留 token 累积
          const keepPending = hasPending && isInterruptSummary && !pendingIsInterrupt;
          if (!keepPending) {
            // 流式正文已因中途事件提前 flush 成上一条 assistant：用权威正文就地
            // 合并回该条（保留已累积的思考），避免同一轮正文重复渲染。
            const mergeIdx = hasPending
              ? -1
              : findStreamFlushAssistantIdx(items, content);
            if (mergeIdx >= 0) {
              const last = items[mergeIdx] as Extract<ChatDisplayItem, { type: "assistant" }>;
              const pendingReasoningStr = pendingReasoning.join("");
              const mergedReasoning = `${last.reasoning ?? ""}${pendingReasoningStr}`;
              items[mergeIdx] = {
                ...last,
                content,
                ...(mergedReasoning.trim().length > 0 ? { reasoning: mergedReasoning } : {}),
                timestamp: pendingAssistantTs ?? last.timestamp,
              };
              if (sawToolCall) summaryAssistantIdx = mergeIdx;
              pendingAssistantTs = undefined;
              currentBuilder = null;
              break;
            }
            currentBuilder = {
              contentParts: [content],
              reasoningParts: pendingReasoning,
              likelySummary: sawToolCall ? true : undefined,
            };
          }
          // hasPending && isInterruptSummary → 保留 token 累积不变
        }
        flushAssistant();
        break;
      }
      // 以下事件类型不产生显示项（避免与 token/thinking 流式内容重复）
      case "command_output":
      case "plan_generated":
      case "plan_approved":
      case "plan_rejected":
      case "review_started":
      case "review_completed":
      case "simplify_started":
      case "simplify_completed":
        flushAssistant();
        break;
      case "review_summary": {
        flushAssistant();
        const reviewMd = (event.markdown || "").trim();
        if (reviewMd) {
          items.push({ type: "review_summary", body: reviewMd });
        }
        break;
      }
      case "compaction":
        // 压缩摘要独立卡片：把压缩前进展以可折叠方式告知用户，
        // 避免"压缩后任务无端中断/不可见"
        flushAssistant();
        pushCompactionItem(items, event);
        break;
      case "iteration_progress":
        flushAssistant();
        iterationCounter++;
        if (iterationCounter % 5 === 0) {
          items.push({
            type: "iteration_progress",
            content: event.content || `迭代 ${event.current}/${event.max}`,
            current: event.current ?? 0,
            max: event.max ?? 50,
          });
        }
        break;
      case "inference_start":
        // 推理开始事件：仅用于状态指示，不产生显示项
        break;
      case "done":
        // 任务完成：将残留的 running 工具卡片标记为 interrupted
        flushAssistant();
        markRunningToolsInterrupted(items);
        // 本轮结束：压缩若未以 compaction 事件收尾（失败/取消），临时行不能留到下次打开
        clearCompactionProgress(items);
        // v1.0.315：无工具调用的纯问答直接加卡片（保持原行为）；
        // 有工具调用的任务先检查是否真的终态（避免选择性完成误报）
        if (!items.some((item) => item.type === "task_summary")) {
          // 判断是否有工具调用（简化版：items 中是否出现过 tool_call 卡片）
          const hadToolCalls = items.some((i) => i.type === "tool_call");
          let shouldAddCard = true; // 无工具调用默认加
          if (hadToolCalls) {
            // 有工具调用才需要检查终态（v1.0.322：仅当前任务段内的 user 编号）
            const allUserTexts = currentTaskUserTexts(items);
            const lastAssistantIdx = [...items.keys()]
              .reverse()
              .find((i) => items[i].type === "assistant");
            if (lastAssistantIdx !== undefined) {
              const last = items[lastAssistantIdx];
              if (last.type === "assistant") {
                const partial = isPartialCompletionClaim(last.content, allUserTexts);
                const terminal = isTerminalCompletionContent(last.content);
                // error 终止后即使补发 done 也不加「任务完成」卡片（异常终止不是完成）
                shouldAddCard = terminal && !partial && !errorAfterLastUser;
              }
            }
          }
          if (shouldAddCard) {
            items.push({ type: "task_summary", id: getTaskSummaryId() });
          }
        }
        break;
      default:
        break;
    }
  }

  flushAssistant();

  // ── 重载路径的 <summary-start> 标志 ──
  // 会话重载（rebuild）时，为「工具调用之后流出」的那条助手消息补上标志，从而使历史总结
  // 也能仅凭该确定性标志被识别为「任务完成总结」，而不依赖标题开头或模型是否真的输出了标志。
  // 仅标记真正出现在工具调用之后的助手消息（summaryAssistantIdx），避免把工具调用前的中间
  // 陈述误判为总结；模型已输出该标志时不再重复注入。
  // v1.0.315：同时检查「选择性完成」门控。
  if (summaryAssistantIdx !== -1) {
    const last = items[summaryAssistantIdx];
    // v1.0.313：仅「真正的收尾总结」标记为任务完成；阶段性小结（仍要继续动手）不注入标记、不判完成。
    const terminal =
      last.type === "assistant" && isTerminalCompletionContent(last.content);
    // v1.0.315：选择性完成检查（v1.0.322：仅当前任务段内的 user 编号）
    const allUserTexts = currentTaskUserTexts(items);
    const isPartial = last.type === "assistant" && isPartialCompletionClaim(last.content, allUserTexts);
    const actuallyTerminal = terminal && !isPartial;
    const shouldInject =
      actuallyTerminal &&
      !errorAfterLastUser &&
      !last.content.trimStart().startsWith("<summary-start>") &&
      !last.content.trimStart().startsWith("<interrupt-start>");
    // 只有真正的终态总结才标记 isTurnFinal 并注入 <summary-start>；
    // 以 error 终止的最后一轮不判完成（下方统一打 turnInterrupted）
    if (actuallyTerminal && !errorAfterLastUser) {
      items[summaryAssistantIdx] = {
        ...last,
        isTurnFinal: true,
        ...(shouldInject ? { content: `<summary-start>\n${last.content}` } : {}),
      };
    }
  }

  // ── 重载路径的「中断」标记 ──
  // 最后一轮以 error 事件收尾（异常终止）→ 给最后一条助手消息打 turnInterrupted：
  // 若模型中断前已自行输出 <summary-start>（摘要流到一半断掉），渲染层显示
  // 「⚠ 任务已中断」卡片而非「✅ 任务完成」；无 summary 标志时按普通文本渲染，
  // 错误详情由 error 条目本身承担。
  if (errorAfterLastUser) {
    const lastAssistantIdx = [...items.keys()].reverse().find((i) => items[i].type === "assistant");
    if (lastAssistantIdx !== undefined) {
      const last = items[lastAssistantIdx];
      if (last.type === "assistant") {
        items[lastAssistantIdx] = { ...last, turnInterrupted: true };
      }
    }
  }

  // 确保 task_summary 始终在末尾
  const items2 = items.filter((item) => {
    if (item.type === "user") {
      // 用户消息只要正文非空（如 "?" / "1"）或带图片就必须保留：既保证重开会话后
      // 消息不凭空消失，也保证它作为跨轮合并的边界项（见 findStreamFlushAssistantIdx）。
      return item.content.trim().length >= 1 || (item.images?.length ?? 0) > 0;
    }
    if (item.type === "system" || item.type === "error" || item.type === "warning") {
      return item.content.trim().length >= 2;
    }
    if (item.type === "assistant") {
      return item.content.trim().length >= 2 || (item.reasoning?.trim().length ?? 0) >= 2;
    }
    return true;
  });
  const summaryIdx = items2.findIndex(item => item.type === "task_summary");
  if (summaryIdx !== -1 && summaryIdx !== items2.length - 1) {
    const [summary] = items2.splice(summaryIdx, 1);
    items2.push(summary);
  }

  // 盖戳放在过滤/重排之后：_id 必须与最终渲染下标一致
  return stampStableIds(items2);
}

/// 流式助手消息的中间状态：content 为正文，reasoning 为思考过程
/// likelySummary：仅用于流式阶段，表示当前这条正文消息出现在工具调用之后
/// （即多步骤任务接近尾声、正在输出任务总结）。此时前端显示「正在生成任务完成总结…」
/// 动画而非原始 Markdown；run 结束时由 done 分支为最终条目补上 `<summary-start>` 标志。
export type StreamingAssistant = {
  content: string;
  reasoning: string;
  likelySummary?: boolean;
};

/// 流式累积的内部构造器：用数组收集 token/thinking 片段，
/// 避免对逐渐增长的字符串反复 += 触发 O(n²) 复制。flush 时一次性 join。
type StreamingBuilder = {
  contentParts: string[];
  reasoningParts: string[];
  likelySummary?: boolean;
};

/// 流式思考内容的最大累积长度（字符）。超长思考（模型"无限思考"死循环）
/// 会让 reasoning 字符串无限增长，导致 join/渲染/内存全部失控。
/// 超出部分丢弃最旧内容，仅保留最近一段，保证 UI 始终可响应。
const MAX_REASONING_CHARS = 200_000;

/// 将构造器归一化为 StreamingAssistant（join 数组为字符串，并截断超长思考）
function builderToStreaming(b: StreamingBuilder): StreamingAssistant {
  let reasoning = b.reasoningParts.join("");
  if (reasoning.length > MAX_REASONING_CHARS) {
    reasoning = reasoning.slice(-MAX_REASONING_CHARS);
  }
  return {
    content: b.contentParts.join(""),
    reasoning,
    likelySummary: b.likelySummary,
  };
}

/// 将 StreamingAssistant 转回构造器（用于 appendEvents 接续上一次的累积）
function streamingToBuilder(s: StreamingAssistant): StreamingBuilder {
  return {
    contentParts: s.content.length > 0 ? [s.content] : [],
    reasoningParts: s.reasoning.length > 0 ? [s.reasoning] : [],
    likelySummary: s.likelySummary,
  };
}

/// 将流式中间态归一化为 ChatDisplayItem（reasoning 为空时不携带该字段）
/// timestamp 为该条助手消息的完成时间（由调用方传入，通常为 flush 时刻）
export function flushStreamingToItem(
  streaming: StreamingAssistant,
  timestamp?: string
): Extract<ChatDisplayItem, { type: "assistant" }> {
  const { content, reasoning } = streaming;
  return reasoning.trim().length > 0
    ? { type: "assistant", content, reasoning, timestamp }
    : { type: "assistant", content, timestamp };
}

/// 本轮流式正文是否已被提前 flush 成上一条 assistant（内容是权威正文的前缀/全等）。
///
/// 背景：core 在 `Token` 流结束与 `InferenceComplete` 之间会发
/// `StateChanged(Inferring → Deciding)`（以及推理中途的 warning）。旧实现
/// 在这些「无展示项」事件上调用 flushStreaming/flushAssistant，把累积正文
/// 提前落成一条 assistant；随后 `inference_complete` 携带完整正文再推一条
/// → 同一段非思考正文渲染两遍（GUI 实测截图 08:35 两份同文气泡）。
/// 命中时把权威完整正文就地合并回上一条，不再新增第二条。
function isStreamFlushOf(prevContent: string, fullContent: string): boolean {
  const prev = (prevContent || "").trim();
  const full = (fullContent || "").trim();
  if (!prev || !full) return false;
  return full === prev || full.startsWith(prev);
}

/// 找到「本轮流式正文被提前 flush 出来的那条 assistant」下标（可跨 warning/system
/// 这类无正文项），找不到返回 -1。一旦中间出现新的对话/工具项就视为不是同一轮。
function findStreamFlushAssistantIdx(
  items: ChatDisplayItem[],
  fullContent: string
): number {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it.type === "assistant") {
      return isStreamFlushOf(it.content, fullContent) ? i : -1;
    }
    if (it.type === "warning" || it.type === "system") continue;
    return -1;
  }
  return -1;
}

/// 增量追加事件到 displayItems（避免全量 rebuild 的 O(n²)）
/// fallbackStats：session_stats 事件缺失时，由 done 事件兜底构造统计行（数据来自 useAgent 状态）
export function appendEvents(
  items: ChatDisplayItem[],
  streaming: StreamingAssistant | null,
  toolIdx: Map<string, number>,
  newEvents: AgentStreamEvent[],
  fallbackStats?: {
    total_input_tokens: number;
    total_output_tokens: number;
    cache_read_input_tokens?: number;
    total_cost_usd: number;
    tool_call_count: number;
    iteration_count: number;
    elapsed_duration_ms?: number;
  },
  /** 回放历史时不重算 ask_user 倒计时（与 rebuildDisplayItemsFromEvents 一致） */
  replayMode = false
): { items: ChatDisplayItem[]; streaming: StreamingAssistant | null } {
  const newItems = items.slice();
  // 内部用 builder（数组）累积，避免长会话流式时 += 的 O(n²) 复制。
  let currentBuilder: StreamingBuilder | null = streaming
    ? streamingToBuilder(streaming)
    : null;

  const flushStreaming = () => {
    if (!currentBuilder) return;
    const s = builderToStreaming(currentBuilder);
    const hasContent = s.content.trim().length >= 2;
    const hasReasoning = s.reasoning.trim().length >= 2;
    if (hasContent || hasReasoning) {
      newItems.push(flushStreamingToItem(s, new Date().toISOString()));
    }
    currentBuilder = null;
  };

  // 本轮是否执行过工具调用：用于在 run 结束时把最后一个助手消息判定为「任务完成总结」。
  // 只有执行过工具调用的多步骤任务，其结尾消息才应视为任务总结；纯问答不予标记。
  // v1.0.202 修复：sawToolCall 由「每批从 false 重置」改为「从历史显示项推断」——
  // 流式 token 与工具调用事件常落在不同的 rAF 批次里，若每批都重置为 false，总结
  // 正文流式时就无法标记为 likelySummary，实时渲染会把总结当普通正文以纯文本（未格式化、
  // 且可能因令牌被 try_send 丢弃而不完整）显示。合并到已有工具调用之后即可跨批次持久。
  const lastUserIdx0 = [...newItems.keys()].reverse().find((i) => newItems[i].type === "user");
  let sawToolCall = newItems.some(
    (item, i) => item.type === "tool_call" && (lastUserIdx0 === undefined || i > lastUserIdx0)
  );

  for (const event of newEvents) {
    switch (event.type) {
      case "user":
        flushStreaming();
        if ((event.content || "").trim().length >= 1 || (event.images?.length ?? 0) > 0) {
          // R-插话-004：插话已由前端乐观渲染为无 timestamp 的 user 气泡；
          // 注入点 emit 的 User 事件是"回执"，应就地回填时间戳合并为一条，
          // 而非新增气泡。判定：存在无 timestamp 且正文一致的 user 项即合并
          // （乐观气泡可能已被后续 tool/assistant 项埋住，须全列表扫描、从后往前匹配）。
          const c = (event.content || "").trim();
          let merged = false;
          for (let i = newItems.length - 1; i >= 0; i--) {
            const it = newItems[i];
            if (it.type === "user" && !it.timestamp && it.content.trim() === c) {
              newItems[i] = {
                ...it,
                timestamp: event.created_at ?? new Date().toISOString(),
              };
              merged = true;
              break;
            }
          }
          if (!merged) {
            newItems.push({
              type: "user",
              content: event.content || "",
              images: event.images,
              timestamp: event.created_at ?? new Date().toISOString(),
            });
          }
        }
        break;
      case "token":
        if (!currentBuilder) currentBuilder = { contentParts: [], reasoningParts: [] };
        // 正文在工具调用之后到来 → 判定为正在生成任务总结，流式阶段据此显示总结动画
        if (sawToolCall) currentBuilder.likelySummary = true;
        currentBuilder.contentParts.push(event.content || "");
        break;
      case "thinking":
        if (!currentBuilder) currentBuilder = { contentParts: [], reasoningParts: [] };
        currentBuilder.reasoningParts.push(event.content || "");
        break;
      // v1.0.433：并行子代理运行期进度。后端在整批 run_subagents_parallel 结束前
      // 不发 tool_call_finished，GUI 侧那张卡片会长时间停在「运行中...」。
      // 这里把 subagent_progress（某子代理完成）/ subagent_step（某子代理当前动作）
      // 直接挂载到「run_subagents_parallel」这张仍为 running 的卡片内部，不新增显示项。
      case "subagent_progress":
      case "subagent_step": {
        const subName = event.subagent_name || "";
        if (!subName) break;
        const subCompleted = event.subagent_completed;
        const subTotal = event.subagent_total;
        const subDetail = event.subagent_detail || "";
        const subAction = event.subagent_action || "";
        for (let i = newItems.length - 1; i >= 0; i--) {
          const it = newItems[i];
          if (
            it.type !== "tool_call" ||
            it.tool_name !== "run_subagents_parallel" ||
            it.status !== "running"
          ) {
            continue;
          }
          const prev = (it as ToolCallDisplayItem).subagentProgress;
          // 「已完成」按子代理名去重（后到的覆盖先到的），避免同一子代理重复上报时列表膨胀；
          // step 事件只更新当前动作，不往已完成里塞条目。
          const prevEntries = prev?.entries ?? [];
          const entries =
            event.type === "subagent_progress"
              ? [
                  ...prevEntries.filter((e) => e.name !== subName),
                  { name: subName, success: event.subagent_success !== false, detail: subDetail },
                ].slice(-30)
              : prevEntries;
          const completed =
            typeof subCompleted === "number" ? subCompleted : (prev?.completed ?? 0);
          const total =
            typeof subTotal === "number" ? subTotal : (prev?.total ?? (entries.length || 1));
          newItems[i] = settleSubagentProgress(
            it as ToolCallDisplayItem,
            entries,
            completed,
            total,
            subAction ? { name: subName, action: subAction } : prev?.action,
          );
          break;
        }
        break;
      }
      // 流式工具参数预览（GUI 开启 emit_tool_call_delta）：模型还没吐完参数就先建
      // 一张「调用中」卡片，参数按片段追加。**只拼接不解析**——ZCode 的事故记录
      // （docs/performance/streaming-tool-input-backpressure.md）指出每个 delta 上
      // 重解析累计 JSON 是 O(n²)；这里等 tool_call_started 的权威完整参数到达才解析。
      case "tool_call_delta": {
        const di = event.index;
        if (typeof di !== "number") break;
        const frag = event.arguments || "";
        const deltaName = event.name || "";
        let target = -1;
        for (let i = newItems.length - 1; i >= 0; i--) {
          const it = newItems[i];
          if (it.type === "tool_call" && it.streamIndex === di && it.status === "running") {
            target = i;
            break;
          }
        }
        if (target < 0) {
          newItems.push({
            type: "tool_call",
            call_id: event.id || `delta-${di}`,
            tool_name: deltaName,
            tool_args: frag,
            status: "running",
            startedAt: Date.now(),
            streamIndex: di,
            streamingArgs: true,
          });
        } else {
          const it = newItems[target] as ToolCallDisplayItem;
          const prevArgs = typeof it.tool_args === "string" ? it.tool_args : "";
          newItems[target] = {
            ...it,
            call_id: event.id || it.call_id,
            tool_name: deltaName || it.tool_name,
            tool_args: prevArgs + frag,
            streamingArgs: true,
          };
        }
        break;
      }
      case "tool_call_started": {
        flushStreaming();
        sawToolCall = true;
        const toolName = event.tool_name || "";
        const callId = event.call_id || "";
        // 流式预览卡已存在（tool_call_delta 比 started 先到）：就地升级为权威参数，
        // 不新增第二张卡。先按 call_id 精确匹配（首片 delta 通常已带 id），
        // 匹配不到再按 tool_name 兜底。
        let previewIdx = -1;
        for (let i = newItems.length - 1; i >= 0; i--) {
          const it = newItems[i];
          if (it.type !== "tool_call" || it.streamingArgs !== true) continue;
          if (callId && it.call_id === callId) {
            previewIdx = i;
            break;
          }
        }
        if (previewIdx < 0) {
          for (let i = newItems.length - 1; i >= 0; i--) {
            const it = newItems[i];
            if (
              it.type === "tool_call" &&
              it.streamingArgs === true &&
              (!it.tool_name || it.tool_name === toolName)
            ) {
              previewIdx = i;
              break;
            }
          }
        }
        if (toolName === "ask_user") {
          // ask_user 渲染为交互式提问卡片（含选项按钮），不再显示普通工具调用卡片
          const { question, options, kind, placeholder, submissionSchema, timeoutSecs } = parseAskUserArgs(
            (event as any).tool_args ?? (event as any).arguments
          );
          if (previewIdx >= 0) {
            // ask_user 也复用预览卡位置（避免 splice 打乱后续索引）
            newItems[previewIdx] = {
              type: "ask_user",
              call_id: callId,
              question,
              options,
              kind,
              placeholder,
              submissionSchema,
              timeoutSecs,
              deadlineMs: !replayMode && timeoutSecs && timeoutSecs > 0 ? Date.now() + timeoutSecs * 1000 : undefined,
              status: "running",
            };
            toolIdx.set(callId, previewIdx);
          } else {
            toolIdx.set(callId, newItems.length);
            newItems.push({
              type: "ask_user",
              call_id: callId,
              question,
              options,
              kind,
              placeholder,
              submissionSchema,
              timeoutSecs,
              deadlineMs: !replayMode && timeoutSecs && timeoutSecs > 0 ? Date.now() + timeoutSecs * 1000 : undefined,
              status: "running",
            });
          }
          break;
        }
        if (previewIdx >= 0) {
          const it = newItems[previewIdx] as ToolCallDisplayItem;
          newItems[previewIdx] = {
            ...it,
            call_id: callId || it.call_id,
            tool_name: toolName || it.tool_name,
            // 权威完整参数覆盖流式拼接值（后者可能是半截 JSON）
            tool_args: event.tool_args,
            status: "running",
            streamingArgs: undefined,
            streamIndex: undefined,
          };
          toolIdx.set(callId, previewIdx);
          break;
        }
        // 去重按 call_id 而非 tool_name：同名工具并行调用各有独立 call_id，
        // 按 name 去重会丢掉第二张卡，其 finished 经 name 回退串到第一张卡。
        // call_id 为空时退回 name+running 去重（流式重发兜底）。
        const hasDuplicate = callId
          ? newItems.some((it) => it.type === "tool_call" && it.call_id === callId)
          : newItems.some(
              (it) => it.type === "tool_call" && it.tool_name === toolName && it.status === "running"
            );
        if (!hasDuplicate) {
          toolIdx.set(callId, newItems.length);
          newItems.push({
            type: "tool_call",
            call_id: callId,
            tool_name: toolName,
            tool_args: event.tool_args,
            status: "running",
            startedAt: Date.now(),
          });
        }
        break;
      }
      case "tool_call_finished": {
        flushStreaming();
        const finishedCallId = event.call_id || "";
        if (event.tool_name === "ask_user") {
          const idx = toolIdx.get(finishedCallId);
          if (idx !== undefined && newItems[idx]?.type === "ask_user") {
            if (!event.success) {
              newItems[idx] = {
                ...(newItems[idx] as AskUserDisplayItem),
                status: "error",
              };
            }
          } else {
            for (let i = newItems.length - 1; i >= 0; i--) {
              const item = newItems[i];
              if (item.type === "ask_user" && item.status === "running" && !event.success) {
                newItems[i] = { ...item, status: "error" };
                break;
              }
            }
          }
          break;
        }
        const idx = toolIdx.get(finishedCallId);
        const indexedItem = idx !== undefined ? newItems[idx] : undefined;
        // 除 type 外还须校验 call_id：splice 移位后 toolIdx 可能指向别的卡片，
        // 只查 type 会把结果挂到错误的工具卡上。
        if (
          idx !== undefined &&
          indexedItem?.type === "tool_call" &&
          (indexedItem as ToolCallDisplayItem).call_id === finishedCallId
        ) {
          newItems[idx] = clearSubagentAction({
            ...newItems[idx],
            status: event.success ? "success" : "error",
            errorReason: event.success ? undefined : (event.error_message || "").trim() || undefined,
            recoverable: event.success ? undefined : (event.recoverable === true),
            // v1.0.436：回填真实耗时，让「已用 Ns」在工具结束后按权威值冻结
            durationMs: typeof event.duration_ms === "number" ? event.duration_ms : undefined,
          } as ToolCallDisplayItem);
        } else {
          for (let i = newItems.length - 1; i >= 0; i--) {
            const item = newItems[i];
            if (
              item.type === "tool_call" &&
              item.tool_name === event.tool_name &&
              item.status === "running"
            ) {
              newItems[i] = clearSubagentAction({
                ...item,
                status: event.success ? "success" : "error",
                errorReason: event.success ? undefined : (event.error_message || "").trim() || undefined,
                recoverable: event.success ? undefined : (event.recoverable === true),
                // v1.0.436：回填真实耗时
                durationMs: typeof event.duration_ms === "number" ? event.duration_ms : undefined,
              });
              break;
            }
          }
        }
        break;
      }
      case "approval_required":
        flushStreaming();
        newItems.push({ type: "approval", tools: event.tools || [] });
        break;
      case "permission_required": {
        flushStreaming();
        const permTools = (event.tools as unknown as PermissionToolInfo[]) || [];
        newItems.push({ type: "permission", tools: permTools, id: nextPermissionId() });
        break;
      }
      case "error":
        flushStreaming();
        clearCompactionProgress(newItems);
        const errorContent = event.content || "未知错误";
        if (errorContent.trim().length >= 2) {
          newItems.push({ type: "error", content: errorContent });
        }
        break;
      case "warning":
        flushStreaming();
        const warningContent = stripAnsiEscapes(event.content || "");
        if (warningContent.trim().length >= 2) {
          // 压缩进度是单实例状态行：重复的「正在压缩上下文...」先去重再追加，
          // 避免连续压缩在列表里堆出多行同样的提示。
          if (warningContent.startsWith(COMPACTION_PROGRESS_PREFIX)) {
            clearCompactionProgress(newItems);
          }
          newItems.push({ type: "warning", content: warningContent });
        }
        break;
      // R-FIX-2026-10-12：重放路径与实时路径一致——system 事件产生灰色信息框
      case "system":
        flushStreaming();
        const systemContent = stripAnsiEscapes(event.content || "");
        if (systemContent.trim().length >= 2) {
          newItems.push({ type: "system", content: systemContent });
        }
        break;
      case "done":
        flushStreaming();
        clearCompactionProgress(newItems);
        // ── 完善 <summary-start> 标志功能 ──
        // 任务完成总结在 run 结束时才可确定（即最后一个助手消息）。判断依据：
        // 1) 最后一个 user 消息之后是否出现过工具调用（跨批次持久——工具调用可能发生在
        //    更早的事件批次中，不能依赖本批的 sawToolCall；多轮会话中纯问答轮次不受影响）；
        // 2) 找到最后一个 assistant 消息（session_stats 等事件已在 items 末尾插入统计行，
        //    不能假设最后一个 assistant 就是 items 的最后一项）。
        // 模型本身已输出 <summary-start> 时不再重复注入。
        //
        // v1.0.315 新增：同时检查「选择性完成」门控——如果用户给了大量编号任务清单，
        // 但总结只覆盖了很小一部分，不判为终态。
        {
          const lastUserIdx = [...newItems.keys()]
            .reverse()
            .find((i) => newItems[i].type === "user");
          const hadToolCalls = newItems.some(
            (item, i) => item.type === "tool_call" && (lastUserIdx === undefined || i > lastUserIdx)
          );
          // v1.0.322：仅收集当前任务段内的 user 文本（排除上个任务的编号清单）
          const allUserTexts = currentTaskUserTexts(newItems);
          let actuallyTerminal = false;
          let isPartial = false;
          if (hadToolCalls) {
            const lastAssistantIdx = [...newItems.keys()]
              .reverse()
              .find((i) => newItems[i].type === "assistant");
            if (lastAssistantIdx !== undefined) {
              const last = newItems[lastAssistantIdx];
              if (last.type === "assistant") {
                // v1.0.313：只把「真正的收尾总结」标记为 isTurnFinal（渲染「任务完成」标题的开关）；
                // 阶段性小结（仍要继续动手）不注入 <summary-start>、不打标，按普通文本展示，避免误报。
                const terminal = isTerminalCompletionContent(last.content);
                // v1.0.315 新增门控：选择性完成检查
                isPartial = isPartialCompletionClaim(last.content, allUserTexts);
                actuallyTerminal = terminal && !isPartial;
                const shouldInject =
                  actuallyTerminal &&
                  !last.content.trimStart().startsWith("<summary-start>") &&
                  !last.content.trimStart().startsWith("<interrupt-start>");
                if (actuallyTerminal) {
                  newItems[lastAssistantIdx] = {
                    ...last,
                    // 标记为真正的收尾总结（done 分支才设置，避免渲染期竞态误判）
                    isTurnFinal: true,
                    ...(shouldInject ? { content: `<summary-start>\n${last.content}` } : {}),
                  };
                } else if (isPartial) {
                  // v1.0.315：选择性完成——追加中性提示，但不注入 summary 标记、不打 isTurnFinal
                  const hint =
                    "\n\n> ⚠️ 检测到您的原始任务清单中有编号项未在本次总结中提及，部分任务可能尚未完成。";
                  if (!last.content.includes(hint.trim())) {
                    newItems[lastAssistantIdx] = {
                      ...last,
                      content: last.content + hint,
                    };
                  }
                }
              }
            }
          }
          // 任务完成时插入任务总结卡片（去重）
          // v1.0.315：有工具调用的任务才需要终态门控；纯问答无工具调用直接添加（保持原行为）
          if (
            !newItems.some((item) => item.type === "task_summary") &&
            (!hadToolCalls || actuallyTerminal)
          ) {
            newItems.push({ type: "task_summary", id: getTaskSummaryId() });
          }
        }
        // 兜底：若本轮任务未收到 session_stats 事件（异常/竞态），用 useAgent 状态补一条统计行，
        // 保证任务完成后统计信息始终可见。仅当最后一个 user 消息之后没有任何 📊 统计行时补全。
        if (fallbackStats) {
          const lastUserIdx = [...newItems.keys()]
            .reverse()
            .find((i) => newItems[i].type === "user");
          const hasStatsAfterUser = newItems.some(
            (item, i) =>
              item.type === "system" &&
              (item.content || "").startsWith("📊") &&
              (lastUserIdx === undefined || i > lastUserIdx)
          );
          if (!hasStatsAfterUser) {
            const elapsedStr = formatElapsedSuffix(fallbackStats.elapsed_duration_ms);
            newItems.push({
              type: "system",
              content: `📊 本轮对话：输入${(fallbackStats.total_input_tokens ?? 0).toLocaleString()} / 输出${(fallbackStats.total_output_tokens ?? 0).toLocaleString()} tokens${formatCacheSuffix(fallbackStats.cache_read_input_tokens, fallbackStats.total_input_tokens)}，估费¥${(fallbackStats.total_cost_usd ?? 0).toFixed(4)}，${fallbackStats.tool_call_count ?? 0} 次工具调用、${fallbackStats.iteration_count ?? 0} 轮迭代${elapsedStr}`,
            });
          }
        }
        break;
      case "session_stats":
        flushStreaming();
        // 格式化会话统计：优先使用已有 content（来自会话历史），否则用结构化字段组装
        {
          const elapsedMs = event.elapsed_duration_ms ?? 0;
          const elapsedStr = formatElapsedSuffix(elapsedMs);
          const statsContent = event.content
            ? event.content.includes("耗时")
              ? event.content
              : `${event.content}${formatElapsedSuffix(elapsedMs)}`
            : `📊 本轮对话：输入${(event.total_input_tokens ?? 0).toLocaleString()} / 输出${(event.total_output_tokens ?? 0).toLocaleString()} tokens${formatCacheSuffix(event.cache_read_input_tokens, event.total_input_tokens)}，估费¥${(event.total_cost_usd ?? 0).toFixed(4)}，${event.tool_call_count ?? 0} 次工具调用、${event.iteration_count ?? 0} 轮迭代${elapsedStr}`;
          if (statsContent.trim().length >= 2) {
            newItems.push({ type: "system", content: statsContent });
          }
        }
        break;
      // 以下事件类型不产生显示项（避免与 token/thinking 流式内容重复）
      // 注意：`state_changed` 是纯阶段信号（core 在 Token 流结束与
      // InferenceComplete 之间必发 Inferring→Deciding），**不能 flush**——
      // 否则把同一轮正文提前落成一条 assistant，随后 inference_complete
      // 又推一条，正文重复渲染两遍（见 isStreamFlushOf）。
      case "command_output":
      case "plan_generated":
      case "plan_approved":
      case "plan_rejected":
      case "review_started":
      case "review_completed":
      case "simplify_started":
      case "simplify_completed":
        flushStreaming();
        break;
      case "review_summary": {
        flushStreaming();
        const reviewMd = (event.markdown || "").trim();
        if (reviewMd) {
          newItems.push({ type: "review_summary", body: reviewMd });
        }
        break;
      }
      case "compaction":
        flushStreaming();
        pushCompactionItem(newItems, event);
        break;
      case "inference_complete": {
        // v1.0.202 修复：正常完成总结（`<summary-start>`）与中断总结（`<interrupt-start>`）
        // 必须区分对待。
        //
        // 此前把两者混为一谈：当模型输出正常任务完成总结（内容以 `<summary-start>` 开头，
        // 或前面带引导语再紧跟 `<summary-start>`）时，若 streaming buffer 仍有残留正文，
        // keepPending 会被误判为 true，从而「保留」token 累积而不是用 InferenceComplete.content
        // 权威完整正文覆盖。长总结流式期间后端 Token 事件走 try_send，通道繁忙时可能丢片，
        // 导致 buffer 不完整——实时渲染因此只显示总结的一部分且未格式化；重开会话从完整
        // 消息重建时才正常。故仅对真正的中断场景（内容以 `<interrupt-start>` 开头）保留
        // 用户已看到的正文；正常完成总结一律用完整正文覆盖。
        const content = event.content || "";
        if (content.trim().length >= 2) {
          if (!currentBuilder) currentBuilder = { contentParts: [], reasoningParts: [] };
          const hasPending = currentBuilder.contentParts.join("").trim().length > 0;
          const pendingBody = hasPending ? currentBuilder.contentParts.join("").trim() : "";
          const isInterruptSummary = content.trimStart().startsWith("<interrupt-start>");
          const pendingIsInterrupt = pendingBody.trimStart().startsWith("<interrupt-start>");
          const keepPending = hasPending && isInterruptSummary && !pendingIsInterrupt;
          if (!keepPending) {
            // 流式正文已因中途事件（warning 等）提前 flush 成上一条 assistant：
            // 把权威完整正文就地合并回该条，不新增第二条（防同轮正文重复渲染）。
            const mergeIdx = hasPending
              ? -1
              : findStreamFlushAssistantIdx(newItems, content);
            const pendingReasoning = currentBuilder.reasoningParts.join("");
            if (mergeIdx >= 0) {
              const last = newItems[mergeIdx] as Extract<ChatDisplayItem, { type: "assistant" }>;
              const mergedReasoning = `${last.reasoning ?? ""}${pendingReasoning}`;
              newItems[mergeIdx] = {
                ...last,
                content,
                ...(mergedReasoning.trim().length > 0 ? { reasoning: mergedReasoning } : {}),
                // 与 rebuildDisplayItemsFromEvents 同口径：合并后用权威事件时间戳
                timestamp: event.created_at ?? last.timestamp,
              };
              currentBuilder = null;
              break;
            }
            if (sawToolCall) currentBuilder.likelySummary = true;
            currentBuilder.contentParts = [content];
          }
        }
        flushStreaming();
        break;
      }
      case "iteration_progress":
        flushStreaming();
        // appendEvents 中迭代事件单独处理（每5次显示一次的逻辑在独立计数器中处理）
        break;
    }
  }

  // 确保 task_summary 始终在末尾：如果存在 task_summary 且不在最后，将其移到末尾
  const summaryIdx = newItems.findIndex(item => item.type === "task_summary");
  if (summaryIdx !== -1 && summaryIdx !== newItems.length - 1) {
    const [summary] = newItems.splice(summaryIdx, 1);
    newItems.push(summary);
  }

  // 盖戳放在 summary 移动之后：旧项保留原 _id，仅为本批新增项续号
  return { items: stampStableIds(newItems), streaming: currentBuilder ? builderToStreaming(currentBuilder) : null };
}

/**
 * 判定一条「run 收尾」的助手消息是否为真正的最终完成任务总结。
 *
 * 背景（v1.0.313）：模型在长任务执行中途常输出“阶段性小结”——口称“已完成 …”，却又紧跟
 * “接下来 / Let me …”继续动手，并在此后多轮继续执行。旧逻辑只要该消息恰好是本轮最后一个
 * 助手消息，就把它打成 isTurnFinal 并追加「任务完成」卡片，导致中途的阶段性小结被误报为任务
 * 完成（实例：reported session 于 18:22 误报、真正的收尾在 18:24）。
 *
 * 本函数把“仍要继续动手”的延续意图当作【非最终总结】信号：只要收尾消息里命中延续动作标记
 * （“Let me verify/check/confirm …”“Now I’ll …”“接下来 / 现在还要 …”），即判为非终态，
 * 从而不注入 `<summary-start>`、不渲染「任务完成」卡片，仅按普通文本展示这份阶段性小结。
 *
 * 倾向：宁可少弹一次卡片，也绝不误报任务完成（符合用户“真正避免误报”的要求）。
 *
 * @returns true=确认为真正的最终收尾总结；false=属于阶段性小结（不出「任务完成」卡片）。
 */
export function isTerminalCompletionContent(content: string): boolean {
  const text = content || "";
  // 常见“继续动手”动作动词集（中英混合，均表示将要做实质工作）。
  const act = "(?:check|verify|confirm|look|examine|inspect|find|locate|fix|update|edit|make|read|run|test|try|open|see|review|refactor|add|remove|ensure|make\\s+sure)";
  // —— 英文延续意图 ——
  // "Let me <动作>"（Let me verify/check/confirm/run ...）
  if (new RegExp(`\\blet me(?:\\s+(?:just|now|first|then|also))?\\s+${act}\\b`, "i").test(text)) return false;
  // "Now I'll / Now I am / Now let's ..."（开场即要继续）
  if (/\bnow\s+(?:i'?ll|i\s+will|i\s+am|i'm|let'?s|(?:go|move)\s+on)\b/i.test(text)) return false;
  // "I'll / I will / I am going to / I need to / I must (<float>) 动作"
  if (new RegExp(`\\bi(?:'?ll|\\s+will|\\s+am\\s+going\\s+to|\\s+need\\s+to|\\s+must)\\s+(?:just|now|then|first|also)?\\s*(?:${act})\\b`, "i").test(text)) return false;
  // —— 中文延续意图（前缀必须真实出现，避免普通语境误伤） ——
  // "接下来/然后/下面/现在 … 还要继续做动作"（中间允许多个如"我要先/再要"等级联关键字）
  if (/(?:接下来|然后|下面|紧接着|随后|现在)(?:我|我们)?(?:要|还需要|再|先|去|把|继续){0,3}(?:处理|验证|检查|确认|修复|修改|更新|测试|读取|运行|落地|启动|接入|改|看)/.test(text)) return false;
  // "我现在要 / 让我先 / 我马上 / 我这就 …"
  if (/(?:我现在|现在让我|让我|我马上|马上|我这就|这就)(?:要|去|来|先|再|继续){0,3}(?:处理|验证|检查|确认|修复|修改|更新|测试|读取|运行|落地|启动|改|看)/.test(text)) return false;
  // 明确的"还有未完成项"信号
  if (/(?:把剩下的|继续(?:处理|完成|修复)|剩下还有|还有部分工作|尚未完成|还差|待我继续)/.test(text)) return false;
  return true;
}

/**
 * v1.0.315 新增：检测助手总结是否为「选择性完成」——
 * 即用户原始任务列出了大量编号项（如 P1-1, P2-1...），但总结只声称完成了其中一小部分，
 * 就急着宣布"任务完成"。
 *
 * 背景：reported session 2026-09-16 中，用户给了 P1×2 + P2×9 + P3×11 = 22 项问题清单，
 * 模型只修了 P1-1/P1-2/P2-1/P2-2 这 4 项就输出 <summary-start>，被 isTerminalCompletionContent
 * 误判为终态（因为总结里没有延续信号）。
 *
 * 检测逻辑：
 * 1. 扫描所有 user 消息，提取其中所有编号项（如 P1-1, Q3-2, BUG-17, #42 等模式）
 * 2. 从总结文本里提取它提到的编号项
 * 3. 如果覆盖率（总结提到的 / 用户给出的）低于 60% → 判定为「选择性完成」，不应出任务完成卡片
 *
 * @param summaryContent 助手的总结文本
 * @param allUserContents 所有历史 user 消息的 content 数组
 * @returns true=选择性完成（不应判为终态），false=可能是真的全部完成或原始任务无编号列表
 */
export function isPartialCompletionClaim(
  summaryContent: string,
  allUserContents: string[]
): boolean {
  if (!summaryContent) return false;

  // 1. 从所有 user 消息里提取编号项（P1-1 / Q3-2 / BUG-17 / #42 等）
  const allIds = new Set<string>();
  for (const msg of allUserContents) {
    if (!msg) continue;
    const re = /\b([A-Z][A-Z0-9]*\d*-\d+|#\d{2,})\b/gi;
    let m: RegExpExecArray | null;
    while ((m = re.exec(msg)) !== null) {
      allIds.add(m[1].toUpperCase());
    }
  }

  // 原始任务编号太少（<3），不做选择性完成检测——模型可能真的完成了全部
  if (allIds.size < 3) return false;

  // 2. 从总结里提取它提到的编号项
  const summaryIds = new Set<string>();
  const re2 = /\b([A-Z][A-Z0-9]*\d*-\d+|#\d{2,})\b/gi;
  let m2: RegExpExecArray | null;
  while ((m2 = re2.exec(summaryContent)) !== null) {
    summaryIds.add(m2[1].toUpperCase());
  }

  // 3. 计算覆盖率
  const covered = Array.from(allIds).filter((id) => summaryIds.has(id));
  const coverage = covered.length / allIds.size;

  // 覆盖率低于 60% → 选择性完成，不算真的结束
  // 边界情况：如果总结里根本没提到任何编号，但列表项很少且用户只给了少量任务
  if (summaryIds.size === 0 && allIds.size <= 5) return false;

  return coverage < 0.6;
}

/**
 * v1.0.322：只提取「当前任务段」内的 user 消息，供选择性完成门控使用。
 *
 * 旧实现收集全部历史 user 文本：长会话里上一个任务的编号清单（如 22 项 P1-1…）
 * 会永久累积，导致后续无关小任务的总结因覆盖率永远 <60% 而无法显示「任务完成」卡片。
 *
 * 分段规则：取最后一个「其后还出现过 user 消息」的总结/中断边界（<summary-start>/
 * <interrupt-start>）作为上个任务结束点，只返回该点之后的 user 文本。
 * 要求边界之后仍有 user 消息，避免把本轮执行途中模型自己输出的阶段性总结误当边界，
 * 从而漏掉本任务原始清单。无边界时返回全部 user 文本（首个任务，行为同旧版）。
 */
function currentTaskUserTexts(
  items: ReadonlyArray<{ type: string; content?: string }>
): string[] {
  let boundary = -1;
  for (let i = 0; i < items.length; i++) {
    const it = items[i];
    if (
      it.type === "assistant" &&
      /<summary-start>|<interrupt-start>/.test(it.content || "")
    ) {
      const followedByUser = items.slice(i + 1).some((x) => x.type === "user");
      if (followedByUser) boundary = i;
    }
  }
  return items
    .slice(boundary + 1)
    .filter((i) => i.type === "user")
    .map((i) => i.content || "");
}

/**
 * 任务收官兜底：把 displayItems 确定性收尾为一轮「任务完成」。
 *
 * 为什么需要：总结格式化（注入 `<summary-start>`）与 token 统计行的注入，原本
 * 都捆绑在 `appendEvents` 的 `done` 事件分支里。一旦 run 以 **done 之外的路径**收尾
 * —— 后端 Error 路径只发 SessionStats 不发 Done、用户中止、超时自动重置、rAF 批量
 * 边界跳过 done 等 —— `done` 分支就不执行，于是最后一个助手消息保持未格式化（无
 * `<summary-start>`），且本轮统计行缺失。这正是一次性修复「有时总结未格式化且无
 * token 统计」的根治点。
 *
 * 本函数由 ChatPanel 的 isRunning→false 兜底 effect 调用，作为独立于 `done` 的
 * 第二道保险。内部采用与 appendEvents done 分支相同的去重守卫：
 *   - 不会重复注入：已有 `<summary-start>`/`<interrupt-start>` 不再前置；
 *   - 不会重复统计：最后一个 user 之后已有 📊 行则跳过；
 *   - 已有 task_summary 卡片则不重复添加。
 * 因此 done 已被正常处理时，本函数是 no-op，不会破坏既有展示。
 */
export function finalizeFinishedTurn(
  items: ChatDisplayItem[],
  fallbackStats?: {
    total_input_tokens: number;
    total_output_tokens: number;
    cache_read_input_tokens?: number;
    total_cost_usd: number;
    tool_call_count: number;
    iteration_count: number;
    elapsed_duration_ms?: number;
  },
  opts?: {
    /** 该轮 run 是否因「手动终止 / 超时 / 长时间无响应」等非正常收尾结束。
     *  为 true 时不再把最后一个助手消息判为任务完成（不注入 <summary-start>、不打 isTurnFinal、
     *  不添加 task_summary 卡片），避免被终止的任务误报「任务完成」（v1.0.314）。统计行仍补。 */
    interrupted?: boolean;
  }
): ChatDisplayItem[] {
  let out = items;
  // 兜底清除「正在压缩上下文...」临时提示：压缩被中止/未产出摘要时该行会一直
  // 挂着（pushCompactionItem 只在摘要到达时清），本轮结束必须收掉。
  clearCompactionProgress(out);
  const endedByInterrupt = opts?.interrupted === true;

  const lastUserIdx = [...out.keys()].reverse().find((i) => out[i].type === "user");
  const hadToolCalls = out.some(
    (item, i) => item.type === "tool_call" && (lastUserIdx === undefined || i > lastUserIdx)
  );

  // 预先计算当前任务段内的 user 文本（v1.0.322：排除上个任务编号清单），供后续多处使用
  const allUserTexts = currentTaskUserTexts(out);

  // 1) 工具调用式轮次：为「真正的收尾总结」补 <summary-start> 标志，保证格式化；
  //    阶段性小结（仍要继续动手）不注入 <summary-start>、不判为完成（v1.0.313 防误报）。
  //    被手动终止/超时的轮次一律不判为任务完成（v1.0.314）。
  //    选择性完成（只做了部分编号项就说"任务完成"）也不判终态（v1.0.315）。
  let actuallyTerminal = false;
  if (hadToolCalls && !endedByInterrupt) {
    const lastAssistantIdx = [...out.keys()]
      .reverse()
      .find((i) => out[i].type === "assistant");
    if (lastAssistantIdx !== undefined) {
      const last = out[lastAssistantIdx];
      if (last.type === "assistant") {
        // v1.0.313：只把「真正的收尾总结」标记为 isTurnFinal；阶段性小结按普通文本展示。
        const terminal = isTerminalCompletionContent(last.content);
        // v1.0.315 新增门控：从所有 user 消息中提取原始任务编号列表，检查总结是否只覆盖了其中一部分
        const partialClaim = isPartialCompletionClaim(last.content, allUserTexts);
        // 必须同时通过两个检查才算真的终态
        actuallyTerminal = terminal && !partialClaim;
        const shouldInject =
          actuallyTerminal &&
          !last.content.trimStart().startsWith("<summary-start>") &&
          !last.content.trimStart().startsWith("<interrupt-start>");
        if (actuallyTerminal) {
          // 明确标记为真正的收尾总结（无论模型是否已自带 summary 标记）
          const copy = out.slice();
          copy[lastAssistantIdx] = {
            ...last,
            isTurnFinal: true,
            ...(shouldInject ? { content: `<summary-start>\n${last.content}` } : {}),
          };
          out = copy;
        } else if (partialClaim) {
          // v1.0.315：选择性完成——给总结加一个中性提示，告诉用户可能还有未完成项
          // 但不注入 <summary-start>，不打 isTurnFinal，不出任务完成卡片
          const hint =
            "\n\n> ⚠️ 检测到您的原始任务清单中有编号项未在本次总结中提及，部分任务可能尚未完成。";
          if (!last.content.includes(hint.trim())) {
            const copy = out.slice();
            copy[lastAssistantIdx] = {
              ...last,
              content: last.content + hint,
            };
            out = copy;
          }
        }
      }
    }
  }

  // 1.5) 中断轮如实标记（v1.0.533）：本轮 run 以中断/异常收尾时，给最后一条助手消息打
  // turnInterrupted——若模型断流前已自行输出 <summary-start>（摘要写到一半断掉），
  // 渲染层据此显示「⚠ 任务已中断」而非「✅ 任务完成」；无 summary 标志时按普通文本
  // 渲染，中断原因由 ⚠ 横幅承担。手动终止的后端会注入 <interrupt-start> 中断总结
  // （isInterruptSummaryContent 路径，渲染为无标题中断卡），本标志覆盖的是后端
  // 没来得及注入中断总结的异常终止场景。
  if (endedByInterrupt) {
    const lastAssistantIdx = [...out.keys()].reverse().find((i) => out[i].type === "assistant");
    if (lastAssistantIdx !== undefined) {
      const last = out[lastAssistantIdx];
      if (last.type === "assistant") {
        const copy = out.slice();
        copy[lastAssistantIdx] = { ...last, turnInterrupted: true };
        out = copy;
      }
    }
  }

  // 1.6) 流式参数预览兜底：本轮结束时仍停在「参数生成中」的卡片，说明
  // tool_call_started / tool_call_finished 没送达（断流、异常终止、事件被限流丢弃）。
  // 标成 interrupted 并清掉 streamingArgs，避免卡片永久显示「运行中」误导用户。
  if (
    out.some(
      (it) => it.type === "tool_call" && it.streamingArgs === true && it.status === "running"
    )
  ) {
    out = out.map((it) =>
      it.type === "tool_call" && it.streamingArgs === true && it.status === "running"
        ? { ...it, status: "interrupted" as const, streamingArgs: undefined }
        : it
    );
  }

  // 2) 任务完成卡片：只有真正确认为终态（非阶段性小结、非选择性完成、非中断）才添加
  if (
    hadToolCalls &&
    !endedByInterrupt &&
    actuallyTerminal &&
    !out.some((item) => item.type === "task_summary")
  ) {
    out = [...out, { type: "task_summary", id: getTaskSummaryId() }];
  }

  // 3) token 统计行：本轮最后一个 user 之后没有 📊 行时，用 fallbackStats 补一条。
  if (fallbackStats) {
    const lu = [...out.keys()].reverse().find((i) => out[i].type === "user");
    const hasStatsAfterUser = out.some(
      (item, i) =>
        item.type === "system" &&
        (item.content || "").startsWith("📊") &&
        (lu === undefined || i > lu)
    );
    if (!hasStatsAfterUser) {
      const elapsedStr = formatElapsedSuffix(fallbackStats.elapsed_duration_ms);
      out = [
        ...out,
        {
          type: "system" as const,
          content: `📊 本轮对话：输入${(fallbackStats.total_input_tokens ?? 0).toLocaleString()} / 输出${(fallbackStats.total_output_tokens ?? 0).toLocaleString()} tokens${formatCacheSuffix(fallbackStats.cache_read_input_tokens, fallbackStats.total_input_tokens)}，估费¥${(fallbackStats.total_cost_usd ?? 0).toFixed(4)}，${fallbackStats.tool_call_count ?? 0} 次工具调用、${fallbackStats.iteration_count ?? 0} 轮迭代${elapsedStr}`,
        },
      ];
    }
  }

  // 旧项保留原 _id（来自 appendEvents），仅为收尾新增的 summary/统计行续号
  return stampStableIds(out);
}

/**
 * 清洗工具调用失败原因，供前端展示：
 * 1) 去掉后端透传原因里冗余的「工具 <tool> 执行失败[:：] / 工具 '<tool>' 执行失败[:：]」前缀，
 *    避免与工具调用卡片左侧的工具名重复；
 * 2) 剥离 ANSI 控制码；
 * 3) 丢弃纯表头噪音行（如 "### Error"/"**Error**"/"Error" 单独成行），
 *    但保留 "Error: <具体详情>" 这类携带真实排错信息的行，并去掉其 "Error:" 前缀，
 *    仅暴露具体原因（例如浏览器导航失败时保留 net::ERR_ABORTED 详情）。
 */
export function cleanToolErrorReason(reason: string, toolName: string): string {
  let r = (reason || "").trim();
  const name = String(toolName).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  // R-v1.0.308：一次剥离后端错误消息里所有常见冗余前缀，避免与工具卡片左侧工具名重复：
  //   - 工具 read_file 执行失败: / 工具 'read_file' 执行失败:
  //   - 工具执行失败 [read_file]: / 工具参数错误 [read_file]: / 工具调用失败 [read_file]:
  r = r.replace(
    new RegExp(
      `^工具\\s*(?:参数错误|执行失败|调用失败)?\\s*\\[?['"]?${name}['"]?\\]?\\s*(?:执行失败)?\\s*[:：]?\\s*`,
      "i"
    ),
    ""
  );
  return r
    .split("\n")
    .map((line) => line.replace(/\u001b\[[0-9;]*m/g, "").trim())
    .filter(
      (line) =>
        line.length > 0 &&
        // 纯表头噪音：markdown 标题 / 加粗 / 单独成行的 "Error"（可带冒号或破折号等装饰符）。
        // 注意不能匹配 "Error: <详情>"，否则会误删真正的原因行。
        !/^(?:#{1,6}|\*+|_+|-+|\[)[^\s:：]*\s*error\b[^\w\s]*$/i.test(line) &&
        !/^error\s*[:：]*$/i.test(line)
    )
    .map((line) => {
      let cleaned = line.replace(/^(?:error|failure|错误)\s*[:：]\s*/i, "");
      // 清理 io::Error Display 的调试噪音："(os error N)" 对用户无意义
      cleaned = cleaned.replace(/\s*\(os error \d+\)\s*/gi, "");
      // 清理过长的 Windows 完整路径：把 'E:\develop\...\deep\nested\file.php'
      // 简化为只保留最后两级目录 + 文件名，避免占满显示空间。
      // 匹配单引号或双引号包裹的 Windows 驱动器路径（如 'E:\develop\foo\bar.php'）
      cleaned = cleaned.replace(
        /['"]([A-Za-z]:\\(?:[^'"\\]+\\){2,}[^'"\\]+)['"]/g,
        (_m, p: string) => {
          const parts = p.split(/[\\/]/).filter(Boolean);
          if (parts.length > 4) {
            // 保留最后 3 段：.../src/Views/teacher
            const tail = parts.slice(-3).join("/");
            return `'.../${tail}'`;
          }
          return _m;
        }
      );
      return cleaned;
    })
    .join("\n");

  // v1.0.319：真人只看首因。截断到第一个句号（中英文均可），
  // 把后面写给 LLM 的长解释留在后端/tool_result_store 里。
  // 例："缺少必需参数 old_str (或 old_string)。edit 类工具需要..." → 只留第一句
  if (r.includes("。")) {
    r = r.split("。")[0].trim() + "。";
  } else if (r.includes(". ")) {
    // 英文句号后带空格
    r = r.split(/\.\s/)[0].trim() + ".";
  }
  return r;
}

/**
 * 工具调用失败时的兜底文案（R-v1.0.308）：
 * 只用于「后端确实没有提供失败原因」的场景，固定返回"原因未知"。
 * 不再展示工具名（工具名已在卡片 chip 显示），也不再拼接文件路径——
 * 用户明确要求：失败时显示具体原因，不要用路径兜底。
 */
export function fallbackToolErrorText(_toolName?: string, _targetPath?: string): string {
  return "原因未知";
}


/**
 * 将已完成轮次的中间过程条目折叠为 process_collapse 项（由设置项
 * 「折叠完成任务过程」控制，默认关闭）。
 *
 * 折叠规则：
 * - 以 user 消息切分轮次；仅折叠「已完成轮次」——本轮存在 task_summary 卡片、
 *   isTurnFinal 助手、或带 <summary-start>/<interrupt-start> 标志的助手；
 * - 折叠区只包含「第一个总结项之前」的过程项（普通 assistant / tool_call /
 *   system / iteration_progress / compaction_summary 等），合并为一个
 *   process_collapse（默认收起，可手动展开）；
 * - 总结尾部（收尾 assistant、task_summary、📊统计行等）一律独立保留；
 * - agent 运行中时最新一轮不折叠（过程实时可见），历史已完成轮次照常折叠；
 * - 无完成标志的纯问答 / 被中断 / 出错轮次一律不动。
 *
 * v1.0.345 曾因「总结被误折进折叠区」彻底禁用本功能。重写版的结构性保障：
 * 切分点取第一个总结项的位置（tailStart），折叠区是其**之前**的切片，
 * 因此总结项及其后的任何条目数学上不可能进入折叠区——即使模型输出截断、
 * 流式竞态导致末条 assistant 没有 isTurnFinal 标志，只要本轮存在任意完成
 * 标志，最后一条 assistant 也会被兜底纳入总结尾部。
 *
 * @param items 原始 renderItems
 * @param isRunning 主代理是否正在运行（运行中不折叠最新轮次）
 * @param enabled 设置开关；false（默认）时原样返回，零行为变更
 * @returns 折叠后的 items
 */
export function collapseCompletedProcesses(
  items: ChatDisplayItem[],
  isRunning: boolean,
  enabled: boolean,
): ChatDisplayItem[] {
  // 默认关闭：整体平铺，与 v1.0.345~本次重写前的行为完全一致
  if (!enabled) return items;

  const isSummaryItem = (it: ChatDisplayItem): boolean =>
    it.type === "task_summary" ||
    (it.type === "assistant" &&
      (it.isTurnFinal === true ||
        isTaskSummaryContent(it.content) ||
        isInterruptSummaryContent(it.content)));

  const result: ChatDisplayItem[] = [];
  let i = 0;

  while (i < items.length) {
    const item = items[i];

    // 轮次从 user 消息开始；轮次前的游离项（理论上不应出现）原样保留
    if (item.type !== "user") {
      result.push(item);
      i++;
      continue;
    }

    // 本轮范围：到下一条 user 消息或列表末尾
    const roundStart = i;
    let roundEnd = i + 1;
    while (roundEnd < items.length && items[roundEnd].type !== "user") {
      roundEnd++;
    }
    const roundItems = items.slice(roundStart, roundEnd);

    // 收集本轮所有总结项下标
    const summaryIdxs: number[] = [];
    roundItems.forEach((it, idx) => {
      if (idx > 0 && isSummaryItem(it)) summaryIdxs.push(idx);
    });

    // 兜底：只要本轮存在任意完成标志，最后一条 assistant 即收尾总结，
    // 纳入总结尾部（防止标志漏打导致总结被折）
    let lastAssistantIdx = -1;
    roundItems.forEach((it, idx) => {
      if (it.type === "assistant") lastAssistantIdx = idx;
    });
    if (summaryIdxs.length > 0 && lastAssistantIdx >= 0 && !summaryIdxs.includes(lastAssistantIdx)) {
      summaryIdxs.push(lastAssistantIdx);
    }

    const isCompleted = summaryIdxs.length > 0;
    const isLatestRound = roundEnd >= items.length;
    const shouldCollapse = isCompleted && (!isLatestRound || !isRunning);

    if (!shouldCollapse) {
      result.push(...roundItems);
    } else {
      // 安全边界：折叠区 = 用户消息与第一个总结项之间的过程项。
      // 第一个总结项及其后所有条目（收尾总结/task_summary/统计行…）整体保留。
      const tailStart = Math.min(...summaryIdxs);
      const processItems = roundItems.slice(1, tailStart);
      const tailItems = roundItems.slice(tailStart);

      result.push(roundItems[0]); // 用户消息始终独立
      if (processItems.length > 0) {
        result.push({
          type: "process_collapse",
          children: processItems,
          stepCount: processItems.length,
        });
      }
      result.push(...tailItems);
    }

    i = roundEnd;
  }

  return result;
}

// =============================================================================
// timed ask_user 跨进程投影
// =============================================================================

/**
 * 把后端从持久化消息流投影出的「仍可回答」问题合并进显示项。
 *
 * - 已有同 call_id 的 ask_user 卡片：清掉前台倒计时并标记 `continued`
 *   （重开会话后后台不再等待，DSH 语义下 continued 问题没有 deadline）；
 * - 没有对应卡片（历史事件被裁剪/lazy load 掉）：在末尾补一张可回答卡片，
 *   保证跨进程重启后用户仍能回答超时问题。
 *
 * @param items 由事件/消息重建出的显示项
 * @param pending 后端 `get_session` 返回的 pendingQuestions
 * @returns 合并后的显示项（无待回答问题时原样返回）
 */
export function mergePendingQuestions(
  items: ChatDisplayItem[],
  pending: PendingQuestion[] | undefined,
): ChatDisplayItem[] {
  if (!pending || pending.length === 0) return items;
  const result = [...items];
  const seen = new Set<string>();
  for (const question of pending) {
    seen.add(question.call_id);
    const idx = result.findIndex(
      (it) => it.type === "ask_user" && it.call_id === question.call_id,
    );
    const card: AskUserDisplayItem = {
      type: "ask_user",
      call_id: question.call_id,
      question: question.question,
      options: question.options ?? [],
      kind: (["select", "confirm", "input", "editor"].includes(question.kind)
        ? question.kind
        : "select") as AskUserKind,
      timeoutSecs: question.timeout_secs,
      deadlineMs: undefined,
      continued: true,
      status: "running",
    };
    if (idx >= 0) {
      result[idx] = card;
    } else {
      result.push(card);
    }
  }
  // 事件里残留的、后端投影已判定 settled 的 ask_user 卡片不应再显示为可回答。
  return result.filter(
    (it) =>
      it.type !== "ask_user" || seen.has(it.call_id) || it.status !== "running",
  );
}
