// =============================================================================
// CnCoder Core - 会话级 Reasoning Effort 注册表
// =============================================================================
// 借鉴 jcode `session_effort.rs`：维护每个会话的推理努力级别，
// 支持运行时动态调整、与 EffortLevel 联动、与 Provider/Model 能力匹配。
//
// 解决的问题：
//   不同会话可能需要不同的推理深度（快速验证 vs 深度分析），
//   全局配置不够灵活。本模块提供会话级粒度控制。
// =============================================================================

use cncoder_models::effort::EffortLevel;
use cncoder_models::reasoning_effort::ReasoningEffort;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tracing::debug;

/// 会话级推理努力注册表条目
#[derive(Debug, Clone)]
pub struct SessionEffortEntry {
    /// 推理努力级别
    pub reasoning: ReasoningEffort,
    /// 关联的 Agent EffortLevel（宏观工作流模式）
    pub effort_level: EffortLevel,
    /// 是否被用户显式覆盖（true 则不再随 EffortLevel 自动联动）
    pub user_override: bool,
    /// 最后更新时间（RFC3339）
    pub updated_at: String,
}

impl Default for SessionEffortEntry {
    fn default() -> Self {
        Self {
            reasoning: ReasoningEffort::default(),
            effort_level: EffortLevel::default(),
            user_override: false,
            updated_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// 进程级全局注册表：session_id -> SessionEffortEntry
static REGISTRY: OnceLock<Mutex<HashMap<String, SessionEffortEntry>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, SessionEffortEntry>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 设置会话的推理努力级别（用户显式覆盖）
///
/// 调用后该会话的 reasoning 不再随 EffortLevel 自动联动，
/// 直到调用 `clear_override`。
pub fn set_reasoning_effort(session_id: &str, effort: ReasoningEffort) {
    let mut reg = registry().lock().expect("SessionEffort registry mutex poisoned");
    let entry = reg
        .entry(session_id.to_string())
        .or_insert_with(SessionEffortEntry::default);
    entry.reasoning = effort;
    entry.user_override = true;
    entry.updated_at = chrono::Utc::now().to_rfc3339();
    debug!(
        "SessionEffort 用户覆盖: session={}, reasoning={}",
        session_id, effort
    );
}

/// 同步 EffortLevel，若未被用户覆盖则联动调整 reasoning
///
/// 当用户切换 EffortLevel（如 Fast → High）时调用，
/// reasoning 会根据映射自动调整，除非已显式覆盖。
pub fn sync_effort_level(session_id: &str, level: EffortLevel) {
    let mut reg = registry().lock().expect("SessionEffort registry mutex poisoned");
    let entry = reg
        .entry(session_id.to_string())
        .or_insert_with(SessionEffortEntry::default);

    entry.effort_level = level.clone();
    if !entry.user_override {
        entry.reasoning = ReasoningEffort::from_effort_level(&level);
    }
    entry.updated_at = chrono::Utc::now().to_rfc3339();
    debug!(
        "SessionEffort 同步 EffortLevel: session={}, level={}, reasoning={} (override={})",
        session_id, level, entry.reasoning, entry.user_override
    );
}

/// 获取会话当前的推理努力级别
pub fn get_reasoning_effort(session_id: &str) -> ReasoningEffort {
    let reg = registry().lock().expect("SessionEffort registry mutex poisoned");
    reg.get(session_id)
        .map(|e| e.reasoning)
        .unwrap_or_default()
}

/// 获取会话条目（含 effort_level 和 override 状态）
pub fn get_entry(session_id: &str) -> Option<SessionEffortEntry> {
    let reg = registry().lock().expect("SessionEffort registry mutex poisoned");
    reg.get(session_id).cloned()
}

/// 清除用户覆盖，恢复自动联动
pub fn clear_override(session_id: &str) {
    let mut reg = registry().lock().expect("SessionEffort registry mutex poisoned");
    if let Some(entry) = reg.get_mut(session_id) {
        entry.user_override = false;
        entry.reasoning = ReasoningEffort::from_effort_level(&entry.effort_level);
        entry.updated_at = chrono::Utc::now().to_rfc3339();
        debug!("SessionEffort 清除覆盖: session={}", session_id);
    }
}

/// 清理会话条目（会话结束时调用）
pub fn remove_session(session_id: &str) {
    let mut reg = registry().lock().expect("SessionEffort registry mutex poisoned");
    reg.remove(session_id);
}

/// 获取有效 reasoning effort，考虑 provider/model 能力
///
/// 若当前 reasoning 不被 provider/model 支持，则降级到最接近的支持值。
pub fn effective_reasoning_effort(
    session_id: &str,
    provider_name: Option<&str>,
    model_name: Option<&str>,
) -> ReasoningEffort {
    let desired = get_reasoning_effort(session_id);
    let ladder = ReasoningEffort::ladder_for(provider_name, model_name);

    if ladder.is_empty() {
        // provider 不支持 reasoning_effort，返回 None 表示不发送
        return ReasoningEffort::None;
    }

    if ladder.iter().any(|&e| e == desired) {
        return desired;
    }

    // 降级到不超过 desired 的最大支持值
    let desired_level = desired.level();
    let mut best: Option<ReasoningEffort> = None;
    for &e in &ladder {
        if e.level() <= desired_level {
            match best {
                Some(b) if b.level() >= e.level() => {}
                _ => best = Some(e),
            }
        }
    }
    best.unwrap_or(ReasoningEffort::None)
}

/// 获取所有已注册会话 ID
pub fn list_sessions() -> Vec<String> {
    let reg = registry().lock().expect("SessionEffort registry mutex poisoned");
    reg.keys().cloned().collect()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn clear_test_session(sid: &str) {
        remove_session(sid);
    }

    #[test]
    fn test_default_is_medium() {
        clear_test_session("test_default");
        assert_eq!(get_reasoning_effort("test_default"), ReasoningEffort::Medium);
    }

    #[test]
    fn test_set_and_get_reasoning_effort() {
        clear_test_session("test_set_get");
        set_reasoning_effort("test_set_get", ReasoningEffort::Max);
        assert_eq!(get_reasoning_effort("test_set_get"), ReasoningEffort::Max);

        let entry = get_entry("test_set_get").unwrap();
        assert!(entry.user_override);
    }

    #[test]
    fn test_sync_effort_level_auto_link() {
        clear_test_session("test_sync");
        // 默认未覆盖，sync 后 reasoning 应自动联动
        sync_effort_level("test_sync", EffortLevel::Fast);
        assert_eq!(get_reasoning_effort("test_sync"), ReasoningEffort::Low);

        sync_effort_level("test_sync", EffortLevel::Ultra);
        assert_eq!(get_reasoning_effort("test_sync"), ReasoningEffort::Xhigh);
    }

    #[test]
    fn test_user_override_prevents_auto_link() {
        clear_test_session("test_override");
        // 用户显式设置
        set_reasoning_effort("test_override", ReasoningEffort::High);
        assert_eq!(get_reasoning_effort("test_override"), ReasoningEffort::High);

        // sync EffortLevel 不应改变 reasoning
        sync_effort_level("test_override", EffortLevel::Fast);
        assert_eq!(
            get_reasoning_effort("test_override"),
            ReasoningEffort::High,
            "用户覆盖后不应被 sync 改变"
        );

        // 清除覆盖后恢复联动
        clear_override("test_override");
        sync_effort_level("test_override", EffortLevel::Fast);
        assert_eq!(get_reasoning_effort("test_override"), ReasoningEffort::Low);
    }

    #[test]
    fn test_effective_reasoning_effort_supported() {
        clear_test_session("test_effective_supported");
        set_reasoning_effort("test_effective_supported", ReasoningEffort::High);

        let eff = effective_reasoning_effort(
            "test_effective_supported",
            Some("openai"),
            Some("gpt-5"),
        );
        assert_eq!(eff, ReasoningEffort::High);
    }

    #[test]
    fn test_effective_reasoning_effort_downgrade() {
        // High 不被 OpenRouter 支持？实际是支持的，这里测 Max→OpenRouter 降级
        clear_test_session("test_effective_downgrade");
        set_reasoning_effort("test_effective_downgrade", ReasoningEffort::Max);

        let eff = effective_reasoning_effort(
            "test_effective_downgrade",
            Some("openrouter"),
            None,
        );
        // OpenRouter 不支持 Max，应降级到 Xhigh
        assert_eq!(eff, ReasoningEffort::Xhigh);
    }

    #[test]
    fn test_effective_reasoning_effort_unsupported_provider() {
        clear_test_session("test_effective_unsupported");
        set_reasoning_effort("test_effective_unsupported", ReasoningEffort::High);

        let eff = effective_reasoning_effort(
            "test_effective_unsupported",
            Some("unknown_provider"),
            Some("unknown_model"),
        );
        // 未知 provider 应返回 None
        assert_eq!(eff, ReasoningEffort::None);
    }

    #[test]
    fn test_remove_session() {
        clear_test_session("test_remove");
        set_reasoning_effort("test_remove", ReasoningEffort::Max);
        assert!(get_entry("test_remove").is_some());

        remove_session("test_remove");
        assert!(get_entry("test_remove").is_none());
        // 默认值
        assert_eq!(get_reasoning_effort("test_remove"), ReasoningEffort::Medium);
    }

    #[test]
    fn test_list_sessions() {
        clear_test_session("test_list_1");
        clear_test_session("test_list_2");
        set_reasoning_effort("test_list_1", ReasoningEffort::Low);
        set_reasoning_effort("test_list_2", ReasoningEffort::High);

        let sessions = list_sessions();
        assert!(sessions.contains(&"test_list_1".to_string()));
        assert!(sessions.contains(&"test_list_2".to_string()));

        clear_test_session("test_list_1");
        clear_test_session("test_list_2");
    }
}
