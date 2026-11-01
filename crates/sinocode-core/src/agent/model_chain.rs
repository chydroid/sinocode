// =============================================================================
// 「让AI自行选择」顺序链的轮转
// =============================================================================
// 语义（用户 2026-10-31 明确要求）：
//   1. 链上配了多少个就按顺序切多少个，一个都不能跳过（含末尾的兜底模型）；
//   2. 兜底模型也不可用时回到链首继续，最多循环 3 轮；
//   3. 3 轮走完仍无可用模型 → 停止任务并报「无可用模型」。
//
// 这里只放纯函数，Agent 状态与事件发送留在 `construct.rs::try_model_recovery`，
// 便于脱离 AgentLoop 直接单测轮转次序。
// =============================================================================

/// 顺序链轮转的最大轮次。第 1 轮从任务开始时的模型算起，
/// 每走完一整条链（含兜底）进入下一轮；第 3 轮走完即耗尽。
pub(crate) const MAX_MODEL_RECOVERY_ROUNDS: u32 = 3;

/// 一次链轮转的结果。
#[derive(Debug)]
pub(crate) enum ChainAdvance {
    /// 切到该模型；`tried` / `round` 是调用方需要写回的新状态
    Switch {
        model: String,
        tried: Vec<String>,
        round: u32,
    },
    /// 第 [`MAX_MODEL_RECOVERY_ROUNDS`] 轮也已走完
    Exhausted { round: u32 },
    /// 链上没有除当前模型之外的可用模型（未配置链 / 只剩一个候选）
    NoAlternative,
}

/// 纯函数：给定顺序链、当前模型、本轮已试过的模型与当前轮次，算出下一个该切的模型。
///
/// - `api_name`：把链项换算成「真正发给 API 的模型名」。设置页保存的链项形如
///   `provider/model`，而运行时记录的当前模型是路由器剥掉前缀后的名字。两边不归一
///   就会「当前模型在链里的位置永远查不到 → 每轮都从链首重找」，且链项永远算没试过，
///   表现为切换只在链首与第二个模型之间打转、后面的模型永远轮不到。
/// - `is_known`：路由器认识的模型（静态目录 ∪ 动态目录）。不认识的发出去必然
///   model_not_found，不该占一整轮预算。
pub(crate) fn advance_model_chain(
    chain: &[String],
    current: &str,
    tried: &[String],
    round: u32,
    api_name: &impl Fn(&str) -> String,
    is_known: &impl Fn(&str) -> bool,
) -> ChainAdvance {
    let cur = api_name(current);
    let known: Vec<&String> = chain.iter().filter(|m| is_known(m)).collect();
    if known.is_empty() {
        return ChainAdvance::NoAlternative;
    }

    let untried = |m: &String| {
        let key = api_name(m);
        key != cur && !tried.contains(&key)
    };

    // 本轮：从当前模型在链里的位置往后找第一个没试过的。
    // 当前模型不在链上（例如已被静默回退成默认提供商的模型）时从链首开始。
    let start = known
        .iter()
        .rposition(|m| api_name(m) == cur)
        .map(|i| i + 1)
        .unwrap_or(0);
    if let Some(model) = known.iter().skip(start).find(|m| untried(m)) {
        let mut next_tried = tried.to_vec();
        if !next_tried.contains(&cur) {
            next_tried.push(cur.clone());
        }
        return ChainAdvance::Switch {
            model: (*model).clone(),
            tried: next_tried,
            round,
        };
    }

    // 本轮（含兜底）已走完 → 回卷到链首开下一轮；第 3 轮走完则耗尽
    if round >= MAX_MODEL_RECOVERY_ROUNDS {
        return ChainAdvance::Exhausted { round };
    }
    match known.iter().find(|m| api_name(m) != cur) {
        // 新一轮重新计预算：账本清空。当前模型本身已由 `api_name(m) != cur`
        // 排除，不必留在账本里——留着会让它在新的一轮中被跳过，实测第 3 轮
        // 就是因此漏掉了链上的一个模型。
        Some(model) => ChainAdvance::Switch {
            model: (*model).clone(),
            tried: Vec::new(),
            round: round + 1,
        },
        None => ChainAdvance::NoAlternative,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试口径：链项形如 `provider/model`，`api_name` 剥掉已注册提供商前缀，
    /// 与路由器发给 API 的模型名一致
    fn api_name(m: &str) -> String {
        m.strip_prefix("magpie/").unwrap_or(m).to_string()
    }

    fn chain(models: &[&str]) -> Vec<String> {
        models.iter().map(|m| m.to_string()).collect()
    }

    fn always_known(_: &str) -> bool {
        true
    }

    /// 核心回归：当前模型是剥了前缀的裸名，也必须认得出它在链里的位置并往后推进，
    /// 四个模型 + 兜底要能依次切完（此前只会反复切回链首，第 3、4 个永远轮不到）。
    #[test]
    fn walks_the_whole_chain_even_when_names_are_prefixed() {
        let list = chain(&[
            "magpie/zcode/GLM-5.3-Flash",
            "magpie/dots3/dots3-note-prev",
            "magpie/workbuddy/deepseek-v4.1-flash",
            "magpie/trae-cn/deepseek-v4.1-flash",
            "agnes-3.0-flash",
        ]);

        let mut tried: Vec<String> = Vec::new();
        let mut round = 1;
        // 首轮路由用的是链首，故当前模型从裸名 GLM-5.3-Flash 开始
        let mut current = "zcode/GLM-5.3-Flash".to_string();
        let mut visits = Vec::new();

        // 链有 5 项，第 1 轮最多推进 4 次（链首之后每一项一次）
        for _ in 0..4 {
            let next =
                match advance_model_chain(&list, &current, &tried, round, &api_name, &always_known)
                {
                    ChainAdvance::Switch {
                        model,
                        tried: t,
                        round: r,
                    } => {
                        tried = t;
                        round = r;
                        model
                    }
                    other => panic!("第 1 轮应能继续推进，实际得到 {:?}", other),
                };
            visits.push(api_name(&next));
            current = api_name(&next);
        }

        assert_eq!(
            visits,
            vec![
                "dots3/dots3-note-prev".to_string(),
                "workbuddy/deepseek-v4.1-flash".to_string(),
                "trae-cn/deepseek-v4.1-flash".to_string(),
                "agnes-3.0-flash".to_string(),
            ],
            "必须按顺序把链上每一个模型（含兜底）都切到"
        );
        assert_eq!(round, 1, "第 1 轮还没走完，不应提前进轮");
    }

    /// 兜底也失败后回到链首，轮次 +1，并清空本轮账本重新开始
    #[test]
    fn wraps_back_to_chain_head_after_the_fallback() {
        let list = chain(&["magpie/a", "magpie/b", "fallback-x"]);
        let tried = vec!["a".to_string(), "b".to_string(), "fallback-x".to_string()];
        // 当前在兜底（链尾）→ 往后已无未试项 → 进第 2 轮并从链首开始
        match advance_model_chain(&list, "fallback-x", &tried, 1, &api_name, &always_known) {
            ChainAdvance::Switch {
                model,
                tried: fresh,
                round,
            } => {
                assert_eq!(model, "magpie/a");
                assert_eq!(round, 2);
                assert!(
                    fresh.is_empty(),
                    "新一轮必须重新计预算，否则上一轮失败过的模型会被整轮跳过"
                );
            }
            _ => panic!("兜底失败后应回卷到链首并进入下一轮"),
        }
    }

    /// 第 3 轮走完后报耗尽，而不是无限循环
    #[test]
    fn stops_after_three_rounds() {
        let list = chain(&["magpie/a", "magpie/b"]);
        let tried = vec!["a".to_string(), "b".to_string()];
        match advance_model_chain(&list, "b", &tried, 3, &api_name, &always_known) {
            ChainAdvance::Exhausted { round } => assert_eq!(round, 3),
            _ => panic!("第 3 轮走完必须判定无可用模型"),
        }
    }

    /// 目录里不认识的模型跳过，但顺序仍按链往下走（不能因为一项未知就退回链首）
    #[test]
    fn skips_unknown_models_without_resetting_progress() {
        let list = chain(&["magpie/a", "magpie/ghost", "magpie/c"]);
        match advance_model_chain(&list, "a", &[], 1, &api_name, &|m| m != "magpie/ghost") {
            ChainAdvance::Switch { model, .. } => assert_eq!(model, "magpie/c"),
            _ => panic!("未知模型应被跳过并继续切到第三个"),
        }
    }

    /// 链上只有当前模型自己：没有备选，直接判定无备选
    #[test]
    fn reports_no_alternative_for_single_item_chain() {
        let list = chain(&["magpie/a"]);
        assert!(matches!(
            advance_model_chain(&list, "a", &[], 1, &api_name, &always_known),
            ChainAdvance::NoAlternative
        ));
    }
}
