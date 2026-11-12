// =============================================================================
// 离线评估入口（CI 可选门禁）
// =============================================================================
// 运行：cargo run -p sinocode-evals --example run_offline
// 全部通过退出码 0；任一断言失败退出码 1（CI 门禁语义）。
//
// 除 Markdown（给人看）外同时落盘 JSON 报告，供 CI 上传 artifact 与跨提交比对
// 基线。路径可用 SINOCODE_EVAL_REPORT_JSON 覆盖，默认 target/evals-report.json。
// =============================================================================

use sinocode_evals::{offline_suite, run_suite};

#[tokio::main]
async fn main() {
    let report = run_suite(&offline_suite()).await;

    println!("{}", report.to_markdown());

    let json_path = std::env::var("SINOCODE_EVAL_REPORT_JSON")
        .unwrap_or_else(|_| "target/evals-report.json".to_string());
    if let Err(e) = write_json_report(&report, &json_path) {
        // 报告落盘失败不改变门禁判定：断言结果已在上面打印，退出码仍由 all_passed 决定
        eprintln!("写入 JSON 报告失败（不影响门禁判定）: {e}");
    } else {
        println!("JSON 报告: {json_path}");
    }

    if !report.all_passed() {
        std::process::exit(1);
    }
}

fn write_json_report(report: &sinocode_evals::EvalReport, path: &str) -> anyhow::Result<()> {
    let json = report.to_json()?;
    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, json)?;
    Ok(())
}
