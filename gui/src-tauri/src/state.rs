// =============================================================================
// 应用状态（AppState 定义、初始化与派生组件重建）
// =============================================================================

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use tauri::Emitter;
use tokio::sync::{mpsc, Mutex, RwLock};

use sinocode_core::agent::{AgentStreamEvent, ApprovalDecision};
use sinocode_core::agent_mode::ModeStateMachine;
use sinocode_core::config::SinoCodeConfig;
use sinocode_core::config_watcher::ConfigWatcher;
use sinocode_core::persistent_memory::PersistentMemoryStore;
use sinocode_core::session_store::{SessionStore, SessionStoreSearcher};
use sinocode_core::subagent::SubagentManager;
use sinocode_models::provider::{create_provider, ModelProvider, ProviderConfig};
use sinocode_models::router::{ModelRouter, RouterConfig, AUTO_MODEL_SELECT};
use sinocode_models::types::{ChatMessage as ModelChatMessage, EffortLevel};
use sinocode_plugins::runtime::{PluginRuntime, PluginRuntimeSkillLoader};
use sinocode_sandbox::config::SandboxConfig;
use sinocode_sandbox::guard::SandboxGuard;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;

use crate::dto::{QueuedMessage, SkillSearchCache};
use crate::{feishu, plugin_catalog, qq};

/// 运行中 Agent 的实时历史镜像句柄（双重 Arc/RwLock：外层可整体替换，内层供 Agent 写回）
pub type AgentMessagesMirror = Arc<RwLock<Option<Arc<RwLock<Vec<ModelChatMessage>>>>>>;

/// 应用全局状态
///
/// 持有所有核心引擎组件的引用，通过 Tauri 的 State 管理共享给 Commands。
#[derive(Clone)]
pub struct AppState {
    /// 全局配置
    pub config: Arc<RwLock<SinoCodeConfig>>,
    /// 会话存储
    pub session_store: Arc<SessionStore>,
    /// 模型路由器
    pub router: Arc<RwLock<ModelRouter>>,
    /// 工具执行器
    pub executor: Arc<ToolExecutor>,
    /// 沙箱守卫
    pub sandbox_guard: Arc<RwLock<SandboxGuard>>,
    /// 插件运行时
    pub plugin_runtime: Arc<RwLock<PluginRuntime>>,

    // ── Agent 集成字段 ──
    /// 当前会话的消息历史
    pub current_messages: Arc<RwLock<Vec<ModelChatMessage>>>,
    /// 当前会话 ID
    pub current_session_id: Arc<RwLock<Option<String>>>,
    /// 当前 Agent 运行期间收集的事件（供周期/停止时保存会话快照）
    /// 由 send_message 写入，stop_inference 读取用于中断前保存进度
    pub current_events: Arc<RwLock<Vec<AgentStreamEvent>>>,
    /// R9-F11: 当前会话元数据（resume_session 时从 SessionData 同步）
    pub current_session_meta: Arc<RwLock<Option<sinocode_core::session::SessionMeta>>>,
    /// 当前运行的 Agent 任务句柄（用于取消）
    pub agent_handle: Arc<RwLock<Option<tauri::async_runtime::JoinHandle<()>>>>,
    /// 当前运行中 Agent 的实时历史镜像句柄。
    ///
    /// `current_messages` 只在一轮正常结束时才由 Agent 回写，若用户在推理途中
    /// 插话/点停止（abort），本轮已产生的工具调用与结果就永远丢失——用户下一句
    /// "继续"时模型已不知道进度。send_message 安装此镜像，abort/停止时先取快照
    /// 回填 `current_messages`；正常结束后清空，避免覆盖最终回复。
    pub agent_messages_mirror: AgentMessagesMirror,
    /// 审批决定发送端
    pub approval_tx: Arc<RwLock<Option<mpsc::Sender<ApprovalDecision>>>>,
    /// ask_user 用户输入发送端（前端提交用户回答用）
    pub user_input_tx: Arc<RwLock<Option<mpsc::Sender<String>>>>,
    /// Agent 取消令牌（与 AgentLoop.cancellation_token 共享同一状态）
    /// 在 send_message 中创建 agent 后 clone 存入此处，
    /// cancel_chat 调用 token.cancel() 触发 WaitingApproval 优雅退出
    pub cancel_token: Arc<RwLock<Option<tokio_util::sync::CancellationToken>>>,
    /// 当前思考级别
    pub effort_level: Arc<RwLock<EffortLevel>>,
    /// MCP 客户端列表（共享，与 ToolExecutor/AgentLoop 共用同一 Arc）
    /// 每个 McpClient 独立包装在 Arc<Mutex<>> 中，支持细粒度并发
    pub mcp_clients: sinocode_tools::mcp::SharedMcpClients,
    /// 用户 MCP 按需连接中枢：启用的 MCP 启动不拉起，首次工具调用冷启动，
    /// 空闲超时（默认 300s，SINOCODE_MCP_IDLE_TIMEOUT_SECS 可覆盖）自动停用
    pub lazy_mcp: Arc<sinocode_tools::lazy_user_mcp::LazyUserMcpHub>,
    /// 子代理管理器（用于 task 工具、Review/Simplify 等子代理功能）
    pub subagent_manager: Arc<RwLock<Option<Arc<SubagentManager>>>>,
    /// Skill 搜索缓存（query → (timestamp, results)），TTL 5 分钟
    pub(crate) skill_search_cache: SkillSearchCache,
    /// 发送消息锁（防止并发 send_message 导致竞态条件）
    pub send_lock: Arc<tokio::sync::Mutex<()>>,
    /// E4: 待处理消息队列（FIFO）— 推理期间用户发送的消息会被排队，推理完成后自动处理
    pub pending_messages: Arc<tokio::sync::Mutex<VecDeque<QueuedMessage>>>,
    /// 检查点回调（跨会话共享，用于 DiffViewer 和回滚）
    pub checkpoint_callback:
        Arc<RwLock<Option<Arc<sinocode_core::checkpoint::CheckpointCallbackWrapper>>>>,
    /// 项目根目录（用于检查点管理器初始化）
    pub project_root: Arc<RwLock<String>>,
    /// v1.0.370: 启动时命令行 --project-root 参数的值（如果有）
    /// setup emit 和前端 useEffect 存在 race condition；
    /// 前端 mount 后可主动 query 此字段作为兜底
    /// 在 setup 钩子中由 run() 里解析到的 cli_project_root 写入
    pub cli_pending_project_root: Arc<RwLock<Option<String>>>,
    pub(crate) is_second_instance: bool,
    /// 本状态是否是「渠道回合专用视图」（见 [`AppState::channel_session_view`]）。
    ///
    /// 渠道回合与 GUI 共享进程级组件（句柄/锁/审批通道），但会话数据必须隔离。
    /// 视图态下不把渠道会话名写进任务栏窗口标题，也不向前端 emit agent-event
    /// （否则渠道对话会串进用户正在看的 GUI 会话）。
    pub(crate) channel_view: bool,
    // ── 新增模块 ──
    /// 仪表盘 session 级增量缓存（用 metadata.updated_at 校验）
    pub dashboard_session_cache: Arc<tokio::sync::Mutex<HashMap<String, DashboardSessionCache>>>,
    /// 持久化记忆存储（SQLite FTS5 + Markdown 双层存储）
    pub memory_store: Arc<RwLock<PersistentMemoryStore>>,
    /// Agent 模式状态机（Build/Plan/Compose/Review/Debug）
    pub mode_state: Arc<RwLock<ModeStateMachine>>,
    /// R21-FIX-004: 当前会话 Agent 运行时迭代计数（用于保存到 session 以恢复状态栏 Iter）
    pub current_iteration_count: Arc<RwLock<usize>>,
    /// R21-FIX-001: 当前会话工具调用决策状态（call_id → "accepted"/"rejected"）
    pub current_tool_call_decisions: Arc<RwLock<std::collections::HashMap<String, String>>>,
    /// M14: 配置文件热重载监听器（持有 notify watcher，drop 即停止监听）
    /// 通过 `Arc<Mutex<Option<ConfigWatcher>>>` 包装，便于在运行时替换或停止
    pub config_watcher: Arc<std::sync::Mutex<Option<ConfigWatcher>>>,
    /// G6: AppHandle 延迟注入槽位
    /// AppState::new 在 tauri::Builder 构建之前执行（block_on），此时无法获取
    /// AppHandle。通过此槽位在 tauri setup 钩子中延迟注入，使配置热重载任务
    /// 可以 emit 事件到前端。
    pub app_handle: Arc<std::sync::RwLock<Option<tauri::AppHandle>>>,

    /// 配置保存串行化互斥锁（**进程内**）
    ///
    /// 前端「保存模型」时通过 Promise.allSettled 并发发出多个 set_config 命令，
    /// 每个命令都要「重读 → 改 → 落盘」。此锁把它们在进程内串起来，避免同一窗口的
    /// 两个保存交错推进（跨进程串行由 `config_store` 的文件锁负责）。
    pub config_save_mutex: Arc<tokio::sync::Mutex<()>>,
    /// R21: HTML 文件预览临时 http 服务器句柄（关闭预览时 abort，切换/关 tab 时清理）
    pub(crate) preview_server: Arc<tokio::sync::Mutex<Option<PreviewServerHandle>>>,
    /// 当前会话的上下文快照（用于持久化）
    ///
    /// 在 AgentLoop 运行期间创建并保存，用于在关闭软件时保存上下文状态，
    /// 当软件重新打开时读取并恢复上下文状态，确保上下文压缩信息不会丢失。
    pub context_snapshot: Arc<RwLock<Option<sinocode_core::context::ContextSnapshot>>>,
    /// 用户通过 /goal set 显式注册的目标条件（跨轮持久于窗口生命周期）
    ///
    /// 每次构造 AgentLoop 时应用到引擎（set_goal_condition），Goal Gate 收尾
    /// 仲裁据此判定任务是否达成。此前 /goal 在 GUI 只是提示词增强，
    /// GoalEvaluator 从未拿到目标——注册链路是断的。
    pub goal_condition: Arc<RwLock<Option<sinocode_core::goal_evaluator::GoalCondition>>>,
    /// `/goal clear` 或事件流中的 `GoalUpdated(None)` 墓碑；构造 AgentLoop 时
    /// 禁止从旧 create_goal 历史复活目标。
    pub goal_restore_suppressed: Arc<RwLock<bool>>,
    pub feishu_bridge: Arc<feishu::FeishuBridge>,
    pub qq_bridge: Arc<qq::QQBridge>,
    /// 用户级定时任务表（对标 DSH host-owned tasks，持久化于
    /// ~/.sinocode/scheduled_tasks.json，跨 GUI/TUI/REPL 共享）。
    /// GUI 宿主在 setup 中 spawn 常驻 watcher（SchedulerRunner::start_dynamic_hosted），
    /// 靠触发宿主锁保证同一时刻只有一个宿主 tick；模型侧的 schedule_*
    /// 工具经 AgentLoop::set_scheduler 注入同一份表。
    pub scheduler: sinocode_core::scheduler::SharedTaskScheduler,

    /// 渠道输入队列：消息渠道长连接（钉钉/企微/ClawBot）收到的用户消息。
    ///
    /// 渠道侧 `ConnectorManager::forward` 优先 `try_send` 进**正在运行的** Agent
    /// 的 ask_user 通道（agent 处于等待态时即时消费）；agent 不在等待态（idle /
    /// 未启动 / 忙）时消息进此队列。`new_session` / `resume_session` 把队列里
    /// 待发的消息自动发成新一轮对话（对标 DSH host.ts `onChannelMessage` 的
    /// 「忙/空闲分流」：idle 时消息是**触发**新任务，而不是被丢弃）。
    /// 无界队列：渠道消息低频（人工发消息），无丢弃风险；仅消费第一条
    /// （`pop_channel_input` 原子弹出队首），保证同一时刻最多一条在途
    /// （前端在途时新消息继续排队，不丢不重）。
    ///
    /// 实际渠道消息队列在 `channel_connectors::ConnectorManager::channel_input`
    /// 中维护（与 `forward` / `pop_channel_input` 同模块），此处保留字段作为
    /// 备用入口（供外部直接访问），避免跨模块状态分裂。
    #[allow(dead_code)]
    pub channel_input: Arc<tokio::sync::Mutex<Vec<(String, std::time::SystemTime)>>>,

    /// 当前会话的插件按需 MCP 连接中枢（切换会话时旧 Hub 被 deactivate）
    pub on_demand_session: plugin_catalog::OnDemandSession,
    /// 最近一次调和得到的按需 MCP 表（包名 → 服务器）
    pub on_demand_table: Arc<RwLock<plugin_catalog::OnDemandTable>>,
    /// M5: 任务事件宿主（按 session_id 索引，防止 TaskEventHost 被 drop 后 watch 卸载）
    ///
    /// `TaskEventHost` 是引用计数的 watch 挂载源：只要它被 drop，
    /// `TaskGraphWatch` 的观察者计数归零 → 视图卸载 → 订阅失效。
    /// 因此必须由 AppState 长期持有，不能在 send_message 的局部作用域内创建后即丢弃。
    pub task_event_hosts:
        Arc<RwLock<std::collections::HashMap<String, Arc<sinocode_core::task::TaskEventHost>>>>,
}

// =============================================================================
// Dashboard session 级增量缓存（v1.0.310）
// =============================================================================

/// 单个 session 的仪表盘派生数据缓存
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct DashboardSessionCache {
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub tokens: (u64, u64),
    pub tool_usage: HashMap<String, u64>,
    pub tool_activities: Vec<(String, String, chrono::DateTime<chrono::Utc>)>,
    pub response_total_ms: f64,
    pub response_count: u64,
    /// 推理时段的输出 token 合计（仅统计有 start/complete 完整时长的推理），
    /// 用于计算输出速度 TPS = output_tokens / (推理总时长秒)。
    #[serde(default)]
    pub response_output_tokens: u64,
}

/// R21: HTML 预览临时 http 服务器句柄
///
/// 仅绑定 127.0.0.1 随机端口，服务该 HTML 文件所在目录（使相对引用的 CSS/JS/图片
/// 可再生），并在关闭预览时 abort 底层的 tokio 任务以释放端口。
pub(crate) struct PreviewServerHandle {
    /// 服务器运行任务（abort 即停止）
    pub(crate) task: tauri::async_runtime::JoinHandle<()>,
}

/// 根据沙箱网络/严格模式配置与项目根目录构建沙箱配置
///
/// 打开或恢复项目目录后，将项目根目录加入 `allowed_paths`，使项目内文件操作自动放行
/// （类似 VS Code 信任当前文件夹）。未设置项目根目录时回退到默认的 `.`。
pub(crate) fn build_sandbox_config(
    network_enabled: bool,
    strict_mode: bool,
    approval_policy: sinocode_sandbox::ApprovalPolicy,
    project_root: &str,
) -> SandboxConfig {
    let mut base = SandboxConfig {
        network_enabled,
        strict_mode,
        approval_policy,
        allowed_paths: vec![std::path::PathBuf::from(".")],
        ..Default::default()
    };
    if !project_root.is_empty() && project_root != "." {
        base.allowed_paths = vec![std::path::PathBuf::from(project_root)];
    }
    base
}

/// 解析本窗口的实际工作目录。
///
/// **纯函数，只读 `configured_root`，绝不修改持久化配置。**
///
/// 第二实例（已有窗口在跑）不恢复项目，用系统临时目录承载本窗口：
/// 不用 "." —— 那可能是 C:\ 或含巨型 target 目录的项目根，`PluginRuntime::new`
/// 递归扫描会栈溢出 / OOM（v1.0.368 加固）。
///
/// 历史 bug（v1.0.571 修复）：旧实现在第二实例分支里写
/// `config.general.project_root = None`。该 config 随后成为 `state.config`，而当时的
/// 每次保存都会把整份 config clone 落盘 —— 于是磁盘上的项目根被永久抹掉，下次正常
/// 启动读回 None，表现为「聊天记录还在（会话按 session 落盘、list_all_sessions
/// 跨项目），但项目根目录丢了」。本函数把「本窗口工作目录」与「持久化字段」彻底解耦。
///
/// v1.0.572 起保存改走 `AppState::mutate_config`（只写 delta），这类「内存里有脏值
/// 就会被顺手落盘」的隐患在机制上被堵死，本函数的第一道防线仍然保留。
/// 第二实例在用户打开项目前占用的临时工作目录。
///
/// 两处判定必须同源，否则字符串一漂移判断就失效：
/// - `resolve_working_dir` 用它作为本窗口工作目录；
/// - `expose_project_root` 用它判断「本窗口还没打开真正的项目」。
pub(crate) fn second_instance_placeholder_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("sinocode_second_instance")
}

pub(crate) fn resolve_working_dir(
    is_second_instance: bool,
    configured_root: Option<&str>,
) -> String {
    if is_second_instance {
        let temp = second_instance_placeholder_dir();
        // 确保目录存在——PluginRuntime::new 需要它（虽内部会 gracefully fallback，
        // 但提前创建能避免多余的 "目录不存在" warn 日志）
        let _ = std::fs::create_dir_all(&temp);
        return temp.to_string_lossy().to_string();
    }
    configured_root
        .map(|s| s.to_string())
        .unwrap_or_else(|| ".".to_string())
}

/// 本窗口工作根的**唯一派生口径**：`AppState::project_root` → executor 工作目录、
/// agent 项目根、工具相对路径解析基准。
///
/// 空串 / `.` / `./` 表示「本窗口还没有项目」，映射为 `.`（沿用历史兜底）。
///
/// # 绝不能用 `config.general.project_root` 兜底（2026-12-18 事故根因）
///
/// 该字段是**跨进程共享**的持久化值：窗口 B 打开项目会把它写盘，窗口 A 的
/// `ConfigWatcher` 随即把新值灌进 `state.config`。任何「按 config 现读」的路径
/// 都会在下一轮装配时把 A 的工作根换成 B 的项目。实测事故：窗口 A 打开
/// `D:\cq\LFM2[20250822]`，从桌面图标启动的第二个实例打开 `D:\cq\NewMir`，
/// 切回 A 后 A 的文件树 / 执行器根都变成了 NewMir —— 根因是 `send_message`
/// 装配段读了这个共享字段，并把它回写进 `state.project_root`（写一次即永久
/// 漂移：此后 `get_project_root` / `visible_project_root` 都认它）。
pub(crate) fn window_working_root(project_root: &str) -> String {
    if project_root.is_empty() || project_root == "." || project_root == "./" {
        ".".to_string()
    } else {
        project_root.to_string()
    }
}

/// 本窗口项目根对前端暴露的口径（`get_config.project_root` 的唯一来源）。
///
/// # 为什么不能直接返回 `config.general.project_root`
///
/// 该字段是**跨进程共享**的持久化值：多窗口下最后打开项目的窗口会把它写盘。
/// 若各窗口都读它，原窗口就会跟随新窗口打开的项目，表现为「原窗口根目录变了」
/// —— 这正是「从历史项目中打开」的第二个症状。
/// 本函数只认本窗口的 `state.project_root`，磁盘值的变动与别的窗口无关。
///
/// # 第二实例的占位目录
///
/// 第二实例在用户真正打开项目前，工作目录是占位临时目录
/// （见 `second_instance_placeholder_dir`）——它不是用户项目，对前端暴露为空，
/// 让标题栏/文件树按「空项目」渲染。用户通过「从历史项目中打开」或「打开文件夹」
/// 之后 `state.project_root` 变成真实项目，这里**必须返回它**，否则新窗口文件树
/// 永远是空的（历史 bug：旧实现对第二实例恒返回空串）。
pub(crate) fn expose_project_root(is_second_instance: bool, project_root: &str) -> String {
    if project_root.is_empty() || project_root == "." || project_root == "./" {
        return String::new();
    }
    if is_second_instance
        && std::path::Path::new(project_root) == second_instance_placeholder_dir().as_path()
    {
        return String::new();
    }
    project_root.to_string()
}

impl AppState {
    /// 本窗口项目根（对前端暴露的口径，规则见 `expose_project_root`）
    pub(crate) async fn visible_project_root(&self) -> String {
        let root = self.project_root.read().await.clone();
        expose_project_root(self.is_second_instance, &root)
    }

    /// 构造「渠道回合专用」的会话视图。
    ///
    /// 渠道消息（微信/飞书/QQ）是后台回合，不能复用窗口级的
    /// `current_messages` / `current_session_id` 等字段：旧实现直接把指针指向
    /// 渠道会话却不载入其历史，导致
    /// 1. GUI 当前会话的历史被写进渠道会话文件（串档）；
    /// 2. 渠道模型看到的是 GUI 的对话上下文；
    /// 3. 指针永久停在渠道会话上，用户 GUI 下一条消息写进渠道会话。
    ///
    /// 视图与宿主**共享**进程级组件（`agent_handle` / `send_lock` / 审批与
    /// ask_user 通道 / E4 队列），保证渠道回合仍与 GUI 回合串行、句柄可被
    /// 用户操作取消；只把**会话级字段**换成独立 Arc，渠道回合读写的永远是
    /// 自己的历史、事件、上下文快照与迭代计数。
    pub(crate) fn channel_session_view(&self) -> AppState {
        let mut view = self.clone();
        view.channel_view = true;
        view.current_messages = Arc::new(RwLock::new(Vec::new()));
        view.current_session_id = Arc::new(RwLock::new(None));
        view.current_events = Arc::new(RwLock::new(Vec::new()));
        view.current_session_meta = Arc::new(RwLock::new(None));
        view.current_iteration_count = Arc::new(RwLock::new(0));
        view.current_tool_call_decisions = Arc::new(RwLock::new(HashMap::new()));
        view.context_snapshot = Arc::new(RwLock::new(None));
        view.goal_condition = Arc::new(RwLock::new(None));
        view.goal_restore_suppressed = Arc::new(RwLock::new(false));
        view.agent_messages_mirror = Arc::new(RwLock::new(None));
        view
    }

    /// 初始化应用状态
    ///
    /// 加载配置、创建各核心组件。如果部分组件初始化失败，
    /// 使用降级方案（空实例）确保应用可以启动。
    pub async fn new(is_second_instance: bool) -> Result<Self, String> {
        // 工作区信任管理器先于配置加载初始化：未信任工作区的项目配置不参与加载
        sinocode_core::init_default_workspace_trust_manager();
        // 加载配置
        let mut config = SinoCodeConfig::load();
        // 消息渠道凭据：旧版本明文落盘的敏感字段迁移进系统凭据库，并从凭据库回填；
        // 发生迁移时把去明文后的配置重写回盘，确保配置文件不再残留明文。
        if crate::secret_store::migrate_legacy_and_hydrate(&mut config) {
            crate::config_store::rewrite_stripped(&config);
        }
        // 第二个窗口实例：不恢复上一个窗口正在使用的项目，显示空项目状态。
        // 注意：只影响**本窗口的工作目录**，绝不修改 `config.general.project_root`
        // （该字段是持久化值，见 `resolve_working_dir` 的注释）。
        let working_dir =
            resolve_working_dir(is_second_instance, config.general.project_root.as_deref());

        // 创建模型路由器（空，后续通过 rebuild_router 填充）
        // 遗留代码仅注册 openai/custom 类型，已移除；rebuild_router 支持全量提供商类型
        let router = ModelRouter::new();

        // 创建插件运行时（需在 ToolContext 之前创建，以便注入 skill_loader）
        let project_root = std::path::PathBuf::from(&working_dir);
        let workspace_trusted = sinocode_core::is_workspace_trusted(&project_root);
        let plugin_runtime = PluginRuntime::new(project_root.clone(), workspace_trusted)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("插件运行时初始化失败，使用空实例: {}", e);
                PluginRuntime::empty(std::path::PathBuf::from(&working_dir))
            });
        let plugin_runtime: Arc<RwLock<PluginRuntime>> = Arc::new(RwLock::new(plugin_runtime));

        // 创建工具执行器（注入 skill_loader，使 read_file 的 skill:// URI 与
        // Skill 元数据提示可用）
        let registry = Arc::new(ToolRegistry::default());

        let media_config = sinocode_core::media_tools::MediaToolConfig::from_config(&config);
        if let Err(e) = sinocode_core::media_tools::register_media_tools(
            &registry,
            media_config,
            std::path::PathBuf::from(&working_dir),
        ) {
            tracing::warn!("生图/视频工具注册失败: {}", e);
        }

        // 一等扩展（SDK / WASM）工具接线：与 CLI / server 同一入口，
        // 避免 GUI 里扩展只拦 hook、却拿不到自己声明的工具。
        let _ = plugin_runtime
            .read()
            .await
            .register_sdk_extension_tools(&registry);

        // v1.0.405：按需注册会话历史工具。GUI 入口下方会注入
        // SessionStoreSearcher（session_history_searcher: Some），
        // list_sessions / read_session_history 在 GUI 中真实可用，故在此注册；
        // CLI/server/headless 入口未接线（searcher=None，调用必败），不注册。
        if let Err(e) = registry.register_session_tools() {
            tracing::warn!("会话历史工具注册失败: {}", e);
        }

        // 注册运行时宿主扩展声明的自定义工具（差距 F：registerTool 落地）
        let extension_tools = plugin_runtime.read().await.extension_tools();
        if !extension_tools.is_empty() {
            if let Err(e) = registry.register_custom_tools(&extension_tools) {
                tracing::warn!("注册宿主扩展自定义工具失败: {}", e);
            } else {
                tracing::info!("已注册 {} 个宿主扩展自定义工具", extension_tools.len());
            }
        }

        // 提前创建 SessionStore：ToolContext 需注入 SessionStoreSearcher
        let session_store_raw = SessionStore::default_path().unwrap_or_else(|e| {
            tracing::error!("默认会话存储初始化失败，降级到系统临时目录: {}", e);
            let fallback_dir = std::env::temp_dir().join("sinocode_sessions_fallback");
            SessionStore::new(fallback_dir)
        });
        let session_store = Arc::new(session_store_raw);

        // 创建会话历史检索器，注入 ToolContext
        let history_searcher = Arc::new(SessionStoreSearcher::new(session_store.clone()));

        let tool_context = ToolContext {
            working_dir: working_dir.clone(),
            // C 机制（工具执行层风险拦截）与 B 机制（config.agent.plan_mode →
            // 提示词注入 / 批次拦截 / 计划写盘）同源派生：启动初值跟随配置，
            // 避免设置页勾上 Plan 后只有引擎侧生效、工具层却恒为 false 的分裂。
            plan_mode: Arc::new(std::sync::RwLock::new(config.agent.plan_mode)),
            skip_approval: false,
            permission_mode: Arc::new(std::sync::RwLock::new(config.agent.permission_mode.clone())),
            // 与 permission_mode 同源：脚本内嵌套调用按宿主同一阈值判定审批（S1）
            auto_approve_low_risk: Arc::new(std::sync::RwLock::new(
                config.agent.auto_approve_low_risk,
            )),
            timeout_ms: 30_000,
            max_file_read_size: 10 * 1024 * 1024,
            command_timeout_secs: 120,
            command_idle_timeout_secs: Arc::new(std::sync::RwLock::new(
                config.agent.command_idle_timeout_secs,
            )),
            default_shell: Arc::new(std::sync::RwLock::new(
                sinocode_tools::types::ShellKind::from_config(&config.agent.default_shell),
            )),
            os_sandbox_config: None,
            checkpoint_callback: Arc::new(std::sync::RwLock::new(None)),
            session_history_searcher: Some(history_searcher),
            skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(
                plugin_runtime.clone(),
            ))),
            output_callback: Arc::new(std::sync::RwLock::new(None)),
            allowed_commands: if config.general.allowed_commands.is_empty() {
                None
            } else {
                Some(config.general.allowed_commands.clone())
            },
            allowed_commands_override: Arc::new(std::sync::RwLock::new(None)),
            session_allowed_commands: Arc::new(std::sync::RwLock::new(
                std::collections::HashSet::new(),
            )),
            tool_timeouts: Default::default(),
            // R-FIX-2026-10-26（GUI 补齐 CLI 同款接线）：执行器读同一份权限规则
            // （用户级 ~/.sinocode/permissions.json + 项目级 settings.json）。
            // 此前恒为 Default::default()，用户在 CLI /permissions 里配的规则在 GUI
            // 里从不生效——同一个工具两个入口判定相反。
            permission_rules: sinocode_tools::permission_io::load_permission_rules(
                dirs::home_dir()
                    .map(|h| h.join(".sinocode").join("permissions.json"))
                    .as_deref(),
                Some(project_root.as_path()),
            ),
            protected_files: Default::default(),
            runtime_overrides: Default::default(),
            // v1.0.437：路径白名单（用户逐条确认，默认空）
            path_allowlist: Default::default(),
            current_tool_name: Default::default(),
            tool_exec_inflight: Default::default(),
            cancellation_token: tokio_util::sync::CancellationToken::new(),
            stdin_request_tx: None,
            file_fingerprints: Default::default(),
            lsp: config.lsp.clone(),
        };

        // 创建共享的 MCP 客户端列表（与 ToolExecutor/AgentLoop 共用同一 Arc）
        let mcp_clients: sinocode_tools::mcp::SharedMcpClients = Arc::new(Mutex::new(Vec::new()));

        let mut executor = ToolExecutor::new_with_policy(
            registry,
            tool_context,
            if config.agent.strict_tool_param_validation {
                sinocode_tools::validation::AdditionalPropertiesPolicy::Strict
            } else {
                sinocode_tools::validation::AdditionalPropertiesPolicy::Lenient
            },
        );
        // R13-DEP-009：应用入口显式开启 script store 的跨进程持久化。
        // 库层 `ToolExecutor::new` 有 100+ 调用点（含全部单元测试），
        // 默认落盘会污染开发者真实数据，故必须由应用层决定。
        executor.enable_script_store_persistence();
        executor.enable_job_persistence();
        let executor = Arc::new(executor);
        // set_mcp_clients 使用 &self（内部可变性），无需 Arc::get_mut
        executor.set_mcp_clients(mcp_clients.clone());

        // 用户 MCP 按需中枢：启动不连接，首次调用冷启动，空闲自动停用。
        // 超时默认 300s，可用环境变量 SINOCODE_MCP_IDLE_TIMEOUT_SECS 覆盖（60..=3600）。
        let idle_timeout = std::env::var("SINOCODE_MCP_IDLE_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(std::time::Duration::from_secs)
            .unwrap_or_else(|| std::time::Duration::from_secs(300));
        let idle_timeout = idle_timeout.clamp(
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(3600),
        );
        let lazy_mcp = sinocode_tools::lazy_user_mcp::LazyUserMcpHub::new(idle_timeout);
        executor.set_lazy_user_mcp_hub(lazy_mcp.clone());

        // 创建子代理管理器（需要 provider 和 executor）
        // 如果没有配置 provider，则 subagent_manager 为 None，task 工具将不可用
        let subagent_manager: Option<Arc<SubagentManager>> = {
            let default_provider_name = router.default_provider_name();
            if let Some(name) = default_provider_name {
                if let Some(provider) = router.get_provider(name) {
                    let manager = SubagentManager::with_router(
                        provider.clone(),
                        executor.clone(),
                        sinocode_core::fork_router(&router, None),
                    );
                    tracing::info!("子代理管理器已初始化（provider: {}）", name);
                    Some(Arc::new(manager))
                } else {
                    None
                }
            } else {
                None
            }
        };

        // v1.0.405：run_subagents_parallel 按需注册——仅在 SubagentManager
        // 已创建（默认 provider 已配置）时注册。未接线时 tools crate 内只有
        // "子代理管理器未初始化"的失败存根，注册即必败，故不注册。
        // registry 已移入 executor，经 executor.registry() 共享访问。
        if subagent_manager.is_some() {
            if let Err(e) = executor.registry().register_subagent_tools() {
                tracing::warn!("子代理工具注册失败: {}", e);
            }
        }

        // 创建会话存储
        //
        // 创建沙箱守卫
        // 启动时把**本窗口实际工作目录**加入 allowed_paths，授予默认沙箱权限。
        // 注意用 `working_dir` 而不是 `config.general.project_root`：第二实例的
        // working_dir 是临时目录，若按持久化字段授权，等于把上一个窗口的项目根
        // 也放进了新窗口的沙箱白名单（多窗口隔离失效）。
        let startup_root = working_dir.clone();
        let sandbox_config = build_sandbox_config(
            config.sandbox.network_enabled,
            config.sandbox.strict_mode,
            config.sandbox.approval_policy,
            &startup_root,
        );
        let mut sandbox_guard = SandboxGuard::new(sandbox_config);
        // 加载持久化审批规则（`~/.sinocode/approval_rules.json`），使"始终允许"的命令重启后仍生效
        sandbox_guard
            .permissions_mut()
            .load_persistent_rules(&startup_root);

        // 初始化持久化记忆存储（SQLite FTS5 + Markdown 双层存储）
        // 存储路径：<project_root>/.sinocode/memory/
        //
        // Bug Critical 修复：原先降级失败时使用 `.expect()` 直接 panic，
        // 会让 GUI 启动崩溃。改为继续降级到完全内存的空存储。
        let memory_store = {
            let memory_dir = std::path::PathBuf::from(&working_dir)
                .join(".sinocode")
                .join("memory");
            PersistentMemoryStore::open(&memory_dir).unwrap_or_else(|e| {
                tracing::warn!("持久化记忆存储初始化失败，使用降级方案（临时目录）: {}", e);
                let fallback_dir = std::env::temp_dir().join("sinocode_memory");
                PersistentMemoryStore::open(&fallback_dir).unwrap_or_else(|e2| {
                    tracing::error!("降级记忆存储初始化也失败，使用空存储: {}", e2);
                    // 兜底：使用一个保证存在的临时目录（每次启动新建）
                    let last_resort = std::env::temp_dir()
                        .join(format!("sinocode_memory_{}", std::process::id()));
                    PersistentMemoryStore::open(&last_resort).unwrap_or_else(|e3| {
                        tracing::error!("记忆存储完全初始化失败，最终降级为内存空实例: {}", e3);
                        // R15-F3: open_in_memory 返回 Result。
                        // 若内存 SQLite 也失败，说明 SQLite 库本身损坏，整个应用无法运行。
                        PersistentMemoryStore::open_in_memory().unwrap_or_else(|e4| {
                            panic!(
                                "SQLite 内存数据库初始化失败，应用无法继续运行: {} | 原始错误: {}",
                                e4, e3
                            )
                        })
                    })
                })
            })
        };

        // 初始化 Agent 模式状态机（默认 Build 模式）
        let mode_state = ModeStateMachine::new();

        // R21-FIX-004/001: 初始化运行时迭代计数和工具决策状态
        let current_iteration_count = Arc::new(RwLock::new(0usize));
        let current_tool_call_decisions = Arc::new(RwLock::new(std::collections::HashMap::<
            String,
            String,
        >::new()));

        // 启动时后台清理过期 .bak 备份（保留 30 天）
        session_store.spawn_backup_prune_task(30);

        // v1.0.410 修复：状态栏思考级别必须从配置初始化。
        // 旧实现硬编码 Medium，且每次发消息无条件 set_effort_level 覆盖 agent，
        // 导致设置页关闭扩展思考/修改深度后下一轮被重置为 enabled+Medium。
        let initial_effort = if config.agent.extended_thinking.enabled {
            config.agent.extended_thinking.effort_level.clone()
        } else {
            EffortLevel::None
        };

        let app_state = Self {
            config: Arc::new(RwLock::new(config)),
            session_store,
            router: Arc::new(RwLock::new(router)),
            executor,
            sandbox_guard: Arc::new(RwLock::new(sandbox_guard)),
            plugin_runtime,
            // Agent 集成字段
            current_messages: Arc::new(RwLock::new(Vec::new())),
            current_session_id: Arc::new(RwLock::new(None)),
            current_events: Arc::new(RwLock::new(Vec::new())),
            current_session_meta: Arc::new(RwLock::new(None)),
            agent_handle: Arc::new(RwLock::new(None)),
            agent_messages_mirror: Arc::new(RwLock::new(None)),
            approval_tx: Arc::new(RwLock::new(None)),
            user_input_tx: Arc::new(RwLock::new(None)),
            cancel_token: Arc::new(RwLock::new(None)),
            effort_level: Arc::new(RwLock::new(initial_effort)),
            mcp_clients,
            lazy_mcp,
            subagent_manager: Arc::new(RwLock::new(subagent_manager)),
            skill_search_cache: Arc::new(RwLock::new(HashMap::new())),
            send_lock: Arc::new(tokio::sync::Mutex::new(())),
            pending_messages: Arc::new(tokio::sync::Mutex::new(VecDeque::new())),
            checkpoint_callback: Arc::new(RwLock::new(None)),
            // 与 config 里的项目根保持一致（非第二实例即上次打开的项目）。
            // 旧实现固定写占位值 "."，导致 `get_project_root` 必须依赖「回退到
            // config」才拿得到真实根，而任何直接读 state.project_root 的代码
            // （session 过滤、fs 监听、MCP 插件根）都会拿到 GUI 进程 cwd（安装目录），
            // 表现为「项目根明明在，却查不到本项目会话 / 监听了错误的目录」。
            project_root: Arc::new(RwLock::new(working_dir.clone())),
            cli_pending_project_root: Arc::new(RwLock::new(None)),
            is_second_instance,
            channel_view: false,
            memory_store: Arc::new(RwLock::new(memory_store)),
            mode_state: Arc::new(RwLock::new(mode_state)),
            current_iteration_count,
            current_tool_call_decisions,
            config_watcher: Arc::new(std::sync::Mutex::new(None)),
            config_save_mutex: Arc::new(tokio::sync::Mutex::new(())),
            app_handle: Arc::new(std::sync::RwLock::new(None)),

            preview_server: Arc::new(tokio::sync::Mutex::new(None)),
            context_snapshot: Arc::new(RwLock::new(None)),
            goal_condition: Arc::new(RwLock::new(None)),
            goal_restore_suppressed: Arc::new(RwLock::new(false)),
            feishu_bridge: Arc::new(feishu::FeishuBridge::new()),
            qq_bridge: Arc::new(qq::QQBridge::new()),
            on_demand_session: Arc::new(RwLock::new(None)),
            on_demand_table: Arc::new(RwLock::new(HashMap::new())),
            dashboard_session_cache: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            task_event_hosts: Arc::new(RwLock::new(HashMap::new())),
            scheduler: Arc::new(std::sync::Mutex::new(
                sinocode_core::scheduler::TaskScheduler::load_user(),
            )),
            channel_input: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        };

        // 启动时重建路由器，注册所有已配置的提供商（支持全量提供商类型）
        app_state.rebuild_router().await;

        // ── M14: 启动配置文件热重载监听 ──
        // 监听 config.toml 变更，自动重载 config 并调用 rebuild_router 重建派生组件
        app_state.start_config_watcher();

        Ok(app_state)
    }

    /// M14: 启动配置文件热重载监听
    ///
    /// 监听 config.toml 变更，自动重载并调用 `rebuild_router()` 重建派生组件。
    /// 如果找不到配置文件，跳过监听（不影响应用启动）。
    fn start_config_watcher(&self) {
        let config_paths = SinoCodeConfig::config_watch_paths();
        if config_paths.is_empty() {
            tracing::info!("未找到配置文件，GUI 配置热重载未启用");
            return;
        }

        let initial_config = self
            .config
            .try_read()
            .map(|c| c.clone())
            .unwrap_or_default();
        let (watcher, mut rx) = ConfigWatcher::start_paths(config_paths.clone(), initial_config);

        // 将 watcher 存入 AppState 字段，确保存活到应用退出
        {
            // poisoning 恢复：若另一线程 panic 毒化 Mutex，仍取出 guard 继续执行
            // （GUI 启动期间不应因单点 panic 级联崩溃整个进程）
            let mut slot = self
                .config_watcher
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = Some(watcher);
        }

        let app_state = self.clone();
        // R16-DEEP-035: 统一使用 tauri::async_runtime::spawn
        tauri::async_runtime::spawn(async move {
            tracing::debug!("GUI 配置热重载任务已启动，监听: {:?}", config_paths);
            while rx.changed().await.is_ok() {
                let new_config = rx.borrow().clone();
                tracing::info!("GUI 收到配置热重载通知");

                // 1. 更新 config
                // 热重载读回的配置已被落盘前剥成空串（config_store.rs 的
                // strip_secrets_in_value），直接整体替换会把内存里的密钥抹掉：
                // 设置页密钥框变空、渠道桥拿到空 secret 判定「凭证未变」不重启，
                // 桥永久断到重启 App。与启动恢复（migrate_legacy_and_hydrate）
                // 同口径：先回填再替换。回填后的一份必须暴露给下游渠道桥，
                // 否则桥仍拿 new_config 的空 secret（bug-audit-2026-12-20 A）。
                let reload_cfg = {
                    let mut hydrated = new_config.clone();
                    crate::secret_store::hydrate_secrets(&mut hydrated);
                    *app_state.config.write().await = hydrated.clone();
                    hydrated
                };

                // 2. 重建 router（rebuild_router 内部会重建 SubagentManager）
                app_state.rebuild_router().await;
                tracing::info!("GUI 配置热重载：router 已重建");

                // 2.1 生图/视频工具执行体持有配置快照，配置变更后必须重注册，
                // 否则设置页保存了媒体模型但运行中的工具仍调用旧端点/旧密钥。
                let media_config =
                    sinocode_core::media_tools::MediaToolConfig::from_config(&new_config);
                let root = app_state.project_root.read().await.clone();
                let working_dir = if root.is_empty() || root == "." || root == "./" {
                    std::env::current_dir().unwrap_or_default()
                } else {
                    std::path::PathBuf::from(root)
                };
                if let Err(e) = sinocode_core::media_tools::refresh_media_tools(
                    app_state.executor.registry(),
                    media_config,
                    working_dir,
                ) {
                    tracing::warn!("GUI 配置热重载：媒体工具重注册失败: {}", e);
                }

                // 3. M14 加固：重建 sandbox_guard
                // 此前遗漏此步骤，导致用户修改 sandbox.network_enabled / sandbox.strict_mode
                // 后 GUI 的 sandbox_guard 仍是旧配置，热重载对沙箱行为无效。
                // 与 server main.rs 的 reload 逻辑对齐。
                // 同时将项目根目录纳入 allowed_paths，授予默认沙箱权限。
                //
                // 根必须取**本窗口**的根，不能读 `new_config.general.project_root`：
                // 多窗口共享同一份 config.toml，另一个窗口打开项目会把它写盘，
                // 跟随磁盘值会把本窗口的沙箱白名单换成别的窗口的项目（跨窗口串根）。
                let reload_root = {
                    let root = app_state.project_root.read().await.clone();
                    if root == "." || root == "./" {
                        String::new()
                    } else {
                        root
                    }
                };
                let new_sandbox_config = build_sandbox_config(
                    new_config.sandbox.network_enabled,
                    new_config.sandbox.strict_mode,
                    new_config.sandbox.approval_policy,
                    &reload_root,
                );
                {
                    let mut guard = app_state.sandbox_guard.write().await;
                    // 审计日志：替换守卫会连同旧 logger 的待写队列一起丢弃，先落盘。
                    if let Err(e) = guard.flush_audit().await {
                        tracing::warn!("GUI 配置热重载：旧沙箱审计日志落盘失败: {}", e);
                    }
                    *guard = SandboxGuard::new(new_sandbox_config);
                    guard.permissions_mut().load_persistent_rules(&reload_root);
                    tracing::info!("GUI 配置热重载：sandbox_guard 已重建");
                }

                // 4. G5 加固：同步 ToolContext.permission_mode 到 executor
                // start_config_watcher 此前完全不更新 executor.context，导致
                // 用户外部编辑 config.toml 修改 agent.permission_mode 后，
                // 热重载虽重建了 config/router/sandbox_guard，但 executor 仍使用旧
                // permission_mode，工具调用权限判定与配置不一致。
                // 与 set_config 命令（lib.rs:4383）的同步逻辑保持一致。
                {
                    let new_mode = new_config.agent.permission_mode.clone();
                    let mut mode_guard = app_state
                        .executor
                        .context()
                        .permission_mode
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    if *mode_guard != new_mode {
                        *mode_guard = new_mode;
                        tracing::info!("GUI 配置热重载：executor.permission_mode 已同步");
                    }
                }

                // 4.0b 审批阈值开关与 permission_mode 同源同步：脚本内嵌套调用
                // 按两者共同决定的阈值判定（S1），只同步一个会让热重载后口径分裂。
                {
                    let new_auto = new_config.agent.auto_approve_low_risk;
                    let mut auto_guard = app_state
                        .executor
                        .context()
                        .auto_approve_low_risk
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    if *auto_guard != new_auto {
                        *auto_guard = new_auto;
                        tracing::info!("GUI 配置热重载：executor.auto_approve_low_risk 已同步");
                    }
                }

                // 4.0c 默认命令体系热重载：外部编辑 config.toml 改 default_shell 后，
                // 执行器必须同步切换，否则设置页显示与真实 shell 不一致。
                {
                    let new_shell = sinocode_tools::types::ShellKind::from_config(
                        &new_config.agent.default_shell,
                    );
                    let ctx = app_state.executor.context();
                    if ctx.shell_kind() != new_shell {
                        ctx.set_shell_kind(new_shell);
                        tracing::info!("GUI 配置热重载：executor.default_shell 已同步");
                    }
                }

                // 4.1 v1.0.410：同步 allowed_commands 白名单到执行器热更句柄
                // （外部编辑 config.toml 场景；空列表与 None 均表示不限制）
                {
                    let cmds = if new_config.general.allowed_commands.is_empty() {
                        None
                    } else {
                        Some(new_config.general.allowed_commands.clone())
                    };
                    match app_state
                        .executor
                        .allowed_commands_override_handle()
                        .write()
                    {
                        Ok(mut g) => *g = cmds,
                        Err(e) => *e.into_inner() = cmds,
                    }
                    tracing::info!("GUI 配置热重载：executor.allowed_commands 已同步");
                }

                // 5. 飞书桥热重载：reload_config 此前仅在应用启动时被调
                //     （L11303 auto-init on app start），用户改完 feishu_enabled /
                //     app_id / app_secret 后保存到 config.toml → ConfigWatcher 触发
                //     热重载，但 router/sandbox 都重载了，唯独 feishu bridge 没重载，
                //     导致必须重启应用才能让新配置生效。补上这步后，用户改完启用
                //     开关或凭证即可实时生效（停旧 WS、重建 client、启新 WS）。
                {
                    let fc = feishu::FeishuConfig {
                        enabled: new_config.general.feishu_enabled,
                        app_id: new_config.general.feishu_app_id.clone(),
                        // 取 hydrate 后的密钥：new_config 来自磁盘且已被 strip 成空串
                        app_secret: reload_cfg.general.feishu_app_secret.clone(),
                        target_open_id: new_config.general.feishu_target_open_id.clone(),
                        timeout_minutes: new_config.general.feishu_timeout_minutes,
                    };
                    let bridge = app_state.feishu_bridge.clone();
                    tokio::spawn(async move {
                        bridge.reload_config(fc).await;
                    });
                    tracing::info!("GUI 配置热重载：feishu_bridge 已 reload_config");
                }

                // 5b. QQ 桥热重载：与飞书同因——用户改完 qq_enabled / app_id /
                //     app_secret 后保存到 config.toml → ConfigWatcher 触发热重载，
                //     桥不重载则必须重启应用才生效。
                {
                    let qc = qq::QQConfig {
                        enabled: new_config.general.qq_enabled,
                        app_id: new_config.general.qq_app_id.clone(),
                        // 取 hydrate 后的密钥：new_config 来自磁盘且已被 strip 成空串
                        app_secret: reload_cfg.general.qq_app_secret.clone(),
                        timeout_minutes: 30,
                    };
                    let bridge = app_state.qq_bridge.clone();
                    tokio::spawn(async move {
                        bridge.reload_config(qc).await;
                    });
                    tracing::info!("GUI 配置热重载：qq_bridge 已 reload_config");
                }

                // 6. G6 加固：通知前端配置已重载
                // 此前前端仅靠 Settings.tsx 派发的 DOM CustomEvent "config-changed"
                // 感知设置面板内的修改，无法感知外部编辑 config.toml 触发的热重载。
                // 通过 tauri 事件桥接：前端 useConfigReload hook 监听此事件，
                // 派发与 Settings.tsx 相同的 "config-changed" DOM CustomEvent，
                // 使所有监听该事件的组件（如 ChatPanel）统一刷新状态。
                if let Ok(handle_guard) = app_state.app_handle.read() {
                    if let Some(handle) = handle_guard.as_ref() {
                        let _ = handle.emit("config-reloaded", ());
                        tracing::debug!("GUI 配置热重载：已通知前端（config-reloaded）");
                    }
                }
            }
            tracing::debug!("GUI 配置热重载任务退出");
        });
    }

    /// G4: 停止配置文件热重载监听
    ///
    /// 将 ConfigWatcher slot 置为 None，触发级联 Drop：
    /// - ConfigWatcher 内部 notify watcher 被释放，停止监听文件变更
    /// - watcher 持有的 event_tx 被释放，rx.changed() 返回 Err 退出循环
    /// - reload 任务持有的 app_state Arc 引用计数减 1，避免"任务保留循环"
    ///
    /// 必须在窗口关闭时调用，否则 reload 任务会一直持有 Arc<AppState>，
    /// 导致 AppState 无法被释放（虽非经典 Arc 循环，但无法主动释放）。
    pub fn stop_config_watcher(&self) {
        // poisoning 恢复：即使先前某线程 panic 毒化 Mutex，仍允许取出 guard 停止 watcher
        let mut slot = self
            .config_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            *slot = None;
            tracing::info!("GUI 配置文件热重载监听已停止");
        }
    }

    /// G6: 注入 AppHandle
    ///
    /// 在 tauri setup 钩子中调用，使配置热重载任务可以 emit 事件到前端。
    pub fn set_app_handle(&self, handle: tauri::AppHandle) {
        // poisoning 恢复：RwLock 写锁毒化时仍允许注入 AppHandle
        let mut guard = self.app_handle.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(handle);
        tracing::debug!("GUI AppHandle 已注入 AppState");
    }

    /// 任务栏窗口名 = 当前会话名（见 `window_title` 模块头的需求说明）。
    ///
    /// 会话切换（resume/switch）、新会话首个名字产生（send_message 增量落盘）、
    /// 改名（/name）都必须经此同步；`session_title` 为 `None`/空白时保持现有
    /// 窗口标题不变（新会话还没名字 → 沿用「原来的名字」）。
    pub(crate) fn sync_session_window_title(&self, session_title: Option<&str>) {
        // 渠道回合是在后台跑的独立会话：绝不把它的名字写成任务栏窗口名，
        // 否则用户会看到窗口标题毫无理由地变成渠道会话标题。
        if self.channel_view {
            return;
        }
        let handle = self
            .app_handle
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(app) = handle {
            crate::window_title::apply_session_window_title(&app, session_title);
        }
    }

    /// 取一份「磁盘最新」的配置副本（用户级 → 项目级 → 环境变量覆盖）
    ///
    /// 供需要先做异步准备、再改配置的命令使用（典型：`set_config` 里路径
    /// canonicalize、重建沙箱守卫、重置会话状态都得 await）。普通同步改字段请直接用
    /// [`Self::mutate_config`]。
    pub(crate) async fn fresh_config(&self) -> SinoCodeConfig {
        let snapshot = self.config.read().await.clone();
        crate::config_store::load_latest(&snapshot)
    }

    /// 提交 `before → after` 的配置改动（**GUI 侧唯一的配置落盘出口**）
    ///
    /// `before` 必须是本次修改开始前 [`Self::fresh_config`] 取到的基线：落盘走三方
    /// 合并，只把「基线 → 目标」这一份差异叠到锁内重读到的最新配置上，别人的改动
    /// 不在差异里，因而不会被覆盖（详见 `config_store` 模块头）。
    ///
    /// 成功后 `state.config` 更新为「磁盘最新 + 本次改动」，调用方随后
    /// `rebuild_router()` 即可生效。
    pub(crate) async fn commit_config(
        &self,
        before: &SinoCodeConfig,
        after: SinoCodeConfig,
    ) -> Result<(), String> {
        // 进程内串行：同一窗口的两个命令并发保存时不至于各读各写（跨进程由文件锁负责）
        let _inproc = self.config_save_mutex.lock().await;
        let merged = crate::config_store::commit_delta(before, &after)?;
        // 内存对齐磁盘：merged 已经把别的窗口刚写的字段一并吸收进来
        *self.config.write().await = merged;
        Ok(())
    }

    /// 同步改字段 + 落盘（一步到位版 `fresh_config` + `commit_config`）
    ///
    /// 不要再用「`config.write()` 改字段 → `config.save()`」：那样写的是本进程的内存
    /// 快照，多窗口（多进程）并存时后写者会覆盖先写者刚写下的字段。
    ///
    /// 语义要点：
    /// - `mutate` 里的 `config` 是**本次保存开始时从磁盘重读的最新配置**，不是调用方
    ///   内存快照；因此「基于当前值做判断」（如 default_model 归属提供商切换）看到的是
    ///   最新事实。
    /// - `mutate` 返回 `Err` 时文件一个字节都不改，内存配置同样不动。
    pub(crate) async fn mutate_config<F, T>(&self, mutate: F) -> Result<T, String>
    where
        F: FnOnce(&mut SinoCodeConfig) -> Result<T, String>,
    {
        let _inproc = self.config_save_mutex.lock().await;
        let before = crate::config_store::load_latest(&self.config.read().await.clone());

        let mut after = before.clone();
        let result = mutate(&mut after)?;

        let merged = crate::config_store::commit_delta(&before, &after)?;
        *self.config.write().await = merged;
        Ok(result)
    }

    /// 从路由器获取默认提供商
    pub(crate) async fn get_default_provider(&self) -> Option<Arc<dyn ModelProvider>> {
        let router = self.router.read().await;
        let provider_name = router.default_provider_name()?;
        router.get_provider(provider_name).cloned()
    }

    /// 根据名称推断提供商类型
    ///
    /// 将 UI 中的下拉值（如 custom_openai / lmstudio）映射到内部 provider_type。
    pub(crate) fn provider_type_for_name(name: &str) -> String {
        match name.to_lowercase().as_str() {
            "openai" | "anthropic" | "deepseek" | "qwen" | "zhipu" | "wenxin" | "ollama"
            | "openrouter" | "groq" | "mistral" | "together" | "fireworks" | "cohere"
            | "moonshot" | "minimax" | "baichuan" | "stepfun" | "mimo" | "vllm" => {
                name.to_lowercase()
            }
            "lmstudio" | "custom_openai" | "custom" => "openai".to_string(),
            "custom_anthropic" => "anthropic".to_string(),
            other => other.to_lowercase(),
        }
    }

    /// 根据提供商类型与模型创建 ProviderConfig
    ///
    /// 返回 None 表示暂不支持的类型。api_key / secret_key 缺失时使用空字符串兜底，
    /// 由具体提供商在请求时返回认证错误，避免配置阶段直接失败。
    ///
    /// `custom_models` 为用户自定义的模型列表。只要非空就覆盖提供商默认模型列表，
    /// 用于自定义 OpenAI 格式提供商场景。
    pub(crate) fn build_provider_config(
        provider_type: &str,
        model: &str,
        api_key: Option<String>,
        secret_key: Option<String>,
        custom_models: &[String],
    ) -> Option<ProviderConfig> {
        let api_key = api_key.unwrap_or_default();
        let secret_key = secret_key.unwrap_or_default();
        let mut config = match provider_type.to_lowercase().as_str() {
            // v1.0.284 修复：自定义 OpenAI 兼容提供商（provider_type 为 custom/custom_openai/lmstudio）
            // 在编辑保存后仍能按 OpenAI 兼容协议路由，避免此前"编辑后提供商失效"的问题。
            "openai" | "mimo" | "custom" | "custom_openai" | "lmstudio" => {
                ProviderConfig::openai(api_key)
            }
            "anthropic" => ProviderConfig::anthropic(api_key),
            "deepseek" => ProviderConfig::deepseek(api_key),
            "qwen" => ProviderConfig::qwen(api_key),
            "zhipu" => ProviderConfig::zhipu(api_key),
            "wenxin" => ProviderConfig::wenxin(api_key, secret_key),
            "ollama" => ProviderConfig::ollama(model),
            "openrouter" => ProviderConfig::openrouter(api_key),
            "groq" => ProviderConfig::groq(api_key),
            "mistral" => ProviderConfig::mistral(api_key),
            "together" => ProviderConfig::together(api_key),
            "fireworks" => ProviderConfig::fireworks(api_key),
            "cohere" => ProviderConfig::cohere(api_key),
            "moonshot" => ProviderConfig::moonshot(api_key),
            "minimax" => ProviderConfig::minimax(api_key),
            "baichuan" => ProviderConfig::baichuan(api_key),
            "stepfun" => ProviderConfig::stepfun(api_key),
            "vllm" => ProviderConfig::vllm(model),
            _ => return None,
        };
        // 用户自定义模型列表：只要非空就覆盖默认模型列表。
        // 这样可以确保 OpenAI 兼容提供商（如 mimo、Ecloud 等自定义 OpenAI 提供商）
        // 不会显示 GPT 等国际模型。只有当用户没有配置 available_models 时，
        // 才使用提供商类型的默认模型列表。
        if !custom_models.is_empty() {
            config.available_models = custom_models.to_vec();
        }
        config.default_model = model.to_string();
        Some(config)
    }

    /// 根据当前配置重建模型路由器和子代理管理器
    ///
    /// 在 default_provider / api_key / base_url 等模型相关配置变更后调用，
    /// 使新配置无需重启应用即可生效。
    pub(crate) async fn rebuild_router(&self) {
        let config = self.config.read().await;
        let mut router = ModelRouter::new();

        // 收集所有需要注册的提供商条目（来自 providers 列表 + default_provider 兜底）
        struct ProviderEntryInfo {
            name: String,
            provider_type: String,
            model: String,
            base_url: Option<String>,
            available_models: Vec<String>,
        }
        let mut entries: Vec<ProviderEntryInfo> = config
            .general
            .providers
            .iter()
            .map(|e| {
                // 清洗可能被污染的模型字段（历史版本曾把 __sinocode_auto__ 误写入 model/available_models）：
                // - model 若为 __sinocode_auto__ 或为空，回退到第一个可用模型
                // - available_models 中过滤掉 __sinocode_auto__ 内部标记
                let available_models: Vec<String> = e
                    .available_models
                    .iter()
                    .filter(|m| m.as_str() != AUTO_MODEL_SELECT)
                    .cloned()
                    .collect();
                let model = if e.model == AUTO_MODEL_SELECT || e.model.is_empty() {
                    available_models.first().cloned().unwrap_or_default()
                } else {
                    // v1.0.557：存量坏数据自愈——历史版本曾把 provider/ 限定值再包
                    // 一层本提供商前缀写进 entry.model（magpie/magpie/auto/hy4free），
                    // is_model_available 的「default_model 恒可用」条款会让坏值
                    // 自我认领、原样发 API。与 core 的 create_provider_from_entry
                    // 同口径归一（剥到目录成员为止），两条构造路径行为必须一致。
                    sinocode_core::provider_config::normalize_entry_model(
                        &e.name,
                        &e.model,
                        &available_models,
                    )
                };
                ProviderEntryInfo {
                    name: e.name.clone(),
                    provider_type: e.provider_type.clone(),
                    model,
                    base_url: e.base_url.clone(),
                    available_models,
                }
            })
            .collect();
        let default_provider = config.general.default_provider.clone();
        if !default_provider.is_empty()
            && !entries
                .iter()
                .any(|e| e.name.to_lowercase() == default_provider.to_lowercase())
        {
            // 兜底条目同样要避免使用 __sinocode_auto__ 内部标记作为模型名
            let fallback_model = if config.general.default_model == AUTO_MODEL_SELECT {
                String::new()
            } else {
                config.general.default_model.clone()
            };
            entries.push(ProviderEntryInfo {
                name: default_provider.clone(),
                provider_type: Self::provider_type_for_name(&default_provider),
                model: fallback_model,
                base_url: None,
                available_models: Vec::new(),
            });
        }

        // 默认提供商的 model 若为空（被 __sinocode_auto__ 污染且无可用模型列表），
        // 回退到用户配置的简单/复杂任务模型，避免路由器中的默认模型为空字符串导致请求失败。
        if let Some(entry) = entries.iter_mut().find(|e| e.name == default_provider) {
            if entry.model.is_empty() {
                if !config.general.simple_model.is_empty()
                    && config.general.simple_model != AUTO_MODEL_SELECT
                {
                    entry.model = config.general.simple_model.clone();
                } else if !config.general.complex_model.is_empty()
                    && config.general.complex_model != AUTO_MODEL_SELECT
                {
                    entry.model = config.general.complex_model.clone();
                }
            }
        }

        for entry in entries {
            let ProviderEntryInfo {
                name,
                provider_type,
                model,
                base_url,
                available_models,
            } = entry;
            let keys = config.get_api_keys(&name);
            let secret_key = config
                .api_keys
                .get(&format!("{}_secret", name))
                .and_then(|values| values.first())
                .map(|key| key.to_string());
            let Some(mut provider_config) = Self::build_provider_config(
                &provider_type,
                &model,
                keys.first().cloned(),
                secret_key,
                &available_models,
            ) else {
                continue;
            };
            if let Some(url) = base_url {
                provider_config.base_url = url;
            }

            match create_provider(provider_config) {
                Ok(provider) => {
                    // 同一个提供商配了多把 key 时升级为轮换池。
                    //
                    // 这条 rebuild_router 路径是 GUI 自己的构造链路，没走 core 的
                    // create_provider_from_entry —— 判定与包装必须共用同一个函数，
                    // 否则「GUI 里配了多把 key、实际只有第一把生效」。
                    let provider = sinocode_core::config::with_key_pool(
                        &name,
                        &provider_type,
                        provider,
                        &keys,
                    );
                    let route_config = match provider_type.as_str() {
                        "anthropic" => Some(RouterConfig::anthropic()),
                        _ => None,
                    };
                    router.add_provider(&name, provider, route_config);
                    tracing::info!(
                        "已注册提供商: {} (类型: {}, 模型: {})",
                        name,
                        provider_type,
                        model
                    );
                }
                Err(e) => {
                    tracing::warn!("重建路由器时注册提供商 {} 失败: {}", name, e);
                }
            }
        }

        // 根据已注册提供商的实际模型设置 RouterConfig
        // 避免使用 RouterConfig::default() 中硬编码的 gpt-5-mini 等模型
        // （这些模型在 deepseek/qwen 等国内提供商中不存在，会导致自动路由失败）
        {
            // 用户配置的 simple_model / complex_model 始终生效（即使默认提供商模型列表为空），
            // 避免因 available_models 为空而跳过整段逻辑、回退到空的默认 RouterConfig。
            let mut auto_simple = config.general.simple_model.clone();
            let mut auto_complex = config.general.complex_model.clone();

            let default_name = router.default_provider_name().map(|s| s.to_string());
            if let Some(ref name) = default_name {
                if let Some(p) = router.get_provider(name) {
                    let models = &p.config().available_models;
                    if !models.is_empty() {
                        let primary = models[0].clone();
                        // 仅当用户未显式配置时才自动检测：
                        // - simple 优先选择带有 "flash" / "mini" / "turbo" / "haiku" 的轻量模型
                        if auto_simple.is_empty() {
                            auto_simple = models
                                .iter()
                                .find(|m| {
                                    let ml = m.to_lowercase();
                                    ml.contains("flash")
                                        || ml.contains("mini")
                                        || ml.contains("turbo")
                                        || ml.contains("haiku")
                                        || ml.contains("speed")
                                        || ml.contains("air")
                                })
                                .or_else(|| models.iter().find(|m| m.as_str() != primary.as_str()))
                                .cloned()
                                .unwrap_or_else(|| primary.clone());
                        }
                        // - complex 用第一个（通常是旗舰模型）
                        if auto_complex.is_empty() {
                            auto_complex = primary.clone();
                        }
                    }
                }
            }

            // exploration 与 simple 相同；若 simple 为空则回退到 complex
            let exploration = if auto_simple.is_empty() {
                auto_complex.clone()
            } else {
                auto_simple.clone()
            };

            let route_cfg = RouterConfig {
                simple_model: auto_simple,
                medium_model: auto_complex.clone(),
                complex_model: auto_complex,
                exploration_model: exploration,
                user_override: None,
                auto_select_models: config.general.auto_select_models.clone(),
                auto_fallback_model: config.general.auto_fallback_model.clone(),
            };
            tracing::info!(
                "已为路由器设置 RouterConfig: simple={}, medium={}, complex={}, 自动选择链={:?}, 兜底={}",
                route_cfg.simple_model,
                route_cfg.medium_model,
                route_cfg.complex_model,
                route_cfg.auto_select_models,
                route_cfg.auto_fallback_model
            );
            router.set_router_config(route_cfg);
        }

        if router.provider_count() == 0 {
            tracing::warn!("重建路由器后未配置任何模型提供商，AI 聊天功能将不可用");
        }
        // 设置默认提供商为当前配置项
        if !config.general.default_provider.is_empty() {
            router.set_default_provider(config.general.default_provider.clone());
        }
        if !config.general.fallback_models.is_empty() {
            router.set_fallback_models(config.general.fallback_models.clone());
        }
        drop(config);

        // 更新路由器
        {
            let mut router_guard = self.router.write().await;
            *router_guard = router;
        }

        // 重建子代理管理器（依赖默认 provider）
        let new_manager: Option<Arc<SubagentManager>> = {
            let router = self.router.read().await;
            let default_provider_name = router.default_provider_name();
            if let Some(name) = default_provider_name {
                if let Some(provider) = router.get_provider(name) {
                    let manager = SubagentManager::with_router(
                        provider.clone(),
                        self.executor.clone(),
                        sinocode_core::fork_router(&router, None),
                    );
                    tracing::info!("子代理管理器已重建（provider: {}）", name);
                    Some(Arc::new(manager))
                } else {
                    None
                }
            } else {
                None
            }
        };
        // 与启动路径保持一致：provider 可用后补注册 run_subagents_parallel
        // （幂等，已注册时跳过），下一个会话的 AgentLoop 工具快照即包含它。
        // 须在 new_manager 移入 AppState 之前判定。
        if new_manager.is_some() {
            if let Err(e) = self.executor.registry().register_subagent_tools() {
                tracing::warn!("子代理工具注册失败: {}", e);
            }
        }
        {
            let mut mgr_guard = self.subagent_manager.write().await;
            *mgr_guard = new_manager;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        expose_project_root, resolve_working_dir, second_instance_placeholder_dir,
        window_working_root, SinoCodeConfig,
    };

    /// 回归护栏（v1.0.571）：第二实例不得改动持久化项目根。
    ///
    /// 旧实现把 `config.general.project_root` 置 None 来表达「本窗口不恢复项目」，
    /// 而该 config 就是 state.config，任何一次 save 都会把 None 写盘，导致用户
    /// 下次正常启动时项目根目录凭空消失（会话仍在，因为会话按 session 落盘）。
    #[test]
    fn second_instance_does_not_inherit_previous_project() {
        let configured = "D:/develop/sinocode";
        let working = resolve_working_dir(true, Some(configured));
        // 工作目录切到临时目录（多窗口隔离），不继承上个窗口的项目根；
        // 持久化字段由调用方原样保留，任何 save 都不会把它写没。
        assert!(
            working.contains("sinocode_second_instance"),
            "第二实例应使用独立临时目录，实际: {working}"
        );
        assert_ne!(working, configured, "第二实例不应沿用上个窗口的项目根");
    }

    /// 第一实例必须沿用配置里的项目根，否则启动即丢项目。
    #[test]
    fn first_instance_uses_configured_root() {
        assert_eq!(
            resolve_working_dir(false, Some(r"D:/develop/sinocode")),
            r"D:/develop/sinocode"
        );
    }

    /// 从未打开过项目时保持既有占位语义（"."），供 `window_working_root` 压成占位根。
    #[test]
    fn first_instance_falls_back_to_placeholder() {
        assert_eq!(resolve_working_dir(false, None), ".");
    }

    /// 回归护栏（2026-12-18 跨窗口串根）：工作根只由本窗口状态派生。
    ///
    /// 事故：窗口 A 打开 `D:\cq\LFM2[20250822]`，从桌面图标起的第二个实例打开
    /// `D:\cq\NewMir`（写盘 `project_root`）；A 的 ConfigWatcher 把共享值灌进
    /// `state.config`，`send_message` 装配段照它取根并回写 `state.project_root`，
    /// A 的根从此永久是 NewMir。派生口径必须把「没打开项目」压成 "."，绝不出现
    /// 「去问 config 要根」的分支。
    #[test]
    fn window_working_root_never_reads_shared_config() {
        // 没打开项目的三种占位写法统一压成 "."（而不是磁盘上的项目根）
        for placeholder in ["", ".", "./"] {
            assert_eq!(
                window_working_root(placeholder),
                ".",
                "占位值 {placeholder:?} 必须映射为占位根，不能回退共享 config"
            );
        }
        // 真实根原样透传（不二次 canonicalize：set_config 已规范化）
        assert_eq!(
            window_working_root(r"D:\cq\LFM2[20250822]"),
            r"D:\cq\LFM2[20250822]"
        );
        // 另一个窗口的项目根与本函数无关：入参是本窗口的 state.project_root
        assert_ne!(window_working_root("."), r"D:\cq\NewMir");
    }

    /// 回归护栏：「从历史项目中打开」的新窗口必须能显示项目文件树。
    ///
    /// 旧实现 `get_config` 对第二实例恒返回空 `project_root`（本意只是「不恢复项目」），
    /// 于是新窗口用 `--project-root` 成功打开项目后，前端收到 `config-changed`
    /// 再读 `get_config` 仍拿到空串，FileTree 把根清空 —— 用户看到的就是
    /// 「新窗口资源管理器是空的」。
    #[test]
    fn second_instance_exposes_root_once_project_is_opened() {
        let opened = r"D:\develop\sinocode";
        assert_eq!(
            expose_project_root(true, opened),
            opened,
            "第二实例打开项目后必须对前端暴露该根"
        );
    }

    /// 第二实例尚未打开项目时，占位临时目录不得当成用户项目暴露。
    #[test]
    fn second_instance_hides_placeholder_root() {
        let placeholder = second_instance_placeholder_dir()
            .to_string_lossy()
            .to_string();
        assert_eq!(expose_project_root(true, &placeholder), "");
    }

    /// 第一实例的项目根照原样暴露；空值/占位值仍按「未打开项目」处理。
    #[test]
    fn first_instance_exposes_window_root() {
        assert_eq!(
            expose_project_root(false, r"D:\develop\sinocode"),
            r"D:\develop\sinocode"
        );
        assert_eq!(expose_project_root(false, "."), "");
        assert_eq!(expose_project_root(false, ""), "");
    }

    /// 端到端复现历史 bug：第二实例启动后任意一次配置保存，项目根必须原样保留。
    ///
    /// 这正是用户报的「聊天记录在、项目根目录丢了」：旧实现在第二实例分支把
    /// `project_root` 置 None，随后 `set_config` / 状态栏切思考级别触发保存，把 None
    /// 写进 config.toml，下次启动就再也读不回项目。
    ///
    /// 现在走真实落盘通道（`config_store::commit_to_path`：锁内重读 + 只写 delta）。
    #[test]
    fn saving_config_after_second_instance_start_keeps_project_root() {
        let dir = std::env::temp_dir().join(format!(
            "sinocode_cfg_second_instance_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        let path = dir.join("config.toml");

        // 第一实例：项目根已持久化
        crate::config_store::commit_to_path(&path, |config| {
            config.general.project_root = Some("D:/proj/kept".to_string());
            Ok::<(), String>(())
        })
        .expect("首次保存");

        // 第二实例启动：只决定本窗口工作目录，不碰持久化字段
        let working = resolve_working_dir(true, Some("D:/proj/kept"));
        assert!(working.contains("sinocode_second_instance"));

        // 第二实例随后保存一个完全无关的字段（等同状态栏切换思考级别）
        crate::config_store::commit_to_path(&path, |config| {
            config.general.default_provider = "touched".to_string();
            Ok::<(), String>(())
        })
        .expect("第二实例保存");

        let reloaded = SinoCodeConfig::load_from_file(&path).expect("读回配置");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            reloaded.general.project_root.as_deref(),
            Some("D:/proj/kept"),
            "第二实例保存配置后项目根丢失（历史 bug 复现）"
        );
        assert_eq!(
            reloaded.general.default_provider, "touched",
            "第二实例自己的修改必须落地"
        );
    }

    /// 回归（bug-audit-2026-12-20 A）：配置热重载必须把 **hydrate 后**的密钥交给
    /// 飞书 / QQ 桥。
    ///
    /// 热重载读回的 `new_config` 来自磁盘，密钥已被 strip 成空串；旧实现直接用
    /// `new_config.general.*_app_secret` 装配桥 → 桥拿到空 secret 判定「凭证未变」
    /// 不重启，桥永久断到重启 App。
    #[test]
    fn hot_reload_passes_hydrated_secrets_to_channel_bridges() {
        // needle 用拼接构造：include_str! 读整个文件，若整串字面出现在测试里会自指
        // （断言「不存在」时假失败、断言「存在」时假通过）。
        fn has(src: &str, parts: &[&str]) -> bool {
            src.contains(&parts.concat())
        }
        let src = include_str!("state.rs");

        // 桥必须取 hydrate 后的 reload_cfg，而不是磁盘读回的 new_config。
        assert!(
            has(
                src,
                &[
                    "app_secret: reload_cfg",
                    ".general.feishu_app_secret.clone()"
                ]
            ),
            "飞书桥必须使用 hydrate 后的 reload_cfg 密钥"
        );
        assert!(
            has(
                src,
                &["app_secret: reload_cfg", ".general.qq_app_secret.clone()"]
            ),
            "QQ 桥必须使用 hydrate 后的 reload_cfg 密钥"
        );
        // 旧写法（空 secret 来源）不得复活。
        assert!(
            !has(
                src,
                &["app_secret: new_config", ".general.feishu_app_secret"]
            ),
            "飞书桥不得再取磁盘读回的空 secret"
        );
        assert!(
            !has(src, &["app_secret: new_config", ".general.qq_app_secret"]),
            "QQ 桥不得再取磁盘读回的空 secret"
        );
        // reload_cfg 必须确实是 hydrate 后的那份配置。
        assert!(
            has(
                src,
                &["crate::secret_store::", "hydrate_secrets(&mut hydrated)"]
            ),
            "热重载必须先 hydrate 再把配置暴露给下游"
        );
    }
}
