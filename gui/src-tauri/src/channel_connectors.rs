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
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

/// 注入 Tauri AppHandle（setup 钩子调用），用于 emit 渠道状态事件到前端
pub fn set_app_handle(handle: AppHandle) {
    let _ = APP_HANDLE.set(handle);
}

pub fn manager() -> &'static ConnectorManager {
    MANAGER.get_or_init(ConnectorManager::default)
}

impl ConnectorManager {
    /// 与飞书桥共用同一个用户输入通道（chat.rs 在 Agent 启动时注入）。
    pub async fn set_user_input_tx(&self, tx: Option<mpsc::Sender<String>>) {
        *self.user_input_tx.write().await = tx;
    }

    /// 把渠道收到的消息转发给当前 Agent 的用户输入通道。
    ///
    /// 【必须非阻塞】`user_input_tx` 是容量 4 的 `mpsc::Sender`，而接收端
    /// （`AgentLoop::run` 的 ask_user 分支）**只在等待用户输入时才 recv**。
    /// 用一个会 `await` 的 `send` 意味着：Agent 不在等待状态时，第 5 条渠道消息
    /// 就会永久阻塞调用它的任务——
    /// - 企微那侧是 `tokio::spawn`，影响可控；
    /// - **ClawBot 那侧在事件轮询循环里直接 `mgr.forward(...).await`**，
    ///   一旦阻塞，整个 iLink 事件流停止消费（登录过期、二维码状态都不再更新）。
    ///
    /// 这些是"用户临时在外部渠道说话"的低频消息，没有必须排队的语义：
    /// 通道满说明 Agent 正忙且已有积压，直接丢弃并告警比卡死连接正确。
    async fn forward(&self, text: &str, channel: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let tx = self.user_input_tx.read().await.clone();
        match tx {
            Some(tx) => match tx.try_send(text.to_string()) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!("[{channel}] 用户输入通道已满（Agent 忙碌），本条消息已丢弃");
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    tracing::warn!("[{channel}] 用户回答通道已关闭");
                }
            },
            None => tracing::warn!("[{channel}] 无活动 Agent，消息未注入"),
        }
    }

    pub async fn status(&self) -> ConnectorStatus {
        self.status.read().await.clone()
    }

    /// emit 渠道连接状态变化到前端（前端监听 "channel-status-changed" 事件）
    async fn emit_status_changed(&self, channel: &str, connected: bool) {
        if let Some(app) = APP_HANDLE.get() {
            let _ = app.emit(
                "channel-status-changed",
                serde_json::json!({
                    "channel": channel,
                    "connected": connected,
                }),
            );
        }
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
    if let Err(e) = client.get_access_token().await {
        forward.abort();
        return Err(format!(
            "钉钉凭证校验失败（AppKey / AppSecret 或应用未发布）: {e}"
        ));
    }
    let handle = tokio::spawn(async move {
        if let Err(e) = client.start().await {
            tracing::error!("[dingtalk] Stream 退出: {e}");
            // DSH：连接退出后必须回写状态，否则前端误报「已连接」
            manager().status.write().await.dingtalk = false;
            manager().emit_status_changed("dingtalk", false).await;
        }
    });
    // 重复 connect 前先清理旧连接：否则旧 handle 泄漏、旧 client 仍在收消息，
    // 造成任务与连接双重泄漏（同一渠道反复点连接即可复现）。
    if let Some(old) = manager().dingtalk.lock().await.take() {
        old.abort();
    }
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
        // SDK 在断线/心跳超时后只退出接收循环，不会自动重建连接。
        // 这里周期性检查连接状态并重连；connect() 内部会维护认证帧与心跳，
        // 重复调用在已连接时是幂等的。
        // DSH core/ws.ts:52-65：重连退避加抖动，防多实例同步重连风暴。
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
        ticker.tick().await;
        let mut wecom_backoff = std::time::Duration::from_secs(30);
        loop {
            ticker.tick().await;
            if !keep.is_connected() {
                tracing::warn!("[wecom] WebSocket 已断开，尝试重连");
                if let Err(e) = keep.connect().await {
                    tracing::warn!("[wecom] 重连失败: {e}");
                    // DSH：重连失败后状态回写，避免前端误报「已连接」
                    manager().status.write().await.wecom = false;
                    manager().emit_status_changed("wecom", false).await;
                    // 退避：基础间隔 + 抖动，指数增长至封顶 300s
                    let jitter = std::time::Duration::from_millis(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64 % 1000)
                            .unwrap_or(0),
                    );
                    let wait = wecom_backoff + jitter;
                    tracing::warn!("[wecom] 退避 {:?} 后重试", wait);
                    tokio::time::sleep(wait).await;
                    wecom_backoff = (wecom_backoff * 2).min(std::time::Duration::from_secs(300));
                } else {
                    // 重连成功，状态回写 + 退避重置
                    manager().status.write().await.wecom = true;
                    manager().emit_status_changed("wecom", true).await;
                    wecom_backoff = std::time::Duration::from_secs(30);
                }
            }
        }
    });
    // 重复 connect 前先清理旧连接（abort 任务 + 断开 client），避免泄漏。
    if let Some((old_client, old_handle)) = manager().wecom.lock().await.take() {
        old_handle.abort();
        old_client.disconnect();
    }
    *manager().wecom.lock().await = Some((client, handle));
    manager().status.write().await.wecom = true;
    Ok(())
}

// ── 微信 ClawBot（iLink 扫码）──

/// 发起扫码登录：立即返回二维码内容供前端展示；确认后凭据通过事件回传。
pub async fn clawbot_start_login(app: AppHandle) -> Result<String, String> {
    if let Some((client, handle)) = manager().clawbot.lock().await.take() {
        handle.abort();
        client.stop().await;
    }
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
    if credentials.token.trim().is_empty() || credentials.base_url.trim().is_empty() {
        return Err("ClawBot 凭据缺少 token 或 baseUrl，请重新扫码绑定".to_string());
    }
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
    // 重复 connect 前先清理旧连接（abort 任务 + 停止 client），避免泄漏。
    if let Some((old_client, old_handle)) = manager().clawbot.lock().await.take() {
        old_handle.abort();
        old_client.stop().await;
    }
    *manager().clawbot.lock().await = Some((client, handle));
    manager().status.write().await.clawbot = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    /// 回归（2026-11-27 复核发现的阻断缺陷）：钉钉渠道的 HTTP 客户端构建**不得 panic**。
    ///
    /// 本仓库把 dingtalk-stream 的 reqwest 打成 `rustls-no-provider`（避开 MinGW 下
    /// aws-lc-sys 缺 nanosleep64 的链接失败）。reqwest 0.13 在该 feature 且未启用
    /// `__rustls-aws-lc-rs` 时，`Client::builder().build()` 会直接
    /// `panic!("No rustls crypto provider is configured...")`，而钉钉的
    /// `HttpClient::with_timeout` 又 `.expect("Failed to build HTTP client")` ——
    /// 结果是 `start_dingtalk` 必崩、钉钉消息渠道完全不可用。
    ///
    /// 修复：钉钉 SDK 侧 `ensure_rustls_provider()` 在构建 client 前安装 ring provider。
    #[test]
    fn dingtalk_http_client_build_does_not_panic() {
        let built = std::panic::catch_unwind(|| {
            let _client = dingtalk_stream::transport::http::HttpClient::new();
        });
        assert!(
            built.is_ok(),
            "HttpClient::new() panic：rustls provider 未安装（钉钉渠道将不可用）"
        );
    }

    /// 回归：渠道转发在用户输入通道**已满**时必须立即返回，绝不阻塞调用任务。
    ///
    /// 缺陷背景：`forward` 原先用 `tx.send(...).await`，而 `user_input_tx` 容量只有 4、
    /// 接收端只在 ask_user 等待时才 recv。ClawBot 在事件轮询循环里直接 await
    /// `forward`，通道一满整个 iLink 事件流就停止消费。改为 `try_send` + 满即丢弃。
    #[tokio::test]
    async fn forward_does_not_block_when_user_input_channel_full() {
        let mgr = super::manager();
        // 容量 4 的通道；不消费 receiver，制造"满"。
        let (tx, _rx) = tokio::sync::mpsc::channel::<String>(4);
        mgr.set_user_input_tx(Some(tx)).await;
        for i in 0..4 {
            mgr.forward(&format!("msg-{i}"), "test").await;
        }
        // 第 5 条会命中 Full：必须在有限时间内返回（不能挂起）。
        let overflow = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            mgr.forward("msg-overflow", "test"),
        )
        .await;
        assert!(
            overflow.is_ok(),
            "通道满时 forward 阻塞了调用任务（ClawBot 事件循环会被卡死）"
        );
        mgr.set_user_input_tx(None).await;
    }

    /// 构造 client 之后，进程内必须已有 provider（证明 install_default 生效）。
    #[test]
    fn dingtalk_client_build_installs_rustls_provider() {
        let _client = dingtalk_stream::transport::http::HttpClient::new();
        assert!(
            rustls::crypto::CryptoProvider::get_default().is_some(),
            "构造后仍无 rustls provider：ensure_rustls_provider 未生效"
        );
    }
}
