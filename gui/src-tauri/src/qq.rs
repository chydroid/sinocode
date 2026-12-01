// =============================================================================
// SinoCode QQ 官方机器人双向通知桥
// =============================================================================
//
// 功能（对照 DSH vendor/im/adapter-qq 实现）：
//   1. Agent 完成任务 → QQ 被动回复通知（复用最近一次入站消息的被动窗口）
//   2. 用户在 QQ（群聊 @机器人 / 单聊）发消息 → 注入 user_input_tx → Agent 恢复
//
// 技术栈：QQ 官方机器人 REST（api.sgroup.qq.com）+ WebSocket 网关
//   （tokio-tungstenite 直连，协议细节照抄 DSH adapter-qq/src/ws.ts）
//
// 协议要点（与飞书桥不同，QQ 是「被动回复」模型）：
//   - access_token：POST https://bots.qq.com/app/getAppAccessToken
//       body { appId, clientSecret } → { access_token, expires_in }
//       缓存并在过期前 60 秒刷新（DSH token.ts:78-85）
//   - 网关发现：GET /gateway → { url }，再连 wss
//   - WS op 码：HELLO=10（下发 heartbeat_interval）、IDENTIFY=2、
//     RESUME=6、HEARTBEAT=1 {d: seq|null}、HEARTBEAT_ACK=11、
//     DISPATCH=0 {t, d, s}、INVALID_SESSION=9（会话失效→重新 identify）
//   - Authorization 头：`QQBot <token>`
//   - intents：USER_MESSAGE(1<<25) | INTERACTIONS(1<<26) = 100663296
//   - 入站事件：GROUP_AT_MESSAGE_CREATE（群，author.member_openid）、
//     C2C_MESSAGE_CREATE（单聊，author.openid），内容在 d.content
//   - 出站被动回复：POST /v2/groups/{group_openid}/messages 或
//     /v2/users/{user_openid}/messages，body { msg_type: 0 文本,
//     msg_id（入站事件 id）, msg_seq（每事件窗口内递增，起点 2）}
//     平台按 (msg_id, msg_seq) 去重（DEDUPE_CODE=40054005）
// =============================================================================

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_tungstenite::tungstenite::Message;
use tracing::{error, info, warn};

// -----------------------------------------------------------------------------
// 配置
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct QQConfig {
    pub enabled: bool,
    pub app_id: String,
    pub app_secret: String,
    /// ask_user 超时分钟数（默认 30）
    pub timeout_minutes: u64,
}

impl Default for QQConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            app_id: String::new(),
            app_secret: String::new(),
            timeout_minutes: 30,
        }
    }
}

// -----------------------------------------------------------------------------
// 连接层纯逻辑（从 DSH vendor/im/adapter-qq 逐行移植，独立成函数以便单测）

/// 网关重连退避：翻倍，封顶 60s（DSH core/ws.ts:52-65）。
fn next_gateway_backoff(current: Duration) -> Duration {
    (current * 2).min(Duration::from_secs(60))
}

/// 重连抖动：[0, 500)ms，防多实例同步重连风暴（DSH core/ws.ts:52-65）。
fn reconnect_jitter(epoch_ms: u128) -> Duration {
    Duration::from_millis((epoch_ms % 500) as u64)
}

/// 心跳 miss 判定：上一拍心跳未收到 ACK 即连接假死（DSH ws.ts:222-238）。
fn heartbeat_missed(acked: &AtomicBool) -> bool {
    !acked.load(Ordering::SeqCst)
}

// -----------------------------------------------------------------------------
// 非阻塞注入 Agent 用户输入通道
// -----------------------------------------------------------------------------
// 【必须非阻塞】与飞书桥同源约束：user_input_tx 容量 4，接收端只在 ask_user
// 等待时 recv。WS 事件循环里直接处理消息，通道满必须丢弃并告警，
// 绝不能 await send 把整个长连接卡死。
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
// 被动回复上下文
// -----------------------------------------------------------------------------
// QQ 出站只能「被动回复」：必须引用一条入站消息的 msg_id，且 msg_seq 在该
// 消息的被动窗口内递增（群 5 分钟/5 次、单聊 60 分钟/4 次，DSH passive.ts）。
// 机器人没有入站消息就没有可用的被动窗口，因此 Agent 完成通知也走这条路。
struct PassiveCtx {
    /// 入站平台消息 id（"ROBOT1.0_..."），被动回复的 msg_id
    msg_id: String,
    /// 群 group_openid 或单聊 user_openid
    target: String,
    is_group: bool,
    /// 下一个 msg_seq（起点 2，DSH send.ts:52-54）
    seq: AtomicU64,
}

// -----------------------------------------------------------------------------
// access_token 缓存
// -----------------------------------------------------------------------------

struct TokenState {
    token: Option<String>,
    /// 过期时刻（提前 60 秒视为不可用，DSH token.ts:78-85）
    expiry: Option<Instant>,
}

impl TokenState {
    fn valid(&self) -> bool {
        match (self.token.as_ref(), self.expiry) {
            (Some(t), Some(exp)) if !t.is_empty() => Instant::now() < exp - TOKEN_REFRESH_MARGIN,
            _ => false,
        }
    }
}

const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(60);
const TOKEN_URL: &str = "https://bots.qq.com/app/getAppAccessToken";
const API_BASE: &str = "https://api.sgroup.qq.com/";
/// USER_MESSAGE(1<<25) | INTERACTIONS(1<<26)（DSH config.ts:15-23）
const DEFAULT_INTENTS: u64 = (1 << 25) | (1 << 26);
/// HELLO 未下发 heartbeat_interval 时的回退值（DSH ws.ts:68）
const DEFAULT_HEARTBEAT_INTERVAL: u64 = 45_000;

// -----------------------------------------------------------------------------
// QQBridge
// -----------------------------------------------------------------------------

pub struct QQBridge {
    pub config: RwLock<QQConfig>,
    /// REST 客户端（reqwest::Client 内部 Arc，clone 廉价）
    client: reqwest::Client,
    /// access_token 缓存（单飞刷新：Mutex 内串行化，并发调用共享一次请求）
    token: Mutex<TokenState>,
    /// WS 网关任务句柄
    ws_handle: RwLock<Option<tokio::task::JoinHandle<()>>>,
    /// QQ 回复回写：收到用户在 QQ 的回复 → send → agent ask_user 分支 recv()
    user_input_tx: RwLock<Option<mpsc::Sender<String>>>,
    /// 最近一次收到消息的发送者 open_id（群为 member_openid，单聊为 open_id）。
    /// 设置页可用它一键回填「接收方」。
    last_sender_open_id: RwLock<Option<String>>,
    /// 最近一次入站消息的被动回复上下文（Agent 完成通知 / 测试发送用）
    last_passive: RwLock<Option<Arc<PassiveCtx>>>,
    /// Tauri AppHandle（setup 钩子注入），用于 emit 连接状态事件到前端
    app_handle: RwLock<Option<AppHandle>>,
}

impl QQBridge {
    pub fn new() -> Self {
        Self {
            config: RwLock::new(QQConfig::default()),
            client: reqwest::Client::new(),
            token: Mutex::new(TokenState {
                token: None,
                expiry: None,
            }),
            ws_handle: RwLock::new(None),
            user_input_tx: RwLock::new(None),
            last_sender_open_id: RwLock::new(None),
            last_passive: RwLock::new(None),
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

    /// emit 连接状态到前端（前端监听 "qq-conn-state" 事件）
    async fn emit_conn_state(&self, connected: bool, reason: &str) {
        let handle = self.app_handle.read().await.clone();
        if let Some(app) = handle {
            let _ = app.emit(
                "qq-conn-state",
                serde_json::json!({
                    "connected": connected,
                    "reason": reason,
                }),
            );
        }
    }

    // ── 热重载 ──

    pub async fn reload_config(self: &Arc<Self>, new_cfg: QQConfig) {
        let old = self.config.read().await.clone();
        *self.config.write().await = new_cfg.clone();

        let cred_changed = old.enabled != new_cfg.enabled
            || old.app_id != new_cfg.app_id
            || old.app_secret != new_cfg.app_secret;

        if cred_changed {
            self.stop_ws().await;
            if new_cfg.enabled && !new_cfg.app_id.is_empty() && !new_cfg.app_secret.is_empty() {
                // 凭据变更使旧 token 失效，清缓存强制重新换取
                *self.token.lock().await = TokenState {
                    token: None,
                    expiry: None,
                };
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(e) = this.run_gateway_loop().await {
                        error!("[qq] gateway loop exited: {e}");
                    }
                });
            }
        }
    }

    pub async fn set_user_input_tx(&self, tx: Option<mpsc::Sender<String>>) {
        *self.user_input_tx.write().await = tx;
    }

    pub async fn stop_ws(&self) {
        if let Some(handle) = self.ws_handle.write().await.take() {
            handle.abort();
            info!("[qq] WS handle aborted");
        }
    }

    // ── access_token ──

    /// 获取可用的 access_token：缓存有效则直接返回，否则向
    /// bots.qq.com 换取并缓存（expires_in 缺失时按 7200 秒兜底，DSH token.ts:122-134）。
    async fn get_access_token(&self) -> Result<String, String> {
        // 快路径：缓存有效
        {
            let state = self.token.lock().await;
            if state.valid() {
                return Ok(state.token.clone().unwrap_or_default());
            }
        }

        // 慢路径：持锁刷新（单飞，并发调用在此排队共享同一次请求）
        let mut state = self.token.lock().await;
        if state.valid() {
            return Ok(state.token.clone().unwrap_or_default());
        }

        let cfg = self.config.read().await.clone();
        let resp = self
            .client
            .post(TOKEN_URL)
            .json(&serde_json::json!({
                "appId": cfg.app_id,
                "clientSecret": cfg.app_secret,
            }))
            .send()
            .await
            .map_err(|e| format!("QQ access_token 请求失败：{e}"))?;

        let status = resp.status();
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("QQ access_token 响应解析失败（HTTP {status}）：{e}"))?;

        let token = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| {
                format!("QQ access_token 响应缺少 access_token 字段（HTTP {status}）")
            })?;

        // expires_in 可能是字符串（DSH token.ts:17-20），缺失/非法按 7200 秒兜底
        let expires_in_secs = body
            .get("expires_in")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .or_else(|| body.get("expires_in").and_then(|v| v.as_u64()))
            .unwrap_or(7200);

        state.token = Some(token.clone());
        state.expiry = Some(Instant::now() + Duration::from_secs(expires_in_secs));
        info!("[qq] access_token refreshed, expires_in={expires_in_secs}s");
        Ok(token)
    }

    // ── WS 网关 ──

    /// 网关循环：连接失败按退避（带抖动）重试；配置被禁用时退出。
    async fn run_gateway_loop(self: &Arc<Self>) -> Result<(), String> {
        let mut backoff = Duration::from_secs(2);
        loop {
            if !self.config.read().await.enabled {
                info!("[qq] disabled, gateway loop exits");
                self.emit_conn_state(false, "disabled").await;
                return Ok(());
            }
            info!("[qq] connecting gateway...");
            match self.run_gateway_once().await {
                Ok(()) => {
                    backoff = Duration::from_secs(2);
                    self.emit_conn_state(true, "gateway session ended").await;
                }
                Err(e) => {
                    error!("[qq] gateway session ended: {e}");
                    self.emit_conn_state(false, &format!("gateway session ended: {e}"))
                        .await;
                    // DSH core/ws.ts:52-65：退避加抖动，防多实例同步重连风暴
                    let jitter = reconnect_jitter(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0),
                    );
                    tokio::time::sleep(backoff + jitter).await;
                    backoff = next_gateway_backoff(backoff);
                }
            }
        }
    }

    /// 单次网关会话：发现网关 → 连 WS → HELLO 后 identify/resume → 事件循环。
    async fn run_gateway_once(self: &Arc<Self>) -> Result<(), String> {
        let token = self.get_access_token().await?;
        let auth_token = format!("QQBot {token}");

        // 网关发现：GET /gateway → { url }
        let gateway_url: String = {
            let resp = self
                .client
                .get(format!("{API_BASE}gateway"))
                .send()
                .await
                .map_err(|e| format!("网关发现请求失败：{e}"))?;
            let status = resp.status();
            let body: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("网关发现响应解析失败（HTTP {status}）：{e}"))?;
            body.get("url")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .ok_or_else(|| format!("网关发现响应缺少 url 字段（HTTP {status}）"))?
        };

        let (mut ws, _) = tokio_tungstenite::connect_async(&gateway_url)
            .await
            .map_err(|e| format!("WS 连接失败：{e}"))?;
        info!("[qq] WS connected to {gateway_url}");

        // 会话状态：session_id/seq 用于 RESUME（DSH ws.ts:118-121）
        let mut session_id: Option<String> = None;
        let mut seq: Option<u64> = None;
        // DSH ws.ts:222-238：心跳 ACK 状态，用于 miss 判定
        let heartbeat_acked = AtomicBool::new(true);
        let mut heartbeat =
            tokio::time::interval(Duration::from_millis(DEFAULT_HEARTBEAT_INTERVAL));

        loop {
            tokio::select! {
                msg = ws.next() => {
                    let msg = match msg {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => return Err(format!("WS 错误：{e}")),
                        None => return Err("WS 对端关闭".to_string()),
                    };
                    match msg {
                        Message::Text(text) => {
                            let v: serde_json::Value = serde_json::from_str(&text)
                                .map_err(|e| format!("WS 帧解析失败：{e}"))?;
                            let op = v.get("op").and_then(|o| o.as_u64()).unwrap_or(u64::MAX);
                            match op {
                                // HELLO：下发 heartbeat_interval，立即 identify/resume
                                10 => {
                                    if let Some(interval) = v
                                        .get("d")
                                        .and_then(|d| d.get("heartbeat_interval"))
                                        .and_then(|i| i.as_u64())
                                    {
                                        info!("[qq] HELLO, heartbeat_interval={interval}ms");
                                        heartbeat =
                                            tokio::time::interval(Duration::from_millis(interval));
                                    }
                                    if let Some(sid) = session_id.as_ref() {
                                        let _ = self.send_frame(&mut ws, &serde_json::json!({
                                            "op": 6,
                                            "d": { "token": auth_token, "session_id": sid, "seq": seq },
                                        })).await;
                                        info!("[qq] RESUME sent (session_id={sid})");
                                    } else {
                                        let _ = self.send_frame(&mut ws, &serde_json::json!({
                                            "op": 2,
                                            "d": {
                                                "token": auth_token,
                                                "intents": DEFAULT_INTENTS,
                                                "shard": [0, 1],
                                            },
                                        })).await;
                                        info!("[qq] IDENTIFY sent");
                                    }
                                    // identify/resume 后才启动心跳节拍（DSH ws.ts:262-277）
                                    heartbeat.reset();
                                }
                                // DISPATCH：业务事件
                                0 => {
                                    let t = v.get("t").and_then(|t| t.as_str()).unwrap_or("");
                                    // seq 在事件处理完成后推进（DSH ws.ts:290）
                                    let s = v.get("s").and_then(|s| s.as_u64());
                                    // READY 回写 session_id（断线重连走 RESUME）
                                    if let Some(sid) = self.handle_dispatch(&v, t).await {
                                        session_id = Some(sid);
                                    }
                                    if let Some(s) = s {
                                        seq = Some(s);
                                    }
                                }
                                // HEARTBEAT_ACK：标记心跳已确认（DSH ws.ts:238）
                                11 => {
                                    heartbeat_acked.store(true, Ordering::SeqCst);
                                }
                                // INVALID_SESSION：会话失效，清状态后重连重新 identify
                                // （DSH ws.ts:248-253：dropSession + close，由重连循环重跑 prepare）
                                9 => {
                                    return Err("INVALID_SESSION：会话失效，重新连接后 identify".to_string());
                                }
                                // RECONNECT：服务端要求重连，保留 session 由重连循环 resume
                                7 => {
                                    return Err("RECONNECT requested".to_string());
                                }
                                _ => {}
                            }
                        }
                        Message::Binary(_) => {}
                        Message::Close(_) => return Err("WS 对端关闭连接".to_string()),
                        _ => {}
                    }
                }
                _ = heartbeat.tick() => {
                    // DSH ws.ts:222-238：上次心跳未收到 ACK 即断开重连，防半开连接假死
                    if heartbeat_missed(&heartbeat_acked) {
                        warn!("[qq] heartbeat not acknowledged, disconnecting to reconnect");
                        return Err("心跳未被确认，断开重连".to_string());
                    }
                    heartbeat_acked.store(false, Ordering::SeqCst);
                    // 心跳携带最近 seq（DSH ws.ts:219-230）
                    let _ = self
                        .send_frame(
                            &mut ws,
                            &serde_json::json!({ "op": 1, "d": seq }),
                        )
                        .await;
                }
            }
        }
    }

    async fn send_frame(
        &self,
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        frame: &serde_json::Value,
    ) -> Result<(), String> {
        ws.send(Message::Text(frame.to_string().into()))
            .await
            .map_err(|e| format!("WS 发送失败：{e}"))
    }

    /// 处理 DISPATCH 事件：READY 返回 session_id（供 RESUME）；两种消息事件
    /// 注入 user_input_tx 并记录被动回复上下文。
    async fn handle_dispatch(&self, v: &serde_json::Value, t: &str) -> Option<String> {
        let d = match v.get("d") {
            Some(d) => d,
            None => return None,
        };

        match t {
            "READY" => {
                if let Some(sid) = d.get("session_id").and_then(|s| s.as_str()) {
                    info!("[qq] READY, session_id={sid}");
                    Some(sid.to_string())
                } else {
                    None
                }
            }
            // 群聊 @机器人：author.member_openid + group_openid
            "GROUP_AT_MESSAGE_CREATE" => {
                let content = d.get("content").and_then(|c| c.as_str()).unwrap_or("");
                let group_openid = d
                    .get("group_openid")
                    .and_then(|g| g.as_str())
                    .unwrap_or("")
                    .to_string();
                let member_openid = d
                    .get("author")
                    .and_then(|a| a.get("member_openid"))
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string());
                let msg_id = d
                    .get("id")
                    .and_then(|i| i.as_str())
                    .unwrap_or("")
                    .to_string();

                if let Some(open_id) = member_openid {
                    info!("[qq] group message from member_open_id={open_id}");
                    *self.last_sender_open_id.write().await = Some(open_id);
                }
                if !content.is_empty() {
                    info!("[qq] received GROUP_AT_MESSAGE_CREATE, content={content}");
                    self.record_passive(&msg_id, &group_openid, true).await;
                    self.forward_user_input(content).await;
                }
                None
            }
            // 单聊：author.openid
            "C2C_MESSAGE_CREATE" => {
                let content = d.get("content").and_then(|c| c.as_str()).unwrap_or("");
                let user_openid = d
                    .get("author")
                    .and_then(|a| a.get("openid"))
                    .and_then(|o| o.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let msg_id = d
                    .get("id")
                    .and_then(|i| i.as_str())
                    .unwrap_or("")
                    .to_string();

                if !user_openid.is_empty() {
                    info!("[qq] c2c message from open_id={user_openid}");
                    *self.last_sender_open_id.write().await = Some(user_openid.clone());
                }
                if !content.is_empty() {
                    info!("[qq] received C2C_MESSAGE_CREATE, content={content}");
                    self.record_passive(&msg_id, &user_openid, false).await;
                    self.forward_user_input(content).await;
                }
                None
            }
            _ => None,
        }
    }

    /// 记录被动回复上下文（msg_id 为空则不记录——没有 msg_id 无法被动回复）
    async fn record_passive(&self, msg_id: &str, target: &str, is_group: bool) {
        if msg_id.is_empty() || target.is_empty() {
            return;
        }
        *self.last_passive.write().await = Some(Arc::new(PassiveCtx {
            msg_id: msg_id.to_string(),
            target: target.to_string(),
            is_group,
            seq: AtomicU64::new(2),
        }));
    }

    async fn forward_user_input(&self, text: &str) {
        if let Some(tx) = self.user_input_tx.read().await.clone() {
            try_forward(&tx, text, "qq").await;
        } else {
            info!("[qq] user_input_tx not set, message dropped (agent not waiting)");
        }
    }

    // ── 核心：REST 被动回复 ──

    /// 发送被动回复文本（引用最近一次入站消息的 msg_id + 递增 msg_seq）。
    /// 没有入站消息（被动窗口不可用）时静默跳过——与飞书 send_text 的
    /// 「未配置接收方即跳过」语义一致。
    pub async fn send_text(&self, text: &str) -> Result<(), String> {
        let ctx = self.last_passive.read().await.clone();
        let ctx = match ctx {
            Some(c) => c,
            None => {
                warn!("[qq] 无入站消息可引用，被动回复跳过（QQ 无主动消息权限）");
                return Ok(());
            }
        };
        self.send_passive(&ctx, text, 0).await
    }

    /// 被动回复发送：msg_type 0=文本、2=markdown（DSH send.ts）。
    async fn send_passive(
        &self,
        ctx: &PassiveCtx,
        content: &str,
        msg_type: u64,
    ) -> Result<(), String> {
        let token = self.get_access_token().await?;
        let seq = ctx.seq.fetch_add(1, Ordering::SeqCst);
        let path = if ctx.is_group {
            format!("{API_BASE}v2/groups/{}/messages", ctx.target)
        } else {
            format!("{API_BASE}v2/users/{}/messages", ctx.target)
        };

        let resp = self
            .client
            .post(path)
            .header("Authorization", format!("QQBot {token}"))
            .json(&serde_json::json!({
                "msg_type": msg_type,
                "msg_id": ctx.msg_id,
                "msg_seq": seq,
                "content": content,
            }))
            .send()
            .await
            .map_err(|e| format!("QQ 被动回复请求失败：{e}"))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            // DEDUPE_CODE=40054005：平台按 (msg_id, msg_seq) 去重，撞了说明
            // 上一条已送达，直接视为成功
            if body.contains("40054005") {
                info!("[qq] passive reply deduped (40054005), treated as delivered");
                return Ok(());
            }
            return Err(format!("QQ 被动回复失败（HTTP {status}）：{body}"));
        }
        info!("[qq] passive reply sent (msg_seq={seq})");
        Ok(())
    }

    // ── 测试发送探针 ──

    /// 测试发送：走被动回复路径。没有入站消息时返回明确错误——
    /// QQ 官方机器人没有主动消息权限，必须先给机器人发一条消息。
    pub async fn test_send(&self, probe_text: &str) -> Result<String, String> {
        let ctx = self.last_passive.read().await.clone().ok_or_else(|| {
            "尚未收到过 QQ 消息：QQ 官方机器人只能被动回复，请先在 QQ 里给机器人发一条消息"
                .to_string()
        })?;
        self.send_passive(&ctx, probe_text, 0).await?;
        Ok("发送成功".to_string())
    }
}

// =============================================================================
// 诊断工具
// =============================================================================

/// 测试 QQ app_id/app_secret 是否有效：向 getAppAccessToken 换取 token。
/// 与飞书 test_connection 同款思路——这是唯一能确定性判断凭证对错的探针。
pub async fn test_connection(app_id: &str, app_secret: &str) -> Result<String, String> {
    let (app_id, app_secret) = (app_id.trim(), app_secret.trim());
    if app_id.is_empty() || app_secret.is_empty() {
        return Err("App ID / App Secret 不能为空".to_string());
    }

    let resp = reqwest::Client::new()
        .post(TOKEN_URL)
        .json(&serde_json::json!({ "appId": app_id, "clientSecret": app_secret }))
        .send()
        .await
        .map_err(|e| format!("网络请求失败：{e}"))?;

    let status = resp.status();
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("响应解析失败（HTTP {status}）：{e}"))?;

    if body.get("access_token").and_then(|v| v.as_str()).is_some() {
        let expire = body
            .get("expires_in")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .or_else(|| body.get("expires_in").and_then(|v| v.as_u64()))
            .map(|s| format!("，token 有效期 {s} 秒"))
            .unwrap_or_default();
        Ok(format!(
            "QQ 凭证校验通过（App ID / App Secret 有效{expire}）"
        ))
    } else {
        let msg = body
            .get("message")
            .and_then(|m| m.as_str())
            .or_else(|| body.get("msg").and_then(|m| m.as_str()))
            .unwrap_or("未知错误");
        Err(format!(
            "QQ 凭证校验失败（HTTP {status}，{msg}）\n常见原因：App Secret 复制不全或已重置；机器人未通过审核"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：QQ 入站注入在用户输入通道**已满**时必须立即返回，绝不阻塞
    /// WS 事件循环（与飞书桥同源约束）。
    #[tokio::test]
    async fn try_forward_does_not_block_when_user_input_channel_full() {
        let (tx, _rx) = tokio::sync::mpsc::channel::<String>(4);
        for i in 0..4 {
            super::try_forward(&tx, &format!("msg-{i}"), "test").await;
        }
        let overflow = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            super::try_forward(&tx, "msg-overflow", "test"),
        )
        .await;
        assert!(
            overflow.is_ok(),
            "通道满时 try_forward 阻塞了调用任务（QQ WS 事件循环会被卡死）"
        );
    }

    /// 回归：被动回复 msg_seq 从 2 起递增（DSH send.ts:52-54）。
    #[test]
    fn passive_seq_starts_at_two() {
        let ctx = PassiveCtx {
            msg_id: "ROBOT1.0_test".to_string(),
            target: "target-1".to_string(),
            is_group: true,
            seq: AtomicU64::new(2),
        };
        assert_eq!(ctx.seq.fetch_add(1, Ordering::SeqCst), 2);
        assert_eq!(ctx.seq.fetch_add(1, Ordering::SeqCst), 3);
    }

    /// 接线回归：重连退避必须翻倍并封顶 60s（生产 run_gateway_loop 调用）。
    #[test]
    fn gateway_backoff_doubles_and_caps() {
        assert_eq!(
            next_gateway_backoff(Duration::from_secs(2)),
            Duration::from_secs(4)
        );
        assert_eq!(
            next_gateway_backoff(Duration::from_secs(30)),
            Duration::from_secs(60)
        );
        assert_eq!(
            next_gateway_backoff(Duration::from_secs(60)),
            Duration::from_secs(60)
        );
    }

    /// 接线回归：抖动限定 [0,500)ms 且由 epoch 确定性推导（生产 run_gateway_loop 调用）。
    #[test]
    fn reconnect_jitter_is_bounded() {
        assert_eq!(reconnect_jitter(0), Duration::from_millis(0));
        assert_eq!(reconnect_jitter(499), Duration::from_millis(499));
        assert_eq!(reconnect_jitter(500), Duration::from_millis(0));
        assert_eq!(reconnect_jitter(123_456), Duration::from_millis(456));
    }

    /// 接线回归：心跳 miss 仅在 ACK 未置位时为真（生产 run_gateway_once 调用）。
    #[test]
    fn heartbeat_miss_detects_only_unacked() {
        let acked = AtomicBool::new(true);
        assert!(!heartbeat_missed(&acked));
        acked.store(false, Ordering::SeqCst);
        assert!(heartbeat_missed(&acked));
        acked.store(true, Ordering::SeqCst);
        assert!(!heartbeat_missed(&acked));
    }
}
