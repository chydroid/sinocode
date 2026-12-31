// =============================================================================
// sinocode-evals - 评测 canary（E4）
// =============================================================================
//
// canary 的定义是「**故意很小、已知必须通过**」：它不是覆盖面最大的套件，
// 而是每次提交都跑得起、几秒内就能判定 harness 有没有被改坏的那一小撮用例。
//
// 与 `offline_suite` 的两点区别：
// 1. 规模小到可以当 smoke gate（3 个用例，覆盖写文件 / 改文件 / 纯文本收尾）；
// 2. 失败即**硬失败**——canary 只放确定性的用例，任何一条不通过都说明回归，
//    不接受「偶发」解释。
//
// 真实消费点：CLI `sinocode eval canary`（`handle_eval`），CI 与本地自检共用。
// =============================================================================

use crate::case::EvalCase;
use crate::metrics::EvalReport;
use crate::tasks::{create_then_read_case, edit_file_case, no_tool_answer_case};

/// canary 用例集：写 + 改 + 纯文本收尾，覆盖工具主链路与无工具退路。
///
/// 刻意直接调用构造函数而**不是**按 id 过滤 `offline_suite`——构造函数是编译期
/// 存在的，任务被改名/删掉会直接编译失败；按字符串 id 过滤只会在运行时静默
/// 变成空套件，那等于 canary 什么都没检查还报「通过」。
pub fn canary_suite() -> Vec<EvalCase> {
    vec![
        create_then_read_case(),
        edit_file_case(),
        no_tool_answer_case(),
    ]
}

/// 一条 canary 失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanaryFailure {
    pub case_id: String,
    /// 人可读的失败原因（运行级错误优先，其次失败断言名）
    pub reason: String,
}

/// canary 判定结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CanaryReport {
    pub total: usize,
    pub passed: usize,
    pub failures: Vec<CanaryFailure>,
}

impl CanaryReport {
    /// 全过且确实跑了用例才算通过——零用例的"通过"是假通过。
    pub fn is_ok(&self) -> bool {
        self.total > 0 && self.passed == self.total
    }

    /// 一句话结论，供 CLI 输出与日志使用。
    pub fn summary(&self) -> String {
        if self.total == 0 {
            return "canary 未执行任何用例（套件为空，不能视为通过）".to_string();
        }
        if self.is_ok() {
            return format!("canary 全部通过（{}/{}）", self.passed, self.total);
        }
        let mut text = format!(
            "canary 失败 {}/{}：\n",
            self.total - self.passed,
            self.total
        );
        for failure in &self.failures {
            text.push_str(&format!("  - {}: {}\n", failure.case_id, failure.reason));
        }
        text.trim_end().to_string()
    }
}

/// 从评测报告判定 canary 是否通过。
///
/// 失败原因按「运行级错误 → 致命原因 → 失败断言 → 兜底」取值：运行级错误（脚本耗尽、
/// panic、超时）才是最常见的 canary 失败形态，只说「断言失败」会掩盖真正原因。
/// `capture_fatal_reason` 命中时 `score=None`（unscored）但 `success` 仍可能为 true，
/// canary 不得把它当成通过。
pub fn evaluate(report: &EvalReport) -> CanaryReport {
    let mut failures = Vec::new();
    let mut passed = 0usize;
    for case in &report.cases {
        // capture_fatal_reason（如训练样本非法、轨迹读取失败）会把 score 置为 None
        // 并把原因写入 error，但 success 仍为 true；这类 rollout 必须判为失败。
        if case.success && case.score.is_some() {
            passed += 1;
            continue;
        }
        let reason = if let Some(err) = case.error.as_deref() {
            err.to_string()
        } else if let Some(check) = case.checks.iter().find(|c| !c.passed) {
            format!("断言 {} 失败（{}）", check.name, check.detail)
        } else if case.score.is_none() {
            "未评分（score=None）".to_string()
        } else {
            "未通过（无错误信息、无失败断言）".to_string()
        };
        failures.push(CanaryFailure {
            case_id: case.case_id.clone(),
            reason,
        });
    }
    CanaryReport {
        total: report.cases.len(),
        passed,
        failures,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{CaseOutcome, CheckResult, EvalMetrics};

    fn outcome(
        id: &str,
        success: bool,
        error: Option<&str>,
        check: Option<(&str, bool)>,
    ) -> CaseOutcome {
        CaseOutcome {
            case_id: id.to_string(),
            description: "d".to_string(),
            success,
            metrics: EvalMetrics::default(),
            score: success.then_some(1.0),
            advantage: None,
            group_id: None,
            checks: check
                .map(|(name, passed)| {
                    vec![CheckResult {
                        name: name.to_string(),
                        passed,
                        detail: "细节".to_string(),
                    }]
                })
                .unwrap_or_default(),
            error: error.map(str::to_string),
            transcript: Default::default(),
        }
    }

    #[test]
    fn all_passed_is_ok() {
        let report = EvalReport::from_outcomes(vec![outcome("a", true, None, None)]);
        let canary = evaluate(&report);
        assert!(canary.is_ok());
        assert_eq!(canary.passed, 1);
        assert!(canary.summary().contains("全部通过"));
    }

    #[test]
    fn fatal_reason_with_success_true_is_failure() {
        // capture_fatal_reason 命中时 runner.rs 保持 success=true、score=None，
        // 并把致命原因写进 error；canary 只看 success 会误报通过。
        let mut case = outcome(
            "a",
            true,
            Some("第 1 轮训练样本非法（该 rollout 降为未评分）"),
            None,
        );
        case.score = None;
        let report = EvalReport::from_outcomes(vec![case]);
        let canary = evaluate(&report);
        assert!(!canary.is_ok());
        assert_eq!(canary.passed, 0);
        assert_eq!(canary.failures.len(), 1);
        assert_eq!(
            canary.failures[0].reason,
            "第 1 轮训练样本非法（该 rollout 降为未评分）"
        );
        assert!(canary.summary().contains("训练样本非法"));
    }

    #[test]
    fn unscored_success_without_error_is_failure() {
        let mut case = outcome("a", true, None, None);
        case.score = None;
        let report = EvalReport::from_outcomes(vec![case]);
        let canary = evaluate(&report);
        assert!(!canary.is_ok());
        assert_eq!(canary.failures[0].reason, "未评分（score=None）");
    }

    #[test]
    fn runtime_error_is_reported_as_reason() {
        let report = EvalReport::from_outcomes(vec![outcome(
            "a",
            false,
            Some("脚本响应已耗尽"),
            Some(("tool_sequence", false)),
        )]);
        let canary = evaluate(&report);
        assert!(!canary.is_ok());
        assert_eq!(canary.failures.len(), 1);
        // 运行级错误优先于断言，避免掩盖真正原因
        assert_eq!(canary.failures[0].reason, "脚本响应已耗尽");
        assert!(canary.summary().contains("脚本响应已耗尽"));
    }

    #[test]
    fn failed_check_is_reported_when_no_runtime_error() {
        let report = EvalReport::from_outcomes(vec![outcome(
            "a",
            false,
            None,
            Some(("tool_sequence", false)),
        )]);
        let canary = evaluate(&report);
        assert!(!canary.is_ok());
        assert!(canary.failures[0].reason.contains("tool_sequence"));
    }

    /// 零用例不能算通过——否则套件被清空时 canary 会「静默变绿」。
    #[test]
    fn empty_suite_is_not_ok() {
        let report = EvalReport::from_outcomes(Vec::new());
        let canary = evaluate(&report);
        assert!(!canary.is_ok());
        assert!(canary.summary().contains("不能视为通过"));
    }

    #[test]
    fn canary_suite_has_stable_ids() {
        let suite = canary_suite();
        assert_eq!(suite.len(), 3);
        let ids: Vec<&str> = suite.iter().map(|c| c.id.as_str()).collect();
        assert!(ids.contains(&"fs-create-then-read"), "实际: {ids:?}");
        assert!(ids.contains(&"fs-edit-file"), "实际: {ids:?}");
        assert!(ids.contains(&"fs-no-tool-answer"), "实际: {ids:?}");
        // 用例必须自带脚本轮次，否则运行时会因轮次耗尽而失败（canary 自身不能是坏用例）
        assert!(suite.iter().all(|c| !c.turns.is_empty()));
        // 且必须能通过准入检查
        for case in &suite {
            let verdict = crate::admission::admit_case(case);
            assert!(verdict.admitted(), "{}: {}", case.id, verdict.summary());
        }
    }
}
