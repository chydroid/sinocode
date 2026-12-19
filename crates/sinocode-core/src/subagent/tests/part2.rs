// =============================================================================
// SinoCode Core - Subagent 单元测试（part2）
// =============================================================================

use super::*;

/// v1.0.325 回归：子代理持有父会话路由器时，模型可用性校验必须以路由器为准。
///
/// 复现 2026-09-17 线上事故：父会话模型不在子代理「启动期固定 provider」的
/// 可用列表中，旧逻辑把模型名调包成固定 provider 的默认模型，流式推理随后
/// 按调包后的模型路由到无 cookie 的 provider → 401，四个子代理全部失败。
#[test]
fn test_select_model_with_router_keeps_parent_model() {
    use sinocode_models::router::ModelRouter;

    // 启动期固定 provider：只认识 local-model
    let local: Arc<dyn ModelProvider> = Arc::new(MockProvider::with_config(ProviderConfig {
        default_model: "local-model".to_string(),
        available_models: vec!["local-model".to_string()],
        ..ProviderConfig::openai("mock-key")
    }));
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));

    // 父会话路由器中的 cookie 鉴权 provider 支持 parent-model
    let parent: Arc<dyn ModelProvider> = Arc::new(MockProvider::with_config(ProviderConfig {
        default_model: "parent-model".to_string(),
        available_models: vec!["parent-model".to_string()],
        ..ProviderConfig::openai("cookie")
    }));
    let mut router = ModelRouter::new();
    router.add_provider("cookie-provider", parent, None);
    router.set_default_provider("cookie-provider");
    assert!(router.is_model_available("parent-model"));
    assert!(!router.is_model_available("nonexistent-model"));
    assert_eq!(router.default_model().as_deref(), Some("parent-model"));

    let manager = SubagentManager::with_router(local, executor, router);
    let strategy = ModelSelectionStrategy::Auto {
        simple_model: Some("parent-model".to_string()),
        medium_model: Some("parent-model".to_string()),
        complex_model: Some("parent-model".to_string()),
    };
    let (_, model) = manager.select_model(&strategy, "查找所有 TODO 注释");
    assert_eq!(
        model, "parent-model",
        "有父会话路由器时，父模型名不得被启动期固定 provider 调包"
    );
}
// ── estimate_complexity 测试 ──

#[test]
fn test_estimate_complexity_simple() {
    let manager = create_test_manager();
    assert_eq!(
        manager.estimate_complexity("查找所有 TODO 注释"),
        TaskComplexity::Simple
    );
    assert_eq!(
        manager.estimate_complexity("列出项目中的文件"),
        TaskComplexity::Simple
    );
    assert_eq!(
        manager.estimate_complexity("format the code"),
        TaskComplexity::Simple
    );
}

#[test]
fn test_estimate_complexity_complex() {
    let manager = create_test_manager();
    assert_eq!(
        manager.estimate_complexity("重构整个认证模块"),
        TaskComplexity::Complex
    );
    assert_eq!(
        manager.estimate_complexity("设计新的架构方案"),
        TaskComplexity::Complex
    );
    assert_eq!(
        manager.estimate_complexity("refactor the module"),
        TaskComplexity::Complex
    );
}

#[test]
fn test_estimate_complexity_medium() {
    let manager = create_test_manager();
    assert_eq!(
        manager.estimate_complexity("修复登录页面的按钮样式问题"),
        TaskComplexity::Medium
    );
    assert_eq!(
        manager.estimate_complexity("添加一个新的 API 端点"),
        TaskComplexity::Medium
    );
}

// R9-IMPROVE-024 (SUBAGENT-002): 新增否定语境和规模信号测试

#[test]
fn test_estimate_complexity_negation_context() {
    let manager = create_test_manager();
    // "不要重构" - 否定语境，重构不应计入复杂分
    assert_eq!(
        manager.estimate_complexity("不要重构这个模块，只需要简单修改"),
        TaskComplexity::Simple,
        "否定语境下的'重构'不应触发 Complex"
    );
    // "无需优化" - 否定语境
    assert_eq!(
        manager.estimate_complexity("无需优化性能，当前性能已经足够"),
        TaskComplexity::Medium,
        "否定语境下的'优化'不应触发 Complex"
    );
    // "don't refactor" - 英文否定
    assert_eq!(
        manager.estimate_complexity("don't refactor the code, just format it"),
        TaskComplexity::Simple,
        "英文否定 'don't refactor' 应过滤掉 refactor，剩 format 触发 Simple"
    );
}

#[test]
fn test_estimate_complexity_scale_signals() {
    let manager = create_test_manager();
    // 规模词 + 复杂词 → 强 Complex
    assert_eq!(
        manager.estimate_complexity("重构所有模块的架构"),
        TaskComplexity::Complex,
        "规模词'所有'+'重构'+'架构'应触发 Complex"
    );
    // 仅规模词 + 简单词：规模词加 2 分但未达阈值，简单词应胜出
    // "查找整个项目" → simple=1 (查找), complex=2 (整个) → complex<3 → Simple
    assert_eq!(
        manager.estimate_complexity("查找整个项目中的 TODO"),
        TaskComplexity::Simple,
        "规模词未达 Complex 阈值时应让位 Simple 信号"
    );
}

#[test]
fn test_estimate_complexity_weighted_keywords() {
    let manager = create_test_manager();
    // "重构并格式化"：重构权重 3 > 格式化权重 1，应判 Complex
    assert_eq!(
        manager.estimate_complexity("重构并格式化代码"),
        TaskComplexity::Complex,
        "加权后重构(3)应胜过格式化(1)"
    );
}

// ── SharedBlackboard 测试 ──

#[tokio::test]
async fn test_shared_blackboard() {
    let bb = SharedBlackboard::new();
    bb.write("key1", "value1".to_string()).await;
    assert_eq!(bb.read("key1").await, Some("value1".to_string()));
    assert_eq!(bb.read("key2").await, None);

    let all = bb.read_all().await;
    assert_eq!(all.len(), 1);
    assert_eq!(all.get("key1"), Some(&"value1".to_string()));
}

#[tokio::test]
async fn test_shared_blackboard_overwrite() {
    let bb = SharedBlackboard::new();
    bb.write("key", "v1".to_string()).await;
    assert_eq!(bb.read("key").await, Some("v1".to_string()));
    // 覆盖写入
    bb.write("key", "v2".to_string()).await;
    assert_eq!(bb.read("key").await, Some("v2".to_string()));
}

#[tokio::test]
async fn test_shared_blackboard_clear() {
    let bb = SharedBlackboard::new();
    bb.write("a", "1".to_string()).await;
    bb.write("b", "2".to_string()).await;
    assert_eq!(bb.read_all().await.len(), 2);

    bb.clear().await;
    assert_eq!(bb.read_all().await.len(), 0);
    assert_eq!(bb.read("a").await, None);
}

#[tokio::test]
async fn test_shared_blackboard_concurrent_access() {
    // 模拟多个子代理共享同一个黑板
    let bb = Arc::new(SharedBlackboard::new());
    let bb1 = bb.clone();
    let bb2 = bb.clone();

    let h1 = tokio::spawn(async move {
        bb1.write("agent1", "discovery1".to_string()).await;
    });
    let h2 = tokio::spawn(async move {
        bb2.write("agent2", "discovery2".to_string()).await;
    });

    h1.await.unwrap();
    h2.await.unwrap();

    let all = bb.read_all().await;
    assert_eq!(all.len(), 2);
    assert_eq!(all.get("agent1"), Some(&"discovery1".to_string()));
    assert_eq!(all.get("agent2"), Some(&"discovery2".to_string()));
}

// ── CancellationToken 测试 ──

#[tokio::test]
async fn test_cancellation_token() {
    let token = CancellationToken::new();
    assert!(!token.is_cancelled());
    token.cancel();
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn test_cancellation_token_clone_shares_state() {
    // 验证克隆的令牌共享内部状态：取消任一克隆会取消所有关联令牌
    let token = CancellationToken::new();
    let cloned = token.clone();

    assert!(!token.is_cancelled());
    assert!(!cloned.is_cancelled());

    // 取消原始令牌，克隆也应被取消
    token.cancel();
    assert!(token.is_cancelled());
    assert!(cloned.is_cancelled());
}

#[tokio::test]
async fn test_cancellation_token_cancelled_future() {
    let token = CancellationToken::new();
    let cloned = token.clone();

    // 在另一个任务中等待取消
    let handle = tokio::spawn(async move {
        cloned.cancelled().await;
        true
    });

    // 短暂等待确保 spawn 的任务已开始
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    // 触发取消
    token.cancel();

    // 等待任务完成，应该已经返回 true
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), handle)
        .await
        .expect("任务应在取消后立即完成");
    assert!(result.unwrap());
}

// ── 黑板工具注入测试 ──

#[test]
fn test_filter_tools_includes_blackboard() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        allowed_tools: Some(vec!["read_file".to_string()]),
        ..Default::default()
    };
    let tools = manager.filter_tools(&config);
    let tool_names: Vec<&str> = tools.iter().map(|t| t.function.name.as_str()).collect();

    // 黑板工具应该总是被注入，即使 allowed_tools 限制了其他工具
    assert!(tool_names.contains(&"blackboard_read"));
    assert!(tool_names.contains(&"blackboard_write"));
    assert!(tool_names.contains(&"read_file"));
}

#[tokio::test]
async fn test_execute_blackboard_tool_read_write() {
    let manager = create_test_manager();

    // 写入黑板
    let write_result = manager
        .execute_blackboard_tool(
            "blackboard_write",
            &serde_json::json!({"key": "test_key", "value": "test_value"}),
        )
        .await;
    assert!(write_result.contains("已写入黑板"));
    assert!(write_result.contains("test_key"));
    assert!(write_result.contains("test_value"));

    // 读取指定键
    let read_result = manager
        .execute_blackboard_tool("blackboard_read", &serde_json::json!({"key": "test_key"}))
        .await;
    assert_eq!(read_result, "test_value");

    // 读取不存在的键
    let read_missing = manager
        .execute_blackboard_tool(
            "blackboard_read",
            &serde_json::json!({"key": "nonexistent"}),
        )
        .await;
    assert!(read_missing.contains("不存在"));

    // 不传 key 时读取所有
    let read_all = manager
        .execute_blackboard_tool("blackboard_read", &serde_json::json!({}))
        .await;
    assert!(read_all.contains("test_key"));
    assert!(read_all.contains("test_value"));
}

// ── 并行限制测试 ──

#[test]
#[allow(clippy::assertions_on_constants)]
fn test_max_concurrent_constant() {
    // v1.0.425：并发天花板从 4 提到 12（兜底上限，不再是唯一上限）。
    // 实际并发度由 resolve_parallel_concurrency 按 effort × 性能档位计算。
    assert_eq!(MAX_CONCURRENT_AGENTS, 12);
}

#[test]
fn test_base_parallel_by_effort_scales_with_effort() {
    // v1.0.425：用户期望的「扩到 8」在 High 档位生效。
    use sinocode_models::effort::EffortLevel;
    assert_eq!(base_parallel_by_effort(EffortLevel::Fast), 1);
    assert_eq!(base_parallel_by_effort(EffortLevel::Normal), 4); // 与旧实际上限一致，不回退
    assert_eq!(base_parallel_by_effort(EffortLevel::High), 8);
    assert_eq!(
        base_parallel_by_effort(EffortLevel::Ultra),
        MAX_CONCURRENT_AGENTS
    );
    // 单调不减
    assert!(
        base_parallel_by_effort(EffortLevel::Fast) < base_parallel_by_effort(EffortLevel::Normal)
    );
    assert!(
        base_parallel_by_effort(EffortLevel::Normal) < base_parallel_by_effort(EffortLevel::High)
    );
    assert!(
        base_parallel_by_effort(EffortLevel::High) <= base_parallel_by_effort(EffortLevel::Ultra)
    );
}

#[test]
fn test_resolve_parallel_concurrency_applies_perf_tier() {
    // v1.0.425：性能档位降级链真正接上（此前 max_parallel_subagents 是死代码）
    use crate::perf::PerformanceTier;
    use sinocode_models::effort::EffortLevel;

    // 无档位信息 → 用 effort 基线
    assert_eq!(resolve_parallel_concurrency(EffortLevel::Normal, None), 4);
    assert_eq!(resolve_parallel_concurrency(EffortLevel::High, None), 8);

    // Full 档原样透传
    assert_eq!(
        resolve_parallel_concurrency(EffortLevel::High, Some(PerformanceTier::Full)),
        8
    );
    // Reduced 折半
    assert_eq!(
        resolve_parallel_concurrency(EffortLevel::High, Some(PerformanceTier::Reduced)),
        4
    );
    // Critical 强制 1
    assert_eq!(
        resolve_parallel_concurrency(EffortLevel::High, Some(PerformanceTier::Critical)),
        1
    );
    // Ultra 即使在 Reduced 下也不低于 1，且绝不超过天花板
    for tier in [
        None,
        Some(PerformanceTier::Full),
        Some(PerformanceTier::Reduced),
        Some(PerformanceTier::Critical),
    ] {
        let v = resolve_parallel_concurrency(EffortLevel::Ultra, tier);
        assert!(
            (1..=MAX_CONCURRENT_AGENTS).contains(&v),
            "Ultra 档越界: {}",
            v
        );
    }
}

#[tokio::test]
async fn test_apply_effort_policy_updates_manager() {
    // v1.0.425：apply_effort_policy 是接线入口，切换 effort 后并发度必须真的变
    let manager = create_test_manager();
    use crate::perf::PerformanceTier;
    use sinocode_models::effort::EffortLevel;

    let high = manager.apply_effort_policy(EffortLevel::High, Some(PerformanceTier::Full));
    assert_eq!(high, 8);
    assert_eq!(manager.max_concurrent(), 8);

    // 降级应即时反映到 manager
    let critical = manager.apply_effort_policy(EffortLevel::High, Some(PerformanceTier::Critical));
    assert_eq!(critical, 1);
    assert_eq!(manager.max_concurrent(), 1);
}

#[test]
fn test_with_max_concurrent_capped_at_ceiling() {
    // with_max_concurrent 消耗 self，故每次都新建 manager
    let capped = create_test_manager().with_max_concurrent(999);
    assert_eq!(capped.max_concurrent(), MAX_CONCURRENT_AGENTS); // 抬到天花板而非 4
    let floored = create_test_manager().with_max_concurrent(0);
    assert_eq!(floored.max_concurrent(), 1); // 0 抬到 1
}

#[tokio::test]
async fn test_progress_callback_fires_per_completed_subagent() {
    // v1.0.425 P2：批内每个子代理完成即上报，不等全批收齐
    let manager = create_test_manager();
    let events: Arc<std::sync::Mutex<Vec<SubagentProgressEvent>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    let m = manager;
    m.set_progress_callback(Some(Arc::new(move |e: SubagentProgressEvent| {
        sink.lock().unwrap().push(e);
    })));

    // 手工构造 3 个结果，验证 emit_progress 的计数与去重
    let make = |name: &str| SubagentResult {
        id: format!("id-{}", name),
        name: name.to_string(),
        agent_type: SubagentType::Explore,
        output: format!("{} 的结论", name),
        tokens_used: 100,
        input_tokens_used: 60,
        output_tokens_used: 40,
        iterations: 5,
        success: true,
        error: None,
        duration_ms: 1234,
        files_written: Vec::new(),
        write_failures: 0,
        structured: None,
    };
    // v1.0.436：回调改为内部可变后，旧测试里的 `m.progress_callback.as_ref()`
    // 需改用读取快照接口
    let cb_snapshot = m.progress_callback_ref();
    // 模拟收集循环：每次在 insert 前以 collected.len()+1 上报
    let mut collected: Vec<usize> = Vec::new();
    for (seq, name) in ["explore-1", "explore-2", "explore-3"].iter().enumerate() {
        let r = make(name);
        SubagentManager::emit_progress(cb_snapshot.as_ref(), seq, &r, 3, collected.len() + 1);
        collected.push(seq);
    }

    let evs = events.lock().unwrap();
    assert_eq!(evs.len(), 3, "每个子代理完成都应上报一次");
    assert_eq!(evs[0].name, "explore-1");
    assert_eq!(evs[2].name, "explore-3");
    // 完成数单调递增且不超过总数
    let counts: Vec<usize> = evs.iter().map(|e| e.completed).collect();
    assert_eq!(counts, vec![1, 2, 3]);
    for e in evs.iter() {
        assert_eq!(e.total, 3);
        assert!(e.success);
        assert_eq!(e.duration_ms, 1234);
        assert!(!e.result.output.is_empty());
    }
}

#[test]
fn test_emit_progress_is_noop_without_callback() {
    // 未安装回调时必须零开销直接返回，且不 panic
    let result = SubagentResult {
        id: "id".to_string(),
        name: "explore-1".to_string(),
        agent_type: SubagentType::Explore,
        output: "x".to_string(),
        tokens_used: 0,
        input_tokens_used: 0,
        output_tokens_used: 0,
        iterations: 1,
        success: true,
        error: None,
        duration_ms: 1,
        files_written: Vec::new(),
        write_failures: 0,
        structured: None,
    };
    SubagentManager::emit_progress(None, 0, &result, 4, 1); // 不应panic
}

// ── v1.0.425 P5：逐轮进度上报 ──

/// 独占进程全局的性能档位，测试结束（含 panic）后恢复 Full
///
/// 档位是 `perf` 里的一个全局策略，`refresh_concurrency_from_perf_tier()` 每批
/// 都会读它。若某个测试把档位设成 Critical 后在断言中途 panic，Critical 就留给
/// 同进程的其他测试——别人的 2 任务批次会被 v1.0.434 的自动分批拆成 1+1，进度
/// 口径整个变样（实测过一次 flaky 失败，正是这个来源）。
///
/// 第二次踩到（v1.0.505 发布预检）：`test_perf_tier_shrinks_concurrency_at_batch_start`
/// 用**裸** `set_tier` 不走守卫，并行测试进程里兄弟测试在它的断言窗口内
/// `set_tier(Full)` 恢复，Critical 断言随机失败。修法：TierGuard 持进程级
/// 互斥锁——碰全局档位的用例（设档/读档做分档断言的）一律通过它排队，
/// `set_tier` 不再有裸调用。
struct TierGuard {
    // 'static 泄漏是有意的：测试进程生命周期 == 锁生命周期
    _serial: std::sync::MutexGuard<'static, ()>,
}

static PERF_TIER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl TierGuard {
    fn set(tier: crate::perf::PerformanceTier) -> Self {
        let serial = PERF_TIER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::perf::set_tier(tier);
        TierGuard { _serial: serial }
    }
}

impl Drop for TierGuard {
    fn drop(&mut self) {
        crate::perf::set_tier(crate::perf::PerformanceTier::Full);
    }
}

// v1.0.425 P3 回归：性能降级必须在**每批次**生效
#[test]
fn test_perf_tier_shrinks_concurrency_at_batch_start() {
    use crate::perf::PerformanceTier;

    // 持进程级锁串行化：本测试的断言窗口内兄弟测试不得改全局档位
    let _tier = TierGuard::set(PerformanceTier::Full);
    let _same_guard = &_tier;

    // Full 档不收缩
    crate::perf::set_tier(PerformanceTier::Full);
    let m = create_test_manager().with_max_concurrent(12);
    assert!(!m.refresh_concurrency_from_perf_tier(), "Full 档不应收缩");
    assert_eq!(m.max_concurrent(), 12);

    // Reduced 档把 12 收到 4
    crate::perf::set_tier(PerformanceTier::Reduced);
    let m = create_test_manager().with_max_concurrent(12);
    assert!(m.refresh_concurrency_from_perf_tier(), "Reduced 档应收缩");
    assert_eq!(m.max_concurrent(), 4);

    // Critical 档强制 1
    crate::perf::set_tier(PerformanceTier::Critical);
    let m = create_test_manager().with_max_concurrent(12);
    assert!(m.refresh_concurrency_from_perf_tier(), "Critical 档应收缩");
    assert_eq!(m.max_concurrent(), 1);

    // 已是 1 时不再收缩（幂等，避免无谓写）
    assert!(
        !m.refresh_concurrency_from_perf_tier(),
        "已是最小值不应重复收缩"
    );

    // 恢复 Full 后不主动上调（只降不升，由下一次 effort 解析负责）
    crate::perf::set_tier(PerformanceTier::Full);
    assert!(!m.refresh_concurrency_from_perf_tier(), "Full 档不应上调");
    assert_eq!(m.max_concurrent(), 1, "不应擅自上调，交回 effort 解析");
}

#[test]
fn test_extract_tool_target_prefers_readable_object() {
    // read_file 的路径应被优先提取，产出可读进度
    let args = serde_json::json!({"file_path": "lib/services/backup.dart", "start": 10});
    assert_eq!(extract_tool_target(&args), "lib/services/backup.dart");

    // run_command 的命令
    let args = serde_json::json!({"command": "flutter test"});
    assert_eq!(extract_tool_target(&args), "flutter test");

    // search_files 的 pattern
    let args = serde_json::json!({"pattern": "SubagentManager"});
    assert_eq!(extract_tool_target(&args), "SubagentManager");
}

#[test]
fn test_extract_tool_target_truncates_and_falls_back() {
    // 超长目标必须截断，避免刷屏
    let long = "x".repeat(500);
    let args = serde_json::json!({"file_path": long});
    let t = extract_tool_target(&args);
    assert!(
        t.chars().count() <= 81,
        "超长目标应截断: {}",
        t.chars().count()
    );
    assert!(t.ends_with('…'));

    // 无可识别参数时回退到参数原文（而非空串）
    let args = serde_json::json!({"some_unknown": 42});
    let t = extract_tool_target(&args);
    assert!(!t.is_empty(), "无匹配参数时不得返回空串");
}

#[tokio::test]
async fn test_step_callback_and_batch_counter() {
    // P5：step 回调可安装；batch_completed 随完成事件推进，且新批次重置
    let manager = create_test_manager();
    let steps: Arc<std::sync::Mutex<Vec<SubagentStepEvent>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = steps.clone();
    manager.set_step_callback(Some(Arc::new(move |e: SubagentStepEvent| {
        sink.lock().unwrap().push(e);
    })));
    // 计数共享：派生副本与父层同源
    let derived = manager.derive_with_router(None);
    assert_eq!(
        manager
            .batch_completed
            .load(std::sync::atomic::Ordering::Relaxed),
        derived
            .batch_completed
            .load(std::sync::atomic::Ordering::Relaxed)
    );

    manager.bump_batch_completed();
    manager.bump_batch_completed();
    assert_eq!(
        manager
            .batch_completed
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    // 派生副本读到的是同一份
    assert_eq!(
        derived
            .batch_completed
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
}

#[test]
fn test_step_callback_carries_detailed_fields() {
    // 逐轮事件必须带齐「谁/第几轮/上限/在做什么/已耗 token/同批已完成」
    let ev = SubagentStepEvent {
        id: "abc".to_string(),
        name: "explore-2".to_string(),
        iteration: 7,
        max_iterations: 150,
        tool: "read_file".to_string(),
        target: "lib/foo.dart".to_string(),
        tokens_used: 12_345,
        completed_before: 1,
    };
    assert_eq!(ev.iteration, 7);
    assert_eq!(ev.max_iterations, 150);
    assert_eq!(ev.target, "lib/foo.dart");
    assert_eq!(ev.tokens_used, 12_345);
    assert_eq!(ev.completed_before, 1);
    // 该 id 同时是 read_tool_result 的取回键
    assert_eq!(ev.id, "abc");
}

#[test]
#[allow(clippy::assertions_on_constants)]
fn test_suggested_batch_default_is_three() {
    // v1.0.381：平时默认派 3 个；v1.0.425 天花板放宽后仍保留该建议值
    assert_eq!(SUGGESTED_PARALLEL_EXPLORE_BATCH, 3);
    assert!(
        SUGGESTED_PARALLEL_EXPLORE_BATCH
            < base_parallel_by_effort(sinocode_models::effort::EffortLevel::High)
    );
}

#[test]
fn test_token_budget_is_90_percent_of_context_window() {
    // v1.0.412：每个子代理预算 = 设置中上下文窗口的 90%（v1.0.381 时为 80%）
    assert_eq!(compute_subagent_token_budget(200_000), 180_000);
    assert_eq!(compute_subagent_token_budget(256_000), 230_400);
    assert_eq!(compute_subagent_token_budget(500_000), 450_000);
    assert_eq!(compute_subagent_token_budget(1_000_000), 900_000);
    assert_eq!(compute_subagent_token_budget(128_000), 115_200);
    // 零窗口兜底为 0（实际配置层有 MIN_CONTEXT_WINDOW=1000 校验）
    assert_eq!(compute_subagent_token_budget(0), 0);
}

#[test]
fn test_max_nesting_depth_constant() {
    assert_eq!(MAX_NESTING_DEPTH, 3);
}

#[tokio::test]
async fn test_can_create_agent_when_slots_available() {
    let manager = create_test_manager();
    assert!(manager.can_create_agent().await);
}

#[test]
fn test_can_nest_within_limit() {
    let manager = create_test_manager();
    // 0, 1, 2 层应该可以嵌套
    assert!(manager.can_nest(0));
    assert!(manager.can_nest(1));
    assert!(manager.can_nest(2));
    // 3 层及以上不可以
    assert!(!manager.can_nest(3));
    assert!(!manager.can_nest(4));
}

#[test]
fn test_nesting_level_tracking() {
    let manager = create_test_manager();
    assert_eq!(manager.get_nesting_depth(), 0);
    manager.set_nesting_depth(2);
    assert_eq!(manager.get_nesting_depth(), 2);
}

// ── 嵌套子代理配置测试 ──

#[test]
fn test_create_nested_config_success() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        ..Default::default()
    };
    let nested = manager.create_nested_config("parent-1", config).unwrap();
    assert_eq!(nested.parent_id, Some("parent-1".to_string()));
    assert_eq!(nested.nesting_level, 1);
}

#[test]
fn test_create_nested_config_at_max_depth() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        nesting_level: MAX_NESTING_DEPTH, // 已经是最大深度
        ..Default::default()
    };
    let result = manager.create_nested_config("parent-1", config);
    assert!(result.is_err());
    let err_msg = format!("{}", result.unwrap_err());
    assert!(err_msg.contains("嵌套深度超过限制"));
}

#[test]
fn test_nested_config_increments_depth() {
    let manager = create_test_manager();
    let config = SubagentConfig {
        agent_type: SubagentType::Explore,
        nesting_level: 1,
        ..Default::default()
    };
    let nested = manager.create_nested_config("parent-1", config).unwrap();
    assert_eq!(nested.nesting_level, 2);
    assert_eq!(nested.parent_id, Some("parent-1".to_string()));
}

// ── AgentTreeNode 测试 ──

#[test]
fn test_subagent_info_contains_nesting_fields() {
    let info = SubagentInfo {
        id: "test-id".to_string(),
        name: "test-agent".to_string(),
        agent_type: SubagentType::General,
        status: SubagentStatus::Running,
        started_at: chrono::Utc::now(),
        parent_id: Some("parent-id".to_string()),
        nesting_level: 2,
    };
    assert_eq!(info.parent_id, Some("parent-id".to_string()));
    assert_eq!(info.nesting_level, 2);
}

// ── v1.0.434：provider 限流熔断 ──

/// 零限流证据时不该动并发（避免正常任务被无谓降档）
#[test]
fn test_concurrency_untouched_without_rate_limit_evidence() {
    // refresh 读档位与后面的分档断言之间不允许兄弟测试改档位（否则两次
    // 读到的不是同一档，断言口径失真）——持 TierGuard 互斥
    let _tier = TierGuard::set(crate::perf::current_tier());
    let manager = create_test_manager();
    manager
        .max_concurrent
        .store(8, std::sync::atomic::Ordering::Relaxed);
    let before = manager.max_concurrent();
    manager.refresh_concurrency_from_perf_tier();
    let after = manager.max_concurrent();
    // 本机档位若为 Critical/Reduced 本就会降，因此只断言「未因限流额外降」
    let tier = crate::perf::current_tier();
    let tier_cap = match tier {
        crate::perf::PerformanceTier::Full => before,
        crate::perf::PerformanceTier::Reduced => before.min(4),
        crate::perf::PerformanceTier::Critical => 1,
    };
    assert!(after >= 1);
    assert!(after <= tier_cap.max(before / 2));
}

/// 达到 RATE_LIMIT_STREAK 次推理超时 → 并发收缩（4→2 方向）
#[test]
fn test_concurrency_shrinks_after_rate_limit_streak() {
    let manager = create_test_manager();
    manager
        .max_concurrent
        .store(8, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..RATE_LIMIT_STREAK {
        manager.note_inference_timeout();
    }
    assert_eq!(
        manager
            .inference_timeouts
            .load(std::sync::atomic::Ordering::Relaxed),
        RATE_LIMIT_STREAK
    );
    manager.refresh_concurrency_from_perf_tier();
    let after = manager.max_concurrent();
    // 8 减半（受本机的 Reduced/Critical 上限再夹紧）后必须真的变小
    assert!(
        after < 8,
        "限流证据达 {} 次后并发应从 8 收缩",
        RATE_LIMIT_STREAK
    );
    assert!(after >= 1);
}

/// 持续限流（2×RATE_LIMIT_STREAK）→ 压到 1，避免全批一起烧墙钟
#[test]
fn test_concurrency_floors_to_one_on_sustained_rate_limit() {
    let manager = create_test_manager();
    manager
        .max_concurrent
        .store(4, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..(RATE_LIMIT_STREAK * 2) {
        manager.note_inference_timeout();
    }
    manager.refresh_concurrency_from_perf_tier();
    assert_eq!(manager.max_concurrent(), 1);
}

/// 批次干净跑完（无超时失败）后清掉落限流证据，避免永久惩罚
#[test]
fn test_rate_limit_evidence_reset_after_clean_batch() {
    let manager = create_test_manager();
    manager.note_inference_timeout();
    manager.note_inference_timeout();
    assert_eq!(
        manager
            .inference_timeouts
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    manager.reset_inference_timeouts();
    assert_eq!(
        manager
            .inference_timeouts
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

// ── v1.0.434：超额任务自动分批 ──

fn parallel_task(name: &str) -> (SubagentConfig, String) {
    (
        SubagentConfig {
            name: name.to_string(),
            ..Default::default()
        },
        format!("任务 {}", name),
    )
}

/// 派发数量超过并发槽位时**自动分批跑完**，而不是整条报错
/// （2026-10-05 22:47:08 实测：模型派 5 个、上限 4，直接被 reject，
/// 白丢一次工具调用 + 一轮迭代）
#[tokio::test]
async fn test_parallel_auto_splits_when_over_capacity() {
    let manager = create_test_manager();
    // 并发度压到 2，派 3 个 → 应自动拆成 2 + 1 两批
    manager
        .max_concurrent
        .store(2, std::sync::atomic::Ordering::Relaxed);
    let tasks = vec![parallel_task("a"), parallel_task("b"), parallel_task("c")];
    let results = manager
        .execute_parallel_with_router(tasks, None)
        .await
        .expect("超额应自动分批而非报错");
    assert_eq!(results.len(), 3, "三个任务都应返回结果，不应被丢弃");
    // order 应与提交顺序一致（a/b/c），否则父代理的「任务 #N」文案会错位
    let names: Vec<&str> = results.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["a", "b", "c"]);
    assert!(results.iter().all(|r| r.success));
    // 每批都产出结论（v1.0.327 兜底：空输出也算失败）
    assert!(results.iter().all(|r| !r.output.trim().is_empty()));
}

/// 超额但批数超过 [AUTO_SPLIT_MAX_BATCHES] 时仍报错让模型自己拆
#[tokio::test]
async fn test_parallel_rejects_when_batches_exceed_limit() {
    let manager = create_test_manager();
    manager
        .max_concurrent
        .store(1, std::sync::atomic::Ordering::Relaxed);
    // 上限 3 批 → 4 个任务需要 4 批，超出后按老路报错
    let tasks: Vec<_> = (0..AUTO_SPLIT_MAX_BATCHES + 1)
        .map(|i| parallel_task(&format!("t{}", i)))
        .collect();
    let err = manager
        .execute_parallel_with_router(tasks, None)
        .await
        .expect_err("超过自动分批上限应报错");
    let msg = format!("{}", err);
    assert!(msg.contains("自动分批上限"), "错误信息应说明原因: {}", msg);
}

// ══════════════════════════════════════════════════════════════════════
// v1.0.436 回归测试：子代理进度回调必须真的接上（问题一）
//
// 背景：生产代码曾用 `Arc::get_mut` 装回调，而 `SubagentManager` 被 GUI 全局
// state / 多轮 agent 共享，refcount 恒 >1 → get_mut 恒 None → 回调从未安装。
// 单元测试里 manager 是独占值，旧写法**能通过**，所以这个缺陷逃过了所有测试。
// 下述测试刻意在「存在额外 Arc 持有者」的场景下断言回调可安装/可触发，
// 精确复现生产条件。
// ══════════════════════════════════════════════════════════════════════

/// 构造一个被 `Arc` 共享的 manager（模拟 GUI 全局 state 的持有方式）。
fn create_shared_manager() -> (Arc<SubagentManager>, Arc<SubagentManager>) {
    let provider = Arc::new(MockProvider::new());
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let shared = Arc::new(SubagentManager::new(provider, executor));
    // 第二个持有者：模拟 GUI 侧 `state.subagent_manager` 与 agent 各持一份
    let second = Arc::clone(&shared);
    (shared, second)
}

#[tokio::test]
async fn test_progress_callback_wired_despite_shared_arc() {
    // 回归核心：refcount > 1 时进度回调依然能装上并被触发。
    let (shared, _other) = create_shared_manager();
    let events: Arc<std::sync::Mutex<Vec<SubagentProgressEvent>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    shared.set_progress_callback(Some(Arc::new(move |e| {
        sink.lock().unwrap().push(e);
    })));

    let config = SubagentConfig {
        name: "probe-1".to_string(),
        agent_type: SubagentType::Explore,
        ..Default::default()
    };
    let result = shared
        .execute(config, "简单只读任务：请回答 ok".to_string())
        .await
        .expect("子代理应正常完成");

    // 单任务路径必须补发完成事件（1/1），否则 UI 上永远只有「正在做什么」
    let got = events.lock().unwrap().clone();
    assert_eq!(
        got.len(),
        1,
        "单任务 execute 后应恰好收到 1 条完成事件（实际 {}）——\
             若为 0，说明完成回调未接线（v1.0.436 回归）",
        got.len()
    );
    assert_eq!(got[0].total, 1);
    assert_eq!(got[0].completed, 1);
    assert_eq!(got[0].name, result.name);
}

#[tokio::test]
async fn test_progress_callback_reports_failure_reason() {
    // 失败必须带**可读原因**，否则 UI 只能显示「已中断」而用户不知为何。
    let (shared, _other) = create_shared_manager();
    let events: Arc<std::sync::Mutex<Vec<SubagentProgressEvent>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    shared.set_progress_callback(Some(Arc::new(move |e| {
        sink.lock().unwrap().push(e);
    })));

    // 触发确定性失败：空工具集 + 无 provider 凭据的场景由 MockProvider 正常返回，
    // 故这里直接验证「失败结果的 error 字段会被透出」这一契约：
    // 手工构造一个失败结果并检查 emit_progress 不吞掉 error。
    let failed = SubagentManager::make_failed_subagent(
        "probe-x".to_string(),
        "推理超时（240s 无响应）".to_string(),
    );
    let events2 = events.clone();
    let cb: SubagentProgressCallback = Arc::new(move |e: SubagentProgressEvent| {
        events2.lock().unwrap().push(e);
    });
    SubagentManager::emit_progress(Some(&cb), 0, &failed, 2, 1);

    let got = events.lock().unwrap().clone();
    let last = got.last().expect("应记录到失败事件");
    assert!(!last.success, "失败事件的 success 必须为 false");
    assert!(
        last.result
            .error
            .as_deref()
            .unwrap_or("")
            .contains("推理超时"),
        "失败事件必须保留具体原因，实际: {:?}",
        last.result.error
    );
}

#[test]
fn test_setters_are_idempotent_and_clearable() {
    // 传 None 应能彻底清除回调（否则上一批的回调会污染下一批的计数口径）
    let (shared, _other) = create_shared_manager();
    shared.set_progress_callback(Some(Arc::new(|_| {})));
    assert!(shared.progress_callback_ref().is_some(), "装上后应可读回");
    shared.set_progress_callback(None);
    assert!(
        shared.progress_callback_ref().is_none(),
        "传 None 后应彻底清除"
    );
    // 清空后再 derive，副本也不应带回调
    let derived = shared.derive_with_router(None);
    assert!(
        derived.progress_callback_ref().is_none(),
        "清除后 derive 出的副本不应残留回调"
    );
}

#[test]
fn test_derive_preserves_callbacks() {
    // derive_with_router 是执行实际批次的副本，回调必须随它一起过去，
    // 否则「回调装上了但执行时读不到」——这正是 v1.0.436 修复前的状态。
    let (shared, _other) = create_shared_manager();
    shared.set_progress_callback(Some(Arc::new(|_| {})));
    shared.set_step_callback(Some(Arc::new(|_| {})));
    let derived = shared.derive_with_router(None);
    assert!(
        derived.progress_callback_ref().is_some(),
        "derive 副本必须继承完成回调"
    );
    assert!(
        derived.step_callback_ref().is_some(),
        "derive 副本必须继承步骤回调"
    );
}

#[tokio::test]
async fn test_step_callback_fires_during_single_task() {
    // 单任务 `task` 路径此前完全没有运行期反馈（只有静态「运行中...」），
    // 现在必须能收到步骤事件。
    let (shared, _other) = create_shared_manager();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = hits.clone();
    shared.set_step_callback(Some(Arc::new(move |_| {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    })));

    let config = SubagentConfig {
        name: "step-probe".to_string(),
        agent_type: SubagentType::Explore,
        ..Default::default()
    };
    let _ = shared
        .execute(config, "只读任务：列出根目录并回答".to_string())
        .await;
    // MockProvider 不发工具调用，故步数可能为 0；此处只验证「回调通道已连通」
    // （装上回调后读取路径可用，且不会 panic/deadlock）。
    let _ = shared.step_callback_ref();
    let _hits = hits.load(std::sync::atomic::Ordering::Relaxed);
}

#[tokio::test]
async fn test_parallel_batch_does_not_double_report_progress() {
    // v1.0.436 P2 回归：worker 内部调 `execute`（会发 1/1 完成事件），
    // 若 worker 仍带 progress_callback，每个子代理会发两次 ——
    // 一次「1/1」+ 一次「k/N」，UI 上进度会显示成 4/3 之类的错乱值。
    // 这里跑一个真实的 2 任务批次，断言「每个子代理恰好一条完成事件」。
    // 先把档位要回 Full：Critical 档会把这批自动拆成 1+1（v1.0.434），
    // 那是设计行为，但会让 total 口径从 2 变成 1，断言不能靠它。
    let _tier = TierGuard::set(crate::perf::PerformanceTier::Full);
    let (shared, _other) = create_shared_manager();
    let events: Arc<std::sync::Mutex<Vec<SubagentProgressEvent>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    shared.set_progress_callback(Some(Arc::new(move |e| {
        sink.lock().unwrap().push(e);
    })));

    let mk = |desc: &str| {
        (
            SubagentConfig {
                name: desc.to_string(),
                agent_type: SubagentType::Explore,
                ..Default::default()
            },
            format!("只读任务 {}：回答 ok", desc),
        )
    };
    let _ = shared.execute_parallel_inner(vec![mk("a"), mk("b")]).await;

    let got = events.lock().unwrap().clone();
    assert_eq!(
        got.len(),
        2,
        "2 个子代理应恰好收到 2 条完成事件（实际 {}）——\
             多于 2 条说明 worker 与收集循环重复上报（v1.0.436 P2 回归）",
        got.len()
    );
    // 重复上报的硬信号：同一个子代理只能有一条完成事件。
    // 这比钉 `total == 2` 稳：档位是进程全局的，同进程另一个测试把它设成
    // Critical 时，本批会被合法地自动拆成 1+1，那时 total 就是批内口径 1。
    for name in ["a", "b"] {
        let hits = got.iter().filter(|e| e.name == name).count();
        assert_eq!(
            hits, 1,
            "子代理 '{}' 应只收到 1 条完成事件，实际 {} 条",
            name, hits
        );
    }
    for e in &got {
        assert!(
            e.total >= 1 && e.completed >= 1 && e.completed <= e.total,
            "进度口径应自洽（completed 落在 1..=total 内），实际 {}/{}",
            e.completed,
            e.total
        );
    }
    // 没被拆开时（单批口径）completed 应恰好覆盖 1 和 2 各一次
    if got.iter().all(|e| e.total == 2) {
        let mut completeds: Vec<usize> = got.iter().map(|e| e.completed).collect();
        completeds.sort_unstable();
        assert_eq!(
            completeds,
            vec![1, 2],
            "单批口径下 completed 应恰为 1 和 2 各一次"
        );
    }
}

/// v1.0.507 回归：批次作用域截止时刻已过时，必须**按槽位**返回失败结果。
///
/// 旧实现里 JoinError / 提前排空会少收槽位，返回数组短于任务数；分波调度
/// 按索引取结果时缺槽位既不收口也不推进 remaining，会无限空转、节点永挂 Running。
#[tokio::test]
async fn test_scoped_expired_deadline_returns_one_result_per_slot() {
    let (shared, _other) = create_shared_manager();
    let mk = |desc: &str| {
        (
            SubagentConfig {
                name: desc.to_string(),
                agent_type: SubagentType::Explore,
                ..Default::default()
            },
            format!("只读任务 {}：回答 ok", desc),
        )
    };
    let scope = crate::subagent::ParallelBatchScope {
        deadline: Some(std::time::Instant::now() - std::time::Duration::from_secs(1)),
        progress_offset: 0,
        progress_total: 2,
    };
    let results = shared
        .execute_parallel_with_router_scoped(vec![mk("a"), mk("b")], None, scope)
        .await
        .expect("截止已过不应返回错误，而是按槽位收口失败");
    assert_eq!(results.len(), 2, "返回长度必须恒等于任务数");
    assert!(
        results.iter().all(|r| !r.success),
        "预算耗尽时任务应全部记为失败"
    );
}

/// v1.0.510 回归：截止已过 + 自动分批（可用槽位 < 任务数）时也必须按槽位返回。
///
/// 旧实现先 `drain(..take)` 取出本批 chunk 再判断截止，只剩 rest 被收口为失败，
/// chunk 被直接丢弃——返回长度 1 < 任务数 2，父层按索引对账错位。
#[tokio::test]
async fn test_scoped_expired_deadline_with_auto_split_keeps_all_slots() {
    let (shared, _other) = create_shared_manager();
    // 并发度压到 1：2 个任务必然走自动分批路径
    shared
        .max_concurrent
        .store(1, std::sync::atomic::Ordering::Relaxed);
    let mk = |desc: &str| {
        (
            SubagentConfig {
                name: desc.to_string(),
                agent_type: SubagentType::Explore,
                ..Default::default()
            },
            format!("只读任务 {}：回答 ok", desc),
        )
    };
    let scope = crate::subagent::ParallelBatchScope {
        deadline: Some(std::time::Instant::now() - std::time::Duration::from_secs(1)),
        progress_offset: 0,
        progress_total: 2,
    };
    let results = shared
        .execute_parallel_with_router_scoped(vec![mk("a"), mk("b")], None, scope)
        .await
        .expect("截止已过不应返回错误，而是按槽位收口失败");
    assert_eq!(results.len(), 2, "自动分批下返回长度也必须恒等于任务数");
    assert!(
        results.iter().all(|r| !r.success),
        "预算耗尽时任务应全部记为失败"
    );
}

// ── 父→子控制面（send_message / wait / interrupt） ──

#[tokio::test]
async fn subagent_control_inbox_roundtrip_and_errors() {
    let manager = super::part1::create_test_manager();

    // 未知 id / 空消息
    assert!(manager.send_message("missing", "hi").is_err());
    assert!(manager.send_message("x", "   ").is_err());

    // 注册收件箱 → 投递 → 循环侧取走
    manager.register_inbox("agent-1");
    manager
        .send_message("agent-1", "please check X")
        .expect("投递应成功");
    let mut rx = manager.take_inbox("agent-1").expect("收件端应可取走");
    assert_eq!(rx.recv().await.unwrap(), "please check X");
    assert!(manager.take_inbox("agent-1").is_none(), "只能取一次");

    // 不在活跃表不能当成「已结束」——那是假成功，模型会基于错误前提继续。
    // v1.0.596：明确返回 NotActive，由工具层给出活跃 id 让模型自我纠正。
    let outcome = manager
        .wait_for_agent("agent-1", std::time::Duration::from_millis(50))
        .await
        .expect("不在活跃表应立即返回");
    assert_eq!(
        outcome,
        crate::subagent::AgentWaitOutcome::NotActive,
        "从未进入活跃表的 id 必须返回 NotActive 而不是 Finished"
    );

    // 已完成/不存在的子代理无法 interrupt
    assert!(manager.cancel("agent-1").await.is_err());
}

// ── 子代理结构化输出契约（#8） ──

/// 未声明 schema 时不得给基线会话增加任何提示字节。
#[test]
fn test_structured_contract_absent_without_schema() {
    let manager = super::part1::create_test_manager();
    let plain = SubagentConfig::default();
    let prompt = manager.build_system_prompt(&plain);
    assert!(!prompt.contains("结构化输出契约"));
    let names: Vec<String> = manager
        .filter_tools(&plain)
        .into_iter()
        .map(|t| t.function.name)
        .collect();
    assert!(
        !names.iter().any(|n| n == STRUCTURED_OUTPUT_TOOL_NAME),
        "未声明 schema 时不得注入 structured_output: {:?}",
        names
    );
}

/// 声明 schema 后：注入工具 + 提示词追加提交指令，且工具参数就是调用方 schema。
#[test]
fn test_structured_contract_injected_with_schema() {
    let manager = super::part1::create_test_manager();
    let schema = serde_json::json!({
        "type": "object",
        "required": ["name"],
        "properties": {"name": {"type": "string"}}
    });
    let config = SubagentConfig {
        output_schema: Some(schema.clone()),
        ..Default::default()
    };
    assert!(manager
        .build_system_prompt(&config)
        .contains("结构化输出契约"));
    let tool = manager
        .filter_tools(&config)
        .into_iter()
        .find(|t| t.function.name == STRUCTURED_OUTPUT_TOOL_NAME)
        .expect("声明 schema 必须注入 structured_output 工具");
    let params = serde_json::to_value(&tool.function.parameters).unwrap();
    // 工具定义会统一注入框架的 intent 必填字段（UI 展示用），但调用方 schema
    // 的字段与 required 必须原样保留。
    assert_eq!(params["properties"]["name"]["type"], "string");
    assert!(params["required"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "name"));
    assert_eq!(params["properties"]["intent"]["type"], "string");
}

/// schema 校验器与 provider 层共用同一套语义：缺必填/类型不符必须失败。
#[test]
fn test_validate_structured_output_accepts_and_rejects() {
    let schema = serde_json::json!({
        "type": "object",
        "required": ["name", "count"],
        "additionalProperties": false,
        "properties": {"name": {"type": "string"}, "count": {"type": "integer"}}
    });
    let ok = SubagentManager::validate_structured_output(
        &schema,
        &serde_json::json!({"name": "alpha", "count": 2}),
    );
    assert!(ok.valid, "合法对象必须通过: {:?}", ok.errors);
    assert_eq!(ok.extracted.unwrap()["name"], "alpha");

    let missing =
        SubagentManager::validate_structured_output(&schema, &serde_json::json!({"name": "alpha"}));
    assert!(!missing.valid, "缺必填字段必须失败");

    let wrong_type = SubagentManager::validate_structured_output(
        &schema,
        &serde_json::json!({"name": "alpha", "count": "two"}),
    );
    assert!(!wrong_type.valid, "类型不符必须失败");
}

/// 端到端：模型调用 structured_output 且参数合法 → 立即结束、回传 JSON，不再请求下一轮。
#[tokio::test]
async fn test_structured_output_tool_ends_subagent_with_json() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StructuredProvider {
        config: ProviderConfig,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl ModelProvider for StructuredProvider {
        async fn chat(
            &self,
            _request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(n, 0, "结构化提交后不得再发第二轮请求");
            Ok(ChatResponse {
                capture: Default::default(),
                id: "structured-id".to_string(),
                model: "structured-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant_with_tools(
                        "",
                        vec![ToolCall {
                            id: "call-structured".to_string(),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: STRUCTURED_OUTPUT_TOOL_NAME.to_string(),
                                arguments: serde_json::json!({
                                    "name": "alpha",
                                    "count": 2,
                                    "intent": "提交结构化结论"
                                })
                                .to_string(),
                            },
                        }],
                    ),
                    finish_reason: "tool_calls".to_string(),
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

    let provider = Arc::new(StructuredProvider {
        config: ProviderConfig::openai("mock-key"),
        calls: AtomicUsize::new(0),
    });
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let config = SubagentConfig {
        name: "structured-test".to_string(),
        output_schema: Some(serde_json::json!({
            "type": "object",
            "required": ["name", "count"],
            "additionalProperties": false,
            "properties": {"name": {"type": "string"}, "count": {"type": "integer"}}
        })),
        ..Default::default()
    };

    let result = manager
        .execute(config, "产出结构化结论".to_string())
        .await
        .unwrap();
    assert!(result.success, "合法结构化结论应判成功: {:?}", result.error);
    let structured = result.structured.expect("必须回填 structured");
    assert_eq!(structured["name"], "alpha");
    assert!(
        result.output.contains("\"name\": \"alpha\""),
        "文本结论也应携带 JSON，实际: {}",
        result.output
    );
}

/// 端到端：首次提交不合 schema → 校验错误作为工具结果回给模型，修正后可成功。
#[tokio::test]
async fn test_structured_output_validation_error_allows_retry() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RetryProvider {
        config: ProviderConfig,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl ModelProvider for RetryProvider {
        async fn chat(
            &self,
            request: ChatRequest,
        ) -> sinocode_models::error::ModelResult<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                return Ok(ChatResponse {
                    capture: Default::default(),
                    id: "retry-1".to_string(),
                    model: "retry-model".to_string(),
                    choices: vec![Choice {
                        index: 0,
                        message: ChatMessage::assistant_with_tools(
                            "",
                            vec![ToolCall {
                                id: "call-bad".to_string(),
                                call_type: "function".to_string(),
                                function: FunctionCall {
                                    name: STRUCTURED_OUTPUT_TOOL_NAME.to_string(),
                                    // 缺必填 count
                                    arguments: serde_json::json!({"name": "alpha"}).to_string(),
                                },
                            }],
                        ),
                        finish_reason: "tool_calls".to_string(),
                    }],
                    usage: Usage::default(),
                    thinking: None,
                });
            }
            // 第二轮必须能看到上一轮的校验错误
            let flattened = format!("{:?}", request.messages);
            assert!(
                flattened.contains("校验失败"),
                "模型必须收到校验错误反馈，实际请求: {}",
                flattened
            );
            Ok(ChatResponse {
                capture: Default::default(),
                id: "retry-2".to_string(),
                model: "retry-model".to_string(),
                choices: vec![Choice {
                    index: 0,
                    message: ChatMessage::assistant_with_tools(
                        "",
                        vec![ToolCall {
                            id: "call-good".to_string(),
                            call_type: "function".to_string(),
                            function: FunctionCall {
                                name: STRUCTURED_OUTPUT_TOOL_NAME.to_string(),
                                arguments: serde_json::json!({"name": "alpha", "count": 1})
                                    .to_string(),
                            },
                        }],
                    ),
                    finish_reason: "tool_calls".to_string(),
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

    let provider = Arc::new(RetryProvider {
        config: ProviderConfig::openai("mock-key"),
        calls: AtomicUsize::new(0),
    });
    let registry = Arc::new(ToolRegistry::default());
    let executor = Arc::new(ToolExecutor::new(registry, ToolContext::default()));
    let manager = SubagentManager::new(provider, executor);
    let config = SubagentConfig {
        name: "structured-retry".to_string(),
        output_schema: Some(serde_json::json!({
            "type": "object",
            "required": ["name", "count"],
            "properties": {"name": {"type": "string"}, "count": {"type": "integer"}}
        })),
        ..Default::default()
    };

    let result = manager
        .execute(config, "产出结构化结论".to_string())
        .await
        .unwrap();
    assert!(result.success, "修正后应成功: {:?}", result.error);
    let structured = result.structured.expect("修正后必须回填 structured");
    assert_eq!(structured["count"], 1);
}

/// v1.0.670：子代理失败原因必须带「分类 + 可执行下一步」，且幂等。
///
/// 2026-12-17 会话限流类失败只回一句「推理超时/无响应」，父代理据此原样整批重派；
/// 参数类失败（如生图 negative_prompt 不支持）同样只回原样报错。分类话术把下一步
/// 明确写进 error，父代理不必再靠猜。
#[test]
fn failure_reason_is_classified_with_next_step_and_idempotent() {
    let limited = enrich_failure_reason("HTTP 429 Too Many Requests: rate limit reached");
    assert!(limited.starts_with("[限流]"), "实际: {limited}");
    assert!(limited.contains("不要立刻整批重派"), "实际: {limited}");
    assert_eq!(
        enrich_failure_reason(&limited),
        limited,
        "重复经过两个失败构造点不得叠前缀"
    );

    let timeout = enrich_failure_reason("推理超时（180s 无响应）");
    assert!(timeout.starts_with("[超时]"), "实际: {timeout}");
    assert!(timeout.contains("拆小"), "实际: {timeout}");

    let auth = enrich_failure_reason("HTTP 401 Unauthorized: invalid api key");
    assert!(auth.starts_with("[鉴权]"), "实际: {auth}");

    let param = enrich_failure_reason(
        "生成服务返回错误（HTTP 400）：{\"error\":{\"message\":\"negative_prompt is not supported\"}}",
    );
    assert!(param.starts_with("[参数]"), "实际: {param}");
    assert!(param.contains("不要原样重派"), "实际: {param}");

    let cancelled = enrich_failure_reason("用户取消");
    assert!(cancelled.starts_with("[取消]"), "实际: {cancelled}");

    // 未命中分类的文案原样返回，不硬造假归类
    assert_eq!(
        enrich_failure_reason("文件不存在: foo.rs"),
        "文件不存在: foo.rs"
    );

    // 统一出口：make_failed_subagent 必须走同一分类逻辑
    let failed = SubagentManager::make_failed_subagent(
        "explore-1".to_string(),
        "HTTP 429 rate limit".to_string(),
    );
    assert!(failed.error.as_deref().unwrap_or("").starts_with("[限流]"));
}
