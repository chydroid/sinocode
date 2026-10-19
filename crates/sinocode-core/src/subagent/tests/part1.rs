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
        let err =
            parse_parallel_tasks(&serde_json::json!({ "tasks": {"prompt": "x"} })).unwrap_err();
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
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("任务完成"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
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
        assert!(!tool_names.contains(&"write_file"));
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
            .check_permission(&config, "write_file", &empty_args)
            .is_err());
        assert!(manager
            .check_permission(&config, "run_command", &empty_args)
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
                "write_file",
                &serde_json::json!({"file_path": "/src/main.rs"})
            )
            .is_ok());

        // 限制写入代理不允许修改允许目录外的文件
        assert!(manager
            .check_permission(
                &config,
                "write_file",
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
            .check_permission(&config, "write_file", &empty_args)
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
        assert!(manager.check_tool_allowed(&config, "write_file").is_err());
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
        assert!(manager.check_tool_allowed(&config, "write_file").is_ok());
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
                id: "mock-id".to_string(),
                model: "mock-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant("任务完成"),
                    finish_reason: "stop".to_string(),
                }],
                usage: Usage {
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

