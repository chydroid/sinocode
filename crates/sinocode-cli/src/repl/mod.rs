// =============================================================================
// SinoCode CLI - REPL 会话状态
// =============================================================================

use super::*;

mod controls;
pub(crate) mod pump;
mod review;
mod run;
pub(crate) mod setup;
mod status;

// =============================================================================
// REPL 会话状态
// =============================================================================

/// REPL 会话状态
///
/// 维护交互式会话的所有运行时状态，包括对话历史、
/// 模型路由器、工具执行器、配置等。
pub(crate) struct ReplSession {
    /// 对话历史
    pub(crate) messages: Vec<ChatMessage>,

    /// 模型路由器（替代单个 provider，支持多模型智能路由）
    pub(crate) router: ModelRouter,

    /// 工具执行器
    pub(crate) executor: Arc<ToolExecutor>,

    /// 工具定义列表（发送给模型用）
    pub(crate) tools: Vec<ToolDefinition>,

    /// 当前使用的模型名（用于显示）
    pub(crate) current_model: String,

    /// 是否 Plan 模式
    pub(crate) plan_mode: bool,

    /// Plan Mode 下记录的计划步骤
    pub(crate) planned_steps: Vec<sinocode_core::agent::PlannedStep>,

    /// 累计 Token 使用统计
    pub(crate) total_prompt_tokens: u64,
    pub(crate) total_completion_tokens: u64,
    /// 累计缓存读 Token（仅 provider 上报缓存时增长；`/status` 用它算命中率）
    pub(crate) total_cache_read_tokens: u64,

    /// 最大工具调用迭代次数
    pub(crate) max_tool_iterations: usize,

    /// 扩展思考配置
    pub(crate) extended_thinking: ExtendedThinkingConfig,

    /// 定时任务调度器（/schedule、/loop 与模型 schedule_* 工具共用同一实例）
    pub(crate) scheduler: sinocode_core::scheduler::SharedTaskScheduler,

    /// 跨进程触发宿主锁（与 TUI/GUI 的常驻 watcher 同一把锁）。
    ///
    /// `~/.sinocode/scheduled_tasks.json` 被多个宿主共享：若每个进程都推进任务表，
    /// 同一到期任务会被各触发一次（模型跑 N 遍、成本翻倍）。交互会话由
    /// `handle_interactive` 装配本字段：拿到锁的 REPL 才 `tick`，其余只
    /// `refresh_from_storage` 只读刷新 + 节流重抢。`None`（测试 / 未装配）按
    /// 唯一宿主处理，保持旧行为。
    pub(crate) trigger_host: Option<sinocode_core::scheduler::TriggerHost>,

    /// 输出风格
    pub(crate) output_style: OutputStyle,

    /// Agent 努力级别（Velocity 模式）
    /// 控制 Agent 的执行深度和成本
    pub(crate) agent_effort_level: AgentEffortLevel,

    /// Agent Loop 状态机引擎（核心执行引擎）
    /// 如果创建成功，process_user_message 将通过 AgentLoop 执行，
    /// 获得完整的审批、压缩、检查点等高级功能；
    /// 如果创建失败，降级为简化循环。
    pub(crate) agent_loop: Option<AgentLoop>,

    /// 子代理管理器（v1.0.405：CLI 接线）
    /// 存在时 task / run_subagents_parallel 由 AgentLoop 拦截并真正执行；
    /// 同时 run_subagents_parallel 已按需注册到 executor 的共享注册表。
    /// provider 未配置时为 None，对应工具不注册（避免注册即必败）。
    /// AgentLoop 重建（/model 切换、会话恢复）后需重新注入同一实例。
    pub(crate) subagent_manager: Option<Arc<SubagentManager>>,

    /// 审批决定的发送端（用于向 AgentLoop 发送审批结果）
    pub(crate) approval_tx: Option<tokio::sync::mpsc::Sender<ApprovalDecision>>,

    /// 项目根目录（用于 DreamingEngine 记忆提取等）
    pub(crate) project_dir: PathBuf,

    /// 用户级 MCP 按需中枢（v1.0.467：CLI 补齐 GUI 已有的用户 MCP 能力）
    /// GUI 设置页写入 `%APPDATA%\sinocode\mcp_servers.json` 的服务器（Tavily/Playwright 等）
    /// 此前 CLI 只读项目级 `.mcp.json`，用不上用户级配置。现挂 LazyUserMcpHub，
    /// 与 GUI 同款按需语义（冷启动 + schema 缓存暴露 + 空闲回收）。
    /// 会话结束需保留引用直到进程退出（Arc 内部持有 entries）。
    #[allow(dead_code)]
    pub(crate) lazy_user_mcp: Option<Arc<sinocode_tools::lazy_user_mcp::LazyUserMcpHub>>,

    /// Agent 是否正在运行（用于 Ctrl+C 中断判断）
    pub(crate) agent_running: Arc<AtomicBool>,

    /// 当前推理任务的取消令牌（仅在 agent_loop spawn 期间有效）
    ///
    /// Bug C1 修复：CLI Ctrl+C 之前只设 agent_running 标志，
    /// 但 run_single 循环从不读取此标志，导致中断信号被忽略。
    /// 现在在 spawn 前从 AgentLoop clone 一份令牌保存到这里，
    /// interrupt_agent 调用 token.cancel() 即可让 run_single 顶部
    /// 的 is_cancelled() 检查生效（见 agent/ run_single / run 循环顶部）。
    pub(crate) agent_cancel_token: Arc<std::sync::Mutex<Option<CancellationToken>>>,

    /// 自定义斜杠命令（从 .sinocode/commands/*.md 加载）
    pub(crate) custom_commands: Vec<CustomCommand>,

    /// 自定义 Agent 配置（从 .sinocode/agents/*.md 加载）
    pub(crate) custom_agents: Vec<CustomAgent>,

    /// 插件运行时（用于 Skills 元数据注入和 Skill 加载）
    pub(crate) plugin_runtime: Arc<RwLock<PluginRuntime>>,

    /// 当前会话 ID（用于自动保存和恢复）
    pub(crate) session_id: Option<String>,

    /// 当前会话标题（用于终端窗口标题；None = 还没有已命名会话）
    pub(crate) session_title: Option<String>,

    /// 上下文快照共享槽（CLI 补齐 GUI 同款接线，R-FIX-2026-10-26）
    ///
    /// AgentLoop 在压缩后 / 返回前把 `ContextSnapshot` 写进此槽
    /// （见 `AgentLoop::set_context_snapshot_store`），会话保存时读取落盘到
    /// `SessionData.context_snapshot`，`--resume` 时从落盘快照恢复，
    /// 使压缩历史（压缩摘要 / 分层摘要树 / 压缩次数）跨进程不丢。
    /// 此前 CLI 只恢复消息，压缩信息全部丢失（GUI 才有此接线）。
    pub(crate) context_snapshot: Arc<RwLock<Option<sinocode_core::context::ContextSnapshot>>>,

    /// 任务图宿主装配器（A2 接线，规划 M5「对外暴露」）。
    /// 持有 `SessionStore` + 本会话 `TaskGraphWatch`；装配后注入
    /// `AgentLoop`（`install_task_event_sink`）。未装配 / `--no-save`
    /// 时为 None：触发点静默跳过，行为与未启用任务图一致（零开销）。
    pub(crate) task_event_host: Option<std::sync::Arc<sinocode_core::task::TaskEventHost>>,

    /// 权限规则共享句柄（与 ToolExecutor 共享，支持运行时热更新）
    pub(crate) permission_rules: Arc<StdRwLock<PermissionRules>>,

    /// 沙箱守卫（与 GUI 同一份语义：网络访问/沙箱严格模式/危险命令硬检/
    /// 受保护文件/持久化「始终允许」规则）。由 `attach_sandbox_guard` 挂到
    /// 每次创建/重建的 AgentLoop 上；None = 未装配，行为与旧版一致。
    pub(crate) sandbox_guard: Option<Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>>>,

    /// 自动确认模式（--yes 标志）
    pub(crate) auto_approve: bool,

    /// Ambient 后台循环默认参数（config.toml 的 `[ambient]` 段）
    pub(crate) ambient_cfg: sinocode_core::config::AmbientSettings,

    /// 退出时不自动保存会话（--no-save 标志）
    pub(crate) no_save: bool,

    /// 设置中的模型上下文窗口（token，general.context_window），
    /// 子代理 token 预算取其 90%
    pub(crate) context_window: usize,

    /// R-FIX-2026-10-12（CLI 补齐）：config.agent 全量快照（AgentLoopConfig）。
    /// AgentLoop 创建/重建时以此为基底，使 permission_mode、auto_approve_low_risk、
    /// 超时族、压缩阈值、output_style、tool_permissions、自动化开关等配置全部生效；
    /// /style、/permissions mode 等会话内切换也同步改这里再重建引擎。
    pub(crate) agent_cfg: AgentLoopConfig,

    /// R-FIX-2026-10-12（CLI 补齐）：Agent 任务模式（build/plan/compose/review/debug），
    /// 与 GUI 的模式状态机对齐（/mode 查看/切换，set_agent_mode 注入引擎）。
    pub(crate) agent_task_mode: sinocode_core::agent_mode::AgentMode,

    /// 详细输出模式（--verbose 标志）
    pub(crate) verbose: bool,
}

/// 批量任务执行结果
pub(crate) struct BatchTaskResult {
    /// 任务描述
    pub(crate) task: String,
    /// 是否成功
    pub(crate) success: bool,
    /// 输出内容
    pub(crate) output: String,
    /// 错误信息（失败时）
    pub(crate) error: String,
}
