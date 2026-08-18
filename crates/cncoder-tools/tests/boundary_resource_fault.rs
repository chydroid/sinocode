// Round 9 边界条件测试：资源限制与故障注入
//
// 覆盖场景：
// - 命令执行超时、不存在命令、非零退出码
// - 网络请求 URL 非法 / SSRF 拦截 / 不可达地址
// - 对目录执行 read_file 等错误类型操作
// - 超大内容写入的内存与稳定性
// - 代码执行工具超时

use cncoder_tools::{ToolContext, ToolExecutor};
use std::sync::Arc;
use tempfile::tempdir;

fn ctx_in(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        working_dir: dir.to_string_lossy().to_string(),
        skip_approval: true,
        timeout_ms: 5000,
        ..Default::default()
    }
}

/// TC-9.1: run_command 超时应被优雅截断，不 panic
///
/// Windows 上通过 Job Object 进程树隔离确保 cmd /C 派生的孙子进程（如 powershell）
/// 在超时时一并被回收，不会变成孤儿进程持续运行。
#[tokio::test(flavor = "multi_thread")]
async fn boundary_run_command_timeout() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // 跨平台：Windows 使用 PowerShell Start-Sleep（不依赖 stdin）；Unix 使用 sleep
    let long_command = if cfg!(target_os = "windows") {
        "powershell -Command Start-Sleep -Seconds 10"
    } else {
        "sleep 10"
    };

    let start = std::time::Instant::now();
    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({
                "command": long_command,
                "timeout_ms": 200,
                "stream": false
            }),
        )
        .await;
    let elapsed = start.elapsed();

    // 结果可能是 Err(TimeoutError) 或成功结果中包含超时提示
    assert!(
        elapsed.as_millis() < 1500,
        "超时命令应在短时间内返回，实际耗时 {:?}",
        elapsed
    );
    match result {
        Ok(res) => {
            assert!(
                !res.success || res.content.as_deref().unwrap_or("").contains("超时"),
                "超时命令应返回失败或包含超时提示: {:?}",
                res
            );
        }
        Err(e) => {
            let msg = format!("{}", e);
            assert!(
                msg.contains("超时") || msg.contains("Timeout"),
                "超时错误信息应包含超时提示: {}",
                msg
            );
        }
    }
}

/// TC-9.2: run_command 执行不存在的命令应失败但不 panic
#[tokio::test]
async fn boundary_run_command_not_found() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({
                "command": "__nonexistent_binary_12345__",
                "stream": false
            }),
        )
        .await;

    // 命令不存在时 shell 会返回非零退出码，结果对象应为 success 但内容含错误
    let res = result.expect("不应 panic");
    assert!(res.success, "run_command 将非零退出码封装在成功结果中");
    let content = res.content.unwrap_or_default();
    assert!(
        content.contains("退出码") || content.contains("not recognized") || content.contains("not found") || content.contains("不是内部或外部命令"),
        "应报告命令未找到或退出码错误: {}",
        content
    );
}

/// TC-9.3: run_command 非零退出码应被正确报告
#[tokio::test]
async fn boundary_run_command_nonzero_exit() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let command = "exit 42";

    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({
                "command": command,
                "stream": false
            }),
        )
        .await
        .expect("不应 panic");

    assert!(result.success, "run_command 结果对象应标记为 success");
    let content = result.content.unwrap_or_default();
    assert!(
        content.contains("42"),
        "应包含退出码 42: {}",
        content
    );
}

/// TC-9.4: web_fetch 非法 URL 应返回参数错误
#[tokio::test]
async fn boundary_web_fetch_invalid_url() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "web_fetch",
            &serde_json::json!({"url": "not a url"}),
        )
        .await;

    assert!(result.is_err(), "非法 URL 应返回错误");
    let msg = format!("{}", result.unwrap_err());
    assert!(
        msg.contains("URL") || msg.contains("url"),
        "错误信息应提示 URL 无效: {}",
        msg
    );
}

/// TC-9.5: web_fetch 访问 localhost 应被 SSRF 拦截
#[tokio::test]
async fn boundary_web_fetch_localhost_blocked() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "web_fetch",
            &serde_json::json!({"url": "http://localhost:8080/secret"}),
        )
        .await;

    assert!(result.is_err(), "localhost 应被 SSRF 防护拒绝");
    let msg = format!("{}", result.unwrap_err());
    assert!(
        msg.contains("内网") || msg.contains("安全") || msg.contains("internal") || msg.contains("localhost"),
        "错误信息应提示安全拦截: {}",
        msg
    );
}

/// TC-9.6: read_file 对目录路径应返回失败
#[tokio::test]
async fn boundary_read_file_directory() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "."}))
        .await;

    // 当前实现对目录返回 Err(ExecutionFailed)；关键验证：不 panic
    match result {
        Ok(res) => assert!(!res.success, "对目录执行 read_file 应失败"),
        Err(e) => {
            let msg = format!("{}", e);
            assert!(
                msg.contains("读取文件") || msg.contains("拒绝访问") || msg.contains("Access"),
                "应返回读取失败的错误信息: {}",
                msg
            );
        }
    }
}

/// TC-9.7: write_file 超大内容应成功写入并读取（内存稳定性）
#[tokio::test]
async fn boundary_write_file_huge_content() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // 5 MB 内容，分多行，便于 read_file 行号格式化后仍可校验
    let line = "x".repeat(5000);
    let content: String = std::iter::repeat_n(&line, 1000)
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "huge.txt",
                "content": &content
            }),
        )
        .await
        .expect("不应 panic");

    assert!(result.success, "大文件写入应成功");

    let read = executor
        .execute("read_file", &serde_json::json!({"file_path": "huge.txt"}))
        .await
        .expect("不应 panic");

    assert!(read.success, "大文件读取应成功");
    let read_content = read.content.unwrap_or_default();
    // read_file 会在每行前添加行号，且超长行（>2000 字符）会被截断显示，
    // 因此校验内容包含原始长行的前 2000 字符片段即可
    let line_prefix: String = line.chars().take(2000).collect();
    assert!(
        read_content.contains(&line_prefix),
        "读取内容应包含原始长行片段"
    );
    // 5MB 内容超过 cap_tool_output 的 512KB 限制，输出会被截断。
    // 验证截断提示存在（证明大输出被正确处理，不会 OOM）
    assert!(
        read_content.contains("工具输出已被截断"),
        "超过 512KB 的读取结果应包含截断提示: {}",
        &read_content[..read_content.len().min(200)]
    );
}

/// TC-9.8: run_python 无限循环应在超时后终止
#[tokio::test]
async fn boundary_run_python_timeout() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let start = std::time::Instant::now();
    let result = executor
        .execute(
            "run_python",
            &serde_json::json!({
                "code": "while True: pass",
                "timeout": 1
            }),
        )
        .await;
    let elapsed = start.elapsed();

    assert!(
        elapsed.as_secs() < 5,
        "应在 5 秒内因超时返回，实际 {:?}",
        elapsed
    );
    let res = result.expect("不应 panic");
    assert!(!res.success, "超时后 run_python 应返回失败");
    assert!(
        res.error
            .as_deref()
            .unwrap_or("")
            .contains("超时"),
        "错误信息应包含超时: {:?}",
        res.error
    );
}

/// TC-9.9: run_command timeout_ms = 0 不应导致无限阻塞（应使用上下文默认值）
#[tokio::test]
async fn boundary_run_command_zero_timeout_uses_default() {
    let tmp = tempdir().unwrap();
    let mut ctx = ctx_in(tmp.path());
    ctx.timeout_ms = 500; // 设置较短默认值以便测试快速完成
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx,
    );

    let long_command = if cfg!(target_os = "windows") {
        "timeout /t 10 /nobreak"
    } else {
        "sleep 10"
    };

    let start = std::time::Instant::now();
    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({
                "command": long_command,
                "timeout_ms": 0,
                "stream": false
            }),
        )
        .await;
    let elapsed = start.elapsed();

    assert!(
        elapsed.as_millis() < 3000,
        "timeout_ms=0 不应无限阻塞，实际 {:?}",
        elapsed
    );
    // 结果为 Err 或内容包含超时提示均可
    assert!(result.is_ok() || result.is_err());
}

/// TC-9.10: search_files 在超深目录下应正常返回且不 panic
#[tokio::test]
async fn boundary_search_files_deep_tree() {
    let tmp = tempdir().unwrap();
    let base = tmp.path();

    // 创建深度为 20 的目录链，每层一个文件
    let mut current = base.to_path_buf();
    for i in 0..20 {
        current = current.join(format!("dir{}", i));
        std::fs::create_dir(&current).unwrap();
        std::fs::write(current.join("file.txt"), format!("content {}", i)).unwrap();
    }

    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "search_files",
            &serde_json::json!({"pattern": "**/file.txt"}),
        )
        .await
        .expect("不应 panic");

    assert!(result.success, "深层目录搜索应成功");
    let content = result.content.unwrap_or_default();
    assert!(
        content.contains("file.txt"),
        "搜索结果应包含目标文件: {}",
        content
    );
}
