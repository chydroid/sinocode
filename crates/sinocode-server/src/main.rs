// =============================================================================
// SinoCode Server - 本地 HTTP 服务入口
// =============================================================================
// 提供 REST API 供 Tauri GUI 调用。
// 包含完整的会话管理、对话、配置、工具、文件操作和模型管理 API。
// =============================================================================

mod error;
mod handlers;
mod protocol;
mod session_router;
mod state;
mod types;

use axum::extract::Request;
use axum::http::Method;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::{routing::delete, routing::get, routing::post, routing::put, Router};
use session_router::SessionEventRouter;
use sinocode_core::{ConfigWatcher, SessionStore, SinoCodeConfig};
use sinocode_models::router::ModelRouter;
use sinocode_plugins::runtime::{PluginRuntime, PluginRuntimeSkillLoader};
use sinocode_sandbox::config::SandboxConfig;
use sinocode_sandbox::guard::SandboxGuard;
use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::ToolContext;
use state::AppState;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

/// 常量时间字符串比较，防止时序侧信道攻击
///
/// `subtle` 的切片 `ct_eq` 在长度不等时会提前返回（subtle-2.6.1/src/lib.rs:294-320），
/// 直接比较原文会泄露长度。这里先对两侧做 SHA-256 定长摘要，再对 32 字节摘要
/// 做常量时间比较：长度信息不再参与比较，等值语义由 SHA-256 抗碰撞性保证。
fn constant_time_eq(a: &str, b: &str) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;
    let a_hash = Sha256::digest(a.as_bytes());
    let b_hash = Sha256::digest(b.as_bytes());
    a_hash.as_slice().ct_eq(b_hash.as_slice()).into()
}

/// 校验 Origin 是否为允许的本地源
///
/// 仅允许 localhost / 127.0.0.1 / tauri 应用源，防止恶意网站通过浏览器发起跨域请求。
/// 使用精确的主机:端口匹配，避免 `localhost.evil.com` 或 `localhost:1420.evil.com` 等前缀绕过。
fn is_allowed_origin(
    origin: &axum::http::HeaderValue,
    _parts: &axum::http::request::Parts,
) -> bool {
    let s = origin.to_str().unwrap_or("");

    fn is_localhost_http(origin: &str) -> bool {
        let rest = match origin.strip_prefix("http://") {
            Some(r) => r,
            None => return false,
        };
        let host = match rest.find('/') {
            Some(idx) => {
                // Origin 不应包含路径部分
                if idx != rest.len() - 1 {
                    return false;
                }
                &rest[..idx]
            }
            None => rest,
        };
        // 允许 localhost 或 127.0.0.1，可选端口（仅数字）
        let (name, port) = match host.rfind(':') {
            Some(idx) => (&host[..idx], &host[idx + 1..]),
            None => (host, ""),
        };
        let valid_host = name == "localhost" || name == "127.0.0.1";
        let valid_port = port.is_empty() || port.parse::<u16>().is_ok();
        valid_host && valid_port
    }

    is_localhost_http(s) || s == "tauri://localhost" || s == "http://tauri.localhost"
}

/// API 认证中间件
///
/// 如果配置了 `server_api_key`，则检查请求的 Authorization 头。
/// 未配置时，所有请求直接放行（默认不启用认证）。
async fn auth_middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: Request,
    next: Next,
) -> Result<axum::response::Response, StatusCode> {
    // CORS 预检请求（OPTIONS）不携带 Authorization 头，必须放行，
    // 否则浏览器预检失败导致跨域请求无法发出。
    if request.method() == Method::OPTIONS {
        return Ok(next.run(request).await);
    }

    // 如果配置了 API Key，则检查认证
    if let Some(ref api_key) = state.server_api_key {
        let auth_header = request
            .headers()
            .get("Authorization")
            .and_then(|v| v.to_str().ok());

        match auth_header {
            Some(header) if header.starts_with("Bearer ") => {
                let token = &header[7..];
                if !constant_time_eq(token, api_key) {
                    return Err(StatusCode::UNAUTHORIZED);
                }
            }
            _ => return Err(StatusCode::UNAUTHORIZED),
        }
    }

    Ok(next.run(request).await)
}

/// 加载服务端权限规则：用户级 `~/.sinocode/permissions.json` + 项目级 `settings.json`
///
/// 与 CLI / GUI 共用 `sinocode_tools::permission_io`，三个入口对同一份规则表
/// 得出一致判定。启动装配与配置热重载都走这里，避免两处口径分裂。
fn load_server_permission_rules(project_root: &str) -> sinocode_tools::types::PermissionRules {
    sinocode_tools::permission_io::load_permission_rules(
        dirs::home_dir()
            .map(|h| h.join(".sinocode").join("permissions.json"))
            .as_deref(),
        Some(std::path::Path::new(project_root)),
    )
}

/// 装配服务端 ToolContext（启动路径与回归测试共用同一实现）。
///
/// 审批口径与 CLI / GUI 一致：`skip_approval=false`，模式/阈值/命令白名单/
/// 空闲超时全部来自 `config.agent` / `config.general`，权限规则从磁盘加载。
fn build_tool_context(
    config: &SinoCodeConfig,
    project_root: &str,
    plugin_runtime: Arc<RwLock<PluginRuntime>>,
) -> ToolContext {
    ToolContext {
        working_dir: project_root.to_string(),
        plan_mode: Arc::new(std::sync::RwLock::new(config.agent.plan_mode)),
        // auto_approve_low_risk 是「阈值收紧到 Medium」的开关，不是「跳过审批」。
        // 误接成 skip_approval 会让默认配置下所有 requires_approval 工具无条件
        // Allow，chat.rs 的自动拒绝泵形同虚设。server 无审批 UI，Ask 档由
        // executor 返回 RequiresApproval fail-closed。
        skip_approval: false,
        permission_mode: Arc::new(std::sync::RwLock::new(config.agent.permission_mode.clone())),
        // 与 permission_mode 同源：脚本内嵌套调用按宿主同一阈值判定审批（S1）
        auto_approve_low_risk: Arc::new(std::sync::RwLock::new(config.agent.auto_approve_low_risk)),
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
        session_history_searcher: None,
        skill_loader: Some(Arc::new(PluginRuntimeSkillLoader::new(plugin_runtime))),
        output_callback: Arc::new(std::sync::RwLock::new(None)),
        allowed_commands: if config.general.allowed_commands.is_empty() {
            None
        } else {
            Some(config.general.allowed_commands.clone())
        },
        allowed_commands_override: Arc::new(std::sync::RwLock::new(None)),
        session_allowed_commands: Arc::new(
            std::sync::RwLock::new(std::collections::HashSet::new()),
        ),
        tool_timeouts: Default::default(),
        permission_rules: load_server_permission_rules(project_root),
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
    }
}

/// 热重载生命周期上下文。
///
/// SDK 扩展分发把 `SessionStart` 的 `user_input` 当作 `source` 参数
/// （`Extension::session_start`），这里用 `reason=reload` 标记本次来自热重载；
/// server 无会话上下文，`session_id` 留空（与 GUI `reload_plugin_runtime` 同口径）。
fn hot_reload_lifecycle_context(
    event: sinocode_plugins::hooks::HookEvent,
) -> sinocode_plugins::hooks::HookContext {
    sinocode_plugins::hooks::HookContext::new(event).with_user_input("reason=reload")
}

/// 清理旧运行时残留的 SDK 扩展工具，返回被移除的工具名。
///
/// 与 GUI `commands/plugins.rs::prune_stale_extension_tools` 同口径：只按
/// `ext_` 前缀（SDK 扩展工具的宿主命名空间）筛选，builtin、MCP（`mcp__`）与
/// 宿主扩展自定义工具都不在此命名空间内，不会被误删。
fn prune_stale_extension_tools(registry: &ToolRegistry, registered: &[String]) -> Vec<String> {
    let mut candidates = registry.names();
    // 延迟池里的扩展工具不在活跃表，单独收集（已装载的延迟工具会同时出现在
    // 两处，靠排序去重收口）。
    candidates.extend(registry.deferred_catalog().into_iter().map(|(n, _)| n));
    candidates.sort();
    candidates.dedup();

    let keep: std::collections::HashSet<&str> = registered.iter().map(String::as_str).collect();
    let mut removed = Vec::new();
    for name in candidates {
        if name.starts_with("ext_")
            && !keep.contains(name.as_str())
            && registry.unregister_handler_tool(&name)
        {
            removed.push(name);
        }
    }
    removed
}

/// 把新运行时声明的工具重新接线到宿主工具表。
///
/// 三步顺序有依赖：先注册新运行时声明的 SDK 扩展工具（拿到本次真实注册成功的
/// 名单），再按该名单清理旧运行时残留，最后补注册宿主扩展的自定义工具
/// （`register_custom_tools` 对已存在的名字是幂等跳过）。
fn rewire_runtime_tools(runtime: &PluginRuntime, registry: &ToolRegistry) {
    let wiring = runtime.register_sdk_extension_tools(registry);
    if !wiring.failures.is_empty() {
        tracing::warn!(
            "配置热重载：{} 个扩展工具注册失败: {:?}",
            wiring.failures.len(),
            wiring.failures
        );
    }
    let pruned = prune_stale_extension_tools(registry, &wiring.registered);
    if !pruned.is_empty() {
        tracing::info!(
            "配置热重载：清理 {} 个残留扩展工具: {:?}",
            pruned.len(),
            pruned
        );
    }
    let extension_tools = runtime.extension_tools();
    if !extension_tools.is_empty() {
        if let Err(e) = registry.register_custom_tools(&extension_tools) {
            tracing::warn!("配置热重载：注册宿主扩展自定义工具失败: {}", e);
        }
    }
}

/// 将热重载后的配置应用到全部派生组件。
///
/// 抽成独立函数以便回归测试直接驱动（审计 #6）：refresh 顺序为
/// config → router → sandbox_guard → executor → plugin_runtime。
/// `startup_project_root` 仅在 `new_config.general.project_root` 未配置或为空白时兜底。
async fn apply_hot_reload_config(
    app_state: &AppState,
    new_config: &SinoCodeConfig,
    startup_project_root: &str,
) {
    tracing::info!("收到配置热重载通知，开始重建派生组件...");

    // 审计 #6：热重载可能改了 general.project_root；旧实现所有派生组件
    // （沙箱白名单/持久化规则、executor working_dir、plugin runtime）
    // 都沿用启动时捕获的 project_root，改了根等于没生效。
    let reload_project_root = new_config
        .general
        .project_root
        .clone()
        .filter(|r| !r.trim().is_empty())
        .unwrap_or_else(|| startup_project_root.to_string());

    // 1. 更新 config
    {
        let mut cfg = app_state.config.write().await;
        *cfg = new_config.clone();
    }

    // 2. 重建 router
    let default_model = new_config.general.default_model.clone();
    match new_config.create_router(&default_model, false) {
        Ok(new_router) => {
            let mut router = app_state.router.write().await;
            *router = new_router;
            tracing::info!("配置热重载：router 已重建");
        }
        Err(e) => {
            tracing::warn!("配置热重载：重建 router 失败: {}，保留旧 router", e);
        }
    }

    // 3. 重建 sandbox_guard
    let mut new_sandbox_config = SandboxConfig {
        network_enabled: new_config.sandbox.network_enabled,
        strict_mode: new_config.sandbox.strict_mode,
        approval_policy: new_config.sandbox.approval_policy,
        ..Default::default()
    };
    new_sandbox_config.allowed_paths = vec![std::path::PathBuf::from(
        if reload_project_root.is_empty() || reload_project_root == "." {
            "."
        } else {
            &reload_project_root
        },
    )];
    {
        let mut guard = app_state.sandbox_guard.write().await;
        // 审计日志：替换守卫会连同旧 logger 的待写队列一起丢弃，先落盘。
        if let Err(e) = guard.flush_audit().await {
            tracing::warn!("配置热重载：旧沙箱审计日志落盘失败: {}", e);
        }
        *guard = SandboxGuard::new(new_sandbox_config);
        // 热重载后重新加载持久化审批规则
        guard
            .permissions_mut()
            .load_persistent_rules(&reload_project_root);
        tracing::info!("配置热重载：sandbox_guard 已重建");
    }

    // R13-F16: 4. 同步 executor 的 permission_mode（与 GUI 修复一致）
    let current_executor = app_state.executor.read().await.clone();
    {
        let mut pm = current_executor
            .context()
            .permission_mode
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *pm = new_config.agent.permission_mode.clone();
        tracing::info!(
            "配置热重载：permission_mode 已同步为 '{}'",
            new_config.agent.permission_mode
        );
    }

    // 4b. 审批阈值开关与 permission_mode 同源同步：脚本内嵌套调用
    // 按两者共同决定的阈值判定（S1），只同步一个会让口径分裂。
    {
        let mut auto = current_executor
            .context()
            .auto_approve_low_risk
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *auto = new_config.agent.auto_approve_low_risk;
    }

    // 4c. 审计 #6：working_dir 是启动时的快照值，热重载改了 project_root
    // 后用 with_working_dir 共享克隆重建（保留其余 Arc 状态），否则工具
    // 仍以旧根为 cwd、路径解析/沙箱判定分裂。
    if current_executor.context().working_dir != reload_project_root {
        let new_executor = current_executor.with_working_dir(reload_project_root.clone());
        *app_state.executor.write().await = Arc::new(new_executor);
        tracing::info!(
            "配置热重载：executor working_dir 已同步为 '{}'",
            reload_project_root
        );
    }

    // 4d. 权限规则随新根重新加载：`/permissions` 写入的用户级规则与项目级
    // settings.json 的 deny/ask/allow 都必须热生效，否则改了等于没改。
    // with_working_dir 共享同一个 rules Arc，故放在 4c 之后仍写得到当前 executor。
    {
        let rules_handle = current_executor.permission_rules_handle();
        *rules_handle.write().unwrap_or_else(|e| e.into_inner()) =
            load_server_permission_rules(&reload_project_root);
        tracing::info!("配置热重载：permission_rules 已按新根重新加载");
    }

    // R13-F16: 5. 重建 plugin_runtime（hooks/skills/commands 改动需热重载生效）
    // R13-DEEP-011: 在锁外构建新的 PluginRuntime，避免写锁持有跨
    // reload().await 阻塞所有 plugin_runtime 读请求（如 chat hook 执行）。
    // reload() 内部执行文件系统扫描（load_all）和 settings.json 解析，
    // 可能持续数秒。改为锁外 new + 锁内 swap。
    // 审计 #6：使用热重载后的新根重建，不再沿用旧实例的 project_root。
    //
    // 热重载契约（AGENTS.md §5）：旧运行时先收 `SessionStop`；重建并替换后，
    // 新运行时必须重新接线 SDK 扩展工具（并清理旧运行时残留的 `ext_*`）、
    // 补注册宿主扩展自定义工具、收 `SessionStart(reason=reload)`；最后按新运行时
    // 重新核对插件声明的 MCP 服务器。此前只替换实例，扩展工具仍指向旧扩展。
    let trusted = sinocode_core::is_workspace_trusted(std::path::Path::new(&reload_project_root));
    {
        let old_runtime = app_state.plugin_runtime.read().await;
        let _ = old_runtime
            .execute_hooks(
                sinocode_plugins::hooks::HookEvent::SessionStop,
                &hot_reload_lifecycle_context(sinocode_plugins::hooks::HookEvent::SessionStop),
            )
            .await;
    }
    match PluginRuntime::new(std::path::PathBuf::from(&reload_project_root), trusted).await {
        Ok(new_pr) => {
            {
                let mut pr = app_state.plugin_runtime.write().await;
                *pr = new_pr;
            }
            // 4c 可能已把 executor 替换成共享克隆，这里取当前 executor 的工具表。
            let current_executor = app_state.executor.read().await.clone();
            let registry = current_executor.registry();
            {
                let runtime = app_state.plugin_runtime.read().await;
                rewire_runtime_tools(&runtime, registry);
                let _ = runtime
                    .execute_hooks(
                        sinocode_plugins::hooks::HookEvent::SessionStart,
                        &hot_reload_lifecycle_context(
                            sinocode_plugins::hooks::HookEvent::SessionStart,
                        ),
                    )
                    .await;
            }
            // 插件内容变更后调和其声明的 MCP 服务器（与启动路径同口径）。
            let shared = current_executor
                .mcp_clients_handle()
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(shared) = shared {
                let user_names = std::collections::HashSet::new();
                let _on_demand_table = sinocode_core::on_demand_mcp::reconcile_plugin_transports(
                    std::path::Path::new(&reload_project_root),
                    &user_names,
                    registry,
                    &shared,
                )
                .await;
            }
            tracing::info!("配置热重载：plugin_runtime 已重建并重新接线扩展工具");
        }
        Err(e) => {
            tracing::warn!("配置热重载：plugin_runtime 重建失败: {}，保留旧实例", e);
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // ── 初始化日志 ──
    tracing_subscriber::registry()
        .with(fmt::layer().with_target(false))
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("error")))
        .init();

    tracing::info!("SinoCode Server 启动中...");

    // 工作区信任管理器必须在配置加载与项目资源加载之前初始化。
    // 服务端没有交互确认通道：未信任时只加载全局资源；
    // 受控部署可用 SINOCODE_TRUST_WORKSPACE=1 显式放行。
    sinocode_core::init_default_workspace_trust_manager();

    // ── 加载配置 ──
    let config = SinoCodeConfig::load();
    let project_root = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());

    // ── 初始化会话存储 ──
    let session_store = SessionStore::default_path()?;
    tracing::info!("会话存储目录已就绪");

    // ── 初始化模型路由器 ──
    let default_model = config.general.default_model.clone();
    let router = config
        .create_router(&default_model, false)
        .unwrap_or_else(|e| {
            tracing::error!("创建模型路由器失败: {}，使用空路由器", e);
            ModelRouter::new()
        });

    // ── 初始化插件运行时（需在 ToolContext 之前创建，以便注入 skill_loader） ──
    let plugin_root = std::path::PathBuf::from(&project_root);
    let workspace_trusted = sinocode_core::is_workspace_trusted(&plugin_root);
    let plugin_runtime = match PluginRuntime::new(plugin_root.clone(), workspace_trusted).await {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::warn!("插件运行时初始化失败: {}，使用空插件", e);
            PluginRuntime::empty(plugin_root)
        }
    };
    let plugin_runtime: Arc<RwLock<PluginRuntime>> = Arc::new(RwLock::new(plugin_runtime));
    tracing::info!("插件运行时已初始化");

    // ── 初始化工具执行器（注入 skill_loader 使 load_skill 工具和 skill:// URI 可用） ──
    let registry = Arc::new(ToolRegistry::default());

    let media_tool_config = sinocode_core::media_tools::MediaToolConfig::from_config(&config);
    if let Err(error) = sinocode_core::media_tools::register_media_tools(
        &registry,
        media_tool_config,
        std::path::PathBuf::from(&project_root),
    ) {
        tracing::warn!("生图/视频工具注册失败: {}", error);
    }

    // 一等扩展（SDK / WASM）工具接线：Extension::tools() 的生产入口。
    // 此前声明式 HostExtension 工具有接线，而一等扩展的 tools() 全仓零调用点。
    let _ = plugin_runtime
        .read()
        .await
        .register_sdk_extension_tools(&registry);

    // 注册运行时宿主扩展声明的自定义工具（差距 F：registerTool 落地）
    let extension_tools = plugin_runtime.read().await.extension_tools();
    if !extension_tools.is_empty() {
        if let Err(e) = registry.register_custom_tools(&extension_tools) {
            tracing::warn!("注册宿主扩展自定义工具失败: {}", e);
        } else {
            tracing::info!("已注册 {} 个宿主扩展自定义工具", extension_tools.len());
        }
    }

    let tool_context = build_tool_context(&config, &project_root, plugin_runtime.clone());
    let mut executor = ToolExecutor::new_with_policy(
        registry,
        tool_context,
        if config.agent.strict_tool_param_validation {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Strict
        } else {
            sinocode_tools::validation::AdditionalPropertiesPolicy::Lenient
        },
    );
    // 与 CLI / GUI 同口径：script store 落盘到项目级文件，
    // 否则 server 每次重启都丢掉脚本上一轮写入的中间结果。
    executor.enable_script_store_persistence();
    executor.enable_job_persistence();
    let executor = Arc::new(executor);
    tracing::info!("工具执行器已初始化");

    // ── 连接插件包声明的非按需 MCP 服务器 ──
    // server 直接经 ToolExecutor 执行工具（无 AgentLoop），因此按需（on-demand）
    // 插件 MCP 不参与懒连接；非按需服务器在此连接并注册，供 mcp__* 工具调用。
    {
        let shared: sinocode_tools::mcp::SharedMcpClients =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        executor.set_mcp_clients(shared.clone());
        let user_names = std::collections::HashSet::new();
        let _on_demand_table = sinocode_core::on_demand_mcp::reconcile_plugin_transports(
            std::path::Path::new(&project_root),
            &user_names,
            executor.registry(),
            &shared,
        )
        .await;
    }

    // ── 初始化沙箱守卫 ──
    // 与 CLI/GUI 同口径（`sinocode-cli::runtime::build_sandbox_guard`）：审批策略与
    // allowed_paths 必须一起装配，否则 server 侧走默认审批策略、且项目根未放行，
    // 与其它宿主行为分裂。
    let mut sandbox_config = SandboxConfig {
        network_enabled: config.sandbox.network_enabled,
        strict_mode: config.sandbox.strict_mode,
        approval_policy: config.sandbox.approval_policy,
        ..Default::default()
    };
    sandbox_config.allowed_paths = vec![std::path::PathBuf::from(
        if project_root.is_empty() || project_root == "." {
            "."
        } else {
            &project_root
        },
    )];
    let mut sandbox_guard = SandboxGuard::new(sandbox_config);
    // 加载持久化审批规则（`~/.sinocode/approval_rules.json`），使"始终允许"的命令重启后仍生效
    sandbox_guard
        .permissions_mut()
        .load_persistent_rules(&project_root);
    tracing::info!("沙箱守卫已初始化");

    // ── 构建应用状态 ──
    // 从环境变量读取服务器 API Key（可选，设置后启用认证）
    // v1.0.662 修复：空串 key 会让 `Some("")` 进入鉴权中间件——任意不带
    // Authorization 的请求落进 `_ => Err(401)` 尚可，但 `Bearer ` 空 token
    // 会与空 key 常量时间相等，认证形同虚设。空/未配置统一视为未启用认证。
    let server_api_key = std::env::var("SINOCODE_SERVER_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty());

    // 在 config 被 move 之前提取服务器监听地址
    let server_addr = format!("{}:{}", config.server.host, config.server.port);

    // 启动时后台清理过期 .bak 备份（保留 30 天）
    let session_store = Arc::new(session_store);
    session_store.spawn_backup_prune_task(30);

    let app_state = AppState {
        config: Arc::new(RwLock::new(config)),
        session_store,
        router: Arc::new(RwLock::new(router)),
        executor: Arc::new(RwLock::new(executor)),
        plugin_runtime,
        sandbox_guard: Arc::new(RwLock::new(sandbox_guard)),
        server_api_key: server_api_key.clone(),
        running_tasks: Arc::new(RwLock::new(HashMap::new())),
        task_generations: Arc::new(RwLock::new(HashMap::new())),
        session_event_txs: Arc::new(RwLock::new(HashMap::new())),
        session_save_locks: Arc::new(RwLock::new(HashMap::new())),
        event_router: Arc::new(SessionEventRouter::new()),
    };

    if server_api_key.is_some() {
        tracing::info!("服务器认证已启用（Bearer Token 模式）");
    } else {
        tracing::warn!("服务器认证未启用，建议设置 SINOCODE_SERVER_API_KEY 环境变量");
    }

    // ── M14: 启动配置文件热重载监听 ──
    // 监听 config.toml 变更，自动重载并重建 router / sandbox_guard 等派生组件
    // _config_watcher 必须存活到 server 退出（持有 notify watcher，drop 即停止监听）
    let _config_watcher: Option<ConfigWatcher>;
    // R14-DEEP-021: 改为 Option，避免 None 分支无意义的 tokio::spawn(async {})
    let _config_watcher_handle: Option<tokio::task::JoinHandle<()>> = {
        let config_paths = SinoCodeConfig::config_watch_paths();
        let app_state_for_reload = app_state.clone();

        if config_paths.is_empty() {
            tracing::info!("未找到配置文件，服务端配置热重载未启用");
            _config_watcher = None;
            None
        } else {
            let initial_config = app_state_for_reload.config.read().await.clone();
            let (watcher, mut rx) =
                ConfigWatcher::start_paths(config_paths.clone(), initial_config);
            _config_watcher = Some(watcher);

            Some(tokio::spawn(async move {
                tracing::debug!("配置热重载任务已启动，监听: {:?}", config_paths);
                while rx.changed().await.is_ok() {
                    let new_config = rx.borrow().clone();
                    // 去重：PUT /api/config 已在 handler 内直接应用过同一份配置，
                    // 随后的文件事件不应再重建一次派生组件（避免 SessionStop/Start 双发）。
                    let already_applied = {
                        let current = app_state_for_reload.config.read().await;
                        match (
                            serde_json::to_value(&*current),
                            serde_json::to_value(&new_config),
                        ) {
                            (Ok(a), Ok(b)) => a == b,
                            _ => false,
                        }
                    };
                    if already_applied {
                        tracing::debug!("配置内容已由 API 应用，跳过重复热重载");
                        continue;
                    }
                    apply_hot_reload_config(&app_state_for_reload, &new_config, &project_root)
                        .await;
                }
                tracing::debug!("配置热重载任务退出");
            }))
        }
    };

    // ── 路由配置 ──
    let app_state_for_shutdown = app_state.clone();
    let app = create_app(app_state);

    // ── 启动服务（带优雅关闭） ──
    tracing::info!("服务器监听: http://{}", server_addr);

    let listener = tokio::net::TcpListener::bind(server_addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            // R3a-5: 同时监听 Ctrl+C (SIGINT) 和 SIGTERM 信号
            //
            // 原实现仅监听 ctrl_c()，Docker/Kubernetes 停止容器时发送的 SIGTERM
            // 不会被捕获，导致服务器被 SIGKILL 强杀，正在进行的推理、未保存的会话、
            // 未关闭的文件描述符全部丢失。
            //
            // 修复：在 Unix 上同时监听 SIGTERM，任一信号到达即触发优雅关闭。
            // Windows 无 SIGTERM，仅监听 ctrl_c（及 ctrl_close，但 tokio 未封装）。
            let shutdown_signal = async {
                #[cfg(unix)]
                {
                    use tokio::signal::unix::{signal, SignalKind};
                    // 优雅降级：SIGTERM handler 注册失败时仅监听 ctrl_c，
                    // 避免容器环境下信号注册异常导致进程无法启动关闭流程
                    match signal(SignalKind::terminate()) {
                        Ok(mut sigterm) => {
                            tokio::select! {
                                _ = tokio::signal::ctrl_c() => {
                                    tracing::info!("收到 SIGINT 信号");
                                }
                                _ = sigterm.recv() => {
                                    tracing::info!("收到 SIGTERM 信号");
                                }
                            }
                        }
                        Err(e) => {
                            tracing::warn!("SIGTERM handler 注册失败，仅监听 SIGINT: {}", e);
                            tokio::signal::ctrl_c().await.ok();
                            tracing::info!("收到 SIGINT 信号");
                        }
                    }
                }
                #[cfg(not(unix))]
                {
                    tokio::signal::ctrl_c().await.ok();
                    tracing::info!("收到 Ctrl+C 信号");
                }
            };
            shutdown_signal.await;
            tracing::info!("正在清理运行中的推理任务...");

            // abort 所有运行中的推理任务
            let mut tasks = app_state_for_shutdown.running_tasks.write().await;
            let mut txs = app_state_for_shutdown.session_event_txs.write().await;
            for (sid, handle) in tasks.drain() {
                if let Some(tx) = txs.get(&sid) {
                    // R17-DEEP-008: 记录 send 错误便于诊断
                    if let Err(e) = tx.try_send(crate::types::SseEvent::Error {
                        message: "服务器正在关闭".to_string(),
                    }) {
                        tracing::debug!("关闭时发送 SSE 事件失败 (session={}): {}", sid, e);
                    }
                }
                handle.abort();
                tracing::info!("已中止会话 {} 的推理任务", sid);
            }
            txs.clear();
            drop(tasks);
            drop(txs);

            // 审计日志：退出前把待写队列落盘，否则进程结束后这些证据不可恢复。
            let guard = app_state_for_shutdown.sandbox_guard.read().await;
            if let Err(e) = guard.flush_audit().await {
                tracing::warn!("关闭时沙箱审计日志落盘失败: {}", e);
            }
        })
        .await?;

    Ok(())
}

/// 健康检查接口
async fn health_check() -> &'static str {
    "SinoCode Server is running"
}

/// 版本信息接口
async fn get_version() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "name": "sinocode-server",
        "version": env!("CARGO_PKG_VERSION"),
        "status": "running"
    }))
}

/// 创建 Axum 应用路由
///
/// 将路由构建逻辑提取为独立函数，便于测试。
fn create_app(state: AppState) -> Router {
    // ── CORS 配置 ──
    // 仅允许本地源（localhost/127.0.0.1/tauri），防止恶意网站通过浏览器发起跨域请求
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(is_allowed_origin))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::CONTENT_TYPE,
            axum::http::header::AUTHORIZATION,
            // P1-3：协议协商头与 SSE 断线重连头
            axum::http::HeaderName::from_static("x-protocol-version"),
            axum::http::HeaderName::from_static("last-event-id"),
        ])
        // P1-3：浏览器客户端需读取协商/弃用提示响应头
        .expose_headers([
            protocol::PROTOCOL_HEADER.clone(),
            protocol::PROTOCOL_DEPRECATED_HEADER.clone(),
        ]);

    Router::new()
        // 健康检查和版本
        .route("/api/health", get(health_check))
        .route("/api/version", get(get_version))
        // 会话管理
        .route("/api/sessions", post(handlers::session::create_session))
        .route("/api/sessions", get(handlers::session::list_sessions))
        .route("/api/sessions/{id}", get(handlers::session::get_session))
        .route(
            "/api/sessions/{id}",
            delete(handlers::session::delete_session),
        )
        // 对话
        .route("/api/sessions/{id}/chat", post(handlers::chat::chat))
        .route(
            "/api/sessions/{id}/cancel",
            post(handlers::chat::cancel_chat),
        )
        .route(
            "/api/sessions/{id}/messages",
            get(handlers::chat::get_messages),
        )
        // 配置
        .route("/api/config", get(handlers::config::get_config))
        .route("/api/config", put(handlers::config::update_config))
        .route("/api/config/init", post(handlers::config::init_config))
        // 工具
        .route("/api/tools", get(handlers::tools::list_tools))
        .route(
            "/api/tools/{name}/execute",
            post(handlers::tools::execute_tool),
        )
        // 文件操作
        .route(
            "/api/files/tree",
            get(handlers::files::get_file_tree).post(handlers::files::get_file_tree_post),
        )
        .route("/api/files/read", get(handlers::files::read_file))
        .route("/api/files/write", post(handlers::files::write_file))
        .route("/api/files/edit", post(handlers::files::edit_file))
        // 模型
        .route("/api/models", get(handlers::models::list_models))
        .route("/api/models/switch", post(handlers::models::switch_model))
        // P1-1：动态模型目录刷新
        .route(
            "/api/models/refresh",
            post(handlers::models::refresh_models),
        )
        // P1-3：协议握手 + 多客户端会话事件
        .route("/api/protocol/hello", post(protocol::hello))
        .route(
            "/api/sessions/{id}/events",
            get(handlers::session::session_events),
        )
        .route(
            "/api/sessions/{id}/attachments/{attachment_id}",
            delete(handlers::session::detach_attachment),
        )
        .layer(cors)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        // P1-3：协议协商（legacy 宽松 / v1 严格 / 越界 426）
        .layer(middleware::from_fn(protocol::protocol_middleware))
        .layer(axum::extract::DefaultBodyLimit::max(10 * 1024 * 1024))
        .with_state(state)
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    /// 服务配置（用于测试）
    #[derive(Debug, Clone)]
    struct ServerConfig {
        pub host: String,
        pub port: u16,
    }

    /// 创建测试用的 AppState
    fn make_test_state() -> AppState {
        let config = sinocode_core::SinoCodeConfig::default();
        let session_store = sinocode_core::SessionStore::default_path().unwrap();
        let router = sinocode_models::router::ModelRouter::new();
        let registry = std::sync::Arc::new(sinocode_tools::registry::ToolRegistry::default());
        let tool_context = sinocode_tools::types::ToolContext {
            working_dir: ".".to_string(),
            plan_mode: std::sync::Arc::new(std::sync::RwLock::new(false)),
            skip_approval: false,
            permission_mode: std::sync::Arc::new(std::sync::RwLock::new("recommended".to_string())),
            timeout_ms: 30_000,
            max_file_read_size: 10 * 1024 * 1024,
            command_timeout_secs: 120,
            command_idle_timeout_secs: std::sync::Arc::new(std::sync::RwLock::new(28_800)),
            default_shell: std::sync::Arc::new(std::sync::RwLock::new(
                sinocode_tools::types::ShellKind::default(),
            )),
            os_sandbox_config: None,
            checkpoint_callback: Arc::new(std::sync::RwLock::new(None)),
            session_history_searcher: None,
            skill_loader: None,
            output_callback: Arc::new(std::sync::RwLock::new(None)),
            allowed_commands: None,
            allowed_commands_override: Arc::new(std::sync::RwLock::new(None)),
            session_allowed_commands: std::sync::Arc::new(std::sync::RwLock::new(
                std::collections::HashSet::new(),
            )),
            tool_timeouts: Default::default(),
            permission_rules: Default::default(),
            protected_files: Default::default(),
            runtime_overrides: Default::default(),
            // v1.0.437：路径白名单（用户逐条确认，默认空）
            path_allowlist: Default::default(),
            auto_approve_low_risk: Default::default(),
            current_tool_name: Default::default(),
            tool_exec_inflight: Default::default(),
            cancellation_token: tokio_util::sync::CancellationToken::new(),
            stdin_request_tx: None,
            file_fingerprints: Default::default(),
            lsp: Default::default(),
        };
        let executor = std::sync::Arc::new(sinocode_tools::executor::ToolExecutor::new(
            registry,
            tool_context,
        ));
        let plugin_runtime =
            sinocode_plugins::runtime::PluginRuntime::empty(std::path::PathBuf::from("."));
        let sandbox_config = sinocode_sandbox::config::SandboxConfig::default();
        let sandbox_guard = sinocode_sandbox::guard::SandboxGuard::new(sandbox_config);

        AppState {
            config: std::sync::Arc::new(tokio::sync::RwLock::new(config)),
            session_store: std::sync::Arc::new(session_store),
            router: std::sync::Arc::new(tokio::sync::RwLock::new(router)),
            executor: std::sync::Arc::new(tokio::sync::RwLock::new(executor)),
            plugin_runtime: std::sync::Arc::new(tokio::sync::RwLock::new(plugin_runtime)),
            sandbox_guard: std::sync::Arc::new(tokio::sync::RwLock::new(sandbox_guard)),
            server_api_key: None,
            running_tasks: std::sync::Arc::new(tokio::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            task_generations: std::sync::Arc::new(tokio::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            session_event_txs: std::sync::Arc::new(tokio::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            session_save_locks: std::sync::Arc::new(tokio::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            event_router: std::sync::Arc::new(SessionEventRouter::new()),
        }
    }

    #[test]
    fn test_server_config() {
        let config = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
        };
        assert_eq!(config.host, "127.0.0.1");
        assert_eq!(config.port, 0);
    }

    #[test]
    fn test_constant_time_eq() {
        assert!(constant_time_eq("secret-token", "secret-token"));
        assert!(constant_time_eq("", ""));
        assert!(!constant_time_eq("secret-token", "secret-tokeN"));
        // 长度不同（含相同前缀）也必须判不等，且不得因长度提前返回泄露信息。
        assert!(!constant_time_eq("secret-token", "secret"));
        assert!(!constant_time_eq("secret", "secret-token"));
        assert!(!constant_time_eq("", "x"));
    }

    #[tokio::test]
    async fn test_health_check_handler() {
        let app = create_app(make_test_state());

        let request = Request::builder()
            .uri("/api/health")
            .method("GET")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);

        let body_bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let body_str = String::from_utf8(body_bytes.to_vec()).unwrap();
        assert_eq!(body_str, "SinoCode Server is running");
    }

    #[tokio::test]
    async fn test_version_handler() {
        let app = create_app(make_test_state());

        let request = Request::builder()
            .uri("/api/version")
            .method("GET")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);

        let body_bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(body["name"], "sinocode-server");
        assert_eq!(body["status"], "running");
    }

    #[tokio::test]
    async fn test_app_state_default() {
        let state = make_test_state();
        assert!(state.server_api_key.is_none());
    }

    #[tokio::test]
    async fn test_create_app_returns_router() {
        let app = create_app(make_test_state());
        // 验证路由存在：向健康检查发送请求
        let request = Request::builder()
            .uri("/api/health")
            .method("GET")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        // 如果路由正确配置，应该返回 200
        assert_eq!(response.status(), axum::http::StatusCode::OK);
    }

    /// P1-1：无已注册 provider 时刷新目录返回 200 + 空数组（不报错）
    #[tokio::test]
    async fn test_p1_1_refresh_models_empty_router() {
        let app = create_app(make_test_state());

        let request = Request::builder()
            .uri("/api/models/refresh")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);

        let body_bytes = axum::body::to_bytes(response.into_body(), 1024 * 16)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(body, serde_json::json!([]));
    }

    /// P1-1：刷新未注册 provider 返回 400 INVALID_PROVIDER
    #[tokio::test]
    async fn test_p1_1_refresh_models_unknown_provider_rejected() {
        let app = create_app(make_test_state());

        let request = Request::builder()
            .uri("/api/models/refresh")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"provider":"ghost"}"#))
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);

        let body_bytes = axum::body::to_bytes(response.into_body(), 1024 * 16)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(body["code"], "INVALID_PROVIDER");
    }

    /// P1-1：模型存在性校验走 is_model_known 口径（静态 available_models
    /// 与 default_model 均算已知；旧实现只认 available_models）
    #[tokio::test]
    async fn test_p1_1_validate_model_exists_uses_known_set() {
        use sinocode_models::provider::{OpenAiProvider, ProviderConfig};

        let mut config = ProviderConfig::openai("test-key");
        config.available_models = vec!["static-model".to_string()];
        config.default_model = "default-only-model".to_string();
        let provider = OpenAiProvider::new(config).expect("OpenAiProvider 构造");

        let mut router = sinocode_models::router::ModelRouter::new();
        router.add_provider("openai", Arc::new(provider), None);

        assert!(
            handlers::models::validate_model_exists(&router, "static-model").is_ok(),
            "available_models 中的静态模型应通过校验"
        );
        assert!(
            handlers::models::validate_model_exists(&router, "default-only-model").is_ok(),
            "is_model_available 口径包含 default_model"
        );
        assert!(
            handlers::models::validate_model_exists(&router, "unknown-model").is_err(),
            "未知模型必须被拒"
        );
    }

    // ==================================================================
    // P1-3：协议握手 / 严格请求体 / 426
    // ==================================================================

    async fn read_json(response: axum::http::Response<axum::body::Body>) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 16)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn json_request(uri: &str, body: &str, headers: &[(&str, &str)]) -> Request<Body> {
        let mut builder = Request::builder()
            .uri(uri)
            .method("POST")
            .header("content-type", "application/json");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::from(body.to_string())).unwrap()
    }

    /// 测试 1：hello 成功返回版本区间与特性
    #[tokio::test]
    async fn test_p1_3_hello_success() {
        let app = create_app(make_test_state());
        let request = json_request(
            "/api/protocol/hello",
            r#"{"client_name":"sinocode-cli","client_version":"1.0.397","protocol_version":1}"#,
            &[],
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert_eq!(body["protocol_version"], 1);
        assert_eq!(body["min_protocol_version"], 1);
        assert_eq!(body["server_version"], env!("CARGO_PKG_VERSION"));
        let features = body["features"].as_array().unwrap();
        assert!(features.iter().any(|f| f == "session-events"));
        assert!(features.iter().any(|f| f == "models-refresh"));
    }

    /// 测试 1：protocol_version=99（超上限）→ 426
    #[tokio::test]
    async fn test_p1_3_hello_version_too_new_426() {
        let app = create_app(make_test_state());
        let request = json_request(
            "/api/protocol/hello",
            r#"{"client_name":"x","client_version":"9","protocol_version":99}"#,
            &[],
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
        let body = read_json(response).await;
        assert_eq!(body["error"], "protocol_version_unsupported");
        assert_eq!(body["supported"]["min"], 1);
        assert_eq!(body["supported"]["current"], 1);
    }

    /// 测试 1：protocol_version=0（低于 MIN）→ 426
    #[tokio::test]
    async fn test_p1_3_hello_version_too_old_426() {
        let app = create_app(make_test_state());
        let request = json_request(
            "/api/protocol/hello",
            r#"{"client_name":"ancient","client_version":"0.1","protocol_version":0}"#,
            &[],
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
        let body = read_json(response).await;
        assert_eq!(body["error"], "protocol_version_unsupported");
        assert_eq!(body["supported"]["min"], 1);
    }

    /// hello DTO 自身 deny_unknown_fields：未知字段被拒
    /// （axum 0.8 对 JSON 反序列化错误返回 422，语义即拒绝，不进入 handler）
    #[tokio::test]
    async fn test_p1_3_hello_rejects_unknown_field() {
        let app = create_app(make_test_state());
        let request = json_request(
            "/api/protocol/hello",
            r#"{"client_name":"x","client_version":"1","protocol_version":1,"surprise":true}"#,
            &[],
        );
        let response = app.oneshot(request).await.unwrap();
        assert!(
            response.status().is_client_error(),
            "hello 未知字段必须被 4xx 拒绝，实际: {}",
            response.status()
        );
    }

    /// 测试 2：legacy（无握手头）请求体带未知字段 → 200（宽松），
    /// 响应头回提示
    #[tokio::test]
    async fn test_p1_3_legacy_unknown_field_allowed_with_hint_headers() {
        let app = create_app(make_test_state());
        let request = json_request(
            "/api/models/refresh",
            r#"{"force":false,"bogus_extra":123}"#,
            &[],
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get("x-protocol-version")
                .and_then(|v| v.to_str().ok()),
            Some("1")
        );
        assert_eq!(
            response
                .headers()
                .get("x-protocol-deprecated")
                .and_then(|v| v.to_str().ok()),
            Some("missing-handshake")
        );
    }

    /// 测试 2：v1（带头）请求体顶层未知字段 → 400 且错误体含字段名
    #[tokio::test]
    async fn test_p1_3_v1_unknown_field_rejected() {
        let app = create_app(make_test_state());
        let request = json_request(
            "/api/models/refresh",
            r#"{"force":false,"bogus_extra":123}"#,
            &[("x-protocol-version", "1")],
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = read_json(response).await;
        assert_eq!(body["error"], "unknown_field");
        assert_eq!(body["field"], "bogus_extra");
    }

    /// v1 合法请求体正常处理（严格模式不误伤已知字段）
    #[tokio::test]
    async fn test_p1_3_v1_known_fields_pass() {
        let app = create_app(make_test_state());
        let request = json_request(
            "/api/models/refresh",
            r#"{"force":true}"#,
            &[("x-protocol-version", "1")],
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    /// 后续请求头版本越界（99）→ 426 结构化错误
    #[tokio::test]
    async fn test_p1_3_request_header_version_out_of_range_426() {
        let app = create_app(make_test_state());
        let request = json_request(
            "/api/models/refresh",
            r#"{}"#,
            &[("x-protocol-version", "99")],
        );
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
        let body = read_json(response).await;
        assert_eq!(body["error"], "protocol_version_unsupported");
    }

    /// 测试 6：attach 不存在的会话 → 404（SSE 建立前校验）
    #[tokio::test]
    async fn test_p1_3_attach_nonexistent_session_404() {
        let app = create_app(make_test_state());
        let request = Request::builder()
            .uri("/api/sessions/no-such-session-p1-3/events")
            .method("GET")
            .header("accept", "text/event-stream")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    /// 测试 6：DELETE attachment 幂等（不存在也 200，existed=false）
    #[tokio::test]
    async fn test_p1_3_detach_attachment_idempotent() {
        let app = create_app(make_test_state());
        let request = Request::builder()
            .uri("/api/sessions/any/attachments/ghost")
            .method("DELETE")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_json(response).await;
        assert_eq!(body["success"], true);
        assert_eq!(body["existed"], false);
    }

    /// 回归：新建会话未指定 plan_mode 时须回落到全局 `config.agent.plan_mode` 默认值，
    /// 显式传值才覆盖。e4c52dab 让 chat 装配以会话级 plan_mode 为准后，若 create_session
    /// 仍用 bool 的 serde 默认 false，全局默认开启 plan_mode 会被新建会话静默覆盖。
    #[tokio::test]
    async fn test_create_session_plan_mode_falls_back_to_global_default() {
        let state = make_test_state();
        state.config.write().await.agent.plan_mode = true;
        let app = create_app(state);

        // 读取会话详情后立即删除（先清理再断言，断言失败也不残留测试会话）。
        async fn detail_then_delete(app: &Router, id: &str) -> serde_json::Value {
            let get = Request::builder()
                .uri(format!("/api/sessions/{id}"))
                .method("GET")
                .body(Body::empty())
                .unwrap();
            let detail = read_json(app.clone().oneshot(get).await.unwrap()).await;
            let del = Request::builder()
                .uri(format!("/api/sessions/{id}"))
                .method("DELETE")
                .body(Body::empty())
                .unwrap();
            let _ = app.clone().oneshot(del).await;
            detail
        }

        // 未指定 plan_mode → 继承全局默认 true
        let resp = app
            .clone()
            .oneshot(json_request("/api/sessions", r#"{}"#, &[]))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let id = read_json(resp).await["id"].as_str().unwrap().to_string();
        let detail = detail_then_delete(&app, &id).await;
        assert_eq!(detail["plan_mode"], true, "缺省应继承全局 plan_mode=true");

        // 显式 false → 覆盖全局默认
        let resp = app
            .clone()
            .oneshot(json_request("/api/sessions", r#"{"plan_mode":false}"#, &[]))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let id = read_json(resp).await["id"].as_str().unwrap().to_string();
        let detail = detail_then_delete(&app, &id).await;
        assert_eq!(detail["plan_mode"], false, "显式 false 应覆盖全局默认");
    }

    // ==================================================================
    // HTTP 文件操作的沙箱检查（SandboxGuard 接线回归）
    // ==================================================================

    /// 构造文件 handler 测试状态：project_root 指向临时目录，
    /// 沙箱守卫 allowed_paths 仅放行该目录（保留默认受保护文件清单）。
    async fn make_files_test_state(root: &std::path::Path) -> AppState {
        let state = make_test_state();
        {
            let mut cfg = state.config.write().await;
            cfg.general.project_root = Some(root.to_string_lossy().into_owned());
        }
        let sandbox_config = sinocode_sandbox::config::SandboxConfig {
            allowed_paths: vec![root.to_path_buf()],
            ..Default::default()
        };
        let log_dir = root.join(".sandbox-audit-logs");
        let guard = sinocode_sandbox::guard::SandboxGuard::with_log_dir(sandbox_config, log_dir);
        *state.sandbox_guard.write().await = guard;
        state
    }

    /// 允许路径：read/tree/write/edit 均通过沙箱并写入审计（total 增长、denied=0）
    #[tokio::test]
    async fn test_files_http_allowed_paths_pass_through_sandbox_guard() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("hello.txt"), "hello world\n").unwrap();

        let state = make_files_test_state(root).await;
        let app = create_app(state.clone());

        let get = Request::builder()
            .uri("/api/files/read?path=hello.txt")
            .method("GET")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(get).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(read_json(resp).await["content"], "hello world\n");

        let get = Request::builder()
            .uri("/api/files/tree")
            .method("GET")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(get).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let write = json_request(
            "/api/files/write",
            r#"{"path":"written.txt","content":"abc"}"#,
            &[],
        );
        let resp = app.clone().oneshot(write).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(root.join("written.txt")).unwrap(),
            "abc"
        );

        let edit = json_request(
            "/api/files/edit",
            r#"{"path":"hello.txt","old_str":"hello","new_str":"hi"}"#,
            &[],
        );
        let resp = app.clone().oneshot(edit).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(root.join("hello.txt")).unwrap(),
            "hi world\n"
        );

        let stats = state.sandbox_guard.read().await.query_deny_stats();
        assert!(
            stats.total >= 4,
            "HTTP 文件操作应经过沙箱检查并写审计: {:?}",
            stats
        );
        assert_eq!(stats.denied, 0, "合法路径不应被拒绝: {:?}", stats);
    }

    /// 被沙箱策略拒绝（受保护文件）：返回 FORBIDDEN + 原因、不落盘、审计记录拒绝
    #[tokio::test]
    async fn test_files_http_sandbox_denied_returns_forbidden_with_audit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();

        let state = make_files_test_state(root).await;
        let app = create_app(state.clone());

        let get = Request::builder()
            .uri("/api/files/read?path=.env")
            .method("GET")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(get).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = read_json(resp).await;
        assert_eq!(body["code"], "FORBIDDEN");
        let msg = body["message"].as_str().unwrap();
        assert!(
            msg.contains("受保护类型文件") && msg.contains(".env"),
            "拒绝原因缺失: {msg}"
        );

        let write = json_request(
            "/api/files/write",
            r#"{"path":".env","content":"HACKED"}"#,
            &[],
        );
        let resp = app.clone().oneshot(write).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            std::fs::read_to_string(root.join(".env")).unwrap(),
            "SECRET=1\n",
            "被沙箱拒绝的写请求不得落盘"
        );

        let edit = json_request(
            "/api/files/edit",
            r#"{"path":".env","old_str":"SECRET=1","new_str":"x"}"#,
            &[],
        );
        let resp = app.clone().oneshot(edit).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            std::fs::read_to_string(root.join(".env")).unwrap(),
            "SECRET=1\n",
            "被沙箱拒绝的编辑请求不得落盘"
        );

        let guard = state.sandbox_guard.read().await;
        let entries = guard.query_audit(sinocode_sandbox::audit::AuditFilter {
            denied_only: true,
            ..Default::default()
        });
        assert!(entries.len() >= 3, "沙箱拒绝应写入审计: {}", entries.len());
        assert!(entries.iter().any(|e| matches!(
            e.operation,
            sinocode_sandbox::permission::OperationType::FileRead
        )));
        assert!(entries.iter().any(|e| matches!(
            e.operation,
            sinocode_sandbox::permission::OperationType::FileWrite
        )));
    }

    /// 回归（2026-12-22 审计 #4）：HTTP 工具执行必须走共享沙箱判定。
    /// 旧实现只按 `risk_level > Low` 拒绝，低风险 `read_file` 绕过沙箱直接读 `.env`。
    #[tokio::test]
    async fn test_tools_http_execute_goes_through_sandbox() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        std::fs::write(root.join("hello.txt"), "ok\n").unwrap();
        let state = make_files_test_state(root).await;
        let app = create_app(state);

        // 受保护文件：低风险工具也必须被沙箱拒绝
        let req = json_request(
            "/api/tools/read_file/execute",
            r#"{"arguments":{"path":".env"}}"#,
            &[],
        );
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let body = read_json(resp).await;
        assert_eq!(body["code"], "FORBIDDEN");
        let msg = body["message"].as_str().unwrap();
        assert!(
            msg.contains("沙箱策略拒绝执行工具"),
            "拒绝原因应来自共享沙箱判定: {msg}"
        );

        // 白名单内文件：判定通过，正常执行
        let allow_body = serde_json::json!({
            "arguments": { "path": root.join("hello.txt").to_string_lossy() }
        })
        .to_string();
        let req = json_request("/api/tools/read_file/execute", &allow_body, &[]);
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = read_json(resp).await;
        assert_eq!(body["success"], true, "允许路径应正常执行: {body}");
    }

    /// 回归（2026-12-22 审计 #6）：配置热重载修改 general.project_root 后，
    /// 派生组件（executor working_dir / sandbox 白名单 / plugin_runtime）
    /// 必须同步到新根；旧实现全部沿用启动时捕获的 project_root。
    #[tokio::test]
    async fn test_hot_reload_project_root_syncs_derived_components() {
        let tmp = tempfile::tempdir().unwrap();
        let new_root = tmp.path().join("new-project");
        std::fs::create_dir_all(&new_root).unwrap();

        let state = make_test_state();
        let mut new_config = state.config.read().await.clone();
        new_config.general.project_root = Some(new_root.to_string_lossy().into_owned());

        apply_hot_reload_config(&state, &new_config, ".").await;

        assert_eq!(
            state.config.read().await.general.project_root.as_deref(),
            Some(new_root.to_string_lossy().as_ref())
        );
        assert_eq!(
            state.executor.read().await.context().working_dir,
            new_root.to_string_lossy().as_ref()
        );
        assert_eq!(
            state.plugin_runtime.read().await.project_root(),
            new_root.as_path()
        );
        let allowed = state
            .sandbox_guard
            .read()
            .await
            .config()
            .allowed_paths
            .clone();
        assert!(
            allowed.contains(&new_root),
            "热重载后沙箱白名单应指向新根，实际: {:?}",
            allowed
        );
    }

    /// 回归（2026-12-25 审计 C1/C2/C3）：服务端 ToolContext 装配不得把
    /// auto_approve_low_risk 误接成 skip_approval（默认 true 会让所有
    /// requires_approval 工具无条件放行）；空闲超时须读配置；权限规则须从
    /// 项目级 settings.json 加载，而不是恒为空表。
    #[test]
    fn test_tool_context_approval_and_rules_come_from_config() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join(".sinocode")).unwrap();
        std::fs::write(
            root.join(".sinocode").join("settings.json"),
            r#"{"permissions": {"deny": ["edit_file"]}}"#,
        )
        .unwrap();

        let mut config = sinocode_core::SinoCodeConfig::default();
        assert!(
            config.agent.auto_approve_low_risk,
            "默认配置该开关为 true——正是旧 bug 全量放行的触发条件"
        );
        config.agent.command_idle_timeout_secs = 600;

        let plugin_runtime = Arc::new(RwLock::new(
            sinocode_plugins::runtime::PluginRuntime::empty(root.to_path_buf()),
        ));
        let ctx = build_tool_context(&config, &root.to_string_lossy(), plugin_runtime);

        assert!(
            !ctx.skip_approval,
            "auto_approve_low_risk 是阈值开关，不得短路审批门"
        );
        assert_eq!(
            *ctx.command_idle_timeout_secs
                .read()
                .unwrap_or_else(|e| e.into_inner()),
            600,
            "命令空闲超时须读 config.agent，不得硬编码 28800"
        );
        assert!(
            ctx.permission_rules
                .deny
                .iter()
                .any(|r| r.contains("edit_file")),
            "项目级 settings.json 的 deny 规则必须加载，实际: {:?}",
            ctx.permission_rules.deny
        );
    }

    /// 回归（2026-12-25 审计 C4）：热重载改 project_root 后，permission_rules
    /// 必须按新根重新加载（with_working_dir 共享 rules Arc，句柄写入即生效）。
    #[tokio::test]
    async fn test_hot_reload_refreshes_permission_rules_from_new_root() {
        let tmp = tempfile::tempdir().unwrap();
        let new_root = tmp.path().join("ruled-project");
        std::fs::create_dir_all(new_root.join(".sinocode")).unwrap();
        std::fs::write(
            new_root.join(".sinocode").join("settings.json"),
            r#"{"permissions": {"deny": ["run_command"]}}"#,
        )
        .unwrap();

        let state = make_test_state();
        {
            let executor = state.executor.read().await;
            let rules = executor
                .permission_rules_handle()
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            assert!(
                !rules.deny.iter().any(|r| r.contains("run_command")),
                "前提：旧根不含该 deny 规则"
            );
        }

        let mut new_config = state.config.read().await.clone();
        new_config.general.project_root = Some(new_root.to_string_lossy().into_owned());
        apply_hot_reload_config(&state, &new_config, ".").await;

        let executor = state.executor.read().await;
        let rules = executor
            .permission_rules_handle()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert!(
            rules.deny.iter().any(|r| r.contains("run_command")),
            "热重载后必须加载新根 settings.json 的 deny 规则，实际: {:?}",
            rules.deny
        );
    }

    // ==================================================================
    // 热重载扩展工具重新接线（2026-12-29 审计 S1/S2/S3 回归）
    // ==================================================================

    struct GhostHandler;

    #[async_trait::async_trait]
    impl sinocode_tools::registry::ToolHandler for GhostHandler {
        async fn execute(
            &self,
            tool_name: &str,
            _args: &serde_json::Value,
            _context: &sinocode_tools::types::ToolContext,
        ) -> sinocode_tools::error::ToolResult<sinocode_tools::types::ToolExecutionResult> {
            Ok(sinocode_tools::types::ToolExecutionResult::success(
                tool_name, "ok",
            ))
        }
    }

    /// 回归（2026-12-29 审计 S1/S2/S3）：配置热重载重建 plugin_runtime 后，
    /// 必须清理旧运行时残留的 `ext_*` 扩展工具，且不得误伤非 `ext_` 前缀工具。
    /// 此前只替换实例，扩展工具继续指向旧扩展 handler。
    #[tokio::test]
    async fn test_hot_reload_rewires_extension_tools_and_prunes_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let new_root = tmp.path().join("reload-root");
        std::fs::create_dir_all(&new_root).unwrap();

        let state = make_test_state();
        {
            let executor = state.executor.read().await;
            let registry = executor.registry();
            registry
                .register_handler_tool(sinocode_tools::registry::ToolHandlerRegistration {
                    tool: sinocode_tools::types::Tool::new(
                        "ext_ghost_ping",
                        "旧扩展残留工具",
                        sinocode_tools::types::ToolCategory::Custom("ext".to_string()),
                        sinocode_tools::types::RiskLevel::Low,
                    ),
                    handler: Arc::new(GhostHandler),
                })
                .unwrap();
            registry
                .register(sinocode_tools::types::Tool::new(
                    "mcp__demo__ping",
                    "MCP 工具",
                    sinocode_tools::types::ToolCategory::Network,
                    sinocode_tools::types::RiskLevel::Low,
                ))
                .unwrap();
        }

        let mut new_config = state.config.read().await.clone();
        new_config.general.project_root = Some(new_root.to_string_lossy().into_owned());
        apply_hot_reload_config(&state, &new_config, ".").await;

        let executor = state.executor.read().await;
        let registry = executor.registry();
        assert!(
            !registry.contains("ext_ghost_ping"),
            "热重载后旧运行时残留的 ext_* 扩展工具必须被清理"
        );
        assert!(
            registry.handler_for("ext_ghost_ping").is_none(),
            "残留 handler 槽位也必须清掉"
        );
        assert!(
            registry.contains("mcp__demo__ping"),
            "非 ext_ 前缀工具不得被误删"
        );
    }

    /// 热重载生命周期上下文：SessionStart 带 `reason=reload` 标记（SDK 当作 source）。
    #[test]
    fn test_hot_reload_lifecycle_context_marks_reload() {
        let start = hot_reload_lifecycle_context(sinocode_plugins::hooks::HookEvent::SessionStart);
        assert_eq!(
            start.event,
            sinocode_plugins::hooks::HookEvent::SessionStart
        );
        assert_eq!(start.user_input.as_deref(), Some("reason=reload"));

        let stop = hot_reload_lifecycle_context(sinocode_plugins::hooks::HookEvent::SessionStop);
        assert_eq!(stop.event, sinocode_plugins::hooks::HookEvent::SessionStop);
    }
}
