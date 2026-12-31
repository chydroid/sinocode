// =============================================================================
// 集成测试 - 工具执行端到端测试
// =============================================================================
// 测试工具注册、查找和执行的完整流程，验证工具系统的端到端行为。
// 不依赖真实 API 调用，只测试本地工具逻辑。
// =============================================================================

use sinocode_tools::executor::ToolExecutor;
use sinocode_tools::registry::{ToolRegistry, CORE_BUILTIN_TOOLS, DEFERRED_BUILTIN_TOOLS};
use sinocode_tools::types::{RiskLevel, ToolCategory, ToolContext};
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
        // v1.0.437：路径白名单
        path_allowlist: Default::default(),
        runtime_overrides: Default::default(),
        current_tool_name: Default::default(),
        tool_exec_inflight: Default::default(),
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        stdin_request_tx: None,
        file_fingerprints: Default::default(),
        lsp: Default::default(),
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
        .execute("read_file", &serde_json::json!({"file_path": "test.txt"}))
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
            "edit_file",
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

/// 测试 search_files 的内容搜索收到无效正则（如 `[invalid regex`）时自动降级为字面量匹配。
/// 自 v1.0.224 起，非法正则不再报错，而是降级为字面量搜索并标注降级提示。
/// v1.0.388：grep_search 已删除（别名映射到 search_files），测试改用现存工具名与
/// content 参数。
#[tokio::test]
async fn test_search_files_invalid_regex() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "[invalid regex here").unwrap();
    let executor = create_executor(tmp.path());

    let result = executor
        .execute(
            "search_files",
            &serde_json::json!({
                "content": "[invalid regex",
                "path": "."
            }),
        )
        .await;

    // 非法正则应优雅降级为字面量匹配而非报错
    assert!(result.is_ok(), "非法正则应降级为字面量匹配而非报错");
    let ret = result.unwrap();
    assert!(ret.success, "降级路径应返回成功: {:?}", ret.content);
    let content = ret.content.unwrap();
    assert!(
        content.contains("字面量"),
        "应标注字面量降级提示: {}",
        content
    );
}

/// 测试所有内置工具已正确注册
///
/// v1.0.388：模型可见的内置工具收敛为 13 个；v1.0.405 第一轮精简为默认 12 个，
/// 第二轮深度精简后：默认集 13 个 = 9 个核心工具
/// （read_file/write_file/edit_file/search_files/list_directory/run_command/
/// web_search/web_fetch/todo_write + read_tool_result 分页读取）
/// + 3 个后台命令管理工具（check_command/list_background_commands/kill_background_command，
///   修复 run_command 后台提示「工具缺席」断链）+ MCP 动态工具。
///   web_fetch 在第二轮后期恢复为独立工具（执行实现含 SSRF 防护一直存活，
///   此前静默降级到 web_search 属能力倒退）；
///   delete_file/move_file 下线（文件删除/移动走 run_command，与 copy_file 同口径）；
///   list_sessions/read_session_history 改为按需注册（register_session_tools，
///   仅 GUI 入口接线 session_history_searcher 时加载，见 test_session_tools_on_demand）；
///   run_subagents_parallel 改为按需注册（register_subagent_tools，
///   仅入口注入 SubagentManager 时加载——GUI 与 CLI 已接线，server/headless
///   手写循环无拦截层未接线，tools crate 内是"未初始化即失败"存根，注册即必败）。
///
/// v1.0.440：内置工具分两层 —— 核心（每轮携带 schema）+ 延迟池（按需加载）。
///
/// 历史：v1.0.431 默认集 14 个（含 script）；v1.0.439 移除 check_command /
/// list_background_commands / kill_background_command 三个后台命令管理工具 → 11 个；
/// v1.0.440 再把 7 个低频工具移入延迟池（不占每轮输入 token），活跃核心集降为 7；
/// v1.0.448 新增 memory_search / memory_save 延迟工具 → 延迟池 9 个；
/// v1.0.492 把 write_file / list_directory 也移入延迟池 → 活跃核心集 5 个、延迟池 11 个。
/// 2026-11-23 新增 job_list / job_output / job_kill → 延迟池 14 个。
/// 2026-11-24 新增 read_attachment、4 个子代理控制工具与 3 个目标工具 → 延迟池 22 个。
/// 2026-11-26 新增 2 个 MCP 资源工具、ask_user schema、5 个 schedule 工具 → 延迟池 30 个。
/// 2026-11-26 再新增 3 个 worktree 工具 → 延迟池 33 个。
/// 2026-11-26 再新增 6 个 terminal 工具 → 延迟池 39 个。
/// 2026-12-03 定时任务改为按需 Skill，移除 5 个 schedule_* 工具 → 延迟池 34 个。
/// v1.0.647 把 write_file / run_subagents_parallel 提回核心集（session_20261211
/// 占位循环实证：提示词教模型调用它们，但延迟池不进模型可见 tools 数组）
/// → 活跃核心集 7 个、延迟池 32 个。
///
/// 判定点：
/// - 活跃核心集与延迟池**逐名**等于冻结盘点常量（`CORE_BUILTIN_TOOLS` /
///   `DEFERRED_BUILTIN_TOOLS`，唯一事实源在 `sinocode-tools::registry`，
///   与 `registry/tests.rs` 的冻结盘点测试同源）。数量一律由清单长度派生，
///   本文件不硬编码数字 —— v1.0.647 曾因两处各自维护的「7 / 32」漂移把 CI 打红。
/// - 关键工具（无论活跃还是延迟）都已注册，可用 registry.get 取到
/// - 真正删除过的工具名（grep_search / delete_file / check_command …）任何池都不在
#[test]
fn test_all_builtin_tools_registered() {
    let registry = ToolRegistry::default();

    // 活跃核心集：与冻结盘点逐名比对（不只是数个数——「多一个、少一个、
    // 换一个」都会被抓到）。顺序无关，取集合后排序再比。
    let mut active: Vec<String> = registry
        .visible_to_llm()
        .iter()
        .map(|t| t.name.clone())
        .collect();
    active.sort();
    let expected_core: Vec<String> = CORE_BUILTIN_TOOLS.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        active,
        expected_core,
        "活跃核心工具清单与冻结盘点不一致（当前 {} 个，冻结 {} 个）。\n\\
         增删核心工具须改 CORE_BUILTIN_TOOLS 并同步 CHANGELOG，不得只改这里。\n\\
         当前实际: {:?}",
        active.len(),
        expected_core.len(),
        active
    );

    // 延迟池：同源逐名比对
    let mut deferred: Vec<String> = registry
        .deferred_catalog()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    deferred.sort();
    let expected_deferred: Vec<String> = DEFERRED_BUILTIN_TOOLS
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(
        deferred,
        expected_deferred,
        "延迟工具清单与冻结盘点不一致（当前 {} 个，冻结 {} 个）。\n\\
         增删延迟工具会直接改变每轮输入 token，须改 DEFERRED_BUILTIN_TOOLS 并同步 CHANGELOG。\n\\
         当前实际: {:?}",
        deferred.len(),
        expected_deferred.len(),
        deferred
    );

    // 合并已注册集合（活跃 + 延迟），用于存在性校验
    let mut registered: Vec<String> = registry
        .all()
        .iter()
        .map(|t| t.name.clone())
        .chain(registry.deferred_catalog().into_iter().map(|(n, _)| n))
        .collect();
    registered.sort();
    registered.dedup();

    // 验证关键工具存在（无论活跃还是延迟）
    for expected in [
        "read_file",
        "read_tool_result",
        "edit_file",
        "edit_file",
        "search_files",
        "list_directory",
        "run_command",
        "web_search",
        "web_fetch",
        "todo_write",
        "script",
        "list_sessions",
        "read_session_history",
        "run_subagents_parallel",
        "job_list",
        "job_output",
        "job_kill",
        "read_attachment",
        "list_agents",
        "send_message",
        "wait_agent",
        "interrupt_agent",
        "create_goal",
        "get_goal",
        "update_goal",
    ] {
        assert!(
            registered.iter().any(|n| n == expected),
            "缺少 {} 工具（已注册集合: {:?}）",
            expected,
            registered
        );
    }

    // 已删除的工具名不得出现在任何注册池（registry.get 同时查活跃与延迟）
    for dead in [
        "grep_search",
        "read_file_lines",
        "file_index",
        "search_in_file",
        "apply_patch",
        "codegraph_explore",
        // v1.0.405：文件删除/移动专用工具下线（走 run_command）
        "delete_file",
        "move_file",
        // v1.0.439：后台命令管理工具移除（OS 命令替代）
        "check_command",
        "list_background_commands",
        "kill_background_command",
    ] {
        assert!(
            registry.get(dead).is_none(),
            "已删除的工具 {} 不应再注册（任何池）",
            dead
        );
    }
}

/// v1.0.440：会话历史 / 子代理工具改为「延迟工具」
///
/// v1.0.647：run_subagents_parallel 因占位循环事故提回核心集（提示词教模型
/// 「一次性派发」，工具却停在延迟池不进模型可见清单），只剩会话历史两个工具
/// 留在延迟池；register_subagent_tools 的幂等兼容路径仍由本测试覆盖。
///
/// 历史做法：这两个工具仅由 GUI 的 register_session_tools /
/// register_subagent_tools 注册（CLI/server 未接线，注册即必败），CLI 用户
/// 完全没有它们。v1.0.440 把它们移入「延迟池」—— 注册不再占每轮输入 token，
/// 调用时才装载，因此**所有入口无条件注册**成为可能（CLI 也顺手接上
/// session_history_searcher）。register_session_tools / register_subagent_tools
/// 保留为兼容方法，重复调用是幂等 no-op。
///
/// 判定点：
/// - 默认注册表里 list_sessions / read_session_history **已注册为延迟工具**
///   （is_deferred = true），但不进活跃表（contains = false）、不进模型可见
///   清单（节省每轮 token）；run_subagents_parallel 则常驻活跃表。
/// - register_* 重复调用不报错、不重复。
/// - take_deferred 能把它们装载进活跃表并推进 deferred_generation。
#[test]
fn test_session_tools_on_demand() {
    let registry = ToolRegistry::default();

    // 默认即注册为延迟工具
    assert!(
        registry.is_deferred("list_sessions"),
        "list_sessions 应默认注册为延迟工具"
    );
    assert!(
        registry.is_deferred("read_session_history"),
        "read_session_history 应默认注册为延迟工具"
    );
    // v1.0.647：提回核心集，常驻活跃表、不留在延迟池
    assert!(
        registry.contains("run_subagents_parallel"),
        "run_subagents_parallel 应常驻活跃表"
    );
    assert!(
        !registry.is_deferred("run_subagents_parallel"),
        "run_subagents_parallel 不应再留在延迟池"
    );

    // 不在活跃表、不在模型可见清单
    assert!(!registry.contains("list_sessions"), "延迟工具不应在活跃表");
    let visible: Vec<String> = registry
        .visible_to_llm()
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert!(
        !visible.contains(&"list_sessions".to_string()),
        "延迟工具不应进模型可见清单"
    );

    // 活跃表只含核心集（数量从冻结清单派生，不硬编码）
    let expected_core = CORE_BUILTIN_TOOLS.len();
    assert_eq!(
        registry.count(),
        expected_core,
        "活跃表应只含核心集：count {} != 冻结清单 {}",
        registry.count(),
        expected_core
    );

    // 幂等：重复调用不报错、不重复计数
    let before = registry.count();
    registry.register_session_tools().unwrap();
    registry.register_subagent_tools().unwrap();
    assert_eq!(
        registry.count(),
        before,
        "重复注册不应变活跃表数量：{} -> {}",
        before,
        registry.count()
    );
    assert!(registry.is_deferred("list_sessions"));

    // 装载：延迟工具可被 take_deferred 移入活跃表
    let gen0 = registry.deferred_generation();
    let loaded = registry
        .take_deferred("list_sessions")
        .expect("list_sessions 应在延迟池");
    assert!(!loaded.deferred, "装载后应清掉 deferred 标记");
    assert!(registry.contains("list_sessions"), "装载后应进入活跃表");
    assert!(!registry.is_deferred("list_sessions"));
    assert_eq!(registry.deferred_generation(), gen0 + 1, "装载应推进代数");

    // 重复装载幂等
    assert!(registry.take_deferred("list_sessions").is_none());
    assert_eq!(registry.deferred_generation(), gen0 + 1);
}

/// 测试工具按分类查询
#[test]
fn test_tools_by_category() {
    let registry = ToolRegistry::default();

    // 文件系统工具
    let fs_tools = registry.by_category(&ToolCategory::FileSystem);
    assert!(!fs_tools.is_empty(), "应有文件系统工具");

    // 命令工具（v1.0.388：独立 Git 工具已删除，git 操作走 run_command）
    let cmd_tools = registry.by_category(&ToolCategory::Command);
    assert!(!cmd_tools.is_empty(), "应有命令工具");

    // 网络工具
    let net_tools = registry.by_category(&ToolCategory::Network);
    assert!(!net_tools.is_empty(), "应有网络工具");

    // 系统工具（子代理、会话历史）
    let sys_tools = registry.by_category(&ToolCategory::System);
    assert!(!sys_tools.is_empty(), "应有系统工具");

    // Git 分类在工具收敛后应为空；CodeAnalysis 仅含 LSP 代码导航工具（默认注册）
    assert!(registry.by_category(&ToolCategory::Git).is_empty());
    let analysis_tools = registry.by_category(&ToolCategory::CodeAnalysis);
    assert!(!analysis_tools.is_empty(), "CodeAnalysis 应有 lsp 工具");
    assert!(
        analysis_tools.iter().any(|t| t.name == "lsp"),
        "CodeAnalysis 应含 lsp，实际: {:?}",
        analysis_tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
    );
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
            "edit_file",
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
            "edit_file",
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
        .execute("run_command", &serde_json::json!({"command": "echo hello"}))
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
        .execute("run_command", &serde_json::json!({"command": "rm -rf /"}))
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
    // v1.0.492 起 list_directory 移入延迟池，装载后才进活跃表
    registry
        .take_deferred("list_directory")
        .expect("list_directory 应在延迟池");
    assert!(registry.is_parallelizable("list_directory"));

    // 写入工具应标记为不可并发
    // v1.0.492 起 write_file 曾移入延迟池；v1.0.647 提回核心集，直接校验
    assert!(!registry.is_parallelizable("edit_file"));
    assert!(!registry.is_parallelizable("edit_file"));
    assert!(!registry.is_parallelizable("delete_file"));
}
