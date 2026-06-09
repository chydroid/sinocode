// =============================================================================
// CnCoder Server - 本地 HTTP 服务入口
// =============================================================================
// 提供 REST API 供 Tauri GUI 调用。
// 包含完整的会话管理、对话、配置、工具、文件操作和模型管理 API。
// =============================================================================

mod error;
mod handlers;
mod state;
mod types;

use axum::{routing::delete, routing::get, routing::post, routing::put, Router};
use axum::middleware::{self, Next};
use axum::extract::Request;
use axum::http::StatusCode;
use cncoder_core::{CnCoderConfig, SessionStore};
use cncoder_models::router::ModelRouter;
use cncoder_plugins::runtime::PluginRuntime;
use cncoder_sandbox::config::SandboxConfig;
use cncoder_sandbox::guard::SandboxGuard;
use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::registry::ToolRegistry;
use cncoder_tools::types::ToolContext;
use state::AppState;
use std::sync::Arc;
use tokio::sync::RwLock;
use axum::http::Method;
use tower_http::cors::{Any, CorsLayer};
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

/// API 认证中间件
///
/// 如果配置了 `server_api_key`，则检查请求的 Authorization 头。
/// 未配置时，所有请求直接放行（默认不启用认证）。
async fn auth_middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    request: Request,
    next: Next,
) -> Result<axum::response::Response, StatusCode> {
    // 如果配置了 API Key，则检查认证
    if let Some(ref api_key) = state.server_api_key {
        let auth_header = request
            .headers()
            .get("Authorization")
            .and_then(|v| v.to_str().ok());

        match auth_header {
            Some(header) if header.starts_with("Bearer ") => {
                let token = &header[7..];
                if token != api_key {
                    return Err(StatusCode::UNAUTHORIZED);
                }
            }
            _ => return Err(StatusCode::UNAUTHORIZED),
        }
    }

    Ok(next.run(request).await)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // ── 初始化日志 ──
    tracing_subscriber::registry()
        .with(fmt::layer().with_target(false))
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    tracing::info!("CnCoder Server 启动中...");

    // ── 加载配置 ──
    let config = CnCoderConfig::load();
    let project_root = config
        .general
        .project_root
        .clone()
        .unwrap_or_else(|| ".".to_string());

    // ── 初始化会话存储 ──
    let session_store = SessionStore::default_path()?;
    tracing::info!("会话存储目录已就绪");

    // ── 初始化模型路由器 ──
    let router = ModelRouter::new();

    // ── 初始化工具执行器 ──
    let registry = Arc::new(ToolRegistry::default());
    let tool_context = ToolContext {
        working_dir: project_root.clone(),
        plan_mode: config.agent.plan_mode,
        skip_approval: config.agent.auto_approve_low_risk,
        timeout_ms: 30_000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 120,
        os_sandbox_config: None,
    };
    let executor = Arc::new(ToolExecutor::new(registry, tool_context));
    tracing::info!("工具执行器已初始化");

    // ── 初始化插件运行时 ──
    let plugin_runtime = match PluginRuntime::new(std::path::PathBuf::from(&project_root)).await {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::warn!("插件运行时初始化失败: {}，使用空插件", e);
            PluginRuntime::empty(std::path::PathBuf::from(&project_root))
        }
    };
    tracing::info!("插件运行时已初始化");

    // ── 初始化沙箱守卫 ──
    let sandbox_config = SandboxConfig {
        network_enabled: config.sandbox.network_enabled,
        strict_mode: config.sandbox.strict_mode,
        ..Default::default()
    };
    let sandbox_guard = SandboxGuard::new(sandbox_config);
    tracing::info!("沙箱守卫已初始化");

    // ── 构建应用状态 ──
    // 从环境变量读取服务器 API Key（可选，设置后启用认证）
    let server_api_key = std::env::var("CNCODER_SERVER_API_KEY").ok();

    let app_state = AppState {
        config: Arc::new(RwLock::new(config)),
        session_store: Arc::new(session_store),
        router: Arc::new(RwLock::new(router)),
        executor,
        plugin_runtime: Arc::new(RwLock::new(plugin_runtime)),
        sandbox_guard: Arc::new(RwLock::new(sandbox_guard)),
        server_api_key: server_api_key.clone(),
    };

    if server_api_key.is_some() {
        tracing::info!("服务器认证已启用（Bearer Token 模式）");
    } else {
        tracing::warn!("服务器认证未启用，建议设置 CNCODER_SERVER_API_KEY 环境变量");
    }

    // ── CORS 配置 ──
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
        .allow_headers([axum::http::header::CONTENT_TYPE, axum::http::header::AUTHORIZATION]);

    // ── 路由配置 ──
    let app = Router::new()
        // 健康检查和版本
        .route("/api/health", get(health_check))
        .route("/api/version", get(get_version))
        // 会话管理
        .route("/api/sessions", post(handlers::session::create_session))
        .route(
            "/api/sessions",
            get(handlers::session::list_sessions),
        )
        .route(
            "/api/sessions/{id}",
            get(handlers::session::get_session),
        )
        .route(
            "/api/sessions/{id}",
            delete(handlers::session::delete_session),
        )
        // 对话
        .route(
            "/api/sessions/{id}/chat",
            post(handlers::chat::chat),
        )
        .route(
            "/api/sessions/{id}/messages",
            get(handlers::chat::get_messages),
        )
        // 配置
        .route("/api/config", get(handlers::config::get_config))
        .route("/api/config", put(handlers::config::update_config))
        .route(
            "/api/config/init",
            post(handlers::config::init_config),
        )
        // 工具
        .route("/api/tools", get(handlers::tools::list_tools))
        .route(
            "/api/tools/{name}/execute",
            post(handlers::tools::execute_tool),
        )
        // 文件操作
        .route(
            "/api/files/tree",
            get(handlers::files::get_file_tree),
        )
        .route("/api/files/read", get(handlers::files::read_file))
        .route("/api/files/write", post(handlers::files::write_file))
        .route("/api/files/edit", post(handlers::files::edit_file))
        // 模型
        .route("/api/models", get(handlers::models::list_models))
        .route(
            "/api/models/switch",
            post(handlers::models::switch_model),
        )
        .layer(cors)
        .layer(middleware::from_fn_with_state(app_state.clone(), auth_middleware))
        .with_state(app_state);

    // ── 启动服务 ──
    let addr = "127.0.0.1:9876";
    tracing::info!("服务器监听: http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

/// 健康检查接口
async fn health_check() -> &'static str {
    "CnCoder Server is running"
}

/// 版本信息接口
async fn get_version() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "name": "cncoder-server",
        "version": "0.1.0-alpha",
        "status": "running"
    }))
}
