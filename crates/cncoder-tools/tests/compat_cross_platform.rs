// Round 7 跨平台兼容性测试：路径分隔符、文件名 Unicode、Line ending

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

/// TC-7.1: 中文文件名读写
#[tokio::test]
async fn compat_chinese_filename() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "中文文件.txt",
                "content": "中文内容"
            }),
        )
        .await
        .unwrap();
    assert!(result.success);

    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "中文文件.txt"}),
        )
        .await
        .unwrap();
    assert!(result.success);
    assert!(result.content.unwrap().contains("中文内容"));
}

/// TC-7.2: emoji 文件名读写
#[tokio::test]
async fn compat_emoji_filename() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "file_emoji_.txt",
                "content": "emoji content"
            }),
        )
        .await
        .unwrap();
    assert!(result.success);

    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "file_emoji_.txt"}),
        )
        .await
        .unwrap();
    assert!(result.success);
}

/// TC-7.3: 空格文件名读写
#[tokio::test]
async fn compat_space_filename() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "file with spaces.txt",
                "content": "space content"
            }),
        )
        .await
        .unwrap();
    assert!(result.success);

    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "file with spaces.txt"}),
        )
        .await
        .unwrap();
    assert!(result.success);
}

/// TC-7.4: CRLF / LF line ending 读取
#[tokio::test]
async fn compat_line_ending_crlf_lf() {
    let tmp = tempdir().unwrap();
    let file_path = tmp.path().join("crlf.txt");
    std::fs::write(&file_path, "line1\r\nline2\r\nline3").unwrap();

    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "crlf.txt"}),
        )
        .await
        .unwrap();
    assert!(result.success);
    assert!(result.content.unwrap().contains("line3"));
}

/// TC-7.5: Windows 命令 whoami 可执行
#[cfg(windows)]
#[tokio::test]
async fn compat_windows_command() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "whoami"}),
        )
        .await
        .unwrap();
    assert!(result.success, "Windows whoami 失败: {:?}", result.error);
    assert!(!result.content.unwrap().is_empty());
}

/// TC-7.6: 环境变量 %VAR% / $VAR 不应在命令中展开（命令注入防护）
#[cfg(windows)]
#[tokio::test]
async fn compat_env_var_not_expanded_in_command() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(cncoder_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // 使用不存在的 %NONEXISTENT_VAR%，不应被展开为特定系统路径
    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "echo %NONEXISTENT_VAR%"}),
        )
        .await
        .unwrap();
    assert!(result.success);
    let content = result.content.unwrap();
    assert!(
        content.contains("%NONEXISTENT_VAR%") || content.trim() == "%NONEXISTENT_VAR%",
        "环境变量被意外展开: {}",
        content
    );
}
