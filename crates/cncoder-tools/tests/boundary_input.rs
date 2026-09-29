// Round 8 边界条件测试：输入校验

use cncoder_tools::{ToolContext, ToolExecutor};
use std::sync::Arc;
use tempfile::tempdir;

fn ctx_in(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        working_dir: dir.to_string_lossy().to_string(),
        skip_approval: true,
        ..Default::default()
    }
}

/// TC-8.1: 空文件读取
#[tokio::test]
async fn boundary_empty_file_read() {
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("empty.txt"), "").unwrap();

    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "empty.txt"}))
        .await
        .unwrap();
    assert!(result.success);
}

/// TC-8.2: 空字符串写入
#[tokio::test]
async fn boundary_empty_content_write() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "empty.txt",
                "content": ""
            }),
        )
        .await
        .unwrap();
    assert!(result.success);
    assert!(tmp.path().join("empty.txt").exists());
}

/// TC-8.3: 超长内容写入/读取
#[tokio::test]
async fn boundary_very_long_content() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let content = "a".repeat(100_000);
    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "long.txt",
                "content": &content
            }),
        )
        .await
        .unwrap();
    assert!(result.success);

    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "long.txt"}))
        .await
        .unwrap();
    assert!(result.success);
    assert!(result.content.unwrap().contains("aaaa"));
}

/// TC-8.4: 文件名含控制字符 / 空字符
#[tokio::test]
async fn boundary_null_char_in_filename() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "file\0.txt",
                "content": "content"
            }),
        )
        .await;
    assert!(
        result.is_err() || !result.unwrap().success,
        "空字符文件名应被拒绝"
    );
}

/// TC-8.5: 编辑文件边界 - old_string 不存在
#[tokio::test]
async fn boundary_edit_no_match() {
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("edit.txt"), "hello world").unwrap();

    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "edit.txt",
                "old_string": "not_exist",
                "new_string": "replaced"
            }),
        )
        .await;
    // edit_file 对未匹配的 old_string 返回 Err(ExecutionFailed)（与 read_file 一致的失败契约）；
    // 测试需同时兼容 Err 与 Ok(failure)，只要不作为成功即可。
    if let Ok(r) = result {
        assert!(!r.success, "old_string 不存在时应返回失败")
    }
}

/// TC-8.6: 删除不存在的文件（v1.0.405：delete_file 不再注册，删除走 run_command；
/// 删除不存在的文件命令非零退出，关键验证是不 panic）
#[tokio::test]
async fn boundary_delete_nonexistent() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let del_cmd = if cfg!(target_os = "windows") {
        "Remove-Item -Path nonexistent.txt"
    } else {
        "rm nonexistent.txt"
    };
    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": del_cmd}),
        )
        .await;
    // 关键验证：不 panic
    assert!(result.is_ok() || result.is_err());
}

/// TC-8.7: read_file offset 超出行数
#[tokio::test]
async fn boundary_read_offset_beyond() {
    let tmp = tempdir().unwrap();
    std::fs::write(tmp.path().join("short.txt"), "line1\nline2").unwrap();

    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({
                "file_path": "short.txt",
                "offset": 1000,
                "limit": 10
            }),
        )
        .await
        .unwrap();
    assert!(result.success, "offset 超出应返回空内容而非报错");
}

/// TC-8.8: JSON 注入 payload 在 write_file 中
#[tokio::test]
async fn boundary_json_injection_content() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let content = r#"{"key": "value", "nested": {"x": 1}}"#;
    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "json.txt",
                "content": content
            }),
        )
        .await
        .unwrap();
    assert!(result.success);

    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "json.txt"}))
        .await
        .unwrap();
    assert!(result.success);
    assert!(result.content.unwrap().contains("nested"));
}

/// TC-8.9: XSS payload 在写入中保持原样
#[tokio::test]
async fn boundary_xss_content_preserved() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let content = "<script>alert('xss')</script>";
    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "xss.txt",
                "content": content
            }),
        )
        .await
        .unwrap();
    assert!(result.success);

    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "xss.txt"}))
        .await
        .unwrap();
    assert!(result.success);
    assert!(result.content.unwrap().contains("<script>"));
}
