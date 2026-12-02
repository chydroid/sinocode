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
    compress_context_impl((*state).clone(), app_handle, directives, session_id).await
}

/// `compress_context` 的内部实现（供渠道触发 / 非 Tauri 命令上下文调用）。
pub(crate) async fn compress_context_impl(
    state: Arc<AppState>,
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

    // 引擎归一 B5：空闲态 /compact 此前完全绕过 hooks（compact_conversation_direct
    // 是 ContextManager 的无状态关联函数，内部只发 LLM 摘要请求）。这里在调用前后
    // 补上 PreCompact / PostCompact，与运行中 step_compact_with 同一套事件；且
    // **真正执行 Gate 判定**——PreCompact 声明为 Gate，deny 必须干净终止本轮压缩。
    // 不改 core 公共 API，只有 GUI 这一个空闲态入口需要它。
    let hook_manager = state.plugin_runtime.read().await.hook_manager().clone();
    fire_compact_hook(
        &hook_manager,
        sinocode_plugins::hooks::HookEvent::PreCompact,
        &sid,
        true,
    )
    .await?;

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

    // 只有真的发生了压缩（Some 摘要）才发 PostCompact；Observer 口径，
    // proceed=false 只记日志不回滚已完成的压缩。
    if summary.is_some() {
        let _ = fire_compact_hook(
            &hook_manager,
            sinocode_plugins::hooks::HookEvent::PostCompact,
            &sid,
            false,
        )
        .await;
    }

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

/// 触发一次压缩相关的 Hook（引擎归一 B5）。
///
/// `gate = true` 时按 Gate 语义处理：PreCompact 的 `deny` 返回 Err 让调用方
/// 干净终止压缩；`gate = false`（PostCompact，Observer）只记日志不回滚。
/// 抽成独立函数是为了能在不构造整套 `AppState` 下单测 Gate 判定。
async fn fire_compact_hook(
    hook_manager: &std::sync::Arc<tokio::sync::RwLock<sinocode_plugins::hooks::HookManager>>,
    event: sinocode_plugins::hooks::HookEvent,
    session_id: &str,
    gate: bool,
) -> Result<(), String> {
    let ctx = sinocode_plugins::hooks::HookContext::new(event.clone())
        .with_session_id(session_id.to_string());
    let results = {
        let hm = hook_manager.read().await;
        hm.execute_hooks(event, &ctx).await
    };
    // Gate 判定看 `proceed`（all），不是理由文本是否存在：SDK 扩展可以构造
    // `proceed=false, reason=None`，只用 denial_reason 会漏判（B5 全量复查）。
    if !sinocode_plugins::hooks::results_should_proceed(&results) {
        let reason =
            sinocode_plugins::hooks::results_denial_reason(&results).unwrap_or("Hook 拒绝");
        if gate {
            tracing::info!(
                "PreCompact hook 拒绝空闲态压缩 (session={}): {}",
                session_id,
                reason
            );
            return Err(format!("压缩被 Hook 拦截: {}", reason));
        }
        tracing::warn!(
            "PostCompact hook 报告问题 (session={}): {}",
            session_id,
            reason
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_plugins::hooks::{Hook, HookEvent, HookManager, HookMode, HookType};

    fn manager_with_deny(event: HookEvent) -> std::sync::Arc<tokio::sync::RwLock<HookManager>> {
        let mut hm = HookManager::new();
        hm.register(Hook {
            if_condition: None,
            name: "b5-deny".to_string(),
            event,
            hook_type: HookType::Command,
            command: Some("echo deny".to_string()),
            prompt: None,
            agent_config: None,
            matcher: None,
            enabled: true,
            status_message: None,
            timeout: None,
            async_run: false,
            mode: Some(HookMode::Gate),
        });
        std::sync::Arc::new(tokio::sync::RwLock::new(hm))
    }

    #[tokio::test]
    async fn pre_compact_gate_deny_blocks_idle_compaction() {
        let hm = manager_with_deny(HookEvent::PreCompact);
        let err = fire_compact_hook(&hm, HookEvent::PreCompact, "s1", true)
            .await
            .expect_err("Gate deny 必须拦截");
        assert!(err.contains("Hook 拦截"), "实际: {err}");
    }

    #[tokio::test]
    async fn pre_compact_passes_without_hooks() {
        let hm = std::sync::Arc::new(tokio::sync::RwLock::new(HookManager::new()));
        fire_compact_hook(&hm, HookEvent::PreCompact, "s1", true)
            .await
            .expect("空 HookManager 应放行");
    }

    #[tokio::test]
    async fn post_compact_observer_never_blocks() {
        // 即使 PostCompact 挂了 deny 钩子（Observer 语义），也不该阻断已完成压缩。
        let hm = manager_with_deny(HookEvent::PostCompact);
        fire_compact_hook(&hm, HookEvent::PostCompact, "s1", false)
            .await
            .expect("Observer 不应返回 Err");
    }
}
