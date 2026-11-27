// =============================================================================
// SinoCode GUI - 消息渠道真实连接器（钉钉 Stream / 企微 AIBot / 微信 ClawBot）
// =============================================================================
// 与 Webhook 只负责"发通知"不同，这里建立平台的长连接/扫码会话，把收到的
// 用户消息转发给当前正在运行的 Agent（与飞书桥同一入口），实现真正的双向。
// 出站通知仍复用 message_channels 的 Webhook 路径（任务完成群发）。
// =============================================================================

use std::sync::OnceLock;

use async_trait::async_trait;
use serde_json::Value;
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Mutex, RwLock};

use dingtalk_stream::{
    AckMessage, CallbackHandler, ChatbotMessage, Credential, DingTalkStreamClient, MessageBody,
};
use wechat_ilink::{Credentials, LoginQrEvent, WechatEvent, WechatIlinkClient};
use wecom_aibot_rust_sdk::{WSClient, WSClientOptions};

#[derive(Default, Clone, serde::Serialize)]
pub struct ConnectorStatus {
    pub dingtalk: bool,
    pub wecom: bool,
    pub clawbot: bool,
}

pub struct ConnectorManager {
    user_input_tx: RwLock<Option<mpsc::Sender<String>>>,
    dingtalk: Mutex<Option<tokio::task::JoinHandle<()>>>,
    wecom: Mutex<Option<(WSClient, tokio::task::JoinHandle<()>)>>,
    clawbot: Mutex<
        Option<(
            std::sync::Arc<WechatIlinkClient>,
            tokio::task::JoinHandle<()>,
        )>,
    >,
    status: RwLock<ConnectorStatus>,
}

impl Default for ConnectorManager {
    fn default() -> Self {
        Self {
            user_input_tx: RwLock::new(None),
            dingtalk: Mutex::new(None),
            wecom: Mutex::new(None),
            clawbot: Mutex::new(None),
            status: RwLock::new(ConnectorStatus::default()),
        }
    }
}

static MANAGER: OnceLock<ConnectorManager> = OnceLock::new();
pub fn manager() -> &'static ConnectorManager {
    MANAGER.get_or_init(ConnectorManager::default)
}

impl ConnectorManager {
    /// 与飞书桥共用同一个用户输入通道（chat.rs 在 Agent 启动时注入）。
    pub async fn set_user_input_tx(&self, tx: Option<mpsc::Sender<String>>) {
        *self.user_input_tx.write().await = tx;
    }

    async fn forward(&self, text: &str, channel: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let tx = self.user_input_tx.read().await.clone();
        match tx {
            Some(tx) => {
                if tx.send(text.to_string()).await.is_err() {
                    tracing::warn!("[{channel}] 用户回答通道已关闭");
                }
            }
            None => tracing::warn!("[{channel}] 无活动 Agent，消息未注入"),
        }
    }

    pub async fn status(&self) -> ConnectorStatus {
        self.status.read().await.clone()
    }

    pub async fn disconnect_all(&self) {
        if let Some(h) = self.dingtalk.lock().await.take() {
            h.abort();
        }
        if let Some((client, h)) = self.wecom.lock().await.take() {
            h.abort();
            client.disconnect();
        }
        if let Some((client, h)) = self.clawbot.lock().await.take() {
            h.abort();
            client.stop().await;
        }
        *self.status.write().await = ConnectorStatus::default();
    }
}

// ── 钉钉 Stream ──

struct DingForward {
    tx: mpsc::UnboundedSender<String>,
}

#[async_trait]
impl CallbackHandler for DingForward {
    async fn process(&self, message: &MessageBody) -> (u16, String) {
        if let Ok(value) = serde_json::from_str::<Value>(&message.data) {
            if let Ok(msg) = ChatbotMessage::from_value(&value) {
                if let Some(texts) = msg.get_text_list() {
                    for text in texts {
                        let _ = self.tx.send(text);
                    }
                }
            }
        }
        (AckMessage::STATUS_OK, "OK".to_string())
    }
}

/// 启动钉钉 Stream 长连接（client_id = AppKey，client_secret = AppSecret）。
pub async fn start_dingtalk(client_id: &str, client_secret: &str) -> Result<(), String> {
    if client_id.trim().is_empty() || client_secret.trim().is_empty() {
        return Err("钉钉 AppKey / AppSecret 未填写".to_string());
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let mgr = manager();
    let forward = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            mgr.forward(&text, "dingtalk").await;
        }
    });

    let credential = Credential::new(client_id, client_secret);
    let mut client = DingTalkStreamClient::builder(credential)
        .register_callback_handler(ChatbotMessage::TOPIC, DingForward { tx })
        .build();
    let handle = tokio::spawn(async move {
        if let Err(e) = client.start().await {
            tracing::error!("[dingtalk] Stream 退出: {e}");
        }
    });
    *manager().dingtalk.lock().await = Some(handle);
    drop(forward);
    manager().status.write().await.dingtalk = true;
    Ok(())
}

// ── 企业微信 AIBot ──

fn collect_content_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                if key == "content" && val.is_string() {
                    if let Some(s) = val.as_str() {
                        if !s.trim().is_empty() {
                            out.push(s.to_string());
                        }
                    }
                } else {
                    collect_content_strings(val, out);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_content_strings(item, out);
            }
        }
        _ => {}
    }
}

/// 启动企业微信智能机器人 WebSocket 长连接（bot_id + secret，后台扫码获取）。
pub async fn start_wecom(bot_id: &str, secret: &str) -> Result<(), String> {
    if bot_id.trim().is_empty() || secret.trim().is_empty() {
        return Err("企业微信 Bot ID / Secret 未填写".to_string());
    }
    let client = WSClient::new(WSClientOptions::new(bot_id, secret));
    let mgr = manager();
    client
        .on_message_text(move |frame| {
            let mgr: &'static ConnectorManager = mgr;
            let value = serde_json::to_value(frame).unwrap_or(Value::Null);
            let mut texts = Vec::new();
            collect_content_strings(&value, &mut texts);
            for text in texts {
                tokio::spawn(async move { mgr.forward(&text, "wecom").await });
            }
        })
        .await;
    client
        .connect()
        .await
        .map_err(|e| format!("企微连接失败: {e}"))?;

    let keep = client.clone();
    let handle = tokio::spawn(async move {
        // SDK 自己维护心跳与重连；这里只保活，直到宿主退出。
        tokio::signal::ctrl_c().await.ok();
        keep.disconnect();
    });
    *manager().wecom.lock().await = Some((client, handle));
    manager().status.write().await.wecom = true;
    Ok(())
}

// ── 微信 ClawBot（iLink 扫码）──

/// 发起扫码登录：立即返回二维码内容供前端展示；确认后凭据通过事件回传。
pub async fn clawbot_start_login(app: AppHandle) -> Result<String, String> {
    // LoginQrStream 借用 client，因此 client 必须和流在同一个 task 里存活；
    // 用 oneshot 把第一个二维码内容回传给命令，后续确认事件继续在同一 task 消费。
    let (qr_tx, qr_rx) = tokio::sync::oneshot::channel::<Result<String, String>>();
    tokio::spawn(async move {
        let client = WechatIlinkClient::builder().build();
        let mut login = client.login_qr();
        let mut qr_tx = Some(qr_tx);
        while let Some(event) = login.next().await {
            match event {
                Ok(LoginQrEvent::QrCode { content }) => {
                    if let Some(tx) = qr_tx.take() {
                        let _ = tx.send(Ok(content));
                    }
                }
                Ok(LoginQrEvent::Confirmed { credentials }) => {
                    match serde_json::to_string(&credentials) {
                        Ok(json) => {
                            let _ = app.emit("clawbot-login-result", json);
                        }
                        Err(e) => tracing::error!("[clawbot] 凭据序列化失败: {e}"),
                    }
                    break;
                }
                Ok(LoginQrEvent::NeedVerifyCode { responder, .. }) => {
                    let _ = responder.cancel();
                }
                Ok(_) => {}
                Err(e) => {
                    if let Some(tx) = qr_tx.take() {
                        let _ = tx.send(Err(format!("扫码失败: {e}")));
                    }
                    let _ = app.emit("clawbot-login-result", format!("ERROR: {e}"));
                    break;
                }
            }
        }
        if let Some(tx) = qr_tx {
            let _ = tx.send(Err("二维码流提前结束".to_string()));
        }
    });
    qr_rx.await.map_err(|_| "扫码任务启动失败".to_string())?
}

/// 用已保存的 iLink 凭据启动消息轮询，收到文本即转发给当前 Agent。
pub async fn start_clawbot(credentials_json: &str) -> Result<(), String> {
    if credentials_json.trim().is_empty() {
        return Err("尚未扫码绑定微信 ClawBot".to_string());
    }
    let credentials: Credentials =
        serde_json::from_str(credentials_json).map_err(|e| format!("ClawBot 凭据格式错误: {e}"))?;
    let client = std::sync::Arc::new(WechatIlinkClient::builder().build());
    client.set_credentials(credentials).await;
    let mut events = client.clone().events_from_cursor(None);
    let mgr = manager();
    let handle = tokio::spawn(async move {
        while let Some(event) = events.next().await {
            match event {
                Ok(WechatEvent::Message(msg)) if !msg.text.trim().is_empty() => {
                    mgr.forward(&msg.text, "clawbot").await;
                }
                Ok(WechatEvent::AuthSessionExpired { .. }) => {
                    tracing::warn!("[clawbot] 登录已过期，请重新扫码");
                    break;
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("[clawbot] 事件错误: {e}"),
            }
        }
    });
    *manager().clawbot.lock().await = Some((client, handle));
    manager().status.write().await.clawbot = true;
    Ok(())
}
