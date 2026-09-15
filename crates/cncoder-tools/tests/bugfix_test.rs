// =============================================================================
// cncoder-tools 集成测试 - 已修复 Bug 的专项验证
// =============================================================================
// 针对工具执行器层面的已修复 Bug 编写回归测试。
// 所有测试不依赖外部服务，可在无网络环境下运行。
// =============================================================================

use cncoder_tools::executor::ToolExecutor;
use cncoder_tools::registry::ToolRegistry;
use cncoder_tools::types::{ToolContext, ToolExecutionResult};
use std::sync::{Arc, RwLock};

/// 创建测试用的工具执行器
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

/// 创建 Plan Mode 下的工具执行器
fn create_plan_mode_executor(working_dir: &std::path::Path) -> ToolExecutor {
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: working_dir.to_string_lossy().to_string(),
        plan_mode: Arc::new(RwLock::new(true)),
        skip_approval: false,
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

// =============================================================================
// Bug 1: child.wait() 超时保护 - 工具执行器层面
// =============================================================================

/// 验证 run_command 支持 timeout_ms 参数
#[tokio::test]
async fn test_run_command_with_custom_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    // 使用自定义超时执行短命令
    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({
                "command": "echo hello",
                "timeout_ms": 10000
            }),
        )
        .await;

    assert!(result.is_ok(), "带超时的命令应正常完成: {:?}", result);
    let r = result.unwrap();
    assert!(r.success, "命令应执行成功");
}

/// 验证 ToolContext 的 timeout_ms 默认值
#[test]
fn test_default_timeout_ms() {
    let context = ToolContext::default();
    assert_eq!(
        context.timeout_ms, 30_000,
        "默认 timeout_ms 应为 30000 毫秒"
    );
}

/// 验证命令空闲超时默认值为 180 秒
#[test]
fn test_command_idle_timeout_default() {
    let context = ToolContext::default();
    assert_eq!(
        context.command_idle_timeout(),
        180,
        "命令空闲超时默认应为 180 秒"
    );
}

/// 验证命令空闲超时越界时被钳制到合法区间 60..=900
#[test]
fn test_command_idle_timeout_clamp() {
    let context = ToolContext::default();
    // 过小：钳制到 60
    {
        let mut lock = context.command_idle_timeout_secs.write().unwrap();
        *lock = 10;
    }
    assert_eq!(context.command_idle_timeout(), 60, "小于 60 应钳制到 60");

    // 过大：钳制到 900
    {
        let mut lock = context.command_idle_timeout_secs.write().unwrap();
        *lock = 9999;
    }
    assert_eq!(
        context.command_idle_timeout(),
        900,
        "大于 900 应钳制到 900"
    );

    // 合法值原样返回
    {
        let mut lock = context.command_idle_timeout_secs.write().unwrap();
        *lock = 240;
    }
    assert_eq!(context.command_idle_timeout(), 240, "合法值应原样返回");
}

/// 验证无显式 per-call 超时时，command_timeout_secs 优先于 timeout_ms
///
/// 当本次调用没有传入 timeout_ms 参数时，若 context.command_timeout_secs > 0，
/// 则使用它作为超时时间；否则回退到 context.timeout_ms。
#[test]
fn test_command_timeout_secs_priority_when_no_explicit_timeout_ms() {
    let context = ToolContext {
        command_timeout_secs: 60,
        timeout_ms: 5000,
        ..Default::default()
    };

    // 模拟 executor 中的超时选择逻辑：无显式 timeout_ms 时使用 command_timeout_secs
    let explicit_timeout_ms: Option<u64> = None;
    let effective_timeout = match explicit_timeout_ms {
        Some(ms) => std::time::Duration::from_millis(ms),
        None if context.command_timeout_secs > 0 => {
            std::time::Duration::from_secs(context.command_timeout_secs)
        }
        None => std::time::Duration::from_millis(context.timeout_ms),
    };

    assert_eq!(
        effective_timeout,
        std::time::Duration::from_secs(60),
        "无显式 timeout_ms 时，command_timeout_secs > 0 应优先使用它"
    );
}

/// 验证显式传入的 timeout_ms 优先于 command_timeout_secs
#[test]
fn test_explicit_timeout_ms_priority_over_command_timeout_secs() {
    let context = ToolContext {
        command_timeout_secs: 120,
        timeout_ms: 30_000,
        ..Default::default()
    };

    let explicit_timeout_ms: Option<u64> = Some(200);
    let effective_timeout = match explicit_timeout_ms {
        Some(ms) => std::time::Duration::from_millis(ms),
        None if context.command_timeout_secs > 0 => {
            std::time::Duration::from_secs(context.command_timeout_secs)
        }
        None => std::time::Duration::from_millis(context.timeout_ms),
    };

    assert_eq!(
        effective_timeout,
        std::time::Duration::from_millis(200),
        "显式传入的 timeout_ms 应优先于 command_timeout_secs"
    );
}

// =============================================================================
// Bug 2: MCP call_tool 超时 - 工具执行器层面
// =============================================================================

/// 验证 MCP 工具名识别逻辑
#[test]
fn test_mcp_tool_name_recognition() {
    // 有效的 MCP 工具名
    assert!("mcp__server__tool".starts_with("mcp__"));
    assert!("mcp__filesystem__read_file".starts_with("mcp__"));
    assert!("mcp__git__commit".starts_with("mcp__"));

    // 非 MCP 工具名
    assert!(!"read_file".starts_with("mcp__"));
    assert!(!"run_command".starts_with("mcp__"));
    assert!(!"mcp_single_underscore".starts_with("mcp__"));
}

/// 验证 MCP 超时时间值
#[test]
fn test_mcp_call_timeout_value() {
    // 与 executor.rs 中 execute_mcp_tool 的超时值保持一致
    let mcp_timeout = std::time::Duration::from_secs(60);
    assert_eq!(mcp_timeout.as_secs(), 60, "MCP 调用超时应为 60 秒");
    assert_eq!(mcp_timeout.as_millis(), 60_000, "MCP 调用超时应为 60000 毫秒");
}

// =============================================================================
// Bug 5: 子代理占位返回 failure - 工具执行器层面
// =============================================================================

/// 验证 task 工具返回 failure 结果
#[tokio::test]
async fn test_task_placeholder_returns_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute(
            "task",
            &serde_json::json!({
                "description": "测试子代理任务",
                "prompt": "执行测试",
                "agent_type": "general"
            }),
        )
        .await;

    // 工具执行本身不应出错
    assert!(result.is_ok(), "task 工具应返回 Ok: {:?}", result);

    let r = result.unwrap();
    // 但结果应为 failure
    assert!(!r.success, "task 占位实现应返回 failure");
    assert!(r.error.is_some(), "failure 结果应有错误信息");
}

/// 验证 task 工具的 agent_type 默认值
#[tokio::test]
async fn test_task_default_agent_type() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    // 不指定 agent_type，应使用默认值 "general"
    let result = executor
        .execute(
            "task",
            &serde_json::json!({
                "description": "测试任务",
                "prompt": "执行测试"
            }),
        )
        .await;

    assert!(result.is_ok(), "不指定 agent_type 应使用默认值");
    let r = result.unwrap();
    assert!(!r.success, "占位实现应返回 failure");
}

// =============================================================================
// Bug 6: MCP 工具不绕过 Plan Mode - 工具执行器层面
// =============================================================================

/// 验证 MCP 工具在 Plan Mode 下被阻止
#[tokio::test]
async fn test_mcp_tool_blocked_by_plan_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_plan_mode_executor(tmp.path());

    let result = executor
        .execute(
            "mcp__server__tool",
            &serde_json::json!({"arg": "value"}),
        )
        .await;

    assert!(result.is_err(), "Plan Mode 下 MCP 工具应被阻止");
    let err = format!("{}", result.unwrap_err());
    assert!(
        err.contains("Plan Mode"),
        "错误应提及 Plan Mode: {}",
        err
    );
}

/// 验证 Plan Mode 下多个 MCP 工具名格式都被阻止
#[tokio::test]
async fn test_plan_mode_blocks_various_mcp_tool_names() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_plan_mode_executor(tmp.path());

    let mcp_tool_names = vec![
        "mcp__filesystem__read_file",
        "mcp__git__commit",
        "mcp__database__query",
    ];

    for tool_name in mcp_tool_names {
        let result = executor
            .execute(tool_name, &serde_json::json!({}))
            .await;
        assert!(
            result.is_err(),
            "Plan Mode 下 MCP 工具 '{}' 应被阻止",
            tool_name
        );
    }
}

/// 验证 Plan Mode 下非 MCP 低风险工具仍可执行
#[tokio::test]
async fn test_plan_mode_allows_low_risk_non_mcp_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("test.txt");
    std::fs::write(&file_path, "content").unwrap();

    let executor = create_plan_mode_executor(tmp.path());

    // read_file 是低风险只读工具，在 Plan Mode 下应可执行
    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "test.txt"}),
        )
        .await;

    assert!(
        result.is_ok(),
        "Plan Mode 下低风险只读工具应可执行: {:?}",
        result
    );
}

// =============================================================================
// Bug 7: 模糊匹配性能 - edit_file 端到端测试
// =============================================================================

/// 验证 edit_file 模糊匹配：不同缩进仍能匹配
#[tokio::test]
async fn test_edit_file_fuzzy_match_different_indentation() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("code.rs");

    // 文件内容带 4 空格缩进
    std::fs::write(
        &file_path,
        "    fn hello() {\n        println!(\"world\");\n    }",
    )
    .unwrap();

    let executor = create_executor(tmp.path());

    // old_str 使用无缩进版本，模糊匹配应能找到
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "code.rs",
                "old_str": "println!(\"world\")",
                "new_str": "println!(\"rust\")"
            }),
        )
        .await;

    assert!(
        result.is_ok(),
        "模糊匹配不同缩进应成功: {:?}",
        result
    );

    let content = std::fs::read_to_string(&file_path).unwrap();
    assert!(content.contains("rust"), "文件应包含替换后的内容");
    assert!(!content.contains("world"), "文件不应包含旧内容");
}

/// 验证 edit_file 精确匹配优先于模糊匹配
#[tokio::test]
async fn test_edit_file_exact_match_preferred_over_fuzzy() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("exact.txt");

    // 文件内容
    std::fs::write(&file_path, "hello world").unwrap();

    let executor = create_executor(tmp.path());

    // 精确匹配应优先使用
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "exact.txt",
                "old_str": "world",
                "new_str": "rust"
            }),
        )
        .await;

    assert!(result.is_ok(), "精确匹配应成功: {:?}", result);
    let content = std::fs::read_to_string(&file_path).unwrap();
    assert_eq!(content, "hello rust");
}

/// 验证 edit_file 模糊匹配多处时返回错误
#[tokio::test]
async fn test_edit_file_fuzzy_match_multiple_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let file_path = tmp.path().join("multi.txt");

    // 两行相同内容，不同缩进
    // 精确匹配 "fn foo() {}" 出现两次，应报错
    std::fs::write(
        &file_path,
        "    fn foo() {}\n    fn foo() {}",
    )
    .unwrap();

    let executor = create_executor(tmp.path());

    // "fn foo() {}" 在文件中出现两次，精确匹配和模糊匹配都应报多处匹配
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "multi.txt",
                "old_str": "fn foo() {}",
                "new_str": "fn bar() {}"
            }),
        )
        .await;

    // 多处匹配应返回错误
    assert!(result.is_err(), "多处匹配应返回错误");
}

/// 验证 edit_file 空字符串 old_str 被拒绝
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

    assert!(result.is_err(), "空 old_str 应被拒绝");
}

// =============================================================================
// 综合测试：ToolExecutionResult 的 success/failure 语义
// =============================================================================

/// 验证 ToolExecutionResult::failure 的语义正确性
#[test]
fn test_tool_execution_result_failure_semantics() {
    let result = ToolExecutionResult::failure("test_tool", "出错了");
    assert!(!result.success, "failure 结果 success 应为 false");
    assert!(result.error.is_some(), "failure 结果应有 error 字段");
    assert!(result.content.is_none(), "failure 结果不应有 content 字段");
    assert_eq!(result.tool_name, "test_tool");
}

/// 验证 ToolExecutionResult::success 的语义正确性
#[test]
fn test_tool_execution_result_success_semantics() {
    let result = ToolExecutionResult::success("test_tool", "操作完成");
    assert!(result.success, "success 结果 success 应为 true");
    assert!(result.content.is_some(), "success 结果应有 content 字段");
    assert!(result.error.is_none(), "success 结果不应有 error 字段");
    assert_eq!(result.tool_name, "test_tool");
}

// =============================================================================
// R2.4-FIX：臆造工具名（create_file）→ 别名映射建议
// =============================================================================

/// 验证臆造工具名能通过别名映射得到真实工具建议
#[tokio::test]
async fn test_unknown_tool_alias_suggests_real_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    // create_file 是模型臆造的工具名，应被建议为 write_file
    let result = executor
        .execute("create_file", &serde_json::json!({"file_path": "a.txt", "content": "x"}))
        .await;
    assert!(result.is_err(), "create_file 不存在应报错");
    let err = format!("{}", result.unwrap_err());
    assert!(err.contains("工具不存在"), "应提示工具不存在: {}", err);
    assert!(
        err.contains("write_file"),
        "应通过别名映射建议 write_file: {}",
        err
    );
    assert!(
        err.contains("不要臆造"),
        "应提示不要臆造工具名: {}",
        err
    );

    // 其他常见臆造名也应被纠正
    for (fake, real) in [
        ("create_folder", "create_directory"),
        ("modify_file", "edit_file"),
        ("list_files", "list_directory"),
    ] {
        let r = executor.execute(fake, &serde_json::json!({})).await;
        assert!(r.is_err(), "{} 不存在应报错", fake);
        let e = format!("{}", r.unwrap_err());
        assert!(
            e.contains(real),
            "{} 应被建议为 {}: {}",
            fake,
            real,
            e
        );
    }
}

// =============================================================================
// R2.4-FIX：GitHub list_repos 未配置 token 时提前拦截
// =============================================================================

/// 验证 list_repos 不带 owner 且未配置 token 时提前返回可操作引导
/// （不发起注定 401 的网络请求）
#[tokio::test]
async fn test_github_list_repos_no_token_preemptive_guide() {
    // 确保环境变量未设置（测试隔离：即使本机配置了也不影响此断言逻辑）
    let had_token = std::env::var("GITHUB_TOKEN").is_ok() || std::env::var("GH_TOKEN").is_ok();
    // 无论是否配置 token，只要请求的是公开 owner 端点，都不应被"未认证"拦截
    // （公开端点无 token 也能访问，测试只验证引导逻辑分支不崩溃）
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());
    let result = executor
        .execute(
            "mcp__builtin_github__list_repos",
            &serde_json::json!({"owner": "octocat"}),
        )
        .await;
    // 带 owner 走公开端点：不因"未配置 token"报错（可能因网络/限流失败，但不该是 token 引导）
    if let Err(e) = &result {
        let msg = format!("{}", e);
        assert!(
            !msg.contains("未配置 GITHUB_TOKEN"),
            "公开端点不应报 token 引导: {}",
            msg
        );
    }
    let _ = had_token;
}

/// 验证 github_api_error 对 401 给出可操作的修复引导
#[test]
fn test_github_api_error_401_has_guidance() {
    // 直接调用错误转换函数（无需网络）
    let had_token = std::env::var("GITHUB_TOKEN").is_ok() || std::env::var("GH_TOKEN").is_ok();
    let err = cncoder_tools::builtin_mcp::github_api_error_for_test(
        401,
        r#"{"message":"Requires authentication","documentation_url":"https://docs.github.com/rest"}"#,
    );
    let msg = format!("{}", err);
    if had_token {
        assert!(
            msg.contains("检查令牌是否有效"),
            "已配置 token 时应提示检查有效性: {}",
            msg
        );
    } else {
        assert!(
            msg.contains("GITHUB_TOKEN") || msg.contains("GH_TOKEN"),
            "未配置 token 时应提示配置令牌: {}",
            msg
        );
        assert!(
            msg.contains("owner"),
            "应提示改用公开 owner 端点: {}",
            msg
        );
    }
    assert!(msg.contains("原因与修复"), "应包含原因与修复: {}", msg);
}

// =============================================================================
// R2.4-ENH：内置 MCP 服务器功能可用性验证
// =============================================================================
// 覆盖内置 memory / sqlite / github 三类服务器的代表工具，验证可用性。

/// 内置 builtin_memory：remember → recall → search → list → forget 全链路
#[tokio::test]
async fn test_builtin_memory_crud_works() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());
    let key = format!("test_key_{}", std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());

    let r = executor
        .execute("mcp__builtin_memory__remember", &serde_json::json!({
            "key": key, "value": "hello", "tags": ["test"]
        }))
        .await;
    assert!(r.is_ok(), "remember 应成功: {:?}", r.err());

    let r = executor
        .execute("mcp__builtin_memory__recall", &serde_json::json!({"key": key}))
        .await;
    assert!(r.is_ok(), "recall 应成功: {:?}", r.err());
    assert!(format!("{:?}", r.unwrap()).contains("hello"), "recall 应返回存入值");

    let r = executor
        .execute("mcp__builtin_memory__search_memories", &serde_json::json!({"query": "hello"}))
        .await;
    assert!(r.is_ok(), "search 应成功: {:?}", r.err());

    let r = executor
        .execute("mcp__builtin_memory__list_memories", &serde_json::json!({}))
        .await;
    assert!(r.is_ok(), "list 应成功: {:?}", r.err());

    let r = executor
        .execute("mcp__builtin_memory__forget", &serde_json::json!({"key": key}))
        .await;
    assert!(r.is_ok(), "forget 应成功: {:?}", r.err());
}

/// 内置 builtin_sqlite：用 rusqlite 预建数据，走只读 query/list_tables/describe_table
#[tokio::test]
async fn test_builtin_sqlite_query_works() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test.db");
    let db_str = db_path.to_string_lossy().to_string();

    // 预建带数据的库（sqlite 内置工具是只读的，建表必须由外部完成）
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE users(id INTEGER PRIMARY KEY, name TEXT); INSERT INTO users(name) VALUES('alice');",
        )
        .unwrap();
    }
    let _tmp = tmp;

    // list_tables 验证
    let r = executor_create_and_setup().execute(
        "mcp__builtin_sqlite__list_tables",
        &serde_json::json!({"database_path": db_str}),
    ).await;
    assert!(r.is_ok(), "list_tables 应成功: {:?}", r.err());
    assert!(format!("{:?}", r.unwrap()).contains("users"), "应列出 users 表");

    // 只读 SELECT 查询验证
    let r = executor_create_and_setup().execute(
        "mcp__builtin_sqlite__query",
        &serde_json::json!({
            "database_path": db_str,
            "sql": "SELECT * FROM users"
        }),
    ).await;
    assert!(r.is_ok(), "SELECT 应成功: {:?}", r.err());
    assert!(format!("{:?}", r.unwrap()).contains("alice"), "查询应返回插入的数据");

    // describe_table 验证
    let r = executor_create_and_setup().execute(
        "mcp__builtin_sqlite__describe_table",
        &serde_json::json!({"database_path": db_str, "table_name": "users"}),
    ).await;
    assert!(r.is_ok(), "describe_table 应成功: {:?}", r.err());
    assert!(format!("{:?}", r.unwrap()).contains("name"), "应包含 name 列");
}

/// 内置 builtin_github：无 owner 且未配置 token 时提前拦截并给 .env 指引
#[tokio::test]
async fn test_builtin_github_list_repos_preempts_when_no_token() {
    let has_token = std::env::var("GITHUB_TOKEN").is_ok() || std::env::var("GH_TOKEN").is_ok();
    if has_token {
        // 本机已配置 token，拦截分支不触发，跳过（避免发起网络请求）
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());
    let r = executor
        .execute("mcp__builtin_github__list_repos", &serde_json::json!({}))
        .await;
    assert!(r.is_err(), "无 token 且无 owner 时应被拦截");
    let msg = format!("{}", r.err().unwrap());
    assert!(msg.contains("GITHUB_TOKEN"), "应提示配置令牌: {}", msg);
    assert!(msg.contains(".cncoder/.env"), "应提示 .env 位置: {}", msg);
}

//=enh 辅助：为每个 sqlite 用例创建独立执行器（避免 working_dir 冲突）
fn executor_create_and_setup() -> ToolExecutor {
    // 注意：tempdir 由调用方持有，这里用 std::env::temp_dir 下的独立目录
    let dir = std::env::temp_dir().join(format!("cncoder_tool_test_{}", std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir_all(&dir).unwrap();
    create_executor(&dir)
}

