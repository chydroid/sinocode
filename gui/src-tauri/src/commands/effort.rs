// =============================================================================
// Tauri Commands - 扩展思考
// =============================================================================

use std::sync::Arc;

use sinocode_models::types::EffortLevel;

use crate::AppState;

/// 设置思考级别
///
/// v1.0.597：GUI 设置页与状态栏的「思考」控件已移除，思考强度改为**按任务难度
/// 自动定档**（`AgentLoop::effective_thinking_level`）。本命令保留为手动覆盖入口，
/// 并新增 `auto` 档用于**解除**显式定档、回到自动定档。
///
/// 显式定档与自动定档的区分靠 `budget_tokens`：有值 = 显式（走本命令或
/// `set_effort_level` 都会同步写入派生预算）；`None` = 未定档，按任务难度决定。
#[tauri::command]
pub(crate) async fn set_effort_level(
    state: tauri::State<'_, Arc<AppState>>,
    level: String,
) -> Result<String, String> {
    set_effort_level_impl(&state, level).await
}

/// `set_effort_level` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn set_effort_level_impl(
    state: &Arc<AppState>,
    level: String,
) -> Result<String, String> {
    let lowered = level.to_lowercase();

    // `auto`：清除显式定档，恢复按任务难度自动定档。
    if matches!(lowered.as_str(), "auto" | "default" | "reset") {
        if let Err(e) = state
            .mutate_config(|config| {
                config.agent.extended_thinking.enabled = true;
                config.agent.extended_thinking.effort_level = EffortLevel::Medium;
                config.agent.extended_thinking.budget_tokens = None;
                Ok(())
            })
            .await
        {
            tracing::warn!("思考档位恢复自动失败: {}", e);
            return Err(format!("保存失败: {e}"));
        }
        // 运行时状态栏已移除该控件，但保留 effort_level 同步以兼容其它读取方。
        *state.effort_level.write().await = EffortLevel::Medium;
        return Ok("auto".to_string());
    }

    let effort = match lowered.as_str() {
        "none" | "off" | "no" => EffortLevel::None,
        "low" => EffortLevel::Low,
        "medium" | "med" => EffortLevel::Medium,
        "high" => EffortLevel::High,
        "xhigh" | "x-high" | "x_high" | "extreme" => EffortLevel::XHigh,
        _ => {
            return Err(format!(
                "未知思考级别: {}。可选: auto, none, low, medium, high, xhigh",
                level
            ))
        }
    };

    let mut current = state.effort_level.write().await;
    *current = effort.clone();
    drop(current);

    // v1.0.410：状态栏切换同步落盘到设置，避免重启丢失、与设置页分叉。
    // v1.0.572：落盘走 mutate_config —— 锁内重读 + 只写 delta，别的窗口同时保存
    // 不会把这里的修改带走（反之亦然）。
    if let Err(e) = state
        .mutate_config(|config| {
            config.agent.extended_thinking.effort_level = effort.clone();
            config.agent.extended_thinking.enabled = effort != EffortLevel::None;
            config.agent.extended_thinking.budget_tokens = Some(
                sinocode_models::types::ExtendedThinkingConfig::default_budget_for_level(&effort),
            );
            Ok(())
        })
        .await
    {
        tracing::warn!("状态栏思考级别持久化失败: {}", e);
    }

    Ok(format!("{:?}", effort))
}

/// R15-F5: 获取当前思考级别（配套 set_effort_level，支持前端回显）
#[tauri::command]
pub(crate) async fn get_effort_level(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let current = state.effort_level.read().await;
    Ok(format!("{:?}", *current))
}
