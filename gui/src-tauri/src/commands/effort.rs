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

// =============================================================================
// 思考强度六档（v1.0.647 五档；v1.0.650 增 xhigh）：模型弹出窗固定行入口
// =============================================================================
//
// 档位：off（关闭思考）/ auto（自动，默认）/ low / medium / high / xhigh（超高）。
// 双通道写入，保证跨 provider 生效：
//   1. `config.agent.reasoning_effort_override`（`None` = auto，`Some(e)` = 显式定档）
//      ——OpenAI 系 / 聚合网关 / custom 走 `reasoning_effort` 字段；
//   2. `config.agent.extended_thinking`（与既有 set_effort_level 同口径）——
//      Anthropic 系走 `thinking.budget_tokens` 字段。
// xhigh 档语义是「模型最高推理档」：期望值取阶梯顶 `ReasoningEffort::Max`，由
// `effective_reasoning_effort` 按 provider/model 阶梯夹取——OpenAI→max、
// OpenRouter→xhigh、DeepSeek→max、Anthropic→High（扩展思考通道给 XHigh 64K 预算）、
// 未知网关保守回退 High。以此覆盖各家 xhigh/Ultra/Max 的顶档命名差异。
// chat.rs 每轮从 config.agent 克隆装配 AgentLoop，两条通道都在其中，无需改
// 装配点；运行中 agent 由 chat.rs 既有的 set_effort_level(state.effort_level)
// 同步扩展思考通道。

fn map_thinking_strength(
    lowered: &str,
) -> Result<sinocode_models::reasoning_effort::ReasoningEffort, String> {
    use sinocode_models::reasoning_effort::ReasoningEffort;
    Ok(match lowered {
        "off" | "none" | "no" => ReasoningEffort::None,
        "low" => ReasoningEffort::Low,
        "medium" | "med" => ReasoningEffort::Medium,
        "high" => ReasoningEffort::High,
        // 第六档「超高」：期望取阶梯顶 Max，由 effective_reasoning_effort 按 provider
        // 阶梯夹取到该模型支持的最高档（覆盖 xhigh/Ultra/Max 命名差异）。
        "xhigh" | "x-high" | "x_high" | "ultra" | "max" | "extreme" => ReasoningEffort::Max,
        _ => {
            return Err(format!(
                "未知思考强度: {lowered}。可选: off, auto, low, medium, high, xhigh"
            ))
        }
    })
}

/// 设置思考强度（六档：off / auto / low / medium / high / xhigh）
#[tauri::command]
pub(crate) async fn set_thinking_strength(
    state: tauri::State<'_, Arc<AppState>>,
    level: String,
) -> Result<String, String> {
    let lowered = level.to_lowercase();

    if matches!(lowered.as_str(), "auto" | "default" | "reset") {
        // 自动：清除 reasoning 覆盖（回到 agent_effort_level 四档映射），
        // 扩展思考通道回到按任务难度自动定档（与 set_effort_level 的 auto 同口径）。
        state
            .mutate_config(|config| {
                config.agent.reasoning_effort_override = None;
                config.agent.extended_thinking.enabled = true;
                config.agent.extended_thinking.effort_level = EffortLevel::Medium;
                config.agent.extended_thinking.budget_tokens = None;
                Ok(())
            })
            .await
            .map_err(|e| format!("保存失败: {e}"))?;
        *state.effort_level.write().await = EffortLevel::Medium;
        return Ok("auto".to_string());
    }

    let strength = map_thinking_strength(&lowered)?;
    let effort_level = match strength {
        sinocode_models::reasoning_effort::ReasoningEffort::None => EffortLevel::None,
        sinocode_models::reasoning_effort::ReasoningEffort::Minimal
        | sinocode_models::reasoning_effort::ReasoningEffort::Low => EffortLevel::Low,
        sinocode_models::reasoning_effort::ReasoningEffort::Medium => EffortLevel::Medium,
        sinocode_models::reasoning_effort::ReasoningEffort::High => EffortLevel::High,
        // 超高档：扩展思考通道给 XHigh 派生预算（64K），与 REPL /think xhigh 同口径
        sinocode_models::reasoning_effort::ReasoningEffort::Xhigh
        | sinocode_models::reasoning_effort::ReasoningEffort::Max => EffortLevel::XHigh,
    };

    *state.effort_level.write().await = effort_level.clone();
    state
        .mutate_config(|config| {
            config.agent.reasoning_effort_override = Some(strength);
            config.agent.extended_thinking.enabled =
                strength != sinocode_models::reasoning_effort::ReasoningEffort::None;
            config.agent.extended_thinking.effort_level = effort_level.clone();
            config.agent.extended_thinking.budget_tokens =
                if strength == sinocode_models::reasoning_effort::ReasoningEffort::None {
                    None
                } else {
                    Some(
                        sinocode_models::types::ExtendedThinkingConfig::default_budget_for_level(
                            &effort_level,
                        ),
                    )
                };
            Ok(())
        })
        .await
        .map_err(|e| format!("保存失败: {e}"))?;
    Ok(lowered)
}

/// 获取当前思考强度（六档标签，配套回显）。
///
/// REPL/TUI 写入的全阶梯值归一到 GUI 六档：Minimal→low、Xhigh/Max→xhigh
/// （GUI 顶档语义是「模型最高推理档」，两者都归入）。
#[tauri::command]
pub(crate) async fn get_thinking_strength(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<String, String> {
    use sinocode_models::reasoning_effort::ReasoningEffort;
    let config = state.config.read().await.clone();
    match config.agent.reasoning_effort_override {
        None => Ok("auto".to_string()),
        Some(e) => Ok(match e {
            ReasoningEffort::None => "off",
            ReasoningEffort::Minimal | ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Xhigh | ReasoningEffort::Max => "xhigh",
        }
        .to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_models::reasoning_effort::ReasoningEffort;

    /// v1.0.650：六档映射必须覆盖 xhigh（期望取阶梯顶 Max，由 core 按 provider 阶梯夹取）。
    #[test]
    fn map_thinking_strength_covers_six_levels() {
        assert_eq!(map_thinking_strength("off").unwrap(), ReasoningEffort::None);
        assert_eq!(map_thinking_strength("low").unwrap(), ReasoningEffort::Low);
        assert_eq!(
            map_thinking_strength("medium").unwrap(),
            ReasoningEffort::Medium
        );
        assert_eq!(
            map_thinking_strength("med").unwrap(),
            ReasoningEffort::Medium
        );
        assert_eq!(
            map_thinking_strength("high").unwrap(),
            ReasoningEffort::High
        );
        for alias in ["xhigh", "x-high", "x_high", "ultra", "max", "extreme"] {
            assert_eq!(
                map_thinking_strength(alias).unwrap(),
                ReasoningEffort::Max,
                "超高档别名 {alias} 应映射到阶梯顶 Max"
            );
        }
        assert!(map_thinking_strength("bogus").is_err());
    }
}
