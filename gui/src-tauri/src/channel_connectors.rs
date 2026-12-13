// =============================================================================
// SinoCode GUI - 消息渠道真实连接器（钉钉 Stream / 企微 AIBot / 微信 ClawBot）
// =============================================================================
// 与 Webhook 只负责"发通知"不同，这里建立平台的长连接/扫码会话，把收到的
// 用户消息注入 Agent（与飞书桥同一入口），实现真正的双向。
// 出站通知复用 message_channels 的 Webhook 路径 + ClawBot iLink reply
// （双通道：长连接负责接收，出站走 webhook；webhook 未配置时回退 reply）。
//
// 入站分流（对标 DSH host.ts onChannelMessage 的 busy/idle 分流）：
//   - Agent 正在等待输入（ask_user / 审批）→ `forward` 直接 try_send 注入通道；
//   - Agent 空闲 / 未启动 / 忙碌 → 消息进 `channel_input` 队列，由
//     `process_channel_message` 自动触发处理（在默认项目目录新建或复用
//     渠道专用会话）。出站经 `notify_clawbot_outbound` 回发到微信，
//     保证"发必有响应"。
// =============================================================================

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde_json::Value;
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Mutex, RwLock};

/// 渠道输入队列条目（消息 + 入队时刻，供消费端做新鲜度/顺序判断）。
pub type ChannelInputItem = (String, std::time::SystemTime, String);

use dingtalk_stream::{
    AckMessage, CallbackHandler, ChatbotMessage, Credential, DingTalkStreamClient, MessageBody,
};
use wechat_ilink::{Credentials, LoginQrEvent, WechatEvent, WechatIlinkClient};
use wecom_aibot_rust_sdk::{WSClient, WSClientOptions};

use crate::AppState;

#[derive(Default, Clone, serde::Serialize)]
pub struct ConnectorStatus {
    pub dingtalk: bool,
    pub wecom: bool,
    pub clawbot: bool,
}

pub struct ConnectorManager {
    user_input_tx: RwLock<Option<mpsc::Sender<String>>>,
    /// 渠道输入队列（agent 不在等待态时入站消息暂存，由渠道自动处理入口消费）。
    pub channel_input: RwLock<Vec<ChannelInputItem>>,
    /// 出站通知回发通道：agent 完成/回复时把消息发回渠道。
    #[allow(dead_code)]
    #[allow(clippy::type_complexity)]
    outbound_notify: RwLock<Option<Box<dyn Fn(&str) + Send + Sync>>>,
    /// 最近一次 ClawBot 入站消息的回复上下文（user_id + context_token + account_key），
    /// 供 `notify_clawbot_outbound` 走 `WechatIlinkClient::send_text_with_context` 回发。
    last_clawbot_context: RwLock<Option<wechat_ilink::WechatContext>>,
    /// 渠道消息消费互斥标志（对标 DSH `pending_channel`）：`forward` 进队列后置 true，
    /// `process_channel_message` 消费前校验并清零。保证同一时刻最多一条在途，
    /// 避免并发触发 `send_message` 撞 send_lock。
    pending_channel: std::sync::atomic::AtomicBool,
    /// 渠道专用会话 ID：渠道消息自动创建的会话，后续消息复用同一会话。
    /// 用户明确说"新建会话"时才重置为 None。
    channel_session_id: RwLock<Option<String>>,
    /// 渠道消息处理互斥锁：保证同一时刻只有一个 `process_channel_message`
    /// 在消费队列并发起 agent 任务，把并发到达的渠道消息（A/B/C）串行成
    /// 顺序处理，避免重复取队列 / 并发写 channel_session_id。
    channel_processing: Mutex<()>,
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
            channel_input: RwLock::new(Vec::new()),
            outbound_notify: RwLock::new(None),
            last_clawbot_context: RwLock::new(None),
            pending_channel: std::sync::atomic::AtomicBool::new(false),
            channel_session_id: RwLock::new(None),
            channel_processing: Mutex::new(()),
            dingtalk: Mutex::new(None),
            wecom: Mutex::new(None),
            clawbot: Mutex::new(None),
            status: RwLock::new(ConnectorStatus::default()),
        }
    }
}

static MANAGER: OnceLock<ConnectorManager> = OnceLock::new();
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static APP_STATE: OnceLock<Arc<AppState>> = OnceLock::new();

/// 注入 Tauri AppHandle（setup 钩子调用），用于 emit 渠道状态事件到前端
pub fn set_app_handle(handle: AppHandle) {
    let _ = APP_HANDLE.set(handle);
}

/// 注入 AppState（setup 钩子调用），用于渠道消息自动触发处理
pub fn set_app_state(state: Arc<AppState>) {
    let _ = APP_STATE.set(state);
}

pub fn manager() -> &'static ConnectorManager {
    MANAGER.get_or_init(ConnectorManager::default)
}

impl ConnectorManager {
    /// 与飞书桥共用同一个用户输入通道（chat.rs 在 Agent 启动时注入）。
    pub async fn set_user_input_tx(&self, tx: Option<mpsc::Sender<String>>) {
        *self.user_input_tx.write().await = tx;
    }

    /// 渠道收到的用户消息入站分流（对标 DSH host.ts `onChannelMessage` 的忙/闲分流）。
    ///
    /// 分流规则：
    /// 1. Agent 正在等待输入（`user_input_tx` 已注入且通道未满）→ `try_send` 即时消费；
    /// 2. Agent 空闲 / 未启动 / 忙碌且通道满 → 进 `channel_input` 队列，
    ///    由 `process_channel_message` 自动触发处理（在默认项目目录新建或复用
    ///    渠道专用会话），出站经 `notify_clawbot_outbound` 回发到渠道侧。
    ///
    /// 【必须非阻塞】`user_input_tx` 是容量 4 的 `mpsc::Sender`，而接收端
    /// （`AgentLoop::run` 的 ask_user 分支）**只在等待用户输入时才 recv**。
    /// 用一个会 `await` 的 `send` 意味着：Agent 不在等待状态时，第 5 条渠道消息
    /// 就会永久阻塞调用它的任务——
    /// - 企微那侧是 `tokio::spawn`，影响可控；
    /// - **ClawBot 那侧在事件轮询循环里直接 `mgr.forward(...).await`**，
    ///   一旦阻塞，整个 iLink 事件流停止消费（登录过期、二维码状态都不再更新）。
    ///
    /// 这些是"用户临时在外部渠道说话"的低频消息，`channel_input` 队列无界
    /// （人工发消息不会洪泛），排队而非丢弃。
    async fn forward(&self, text: &str, channel: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let tx = self.user_input_tx.read().await.clone();
        let injected = match tx {
            Some(ref tx) => match tx.try_send(text.to_string()) {
                Ok(()) => {
                    tracing::info!("[{channel}] 渠道消息已注入 Agent 输入通道");
                    true
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!("[{channel}] 用户输入通道已满（Agent 忙碌），转入渠道队列");
                    false
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                    tracing::warn!("[{channel}] 用户回答通道已关闭，转入渠道队列");
                    false
                }
            },
            None => {
                tracing::warn!("[{channel}] 无活动 Agent，转入渠道队列（自动处理）");
                false
            }
        };
        if !injected {
            // agent 不在等待态 → 进渠道输入队列，等待 process_channel_message 自动处理。
            // 无界队列，渠道消息低频（人工发消息），不丢弃。
            self.channel_input.write().await.push((
                text.to_string(),
                std::time::SystemTime::now(),
                channel.to_string(),
            ));
            // 置 pending_channel 标志（对标 DSH）：同一时刻最多一条在途，
            // 避免并发触发 send_message 撞 send_lock。
            self.pending_channel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            // 出站回发：让用户在渠道侧看到"已收到"的即时反馈（不丢消息语义）。
            // 对标 DSH host.ts：渠道消息进队列后渠道侧有响应路径。
            notify_clawbot_outbound(&format!("[SinoCode] 已收到消息「{text}」，正在处理中")).await;
            // 自动触发处理：spawn 一个任务调用 process_channel_message
            // （不能直接调用，因为 forward 本身在 ClawBot 事件循环里，
            //  如果阻塞会卡死整个事件流）。
            let state_arc = APP_STATE.get().cloned();
            let app_handle = APP_HANDLE.get().cloned();
            if let (Some(state_arc), Some(app_handle)) = (state_arc, app_handle) {
                tokio::spawn(async move {
                    crate::commands::session::process_channel_message(state_arc, app_handle)
                        .await
                        .ok();
                });
            }
        }
    }

    /// 非破坏性查询队列是否有待消费消息。
    pub async fn has_channel_input(&self) -> bool {
        !self.channel_input.read().await.is_empty()
    }

    /// 原子取出队首一条渠道消息（FIFO），队列其余消息保持原位。
    ///
    /// `process_channel_message` 用本函数消费：旧实现「take-all 再放回其余」在
    /// 取与放之间若有新消息入队，新消息会被 `extend` 排到旧消息**前面**，
    /// 破坏 FIFO。单条弹出在锁内完成，不会乱序。
    pub async fn pop_channel_input(&self) -> Option<ChannelInputItem> {
        let item = {
            let mut queue = self.channel_input.write().await;
            if queue.is_empty() {
                None
            } else {
                Some(queue.remove(0))
            }
        };
        if item.is_some() {
            self.pending_channel
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }
        item
    }

    /// 获取当前渠道专用会话 ID（None 表示尚未创建）。
    pub async fn channel_session_id(&self) -> Option<String> {
        self.channel_session_id.read().await.clone()
    }

    /// 设置渠道专用会话 ID（渠道消息自动处理时写入）。
    pub async fn set_channel_session_id(&self, id: Option<String>) {
        *self.channel_session_id.write().await = id;
    }

    /// 获取渠道处理互斥锁（跨模块串行化渠道消息消费）。
    /// `process_channel_message` 在「取队列 + 会话分配」阶段持锁，
    /// 保证同一时刻只有一个流程做这件事。
    pub fn channel_processing_lock(&self) -> &Mutex<()> {
        &self.channel_processing
    }

    /// 安装/注销出站通知回发钩子（由 `commands::chat::send_message` 在
    /// agent 完成通知时调用；webhook 出站由 `message_channels::notify_targets`
    /// 负责，ClawBot reply 兜底由 `notify_clawbot_outbound` 补充）。
    #[allow(dead_code)]
    #[allow(clippy::type_complexity)]
    pub async fn set_outbound_notify(&self, f: Option<Box<dyn Fn(&str) + Send + Sync>>) {
        *self.outbound_notify.write().await = f;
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

    /// 断开**单个**渠道。未知渠道返回 Err 且不触碰其它渠道。
    ///
    /// 回归（2026-12-13 审计）：渠道详情面板里的「断开连接」原先调无参
    /// `message_channel_disconnect` → `disconnect_all()`，在钉钉面板点一下会把
    /// 企微/ClawBot 长连接一起 abort，入站消息全部停摆。
    ///
    /// 锁顺序与 `disconnect_all` 一致：先取连接句柄（释放其锁），再写 status。
    pub async fn disconnect_channel(&self, channel: &str) -> Result<(), String> {
        match channel {
            "dingtalk" => {
                let handle = self.dingtalk.lock().await.take();
                if let Some(h) = handle {
                    h.abort();
                }
                self.status.write().await.dingtalk = false;
            }
            "wecom" => {
                let pair = self.wecom.lock().await.take();
                if let Some((client, h)) = pair {
                    h.abort();
                    client.disconnect();
                }
                self.status.write().await.wecom = false;
            }
            "clawbot" => {
                let pair = self.clawbot.lock().await.take();
                if let Some((client, h)) = pair {
                    h.abort();
                    client.stop().await;
                }
                self.status.write().await.clawbot = false;
            }
            other => return Err(format!("未知消息渠道: {other}")),
        }
        Ok(())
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

// ── 出站回发（ClawBot iLink reply）──

/// 把出站文本回发到 ClawBot 微信渠道（对标 DSH：agent 完成/回复时微信侧收到响应）。
///
/// 出站路径（双通道）：
/// 1. **主路径**：`message_channels::notify_targets`（webhook，与钉钉/企微统一出站，
///    由 `commands::chat` 在 agent `Done` 事件时调用）；
/// 2. **回退路径**：本函数——ClawBot 最近一次入站消息的 `WechatContext`（user_id +
///    context_token + account_key）经 `WechatIlinkClient::send_text_with_context`
///    直接回发微信。webhook 未配置时仍能收到响应；队列即时反馈（"已收到"）也走这条路径。
///
/// 出站时机：`forward` 分流进队列时即时告知"已收到"；agent `Done` 时由
/// `chat.rs` 同时调 `notify_targets`（webhook）和 `notify_clawbot_outbound`（兜底）。
/// `last_clawbot_context` 由 `start_clawbot` 的 `WechatEvent::Message` 分支在每次入站时更新。
pub async fn notify_clawbot_outbound(text: &str) {
    let mgr = manager();
    let ctx = mgr.last_clawbot_context.read().await.clone();
    let client_opt = {
        let guard = mgr.clawbot.lock().await;
        guard.as_ref().map(|(c, _)| std::sync::Arc::clone(c))
    };
    let (Some(client), Some(ctx)) = (client_opt, ctx) else {
        // 未连接 / 无最近入站上下文：静默跳过（webhook 路径仍负责主出站）。
        tracing::debug!("[clawbot] 出站跳过：未连接或无最近入站上下文");
        return;
    };
    let text_owned = text.to_string();
    let ctx_owned = ctx;
    let handle = tokio::spawn(async move {
        match client.send_text_with_context(&ctx_owned, &text_owned).await {
            Ok(r) => tracing::info!(
                "[clawbot] 出站回发成功: last_message_id={}",
                r.last_message_id().unwrap_or("(无)")
            ),
            Err(e) => tracing::warn!("[clawbot] 出站回发失败（webhook 路径仍负责）: {e}"),
        }
    });
    let _ = handle.await;
}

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
    let mgr = manager();
    let client_for_task = std::sync::Arc::clone(&client);
    let handle = tokio::spawn(async move {
        let mut backoff = std::time::Duration::from_secs(30);
        'outer: loop {
            let mut events = client_for_task.clone().events_from_cursor(None);
            while let Some(event) = events.next().await {
                match event {
                    Ok(WechatEvent::Message(msg)) if !msg.text.trim().is_empty() => {
                        // 记录出站回发上下文：最近入站消息的 WechatContext，
                        // 供 `notify_clawbot_outbound` 走 iLink reply 回发到微信。
                        if let Some(ref ctx) = msg.context {
                            *mgr.last_clawbot_context.write().await = Some(ctx.clone());
                        }
                        mgr.forward(&msg.text, "clawbot").await;
                        // 正常消费消息 → 重置退避
                        backoff = std::time::Duration::from_secs(30);
                    }
                    Ok(WechatEvent::AuthSessionExpired { .. }) => {
                        tracing::warn!("[clawbot] 登录已过期，请重新扫码");
                        manager().status.write().await.clawbot = false;
                        manager().emit_status_changed("clawbot", false).await;
                        break 'outer;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        // 事件流异常（网络抖动 / 限流等）：退避重连，
                        // 对标 DSH core/ws.ts:52-65「两段退避」：首连 30s 起步，
                        // 指数翻倍至 300s 封顶，成功后重置。
                        tracing::warn!("[clawbot] 事件流异常（{e}），{:?} 后退避重连", backoff);
                        manager().status.write().await.clawbot = false;
                        manager().emit_status_changed("clawbot", false).await;
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(std::time::Duration::from_secs(300));
                        continue 'outer;
                    }
                }
            }
            // 事件流正常结束（非 AuthSessionExpired）：同样退避重连
            tracing::warn!("[clawbot] 事件流结束，{:?} 后退避重连", backoff);
            manager().status.write().await.clawbot = false;
            manager().emit_status_changed("clawbot", false).await;
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(std::time::Duration::from_secs(300));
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
    /// `forward`，通道一满整个 iLink 事件流就停止消费。改为 `try_send` + 满即转
    /// `channel_input` 队列（对标 DSH host.ts 忙/闲分流），不再丢弃。
    #[tokio::test]
    async fn forward_does_not_block_when_user_input_channel_full() {
        let mgr = super::ConnectorManager::default();
        mgr.channel_input.write().await.clear();
        mgr.pending_channel
            .store(false, std::sync::atomic::Ordering::Relaxed);
        // 容量 4 的通道；不消费 receiver，制造"满"。
        let (tx, _rx) = tokio::sync::mpsc::channel::<String>(4);
        mgr.set_user_input_tx(Some(tx)).await;
        for i in 0..4 {
            mgr.forward(&format!("msg-{i}"), "test").await;
        }
        // 第 5 条命中 Full → 转入 channel_input 队列，必须在有限时间内返回（不挂起）。
        let overflow = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            mgr.forward("msg-overflow", "test"),
        )
        .await;
        assert!(
            overflow.is_ok(),
            "通道满时 forward 阻塞了调用任务（ClawBot 事件循环会被卡死）"
        );
        // 验证消息确实进了队列（不丢弃语义）。
        // 直接读 channel_input，确认 forward 确实把消息排进了空闲队列。
        let queued = mgr.channel_input.read().await.clone();
        assert!(
            queued.iter().any(|(t, _, _)| t == "msg-overflow"),
            "满队列的消息未进 channel_input 队列（回归：消息丢失）"
        );
        mgr.set_user_input_tx(None).await;
    }

    /// 回归：agent 不在等待态（`user_input_tx` 为 None）时，渠道消息进
    /// `channel_input` 队列而不是被丢弃（对标 DSH host.ts idle 分流）。
    #[tokio::test]
    async fn forward_when_no_active_agent_queues_into_channel_input() {
        let mgr = super::ConnectorManager::default();
        mgr.set_user_input_tx(None).await;
        mgr.channel_input.write().await.clear();
        mgr.pending_channel
            .store(false, std::sync::atomic::Ordering::Relaxed);
        mgr.forward("hello", "clawbot").await;
        // 直接读 channel_input 校验入队。
        let queued = mgr.channel_input.read().await.clone();
        assert!(
            queued.iter().any(|(t, _, _)| t == "hello"),
            "无活动 agent 时消息未进 channel_input 队列（回归：消息丢失）"
        );
        assert!(mgr.has_channel_input().await);
        // 生产入口先以 has_channel_input() 判定再取队列；pending 标志由 forward
        // 置位，不能让第一次消费自锁。这里直接复现真实时序。
        let taken = mgr.pop_channel_input().await;
        assert!(
            taken.is_some_and(|(text, _, _)| text == "hello"),
            "消费入口清 pending 后应能取到队列消息"
        );
        assert!(!mgr.has_channel_input().await);
    }

    /// 回归：渠道队列必须 FIFO —— 单条弹出期间新入队的消息不得插到旧消息前面。
    ///
    /// 旧实现「take-all 再 `extend` 放回其余」在取与放之间若有新消息入队，
    /// `extend` 会把新消息排在旧消息前，导致 A/B 顺序倒置。
    #[tokio::test]
    async fn pop_channel_input_is_fifo_and_leaves_others_in_place() {
        let mgr = super::ConnectorManager::default();
        {
            let mut queue = mgr.channel_input.write().await;
            queue.clear();
            queue.push((
                "first".to_string(),
                std::time::SystemTime::now(),
                "test".to_string(),
            ));
            queue.push((
                "second".to_string(),
                std::time::SystemTime::now(),
                "test".to_string(),
            ));
        }
        let first = mgr.pop_channel_input().await.expect("应取到队首");
        assert_eq!(first.0, "first");
        // 取走一条后新消息入队，必须排在旧消息之后。
        mgr.channel_input.write().await.push((
            "third".to_string(),
            std::time::SystemTime::now(),
            "test".to_string(),
        ));
        let second = mgr.pop_channel_input().await.expect("应取到第二条");
        assert_eq!(second.0, "second", "新入队消息不得插到旧消息前面");
        let third = mgr.pop_channel_input().await.expect("应取到第三条");
        assert_eq!(third.0, "third");
        assert!(mgr.pop_channel_input().await.is_none());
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

    /// 回归：channel_session_id 的读写语义（渠道会话复用判定基础）。
    /// 默认 None；设置后能读回；可重置为 None（用户明确"新建会话"时）。
    #[tokio::test]
    async fn channel_session_id_get_set_reset() {
        let mgr = super::ConnectorManager::default();
        assert!(mgr.channel_session_id().await.is_none(), "初始应为 None");
        mgr.set_channel_session_id(Some("sess-1".to_string())).await;
        assert_eq!(mgr.channel_session_id().await.as_deref(), Some("sess-1"));
        mgr.set_channel_session_id(None).await;
        assert!(mgr.channel_session_id().await.is_none(), "重置后应为 None");
    }

    /// 回归：channel_processing 锁能串行化并发消费（同一时刻只有一个持有者）。
    /// 持锁期间第二个获取者必须等待（用 timeout 证明它阻塞而非立即成功）。
    #[tokio::test]
    async fn channel_processing_lock_serializes_concurrent_consumers() {
        let mgr = super::ConnectorManager::default();
        let m1 = std::sync::Arc::new(mgr);
        let m2 = m1.clone();
        let lock1 = m1.channel_processing_lock();
        let _g1 = lock1.lock().await;
        // 持锁期间，第二个获取者必须等待：用 timeout 包装，证明它阻塞而非立即成功。
        let m2b = m2.clone();
        let blocked = tokio::time::timeout(std::time::Duration::from_millis(50), async move {
            let _g = m2b.channel_processing_lock().lock().await;
        })
        .await;
        assert!(
            blocked.is_err(),
            "第二个消费者应被阻塞（锁被持有），而非立即成功"
        );
        drop(_g1);
        // 释放后立即可获取。
        let g2 = m2.channel_processing_lock().lock().await;
        drop(g2);
    }

    /// 回归（2026-12-13 审计）：单渠道断开不得触碰其它渠道。
    ///
    /// 旧实现：渠道详情面板的「断开连接」调用无参 `message_channel_disconnect`
    /// → `disconnect_all()`，在钉钉面板点一下会把企微/ClawBot 一起 abort。
    #[tokio::test]
    async fn disconnect_channel_only_touches_target() {
        let mgr = super::ConnectorManager::default();
        assert!(
            mgr.disconnect_channel("unknown").await.is_err(),
            "未知渠道必须返回错误，不能静默断开全部"
        );
        {
            let status = mgr.status.read().await;
            assert!(!status.dingtalk && !status.wecom && !status.clawbot);
        }
        assert!(mgr.disconnect_channel("dingtalk").await.is_ok());
        assert!(!mgr.status.read().await.dingtalk);
    }
}
