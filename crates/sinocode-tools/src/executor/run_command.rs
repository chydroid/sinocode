// =============================================================================
// SinoCode Tools - 工具执行器：run_command 与子代理并行执行
// =============================================================================

use super::*;

/// `cmdkey /delete` 必须在同一条命令链里先出现 `cmdkey /list`。
///
/// 会话 A 实证：模型先删了两条可用凭据，再凭猜测写新凭据，用户被锁在门外。
/// 这里做**无状态**前置（不追溯上一次调用）：简单、可预测，且足以避免"盲删"。
fn cmdkey_delete_without_list(command: &str) -> bool {
    let lower = command.to_lowercase();
    let Some(del) = lower.find("cmdkey /delete") else {
        return false;
    };
    !lower[..del].contains("cmdkey /list")
}

/// 常见「命令形态写错」的定向诊断。
///
/// 这些报错的原始 stderr 只说"参数不认识"，模型不知道下一步该写什么，实测
/// 会反复重试同一条错误命令：2026-11-30 09:38 会话里 `cargo test --lib`（包
/// 只有 bin）、`cargo clean --tests`、把用例名塞进 `--test` 各错一次。
/// 把正确形态直接写进工具结果，让模型一次改对。
fn command_form_hint(output: &str) -> Option<&'static str> {
    let lower = output.to_lowercase();
    if lower.contains("no library targets found in package") {
        return Some(
            "[命令形态提示] 该包没有 lib target（只有 bin / 集成测试）。\
             过滤用例用位置参数：`cargo test -p <包名> <用例名过滤>`；\
             指定二进制目标用 `cargo test -p <包名> --bin <bin名>`。不要加 `--lib`。",
        );
    }
    if lower.contains("unexpected argument '--tests'") {
        return Some(
            "[命令形态提示] `cargo clean` 不接受 `--tests`。\
             只清理一个包用 `cargo clean -p <包名>`。",
        );
    }
    if lower.contains("usage: cargo")
        && lower.contains("test [options]")
        && lower.contains("unexpected argument")
    {
        return Some(
            "[命令形态提示] `--test` 后面只能跟集成测试目标名，不是用例名。\
             过滤用例请用位置参数：`cargo test -p <包名> <用例名过滤>`。",
        );
    }
    None
}

fn with_command_form_hint(content: String) -> String {
    match command_form_hint(&content) {
        Some(hint) => format!("{content}\n{hint}"),
        None => content,
    }
}

/// 会话 2026-12-16（图标设计）实证：模型把 deferred 的 `spawn_image` 当成 shell
/// 命令执行（`spawn_image --prompt ...`），得到晦涩的 `command not found` 后
/// 又陷入 30+ 次 echo 占位循环。这里把首词精确匹配的误用直接纠正为
/// 「用工具调用」，避免把工具名塞进 shell。只匹配媒体工具名两个精确首词，
/// 不碰其它命令，避免误伤合法 shell 调用。
fn media_tool_as_shell_hint(command: &str) -> Option<&'static str> {
    let first = command.split_whitespace().next()?;
    let base = first.rsplit(['/', '\\']).next()?;
    let base = base.trim_end_matches([',', ';']);
    match base {
        "spawn_image" => Some(
            "[工具调用提示] `spawn_image` 是工具名，不是 shell 命令。\
             请直接发起 spawn_image 工具调用（参数 prompt/size/output_path），\
             不要用 run_command 执行 `spawn_image ...`；生图优先用项目内配置的生图模型工具。",
        ),
        "spawn_video" => Some(
            "[工具调用提示] `spawn_video` 是工具名，不是 shell 命令。\
             请直接发起 spawn_video 工具调用（参数 prompt/duration_secs），\
             不要用 run_command 执行 `spawn_video ...`；视频优先用项目内配置的视频模型工具。",
        ),
        _ => None,
    }
}

/// 主命令成功后再跑一条只读 `verify` 命令，并把 `expect` 比对结果并入回执。
///
/// 对标 DSH 文档的"每步写入后面紧跟读取同一键 + 期望值"：一次工具调用完成
/// "改 + 验"，且"值没改对"不再被当成成功。递归调用会剥掉 verify/expect，
/// 不会无限递归。
async fn apply_inline_verify(
    mut res: ToolExecutionResult,
    args: &serde_json::Value,
    context: &ToolContext,
    executor: &ToolExecutor,
) -> ToolResult<ToolExecutionResult> {
    let Some(verify) = args.get("verify").and_then(|v| v.as_str()) else {
        return Ok(res);
    };
    if !res.success {
        return Ok(res);
    }
    let mut vmap = serde_json::Map::new();
    vmap.insert(
        "command".to_string(),
        serde_json::Value::String(verify.to_string()),
    );
    if let Some(cwd) = args.get("cwd") {
        vmap.insert("cwd".to_string(), cwd.clone());
    }
    let vargs = serde_json::Value::Object(vmap);
    // async fn 直接自递归会让 future 无限大；Box::pin 打断（verify 参数已剥离，不会真递归）。
    let vres = Box::pin(execute_run_command(&vargs, context, executor)).await?;
    let out = vres.content.clone().unwrap_or_default();
    let exit_ok = vres
        .details
        .as_ref()
        .and_then(|d| d.get("exit_code"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        == 0;
    let ok = exit_ok
        && args
            .get("expect")
            .and_then(|v| v.as_str())
            .map(|e| out.contains(e))
            .unwrap_or(true);
    let existing = res.content.take().unwrap_or_default();
    res.content = Some(format!(
        "{}\n[verify] {} (命令: {})\n{}",
        existing,
        if ok { "PASS" } else { "FAIL" },
        verify,
        out
    ));
    res.success = res.success && ok;
    if !ok {
        // 关键：error 里必须带上真实输出。AgentLoop 失败回执只用 error_msg
        // 生成模型可见文本（build_tool_failure_content 不看 content），
        // 只写「输出不匹配」会让模型在完全没有证据的情况下盲试。
        let tail: String = out
            .chars()
            .rev()
            .take(2000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        res.error = Some(format!(
            "内联验证失败：输出不匹配或退出码非 0（verify: {verify}）。\n\
             [verify 输出]\n{tail}\n\
             请按输出修正后重跑，不要把失败当成功或只改测试文案。"
        ));
    }
    Ok(res)
}

/// 命令里是否调用了 `sinocode schedule`（任意子命令）。
///
/// 只做字面识别，不试图解析 shell 语法：误判的代价是给一条多出来的提示，
/// 漏判的代价是模型拿着「不认识 schedule 子命令」自行编近似方案。
fn mentions_sinocode_schedule(command: &str) -> bool {
    let lowered = command.to_ascii_lowercase();
    if !lowered.contains("sinocode") || !lowered.contains("schedule") {
        return false;
    }
    // 粗粒度定位：schedule 必须出现在 sinocode 之后（避免 "schedule ... sinocode" 之类
    // 巧合命中，虽然这种写法本身也不合理）。
    match lowered.find("sinocode") {
        Some(pos) => lowered[pos..].contains("schedule"),
        None => false,
    }
}

/// 旧版 CLI（< 1.0.624）没有 `schedule` 子命令。模型此时最爱做的三件事——
/// `Start-Sleep`、`schtasks`、后台进程——都无法持久化、不出现在任务面板，
/// 用户会以为任务建好了，到点却什么都没有。这是实测过的真实走偏路径。
///
/// 因此这里不靠 Skill 文档的软约束，而是在**工具结果里直接给出可执行的补救**：
/// 把随包 CLI 的绝对路径（若存在）和明确指令一起回给模型。工具结果一定被读到，
/// 比「请先探测」这种前置建议可靠。
fn schedule_cli_upgrade_hint(command: &str, stderr: &str, stdout: &str) -> Option<String> {
    if !mentions_sinocode_schedule(command) {
        return None;
    }
    // 只认「schedule 子命令不存在」这一种失败。其它失败（cron 表达式非法、
    // 任务名重复等）重跑同一条也不会好，给升级提示只会把模型带偏。
    let output = format!("{stderr}\n{stdout}").to_ascii_lowercase();
    // `bash: sinocode: command not found` 只提程序名、不提 schedule，
    // 因此这里不能再要求输出里出现 schedule —— 命令本身已经匹配过了。
    let missing_subcommand = output.contains("unrecognized subcommand")
        || output.contains("invalid subcommand")
        || output.contains("command not found")
        || output.contains("is not recognized as an internal or external command");
    if !missing_subcommand {
        return None;
    }
    let path_hint = crate::executor::bundled_cli_path()
        .map(|p| format!("随包 CLI：{}", p.display()))
        .unwrap_or_else(|| "随包 CLI：未找到（请让用户升级 CLI 或提供可执行文件路径）".to_string());
    Some(format!(
        "

[定时任务提示] 若上一条输出包含 `unrecognized subcommand 'schedule'` 或 `command not found`，说明命中的是旧版 sinocode（< 1.0.624），定时任务**没有创建成功**。
不要改用 Start-Sleep / schtasks / 后台进程等替代方案（它们不持久化、不出现在任务面板）。
{path_hint}
下一步：用上面给出的可执行文件绝对路径重跑同一条 `schedule` 命令；若没有该文件，如实告诉用户「当前 CLI 缺少 schedule 子命令，需要升级」，不要假装已创建。"
    ))
}

/// 当 context.output_callback 可用时，使用流式输出模式（spawn + 逐行读取），
/// 实时将 stdout/stderr 行通过回调发送；否则使用原来的 cmd.output() 等待全部输出。
pub(super) async fn execute_run_command(
    args: &serde_json::Value,
    context: &ToolContext,
    executor: &ToolExecutor,
) -> ToolResult<ToolExecutionResult> {
    let raw_command = get_string_arg(args, "command").map_err(|_| ToolError::InvalidArguments {
        tool: "run_command".to_string(),
        message: "缺少必需参数 command".to_string(),
    })?;

    // 自嵌套解包：`pwsh -Command "…"` 里的 $变量 会被外层 shell 先行展开成空串。
    // 命令本就由 pwsh 直接执行，这层嵌套没有意义，直接执行内层脚本。
    let (command, nested_shell_note) = match unwrap_self_nested_shell(raw_command, context) {
        Some(inner) => (
            std::borrow::Cow::Owned(inner),
            Some(
                "[提示] 已解包冗余的 `pwsh -Command \"…\"` 嵌套调用，直接在本 shell 中执行内层脚本。\
                 （嵌套时外层会先展开内层双引号里的 $变量，导致脚本被掏空。）\n"
                    .to_string(),
            ),
        ),
        None => (std::borrow::Cow::Borrowed(raw_command), None),
    };
    let command = command.as_ref();

    // 会话 2026-12-16（图标设计）实证：模型把 deferred 的 spawn_image 当成 shell
    // 命令，得到 command not found 后陷入 30+ 次 echo 占位循环。首词精确匹配时
    // 直接返回纠正提示，把晦涩的 command not found 换成可执行的「改用工具调用」。
    if let Some(hint) = media_tool_as_shell_hint(command) {
        return Ok(ToolExecutionResult::failure(
            "run_command",
            hint.to_string(),
        ));
    }

    // 凭据删除前置：必须先在同一条命令链里列出凭据，避免会话 A 那种"盲删"。
    if cmdkey_delete_without_list(command) {
        return Ok(ToolExecutionResult::failure(
            "run_command",
            "cmdkey /delete 前必须先在同一条命令链里执行 cmdkey /list。\
             正确形态: cmdkey /list | Select-String TERMSRV; cmdkey /delete:<实际目标>"
                .to_string(),
        ));
    }

    // 危险命令黑名单：灾难性命令（rm -rf /、format、裸设备写入等）硬拦截、绝不弹窗。
    // 必须先于白名单门校验，防止破坏性命令退化为用户审批弹窗。
    // 显式错误码 PERMISSION_DENIED：理由只回显首行，但兜底分类器仍可能从
    // 命令文本里的「参数/超时」字样误推 INVALID_ARGS/TIMEOUT（2026-12-10 会话）。
    if let Some(reason) = dangerous_command_reason_for_context(command, context) {
        return Ok(ToolExecutionResult::failure_with_code(
            "run_command",
            reason,
            "PERMISSION_DENIED",
        ));
    }

    // 检查命令白名单：对复合命令（含 &&、||、;、|）拆分后逐个校验，
    // 防止 `ls && rm -rf /` 类命令利用首词通过白名单后执行未授权命令。
    // 白名单未配置或命令已放行（配置白名单 / 会话级"本次允许"）→ 继续执行；
    // 否则返回 RequiresApproval，由上层汇入用户审批对话框（拒绝/本次允许/始终允许），
    // 绝不直接硬失败。
    if let Err(reason) = is_command_allowed(context, command) {
        return Err(ToolError::RequiresApproval(reason));
    }

    // 解析工作目录：默认项目根目录；显式传入的 cwd 若不存在（模型常传尚未创建的
    // 目标目录，或在切换上下文时误传了失效路径），若硬用会导致命令无法启动（"执行
    // 命令失败"）。此处回退到项目根目录并附加提示，保证命令仍能执行成功。
    let mut cwd_fallback_note = String::new();
    let cwd = match get_optional_string_arg(args, "cwd") {
        Some(p) => match resolve_path(p, context) {
            Ok(resolved) if resolved.is_dir() => resolved,
            Ok(resolved) => {
                let fallback = PathBuf::from(&context.working_dir);
                if resolved != fallback {
                    cwd_fallback_note = format!(
                        "[提示] 指定的工作目录 '{}' 不存在，已回退到项目根目录 '{}' 执行。\n",
                        resolved.display(),
                        fallback.display()
                    );
                }
                fallback
            }
            Err(_) => {
                let fallback = PathBuf::from(&context.working_dir);
                cwd_fallback_note = format!(
                    "[提示] 无法解析指定工作目录 '{}'，已回退到项目根目录 '{}' 执行。\n",
                    p,
                    fallback.display()
                );
                fallback
            }
        },
        None => PathBuf::from(&context.working_dir),
    };
    if let Some(note) = nested_shell_note {
        cwd_fallback_note.insert_str(0, &note);
    }

    // 命令执行超时：
    // 1. 优先使用本次调用传入的 timeout_ms（毫秒）
    // 2. 其次使用上下文中的 command_timeout_secs（秒）
    // 3. 最后回退到上下文默认 timeout_ms（毫秒）
    let explicit_timeout_ms = get_optional_u64_arg(args, "timeout_ms");
    // R15-DEEP-024: 显式拒绝 timeout_ms=0。
    // 0 在 Duration 语义上表示"立即超时"，命令几乎不会执行就被终止；
    // 用户传 0 通常是想表达"无超时"，但本工具不支持无超时（会导致进程可能永久挂起）。
    // 最小 100ms，避免误用导致命令未执行。
    if let Some(0) = explicit_timeout_ms {
        return Ok(ToolExecutionResult::failure(
            "run_command",
            "timeout_ms=0 不合法（0 表示立即超时，命令不会执行）。\
             请省略该参数使用默认超时，或传入大于 0 的毫秒数。"
                .to_string(),
        ));
    }
    // 上限 8 小时（28800s）：打包/编译/科学计算这类任务可能运行极久。
    // 超过上限的显式值钳制到上限，而不是报错浪费一轮模型往返；
    // 到点后仍是「移交后台继续跑」，不会终止进程。
    let explicit_timeout_ms = explicit_timeout_ms.map(clamp_run_command_timeout_ms);
    let effective_timeout = match explicit_timeout_ms {
        Some(ms) => std::time::Duration::from_millis(ms),
        None if context.command_timeout_secs > 0 => {
            std::time::Duration::from_secs(context.command_timeout_secs)
        }
        None => std::time::Duration::from_millis(context.timeout_ms),
    };
    // 非流式路径（无 output_callback，例如子代理/后台调用）的超时下限。
    //
    // 该路径用 `run_command_with_process_tree`（spawn_blocking 同步等待），到点只能
    // 硬杀进程树、无法像流式路径那样移交后台。此前上限 180 秒会让编译/科学计算
    // 在接近完成时被杀。现与流式路径统一：默认就有 8 小时窗口。
    //
    // 只对**默认值**（模型未显式传 timeout_ms）抬高下限，不动显式传值：
    // 模型明确要求短超时时属其本意，应予尊重。
    const NON_STREAMING_MIN_TIMEOUT_SECS: u64 = MAX_RUN_COMMAND_TIMEOUT_SECS;
    let effective_timeout = if explicit_timeout_ms.is_none() {
        effective_timeout.max(std::time::Duration::from_secs(
            NON_STREAMING_MIN_TIMEOUT_SECS,
        ))
    } else {
        effective_timeout
    };
    // 上下文默认值同样封顶 8 小时，避免配置里写入更大值绕过上限。
    let effective_timeout =
        effective_timeout.min(std::time::Duration::from_millis(MAX_RUN_COMMAND_TIMEOUT_MS));

    // 是否启用流式输出（默认 true，且需要 output_callback 可用）
    let stream_output = args.get("stream").and_then(|v| v.as_bool()).unwrap_or(true);

    // 检查是否启用 OS 级沙箱
    if let Some(ref os_sandbox_config) = context.os_sandbox_config {
        if os_sandbox_config.enabled {
            tracing::info!("OS 沙箱已启用，使用沙箱执行命令");
            // 沙箱接口只接受 argv；cmd 方言的原始引号无法安全表达，退回常规 shell。
            let (shell, shell_args) =
                command_invocation(context, command).into_argv(context, command);
            let shell_args: Vec<&str> = shell_args.iter().map(|s| s.as_str()).collect();

            let sandbox_started = std::time::Instant::now();
            // 沙箱分支不走下方的流式/进程树路径，必须自己把本次调用的有效超时
            // 交给沙箱配置，否则模型传的 timeout_ms 在开沙箱时被静默丢弃。
            // 用 min 保守合并已有配置，不把用户配置的更短壁钟超时放大。
            let mut sandbox_config = os_sandbox_config.clone();
            let eff_secs = (effective_timeout.as_secs().max(1).min(u32::MAX as u64)) as u32;
            sandbox_config.wall_clock_timeout_secs = Some(
                sandbox_config
                    .wall_clock_timeout_secs
                    .map_or(eff_secs, |c| c.min(eff_secs)),
            );
            let output = sinocode_sandbox::os_sandbox::execute_in_sandbox(
                &sandbox_config,
                &shell,
                &shell_args,
                &cwd,
            )
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "run_command".to_string(),
                message: format!("OS 沙箱执行失败: {}", e),
            })?;

            // 沙箱层只负责隔离与解码，不剥 ANSI；颜色码在此统一剥离，
            // 与常规/流式/后台路径同口径（否则 GUI system 消息出现 [39m 乱码）。
            let output = sinocode_sandbox::os_sandbox::SandboxOutput {
                stdout: crate::strip_ansi_escapes(&output.stdout),
                stderr: crate::strip_ansi_escapes(&output.stderr),
                ..output
            };

            let result_content = if output.exit_code == Some(0) {
                if output.stderr.is_empty() {
                    output.stdout
                } else {
                    format!("{}\n[stderr] {}", output.stdout, output.stderr)
                }
            } else if output.timed_out {
                "命令在 OS 沙箱中超时".to_string()
            } else {
                format!(
                    "命令退出码: {}\n[stdout] {}\n[stderr] {}",
                    output.exit_code.unwrap_or(-1),
                    output.stdout,
                    output.stderr
                )
            };

            return Ok(attach_command_contract(
                ToolExecutionResult::success(
                    "run_command",
                    with_command_form_hint(format!("{}{}", cwd_fallback_note, result_content)),
                ),
                output.exit_code,
                sandbox_started.elapsed().as_millis() as u64,
                false,
                None,
                false,
            ));
        }
    }

    // 常规执行（无 OS 沙箱）
    // 使用进程树隔离执行命令，Windows 通过 Job Object 保证超时后
    // 整个进程树（包括 cmd /C 派生的孙子进程）被可靠回收。

    // 根据操作系统与用户设置选择启动方案（Windows 默认 Git Bash，见
    // run_command_shell_for）；Windows + Git Bash 下命中 cmd.exe 方言时改走
    // cmd.exe，避免 MSYS 改写 `/x` 开关。
    let invocation = command_invocation(context, command);

    // 如果有流式输出回调且 stream_output 为 true，使用流式模式
    let has_output_callback = context
        .output_callback
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    if stream_output && has_output_callback {
        let mut res = execute_run_command_streaming(
            command,
            &cwd,
            explicit_timeout_ms.map(std::time::Duration::from_millis),
            &invocation,
            context,
            executor,
        )
        .await?;
        if !cwd_fallback_note.is_empty() {
            let note = cwd_fallback_note.clone();
            res.content = Some(match res.content.take() {
                Some(inner) => format!("{}{}", note, inner),
                None => note.trim_end().to_string(),
            });
        }
        return apply_inline_verify(res, args, context, executor).await;
    }

    // 非流式模式：使用进程树隔离执行命令，Windows 通过 Job Object 保证超时后
    // 整个进程树（包括 cmd /C 派生的孙子进程）被可靠回收。
    // M6: 调用前检查取消信号，避免启动新命令
    if context.cancellation_token.is_cancelled() {
        return Ok(ToolExecutionResult::failure(
            "run_command",
            "命令被用户取消（未执行）".to_string(),
        ));
    }
    // M6 加固：用 select! 监听取消信号，与流式路径行为对齐
    // 注意：run_command_with_process_tree 内部使用 spawn_blocking 同步等待，
    // 取消时 future 被 drop 但底层 spawn_blocking 任务会继续到完成（进程树在
    // timeout 后仍会被 Job Object 回收）。select! 让 Agent 立即响应取消。
    let (shell, cmd_args, raw_tail) = invocation.for_process_tree();
    let cmd_started = std::time::Instant::now();
    let cmd_result = tokio::select! {
        biased;
        _ = context.cancellation_token.cancelled() => {
            return Ok(ToolExecutionResult::failure(
                "run_command",
                "命令被用户取消（执行中，进程树将在超时后由 Job Object 回收）".to_string(),
            ));
        }
        r = crate::process_tree::run_command_with_process_tree_raw(
            &shell, &cmd_args, raw_tail.as_deref(), &cwd, effective_timeout
        ) => r,
    };
    let output = cmd_result.map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut {
            // timeout_message：明确毫秒单位
            // 避免模型把 timeout_ms 误当秒（如传 1000 以为 1000 秒）
            let secs = effective_timeout.as_secs_f64();
            let mut msg = format!(
                "命令执行超时 ({}ms, {:.1}s): {}",
                effective_timeout.as_millis(),
                secs,
                command
            );
            if effective_timeout.as_millis() <= 5000 {
                msg.push_str(
                    "。注意: timeout_ms 参数单位是毫秒而非秒。如需更长限制请传更大值（如 600000 = 10 分钟）或省略该参数使用默认超时。",
                );
            }
            ToolError::TimeoutError(msg)
        } else {
            ToolError::ExecutionFailed {
                tool: "run_command".to_string(),
                message: format!("执行命令失败: {}", e),
            }
        }
    })?;

    // 先尝试诊断行提取，不够再回退到 smart truncate
    let decoded_stdout = crate::strip_ansi_escapes(&crate::decode_output(&output.stdout));
    let decoded_stderr = crate::strip_ansi_escapes(&crate::decode_output(&output.stderr));
    let diagnostic = extract_diagnostic_lines(&decoded_stdout, 50_000);
    let stdout = if diagnostic.len() > 50_000 {
        truncate_output_smart(&diagnostic, 50_000)
    } else {
        diagnostic
    };
    let stderr = truncate_output_smart(&decoded_stderr, 10000);
    let exit_code = output.status.code().unwrap_or(-1);

    // 非流式路径没有 OutputSpool 落盘，截断后全量会永久丢失 —— 此处补一次落盘，
    // 让 `full_output_path` 与流式路径一样可用（子代理也走这条路径）。
    let stdout_truncated = stdout != decoded_stdout;
    let stderr_truncated = stderr != decoded_stderr;
    let spill_dir = spill_dir_for(context);
    let stdout_full_path = if stdout_truncated {
        super::output_spool::spill_text(&spill_dir, &decoded_stdout)
    } else {
        None
    };
    let stderr_full_path = if stderr_truncated {
        super::output_spool::spill_text(&spill_dir, &decoded_stderr)
    } else {
        None
    };

    let result_content = if output.status.success() {
        if stderr.is_empty() {
            stdout
        } else {
            format!("{}\n[stderr] {}", stdout, stderr)
        }
    } else {
        format!(
            "命令退出码: {}\n[stdout] {}\n[stderr] {}",
            exit_code, stdout, stderr
        )
    };

    // 即使命令执行失败（非零退出码），也返回成功的结果，将错误信息包含在内容中
    let mut content = format!("{}{}", cwd_fallback_note, result_content);
    content.push_str(&spill_note_for("stdout", stdout_full_path.as_deref()));
    content.push_str(&spill_note_for("stderr", stderr_full_path.as_deref()));
    let content = with_command_form_hint(content);

    let res = attach_command_contract(
        ToolExecutionResult::success("run_command", content),
        Some(exit_code),
        cmd_started.elapsed().as_millis() as u64,
        stdout_truncated || stderr_truncated,
        stdout_full_path.as_deref(),
        false,
    );
    apply_inline_verify(res, args, context, executor).await
}

/// `run_command` 单次执行的硬上限：8 小时（28800 秒）。
///
/// 打包/构建、全量测试、科学计算等任务可能运行很久；此前 180 秒/30 分钟级别的
/// 兜底会把仍在正常推进的命令判成"中断/长驻"，用户无从区分「任务出错」与
/// 「只是还没跑完」。此处把工具自身的执行窗口统一抬到 8 小时：
/// - 显式 `timeout_ms` 超过该值时钳制到上限（不报错浪费一轮往返）；
/// - 上下文默认值同样封顶，避免配置绕过；
/// - 到点仍按原语义「移交后台继续运行」，不终止进程。
pub(crate) const MAX_RUN_COMMAND_TIMEOUT_MS: u64 = 28_800_000;

/// 把显式 `timeout_ms` 钳制到 8 小时上限（0 已在上游拒绝）。
pub(crate) fn clamp_run_command_timeout_ms(ms: u64) -> u64 {
    ms.min(MAX_RUN_COMMAND_TIMEOUT_MS)
}

/// 同上，秒制（供非流式路径与前端阈值对齐）。
pub(crate) const MAX_RUN_COMMAND_TIMEOUT_SECS: u64 = 28_800;

/// 流式执行命令：使用 spawn + 逐行读取，实时通过回调发送输出
///
/// 前台执行总时长兜底（秒）：即使命令持续输出不触发"空闲超时"，只要在前台执行达到该
/// 界限且进程仍存活，就判定为长驻进程（模拟器/服务器/watch 等）自动转入后台返回，
/// 避免不退出的驻留进程无限阻塞整个 agent 循环直到任务级超时被误判为失败。
///
/// v1.0.648：180 → 28800 秒，与 `run_command` 的 8 小时执行上限对齐。
/// 长构建/科学计算在没有输出时不应被 3 分钟兜底踢进后台（那会让卡片提前结束、
/// 用时停止增长，看起来像任务已中断）；真正的常驻进程可显式用小 `timeout_ms`
/// 或 `run_in_background`，到点仍是移交后台而非终止。
pub(super) const MAX_FOREGROUND_WALL: u64 = MAX_RUN_COMMAND_TIMEOUT_SECS;

/// 前台执行总时长上限：模型显式传入的 `timeout_ms` 大过兜底值时以显式值为准。
///
/// `MAX_FOREGROUND_WALL` 是「不显式传超时也别把 agent 卡死」的兜底，它不该
/// 反过来架空模型明确表达的超时意图。此前两条判定同在 100ms tick 分支里，180 秒的
/// 兜底**先于**用户 timeout 命中，等于把显式 timeout 的上限压到 180 秒——
/// 【会话实证】session_202611042048359350000（2026-11-05 00:58）里 `cargo test`
/// 显式传了 `timeout_ms: 900000`，跑到 180 秒即被判定为"长驻进程"移交后台，模型
/// 只能改用 3 次额外调用去轮询后台日志，而它要的就是在前台拿到测试结果。
///
/// 非流式路径早已按「只抬默认值、不动显式传值」处理（见 `run_command` 中
/// NON_STREAMING_MIN_TIMEOUT_SECS 的注释），这里与它对齐同一口径。
/// 两条路径到点都只是移交后台、不终止进程，故放大上限不会造成进程泄漏；
/// 外层仍有 agent 超时兜底，不存在"前台无限阻塞"。
/// v1.0.648：兜底与显式上限统一为 8 小时。
pub(super) fn foreground_wall_cap(
    user_timeout: Option<std::time::Duration>,
) -> std::time::Duration {
    let floor = std::time::Duration::from_secs(MAX_FOREGROUND_WALL);
    user_timeout.map_or(floor, |t| t.max(floor))
}

/// 流式捕获的内存预算（v1.0.505，替代原 10MB/5MB 全量驻留）。
///
/// 此前 stdout/stderr 各按 10MB/5MB **整段留在内存**，而模型最终只看到
/// `truncate_output_smart` 后的 50KB/10KB —— 15MB 内存换来的仍是那 60KB，
/// 并发子代理各自叠加，且越过上限的输出**永久丢失、无从取回**。
///
/// 现改为「头部 + 滚动尾部」的有界累加器（`output_spool::OutputSpool`）：
/// 头部保留开头是因为构建/测试日志的第一处失败常在最前；尾部滚动是因为
/// 命令最新状态在末尾。越过 SPILL_AT 即逐字节全量落盘，模型可用 read_file
/// 分页取回完整输出。故 SPILL_AT 必须等于头尾预算之和，否则滚出的内容
/// 既不在内存也不在文件里（构造函数里有 debug_assert 兜住这条不变量）。
pub(super) const STDOUT_HEAD_BUDGET: usize = 128 * 1024;
pub(super) const STDOUT_TAIL_BUDGET: usize = 384 * 1024;
pub(super) const STDOUT_SPILL_AT: usize = STDOUT_HEAD_BUDGET + STDOUT_TAIL_BUDGET;
pub(super) const STDERR_HEAD_BUDGET: usize = 64 * 1024;
pub(super) const STDERR_TAIL_BUDGET: usize = 192 * 1024;
pub(super) const STDERR_SPILL_AT: usize = STDERR_HEAD_BUDGET + STDERR_TAIL_BUDGET;

/// 命令输出落盘目录（工作区内，与 v1.0.439 的后台日志同一策略）
fn spill_dir_for(context: &ToolContext) -> std::path::PathBuf {
    super::output_spool::spill_dir_for(context)
}

/// 为 run_command 结果补齐结构化契约字段（Pi bash 对齐：exitCode / wallTime /
/// truncated / fullOutputPath）。
///
/// 同一份 JSON 同时充当两类消费者：`details` 给 UI 渲染命令卡片，
/// `structured_content` 由 AgentLoop 并入模型可见文本，避免模型从散文里猜退出码。
pub(super) fn attach_command_contract(
    result: ToolExecutionResult,
    exit_code: Option<i32>,
    wall_time_ms: u64,
    truncated: bool,
    full_output_path: Option<&std::path::Path>,
    background: bool,
) -> ToolExecutionResult {
    let contract = serde_json::json!({
        "kind": "command",
        "exit_code": exit_code,
        "wall_time_ms": wall_time_ms,
        "truncated": truncated,
        "full_output_path": full_output_path.map(|p| p.to_string_lossy().to_string()),
        "background": background,
    });
    result
        .with_details(contract.clone())
        .with_structured_content(contract)
}

/// 截断发生时，把完整输出落盘并把路径写进结果文本（模型据此分页取回）。
fn spill_note_for(label: &str, path: Option<&std::path::Path>) -> String {
    match path {
        Some(p) => format!(
            "[完整 {} 已写入 {}；需要时用 read_file 传该路径与 offset/limit 分页取回]\n",
            label,
            p.display()
        ),
        None => String::new(),
    }
}

pub(super) async fn execute_run_command_streaming(
    command: &str,
    cwd: &Path,
    user_timeout: Option<std::time::Duration>,
    invocation: &CommandInvocation,
    context: &ToolContext,
    executor: &ToolExecutor,
) -> ToolResult<ToolExecutionResult> {
    let started = std::time::Instant::now();
    let mut cmd = invocation.to_tokio_command();
    cmd.current_dir(cwd).kill_on_drop(true);

    // 启动进程并纳入进程树隔离
    // 空闲超时配置（秒）：只要命令有输出/进程存活就继续等待，仅当连续 idle_secs 秒
    // 无任何输出且进程仍存活才判定为"卡死/静默"→ 自动转入后台执行（不硬杀）。
    let idle_secs = context.command_idle_timeout();
    let idle_timeout = std::time::Duration::from_secs(idle_secs);
    // 前台总时长兜底（显式 timeout_ms 优先，见 `foreground_wall_cap`）
    let wall_cap = foreground_wall_cap(user_timeout);

    enum ReadOutcome {
        Completed {
            child: Box<ProcessTreeChild>,
            stdout_content: String,
            stderr_content: String,
            /// OutputSpool 的落盘文件（未越阈值时为 None）
            stdout_full_path: Option<String>,
            stderr_full_path: Option<String>,
        },
        Cancelled,
        // v1.0.445：原 TimedOut 变体已删除 —— 用户 timeout_ms 到期不再终止进程，
        // 而是走 ConvertedToBackground 移交后台（避免"run_command 经常中断"）。
        ConvertedToBackground(BackgroundLaunch, &'static str),
    }

    // 启动进程并纳入进程树隔离（在 fn 层用 `?` 处理启动错误）
    let mut child = spawn_with_process_tree(&mut cmd).map_err(|e| ToolError::ExecutionFailed {
        tool: "run_command".to_string(),
        message: format!("启动命令失败: {}", e),
    })?;

    let stdout = child.stdout().ok_or_else(|| ToolError::ExecutionFailed {
        tool: "run_command".to_string(),
        message: "无法获取 stdout 管道".to_string(),
    })?;
    let stderr = child.stderr().ok_or_else(|| ToolError::ExecutionFailed {
        tool: "run_command".to_string(),
        message: "无法获取 stderr 管道".to_string(),
    })?;

    // 使用 BufReader 逐行读取
    // 注意：不能用 lines()/next_line()，因为它假定 UTF-8；遇到 GBK/cp936 输出时
    // 会返回 InvalidData 错误并被当作"流结束"，导致后续输出全部丢失（乱码/截断）。
    // 改用 read_until(b'\n') 读取原始字节，再用 decode_output 多编码回退解码。
    let mut stdout_reader = tokio::io::BufReader::new(stdout);
    let mut stderr_reader = tokio::io::BufReader::new(stderr);

    let spill_dir = spill_dir_for(context);
    // 进程、读取器与已捕获内容都在下方 async 块内持有（owned），以便"空闲超时→自动转后台"
    // 时能整体移交（含 BufReader 已缓冲的未消费字节，不丢字节）；不再依赖绝对死线。
    let read_outcome: ReadOutcome = async move {
        let mut stdout_buf: Vec<u8> = Vec::new();
        let mut stderr_buf: Vec<u8> = Vec::new();
        let mut stdout_spool = super::output_spool::OutputSpool::new(
            STDOUT_HEAD_BUDGET,
            STDOUT_TAIL_BUDGET,
            STDOUT_SPILL_AT,
            Some(spill_dir.clone()),
        );
        let mut stderr_spool = super::output_spool::OutputSpool::new(
            STDERR_HEAD_BUDGET,
            STDERR_TAIL_BUDGET,
            STDERR_SPILL_AT,
            Some(spill_dir),
        );
        let callback = context.output_callback.read().unwrap_or_else(|e| e.into_inner()).clone();

        // GUI/后台应用启动侦察：直连子进程（如 `cmd /C`）退出后，若 stdout/stderr 管道
        // 仍被派生出的后台子进程（Electron/GUI 应用、守护进程）占用而不 EOF，说明命令
        // 只是"启动/移交"了一个长时间运行的进程。此时应在父进程退出后的短宽限期结束后
        // 提前返回当前已捕获的输出（见 tick 分支）。正常构建/测试命令的直连子进程一直存活。
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
        let grace = std::time::Duration::from_millis(2000);
        let mut child_exited = false;
        let mut grace_deadline: Option<std::time::Instant> = None;
        let mut stdout_done = false;
        let mut stderr_done = false;
        let mut last_output_instant = std::time::Instant::now();
        let mut idle_timed_out = false;
        // 总前台执行时长兜底：即使命令持续输出（模拟器 / 服务器 / watch / dev server 等
        // 驻留进程），一旦前台执行超过该硬上限且进程仍存活，也强制转入后台返回，
        // 避免此类永不退出的进程无限阻塞整个 agent 循环，直到任务级超时被错误判为失败。
        // 常驻进程正确地应转后台后用 check_command / adb 轮询推进任务。
        let foreground_start = std::time::Instant::now();
        let mut wall_timed_out = false;
        // v1.0.445：用户显式 timeout_ms 到期标记。语义同 wall_timed_out ——
        // 移交后台而非终止进程（原因见下方 user_timeout 分支注释）。
        let mut user_timed_out = false;

        loop {
            tokio::select! {
                // 监听取消信号，立即终止进程树并返回取消结果
                _ = context.cancellation_token.cancelled() => {
                    warn!("run_command: 收到取消信号，终止进程树");
                    child.terminate_tree();
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(3),
                        child.wait(),
                    ).await;
                    return ReadOutcome::Cancelled;
                }
                result = stdout_reader.read_until(b'\n', &mut stdout_buf), if !stdout_done => {
                    match result {
                        Ok(0) => {
                            stdout_done = true;
                        }
                        Ok(_) => {
                            last_output_instant = std::time::Instant::now();
                            let line_bytes = if stdout_buf.last() == Some(&b'\n') {
                                &stdout_buf[..stdout_buf.len() - 1]
                            } else {
                                &stdout_buf[..]
                            };
                            let text = crate::strip_ansi_escapes(&crate::decode_output(line_bytes));
                            // 有界内存累积；超过阈值即逐行全量落盘（见 output_spool）
                            stdout_spool.push_line(&text);
                            // 通过回调发送流式输出
                            if let Some(ref cb) = callback {
                                cb("stdout", &text);
                            }
                            stdout_buf.clear();
                        }
                        Err(_) => {
                            stdout_done = true;
                        }
                    }
                }
                result = stderr_reader.read_until(b'\n', &mut stderr_buf), if !stderr_done => {
                    match result {
                        Ok(0) => {
                            stderr_done = true;
                        }
                        Ok(_) => {
                            last_output_instant = std::time::Instant::now();
                            let line_bytes = if stderr_buf.last() == Some(&b'\n') {
                                &stderr_buf[..stderr_buf.len() - 1]
                            } else {
                                &stderr_buf[..]
                            };
                            let text = crate::strip_ansi_escapes(&crate::decode_output(line_bytes));
                            // 有界内存累积；超过阈值即逐行全量落盘（见 output_spool）
                            stderr_spool.push_line(&text);
                            // 通过回调发送流式输出
                            if let Some(ref cb) = callback {
                                cb("stderr", &text);
                            }
                            stderr_buf.clear();
                        }
                        Err(_) => {
                            stderr_done = true;
                        }
                    }
                }
                // 周期性探测直连子进程是否已退出（如 `cmd /C start app.exe`），
                // 避免派生的 GUI/后台子进程占用管道导致无谓等待。
                //
                // v1.0.445：三个「前台时限」判定（用户 timeout_ms / 总时长上限 /
                // 空闲无输出）**全部移入本 100ms tick 分支**。
                //
                // 此前它们位于一个 `sleep(1s)` 分支里，而 select! 每轮循环都会
                // 重建所有分支的 future —— 别的分支（stdout 读到一行）一旦先完成，
                // 那个 sleep future 就被 drop，**1 秒计时归零重来**。
                // 于是对「持续输出」的命令（ping / 流式构建进度 / 带进度条的测试）
                // 该分支永远等不满 1 秒：user_timeout 不触发（实测 30s 命令跑完
                // 才返回、bg_id=None），MAX_FOREGROUND_WALL=600 也同样形同虚设。
                // tick 是 interval，跨循环累积计时，不受 select 分支抖动影响。
                _ = tick.tick() => {
                    if let Ok(Some(_)) = child.try_wait() {
                        if !child_exited {
                            child_exited = true;
                            grace_deadline = Some(std::time::Instant::now() + grace);
                        } else if let Some(deadline) = grace_deadline {
                            if std::time::Instant::now() >= deadline {
                                // 父进程已退出但宽限期结束后管道仍未 EOF：
                                // 判定为"已移交/启动了后台 GUI 应用"，提前返回当前输出。
                                debug!(
                                    "run_command: 父进程已退出且宽限期({grace:?})后输出管道仍被占用，判定为后台/图形应用启动，提前返回"
                                );
                                break;
                            }
                        }
                    }

                    if stdout_done && stderr_done {
                        break;
                    }

                    // ① 用户显式指定的 timeout_ms（v1.0.445 起不再终止进程）：
                    // 原行为到期即 `terminate_tree()` 硬杀整棵进程树，模型看到的只是
                    // 「命令执行超时，已终止」，无法得知命令其实已跑完 99%。实测中模型为
                    // 编译/装依赖这类长命令显式传 timeout_ms 后频繁被硬杀，表现为
                    // 「run_command 经常中断」。现改为与空闲/长驻超时一致的语义：
                    // **超时即移交后台继续跑**，不终止进程，agent 立即拿回控制权，
                    // 由后台看护任务每 60s 轮询直到执行完毕或出错。
                    if let Some(t) = user_timeout {
                        if !user_timed_out && foreground_start.elapsed() >= t {
                            warn!(
                                "run_command: 命令前台执行已达用户指定超时 {}ms，转入后台继续执行（不终止进程）",
                                t.as_millis()
                            );
                            user_timed_out = true;
                            break;
                        }
                    }

                    // ② 空闲看门狗：连续 idle_timeout 秒无任何输出且进程仍存活，
                    // 判定为"卡死/静默"，转后台（不硬杀）。
                    //
                    // 必须先于③判断：两者默认都是 28800 秒（8h），旧顺序让「一声不响」的命令
                    // 抢先命中③，回给模型的却是 hand_off 文案「命令持续输出，但前台执行
                    // 时间较长仍未退出」——恰好把事实说反，模型据此以为自己在等的还是进度
                    // 输出，于是反复去 tail 后台日志。让「无输出」走它自己的文案。
                    if last_output_instant.elapsed() >= idle_timeout {
                        let child_alive = child.try_wait().map(|w| w.is_none()).unwrap_or(false);
                        if child_alive {
                            warn!(
                                "run_command: 命令连续 {} 秒无任何输出，判定为空闲超时，自动转入后台执行（不终止进程）",
                                idle_secs
                            );
                            idle_timed_out = true;
                            break;
                        }
                    }

                    // ③ 总前台执行时长兜底：进程持续输出因而不会进入"空闲超时"，但只要
                    // 在前台跑了 wall_cap 仍未退出，就按长驻进程转后台。
                    // wall_cap = max(MAX_FOREGROUND_WALL, 显式 timeout_ms)，
                    // 模型显式要求更长前台时间时不被 180 秒兜底架空。
                    if !wall_timed_out && foreground_start.elapsed() >= wall_cap {
                        let child_alive = child.try_wait().map(|w| w.is_none()).unwrap_or(false);
                        if child_alive {
                            warn!(
                                "run_command: 命令前台执行已达 {} 秒仍存活，判定为长驻进程，自动转入后台执行（不终止进程）",
                                wall_cap.as_secs()
                            );
                            wall_timed_out = true;
                            break;
                        }
                    }
                }
            }
            // 两个流都读完则退出循环
            if stdout_done && stderr_done {
                break;
            }
        }

        // 循环结束：若曾判定用户超时/空闲超时/前台执行到达总时限，
        // 把运行中的子进程移交进后台进程表（**均不终止进程**）。
        //
        // v1.0.445：三条路径的移交逻辑完全相同。此前是三份逐字复制的 16 行参数列表
        // （历史上改一处漏两处的风险点）；此处用宏把同一段代码就地展开三次 ——
        // 不能用 async 闭包，因为 child / stdout_reader / stderr_reader 只能被
        // 移动一次，三条分支都需要它们。
        // 收尾：先 flush 并释放落盘句柄，再渲染——渲染要引用文件路径与已写字节数。
        stdout_spool.finish();
        stderr_spool.finish();

        macro_rules! hand_off {
            ($reason:expr) => {{
                let bg_id = executor
                    .register_converted_to_background(
                        child,
                        command.to_string(),
                        cwd.to_string_lossy().to_string(),
                        stdout_reader,
                        stderr_reader,
                        stdout_spool.render_with_note(),
                        stderr_spool.render_with_note(),
                    )
                    .await;
                return ReadOutcome::ConvertedToBackground(bg_id, $reason);
            }};
        }

        if user_timed_out {
            hand_off!(
                "命令达到你指定的前台超时（timeout_ms），已转入后台继续执行（进程未被终止）"
            );
        }
        if wall_timed_out {
            hand_off!("命令持续输出，但前台执行时间较长仍未退出，判定为长驻进程");
        }
        if idle_timed_out {
            hand_off!("命令连续无输出，判定为卡死/静默");
        }

        // 正常完成（含"已移交 GUI/后台应用"的提前返回）
        ReadOutcome::Completed {
            child: Box::new(child),
            stdout_content: stdout_spool.render_with_note(),
            stderr_content: stderr_spool.render_with_note(),
            stdout_full_path: stdout_spool
                .spill_path()
                .map(|p| p.to_string_lossy().to_string()),
            stderr_full_path: stderr_spool
                .spill_path()
                .map(|p| p.to_string_lossy().to_string()),
        }
    }
    .await;

    let spill_dir = spill_dir_for(context);
    let (mut child, stdout_content, stderr_content, spool_stdout_path, spool_stderr_path) =
        match read_outcome {
            ReadOutcome::Cancelled => {
                return Ok(ToolExecutionResult::failure(
                    "run_command",
                    "命令被用户取消（已终止进程树）",
                ));
            }
            ReadOutcome::ConvertedToBackground(launch, reason) => {
                // v1.0.439：原先提示「可用 check_command 工具查询进度」，而该工具
                // 已移除 —— 属于引导模型去调不存在工具的断链提示。
                // 改为直接给出 PID 与日志路径，让模型用系统命令/read_file 完成。
                // v1.0.445：措辞改为说明「进程仍在跑、每 60s 自动看护」，
                // 避免模型误以为命令已被终止而重复发起同一个命令。
                let mut res = ToolExecutionResult::success(
                    "run_command",
                    format!(
                        "{}\n已自动转入后台执行（进程未被终止，仍在继续运行）。\n{}\n\
                     系统会每 60 秒自动检查一次进度，直到命令执行完毕或出错。\n\
                     你可以继续做下一步动作；需要立刻查看结果时用 read_file 读上面的日志文件。",
                        reason,
                        format_background_launch(&launch, command, cwd)
                    ),
                );
                res.background_id = Some(launch.id);
                return Ok(attach_command_contract(
                    res,
                    None,
                    started.elapsed().as_millis() as u64,
                    false,
                    launch.log_path.as_deref(),
                    true,
                ));
            }
            ReadOutcome::Completed {
                child,
                stdout_content,
                stderr_content,
                stdout_full_path,
                stderr_full_path,
            } => (
                *child,
                stdout_content,
                stderr_content,
                stdout_full_path,
                stderr_full_path,
            ),
        };

    // 正常等待进程退出，加超时防止守护进程等场景无限阻塞
    debug!("run_command: 输出流读取完毕，等待进程退出（5秒超时）");
    let exit_status = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await;

    let exit_code = match exit_status {
        Ok(Ok(status)) => {
            debug!("run_command: 进程正常退出，退出码: {:?}", status.code());
            status.code().unwrap_or(-1)
        }
        Ok(Err(e)) => {
            warn!("run_command: 等待进程退出时发生 IO 错误: {}", e);
            -1
        }
        Err(_) => {
            // 等待超时，强制终止整棵进程树
            warn!("run_command: 等待进程退出超时（5秒），进程可能是守护进程，正在强制终止进程树");
            child.terminate_tree();
            let kill_wait =
                tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await;
            match &kill_wait {
                Ok(Ok(status)) => {
                    warn!(
                        "run_command: 强制终止进程树后进程已退出，退出码: {:?}",
                        status.code()
                    );
                }
                Ok(Err(e)) => {
                    warn!("run_command: 强制终止进程树后等待进程退出失败: {}", e);
                }
                Err(_) => {
                    warn!("run_command: 强制终止进程树后等待进程退出也超时（3秒），进程可能成为孤儿进程");
                }
            }
            -1
        }
    };

    // 截断输出
    let stdout_rendered = truncate_output_smart(&stdout_content, 50000);
    let stderr_rendered = truncate_output_smart(&stderr_content, 10000);
    let was_truncated = stdout_rendered != stdout_content || stderr_rendered != stderr_content;

    // 保证「截断了就一定有可取回的全量」：OutputSpool 只在越过 512KB 才落盘，
    // 但模型只看 50KB —— 50KB~512KB 这一段此前截断后无处取回。未落盘时补写一份。
    let mut full_path_notes = String::new();
    let stdout_full_path = if stdout_rendered != stdout_content {
        match spool_stdout_path {
            Some(p) => Some(PathBuf::from(p)),
            None => {
                let p = super::output_spool::spill_text(&spill_dir, &stdout_content);
                if p.is_some() {
                    full_path_notes.push_str(&spill_note_for("stdout", p.as_deref()));
                }
                p
            }
        }
    } else {
        None
    };
    let stderr_full_path = if stderr_rendered != stderr_content {
        match spool_stderr_path {
            Some(p) => Some(PathBuf::from(p)),
            None => {
                let p = super::output_spool::spill_text(&spill_dir, &stderr_content);
                if p.is_some() {
                    full_path_notes.push_str(&spill_note_for("stderr", p.as_deref()));
                }
                p
            }
        }
    } else {
        None
    };

    // 补救提示必须先算：下面的格式化会把 stdout/stderr 移进 String。
    // 只在命令真的失败时追加：成功时给这段等于噪音，还会误导模型以为需要重跑。
    let schedule_hint = if exit_code != 0 {
        schedule_cli_upgrade_hint(command, &stderr_rendered, &stdout_rendered)
    } else {
        None
    };
    let result_content = if exit_code == 0 {
        if stderr_rendered.is_empty() {
            stdout_rendered
        } else {
            format!("{}\n[stderr] {}", stdout_rendered, stderr_rendered)
        }
    } else {
        format!(
            "命令退出码: {}\n[stdout] {}\n[stderr] {}",
            exit_code, stdout_rendered, stderr_rendered
        )
    };
    let mut result_content =
        with_command_form_hint(format!("{}{}", result_content, full_path_notes));
    if let Some(hint) = schedule_hint {
        result_content.push_str(&hint);
    }

    // 即使命令执行失败（非零退出码），也返回成功的结果，将错误信息包含在内容中
    Ok(attach_command_contract(
        ToolExecutionResult::success("run_command", result_content),
        Some(exit_code),
        started.elapsed().as_millis() as u64,
        was_truncated,
        stdout_full_path.as_deref().or(stderr_full_path.as_deref()),
        false,
    ))
}

// =============================================================================
// 代码执行工具（run_python / run_javascript）
// =============================================================================

/// 执行 run_subagents_parallel（v1.0.316 新增）
///
/// 占位实现：实际执行由 sinocode-core 的 AgentLoop 拦截，
/// 委托给 SubagentManager.execute_parallel() 并行执行。
pub(super) async fn execute_run_subagents_parallel(
    args: &serde_json::Value,
    _context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    // v1.0.362：带容错的 tasks 解析（与 agent/ execute_subagents_parallel_tool 保持一致）
    // 这个函数仅作为 SubagentManager 未初始化时的 fallback 返回失败提示，
    // 但仍需先正确解析参数（带容错）才能给出有意义的错误消息
    let _tasks_arr: Vec<serde_json::Value> = {
        let raw = args
            .get("tasks")
            .or_else(|| args.get("agents"))
            .or_else(|| args.get("task_list"))
            .or_else(|| args.get("subtasks"))
            .or_else(|| args.get("parameter_tasks"))
            .or_else(|| args.get("parameter=tasks"));
        match raw {
            Some(v) if v.is_array() => v.as_array().unwrap().clone(),
            Some(v) if v.is_string() => {
                let s = v.as_str().unwrap_or("").trim();
                match serde_json::from_str::<Vec<serde_json::Value>>(s) {
                    Ok(arr) => arr,
                    Err(_) => {
                        return Err(ToolError::InvalidArguments {
                            tool: "run_subagents_parallel".to_string(),
                            message: format!(
                                "tasks 是字符串但无法 parse 为 JSON 数组: {}",
                                s.chars().take(100).collect::<String>()
                            ),
                        });
                    }
                }
            }
            _ => {
                // v1.0.394：扁平参数容错（与 core::subagent 保持同步）：
                // 顶层含 prompt 时自动包装为单元素 tasks 数组。
                if let Some(wrapped) = normalize_flat_subagent_args(args) {
                    wrapped
                } else {
                    return Err(ToolError::InvalidArguments {
                        tool: "run_subagents_parallel".to_string(),
                        message: "缺少必需参数 tasks（数组）。正确格式：{\"tasks\":[{\"description\":\"任务简述\",\"prompt\":\"给子代理的完整指令\",\"agent_type\":\"general\"}]}（agent_type 可选 explore/plan/general，默认 general）。单任务也必须放在 tasks 数组里。".to_string(),
                    });
                }
            }
        }
    };

    Ok(ToolExecutionResult::failure(
        "run_subagents_parallel",
        "子代理管理器未初始化，run_subagents_parallel 工具不可用。".to_string(),
    ))
}

/// v1.0.394：run_subagents_parallel 扁平参数容错（与
/// `sinocode_core::subagent::normalize_flat_subagent_args` 逻辑同步，
/// sinocode-tools 不能依赖 sinocode-core，故在本 crate 保留同构实现）。
pub(super) fn normalize_flat_subagent_args(
    args: &serde_json::Value,
) -> Option<Vec<serde_json::Value>> {
    let obj = args.as_object()?;
    const TASKS_KEYS: [&str; 6] = [
        "tasks",
        "agents",
        "task_list",
        "subtasks",
        "parameter_tasks",
        "parameter=tasks",
    ];
    if TASKS_KEYS.iter().any(|k| obj.contains_key(*k)) {
        return None;
    }
    let prompt = obj
        .get("prompt")
        .or_else(|| obj.get("instruction"))
        .and_then(|v| v.as_str())?
        .trim()
        .to_string();
    if prompt.is_empty() {
        return None;
    }
    let mut task = serde_json::Map::new();
    task.insert("prompt".to_string(), serde_json::Value::String(prompt));
    if let Some(description) = obj
        .get("description")
        .or_else(|| obj.get("brief"))
        .and_then(|v| v.as_str())
    {
        task.insert(
            "description".to_string(),
            serde_json::Value::String(description.to_string()),
        );
    }
    if let Some(agent_type) = obj
        .get("agent_type")
        .or_else(|| obj.get("subagent_type"))
        .and_then(|v| v.as_str())
    {
        task.insert(
            "agent_type".to_string(),
            serde_json::Value::String(agent_type.to_string()),
        );
    }
    Some(vec![serde_json::Value::Object(task)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_command_roundtrip() {
        let raw = "$x=1; Write-Host $x";
        if cfg!(windows) {
            let encoded = encoded_command_arg("pwsh", raw);
            assert_ne!(encoded, raw, "Windows 下必须走 -EncodedCommand");
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .expect("base64 可解码");
            let units: Vec<u16> = bytes
                .chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            assert_eq!(String::from_utf16(&units).unwrap(), raw);
        } else {
            assert_eq!(encoded_command_arg("sh", raw), raw);
        }
        // 非 PowerShell shell 原样传递。
        assert_eq!(encoded_command_arg("sh", raw), raw);
    }

    /// 会话 2026-12-16：把 spawn_image/spawn_video 当 shell 命令必须被纠正，
    /// 但合法命令（含路径前缀、普通单词）不得误伤。
    #[test]
    fn media_tool_as_shell_command_is_corrected() {
        assert!(media_tool_as_shell_hint("spawn_image --prompt 'a logo'").is_some());
        assert!(media_tool_as_shell_hint("  spawn_video --prompt 'a clip'").is_some());
        assert!(media_tool_as_shell_hint("/usr/bin/spawn_image --prompt x").is_some());
        let hint = media_tool_as_shell_hint("spawn_image --prompt x").unwrap();
        assert!(
            hint.contains("工具调用"),
            "提示必须给出可执行的纠正: {hint}"
        );
        assert!(
            hint.contains("不是 shell 命令"),
            "必须明确否定 shell: {hint}"
        );

        // 合法命令不得误伤
        assert!(media_tool_as_shell_hint("git status").is_none());
        assert!(media_tool_as_shell_hint("echo spawn_image").is_none());
        assert!(media_tool_as_shell_hint("cargo test -p sinocode-tools").is_none());
        assert!(media_tool_as_shell_hint("").is_none());
    }

    #[test]
    fn cmdkey_delete_requires_list_in_same_chain() {
        assert!(cmdkey_delete_without_list("cmdkey /delete:TERMSRV/x"));
        assert!(!cmdkey_delete_without_list(
            "cmdkey /list | Select-String TERMSRV; cmdkey /delete:TERMSRV/x"
        ));
        // /list 出现在 /delete 之后不算前置。
        assert!(cmdkey_delete_without_list("cmdkey /delete:x; cmdkey /list"));
        // 普通命令不受影响。
        assert!(!cmdkey_delete_without_list("cmdkey /list"));
        assert!(!cmdkey_delete_without_list("git status"));
    }

    #[test]
    fn command_form_hint_covers_common_cargo_mistakes() {
        let cases = [
            (
                "error: no library targets found in package `sinocode-cli`",
                "--lib",
            ),
            (
                "error: unexpected argument '--tests' found\nUsage: cargo.exe clean --package",
                "--tests",
            ),
            (
                "error: unexpected argument 'tui::render_tests::foo' found\n\
                 Usage: cargo.exe test [OPTIONS] [TESTNAME] [-- [ARGS]...]",
                "位置参数",
            ),
        ];
        for (output, expected) in cases {
            let hint = command_form_hint(output).unwrap_or_else(|| panic!("未给出提示: {output}"));
            assert!(
                hint.contains(expected),
                "提示应含正确形态 {expected}: {hint}"
            );
        }
        // 正常输出不追加噪声提示。
        assert!(command_form_hint("running 1 test\ntest result: ok. 1 passed").is_none());
    }

    /// 命令识别：只有 `sinocode` 之后出现 `schedule` 才算，避免误伤普通单词。
    #[test]
    fn schedule_mention_requires_sinocode_before_schedule() {
        assert!(mentions_sinocode_schedule(
            "sinocode schedule once --name x --delay-secs 30 --command y"
        ));
        assert!(mentions_sinocode_schedule(
            "$env:PATH='C:/cli'; sinocode.exe schedule list"
        ));
        assert!(!mentions_sinocode_schedule("echo schedule"));
        assert!(!mentions_sinocode_schedule("sinocode --version"));
        // 顺序倒了不算（这种写法本身也不合理，但不能误判成创建动作）
        assert!(!mentions_sinocode_schedule("schedule task then sinocode"));
    }

    /// 旧版 CLI 的真实报错必须触发补救提示，且提示里必须给出**不要用兜底方案**
    /// 与**去哪找可执行文件**这两条可执行信息。
    #[test]
    fn upgrade_hint_only_for_missing_subcommand() {
        let hinted = schedule_cli_upgrade_hint(
            "sinocode schedule once --name x --delay-secs 30 --command y",
            "error: unrecognized subcommand 'schedule'",
            "",
        )
        .expect("旧版报错必须给提示");
        assert!(
            hinted.contains("没有创建成功"),
            "必须明确否定成功: {hinted}"
        );
        assert!(
            hinted.contains("Start-Sleep") && hinted.contains("schtasks"),
            "必须点名禁止的兜底方案: {hinted}"
        );
        assert!(
            hinted.contains("随包 CLI"),
            "必须给出可执行文件线索: {hinted}"
        );

        // cron 表达式非法这类失败：重跑同一条也不会好，不该给升级提示
        assert!(schedule_cli_upgrade_hint(
            "sinocode schedule add --name x --cron bad --command y",
            "错误：cron 表达式字段数不正确",
            "",
        )
        .is_none());

        // 命令根本没提到 sinocode schedule：绝不追加
        assert!(schedule_cli_upgrade_hint("cargo test", "error: test failed", "").is_none());
    }

    /// `command not found` 也算旧版/缺失，必须在 stderr 或 stdout 任一位置都能识别。
    #[test]
    fn upgrade_hint_detects_command_not_found_in_stdout() {
        let hinted = schedule_cli_upgrade_hint(
            "sinocode schedule list",
            "",
            "bash: sinocode: command not found",
        );
        assert!(hinted.is_some(), "stdout 里的 command not found 也要认");
    }
}
