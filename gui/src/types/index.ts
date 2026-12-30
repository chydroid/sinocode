// 文件条目
export interface FileEntry {
  name: string;
  path: string;
  is_dir: boolean;
  children?: FileEntry[];
  size?: number;
}

/** 项目级提示词（项目根本地覆盖文件，由 project_prompt_* 命令读写） */
export interface ProjectPrompt {
  fileName: string;
  path: string;
  content: string;
  exists: boolean;
}

// 聊天消息
export interface ChatMessage {
  id: string;
  role: "user" | "assistant" | "system";
  content: string;
  timestamp: number;
  model?: string;
  tokensUsed?: number;
  toolCalls?: ToolCall[];
  isError?: boolean;
}

// 工具调用
export interface ToolCall {
  id: string;
  name: string;
  arguments: Record<string, unknown>;
  result?: unknown;
  status: "pending" | "running" | "completed" | "error";
}

// "让AI自行选择" 模型哨兵值
export const AUTO_MODEL_SELECT = "__sinocode_auto__";

/** 生图 / 视频模型槽位配置（与后端 MediaModelConfig 对齐） */
export interface AppMediaModelConfig {
  provider: string;
  base_url: string;
  model: string;
  endpoint: string;
  timeout_secs: number;
  /** 额外请求体字段（与后端 MediaModelConfig 对齐） */
  extra_body?: Record<string, unknown>;
}

export const emptyMediaModelConfig = (): AppMediaModelConfig => ({
  provider: "",
  base_url: "",
  model: "",
  endpoint: "",
  timeout_secs: 0,
  extra_body: undefined,
});
export const AUTO_MODEL_SELECT_LABEL = "让AI自行选择";

// 斜杠命令（/permissions、/mcp、/hooks、/config…）要求设置页停在某个标签。
// 设置页是 lazy 挂在编辑器标签页里的，DOM 事件可能早于它挂载就到达，所以待切的
// 标签先写进这个键，由设置页挂载时消费并删除；已经开着时走事件当场切。
export const SETTINGS_TAB_STORAGE_KEY = "sinocode:settingsTab";

// 应用配置
export interface AppConfig {
  model: string;
  default_model: string;
  default_provider: string;
  simple_model?: string;
  complex_model?: string;
  /** "让AI自行选择"模式的模型顺序列表（从上到下依次尝试） */
  auto_select_models?: string[];
  /** "让AI自行选择"模式的兜底模型（列表内模型全不可用时使用） */
  auto_fallback_model?: string;
  /**
   * 每个提供商的明文 API Key 池，顺序即优先级（第一把先用，429 时按序轮换）。
   * 配置文件里单把仍写作字符串，后端 get_config 已统一摊平成数组。
   */
  api_keys: Record<string, string[]>;
  theme: string;
  language: string;
  tool_permissions: Record<string, string>;
  allowed_commands: string[];
  trusted_tools: string[];
  network_enabled: boolean;
  strict_mode: boolean;
  plan_mode: boolean;
  auto_approve_low_risk: boolean;
  max_iterations: number;
  auto_review: boolean;
  output_style: string;
  agent_effort_level: string;
  custom_instructions: string;
  server_host: string;
  server_port: number;
  project_root: string;
  /** 是否为第二个窗口实例（已有窗口在运行时为 true，不自动恢复项目） */
  is_second_instance?: boolean;
  recent_projects: string[];
  context_window: number;
  inference_timeout_secs: number;
  agent_timeout_secs: number;
  compaction_threshold: number;
  stream_idle_timeout_secs?: number;
  command_idle_timeout_secs?: number;
  thinking_only_timeout_secs?: number;
  no_content_wall_clock_timeout_secs?: number;
  /** Windows 默认命令体系：git_bash（默认）/ powershell */
  default_shell?: "git_bash" | "powershell";
  /** 渠道任务进度回发间隔（每 N 次迭代回发一条进度报告，0 = 关闭），默认 5 */
  channel_progress_interval?: number;
  base_url?: string;
  /** v1.0.597：设置页开关已移除，仅作只读回显 */
  extended_thinking_enabled?: boolean;
  /** v1.0.597：设置页下拉已移除，改为按任务难度自动定档；仅回显当前档位 */
  thinking_effort_level?: string;
  auto_lint_after_edit?: boolean;
  auto_test_after_edit?: boolean;
  auto_commit_after_task?: boolean;
  auto_fix_after_edit?: boolean;
  permission_mode?: string;
  show_international_models?: boolean;
  /** 模型自动切换开关（默认开启）；关闭后模型异常时不再自动切备用模型 */
  auto_switch_model?: boolean;
  reasoning_preview_len?: number;
  /** 任务完成后自动折叠本轮执行过程（仅保留任务完成总结），默认关闭 */
  collapse_completed_process?: boolean;
  /** 自定义高亮色（#RRGGBB）；空串表示默认青色 #0d9488 */
  accent_color?: string;
  /** 聊天发送键：enter = Enter 发送、Shift+Enter 换行（默认）；ctrl_enter = Ctrl/Cmd+Enter 发送、Enter 换行 */
  send_enter_mode?: "enter" | "ctrl_enter";
  /** GUI 自定义快捷键：action id → 组合键字符串（如 "Ctrl+Shift+P"）；空串/缺省 = 未设置 */
  gui_hotkeys?: Record<string, string>;
  // R-v1.0.309: 飞书双向通知
  feishu_enabled?: boolean;
  feishu_app_id?: string;
  feishu_app_secret?: string;
  feishu_target_open_id?: string;
  feishu_timeout_minutes?: number;
  // 消息渠道（Webhook 机器人）
  dingtalk_enabled?: boolean;
  dingtalk_webhook?: string;
  wecom_enabled?: boolean;
  wecom_webhook?: string;
  clawbot_enabled?: boolean;
  clawbot_webhook?: string;
  // 长连接凭证
  dingtalk_client_id?: string;
  dingtalk_client_secret?: string;
  wecom_bot_id?: string;
  wecom_bot_secret?: string;
  clawbot_credentials?: string;
  // QQ 官方机器人（WS 网关入站 + REST 被动回复出站）
  qq_enabled?: boolean;
  qq_app_id?: string;
  qq_app_secret?: string;
  /** 生图模型配置 */
  image_model?: AppMediaModelConfig;
  /** 视频模型配置 */
  video_model?: AppMediaModelConfig;
}

// 工具信息
export interface ToolInfo {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
  risk_level: string;
  category: string;
  permission_policy: string;
}

// =============================================================================
// AI 内联补全
// =============================================================================

/// 内联补全请求
export interface InlineCompletionRequest {
  file_path: string;
  content: string;
  cursor_line: number;
  cursor_column: number;
  language?: string;
  context_lines?: number;
}

/// 内联补全响应
export interface InlineCompletionResponse {
  completion: string;
  confidence: number;
  model: string;
  latency_ms: number;
}

// =============================================================================
// 项目仪表盘
// =============================================================================

/// Token 使用统计
export interface TokenUsageStats {
  today: number;
  week: number;
  month: number;
  /** 今日输入/输出/缓存命中 */
  today_input: number;
  today_output: number;
  today_cache_read?: number;
  /** 本周输入/输出/缓存命中 */
  week_input: number;
  week_output: number;
  week_cache_read?: number;
  /** 本月输入/输出/缓存命中 */
  month_input: number;
  month_output: number;
  month_cache_read?: number;
  /** 各区间按模型拆分 */
  today_models: Record<string, number>;
  week_models: Record<string, number>;
  month_models: Record<string, number>;
}

/// 任务信息
export interface TaskInfo {
  id: string;
  description: string;
  status: "active" | "completed" | "failed";
  tokens_used: number;
  created_at: string;
}

/// 成本估算
export interface CostEstimate {
  today: number;
  week: number;
  month: number;
  budget: number | null;
  currency: string;
}

/// 活动记录
export interface ActivityRecord {
  id: string;
  action: string;
  target: string;
  timestamp: string;
  tokens_used: number;
}

/// 工具使用统计条目
export interface ToolUsageEntry {
  name: string;
  count: number;
}

/// 仪表盘统计数据
export interface DashboardStats {
  token_usage: TokenUsageStats;
  tasks: TaskInfo[];
  cost: CostEstimate;
  recent_activities: ActivityRecord[];
  /** 真实工具使用统计（来自会话事件中的工具调用记录） */
  tool_usage?: ToolUsageEntry[];
  /** 平均推理响应时间（毫秒）；无数据时为 null */
  avg_response_ms?: number | null;
  /** 输出速度（TPS，tok/s）；无数据时为 null */
  tps?: number | null;
}

/// 安全证据日志中的一条观测摘要
///
/// 刻意不含 `arguments`：证据原文可能带路径/命令/令牌，面板不承载敏感原文。
/// 需要原文时去 `~/.sinocode/security/security_journal.jsonl`（已脱敏）里查。
export interface SecurityJournalEntry {
  /** Unix 时间戳（秒，含小数） */
  time: number;
  tool: string;
  /** suspicious / flagged / blocked */
  verdict: "suspicious" | "flagged" | "blocked" | "passed";
  /** 命中的规则 id（不含规则正文） */
  signals: string[];
  session_id?: string | null;
}

/// 安全证据日志摘要（P3）
export interface SecurityJournalSummary {
  /** 计入统计的条数（最多 1000 条，日志是 append-only 无上限） */
  total: number;
  suspicious: number;
  flagged: number;
  blocked: number;
  /** 最近若干条，按时间正序（最新在最后） */
  recent: SecurityJournalEntry[];
}

/// 单模型用量条目
export interface ModelUsageEntry {
  model: string;
  provider: string;
  prompt: number;
  completion: number;
  cost_usd: number;
}

/// 用量核算统计（来自持久账本 `usage_accounting`）
export interface UsageAccountingStats {
  today_input: number;
  today_output: number;
  today_cost: number;
  month_date: string;
  month_input: number;
  month_output: number;
  month_cost: number;
  all_input: number;
  all_output: number;
  all_cost: number;
  cache_hit: number;
  cache_miss: number;
  by_model: ModelUsageEntry[];
}

// =============================================================================
// 会话历史相关类型
// =============================================================================

// 会话元数据
export interface SessionMetadata {
  id: string;
  title: string | null;
  createdAt: string;
  updatedAt: string;
  status: string;
  messageCount: number;
  model: string;
  parentSessionId?: string;
  /**
   * v1.0.442：所属项目文件夹名（如 `novel_reader`）。
   * 跨项目的「会话历史」面板用它给每条会话加前缀；无法判定归属时后端不下发该字段。
   */
  projectFolder?: string;
  /**
   * 是否已归档（标签右键「归档本对话」）。
   * 归档只打标记不删除：对话历史里照常列出，可重新加载。
   */
  archived?: boolean;
}

// 会话消息（历史记录中的消息格式）
export interface SessionMessage {
  /** 消息稳定 id（后端 load 时确定性回填，用于消息级反馈定位） */
  id?: string | null;
  role: string;
  content: string;
  timestamp: string;
  model: string | null;
  tokensUsed: number | null;
  toolCalls: unknown[] | null;
  /**
   * 消息 name 标记（后端 map_session_messages 透传 ChatMessage.name）。
   * `"agent-injected"` 表示引擎注入的 user 消息（守卫提示/续跑护栏/分支摘要等），
   * 不是用户真实输入：展示层不渲染成用户气泡、不计入轮次编号。
   */
  name?: string | null;
}

/** timed ask_user 跨进程投影（与后端 ask_user_projection::PendingQuestion 对齐） */
export interface PendingQuestion {
  call_id: string;
  question: string;
  options: string[];
  kind: string;
  timeout_secs?: number;
  /** open=仍在等待；continued=已超时但问题仍可回答 */
  state: "open" | "continued";
}

// 会话详情
export interface SessionDetail {
  id: string;
  title: string | null;
  createdAt: string;
  updatedAt: string;
  status: string;
  messages: SessionMessage[];
  events?: AgentStreamEvent[];
  /** 从持久化消息流投影出的、跨进程重启后仍可回答的 timed ask_user 问题 */
  pendingQuestions?: PendingQuestion[];
  /** 该会话最近一次任务被中断的原因（重开后恢复中断提示） */
  interruptReason?: string | null;
  /** 会话已有消息的估算 Token 占用（后端 get_session 返回，用于打开时初始化 Ctx 进度） */
  tokenCount?: number;
  /** 会话总轮数（用户消息数），用于懒加载判断 */
  totalRounds?: number;
  /** 是否有更多历史轮数可加载 */
  hasMoreRounds?: boolean;
}

// Agent 流式事件（与 useAgent 保持一致）

/** GoalUpdated 事件的目标条件快照（core GoalCondition 的展示子集） */
export interface GoalConditionSnapshot {
  description: string;
  success_criteria: string[];
  completed: boolean;
  goal_type?: string;
  evaluation_count?: number;
  /** 目标相位（后端 snake_case：active/paused/blocked/complete；缺省即 active） */
  phase?: "active" | "paused" | "blocked" | "complete";
  /** 受阻原因（仅 phase=blocked 时有值） */
  blocked_reason?: { code: string; message: string } | null;
  /** 目标版本号（乐观并发控制；初版缺省不序列化） */
  revision?: number;
  /** 已消耗的自动续轮数 */
  rounds_started?: number;
  /** 自动续轮上限 */
  max_goal_rounds?: number;
  /** 是否允许空闲自动续轮（仅宿主 set/resume 开启） */
  auto_continue?: boolean;
}

/** Goal Judge 对单条成功条件的达成态（index 为 success_criteria 的 0 基下标） */
export interface GoalCriterionEval {
  index: number;
  met: boolean;
  reason: string;
}

/** 当前目标的展示快照：目标文本 + criteria + 逐条达成态（null 项 = 未评估） */
export interface GoalSnapshot {
  description: string;
  criteria: string[];
  /** 与 criteria 等长；未评估的条目为 null（不得显示假勾选） */
  evaluations: Array<GoalCriterionEval | null>;
  completed: boolean;
  /** 目标相位；旧事件缺省视为 active */
  phase: "active" | "paused" | "blocked" | "complete";
  /** 受阻原因（仅 phase=blocked 时非空） */
  blockedReason: { code: string; message: string } | null;
}

export interface AgentStreamEvent {
  type: string;
  session_id?: string;
  content?: string;
  tool_name?: string;
  /** 后端可能发已解析对象，也可能发 JSON 字符串 */
  tool_args?: Record<string, unknown> | string;
  call_id?: string;
  success?: boolean;
  /** InferenceComplete：本轮是否带工具调用（后端同名事件字段） */
  has_tool_calls?: boolean;
  duration_ms?: number;
  /** 工具调用失败时后端返回的具体失败原因（来自 ToolCallFinished.error_message） */
  error_message?: string;
  /** 是否为可恢复错误（后端按 ToolErrorClass.is_recoverable 分类），前端据此决定中性或红色展示 */
  recoverable?: boolean;
  approved?: boolean;
  reason?: string;
  stream_type?: string;
  line?: string;
  messages_before?: number;
  messages_after?: number;
  current?: number;
  max?: number;
  // TaskSteps 事件：勾选式任务步骤清单
  steps?: string[];
  // GoalUpdated 事件：当前目标条件（null = 已清除）与最近一次 judge 的逐条达成态
  condition?: GoalConditionSnapshot | null;
  criteria_evaluations?: GoalCriterionEval[];
  input_tokens?: number;
  output_tokens?: number;
  cost_usd?: number;
  context_usage_ratio?: number;
  context_capacity?: number;
  model_name?: string;
  /** 本轮缓存命中读取的 token（provider usage.cache_read_input_tokens，账单口径） */
  cache_read_tokens?: number;
  /** 本轮缓存写入（创建）的 token（provider usage.cache_creation_input_tokens） */
  cache_creation_tokens?: number;
  /** 事件发生时间（RFC3339）。user/inference_complete 事件由后端透传真实创建时间，
   *  供会话重载重建显示项时还原时间戳，避免显示为"重开时刻"。 */
  created_at?: string;
  diff_preview?: string;
  tools?: Array<{ tool_name: string; risk_level: string; args: string }>;
  // SessionStats 事件字段
  total_input_tokens?: number;
  total_output_tokens?: number;
  /** 本会话累计缓存命中读取的输入 token（后端 SessionStats 权威值） */
  cache_read_input_tokens?: number;
  total_cost_usd?: number;
  tool_call_count?: number;
  iteration_count?: number;
  elapsed_duration_ms?: number;
  // ReviewStarted/ReviewCompleted：任务完成后的自动质量审查维度（安全性/性能/可维护性等）
  dimension?: string;
  score?: number;
  issue_count?: number;
  // ReviewSummary（v1.0.410）：auto_review 全部维度完成后的 Markdown 小结
  markdown?: string;
  // SubagentProgress / SubagentStep（v1.0.433）：并行子代理的运行期进度，
  // 让 run_subagents_parallel 在整批结束前也能看到「谁跑完了 / 谁在干什么」，
  // 而不是一直挂着一张「运行中...」的静态卡片。
  subagent_name?: string;
  subagent_completed?: number;
  subagent_total?: number;
  subagent_success?: boolean;
  subagent_detail?: string;
  subagent_action?: string;
  // ToolCallDelta：模型流式吐工具参数时的增量片段（仅 GUI 开启 emit_tool_call_delta）。
  // index 为本轮内工具调用序号（多个并行调用可交错），arguments 是**片段**而非完整值，
  // 需要按序拼接；完整参数随后由 tool_call_started 权威覆盖。
  index?: number;
  id?: string;
  name?: string;
  arguments?: string;
}

// 搜索会话请求
export interface SearchSessionsRequest {
  query: string;
  limit?: number;
}

// 搜索结果
export interface SearchResult {
  sessionId: string;
  sessionTitle: string | null;
  matchingMessageIndex: number;
  matchingContent: string;
  relevance: number;
}

// =============================================================================
// @ 引用补全相关类型
// =============================================================================

/** 符号信息（用于 @symbol 引用补全） */
export interface SymbolInfo {
  name: string;
  qualifiedName: string;
  filePath: string;
  kind: string;
  startLine: number;
}

/** @ 引用补全候选项 */
export interface RefCandidate {
  label: string;
  detail: string;
  insertText: string;
}

// =============================================================================
// 插件管理相关类型
// =============================================================================

// 插件信息
export interface PluginInfo {
  name: string;
  description: string;
  enabled: boolean;
  version?: string;
  source?: "local" | "registry" | "git";
  category?: "skill" | "hook" | "command" | "subagent";
  config?: Record<string, unknown> | null;
}

// 启用/禁用插件请求
export interface TogglePluginRequest {
  name: string;
  enabled: boolean;
}

// 安装插件请求
export interface InstallPluginRequest {
  source: string;
  name?: string;
}

// 更新插件配置请求
export interface UpdatePluginConfigRequest {
  name: string;
  config: Record<string, unknown>;
}

// =============================================================================
// 持久化记忆 & 任务树
// =============================================================================

// 记忆分类
export type MemoryCategory =
  | "project"
  | "checkpoint"
  | "note"
  | "task_progress"
  | "decision";

// 记忆条目
export interface MemoryEntry {
  id: string;
  category: MemoryCategory;
  title: string;
  content: string;
  task_id: string | null;
  tags: string[];
  created_at: string;
  updated_at: string;
  reference_count: number;
}

// 记忆搜索结果
export interface MemorySearchResult {
  entry: MemoryEntry;
  rank: number;
}

// 任务状态
export type TaskStatus = "pending" | "in_progress" | "completed" | "cancelled";

// 任务优先级
export type TaskPriority = "low" | "medium" | "high" | "critical";

// 树形任务节点
export interface TaskNode {
  id: string;
  title: string;
  description: string;
  status: TaskStatus;
  priority: TaskPriority;
  children: TaskNode[];
  created_at: string;
}

// Agent 工作模式
export type AgentMode = "build" | "plan" | "compose" | "review" | "debug";

// 模式切换记录
export interface ModeTransition {
  from: AgentMode;
  to: AgentMode;
  at: string;
  reason: string | null;
}

// Max Mode 评分维度
export type ScoreDimension =
  | "correctness"
  | "completeness"
  | "code_quality"
  | "performance"
  | "readability"
  | "security";
