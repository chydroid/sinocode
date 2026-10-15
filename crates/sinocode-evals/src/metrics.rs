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

    EvalMetrics {
        steps,
        input_tokens,
        output_tokens,
        total_tokens: input_tokens + output_tokens,
        tool_calls,
        tool_failures,
        tool_error_rate,
        elapsed_ms,
    }
}
