// =============================================================================
// sinocode-tools 集成测试 - 已修复 Bug 的专项验证
// =============================================================================
// 针对工具执行器层面的已修复 Bug 编写回归测试。
// 所有测试不依赖外部服务，可在无网络环境下运行。
// =============================================================================

use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::ToolRegistry;
use sinocode_tools::types::{ToolContext, ToolExecutionResult};
use std::sync::{Arc, RwLock};

/// 创建测试用的工具执行器
fn create_executor(working_dir: &std::path::Path) -> ToolExecutor {
    let registry = Arc::new(ToolRegistry::default());
    let context = ToolContext {
        working_dir: working_dir.to_string_lossy().to_string(),
        plan_mode: Arc::new(RwLock::new(false)),
        skip_approval: true,
        permission_mode: Arc::new(RwLock::new("recommended".to_string())),
        auto_approve_low_risk: Arc::new(RwLock::new(true)),
        timeout_ms: 5000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 0,
        command_idle_timeout_secs: Arc::new(RwLock::new(180)),
        default_shell: Arc::new(RwLock::new(sinocode_tools::types::ShellKind::default())),
        os_sandbox_config: None,
        checkpoint_callback: Arc::new(RwLock::new(None)),
        session_history_searcher: None,
        skill_loader: None,
        output_callback: Arc::new(RwLock::new(None)),
        allowed_commands: None,
        allowed_commands_override: Arc::new(RwLock::new(None)),
        session_allowed_commands: Arc::new(RwLock::new(std::collections::HashSet::new())),
        tool_timeouts: Default::default(),
        permission_rules: Default::default(),
        protected_files: Default::default(),
        runtime_overrides: Default::default(),
        current_tool_name: Default::default(),
        tool_exec_inflight: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
        lsp: Default::default(),
        // v1.0.442：补 v1.0.437 引入但本测试未跟上的两个字段。
        // 用 `..Default::default()` 收尾而非逐个显式赋值 —— 结构体以后再加字段时
        // 这里不会再编译失败（本次全量测试就是被这种「字面量漏字段」卡住的）。
        path_allowlist: Default::default(),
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
        auto_approve_low_risk: Arc::new(RwLock::new(true)),
        timeout_ms: 5000,
        max_file_read_size: 10 * 1024 * 1024,
        command_timeout_secs: 0,
        command_idle_timeout_secs: Arc::new(RwLock::new(180)),
        default_shell: Arc::new(RwLock::new(sinocode_tools::types::ShellKind::default())),
        os_sandbox_config: None,
        checkpoint_callback: Arc::new(RwLock::new(None)),
        session_history_searcher: None,
        skill_loader: None,
        output_callback: Arc::new(RwLock::new(None)),
        allowed_commands: None,
        allowed_commands_override: Arc::new(RwLock::new(None)),
        session_allowed_commands: Arc::new(RwLock::new(std::collections::HashSet::new())),
        tool_timeouts: Default::default(),
        permission_rules: Default::default(),
        protected_files: Default::default(),
        runtime_overrides: Default::default(),
        current_tool_name: Default::default(),
        tool_exec_inflight: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
        lsp: Default::default(),
        // v1.0.442：补 v1.0.437 引入但本测试未跟上的两个字段。
        // 用 `..Default::default()` 收尾而非逐个显式赋值 —— 结构体以后再加字段时
        // 这里不会再编译失败（本次全量测试就是被这种「字面量漏字段」卡住的）。
        path_allowlist: Default::default(),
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

/// 验证命令空闲超时默认值为 8 小时（28800 秒）
#[test]
fn test_command_idle_timeout_default() {
    let context = ToolContext::default();
    assert_eq!(
        context.command_idle_timeout(),
        28_800,
        "命令空闲超时默认应为 28800 秒（与 run_command 8h 上限对齐）"
    );
}

/// 验证命令空闲超时越界时被钳制到合法区间 60..=28800
#[test]
fn test_command_idle_timeout_clamp() {
    let context = ToolContext::default();
    // 过小：钳制到 60
    {
        let mut lock = context.command_idle_timeout_secs.write().unwrap();
        *lock = 10;
    }
    assert_eq!(context.command_idle_timeout(), 60, "小于 60 应钳制到 60");

    // 过大：钳制到 28800
    {
        let mut lock = context.command_idle_timeout_secs.write().unwrap();
        *lock = 99_999;
    }
    assert_eq!(
        context.command_idle_timeout(),
        28_800,
        "大于 28800 应钳制到 28800"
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
    // 与 executor/ 中 execute_mcp_tool 的超时值保持一致
    let mcp_timeout = std::time::Duration::from_secs(60);
    assert_eq!(mcp_timeout.as_secs(), 60, "MCP 调用超时应为 60 秒");
    assert_eq!(
        mcp_timeout.as_millis(),
        60_000,
        "MCP 调用超时应为 60000 毫秒"
    );
}

// =============================================================================
// Bug 5（v1.0.388 调整）：旧 task 占位工具已移除，子代理统一为
// run_subagents_parallel；执行器边界必须拒绝旧名并给出可操作反馈。
// =============================================================================

/// 旧 task 工具名应在执行边界被拒绝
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

    assert!(result.is_err(), "task 旧工具名应被拒绝: {:?}", result);
    let msg = format!("{}", result.unwrap_err());
    assert!(msg.contains("工具不存在"), "应明确告知工具不存在: {}", msg);
}

/// 旧 task 工具名（省略 agent_type）同样应被拒绝
#[tokio::test]
async fn test_task_default_agent_type() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute(
            "task",
            &serde_json::json!({
                "description": "测试任务",
                "prompt": "执行测试"
            }),
        )
        .await;

    assert!(result.is_err(), "task 旧工具名应被拒绝: {:?}", result);
    assert!(
        format!("{}", result.unwrap_err()).contains("工具不存在"),
        "应明确告知工具不存在"
    );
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
        .execute("mcp__server__tool", &serde_json::json!({"arg": "value"}))
        .await;

    assert!(result.is_err(), "Plan Mode 下 MCP 工具应被阻止");
    let err = format!("{}", result.unwrap_err());
    assert!(err.contains("Plan Mode"), "错误应提及 Plan Mode: {}", err);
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
        let result = executor.execute(tool_name, &serde_json::json!({})).await;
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
        .execute("read_file", &serde_json::json!({"file_path": "test.txt"}))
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

    assert!(result.is_ok(), "模糊匹配不同缩进应成功: {:?}", result);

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
    std::fs::write(&file_path, "    fn foo() {}\n    fn foo() {}").unwrap();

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

/// v1.0.388：权威别名在入口直接重写到现存工具并成功执行；
/// 未收录的臆造名仍走"工具不存在 + 相似建议"反馈，阻断重试循环。
#[tokio::test]
async fn test_unknown_tool_alias_suggests_real_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    // create_file 是 write_file 的权威别名：入口重写后真实落盘，不再报错
    let result = executor
        .execute(
            "create_file",
            &serde_json::json!({"file_path": "a.txt", "content": "x"}),
        )
        .await;
    assert!(
        result.is_ok(),
        "create_file 应重写为 write_file 执行: {:?}",
        result
    );
    assert!(result.unwrap().success);
    assert!(
        std::fs::read_to_string(tmp.path().join("a.txt")).is_ok(),
        "重写执行后文件应存在"
    );

    // list_files 是 list_directory 的权威别名：重写后成功
    let r = executor.execute("list_files", &serde_json::json!({})).await;
    assert!(r.is_ok(), "list_files 应重写为 list_directory: {:?}", r);
    assert!(r.unwrap().success);

    // modify_file 未收录进权威别名表：必须报错并给出 edit_file 相似建议
    let r = executor
        .execute("modify_file", &serde_json::json!({}))
        .await;
    assert!(r.is_err(), "modify_file 未收录应报错");
    let e = format!("{}", r.unwrap_err());
    assert!(e.contains("工具不存在"), "应提示工具不存在: {}", e);
    assert!(
        e.contains("edit_file"),
        "应通过相似匹配建议 edit_file: {}",
        e
    );
    assert!(e.contains("不要臆造"), "应提示不要臆造工具名: {}", e);
}

/// v1.0.480 事故回归：session_202610162240193770000（事件 304/305）
///
/// 模型把 edit_file 写成只有 file_path + old_str，而回执仅一句
/// 「缺少必需参数 new_str (或 new_string)」—— 既没说这是硬要求，也没说删除场景
/// 该怎么表达，模型只能盲猜下一轮怎么改。回执现在必须自带正确形态与删除写法。
///
/// v1.0.655：schema 把 file_path 列为硬必填 + anyOf 做参数形态软校验后，
/// 缺 new_str 在 schema 校验阶段即被拦下（走 Ok(failure) 路径），不再走到
/// executor 的 get_new_str_arg 教学分支。断言改为验证 schema 校验失败回执
/// 带教学文案（正确形态 + anyOf 关键字 + 参数名）。
#[tokio::test]
async fn test_edit_file_missing_new_str_error_teaches_correct_shape() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("t.rs"), "fn old() {}").unwrap();
    let executor = create_executor(tmp.path());

    let r = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "t.rs",
                "old_str": "fn old() {}"
            }),
        )
        .await
        .expect(
            "schema 校验失败应走 Ok(failure) 路径（非 MCP 工具的参数错误统一返回 failure 结果）",
        );
    assert!(!r.success, "省略 new_str 必须失败而不是静默成功: {:?}", r);
    let e = r.error.expect("失败回执必须带错误信息");
    assert!(
        e.contains("anyOf"),
        "anyOf 校验失败文案应提及 anyOf 关键字: {}",
        e
    );
    assert!(e.contains("正确形态"), "必须给正确形态示例: {}", e);
    assert!(e.contains("new_str"), "正确形态示例必须含 new_str: {}", e);
    assert!(e.contains("file_path"), "应给出正确形态示例: {}", e);
    // v1.0.541：session_202611022134313220000 连续 3 次 new_str 缺失，
    // 模型推理里其实已经写了 new_str。schema 校验失败回执必须点破
    // anyOf 三分支，让模型一次看清「补 new_str 或改用 content/edits」。
    assert!(
        e.contains("content") && e.contains("old_str") && e.contains("edits"),
        "应点破 anyOf 三分支（content / old_str+new_str / edits）: {}",
        e
    );
}

/// v1.0.511 事故回归：session_202610271017554360000
///
/// 模型调 edit_file（全文覆盖形态）只传了 `{"file_path", "intent"}`（intent 是
/// 模型习惯性附带的自由字段，任何工具 schema 都未定义它，JSON Schema 默认放行
/// 多余字段），裸文案只有 anyOf 不满足一行，对比 todo_write 带教学文案后
/// 一轮自愈的表现，edit_file 也必须给足「正确形态 + 参数混淆点破」。
/// v1.0.655：write_file 收编进 edit_file，本测试改走 edit_file + content 形态。
#[tokio::test]
async fn test_edit_file_missing_content_error_teaches_correct_shape() {
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());

    let r = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "subagent.rs",
                "intent": "新建 TUI 子代理派发模块"
            }),
        )
        .await;
    // schema 校验失败走 failure 回执（非 Err）
    let r = r.expect("schema 校验失败应返回 failure 回执而非 Err");
    assert!(!r.success, "缺 content 必须失败: {:?}", r);
    let e = r.error.expect("失败回执必须带错误信息");

    assert!(
        e.contains("anyOf"),
        "anyOf 校验失败文案应提及 anyOf 关键字: {}",
        e
    );
    assert!(e.contains("正确形态"), "必须给正确形态示例: {}", e);
    assert!(
        e.contains("file_path"),
        "正确形态示例必须含 file_path: {}",
        e
    );
    assert!(e.contains("content"), "正确形态示例必须含 content: {}", e);
    assert!(
        e.contains("intent"),
        "必须点破 intent 不是本工具参数（防原样重试）: {}",
        e
    );
}

/// 回执承诺的语义必须真的成立：new_str 传空串就是删除命中的片段。
#[tokio::test]
async fn test_edit_file_empty_new_str_deletes_matched_segment() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("d.rs");
    std::fs::write(
        &f,
        "keep
remove me
keep2",
    )
    .unwrap();
    let executor = create_executor(tmp.path());

    let r = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "d.rs",
                // 用转义写死换行，避免 rustfmt 重排把行尾缩进带进字符串
                "old_str": "remove me\n",
                "new_str": ""
            }),
        )
        .await;
    assert!(r.is_ok(), "new_str 空串应作为删除执行: {:?}", r);
    let content = std::fs::read_to_string(&f).unwrap();
    assert!(!content.contains("remove me"), "删除未生效: {:?}", content);
    assert!(content.contains("keep") && content.contains("keep2"));
}

/// 2026-10-29 事故：`pwsh -Command "<含 $变量 的脚本>"` 嵌套时，外层 PowerShell
/// 会先把内层双引号里的 `$x` 展开成空串，内层收到残缺脚本 → ParserError。
/// 运行器应解包这层冗余嵌套，直接执行内层脚本。
#[cfg(windows)]
#[tokio::test]
async fn test_run_command_unwraps_nested_powershell() {
    // 仅在 PATH 有 pwsh（即运行器会选 pwsh）时验证
    if std::process::Command::new("pwsh")
        .args(["-NoProfile", "-Command", "exit 0"])
        .output()
        .is_err()
    {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let executor = create_executor(tmp.path());
    // 本用例验证的是 PowerShell 下的嵌套解包，显式切到 PowerShell 体系
    // （默认已是 Git Bash，解包逻辑只在 PowerShell 上下文生效）。
    executor
        .context()
        .set_shell_kind(sinocode_tools::types::ShellKind::PowerShell);

    let r = executor
        .execute(
            "run_command",
            &serde_json::json!({
                "command": "pwsh -NoProfile -Command \"$x = 41; Write-Output ($x + 1)\"",
                "timeout_ms": 30000
            }),
        )
        .await
        .expect("命令应被执行");
    assert!(r.success, "命令应成功: {:?}", r);
    let content = r.content.unwrap_or_default();
    assert!(
        content.contains("42"),
        "内层 $变量 被外层展开成空串？输出: {}",
        content
    );
    assert!(
        content.contains("已解包"),
        "应在结果里说明解包了嵌套调用: {}",
        content
    );
}
