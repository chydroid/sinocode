// =============================================================================
// CnCoder Server - 应用状态定义
// =============================================================================
// 使用 Axum 的 State 共享机制，在所有 handler 之间共享应用状态。
// =============================================================================

use cncoder_core::{CnCoderConfig, SessionStore};
use cncoder_models::router::ModelRouter;
use cncoder_plugins::runtime::PluginRuntime;
use cncoder_sandbox::guard::SandboxGuard;
use cncoder_tools::executor::ToolExecutor;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 应用共享状态
///
/// 通过 `axum::extract::State` 在所有 handler 之间共享。
/// 内部使用 `Arc<RwLock<>>` 包装，支持并发读写。
/// Axum 要求 State 实现 Clone，由于所有字段都是 Arc，Clone 只是增加引用计数。
#[derive(Clone)]
pub struct AppState {
    /// 全局配置
    pub config: Arc<RwLock<CnCoderConfig>>,
    /// 会话存储
    pub session_store: Arc<SessionStore>,
    /// 模型路由器
    pub router: Arc<RwLock<ModelRouter>>,
    /// 工具执行器
    pub executor: Arc<ToolExecutor>,
    /// 插件运行时
    #[allow(dead_code)]
    pub plugin_runtime: Arc<RwLock<PluginRuntime>>,
    /// 沙箱守卫
    #[allow(dead_code)]
    pub sandbox_guard: Arc<RwLock<SandboxGuard>>,
    /// 服务器 API Key（可选，配置后启用 Bearer Token 认证）
    pub server_api_key: Option<String>,
}
