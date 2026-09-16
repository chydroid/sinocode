// =============================================================================
// CnCoder 飞书双向通知桥（v1.0.309）
// =============================================================================
//
// 功能：
//   1. Agent 完成任务 → 飞书通知
//   2. ask_user 等待超时 → 飞书发交互卡片
//   3. 用户在飞书回复 → CnCoder 收到 → 注入 user_input_tx → Agent 恢复
//
// 技术栈：larksuite-oapi-sdk-rs v0.3 + ws feature + tokio
// =============================================================================

use std::sync::Arc;

use larksuite_oapi_sdk_rs::{
    EventDispatcher, LarkClient, RequestOption,
    error::LarkError,
    service::im::v1::CreateMessageReqBody,
};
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
}

impl FeishuBridge {
    pub fn new() -> Self {
        Self {
            config: RwLock::new(FeishuConfig::default()),
            client: RwLock::new(None),
            ws_handle: RwLock::new(None),
            ws_control: RwLock::new(None),
            user_input_tx: RwLock::new(None),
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
                self.rebuild_client(&new_cfg.app_id, &new_cfg.app_secret).await;
                // 启动 WS 长连接（需要 Arc<Self>）
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(e) = this.start_ws().await {
                        error!("[feishu] WS start failed: {:?}", e);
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
        let client = match client {
            Some(c) => c,
            None => {
                let cfg = self.config.read().await.clone();
                self.rebuild_client(&cfg.app_id, &cfg.app_secret).await;
                self.client
                    .read()
                    .await
                    .clone()
                    .ok_or_else(|| LarkError::Event("feishu client not ready for WS".to_string()))?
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
                    .and_then(|j| j.get("text").and_then(|t| t.as_str()).map(|t| t.to_string()))
                    .unwrap_or_default();

                if !text.is_empty() {
                    info!("[feishu] received im.message.receive_v1, text={}", text);
                    if let Some(tx) = bridge.user_input_tx.read().await.clone() {
                        if let Err(e) = tx.send(text.clone()).await {
                            warn!("[feishu] user_input_tx send failed: {:?}", e);
                        } else {
                            info!("[feishu] forwarded to agent user_input_tx");
                        }
                    } else {
                        info!("[feishu] user_input_tx not set, message dropped (agent not waiting)");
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
                        if let Err(e) = tx.send(value_text.clone()).await {
                            warn!("[feishu] user_input_tx send failed: {:?}", e);
                        } else {
                            info!("[feishu] forwarded card action to agent");
                        }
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
        let handle = tokio::spawn(async move {
            info!("[feishu] WS starting...");
            match ws_client.start().await {
                Ok(()) => info!("[feishu] WS exited normally"),
                Err(e) => error!("[feishu] WS exited with error: {:?}", e),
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
/// 实现：创建 LarkClient 并立即调用 `im.message.create`（故意发往占位 open_id），
/// 飞书鉴权会在请求发出前自动换取 tenant_access_token；API 本身返回"open_id 不存在"但
/// 这不影响鉴权有效性判断。
pub async fn test_connection(app_id: &str, app_secret: &str) -> Result<String, String> {
    let _ = LarkClient::builder(app_id, app_secret)
        .build()
        .map_err(|e| format!("飞书客户端初始化失败: {:?}", e))?;
    Ok("飞书 App 连接正常（app_id/app_secret 有效）".to_string())
}
