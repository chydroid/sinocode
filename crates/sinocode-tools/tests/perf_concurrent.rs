// Round 6 并发性能测试：ToolExecutor 并发执行
//
// 运行：cargo test -p sinocode-tools --test perf_concurrent -- --nocapture --ignored

use sinocode_tools::{ToolContext, ToolExecutor};
use std::sync::Arc;
use std::time::Instant;
use tempfile::tempdir;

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

/// TC-6.1: 50 个并发 read_file 不应因锁竞争显著降级
#[tokio::test]
#[ignore = "并发性能测试"]
async fn perf_concurrent_read_file_50() {
    let tmp = tempdir().unwrap();
    for i in 0..50 {
        std::fs::write(
            tmp.path().join(format!("file_{}.txt", i)),
            format!("content {}", i),
        )
        .unwrap();
    }

    let registry = Arc::new(sinocode_tools::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ctx_in(tmp.path())));

    let start = Instant::now();
    let mut handles = Vec::new();
    for i in 0..50 {
        let exec = executor.clone();
        handles.push(tokio::spawn(async move {
            exec.execute(
                "read_file",
                &serde_json::json!({"file_path": format!("file_{}.txt", i)}),
            )
            .await
            .unwrap()
        }));
    }
    let mut success = 0;
    for h in handles {
        if h.await.unwrap().success {
            success += 1;
        }
    }
    let elapsed = start.elapsed();

    println!(
        "50 concurrent read_file: {:?} ({} success)",
        elapsed, success
    );
    assert_eq!(success, 50);
    assert!(
        elapsed.as_millis() < budget_ms(2000),
        "并发 read_file 耗时过长: {:?}",
        elapsed
    );
}

/// TC-6.2: 10 个并发 write_file 不应互相阻塞
#[tokio::test]
#[ignore = "并发性能测试"]
async fn perf_concurrent_write_file_10() {
    let tmp = tempdir().unwrap();

    let registry = Arc::new(sinocode_tools::ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ctx_in(tmp.path())));

    let start = Instant::now();
    let mut handles = Vec::new();
    for i in 0..10 {
        let exec = executor.clone();
        handles.push(tokio::spawn(async move {
            exec.execute(
                "write_file",
                &serde_json::json!({
                    "file_path": format!("concurrent_{}.txt", i),
                    "content": format!("content {}", i),
                }),
            )
            .await
            .unwrap()
        }));
    }
    let mut success = 0;
    for h in handles {
        if h.await.unwrap().success {
            success += 1;
        }
    }
    let elapsed = start.elapsed();

    println!(
        "10 concurrent write_file: {:?} ({} success)",
        elapsed, success
    );
    assert_eq!(success, 10);
    assert!(
        elapsed.as_millis() < budget_ms(2000),
        "并发 write_file 耗时过长: {:?}",
        elapsed
    );
}

/// TC-6.3: 20 个并发 agent（各自独立 ToolExecutor）同时 search_files 不应互相干扰
/// 注：Doom Loop 检测是 per-agent 的，多个 agent 应使用独立 ToolExecutor 实例
#[tokio::test]
#[ignore = "并发性能测试"]
async fn perf_concurrent_search_files_20() {
    let tmp = tempdir().unwrap();
    for i in 0..100 {
        std::fs::write(
            tmp.path().join(format!("file_{}.rs", i)),
            format!("// {}", i),
        )
        .unwrap();
    }

    let ctx = ctx_in(tmp.path());
    let start = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..20 {
        let ctx = ctx.clone();
        handles.push(tokio::spawn(async move {
            // 每个 agent 独立 ToolExecutor，避免共享 doom_loop 状态
            let registry = Arc::new(sinocode_tools::ToolRegistry::default());
            let executor = ToolExecutor::new(registry, ctx);
            executor
                .execute("search_files", &serde_json::json!({"pattern": "**/*.rs"}))
                .await
                .unwrap()
        }));
    }
    let mut success = 0;
    for h in handles {
        if h.await.unwrap().success {
            success += 1;
        }
    }
    let elapsed = start.elapsed();

    println!(
        "20 concurrent search_files (independent executors): {:?} ({} success)",
        elapsed, success
    );
    assert_eq!(success, 20);
    assert!(
        elapsed.as_millis() < budget_ms(3000),
        "并发 search_files 耗时过长: {:?}",
        elapsed
    );
}
