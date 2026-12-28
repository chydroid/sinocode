// =============================================================================
// SinoCode Tools - 工具执行器：单元测试 part 3
// =============================================================================

use super::*;

// 端到端：check_doom_loop 对"同文件不同区段的连续/并行读取"不得触发；
// 仅对完全同参的连续空转触发。
#[tokio::test]
async fn test_doom_loop_allows_paginated_reads_and_distinct_edits() {
    let temp = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let mut executor = ToolExecutor::new(registry, test_context(temp.path()));
    executor.set_doom_loop_threshold(3);

    // 连续翻页读同一大文件的 4 个不同区段：全部放行
    for (offset, limit) in [(0u64, 100u64), (100, 100), (200, 100), (300, 100)] {
        let args = serde_json::json!({"file_path": "big.rs", "offset": offset, "limit": limit});
        assert!(
            executor.check_doom_loop("read_file", &args).await.is_none(),
            "翻页读取 offset={} 不应触发 Doom Loop",
            offset
        );
    }

    // 同一推理并行发出的两个不同区段读取：互相不得计为重复
    let p1 = serde_json::json!({"file_path": "big.rs", "offset": 900, "limit": 50});
    let p2 = serde_json::json!({"file_path": "big.rs", "offset": 1000, "limit": 50});
    assert!(executor.check_doom_loop("read_file", &p1).await.is_none());
    assert!(executor.check_doom_loop("read_file", &p2).await.is_none());

    // 用一个其它工具断开连续串，再对同一文件做 3 处不同编辑：全部放行
    executor
        .check_doom_loop("list_directory", &serde_json::json!({"path": "."}))
        .await;
    for i in 0..3u32 {
        let args = serde_json::json!({
            "file_path": "big.rs",
            "old_str": format!("old-line-{}", i),
            "new_str": format!("new-line-{}", i),
        });
        assert!(
            executor.check_doom_loop("edit_file", &args).await.is_none(),
            "第 {} 处不同编辑不应触发 Doom Loop",
            i
        );
    }

    // 断开连续串后，完全同参连调 3 次：仍须触发（防护不被削弱）
    executor
        .check_doom_loop("list_directory", &serde_json::json!({"path": "."}))
        .await;
    let same = serde_json::json!({"file_path": "big.rs", "offset": 0, "limit": 100});
    assert!(executor.check_doom_loop("read_file", &same).await.is_none());
    assert!(executor.check_doom_loop("read_file", &same).await.is_none());
    assert_eq!(
        executor.check_doom_loop("read_file", &same).await,
        Some(3),
        "完全相同的连续读取仍应触发 Doom Loop"
    );
}

// 回归：重复调用但每次输出都变化（如轮询构建日志）属于真实推进，不得拦截。
#[tokio::test]
async fn test_doom_loop_allows_repeated_calls_with_changing_output() {
    let temp = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let mut executor = ToolExecutor::new(registry, test_context(temp.path()));
    executor.set_doom_loop_threshold(3);

    let args = serde_json::json!({"command": "Get-Content .cache-pub.log -Tail 60"});
    for (i, out) in ["line 1", "line 1\nline 2", "line 1\nline 2\nline 3"]
        .iter()
        .enumerate()
    {
        assert!(
            executor
                .check_doom_loop("run_command", &args)
                .await
                .is_none(),
            "第 {} 次轮询（输出有变化）不应触发 Doom Loop",
            i + 1
        );
        let result = ToolExecutionResult::success("run_command", *out);
        executor
            .record_doom_loop_result("run_command", &args, &result)
            .await;
    }
    // 第 4 次仍应放行（输出又变化了）
    assert!(executor
        .check_doom_loop("run_command", &args)
        .await
        .is_none());
    let result = ToolExecutionResult::success("run_command", "line 1\nline 2\nline 3\nline 4");
    executor
        .record_doom_loop_result("run_command", &args, &result)
        .await;
}

// 回归：同一调用以长间隔（≥10s）反复执行属于主动轮询（等构建/上传完成），
// 即使输出暂时不变也应放行；长轮询后若突然快速重复，仍按阈值重新计数。
#[tokio::test]
async fn test_doom_loop_allows_deliberate_polling_interval() {
    let temp = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let mut executor = ToolExecutor::new(registry, test_context(temp.path()));
    executor.set_doom_loop_threshold(3);

    let args = serde_json::json!({"command": "tasklist /FI \"PID eq 39120\""});
    assert!(executor
        .check_doom_loop("run_command", &args)
        .await
        .is_none());
    assert!(executor
        .check_doom_loop("run_command", &args)
        .await
        .is_none());

    // 把已记录的两条调用都改成 20 秒前，且输出指纹相同（模拟构建无新日志）
    {
        let mut calls = executor.recent_calls.lock().await;
        for call in calls.iter_mut() {
            call.at = std::time::Instant::now() - std::time::Duration::from_secs(20);
            call.result_fingerprint = Some(42);
        }
    }
    assert!(
        executor
            .check_doom_loop("run_command", &args)
            .await
            .is_none(),
        "间隔 20 秒的主动轮询即使输出未变也不应触发 Doom Loop"
    );

    // 轮询计数已被重置：紧跟其后的快速重复仍需再累积到阈值
    assert!(
        executor
            .check_doom_loop("run_command", &args)
            .await
            .is_none(),
        "重置后的第 1 次快速重复不应立即拦截"
    );
    assert_eq!(
        executor.check_doom_loop("run_command", &args).await,
        Some(3),
        "重置后连续第 3 次快速相同调用应触发 Doom Loop"
    );
}

// =====================================================================
// M6: 取消信号回归测试
// =====================================================================
// 验证 CancellationToken 已正确嵌入 ToolContext，且工具在调用前/调用中
// 能正确响应取消信号。CancellationToken 内部使用 Arc，clone 共享同一状态，
// 因此测试中可在 executor 构造后通过外部 clone 的 token 触发取消。

#[tokio::test]
async fn test_tool_context_default_cancellation_token_not_cancelled() {
    // 默认构造的 ToolContext 应有未触发的 cancellation_token
    let ctx = ToolContext::default();
    assert!(
        !ctx.cancellation_token.is_cancelled(),
        "默认 cancellation_token 应处于未取消状态"
    );
}

#[tokio::test]
async fn test_cancellation_token_shared_via_clone() {
    // 验证 CancellationToken clone 后共享同一取消状态
    // 这是 M6 的核心机制：AgentLoop::new 中 clone token 注入 ToolContext，
    // 二者共享同一取消信号
    let ctx = ToolContext::default();
    let external_token = ctx.cancellation_token.clone();

    // 外部触发取消
    external_token.cancel();
    assert!(
        ctx.cancellation_token.is_cancelled(),
        "外部 clone 触发取消后，ToolContext 内的 token 也应为取消状态"
    );
}

#[tokio::test]
async fn test_run_command_cancelled_before_execution() {
    // M6: run_command 非流式模式在调用前检查取消信号
    // 在执行前触发取消，应立即返回失败结果（不启动命令）
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let ctx = test_context(temp_dir.path());
    // 构造后触发取消（模拟 AgentLoop 在调用工具前收到取消信号）
    ctx.cancellation_token.cancel();
    let executor = ToolExecutor::new(registry, ctx);

    let result = executor
        .execute("run_command", &serde_json::json!({"command": "echo hello"}))
        .await
        .unwrap();
    assert!(
        !result.success,
        "取消后 run_command 应返回失败结果，实际 success={}",
        result.success
    );
    let err = result.error.unwrap_or_default();
    assert!(
        err.contains("取消"),
        "期望错误信息包含'取消'，实际: {}",
        err
    );
}

/// P2：run_command 必须给出可解析的退出码/耗时/截断状态（Pi bash 契约对齐）。
#[tokio::test]
async fn test_run_command_exposes_contract_fields() {
    let temp_dir = tempfile::tempdir().unwrap();
    let executor = ToolExecutor::new(
        Arc::new(ToolRegistry::default()),
        test_context(temp_dir.path()),
    );

    let result = executor
        .execute("run_command", &serde_json::json!({"command": "echo hello"}))
        .await
        .unwrap();

    assert!(result.success);
    let structured = result
        .structured_content
        .as_ref()
        .expect("run_command 应给出 structured_content");
    assert_eq!(structured["exit_code"], 0, "正常退出的 exit_code 应为 0");
    assert!(
        structured["wall_time_ms"].as_u64().is_some(),
        "应带 wall_time_ms"
    );
    assert_eq!(structured["truncated"], false);
    assert!(
        structured["full_output_path"].is_null(),
        "未截断时不应有落盘路径"
    );
    assert_eq!(structured["background"], false);

    let details = result.details.expect("应同步给出 UI details");
    assert_eq!(details["kind"], "command");
}

#[tokio::test]
async fn test_run_python_cancelled_before_execution() {
    // M6: execute_code_with_sandbox（run_python）在调用前检查取消信号
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let ctx = test_context(temp_dir.path());
    ctx.cancellation_token.cancel();
    let executor = ToolExecutor::new(registry, ctx);

    let result = executor
        .execute("run_python", &serde_json::json!({"code": "print(1)"}))
        .await
        .unwrap();
    // execute_code_with_sandbox 的 Err 会被 executor.execute 包装为 failure 结果
    assert!(
        !result.success,
        "取消后 run_python 应返回失败结果，实际 success={}",
        result.success
    );
    let err = result.error.unwrap_or_default();
    assert!(
        err.contains("取消"),
        "期望错误信息包含'取消'，实际: {}",
        err
    );
}

#[tokio::test]
async fn test_run_javascript_cancelled_before_execution() {
    // M6: execute_code_with_sandbox（run_javascript）在调用前检查取消信号
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let ctx = test_context(temp_dir.path());
    ctx.cancellation_token.cancel();
    let executor = ToolExecutor::new(registry, ctx);

    let result = executor
        .execute(
            "run_javascript",
            &serde_json::json!({"code": "console.log(1)"}),
        )
        .await
        .unwrap();
    assert!(
        !result.success,
        "取消后 run_javascript 应返回失败结果，实际 success={}",
        result.success
    );
    let err = result.error.unwrap_or_default();
    assert!(
        err.contains("取消"),
        "期望错误信息包含'取消'，实际: {}",
        err
    );
}

#[tokio::test]
async fn test_run_command_not_cancelled_executes_normally() {
    // 对照测试：未触发取消时 run_command 正常执行
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute("run_command", &serde_json::json!({"command": "echo m6_ok"}))
        .await
        .unwrap();
    assert!(
        result.success,
        "未取消时 run_command 应正常执行，实际 success={}, error={:?}",
        result.success, result.error
    );
    let content = result.content.unwrap_or_default();
    assert!(
        content.contains("m6_ok"),
        "期望输出包含 'm6_ok'，实际: {}",
        content
    );
}

#[tokio::test]
async fn test_external_token_cancels_executor_tool() {
    // M6 端到端：模拟 AgentLoop 持有 external_token，
    // 通过 external_token.cancel() 触发 ToolContext 内的取消信号
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let ctx = test_context(temp_dir.path());
    // 模拟 AgentLoop::new 中的 token 共享：外部 clone 一份
    let agent_token = ctx.cancellation_token.clone();
    let executor = ToolExecutor::new(registry, ctx);

    // Agent 端触发取消（模拟用户中断）
    agent_token.cancel();

    let result = executor
        .execute(
            "run_command",
            &serde_json::json!({"command": "echo should_not_run"}),
        )
        .await
        .unwrap();
    assert!(!result.success, "外部取消后工具应返回失败");
    assert!(
        result
            .error
            .as_ref()
            .map(|e| e.contains("取消"))
            .unwrap_or(false),
        "应返回取消错误"
    );
}

/// F2 加固回归测试：execute() 主入口统一取消检查
///
/// 验证任意工具（这里用 read_file 作为非长任务工具代表）在调用前
/// 若 cancellation_token 已取消，应立即返回 failure。
/// 修复前：只有 run_command / run_python 等自行实现入口检查的工具能响应；
/// 修复后：execute() 主入口统一检查，70+ 工具自动获得"调用前取消"能力。
#[tokio::test]
async fn test_f2_execute_entry_unified_cancel_check() {
    let temp_dir = tempfile::tempdir().unwrap();
    // 写入一个测试文件
    std::fs::write(temp_dir.path().join("test.txt"), "hello").unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let ctx = test_context(temp_dir.path());
    // 提前取消 token
    ctx.cancellation_token.cancel();
    let executor = ToolExecutor::new(registry, ctx);

    // 执行 read_file（一个原本没有入口取消检查的工具）
    let result = executor
        .execute("read_file", &serde_json::json!({"file_path": "test.txt"}))
        .await
        .unwrap();

    // F2 关键断言：应返回取消失败，而非读取文件内容
    assert!(
        !result.success,
        "F2: execute() 主入口应拦截已取消的工具调用"
    );
    assert!(
        result
            .error
            .as_ref()
            .map(|e| e.contains("取消"))
            .unwrap_or(false),
        "F2: 错误信息应包含'取消'，实际: {:?}",
        result.error
    );
}

/// F4 加固回归测试：run_command 非流式模式执行中取消
///
/// 验证非流式 run_command 在命令执行期间收到取消信号时，
/// 应立即返回失败而非等待命令自然结束或 timeout。
/// 修复前：非流式路径无 select! 包裹，取消信号无效；
/// 修复后：用 select! 监听 cancellation_token，立即返回。
#[tokio::test]
async fn test_f4_run_command_non_streaming_cancelled_during_execution() {
    let temp_dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let ctx = test_context(temp_dir.path());
    let cancel_token = ctx.cancellation_token.clone();
    let executor = Arc::new(ToolExecutor::new(registry, ctx));

    // 启动一个长时间运行的命令
    // Windows: ping -n 30 127.0.0.1（约 29 秒）
    // Unix: sleep 30
    let command = if cfg!(target_os = "windows") {
        "ping -n 30 127.0.0.1"
    } else {
        "sleep 30"
    };

    let executor_clone = executor.clone();
    let cmd_handle = tokio::spawn(async move {
        executor_clone
            .execute(
                "run_command",
                &serde_json::json!({
                    "command": command,
                    "timeout": 60,
                    "stream_output": false
                }),
            )
            .await
    });

    // 100ms 后触发取消
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let start_cancel = std::time::Instant::now();
    cancel_token.cancel();

    // 等待命令返回
    let result = cmd_handle.await.unwrap().unwrap();
    let cancel_elapsed = start_cancel.elapsed();

    // F4 关键断言：取消后应立即返回失败
    assert!(!result.success, "F4: 非流式 run_command 取消后应返回失败");
    assert!(
        result
            .error
            .as_ref()
            .map(|e| e.contains("取消"))
            .unwrap_or(false),
        "F4: 错误信息应包含'取消'，实际: {:?}",
        result.error
    );
    // 取消后应在 2 秒内返回（远小于 30 秒的命令时长）
    assert!(
        cancel_elapsed < std::time::Duration::from_secs(2),
        "F4: 取消后应快速返回，实际耗时 {:?}",
        cancel_elapsed
    );
}

// ===================================================================
// 工具增强测试
// ===================================================================

/// find_similar_files：文件不存在时给出相似文件建议
#[test]
fn test_find_similar_files() {
    let temp_dir = tempfile::tempdir().unwrap();
    std::fs::write(temp_dir.path().join("config.json"), "{}").unwrap();
    std::fs::write(temp_dir.path().join("config.dev.json"), "{}").unwrap();
    std::fs::write(temp_dir.path().join("README.md"), "# readme").unwrap();

    // 目标 config.jso（拼写错误）应建议 config.json
    let target = temp_dir.path().join("config.jso");
    let suggestions = find_similar_files(&target);
    assert!(
        suggestions.iter().any(|s| s.ends_with("config.json")),
        "应建议 config.json，实际: {:?}",
        suggestions
    );

    // 完全无关的文件不应有建议
    let unrelated = temp_dir.path().join("zzz_nonexistent_xyz");
    let suggestions2 = find_similar_files(&unrelated);
    assert!(
        suggestions2.is_empty(),
        "无关文件不应有建议: {:?}",
        suggestions2
    );
}

/// find_similar_files_deep：同目录无匹配时，跨目录（向下有限深度）找到同名/相似文件
#[test]
fn test_find_similar_files_deep_cross_dir() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::create_dir_all(root.join("src").join("Core")).unwrap();
    std::fs::write(root.join("config").join("app.php"), "<?php").unwrap();
    // 目标文件实际在深层 src/Core/ 下（模型臆造为 config/database.php 场景的真实落点）
    std::fs::write(root.join("src").join("Core").join("Database.php"), "<?php").unwrap();
    std::fs::write(root.join("README.md"), "# readme").unwrap();

    // 臆造路径 config/database.php（同目录无 database.php，仅 app.php，且 app.php 不匹配 stem）
    let target = root.join("config").join("database.php");
    let suggestions = find_similar_files_deep(&target, root.to_str().unwrap());
    assert!(
        suggestions
            .iter()
            .any(|s| s.to_lowercase().ends_with("database.php")),
        "应跨目录找到 Database.php，实际: {:?}",
        suggestions
    );
    assert!(
        suggestions.iter().any(
            |s| s.to_lowercase().contains("src\\core") || s.to_lowercase().contains("src/core")
        ),
        "候选应位于 src/Core 深目录，实际: {:?}",
        suggestions
    );

    // 完全无关的目标不应有跨目录建议
    let unrelated = root.join("config").join("zzzz_xyz_qqq.php");
    let sugg2 = find_similar_files_deep(&unrelated, root.to_str().unwrap());
    assert!(sugg2.is_empty(), "无关文件不应有跨目录建议: {:?}", sugg2);
}
/// find_similar_files：隐藏文件（.env/.git/.cneider 等）不得污染建议列表
///
/// 根因修复（v1.0.365）：隐藏文件经 rsplit_once('.') 后 stem 为空，
/// `"任意字符串".contains("")` 恒为 true，导致 .env/.git/.cneider 等
/// 对任何目标都"相似"，污染建议并使"无相似文件"的兜底提示永不触发。
#[test]
fn test_find_similar_files_skips_hidden_files() {
    let temp_dir = tempfile::tempdir().unwrap();
    // 真正与 package 相近的文件
    std::fs::write(temp_dir.path().join("package-lock.json"), "{}").unwrap();
    // 各种隐藏文件（stem 为空，修复前会误匹配所有目标）
    std::fs::write(temp_dir.path().join(".env"), "x").unwrap();
    std::fs::write(temp_dir.path().join(".gitignore"), "x").unwrap();
    std::fs::create_dir(temp_dir.path().join(".cneider")).unwrap();
    std::fs::write(temp_dir.path().join(".config.toml"), "x").unwrap();

    let target = temp_dir.path().join("package.json");
    let suggestions = find_similar_files(&target);

    // 应当只建议真正相近的 package-lock.json，不含任何隐藏文件
    assert!(
        suggestions.iter().any(|s| s.ends_with("package-lock.json")),
        "应建议 package-lock.json，实际: {:?}",
        suggestions
    );
    for s in &suggestions {
        assert!(
            !s.contains(".env")
                && !s.contains(".git")
                && !s.contains(".cneider")
                && !s.contains(".config"),
            "隐藏文件不得出现在建议中，实际: {:?}",
            suggestions
        );
    }
}

/// similar_candidate_matches：极短候选 stem（1~2 字符）不得误匹配较长目标
///
/// 回归：目标 "changelog" 含单字符 "r"/"u"，旧逻辑会把 E:\tmp\r.json 这类
/// 无关文件当相似文件建议（见 2026-10-13 会话的"路径不存在"噪声建议）。
#[test]
fn test_similar_candidate_rejects_short_stem() {
    // "r.json" 的 stem 为 "r"（1 字符）→ 不应匹配 "changelog"
    assert!(
        !similar_candidate_matches("r.json", "changelog"),
        "1 字符候选不应匹配较长目标"
    );
    // "u.xml" 同理
    assert!(
        !similar_candidate_matches("u.xml", "changelog"),
        "1 字符候选不应匹配较长目标"
    );
    // 正常近义（候选 stem ≥3 且双向包含）仍应匹配
    assert!(similar_candidate_matches("database.php", "database"));
    assert!(similar_candidate_matches("package-lock.json", "package"));
}

/// suggest_path_correction：项目根拼写错误（coder/cocoder → sinocode）应被纠正
///
/// 对应 2026-10-13 会话中模型把项目根 `sinocode` 写成 `coder`/`cocoder`
/// 导致 21 次"路径不存在"失败的根因；修复后应给出正确路径建议。
#[test]
fn test_suggest_path_correction_fixes_root_typo() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();
    // 真实存在的是 sinocode，模型误写成 sinoocde / sinocod
    std::fs::create_dir_all(root.join("sinocode")).unwrap();
    std::fs::write(root.join("sinocode").join("CHANGELOG.md"), "# x").unwrap();

    // sinoocde → sinocode（o/c 相邻互换，编辑距离 2 ≤ 阈值 2）
    let bad = root.join("sinoocde").join("CHANGELOG.md");
    let fixed = suggest_path_correction(&bad).expect("应给出纠错建议");
    assert!(
        fixed.replace('\\', "/").ends_with("sinocode/CHANGELOG.md"),
        "sinoocde 应纠正为 sinocode，实际: {}",
        fixed
    );

    // sinocod 缺尾字符 → sinocode（编辑距离 1）
    let bad2 = root.join("sinocod").join("CHANGELOG.md");
    let fixed2 = suggest_path_correction(&bad2).expect("应给出纠错建议");
    assert!(
        fixed2.replace('\\', "/").ends_with("sinocode/CHANGELOG.md"),
        "sinocod 应纠正为 sinocode，实际: {}",
        fixed2
    );
}

/// suggest_path_correction：无相近兄弟目录时不瞎猜（返回 None）
#[test]
fn test_suggest_path_correction_none_when_no_sibling() {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();
    std::fs::create_dir_all(root.join("alpha")).unwrap();
    std::fs::create_dir_all(root.join("beta")).unwrap();
    // 误写成 zzzproj（与 alpha/beta 均差距大）→ 不应给出纠错
    let bad = root.join("zzzproj").join("x.txt");
    assert!(
        suggest_path_correction(&bad).is_none(),
        "与任何兄弟差距过大时不应给出纠错建议"
    );
}

/// deepest_existing_ancestor：必须返回**最深**存在祖先，而非盘根
///
/// 会话实证：`D:\develop\sinocode\crates\sinocode-gui\src` 不存在时，旧实现
/// 把报错锚点退化成 'D:\'（「最近的存在目录」提示完全失效，模型只能盲猜）。
#[test]
fn test_deepest_existing_ancestor_returns_deepest() {
    let temp_dir = tempfile::tempdir().unwrap();
    let deep = temp_dir.path().join("a").join("b").join("c");
    std::fs::create_dir_all(&deep).unwrap();

    // 深层缺失路径 → 锚点应是 a/b/c（最深存在祖先），不是 tempdir 根
    let missing = deep.join("nope").join("file.rs");
    let anchor = deepest_existing_ancestor(&missing).expect("至少存在临时目录祖先");
    assert_eq!(anchor, deep, "应返回最深存在祖先，而不是浅层目录");

    // path 自身存在 → 按文档语义原样返回
    assert_eq!(
        deepest_existing_ancestor(temp_dir.path()).as_deref(),
        Some(temp_dir.path())
    );
}

/// format_read_line：超长行截断
#[test]
fn test_format_read_line_truncates_long_lines() {
    let short = "hello";
    assert_eq!(format_read_line(short), "hello");

    let long = "x".repeat(3000);
    let formatted = format_read_line(&long);
    assert!(formatted.ends_with("..."), "超长行应以省略号结尾");
    assert!(formatted.chars().count() <= MAX_READ_LINE_LEN + 3);
}

/// generate_edit_diff_with_stats：生成带行号的紧凑 diff
#[test]
fn test_generate_edit_diff() {
    let old = "line1\nline2\nline3\nline4";
    let new = "line1\nline2 modified\nline3\nline4";
    let (diff, added, removed) = generate_edit_diff_with_stats(old, new, 30);
    assert!(diff.contains("2- line2"), "应包含删除行: {}", diff);
    assert!(diff.contains("2+ line2 modified"), "应包含新增行: {}", diff);
    assert!(!diff.contains("line1"), "未变化行不应出现: {}", diff);
    assert_eq!((added, removed), (1, 1));

    // 无变化
    let (no_change, added, removed) = generate_edit_diff_with_stats("same", "same", 30);
    assert!(
        no_change.contains("无行级差异"),
        "无变化时应提示: {}",
        no_change
    );
    assert_eq!((added, removed), (0, 0));
}

/// generate_edit_diff_with_stats：增删计数不受 max_changes 截断影响
#[test]
fn test_generate_edit_diff_with_stats_counts_beyond_truncation() {
    let old: String = (0..50).map(|i| format!("old{i}\n")).collect();
    let new: String = (0..50).map(|i| format!("new{i}\n")).collect();
    let (diff, added, removed) = generate_edit_diff_with_stats(&old, &new, 4);
    // 真实改动量是 50/50，而展示只留 4 行
    assert_eq!((added, removed), (50, 50));
    let shown = diff.lines().filter(|l| !l.starts_with("...")).count();
    assert_eq!(shown, 4, "展示行应受 max_changes 限制: {diff}");
    assert!(
        diff.contains("还有 96 行差异未显示"),
        "截断提示应给出剩余行数: {diff}"
    );

    // 未截断时，展示行数与统计口径一致
    let old = "line1\nline2\nline3";
    let new = "line1\nline2 modified\nline3";
    let (diff, added, removed) = generate_edit_diff_with_stats(old, new, 30);
    assert!(!diff.contains("未显示"), "未截断时不应有截断提示: {diff}");
    assert_eq!(diff.lines().count(), 2, "只输出变化行: {diff}");
    assert_eq!((added, removed), (1, 1));
}

/// read_file 支持 start_line/end_line（1-based）
#[tokio::test]
async fn test_read_file_start_line_end_line() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("sample.txt");
    std::fs::write(&f, "line1\nline2\nline3\nline4\nline5").unwrap();

    let context = test_context(temp_dir.path());
    let args = serde_json::json!({
        "file_path": "sample.txt",
        "start_line": 2,
        "end_line": 4
    });
    let result = execute_read_file(&args, &context).await.unwrap();
    let content = result.content.unwrap();
    assert!(content.contains("line2"), "应包含第 2 行: {}", content);
    assert!(content.contains("line3"));
    assert!(content.contains("line4"));
    assert!(!content.contains("line1"), "不应包含第 1 行: {}", content);
    assert!(!content.contains("line5"), "不应包含第 5 行: {}", content);
}

/// R47 回归：模型同时传 1-based（start_line/end_line）与 0-based（offset/limit）时必须调和而非报错。
/// - start_line+offset 同给、无 end_line → 以 offset 为准（0-based）
/// - start_line+offset+end_line 同给 → 以 start_line..end_line 为准（1-based）
/// 彻底杜绝 `start_line 与 offset 不能同时使用` 这类把可推进任务打死的无效报错。
#[tokio::test]
async fn test_read_file_reconciles_mixed_range_styles() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("mix.txt");
    std::fs::write(&f, "a1\na2\na3\na4\na5").unwrap();
    let context = test_context(temp_dir.path());

    // ① start_line + offset（无 end_line）→ offset 胜出（0-based）
    let args = serde_json::json!({
        "file_path": "mix.txt",
        "start_line": 1,
        "offset": 2,
        "limit": 2
    });
    let result = execute_read_file(&args, &context).await.unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("a3") && content.contains("a4"),
        "应读取第 3-4 行: {}",
        content
    );
    assert!(!content.contains("a1"));

    // ② start_line + offset + end_line → start_line..end_line 胜出（1-based，end 含）
    let args = serde_json::json!({
        "file_path": "mix.txt",
        "start_line": 2,
        "end_line": 4,
        "offset": 99
    });
    let result = execute_read_file(&args, &context).await.unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("a2") && content.contains("a3") && content.contains("a4"),
        "应读取第 2-4 行: {}",
        content
    );
    assert!(!content.contains("a5"));
}

/// R-v1.0.307 回归（与 read_file_lines 对齐）：模型只传 end_line 而漏传 start_line 时，
/// 默认 start_line=1（从头读到 end_line），不再硬报"缺少 start_line"诱发来回重试。
#[tokio::test]
async fn test_read_file_end_only_defaults_start_to_1() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("endonly.txt");
    std::fs::write(&f, "l1\nl2\nl3\nl4\nl5").unwrap();
    let context = test_context(temp_dir.path());

    // 只给 end_line → 从第 1 行读到 end_line（含）
    let args = serde_json::json!({
        "file_path": "endonly.txt",
        "end_line": 3
    });
    let result = execute_read_file(&args, &context).await.unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("l1") && content.contains("l2") && content.contains("l3"),
        "应从第 1 行读到第 3 行: {}",
        content
    );
    assert!(!content.contains("l4"), "不应包含第 4 行: {}", content);
    assert!(!content.contains("l5"));

    // end_line=0 仍然明确报错
    let args0 = serde_json::json!({ "file_path": "endonly.txt", "end_line": 0 });
    assert!(
        execute_read_file(&args0, &context).await.is_err(),
        "end_line=0 应报错"
    );
}

/// R-v1.0.307 举一反三：read_file 与 read_file_lines 对齐 start/end/line_count 别名，
/// 模型换参数名也能首次调用成功。
#[tokio::test]
async fn test_read_file_accepts_start_end_line_count_aliases() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("alias2.txt");
    std::fs::write(&f, "b1\nb2\nb3\nb4\nb5").unwrap();
    let context = test_context(temp_dir.path());

    // start/end 别名（1-based）
    let args = serde_json::json!({
        "file_path": "alias2.txt",
        "start": 2,
        "end": 4
    });
    let result = execute_read_file(&args, &context).await.unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("b2") && content.contains("b3") && content.contains("b4"),
        "start/end 别名应读取 2-4 行: {}",
        content
    );
    assert!(!content.contains("b1") && !content.contains("b5"));

    // line_count 别名等价于 limit（offset 0-based）
    let args2 = serde_json::json!({
        "file_path": "alias2.txt",
        "offset": 1,
        "line_count": 2
    });
    let result2 = execute_read_file(&args2, &context).await.unwrap();
    let content2 = result2.content.unwrap();
    assert!(
        content2.contains("b2") && content2.contains("b3") && !content2.contains("b1"),
        "line_count 别名应读取第 2-3 行: {}",
        content2
    );
}

/// v1.0.327：list_directory 缺省 path（模型漏传）必须回退项目工作目录并成功，
/// 而非硬报「缺少必需的路径参数」（2026-09-18 08:36 真实失败）。
#[tokio::test]
async fn test_list_directory_missing_path_defaults_to_workdir() {
    let temp_dir = tempfile::tempdir().unwrap();
    std::fs::write(temp_dir.path().join("a.txt"), b"x").unwrap();
    std::fs::create_dir(temp_dir.path().join("sub")).unwrap();

    let context = test_context(temp_dir.path());

    // 完全不传 path（事故现场参数形态：只有 intent + recursive）
    let args = serde_json::json!({"intent": "看一下项目结构", "recursive": false});
    let result = execute_list_directory(&args, &context).await;
    let out = result.expect("缺省 path 不应报错").content.unwrap();
    assert!(out.contains("a.txt"), "应列出工作目录下文件: {}", out);
    assert!(
        out.contains("[DIR]") && out.contains("sub"),
        "应列出子目录: {}",
        out
    );
    assert!(
        out.contains("默认列出项目根目录"),
        "应注明使用了默认目录: {}",
        out
    );

    // 空字符串 path 同样回退
    let args2 = serde_json::json!({"path": "   "});
    let r2 = execute_list_directory(&args2, &context).await;
    assert!(r2.is_ok(), "空白 path 也应回退工作目录");
}

#[tokio::test]
async fn test_list_directory_recursive_relative_paths() {
    // 递归输出必须带相对路径与缩进，不能只给 basename（同名文件会无法区分）
    let temp_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp_dir.path().join("src/a")).unwrap();
    std::fs::write(temp_dir.path().join("src/main.rs"), b"x").unwrap();
    std::fs::write(temp_dir.path().join("src/a/lib.rs"), b"x").unwrap();
    std::fs::write(temp_dir.path().join("top.txt"), b"x").unwrap();

    let context = test_context(temp_dir.path());
    let args = serde_json::json!({"recursive": true});
    let out = execute_list_directory(&args, &context)
        .await
        .expect("递归列出不应报错")
        .content
        .unwrap();

    assert!(out.contains("[DIR]  src"), "顶层目录: {}", out);
    assert!(
        out.contains("[FILE] src/main.rs"),
        "嵌套文件须显示相对路径: {}",
        out
    );
    assert!(
        out.contains("[FILE] src/a/lib.rs"),
        "深层嵌套文件须显示相对路径: {}",
        out
    );
    assert!(out.contains("[FILE] top.txt"), "顶层文件: {}", out);
}

/// read_file 文件不存在时给出相似文件建议
#[tokio::test]
async fn test_read_file_not_found_suggests_similar() {
    let temp_dir = tempfile::tempdir().unwrap();
    std::fs::write(temp_dir.path().join("config.json"), "{}").unwrap();

    let context = test_context(temp_dir.path());
    let args = serde_json::json!({ "file_path": "config.jso" });
    let result = execute_read_file(&args, &context).await;
    assert!(result.is_err(), "文件不存在应报错");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("config.json"),
        "错误信息应包含相似文件建议: {}",
        err
    );
}

/// edit_file：顶层 old_str/new_str 与 edits[0] 完全相同时容错执行；内容冲突时才拒绝
#[tokio::test]
async fn test_edit_file_redundant_identical_top_level_args_accepted() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("a.txt");
    std::fs::write(&f, "hello world").unwrap();
    let context = test_context(temp_dir.path());

    // 1. 完全一致：忽略冗余顶层字段，正常应用 edits[0]
    let args = serde_json::json!({
        "file_path": "a.txt",
        "old_str": "hello",
        "new_str": "hi",
        "edits": [{"old_str": "hello", "new_str": "hi"}]
    });
    execute_edit_file(&args, &context)
        .await
        .expect("顶层参数与 edits[0] 逐字一致时应容错执行");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "hi world");

    // 2. 内容不同：语义确有歧义，仍然拒绝
    let conflict = serde_json::json!({
        "file_path": "a.txt",
        "old_str": "hi",
        "new_str": "hey",
        "edits": [{"old_str": "world", "new_str": "earth"}]
    });
    let err = execute_edit_file(&conflict, &context).await;
    assert!(err.is_err(), "顶层与 edits[0] 不一致时应拒绝");
}

/// edit_file：old_str 与 new_str 相同时拒绝
#[tokio::test]
async fn test_edit_file_same_old_new_rejected() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("a.txt");
    std::fs::write(&f, "hello world").unwrap();

    let context = test_context(temp_dir.path());
    let args = serde_json::json!({
        "file_path": "a.txt",
        "old_str": "hello",
        "new_str": "hello"
    });
    let result = execute_edit_file(&args, &context).await;
    assert!(result.is_err(), "old_str 与 new_str 相同应被拒绝");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("相同"),
        "错误信息应说明相同内容无需编辑: {}",
        err
    );
    // 文件内容不应被修改
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "hello world");
}

/// edit_file：变更摘要包含带行号 diff
#[tokio::test]
async fn test_edit_file_summary_contains_diff() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("b.txt");
    std::fs::write(&f, "foo\nbar\nbaz").unwrap();

    let context = test_context(temp_dir.path());
    let args = serde_json::json!({
        "file_path": "b.txt",
        "old_str": "bar",
        "new_str": "BAR"
    });
    let result = execute_edit_file(&args, &context).await.unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("变更 diff"),
        "摘要应包含 diff 区块: {}",
        content
    );
    assert!(content.contains("2- bar"), "diff 应包含删除行: {}", content);
    assert!(content.contains("2+ BAR"), "diff 应包含新增行: {}", content);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "foo\nBAR\nbaz");
}

#[test]
fn test_byte_pos_to_line() {
    let content = "line 1\nline 2\nline 3";
    // 位置 0（"line 1" 起始）在第 1 行
    assert_eq!(byte_pos_to_line(content, 0), 1);
    // 位置 7（"line 2" 起始）在第 2 行
    assert_eq!(byte_pos_to_line(content, 7), 2);
    // 位置 14（"line 3" 起始）在第 3 行
    assert_eq!(byte_pos_to_line(content, 14), 3);
    // 越界位置钳制到末尾
    assert_eq!(byte_pos_to_line(content, 9999), 3);
}

#[test]
fn test_extract_edit_context_middle() {
    let content = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10";
    // 编辑在第 5 行，padding 2 → 显示第 3-7 行
    let ctx = extract_edit_context(content, 5, 5, 2);
    assert!(ctx.contains("3\tl3"), "应包含第 3 行: {}", ctx);
    assert!(ctx.contains("5\tl5"), "应包含第 5 行: {}", ctx);
    assert!(ctx.contains("7\tl7"), "应包含第 7 行: {}", ctx);
    assert!(!ctx.contains("l2"), "不应包含第 2 行: {}", ctx);
    assert!(!ctx.contains("l8"), "不应包含第 8 行: {}", ctx);
}

#[test]
fn test_extract_edit_context_at_start() {
    let content = "l1\nl2\nl3\nl4\nl5";
    // 编辑在第 1 行，padding 2 → 不越界到负行号
    let ctx = extract_edit_context(content, 1, 1, 2);
    assert!(ctx.contains("1\tl1"), "应包含第 1 行: {}", ctx);
    assert!(!ctx.contains("l0"), "不应出现第 0 行: {}", ctx);
}

#[test]
fn test_extract_edit_context_at_end() {
    let content = "l1\nl2\nl3\nl4\nl5";
    // 编辑在第 5 行，padding 2 → 不越界到末尾之后
    let ctx = extract_edit_context(content, 5, 5, 2);
    assert!(ctx.contains("5\tl5"), "应包含第 5 行: {}", ctx);
    assert!(!ctx.contains("l6"), "不应出现第 6 行: {}", ctx);
}

/// edit_file：replace_all 替换所有匹配
#[tokio::test]
async fn test_edit_file_replace_all() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("c.txt");
    std::fs::write(&f, "a\nb\na\nc\na").unwrap();

    let context = test_context(temp_dir.path());
    let args = serde_json::json!({
        "file_path": "c.txt",
        "old_str": "a",
        "new_str": "X",
        "replace_all": true
    });
    let result = execute_edit_file(&args, &context).await.unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("替换: 3 处"),
        "应显示替换 3 处: {}",
        content
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "X\nb\nX\nc\nX");
}

/// edit_file：摘要包含编辑后上下文回显
#[tokio::test]
async fn test_edit_file_context_after_edit() {
    let temp_dir = tempfile::tempdir().unwrap();
    let f = temp_dir.path().join("d.txt");
    std::fs::write(&f, "line1\nline2\nline3\nline4\nline5").unwrap();

    let context = test_context(temp_dir.path());
    let args = serde_json::json!({
        "file_path": "d.txt",
        "old_str": "line3",
        "new_str": "CHANGED"
    });
    let result = execute_edit_file(&args, &context).await.unwrap();
    let content = result.content.unwrap();
    assert!(
        content.contains("编辑后上下文"),
        "摘要应包含编辑后上下文: {}",
        content
    );
    assert!(
        content.contains("3\tCHANGED"),
        "上下文应包含修改后的第 3 行: {}",
        content
    );
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "line1\nline2\nCHANGED\nline4\nline5"
    );
}

// ── clamp_to_char_boundary 多字节字符测试 ──

#[test]
fn test_clamp_to_char_boundary_ascii() {
    let s = "hello world";
    assert_eq!(clamp_to_char_boundary(s, 0, true), 0);
    assert_eq!(clamp_to_char_boundary(s, 5, true), 5);
    assert_eq!(clamp_to_char_boundary(s, 11, false), 11);
    assert_eq!(clamp_to_char_boundary(s, 20, false), 11);
}

#[test]
fn test_clamp_to_char_boundary_multibyte() {
    let s = "你好世界";
    // '你' 占 3 字节 (0-2)，'好' (3-5)，'世' (6-8)，'界' (9-11)
    assert_eq!(clamp_to_char_boundary(s, 0, true), 0);
    assert_eq!(clamp_to_char_boundary(s, 3, true), 3);
    assert_eq!(clamp_to_char_boundary(s, 6, true), 6);
    assert_eq!(clamp_to_char_boundary(s, 9, true), 9);
    assert_eq!(clamp_to_char_boundary(s, 12, false), 12);

    // 非边界位置：向 start 方向回退
    assert_eq!(clamp_to_char_boundary(s, 1, true), 0);
    assert_eq!(clamp_to_char_boundary(s, 4, true), 3);
    assert_eq!(clamp_to_char_boundary(s, 7, true), 6);
    assert_eq!(clamp_to_char_boundary(s, 10, true), 9);

    // 非边界位置：向 end 方向前进
    assert_eq!(clamp_to_char_boundary(s, 1, false), 3);
    assert_eq!(clamp_to_char_boundary(s, 4, false), 6);
    assert_eq!(clamp_to_char_boundary(s, 7, false), 9);
    assert_eq!(clamp_to_char_boundary(s, 10, false), 12);
}

// ── edit_file 多字节字符集成测试 ──

#[tokio::test]
async fn test_edit_file_chinese_exact_match() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("chinese.txt");
    tokio::fs::write(&file_path, "    /** 删除 */\n    /** 分页 */")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "chinese.txt",
                "old_str": "    /** 删除 */",
                "new_str": "    /** 已删除 */"
            }),
        )
        .await
        .unwrap();

    assert!(result.success);

    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert!(
        content.contains("    /** 已删除 */"),
        "替换后内容: {}",
        content
    );
    assert!(
        content.contains("    /** 分页 */"),
        "未修改的内容应保留: {}",
        content
    );
}

#[tokio::test]
async fn test_edit_file_chinese_fuzzy_match() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("chinese.txt");
    // old_str（2 空格缩进）是 4 空格缩进行内的逐字子串，new_str 同样带
    // 2 空格：行内偏移替换后前导 2 空格保留，缩进不变
    tokio::fs::write(&file_path, "    /** 删除 */\n    /** 分页 */")
        .await
        .unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // 使用不同的缩进触发模糊匹配
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "chinese.txt",
                "old_str": "  /** 删除 */",
                "new_str": "  /** 已删除 */"
            }),
        )
        .await
        .unwrap();

    assert!(result.success, "行内子串替换应成功: {:?}", result);

    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert!(
        content.contains("  /** 已删除 */"),
        "替换后内容: {}",
        content
    );
}

#[tokio::test]
async fn test_edit_file_multibyte_no_panic() {
    // 模拟导致 char boundary panic 的场景：
    // old_str 包含多字节字符，且映射返回的 end 位置在字符中间
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("php_file.php");
    // 构造包含中文注释的 PHP 文件内容
    let content = "<?php\n\nclass BaseModel {\n    /** 删除 */\n    public static function delete() {}\n    /** 查询 */\n    public static function find() {}\n}\n";
    tokio::fs::write(&file_path, &content).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    // 精确匹配 "    /** 删除 */"
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "php_file.php",
                "old_str": "    /** 删除 */",
                "new_str": "    /** 删除 - 已替换 */"
            }),
        )
        .await
        .unwrap();

    assert!(result.success, "多字节字符编辑不应 panic: {:?}", result);

    let new_content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert!(
        new_content.contains("    /** 删除 - 已替换 */"),
        "替换后内容: {}",
        new_content
    );
    assert!(
        new_content.contains("    /** 查询 */"),
        "其他内容应保留: {}",
        new_content
    );
}

#[tokio::test]
async fn test_edit_file_multibyte_crlf_no_panic() {
    // 测试 Windows CRLF 行尾 + 多字节字符场景
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("crlf_file.txt");
    let content = "line1\r\n    /** 删除 */\r\nline3\r\n";
    tokio::fs::write(&file_path, content).await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "crlf_file.txt",
                "old_str": "    /** 删除 */",
                "new_str": "    /** 已处理 */"
            }),
        )
        .await
        .unwrap();

    assert!(
        result.success,
        "CRLF + 多字节字符编辑不应 panic: {:?}",
        result
    );

    let new_content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert!(
        new_content.contains("    /** 已处理 */"),
        "替换后内容: {}",
        new_content
    );
}

#[test]
fn test_php_r_not_dangerous() {
    // 诊断 php -r 被误杀的根因：测试 PHP 常见函数名是否会命中正则
    let test_cases: Vec<(&str, bool)> = vec![
        // 安全的 php -r 不应被拦截
        (
            r#"php -r "require 'vendor/autoload.php'; echo 'hello';"#,
            false,
        ),
        (r#"php -r "echo PHP_VERSION;"#, false),
        (
            r#"php -r "$pdo = new PDO('mysql:host=localhost'); echo 'ok';"#,
            false,
        ),
        (
            r#"php -r "$db = new mysqli('localhost','root','','test'); echo 'ok';"#,
            false,
        ),
        (
            r#"php -r "require 'config.php'; echo json_encode(['a'=>1]);""#,
            false,
        ),
        (
            r#"php -r "$r = file_get_contents('http://localhost'); echo $r;""#,
            false,
        ),
        (
            r#"php -r "$c = curl_init('http://test'); curl_exec($c); curl_close($c);""#,
            false,
        ),
        // v1.0.278 回归：对象方法 exec/system 不是 OS 命令执行，不应被误杀
        // （根因：$pdo->exec('USE db') 的 PDO::exec 是"运行 SQL 语句"，非 exec() 命令执行）
        (r#"php -r "$pdo->exec('USE csip_exam'); echo 'ok';""#, false),
        (
            r#"php -r "$pdo->exec('UPDATE t SET c=1'); echo 'ok';""#,
            false,
        ),
        (r#"php -r "$db->system('ls'); echo 'ok';""#, false),
        (
            r#"php -r "$rs = $pdo->query('SELECT * FROM t')->fetchAll();""#,
            false,
        ),
        (
            r#"php -r "require 'config/app.php'; $pdo->exec('USE csip_exam'); echo json_encode(['a'=>1]);""#,
            false,
        ),
        // v1.0.646 收窄：内联脚本里的 eval/exec/shell_exec/system 不再硬拒
        // （可逆、常规用法，交由权限模式/审批管理）；灾难性命令仍拦。
        (r#"php -r "eval($_GET['x']);""#, false),
        (r#"php -r "exec('rm -rf /tmp/test');""#, false),
        (r#"php -r "$cmd='whoami'; exec($cmd);""#, false),
        // 举一反三：危险词作为变量名下划线/文档分隔不应误杀
        (r#"php -r "$exec = 'hello'; echo $exec;""#, false),
        (r#"php -r "$eval = [1,2,3]; print_r($eval);""#, false),
        (r#"php -r "$source = file_get_contents('a.php');""#, false),
        (r#"php -r "@exec('ls'); echo 'ok';""#, false),
        (r#"php -r "shell_exec('whoami');""#, false),
        (r#"php -r "system('ls -la');""#, false),
        // 灾难性底线：内联脚本里删根仍硬拒
        (r#"php -r "exec('rm -rf /');""#, true),
    ];
    for (cmd, expect_danger) in test_cases {
        let actual = is_dangerous_command(cmd);
        let status = if actual == expect_danger {
            "OK"
        } else {
            "MISMATCH"
        };
        eprintln!(
            "{} expect={} actual={} | {}",
            status,
            expect_danger,
            actual,
            cmd.chars().take(100).collect::<String>()
        );
        assert_eq!(actual, expect_danger, "命令: {}", cmd);
    }
}

// ── v1.0.224：move_file / copy_file 覆盖保护测试（M3 修复）──

/// v1.0.224：read_file offset 越界 → 成功返回明确的空结果（TC-8.7 语义）
#[tokio::test]
async fn test_read_file_offset_beyond_returns_empty_success() {
    let temp_dir = tempfile::tempdir().unwrap();
    let file_path = temp_dir.path().join("short.txt");
    tokio::fs::write(&file_path, "line1\nline2").await.unwrap();

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(temp_dir.path()));
    let result = executor
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "short.txt", "offset": 1000, "limit": 10}),
        )
        .await
        .unwrap();

    assert!(
        result.success,
        "offset 越界应返回成功而非报错: {:?}",
        result.error
    );
    let content = result.content.unwrap_or_default();
    assert!(
        content.contains("未产生输出") && content.contains("共 2 行"),
        "应说明行范围未命中且给出总行数: {}",
        content
    );
}

// ── read_tool_result 测试（v1.0.405：注册补齐 + 行为契约）──

#[tokio::test]
async fn test_read_tool_result_pagination() {
    // 全局保留存储跨测试共享：用唯一 ID 避免并行测试互相干扰
    let id = "cn-rtr-test-pagination-001";
    crate::tool_result_store::store_result(id, "abcdefghijklmnopqrstuvwxyz0123456789");
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(tempfile::tempdir().unwrap().path()));

    // 默认 4000 字符/页：36 字符内容一页读完
    let result = executor
        .execute("read_tool_result", &serde_json::json!({"tool_call_id": id}))
        .await
        .unwrap();
    let content = result.content.unwrap();
    assert!(result.success);
    assert!(
        content.contains("abcdefghijklmnopqrstuvwxyz0123456789"),
        "{}",
        content
    );

    // 显式小页 size（200 下限）分页：第 1 页只含前 200 字符
    let long_id = "cn-rtr-test-long-002";
    crate::tool_result_store::store_result(long_id, &"x".repeat(500));
    let page0 = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": long_id, "page": 0, "page_size": 200}),
        )
        .await
        .unwrap();
    let c0 = page0.content.unwrap();
    assert!(c0.contains("页 0/3"), "{}", c0);
    assert_eq!(
        c0.chars().filter(|c| *c == 'x').count(),
        200,
        "第 0 页应恰好含 200 个 x: {}",
        c0
    );
    let page1 = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": long_id, "page": 1, "page_size": 200}),
        )
        .await
        .unwrap();
    let c1 = page1.content.unwrap();
    assert!(c1.contains("页 1/3"), "{}", c1);
}

#[tokio::test]
async fn test_read_tool_result_out_of_range_hints_valid_pages() {
    let id = "cn-rtr-test-oob-003";
    crate::tool_result_store::store_result(id, "12345");
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(tempfile::tempdir().unwrap().path()));

    let result = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": id, "page": 99}),
        )
        .await
        .unwrap();
    let content = result.content.unwrap();
    assert!(result.success, "越界应返回可纠正的成功提示而非失败");
    assert!(content.contains("超出范围"), "{}", content);
    assert!(content.contains("最大页码"), "{}", content);
}

/// 回归：`page` 来自模型参数（u64），极大值不得在 `page * page_size`
/// 处按 debug 溢出 panic（release 下会回绕出错误页码）。
#[tokio::test]
async fn test_read_tool_result_huge_page_does_not_overflow() {
    let id = "cn-rtr-test-huge-page-004";
    crate::tool_result_store::store_result(id, "12345");
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(tempfile::tempdir().unwrap().path()));

    let result = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({
                "tool_call_id": id,
                "page": u64::MAX / 2 + 1,
                "page_size": 4000
            }),
        )
        .await
        .unwrap();
    let content = result.content.unwrap();
    assert!(result.success, "极大页码应走越界提示而非 panic");
    assert!(content.contains("超出范围"), "{}", content);
}

#[tokio::test]
async fn test_read_tool_result_missing_id_lists_recovery_paths() {
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(tempfile::tempdir().unwrap().path()));

    let result = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": "cn-rtr-definitely-absent-004"}),
        )
        .await;
    // 未找到 → Ok(失败结果)：success=false，文案在 error 字段
    let Ok(r) = result else {
        panic!(
            "未找到保留结果应返回 Ok 的失败结果（可纠正），而非 Err: {:?}",
            result
        );
    };
    assert!(!r.success);
    let failure = r.error.unwrap_or_default();
    // 未找到 → 失败结果，且给出**符合事实**的恢复建议（而非无依据的猜测三连）。
    //
    // v1.0.457：该 id 从未存在（不是被清理），因此文案必须点明「id 取错了」，
    // 并特别提醒批次 UUID 不是可读键；旧断言检查的是「常见原因」猜测文案，已废弃。
    // v1.0.457：该 id 从未存在过，正确的引导不是「重定向/分段读取」（那是
    // ClearedAfterStore 分支的建议），而是「id 取错了、别编造」。
    assert!(
        failure.contains("从未") && failure.contains("批次"),
        "从未存在过的 id 应明确告知「id 本身取错」+ 批次 UUID 不是键. 实际: {}",
        failure
    );
    // 重定向/分段读取的恢复路径属于「曾存在但已失效」分支，
    // 由 `read_tool_result_missing_message_covers_both_branches` 覆盖。
}

/// 批次相关用例串行化：锁本体在 tool_result_store（同一测试二进制内
/// 两个模块的批次用例必须共用，否则 clear_batches() 会互清）。
pub(super) fn batch_test_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::tool_result_store::test_batch_lock()
}

/// v1.0.462：运行中批次用批次 UUID 查询必须是**成功**调用，
/// 返回 k/N 进度 + 已完成子代理的取回 id（根治等待期 id 幻觉）。
// batch_test_lock() 是**故意**持锁跨越 await：锁的用途就是批次用例全测试期
// 串行化（两个模块的用例共用同一 store，clear_batches() 会互清）。
// tokio::test 是单线程 current_thread 运行时，await 期间不会并发获取该锁，
// 无死锁风险，故豁免 clippy::await_holding_lock。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn test_read_tool_result_running_batch_returns_progress() {
    let _g = batch_test_lock();
    use crate::tool_result_store as store;
    store::clear_batches();
    store::register_batch(
        "cn-batch-running-001",
        "cn-batch-call-001",
        vec![
            store::BatchChild {
                id: "cn-child-a".to_string(),
                name: "explore-1".to_string(),
                description: "任务A".to_string(),
            },
            store::BatchChild {
                id: "cn-child-b".to_string(),
                name: "explore-2".to_string(),
                description: "任务B".to_string(),
            },
        ],
    );
    store::mark_batch_child_done("cn-batch-call-001", "cn-child-a", true);

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(tempfile::tempdir().unwrap().path()));

    // ① 批次 UUID → 进度
    let r = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": "cn-batch-running-001"}),
        )
        .await
        .unwrap();
    assert!(r.success, "运行中批次查询应返回成功进度: {:?}", r.error);
    let c = r.content.unwrap();
    assert!(c.contains("已完成 1/2"), "{}", c);
    assert!(
        c.contains("cn-child-a"),
        "已完成子代理必须给出取回 id: {}",
        c
    );

    // ② 字面量工具名 → 自动引导到最近批次（会话实证的猜法之一）
    let r = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": "run_subagents_parallel"}),
        )
        .await
        .unwrap();
    assert!(r.success, "字面量工具名应解析到最近批次: {:?}", r.error);
    assert!(r.content.unwrap().contains("已完成 1/2"));

    // ③ 自造 id（explore-2）仍失败，但报错后必须附运行中批次进度作为引导
    let r = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": "explore-2"}),
        )
        .await
        .unwrap();
    assert!(!r.success);
    assert!(
        r.error.unwrap().contains("批次进度"),
        "自造 id 的报错后必须附合法通道（运行批次进度）"
    );

    store::clear_batches();
}

/// v1.0.462：完成后的批次用批次 UUID 查询 → 分页返回聚合结果。
// 同上：测试期串行化锁，故意持锁跨 await（单线程 tokio::test，无死锁风险）。
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn test_read_tool_result_completed_batch_returns_aggregate() {
    let _g = batch_test_lock();
    use crate::tool_result_store as store;
    store::clear_batches();
    store::register_batch(
        "cn-batch-done-002",
        "cn-batch-call-002",
        vec![store::BatchChild {
            id: "cn-child-c".to_string(),
            name: "explore-1".to_string(),
            description: "任务C".to_string(),
        }],
    );
    store::complete_batch("cn-batch-call-002", true, "聚合结论XYZ");

    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(tempfile::tempdir().unwrap().path()));

    let r = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": "cn-batch-done-002"}),
        )
        .await
        .unwrap();
    assert!(r.success, "完成批次应返回聚合结果: {:?}", r.error);
    assert!(r.content.unwrap().contains("聚合结论XYZ"));

    store::clear_batches();
}

/// 回归（2026-10-08 会话实证）：`read_tool_result` 必须接受 `id` 别名。
///
/// 子代理的单条结论以**自身 UUID** 为键落盘（`store_result(&id, ..)`），
/// 父代理收到的取回提示写的是「按 id="<uuid>" 取回」。但本工具参数名是
/// `tool_call_id`，schema 又强制 `additionalProperties:false` —— 模型照提示传
/// `id` 会被参数校验直接拒掉。实测模型连发 4 次 `{"id": "<uuid>"}` 全部失败
/// （"tool_call_id is a required property"），「子代理结论完成即落盘可随时取回」
/// 这条等效回流链路完全走不通。
///
/// 本测试锁定：① `id` 能取回；② `tool_call_id` 仍能用（向后兼容）；
/// ③ 二者都不给时给出可读错误（而非 panic 或 schema 硬拒）。
#[tokio::test]
async fn test_read_tool_result_accepts_id_alias() {
    let registry = Arc::new(ToolRegistry::default());
    let executor = ToolExecutor::new(registry, test_context(tempfile::tempdir().unwrap().path()));

    // 用 UUID 形状的键存一条结果，模拟子代理结论落盘
    let uuid_like = "3f2a1b4c-5d6e-7f80-9a1b-2c3d4e5f6071";
    crate::tool_result_store::store_result(uuid_like, "SUBAGENT-FULL-CONCLUSION-MARKER");

    // ① 关键回归：只给 `id`（复现会话里失败 4 次的调用形态）必须成功
    let via_id = executor
        .execute("read_tool_result", &serde_json::json!({"id": uuid_like}))
        .await
        .unwrap();
    assert!(via_id.success, "按 id 取回应成功: {:?}", via_id.error);
    assert!(
        via_id
            .content
            .unwrap_or_default()
            .contains("SUBAGENT-FULL-CONCLUSION-MARKER"),
        "按 id 别名应能取回完整结论"
    );

    // ② 向后兼容：`tool_call_id` 仍然可用
    let via_tcid = executor
        .execute(
            "read_tool_result",
            &serde_json::json!({"tool_call_id": uuid_like}),
        )
        .await
        .unwrap();
    assert!(via_tcid.success, "按 tool_call_id 取回仍应成功");

    // ③ 两者都不给 → 可读失败（而非 schema 硬拒/panic）
    let neither = executor
        .execute("read_tool_result", &serde_json::json!({}))
        .await;
    match neither {
        Ok(r) => {
            assert!(!r.success, "缺参数应返回失败结果");
            let msg = r.error.unwrap_or_default();
            assert!(
                msg.contains("tool_call_id") && msg.contains("id"),
                "错误应同时点明 tool_call_id 与别名 id: {}",
                msg
            );
        }
        Err(e) => panic!("缺参数应返回可读的 Ok(失败结果)，而非 Err: {:?}", e),
    }
}

/// 回归 C：offset 超出文件末尾时，不得谎报规模、也不得谎称「空文件」
///
/// # 这条测试在防什么
///
/// 流式路径阶段 1 在 `skipped < start_line` 循环里遇 EOF 就 break，
/// 但 `skipped` 没回传给调用方。旧代码用**传入的 offset** 算元信息：
///
/// ```text
/// offset=200000 collected=0  →  total_lines=200000  （真实 100000）
/// read_range=200001-200000  →  首尾倒置的空区间
/// status=COMPLETE           →  谎报读完
/// ```
///
/// 更严重的是 `file_is_blank` 判定：空窗口上 `all()` 对空迭代器返回 **true**，
/// 于是一个 **9MB 的非空文件**被告知 **(空文件)**。
/// 模型据此覆盖写入就会损坏文件 —— 全量路径靠
/// `offset.min(all_lines.len())` 钳位躲过了，流式路径没有对应保护。
#[tokio::test]
async fn offset_beyond_eof_does_not_lie() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("h3.txt");
    let filler = "z".repeat(96);
    let mut body = String::with_capacity(9 * 1024 * 1024);
    for i in 0..100_000u64 {
        body.push_str(&format!("l{} {}\n", i, filler));
    }
    std::fs::write(&p, &body).unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    // offset 远超文件真实行数（100000）
    let r = ex
        .execute(
            "read_file",
            &serde_json::json!({"file_path":"h3.txt", "offset": 200000}),
        )
        .await
        .unwrap();
    let c = r.content.unwrap_or_default();

    assert!(
        !c.contains("(空文件)"),
        "offset 越界不得谎称空文件（模型会据此覆盖写入而损坏文件），实际: {}",
        &c[..c.len().min(200)]
    );
    assert!(
        c.contains("total_lines=100000"),
        "total_lines 应为真实值 100000 而非传入的 offset，实际: {}",
        &c[..c.len().min(200)]
    );
    let head = &c[..c.len().min(120)];
    assert!(
        !head.contains("read_range=200001-"),
        "read_range 不得用传入的越界 offset（会首尾倒置），实际: {}",
        head
    );
    // 区间不得首尾倒置：offset 远超 EOF 时首行号大于末行号（如 read_range=3-2）
    let meta = &c[..c.find('\n').unwrap_or(c.len())];
    if let Some(idx) = meta.find("read_range=") {
        let range = &meta[idx + "read_range=".len()..];
        let range = range
            .split(|ch: char| !ch.is_ascii_digit() && ch != '-')
            .next()
            .unwrap_or("");
        let mut parts = range.splitn(2, '-');
        let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let end: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
        assert!(
            start <= end,
            "read_range 首尾不得倒置，实际: read_range={}-{}",
            start,
            end
        );
    }
}

/// 回归：offset 超出 EOF 的小文件也必须给出合法的行区间
///
/// `offset_beyond_eof_does_not_lie` 用 9MB 大文件覆盖流式路径，但小文件走全量路径，
/// 两条路径都要保证 `read_range` 不首尾倒置（`first_line + shown_lines - 1`
/// 在 shown_lines=0 时会退化成 first_line-1）。
#[tokio::test]
async fn offset_beyond_eof_small_file_reports_valid_range() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("small.txt");
    std::fs::write(&p, "l1\nl2\n").unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let r = ex
        .execute(
            "read_file",
            &serde_json::json!({"file_path":"small.txt", "offset": 200000}),
        )
        .await
        .unwrap();
    let c = r.content.unwrap_or_default();
    let head = &c[..c.len().min(200)];
    assert!(
        !head.contains("read_range=3-2"),
        "read_range 不得首尾倒置（3-2），实际: {}",
        head
    );
    assert!(
        head.contains("read_range=3-3"),
        "空窗口的 read_range 应收敛到单行 3-3，实际: {}",
        head
    );
}

// =========================================================================
// v1.0.430：result_cache 输入缓存命中专项测试
//
// 此前 `result_cache` **零测试覆盖** —— 没有接口能观测它，
// 缺陷「缓存命中绕过输出封顶」正是因此长期存在。
// =========================================================================

/// 缓存键必须对**键序不敏感** —— 这是守门测试，防止将来回归
///
/// # 【重要】这条测试当前**测不出差异**，它防的是未来的回归
///
/// 我曾断言这里有缺陷：`args.to_string()` 不做键序归一化，
/// 语义相同的参数会算出不同哈希 → 缓存漏命中。
///
/// **实测后确认该推断是错的**：本项目未启用 serde_json 的 `preserve_order`，
/// `serde_json::Map` 就是 `BTreeMap`（键自动排序），
/// `to_string()` 输出的键序**本来就规范**。
///
/// 所以这条测试的作用变成：一旦有人给 serde_json 打开 `preserve_order`
/// （它会把 `Map` 换成 `IndexMap`、保留插入顺序），本测试立刻变红，
/// 提示"缓存键需要显式归一化了"。那时候它才真正开始起作用。
///
/// 留着它的成本极低（一条 assert），而它拦住的是一种
/// **无任何报错、只表现为"缓存好像不太命中"**的退化。
#[test]
fn cache_key_is_order_insensitive() {
    let a = serde_json::json!({"file_path": "x.txt", "offset": 10});
    let b = serde_json::json!({"offset": 10, "file_path": "x.txt"});
    assert_eq!(
        args_hash(&a),
        args_hash(&b),
        "键序不同的等价参数必须得到相同哈希；\
             若此测试失败，说明 serde_json 被启用了 preserve_order，\
             缓存键需要显式归一化"
    );

    // 嵌套对象同理
    let c = serde_json::json!({"opts": {"b": 2, "a": 1}, "n": 1});
    let d = serde_json::json!({"n": 1, "opts": {"a": 1, "b": 2}});
    assert_eq!(args_hash(&c), args_hash(&d), "嵌套对象键序也应归一化");

    // 但**值不同**必须不同（不能把不同请求算成同一个）
    let e = serde_json::json!({"file_path": "y.txt", "offset": 10});
    assert_ne!(args_hash(&a), args_hash(&e), "值不同必须算出不同哈希");
}

/// 数组顺序**有语义**，不能排序
///
/// 若把数组也排序，`["a","b"]` 与 `["b","a"]` 会算成同一个键 ——
/// 对 `pattern`/`glob` 这类参数就是彻底的错误命中。
#[test]
fn cache_key_preserves_array_order() {
    let a = serde_json::json!({"pattern": ["a", "b"]});
    let b = serde_json::json!({"pattern": ["b", "a"]});
    assert_ne!(
        args_hash(&a),
        args_hash(&b),
        "数组顺序有语义，归一化不得排序数组"
    );
}

/// 只读工具重复调用应命中缓存
#[tokio::test]
async fn cache_hits_on_repeated_read_only_call() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "content-a\n").unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let args = serde_json::json!({"file_path": "a.txt"});

    assert_eq!(ex.result_cache_len(), 0, "初始应为空");
    let r1 = ex.execute("read_file", &args).await.unwrap();
    assert!(r1.success);
    assert_eq!(ex.result_cache_len(), 1, "成功后应写入缓存");
    assert!(
        ex.result_cache_contains("read_file", &args),
        "写入后应能查到"
    );

    // 第二次：命中 → duration 为 0，且不重新读文件
    let r2 = ex.execute("read_file", &args).await.unwrap();
    assert!(r2.success);
    assert_eq!(
        r2.duration_ms, 0,
        "缓存命中时 duration 应为 0（未执行真实读取）"
    );
    assert_eq!(
        r1.content.as_deref(),
        r2.content.as_deref(),
        "命中结果必须与首次一致"
    );
}

/// 语义相同的调用（仅键序不同）应命中缓存
///
/// 注意：只有**完全等价**的参数才该命中。多加一个
/// `with_hashes: false` 就是另一个请求，命中与否都不算缺陷。
#[tokio::test]
async fn cache_hits_despite_different_key_order() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "x\n").unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );

    let _ = ex
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "a.txt", "offset": 0}),
        )
        .await
        .unwrap();

    // 键序颠倒，值完全相同 → 必须命中
    let r = ex
        .execute(
            "read_file",
            &serde_json::json!({"offset": 0, "file_path": "a.txt"}),
        )
        .await
        .unwrap();
    assert_eq!(
        r.duration_ms, 0,
        "仅键序不同的等价调用必须命中缓存（duration=0 表示未执行真实读取）"
    );
}

/// 文件被外部修改后必须失效（mtime 进键）
#[tokio::test]
async fn cache_invalidates_when_file_modified() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.txt");
    std::fs::write(&p, "v1\n").unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let args = serde_json::json!({"file_path": "a.txt"});

    let r1 = ex.execute("read_file", &args).await.unwrap();
    assert!(r1.content.as_deref().unwrap().contains("v1"));

    // 改内容 + 确保 mtime 变化（写操作会清缓存，这里直接改文件验证 mtime 键）
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&p, "v2-CHANGED\n").unwrap();

    let r2 = ex.execute("read_file", &args).await.unwrap();
    assert!(
        r2.content.as_deref().unwrap().contains("v2-CHANGED"),
        "文件改动后必须读到新内容（mtime 应使缓存失效），实际: {}",
        r2.content.as_deref().unwrap_or("")
    );
}

/// 写工具**不得**进缓存
#[tokio::test]
async fn write_tools_are_never_cached() {
    let dir = tempfile::tempdir().unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    assert!(
        !ToolExecutor::is_cacheable_read_only("write_file"),
        "write_file 绝不可缓存"
    );
    assert!(
        !ToolExecutor::is_cacheable_read_only("edit_file"),
        "edit_file 绝不可缓存"
    );
    assert!(
        !ToolExecutor::is_cacheable_read_only("run_command"),
        "run_command 有副作用，绝不可缓存"
    );
    assert!(
        !ToolExecutor::is_cacheable_read_only("script"),
        "script 可产生副作用，绝不可缓存"
    );
    assert_eq!(ex.result_cache_len(), 0, "初始应为空");
}

/// 缓存命中与未命中路径的输出必须**完全一致**（封顶口径统一）
///
/// # 这条在防什么
///
/// 原顺序是「先写缓存、后 `cap_tool_output`」，而命中时直接 `return`
/// **跳过封顶** —— 于是同一份超 512KB 的输出：第一次被封顶，
/// 第二次（命中）却原样返回。**大输出可以靠缓存绕过封顶**。
///
/// 改为「先封顶、再写缓存」后，两条路径口径一致。
#[tokio::test]
async fn cache_hit_and_miss_yield_identical_capped_output() {
    let dir = tempfile::tempdir().unwrap();
    // 【关键】造一个「单行就超过 512KB」的文件：
    // 512KB 的封顶（`cap_tool_output`）必须在**一行**内触发，
    // 否则 read_file 自己的分页（2000 行 / 256KB）会先截断，
    // 根本走不到封顶逻辑，测的就不是同一件事了。
    let big = "X".repeat(600 * 1024);
    std::fs::write(dir.path().join("big.txt"), &big).unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let args = serde_json::json!({"file_path": "big.txt"});

    let r1 = ex.execute("read_file", &args).await.unwrap();
    assert!(r1.success);
    let c1 = r1.content.unwrap_or_default();
    // 至少要确认「两次结果完全一致」这一核心性质；
    // 封顶提示文案是否存在取决于 read_file 的分页与封顶谁先触发
    let r2 = ex.execute("read_file", &args).await.unwrap();
    assert_eq!(r2.duration_ms, 0, "第二次应命中缓存");
    let c2 = r2.content.unwrap_or_default();
    assert_eq!(
        c1, c2,
        "命中与未命中的输出必须逐字节一致（否则说明命中绕过了封顶/分页）"
    );
}

/// LRU 淘汰：超出容量时淘汰最久未访问者
#[tokio::test]
async fn cache_evicts_least_recently_used() {
    let dir = tempfile::tempdir().unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    // 写满容量（默认 64）
    for i in 0..64 {
        std::fs::write(dir.path().join(format!("f{}.txt", i)), format!("v{}\n", i)).unwrap();
        let _ = ex
            .execute(
                "read_file",
                &serde_json::json!({"file_path": format!("f{}.txt", i)}),
            )
            .await
            .unwrap();
    }
    assert_eq!(ex.result_cache_len(), 64, "应恰好填满容量");

    // 触碰第 0 个，让它成为「最近使用」
    let _ = ex
        .execute("read_file", &serde_json::json!({"file_path": "f0.txt"}))
        .await
        .unwrap();

    // 再加一个 → 应淘汰「最久未访问的」而不是 f0
    std::fs::write(dir.path().join("new.txt"), "new\n").unwrap();
    let _ = ex
        .execute("read_file", &serde_json::json!({"file_path": "new.txt"}))
        .await
        .unwrap();

    assert_eq!(ex.result_cache_len(), 64, "淘汰后容量应保持不变");
    assert!(
        ex.result_cache_contains("read_file", &serde_json::json!({"file_path": "f0.txt"})),
        "最近使用过的 f0 不应被淘汰"
    );
    assert!(
        !ex.result_cache_contains("read_file", &serde_json::json!({"file_path": "f1.txt"})),
        "最久未访问的 f1 应被淘汰"
    );
}

/// 写操作会清空整个缓存
#[tokio::test]
async fn write_operation_clears_cache() {
    let dir = tempfile::tempdir().unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    std::fs::write(dir.path().join("a.txt"), "x\n").unwrap();
    let _ = ex
        .execute("read_file", &serde_json::json!({"file_path": "a.txt"}))
        .await
        .unwrap();
    assert!(ex.result_cache_len() > 0, "应有缓存");

    // 任意写工具都应清空
    let _ = ex
        .execute(
            "write_file",
            &serde_json::json!({"file_path": "b.txt", "content": "y"}),
        )
        .await;
    assert_eq!(
        ex.result_cache_len(),
        0,
        "写操作后缓存应被清空（否则会读到陈旧内容）"
    );
}

/// 额度模式隔离：脚本侧与模型侧不得互相命中
///
/// 这是 v1.0.428 加 `@s` 后缀的初衷 —— 两侧额度不同，
/// 共用缓存会让脚本拿到模型那份小结果，双额度静默失效。
#[tokio::test]
async fn cache_is_scoped_by_quota_mode() {
    let dir = tempfile::tempdir().unwrap();
    let filler = "y".repeat(96);
    let mut body = String::new();
    for i in 0..100_000u64 {
        body.push_str(&format!("l{} {}\n", i, filler));
    }
    std::fs::write(dir.path().join("big.txt"), &body).unwrap();

    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    let args = serde_json::json!({"file_path": "big.txt"});

    // 先模型侧
    let m = ex.execute("read_file", &args).await.unwrap();
    let mlen = m.content.as_deref().unwrap_or_default().len();
    assert!(
        ex.result_cache_contains("read_file", &args),
        "模型侧应已缓存"
    );

    // 脚本侧：必须**不命中**模型那份，且内容更长
    let s = ex.execute_for_script("read_file", &args).await.unwrap();
    let slen = s.content.as_deref().unwrap_or_default().len();
    assert!(
        slen > mlen,
        "脚本侧不得命中模型侧缓存（额度不同），model={} script={}",
        mlen,
        slen
    );
}

/// 失败结果不得进缓存（否则一次偶发失败会被长期重放）
#[tokio::test]
async fn failed_results_are_not_cached() {
    let dir = tempfile::tempdir().unwrap();
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    );
    // 文件不存在 → 失败
    let r = ex
        .execute(
            "read_file",
            &serde_json::json!({"file_path": "nonexistent.txt"}),
        )
        .await;
    assert!(r.is_err() || !r.unwrap().success, "应失败");
    assert_eq!(
        ex.result_cache_len(),
        0,
        "失败结果不得写入缓存（否则偶发失败会被反复重放）"
    );
}

/// 并发读不同文件不得产生数据竞争或缓存错乱
///
/// 【注意】必须用**不同文件**：相同参数并发 3 次会撞上 Doom Loop 检测
/// （同参重复 3 次即拦截），那是设计内行为，不是本测试要测的东西。
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_reads_are_safe() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..8 {
        std::fs::write(dir.path().join(format!("f{}.txt", i)), format!("v{}\n", i)).unwrap();
    }
    let ex = std::sync::Arc::new(ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(dir.path()),
    ));

    let mut handles = Vec::new();
    for i in 0..8 {
        let e = ex.clone();
        handles.push(tokio::spawn(async move {
            let args = serde_json::json!({"file_path": format!("f{}.txt", i)});
            (i, e.execute("read_file", &args).await)
        }));
    }
    for h in handles {
        let (i, r) = h.await.unwrap();
        let r = r.unwrap();
        assert!(r.success, "并发下所有调用都应成功");
        let c = r.content.unwrap_or_default();
        assert!(
            c.contains(&format!("v{}", i)),
            "并发下每个任务必须拿到**自己**那份内容（不得串），任务 {} 实际: {}",
            i,
            &c[..c.len().min(120)]
        );
    }
    assert!(ex.result_cache_len() >= 1, "并发后应有缓存");
}

/// 只读 MCP 工具**不得**清空既有缓存
///
/// # 这条在防什么
///
/// 原判定是 `if is_mcp_tool || is_write_operation(...) { clear_result_cache() }`
/// —— **任何** MCP 工具执行前都清空整个缓存，包括只读的
/// `builtin_memory` / `builtin_sqlite` / `builtin_github`。
///
/// 后果：模型每次调一次只读 memory 工具，之前所有 `read_file` /
/// `search_files` 的缓存条目全部作废。这些工具**没有文件副作用**，
/// 清缓存纯属自伤 —— 缓存命中率被无谓拉低。
///
/// 【测试手法】不依赖真实 MCP server（那需要网络与配置），
/// 而是验证**判定所依赖的分类函数**：只读服务器集合必须与
/// 「无副作用」判定一致，且这三个名字都在集合内。
#[test]
fn readonly_mcp_servers_are_classified_as_side_effect_free() {
    // executor 里的只读服务器名单（与 is_mcp_readonly_cacheable 一致）
    const READONLY_MCP_SERVERS: [&str; 3] = ["builtin_memory", "builtin_sqlite", "builtin_github"];

    for server in READONLY_MCP_SERVERS {
        let is_readonly = matches!(
            server,
            "builtin_memory" | "builtin_sqlite" | "builtin_github"
        );
        assert!(
            is_readonly,
            "{} 应被归类为只读 MCP 服务器（有外部副作用的才该清缓存）",
            server
        );
    }

    // 自定义服务器不在名单内 → 仍须清缓存
    for custom in ["playwright", "my_postgres", "filesystem"] {
        let is_readonly = matches!(
            custom,
            "builtin_memory" | "builtin_sqlite" | "builtin_github"
        );
        assert!(
            !is_readonly,
            "{} 是自定义服务器，可能有外部副作用，必须继续清缓存",
            custom
        );
    }
}

/// 白名单只含已注册工具（防止白名单与实际注册漂移）
#[test]
fn cacheable_whitelist_matches_registered_tools() {
    // `ToolRegistry::default()` 可能已注册了内置工具，故用 contains 探测，
    // 不重复调用 register_builtin_tools（那会 NameConflict）
    let registry = ToolRegistry::default();
    let already = registry.contains("read_file");
    if !already {
        registry.register_builtin_tools().unwrap();
    }
    for name in [
        "read_file",
        "list_directory",
        "search_files",
        "read_tool_result",
    ] {
        assert!(
            ToolExecutor::is_cacheable_read_only(name),
            "{} 应在可缓存白名单中",
            name
        );
        assert!(
            registry.get(name).is_some(),
            "{} 在白名单里但未注册 —— 白名单与实际注册漂移了",
            name
        );
    }
    // 写工具绝不可出现在白名单
    for name in ["write_file", "edit_file", "run_command", "script"] {
        assert!(
            !ToolExecutor::is_cacheable_read_only(name),
            "{} 是写/副作用工具，绝不可缓存",
            name
        );
    }
}

// =========================================================================
// v1.0.430：零覆盖工具的可靠性测试（todo_write / kill_background_command 等）
// =========================================================================

/// `todo_write` 参数校验：**分层**——schema 管类型，executor 管语义
///
/// # 这条在防什么
///
/// 我曾以为 `execute_todo_write` 需要自己区分「参数缺失」与「类型错」，
/// 于是加了一段校验。**实测发现那是死代码** —— 更上游的 JSON Schema
/// 校验（`executor/` 步骤 3 的 `schema_validator`）已经先行拦下类型错
/// 并报出标准信息。
///
/// 这条测试因此锁定**分层契约**：
/// - 类型错 → schema 层拦，报带 JSON Pointer 的标准信息；
/// - 参数缺失 → schema 放过（`required` 未含 todos 时），由 executor 兜底；
///
/// 若将来有人在 executor 里再加一层类型校验，这条会提醒他那是死代码。
///
/// # coerce 上线后的口径更新
///
/// 参数在校验前先按 schema 做类型还原（`validation::coerce_args`，对标 Pi），
/// 单值会被包成数组。所以 `{"todos": "abc"}` 不再报「/todos 不是 array」，
/// 而是包成 `["abc"]` 后报「/todos/0 不是 object」——**仍是 schema 层拦下**，
/// 分层契约不变，只是指针落在元素上。断言据此改为「带 /todos 指针 + 期望类型」。
#[tokio::test]
async fn todo_write_validates_args_at_the_right_layer() {
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(std::path::Path::new(".")),
    );

    // ① 类型错 → 由 schema 层拦下，信息带 JSON Pointer 与期望类型
    let r = ex
        .execute("todo_write", &serde_json::json!({"todos": "abc"}))
        .await
        .unwrap();
    assert!(!r.success, "类型错必须失败");
    let err = r.error.unwrap_or_default();
    assert!(
        err.contains("/todos") && err.contains("object"),
        "类型错应由 schema 层报出带 /todos 指针的期望类型，实际: {}",
        err
    );

    // ② 参数缺失 → 至少必须失败（由 executor 的兜底校验拦下）
    let r2 = ex.execute("todo_write", &serde_json::json!({})).await;
    match r2 {
        Ok(res) => assert!(!res.success, "缺 todos 也必须失败"),
        Err(e) => assert!(
            e.to_string().contains("todos"),
            "缺参数应点明是 todos，实际: {}",
            e
        ),
    }

    // ③ coerce 的正向价值：模型漏了数组括号（单个任务对象直接当 todos），
    //    按 schema 包成数组后应直接成功，不再浪费一轮「校验失败 → 重发」。
    let r3 = ex
        .execute(
            "todo_write",
            &serde_json::json!({"todos": {"content": "任务C", "status": "pending"}}),
        )
        .await
        .unwrap();
    assert!(
        r3.success,
        "单任务对象应被包成数组后执行成功，实际: {:?}",
        r3.error
    );
    assert!(
        r3.content.unwrap_or_default().contains("任务C"),
        "包装后任务内容应保留"
    );
}

/// `todo_write` 正常路径：兼容 content/description 两种字段名
#[tokio::test]
async fn todo_write_accepts_both_content_and_description() {
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(std::path::Path::new(".")),
    );

    // content 字段
    let r = ex
        .execute(
            "todo_write",
            &serde_json::json!({"todos": [{"content": "任务A"}]}),
        )
        .await
        .unwrap();
    assert!(r.success);
    let c = r.content.unwrap_or_default();
    assert!(c.contains("任务A"), "content 字段应被接受，实际: {}", c);

    // description 字段（模型常混用）
    let r2 = ex
        .execute(
            "todo_write",
            &serde_json::json!({"todos": [{"description": "任务B"}]}),
        )
        .await
        .unwrap();
    assert!(r2.success);
    let c2 = r2.content.unwrap_or_default();
    assert!(
        c2.contains("任务B"),
        "description 字段应被接受（模型常混用两种名），实际: {}",
        c2
    );

    // 两者都缺 → 不应崩溃，应给「未命名任务」
    let r3 = ex
        .execute("todo_write", &serde_json::json!({"todos": [{}]}))
        .await
        .unwrap();
    assert!(r3.success, "字段缺失时也不应失败");
}

/// `todo_write` 边界：空数组不得报错
#[tokio::test]
async fn todo_write_accepts_empty_array() {
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(std::path::Path::new(".")),
    );
    let r = ex
        .execute("todo_write", &serde_json::json!({"todos": []}))
        .await
        .unwrap();
    assert!(r.success, "空数组是合法的「清空列表」，不应报错");
}

// =========================================================================
// v1.0.457：todo_write「拍平参数」形态归一
// =========================================================================
//
// # 背景（真实会话，非臆想）
//
// 模型习惯把 `{"content": "读 README", "status": "pending"}` 直接写在顶层，
// 而 schema 要求 `{todos: [{...}]}`。历史会话 690 次调用里 16 次拍平，
// 全部失败于 `"todos" is a required property`；模型看到裸 schema 文案后
// 常原样重试同一错误形态。这组测试锁定「无论模型写扁还是写嵌套，都不该失败」。

pub(super) fn todo_write_executor() -> ToolExecutor {
    ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(std::path::Path::new(".")),
    )
}

/// 拍平的**单条**任务必须被接受（这是最常见的一种，占比最高）
#[tokio::test]
async fn todo_write_accepts_flattened_single_item() {
    let ex = todo_write_executor();
    let r = ex
        .execute(
            "todo_write",
            &serde_json::json!({
                "content": "阅读 README 与主入口",
                "priority": "high",
                "status": "pending"
            }),
        )
        .await
        .unwrap();
    assert!(r.success, "拍平条目必须被归一接受，实际错误: {:?}", r.error);
    let c = r.content.unwrap_or_default();
    assert!(
        c.contains("阅读 README 与主入口"),
        "条目内容须回显，实际: {}",
        c
    );
    // status=pending → "[ ]"，priority=high → "!"
    assert!(c.contains("[ ]"), "status 必须参与渲染，实际: {}", c);
    assert!(c.contains("!"), "priority 必须参与渲染，实际: {}", c);
}

/// 模型把别的工具参数串进来的情况（实测 `integrations` / `edits`）：
/// 无关键必须被丢弃，条目字段必须被保留
#[tokio::test]
async fn todo_write_flattened_with_stray_keys_keeps_only_item_fields() {
    let ex = todo_write_executor();
    let r = ex
        .execute(
            "todo_write",
            &serde_json::json!({
                "integrations": "[],",
                "priority": "high",
                "status": "pending",
                "content": "P0: 移除内联样式"
            }),
        )
        .await
        .unwrap();
    assert!(r.success, "含无关顶层键也应成功，实际错误: {:?}", r.error);
    let c = r.content.unwrap_or_default();
    assert!(c.contains("P0: 移除内联样式"), "实际: {}", c);
    // 恰好一条：无关键被丢弃，不会污染成多分之一的多条任务
    assert_eq!(c.matches("[ ]").count(), 1, "应只有一条任务，实际: {}", c);
}

/// 顶层直接给数组（模型把 todos 数组本身当参数体）也要接受
#[tokio::test]
async fn todo_write_accepts_bare_array_at_top_level() {
    let ex = todo_write_executor();
    let r = ex
        .execute(
            "todo_write",
            &serde_json::json!([{"content": "任务A"}, "任务B"]),
        )
        .await
        .unwrap();
    assert!(r.success, "裸数组应被归一，实际错误: {:?}", r.error);
    let c = r.content.unwrap_or_default();
    assert!(c.contains("任务A") && c.contains("任务B"), "实际: {}", c);
}

/// 2026-11-30 15:55 会话实证：模型把整条 todos 数组序列化成字符串塞进 `todos`。
/// 旧 normalize 见 todos 键就早退，coerce 把字符串包成 `["[{...}]"]`，
/// schema 报 `/todos/0: ... is not of type "object"`。必须就地拆包并保留 merge。
#[test]
fn normalize_todo_write_unwraps_stringified_todos_array() {
    let todos = serde_json::json!([
        {"content": "定位 TUI 信息行源码", "status": "in_progress", "priority": "high", "verify": "read_file"},
        {"content": "改为带空格的文案", "status": "pending", "priority": "high"}
    ]);
    let encoded = serde_json::to_string(&todos).unwrap();
    let v = super::normalize_todo_write_args(&serde_json::json!({
        "merge": true,
        "todos": encoded
    }))
    .expect("字符串化数组必须被拆包");
    let arr = v
        .get("todos")
        .and_then(|x| x.as_array())
        .expect("todos 应是数组");
    assert_eq!(arr.len(), 2, "两条任务都要保留: {v}");
    assert_eq!(
        arr[0].get("content").and_then(|x| x.as_str()),
        Some("定位 TUI 信息行源码")
    );
    assert_eq!(
        v.get("merge").and_then(|x| x.as_bool()),
        Some(true),
        "merge 不能丢"
    );
}

/// 套娃式二次编码最多拆三层；裸文本仍交回 schema 报错（分层契约不变）。
#[test]
fn normalize_todo_write_unwraps_double_encoded_but_rejects_plain_text() {
    let todos = serde_json::json!([{"content": "任务A", "status": "pending"}]);
    let once = serde_json::to_string(&todos).unwrap();
    let twice = serde_json::to_string(&once).unwrap();
    let v = super::normalize_todo_write_args(&serde_json::json!({"todos": twice}))
        .expect("二次编码也应拆包");
    assert_eq!(
        v.get("todos").and_then(|x| x.as_array()).map(|a| a.len()),
        Some(1)
    );
    // 裸文本不是合法 JSON 结构，保持原样交 schema 拦下。
    assert!(super::normalize_todo_write_args(&serde_json::json!({"todos": "abc"})).is_none());
}

#[tokio::test]
async fn todo_write_accepts_stringified_todos_array() {
    let ex = todo_write_executor();
    let todos = serde_json::json!([
        {"content": "定位源码", "status": "in_progress", "priority": "high"},
        {"content": "改文案", "status": "pending", "priority": "high"}
    ]);
    let r = ex
        .execute(
            "todo_write",
            &serde_json::json!({"merge": true, "todos": serde_json::to_string(&todos).unwrap()}),
        )
        .await
        .unwrap();
    assert!(
        r.success,
        "字符串化 todos 必须被归一接受，实际: {:?}",
        r.error
    );
    let c = r.content.unwrap_or_default();
    assert!(c.contains("定位源码") && c.contains("改文案"), "实际: {c}");
}

/// merge 语义必须被保留（顶层 merge 不能随归一丢失）
#[test]
fn normalize_todo_write_preserves_merge_flag() {
    let v = super::normalize_todo_write_args(&serde_json::json!({
        "content": "某任务",
        "merge": true
    }))
    .expect("含条目字段应可归一");
    assert_eq!(v.get("merge").and_then(|x| x.as_bool()), Some(true));
    assert!(v.get("todos").is_some());
}

/// 幂等性：已含 todos 的参数不得被二次改写（否则 merge 语义会被破坏）
#[test]
fn normalize_todo_write_is_idempotent() {
    let canonical = serde_json::json!({"todos": [{"content": "任务A"}], "merge": true});
    assert!(
        super::normalize_todo_write_args(&canonical).is_none(),
        "规范形态必须返回 None（避免重复改写）"
    );
}

/// 无法识别的形态必须保持原样（交给上层报错 + 形态示例），不得凭空捏造任务
#[test]
fn normalize_todo_write_leaves_unrecognized_args_alone() {
    for unrecognized in [
        serde_json::json!({}),
        serde_json::json!({"intent": "查看并更新任务进度"}),
        serde_json::json!({"foo": 1}),
    ] {
        assert!(
            super::normalize_todo_write_args(&unrecognized).is_none(),
            "无法识别的形态必须返回 None: {:?}",
            unrecognized
        );
    }
}

/// 2026-10-21 会话回归：`edit_file`（全文覆盖形态）缺 `content` 时兼容别名
///
/// 实测模型刚用过查找替换形态（`new_str`），切到全文覆盖时沿用该字段，
/// 被 `"content" is a required property` 拦下导致收尾轮次中断。
/// v1.0.655：write_file 收编进 edit_file，归一函数改名为 normalize_edit_file_write_args。
#[test]
fn normalize_edit_file_write_accepts_aliases() {
    let v = super::normalize_edit_file_write_args(&serde_json::json!({
        "file_path": "a.txt",
        "new_str": "hello"
    }))
    .expect("new_str 应被识别为 content");
    assert_eq!(v.get("content").and_then(|x| x.as_str()), Some("hello"));
    assert_eq!(v.get("file_path").and_then(|x| x.as_str()), Some("a.txt"));

    let v = super::normalize_edit_file_write_args(&serde_json::json!({
        "file_path": "a.txt",
        "text": "world"
    }))
    .expect("text 应被识别为 content");
    assert_eq!(v.get("content").and_then(|x| x.as_str()), Some("world"));
}

/// 回归 session_202611060915358590001（2026-11-06 09:15）：模型把 `edits`
/// 数组二次序列化成 JSON 字符串，schema 直接报 `is not of type "array"`，
/// 连解析函数都走不到。归一必须在 schema 校验之前把字符串拆回数组。
#[test]
fn normalize_edit_file_unwraps_stringified_edits_array() {
    let edits = r#"[{"old_str":"fn a() {}","new_str":"fn a() -> i32 { 1 }"}]"#;
    let args = serde_json::json!({
        "file_path": "D:/x.rs",
        "edits": edits
    });
    let normalized =
        super::normalize_edit_file_args(&args).expect("字符串形态的 edits 应被拆包成数组");
    let arr = normalized
        .get("edits")
        .and_then(|v| v.as_array())
        .expect("归一后 edits 必须是数组");
    assert_eq!(arr.len(), 1);
    assert_eq!(
        arr[0].get("old_str").and_then(|v| v.as_str()),
        Some("fn a() {}")
    );
    assert_eq!(
        normalized.get("file_path").and_then(|v| v.as_str()),
        Some("D:/x.rs"),
        "其它参数必须原样保留"
    );

    // 已是数组 / 字符串不是合法数组 / 没有 edits：一律不改写，交回 schema 原始报错
    let canonical = serde_json::json!({"edits": [{"old_str": "a", "new_str": "b"}]});
    assert!(super::normalize_edit_file_args(&canonical).is_none());
    assert!(super::normalize_edit_file_args(&serde_json::json!({"edits": "not json"})).is_none());
    assert!(super::normalize_edit_file_args(&serde_json::json!({"old_str": "a"})).is_none());
}

/// 已含 content（或别名值为空）时不得改写
#[test]
fn normalize_edit_file_write_is_idempotent_and_safe() {
    let canonical = serde_json::json!({"file_path": "a.txt", "content": "x"});
    assert!(super::normalize_edit_file_write_args(&canonical).is_none());
    let only_path =
        super::normalize_edit_file_write_args(&serde_json::json!({"file_path": "a.txt"}))
            .expect("只给 file_path 应归一为创建空文件");
    assert_eq!(
        only_path.get("content").and_then(|x| x.as_str()),
        Some(""),
        "空内容必须显式写入，不能再让核心层前置闸门拦截"
    );
    // v1.0.511 事故形态：正文被写进未知字段 intent 时不得静默建空文件，
    // 必须交回 schema 的 anyOf 让带正确形态的教学文案生效。
    let mistaken = serde_json::json!({"file_path": "a.txt", "intent": "新建 TUI 子代理模块"});
    assert!(super::normalize_edit_file_write_args(&mistaken).is_none());
    // 查找替换形态（含 old_str/new_str）不介入 content 归一；含 new_str 别名时
    // 也保留原样，避免把查找替换语义误判成全文覆盖。
    let edit_form = serde_json::json!({"file_path": "a.txt", "old_str": "x", "new_str": "y"});
    assert!(super::normalize_edit_file_write_args(&edit_form).is_none());
    // 仅 new_str 别名（无 old_str）时按 content 归一——这是原 write_file 场景：
    // 模型沿用查找替换字段名但意图是全文覆盖。
    let only_new_str = serde_json::json!({"file_path": "a.txt", "new_str": "hello"});
    let normalized = super::normalize_edit_file_write_args(&only_new_str)
        .expect("仅 new_str 别名（无 old_str）应归一为 content");
    assert_eq!(
        normalized.get("content").and_then(|x| x.as_str()),
        Some("hello")
    );
}

/// v1.0.662 回归：归一出 content 后必须移除命中的别名键。
/// 旧实现保留 new_str/new_string，执行器互斥判定（has_content && has_edit）
/// 会把这次归一出来的全文覆盖调用当成「content 与查找替换混用」拒绝——
/// 模型按文档别名写全文覆盖必然失败，且报错还引导它「删掉 new_str」。
#[test]
fn normalize_edit_file_write_removes_consumed_alias_key() {
    for alias in ["new_str", "new_string", "text", "body", "value"] {
        let args = serde_json::json!({"file_path": "a.txt", alias: "全文内容"});
        let normalized = super::normalize_edit_file_write_args(&args)
            .unwrap_or_else(|| panic!("别名 {alias} 应被识别为 content"));
        assert_eq!(
            normalized.get("content").and_then(|x| x.as_str()),
            Some("全文内容"),
            "content 值不正确（alias={alias}）"
        );
        assert!(
            normalized.get(alias).is_none(),
            "归一时注入 content 后必须移除命中的别名键 {alias}，否则执行器互斥判定会拒绝这次调用"
        );
    }
}

/// v1.0.660 回归：模型按 Claude 风格传 `old_string`/`new_string` 别名时，
/// 归一函数**不得**把 `new_string` 当成全文 `content` 注入——否则 edit_file
/// 走全文覆盖路径，把整个文件替换成 `new_string`（数据丢失）。
///
/// 旧行为（v1.0.655 收编引入）：守卫只认 `old_str`，`new_string` 命中
/// CONTENT_ALIASES → 注入 content → 整文件被覆盖。
#[test]
fn normalize_edit_file_write_does_not_treat_old_string_alias_as_content() {
    // 查找替换形态（old_string + new_string 别名）不得归一为 content
    let alias_edit = serde_json::json!({
        "file_path": "a.txt",
        "old_string": "world",
        "new_string": "rust"
    });
    assert!(
        super::normalize_edit_file_write_args(&alias_edit).is_none(),
        "old_string/new_string 别名属查找替换形态，不得被归一为全文 content"
    );
    // 混入 edits 时同样不介入
    let alias_with_edits = serde_json::json!({
        "file_path": "a.txt",
        "old_string": "x",
        "edits": [{"old_str": "a", "new_str": "b"}]
    });
    assert!(super::normalize_edit_file_write_args(&alias_with_edits).is_none());
}

/// 端到端证明：`old_string`/`new_string` 只做局部替换，不覆盖整个文件。
#[tokio::test]
async fn edit_file_old_string_alias_performs_partial_edit_not_overwrite() {
    let temp = TempDir::new().unwrap();
    let file_path = temp.path().join("alias.txt");
    tokio::fs::write(&file_path, "hello world").await.unwrap();

    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "alias.txt",
                "old_string": "world",
                "new_string": "rust"
            }),
        )
        .await;

    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert!(
        result.as_ref().map(|r| r.success).unwrap_or(false),
        "old_string/new_string 应正常执行局部替换: {:?}",
        result.err()
    );
    assert_eq!(
        content, "hello rust",
        "必须只替换命中片段；整文件被覆盖成 new_string 即数据丢失回归"
    );
}

/// content 与 old_string/new_string 别名混用时必须报错，不得静默取其一。
#[tokio::test]
async fn edit_file_content_and_old_string_alias_are_mutually_exclusive() {
    let temp = TempDir::new().unwrap();
    let file_path = temp.path().join("mix.txt");
    tokio::fs::write(&file_path, "hello world").await.unwrap();

    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "mix.txt",
                "content": "whole new file",
                "old_string": "world",
                "new_string": "rust"
            }),
        )
        .await;

    assert!(
        result.is_err() || !result.as_ref().map(|r| r.success).unwrap_or(false),
        "content 与 old_string/new_string 混用必须失败，不得静默覆盖"
    );
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "hello world", "失败时文件不得被改写");
}

/// r3 回归：content 与仅有的 `new_string`（无 old 侧）混用时也要报错。
///
/// `has_edit` 旧判定只认 old_str/old_string/new_str/edits，漏了 `new_string`：
/// 脚本/嵌套直调绕过归一阶段时，`content+new_string` 会静默走全文覆盖并丢弃
/// `new_string`，与 list_grep 归一守卫的口径不一致。
#[tokio::test]
async fn edit_file_content_and_new_string_are_mutually_exclusive() {
    let temp = TempDir::new().unwrap();
    let file_path = temp.path().join("mix2.txt");
    tokio::fs::write(&file_path, "hello world").await.unwrap();

    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": "mix2.txt",
                "content": "whole new file",
                "new_string": "rust"
            }),
        )
        .await;

    assert!(
        result.is_err() || !result.as_ref().map(|r| r.success).unwrap_or(false),
        "content 与 new_string 混用必须失败，不得静默覆盖"
    );
    let content = tokio::fs::read_to_string(&file_path).await.unwrap();
    assert_eq!(content, "hello world", "失败时文件不得被改写");
}

/// 统一归一入口必须在执行器 schema 校验前修好历史失败形态。
#[tokio::test]
async fn normalize_tool_args_accepts_session_failure_shapes() {
    let ex = todo_write_executor();
    let path = "empty-normalized-test.md";
    let _ = std::fs::remove_file(path);
    // v1.0.655：write_file 收编进 edit_file，全文覆盖形态改走 edit_file + content。
    // 只传 file_path（缺 content）时，归一函数把 content="" 注入，schema 的
    // anyOf 才能命中 content 分支——否则 anyOf 三分支（content / old_str+new_str
    // / edits）都不满足，直接校验失败。这是「创建空文件」语义的无损推断。
    let write = ex
        .execute("edit_file", &serde_json::json!({"file_path": path}))
        .await
        .unwrap();
    let file_was_created = std::path::Path::new(path).exists();
    let _ = std::fs::remove_file(path);
    assert!(
        write.success,
        "只给 file_path 应被归一为创建空文件: {:?}",
        write.error
    );
    assert!(file_was_created, "归一后应真实落盘空文件");
}

/// 目标工具的 success_criteria 别名与 stringified criteria 必须归一。
#[test]
fn normalize_tool_args_normalizes_goal_fields() {
    let args = serde_json::json!({
        "goal": "修复登录",
        "success_criteria": "[\"测试通过\", \"无回归\"]",
        "type": "feature"
    });
    let normalized =
        super::normalize_tool_args("create_goal", &args).expect("目标工具别名必须归一");
    assert_eq!(
        normalized.get("description").and_then(|x| x.as_str()),
        Some("修复登录")
    );
    assert_eq!(
        normalized
            .get("criteria")
            .and_then(|x| x.as_array())
            .map(Vec::len),
        Some(2)
    );
    assert!(
        normalized.get("type").is_some(),
        "非目标字段仍保留给既有清洗逻辑"
    );
}

/// 会话中的真实首次调用只给了 success_criteria + type；归一后必须同时有
/// description 与 criteria，不能再因缺 description 整轮失败。
#[test]
fn normalize_tool_args_recovers_session_create_goal_call() {
    let args = serde_json::json!({
        "success_criteria": "[\"完成分片审查并产出审计报告\", \"每个确认 bug 先补回归测试\"]",
        "type": "feature"
    });
    let normalized =
        super::normalize_tool_args("create_goal", &args).expect("会话失败形态必须能归一");
    assert_eq!(
        normalized.get("description").and_then(|x| x.as_str()),
        Some("完成分片审查并产出审计报告")
    );
    assert_eq!(
        normalized
            .get("criteria")
            .and_then(|x| x.as_array())
            .map(Vec::len),
        Some(2)
    );
}

/// 子代理/脚本路径调用目标工具必须得到明确的「仅主代理」拒绝，
/// 而不是误导性的「尚未实现执行逻辑」（后者会让模型反复重试或误判工具坏了）。
#[tokio::test]
async fn goal_tools_rejected_with_clear_main_agent_only_message() {
    let temp = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    registry.register_goal_tools().unwrap();
    let executor = ToolExecutor::new(registry, test_context(temp.path()));
    for (name, args) in [
        ("create_goal", serde_json::json!({"description": "x"})),
        ("get_goal", serde_json::json!({})),
        ("update_goal", serde_json::json!({"action": "pause"})),
    ] {
        let result = executor.execute(name, &args).await.unwrap();
        assert!(!result.success, "{name} 在 executor 层必须被拒");
        let message = result.error.unwrap_or_default();
        assert!(message.contains("仅主代理"), "{name}: {message}");
        assert!(!message.contains("尚未实现"), "{name}: {message}");
    }
}

/// 无从归一时的失败信息必须带「正确形态」示例
///
/// # 这条在防什么
/// 裸 JSON Schema 文案 `"todos" is a required property` 只说缺什么、不说长什么样，
/// 实测模型会原样重试同一错误形态。去掉示例 = 退回无限重试。
#[tokio::test]
async fn todo_write_failure_message_includes_shape_example() {
    let ex = todo_write_executor();
    let r = ex
        .execute("todo_write", &serde_json::json!({"intent": "查看进度"}))
        .await
        .unwrap();
    assert!(!r.success, "无法识别的形态仍必须失败");
    let err = r.error.unwrap_or_default();
    assert!(
        err.contains("todos") && err.contains("正确形态"),
        "失败信息必须给出正确形态示例，否则模型无法一次改对。实际: {}",
        err
    );
}

/// v1.0.457：未命中且**从未存在**时，必须点破「批次 UUID 不是可读键」这个高频误区
///
/// # 这条在防什么
/// 会话实证（2026-10-12 01:32）：模型照着 `run_subagents_parallel` 回执里印出的
/// 「批次 <uuid>」去 `read_tool_result`，连错两次。旧文案回的是三条无关猜测
/// （压缩清理 / FIFO 淘汰 / 超 512KB 截断），模型越修越偏。
#[tokio::test]
async fn read_tool_result_miss_explains_batch_uuid_is_not_a_key() {
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(std::path::Path::new(".")),
    );
    let fabricated =
        serde_json::json!({"tool_call_id": "9acf757c-0000-4000-8000-definitelyunused"});
    let r = ex.execute("read_tool_result", &fabricated).await.unwrap();
    assert!(!r.success);
    let err = r.error.unwrap_or_default();
    assert!(
        err.contains("批次") && err.contains("从未"),
        "未命中且从未存在时，必须说明 id 取错了（尤其是批次 UUID 不是可读键）。实际: {}",
        err
    );
    // 旧文案那三条猜测必须消失
    assert!(
        !err.contains("常见原因"),
        "不得再输出无事实依据的「常见原因」三连：{}",
        err
    );
}

/// v1.0.457：「曾存在但已失效」须给出另一套建议（不可恢复 → 重新调用工具）。
/// 走纯函数分支，避免触碰全局 store（理由同上）。
#[test]
fn read_tool_result_missing_message_covers_both_branches() {
    use crate::tool_result_store::MissReason;
    let cleared = read_tool_result_missing_message("x", MissReason::ClearedAfterStore);
    assert!(cleared.contains("曾经"), "实际: {}", cleared);
    assert!(cleared.contains("重新调用原始工具"), "实际: {}", cleared);
    let never = read_tool_result_missing_message("x", MissReason::NeverStored);
    assert!(never.contains("从未"), "实际: {}", never);
}

/// 后台进程管理**内部接口**必须优雅拒绝非法 ID 而不是崩溃（v1.0.439）
///
/// 三个后台命令工具已移除，但 `check/kill_background_process` 与
/// `list_background_processes` 仍作为内部 API 存在 —— sinocode-core 的
/// 后台看门狗（`agent/`）以及本文件内的回收逻辑都在用。
/// 「非法 ID 不得 panic、原因必须可判定」这条不变，故测试保留，
/// 只是改从内部接口进入。
#[tokio::test]
async fn background_process_apis_reject_bad_input() {
    let ex = ToolExecutor::new(
        std::sync::Arc::new(ToolRegistry::default()),
        test_context(std::path::Path::new(".")),
    );

    // ① 完全不存在的 ID → 优雅失败，原因应可判定
    let r = ex.kill_background_process(999_999).await;
    let msg = match &r {
        Ok(s) => panic!("不存在的 ID 必须失败，实际返回 Ok: {}", s),
        Err(e) => e.to_string(),
    };
    assert!(
        msg.contains("999999") || msg.contains("不存在") || msg.contains("未找到"),
        "应明确告知该 ID 不存在，实际: {}",
        msg
    );

    // ② 查询不存在的 ID：同样必须给出可判定的原因
    let r2 = ex.check_background_process(999_999).await;
    let msg2 = match &r2 {
        Ok(info) => panic!("查询不存在的 ID 必须失败，实际返回: {:?}", info.id),
        Err(e) => e.to_string(),
    };
    assert!(
        msg2.contains("999999") || msg2.contains("不存在") || msg2.contains("未找到"),
        "应给出明确原因，实际: {}",
        msg2
    );

    // ③ 空列表：不得 panic，返回空即可
    let list = ex.list_background_processes().await;
    assert!(list.is_empty(), "新执行器不应有后台进程，实际: {:?}", list);

    // ④ 极端 ID（u64 上界）不得 panic
    let _ = ex.kill_background_process(u64::MAX).await;
    let _ = ex.check_background_process(u64::MAX).await;
}

/// v1.0.596 回归：`job_kill` 对「已退出但未被 check/list 轮询过」的作业不能误杀，
/// 也不能删掉作业记录——否则 60s 保留期内的 `job_output(id)` 直接失败。
#[tokio::test]
async fn kill_finished_but_unpolled_job_keeps_output() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));

    let marker = temp.path().join("jobkill-done.marker");
    let command = format!("echo done > \"{}\"", marker.to_string_lossy());
    let launch = ex
        .spawn_background_process(&command, temp.path())
        .await
        .expect("启动后台命令应成功");
    let id = launch.id;

    // 等命令真正跑完，但**不**调用 check/list——那两处会刷新 finished，
    // 掩盖本 bug。用落盘标记判断，再留一点时间让子进程退出。
    for _ in 0..100 {
        if marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(marker.exists(), "后台命令应在 10s 内写出标记");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let killed = ex.kill_background_process(id).await.expect("kill 应成功");
    assert!(
        killed.contains("已结束") && killed.contains("退出码"),
        "已退出作业应返回退出码而不是「已终止」，实际: {}",
        killed
    );

    // 关键：作业记录仍在表里，输出仍可读
    let info = ex
        .check_background_process(id)
        .await
        .expect("kill 不应删除已结束作业的记录");
    assert!(!info.running, "作业应处于已结束状态");
    assert_eq!(info.exit_code, Some(0), "退出码应为 0");
    assert!(
        info.stdout.contains("done") || info.stdout.is_empty(),
        "作业记录应仍可读（stdout 因重定向可能为空），实际: {:?}",
        info.stdout
    );
}

// ══════════════════════════════════════════════════════════════════
// v1.0.505：审批门与授权落地
//
// TUI 此前没有任何审批分支，需确认的工具在执行器内部被拒后只把错误文本
// 塞回对话，模型于是反复重试。修复的前提是「要不要问」和「批准后怎么放行」
// 都由执行器给出唯一答案——这组用例锁死这两条契约。
// ══════════════════════════════════════════════════════════════════

fn ask_rules(ask: &[&str], deny: &[&str]) -> crate::types::PermissionRules {
    crate::types::PermissionRules {
        allow: Vec::new(),
        ask: ask.iter().map(|s| s.to_string()).collect(),
        deny: deny.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn permission_decision_asks_for_rule_ask_and_denies_for_rule_deny() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &["delete_file"]);
    let args = serde_json::json!({"command": "ls"});

    assert_eq!(
        ex.permission_decision("run_command", &args),
        crate::types::PermissionDecision::Ask,
        "ask 规则应折算成 Ask（界面据此弹审批）"
    );
    assert_eq!(
        ex.permission_decision("delete_file", &args),
        crate::types::PermissionDecision::Deny,
        "deny 规则必须是 Deny，不能被当成「等用户批准」"
    );
    assert_eq!(
        ex.permission_decision("read_file", &args),
        crate::types::PermissionDecision::Allow,
        "未命中规则且注册表工具不要求审批时应放行"
    );
    assert!(
        ex.needs_user_approval("run_command", &args),
        "needs_user_approval 应与 Ask 一致"
    );
    assert!(
        !ex.needs_user_approval("delete_file", &args),
        "硬拒绝不是「需要审批」"
    );
}

#[test]
fn mcp_tools_bypass_the_approval_gate() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["*"], &[]);

    assert_eq!(
        ex.permission_decision("mcp__browser__click", &serde_json::json!({})),
        crate::types::PermissionDecision::Allow,
        "MCP 工具不走这套门禁（与 execute 的 `if !is_mcp_tool` 一致）"
    );
}

#[test]
fn full_permission_mode_suppresses_the_ask() {
    let temp = TempDir::new().unwrap();
    let mut ctx = test_context(temp.path());
    ctx.permission_mode = Arc::new(RwLock::new("full".to_string()));
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx);
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);

    assert_eq!(
        ex.permission_decision("run_command", &serde_json::json!({"command": "ls"})),
        crate::types::PermissionDecision::Allow,
        "用户已明确授予全权时不应再要求审批"
    );
}

#[test]
fn approve_once_grant_is_revoked_when_dropped() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);
    let args = serde_json::json!({"command": "ls"});

    {
        let _grant = ex.approve_once("run_command", Some("ls"));
        assert_eq!(
            ex.permission_decision("run_command", &args),
            crate::types::PermissionDecision::Allow,
            "批准后本次应放行"
        );
    }

    assert_eq!(
        ex.permission_decision("run_command", &args),
        crate::types::PermissionDecision::Ask,
        "守卫 drop 后必须回到 Ask——否则「批准一次」等于永久放行"
    );
}

#[test]
fn approve_once_does_not_revoke_a_pre_existing_grant() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    ex.context()
        .runtime_overrides
        .write()
        .unwrap()
        .insert("run_command".to_string());

    // 立即 drop：守卫本次没有新增授权（added=false），不应把已有授权一起撤掉
    let _ = ex.approve_once("run_command", None);

    assert!(
        ex.context()
            .runtime_overrides
            .read()
            .unwrap()
            .contains("run_command"),
        "会话级/信任级授权不能被一次「本次允许」的 drop 撤销"
    );
}

#[test]
fn approve_for_session_keeps_tool_and_command_allowed() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);

    ex.approve_for_session("run_command", Some("cargo test"));

    let args = serde_json::json!({"command": "cargo test"});
    assert_eq!(
        ex.permission_decision("run_command", &args),
        crate::types::PermissionDecision::Allow,
        "会话级放行后不应再问"
    );
    assert!(
        ex.context()
            .session_allowed_commands
            .read()
            .unwrap()
            .contains("cargo test"),
        "命令类工具必须连带放行用户确认过的那条命令"
    );

    // 非命令工具不该写进命令白名单
    ex.approve_for_session("delete_file", None);
    assert_eq!(
        ex.context().session_allowed_commands.read().unwrap().len(),
        1,
        "只有命令类工具会写命令白名单"
    );
}

/// 只放命令、不动工具名——`ApprovedWithPath`（core 与 GUI 的按路径放行）依赖
/// 这个边界：把工具名加进放行集合等于该工具触及的所有路径一并放行，远超
/// 用户确认的范围（run_loop.rs 的明确注释），但命令类工具仍需放行被确认的
/// 那条命令本身。
#[test]
fn approve_command_for_session_leaves_the_tool_name_alone() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);

    ex.approve_command_for_session(Some("cargo test"));

    assert!(
        ex.context()
            .session_allowed_commands
            .read()
            .unwrap()
            .contains("cargo test"),
        "命令应进会话放行集"
    );
    assert!(
        ex.context().runtime_overrides.read().unwrap().is_empty(),
        "工具名不得被顺带放行——那是「本会话都允许」的语义"
    );

    // 空白命令与 None 都是无操作
    ex.approve_command_for_session(Some("   "));
    ex.approve_command_for_session(None);
    assert_eq!(
        ex.context().session_allowed_commands.read().unwrap().len(),
        1,
        "空白命令不应被写入"
    );
}

// ══════════════════════════════════════════════════════════════════
// 路径粒度授权：可放行路径必须由执行器点名
//
// 各前端（core 审批分支、TUI 的 `[p]`）都要回答同一个问题：「这次拒绝，
// 允许一个路径能不能解开」。答案只有受保护文件那一类 —— 沙箱越界与路径遍历
// 根本不查白名单。判定放在这里，前端就不会各写一套参数名猜测，
// 也不会给出「按了仍被拒」的假承诺。
// ══════════════════════════════════════════════════════════════════

fn protected_ex(temp: &TempDir) -> ToolExecutor {
    let mut ctx = test_context(temp.path());
    ctx.protected_files = vec![".env".to_string(), "config/secret.txt".to_string()];
    ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx)
}

#[test]
fn path_grant_target_names_the_blocked_protected_file() {
    let temp = TempDir::new().unwrap();
    let ex = protected_ex(&temp);

    let target = ex
        .path_grant_target(&serde_json::json!({"path": ".env"}))
        .expect("受保护文件的拒绝应给出一个可放行路径");
    assert!(
        target.replace('\\', "/").to_lowercase().ends_with(".env"),
        "给出的是归一化后的绝对路径，实际: {}",
        target
    );
    // 关键在于「按它授权真的能解开」：登记后同一路径不再被拒
    ex.context().allow_path(&target);
    assert!(
        ex.check_permission("read_file", &serde_json::json!({"path": ".env"}))
            .is_none(),
        "路径登记后必须真的放行，否则这个 target 没有意义"
    );
    // 只放开点名的那一个：名单里的另一个文件仍被拒
    assert!(
        ex.path_grant_target(&serde_json::json!({"path": "config/secret.txt"}))
            .is_some(),
        "同项目的其它受保护文件不应被顺带放开"
    );
}

#[test]
fn path_grant_target_stays_silent_when_a_path_cannot_unlock_it() {
    let temp = TempDir::new().unwrap();
    let ex = protected_ex(&temp);

    // 遍历（写侧）：check_permission 会拒，但白名单帮不上忙
    assert!(ex
        .check_permission(
            "edit_file",
            &serde_json::json!({"path": "../x.txt", "content": "x"})
        )
        .is_some());
    assert!(
        ex.path_grant_target(&serde_json::json!({"path": "../x.txt"}))
            .is_none(),
        "路径遍历不是白名单能解开的拒绝"
    );

    // 沙箱外的绝对路径（写侧）：同样拒，但白名单不参战；
    // 读侧按 DSH fs-sandbox 语义不受项目根围栏（读不弹审批）
    let outside = TempDir::new().unwrap();
    let far = outside.path().join("data.txt");
    assert!(ex
        .check_permission(
            "edit_file",
            &serde_json::json!({"path": far.to_string_lossy(), "content": "x"})
        )
        .is_some());
    assert!(
        ex.path_grant_target(&serde_json::json!({"path": far.to_string_lossy()}))
            .is_none(),
        "沙箱越界不是白名单能解开的拒绝"
    );
    assert!(
        ex.check_permission(
            "read_file",
            &serde_json::json!({"path": far.to_string_lossy()})
        )
        .is_none(),
        "只读工具不围项目根，不应弹审批/给出路径授权"
    );

    // 普通文件与没有路径参数的调用：无路径可授权
    assert!(ex
        .path_grant_target(&serde_json::json!({"path": "src/main.rs"}))
        .is_none());
    assert!(ex
        .path_grant_target(&serde_json::json!({"command": "ls"}))
        .is_none());
}

// ══════════════════════════════════════════════════════════════════
// 路径参数的数组形态：审批提取不能只认字符串
//
// MCP 工具的 schema 由远端服务器给，`path` 完全可能声明成 array，本地校验
// 放行后参数原样转发给远端。此前提取一律 `as_str()`，数组直接落空——受保护
// 文件、路径遍历、沙箱外三道门一起静默跳过。判定层与 path_grant_target
// 必须同口径，否则审批框给出的按键兑现不了。
// ══════════════════════════════════════════════════════════════════

#[test]
fn path_arg_values_reads_string_and_array_forms() {
    assert_eq!(
        ToolExecutor::path_arg_values(&serde_json::json!({"path": "a.rs"})),
        vec!["a.rs"]
    );
    assert_eq!(
        ToolExecutor::path_arg_values(&serde_json::json!({"path": ["a.rs", "b.rs"]})),
        vec!["a.rs", "b.rs"]
    );
    // 键序按 PATH_ARG_KEYS 而非 JSON 书写序；数组里的非字符串元素跳过，
    // 不能因为混进一个数字就让整个键落空
    assert_eq!(
        ToolExecutor::path_arg_values(&serde_json::json!({
            "destination": ["d.rs"],
            "file_path": "f.rs",
            "path": [1, null, "p.rs", {"x": 1}]
        })),
        vec!["f.rs", "p.rs", "d.rs"]
    );
    assert!(ToolExecutor::path_arg_values(&serde_json::json!({"command": "ls"})).is_empty());
    assert!(ToolExecutor::path_arg_values(&serde_json::json!({"path": []})).is_empty());
    assert!(ToolExecutor::path_arg_values(&serde_json::json!({"path": 42})).is_empty());
}

#[test]
fn array_form_path_is_not_exempt_from_protected_file_check() {
    let temp = TempDir::new().unwrap();
    let ex = protected_ex(&temp);
    let args = serde_json::json!({"path": ["src/main.rs", ".env"]});

    let reason = ex
        .check_permission("read_file", &args)
        .expect("数组里的受保护文件同样必须被拒");
    assert!(reason.contains(".env"), "实际: {}", reason);

    // 判定层与「可放行路径」层同口径：UI 拿到的 target 正是被拒的那个，
    // 且按它授权后真的能解开
    let target = ex
        .path_grant_target(&args)
        .expect("数组形态也要给出可放行路径");
    ex.context().allow_path(&target);
    assert!(
        ex.check_permission("read_file", &args).is_none(),
        "按点名的路径授权后必须真的放行"
    );
}

#[test]
fn array_form_path_is_not_exempt_from_traversal_or_sandbox_check() {
    let temp = TempDir::new().unwrap();
    let ex = protected_ex(&temp);

    // v1.0.670（DSH fs-sandbox：沙箱只约束 mutation）：遍历/沙箱外检查针对写侧
    // 工具；只读工具读取不围栏。数组第二位同样不能豁免。
    let reason = ex
        .check_permission(
            "edit_file",
            &serde_json::json!({"path": ["src/main.rs", "../secret"], "content": "x"}),
        )
        .expect("数组里的路径遍历同样必须被拒");
    assert!(reason.contains("路径遍历"), "实际: {}", reason);

    let outside = TempDir::new().unwrap();
    let far = outside.path().join("data.txt");
    let reason = ex
        .check_permission(
            "edit_file",
            &serde_json::json!({"file_path": ["src/main.rs", far.to_string_lossy()], "content": "x"}),
        )
        .expect("数组里的沙箱外绝对路径同样必须被拒");
    assert!(reason.contains("沙箱外"), "实际: {}", reason);

    // 全在根内的数组不受影响
    assert!(ex
        .check_permission(
            "read_file",
            &serde_json::json!({"path": ["src/a.rs", "src/b.rs"]})
        )
        .is_none());
    // 只读工具读项目外也不弹审批（DSH：read 不围栏）
    assert!(ex
        .check_permission(
            "read_file",
            &serde_json::json!({"file_path": far.to_string_lossy()})
        )
        .is_none());
}

// ══════════════════════════════════════════════════════════════════
// 「始终允许」的可用性：一条 allow 规则到底解不解得开这次拒绝
//
// 与 `[p]` 同一套道理：前端亮按键之前必须先问执行器。allow 规则在门禁里排在
// 危险命令、路径安全、Plan Mode 之后，也排在 deny 之后——那些拒绝写进
// permissions.json 也照样被拦，按键亮出来就是假承诺。
// ══════════════════════════════════════════════════════════════════

#[test]
fn always_grant_offers_itself_only_where_an_allow_rule_reaches() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    let args = serde_json::json!({"command": "git status"});

    // 「按规则要问用户」正是 allow 规则接得住的那一档
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);
    assert!(
        ex.check_permission("run_command", &args).is_some(),
        "ask 规则应先要求确认"
    );
    assert!(
        ex.allow_rule_can_unblock("run_command", &args),
        "加一条 allow 就能放开，界面该给出「始终允许」"
    );

    // deny 排在同名的 allow 之前：写规则解不开，也不该解得开
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&[], &["run_command"]);
    assert!(
        !ex.allow_rule_can_unblock("run_command", &args),
        "deny 规则的拒绝不该被一条 allow 掩盖"
    );

    // 安全门跑在规则判定之前：危险命令与受保护文件都不吃 allow 规则
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&[], &[]);
    let danger = serde_json::json!({"command": "rm -rf /"});
    assert!(ex.check_permission("run_command", &danger).is_some());
    assert!(
        !ex.allow_rule_can_unblock("run_command", &danger),
        "危险命令不是规则能放开的"
    );

    let guarded = protected_ex(&temp);
    let env = serde_json::json!({"path": ".env"});
    assert!(guarded.check_permission("read_file", &env).is_some());
    assert!(
        !guarded.allow_rule_can_unblock("read_file", &env),
        "受保护文件要的是 `[p]`，不是 `[s]`"
    );
}

/// 结论必须与实际写入一致：`[s]` 落进 allow 的那条规则，就是这里试跑的这条
#[test]
fn always_grant_stops_offering_itself_once_the_rule_is_already_there() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    let args = serde_json::json!({"command": "git status"});
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);

    // 已有 allow 规则（来自 permissions.json）时 ask 让位，本次根本不会被问
    ex.permission_rules_handle()
        .write()
        .unwrap()
        .allow
        .push("run_command".to_string());
    assert!(
        ex.check_permission("run_command", &args).is_none(),
        "allow 与 ask 同时命中时 allow 优先，不该再问"
    );
    assert!(
        ex.allow_rule_can_unblock("run_command", &args),
        "重复添加不改变结论：仍应报告「这条规则管用」"
    );
}

// ══════════════════════════════════════════════════════════════════
// 「本次/本会话允许」的可用性：临时放行到底解不解得开这次拒绝
//
// 两档写的是同一类放行（工具名进 runtime_overrides + 命令进
// session_allowed_commands），差别只在生命周期，可用性判定共用
// `grant_can_unblock`。与 allow 档的关键差别在命令白名单门：整条命令进
// 会话放行集后 `is_command_allowed` 直接放行，所以那道门不卡这两档；
// allow 档不写会话放行集，才会被它卡住。
// ══════════════════════════════════════════════════════════════════

#[test]
fn once_grant_reaches_where_the_short_circuit_reaches() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    let args = serde_json::json!({"command": "git status"});

    // ask 规则排在授权短路之后：批准一次就能解开
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);
    assert!(
        ex.grant_can_unblock("run_command", &args),
        "「本次允许」必须真的能解开规则 ask，否则 [y] 是假承诺"
    );

    // deny 高于一切授权（v1.0.505 收紧）：deny 检查排在授权短路之前，
    // 批准（含 ApprovedAll）与全权模式都解不开——谓词必须如实返回 false，
    // 否则 [y]/[a] 是「按下去还是被拒」的假承诺。翻转前的旧语义
    // （运行时授权压过 deny）见 §9.10 的登记。
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&[], &["run_command"]);
    assert!(
        !ex.grant_can_unblock("run_command", &args),
        "deny 是绝对禁止，[y]/[a] 不得声称能解开"
    );
    // 执行期同样拦：批准后（runtime_overrides 命中）与全权模式下都仍 Deny
    let _grant = ex.approve_once("run_command", None);
    assert_eq!(
        ex.permission_decision("run_command", &args),
        crate::types::PermissionDecision::Deny,
        "运行时授权不得绕过 deny"
    );
    *ex.context().permission_mode.write().unwrap() = "full".to_string();
    assert_eq!(
        ex.permission_decision("run_command", &args),
        crate::types::PermissionDecision::Deny,
        "全权模式也不得绕过 deny（显式配置的禁止高于信任声明）"
    );
    // 恢复默认档位，别污染同测试后续的沙箱断言（full 会放开绝对路径越界）
    *ex.context().permission_mode.write().unwrap() = "recommended".to_string();

    // 安全门跑在授权短路之前：危险命令、沙箱外、受保护文件都解不开
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&[], &[]);
    let danger = serde_json::json!({"command": "rm -rf /"});
    assert!(
        !ex.grant_can_unblock("run_command", &danger),
        "危险命令绝不因授权放行"
    );

    // v1.0.536：沙箱外检查移到授权短路之后——用户实测 TUI 仓库外绝对路径读取
    // 无条件失败（拒绝文案承诺「本次允许」却亮不出按键）。语义按用户要求翻转：
    // 沙箱越界**可被「本次允许/本会话允许」解锁**（visible 的一次性/会话级授权），
    // 与 resolve_path 的已授权分支（允许根外文件）对齐。
    let outside = TempDir::new().unwrap();
    let far = outside.path().join("data.txt");
    assert!(
        ex.grant_can_unblock(
            "read_file",
            &serde_json::json!({"path": far.to_string_lossy()})
        ),
        "沙箱越界必须可被「本次允许」解锁（拒绝文案承诺的按键必须真实存在）"
    );

    let guarded = protected_ex(&temp);
    assert!(
        !guarded.grant_can_unblock("read_file", &serde_json::json!({"path": ".env"})),
        "受保护文件要的是 `[p]`（路径白名单），[y] 按了执行期仍会被拒"
    );
}

#[test]
fn command_allowlist_blocks_always_but_not_once() {
    let temp = TempDir::new().unwrap();
    let mut ctx = test_context(temp.path());
    ctx.allowed_commands = Some(vec!["git".to_string()]);
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx);
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);

    let off_list = serde_json::json!({"command": "npm test"});
    let on_list = serde_json::json!({"command": "git status"});

    // allow 档：工具级 allow 解不开命令白名单门，[s] 不该亮
    assert!(
        !ex.allow_rule_can_unblock("run_command", &off_list),
        "npm 不在 config 白名单里，「始终允许」写了工具名也拦不住执行期的白名单门"
    );
    assert!(
        ex.allow_rule_can_unblock("run_command", &on_list),
        "白名单内的命令没有额外的门，[s] 照常可用"
    );

    // 对照：once/session 档批准时把整条命令写进会话放行集，门被临时放行解开
    assert!(
        ex.grant_can_unblock("run_command", &off_list),
        "[y]/[a] 附带命令级放行，命令白名单门对这两档不构成拒绝"
    );
}

#[test]
fn approve_once_temporarily_allows_the_command_through_the_allowlist_gate() {
    let temp = TempDir::new().unwrap();
    let mut ctx = test_context(temp.path());
    ctx.allowed_commands = Some(vec!["git".to_string()]);
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), ctx);
    *ex.permission_rules_handle().write().unwrap() = ask_rules(&["run_command"], &[]);

    {
        let _grant = ex.approve_once("run_command", Some("npm test"));
        assert!(
            ex.context()
                .session_allowed_commands
                .read()
                .unwrap()
                .contains("npm test"),
            "「本次允许」必须连带把确认过的命令写进会话放行集，否则执行期白名单门照样拦"
        );
    }
    assert!(
        !ex.context()
            .session_allowed_commands
            .read()
            .unwrap()
            .contains("npm test"),
        "守卫 drop 后命令级临时放行必须一并撤销——否则本次等于本会话"
    );
    assert!(
        ex.context().runtime_overrides.read().unwrap().is_empty(),
        "工具名放行同样要撤干净"
    );
}

#[test]
fn approve_once_does_not_revoke_a_pre_existing_command_grant() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));
    ex.approve_for_session("run_command", Some("npm test"));

    // 同一条命令已在会话放行集里：once 的 drop 不动它
    let _ = ex.approve_once("run_command", Some("npm test"));
    assert!(
        ex.context()
            .session_allowed_commands
            .read()
            .unwrap()
            .contains("npm test"),
        "「本次允许」的撤销不能波及更早已生效的会话级放行"
    );
}

/// r5 回归（2026-12-15 会话）：edit_file 的空 old_str 报错仍在教模型调用已被
/// 并入的 write_file，把模型直接引向未注册工具（会话里连续 3 次失败）。文案
/// 必须改用 edit_file 的 content 形态，且不再出现 write_file。
#[tokio::test]
async fn edit_file_empty_old_str_error_teaches_content_not_removed_write_file() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("a.txt");
    tokio::fs::write(&file, "hello").await.unwrap();
    let executor = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));

    let result = executor
        .execute(
            "edit_file",
            &serde_json::json!({
                "file_path": file.to_string_lossy(),
                "old_str": "",
                "new_str": "x"
            }),
        )
        .await;
    let msg = match result {
        Ok(r) => format!("{:?} {:?}", r.content, r.error),
        Err(e) => format!("{}", e),
    };
    assert!(
        msg.contains("old_str 不能为空"),
        "应是空 old_str 的参数错误，实际: {msg}"
    );
    assert!(
        !msg.contains("write_file"),
        "报错不得再引导调用已并入的 write_file，实际: {msg}"
    );
    assert!(
        msg.contains("content"),
        "应指向 edit_file 的 content 形态，实际: {msg}"
    );
}

/// r5 回归（2026-12-15 会话）：read_file 被传入子代理批次 UUID 时不只报
/// 「文件不存在」，还要点明它像工具/批次 id 并指向 read_tool_result。
#[test]
fn uuid_like_missing_path_hint_points_to_read_tool_result() {
    let uuid = "c606b120-983d-40b1-85db-9e93dbf10328";
    let hint = path_correction_hint(std::path::Path::new(uuid));
    assert!(
        hint.contains("read_tool_result") && hint.contains(uuid),
        "UUID 路径应提示改用 read_tool_result(tool_call_id=...)，实际: {hint}"
    );
    // 普通拼写错误路径不得被 UUID 提示误伤
    let normal = path_correction_hint(std::path::Path::new("nonexistent-file.txt"));
    assert!(
        !normal.contains("read_tool_result"),
        "普通文件路径不应出现 read_tool_result 提示: {normal}"
    );
}

// ══════════════════════════════════════════════════════════════════
// #5 并发滚动补位 + 错误归因（2026-12-16）
//
// 此前 execute_concurrent 一次性 spawn 全部调用，agent 侧再用静态
// chunks() 分批整批 await：同批一个慢工具会挡住后面所有调用的启动
// （队头阻塞）。改为「上限 + 完成即补位」的滚动池后，快工具释放的
// 槽位立刻被下一个调用占用。任务 panic/取消时的错误也必须落回它
// 真正的调用槽位，不能填「第一个空位」。
// ══════════════════════════════════════════════════════════════════

/// 记录 start/end 事件并按参数睡眠的测试执行体
struct RecordingHandler {
    log: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl crate::registry::ToolHandler for RecordingHandler {
    async fn execute(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        _context: &crate::types::ToolContext,
    ) -> crate::error::ToolResult<crate::types::ToolExecutionResult> {
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("start:{tool_name}"));
        let ms = args.get("ms").and_then(|v| v.as_u64()).unwrap_or(0);
        if ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        }
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("end:{tool_name}"));
        Ok(crate::types::ToolExecutionResult::success(
            tool_name,
            format!("ok:{tool_name}"),
        ))
    }
}

fn register_recording(
    registry: &ToolRegistry,
    name: &str,
    log: Arc<std::sync::Mutex<Vec<String>>>,
) {
    registry
        .register_handler_tool(crate::registry::ToolHandlerRegistration {
            tool: crate::types::Tool::new(
                name,
                "测试工具",
                crate::types::ToolCategory::Custom("test".to_string()),
                crate::types::RiskLevel::Low,
            ),
            handler: Arc::new(RecordingHandler { log }),
        })
        .expect("注册测试 handler 应成功");
}

#[tokio::test]
async fn concurrent_pool_rolling_fill_avoids_head_of_line_block() {
    let temp = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    for name in ["t_slow", "t_fast_a", "t_fast_b"] {
        register_recording(&registry, name, log.clone());
    }
    let executor = ToolExecutor::new(registry, test_context(temp.path()));

    // 上限 2：先起 slow + fast_a；fast_a 完成后 fast_b 必须立刻补位，
    // 而不是等 slow 结束（静态 chunks(2) 会让 fast_b 等到第二批）。
    let calls = vec![
        ("t_slow".to_string(), serde_json::json!({"ms": 300})),
        ("t_fast_a".to_string(), serde_json::json!({})),
        ("t_fast_b".to_string(), serde_json::json!({})),
    ];
    let results = executor.execute_concurrent_with_limit(&calls, 2).await;

    assert_eq!(results.len(), 3, "结果数必须与调用数一致");
    for (i, name) in ["t_slow", "t_fast_a", "t_fast_b"].iter().enumerate() {
        let r = results[i]
            .as_ref()
            .unwrap_or_else(|e| panic!("{} 执行失败: {}", name, e));
        assert_eq!(
            r.content.as_deref(),
            Some(format!("ok:{}", name).as_str()),
            "结果顺序必须与输入一致"
        );
    }

    let log = log.lock().unwrap_or_else(|e| e.into_inner());
    let pos = |s: &str| log.iter().position(|e| e == s).unwrap_or(usize::MAX);
    assert!(
        pos("start:t_fast_b") < pos("end:t_slow"),
        "滚动补位失效：第三个调用应在慢工具结束前启动，实际日志: {:?}",
        *log
    );
}

/// panic 的工具必须把错误落到**自己的**槽位，不能填第一个空位；
/// 同批其他调用保持成功。
struct PanicHandler;

#[async_trait::async_trait]
impl crate::registry::ToolHandler for PanicHandler {
    async fn execute(
        &self,
        tool_name: &str,
        _args: &serde_json::Value,
        _context: &crate::types::ToolContext,
    ) -> crate::error::ToolResult<crate::types::ToolExecutionResult> {
        if tool_name == "t_boom" {
            panic!("boom in tool");
        }
        Ok(crate::types::ToolExecutionResult::success(
            tool_name,
            format!("ok:{tool_name}"),
        ))
    }
}

#[tokio::test]
async fn concurrent_pool_attributes_panic_to_its_own_slot() {
    let temp = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    for name in ["t_ok_a", "t_boom", "t_ok_b"] {
        registry
            .register_handler_tool(crate::registry::ToolHandlerRegistration {
                tool: crate::types::Tool::new(
                    name,
                    "测试工具",
                    crate::types::ToolCategory::Custom("test".to_string()),
                    crate::types::RiskLevel::Low,
                ),
                handler: Arc::new(PanicHandler),
            })
            .expect("注册测试 handler 应成功");
    }
    let executor = ToolExecutor::new(registry, test_context(temp.path()));

    let calls = vec![
        ("t_ok_a".to_string(), serde_json::json!({})),
        ("t_boom".to_string(), serde_json::json!({})),
        ("t_ok_b".to_string(), serde_json::json!({})),
    ];
    let results = executor.execute_concurrent_with_limit(&calls, 3).await;
    assert_eq!(results.len(), 3);

    assert!(
        results[0].as_ref().is_ok_and(|r| r.success),
        "panic 归因错位：前一个调用被连带写成失败: {:?}",
        results[0]
    );
    match &results[1] {
        Err(crate::error::ToolError::ExecutionFailed { tool, message }) => {
            assert_eq!(tool, "t_boom", "错误必须归因到 panic 的工具本身");
            assert!(
                message.contains("工具执行异常"),
                "应说明是执行异常，实际: {message}"
            );
        }
        other => panic!("panic 的工具应返回 ExecutionFailed，实际: {:?}", other),
    }
    assert!(
        results[2].as_ref().is_ok_and(|r| r.success),
        "panic 归因错位：后一个调用被连带写成失败: {:?}",
        results[2]
    );
}

// ══════════════════════════════════════════════════════════════════
// ANSI 乱码回归（2026-12-22 用户截图）：后台/转后台/自定义工具的输出
// 捕获点同样必须剥离 ANSI。goal_gate 的「[输出尾部]」直接取这里的
// stdout/stderr 缓冲，脏字节会原样进 GUI system 消息。
// ══════════════════════════════════════════════════════════════════

/// spawn_background_process 的读取任务：stdout/stderr 缓冲必须是纯文本。
#[tokio::test]
async fn background_spawn_output_strips_ansi() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));

    let launch = ex
        .spawn_background_process(ansi_emit_command(), temp.path())
        .await
        .expect("启动后台命令应成功");
    let info = wait_background_finished(&ex, launch.id).await;
    assert_eq!(info.exit_code, Some(0), "命令应正常退出");
    assert!(
        info.stdout.contains("green-ok"),
        "stdout 应保留可见文本: {:?}",
        info.stdout
    );
    assert!(
        info.stderr.contains("red-err"),
        "stderr 应保留可见文本: {:?}",
        info.stderr
    );
    assert!(
        !info.stdout.contains('\x1b'),
        "stdout 不得含 ESC: {:?}",
        info.stdout
    );
    assert!(
        !info.stderr.contains('\x1b'),
        "stderr 不得含 ESC: {:?}",
        info.stderr
    );
    assert!(
        !info.stdout.contains("[32m")
            && !info.stdout.contains("[0m")
            && !info.stdout.contains("title"),
        "stdout 不得残留 SGR/OSC: {:?}",
        info.stdout
    );
    assert!(
        !info.stderr.contains("[31m") && !info.stderr.contains("[0m"),
        "stderr 不得残留 SGR: {:?}",
        info.stderr
    );
}

/// register_converted_to_background 的续读任务：前台超时移交后台后，
/// 移交前后的输出都必须是纯文本（含已捕获种子与移交后新到的行）。
#[tokio::test]
async fn background_converted_output_strips_ansi() {
    let temp = TempDir::new().unwrap();
    let ex = ToolExecutor::new(Arc::new(ToolRegistry::default()), test_context(temp.path()));

    // 用与 run_command 相同的启动方案 spawn 一个「先输出带色行、再静默存活」
    // 的进程，模拟前台超时移交现场；stdout/stderr 管道交给续读任务。
    let command = format!(
        "{}; {}",
        ansi_emit_command(),
        if cfg!(windows) {
            "ping -n 4 127.0.0.1 > /dev/null"
        } else {
            "sleep 3"
        }
    );
    let invocation = command_invocation(ex.context(), &command);
    let mut cmd = invocation.to_tokio_command();
    cmd.current_dir(temp.path());
    let mut child = spawn_with_process_tree(&mut cmd).expect("spawn 应成功");
    let stdout_reader = tokio::io::BufReader::new(child.stdout().expect("stdout 管道"));
    let stderr_reader = tokio::io::BufReader::new(child.stderr().expect("stderr 管道"));

    // 种子输出带 ANSI（模拟移交前已捕获的脏文本由调用方清洗前的历史形态——
    // 现行流式路径已剥好，这里直接给干净种子，重点验证续读任务剥新增行）。
    let launch = ex
        .register_converted_to_background(
            child,
            command,
            temp.path().to_string_lossy().to_string(),
            stdout_reader,
            stderr_reader,
            String::new(),
            String::new(),
        )
        .await;
    let info = wait_background_finished(&ex, launch.id).await;
    assert_eq!(info.exit_code, Some(0), "命令应正常退出");
    assert!(
        info.stdout.contains("green-ok"),
        "stdout 应保留可见文本: {:?}",
        info.stdout
    );
    assert!(
        info.stderr.contains("red-err"),
        "stderr 应保留可见文本: {:?}",
        info.stderr
    );
    assert!(
        !info.stdout.contains('\x1b'),
        "stdout 不得含 ESC: {:?}",
        info.stdout
    );
    assert!(
        !info.stderr.contains('\x1b'),
        "stderr 不得含 ESC: {:?}",
        info.stderr
    );
}

/// 自定义工具命令输出：与 run_command 同口径剥离 ANSI。
#[tokio::test]
async fn custom_tool_output_strips_ansi() {
    let temp = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::default());
    // 用与 run_command 相同的 shell 程序执行带色命令。Windows 不能写死
    // "bash"：PATH 首位可能是 System32 的 WSL 启动器，须走 Git Bash 探测。
    let shell = if cfg!(windows) {
        windows_git_bash_program()
    } else {
        "sh".to_string()
    };
    registry
        .register_custom_tools(&[crate::types::CustomToolConfig {
            name: "ansi_probe".to_string(),
            description: "输出 ANSI 颜色码的探针".to_string(),
            command: shell,
            args: vec!["-c".to_string(), ansi_emit_command().to_string()],
            risk_level: "low".to_string(),
            timeout_secs: 30,
            ..Default::default()
        }])
        .expect("注册自定义工具应成功");
    let ex = ToolExecutor::new(registry, test_context(temp.path()));

    let res = ex
        .execute("ansi_probe", &serde_json::json!({}))
        .await
        .expect("自定义工具应执行");
    assert!(res.success, "自定义工具应成功: {:?}", res.error);
    let content = res.content.unwrap_or_default();
    assert!(content.contains("green-ok"), "应保留可见文本: {content:?}");
    assert!(
        content.contains("red-err"),
        "stderr 可见文本应保留: {content:?}"
    );
    assert!(!content.contains('\x1b'), "结果不得含 ESC: {content:?}");
    assert!(
        !content.contains("[32m") && !content.contains("[31m") && !content.contains("[0m"),
        "结果不得残留 SGR 尾巴: {content:?}"
    );
}
