// =============================================================================
// SinoCode Core - Goal 生命周期（相位 / revision CAS / 权威检查 / 历史折叠）
// =============================================================================
//
// 对标 DSH packages/goal + tool-goal 的设计（只借设计不抄代码）：
// - `GoalAuthority`：create/edit/resume 只允许 direct-human 顶层轮；
//   complete/blocked/pause 允许 goal-round（模型在续轮里声明终态或让出
//   控制权是合法的——两者都只会停止续轮，不会扩权）。
// - revision CAS：模型 update 携带 goal_id/revision 时强校验，防陈旧轮次
//   静默覆盖新目标；不携带则保持旧行为（兼容既有调用与存量会话）。
// - blocked 阈值：goal-round 内标 blocked 需 rounds_started >= 3，防过早放弃。
// - 折叠纯函数 `fold_goal_operations`：live 执行与历史恢复共用同一套语义，
//   GUI/TUI 每轮重建引擎后按历史确定性重放（revision 由重放得出）。
//
// 回执前缀契约（restore 折叠 + agent/tests/part2.rs goal 系列依赖，勿改）：
// 已创建目标 / 已更新目标 / 已清除目标条件 / 已暂停目标 / 已恢复目标 /
// 已完成目标 / 已标记目标受阻。
// =============================================================================

use crate::goal_evaluator::{GoalBlockedReason, GoalCondition, GoalPhase};
use serde_json::Value;
use sinocode_models::types::ChatMessage;

/// goal-round 内声明受阻前必须消耗的最小续轮数（对标 DSH
/// blockedAfterConsecutiveRounds=3，防止模型过早放弃）。
pub(crate) const BLOCKED_AFTER_CONSECUTIVE_ROUNDS: usize = 3;

/// 自动续轮上限缺省值（对标 DSH maxGoalRounds 默认 256）。
pub(crate) const DEFAULT_MAX_GOAL_ROUNDS: usize = 256;

/// 本轮目标工具的权威来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GoalAuthority {
    /// 顶层轮：用户真实输入驱动（模型受用户直接监督）。
    DirectHuman,
    /// goal-round：自动续轮驱动（无新用户输入，权威受限）。
    GoalRound,
    /// 宿主命令（/goal pause|resume|edit）：权威最高，可解除持久暂停。
    Host,
}

/// update_goal 的生命周期动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GoalAction {
    Edit,
    Pause,
    Resume,
    Complete,
    Blocked,
}

impl GoalAction {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "edit" => Some(Self::Edit),
            "pause" => Some(Self::Pause),
            "resume" => Some(Self::Resume),
            "complete" => Some(Self::Complete),
            "blocked" => Some(Self::Blocked),
            _ => None,
        }
    }

    /// 权威检查：生命周期管理动作只允许 direct-human / 宿主；
    /// 终态声明（complete/blocked）与 pause（模型让出控制权）在 goal-round
    /// 内也合法；edit/resume 仍只允许用户直接驱动的顶层轮。
    pub(crate) fn allowed_for(self, authority: GoalAuthority) -> bool {
        match self {
            Self::Complete | Self::Blocked | Self::Pause => true,
            Self::Edit | Self::Resume => {
                matches!(authority, GoalAuthority::DirectHuman | GoalAuthority::Host)
            }
        }
    }
}

/// 一次目标生命周期操作（live 执行与历史重放共用的中间表示）。
#[derive(Debug, Clone)]
pub(crate) enum GoalOperation {
    Create {
        description: String,
        criteria: Vec<String>,
    },
    Update {
        action: Option<GoalAction>,
        description: Option<String>,
        criteria: Option<Vec<String>>,
        clear: bool,
        blocked_reason: Option<String>,
        max_goal_rounds: Option<usize>,
        auto_continue: Option<bool>,
        goal_id: Option<String>,
        revision: Option<u64>,
        authority: GoalAuthority,
    },
}

/// 折叠结果：终态条件 + 每个成功操作的回执文本（与 live 执行文案一致）。
pub(crate) struct FoldedGoal {
    pub condition: Option<GoalCondition>,
    /// 逐条成功回执：生产折叠只取终态；测试用回执断言 live 文案与重放一致。
    #[cfg_attr(not(test), allow(dead_code))]
    pub receipts: Vec<String>,
}

/// 成功回执前缀（restore 只采信真正成功的调用；顺序无关）。
pub(crate) const GOAL_SUCCESS_RECEIPT_PREFIXES: &[&str] = &[
    "已创建目标",
    "已更新目标",
    "已清除目标条件",
    "已暂停目标",
    "已恢复目标",
    "已完成目标",
    "已标记目标受阻",
];

/// 从消息历史提取按时间序的成功目标操作。
///
/// 只采信成功回执（前缀见 `GOAL_SUCCESS_RECEIPT_PREFIXES`）对应的 tool_call；
/// 参数先经 `normalize_goal_tool_args` 归一，与执行路径同一套规则。
pub(crate) fn goal_operations_from_messages(messages: &[ChatMessage]) -> Vec<GoalOperation> {
    let mut successful_ids: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for message in messages {
        if message.role != "tool" {
            continue;
        }
        let Some(id) = message.tool_call_id.as_deref() else {
            continue;
        };
        let text = message.content.as_text();
        if GOAL_SUCCESS_RECEIPT_PREFIXES
            .iter()
            .any(|prefix| text.starts_with(prefix))
        {
            successful_ids.insert(id);
        }
    }
    let mut operations = Vec::new();
    for message in messages {
        let Some(tool_calls) = &message.tool_calls else {
            continue;
        };
        for tool_call in tool_calls {
            let name = tool_call.function.name.as_str();
            if name != "create_goal" && name != "update_goal" {
                continue;
            }
            if !successful_ids.contains(tool_call.id.as_str()) {
                continue;
            }
            let Ok(raw_args) = serde_json::from_str::<Value>(&tool_call.function.arguments) else {
                continue;
            };
            let normalized = sinocode_tools::normalize_goal_tool_args(&raw_args);
            let args = normalized.as_ref().unwrap_or(&raw_args);
            if let Some(operation) = operation_from_args(name, args) {
                operations.push(operation);
            }
        }
    }
    operations
}

/// 把一次调用的参数转成操作；参数不合法（如 create 缺描述）返回 None。
/// live 执行入口对非法参数给出明确报错，历史重放直接跳过。
pub(crate) fn operation_from_args(name: &str, args: &Value) -> Option<GoalOperation> {
    let description = args
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let criteria = args
        .get("criteria")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        });
    match name {
        "create_goal" => Some(GoalOperation::Create {
            description: description?,
            criteria: criteria.unwrap_or_default(),
        }),
        "update_goal" => Some(GoalOperation::Update {
            action: args
                .get("action")
                .and_then(Value::as_str)
                .and_then(GoalAction::parse),
            description,
            criteria,
            clear: args.get("clear").and_then(Value::as_bool) == Some(true),
            blocked_reason: args
                .get("blocked_reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
            max_goal_rounds: args
                .get("max_goal_rounds")
                .and_then(Value::as_u64)
                .map(|value| value as usize),
            auto_continue: args.get("auto_continue").and_then(Value::as_bool),
            goal_id: args
                .get("goal_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            revision: args.get("revision").and_then(Value::as_u64),
            // 历史重放一律按顶层轮权威：成功回执意味着当时已通过权威检查。
            authority: GoalAuthority::DirectHuman,
        }),
        _ => None,
    }
}

/// 应用一次操作。Ok(回执文本) = durable 变更成功；Err(拒绝原因) = 状态不变。
///
/// 校验顺序：存在性 → CAS → 权威 → 动作前置条件。任何拒绝都不动状态，
/// 保证 live 执行失败与历史重放跳过产生完全一致的折叠终态。
pub(crate) fn apply_goal_operation(
    current: &mut Option<GoalCondition>,
    operation: &GoalOperation,
) -> Result<String, String> {
    match operation {
        GoalOperation::Create {
            description,
            criteria,
        } => {
            if current.is_some() {
                return Err(
                    "已有显式目标条件；请用 update_goal 修改，避免静默覆盖用户设置".to_string(),
                );
            }
            let goal = GoalCondition::custom(description.clone(), criteria.clone());
            *current = Some(goal);
            Ok(format!("已创建目标：{description}"))
        }
        GoalOperation::Update {
            action,
            description,
            criteria,
            clear,
            blocked_reason,
            max_goal_rounds,
            auto_continue,
            goal_id,
            revision,
            authority,
        } => {
            if *clear && current.is_none() {
                return Err("当前没有目标；无目标条件可清除".to_string());
            }
            let Some(existing) = current.as_ref() else {
                return Err("当前没有目标；请先用 create_goal 创建".to_string());
            };
            if let Some(expected_id) = goal_id {
                if expected_id != &existing.id {
                    return Err(format!(
                        "goal_id 不匹配（当前 {}）；请先 get_goal 获取最新目标",
                        existing.id
                    ));
                }
            }
            if let Some(expected_revision) = revision {
                if *expected_revision != existing.revision {
                    return Err(format!(
                        "revision 不匹配（当前 {}，提交 {}）；目标已被更新，请先 get_goal 再重试",
                        existing.revision, expected_revision
                    ));
                }
            }
            // clear 是目标生命周期管理动作，语义上等同 edit：自动续轮内不得
            // 由模型静默清除用户目标，且必须遵守与其它 update 相同的 CAS。
            if *clear {
                if !GoalAction::Edit.allowed_for(*authority) {
                    return Err(
                        "goal-round 续轮内不允许清除目标；该动作需用户直接驱动的顶层轮（等待用户指示）"
                            .to_string(),
                    );
                }
                *current = None;
                return Ok("已清除目标条件。".to_string());
            }
            let action = action.unwrap_or(GoalAction::Edit);
            if *authority == GoalAuthority::GoalRound && matches!(auto_continue, Some(true)) {
                return Err(
                    "goal-round 续轮内不允许开启 auto_continue；自动续轮只能由用户通过 /goal set 或 /goal resume 开启"
                        .to_string(),
                );
            }
            if !action.allowed_for(*authority) {
                return Err(format!(
                    "goal-round 续轮内不允许 {action:?} 目标；该动作需用户直接驱动的顶层轮（等待用户指示）"
                ));
            }
            if existing.phase == GoalPhase::Complete
                && matches!(action, GoalAction::Pause | GoalAction::Blocked)
            {
                return Err(
                    "目标已完成；如需继续或调整请用 action=edit 重新开启，不能暂停或标记受阻"
                        .to_string(),
                );
            }
            let mut goal = existing.clone();
            let receipt = match action {
                GoalAction::Edit => {
                    let new_description = description
                        .clone()
                        .unwrap_or_else(|| existing.description.clone());
                    goal.description = new_description.clone();
                    goal.success_criteria = criteria
                        .clone()
                        .unwrap_or_else(|| existing.success_criteria.clone());
                    if let Some(cap) = max_goal_rounds {
                        goal.max_goal_rounds = Some(*cap);
                    }
                    if let Some(auto) = auto_continue {
                        goal.auto_continue = *auto;
                    }
                    // 编辑后回到进行中：修订目标即重新开工（对标 DSH edit 语义）。
                    goal.phase = GoalPhase::Active;
                    goal.completed = false;
                    goal.blocked_reason = None;
                    format!("已更新目标：{new_description}")
                }
                GoalAction::Pause => {
                    goal.phase = GoalPhase::Paused;
                    goal.auto_continue = false;
                    format!("已暂停目标：{}", goal.description)
                }
                GoalAction::Resume => {
                    if goal.phase == GoalPhase::Paused && *authority != GoalAuthority::Host {
                        return Err(
                            "目标处于持久暂停，模型不得自行恢复；请等待用户通过 /goal resume 恢复"
                                .to_string(),
                        );
                    }
                    if goal.phase == GoalPhase::Complete {
                        return Err("目标已完成；如需继续请编辑目标（action=edit）".to_string());
                    }
                    if let Some(cap) = max_goal_rounds {
                        goal.max_goal_rounds = Some(*cap);
                    }
                    let cap = goal.max_goal_rounds.unwrap_or(DEFAULT_MAX_GOAL_ROUNDS);
                    if goal.rounds_started >= cap {
                        return Err(format!(
                            "续轮已达上限（{}/{cap}）；请用 /goal resume <更大的最大续轮数> 提高上限后恢复",
                            goal.rounds_started
                        ));
                    }
                    goal.phase = GoalPhase::Active;
                    goal.blocked_reason = None;
                    goal.auto_continue = true;
                    format!("已恢复目标：{}", goal.description)
                }
                GoalAction::Complete => {
                    goal.phase = GoalPhase::Complete;
                    goal.completed = true;
                    goal.auto_continue = false;
                    goal.blocked_reason = None;
                    format!(
                        "已完成目标：{}\n收尾要求：以会话中的工具结果与事实为准输出最终总结；\
                         不要再调用工具，也不要开启新的工作。",
                        goal.description
                    )
                }
                GoalAction::Blocked => {
                    let Some(reason) = blocked_reason.as_ref() else {
                        return Err(
                            "action=blocked 需要非空 blocked_reason 说明受阻原因".to_string()
                        );
                    };
                    if *authority == GoalAuthority::GoalRound
                        && existing.rounds_started < BLOCKED_AFTER_CONSECUTIVE_ROUNDS
                    {
                        return Err(format!(
                            "续轮仅推进 {} 轮（<{BLOCKED_AFTER_CONSECUTIVE_ROUNDS}），不允许过早声明受阻；请继续推进目标",
                            existing.rounds_started
                        ));
                    }
                    goal.phase = GoalPhase::Blocked;
                    goal.auto_continue = false;
                    goal.blocked_reason = Some(GoalBlockedReason {
                        code: "model-declared".to_string(),
                        message: reason.clone(),
                    });
                    format!(
                        "已标记目标受阻：{reason}\n收尾要求：如实总结已推进的部分与受阻原因，\
                         说明需要用户提供什么才能继续；不要再调用工具。"
                    )
                }
            };
            goal.revision = existing.revision.saturating_add(1);
            *current = Some(goal);
            Ok(receipt)
        }
    }
}

/// 按时间序折叠操作序列，得出终态与逐条回执。
/// 被拒绝的操作（Err）不改状态、不产回执——与 live 执行的失败语义一致。
pub(crate) fn fold_goal_operations(operations: &[GoalOperation]) -> FoldedGoal {
    let mut condition: Option<GoalCondition> = None;
    let mut receipts = Vec::new();
    for operation in operations {
        if let Ok(receipt) = apply_goal_operation(&mut condition, operation) {
            receipts.push(receipt);
        }
    }
    FoldedGoal {
        condition,
        receipts,
    }
}

/// 宿主本地快照上的生命周期动作（TUI：App 快照是唯一跨轮状态，无常驻引擎）。
/// 与 `AgentLoop::apply_host_goal_action` 共用同一权威与折叠语义。
pub fn apply_host_action_to_snapshot(
    current: Option<GoalCondition>,
    action: &str,
    description: Option<String>,
    criteria: Option<Vec<String>>,
    max_goal_rounds: Option<usize>,
) -> Result<(Option<GoalCondition>, String), String> {
    let action = GoalAction::parse(action).ok_or_else(|| format!("未知的目标动作: {action}"))?;
    let operation = GoalOperation::Update {
        action: Some(action),
        description,
        criteria,
        clear: false,
        blocked_reason: None,
        max_goal_rounds,
        auto_continue: None,
        goal_id: None,
        revision: None,
        authority: GoalAuthority::Host,
    };
    let mut state = current;
    let receipt = apply_goal_operation(&mut state, &operation)?;
    Ok((state, receipt))
}

/// goal-round 驱动注入消息的固定前缀（run_loop 的续轮驱动与
/// `is_agent_hint` 历史存量识别共用；勿改文案——存量会话按前缀识别）。
pub(crate) const GOAL_ROUND_MESSAGE_PREFIX: &str = "【Goal Round】";

/// goal-round 驱动决策（纯函数，便于单测；生产入口见 run_loop::run_turn）。
pub(crate) enum GoalRoundDecision {
    /// 不续轮（无目标 / 非 Active / 未开启 auto_continue / 已取消）。
    Stop,
    /// 续轮达到上限：置 Blocked(round-limit) 并广播新快照。
    LimitReached(GoalCondition),
    /// 发起下一续轮：返回已消耗轮数 +1 的新快照与注入消息正文。
    Continue {
        updated: GoalCondition,
        message: String,
    },
}

/// 一轮正常收尾后是否发起 goal-round 自动续轮（对标 DSH goal driver）。
///
/// 只在 Active + auto_continue（宿主 set/resume 显式开启）时续轮；
/// 取消令牌置位即停（用户停止优先于目标驱动）。上限耗尽走 Blocked
/// 而非静默停止：前端能看到受阻原因，宿主可 edit 提高上限后 resume。
pub(crate) fn plan_goal_round(goal: Option<&GoalCondition>, cancelled: bool) -> GoalRoundDecision {
    let Some(goal) = goal else {
        return GoalRoundDecision::Stop;
    };
    if cancelled || goal.phase != GoalPhase::Active || !goal.auto_continue {
        return GoalRoundDecision::Stop;
    }
    let cap = goal.max_goal_rounds.unwrap_or(DEFAULT_MAX_GOAL_ROUNDS);
    if goal.rounds_started >= cap {
        let mut blocked = goal.clone();
        blocked.phase = GoalPhase::Blocked;
        blocked.auto_continue = false;
        blocked.blocked_reason = Some(GoalBlockedReason {
            code: "round-limit".to_string(),
            message: format!(
                "自动续轮已达上限（{cap} 轮）；可用 /goal resume <更大的最大续轮数> 提高上限后恢复"
            ),
        });
        blocked.revision = goal.revision.saturating_add(1);
        return GoalRoundDecision::LimitReached(blocked);
    }
    let mut updated = goal.clone();
    updated.rounds_started = goal.rounds_started.saturating_add(1);
    let round = updated.rounds_started;
    let mut message = format!(
        "{GOAL_ROUND_MESSAGE_PREFIX} 自动续轮 {round}/{cap}\n\
         目标：{}\n",
        goal.description
    );
    if !goal.success_criteria.is_empty() {
        message.push_str(&format!("成功条件：{}\n", goal.success_criteria.join("；")));
    }
    message.push_str(
        "本轮没有新的用户输入，由目标驱动继续推进。要求：\n\
         1. 以会话中的工具结果与事实为准，先核对剩余工作再动手，不要重复已完成的步骤；\n\
         2. 目标真正达成并验证后，调用 update_goal(action=complete) 再输出最终总结；\n\
         3. 确认无法推进时调用 update_goal(action=blocked, blocked_reason=...)（至少已推进 3 轮）；\n\
         4. 需要用户决策或本轮不宜继续时调用 update_goal(action=pause)，并说明等待什么。",
    );
    GoalRoundDecision::Continue { updated, message }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create(description: &str) -> GoalOperation {
        GoalOperation::Create {
            description: description.to_string(),
            criteria: vec!["测试通过".to_string()],
        }
    }

    fn update(action: Option<GoalAction>, authority: GoalAuthority) -> GoalOperation {
        GoalOperation::Update {
            action,
            description: None,
            criteria: None,
            clear: false,
            blocked_reason: None,
            max_goal_rounds: None,
            auto_continue: None,
            goal_id: None,
            revision: None,
            authority,
        }
    }

    #[test]
    fn create_then_pause_resume_roundtrip() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("修复登录")).unwrap();
        let id = state.as_ref().unwrap().id.clone();
        let receipt = apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Pause), GoalAuthority::DirectHuman),
        )
        .unwrap();
        assert!(receipt.starts_with("已暂停目标"));
        let goal = state.as_ref().unwrap();
        assert_eq!(goal.phase, GoalPhase::Paused);
        assert_eq!(goal.id, id, "生命周期动作不得更换目标 id");
        assert_eq!(goal.revision, 2);
        assert!(!goal.auto_continue);

        // 模型不得 resume 持久暂停
        let err = apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Resume), GoalAuthority::DirectHuman),
        )
        .unwrap_err();
        assert!(err.contains("持久暂停"), "{err}");
        // 宿主可以
        let receipt = apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Resume), GoalAuthority::Host),
        )
        .unwrap();
        assert!(receipt.starts_with("已恢复目标"));
        let goal = state.as_ref().unwrap();
        assert_eq!(goal.phase, GoalPhase::Active);
        assert!(goal.auto_continue, "宿主 resume 重新开启自动续轮");
        assert_eq!(goal.revision, 3);
    }

    #[test]
    fn goal_round_authority_rejects_lifecycle_actions() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("长程任务")).unwrap();
        for action in [GoalAction::Edit, GoalAction::Resume] {
            let err =
                apply_goal_operation(&mut state, &update(Some(action), GoalAuthority::GoalRound))
                    .unwrap_err();
            assert!(err.contains("goal-round"), "{err}");
        }
        assert_eq!(state.as_ref().unwrap().revision, 1, "拒绝不得推进 revision");

        // pause 是让出控制权（只会停止续轮），goal-round 内合法。
        let receipt = apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Pause), GoalAuthority::GoalRound),
        )
        .unwrap();
        assert!(receipt.starts_with("已暂停目标"));
        assert_eq!(state.as_ref().unwrap().phase, GoalPhase::Paused);
        assert!(!state.as_ref().unwrap().auto_continue);
    }

    #[test]
    fn clear_obeys_goal_round_authority_and_revision_cas() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("任务")).unwrap();
        let mut clear = update(None, GoalAuthority::GoalRound);
        if let GoalOperation::Update { clear: value, .. } = &mut clear {
            *value = true;
        }
        let err = apply_goal_operation(&mut state, &clear).unwrap_err();
        assert!(err.contains("goal-round"), "{err}");
        assert!(state.is_some(), "拒绝的 clear 不得删除目标");
        assert_eq!(state.as_ref().unwrap().revision, 1);

        let mut stale = update(None, GoalAuthority::DirectHuman);
        if let GoalOperation::Update {
            clear: value,
            revision,
            ..
        } = &mut stale
        {
            *value = true;
            *revision = Some(99);
        }
        let err = apply_goal_operation(&mut state, &stale).unwrap_err();
        assert!(err.contains("revision 不匹配"), "{err}");
        assert!(state.is_some());
    }

    #[test]
    fn goal_round_cannot_enable_auto_continue() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("长程任务")).unwrap();
        let mut arm = update(Some(GoalAction::Edit), GoalAuthority::GoalRound);
        if let GoalOperation::Update { auto_continue, .. } = &mut arm {
            *auto_continue = Some(true);
        }
        let err = apply_goal_operation(&mut state, &arm).unwrap_err();
        assert!(err.contains("auto_continue"), "{err}");
        assert!(!state.as_ref().unwrap().auto_continue);
        assert_eq!(state.as_ref().unwrap().revision, 1, "拒绝不得推进 revision");

        // 关闭方向不受限（模型只能扩不了权、只能收权）。
        state.as_mut().unwrap().auto_continue = true;
        let mut disarm = update(Some(GoalAction::Edit), GoalAuthority::GoalRound);
        if let GoalOperation::Update { auto_continue, .. } = &mut disarm {
            *auto_continue = Some(false);
        }
        // edit 本身在 goal-round 被拒——关闭续轮的合法通道是 pause。
        let err = apply_goal_operation(&mut state, &disarm).unwrap_err();
        assert!(err.contains("goal-round"), "{err}");
    }

    #[test]
    fn plan_goal_round_lifecycle() {
        // 无目标 / 未开启 / 非 Active / 取消 → Stop
        assert!(matches!(
            plan_goal_round(None, false),
            GoalRoundDecision::Stop
        ));
        let mut state = None;
        apply_goal_operation(&mut state, &create("长程任务")).unwrap();
        assert!(matches!(
            plan_goal_round(state.as_ref(), false),
            GoalRoundDecision::Stop
        ));
        state.as_mut().unwrap().auto_continue = true;
        assert!(matches!(
            plan_goal_round(state.as_ref(), true),
            GoalRoundDecision::Stop
        ));

        // Active + armed → Continue：轮数 +1，revision 不动（预算消耗非语义变更）
        match plan_goal_round(state.as_ref(), false) {
            GoalRoundDecision::Continue { updated, message } => {
                assert_eq!(updated.rounds_started, 1);
                assert_eq!(updated.revision, state.as_ref().unwrap().revision);
                assert!(message.starts_with(GOAL_ROUND_MESSAGE_PREFIX));
                assert!(message.contains("1/256"));
                assert!(message.contains("长程任务"));
                assert!(message.contains("action=complete"));
                assert!(message.contains("action=blocked"));
                assert!(message.contains("action=pause"));
            }
            _ => panic!("Active + auto_continue 应续轮"),
        }

        // 上限耗尽 → Blocked(round-limit)，revision +1，续轮关闭
        state.as_mut().unwrap().max_goal_rounds = Some(2);
        state.as_mut().unwrap().rounds_started = 2;
        match plan_goal_round(state.as_ref(), false) {
            GoalRoundDecision::LimitReached(blocked) => {
                assert_eq!(blocked.phase, GoalPhase::Blocked);
                assert!(!blocked.auto_continue);
                assert_eq!(blocked.blocked_reason.as_ref().unwrap().code, "round-limit");
                assert_eq!(blocked.revision, state.as_ref().unwrap().revision + 1);
            }
            _ => panic!("上限耗尽应置 Blocked"),
        }

        // Paused/Complete 不续轮
        state.as_mut().unwrap().rounds_started = 0;
        state.as_mut().unwrap().phase = GoalPhase::Paused;
        assert!(matches!(
            plan_goal_round(state.as_ref(), false),
            GoalRoundDecision::Stop
        ));
    }

    #[test]
    fn blocked_requires_reason_and_round_threshold_in_goal_round() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("长程任务")).unwrap();
        // 缺 reason 拒绝
        let err = apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Blocked), GoalAuthority::GoalRound),
        )
        .unwrap_err();
        assert!(err.contains("blocked_reason"), "{err}");
        // 轮数不足拒绝
        let mut operation = update(Some(GoalAction::Blocked), GoalAuthority::GoalRound);
        if let GoalOperation::Update { blocked_reason, .. } = &mut operation {
            *blocked_reason = Some("依赖缺失".to_string());
        }
        let err = apply_goal_operation(&mut state, &operation).unwrap_err();
        assert!(err.contains("过早"), "{err}");
        // 达到阈值后放行
        state.as_mut().unwrap().rounds_started = BLOCKED_AFTER_CONSECUTIVE_ROUNDS;
        let receipt = apply_goal_operation(&mut state, &operation).unwrap();
        assert!(receipt.starts_with("已标记目标受阻"));
        let goal = state.as_ref().unwrap();
        assert_eq!(goal.phase, GoalPhase::Blocked);
        assert_eq!(goal.blocked_reason.as_ref().unwrap().message, "依赖缺失");
        assert!(!goal.auto_continue);
    }

    #[test]
    fn direct_human_blocked_allowed_without_rounds() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("任务")).unwrap();
        let mut operation = update(Some(GoalAction::Blocked), GoalAuthority::DirectHuman);
        if let GoalOperation::Update { blocked_reason, .. } = &mut operation {
            *blocked_reason = Some("用户确认无法推进".to_string());
        }
        apply_goal_operation(&mut state, &operation).unwrap();
        assert_eq!(state.as_ref().unwrap().phase, GoalPhase::Blocked);
    }

    #[test]
    fn revision_cas_rejects_stale_writes() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("任务")).unwrap();
        let mut stale = update(None, GoalAuthority::DirectHuman);
        if let GoalOperation::Update { revision, .. } = &mut stale {
            *revision = Some(1);
        }
        apply_goal_operation(&mut state, &stale).unwrap();
        assert_eq!(state.as_ref().unwrap().revision, 2);
        let err = apply_goal_operation(&mut state, &stale).unwrap_err();
        assert!(err.contains("revision 不匹配"), "{err}");
        // goal_id 不匹配同样拒绝
        let mut wrong_id = update(None, GoalAuthority::DirectHuman);
        if let GoalOperation::Update { goal_id, .. } = &mut wrong_id {
            *goal_id = Some("不存在的id".to_string());
        }
        let err = apply_goal_operation(&mut state, &wrong_id).unwrap_err();
        assert!(err.contains("goal_id 不匹配"), "{err}");
    }

    #[test]
    fn resume_rejects_exhausted_rounds_until_cap_raised() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("任务")).unwrap();
        {
            let goal = state.as_mut().unwrap();
            goal.max_goal_rounds = Some(2);
            goal.rounds_started = 2;
            goal.phase = GoalPhase::Blocked;
        }
        let err = apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Resume), GoalAuthority::Host),
        )
        .unwrap_err();
        assert!(err.contains("上限"), "{err}");
        // 编辑提高上限后可恢复
        let mut raise = update(Some(GoalAction::Edit), GoalAuthority::Host);
        if let GoalOperation::Update {
            max_goal_rounds, ..
        } = &mut raise
        {
            *max_goal_rounds = Some(10);
        }
        apply_goal_operation(&mut state, &raise).unwrap();
        apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Resume), GoalAuthority::Host),
        )
        .unwrap();
        assert_eq!(state.as_ref().unwrap().phase, GoalPhase::Active);
    }

    #[test]
    fn resume_can_raise_exhausted_cap_atomically() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("任务")).unwrap();
        {
            let goal = state.as_mut().unwrap();
            goal.max_goal_rounds = Some(2);
            goal.rounds_started = 2;
            goal.phase = GoalPhase::Blocked;
        }
        let mut resume = update(Some(GoalAction::Resume), GoalAuthority::Host);
        if let GoalOperation::Update {
            max_goal_rounds, ..
        } = &mut resume
        {
            *max_goal_rounds = Some(10);
        }
        apply_goal_operation(&mut state, &resume).unwrap();
        let goal = state.as_ref().unwrap();
        assert_eq!(goal.phase, GoalPhase::Active);
        assert_eq!(goal.max_goal_rounds, Some(10));
        assert!(goal.auto_continue);
    }

    #[test]
    fn complete_sets_terminal_and_disarms() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("任务")).unwrap();
        state.as_mut().unwrap().auto_continue = true;
        let receipt = apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Complete), GoalAuthority::GoalRound),
        )
        .unwrap();
        assert!(receipt.starts_with("已完成目标"));
        assert!(receipt.contains("不要再调用工具"), "终态回执须携带收尾指令");
        let goal = state.as_ref().unwrap();
        assert!(goal.completed);
        assert_eq!(goal.phase, GoalPhase::Complete);
        assert!(!goal.auto_continue);
    }

    #[test]
    fn completed_goal_rejects_pause_and_blocked_without_inconsistent_state() {
        let mut state = None;
        apply_goal_operation(&mut state, &create("任务")).unwrap();
        apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Complete), GoalAuthority::DirectHuman),
        )
        .unwrap();
        let before = state.as_ref().unwrap().revision;
        let err = apply_goal_operation(
            &mut state,
            &update(Some(GoalAction::Pause), GoalAuthority::DirectHuman),
        )
        .unwrap_err();
        assert!(err.contains("已完成"), "{err}");
        let mut blocked = update(Some(GoalAction::Blocked), GoalAuthority::DirectHuman);
        if let GoalOperation::Update { blocked_reason, .. } = &mut blocked {
            *blocked_reason = Some("不应覆盖完成态".to_string());
        }
        let err = apply_goal_operation(&mut state, &blocked).unwrap_err();
        assert!(err.contains("已完成"), "{err}");
        let goal = state.as_ref().unwrap();
        assert_eq!(goal.phase, GoalPhase::Complete);
        assert!(goal.completed);
        assert_eq!(goal.revision, before);
    }

    #[test]
    fn fold_replays_lifecycle_deterministically() {
        let operations = vec![
            create("任务A"),
            update(Some(GoalAction::Pause), GoalAuthority::DirectHuman),
            update(Some(GoalAction::Resume), GoalAuthority::Host),
            update(Some(GoalAction::Complete), GoalAuthority::GoalRound),
        ];
        let folded = fold_goal_operations(&operations);
        let goal = folded.condition.expect("折叠应保留目标");
        assert_eq!(goal.phase, GoalPhase::Complete);
        assert_eq!(goal.revision, 4);
        assert_eq!(folded.receipts.len(), 4);
        // 再折叠一次结果一致（确定性重放）
        let again = fold_goal_operations(&operations);
        assert_eq!(again.condition.unwrap().revision, goal.revision);
        assert_eq!(again.receipts, folded.receipts);
    }

    #[test]
    fn legacy_shape_deserializes_to_active_defaults() {
        let legacy = serde_json::json!({
            "id": "old-id",
            "goal_type": "custom",
            "description": "旧目标",
            "success_criteria": ["条件"],
            "max_iterations": 50,
            "evaluation_count": 3,
            "completed": false
        });
        let goal: GoalCondition = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(goal.phase, GoalPhase::Active);
        assert_eq!(goal.revision, 1);
        assert_eq!(goal.rounds_started, 0);
        assert!(!goal.auto_continue);
        assert!(goal.blocked_reason.is_none());
        // 序列化回旧形状：新字段全部缺省不输出，旧快照字节不变。
        // acceptance:null 是既有行为（该字段一直无 skip），不属于本次变更。
        let roundtrip = serde_json::to_value(&goal).unwrap();
        let mut expected = legacy;
        expected["acceptance"] = serde_json::Value::Null;
        assert_eq!(roundtrip, expected);
    }
}
