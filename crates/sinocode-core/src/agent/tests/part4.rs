// =============================================================================
// SinoCode Core - Agent Loop: 后台看护阈值与输出重定向识别单测
// =============================================================================
//
// 从 part2.rs 拆出（v1.0.640）：part2 超过测试文件 8000 行上限。
// 这里只放后台看护的纯函数口径测试，不依赖 AgentLoop 实例，故不引入 super::*。

/// 压缩归档必须只包含**真正被移除**的可展示消息。
///
/// 旧实现把压缩前的整段历史快照当归档下发：保留段既留在压缩后的权威历史、
/// 又重复进展示归档，TUI 展示下标随之漂移——本轮创建的卡片 `msg_index` 偏大，
/// 轮末 `MessagesSynced` 替换后漂到后面的收尾总结消息下（实测：总结里凭空出现
/// 一次 `search_files` 调用卡片）。
#[test]
fn test_compaction_archive_reports_only_removed_messages() {
    use crate::agent::CompactionArchivedMsg;
    use sinocode_models::types::{ChatMessage, FunctionCall, ToolCall};

    let call = |id: &str, name: &str| ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: "{}".to_string(),
        },
    };
    let before = vec![
        ChatMessage::user("旧问题"),
        ChatMessage::assistant("旧回答"),
        ChatMessage::user("本轮任务"),
        ChatMessage::assistant_with_tools("", vec![call("c1", "search_files")]),
        ChatMessage::tool_result("c1", "命中 3 个文件"),
    ];
    // 压缩后：旧前缀进摘要，保留段原样留在权威历史
    let after = vec![
        ChatMessage::system("[已压缩历史摘要] 旧问题/旧回答"),
        ChatMessage::user("本轮任务"),
        ChatMessage::assistant_with_tools("", vec![call("c1", "search_files")]),
        ChatMessage::tool_result("c1", "命中 3 个文件"),
    ];

    let archived = CompactionArchivedMsg::removed_between(&before, &after);
    let texts: Vec<String> = archived.iter().map(|m| m.content.as_text()).collect();
    assert_eq!(
        texts,
        vec!["旧问题".to_string(), "旧回答".to_string()],
        "只有被折进摘要的旧消息才该归档，保留段重复归档会让卡片下标漂移"
    );

    // 压缩收尾会裁剪保留段正文（保留头尾片段 + 截断说明）：裁剪后的同一条消息
    // 仍算「保留」，不得再归档。
    let truncated_before = vec![
        ChatMessage::user("旧问题"),
        ChatMessage::user("本轮任务"),
        ChatMessage::assistant("长回答".repeat(200)),
    ];
    let truncated_after = vec![
        ChatMessage::system("[已压缩历史摘要] 旧问题"),
        ChatMessage::user("本轮任务"),
        ChatMessage::assistant(format!(
            "{}\n\n[...中段已截断以控制上下文，完整内容见会话摘要...]\n\n{}",
            "长回答".repeat(50),
            "长回答".repeat(50)
        )),
    ];
    let archived = CompactionArchivedMsg::removed_between(&truncated_before, &truncated_after);
    let texts: Vec<String> = archived.iter().map(|m| m.content.as_text()).collect();
    assert_eq!(
        texts,
        vec!["旧问题".to_string()],
        "裁剪改写过的保留段不得重复归档，只归档真正消失的旧消息"
    );

    // 保留段为空（全量折叠）：整段可展示历史都进归档。
    let archived = CompactionArchivedMsg::removed_between(&before, &[]);
    assert_eq!(archived.len(), 4, "全部折叠时 user/assistant 都要归档");
}

/// 压缩收尾会改写保留段（剥离 `<summary-start>`、清空/降级 `tool_calls`），
/// 改写后的保留项仍须被认领为「保留」，否则会再次产生重复归档与下标漂移。
#[test]
fn test_compaction_archive_handles_rewritten_retained_messages() {
    use crate::agent::CompactionArchivedMsg;
    use sinocode_models::types::{ChatMessage, FunctionCall, ToolCall};

    let call = |id: &str, name: &str| ToolCall {
        id: id.to_string(),
        call_type: "function".to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: "{}".to_string(),
        },
    };
    let before = vec![
        ChatMessage::user("真正被移除的旧问题"),
        ChatMessage::assistant("<summary-start>\n旧总结\n<summary-end>\n收尾正文"),
        ChatMessage::assistant_with_tools("工具前正文", vec![call("c1", "read_file")]),
        ChatMessage::assistant_with_tools("", vec![call("c2", "search_files")]),
        ChatMessage::user("本轮任务"),
    ];
    let after = vec![
        ChatMessage::system("[已压缩历史摘要] 真正被移除的旧问题"),
        // enforce_context_ceiling 第 2 级剥离自产摘要块后的保留项
        ChatMessage::assistant("收尾正文"),
        // normalize_compact_tail_pairing 清空 tool_calls 后的保留项
        ChatMessage::assistant("工具前正文"),
        // enforce_context_ceiling 第 4 级降级占位后的保留项
        ChatMessage::assistant("[早期工具调用（结果消息已保留在尾部）] "),
        ChatMessage::user("本轮任务"),
    ];
    let archived = CompactionArchivedMsg::removed_between(&before, &after);
    let texts: Vec<String> = archived.iter().map(|m| m.content.as_text()).collect();
    assert_eq!(
        texts,
        vec!["真正被移除的旧问题".to_string()],
        "被改写过的保留段不得重复归档"
    );

    // 真正被移除的空正文工具调用消息，不能借用后面保留的空 assistant 逃过归档。
    let before2 = vec![
        ChatMessage::assistant_with_tools("", vec![call("c-old", "read_file")]),
        ChatMessage::assistant(""),
    ];
    let after2 = vec![ChatMessage::assistant("")];
    let archived = CompactionArchivedMsg::removed_between(&before2, &after2);
    assert_eq!(
        archived.len(),
        1,
        "只保留一条空 assistant 时旧工具调用仍被移除"
    );
    assert_eq!(
        archived[0].tool_calls.as_ref().unwrap()[0].id,
        "c-old",
        "归档的应是被移除的工具调用消息"
    );
}

/// 后台看护静默容忍必须是 60 分钟（60 × 60s）。
/// 发版/构建类命令常把输出重定向到文件，捕获缓冲恒为 0；10 分钟阈值
/// 曾在 v1.0.639 发布时把健康的 publish.ps1 误判卡死并 kill。放宽到 60 分钟
/// 以覆盖旧机器上单线程编译等慢速构建。
#[test]
fn test_background_watchdog_silence_tolerance_is_60_minutes() {
    use crate::agent::goal_gate::{
        background_watchdog_silent_limit_reached, BACKGROUND_WATCH_MAX_SILENT_CHECKS,
        BACKGROUND_WATCH_POLL_INTERVAL_SECS,
    };

    assert_eq!(BACKGROUND_WATCH_POLL_INTERVAL_SECS, 60);
    assert_eq!(BACKGROUND_WATCH_MAX_SILENT_CHECKS, 60);
    assert_eq!(
        BACKGROUND_WATCH_MAX_SILENT_CHECKS as u64 * BACKGROUND_WATCH_POLL_INTERVAL_SECS,
        60 * 60,
        "静默容忍须为 60 分钟，防止旧机器慢编译的发版命令被误杀"
    );
    for checks in 0..BACKGROUND_WATCH_MAX_SILENT_CHECKS {
        assert!(
            !background_watchdog_silent_limit_reached(checks),
            "第 {} 次静默不应触发 kill",
            checks
        );
    }
    assert!(background_watchdog_silent_limit_reached(
        BACKGROUND_WATCH_MAX_SILENT_CHECKS
    ));
}

/// 输出重定向识别：只取真正的文件目标，不能把 `2>&1` 或引号内的 `>` 当目标。
/// 这是「重定向命令不再因捕获缓冲恒为 0 被误杀」的前置条件。
#[test]
fn test_redirected_output_path_recognizes_shell_redirection() {
    use crate::agent::goal_gate::redirected_output_path;

    assert_eq!(
        redirected_output_path(
            "pwsh scripts/publish.ps1 -Version 1.0.639 > .sinocode/publish-639.log 2>&1"
        ),
        Some(".sinocode/publish-639.log".to_string()),
        "发布命令的重定向目标必须被识别"
    );
    assert_eq!(
        redirected_output_path(r"cmd >> C:\logs\x.log 2>&1"),
        Some(r"C:\logs\x.log".to_string()),
        "追加模式 >> 同样要识别"
    );
    assert_eq!(
        redirected_output_path(r#"cmd > "C:\my log\file.log""#),
        Some(r"C:\my log\file.log".to_string()),
        "带引号的含空格路径要去掉引号"
    );
    assert_eq!(
        redirected_output_path("cmd >file"),
        Some("file".to_string()),
        "无空格的紧邻写法也要识别"
    );
    assert_eq!(
        redirected_output_path("cmd 2>&1"),
        None,
        "2>&1 是 fd 复制，不是文件目标"
    );
    assert_eq!(
        redirected_output_path(r#"echo "a > b""#),
        None,
        "引号内的 > 不是重定向"
    );
    assert_eq!(
        redirected_output_path("cargo test --workspace"),
        None,
        "普通命令没有重定向目标"
    );
    assert_eq!(
        redirected_output_path("cmd >"),
        None,
        "脱靶的重定向不能返回空路径"
    );
}

/// 验收命令归类：只有拿到 `exit_code` 才能判通过/失败。
///
/// 这是 P1 自审发现的坑：`run_command` 对非 0 退出也返回 `success: true`
/// （退出码只在 details 里），被自动转后台时更是 `exit_code: null` +
/// `background: true`。若以 `success` 为准则，后台命令会被误判成验收通过。
#[test]
fn test_acceptance_command_classification_uses_exit_code() {
    use crate::agent::goal_gate::{classify_acceptance_command, AcceptanceCommandOutcome};
    use sinocode_tools::error::ToolError;
    use sinocode_tools::types::ToolExecutionResult;

    let with_exit = |code: i64, background: bool| {
        ToolExecutionResult::success("run_command", "out").with_details(serde_json::json!({
            "kind": "command",
            "exit_code": code,
            "background": background,
        }))
    };

    assert_eq!(
        classify_acceptance_command("cargo test", &Ok(with_exit(0, false))),
        AcceptanceCommandOutcome::Passed,
        "退出码 0 才算验收通过"
    );
    assert_eq!(
        classify_acceptance_command("cargo test", &Ok(with_exit(1, false))),
        AcceptanceCommandOutcome::Failed("命令 `cargo test`：退出码 1".to_string()),
        "非 0 退出码必须判失败（success 字段此时仍为 true，不能作依据）"
    );

    // 被转入后台：进程还在跑，没有退出码，绝不能算通过。
    let backgrounded =
        ToolExecutionResult::success("run_command", "已转后台").with_details(serde_json::json!({
            "kind": "command",
            "exit_code": null,
            "background": true,
        }));
    match classify_acceptance_command("long_build", &Ok(backgrounded)) {
        AcceptanceCommandOutcome::Unverified(msg) => {
            assert!(msg.contains("后台"), "应说明被转后台: {msg}");
        }
        other => panic!("转后台必须判「无法确认」而非通过/失败，得到 {other:?}"),
    }

    // 审批被拒：命令根本没执行，重试只会撞同一堵墙，且不能算失败（模型无可修）。
    match classify_acceptance_command(
        "deploy",
        &Err(ToolError::RequiresApproval("需要审批".to_string())),
    ) {
        AcceptanceCommandOutcome::Unverified(msg) => {
            assert!(msg.contains("审批"), "应说明需要审批: {msg}");
        }
        other => panic!("审批被拒必须判「无法确认」，得到 {other:?}"),
    }
    match classify_acceptance_command(
        "deploy",
        &Err(ToolError::PermissionDenied("策略拒绝".to_string())),
    ) {
        AcceptanceCommandOutcome::Unverified(_) => {}
        other => panic!("权限拒绝必须判「无法确认」，得到 {other:?}"),
    }

    // 执行器报错、没有退出码：同样无法确认。
    match classify_acceptance_command(
        "x",
        &Ok(ToolExecutionResult::failure(
            "run_command",
            "执行器内部错误",
        )),
    ) {
        AcceptanceCommandOutcome::Unverified(msg) => {
            assert!(msg.contains("执行器内部错误"), "应带上原始错误: {msg}");
        }
        other => panic!("无退出码的失败结果必须判「无法确认」，得到 {other:?}"),
    }
}

/// 看护 kill 分支不得再走整轮错误事件通路：前端收到 error 会把后台命令失败
/// 当成「任务中断」，在输入框上方渲染粗体黄字横幅，且该提示不进聊天记录。
/// 失败只允许经 `AsyncToolOutcome::failure` 回填成普通 tool_result。
#[test]
fn test_background_watchdog_kill_does_not_emit_turn_error() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/agent/goal_gate.rs"
    ))
    .expect("goal_gate.rs 应可读");
    let start = src
        .find("if background_watchdog_silent_limit_reached(silent_checks) {")
        .expect("应存在静默超限判定分支");
    let kill = src[start..]
        .find("let _ = executor.kill_background_process(bg_id).await;")
        .expect("应存在 kill 调用")
        + start;
    let branch = &src[start..kill];

    assert!(
        !branch.contains("AgentStreamEvent::Error"),
        "kill 分支不能再发 Error 事件，否则前端会把后台命令失败误当作整轮中断"
    );
    assert!(
        !branch.contains("publish_error"),
        "kill 分支不能再 publish_error，否则会出现显眼横幅且提示不进聊天记录"
    );
    assert!(
        src[kill..].contains("AsyncToolOutcome::failure(msg)"),
        "失败必须以 tool_result 回填，保证提示进入聊天记录"
    );
}
