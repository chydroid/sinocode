// =============================================================================
// Tauri Commands - 手动上下文压缩
// =============================================================================

use std::sync::Arc;

use tauri::Emitter;

use crate::commands::util::get_project_root;
use crate::persistence::persist_session_snapshot;
use crate::AppState;

/// 手动上下文压缩（/compact 命令 + 前端压缩按钮）
///
/// 统一走 `step_compact` 同一压缩路径：
/// - 若 Agent 正在运行：入队一个 `ManualCompact` 软中断（urgent），由运行中的 Agent
///   在下一个安全点（工具执行后/迭代边界）取出并调用 `step_compact_with`；
/// - 若 Agent 空闲：直接调用 `ContextManager::compact_conversation_direct`
///   （复用 `compact_with_llm` 压缩引擎）压缩当前会话消息。
///
/// `directives` 为可选的用户自定义压缩指令（如 `/compact 专注于保留 todo 列表`）。
#[tauri::command]
pub(crate) async fn compress_context(
    state: tauri::State<'_, Arc<AppState>>,
    app_handle: tauri::AppHandle,
    directives: Option<String>,
    session_id: Option<String>,
) -> Result<String, String> {
    let directives = directives.unwrap_or_default().trim().to_string();
    let provided = session_id.unwrap_or_default();
    let current = state
        .current_session_id
        .read()
        .await
        .clone()
        .unwrap_or_default();
    // R-插话-002：占位 "default" 与空值一律归一到真实会话 id（与 queue_user_steer 同规则），
    // 否则运行中 /compact 入队的 ManualCompact 会写到 default.json、运行中的 Agent 取不到。
    let sid = if provided.is_empty() || provided == "default" {
        current
    } else {
        provided
    };
    if sid.is_empty() {
        return Err("当前没有活跃会话，无法执行压缩".to_string());
    }

    // 运行中的 Agent：入队 ManualCompact 软中断，交由 step_compact 处理
    let running = {
        let h = state.agent_handle.read().await;
        h.as_ref()
            .map(|h| !h.inner().is_finished())
            .unwrap_or(false)
    };
    if running {
        sinocode_core::soft_interrupt::queue_manual_compact(&sid, &directives);
        let _ = app_handle.emit(
            "compact-requested",
            serde_json::json!({ "session_id": sid, "mode": "queued" }),
        );
        tracing::info!(
            "compress_context: 已入队手动压缩 (session={}, directives={}字)",
            sid,
            directives.chars().count()
        );
        return Ok("queued".to_string());
    }

    // 空闲态：直接压缩当前会话消息
    let provider = state
        .get_default_provider()
        .await
        .ok_or_else(|| "未配置任何模型提供商，请在设置中配置并测试通过一个提供商".to_string())?;
    // 引擎归一 B1 边界登记：空闲态 /compact 走 ContextManager 的压缩引擎
    // （compact_conversation_direct 内部的 LLM 摘要请求），不是上面那类一次性
    // 推理调用。运行中的压缩已由 step_compact 触发 Pre/PostCompact hooks；
    // 空闲态这条独立路径要纳入 hook 需要给 ContextManager 注入 HookManager，
    // 属于压缩引擎改造，留待引擎归一后续批次（B4/B5）处理，此处不改语义。
    let before;
    let after;
    let summary = {
        let mut msgs = state.current_messages.write().await;
        before = msgs.len();
        let result = sinocode_core::context::ContextManager::compact_conversation_direct(
            &mut msgs,
            provider.as_ref(),
            &directives,
        )
        .await
        .map_err(|e| format!("手动压缩失败: {}", e))?;
        after = msgs.len();
        result
    };

    // 更新合并后快照并持久化会话
    {
        let mut ctx_guard = state.context_snapshot.write().await;
        if let Some(ref mut cs) = *ctx_guard {
            cs.compacted_summary = summary.clone();
            cs.compaction_count = cs.compaction_count.saturating_add(1);
        } else {
            *ctx_guard = Some(sinocode_core::context::ContextSnapshot {
                compacted_summary: summary.clone(),
                compaction_count: 1,
                ..Default::default()
            });
        }
    }
    persist_session_snapshot(
        state.session_store.clone(),
        &sid,
        state.current_messages.clone(),
        state.current_events.clone(),
        sinocode_core::session::SessionStatus::Completed,
        None,
        Some(state.context_snapshot.clone()),
        *state.current_iteration_count.read().await,
        state.current_tool_call_decisions.read().await.clone(),
        None,
        // v1.0.438：记录项目归属，供对话历史隔离
        Some(sinocode_core::session_store::normalize_project_root(
            &get_project_root(&state).await,
        )),
    )
    .await;

    let _ = app_handle.emit(
        "agent-event",
        serde_json::json!({
            "session_id": sid,
            "event_type": "compaction",
            "data": {
                "messages_before": before,
                "messages_after": after,
                "summary": summary,
                "content": summary,
            }
        }),
    );
    tracing::info!(
        "compress_context: 空闲态直接压缩完成 {} -> {} (session={})",
        before,
        after,
        sid
    );
    Ok("compacted".to_string())
}
