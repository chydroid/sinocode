// =============================================================================
// SinoCode CLI - 交互模式入口
// =============================================================================

use super::*;

/// 交互模式启动确认：询问是否将当前目录作为项目根目录，并展示安全沙箱配置。
/// 仅在交互式标准终端下调用。目录已有信任记录（含父目录继承）时直接沿用、
/// 不再询问；只有首次打开（未确认）才进入交互。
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

    // 信任按目录树继承：同一项目目录（或其子目录）确认过一次后，后续启动直接沿用，
    // 不再弹出启动确认；只有首次打开（Unconfirmed）才需要交互。
    let initial_status =
        sinocode_core::workspace_trust_status(std::path::Path::new(project_dir.as_str()));
    // 与欢迎横幅 / TUI 品牌行共用「小机器人」图标，让首启界面统一有图标。
    let icon = crate::pixel_logo::compact_icon();
    if initial_status != sinocode_core::TrustStatus::Unconfirmed {
        println!();
        println!(
            "{}  {}",
            icon,
            cli_color("可信沙箱（沿用已有记录，跳过启动询问）", "\x1b[1;36m")
        );
        println!("  操作系统: {}", os_display);
        println!("  项目根目录(沙箱根): {}", display_path);
        match initial_status {
            sinocode_core::TrustStatus::Trusted => {
                println!("  ✓ 该目录（或其上级目录）已信任；项目 hooks/扩展/配置将加载（撤销: /trust off）");
            }
            _ => {
                println!("  ⚠ 该目录已被标记为不受信任，仅加载全局资源（恢复: /trust）");
            }
        }
        print_sandbox_config(config);
        println!();
        return Ok(false);
    }

    println!();
    println!("{}  {}", icon, cli_color("可信沙箱启动确认", "\x1b[1;36m"));
    println!("  操作系统: {}", os_display);
    println!("  项目根目录(沙箱根): {}", display_path);
    println!("  沙箱内授予: 文件的完全 读/写/执行 访问权限");
    println!("  （沙箱之外及网络访问受 config.toml [sandbox] 限制）");

    print!("  是否将当前目录作为可信项目根(沙箱根)目录？[Y/n]: ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let ans = line.trim().to_lowercase();
    // 用户已把当前目录确认为可信项目根时，下面的工作区信任不再二次追问：
    // 同一个启动流程里连问两次「是否信任」、要用户连按两次 y，是此前的体验缺陷。
    let sandbox_confirmed = !ans.starts_with('n');
    if !sandbox_confirmed {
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
    print_sandbox_config(config);

    // 工作区信任确认（安全门禁）：未确认时默认不信任，
    // 项目内 hooks / 扩展 / MCP / config.toml 均不会加载。
    let mut trust_granted = false;
    // 用户可能在上一步改过 project_dir，按最终目录重新判定
    let workspace = std::path::PathBuf::from(project_dir.as_str());
    match sinocode_core::workspace_trust_status(&workspace) {
        sinocode_core::TrustStatus::Trusted => {
            println!("  ✓ 工作区已信任：项目 hooks/扩展/配置将加载");
        }
        sinocode_core::TrustStatus::Untrusted => {
            println!("  ⚠ 工作区已被标记为不受信任：仅加载全局资源（可用 /trust 重新信任）");
        }
        sinocode_core::TrustStatus::Unconfirmed => {
            if sandbox_confirmed {
                // 沙箱根确认与工作区信任是同一件事的两个侧面：用户刚刚回答 y
                // 确认当前目录可信，这里直接落信任记录，不再重复问一次。
                if sinocode_core::trust_workspace(&workspace, Some("CLI 启动确认（随沙箱根确认）"))
                {
                    trust_granted = true;
                    println!("  ✓ 已同时信任工作区：项目 hooks/扩展/配置将在本次启动加载");
                } else {
                    println!("  ⚠ 信任记录写入失败，本次仍按未信任处理");
                }
            } else {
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
    }
    println!();
    Ok(trust_granted)
}

/// 展示当前安全沙箱配置（启动确认与沿用信任记录时共用）
fn print_sandbox_config(config: &SinoCodeConfig) {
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
}

/// 处理交互模式
pub(crate) async fn handle_interactive(session: &mut ReplSession) -> anyhow::Result<()> {
    // 窗口标题：有会话标题（如 --resume）就显示会话标题，否则显示 REPL 默认标题。
    crate::terminal_title::sync_terminal_title(
        crate::terminal_title::CliSurface::Repl,
        session.session_title.as_deref(),
    );
    // 触发宿主锁：REPL 与 TUI/GUI 是不同进程却共享 `~/.sinocode/scheduled_tasks.json`，
    // 只有拿到锁的宿主推进任务表（`repl::pump::fire_due_tasks` 据此判定是否 `tick`），
    // 其余宿主只读刷新 + 节流重抢。锁不可用（home 缺失）时为 None，按唯一宿主处理。
    session.trigger_host = sinocode_core::scheduler::TriggerHost::acquire();
    match session.trigger_host.as_ref() {
        Some(host) if host.is_owner() => {
            tracing::info!("REPL 已取得定时任务触发权");
        }
        Some(_) => {
            tracing::info!("定时任务触发权由其它宿主持有；REPL 只读同步任务表，每分钟重试");
        }
        None => {
            tracing::warn!("触发宿主锁不可用；REPL 退化为唯一触发宿主");
        }
    }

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
        cli_color("/exit", "\x1b[36m")
    );
    println!();

    // 输入端交给专用线程持有：rustyline 的 `readline` 是阻塞调用，留在主任务里
    // 整个 async 上下文就没有唤醒点，到点的定时任务与 ambient 轮次永远跑不到
    // （见 `input_reader` 与 `repl::pump`）。编辑器与补全器都在线程内构造，
    // 不跨线程移动。
    use input_reader::ReadEv;
    use repl::pump;
    // 历史命令路径（跨会话持久化；落盘目录由读线程保证存在）
    let history_path = dirs::config_dir()
        .map(|d| d.join("sinocode").join("history"))
        .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/history"));
    let custom_names: Vec<String> = session
        .custom_commands
        .iter()
        .map(|c| c.name.clone())
        .collect();
    let mut reader = input_reader::InputReader::spawn(history_path.clone(), custom_names);

    // 连续读取失败计数（非 Interrupted/Eof 的 rustyline 错误重试用）
    let mut consecutive_read_errors = 0u32;

    // 进程级 Ctrl+C 处理器预注册：tokio 的 ctrl_c 监听在首次 poll 时才向控制台
    // 注册处理器，此前按 Ctrl+C 走系统默认行为直接硬杀进程（跳过会话自动保存）。
    // 预先 spawn 一个常驻消费者可保证处理器全程在位；信号是广播语义，
    // 不会抢走主循环 select 里各监听者的事件。
    tokio::spawn(async {
        loop {
            if tokio::signal::ctrl_c().await.is_err() {
                break;
            }
        }
    });

    /// REPL 提示符：传给 rustyline 的必须是**纯文本**。
    ///
    /// 2026-11-21 修复：此前把 ANSI 色码预烘焙进提示符字符串，而 rustyline 14
    /// 在 Windows 控制台后端用 `calculate_position`（裸 unicode-width，不剥离
    /// 转义序列）计算提示符宽度——`\x1b[1;36m` + `\x1b[0m` 被当成 9 个可见列
    /// （`[` `1` `;` `3` `6` `m` `[` `0` `m`），光标落点比真实提示符末尾右移
    /// 9 列（约 4~5 个汉字宽）。这段“空格”不在输入缓冲里，Backspace 自然删不掉。
    /// 上色改由 `SlashCommandCompleter::highlight_prompt` 在渲染时注入：
    /// rustyline 对 highlight 输出走剥转义的宽度计算，布局与光标不受影响；
    /// 非 TTY / NO_COLOR 时 rustyline 不调用 highlighter，天然退化为纯文本。
    /// 多行块整块在同一 readline 缓冲里编辑（Validator 驱动），不再换提示符。
    fn repl_prompt() -> String {
        "sinocode> ".to_string()
    }

    /// 主循环一次等待的结果：用户的输入事件，或后台工作到点。
    enum Waited {
        /// `None` = 读线程已退出，拿不到输入了
        Input(Option<ReadEv>),
        Wake,
    }

    /// 没有排程工作时挂起：只等输入，不产生空转唤醒
    async fn sleep_or_pending(at: Option<tokio::time::Instant>) {
        match at {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending::<()>().await,
        }
    }

    // REPL 主循环：每次发起 readline 前，先打印一条青色分隔线，把「上一轮运行时输出区」
    // 与「本次输入条」隔开，使输入条始终有清晰的视觉边界。
    let divider = cli_color(&"─".repeat(72), "\x1b[1;36m");
    // readline 是否正握在读线程手里。true 时不再发起第二条（两条 readline 会从同一个
    // 控制台输入缓冲抢按键）：后台工作跑完就接着等同一条的结果。
    let mut awaiting_input = false;

    // 打开期间周期检查 + 自动安装（与 TUI 同一套 staging 机制）：首次立即检查，
    // 之后每 25 分钟一次。装好（staging 完成）或安装失败都会把一条提示写进
    // `update_notes`，由下方提示符边界排空打印——不打断正在进行的输入/推理。
    let update_notes: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let notes = update_notes.clone();
        let current_version = env!("CARGO_PKG_VERSION").to_string();
        tokio::spawn(async move {
            use crate::updater::{
                check_and_auto_install, AutoInstallOutcome, UPDATE_CHECK_INTERVAL_SECS,
            };
            let mut interval =
                tokio::time::interval(std::time::Duration::from_secs(UPDATE_CHECK_INTERVAL_SECS));
            // 不允许补跑积压 tick（默认 Burst 会让慢网络下的失败累积成连查多次）
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // 首次 tick 立即返回 → 启动即检查一次
            interval.tick().await;
            // 首次失败一次性提示；后续失败只落日志（25 分钟一条会刷屏）
            let mut check_failure_notified = false;
            // 已提示过的「已装」版本（同版本重报去重；更高版本到达时重新提示）
            let mut installed_version: Option<String> = None;
            // 已提示过的安装失败 (版本, 原因)：持续断网时每个周期都失败，
            // 同版本同原因不再重复刷屏；原因/版本变化仍要可见。
            let mut install_failure_notified: Option<(String, String)> = None;
            loop {
                match check_and_auto_install(&current_version).await {
                    Ok(Some(AutoInstallOutcome::Installed { version })) => {
                        // staging 多版本并存，apply 取最高：装好后继续周期检查，
                        // 远端再发新版时补下最新包，一次重启直达最新版。
                        install_failure_notified = None;
                        if installed_version.as_deref() != Some(version.as_str()) {
                            installed_version = Some(version.clone());
                            if let Ok(mut v) = notes.lock() {
                                v.push(format!("✅ SinoCode v{version} 已装，重启可应用"));
                            }
                        }
                    }
                    Ok(Some(AutoInstallOutcome::InstallFailed { version, reason })) => {
                        if install_failure_notified.as_ref()
                            != Some(&(version.clone(), reason.clone()))
                        {
                            install_failure_notified = Some((version.clone(), reason.clone()));
                            if let Ok(mut v) = notes.lock() {
                                v.push(format!(
                                    "⚠ SinoCode v{version} 自动安装失败（{reason}）。可手动更新：https://github.com/chydroid/sinocode/releases"
                                ));
                            }
                        }
                        // 安装失败下个周期（25 分钟）自动重试
                    }
                    // 确认无更新 → 不打扰
                    Ok(None) => {}
                    // 检查失败（网络/TLS/限流）→ 落日志 + 首次失败一次性提示
                    // （v1.0.685：此前 Err 被静默吞掉，MITM 代理导致 TLS 校验
                    // 失败时用户数周无感知，误以为「已是最新版本」）。
                    Err(err) => {
                        tracing::warn!("周期更新检查失败: {err}");
                        if !check_failure_notified {
                            check_failure_notified = true;
                            if let Ok(mut v) = notes.lock() {
                                v.push(format!(
                                    "⚠ 更新检查失败（{err}）。每 25 分钟自动重试；可手动更新：https://github.com/chydroid/sinocode/releases"
                                ));
                            }
                        }
                    }
                }
                interval.tick().await;
            }
        });
    }

    /// 排空自动安装提示（提示符边界独占控制台时打印，不抢正在进行的输入/推理）。
    fn drain_update_notes(notes: &std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        if let Ok(mut v) = notes.lock() {
            for line in v.drain(..) {
                println!("{line}");
            }
        }
    }

    loop {
        if !awaiting_input {
            // 提示符边界：终端此刻空闲，先把到点的定时任务与 ambient 轮次排空。
            // 默认会话里一轮推理的审批提示要走 stdin 读答案，只有在这里执行才不会
            // 和读线程持有的控制台互相抢字符（见 `pump::idle_wake_allowed`）。
            pump::pump_due_work(session, false).await;
            // 自动安装提示同样在此独占控制台的时机打印（不打断输入/推理）
            drain_update_notes(&update_notes);
            println!("{}", divider);
            reader.readline(repl_prompt());
            awaiting_input = true;
        }

        // 自动批准会话才有空闲唤醒：用户没按键也能按时触发后台工作
        let wake = if pump::idle_wake_allowed(session) {
            pump::next_wake(session)
        } else {
            None
        };
        let waited = tokio::select! {
            biased;
            ev = reader.next_event() => Waited::Input(ev),
            _ = sleep_or_pending(wake) => Waited::Wake,
        };
        let ev = match waited {
            Waited::Wake => {
                // 跑完这一轮后台工作；用户那半行输入仍在读线程里，继续等它。
                // 空闲唤醒时 rustyline 握着控制台，需要独占控制台的载荷会推迟执行。
                pump::pump_due_work(session, true).await;
                continue;
            }
            Waited::Input(Some(ev)) => ev,
            Waited::Input(None) => {
                println!("\n[错误] 输入线程已退出，本次会话结束。");
                break;
            }
        };
        // Line/Interrupted/Eof/Failed 都意味着这次 readline 已经返回
        awaiting_input = false;

        match ev {
            ReadEv::Line(line) => {
                consecutive_read_errors = 0;

                // 多行输入块：Validator 让整块草稿留在同一可编辑缓冲里
                // （块内 ↑↓ 移行、首/末行边界翻历史，与 TUI 同语义），
                // Enter 遇闭标记行整块返回；这里剥掉开/闭标记行，正文作一条消息发送。
                if let Some(body) = crate::completer::multiline_body(&line) {
                    let full_input = body.trim().to_string();
                    if full_input.is_empty() {
                        continue;
                    }

                    // 整体添加到历史
                    reader.add_history(&full_input);
                    reader.save_history(&history_path);

                    // 发送给 Agent：与普通消息相同的 pinned-future + 循环 select。
                    // 此前这里把未固定的 future 直接放进 select——Ctrl+C 分支的
                    // continue 会把 future 连同内部的 JoinHandle 一起 drop，
                    // process_user_message 已取出的 agent_loop 永远放不回
                    // session，之后所有消息都降级成简化循环（丢审批/压缩/检查点）。
                    let cancel_slot = session.agent_cancel_token.clone();
                    let agent_fut = session.process_user_message(&full_input);
                    tokio::pin!(agent_fut);
                    let msg_result = loop {
                        tokio::select! {
                            biased;
                            _ = tokio::signal::ctrl_c() => {
                                let token = cancel_slot
                                    .lock()
                                    .ok()
                                    .and_then(|mut guard| guard.take());
                                if let Some(token) = token {
                                    token.cancel();
                                    println!("\n[中断] 正在取消当前推理...");
                                } else {
                                    println!("\n[中断] 推理正在收尾，请稍候...");
                                }
                            }
                            r = &mut agent_fut => break r,
                        }
                    };
                    if let Err(e) = msg_result {
                        println!("[错误] 处理消息失败: {}", e);
                    }
                    continue;
                }

                let trimmed = line.trim_end();
                // 空输入跳过
                if trimmed.is_empty() {
                    continue;
                }

                // 添加到历史并立即持久化（防止崩溃丢失）
                reader.add_history(trimmed);
                reader.save_history(&history_path);

                // 处理斜杠命令
                if trimmed.starts_with('/') {
                    // 斜杠命令同样纳入 Ctrl+C 监听：不监听时——(a) 若进程还没有
                    // 任何 ctrl_c 监听被 poll（预注册兜底除外），Ctrl+C 走系统默认
                    // 处理器硬杀进程；(b) 信号事件没有消费者时被静默丢弃，卡死的
                    // /command 既中断不了也退不出。命令本体不提供取消语义，
                    // Ctrl+C 在此仅提示并等待其自然结束。
                    let slash_fut = handle_slash_command(trimmed, session);
                    tokio::pin!(slash_fut);
                    let exit = loop {
                        tokio::select! {
                            biased;
                            _ = tokio::signal::ctrl_c() => {
                                println!("\n[中断] 斜杠命令不可取消，等待其自然结束...");
                            }
                            r = &mut slash_fut => break r,
                        }
                    };
                    if !exit {
                        break; // 退出命令
                    }
                    continue;
                }

                // DSH 插件命令兼容层：`dsh plugin ...` 是端上命令，不是聊天文本。
                // 与斜杠命令同一套 Ctrl+C 监听形状（命令本体不可取消，仅提示）。
                if let Some(dsh_cmd) = sinocode_plugins::parse_dsh_command(trimmed) {
                    let dsh_fut = handle_dsh_command(dsh_cmd, session);
                    tokio::pin!(dsh_fut);
                    loop {
                        tokio::select! {
                            biased;
                            _ = tokio::signal::ctrl_c() => {
                                println!("\n[中断] dsh 命令不可取消，等待其自然结束...");
                            }
                            _ = &mut dsh_fut => break,
                        }
                    }
                    continue;
                }

                // 普通文本：发送给 Agent
                //
                // 循环开头的青色分隔线已把「上一轮输出区」与「本次输入条」隔开；
                // 本轮输出结束后不再重复打印，下一轮循环开头再补一条新的分隔线。
                let cancel_slot = session.agent_cancel_token.clone();
                let agent_fut = session.process_user_message(trimmed);
                tokio::pin!(agent_fut);
                let msg_result = loop {
                    tokio::select! {
                        biased;
                        _ = tokio::signal::ctrl_c() => {
                            let token = cancel_slot
                                .lock()
                                .ok()
                                .and_then(|mut guard| guard.take());
                            if let Some(token) = token {
                                token.cancel();
                                println!("\n[中断] 正在取消当前推理...");
                            } else {
                                println!("\n[中断] 推理正在收尾，请稍候...");
                            }
                        }
                        r = &mut agent_fut => break r,
                    }
                };
                if let Err(e) = msg_result {
                    println!("[错误] 处理消息失败: {}", e);
                }
            }
            ReadEv::Interrupted => {
                // Ctrl+C（readline 期间）：不再直接退出，提示用户使用 /exit 退出
                if session.is_agent_running() {
                    session.interrupt_agent();
                    println!("[中断] 正在取消当前推理...");
                    continue;
                } else {
                    println!("请使用/exit来退出");
                    continue;
                }
            }
            ReadEv::Eof => {
                // Ctrl+D：退出
                println!("\n再见！");
                break;
            }
            ReadEv::Failed(err) => {
                // 非 Interrupted/Eof 的读取错误（控制台异常、非 UTF-8 转换失败等）：
                // 直接退出会丢掉整个会话的交互机会——提示重试，连续失败才退出
                consecutive_read_errors += 1;
                if consecutive_read_errors >= 3 {
                    println!(
                        "输入连续 {} 次读取失败（{}），退出会话。",
                        consecutive_read_errors, err
                    );
                    break;
                }
                println!(
                    "[警告] 读取输入失败（{}），已重试（{}/3）。",
                    err, consecutive_read_errors
                );
            }
            ReadEv::Unavailable(msg) => {
                // 读线程连编辑器都建不起来：没有输入端就不可能继续交互会话
                println!("[错误] {msg}，本次会话无法继续。");
                break;
            }
        }
    }

    // 输入线程收尾：把队列里最后一次 AddHistory/SaveHistory 落盘，再关通道并 join。
    // 主循环里的历史保存是异步投递的，不 join 的话进程退出可能抢在写盘之前。
    reader.shutdown(&history_path);

    // 会话结束，自动保存到持久化存储（防止数据丢失）
    // 仅在 --no-save 未设置时保存
    if !session.messages.is_empty() && !session.no_save {
        let session_id = session
            .session_id
            .clone()
            .unwrap_or_else(|| sinocode_core::generate_session_id(None));
        match sinocode_core::session_store::SessionStore::default_path() {
            Ok(store) => 'save: {
                let existing = match store.load_existing(&session_id).await {
                    Ok(existing) => existing,
                    Err(e) => {
                        eprintln!(
                            "[警告] 会话 {} 存在但读取失败，已跳过自动保存以免覆盖原数据: {}",
                            session_id, e
                        );
                        // 跳过本次自动保存，但继续后续收尾（Dreaming / 崩溃快照清理）
                        break 'save;
                    }
                };
                let title = session
                    .messages
                    .first()
                    .and_then(|m| match &m.content {
                        sinocode_models::types::MessageContent::Text(t) => Some(
                            // 27 个汉字 / 52 个英文字母封顶（三端同一口径）
                            sinocode_core::session_title_ai::truncate_title(t),
                        ),
                        _ => None,
                    })
                    .or_else(|| Some("未命名会话".to_string()));
                let mut session_data = crate::slash::session::build_session_data(
                    existing,
                    session_id.clone(),
                    title,
                    session.messages.clone(),
                    session.current_context_snapshot().await,
                    crate::slash::session::runtime_entry_tree(session),
                    sinocode_core::session::SessionStatus::Completed,
                    crate::slash::session::runtime_goal_state(session),
                );
                if session_data.project_root.is_none() {
                    session_data.project_root =
                        Some(session.project_dir.to_string_lossy().into_owned());
                }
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
