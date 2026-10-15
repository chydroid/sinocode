// Round 10 集成测试：端到端工作流
//
// 覆盖场景：
// - 文件 CRUD 完整流程
// - 目录创建/列出/搜索流程
// - Git 初始化/暂存/提交/日志流程
// - 多工具组合的项目分析流程
// - 错误恢复流程
// - 代码执行结果写入文件流程
// - 并发混合操作

use sinocode_tools::{ToolContext, ToolExecutor};
use std::sync::Arc;
use tempfile::tempdir;

fn ctx_in(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        working_dir: dir.to_string_lossy().to_string(),
        skip_approval: true,
        timeout_ms: 10000,
        ..Default::default()
    }
}

/// TC-10.1: 文件 CRUD 工作流
#[tokio::test]
async fn integration_file_crud_workflow() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(sinocode_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // Create
    let write_res = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "workflow.txt",
                "content": "hello world"
            }),
        )
        .await
        .unwrap();
    assert!(write_res.success);

    // Read
    let read_res = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "workflow.txt"}),
        )
        .await
        .unwrap();
    assert!(read_res.success);
    assert!(read_res.content.unwrap().contains("hello world"));

    // Update
    let edit_res = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "workflow.txt",
                "old_str": "hello world",
                "new_str": "hello SinoCode"
            }),
        )
        .await
        .unwrap();
    assert!(edit_res.success, "edit_file 失败: {:?}", edit_res);

    // Verify update
    let read_res = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "workflow.txt"}),
        )
        .await
        .unwrap();
    assert!(read_res.content.unwrap().contains("hello SinoCode"));

    // Delete
    // v1.0.405：delete_file 不再注册（默认工具集 13 → 9），删除走 run_command
    let del_cmd = if cfg!(target_os = "windows") {
        "Remove-Item -Path workflow.txt"
    } else {
        "rm -f workflow.txt"
    };
    let del_res = executor
        .execute("run_command", &serde_json::json!({"command": del_cmd}))
        .await
        .unwrap();
    assert!(del_res.success, "删除命令失败: {:?}", del_res.error);
    let file_exists = tmp.path().join("workflow.txt").exists();
    assert!(!file_exists, "文件应被删除");
}

/// TC-10.2: 目录创建/列出/搜索工作流
#[tokio::test]
async fn integration_directory_workflow() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(sinocode_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // v1.0.388：create_directory 已移除，目录创建走 run_command
    let mkdir_cmd = if cfg!(target_os = "windows") {
        "New-Item -ItemType Directory -Force -Path src/components"
    } else {
        "mkdir -p src/components"
    };
    let mkdir_res = executor
        .execute("run_command", &serde_json::json!({"command": mkdir_cmd}))
        .await
        .unwrap();
    assert!(mkdir_res.success, "创建目录失败: {:?}", mkdir_res.error);

    let write_res = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "src/components/App.tsx",
                "content": "export function App() { return <div>Hello</div>; }"
            }),
        )
        .await
        .unwrap();
    assert!(write_res.success);

    let list_res = executor
        .execute(
            "list_directory",
            &serde_json::json!({"path": "src", "recursive": true}),
        )
        .await
        .unwrap();
    assert!(list_res.success);
    assert!(list_res.content.unwrap().contains("App.tsx"));

    let search_res = executor
        .execute(
            "search_files",
            &serde_json::json!({"pattern": "src/**/*.tsx"}),
        )
        .await
        .unwrap();
    assert!(search_res.success);
    assert!(search_res.content.unwrap().contains("App.tsx"));
}

/// TC-10.3: Git 端到端工作流
#[tokio::test]
async fn integration_git_workflow() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(sinocode_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // 初始化 git 仓库
    let init_res = executor
        .execute(
            "run_command",
            &serde_json::json!({
                "command": "git init",
                "stream": false
            }),
        )
        .await
        .unwrap();
    assert!(init_res.success, "git init 失败: {:?}", init_res);

    // 配置 git 用户（避免提交时失败）
    executor
        .execute(
            "run_command",
            &serde_json::json!({
                "command": "git config user.email \"test@sinocode.dev\" && git config user.name \"Test User\"",
                "stream": false
            }),
        )
        .await
        .unwrap();

    // 写入文件
    executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "feature.rs",
                "content": "fn main() { println!(\"hello\"); }"
            }),
        )
        .await
        .unwrap();

    // v1.0.388：专用 git_* 工具已移除，git 操作统一走 run_command。

    // git status
    let status_res = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "git status --short"}),
        )
        .await
        .unwrap();
    assert!(status_res.success);
    assert!(
        status_res.content.unwrap().contains("feature.rs"),
        "git status 应包含未暂存文件"
    );

    // git add
    let add_res = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "git add feature.rs"}),
        )
        .await
        .unwrap();
    assert!(add_res.success);

    // git commit
    let commit_res = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "git commit -m \"feat: add feature.rs\""}),
        )
        .await
        .unwrap();
    assert!(commit_res.success, "git commit 失败: {:?}", commit_res);

    // git log
    let log_res = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "git log --oneline -5"}),
        )
        .await
        .unwrap();
    assert!(log_res.success);
    assert!(log_res.content.unwrap().contains("add feature.rs"));
}

/// TC-10.4: 项目分析工作流（文件树 + 搜索 + 读取）
#[tokio::test]
async fn integration_project_analysis_workflow() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(sinocode_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // 构建一个迷你项目
    for (path, content) in [
        ("src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }"),
        (
            "src/main.rs",
            "fn main() { println!(\"{}\", src::add(1, 2)); }",
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"",
        ),
    ] {
        executor
            .execute(
                "write_file",
                &serde_json::json!({"file_path": path, "content": content}),
            )
            .await
            .unwrap();
    }

    // list_directory 查看结构
    let tree_res = executor
        .execute(
            "list_directory",
            &serde_json::json!({"path": "src", "recursive": true}),
        )
        .await
        .unwrap();
    assert!(tree_res.success);
    let tree_content = tree_res.content.unwrap();
    assert!(tree_content.contains("lib.rs") || tree_content.contains("main.rs"));

    // v1.0.388：内容搜索统一走 search_files 的 content 参数
    let search_res = executor
        .execute(
            "search_files",
            &serde_json::json!({"content": "pub fn add", "path": "."}),
        )
        .await
        .unwrap();
    assert!(search_res.success);
    assert!(search_res.content.unwrap().contains("lib.rs"));

    // read_file 读取具体实现
    let read_res = executor
        .execute("read_file", &serde_json::json!({"file_path": "src/lib.rs"}))
        .await
        .unwrap();
    assert!(read_res.success);
    assert!(read_res.content.unwrap().contains("add"));
}

/// TC-10.5: 错误恢复工作流
#[tokio::test]
async fn integration_error_recovery_workflow() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(sinocode_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // 先对不存在的文件执行 edit_file，应失败且不 panic
    let edit_result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "recover.txt",
                "old_str": "old",
                "new_str": "new"
            }),
        )
        .await;
    match edit_result {
        Ok(res) => assert!(!res.success),
        Err(e) => {
            let msg = format!("{}", e);
            // edit_file 对不存在文件返回"文件 '...' 不存在"的友好指引（与 read_file 一致）
            assert!(
                msg.contains("不存在") || msg.contains("读取文件") || msg.contains("找不到"),
                "edit 不存在文件应有明确失败指引，实际: {}",
                msg
            );
        }
    }

    // 创建文件
    executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "recover.txt",
                "content": "old content"
            }),
        )
        .await
        .unwrap();

    // 再次编辑，应成功
    let edit_res = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "recover.txt",
                "old_str": "old content",
                "new_str": "new content"
            }),
        )
        .await
        .unwrap();
    assert!(edit_res.success, "edit_file 恢复后应成功: {:?}", edit_res);

    // 验证
    let read_res = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "recover.txt"}),
        )
        .await
        .unwrap();
    assert!(read_res.content.unwrap().contains("new content"));
}

/// TC-10.6: 代码执行结果写入文件工作流
#[tokio::test]
async fn integration_code_to_file_workflow() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(sinocode_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // v1.0.388：run_python 已移除，代码执行统一走 run_command 调系统解释器。
    let py_cmd = if cfg!(target_os = "windows") {
        "python -c \"print(sum(range(1, 101)))\""
    } else {
        "python3 -c \"print(sum(range(1, 101)))\""
    };
    let py_res = executor
        .execute("run_command", &serde_json::json!({"command": py_cmd}))
        .await
        .unwrap();
    assert!(py_res.success, "Python 执行失败: {:?}", py_res);
    let py_output = py_res.content.unwrap();
    assert!(py_output.contains("5050"));

    executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "result.txt",
                "content": format!("计算结果: {}", py_output)
            }),
        )
        .await
        .unwrap();

    let read_res = executor
        .execute("read_file", &serde_json::json!({"file_path": "result.txt"}))
        .await
        .unwrap();
    assert!(read_res.content.unwrap().contains("5050"));
}

/// TC-10.7: 并发混合操作工作流
#[tokio::test]
async fn integration_concurrent_mixed_workflow() {
    let tmp = tempdir().unwrap();
    let executor = Arc::new(ToolExecutor::new(
        Arc::new(sinocode_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    ));

    // 先写入一些文件
    for i in 0..10 {
        executor
            .execute(
                "write_file",
                &serde_json::json!({
                    "file_path": format!("file_{}.txt", i),
                    "content": format!("content {}", i)
                }),
            )
            .await
            .unwrap();
    }

    // 并发读取与搜索
    let mut handles = Vec::new();
    for i in 0..5 {
        let exec = executor.clone();
        handles.push(tokio::spawn(async move {
            exec.execute(
                "read_file",
                &serde_json::json!({"file_path": format!("file_{}.txt", i)}),
            )
            .await
        }));
    }
    handles.push(tokio::spawn(async move {
        let exec = executor.clone();
        exec.execute(
            "search_files",
            &serde_json::json!({"pattern": "file_*.txt"}),
        )
        .await
    }));

    let mut success = 0;
    for h in handles {
        match h.await.unwrap() {
            Ok(res) if res.success => success += 1,
            _ => {}
        }
    }

    assert_eq!(success, 6, "所有并发操作应成功");
}

/// TC-10.8: 大规模文件树搜索与读取
#[tokio::test]
async fn integration_large_project_workflow() {
    let tmp = tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(sinocode_tools::ToolRegistry::default()),
        ctx_in(tmp.path()),
    );

    // 创建 50 个文件
    for i in 0..50 {
        executor
            .execute(
                "write_file",
                &serde_json::json!({
                    "file_path": format!("modules/module_{}.rs", i),
                    "content": format!("pub fn func_{}() {{}}", i)
                }),
            )
            .await
            .unwrap();
    }

    let search_res = executor
        .execute(
            "search_files",
            &serde_json::json!({"pattern": "modules/**/*.rs"}),
        )
        .await
        .unwrap();
    assert!(search_res.success);
    let content = search_res.content.unwrap();
    assert!(content.contains("module_0.rs"));
    assert!(content.contains("module_49.rs"));

    let tree_res = executor
        .execute(
            "list_directory",
            &serde_json::json!({"path": "modules", "recursive": true}),
        )
        .await
        .unwrap();
    assert!(tree_res.success);
    assert!(tree_res.content.unwrap().contains("module_25.rs"));
}
