// =============================================================================
// Tauri Commands - 扩展思考
// =============================================================================

use std::sync::Arc;

use sinocode_models::types::EffortLevel;

use crate::AppState;

/// 设置思考级别
#[tauri::command]
pub(crate) async fn set_effort_level(
    state: tauri::State<'_, Arc<AppState>>,
    level: String,
) -> Result<String, String> {
    let effort = match level.to_lowercase().as_str() {
        "none" | "off" | "no" => EffortLevel::None,
        "low" => EffortLevel::Low,
        "medium" | "med" => EffortLevel::Medium,
        "high" => EffortLevel::High,
        "xhigh" | "x-high" | "x_high" | "extreme" => EffortLevel::XHigh,
        _ => {
            return Err(format!(
                "未知思考级别: {}。可选: none, low, medium, high, xhigh",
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
