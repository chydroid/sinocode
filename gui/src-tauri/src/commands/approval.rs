// =============================================================================
// Tauri Commands - 审批 / 用户输入
// =============================================================================

use std::sync::Arc;

use sinocode_core::agent::ApprovalDecision;
use tauri::Emitter;

use crate::AppState;

/// 提交审批决定
///
/// 当 Agent 遇到需要审批的操作时，前端通过此命令提交审批结果。
#[tauri::command]
pub(crate) async fn submit_approval(
    state: tauri::State<'_, Arc<AppState>>,
    approved: bool,
    reason: Option<String>,
    approve_all: Option<bool>,
    path_pattern: Option<String>,
) -> Result<(), String> {
    submit_approval_impl(&state, approved, reason, approve_all, path_pattern).await
}

/// `submit_approval` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn submit_approval_impl(
    state: &Arc<AppState>,
    approved: bool,
    reason: Option<String>,
    approve_all: Option<bool>,
    path_pattern: Option<String>,
) -> Result<(), String> {
    // 用读锁 clone Sender，立即释放锁，避免持锁跨 await 阻塞 stop_inference/send_message
    // clone 而非 take：保留 Sender 在 state 中，使同一会话内的后续审批仍可使用
    let tx = {
        let tx_guard = state.approval_tx.read().await;
        tx_guard.as_ref().cloned()
    };
    if let Some(tx) = tx {
        let decision = if approved {
            // v1.0.437：优先使用用户确认的路径模式（粒度更准）。
            // 用户在弹窗里输入了具体路径 → 只放行该路径，而非整个工具。
            if let Some(p) = path_pattern
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                ApprovalDecision::ApprovedWithPath { path_pattern: p }
            } else if approve_all.unwrap_or(false) {
                ApprovalDecision::ApprovedAll
            } else {
                ApprovalDecision::Approved
            }
        } else {
            ApprovalDecision::Rejected {
                reason: reason.unwrap_or_else(|| "用户拒绝操作".to_string()),
            }
        };
        tx.send(decision)
            .await
            .map_err(|e| format!("发送审批决定失败: {}", e))?;
        Ok(())
    } else {
        Err("当前没有等待审批的操作".to_string())
    }
}

/// 获取全量"始终允许"信任命令（跨所有项目）
///
/// 供安全/沙箱设置页的"已信任命令列表"展示。直接读取
/// `~/.sinocode/approval_rules.json`，涵盖设置页入口所在项目之外的历史信任项。
#[tauri::command]
pub(crate) async fn get_approval_rules(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<sinocode_sandbox::permission::PersistentApprovalRule>, String> {
    let rules = state
        .sandbox_guard
        .read()
        .await
        .permissions()
        .list_all_persistent_rules();
    Ok(rules)
}

/// 移除一条"始终允许"信任命令（跨所有项目），供设置页管理
#[tauri::command]
pub(crate) async fn remove_approval_rule(
    state: tauri::State<'_, Arc<AppState>>,
    pattern: String,
) -> Result<bool, String> {
    let mut guard = state.sandbox_guard.write().await;
    Ok(guard.permissions_mut().remove_persistent_rule_all(&pattern))
}

/// 提交 ask_user 用户回答
///
/// 当 Agent 调用 ask_user 工具暂停等待输入时，前端通过此命令提交用户回答，
/// Agent 收到后注入 user 消息并继续执行。
///
/// `answer` 支持标量字符串或结构化对象（携带 `submission_schema` 的提问，
/// 前端回填字段化对象，Agent 拿到结构化答案）。底层用户输入通道保持 `String`，
/// 对象以紧凑 JSON 序列化后注入，供模型解析。
#[tauri::command]
pub(crate) async fn submit_user_input(
    state: tauri::State<'_, Arc<AppState>>,
    answer: serde_json::Value,
) -> Result<(), String> {
    // 标量字符串直接用；对象/数组序列化为紧凑 JSON，实现结构化回填
    let answer_text = match &answer {
        serde_json::Value::String(s) => s.trim().to_string(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
    };
    if answer_text.is_empty() {
        return Err("回答内容为空".to_string());
    }
    // 用读锁 clone Sender，立即释放锁，避免持锁跨 await 阻塞 stop_inference/send_message
    // clone 而非 take：保留 Sender 在 state 中，使同一会话内的后续 ask_user 仍可使用
    let tx = {
        let tx_guard = state.user_input_tx.read().await;
        tx_guard.as_ref().cloned()
    };
    if let Some(tx) = tx {
        tx.send(answer_text)
            .await
            .map_err(|e| format!("发送用户回答失败: {}", e))?;
        Ok(())
    } else {
        Err("当前没有等待用户输入的操作".to_string())
    }
}

// =============================================================================
// QueuedMessages: Agent 运行中发送补充消息（steering）
// =============================================================================

/// 将用户补充消息排入 Agent 运行时消息队列（QueuedMessages steering）。
///
/// 与 `send_message`（立即打断并新起一轮）不同，本命令把消息写入
/// `soft_interrupt` 队列，Agent 会在迭代边界 / 工具后安全点消费并注入，
/// 使模型在下一轮推理中看到并回应——支持 Agent 运行中连续发送多条消息。
///
/// # 参数
/// - `session_id`: 目标会话 ID；为空时回退到当前全局会话。
/// - `content`: 补充消息文本。
/// - `urgent`: 是否紧急（紧急会跳过剩余待执行工具并提前注入），默认 false。
///
/// # 返回
/// 入队后该会话当前待处理的补充消息条数。
#[tauri::command]
pub(crate) async fn queue_user_steer(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
    session_id: String,
    content: String,
    urgent: Option<bool>,
) -> Result<usize, String> {
    let content = content.trim().to_string();
    if content.is_empty() {
        return Err("补充消息内容为空".to_string());
    }
    // R-插话-002（根因2）：key 归一化。
    // 前端 activeSessionId 初始占位值为 "default"，插话曾以 "default" 入队并持久化为
    // soft-interrupts/default.json，而 Agent 用真实 session_id 取队列 → 永远取不到。
    // 现将占位/空 sid 一律归一到 AppState.current_session_id（真实 id）。
    let current = state
        .current_session_id
        .read()
        .await
        .clone()
        .unwrap_or_default();
    let sid = if session_id.is_empty() || session_id == "default" {
        current
    } else {
        session_id
    };
    if sid.is_empty() {
        return Err("当前没有运行中的会话".to_string());
    }

    sinocode_core::soft_interrupt::queue_soft_interrupt(
        &sid,
        content,
        urgent.unwrap_or(false),
        sinocode_core::soft_interrupt::SoftInterruptSource::UserMessage,
    );
    let count = sinocode_core::soft_interrupt::pending_count(&sid);

    let _ = app_handle.emit(
        "steer-queued",
        serde_json::json!({ "session_id": sid, "count": count }),
    );
    tracing::info!(
        "QueuedMessages: 补充消息已入队 queue_user_steer session={} count={}",
        sid,
        count
    );
    Ok(count)
}
