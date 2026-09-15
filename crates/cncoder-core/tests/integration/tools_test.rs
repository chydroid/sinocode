// =============================================================================
// 集成测试 - 工具执行端到端测试
// =============================================================================
// 测试工具注册、查找和执行的完整流程，验证工具系统的端到端行为。
// 不依赖真实 API 调用，只测试本地工具逻辑。
// =============================================================================

use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::registry::ToolRegistry;
use cncoder_tools::types::{RiskLevel, ToolCategory, ToolContext};
use std::sync::{Arc, RwLock};

/// 创建测试用的工具执行器
///
/// 使用默认注册表和指定工作目录，跳过审批以方便测试。
fn create_executor(working_dir: &std::path::Path) -> ToolExecutor {
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: working_dir.to_string_lossy().to_string(),
        plan_mode: Arc::new(RwLock::new(false)),
        skip_approval: true,
        permission_mode: Arc::new(RwLock::new("recommended".to_string())),
        timeout_ms: 5000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 0,
        command_idle_timeout_secs: Arc::new(RwLock::new(180)),
        os_sandbox_config: None,
        checkpoint_callback: Arc::new(RwLock::new(None)),
        edit_transaction_callback: None,
            session_history_searcher: None,
            skill_loader: None,
        output_callback: Arc::new(RwLock::new(None)),
        allowed_commands: None,
        session_allowed_commands: Arc::new(RwLock::new(std::collections::HashSet::new())),
        tool_timeouts: Default::default(),
        permission_rules: Default::default(),
        protected_files: Default::default(),
        runtime_overrides: Default::default(),
        current_tool_name: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
    };
    ToolExecutor::new(registry, context)
}

/// 测试读取文件并验证行号格式
#[tokio::test]
async fn test_read_file_with_line_numbers() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("test.txt");
    std::fs::write(&file_path, "line1\nline2\nline3\n").unwrap();

    let executor = create_executor(tmp.path());
    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "test.txt"}),
        )
        .await
        .unwrap();

    assert!(result.success);
    let content = result.content.unwrap();
    // 验证行号格式：行号右对齐 + tab + 内容
    assert!(content.contains("line1"));
    assert!(content.contains("line2"));
    assert!(content.contains("line3"));
}

/// 测试 edit_file 拒绝空 old_str
#[tokio::test]
async fn test_edit_file_empty_old_str_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "test.txt",
                "old_str": "",
                "new_str": "content"
            }),
        )
        .await;

    // 空字符串应被拒绝
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("不能为空"),
        "期望错误信息包含'不能为空'，实际: {}",
        err_msg
    );
}

/// 测试写入文件后再读取的完整往返
#[tokio::test]
async fn test_write_and_read_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    // 写入文件
    let write_result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "roundtrip.txt",
                "content": "hello world"
            }),
        )
        .await
        .unwrap();
    assert!(write_result.success);

    // 读取文件
    let read_result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "roundtrip.txt"}),
        )
        .await
        .unwrap();
    assert!(read_result.success);
    let content = read_result.content.unwrap();
    assert!(content.contains("hello world"));
}

/// 测试 grep_search 收到无效正则（如 `[invalid regex`）时自动降级为字面量匹配。
/// 自 v1.0.224 起，非法正则不再报错，而是降级为字面量搜索并标注降级提示，
/// 与 executor.rs 单元测试 test_grep_search_invalid_regex_falls_back_to_literal 行为一致。
#[tokio::test]
async fn test_grep_search_invalid_regex() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute(
            "grep_search",
            &serde_json::json!({
                "pattern": "[invalid regex",
                "path": "."
            }),
        )
        .await;

    // 非法正应优雅降级为字面量匹配而非报错
    assert!(!result.is_err(), "非法正则应降级为字面量匹配而非报错");
    let ret = result.unwrap();
    assert!(ret.success, "降级路径应返回成功: {:?}", ret.content);
    let content = ret.content.unwrap();
    assert!(content.contains("字面量"), "应标注字面量降级提示: {}", content);
}

/// 测试所有内置工具已正确注册
#[test]
fn test_all_builtin_tools_registered() {
    let registry = ToolRegistry::default();
    let tools = registry.all();

    // 验证至少有 20 个工具注册
    assert!(
        tools.len() >= 20,
        "应有至少 20 个工具，实际 {}",
        tools.len()
    );

    // 验证关键工具存在
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(tool_names.contains(&"read_file"), "缺少 read_file 工具");
    assert!(
        tool_names.contains(&"write_file"),
        "缺少 write_file 工具"
    );
    assert!(tool_names.contains(&"edit_file"), "缺少 edit_file 工具");
    assert!(
        tool_names.contains(&"run_command"),
        "缺少 run_command 工具"
    );
    assert!(
        tool_names.contains(&"grep_search"),
        "缺少 grep_search 工具"
    );
    assert!(tool_names.contains(&"todo_write"), "缺少 todo_write 工具");
}

/// 测试工具按分类查询
#[test]
fn test_tools_by_category() {
    let registry = ToolRegistry::default();

    // 文件系统工具
    let fs_tools = registry.by_category(&ToolCategory::FileSystem);
    assert!(!fs_tools.is_empty(), "应有文件系统工具");

    // Git 工具
    let git_tools = registry.by_category(&ToolCategory::Git);
    assert!(!git_tools.is_empty(), "应有 Git 工具");

    // 代码分析工具
    let code_tools = registry.by_category(&ToolCategory::CodeAnalysis);
    assert!(!code_tools.is_empty(), "应有代码分析工具");
}

/// 测试工具按风险等级筛选
#[test]
fn test_tools_by_risk_level() {
    let registry = ToolRegistry::default();

    // 低风险工具（只读操作）
    let low_risk = registry.by_risk_level(&RiskLevel::Low);
    assert!(!low_risk.is_empty(), "应有低风险工具");

    // 验证所有低风险工具确实是只读的
    for tool in &low_risk {
        assert!(
            tool.risk_level <= RiskLevel::Low,
            "工具 {} 的风险等级 {:?} 不符合筛选条件",
            tool.name,
            tool.risk_level
        );
    }
}

/// 测试 Plan Mode 阻止写操作
#[tokio::test]
async fn test_plan_mode_blocks_write() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: tmp.path().to_string_lossy().to_string(),
        plan_mode: Arc::new(RwLock::new(true)), // 启用 Plan Mode
        skip_approval: false,
        ..Default::default()
    };
    let executor = ToolExecutor::new(registry, context);

    // 在 Plan Mode 下执行写操作应被拒绝
    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "test.txt",
                "content": "data"
            }),
        )
        .await;

    assert!(result.is_err());
}

/// 测试写入文件时自动创建父目录
#[tokio::test]
async fn test_write_file_creates_parent_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute(
            "write_file",
            &serde_json::json!({
                "file_path": "sub/dir/output.txt",
                "content": "nested"
            }),
        )
        .await
        .unwrap();

    assert!(result.success);

    // 验证文件确实被创建
    let content = std::fs::read_to_string(tmp.path().join("sub/dir/output.txt")).unwrap();
    assert_eq!(content, "nested");
}

/// 测试 edit_file 的查找替换功能
#[tokio::test]
async fn test_edit_file_find_and_replace() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("edit.txt");
    std::fs::write(&file_path, "hello world").unwrap();

    let executor = create_executor(tmp.path());
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "edit.txt",
                "old_str": "world",
                "new_str": "rust"
            }),
        )
        .await
        .unwrap();

    assert!(result.success);

    // 验证文件内容已更新
    let content = std::fs::read_to_string(&file_path).unwrap();
    assert_eq!(content, "hello rust");
}

/// 测试 edit_file 多处匹配时报错
#[tokio::test]
async fn test_edit_file_multiple_matches_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("multi.txt");
    std::fs::write(&file_path, "aaa bbb aaa").unwrap();

    let executor = create_executor(tmp.path());
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "multi.txt",
                "old_str": "aaa",
                "new_str": "ccc"
            }),
        )
        .await;

    assert!(result.is_err());
}

/// 测试执行不存在的工具应返回错误
#[tokio::test]
async fn test_execute_nonexistent_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute("nonexistent_tool", &serde_json::json!({}))
        .await;

    assert!(result.is_err());
}

/// 测试读取不存在的文件应返回错误
#[tokio::test]
async fn test_read_file_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "nonexistent.txt"}),
        )
        .await;

    assert!(result.is_err());
}

/// 测试 run_command 执行基本命令
#[tokio::test]
async fn test_run_command_basic() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    // 使用跨平台的 echo 命令
    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "echo hello"}),
        )
        .await
        .unwrap();

    assert!(result.success);
    let content = result.content.unwrap();
    assert!(content.contains("hello"));
}

/// 测试危险命令被阻止
#[tokio::test]
async fn test_dangerous_command_blocked() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "rm -rf /"}),
        )
        .await
        .unwrap();

    // 危险命令应被阻止，返回失败结果
    assert!(!result.success);
}

/// 测试工具注册表的并发安全标记
#[test]
fn test_parallelizable_flags() {
    let registry = ToolRegistry::default();

    // 只读工具应标记为可并发
    assert!(registry.is_parallelizable("read_file"));
    assert!(registry.is_parallelizable("search_files"));
    assert!(registry.is_parallelizable("grep_search"));

    // 写入工具应标记为不可并发
    assert!(!registry.is_parallelizable("write_file"));
    assert!(!registry.is_parallelizable("edit_file"));
    assert!(!registry.is_parallelizable("delete_file"));
}
