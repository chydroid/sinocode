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
use crate::types::SseEvent;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, RwLock};
use tokio::task::JoinHandle;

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
    pub plugin_runtime: Arc<RwLock<PluginRuntime>>,
    /// 沙箱守卫
    pub sandbox_guard: Arc<RwLock<SandboxGuard>>,
    /// 服务器 API Key（可选，配置后启用 Bearer Token 认证）
    pub server_api_key: Option<String>,
    /// 正在运行的推理任务句柄（session_id -> JoinHandle）
    /// 用于支持任务取消和防止同一会话并发推理
    pub running_tasks: Arc<RwLock<HashMap<String, JoinHandle<()>>>>,
    /// 各会话的 SSE 事件 sender（session_id -> Sender<SseEvent>）
    /// 用于在 cancel_task 时发送 Error 事件，让客户端得知任务被取消而非正常结束
    pub session_event_txs: Arc<RwLock<HashMap<String, mpsc::Sender<SseEvent>>>>,
}

impl AppState {
    /// 注册推理任务句柄和 SSE sender
    ///
    /// 如果该 session 已有运行中的任务，先 abort 旧的（防止资源泄漏）
    pub async fn register_task(
        &self,
        session_id: &str,
        handle: JoinHandle<()>,
        event_tx: mpsc::Sender<SseEvent>,
    ) {
        let mut tasks = self.running_tasks.write().await;
        let mut txs = self.session_event_txs.write().await;
        if let Some(old) = tasks.insert(session_id.to_string(), handle) {
            old.abort();
            tracing::warn!("会话 {} 已有运行中的任务，已取消旧任务", session_id);
        }
        txs.insert(session_id.to_string(), event_tx);
    }

    /// 注销推理任务句柄和 SSE sender（任务正常完成后调用）
    pub async fn unregister_task(&self, session_id: &str) {
        let mut tasks = self.running_tasks.write().await;
        let mut txs = self.session_event_txs.write().await;
        tasks.remove(session_id);
        txs.remove(session_id);
    }

    /// 取消指定会话的推理任务
    ///
    /// 先发送 Error 事件让客户端得知任务被取消，再 abort task
    pub async fn cancel_task(&self, session_id: &str) -> bool {
        let mut tasks = self.running_tasks.write().await;
        let mut txs = self.session_event_txs.write().await;
        let handle = tasks.remove(session_id);
        let tx = txs.remove(session_id);
        if let Some(handle) = handle {
            // 先发送 Error 事件，让客户端得知任务被取消（而非正常结束）
            if let Some(tx) = &tx {
                let _ = tx.try_send(SseEvent::Error {
                    message: "推理任务已被用户取消".to_string(),
                });
            }
            handle.abort();
            tracing::info!("已取消会话 {} 的推理任务", session_id);
            true
        } else {
            false
        }
    }
}
