// =============================================================================
// Tauri Commands - 对话 / 聊天兼容接口
// =============================================================================

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::FutureExt;
use tauri::Emitter;
use tokio::sync::RwLock;

use sinocode_core::agent::{AgentLoop, AgentOutput, AgentStreamEvent};
use sinocode_core::agent_mode::AgentMode;
use sinocode_core::checkpoint::CheckpointManager;
use sinocode_core::slash_commands::{build_prompt as build_slash_prompt, SlashCommand};
use sinocode_models::provider::ModelProvider;
use sinocode_models::router::AUTO_MODEL_SELECT;
use sinocode_models::types::{ChatMessage as ModelChatMessage, ChatRequest};

use crate::commands::util::get_project_root;
use crate::dto::*;
use crate::events::{build_agent_event_data, AgentEventData};
use crate::persistence::{
    emit_system_event, export_session_to_file, persist_messages_now, persist_session_snapshot,
    RunSaveGuard,
};
use crate::AppState;

/// 本地执行完毕的斜杠命令的返回值。
///
/// 这类命令在后端同步处理完就 return，没有 Agent 轮次、也不会有 `done` 事件。
/// 前端必须据此立刻复位运行态：否则 `isRunning` 永远停在 true，下一条输入
/// （含另一个 / 命令）会被当成「运行中的新指令」塞进排队队列。
fn slash_handled(session_id: &str) -> String {
    format!("slash:{session_id}")
}

/// `/goal set|clear` 的目标快照广播：与模型工具路径共用 GoalUpdated 事件，
/// 前端 TODO 底部目标行同源更新；同时写入当前事件流（should_persist=true），
/// 会话恢复取最后一条即可还原目标行。达成态由 judge 运行期补充，这里置空。
async fn emit_goal_updated_event(
    app_handle: &tauri::AppHandle,
    session_id: &str,
    state: &Arc<AppState>,
    condition: Option<sinocode_core::goal_evaluator::GoalCondition>,
) {
    let event = AgentStreamEvent::GoalUpdated {
        condition,
        criteria_evaluations: Vec::new(),
    };
    let data = build_agent_event_data(session_id, &event);
    let _ = app_handle.emit("agent-event", &data);
    state.current_events.write().await.push(event);
}

/// DSH 插件命令兼容层：`dsh plugin …`（含 `/dsh plugin …`）在 GUI 聊天里
/// 本地执行，绝不发给模型。返回 Some 表示已按本地命令处理（调用方必须
/// return slash_handled）；None 表示不是 dsh 命令，继续普通聊天/斜杠流程。
///
/// Add 分支与 GUI `/plugin install` 共用同一安装后热加载路径：
/// install_dsh_source 只落盘，reload_plugin_runtime 重建运行时（内部完成
/// SDK 扩展工具重接线 + SessionStop/SessionStart hook + MCP 调和），再发
/// refresh-plugins 通知前端刷新插件列表；hook 注入无需额外处理——GUI 每次
/// send_message 都从当前 plugin_runtime 重新注入（见 reload_plugin_runtime
/// 的文档注释），装完下一条消息即可用新技能。
async fn handle_dsh_command(
    state: &Arc<AppState>,
    app_handle: &tauri::AppHandle,
    session_id: &str,
    message: &str,
) -> Option<()> {
    let cmd = sinocode_plugins::parse_dsh_command(message)?;
    match cmd {
        sinocode_plugins::DshCommand::Add { profile, source } => {
            let project_root = get_project_root(state.as_ref()).await;
            let project_path = std::path::Path::new(&project_root);
            match sinocode_plugins::install_dsh_source(&source, "user", Some(project_path)).await {
                Ok(entry) => {
                    // 与 /plugin install 同源的热加载 + 前端刷新（缺一装完不可用）
                    if let Err(e) = crate::commands::plugins::reload_plugin_runtime(
                        state.as_ref(),
                        &project_root,
                    )
                    .await
                    {
                        emit_system_event(
                            app_handle,
                            session_id,
                            format!(
                                "⚠️ 已安装 {}，但热加载插件运行时失败：{e}\n重启应用或切换项目后重试。",
                                entry.name
                            ),
                        );
                        return Some(());
                    }
                    crate::commands::slash::send_ui(app_handle, "refresh-plugins", None, None);
                    let mut text = format!(
                        "✅ 已安装 {}（已热加载，聊天中 @技能 即可调用）。\n/plugin list 看已装清单；/plugins 打开管理面板。",
                        entry.name
                    );
                    if let Some(p) = profile {
                        text.push_str(&format!(
                            "\n注：SinoCode 无 DSH profile 概念，--profile {p} 已忽略，已安装到 user 作用域。"
                        ));
                    }
                    emit_system_event(app_handle, session_id, text);
                }
                Err(e) => emit_system_event(
                    app_handle,
                    session_id,
                    format!(
                        "❌ DSH 插件安装失败：{e}\n支持 github:owner/repo、git URL、npm 包名、本地路径；也可用 /plugin install <源>。"
                    ),
                ),
            }
        }
        sinocode_plugins::DshCommand::Usage | sinocode_plugins::DshCommand::MissingSource => {
            emit_system_event(app_handle, session_id, dsh_usage_text());
        }
        sinocode_plugins::DshCommand::Unsupported(sub) => {
            emit_system_event(app_handle, session_id, dsh_unsupported_text(&sub));
        }
    }
    Some(())
}

/// `dsh plugin` 用法提示（Usage / MissingSource 共用）。
fn dsh_usage_text() -> String {
    "用法: dsh plugin [--profile <name>] add <source>\n\
     source 支持 github:owner/repo、git URL、npm 包名、本地路径。\n\
     例: dsh plugin --profile web add github:alchaincyf/huashu-design\n\
     注: SinoCode 无 DSH profile 概念，--profile 会被忽略，安装到 user 作用域。"
        .to_string()
}

/// add 之外的 dsh 子命令：指到 /plugin 对应功能，不假装支持。
fn dsh_unsupported_text(sub: &str) -> String {
    let hint = match sub.to_ascii_lowercase().as_str() {
        "remove" | "rm" | "uninstall" => "卸载请在 /plugins 管理面板操作",
        "list" | "ls" => "查看已装清单请用 /plugin list",
        "update" | "upgrade" => "更新请先在 /plugins 面板卸载再重新 add",
        _ => "请用 /plugin 对应功能（/plugin list / search / install）",
    };
    format!("暂不支持 dsh plugin {sub}：{hint}。")
}

#[tauri::command]
pub(crate) async fn send_message(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
    message: String,
    images: Option<Vec<ImageInput>>,
    model: Option<String>,
) -> Result<String, String> {
    let state_arc = (*state).clone();
    send_message_internal(state_arc, app_handle, message, images, model).await
}

/// 渠道消息 idle 触发的内部入口（绕过 `#[tauri::command]` 的 `State` 参数要求）。
///
/// `send_message` 是 Tauri 命令，签名要求 `State<'_, Arc<AppState>>`；渠道触发
/// 路径（`new_session` / `resume_session` / agent 完成后的 idle 触发）没有
/// Tauri 命令上下文，只能走这个内部入口。行为与 `send_message` 完全一致：
/// 拿 `send_lock`、push 用户消息、构造 AgentLoop、spawn 运行。
pub(crate) async fn send_message_internal(
    state: Arc<AppState>,
    app_handle: tauri::AppHandle,
    message: String,
    images: Option<Vec<ImageInput>>,
    model: Option<String>,
) -> Result<String, String> {
    // 前端/GUI 路径：agent 忙时排队进 pending_messages，由前端完成后重发。
    send_message_impl(
        state,
        app_handle,
        message,
        images,
        model,
        BusyPolicy::QueueWhenBusy,
    )
    .await
}

/// 渠道专用入口：与 `send_message_internal` 相同，但 **agent 忙时不排队进前端
/// E4 队列**，而是直接返回错误，让调用方把消息留在渠道队列、等 agent 完成后
/// 重新触发。
///
/// 为什么需要独立入口：`send_message_impl` 的 `QueueWhenBusy` 策略拿不到
/// `send_lock` 时会把消息塞进 `pending_messages`，由前端 `ChatPanel` 在 agent
/// 完成后重发。渠道消息没有前端重发方，走那条路会把消息发到前端当前查看的
/// 会话（而非渠道会话），造成串台甚至双重发送。渠道侧必须"忙就留在队列"。
pub(crate) async fn send_message_internal_exclusive(
    state: Arc<AppState>,
    app_handle: tauri::AppHandle,
    message: String,
) -> Result<String, String> {
    send_message_impl(
        state,
        app_handle,
        message,
        None,
        None,
        BusyPolicy::RejectWhenBusy,
    )
    .await
}

/// `send_message_impl` 的"agent 忙"处理策略。
enum BusyPolicy {
    /// 前端 GUI 路径：忙时入 `pending_messages` 队列（E4），完成后由前端重发。
    QueueWhenBusy,
    /// 渠道路径：忙时直接返回错误，调用方自行把消息留在渠道队列。
    RejectWhenBusy,
}

/// Agent 是否仍在运行：按 `agent_handle` 判定（与 `compress_context` 同口径）。
/// 句柄在 spawn 后立即写入，任务结束即 `is_finished()`，不依赖可能残留的
/// cancel_token。
async fn agent_is_running(state: &Arc<AppState>) -> bool {
    let h = state.agent_handle.read().await;
    h.as_ref()
        .map(|h| !h.inner().is_finished())
        .unwrap_or(false)
}

/// `send_message` / `send_message_internal` 共用的核心逻辑（避免行为漂移）。
///
/// 入参 `state: Arc<AppState>`：Tauri 命令侧解引用 `State` 后传入，
/// 内部触发侧直接持有 `Arc`。所有对 `state.xxx` 的访问经 `Deref` 自动解包。
async fn send_message_impl(
    state: Arc<AppState>,
    app_handle: tauri::AppHandle,
    message: String,
    images: Option<Vec<ImageInput>>,
    model: Option<String>,
    busy_policy: BusyPolicy,
) -> Result<String, String> {
    // （两个请求同时进入 setup 阶段会导致两个 Agent 并发运行）
    // E4: Queued Prompts — 推理期间发送的新消息入队等待，推理完成后自动处理
    //
    // 「忙」判定不能只看 `send_lock`：锁只覆盖本函数的装配阶段，agent 真正
    // 推理期间它早已释放（本函数 spawn 完就返回）。只靠 try_lock 会把「正在
    // 推理」误判为空闲，GUI 消息便会走到下面的 abort 分支，打断用户正在跑的
    // 一轮并造成历史错乱。这里按 `agent_handle` 是否仍在运行判定（与
    // `compress_context` 同口径）；句柄在 spawn 后立即写入，任务结束即
    // `is_finished()`，不依赖可能残留的 cancel_token。
    let setup_guard = state.send_lock.try_lock().ok();
    if setup_guard.is_none() || agent_is_running(&state).await {
        match busy_policy {
            // 推理进行中（前端 GUI 路径）：将消息入队，前端完成后重发。
            BusyPolicy::QueueWhenBusy => {
                let mut queue = state.pending_messages.lock().await;
                let queue_position = queue.len() + 1;
                queue.push_back(QueuedMessage {
                    message: message.clone(),
                    images: images.clone(),
                    model: model.clone(),
                });
                tracing::info!("推理中，消息已入队（位置 {}）：{}", queue_position, message);
                let _ = app_handle.emit(
                    "message-queued",
                    serde_json::json!({
                        "message": message,
                        "queue_position": queue_position
                    }),
                );
                return Ok(format!("queued:{}", queue_position));
            }
            // 渠道路径：不排队，直接返回错误，调用方把消息留在渠道队列。
            BusyPolicy::RejectWhenBusy => {
                return Err("agent 忙，渠道消息留在队列等待下次触发".to_string());
            }
        }
    }
    // 持有装配锁直到函数结束（spawn 完成后释放），防止并发装配。
    let _send_guard = setup_guard;

    // 任务栏窗口名 = 当前会话名（window_title 模块）：不再把「最近一次用户
    // 输入」的任务摘要写进窗口标题（用户反馈这不是想要的效果）。会话名在下方
    // 增量落盘后经 sync_session_window_title 同步；新会话还没有名字时保持原名。

    // 如果有正在运行的 Agent，先取消
    {
        let mut handle_guard = state.agent_handle.write().await;
        if let Some(handle) = handle_guard.take() {
            handle.abort();
            tracing::info!("取消之前运行的 Agent");
        }
    }
    // 关键：被取消的那一轮已产生的工具调用与结果必须回填到会话历史。
    // 否则新消息会从"本轮开始前"的旧历史起步——用户发"继续"时模型完全
    // 不知道上一轮做到了哪一步（实测 32K token 进度退回 5.7K）。
    crate::persistence::restore_history_from_mirror(
        &state.current_messages,
        &state.agent_messages_mirror,
    )
    .await;

    // 首轮 AI 命名判定输入：本轮开始前会话是否已有**真实对话正文**（有 → 不是
    // 首轮，跳过 AI 命名，避免每轮都发起概括调用）。
    //
    // 必须在 push 本轮用户消息**之前**读取：旧实现放在 push 之后，读到的
    // 消息永远包含本轮 user 消息 → `had_prior_history` 恒为 true，AI 命名
    // 第一步就 return，表现为「会话名从不更新」（2026-12-01 用户反馈）。
    // 只计 user/assistant：system 提示与 fewshot 教学消息不算首轮前正文。
    // mirror 回填不算：它是同一会话中断轮次的进度回填。
    let had_prior_history = state
        .current_messages
        .read()
        .await
        .iter()
        .any(|m| matches!(m.role.as_str(), "user" | "assistant"));
    let auto_title_first_message = message.clone();

    // 添加用户消息到历史（支持多模态：有图像时使用 user_multimodal）
    {
        let mut messages = state.current_messages.write().await;
        let has_images = images.as_ref().is_some_and(|v| !v.is_empty());
        if has_images {
            // R4.3e: 用 if let 替代裸 unwrap，消除 panic 风险
            if let Some(imgs) = &images {
                let img_tuples: Vec<(String, String)> = imgs
                    .iter()
                    .map(|i| (i.media_type.clone(), i.data.clone()))
                    .collect();
                messages.push(ModelChatMessage::user_multimodal(&message, img_tuples));
            } else {
                messages.push(ModelChatMessage::user(&message));
            }
        } else {
            messages.push(ModelChatMessage::user(&message));
        }
    }

    // 生成或获取会话 ID
    let session_id = {
        let mut sid = state.current_session_id.write().await;
        if sid.is_none() {
            *sid = Some(sinocode_core::generate_session_id(None));
        }
        // R4.3e: 用 expect 带说明替代裸 unwrap，panic 时有清晰定位
        sid.clone().expect("current_session_id 已在上文初始化")
    };

    // 增量持久化：在推理开始前立即保存用户消息，防止进程崩溃导致数据丢失
    {
        let messages_snapshot = state.current_messages.read().await.clone();
        let now = chrono::Utc::now();
        // R9-F4: 若会话已存在，保留所有元数据（title/config/snapshots/parent/model 等），
        // 仅更新 messages、updated_at、status，避免每次发消息清空元数据
        // R11-F12: load 失败时记录日志而非静默吞没，便于排查存储层问题
        let existing_data = match state
            .session_store
            .load_with_continuations(&session_id)
            .await
        {
            Ok(d) => Some(d),
            Err(e) => {
                tracing::warn!("加载已有会话数据失败（将使用空元数据）: {}", e);
                None
            }
        };
        let created_at = existing_data.as_ref().map(|d| d.created_at).unwrap_or(now);
        let mut session_config = existing_data
            .as_ref()
            .map(|d| d.config.clone())
            .unwrap_or_default();
        // 新会话（无已有数据）：meta 的 agent_config 必须写引擎将要使用的真实
        // 配置，而不是 SessionConfig::default() 的假值——否则会话文件记录的
        // max_iterations/effort_level 与实际运行脱节（2026-11-16 21:02 会话
        // 实证：meta 记 200/normal，引擎实际跑 500/ultra，误导排查与 resume
        // 重建）。与下方引擎装配（agent_config 构建处）同一来源与同一覆盖。
        if existing_data.is_none() {
            let live_cfg = state.config.read().await;
            session_config.agent_config = live_cfg.agent.clone();
            session_config.agent_config.gui_surface = true;
            session_config.agent_config.context_window_override =
                Some(live_cfg.general.context_window);
        }
        // 关键修复：同步 config.root_path 为**本窗口**的项目根
        // 之前的代码完全保留旧会话的 config，导致项目切换后会话仍指向旧项目目录。
        // 这里不能读 `config.general.project_root`：它是多窗口共享的持久化字段，
        // 另一个窗口打开项目时会把它写盘，读它会把本窗口的会话标注到别人的项目下。
        let window_root = state.project_root.read().await.clone();
        session_config.root_path =
            if window_root.is_empty() || window_root == "." || window_root == "./" {
                None
            } else {
                Some(window_root)
            };
        // v1.0.438：当前项目（规范化后），供下方 SessionData 记录归属。
        // 必须在闭包外算好 —— `or_else` 闭包里不能 await。
        let current_project_root = {
            let norm = sinocode_core::session_store::normalize_project_root(
                &get_project_root(state.as_ref()).await,
            );
            if norm.is_empty() {
                None
            } else {
                Some(norm)
            }
        };
        let goal_state = sinocode_core::session_store::SessionGoalState::from_runtime(
            state.goal_condition.read().await.as_ref(),
            *state.goal_restore_suppressed.read().await,
        )
        .or_else(|| {
            existing_data
                .as_ref()
                .and_then(sinocode_core::session_store::SessionGoalState::from_session)
        });
        let session_data = sinocode_core::session_store::SessionData {
            id: session_id.clone(),
            title: existing_data
                .as_ref()
                .and_then(|d| d.title.clone())
                .or_else(|| {
                    // 27 个汉字 / 52 个英文字母封顶（与三端同一口径）。
                    Some(sinocode_core::session_title_ai::truncate_title(&message))
                }),
            created_at,
            updated_at: now,
            status: sinocode_core::session::SessionStatus::Running,
            config: session_config,
            messages: messages_snapshot,
            snapshots: existing_data
                .as_ref()
                .map(|d| d.snapshots.clone())
                .unwrap_or_default(),
            snapshot_index: existing_data
                .as_ref()
                .map(|d| d.snapshot_index)
                .unwrap_or(0),
            events: existing_data.as_ref().and_then(|d| d.events.clone()),
            parent_session_id: existing_data
                .as_ref()
                .and_then(|d| d.parent_session_id.clone()),
            agent_loop_state: existing_data
                .as_ref()
                .and_then(|d| d.agent_loop_state.clone()),
            goal_state,
            model: existing_data.as_ref().and_then(|d| d.model.clone()),
            interrupt_reason: existing_data
                .as_ref()
                .and_then(|d| d.interrupt_reason.clone()),
            context_snapshot: existing_data
                .as_ref()
                .and_then(|d| d.context_snapshot.clone()),
            iteration_count: *state.current_iteration_count.read().await,
            tool_call_decisions: state.current_tool_call_decisions.read().await.clone(),
            // P1-2：增量保存时保留 rewind undo 快照
            rewind_undo_snapshot: existing_data
                .as_ref()
                .and_then(|d| d.rewind_undo_snapshot.clone()),
            // 保留已有任务事件流，避免保存时把历史任务事件清空
            task_events: existing_data
                .as_ref()
                .map(|d| d.task_events.clone())
                .unwrap_or_default(),
            // P4：保留已有条目树（GUI UI 未接线先透传保真）
            entry_tree: existing_data.as_ref().and_then(|d| d.entry_tree.clone()),
            // v1.0.438：已有会话沿用原项目，新会话记录当前项目。
            // 注意：`or_else` 闭包里不能 `await`，故先在闭包外算好。
            project_root: existing_data
                .as_ref()
                .and_then(|d| d.project_root.clone())
                .or(current_project_root),
            message_feedback: Vec::new(),
        };
        if let Err(e) = state.session_store.save_data(&session_data).await {
            tracing::warn!("增量保存会话失败（用户消息阶段）: {}", e);
        }
        // 任务栏窗口名跟随当前会话名：新会话首条消息落盘时由存储层派生出
        // 标题（title_from_messages / 随机名兜底），回读后同步到窗口标题；
        // 仍无名字时 sync 内部保持原标题不变。
        let persisted_title = state
            .session_store
            .load(&session_id)
            .await
            .ok()
            .and_then(|d| d.title);
        state.sync_session_window_title(persisted_title.as_deref());
    }

    // 记录用户事件到会话事件流，并立即推送到前端
    // 复用 state.current_events 的共享 Arc：event_consume 与 stop_inference
    // 读写同一份数据，保证中断时能保存到最新进度
    // M7: 保留历史事件——从已保存的会话文件加载历史事件，追加到 current_events 中，
    // 避免只保存最新一轮事件导致重新打开 App 时只显示最新一轮对话。
    let collected_events: Arc<RwLock<Vec<AgentStreamEvent>>> = state.current_events.clone();
    let loaded_events = state
        .session_store
        .load_with_continuations(&session_id)
        .await
        .ok()
        .and_then(|d| d.events)
        .unwrap_or_default();
    collected_events.write().await.clear();
    // 先追加历史事件（来自之前轮次的 user/token/tool_call 等），再追加新消息
    for evt in &loaded_events {
        if matches!(evt, AgentStreamEvent::StateChanged { .. }) {
            continue;
        }
        collected_events.write().await.push(evt.clone());
    }
    let user_images: Vec<(String, String)> = images
        .as_ref()
        .into_iter()
        .flat_map(|ims| ims.iter())
        .map(|i| (i.media_type.clone(), i.data.clone()))
        .collect();
    collected_events.write().await.push(AgentStreamEvent::User {
        content: message.clone(),
        images: user_images.clone(),
        created_at: Some(chrono::Utc::now()),
    });
    let user_event_data = AgentEventData {
        event_type: "user".to_string(),
        session_id: session_id.clone(),
        data: serde_json::json!({
            "content": message,
            "images": user_images
                .iter()
                .map(|(media_type, data)| {
                    serde_json::json!({ "media_type": media_type, "data": data })
                })
                .collect::<Vec<_>>(),
        }),
    };
    // 渠道回合是后台独立会话：不向 GUI 前端推送 agent-event，否则渠道对话
    // 会串进用户当前打开的会话标签。事件仍照常收集并落盘到渠道会话。
    let emit_agent_events = !state.channel_view;
    if emit_agent_events {
        let _ = app_handle.emit("agent-event", &user_event_data);
    }

    // 获取提供商（支持前端指定模型/提供商）
    // 前端传入的 model 参数是模型名（如 "deepseek-chat"），不是提供商名
    // 需要在所有已注册提供商中查找支持该模型的提供商
    let provider = if let Some(model_name) = &model {
        let router = state.router.read().await;
        // 遍历所有已注册提供商，找到支持该模型的提供商
        let mut found_provider: Option<Arc<dyn ModelProvider>> = None;
        for name in router.list_providers() {
            if let Some(p) = router.get_provider(name) {
                // 静态 available_models ∪ 动态目录：模型下拉框展示的动态模型
                // 也必须能匹配到提供商，否则会被静默换成默认提供商。
                if router.is_model_known_for(name, model_name) {
                    found_provider = Some(p.clone());
                    tracing::info!("前端指定模型 '{}' 匹配到提供商 '{}'", model_name, name);
                    break;
                }
            }
        }
        // 如果没找到支持该模型的提供商，使用默认提供商
        if found_provider.is_none() {
            tracing::warn!(
                "前端指定的模型 '{}' 未匹配到任何提供商的可用模型列表，使用默认提供商",
                model_name
            );
        }
        found_provider.or_else(|| {
            router
                .default_provider_name()
                .and_then(|n| router.get_provider(n).cloned())
        })
    } else {
        state.get_default_provider().await
    };

    let provider = match provider {
        Some(p) => p,
        None => return Err("未配置任何模型提供商，请在设置中配置并测试通过一个提供商".to_string()),
    };

    // 诊断日志：验证 provider 和 API key 状态
    {
        let cfg = provider.config();
        tracing::info!(
            "send_message 诊断: provider_type={:?}, model={:?}, base_url={:?}, api_key_set={}, available_models={:?}",
            cfg.provider_type,
            cfg.default_model,
            cfg.base_url,
            cfg.api_key.as_ref().map(|k| !k.is_empty()).unwrap_or(false),
            cfg.available_models
        );
    }

    // 读取当前消息历史和 Agent 配置
    let config = state.config.read().await;
    let mut agent_config = config.agent.clone();
    // GUI 宿主的回复由 Markdown 渲染（表格/任务列表/代码高亮/mermaid），
    // 让提示词按真实呈现能力给排版建议。
    agent_config.gui_surface = true;
    // 把设置中的「上下文窗口」(general.context_window) 传给 Agent；
    // 派发子代理时每个子代理的 token 预算 = 该值的 90%。
    agent_config.context_window_override = Some(config.general.context_window);
    // 流式工具参数预览：模型还未吐完工具参数时就先渲染「调用中」卡片。
    // 此前只有 TUI 开启（tui/engine_adapter.rs），GUI 侧既没开也没有对应事件类型，
    // 大参数工具（write_file / edit_file）要等整段 JSON 收完才出现卡片。
    // 高频噪声由下方事件循环按 100ms 窗口合并（零丢失），前端按片段追加不做 JSON 解析。
    agent_config.emit_tool_call_delta = true;
    // 整个 agent.run() 的外层兜底总超时（绝对墙钟，仅防灾难性挂死）。
    // agent_timeout_secs（默认 172800s=48h）语义已改为内部「产出感知」滚动超时：
    // 持续推进的长任务会自动重置，不再被固定墙钟误停。因此外层兜底需放得更宽，
    // 以容纳 max_iterations * 单次推理 + 长工具预留，同时保证内部优雅路径先于
    // 外层触发（外层只在真正的灾难性挂死时才兜底）。
    let agent_timeout_secs = agent_config.agent_timeout_secs;
    let agent_outer_timeout_secs = {
        let per_iter_budget = agent_config.inference_timeout_secs.max(60);
        let iterations = (agent_config.max_iterations.max(1)) as u64;
        // 长工具（打包/编译/科学计算）预留 8.5h：run_command 单次上限 28800s，
        // 外层兜底必须大于它，否则合法的 8 小时命令会被外层墙钟提前砍掉。
        let tool_margin: u64 = 8 * 60 * 60 + 30 * 60;
        per_iter_budget
            .saturating_mul(iterations)
            .saturating_add(tool_margin)
            .max(agent_timeout_secs)
            // 外层兜底必须比内部滚动窗口更宽：总超时提到 48h 后，旧的 24h 硬上限
            // 会把合法的长任务提前砍掉（2026-12-17）。给 1 小时余量即可。
            .min(agent_timeout_secs.saturating_add(60 * 60))
    };
    // 本窗口的工作根：唯一来源是 `state.project_root`（派生口径见
    // `crate::state::window_working_root`）。**绝不能**读
    // `config.general.project_root`：那是跨进程共享的持久化字段，另一个窗口打开
    // 项目会把它写盘，本窗口的 ConfigWatcher 随即把新值灌进 `state.config`；
    // 照它装配会把本轮执行器工作目录、agent 项目根一起换成**别的窗口的项目**
    // （2026-12-18 跨窗口串根事故：A 窗口的根漂移成 B 窗口刚打开的项目）。
    let project_root_str = {
        let root = state.project_root.read().await;
        crate::state::window_working_root(&root)
    };
    drop(config);

    // 创建 AgentLoop
    // R20-BUG-001: 使用 clone_shared_with_fresh_token 创建含全新 cancellation_token 的执行器，
    // 避免上次"取消推理"导致 token 永久 cancelled、后续推理全部立即失败。
    let mut fresh_executor = state.executor.clone_shared_with_fresh_token();
    // 项目根目录切换后，新会话执行器的工具工作目录必须跟随当前 project_root。
    // 否则 executor 的 working_dir 仍是从旧项目快照克隆来的，工具相对路径解析、
    // Repository Map、项目扫描等都会落在旧目录（如"开心打气球"），agent 无法感知新项目。
    fresh_executor.context_mut().working_dir = project_root_str.clone();
    // 统一派生点（装配口）：机制 B 与机制 C 同源。state.executor 的 plan_mode
    // 是共享 Arc<RwLock<bool>>，每轮装配按本轮 agent_config 校准一次，覆盖
    // 「config 不经设置页 set_config 修改」的路径，保证进引擎的 B（提示词注入
    // / 批次拦截 / 计划写盘）与工具执行层的 C（高风险工具拦截）恒等，对齐
    // REPL / Server 的 B+C 派生口径。
    *fresh_executor
        .context()
        .plan_mode
        .write()
        .unwrap_or_else(|e| e.into_inner()) = agent_config.plan_mode;
    let fresh_executor = Arc::new(fresh_executor);
    let mut agent = AgentLoop::new(agent_config, provider, fresh_executor);

    // 注入用户级定时任务表（对标 DSH host-owned tasks）：使 schedule_cron_task /
    // schedule_interval_task / schedule_once_task / list_scheduled_tasks /
    // cancel_scheduled_task 等模型工具在 GUI 会话里真实可用（表持久化于
    // ~/.sinocode/scheduled_tasks.json，到点触发由 GUI 宿主的常驻 watcher 投递）。
    agent.set_scheduler(state.scheduler.clone());

    // 应用用户通过 /goal set 注册的目标条件（跨轮持久于 AppState；
    // 注册目标本身会启用 Goal Gate 收尾仲裁，见 goal_gate::should_judge_stop）
    {
        let stored_goal = state.goal_condition.read().await.clone();
        if let Some(goal) = stored_goal {
            // 快照注入（非直接置值）：保留真实 id/revision/续轮数（宿主命令
            // 的 durable 变更不在工具历史里）；缺失时 run_turn 历史折叠兜底。
            agent.set_restored_goal_snapshot(goal);
        } else if *state.goal_restore_suppressed.read().await {
            agent.clear_goal_condition();
        }
    }

    // 安装实时历史镜像（v1.0.492）：Agent 每轮构建 Prompt 前同步内部历史。
    // 若这一轮被 abort（用户插话/停止）或外层超时，下一轮开头可据此回填
    // 已产生的工具结果，不再"失忆"。
    let agent_mirror = agent.install_messages_mirror();
    *state.agent_messages_mirror.write().await = Some(agent_mirror.clone());

    // R-插话-001（根因1）：把真实 session_id 交给 AgentLoop。
    // 此前生产路径从未调用 set_session_id，导致 agent.session_id 恒为 None，
    // 三个软中断消费点（迭代边界 drain_steering_queue / G14 工具后 / 收尾兜底）
    // 与 handle_manual_compact 全部静默 return —— 运行中插话与 /compact 从未被注入。
    agent.set_session_id(session_id.clone());

    // M5: 注入任务事件宿主（TaskGraphWatch 驱动 + AgentLoop 触发点）。
    // TaskEventHost 是引用计数的 watch 挂载源，必须长期持有于 AppState
    // （state.task_event_hosts，按 session_id 索引），不能在局部作用域内
    // 创建后即丢弃（drop 后 watch 卸载、订阅失效）。
    // 本会话首次发送消息时 open 一次（回放既有任务事件流），后续消息复用
    // 同一 host（seq/任务 ID 计数器跨多次 run 单调续接）。
    // 取或创建本会话的 host（open 涉及 await，不能持锁跨越；先检查、再在锁外 open）。
    // 初始化失败时静默跳过 sink 注入（触发点静默跳过，行为与未启用任务图一致）。
    {
        let existing = state
            .task_event_hosts
            .read()
            .await
            .get(&session_id)
            .cloned();
        let host = match existing {
            Some(arc) => Some(arc),
            None => match sinocode_core::task::TaskEventHost::open(
                state.session_store.clone(),
                &session_id,
            )
            .await
            {
                Ok(h) => {
                    let arc = Arc::new(h);
                    state
                        .task_event_hosts
                        .write()
                        .await
                        .insert(session_id.clone(), arc.clone());
                    tracing::info!("任务事件宿主已安装（session {}）", session_id);
                    Some(arc)
                }
                Err(e) => {
                    tracing::warn!(
                        "任务事件宿主初始化失败（session {}），本轮跳过任务图推进: {}",
                        session_id,
                        e
                    );
                    None
                }
            },
        };
        if let Some(host) = host {
            // sink trait 由 TaskEventHost 实现；Arc<TaskEventHost> → Arc<dyn TaskEventSink>
            // 经带类型标注的 let 完成 unsized coercion，引用计数随 agent 持有。
            let sink: Arc<dyn sinocode_core::task::TaskEventSink> = host;
            agent.install_task_event_sink(sink);
        }
    }

    // 多模态：将本次发送的图片传入 agent，使图片进入 LLM 上下文。
    // 此前图片仅被组装进 state.current_messages，但 agent 以 effective_message(纯文本)
    // 驱动 run()，图片从未进入 agent 上下文导致模型收不到图。
    if let Some(imgs) = &images {
        if !imgs.is_empty() {
            let img_tuples: Vec<(String, String)> = imgs
                .iter()
                .map(|i| (i.media_type.clone(), i.data.clone()))
                .collect();
            agent.set_initial_images(img_tuples);
            tracing::info!("已将 {} 张图片注入 Agent Loop", imgs.len());
        }
    }

    // 注入沙箱守卫到 Agent Loop：使 strict_mode / network_enabled / 危险命令 / 路径越界
    // 等「安全与沙箱」设置在 agent 主流程（check_sandbox_guard → guard_operation）中真正生效。
    // 未注入前 agent.rs 的 check_sandbox_guard 因 sandbox_guard=None 恒返回 Ok(())，
    // 导致 network_enabled=false / strict_mode 在 agent 对话流程中形同虚设。
    // 关键：直接共享 AppState.sandbox_guard 的同一个 Arc（而非克隆快照），
    // 这样 set_config/热重载重建守卫后，正在运行的任务也会即时读到最新
    // network_enabled / strict_mode，而不是一直停留在会话开始时的旧沙箱策略。
    {
        agent.set_sandbox_guard(state.sandbox_guard.clone());
    }

    // 设置上下文快照存储引用，使 agent 能在运行期间保存 context_snapshot
    agent.set_context_snapshot_store(state.context_snapshot.clone());

    // 保存取消令牌到 AppState，供 cancel_chat 优雅取消 WaitingApproval
    *state.cancel_token.write().await = Some(agent.cancellation_token().clone());

    // 设置模型覆盖：前端传入的模型名优先于 provider.default_model
    // 这样用户在输入框切换模型后立即生效
    // 注意：当用户选择"让AI自动选择"时，不设置 override_model，
    // 否则 __sinocode_auto__ 会被传递给 API 调用导致错误
    if let Some(ref model_name) = model {
        if model_name != AUTO_MODEL_SELECT {
            agent.set_override_model(Some(model_name.clone()));
        } else {
            // 清除可能存在的旧 override，让 agent 使用 provider.default_model
            agent.set_override_model(None);
        }
    }

    // 设置项目根目录（加载 AGENTS.md 项目指令 + 任务树 + 技术栈检测）
    agent.set_project_root(std::path::PathBuf::from(&project_root_str));

    // 加载信任工具白名单（从 .sinocode/trusted_tools.json）
    // 使执行器 check_permission 跳过已信任工具，避免每次会话都弹出权限对话框
    agent.load_trusted_tools().await;

    // 加载用户逐条确认过的路径白名单（从 .sinocode/path_allowlist.json）
    // core 审批分支的「允许该路径」会写这份文件；不读回来就等于授权只在当次会话有效
    agent.load_path_allowlist().await;

    // 设置路由器（引擎归一 B1）：原手抄的 ~40 行「new + 遍历 provider + 复制
    // config/fallback + set_user_override」收编进 core 的 fork_router。
    // state.router 在 rebuild_router 里已带上 fallback_models / RouterConfig，
    // ModelRouter::clone 会一并保留；只额外设置本轮 user_override。
    {
        let router = state.router.read().await;
        tracing::info!(
            "路由器状态: provider_count={}, providers={:?}, default={:?}",
            router.provider_count(),
            router.list_providers(),
            router.default_provider_name()
        );
        if router.provider_count() > 0 {
            // 保持与原实现一致：前端传具体模型或 AUTO_MODEL_SELECT 都原样作为
            // user_override（后者在 router.route() 里进 route_auto_select 分支）。
            // 未指定模型（None）时不设置，让 auto-select/默认配置生效。
            let override_model = model.as_deref();
            if let Some(m) = override_model {
                tracing::info!("已设置路由器 user_override 为用户选择的模型: {}", m);
            }
            agent.set_router(sinocode_core::fork_router(&router, override_model));
        }
    }

    // 设置思考级别
    {
        let level = state.effort_level.read().await;
        agent.set_effort_level(level.clone());
    }

    // R15-F4: 同步当前 AgentMode 到 agent.state，使工具白名单在执行层生效
    {
        let ms = state.mode_state.read().await;
        agent.set_agent_mode(ms.current);
    }

    // 设置子代理管理器（使 task/Review/Simplify 工具可用）
    {
        // v1.0.670：并发度改由 core 的 resolve_parallel_concurrency 统一解析
        // （effort 基线 Fast1/Normal4/High8/Ultra12 × 性能档位），随后 clone 给本轮 agent。
        //
        // 【回归根因】v1.0.410 起这里手抄过一张表（Fast=1 / Normal=3 / High|Ultra=4），
        // 与 core 的策略完全脱节：
        //   · core 文档与测试承诺 Normal=4、High=8、Ultra=12（v1.0.425 接线），
        //     走到 GUI 却被压成 3 / 4 / 4，「切档位放大并发」在 GUI 上从未生效；
        //   · 更严重的是这里覆盖的是**共享** manager 的 AtomicUsize——同一会话派出的
        //     并行子代理会按第一个调用解析出的值（3）占槽，而后续每轮又把它覆盖回去，
        //     直到子代理层下一批 `refresh_concurrency_from_perf_tier()` 前无人纠正。
        // 2026-12-19 10:40 会话实证：回执写着「已派出 4 个子代理」，1 分钟后模型再派
        // 一个探测任务却报「并发上限 3 个」，两条文案自相矛盾。
        // 现在 GUI 与 CLI（repl/setup.rs）、core（set_agent_effort_level）共用同一解析。
        let effort_concurrency = {
            let cfg = state.config.read().await;
            resolve_effort_concurrency(&cfg.agent.agent_effort_level)
        };
        // set_max_concurrent 取 &self（内部 AtomicUsize），读锁即可；
        // 与后续 execute_parallel 共享同一原子，热改即时可见。
        let subagent_mgr_guard = state.subagent_manager.read().await;
        if let Some(manager) = subagent_mgr_guard.as_ref() {
            manager.set_max_concurrent(effort_concurrency);
            agent.set_subagent_manager(manager.clone());
        }
    }

    // 设置持久化记忆存储（使 agent 自动注入相关记忆到上下文）
    agent.set_persistent_memory(state.memory_store.clone());
    {
        let cfg = state.config.read().await;
        agent.set_memory_settings(cfg.memory.auto_capture, cfg.memory.recall_budget_chars);
    }

    // 设置检查点管理器（使回滚功能可用）
    // 使用项目根目录创建 CheckpointManager，检查点持久化到磁盘
    // 共享 Arc<CheckpointCallbackWrapper> 到 AppState，使 GUI 能访问检查点列表和 diff
    {
        // 注意：这里**不**回写 `state.project_root`。本窗口的根只由
        // `set_config("project_root")` 写入；装配期再写一次曾是跨窗口串根的
        // 放大器——把 config 里的共享值烙进本窗口状态，一次即永久漂移。
        let project_root = std::path::PathBuf::from(&project_root_str);
        match CheckpointManager::default_path(project_root) {
            Ok(cp_manager) => {
                let callback = Arc::new(sinocode_core::checkpoint::CheckpointCallbackWrapper::new(
                    cp_manager,
                ));
                // 存入 AppState 供 DiffViewer 等功能访问
                {
                    let mut cp = state.checkpoint_callback.write().await;
                    *cp = Some(callback.clone());
                }
                agent.set_checkpoint_callback(callback);
            }
            Err(e) => {
                tracing::warn!("检查点管理器初始化失败，回滚功能不可用: {}", e);
            }
        }

        // 设置上下文记忆 Checkpoint 管理器（对标 MiMo-Code 的 checkpoint 记忆系统）
        // 在上下文压缩时将 LLM 摘要保存到 .sinocode/checkpoint.md，
        // 在上下文重建时注入到系统提示，实现跨压缩周期的信息保留
        let memory_cp =
            sinocode_core::context::CheckpointManager::new(std::path::Path::new(&project_root_str));
        agent.set_memory_checkpoint(memory_cp);
    }

    // 设置 MCP 客户端（共享，使 MCP 工具可用）
    agent
        .set_mcp_clients_shared(state.mcp_clients.clone())
        .await;

    // 插件按需 MCP：同一会话复用 Hub（只 initialize 一次）；切换会话时
    // 断开上一会话的懒连接并从全局注册表注销，再为新会话建空 Hub。
    {
        let mut guard = state.on_demand_session.write().await;
        let hub = match guard.as_ref() {
            Some((sid, hub)) if sid == &session_id => hub.clone(),
            other => {
                if let Some((_, old_hub)) = other {
                    old_hub.deactivate_all(state.executor.registry()).await;
                }
                let hub = sinocode_core::on_demand_mcp::OnDemandMcpHub::new();
                hub.set_table(state.on_demand_table.read().await.clone())
                    .await;
                *guard = Some((session_id.clone(), hub.clone()));
                hub
            }
        };
        agent.set_on_demand_hub(hub);
    }

    // 设置 Hook 管理器（使 Agent Loop 在关键生命周期点触发 Hooks）
    {
        let plugin_runtime = state.plugin_runtime.read().await;
        agent.set_hook_manager(plugin_runtime.hook_manager().clone());

        // 注入 Skills 元数据到系统提示（让模型知道有哪些可用 Skill，以及**怎么用**）。
        //
        // v1.0.450 修复：改用运行时规范的 `skill_metadata_summary()`。它带标题、标签、
        // 触发词，以及**最关键的一句**：「如需查看某个 Skill 的完整内容……请用
        // read_file 读取 `skill://<技能名>` 按需加载」。
        // 此前 GUI 自己拼了一版只有 `- 名字: 描述` 的裸列表，**漏掉了「怎么加载」这一步**：
        // 模型只知道存在若干 Skill，却不知道 `skill://` 机制，于是面板里再多的 Skill
        // 也从不被加载使用（这正是「装了一堆插件却一次没用过」的直接原因）。
        if !plugin_runtime.list_skill_metadata().is_empty() {
            agent.set_skills_metadata(plugin_runtime.skill_metadata_summary());
        }
    }

    // 引擎归一 B1：主路径的构造不变量自检。router 可能因为「未配置任何
    // provider」而合法为空，hook_manager 则必须恒已注入；漏接 = Gate
    // deny/modify 全失效且无报错，是历史上最隐蔽的盲区。
    debug_assert!(
        agent.has_hook_manager(),
        "send_message 构造的 AgentLoop 必须注入 HookManager"
    );

    // 加载已有对话历史到 Agent（解决"上下文没有记忆"问题）
    // 每次 send_message 创建新 AgentLoop，必须将 current_messages 传入
    // 排除最后一条用户消息（run() 会推入展开后的用户消息，含 @ 引用和模式提示）
    {
        let msgs = state.current_messages.read().await;
        let history: Vec<ModelChatMessage> = if msgs.is_empty() {
            Vec::new()
        } else if msgs.last().is_some_and(|m| m.role == "user") {
            msgs[..msgs.len() - 1].to_vec()
        } else {
            msgs.clone()
        };
        if !history.is_empty() {
            tracing::info!("加载 {} 条历史消息到 Agent", history.len());
            agent.set_messages(history);
        }
        drop(msgs);

        // 从会话存储加载 context_snapshot 并恢复到 Agent
        if !session_id.is_empty() {
            if let Ok(existing_data) = state.session_store.load(&session_id).await {
                if let Some(ref ctx_snapshot) = existing_data.context_snapshot {
                    tracing::info!("从会话存储恢复 context_snapshot: compaction_count={}, summary_hierarchy_len={}",
                        ctx_snapshot.compaction_count, ctx_snapshot.summary_hierarchy.len());
                    agent.restore_from_context_snapshot(ctx_snapshot);
                    // 同时保存到 AppState，供后续保存时使用
                    {
                        let mut ctx_guard = state.context_snapshot.write().await;
                        *ctx_guard = Some(ctx_snapshot.clone());
                    }
                }
            }
        }
    }

    // 差距一：工具意图日志（按会话隔离目录）。崩溃/续跑时对上次未完成的
    // 写工具注入"中断标记"。须在 set_messages(history) 之后、subscribe 之前，
    // 使注入的中断 tool_result 进入发送给模型的序列。
    if !session_id.is_empty() {
        if let Some(home) = dirs::home_dir() {
            let safe = session_id.replace(['/', '\\', ':'], "_");
            agent.set_tool_intent_log_dir(home.join(".sinocode").join("intents").join(safe));
            let injected = agent.recover_interrupted_tool_calls();
            if !injected.is_empty() {
                tracing::info!(
                    "崩溃恢复：注入 {} 个工具中断标记: {:?}",
                    injected.len(),
                    injected
                );
            }
        }
    }

    // 订阅事件流
    let event_rx = agent.subscribe();

    // 获取审批发送端
    let approval_sender = agent.approval_sender();
    {
        let mut tx = state.approval_tx.write().await;
        *tx = approval_sender;
    }

    // 获取 ask_user 用户输入发送端
    let user_input_sender = agent.user_input_sender();
    {
        let mut tx = state.user_input_tx.write().await;
        *tx = user_input_sender.clone();
    }
    state
        .feishu_bridge
        .set_user_input_tx(user_input_sender.clone())
        .await;
    state
        .qq_bridge
        .set_user_input_tx(user_input_sender.clone())
        .await;
    // 消息渠道长连接（钉钉/企微/ClawBot）复用同一个用户输入通道。
    crate::channel_connectors::manager()
        .set_user_input_tx(user_input_sender)
        .await;

    // 在后台运行 Agent
    let app_handle_clone = app_handle.clone();
    let current_messages = state.current_messages.clone();
    let session_store = state.session_store.clone();
    let session_id_clone = session_id.clone();

    // ── Slash 命令解析 & 模式/记忆集成 ──
    // 1. 如果用户输入以 / 开头，解析为 slash command 并构建增强提示词
    // 2. /mode <target> 特殊处理：先切换 ModeStateMachine 状态
    // 3. 非 Build 模式下，在消息前注入模式系统提示段
    // 4. 基于消息内容检索持久化记忆，注入相关上下文
    let effective_message = {
        let mut prompt = message.clone();

        // DSH 插件命令兼容层：`dsh plugin …` / `/dsh plugin …` 本地安装 +
        // 热加载，绝不发给模型；非 dsh 输入返回 None，继续原有流程。
        if handle_dsh_command(&state, &app_handle, &session_id, &message)
            .await
            .is_some()
        {
            return Ok(slash_handled(&session_id));
        }

        // Slash 命令解析
        if let Some((cmd, args)) = SlashCommand::parse(&message) {
            let is_custom_cmd = matches!(&cmd, SlashCommand::Custom(_));
            // /mode 特殊处理：先切换模式状态
            if matches!(cmd, SlashCommand::Mode) && !args.is_empty() {
                if let Some(target_mode) = AgentMode::parse_str(args.trim()) {
                    let mut ms = state.mode_state.write().await;
                    if let Err(e) = ms.transition(target_mode) {
                        tracing::warn!("模式切换失败: {}", e);
                    } else {
                        tracing::info!("通过 /mode 命令切换到 {} 模式", target_mode.display_name());
                    }
                }
            }
            // v1.0.460：系统类命令在 GUI 真实执行，不再把「请LLM代为执行」的假提示词
            // 发给模型。旧实现里 /clear 只发一句"上下文已清空"（历史仍在）、/save
            // /export /rewind /undo /redo /compact 同样是指示模型做它做不到的事——
            // 这些命令在菜单里看似有效，实际全是假动作（CLI 侧本就真实现，GUI 缺失）。
            // 此处直接调用对应基础设施，结果以 system 事件回显到对话。
            // （按引用匹配：Custom 臂借用 name 做查找，其它臂保持原语义）
            match &cmd {
                SlashCommand::Clear => {
                    state.current_messages.write().await.clear();
                    // 清空上下文后旧镜像也必须丢弃，否则下一次发消息会把已清空的
                    // 历史又回填回来（用户明确要求"后续回复不再引用之前内容"）。
                    crate::persistence::discard_messages_mirror(&state.agent_messages_mirror).await;
                    *state.context_snapshot.write().await = None;
                    state.current_events.write().await.clear();
                    // /clear 与 TUI 同口径：目标条件一并清除（TUI cmd_clear 清
                    // goal_condition + goal_evaluations）。先发 None 快照再持久化：
                    // 前端目标行即时清除，会话恢复取最后一条 GoalUpdated 也得到 None。
                    *state.goal_condition.write().await = None;
                    *state.goal_restore_suppressed.write().await = true;
                    emit_goal_updated_event(&app_handle, &session_id, &state, None).await;
                    // 不走 persist_messages_now：它 load-merge-save 时 events 从
                    // 磁盘旧值透传，重启后旧 GoalUpdated 会把已清除的目标复活。
                    // 全量快照落盘（含刚写入 None 快照的 current_events）。
                    crate::persistence::persist_session_snapshot(
                        state.session_store.clone(),
                        &session_id,
                        state.current_messages.clone(),
                        state.current_events.clone(),
                        sinocode_core::session::SessionStatus::Completed,
                        None,
                        Some(state.context_snapshot.clone()),
                        *state.current_iteration_count.read().await,
                        state.current_tool_call_decisions.read().await.clone(),
                        None,
                        sinocode_core::session_store::SessionGoalState::from_runtime(
                            state.goal_condition.read().await.as_ref(),
                            *state.goal_restore_suppressed.read().await,
                        ),
                        Some(sinocode_core::session_store::normalize_project_root(
                            &crate::commands::util::get_project_root(&state).await,
                        )),
                    )
                    .await;
                    emit_system_event(
                        &app_handle,
                        &session_id,
                        "✅ 已清空当前会话上下文：后续回复不再引用之前的任何内容。\n\
                         （界面中的历史消息保留供回看；如需视觉上全新的对话，请用「新对话」按钮。）"
                            .to_string(),
                    );
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Save => {
                    persist_messages_now(&state, &session_id).await;
                    emit_system_event(&app_handle, &session_id, "✅ 会话已保存。".to_string());
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Export => {
                    match export_session_to_file(&state, &session_id, &args).await {
                        Ok(path) => emit_system_event(
                            &app_handle,
                            &session_id,
                            format!("✅ 会话已导出：{}", path),
                        ),
                        Err(e) => emit_system_event(
                            &app_handle,
                            &session_id,
                            format!("❌ 导出失败：{}", e),
                        ),
                    }
                    // v1.0.460 清理漏网：真实导出后必须 return，否则控制流落到
                    // build_slash_prompt，把「请将当前会话导出为…」的假提示词发给模型
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Rewind => {
                    let arg = args.trim().to_lowercase();
                    if arg == "list" || arg == "ls" {
                        // 列出检查点（描述承诺的「无参列出」由 /rewind list 承担；
                        // 无参默认回滚到最近检查点，与 CLI 和界面回退按钮一致）
                        // 清单文本与 /checkpoints 共用同一份实现，两处说法不会分叉
                        let text = crate::commands::slash::checkpoints_text(state.clone()).await;
                        emit_system_event(&app_handle, &session_id, text);
                    } else {
                        // /rewind [n|id|last]：序号（与 list 编号一致）或 ID 前缀，
                        // 空参/last 回滚最近——此前任何参数都被静默当成「回滚最近」
                        let target = if arg.is_empty() || arg == "last" {
                            None
                        } else {
                            Some(arg.as_str())
                        };
                        match crate::commands::changes::rewind_checkpoint_opt(&state, target).await
                        {
                            Ok(r) => {
                                emit_system_event(
                                    &app_handle,
                                    &session_id,
                                    format!("⏪ {}（对话视图将自动刷新）", r.message),
                                );
                                let _ = app_handle.emit("reload-active-session", ());
                            }
                            Err(e) => emit_system_event(
                                &app_handle,
                                &session_id,
                                format!("❌ 回滚失败：{}", e),
                            ),
                        }
                    }
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Undo => {
                    let text = match state.executor.undo_last().await {
                        Ok(msg) => format!("↩️ {}", msg),
                        Err(e) => format!("❌ 撤销失败：{}", e),
                    };
                    emit_system_event(&app_handle, &session_id, text);
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Redo => {
                    let text = match state.executor.redo_last().await {
                        Ok(msg) => format!("↪️ {}", msg),
                        Err(e) => format!("❌ 重做失败：{}", e),
                    };
                    emit_system_event(&app_handle, &session_id, text);
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Compact => {
                    // 复用 compress_context 同一路径：运行中入队软中断，空闲直接压缩
                    let text = match crate::commands::context::compress_context_impl(
                        state.clone(),
                        app_handle.clone(),
                        Some(args.clone()),
                        Some(session_id.clone()),
                    )
                    .await
                    {
                        Ok(mode) => {
                            if mode == "queued" {
                                "🧹 已请求压缩上下文：将在当前任务的安全点执行。".to_string()
                            } else {
                                "🧹 上下文已压缩。".to_string()
                            }
                        }
                        Err(e) => format!("❌ 压缩失败：{}", e),
                    };
                    emit_system_event(&app_handle, &session_id, text);
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Goal => {
                    // 目标条件注册到 AppState（构造 AgentLoop 时应用，见上方
                    // set_goal_condition 调用点）。此前 /goal 只是提示词增强，
                    // GoalEvaluator 从未拿到目标——注册链路全端面断裂。
                    let mut parts = args.splitn(2, char::is_whitespace);
                    let sub = parts.next().unwrap_or("").trim().to_lowercase();
                    let body = parts.next().unwrap_or("").trim().to_string();
                    let text = match sub.as_str() {
                        "set" if !body.is_empty() => {
                            let mut goal = sinocode_core::goal_evaluator::GoalCondition::custom(
                                body.clone(),
                                vec![],
                            );
                            // 用户显式注册 = 授权自动续轮（仅宿主命令开启；
                            // 模型 create_goal 默认不开，防自建目标无限自转）。
                            goal.auto_continue = true;
                            *state.goal_condition.write().await = Some(goal.clone());
                            *state.goal_restore_suppressed.write().await = false;
                            emit_goal_updated_event(&app_handle, &session_id, &state, Some(goal))
                                .await;
                            format!(
                                "🎯 已注册目标条件：{body}\n任务收尾时 Goal Gate 将对照该条件仲裁，未达成会被要求继续。"
                            )
                        }
                        "set" => "用法: /goal set <目标条件描述>".to_string(),
                        "clear" => {
                            *state.goal_condition.write().await = None;
                            *state.goal_restore_suppressed.write().await = true;
                            emit_goal_updated_event(&app_handle, &session_id, &state, None).await;
                            "已清除目标条件。".to_string()
                        }
                        "pause" | "resume" | "edit" => {
                            let current = state.goal_condition.read().await.clone();
                            let description =
                                (sub == "edit" && !body.is_empty()).then(|| body.clone());
                            let max_goal_rounds = if sub == "resume" && !body.is_empty() {
                                body.parse::<usize>().ok().filter(|cap| *cap > 0)
                            } else {
                                None
                            };
                            if sub == "edit" && description.is_none() {
                                "用法: /goal edit <新目标描述>".to_string()
                            } else if sub == "resume"
                                && !body.is_empty()
                                && max_goal_rounds.is_none()
                            {
                                "用法: /goal resume [最大续轮数]（正整数；省略则保持当前上限）"
                                    .to_string()
                            } else {
                                match sinocode_core::agent::goal_lifecycle::apply_host_action_to_snapshot(
                                    current,
                                    &sub,
                                    description,
                                    None,
                                    max_goal_rounds,
                                ) {
                                    Ok((goal, receipt)) => {
                                        *state.goal_condition.write().await = goal.clone();
                                        *state.goal_restore_suppressed.write().await = false;
                                        emit_goal_updated_event(
                                            &app_handle,
                                            &session_id,
                                            &state,
                                            goal,
                                        )
                                        .await;
                                        format!(
                                            "🎯 {}",
                                            receipt.lines().next().unwrap_or("")
                                        )
                                    }
                                    Err(reason) => format!("[目标] {reason}"),
                                }
                            }
                        }
                        _ => match state.goal_condition.read().await.as_ref() {
                            Some(goal) => {
                                let phase_label = match goal.phase {
                                    sinocode_core::goal_evaluator::GoalPhase::Active => "进行中",
                                    sinocode_core::goal_evaluator::GoalPhase::Paused => "已暂停",
                                    sinocode_core::goal_evaluator::GoalPhase::Blocked => "受阻",
                                    sinocode_core::goal_evaluator::GoalPhase::Complete => "已完成",
                                };
                                let mut text = format!(
                                    "🎯 当前目标条件（{}）: {}\n相位：{phase_label}（revision {}）",
                                    format!("{:?}", goal.goal_type).to_lowercase(),
                                    goal.description,
                                    goal.revision
                                );
                                if let Some(reason) = &goal.blocked_reason {
                                    text.push_str(&format!("\n受阻原因：{}", reason.message));
                                }
                                if goal.auto_continue || goal.rounds_started > 0 {
                                    text.push_str(&format!(
                                        "\n自动续轮：{}（已续 {} 轮）",
                                        if goal.auto_continue { "开" } else { "关" },
                                        goal.rounds_started
                                    ));
                                }
                                text
                            }
                            None => "当前未注册目标条件。用 /goal set <描述> 注册。".to_string(),
                        },
                    };
                    emit_system_event(&app_handle, &session_id, text);
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Cost => {
                    // 消费账本是本地数据，直接回显——此前走提示词增强把账本
                    // 塞给 LLM「转述」，多一轮推理且结果可能被改写
                    let detail = args.trim().eq_ignore_ascii_case("detail")
                        || args.trim().eq_ignore_ascii_case("all")
                        || args.trim().eq_ignore_ascii_case("verbose");
                    let text = if detail {
                        use sinocode_models::provider_activity;
                        let entries = provider_activity::all_entries();
                        if entries.is_empty() {
                            "暂无消费记录（账本为空）。".to_string()
                        } else {
                            let mut buf = String::from("# 跨 Provider 消费账本（明细）\n\n");
                            buf.push_str(&format!(
                                "**汇总**：{}\n",
                                provider_activity::summary_text()
                            ));
                            buf.push_str(&format!("共 {} 个 provider 有消费记录。", entries.len()));
                            buf
                        }
                    } else {
                        sinocode_models::provider_activity::summary_text()
                    };
                    emit_system_event(&app_handle, &session_id, format!("💰 {}", text));
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Progress if slash_local_name(&message) == "status" => {
                    // 用户打的是 `/status`：目录里它是本地读取（TUI/REPL 也直接展示状态），
                    // 交给模型「转述」会多一轮推理，还可能把数字说错。
                    // `/progress` 仍走提示词那条路——它是 GUI 的进度仪表盘提示，不是同一个东西。
                    let text = crate::commands::slash::status_text(state.clone()).await;
                    emit_system_event(&app_handle, &session_id, text);
                    return Ok(slash_handled(&session_id));
                }
                SlashCommand::Custom(name) => {
                    // 命令目录里的名字（TUI/REPL 同名）先走 GUI 分发；GUI 还没接入
                    // 的继续找项目自定义命令文件——用户放了 /sessions.md 时应当真的
                    // 能跑，而不是收到一句「请在 CLI 中使用」。
                    if matches!(
                        crate::commands::slash::dispatch(
                            state.clone(),
                            &app_handle,
                            &session_id,
                            name,
                            &args,
                        )
                        .await,
                        crate::commands::slash::Outcome::Handled
                    ) {
                        return Ok(slash_handled(&session_id));
                    }
                    // GUI 侧加载与 CLI 同源的自定义命令（.sinocode/commands、
                    // .claude/commands 等）。此前 GUI 把「执行自定义命令 /xxx」
                    // 空壳模板发给 LLM——命令正文、参数展开全部丢失。
                    let project_root = get_project_root(&state).await;
                    let custom = sinocode_plugins::load_all_custom_commands(std::path::Path::new(
                        &project_root,
                    ))
                    .into_iter()
                    .find(|c| c.name == *name);
                    match custom {
                        Some(custom_cmd) => {
                            prompt = custom_cmd.render_prompt(&args);
                            if custom_cmd.model.is_some() || custom_cmd.allowed_tools.is_some() {
                                emit_system_event(
                                    &app_handle,
                                    &session_id,
                                    "⚠️ 该自定义命令声明了 model / allowed-tools，GUI 端暂不应用（CLI 端生效）。"
                                        .to_string(),
                                );
                            }
                        }
                        None => {
                            emit_system_event(
                                &app_handle,
                                &session_id,
                                crate::commands::slash::unknown_command_notice(name),
                            );
                            return Ok(slash_handled(&session_id));
                        }
                    }
                }
                _ => {}
            }
            // 其余命令（提示词类 / 工作流类）：构建增强提示词
            // （Custom 已在分支内渲染命令自己的模板，不再走通用模板）
            if !is_custom_cmd {
                let result = build_slash_prompt(&cmd, &args, None);
                prompt = result.prompt;
                tracing::info!(
                    "Slash 命令 /{} 已展开为提示词（{} 字符）",
                    cmd.name(),
                    prompt.len()
                );
            }
        }

        // 模式系统提示段注入（非 Build 模式）
        {
            let ms = state.mode_state.read().await;
            if ms.current != AgentMode::Build {
                let segment = ms.current.system_prompt_segment();
                if !segment.is_empty() {
                    prompt = format!("{}\n\n{}", segment, prompt);
                }
            }
        }

        // ⚠ 持久化记忆注入**不在这里做**：AgentLoop 的 run/run_single 已统一
        // 在 `retrieve_persistent_memory` 中按当前用户消息检索并折叠进本轮
        // user 消息。此前这里再注入一次，导致同一轮出现两份记忆上下文
        // （且第二份以「已注入记忆的文本」为查询词），既浪费 token 又可能
        // 命中无关记忆。GUI 只负责组装 slash/模式提示，记忆交给 agent 层。

        prompt
    };

    // E4: clone pending_messages 供 spawn 任务完成后检查队列
    let pending_messages_clone = state.pending_messages.clone();
    let app_handle_for_queue = app_handle.clone();
    // Bug M3 修复：clone cancel_token 的 Arc 供 spawn 任务完成后清理
    let cancel_token_state = state.cancel_token.clone();
    // 克隆 context_snapshot 的 Arc，供 spawn 内访问最新值
    let context_snapshot_arc = state.context_snapshot.clone();
    // R21-FIX-004/001: 克隆运行时状态 Arc，供 async move 内部访问（避免 move state）
    let spawn_iteration_count = state.current_iteration_count.clone();
    let spawn_tool_call_decisions = state.current_tool_call_decisions.clone();
    // v1.0.492：实时历史镜像槽位与本轮镜像句柄，供 spawn 内正常结束清空 / 失败回填
    let spawn_mirror_slot = state.agent_messages_mirror.clone();
    let spawn_mirror = agent_mirror.clone();
    // 审计日志：agent.run() 按值消费 AgentLoop，无法在运行结束后再调用其方法，
    // 因此单独持有共享 guard 的 Arc，用于本轮结束时把待写审计条目落盘。
    let audit_guard_for_run = state.sandbox_guard.clone();
    // v1.0.438：闭包外先取好项目根（async move 内部已不能再借用 state），
    // 供三处保存会话时记录项目归属，实现对话历史按项目隔离。
    // 直接存规范化结果 —— 同一 async 块内多处使用同一个 String 会被反复 move，
    // 预先算好只算一次，各处 clone 即可。
    let spawn_project_root = {
        let n =
            sinocode_core::session_store::normalize_project_root(&get_project_root(&state).await);
        if n.is_empty() {
            None
        } else {
            Some(n)
        }
    };
    // 目标状态是运行时权威值：最终/失败保存不能只凭历史事件流推断，
    // 否则显式 Cleared 会被旧 GoalUpdated(Some) 覆盖。
    let spawn_goal_condition = state.goal_condition.clone();
    let spawn_goal_restore_suppressed = state.goal_restore_suppressed.clone();

    // 事件消费任务内需要在任务完成时向已启用的消息渠道推送通知。
    // 必须在 move 进 spawn 之前克隆，否则 state 被移走后无法再借用。
    let ec_state = Arc::clone(&state);
    // 渠道队列重触发专用克隆：在本轮任务**真正收尾**（清理 cancel_token、排空
    // E4、清空句柄之后）再消费下一条渠道消息。放在 Done 事件里触发时本轮句柄
    // 仍在运行，独占入口会判定「agent 忙」把消息放回队列，且此时 abort 当前
    // 句柄会打断同一轮的收尾保存。
    let channel_retrigger_state = Arc::clone(&state);
    let agent_handle_slot = state.agent_handle.clone();
    // 首轮 AI 概括会话名（长首条指令）：spawn 内不能借用 state,
    // 单独克隆一份 AppState（内部全是 Arc，克隆廉价）。
    let title_state = Arc::clone(&state);
    let title_app_handle = app_handle.clone();

    let handle = tauri::async_runtime::spawn(async move {
        let session_id = session_id_clone.clone();

        // 将 agent.run() 和事件消费放在两个并发 task 中，
        // 确保事件在 Agent 运行期间实时推送到前端，而非运行完成后才消费。
        //
        // agent_run_task: 运行 Agent，产生事件到 event_tx
        // event_consume_task: 消费 event_rx，将事件 emit 到前端
        // 两个 task 并发执行，通过 oneshot channel 传递运行结果

        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        // done 信号：agent_run 完成后通知 event_consume 进入排空模式
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

        // v1.0.326：本轮运行的保存防覆盖守卫（周期快照 vs 最终/失败保存互斥）
        let save_guard = Arc::new(RunSaveGuard::default());
        // 首 tick 必然要落一次盘：user 消息与加载的历史事件是在守卫创建之前
        // 写入 collected_events 的，必须显式置脏，否则首轮快照会被脏门控跳过。
        save_guard.mark_dirty();
        let tick_save_guard = save_guard.clone();

        // Task 1: 运行 Agent（使用经 slash 命令展开、模式/记忆增强后的 effective_message）
        // 使用 catch_unwind 捕获 panic，防止 Agent 静默崩溃导致前端无响应
        // 添加超时检测：如果 Agent 运行超过 agent_timeout_secs 秒仍未完成，
        // 主动发送 error 事件，防止前端无限等待。
        // 注意：agent_timeout_secs 与 inference_timeout_secs 解耦——
        // 后者保护单次 LLM 调用（默认 120s），前者保护整个 agent.run()（默认 172800s=48h）。
        let agent_run = async move {
            tracing::info!(
                "Agent 任务开始执行，消息长度: {} 字符，静止超时: {}s，外层兜底: {}s",
                effective_message.len(),
                agent_timeout_secs,
                agent_outer_timeout_secs
            );
            let timeout = tokio::time::Duration::from_secs(agent_outer_timeout_secs);
            let result = tokio::time::timeout(
                timeout,
                AssertUnwindSafe(agent.run(effective_message.clone())).catch_unwind(),
            )
            .await;
            // 审计日志：本轮 run（成功/失败/超时/panic）结束后立刻把待写队列落盘，
            // 否则用户关闭窗口或进程退出时，尚未写盘的审计证据会随内存一起丢失。
            if let Err(e) = audit_guard_for_run.read().await.flush_audit().await {
                tracing::warn!("Agent 运行结束：审计日志落盘失败: {}", e);
            }
            // 通知 event_consume：agent 已完成，进入排空模式
            let _ = done_tx.send(());
            match result {
                Ok(Ok(r)) => {
                    tracing::info!(
                        "Agent 运行完成，结果: {}",
                        if r.is_ok() { "成功" } else { "失败" }
                    );
                    let _ = result_tx.send(r);
                }
                Ok(Err(panic)) => {
                    let msg = if let Some(s) = panic.downcast_ref::<&str>() {
                        s.to_string()
                    } else if let Some(s) = panic.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "未知 panic 类型".to_string()
                    };
                    tracing::error!("Agent 运行 panic: {}", msg);
                    let _ = result_tx.send(Err(sinocode_core::error::CoreError::Internal(
                        format!("Agent 运行时发生 panic: {}", msg),
                    )));
                }
                Err(_) => {
                    tracing::error!(
                        "Agent 运行异常挂死（外层兜底 {}s 触发）",
                        agent_outer_timeout_secs
                    );
                    let _ = result_tx.send(Err(sinocode_core::error::CoreError::Internal(
                        format!("Agent 运行异常挂死（超过外层兜底 {} 秒），任务已终止。若任务确实还在推进，请增加 agent_timeout_secs 配置或拆分任务。", agent_outer_timeout_secs),
                    )));
                }
            }
        };

        // Task 2: 实时消费事件流并推送到前端
        // 注意：event_tx 在 ToolExecutor 中有 clone，导致 event_rx 永远不会收到 None。
        // 解决方案：使用 done 信号，agent 完成后切换到超时排空模式（2秒），
        // 确保所有残余事件被消费后退出，避免 event_consume 永久挂起。
        let event_app_handle = app_handle_clone.clone();
        let consume_events = collected_events.clone();
        // 周期增量保存：克隆所需引用供事件消费任务内使用
        let save_session_store = session_store.clone();
        let save_current_messages = current_messages.clone();
        // v1.0.492：周期快照优先使用本轮实时历史镜像，避免运行期间会话文件里
        // 只有本轮开始前的旧消息（实测一轮 33 次迭代后 messages 仍停在 51 条）。
        let save_mirror_slot = spawn_mirror_slot.clone();
        let save_events = collected_events.clone();
        let save_context_snapshot = context_snapshot_arc.clone();
        // 每 2 秒保存一次会话快照，防止 Agent 长时间运行期间断电/进程被杀丢失历史
        let mut save_interval = tokio::time::interval(tokio::time::Duration::from_secs(2));
        save_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // R21-FIX-004/001: 为 event_consume 闭包 clone 一份（避免 move 原始变量供后续代码使用）
        let ec_iteration_count = spawn_iteration_count.clone();
        let ec_tool_call_decisions = spawn_tool_call_decisions.clone();
        // v1.0.438：`event_consume` 是 async move 闭包，会把捕获的变量 move 走。
        // 闭包内（周期快照保存）用这一份克隆，闭包外的完成/错误保存仍用原变量。
        let ec_project_root = spawn_project_root.clone();
        // 首轮 AI 命名是否已提前触发（第一次迭代结束）。事件消费闭包内
        // compare_exchange 置位，闭包外（轮末兜底）据此跳过重复模型调用。
        let auto_title_started = Arc::new(AtomicBool::new(false));
        let auto_title_started_ec = Arc::clone(&auto_title_started);
        // 事件消费闭包要 move 捕获，提前克隆一份供「第一次迭代结束」提前触发；
        // 原始变量留给闭包外的轮末兜底调用。
        let title_state_ec = Arc::clone(&title_state);
        let title_app_ec = title_app_handle.clone();
        let auto_title_first_msg_ec = auto_title_first_message.clone();
        let event_consume = async move {
            if let Some(mut rx) = event_rx {
                let mut done_rx = done_rx;
                // 思考事件前端推送限流：agent.rs 已按 50ms 合并小块，此处再做第二层
                // 降频（100ms 内最多推送一条 thinking），防止快速模型 thinking 洪泛
                // 冲击 IPC 与前端渲染主线程（冻结根因）。
                //
                // v1.0.540 修复「实时思考不完整」：限流语义由「丢弃」改为「合并」。
                // 此前窗口内到达的 Thinking 只落盘、不 emit，而 InferenceComplete 只携带
                // content 不携带 reasoning，前端 reasoning 仅靠 Thinking 事件累加，导致
                // 实时显示永久缺片（重开会话从完整事件流重建才恢复）。现在窗口内的思考
                // 先并入 pending_thinking，到点一次性推送，内容零丢失且 IPC 频率不变。
                let mut last_thinking_emit: Option<std::time::Instant> = None;
                let mut pending_thinking = String::new();
                const THINKING_EMIT_MIN_INTERVAL: std::time::Duration =
                    std::time::Duration::from_millis(100);
                // 把待发思考合并为一条 Thinking 事件推送。借用 session_id / event_app_handle，
                // 只读，不会与循环内的直接 emit 冲突。
                let emit_pending_thinking =
                    |pending: &mut String, last: &mut Option<std::time::Instant>| {
                        if pending.is_empty() {
                            return;
                        }
                        let merged_event = AgentStreamEvent::Thinking {
                            content: std::mem::take(pending),
                        };
                        let data = build_agent_event_data(&session_id, &merged_event);
                        if emit_agent_events {
                            if let Err(e) = event_app_handle.emit("agent-event", &data) {
                                tracing::warn!("推送 Agent 事件到前端失败: {}", e);
                            }
                        }
                        *last = Some(std::time::Instant::now());
                    };
                // 把按 index 累积的工具参数片段冲刷为逐条 ToolCallDelta 推送。
                // 拼接语义与逐片 emit 完全一致（前端的追加逻辑不受影响），
                // 只是把 100ms 窗口内的 N 条合并成 1 条，降低 IPC 与重渲染频率。
                let emit_pending_tool_delta =
                    |pending: &mut std::collections::BTreeMap<
                        u32,
                        (Option<String>, Option<String>, String),
                    >,
                     last: &mut Option<std::time::Instant>| {
                        if pending.is_empty() {
                            return;
                        }
                        for (index, (id, name, arguments)) in std::mem::take(pending) {
                            let merged_event = AgentStreamEvent::ToolCallDelta {
                                index,
                                id,
                                name,
                                arguments: if arguments.is_empty() {
                                    None
                                } else {
                                    Some(arguments)
                                },
                            };
                            let data = build_agent_event_data(&session_id, &merged_event);
                            if emit_agent_events {
                                if let Err(e) = event_app_handle.emit("agent-event", &data) {
                                    tracing::warn!("推送工具参数增量失败: {}", e);
                                }
                            }
                        }
                        *last = Some(std::time::Instant::now());
                    };
                // 命令输出事件限流：run_command 可能瞬间产出海量行（目录递归/大文件/长日志），
                // 逐条 emit 会洪泛 IPC 与前端渲染主线程（冻结根因）。100ms 内最多推送一条，
                // 其余仅持久化，保证 UI 始终可响应。
                let mut last_command_output_emit: Option<std::time::Instant> = None;
                const COMMAND_OUTPUT_EMIT_MIN_INTERVAL: std::time::Duration =
                    std::time::Duration::from_millis(100);
                // 工具调用事件限流：模型陷入"思考+工具调用循环"时（冻结场景），
                // 数百次 tool_call_started/finished 在短时间内连续 emit，逐条推送会
                // 洪泛 IPC 与前端渲染主线程。100ms 内最多推送一条，其余仅持久化。
                //
                // 注意：ToolCallStarted 与 ToolCallFinished 必须使用独立计时器，
                // 且 ToolCallFinished 永不限流。此前两者共用一个计时器，导致
                // read_file 等快速工具调用（<100ms 完成）的 finished 事件被限流
                // 丢弃，前端永远收不到完成通知，工具卡片一直显示"运行中"。
                let mut last_tool_call_started_emit: Option<std::time::Instant> = None;
                const TOOL_CALL_STARTED_EMIT_MIN_INTERVAL: std::time::Duration =
                    std::time::Duration::from_millis(100);
                // 工具参数增量（ToolCallDelta）与 token 同频，直接逐片 emit 会洪泛 IPC。
                // 按 index 合并：100ms 窗口内的片段拼成一条推送，**内容零丢失**
                // （前端按字符串追加，语义与逐片一致）。对齐 ZCode
                // docs/performance/streaming-tool-input-backpressure.md 的做法：
                // 不在每个 delta 上重解析累计 JSON（本实现前端只追加不解码）。
                let mut pending_tool_delta: std::collections::BTreeMap<
                    u32,
                    (Option<String>, Option<String>, String),
                > = std::collections::BTreeMap::new();
                let mut last_tool_delta_emit: Option<std::time::Instant> = None;
                const TOOL_CALL_DELTA_EMIT_MIN_INTERVAL: std::time::Duration =
                    std::time::Duration::from_millis(100);

                // ── 渠道任务进度回发（channel_progress_interval）──
                // 仅当本轮会话是渠道专用会话（current_session_id == channel_session_id）
                // 且配置了正数间隔时，每跑满 N 次迭代向渠道回发一条进度报告。
                // 追踪：已报告到的迭代水位、工具调用累计、最新 TODO 进度快照。
                let channel_progress_ctx = {
                    let interval = ec_state.config.read().await.agent.channel_progress_interval;
                    let channel_sid = crate::channel_connectors::manager()
                        .channel_session_id()
                        .await;
                    let is_channel =
                        channel_sid.as_deref() == Some(session_id.as_str()) && interval > 0;
                    (
                        is_channel,
                        interval,
                        0usize,
                        0usize,
                        None::<(usize, usize, usize, usize)>,
                    )
                };
                let mut ch_reported_iteration = channel_progress_ctx.2;
                let ch_progress_interval = channel_progress_ctx.1;
                let mut ch_tool_calls = 0usize;
                let mut ch_todo_snapshot = channel_progress_ctx.4;
                loop {
                    tokio::select! {
                        // 周期增量保存
                        _ = save_interval.tick() => {
                            // 脏门控：自上次快照以来没有任何可持久化状态变更时直接跳过。
                            // 纯 token 流式 tick 不再触发整文件 load/序列化/fsync/镜像重写；
                            // 变更仍由下方 mark_dirty 保证 ≤2s 内落盘，崩溃恢复语义不变。
                            if !tick_save_guard.is_dirty() {
                                continue;
                            }
                            let iter = *ec_iteration_count.read().await;
                            let decisions = ec_tool_call_decisions.read().await.clone();
                            let snapshot_messages = match crate::persistence::messages_snapshot_from_mirror(&save_mirror_slot).await {
                                Some(live) => std::sync::Arc::new(tokio::sync::RwLock::new(live)),
                                None => save_current_messages.clone(),
                            };
                            persist_session_snapshot(
                                save_session_store.clone(),
                                &session_id,
                                snapshot_messages,
                                save_events.clone(),
                                sinocode_core::session::SessionStatus::Running,
                                None,
                                Some(save_context_snapshot.clone()),
                                iter,
                                decisions,
                                Some(&tick_save_guard),
                                sinocode_core::session_store::SessionGoalState::from_runtime(
                                    ec_state.goal_condition.read().await.as_ref(),
                                    *ec_state.goal_restore_suppressed.read().await,
                                ),
                                // v1.0.438：记录项目归属，供对话历史隔离
                                ec_project_root.clone(),
                            ).await;
                        }
                        // 正常接收事件
                        event = rx.recv() => {
                            match event {
                                Some(event) => {
                                    // 任务完成：向已启用的 Webhook 渠道群发通知（失败只记日志）。
                                    if let AgentStreamEvent::Done { output } = &event {
                                        // 提取任务总结：Text 取原文，Error 取错误信息，
                                        // ToolCalls/ToolResult 取工具名列表。
                                        let summary = match output {
                                            AgentOutput::Text(t) => {
                                                // 截断过长的回复（微信单条消息上限约 600 字，取前 500）
                                                let truncated: String =
                                                    t.chars().take(500).collect();
                                                if t.chars().count() > 500 {
                                                    format!("{}…", truncated)
                                                } else {
                                                    truncated
                                                }
                                            }
                                            AgentOutput::Error(e) => {
                                                format!("⚠️ 任务执行出错：{e}")
                                            }
                                            AgentOutput::ToolCalls(calls) => {
                                                let names: Vec<String> = calls
                                                    .iter()
                                                    .map(|c| c.function.name.clone())
                                                    .collect();
                                                format!(
                                                    "任务完成，调用了 {} 个工具：{}",
                                                    names.len(),
                                                    names.join("、")
                                                )
                                            }
                                            AgentOutput::ToolResult { tool_name, .. } => {
                                                format!("任务完成，最后一步：{tool_name}")
                                            }
                                        };
                                        let done_msg = format!(
                                            "✅ SinoCode 任务已完成\n{summary}"
                                        );
                                        let targets = {
                                            let cfg = ec_state.config.read().await;
                                            crate::message_channels::ChannelTarget::from_config(&cfg)
                                        };
                                        // 后台发送：单条 10s 超时不会卡住事件排空循环。
                                        let _ =
                                            crate::message_channels::notify_targets(
                                                targets,
                                                &done_msg,
                                            );
                                        // 飞书长连接渠道：send_text 此前从未接线（死代码），
                                        // 在此补上——失败只记日志，不阻塞事件排空。
                                        if let Err(e) = ec_state
                                            .feishu_bridge
                                            .send_text(&done_msg)
                                            .await
                                        {
                                            tracing::warn!("飞书完成通知发送失败: {e}");
                                        }
                                        // QQ 官方机器人：被动回复（引用最近一次入站消息），
                                        // 无入站消息时 send_text 内部静默跳过。
                                        if let Err(e) = ec_state
                                            .qq_bridge
                                            .send_text(&done_msg)
                                            .await
                                        {
                                            tracing::warn!("QQ 完成通知发送失败: {e}");
                                        }
                                        // ClawBot iLink reply 兜底出站（webhook 未配置时仍能回发微信）：
                                        // 走最近一次入站消息的 WechatContext，无上下文时静默跳过。
                                        crate::channel_connectors::notify_clawbot_outbound(
                                            &done_msg,
                                        )
                                        .await;
                                    }
                                    // v1.0.202：事件数据构造提取为 build_agent_event_data，
                                    // 与排空模式共用，避免两处构造逻辑漂移（排空模式曾因此
                                    // 丢失 InferenceComplete 完整正文）。
                                    let event_data = build_agent_event_data(&session_id, &event);

                                    // 实时推送事件到前端（command_output/tool_call_started 事件限流：
                                    // 100ms 内最多推送一条，其余仅持久化；thinking 走下方合并路径，
                                    // 窗口内思考累积后一次性推送，不再丢弃，见上方 emit_pending_thinking）。
                                    // tool_call_finished 永不限流，确保前端始终能收到工具调用完成通知，
                                    // 避免工具卡片永久显示"运行中"）
                                    let is_thinking = matches!(event, AgentStreamEvent::Thinking { .. });
                                    let is_command_output =
                                        matches!(event, AgentStreamEvent::CommandOutput { .. });
                                    let is_tool_call_started = matches!(
                                        event,
                                        AgentStreamEvent::ToolCallStarted { .. }
                                    );
                                    let is_tool_call_delta = matches!(
                                        event,
                                        AgentStreamEvent::ToolCallDelta { .. }
                                    );
                                    // 非增量事件到达前先冲刷待发参数片段，保证前端顺序：
                                    // 预览片段 → tool_call_started（携带权威完整参数，会覆盖预览）。
                                    if !is_tool_call_delta && !pending_tool_delta.is_empty() {
                                        emit_pending_tool_delta(
                                            &mut pending_tool_delta,
                                            &mut last_tool_delta_emit,
                                        );
                                    }
                                    // tool_call_finished 永不限流（见上方注释），无需标记变量
                                    if is_tool_call_delta {
                                        if let AgentStreamEvent::ToolCallDelta {
                                            index, id, name, arguments,
                                        } = &event
                                        {
                                            let slot = pending_tool_delta
                                                .entry(*index)
                                                .or_insert((None, None, String::new()));
                                            if slot.0.is_none() {
                                                slot.0 = id.clone();
                                            }
                                            if slot.1.is_none() {
                                                slot.1 = name.clone();
                                            }
                                            if let Some(a) = arguments {
                                                slot.2.push_str(a);
                                            }
                                        }
                                        let due = last_tool_delta_emit
                                            .map(|t| {
                                                t.elapsed() >= TOOL_CALL_DELTA_EMIT_MIN_INTERVAL
                                            })
                                            .unwrap_or(true);
                                        if due {
                                            emit_pending_tool_delta(
                                                &mut pending_tool_delta,
                                                &mut last_tool_delta_emit,
                                            );
                                        }
                                    } else if is_thinking {
                                        // 并入待发缓冲；到达推送间隔才真正发一条合并后的 Thinking
                                        if let AgentStreamEvent::Thinking { content } = &event {
                                            pending_thinking.push_str(content);
                                        }
                                        let due = last_thinking_emit
                                            .map(|t| t.elapsed() >= THINKING_EMIT_MIN_INTERVAL)
                                            .unwrap_or(true);
                                        if due && !pending_thinking.is_empty() {
                                            emit_pending_thinking(
                                                &mut pending_thinking,
                                                &mut last_thinking_emit,
                                            );
                                        }
                                    } else {
                                        // 非 thinking 事件到达前先冲刷待发思考，保证思考先于
                                        // 工具卡片/正文等后续事件送达，不被前端顺序错置。
                                        if !pending_thinking.is_empty() {
                                            emit_pending_thinking(
                                                &mut pending_thinking,
                                                &mut last_thinking_emit,
                                            );
                                        }
                                        let throttled = if is_command_output {
                                            last_command_output_emit
                                                .map(|t| t.elapsed() < COMMAND_OUTPUT_EMIT_MIN_INTERVAL)
                                                .unwrap_or(false)
                                        } else if is_tool_call_started {
                                            last_tool_call_started_emit
                                                .map(|t| t.elapsed() < TOOL_CALL_STARTED_EMIT_MIN_INTERVAL)
                                                .unwrap_or(false)
                                        } else {
                                            // tool_call_finished 及其它事件永不限流
                                            false
                                        };
                                        if !throttled && emit_agent_events {
                                            if let Err(e) = event_app_handle.emit("agent-event", &event_data) {
                                                tracing::warn!("推送 Agent 事件到前端失败: {}", e);
                                            }
                                            if is_command_output {
                                                last_command_output_emit = Some(std::time::Instant::now());
                                            } else if is_tool_call_started {
                                                last_tool_call_started_emit = Some(std::time::Instant::now());
                                            }
                                        }
                                    }

                                    // 收集事件用于会话恢复：只保留真正会落盘的事件。
                                    // Token / CommandOutput / RuleTriggered / StreamKeepalive
                                    // 等在 clean_persist_events 里本来就会被过滤掉，
                                    // 此前却每个流式 token 都 clone 一份进内存 Vec，
                                    // 长回复下是 O(token 数) 的无用分配与内存驻留。
                                    // 与落盘同一判据（should_persist），避免两处漂移。
                                    if event.should_persist() {
                                        consume_events.write().await.push(event.clone());
                                        tick_save_guard.mark_dirty();
                                    }

                                    // R21-FIX-004: 实时更新当前迭代计数，用于保存到 session 恢复状态栏 Iter
                                    if let AgentStreamEvent::InferenceStart { iteration, .. } = &event {
                                        *ec_iteration_count.write().await = *iteration;
                                        // 渠道进度回发：迭代推进时按间隔回发进度报告。
                                        if channel_progress_ctx.0 {
                                            if let Some(new_watermark) = maybe_send_channel_progress(
                                                *iteration,
                                                ch_reported_iteration,
                                                ch_progress_interval,
                                                ch_tool_calls,
                                                ch_todo_snapshot,
                                            )
                                            .await
                                            {
                                                ch_reported_iteration = new_watermark;
                                            }
                                        }
                                    } else if let AgentStreamEvent::SessionStats { iteration_count, .. } = &event {
                                        *ec_iteration_count.write().await = *iteration_count;
                                    }
                                    // 首轮 AI 命名时机：第一次迭代结束（`IterationProgress`
                                    // current == 1，工具执行完、下一轮推理前）就改名，不等整轮
                                    // 回复完成——长任务首轮可能跑很久，标签/窗口名应尽早反映任务
                                    // 意图。后台 spawn 不阻塞事件排空；轮末仅在未提前触发时兜底。
                                    if !had_prior_history
                                        && is_first_iteration_boundary(&event)
                                        && auto_title_started_ec
                                            .compare_exchange(
                                                false,
                                                true,
                                                Ordering::SeqCst,
                                                Ordering::SeqCst,
                                            )
                                            .is_ok()
                                    {
                                        let title_state_early = Arc::clone(&title_state_ec);
                                        let title_app_early = title_app_ec.clone();
                                        let sid_early = session_id.clone();
                                        let first_message_early =
                                            auto_title_first_msg_ec.clone();
                                        tauri::async_runtime::spawn(async move {
                                            maybe_auto_title_session(
                                                &title_state_early,
                                                &title_app_early,
                                                &sid_early,
                                                &first_message_early,
                                                false,
                                            )
                                            .await;
                                        });
                                    }
                                    // 渠道进度回发：累计工具调用次数（每个 ToolCallFinished 一次）。
                                    if channel_progress_ctx.0
                                        && matches!(event, AgentStreamEvent::ToolCallFinished { .. })
                                    {
                                        ch_tool_calls += 1;
                                    }
                                    // 渠道进度回发：捕获最新 TODO 快照（每次 TaskSteps 更新）。
                                    // TaskSteps { steps, current }：current=已完成数，
                                    // steps.len()=总数。无 in_progress 细分，用 current 作为
                                    // 当前进度位置（已完成数）。
                                    if let AgentStreamEvent::TaskSteps { steps, current } = &event {
                                        let total = steps.len();
                                        if total > 0 {
                                            ch_todo_snapshot =
                                                Some((*current, total, *current, 0usize));
                                        }
                                    }
                                    // 目标快照回写：模型 create_goal/update_goal 与
                                    // Goal Judge 的结论经 GoalUpdated 事件同步进
                                    // AppState——下一轮重建 AgentLoop 时注入，
                                    // /goal status 也能看到模型创建的目标（此前
                                    // 只认 /goal set，模型创建的目标跨轮即丢）。
                                    if let AgentStreamEvent::GoalUpdated { condition, .. } = &event {
                                        *ec_state.goal_condition.write().await = condition.clone();
                                        *ec_state.goal_restore_suppressed.write().await =
                                            condition.is_none();
                                    }
                                }
                                None => {
                                    // 通道关闭前冲刷残留思考/参数片段，避免最后一段丢片
                                    if !pending_tool_delta.is_empty() {
                                        emit_pending_tool_delta(
                                            &mut pending_tool_delta,
                                            &mut last_tool_delta_emit,
                                        );
                                    }
                                    if !pending_thinking.is_empty() {
                                        emit_pending_thinking(
                                            &mut pending_thinking,
                                            &mut last_thinking_emit,
                                        );
                                    }
                                    break; // channel 已关闭
                                }
                            }
                        }
                        // agent_run 完成，进入排空模式：继续消费残余事件，但 2 秒后强制退出
                        _ = &mut done_rx => {
                            tracing::info!("Agent 已完成，事件消费进入排空模式（2秒超时）");
                            // 冲刷尚未推送的思考/参数片段，避免进入排空时残留丢片
                            if !pending_tool_delta.is_empty() {
                                emit_pending_tool_delta(
                                    &mut pending_tool_delta,
                                    &mut last_tool_delta_emit,
                                );
                            }
                            if !pending_thinking.is_empty() {
                                emit_pending_thinking(
                                    &mut pending_thinking,
                                    &mut last_thinking_emit,
                                );
                            }
                            loop {
                                match tokio::time::timeout(
                                    tokio::time::Duration::from_secs(2),
                                    rx.recv(),
                                ).await {
                                    Ok(Some(event)) => {
                                        // v1.0.202 修复：排空模式与主循环共用 build_agent_event_data，
                                        // 携带完整事件数据。此前仅 Done/Error/SessionStats 有完整数据，
                                        // 其余事件（含 InferenceComplete）退化为空 data——任务收尾竞态下
                                        // 总结正文为空被前端丢弃，实时渲染只能用丢片的 token 累积，
                                        // 导致完成总结缺行且未格式化（重开软件才正常）。
                                        let event_data = build_agent_event_data(&session_id, &event);
                                        if emit_agent_events {
                                            if let Err(e) = event_app_handle.emit("agent-event", &event_data) {
                                                tracing::warn!("排空模式推送事件失败: {}", e);
                                            }
                                        }
                                        // 排空窗口与主循环同口径回写目标快照，
                                        // 收尾仲裁在 Done 前后发出的结论不漏。
                                        if let AgentStreamEvent::GoalUpdated { condition, .. } = &event {
                                            *ec_state.goal_condition.write().await = condition.clone();
                                            *ec_state.goal_restore_suppressed.write().await =
                                                condition.is_none();
                                        }
                                        if event.should_persist() {
                                            consume_events.write().await.push(event);
                                            tick_save_guard.mark_dirty();
                                        }
                                    }
                                    Ok(None) => break, // channel 已关闭
                                    Err(_) => {
                                        tracing::info!("事件排空超时退出（2秒）");
                                        break;
                                    }
                                }
                            }
                            break; // 退出外层循环
                        }
                    }
                }
            }
        };

        // 并发运行 Agent 和事件消费，当外层任务被 abort 时两者同时被取消
        // P7.3g: event_consume 同样用 catch_unwind 包裹，与 agent_run 对称。
        // 若 event_consume panic（如 emit 或序列化异常），panic 会通过 join! 传播，
        // 导致整个 spawn 任务 panic，JoinHandle 错误被静默丢弃，前端无响应。
        let event_consume_safe = AssertUnwindSafe(event_consume).catch_unwind();
        let (_agent_outcome, event_consume_outcome) = tokio::join!(agent_run, event_consume_safe);
        if let Err(panic_payload) = event_consume_outcome {
            tracing::error!("event_consume 发生 panic: {:?}", panic_payload);
        }

        // 获取运行结果
        let result = result_rx.await.unwrap_or_else(|_| {
            Err(sinocode_core::error::CoreError::Internal(
                "Agent 运行结果获取失败".to_string(),
            ))
        });

        // 处理 Agent 运行结果
        match result {
            Ok((output, agent_messages)) => {
                // 竞态窗口残留 steer 接管：Agent 运行期间用户发送的补充消息
                // （queue_user_steer → soft_interrupt 队列）若在最后一次迭代边界之后
                // 才到达（Agent 已不会再进入新迭代边界消费），会残留队列无人处理，
                // 导致"消息排队了但没真正发给 LLM"。此处将残留的用户消息转交 E4
                // pending_messages 队列，由下方 E4 逻辑 emit `process-queued-message`
                // 让前端重新发送，形成闭环（Agent 运行中的常规消息仍走迭代边界注入）。
                {
                    let leftover = sinocode_core::soft_interrupt::take_source_soft_interrupt(
                        &session_id_clone,
                        sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
                    );
                    if !leftover.is_empty() {
                        tracing::info!(
                            "QueuedMessages: Agent 完成，转交 {} 条残留补充消息到 E4 队列",
                            leftover.len()
                        );
                        let mut queue = pending_messages_clone.lock().await;
                        for i in &leftover {
                            queue.push_back(QueuedMessage {
                                message: i.content.clone(),
                                images: None,
                                model: None,
                            });
                        }
                        drop(queue);
                        // 已转交 E4 队列重发：从 in-flight 结算掉，避免重启恢复后
                        // 同一条插话再次被注入（内容已交由前端重新发送）。
                        sinocode_core::soft_interrupt::settle_taken(
                            &session_id_clone,
                            &leftover,
                            &[],
                        );
                    }
                }

                // v1.0.326：先标记运行结束，再替换消息并最终保存——残留的周期快照
                // 持锁后会看到 finished=true 而放弃，杜绝旧消息覆盖最终结果。
                save_guard.mark_finished();

                // 用 Agent 返回的完整消息历史替换 current_messages
                // 这解决了"上下文没有记忆"问题：agent_messages 包含完整的对话历史
                // （之前的历史 + 本次用户消息 + 工具调用 + 工具结果 + 最终回复）
                // 过滤 system 角色消息（系统提示词每次由 step_build_prompt 重新生成，
                // 避免加载会话时显示系统提示词）
                {
                    let mut msgs = current_messages.write().await;
                    msgs.clear();
                    for m in agent_messages {
                        // 过滤 system 消息（每轮重建）与 few-shot 教学消息（每轮重新注入，
                        // 不能作为聊天历史累积，否则恢复/续聊时重复发送并误导模型）
                        if m.role != "system" && m.name.as_deref() != Some("fewshot") {
                            msgs.push(m);
                        }
                    }
                    // Error 输出时 agent 未将错误消息推入 self.messages，需手动追加
                    if let AgentOutput::Error(err) = &output {
                        msgs.push(ModelChatMessage::assistant(format!("[错误] {}", err)));
                    }
                }

                // 本轮正常结束：清空实时历史镜像（用 ptr_eq 防止误清下一轮的新句柄）
                crate::persistence::clear_messages_mirror(&spawn_mirror_slot, &spawn_mirror).await;

                // 最终保存（Completed）：与周期快照共用守卫锁，内部会再次过滤
                // system 消息与 session-context 信封
                let iter = *spawn_iteration_count.read().await;
                let decisions = spawn_tool_call_decisions.read().await.clone();
                persist_session_snapshot(
                    session_store.clone(),
                    &session_id_clone,
                    current_messages.clone(),
                    collected_events.clone(),
                    sinocode_core::session::SessionStatus::Completed,
                    None,
                    Some(context_snapshot_arc.clone()),
                    iter,
                    decisions,
                    Some(&save_guard),
                    sinocode_core::session_store::SessionGoalState::from_runtime(
                        spawn_goal_condition.read().await.as_ref(),
                        *spawn_goal_restore_suppressed.read().await,
                    ),
                    // v1.0.438：记录项目归属，供对话历史隔离
                    spawn_project_root.clone(),
                )
                .await;

                // 首轮 AI 命名兜底：第一次迭代结束时就已提前触发过则跳过；
                // 首轮纯文本回复（无工具调用、不发 IterationProgress）在此收尾触发。
                // 长首条指令概括为 15~25 汉字 / 30~50 英文字符；best-effort：
                // 失败/超时保留既有截取标题，不阻塞首轮收尾与排队消息处理。
                if !auto_title_started.load(Ordering::SeqCst) {
                    maybe_auto_title_session(
                        &title_state,
                        &title_app_handle,
                        &session_id_clone,
                        &auto_title_first_message,
                        had_prior_history,
                    )
                    .await;
                }
            }
            Err(e) => {
                tracing::error!("Agent 运行失败: {}", e);
                let event_data = AgentEventData {
                    event_type: "error".to_string(),
                    session_id: session_id_clone.clone(),
                    data: serde_json::json!({ "message": format!("Agent 运行失败: {}", e) }),
                };
                if emit_agent_events {
                    let _ = app_handle_clone.emit("agent-event", &event_data);
                }

                // v1.0.326：失败路径同样先置位 finished，防止周期快照覆盖错误态保存
                save_guard.mark_finished();
                // 超时/异常终止时 AgentLoop 已被 drop，正常返回值拿不到；
                // 用实时历史镜像回填本轮已产生的工具结果，避免整轮进度丢失。
                crate::persistence::restore_history_from_mirror(
                    &current_messages,
                    &spawn_mirror_slot,
                )
                .await;
                let iter = *spawn_iteration_count.read().await;
                let decisions = spawn_tool_call_decisions.read().await.clone();
                persist_session_snapshot(
                    session_store.clone(),
                    &session_id_clone,
                    current_messages.clone(),
                    collected_events.clone(),
                    sinocode_core::session::SessionStatus::Error,
                    None,
                    Some(context_snapshot_arc.clone()),
                    iter,
                    decisions,
                    Some(&save_guard),
                    sinocode_core::session_store::SessionGoalState::from_runtime(
                        spawn_goal_condition.read().await.as_ref(),
                        *spawn_goal_restore_suppressed.read().await,
                    ),
                    // v1.0.438：记录项目归属，供对话历史隔离
                    spawn_project_root.clone(),
                )
                .await;
            }
        }
        // Agent 句柄由下一次 send_message 或 stop_inference 清理

        // Bug M3 修复：推理正常完成（Ok 或 Err）后清理 cancel_token，
        // 避免下一次推理前残留的旧 token 被误触发；
        // 下一次 send_message 时会重新写入新 token（见 1112 行）
        *cancel_token_state.write().await = None;

        // E4: Queued Prompts — 推理完成后检查队列，自动处理下一条排队消息
        let queue_processed =
            emit_next_queued_message(&app_handle_for_queue, &pending_messages_clone).await;

        // 渠道队列重触发：放在本轮真正收尾之后（cancel_token 已清、E4 已排空），
        // 避免在 Done 事件里触发时撞上仍在运行的句柄、把消息反复放回队列。
        // 有前端排队消息时先让用户消息跑，渠道留给下一轮收尾处理。
        //
        // 注意本任务自身还在运行（句柄 is_finished() 尚为 false），所以先等句柄
        // 结束（有界轮询，最长约 10s）再触发；期间用户若发了新消息，新一轮的
        // 收尾会再次触发，不会丢消息。process_channel_message 内部会调用
        // send_message_impl，沿用独立线程跑 block_on，避免阻塞事件排空循环。
        if !queue_processed
            && crate::channel_connectors::manager()
                .has_channel_input()
                .await
        {
            let ch_state = channel_retrigger_state;
            let ch_app = app_handle_for_queue.clone();
            let ch_handle = agent_handle_slot;
            let runtime = tokio::runtime::Handle::current();
            std::thread::spawn(move || {
                runtime.block_on(async move {
                    for _ in 0..40 {
                        let running = {
                            let h = ch_handle.read().await;
                            h.as_ref()
                                .map(|h| !h.inner().is_finished())
                                .unwrap_or(false)
                        };
                        if !running {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    }
                    if let Err(e) =
                        crate::commands::session::process_channel_message(ch_state, ch_app).await
                    {
                        tracing::warn!("渠道消息重触发处理失败: {e}");
                    }
                });
            });
        }
    });

    // 保存 Agent 句柄
    {
        let mut handle_guard = state.agent_handle.write().await;
        *handle_guard = Some(handle);
    }

    Ok(session_id)
}

/// 第一次迭代结束的事件边界：`IterationProgress` 在工具执行完、下一轮
/// 推理前发出，current 从 1 开始。GUI 用它提前触发首轮 AI 命名。
fn is_first_iteration_boundary(event: &AgentStreamEvent) -> bool {
    matches!(
        event,
        AgentStreamEvent::IterationProgress { current: 1, .. }
    )
}

/// 首轮第一次迭代结束（或轮末兜底）时：长首条指令用 AI 概括会话名
/// （借鉴主流 AI Agent 做法）。
///
/// 触发条件（全部满足才调用模型）：
/// - 本轮是该会话的**首轮**（发送前无历史正文）；
/// - 首条指令超过 30 汉字 / 60 英文字符（`session_title_ai::needs_ai_summary`）；
/// - 会话当前标题仍是自动截取/随机名（用户 /name 命名绝不覆盖）。
///
/// best-effort：模型调用带 30s 预算，失败/超时/输出为空一律保留既有标题，
/// 只记日志，不影响首轮收尾。成功后落盘 + 同步窗口标题 + 通知前端标签改名。
async fn maybe_auto_title_session(
    state: &Arc<AppState>,
    app: &tauri::AppHandle,
    session_id: &str,
    first_user_message: &str,
    had_prior_history: bool,
) {
    if had_prior_history {
        return;
    }
    let cleaned = sinocode_core::session_store::strip_retrieved_context_blocks(first_user_message);
    if !sinocode_core::session_title_ai::needs_ai_summary(&cleaned) {
        return;
    }
    let Ok(data) = state.session_store.load(session_id).await else {
        return;
    };
    // 用户已命名（/name、/save <标题>）不覆盖：统一走 core 的自动标题识别
    // （三端落盘写入的 raw 截断/折叠截断/折叠截断+… /旧扁平形态/随机名 全部认）。
    if !sinocode_core::session_title_ai::title_is_auto(
        data.title.as_deref(),
        first_user_message,
        &cleaned,
    ) {
        return;
    }
    let title_before = data.title.clone();

    let (system, user) = sinocode_core::session_title_ai::summary_messages(&cleaned);
    let raw_model = state.config.read().await.general.default_model.clone();
    // 发给 API 必须是裸模型名：default_model 存的是设置页选中值，形如
    // `provider/model`，部分上游网关（Magpie 等）不认前缀会 404/拒答，
    // 概括静默失败。口径与 optimize_prompt / health_check / TUI 一致，
    // 都走路由的前缀归一化（api_model_name）。
    let model = {
        let router = state.router.read().await;
        router.api_model_name(&raw_model)
    };
    let request = ChatRequest::new(
        if model.is_empty() { "default" } else { &model },
        vec![
            ModelChatMessage::system(&system),
            ModelChatMessage::user(&user),
        ],
    )
    .with_max_tokens(512);

    const TITLE_BUDGET_SECS: u64 = 30;
    let response = match tokio::time::timeout(
        std::time::Duration::from_secs(TITLE_BUDGET_SECS),
        gated_gui_chat(state.clone(), request),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            tracing::warn!("AI 概括会话名失败（保留截取标题）: {}", e);
            return;
        }
        Err(_) => {
            tracing::warn!("AI 概括会话名超时（{}s，保留截取标题）", TITLE_BUDGET_SECS);
            return;
        }
    };
    let raw = response
        .choices
        .first()
        .map(|c| c.message.content.as_text())
        .unwrap_or_default();
    let Some(title) = sinocode_core::session_title_ai::sanitize_ai_title(&raw) else {
        tracing::warn!("AI 概括会话名输出为空（保留截取标题）");
        return;
    };

    // 落盘前重读 + 只改标题：模型调用期间用户可能已 /name（标题变了→放弃），
    // 也可能已发下一条消息（正文变了→必须保留最新正文，只覆盖 title 字段）。
    let Ok(mut latest) = state.session_store.load(session_id).await else {
        return;
    };
    if latest.title != title_before {
        return;
    }
    latest.title = Some(title.clone());
    if let Err(e) = state.session_store.save_data(&latest).await {
        tracing::warn!("AI 会话名落盘失败（保留截取标题）: {}", e);
        return;
    }
    // 只有本会话仍是当前会话时才改窗口标题（用户可能已切走）。
    if state.current_session_id.read().await.as_deref() == Some(session_id) {
        state.sync_session_window_title(Some(&title));
        if let Some(meta) = state.current_session_meta.write().await.as_mut() {
            meta.title = Some(title.clone());
        }
    }
    // 前端标签同步改名（复用 /name 的 rename-session 动作）。
    // 渠道会话不在前端标签里，别用未知 sessionId 去驱动 GUI 改名。
    use tauri::Emitter;
    if !state.channel_view {
        let _ = app.emit(
            "slash-ui",
            serde_json::json!({
                "action": "rename-session",
                "sessionId": session_id,
                "title": title,
            }),
        );
    }
    tracing::info!("AI 概括会话名已确定: {}", title);
}

/// E4: 获取待处理消息队列
#[tauri::command]
pub(crate) async fn get_pending_messages(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<serde_json::Value>, String> {
    let queue = state.pending_messages.lock().await;
    Ok(queue
        .iter()
        .map(|msg| {
            serde_json::json!({
                "message": msg.message,
                "has_images": msg.images.is_some(),
                "model": msg.model,
            })
        })
        .collect())
}

/// E4: 清空待处理消息队列
#[tauri::command]
pub(crate) async fn clear_pending_messages(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<usize, String> {
    let mut queue = state.pending_messages.lock().await;
    let count = queue.len();
    queue.clear();
    Ok(count)
}

/// 获取对话历史
#[tauri::command]
pub(crate) async fn get_messages(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<ChatMessageData>, String> {
    let messages = state.current_messages.read().await;
    Ok(messages
        .iter()
        .map(|m| ChatMessageData {
            id: m.id.clone(),
            role: m.role.clone(),
            content: m.content.as_text(),
            tool_calls: m.tool_calls.as_ref().map(|tcs| {
                tcs.iter()
                    .map(|tc| ToolCallData {
                        id: tc.id.clone(),
                        name: tc.function.name.clone(),
                        arguments: tc.function.arguments.clone(),
                    })
                    .collect()
            }),
        })
        .collect())
}

/// 提交消息级反馈（#11）：`up` / `down` + 可选分类/备注。
///
/// 唯一写入路径是 `sinocode_core::message_feedback::submit`（→ 轨迹审计流）；
/// 反馈**不进模型历史、不触发新一轮推理**，因此这里只写审计流并回执，
/// 不回写 `current_messages`。会话侧 `SessionData.message_feedback` 由
/// `SessionStore::save_data` 在保存时按 `message_id` 派生最新结论。
#[tauri::command]
pub(crate) async fn submit_message_feedback(
    state: tauri::State<'_, Arc<AppState>>,
    message_id: String,
    rating: String,
    category: Option<String>,
    note: Option<String>,
) -> Result<serde_json::Value, String> {
    let session_id = state
        .current_session_id
        .read()
        .await
        .clone()
        .ok_or_else(|| "当前没有活动会话，无法提交反馈".to_string())?;
    let fb = sinocode_core::message_feedback::submit(
        &session_id,
        &message_id,
        &rating,
        category.as_deref(),
        note.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "sessionId": fb.session_id,
        "messageId": fb.message_id,
        "rating": fb.rating.as_str(),
        "category": fb.category,
        "note": fb.note,
    }))
}

/// 用户实际打出的斜杠命令名（去掉 `/`、参数与大小写）。
///
/// 只在「同一个枚举值对应多个名字、而它们的 GUI 行为不同」时分叉用：
/// `/status` 本地读状态、`/progress` 展开成进度仪表盘提示词，两者都解析成
/// `SlashCommand::Progress`，光看枚举分不开。
fn slash_local_name(message: &str) -> String {
    message
        .trim_start()
        .strip_prefix('/')
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("")
        .to_lowercase()
}

/// 取出 E4 队列中的下一条消息并通知前端发起新一轮。
///
/// 返回是否派发了一条消息。调用点：Agent 正常收尾、以及用户中断后
/// （中断会跳过 spawn 任务尾部的队列处理，若不主动派发，队列会永久滞留）。
/// 渠道任务进度回发：达到迭代间隔阈值时，把当前进度（迭代次数、工具调用次数、
/// TODO 进度）回发到消息渠道（ClawBot 走 iLink reply）。
///
/// 返回值：`Some(new_watermark)` 表示本次回发了，调用方应把水位更新为该值；
/// `None` 表示未达间隔，调用方保留旧水位继续累积。
///
/// 水位推进规则：保持固定节奏——只推进到「不超过当前迭代、且是 interval 整数倍」
/// 的最大值，避免连续多次命中造成刷屏。
///
/// `todo_snapshot` 为 (completed, total, current_index, in_progress)；None 表示
/// 当前任务没有 TODO 清单，报告中省略该行。
async fn maybe_send_channel_progress(
    current_iteration: usize,
    last_reported_iteration: usize,
    interval: usize,
    tool_call_count: usize,
    todo_snapshot: Option<(usize, usize, usize, usize)>,
) -> Option<usize> {
    if interval == 0 {
        return None;
    }
    let elapsed = current_iteration.saturating_sub(last_reported_iteration);
    if elapsed < interval {
        return None;
    }
    // 推进到「不超过 current_iteration 的 interval 整数倍」，保持固定节奏。
    let new_watermark = current_iteration - (current_iteration % interval);
    let _ = new_watermark; // 判定后实际报告内容仍用 current_iteration（最新值）

    let mut report = String::new();
    report.push_str("⏳ 任务执行中…\n");
    report.push_str(&format!("· 迭代：第 {} 次\n", current_iteration));
    report.push_str(&format!("· 工具调用：累计 {} 次", tool_call_count));
    if let Some((completed, total, current_index, in_progress)) = todo_snapshot {
        if total > 0 {
            report.push_str(&format!(
                "\n· TODO 进度：{} / {}（进行中 {}）",
                current_index.max(completed),
                total,
                in_progress
            ));
        }
    }
    crate::channel_connectors::notify_clawbot_outbound(&report).await;
    Some(new_watermark)
}

async fn emit_next_queued_message(
    app_handle: &tauri::AppHandle,
    queue: &Arc<tokio::sync::Mutex<std::collections::VecDeque<QueuedMessage>>>,
) -> bool {
    let mut q = queue.lock().await;
    let Some(next_msg) = q.pop_front() else {
        return false;
    };
    let remaining = q.len();
    drop(q);

    tracing::info!(
        "处理排队消息（剩余 {} 条）：{}",
        remaining,
        next_msg.message
    );
    let _ = app_handle.emit(
        "process-queued-message",
        serde_json::json!({
            "message": next_msg.message,
            "images": next_msg.images,
            "model": next_msg.model,
            "queue_remaining": remaining
        }),
    );
    true
}

/// 把中断前 Agent 尚未消费的用户插话按入队顺序补进会话历史。
///
/// 只取 `UserMessage` 来源：系统通知/工具建议/手动压缩各有独立语义，
/// 留给后续运行处理，不能伪装成用户发言。
///
/// 同时补齐事件流（与正常消费路径 `inject_soft_interrupts` 一致）：
/// 插话气泡靠事件流在会话重载时重建，只写 messages 会导致重开会话后
/// 气泡消失、模型却已看到这些指令。
async fn preserve_unconsumed_steers(
    session_id: &str,
    current_messages: &Arc<RwLock<Vec<ModelChatMessage>>>,
    current_events: &Arc<RwLock<Vec<AgentStreamEvent>>>,
) -> usize {
    if session_id.is_empty() {
        return 0;
    }
    let pending = sinocode_core::soft_interrupt::take_source_soft_interrupt(
        session_id,
        sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
    );
    if pending.is_empty() {
        return 0;
    }
    let mut msgs = current_messages.write().await;
    let mut events = current_events.write().await;
    for steer in &pending {
        msgs.push(ModelChatMessage::user(&steer.content));
        // 只写入快照、不回推前端：前端插话时已乐观渲染气泡，
        // 再 emit 会造成重复。
        events.push(AgentStreamEvent::User {
            content: steer.content.clone(),
            images: Vec::new(),
            created_at: Some(chrono::Utc::now()),
        });
    }
    drop(events);
    drop(msgs);
    // 已写入消息/事件快照（随后由调用方保存会话）：从 in-flight 结算掉，
    // 否则重启恢复时会把同一条插话再注入一次。
    sinocode_core::soft_interrupt::settle_taken(session_id, &pending, &[]);
    pending.len()
}

/// 停止当前推理
#[tauri::command]
pub(crate) async fn stop_inference(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    tracing::info!(
        "收到停止推理请求，会话: {}",
        state
            .current_session_id
            .read()
            .await
            .clone()
            .unwrap_or_default()
    );
    // 先取出句柄并释放锁，避免嵌套锁获取导致死锁
    let handle_to_abort = {
        let mut handle_guard = state.agent_handle.write().await;
        handle_guard.take()
    };

    if let Some(handle) = handle_to_abort {
        // 句柄自然完成后不会清空：只看 is_some() 会把已结束的任务当成还在跑，
        // 伪造中断事件、把会话状态覆写为 Completed 并误触发排队消息。
        if handle.inner().is_finished() {
            return Ok(());
        }
        // 读取当前 session_id，用于发送 done 事件
        let session_id = state
            .current_session_id
            .read()
            .await
            .clone()
            .unwrap_or_default();

        // 先触发取消令牌：让 WaitingApproval 的 tokio::select! 优雅退出
        // 若 agent 正阻塞在 approval_rx.recv().await，token.cancel() 会立即唤醒
        let cancel_token = { state.cancel_token.write().await.take() };
        if let Some(token) = &cancel_token {
            token.cancel();
        }

        // 再 abort tokio task，取消整个 agent_run + event_consume
        // abort 作为兜底：若 agent 不在 WaitingApproval（如推理中），仍需 abort 强制取消
        handle.abort();

        // 清除审批通道（避免泄漏；此时 Agent task 已被取消，不会再使用）
        *state.approval_tx.write().await = None;
        // 清除 ask_user 用户输入通道（避免泄漏）
        *state.user_input_tx.write().await = None;
        state.feishu_bridge.set_user_input_tx(None).await;
        state.qq_bridge.set_user_input_tx(None).await;
        crate::channel_connectors::manager()
            .set_user_input_tx(None)
            .await;

        // v1.0.434：中断提示精简为**一行**。
        //
        // 此前这里会拼一段结构化「进度报告」：任务步骤 ✅/⬜ 列表、工具调用次数、
        // 「中断原因」「执行情况」「您可以在新对话中继续执行剩余任务」……
        // 这些都是**编造出来的收尾文案**：
        // - 步骤进度在任务步骤条里已经实时展示过，中断后再复述一遍纯属重复；
        // - 工具调用次数对「接下来做什么」没有决策价值；
        // - 「请在新对话继续」是未经请求的指导 —— 主流 harness
        //   （Claude Code / Codex / Aider）中断时只做一件事：停下 + 一行提示。
        //
        // 仍需保留 `<interrupt-start>` 标记（不能整段删掉）：前端
        // chatTransformers 靠它把本轮判定为「中断」而非「正常完成」——
        // 否则 done 事件会补一个 `<summary-start>` 标记，把中断轮误判为已完成，
        // 并且已流式输出的正文会被覆盖。进度信息由 interrupt_reason + 前端横幅承担。
        let summary = "<interrupt-start>\n用户已主动终止\n</interrupt-end>".to_string();

        // 追加到事件流，确保会话持久化后重载仍能看到中断总结
        state
            .current_events
            .write()
            .await
            .push(AgentStreamEvent::InferenceComplete {
                content: summary.clone(),
                has_tool_calls: false,
                prompt_tokens: None,
                completion_tokens: None,
                cache_read_tokens: None,
                cache_creation_tokens: None,
                cost_usd: None,
                context_usage_ratio: None,
                context_capacity: None,
                model_name: None,
                created_at: None,
            });

        // 先回填「被中止这一轮」已产生的工具调用与结果，再保存快照。
        // 此前直接保存 state.current_messages（本轮开始前的旧历史），
        // 用户点停止后再发"继续"时模型看不到刚做过什么。
        crate::persistence::restore_history_from_mirror(
            &state.current_messages,
            &state.agent_messages_mirror,
        )
        .await;

        // 中断只结束当前正在运行的一轮：abort 前已入队、但尚未被 Agent 在
        // 安全点消费的“插话”（soft_interrupt::UserMessage）不能随之丢失。
        // 前端在插话时已乐观渲染用户气泡，这里按入队顺序补进会话历史并随
        // 下面的快照落盘，保证当前界面与重开会话后看到的历史一致，下一轮
        // 模型也能读到这些指令。
        let preserved =
            preserve_unconsumed_steers(&session_id, &state.current_messages, &state.current_events)
                .await;
        if preserved > 0 {
            tracing::info!("停止推理：{} 条未消费的插话已写入会话历史", preserved);
        }

        // 保存已产生的会话快照：abort 后最终保存逻辑不会执行，
        // 这里主动保存一次，避免用户中断时已产生的消息/工具事件丢失
        if !session_id.is_empty() {
            let iter = *state.current_iteration_count.read().await;
            let decisions = state.current_tool_call_decisions.read().await.clone();
            persist_session_snapshot(
                state.session_store.clone(),
                &session_id,
                state.current_messages.clone(),
                state.current_events.clone(),
                // 被 abort 的 spawn 任务不会再写 Completed；沿用 Running 会让手工中断的
                // 会话在磁盘上永久停在 running，前端据此拒绝分支。终止原因已由
                // interrupt_reason 表达，状态用 Completed。
                sinocode_core::session::SessionStatus::Completed,
                Some("用户手工中断".to_string()),
                Some(state.context_snapshot.clone()),
                iter,
                decisions,
                None,
                sinocode_core::session_store::SessionGoalState::from_runtime(
                    state.goal_condition.read().await.as_ref(),
                    *state.goal_restore_suppressed.read().await,
                ),
                // v1.0.438：记录项目归属，供对话历史隔离
                Some(sinocode_core::session_store::normalize_project_root(
                    &get_project_root(&state).await,
                )),
            )
            .await;
        }

        // 向前端发送中断总结事件（前端渲染为结构化总结）
        let summary_event = AgentEventData {
            event_type: "inference_complete".to_string(),
            session_id: session_id.clone(),
            data: serde_json::json!({ "content": summary, "has_tool_calls": false }),
        };
        if let Err(e) = app_handle.emit("agent-event", &summary_event) {
            tracing::warn!("发送中断总结事件到前端失败: {}", e);
        }

        // 向前端发送 done 事件，让 UI 停止转圈
        // 关键：abort 后 tokio::join! 之后的代码（result_rx.await、会话保存、done/error 事件）
        // 全部不会执行，event_consume 也不会发送残余事件。
        // 因此必须显式发送 done 事件到前端，否则前端永远收不到 done/error 事件。
        // 使用 done 而非 error：取消是用户主动行为，不应显示为错误消息。
        // done 事件在 useAgent 中会 setIsRunning(false)，在 appendEvents 中仅 flushStreaming 不生成显示项。
        let event_data = AgentEventData {
            event_type: "done".to_string(),
            session_id,
            data: serde_json::json!({ "message": "任务已取消" }),
        };
        if let Err(e) = app_handle.emit("agent-event", &event_data) {
            tracing::warn!("发送取消事件到前端失败: {}", e);
        }

        // 中断只结束当前正在运行的一轮：E4 队列里尚未派发的消息继续按序处理。
        // spawn 任务被 abort 后其尾部的队列检查不会执行，这里补上，避免滞留。
        emit_next_queued_message(&app_handle, &state.pending_messages).await;

        tracing::info!("用户中断 Agent 推理，已发送 done 事件到前端");
        Ok(())
    } else {
        Err("当前没有正在运行的推理任务".to_string())
    }
}

/// 记录当前会话被中断的原因（前端在检测到本轮任务超时/无响应时调用，
/// 以便重开应用后仍能恢复显示中断提示）。用户主动停止已由 stop_inference 直接持久化。
#[tauri::command]
pub(crate) async fn set_session_interrupt(
    state: tauri::State<'_, Arc<AppState>>,
    reason: String,
) -> Result<(), String> {
    let session_id = state
        .current_session_id
        .read()
        .await
        .clone()
        .unwrap_or_default();
    if session_id.is_empty() {
        return Ok(());
    }
    let session_store = state.session_store.clone();
    match session_store.load(&session_id).await {
        Ok(mut data) => {
            data.interrupt_reason = Some(reason);
            if let Err(e) = session_store.save_data(&data).await {
                tracing::warn!("保存中断原因失败: {}", e);
            }
            Ok(())
        }
        Err(e) => Err(format!("加载会话失败: {}", e)),
    }
}

/// 子代理信息（前端展示用）
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubagentInfoDto {
    id: String,
    name: String,
    agent_type: String,
    status: String,
    started_at: String,
    elapsed_secs: u64,
}

/// GUI 与 core 共用的子代理并发度解析（v1.0.670）。
///
/// 抽成函数而非内联，是为了让回归测试能直接对照
/// `sinocode_core::subagent::resolve_parallel_concurrency`：此前这里手抄的
/// Fast1 / Normal3 / High|Ultra4 表与 core 的 Normal4 / High8 / Ultra12 脱节，
/// 并且每轮 `send_message` 都会拿它覆盖**共享** SubagentManager 的 AtomicUsize。
pub(crate) fn resolve_effort_concurrency(level: &sinocode_models::effort::EffortLevel) -> usize {
    sinocode_core::subagent::resolve_parallel_concurrency(
        level.clone(),
        Some(sinocode_core::perf::current_tier()),
    )
}

/// 列出当前活跃的子代理
#[tauri::command]
pub(crate) async fn list_subagents(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SubagentInfoDto>, String> {
    // 先 clone Arc 释放读锁，避免跨 list_active().await 持有外层锁
    let mgr = {
        let mgr_guard = state.subagent_manager.read().await;
        mgr_guard.as_ref().map(|m| m.clone())
    };
    if let Some(mgr) = mgr {
        let infos = mgr.list_active().await;
        let now = chrono::Utc::now();
        Ok(infos
            .into_iter()
            .map(|info| SubagentInfoDto {
                id: info.id,
                name: info.name,
                agent_type: format!("{:?}", info.agent_type).to_lowercase(),
                status: format!("{:?}", info.status).to_lowercase(),
                started_at: info.started_at.to_rfc3339(),
                elapsed_secs: (now - info.started_at).num_seconds().max(0) as u64,
            })
            .collect())
    } else {
        Ok(vec![])
    }
}

/// 取消指定子代理
#[tauri::command]
pub(crate) async fn cancel_subagent(
    id: String,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    // 先 clone Arc 释放读锁，避免跨 cancel().await 持有外层锁（cancel 内部获取 active_agents 写锁）
    let mgr = {
        let mgr_guard = state.subagent_manager.read().await;
        mgr_guard
            .as_ref()
            .map(|m| m.clone())
            .ok_or_else(|| "子代理管理器未初始化".to_string())?
    };
    mgr.cancel(&id).await.map_err(|e| e.to_string())
}

/// 健康检查返回结构
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct HealthCheckResult {
    pub(crate) connected: bool,
    /// 失败时的错误信息（连接成功时为 None）
    pub(crate) error: Option<String>,
    /// 使用的 provider 名称
    pub(crate) provider: Option<String>,
    /// 使用的模型名称
    pub(crate) model: Option<String>,
}

/// 引擎归一 B1：GUI 一次性文本调用的统一直连口。
///
/// 这些调用（health_check / optimize_prompt / legacy chat / inline / recap 等）
/// 历史上直接 `provider.chat` 或 `router.route_and_chat`，完全绕过 PrepareRequest
/// Gate deny/modify。按用户决策 2「纳入」，全部收敛到 core 的
/// `gated_lightweight_chat`（复用同一套 hook 判定 + ModelRouter failover），
/// 但不跑工具循环、不落会话历史。连通性探测属于运维探针，仍由前端自行
/// 直连（避免被策略钩子误拦导致「模型其实可用却显示未连接」），不调本函数。
pub(crate) async fn gated_gui_chat(
    state: Arc<AppState>,
    request: ChatRequest,
) -> Result<sinocode_models::types::ChatResponse, String> {
    let router = state.router.read().await;
    if router.provider_count() == 0 {
        return Err("未配置任何模型提供商".to_string());
    }
    let hook_manager = state.plugin_runtime.read().await.hook_manager().clone();
    let session_id = state.current_session_id.read().await.clone();
    sinocode_core::gated_lightweight_chat(
        &router,
        Some(&hook_manager),
        session_id.as_deref(),
        request,
    )
    .await
    .map_err(|e| e.to_string())
}

/// 连接健康检查
///
/// 尝试使用 provider 发送一个最小请求，验证 API 连接是否可用。
/// 当传入 model 参数时，遍历所有已注册提供商找到支持该模型的提供商进行检测；
/// 否则使用当前默认 provider 检测。
/// 注意：健康检查会消耗少量 API token。
#[tauri::command]
pub(crate) async fn health_check(
    state: tauri::State<'_, Arc<AppState>>,
    model: Option<String>,
) -> Result<HealthCheckResult, String> {
    let state_arc = (*state).clone();
    health_check_impl(state_arc, model).await
}

/// `health_check` 的内部实现（供非 Tauri 命令上下文调用，如 `/doctor` 斜杠命令）。
pub(crate) async fn health_check_impl(
    state: Arc<AppState>,
    model: Option<String>,
) -> Result<HealthCheckResult, String> {
    let config = state.config.read().await;
    let provider_name = config.general.default_provider.clone();
    drop(config);

    if provider_name.is_empty() {
        return Ok(HealthCheckResult {
            connected: false,
            error: Some("未配置默认模型提供商".to_string()),
            provider: None,
            model: None,
        });
    }

    // 根据模型名查找正确的提供商（与 send_message 的路由判定共用同一套解析，
    // 含 `provider/model` 前缀形式——聊天框保存的选中值带提供商前缀）。
    // resolve_provider_for_model 返回 (provider, 裸模型名)：前缀形式会剥掉
    // provider/ 前缀。请求必须用裸模型名发给 API，带前缀的形式 API 不认
    // （openai.rs 不剥前缀），会导致健康检查误判为「未连接」。
    let (provider, resolved_model) = if let Some(model_name) = &model {
        let router = state.router.read().await;
        let resolved = router.resolve_provider_for_model(model_name);
        let found = resolved
            .as_ref()
            .and_then(|(name, _)| router.get_provider(name).cloned());
        if found.is_none() {
            tracing::warn!(
                "健康检查: 模型 '{}' 未匹配到任何提供商，使用默认提供商",
                model_name
            );
        }
        let bare = resolved.map(|(_, bare)| bare);
        (
            found.or_else(|| {
                router
                    .default_provider_name()
                    .and_then(|n| router.get_provider(n).cloned())
            }),
            bare,
        )
    } else {
        (state.get_default_provider().await, None)
    };

    match provider {
        Some(provider) => {
            let cfg = provider.config();
            let default_model = cfg.default_model.clone();
            let available_models = cfg.available_models.clone();

            // R20-BUG-002: 健康检查使用的模型：
            // 1. 优先使用前端传入的 model（用户在 ChatPanel 切换的模型）
            // 2. 其次 default_model，但如果它不在 available_models 中
            //    （且 available_models 非空），则使用 available_models 的第一个模型
            //
            // 注：resolved_model 为路由解析出的裸模型名（剥掉 provider/ 前缀），
            // 优先于原始 model，确保发给 API 的模型名合法。
            let model = if let Some(m) = resolved_model {
                m
            } else if model.is_some() {
                // 传入模型未匹配到任何提供商，回退到默认提供商的默认模型，
                // 避免把带前缀的值直接发给 API
                default_model
            } else if !available_models.is_empty() && !available_models.contains(&default_model) {
                tracing::warn!(
                    "健康检查: default_model '{}' 不在 available_models {:?} 中，改用 '{}'",
                    default_model,
                    available_models,
                    available_models[0]
                );
                available_models[0].clone()
            } else {
                default_model
            };
            // `model: null` 的探活（应用启动、配置变更时状态栏走这条）拿的是 default_model
            // 原值，它可能仍是设置页保存的 `provider/model` 选中值形态。API 只认裸名，
            // 口径与 optimize_prompt 一致，交给路由做前缀归一化。
            let model = {
                let router = state.router.read().await;
                router.api_model_name(&model)
            };

            let request = ChatRequest::new(&model, vec![ModelChatMessage::user("ping")])
                // R21-FIX-003: health_check 使用 max_tokens=1 可能导致某些 OpenAI 兼容提供商
                // （如 minimax-m2.5、GLM-5-Base 等）拒绝请求或返回异常，
                // 因为它们对极小 max_tokens 有限制或存在 bug。
                // 改为 10，与 provider_doctor.rs 中的测试一致，确保兼容性。
                .with_max_tokens(10);
            // B5 全量复查：连通性探测属于运维探针，**不**过 PrepareRequest
            // Gate——否则任何 deny 型策略钩子都会让「模型其实可用」误报为
            // 「未连接」（与 config.rs test_connection 的刻意直连同口径）。
            // 保持只探测这个 provider 的语义（gated_direct_chat 不做 failover）。
            let session_id = state.current_session_id.read().await.clone();
            match sinocode_core::gated_direct_chat(&provider, None, session_id.as_deref(), request)
                .await
            {
                Ok(resp) => {
                    // R21-FIX-003: 判断"连接是否可用"应以是否成功拿到合法的模型响应为准，
                    // 而不是要求返回的正文非空。推理类模型在 max_tokens 较小（如 ping）
                    // 时会优先把预算用于思考、正文可能为空；
                    // 只要 API 正常返回且至少含一个 choice，就说明连接是通的，
                    // 否则会出现"模型连接正常却显示未连接"的误报。
                    let has_choice = !resp.choices.is_empty();
                    if has_choice {
                        Ok(HealthCheckResult {
                            connected: true,
                            error: None,
                            provider: Some(provider_name),
                            model: Some(model),
                        })
                    } else {
                        tracing::warn!(
                            "健康检查返回了空 choices (provider={}, model={})",
                            provider_name,
                            model
                        );
                        Ok(HealthCheckResult {
                            connected: false,
                            error: Some("提供商未返回任何候选响应".to_string()),
                            provider: Some(provider_name),
                            model: Some(model),
                        })
                    }
                }
                Err(e) => {
                    let err_str = e.to_string();
                    tracing::warn!(
                        "健康检查失败 (provider={}, model={}): {}",
                        provider_name,
                        model,
                        err_str
                    );
                    Ok(HealthCheckResult {
                        connected: false,
                        error: Some(err_str),
                        provider: Some(provider_name),
                        model: Some(model),
                    })
                }
            }
        }
        None => {
            tracing::warn!("健康检查无法获取默认 provider: {}", provider_name);
            Ok(HealthCheckResult {
                connected: false,
                error: Some(format!("无法获取提供商 '{}'，请检查配置", provider_name)),
                provider: Some(provider_name),
                model: None,
            })
        }
    }
}

/// 优化用户输入的提示词：调用默认 provider，让 LLM 重写为更清晰、具体、有效的提示词
#[tauri::command]
pub(crate) async fn optimize_prompt(
    state: tauri::State<'_, Arc<AppState>>,
    input: String,
) -> Result<String, String> {
    if input.trim().is_empty() {
        return Err("输入为空，无法优化".to_string());
    }

    let provider = state
        .get_default_provider()
        .await
        .ok_or_else(|| "无法获取默认模型提供商，请检查配置".to_string())?;

    let cfg = provider.config();
    let selected_model =
        if !cfg.available_models.is_empty() && !cfg.available_models.contains(&cfg.default_model) {
            cfg.available_models[0].clone()
        } else {
            cfg.default_model.clone()
        };
    // 发给 API 必须是裸模型名：default_model 存的是设置页/聊天框的选中值，形如
    // `provider/model`，而 openai 兼容 transport 不剥前缀，带前缀直发会被网关判成
    // 未知模型（404）。口径与健康检查一致，都走路由的前缀归一化。
    let model = {
        let router = state.router.read().await;
        router.api_model_name(&selected_model)
    };

    let system_prompt = "你是提示词工程专家，把用户的原始提示词改写为更清晰、具体、有效的版本。\
要求：\n\
1. 保持原意与范围，不扩大或缩小核心诉求\n\
2. 补充必要的上下文、约束、角色与输出格式，明确该做与不该做\n\
3. 用分点、步骤、Markdown 标题等结构化表达；复杂任务拆为有序步骤\n\
4. 明确可验证的成功标准与边界情况处理\n\
5. 删除冗余措辞与客套话，简洁但信息完整\n\
6. 只输出优化后的提示词，不加解释、前后缀或包裹符号（如代码块标记）\n\
7. 使用与原文相同的语言";

    let request = ChatRequest::new(
        &model,
        vec![
            ModelChatMessage::system(system_prompt),
            ModelChatMessage::user(&input),
        ],
    );

    // 引擎归一 B1：走统一直连口，补 PrepareRequest Gate deny/modify + failover。
    match gated_gui_chat((*state).clone(), request).await {
        Ok(response) => {
            let optimized = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default();
            if optimized.trim().is_empty() {
                Err("模型返回空结果".to_string())
            } else {
                Ok(optimized)
            }
        }
        Err(e) => Err(format!("优化提示词失败: {}", e)),
    }
}

/// 发送消息给 AI - 使用实际模型路由（兼容旧前端接口）
#[tauri::command]
pub(crate) async fn chat(
    state: tauri::State<'_, Arc<AppState>>,
    request: FrontendChatRequest,
) -> Result<ChatResponse, String> {
    let router = state.router.read().await;

    if router.provider_count() == 0 {
        return Ok(ChatResponse {
            reply: "[提示] 未配置任何模型提供商，请在配置文件中添加 API Key。".to_string(),
            model: "none".to_string(),
            tokens_used: 0,
        });
    }

    let model = request.model.unwrap_or_else(|| "default".to_string());
    let chat_request = ChatRequest::new(&model, vec![ModelChatMessage::user(&request.message)]);

    // 引擎归一 B1：兼容旧前端接口也纳入 Gate 管控 + failover。
    match gated_gui_chat((*state).clone(), chat_request).await {
        Ok(response) => {
            let reply = response
                .choices
                .first()
                .map(|c| c.message.content.as_text())
                .unwrap_or_default();
            Ok(ChatResponse {
                reply,
                model: response.model,
                tokens_used: response.usage.total_tokens,
            })
        }
        Err(e) => Ok(ChatResponse {
            reply: format!("[模型调用失败] {}", e),
            model,
            tokens_used: 0,
        }),
    }
}

#[cfg(test)]
mod stop_preserve_tests {
    use super::*;
    use sinocode_core::soft_interrupt::{self, SoftInterruptSource};

    /// 提前改名的触发边界：只有「第一次迭代结束」（current == 1）命中，
    /// 后续迭代与其它事件都不应重复触发。
    #[test]
    fn first_iteration_boundary_matches_only_first() {
        assert!(is_first_iteration_boundary(
            &AgentStreamEvent::IterationProgress {
                current: 1,
                max: 10
            }
        ));
        assert!(!is_first_iteration_boundary(
            &AgentStreamEvent::IterationProgress {
                current: 2,
                max: 10
            }
        ));
        assert!(!is_first_iteration_boundary(
            &AgentStreamEvent::InferenceStart {
                model_name: None,
                iteration: 1,
                created_at: None,
            }
        ));
    }

    /// 中断时只把未消费的用户插话补进历史；其他来源留在队列中，
    /// 且不会重复写入已消费的消息。
    #[tokio::test]
    async fn stop_preserves_unconsumed_user_steers_only() {
        let dir =
            std::env::temp_dir().join(format!("sinocode-gui-stop-preserve-{}", std::process::id()));
        std::env::set_var("SINOCODE_SOFT_INTERRUPT_DIR", &dir);
        let sid = "gui_stop_preserve_test";
        soft_interrupt::clear_session(sid);

        for (content, source) in [
            ("补充一", SoftInterruptSource::UserMessage),
            ("补充二", SoftInterruptSource::UserMessage),
            ("系统通知", SoftInterruptSource::SystemNotification),
        ] {
            soft_interrupt::queue_soft_interrupt(sid, content.to_string(), false, source);
        }

        let messages: Arc<RwLock<Vec<ModelChatMessage>>> = Arc::new(RwLock::new(Vec::new()));
        let events: Arc<RwLock<Vec<AgentStreamEvent>>> = Arc::new(RwLock::new(Vec::new()));
        let preserved = preserve_unconsumed_steers(sid, &messages, &events).await;

        assert_eq!(preserved, 2);
        let msgs = messages.read().await;
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].content.as_text(), "补充一");
        assert_eq!(msgs[1].content.as_text(), "补充二");
        drop(msgs);
        let evs = events.read().await;
        assert_eq!(evs.len(), 2, "插话需同时进入事件流，重载会话才可见");
        assert!(matches!(
            &evs[0],
            AgentStreamEvent::User { content, .. } if content == "补充一"
        ));
        drop(evs);
        assert_eq!(
            soft_interrupt::pending_count(sid),
            1,
            "非用户来源应留在队列"
        );

        soft_interrupt::clear_session(sid);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod dsh_command_tests {
    use super::*;

    /// 路由判定：dsh 文本（裸 / 带斜杠 / 大小写混写）必须被 handle_dsh_command
    /// 认领（Some → slash_handled 路径，不触网不调模型）；普通聊天与句中提及
    /// dsh 的文本必须放行（None → 继续普通聊天/斜杠流程）。
    /// 这里只测解析路由（handle_dsh_command 的第一行同一函数），不构造
    /// AppState/AppHandle——Usage/Unsupported 分支不触网，Add 分支的落盘与
    /// 热加载由共享层测试 + 下方源码契约测试覆盖。
    #[test]
    fn dsh_inputs_route_to_local_handling_and_chat_passes_through() {
        for input in [
            "dsh plugin --profile web add github:alchaincyf/huashu-design",
            "dsh plugin add ds-harness-remote",
            "/dsh plugin add x",
            "/DSH Plugin --profile=web ADD github:a/b",
            "dsh plugin",
            "dsh plugin add",
            "dsh plugin remove x",
        ] {
            assert!(
                sinocode_plugins::parse_dsh_command(input).is_some(),
                "{input:?} 应走 slash_handled 本地处理路径"
            );
        }
        for input in [
            "你好，帮我修个 bug",
            "请帮我运行 dsh plugin add x",
            "dsh 是什么工具？",
            "/cost",
            "",
        ] {
            assert!(
                sinocode_plugins::parse_dsh_command(input).is_none(),
                "{input:?} 不应被 dsh 拦截，必须继续普通流程"
            );
        }
    }

    /// Usage / MissingSource 分支的回显文案：给出完整用法与 profile 说明。
    #[test]
    fn usage_text_covers_syntax_and_profile_note() {
        let text = dsh_usage_text();
        assert!(text.contains("dsh plugin [--profile <name>] add <source>"));
        assert!(text.contains("github:"));
        assert!(text.contains("--profile 会被忽略"));
        assert!(text.contains("user 作用域"));
    }

    /// Unsupported 分支：保留原子命令名并指到 /plugin 对应功能，不假装支持。
    #[test]
    fn unsupported_text_points_to_plugin_commands() {
        let remove = dsh_unsupported_text("remove");
        assert!(remove.contains("remove"));
        assert!(remove.contains("/plugins"));
        let list = dsh_unsupported_text("list");
        assert!(list.contains("/plugin list"));
        let other = dsh_unsupported_text("frobnicate");
        assert!(other.contains("frobnicate"));
        assert!(other.contains("/plugin"));
    }

    /// 接线契约（跟随 slash.rs 的 plugin_install_impls_keep_hot_reload 模式）：
    /// send_message_impl 必须在 SlashCommand::parse 之前调用 handle_dsh_command
    /// 并 return slash_handled；Add 分支必须走 install_dsh_source →
    /// reload_plugin_runtime → refresh-plugins 的完整安装后链路，缺一装完不可用。
    #[test]
    fn send_message_impl_wires_dsh_before_slash_parse_with_hot_reload() {
        let src = include_str!("chat.rs");
        let handler = src
            .split("async fn handle_dsh_command")
            .nth(1)
            .expect("handle_dsh_command 不见了");
        let handler_body = handler.split("\n#[tauri::command]").next().unwrap();
        assert!(
            handler_body.contains("install_dsh_source(&source, \"user\""),
            "Add 分支必须安装到 user 作用域"
        );
        assert!(
            handler_body.contains("reload_plugin_runtime"),
            "Add 分支丢了热加载：装完技能不可用"
        );
        assert!(
            handler_body.contains("\"refresh-plugins\""),
            "Add 分支丢了前端插件列表刷新事件"
        );
        assert!(
            handler_body.contains("SinoCode 无 DSH profile 概念"),
            "profile 被忽略时必须向用户说明"
        );
        let impl_body = src
            .split("async fn send_message_impl")
            .nth(1)
            .expect("send_message_impl 不见了");
        let dsh_pos = impl_body
            .find("handle_dsh_command(&state, &app_handle, &session_id, &message)")
            .expect("send_message_impl 未接线 dsh 拦截");
        let slash_pos = impl_body
            .find("SlashCommand::parse(&message)")
            .expect("SlashCommand::parse 不见了");
        assert!(
            dsh_pos < slash_pos,
            "dsh 拦截必须在 SlashCommand::parse 之前，否则 /dsh 会被斜杠流程吞掉"
        );
        let between = &impl_body[dsh_pos..slash_pos];
        assert!(
            between.contains("return Ok(slash_handled(&session_id))"),
            "dsh 命中后必须 return slash_handled，绝不落到模型推理"
        );
    }
}

#[cfg(test)]
mod project_root_drift_tests {
    /// 跨窗口串根回归（2026-12-18 实测）：`send_message` 的装配段必须用本窗口根
    /// （`state.project_root` → `state::window_working_root`），绝不能读
    /// `config.general.project_root`。后者是跨进程共享的持久化字段：另一个窗口
    /// 打开项目会把它写盘，本窗口 ConfigWatcher 热重载后下一轮就会把执行器工作
    /// 目录、agent 项目根连同 `state.project_root` 一起换成别人的项目。
    #[test]
    fn send_message_impl_derives_working_root_from_window_state() {
        let src = include_str!("chat.rs");
        let body = src
            .split("async fn send_message_impl")
            .nth(1)
            .expect("send_message_impl 不见了")
            // 只取函数体：测试模块里的断言文本会自指本检查
            .split("\n#[cfg(test)]")
            .next()
            .unwrap();
        // 注释里本来就要点名共享字段（解释为什么不能用），先剔除整行注释
        let code = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        // 空白归一：rustfmt 会把字段访问链折行，逐行匹配会静默失效
        let flat = code.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            !flat.contains(".general .project_root"),
            "send_message 装配段不得读 config.general.project_root：它是跨进程共享值，\
             会把本窗口工作根换成别的窗口的项目（2026-12-18 串根事故）"
        );
        assert!(
            flat.contains("window_working_root(")
                && flat.contains("state.project_root.read().await"),
            "工作根必须由本窗口 state.project_root 经 state::window_working_root 派生"
        );
        assert!(
            !flat.contains("state.project_root.write()"),
            "装配期不得回写 state.project_root：本窗口的根只由 set_config 写入"
        );
    }
}

#[cfg(test)]
mod subagent_effort_tests {
    use super::*;
    use sinocode_models::effort::EffortLevel;

    /// v1.0.670 回归：GUI 不能再用自抄的并发表。
    ///
    /// 2026-12-19 10:40 会话实证：回执「已派出 4 个子代理」之后，同一批次再派一个
    /// 却报「并发上限 3 个」——旧表把 Normal 写成 3，与 core 的
    /// `resolve_parallel_concurrency`（Normal4 / High8 / Ultra12）以及提示词里
    /// 「default 4, up to 8/12」的承诺都不一致，且每轮重建 AgentLoop 都重新覆盖
    /// 共享 AtomicUsize。这里断言两者逐档相等，杜绝再次漂移。
    #[test]
    fn gui_effort_concurrency_matches_core_policy() {
        for level in [
            EffortLevel::Fast,
            EffortLevel::Normal,
            EffortLevel::High,
            EffortLevel::Ultra,
        ] {
            assert_eq!(
                resolve_effort_concurrency(&level),
                sinocode_core::subagent::resolve_parallel_concurrency(
                    level.clone(),
                    Some(sinocode_core::perf::current_tier())
                ),
                "GUI 并发解析必须与 core 策略一致（{:?}）",
                level
            );
        }
        assert_eq!(resolve_effort_concurrency(&EffortLevel::Normal), 4);
        assert_eq!(resolve_effort_concurrency(&EffortLevel::Fast), 1);
    }
}
