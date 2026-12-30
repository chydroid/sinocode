// =============================================================================
// 前端数据结构（DTO）
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 聊天消息数据（前端格式）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessageData {
    /// 消息稳定 id（#11 消息级反馈的定位键）。
    ///
    /// 只存在于 GUI DTO 层：`ChatMessage` 的协议序列化有意不输出 id，这里是
    /// 显式透出给前端的唯一入口；未派生时为空。
    pub id: Option<String>,
    /// 角色：user / assistant / system / tool
    pub role: String,
    /// 消息内容
    pub content: String,
    /// 工具调用列表
    pub tool_calls: Option<Vec<ToolCallData>>,
}

/// 图像输入（前端粘贴的图像，Base64 编码）
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ImageInput {
    /// MIME 类型，如 "image/png"、"image/jpeg"
    pub media_type: String,
    /// Base64 编码的图像数据（不含 data: 前缀）
    pub data: String,
}

/// 生图 / 视频模型连通性测试结果（GUI 设置页）。
#[derive(Debug, Clone, Serialize)]
pub struct MediaModelTestResult {
    pub success: bool,
    pub message: String,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_path: Option<String>,
}

// =============================================================================
// 任务图（M5 消费侧：GUI 前端 TaskGraphPanel）
// =============================================================================

/// 单任务前端行（扁平化 core 的 TaskRecord + 派生阻塞原因，避免 serde 标签漂移）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskGraphLineDto {
    pub id: String,
    pub kind: String,
    /// 状态机标签：pending/running/waiting/sleeping/completing/terminal
    pub state: String,
    /// 阶段名（仅前四种状态有）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// waiting 时等待的依赖任务 ID
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_on: Vec<String>,
    /// sleeping 的截止时间戳（毫秒）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sleeping_until_ms: Option<u64>,
    pub background: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abort_reason: Option<String>,
    pub restarts: u32,
    /// 终态结果（completed/failed/aborted）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome_message: Option<String>,
    /// 派生阻塞原因（missing_task/task_too_old/migration_failed/restart_limit）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<String>,
    /// 父任务 ID（`ownership = Task { parent }` 时才有；用于前端缩进展示子任务树）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// 会话任务图整体（摘要 + 任务行）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskGraphDto {
    pub total: usize,
    pub pending: usize,
    pub running: usize,
    pub waiting: usize,
    pub sleeping: usize,
    pub completing: usize,
    pub terminal: usize,
    pub blocked: usize,
    pub last_seq: Option<u64>,
    pub skipped: usize,
    pub lines: Vec<TaskGraphLineDto>,
}

/// E4: 排队的待处理消息
///
/// 当用户在 Agent 推理期间发送新消息时，消息会被入队，
/// 推理完成后自动处理队列中的下一条消息。
#[derive(Debug, Clone)]
pub struct QueuedMessage {
    /// 消息文本
    pub message: String,
    /// 附带图像（可选）
    pub images: Option<Vec<ImageInput>>,
    /// 指定模型（可选）
    pub model: Option<String>,
}

/// 工具调用数据（前端格式）
#[derive(Debug, Clone, Serialize)]
pub struct ToolCallData {
    /// 工具调用 ID
    pub id: String,
    /// 工具名称
    pub name: String,
    /// 工具参数（JSON 字符串）
    pub arguments: String,
}

/// 文件条目（前端格式）
#[derive(Serialize)]
pub(crate) struct FileEntry {
    /// 文件/目录名
    pub(crate) name: String,
    /// 完整路径
    pub(crate) path: String,
    /// 是否为目录
    pub(crate) is_dir: bool,
    /// 子条目（延迟加载）
    pub(crate) children: Option<Vec<FileEntry>>,
    /// 文件大小（字节），仅文件有
    pub(crate) size: Option<u64>,
}

// R11-F13: 删除未使用的 SessionInfo 死代码（会话元数据由 SessionMetadataFront 提供，后者已配置 camelCase）

/// 配置信息（前端格式）
#[derive(Serialize, Deserialize)]
pub(crate) struct AppConfig {
    pub(crate) model: String,
    #[serde(default)]
    pub(crate) default_model: String,
    pub(crate) default_provider: String,
    /// 每个提供商的明文 API Key 池（按优先级排序）。
    ///
    /// 配置里单把 key 仍以字符串落盘（`ApiKeyValues::Single`），这里统一摊平为数组，
    /// 前端不用区分两种形态。
    #[serde(default)]
    pub(crate) api_keys: HashMap<String, Vec<String>>,
    pub(crate) theme: String,
    pub(crate) language: String,
    #[serde(default)]
    pub(crate) tool_permissions: HashMap<String, String>,
    #[serde(default)]
    pub(crate) allowed_commands: Vec<String>,
    #[serde(default)]
    pub(crate) trusted_tools: Vec<String>,
    #[serde(default)]
    pub(crate) network_enabled: bool,
    #[serde(default)]
    pub(crate) strict_mode: bool,
    #[serde(default)]
    pub(crate) plan_mode: bool,
    #[serde(default)]
    pub(crate) auto_approve_low_risk: bool,
    #[serde(default)]
    pub(crate) permission_mode: String,
    #[serde(default)]
    pub(crate) show_international_models: bool,
    #[serde(default)]
    pub(crate) auto_switch_model: bool,
    #[serde(default)]
    pub(crate) max_iterations: usize,
    #[serde(default)]
    pub(crate) auto_review: bool,
    #[serde(default)]
    pub(crate) output_style: String,
    #[serde(default)]
    pub(crate) agent_effort_level: String,
    #[serde(default)]
    pub(crate) custom_instructions: String,
    #[serde(default)]
    pub(crate) server_host: String,
    #[serde(default)]
    pub(crate) server_port: u16,
    #[serde(default)]
    pub(crate) project_root: String,
    pub(crate) is_second_instance: bool,
    pub(crate) recent_projects: Vec<String>,
    #[serde(default)]
    pub(crate) context_window: usize,
    #[serde(default)]
    pub(crate) inference_timeout_secs: u64,
    #[serde(default)]
    pub(crate) agent_timeout_secs: u64,
    #[serde(default)]
    pub(crate) compaction_threshold: usize,
    #[serde(default)]
    pub(crate) stream_idle_timeout_secs: u64,
    #[serde(default)]
    pub(crate) thinking_only_timeout_secs: u64,
    #[serde(default)]
    pub(crate) no_content_wall_clock_timeout_secs: u64,
    /// Windows 默认命令体系：`git_bash` / `powershell`
    #[serde(default = "default_shell_kind")]
    pub(crate) default_shell: String,
    /// 渠道任务进度回发间隔（每 N 次迭代回发一条进度报告，0 = 关闭）。
    /// 默认 5。仅对消息渠道触发的任务生效。
    #[serde(default)]
    pub(crate) channel_progress_interval: usize,
    #[serde(default)]
    pub(crate) base_url: String,
    /// v1.0.597：设置页的「扩展思考」开关已移除，本字段仅作只读回显
    ///（配置文件中仍可手工/`/config set` 修改）。
    #[serde(default)]
    pub(crate) extended_thinking_enabled: bool,
    /// v1.0.597：设置页的「思考深度」下拉已移除，改为按任务难度自动定档；
    /// 本字段仅回显当前档位（`medium` 且预算未设置时表示「自动」）。
    #[serde(default)]
    pub(crate) thinking_effort_level: String,
    #[serde(default)]
    pub(crate) auto_lint_after_edit: bool,
    #[serde(default)]
    pub(crate) auto_test_after_edit: bool,
    #[serde(default)]
    pub(crate) auto_commit_after_task: bool,
    #[serde(default)]
    pub(crate) auto_fix_after_edit: bool,
    #[serde(default)]
    pub(crate) simple_model: String,
    #[serde(default)]
    pub(crate) complex_model: String,
    /// 「让AI自行选择」模式的模型顺序列表
    #[serde(default)]
    pub(crate) auto_select_models: Vec<String>,
    /// 「让AI自行选择」模式的兜底模型
    #[serde(default)]
    pub(crate) auto_fallback_model: String,
    #[serde(default)]
    pub(crate) reasoning_preview_len: usize,
    #[serde(default)]
    pub(crate) collapse_completed_process: bool,
    /// GUI 全局快捷键自定义绑定（JSON 对象，Record<action, chord>）；空对象表示恢复默认。
    /// 后端存储为 JSON 字符串，但 IPC 返回已解析的对象，与前端 `Record<string,string>` 对齐。
    #[serde(default)]
    pub(crate) gui_hotkeys: serde_json::Value,
    /// 聊天发送键模式：enter / ctrl_enter
    #[serde(default)]
    pub(crate) send_enter_mode: String,
    /// UI 自定义高亮色（#RRGGBB）；空串表示默认青色
    #[serde(default)]
    pub(crate) accent_color: String,
    // ── 飞书双向通知 ──
    #[serde(default)]
    pub(crate) feishu_enabled: bool,
    #[serde(default)]
    pub(crate) feishu_app_id: String,
    #[serde(default)]
    pub(crate) feishu_app_secret: String,
    #[serde(default)]
    pub(crate) feishu_target_open_id: String,
    #[serde(default)]
    pub(crate) feishu_timeout_minutes: u64,
    // ── 消息渠道（Webhook 机器人）──
    #[serde(default)]
    pub(crate) dingtalk_enabled: bool,
    #[serde(default)]
    pub(crate) dingtalk_webhook: String,
    #[serde(default)]
    pub(crate) wecom_enabled: bool,
    #[serde(default)]
    pub(crate) wecom_webhook: String,
    #[serde(default)]
    pub(crate) clawbot_enabled: bool,
    #[serde(default)]
    pub(crate) clawbot_webhook: String,
    // ── 消息渠道长连接凭证 ──
    #[serde(default)]
    pub(crate) dingtalk_client_id: String,
    #[serde(default)]
    pub(crate) dingtalk_client_secret: String,
    #[serde(default)]
    pub(crate) wecom_bot_id: String,
    #[serde(default)]
    pub(crate) wecom_bot_secret: String,
    #[serde(default)]
    pub(crate) clawbot_credentials: String,
    // ── QQ 官方机器人（WS 网关入站 + REST 被动回复出站） ──
    #[serde(default)]
    pub(crate) qq_enabled: bool,
    #[serde(default)]
    pub(crate) qq_app_id: String,
    #[serde(default)]
    pub(crate) qq_app_secret: String,
    // ── 任务型模型槽位：原样回显给设置页表单（此前缺字段导致重开设置页表单为空） ──
    #[serde(default)]
    pub(crate) image_model: sinocode_core::media::MediaModelConfig,
    #[serde(default)]
    pub(crate) video_model: sinocode_core::media::MediaModelConfig,
}

fn default_shell_kind() -> String {
    "git_bash".to_string()
}

/// 聊天请求（前端格式）
#[derive(Deserialize)]
pub(crate) struct FrontendChatRequest {
    pub(crate) message: String,
    pub(crate) model: Option<String>,
}

/// 聊天响应
#[derive(Serialize)]
pub(crate) struct ChatResponse {
    pub(crate) reply: String,
    pub(crate) model: String,
    pub(crate) tokens_used: u32,
}

/// 工具信息
#[derive(Serialize)]
pub(crate) struct ToolInfo {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) parameters: serde_json::Value,
    pub(crate) risk_level: String,
    pub(crate) category: String,
    pub(crate) permission_policy: String,
}

/// 执行工具请求
#[derive(Deserialize)]
pub(crate) struct ExecuteToolRequest {
    pub(crate) tool_name: String,
    pub(crate) arguments: serde_json::Value,
}

/// 执行工具响应
#[derive(Serialize)]
pub(crate) struct ExecuteToolResponse {
    pub(crate) result: serde_json::Value,
    pub(crate) success: bool,
}

/// 内联补全请求（前端格式）
#[derive(Deserialize)]
pub(crate) struct InlineCompletionRequest {
    pub(crate) file_path: String,
    pub(crate) content: String,
    pub(crate) cursor_line: usize,
    pub(crate) cursor_column: usize,
    pub(crate) language: Option<String>,
    pub(crate) context_lines: Option<usize>,
}

/// 内联补全响应（前端格式）
#[derive(Serialize)]
pub(crate) struct InlineCompletionResponse {
    pub(crate) completion: String,
    pub(crate) confidence: f64,
    pub(crate) model: String,
    pub(crate) latency_ms: u64,
}

/// 会话元数据（前端格式）
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionMetadataFront {
    pub(crate) id: String,
    pub(crate) title: Option<String>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    pub(crate) status: String,
    pub(crate) message_count: usize,
    pub(crate) model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent_session_id: Option<String>,
    /// v1.0.442：所属项目文件夹名（如 `novel_reader`）。
    ///
    /// 跨项目的「会话历史」面板用它给每条会话加前缀，避免同一个列表里
    /// 分不清哪几条属于当前项目、哪几条来自别的项目。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) project_folder: Option<String>,
    /// 是否已归档（GUI 标签右键「归档本对话」）。归档只是展示层标记：
    /// 会话仍保留在磁盘上，对话历史里照常列出并可重新加载。
    pub(crate) archived: bool,
}

/// 项目文件信息（用于 @file 引用补全）
#[derive(Serialize)]
pub(crate) struct ProjectFile {
    /// 相对路径（使用 / 分隔符）
    pub(crate) path: String,
    /// 文件名
    pub(crate) name: String,
}

/// 项目级提示词（项目根本地覆盖文件，如 SINOCODE.local.md）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectPrompt {
    /// 文件名（界面展示）
    pub(crate) file_name: String,
    /// 绝对路径
    pub(crate) path: String,
    /// 当前内容；文件不存在时为空
    pub(crate) content: String,
    /// 文件是否已存在（false 表示保存时新建）
    pub(crate) exists: bool,
}

#[derive(Deserialize)]
pub(crate) struct InlineEditRequest {
    pub(crate) file_path: String,
    pub(crate) selected_text: String,
    pub(crate) instruction: String,
    pub(crate) language: Option<String>,
}

/// 诊断信息（编辑器波浪线 + 问题面板）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiagnosticInfo {
    pub(crate) severity: String,
    pub(crate) message: String,
    pub(crate) line: u32,
    pub(crate) column: u32,
    pub(crate) end_line: u32,
    pub(crate) end_column: u32,
    pub(crate) code: Option<String>,
    /// R9-F13: 文件路径（前端 DiagnosticItem 接口要求此字段）
    pub(crate) file_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReplacePreview {
    pub(crate) file_path: String,
    pub(crate) line: u32,
    pub(crate) old_text: String,
    pub(crate) new_text: String,
}

/// 插件信息（前端格式）
#[derive(Serialize)]
pub(crate) struct PluginInfo {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) enabled: bool,
    /// 分类：command / subagent / skill / hook / package
    pub(crate) category: String,
    /// 来源：local / registry / git
    pub(crate) source: String,
    /// 版本
    pub(crate) version: String,
    /// 人类可读的安装来源行（`git <url> @ abc1234` / `market <名> @ abc1234` /
    /// `local`）；仅 `list_installed_packages` 会填，无安装记录的历史安装为 None
    /// ——不编造来源。序列化用 camelCase（sourceDetail）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_detail: Option<String>,
    /// 安装记录里有 `previous_commit` 时为 true——GUI 据此亮出「回滚到上一版」
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) can_rollback: bool,
}

/// 已安装技能简报（供输入框 @技能 引用补全，R-FIX-2026-10-12）
#[derive(Serialize)]
pub(crate) struct SkillBrief {
    pub(crate) name: String,
    pub(crate) description: String,
}

/// 仪表盘统计
#[derive(Serialize)]
pub(crate) struct DashboardStats {
    pub(crate) token_usage: TokenUsageStats,
    pub(crate) tasks: Vec<TaskInfo>,
    pub(crate) cost: CostEstimate,
    pub(crate) recent_activities: Vec<ActivityRecord>,
    /// 工具使用统计（来自会话事件中的真实工具调用记录）
    #[serde(default)]
    pub(crate) tool_usage: Vec<ToolUsageEntry>,
    /// 平均推理响应时间（毫秒），来自事件时间戳；无数据时为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) avg_response_ms: Option<f64>,
    /// 输出速度（TPS，tok/s）：仅统计有完整推理时长的输入/输出；
    /// 口径 = 推理输出 token 合计 / 推理总时长(秒)，与 avg_response_ms 同源。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tps: Option<f64>,
}

/// 工具使用统计条目
#[derive(Serialize, Clone)]
pub(crate) struct ToolUsageEntry {
    pub(crate) name: String,
    pub(crate) count: u64,
}

/// Token 使用统计。
///
/// `today/week/month` 为各区间输入+输出总 Token；另带每个区间的
/// 输入/输出/缓存命中与按模型拆分，供仪表盘"今日/本周/本月"卡片点击切换后，
/// 下方"输入/输出分配 / 输入命中 / 按模型分类"随所选区间联动。
///
/// **区间归属以 Token 实际消耗时刻（每条 InferenceComplete 的 created_at）为准**，
/// 而非会话创建时间——否则跨天续用的会话会让"今日"长期为 0。
#[derive(Serialize)]
pub(crate) struct TokenUsageStats {
    pub(crate) today: u64,
    pub(crate) week: u64,
    pub(crate) month: u64,
    pub(crate) today_input: u64,
    pub(crate) today_output: u64,
    #[serde(default)]
    pub(crate) today_cache_read: u64,
    pub(crate) week_input: u64,
    pub(crate) week_output: u64,
    #[serde(default)]
    pub(crate) week_cache_read: u64,
    pub(crate) month_input: u64,
    pub(crate) month_output: u64,
    #[serde(default)]
    pub(crate) month_cache_read: u64,
    pub(crate) today_models: HashMap<String, u64>,
    pub(crate) week_models: HashMap<String, u64>,
    pub(crate) month_models: HashMap<String, u64>,
}

/// 任务信息
#[derive(Serialize)]
pub(crate) struct TaskInfo {
    pub(crate) id: String,
    pub(crate) description: String,
    pub(crate) status: String,
    pub(crate) tokens_used: u64,
    pub(crate) created_at: String,
}

/// 用量核算统计（来自持久账本 `usage_accounting`，权威每日 JSONL + SQLite 投影）
#[derive(Serialize)]
pub(crate) struct UsageAccountingStats {
    pub(crate) today_input: u64,
    pub(crate) today_output: u64,
    pub(crate) today_cost: f64,
    pub(crate) month_date: String,
    pub(crate) month_input: u64,
    pub(crate) month_output: u64,
    pub(crate) month_cost: f64,
    pub(crate) all_input: u64,
    pub(crate) all_output: u64,
    pub(crate) all_cost: f64,
    /// 缓存命中的输入 Token（总计）
    pub(crate) cache_hit: u64,
    /// 缓存未命中的输入 Token（总计）
    pub(crate) cache_miss: u64,
    /// 按模型聚合（含 provider 与成本）
    pub(crate) by_model: Vec<ModelUsageEntry>,
}

/// 单模型用量条目
#[derive(Serialize)]
pub(crate) struct ModelUsageEntry {
    pub(crate) model: String,
    pub(crate) provider: String,
    pub(crate) prompt: u64,
    pub(crate) completion: u64,
    pub(crate) cost_usd: f64,
}

/// 成本估算
#[derive(Serialize)]
pub(crate) struct CostEstimate {
    pub(crate) today: f64,
    pub(crate) week: f64,
    pub(crate) month: f64,
    pub(crate) budget: Option<f64>,
    pub(crate) currency: String,
}

/// 活动记录
#[derive(Serialize)]
pub(crate) struct ActivityRecord {
    pub(crate) id: String,
    pub(crate) action: String,
    pub(crate) target: String,
    pub(crate) timestamp: String,
    pub(crate) tokens_used: u64,
}

/// 文件内容搜索结果
#[derive(Serialize)]
pub(crate) struct GrepResult {
    pub(crate) path: String,
    pub(crate) line: usize,
    pub(crate) preview: String,
}

/// 按需符号搜索结果（无预建索引，见 `fs::search_symbols`）
///
/// 字段名与前端 `gui/src/types/index.ts::SymbolInfo` 一一对应，
/// `#[serde(rename_all = "camelCase")]` 保证 `qualifiedName` / `filePath` /
/// `startLine` 的 wire 形态。
#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SymbolInfo {
    pub(crate) name: String,
    pub(crate) qualified_name: String,
    pub(crate) file_path: String,
    pub(crate) kind: String,
    pub(crate) start_line: usize,
}

/// Skill 搜索缓存类型
pub(crate) type SkillSearchCache =
    Arc<RwLock<HashMap<String, (std::time::Instant, Vec<SkillSearchResult>)>>>;

/// Skill 搜索结果
#[derive(Serialize, Clone, Debug)]
pub(crate) struct SkillSearchResult {
    /// Skill 名称
    pub(crate) name: String,
    /// Skill 描述
    pub(crate) description: String,
    /// 分类标签
    pub(crate) tags: Vec<String>,
    /// 触发条件
    pub(crate) triggers: Vec<String>,
    /// 匹配类型（name/tag/trigger/description）
    pub(crate) match_type: String,
}

/// MCP 服务器状态
#[derive(Serialize)]
pub(crate) struct McpServerStatus {
    /// 服务器名称
    pub(crate) name: String,
    /// 是否已连接
    pub(crate) connected: bool,
    /// 工具数量
    pub(crate) tool_count: usize,
    /// 传输类型 ("stdio" or "http")
    pub(crate) transport: String,
    /// 响应延迟（毫秒），仅连接成功时有值
    pub(crate) latency_ms: Option<u64>,
    /// 健康状态（watchdog 标记，false 表示最近健康检查失败）
    pub(crate) healthy: bool,
    /// 是否为用户按需 MCP（启用但空闲时 connected=false）
    pub(crate) on_demand: bool,
}
