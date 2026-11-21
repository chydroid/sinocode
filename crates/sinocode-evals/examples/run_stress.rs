// =============================================================================
// 复杂代码任务压测入口
// =============================================================================
// 运行：
//   cargo run -p sinocode-evals --example run_stress
// 输出目录由 SINOCODE_STRESS_OUT 指定，默认 D:/develop/testtemp/stress：
//   - stress-report.md   人类可读报告
//   - stress-report.json 结构化报告（CI/比对用）
//   - <case-id>.jsonl     每个用例的逐步转录（执行跟踪）
// 退出码：全部通过 0，任一失败 1。
// =============================================================================

use sinocode_evals::{run_suite, stress_tasks::stress_suite, CaseOutcome, EvalReport};
use std::io::Write;
use std::path::Path;

fn out_dir() -> std::path::PathBuf {
    std::env::var("SINOCODE_STRESS_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("D:/develop/testtemp/stress"))
}

fn dump_transcripts(report: &EvalReport, dir: &Path) -> anyhow::Result<()> {
    for case in &report.cases {
        let CaseOutcome {
            case_id,
            transcript,
            ..
        } = case;
        let safe: String = case_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let mut f = std::fs::File::create(dir.join(format!("{safe}.jsonl")))?;
        transcript.write_jsonl(&mut f)?;
        f.flush()?;
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let dir = out_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("创建输出目录失败: {e}");
        std::process::exit(2);
    }

    let cases = stress_suite();
    eprintln!("开始压测：{} 个复杂用例", cases.len());
    let report = run_suite(&cases).await;

    let md = report.to_markdown();
    let json = report
        .to_json()
        .unwrap_or_else(|e| format!("报告序列化失败: {e}"));

    if let Err(e) = std::fs::write(dir.join("stress-report.md"), &md) {
        eprintln!("写 Markdown 报告失败: {e}");
    }
    if let Err(e) = std::fs::write(dir.join("stress-report.json"), &json) {
        eprintln!("写 JSON 报告失败: {e}");
    }
    if let Err(e) = dump_transcripts(&report, &dir) {
        eprintln!("写转录失败: {e}");
    }

    println!("{md}");
    println!(
        "压测完成：{} / {} 通过，成功率 {:.1}%",
        report.passed,
        report.total,
        report.success_rate * 100.0
    );
    println!("报告目录: {}", dir.display());

    if !report.all_passed() {
        std::process::exit(1);
    }
}
