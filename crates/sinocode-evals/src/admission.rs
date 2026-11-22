// =============================================================================
// sinocode-evals - 任务准入与复筛（E4）
// =============================================================================
//
// 准入（admission）：在花 rollout 预算之前，用**静态检查**挡掉结构性坏任务。
// 复筛（screening）：跑完之后按组内通过率判断任务有没有区分度——全过（太容易）
// 和全不过（太难）都无法提供梯度信号，需要从训练/门禁集里降级。
//
// 两个函数都有真实消费点：
// - `admit_suite` 由 `runner::run_suite_with_config` 在 `SINOCODE_EVAL_ADMISSION=1` 时调用；
// - `screen_scores` 由 `metrics::EvalReport::to_markdown` 渲染分组通过率时调用。
// =============================================================================

use crate::case::EvalCase;
use std::collections::BTreeMap;

/// 问题严重级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    /// 直接拒绝，不执行
    Reject,
    /// 允许执行，但值得提醒（多半是判据太弱）
    Warn,
}

/// 一条准入问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionIssue {
    pub kind: IssueKind,
    /// 固定规则 id，便于 CI 里按规则统计/豁免
    pub rule: &'static str,
    pub detail: String,
}

/// 单个任务的准入结论。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdmissionVerdict {
    pub issues: Vec<AdmissionIssue>,
}

impl AdmissionVerdict {
    /// 没有 Reject 级问题即视为通过。
    pub fn admitted(&self) -> bool {
        !self.issues.iter().any(|i| i.kind == IssueKind::Reject)
    }

    pub fn rejects(&self) -> impl Iterator<Item = &AdmissionIssue> {
        self.issues.iter().filter(|i| i.kind == IssueKind::Reject)
    }

    /// 供报告/日志用的一句话结论。
    pub fn summary(&self) -> String {
        if self.issues.is_empty() {
            return "通过".to_string();
        }
        let parts: Vec<String> = self
            .issues
            .iter()
            .map(|i| {
                let tag = if i.kind == IssueKind::Reject {
                    "拒绝"
                } else {
                    "提醒"
                };
                format!("[{tag}:{}] {}", i.rule, i.detail)
            })
            .collect();
        parts.join("；")
    }
}

/// 判定 fixture 路径是否安全：必须是**相对**路径且不含 `..`。
///
/// 离线 case 在临时目录里写 fixture；绝对路径或 `../` 会写到 tempdir 之外，
/// 等于把评测变成"往用户磁盘任意位置写文件"。
fn fixture_path_is_safe(rel: &str) -> bool {
    if rel.trim().is_empty() {
        return false;
    }
    let normalized = rel.replace('\\', "/");
    if normalized.starts_with('/') {
        return false;
    }
    // Windows 盘符（C:/...）
    if normalized.len() > 1 && normalized.as_bytes()[1] == b':' {
        return false;
    }
    !normalized.split('/').any(|seg| seg == "..")
}

/// 单个任务的结构性准入检查（不含跨任务去重）。
pub fn admit_case(case: &EvalCase) -> AdmissionVerdict {
    let mut issues = Vec::new();

    if case.id.trim().is_empty() {
        issues.push(AdmissionIssue {
            kind: IssueKind::Reject,
            rule: "empty_id",
            detail: "任务 id 为空：报告无法关联、无法做 CI 比对".to_string(),
        });
    }
    if case.prompt.trim().is_empty() {
        issues.push(AdmissionIssue {
            kind: IssueKind::Reject,
            rule: "empty_prompt",
            detail: "prompt 为空：Agent 没有可执行的任务".to_string(),
        });
    }
    if case.turns.is_empty() {
        issues.push(AdmissionIssue {
            kind: IssueKind::Reject,
            rule: "no_scripted_turns",
            detail: "没有任何脚本化响应：provider 第一轮就会报轮次耗尽".to_string(),
        });
    }
    for (rel, _) in &case.fixture_files {
        if !fixture_path_is_safe(rel) {
            issues.push(AdmissionIssue {
                kind: IssueKind::Reject,
                rule: "unsafe_fixture_path",
                detail: format!("fixture 路径 '{rel}' 不是安全相对路径（绝对路径或含 '..'）"),
            });
        }
    }
    // 判据太弱：既没有明确期望错误，又声明不要求正常收尾——通过与否全靠运气。
    if !case.expect.expect_done && case.expect.expect_error_contains.is_none() {
        issues.push(AdmissionIssue {
            kind: IssueKind::Warn,
            rule: "weak_verdict",
            detail: "expect_done=false 且未声明 expect_error_contains：终态无法判定".to_string(),
        });
    }

    AdmissionVerdict { issues }
}

/// 整套任务的准入检查：在单个任务检查之上加 id 去重。
///
/// 返回与输入**等长、同序**的结论，调用方按下标对应即可。
pub fn admit_suite(cases: &[EvalCase]) -> Vec<AdmissionVerdict> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut verdicts: Vec<AdmissionVerdict> = cases.iter().map(admit_case).collect();

    for (idx, case) in cases.iter().enumerate() {
        let id = case.id.as_str();
        if id.trim().is_empty() {
            continue;
        }
        if let Some(first) = seen.get(id) {
            verdicts[idx].issues.push(AdmissionIssue {
                kind: IssueKind::Reject,
                rule: "duplicate_id",
                detail: format!("id '{id}' 与第 {} 个任务重复（副作用会互相串）", first + 1),
            });
        } else {
            seen.insert(id, idx);
        }
    }

    verdicts
}

/// 组内通过率的区分度判定（复筛）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreeningVerdict {
    /// 全组通过：没有梯度信号，任务太简单
    TooEasy,
    /// 全组未通过：没有梯度信号，任务太难或判据坏了
    TooHard,
    /// 有通过也有不通过：可用于训练/门禁
    Discriminating,
    /// 已评分样本不足 2 个，无法判断
    InsufficientData,
}

impl ScreeningVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            ScreeningVerdict::TooEasy => "太简单",
            ScreeningVerdict::TooHard => "太难",
            ScreeningVerdict::Discriminating => "适中",
            ScreeningVerdict::InsufficientData => "样本不足",
        }
    }
}

/// 按组内分数判定区分度。`None` 视为未评分，不参与统计。
pub fn screen_scores(scores: &[Option<f64>]) -> ScreeningVerdict {
    let scored: Vec<f64> = scores.iter().filter_map(|s| *s).collect();
    if scored.len() < 2 {
        return ScreeningVerdict::InsufficientData;
    }
    let passed = scored.iter().filter(|s| **s >= 1.0).count();
    if passed == scored.len() {
        ScreeningVerdict::TooEasy
    } else if passed == 0 {
        ScreeningVerdict::TooHard
    } else {
        ScreeningVerdict::Discriminating
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::case::{Expectations, ScriptedTurn};

    fn case(id: &str) -> EvalCase {
        EvalCase {
            id: id.to_string(),
            description: "d".to_string(),
            prompt: "do something".to_string(),
            fixture_files: Vec::new(),
            turns: vec![ScriptedTurn {
                text: "ok".to_string(),
                tool_calls: Vec::new(),
                prompt_tokens: 100,
                completion_tokens: 50,
            }],
            // 注意：`Expectations` 的 Rust 侧 `Default` 是 false，而 serde 缺省是
            // true（`default_true`），测试里显式写 true 才与 TOML 反序列化口径一致。
            expect: Expectations {
                expect_done: true,
                ..Expectations::default()
            },
        }
    }

    #[test]
    fn admits_a_normal_case() {
        let verdict = admit_case(&case("a"));
        assert!(verdict.admitted(), "{}", verdict.summary());
        assert!(verdict.issues.is_empty(), "{}", verdict.summary());
    }

    #[test]
    fn rejects_empty_prompt_and_turns() {
        let mut c = case("a");
        c.prompt = "  ".to_string();
        c.turns.clear();
        let verdict = admit_case(&c);
        assert!(!verdict.admitted());
        let rules: Vec<&str> = verdict.rejects().map(|i| i.rule).collect();
        assert!(rules.contains(&"empty_prompt"));
        assert!(rules.contains(&"no_scripted_turns"));
    }

    #[test]
    fn rejects_escaping_fixture_paths() {
        for bad in ["../evil.txt", "/etc/passwd", "C:/Windows/x", "a/../../b"] {
            let mut c = case("a");
            c.fixture_files = vec![(bad.to_string(), "x".to_string())];
            let verdict = admit_case(&c);
            assert!(
                !verdict.admitted(),
                "路径 '{bad}' 应被拒绝，实际：{}",
                verdict.summary()
            );
        }
        // 正常相对路径必须放行
        let mut ok = case("b");
        ok.fixture_files = vec![("src/main.rs".to_string(), "x".to_string())];
        assert!(admit_case(&ok).admitted());
    }

    #[test]
    fn rejects_duplicate_ids_and_points_at_first() {
        let cases = vec![case("dup"), case("other"), case("dup")];
        let verdicts = admit_suite(&cases);
        assert_eq!(verdicts.len(), 3);
        assert!(verdicts[0].admitted());
        assert!(verdicts[1].admitted());
        assert!(!verdicts[2].admitted());
        assert!(verdicts[2].summary().contains("第 1 个任务"));
    }

    #[test]
    fn warns_on_weak_verdict_without_rejecting() {
        let mut c = case("a");
        c.expect.expect_done = false;
        let verdict = admit_case(&c);
        assert!(verdict.admitted(), "弱判据只提醒不拒绝");
        assert_eq!(verdict.issues.len(), 1);
        assert_eq!(verdict.issues[0].rule, "weak_verdict");
        assert_eq!(verdict.issues[0].kind, IssueKind::Warn);
    }

    #[test]
    fn screening_classifies_groups() {
        assert_eq!(
            screen_scores(&[Some(1.0), Some(1.0), Some(1.0)]),
            ScreeningVerdict::TooEasy
        );
        assert_eq!(
            screen_scores(&[Some(0.0), Some(0.0)]),
            ScreeningVerdict::TooHard
        );
        assert_eq!(
            screen_scores(&[Some(1.0), Some(0.0), None]),
            ScreeningVerdict::Discriminating
        );
        // 未评分不参与统计
        assert_eq!(
            screen_scores(&[Some(1.0), None, None]),
            ScreeningVerdict::InsufficientData
        );
        assert_eq!(screen_scores(&[]), ScreeningVerdict::InsufficientData);
    }
}
