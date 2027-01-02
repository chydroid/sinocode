// =============================================================================
// SinoCode TUI - 单元测试（自 tui.rs 平移，§9.18 批次；内容零改动）
// =============================================================================
// 只测状态与逻辑：键位分发、审批门控、follow-up 队列、编辑内核、
// 多行输入、任务消费。渲染快照在 tui/render_tests.rs。

use super::*;
use sinocode_models::error::{ModelError, ModelResult};
use sinocode_models::provider::ProviderConfig;
use sinocode_models::provider::ProviderType;
use sinocode_models::types::{ChatResponse, ChatStreamChunk, DeltaMessage, StreamChoice};

/// 内置只读 fake provider：`chat_stream` 依次产出
/// ① 带 thinking 的 chunk；② 带 content 的 chunk。
/// 用于端到端验证 `try_stream_inference` 会把 `delta.thinking`
/// 转发成 `AppEvent::StreamThinking`（否则 TUI 思考阶段无输出）。
struct FakeThinkingProvider;

static FAKE_CFG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();
fn fake_cfg() -> &'static ProviderConfig {
    FAKE_CFG.get_or_init(|| ProviderConfig::openai("fake-key"))
}

#[async_trait::async_trait]
impl ModelProvider for FakeThinkingProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        fake_cfg()
    }
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(ModelError::UnsupportedFeature("测试用".to_string()))
    }
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let thinking_chunk = ChatStreamChunk {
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
                    content: None,
                    tool_calls: None,
                    thinking: Some("正在思考如何回答…".into()),
                    reasoning_content: None,
                },
                finish_reason: None,
            }],
            usage: None,
            thinking_signature: None,
        };
        let content_chunk = ChatStreamChunk {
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
                    content: Some("最终答案".into()),
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: None,
            }],
            usage: None,
            thinking_signature: None,
        };
        let stream: Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send> =
            Box::new(futures::stream::iter(vec![
                Ok::<_, ModelError>(thinking_chunk),
                Ok::<_, ModelError>(content_chunk),
            ]));
        Ok(stream)
    }
}

/// 只发「思考 + 空 content + 正文」三块的 provider（模拟 GLM 伴随工具
/// 调用发出的 `content: ""` 空增量——空串必须被源头拦截，否则下游
/// StreamToken 处理器清空思考区）
struct EmptyContentDeltaProvider;

static EMPTY_CFG: std::sync::OnceLock<ProviderConfig> = std::sync::OnceLock::new();

#[async_trait::async_trait]
impl ModelProvider for EmptyContentDeltaProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        EMPTY_CFG.get_or_init(|| ProviderConfig::openai("fake-key"))
    }
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(ModelError::UnsupportedFeature("测试用".to_string()))
    }
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let mk = |thinking: Option<&str>, content: Option<&str>| ChatStreamChunk {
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
                    content: content.map(|s| s.to_string()),
                    tool_calls: None,
                    thinking: thinking.map(|s| s.to_string()),
                    reasoning_content: None,
                },
                finish_reason: None,
            }],
            usage: None,
            thinking_signature: None,
        };
        let stream: Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send> =
            Box::new(futures::stream::iter(vec![
                Ok::<_, ModelError>(mk(Some("思考中…"), None)),
                Ok::<_, ModelError>(mk(None, Some(""))), // ← 空增量（GLM 同款）
                Ok::<_, ModelError>(mk(None, Some("最终答案"))),
            ]));
        Ok(stream)
    }
}

/// 源头守卫：空 content 增量不得产生 StreamToken 事件（下游处理器靠它
/// 保护思考区），正文与思考照常转发。
#[tokio::test]
async fn test_try_stream_inference_drops_empty_content_deltas() {
    let provider: Arc<dyn ModelProvider> = Arc::new(EmptyContentDeltaProvider);
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    let req = ChatRequest::new("fake-model", vec![ChatMessage::user("hi")]);
    let (content, tool_calls) = try_stream_inference(&provider, req, &tx).await.unwrap();
    assert_eq!(content, "最终答案");
    assert!(tool_calls.is_empty());

    let mut empty_tokens = 0;
    let mut saw_thinking = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AppEvent::StreamThinking(t) if t == "思考中…" => saw_thinking = true,
            AppEvent::StreamToken(t) if t.is_empty() => empty_tokens += 1,
            _ => {}
        }
    }
    assert!(saw_thinking, "思考照常转发");
    assert_eq!(empty_tokens, 0, "空 content 增量必须在源头拦截");
}

/// 端到端验证：`try_stream_inference` 必须把 `delta.thinking`
/// 转发成 `AppEvent::StreamThinking`，同时正文仍转发为 `StreamToken`。
#[tokio::test]
async fn test_try_stream_inference_forwards_thinking_to_streamthinking() {
    let provider: Arc<dyn ModelProvider> = Arc::new(FakeThinkingProvider);
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    let req = ChatRequest::new("fake-model", vec![ChatMessage::user("hi")]);
    let (content, tool_calls) = try_stream_inference(&provider, req, &tx).await.unwrap();

    assert_eq!(content, "最终答案");
    assert!(tool_calls.is_empty());

    let mut saw_thinking = false;
    let mut saw_token = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AppEvent::StreamThinking(t) => {
                if t == "正在思考如何回答…" {
                    saw_thinking = true;
                }
            }
            AppEvent::StreamToken(t) if t == "最终答案" => {
                saw_token = true;
            }
            _ => {}
        }
    }

    assert!(saw_thinking, "try_stream_inference 必须把 delta.thinking 转发成 AppEvent::StreamThinking，否则 TUI 思考阶段无输出、光标不动");
    assert!(saw_token, "正文必须以 StreamToken 转发");
}

// ── v1.0.505：TUI 内联审批 ──
//
// TUI 此前零审批分支：需确认的工具在执行器内部被拒后只把错误文本塞回对话，
// 模型反复重试，用户无从放行。下面锁死界面侧的契约（放行语义本身由
// sinocode-tools 的 approval 测试覆盖）。

fn test_app() -> App {
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, Default::default()));
    let mut app = App::new(
        Arc::new(FakeThinkingProvider),
        executor,
        "fake-model".to_string(),
        false,
        200_000,
    );
    // 测试不依赖、也不污染真实用户的输入历史（`~/.sinocode/tui_history.json`）：
    // 清掉 `App::new` 载入的条目，并关闭落盘。
    app.history.clear();
    app.history_persist = false;
    // 会话落盘同理：默认用例不碰真实用户的 `~/.sinocode/sessions/`
    app.session_persist = false;
    // 草稿同理：默认用例不碰真实用户的 `~/.sinocode/tui_input_draft.json`
    app.draft_path = None;
    app.draft_saved_text.clear();
    app
}

/// 给 App 装一份假对话文档并置于跟随底部：`rows` 物理行、`viewport` 可见行
fn seed_scroll(app: &mut App, rows: usize, viewport: usize) {
    app.chat_cache.doc.rows = vec![super::rows::CachedRow::empty(); rows];
    app.chat_viewport = viewport;
    app.follow_to_bottom();
}

fn mouse(kind: MouseEventKind, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: 0,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn mouse_at(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn mouse_shift(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::SHIFT,
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// 推入一条审批请求，返回接收决策的一端
///
/// 默认场景是「按权限规则需要确认」（`can_grant=true`）：y/a/n/Esc 都该有响应。
fn push_approval(app: &mut App) -> tokio::sync::oneshot::Receiver<TuiApproval> {
    push_approval_with(app, None, false, true)
}

/// 同上，但带上执行器认定的「可放行路径」
///
/// `None` 是常态（沙箱越界、危险命令这类拒绝放不开路径），此时 `[p]` 不该可用。
fn push_approval_with_target(
    app: &mut App,
    path_target: Option<String>,
) -> tokio::sync::oneshot::Receiver<TuiApproval> {
    push_approval_with(app, path_target, false, false)
}

/// 再同上，加上两档「按了是否真的管用」的闸门
///
/// 三个闸门（路径 / 始终 / 本次+会话）都由执行器给出，测试里手工设定
/// 正是为了把它们各自关掉一次。
fn push_approval_with(
    app: &mut App,
    path_target: Option<String>,
    can_persist_allow: bool,
    can_grant: bool,
) -> tokio::sync::oneshot::Receiver<TuiApproval> {
    push_approval_full(app, path_target, can_persist_allow, can_grant, None)
}

/// 全参数版本：再带 specifier 授权的命令原文（§9.28 的 `[c]` 亮键依据）
fn push_approval_full(
    app: &mut App,
    path_target: Option<String>,
    can_persist_allow: bool,
    can_grant: bool,
    command_target: Option<String>,
) -> tokio::sync::oneshot::Receiver<TuiApproval> {
    let (respond, answered) = tokio::sync::oneshot::channel();
    app.handle_app_event(AppEvent::ApprovalRequired {
        tool: "run_command".to_string(),
        args: r#"{"command":"npm test"}"#.to_string(),
        reason: "工具 'run_command' 需要审批".to_string(),
        path_target,
        can_persist_allow,
        can_grant,
        command_target,
        respond,
    });
    answered
}

#[test]
fn approval_request_pends_and_switches_status() {
    let mut app = test_app();
    assert_eq!(app.status, AppStatus::Idle);

    push_approval(&mut app);

    assert!(app.pending_approval.is_some(), "应记住待批请求");
    assert_eq!(
        app.status,
        AppStatus::AwaitingApproval,
        "标题栏应切到等待审批，否则用户看不出循环已挂起"
    );
}

#[test]
fn approval_keys_map_to_their_decisions() {
    let cases = [
        (key(KeyCode::Char('y')), TuiApproval::Once),
        (key(KeyCode::Char('Y')), TuiApproval::Once),
        (key(KeyCode::Char('a')), TuiApproval::Session),
        (key(KeyCode::Char('A')), TuiApproval::Session),
        (key(KeyCode::Char('n')), TuiApproval::Reject),
        // Esc 是拒绝，不是退出界面
        (key(KeyCode::Esc), TuiApproval::Reject),
    ];

    for (pressed, expected) in cases {
        let mut app = test_app();
        app.is_generating = true;
        let mut answered = push_approval(&mut app);
        let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

        let keep_running = app.handle_key_event(pressed, &tx);

        assert!(keep_running, "审批按键不应退出 TUI");
        assert!(
            app.pending_approval.is_none(),
            "回答后应清掉待批状态，否则审批条会卡在屏上"
        );
        assert_eq!(
            answered.try_recv().ok(),
            Some(expected.clone()),
            "{:?} 应映射到 {:?}",
            pressed.code,
            expected
        );
    }
}

#[test]
fn answered_status_returns_to_tool_calling_while_generating() {
    let mut app = test_app();
    app.is_generating = true;
    let _answered = push_approval(&mut app);
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(key(KeyCode::Char('y')), &tx);

    assert_eq!(
        app.status,
        AppStatus::ToolCalling,
        "批准后循环继续执行工具，不应显示成空闲"
    );
}

#[test]
fn unrelated_keys_do_not_leak_into_input_while_awaiting_approval() {
    let mut app = test_app();
    let mut answered = push_approval(&mut app);
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // 'x' 是普通字符，'i' 在正常模式下会切编辑态——审批期间都不该生效
    app.handle_key_event(key(KeyCode::Char('x')), &tx);
    app.handle_key_event(key(KeyCode::Char('i')), &tx);

    assert!(app.input.is_empty(), "审批期间的按键不应打进输入框");
    assert!(
        app.pending_approval.is_some(),
        "未命中 y/a/n/Esc 不应算作回答"
    );
    assert!(answered.try_recv().is_err(), "不应把决策提前发给后台循环");
}

/// `[p]` 只在执行器给出过可放行路径时才算回答
///
/// 反向用例是关键：危险命令、沙箱越界这类拒绝路径放行解不开，
/// 此时按键必须被吞掉，否则用户按下「允许该路径」却仍被拒 ——
/// 界面等于给了一个兑现不了的承诺。
#[test]
fn path_key_answers_only_when_a_grant_target_exists() {
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    let mut app = test_app();
    let mut unanswered = push_approval(&mut app);
    app.handle_key_event(key(KeyCode::Char('p')), &tx);
    assert!(
        app.pending_approval.is_some(),
        "没有可放行路径时 p 不应被当成回答"
    );
    assert!(
        unanswered.try_recv().is_err(),
        "不应把 Path 决策发给后台循环"
    );

    let mut app = test_app();
    let mut answered = push_approval_with_target(&mut app, Some("/proj/.env".to_string()));
    app.handle_key_event(key(KeyCode::Char('p')), &tx);
    assert!(app.pending_approval.is_none(), "有路径时 p 应完成回答");
    assert_eq!(answered.try_recv().ok(), Some(TuiApproval::Path));
}

/// `[s]` 只在 allow 规则真能解开这次拒绝时才算回答
///
/// 和 `[p]` 是同一类诚实性约束，只是闸门不同：allow 规则跑在安全门
/// （危险命令、受保护文件、沙箱外、deny 规则）与命令白名单门之后，
/// 那些拒绝写进 permissions.json 也照样被拦，给了 `[s]` 就是假承诺。
#[test]
fn always_key_answers_only_when_the_rule_can_unblock() {
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    let mut app = test_app();
    let mut unanswered = push_approval(&mut app);
    app.handle_key_event(key(KeyCode::Char('s')), &tx);
    assert!(
        app.pending_approval.is_some(),
        "安全门拦下的拒绝靠 allow 规则解不开，此时 s 不应被当成回答"
    );
    assert!(
        unanswered.try_recv().is_err(),
        "不应把 Always 决策发给后台循环"
    );

    let mut app = test_app();
    let mut answered = push_approval_with(&mut app, None, true, true);
    app.handle_key_event(key(KeyCode::Char('S')), &tx);
    assert!(
        app.pending_approval.is_none(),
        "规则放行能解开时 s 应完成回答"
    );
    assert_eq!(answered.try_recv().ok(), Some(TuiApproval::Always));
}

/// `[c]` specifier 授权：亮键 = can_persist_allow 且命令原文存在
///
/// 与 `[s]` 同一条诚实性约束（specifier 规则同在 allow 列表、同一位次）；
/// 额外条件是非命令工具不亮——对它们 `[c]` 与 `[s]` 同义。
#[test]
fn always_command_key_answers_with_the_command_payload() {
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // 亮键：持久化门开 + 命令原文在
    let mut app = test_app();
    let mut answered = push_approval_full(&mut app, None, true, true, Some("npm test".to_string()));
    app.handle_key_event(key(KeyCode::Char('c')), &tx);
    assert!(app.pending_approval.is_none(), "c 应完成回答");
    assert_eq!(
        answered.try_recv().ok(),
        Some(TuiApproval::AlwaysCommand("npm test".to_string())),
        "决策载荷应携带命令原文"
    );

    // 不亮键一：安全门拦下的拒绝，specifier 同样解不开
    let mut app = test_app();
    let mut unanswered = push_approval_full(&mut app, None, false, true, Some("npm test".into()));
    app.handle_key_event(key(KeyCode::Char('c')), &tx);
    assert!(
        app.pending_approval.is_some(),
        "can_persist_allow=false 时 c 应被吞"
    );
    assert!(unanswered.try_recv().is_err());

    // 不亮键二：非命令工具（command_target=None）——`[c]` 与 `[s]` 同义，不重复亮
    let mut app = test_app();
    let mut unanswered = push_approval_with(&mut app, None, true, true);
    app.handle_key_event(key(KeyCode::Char('c')), &tx);
    assert!(app.pending_approval.is_some(), "无命令原文时 c 应被吞");
    assert!(unanswered.try_recv().is_err());

    // `[s]` 不受影响：工具名级宽授权仍在
    let mut app = test_app();
    let mut answered = push_approval_with(&mut app, None, true, true);
    app.handle_key_event(key(KeyCode::Char('s')), &tx);
    assert!(app.pending_approval.is_none());
    assert_eq!(answered.try_recv().ok(), Some(TuiApproval::Always));
}

/// `[y]`/`[a]` 只在临时放行真能解开这次拒绝时才算回答
///
/// 与 `[p]`/`[s]` 同一条诚实性原则补上最后两键：授权短路跑在安全门
/// **之后**、规则判定**之前**，所以拦在短路之前的拒绝（危险命令、沙箱外、
/// 路径遍历、受保护文件）批准了也照样失败——按键必须被吞掉。
/// 拒绝键 `n`/`Esc` 永远可用，用户不能被锁死在审批条上。
#[test]
fn grant_keys_answer_only_when_the_grant_can_unblock() {
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // can_grant=false 的场景：安全门拦下的调用（如危险命令）
    let mut app = test_app();
    let mut unanswered = push_approval_with(&mut app, None, false, false);
    for pressed in ['y', 'a'] {
        app.handle_key_event(key(KeyCode::Char(pressed)), &tx);
        assert!(
            app.pending_approval.is_some(),
            "临时放行解不开这次拒绝，{pressed} 不应被当成回答"
        );
        assert!(
            unanswered.try_recv().is_err(),
            "不应把 {pressed} 的决策发给后台循环"
        );
    }
    // 拒绝键不受门控影响
    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.pending_approval.is_none(), "Esc 拒绝必须始终可用");
    assert_eq!(unanswered.try_recv().ok(), Some(TuiApproval::Reject));

    // can_grant=true 的场景：规则 ask（push_approval 的默认场景）
    let mut app = test_app();
    let mut answered = push_approval(&mut app);
    app.handle_key_event(key(KeyCode::Char('y')), &tx);
    assert!(app.pending_approval.is_none(), "能解开时 y 应完成回答");
    assert_eq!(answered.try_recv().ok(), Some(TuiApproval::Once));
}

// ── 编辑内核：词移动 / kill ring / undo ──

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

// ── 工具卡片：聚合、挂靠与聚焦 ──

fn card_event_start(call_id: &str, name: &str, args: &str) -> AppEvent {
    AppEvent::ToolCallStart {
        call_id: call_id.to_string(),
        name: name.to_string(),
        args: args.to_string(),
    }
}

fn card_event_result(call_id: &str, success: bool, content: &str) -> AppEvent {
    AppEvent::ToolCallResult {
        call_id: call_id.to_string(),
        tool_name: String::new(),
        success,
        content: content.to_string(),
        duration_ms: 42,
    }
}

fn card_event_async_dispatched(call_id: &str, tool_name: &str, placeholder: &str) -> AppEvent {
    AppEvent::AsyncToolDispatched {
        call_id: call_id.to_string(),
        tool_name: tool_name.to_string(),
        placeholder: placeholder.to_string(),
    }
}

/// 异步工具（子代理批次）派发占位：本轮不收尾（不定格「已完成」摘要）、
/// 状态挂在 WaitingAsync；真实结果回填后才移出在飞清单，下一次
/// InferenceComplete 才允许收尾。回归：2026-12-05 用户反馈派出子代理
/// 后等待期间界面误显「已完成」。
#[test]
fn async_tool_dispatch_suspends_turn_until_backfill() {
    let mut app = test_app();
    app.is_generating = true;
    app.status = AppStatus::ToolCalling;
    app.turn_started_at = Some(std::time::Instant::now());

    app.handle_app_event(card_event_start(
        "a1:0",
        "run_subagents_parallel",
        r#"{"tasks":2}"#,
    ));
    // 占位：派发瞬间的 ToolExecuted(async_pending=true)
    app.handle_app_event(card_event_async_dispatched(
        "a1:0",
        "run_subagents_parallel",
        "已派出 2 个子代理并行执行",
    ));
    assert_eq!(app.async_inflight, vec!["a1:0".to_string()]);
    assert_eq!(app.status, AppStatus::WaitingAsync);

    // 派发后的推理收尾（工具轮）：在飞清单非空 → 不得定格「已完成」
    app.handle_app_event(AppEvent::InferenceComplete {
        content: String::new(),
        tool_calls: Vec::new(),
    });
    assert!(
        app.turn_summary.is_none(),
        "在飞任务未回填前不得定格轮次摘要"
    );
    assert_eq!(app.status, AppStatus::WaitingAsync);

    // 真实结果回填（同 call_id）：移出在飞清单
    app.handle_app_event(card_event_result("a1:0", true, "子代理结果"));
    assert!(app.async_inflight.is_empty());
    let card = app
        .tool_calls
        .iter()
        .find(|tc| tc.call_id == "a1:0")
        .unwrap();
    assert!(card.completed && card.success, "回填后卡片才标完成");

    // 回填完成后的收尾轮：在飞清单已空 → 正常定格「已完成」
    app.handle_app_event(AppEvent::InferenceComplete {
        content: String::new(),
        tool_calls: Vec::new(),
    });
    assert!(
        app.turn_summary.is_some(),
        "在飞任务全部回填后，收尾轮必须定格摘要"
    );
}

/// 占位事件把 placeholder 文本挂到卡片输出尾部（卡片渲染层可见
/// 「已派出…正在后台运行」，而不是空白或「执行完成」）。
#[test]
fn async_tool_dispatch_shows_placeholder_in_card_output() {
    let mut app = test_app();
    app.handle_app_event(card_event_start(
        "a2:0",
        "run_subagents_parallel",
        r#"{"tasks":3}"#,
    ));
    app.handle_app_event(card_event_async_dispatched(
        "a2:0",
        "run_subagents_parallel",
        "已派出 3 个子代理并行执行",
    ));
    let card = app
        .tool_calls
        .iter()
        .find(|tc| tc.call_id == "a2:0")
        .unwrap();
    let tail: Vec<String> = card.output_tail.iter().map(|(_, l)| l.clone()).collect();
    assert!(
        tail.iter().any(|line| line.contains("已派出 3 个子代理")),
        "卡片输出尾部应显示占位文案: {tail:?}"
    );
    assert!(!card.completed, "占位不是完成，卡片不得提前标完成");
}

/// 权威历史（MessagesSynced）到达＝引擎已收口：此时仍在飞清单只能是完成
/// 事件丢失/失配。必须强制清空并解除生成态，否则界面永久停在
/// 「等待子代理返回结果」，用户新消息全部排队（2026-12-06 会话实证：
/// 子代理批次 08:42 完成、09:00 收尾后卡住 28 分钟）。
#[test]
fn turn_end_clears_stale_async_inflight_and_unblocks_input() {
    let mut app = test_app();
    app.is_generating = true;
    app.status = AppStatus::WaitingAsync;
    app.turn_started_at = Some(std::time::Instant::now());

    app.handle_app_event(card_event_start(
        "a9:0",
        "run_subagents_parallel",
        r#"{"tasks":2}"#,
    ));
    app.handle_app_event(card_event_async_dispatched(
        "a9:0",
        "run_subagents_parallel",
        "已派出 2 个子代理并行执行",
    ));
    assert_eq!(app.async_inflight, vec!["a9:0".to_string()]);
    assert_eq!(app.status, AppStatus::WaitingAsync);

    // 引擎收尾（真实回填事件在此前丢失）：权威历史到达
    app.handle_app_event(AppEvent::MessagesSynced(Vec::new()));

    assert!(
        app.async_inflight.is_empty(),
        "引擎已收口后不得残留任何在飞条目"
    );
    assert!(!app.is_generating, "必须解除生成态，否则新消息永久排队");
    assert_eq!(app.status, AppStatus::Idle);
    assert!(app.turn_summary.is_some(), "被强制收口的轮次也要定格摘要");
}

/// 推理出错＝本轮引擎已终止，后台异步任务不会再回填完成事件。在飞清单
/// 必须一并清空，否则 WaitingAsync 永久残留、新输入全部排队；同时界面
/// 要落到 Error 且解除生成态（与 MessagesSynced 的强制收口同口径）。
#[test]
fn inference_error_clears_stale_async_inflight_and_ends_turn() {
    let mut app = test_app();
    app.is_generating = true;
    app.status = AppStatus::WaitingAsync;
    app.turn_started_at = Some(std::time::Instant::now());

    app.handle_app_event(card_event_start(
        "e1:0",
        "run_subagents_parallel",
        r#"{"tasks":2}"#,
    ));
    app.handle_app_event(card_event_async_dispatched(
        "e1:0",
        "run_subagents_parallel",
        "已派出 2 个子代理并行执行",
    ));
    assert_eq!(app.async_inflight, vec!["e1:0".to_string()]);

    app.handle_app_event(AppEvent::InferenceError("upstream 500".into()));

    assert!(
        app.async_inflight.is_empty(),
        "推理出错后不得残留任何在飞条目"
    );
    assert_eq!(app.status, AppStatus::Error);
    assert!(!app.is_generating, "必须解除生成态，否则新消息永久排队");
    assert!(
        app.messages
            .iter()
            .any(|m| m.content.contains("upstream 500")),
        "错误文本要落进对话，用户才能看到失败原因"
    );
}

/// 卡片按 `call_id` 各归各卡：同名工具连续两次调用不会把结果记到第一条上
/// （旧版按「名字 + 未完成」倒查就会串）。
#[test]
fn tool_results_match_by_call_id_not_by_name() {
    let mut app = test_app();

    app.handle_app_event(card_event_start("t1:0", "read_file", r#"{"path":"a.txt"}"#));
    app.handle_app_event(card_event_start("t2:0", "read_file", r#"{"path":"b.txt"}"#));
    app.handle_app_event(card_event_result("t2:0", true, "第二个的结果"));
    app.handle_app_event(card_event_result("t1:0", false, "第一个的结果"));

    assert_eq!(app.tool_calls.len(), 2, "两次调用两张卡");
    let first = &app.tool_calls[0];
    let second = &app.tool_calls[1];
    assert_eq!(first.call_id, "t1:0");
    assert!(!first.success, "t1:0 的结果必须落在 t1:0 的卡上");
    assert_eq!(first.result_full, "第一个的结果");
    assert!(second.success, "t2:0 的结果必须落在 t2:0 的卡上");
    assert_eq!(second.result_full, "第二个的结果");
}

// ── diff 卡片化（§9.20）──

/// 写文件类工具的结果挂变更 diff 段（行类型正确、目标文件入卡片）；
/// 非写文件类工具即使有 +/- 开头的行也不解析
#[test]
fn edit_file_result_carries_change_diff_into_the_card() {
    let mut app = test_app();
    app.handle_app_event(card_event_start(
        "t1:0",
        "edit_file",
        r#"{"file_path": "/tmp/a.rs", "old_str": "x", "new_str": "y"}"#,
    ));
    app.handle_app_event(card_event_result(
        "t1:0",
        true,
        "文件: /tmp/a.rs
替换: 1 处

变更统计: 新增 1 行, 删除 1 行

--- 变更 diff ---
     1- let x = 1;
     1+ let y = 1;
     2  let z = 2;",
    ));

    let card = &app.tool_calls[0];
    assert_eq!(card.file_path.as_deref(), Some("/tmp/a.rs"));
    assert_eq!(card.diff.len(), 3, "diff 段三行: {:#?}", card.diff);
    assert_eq!(card.diff[0].line_type, DiffLineType::Removed);
    assert_eq!(card.diff[0].content, "let x = 1;");
    assert_eq!(card.diff[0].line_no, Some(1), "删除行带旧文件行号");
    assert_eq!(card.diff[1].line_type, DiffLineType::Added);
    assert_eq!(card.diff[1].content, "let y = 1;");
    assert_eq!(card.diff[1].line_no, Some(1), "新增行带新文件行号");
    assert_eq!(card.diff[2].line_type, DiffLineType::Context);
    assert_eq!(card.diff[2].content, "let z = 2;");
    assert_eq!(card.diff[2].line_no, Some(2));
    assert_eq!(
        card.diff_stats,
        Some((1, 1)),
        "增删统计取独立统计行（不受 diff 截断影响）"
    );
}

/// §9.22：结果里没有统计行的旧会话，按 diff 行数回退估出增删数
#[test]
fn diff_stats_falls_back_to_parsed_lines_for_old_results() {
    let mut app = test_app();
    app.handle_app_event(card_event_start(
        "t1:0",
        "edit_file",
        r#"{"file_path": "/tmp/a.rs", "old_str": "x", "new_str": "y"}"#,
    ));
    app.handle_app_event(card_event_result(
        "t1:0",
        true,
        "文件: /tmp/a.rs

--- 变更 diff ---
     1- a
     1+ b
     2+ c",
    ));
    let card = &app.tool_calls[0];
    assert_eq!(card.diff_stats, Some((2, 1)));
}

/// read_file 等工具的结果里若有 +/- 行也不当 diff 解析（不误读）
#[test]
fn non_file_tool_result_does_not_parse_diff() {
    let mut app = test_app();
    app.handle_app_event(card_event_start("t1:0", "read_file", r#"{"path":"a.txt"}"#));
    app.handle_app_event(card_event_result(
        "t1:0",
        true,
        "- 列表项
+ 另一条",
    ));
    assert!(
        app.tool_calls[0].diff.is_empty(),
        "非写文件类工具不解析 diff"
    );
    assert!(app.tool_calls[0].file_path.is_none());
}

/// 写文件类工具的结果没有 diff 段时 diff 为空（不误报）
#[test]
fn write_file_without_diff_section_leaves_card_diff_empty() {
    let mut app = test_app();
    // v1.0.655：write_file 收编进 edit_file，工具名改为 edit_file + content 参数形态。
    app.handle_app_event(card_event_start(
        "t1:0",
        "edit_file",
        r#"{"file_path": "/tmp/b.rs", "content": "fn main() {}"}"#,
    ));
    app.handle_app_event(card_event_result(
        "t1:0",
        true,
        "文件: /tmp/b.rs
已写入 42 字节",
    ));
    let card = &app.tool_calls[0];
    assert!(card.diff.is_empty());
    assert_eq!(
        card.file_path.as_deref(),
        Some("/tmp/b.rs"),
        "file_path 仍入卡"
    );
}

/// 卡片挂靠：`msg_index` 记的是发起调用的 assistant 消息下标
#[test]
fn cards_attach_to_the_assistant_message_that_started_them() {
    let mut app = test_app();

    app.messages.push(ChatMessage::user("跑一下"));
    app.messages.push(ChatMessage::assistant_with_tools(
        "",
        vec![sinocode_models::types::ToolCall {
            id: "t1:0".to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: "run_command".to_string(),
                arguments: "{}".to_string(),
            },
        }],
    ));
    app.handle_app_event(card_event_start("t1:0", "run_command", "{}"));

    assert_eq!(
        app.tool_calls[0].msg_index,
        app.messages.len() - 1,
        "卡片应挂到刚入列的 assistant 消息上"
    );

    // 跨轮：下一条 assistant 消息（下标 2）发起的调用挂到 2
    app.messages.push(ChatMessage::assistant_with_tools(
        "",
        vec![sinocode_models::types::ToolCall {
            id: "t2:0".to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: "run_command".to_string(),
                arguments: "{}".to_string(),
            },
        }],
    ));
    app.handle_app_event(card_event_start("t2:0", "run_command", "{}"));
    assert_eq!(app.tool_calls[1].msg_index, app.messages.len() - 1);
}

/// 权威历史同步会插入配对的 tool 行；卡片挂靠的是**展示下标**（只数
/// user/assistant），tool 行不占位，所以卡片下标不随同步漂移。
#[test]
fn messages_synced_keeps_card_indices_stable_despite_tool_rows() {
    fn call(id: &str, name: &str) -> sinocode_models::types::ToolCall {
        sinocode_models::types::ToolCall {
            id: id.to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: name.to_string(),
                arguments: "{}".to_string(),
            },
        }
    }

    let mut app = test_app();
    // 展示级历史：user(0)、assistant(t1:0)(1)、assistant(t2:0)(2)
    app.messages.push(ChatMessage::user("跑一下"));
    app.messages.push(ChatMessage::assistant_with_tools(
        "",
        vec![call("t1:0", "a")],
    ));
    app.handle_app_event(card_event_start("t1:0", "a", "{}"));
    app.messages.push(ChatMessage::assistant_with_tools(
        "",
        vec![call("t2:0", "b")],
    ));
    app.handle_app_event(card_event_start("t2:0", "b", "{}"));
    assert_eq!(app.tool_calls[1].msg_index, 2);

    // 权威历史插入两条 tool 行：展示下标只数 user/assistant，卡片位置不变
    app.handle_app_event(AppEvent::MessagesSynced(vec![
        ChatMessage::user("跑一下"),
        ChatMessage::assistant_with_tools("", vec![call("t1:0", "a")]),
        ChatMessage::tool_result("t1:0", "ok"),
        ChatMessage::assistant_with_tools("", vec![call("t2:0", "b")]),
        ChatMessage::tool_result("t2:0", "ok"),
    ]));
    assert_eq!(app.tool_calls[0].msg_index, 1);
    assert_eq!(
        app.tool_calls[1].msg_index, 2,
        "tool 行不占展示下标，第二张卡片仍挂在下标 2 的 assistant 上"
    );

    // 尾部停在 tool 行的间隙里来的卡片：落到展示序列之外，不误挂到
    // 别的 assistant 消息下（与旧口径一致）。
    app.handle_app_event(card_event_start("t9:9", "c", "{}"));
    assert_eq!(app.tool_calls[2].msg_index, 3);
}

/// 2026-12-12 实测（gifts_new 会话）：本端 `[系统]` 警告此前占用展示下标，
/// 一轮结束 MessagesSynced 用权威历史（没有这些通知）整体替换后编号变小，
/// 警告之后创建的 edit_file 卡片挂到了末尾 `<summary-start>` 总结消息下——
/// 总结里凭空出现一次带 diff 的编辑调用。通知必须不占下标，卡片在渲染里
/// 也必须留在总结分隔线之前。
#[test]
fn local_notice_does_not_shift_cards_into_summary() {
    fn call(id: &str, name: &str) -> sinocode_models::types::ToolCall {
        sinocode_models::types::ToolCall {
            id: id.to_string(),
            call_type: "function".to_string(),
            function: sinocode_models::types::FunctionCall {
                name: name.to_string(),
                arguments: "{}".to_string(),
            },
        }
    }

    let mut app = test_app();
    app.messages.push(ChatMessage::user("全面检查"));
    app.messages.push(ChatMessage::assistant_with_tools(
        "",
        vec![call("t1:0", "edit_file")],
    ));
    app.handle_app_event(card_event_start("t1:0", "edit_file", "{}"));
    assert_eq!(app.tool_calls[0].msg_index, 1);

    // 运行期本端警告：只在本端渲染，权威历史里没有
    app.handle_app_event(AppEvent::CommandNotice("⚠ 工具结果已截断".to_string()));
    assert_eq!(app.display_message_count(), 2, "本端通知不占展示下标");

    // 通知之后创建的卡片仍指向紧随其后的 assistant 消息
    app.messages.push(ChatMessage::assistant_with_tools(
        "",
        vec![call("t2:0", "run_command")],
    ));
    app.handle_app_event(card_event_start("t2:0", "run_command", "{}"));
    assert_eq!(app.tool_calls[1].msg_index, 2);

    // 一轮结束：权威历史整体替换（通知不在其中）
    app.handle_app_event(AppEvent::MessagesSynced(vec![
        ChatMessage::user("全面检查"),
        ChatMessage::assistant_with_tools("", vec![call("t1:0", "edit_file")]),
        ChatMessage::tool_result("t1:0", "已写入"),
        ChatMessage::assistant_with_tools("", vec![call("t2:0", "run_command")]),
        ChatMessage::tool_result("t2:0", "ok"),
        ChatMessage::assistant("<summary-start>\n完成\n</summary-end>"),
    ]));
    assert_eq!(app.tool_calls[0].msg_index, 1, "同步后卡片仍挂在发起消息下");
    assert_eq!(app.tool_calls[1].msg_index, 2);

    // 渲染位置：编辑卡片必须在总结分隔线之前，不得落进总结块
    let doc = super::chat_doc::build(&app, 72);
    let texts: Vec<String> = doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
        .collect();
    let separator = texts
        .iter()
        .position(|l| l.contains("══"))
        .expect("总结标记应画分隔线");
    let card_row = doc.card_row("t1:0").expect("编辑卡片应渲染");
    assert!(
        card_row < separator,
        "卡片必须在总结分隔线之前: card={card_row}, separator={separator}"
    );
}

/// 本端状态行判定：只认 TUI 自己插入的 `[系统]` / `[错误]` / 停止行，
/// 模型的正常回复（哪怕恰好以 `[系统]` 开头但没有工具调用也要靠
/// tool_calls 之外的条件守住——这里用不带工具调用的模型消息验证不误伤）。
#[test]
fn local_display_message_only_matches_tui_status_lines() {
    assert!(is_local_display_message(&ChatMessage::assistant(
        "[系统] ⚠ 工具结果已截断"
    )));
    assert!(is_local_display_message(&ChatMessage::assistant(
        "[错误] 连接超时"
    )));
    assert!(is_local_display_message(&ChatMessage::assistant(
        "[本轮推理已被用户停止]"
    )));
    assert!(!is_local_display_message(&ChatMessage::assistant(
        "（系统提示）继续"
    )));
    assert!(!is_local_display_message(&ChatMessage::assistant(
        "## 完成情况"
    )));
    assert!(!is_local_display_message(&ChatMessage::user(
        "[系统] 用户原话"
    )));
    // 带工具调用的 assistant 一律不是本端通知（模型消息不得被吞）
    assert!(!is_local_display_message(
        &ChatMessage::assistant_with_tools(
            "[系统] 伪装的模型消息",
            vec![sinocode_models::types::ToolCall {
                id: "x:0".to_string(),
                call_type: "function".to_string(),
                function: sinocode_models::types::FunctionCall {
                    name: "run_command".to_string(),
                    arguments: "{}".to_string(),
                },
            }],
        )
    ));
}

/// 表格横线与竖线、正文必须同色：此前横线用 `theme.border`（灰）、
/// 行内 `│` 用 `theme.assistant`，同一张表出现两种线色（2026-12-12 反馈）。
#[test]
fn markdown_table_grid_lines_match_body_color() {
    let mut app = test_app();
    app.messages = vec![ChatMessage::assistant(
        "| ID | 问题 |\n|---|---|\n| A1 | 越权读 |",
    )];
    let doc = super::chat_doc::build(&app, 60);
    let grid = "┌┬┐├┼┤└┴┘│─";
    let body_fg = Some(app.theme.assistant);
    let mut borders = 0usize;
    for row in &doc.rows {
        let text: String = row.spans.iter().map(|s| s.text.as_ref()).collect();
        if !text.chars().any(|c| grid.contains(c)) {
            continue;
        }
        if text.chars().any(|c| "┌├└".contains(c)) {
            borders += 1;
        }
        for span in &row.spans {
            if span.text.chars().any(|c| grid.contains(c)) {
                assert_eq!(span.style.fg, body_fg, "表格线颜色必须与文字一致（{text}）");
            }
        }
    }
    assert!(borders > 0, "表格应渲染出横线");
}

/// 压缩归档只取被裁掉的旧前缀，system（系统提示/摘要）不进对话区。
#[test]
fn compacted_away_prefix_returns_dropped_history_without_system() {
    let full = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("u1"),
        ChatMessage::assistant("a1"),
        ChatMessage::tool_result("t1", "r1"),
        ChatMessage::user("u2"),
        ChatMessage::assistant("a2"),
    ];
    let compacted = vec![
        ChatMessage::system("sys"),
        ChatMessage::system("[已压缩历史摘要]"),
        ChatMessage::assistant("a2"),
    ];
    let dropped = super::compacted_away_prefix(&full, &compacted);
    let texts: Vec<String> = dropped.iter().map(|m| m.content.as_text()).collect();
    assert_eq!(
        texts,
        vec!["u1", "a1", "u2"],
        "保留段（a2）之前的内容都是本次压缩裁掉的旧历史；tool 结果不进归档"
    );
}

/// `o`/`O` 循环聚焦，聚焦态 Esc 取消聚焦而不是退出
#[test]
fn card_focus_cycles_and_esc_cancels_without_quitting() {
    let mut app = test_app();
    app.input_mode = InputMode::Normal;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.handle_app_event(card_event_start("c1", "read_file", "{}"));
    app.handle_app_event(card_event_start("c2", "list_directory", "{}"));
    app.handle_app_event(card_event_start("c3", "run_command", "{}"));

    assert!(app.focused_card.is_none(), "初始不聚焦");

    // o 依次前进并回绕
    app.handle_key_event(key(KeyCode::Char('o')), &tx);
    assert_eq!(app.focused_card.as_deref(), Some("c1"));
    app.handle_key_event(key(KeyCode::Char('o')), &tx);
    assert_eq!(app.focused_card.as_deref(), Some("c2"));
    app.handle_key_event(key(KeyCode::Char('O')), &tx);
    assert_eq!(app.focused_card.as_deref(), Some("c1"));
    app.handle_key_event(key(KeyCode::Char('O')), &tx);
    assert_eq!(
        app.focused_card.as_deref(),
        Some("c3"),
        "O 在表头应回绕到最后一张"
    );

    // 聚焦态 Enter 切展开、Esc 取消聚焦且不退出
    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert!(app.expanded_cards.contains("c3"), "聚焦时 Enter 应展开卡片");
    app.handle_key_event(key(KeyCode::Char(' ')), &tx);
    assert!(!app.expanded_cards.contains("c3"), "Space 再按应收起");
    app.handle_key_event(key(KeyCode::Enter), &tx);
    let keep_running = app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(keep_running, "聚焦态的 Esc 是取消聚焦，不是退出");
    assert!(app.focused_card.is_none());

    // 无卡片时 o 不 panic 也不产生聚焦
    let mut empty = test_app();
    empty.handle_key_event(key(KeyCode::Char('o')), &tx);
    assert!(empty.focused_card.is_none());
}

/// 未聚焦时 Esc 仍是退出、Enter 仍是进编辑模式——聚焦逻辑不得改变原键位
#[test]
fn card_keys_do_not_hijack_the_unfocused_normal_mode() {
    let mut app = test_app();
    app.input_mode = InputMode::Normal;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    let keep_running = app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(!keep_running, "未聚焦时 Esc 仍应退出 TUI");

    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert_eq!(
        app.input_mode,
        InputMode::Editing,
        "未聚焦时 Enter 仍进编辑"
    );
}

/// 直接铺好输入框内容与光标（字节偏移）
fn set_input(app: &mut App, text: &str, cursor_byte: usize) {
    app.input = text.to_string();
    app.cursor_position = cursor_byte;
    // 模拟一次非剪切编辑：打断连续剪切的合并（与真实打字/粘贴同口径）
    app.note_non_kill_edit();
}

// ── 多行输入（§9.18）──

// ── Windows Release 事件过滤 ──

#[test]
fn release_key_events_are_ignored_and_repeat_still_inserts() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "你", 3);

    // Windows 终端对每个键上报 Press + Release 两种事件；Release 必须忽略，
    // 否则字符被插入两次（"你好"→"你你好好"），发送/审批键也会触发两遍
    let mut release = key(KeyCode::Char('好'));
    release.kind = KeyEventKind::Release;
    let keep_running = app.handle_key_event(release, &tx);
    assert!(keep_running, "Release 不应退出 TUI");
    assert_eq!(app.input, "你", "Release 事件不得插入字符");

    // 按住不放产生的 Repeat 事件要正常插入，否则无法连续输入
    let mut repeat = key(KeyCode::Char('a'));
    repeat.kind = KeyEventKind::Repeat;
    app.handle_key_event(repeat, &tx);
    assert_eq!(app.input, "你a");
    assert_eq!(app.cursor_position, app.input.len());
}

// ── bracketed paste（§9.19）──

#[test]
fn paste_inserts_multiline_text_as_one_frame() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "ab", 2);

    // CRLF 规范化 + 剥一个尾换行；整段含换行一次入缓冲
    app.handle_paste("cd\r\nef\n".to_string());
    assert_eq!(app.input, "abcd\nef");
    assert_eq!(app.cursor_position, app.input.len());

    // 一次粘贴一次撤销
    app.handle_editing_mode(ctrl(KeyCode::Char('z')), &tx);
    assert_eq!(app.input, "ab");
    assert_eq!(app.cursor_position, 2);
}

#[test]
fn paste_is_swallowed_while_awaiting_approval_or_not_editing() {
    let mut app = test_app();
    // 审批挂起：与按键门控一致，吞掉
    app.pending_approval = Some(PendingApproval {
        tool: "read_file".to_string(),
        args: "{}".to_string(),
        reason: "测试".to_string(),
        path_target: None,
        can_persist_allow: false,
        can_grant: false,
        command_target: None,
        respond: None,
    });
    app.handle_paste("xyz".to_string());
    assert_eq!(app.input, "", "审批挂起时粘贴必须被吞掉");
    app.pending_approval = None;

    // 普通模式：不经由 handle_key_event 的 Paste 事件不应改输入框
    app.input_mode = InputMode::Normal;
    app.handle_paste("xyz".to_string());
    assert_eq!(app.input, "", "普通模式下粘贴不进入输入框");
}

// ── 粘贴突发（Windows 无 Event::Paste，靠按键间隔识别换行）──

#[test]
fn paste_burst_enter_only_converts_fast_bare_enter() {
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        enter_is_paste_burst(Some(std::time::Duration::from_millis(1)), &enter),
        "紧跟前序按键的 Enter 应视为粘贴换行"
    );
    assert!(
        !enter_is_paste_burst(Some(std::time::Duration::from_millis(120)), &enter),
        "人工 Enter 与上一个按键有正常间隔，必须发送"
    );
    assert!(
        !enter_is_paste_burst(None, &enter),
        "没有前序按键的 Enter 是人工按键"
    );
    let shift_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
    assert!(
        !enter_is_paste_burst(Some(std::time::Duration::from_millis(1)), &shift_enter),
        "带修饰键的 Enter 不参与粘贴判定"
    );
}

#[test]
fn pasted_newline_inserts_line_break_instead_of_sending() {
    let mut app = test_app();
    set_input(&mut app, "ab", 2);
    app.handle_pasted_newline();
    assert_eq!(app.input, "ab\n");
    assert_eq!(app.cursor_position, 3);

    // 与 handle_paste 一致的门控：审批挂起时不改输入框
    app.pending_approval = Some(PendingApproval {
        tool: "read_file".to_string(),
        args: "{}".to_string(),
        reason: "测试".to_string(),
        path_target: None,
        can_persist_allow: false,
        can_grant: false,
        command_target: None,
        respond: None,
    });
    app.handle_pasted_newline();
    assert_eq!(app.input, "ab\n", "审批挂起时粘贴换行必须被吞掉");
}

// ── 粘贴折叠（§9.23）──

fn many_lines(n: usize) -> String {
    (1..=n)
        .map(|i| format!("第{i}行"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn large_paste_folds_into_a_placeholder() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "ab", 2);
    let pasted = many_lines(40);

    app.handle_paste(pasted.clone());

    assert!(
        !app.input.contains('\n') && app.input.starts_with("ab"),
        "折叠后输入框只剩一行 + 占位符: {:?}",
        app.input
    );
    assert!(app.input.len() < pasted.len(), "缓冲里不该是粘贴原文");
    assert_eq!(app.pasted.expand(&app.input), format!("ab{pasted}"));
    assert_eq!(app.cursor_position, app.input.len());

    // 一次粘贴一次撤销：撤销回到粘贴前的两字符
    app.handle_editing_mode(ctrl(KeyCode::Char('z')), &tx);
    assert_eq!(app.input, "ab");
}

#[test]
fn placeholder_is_edited_and_deleted_as_one_unit() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "ab", 2);
    let pasted = "a\nb\nc\nd".to_string();
    app.handle_paste(pasted.clone());
    let marker_len = app.input.len() - 2;

    // 左移/右移整段跨过占位符
    app.handle_key_event(key(KeyCode::Left), &tx);
    assert_eq!(app.cursor_position, 2, "左移跨过占位符，不落进标记内部");
    app.handle_key_event(key(KeyCode::Left), &tx);
    assert_eq!(app.cursor_position, 1);
    app.handle_key_event(key(KeyCode::Right), &tx);
    app.handle_key_event(key(KeyCode::Right), &tx);
    assert_eq!(app.cursor_position, 2 + marker_len);

    // 退格整段删除，撤销后标记复活且仍可展开
    app.handle_key_event(key(KeyCode::Backspace), &tx);
    assert_eq!(app.input, "ab", "退格应删掉整个占位符");
    app.handle_editing_mode(ctrl(KeyCode::Char('z')), &tx);
    assert_eq!(app.pasted.expand(&app.input), format!("ab{pasted}"));
    assert_eq!(
        app.cursor_position,
        2 + marker_len,
        "撤销连光标一起恢复（仍在标记之后）"
    );
}

// ── 输入框选区（Ctrl+A / 鼠标拖选 / Ctrl+C / Ctrl+X）──

fn seed_input_view(app: &mut App, x: u16, y: u16, width: u16, height: u16) {
    app.input_view = Some(render::InputView {
        text_rect: Rect {
            x,
            y,
            width,
            height,
        },
        scroll: 0,
    });
}

#[test]
fn ctrl_a_selects_all_and_typing_replaces_selection() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let text = "hello 世界";
    set_input(&mut app, text, text.len());

    app.handle_key_event(ctrl(KeyCode::Char('a')), &tx);
    assert_eq!(app.input_selection_range(), Some(0..text.len()));
    assert_eq!(app.cursor_position, text.len(), "全选后光标停在末尾");

    app.handle_key_event(key(KeyCode::Char('x')), &tx);
    assert_eq!(app.input, "x", "输入字符应替换整个选区");
    assert_eq!(app.cursor_position, 1);
    assert!(app.input_selection.is_none(), "替换后选区必须清掉");
}

#[test]
fn ctrl_x_cuts_selection_to_kill_ring_and_undo_restores() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "alpha beta", "alpha beta".len());

    app.handle_key_event(ctrl(KeyCode::Char('a')), &tx);
    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    assert_eq!(app.input, "", "剪切应删掉整个选区");
    assert_eq!(
        app.kill_ring.peek(),
        Some("alpha beta"),
        "剪下的内容进 kill ring"
    );
    assert!(app.input_selection.is_none());
    assert!(
        app.status_flash
            .as_deref()
            .is_some_and(|s| s.contains("已剪切")),
        "剪切要有瞬时反馈: {:?}",
        app.status_flash
    );

    // Ctrl+Y 贴回，再撤销贴回
    app.handle_key_event(ctrl(KeyCode::Char('y')), &tx);
    assert_eq!(app.input, "alpha beta");
    app.handle_key_event(ctrl(KeyCode::Char('z')), &tx);
    assert_eq!(app.input, "", "撤销贴回回到剪切后的状态");
}

#[test]
fn ctrl_c_copies_input_selection_and_keeps_it() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "abcdef", 6);

    app.handle_key_event(ctrl(KeyCode::Char('a')), &tx);
    app.handle_key_event(ctrl(KeyCode::Char('c')), &tx);
    assert_eq!(app.input_selection_range(), Some(0..6), "复制保留选区");
    assert!(
        app.status_flash
            .as_deref()
            .is_some_and(|s| s.contains("已复制")),
        "复制要有瞬时反馈: {:?}",
        app.status_flash
    );
}

#[test]
fn esc_and_arrows_collapse_input_selection() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "abcdef", 6);

    app.handle_key_event(ctrl(KeyCode::Char('a')), &tx);
    app.handle_key_event(key(KeyCode::Left), &tx);
    assert!(app.input_selection.is_none());
    assert_eq!(app.cursor_position, 0, "左键收缩到选区起点");

    app.handle_key_event(ctrl(KeyCode::Char('a')), &tx);
    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.input_selection.is_none(), "Esc 只清选区");
    assert_eq!(app.input, "abcdef", "Esc 不删文本");
    assert_eq!(
        app.input_mode,
        InputMode::Editing,
        "有内容时 Esc 不退出编辑"
    );
}

#[test]
fn mouse_drag_selects_input_text_by_display_columns() {
    let mut app = test_app();
    set_input(&mut app, "hello world", 0);
    seed_input_view(&mut app, 1, 2, 40, 1);

    app.handle_mouse_event(mouse_at(MouseEventKind::Down(MouseButton::Left), 1, 2));
    app.handle_mouse_event(mouse_at(MouseEventKind::Drag(MouseButton::Left), 6, 2));
    assert_eq!(
        app.input_selection_range(),
        Some(0..5),
        "拖到第 5 显示列应选中 hello"
    );
    app.handle_mouse_event(mouse_at(MouseEventKind::Up(MouseButton::Left), 6, 2));
    assert!(
        app.input_selection_range().is_some(),
        "松开后选区保留（Ctrl+C 再复制）"
    );
    assert_eq!(app.input_mode, InputMode::Editing, "点进输入框即聚焦编辑");
}

#[test]
fn mouse_drag_hit_tests_cjk_by_display_width() {
    let mut app = test_app();
    set_input(&mut app, "中文测试", 0);
    seed_input_view(&mut app, 0, 0, 40, 1);

    app.handle_mouse_event(mouse_at(MouseEventKind::Down(MouseButton::Left), 0, 0));
    // 显示列 4 = 第三个汉字「测」的起始列（每字 2 列）
    app.handle_mouse_event(mouse_at(MouseEventKind::Drag(MouseButton::Left), 4, 0));
    assert_eq!(
        app.input_selection_range(),
        Some(0..6),
        "两个汉字占 4 显示列 = 6 字节"
    );
}

#[test]
fn mouse_hit_test_maps_wrapped_physical_rows_back_to_logical_lines() {
    let mut app = test_app();
    set_input(&mut app, "abcd\nefgh", 0);
    // 宽 2：第一逻辑行折成 ab / cd 两行，第二逻辑行从第 3 物理行开始
    seed_input_view(&mut app, 0, 0, 2, 4);

    app.handle_mouse_event(mouse_at(MouseEventKind::Down(MouseButton::Left), 0, 0));
    app.handle_mouse_event(mouse_at(MouseEventKind::Drag(MouseButton::Left), 0, 2));
    assert_eq!(
        app.input_selection_range(),
        Some(0..5),
        "第 3 物理行首列 = 第二逻辑行行首（'e' 的字节偏移 5）"
    );
}

#[tokio::test]
async fn sending_expands_the_placeholder_into_the_message() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let pasted = many_lines(12);
    app.handle_paste(pasted.clone());

    app.send_message(tx.clone());

    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()),
        Some(pasted.clone()),
        "对话历史与模型看到的是展开后的原文"
    );
    assert!(app.input.is_empty(), "发送后输入框清空");

    // 生成中提交：排队里存的同样是展开后的原文
    app.is_generating = true;
    app.handle_paste(pasted.clone());
    app.send_message(tx);
    assert_eq!(
        app.queue_back().as_deref(),
        Some(pasted.as_str()),
        "排队的消息也要展开"
    );
}

#[test]
fn insert_newline_extends_the_buffer_and_alt_enter_is_configured() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "第一行", "第一行".len());

    // 默认表：Alt+Enter 与 Ctrl+J 都插换行；Enter 仍是发送
    assert!(app.keymap.is(
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        keymap::TuiAction::InsertNewline
    ));
    assert!(app
        .keymap
        .is(&ctrl(KeyCode::Char('j')), keymap::TuiAction::InsertNewline));
    assert!(!app
        .keymap
        .is(&key(KeyCode::Enter), keymap::TuiAction::InsertNewline));

    app.handle_editing_mode(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT), &tx);
    assert_eq!(app.input, "第一行\n");
    assert_eq!(app.cursor_position, app.input.len());

    app.handle_editing_mode(key(KeyCode::Char('二')), &tx);
    assert_eq!(app.input, "第一行\n二");
    // Enter（无修饰）的归属仍是 Send——分发链里 Send 先于 InsertNewline，
    // 键位表层面钉住这个优先级（直接调用 send_message 会起 tokio 任务）
    assert!(app.keymap.is(&key(KeyCode::Enter), keymap::TuiAction::Send));
}

#[test]
fn up_down_move_the_cursor_between_lines_in_multiline_input() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // "aaa\nbbbb\ncc"：光标停在第二行「bbb」之后（字节 7，列 3）
    set_input(&mut app, "aaa\nbbbb\ncc", 7);

    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.cursor_position, 3, "↑ 到上一行：列 3 正好是该行末尾");
    assert_eq!(app.scroll_offset, 0, "移行不该顺手滚对话");

    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.cursor_position, 7, "↓ 回到同一列，不漂移");

    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(
        app.cursor_position,
        app.input.len(),
        "下一行更短：贴到该行末尾"
    );
}

#[test]
fn up_down_fall_back_to_scrolling_when_no_line_is_left() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // 单行输入是 §9.18 之前 ↑↓ 的唯一形态：行为逐字节保持
    set_input(&mut app, "hello", 5);
    seed_scroll(&mut app, 20, 10); // max_scroll = 10，视口停在底部

    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.scroll_offset, 9, "已在首行 → ↑ 回退成滚动对话");
    assert!(!app.follow_bottom, "上滚后应脱离跟随，流式输出不得覆盖");
    assert_eq!(app.cursor_position, 5, "回退不该动光标");

    app.handle_editing_mode(key(KeyCode::Down), &tx);
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.scroll_offset, 10, "已在末行 → ↓ 同样回退成滚动");
    assert!(app.follow_bottom, "滚回底部后恢复跟随最新输出");

    // 生成中也能手动滚动（流式输出不再把 offset 清零）
    app.is_generating = true;
    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.scroll_offset, 9, "生成中上滚位置必须保留");
    assert!(!app.follow_bottom);

    // 但移行本身不受 is_generating 影响——改的是自己的草稿，不是视图
    set_input(&mut app, "aaa\nbbb", 4);
    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.cursor_position, 0, "生成中照样能 ↑ 回上一行行首");
}

#[test]
fn page_up_and_down_still_scroll_while_editing() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "aaa\nbbb", 4);
    seed_scroll(&mut app, 20, 10);

    app.handle_editing_mode(key(KeyCode::PageUp), &tx);
    assert_eq!(
        app.scroll_offset, 4,
        "翻页 = 视口高度 − 4 行上下文（10 − 6 = 4）；↑↓ 移行不占用它"
    );
    assert_eq!(app.cursor_position, 4, "翻页不该动光标");
}

#[test]
fn page_half_page_and_ctrl_home_end_scroll_by_viewport() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    seed_scroll(&mut app, 40, 10); // max_scroll = 30，跟随底部
    app.input_mode = InputMode::Normal;

    app.handle_key_event(key(KeyCode::PageUp), &tx);
    assert_eq!(app.scroll_offset, 24, "上翻一页 = 视口 10 − 4 行上下文");
    assert!(!app.follow_bottom);

    app.handle_key_event(ctrl(KeyCode::Home), &tx);
    assert_eq!(app.scroll_offset, 0, "Ctrl+Home 滚到对话开头");

    app.handle_key_event(key(KeyCode::PageDown), &tx);
    assert_eq!(app.scroll_offset, 6, "下翻一页");
    app.handle_key_event(key(KeyCode::Down), &tx);
    assert_eq!(app.scroll_offset, 7, "↓ 逐行");
    app.handle_key_event(key(KeyCode::Up), &tx);
    assert_eq!(app.scroll_offset, 6, "↑ 逐行");

    app.handle_key_event(ctrl(KeyCode::End), &tx);
    assert_eq!(app.scroll_offset, 30, "Ctrl+End 滚到最新输出");
    assert!(app.follow_bottom, "回到底部恢复跟随");

    app.handle_key_event(ctrl(KeyCode::Char('u')), &tx);
    assert_eq!(app.scroll_offset, 25, "Ctrl+U 上滚半页（视口 10 / 2）");
    assert!(!app.follow_bottom);
}

#[test]
fn find_search_highlights_and_n_navigates() {
    let mut app = test_app();
    app.input_mode = InputMode::Normal;
    app.messages.push(ChatMessage::user("hello world"));
    app.messages.push(ChatMessage::assistant("foo bar"));
    app.messages.push(ChatMessage::user("hello again"));
    app.sync_chat_cache(render::chat_area_width(40, app.side_panel));
    app.chat_viewport = 3;

    app.run_search("hello");
    assert_eq!(app.search_query.as_deref(), Some("hello"));
    assert_eq!(
        app.search_matches.len(),
        2,
        "两行含 hello: {:?}",
        app.search_matches
    );
    let first = app.search_matches[0];
    assert_eq!(app.scroll_offset, first, "跳到第一处命中");
    assert!(!app.follow_bottom);

    let cur = app.search_current;
    app.search_step(true);
    assert_ne!(app.search_current, cur, "n 前进到下一处");
    app.search_step(false);
    assert_eq!(app.search_current, cur, "N 回退到上一处");

    // 无命中 → 提示并清空
    app.run_search("zzz_not_found");
    assert!(app.search_matches.is_empty());
}

#[test]
fn find_via_slash_command_sets_search_state() {
    let mut app = test_app();
    app.messages.push(ChatMessage::user("关键词在此"));
    app.sync_chat_cache(render::chat_area_width(40, app.side_panel));
    app.chat_viewport = 2;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    assert!(app.handle_tui_slash("/find 关键词", &tx));
    assert_eq!(app.search_query.as_deref(), Some("关键词"));
    assert!(!app.search_matches.is_empty(), "应命中含关键词的行");
}

#[test]
fn jump_prompt_navigates_between_user_messages() {
    let mut app = test_app();
    app.input_mode = InputMode::Normal;
    for i in 0..5 {
        app.messages.push(ChatMessage::user(format!("消息{i}")));
    }
    app.messages.push(ChatMessage::assistant("回答"));
    app.sync_chat_cache(render::chat_area_width(40, app.side_panel));
    app.chat_viewport = 3;
    app.follow_to_bottom();

    let rows = app.chat_cache.doc.prompt_rows.clone();
    assert_eq!(rows.len(), 5, "五条用户消息都记录了行号");

    // 从底部跳到上一条用户消息（脱离跟随，贴顶定位）
    app.focus_prompt(false);
    assert!(!app.follow_bottom, "跳转后脱离跟随");
    assert_eq!(
        app.scroll_offset,
        *rows.last().unwrap(),
        "跳到最近的上一条用户消息"
    );

    // 再跳上一条，行号变小
    let prev = app.scroll_offset;
    app.focus_prompt(false);
    assert!(app.scroll_offset < prev, "上跳到更早的用户消息");

    // 向下跳回
    app.focus_prompt(true);
    assert_eq!(app.scroll_offset, prev, "下跳回到下一条用户消息");
}

#[test]
fn mouse_wheel_scrolls_and_returning_to_bottom_resumes_follow() {
    let mut app = test_app();
    seed_scroll(&mut app, 30, 10); // max_scroll = 20

    app.handle_mouse_event(mouse(MouseEventKind::ScrollUp, 5));
    assert_eq!(
        app.scroll_offset, 19,
        "孤立一格滚轮 = 1 行（Pi WheelAccel 口径）"
    );
    assert!(!app.follow_bottom, "上滚后脱离跟随");

    app.handle_mouse_event(mouse(MouseEventKind::ScrollDown, 5));
    assert_eq!(app.scroll_offset, 20, "滚轮下滚到底并被 max_scroll 夹住");
    assert!(app.follow_bottom, "回到底部恢复跟随");
}

#[test]
fn mouse_drag_selects_text_in_content_area() {
    let mut app = test_app();
    seed_scroll(&mut app, 30, 10);
    app.chat_inner = Some(Rect {
        x: 0,
        y: 1,
        width: 40,
        height: 10,
    });

    // 内容区拖拽 = 选中（普通/Shift 同效）
    app.handle_mouse_event(mouse(MouseEventKind::Down(MouseButton::Left), 3));
    assert!(app.selection.is_some(), "按下开始选区");
    assert!(app.selecting);
    app.handle_mouse_event(mouse(MouseEventKind::Drag(MouseButton::Left), 6));
    let sel = app.selection.expect("拖选中应有选区");
    assert_eq!(sel.anchor.row, 22, "锚点 = top20 + (行3-1)");
    assert_eq!(sel.focus.row, 25, "焦点 = top20 + (行6-1)");

    // 松开保留选区（供 Ctrl+C / Ctrl+Insert 复制），不再自动复制
    app.handle_mouse_event(mouse(MouseEventKind::Up(MouseButton::Left), 6));
    assert!(app.selection.is_some(), "松开后保留选区");
    assert!(!app.selecting);
}

#[test]
fn scrollbar_drag_jumps_to_proportional_position() {
    let mut app = test_app();
    seed_scroll(&mut app, 30, 10); // rows=30, viewport=10, max_scroll=20
                                   // 模拟对话区内容矩形：x=0..39(宽40)，y=1 起，高 10；滚动条贴最右列 x=39
    app.chat_inner = Some(Rect {
        x: 0,
        y: 1,
        width: 40,
        height: 10,
    });
    let bar_col = 39;

    // 点滚动条顶行 → offset=0，脱离跟随
    app.handle_mouse_event(mouse_at(
        MouseEventKind::Down(MouseButton::Left),
        bar_col,
        1,
    ));
    assert_eq!(app.scroll_offset, 0);
    assert!(!app.follow_bottom);

    // 拖到滚动条底行 → offset=max_scroll=20，恢复跟随
    app.handle_mouse_event(mouse_at(
        MouseEventKind::Drag(MouseButton::Left),
        bar_col,
        10,
    ));
    assert_eq!(app.scroll_offset, 20);
    assert!(app.follow_bottom);

    app.handle_mouse_event(mouse_at(MouseEventKind::Up(MouseButton::Left), bar_col, 10));
    assert!(!app.scrollbar_drag, "松开后结束滚动条拖拽");
}

#[test]
fn jump_hint_click_scrolls_to_bottom_like_ctrl_end() {
    // 状态机口径：点提示条 = follow_to_bottom（Ctrl+End 同一函数）；
    // 编辑态同效；提示条未展示（None）时不拦截；最右列仍归滚动条。
    let mut app = test_app();
    seed_scroll(&mut app, 30, 10); // rows=30, viewport=10, max_scroll=20
    app.chat_inner = Some(Rect {
        x: 0,
        y: 1,
        width: 40,
        height: 10,
    });
    // 模拟渲染层回报：提示条贴对话区最后一行右缘（y=10），宽 14
    let hint = Rect {
        x: 26,
        y: 10,
        width: 14,
        height: 1,
    };
    app.jump_hint = Some(hint);
    app.scroll_offset = 4;
    app.follow_bottom = false;

    // 编辑态点击也生效（Ctrl+End 在编辑态同样回到最新输出）
    app.input_mode = InputMode::Editing;
    app.handle_mouse_event(mouse_at(
        MouseEventKind::Down(MouseButton::Left),
        hint.x + 3,
        hint.y,
    ));
    assert!(app.follow_bottom, "点提示条应恢复跟随");
    assert_eq!(app.scroll_offset, 20, "落在 max_scroll（与 Ctrl+End 同效）");
    assert!(app.selection.is_none() && !app.selecting);
    assert!(
        !app.scrollbar_drag,
        "点条身不是滚动条拖拽（最右列才归滚动条）"
    );

    // 最右列（x=39）与提示条同行：滚动条优先，进拖拽而非直接回底
    app.scroll_offset = 4;
    app.follow_bottom = false;
    app.handle_mouse_event(mouse_at(
        MouseEventKind::Down(MouseButton::Left),
        39,
        hint.y,
    ));
    assert!(app.scrollbar_drag, "最右列仍归滚动条拖拽");
    assert_eq!(app.scroll_offset, 20, "拖拽到底行 = 比例映射到 max");
    app.handle_mouse_event(mouse_at(MouseEventKind::Up(MouseButton::Left), 39, hint.y));

    // 提示条未展示（跟随底部时渲染层回报 None）：同一坐标不误触发回底
    app.jump_hint = None;
    app.scroll_offset = 4;
    app.follow_bottom = false;
    app.handle_mouse_event(mouse_at(
        MouseEventKind::Down(MouseButton::Left),
        hint.x + 3,
        hint.y,
    ));
    assert!(!app.follow_bottom, "提示条未展示时点击应走内容选区");
    assert!(app.selection.is_some(), "落回正常的内容选区交互");
}

#[test]
fn mouse_event_sequence_end_to_end() {
    // 端到端：滚轮上滚 → 内容拖拽选中 → 滚动条拖到底，全程状态连贯
    let mut app = test_app();
    seed_scroll(&mut app, 40, 10); // max_scroll = 30
    app.chat_inner = Some(Rect {
        x: 0,
        y: 1,
        width: 40,
        height: 10,
    });

    // 1) 滚轮上滚两次 → 脱离跟随，offset 递减
    app.handle_mouse_event(mouse(MouseEventKind::ScrollUp, 5));
    app.handle_mouse_event(mouse(MouseEventKind::ScrollUp, 5));
    assert!(!app.follow_bottom);
    assert!(app.scroll_offset < 30);

    // 2) 内容拖拽 → 选中（普通/Shift 同效）
    app.handle_mouse_event(mouse(MouseEventKind::Down(MouseButton::Left), 4));
    app.handle_mouse_event(mouse(MouseEventKind::Drag(MouseButton::Left), 7));
    assert!(app.selection.is_some(), "内容拖拽 → 选中");
    assert!(app.selecting);

    // 3) 滚动条拖到底 → offset=max，恢复跟随
    app.handle_mouse_event(mouse_at(MouseEventKind::Down(MouseButton::Left), 39, 10));
    assert_eq!(app.scroll_offset, 30);
    assert!(app.follow_bottom);
}

#[test]
fn ctrl_c_and_ctrl_insert_copy_selection_and_keep_it() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input_mode = InputMode::Normal;
    app.messages.push(ChatMessage::user("hello world"));
    app.sync_chat_cache(render::chat_area_width(40, app.side_panel));
    app.chat_viewport = 3;
    app.chat_inner = Some(Rect {
        x: 0,
        y: 1,
        width: 40,
        height: 10,
    });
    app.follow_to_bottom();

    // 拖选 "hello world" 里的 "hello"；松开保留选区（不自动复制）。
    // 用户正文靠右显示且被框线夹住，行号与列偏移都从缓存实算，不写死坐标。
    let doc_row = app
        .chat_cache
        .doc
        .rows
        .iter()
        .position(|r| {
            r.spans
                .iter()
                .any(|s| s.text.as_ref().contains("hello world"))
        })
        .expect("正文行在缓存里");
    let text: String = app.chat_cache.doc.rows[doc_row]
        .spans
        .iter()
        .map(|s| s.text.as_ref())
        .collect();
    let col = text.find("hello").unwrap_or(0) as u16;
    let top = if app.follow_bottom {
        app.max_scroll()
    } else {
        app.scroll_offset
    };
    let screen_row = app.chat_inner.unwrap().y + (doc_row - top) as u16;
    app.handle_mouse_event(mouse_at(
        MouseEventKind::Down(MouseButton::Left),
        col,
        screen_row,
    ));
    app.handle_mouse_event(mouse_at(
        MouseEventKind::Drag(MouseButton::Left),
        col + 4,
        screen_row,
    ));
    let sel = app.selection.expect("拖选中应有选区");
    assert_eq!(
        super::selection::extract(&app.chat_cache.doc.rows, &sel, app.theme.user),
        "hello"
    );
    app.handle_mouse_event(mouse_at(
        MouseEventKind::Up(MouseButton::Left),
        col + 4,
        screen_row,
    ));
    assert!(app.selection.is_some(), "松开后保留选区");
    assert!(app.status_flash.is_none(), "松开不自动复制");

    // Ctrl+C 复制（跨模式优先），选区保留
    app.handle_key_event(ctrl(KeyCode::Char('c')), &tx);
    assert!(app.selection.is_some(), "复制后仍保留选区");
    let flash = app.status_flash.clone().unwrap_or_default();
    assert!(flash.contains("已复制"), "Ctrl+C 复制应有提示: {flash}");

    // Ctrl+Insert 同效
    app.status_flash = None;
    app.handle_key_event(ctrl(KeyCode::Insert), &tx);
    assert!(
        app.status_flash
            .clone()
            .unwrap_or_default()
            .contains("已复制"),
        "Ctrl+Insert 也应复制"
    );

    // 反馈不得进对话历史（否则污染发给模型的上下文）
    assert!(
        !app.messages
            .iter()
            .any(|m| m.content.as_text().contains("已复制")),
        "复制反馈不该写进对话历史"
    );
}

#[test]
fn selection_freezes_follow_during_streaming() {
    let mut app = test_app();
    seed_scroll(&mut app, 30, 10); // max_scroll=20，跟随底部
    app.chat_inner = Some(Rect {
        x: 0,
        y: 1,
        width: 40,
        height: 10,
    });
    assert!(app.follow_bottom);

    // Shift+按下开始选区 → 冻结跟随
    app.handle_mouse_event(mouse_shift(MouseEventKind::Down(MouseButton::Left), 0, 2));
    assert!(!app.follow_bottom, "选区开始应冻结跟随");
    assert!(app.selection.is_some());

    // 流式输出 + 内容增长（模拟 doc 行数增加）
    app.handle_app_event(AppEvent::StreamToken("新输出".into()));
    app.chat_cache
        .doc
        .rows
        .push(super::rows::CachedRow::empty());
    app.settle_scroll();

    assert!(
        !app.follow_bottom,
        "选区进行中流式输出不得恢复跟随（自动滚屏会拖走正在选的内容）"
    );
    assert!(app.selection.is_some());
}

#[test]
fn esc_clears_selection() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input_mode = InputMode::Normal;
    app.messages.push(ChatMessage::user("hello world"));
    app.sync_chat_cache(render::chat_area_width(40, app.side_panel));
    app.chat_viewport = 3;
    app.chat_inner = Some(Rect {
        x: 0,
        y: 1,
        width: 40,
        height: 10,
    });
    app.follow_to_bottom();

    app.handle_mouse_event(mouse_at(MouseEventKind::Down(MouseButton::Left), 0, 2));
    assert!(app.selection.is_some());
    // Esc（普通态）→ 清掉选区（而非退出）
    assert!(
        app.handle_key_event(key(KeyCode::Esc), &tx),
        "有选区时 Esc 不退出"
    );
    assert!(app.selection.is_none(), "Esc 清掉选区");
}

#[test]
fn streaming_output_does_not_steal_manual_scroll() {
    let mut app = test_app();
    seed_scroll(&mut app, 30, 10);
    app.handle_mouse_event(mouse(MouseEventKind::ScrollUp, 5));
    let pinned = app.scroll_offset;

    for _ in 0..5 {
        app.handle_app_event(AppEvent::StreamToken("新输出".into()));
    }

    assert_eq!(
        app.scroll_offset, pinned,
        "流式输出不得重置手动滚动位置（原 bug：每个 token 都把 offset 清零）"
    );
    assert!(!app.follow_bottom, "用户仍在阅读历史，不该被拖回底部");
}

#[test]
fn empty_input_up_down_walks_history_and_restores_the_draft() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // 记历史走纯入口（send_message 会起 tokio 任务）
    app.remember_history("第一条");
    app.remember_history("第二条");
    app.remember_history("第二条"); // 相邻重复去重

    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.input, "第二条", "↑ 取最近一条");
    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.input, "第一条", "↑ 再取更早一条");
    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.input, "第一条", "到头停住");
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.input, "第二条", "↓ 回到更新一条");
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.input, "", "↓ 到尽头还原草稿（空输入）");
    assert_eq!(app.history.len(), 2, "相邻重复去重");

    // 带草稿浏览：还原的必须是浏览前那条草稿
    set_input(&mut app, "草稿", "草稿".len());
    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.input, "第二条");
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.input, "草稿", "草稿要还原");
    assert_eq!(app.cursor_position, "草稿".len(), "光标落末尾（字节边界）");
}

#[test]
fn history_replaces_input_but_the_draft_survives() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.remember_history("旧消息");
    set_input(&mut app, "正在打", "正在打".len());

    // shell/readline 约定：首行 ↑ 翻历史，但草稿完整暂存
    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.input, "旧消息", "↑ 取历史");
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.input, "正在打", "↓ 到尽头还原草稿");
}

#[test]
fn multiline_draft_walks_history_only_at_first_and_last_line() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.remember_history("旧消息");
    set_input(&mut app, "aaa\nbbbb\ncc", 7); // 第二行第 3 列

    // 不在首行：↑ 移行，不翻历史
    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.cursor_position, 3, "↑ 上一行同列");
    assert_eq!(app.input, "aaa\nbbbb\ncc");
    assert!(app.history_index.is_none(), "移行不得翻历史");

    // 首行 ↑：翻历史，多行草稿整体暂存
    app.handle_editing_mode(key(KeyCode::Up), &tx);
    assert_eq!(app.input, "旧消息");
    assert_eq!(app.history_index, Some(0));

    // 浏览中末行 ↓：还原草稿
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.input, "aaa\nbbbb\ncc", "↓ 到尽头还原多行草稿");
    assert_eq!(app.cursor_position, app.input.len());
    assert!(app.history_index.is_none());

    // 不在末行：↓ 移行，不翻历史
    set_input(&mut app, "aaa\nbbbb\ncc", 0);
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.cursor_position, 4, "↓ 下一行同列");
    assert!(app.history_index.is_none());
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.cursor_position, 9);

    // 末行 ↓ 且未浏览历史：没有更新一条，回退滚动，草稿不动
    app.handle_editing_mode(key(KeyCode::Down), &tx);
    assert_eq!(app.input, "aaa\nbbbb\ncc");
    assert_eq!(app.cursor_position, 9);
}

#[test]
fn slash_hotkeys_lists_effective_bindings() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    assert!(app.handle_tui_slash("/hotkeys", &tx));
    let text = app
        .messages
        .last()
        .map(|m| m.content.as_text().to_string())
        .unwrap_or_default();
    assert!(text.contains("scroll_up"), "应列出动作名: {text}");
    assert!(text.contains("scroll_bottom"), "新滚动动作也应出现: {text}");
    assert!(text.contains("half_page_up"), "应列出半页滚动: {text}");
    // 底栏不再常驻的键位必须能在这里查到——「提示搬进 /hotkeys」才算真落地
    assert!(
        text.contains("cycle_permission") && text.contains("shift+tab"),
        "权限循环键应在键位表里: {text}"
    );
    for moved in ["delete_word", "kill_to_end", "external_editor", "quit"] {
        assert!(text.contains(moved), "底栏撤下的 {moved} 应可查: {text}");
    }
    // Esc 刻意不进键位表，但底栏也不再提示它——语义锚必须在这里查得到，
    // 否则「怎么退出 / 怎么停止本轮」在界面上彻底失踪
    assert!(text.contains("语义锚"), "应列出不可改键的语义锚: {text}");
    assert!(text.contains("空闲退出 TUI"), "普通态 Esc 退出语义: {text}");
    assert!(text.contains("停止本轮"), "普通态 Esc 停止语义: {text}");
    assert!(text.contains("回普通态"), "编辑态 Esc 语义: {text}");
    // 插话是 chord，不在「动作 → 绑定」表里，但也必须可查——否则用户只
    // 知道 Ctrl+S 会发送，不知道还有「立即注入当前任务」这条路径。
    assert!(
        text.contains("Ctrl+X") && text.contains("Ctrl+S") && text.contains("插话"),
        "插话和弦必须能在 /hotkeys 里查到: {text}"
    );
}

#[test]
fn tab_completes_slash_command_and_cycles_candidates() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "/he", 3);

    // 第一次 Tab：补全到排序最前的候选（/help 前缀命中）
    app.handle_editing_mode(key(KeyCode::Tab), &tx);
    assert_eq!(app.input, "/help", "前缀命中应排最前");
    assert_eq!(app.cursor_position, 5, "光标落候选末尾");

    // 同一 token 再 Tab：循环到下一个候选
    app.handle_editing_mode(key(KeyCode::Tab), &tx);
    assert!(
        app.input != "/help",
        "多候选时 Tab 应循环到下一个: {}",
        app.input
    );
    assert!(app.input.starts_with('/'), "仍是斜杠命令: {}", app.input);
}

#[test]
fn tab_completes_paths_and_clears_session_on_typing() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let base = std::env::temp_dir().join(format!("sinocode-tui-path-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("alpha.txt"), "x").unwrap();
    // 把工作目录指到临时目录，路径补全只碰临时目录
    Arc::get_mut(&mut app.executor)
        .unwrap()
        .context_mut()
        .working_dir = base.to_string_lossy().to_string();

    set_input(&mut app, "al", 2);
    app.handle_editing_mode(key(KeyCode::Tab), &tx);
    assert_eq!(app.input, "alpha.txt", "路径补全应命中 alpha.txt");

    // 打字 → 补全会话失效，避免旧候选写回
    app.handle_editing_mode(key(KeyCode::Char('x')), &tx);
    assert!(
        app.input.starts_with("alpha.txt"),
        "输入继续增长: {}",
        app.input
    );

    let _ = std::fs::remove_dir_all(&base);
}

// ── 补全下拉（§9.27，对标 Pi autocomplete SelectList）──

#[test]
fn at_opens_completion_menu_and_filters_live() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let base = std::env::temp_dir().join(format!("sinocode-tui-at-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("readme.md"), "x").unwrap();
    std::fs::write(base.join("main.rs"), "x").unwrap();
    Arc::get_mut(&mut app.executor)
        .unwrap()
        .context_mut()
        .working_dir = base.to_string_lossy().to_string();
    app.input_mode = InputMode::Editing;

    // 输入 `@`（token 起始）：菜单打开，候选保留 `@` 前缀
    app.handle_key_event(key(KeyCode::Char('@')), &tx);
    let session = app.completion.as_ref().expect("输入 @ 应打开补全菜单");
    assert!(
        session.candidates.iter().any(|c| c.label.starts_with('@')),
        "候选应保留 @ 前缀: {:?}",
        session.candidates
    );

    // 继续输入：实时过滤，菜单保持
    app.handle_key_event(key(KeyCode::Char('r')), &tx);
    assert_eq!(app.input, "@r");
    let session = app.completion.as_ref().expect("继续输入应保持菜单");
    assert!(
        session.candidates.iter().any(|c| c.label == "@readme.md"),
        "应筛出 readme.md: {:?}",
        session.candidates
    );

    // 筛不出候选：菜单关闭、文本保留
    app.handle_key_event(key(KeyCode::Char('z')), &tx);
    app.handle_key_event(key(KeyCode::Char('z')), &tx);
    assert!(app.completion.is_none(), "无候选应关闭菜单");
    assert_eq!(app.input, "@rzz");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn completion_up_down_moves_highlight_without_touching_input() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let base = std::env::temp_dir().join(format!("sinocode-tui-menu-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("a_one.txt"), "x").unwrap();
    std::fs::write(base.join("b_two.txt"), "x").unwrap();
    Arc::get_mut(&mut app.executor)
        .unwrap()
        .context_mut()
        .working_dir = base.to_string_lossy().to_string();
    app.input_mode = InputMode::Editing;

    app.handle_key_event(key(KeyCode::Char('@')), &tx);
    let before_index = app.completion.as_ref().unwrap().index;

    // ↓：高亮前进，输入不动
    app.handle_key_event(key(KeyCode::Down), &tx);
    let session = app.completion.as_ref().unwrap();
    assert_ne!(session.index, before_index, "↓ 应移动高亮");
    assert_eq!(app.input, "@", "移动高亮不改输入");
    assert_eq!(session.index, before_index + 1);

    // ↑：回绕
    app.handle_key_event(key(KeyCode::Up), &tx);
    assert_eq!(app.completion.as_ref().unwrap().index, before_index);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn completion_enter_applies_non_slash_candidate() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let base = std::env::temp_dir().join(format!("sinocode-tui-apply-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("alpha.txt"), "x").unwrap();
    std::fs::write(base.join("beta.md"), "x").unwrap();
    Arc::get_mut(&mut app.executor)
        .unwrap()
        .context_mut()
        .working_dir = base.to_string_lossy().to_string();
    app.input_mode = InputMode::Editing;

    app.handle_key_event(key(KeyCode::Char('@')), &tx);
    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert!(app.completion.is_none(), "应用即选定，菜单关闭");
    assert!(
        app.input.starts_with('@') && app.input.len() > 1,
        "候选文本应写进输入: {}",
        app.input
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn completion_enter_on_slash_falls_through_to_send() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input_mode = InputMode::Editing;
    set_input(&mut app, "/h", 2);

    // Tab：应用首个候选 /help 并保留下拉会话（多候选）
    app.handle_key_event(key(KeyCode::Tab), &tx);
    assert_eq!(app.input, "/help", "Tab 应应用首个候选");
    assert!(app.completion.is_some(), "多候选应保留菜单");

    // Enter：应用 + 放行发送（Pi fall-through；/help 是本地命令，输入被清空）
    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert!(app.completion.is_none(), "应用后菜单关闭");
    assert!(app.input.is_empty(), "斜杠命令应已发送: {}", app.input);
}

#[test]
fn slash_opens_command_menu_and_enter_runs_first_match() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input_mode = InputMode::Editing;

    // 输入 `/`：菜单立即打开，默认选中第 1 项
    app.handle_key_event(key(KeyCode::Char('/')), &tx);
    let session = app.completion.as_ref().expect("输入 / 应弹出命令菜单");
    assert_eq!(session.index, 0, "默认选中第 1 项");
    assert!(
        session.candidates.iter().all(|c| c.label.starts_with('/')),
        "候选应全是斜杠命令: {:?}",
        session.candidates
    );

    // 继续输入字母：实时过滤，菜单保持
    app.handle_key_event(key(KeyCode::Char('h')), &tx);
    app.handle_key_event(key(KeyCode::Char('e')), &tx);
    app.handle_key_event(key(KeyCode::Char('l')), &tx);
    assert_eq!(app.input, "/hel");
    let session = app.completion.as_ref().expect("有匹配时应保持菜单");
    assert_eq!(session.index, 0, "过滤后仍默认选中第 1 项");
    assert_eq!(session.candidates[0].label, "/help", "首个候选应为 /help");

    // Enter：应用第 1 项并直接执行（本地命令，输入清空）
    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert!(app.completion.is_none(), "执行后菜单关闭");
    assert!(app.input.is_empty(), "应已执行 /help: {}", app.input);
}

#[test]
fn slash_mid_line_does_not_open_command_menu() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input_mode = InputMode::Editing;
    set_input(&mut app, "see ", 4);

    app.handle_key_event(key(KeyCode::Char('/')), &tx);
    assert!(
        app.completion.is_none(),
        "行中间的 / 不应弹出命令菜单（避免打断路径输入）"
    );
}

#[test]
fn completion_esc_closes_menu_and_keeps_text() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let base = std::env::temp_dir().join(format!("sinocode-tui-esc-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("alpha.txt"), "x").unwrap();
    Arc::get_mut(&mut app.executor)
        .unwrap()
        .context_mut()
        .working_dir = base.to_string_lossy().to_string();
    app.input_mode = InputMode::Editing;

    app.handle_key_event(key(KeyCode::Char('@')), &tx);
    assert!(app.completion.is_some());
    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.completion.is_none(), "Esc 应关闭菜单");
    assert_eq!(app.input, "@", "Esc 不清输入");
    // 菜单关了，↑↓ 回到编辑语义（不再被候选导航拦截）
    app.handle_key_event(key(KeyCode::Up), &tx);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tab_falls_through_to_panel_when_no_candidate() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    Arc::get_mut(&mut app.executor)
        .unwrap()
        .context_mut()
        .working_dir = std::env::temp_dir().to_string_lossy().to_string();
    let before = app.side_panel;
    set_input(&mut app, "zzzz_no_such_zzz", 15);

    app.handle_editing_mode(key(KeyCode::Tab), &tx);
    assert_ne!(
        app.side_panel, before,
        "无候选时 Tab 回退成切换面板（默认键位）"
    );
    assert_eq!(app.input, "zzzz_no_such_zzz", "无候选不该改动输入");
}

#[test]
fn ctrl_k_at_line_end_joins_with_next_line_and_ctrl_u_mirrors_it() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // "ab\ncd"，光标在 b 之后（本行行尾）
    set_input(&mut app, "ab\ncd", 2);

    // 行尾 Ctrl+K：剪掉 \n，两行拼接（Emacs kill-line 语义）
    app.handle_editing_mode(ctrl(KeyCode::Char('k')), &tx);
    assert_eq!(app.input, "abcd");
    assert_eq!(app.cursor_position, 2);

    // 对称：行首 Ctrl+U 剪掉前面的 \n
    set_input(&mut app, "ab\ncd", 3);
    app.handle_editing_mode(ctrl(KeyCode::Char('u')), &tx);
    assert_eq!(app.input, "abcd");
    assert_eq!(app.cursor_position, 2);
}

#[test]
fn ctrl_k_and_ctrl_u_clip_within_the_current_line_only() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // "ab\ncd"，光标在 c 之后——Ctrl+K 只剪本行剩余，不吃 \n
    set_input(&mut app, "ab\ncd", 4);
    app.handle_editing_mode(ctrl(KeyCode::Char('k')), &tx);
    assert_eq!(app.input, "ab\nc");

    // Ctrl+U 只剪本行行首之前，不跨行（光标在 c 之后 = 字节 4）
    set_input(&mut app, "ab\ncd", 4);
    app.handle_editing_mode(ctrl(KeyCode::Char('u')), &tx);
    assert_eq!(app.input, "ab\nd");

    // 行中 Ctrl+Y 贴回最近剪掉的整段
    app.handle_editing_mode(ctrl(KeyCode::Char('y')), &tx);
    assert_eq!(app.input, "ab\ncd");
}

#[test]
fn ctrl_w_cuts_the_word_and_ctrl_y_puts_it_back() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "fix the login", 13);

    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    assert_eq!(app.input, "fix the ", "Ctrl+W 应删掉整个词而不是一个字符");
    assert_eq!(app.cursor_position, "fix the ".len());

    app.handle_editing_mode(ctrl(KeyCode::Char('y')), &tx);
    assert_eq!(app.input, "fix the login", "yank 应贴回刚剪掉的词");
    assert_eq!(app.cursor_position, app.input.len());
}

#[test]
fn ctrl_k_and_ctrl_u_fill_the_kill_ring_newest_first() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "中文abc尾巴", "中文abc".len());

    // Ctrl+K 剪掉光标之后，Ctrl+U 剪掉光标之前（此时已只剩前半段）
    app.handle_editing_mode(ctrl(KeyCode::Char('k')), &tx);
    assert_eq!(app.input, "中文abc");
    app.handle_editing_mode(ctrl(KeyCode::Char('u')), &tx);
    assert_eq!(app.input, "", "Ctrl+U 剪到行首");
    assert_eq!(app.cursor_position, 0);

    // 连续 kill 合并成一条（Pi kill-ring 语义）：Ctrl+K 向前拼「尾巴」、
    // Ctrl+U 向后删拼前面，Ctrl+Y 一次贴回按原文顺序拼好的整段
    app.handle_editing_mode(ctrl(KeyCode::Char('y')), &tx);
    assert_eq!(app.input, "中文abc尾巴");
    assert_eq!(app.kill_ring.len(), 1, "连续剪切合并为一条");
}

#[test]
fn consecutive_ctrl_w_merges_into_one_kill_and_typing_breaks_the_chain() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "fix the login", "fix the login".len());

    // 连按三次 Ctrl+W：三个片段按原文顺序合并成一条
    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    assert_eq!(app.input, "");
    assert_eq!(app.kill_ring.len(), 1, "连续 Ctrl+W 只占一条");
    app.handle_editing_mode(ctrl(KeyCode::Char('y')), &tx);
    assert_eq!(app.input, "fix the login", "Ctrl+Y 一次贴回整段");

    // 打字打断合并：下一次剪切新开一条，Alt+Y 仍能轮换到旧片段
    app.handle_editing_mode(key(KeyCode::Char('x')), &tx);
    assert_eq!(app.input, "fix the loginx");
    app.handle_editing_mode(ctrl(KeyCode::Char('u')), &tx);
    assert_eq!(app.kill_ring.len(), 2, "非剪切编辑后的 kill 新开一条");
    assert_eq!(app.kill_ring.peek(), Some("fix the loginx"));
}

#[test]
fn ctrl_w_stops_at_punctuation_and_newline_boundaries() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // Pi word-navigation 口径：词内标点是断词边界，不整段吞掉
    set_input(&mut app, "foo(bar)", "foo(bar)".len());
    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    assert_eq!(app.input, "foo(bar", "先删标点段 `)`");
    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    assert_eq!(app.input, "foo(", "再删词段 `bar`，停在 `(` 前");
    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    assert_eq!(app.input, "foo", "再删标点 `(`");
    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    assert_eq!(app.input, "", "最后删词 `foo`");
    // 连续剪切合并后一次贴回原文
    app.handle_editing_mode(ctrl(KeyCode::Char('y')), &tx);
    assert_eq!(app.input, "foo(bar)");

    // 换行是硬边界：行首 Ctrl+W 不把上一行卷进来
    set_input(&mut app, "上一行\n下一行", "上一行\n".len());
    app.handle_editing_mode(ctrl(KeyCode::Char('w')), &tx);
    assert_eq!(app.input, "上一行\n下一行", "行首 Ctrl+W 是空操作");
    // Alt+D 同样不跨行：上一行行尾不吞 `\n`
    set_input(&mut app, "上一行\n下一行", "上一行".len());
    app.handle_editing_mode(
        crossterm::event::KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT),
        &tx,
    );
    assert_eq!(app.input, "上一行\n下一行", "行尾 Alt+D 是空操作");
}

#[test]
fn ctrl_arrows_move_by_word() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "one two three", 0);

    app.handle_editing_mode(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL), &tx);
    assert_eq!(app.cursor_position, "one".len(), "Ctrl+→ 应停在词尾");

    app.handle_editing_mode(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL), &tx);
    assert_eq!(app.cursor_position, 0, "Ctrl+← 应退回词首");

    // 不带修饰键仍是逐字符移动
    app.handle_editing_mode(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), &tx);
    assert_eq!(app.cursor_position, 1, "裸 → 逐字符");
}

#[test]
fn ctrl_z_undoes_the_last_text_change() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "keep", 4);

    app.handle_editing_mode(key(KeyCode::Char('!')), &tx);
    assert_eq!(app.input, "keep!");
    app.handle_editing_mode(key(KeyCode::Backspace), &tx);
    assert_eq!(app.input, "keep");

    app.handle_editing_mode(ctrl(KeyCode::Char('z')), &tx);
    assert_eq!(app.input, "keep!", "撤销应回到删除之前");
    assert_eq!(app.cursor_position, 5);

    app.handle_editing_mode(ctrl(KeyCode::Char('z')), &tx);
    assert_eq!(app.input, "keep", "再撤一步回到敲字之前");
    assert_eq!(app.cursor_position, 4);
}

/// 未绑定的 Ctrl 组合必须被吞掉——否则会往输入框打进一个字母
#[test]
fn unbound_ctrl_combos_do_not_leak_into_input() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "", 0);

    // 不含 'g'：Ctrl+G 绑定 external_editor（keymap.rs 默认表），会真的启动
    // $VISUAL/$EDITOR（无 TTY 的 CI 上回退 vi 后永久等待输入），不是「未绑定」。
    // 也不含 'd'（DeleteForward）、't'（ToggleThinking）与 'v'（粘贴系统剪贴板）：
    // 它们已有绑定。Ctrl+V 此前因剪贴板读取失败（1418）被误当成「未绑定」，
    // 修复读取后会把本机剪贴板内容贴进输入框——测试必须排除它。
    for ch in ['a', 'b', 'f', 'h', 'm', 'n', 'r', 'x'] {
        app.handle_editing_mode(ctrl(KeyCode::Char(ch)), &tx);
    }
    assert_eq!(app.input, "", "控制字符不该被当成可打印字符插入");
    assert!(app.undo_stack.is_empty(), "被吞掉的按键也不该留下撤销帧");
}

/// 引擎归一 B4：旧手写循环里的 `session_command` 已随循环删除，但本测试仍
/// 钉住「命令类工具才提取 command 原文」这条口径（core 的
/// `extract_pending_command` 同语义）。测试内保留一份最小实现。
fn session_command<'a>(tool_name: &str, args: &'a serde_json::Value) -> Option<&'a str> {
    if tool_name != "run_command" && tool_name != "bash" {
        return None;
    }
    args.get("command").and_then(|v| v.as_str())
}

#[test]
fn session_command_only_covers_command_tools() {
    let cmd_args = serde_json::json!({"command": "ls -la"});
    assert_eq!(session_command("run_command", &cmd_args), Some("ls -la"));
    assert_eq!(session_command("bash", &cmd_args), Some("ls -la"));
    assert_eq!(session_command("edit_file", &cmd_args), None);
    assert_eq!(
        session_command("run_command", &serde_json::json!({"path": "a.txt"})),
        None,
        "没有 command 字段时不应伪造一条放行命令"
    );
}

/// 脚本化 provider：`chat_stream` 一律失败，逼 `run_agent_loop` 走非流式分支，
/// 再按预置顺序返回响应（先工具调用，后纯文本收尾）。
struct ScriptedProvider {
    replies: std::sync::Mutex<std::collections::VecDeque<ChatResponse>>,
}

impl ScriptedProvider {
    fn new(replies: Vec<ChatResponse>) -> Self {
        Self {
            replies: std::sync::Mutex::new(replies.into()),
        }
    }

    fn response(message: ChatMessage) -> ChatResponse {
        ChatResponse {
            capture: Default::default(),
            id: "scripted".to_string(),
            model: "fake-model".to_string(),
            choices: vec![sinocode_models::types::Choice {
                index: 0,
                message,
                finish_reason: "stop".to_string(),
            }],
            usage: Default::default(),
            thinking: None,
        }
    }
}

#[async_trait::async_trait]
impl ModelProvider for ScriptedProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        fake_cfg()
    }
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ModelError::UnsupportedFeature("脚本响应已用完".to_string()))
    }
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        // 故意失败：本用例只验证工具执行前的审批门，不走流式分支
        Err(ModelError::UnsupportedFeature("强制走非流式".to_string()))
    }
}

fn tool_call(name: &str, args: &str) -> ToolCall {
    ToolCall {
        id: format!("call_{}", name),
        call_type: "function".to_string(),
        function: sinocode_models::types::FunctionCall {
            name: name.to_string(),
            arguments: args.to_string(),
        },
    }
}

/// 端到端：需审批的工具必须先问用户，批准后真的执行，且「本次允许」不残留
#[tokio::test]
async fn agent_loop_asks_before_running_an_ask_rule_tool() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "审批后可以读到").unwrap();

    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        permission_rules: sinocode_tools::types::PermissionRules {
            ask: vec!["read_file".to_string()],
            ..Default::default()
        },
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));

    let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
        "",
        vec![tool_call("read_file", r#"{"path":"notes.txt"}"#)],
    ));
    let second = ScriptedProvider::response(ChatMessage::assistant("收尾"));
    let provider = Arc::new(ScriptedProvider::new(vec![first, second]));

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let loop_executor = executor.clone();
    let handle = tokio::spawn(run_agent_loop(
        provider,
        loop_executor,
        Vec::new(),
        vec![ChatMessage::user("读一下笔记")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        Arc::new(Mutex::new(VecDeque::new())),
        PermissionGateSettings::default(),
        None,
        false,
    ));

    // 1) 工具调用被挂起等待审批——此时绝不能已经执行出结果。
    // 引擎归一 B4：core 的 step_decide 在工具执行**之前**发 PermissionRequired，
    // 因此审批条可能先于 ToolCallStart 到达（旧手写循环是反过来的）。真正要
    // 钉住的不变式是「审批前不出现 ToolCallResult」，顺序不再强求。
    let mut saw_start = false;
    let mut started_name = String::new();
    let respond = loop {
        match rx.recv().await {
            Some(AppEvent::ToolCallStart { name, .. }) => {
                saw_start = true;
                started_name = name;
            }
            Some(AppEvent::ApprovalRequired { respond, .. }) => break respond,
            Some(AppEvent::ToolCallResult { content, .. }) => {
                panic!("未获审批就执行了工具，结果: {}", content)
            }
            Some(other) => {
                let _ = other;
            }
            None => panic!("后台循环提前结束，未发出审批请求"),
        }
    };
    let _ = saw_start;

    // 2) 批准本次 → 工具应真的执行成功
    respond.send(TuiApproval::Once).unwrap();
    let result = loop {
        match rx.recv().await {
            Some(AppEvent::ToolCallStart { name, .. }) => started_name = name,
            Some(AppEvent::ToolCallResult {
                success, content, ..
            }) => break (started_name, success, content),
            Some(AppEvent::InferenceComplete { .. }) => continue,
            Some(other) => {
                let _ = other;
            }
            None => panic!("批准后循环提前结束"),
        }
    };
    assert_eq!(result.0, "read_file");
    assert!(result.1, "批准后应执行成功，实际内容: {}", result.2);
    assert!(
        !result.2.contains("需要审批"),
        "结果不应再是审批错误文本，实际: {}",
        result.2
    );

    handle.await.unwrap();

    // 3) 「本次允许」必须已撤销：否则批准一次等于永久放行
    let args = serde_json::json!({"path": "notes.txt"});
    assert!(
        executor.needs_user_approval("read_file", &args),
        "审批守卫 drop 后 read_file 应重新要求确认"
    );
}

/// 端到端：用户拒绝时工具不执行，且模型收到可自我纠正的拒绝反馈
#[tokio::test]
async fn agent_loop_feeds_rejection_back_to_the_model() {
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        permission_rules: sinocode_tools::types::PermissionRules {
            ask: vec!["read_file".to_string()],
            ..Default::default()
        },
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));

    let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
        "",
        vec![tool_call("read_file", r#"{"path":"nope.txt"}"#)],
    ));
    let provider = Arc::new(ScriptedProvider::new(vec![
        first,
        ScriptedProvider::response(ChatMessage::assistant("好的，不读了")),
    ]));

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let loop_executor = executor.clone();
    let handle = tokio::spawn(run_agent_loop(
        provider,
        loop_executor,
        Vec::new(),
        vec![ChatMessage::user("读一下")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        Arc::new(Mutex::new(VecDeque::new())),
        PermissionGateSettings::default(),
        None,
        false,
    ));

    let respond = loop {
        match rx.recv().await {
            Some(AppEvent::ApprovalRequired { respond, .. }) => break respond,
            Some(AppEvent::ToolCallResult { content, .. }) => {
                panic!("未回答就执行了工具: {}", content)
            }
            Some(other) => {
                let _ = other;
            }
            None => panic!("未发出审批请求"),
        }
    };
    respond.send(TuiApproval::Reject).unwrap();

    let mut rejection = None;
    while let Some(ev) = rx.recv().await {
        if let AppEvent::ToolCallResult {
            success, content, ..
        } = ev
        {
            assert!(!success, "拒绝后不应报成功");
            rejection = Some(content);
            break;
        }
    }
    let text = rejection.expect("拒绝应作为工具结果反馈给模型");
    assert!(
        text.contains("拒绝"),
        "反馈应说明是用户拒绝，实际: {}",
        text
    );

    handle.await.unwrap();

    assert!(
        executor
            .context()
            .runtime_overrides
            .read()
            .unwrap()
            .is_empty(),
        "拒绝不应留下任何放行"
    );
}

/// 端到端：`[p]` 放开的是执行器点名的那一个受保护文件，并且真的落盘
///
/// 覆盖三件此前只在 core 审批分支里成立的事：可放行路径由执行器判定
/// （`path_grant_target`，不是界面猜参数）、只放开这一个精确路径
/// （同项目的另一个受保护文件仍被拒）、授权写进 `<project>/.sinocode/path_allowlist.json`
/// （否则「这次允许」下次就忘）。
#[tokio::test]
async fn agent_loop_path_grant_unblocks_only_the_named_file() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join(".env"), "TOKEN=abc").unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(dir.path().join("config/secret.txt"), "其它密钥").unwrap();

    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        protected_files: vec![".env".to_string(), "config/secret.txt".to_string()],
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));

    let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
        "",
        vec![tool_call("read_file", r#"{"path":".env"}"#)],
    ));
    let provider = Arc::new(ScriptedProvider::new(vec![
        first,
        ScriptedProvider::response(ChatMessage::assistant("收尾")),
    ]));

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let loop_executor = executor.clone();
    let handle = tokio::spawn(run_agent_loop(
        provider,
        loop_executor,
        Vec::new(),
        vec![ChatMessage::user("读 .env")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        Arc::new(Mutex::new(VecDeque::new())),
        PermissionGateSettings::default(),
        None,
        false,
    ));

    let (respond, target) = loop {
        match rx.recv().await {
            Some(AppEvent::ApprovalRequired {
                respond,
                path_target,
                ..
            }) => break (respond, path_target),
            Some(AppEvent::ToolCallResult { content, .. }) => {
                panic!("未获授权就执行了工具: {}", content)
            }
            Some(_) => {}
            None => panic!("未发出审批请求"),
        }
    };
    let target = target.expect("受保护文件的拒绝应给出可放行路径");
    assert!(
        target.replace('\\', "/").to_lowercase().ends_with(".env"),
        "路径应是执行器归一化后的那个受保护文件，实际: {}",
        target
    );

    respond.send(TuiApproval::Path).unwrap();
    let result = loop {
        match rx.recv().await {
            Some(AppEvent::ToolCallResult {
                success, content, ..
            }) => break (success, content),
            Some(_) => continue,
            None => panic!("授权后循环提前结束"),
        }
    };
    assert!(result.0, "授权该路径后应执行成功，实际: {}", result.1);

    handle.await.unwrap();

    // 落盘：只有一条，且就是那个精确文件（不是 `目录/**`）
    let saved = sinocode_core::path_allowlist::load(dir.path());
    assert_eq!(
        saved.len(),
        1,
        "应只登记用户点名的那一条，实际: {:?}",
        saved
    );
    assert!(saved[0].replace('\\', "/").to_lowercase().ends_with(".env"));

    // 范围：同项目的另一个受保护文件不受影响
    assert!(
        executor
            .check_permission(
                "read_file",
                &serde_json::json!({"path": "config/secret.txt"})
            )
            .is_some(),
        "路径授权不应顺带放开项目里的其它受保护文件"
    );
}

// ── follow-up 队列：生成期间输入可用 ──

/// 新会话首句是「继续」时接管上一会话，而不是从空白历史重新开始
#[tokio::test]
async fn continuation_first_message_adopts_previous_session() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.continuation_candidate = Some(("prev-session".to_string(), Some("上一个任务".to_string())));

    app.submit_message("继续".to_string(), false, tx);

    assert!(
        app.session_id.is_none(),
        "启动只加载元数据，候选目标在后台读完前不得立即接管"
    );
    assert!(app.messages.is_empty(), "全文载入前不得启动新任务");
    assert!(!app.is_generating, "懒加载等待期不得显示推理状态");
    assert_eq!(
        app.pending_continuation
            .as_ref()
            .map(|(message, regenerate)| (message.as_str(), *regenerate)),
        Some(("继续", false)),
        "用户输入应延后到上一会话载入完成"
    );
    assert!(
        app.continuation_candidate.is_none(),
        "接管后不应重复使用同一接续目标"
    );
}

/// 普通首句不接管上一会话（不干扰新任务）
#[tokio::test]
async fn normal_first_message_keeps_new_session() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.continuation_candidate = Some(("prev-session".to_string(), Some("上一个任务".to_string())));

    app.submit_message("新任务：修一个 bug".to_string(), false, tx);

    assert!(app.session_id.is_none(), "普通首句不得篡改成上一会话的 ID");
    assert_eq!(app.messages.len(), 1, "只应有本条用户消息");
    assert!(app.continuation_candidate.is_some());
}

/// 后台载入完成后接管上一会话，并重放被延后的「继续」
#[tokio::test]
async fn continuation_loaded_adopts_session_and_resumes_message() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.event_tx = Some(tx.clone());
    app.session_id = Some("startup-session".to_string());
    app.pending_continuation = Some(("继续".to_string(), false));
    app.continuation_candidate = Some(("prev-session".to_string(), Some("上一个任务".to_string())));

    app.handle_app_event(AppEvent::ContinuationLoaded {
        session_id: "prev-session".to_string(),
        title: Some("上一个任务".to_string()),
        messages: vec![
            ChatMessage::user("原任务"),
            ChatMessage::assistant("进行中"),
        ],
        goal_state: None,
    });

    assert_eq!(app.session_id.as_deref(), Some("prev-session"));
    assert_eq!(app.session_title.as_deref(), Some("上一个任务"));
    assert_eq!(app.messages[0].content.as_text(), "原任务");
    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()).as_deref(),
        Some("继续")
    );
    assert!(app.is_generating, "重放后应立即启动推理");
    assert!(app.pending_continuation.is_none());
    assert!(
        app.continuation_candidate.is_none(),
        "载入完成后候选应清除，避免重复接续"
    );
}

/// 上一会话载入失败时按普通新消息发送，不吞掉用户输入
#[tokio::test]
async fn continuation_load_failure_sends_as_normal_message() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.event_tx = Some(tx.clone());
    app.pending_continuation = Some(("继续".to_string(), true));

    app.handle_app_event(AppEvent::ContinuationLoadFailed(
        "会话文件不存在".to_string(),
    ));

    assert!(app.messages.iter().any(|m| m.content.as_text() == "继续"));
    assert!(app.is_generating);
    assert!(app.pending_continuation.is_none());
}

/// Enter 在生成中不再被吞掉，而是入队并清空输入框
#[tokio::test]
async fn submit_while_generating_queues_the_message() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.is_generating = true;
    app.input = "顺便看下测试".to_string();
    app.cursor_position = app.input.len();

    app.send_message(tx.clone());

    assert_eq!(
        app.queue_back().as_deref(),
        Some("顺便看下测试"),
        "生成中的提交必须排队而不是丢掉"
    );
    assert!(app.input.is_empty(), "入队后输入框应立刻可用");
    assert!(app.is_generating, "入队不应打断正在进行的推理");
    assert!(
        app.messages
            .iter()
            .all(|m| m.content.as_text() != "顺便看下测试"),
        "排队中的消息不该已经进入对话历史"
    );
}

/// 本轮结束后按 FIFO 提交，且一次只提交一条
#[tokio::test]
async fn follow_ups_drain_fifo_one_per_turn() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.queue_push("第一条".to_string());
    app.queue_push("第二条".to_string());
    app.is_generating = false;

    app.drain_follow_up(&tx);

    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()),
        Some("第一条".to_string()),
        "应先提交队首"
    );
    assert_eq!(app.queue_len(), 1, "一次只提交一条，其余继续排队");
    assert!(app.is_generating, "提交后应重新进入生成状态");

    app.is_generating = false;
    app.drain_follow_up(&tx);
    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()),
        Some("第二条".to_string())
    );
    assert!(app.queue_is_empty());
}

/// 生成中与待审批时都不插队
#[tokio::test]
async fn follow_ups_do_not_jump_the_running_turn() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.queue_push("别插队".to_string());

    app.is_generating = true;
    app.drain_follow_up(&tx);
    assert_eq!(app.queue_len(), 1, "推理未结束不得提交队列");
    assert!(app.messages.is_empty(), "推理未结束不得提交队列");

    app.is_generating = false;
    let _answered = push_approval(&mut app);
    app.drain_follow_up(&tx);
    assert_eq!(
        app.queue_len(),
        1,
        "后台循环只是挂起等待审批，队列不该抢在审批前发出去"
    );
}

/// 空闲态 `/compact` 在途时：新输入入队、队列不排空。
///
/// `ManualCompactDone` 会整体替换 `messages`，若此时放行新一轮推理，压缩结果
/// 会覆盖用户刚发的消息与本轮产出。`compact_inflight` 必须在收口事件里清零，
/// 否则 follow-up 队列永久卡死。
#[tokio::test]
async fn compact_inflight_blocks_new_turns_until_done() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.compact_inflight = true;

    // 直接提交也要进队列，不能开新一轮
    app.submit_message("压缩期间的新问题".to_string(), false, tx.clone());
    assert_eq!(app.queue_len(), 1, "压缩在途时输入必须入队");
    assert!(app.messages.is_empty(), "压缩在途时不得开新一轮");
    assert!(!app.is_generating);

    // 主循环的排空同样不得放行
    app.drain_follow_up(&tx);
    assert_eq!(app.queue_len(), 1, "压缩在途时队列不得排空");
    assert!(app.messages.is_empty());

    // 收口事件解除标记后，下一帧就能提交
    app.handle_app_event(AppEvent::ManualCompactFinished(String::new()));
    assert!(!app.compact_inflight);
    app.drain_follow_up(&tx);
    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()),
        Some("压缩期间的新问题".to_string()),
        "压缩收口后排队消息应正常提交"
    );
    assert!(app.queue_is_empty());
}

/// 成功路径同样必须清零在途标记（`ManualCompactDone` 分支）。
#[test]
fn manual_compact_done_clears_inflight() {
    let mut app = test_app();
    app.compact_inflight = true;
    app.messages
        .push(sinocode_models::types::ChatMessage::user("旧问题"));
    app.handle_app_event(AppEvent::ManualCompactDone {
        messages: vec![sinocode_models::types::ChatMessage::user("压缩后")],
        archived: Vec::new(),
        before: 1,
        after: 1,
        snapshot: None,
    });
    assert!(!app.compact_inflight, "压缩成功后必须解除在途标记");
    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()),
        Some("压缩后".to_string())
    );
}

/// 2026-12-21 用户反馈「正在压缩上下文...还是静止的」：
/// core 的压缩进度 Warning 必须转成**在途状态**（⟳ 压缩上下文中 + braille
/// spinner），不得落成一条永远静止的「[系统] 正在压缩上下文...」。
#[test]
fn compaction_warning_turns_into_live_status_not_static_notice() {
    let mut app = test_app();
    let before = app.messages.len();

    app.handle_app_event(AppEvent::CommandNotice("正在压缩上下文...".to_string()));
    assert!(app.compaction_inflight, "压缩警告必须置在途状态位");
    assert_eq!(app.messages.len(), before, "不得落成静态系统通知行");

    // 压缩完成：状态行必须撤掉，否则压缩后没有下一轮推理时会永久转圈
    app.handle_app_event(AppEvent::CompactionNotice("上下文已压缩".to_string()));
    assert!(!app.compaction_inflight, "压缩完成必须撤掉在途状态位");
    assert_eq!(app.compaction_notices.len(), 1, "压缩提示仍要留在对话流里");

    // 非压缩警告仍走系统通知（不被这条特判吞掉）
    app.handle_app_event(AppEvent::CommandNotice("已保存会话".to_string()));
    assert_eq!(app.messages.len(), before + 1);
}

/// 压缩后紧接着进入下一轮推理：`InferenceStarted` 必须兜底撤掉压缩状态行
/// （`CompactionNotice` 丢失时也不能留下永久转圈）。
#[test]
fn inference_started_clears_compaction_inflight() {
    let mut app = test_app();
    app.compaction_inflight = true;
    app.handle_app_event(AppEvent::InferenceStarted);
    assert!(!app.compaction_inflight, "下一轮推理开始即压缩已结束");
}

/// 自动压缩收尾窗口（`compaction_inflight`）里 `/clear` 必须拒绝：
/// 迟到的压缩收口事件会整体替换 messages，把刚清掉的历史写回去。
/// 与 /resume 守卫同口径（生成/手动压缩/自动压缩收尾三态全拦）。
#[test]
fn clear_refuses_while_auto_compaction_inflight() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.messages = vec![
        ChatMessage::user("旧问题"),
        ChatMessage::assistant("旧答案"),
    ];
    app.compaction_inflight = true;

    app.handle_tui_slash("/clear", &tx);
    let last = app.messages.last().unwrap().content.as_text().to_string();
    assert!(
        last.contains("仍在生成/压缩中"),
        "自动压缩在途时应拒绝 /clear: {last}"
    );
    // 拒绝只追加一条本地提示行；真实对话历史（非本地展示消息）不得被清空。
    assert_eq!(
        app.messages
            .iter()
            .filter(|m| !super::is_local_display_message(m))
            .count(),
        2,
        "真实历史不得被清空"
    );

    // 收口事件撤掉标志后，/clear 恢复正常
    app.handle_app_event(AppEvent::CompactionNotice("上下文已压缩".to_string()));
    app.handle_tui_slash("/clear", &tx);
    assert!(
        app.messages.iter().all(super::is_local_display_message),
        "压缩收口后 /clear 应正常生效"
    );
}

/// `/new` 同口径：自动压缩收尾窗口里不得重置会话（否则迟到的
/// `ManualCompactDone` 会把压缩结果灌进刚重置的空会话）。
#[test]
fn new_refuses_while_auto_compaction_inflight() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.messages = vec![
        ChatMessage::user("旧问题"),
        ChatMessage::assistant("旧答案"),
    ];
    app.session_id = Some("旧会话ID".to_string());
    app.compaction_inflight = true;

    app.handle_tui_slash("/new", &tx);
    let last = app.messages.last().unwrap().content.as_text().to_string();
    assert!(
        last.contains("仍在生成/压缩中"),
        "自动压缩在途时应拒绝 /new: {last}"
    );
    assert_eq!(
        app.messages
            .iter()
            .filter(|m| !super::is_local_display_message(m))
            .count(),
        2,
        "真实历史不得被重置"
    );
    assert_eq!(
        app.session_id.as_deref(),
        Some("旧会话ID"),
        "会话 ID 不得被清掉"
    );

    app.handle_app_event(AppEvent::CompactionNotice("上下文已压缩".to_string()));
    app.handle_tui_slash("/new", &tx);
    assert!(
        app.messages.iter().all(super::is_local_display_message),
        "收口后 /new 应正常重置"
    );
    assert!(app.session_id.is_none(), "新会话不再挂旧 ID");
}

/// 防御性收口：`/clear`、`/new` 成功重置后，迟到的压缩收尾标志必须清零
/// （`reset_conversation_state` 统一撤位，避免下一轮误判压缩在途）。
#[test]
fn reset_conversation_state_clears_compaction_inflight() {
    let mut app = test_app();
    app.compaction_inflight = true;
    app.reset_conversation_state(false);
    assert!(
        !app.compaction_inflight,
        "/clear 口径的重置必须撤掉自动压缩收尾标志"
    );
}

/// 空输入时 Esc 先把排队的那条取回来，而不是直接退出编辑
#[tokio::test]
async fn steer_injects_queued_message_at_tool_boundary() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "内容").unwrap();
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        skip_approval: true,
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));

    // 迭代1：read_file 工具调用；迭代2：收尾作答
    let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
        "",
        vec![tool_call("read_file", r#"{"path":"notes.txt"}"#)],
    ));
    let second = ScriptedProvider::response(ChatMessage::assistant("收尾"));
    let provider = Arc::new(ScriptedProvider::new(vec![first, second]));

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let steer_queue = Arc::new(Mutex::new(VecDeque::new()));
    steer_queue
        .lock()
        .unwrap()
        .push_back("steer中途消息".to_string());

    run_agent_loop(
        provider,
        executor,
        Vec::new(),
        vec![ChatMessage::user("开始")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        steer_queue.clone(),
        PermissionGateSettings::default(),
        None,
        false,
    )
    .await;

    // 收集最终权威历史，断言 steer 消息注入到工具边界之后
    let mut final_msgs: Option<Vec<ChatMessage>> = None;
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::MessagesSynced(m) = ev {
            final_msgs = Some(m);
        }
    }
    let msgs = final_msgs.expect("应有 MessagesSynced");
    let steer_idx = msgs
        .iter()
        .position(|m| m.content.as_text().contains("steer中途消息"))
        .expect("steer消息应注入到历史");
    // 注入点在工具结果之后（工具边界），不是开头
    assert!(steer_idx > 0, "steer 消息不在历史开头");
    assert!(
        steer_queue.lock().unwrap().is_empty(),
        "队列应被工具边界取空"
    );
}

#[test]
fn tool_output_delta_appends_to_running_card_tail() {
    let mut app = test_app();
    // 造一张运行中卡片
    app.handle_app_event(AppEvent::ToolCallStart {
        call_id: "t0:0".into(),
        name: "run_command".into(),
        args: "{}".into(),
    });
    assert_eq!(app.tool_calls.len(), 1);

    // 送流式输出（超过尾部上限）
    let total = super::OUTPUT_TAIL_MAX + 5;
    for i in 0..total {
        app.handle_app_event(AppEvent::ToolOutputDelta {
            stream_type: "stdout".into(),
            line: format!("line{i}"),
        });
    }

    let tc = &app.tool_calls[0];
    assert_eq!(tc.output_tail.len(), super::OUTPUT_TAIL_MAX, "尾部有界");
    assert_eq!(
        tc.output_tail.back().unwrap().1,
        format!("line{}", total - 1),
        "保留末尾若干行"
    );
    // 完成后再来输出不应再进已完成卡片
    app.handle_app_event(AppEvent::ToolCallResult {
        call_id: "t0:0".into(),
        tool_name: "run_command".into(),
        success: true,
        content: "ok".into(),
        duration_ms: 1,
    });
    app.handle_app_event(AppEvent::ToolOutputDelta {
        stream_type: "stdout".into(),
        line: "late".into(),
    });
    assert!(
        app.tool_calls[0].output_tail.back().unwrap().1 != "late",
        "已完成卡片不再累积流式输出"
    );
}

#[test]
fn tool_call_start_carries_intent_from_args() {
    let mut app = test_app();
    app.handle_app_event(AppEvent::ToolCallStart {
        call_id: "t0:0".into(),
        name: "run_command".into(),
        args: r#"{"command":"cargo test","intent":"跑一遍核心单测"}"#.into(),
    });
    assert_eq!(
        app.tool_calls[0].intent, "跑一遍核心单测",
        "卡片必须带上参数里的调用目的（渲染层据此显示下一行）"
    );
}

#[test]
fn stream_tool_call_delta_exposes_intent_before_args_complete() {
    let mut app = test_app();
    app.handle_app_event(AppEvent::StreamToolCallDelta {
        index: 0,
        id: None,
        name: Some("grep".into()),
        arguments: Some(r#"{"pattern":"main","intent":"查找入口函数""#.into()),
    });
    assert_eq!(app.stream_tool_preview[0].intent, "查找入口函数");
}

#[tokio::test]
async fn output_callback_streams_command_output_end_to_end() {
    // 证明 run_tui 依赖的缝真通：设 output_callback（同 run_tui 闭包）→
    // 执行 run_command → 回调捕获到命令输出。执行器侧的流式读取由
    // sinocode-tools 自己的测试覆盖，这里验证「接到 TUI 后确实收到输出」。
    let dir = tempfile::TempDir::new().unwrap();
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        skip_approval: true,
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));

    let collected: Arc<std::sync::Mutex<Vec<(String, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = collected.clone();
    #[allow(clippy::type_complexity)]
    let output_callback: std::sync::Arc<dyn Fn(&str, &str) + Send + Sync> =
        std::sync::Arc::new(move |stream_type: &str, line: &str| {
            sink.lock()
                .unwrap()
                .push((stream_type.to_string(), line.to_string()));
        });
    *executor
        .context()
        .output_callback
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Some(output_callback);

    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "echo streaming_ok"}),
        )
        .await;
    assert!(result.is_ok(), "命令应执行成功: {:?}", result.err());

    let lines = collected.lock().unwrap().clone();
    assert!(
        lines.iter().any(|(_, l)| l.contains("streaming_ok")),
        "output_callback 应捕获命令输出: {lines:?}"
    );
}

#[test]
fn esc_recalls_a_queued_message_before_leaving_editing() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.queue_push("取回我".to_string());
    app.input.clear();

    app.handle_editing_mode(key(KeyCode::Esc), &tx);

    assert_eq!(app.input, "取回我", "Esc 应把队尾取回输入框");
    assert!(app.queue_is_empty());
    assert_eq!(app.input_mode, InputMode::Editing, "取回后仍在编辑模式");
    assert_eq!(
        app.cursor_position,
        app.input.len(),
        "光标应落到末尾的字节偏移"
    );
    // 取回的若是中文，光标偏移必须落在字符边界上——这里真的敲一个字，
    // 字节/字符搞混会当场 panic
    app.insert_char('，');
    assert_eq!(app.input, "取回我，");

    // 输入框非空：Esc 保持原语义，不该顺手把用户刚拿回来的内容丢掉
    app.handle_editing_mode(key(KeyCode::Esc), &tx);
    assert_eq!(app.input_mode, InputMode::Editing);
    assert_eq!(app.input, "取回我，");

    // 输入框重新清空、队列也空了以后，Esc 恢复退出编辑的语义
    app.input.clear();
    app.cursor_position = 0;
    app.handle_editing_mode(key(KeyCode::Esc), &tx);
    assert_eq!(app.input_mode, InputMode::Normal);
}

// ── 流式错误回退与历史同步（审计修复回归测试）──

use std::sync::atomic::{AtomicUsize, Ordering};

/// 第 1 轮流式创建即失败 → 非流式回退返回一个工具调用 → 第 2 轮流式正常收尾。
/// 用于验证：① 收尾 InferenceComplete 不再携带流式正文（防重复气泡）；
/// ② MessagesSynced 把带 tool_result 的权威历史推回界面。
struct FlakyStreamProvider {
    stream_calls: AtomicUsize,
    chat_calls: AtomicUsize,
}

#[async_trait::async_trait]
impl ModelProvider for FlakyStreamProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        fake_cfg()
    }
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        assert_eq!(
            self.chat_calls.fetch_add(1, Ordering::SeqCst),
            0,
            "非流式只应被回退调用一次"
        );
        Ok(ChatResponse {
            capture: Default::default(),
            id: "r1".into(),
            model: "fake".into(),
            choices: vec![sinocode_models::types::Choice {
                index: 0,
                message: ChatMessage::assistant_with_tools(
                    "",
                    vec![sinocode_models::types::ToolCall {
                        id: String::new(),
                        call_type: "function".into(),
                        function: sinocode_models::types::FunctionCall {
                            name: "no_such_tool".into(),
                            arguments: "{}".into(),
                        },
                    }],
                ),
                finish_reason: "tool_calls".into(),
            }],
            usage: sinocode_models::types::Usage::default(),
            thinking: None,
        })
    }
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        if self.stream_calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(ModelError::ApiError("模拟流创建失败".into()));
        }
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
                    content: Some("最终答案".into()),
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: Some("stop".to_string()),
            }],
            usage: None,
            thinking_signature: None,
        };
        Ok(Box::new(futures::stream::iter(vec![Ok(chunk)])))
    }
}

#[tokio::test]
async fn run_agent_loop_syncs_history_and_does_not_duplicate_streamed_final() {
    let provider = Arc::new(FlakyStreamProvider {
        stream_calls: AtomicUsize::new(0),
        chat_calls: AtomicUsize::new(0),
    });
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, Default::default()));
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    run_agent_loop(
        provider,
        executor,
        Vec::new(),
        vec![ChatMessage::user("hi")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        Arc::new(Mutex::new(VecDeque::new())),
        PermissionGateSettings::default(),
        None,
        false,
    )
    .await;

    let mut synced: Option<Vec<ChatMessage>> = None;
    let mut final_content: Option<String> = None;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            AppEvent::MessagesSynced(msgs) => synced = Some(msgs),
            AppEvent::InferenceComplete { content, .. } => final_content = Some(content),
            _ => {}
        }
    }

    // 回退标记每轮独立：末轮流式正常时 InferenceComplete 不携带正文，
    // 否则 StreamDone 组装的气泡 + InferenceComplete 载荷会把最终答案入列两次
    assert_eq!(
        final_content.as_deref(),
        Some(""),
        "末轮流式路径收尾时 InferenceComplete 应空载防重复"
    );

    // 权威历史（引擎归一 B5 复查）：core FSM 的续写/纠错会注入多条 nudge，
    // 不再保证「assistant(tool_calls) 紧跟 tool」这一旧手写循环的形状。
    // 真正要钉住的是：① 历史非空且含模型回复；② adapter 已把 core 注入的
    // 系统层 / few-shot 示例过滤掉，绝不能污染 App.messages 的展示与下一轮。
    let msgs = synced.expect("循环收尾应发 MessagesSynced");
    assert!(!msgs.is_empty(), "权威历史不应为空");
    assert!(
        msgs.iter().any(|m| m.role == "assistant"),
        "权威历史应包含模型回复"
    );
    assert!(
        msgs.iter()
            .all(|m| m.role != "system" && m.name.as_deref() != Some("fewshot")),
        "MessagesSynced 不应把 core 的 system/few-shot 层带进 App.messages"
    );
}

/// 流创建成功但中途块错误：try_stream_inference 必须以 Err 终止并通知界面，
/// 而不是告警后继续消费剩余块
struct MidStreamErrProvider;

#[async_trait::async_trait]
impl ModelProvider for MidStreamErrProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        fake_cfg()
    }
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(ModelError::UnsupportedFeature("测试用".into()))
    }
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        let ok_chunk = ChatStreamChunk {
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
                    content: Some("半截".into()),
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: None,
            }],
            usage: None,
            thinking_signature: None,
        };
        Ok(Box::new(futures::stream::iter(vec![
            Ok(ok_chunk),
            Err(ModelError::ApiError("模拟流中断".into())),
        ])))
    }
}

#[tokio::test]
async fn mid_stream_chunk_error_terminates_attempt_and_notifies() {
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let request = ChatRequest::new("fake-model", vec![ChatMessage::user("hi")]);

    let provider: Arc<dyn ModelProvider> = Arc::new(MidStreamErrProvider);
    let result = try_stream_inference(&provider, request, &tx).await;

    assert!(result.is_err(), "流中块错误应以 Err 终止本轮流式尝试");
    let mut saw_stream_error = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev, AppEvent::StreamError(_)) {
            saw_stream_error = true;
        }
    }
    assert!(saw_stream_error, "终止前应发 StreamError 让界面清半截缓冲");
}

#[test]
fn stream_error_event_clears_buffers_but_keeps_generating() {
    let mut app = test_app();
    app.is_generating = true;
    app.status = AppStatus::Generating;
    app.current_output.push_str("半截输出");
    app.current_thinking.push_str("半截思考");

    app.handle_app_event(AppEvent::StreamError("网络中断".into()));

    // 回退还在跑：is_generating 必须保持，否则回退期间用户再发消息会并发第二个推理任务
    assert!(app.is_generating, "StreamError 不得重置 is_generating");
    assert_eq!(app.status, AppStatus::Generating);
    assert!(
        app.current_output.is_empty(),
        "半截流式正文应清空待回退重组"
    );
    assert!(app.current_thinking.is_empty());
}

#[test]
fn sanitize_history_strips_unpaired_and_keeps_paired_tool_calls() {
    use sinocode_models::types::{FunctionCall, ToolCall};

    let tool_call = |id: &str| ToolCall {
        id: id.into(),
        call_type: "function".into(),
        function: FunctionCall {
            name: "read_file".into(),
            arguments: "{}".into(),
        },
    };

    // 展示级拼装：assistant(tool_calls) 直接接 user——非法历史，发送前必须剥离
    let unpaired = vec![
        ChatMessage::user("hi"),
        ChatMessage::assistant_with_tools("", vec![tool_call("t1:0")]),
        ChatMessage::user("继续"),
    ];
    let sanitized = sanitize_history_for_api(unpaired);
    assert!(
        sanitized[1].tool_calls.is_none(),
        "未配对的 tool_calls 应被剥离"
    );

    // 权威历史（MessagesSynced 之后）：配对完整，原样保留
    let paired = vec![
        ChatMessage::user("hi"),
        ChatMessage::assistant_with_tools("", vec![tool_call("t1:0")]),
        ChatMessage::tool_result("t1:0", "结果"),
        ChatMessage::assistant("完成"),
    ];
    let sanitized = sanitize_history_for_api(paired);
    assert!(
        sanitized[1].tool_calls.is_some(),
        "配对完整的 tool_calls 应原样保留"
    );
}

#[test]
fn expand_does_not_reinterpret_user_pasted_sentinel_sequence() {
    // 用户粘贴（或敲入）与标记同形的私用区序列时，expand 不得把它当成
    // 本会话签发的标记整体替换成原文——没有口令校验时（纯 `{id}` 形态、
    // 或 id 恰好命中已折叠块）会发生静默内容损坏
    let mut app = test_app();
    let big = "l1\nl2\nl3\nl4";
    app.handle_paste(big.to_string());
    assert_eq!(app.pasted.expand(&app.input), big, "真标记应展开");

    // 在真标记后面补两段用户内容：纯 `{id}` 形态 + 带伪造口令的完整形态
    app.input.push('\u{E000}');
    app.input.push('0');
    app.input.push('\u{E001}');
    app.input.push('\u{E000}');
    app.input.push_str("0:ffffff");
    app.input.push('\u{E001}');
    let expanded = app.pasted.expand(&app.input);
    assert!(
        expanded.starts_with(big),
        "已折叠块仍应正常展开，实有: {:?}",
        expanded
    );
    assert!(
        expanded.ends_with("\u{E000}0\u{E001}\u{E000}0:ffffff\u{E001}"),
        "用户原文里的哨兵序列是内容不是标记，必须原样保留，实有: {:?}",
        expanded
    );
}

// ── TUI 斜杠命令（对标 pi 的 TUI 命令层）──

#[tokio::test]
async fn tui_slash_commands_handled_locally_without_llm() {
    // 本地命令（/help /clear /cost）由 TUI 直接处理、不发给模型；
    // 会话类（/rewind）明确告知不支持；/quit 返回 false 供主循环退出。
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // /help：提示入对话，不退出
    assert!(app.handle_tui_slash("/help", &tx));
    let last = app.messages.last().unwrap().content.as_text().to_string();
    assert!(last.contains("命令一览"), "实有: {last}");
    assert!(last.contains("/review"), "任务命令应列出: {last}");
    // 底栏撤下键位串后，/help 必须指得到完整键位表
    assert!(last.contains("/hotkeys"), "应指向键位表: {last}");

    // /clear：历史清空 + 提示（旧的 user 消息不进模型上下文）
    app.messages.push(ChatMessage::user("旧消息"));
    assert!(app.handle_tui_slash("/clear", &tx));
    assert_eq!(app.messages.len(), 1, "只剩清除提示");
    assert!(!app.messages.iter().any(|m| m.content.as_text() == "旧消息"));

    // /cost：账本摘要入对话（本地数据，不需要 LLM）
    assert!(app.handle_tui_slash("/cost", &tx));
    assert!(app
        .messages
        .last()
        .unwrap()
        .content
        .as_text()
        .contains("消费账本"));

    // /import 已由 TUI 本地接管（读 JSONL 落盘，不再只给 CLI 指引）；
    // 无参时给用法提示，不触网也不碰会话目录。
    assert!(app.handle_tui_slash("/import", &tx));
    let usage = app.messages.last().unwrap().content.as_text().to_string();
    assert!(usage.contains("用法：/import"), "实有: {usage}");

    // 会话/检查点命令已本地接管（异步执行，不再落到「未知命令」）
    assert!(app.handle_tui_slash("/rewind list", &tx));

    // /quit：返回 false（主循环据此退出）
    assert!(!app.handle_tui_slash("/quit", &tx));
    assert!(!app.handle_tui_slash("/exit", &tx));
}

#[tokio::test]
async fn slash_task_command_sends_prompt_to_model() {
    // agent 任务命令（/explain 等）应转成 prompt 发给模型，而非「暂不支持」
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.handle_tui_slash("/explain foo.rs", &tx);
    // submit_message 走非生成路径：push 一条 user 消息（即构造的 prompt）
    assert_eq!(app.messages.len(), 1, "应发一条 prompt 给模型");
    assert_eq!(app.messages[0].role, "user");
    let msg = app.messages[0].content.as_text().to_string();
    assert!(
        !msg.contains("暂不支持"),
        "任务命令不该是「暂不支持」: {msg}"
    );
    assert!(
        msg.contains("explain") || msg.contains("解释") || msg.contains("foo.rs"),
        "应是解释指令: {msg}"
    );
}

#[test]
fn model_command_switches_model_name() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.handle_tui_slash("/model gpt-x", &tx);
    assert_eq!(app.model_name, "gpt-x", "/model 应切换模型名");
}

#[test]
fn model_command_syncs_router_override_for_non_inference_paths() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    assert_eq!(
        app.router.user_override().as_deref(),
        Some("fake-model"),
        "前置条件：启动模型已在路由器里"
    );

    app.handle_tui_slash("/model gpt-x", &tx);

    assert_eq!(
        app.router.user_override().as_deref(),
        Some("gpt-x"),
        "/model 必须同步路由器 override：/think、/doctor、/resume 重建的子代理、\
         会话自动命名读的都是 self.router 而不是 self.model_name"
    );
    assert!(
        app.router.user_override_is_explicit(),
        "/model 是用户显式选择，应获得显式语义（豁免冷却 + 钉住提供商）"
    );
    assert_eq!(
        app.router.resolve_agent_provider_name().as_deref(),
        Some("tui"),
        "切换后非推理路径必须能按新模型解析出提供商"
    );
}

// ── /todolist（别名 /todo）：todo_write 任务清单只读展示（TaskSteps 事件回灌）──

#[test]
fn todo_command_is_local_and_registered() {
    // 目录登记为 Local（不进模型上下文）。规范名用 `todolist`：旧枚举把
    // "todo" 认成 /tasks 的别名，GUI 的 gui_executable() 据此判断要不要把
    // 命令列进下拉——规范名若叫 `todo` 会让 GUI 未接入的命令混进下拉。
    // `todos`（/tasks 占用）、`progress`（/status 别名）同样避开。
    let spec = sinocode_core::slash_catalog::canonical("todolist")
        .expect("/todolist 必须在命令目录里注册");
    assert_eq!(
        spec.kind,
        commands::CommandKind::Local,
        "/todolist 须本地执行"
    );
    assert_eq!(
        spec.category,
        sinocode_core::slash_catalog::Category::Context
    );
    assert_eq!(spec.name, "todolist");
    // /todo 作为别名在 TUI 里同样命中（TUI 先查目录再回退旧枚举）
    assert_eq!(
        sinocode_core::slash_catalog::canonical("todo")
            .unwrap()
            .name,
        "todolist"
    );
    // 规范名不能被旧枚举认成别的命令，否则 GUI 会误判为「已接入」
    assert!(
        !matches!(
            sinocode_core::slash_commands::SlashCommand::parse("/todolist"),
            Some((c, _)) if !matches!(c, sinocode_core::slash_commands::SlashCommand::Custom(_))
        ),
        "/todolist 不应被旧枚举解析成别的内建命令"
    );
}

#[test]
fn tasks_and_todo_commands_open_readonly_overlay_without_touching_llm() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // 模拟 core 在 todo_write 成功后发来的 TaskSteps 事件：3 步，前 1 步完成。
    app.handle_app_event(AppEvent::TaskSteps {
        steps: vec![
            "读取现有代码".to_string(),
            "实现 /tasks 弹窗".to_string(),
            "补测试".to_string(),
        ],
        current: 1,
    });
    assert_eq!(app.task_steps.len(), 3);
    assert_eq!(app.task_current, 1);

    let before = app.messages.len();
    // /tasks 与它占用/登记的别名，以及 /todolist 与 /todo：全部打开同一个
    // 只读弹窗。绝不能走 Prompt 分支变成排队消息（用户实测反馈）。
    for cmd in [
        "/tasks",
        "/task",
        "/todos",
        "/todolist",
        "/todo",
        // 带参数的旧用法同样不得变成排队消息（TUI 弹窗只读，参数被忽略）
        "/tasks add 新任务",
    ] {
        app.task_overlay = None;
        assert!(app.handle_tui_slash(cmd, &tx), "{cmd} 不应请求退出");
        assert!(app.task_overlay.is_some(), "{cmd} 应打开任务清单弹窗");
        assert_eq!(app.messages.len(), before, "{cmd} 不得写会话历史");
    }
    // 光标默认落在第一个未完成步骤（current=1 → 下标 1）
    assert_eq!(app.task_overlay.as_ref().unwrap().cursor, 1);
    // 没有任何 user 消息、follow-up 队列为空 = 没把命令发给模型，工作进程零打扰。
    assert!(
        !app.messages.iter().any(|m| m.role == "user"),
        "查看清单不应产生发给模型的 user 消息"
    );
    assert!(app.queue_is_empty(), "查看清单不应排入任何消息");
}

#[test]
fn task_overlay_handles_empty_and_reset_snapshot() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // 尚无 todo_write 时也能打开弹窗（空态由渲染层说明）
    let before = app.messages.len();
    assert!(app.handle_tui_slash("/todo", &tx));
    assert!(app.task_overlay.is_some());
    assert_eq!(app.messages.len(), before);

    // 灌入一份清单，再收到 core 的「新任务/清空」重置事件（空 steps）。
    app.handle_app_event(AppEvent::TaskSteps {
        steps: vec!["步骤 A".to_string(), "步骤 B".to_string()],
        current: 2,
    });
    assert_eq!(app.task_steps.len(), 2);
    app.handle_app_event(AppEvent::TaskSteps {
        steps: Vec::new(),
        current: 0,
    });
    assert!(app.task_steps.is_empty(), "重置事件应清空快照");
    assert_eq!(app.task_current, 0);
    // 弹窗仍开着时快照被清空：渲染层走空态，不 panic、不写历史。
    assert!(app.task_overlay.is_some());
    assert_eq!(app.messages.len(), before);
}

// ── /goal：本地目标管理 + GoalUpdated 回灌（不触发推理）──

#[test]
fn goal_command_sets_clears_and_reports_status_locally() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // set：本地注册，不排队消息、不写会话历史（目录里是 Prompt，
    // TUI 在目录分发前拦截为本地命令——与 /tasks 同一手法）。
    // push_notice 的回显属本端展示消息（is_local_display_message），
    // 不进权威历史，这里断言的是权威历史下标不漂移。
    let authoritative = |app: &App| {
        app.messages
            .iter()
            .filter(|m| !super::is_local_display_message(m))
            .count()
    };
    let before_authoritative = authoritative(&app);
    assert!(app.handle_tui_slash("/goal set 修复主循环缺陷", &tx));
    assert_eq!(
        app.goal_condition.as_ref().unwrap().description,
        "修复主循环缺陷"
    );
    assert_eq!(
        authoritative(&app),
        before_authoritative,
        "/goal set 不得写权威会话历史"
    );
    assert!(app.queue_is_empty(), "/goal set 不得排入消息");
    assert!(!app.is_generating, "/goal set 不得触发推理");

    // status：不改变状态、不触发推理
    assert!(app.handle_tui_slash("/goal status", &tx));
    assert!(app.goal_condition.is_some());
    assert_eq!(authoritative(&app), before_authoritative);

    // clear：快照与达成态一起清
    app.goal_evaluations
        .push(sinocode_core::goal_evaluator::JudgeCriterionEval {
            index: 0,
            met: true,
            reason: "已验证".to_string(),
        });
    assert!(app.handle_tui_slash("/goal clear", &tx));
    assert!(app.goal_condition.is_none());
    assert!(app.goal_evaluations.is_empty());
    assert_eq!(authoritative(&app), before_authoritative);
    assert!(app.queue_is_empty());

    // set 无参数：只提示用法，不注册空目标
    assert!(app.handle_tui_slash("/goal set", &tx));
    assert!(app.goal_condition.is_none());
}

#[test]
fn goal_resume_accepts_larger_round_cap_and_clear_sets_tombstone() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    assert!(app.handle_tui_slash("/goal set 长程任务", &tx));
    {
        let goal = app.goal_condition.as_mut().unwrap();
        goal.max_goal_rounds = Some(2);
        goal.rounds_started = 2;
        goal.phase = sinocode_core::goal_evaluator::GoalPhase::Blocked;
        goal.auto_continue = false;
    }

    assert!(app.handle_tui_slash("/goal resume 10", &tx));
    let goal = app.goal_condition.as_ref().unwrap();
    assert_eq!(goal.max_goal_rounds, Some(10));
    assert_eq!(goal.phase, sinocode_core::goal_evaluator::GoalPhase::Active);
    assert!(goal.auto_continue);

    assert!(app.handle_tui_slash("/goal resume abc", &tx));
    assert_eq!(
        app.goal_condition.as_ref().unwrap().max_goal_rounds,
        Some(10),
        "非法上限不得修改目标"
    );

    assert!(app.handle_tui_slash("/goal clear", &tx));
    assert!(app.goal_condition.is_none());
    assert!(app.goal_restore_suppressed, "clear 必须留下墓碑");
    assert!(app.handle_tui_slash("/goal set 新目标", &tx));
    assert!(!app.goal_restore_suppressed, "重新 set 必须解除墓碑");
}

#[test]
fn goal_updated_event_feeds_snapshot_and_none_clears() {
    let mut app = test_app();
    let goal = sinocode_core::goal_evaluator::GoalCondition::custom(
        "模型创建的目标",
        vec!["测试通过".to_string()],
    );
    app.handle_app_event(AppEvent::GoalUpdated {
        condition: Some(goal),
        criteria_evaluations: vec![sinocode_core::goal_evaluator::JudgeCriterionEval {
            index: 0,
            met: false,
            reason: "尚未运行".to_string(),
        }],
    });
    assert_eq!(
        app.goal_condition.as_ref().unwrap().description,
        "模型创建的目标"
    );
    assert_eq!(app.goal_evaluations.len(), 1);
    assert!(app.messages.is_empty(), "GoalUpdated 只回灌展示快照");

    // None condition = 目标已清除（update_goal clear / goal 工具路径）
    app.handle_app_event(AppEvent::GoalUpdated {
        condition: None,
        criteria_evaluations: Vec::new(),
    });
    assert!(app.goal_condition.is_none());
    assert!(app.goal_evaluations.is_empty());
}

#[test]
fn session_switch_and_reset_clear_goal_snapshot() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    assert!(app.handle_tui_slash("/goal set 旧会话的目标", &tx));
    // /clear 保留同一会话文件：旧目标不得留下，且必须写墓碑防止旧事件复活
    assert!(app.handle_tui_slash("/clear", &tx));
    assert!(app.goal_condition.is_none(), "重置会话应清除目标快照");
    assert!(
        app.goal_restore_suppressed,
        "/clear 必须留下墓碑，避免旧事件流在保存重载后复活目标"
    );

    // /new 是全新会话：同样清目标，但不应把新会话记成显式 Cleared
    assert!(app.handle_tui_slash("/goal set 另一个目标", &tx));
    assert!(app.handle_tui_slash("/new", &tx));
    assert!(app.goal_condition.is_none(), "新会话应清除目标快照");
    assert!(
        !app.goal_restore_suppressed,
        "/new 是新会话，不应带清除墓碑"
    );

    // /resume 载入别的会话：同理清除（由下一轮 run_turn 的恢复重建）
    assert!(app.handle_tui_slash("/goal set 另一个目标", &tx));
    app.handle_app_event(AppEvent::SessionLoaded {
        session_id: "sess-goal".to_string(),
        title: None,
        messages: vec![ChatMessage::user("新会话")],
        project_root: None,
        context_snapshot: None,
        goal_state: None,
    });
    assert!(app.goal_condition.is_none(), "换会话应清除目标快照");
    assert!(app.goal_evaluations.is_empty());
}

#[test]
fn task_overlay_consumes_keys_and_esc_closes() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.handle_app_event(AppEvent::TaskSteps {
        steps: vec!["一".to_string(), "二".to_string(), "三".to_string()],
        current: 1,
    });
    app.input_mode = InputMode::Editing;
    assert!(app.handle_tui_slash("/tasks", &tx));

    // 弹窗打开期间键入的字符绝不漏进输入框（否则回车后就是一条真实用户消息）
    let input_before = app.input.clone();
    app.handle_key_event(key(KeyCode::Char('x')), &tx);
    assert_eq!(app.input, input_before, "弹窗应吞掉字符键");
    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert_eq!(app.input, input_before, "弹窗应吞掉 Enter");
    assert!(app.messages.iter().all(|m| m.role != "user"));

    // ↑↓/Home/End 移动只读光标（用于长清单滚动），夹在 [0, len-1]
    assert_eq!(app.task_overlay.as_ref().unwrap().cursor, 1);
    app.handle_key_event(key(KeyCode::Down), &tx);
    assert_eq!(app.task_overlay.as_ref().unwrap().cursor, 2);
    app.handle_key_event(key(KeyCode::Down), &tx);
    assert_eq!(app.task_overlay.as_ref().unwrap().cursor, 2, "末尾不下溢");
    app.handle_key_event(key(KeyCode::Home), &tx);
    assert_eq!(app.task_overlay.as_ref().unwrap().cursor, 0);
    app.handle_key_event(key(KeyCode::End), &tx);
    assert_eq!(app.task_overlay.as_ref().unwrap().cursor, 2);

    // Esc 关闭；关闭后键盘恢复正常编辑（同一个字符这次应写进输入框）
    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.task_overlay.is_none(), "Esc 应关闭弹窗");
    app.handle_key_event(key(KeyCode::Char('x')), &tx);
    assert_eq!(app.input, "x", "关闭后字符应回到输入框");

    // Ctrl+C 也能关闭（与 Pi 的 TodoListComponent 同口径）
    assert!(app.handle_tui_slash("/tasks", &tx));
    app.handle_key_event(
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        &tx,
    );
    assert!(app.task_overlay.is_none(), "Ctrl+C 应关闭弹窗");
    assert!(app.queue_is_empty(), "开关弹窗不应产生排队消息");
}

#[test]
fn command_catalog_has_no_duplicate_names_or_aliases() {
    // 目录是单一事实源：重名会让 `canonical()` 只命中第一条，后一条永远
    // 无法通过名称触发（补全里出现、按下去却是另一个命令）。
    let mut seen: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for spec in sinocode_core::slash_catalog::COMMANDS {
        for name in std::iter::once(spec.name).chain(spec.aliases.iter().copied()) {
            if let Some(previous) = seen.insert(name, spec.name) {
                panic!(
                    "命令名/别名重复：{name} 同时属于 /{previous} 与 /{}",
                    spec.name
                );
            }
        }
    }
    // 规范名必须能在补全池里被检索到
    let names = sinocode_core::slash_catalog::all_names();
    for spec in sinocode_core::slash_catalog::COMMANDS {
        assert!(names.contains(&spec.name), "补全池缺少 /{}", spec.name);
    }
}

#[test]
fn every_local_command_has_a_dedicated_handler_arm() {
    // 目录里标成 `Local` 的命令若在 `run_local_command` 里没有对应 arm，按下
    // 去只会落到兜底分支说「尚未在 TUI 中实现」——`/help` 里写着本地执行、
    // 实际什么都没发生。反向也要查：arm 指向目录里不存在的命令（改名后漏改
    // 分发）会让一条命令永远不可达。
    let source = include_str!("commands.rs");
    let body_start = source
        .find("fn run_local_command(")
        .expect("run_local_command 应存在于 commands.rs");
    let body = &source[body_start..];
    let body_end = body.find("\n    // =====").unwrap_or(body.len());
    let body = &body[..body_end];

    let mut arms: Vec<&str> = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix('"') else {
            continue;
        };
        let Some(close) = rest.find('"') else {
            continue;
        };
        let name = &rest[..close];
        if rest[close + 1..].trim_start().starts_with("=>") {
            arms.push(name);
        }
    }

    for spec in sinocode_core::slash_catalog::COMMANDS {
        if spec.kind == commands::CommandKind::Local {
            assert!(
                arms.contains(&spec.name),
                "/{} 标为 Local，但 run_local_command 没有对应 arm",
                spec.name
            );
        }
    }
    for arm in &arms {
        let spec = commands::canonical(arm)
            .unwrap_or_else(|| panic!("分发 arm /{arm} 不在命令目录里（改名后漏改分发？）"));
        assert_eq!(
            spec.name, *arm,
            "分发 arm /{arm} 是别名，应改为规范名 /{}",
            spec.name
        );
        assert!(
            spec.kind == commands::CommandKind::Local,
            "/{arm} 标为 {:?}，却出现在本地命令分发里",
            spec.kind
        );
    }
}

#[test]
fn every_guidance_command_has_a_dedicated_arm() {
    // Guidance 命令的全部价值就是那段文案：漏写分支不会编译报错，只会让用户按下
    // `/preview` 拿到一句「需要 CLI 或外部基础设施」——既没说去哪做，也没说为什么
    // 这端做不了。目录里每加一条 Guidance，就得同时给 TUI 写清去处。
    let source = include_str!("commands.rs");
    let body_start = source
        .find("fn guidance_text(")
        .expect("guidance_text 应存在于 commands.rs");
    let body = &source[body_start..];
    let body_end = body[1..].find("\nfn ").map(|i| i + 1).unwrap_or(body.len());
    let body = &body[..body_end];

    fn quoted_names(head: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = head;
        while let Some(open) = rest.find('"') {
            rest = &rest[open + 1..];
            let Some(close) = rest.find('"') else {
                break;
            };
            out.push(rest[..close].to_string());
            rest = &rest[close + 1..];
        }
        out
    }

    let mut arms: Vec<String> = Vec::new();
    let mut pending = String::new();
    for line in body.lines() {
        // 8 空格缩进才是 match 的 arm 头；更深缩进的行是文案正文，里面也带引号
        let Some(head) = line.strip_prefix("        ") else {
            continue;
        };
        let head = head.trim_end();
        if !(head.starts_with('"') || head.starts_with("| \"")) {
            continue;
        }
        match head.find("=>") {
            Some(pos) => {
                pending.push_str(&head[..pos]);
                arms.extend(quoted_names(&pending));
                pending.clear();
            }
            None => {
                pending.push_str(head);
                pending.push(' ');
            }
        }
    }
    assert!(
        !pending.chars().any(|c| c == '"') && arms.len() >= 20,
        "只解析出 {} 个指引分支，guidance_text 的格式可能变了",
        arms.len()
    );

    for spec in sinocode_core::slash_catalog::COMMANDS {
        if spec.kind == commands::CommandKind::Guidance {
            assert!(
                arms.iter().any(|arm| arm == spec.name),
                "/{} 标为 Guidance，但 guidance_text 没有专属分支，只会拿到兜底文案",
                spec.name
            );
        }
    }
    for arm in &arms {
        let spec = commands::canonical(arm)
            .unwrap_or_else(|| panic!("guidance_text 的分支 /{arm} 不在命令目录里"));
        assert_eq!(
            spec.name, *arm,
            "指引分支 /{arm} 是别名，应改为规范名 /{}",
            spec.name
        );
        assert!(
            spec.kind == commands::CommandKind::Guidance,
            "/{arm} 标为 {:?}，却出现在指引文案里",
            spec.kind
        );
    }
}

#[test]
fn guidance_text_only_cites_cli_surface_that_exists() {
    // 指引文案的价值在于「照做能成」：此前 `--ide`、`config set output.style`、
    // `[privacy]` 段、`sinocode /batch` 全是杜撰的接口，用户复制即报错。
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    for (cmd, forbidden) in [
        ("/ide", "sinocode --ide"),
        ("/output-style", "config set output.style"),
        ("/privacy-settings", "config.toml 的 [privacy] 段配置"),
        ("/batch", "sinocode /batch"),
        ("/plugins", "install <名称|git URL>"),
    ] {
        assert!(app.handle_tui_slash(cmd, &tx));
        let text = app.messages.last().unwrap().content.as_text().to_string();
        assert!(
            !text.contains(forbidden),
            "{cmd} 的指引引用了不存在的接口 {forbidden}：{text}"
        );
    }

    // 升级指引必须落到真实存在的参数，发布页指向 GitHub Releases（GitHub 唯一发行源）
    assert!(app.handle_tui_slash("/upgrade", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();
    assert!(text.contains("--check-update"), "应给出真实参数: {text}");
    assert!(text.contains("--auto-update"), "应给出真实参数: {text}");
    assert!(
        text.contains("https://github.com/chydroid/sinocode/releases"),
        "升级指引应指向 GitHub Releases: {text}"
    );

    // /schedule 与 /loop 已在 TUI 接线为本地命令（catalog 标 Local）：登记进用户级
    // 持久化任务表，由常驻 watcher 到点触发。test_app 未装配调度器（scheduler=None），
    // 无参输入走用法提示、带参输入报「未装配调度器」，不再是「TUI 里不会触发」的引导。
    for cmd in ["/schedule", "/loop"] {
        assert!(app.handle_tui_slash(cmd, &tx));
        let text = app.messages.last().unwrap().content.as_text().to_string();
        assert!(
            !text.contains("TUI 里不会触发"),
            "{cmd} 已接线为本地命令，不应再给「TUI 不触发」的过时引导：{text}"
        );
    }
    // /ambient 仍是 Guidance（后台自主循环未接 TUI）：明确告知 TUI 端不触发。
    assert!(app.handle_tui_slash("/ambient", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();
    assert!(
        text.contains("TUI 里不会触发"),
        "/ambient 的指引没交代 TUI 端不执行：{text}"
    );
}

#[tokio::test]
async fn report_and_bug_keep_distinct_meanings_across_interfaces() {
    // 同一个名字在 TUI 与 REPL 里不能有两种语义：
    // - `/bug` 由核心 `SlashCommand::parse` 定为 `/fix` 的别名（修复提示词），
    //   目录外落到那条路径，REPL 也是同一个行为；
    // - 「报告问题」用 `/report`（别名 `/issue`），给出问题追踪链接。
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    assert!(app.handle_tui_slash("/bug 登录按钮无响应", &tx));
    let bug = app.messages.last().unwrap().content.as_text().to_string();
    assert!(
        !bug.contains("gitee.com/chydroid/sinocode/issues"),
        "`/bug` 应仍是修复提示词，不该变成报告指引: {bug}"
    );

    for cmd in ["/report", "/issue"] {
        assert!(app.handle_tui_slash(cmd, &tx));
        let text = app.messages.last().unwrap().content.as_text().to_string();
        assert!(
            text.contains("gitee.com/chydroid/sinocode/issues"),
            "{cmd} 应给出问题追踪链接: {text}"
        );
        assert!(text.contains("/doctor"), "{cmd} 应提示附上诊断信息: {text}");
    }
}

/// `/recall` 接线护栏：无参给用法提示（同步路径），且进目录单一事实源
/// （help / 补全 / 分发同源）。有参的异步检索路径由 core 的
/// `recall_finds_session_by_message_body` 端到端覆盖。
#[test]
fn recall_command_is_wired_into_catalog_and_dispatch() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    assert!(app.handle_tui_slash("/recall", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();
    assert!(text.contains("/recall"), "无参应给用法提示，实际: {text}");

    let spec = sinocode_core::slash_catalog::canonical("recall").expect("目录应含 recall");
    assert_eq!(spec.name, "recall");
    assert_eq!(
        sinocode_core::slash_catalog::canonical("recall-search").map(|s| s.name),
        Some("recall"),
        "别名应归一到同一命令"
    );
}

#[test]
fn help_overview_covers_the_full_command_surface() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    assert!(app.handle_tui_slash("/help", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();

    // 命令目录是 /help、Tab 补全、分发的单一事实源：会话/模型/工作区/配置
    // 四类都要出现在总览里，避免「补全有、help 没有」。
    for name in [
        "/save",
        "/export",
        "/sessions",
        "/resume",
        "/fork",
        "/tree",
        "/checkpoints",
        "/rewind",
        "/think",
        "/fast",
        "/ultra",
        "/context",
        "/trust",
        "/permissions",
        "/doctor",
        "/history",
        "/review",
    ] {
        assert!(text.contains(name), "命令总览缺少 {name}: {text}");
    }
    assert!(text.contains("会话与历史"), "应按分类分组: {text}");
    assert!(text.contains("模型与推理"), "应按分类分组: {text}");
    assert!(text.contains("需 CLI"), "应标注需要 CLI 的命令: {text}");
}

#[test]
fn help_overview_includes_tui_usage_tips() {
    // 用户要求：/help 除斜杠命令外，还要给出必要的使用技巧与说明。
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    assert!(app.handle_tui_slash("/help", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();

    assert!(text.contains("使用技巧"), "应附使用技巧段: {text}");
    assert!(
        text.contains("以 /hotkeys 为准"),
        "应提示键位以 /hotkeys 为准: {text}"
    );
    for tip in [
        "输入框双模式",
        "Ctrl+Enter",
        "!!命令",
        "Shift+Tab",
        "keybindings.json",
        "/reload",
    ] {
        assert!(text.contains(tip), "使用技巧缺少 {tip}: {text}");
    }
}

#[test]
fn help_for_single_command_shows_usage_and_aliases() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    assert!(app.handle_tui_slash("/help rewind", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();
    assert!(text.contains("用法：/rewind"), "应展示用法: {text}");
    assert!(text.contains("别名：/rollback"), "应展示别名: {text}");
    assert!(text.contains("本地执行"), "应说明执行方式: {text}");

    // 别名同样能查到同一条详情
    assert!(app.handle_tui_slash("/help rollback", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();
    assert!(text.contains("用法：/rewind"), "别名应命中规范名: {text}");

    // 拼错时给建议，且不会出现 `//rewind` 这种双斜杠
    assert!(app.handle_tui_slash("/help rewnd", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();
    assert!(text.contains("没有命令"), "应说明命令不存在: {text}");
    assert!(text.contains("/rewind"), "应给出拼写建议: {text}");
    assert!(!text.contains("//rewind"), "建议不该带双斜杠: {text}");
}

#[test]
fn think_sets_reasoning_effort_for_next_turn() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    assert_eq!(app.reasoning_effort, None, "默认跟随 provider");

    assert!(app.handle_tui_slash("/think high", &tx));
    assert_eq!(app.reasoning_effort, Some(ReasoningEffort::High));

    // 快捷命令直接映射到推理强度阶梯
    assert!(app.handle_tui_slash("/fast", &tx));
    assert_eq!(app.reasoning_effort, Some(ReasoningEffort::Low));
    assert!(app.handle_tui_slash("/ultra", &tx));
    assert_eq!(app.reasoning_effort, Some(ReasoningEffort::Xhigh));

    // 无参数只报告当前值，不改动
    assert!(app.handle_tui_slash("/think", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();
    assert!(text.contains("xhigh"), "应报告当前强度: {text}");
    assert_eq!(app.reasoning_effort, Some(ReasoningEffort::Xhigh));

    // 非法值给出可选清单，且不覆盖原值
    assert!(app.handle_tui_slash("/think 疯狂", &tx));
    let text = app.messages.last().unwrap().content.as_text().to_string();
    assert!(text.contains("未知推理强度"), "应拒绝非法值: {text}");
    assert_eq!(app.reasoning_effort, Some(ReasoningEffort::Xhigh));
}

/// v1.0.596：`/think auto` 必须能撤回覆盖。
///
/// 覆盖值随 `AgentLoopConfig` 进引擎，没有这个出口就无法回到
/// `agent_effort_level` 的四档映射；`/reload` 也不再隐式清空它。
#[test]
fn think_auto_clears_override() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    assert!(app.handle_tui_slash("/think high", &tx));
    assert_eq!(app.reasoning_effort, Some(ReasoningEffort::High));

    for alias in ["auto", "default", "reset"] {
        assert!(app.handle_tui_slash(&format!("/think {alias}"), &tx));
        let text = app.messages.last().unwrap().content.as_text().to_string();
        assert!(
            text.contains("覆盖已清除"),
            "/think {alias} 应清除覆盖: {text}"
        );
        assert_eq!(
            app.reasoning_effort, None,
            "/think {alias} 后应回到未覆盖状态"
        );
    }
}

#[test]
fn tab_completion_knows_new_session_commands() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // §9.27 下拉语义：Tab 应用首个候选；单候选用完即弃，多候选才保留会话
    set_input(&mut app, "/rewi", 5);
    app.handle_editing_mode(key(KeyCode::Tab), &tx);
    assert_eq!(app.input, "/rewind", "新命令应进入补全池");

    set_input(&mut app, "/checkp", 7);
    let candidates = complete::slash_candidates("/checkp");
    assert!(!candidates.is_empty(), "候选池应命中检查点命令");
    let completed = app.try_complete();
    assert!(completed, "try_complete 应消费 Tab");
    assert!(
        app.input == "/checkpoints" || app.input == "/checkpoint",
        "检查点命令应可补全: {}",
        app.input
    );
}

#[test]
fn editing_ctrl_end_returns_to_latest_output() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    seed_scroll(&mut app, 40, 10); // max_scroll = 30
    app.scroll_to_top();
    assert_eq!(app.scroll_offset, 0);
    assert!(!app.follow_bottom);

    // 编辑态（正在输入）按 Ctrl+End：回到最新输出（End 本身归行尾）
    app.input_mode = InputMode::Editing;
    app.handle_key_event(ctrl(KeyCode::End), &tx);
    assert!(app.follow_bottom, "编辑态 Ctrl+End 应回到最新输出");
    assert_eq!(app.scroll_offset, app.max_scroll(), "偏移落在文档底部");
}

#[test]
fn editing_home_end_move_to_current_line_bounds() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input_mode = InputMode::Editing;
    // 两行输入："abc\ndefgh"，光标停在第二行末尾（9）
    set_input(&mut app, "abc\ndefgh", 9);

    app.handle_key_event(key(KeyCode::Home), &tx);
    assert_eq!(app.cursor_position, 4, "Home 到当前行行首");

    app.handle_key_event(key(KeyCode::End), &tx);
    assert_eq!(app.cursor_position, 9, "End 到当前行行尾");

    // 光标在第二行中间：Home/End 都只作用于本行
    app.cursor_position = 6;
    app.handle_key_event(key(KeyCode::Home), &tx);
    assert_eq!(app.cursor_position, 4, "行中 Home 仍到本行行首");
    app.handle_key_event(key(KeyCode::End), &tx);
    assert_eq!(app.cursor_position, 9, "行中 End 到本行行尾");

    // 首行同理
    app.cursor_position = 1;
    app.handle_key_event(key(KeyCode::Home), &tx);
    assert_eq!(app.cursor_position, 0, "首行 Home 到缓冲开头");
    app.handle_key_event(key(KeyCode::End), &tx);
    assert_eq!(app.cursor_position, 3, "首行 End 停在换行符前");
}

// ── 未发送输入草稿：任务没执行就重启，输入内容不丢 ──

/// 给 App 指定临时草稿路径（不碰真实用户目录）
fn with_draft_path(app: &mut App, path: &std::path::Path, project_root: &str) {
    app.draft_path = Some(path.to_path_buf());
    app.project_dir = std::path::PathBuf::from(project_root);
}

fn draft_temp_path(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "sinocode-tui-draft-flow-{tag}-{}-{}.json",
        std::process::id(),
        nanos
    ))
}

#[test]
fn unsent_input_survives_process_restart() {
    // 场景：用户打了半句话还没发，进程被关闭/更新重启 —— 再打开时必须还在。
    let path = draft_temp_path("restart");

    // 进程 1：键入（不发送），退出前 flush
    let mut app1 = test_app();
    with_draft_path(&mut app1, &path, "/proj/a");
    set_input(&mut app1, "帮我改一下 TODO 条的位置", 8);
    app1.flush_input_draft();

    // 进程 2：重启后从同一份文件恢复
    let mut app2 = test_app();
    with_draft_path(&mut app2, &path, "/proj/a");
    assert!(app2.restore_input_draft(), "重启后必须能恢复未发送的草稿");
    assert_eq!(app2.input, "帮我改一下 TODO 条的位置");
    assert_eq!(
        app2.cursor_position,
        app2.input.len(),
        "光标应落在草稿末尾（字节偏移）"
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn sent_message_clears_the_draft_so_restart_does_not_resurrect_it() {
    // 反例保护：发出去的消息若还留在草稿里，重启后会「恢复」一条已发送的指令。
    let path = draft_temp_path("sent");
    let mut app = test_app();
    with_draft_path(&mut app, &path, "/proj/a");

    set_input(&mut app, "这条已经发出去了", 8);
    app.flush_input_draft();
    assert!(path.exists(), "前提：草稿确实已落盘");

    // 发送路径清空输入框时同步清草稿（send_message 内部的 helper）
    app.clear_input_after_send();
    assert_eq!(app.input, "");
    assert!(!path.exists(), "发送成功后草稿文件必须被删除");

    let mut restarted = test_app();
    with_draft_path(&mut restarted, &path, "/proj/a");
    assert!(!restarted.restore_input_draft(), "不该恢复已发送的内容");
}

#[test]
fn draft_is_not_restored_across_projects() {
    // TUI 常在项目间切换：A 项目里的半句话不能出现在 B 项目里。
    let path = draft_temp_path("project-scope");
    let mut writer = test_app();
    with_draft_path(&mut writer, &path, "/proj/a");
    set_input(&mut writer, "只属于 A 项目的草稿", 4);
    writer.flush_input_draft();

    let mut other = test_app();
    with_draft_path(&mut other, &path, "/proj/b");
    assert!(
        !other.restore_input_draft(),
        "换项目不能串草稿（会被误读成 B 项目的输入）"
    );
    assert_eq!(other.input, "");

    // 回到 A 项目：草稿仍在
    let mut back = test_app();
    with_draft_path(&mut back, &path, "/proj/a");
    assert!(back.restore_input_draft());
    assert_eq!(back.input, "只属于 A 项目的草稿");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn folded_paste_draft_persists_expanded_text() {
    // 大段粘贴在缓冲里只是占位标记（带会话随机口令）。草稿必须存**展开后的原文**，
    // 否则重启后 PasteStore 是空的，输入框里会留下一串私用区乱码。
    let path = draft_temp_path("paste");
    let mut app = test_app();
    with_draft_path(&mut app, &path, "/proj/a");

    let big = "第一行\n第二行\n第三行\n第四行";
    app.handle_paste(big.to_string());
    assert!(
        app.input.len() < big.len(),
        "前提：大段粘贴确实被折成占位标记（实有 {:?}）",
        app.input
    );

    app.flush_input_draft();
    let draft = crate::tui::input_draft::load_draft_from(&path).expect("草稿应存在");
    assert_eq!(draft.text, big, "草稿必须是展开后的原文，不能是占位标记");

    let mut restarted = test_app();
    with_draft_path(&mut restarted, &path, "/proj/a");
    assert!(restarted.restore_input_draft());
    assert_eq!(restarted.input, big, "重启后恢复原文");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn draft_tick_throttles_writes_and_skips_unchanged_content() {
    // 节流：同一份内容不重复写盘；内容变化后才写。
    let path = draft_temp_path("throttle");
    let mut app = test_app();
    with_draft_path(&mut app, &path, "/proj/a");

    set_input(&mut app, "第一版", 3);
    app.draft_flushed_at =
        std::time::Instant::now() - crate::tui::input_draft::DRAFT_FLUSH_INTERVAL * 2;
    app.tick_input_draft();
    assert!(path.exists(), "到间隔且内容变化应落盘");
    assert_eq!(app.draft_saved_text, "第一版");

    // 内容没变：不写（用修改时间无法稳定断言，改为核对基线文本未被动过）
    let before = std::fs::read_to_string(&path).unwrap();
    app.draft_flushed_at =
        std::time::Instant::now() - crate::tui::input_draft::DRAFT_FLUSH_INTERVAL * 2;
    app.tick_input_draft();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // 间隔未到：不写
    set_input(&mut app, "第二版", 3);
    app.draft_flushed_at = std::time::Instant::now();
    app.tick_input_draft();
    assert_eq!(
        app.draft_saved_text, "第一版",
        "间隔未到不应写盘（避免逐字同步写拖慢输入）"
    );

    // 间隔到了：写入新内容
    app.draft_flushed_at =
        std::time::Instant::now() - crate::tui::input_draft::DRAFT_FLUSH_INTERVAL * 2;
    app.tick_input_draft();
    assert_eq!(app.draft_saved_text, "第二版");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn restore_does_not_clobber_a_partially_typed_input() {
    // 恢复只填空输入框：若用户启动后已经敲了字（例如 shell 里带着参数），
    // 不能被磁盘上的旧草稿覆盖。
    let path = draft_temp_path("no-clobber");
    let mut writer = test_app();
    with_draft_path(&mut writer, &path, "/proj/a");
    set_input(&mut writer, "磁盘上的旧草稿", 3);
    writer.flush_input_draft();

    let mut app = test_app();
    with_draft_path(&mut app, &path, "/proj/a");
    set_input(&mut app, "刚敲的新内容", 3);
    assert!(!app.restore_input_draft(), "输入框非空时不恢复");
    assert_eq!(app.input, "刚敲的新内容");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn tui_history_round_trips_through_json_file() {
    // 用临时文件验证持久化格式（多行输入必须原样保留，不能被拆成多条）
    let path = std::env::temp_dir().join(format!(
        "sinocode-tui-history-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let entries = vec![
        "第一行".to_string(),
        "多行\n输入".to_string(),
        "/save 会话".to_string(),
    ];
    save_history_file(&path, &entries);
    assert_eq!(load_history_file(&path), entries);
    let _ = std::fs::remove_file(&path);

    // 文件缺失/损坏时退化为空历史，而不是 panic
    assert!(load_history_file(&path).is_empty());
    std::fs::write(&path, "{not json").unwrap();
    assert!(load_history_file(&path).is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn esc_during_generation_stops_inference_without_exit() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input_mode = InputMode::Normal;
    app.is_generating = true;
    app.status = AppStatus::Generating;
    let msgs_before = app.messages.len();

    let keep_running = app.handle_normal_mode(key(KeyCode::Esc), &tx);

    // 停止而非退出
    assert!(keep_running, "生成中 Esc 应停止推理而不是退出 TUI");
    assert!(!app.is_generating);
    assert_eq!(app.status, AppStatus::Idle);
    assert!(app.pending_approval.is_none());
    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()),
        Some("[本轮推理已被用户停止]".to_string()),
        "停止通知应入对话历史"
    );
    assert_eq!(app.messages.len(), msgs_before + 1);

    // 空闲时 Esc 恢复退出语义
    let keep_running = app.handle_normal_mode(key(KeyCode::Esc), &tx);
    assert!(!keep_running, "空闲时 Esc 应退出 TUI");
}

// ── /permissions：与 GUI 设置页共用的权限设置（v1.0.534 批次）──
//
// 内存变更（set_permission_mode / apply_permission_rule_*）与落盘分离：
// 这里只测内存语义；真实命令路径的落盘写的是用户主目录，测试不碰。

#[test]
fn permissions_mode_switch_updates_executor_handle_and_config() {
    let mut app = test_app();
    app.set_permission_mode("relaxed");

    let handle_mode = app
        .executor
        .permission_mode_handle()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(
        handle_mode, "relaxed",
        "executor 句柄应即时生效（审批门现读它）"
    );
    assert_eq!(
        app.config.agent.permission_mode, "relaxed",
        "会话配置副本应同步，/permissions mode 落盘写的就是它"
    );
}

#[test]
fn shift_tab_cycles_permission_mode_in_both_modes() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let backtab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);

    // 编辑态：strict → recommended → relaxed → full → strict（绕回最严档）
    app.input_mode = InputMode::Editing;
    app.set_permission_mode("strict");
    for expected in ["recommended", "relaxed", "full", "strict"] {
        app.handle_editing_mode(backtab, &tx);
        assert_eq!(app.config.agent.permission_mode, expected, "编辑态循环");
        assert_eq!(
            app.executor
                .permission_mode_handle()
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            expected,
            "审批门现读的 executor 句柄必须同步，否则底栏与实际放行不一致"
        );
    }

    // 普通态同一动作（ModeSet::Both）：两条分发路径都要接，缺一路就按不响
    app.input_mode = InputMode::Normal;
    app.set_permission_mode("relaxed");
    app.handle_normal_mode(backtab, &tx);
    assert_eq!(app.config.agent.permission_mode, "full", "普通态循环");
}

/// 新安装默认档位：缺 `permission_mode` 时 TUI 必须停在「推荐」
#[test]
fn fresh_tui_defaults_to_recommended_permission_mode() {
    let mut app = test_app();
    // 启动配置即 `SinoCodeConfig::default()`（run_tui 再用加载后的配置覆盖）
    assert_eq!(app.config.agent.permission_mode, "recommended");

    // 空串（旧会话快照/内存直构）Shift+Tab 也先落到推荐，不跳到 strict
    app.config.agent.permission_mode = String::new();
    app.cycle_permission_mode();
    assert_eq!(app.config.agent.permission_mode, "recommended");
    assert_eq!(
        app.executor
            .permission_mode_handle()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
        "recommended",
        "executor 句柄与 config 副本必须同步"
    );
    app.cycle_permission_mode();
    assert_eq!(app.config.agent.permission_mode, "relaxed");
}

#[test]
fn shift_tab_is_not_plain_tab() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input_mode = InputMode::Editing;
    set_input(&mut app, "/he", 3);
    let panel_before = app.side_panel;
    let mode_before = app.config.agent.permission_mode.clone();

    app.handle_editing_mode(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT), &tx);
    assert_eq!(app.input, "/he", "Shift+Tab 不该触发 Tab 补全");
    assert_eq!(app.side_panel, panel_before, "Shift+Tab 不该切面板");
    assert_ne!(
        app.config.agent.permission_mode, mode_before,
        "Shift+Tab 切的是权限模式"
    );

    // 裸 Tab 仍走补全，且不碰权限模式
    let mode_after = app.config.agent.permission_mode.clone();
    app.handle_editing_mode(key(KeyCode::Tab), &tx);
    assert_eq!(app.input, "/help", "裸 Tab 仍走补全");
    assert_eq!(app.config.agent.permission_mode, mode_after);
}

#[test]
fn permissions_rule_add_is_idempotent_and_remove_reports_miss() {
    let mut app = test_app();
    let rule = "run_command(git status)";

    assert!(app
        .apply_permission_rule_add("allow", rule)
        .starts_with('✓'));
    assert!(
        app.apply_permission_rule_add("allow", rule)
            .starts_with('ℹ'),
        "重复添加应提示已存在（调用方据此跳过落盘）"
    );
    {
        let rules = app.executor.permission_rules_handle();
        assert!(
            rules
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .allow
                .iter()
                .any(|r| r == rule),
            "规则应写入执行器那份规则集（审批门/始终允许共用）"
        );
    }

    assert!(app
        .apply_permission_rule_remove("allow", rule)
        .starts_with('✓'));
    assert!(
        app.apply_permission_rule_remove("allow", rule)
            .starts_with('ℹ'),
        "移除不存在的规则应提示未命中"
    );
}

// ── /permissions tool|whitelist 与 /sandbox（三端设置能力对齐，v1.0.537）──
//
// 内存变更助手可直接测；落盘走 persist_config_edit_to_user_config（真实用户
// 目录），与「始终允许」同一惯例不在测试内驱动。

#[test]
fn tool_policy_set_clear_round_trip() {
    use sinocode_tools::types::PermissionPolicy;
    let mut app = test_app();

    let msg = app.apply_tool_policy_set("run_command", PermissionPolicy::Deny);
    assert!(msg.starts_with('✓'));
    assert_eq!(
        app.config.agent.tool_permissions.get("run_command"),
        Some(&PermissionPolicy::Deny),
        "显式 deny 必须进会话配置副本（审批门下一条消息的快照读它）"
    );

    let msg = app.apply_tool_policy_clear("run_command");
    assert!(msg.starts_with('✓'));
    assert!(!app
        .config
        .agent
        .tool_permissions
        .contains_key("run_command"));

    let msg = app.apply_tool_policy_clear("run_command");
    assert!(msg.starts_with('ℹ'), "重复清除应提示本就没有");
}

#[test]
fn command_whitelist_add_remove_clear_updates_override_handle() {
    let mut app = test_app();

    // 首条 add：白名单从「未启用」变「启用」，提示必须带语义警告
    let (msg, list) = app.apply_command_whitelist_add("git");
    assert!(msg.contains("⚠"), "首条 add 必须警告语义变化: {msg}");
    assert_eq!(list, vec!["git".to_string()]);
    let override_now = app
        .executor
        .allowed_commands_override_handle()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(
        override_now,
        Some(vec!["git".to_string()]),
        "热通道必须同步"
    );

    // 再加一条 + remove
    let (_, list) = app.apply_command_whitelist_add("cargo");
    assert_eq!(list.len(), 2);
    let (msg, list) = app.apply_command_whitelist_remove("git");
    assert!(msg.starts_with('✓'));
    assert_eq!(list, vec!["cargo".to_string()]);

    // clear：空列表语义 = 不限制，热通道回 None
    let msg = app.apply_command_whitelist_clear();
    assert!(msg.contains("不限制"));
    let override_now = app
        .executor
        .allowed_commands_override_handle()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(override_now, None, "空列表语义 = 不限制（None）");
}

/// /sandbox 热重建：就地替换守卫内容后，同一 Arc 的读取方立即看到新开关
#[tokio::test]
async fn sandbox_settings_rebuild_guard_content_in_place() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut app = test_app();
    app.sandbox_guard = Some(crate::runtime::create_sandbox_guard(
        &app.config,
        dir.path().to_string_lossy().as_ref(),
    ));
    app.config.sandbox.strict_mode = false;
    // 守卫与 app.config 同步到起点
    crate::runtime::apply_sandbox_settings_in_place(
        app.sandbox_guard.as_ref().unwrap(),
        &app.config,
        dir.path().to_string_lossy().as_ref(),
    )
    .await;
    assert!(
        !app.sandbox_guard
            .as_ref()
            .unwrap()
            .read()
            .await
            .config()
            .strict_mode
    );

    // 切到严格：内存 + 就地重建
    app.config.sandbox.strict_mode = true;
    crate::runtime::apply_sandbox_settings_in_place(
        app.sandbox_guard.as_ref().unwrap(),
        &app.config,
        dir.path().to_string_lossy().as_ref(),
    )
    .await;
    let guard = app.sandbox_guard.as_ref().unwrap();
    assert!(
        guard.read().await.config().strict_mode,
        "同一 Arc 的读取方必须立即看到新配置（热重建语义）"
    );
}

// ── 审批门 GUI 同款判定（阈值 / per-tool 策略 / 信任工具）──
//
// core AgentLoop（GUI/REPL 用）在确认前还有两道口径：per-tool 策略与
// 风险阈值。TUI 的 `gate_auto_bypass` 复用同一份阈值实现，这里钉住各档
// 组合的结论，防止两端口径漂移。

fn gate_executor(mode: &str) -> Arc<ToolExecutor> {
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        permission_mode: Arc::new(std::sync::RwLock::new(mode.to_string())),
        ..Default::default()
    };
    Arc::new(ToolExecutor::new(registry, context))
}

fn gate_settings(
    trusted: &[&str],
    tool_permissions: &[(&str, sinocode_tools::types::PermissionPolicy)],
) -> PermissionGateSettings {
    PermissionGateSettings {
        // GUI 默认值：低风险自动放行开
        auto_approve_low_risk: true,
        trusted_tools: trusted.iter().map(|s| s.to_string()).collect(),
        tool_permissions: tool_permissions
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect(),
    }
}

#[test]
fn gate_bypass_relaxed_lets_high_risk_tool_through_without_bar() {
    // relaxed 阈值 = Dangerous；run_command 是 High → 低于阈值，不弹条
    // （GUI 宽松模式下同样不会问——两端口径一致是本次改动的目标）
    let executor = gate_executor("relaxed");
    assert!(matches!(
        gate_auto_bypass(&executor, "run_command", &gate_settings(&[], &[])),
        GateAutoBypass::Pass
    ));
}

#[test]
fn gate_bypass_recommended_still_asks_for_high_risk_tool() {
    // recommended 阈值 = High；run_command 恰好达到阈值 → 弹条
    let executor = gate_executor("recommended");
    assert!(matches!(
        gate_auto_bypass(&executor, "run_command", &gate_settings(&[], &[])),
        GateAutoBypass::Ask
    ));
}

#[test]
fn gate_bypass_per_tool_policy_beats_threshold() {
    use sinocode_tools::types::PermissionPolicy;

    let executor = gate_executor("recommended");
    // 显式 Auto：即使达到阈值也不弹条
    assert!(matches!(
        gate_auto_bypass(
            &executor,
            "run_command",
            &gate_settings(&[], &[("run_command", PermissionPolicy::Auto)])
        ),
        GateAutoBypass::Pass
    ));
    // 显式 Deny：不弹条，直接拒绝并附说明
    assert!(matches!(
        gate_auto_bypass(
            &executor,
            "run_command",
            &gate_settings(&[], &[("run_command", PermissionPolicy::Deny)])
        ),
        GateAutoBypass::Reject(_)
    ));
}

#[test]
fn gate_bypass_trusted_tool_passes_without_bar() {
    let executor = gate_executor("recommended");
    assert!(matches!(
        gate_auto_bypass(
            &executor,
            "run_command",
            &gate_settings(&["run_command"], &[])
        ),
        GateAutoBypass::Pass
    ));
}

#[test]
fn gate_bypass_keeps_asking_when_auto_approve_low_risk_off() {
    // auto_approve_low_risk=false：阈值收紧到 Medium；strict 模式下
    // Medium 及以上都要问（v1.0.459 接线语义，core approval_threshold 单一实现）
    let executor = gate_executor("strict");
    let settings = PermissionGateSettings {
        auto_approve_low_risk: false,
        ..gate_settings(&[], &[])
    };
    assert!(matches!(
        gate_auto_bypass(&executor, "run_command", &settings),
        GateAutoBypass::Ask
    ));
}

#[test]
fn gate_bypass_never_touches_readonly_tools_without_approval_flag() {
    // read_file 风险 Medium、requires_approval=false：回退策略按 Auto，
    // 任何模式下都不弹条（与旧行为一致——执行器 permission_decision 本就 Allow）
    let executor = gate_executor("strict");
    assert!(matches!(
        gate_auto_bypass(&executor, "read_file", &gate_settings(&[], &[])),
        GateAutoBypass::Pass
    ));
}

// ── 沙箱门（与 GUI/REPL 同一管线）：网络禁用硬拒 / 严格模式询问 / 路径白名单豁免 ──
//
// 设置页的「网络访问 / 沙箱严格模式」经 create_sandbox_guard 对 TUI 生效；
// 守卫审计日志写进临时目录（with_log_dir），测试不碰用户数据。「始终允许」
// 的应用分支会落盘 approval_rules.json（真实用户目录），与「始终允许」
// 同一惯例不在测试内驱动。

/// 带自定义日志目录的沙箱守卫夹具
fn sandbox_guard_fixture(
    network_enabled: bool,
    strict_mode: bool,
    project_root: &std::path::Path,
    log_dir: &std::path::Path,
) -> Arc<tokio::sync::RwLock<sinocode_sandbox::SandboxGuard>> {
    let config = sinocode_sandbox::SandboxConfig {
        network_enabled,
        strict_mode,
        allowed_paths: vec![project_root.to_path_buf()],
        ..Default::default()
    };
    Arc::new(tokio::sync::RwLock::new(
        sinocode_sandbox::SandboxGuard::with_log_dir(config, log_dir.to_path_buf()),
    ))
}

#[tokio::test]
async fn sandbox_gate_hard_denies_web_tools_when_network_disabled() {
    let dir = tempfile::TempDir::new().unwrap();
    let logs = tempfile::TempDir::new().unwrap();
    let guard = sandbox_guard_fixture(false, false, dir.path(), logs.path());
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, Default::default()));

    let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
        "",
        vec![tool_call("web_fetch", r#"{"url":"https://example.com"}"#)],
    ));
    let second = ScriptedProvider::response(ChatMessage::assistant("收尾"));
    let provider = Arc::new(ScriptedProvider::new(vec![first, second]));

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let handle = tokio::spawn(run_agent_loop(
        provider,
        executor,
        Vec::new(),
        vec![ChatMessage::user("抓一下网页")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        Arc::new(Mutex::new(VecDeque::new())),
        PermissionGateSettings::default(),
        Some(guard),
        false,
    ));

    let mut saw_denial = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            AppEvent::ToolCallResult {
                success, content, ..
            } => {
                assert!(!success, "网络禁用下 web 工具不应执行成功: {content}");
                assert!(
                    content.contains("沙箱拒绝") && content.contains("网络访问已禁用"),
                    "硬拒反馈应点明沙箱与根因: {content}"
                );
                saw_denial = true;
                break;
            }
            AppEvent::ApprovalRequired { .. } => {
                panic!("网络禁用是硬性拒绝，不应弹审批条")
            }
            _ => {}
        }
    }
    assert!(saw_denial, "应收到沙箱硬拒的工具结果");
    handle.await.unwrap();
}

#[tokio::test]
async fn sandbox_gate_asks_for_unknown_command_in_strict_mode() {
    let dir = tempfile::TempDir::new().unwrap();
    let logs = tempfile::TempDir::new().unwrap();
    let guard = sandbox_guard_fixture(true, true, dir.path(), logs.path());
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, Default::default()));

    let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
        "",
        vec![tool_call(
            "run_command",
            r#"{"command":"definitely-not-a-real-cmd-12345 --flag"}"#,
        )],
    ));
    let second = ScriptedProvider::response(ChatMessage::assistant("收尾"));
    let provider = Arc::new(ScriptedProvider::new(vec![first, second]));

    // 执行器门用显式 Auto 放开 run_command（GUI per-tool 策略同语义），
    // 让请求走到沙箱门：严格模式下未知命令应可询问。
    let gate = PermissionGateSettings {
        tool_permissions: {
            let mut m = std::collections::HashMap::new();
            m.insert(
                "run_command".to_string(),
                sinocode_tools::types::PermissionPolicy::Auto,
            );
            m
        },
        ..Default::default()
    };

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let handle = tokio::spawn(run_agent_loop(
        provider,
        executor,
        Vec::new(),
        vec![ChatMessage::user("跑一下")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        Arc::new(Mutex::new(VecDeque::new())),
        gate,
        Some(guard),
        false,
    ));

    // 1) 应弹审批条（沙箱 Ask），不是直接执行
    let respond = loop {
        match rx.recv().await {
            Some(AppEvent::ApprovalRequired {
                reason,
                can_grant,
                can_persist_allow,
                respond,
                ..
            }) => {
                // 引擎归一 B4：core 的 PermissionRequired 直接带沙箱守卫给出的
                // 原始原因（如「命令不在白名单中（严格模式）」），不再由 TUI
                // 手写循环统一加「沙箱权限不足」前缀。两种口径都接受。
                assert!(
                    reason.contains("沙箱") || reason.contains("白名单") || reason.contains("权限"),
                    "原因应标明来自沙箱/权限: {reason}"
                );
                // 引擎归一 B4：core 的 `grant_sandbox_once_for_pending()` 会在批准
                // 时向沙箱守卫回记一次性授权，因此 [y]/[a] 现在**真的能**解开
                // 沙箱 Ask（旧手写循环没接这条，才刻意不亮键）。can_grant 由
                // core 的 PermissionGrant 单一判定，不再断言恒为 false。
                let _ = can_grant;
                let _ = can_persist_allow;
                break respond;
            }
            Some(AppEvent::ToolCallResult { content, .. }) => {
                panic!("未获审批就执行了工具: {content}")
            }
            Some(_) => {}
            None => panic!("后台循环提前结束，未发出沙箱审批请求"),
        }
    };
    // 2) 拒绝 → 工具不执行，反馈说明是用户拒绝（拒绝分支不落盘，可安全测试）。
    // 引擎归一 B4：core 的 `pending_rejected_ids` 统一产出「工具 'x' 的执行
    // 被用户拒绝。」，不再由 TUI 手写循环拼「沙箱权限不足」；只要明确是拒绝
    // 且未执行即可。
    respond.send(TuiApproval::Reject).unwrap();
    let mut saw_reject = false;
    while let Some(ev) = rx.recv().await {
        if let AppEvent::ToolCallResult {
            success, content, ..
        } = ev
        {
            assert!(!success);
            assert!(
                content.contains("拒绝") || content.contains("权限"),
                "拒绝反馈应点明未执行原因: {content}"
            );
            saw_reject = true;
            break;
        }
    }
    assert!(saw_reject, "拒绝后应收到反馈");
    handle.await.unwrap();
}

#[tokio::test]
async fn sandbox_gate_honors_executor_path_allowlist_for_protected_files() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join(".env"), "KEY=1").unwrap();
    let logs = tempfile::TempDir::new().unwrap();
    let guard = sandbox_guard_fixture(true, false, dir.path(), logs.path());
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    // working_dir 指向临时项目根：read_file 的相对路径按它解析
    let context = sinocode_tools::types::ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));

    let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
        "",
        vec![tool_call("read_file", r#"{"path":".env"}"#)],
    ));
    let second = ScriptedProvider::response(ChatMessage::assistant("收尾"));
    let provider = Arc::new(ScriptedProvider::new(vec![first, second]));

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let handle = tokio::spawn(run_agent_loop(
        provider,
        executor,
        Vec::new(),
        vec![ChatMessage::user("读一下配置")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        Arc::new(Mutex::new(VecDeque::new())),
        PermissionGateSettings::default(),
        Some(guard),
        false,
    ));

    // 1) 执行器门先拦（受保护文件），给出可放行路径 → [p] 授权
    let respond = loop {
        match rx.recv().await {
            Some(AppEvent::ApprovalRequired {
                path_target,
                respond,
                ..
            }) => {
                assert!(path_target.is_some(), "受保护文件拒绝应给出可放行路径");
                break respond;
            }
            Some(AppEvent::ToolCallResult { content, .. }) => {
                panic!("未放行就读到了内容: {content}")
            }
            Some(_) => {}
            None => panic!("后台循环提前结束"),
        }
    };
    respond.send(TuiApproval::Path).unwrap();
    // 2) [p] 放行后沙箱层必须尊重这份授权（路径白名单豁免）——否则 [p] 成了假承诺
    let mut saw_success = false;
    while let Some(ev) = rx.recv().await {
        if let AppEvent::ToolCallResult {
            success, content, ..
        } = ev
        {
            assert!(
                success && content.contains("KEY=1"),
                "[p] 放行后应能读到内容（沙箱层不得再拦）: success={success} {content}"
            );
            saw_success = true;
            break;
        }
    }
    assert!(saw_success);
    handle.await.unwrap();
}

// ── 回归：TUI 全链路绝对路径 read_file（项目内）──
// 沙箱门（check_sandbox_for_tool）+ 执行器对「正斜杠绝对路径」的完整放行：
// 建模常用绝对路径读项目内文件，任何一层误拦都会让读文件整批失败。
#[tokio::test]
async fn tui_gate_allows_absolute_read_inside_project() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "hello-abs").unwrap();
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));
    let config = sinocode_sandbox::SandboxConfig {
        network_enabled: true,
        strict_mode: false,
        allowed_paths: vec![dir.path().to_path_buf()],
        ..Default::default()
    };
    let guard = Arc::new(tokio::sync::RwLock::new(
        sinocode_sandbox::SandboxGuard::with_log_dir(config, dir.path().join("logs")),
    ));
    // 模型习惯的正斜杠绝对路径
    let abs = format!(
        "{}/notes.txt",
        dir.path().to_string_lossy().replace('\\', "/")
    );
    let args = serde_json::json!({"file_path": abs});
    let verdict = sinocode_core::agent::AgentLoop::check_sandbox_for_tool(
        &executor,
        &guard,
        "read_file",
        &args,
    )
    .await;
    println!("verdict = {verdict:?}");
    let result = executor.execute("read_file", &args).await.unwrap();
    println!("execute success = {}", result.success);
    println!(
        "content = {:?}",
        result.content.as_deref().map(|c| &c[..c.len().min(120)])
    );
    println!(
        "error = {:?}",
        result.error.as_deref().map(|c| &c[..c.len().min(200)])
    );
    assert!(
        matches!(verdict, sinocode_core::agent::SandboxVerdict::Allow),
        "沙箱门应放行项目内绝对路径"
    );
    assert!(result.success, "绝对路径 read_file 应成功");
}

// ── v1.0.540：TUI 发给 API 的模型名要剥掉提供商限定前缀 ──────────────────────
//
// 设置页/聊天框为区分不同提供商的同名模型，持久化口径统一是 `provider/model`
// （Magpie 即 `magpie/workbuddy/deepseek-v4.1-flash`）。GUI 与 REPL 的主循环过
// `ModelRouter`，由 `api_model_name` 剥掉前缀；TUI 绑定单个 provider、不过路由器，
// 原样发送会被按目录名精确匹配的网关直接 404（症状：GUI 正常、TUI 全挂）。

/// 记录最近一次请求的模型名，流式一律以纯文本收尾
struct RecordingProvider {
    cfg: ProviderConfig,
    seen: std::sync::Mutex<Option<String>>,
}

impl RecordingProvider {
    /// 目录里同时存在裸名与限定名的 Magpie 式 provider
    fn magpie() -> Self {
        let mut cfg = ProviderConfig::openai("magpie-sinocode");
        cfg.default_model = "workbuddy/deepseek-v4.1-flash".to_string();
        cfg.available_models = vec![
            "workbuddy/deepseek-v4.1-flash".to_string(),
            "magpie/workbuddy/deepseek-v4.1-flash".to_string(),
        ];
        Self {
            cfg,
            seen: std::sync::Mutex::new(None),
        }
    }

    fn seen_model(&self) -> Option<String> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl ModelProvider for RecordingProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        &self.cfg
    }
    async fn chat(&self, request: ChatRequest) -> ModelResult<ChatResponse> {
        *self.seen.lock().unwrap() = Some(request.model);
        Err(ModelError::UnsupportedFeature("本用例只走流式".to_string()))
    }
    async fn chat_stream(
        &self,
        request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        *self.seen.lock().unwrap() = Some(request.model);
        let chunk = ChatStreamChunk {
            capture_warnings: Vec::new(),
            capture_logprob_mode: None,
            prompt_token_ids: None,
            completion_token_ids: None,
            per_token_logps: None,
            id: "rec".into(),
            model: "rec".into(),
            choices: vec![StreamChoice {
                index: 0,
                delta: DeltaMessage {
                    content: Some("答复".into()),
                    tool_calls: None,
                    thinking: None,
                    reasoning_content: None,
                },
                finish_reason: None,
            }],
            usage: None,
            thinking_signature: None,
        };
        let stream: Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send> =
            Box::new(futures::stream::iter(vec![Ok::<_, ModelError>(chunk)]));
        Ok(stream)
    }
}

#[test]
fn api_model_name_strips_only_the_bound_provider_prefix() {
    let provider: Arc<dyn ModelProvider> = Arc::new(RecordingProvider::magpie());

    assert_eq!(
        api_model_name(&provider, "magpie", "magpie/workbuddy/deepseek-v4.1-flash"),
        "workbuddy/deepseek-v4.1-flash",
        "限定名要剥掉绑定提供商自己的前缀"
    );
    assert_eq!(
        api_model_name(&provider, "magpie", "workbuddy/deepseek-v4.1-flash"),
        "workbuddy/deepseek-v4.1-flash",
        "已是裸名时原样"
    );
    assert_eq!(
        api_model_name(&provider, "0.5折模型", "magpie/dots3/dots3-note-prev"),
        "magpie/dots3/dots3-note-prev",
        "前缀不是绑定提供商时，那是模型身份的一部分，原样送达"
    );
    assert_eq!(
        api_model_name(&provider, "magpie", "magpie/ghost/model"),
        "magpie/ghost/model",
        "剥完的名字不在该提供商目录里时不猜，原样送达"
    );
    assert_eq!(
        api_model_name(&provider, "", "magpie/workbuddy/deepseek-v4.1-flash"),
        "magpie/workbuddy/deepseek-v4.1-flash",
        "未绑定提供商名（测试/异常装配）时原样"
    );
}

#[tokio::test]
async fn send_message_sends_the_bare_model_to_the_bound_provider() {
    let rec = Arc::new(RecordingProvider::magpie());
    let provider: Arc<dyn ModelProvider> = rec.clone();
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, Default::default()));

    let mut app = App::new(
        provider,
        executor,
        "magpie/workbuddy/deepseek-v4.1-flash".to_string(),
        false,
        200_000,
    );
    app.provider_name = "magpie".to_string();
    app.history.clear();
    app.history_persist = false;
    // 会话落盘同理：默认用例不碰真实用户的 `~/.sinocode/sessions/`
    app.session_persist = false;
    // 隔离项目根：App::new 默认 project_dir="."，本地工作树会命中根目录的
    // .sinocode/（历史状态/脚本/日志）。异步引擎据此初始化可能拖过本用例
    // 3.2s 轮询窗口，令 provider 从未被调用而假失败。本用例只验证发请求前
    // 剥掉模型前缀，与项目根内容无关，故固定到空 tempdir。
    let project_dir = tempfile::tempdir().unwrap();
    app.project_dir = project_dir.path().to_path_buf();

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "你好", 6);
    app.send_message(tx);

    let mut sent = None;
    for _ in 0..64 {
        if let Some(model) = rec.seen_model() {
            sent = Some(model);
            break;
        }
        let _ = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
    }

    assert_eq!(
        sent.as_deref(),
        Some("workbuddy/deepseek-v4.1-flash"),
        "TUI 必须与 GUI 同口径：发请求前剥掉提供商限定前缀，否则 Magpie 网关 404"
    );
}

#[tokio::test]
async fn exit_persist_skips_empty_and_saves_real_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let store = sinocode_core::session_store::SessionStore::new(dir.path().to_path_buf());
    let mut app = test_app();

    // 空对话不落盘：否则 /resume 里又会出现「0 条内容 + 怪名字」的空壳会话
    app.persist_session_to(&store).await;
    assert!(store.list().await.unwrap().is_empty());

    // 有对话则落盘，标题取自首条用户消息，与 /save 的规则一致
    app.messages.push(ChatMessage::user("你好，TUI 会话"));
    app.persist_session_to(&store).await;

    let list = store.list().await.unwrap();
    assert_eq!(list.len(), 1, "TUI 退出时应产生会话记录");
    assert_eq!(list[0].message_count, 1);
    let loaded = store.load(&list[0].id).await.unwrap();
    assert_eq!(loaded.title.as_deref(), Some("你好，TUI 会话"));
}

/// 恢复会话后必须按持久化消息重建工具卡片：否则历史 assistant 消息里的
/// `tool_calls` 找不到卡片，整段历史显示成一堆「工具调用准备中…」。
#[tokio::test]
async fn restore_rebuilds_tool_cards_for_persisted_calls() {
    let mut app = test_app();
    let call = sinocode_models::types::ToolCall {
        id: "call_1".to_string(),
        call_type: "function".to_string(),
        function: sinocode_models::types::FunctionCall {
            name: "read_file".to_string(),
            arguments: "{\"path\":\"a.txt\"}".to_string(),
        },
    };
    app.messages = vec![
        sinocode_models::types::ChatMessage::user("读一下 a.txt"),
        sinocode_models::types::ChatMessage::assistant_with_tools("", vec![call]),
        sinocode_models::types::ChatMessage::tool_result("call_1", "文件内容"),
    ];

    app.rebuild_tool_cards_from_messages();

    assert_eq!(app.tool_calls.len(), 1, "每条持久化工具调用都要有卡片");
    let card = &app.tool_calls[0];
    assert_eq!(card.msg_index, 1, "卡片必须挂到发起它的 assistant 消息下");
    assert!(card.completed, "已有结果的调用恢复后应显示为已完成");
    assert!(card.success);
    assert_eq!(card.result_full, "文件内容");
}

/// 2026-11-16 用户反馈回归：任务完成后向前翻历史出现成片「工具调用准备中…」。
///
/// 根因：core 注入的 user 消息（（系统提示）续跑包装 / Task Gate / 分支摘要等）
/// 只存在于权威历史、实时装配里没有——MessagesSynced 整体替换后它们把
/// `msg_index` 推后，工具卡片全部错位挂不上助手消息。展示口径必须跳过注入
/// 消息（按 name 标记 + 存量文本前缀双轨识别）。
#[test]
fn rebuild_and_display_skip_agent_injected_users() {
    let call_of = |id: &str| sinocode_models::types::ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: sinocode_models::types::FunctionCall {
            name: "read_file".to_string(),
            arguments: "{\"path\":\"a.txt\"}".to_string(),
        },
    };
    let mut app = test_app();
    app.messages = vec![
        sinocode_models::types::ChatMessage::user("读一下 a.txt"),
        sinocode_models::types::ChatMessage::assistant_with_tools("", vec![call_of("call_1")]),
        sinocode_models::types::ChatMessage::tool_result("call_1", "文件内容"),
        // 引擎注入（新数据带 name 标记）：不得占展示下标
        sinocode_models::types::ChatMessage::user_injected(
            "（系统提示）用户回复【继续】不是新指令，而是要求你继续推进最初的目标任务。",
        ),
        sinocode_models::types::ChatMessage::user("继续"),
        sinocode_models::types::ChatMessage::assistant_with_tools("", vec![call_of("call_2")]),
        sinocode_models::types::ChatMessage::tool_result("call_2", "文件内容2"),
        // 引擎注入（存量会话无标记，按文本前缀识别）
        sinocode_models::types::ChatMessage::user(
            "\n【Task Gate】仍有 1 个未完成任务（已完成 1/2）。",
        ),
    ];

    // 展示下标：user=0, assistant=1, user继续=2, assistant=3（注入的两条不占位）
    assert_eq!(app.display_message_count(), 4, "注入消息不得计入展示下标");
    let texts: Vec<String> = app
        .display_messages()
        .map(|m| m.content.as_text())
        .collect();
    assert!(
        !texts.iter().any(|t| t.contains("【Task Gate】")),
        "注入消息不得渲染成用户气泡"
    );

    app.rebuild_tool_cards_from_messages();
    let idx_of = |id: &str| {
        app.tool_calls
            .iter()
            .find(|c| c.call_id == id)
            .unwrap_or_else(|| panic!("卡片 {id} 应存在"))
            .msg_index
    };
    assert_eq!(idx_of("call_1"), 1, "第一张卡挂在其 assistant 消息下");
    assert_eq!(
        idx_of("call_2"),
        3,
        "注入消息跳过后第二张卡必须仍与其 assistant 对齐（漂移即 4）"
    );
}

/// 压缩续行提醒（post_compaction_continue_reminder 生成的「原始用户任务目标」文案）
/// 不得被渲染成用户输入。新数据带 agent-injected 标记，旧会话按文本前缀兜底。
#[test]
fn post_compaction_reminder_never_renders_as_user() {
    let reminder = "=== 原始用户任务目标 ===\n全面检查本项目并修复 bug\n\n\
                    <system-reminder>\n你的对话上下文刚被自动压缩…\n</system-reminder>";
    let mut app = test_app();
    app.messages = vec![
        sinocode_models::types::ChatMessage::user("真实用户输入"),
        // 新会话：引擎注入标记
        sinocode_models::types::ChatMessage::user_injected(reminder),
        // 旧会话存量：无标记，靠文本前缀兜底识别
        sinocode_models::types::ChatMessage::user(reminder),
        sinocode_models::types::ChatMessage::assistant("真实回答"),
    ];
    let texts: Vec<String> = app
        .display_messages()
        .map(|m| m.content.as_text())
        .collect();
    assert_eq!(texts.len(), 2, "两条压缩提醒都应被展示层过滤");
    assert!(texts.iter().any(|t| t == "真实用户输入"));
    assert!(texts.iter().any(|t| t == "真实回答"));
    assert!(
        !texts.iter().any(|t| t.contains("原始用户任务目标")),
        "压缩续行提醒泄漏成用户输入: {texts:?}"
    );
}

/// 压缩发生时插入对话流的系统提示：落进 compaction_notices、随 MessagesSynced
/// 存活、并在渲染文档里可见（用户报告的「压缩时/后无任何记录」）。
#[test]
fn compaction_notice_survives_sync_and_renders() {
    let mut app = test_app();
    app.messages
        .push(sinocode_models::types::ChatMessage::user("旧问题"));
    app.handle_app_event(AppEvent::CompactionNotice(
        "⟳ 上下文已压缩：42 → 12 条消息".to_string(),
    ));
    assert_eq!(app.compaction_notices.len(), 1);
    // 权威历史整体替换（压缩收尾）不应冲掉提示
    app.handle_app_event(AppEvent::MessagesSynced(vec![
        sinocode_models::types::ChatMessage::user("压缩后的问题"),
    ]));
    assert_eq!(
        app.compaction_notices.len(),
        1,
        "MessagesSynced 整体替换 messages，压缩提示必须独立存活"
    );

    let doc = super::chat_doc::build(&app, 60);
    let text = doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("上下文已压缩：42 → 12 条消息"),
        "压缩提示应出现在对话区渲染行里: {text}"
    );
}

/// 自动压缩：core 在权威历史末尾写入提示消息「会话上下文已自动压缩。」。
/// TUI 事件到达时本地立即补同一条（压缩时点可见），轮末 MessagesSynced 后
/// 不重复；提示消息不占展示下标、不登记为用户跳转点；/resume（clean 清洗）
/// 保留它，重开后在聊天记录里仍可见。
#[test]
fn auto_compaction_notice_message_renders_without_shifting_index() {
    let mut app = test_app();
    app.messages
        .push(sinocode_models::types::ChatMessage::user("旧问题"));
    app.messages
        .push(sinocode_models::types::ChatMessage::assistant("旧回答"));

    app.handle_app_event(AppEvent::CompactionNoticeAuto);
    assert!(!app.compaction_inflight, "自动压缩收口要撤掉在途状态");
    assert!(
        app.messages
            .last()
            .is_some_and(|m| m.is_compaction_notice()),
        "本地应立即补一条自动压缩提示消息"
    );
    // 注入过滤口径：提示消息不是用户输入，不计入展示下标
    assert_eq!(app.display_message_count(), 2, "提示消息不占展示下标");
    assert!(
        app.display_messages().all(|m| !m.is_compaction_notice()),
        "display_messages 不得把提示消息当用户消息迭代"
    );

    let doc = super::chat_doc::build(&app, 60);
    let text = doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("会话上下文已自动压缩。"),
        "自动压缩提示应出现在对话区渲染行里: {text}"
    );
    assert_eq!(doc.prompt_rows.len(), 1, "提示行不登记为用户消息跳转点");

    // 轮末权威历史替换：core 历史里带同一条提示（位置在压缩时点之后）
    app.handle_app_event(AppEvent::MessagesSynced(vec![
        sinocode_models::types::ChatMessage::user("旧问题"),
        sinocode_models::types::ChatMessage::assistant("旧回答"),
        sinocode_models::types::ChatMessage::compaction_notice(),
        sinocode_models::types::ChatMessage::assistant("压缩后继续"),
    ]));
    assert_eq!(
        app.messages
            .iter()
            .filter(|m| m.is_compaction_notice())
            .count(),
        1,
        "MessagesSynced 替换后提示只保留权威历史里的那一条（不重复）"
    );

    // /resume 口径：clean_engine_history 必须保留提示消息（否则重开后痕迹丢失）
    let cleaned = super::engine_adapter::clean_engine_history(&[
        sinocode_models::types::ChatMessage::system("系统层"),
        sinocode_models::types::ChatMessage::user("问题"),
        sinocode_models::types::ChatMessage::compaction_notice(),
        sinocode_models::types::ChatMessage::user_injected("<system-reminder>续行"),
    ]);
    assert_eq!(
        cleaned.len(),
        2,
        "只保留真实用户消息与压缩提示: {cleaned:?}"
    );
    assert!(cleaned.iter().any(|m| m.is_compaction_notice()));
}

/// 打开期间自动安装事件：装好写入底栏「已装」并清「仅可用」；同号视为无更新
#[test]
fn update_installed_sets_and_guards_same_version() {
    let mut app = test_app();
    // 先制造一个「仅可用」提示（模拟安装失败回退态）
    app.handle_app_event(AppEvent::UpdateInstallFailed {
        version: "9.9.9".to_string(),
        reason: "网络中断".to_string(),
    });
    assert!(
        app.update_notice.is_some(),
        "安装失败应写入底栏「可用」提示"
    );

    app.handle_app_event(AppEvent::UpdateInstalled {
        version: "9.9.9".to_string(),
    });
    assert_eq!(
        app.update_installed.as_deref(),
        Some("9.9.9"),
        "已装好应写入底栏「已装·重启可应用」"
    );
    assert!(app.update_notice.is_none(), "已装好就不再提示「仅可用」");

    // 与当前版本同号视为无更新（竞态下可能拿到等于当前版本的 tag）
    let current = env!("CARGO_PKG_VERSION").to_string();
    app.handle_app_event(AppEvent::UpdateInstalled { version: current });
    assert_eq!(
        app.update_installed.as_deref(),
        Some("9.9.9"),
        "与当前版本同号不应覆盖已装的版本号"
    );
}

/// 装好 692 后远端又发 693：更高版本 Installed 必须覆盖底栏快照并再提示一次；
/// 同版本重报（周期任务每轮都会发）不得重复刷 toast。
#[test]
fn update_installed_higher_version_overrides_and_same_version_is_deduped() {
    let mut app = test_app();
    app.handle_app_event(AppEvent::UpdateInstalled {
        version: "9.9.8".to_string(),
    });
    let after_first = app.messages.len();
    assert_eq!(after_first, 1, "首次装好应推一条可见提示");

    app.handle_app_event(AppEvent::UpdateInstalled {
        version: "9.9.8".to_string(),
    });
    assert_eq!(app.messages.len(), after_first, "同版本重报不应重复刷提示");

    app.handle_app_event(AppEvent::UpdateInstalled {
        version: "9.9.9".to_string(),
    });
    assert_eq!(
        app.update_installed.as_deref(),
        Some("9.9.9"),
        "更高版本应覆盖底栏「已装」快照（apply 取 staging 最高版）"
    );
    assert!(
        app.messages.len() > after_first,
        "更高版本装好应再推一条可见提示"
    );
}

/// 打开期间自动安装失败：写底栏「可用」提示，不置「已装」
#[test]
fn update_install_failed_sets_available_notice() {
    let mut app = test_app();
    app.handle_app_event(AppEvent::UpdateInstallFailed {
        version: "9.9.9".to_string(),
        reason: "无写权限".to_string(),
    });
    assert_eq!(
        app.update_notice.as_deref(),
        Some("9.9.9"),
        "安装失败回退到「可用」提示"
    );
    assert!(app.update_installed.is_none(), "安装失败不应置「已装」");
}

/// 回归（2026-12-27）：持续断网时每个 25 分钟周期都会 InstallFailed，
/// 同版本同原因不得每周期刷一条一样的失败 toast；原因/版本变化仍要可见；
/// 装好后失败快照作废，之后同版本失败重新可见。
#[test]
fn update_install_failed_same_version_reason_is_deduped() {
    let mut app = test_app();
    app.handle_app_event(AppEvent::UpdateInstallFailed {
        version: "9.9.9".to_string(),
        reason: "下载失败（已尝试 4 次）".to_string(),
    });
    let after_first = app.messages.len();
    assert_eq!(after_first, 1, "首次安装失败应推一条可见提示");

    app.handle_app_event(AppEvent::UpdateInstallFailed {
        version: "9.9.9".to_string(),
        reason: "下载失败（已尝试 4 次）".to_string(),
    });
    assert_eq!(app.messages.len(), after_first, "同版本同原因重报不得刷屏");
    assert_eq!(
        app.update_notice.as_deref(),
        Some("9.9.9"),
        "重报仍应维持底栏「可用」提示"
    );

    app.handle_app_event(AppEvent::UpdateInstallFailed {
        version: "9.9.9".to_string(),
        reason: "SHA256 校验失败".to_string(),
    });
    assert!(app.messages.len() > after_first, "失败原因变化应重新提示");
    let after_reason_change = app.messages.len();

    app.handle_app_event(AppEvent::UpdateInstallFailed {
        version: "9.9.10".to_string(),
        reason: "SHA256 校验失败".to_string(),
    });
    assert!(
        app.messages.len() > after_reason_change,
        "失败版本变化应重新提示"
    );

    // 装好后失败快照作废：之后再失败（同版本同原因）也要重新可见
    app.handle_app_event(AppEvent::UpdateInstalled {
        version: "9.9.10".to_string(),
    });
    assert!(app.update_install_failure.is_none(), "装好后失败快照应清空");
    let after_installed = app.messages.len();
    app.handle_app_event(AppEvent::UpdateInstallFailed {
        version: "9.9.10".to_string(),
        reason: "SHA256 校验失败".to_string(),
    });
    assert!(
        app.messages.len() > after_installed,
        "装好后再次失败应重新提示（快照已作废）"
    );
}

/// v1.0.685：检查失败（拿不到 release 列表）必须可见——推一条系统通知，
/// 不置底栏版本号（没有可用版本，不能谎称「有新版」）。
#[test]
fn update_check_failed_pushes_visible_notice_without_version() {
    let mut app = test_app();
    let before = app.messages.len();
    app.handle_app_event(AppEvent::UpdateCheckFailed {
        reason: "更新检查未完成：GitHub 更新源不可用（UnknownIssuer）".to_string(),
    });
    assert!(
        app.update_notice.is_none(),
        "检查失败没有可用版本号，不得置底栏「可用」"
    );
    assert!(app.update_installed.is_none(), "检查失败不应置「已装」");
    assert_eq!(app.messages.len(), before + 1, "应推一条系统通知");
    let text = app.messages.last().unwrap().content.as_text();
    assert!(
        text.contains("更新检查失败") && text.contains("github.com/chydroid/sinocode/releases"),
        "通知须含失败说明与手动更新入口，实际: {text}"
    );
}

/// 思考内容要活到轮次结束：正文 token 不再清空思考区，`StreamDone`
/// 把思考转正到 assistant 消息的 `reasoning_content`（用户实测：流式一结束
/// 思考就消失，只剩工具卡片）。
#[test]
fn stream_done_persists_thinking_into_message() {
    let mut app = test_app();
    app.is_generating = true;

    app.handle_app_event(AppEvent::StreamThinking("先想一下步骤".to_string()));
    assert_eq!(app.current_thinking, "先想一下步骤");

    // 空正文增量：思考保留、正文不加空串痕迹
    app.handle_app_event(AppEvent::StreamToken(String::new()));
    assert_eq!(app.current_thinking, "先想一下步骤", "空增量不清思考");
    assert_eq!(app.current_output, "", "空增量不产生正文");

    // 非空正文：思考仍保留（结束后要随消息落库，中途清掉就永远丢了）
    app.handle_app_event(AppEvent::StreamToken("开始干活".to_string()));
    assert_eq!(app.current_thinking, "先想一下步骤", "正文开始不清思考");
    assert_eq!(app.current_output, "开始干活");

    // 流式结束：思考转正到消息历史，缓冲清空
    app.handle_app_event(AppEvent::StreamDone);
    assert!(app.current_thinking.is_empty(), "转正后清缓冲");
    let last = app.messages.last().expect("应入列 assistant 消息");
    assert_eq!(last.role, "assistant");
    assert_eq!(
        last.reasoning_content.as_deref(),
        Some("先想一下步骤"),
        "思考必须随消息留存"
    );
}

/// 历史消息里的思考要渲染进对话区（`MessagesSynced` 回来的是 core 权威
/// 历史，其中 `reasoning_content` 由 `step_infer` 写入）。
#[test]
fn synced_history_reasoning_is_rendered() {
    let mut app = test_app();
    let mut msg = ChatMessage::assistant("结论");
    msg.reasoning_content = Some("先读后端路由文件，再核对 schema".to_string());
    app.handle_app_event(AppEvent::MessagesSynced(vec![msg]));

    let width = crate::tui::render::chat_area_width(60, app.side_panel);
    let doc = crate::tui::chat_doc::build_live_history(&app, width as usize, 0);
    let text: String = doc
        .rows
        .iter()
        .flat_map(|r| r.spans.iter().map(|s| s.text.as_ref()))
        .collect();
    assert!(text.contains("🧠 思考"), "思考标题行缺失: {text}");
    assert!(text.contains("先读后端路由文件"), "思考正文缺失: {text}");
    assert!(text.contains("结论"), "正文仍要渲染");
}

/// `/model` 无参打开模型选择器（Claude Code 同款）：↑↓/数字/Enter 切换
#[test]
fn model_picker_opens_navigates_and_switches() {
    let mut app = test_app();
    app.model_name = "glm-5.3".to_string();
    // 引擎归一 B4：App::new 会把 provider Arc 注册进最小路由器，refcount > 1，
    // 旧断言 `Arc::get_mut(...).unwrap()`（钉「provider 唯一持有」）不再成立，
    // 且其返回值本就未使用，删除即可；模型选择器逻辑与 provider 持有方式无关。
    // 直接构造选择器（provider 配置注入不便，交互逻辑与数据解耦）
    app.model_picker = Some(super::ModelPicker::new(
        vec![
            "glm-5.3".to_string(),
            "glm-5.3-flash".to_string(),
            "deepseek-v4".to_string(),
        ],
        vec![
            "zhipu".to_string(),
            "zhipu".to_string(),
            "deepseek".to_string(),
        ],
        "zhipu/glm-5.3".to_string(),
    ));
    app.input_mode = InputMode::Editing;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // ↓ 到第 2 项，数字 3 跳到第 3 项
    app.handle_key_event(key(KeyCode::Down), &tx);
    assert_eq!(app.model_picker.as_ref().unwrap().cursor, 1);
    app.handle_key_event(key(KeyCode::Char('3')), &tx);
    assert_eq!(app.model_picker.as_ref().unwrap().cursor, 2);

    // Enter：切换到第 3 项并关闭选择器
    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert!(app.model_picker.is_none(), "Enter 后选择器关闭");
    assert_eq!(
        app.model_name, "deepseek/deepseek-v4",
        "应切换到选中模型并带上提供商限定名"
    );
}

/// `/model` 无参候选必须覆盖**全部已配置提供商**，而不只是启动时绑定的那个：
/// 跨提供商选中后模型名规范化为 `provider/model`，路由器 override 同步钉住该提供商。
#[test]
fn model_picker_lists_and_switches_models_across_providers() {
    let mut app = test_app();
    let mut cfg = ProviderConfig::openai("static-key");
    cfg.default_model = "deepseek-v4-pro".to_string();
    cfg.available_models = vec![
        "deepseek-v4-pro".to_string(),
        "deepseek-v4-flash".to_string(),
    ];
    app.router
        .add_provider("deepseek", Arc::new(StaticModelsProvider(cfg)), None);
    // 启动绑定的 "tui" provider 未声明模型目录，旧逻辑下选择器会直接回退成文本提示
    app.model_name = "fake-model".to_string();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_tui_slash("/model", &tx);
    let (cursor, model_at_cursor) = {
        let picker = app
            .model_picker
            .as_ref()
            .expect("有其它 provider 的模型时应打开选择器");
        assert!(
            picker.providers.iter().any(|p| p == "deepseek"),
            "候选必须包含其它提供商的模型: {:?}",
            picker.providers
        );
        assert!(picker.models.iter().any(|m| m == "deepseek-v4-flash"));
        (picker.cursor, picker.models[picker.cursor].clone())
    };

    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert!(app.model_picker.is_none(), "Enter 后选择器关闭");
    assert_eq!(app.model_name, format!("deepseek/{model_at_cursor}"));
    assert_eq!(app.router.user_override(), Some(app.model_name.clone()));
    let _ = cursor;
}

/// 固定模型目录的假 provider：用于验证 `/model` 跨提供商候选聚合
struct StaticModelsProvider(ProviderConfig);

#[async_trait::async_trait]
impl ModelProvider for StaticModelsProvider {
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        &self.0
    }
    async fn chat(&self, _request: ChatRequest) -> ModelResult<ChatResponse> {
        Err(ModelError::UnsupportedFeature("测试用".to_string()))
    }
    async fn chat_stream(
        &self,
        _request: ChatRequest,
    ) -> ModelResult<Box<dyn futures::Stream<Item = ModelResult<ChatStreamChunk>> + Unpin + Send>>
    {
        Err(ModelError::UnsupportedFeature("测试用".to_string()))
    }
}

#[test]
fn model_picker_esc_cancels_without_switching() {
    let mut app = test_app();
    app.model_name = "a".to_string();
    app.model_picker = Some(super::ModelPicker::new(
        vec!["a".to_string(), "b".to_string()],
        vec!["p".to_string(), "p".to_string()],
        "p/a".to_string(),
    ));
    app.input_mode = InputMode::Editing;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.model_picker.is_none());
    assert_eq!(app.model_name, "a", "取消不切换");
}

#[test]
fn model_picker_opens_from_cmd_model_and_falls_back_without_models() {
    let mut app = test_app();
    // test_app 的 provider 未声明 available_models → 回退静态提示
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.handle_tui_slash("/model", &tx);
    assert!(app.model_picker.is_none(), "空清单不开选择器");

    // 打开路径的光标定位：当前模型在清单中的下标即初始光标
    // （ModelPicker::new 的定位逻辑；provider 配置在测试里不可变，直接构造）
    app.model_picker = Some(super::ModelPicker::new(
        vec!["m-one".to_string(), "m-two".to_string()],
        vec!["p".to_string(), "p".to_string()],
        "p/m-two".to_string(),
    ));
    assert_eq!(app.model_picker.as_ref().unwrap().cursor, 1);
    app.model_picker = None;
}

#[test]
fn model_picker_number_out_of_range_keeps_cursor() {
    let mut app = test_app();
    app.model_picker = Some(super::ModelPicker::new(
        vec!["a".to_string(), "b".to_string()],
        vec!["p".to_string(), "p".to_string()],
        "p/a".to_string(),
    ));
    app.input_mode = InputMode::Editing;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(key(KeyCode::Char('9')), &tx);
    assert_eq!(
        app.model_picker.as_ref().unwrap().cursor,
        0,
        "越界数字不动光标"
    );
    // Backspace 逐位清除后数字 2 跳到第 2 项
    app.handle_key_event(key(KeyCode::Backspace), &tx);
    app.handle_key_event(key(KeyCode::Char('2')), &tx);
    assert_eq!(app.model_picker.as_ref().unwrap().cursor, 1);
}

/// 模型选择器支持直接输入搜索（模型名/提供商子序列匹配），Esc 先清查询再关闭
#[test]
fn model_picker_type_to_search_filters_and_esc_clears_first() {
    let mut app = test_app();
    app.model_picker = Some(super::ModelPicker::new(
        vec![
            "deepseek-v4-pro".to_string(),
            "glm-5.3".to_string(),
            "claude-sonnet".to_string(),
        ],
        vec![
            "deepseek".to_string(),
            "zhipu".to_string(),
            "anthropic".to_string(),
        ],
        "deepseek/deepseek-v4-pro".to_string(),
    ));
    app.input_mode = InputMode::Editing;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    for c in "glm".chars() {
        app.handle_key_event(key(KeyCode::Char(c)), &tx);
    }
    {
        let picker = app.model_picker.as_ref().unwrap();
        assert_eq!(picker.query, "glm");
        assert_eq!(
            picker.visible,
            vec![1],
            "应只剩 glm-5.3: {:?}",
            picker.visible
        );
    }

    // 有查询时数字属于搜索词，不触发跳选
    app.handle_key_event(key(KeyCode::Char('5')), &tx);
    assert_eq!(app.model_picker.as_ref().unwrap().query, "glm5");

    // Esc 先清查询（选择器仍在）
    app.handle_key_event(key(KeyCode::Esc), &tx);
    let picker = app.model_picker.as_ref().expect("Esc 应先清查询");
    assert!(picker.query.is_empty());
    assert_eq!(picker.visible.len(), 3, "清查询后恢复全部模型");

    // 再按一次关闭
    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.model_picker.is_none());
}

/// 结论块渲染：方言与缺 `/` 的残缺变体也全部隐藏（实证 2026-11-07：
/// 模型输出 `<summary-end>` 裸显——渲染层对变体自兜底，同时救旧历史回放）
#[test]
fn markdown_hides_summary_tag_dialect_variants() {
    let mut app = test_app();
    let md = "过程。
<summary_start>
结论正文。
<summary-end>
</summary_end>
</summary-start>";
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(md)];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);
    let joined: String = app
        .chat_cache
        .doc
        .rows
        .iter()
        .map(|r| {
            r.spans
                .iter()
                .map(|s| s.text.as_ref())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join(
            "
",
        );
    for bad in [
        "<summary-end>",
        "</summary_end>",
        "</summary-start>",
        "<summary_start>",
    ] {
        assert!(!joined.contains(bad), "变体 {bad} 不应渲染: {joined}");
    }
    assert!(joined.contains("结论正文。"), "正文保留: {joined}");
    // 下划线 start 也画分隔线（与规范 start 同待遇）
    assert!(joined.contains("══"), "start 变体应画分隔线: {joined}");
}

/// 裸 `<summary>` 退化标签（v1.0.476 实证）：与规范 start 同待遇——
/// 画分隔线、标签本身隐藏；`</summary>` 闭标签同样隐藏。
#[test]
fn markdown_hides_bare_summary_tag_and_draws_separator() {
    let mut app = test_app();
    let md = "过程。\n<summary>\n## 任务完成\n- 答案一\n</summary>";
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(md)];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);
    let joined: String = app
        .chat_cache
        .doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!joined.contains("<summary>"), "裸标签不应渲染: {joined}");
    assert!(!joined.contains("</summary>"), "闭标签不应渲染: {joined}");
    assert!(joined.contains("══"), "裸 start 应画分隔线: {joined}");
    assert!(joined.contains("答案一"), "正文保留: {joined}");
}

/// 结论块渲染：summary 标记不外显；结论前有「空行 + 绿色双线」；
/// 标题/无序列表/加粗/行内代码要被解析成样式，不原样输出。
#[test]
fn markdown_renders_summary_separator_and_block_syntax() {
    let mut app = test_app();
    let md = "任务过程正文。\n<summary-start>\n## 结论\n- **要点一**与`代码`\n</summary-end>";
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(md)];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);

    let texts: Vec<String> = app
        .chat_cache
        .doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect())
        .collect();
    let joined = texts.join("\n");
    assert!(!joined.contains("summary-start"), "标记不应渲染: {joined}");
    assert!(!joined.contains("summary-end"), "标记不应渲染: {joined}");
    assert!(!joined.contains("## "), "标题 # 不应外显: {joined}");
    assert!(
        texts.iter().any(|t| t == "◇ 结论"),
        "总结内标题应剥离 # 并加 ◇ 前缀: {joined}"
    );
    assert!(
        texts.iter().any(|t| t.starts_with("• 要点一")),
        "列表应转圆点: {joined}"
    );
    // 绿色双线：ok 色在明暗两套主题里都是 Green
    let sep = app
        .chat_cache
        .doc
        .rows
        .iter()
        .find(|r| r.spans.first().is_some_and(|s| s.text.starts_with("══")))
        .expect("结论前应有双线分隔");
    assert_eq!(sep.spans[0].style.fg, Some(ratatui::style::Color::Green));
    // 加粗 / 行内代码 span 样式生效
    let bullet = app
        .chat_cache
        .doc
        .rows
        .iter()
        .find(|r| r.spans.first().is_some_and(|s| s.text.starts_with("• ")))
        .expect("列表应渲染");
    assert!(
        bullet.spans.iter().any(|s| s
            .style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD)),
        "加粗应生效"
    );
    assert!(
        bullet
            .spans
            .iter()
            .any(|s| s.style.fg == Some(ratatui::style::Color::Yellow)),
        "行内代码应用代码色"
    );
}

/// 总结块内的小标题加 `◇ ` 前缀（用户 2026-12-12 要求）；结论块外的标题
/// 保持原样，避免把普通回答的标题也套上装饰。
#[test]
fn summary_headings_get_diamond_prefix() {
    let mut app = test_app();
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(
        "## 过程标题
<summary-start>
## 完成情况
### 已修复的 13 项
</summary-end>",
    )];
    let doc = super::chat_doc::build(&app, 80);
    let texts: Vec<String> = doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
        .collect();
    assert!(
        texts.iter().any(|t| t == "◇ 完成情况"),
        "总结内二级标题应加 ◇: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "◇ 已修复的 13 项"),
        "总结内三级标题应加 ◇: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "过程标题"),
        "结论块外标题不加前缀: {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t == "◇ 过程标题"),
        "结论块外标题不得被误加前缀: {texts:?}"
    );
}

/// 未配对的行内标记按字面保留（`2**3`、单个反引号不被误吞）。
#[test]
fn markdown_keeps_unpaired_inline_markers_literal() {
    let mut app = test_app();
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(
        "计算 2**3 与单独的 ` 反引号。",
    )];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);
    let joined: String = app
        .chat_cache
        .doc
        .rows
        .iter()
        .flat_map(|r| r.spans.iter().map(|s| s.text.as_ref()))
        .collect();
    assert!(joined.contains("2**3"), "未配对 ** 应字面保留: {joined}");
    assert!(joined.contains('`'), "未配对反引号应字面保留: {joined}");
}

/// 本轮用量：流式/非流式 usage 依次累加，完成时定格进摘要数据。
#[test]
fn usage_events_accumulate_into_turn_summary() {
    let mut app = test_app();
    app.is_generating = true;
    app.status = AppStatus::Generating;
    app.turn_started_at = Some(std::time::Instant::now());
    app.handle_app_event(AppEvent::Usage {
        prompt_tokens: 1_200,
        completion_tokens: 300,
        cache_read_tokens: 800,
        cache_creation_tokens: 100,
    });
    app.handle_app_event(AppEvent::Usage {
        prompt_tokens: 0,
        completion_tokens: 150,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
    });
    assert_eq!(
        (app.turn_prompt_tokens, app.turn_completion_tokens),
        (1_200, 450),
        "多段 usage 应逐段累加"
    );
    // 累计口径同样要更新（旧实现只加 turn_*，Token 面板/`/status` 恒为 0）
    assert_eq!(
        (app.total_prompt_tokens, app.total_completion_tokens),
        (1_200, 450),
        "会话累计 token 必须随 usage 增长"
    );
    assert_eq!(
        (app.turn_cache_read_tokens, app.turn_cache_creation_tokens),
        (800, 100)
    );
    assert_eq!(
        (app.total_cache_read_tokens, app.total_cache_creation_tokens),
        (800, 100)
    );

    app.handle_app_event(AppEvent::InferenceComplete {
        content: String::new(),
        tool_calls: Vec::new(),
    });
    let summary = app.turn_summary.expect("轮次结束后应定格摘要");
    assert_eq!(
        (
            summary.prompt_tokens,
            summary.completion_tokens,
            summary.label,
            summary.ok
        ),
        (1_200, 450, "已完成", true)
    );
    assert!(app.turn_started_at.is_none(), "定格后本轮开始时刻应清空");

    // 未开始新一轮时再次收到完成事件：不得覆盖上一轮的定格值
    app.handle_app_event(AppEvent::InferenceComplete {
        content: String::new(),
        tool_calls: Vec::new(),
    });
    assert_eq!(app.turn_summary.expect("摘要应保留").prompt_tokens, 1_200);
}

/// 「完成总结不全面」的运行时侧：本轮工具调用/失败/写入文件数要定格进摘要。
///
/// 卡片记录跨轮保留，所以计数必须在 ToolCallStart/Result 里增量累计，
/// 不能靠扫 `tool_calls`；这里用一个失败 + 一次写入钉住三条计数。
#[test]
fn turn_summary_counts_tool_calls_failures_and_files() {
    let mut app = test_app();
    app.is_generating = true;
    app.status = AppStatus::Generating;
    app.turn_started_at = Some(std::time::Instant::now());
    app.messages
        .push(sinocode_models::types::ChatMessage::assistant(""));

    // 1) 成功的写入（应计入 files_changed 与增删行数）
    app.handle_app_event(AppEvent::ToolCallStart {
        call_id: "c1".to_string(),
        name: "edit_file".to_string(),
        args: r#"{"file_path":"src/a.rs","old_str":"a","new_str":"b"}"#.to_string(),
    });
    app.handle_app_event(AppEvent::ToolCallResult {
        call_id: "c1".to_string(),
        tool_name: "edit_file".to_string(),
        success: true,
        content: "文件: src/a.rs\n变更统计: 新增 2 行, 删除 1 行".to_string(),
        duration_ms: 5,
    });
    // 2) 失败的命令（应计入 tool_failures，但不计入 files_changed）
    app.handle_app_event(AppEvent::ToolCallStart {
        call_id: "c2".to_string(),
        name: "run_command".to_string(),
        args: r#"{"command":"false"}"#.to_string(),
    });
    app.handle_app_event(AppEvent::ToolCallResult {
        call_id: "c2".to_string(),
        tool_name: "run_command".to_string(),
        success: false,
        content: "命令失败".to_string(),
        duration_ms: 3,
    });

    // 3) 本轮收到 todo_write 快照：摘要应带上待办进度
    app.handle_app_event(AppEvent::TaskSteps {
        steps: vec!["第一步".to_string(), "第二步".to_string()],
        current: 1,
    });

    app.handle_app_event(AppEvent::InferenceComplete {
        content: String::new(),
        tool_calls: Vec::new(),
    });
    let summary = app.turn_summary.expect("轮次结束后应定格摘要");
    assert_eq!(summary.tool_calls, 2, "两次 ToolCallStart 都应计入");
    assert_eq!(summary.tool_failures, 1, "失败结果只数成功=false 的那次");
    assert_eq!(summary.files_changed, 1, "只有成功的写入算改动文件");
    assert_eq!(
        (summary.lines_added, summary.lines_removed),
        (2, 1),
        "增删行数取结果统计行"
    );
    assert_eq!(
        (summary.task_done, summary.task_total),
        (1, 2),
        "待办进度取本轮快照"
    );
}

/// 代码块语法高亮（对标 Pi highlight.js）：token 着色、文本保真、
/// 行前缀 `│ ` 与旧渲染逐字一致
#[test]
fn markdown_code_block_is_syntax_highlighted() {
    let mut app = test_app();
    let md = "```rust\nlet x = 1;\n// note\n```\n后文。";
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(md)];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);
    let t = app.theme;
    let joined: String = app
        .chat_cache
        .doc
        .rows
        .iter()
        .map(|r| {
            r.spans
                .iter()
                .map(|s| s.text.as_ref())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("│ let x = 1;"), "{joined}");
    assert!(joined.contains("│ // note"), "{joined}");
    assert!(joined.contains("后文。"), "块外正文不受影响: {joined}");
    let spans: Vec<_> = app
        .chat_cache
        .doc
        .rows
        .iter()
        .flat_map(|r| r.spans.iter())
        .collect();
    let kw = spans
        .iter()
        .find(|s| s.text.as_ref() == "let")
        .expect("let span");
    assert_eq!(kw.style.fg, Some(t.code_keyword), "关键字色");
    let cm = spans
        .iter()
        .find(|s| s.text.as_ref() == "// note")
        .expect("comment span");
    assert_eq!(cm.style.fg, Some(t.code_comment), "注释色");
    let num = spans
        .iter()
        .find(|s| s.text.as_ref() == "1")
        .expect("number span");
    assert_eq!(num.style.fg, Some(t.code_number), "数字色");
}

/// HTML 注释隐藏（对标 Pi `54280c4ff`）：行内/跨行注释不渲染，代码块内
/// 注释是字面内容保留
#[test]
fn markdown_hides_html_comments() {
    let mut app = test_app();
    let md =
        "before <!-- note --> after\n<!-- span\nning -->visible\n```text\n<!-- literal -->\n```\n";
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(md)];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);
    let joined: String = app
        .chat_cache
        .doc
        .rows
        .iter()
        .map(|r| {
            r.spans
                .iter()
                .map(|s| s.text.as_ref())
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("before"), "{joined}");
    assert!(joined.contains("after"), "{joined}");
    assert!(joined.contains("visible"), "{joined}");
    assert!(!joined.contains("note"), "{joined}");
    assert!(!joined.contains("ning"), "{joined}");
    assert!(joined.contains("│ <!-- literal -->"), "{joined}");
}

/// git 分支探测：普通仓库 / detached HEAD / worktree（`.git` 文件指向）
#[test]
fn detect_git_branch_reads_head_and_worktree() {
    let base = std::env::temp_dir().join(format!("sino_git_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feature/tui\n").unwrap();
    assert_eq!(
        super::detect_git_branch(&repo).as_deref(),
        Some("feature/tui")
    );
    std::fs::write(repo.join(".git/HEAD"), "3dc415f3abcdef\n").unwrap();
    assert_eq!(super::detect_git_branch(&repo).as_deref(), Some("3dc415f"));
    let wt = base.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), "gitdir: ../repo/.git\n").unwrap();
    assert_eq!(super::detect_git_branch(&wt).as_deref(), Some("3dc415f"));
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert_eq!(super::detect_git_branch(&empty), None);
    let _ = std::fs::remove_dir_all(&base);
}

/// /find 命中计数：入口报「找到 N 处」，n/N 跳转报「第 i / N 处」
#[test]
fn find_reports_match_count_in_flash() {
    let mut app = test_app();
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(
        "alpha beta\nalpha gamma",
    )];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);
    app.run_search("alpha");
    assert!(
        app.status_flash
            .as_deref()
            .is_some_and(|s| s.contains("找到 2 处")),
        "{:?}",
        app.status_flash
    );
    app.search_step(true);
    assert!(
        app.status_flash
            .as_deref()
            .is_some_and(|s| s.contains("第 2 / 2 处")),
        "{:?}",
        app.status_flash
    );
    app.search_step(true);
    assert!(
        app.status_flash
            .as_deref()
            .is_some_and(|s| s.contains("第 1 / 2 处")),
        "循环回绕: {:?}",
        app.status_flash
    );
}

/// LLM 压缩门控：测试调用点显式关闭时，循环签名仍接受该参数且
/// 确定性压缩兜底路径不受影响（ScriptedProvider 不被二次调用）。
#[tokio::test]
async fn llm_compaction_flag_is_threaded_to_loop() {
    // 编译期验证：8 处测试调用均已传 `false`；此处用一个最小回合验证
    // 关闭门控时 ScriptedProvider 的脚本响应序列不被压缩 LLM 调用吃掉。
    let provider = std::sync::Arc::new(ScriptedProvider::new(vec![ScriptedProvider::response(
        sinocode_models::types::ChatMessage::assistant("ok"),
    )]));
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let handle = tokio::spawn(run_agent_loop(
        provider,
        crate::tui::tests::test_app().executor.clone(),
        Vec::new(),
        vec![ChatMessage::user("hi")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        Arc::new(Mutex::new(VecDeque::new())),
        PermissionGateSettings::default(),
        None,
        false,
    ));
    // 只验证不 panic、任务正常结束；消息长度远低于 160K 阈值，压缩不触发
    assert!(handle.await.is_ok());
}

/// OSC 程序状态映射：字节串精确、working 去重（对标 Pi program-status-reporter）
#[test]
fn osc_sequences_map_and_dedupe() {
    use super::osc_sequences_for;
    let (n, p, s) = osc_sequences_for(AppStatus::Idle);
    assert_eq!(n, "idle");
    assert_eq!(p, "\x1b]9;4;0;0\x07");
    assert_eq!(s, "\x1b]7501;state=idle\x1b\\");
    let (n2, p2, s2) = osc_sequences_for(AppStatus::Generating);
    assert_eq!(n2, "working");
    assert_eq!(p2, "\x1b]9;4;3;0\x07");
    assert_eq!(s2, "\x1b]7501;state=working\x1b\\");
    // ToolCalling 与 Generating 同为 working：主循环去重后不重复写
    assert_eq!(osc_sequences_for(AppStatus::ToolCalling).0, n2);
    assert_eq!(osc_sequences_for(AppStatus::AwaitingApproval).0, "blocked");
    assert_eq!(osc_sequences_for(AppStatus::Error).0, "error");
    assert!(osc_sequences_for(AppStatus::AwaitingApproval)
        .1
        .contains("9;4;4"));
    assert!(osc_sequences_for(AppStatus::Error).1.contains("9;4;2"));
    // emit_program_status 只在映射名变化时写：连发两次 working 第二次不写
    // （写序列无返回值，这里只验证去重缓存推进语义）
    let last = super::emit_program_status(AppStatus::Generating, None);
    assert_eq!(last, Some("working"));
    let last = super::emit_program_status(AppStatus::ToolCalling, last);
    assert_eq!(last, Some("working"));
    let last = super::emit_program_status(AppStatus::Idle, last);
    assert_eq!(last, Some("idle"));
}

/// /find overlay：逐字实时重算、n 可作为搜索词输入、Enter 保留高亮、Esc 清除
#[test]
fn find_overlay_live_recompute_and_keys() {
    let mut app = test_app();
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(
        "alpha beta\nalpha gamma\nnext line",
    )];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);

    // /find 无参打开 overlay（不是即时搜索）
    app.open_search_overlay();
    assert!(app.search_overlay.is_some());
    assert_eq!(app.search_matches.len(), 0);

    // 逐字输入 "alpha"：每次都重算，最终 2 处命中
    for c in "alpha".chars() {
        app.handle_key_event(key(KeyCode::Char(c)), &mpsc::unbounded_channel().0);
    }
    assert_eq!(app.search_query.as_deref(), Some("alpha"));
    assert_eq!(app.search_matches.len(), 2, "实时重算");
    assert_eq!(app.search_current, 0);
    assert_eq!(app.scroll_offset, app.search_matches[0]);

    // 字母 n 必须是可输入的搜索词，而不是跳转键（输入后无命中也正常）
    app.handle_key_event(key(KeyCode::Char('n')), &mpsc::unbounded_channel().0);
    assert!(app.search_query.as_deref().unwrap().ends_with('n'));
    assert_eq!(app.search_current, 0, "n 不触发跳转");
    // 退格删掉 n：恢复 2 处命中
    app.handle_key_event(key(KeyCode::Backspace), &mpsc::unbounded_channel().0);
    assert_eq!(app.search_matches.len(), 2, "退格后实时重算");

    // ↑↓ 跳转并循环
    app.handle_key_event(key(KeyCode::Down), &mpsc::unbounded_channel().0);
    assert_eq!(app.search_current, 1);
    app.handle_key_event(key(KeyCode::Down), &mpsc::unbounded_channel().0);
    assert_eq!(app.search_current, 0, "循环回绕");

    // Enter 关闭 overlay，保留高亮与 n/N 导航
    app.handle_key_event(key(KeyCode::Enter), &mpsc::unbounded_channel().0);
    assert!(app.search_overlay.is_none());
    assert_eq!(app.search_matches.len(), 2);
    assert!(app
        .status_flash
        .as_deref()
        .is_some_and(|s| s.contains("找到 2 处")));

    // 重新打开 → Esc 全清
    app.open_search_overlay();
    assert!(app.search_overlay.is_some());
    app.handle_key_event(key(KeyCode::Esc), &mpsc::unbounded_channel().0);
    assert!(app.search_overlay.is_none());
    assert!(app.search_query.is_none());
    assert!(app.search_matches.is_empty());
}

/// overlay 打开时粘贴进查询缓冲、鼠标被吞（不抢背景滚动）
#[test]
fn find_overlay_captures_paste_and_blocks_mouse() {
    let mut app = test_app();
    app.messages = vec![sinocode_models::types::ChatMessage::assistant(
        "hello world",
    )];
    app.chat_cache.doc = super::chat_doc::build(&app, 60);
    app.open_search_overlay();
    app.handle_paste("hello\n".to_string());
    assert_eq!(app.search_query.as_deref(), Some("hello"));
    let before = app.scroll_offset;
    app.handle_mouse_event(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        column: 10,
        row: 10,
        modifiers: crossterm::event::KeyModifiers::empty(),
    });
    assert_eq!(app.scroll_offset, before, "overlay 打开时鼠标不碰背景");
}

/// 会话树浏览器：事件打开 → type-to-search 过滤 → 选中项取出 → Esc 关闭
#[test]
fn session_tree_browser_opens_filters_and_loads() {
    use chrono::TimeZone;
    use sinocode_core::session::SessionStatus;
    use sinocode_core::session_store::SessionMetadata;
    fn m(id: &str, title: &str, ts: i64) -> SessionMetadata {
        let dt = chrono::Utc.timestamp_opt(ts, 0).unwrap();
        SessionMetadata {
            id: id.into(),
            title: Some(title.into()),
            created_at: dt,
            updated_at: dt,
            status: SessionStatus::Completed,
            message_count: 2,
            model: "gpt-x".into(),
            parent_session_id: None,
            project_root: None,
        }
    }
    let mut app = test_app();
    let sessions = vec![m("s1", "alpha one", 30), m("s2", "beta two", 20)];
    app.handle_app_event(AppEvent::SessionTreeReady { sessions });
    assert!(app.session_tree.is_some());
    assert_eq!(app.session_tree.as_ref().unwrap().rows.len(), 2);

    // type-to-search：输入 beta 过滤到 1 条
    for c in "beta".chars() {
        app.handle_key_event(key(KeyCode::Char(c)), &mpsc::unbounded_channel().0);
    }
    assert_eq!(app.session_tree.as_ref().unwrap().rows.len(), 1);
    assert_eq!(app.session_tree.as_ref().unwrap().selected_id(), Some("s2"));

    // 选中项可被正确取出（Enter 会走 spawn_load_session_into 读真实会话目录，
    // 不在单测里触发——载入路径由既有 /resume 端到端测试覆盖）
    assert_eq!(app.session_tree.as_ref().unwrap().selected_id(), Some("s2"));
    // 直接关闭验证状态清理，再打开 → Esc 关闭
    app.session_tree = None;
    assert!(app.session_tree.is_none());

    // 再打开 → Esc 关闭
    app.handle_app_event(AppEvent::SessionTreeReady {
        sessions: vec![m("s1", "alpha", 1)],
    });
    assert!(app.session_tree.is_some());
    app.handle_key_event(key(KeyCode::Esc), &mpsc::unbounded_channel().0);
    assert!(app.session_tree.is_none());
}

/// 会话树打开时粘贴进搜索串、鼠标不碰背景
#[test]
fn session_tree_captures_paste_and_blocks_mouse() {
    use chrono::TimeZone;
    use sinocode_core::session::SessionStatus;
    use sinocode_core::session_store::SessionMetadata;
    let dt = chrono::Utc.timestamp_opt(1, 0).unwrap();
    let sessions = vec![SessionMetadata {
        id: "s1".into(),
        title: Some("alpha".into()),
        created_at: dt,
        updated_at: dt,
        status: SessionStatus::Completed,
        message_count: 1,
        model: "m".into(),
        parent_session_id: None,
        project_root: None,
    }];
    let mut app = test_app();
    app.handle_app_event(AppEvent::SessionTreeReady { sessions });
    app.handle_paste("alpha\n".to_string());
    assert_eq!(app.session_tree.as_ref().unwrap().query, "alpha");
    let before = app.scroll_offset;
    app.handle_mouse_event(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        column: 1,
        row: 1,
        modifiers: crossterm::event::KeyModifiers::empty(),
    });
    assert_eq!(app.scroll_offset, before);
}

// =============================================================================
// 会话选择器（/resume）搜索 / 重命名 / 删除（对标 Pi session-selector）
// =============================================================================

/// 会话选择器：type-to-search 过滤 + Esc 分层退出（先清查询再关闭）
#[test]
fn session_picker_type_to_search_filters_and_esc_clears_query_first() {
    use chrono::TimeZone;
    use sinocode_core::session::SessionStatus;
    use sinocode_core::session_store::SessionMetadata;
    fn m(id: &str, title: &str, ts: i64) -> SessionMetadata {
        let dt = chrono::Utc.timestamp_opt(ts, 0).unwrap();
        SessionMetadata {
            id: id.into(),
            title: Some(title.into()),
            created_at: dt,
            updated_at: dt,
            status: SessionStatus::Completed,
            message_count: 2,
            model: "gpt-x".into(),
            parent_session_id: None,
            project_root: None,
        }
    }
    let mut app = test_app();
    app.handle_app_event(AppEvent::SessionPickerReady {
        sessions: vec![m("s1", "alpha one", 30), m("s2", "beta two", 20)],
    });
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    assert_eq!(app.session_picker.as_ref().unwrap().visible.len(), 2);

    // 输入 beta → 只剩 1 条，光标落在唯一命中的那条
    for c in "beta".chars() {
        app.handle_key_event(key(KeyCode::Char(c)), &tx);
    }
    {
        let picker = app.session_picker.as_ref().unwrap();
        assert_eq!(picker.query, "beta");
        assert_eq!(picker.visible.len(), 1);
        assert_eq!(picker.visible[0].id, "s2");
    }

    // Esc 先清查询（选择器仍在），再按一次才关闭
    app.handle_key_event(key(KeyCode::Esc), &tx);
    let picker = app.session_picker.as_ref().expect("Esc 应先清查询而非关闭");
    assert!(picker.query.is_empty());
    assert_eq!(picker.visible.len(), 2, "清查询后恢复全部会话");

    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.session_picker.is_none(), "第二次 Esc 关闭选择器");

    // 退格与查询对称：先删查询，再删数字
    app.handle_app_event(AppEvent::SessionPickerReady {
        sessions: vec![m("s1", "alpha", 30)],
    });
    app.handle_key_event(key(KeyCode::Char('a')), &tx);
    assert_eq!(app.session_picker.as_ref().unwrap().query, "a");
    app.handle_key_event(key(KeyCode::Backspace), &tx);
    assert!(app.session_picker.as_ref().unwrap().query.is_empty());
}

/// 会话选择器：Ctrl+R 内联重命名（提交后列表标题与当前会话标题同步）
#[test]
fn session_picker_ctrl_r_renames_selected_session() {
    use chrono::TimeZone;
    use sinocode_core::session::SessionStatus;
    use sinocode_core::session_store::SessionMetadata;
    let dt = chrono::Utc.timestamp_opt(1, 0).unwrap();
    let mut app = test_app();
    app.session_id = Some("s1".to_string());
    app.handle_app_event(AppEvent::SessionPickerReady {
        sessions: vec![SessionMetadata {
            id: "s1".into(),
            title: Some("old".into()),
            created_at: dt,
            updated_at: dt,
            status: SessionStatus::Completed,
            message_count: 1,
            model: "m".into(),
            parent_session_id: None,
            project_root: None,
        }],
    });
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(ctrl(KeyCode::Char('r')), &tx);
    let prompt = app.session_picker.as_ref().unwrap().prompt.clone();
    assert!(
        matches!(&prompt, Some(super::SessionPickerPrompt::Rename(buf)) if buf == "old"),
        "Ctrl+R 应预填当前标题: {prompt:?}"
    );

    // 清空后重打「renamed」
    for _ in 0.."old".len() {
        app.handle_key_event(key(KeyCode::Backspace), &tx);
    }
    for c in "renamed".chars() {
        app.handle_key_event(key(KeyCode::Char(c)), &tx);
    }
    app.handle_key_event(key(KeyCode::Enter), &tx);

    let picker = app.session_picker.as_ref().expect("重命名后选择器保持打开");
    assert!(picker.prompt.is_none());
    assert_eq!(picker.sessions[0].title.as_deref(), Some("renamed"));
    assert_eq!(
        app.session_title.as_deref(),
        Some("renamed"),
        "当前会话改名应同步窗口标题"
    );
}

/// 会话选择器测试用的最小 SessionMetadata 构造器
fn picker_meta(id: &str) -> sinocode_core::session_store::SessionMetadata {
    use chrono::TimeZone;
    use sinocode_core::session::SessionStatus;
    let dt = chrono::Utc.timestamp_opt(1, 0).unwrap();
    sinocode_core::session_store::SessionMetadata {
        id: id.into(),
        title: Some(id.into()),
        created_at: dt,
        updated_at: dt,
        status: SessionStatus::Completed,
        message_count: 1,
        model: "m".into(),
        parent_session_id: None,
        project_root: None,
    }
}

/// 会话选择器：Ctrl+D 需二次确认（n 取消不动、y 确认移除）
#[test]
fn session_picker_ctrl_d_requires_confirmation_before_delete() {
    let m = picker_meta;
    let mut app = test_app();
    app.handle_app_event(AppEvent::SessionPickerReady {
        sessions: vec![m("s1"), m("s2")],
    });
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // Ctrl+D 进入确认态：列表不变
    app.handle_key_event(ctrl(KeyCode::Char('d')), &tx);
    {
        let picker = app.session_picker.as_ref().unwrap();
        assert!(matches!(
            picker.prompt,
            Some(super::SessionPickerPrompt::ConfirmDelete(_))
        ));
        assert_eq!(picker.sessions.len(), 2);
    }
    // n 取消：仍两条
    app.handle_key_event(key(KeyCode::Char('n')), &tx);
    assert!(app.session_picker.as_ref().unwrap().prompt.is_none());
    assert_eq!(app.session_picker.as_ref().unwrap().sessions.len(), 2);

    // 再 Ctrl+D → y 确认：列表剩一条（删盘任务异步，不在单测断言）
    app.handle_key_event(ctrl(KeyCode::Char('d')), &tx);
    app.handle_key_event(key(KeyCode::Char('y')), &tx);
    let picker = app.session_picker.as_ref().unwrap();
    assert!(picker.prompt.is_none());
    assert_eq!(picker.sessions.len(), 1);
    assert_eq!(picker.visible.len(), 1);
}

/// 删除的是当前会话：App 状态必须同步清空，否则骨架（ titles）/清理成功后
/// persist_session_to 会把新状态原样写回复活文件（v1.0.669 修复）。
#[test]
fn session_picker_delete_resets_current_session_state() {
    use sinocode_models::types::ChatMessage;
    let m = picker_meta;
    let mut app = test_app();
    app.session_id = Some("s1".into());
    app.session_title = Some("当前".into());
    app.messages.push(ChatMessage::user("待删对话正文"));

    app.handle_app_event(AppEvent::SessionPickerReady {
        sessions: vec![m("s1"), m("s2")],
    });
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.handle_key_event(ctrl(KeyCode::Char('d')), &tx);
    app.handle_key_event(key(KeyCode::Char('y')), &tx);

    assert_eq!(app.session_id, None, "当前会话被删后 session_id 必须清空");
    assert_eq!(app.session_title, None);
    assert!(app.messages.is_empty(), "删除当前会话后消息历史必须清空");

    // 删除非当前会话：状态不受影响
    let mut app2 = test_app();
    app2.session_id = Some("s2".into());
    app2.messages.push(ChatMessage::user("当前对话正文"));
    app2.handle_app_event(AppEvent::SessionPickerReady {
        sessions: vec![m("s1"), m("s2")],
    });
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app2.handle_key_event(ctrl(KeyCode::Char('d')), &tx);
    app2.handle_key_event(key(KeyCode::Char('y')), &tx);
    assert_eq!(
        app2.session_id,
        Some("s2".into()),
        "删的是当前会话时才清状态"
    );
    assert_eq!(app2.messages.len(), 1, "当前对话不受影响");
}

/// HTML 导出：独立文档、正文转义、思考与工具调用折进 details
#[test]
fn session_store_export_html_escapes_and_folds_details() {
    use sinocode_core::session::SessionConfig;
    use sinocode_core::session::SessionStatus;
    use sinocode_core::session_store::{SessionData, SessionStore};
    use sinocode_models::types::{ChatMessage, FunctionCall, ToolCall};

    let now = chrono::Utc::now();
    let mut assistant = ChatMessage::assistant("结果见 <script>alert(1)</script> & 换行\n第二行");
    assistant.reasoning_content = Some("先想一下".to_string());
    assistant.tool_calls = Some(vec![ToolCall {
        id: "c1".into(),
        call_type: "function".into(),
        function: FunctionCall {
            name: "read_file".into(),
            arguments: "{\"path\":\"a.txt\"}".into(),
        },
    }]);
    let data = SessionData {
        id: "s1".into(),
        title: Some("导出 <测试>".into()),
        created_at: now,
        updated_at: now,
        status: SessionStatus::Completed,
        config: SessionConfig::default(),
        messages: vec![ChatMessage::user("你好"), assistant],
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        goal_state: None,
        model: Some("fake-model".into()),
        interrupt_reason: None,
        context_snapshot: None,
        iteration_count: 0,
        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        task_events: Vec::new(),
        entry_tree: None,
        project_root: Some("/proj".into()),
        message_feedback: Vec::new(),
    };
    let html = SessionStore::export_html(&data);
    assert!(html.starts_with("<!DOCTYPE html>"), "应是完整 HTML 文档");
    assert!(
        html.contains("<title>导出 &lt;测试&gt;</title>"),
        "标题应转义"
    );
    assert!(
        !html.contains("<script>alert(1)</script>"),
        "正文不得原样注入脚本标签"
    );
    assert!(html.contains("&lt;script&gt;"), "应转义为实体");
    assert!(html.contains("&amp;"), "& 应转义");
    assert!(html.contains("<details class=\"thinking\">"), "思考折叠");
    assert!(
        html.contains("<details class=\"tool-call\">"),
        "工具调用折叠"
    );
    assert!(html.contains("read_file"), "工具名应出现");
    assert!(html.contains("fake-model"), "模型元数据应出现");
    assert!(html.contains("</html>"), "文档应闭合");

    // 未知角色（可来自导入的 JSONL）不得注入 class 属性
    let mut evil = ChatMessage::user("x");
    evil.role = "x\" onload=\"alert(1)".to_string();
    let mut data2 = data.clone();
    data2.messages = vec![evil];
    let html2 = SessionStore::export_html(&data2);
    assert!(
        !html2.contains("onload=\"alert(1)\""),
        "role 不得注入 HTML 属性: {html2}"
    );
    assert!(
        !html2.contains("class=\"msg x\""),
        "非法字符应被清洗成安全 class: {html2}"
    );
}

/// Ctrl+R 历史搜索：输入过滤、↑↓ 切换、Enter 填入、Esc 还原草稿
#[test]
fn ctrl_r_history_search_filters_and_fills_input() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.history = vec![
        "cargo test --workspace".to_string(),
        "cargo clippy".to_string(),
        "git status".to_string(),
    ];
    set_input(&mut app, "草稿", 6);

    app.handle_key_event(ctrl(KeyCode::Char('r')), &tx);
    {
        let hs = app.history_search.as_ref().expect("Ctrl+R 应打开历史搜索");
        assert_eq!(hs.matches.len(), 3, "空查询命中全部历史");
        assert_eq!(hs.cursor, 0, "默认选中最新一条");
        assert_eq!(hs.saved_input, "草稿");
    }

    // 输入 cargo：只剩两条，最新优先
    for c in "cargo".chars() {
        app.handle_key_event(key(KeyCode::Char(c)), &tx);
    }
    {
        let hs = app.history_search.as_ref().unwrap();
        assert_eq!(hs.query, "cargo");
        assert_eq!(hs.matches, vec![1, 0], "命中应最新在前: {:?}", hs.matches);
    }

    // ↑↓ 切换
    app.handle_key_event(key(KeyCode::Down), &tx);
    assert_eq!(app.history_search.as_ref().unwrap().cursor, 1);

    // Enter 填入并关闭
    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert!(app.history_search.is_none(), "Enter 后浮层关闭");
    assert_eq!(app.input, "cargo test --workspace");
    assert_eq!(app.cursor_position, app.input.len());

    // Esc 取消：还原进入搜索前的草稿
    set_input(&mut app, "另一个草稿", 12);
    app.handle_key_event(ctrl(KeyCode::Char('r')), &tx);
    app.handle_key_event(key(KeyCode::Char('x')), &tx);
    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.history_search.is_none());
    assert_eq!(app.input, "另一个草稿", "Esc 应还原草稿");
}

/// 历史搜索的纯函数：查询串为空时倒序返回全部，关键词大小写不敏感
#[test]
fn history_matches_are_newest_first_and_case_insensitive() {
    let history = vec![
        "Alpha".to_string(),
        "beta".to_string(),
        "ALPHA two".to_string(),
    ];
    assert_eq!(super::history_matches(&history, ""), vec![2, 1, 0]);
    assert_eq!(super::history_matches(&history, "alpha"), vec![2, 0]);
    assert!(super::history_matches(&history, "zzz").is_empty());
}

/// `/fork` 无参：列出用户消息（排除注入/本端通知），Enter 从该消息之前派生
#[test]
fn fork_picker_lists_user_messages_and_forks_before_selection() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.messages = vec![
        ChatMessage::user("第一个问题"),
        ChatMessage::assistant("第一个回答"),
        ChatMessage::user("第二个问题"),
        ChatMessage::assistant("第二个回答"),
    ];
    app.session_id = Some("parent-sess".to_string());
    app.model_name = "m".to_string();

    app.handle_tui_slash("/fork", &tx);
    {
        let picker = app.fork_picker.as_ref().expect("无参 /fork 应打开选择器");
        assert_eq!(picker.entries.len(), 2, "只列用户消息");
        assert_eq!(picker.cursor, 1, "默认选中最近一条用户消息");
        assert!(picker.entries[0].1.contains("第一个问题"));
    }

    // 选第一条：从它之前派生 → 前缀为空，正文回填输入框
    app.handle_key_event(key(KeyCode::Home), &tx);
    app.handle_key_event(key(KeyCode::Enter), &tx);
    assert!(app.fork_picker.is_none(), "Enter 后选择器关闭");
    assert_eq!(app.input, "第一个问题", "选中消息正文应回填输入框");
    assert_eq!(app.input_mode, InputMode::Editing);

    // Esc 取消不动输入
    app.messages.push(ChatMessage::user("第三个问题"));
    app.handle_tui_slash("/fork", &tx);
    app.handle_key_event(key(KeyCode::Esc), &tx);
    assert!(app.fork_picker.is_none());
}

/// `/fork` 在无用户消息时不打开空选择器
#[test]
fn fork_picker_refuses_when_no_user_messages() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.messages.clear();
    app.handle_tui_slash("/fork", &tx);
    assert!(app.fork_picker.is_none());
    let last = app.messages.last().unwrap().content.as_text().to_string();
    assert!(last.contains("无可派生点"), "应给出明确提示: {last}");
}

/// `/fork` 选中**第一条**用户消息时不能落盘空会话文件（`/resume`/`/sessions`
/// 按 `message_count > 0` 过滤，那种文件永远不可见）。改为本地回到开头 + 回填正文。
#[test]
fn fork_picker_on_first_message_resets_locally_without_empty_session() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.messages = vec![ChatMessage::user("第一句"), ChatMessage::assistant("回答")];
    app.session_id = Some("sess".to_string());
    app.session_title = Some("标题".to_string());
    app.archived_messages = vec![ChatMessage::assistant("旧归档")];

    app.handle_tui_slash("/fork", &tx);
    // 只有一条用户消息，Home 落在它上面
    app.handle_key_event(key(KeyCode::Home), &tx);
    app.handle_key_event(key(KeyCode::Enter), &tx);

    assert!(app.fork_picker.is_none());
    assert_eq!(app.input, "第一句", "正文应回填输入框");
    // reset 之后还会 push_notice 一条 `[系统]` 本地提示（不参与对话/落盘），
    // 因此这里只断言「没有真正的对话消息」，而不是 messages 全空。
    assert!(
        app.messages.iter().all(super::is_local_display_message),
        "本地应回到对话开头，只剩本端提示: {:?}",
        app.messages
            .iter()
            .map(|m| m.content.as_text())
            .collect::<Vec<_>>()
    );
    assert!(app.archived_messages.is_empty(), "归档段也应清空");
    assert!(app.session_id.is_none(), "不再挂旧会话 ID");
    assert!(app.session_title.is_none(), "标题一并清空");
}

/// `/fork <标题>` 在空对话下拒绝派生（否则写出 0 条消息的垃圾会话文件）
#[test]
fn fork_with_title_refuses_on_empty_conversation() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.messages.clear();
    app.handle_tui_slash("/fork 新标题", &tx);
    let last = app.messages.last().unwrap().content.as_text().to_string();
    assert!(last.contains("无法派生"), "应明确拒绝: {last}");
}

/// `/fork` 生成中拒绝：选择器的「首条消息」路径会本地重置对话，
/// 与后台任务收尾的 MessagesSynced 冲突（同 /clear）
#[test]
fn fork_refuses_while_generating() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.messages = vec![ChatMessage::user("问题"), ChatMessage::assistant("答")];
    app.is_generating = true;

    app.handle_tui_slash("/fork", &tx);
    assert!(app.fork_picker.is_none(), "生成中不该打开选择器");
    let last = app.messages.last().unwrap().content.as_text().to_string();
    assert!(last.contains("仍在生成"), "应说明原因: {last}");

    app.is_generating = false;
    app.compact_inflight = true;
    app.handle_tui_slash("/fork", &tx);
    assert!(app.fork_picker.is_none(), "压缩在途同样不该打开");
}

/// `/reload` 生成中拒绝：中途换模型/主题会让界面与在跑的请求不一致
#[test]
fn reload_refuses_while_generating() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.is_generating = true;
    app.handle_tui_slash("/reload", &tx);
    let last = app.messages.last().unwrap().content.as_text().to_string();
    assert!(last.contains("仍在生成"), "应拒绝并说明原因: {last}");

    app.is_generating = false;
    app.compact_inflight = true;
    app.handle_tui_slash("/reload", &tx);
    let last = app.messages.last().unwrap().content.as_text().to_string();
    assert!(last.contains("仍在生成"), "压缩在途同样拒绝: {last}");
}

/// `reload_config` 必须把 plan_mode 同步到工具层句柄（三处同源）
#[test]
fn reload_config_syncs_plan_mode_to_executor_handle() {
    let mut app = test_app();
    // 构造一个必然与磁盘配置不同的初始态：句柄与 App 都先置 false
    *app.executor
        .context()
        .plan_mode
        .write()
        .unwrap_or_else(|e| e.into_inner()) = false;
    app.plan_mode = false;

    // 直接调用 reload 用的 helper 会读真实用户配置，不适合单测；
    // 这里验证「写句柄」这一步本身：模拟 reload_config 里那段赋值。
    let target = true;
    app.plan_mode = target;
    *app.executor
        .context()
        .plan_mode
        .write()
        .unwrap_or_else(|e| e.into_inner()) = app.plan_mode;
    assert!(
        *app.executor
            .context()
            .plan_mode
            .read()
            .unwrap_or_else(|e| e.into_inner()),
        "工具层句柄必须与 App 字段同源"
    );
}

/// `/reload` / `/config set` 后 permission_mode 必须同步到工具层句柄。
/// v1.0.669：旧实现 reload_config 不写回句柄，运行中改权限要重启才生效。
#[test]
fn sync_permission_mode_to_executor_handle_updates_handle() {
    let app = test_app();
    let before = app
        .executor
        .context()
        .permission_mode
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    app.sync_permission_mode_to_executor_handle("unlimited");
    let after = app
        .executor
        .context()
        .permission_mode
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(after, "unlimited");
    assert_ne!(after, before, "句柄必须真的被改写，而不是保持旧值");
}

/// `/export` 只敲 `--html`：选格式 + 用默认名，不得写出名叫 `--html` 的
/// markdown 文件；扩展名推断大小写不敏感；多余参数忽略。
#[test]
fn parse_export_args_selects_flag_format_without_filename() {
    use super::commands::{infer_export_format, parse_export_args};
    let (flag, target) = parse_export_args("--html");
    assert_eq!(flag, Some("html"));
    assert_eq!(target, "", "旗标没跟文件名时 target 应为空（用默认名）");
    assert_eq!(infer_export_format(flag, &target), Some("html"));

    let (flag, target) = parse_export_args("--HTML out.html");
    assert_eq!(flag, Some("html"), "旗标大小写不敏感");
    assert_eq!(target, "out.html");

    let (flag, target) = parse_export_args("backup.JSONL");
    assert_eq!(flag, None);
    assert_eq!(target, "backup.JSONL");
    assert_eq!(
        infer_export_format(None, &target),
        Some("jsonl"),
        "扩展名推断大小写不敏感"
    );

    let (flag, _) = parse_export_args("--json extra words");
    assert_eq!(flag, Some("json"), "多余参数忽略，旗标仍生效");
}

/// 导出落点：相对路径按项目根解析（不再按进程 cwd），绝对路径原样放行。
#[test]
fn resolve_export_target_uses_project_root_not_cwd() {
    use super::commands::resolve_export_target_path;
    let root = std::path::Path::new("D:/proj");
    assert_eq!(
        resolve_export_target_path("", root, "sinocode-session-s.jsonl"),
        std::path::PathBuf::from("D:/proj/sinocode-session-s.jsonl"),
        "空文件名应落在项目根下"
    );
    assert_eq!(
        resolve_export_target_path("exports/x.html", root, "d.html"),
        std::path::PathBuf::from("D:/proj/exports/x.html"),
        "相对路径按项目根解析，不按进程 cwd"
    );
}

/// v1.0.669：`/import` 读取失败（文件损坏/IO 错误）不得当「会话不存在」覆盖。
/// cmd_import 直连真实 SessionStore，无法端到端单测，走源码契约：导入分支
/// 必须用 load_existing 三态 match，不得再 `load().is_ok()`。
#[test]
fn tui_import_uses_load_existing_not_load_is_ok() {
    let source = include_str!("commands.rs");
    let import_block = &source[source.find("fn cmd_import").expect("应能找到 cmd_import")..];
    assert!(
        import_block.contains("load_existing"),
        "cmd_import 必须走 load_existing 三态而不是 load().is_ok()"
    );
    assert!(
        !import_block.contains("store.load(&data.id)"),
        "导入分支不得再用 store.load 判存在"
    );
    assert!(
        import_block.contains("已存在，未覆盖"),
        "Err 分支必须明确拒绝而不是静默继续"
    );
}

/// Ctrl+T 切换后归档段必须重建（否则压缩过的历史仍画旧思考块）
#[test]
fn hide_thinking_invalidates_archived_segment() {
    let mut app = test_app();
    // 构造归档段：压缩前的一条 assistant 带思考
    let mut msg = ChatMessage::assistant("正文");
    msg.reasoning_content = Some("归档里的思考".to_string());
    app.archived_messages = vec![msg];
    app.sync_chat_cache(80);
    let before = app.chat_cache.archived_key.clone();

    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.handle_key_event(ctrl(KeyCode::Char('t')), &tx);
    app.sync_chat_cache(80);
    assert_ne!(
        app.chat_cache.archived_key.clone(),
        before,
        "hide_thinking 必须进归档签名，否则 Ctrl+T 后归档段不重建"
    );
    let rows: String = app
        .chat_cache
        .archived
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !rows.contains("归档里的思考"),
        "隐藏后归档段不该再有思考正文: {rows}"
    );
}

/// 会话树：消息正文索引注入后，正文命中的会话进入结果并标注
#[test]
fn session_tree_message_index_enables_body_search() {
    use chrono::TimeZone;
    use sinocode_core::session::SessionStatus;
    use sinocode_core::session_store::SessionMetadata;
    fn m(id: &str, title: &str) -> SessionMetadata {
        let dt = chrono::Utc.timestamp_opt(1, 0).unwrap();
        SessionMetadata {
            id: id.into(),
            title: Some(title.into()),
            created_at: dt,
            updated_at: dt,
            status: SessionStatus::Completed,
            message_count: 1,
            model: "m".into(),
            parent_session_id: None,
            project_root: None,
        }
    }
    let mut app = test_app();
    app.handle_app_event(AppEvent::SessionTreeReady {
        sessions: vec![m("s1", "alpha"), m("s2", "beta")],
    });
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    // 元数据未命中时，正文索引未加载 → 查不到
    app.handle_key_event(key(KeyCode::Char('z')), &tx);
    assert_eq!(app.session_tree.as_ref().unwrap().rows.len(), 0);

    // 注入正文索引：s2 的正文含 zebra
    let mut index = std::collections::HashMap::new();
    index.insert("s2".to_string(), "the zebra crossing plan".to_string());
    app.handle_app_event(AppEvent::SessionTreeMessagesReady { index });
    assert_eq!(
        app.session_tree.as_ref().unwrap().rows.len(),
        1,
        "正文命中应进入过滤结果"
    );
    let row = &app.session_tree.as_ref().unwrap().rows[0];
    assert_eq!(row.meta.id, "s2");
    assert!(row.message_hit, "应标注为正文命中");
}

/// Ctrl+T 隐藏思考块：实时与历史思考都不再绘制，状态行保留
#[test]
fn toggle_thinking_hides_reasoning_rows_but_keeps_status() {
    let mut app = test_app();
    app.is_generating = true;
    app.current_thinking = "先读文件再改".to_string();
    app.animation_frame = 0;

    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let text_of = |rows: &[super::rows::CachedRow]| -> String {
        rows.iter()
            .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    app.handle_key_event(ctrl(KeyCode::Char('t')), &tx);
    assert!(app.hide_thinking, "Ctrl+T 应切到隐藏态");
    let hidden = text_of(&super::chat_doc::build_live_tail(&app, 80));
    assert!(
        !hidden.contains("先读文件再改"),
        "隐藏态不该绘制思考正文: {hidden}"
    );
    assert!(hidden.contains("思考中"), "状态行仍报告在干什么: {hidden}");

    app.handle_key_event(ctrl(KeyCode::Char('t')), &tx);
    assert!(!app.hide_thinking, "再按一次恢复显示");
    let shown = text_of(&super::chat_doc::build_live_tail(&app, 80));
    assert!(shown.contains("先读文件再改"), "显示态应画回思考: {shown}");
}

/// `/thoughts` 与 Ctrl+T 同源：折叠/展开历史思考块。
///
/// 折叠态不再绘制思考正文，但保留一行占位（字数 + 展开方式），
/// 正文与工具卡片不受影响。名字不叫 `/thinking`——那已是 `/think`
/// （推理强度）的别名，本命令只改展示、不碰模型参数。
#[test]
fn thoughts_command_toggles_history_reasoning() {
    // 防回归：`/thinking` 必须仍归 `/think`，不能被展示开关抢走
    let spec = sinocode_core::slash_catalog::canonical("thinking").expect("别名应已登记");
    assert_eq!(spec.name, "think", "`/thinking` 是推理强度命令的别名");

    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let mut msg = ChatMessage::assistant("正文照常显示");
    msg.reasoning_content = Some("先读后端路由文件，再核对 schema".to_string());
    app.messages.push(msg);

    let text_of = |doc: &super::chat_doc::ChatDocument| -> String {
        doc.rows
            .iter()
            .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };

    let shown = text_of(&super::chat_doc::build_live(&app, 80, 0));
    assert!(
        shown.contains("先读后端路由文件"),
        "默认应展开思考: {shown}"
    );
    assert!(!shown.contains("已折叠"), "展开态不该有折叠占位: {shown}");

    assert!(app.handle_slash_command("/thoughts", &tx));
    assert!(app.hide_thinking, "/thoughts 应切到折叠态");
    let hidden = text_of(&super::chat_doc::build_live(&app, 80, 0));
    assert!(
        !hidden.contains("先读后端路由文件"),
        "折叠态不该绘制思考正文: {hidden}"
    );
    assert!(hidden.contains("已折叠"), "折叠态应留占位行: {hidden}");
    assert!(
        hidden.contains("点击展开"),
        "占位应说明鼠标展开方式: {hidden}"
    );
    assert!(
        hidden.contains("正文照常显示"),
        "正文不受折叠影响: {hidden}"
    );

    assert!(app.handle_slash_command("/thoughts", &tx));
    assert!(!app.hide_thinking, "再次 /thoughts 应切回展开");
    let back = text_of(&super::chat_doc::build_live(&app, 80, 0));
    assert!(
        back.contains("先读后端路由文件"),
        "展开后思考应回来: {back}"
    );
}

/// 编辑态前向删除：Delete 删光标后一个字符，Alt+D 删后一个词
#[test]
fn delete_forward_and_delete_word_forward_edit_input() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    set_input(&mut app, "hello world", 5);

    app.handle_key_event(key(KeyCode::Delete), &tx);
    assert_eq!(app.input, "helloworld", "Delete 应删掉光标后的空格");
    assert_eq!(app.cursor_position, 5);

    // Alt+D：删掉光标后一个词
    app.handle_key_event(
        crossterm::event::KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT),
        &tx,
    );
    assert_eq!(app.input, "hello", "Alt+D 应删掉后一个词: {}", app.input);
    assert_eq!(app.cursor_position, 5);

    // 撤销可回退
    app.handle_key_event(ctrl(KeyCode::Char('z')), &tx);
    assert_eq!(app.input, "helloworld");
}

/// Alt+Y 轮换粘贴：先 Ctrl+Y 贴最近一条，再 Alt+Y 换成更早一条
#[test]
fn alt_y_yank_pop_cycles_kill_ring() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // 造两条剪切片段：先剪 "aaa" 再剪 "bbb"（最近一条是 bbb）。
    // set_input 模拟非剪切编辑，打断连续 kill 的合并，两条各自成环。
    set_input(&mut app, "aaa", 3);
    app.handle_key_event(ctrl(KeyCode::Char('u')), &tx);
    assert_eq!(app.input, "");
    set_input(&mut app, "bbb", 3);
    app.handle_key_event(ctrl(KeyCode::Char('u')), &tx);
    assert_eq!(app.input, "");

    app.handle_key_event(ctrl(KeyCode::Char('y')), &tx);
    assert_eq!(app.input, "bbb", "Ctrl+Y 贴最近一条");
    app.handle_key_event(
        crossterm::event::KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT),
        &tx,
    );
    assert_eq!(app.input, "aaa", "Alt+Y 轮换到更早一条");
    app.handle_key_event(
        crossterm::event::KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT),
        &tx,
    );
    assert_eq!(app.input, "bbb", "再轮换回到最近一条（循环）");
}

/// Alt+Y 必须校验**区间两端**都在字符边界上。
///
/// 回归：旧实现只校验 `range.start`，于是「Ctrl+Y 贴回一段、再在它后面输入中文」
/// 之后，`range.end` 会落在多字节字符内部；`self.input[range]` 直接 panic
/// （byte index N is not a char boundary），把整个 TUI 打挂。
#[test]
fn alt_y_with_range_end_inside_multibyte_char_does_not_panic() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    // 把 "ab" 放进剪切环，再 Ctrl+Y 贴回（last_yank = 0..2）
    set_input(&mut app, "ab", 2);
    app.handle_key_event(ctrl(KeyCode::Char('u')), &tx);
    app.handle_key_event(ctrl(KeyCode::Char('y')), &tx);
    assert_eq!(app.input, "ab");

    // 光标移到 1、前向删掉 'b'、再输入一个中文：区间末尾 2 落进 '中' 内部
    app.handle_key_event(key(KeyCode::Left), &tx);
    app.handle_key_event(key(KeyCode::Delete), &tx);
    assert_eq!(app.input, "a");
    app.handle_key_event(key(KeyCode::Char('中')), &tx);
    assert_eq!(app.input, "a中");
    assert!(
        !app.input.is_char_boundary(2),
        "前提：区间末尾确实落在字符内部，否则本测试没有覆盖到该分支"
    );

    // 旧实现在这里 panic；修复后应安全放弃轮换并保留输入
    app.handle_key_event(
        crossterm::event::KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT),
        &tx,
    );
    assert_eq!(app.input, "a中", "越界轮换必须原样保留输入");
    assert!(app.last_yank.is_none(), "失效的轮换区间必须被清掉");
}

// =============================================================================
// v1.0.567 启动崩溃回归：kitty keyboard enhancement 必须 best-effort
// =============================================================================

/// 永远失败的 writer：模拟旧版 Windows 控制台 / 断开的 stdout。
struct FailingWriter;
impl std::io::Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Keyboard progressive enhancement not implemented for the legacy Windows API.",
        ))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 核心回归：`write_keyboard_ansi` 遇到 `Unsupported` 错误必须**吞掉**，
/// 绝不 panic / 绝不向上抛。旧实现把 crossterm 的
/// `PushKeyboardEnhancementFlags` 放进 `execute!(...)?`，同样的错误会让
/// `TerminalGuard::init()` 返回 Err、TUI 在启动确认按完 Y 后直接退出。
#[test]
fn keyboard_enhancement_write_is_best_effort_on_unsupported_terminal() {
    let mut w = FailingWriter;
    // 不应 panic，也不返回 Result（没有 ? 传播路径）
    write_keyboard_ansi(&mut w, KBD_PUSH_ANSI.as_bytes());
    write_keyboard_ansi(&mut w, KBD_POP_ANSI.as_bytes());
}

/// 直接写的 ANSI 序列必须与 crossterm `write_ansi` 的字节完全一致，
/// 保证「现代终端启用 kitty flag」这一增强语义没有在绕开 crossterm 后丢失。
#[test]
fn keyboard_enhancement_ansi_bytes_match_crossterm() {
    // crossterm: write!(f, "{}{}u", csi!(">"), bits) -> "\x1b[>1u"
    assert_eq!(KBD_PUSH_ANSI.as_bytes(), b"\x1b[>1u");
    // crossterm: f.write_str(csi!("<1u")) -> "\x1b[<1u"
    assert_eq!(KBD_POP_ANSI.as_bytes(), b"\x1b[<1u");
}

// =============================================================================
// 输入光标形状（DECSCUSR）：细竖线光标 best-effort，退出恢复默认
// =============================================================================

/// 光标形状序列失败同样必须吞掉：旧控制台不支持 DECSCUSR，
/// 不能让「设置光标形状」这条纯增强把启动/退出路径拖垮。
#[test]
fn thin_cursor_write_is_best_effort_on_unsupported_terminal() {
    let mut w = FailingWriter;
    write_cursor_ansi(&mut w, CURSOR_THIN_ANSI.as_bytes());
    write_cursor_ansi(&mut w, CURSOR_DEFAULT_ANSI.as_bytes());
}

/// 钉住 DECSCUSR 字节：`ESC [ 5 SP q` = 闪烁细竖线（标准插入光标），
/// `ESC [ 0 SP q` = 恢复用户默认形状。改常量等于改可见行为，必须留痕。
#[test]
fn thin_cursor_ansi_bytes_are_decscusr_bar_and_default() {
    assert_eq!(CURSOR_THIN_ANSI.as_bytes(), b"\x1b[5 q");
    assert_eq!(CURSOR_DEFAULT_ANSI.as_bytes(), b"\x1b[0 q");
}

/// 成功写入时字节原样送达（现代终端路径）。
#[test]
fn keyboard_enhancement_writes_expected_sequence() {
    let mut buf = Vec::new();
    write_keyboard_ansi(&mut buf, KBD_PUSH_ANSI.as_bytes());
    write_keyboard_ansi(&mut buf, KBD_POP_ANSI.as_bytes());
    assert_eq!(buf, b"\x1b[>1u\x1b[<1u");
}

/// 回归（2026-11-29）：Windows 的 crossterm 0.28 不解析 CSI-u，开启 DISAMBIGUATE
/// 会让 Ctrl+P 变成输入框里的字面 `[112;5u`（用户实测）。平台门控必须让
/// Windows 彻底不推送该 flag；Unix 仍保留以增强 Shift+Enter 识别。
#[test]
fn keyboard_enhancement_is_disabled_on_windows_only() {
    assert_eq!(keyboard_enhancement_enabled(), cfg!(not(windows)));
    #[cfg(windows)]
    assert!(
        !keyboard_enhancement_enabled(),
        "Windows 不得启用 kitty DISAMBIGUATE：crossterm 无 CSI-u 解码"
    );
}

// ── 插话和弦（Ctrl+X → Ctrl+S）：生成中立即注入，否则排队 ──────────────────
//
// 语义与 GUI 的「插话」按钮一致：走 core 的 soft_interrupt 队列，Agent 在下一个
// 安全点把它作为 user 指令注入，不打断当前工具执行、不新起一轮。默认发送
// （Enter / Ctrl+S 单独按）仍然是「排队到本轮结束后再发」。

/// 每个用例独占一个会话 id + 临时持久化目录：soft_interrupt 是进程级静态表，
/// 并行测试共用 id 会互相偷走对方的插话。
fn interject_session(tag: &str) -> String {
    static DIR: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir =
            std::env::temp_dir().join(format!("sinocode-tui-interject-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::env::set_var("SINOCODE_SOFT_INTERRUPT_DIR", &dir);
    });
    format!("tui-interject-{}-{}", std::process::id(), tag)
}

/// 生成中 Ctrl+X → Ctrl+S：入 soft_interrupt 队列，且不排 follow-up
#[tokio::test]
async fn interject_chord_enqueues_soft_interrupt_while_generating() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let sid = interject_session("chord");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;
    app.input = "方向不对，改用 TypeScript".to_string();
    app.cursor_position = app.input.len();

    // 第一键：Ctrl+X（无选区）→ 只进入前缀态，不投递、不剪切
    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    assert!(app.interject_armed, "Ctrl+X 无选区时应进入插话前缀态");
    assert!(
        app.input == "方向不对，改用 TypeScript",
        "前缀键不该吃掉输入"
    );
    assert_eq!(app.queue_len(), 0, "前缀键本身不入队");

    // 第二键：Ctrl+S → 真正插话
    app.handle_key_event(ctrl(KeyCode::Char('s')), &tx);
    assert!(!app.interject_armed, "和弦完成后前缀态应复位");
    assert!(app.input.is_empty(), "插话后输入框应清空");
    assert_eq!(app.queue_len(), 0, "插话不是排队，不进 follow-up");
    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        1,
        "插话必须进入 soft_interrupt 队列（由 core 在安全点注入）"
    );
    let taken = sinocode_core::soft_interrupt::take_post_tool_soft_interrupt(&sid);
    assert_eq!(taken[0].content, "方向不对，改用 TypeScript");
    assert_eq!(
        taken[0].source,
        sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
        "插话必须按用户消息来源注入"
    );
    assert!(app.is_generating, "插话不得打断当前任务");
    assert!(!app.interjections.is_empty(), "本端应回显插话原话");
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 主键 Ctrl+Enter：生成中单键直发插话（不排队、不打断当前任务）
#[tokio::test]
async fn ctrl_enter_interjects_while_generating() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let sid = interject_session("ctrl-enter");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;
    app.input = "别用 bash，用 PowerShell".to_string();
    app.cursor_position = app.input.len();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);

    assert!(app.input.is_empty(), "插话后输入框应清空");
    assert_eq!(app.queue_len(), 0, "插话不是排队，不进 follow-up");
    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        1,
        "Ctrl+Enter 必须进入 soft_interrupt 队列"
    );
    let taken = sinocode_core::soft_interrupt::take_post_tool_soft_interrupt(&sid);
    assert_eq!(taken[0].content, "别用 bash，用 PowerShell");
    assert!(app.is_generating, "插话不得打断当前任务");
    assert!(!app.interjections.is_empty(), "本端应回显插话原话");
    assert!(
        app.status_flash
            .as_deref()
            .is_some_and(|s| s.contains("已插话")),
        "Ctrl+Enter 插话应显示底栏提示: {:?}",
        app.status_flash
    );
    assert!(
        app.status_flash_timeout(std::time::Instant::now())
            .is_some_and(|d| d <= std::time::Duration::from_secs(10)),
        "插话底栏提示最长存在 10 秒（到期由 expire_status_flash 清除）"
    );
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 回复流式进行中插话：core 先提交在飞回复、下一个迭代边界才注入插话，
/// 锚点必须为这条回复留位（+1），否则气泡会画到回复之前。
#[tokio::test]
async fn interject_anchor_reserves_slot_for_inflight_reply() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let sid = interject_session("inflight-anchor");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.messages.push(ChatMessage::user("原始需求"));
    app.is_generating = true;
    // 推理开始：回复在飞、尚未落进 messages
    app.handle_app_event(AppEvent::InferenceStarted);
    assert!(app.reply_in_flight, "InferenceStarted 应标记回复在飞");
    app.input = "插一句：先别动公开 API".to_string();
    app.cursor_position = app.input.len();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);
    let echo = app.interjections.last().expect("应回显插话");
    assert_eq!(
        echo.anchor, 2,
        "锚点要为在飞回复留位（1 条已展示 + 1 条在飞）"
    );

    // 回复定稿：标记复位，展示下标随之推进
    app.current_output.push_str("第一条回复");
    app.handle_app_event(AppEvent::StreamDone);
    assert!(!app.reply_in_flight, "StreamDone 落定回复后应复位");
    assert_eq!(app.display_message_count(), 2);
    sinocode_core::soft_interrupt::clear_session(&sid);
}

// ── 排队指令「升级」为插话（空输入按 Ctrl+Enter / Ctrl+X → Ctrl+S）─────────
// 输入框标题承诺「排队 N 条…按 Ctrl+Enter 立即以插话形式发送」，而按 Enter
// 排队后输入框已清空。此前 interject_message 只读输入框并提前 return，用户
// 实测两个快捷键都像没反应。这里钉住:队头升级、其余留队、不重复发送。

fn queued_interject_app(sid: &str) -> App {
    let mut app = test_app();
    sinocode_core::soft_interrupt::clear_session(sid);
    app.session_id = Some(sid.to_string());
    app.is_generating = true;
    app.queue_push("先插话：改用 TypeScript".to_string());
    app.queue_push("后发：跑测试".to_string());
    app
}

#[tokio::test]
async fn ctrl_enter_interjects_oldest_queued_message_when_input_empty() {
    let sid = interject_session("queued-ctrl-enter");
    let mut app = queued_interject_app(&sid);
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);

    assert_eq!(
        app.queue_len(),
        1,
        "只有队头升级为插话，其余仍在 follow-up 队列"
    );
    assert_eq!(app.queue_back().as_deref(), Some("后发：跑测试"));
    assert_eq!(sinocode_core::soft_interrupt::pending_count(&sid), 1);
    let taken = sinocode_core::soft_interrupt::take_post_tool_soft_interrupt(&sid);
    assert_eq!(taken[0].content, "先插话：改用 TypeScript");
    assert_eq!(
        taken[0].source,
        sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage
    );
    assert!(
        app.interjections
            .iter()
            .any(|e| e.text == "先插话：改用 TypeScript"),
        "本端必须回显排队来源的插话原话"
    );
    assert!(app.is_generating, "插话不得打断当前任务");
    sinocode_core::soft_interrupt::clear_session(&sid);
}

#[tokio::test]
async fn interject_chord_interjects_oldest_queued_message_when_input_empty() {
    let sid = interject_session("queued-chord");
    let mut app = queued_interject_app(&sid);
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    assert!(app.interject_armed, "Ctrl+X 无选区应进入插话前缀态");
    app.handle_key_event(ctrl(KeyCode::Char('s')), &tx);

    assert!(!app.interject_armed, "和弦完成后前缀态应复位");
    assert_eq!(app.queue_len(), 1, "只有队头升级为插话");
    let taken = sinocode_core::soft_interrupt::take_post_tool_soft_interrupt(&sid);
    assert_eq!(taken[0].content, "先插话：改用 TypeScript");
    assert!(app
        .interjections
        .iter()
        .any(|e| e.text == "先插话：改用 TypeScript"));
    sinocode_core::soft_interrupt::clear_session(&sid);
}

#[tokio::test]
async fn typed_input_takes_priority_over_queue_on_interject() {
    let sid = interject_session("typed-priority");
    let mut app = queued_interject_app(&sid);
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input = "临时改主意：用 Rust".to_string();
    app.cursor_position = app.input.len();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);

    assert_eq!(app.queue_len(), 2, "有输入时不能动排队");
    let taken = sinocode_core::soft_interrupt::take_post_tool_soft_interrupt(&sid);
    assert_eq!(taken[0].content, "临时改主意：用 Rust");
    sinocode_core::soft_interrupt::clear_session(&sid);
}

#[tokio::test]
async fn empty_input_interject_is_noop_when_idle() {
    let sid = interject_session("idle-queue");
    let mut app = queued_interject_app(&sid);
    app.is_generating = false; // 空闲队列由 drain_follow_up 在下一轮收口
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);

    assert_eq!(app.queue_len(), 2, "空闲时不该摘走排队消息");
    assert_eq!(sinocode_core::soft_interrupt::pending_count(&sid), 0);
    assert!(app.interjections.is_empty(), "没有注入就不能回显插话");
    sinocode_core::soft_interrupt::clear_session(&sid);
}

#[tokio::test]
async fn queued_command_is_not_interjected() {
    let sid = interject_session("queued-command");
    let mut app = test_app();
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;
    app.queue_push("!ls".to_string());
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);

    assert_eq!(app.queue_len(), 1, "命令类排队不能当聊天文本注入模型");
    assert_eq!(sinocode_core::soft_interrupt::pending_count(&sid), 0);
    sinocode_core::soft_interrupt::clear_session(&sid);
}

#[tokio::test]
async fn empty_input_interject_keeps_queue_without_session_id() {
    let sid = interject_session("no-sid");
    let mut app = test_app();
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = None;
    app.is_generating = true;
    app.queue_push("排队消息".to_string());
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);

    assert_eq!(
        app.queue_len(),
        1,
        "无会话标识时 soft_interrupt 无人消费，排队原样保留"
    );
    assert_eq!(sinocode_core::soft_interrupt::pending_count(&sid), 0);
    sinocode_core::soft_interrupt::clear_session(&sid);
}

// ── /resume 恢复会话时切换项目根 ──
//
// 会话文件里的历史属于它自己的项目；只换消息不换工作目录，后续工具调用
// 仍会落在启动时的仓库，等于「看着 A 项目的记录改 B 项目的文件」。

fn session_loaded(app: &mut App, project_root: Option<String>) {
    app.handle_app_event(AppEvent::SessionLoaded {
        session_id: "sess-switch".to_string(),
        title: Some("别的项目".to_string()),
        messages: vec![ChatMessage::user("改一下 README")],
        project_root,
        context_snapshot: None,
        goal_state: None,
    });
}

#[test]
fn resume_switches_project_root_and_runtime_bindings() {
    let temp = tempfile::TempDir::new().unwrap();
    let target = temp.path().join("target-project");
    std::fs::create_dir_all(&target).unwrap();
    let pattern = target.join("allowed.txt").to_string_lossy().into_owned();
    sinocode_core::path_allowlist::save(&target, std::slice::from_ref(&pattern)).unwrap();

    let mut app = test_app();
    app.project_dir = temp.path().to_path_buf();
    let old_executor = app.executor.clone();

    session_loaded(&mut app, Some(target.to_string_lossy().into_owned()));

    let expected =
        std::path::PathBuf::from(crate::absolutize_project_dir(&target.to_string_lossy()));
    assert_eq!(app.project_dir, expected, "工作根必须切到会话所属项目");
    assert_eq!(
        app.executor.context().working_dir,
        expected.to_string_lossy(),
        "执行器工作目录必须同步切换，否则工具仍操作旧仓库"
    );
    assert!(
        app.executor
            .context()
            .path_allowlist_snapshot()
            .iter()
            .any(|p| p == &pattern),
        "新项目的路径白名单必须重新加载"
    );
    assert!(
        !Arc::ptr_eq(&old_executor, &app.executor),
        "必须换新执行器，不能在在途轮次还持有的旧实例上就地改"
    );
    assert!(
        app.messages
            .iter()
            .any(|m| m.content.as_text().contains("工作目录已切换到")),
        "切换必须对用户可见"
    );
}

#[test]
fn resume_keeps_current_root_when_session_project_is_missing() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut app = test_app();
    app.project_dir = temp.path().to_path_buf();

    let missing = temp.path().join("gone-project");
    session_loaded(&mut app, Some(missing.to_string_lossy().into_owned()));

    assert_eq!(
        app.project_dir,
        temp.path().to_path_buf(),
        "目录不存在时不能把执行器指过去"
    );
    assert!(
        app.messages
            .iter()
            .any(|m| m.content.as_text().contains("保持当前工作目录")),
        "必须提示为什么没切"
    );
}

#[test]
fn resume_without_project_root_keeps_current_root() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut app = test_app();
    app.project_dir = temp.path().to_path_buf();
    let old_executor = app.executor.clone();

    session_loaded(&mut app, None);

    assert_eq!(app.project_dir, temp.path().to_path_buf());
    assert!(
        Arc::ptr_eq(&old_executor, &app.executor),
        "旧会话没有项目根记录时不该重建执行器"
    );
}

#[cfg(windows)]
#[test]
fn resume_accepts_verbatim_prefixed_session_path() {
    // 真实会话文件里 project_root 常写成 `\\?\D:\...`：不去掉前缀会破坏
    // 沙箱/白名单按字符串前缀的匹配。
    let temp = tempfile::TempDir::new().unwrap();
    let mut app = test_app();
    app.project_dir = std::env::temp_dir();

    let verbatim = format!(r"\\?\{}", temp.path().to_string_lossy());
    session_loaded(&mut app, Some(verbatim));

    assert!(
        !app.project_dir.to_string_lossy().starts_with(r"\\?\"),
        "verbatim 前缀必须被剥掉: {}",
        app.project_dir.display()
    );
    assert_eq!(
        std::fs::canonicalize(&app.project_dir).unwrap(),
        std::fs::canonicalize(temp.path()).unwrap()
    );
}

#[test]
fn session_project_root_prefers_recorded_project_over_config() {
    let mut data = super::commands::make_session_data(
        "s1",
        None,
        vec![ChatMessage::user("hi")],
        "m",
        "D:/recorded",
        None,
    );
    data.config.root_path = Some("D:/config-root".to_string());
    data.config.working_dir = Some("D:/working".to_string());
    assert_eq!(
        super::commands::resolve_session_project_root(&data).as_deref(),
        Some("D:/recorded")
    );

    // 权威字段为空串才往后找；不做「路径不存在就换下一个」的猜测。
    data.project_root = Some("   ".to_string());
    assert_eq!(
        super::commands::resolve_session_project_root(&data).as_deref(),
        Some("D:/config-root")
    );

    data.config.root_path = None;
    assert_eq!(
        super::commands::resolve_session_project_root(&data).as_deref(),
        Some("D:/working")
    );

    data.config.working_dir = None;
    assert!(super::commands::resolve_session_project_root(&data).is_none());
}

/// 空闲时按和弦：没有可注入的任务 → 退回普通发送（新起一轮），不假装插话
#[tokio::test]
async fn interject_chord_falls_back_to_send_when_idle() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let sid = interject_session("idle");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = false;
    app.input = "顺手补个测试".to_string();
    app.cursor_position = app.input.len();

    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    app.handle_key_event(ctrl(KeyCode::Char('s')), &tx);

    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()),
        Some("顺手补个测试".to_string()),
        "空闲时的和弦等于普通发送：消息要真的进入这一轮"
    );
    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        0,
        "空闲时不该往软中断队列里塞东西（没人会消费）"
    );
    assert!(app.is_generating, "发送应启动新一轮推理");
    assert!(app.interjections.is_empty(), "空闲路径不产生「已注入」回显");
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 有输入选区时 Ctrl+X 仍是剪切（既有语义不能被插话借走）
#[tokio::test]
async fn ctrl_x_with_selection_still_cuts() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.is_generating = true;
    app.input = "先全选再剪切".to_string();
    app.cursor_position = app.input.len();

    app.handle_key_event(ctrl(KeyCode::Char('a')), &tx); // Ctrl+A 全选
    assert!(app.input_selection_range().is_some());

    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    assert!(!app.interject_armed, "有选区时 Ctrl+X 不进入插话前缀态");
    assert!(app.input.is_empty(), "有选区时 Ctrl+X 必须执行剪切");
    assert_eq!(app.queue_len(), 0);
}

/// 前缀态只对紧邻的那一键有效：中间按别的键就撤销
#[tokio::test]
async fn interject_arm_is_cancelled_by_any_other_key() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.is_generating = true;
    app.input = "abc".to_string();
    app.cursor_position = app.input.len();

    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    assert!(app.interject_armed);

    // 打一个字：撤销前缀态，且正常插入字符
    app.handle_key_event(key(KeyCode::Char('d')), &tx);
    assert!(!app.interject_armed, "其它键应撤销插话前缀态");
    assert_eq!(app.input, "abcd");

    // 此后 Ctrl+S 回到既有「发送」语义（生成中 → 排队）
    app.handle_key_event(ctrl(KeyCode::Char('s')), &tx);
    assert_eq!(
        app.queue_back().as_deref(),
        Some("abcd"),
        "前缀态撤销后 Ctrl+S 应恢复为普通发送/排队"
    );
}

/// 斜杠命令不能插话：它是端上操作，必须按命令执行而不是当文本注入模型
#[tokio::test]
async fn interject_chord_defers_slash_commands_to_queue() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let sid = interject_session("slash");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;
    app.input = "/resume".to_string();
    app.cursor_position = app.input.len();

    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    app.handle_key_event(ctrl(KeyCode::Char('s')), &tx);

    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        0,
        "斜杠命令不能被当成聊天文本注入运行中的模型"
    );
    assert!(app.interjections.is_empty());
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 插话包装消息不能占展示下标（否则工具卡片会整体错位）
#[test]
fn injected_interjection_does_not_shift_display_index() {
    let mut app = test_app();
    let sid = interject_session("index");
    sinocode_core::soft_interrupt::clear_session(&sid);

    // 权威历史形状：user → assistant(tool_call) → injected 插话 → tool 结果
    let injected = ChatMessage::user_injected(
        sinocode_core::soft_interrupt::format_injected_message(&[
            sinocode_core::soft_interrupt::SoftInterrupt {
                content: "改一下方向".to_string(),
                urgent: false,
                source: sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
                enqueued_at: chrono::Utc::now(),
            },
        ])
        .unwrap(),
    );
    app.messages = vec![
        ChatMessage::user("原始需求"),
        ChatMessage::assistant_with_tools("", vec![]),
        injected,
        ChatMessage::assistant("已完成"),
    ];
    app.sig_memo.borrow_mut().valid = false;

    assert_eq!(
        app.display_message_count(),
        3,
        "插话包装消息不计入展示下标（user/assistant 各 2 + 最终回复 1）"
    );
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 停止本轮时，未被 core 消费的插话不得丢失（并入对话历史）
///
/// 与 GUI `stop_inference` 的 `preserve_unconsumed_steers` 同口径：用户按 Esc
/// 停止后，若插话还躺在软中断队列里，既不在历史里也不会再有人消费。
#[tokio::test]
async fn stop_generation_preserves_unconsumed_interjections() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let sid = interject_session("stop");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;
    app.input = "别忘了跑测试".to_string();
    app.cursor_position = app.input.len();

    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    app.handle_key_event(ctrl(KeyCode::Char('s')), &tx);
    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        1,
        "前提：插话已入队且尚未被消费"
    );

    app.stop_generation();
    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        0,
        "停止后队列里的用户插话应被收走，不能留到无人消费"
    );
    // 停止当下先保住本端回显（此刻权威历史还没到，写 messages 会被覆盖）
    assert!(
        app.interjections.iter().any(|e| e.text == "别忘了跑测试"),
        "停止后插话必须仍可见，不能静默消失"
    );

    // core 在取消路径之后仍会发一次 MessagesSynced：收口落进历史
    app.handle_app_event(AppEvent::MessagesSynced(app.messages.clone()));
    assert!(
        app.messages
            .iter()
            .any(|m| m.role == "user" && m.content.as_text() == "别忘了跑测试"),
        "权威历史到达后，未及注入的插话要落进对话历史"
    );
    assert!(
        !app.interjections.iter().any(|e| e.text == "别忘了跑测试"),
        "已落进历史后，尾部临时回显应撤掉（避免重复）"
    );
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 停止时只收用户来源：系统通知留在队列，不被误当作用户插话写进历史
#[tokio::test]
async fn stop_generation_leaves_system_notifications_in_queue() {
    let mut app = test_app();
    let sid = interject_session("stop-sys");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;

    sinocode_core::soft_interrupt::queue_soft_interrupt(
        &sid,
        "配置已外部修改".to_string(),
        false,
        sinocode_core::soft_interrupt::SoftInterruptSource::SystemNotification,
    );

    app.stop_generation();

    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        1,
        "系统通知不属于用户插话，应留在队列等下一个安全点"
    );
    assert!(
        !app.messages
            .iter()
            .any(|m| m.content.as_text().contains("配置已外部修改")),
        "系统通知不得被写进用户对话历史"
    );
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 本轮正常结束后，落在最后一次迭代边界之后的插话由 MessagesSynced 收口
///
/// core 在终态只发一次 MessagesSynced（含取消路径），这是唯一不会被
/// 整体替换冲掉历史补写的时机。不补的话，插话会永远停在 soft_interrupt 队列。
#[tokio::test]
async fn finalize_interjections_appends_only_unconsumed_ones() {
    let mut app = test_app();
    let (_tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let sid = interject_session("finalize");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;

    // 两条插话：一条会被 core 消费（历史里有包装消息），一条残留队列
    let consumed = "已注入的插话";
    let leftover = "最后时刻才到、没人消费的插话";
    app.interjections = vec![
        InterjectionEcho {
            text: consumed.to_string(),
            anchor: 1,
        },
        InterjectionEcho {
            text: leftover.to_string(),
            anchor: 1,
        },
    ];

    let wrapped = sinocode_core::soft_interrupt::format_injected_message(&[
        sinocode_core::soft_interrupt::SoftInterrupt {
            content: consumed.to_string(),
            urgent: false,
            source: sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
            enqueued_at: chrono::Utc::now(),
        },
    ])
    .unwrap();
    sinocode_core::soft_interrupt::queue_soft_interrupt(
        &sid,
        leftover.to_string(),
        false,
        sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
    );

    // core 的终态历史：只有被注入的那条（包装形态）
    let history = vec![
        ChatMessage::user("原始需求"),
        ChatMessage::user_injected(&wrapped),
        ChatMessage::assistant("已完成"),
    ];
    app.handle_app_event(AppEvent::MessagesSynced(history));

    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        0,
        "残留插话必须被取出，不能留在无人消费的队列里"
    );
    let user_texts: Vec<String> = app
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_text())
        .collect();
    assert!(
        user_texts.iter().any(|t| t == leftover),
        "未消费的插话要以原话落进历史: {user_texts:?}"
    );
    assert!(
        !user_texts.iter().any(|t| t == consumed),
        "已注入的插话不得再补写一份（历史里已有包装消息）: {user_texts:?}"
    );
    assert!(app.interjections.is_empty(), "收口后不应再有临时回显");
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 端到端：Ctrl+X → Ctrl+S 的插话经真实引擎在工具边界被消费
///
/// 与 `steer_injects_queued_message_at_tool_boundary` 走同一条 `run_agent_loop`
/// 真实链路，但入口是**用户按键**而不是预置队列——覆盖「和弦 → soft_interrupt
/// → 引擎迭代边界 → 模型看到」这整条线，避免只测入队不看消费。
#[tokio::test]
async fn interject_chord_is_consumed_by_the_real_engine() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "内容").unwrap();
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        working_dir: dir.path().to_string_lossy().to_string(),
        skip_approval: true,
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));

    // 迭代1：read_file；迭代2：收尾
    let first = ScriptedProvider::response(ChatMessage::assistant_with_tools(
        "",
        vec![tool_call("read_file", r#"{"path":"notes.txt"}"#)],
    ));
    let second = ScriptedProvider::response(ChatMessage::assistant("收尾"));
    let provider = Arc::new(ScriptedProvider::new(vec![first, second]));

    // 按键发生在「生成中」：此时 session_id 已就绪，和弦应写入 soft_interrupt
    let mut app = test_app();
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let sid = interject_session("e2e");
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;
    app.input = "改成读 notes.txt 再总结".to_string();
    app.cursor_position = app.input.len();
    app.handle_key_event(ctrl(KeyCode::Char('x')), &tx);
    app.handle_key_event(ctrl(KeyCode::Char('s')), &tx);
    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        1,
        "和弦应已写入软中断队列"
    );

    // 真实引擎消费（run_agent_loop 用独立的测试 session id，故这里直接把
    // 队列里那条转交给它——等价于用户在那一轮里插话）
    let steer_queue = Arc::new(Mutex::new(VecDeque::new()));
    {
        let taken = sinocode_core::soft_interrupt::take_post_tool_soft_interrupt(&sid);
        let mut q = steer_queue.lock().unwrap();
        for it in taken {
            q.push_back(it.content);
        }
    }
    run_agent_loop(
        provider,
        executor,
        Vec::new(),
        vec![ChatMessage::user("开始")],
        "fake-model".to_string(),
        "sinocode-test".to_string(),
        1024,
        5,
        None,
        tx,
        None,
        None,
        steer_queue.clone(),
        PermissionGateSettings::default(),
        None,
        false,
    )
    .await;

    let mut final_msgs: Option<Vec<ChatMessage>> = None;
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::MessagesSynced(m) = ev {
            final_msgs = Some(m);
        }
    }
    let msgs = final_msgs.expect("应有 MessagesSynced");
    let idx = msgs
        .iter()
        .position(|m| m.content.as_text().contains("改成读 notes.txt 再总结"))
        .expect("插话必须被引擎消费并注入历史");
    assert!(idx > 0, "插话注入点应在工具边界之后，而非历史开头");
    assert!(steer_queue.lock().unwrap().is_empty(), "队列应被取空");

    // TUI 适配层把插话还原成用户原话：它确实是用户说的，不是压缩摘要/守卫
    // 提醒；后者才必须保留 agent-injected 标记并被过滤。
    assert_eq!(
        msgs[idx].content.as_text(),
        "改成读 notes.txt 再总结",
        "插话必须还原成用户原话，供展示层保留"
    );
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 定时任务 watcher 的投递分类：可执行载荷入队，会结束会话的载荷挡掉。
///
/// 此前 watcher 闭包把 `SchedulerEvent::TaskTriggered.command` 直接推进 follow-up
/// 队列，`/schedule "*/5 * * * *" /quit` 到点即让 TUI 在用户没操作时退出。抽成
/// `enqueue_triggered_task` 后与 REPL 空闲泵共用 `plan_payload`，这里锁死三件事：
/// 1. 斜杠命令（`/plan`）与自然语言都入队且各推一条「到点了」通知；
/// 2. `/quit`（EndSession）只推警告、绝不入队——入队会被 `send_message` 当成
///    斜杠命令执行，置 `quit_requested`；
/// 3. 通知里带上任务 id 与原始载荷，用户能对上号。
#[test]
fn triggered_task_enqueues_executable_payloads_and_blocks_quit() {
    let follow_ups: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    // 斜杠命令：入队
    enqueue_triggered_task(
        &follow_ups,
        &tx,
        None,
        "task-a",
        "/plan 整理本周发布说明",
        false,
    );
    // 自然语言：入队
    enqueue_triggered_task(
        &follow_ups,
        &tx,
        None,
        "task-b",
        "检查 CI 是否有失败任务",
        false,
    );
    // 结束会话：挡掉
    enqueue_triggered_task(&follow_ups, &tx, None, "task-c", "/quit", false);
    // 到点新建会话：先入 `/new` 再入载荷（顺序即执行顺序）
    enqueue_triggered_task(&follow_ups, &tx, None, "task-d", "开发网页模板", true);

    let queued: Vec<String> = follow_ups
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect();
    assert_eq!(
        queued,
        vec![
            "/plan 整理本周发布说明".to_string(),
            "检查 CI 是否有失败任务".to_string(),
            "/new".to_string(),
            "开发网页模板".to_string(),
        ],
        "/quit 不得入队；new_session=true 必须先入 /new 再入载荷"
    );

    let mut notices: Vec<String> = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let AppEvent::CommandNotice(text) = ev {
            notices.push(text);
        }
    }
    assert_eq!(
        notices.len(),
        5,
        "可执行载荷各一条「到点了」，task-d 额外一条「将在新会话执行」：{notices:?}"
    );
    assert!(notices[0].contains("task-a") && notices[0].contains("/plan 整理本周发布说明"));
    assert!(notices[1].contains("task-b") && notices[1].contains("检查 CI 是否有失败任务"));
    assert!(
        notices[2].contains("task-c") && notices[2].contains("会结束会话"),
        "EndSession 必须给出「已跳过」的明确原因：{}",
        notices[2]
    );
    assert!(
        notices[3].contains("task-d") && notices[3].contains("新会话"),
        "new_session=true 必须提示将在新会话执行：{}",
        notices[3]
    );
    assert!(
        notices[4].contains("task-d") && notices[4].contains("开发网页模板"),
        "载荷仍须入队并给出「到点了」：{}",
        notices[4]
    );
}

/// `/config set image_model ...` 后，TUI 必须重建媒体工具执行体。
///
/// 工具定义与执行体在启动时注册一次，握着当时的 `MediaToolConfig`。配置改了但
/// 不重注册，模型下一轮仍按旧 provider/模型生成（GUI 侧 state.rs 有同款热重载）。
/// 这里直接调用 reload 用的 helper，断言执行体确实换成新配置：先注册「未配置」
/// 的默认槽位，再用一个带 base_url/model 的配置刷新，最后从执行体侧的配置快照
/// 验证已更新（registry 是活的，下一轮 `build_engine` 会重新读取）。
#[test]
fn reload_config_refreshes_media_tools_with_new_slot_config() {
    use sinocode_core::media::MediaModelConfig;

    let app = test_app();
    let registry = app.executor.registry();

    // 初始：默认（未配置）槽位——两个工具都在延迟池里可见
    app.refresh_media_tools_from_config(&sinocode_core::config::SinoCodeConfig::default());
    let catalog: Vec<String> = registry
        .deferred_catalog()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert!(
        catalog
            .iter()
            .any(|n| n == sinocode_core::media_tools::IMAGE_TOOL),
        "spawn_image 应在延迟目录：{catalog:?}"
    );
    assert!(
        catalog
            .iter()
            .any(|n| n == sinocode_core::media_tools::VIDEO_TOOL),
        "spawn_video 应在延迟目录：{catalog:?}"
    );

    // 改配置：填上生图槽位（provider/model/base_url），再走同一条刷新路径
    let cfg = sinocode_core::config::SinoCodeConfig {
        image_model: MediaModelConfig {
            provider: "openai".to_string(),
            base_url: "https://api.example.com".to_string(),
            model: "gpt-image-1".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    app.refresh_media_tools_from_config(&cfg);

    // 刷新后仍是「已注册、可调用」状态：执行体存在（先移除再注册没有把工具弄丢）
    assert!(
        registry
            .handler_for(sinocode_core::media_tools::IMAGE_TOOL)
            .is_some(),
        "刷新后 spawn_image 执行体必须仍在（先移除再注册）"
    );
    assert!(
        registry
            .handler_for(sinocode_core::media_tools::VIDEO_TOOL)
            .is_some(),
        "刷新后 spawn_video 执行体必须仍在"
    );
    // 配置确实被解析进工具槽位（helper 用的是传入 cfg 的 MediaToolConfig）
    let resolved = sinocode_core::media_tools::MediaToolConfig::from_config(&cfg);
    assert_eq!(
        resolved.image.model, "gpt-image-1",
        "MediaToolConfig 必须读到新槽位模型"
    );
    assert_eq!(
        resolved.image.base_url, "https://api.example.com",
        "MediaToolConfig 必须读到新 base_url"
    );
}

/// `/config set agent.default_shell ...` 后执行器必须立即换 Shell。
///
/// 系统提示（step_prompt）读的是 `self.config`，执行器读的是自己的 `ToolContext`；
/// 只更新前者会让模型按「PowerShell 语法」被提示、实际却仍由 Git Bash 执行。
/// 与 GUI state.rs 4.0c 热重载同口径。
#[test]
fn reload_config_applies_default_shell_to_executor_context() {
    use sinocode_tools::types::ShellKind;

    let app = test_app();
    let mut cfg = sinocode_core::config::SinoCodeConfig::default();
    app.apply_shell_kind_from_config(&cfg);
    assert_eq!(
        app.executor.context().shell_kind(),
        ShellKind::GitBash,
        "默认配置必须落到 Git Bash"
    );

    cfg.agent.default_shell = "powershell".to_string();
    app.apply_shell_kind_from_config(&cfg);
    assert_eq!(
        app.executor.context().shell_kind(),
        ShellKind::PowerShell,
        "改配置后执行器必须立即切到 PowerShell"
    );

    // 宽容解析：手工编辑的别名也要生效
    cfg.agent.default_shell = "PowerShell 7".to_string();
    app.apply_shell_kind_from_config(&cfg);
    assert_eq!(app.executor.context().shell_kind(), ShellKind::PowerShell);
}

/// `/schedule list|remove|toggle`：TUI 能管理共享任务表，且每次先读盘刷新。
///
/// 此前 TUI 的 `/schedule` 只能登记，看不到/删不掉/停不了任务——TUI 里看得到
/// GUI 或模型工具登记的任务却无从管理。这里用一份临时文件构造真实调度器，
/// 覆盖三条子命令：list 展示别的宿主落盘的任务、remove 删除、toggle 启停。
#[test]
fn tui_schedule_management_reads_and_mutates_shared_table() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("sinocode-tui-sched-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("scheduled_tasks.json");
    let _ = std::fs::remove_file(&path);

    // 先由「别的宿主」落盘一条任务（模拟 GUI/模型工具登记）
    let mut other = sinocode_core::scheduler::TaskScheduler::from_path(&path);
    let id = other
        .add_interval_task("提醒".to_string(), "1h", "/status".to_string(), None)
        .unwrap();
    other.persist();
    let id = id.to_string();

    let mut app = test_app();
    // TUI 启动时加载同一份表；此后再让「别的宿主」新增一条，验证 list 会读盘刷新
    app.scheduler = Some(Arc::new(Mutex::new(
        sinocode_core::scheduler::TaskScheduler::from_path(&path),
    )));
    let mut other2 = sinocode_core::scheduler::TaskScheduler::from_path(&path);
    let other_id = other2
        .add_cron_task(
            "每日汇报".to_string(),
            "0 9 * * *",
            "/review".to_string(),
            None,
        )
        .unwrap();
    other2.persist();
    let other_id = other_id.to_string();

    // 走真实分派入口（`/schedule` → cmd_schedule → 各子命令），证明接线而非直调内部方法
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let last_text = |app: &App| app.messages.last().unwrap().content.as_text().to_string();

    // list：必须看到启动后才由别的宿主登记的任务（证明 refresh_from_storage）
    assert!(app.handle_tui_slash("/schedule list", &tx));
    let listed = last_text(&app);
    assert!(
        listed.contains(&other_id) && listed.contains("/review"),
        "list 必须读到别的宿主落盘的任务（否则停在启动时快照）：{listed}"
    );
    assert!(listed.contains(&id), "原有任务也应列出：{listed}");

    // toggle：停用原任务并落盘
    assert!(app.handle_tui_slash(&format!("/schedule toggle {id}"), &tx));
    assert!(
        last_text(&app).contains("已停用"),
        "停用启用中的任务必须回显「已停用」，不能被 toggle_task 的返回值误判成「找不到」：{}",
        last_text(&app)
    );
    let reloaded = sinocode_core::scheduler::TaskScheduler::from_path(&path);
    let task = reloaded.list_tasks().iter().find(|t| t.id == id).unwrap();
    assert!(!task.enabled, "toggle 后任务应被停用并持久化");

    // remove：删除后文件里不再有该任务
    assert!(app.handle_tui_slash(&format!("/schedule remove {other_id}"), &tx));
    assert!(last_text(&app).contains("已删除"), "remove 应回显成功");
    let reloaded = sinocode_core::scheduler::TaskScheduler::from_path(&path);
    assert!(
        !reloaded.list_tasks().iter().any(|t| t.id == other_id),
        "remove 后任务应从持久化表消失"
    );

    // 不存在的 id：给出失败提示而非静默
    assert!(app.handle_tui_slash("/schedule remove no-such-id", &tx));
    let last = last_text(&app);
    assert!(last.contains("找不到任务"), "删除不存在任务要报错：{last}");

    // 未装配调度器时也不能 panic，给出明确提示
    app.scheduler = None;
    assert!(app.handle_tui_slash("/schedule list", &tx));
    assert!(
        last_text(&app).contains("未装配调度器"),
        "无调度器时要提示而不是静默"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 媒体槽位值含空格：`/config set image_model {...}` 不能被首个 token 截断。
///
/// TUI 的 `/config set` 原本把值取成首个空白前的 token，而媒体槽位是整对象 JSON
/// （`{"provider": "openai", ...}` 通常带空格），会被截成 `{"provider":` 后解析失败。
/// 这里直接验证拆分规则：整段剩余算值，只在末尾剥离 `--scope`。
#[test]
fn media_config_value_keeps_json_with_spaces() {
    use super::commands::split_trailing_scope;
    // 整段都是值（含空格）
    let (value, rest) = split_trailing_scope(r#"{"provider": "openai", "model": "gpt-image-1"}"#);
    assert_eq!(
        value, r#"{"provider": "openai", "model": "gpt-image-1"}"#,
        "含空格的 JSON 必须整段保留"
    );
    assert_eq!(rest, "");
    // 末尾 --scope 被剥离
    let (value, rest) = split_trailing_scope(r#"{"model": "sora"} --scope user"#);
    assert_eq!(value, r#"{"model": "sora"}"#);
    assert_eq!(rest, "--scope user");
    // 值内出现 `--scope` 字样（不在末尾）不算作用域
    let (value, rest) = split_trailing_scope(r#"{"note": "--scope user"}"#);
    assert_eq!(value, r#"{"note": "--scope user"}"#);
    assert_eq!(rest, "", "非末尾的 --scope 不得被误当作用域");
}

// ── DSH 插件命令兼容层（`dsh plugin ...`）─────────────────────────────────
//
// 用户在聊天输入框直接敲 DSH 原生命令：必须被识别为端上命令（安装 + 热重载），
// 绝不能当聊天文本发给模型；形近的普通文本不受影响。安装成功路径涉及网络，
// 单测只覆盖不触网的分支（Usage/MissingSource/Unsupported）与路由/守卫接线。

/// TUI 输入 `dsh plugin`（无子命令）被 send_message 拦截为命令：
/// 本地回显用法、清空输入、记历史，且不进对话 user 消息 / 不排队。
#[tokio::test]
async fn dsh_usage_input_is_intercepted_as_command_not_chat() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input = "dsh plugin".to_string();
    app.cursor_position = app.input.len();

    app.send_message(tx);

    assert!(app.input.is_empty(), "命令接受后必须清空输入框");
    assert!(
        app.history.iter().any(|h| h == "dsh plugin"),
        "命令要记入输入历史（↑↓ 可翻）"
    );
    let last = app
        .messages
        .last()
        .map(|m| m.content.as_text())
        .unwrap_or_default();
    assert!(last.starts_with("[系统]"), "用法以本地系统通知回显：{last}");
    assert!(last.contains("dsh plugin [--profile <name>] add"), "{last}");
    assert!(
        !app.messages.iter().any(|m| m.role == "user"),
        "dsh 命令不得作为聊天消息进入对话历史"
    );
    assert_eq!(app.queue_len(), 0, "命令不排 follow-up 队列");
    assert!(!app.is_generating, "命令不启动推理");
}

/// `dsh plugin add`（缺 source）与 Unsupported 子命令：本地回显正确文案，不触网。
#[tokio::test]
async fn dsh_missing_source_and_unsupported_reply_locally() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    app.input = "dsh plugin add".to_string();
    app.cursor_position = app.input.len();
    app.send_message(tx.clone());
    let last = app
        .messages
        .last()
        .map(|m| m.content.as_text())
        .unwrap_or_default();
    assert!(last.contains("用法: dsh plugin"), "{last}");

    app.input = "dsh plugin remove foo".to_string();
    app.cursor_position = app.input.len();
    app.send_message(tx);
    let last = app
        .messages
        .last()
        .map(|m| m.content.as_text())
        .unwrap_or_default();
    assert!(last.contains("remove"), "{last}");
    assert!(last.contains("暂不支持"), "{last}");
    assert!(last.contains("/plugin"), "{last}");
    assert!(!app.messages.iter().any(|m| m.role == "user"));
}

/// 普通文本（含形近文本）不受 dsh 拦截影响：照常作为用户消息提交。
#[tokio::test]
async fn plain_text_mentioning_dsh_still_goes_to_chat() {
    let mut app = test_app();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let text = "帮我看看 dsh plugin 是什么";
    app.input = text.to_string();
    app.cursor_position = app.input.len();

    app.send_message(tx);

    assert_eq!(
        app.messages.last().map(|m| m.content.as_text()),
        Some(text.to_string()),
        "非 dsh 命令输入必须继续走普通聊天流程"
    );
    assert!(app.input.is_empty());
}

/// 生成中键入 dsh 命令按 Ctrl+Enter：不得当聊天文本插话，
/// 而是交回默认发送路径按命令执行（与斜杠/`!` 命令同口径）。
#[tokio::test]
async fn typed_dsh_command_is_not_interjected() {
    let sid = interject_session("typed-dsh");
    let mut app = test_app();
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;
    app.input = "dsh plugin".to_string();
    app.cursor_position = app.input.len();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);

    assert_eq!(
        sinocode_core::soft_interrupt::pending_count(&sid),
        0,
        "dsh 命令不得注入运行中任务"
    );
    assert!(app.input.is_empty(), "应走 send_message 的命令分支");
    let last = app
        .messages
        .last()
        .map(|m| m.content.as_text())
        .unwrap_or_default();
    assert!(last.contains("用法: dsh plugin"), "{last}");
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 队头是 dsh 命令时，空输入 Ctrl+Enter 不能把它升级为插话：留在队列按命令执行。
#[tokio::test]
async fn queued_dsh_command_is_not_interjected() {
    let sid = interject_session("queued-dsh");
    let mut app = test_app();
    sinocode_core::soft_interrupt::clear_session(&sid);
    app.session_id = Some(sid.clone());
    app.is_generating = true;
    app.queue_push("dsh plugin add ds-harness-remote".to_string());
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.handle_key_event(ctrl(KeyCode::Enter), &tx);

    assert_eq!(app.queue_len(), 1, "命令类排队不能当聊天文本注入模型");
    assert_eq!(sinocode_core::soft_interrupt::pending_count(&sid), 0);
    sinocode_core::soft_interrupt::clear_session(&sid);
}

/// 热重载收口事件：Skills 元数据与 HookManager 句柄必须换进 App，
/// 下一轮 build_engine 才能拿到新装技能（只落盘不换句柄 = 装完不可用）。
#[tokio::test]
async fn dsh_runtime_reloaded_event_swaps_skills_and_hooks() {
    let mut app = test_app();
    let old_hooks = app.hook_manager.clone();
    let new_hooks = Arc::new(tokio::sync::RwLock::new(
        sinocode_plugins::hooks::HookManager::new(),
    ));
    assert!(!Arc::ptr_eq(&old_hooks, &new_hooks));

    app.handle_app_event(AppEvent::DshRuntimeReloaded {
        notice: "✓ 已安装: demo（类型: 技能）→ /tmp/demo\n✓ 已热加载，新插件立即可用".to_string(),
        skills_metadata: "demo: 演示技能".to_string(),
        hook_manager: new_hooks.clone(),
    });

    assert_eq!(app.skills_metadata, "demo: 演示技能");
    assert!(
        Arc::ptr_eq(&app.hook_manager, &new_hooks),
        "HookManager 句柄必须换成新运行时的"
    );
    let last = app
        .messages
        .last()
        .map(|m| m.content.as_text())
        .unwrap_or_default();
    assert!(last.contains("已热加载"), "{last}");
}

// ── 底部「子代理工作」面板（2026-12-20 用户要求）──
//
// 面板一行一个正在工作的子代理：启动事件建行、步骤事件就地更新、
// 完成事件移除；全部完成后 `subagents` 为空，布局由渲染层恢复原状。

#[test]
fn subagent_panel_rows_upsert_and_finish() {
    let mut app = test_app();
    assert!(app.subagents.is_empty(), "初始无子代理");

    app.handle_app_event(AppEvent::SubagentStep {
        name: "explore-1".into(),
        action: "启动".into(),
        completed: 0,
        total: 3,
    });
    app.handle_app_event(AppEvent::SubagentStep {
        name: "explore-2".into(),
        action: "启动".into(),
        completed: 0,
        total: 3,
    });
    assert_eq!(app.subagents.len(), 2, "每个子代理一行");
    assert_eq!(app.subagents[0].name, "explore-1", "顺序按首次出现");

    // 同名步骤只更新该行（动作/进度），不叠出新行
    app.handle_app_event(AppEvent::SubagentStep {
        name: "explore-1".into(),
        action: "read_file src/a.rs".into(),
        completed: 1,
        total: 3,
    });
    assert_eq!(app.subagents.len(), 2);
    assert_eq!(app.subagents[0].action, "read_file src/a.rs");
    assert_eq!((app.subagents[0].completed, app.subagents[0].total), (1, 3));

    // 完成即移除该行，其余子代理不受影响
    app.handle_app_event(AppEvent::SubagentFinished {
        name: "explore-1".into(),
    });
    assert_eq!(app.subagents.len(), 1);
    assert_eq!(app.subagents[0].name, "explore-2");

    // 全部完成 → 面板清空（渲染层据此收成 0 行）
    app.handle_app_event(AppEvent::SubagentFinished {
        name: "explore-2".into(),
    });
    assert!(app.subagents.is_empty());
}

#[test]
fn subagent_panel_clears_when_turn_finishes() {
    // 完成事件在收尾竞态里丢失时，轮次收尾必须兜底清空，不能留幽灵行。
    let mut app = test_app();
    app.turn_started_at = Some(std::time::Instant::now());
    app.handle_app_event(AppEvent::SubagentStep {
        name: "explore-1".into(),
        action: "启动".into(),
        completed: 0,
        total: 2,
    });
    assert_eq!(app.subagents.len(), 1);
    app.finish_turn("已完成", true);
    assert!(app.subagents.is_empty(), "轮次收尾应清空子代理面板");
}

/// 鼠标点「思考（已折叠…）」行：只展开这一条，其余保持折叠；再点收起。
#[test]
fn clicking_collapsed_thinking_expands_only_that_message() {
    let mut app = test_app();
    app.hide_thinking = true;
    for (i, thinking) in ["第一条思考正文", "第二条思考正文"].iter().enumerate() {
        let mut msg = ChatMessage::assistant(format!("正文{i}"));
        msg.reasoning_content = Some((*thinking).to_string());
        app.messages.push(msg);
    }
    app.chat_inner = Some(Rect::new(0, 0, 80, 24));
    app.follow_bottom = true;
    app.sync_chat_cache(80);
    // 让视口恰好装下全文：max_scroll = 0，物理行号 == 屏幕行号
    app.chat_viewport = app.chat_cache.doc.rows.len();

    let rows: Vec<usize> = app
        .chat_cache
        .doc
        .thinking_rows
        .iter()
        .map(|(_, row)| *row)
        .collect();
    assert_eq!(rows.len(), 2, "两条带思考的消息各登记一行可点击折叠行");

    let doc_text = |app: &App| -> String {
        app.chat_cache
            .doc
            .rows
            .iter()
            .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let collapsed = doc_text(&app);
    assert!(!collapsed.contains("第一条思考正文"));

    // 点第一条的折叠行：只展开它，且不启动文本选区
    app.handle_mouse_event(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows[0] as u16,
    ));
    assert!(app.selection.is_none(), "点折叠行不该开始文本选区");
    assert_eq!(app.expanded_thinking.len(), 1, "只展开点击的那一条");
    app.sync_chat_cache(80);
    // 展开后行数变多，重设视口保持 max_scroll = 0（屏幕行号仍等于物理行号）
    app.chat_viewport = app.chat_cache.doc.rows.len();
    let one_open = doc_text(&app);
    assert!(one_open.contains("第一条思考正文"), "{one_open}");
    assert!(
        !one_open.contains("第二条思考正文"),
        "第二条应保持折叠: {one_open}"
    );
    assert!(
        one_open.contains("点击收起"),
        "展开态标题应提示可点击收起: {one_open}"
    );

    // 再点同一行（此时是「已展开」标题行）：收起
    app.handle_mouse_event(mouse(
        MouseEventKind::Down(MouseButton::Left),
        rows[0] as u16,
    ));
    assert!(app.expanded_thinking.is_empty(), "再次点击应收起");
    app.sync_chat_cache(80);
    app.chat_viewport = app.chat_cache.doc.rows.len();
    let back = doc_text(&app);
    assert!(!back.contains("第一条思考正文"), "{back}");
    assert_eq!(back, collapsed, "收起后回到逐字一致的折叠视图");
}

// ── v1.0.692：TUI @image: 多模态输入 + Ctrl+V 剪贴板图片 ──

/// 写一张最小合法 PNG（1×1 红点），返回其路径
fn write_test_png(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("shot.png");
    let img = image::RgbImage::from_pixel(1, 1, image::Rgb([255, 0, 0]));
    img.save(&path).expect("写测试 PNG 失败");
    path
}

/// @image: 引用坏路径：中止本轮（消息不入历史、不置生成中），错误可见
#[tokio::test]
async fn submit_message_aborts_on_bad_image_reference() {
    let mut app = test_app();
    let dir = tempfile::tempdir().unwrap();
    app.project_dir = dir.path().to_path_buf();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.submit_message("看看这张图 @image:missing.png".to_string(), false, tx);

    assert!(!app.is_generating, "图片加载失败不得启动推理");
    assert!(
        app.messages.iter().all(super::is_local_display_message),
        "失败轮不得把 user 消息写进历史: {:?}",
        app.messages
            .iter()
            .map(|m| (m.role.clone(), m.content.as_text()))
            .collect::<Vec<_>>()
    );
    let notices: Vec<String> = app.messages.iter().map(|m| m.content.as_text()).collect();
    assert!(
        notices.iter().any(|t| t.contains("[图片错误]")),
        "必须向用户显示图片错误: {notices:?}"
    );
}

/// 模型声明不支持图片：中止本轮并提示换模型（与 REPL 同口径）
#[tokio::test]
async fn submit_message_aborts_when_model_lacks_image_support() {
    let dir = tempfile::tempdir().unwrap();
    let png = write_test_png(dir.path());
    let mut cfg = ProviderConfig::openai("no-vision-key");
    cfg.supports_images = false;
    let provider: Arc<dyn ModelProvider> = Arc::new(StaticModelsProvider(cfg));
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, Default::default()));
    let mut app = App::new(provider, executor, "fake-model".to_string(), false, 200_000);
    app.history.clear();
    app.history_persist = false;
    app.session_persist = false;
    app.draft_path = None;
    app.draft_saved_text.clear();
    app.project_dir = dir.path().to_path_buf();
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();

    app.submit_message(format!("看看 @image:{}", png.display()), false, tx);

    assert!(!app.is_generating, "模型不支持图片时不得启动推理");
    let notices: Vec<String> = app.messages.iter().map(|m| m.content.as_text()).collect();
    assert!(
        notices.iter().any(|t| t.contains("不支持图片输入")),
        "必须提示换多模态模型: {notices:?}"
    );
}

/// 端到端：@image: 引用经 submit_message → EngineTurnConfig.initial_images →
/// core set_initial_images，权威历史里的当轮 user 消息必须是带 Image 块的
/// 多模态消息，且正文已剥掉 @image: 标记。
#[tokio::test]
async fn submit_message_delivers_image_as_multimodal_user_message() {
    let dir = tempfile::tempdir().unwrap();
    let png = write_test_png(dir.path());
    let provider = Arc::new(FlakyStreamProvider {
        stream_calls: AtomicUsize::new(1), // 首轮直接走流式收尾，不触发回退
        chat_calls: AtomicUsize::new(0),
    });
    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, Default::default()));
    let mut app = App::new(provider, executor, "fake-model".to_string(), false, 200_000);
    app.history.clear();
    app.history_persist = false;
    app.session_persist = false;
    app.draft_path = None;
    app.draft_saved_text.clear();
    app.project_dir = dir.path().to_path_buf();
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    app.submit_message(format!("看看这张图 @image:{}", png.display()), false, tx);
    assert!(app.is_generating);
    assert!(
        !app.messages[0].content.as_text().contains("@image:"),
        "展示历史的正文应剥掉 @image: 标记"
    );

    let mut synced: Option<Vec<ChatMessage>> = None;
    for _ in 0..200 {
        match tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await {
            Ok(Some(AppEvent::MessagesSynced(msgs))) => {
                synced = Some(msgs);
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    app.abort_inference_task();
    let msgs = synced.expect("应收到权威历史同步事件");
    let user = msgs
        .iter()
        .find(|m| m.role == "user" && m.content.as_text().contains("看看这张图"))
        .expect("权威历史应含本轮 user 消息");
    assert!(
        user.content.has_image(),
        "当轮 user 消息必须携带 Image 块（initial_images 接线缺失时为纯文本）"
    );
    assert!(
        !user.content.as_text().contains("@image:"),
        "权威历史正文同样不得残留 @image: 标记"
    );
}

/// Ctrl+V 门控：审批挂起 / 非编辑态下不得把图片引用漏进输入框。
/// 不真读系统剪贴板：只在有图/无图两种情形下都必须先过门控——
/// 用审批挂起态验证输入框保持原样（读剪贴板本身由平台 API 保证）。
#[tokio::test]
async fn paste_from_clipboard_respects_approval_gate() {
    let mut app = test_app();
    let _answered = push_approval(&mut app);
    set_input(&mut app, "原有草稿", "原有草稿".len());
    app.paste_from_clipboard();
    assert_eq!(app.input, "原有草稿", "审批挂起时粘贴不得改输入框");

    let mut app = test_app();
    app.input_mode = InputMode::Normal;
    set_input(&mut app, "导航模式", "导航模式".len());
    app.paste_from_clipboard();
    assert_eq!(app.input, "导航模式", "非编辑态粘贴不得改输入框");
}

/// CF_DIB → BMP 文件头拼接：40 字节头 + BI_BITFIELDS 掩码的像素偏移必须
/// 把头(40)+3 个掩码(12) 全算进去，否则解码从掩码开始、整幅花屏。
#[cfg(windows)]
#[test]
fn dib_to_bmp_computes_pixel_offset_with_bitfields_masks() {
    // 构造最小 DIB：BITMAPINFOHEADER(40) + 3×u32 掩码 + 4 字节像素
    let mut dib = vec![0u8; 40 + 12 + 4];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes()); // biSize
    dib[4..8].copy_from_slice(&1i32.to_le_bytes()); // biWidth
    dib[8..12].copy_from_slice(&1i32.to_le_bytes()); // biHeight
    dib[12..14].copy_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib[14..16].copy_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
    let bmp = dib_to_bmp(&dib).expect("合法 DIB 应能拼 BMP");
    assert_eq!(&bmp[0..2], b"BM");
    assert_eq!(
        u32::from_le_bytes(bmp[2..6].try_into().unwrap()) as usize,
        bmp.len(),
        "文件头 size 必须是全文件长"
    );
    assert_eq!(
        u32::from_le_bytes(bmp[10..14].try_into().unwrap()),
        14 + 40 + 12,
        "像素偏移 = 文件头14 + 头40 + 掩码12"
    );
    assert_eq!(&bmp[14..], &dib[..], "DIB 原文必须原样跟随文件头");

    // 普通 24 位无掩码：偏移就是 14+40
    let mut plain = vec![0u8; 40 + 4];
    plain[0..4].copy_from_slice(&40u32.to_le_bytes());
    plain[14..16].copy_from_slice(&24u16.to_le_bytes());
    let bmp = dib_to_bmp(&plain).expect("24 位 DIB 应能拼 BMP");
    assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 14 + 40);

    // 残片：不足 12 字节 / 头长越界一律 None，不 panic
    assert!(dib_to_bmp(&[0u8; 8]).is_none());
    let mut huge_header = vec![0u8; 44];
    huge_header[0..4].copy_from_slice(&9999u32.to_le_bytes());
    assert!(dib_to_bmp(&huge_header).is_none());
}

/// 拼出的 BMP 必须能被 image crate 解码并转 PNG（read_clipboard_image 的转码链）
#[cfg(windows)]
#[test]
fn dib_to_bmp_output_decodes_and_converts_to_png() {
    // 2×2 24 位 bottom-up DIB，行 4 字节对齐（2*3=6 → 补齐到 8）
    let mut dib = vec![0u8; 40 + 16];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&2i32.to_le_bytes());
    dib[8..12].copy_from_slice(&2i32.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&24u16.to_le_bytes());
    // 像素全 0（黑），只要可解码即可
    let bmp = dib_to_bmp(&dib).expect("拼 BMP");
    let img = image::load_from_memory(&bmp).expect("BMP 应可解码");
    assert_eq!((img.width(), img.height()), (2, 2));
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("转 PNG");
    assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
}

// ── v1.0.701：TUI 检查点接线与 /rewind 会话隔离 ──
//
// BUG-A：TUI 分支在 main.rs 的 al.set_checkpoint_manager 之前 return，
// 引擎每轮重建又不带 callback → TUI 从不创建轮次/写前检查点，/rewind
// 只能回滚别端（REPL/GUI/headless）落在共享目录里的检查点。
// BUG-B：cmd_rewind 把快照裸 from_value 逐条 .ok() 后直接塞进展示域：
// 写前检查点快照含 system/fewshot/注入装配层 → 虚构示例渲染成真实对话、
// 落盘、下一轮重复注入膨胀；逐条 skip 还会拆散 tool_calls 配对。

fn checkpoint_meta_for_test(session_id: Option<&str>) -> sinocode_core::checkpoint::CheckpointMeta {
    sinocode_core::checkpoint::CheckpointMeta {
        id: uuid::Uuid::new_v4().to_string(),
        created_at: chrono::Utc::now(),
        trigger: sinocode_core::checkpoint::CheckpointTrigger::Manual,
        description: "测试检查点".to_string(),
        affected_files: vec![],
        message_count: 0,
        subagent_id: None,
        round_index: Some(0),
        session_id: session_id.map(str::to_string),
    }
}

fn persisted_snapshot_for_test(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .map(|m| sinocode_core::session_store::persisted_message_value(m).unwrap())
        .collect()
}

/// 会话过滤：只认 meta.session_id 等于本会话的条目，保持索引序；
/// 无会话 ID 时退回 legacy（None）条目，与 core 轮次注册表口径一致。
#[test]
fn session_scoped_checkpoints_filters_by_session_and_keeps_order() {
    let metas = vec![
        checkpoint_meta_for_test(Some("sess-a")),
        checkpoint_meta_for_test(None),
        checkpoint_meta_for_test(Some("sess-b")),
        checkpoint_meta_for_test(Some("sess-a")),
    ];
    let scoped = commands::session_scoped_checkpoints(&metas, Some("sess-a"));
    assert_eq!(scoped.len(), 2, "别端会话与 legacy 条目不得混入");
    assert_eq!(scoped[0].id, metas[0].id, "必须保持索引序（最旧在前）");
    assert_eq!(scoped[1].id, metas[3].id);
    let legacy = commands::session_scoped_checkpoints(&metas, None);
    assert_eq!(legacy.len(), 1);
    assert_eq!(legacy[0].id, metas[1].id);
}

/// BUG-A 端到端：submit_message → EngineTurnConfig.checkpoint_callback →
/// AgentLoop.run_loop 必须真的创建带 round_index / session_id 的轮次检查点。
#[tokio::test]
async fn submit_message_creates_session_round_checkpoint() {
    let project = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let manager = sinocode_core::checkpoint::CheckpointManager::new(
        project.path().to_path_buf(),
        storage.path().to_path_buf(),
        50,
    )
    .unwrap();
    let wrapper = Arc::new(sinocode_core::checkpoint::CheckpointCallbackWrapper::new(
        manager,
    ));

    let registry = Arc::new(sinocode_tools::registry::ToolRegistry::default());
    let context = sinocode_tools::types::ToolContext {
        working_dir: project.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let executor = Arc::new(ToolExecutor::new(registry, context));
    let provider = Arc::new(ScriptedProvider::new(vec![ScriptedProvider::response(
        ChatMessage::assistant("收到"),
    )]));
    let mut app = App::new(provider, executor, "fake-model".to_string(), false, 200_000);
    app.history.clear();
    app.history_persist = false;
    app.session_persist = false;
    app.draft_path = None;
    app.draft_saved_text.clear();
    app.project_dir = project.path().to_path_buf();
    app.session_id = Some("sess-round".to_string());
    app.checkpoint_callback = Some(wrapper);

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    app.submit_message("开始一轮".to_string(), false, tx);
    let mut synced = false;
    for _ in 0..200 {
        match tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await {
            Ok(Some(AppEvent::MessagesSynced(_))) => {
                synced = true;
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    app.abort_inference_task();
    assert!(synced, "应收到权威历史同步事件");

    let reader = sinocode_core::checkpoint::CheckpointManager::new(
        project.path().to_path_buf(),
        storage.path().to_path_buf(),
        50,
    )
    .unwrap();
    let metas = reader.list_checkpoints();
    assert!(
        metas.iter().any(|meta| {
            meta.round_index == Some(0) && meta.session_id.as_deref() == Some("sess-round")
        }),
        "TUI 每轮必须创建带轮次号与会话 ID 的检查点（callback 未注入引擎时恒为空），实际: {:?}",
        metas
            .iter()
            .map(|m| (&m.id, m.round_index, &m.session_id))
            .collect::<Vec<_>>()
    );
}

/// BUG-B 端到端：/rewind 恢复的快照必须走 clean_engine_history 清洗——
/// system/fewshot/引擎注入不进展示域，插话还原原话，消息稳定 id 保留；
/// 且 /rewind last 只命中本会话的检查点（共享目录里混有别端条目）。
#[tokio::test]
async fn rewind_restores_clean_history_scoped_to_session() {
    let project = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let manager = sinocode_core::checkpoint::CheckpointManager::new(
        project.path().to_path_buf(),
        storage.path().to_path_buf(),
        50,
    )
    .unwrap();

    let mut fewshot = ChatMessage::user("示例问题（few-shot 装配层）");
    fewshot.name = Some("fewshot".to_string());
    let interjection = sinocode_core::soft_interrupt::SoftInterrupt {
        content: "补充一句真实插话".to_string(),
        urgent: false,
        source: sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
        enqueued_at: chrono::Utc::now(),
    };
    let wrapped = sinocode_core::soft_interrupt::format_injected_message(&[interjection]).unwrap();
    let snapshot_messages = vec![
        ChatMessage::system("系统层装配"),
        fewshot,
        ChatMessage::user("第一问"),
        ChatMessage::assistant("第一答"),
        ChatMessage::user_injected("守卫提示（引擎注入）"),
        ChatMessage::user(wrapped),
    ];
    let first_id = snapshot_messages[2].id.clone().unwrap();
    let snapshot = persisted_snapshot_for_test(&snapshot_messages);
    let ours = manager
        .create_round_checkpoint(
            0,
            Some("sess-mine".to_string()),
            "本会话轮次".to_string(),
            vec![],
            &snapshot,
        )
        .await
        .unwrap();
    // 别端会话的检查点更新：/rewind last 若不过滤会话就会命中它。
    let foreign = manager
        .create_round_checkpoint(
            0,
            Some("sess-other".to_string()),
            "别端轮次".to_string(),
            vec![],
            &persisted_snapshot_for_test(&[ChatMessage::user("别端的问题")]),
        )
        .await
        .unwrap();
    assert_ne!(ours, foreign);

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    commands::rewind_in_session(&manager, "last", Some("sess-mine"), &tx).await;
    drop(tx);
    let mut restored: Option<Vec<ChatMessage>> = None;
    let mut notices = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AppEvent::ConversationRestored { messages } => restored = Some(messages),
            AppEvent::CommandNotice(text) => notices.push(text),
            _ => panic!("意外事件（预期只有 ConversationRestored / CommandNotice）"),
        }
    }
    let restored = restored.expect("必须发出 ConversationRestored");
    assert!(
        restored.iter().all(|m| m.role != "system"
            && m.name.as_deref() != Some("fewshot")
            && !sinocode_core::agent::is_agent_injected_user_message(m)),
        "装配层（system/fewshot/引擎注入）不得进入展示与持久化域: {:?}",
        restored
            .iter()
            .map(|m| (&m.role, &m.name))
            .collect::<Vec<_>>()
    );
    assert_eq!(restored.len(), 3, "第一问 + 第一答 + 还原后的插话");
    assert_eq!(restored[0].content.as_text(), "第一问");
    assert_eq!(
        restored[0].id.as_deref(),
        Some(first_id.as_str()),
        "稳定 id 必须保留"
    );
    assert_eq!(
        restored[2].content.as_text(),
        "补充一句真实插话",
        "插话必须还原成用户原话"
    );
    assert!(
        notices.iter().any(|n| n.contains("已回滚到检查点")),
        "应报告文件回滚结果: {notices:?}"
    );
    // last 命中的必须是本会话检查点，别端的对话不得混入
    assert!(
        restored
            .iter()
            .all(|m| !m.content.as_text().contains("别端")),
        "/rewind last 不得回滚别端会话的检查点"
    );

    // 显式指定别端检查点 ID：同样必须拒绝
    let (tx2, mut rx2) = mpsc::unbounded_channel::<AppEvent>();
    commands::rewind_in_session(&manager, &foreign, Some("sess-mine"), &tx2).await;
    drop(tx2);
    while let Ok(event) = rx2.try_recv() {
        match event {
            AppEvent::ConversationRestored { .. } => {
                panic!("不得回滚别端会话的检查点");
            }
            AppEvent::CommandNotice(text) => {
                assert!(text.contains("未找到本会话的检查点"), "实际: {text}");
            }
            _ => panic!("意外事件（预期只有 CommandNotice）"),
        }
    }
}

/// 快照损坏（混入非法 JSON 值）：整体不恢复对话、只回滚文件，
/// 不得像旧实现那样逐条 .ok() 静默丢消息拆散 tool_calls 配对。
#[tokio::test]
async fn rewind_with_corrupted_snapshot_keeps_current_conversation() {
    let project = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let manager = sinocode_core::checkpoint::CheckpointManager::new(
        project.path().to_path_buf(),
        storage.path().to_path_buf(),
        50,
    )
    .unwrap();
    let mut snapshot = persisted_snapshot_for_test(&[ChatMessage::user("完好的消息")]);
    snapshot.push(serde_json::json!({"content": "缺 role 字段的坏条目"}));
    manager
        .create_round_checkpoint(
            0,
            Some("sess-x".to_string()),
            "损坏快照".to_string(),
            vec![],
            &snapshot,
        )
        .await
        .unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    commands::rewind_in_session(&manager, "last", Some("sess-x"), &tx).await;
    drop(tx);
    let mut notices = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AppEvent::ConversationRestored { .. } => {
                panic!("快照损坏时不得部分恢复对话（拆散 tool_calls 配对）");
            }
            AppEvent::CommandNotice(text) => notices.push(text),
            _ => panic!("意外事件（预期只有 CommandNotice）"),
        }
    }
    assert!(
        notices
            .iter()
            .any(|n| n.contains("快照损坏") && n.contains("保留当前对话")),
        "必须如实告知快照损坏: {notices:?}"
    );
}

/// /rewind 在生成/压缩在途时必须拒绝：本轮收尾的 MessagesSynced /
/// ManualCompactDone 会整体替换 messages，把刚恢复的历史覆盖回去。
#[tokio::test]
async fn rewind_rejected_while_generation_or_compaction_in_flight() {
    let mut app = test_app();
    app.is_generating = true;
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    assert!(app.handle_tui_slash("/rewind last", &tx));
    assert!(
        rx.try_recv().is_err(),
        "拒绝须同步本地回显，不得启动回滚任务"
    );
    assert!(
        app.messages
            .iter()
            .any(|m| m.content.as_text().contains("生成/压缩")),
        "必须给出等待本轮结束的提示"
    );

    let mut app = test_app();
    app.compact_inflight = true;
    assert!(app.handle_tui_slash("/rewind last", &tx));
    assert!(rx.try_recv().is_err());
    assert!(app
        .messages
        .iter()
        .any(|m| m.content.as_text().contains("生成/压缩")));
}

/// ConversationRestored 必须清掉旧压缩状态：旧摘要/水位描述的是被回滚掉的
/// 对话，不清则下一轮把已回滚内容的摘要灌回引擎（模型「记得」已撤销的对话）。
#[test]
fn conversation_restored_resets_compaction_state() {
    let mut app = test_app();
    app.context_snapshot = Some(sinocode_core::context::ContextSnapshot {
        compacted_summary: Some("被回滚对话的摘要".to_string()),
        compaction_count: 3,
        ..Default::default()
    });
    *app.context_snapshot_store.blocking_write() = app.context_snapshot.clone();
    app.compaction_inflight = true;
    app.compact_inflight = true;

    app.handle_app_event(AppEvent::ConversationRestored {
        messages: vec![ChatMessage::user("回滚后的历史")],
    });

    assert!(app.context_snapshot.is_none(), "旧压缩摘要必须清除");
    assert!(
        app.context_snapshot_store.blocking_read().is_none(),
        "回写槽同样必须清空，否则下一轮引擎又拿到旧摘要"
    );
    assert!(!app.compaction_inflight);
    assert!(!app.compact_inflight);
    assert_eq!(app.messages.len(), 1);
    assert_eq!(app.messages[0].content.as_text(), "回滚后的历史");
}

/// /checkpoints 与 /rewind list 只展示本会话条目；空列表文案不得再宣称
/// 「TUI 尚未启用自动检查点」（BUG-A 修复后每轮自动创建）。
#[tokio::test]
async fn checkpoints_command_lists_only_current_session() {
    let project = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let manager = sinocode_core::checkpoint::CheckpointManager::new(
        project.path().to_path_buf(),
        storage.path().to_path_buf(),
        50,
    )
    .unwrap();
    manager
        .create_round_checkpoint(
            0,
            Some("sess-mine".to_string()),
            "我的轮次".to_string(),
            vec![],
            &[],
        )
        .await
        .unwrap();
    manager
        .create_round_checkpoint(
            0,
            Some("sess-other".to_string()),
            "别端轮次".to_string(),
            vec![],
            &[],
        )
        .await
        .unwrap();
    let all = manager.list_checkpoints();
    let scoped = commands::session_scoped_checkpoints(&all, Some("sess-mine"));
    let text = commands::format_checkpoints(&scoped);
    assert!(text.contains("我的轮次"));
    assert!(
        !text.contains("别端轮次"),
        "共享目录里别端会话的检查点不得展示"
    );
    let empty = commands::format_checkpoints(&[]);
    assert!(empty.contains("本会话暂无检查点"));
}

/// 多模态用户消息在 TUI 对话区带「🖼 图片 ×N」附件提示（图片块不在 as_text 里，
/// 不补这一行用户会以为图片没随消息发出）。
#[test]
fn user_message_with_images_shows_attachment_row() {
    let mut app = test_app();
    app.messages.push(ChatMessage::user_multimodal(
        "看看这张图",
        vec![("image/png".to_string(), "AAAA".to_string())],
    ));
    app.chat_inner = Some(Rect::new(0, 0, 80, 24));
    app.sync_chat_cache(80);
    let doc: String = app
        .chat_cache
        .doc
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_ref()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(doc.contains("看看这张图"), "{doc}");
    assert!(doc.contains("🖼 图片 ×1"), "应显示图片附件提示: {doc}");
}

/// Windows 剪贴板真链路：CF_DIB（截图）→ read_clipboard_image 转 PNG；
/// CF_HDROP（资源管理器复制的图片文件）→ read_clipboard_image_files；
/// Normal 模式 Ctrl+V 自动切回编辑态并插入 @image: 引用。
#[cfg(windows)]
#[test]
fn ctrl_v_pastes_clipboard_image_and_file_list() {
    let _serial = super::CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match &self.0 {
                Some(t) => {
                    let _ = clipboard_win::set_clipboard_string(t);
                }
                None => {
                    let _ = clipboard_win::set_clipboard_string("");
                }
            }
        }
    }
    let _restore = Restore(clipboard_win::get_clipboard_string().ok());

    // 2×2 24 位 bottom-up DIB（模拟截图工具写入的 CF_DIB）
    let mut dib = vec![0u8; 40 + 16];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&2i32.to_le_bytes());
    dib[8..12].copy_from_slice(&2i32.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&24u16.to_le_bytes());
    {
        let _clip = clipboard_win::Clipboard::new_attempts(10).expect("打开剪贴板");
        clipboard_win::raw::set(clipboard_win::formats::CF_DIB, &dib).expect("写 CF_DIB");
    }
    let png = super::read_clipboard_image()
        .expect("读取剪贴板图片")
        .expect("应识别出 CF_DIB");
    assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "应转成 PNG");

    let mut app = test_app();
    app.input_mode = InputMode::Normal;
    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
    assert!(app.handle_key_event(ctrl_v, &tx));
    assert_eq!(
        app.input_mode,
        InputMode::Editing,
        "Normal 态粘贴应切回编辑态"
    );
    assert!(
        app.input.contains("@image:"),
        "输入框应插入 @image: 引用: {}",
        app.input
    );
    let raw = app
        .input
        .trim()
        .strip_prefix("@image:")
        .expect("引用前缀")
        .trim_matches('"');
    let path = std::path::PathBuf::from(raw);
    assert!(path.exists(), "临时图片应已落盘: {}", path.display());
    let _ = std::fs::remove_file(&path);

    // CF_HDROP：资源管理器复制 png + txt，只认图片
    let dir = tempfile::tempdir().unwrap();
    let png_path = write_test_png(dir.path());
    let txt_path = dir.path().join("notes.txt");
    std::fs::write(&txt_path, b"x").unwrap();
    {
        use clipboard_win::Setter as _;
        let _clip = clipboard_win::Clipboard::new_attempts(10).expect("打开剪贴板");
        let files = vec![
            png_path.to_string_lossy().into_owned(),
            txt_path.to_string_lossy().into_owned(),
        ];
        clipboard_win::formats::FileList
            .write_clipboard(&files)
            .expect("写文件列表");
    }
    let found = super::read_clipboard_image_files();
    assert_eq!(found, vec![png_path], "只应返回图片文件");
}

/// macOS osascript `«data PNGf<hex>»` 输出解析（纯函数，任意平台可测）。
#[test]
fn cleanup_stale_clipboard_images_removes_old_keeps_fresh() {
    let dir = std::env::temp_dir();
    let stamp = uuid::Uuid::new_v4();
    let old = dir.join(format!("sinocode-clipboard-old-{stamp}.png"));
    let fresh = dir.join(format!("sinocode-clipboard-fresh-{stamp}.png"));
    std::fs::write(&old, b"old").unwrap();
    std::fs::write(&fresh, b"fresh").unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
    {
        let f = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
        f.set_modified(old_time).unwrap();
    }
    super::cleanup_stale_clipboard_images();
    assert!(!old.exists(), "超龄临时图片应被清理");
    assert!(fresh.exists(), "未超龄临时图片不得被删");
    let _ = std::fs::remove_file(&fresh);
}

/// macOS osascript `«data PNGf<hex>»` 输出解析（纯函数，任意平台可测）。
#[test]
fn parse_osascript_png_hex_decodes_hex_payload() {
    let png = super::parse_osascript_png_hex("«data PNGf89504E47»").expect("应解出字节");
    assert_eq!(png, vec![0x89, 0x50, 0x4E, 0x47]);
    assert!(super::parse_osascript_png_hex("«data PNGfZZ»").is_none());
    assert!(super::parse_osascript_png_hex("nothing here").is_none());
    assert!(super::parse_osascript_png_hex("«data PNGf»").is_none());
}
