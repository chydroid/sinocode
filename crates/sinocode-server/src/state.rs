// =============================================================================
// SinoCode Server - 应用状态定义
// =============================================================================
// 使用 Axum 的 State 共享机制，在所有 handler 之间共享应用状态。
// =============================================================================

use crate::session_router::SessionEventRouter;
use crate::types::SseEvent;
use sinocode_core::{SessionStore, SinoCodeConfig};
use sinocode_models::router::ModelRouter;
use sinocode_plugins::runtime::PluginRuntime;
use sinocode_sandbox::guard::SandboxGuard;
use sinocode_tools::executor::ToolExecutor;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio::task::JoinHandle;

/// 应用共享状态
///
/// 通过 `axum::extract::State` 在所有 handler 之间共享。
/// 内部使用 `Arc<RwLock<>>` 包装，支持并发读写。
/// Axum 要求 State 实现 Clone，由于所有字段都是 Arc，Clone 只是增加引用计数。
#[derive(Clone)]
pub struct AppState {
    /// 全局配置
    pub config: Arc<RwLock<SinoCodeConfig>>,
    /// 会话存储
    pub session_store: Arc<SessionStore>,
    /// 模型路由器
    pub router: Arc<RwLock<ModelRouter>>,
    /// 工具执行器（锁内可替换：配置热重载改了 project_root 时
    /// 需要重建 working_dir，同时共享其余内部状态，审计 #6）
    pub executor: Arc<RwLock<Arc<ToolExecutor>>>,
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
    /// 各会话的保存互斥锁（session_id -> Mutex）
    /// 串行化同一会话的 save_chat_history 操作，防止并发 load-save 覆盖
    pub session_save_locks: Arc<RwLock<HashMap<String, Arc<Mutex<()>>>>>,
    /// P1-3：多客户端会话事件路由器（SSE attachments + 环形回放缓冲）
    /// 与 session_event_txs 职责分离：后者仅服务 /chat 发起连接的 cancel 投递，
    /// 附件客户端的 fan-out/回放全部经此路由器。
    pub event_router: Arc<SessionEventRouter>,
}

impl AppState {
    /// 注册推理任务句柄和 SSE sender
    ///
    /// 如果该 session 已有运行中的任务，先 abort 旧的（防止资源泄漏），
    /// 并修复旧任务可能遗留的孤立 tool_calls 消息
    pub async fn register_task(
        &self,
        session_id: &str,
        handle: JoinHandle<()>,
        event_tx: mpsc::Sender<SseEvent>,
    ) {
        // 锁内仅做 insert + abort，不跨锁 await 文件 IO
        let need_repair = {
            let mut tasks = self.running_tasks.write().await;
            let mut txs = self.session_event_txs.write().await;
            let need = if let Some(old) = tasks.insert(session_id.to_string(), handle) {
                old.abort();
                tracing::warn!("会话 {} 已有运行中的任务，已取消旧任务", session_id);
                true
            } else {
                false
            };
            txs.insert(session_id.to_string(), event_tx);
            need
        }; // 写锁在此释放
           // 锁外修复旧任务可能遗留的孤立 tool_calls，避免阻塞其他 handler
        if need_repair {
            self.repair_session_messages(session_id).await;
        }
    }

    /// 修复会话消息中的孤立 tool_calls
    ///
    /// 加载会话消息，为缺少 tool_result 的 assistant(tool_calls) 补占位消息，
    /// 然后保存。防止 abort/中断导致的 API 400 错误。
    async fn repair_session_messages(&self, session_id: &str) {
        // R16-DEEP-049: 加载失败时记录日志，避免会话保持损坏状态而无声无息
        let mut data = match self.session_store.load(session_id).await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(
                    "加载会话 {} 数据失败，跳过孤立 tool_calls 修复: {}",
                    session_id,
                    e
                );
                return;
            }
        };
        let mut messages = data.messages.clone();
        let mut changed = false;

        // 使用"活跃集合"模式（与 agent/、chat.rs 一致），避免累积 HashSet
        // 在 tool_call_id 复用时遗漏补占位消息
        let mut active: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut patches: Vec<(usize, sinocode_models::types::ChatMessage)> = Vec::new();

        for (i, msg) in messages.iter().enumerate() {
            match msg.role.as_str() {
                "assistant" => {
                    // 新 assistant 前如有未响应 tool_calls，补占位
                    if !active.is_empty() {
                        for id in active.drain() {
                            patches.push((
                                i,
                                sinocode_models::types::ChatMessage::tool_result(
                                    &id,
                                    "{\"error\": \"推理被中断，工具未执行\"}",
                                ),
                            ));
                            changed = true;
                        }
                    }
                    if let Some(ref tool_calls) = msg.tool_calls {
                        if !tool_calls.is_empty() {
                            active.clear();
                            for tc in tool_calls {
                                active.insert(tc.id.clone());
                            }
                        }
                    }
                }
                "tool" => {
                    let tc_id = msg.tool_call_id.as_deref().unwrap_or("");
                    active.remove(tc_id);
                }
                _ => {
                    if !active.is_empty() {
                        for id in active.drain() {
                            patches.push((
                                i,
                                sinocode_models::types::ChatMessage::tool_result(
                                    &id,
                                    "{\"error\": \"推理被中断，工具未执行\"}",
                                ),
                            ));
                            changed = true;
                        }
                    }
                    active.clear();
                }
            }
        }

        // 末尾未响应的 tool_calls
        if !active.is_empty() {
            let pos = messages.len();
            for id in active.drain() {
                patches.push((
                    pos,
                    sinocode_models::types::ChatMessage::tool_result(
                        &id,
                        "{\"error\": \"推理被中断，工具未执行\"}",
                    ),
                ));
                changed = true;
            }
        }

        if changed {
            for (pos, patch) in patches.into_iter().rev() {
                messages.insert(pos, patch);
            }
            data.messages = messages;
            data.updated_at = chrono::Utc::now();
            if let Err(e) = self.session_store.save_data(&data).await {
                tracing::warn!("修复会话 {} 消息失败: {}", session_id, e);
            } else {
                tracing::info!("已修复会话 {} 的孤立 tool_calls", session_id);
            }
        }
    }

    /// 注销推理任务句柄和 SSE sender（任务正常完成后调用）
    pub async fn unregister_task(&self, session_id: &str) {
        let mut tasks = self.running_tasks.write().await;
        let mut txs = self.session_event_txs.write().await;
        tasks.remove(session_id);
        txs.remove(session_id);
    }

    /// 获取或创建指定会话的保存互斥锁
    ///
    /// 返回 Arc<Mutex> 的 clone，调用方在 await 期间持有锁，
    /// 串行化同一会话的 load-save 操作，防止并发覆盖。
    pub async fn get_save_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        // R4.3l: 直接使用写锁 + entry API，消除"先读后写"的 TOCTOU 竞态窗口。
        // entry().or_insert_with() 在写锁保护下原子完成"检查并创建"，
        // 已存在条目时仅读取不修改，性能与读锁快速路径相当。
        let mut locks = self.session_save_locks.write().await;
        locks
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// R3b-2: 移除指定会话的保存互斥锁条目
    ///
    /// 在会话删除时调用，防止 `session_save_locks` HashMap 无限增长。
    /// 仅当 `Arc::strong_count == 1`（无任务持有该锁）时才移除。
    pub async fn remove_save_lock(&self, session_id: &str) {
        let mut locks = self.session_save_locks.write().await;
        if let Some(arc) = locks.get(session_id) {
            if Arc::strong_count(arc) == 1 {
                locks.remove(session_id);
            }
        }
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
            // R17-DEEP-008: 记录 send 错误便于诊断（channel 满或客户端断连）
            if let Some(tx) = &tx {
                if let Err(e) = tx.try_send(SseEvent::Error {
                    message: "推理任务已被用户取消".to_string(),
                }) {
                    tracing::debug!(
                        "取消任务时发送 SSE 事件失败 (session={}): {}",
                        session_id,
                        e
                    );
                }
            }
            handle.abort();
            tracing::info!("已取消会话 {} 的推理任务", session_id);
            true
        } else {
            false
        }
    }
}
