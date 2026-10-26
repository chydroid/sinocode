// =============================================================================
// SinoCode CLI - 交互模式入口
// =============================================================================

use super::*;

/// 交互模式启动确认：询问是否将当前目录作为项目根目录，并展示安全沙箱配置。
/// 仅在交互式标准终端、且用户未显式指定项目根目录时调用。
/// 用户拒绝当前目录时允许输入新的项目根目录路径，更新 `project_dir` 后供后续会话使用。
pub(crate) fn interactive_startup_confirm(
    project_dir: &mut String,
    config: &SinoCodeConfig,
) -> anyhow::Result<bool> {
    use std::io::Write;

    // R29-FIX(可信沙箱确认)：向用户确认当前目录为可信沙箱根目录，并展示操作系统 +
    // 解析后的绝对工作目录。通过该确认，CLI 明确"当前操作系统 / 工作目录 / 沙箱内
    // 完全读-写-执行权限"，后续 Agent 在沙箱根目录内有完全访问权限。
    // 确认结果会同步到 AgentLoop（set_project_root），进而进入系统提示的环境块，
    // 杜绝模型臆造不存在的默认路径（如 macOS 的 /Users/jachy/Code/ExamPlus/）。
    let os_display = match std::env::consts::OS {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "macOS",
        other => other,
    };

    // 规范化显示路径（解析 "." 为绝对路径）；剥掉 Windows canonicalize 的
    // "\\?\"（或 "//?/"）扩展前缀，避免向用户展示/注入怪异路径。
    let project_path = std::path::PathBuf::from(project_dir.as_str());
    let mut display_path = std::fs::canonicalize(&project_path)
        .unwrap_or(project_path)
        .to_string_lossy()
        .into_owned();
    for prefix in ["\\\\?\\", "//?/"] {
        if let Some(rest) = display_path.strip_prefix(prefix) {
            display_path = rest.to_string();
            break;
        }
    }

    println!();
    println!("{}", cli_color("🔒 可信沙箱启动确认", "\x1b[1;36m"));
    println!("  操作系统: {}", os_display);
    println!("  项目根目录(沙箱根): {}", display_path);
    println!("  沙箱内授予: 文件的完全 读/写/执行 访问权限");
    println!("  （沙箱之外及网络访问受 config.toml [sandbox] 限制）");

    print!("  是否将当前目录作为可信项目根(沙箱根)目录？[Y/n]: ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let ans = line.trim().to_lowercase();
    if ans.starts_with('n') {
        print!("  请输入新的项目根目录路径（Enter 保持当前）: ");
        std::io::stdout().flush().ok();
        let mut path = String::new();
        std::io::stdin().read_line(&mut path)?;
        let path = path.trim().to_string();
        if !path.is_empty() {
            *project_dir = path;
            println!("  ✓ 已切换项目根目录: {}", project_dir);
        }
    } else {
        println!("  ✓ 已确认 {} 为可信项目根(沙箱根)", display_path);
    }

    // 安全沙箱配置展示（调整请运行 /config 或编辑 config.toml）
    let net = if config.sandbox.network_enabled {
        "允许"
    } else {
        "禁止"
    };
    let strict = if config.sandbox.strict_mode {
        "开启"
    } else {
        "关闭"
    };
    println!("    安全沙箱: 网络访问 {}，严格模式 {}", net, strict);
    println!("  （如需调整: 交互中运行 /config，或修改 config.toml 的 [sandbox]）");

    // 工作区信任确认（安全门禁）：未确认时默认不信任，
    // 项目内 hooks / 扩展 / MCP / config.toml 均不会加载。
    let mut trust_granted = false;
    let workspace = std::path::PathBuf::from(project_dir.as_str());
    match sinocode_core::workspace_trust_status(&workspace) {
        sinocode_core::TrustStatus::Trusted => {
            println!("  ✓ 工作区已信任：项目 hooks/扩展/配置将加载");
        }
        sinocode_core::TrustStatus::Untrusted => {
            println!("  ⚠ 工作区已被标记为不受信任：仅加载全局资源（可用 /trust 重新信任）");
        }
        sinocode_core::TrustStatus::Unconfirmed => {
            println!();
            println!("{}", cli_color("🛡  项目资源信任确认", "\x1b[1;33m"));
            println!("  未信任时不会加载项目内 hooks / 扩展 / MCP / config.toml，");
            println!("  避免克隆来的仓库直接执行命令或改写 base_url。");
            print!("  是否信任此工作区？[y/N]: ");
            std::io::stdout().flush().ok();
            let mut ans = String::new();
            std::io::stdin().read_line(&mut ans)?;
            if ans.trim().to_lowercase().starts_with('y') {
                if sinocode_core::trust_workspace(&workspace, Some("CLI 启动确认")) {
                    trust_granted = true;
                    println!("  ✓ 已信任工作区，项目资源将在本次启动加载");
                } else {
                    println!("  ⚠ 信任记录写入失败，本次仍按未信任处理");
                }
            } else {
                println!("  ⚠ 保持未信任：项目内 hooks/扩展/配置不会生效（可稍后运行 /trust）");
            }
        }
    }
    println!();
    Ok(trust_granted)
}

/// 处理交互模式
pub(crate) async fn handle_interactive(session: &mut ReplSession) -> anyhow::Result<()> {
    let model_c = cli_color(&session.current_model.clone(), "\x1b[1;32m");
    println!("{}", cli_color("🔄 进入交互模式", "\x1b[1;36m"));
    println!("    模型:   {model_c}");
    println!("    提供商: {} 个", session.router.provider_count());
    if session.plan_mode {
        println!("    Plan:   已启用（只读模式）");
    }
    println!();
    println!(
        "    {} 查看可用命令    {} 退出",
        cli_color("/help", "\x1b[36m"),
        cli_color("/exit 或 Ctrl+C", "\x1b[36m")
    );
    println!();

    // 初始化 rustyline 编辑器（带斜杠命令 Tab 补全）
    let completer = completer::SlashCommandCompleter::new();
    // 注入自定义命令到补全器
    if !session.custom_commands.is_empty() {
        let names: Vec<String> = session
            .custom_commands
            .iter()
            .map(|c| c.name.clone())
            .collect();
        completer.set_custom_commands(names);
    }
    let mut rl = Editor::<completer::SlashCommandCompleter, DefaultHistory>::new()?;
    rl.set_helper(Some(completer));

    // 加载历史命令（跨会话持久化）
    let history_path = dirs::config_dir()
        .map(|d| d.join("sinocode").join("history"))
        .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/history"));
    // 确保目录存在
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if rl.load_history(&history_path).is_err() {
        // 首次使用，历史文件不存在是正常情况
        tracing::debug!("无历史命令文件可加载: {:?}", history_path);
    }

    // 多行输入模式状态
    let mut in_multiline = false;
    let mut multiline_buffer = String::new();

    // REPL 主循环
    loop {
        let prompt = if in_multiline {
            "sinocode.. "
        } else {
            "sinocode> "
        };
        let readline = rl.readline(prompt);

        match readline {
            Ok(line) => {
                let trimmed = line.trim_end();

                // 多行输入模式
                if in_multiline {
                    // 检测多行结束标记
                    if trimmed == "```" || trimmed == "'''" || trimmed == "--" {
                        in_multiline = false;
                        let full_input = std::mem::take(&mut multiline_buffer);
                        let full_input = full_input.trim().to_string();

                        if full_input.is_empty() {
                            continue;
                        }

                        // 整体添加到历史
                        let _ = rl.add_history_entry(&full_input);
                        let _ = rl.save_history(&history_path);

                        // 发送给 Agent
                        let msg_result = tokio::select! {
                            biased;
                            _ = tokio::signal::ctrl_c() => {
                                if session.is_agent_running() {
                                    session.interrupt_agent();
                                    println!("\n[中断] 正在取消当前推理...");
                                    while session.is_agent_running() {
                                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                                    }
                                    continue;
                                } else {
                                    println!("\n再见！");
                                    break;
                                }
                            }
                            r = session.process_user_message(&full_input) => r,
                        };
                        if let Err(e) = msg_result {
                            println!("[错误] 处理消息失败: {}", e);
                        }
                        continue;
                    }

                    // 累积多行内容
                    multiline_buffer.push_str(trimmed);
                    multiline_buffer.push('\n');
                    continue;
                }

                // 空输入跳过
                if trimmed.is_empty() {
                    continue;
                }

                // 检测多行输入开始（以 ``` 或 ''' 开头）
                if trimmed == "```" || trimmed == "'''" {
                    in_multiline = true;
                    multiline_buffer = String::new();
                    println!("[多行输入模式] 输入 ``` 或 ''' 或 -- 结束多行输入");
                    continue;
                }

                // 添加到历史并立即持久化（防止崩溃丢失）
                let _ = rl.add_history_entry(trimmed);
                let _ = rl.save_history(&history_path);

                // 处理斜杠命令
                if trimmed.starts_with('/') {
                    if !handle_slash_command(trimmed, session).await {
                        break; // 退出命令
                    }
                    continue;
                }

                // 普通文本：发送给 Agent
                //
                // R3a-4: Ctrl+C 在推理期间杀死进程的修复
                //
                // 原实现：`session.process_user_message(trimmed).await` 期间 rustyline
                // 不在 readline 状态，未安装 SIGINT handler，Ctrl+C 触发默认行为
                // 直接终止进程，导致未保存的对话丢失，与"Ctrl+C 中断推理"的提示矛盾。
                //
                // 修复：用 `tokio::select!` 同时等待消息处理和 ctrl_c 信号。
                // - ctrl_c 触发时：若推理运行中则 interrupt_agent 并 continue，
                //   否则退出 REPL
                // - 消息处理完成时：走原逻辑
                // tokio::signal::ctrl_c() future 可安全丢弃（cancel-safe）。
                let msg_result = tokio::select! {
                    biased;
                    _ = tokio::signal::ctrl_c() => {
                        if session.is_agent_running() {
                            session.interrupt_agent();
                            println!("\n[中断] 正在取消当前推理...");
                            // 等待推理真正停止，避免状态错乱
                            while session.is_agent_running() {
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            }
                            continue;
                        } else {
                            println!("\n再见！");
                            break;
                        }
                    }
                    r = session.process_user_message(trimmed) => r,
                };
                if let Err(e) = msg_result {
                    println!("[错误] 处理消息失败: {}", e);
                }
            }
            Err(ReadlineError::Interrupted) => {
                // Ctrl+C（readline 期间）：推理进行中则中断推理，否则退出
                if session.is_agent_running() {
                    session.interrupt_agent();
                    println!("[中断] 正在取消当前推理...");
                    continue;
                } else {
                    println!("\n再见！");
                    break;
                }
            }
            Err(ReadlineError::Eof) => {
                // Ctrl+D：退出
                println!("\n再见！");
                break;
            }
            Err(err) => {
                println!("输入错误: {:?}", err);
                break;
            }
        }
    }

    // 会话结束，自动保存到持久化存储（防止数据丢失）
    // 仅在 --no-save 未设置时保存
    if !session.messages.is_empty() && !session.no_save {
        let session_id = session
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        match sinocode_core::session_store::SessionStore::default_path() {
            Ok(store) => {
                let now = chrono::Utc::now();
                let session_data = sinocode_core::session_store::SessionData {
                    id: session_id.clone(),
                    title: session
                        .messages
                        .first()
                        .and_then(|m| match &m.content {
                            sinocode_models::types::MessageContent::Text(t) => {
                                Some(t.chars().take(50).collect())
                            }
                            _ => None,
                        })
                        .or_else(|| Some("未命名会话".to_string())),
                    created_at: now,
                    updated_at: now,
                    status: sinocode_core::session::SessionStatus::Completed,
                    config: sinocode_core::session::SessionConfig::default(),
                    messages: session.messages.clone(),
                    snapshots: Vec::new(),
                    snapshot_index: 0,
                    events: None,
                    parent_session_id: None,
                    agent_loop_state: None,
                    model: None,
                    interrupt_reason: None,
                    // R-FIX-2026-10-26（CLI 补齐）：落盘上下文快照，
                    // 使压缩历史（摘要 / 分层摘要树 / 压缩次数）在下次 --resume 时可恢复
                    context_snapshot: session.current_context_snapshot().await,

                    iteration_count: 0,

                    tool_call_decisions: std::collections::HashMap::new(),
                    rewind_undo_snapshot: None,
                    // 自动保存的新会话：尚无任务事件流
                    task_events: Vec::new(),
                    project_root: None,
                };
                match store.save_data(&session_data).await {
                    Ok(_) => println!("[会话已自动保存，ID: {}]", session_id),
                    Err(e) => eprintln!("[警告] 自动保存会话失败: {}", e),
                }
                // 记录 session_id 供后续 --resume last 使用
                let last_file = dirs::config_dir()
                    .map(|d| d.join("sinocode").join("last_session"))
                    .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/last_session"));
                // R13-DEEP-008: 不再静默丢弃 last_session 写入失败。
                // 写入失败时 --resume last 功能不可用，需告知用户。
                if let Err(e) = std::fs::write(&last_file, &session_id) {
                    eprintln!(
                        "[警告] 无法保存 last_session: {}，--resume last 功能可能不可用",
                        e
                    );
                }
            }
            Err(e) => {
                eprintln!("[警告] 无法初始化会话存储: {}，自动保存跳过", e);
            }
        }
    }

    // 会话结束，提取记忆到 DreamingEngine
    if !session.messages.is_empty() && !session.no_save {
        let mut dreaming = DreamingEngine::new(DreamingConfig::default(), &session.project_dir);
        let session_id = sinocode_core::generate_session_id(None);
        let new_memories = dreaming.extract_from_session(&session.messages, &session_id);
        if !new_memories.is_empty() {
            println!("[Dreaming] 已从本次会话提取 {} 条记忆", new_memories.len());
        }
    }

    // R3 接入 restart_snapshot（崩溃恢复）：
    // 正常退出时清除快照，避免下次启动误触发恢复。
    // 仅当进程异常终止（panic/被 kill/断电）时快照才会残留，
    // 下次启动通过 is_crash_recovery() 检测残留快照的 PID 是否已不存活来判定崩溃。
    // --no-save 模式下不清除，以便后续可恢复
    if !session.no_save {
        sinocode_core::clear_snapshot();
    }

    Ok(())
}
