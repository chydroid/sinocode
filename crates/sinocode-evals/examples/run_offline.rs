// =============================================================================
// 离线评估入口（CI 可选门禁）
// =============================================================================
// 运行：cargo run -p sinocode-evals --example run_offline
// 全部通过退出码 0；任一断言失败退出码 1（CI 门禁语义）。
// =============================================================================

use sinocode_evals::{offline_suite, run_suite};

#[tokio::main]
async fn main() {
    let report = run_suite(&offline_suite()).await;

    println!("{}", report.to_markdown());

    if !report.all_passed() {
        std::process::exit(1);
    }
}
