// 从评估报告 JSON + full trace 侧车文件导出可训练 JSONL。
//
// 用法：
//   cargo run -p sinocode-evals --example export_trace -- \
//       report.json ./training-traces
//   SINOCODE_TRACE_FULL=1 跑评估后才有完整 token id/logprob/loss_mask。

use anyhow::{Context, Result};
use sinocode_evals::{export_training_traces, EvalReport, ExportOptions};
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let report_path = PathBuf::from(args.next().context("缺少 report.json 路径")?);
    let out_dir = PathBuf::from(args.next().unwrap_or_else(|| "training-traces".to_string()));
    let redact = !std::env::var("SINOCODE_ALLOW_UNREDACTED_EXPORT")
        .map(|v| v == "1")
        .unwrap_or(false);

    let text = std::fs::read_to_string(&report_path)
        .with_context(|| format!("读取报告失败: {}", report_path.display()))?;
    let report: EvalReport = serde_json::from_str(&text).context("报告 JSON 解析失败")?;
    let summary = export_training_traces(
        &report,
        &ExportOptions {
            out_dir: out_dir.clone(),
            redact,
        },
    )?;
    println!(
        "导出完成: files={} turns={} redactions={} unscored={} skipped_invalid={} out={}",
        summary.files,
        summary.turns,
        summary.redactions,
        summary.unscored,
        summary.skipped_invalid,
        out_dir.display()
    );
    Ok(())
}
