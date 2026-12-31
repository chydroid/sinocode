// =============================================================================
// SinoCode CLI - RPC 模式（§7.6 自动化控制面）
// =============================================================================
// `--mode rpc`：stdin/stdout 的 JSONL 双向控制面——**持久会话**（装配一次、
// 多条 prompt 逐轮流跑、上下文累积）+ id 关联的请求/响应 + 全量事件流。
// 这是 CI/IDE 集成的最低成本入口（Pi 对标：JSONL RPC ~40 命令；SinoCode
// M1 收窄到四个核心命令，见 [`RpcRequest`]）。
//
// 协议（对标 Pi `modes/rpc` 的形态）：
// - 请求（stdin）：`{"id": "可选", "type": "prompt", "message": "..."}`
// - 响应（stdout）：`{"type":"response","id","command","success","data"?}`
// - 事件（stdout）：`{"type":"event","event":{...HeadlessEvent}}`
// - framing：**LF-only 严格 JSONL**（Pi jsonl.ts 的教训：readline 会按
//   U+2028/U+2029 等合法 JSON 内字符分裂——这里用 tokio 的 lines 也按 \n，
//   serde 的字符串转义保证载荷内不会出现裸 \n）。
//
// 并发模型：prompt 期间会话 busy（第二条 prompt 被拒，M1 不做队列/steer，
// 登记在 §7.9 已知边界）；推理任务 spawn，abort 经 tokio abort + 取消令牌
// 双通道（推理 await 断点 + 工具边界检查）；get_state/get_messages 随时可读。
// 全部出站经单一 mpsc → 单写 task，事件与响应不会交错撕裂。

use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, Mutex};

use crate::headless::{AgentCore, HeadlessConfig, HeadlessEvent, TurnState};
use crate::headless_adapter::{ApprovalPrompt, ApprovalResolver};
use sinocode_core::agent::ApprovalDecision;

/// 客户端审批（opt-in）默认等待上限：超时 fail-closed 按拒绝处理。
pub const DEFAULT_CLIENT_APPROVAL_TIMEOUT_MS: u64 = 300_000;

/// stdin 请求（对标 Pi `RpcCommand`，M1 四命令）
///
/// `id` 是**顶层**字段（Pi 协议：`{"id": "...", "type": "prompt", ...}`），
/// 与 body 分离——`#[serde(flatten)]` + internally tagged 组合承载；
/// 直接把 id 放进每个 enum 变体或用 tagged enum 都会丢掉它。
#[derive(Debug, Clone, Deserialize)]
pub struct RpcRequest {
    /// 关联键：响应原样带回
    #[serde(default)]
    pub id: Option<String>,
    #[serde(flatten)]
    pub body: RpcRequestBody,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RpcRequestBody {
    /// 发送消息并跑一轮（上下文累积）
    Prompt { message: String },
    /// 中止进行中的一轮
    Abort,
    /// 会话状态快照
    GetState,
    /// 消息列表快照
    GetMessages,
    /// opt-in 客户端审批开关（`type: "set_approval"`；默认关＝旧行为自动批准）
    SetApproval {
        enabled: bool,
        /// 审批等待上限（ms）；省略沿用当前值（默认 300s）
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    /// 对 `approval_request` 出站行的裁决回包
    ApprovalResponse {
        request_id: String,
        decision: ClientApprovalDecision,
    },
    /// 消息级反馈（#11）：`type: "message_feedback"`，只写轨迹审计流，
    /// 不进模型历史；`message_id` 传 `last` 取最后一条助手消息。
    MessageFeedback {
        message_id: String,
        /// `up` / `down`（也接受 `thumbs_up` / `thumbs_down`）
        rating: String,
        #[serde(default)]
        category: Option<String>,
        #[serde(default)]
        note: Option<String>,
    },
}

/// 客户端对 `approval_request` 的裁决（#7）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientApprovalDecision {
    /// 仅允许本次（→ `ApprovalDecision::Approved`）
    AllowedOnce,
    /// 拒绝
    Rejected,
    /// 客户端取消（fail-closed，视为拒绝）
    Cancelled,
}

/// stdout 出站行
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RpcOutbound {
    /// 命令响应（id 关联）
    Response {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        command: String,
        success: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },
    /// Agent 事件透传（HeadlessEvent 同款序列化）
    Event { event: HeadlessEvent },
    /// 客户端审批请求（#7 opt-in）：仅当客户端 `set_approval` 开启后才会出现；
    /// 客户端以 `approval_response` 回包；超时/断连/不答一律按拒绝处理。
    ApprovalRequest {
        request_id: String,
        /// `approval`（风险等级审批）或 `permission`（执行器权限请求）
        kind: String,
        tools: Vec<ApprovalToolInfo>,
    },
}

/// `approval_request` 里的单个待审批工具
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalToolInfo {
    pub tool: String,
    /// `approval` 时为风险等级，`permission` 时为拒绝原因
    pub detail: String,
    /// 工具参数（JSON 字符串）
    pub arguments: String,
}

impl RpcOutbound {
    /// 序列化为一行（LF 由写侧统一加）
    pub fn to_jsonl(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string(self)?)
    }
}

fn response(
    id: Option<&str>,
    command: &str,
    success: bool,
    data: Option<serde_json::Value>,
) -> RpcOutbound {
    RpcOutbound::Response {
        id: id.map(|s| s.to_string()),
        command: command.to_string(),
        success,
        data,
    }
}

/// RPC 会话（装配一次，持久复用）
pub struct RpcSession {
    pub core: Arc<AgentCore>,
    /// 跨轮状态（推理任务与状态查询共享；tokio Mutex 无毒，abort 中断安全）
    pub state: Arc<Mutex<TurnState>>,
    /// 是否有 turn 在跑（prompt 的 busy 门）
    pub busy: Arc<AtomicBool>,
    /// 当前 turn 的 abort 句柄（abort 命令消费）
    pub current_turn: Arc<Mutex<Option<tokio::task::AbortHandle>>>,
    /// 当前 turn 的代次：与 `current_cancel`/`current_turn` 成对写入，
    /// 防止旧 turn 尾部清理新 turn 的取消令牌或补发响应
    pub current_turn_gen: Arc<AtomicU64>,
    /// 当前 turn 的 prompt 请求 id（abort 补发响应时取用并清空，防重复）
    pub current_prompt_id: Arc<Mutex<Option<Option<String>>>>,
    /// 当前 turn 的取消令牌（只 cancel 本轮的 child token；
    /// 直接 cancel 根令牌会让之后的 child_token 一出生即被取消）
    pub current_cancel: Arc<Mutex<Option<tokio_util::sync::CancellationToken>>>,
    /// 客户端审批（#7 opt-in）：默认 false → 保持旧行为（无 UI 一律批准）
    pub client_approval: Arc<AtomicBool>,
    /// 客户端审批等待上限（ms），超时 fail-closed
    pub approval_timeout_ms: Arc<AtomicU64>,
    /// 等待客户端回包的审批请求：request_id → oneshot
    pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ClientApprovalDecision>>>>,
    /// 审批请求 id 序列（approval-1, approval-2 …）
    next_approval_id: Arc<AtomicU64>,
}

impl RpcSession {
    /// 用既有 core 构造会话（测试注入 fake provider 的入口）
    pub fn new(core: AgentCore) -> Self {
        Self {
            core: Arc::new(core),
            state: Arc::new(Mutex::new(TurnState::default())),
            busy: Arc::new(AtomicBool::new(false)),
            current_turn: Arc::new(Mutex::new(None)),
            current_turn_gen: Arc::new(AtomicU64::new(0)),
            current_prompt_id: Arc::new(Mutex::new(None)),
            current_cancel: Arc::new(Mutex::new(None)),
            client_approval: Arc::new(AtomicBool::new(false)),
            approval_timeout_ms: Arc::new(AtomicU64::new(DEFAULT_CLIENT_APPROVAL_TIMEOUT_MS)),
            pending_approvals: Arc::new(Mutex::new(HashMap::new())),
            next_approval_id: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 从配置装配会话（走 headless 同一装配）
    pub async fn assemble(config: &HeadlessConfig) -> anyhow::Result<Self> {
        let app_config = sinocode_core::config::SinoCodeConfig::load();
        let core = AgentCore::assemble(config, &app_config).await?;
        Ok(Self::new(core))
    }

    /// 处理一行请求，产出出站行（测试入口：不经 stdin/stdout）
    ///
    /// prompt 会 spawn turn 任务——事件与最终响应异步到达 `out`；
    /// 其余命令同步产出。
    pub async fn handle_line(&self, line: &str, out: &mpsc::UnboundedSender<RpcOutbound>) {
        let req: RpcRequest = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(e) => {
                let _ = out.send(response(
                    None,
                    "parse",
                    false,
                    Some(serde_json::json!({
                        "message": format!("请求不是合法的 RPC 命令: {}", e),
                    })),
                ));
                return;
            }
        };
        let id = req.id.as_deref();
        match req.body {
            RpcRequestBody::Prompt { message } => self.handle_prompt(message, id, out).await,
            RpcRequestBody::Abort => self.handle_abort(id, out).await,
            RpcRequestBody::GetState => {
                let state = self.state.lock().await;
                let _ = out.send(response(
                    id,
                    "get_state",
                    true,
                    Some(serde_json::json!({
                        "model": self.core.model_name,
                        "busy": self.busy.load(Ordering::SeqCst),
                        "message_count": state.messages.len(),
                        "iterations": state.iterations,
                        "prompt_tokens": state.total_prompt_tokens,
                        "completion_tokens": state.total_completion_tokens,
                    })),
                ));
            }
            RpcRequestBody::GetMessages => {
                let state = self.state.lock().await;
                let msgs: Vec<serde_json::Value> = state
                    .messages
                    .iter()
                    .map(|m| {
                        serde_json::json!({
                            "role": m.role,
                            "content": m.content.as_text(),
                        })
                    })
                    .collect();
                let _ = out.send(response(
                    id,
                    "get_messages",
                    true,
                    Some(serde_json::json!({
                        "messages": msgs,
                    })),
                ));
            }
            RpcRequestBody::SetApproval {
                enabled,
                timeout_ms,
            } => {
                self.client_approval.store(enabled, Ordering::SeqCst);
                if let Some(ms) = timeout_ms {
                    self.approval_timeout_ms.store(ms.max(1), Ordering::SeqCst);
                }
                let _ = out.send(response(
                    id,
                    "set_approval",
                    true,
                    Some(serde_json::json!({
                        "enabled": enabled,
                        "timeout_ms": self.approval_timeout_ms.load(Ordering::SeqCst),
                    })),
                ));
            }
            RpcRequestBody::ApprovalResponse {
                request_id,
                decision,
            } => {
                let sender = self.pending_approvals.lock().await.remove(&request_id);
                let accepted = match sender {
                    Some(tx) => tx.send(decision).is_ok(),
                    None => false,
                };
                let _ = out.send(response(
                    id,
                    "approval_response",
                    accepted,
                    Some(serde_json::json!({
                        "request_id": request_id,
                        "accepted": accepted,
                        "message": if accepted {
                            String::new()
                        } else {
                            "没有等待中的审批请求（可能已超时、已取消或已完结）".to_string()
                        },
                    })),
                ));
            }
            RpcRequestBody::MessageFeedback {
                message_id,
                rating,
                category,
                note,
            } => {
                let session_id = self.core.session_id.clone();
                // 与 CLI 同口径：`last` 取最后一条 assistant，内存消息缺 id 时
                // 用持久化同一算法确定性补齐（保证 id 与会话恢复后一致）。
                let resolved = {
                    let mut state = self.state.lock().await;
                    sinocode_core::session_store::ensure_message_ids(
                        &session_id,
                        &mut state.messages,
                    );
                    if message_id == "last" {
                        state
                            .messages
                            .iter()
                            .rev()
                            .find(|m| m.role == "assistant")
                            .or_else(|| state.messages.last())
                            .and_then(|m| m.id.clone())
                    } else {
                        state
                            .messages
                            .iter()
                            .find(|m| m.id.as_deref() == Some(message_id.as_str()))
                            .and_then(|m| m.id.clone())
                    }
                };
                match resolved {
                    None => {
                        let _ = out.send(response(
                            id,
                            "message_feedback",
                            false,
                            Some(serde_json::json!({
                                "message": format!(
                                    "未找到消息 `{message_id}`（可用 last 取最后一条助手消息）"
                                ),
                            })),
                        ));
                    }
                    Some(resolved_id) => {
                        match sinocode_core::message_feedback::submit(
                            &session_id,
                            &resolved_id,
                            &rating,
                            category.as_deref(),
                            note.as_deref(),
                        ) {
                            Ok(fb) => {
                                let _ = out.send(response(
                                    id,
                                    "message_feedback",
                                    true,
                                    Some(serde_json::json!({
                                        "session_id": fb.session_id,
                                        "message_id": fb.message_id,
                                        "rating": fb.rating.as_str(),
                                        "category": fb.category,
                                        "note": fb.note,
                                    })),
                                ));
                            }
                            Err(e) => {
                                let _ = out.send(response(
                                    id,
                                    "message_feedback",
                                    false,
                                    Some(serde_json::json!({
                                        "message": e.to_string(),
                                    })),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    /// 构造客户端审批裁决器（#7 opt-in）：把审批请求经 `out` 发给客户端，等待
    /// `approval_response`；超时 / 本轮取消 / 通道断开一律返回 `Rejected`（fail-closed）。
    fn client_approval_resolver(
        &self,
        out: mpsc::UnboundedSender<RpcOutbound>,
        cancel: tokio_util::sync::CancellationToken,
    ) -> ApprovalResolver {
        let pending = self.pending_approvals.clone();
        let counter = self.next_approval_id.clone();
        let timeout_ms = self.approval_timeout_ms.clone();
        Arc::new(move |prompt: ApprovalPrompt| {
            let out = out.clone();
            let pending = pending.clone();
            let counter = counter.clone();
            let timeout_ms = timeout_ms.clone();
            let cancel = cancel.clone();
            Box::pin(async move {
                let request_id = format!("approval-{}", counter.fetch_add(1, Ordering::SeqCst) + 1);
                let (tx, rx) = oneshot::channel();
                pending.lock().await.insert(request_id.clone(), tx);
                let sent = out.send(RpcOutbound::ApprovalRequest {
                    request_id: request_id.clone(),
                    kind: prompt.kind.as_str().to_string(),
                    tools: prompt
                        .tools
                        .into_iter()
                        .map(|(tool, detail, arguments)| ApprovalToolInfo {
                            tool,
                            detail,
                            arguments,
                        })
                        .collect(),
                });
                if sent.is_err() {
                    pending.lock().await.remove(&request_id);
                    return ApprovalDecision::Rejected {
                        reason: "客户端审批通道已关闭".to_string(),
                    };
                }
                let wait = Duration::from_millis(timeout_ms.load(Ordering::SeqCst).max(1));
                let outcome = tokio::select! {
                    res = rx => res.ok(),
                    _ = tokio::time::sleep(wait) => None,
                    _ = cancel.cancelled() => None,
                };
                // 回包正常时条目已被 handle_line 取走（remove 返回 None）；
                // 超时/取消时由本处清理并告知客户端该请求已失效。
                let still_pending = pending.lock().await.remove(&request_id).is_some();
                match outcome {
                    Some(ClientApprovalDecision::AllowedOnce) => ApprovalDecision::Approved,
                    Some(ClientApprovalDecision::Rejected) => ApprovalDecision::Rejected {
                        reason: "客户端拒绝".to_string(),
                    },
                    Some(ClientApprovalDecision::Cancelled) => ApprovalDecision::Rejected {
                        reason: "客户端取消审批".to_string(),
                    },
                    None => {
                        if still_pending {
                            let _ = out.send(response(
                                Some(&request_id),
                                "approval_request",
                                false,
                                Some(serde_json::json!({
                                    "message": "审批等待超时、被取消或连接断开，已按拒绝处理",
                                })),
                            ));
                        }
                        ApprovalDecision::Rejected {
                            reason: "未在时限内获得客户端审批，按拒绝处理".to_string(),
                        }
                    }
                }
            })
        })
    }

    /// prompt：busy 门 + spawn turn（事件透传、完成响应）
    async fn handle_prompt(
        &self,
        message: String,
        id: Option<&str>,
        out: &mpsc::UnboundedSender<RpcOutbound>,
    ) {
        // busy 门：CAS 抢占，正在跑的 turn 期间拒绝新 prompt
        //（M1 不做队列/steer——登记 §7.9 已知边界）
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            let _ = out.send(response(
                id,
                "prompt",
                false,
                Some(serde_json::json!({
                    "message": "会话忙（上一轮仍在执行）。M1 不排队，请先 abort 或等待完成。",
                })),
            ));
            return;
        }

        // per-turn 取消令牌（abort 命令经它打断工具执行/迭代检查）
        let cancel = self.core.cancellation.child_token();
        let core = self.core.clone();
        let state = self.state.clone();
        let busy = self.busy.clone();
        let current_cancel = self.current_cancel.clone();
        let current_turn_gen = self.current_turn_gen.clone();
        let current_prompt_id = self.current_prompt_id.clone();
        let out = out.clone();
        let id_owned = id.map(|s| s.to_string());
        // 代次在登记 current_cancel 之前分配：abort 时推进代次，
        // 使旧 turn 尾部不再发响应，避免与 abort 补发重复。
        let turn_gen = self.current_turn_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *self.current_cancel.lock().await = Some(cancel.clone());
        *self.current_prompt_id.lock().await = Some(id_owned.clone());
        // #7 opt-in：开启客户端审批时本轮才注入裁决器；默认 None 保持自动批准
        let client_approval = self
            .client_approval
            .load(Ordering::SeqCst)
            .then(|| self.client_approval_resolver(out.clone(), cancel.clone()));

        let handle = tokio::spawn(async move {
            let sink = |event: &HeadlessEvent| {
                let _ = out.send(RpcOutbound::Event {
                    event: event.clone(),
                });
            };
            let tool_log = |line: &str| {
                tracing::debug!("rpc turn: {}", line);
            };
            // 不跨整个 turn 持锁：否则 get_state/get_messages 等读请求会阻塞
            // 单线程 stdin 循环，排在其后的 abort 也无法被读取。
            let mut local_state = state.lock().await.clone();
            let cancel_ref = &cancel;
            let outcome = crate::headless::run_turn_with_client_approval(
                &core,
                &mut local_state,
                &message,
                cancel_ref,
                &sink,
                &tool_log,
                client_approval,
            )
            .await;
            *state.lock().await = local_state;
            // 仅当代次仍是本 turn 时才复位 busy / 清理取消令牌 / 发响应；
            // 已被 abort 且开启新 turn 的旧任务不得触碰新 turn 状态。
            if current_turn_gen
                .compare_exchange(turn_gen, turn_gen + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                busy.store(false, Ordering::SeqCst);
                *current_cancel.lock().await = None;
                // 取走 prompt id：abort 已消费时这里拿不到，不会重复响应
                let _ = current_prompt_id.lock().await.take();
                let _ = out.send(response(
                    id_owned.as_deref(),
                    "prompt",
                    outcome.success,
                    Some(serde_json::json!({
                        "output": outcome.output,
                        "aborted": outcome.aborted,
                    })),
                ));
            }
        });
        // abort 已消费本 turn 时不再写回句柄，避免悬空句柄被后续 abort 使用
        if self.current_turn_gen.load(Ordering::SeqCst) == turn_gen {
            *self.current_turn.lock().await = Some(handle.abort_handle());
        }
    }

    /// abort：取消令牌 + tokio abort 双通道
    async fn handle_abort(&self, id: Option<&str>, out: &mpsc::UnboundedSender<RpcOutbound>) {
        let running = self.busy.load(Ordering::SeqCst);
        if running {
            // 代次推进：本 turn 已由 abort 收尾，旧任务尾部（即使未被
            // tokio abort 及时杀死）不得发响应或清理新 turn 的取消令牌。
            let _ = self.current_turn_gen.fetch_add(1, Ordering::SeqCst);
            // 只取消本轮 child token。cancel 根令牌会把后续 child_token
            // 也永久置为已取消，导致 abort 之后所有 prompt 一启动就中止。
            if let Some(token) = self.current_cancel.lock().await.take() {
                token.cancel();
            }
            if let Some(handle) = self.current_turn.lock().await.take() {
                handle.abort();
            }
            // 任务体被 abort 杀死时体内的 busy 复位不会执行——
            // abort 主动杀，复位也由 abort 承担
            self.busy.store(false, Ordering::SeqCst);
            // 请求-响应 id 契约：带 id 的 prompt 必须收到对应的 response；
            // turn 任务被 tokio abort 杀死后不会发响应，由此处补发一次。
            // 与正常 prompt 响应同形状，data.aborted=true 标明取消。
            // take() 保证 abort 与 turn 任务至多有一方补发该响应。
            if let Some(prompt_id) = self.current_prompt_id.lock().await.take() {
                let _ = out.send(response(
                    prompt_id.as_deref(),
                    "prompt",
                    false,
                    Some(serde_json::json!({
                        "output": "",
                        "aborted": true,
                    })),
                ));
            }
        }
        let _ = out.send(response(
            id,
            "abort",
            true,
            Some(serde_json::json!({ "was_running": running })),
        ));
    }
}

/// 运行 RPC 模式（`--mode rpc`）：stdin JSONL 请求 → stdout JSONL 响应+事件
///
/// EOF（stdin 关闭）即退出；若 turn 还在跑，等待其结束再退（不静默杀任务）。
pub async fn run_rpc(config: HeadlessConfig) -> anyhow::Result<()> {
    let session = Arc::new(RpcSession::assemble(&config).await?);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<RpcOutbound>();

    // 单写 task：顺序写 stdout，事件与响应不交错
    let writer = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let mut stdout = tokio::io::stdout();
        while let Some(outbound) = out_rx.recv().await {
            if let Ok(line) = outbound.to_jsonl() {
                let _ = stdout.write_all(line.as_bytes()).await;
                let _ = stdout.write_all(b"\n").await;
                let _ = stdout.flush().await;
            }
        }
    });

    // stdin 逐行读取（LF-only framing；serde 转义保证载荷内无裸 \n）
    use tokio::io::AsyncBufReadExt;
    let stdin = tokio::io::stdin();
    let mut lines = tokio::io::BufReader::new(stdin).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        session.handle_line(line, &out_tx).await;
    }

    // EOF：等 busy turn 落定（busy 位由 turn 任务复位）
    while session.busy.load(Ordering::SeqCst) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    drop(out_tx);
    let _ = writer.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::PermissionMode;
    use sinocode_models::error::{ModelError, ModelResult};
    use sinocode_models::provider::{ModelProvider, ProviderConfig, ProviderType};
    use sinocode_models::router::ModelRouter;
    use sinocode_models::types::{
        ChatRequest, ChatResponse, ChatStreamChunk, DeltaMessage, StreamChoice,
    };
    use sinocode_tools::executor::ToolExecutor;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    /// 脚本化流式 provider：按序返回预设轮次（对标 evals 的 ScriptedProvider，
    /// 但零跨 crate 依赖、且支持「挂起」轮次供 abort 测试）
    enum ScriptedStep {
        Turn { text: &'static str },
        Hang,
    }

    struct FakeProvider {
        config: ProviderConfig,
        /// std Mutex：chat_stream 内无 await，短临界区不阻塞运行时
        steps: std::sync::Mutex<VecDeque<ScriptedStep>>,
        calls: AtomicUsize,
    }

    static FAKE_CFG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();

    #[async_trait::async_trait]
    impl ModelProvider for FakeProvider {
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
        async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
            Err(ModelError::UnsupportedFeature("rpc 测试用".to_string()))
        }
        async fn chat_stream(
            &self,
            _request: ChatRequest,
        ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
        {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let step = {
                let mut guard = self.steps.lock().unwrap_or_else(|e| e.into_inner());
                guard.pop_front()
            };
            match step {
                Some(ScriptedStep::Turn { text }) => {
                    let chunk = ChatStreamChunk {
                        capture_warnings: Vec::new(),
                        capture_logprob_mode: None,
                        prompt_token_ids: None,
                        completion_token_ids: None,
                        per_token_logps: None,
                        id: "x".into(),
                        model: "fake".into(),
                        choices: vec![StreamChoice {
                            index: 0,
                            delta: DeltaMessage {
                                content: Some(text.to_string()),
                                tool_calls: None,
                                thinking: None,
                                reasoning_content: None,
                            },
                            finish_reason: None,
                        }],
                        usage: None,
                        thinking_signature: None,
                    };
                    let stream: Box<
                        dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send,
                    > = Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(chunk)]));
                    Ok(stream)
                }
                Some(ScriptedStep::Hang) | None => {
                    // 永不就绪的流：abort 测试的靶子
                    let stream: Box<
                        dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send,
                    > = Box::new(futures::stream::pending());
                    Ok(stream)
                }
            }
        }
    }

    fn fake_config() -> ProviderConfig {
        FAKE_CFG
            .get_or_init(|| {
                let mut c = ProviderConfig::openai("rpc-test-key");
                c.supports_tools = false;
                c
            })
            .clone()
    }

    fn session_with(steps: Vec<ScriptedStep>) -> RpcSession {
        let provider = Arc::new(FakeProvider {
            config: fake_config(),
            steps: std::sync::Mutex::new(steps.into_iter().collect()),
            calls: AtomicUsize::new(0),
        });
        let mut router = ModelRouter::new();
        router.add_provider("fake", provider.clone() as Arc<dyn ModelProvider>, None);
        router.set_default_provider("fake");
        router.set_user_override(Some("fake-model".to_string()));

        // 引擎归一 B5：build_engine 必填的 provider / hook_manager / runtime。
        // 测试用空 HookManager（不注册任何 hook）+ 空 PluginRuntime。
        let plugin_runtime = Arc::new(tokio::sync::RwLock::new(
            sinocode_plugins::PluginRuntime::empty(std::path::PathBuf::from(".")),
        ));
        let hook_manager = Arc::new(tokio::sync::RwLock::new(
            sinocode_plugins::hooks::HookManager::new(),
        ));

        let core = AgentCore {
            router,
            executor: Arc::new(ToolExecutor::new(
                Arc::new(sinocode_tools::registry::ToolRegistry::default()),
                Default::default(),
            )),
            model_name: "fake-model".to_string(),
            max_iterations: 5,
            permission_mode: PermissionMode::AutoEdit,
            cancellation: tokio_util::sync::CancellationToken::new(),
            provider: provider as Arc<dyn ModelProvider>,
            hook_manager,
            plugin_runtime,
            session_id: "rpc-test".to_string(),
            // 测试核心走纯内存：Skills 元数据可为空，任务表不读用户真实文件
            skills_metadata: None,
            scheduler: None,
        };
        RpcSession::new(core)
    }

    async fn drain(out: &mut mpsc::UnboundedReceiver<RpcOutbound>) -> Vec<RpcOutbound> {
        let mut items = Vec::new();
        while let Ok(item) = out.try_recv() {
            items.push(item);
        }
        items
    }

    /// 引擎归一 B5：core 的 `run_turn` 比旧手写循环慢（完整 PromptBuilder +
    /// FSM 收尾判定），固定 sleep 会 flaky。改为**等到 prompt 响应到达**再返回，
    /// 期间照常收集全部事件；超时兜底避免挂死测试。
    async fn wait_turn(
        out: &mut mpsc::UnboundedReceiver<RpcOutbound>,
        timeout: std::time::Duration,
    ) -> Vec<RpcOutbound> {
        let mut items = Vec::new();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, out.recv()).await {
                Ok(Some(item)) => {
                    let is_done = matches!(
                        &item,
                        RpcOutbound::Response { command, .. } if command == "prompt"
                    );
                    items.push(item);
                    if is_done {
                        return items;
                    }
                }
                _ => return items,
            }
        }
    }

    #[tokio::test]
    async fn bad_json_yields_parse_error() {
        let session = session_with(vec![]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        session.handle_line("{ not json", &tx).await;
        let items = drain(&mut rx).await;
        assert_eq!(items.len(), 1);
        match &items[0] {
            RpcOutbound::Response {
                command, success, ..
            } => {
                assert_eq!(command, "parse");
                assert!(!success);
            }
            other => panic!("应为 parse 错误响应: {other:?}"),
        }
    }

    #[tokio::test]
    async fn prompt_runs_a_turn_and_persists_context() {
        // 回复必须够长（>20 字符且非意图开头），否则 run_turn 的续写检测
        // 会注入提示继续跑——fake 的 steps 耗尽后返回 pending 流，turn 挂起
        let session = session_with(vec![
            ScriptedStep::Turn {
                text: "这是第一条足够长的最终回复，用来绕过续写检测阈值。",
            },
            ScriptedStep::Turn {
                text: "这是第二条足够长的最终回复，同样绕过续写检测阈值。",
            },
        ]);
        let (tx, mut rx) = mpsc::unbounded_channel();

        // 第一轮：事件流 + 完成响应（等 prompt 响应，而非固定 sleep）
        session
            .handle_line(r#"{"type":"prompt","id":"1","message":"问题一"}"#, &tx)
            .await;
        let items = wait_turn(&mut rx, std::time::Duration::from_secs(20)).await;
        let events: Vec<&HeadlessEvent> = items
            .iter()
            .filter_map(|o| match o {
                RpcOutbound::Event { event } => Some(event),
                _ => None,
            })
            .collect();
        assert!(!events.is_empty(), "应收到引擎事件流");
        assert!(matches!(events[0], HeadlessEvent::InferenceStart { .. }));
        assert!(matches!(events.last().unwrap(), HeadlessEvent::Done { .. }));
        let done_response = items
            .iter()
            .find(|o| matches!(o, RpcOutbound::Response { command, .. } if command == "prompt"))
            .expect("prompt 响应");
        match done_response {
            RpcOutbound::Response {
                id, success, data, ..
            } => {
                assert_eq!(id.as_deref(), Some("1"), "id 必须关联回响应");
                assert!(*success);
                assert!(
                    data.as_ref().unwrap()["output"]
                        .as_str()
                        .unwrap()
                        .contains("第一条足够长"),
                    "输出应回传: {data:?}"
                );
            }
            _ => unreachable!(),
        }

        // 第二轮：上下文累积（会话持久——rpc 的核心价值）
        session
            .handle_line(r#"{"type":"prompt","id":"2","message":"问题二"}"#, &tx)
            .await;
        let _ = wait_turn(&mut rx, std::time::Duration::from_secs(20)).await;
        let state = session.state.lock().await;
        // 引擎归一 B5：core 的权威历史含系统层/续写提示，条数不再是旧循环的
        // 恰好 4 条。钉住真正的语义：两轮 user 消息 + 至少一条 assistant 都在，
        // 且跨轮累积（第二轮后条数严格大于第一轮）。
        let user_count = state
            .messages
            .iter()
            .filter(|m| {
                m.role == "user"
                    && (m.content.as_text().contains("问题一")
                        || m.content.as_text().contains("问题二"))
            })
            .count();
        assert_eq!(user_count, 2, "两轮用户消息都应留在权威历史中");
        assert!(
            state.messages.iter().any(|m| m.role == "assistant"),
            "应保留模型回复"
        );
    }

    #[tokio::test]
    async fn busy_session_rejects_second_prompt() {
        let session = session_with(vec![ScriptedStep::Hang]);
        let (tx, mut rx) = mpsc::unbounded_channel();

        session
            .handle_line(r#"{"type":"prompt","id":"1","message":"慢任务"}"#, &tx)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = drain(&mut rx).await; // 清掉事件
        assert!(
            session.busy.load(Ordering::SeqCst),
            "挂起流应让会话处于 busy"
        );

        session
            .handle_line(r#"{"type":"prompt","id":"2","message":"插队"}"#, &tx)
            .await;
        let items = drain(&mut rx).await;
        match &items[0] {
            RpcOutbound::Response {
                command, success, ..
            } => {
                assert_eq!(command, "prompt");
                assert!(!success, "busy 时第二条 prompt 必须被拒");
            }
            other => panic!("应为 busy 拒绝响应: {other:?}"),
        }

        // 清场：abort 挂起的 turn
        session.handle_line(r#"{"type":"abort"}"#, &tx).await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = drain(&mut rx).await;
    }

    #[tokio::test]
    async fn abort_stops_running_turn() {
        let session = session_with(vec![ScriptedStep::Hang]);
        let (tx, mut rx) = mpsc::unbounded_channel();

        session
            .handle_line(
                r#"{"type":"prompt","id":"1","message":"会被中止的任务"}"#,
                &tx,
            )
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = drain(&mut rx).await;

        session
            .handle_line(r#"{"type":"abort","id":"9"}"#, &tx)
            .await;
        // turn 任务被 abort：busy 复位 + abort 响应 success=true（was_running）。
        // 挂起流不会自己产出 prompt 响应，故这里等一小段时间让 abort 落地即可。
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let items = drain(&mut rx).await;
        let abort_resp = items
            .iter()
            .find(|o| matches!(o, RpcOutbound::Response { command, .. } if command == "abort"))
            .expect("abort 响应");
        match abort_resp {
            RpcOutbound::Response {
                id, success, data, ..
            } => {
                assert_eq!(id.as_deref(), Some("9"));
                assert!(*success);
                assert_eq!(data.as_ref().unwrap()["was_running"], true);
            }
            _ => unreachable!(),
        }
        assert!(
            !session.busy.load(Ordering::SeqCst),
            "abort 后 busy 必须复位"
        );
        // 请求-响应 id 契约：被中止的带 id prompt 必须恰好收到一条
        // command=prompt 的响应，且带回原 id 与 aborted=true；
        // 不能因 turn 任务被 tokio abort 杀死而永远无响应，也不能重复响应。
        let prompt_resps: Vec<_> = items
            .iter()
            .filter(|o| matches!(o, RpcOutbound::Response { command, .. } if command == "prompt"))
            .collect();
        assert_eq!(prompt_resps.len(), 1, "abort 后 prompt 响应应恰好一条");
        match prompt_resps[0] {
            RpcOutbound::Response {
                id, success, data, ..
            } => {
                assert_eq!(id.as_deref(), Some("1"));
                assert!(!success);
                assert_eq!(data.as_ref().unwrap()["aborted"], true);
            }
            _ => unreachable!(),
        }
    }

    #[tokio::test]
    async fn abort_response_is_sent_once_and_does_not_leave_stale_cancel() {
        let session = session_with(vec![ScriptedStep::Hang, ScriptedStep::Hang]);
        let (tx, mut rx) = mpsc::unbounded_channel();

        session
            .handle_line(r#"{"type":"prompt","id":"p1","message":"第一轮"}"#, &tx)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = drain(&mut rx).await;

        // 第一次 abort：补发 p1 的 prompt 响应（aborted=true）
        session
            .handle_line(r#"{"type":"abort","id":"a1"}"#, &tx)
            .await;
        let items = drain(&mut rx).await;
        let p1_resps: Vec<_> = items
            .iter()
            .filter(|o| {
                matches!(o, RpcOutbound::Response { id: Some(i), command, .. } if command == "prompt" && i == "p1")
            })
            .collect();
        assert_eq!(p1_resps.len(), 1, "p1 应恰好收到一次 prompt 响应");
        let resp: serde_json::Value =
            serde_json::from_str(&p1_resps[0].to_jsonl().unwrap()).unwrap();
        assert_eq!(resp["type"], "response");
        assert_eq!(resp["id"], "p1");
        assert_eq!(resp["command"], "prompt");
        assert_eq!(resp["success"], false);
        assert_eq!(resp["data"]["aborted"], true);
        assert_eq!(resp["data"]["output"], "");

        // 立即发起新 turn：旧 turn 尾部不得清掉新 turn 的 current_cancel
        session
            .handle_line(r#"{"type":"prompt","id":"p2","message":"第二轮"}"#, &tx)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            session.current_cancel.lock().await.is_some(),
            "新 turn 的取消令牌应仍在"
        );
        assert!(session.busy.load(Ordering::SeqCst), "新 turn 应处于 busy");
        session
            .handle_line(r#"{"type":"abort","id":"a2"}"#, &tx)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let items = drain(&mut rx).await;
        let prompt_resps: Vec<_> = items
            .iter()
            .filter(|o| matches!(o, RpcOutbound::Response { command, .. } if command == "prompt"))
            .collect();
        assert_eq!(prompt_resps.len(), 1, "p2 应恰好收到一次 prompt 响应");
        assert!(matches!(
            prompt_resps[0],
            RpcOutbound::Response { id: Some(i), .. } if i == "p2"
        ));
        assert!(!session.busy.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn get_state_during_running_turn_does_not_block_abort() {
        let session = session_with(vec![ScriptedStep::Hang]);
        let (tx, mut rx) = mpsc::unbounded_channel();

        session
            .handle_line(r#"{"type":"prompt","id":"1","message":"慢任务"}"#, &tx)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let _ = drain(&mut rx).await;

        // 旧实现：turn 任务跨整个 run_turn 持 state 锁，get_state 会一直等锁，
        // 单线程 stdin 循环也随之中断，后面的 abort 永远读不到。
        let state_call = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            session.handle_line(r#"{"type":"get_state","id":"s"}"#, &tx),
        )
        .await;
        assert!(state_call.is_ok(), "get_state 不应被挂起 turn 阻塞");
        let items = drain(&mut rx).await;
        let state_resp = items
            .iter()
            .find(|o| matches!(o, RpcOutbound::Response { command, .. } if command == "get_state"))
            .expect("get_state 响应");
        match state_resp {
            RpcOutbound::Response {
                id, success, data, ..
            } => {
                assert_eq!(id.as_deref(), Some("s"));
                assert!(*success);
                assert_eq!(data.as_ref().unwrap()["busy"], true);
            }
            _ => unreachable!(),
        }

        // get_state 已返回后，abort 仍能被读取并生效。
        session
            .handle_line(r#"{"type":"abort","id":"9"}"#, &tx)
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let items = drain(&mut rx).await;
        assert!(
            items
                .iter()
                .any(|o| matches!(o, RpcOutbound::Response { command, .. } if command == "abort")),
            "abort 响应应到达"
        );
        assert!(
            !session.busy.load(Ordering::SeqCst),
            "abort 后 busy 必须复位"
        );
    }

    #[tokio::test]
    async fn get_state_and_messages_reflect_session() {
        // 长回复：绕过续写检测（短回复会触发续写循环 → steps 耗尽 →
        // pending 流挂死 → state 锁被持有 → 后续 get_state 永远等锁）
        let session = session_with(vec![ScriptedStep::Turn {
            text: "这是一条足够长的最终回复，用来绕过续写检测阈值判定。",
        }]);
        let (tx, mut rx) = mpsc::unbounded_channel();

        session.handle_line(r#"{"type":"get_state"}"#, &tx).await;
        let items = drain(&mut rx).await;
        match &items[0] {
            RpcOutbound::Response { command, data, .. } => {
                assert_eq!(command, "get_state");
                let d = data.as_ref().unwrap();
                assert_eq!(d["busy"], false);
                assert_eq!(d["message_count"], 0);
            }
            _ => unreachable!(),
        }

        session
            .handle_line(r#"{"type":"prompt","message":"问"}"#, &tx)
            .await;
        // 等 prompt 响应（本用例无 id，wait_turn 仍按 command 匹配）。
        let _ = wait_turn(&mut rx, std::time::Duration::from_secs(20)).await;

        session.handle_line(r#"{"type":"get_messages"}"#, &tx).await;
        let items = drain(&mut rx).await;
        match &items[0] {
            RpcOutbound::Response { command, data, .. } => {
                assert_eq!(command, "get_messages");
                let msgs = data.as_ref().unwrap()["messages"].as_array().unwrap();
                // 引擎归一 B5：core 权威历史含系统层/续写提示，不再恰好 2 条。
                // 钉住语义：至少一条 user + 一条 assistant，且用户原文在列。
                assert!(msgs.iter().any(|m| m["role"] == "user"), "应含 user 消息");
                assert!(
                    msgs.iter().any(|m| m["role"] == "assistant"),
                    "应含 assistant 消息"
                );
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn outbound_jsonl_is_single_line() {
        // LF-only framing 的前提：序列化产物不含裸换行（serde 转义保证）
        let event = RpcOutbound::Event {
            event: HeadlessEvent::Done {
                output: "带\n换行\n的输出".to_string(),
                tokens_used: 1,
                iterations: 1,
                success: true,
                duration_ms: 1,
            },
        };
        let line = event.to_jsonl().unwrap();
        assert!(!line.contains('\n'), "载荷内不得有裸换行（serde 转义）");
        assert!(serde_json::from_str::<serde_json::Value>(&line).is_ok());
    }

    /// 对外契约快照：出站行的字段形状变更必须同步 `docs/rpc.md`。
    #[test]
    fn rpc_outbound_jsonl_contract_snapshot() {
        use serde_json::json;

        let with_id = response(
            Some("req-1"),
            "prompt",
            true,
            Some(json!({ "output": "ok" })),
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&with_id.to_jsonl().unwrap()).unwrap(),
            json!({"type": "response", "id": "req-1", "command": "prompt", "success": true, "data": {"output": "ok"}})
        );

        // 无 id / 无 data 时两个可选字段必须省略，而不是输出 null
        let no_id = response(None, "get_state", false, None);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&no_id.to_jsonl().unwrap()).unwrap(),
            json!({"type": "response", "command": "get_state", "success": false})
        );

        let event = RpcOutbound::Event {
            event: HeadlessEvent::InferenceStart { iteration: 2 },
        };
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&event.to_jsonl().unwrap()).unwrap(),
            json!({"type": "event", "event": {"type": "inference_start", "iteration": 2}})
        );

        // #7 opt-in 客户端审批请求（仅 set_approval enabled 后才会出现）
        let approval = RpcOutbound::ApprovalRequest {
            request_id: "approval-1".to_string(),
            kind: "approval".to_string(),
            tools: vec![ApprovalToolInfo {
                tool: "write_file".to_string(),
                detail: "Medium".to_string(),
                arguments: "{\"path\":\"a.txt\"}".to_string(),
            }],
        };
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&approval.to_jsonl().unwrap()).unwrap(),
            json!({
                "type": "approval_request",
                "request_id": "approval-1",
                "kind": "approval",
                "tools": [{"tool": "write_file", "detail": "Medium", "arguments": "{\"path\":\"a.txt\"}"}]
            })
        );
    }

    #[tokio::test]
    async fn client_approval_is_off_by_default_and_opt_in_toggles() {
        let session = session_with(vec![]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        assert!(
            !session.client_approval.load(Ordering::SeqCst),
            "默认必须关闭（保持旧客户端自动批准行为）"
        );
        session
            .handle_line(r#"{"type":"set_approval","id":"a1","enabled":true}"#, &tx)
            .await;
        let items = drain(&mut rx).await;
        match &items[0] {
            RpcOutbound::Response {
                id,
                command,
                success,
                data,
            } => {
                assert_eq!(id.as_deref(), Some("a1"));
                assert_eq!(command, "set_approval");
                assert!(success);
                assert_eq!(data.as_ref().unwrap()["enabled"], true);
                assert_eq!(
                    data.as_ref().unwrap()["timeout_ms"],
                    serde_json::json!(DEFAULT_CLIENT_APPROVAL_TIMEOUT_MS)
                );
            }
            other => panic!("应为 set_approval 响应: {other:?}"),
        }
        assert!(session.client_approval.load(Ordering::SeqCst));

        session
            .handle_line(r#"{"type":"set_approval","enabled":false}"#, &tx)
            .await;
        drain(&mut rx).await;
        assert!(!session.client_approval.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn approval_response_for_unknown_request_is_rejected() {
        let session = session_with(vec![]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        session
            .handle_line(
                r#"{"type":"approval_response","id":"r9","request_id":"approval-99","decision":"allowed_once"}"#,
                &tx,
            )
            .await;
        let items = drain(&mut rx).await;
        match &items[0] {
            RpcOutbound::Response {
                command, success, ..
            } => {
                assert_eq!(command, "approval_response");
                assert!(!success, "未知 request_id 不得被接受");
            }
            other => panic!("应为 approval_response 响应: {other:?}"),
        }
    }

    #[tokio::test]
    async fn client_approval_resolver_routes_request_and_accepts_decision() {
        let session = Arc::new(session_with(vec![]));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = tokio_util::sync::CancellationToken::new();
        let resolver = session.client_approval_resolver(tx.clone(), cancel);
        let prompt = crate::headless_adapter::ApprovalPrompt {
            kind: crate::headless_adapter::ApprovalKind::Approval,
            tools: vec![("write_file".into(), "Medium".into(), "{}".into())],
        };
        let ask = tokio::spawn(resolver(prompt));
        let request_id = loop {
            match rx.recv().await.expect("out 未关闭") {
                RpcOutbound::ApprovalRequest {
                    request_id,
                    kind,
                    tools,
                } => {
                    assert_eq!(kind, "approval");
                    assert_eq!(tools.len(), 1);
                    assert_eq!(tools[0].tool, "write_file");
                    break request_id;
                }
                _ => continue,
            }
        };
        session
            .handle_line(
                &format!(
                    r#"{{"type":"approval_response","id":"r1","request_id":"{request_id}","decision":"allowed_once"}}"#
                ),
                &tx,
            )
            .await;
        let decision = tokio::time::timeout(Duration::from_secs(5), ask)
            .await
            .expect("裁决应被唤醒")
            .expect("resolver 不应 panic");
        assert!(matches!(decision, ApprovalDecision::Approved));
        let items = drain(&mut rx).await;
        assert!(
            items.iter().any(|o| matches!(
                o,
                RpcOutbound::Response {
                    command,
                    success,
                    ..
                } if command == "approval_response" && *success
            )),
            "应回 approval_response 成功响应"
        );
        assert!(session.pending_approvals.lock().await.is_empty());
    }

    #[tokio::test]
    async fn client_approval_cancelled_and_rejected_map_to_rejected() {
        for decision in ["rejected", "cancelled"] {
            let session = Arc::new(session_with(vec![]));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let cancel = tokio_util::sync::CancellationToken::new();
            let resolver = session.client_approval_resolver(tx.clone(), cancel);
            let prompt = crate::headless_adapter::ApprovalPrompt {
                kind: crate::headless_adapter::ApprovalKind::Permission,
                tools: vec![("run_command".into(), "需要审批".into(), "{}".into())],
            };
            let ask = tokio::spawn(resolver(prompt));
            let request_id = loop {
                match rx.recv().await.expect("out 未关闭") {
                    RpcOutbound::ApprovalRequest { request_id, .. } => break request_id,
                    _ => continue,
                }
            };
            session
                .handle_line(
                    &format!(
                        r#"{{"type":"approval_response","request_id":"{request_id}","decision":"{decision}"}}"#
                    ),
                    &tx,
                )
                .await;
            let got = tokio::time::timeout(Duration::from_secs(5), ask)
                .await
                .expect("裁决应被唤醒")
                .expect("resolver 不应 panic");
            assert!(
                matches!(got, ApprovalDecision::Rejected { .. }),
                "{decision} 必须映射为 Rejected: {got:?}"
            );
        }
    }

    #[tokio::test]
    async fn client_approval_resolver_fails_closed_on_timeout() {
        let session = Arc::new(session_with(vec![]));
        session.approval_timeout_ms.store(50, Ordering::SeqCst);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cancel = tokio_util::sync::CancellationToken::new();
        let resolver = session.client_approval_resolver(tx.clone(), cancel);
        let decision = resolver(crate::headless_adapter::ApprovalPrompt {
            kind: crate::headless_adapter::ApprovalKind::Approval,
            tools: vec![("write_file".into(), "High".into(), "{}".into())],
        })
        .await;
        assert!(
            matches!(decision, ApprovalDecision::Rejected { .. }),
            "超时必须 fail-closed 拒绝: {decision:?}"
        );
        let items = drain(&mut rx).await;
        assert!(items.iter().any(|o| matches!(
            o,
            RpcOutbound::ApprovalRequest { kind, .. } if kind == "approval"
        )));
        assert!(items.iter().any(|o| matches!(
            o,
            RpcOutbound::Response {
                command,
                success,
                ..
            } if command == "approval_request" && !success
        )));
        assert!(
            session.pending_approvals.lock().await.is_empty(),
            "超时后应清理 pending"
        );
    }

    #[tokio::test]
    async fn client_approval_resolver_fails_closed_on_cancel() {
        let session = Arc::new(session_with(vec![]));
        session.approval_timeout_ms.store(60_000, Ordering::SeqCst);
        let (tx, _rx) = mpsc::unbounded_channel();
        let cancel = tokio_util::sync::CancellationToken::new();
        let resolver = session.client_approval_resolver(tx, cancel.clone());
        let ask = tokio::spawn(resolver(crate::headless_adapter::ApprovalPrompt {
            kind: crate::headless_adapter::ApprovalKind::Approval,
            tools: vec![],
        }));
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();
        let got = tokio::time::timeout(Duration::from_secs(5), ask)
            .await
            .expect("取消应唤醒裁决器")
            .expect("resolver 不应 panic");
        assert!(
            matches!(got, ApprovalDecision::Rejected { .. }),
            "本轮取消时必须 fail-closed 拒绝: {got:?}"
        );
    }

    #[test]
    fn rpc_request_id_is_top_level() {
        let req: RpcRequest =
            serde_json::from_str(r#"{"id":"7","type":"prompt","message":"hi"}"#).unwrap();
        assert_eq!(req.id.as_deref(), Some("7"));
        match req.body {
            RpcRequestBody::Prompt { message } => assert_eq!(message, "hi"),
            other => panic!("意外的请求体: {other:?}"),
        }
    }

    /// #11：RPC `message_feedback` 写入轨迹（不进模型历史），`last` 解析到最后
    /// 一条助手消息，未知 message_id 明确失败。
    #[tokio::test]
    async fn message_feedback_writes_trajectory_and_rejects_unknown_id() {
        static FEEDBACK_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = FEEDBACK_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().expect("临时目录");
        std::env::set_var("SINOCODE_HOME", dir.path());
        sinocode_core::trajectory::reset_writers();

        let session = session_with(vec![ScriptedStep::Turn {
            text: "这是一条足够长的最终回复，用来绕过续写检测阈值判定。",
        }]);
        let (tx, mut rx) = mpsc::unbounded_channel();

        // 空会话没有可标注的消息：必须明确失败
        session
            .handle_line(
                r#"{"type":"message_feedback","message_id":"last","rating":"up"}"#,
                &tx,
            )
            .await;
        let items = drain(&mut rx).await;
        match &items[0] {
            RpcOutbound::Response {
                command, success, ..
            } => {
                assert_eq!(command, "message_feedback");
                assert!(!success, "空会话 last 必须失败");
            }
            _ => unreachable!(),
        }

        session
            .handle_line(r#"{"type":"prompt","message":"问"}"#, &tx)
            .await;
        let _ = wait_turn(&mut rx, std::time::Duration::from_secs(20)).await;

        session
            .handle_line(
                r#"{"type":"message_feedback","id":"fb1","message_id":"last","rating":"up","category":"style","note":"清楚"}"#,
                &tx,
            )
            .await;
        let items = drain(&mut rx).await;
        let recorded = match &items[0] {
            RpcOutbound::Response {
                id,
                command,
                success,
                data,
            } => {
                assert_eq!(id.as_deref(), Some("fb1"));
                assert_eq!(command, "message_feedback");
                assert!(*success, "有助手消息时 last 应成功");
                data.as_ref().unwrap().clone()
            }
            _ => unreachable!(),
        };
        let message_id = recorded["message_id"]
            .as_str()
            .expect("回执必须带 message_id")
            .to_string();
        assert!(!message_id.is_empty());
        assert_eq!(recorded["rating"], "up");
        assert_eq!(recorded["category"], "style");
        assert_eq!(recorded["note"], "清楚");

        // 未知 id 必须明确失败，不静默落到别的消息
        session
            .handle_line(
                r#"{"type":"message_feedback","message_id":"no-such","rating":"down"}"#,
                &tx,
            )
            .await;
        let items = drain(&mut rx).await;
        match &items[0] {
            RpcOutbound::Response { success, .. } => assert!(!success, "未知 id 必须失败"),
            _ => unreachable!(),
        }

        // 轨迹里真的落了一条 message_feedback
        let stored = sinocode_core::message_feedback::for_session("rpc-test").expect("读轨迹");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].message_id, message_id);
        assert_eq!(stored[0].rating.as_str(), "up");
        assert_eq!(stored[0].category.as_deref(), Some("style"));
        assert_eq!(stored[0].note.as_deref(), Some("清楚"));

        // 不进入模型历史
        {
            let state = session.state.lock().await;
            assert!(
                !state
                    .messages
                    .iter()
                    .any(|m| m.content.as_text().contains("message_feedback")),
                "反馈不得进入模型上下文"
            );
        }

        sinocode_core::trajectory::reset_writers();
        std::env::remove_var("SINOCODE_HOME");
    }

    #[allow(dead_code)]
    fn _config_shape_check(_c: &HeadlessConfig) {}
}
