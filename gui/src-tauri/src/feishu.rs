// =============================================================================
// SinoCode 飞书双向通知桥（v1.0.309）
// =============================================================================
//
// 功能：
//   1. Agent 完成任务 → 飞书通知
//   2. ask_user 等待超时 → 飞书发交互卡片
//   3. 用户在飞书回复 → SinoCode 收到 → 注入 user_input_tx → Agent 恢复
//
// 技术栈：larksuite-oapi-sdk-rs v0.3 + ws feature + tokio
// =============================================================================

use std::sync::Arc;
use std::time::Duration;

use larksuite_oapi_sdk_rs::{
    error::LarkError, service::im::v1::CreateMessageReqBody, EventDispatcher, LarkClient,
    RequestOption,
};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, RwLock};
use tracing::{error, info, warn};

// -----------------------------------------------------------------------------
// 配置
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FeishuConfig {
    pub enabled: bool,
    pub app_id: String,
    pub app_secret: String,
    /// 目标接收人 open_id 或群 chat_id
    /// chat_id 以 "oc_" 开头；open_id 以 "ou_" 开头
    pub target_open_id: String,
    /// ask_user 超时分钟数（默认 30）
    pub timeout_minutes: u64,
}

impl Default for FeishuConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            app_id: String::new(),
            app_secret: String::new(),
            target_open_id: String::new(),
            timeout_minutes: 30,
        }
    }
}

// -----------------------------------------------------------------------------
// 非阻塞注入 Agent 用户输入通道
// -----------------------------------------------------------------------------
// 【必须非阻塞】user_input_tx 是容量 4 的 mpsc::Sender，接收端（AgentLoop::run 的
// ask_user 分支）只在等待用户输入时才 recv。用会 await 的 send 意味着 Agent 不在
// 等待状态时，第 5 条渠道消息会永久阻塞调用它的任务——飞书这侧在 WS 事件循环里
// 直接处理，一旦阻塞整个长连接停止消费（与 channel_connectors 已修复的 ClawBot
// 卡死同源）。通道满说明 Agent 正忙且已有积压，直接丢弃并告警比卡死连接正确。
async fn try_forward(tx: &mpsc::Sender<String>, text: &str, channel: &str) {
    match tx.try_send(text.to_string()) {
        Ok(()) => {}
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            warn!("[{channel}] 用户输入通道已满（Agent 忙碌），本条消息已丢弃");
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
            warn!("[{channel}] 用户回答通道已关闭");
        }
    }
}

// -----------------------------------------------------------------------------
// FeishuBridge
// -----------------------------------------------------------------------------

pub struct FeishuBridge {
    pub config: RwLock<FeishuConfig>,
    pub client: RwLock<Option<Arc<LarkClient>>>,
    /// WS 长连接任务句柄
    ws_handle: RwLock<Option<tokio::task::JoinHandle<()>>>,
    /// WS client control（用于优雅关闭）
    ws_control: RwLock<Option<larksuite_oapi_sdk_rs::ws::WsClientControl>>,
    /// 飞书回复回写：收到用户在飞书的回复 → send → agent ask_user 分支 recv()
    user_input_tx: RwLock<Option<mpsc::Sender<String>>>,
    /// 最近一次收到消息的发送者 open_id。
    /// 设置页可用它一键回填「接收方」——用户只要先给机器人发一条消息，
    /// 就能拿到自己的 open_id，不必再去 API 调试台或日志检索里翻。
    last_sender_open_id: RwLock<Option<String>>,
    /// Tauri AppHandle（setup 钩子注入），用于 emit 连接状态事件到前端
    app_handle: RwLock<Option<AppHandle>>,
}

impl FeishuBridge {
    pub fn new() -> Self {
        Self {
            config: RwLock::new(FeishuConfig::default()),
            client: RwLock::new(None),
            ws_handle: RwLock::new(None),
            ws_control: RwLock::new(None),
            user_input_tx: RwLock::new(None),
            last_sender_open_id: RwLock::new(None),
            app_handle: RwLock::new(None),
        }
    }

    /// 最近一次收到消息的发送者 open_id（未收到过则为 None）
    pub async fn last_sender_open_id(&self) -> Option<String> {
        self.last_sender_open_id.read().await.clone()
    }

    /// 注入 Tauri AppHandle（setup 钩子调用），用于 emit 连接状态事件
    pub async fn set_app_handle(&self, handle: AppHandle) {
        *self.app_handle.write().await = Some(handle);
    }

    /// emit 连接状态到前端（前端监听 "feishu-conn-state" 事件）
    async fn emit_conn_state(&self, connected: bool, reason: &str) {
        let handle = self.app_handle.read().await.clone();
        if let Some(app) = handle {
            let _ = app.emit(
                "feishu-conn-state",
                serde_json::json!({
                    "connected": connected,
                    "reason": reason,
                }),
            );
        }
    }

    // ── 热重载 ──

    pub async fn reload_config(self: &Arc<Self>, new_cfg: FeishuConfig) {
        let old = self.config.read().await.clone();
        *self.config.write().await = new_cfg.clone();

        let cred_changed = old.enabled != new_cfg.enabled
            || old.app_id != new_cfg.app_id
            || old.app_secret != new_cfg.app_secret;

        if cred_changed {
            self.stop_ws().await;
            if new_cfg.enabled && !new_cfg.app_id.is_empty() && !new_cfg.app_secret.is_empty() {
                self.rebuild_client(&new_cfg.app_id, &new_cfg.app_secret)
                    .await;
                // 启动 WS 长连接（需要 Arc<Self>）
                // DSH core/ws.ts:52-65：首连失败按退避重试，不永久丢失连接
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    let mut backoff = Duration::from_secs(2);
                    loop {
                        let enabled = this.config.read().await.enabled;
                        if !enabled {
                            info!("[feishu] disabled during WS retry, stopping");
                            break;
                        }
                        match this.start_ws().await {
                            Ok(()) => {
                                info!("[feishu] WS started successfully");
                                this.emit_conn_state(true, "WS started").await;
                                break;
                            }
                            Err(e) => {
                                error!(
                                    "[feishu] WS start failed: {:?}, retrying in {backoff:?}",
                                    e
                                );
                                this.emit_conn_state(false, &format!("WS start failed: {:?}", e))
                                    .await;
                                tokio::time::sleep(backoff).await;
                                backoff = (backoff * 2).min(Duration::from_secs(60));
                            }
                        }
                    }
                });
            }
        }
    }

    pub async fn set_user_input_tx(&self, tx: Option<mpsc::Sender<String>>) {
        *self.user_input_tx.write().await = tx;
    }

    pub async fn rebuild_client(&self, app_id: &str, app_secret: &str) {
        match LarkClient::builder(app_id, app_secret).build() {
            Ok(c) => {
                *self.client.write().await = Some(Arc::new(c));
                info!("[feishu] LarkClient rebuilt (app_id={})", app_id);
            }
            Err(e) => {
                error!("[feishu] LarkClient build FAILED: {:?}", e);
                *self.client.write().await = None;
            }
        }
    }

    pub async fn stop_ws(&self) {
        // 先通过 control 优雅关闭
        if let Some(ctrl) = self.ws_control.write().await.take() {
            ctrl.close();
            info!("[feishu] WS close signal sent");
        }
        if let Some(handle) = self.ws_handle.write().await.take() {
            handle.abort();
            info!("[feishu] WS handle aborted");
        }
    }

    // ── WS 长连接 ──

    /// 启动飞书 WebSocket 长连接，监听 im.message.receive_v1（纯文本消息回复）
    /// 和 card.action.trigger（交互卡片按钮点击）。收到后转发到 user_input_tx。
    /// 需要 `&Arc<Self>` 因为 handler 闭包要捕获 bridge。
    pub async fn start_ws(self: &Arc<Self>) -> Result<(), LarkError> {
        // 确保 client 存在
        let client = {
            let g = self.client.read().await;
            g.clone()
        };
        let client =
            match client {
                Some(c) => c,
                None => {
                    let cfg = self.config.read().await.clone();
                    self.rebuild_client(&cfg.app_id, &cfg.app_secret).await;
                    self.client.read().await.clone().ok_or_else(|| {
                        LarkError::Event("feishu client not ready for WS".to_string())
                    })?
                }
            };

        let bridge = Arc::clone(self);

        // WS 长连接模式不需要 verification_token/encrypt_key
        let mut dispatcher = EventDispatcher::new("", "").skip_sign_verify();

        // ── 注册 im.message.receive_v1 handler ──
        // 飞书用户回复纯文本后会触发此事件，提取 text 内容 → 注入 user_input_tx
        dispatcher = dispatcher.on_event("im.message.receive_v1", move |event| {
            let bridge = bridge.clone();
            async move {
                // 解析 event.message.content (JSON string) 里的 text
                let text = event
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_str())
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                    .and_then(|j| {
                        j.get("text")
                            .and_then(|t| t.as_str())
                            .map(|t| t.to_string())
                    })
                    .unwrap_or_default();

                // 记下发送者 open_id（设置页「一键回填接收方」用）
                let sender_open_id = event
                    .get("sender")
                    .and_then(|s| s.get("sender_id"))
                    .and_then(|i| i.get("open_id"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                if let Some(open_id) = sender_open_id {
                    info!("[feishu] sender open_id={}", open_id);
                    *bridge.last_sender_open_id.write().await = Some(open_id);
                }

                if !text.is_empty() {
                    info!("[feishu] received im.message.receive_v1, text={}", text);
                    if let Some(tx) = bridge.user_input_tx.read().await.clone() {
                        try_forward(&tx, &text, "feishu").await;
                    } else {
                        info!(
                            "[feishu] user_input_tx not set, message dropped (agent not waiting)"
                        );
                    }
                }
                Ok(())
            }
        });

        let bridge2 = Arc::clone(self);

        // ── 注册 card.action.trigger handler ──
        // 交互卡片按钮点击（如"继续等待"、"取消任务"）
        dispatcher = dispatcher.on_card_action_trigger(move |req| {
            let bridge = bridge2.clone();
            async move {
                // 从 card.action.trigger 的 action.value 里提取 payload
                // req.action 是 Option<CallbackAction>
                let value_text = req
                    .action
                    .as_ref()
                    .and_then(|a| a.value.get("text"))
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        req.action
                            .as_ref()
                            .and_then(|a| a.value.get("answer"))
                            .and_then(|v| v.as_str())
                    })
                    .or_else(|| {
                        req.action
                            .as_ref()
                            .map(|a| a.input_value.as_str())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_default()
                    .to_string();

                if !value_text.is_empty() {
                    info!(
                        "[feishu] card.action.trigger received, value={}",
                        value_text
                    );
                    if let Some(tx) = bridge.user_input_tx.read().await.clone() {
                        try_forward(&tx, &value_text, "feishu").await;
                    }
                }

                // 返回空响应（toast=None, card=None）
                Ok(larksuite_oapi_sdk_rs::event::CardActionTriggerResponse {
                    toast: None,
                    card: None,
                })
            }
        });

        let ws_client = client.ws_client(dispatcher).auto_reconnect(true);
        let control = ws_client.control();

        // 保存 control 以便之后优雅关闭
        *self.ws_control.write().await = Some(control);

        // spawn 长连接任务
        let this_for_exit = Arc::clone(self);
        let handle = tokio::spawn(async move {
            info!("[feishu] WS starting...");
            match ws_client.start().await {
                Ok(()) => {
                    info!("[feishu] WS exited normally");
                    this_for_exit
                        .emit_conn_state(false, "WS exited normally")
                        .await;
                }
                Err(e) => {
                    error!("[feishu] WS exited with error: {:?}", e);
                    this_for_exit
                        .emit_conn_state(false, &format!("WS exited with error: {:?}", e))
                        .await;
                }
            }
        });

        *self.ws_handle.write().await = Some(handle);
        info!("[feishu] WS spawned");
        Ok(())
    }

    // ── 核心：REST 发消息 ──

    pub async fn send_text(&self, text: &str) -> Result<(), LarkError> {
        let cfg = self.config.read().await.clone();
        if !cfg.enabled || cfg.target_open_id.is_empty() {
            return Ok(());
        }
        let client = self.client.read().await.clone();
        let client = match client {
            Some(c) => c,
            None => {
                warn!("[feishu] client not ready, send_text skipped");
                return Ok(());
            }
        };

        let receive_id_type = if cfg.target_open_id.starts_with("oc_") {
            "chat_id"
        } else {
            "open_id"
        };

        let content = serde_json::json!({ "text": text }).to_string();
        let body = CreateMessageReqBody {
            receive_id: Some(cfg.target_open_id.clone()),
            msg_type: Some("text".to_string()),
            content: Some(content),
            uuid: Some(uuid::Uuid::new_v4().to_string()),
        };

        client
            .im()
            .message
            .create(receive_id_type, &body, &RequestOption::default())
            .await?;
        Ok(())
    }

    /// 发送飞书交互卡片（JSON 格式由调用方提供）
    pub async fn send_card(&self, card_json: &str) -> Result<(), LarkError> {
        let cfg = self.config.read().await.clone();
        if !cfg.enabled || cfg.target_open_id.is_empty() {
            return Ok(());
        }
        let client = self.client.read().await.clone();
        let client = match client {
            Some(c) => c,
            None => {
                warn!("[feishu] client not ready, send_card skipped");
                return Ok(());
            }
        };

        let receive_id_type = if cfg.target_open_id.starts_with("oc_") {
            "chat_id"
        } else {
            "open_id"
        };

        let body = CreateMessageReqBody {
            receive_id: Some(cfg.target_open_id.clone()),
            msg_type: Some("interactive".to_string()),
            content: Some(card_json.to_string()),
            uuid: Some(uuid::Uuid::new_v4().to_string()),
        };

        client
            .im()
            .message
            .create(receive_id_type, &body, &RequestOption::default())
            .await?;
        Ok(())
    }

    // ── 测试发送探针 ──

    pub async fn test_send(&self, probe_text: &str) -> Result<String, String> {
        let cfg = self.config.read().await.clone();
        let client = {
            let g = self.client.read().await;
            g.clone()
        };
        let client = match client {
            Some(c) => c,
            None => {
                self.rebuild_client(&cfg.app_id, &cfg.app_secret).await;
                self.client
                    .read()
                    .await
                    .clone()
                    .ok_or_else(|| "客户端初始化失败".to_string())?
            }
        };

        let receive_id_type = if cfg.target_open_id.starts_with("oc_") {
            "chat_id"
        } else {
            "open_id"
        };

        let content = serde_json::json!({ "text": probe_text }).to_string();
        let body = CreateMessageReqBody {
            receive_id: Some(cfg.target_open_id.clone()),
            msg_type: Some("text".to_string()),
            content: Some(content),
            uuid: Some(uuid::Uuid::new_v4().to_string()),
        };

        let resp = client
            .im()
            .message
            .create(receive_id_type, &body, &RequestOption::default())
            .await
            .map_err(|e| format!("飞书发送失败: {:?}", e))?;

        let msg_id = resp
            .data
            .as_ref()
            .and_then(|d| d.message_id.as_deref())
            .unwrap_or("");
        Ok(format!("发送成功（message_id={}）", msg_id))
    }
}

// =============================================================================
// 诊断工具
// =============================================================================

/// 测试飞书 app_id/app_secret 是否有效。
/// 实现：直接向 `auth/v3/tenant_access_token/internal` 换取 tenant_access_token。
/// 这是唯一能**确定性**判断凭证对错的探针——`LarkClient::builder().build()` 只做本地
/// 构造、不发任何请求，所以旧实现（v1.0.332 之前）填错 App Secret 也会显示"连接正常"。
pub async fn test_connection(app_id: &str, app_secret: &str) -> Result<String, String> {
    let (app_id, app_secret) = (app_id.trim(), app_secret.trim());
    if app_id.is_empty() || app_secret.is_empty() {
        return Err("App ID / App Secret 不能为空".to_string());
    }

    let resp = reqwest::Client::new()
        .post("https://open.feishu.cn/open-apis/auth/v3/tenant_access_token/internal")
        .json(&serde_json::json!({ "app_id": app_id, "app_secret": app_secret }))
        .send()
        .await
        .map_err(|e| format!("网络请求失败：{e}"))?;

    let status = resp.status();
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("响应解析失败（HTTP {status}）：{e}"))?;

    let code = body.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
    if code == 0 {
        let expire = body
            .get("expire")
            .and_then(|v| v.as_i64())
            .map(|s| format!("，token 有效期 {s} 秒"))
            .unwrap_or_default();
        Ok(format!(
            "飞书凭证校验通过（App ID / App Secret 有效{expire}）"
        ))
    } else {
        let msg = body
            .get("msg")
            .and_then(|m| m.as_str())
            .unwrap_or("未知错误");
        Err(format!(
            "飞书凭证校验失败：code={code}, msg={msg}\n常见原因：App Secret 复制不全或已重置；应用未发布（需在「版本管理与发布」创建版本并通过审核）"
        ))
    }
}

#[cfg(test)]
mod tests {
    /// 回归：飞书入站注入在用户输入通道**已满**时必须立即返回，绝不阻塞 WS 事件循环。
    ///
    /// 缺陷背景：`try_forward` 前身是 `tx.send(...).await`，而 `user_input_tx` 容量只有 4、
    /// 接收端只在 ask_user 等待时才 recv。飞书在 WS 事件回调里直接处理消息，通道一满
    /// 整个长连接就停止消费（与 `channel_connectors::forward` 已修复的 ClawBot 卡死同源）。
    #[tokio::test]
    async fn try_forward_does_not_block_when_user_input_channel_full() {
        let (tx, _rx) = tokio::sync::mpsc::channel::<String>(4);
        for i in 0..4 {
            super::try_forward(&tx, &format!("msg-{i}"), "test").await;
        }
        // 第 5 条会命中 Full：必须在有限时间内返回（不能挂起）。
        let overflow = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            super::try_forward(&tx, "msg-overflow", "test"),
        )
        .await;
        assert!(
            overflow.is_ok(),
            "通道满时 try_forward 阻塞了调用任务（飞书 WS 事件循环会被卡死）"
        );
    }
}
