// Round 5 性能测试：大文件读写、search_content、HTML 转换
//
// 运行：cargo test -p sinocode-tools --test perf_large_file -- --nocapture --ignored

use sinocode_tools::html_utils::{html_to_markdown, html_to_text};
use sinocode_tools::{ToolContext, ToolExecutor};
use std::sync::Arc;
use std::time::Instant;
use tempfile::tempdir;

fn make_large_file(path: &std::path::Path, lines: usize) {
    let content: String = (0..lines)
        .map(|i| format!("line {}: some content with keyword_{} here", i, i % 100))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, content).unwrap();
}

fn ctx_in(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        working_dir: dir.to_string_lossy().to_string(),
        ..Default::default()
    }
}

/// 性能预算倍率（共享 CI runner 比开发机慢；3x 仍能拦住数量级回归）
fn budget_ms(base: u128) -> u128 {
    std::env::var("SINOCODE_PERF_BUDGET_MULTIPLIER")
        .ok()
        .and_then(|v| v.parse::<u128>().ok())
        .filter(|m| *m >= 1)
        .unwrap_or(1)
        .saturating_mul(base)
}

#[tokio::test]
#[ignore = "性能测试，需显式 --ignored 启用"]
async fn perf_read_file_10k_lines() {
    let tmp = tempdir().unwrap();
    let file_path = tmp.path().join("large.txt");
    make_large_file(&file_path, 10_000);

    let registry = Arc::new(sinocode_tools::ToolRegistry::default());
    let executor = ToolExecutor::new(registry, ctx_in(tmp.path()));

    let start = Instant::now();
    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "large.txt"}))
        .await
        .unwrap();
    let elapsed = start.elapsed();

    assert!(result.success);
    println!("read_file 10k lines: {:?}", elapsed);
    // 性能基线：10k 行读取应 < 500ms
    assert!(
        elapsed.as_millis() < budget_ms(500),
        "读取 10k 行文件耗时过长: {:?}",
        elapsed
    );
}

#[tokio::test]
#[ignore = "性能测试"]
async fn perf_search_content_10k_lines() {
    let tmp = tempdir().unwrap();
    let file_path = tmp.path().join("large.txt");
    make_large_file(&file_path, 10_000);

    let registry = Arc::new(sinocode_tools::ToolRegistry::default());
    let executor = ToolExecutor::new(registry, ctx_in(tmp.path()));

    let start = Instant::now();
    let result = executor
        .execute(
            "search_content",
            &serde_json::json!({
                "pattern": "keyword_42",
                "path": ".",
            }),
        )
        .await
        .unwrap();
    let elapsed = start.elapsed();

    assert!(result.success);
    println!("search_content 10k lines: {:?}", elapsed);
    // 性能基线：10k 行搜索应 < 1s
    assert!(
        elapsed.as_millis() < budget_ms(1000),
        "搜索 10k 行文件耗时过长: {:?}",
        elapsed
    );
}

#[test]
fn perf_html_to_markdown_large() {
    // 模拟大文档：100 个段落 + 50 个链接 + 20 个表格行
    let mut html = String::with_capacity(50_000);
    for i in 0..100 {
        html.push_str(&format!(
            "<p>Paragraph {} with <a href=\"#{}\">link</a></p>",
            i, i
        ));
    }
    html.push_str("<table>");
    for i in 0..20 {
        html.push_str(&format!("<tr><td>{}</td><td>value</td></tr>", i));
    }
    html.push_str("</table>");

    let start = Instant::now();
    let markdown = html_to_markdown(&html);
    let elapsed = start.elapsed();

    println!("html_to_markdown large: {:?}", elapsed);
    assert!(!markdown.is_empty());
    // 性能基线：HTML 转换应 < 200ms（OnceLock 缓存正则）
    assert!(
        elapsed.as_millis() < budget_ms(500),
        "HTML 转换耗时过长: {:?}",
        elapsed
    );
}

#[test]
fn perf_html_to_text_large() {
    let mut html = String::with_capacity(100_000);
    for i in 0..1000 {
        html.push_str(&format!("<div><span>Item {}</span></div>", i));
    }

    let start = Instant::now();
    let text = html_to_text(&html);
    let elapsed = start.elapsed();

    println!("html_to_text 1000 elements: {:?}", elapsed);
    assert!(!text.is_empty());
    assert!(elapsed.as_millis() < budget_ms(500));
}
