// =============================================================================
// sinocode-evals - 指标与报告
// =============================================================================
// 五项核心指标：成功率（跨 case）、推理步数、token、工具错误率、耗时。
// 指标全部可从 Transcript 纯函数复算（离线重放一致性的保证）。
// =============================================================================

use crate::transcript::{Transcript, TranscriptEventKind};
use serde::{Deserialize, Serialize};

/// 单个 case 的运行指标
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EvalMetrics {
    /// 推理迭代次数（InferenceStart 计数）
    pub steps: usize,
    /// 输入 token 合计
    pub input_tokens: u64,
    /// 输出 token 合计
    pub output_tokens: u64,
    /// 总 token
    pub total_tokens: u64,
    /// 工具调用总次数
    pub tool_calls: usize,
    /// 失败的工具调用次数
    pub tool_failures: usize,
    /// 工具错误率（失败/总调用，无调用时为 0）
    pub tool_error_rate: f64,
    /// 总耗时（毫秒，转录末事件时间戳）
    pub elapsed_ms: u64,
    /// 正确性门控的工具效率分（借鉴 HF harness adapters 配方，TT-001）
    ///
    /// 由 `compute_metrics` 从转录纯函数复算，取值见
    /// `sinocode_core::harness_intel::EfficiencySnapshot`。`Default` 下为 None，
    /// 保证历史 JSON 报告的反序列化兼容。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efficiency: Option<sinocode_core::harness_intel::EfficiencySnapshot>,
}

/// 单条断言结果
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CheckResult {
    /// 断言名
    pub name: String,
    /// 是否通过
    pub passed: bool,
    /// 细节（实际值/失败原因）
    pub detail: String,
}

impl CheckResult {
    pub fn passed(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            detail: detail.into(),
            passed: true,
        }
    }

    pub fn failed(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            detail: detail.into(),
            passed: false,
        }
    }
}

/// 单个 case 的运行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaseOutcome {
    pub case_id: String,
    pub description: String,
    pub success: bool,
    pub metrics: EvalMetrics,
    pub checks: Vec<CheckResult>,
    /// 运行级错误（脚本耗尽/Agent panic 等），不参与断言命名
    pub error: Option<String>,
    pub transcript: Transcript,
}

/// 整次评估的报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalReport {
    pub cases: Vec<CaseOutcome>,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    /// 0.0..=1.0
    pub success_rate: f64,
}

impl EvalReport {
    pub fn from_outcomes(cases: Vec<CaseOutcome>) -> Self {
        let total = cases.len();
        let passed = cases.iter().filter(|c| c.success).count();
        let failed = total - passed;
        let success_rate = if total > 0 {
            passed as f64 / total as f64
        } else {
            0.0
        };
        Self {
            cases,
            total,
            passed,
            failed,
            success_rate,
        }
    }

    /// 全部通过（CI 门禁语义）
    pub fn all_passed(&self) -> bool {
        self.failed == 0
    }

    pub fn to_json(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// 渲染 Markdown 摘要
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        md.push_str("# SinoCode 离线评估报告\n\n");
        md.push_str(&format!(
            "- 用例：{total}，通过：{passed}，失败：{failed}，成功率：{rate:.1}%\n\n",
            total = self.total,
            passed = self.passed,
            failed = self.failed,
            rate = self.success_rate * 100.0
        ));
        for case in &self.cases {
            let mark = if case.success { "PASS" } else { "FAIL" };
            md.push_str(&format!(
                "## [{mark}] {id} — {desc}\n\n",
                id = case.case_id,
                desc = case.description
            ));
            if let Some(err) = &case.error {
                md.push_str(&format!("> 运行错误：{err}\n\n"));
            }
            let m = &case.metrics;
            md.push_str(&format!(
                "- 步数：{steps}；token：{tokens}（入 {in_tok} / 出 {out_tok}）；工具：{tools} 次（失败 {fail}，错误率 {rate:.0}%）；耗时 {elapsed}ms\n",
                steps = m.steps,
                tokens = m.total_tokens,
                in_tok = m.input_tokens,
                out_tok = m.output_tokens,
                tools = m.tool_calls,
                fail = m.tool_failures,
                rate = m.tool_error_rate * 100.0,
                elapsed = m.elapsed_ms
            ));
            // TT-001: 正确性门控效率分（只在 runner 计算后可观测）
            if let Some(eff) = &m.efficiency {
                md.push_str(&format!(
                    "- 效率：工具效率 {tool_eff:.0}%（预算 {budget} 次），门控得分 {gated:.3}（成功={ok}，仅在成功且有成功工具调用时计分）\n",
                    tool_eff = eff.tool_efficiency * 100.0,
                    budget = eff.tool_budget,
                    gated = eff.gated_efficiency,
                    ok = eff.success,
                ));
            }
            for check in &case.checks {
                let mark = if check.passed { "✓" } else { "✗" };
                md.push_str(&format!(
                    "  - {mark} {name}: {detail}\n",
                    name = check.name,
                    detail = check.detail
                ));
            }
            md.push('\n');
        }
        md
    }
}

/// 从转录纯函数复算指标
pub fn compute_metrics(transcript: &Transcript) -> EvalMetrics {
    let mut steps = 0usize;
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut tool_calls = 0usize;
    let mut tool_failures = 0usize;
    let mut tool_results = 0usize;
    let mut elapsed_ms = 0u64;
    // TT-001: 终态决定正确性门控。转录以 Done 正常收尾视为成功，Error 或缺终态视为失败。
    let mut ended_done = false;

    for event in &transcript.events {
        elapsed_ms = event.elapsed_ms;
        match &event.kind {
            TranscriptEventKind::InferenceStart { .. } => steps += 1,
            TranscriptEventKind::InferenceComplete {
                prompt_tokens,
                completion_tokens,
                ..
            } => {
                input_tokens += prompt_tokens.unwrap_or(0) as u64;
                output_tokens += completion_tokens.unwrap_or(0) as u64;
            }
            TranscriptEventKind::ToolCall { .. } => tool_calls += 1,
            TranscriptEventKind::ToolResult { success, .. } => {
                tool_results += 1;
                if !success {
                    tool_failures += 1;
                }
            }
            TranscriptEventKind::Done { .. } => ended_done = true,
            TranscriptEventKind::Error { .. } => ended_done = false,
            _ => {}
        }
    }

    // 错误率以工具结果为分母（一次调用必然产生一次结果；二者理论上相等）
    let denominator = tool_results.max(tool_calls);
    let tool_error_rate = if denominator > 0 {
        tool_failures as f64 / denominator as f64
    } else {
        0.0
    };

    // TT-001: 从转录复算正确性门控效率分——纯函数、可离线重放一致。
    // 成功工具调用数用「总调用 - 失败」估算（转录中每次调用都有对应结果）。
    let successful_calls = tool_calls.saturating_sub(tool_failures) as u32;
    let efficiency = Some(sinocode_core::harness_intel::efficiency_snapshot(
        ended_done,
        tool_calls as u32,
        successful_calls,
        sinocode_core::harness_intel::DEFAULT_TOOL_BUDGET,
    ));

    EvalMetrics {
        steps,
        input_tokens,
        output_tokens,
        total_tokens: input_tokens + output_tokens,
        tool_calls,
        tool_failures,
        tool_error_rate,
        elapsed_ms,
        efficiency,
    }
}

impl EvalMetrics {
    /// 以调用方判定的成功口径重算「正确性门控」效率分（TT-001）。
    ///
    /// **仅供离线分析/自定义 harness 使用**：`success` 由调用方注入（如
    /// CaseOutcome 的断言结果）。生产 runner **刻意不调用**本方法——断言级
    /// success 无法从转录复算，覆写会破坏「JSONL 写出 → 读回 → 指标一致」
    /// 的重放契约；生产口径统一走 `compute_metrics` 的终态（Done/Error）门控。
    /// 效率分的硬门控不变：失败或零成功工具调用时恒为 0（TRL 原式漏洞的加固）。
    pub fn with_efficiency(mut self, success: bool, budget: u32) -> Self {
        let successful = self.tool_calls.saturating_sub(self.tool_failures) as u32;
        self.efficiency = Some(sinocode_core::harness_intel::efficiency_snapshot(
            success,
            self.tool_calls as u32,
            successful,
            budget,
        ));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_efficiency_is_correctness_gated() {
        // 失败任务：效率分必须为 0，杜绝零调用瞎猜拿满分
        let failed = EvalMetrics {
            steps: 1,
            tool_calls: 0,
            tool_failures: 0,
            ..Default::default()
        }
        .with_efficiency(false, 15);
        let eff = failed.efficiency.expect("应带效率快照");
        assert!(!eff.success);
        assert_eq!(eff.gated_efficiency, 0.0);

        // 成功 + 有成功工具调用：效率分 > 0
        let passed = EvalMetrics {
            steps: 3,
            tool_calls: 2,
            tool_failures: 0,
            ..Default::default()
        }
        .with_efficiency(true, 15);
        let eff = passed.efficiency.expect("应带效率快照");
        assert!(eff.gated_efficiency > 0.0);
        assert!((eff.tool_efficiency - (1.0 - 2.0 / 15.0)).abs() < 1e-9);
    }

    #[test]
    fn report_renders_efficiency_line() {
        let m = EvalMetrics {
            steps: 2,
            tool_calls: 1,
            ..Default::default()
        }
        .with_efficiency(true, 15);
        let report = EvalReport::from_outcomes(vec![CaseOutcome {
            case_id: "t".into(),
            description: "d".into(),
            success: true,
            metrics: m,
            checks: vec![],
            error: None,
            transcript: crate::transcript::Transcript { events: vec![] },
        }]);
        let md = report.to_markdown();
        assert!(md.contains("效率"), "报告应展示效率分:\n{md}");
        assert!(md.contains("门控得分"), "报告应展示门控得分:\n{md}");
    }

    #[test]
    fn legacy_metrics_without_efficiency_still_renders() {
        // 未计算效率的指标（如历史 JSON 反序列化）不应 panic
        let m = EvalMetrics::default();
        assert!(m.efficiency.is_none());
        let report = EvalReport::from_outcomes(vec![CaseOutcome {
            case_id: "t".into(),
            description: "d".into(),
            success: false,
            metrics: m,
            checks: vec![],
            error: None,
            transcript: crate::transcript::Transcript { events: vec![] },
        }]);
        let md = report.to_markdown();
        assert!(md.contains("# SinoCode 离线评估报告"));
        assert!(!md.contains("门控得分"));
    }
}
