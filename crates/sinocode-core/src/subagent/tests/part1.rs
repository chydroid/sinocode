// =============================================================================
// SinoCode Core - Subagent 单元测试（part1）
// =============================================================================

use super::*;

/// v1.0.394：扁平参数（顶层 description/prompt/agent_type）自动包装
#[test]
fn test_normalize_flat_subagent_args_wraps_flat() {
    let args = serde_json::json!({
        "description": "调研压缩逻辑",
        "prompt": "请阅读 context.rs 并总结压缩管线",
        "agent_type": "explore"
    });
    let wrapped = normalize_flat_subagent_args(&args).expect("扁平参数应被识别");
    assert_eq!(wrapped.len(), 1);
    let task = &wrapped[0];
    assert_eq!(task["prompt"], "请阅读 context.rs 并总结压缩管线");
    assert_eq!(task["description"], "调研压缩逻辑");
    assert_eq!(task["agent_type"], "explore");
}

/// v1.0.394：只有 prompt 也能包装，缺省字段交给后续默认值逻辑
#[test]
fn test_normalize_flat_subagent_args_prompt_only() {
    let args = serde_json::json!({ "prompt": "做一件事" });
    let wrapped = normalize_flat_subagent_args(&args).expect("应识别");
    assert_eq!(wrapped.len(), 1);
    assert_eq!(wrapped[0]["prompt"], "做一件事");
    assert!(wrapped[0].get("agent_type").is_none());
}

/// v1.0.394：已有 tasks 键（即使形态错误）/空 prompt/非对象 均不包装
#[test]
fn test_normalize_flat_subagent_args_rejects() {
    assert!(normalize_flat_subagent_args(&serde_json::json!({
        "tasks": [{"prompt": "x"}]
    }))
    .is_none());
    assert!(normalize_flat_subagent_args(&serde_json::json!({
        "tasks": "not-an-array"
    }))
    .is_none());
    assert!(normalize_flat_subagent_args(&serde_json::json!({
        "prompt": "   "
    }))
    .is_none());
    assert!(normalize_flat_subagent_args(&serde_json::json!(["a", "b"])).is_none());
    assert!(normalize_flat_subagent_args(&serde_json::json!({})).is_none());
}

/// v1.0.449：parse_parallel_tasks 统一容错 —— 标准数组 / 字符串元素 /
/// 顶层扁平参数 / 字符串化 JSON / 错 key，全部应正常规整。
#[test]
fn test_parse_parallel_tasks_normalizes_variants() {
    // 1) 标准：对象数组
    let arr = parse_parallel_tasks(&serde_json::json!({
        "tasks": [
            {"prompt": "A", "description": "a", "agent_type": "explore"},
            {"prompt": "B"}
        ]
    }))
    .expect("标准形态应通过");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["prompt"], "A");
    assert_eq!(arr[1]["prompt"], "B");

    // 2) 字符串元素 → 规整为 {"prompt": s}
    let arr = parse_parallel_tasks(&serde_json::json!({ "tasks": ["调研 A", "调研 B"] }))
        .expect("字符串元素应被规整");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["prompt"], "调研 A");
    assert_eq!(arr[1]["prompt"], "调研 B");

    // 3) 扁平参数（顶层 prompt，无 tasks）→ 包装成单元素数组
    let arr = parse_parallel_tasks(&serde_json::json!({
        "description": "d", "prompt": "单任务", "agent_type": "plan"
    }))
    .expect("扁平参数应被包装");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["prompt"], "单任务");
    assert_eq!(arr[0]["agent_type"], "plan");

    // 4) 字符串化的 JSON 数组
    let arr = parse_parallel_tasks(&serde_json::json!({ "tasks": "[{\"prompt\":\"X\"}]" }))
        .expect("字符串化数组应被解析");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["prompt"], "X");

    // 5) 错 key（task_list）仍识别
    let arr = parse_parallel_tasks(&serde_json::json!({ "task_list": [{"prompt": "Y"}] }))
        .expect("task_list 应被识别");
    assert_eq!(arr[0]["prompt"], "Y");

    // 6) 2026-10-21 会话实测：模型用 `agents`（字符串化数组）+ 字段别名
    let arr = parse_parallel_tasks(&serde_json::json!({
        "agents": "[{\"brief\":\"最终总结\",\"instruction\":\"请总结本轮修改\",\"name\":\"general\"}]"
    }))
    .expect("agents 字符串化数组应被识别");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["prompt"], "请总结本轮修改");
    assert_eq!(arr[0]["description"], "最终总结");
    assert_eq!(arr[0]["agent_type"], "general");

    // 7) `agents` 直接给对象数组 + `instruction` / `subagent_type`
    let arr = parse_parallel_tasks(&serde_json::json!({
        "agents": [{"instruction": "调研 A", "brief": "A", "subagent_type": "explore"}]
    }))
    .expect("agents 对象数组应被识别");
    assert_eq!(arr[0]["prompt"], "调研 A");
    assert_eq!(arr[0]["description"], "A");
    assert_eq!(arr[0]["agent_type"], "explore");
}

/// 2026-10-23 12:39 会话实证：模型用 `agents`（字符串化数组）+ `content` / `intent` /
/// `subagent_type`，此前因别名表缺 `content` 被判「缺少必需参数 prompt」。
#[test]
fn test_parse_parallel_tasks_accepts_content_and_intent() {
    let arr = parse_parallel_tasks(&serde_json::json!({
        "agents": "[{\"content\": \"检查 D:/develop/sinocode 项目与 D:/develop/pi 项目的差距。\", \"intent\": \"对比两个项目的架构差距\", \"subagent_type\": \"explore\"}, {\"content\": \"检查当前项目状态。\", \"intent\": \"了解当前状态\", \"subagent_type\": \"explore\"}]"
    }))
    .expect("content/intent 别名应被识别");
    assert_eq!(arr.len(), 2);
    assert_eq!(
        arr[0]["prompt"],
        "检查 D:/develop/sinocode 项目与 D:/develop/pi 项目的差距。"
    );
    assert_eq!(arr[0]["description"], "对比两个项目的架构差距");
    assert_eq!(arr[0]["agent_type"], "explore");
    assert_eq!(arr[1]["prompt"], "检查当前项目状态。");

    let arr = parse_parallel_tasks(&serde_json::json!({
        "tasks": [{"content": "单任务内容", "intent": "单任务意图"}]
    }))
    .expect("标准 tasks 数组内的 content 也应被识别");
    assert_eq!(arr[0]["prompt"], "单任务内容");
    assert_eq!(arr[0]["description"], "单任务意图");

    let arr = parse_parallel_tasks(&serde_json::json!({
        "content": "顶层扁平 content", "intent": "顶层意图"
    }))
    .expect("顶层扁平 content 应被包装");
    assert_eq!(arr[0]["prompt"], "顶层扁平 content");
    assert_eq!(arr[0]["description"], "顶层意图");
}

/// 2026-10-27 14:34 会话实证：模型给 `{brief, area, type}`（无 prompt/instruction），
/// brief 里写满完整指令，却被「缺少必需参数 prompt」整批拒绝。
#[test]
fn test_parse_parallel_tasks_accepts_brief_as_prompt() {
    let arr = parse_parallel_tasks(&serde_json::json!({
        "tasks": [{
            "brief": "全面检查 crates/sinocode-tools 的并发/路径/错误处理，只读探查不修改，返回疑似 bug 清单。",
            "area": "sinocode-tools",
            "type": "explore"
        }]
    }))
    .expect("brief 兜底为 prompt 后应可解析");
    assert_eq!(arr.len(), 1);
    assert_eq!(
        arr[0]["prompt"],
        "全面检查 crates/sinocode-tools 的并发/路径/错误处理，只读探查不修改，返回疑似 bug 清单。"
    );
    // description 取 brief（同字段既可当指令也可当标签）
    assert_eq!(
        arr[0]["description"],
        "全面检查 crates/sinocode-tools 的并发/路径/错误处理，只读探查不修改，返回疑似 bug 清单。"
    );
    assert_eq!(arr[0]["agent_type"], "explore");
}

/// v1.0.449：真正无法解析时给出可读错误（引导模型改用正确格式）。
#[test]
fn test_parse_parallel_tasks_reports_errors() {
    // 无 tasks 且无顶层 prompt
    let err = parse_parallel_tasks(&serde_json::json!({ "intent": "x" })).unwrap_err();
    assert!(err.contains("tasks"), "错误应提示 tasks，实际: {}", err);
    assert!(err.contains("正确格式"), "错误应含格式示例，实际: {}", err);

    // tasks 是字符串但无法 parse
    let err = parse_parallel_tasks(&serde_json::json!({ "tasks": "not-json" })).unwrap_err();
    assert!(err.contains("无法 parse"), "实际: {}", err);

    // tasks 是对象（非数组）
    let err = parse_parallel_tasks(&serde_json::json!({ "tasks": {"prompt": "x"} })).unwrap_err();
    assert!(err.contains("必须是 JSON 数组"), "实际: {}", err);
}

/// 测试用的 Mock 模型提供商
pub(super) struct MockProvider {
    config: ProviderConfig,
}

impl MockProvider {
    pub(super) fn new() -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
        }
    }

    /// 使用自定义配置创建 Mock 提供商（用于验证模型可用性/回退逻辑）
    pub(super) fn with_config(mut config: ProviderConfig) -> Self {
        config.provider_type = ProviderType::OpenAI;
        Self { config }
    }
}

#[async_trait::async_trait]
impl ModelProvider for MockProvider {
    async fn chat(
        &self,
        _request: ChatRequest,
    ) -> sinocode_models::error::ModelResult<ChatResponse> {
        // 返回简单的文本回复
        Ok(ChatResponse {
            capture: Default::default(),
            id: "mock-id".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant("任务完成"),
                finish_reason: "stop".to_string(),
            }],
            usage: Usage {
                cache_fields_reported: true,
                prompt_tokens: 10,
                completion_tokens: 20,
                total_tokens: 30,
                ..Default::default()
            },
            thinking: None,
        })
    }

    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

/// 创建测试用的 SubagentManager
pub(super) fn create_test_manager() -> SubagentManager {
    let provider = Arc::new(MockProvider::new());
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    SubagentManager::new(provider, executor)
}

// ── SubagentType 测试 ──

#[test]
fn test_subagent_type_display() {
    assert_eq!(SubagentType::Explore.to_string(), "explore");
    assert_eq!(SubagentType::Plan.to_string(), "plan");
    assert_eq!(SubagentType::General.to_string(), "general");
    assert_eq!(
        SubagentType::Custom("review".to_string()).to_string(),
        "custom_review"
    );
}

#[test]
fn test_subagent_type_serialization() {
    let explore = SubagentType::Explore;
    let json = serde_json::to_string(&explore).unwrap();
    assert!(json.contains("explore"));

    let custom = SubagentType::Custom("my_agent".to_string());
    let json = serde_json::to_string(&custom).unwrap();
    assert!(json.contains("my_agent"));

    // 反序列化
    let deserialized: SubagentType = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized, custom);
}

// ── SubagentConfig 测试 ──

#[test]
fn test_subagent_config_default() {
    let config = SubagentConfig::default();
    assert_eq!(config.agent_type, SubagentType::General);
    assert_eq!(config.name, "general");
    assert_eq!(config.permission, SubagentPermission::FullAccess);
    assert_eq!(config.max_iterations, GENERAL_MAX_ITERATIONS);
    assert_eq!(config.max_tokens, GENERAL_MAX_TOKENS);
    assert!(config.allowed_tools.is_none());
    assert_eq!(config.model_selection, ModelSelectionStrategy::SameAsParent);
}

#[test]
fn test_subagent_config_serialization() {
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        name: "test_explore".to_string(),
        description: "测试探索代理".to_string(),
        permission: SubagentPermission::ReadOnly,
        system_prompt_prefix: Some("自定义前缀".to_string()),
        max_iterations: EXPLORE_MAX_ITERATIONS,
        max_tokens: EXPLORE_MAX_TOKENS,
        allowed_tools: Some(vec!["read_file".to_string()]),
        model_selection: ModelSelectionStrategy::SameAsParent,
        execution_mode: SubagentExecutionMode::default(),
        timeout_secs: 0,
        cost_cap: None,
        id: None,
        cancellation_token: CancellationToken::new(),
        parent_id: None,
        nesting_level: 0,
        output_schema: None,
    };

    let json = serde_json::to_string(&config).unwrap();
    let deserialized: SubagentConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.agent_type, SubagentType::Explore);
    assert_eq!(deserialized.name, "test_explore");
    assert_eq!(deserialized.permission, SubagentPermission::ReadOnly);
    assert_eq!(deserialized.max_iterations, EXPLORE_MAX_ITERATIONS);
}

// ── 内置配置测试 ──

#[test]
fn test_builtin_configs() {
    let configs = SubagentManager::builtin_configs();
    assert_eq!(configs.len(), 4);

    // Explore 配置
    let explore = configs
        .iter()
        .find(|c| c.agent_type == SubagentType::Explore)
        .unwrap();
    assert_eq!(explore.name, "explore");
    assert_eq!(explore.permission, SubagentPermission::ReadOnly);
    assert_eq!(explore.max_iterations, EXPLORE_MAX_ITERATIONS);
    assert_eq!(explore.max_tokens, EXPLORE_MAX_TOKENS);
    assert!(explore.allowed_tools.is_some());
    let explore_tools = explore.allowed_tools.as_ref().unwrap();
    assert!(explore_tools.contains(&"read_file".to_string()));
    assert!(explore_tools.contains(&"search_files".to_string()));
    assert!(explore_tools.contains(&"list_directory".to_string()));
    // v1.0.405：web_fetch 恢复为独立工具，只读子代理可抓取网页原文
    assert!(explore_tools.contains(&"web_fetch".to_string()));
    // v1.0.388：已删除的工具名不得出现在子代理允许列表中
    for dead in [
        "grep_search",
        "search_content",
        "read_file_lines",
        "codegraph_explore",
    ] {
        assert!(
            !explore_tools.contains(&dead.to_string()),
            "死工具名 {} 不应出现在 Explore 允许列表",
            dead
        );
    }

    // Plan 配置
    let plan = configs
        .iter()
        .find(|c| c.agent_type == SubagentType::Plan)
        .unwrap();
    assert_eq!(plan.name, "plan");
    assert_eq!(plan.permission, SubagentPermission::ReadOnly);
    assert_eq!(plan.max_iterations, PLAN_MAX_ITERATIONS);
    assert_eq!(plan.max_tokens, PLAN_MAX_TOKENS);

    // General 配置
    let general = configs
        .iter()
        .find(|c| c.agent_type == SubagentType::General)
        .unwrap();
    assert_eq!(general.name, "general");
    assert_eq!(general.permission, SubagentPermission::FullAccess);
    assert_eq!(general.max_iterations, GENERAL_MAX_ITERATIONS);
    assert_eq!(general.max_tokens, GENERAL_MAX_TOKENS);
    assert!(general.allowed_tools.is_none());
}

// ── SubagentResult 序列化测试 ──

#[test]
fn test_subagent_result_serialization() {
    let result = SubagentResult {
        id: "test-id".to_string(),
        name: "test".to_string(),
        agent_type: SubagentType::Explore,
        output: "探索结果".to_string(),
        tokens_used: 100,
        input_tokens_used: 80,
        output_tokens_used: 20,
        iterations: 5,
        success: true,
        error: None,
        duration_ms: 1234,
        files_written: vec!["src/a.rs".to_string()],
        write_failures: 0,
        structured: None,
    };

    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains("test-id"));
    assert!(json.contains("探索结果"));
    assert!(json.contains("explore"));

    // 反序列化
    let deserialized: SubagentResult = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.id, "test-id");
    assert_eq!(deserialized.output, "探索结果");
    assert!(deserialized.success);
    assert_eq!(deserialized.duration_ms, 1234);
    // v1.0.464：落盘账本必须能穿过序列化往返（Fork 子进程靠 JSON 回传）
    assert_eq!(deserialized.files_written, vec!["src/a.rs".to_string()]);
    assert_eq!(deserialized.write_failures, 0);
}

// ── SubagentResult 失败场景序列化 ──

#[test]
fn test_subagent_result_failure_serialization() {
    let result = SubagentResult {
        id: "fail-id".to_string(),
        name: "failed_agent".to_string(),
        agent_type: SubagentType::General,
        output: String::new(),
        tokens_used: 50,
        input_tokens_used: 40,
        output_tokens_used: 10,
        iterations: 3,
        success: false,
        error: Some("执行超时".to_string()),
        duration_ms: 5000,
        files_written: Vec::new(),
        write_failures: 1,
        structured: None,
    };

    let json = serde_json::to_string(&result).unwrap();
    let deserialized: SubagentResult = serde_json::from_str(&json).unwrap();
    assert!(!deserialized.success);
    assert_eq!(deserialized.error, Some("执行超时".to_string()));

    // v1.0.392：旧版 JSON（无 input/output 拆分字段）必须能反序列化，默认 0
    let legacy_json = r#"{"id":"old","name":"n","agent_type":"general","output":"o","tokens_used":42,"iterations":2,"success":true,"error":null,"duration_ms":1}"#;
    let legacy: SubagentResult = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(legacy.tokens_used, 42);
    assert_eq!(legacy.input_tokens_used, 0);
    assert_eq!(legacy.output_tokens_used, 0);
}

// ── SubagentPermission 测试 ──

#[test]
fn test_subagent_permission_serialization() {
    let read_only = SubagentPermission::ReadOnly;
    let json = serde_json::to_string(&read_only).unwrap();
    assert!(json.contains("ReadOnly"));

    let restricted = SubagentPermission::RestrictedWrite(vec!["/src".to_string()]);
    let json = serde_json::to_string(&restricted).unwrap();
    assert!(json.contains("RestrictedWrite"));

    let full = SubagentPermission::FullAccess;
    let json = serde_json::to_string(&full).unwrap();
    assert!(json.contains("FullAccess"));
}

// ── SubagentStatus 测试 ──

#[test]
fn test_subagent_status_serialization() {
    let running = SubagentStatus::Running;
    let json = serde_json::to_string(&running).unwrap();
    assert!(json.contains("Running"));

    let completed = SubagentStatus::Completed;
    let json = serde_json::to_string(&completed).unwrap();
    assert!(json.contains("Completed"));
}

// ── SubagentInfo 序列化测试 ──

#[test]
fn test_subagent_info_serialization() {
    let info = SubagentInfo {
        id: "info-id".to_string(),
        name: "test_agent".to_string(),
        agent_type: SubagentType::Plan,
        status: SubagentStatus::Running,
        started_at: chrono::Utc::now(),
        parent_id: None,
        nesting_level: 0,
    };

    let json = serde_json::to_string(&info).unwrap();
    assert!(json.contains("info-id"));
    assert!(json.contains("plan"));
}

// ── 系统提示词构建测试 ──

#[test]
fn test_build_system_prompt_explore() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        ..Default::default()
    };
    let prompt = manager.build_system_prompt(&config);
    assert!(prompt.contains("只读代码搜索代理"));
    assert!(prompt.contains("不能修改任何文件"));
}

#[test]
fn test_build_system_prompt_plan() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Plan,
        ..Default::default()
    };
    let prompt = manager.build_system_prompt(&config);
    assert!(prompt.contains("规划代理"));
    assert!(prompt.contains("实施计划"));
}

#[test]
fn test_build_system_prompt_general() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        ..Default::default()
    };
    let prompt = manager.build_system_prompt(&config);
    assert!(prompt.contains("通用代理"));
}

#[test]
fn test_build_system_prompt_with_prefix() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        system_prompt_prefix: Some("你是一个 Rust 专家。".to_string()),
        ..Default::default()
    };
    let prompt = manager.build_system_prompt(&config);
    assert!(prompt.contains("Rust 专家"));
    assert!(prompt.contains("通用代理"));
}

#[test]
fn test_build_system_prompt_readonly_warning() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        permission: SubagentPermission::ReadOnly,
        ..Default::default()
    };
    let prompt = manager.build_system_prompt(&config);
    assert!(prompt.contains("只读权限"));
}

/// 所有子代理共享输出纪律：结论写进最终回复、禁止造报告 .md、不用 emoji。
#[test]
fn test_build_system_prompt_has_common_output_discipline() {
    let manager = create_test_manager();
    for agent_type in [
        SubagentType::Explore,
        SubagentType::Plan,
        SubagentType::General,
    ] {
        let config = SubagentConfig {
            agent_type,
            ..Default::default()
        };
        let prompt = manager.build_system_prompt(&config);
        assert!(
            prompt.contains("不创建报告/总结/分析类的 .md 文件"),
            "子代理提示应禁止创建报告文件"
        );
        assert!(
            prompt.contains("调用方看不到你的中间过程"),
            "子代理提示应要求最终回复写全信息"
        );
        assert!(prompt.contains("不使用 emoji"));
    }
}

// ── 工具过滤测试 ──

#[test]
fn test_filter_tools_with_allowlist() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        allowed_tools: Some(vec!["read_file".to_string(), "search_files".to_string()]),
        ..Default::default()
    };
    let tools = manager.filter_tools(&config);
    let tool_names: Vec<&str> = tools.iter().map(|t| t.function.name.as_str()).collect();
    assert!(tool_names.contains(&"read_file"));
    assert!(tool_names.contains(&"search_files"));
    assert!(!tool_names.contains(&"edit_file"));
    assert!(!tool_names.contains(&"run_command"));
}

#[test]
fn test_filter_tools_no_allowlist() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        allowed_tools: None,
        ..Default::default()
    };
    let tools = manager.filter_tools(&config);
    // 没有允许列表时应该包含所有内置工具
    assert!(tools.len() > 3);
}

// ── 权限检查测试 ──

#[test]
fn test_check_permission_readonly() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        permission: SubagentPermission::ReadOnly,
        ..Default::default()
    };

    let empty_args = serde_json::json!({});

    // 只读代理允许低风险工具
    assert!(manager
        .check_permission(&config, "read_file", &empty_args)
        .is_ok());
    assert!(manager
        .check_permission(&config, "search_files", &empty_args)
        .is_ok());

    // 只读代理不允许中风险及以上工具
    assert!(manager
        .check_permission(&config, "edit_file", &empty_args)
        .is_err());
    assert!(manager
        .check_permission(&config, "run_command", &empty_args)
        .is_err());
    // 别名必须在风险查表前归一，否则 registry 查不到会静默放行
    assert!(manager
        .check_permission(&config, "exec", &empty_args)
        .is_err());
    assert!(manager
        .check_permission(&config, "bash", &empty_args)
        .is_err());
}

#[test]
fn test_check_permission_restricted() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Plan,
        permission: SubagentPermission::RestrictedWrite(vec!["/src".to_string()]),
        ..Default::default()
    };

    // 限制写入代理允许低风险工具
    assert!(manager
        .check_permission(&config, "read_file", &serde_json::json!({}))
        .is_ok());

    // 限制写入代理允许修改允许目录内的文件
    assert!(manager
        .check_permission(
            &config,
            "edit_file",
            &serde_json::json!({"file_path": "/src/main.rs"})
        )
        .is_ok());

    // 限制写入代理不允许修改允许目录外的文件
    assert!(manager
        .check_permission(
            &config,
            "edit_file",
            &serde_json::json!({"file_path": "/etc/config.toml"})
        )
        .is_err());

    // 限制写入代理不允许执行命令
    assert!(manager
        .check_permission(&config, "run_command", &serde_json::json!({}))
        .is_err());
}

#[test]
fn test_check_permission_full_access() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        permission: SubagentPermission::FullAccess,
        ..Default::default()
    };

    let empty_args = serde_json::json!({});

    // 完全权限允许所有工具
    assert!(manager
        .check_permission(&config, "read_file", &empty_args)
        .is_ok());
    assert!(manager
        .check_permission(&config, "edit_file", &empty_args)
        .is_ok());
    assert!(manager
        .check_permission(&config, "run_command", &empty_args)
        .is_ok());
}

// ── 工具允许列表检查测试 ──

#[test]
fn test_check_tool_allowed() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        allowed_tools: Some(vec!["read_file".to_string()]),
        ..Default::default()
    };

    assert!(manager.check_tool_allowed(&config, "read_file").is_ok());
    assert!(manager.check_tool_allowed(&config, "edit_file").is_err());
}

/// 回归（2026-11-30 会话）：允许列表存规范名 `run_command`，模型输出别名
/// `exec` 时门禁必须放行——executor 与 hooks_sandbox 早已把它当 run_command。
#[test]
fn test_check_tool_allowed_accepts_canonical_alias() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        allowed_tools: Some(vec!["run_command".to_string()]),
        ..Default::default()
    };

    assert!(manager.check_tool_allowed(&config, "exec").is_ok());
    assert!(manager.check_tool_allowed(&config, "execute").is_ok());
    assert!(manager.check_tool_allowed(&config, "bash").is_ok());
    assert!(
        manager.check_tool_allowed(&config, "edit_file").is_err(),
        "别名归一不得放宽真正的越权调用"
    );
}

#[test]
fn test_check_tool_allowed_no_list() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        allowed_tools: None,
        ..Default::default()
    };

    // 没有允许列表时所有工具都允许
    assert!(manager.check_tool_allowed(&config, "read_file").is_ok());
    assert!(manager.check_tool_allowed(&config, "edit_file").is_ok());
    assert!(manager.check_tool_allowed(&config, "run_command").is_ok());
}

// ── 执行测试 ──

#[tokio::test]
async fn test_execute_subagent() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::General,
        name: "test".to_string(),
        description: "测试代理".to_string(),
        permission: SubagentPermission::FullAccess,
        max_iterations: 5,
        max_tokens: 10_000,
        ..Default::default()
    };

    let result = manager.execute(config, "测试任务".to_string()).await;
    assert!(result.is_ok());

    let result = result.unwrap();
    assert!(result.success);
    assert_eq!(result.name, "test");
    assert_eq!(result.agent_type, SubagentType::General);
    assert!(result.tokens_used > 0);
    // duration_ms 为非负值，测试运行时间通常极短，不做强断言
}

#[tokio::test]
async fn test_execute_parallel() {
    let manager = create_test_manager();

    let tasks = vec![
        (
            SubagentConfig {
                agent_type: SubagentType::Explore,
                name: "explore_1".to_string(),
                description: "探索代理1".to_string(),
                permission: SubagentPermission::ReadOnly,
                max_iterations: 3,
                max_tokens: 5_000,
                ..Default::default()
            },
            "搜索代码".to_string(),
        ),
        (
            SubagentConfig {
                agent_type: SubagentType::General,
                name: "general_1".to_string(),
                description: "通用代理1".to_string(),
                permission: SubagentPermission::FullAccess,
                max_iterations: 3,
                max_tokens: 5_000,
                ..Default::default()
            },
            "执行任务".to_string(),
        ),
    ];

    let results = manager.execute_parallel(tasks).await;
    assert!(results.is_ok());

    let results = results.unwrap();
    assert_eq!(results.len(), 2);

    // 验证结果
    for result in &results {
        assert!(result.success);
    }
}

#[tokio::test]
async fn test_list_active_empty() {
    let manager = create_test_manager();
    let active = manager.list_active().await;
    assert!(active.is_empty());
}

// ── v1.0.393：ActiveAgentGuard 槽位回收回归（事故：task abort 后 Running 僵尸泄漏）──

/// chat 直接 panic 的 provider（验证 catch_unwind 路径槽位回收）
struct PanicProvider {
    config: ProviderConfig,
}
impl PanicProvider {
    fn new() -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
        }
    }
}
#[async_trait::async_trait]
impl ModelProvider for PanicProvider {
    async fn chat(
        &self,
        _request: ChatRequest,
    ) -> sinocode_models::error::ModelResult<ChatResponse> {
        panic!("PanicProvider: 模拟 worker 推理 panic");
    }
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

/// chat 永远不返回的 provider（验证 task 被 abort 时 guard drop 回收）
struct HangingProvider {
    config: ProviderConfig,
}
impl HangingProvider {
    fn new() -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
        }
    }
}
#[async_trait::async_trait]
impl ModelProvider for HangingProvider {
    async fn chat(
        &self,
        _request: ChatRequest,
    ) -> sinocode_models::error::ModelResult<ChatResponse> {
        // 远超 worker 总超时地挂住；测试中由外部 abort 触发取消
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        unreachable!("HangingProvider 不应在被 abort 后返回")
    }
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

/// 按任务文本选择性延迟的 provider（验证结果按提交顺序而非完成顺序返回）
struct KeywordDelayedProvider {
    config: ProviderConfig,
}
impl KeywordDelayedProvider {
    fn new() -> Self {
        Self {
            config: ProviderConfig::openai("mock-key"),
        }
    }
}
#[async_trait::async_trait]
impl ModelProvider for KeywordDelayedProvider {
    async fn chat(
        &self,
        request: ChatRequest,
    ) -> sinocode_models::error::ModelResult<ChatResponse> {
        let haystack: String = request
            .messages
            .iter()
            .map(|m| m.content.as_text())
            .collect();
        if haystack.contains("SLOW_MARKER") {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        Ok(ChatResponse {
            capture: Default::default(),
            id: "mock-id".to_string(),
            model: "mock-model".to_string(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage::assistant("任务完成"),
                finish_reason: "stop".to_string(),
            }],
            usage: Usage {
                cache_fields_reported: true,
                prompt_tokens: 10,
                completion_tokens: 20,
                total_tokens: 30,
                ..Default::default()
            },
            thinking: None,
        })
    }
    fn provider_type(&self) -> ProviderType {
        ProviderType::OpenAI
    }
    fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

#[tokio::test]
async fn test_active_slot_reclaimed_after_success() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        name: "ok".to_string(),
        max_iterations: 3,
        max_tokens: 5_000,
        ..Default::default()
    };
    manager
        .execute(config, "正常任务".to_string())
        .await
        .unwrap();
    assert!(
        manager.list_active().await.is_empty(),
        "正常完成后不得残留 Running 槽位"
    );
}

#[tokio::test]
async fn test_active_slot_reclaimed_after_panic() {
    let provider = Arc::new(PanicProvider::new());
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let config = SubagentConfig {
        name: "panic_agent".to_string(),
        max_iterations: 3,
        max_tokens: 5_000,
        ..Default::default()
    };
    // worker 内部 panic 被 catch_unwind 兜住，execute 以 success=false 结果返回
    let result = manager.execute(config, "panic 任务".to_string()).await;
    let outcome = result.expect("panic 被捕获后应返回 Ok(失败结果) 而非传播 panic");
    assert!(!outcome.success, "panic 必须判定为失败");
    assert!(outcome.error.is_some(), "失败结果应携带 panic 错误信息");
    assert!(
        manager.list_active().await.is_empty(),
        "panic 后 Running 槽位必须由守卫回收"
    );
}

#[tokio::test]
async fn test_active_slot_reclaimed_after_task_abort() {
    // 事故原样复现：外层墙钟 drop JoinSet → worker task 被 abort（既非 panic
    // 也不执行普通清理语句），旧实现 Running 条目永久残留。
    let provider = Arc::new(HangingProvider::new());
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let active_handle = manager.active_agents.clone();
    let config = SubagentConfig {
        name: "hanging_agent".to_string(),
        max_iterations: 3,
        max_tokens: 5_000,
        ..Default::default()
    };
    let join =
        tokio::spawn(async move { manager.execute(config, "挂起任务 HANG".to_string()).await });
    // 等 worker 完成注册
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while active_handle.read().await.is_empty() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        active_handle.read().await.len(),
        1,
        "worker 应已注册一个 Running 槽位"
    );
    // 外层中止：abort task（等价 JoinSet drop / shutdown）
    join.abort();
    let _ = join.await;
    // guard 的 Drop 必须回收槽位（给异步回收分支一点调度余量）
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !active_handle.read().await.is_empty() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        active_handle.read().await.is_empty(),
        "task abort 后 Running 槽位必须由 ActiveAgentGuard 回收，不得泄漏"
    );
}

#[tokio::test]
async fn test_parallel_results_preserve_submission_order() {
    // 慢任务放在提交顺序第 1 位：旧实现按完成顺序 push 会得到 [fast, slow]，
    // v1.0.393 起必须按提交索引返回 [slow, fast]。
    let provider = Arc::new(KeywordDelayedProvider::new());
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);

    let tasks = vec![
        (
            SubagentConfig {
                name: "slow_agent".to_string(),
                max_iterations: 1,
                max_tokens: 5_000,
                ..Default::default()
            },
            "SLOW_MARKER 慢任务".to_string(),
        ),
        (
            SubagentConfig {
                name: "fast_agent".to_string(),
                max_iterations: 1,
                max_tokens: 5_000,
                ..Default::default()
            },
            "快任务".to_string(),
        ),
    ];
    let results = manager.execute_parallel(tasks).await.unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(
        results[0].name,
        "slow_agent",
        "结果必须按提交顺序归位，实际: {:?}",
        results.iter().map(|r| &r.name).collect::<Vec<_>>()
    );
    assert_eq!(results[1].name, "fast_agent");
}

#[tokio::test]
async fn test_cancel_nonexistent() {
    let manager = create_test_manager();
    let result = manager.cancel("nonexistent-id").await;
    assert!(result.is_err());
}

// ── TaskComplexity 测试 ──

#[test]
fn test_task_complexity_serialization() {
    let simple = TaskComplexity::Simple;
    let json = serde_json::to_string(&simple).unwrap();
    assert!(json.contains("simple"));

    let complex = TaskComplexity::Complex;
    let json = serde_json::to_string(&complex).unwrap();
    assert!(json.contains("complex"));
}

// ── ModelSelectionStrategy 测试 ──

#[test]
fn test_model_selection_strategy_default() {
    let strategy = ModelSelectionStrategy::default();
    assert_eq!(strategy, ModelSelectionStrategy::SameAsParent);
}

#[test]
fn test_model_selection_strategy_serialization() {
    let same = ModelSelectionStrategy::SameAsParent;
    let json = serde_json::to_string(&same).unwrap();
    assert!(json.contains("same_as_parent"));

    let fixed = ModelSelectionStrategy::Fixed {
        model: "gpt-5-mini".to_string(),
        provider: Some("openai".to_string()),
    };
    let json = serde_json::to_string(&fixed).unwrap();
    assert!(json.contains("fixed"));
    assert!(json.contains("gpt-5-mini"));

    let auto = ModelSelectionStrategy::Auto {
        simple_model: Some("deepseek-chat".to_string()),
        medium_model: Some("gpt-5".to_string()),
        complex_model: Some("claude-sonnet-4-20250514".to_string()),
    };
    let json = serde_json::to_string(&auto).unwrap();
    assert!(json.contains("auto"));
    assert!(json.contains("deepseek-chat"));
}

#[test]
fn test_model_selection_strategy_deserialization() {
    let json = r#"{"type":"fixed","model":"gpt-5-mini","provider":"openai"}"#;
    let strategy: ModelSelectionStrategy = serde_json::from_str(json).unwrap();
    match strategy {
        ModelSelectionStrategy::Fixed { model, provider } => {
            assert_eq!(model, "gpt-5-mini");
            assert_eq!(provider, Some("openai".to_string()));
        }
        _ => panic!("期望 Fixed 策略"),
    }
}

// ── select_model 测试 ──

#[test]
fn test_select_model_same_as_parent() {
    let manager = create_test_manager();
    let strategy = ModelSelectionStrategy::SameAsParent;
    let (provider, model) = manager.select_model(&strategy, "任意任务");
    assert_eq!(provider, "openai");
    assert_eq!(model, manager.default_model);
}

#[test]
fn test_select_model_fixed() {
    let manager = create_test_manager();
    let strategy = ModelSelectionStrategy::Fixed {
        model: "gpt-5".to_string(),
        provider: Some("openai".to_string()),
    };
    let (provider, model) = manager.select_model(&strategy, "任意任务");
    assert_eq!(provider, "openai");
    assert_eq!(model, "gpt-5");
}

#[test]
fn test_select_model_fixed_no_provider() {
    let manager = create_test_manager();
    let strategy = ModelSelectionStrategy::Fixed {
        model: "gpt-5".to_string(),
        provider: None,
    };
    let (provider, model) = manager.select_model(&strategy, "任意任务");
    assert_eq!(provider, manager.default_provider);
    assert_eq!(model, "gpt-5");
}

#[test]
fn test_select_model_auto_simple() {
    let manager = create_test_manager();
    let strategy = ModelSelectionStrategy::Auto {
        simple_model: Some("gpt-5-mini".to_string()),
        medium_model: Some("gpt-5".to_string()),
        complex_model: Some("gpt-5.4".to_string()),
    };
    let (_, model) = manager.select_model(&strategy, "查找所有 TODO 注释");
    assert_eq!(model, "gpt-5-mini");
}

#[test]
fn test_select_model_auto_complex() {
    let manager = create_test_manager();
    let strategy = ModelSelectionStrategy::Auto {
        simple_model: Some("gpt-5-mini".to_string()),
        medium_model: Some("gpt-5".to_string()),
        complex_model: Some("gpt-5.4".to_string()),
    };
    let (_, model) = manager.select_model(&strategy, "重构整个认证模块的架构");
    assert_eq!(model, "gpt-5.4");
}

#[test]
fn test_select_model_unavailable_fallback() {
    // R13-FIX-003: 当所选模型不在 available_models 中时，应回退到默认模型。
    // v1.0.125 后 ProviderConfig 不再携带内置默认模型列表，因此这里显式构造一个
    // 携带非空 available_models / default_model 的 Mock 提供商来验证回退逻辑。
    let provider = Arc::new(MockProvider::with_config(ProviderConfig {
        default_model: "gpt-5.4".to_string(),
        available_models: vec![
            "gpt-5.4".to_string(),
            "gpt-5".to_string(),
            "gpt-5-mini".to_string(),
        ],
        ..ProviderConfig::openai("mock-key")
    }));
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let strategy = ModelSelectionStrategy::Auto {
        simple_model: Some("deepseek-chat".to_string()),
        medium_model: Some("gpt-5".to_string()),
        complex_model: Some("claude-sonnet-4-20250514".to_string()),
    };
    // Simple 复杂度选择 "deepseek-chat"（不可用），应回退到默认模型 "gpt-5.4"
    let (_, model) = manager.select_model(&strategy, "查找所有 TODO 注释");
    assert_eq!(model, manager.default_model);

    // Complex 复杂度选择 "claude-sonnet-4-20250514"（不可用），也应回退
    let (_, model) = manager.select_model(&strategy, "重构整个认证模块的架构");
    assert_eq!(model, manager.default_model);
}

#[test]
fn test_select_model_auto_medium() {
    let manager = create_test_manager();
    let strategy = ModelSelectionStrategy::Auto {
        simple_model: Some("gpt-5-mini".to_string()),
        medium_model: Some("gpt-5".to_string()),
        complex_model: Some("gpt-5.4".to_string()),
    };
    let (_, model) = manager.select_model(&strategy, "修复登录页面的按钮样式问题");
    assert_eq!(model, "gpt-5");
}

#[test]
fn test_select_model_auto_fallback_to_default() {
    let manager = create_test_manager();
    let strategy = ModelSelectionStrategy::Auto {
        simple_model: None,
        medium_model: None,
        complex_model: None,
    };
    let (_, model) = manager.select_model(&strategy, "任意任务");
    assert_eq!(model, manager.default_model);
}

/// v1.0.327 事故回归：模型连续返回空响应（reasoning 模型只思考/被截断）时，
/// 子代理绝不能标记"成功"——必须经 3 轮续写提醒后判失败并带原因，
/// 防止父代理收到"✅ 成功"却无任何发现/落盘（2026-09-17 三子代理空输出事故）。
#[tokio::test]
async fn test_empty_response_subagent_not_reported_success() {
    /// 永远返回空正文、无工具调用的 provider（模拟 reasoning 模型空回合）
    struct EmptyProvider {
        config: ProviderConfig,
    }
    #[async_trait::async_trait]
    impl ModelProvider for EmptyProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            Ok(ChatResponse {
                capture: Default::default(),
                id: "empty-id".to_string(),
                model: "empty-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(""),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    let provider = Arc::new(EmptyProvider {
        config: ProviderConfig::openai("mock-key"),
    });
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let config = SubagentConfig {
        name: "empty-test".to_string(),
        ..Default::default()
    };
    let result = manager
        .execute(config, "审查并修复所有 bug".to_string())
        .await
        .unwrap();
    assert!(
        !result.success,
        "连续空响应必须判失败，不能冒充成功（output={:?}）",
        result.output
    );
    assert!(result.output.trim().is_empty());
    let err = result.error.unwrap_or_default();
    assert!(
        err.contains("未产出"),
        "失败原因应说明未产出，实际: {}",
        err
    );
    assert!(
        result.iterations > 0,
        "空转终止也要如实上报已完成的轮次，不得填 0（实际 {}）",
        result.iterations
    );
}

/// 2026-11-06 15:00 会话实证回归：子代理推理中断（重试后仍错）时，
/// **已完成轮次的账本必须随失败一起交回**。旧实现走 `Err` 返回，
/// `execute` 的 Err 臂只能硬编码 0，父代理看到「迭代 0 轮 / Token 0」
/// 便判定子代理什么都没干而整批重做——已经烧掉的 token 和已经落盘的
/// 文件凭空蒸发。
#[tokio::test]
async fn test_aborted_subagent_keeps_completed_round_accounting() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 第 1 轮返回空正文（框架续写提醒，记为已完成 1 轮并计入 token），
    /// 第 2 轮起持续失败 —— 触发「推理失败（重试后仍错）」中断路径。
    struct FailAfterFirstRoundProvider {
        config: ProviderConfig,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl ModelProvider for FailAfterFirstRoundProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n >= 1 {
                return Err(sinocode_models::error::ModelError::ApiError(
                    "模拟网关 500".to_string(),
                ));
            }
            Ok(ChatResponse {
                capture: Default::default(),
                id: "round1-id".to_string(),
                model: "round1-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(""),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
                    cache_fields_reported: true,
                    prompt_tokens: 10,
                    completion_tokens: 20,
                    total_tokens: 30,
                    ..Default::default()
                },
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    let provider = Arc::new(FailAfterFirstRoundProvider {
        config: ProviderConfig::openai("mock-key"),
        calls: AtomicUsize::new(0),
    });
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let config = SubagentConfig {
        name: "abort-test".to_string(),
        ..Default::default()
    };
    let result = manager
        .execute(config, "排查压缩管线的根因".to_string())
        .await
        .unwrap();

    assert!(
        !result.success,
        "推理中断必须是失败，不得冒充成功: {:?}",
        result.output
    );
    assert!(
        result.output.is_empty(),
        "中断时不得编造结论正文: {:?}",
        result.output
    );
    let err = result.error.unwrap_or_default();
    assert!(
        err.contains("重试后仍错"),
        "失败原因应保留中断原文，实际: {}",
        err
    );
    // 这三行就是本次修复的全部意义：账本不能是 0
    assert_eq!(result.iterations, 1, "已完成轮次必须如实上报（旧实现填 0）");
    assert_eq!(result.input_tokens_used, 10, "第 1 轮的输入 token 必须回流");
    assert_eq!(
        result.output_tokens_used, 20,
        "第 1 轮的输出 token 必须回流"
    );
    assert_eq!(result.tokens_used, 30, "合计口径 = 输入 + 输出");
}

/// v1.0.556 回归：批墙钟占位符不许把「被中止的任务」算成已完成。
///
/// 旧实现直接取 `collected.len()`，而占位符正是在同一个循环里逐条插入的，
/// 于是 0 成功时也能印出「同批 3 个已完成子代理的结果已保留」，主动误导主代理。
#[test]
fn test_wall_abort_message_does_not_claim_completed_slots() {
    let none = SubagentManager::wall_abort_message(std::time::Duration::from_secs(1800), 0, 0, 3);
    assert!(
        none.contains("已收口 0 个（成功 0、失败 0），其余 3 个被中止"),
        "实际: {}",
        none
    );
    assert!(
        !none.contains("已完成"),
        "不得再出现把中止槽位也算进去的「已完成」措辞，实际: {}",
        none
    );

    // 混合批次：成功 / 失败 / 中止三个口径必须各自独立
    let mixed = SubagentManager::wall_abort_message(std::time::Duration::from_secs(1800), 3, 1, 5);
    assert!(
        mixed.contains("已收口 3 个（成功 1、失败 2），其余 2 个被中止"),
        "实际: {}",
        mixed
    );
}

/// v1.0.556 回归（调用点）：批墙钟真的触发时，占位符文案的口径必须来自
/// 「插入占位符之前」的收口数。两个 worker 都挂住 → 成功/失败都应为 0，
/// 而旧实现会在同一个循环里把自己数成「同批 N 个已完成」。
#[tokio::test]
async fn test_wall_batch_abort_reports_zero_settled() {
    let provider = Arc::new(HangingProvider::new());
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let mk = |desc: &str| {
        (
            SubagentConfig {
                name: desc.to_string(),
                ..Default::default()
            },
            format!("挂起任务 {} HANG", desc),
        )
    };
    // 300ms 墙钟 vs provider 的 3600s 挂起：批次必然在 0 收口时中止
    let scope = crate::subagent::ParallelBatchScope {
        deadline: Some(std::time::Instant::now() + std::time::Duration::from_millis(300)),
        progress_offset: 0,
        progress_total: 2,
    };
    let results = manager
        .execute_parallel_with_router_scoped(vec![mk("a"), mk("b")], None, scope)
        .await
        .expect("批墙钟中止应按槽位返回，不应整体报错");
    assert_eq!(results.len(), 2, "返回长度必须恒等于任务数");
    for r in &results {
        assert!(!r.success, "被中止的任务不得标成功");
        let err = r.error.as_deref().unwrap_or("");
        assert!(
            err.contains("已收口 0 个（成功 0、失败 0），其余 2 个被中止"),
            "中止文案应按真实收口口径计数，实际: {}",
            err
        );
        assert!(
            !err.contains("已完成"),
            "不得声称有已完成同伴，实际: {}",
            err
        );
    }
}

/// v1.0.556 回归：仅凭错误**文案**不得累加限流证据。
///
/// worker 的派生 manager 与本批共享 `inference_timeouts`，循环内每次真超时已经计过
/// 一次；批收尾再按「推理超时 / 无响应」关键词重数一遍，4 个 worker 失败就变成 +8，
/// 而 RATE_LIMIT_STREAK 的口径是「连续 N 次」——并发收缩直接快一倍。
#[tokio::test]
async fn test_error_text_alone_is_not_rate_limit_evidence() {
    /// 每次都返回「无响应」文案、但**从不真正挂到超时**的 provider
    struct SilentGatewayProvider {
        config: ProviderConfig,
    }
    #[async_trait::async_trait]
    impl ModelProvider for SilentGatewayProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            Err(sinocode_models::error::ModelError::ApiError(
                "上游网关静默，连接无响应".to_string(),
            ))
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    let provider = Arc::new(SilentGatewayProvider {
        config: ProviderConfig::openai("mock-key"),
    });
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    manager
        .max_concurrent
        .store(2, std::sync::atomic::Ordering::Relaxed);

    let mk = |desc: &str| {
        (
            SubagentConfig {
                name: desc.to_string(),
                ..Default::default()
            },
            format!("只读任务 {}：回答 ok", desc),
        )
    };
    let results = manager
        .execute_parallel(vec![mk("a"), mk("b")])
        .await
        .expect("并行批次不应整体报错");
    assert_eq!(results.len(), 2, "返回长度必须恒等于任务数");
    assert!(
        results.iter().all(|r| !r.success),
        "provider 持续失败，两个槽位都应为失败"
    );
    // 前提核对：文案里确实含关键词，旧实现正是靠它重数的
    assert!(
        results
            .iter()
            .any(|r| r.error.as_deref().unwrap_or("").contains("无响应")),
        "本用例依赖文案含「无响应」，实际: {:?}",
        results
            .iter()
            .map(|r| r.error.as_deref())
            .collect::<Vec<_>>()
    );
    // 结论：没有任何真实推理超时，限流证据必须仍是 0
    assert_eq!(
        manager
            .inference_timeouts
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "仅凭错误文案不得累加限流证据（旧实现在这里会 +2）"
    );
}

/// v1.0.556 回归：子代理推理入口发出的请求必须是不带 `provider/` 前缀的真名。
///
/// 前缀解释统一在路由层（`chat_stream_for_model` / `chat_for_model` 复用
/// `find_provider_for_model`，与父会话 `route()` 同一套判定），这里端到端验证
/// 子代理链路真的收到了裸名。网关实测 A/B：`magpie/auto/hy4free` → 404，
/// `auto/hy4free` → 200。
#[tokio::test]
async fn test_subagent_inference_strips_unroutable_provider_prefix() {
    use sinocode_models::router::ModelRouter;

    /// 把每次收到的 request.model 记下来的 provider
    struct RecordingProvider {
        config: ProviderConfig,
        seen: Arc<std::sync::Mutex<Vec<String>>>,
    }
    #[async_trait::async_trait]
    impl ModelProvider for RecordingProvider {
        async fn chat(
            &self,
            request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            self.seen.lock().unwrap().push(request.model.clone());
            Ok(ChatResponse {
                capture: Default::default(),
                id: "rec-id".to_string(),
                model: request.model.clone(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("任务完成"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider = Arc::new(RecordingProvider {
        config: ProviderConfig {
            default_model: "auto/hy4free".to_string(),
            available_models: vec!["auto/hy4free".to_string()],
            ..ProviderConfig::openai("mock-key")
        },
        seen: seen.clone(),
    });
    let dyn_provider: Arc<dyn ModelProvider> = provider.clone();
    let mut router = ModelRouter::new();
    router.add_provider("magpie", dyn_provider.clone(), None);
    router.set_default_provider("magpie");

    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::with_router(dyn_provider, executor, router);

    // 前提核对：前缀形态确实无人认领
    let rt = manager.router.as_ref().expect("本用例必须带路由器");
    assert!(!rt.is_model_available("magpie/auto/hy4free"));
    assert!(rt.is_model_available("auto/hy4free"));

    let req = ChatRequest::new(
        "magpie/auto/hy4free",
        vec![ChatMessage::user("只读任务：回答 ok")],
    );
    let (resp, _thinking) = manager
        .run_subagent_inference(req, "sub-x", 0)
        .await
        .expect("剥前缀后应能正常推理");

    let models = seen.lock().unwrap().clone();
    assert_eq!(models.len(), 1, "应恰好发出一次请求，实际 {:?}", models);
    assert_eq!(
        models[0], "auto/hy4free",
        "无提供商认领的 provider/ 前缀必须剥掉后再发"
    );
    assert_eq!(resp.model, "auto/hy4free");
}

/// v1.0.480 事故回归：模型把工具调用写成正文时，子代理不许把这段协议文本当
/// 「最终回复」返回 ✅ 成功。旧逻辑里子代理路径完全没有主循环的恢复/重发/清洗
/// 三道闸，父代理会收到一整段 DSML 标签当「审查报告」，且全程零报错——比主循环
/// 那侧的假完成更隐蔽，因为它连"失败"都不会标。
#[tokio::test]
async fn test_text_written_tool_call_subagent_not_reported_success() {
    /// 永远把工具调用写成正文（且缺工具名、框架无法解析）的 provider
    struct MarkupProvider {
        config: ProviderConfig,
    }
    #[async_trait::async_trait]
    impl ModelProvider for MarkupProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            let close = concat!("<", "/", "｜DSML｜");
            Ok(ChatResponse {
                capture: Default::default(),
                id: "markup-id".to_string(),
                model: "markup-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(format!(
                        "<｜DSML｜invoke>\n\
                             <｜DSML｜parameter name=\"command\">ls{close}parameter>\n\
                             {close}invoke>"
                    )),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    let provider = Arc::new(MarkupProvider {
        config: ProviderConfig::openai("mock-key"),
    });
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let config = SubagentConfig {
        name: "markup-test".to_string(),
        ..Default::default()
    };
    let result = manager
        .execute(config, "审查 agent.rs 的关键问题".to_string())
        .await
        .unwrap();

    assert!(
        !result.success,
        "无法解析的协议正文不得当作子代理结论（output={:?}）",
        result.output
    );
    assert!(
        !result.output.contains("DSML"),
        "交回父代理的内容里不该有协议标签: {:?}",
        result.output
    );
    let err = result.error.unwrap_or_default();
    assert!(
        err.contains("无法解析"),
        "失败原因应说明是协议漂移，实际: {err}"
    );
}

/// v1.0.488 回归：模型把自己编的 `<system-reasoning>` 块当正文吐出来时，子代理不许
/// 把推理原文交回父代理。`impl_loop` 的历史 push、最终返回、触顶结论保全三条路都从
/// 同一个 `text` 流出，本用例验最外圈那条（父代理收到的 output）。
#[tokio::test]
async fn test_self_authored_reasoning_block_not_returned_to_parent() {
    struct LeakProvider {
        config: ProviderConfig,
    }
    #[async_trait::async_trait]
    impl ModelProvider for LeakProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            let open = "<system-reasoning>";
            let close = concat!("<", "/", "system-reasoning>");
            Ok(ChatResponse {
                capture: Default::default(),
                id: "leak-id".to_string(),
                model: "leak-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant(format!(
                        "{open}\n先查 impl_loop 的历史写入点，再看 step_decide 的 emit，\
                             两处都要改。\n{close}\n\n结论：需要在正文入口剥离自造推理块。"
                    )),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    let provider = Arc::new(LeakProvider {
        config: ProviderConfig::openai("mock-key"),
    });
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let config = SubagentConfig {
        name: "leak-test".to_string(),
        ..Default::default()
    };
    let result = manager
        .execute(config, "排查推理泄露".to_string())
        .await
        .unwrap();

    assert!(
        result.success,
        "有正文的正常结论应判成功，错误={:?}",
        result.error
    );
    assert!(
        !result.output.contains("system-reasoning") && !result.output.contains("先查"),
        "推理原文不得交回父代理: {:?}",
        result.output
    );
    assert!(
        result.output.contains("剥离自造推理块"),
        "剥离后正常结论必须保留: {:?}",
        result.output
    );
}

/// 子代理缓存路由键：父会话注入的键必须被 derive 副本继承，
/// 且子代理推理请求能读取到（与父会话共享网关缓存区）。
#[test]
fn test_subagent_prompt_cache_key_inherited_by_derived_manager() {
    let manager = create_test_manager();
    assert_eq!(manager.prompt_cache_key(), None);

    manager.set_prompt_cache_key("sinocode-session-abc");
    assert_eq!(
        manager.prompt_cache_key().as_deref(),
        Some("sinocode-session-abc")
    );

    // derive_with_router 是执行时实际使用的副本，必须继承缓存键
    let derived = manager.derive_with_router(None);
    assert_eq!(
        derived.prompt_cache_key().as_deref(),
        Some("sinocode-session-abc"),
        "执行副本必须继承父会话缓存路由键，否则子代理每轮推理冷启动"
    );
}

/// 2026-12-25 审计（A）回归：生产装配点必须用 `with_router` 携带路由器。
///
/// `new()` 构造的 manager 无路由器，推理退回固定 provider 的非流式 chat()：
/// 无流式聚合、无「模型→提供商」路由与前缀剥离、无 failover。CLI REPL /
/// batch / GUI（启动+热重载）/ fork worker 五处装配点曾全部用 `new()`。
/// 这里断言两条链路的行为差异 + 执行副本继承路由器，装配点本身由
/// check-wiring 的 `subagent-manager-router` 契约防回退。
#[tokio::test]
async fn test_subagent_manager_router_wiring_changes_inference_path() {
    use sinocode_models::router::ModelRouter;

    struct RecordingProvider {
        config: ProviderConfig,
        seen: Arc<std::sync::Mutex<Vec<String>>>,
    }
    #[async_trait::async_trait]
    impl ModelProvider for RecordingProvider {
        async fn chat(
            &self,
            request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            self.seen.lock().unwrap().push(request.model.clone());
            Ok(ChatResponse {
                capture: Default::default(),
                id: "rec-id".to_string(),
                model: request.model.clone(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("ok"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage::default(),
                thinking: None,
            })
        }
        fn provider_type(&self) -> ProviderType {
            ProviderType::OpenAI
        }
        fn config(&self) -> &ProviderConfig {
            &self.config
        }
    }

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider = Arc::new(RecordingProvider {
        config: ProviderConfig {
            default_model: "auto/hy4free".to_string(),
            available_models: vec!["auto/hy4free".to_string()],
            ..ProviderConfig::openai("mock-key")
        },
        seen: seen.clone(),
    });
    let dyn_provider: Arc<dyn ModelProvider> = provider.clone();
    let mut router = ModelRouter::new();
    router.add_provider("magpie", dyn_provider.clone(), None);
    router.set_default_provider("magpie");

    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));

    // 无路由器（旧装配）：带 provider/ 前缀的模型名原样发出（线上 404 形态）
    let bare = SubagentManager::new(dyn_provider.clone(), executor.clone());
    assert!(bare.router.is_none());
    let req = ChatRequest::new(
        "magpie/auto/hy4free",
        vec![ChatMessage::user("只读任务：回答 ok")],
    );
    let _ = bare
        .run_subagent_inference(req, "sub-bare", 0)
        .await
        .expect("固定 provider 直连应成功");
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["magpie/auto/hy4free"],
        "无路由器时前缀原样透传——这正是必须补 with_router 的原因"
    );
    seen.lock().unwrap().clear();

    // 有路由器（修复后装配）：前缀在路由层剥掉，发出的请求是裸名
    let wired =
        SubagentManager::with_router(dyn_provider.clone(), executor.clone(), router.clone());
    assert!(wired.router.is_some());
    let req = ChatRequest::new(
        "magpie/auto/hy4free",
        vec![ChatMessage::user("只读任务：回答 ok")],
    );
    let _ = wired
        .run_subagent_inference(req, "sub-wired", 0)
        .await
        .expect("路由链路应成功");
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        ["auto/hy4free"],
        "with_router 装配必须走路由链路（含前缀剥离）"
    );

    // 执行副本（derive_with_router(None)）必须继承路由器，否则装配了也白装
    let derived = wired.derive_with_router(None);
    assert!(
        derived.router.is_some(),
        "执行副本必须继承 with_router 注入的路由器"
    );
}
