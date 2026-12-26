// =============================================================================
// SinoCode Core - Agent Loop 统一装配口（引擎归一 B0）
// =============================================================================
//
// 背景：四个前端各自装配 AgentLoop，GUI 是唯一同时调用 set_router /
// set_hook_manager 的生产路径；REPL / TUI / Server 分别漏接或手写循环，导致
// hooks（Gate deny/modify）与 ModelRouter failover 只在 GUI 生效（见
// performance-analysis.md §10 的「四前端不共用同一条循环」）。
//
// 本模块提供唯一装配函数 build_engine：把「必填的引擎能力」放成构造不变量
// —— router 与 hook_manager 不再是「记得就调」的可选 setter，而是在
// AgentLoop::new 之后无条件第一步注入。其余跨轮状态收敛成 EngineSpec 的可选
// 字段，避免每个前端重复 ~30 个 setter 的抄写。
//
// 单一实现原则（pi-benchmark-deep-dive.md §7.7）：引擎装配只此一份，前端只
// 负责渲染 / 输入 / 会话持久化。

use std::path::PathBuf;
use std::sync::Arc;

use sinocode_models::provider::ModelProvider;
use sinocode_models::router::ModelRouter;
use sinocode_models::types::{ChatMessage, ChatRequest, ChatResponse, EffortLevel};
use sinocode_plugins::hooks::HookManager;
use sinocode_sandbox::guard::SandboxGuard;

use crate::agent_mode::AgentMode;
use crate::goal_evaluator::GoalCondition;
use crate::subagent::SubagentManager;

use super::{AgentLoop, AgentLoopConfig, AgentLoopState};

/// 每轮构造 AgentLoop 所需的全部输入（引擎归一 B0）。
///
/// `config` / `provider` / `executor` / `router` / `hook_manager` 为必填；
/// 其余按前端能力可选，缺省与 `AgentLoop::new` 的默认行为一致。
/// 用 `Default` + 结构体更新语法组装可最小化各前端改动：
///
/// ```ignore
/// let spec = EngineSpec::new(config, provider, executor, router, hook_manager)
///     .with_project_root(root)
///     .with_messages(history);
/// let mut agent = build_engine(spec);
/// ```
#[derive(Clone)]
pub struct EngineSpec {
    /// Agent 运行配置（含 emit_tool_call_delta / emit_messages_synced 开关）
    pub config: AgentLoopConfig,
    /// 默认/回退用的绑定 provider（router 内部另有一份 provider map）
    pub provider: Arc<dyn ModelProvider>,
    /// 工具执行器（同时提供 context 的 cancellation_token）
    pub executor: Arc<sinocode_tools::executor::ToolExecutor>,
    /// 模型路由器：**必填**，提供 auto-select / failover / 模型恢复链
    pub router: ModelRouter,
    /// Hook 管理器：**必填**，提供 Gate deny/modify 与全部生命周期事件
    pub hook_manager: Arc<tokio::sync::RwLock<HookManager>>,
    /// 项目根（AGENTS.md / 任务树 / 技术栈检测）；默认 "."
    pub project_root: Option<PathBuf>,
    /// 会话 ID（软中断 steering / /compact 消费点依赖它）
    pub session_id: Option<String>,
    /// 历史消息（run() 会自行推入本轮用户消息）
    pub messages: Vec<ChatMessage>,
    /// 前端指定模型（覆盖 provider.default_model）
    pub override_model: Option<String>,
    /// 上下文压缩快照（跨轮/跨重建恢复）
    pub context_snapshot: Option<crate::context::ContextSnapshot>,
    /// 上下文快照回写槽
    pub context_snapshot_store:
        Option<Arc<tokio::sync::RwLock<Option<crate::context::ContextSnapshot>>>>,
    /// FSM 状态（会话恢复）
    pub loop_state: Option<AgentLoopState>,
    /// 沙箱守卫（strict_mode / network_enabled / 危险命令 / 路径越界）
    pub sandbox_guard: Option<Arc<tokio::sync::RwLock<SandboxGuard>>>,
    /// 任务图事件宿主
    pub task_event_sink: Option<Arc<dyn crate::task::TaskEventSink>>,
    /// 子代理管理器
    pub subagent_manager: Option<Arc<SubagentManager>>,
    /// 定时任务调度器（用户级持久化；`/schedule` `/loop` 与模型 `schedule_*` 工具共享）
    pub scheduler: Option<crate::scheduler::SharedTaskScheduler>,
    /// Skills 元数据（系统提示）
    pub skills_metadata: Option<String>,
    /// 目标条件（Goal Gate 收尾仲裁）
    pub goal_condition: Option<GoalCondition>,
    /// 思考级别
    pub effort_level: Option<EffortLevel>,
    /// Agent 模式（工具白名单）
    pub agent_mode: Option<AgentMode>,
    /// 是否安装实时历史镜像（GUI/REPL 中断回填用）
    pub install_messages_mirror: bool,
    /// 是否发送 MessagesSynced（TUI/Server 双副本前端用）
    pub emit_messages_synced: bool,
    /// 是否发送 ToolCallDelta（需要流式工具预览的前端用）
    pub emit_tool_call_delta: bool,
}

impl EngineSpec {
    /// 必填项构造器：router 与 hook_manager 显式入参，杜绝「忘记注入」。
    pub fn new(
        config: AgentLoopConfig,
        provider: Arc<dyn ModelProvider>,
        executor: Arc<sinocode_tools::executor::ToolExecutor>,
        router: ModelRouter,
        hook_manager: Arc<tokio::sync::RwLock<HookManager>>,
    ) -> Self {
        Self {
            config,
            provider,
            executor,
            router,
            hook_manager,
            project_root: None,
            session_id: None,
            messages: Vec::new(),
            override_model: None,
            context_snapshot: None,
            context_snapshot_store: None,
            loop_state: None,
            sandbox_guard: None,
            task_event_sink: None,
            subagent_manager: None,
            scheduler: None,
            skills_metadata: None,
            goal_condition: None,
            effort_level: None,
            agent_mode: None,
            install_messages_mirror: false,
            emit_messages_synced: false,
            emit_tool_call_delta: false,
        }
    }

    pub fn with_project_root(mut self, root: PathBuf) -> Self {
        self.project_root = Some(root);
        self
    }
    pub fn with_session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }
    pub fn with_messages(mut self, messages: Vec<ChatMessage>) -> Self {
        self.messages = messages;
        self
    }
    pub fn with_override_model(mut self, model: Option<String>) -> Self {
        self.override_model = model;
        self
    }
    pub fn with_messages_synced(mut self) -> Self {
        self.emit_messages_synced = true;
        self
    }
    pub fn with_tool_call_delta(mut self) -> Self {
        self.emit_tool_call_delta = true;
        self
    }
    pub fn with_messages_mirror(mut self) -> Self {
        self.install_messages_mirror = true;
        self
    }
    pub fn with_context_snapshot(mut self, snapshot: crate::context::ContextSnapshot) -> Self {
        self.context_snapshot = Some(snapshot);
        self
    }
    pub fn with_context_snapshot_store(
        mut self,
        store: Arc<tokio::sync::RwLock<Option<crate::context::ContextSnapshot>>>,
    ) -> Self {
        self.context_snapshot_store = Some(store);
        self
    }
    pub fn with_loop_state(mut self, state: AgentLoopState) -> Self {
        self.loop_state = Some(state);
        self
    }
    pub fn with_sandbox_guard(mut self, guard: Arc<tokio::sync::RwLock<SandboxGuard>>) -> Self {
        self.sandbox_guard = Some(guard);
        self
    }
    pub fn with_task_event_sink(mut self, sink: Arc<dyn crate::task::TaskEventSink>) -> Self {
        self.task_event_sink = Some(sink);
        self
    }
    pub fn with_subagent_manager(mut self, manager: Arc<SubagentManager>) -> Self {
        self.subagent_manager = Some(manager);
        self
    }
    pub fn with_scheduler(mut self, scheduler: crate::scheduler::SharedTaskScheduler) -> Self {
        self.scheduler = Some(scheduler);
        self
    }
    pub fn with_skills_metadata(mut self, metadata: String) -> Self {
        self.skills_metadata = Some(metadata);
        self
    }
    pub fn with_goal_condition(mut self, goal: GoalCondition) -> Self {
        self.goal_condition = Some(goal);
        self
    }
    pub fn with_effort_level(mut self, level: EffortLevel) -> Self {
        self.effort_level = Some(level);
        self
    }
    pub fn with_agent_mode(mut self, mode: AgentMode) -> Self {
        self.agent_mode = Some(mode);
        self
    }
}

/// 唯一装配口：构造 AgentLoop 并**强制**注入 router + hook_manager。
///
/// 顺序要点：`set_messages` 必须在 `install_messages_mirror` 之前（镜像初始化
/// 会按当前 messages 建快照）；`restore_from_context_snapshot` 在 set_messages
/// 之后（压缩摘要叠加在历史之上）。事件开关直接写进 config，保证由同一份
/// spec 驱动的每轮引擎行为一致。
pub fn build_engine(
    spec: EngineSpec,
) -> (
    AgentLoop,
    Option<Arc<tokio::sync::RwLock<Vec<ChatMessage>>>>,
) {
    let mut config = spec.config;
    config.emit_messages_synced = spec.emit_messages_synced;
    config.emit_tool_call_delta = spec.emit_tool_call_delta;
    // B5 全量复查：路由模式下 `step_infer` 用 router.route() 选模型，
    // `set_override_model` 只影响 model_name()/计费/提示词，不决定实际请求。
    // 故 override_model 必须同时写进 router.user_override，否则前端显式选的
    // 模型被静默忽略。fork_router 已设置同一值时这里是幂等覆盖。
    let override_model = spec.override_model.clone();

    let mut agent = AgentLoop::new(config, spec.provider, spec.executor);

    // ── 构造不变量：router 与 hook_manager 无条件第一步注入 ──
    let mut router = spec.router;
    if let Some(ref model) = override_model {
        router.set_user_override(Some(model.clone()));
    }
    agent.set_router(router);
    agent.set_hook_manager(spec.hook_manager);

    if let Some(root) = spec.project_root {
        agent.set_project_root(root);
    }
    if let Some(id) = spec.session_id {
        agent.set_session_id(id);
    }
    if !spec.messages.is_empty() {
        agent.set_messages(spec.messages);
    }
    let mirror = spec
        .install_messages_mirror
        .then(|| agent.install_messages_mirror());
    if let Some(model) = spec.override_model {
        agent.set_override_model(Some(model));
    }
    if let Some(store) = spec.context_snapshot_store {
        agent.set_context_snapshot_store(store);
    }
    if let Some(snapshot) = spec.context_snapshot.as_ref() {
        agent.restore_from_context_snapshot(snapshot);
    }
    if let Some(state) = spec.loop_state {
        agent.restore_loop_state(state);
    }
    if let Some(guard) = spec.sandbox_guard {
        agent.set_sandbox_guard(guard);
    }
    if let Some(sink) = spec.task_event_sink {
        agent.install_task_event_sink(sink);
    }
    if let Some(manager) = spec.subagent_manager {
        agent.set_subagent_manager(manager);
    }
    if let Some(scheduler) = spec.scheduler {
        agent.set_scheduler(scheduler);
    }
    if let Some(metadata) = spec.skills_metadata {
        agent.set_skills_metadata(metadata);
    }
    if let Some(goal) = spec.goal_condition {
        agent.set_goal_condition(goal);
    }
    if let Some(level) = spec.effort_level {
        agent.set_effort_level(level);
    }
    if let Some(mode) = spec.agent_mode {
        agent.set_agent_mode(mode);
    }

    (agent, mirror)
}

/// 从共享路由器派生一轮专用副本并设置用户模型覆盖。
///
/// 收编 GUI `chat.rs` 原先手抄 ~40 行的「new + 遍历 provider + 复制 config +
/// 复制 fallback + set_user_override」。`ModelRouter::clone` 已廉价共享
/// `Arc<dyn ModelProvider>` 与动态目录缓存、重置 per-call 路由状态，正是 per-turn
/// 语义。user_override 为 None 时不动配置（让 auto-select 生效）。
pub fn fork_router(base: &ModelRouter, user_override: Option<&str>) -> ModelRouter {
    let mut router = base.clone();
    if let Some(model) = user_override {
        router.set_user_override(Some(model.to_string()));
    }
    router
}

/// 把 PrepareRequest Gate 的判定/改写/上下文注入应用到一次性请求。
///
/// 与 run()/run_single() 的 `prepare_request_decision` 同一套语义，抽出供两个
/// 直连入口共用（单一实现，不抄第二份）。
async fn apply_prepare_request_gate(
    hook_manager: Option<&Arc<tokio::sync::RwLock<HookManager>>>,
    session_id: Option<&str>,
    mut request: ChatRequest,
) -> crate::error::CoreResult<ChatRequest> {
    use sinocode_plugins::hooks::HookContext;

    let Some(hm) = hook_manager else {
        return Ok(request);
    };
    let context = HookContext::new(sinocode_plugins::hooks::HookEvent::PrepareRequest)
        .with_session_id(session_id.unwrap_or("unknown").to_string());
    let results = {
        let hm = hm.read().await;
        hm.execute_hooks(sinocode_plugins::hooks::HookEvent::PrepareRequest, &context)
            .await
    };
    // B5 全量复查：Gate 判定必须看 `proceed` 本身。`results_denial_reason` 只
    // 返回拒绝理由文本，遇到 `proceed=false, reason=None`（SDK 扩展可构造）
    // 会漏判。`results_should_proceed` 才是权威谓词（all(proceed)）。
    if !sinocode_plugins::hooks::results_should_proceed(&results) {
        let reason = sinocode_plugins::hooks::results_denial_reason(&results)
            .unwrap_or("Hook 拒绝")
            .to_string();
        return Err(crate::error::CoreError::HookGateDenied(reason));
    }
    if let Some(patch) = results
        .iter()
        .find_map(|r| r.modified_input.clone().filter(|v| v.is_object()))
    {
        request = AgentLoop::apply_prepare_request_patch(request, patch);
    }
    let contexts: Vec<String> = results
        .iter()
        .filter_map(|r| r.additional_context.clone())
        .filter(|s| !s.trim().is_empty())
        .collect();
    if !contexts.is_empty() {
        request.messages.push(ChatMessage::user(format!(
            "<prepare-request-hook-context>\n{}\n</prepare-request-hook-context>",
            contexts.join("\n\n")
        )));
    }
    Ok(request)
}

/// 一次性直连请求的会话缓存键兜底（2026-12-26 缓存命中率专项）。
///
/// `/review` `/simplify` `/recap`、自动标题、GUI inline_edit 等直连路径与主
/// 循环共享同一会话历史前缀；不带 `prompt_cache_key` 时网关会把它们散列到
/// 不同缓存区，整段历史前缀白白 miss。默认键必须与主循环同格式（唯一格式
/// 化点 `cache_tracker::session_cache_key`）；调用方显式设置的键优先，
/// Gate 改写出的键同样保留。
fn with_session_cache_key(request: ChatRequest, session_id: Option<&str>) -> ChatRequest {
    match (request.prompt_cache_key.is_none(), session_id) {
        (true, Some(sid)) if !sid.trim().is_empty() => {
            request.with_prompt_cache_key(crate::cache_tracker::session_cache_key(sid))
        }
        _ => request,
    }
}

/// 一次性文本推理（引擎归一 B0/B1）：给 GUI 的 optimize_prompt / inline_edit /
/// recap 等直调路径补上 PrepareRequest Gate deny/modify 与 ModelRouter
/// failover，且**不跑工具循环、不落会话历史**。
///
/// 决策 2（用户）：GUI 一次性调用全部纳入 Gate 管控。
pub async fn gated_lightweight_chat(
    router: &ModelRouter,
    hook_manager: Option<&Arc<tokio::sync::RwLock<HookManager>>>,
    session_id: Option<&str>,
    request: ChatRequest,
) -> crate::error::CoreResult<ChatResponse> {
    let request = apply_prepare_request_gate(hook_manager, session_id, request).await?;
    let request = with_session_cache_key(request, session_id);
    // 推理 + failover：一次性调用常带显式模型（inline_completion 绑定快速模型），
    // 不能被自动路由覆盖。chat_with_fallback 保留 request.model 且按 provider
    // 冷却/回退链尝试；不跑工具循环、不落历史。
    router
        .chat_with_fallback(request)
        .await
        .map_err(|e| crate::error::CoreError::ModelError(e.to_string()))
}

/// 流式一次性推理（引擎归一 B2）：给 REPL /review /simplify /recap 这类
/// 「要实时看到输出、但不执行工具」的路径补 PrepareRequest Gate deny/modify +
/// router 路由，返回与 `route_and_chat_stream` 同形态的流，由调用方自行收集。
pub async fn gated_lightweight_chat_stream(
    router: &ModelRouter,
    hook_manager: Option<&Arc<tokio::sync::RwLock<HookManager>>>,
    session_id: Option<&str>,
    request: ChatRequest,
    route_input: &str,
) -> crate::error::CoreResult<
    Box<
        dyn futures::Stream<
                Item = sinocode_models::error::ModelResult<sinocode_models::types::ChatStreamChunk>,
            > + Unpin
            + Send,
    >,
> {
    let request = apply_prepare_request_gate(hook_manager, session_id, request).await?;
    let request = with_session_cache_key(request, session_id);
    router
        .route_and_chat_stream(route_input, request)
        .await
        .map_err(|e| crate::error::CoreError::ModelError(e.to_string()))
}

/// 绑定 provider 的一次性直连（引擎归一 B1）：health_check 这类「探测某个具体
/// provider/model 是否可达」的运维探针用，**不做 failover**（换到别的提供商
/// 成功会把不可达的探测误报成可达），但同样过 PrepareRequest Gate。
pub async fn gated_direct_chat(
    provider: &Arc<dyn ModelProvider>,
    hook_manager: Option<&Arc<tokio::sync::RwLock<HookManager>>>,
    session_id: Option<&str>,
    request: ChatRequest,
) -> crate::error::CoreResult<ChatResponse> {
    let request = apply_prepare_request_gate(hook_manager, session_id, request).await?;
    let request = with_session_cache_key(request, session_id);
    provider
        .chat(request)
        .await
        .map_err(|e| crate::error::CoreError::ModelError(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use sinocode_models::types::{ChatResponse, Choice, Usage};
    use sinocode_tools::executor::ToolExecutor;
    use sinocode_tools::registry::ToolRegistry;
    use sinocode_tools::types::ToolContext;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 探针 provider：不联网，仅记录是否被调用。
    struct ProbeProvider {
        called: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl ModelProvider for ProbeProvider {
        fn config(&self) -> &ProviderConfig {
            // 静态空配置；测试不走 default_model 以外路径。
            static CFG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();
            CFG.get_or_init(|| ProviderConfig::openai("probe-key"))
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        async fn chat(
            &self,
            _req: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            self.called.store(true, Ordering::SeqCst);
            Ok(ChatResponse {
                capture: Default::default(),
                id: "probe".into(),
                model: "probe-model".into(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("ok"),
                    finish_reason: "stop".into(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
    }

    #[allow(clippy::type_complexity)]
    fn test_parts() -> (
        AgentLoopConfig,
        Arc<dyn ModelProvider>,
        Arc<sinocode_tools::executor::ToolExecutor>,
        ModelRouter,
        Arc<tokio::sync::RwLock<HookManager>>,
    ) {
        let provider: Arc<dyn ModelProvider> = Arc::new(ProbeProvider {
            called: Arc::new(AtomicBool::new(false)),
        });
        let executor = Arc::new(ToolExecutor::new(
            Arc::new(ToolRegistry::default()),
            ToolContext::default(),
        ));
        let mut router = ModelRouter::new();
        router.add_provider("probe".to_string(), provider.clone(), None);
        router.set_default_provider("probe".to_string());
        let hook_manager = Arc::new(tokio::sync::RwLock::new(HookManager::new()));
        (
            AgentLoopConfig::default(),
            provider,
            executor,
            router,
            hook_manager,
        )
    }

    /// 构造不变量：build_engine 无条件注入 router + hook_manager。
    #[test]
    fn build_engine_always_wires_router_and_hooks() {
        let (config, provider, executor, router, hm) = test_parts();
        let (agent, mirror) = build_engine(EngineSpec::new(config, provider, executor, router, hm));
        assert!(agent.router().is_some(), "router 必须被注入");
        assert!(agent.has_hook_manager(), "hook_manager 必须被注入");
        assert!(mirror.is_none(), "未请求镜像时不应安装");
    }

    /// 事件开关写进 config；镜像按请求安装。
    #[test]
    fn build_engine_applies_event_flags_and_mirror() {
        let (config, provider, executor, router, hm) = test_parts();
        let spec = EngineSpec::new(config, provider, executor, router, hm)
            .with_messages_synced()
            .with_tool_call_delta()
            .with_messages_mirror();
        let (agent, mirror) = build_engine(spec);
        assert!(agent.config().emit_messages_synced);
        assert!(agent.config().emit_tool_call_delta);
        assert!(mirror.is_some(), "请求后应安装历史镜像");
    }

    /// fork_router 派生副本并只设置用户覆盖，不污染基础路由器。
    #[test]
    fn fork_router_sets_override_without_mutating_base() {
        let (_, _, _, base, _) = test_parts();
        let forked = fork_router(&base, Some("provider/foo"));
        assert_eq!(forked.user_override().as_deref(), Some("provider/foo"));
        assert_eq!(base.user_override(), None, "基础路由器不应被改动");
        assert_eq!(forked.provider_count(), base.provider_count());

        let untouched = fork_router(&base, None);
        assert_eq!(untouched.user_override(), None);
    }

    /// 新增事件不落盘，避免整份历史副本撑大会话 JSON。
    #[test]
    fn new_events_are_not_persisted() {
        use crate::agent::AgentStreamEvent;
        assert!(!AgentStreamEvent::ToolCallDelta {
            index: 0,
            id: None,
            name: Some("read_file".into()),
            arguments: None,
        }
        .should_persist());
        assert!(!AgentStreamEvent::MessagesSynced {
            messages: vec![],
            archived: vec![],
        }
        .should_persist());
    }

    /// 引擎归一 B2：run_turn 走完整 FSM 且可复用同一实例（REPL 长生命周期）。
    /// 连续两轮都能跑、内部历史不因 mem::take 被抽空、hooks/router 均在位。
    #[tokio::test]
    async fn run_turn_is_reusable_and_keeps_history() {
        let (config, provider, executor, router, hm) = test_parts();
        let (mut agent, _) = build_engine(EngineSpec::new(config, provider, executor, router, hm));
        assert!(agent.has_hook_manager());
        assert!(agent.router().is_some());

        let (out1, msgs1) = agent.run_turn("第一轮".into()).await.expect("第一轮");
        assert!(matches!(out1, crate::agent::AgentOutput::Text(_)));
        assert!(!msgs1.is_empty(), "第一轮应产出历史");
        assert!(
            !agent.messages().is_empty(),
            "run_turn 不应抽空引擎内部历史"
        );

        let (out2, msgs2) = agent.run_turn("第二轮".into()).await.expect("第二轮");
        assert!(matches!(out2, crate::agent::AgentOutput::Text(_)));
        assert!(
            msgs2.len() >= msgs1.len(),
            "第二轮历史应包含第一轮，证明实例可复用"
        );
        // B5 全量复查：iteration / max_iterations_nudge_injected 必须每轮归零，
        // 否则复用实例累计到 max_iterations 后，后续每个新回合第一轮就被判「达到
        // 最大迭代次数」而报废。
        assert_eq!(agent.loop_state().iteration, 0, "iteration 应每轮归零");
        assert!(
            !agent.loop_state().max_iterations_nudge_injected,
            "nudge 标志应每轮归零"
        );
    }

    /// 引擎归一 B2：Gate deny 时 gated_lightweight_chat 干净终止（不发起推理）。
    #[tokio::test]
    async fn gated_lightweight_chat_honors_deny_gate() {
        use sinocode_plugins::hooks::{Hook, HookEvent, HookMode, HookType};

        let (_config, _provider, _executor, router, hm) = test_parts();
        {
            let mut guard = hm.write().await;
            guard.register(Hook {
                name: "deny-all".into(),
                event: HookEvent::PrepareRequest,
                hook_type: HookType::Command,
                // 纯文本协议 `echo deny`：跨 cmd /C 与 sh 都稳定（JSON 载荷
                // 会被 cmd 的引号转义破坏，见 agent/tests/part2.rs 的 ptu_payload_command）。
                command: Some("echo deny".into()),
                prompt: None,
                agent_config: None,
                matcher: None,
                if_condition: None,
                enabled: true,
                status_message: None,
                timeout: Some(5),
                async_run: false,
                mode: Some(HookMode::Gate),
            });
        }
        let request = ChatRequest::new("probe-model", vec![ChatMessage::user("hello")]);
        let err = gated_lightweight_chat(&router, Some(&hm), Some("s1"), request)
            .await
            .expect_err("Gate 应拒绝");
        assert!(matches!(err, crate::error::CoreError::HookGateDenied(_)));
    }

    /// 记录收到请求的 prompt_cache_key 的探针 provider（缓存键接线回归用）。
    struct KeyProbeProvider {
        seen_keys: Arc<std::sync::Mutex<Vec<Option<String>>>>,
        streaming: bool,
    }

    #[async_trait::async_trait]
    impl ModelProvider for KeyProbeProvider {
        fn config(&self) -> &ProviderConfig {
            static CFG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();
            CFG.get_or_init(|| ProviderConfig::openai("probe-key"))
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        async fn chat(
            &self,
            req: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            self.seen_keys
                .lock()
                .unwrap()
                .push(req.prompt_cache_key.clone());
            Ok(ChatResponse {
                capture: Default::default(),
                id: "probe".into(),
                model: req.model.clone(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("ok"),
                    finish_reason: "stop".into(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        async fn chat_stream(
            &self,
            req: ChatRequest,
        ) -> sinocode_models::error::ModelResult<
            Box<
                dyn futures::Stream<
                        Item = sinocode_models::error::ModelResult<
                            sinocode_models::types::ChatStreamChunk,
                        >,
                    > + Unpin
                    + Send,
            >,
        > {
            self.seen_keys
                .lock()
                .unwrap()
                .push(req.prompt_cache_key.clone());
            if !self.streaming {
                return Err(sinocode_models::error::ModelError::UnsupportedFeature(
                    "流式输出".to_string(),
                ));
            }
            Ok(Box::new(futures::stream::empty()))
        }
    }

    fn key_probe_parts(
        streaming: bool,
    ) -> (ModelRouter, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let provider: Arc<dyn ModelProvider> = Arc::new(KeyProbeProvider {
            seen_keys: seen.clone(),
            streaming,
        });
        let mut router = ModelRouter::new();
        router.add_provider("probe".to_string(), provider, None);
        router.set_default_provider("probe".to_string());
        (router, seen)
    }

    /// 缓存命中率专项：三个 gated 一次性入口都必须给无键请求补会话缓存键，
    /// 且与主循环唯一格式化点同格式；否则 /review /recap 等重发整段历史的
    /// 请求被网关散列到别的缓存区，前缀全 miss。
    #[tokio::test]
    async fn gated_chats_default_to_session_cache_key() {
        let expected = crate::cache_tracker::session_cache_key("sid-42");
        let request = || ChatRequest::new("probe-model", vec![ChatMessage::user("hi")]);

        let (router, seen) = key_probe_parts(false);
        gated_lightweight_chat(&router, None, Some("sid-42"), request())
            .await
            .expect("lightweight 应成功");
        let provider = router.get_provider("probe").expect("probe provider");
        gated_direct_chat(provider, None, Some("sid-42"), request())
            .await
            .expect("direct 应成功");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[Some(expected.clone()), Some(expected.clone())],
            "非流式两个入口都必须携带会话缓存键"
        );

        let (router, seen) = key_probe_parts(true);
        let stream = gated_lightweight_chat_stream(&router, None, Some("sid-42"), request(), "hi")
            .await
            .expect("stream 应成功");
        drop(stream);
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[Some(expected)],
            "流式入口必须携带会话缓存键"
        );
    }

    /// 显式键优先；无会话 id（或空白 id）不得凭空造键。
    #[tokio::test]
    async fn gated_chats_preserve_explicit_key_and_skip_empty_session() {
        let (router, seen) = key_probe_parts(false);
        let explicit = ChatRequest::new("probe-model", vec![ChatMessage::user("hi")])
            .with_prompt_cache_key("caller-key");
        gated_lightweight_chat(&router, None, Some("sid-42"), explicit)
            .await
            .expect("显式键请求应成功");
        gated_lightweight_chat(
            &router,
            None,
            None,
            ChatRequest::new("probe-model", vec![ChatMessage::user("hi")]),
        )
        .await
        .expect("无会话请求应成功");
        gated_lightweight_chat(
            &router,
            None,
            Some("   "),
            ChatRequest::new("probe-model", vec![ChatMessage::user("hi")]),
        )
        .await
        .expect("空白会话请求应成功");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[Some("caller-key".to_string()), None, None],
            "显式键必须保留；无/空白会话 id 不得造键"
        );
    }
}
