// =============================================================================
// SinoCode Core - Agent Loop: 后台看护阈值与输出重定向识别单测
// =============================================================================
//
// 从 part2.rs 拆出（v1.0.640）：part2 超过测试文件 8000 行上限。
// 这里只放后台看护的纯函数口径测试，不依赖 AgentLoop 实例，故不引入 super::*。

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
