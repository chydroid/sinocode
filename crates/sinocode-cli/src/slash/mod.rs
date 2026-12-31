// =============================================================================

// SinoCode CLI - 斜杠命令处理

// =============================================================================

use super::*;

mod dsh;

mod handlers;

mod plugin;

pub(crate) mod session;

// 重导出各子模块 handler，供 handle_slash_command 及外部 bare-name 调用

// DSH 兼容层：TUI（tui.rs）经 `crate::slash::` 路径调用，需公开重导出
pub(crate) use dsh::{dsh_install_reply, dsh_non_install_reply, handle_dsh_command};

use handlers::*;

use plugin::*;

use session::*;

/// `/ambient` 的目标参数：`args` 是 "/ambient" 之后的全部文本（含子命令），
/// 必须剔掉子命令本身，否则 `/ambient start 等待构建` 的目标会变成
/// 「start 等待构建」，泵每轮注入的提示词都带一个多余首词。
fn ambient_objective(args: &str, sub_cmd: &str) -> String {
    args.trim()
        .strip_prefix(sub_cmd)
        .map(str::trim)
        .filter(|rest| !rest.is_empty())
        .unwrap_or("继续当前任务")
        .to_string()
}

/// 清空当前会话上下文（`/clear` 与 `/new` 共用）。
///
/// 只清宿主镜像不够：真正送模型的是 AgentLoop 内部历史，下一轮 `run_single`
/// 仍会带着旧上下文，且结束后会把旧历史写回镜像。因此必须同时清：
/// AgentLoop 消息 + 压缩状态 + 条目树 + 上下文快照。
pub(crate) async fn reset_conversation(session: &mut ReplSession) {
    session.messages.clear();
    if let Some(agent_loop) = session.agent_loop.as_mut() {
        agent_loop.set_messages(Vec::new());
        // `set_messages` 末尾的 rehydrate 会以 reinject_summary_envelope
        // 收尾，把上一段对话的摘要重新写回 builder——不清就等于
        // 「/clear 之后模型还记得被折叠的旧内容」。必须显式清空。
        agent_loop.clear_compaction_state();
        // P4：整体重置语义——分支与 context_edit 一并清空
        agent_loop.reset_entry_tree();
        // `/clear`/`/new` 同时清除目标并留下墓碑：同一会话文件里的旧 events
        // 仍可能含 GoalUpdated(Some)，没有墓碑时重载会从事件流复活旧目标。
        agent_loop.clear_goal_condition();
    }
    *session.context_snapshot.write().await = None;
    session.planned_steps.clear();
    session.total_prompt_tokens = 0;
    session.total_completion_tokens = 0;
}

/// 定时任务「到点新建会话」的同步重置入口。
///
/// 泵在 `&mut ReplSession` 上调用，不能 await；这里的重置项全部是同步操作，
/// 与被 await 的 `reset_conversation` 共用同一份字段清单。
pub(crate) fn reset_conversation_for_new_session(session: &mut ReplSession) {
    session.messages.clear();
    if let Some(agent_loop) = session.agent_loop.as_mut() {
        agent_loop.set_messages(Vec::new());
        agent_loop.clear_compaction_state();
        agent_loop.reset_entry_tree();
        agent_loop.clear_goal_condition();
    }
    // 与 `reset_conversation` 同口径：压缩快照属于被清掉的会话，残留会让新会话
    // 灌回上一段对话的摘要。泵在同步上下文里调用，用 try_write 尽力清零。
    if let Ok(mut guard) = session.context_snapshot.try_write() {
        *guard = None;
    }
    session.planned_steps.clear();
    session.total_prompt_tokens = 0;
    session.total_completion_tokens = 0;
    // 下次 /save 生成新 ID（与 TUI `/new` 同语义）
    session.session_id = None;
    session.session_title = None;
    crate::terminal_title::sync_terminal_title(crate::terminal_title::CliSurface::Repl, None);
}

pub(crate) async fn handle_slash_command(cmd: &str, session: &mut ReplSession) -> bool {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let mut command = parts[0];
    let args = parts.get(1).copied().unwrap_or("");

    // 别名归一：parse 层承诺的别名（/compress /spend /rollback /code-review
    // /mem /task /todo /initialize 等）必须与规范名同义——此前大 match 只认
    // 规范名，别名落到 default 分支被误报「未知命令」（parse 单测承诺的行为
    // 与实际分发不一致）。只重定向有专用实现臂的系统命令；提示词类命令
    // （/tests /docs 等）本来就走 default 分支的 build_prompt，无需归一。
    if let Some((slash_cmd, _)) = SlashCommand::parse(cmd) {
        let canonical: Option<&str> = match slash_cmd {
            SlashCommand::Compact => Some("/compact"),
            SlashCommand::Cost => Some("/cost"),
            SlashCommand::Progress => Some("/progress"),
            SlashCommand::Rewind => Some("/rewind"),
            SlashCommand::Tree => Some("/tree"),
            SlashCommand::Branch => Some("/branch"),
            SlashCommand::Checkout => Some("/checkout"),
            SlashCommand::ContextEdit => Some("/context-edit"),
            SlashCommand::Review => Some("/review"),
            SlashCommand::Test => Some("/test"),
            SlashCommand::Memory => Some("/memory"),
            SlashCommand::Tasks => Some("/tasks"),
            SlashCommand::Init => Some("/init"),
            _ => None,
        };
        if let Some(canon) = canonical {
            command = canon;
        }
    }

    // 统一复用核心 SlashCommand 解析，确保 CLI 与 GUI 命令源一致
    if let Some((slash_cmd, slash_args)) = SlashCommand::parse(cmd) {
        match slash_cmd {
            SlashCommand::Clear => {
                reset_conversation(session).await;
                println!("对话历史已清空");
                return true;
            }
            SlashCommand::Save => {
                handle_save_session(session).await;
                return true;
            }
            SlashCommand::Export => {
                handle_export_session(session, &slash_args).await;
                return true;
            }
            SlashCommand::Runbook => {
                // E6：本地从系统变更台账生成并落盘，不进入模型。
                handle_runbook(session);
                return true;
            }
            SlashCommand::Feedback => {
                // #11：消息级反馈只落轨迹审计流，绝不进入模型历史。
                handle_feedback(session, &slash_args);
                return true;
            }
            SlashCommand::Reload => {
                // 对标 Pi `/reload`：hooks / 扩展 / skills / 提示词 / 项目配置
                // 一次热重载，并按 SessionStop → 重建 → SessionStart 通知扩展。
                match reload_plugin_runtime(session).await {
                    Ok(()) => {
                        println!("✓ 资源已热重载（hooks / 扩展 / skills / 提示词 / 项目配置）")
                    }
                    Err(e) => println!("✗ 热重载失败: {}", e),
                }
                return true;
            }
            _ => {}
        }
    }

    match command {
        "/trust" => {
            let root = session.project_dir.clone();
            match args.trim().to_lowercase().as_str() {
                "" | "status" => {
                    let status = sinocode_core::workspace_trust_status(&root);
                    println!("🔐 工作区: {}", root.display());
                    println!("   信任状态: {}", status);
                    match status {
                        sinocode_core::TrustStatus::Trusted => {
                            println!("   项目内 hooks / 扩展 / MCP / config.toml 已加载")
                        }
                        _ => {
                            println!("   未信任：仅加载全局资源；运行 /trust 信任，/trust off 撤销")
                        }
                    }
                }
                "off" | "untrust" => {
                    if sinocode_core::untrust_workspace(&root) {
                        match reload_plugin_runtime(session).await {
                            Ok(()) => println!("✓ 已撤销信任，并卸载项目内资源"),
                            Err(e) => println!("✓ 已撤销信任；插件运行时重载失败: {}", e),
                        }
                    } else {
                        println!("✗ 信任记录写入失败");
                    }
                }
                _ => {
                    if sinocode_core::trust_workspace(&root, Some("CLI /trust 命令")) {
                        match reload_plugin_runtime(session).await {
                            Ok(()) => println!(
                                "✓ 已信任工作区并重新加载项目资源；项目 config.toml 将在下次启动生效"
                            ),
                            Err(e) => println!("✓ 已信任工作区；插件运行时重载失败: {}", e),
                        }
                    } else {
                        println!("✗ 信任记录写入失败");
                    }
                }
            }
        }
        "/plugin" => {
            handle_plugin_slash(args, session).await;
        }
        "/permissions" => {
            handle_permissions_slash(args, session).await;
        }
        "/sandbox" => {
            handle_sandbox_slash(args, session).await;
        }
        "/memory" => {
            handle_memory_slash(args, session).await;
        }
        "/hooks" => {
            handle_hooks_slash(args, session).await;
        }
        "/mcp" => {
            handle_mcp_slash(args, session).await;
        }
        "/history" => {
            // 显示最近使用的命令历史
            let history_path = dirs::config_dir()
                .map(|d| d.join("sinocode").join("history"))
                .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/history"));
            let count = args.trim().parse::<usize>().unwrap_or(30);

            match std::fs::read_to_string(&history_path) {
                Ok(content) => {
                    let lines: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
                    let total = lines.len();
                    let start = total.saturating_sub(count);
                    println!(
                        "📋 命令历史记录 (共 {} 条，显示最近 {} 条):",
                        total,
                        total.min(count)
                    );
                    println!("{}", "─".repeat(60));
                    for (i, line) in lines.iter().enumerate().skip(start) {
                        println!("  {:>4}. {}", i + 1, line);
                    }
                    println!("{}", "─".repeat(60));
                }
                Err(_) => {
                    println!("ℹ️  暂无命令历史记录。");
                }
            }
        }
        "/help" | "/h" | "/?" => {
            if args.is_empty() {
                // 通用帮助
                println!();
                println!("SinoCode 交互命令:");
                println!("  /help [command]   显示此帮助信息，或指定命令的详细帮助");
                println!("  /history          显示最近使用的命令历史");
                println!("  /exit             退出 SinoCode");
                println!("  /quit             退出 SinoCode");
                println!("  /model <name>     切换模型");
                println!("  /models           列出所有可用模型");
                println!("  /mode <mode>      Agent 任务模式 (build/plan/compose/review/debug)");
                println!("  /plan             切换 Plan 模式（只读）");
                println!("  /approve          批准当前计划并执行");
                println!("  /reject           拒绝当前计划");
                println!("  /showplan         显示当前计划步骤");
                println!("  /compact          手动压缩上下文（LLM 摘要）");
                println!("  /resume [last|id] 会话内恢复历史会话（无参打开选择器，↑↓/数字/回车选中，直接回车即载入最近一条）");
                println!("  /ambient          后台自主循环模式");
                println!("  /recap            生成会话回顾摘要");
                println!("  /think            切换扩展思考模式");
                println!("  /think <level>    设置思考强度 (off/auto/low/medium/high/xhigh)");
                println!("  /fast             快速模式（更快、更便宜）");
                println!("  /normal           标准模式（默认）");
                println!("  /high             高级模式（更强、更全面）");
                println!("  /ultra            超级模式（动态工作流、并行子代理）");
                println!("  /review [files]   代码审查（安全性/性能/可维护性/风格）");
                println!("  /simplify <files> 代码简化分析");
                println!("  /init             生成 SINOCODE.md 项目指令初稿");
                println!("  /status           显示当前状态");
                println!("  /rewind [n|last]  回滚到指定检查点（默认回滚上一个）");
                println!("                   被回滚的对话不会丢：存入分支，用 /checkout 切回");
                println!("  /undo             撤销最近一次写操作（细粒度）");
                println!("  /redo             重做最近一次被撤销的操作");
                println!("  /checkpoints      列出所有检查点");
                println!("  /sessions         列出所有已保存的会话");
                println!("  /preview <id>     预览指定会话（不加载完整历史）");
                println!("  /schedule <cron> <cmd>   添加定时任务（cron 表达式）");
                println!("  /loop <interval> <cmd>   添加循环任务");
                println!("  /tasks            列出所有定时任务");
                println!("  /task-graph       显示本会话任务图（任务 / 状态 / 阻塞原因）");
                println!("  /style <style>    设置输出风格 (default/explanatory/learning/自定义)");
                println!("  /batch t1 | t2    并行执行多个任务（在独立 worktree 中）");
                println!("  /context          显示上下文使用情况");
                println!("  /cost [--all]     显示 Token 用量与成本（--all 跨会话汇总）");
                println!("  /tools-audit      审计工具 Token 成本");
                println!("  /capture          真实 token 捕获与沙箱拦截统计（TT-002/004）");
                println!("  /agents           列出自定义 Agent");
                println!("  /agent <name> [args]   调用自定义 Agent");
                println!("  /plugin [list|install|uninstall|search|marketplace|enable|disable|update|info]  插件/技能管理");
                println!("  /permissions [list|mode|add|remove|clear|tool|whitelist]  权限规则/模式/per-tool 策略/命令白名单管理");
                println!("  /sandbox [strict|network] [on|off]  沙箱严格模式与网络访问开关（与 GUI 共用）");
                println!("  /memory [show|open|path]  记忆文件管理");
                println!("  /hooks [list|event <EventName>]  Hooks 配置查看");
                println!("  /mcp [list|add|remove]  MCP 服务器管理");
                println!("  /trust [status|off]    工作区信任状态 / 信任 / 撤销信任");
                println!();
                println!("  内置斜杠命令（来自 slash_commands.rs，与 GUI 自动补全一致）:");
                for (cmd, desc) in sinocode_core::slash_commands::list_commands() {
                    println!("  /{:<16} {}", cmd.name(), desc);
                }
                // 列出自定义命令
                if !session.custom_commands.is_empty() {
                    println!();
                    println!("  自定义命令:");
                    for cmd in &session.custom_commands {
                        let hint = cmd.argument_hint.as_deref().unwrap_or("");
                        let desc = if cmd.description.is_empty() {
                            cmd.prompt
                                .lines()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(50)
                                .collect::<String>()
                        } else {
                            cmd.description.clone()
                        };
                        println!("  /{} {:<16} {}", cmd.name, hint, desc);
                    }
                }
                println!();
                println!("💡 提示: 使用 /help <command> 查看特定命令的详细帮助");
            } else {
                // 特定命令的详细帮助
                let cmd_name = args.trim().strip_prefix('/').unwrap_or(args.trim());
                match cmd_name {
                    "help" | "h" => {
                        println!("📖 /help [command] - 显示帮助信息");
                        println!("  用法: /help [command]");
                        println!("  示例: /help model");
                        println!("         /help /review");
                        println!(
                            "  说明: 不指定参数时显示所有命令列表，指定命令时显示其详细用法。"
                        );
                    }
                    "exit" | "quit" | "q" => {
                        println!("📖 /exit - 退出 SinoCode");
                        println!("  别名: /quit, /q");
                        println!("  说明: 退出当前交互式会话。未保存的会话会自动保存。");
                    }
                    "model" => {
                        println!("📖 /model - 切换当前使用的 AI 模型");
                        println!("  用法: /model <模型名称>");
                        println!("  示例: /model deepseek-v4-flash");
                        println!("         /model minimax-m2.5");
                        println!("         /model qwen3.7-max");
                        println!("  说明: 切换模型后，后续对话将使用新模型。");
                        println!("  提示: 使用 /models 查看所有可用模型。");
                    }
                    "models" => {
                        println!("📖 /models - 列出所有可用的 AI 模型");
                        println!("  用法: /models");
                        println!("  说明: 按提供商分组显示所有可用的模型列表。");
                    }
                    "plan" => {
                        println!("📖 /plan - 切换 Plan 模式（只读模式）");
                        println!("  用法: /plan");
                        println!("  说明: Plan 模式下，Agent 不会修改任何文件，");
                        println!("        只进行探索和分析，生成计划步骤。");
                        println!("  相关: /approve, /reject, /showplan");
                    }
                    "approve" => {
                        println!("📖 /approve - 批准当前计划并执行");
                        println!("  用法: /approve");
                        println!("  说明: 批准 Plan 模式下生成的计划，");
                        println!("        按顺序执行所有计划步骤。");
                    }
                    "reject" => {
                        println!("📖 /reject - 拒绝当前计划");
                        println!("  用法: /reject");
                        println!("  说明: 拒绝 Plan 模式下生成的计划，清空所有步骤。");
                    }
                    "showplan" => {
                        println!("📖 /showplan - 显示当前计划步骤");
                        println!("  用法: /showplan");
                        println!("  说明: 显示 Plan 模式下记录的待审批计划步骤。");
                    }
                    "compact" => {
                        println!("📖 /compact - 手动压缩对话上下文");
                        println!("  用法: /compact");
                        println!("  说明: 当对话历史过长时，压缩早期消息以节省 Token。");
                        println!("        保留系统消息和最近 4 条消息。");
                    }
                    "recap" => {
                        println!("📖 /recap - 生成会话回顾摘要");
                        println!("  用法: /recap");
                        println!("  说明: 使用当前模型生成对话的回顾摘要，");
                        println!("        包括已完成的工作和未完成的任务。");
                    }
                    "think" => {
                        println!("📖 /think - 切换扩展思考模式");
                        println!("  用法: /think [level]");
                        println!("  示例: /think");
                        println!("         /think high");
                        println!("  级别: low, medium, high, xhigh");
                        println!("  说明: 扩展思考模式让模型在回答前进行深度思考，");
                        println!("        适用于复杂问题。级别越高，思考预算越多。");
                    }
                    "fast" => {
                        println!("📖 /fast - 快速模式");
                        println!("  用法: /fast");
                        println!("  说明: 切换到快速模式（更快、更便宜），");
                        println!("        适用于简单任务。对标 Claude Code 的 /fast。");
                    }
                    "normal" => {
                        println!("📖 /normal - 标准模式（默认）");
                        println!("  用法: /normal");
                        println!("  说明: 切换到标准模式，平衡速度和质量。");
                    }
                    "high" => {
                        println!("📖 /high - 高级模式");
                        println!("  用法: /high");
                        println!("  说明: 切换到高级模式（更强、更全面），");
                        println!("        适用于复杂任务。对标 Claude Code 的 /xhigh。");
                    }
                    "ultra" => {
                        println!("📖 /ultra - 超级模式");
                        println!("  用法: /ultra");
                        println!("  说明: 切换到超级模式，使用动态工作流和并行子代理，");
                        println!("        适用于最复杂的任务。对标 Claude Code 的 Ultra。");
                    }
                    "review" => {
                        println!("📖 /review - 代码审查");
                        println!("  用法: /review [files]");
                        println!("  示例: /review");
                        println!("         /review src/main.rs src/lib.rs");
                        println!("  说明: 对指定文件或整个项目进行多维度审查，");
                        println!("  维度: 安全性、性能、可维护性、代码风格。");
                    }
                    "simplify" => {
                        println!("📖 /simplify - 代码简化分析");
                        println!("  用法: /simplify <文件路径>");
                        println!("  示例: /simplify src/main.rs");
                        println!("  说明: 分析代码复杂性，提出简化建议。");
                    }
                    "init" => {
                        println!("📖 /init - 生成 SINOCODE.md 项目指令初稿");
                        println!("  用法: /init");
                        println!("  说明: 根据项目结构生成 SINOCODE.md 文件，");
                        println!("        包含项目概述、技术栈、编码规范等。");
                        println!("  提示: 使用 /init! 强制覆盖已存在的文件。");
                    }
                    "status" => {
                        println!("📖 /status - 显示当前会话状态");
                        println!("  用法: /status");
                        println!("  说明: 显示当前模型、提供商、对话统计、工具等状态信息。");
                    }
                    "rewind" => {
                        println!("📖 /rewind - 回滚到指定检查点");
                        println!("  用法: /rewind [n|last|checkpoint_id]");
                        println!("  示例: /rewind       ← 回滚上一步");
                        println!("         /rewind 3     ← 回滚 3 步");
                        println!("         /rewind last  ← 回滚上一步");
                        println!("  说明: 回滚到指定检查点，恢复文件和对话历史。");
                    }
                    "undo" => {
                        println!("📖 /undo - 撤销最近一次写操作");
                        println!("  用法: /undo");
                        println!("  说明: 撤销最近一次文件写操作，支持多步撤销。");
                    }
                    "redo" => {
                        println!("📖 /redo - 重做最近一次被撤销的操作");
                        println!("  用法: /redo");
                        println!("  说明: 重做最近一次被撤销的写操作。");
                    }
                    "checkpoints" => {
                        println!("📖 /checkpoints - 列出所有检查点");
                        println!("  用法: /checkpoints");
                        println!("  说明: 显示所有保存的检查点列表，包括时间、触发原因等。");
                    }
                    "sessions" => {
                        println!("📖 /sessions - 列出所有已保存的会话");
                        println!("  用法: /sessions [search <关键词>]");
                        println!("  示例: /sessions");
                        println!("         /sessions search bug fix");
                        println!("  说明: 列出所有已保存的会话，支持搜索。");
                    }
                    "preview" => {
                        println!("📖 /preview - 预览指定会话");
                        println!("  用法: /preview <会话ID>");
                        println!("  示例: /preview abc12345");
                        println!("  说明: 预览指定会话的详细信息，不加载完整历史。");
                        println!("  提示: 使用 /sessions 查看所有会话及其 ID。");
                    }
                    "schedule" => {
                        println!("📖 /schedule - 添加定时任务");
                        println!("  用法: /schedule <cron表达式> <命令或提示词>");
                        println!("  示例: /schedule '0 9 * * 1-5' /review");
                        println!(
                            "  说明: 到点执行载荷：/ 开头按斜杠命令执行，否则作为提示词发给模型。"
                        );
                    }
                    "loop" => {
                        println!("📖 /loop - 添加循环任务");
                        println!("  用法: /loop <间隔> <命令或提示词>");
                        println!("  示例: /loop 5m /review");
                        println!("         /loop 1h /status");
                        println!("  间隔: s(秒) m(分) h(时) d(天)，最小 1 秒");
                        println!(
                            "  说明: 到点执行载荷：/ 开头按斜杠命令执行，否则作为提示词发给模型。"
                        );
                    }
                    "tasks" => {
                        println!("📖 /tasks - 列出所有定时任务");
                        println!("  用法: /tasks");
                        println!("  说明: 显示所有已配置的定时任务和循环任务。");
                    }
                    "task-graph" => {
                        println!("📖 /task-graph - 显示本会话任务图");
                        println!("  用法: /task-graph");
                        println!("  说明: 显示本会话任务、状态分布与派生阻塞原因（阻塞原因是派生视图，不持久化）。");
                    }
                    "style" => {
                        println!("📖 /style - 设置输出风格");
                        println!("  用法: /style <风格>");
                        println!("  示例: /style explanatory");
                        println!("         /style learning");
                        println!("  风格: default, explanatory, learning, <自定义指令>");
                        println!("  说明: 设置模型输出的风格偏好。");
                    }
                    "batch" => {
                        println!("📖 /batch - 并行执行多个任务");
                        println!("  用法: /batch task1 | task2 | task3");
                        println!("  示例: /batch add tests for utils | add tests for api");
                        println!("  说明: 在独立的 git worktree 中并行执行多个任务。");
                    }
                    "context" => {
                        println!("📖 /context - 显示上下文使用情况");
                        println!("  用法: /context");
                        println!("  说明: 显示当前对话的消息数、Token 使用量等信息。");
                    }
                    "cost" => {
                        println!("📖 /cost - 显示 Token 用量与成本估算");
                        println!("  用法: /cost [--all]");
                        println!("  示例: /cost");
                        println!("         /cost --all");
                        println!("  说明: --all 参数跨会话聚合显示历史总用量和成本。");
                    }
                    "tools-audit" => {
                        println!("📖 /tools-audit - 审计工具 Token 成本");
                        println!("  用法: /tools-audit");
                        println!("  说明: 按工具名聚合显示调用次数与 Token 消耗。");
                    }
                    "capture" => {
                        println!("📖 /capture - 真实 token 捕获与沙箱拦截统计");
                        println!("  用法: /capture");
                        println!("  说明: 读取本会话引擎原生 token id 捕获记录（vLLM/SGLang），");
                        println!("        并显示沙箱审计「检查 N 次、拦截 M 次」摘要。");
                        println!("  提示: 需 provider 开启 --return-tokens-as-token-ids 并配置 extra_body。");
                    }
                    "agents" => {
                        println!("📖 /agents - 列出自定义 Agent");
                        println!("  用法: /agents");
                        println!("  说明: 显示所有已加载的自定义 Agent 配置。");
                        println!("  提示: 在 .sinocode/agents/ 目录下创建 .md 文件定义 Agent。");
                    }
                    "agent" => {
                        println!("📖 /agent - 调用自定义 Agent");
                        println!("  用法: /agent <名称> [参数]");
                        println!("  示例: /agent architect design a new API");
                        println!("  说明: 调用指定名称的自定义 Agent 执行任务。");
                        println!("  提示: 使用 /agents 查看可用 Agent。");
                    }
                    "plugin" => {
                        println!("📖 /plugin - 插件/技能管理");
                        println!("  用法: /plugin <子命令> [参数]");
                        println!("  子命令:");
                        println!("    list                     列出已安装插件/技能");
                        println!("    install <name> [--git|--path] [--scope X]  安装");
                        println!("    uninstall <name>         卸载");
                        println!("    search <query>           搜索市场");
                        println!("    marketplace add/list/remove/update  市场管理");
                        println!("    enable <name>            启用插件");
                        println!("    disable <name>           禁用插件");
                        println!("    update [name]            更新插件");
                        println!("    info <name>              显示插件信息");
                    }
                    "permissions" => {
                        println!("📖 /permissions - 权限规则管理");
                        println!("  用法: /permissions <子命令> [参数]");
                        println!("  子命令:");
                        println!("    list               显示所有规则");
                        println!("    add allow|deny|ask <rule>  添加规则");
                        println!("    remove allow|deny|ask <rule>  移除规则");
                        println!("    clear [allow|deny|ask]  清空规则列表");
                        println!("  示例: /permissions add allow Bash(git status)");
                    }
                    "memory" => {
                        println!("📖 /memory - 记忆文件管理");
                        println!("  用法: /memory <子命令>");
                        println!("  子命令:");
                        println!("    show       显示已加载的记忆文件（默认）");
                        println!("    open       用编辑器打开项目记忆文件");
                        println!("    path       仅打印记忆文件路径");
                    }
                    "hooks" => {
                        println!("📖 /hooks - Hooks 配置查看");
                        println!("  用法: /hooks [list|event <EventName>]");
                        println!("  示例: /hooks");
                        println!("         /hooks event PreToolUse");
                        println!("  说明: 查看当前项目配置的 Hooks 触发器和事件。");
                    }
                    "mcp" => {
                        println!("📖 /mcp - MCP 服务器管理");
                        println!("  用法: /mcp <子命令> [参数]");
                        println!("  子命令:");
                        println!("    list                   列出已加载 MCP 服务器（默认）");
                        println!("    add <name> <command> [args...]  添加 MCP 服务器");
                        println!("    remove <name>          移除 MCP 服务器");
                        println!("  说明: 对标 Claude Code 的 MCP 服务器管理。");
                        println!("  配置文件: .mcp.json 或 .sinocode/mcp.json");
                    }
                    "history" => {
                        println!("📖 /history - 显示最近使用的命令历史");
                        println!("  用法: /history [n]");
                        println!("  示例: /history");
                        println!("         /history 20");
                        println!("  说明: 显示最近使用的命令历史记录。");
                    }
                    "diff" => {
                        println!("📖 /diff - 显示 Git 变更");
                        println!("  用法: /diff");
                        println!("  说明: 显示当前工作区的 Git 变更统计和完整 diff。");
                    }
                    "changes" => {
                        println!("📖 /changes - 显示当前会话修改的文件");
                        println!("  用法: /changes");
                        println!("  说明: 显示当前会话中修改的文件列表。");
                    }
                    "test" | "testfix" => {
                        println!("📖 /test - 测试驱动修复循环");
                        println!("  用法: /test [max_iterations]");
                        println!("  示例: /test");
                        println!("         /test 5");
                        println!("  说明: 运行测试，若失败则自动修复并重试，");
                        println!("        直到测试通过或达到最大迭代次数。");
                        println!("  默认迭代次数: 3，范围: 1-10");
                    }
                    "clear" => {
                        println!("📖 /clear - 清空对话历史");
                        println!("  用法: /clear");
                        println!("  说明: 清空当前对话历史，重置 Token 统计。");
                    }
                    "save" => {
                        println!("📖 /save - 保存当前会话");
                        println!("  用法: /save");
                        println!("  说明: 手动保存当前会话到持久化存储。");
                    }
                    "export" => {
                        println!("📖 /export - 导出当前会话");
                        println!("  用法: /export [--json|--jsonl|--html] [file]");
                        println!("  示例: /export");
                        println!("         /export --jsonl backup.jsonl");
                        println!("         /export --html page.html");
                        println!("  说明: 导出当前会话为 Markdown、JSON、JSONL 或 HTML 格式；");
                        println!(
                            "        未给旗标时按文件名扩展名推断格式（md/json/jsonl/html）。"
                        );
                    }
                    "runbook" => {
                        println!("📖 /runbook - 生成系统变更 runbook");
                        println!("  用法: /runbook");
                        println!("  说明: 从当前 AgentLoop 的系统变更台账生成 Markdown，");
                        println!("        写入 ~/.sinocode/sessions/<会话ID>.runbook.md 并打印绝对路径。");
                        println!("        仅覆盖当前进程/当前会话内刚发生的变更；不调用模型。");
                        println!("        GUI/TUI 暂未接入。");
                    }
                    _ => {
                        // 检查是否为自定义命令
                        if let Some(custom) =
                            session.custom_commands.iter().find(|c| c.name == cmd_name)
                        {
                            println!("📖 /{} - 自定义命令", custom.name);
                            if !custom.description.is_empty() {
                                println!("  描述: {}", custom.description);
                            }
                            if let Some(hint) = &custom.argument_hint {
                                println!("  参数: {}", hint);
                            }
                            if let Some(model) = &custom.model {
                                println!("  模型: {}", model);
                            }
                            println!("  提示内容: {}", truncate_str(&custom.prompt, 200));
                        } else {
                            println!("未知命令: /{}", cmd_name);
                            println!("使用 /help 查看所有可用命令。");
                            if let Some(s) = sinocode_core::slash_commands::suggest_command(
                                &format!("/{}", cmd_name),
                            ) {
                                println!("你是要输入 {} 吗？", s);
                            }
                        }
                    }
                }
            }
            println!();
        }
        "/new" | "/fresh" => {
            // 与 TUI `/new` 同语义：清空对话并开始新会话（下次 /save 生成新 ID）。
            reset_conversation(session).await;
            session.session_id = None;
            session.session_title = None;
            crate::terminal_title::sync_terminal_title(
                crate::terminal_title::CliSurface::Repl,
                None,
            );
            println!("已开始新会话：对话历史已清空，下次 /save 会生成新的会话 ID。");
            return true;
        }
        "/exit" | "/quit" | "/q" => {
            println!("再见！");
            return false;
        }
        "/model" => {
            if args.is_empty() {
                // 交互式编号选择（Claude Code 同款）：展平 router 双层清单，
                // 输入编号或模型名回车切换，直接回车取消
                let mut flat: Vec<(String, String)> = Vec::new();
                for provider_name in session.router.list_providers() {
                    if let Some(models) = session.router.list_models(provider_name) {
                        for m in models {
                            flat.push((provider_name.to_string(), m.clone()));
                        }
                    }
                }
                if flat.is_empty() {
                    println!("当前模型: {}", session.current_model);
                    println!("可用模型清单为空（provider 未声明）。用法: /model <模型名>");
                } else {
                    println!("当前模型: {}", session.current_model);
                    println!("── 可用模型（输入编号或模型名回车切换；直接回车取消）──");
                    for (i, (prov, m)) in flat.iter().enumerate() {
                        let marker = if *m == session.current_model {
                            " ← 当前"
                        } else {
                            ""
                        };
                        println!("  {:>3}. [{}] {}{}", i + 1, prov, m, marker);
                    }
                    print!("选择: ");
                    use std::io::Write as _;
                    let _ = std::io::stdout().flush();
                    let mut answer = String::new();
                    let _ = std::io::stdin().read_line(&mut answer);
                    match parse_model_choice(answer.trim(), &flat) {
                        Some(model) => {
                            if let Err(e) = session.switch_model(&model) {
                                println!("[错误] 切换模型失败: {}", e);
                            }
                        }
                        None => println!("已取消切换"),
                    }
                }
            } else {
                if let Err(e) = session.switch_model(args) {
                    println!("[错误] 切换模型失败: {}", e);
                }
            }
        }
        "/models" => {
            session.list_available_models();
        }
        // v1.0.442：会话内管理 provider。与子命令 `sinocode provider ...` 同源，
        // 但这里针对「正在对话中想换个 provider」的场景。
        "/provider" => {
            // 本函数返回 bool（是否继续会话）而非 Result，故按打印错误处理
            if let Err(e) = provider_cmd::handle_slash(args).await {
                println!("[错误] {}", e);
            }
        }
        "/plan" => {
            session.toggle_plan_mode();
        }
        "/approve" => {
            if let Err(e) = session.approve_plan().await {
                println!("[错误] 批准计划失败: {}", e);
            }
        }
        "/reject" => {
            session.reject_plan();
        }
        "/showplan" => {
            session.show_plan();
        }
        "/compact" => {
            // R-FIX-2026-10-12（CLI 补齐）：与 GUI 对齐，优先走 core 的 LLM 摘要压缩
            // （ContextManager::compact_conversation_direct）；provider 不可用或压缩失败时
            // 降级为本地裁剪。此前 CLI 的 /compact 只做「保留 system + 最近 4 条」的
            // 粗暴裁剪，早期上下文信息全部丢失（GUI 用的是 LLM 摘要）。
            //
            // 与 GUI 空闲路径同口径（v1.0.62x）：
            // - PreCompact/PostCompact 钩子（PreCompact 是 Gate，deny 直接终止）；
            // - 摘要提供商用 resolve_summarization_target 解析（显式配置 > 最近
            //   assistant 来源 > 当前 provider），否则「路由到更小模型」在手动压缩里失效；
            // - 压缩状态同步回 ContextSnapshot 槽，避免下一轮引擎失去摘要与水位。
            let running = session
                .agent_running
                .load(std::sync::atomic::Ordering::Relaxed);
            if running {
                if let Some(sid) = session.session_id.clone() {
                    sinocode_core::soft_interrupt::queue_manual_compact(&sid, args.trim());
                    println!("已排队压缩：Agent 会在下一个迭代边界执行 /compact。");
                } else {
                    println!("Agent 正在运行且会话未持久化，无法排队；请稍后重试");
                }
            } else if session.messages.len() <= 6 {
                println!("对话历史较短 ({} 条消息)，无需压缩", session.messages.len());
            } else {
                let provider = session
                    .router
                    .resolve_agent_provider_name()
                    .and_then(|n| session.router.get_provider(&n));
                match provider {
                    Some(p) => {
                        // 摘要路由：与运行中 step_compact 同一优先级链。
                        let target =
                            sinocode_core::context::ContextManager::resolve_summarization_target(
                                session.agent_cfg.compaction_summarization_model.as_deref(),
                                Some(session.current_model.as_str()),
                                &session.current_model,
                            );
                        let (target_provider, summarization_model) = target;
                        // 摘要 provider 必须按解析结果取实例：显式 `provider/model`
                        // 前缀 → 路由表按模型反查 → 当前 provider。旧实现拿「模型名」
                        // 当 provider 名查表，永远回落当前 provider（跨 provider 路由失效）。
                        let summarization_provider = if !target_provider.is_empty() {
                            session.router.get_provider(&target_provider).cloned()
                        } else {
                            session
                                .router
                                .resolve_provider_for_model(&summarization_model)
                                .and_then(|(name, _)| session.router.get_provider(&name).cloned())
                        }
                        .unwrap_or_else(|| p.clone());

                        // PreCompact 是 Gate：deny 必须干净终止本轮压缩。
                        if let Err(reason) = run_compact_hook(
                            &session.plugin_runtime,
                            sinocode_plugins::hooks::HookEvent::PreCompact,
                            session.session_id.as_deref().unwrap_or(""),
                            true,
                        )
                        .await
                        {
                            println!("压缩被 Hook 拦截：{reason}");
                            return true;
                        }

                        // 策略表命中的摘要输出上限同样生效（与运行中 step_compact 同口径）。
                        let provider_type = summarization_provider.provider_type();
                        let summary_max_tokens =
                            sinocode_core::context::ContextManager::resolve_model_compaction_policy(
                                &session.agent_cfg.compaction_model_policies,
                                provider_type.as_str(),
                                &summarization_model,
                            )
                            .and_then(|p| p.max_tokens);

                        println!(
                            "正在用模型摘要压缩上下文（摘要模型 {}，会调用一次 LLM）...",
                            summarization_model
                        );
                        let before_count = session.messages.len();
                        let mut msgs = std::mem::take(&mut session.messages);
                        match sinocode_core::context::ContextManager::compact_conversation_direct_with_budget(
                            &mut msgs,
                            summarization_provider.as_ref(),
                            args.trim(),
                            summary_max_tokens,
                        )
                        .await
                        {
                            // `Ok(None)` = 无需压缩 / 摘要未生效：不能当成功上报，
                            // 也不能把 msgs 写回（此时列表可能已被中途修改）。
                            Ok(None) => {
                                // 必须把 msgs 写回：`mem::take` 已把 session.messages
                                // 掏空，不还原等于整段历史丢失。
                                session.messages = msgs;
                                println!("本次没有产生有效压缩，上下文保持不变");
                            }
                            Ok(Some(_)) => {
                                session.messages = msgs;
                                if let Some(ref mut al) = session.agent_loop {
                                    al.set_messages(session.messages.clone());
                                    // 引擎长驻：压缩状态需同步回快照槽，
                                    // 否则 `/model` 重建 / 会话落盘会丢摘要。
                                    let snapshot = al.create_context_snapshot();
                                    *session.context_snapshot.write().await = Some(snapshot);
                                }
                                // PostCompact（Observer 口径）：只在真的发生压缩时发。
                                let _ = run_compact_hook(
                                    &session.plugin_runtime,
                                    sinocode_plugins::hooks::HookEvent::PostCompact,
                                    session.session_id.as_deref().unwrap_or(""),
                                    false,
                                )
                                .await;
                                println!(
                                    "✓ 上下文已压缩（LLM 摘要）：{} 条 → {} 条",
                                    before_count,
                                    session.messages.len()
                                );
                            }
                            Err(e) => {
                                session.messages = msgs; // 还原，避免丢历史
                                println!("LLM 摘要压缩失败: {}，降级为本地裁剪", e);
                                session.compact_context();
                                // 与成功分支同口径：本地裁剪只动了宿主侧
                                // `session.messages`，引擎内部仍是压缩前的完整历史。
                                // 不同步则下一轮 run_turn 成功后会用引擎旧历史整体
                                // 覆盖 `session.messages`，把本地裁剪（含「[上下文摘要]
                                // 已压缩 N 条」标记）静默抹掉。
                                if let Some(ref mut al) = session.agent_loop {
                                    al.set_messages(session.messages.clone());
                                }
                            }
                        }
                    }
                    None => {
                        println!("未配置模型提供商，降级为本地裁剪压缩");
                        session.compact_context();
                        // 同上：本地裁剪后必须同步引擎历史，否则下一轮引擎
                        // 会用压缩前的旧历史覆盖宿主侧裁剪结果。
                        if let Some(ref mut al) = session.agent_loop {
                            al.set_messages(session.messages.clone());
                        }
                    }
                }
            }
        }
        "/ambient" => {
            let sub_cmd = if args.is_empty() {
                "help"
            } else {
                args.split_whitespace().next().unwrap_or("help")
            };
            match sub_cmd {
                "start" | "s" => {
                    // 默认配置与 AmbientSafetyLimits::default 一致：5 分钟一轮、
                    // 最多 100 轮 / 累计 1 小时，成本 $1.00 或连续 3 轮出错即停；
                    // 单轮工具预算取 config.toml [ambient]（低于 500 按 500）
                    let objective = ambient_objective(args, sub_cmd);
                    let session_id = session
                        .session_id
                        .clone()
                        .unwrap_or_else(|| "ambient_default".to_string());
                    let safety = AmbientSafetyLimits {
                        max_tool_calls_per_cycle: session.ambient_cfg.max_tool_calls_per_cycle,
                        ..AmbientSafetyLimits::default()
                    };
                    let budget = safety.effective_tool_call_budget();
                    let config = AmbientConfig {
                        session_id: format!("{}_ambient", session_id),
                        objective,
                        schedule: AmbientSchedule::Fixed { interval_secs: 300 },
                        safety,
                        started_at: chrono::Utc::now(),
                        tags: vec!["interactive".to_string()],
                    };
                    if start_ambient(config) {
                        println!("✅ Ambient 已启动：每 5 分钟一轮，最多 100 轮 / 累计 1 小时；成本达 $1.00 或连续 3 轮出错即停");
                        println!("单轮工具调用预算 {budget} 次，超支的轮次记一次错误（config.toml [ambient] max_tool_calls_per_cycle 可调，低于 500 按 500）。");
                        println!("每轮把目标作为一条消息注入本会话（与你自己发的消息同一条链路），跑完记账。");
                        println!("触发时机：默认在你这一轮结束回到提示符时，--yes 会话按墙钟即时；只活在本进程，退出即不再循环。");
                        println!("💡 使用 /ambient stop 停止，/ambient status 查看状态");
                    } else {
                        println!("❌ Ambient 模式启动失败（可能已有同名会话）");
                    }
                }
                "stop" | "exit" => {
                    let session_id = session
                        .session_id
                        .clone()
                        .unwrap_or_else(|| "ambient_default".to_string());
                    if stop_ambient(&format!("{}_ambient", session_id)) {
                        println!("🛑 Ambient 模式已停止");
                    } else {
                        println!("⚠️ 未找到正在运行的 Ambient 会话");
                    }
                }
                "status" | "list" => {
                    let sessions = list_active_sessions();
                    if sessions.is_empty() {
                        println!("📭 当前没有活跃的 Ambient 会话");
                    } else {
                        println!("📊 活跃的 Ambient 会话:");
                        for sid in &sessions {
                            if let Some(report) = status_report(sid) {
                                println!("  {}", report);
                            }
                        }
                    }
                }
                _ => {
                    println!("Ambient 模式 - 后台自主循环");
                    println!("  /ambient start [objective]  - 启动后台自主循环");
                    println!("  /ambient stop               - 停止后台循环");
                    println!("  /ambient status             - 查看活跃会话");
                    println!();
                    println!("循环由本会话推进：到点的一轮会把目标注入会话让模型推进一步，");
                    println!("默认在你的这一轮结束回到提示符时触发（--yes 会话按墙钟即时触发）。");
                    println!("状态只存在本进程，退出即停；轮次/时长/成本/连续错误四类上限任一触顶即终止。");
                    println!();
                    println!("示例:");
                    println!("  /ambient start 等待构建完成");
                    println!("  /ambient start 监控日志变化");
                }
            }
        }
        "/recap" => {
            if let Err(e) = session.execute_recap().await {
                println!("[错误] 生成会话回顾失败: {}", e);
            }
        }
        "/think" => {
            if args.is_empty() {
                session.toggle_thinking();
            } else {
                session.set_effort_level(args);
            }
        }
        "/status" | "/progress" => {
            session.show_status();
        }
        "/rewind" => {
            let target = if args.is_empty() { "last" } else { args };
            if let Err(e) = session.rewind_checkpoint(target).await {
                println!("[错误] 回滚失败: {}", e);
            }
        }
        // P4：运行时条目树（branch_at / switch_branch / context_edit）
        "/tree" | "/branches" => {
            session.list_entry_tree();
        }
        "/branch" => {
            if let Err(e) = session.branch_at_entry(args.trim()) {
                println!("[错误] 开分支失败: {}", e);
            }
        }
        "/checkout" => {
            if let Err(e) = session.checkout_branch(args.trim()) {
                println!("[错误] 切换分支失败: {}", e);
            }
        }
        "/context-edit" => {
            if let Err(e) = session.context_edit_command(args) {
                println!("[错误] 上下文编辑失败: {}", e);
            }
        }
        "/undo" => match session.executor.undo_last().await {
            Ok(desc) => {
                println!("[撤销] {}", desc);
            }
            Err(e) => {
                println!("[错误] 撤销失败: {}", e);
            }
        },
        "/redo" => {
            // C1: 重做最近一次被撤销的写操作
            match session.executor.redo_last().await {
                Ok(desc) => {
                    println!("[重做] {}", desc);
                }
                Err(e) => {
                    println!("[错误] 重做失败: {}", e);
                }
            }
        }
        "/test" | "/testfix" => {
            // D4: 测试驱动修复循环（运行测试→失败→修复→重试）
            if let Err(e) = session.execute_test_fix(args).await {
                println!("[错误] 测试修复循环失败: {}", e);
            }
        }
        "/checkpoints" => {
            session.list_checkpoints();
        }
        // R-FIX-2026-10-12（CLI 补齐）：会话内恢复历史会话——崩溃恢复提示文案
        // 一直引导用户「使用 /resume {id}」，但该命令此前并不存在（只能退出后
        // 加 --resume 重启）。语义与启动期 --resume 一致：/resume last 或 /resume <id>
        "/resume" => {
            let target = args.trim();
            if target.is_empty() {
                // Claude 同款：无参打开会话选择器（↑↓/数字/回车/ Esc），直接回车即
                // 载入最近一条。非 TTY（管道/重定向/CI）时退化为打印用法，避免
                // 在不可交互的 stdin 上切 raw 模式/阻塞读键。
                if !crate::tty_enabled() || !crate::stdin_interactive() {
                    println!("非交互环境，无法打开选择器。用法：/resume last 或 /resume <会话ID>（/sessions 可列出全部）");
                } else {
                    if let Err(e) = resume_session_picker(session).await {
                        println!("[错误] 打开会话选择器失败: {}", e);
                    }
                }
            } else {
                match SessionStore::default_path() {
                    Ok(store) => {
                        let session_id = if target == "last" {
                            let last_file = dirs::config_dir()
                                .map(|d| d.join("sinocode").join("last_session"))
                                .unwrap_or_else(|| {
                                    std::path::PathBuf::from(".sinocode/last_session")
                                });
                            let pointer = std::fs::read_to_string(&last_file)
                                .ok()
                                .map(|id| id.trim().to_string())
                                .filter(|id| !id.is_empty());
                            // 0 条消息的空壳会话不可恢复：指针指向空壳或失效时，
                            // 回退到最近一条有内容的会话。
                            let mut list = store.list().await.unwrap_or_default();
                            list.retain(|m| {
                                m.message_count > 0
                                    && !sinocode_core::session_store::is_continuation_session_title(
                                        m.title.as_deref().unwrap_or(""),
                                    )
                            });
                            list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
                            match pointer {
                                Some(id) if list.iter().any(|m| m.id == id) => id,
                                _ => match list.first() {
                                    Some(m) => m.id.clone(),
                                    None => {
                                        println!("[警告] 没有可恢复的历史会话");
                                        String::new()
                                    }
                                },
                            }
                        } else {
                            target.to_string()
                        };
                        if !session_id.is_empty() {
                            match store.load_with_continuations(&session_id).await {
                                Ok(data) => {
                                    resume_session_into(session, session_id, data).await;
                                }
                                Err(e) => {
                                    println!("恢复会话失败 (ID: {}): {}", session_id, e);
                                    println!("使用 /sessions 查看可用会话");
                                }
                            }
                        }
                    }
                    Err(e) => println!("[警告] 无法初始化会话存储: {}", e),
                }
            }
        }
        "/goal" => {
            use sinocode_core::goal_evaluator::GoalCondition;
            let (sub, body) = {
                let mut it = args.splitn(2, char::is_whitespace);
                (
                    it.next().unwrap_or("").to_lowercase(),
                    it.next().unwrap_or("").trim().to_string(),
                )
            };
            match session.agent_loop.as_mut() {
                Some(agent_loop) => match sub.as_str() {
                    "set" => {
                        if body.is_empty() {
                            println!(
                                "用法: /goal set <目标条件描述>（收尾仲裁将对照它判定任务完成）"
                            );
                        } else {
                            let mut goal = GoalCondition::custom(body.clone(), vec![]);
                            // 用户显式注册 = 授权自动续轮（DSH 对标：armed 语义，
                            // 但仅宿主命令开启；模型 create_goal 默认不开）。
                            goal.auto_continue = true;
                            agent_loop.set_goal_condition(goal);
                            println!("🎯 已注册目标条件：{body}");
                            println!(
                                "   任务收尾时 Goal Gate 将对照该条件仲裁，未达成会被要求继续"
                            );
                        }
                    }
                    "clear" => {
                        agent_loop.clear_goal_condition();
                        println!("已清除目标条件");
                    }
                    "pause" | "resume" => {
                        let max_goal_rounds = if sub == "resume" && !body.is_empty() {
                            body.parse::<usize>().ok().filter(|cap| *cap > 0)
                        } else {
                            None
                        };
                        if sub == "resume" && !body.is_empty() && max_goal_rounds.is_none() {
                            println!(
                                "用法: /goal resume [最大续轮数]（正整数；省略则保持当前上限）"
                            );
                        } else {
                            match agent_loop.apply_host_goal_action(
                                &sub,
                                None,
                                None,
                                max_goal_rounds,
                            ) {
                                Ok(receipt) => {
                                    println!("🎯 {}", receipt.lines().next().unwrap_or(""))
                                }
                                Err(reason) => println!("[目标] {reason}"),
                            }
                        }
                    }
                    "edit" => {
                        if body.is_empty() {
                            println!("用法: /goal edit <新目标描述>");
                        } else {
                            match agent_loop.apply_host_goal_action("edit", Some(body), None, None)
                            {
                                Ok(receipt) => {
                                    println!("🎯 {}", receipt.lines().next().unwrap_or(""))
                                }
                                Err(reason) => println!("[目标] {reason}"),
                            }
                        }
                    }
                    _ => match agent_loop.goal_condition() {
                        Some(goal) => {
                            println!(
                                "🎯 当前目标条件（{}）: {}",
                                format!("{:?}", goal.goal_type).to_lowercase(),
                                goal.description
                            );
                            let phase_label = match goal.phase {
                                sinocode_core::goal_evaluator::GoalPhase::Active => "进行中",
                                sinocode_core::goal_evaluator::GoalPhase::Paused => "已暂停",
                                sinocode_core::goal_evaluator::GoalPhase::Blocked => "受阻",
                                sinocode_core::goal_evaluator::GoalPhase::Complete => "已完成",
                            };
                            println!("  相位：{phase_label}（revision {}）", goal.revision);
                            if let Some(reason) = &goal.blocked_reason {
                                println!("  受阻原因：{}", reason.message);
                            }
                            if goal.auto_continue || goal.rounds_started > 0 {
                                println!(
                                    "  自动续轮：{}（已续 {} 轮）",
                                    if goal.auto_continue { "开" } else { "关" },
                                    goal.rounds_started
                                );
                            }
                            // criteria 逐条达成态：权威 = Goal Judge，
                            // 空 evaluations = 尚未评估（不显示假勾选）
                            let evaluations = agent_loop.last_goal_evaluations();
                            for (i, criterion) in goal.success_criteria.iter().enumerate() {
                                let evaluation = evaluations.iter().find(|e| e.index == i);
                                let mark = match evaluation {
                                    Some(e) if e.met => "✓ 已达成",
                                    Some(_) => "✗ 未达成",
                                    None => "· 未评估",
                                };
                                println!("  {mark}  {criterion}");
                                if let Some(e) = evaluation {
                                    if !e.reason.is_empty() {
                                        println!("      （{}）", e.reason);
                                    }
                                }
                            }
                            if goal.completed {
                                println!("  状态：已完成");
                            }
                        }
                        None => println!("当前未注册目标条件。用 /goal set <描述> 注册"),
                    },
                },
                None => println!("AgentLoop 未激活（简化循环），/goal 需要 AgentLoop 才能注册"),
            }
        }
        "/sessions" => {
            match SessionStore::default_path() {
                Ok(store) => {
                    // 支持 /sessions search <keyword> 子命令
                    if let Some(query) = args.strip_prefix("search ") {
                        let query = query.trim();
                        if query.is_empty() {
                            println!("用法: /sessions search <关键词>");
                            println!("搜索范围: 会话标题、ID、模型名（大小写不敏感）");
                            return true;
                        }
                        match store.search(query).await {
                            Ok(sessions) if sessions.is_empty() => {
                                println!("🔍 未找到匹配 '{}' 的会话", query);
                            }
                            Ok(sessions) => {
                                println!("🔍 搜索 '{}' 匹配 {} 个会话:", query, sessions.len());
                                println!("{}", "─".repeat(80));
                                for (i, meta) in sessions.iter().enumerate() {
                                    let title = meta.title.as_deref().unwrap_or("(未命名)");
                                    let time = meta.updated_at.format("%Y-%m-%d %H:%M");
                                    // 按字符截断：会话 ID 理论上可能含非 ASCII
                                    // （用户自定义/导入），按字节 &id[..8] 会 panic
                                    let preview_id: String = meta.id.chars().take(8).collect();
                                    println!(
                                        "  {:>3}. [{}] {} ({} 条消息, {:?}) {}",
                                        i + 1,
                                        preview_id,
                                        truncate_str(title, 40),
                                        meta.message_count,
                                        meta.status,
                                        time
                                    );
                                }
                                println!("{}", "─".repeat(80));
                                println!("💡 使用 /preview <id> 查看会话详情");
                            }
                            Err(e) => println!("[错误] 搜索会话失败: {}", e),
                        }
                    } else {
                        match store.list().await {
                            Ok(mut sessions) => {
                                // 与 /resume 同口径：空壳会话与「继续」片段都不是任务起点
                                sessions.retain(|m| {
                                    m.message_count > 0
                                        && !sinocode_core::session_store::is_continuation_session_title(
                                            m.title.as_deref().unwrap_or(""),
                                        )
                                });
                                if sessions.is_empty() {
                                    println!("📭 暂无已保存的会话");
                                } else {
                                    println!("📂 已保存的会话 (共 {} 个):", sessions.len());
                                    println!("{}", "─".repeat(80));
                                    let mut seq = 0usize;
                                    for group in
                                        sinocode_core::session_store::group_sessions_by_project(
                                            &sessions,
                                        )
                                    {
                                        let folder = group
                                            .label
                                            .rsplit(['/', '\\'])
                                            .find(|seg| !seg.is_empty())
                                            .unwrap_or(&group.label)
                                            .to_string();
                                        println!("📁 {}", folder);
                                        for meta in &group.sessions {
                                            seq += 1;
                                            let title = meta.title.as_deref().unwrap_or("(未命名)");
                                            let time = meta.updated_at.format("%Y-%m-%d %H:%M");
                                            let preview_id: String =
                                                meta.id.chars().take(8).collect();
                                            println!(
                                                "  {:>3}. [{}] {} ({} 条消息, {:?}) {}",
                                                seq,
                                                preview_id,
                                                truncate_str(title, 40),
                                                meta.message_count,
                                                meta.status,
                                                time
                                            );
                                        }
                                    }
                                    println!("{}", "─".repeat(80));
                                    println!("💡 使用 /preview <id> 查看会话详情");
                                    println!("💡 使用 /sessions search <关键词> 搜索会话");
                                }
                            }
                            Err(e) => println!("[错误] 列出会话失败: {}", e),
                        }
                    }
                }
                Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
            }
        }
        "/preview" => {
            if args.is_empty() {
                println!("用法: /preview <会话ID>");
                println!("提示: 使用 /sessions 查看所有会话及其 ID 前缀");
            } else {
                match SessionStore::default_path() {
                    Ok(store) => {
                        // 支持用 ID 前缀匹配
                        let target_id = args.trim();
                        let session_id = match store.list().await {
                            Ok(list) => {
                                // 先尝试精确匹配
                                if list.iter().any(|m| m.id == target_id) {
                                    Some(target_id.to_string())
                                } else {
                                    // 尝试前缀匹配
                                    let matches: Vec<_> = list
                                        .iter()
                                        .filter(|m| m.id.starts_with(target_id))
                                        .collect();
                                    match matches.len() {
                                        0 => None,
                                        1 => Some(matches[0].id.clone()),
                                        _ => {
                                            println!("⚠️ ID 前缀 '{}' 匹配到多个会话:", target_id);
                                            for m in matches {
                                                println!(
                                                    "  - {} {}",
                                                    m.id,
                                                    m.title.as_deref().unwrap_or("(未命名)")
                                                );
                                            }
                                            None
                                        }
                                    }
                                }
                            }
                            Err(_) => None,
                        };

                        match session_id {
                            Some(id) => {
                                match store.load_with_continuations(&id).await {
                                    Ok(data) => {
                                        println!("{}", "═".repeat(80));
                                        println!("📋 会话预览");
                                        println!("{}", "═".repeat(80));
                                        println!("  ID:         {}", data.id);
                                        println!(
                                            "  标题:       {}",
                                            data.title.as_deref().unwrap_or("(未命名)")
                                        );
                                        println!(
                                            "  创建时间:   {}",
                                            data.created_at.format("%Y-%m-%d %H:%M:%S UTC")
                                        );
                                        println!(
                                            "  更新时间:   {}",
                                            data.updated_at.format("%Y-%m-%d %H:%M:%S UTC")
                                        );
                                        println!("  状态:       {:?}", data.status);
                                        println!("  消息数:     {}", data.messages.len());
                                        if let Some(parent) = &data.parent_session_id {
                                            println!("  父会话:     {}", parent);
                                        }
                                        println!("{}", "─".repeat(80));

                                        // 显示前 3 条消息预览
                                        let preview_count = data.messages.len().min(3);
                                        if preview_count > 0 {
                                            println!("  前 {} 条消息预览:", preview_count);
                                            for msg in data.messages.iter().take(preview_count) {
                                                let (icon, label) = match msg.role.as_str() {
                                                    "system" => ("⚙️", "System"),
                                                    "user" => ("👤", "User"),
                                                    "assistant" => ("🤖", "Assistant"),
                                                    "tool" => ("🔧", "Tool"),
                                                    other => ("❓", other),
                                                };
                                                let content = msg.content.as_text();
                                                let preview = truncate_str(&content, 100);
                                                println!("    {} {}: {}", icon, label, preview);
                                            }
                                            if data.messages.len() > 3 {
                                                println!(
                                                    "    ... 还有 {} 条消息",
                                                    data.messages.len() - 3
                                                );
                                            }
                                        }
                                        println!("{}", "═".repeat(80));
                                        println!("💡 使用 /load <id> 加载完整会话（如已实现）");
                                    }
                                    Err(e) => println!("[错误] 加载会话失败: {}", e),
                                }
                            }
                            None => println!("[错误] 未找到匹配的会话: {}", target_id),
                        }
                    }
                    Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
                }
            }
        }
        "/review" => {
            if let Err(e) = session.execute_review(args).await {
                println!("[错误] 代码审查失败: {}", e);
            }
        }
        "/diff" => {
            // 显示所有未提交的 Git 变更
            let mut cmd = tokio::process::Command::new("git");
            cmd.arg("diff")
                .arg("--stat")
                .current_dir(&session.project_dir);
            #[cfg(target_os = "windows")]
            {
                cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            let output = cmd.output().await;
            match output {
                Ok(o) if o.status.success() => {
                    let stat = String::from_utf8_lossy(&o.stdout);
                    if stat.trim().is_empty() {
                        println!("✅ 没有未提交的变更");
                    } else {
                        println!("📊 变更统计:\n{}", stat);
                        // 显示完整 diff
                        let mut cmd2 = tokio::process::Command::new("git");
                        cmd2.arg("diff").current_dir(&session.project_dir);
                        #[cfg(target_os = "windows")]
                        {
                            cmd2.creation_flags(0x08000000);
                        }
                        let full_diff = cmd2.output().await;
                        if let Ok(d) = full_diff {
                            let diff_text = String::from_utf8_lossy(&d.stdout);
                            if !diff_text.trim().is_empty() {
                                println!("\n{}", diff_text);
                            }
                        }
                    }
                }
                Ok(o) => {
                    let err = String::from_utf8_lossy(&o.stderr);
                    println!("[错误] git diff 失败: {}", err);
                }
                Err(e) => {
                    println!("[错误] 无法执行 git: {}", e);
                }
            }
        }
        "/changes" => {
            // 显示当前会话修改的文件列表
            let mut cmd = tokio::process::Command::new("git");
            cmd.args(["status", "--short"])
                .current_dir(&session.project_dir);
            #[cfg(target_os = "windows")]
            {
                cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            let output = cmd.output().await;
            match output {
                Ok(o) if o.status.success() => {
                    let status = String::from_utf8_lossy(&o.stdout);
                    if status.trim().is_empty() {
                        println!("✅ 工作区干净，没有未提交的变更");
                    } else {
                        println!("📂 已变更的文件:\n{}", status);
                        let modified_count = status.lines().filter(|l| !l.is_empty()).count();
                        println!("\n共 {} 个文件已变更", modified_count);
                    }
                }
                Ok(o) => {
                    let err = String::from_utf8_lossy(&o.stderr);
                    println!("[错误] git status 失败: {}", err);
                }
                Err(e) => {
                    println!("[错误] 无法执行 git: {}", e);
                }
            }
        }
        "/context" => {
            // 显示上下文使用情况：有 AgentLoop 时用 core 的统一计量
            // （锚点优先 + 每条消息词法估算），否则退回累计用量。
            println!("┌─ 上下文使用情况 ─────────────────────┐");
            if let Some(ref al) = session.agent_loop {
                let measurement = al.measure_context();
                let threshold = al.config().compaction_threshold;
                println!("│ 当前估算 Token: {:<20} │", measurement.total);
                println!("│ 压缩阈值: {:<26} │", threshold);
                println!(
                    "│ 计量口径: {:<26} │",
                    if measurement.anchor_used {
                        "真实 usage 锚点"
                    } else {
                        "词法估算（无锚点）"
                    }
                );
                println!("│ 对话消息数: {:<24} │", measurement.per_message.len());
                // 最大消耗者（前 3 条）：帮助判断该压缩还是该精简工具输出
                let mut top: Vec<(usize, &sinocode_models::types::ChatMessage)> = al
                    .messages()
                    .iter()
                    .zip(measurement.per_message.iter())
                    .map(|(msg, tokens)| (*tokens, msg))
                    .collect();
                top.sort_by_key(|(tokens, _)| std::cmp::Reverse(*tokens));
                for (tokens, msg) in top.into_iter().take(3) {
                    if tokens == 0 {
                        continue;
                    }
                    let text = msg.content.as_text();
                    let preview: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    let preview: String = preview.chars().take(28).collect();
                    println!(
                        "│ 大项: {:<8} token  {:<6} {:<14} │",
                        tokens, msg.role, preview
                    );
                }
                if measurement.total > threshold {
                    println!("│ ⚠ 已超过压缩阈值，建议 /compact │");
                }
            } else {
                let total_tokens = session.total_prompt_tokens + session.total_completion_tokens;
                println!("│ 对话消息数: {:<24} │", session.messages.len());
                println!("│ 累计输入 Token: {:<22} │", session.total_prompt_tokens);
                println!(
                    "│ 累计输出 Token: {:<22} │",
                    session.total_completion_tokens
                );
                println!("│ 总 Token: {:<27} │", total_tokens);
                if total_tokens > 100_000 {
                    println!("│ 💡 上下文较大，建议 /compact │");
                }
            }
            println!("│ 当前模型: {:<25} │", session.current_model);
            println!(
                "│ Plan Mode: {:<25} │",
                if session.plan_mode { "是" } else { "否" }
            );
            println!("│ 工具数量: {:<26} │", session.tools.len());
            println!("└──────────────────────────────────────┘");
        }
        "/cost" => {
            // /cost          显示当前会话用量
            // /cost --all    跨会话聚合显示历史总用量
            if args.trim() == "--all" {
                // 跨会话聚合
                match sinocode_core::session_store::SessionStore::default_path() {
                    Ok(store) => match store.aggregate_costs().await {
                        Ok(agg) => {
                            println!("┌─ 跨会话费用汇总（{} 个会话）────────┐", agg.session_count);
                            println!("│                                      │");
                            println!(
                                "│ 累计输入 Token:  {:>10}            │",
                                agg.total_input_tokens
                            );
                            println!(
                                "│ 累计输出 Token:  {:>10}            │",
                                agg.total_output_tokens
                            );
                            println!(
                                "│ 累计总 Token:    {:>10}            │",
                                agg.total_input_tokens + agg.total_output_tokens
                            );
                            println!("│                                      │");
                            println!("│ 累计成本:        ${:.6}            │", agg.total_cost_usd);
                            println!(
                                "│ 平均每会话:      ${:.6}            │",
                                agg.total_cost_usd / agg.session_count.max(1) as f64
                            );
                            println!("└──────────────────────────────────────┘");
                        }
                        Err(e) => println!("[错误] 聚合费用失败: {}", e),
                    },
                    Err(e) => println!("[错误] 无法定位会话存储目录: {}", e),
                }
            } else {
                // 显示当前会话 Token 用量与成本估算
                let prompt_tokens = session.total_prompt_tokens;
                let completion_tokens = session.total_completion_tokens;
                let total_tokens = prompt_tokens + completion_tokens;

                // 成本估算走统一模型目录（未登记模型回退 Sonnet 价格）
                let (input_rate, output_rate) =
                    sinocode_models::model_catalog::lookup(&session.current_model)
                        .and_then(|meta| meta.pricing)
                        .map(|cost| (cost.input_usd_per_mtok, cost.output_usd_per_mtok))
                        .unwrap_or((3.0, 15.0));

                let input_cost = (prompt_tokens as f64 / 1_000_000.0) * input_rate;
                let output_cost = (completion_tokens as f64 / 1_000_000.0) * output_rate;
                let total_cost = input_cost + output_cost;

                println!("┌─ Token 用量与成本（当前会话）──────┐");
                println!("│ 模型: {:<30} │", session.current_model);
                println!("│                                      │");
                println!(
                    "│ 输入 Token:  {:>10} (${:.6})      │",
                    prompt_tokens, input_cost
                );
                println!(
                    "│ 输出 Token:  {:>10} (${:.6})      │",
                    completion_tokens, output_cost
                );
                println!("│ 总 Token:    {:>10}                │", total_tokens);
                println!("│                                      │");
                println!("│ 总成本:      ${:.6}                │", total_cost);
                println!("│ 输入价格:    ${:.2}/M tokens       │", input_rate);
                println!("│ 输出价格:    ${:.2}/M tokens       │", output_rate);
                println!("│                                      │");
                println!("│ 提示: /cost --all 查看跨会话汇总    │");
                println!("└──────────────────────────────────────┘");
            }
        }
        "/capture" => {
            // TT-004: 真实 token 捕获统计（读取本会话落盘的 TokenCapture 事件）。
            // 这是 P2 的下游消费点：harness 侧只记录引擎原生 token id，
            // 绝不本地重分词；本命令把捕获结果呈现给用户。
            let sid = session.session_id.as_deref().unwrap_or("");
            if sid.is_empty() {
                println!("[信息] 当前会话尚无 id，无法读取 token 捕获轨迹。");
            } else {
                match sinocode_core::trajectory::read_session(sid) {
                    Ok(records) => {
                        let captures: Vec<_> = records
                            .iter()
                            .filter_map(|r| match &r.event {
                                sinocode_core::trajectory::TrajectoryEvent::TokenCapture {
                                    model,
                                    capture_level,
                                    prompt_token_count,
                                    completion_token_count,
                                    warnings,
                                    ..
                                } => Some((
                                    model,
                                    capture_level,
                                    prompt_token_count,
                                    completion_token_count,
                                    warnings,
                                )),
                                _ => None,
                            })
                            .collect();
                        if captures.is_empty() {
                            println!("[信息] 本会话无真实 token 捕获。需在 vLLM/SGLang 启动时开启 --return-tokens-as-token-ids 并配置 extra_body.return_token_ids。");
                        } else {
                            println!(
                                "┌─ 真实 token 捕获（{} 次模型调用）────────────┐",
                                captures.len()
                            );
                            for (model, level, pcid, ccid, warnings) in &captures {
                                let warn = if warnings.is_empty() {
                                    String::new()
                                } else {
                                    format!(" [告警: {}]", warnings.join(","))
                                };
                                println!(
                                    "│ {} · {} · prompt {} / completion {} token id{}",
                                    model, level, pcid, ccid, warn
                                );
                            }
                            println!("└──────────────────────────────────────────┘");
                        }
                    }
                    Err(e) => println!("[错误] 读取 token 捕获轨迹失败: {}", e),
                }
            }
            // TT-002: 审计拒绝统计的生产消费点（审查修复）。原提交只实现了
            // AuditLogger::deny_stats() → SandboxGuard::query_deny_stats() 两层
            // API，全仓无任何读取方——「审计只写不读」的缺口并未真正闭上。
            // /capture 是观测命令，顺势输出「检查 N 次、拦截 M 次」摘要。
            if let Some(ref guard) = session.sandbox_guard {
                let stats = guard.read().await.query_deny_stats();
                println!("{}", stats.summary());
                for (risk, n) in &stats.denied_by_risk {
                    println!("  拒绝[{}]: {} 次", risk, n);
                }
                for (op, n) in &stats.denied_by_operation {
                    println!("  拦截操作[{}]: {} 次", op, n);
                }
            }
        }
        "/tools-audit" => {
            // E3: 工具 Token 成本审计
            if let Some(ref al) = session.agent_loop {
                let stats = al.per_tool_token_stats();
                if stats.is_empty() {
                    println!("[信息] 当前会话尚未执行任何工具调用。");
                } else {
                    let total_calls: u64 = stats.iter().map(|s| s.call_count).sum();
                    let total_input: u64 = stats.iter().map(|s| s.input_tokens).sum();
                    let total_output: u64 = stats.iter().map(|s| s.output_tokens).sum();
                    let total_tokens = total_input + total_output;
                    let total_truncated: u64 = stats.iter().map(|s| s.truncated_count).sum();

                    println!(
                        "┌─ 工具 Token 成本审计（{} 个工具，{} 次调用）──────┐",
                        stats.len(),
                        total_calls
                    );
                    println!(
                        "│{:>20} │{:>6} │{:>10} │{:>10} │{:>10} │{:>8}│",
                        "工具", "调用", "输入T", "输出T", "总T", "截断"
                    );
                    println!(
                        "│{:─>20}─┼{:─>6}─┼{:─>10}─┼{:─>10}─┼{:─>10}─┼{:─>8}│",
                        "", "", "", "", "", ""
                    );
                    for s in &stats {
                        println!(
                            "│{:>20} │{:>6} │{:>10} │{:>10} │{:>10} │{:>8}│",
                            s.tool_name,
                            s.call_count,
                            s.input_tokens,
                            s.output_tokens,
                            s.total_tokens(),
                            s.truncated_count
                        );
                    }
                    println!(
                        "│{:─>20}─┼{:─>6}─┼{:─>10}─┼{:─>10}─┼{:─>10}─┼{:─>8}│",
                        "", "", "", "", "", ""
                    );
                    println!(
                        "│{:>20} │{:>6} │{:>10} │{:>10} │{:>10} │{:>8}│",
                        "合计",
                        total_calls,
                        total_input,
                        total_output,
                        total_tokens,
                        total_truncated
                    );
                    println!("└──────────────────────────────────────────────────────────────────────────────┘");
                    if total_truncated > 0 {
                        println!("[提示] {} 次工具结果被截断，考虑优化工具参数或分批处理以减少 token 浪费。", total_truncated);
                    }
                    // 高成本工具警告
                    if let Some(top) = stats.first() {
                        let avg = top.avg_tokens_per_call();
                        if avg > 2000.0 {
                            println!("[警告] 工具 '{}' 平均每次调用消耗 {:.0} tokens，建议评估是否可优化。", top.tool_name, avg);
                        }
                    }
                }
            } else {
                println!("[错误] AgentLoop 未创建，无法获取工具审计数据。");
            }
        }
        "/init" => {
            // 生成 SINOCODE.md 初稿
            let project_root = session.project_dir.clone();
            match sinocode_core::generate_init_instructions(&project_root) {
                Ok(content) => {
                    let target = project_root.join("SINOCODE.md");
                    if target.exists() {
                        println!("[警告] SINOCODE.md 已存在。使用 /init! 覆盖。");
                    } else {
                        match std::fs::write(&target, &content) {
                            Ok(_) => {
                                println!("[完成] 已生成 {}", target.display());
                                println!("请根据项目实际情况修改内容。");
                            }
                            Err(e) => println!("[错误] 写入失败: {}", e),
                        }
                    }
                }
                Err(e) => println!("[错误] 生成失败: {}", e),
            }
        }
        "/init!" => {
            // 强制覆盖生成 SINOCODE.md
            let project_root = session.project_dir.clone();
            match sinocode_core::generate_init_instructions(&project_root) {
                Ok(content) => {
                    let target = project_root.join("SINOCODE.md");
                    match std::fs::write(&target, &content) {
                        Ok(_) => {
                            println!("[完成] 已覆盖生成 {}", target.display());
                        }
                        Err(e) => println!("[错误] 写入失败: {}", e),
                    }
                }
                Err(e) => println!("[错误] 生成失败: {}", e),
            }
        }
        "/simplify" => {
            if let Err(e) = session.execute_simplify(args).await {
                println!("[错误] 代码简化分析失败: {}", e);
            }
        }
        "/schedule" => {
            // 格式: /schedule "0 9 * * 1-5" /review
            let rest = args.trim();
            if rest.is_empty() {
                println!("用法: /schedule <cron表达式> <命令或提示词>");
                println!("示例: /schedule \"0 9 * * 1-5\" /review");
                println!("      /schedule \"*/5 * * * *\" /review");
                println!("      /schedule \"0 9 * * 1-5\" 汇总昨天的提交并列出风险点");
            } else {
                // 尝试解析带引号的 cron 表达式
                let (expression, command) = if let Some(rest) = rest.strip_prefix('"') {
                    // 带引号的 cron 表达式
                    if let Some(end_quote) = rest.find('"') {
                        let expr = &rest[..end_quote];
                        let cmd = rest[end_quote + 1..].trim();
                        (expr.to_string(), cmd.to_string())
                    } else {
                        println!("[错误] cron 表达式缺少闭合引号");
                        return true;
                    }
                } else {
                    // 不带引号：第一个空格前是 cron 表达式
                    let parts: Vec<&str> = rest.splitn(2, ' ').collect();
                    if parts.len() < 2 {
                        println!("用法: /schedule <cron表达式> <命令或提示词>");
                        println!("示例: /schedule \"0 9 * * 1-5\" /review");
                        return true;
                    }
                    (parts[0].to_string(), parts[1].to_string())
                };

                if command.is_empty() {
                    println!("[错误] 必须指定要执行的命令");
                    return true;
                }

                match session
                    .scheduler
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .add_cron_task(command.clone(), &expression, command, None)
                {
                    Ok(id) => {
                        println!("已添加定时任务 (ID: {}, cron: {})", id, expression);
                        println!("cron 按本地时间解释；到点后载荷是斜杠命令就按命令执行，否则当作一条用户消息发给模型。");
                        println!("默认在你这一轮结束回到提示符时执行，--yes 会话按墙钟即时执行。");
                        println!("任务持久化到 ~/.sinocode/scheduled_tasks.json，跨进程/重启保留；到点才由本宿主触发执行。");
                    }
                    Err(e) => println!("添加定时任务失败: {}", e),
                }
            }
        }
        "/loop" => {
            // 格式: /loop 5m /review
            let rest = args.trim();
            if rest.is_empty() {
                println!("用法: /loop <间隔> <命令或提示词>");
                println!("示例: /loop 5m /review");
                println!("      /loop 1h /status");
                println!("      /loop 30m 检查 CI 状态，失败就定位第一个报错");
                println!("间隔单位: s(秒) m(分) h(时) d(天)，最小 1 秒");
            } else {
                let parts: Vec<&str> = rest.splitn(2, ' ').collect();
                if parts.len() < 2 {
                    println!("用法: /loop <间隔> <命令或提示词>");
                    println!("示例: /loop 5m /review");
                    return true;
                }
                let interval = parts[0];
                let command = parts[1].to_string();
                match session
                    .scheduler
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .add_interval_task(command.clone(), interval, command, None)
                {
                    Ok(id) => {
                        println!("已添加循环任务 (ID: {}, 间隔: {})", id, interval);
                        println!(
                            "到点后载荷是斜杠命令就按命令执行，否则当作一条用户消息发给模型。"
                        );
                        println!("默认在你这一轮结束回到提示符时触发，--yes 会话按墙钟即时；一轮推理进行中不会插队。");
                        println!("任务持久化到 ~/.sinocode/scheduled_tasks.json，跨进程/重启保留；到点才由本宿主触发执行。");
                    }
                    Err(e) => println!("添加循环任务失败: {}", e),
                }
            }
        }
        "/tasks" => {
            // 任务表可能刚被 TUI/GUI 或模型 schedule_* 工具在别的进程里登记/推进；
            // 不刷新的话列表会一直停在 REPL 启动时的那一份。
            crate::repl::pump::refresh_scheduler(&session.scheduler);
            let guard = session.scheduler.lock().unwrap_or_else(|e| e.into_inner());
            let tasks = guard.list_tasks();
            if tasks.is_empty() {
                println!("没有定时任务");
            } else {
                println!("定时任务列表 (共 {} 个):", tasks.len());
                println!("{}", "─".repeat(80));
                for task in tasks {
                    let status = if task.enabled { "启用" } else { "禁用" };
                    let schedule_desc = match &task.schedule {
                        sinocode_core::scheduler::ScheduleMode::Cron { expression } => {
                            format!("cron: {}", expression)
                        }
                        sinocode_core::scheduler::ScheduleMode::Interval {
                            seconds: _,
                            description,
                        } => format!("间隔: {}", description),
                        sinocode_core::scheduler::ScheduleMode::Once { delay_seconds } => {
                            format!("延迟: {}s", delay_seconds)
                        }
                    };
                    println!(
                        "[{}] {} - {} ({})",
                        task.id, status, task.command, schedule_desc
                    );
                    println!(
                        "  下次执行: {}  已执行: {} 次{}  最近投递: {}",
                        task.next_run.as_deref().unwrap_or("N/A"),
                        task.run_count,
                        match task.last_run.as_deref() {
                            // 次数为 0 时上次执行必然为空，报「上次」只会让人以为数据丢了
                            Some(at) if task.run_count > 0 => format!("  上次: {}", at),
                            _ => "  上次: 尚未触发".to_string(),
                        },
                        match &task.last_delivery {
                            Some(r) => match &r.detail {
                                Some(d) => format!("{}@{}({})", r.outcome.label(), r.at, d),
                                None => format!("{}@{}", r.outcome.label(), r.at),
                            },
                            None => "无回执".to_string(),
                        }
                    );
                }
                println!("{}", "─".repeat(80));
                println!(
                    "任务表用户级持久化（~/.sinocode/scheduled_tasks.json），REPL/TUI/GUI 与模型工具共享。"
                );
                println!(
                    "到点只由「触发宿主」执行一次：本进程持锁时由 REPL 空闲泵触发；TUI/GUI 持锁时由它们的常驻 watcher 触发，本列表只读同步。"
                );
            }
        }
        "/task-graph" => {
            // 消费入口（规划「M5 对外暴露」→ 消费侧）：只读、无状态派生视图，
            // 阻塞原因由 Scheduler 现算（不写 task_event）。
            if !args.is_empty() {
                println!("用法: /task-graph（无参数）");
                return true;
            }
            match &session.task_event_host {
                Some(host) => {
                    let view = host.consumption();
                    print!("{}", view.render(session.session_id.as_deref()));
                }
                None => {
                    println!("本会话未启用任务图（保存关闭或任务事件装配未完成）");
                }
            }
        }
        "/style" => {
            let style_str = args.trim();
            if style_str.is_empty() {
                println!("当前输出风格: {}", session.output_style);
                println!("用法: /style <风格>");
                println!("可选: default, explanatory, learning, <自定义指令>");
            } else {
                let new_style = match style_str {
                    "default" => OutputStyle::Default,
                    "explanatory" => OutputStyle::Explanatory,
                    "learning" => OutputStyle::Learning,
                    other => OutputStyle::Custom {
                        instructions: other.to_string(),
                    },
                };
                session.output_style = new_style.clone();
                // R-FIX-2026-10-12（CLI 补齐）：同步进 AgentLoopConfig 并重建引擎——
                // 此前 /style 只改本地展示字段，output_style 从不进系统提示词，纯装饰
                session.agent_cfg.output_style = new_style.clone();
                session.rebuild_agent_loop();
                println!("输出风格已设置为: {}（已注入系统提示词）", new_style);
            }
        }
        // R-FIX-2026-10-12（CLI 补齐）：Agent 任务模式（与 GUI mode_get/mode_set 对齐）
        "/mode" => {
            let target = args.trim();
            if target.is_empty() {
                println!(
                    "当前 Agent 任务模式: {}",
                    session.agent_task_mode.display_name()
                );
                println!("用法: /mode <build|plan|compose|review|debug>");
                println!("  build   常规构建执行（默认）");
                println!("  plan    先规划后执行");
                println!("  compose 内容创作");
                println!("  review  代码/文档审查");
                println!("  debug   调试排障");
            } else {
                match sinocode_core::agent_mode::AgentMode::parse_str(target) {
                    Some(m) => {
                        session.agent_task_mode = m;
                        if let Some(ref mut al) = session.agent_loop {
                            al.set_agent_mode(session.agent_task_mode);
                        }
                        println!(
                            "Agent 任务模式已切换为: {}",
                            session.agent_task_mode.display_name()
                        );
                    }
                    None => {
                        println!(
                            "无效的任务模式: {}。可选: build, plan, compose, review, debug",
                            target
                        );
                    }
                }
            }
        }
        "/fast" => {
            session.set_agent_effort_level("fast");
        }
        "/normal" => {
            session.set_agent_effort_level("normal");
        }
        "/high" => {
            session.set_agent_effort_level("high");
        }
        "/ultra" => {
            session.set_agent_effort_level("ultra");
        }
        "/batch" => {
            // 格式: /batch task1 | task2 | task3
            // 或每行一个任务
            let tasks: Vec<&str> = args
                .split('|')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            if tasks.is_empty() {
                println!("用法: /batch task1 | task2 | task3");
                println!("每个任务将在独立的 git worktree 中并行执行");
                return true;
            }

            println!("启动 {} 个并行任务:", tasks.len());
            for (i, task) in tasks.iter().enumerate() {
                println!("  [{}] {}", i + 1, task);
            }

            // 使用 tokio 并行执行
            let results = session.execute_batch_tasks(tasks).await;

            println!("\n并行任务完成:");
            for (i, result) in results.iter().enumerate() {
                let status = if result.success { "✓" } else { "✗" };
                println!("  [{}] {} {}", i + 1, status, result.task);
                if result.success {
                    if !result.output.is_empty() {
                        println!("       输出: {}", result.output);
                    }
                } else {
                    println!("       错误: {}", result.error);
                }
            }
        }
        "/agents" => {
            // 列出所有自定义 Agent
            if session.custom_agents.is_empty() {
                println!("没有已加载的自定义 Agent");
                println!(
                    "提示: 在 .sinocode/agents/ 或 .claude/agents/ 目录下创建 .md 文件来定义 Agent"
                );
            } else {
                println!(
                    "已加载的自定义 Agent (共 {} 个):",
                    session.custom_agents.len()
                );
                println!("{}", "─".repeat(80));
                for agent in &session.custom_agents {
                    let model = agent.model.as_deref().unwrap_or("默认");
                    let tools = agent
                        .allowed_tools
                        .as_ref()
                        .map(|t| t.join(", "))
                        .unwrap_or_else(|| "所有".to_string());
                    println!("[{}] {}", agent.name, agent.description);
                    println!("  模型: {} | 工具: {}", model, tools);
                }
                println!("{}", "─".repeat(80));
                println!("使用 /agent <名称> [参数] 来调用 Agent");
            }
        }
        "/skills" => {
            // v1.0.463：CLI 技能发现入口（对齐 GUI @ 菜单的「技能」类）。
            //
            // 终端没有 @ 补全弹窗，用户无从知道已装技能的准确名称；这里以
            // PluginRuntime 的元数据为权威来源全量列出，并给出 CLI 唯一的
            // 显式调用语法 @skill:<名称>（run_single 自 v1.0.463 起会展开注入）。
            let runtime = session.plugin_runtime.read().await;
            let metadatas = runtime.list_skill_metadata();
            if metadatas.is_empty() {
                println!("没有已安装的技能。");
                println!("提示: /plugin search <关键词> 搜索市场，/plugin install <名称> 安装；");
                println!("      也可把技能目录放到 ~/.sinocode/skills/ 或项目 .sinocode/skills/。");
            } else {
                println!("已安装技能（共 {} 个）：", metadatas.len());
                println!("{}", "─".repeat(80));
                for m in &metadatas {
                    println!("• {}", m.name);
                    println!("    {}", m.description);
                    if !m.tags.is_empty() {
                        println!("    标签: {}", m.tags.join(", "));
                    }
                    if !m.triggers.is_empty() {
                        println!("    触发词: {}", m.triggers.join(", "));
                    }
                }
                println!("{}", "─".repeat(80));
                println!("显式调用：在消息中写 @skill:<名称>，该技能 SKILL.md 完整工作流会注入");
                println!("          当轮上下文，模型将严格按其执行（不依赖自动触发）。");
                println!("示例：按 @skill:{} 帮我处理这个任务", metadatas[0].name);
                println!("其它 @ 引用：@file:<路径> @folder:<路径> @symbol:<符号> @docs:<关键词> @url:<网址>");
            }
        }
        "/agent" => {
            // 调用自定义 Agent
            // 格式: /agent <name> [args...]
            let parts: Vec<&str> = args.splitn(2, ' ').collect();
            if parts.is_empty() || parts[0].is_empty() {
                println!("用法: /agent <名称> [参数]");
                println!("使用 /agents 查看可用的 Agent");
                return true;
            }
            let agent_name = parts[0];
            let agent_args = parts.get(1).copied().unwrap_or("");

            match session
                .custom_agents
                .iter()
                .find(|a| a.name == agent_name)
                .cloned()
            {
                Some(agent) => {
                    println!("[Agent /{}] 执行中...", agent.name);
                    if let Some(model) = &agent.model {
                        println!("[Agent] 使用模型: {}", model);
                    }
                    if let Some(tools) = &agent.allowed_tools {
                        if !tools.is_empty() {
                            println!("[Agent] 限制工具: {}", tools.join(", "));
                        }
                    }
                    if let Err(e) = session.process_with_agent(&agent, agent_args).await {
                        println!("[错误] 执行 Agent 失败: {}", e);
                    }
                }
                None => {
                    println!("[错误] 未找到 Agent: {}", agent_name);
                    println!("使用 /agents 查看可用的 Agent");
                }
            }
        }
        _ => {
            // 检查是否为自定义命令
            let cmd_name = command.strip_prefix('/').unwrap_or(command);
            // 尝试解析为内置 SlashCommand（/diagnostics、/verify、/security、/refactor、
            // /explain、/optimize、/tests、/docs、/fix、/commit 等 GUI 可用但此前
            // CLI 未实现分发、会误报"未知命令"的命令）
            if let Some((slash_cmd, _)) = SlashCommand::parse(command) {
                // Custom 表示未内置识别的命令（含用户配置的自定义命令）。
                // 注意：`SlashCommand::parse` 对任意 `/xxx` 恒返回 Some(Custom)，
                // 因此下方 `else if let Some(custom_cmd)` 分支永远走不到——必须在
                // Custom 这里直接查自定义命令（bug-audit-2026-12-20 B）。
                if let SlashCommand::Custom(_) = &slash_cmd {
                    if let Some(custom_cmd) = session
                        .custom_commands
                        .iter()
                        .find(|c| c.name == cmd_name)
                        .cloned()
                    {
                        let rendered = custom_cmd.render_prompt(args);
                        println!("[自定义命令 /{}] 执行中...", custom_cmd.name);

                        // 保存状态
                        let saved_model = session.current_model.clone();
                        let saved_tools = session.tools.clone();
                        let saved_override = session.router.user_override();
                        let saved_override_explicit = session.router.user_override_is_explicit();

                        // 应用命令配置
                        let mut rebuilt = false;
                        if let Some(model) = &custom_cmd.model {
                            println!("[命令] 使用模型: {}", model);
                            session.current_model = model.clone();
                            session.router.set_user_override(Some(model.clone()));
                            // 引擎构造时绑定 provider，仅改 override 不生效（/model 切换
                            // 之所以专门 rebuild 就是这个原因）——切完必须重建
                            session.rebuild_agent_loop();
                            rebuilt = true;
                        }
                        if let Some(allowed) = &custom_cmd.allowed_tools {
                            if !allowed.is_empty() {
                                if session.agent_loop.is_some() {
                                    println!("⚠️  AgentLoop 激活时 allowed_tools 暂不生效（仅简化循环路径生效）: {:?}", allowed);
                                }
                                println!("[命令] 限制工具: {}", allowed.join(", "));
                                session.tools = session
                                    .tools
                                    .iter()
                                    .filter(|t| {
                                        allowed.iter().any(|a| a == &t.function.name || a == "All")
                                    })
                                    .cloned()
                                    .collect::<Vec<_>>();
                            }
                        }

                        let result = session.process_user_message(&rendered).await;

                        // 恢复状态
                        session.current_model = saved_model;
                        session.tools = saved_tools;
                        // 连同显式语义一起还原：自动恢复写入的 override 不因命令还原
                        // 而被重新标记成用户显式选择（否则会绕过提供商冷却）。
                        session
                            .router
                            .restore_user_override(saved_override, saved_override_explicit);
                        if rebuilt {
                            // 恢复覆盖值后重建，绑定回原提供商
                            session.rebuild_agent_loop();
                        }

                        if let Err(e) = result {
                            println!("[错误] 执行自定义命令失败: {}", e);
                        }
                    } else {
                        // 未命中自定义命令：报未知命令（不再静默无输出）。
                        println!("未知命令: {}。输入 /help 查看可用命令", command);
                        if let Some(s) = sinocode_core::slash_commands::suggest_command(command) {
                            println!("你是要输入 {} 吗？", s);
                        }
                    }
                    return true;
                }
                {
                    match &slash_cmd {
                        // 这组命令 CLI 有专门实现（在其它 match 分支处理），无需走到这里
                        SlashCommand::Review
                        | SlashCommand::Test
                        | SlashCommand::Compact
                        | SlashCommand::Cost
                        | SlashCommand::Progress
                        | SlashCommand::Clear
                        | SlashCommand::Save
                        | SlashCommand::Runbook
                        | SlashCommand::Rewind
                        | SlashCommand::Undo
                        | SlashCommand::Redo
                        | SlashCommand::Reload => {
                            println!("未知命令: {}。输入 /help 查看可用命令", command);
                            if let Some(s) = sinocode_core::slash_commands::suggest_command(command)
                            {
                                println!("你是要输入 {} 吗？", s);
                            }
                        }
                        // 其余内置命令：渲染为自然语言指令，交给完整 AgentLoop 执行
                        _ => {
                            let result =
                                sinocode_core::slash_commands::build_prompt(&slash_cmd, args, None);
                            println!("[{}] 执行中...", slash_cmd.name());
                            if let Err(e) = session.process_user_message(&result.prompt).await {
                                println!("[错误] 执行命令 /{} 失败: {}", slash_cmd.name(), e);
                            }
                        }
                    }
                }
            } else {
                // SlashCommand::parse 对任意 /xxx 都返回 Some(Custom)，此分支理论上
                // 不可达；保留作为兜底，避免未来 parse 语义变化时静默无输出。
                println!("未知命令: {}。输入 /help 查看可用命令", command);
                if let Some(s) = sinocode_core::slash_commands::suggest_command(command) {
                    println!("你是要输入 {} 吗？", s);
                }
            }
        }
    }

    true
}

// ─────────────────────────────────────────────────────────────────────────────
// 会话选择器：/resume（无参）——Claude 同款交互
// ─────────────────────────────────────────────────────────────────────────────

/// CLI `/resume`（无参）的会话选择器（Claude 同款交互）
///
/// 列出历史会话，↑/↓/PgUp/PgDn 移动光标、直接输数字跳选、回车载入选中项、
/// Esc/Ctrl+C/q 取消。默认光标第 0 条（最近会话），故「不做任何移动直接回车」
/// 即载入上一次最新会话。非 TTY 时由调用方提前拦截。
///
/// 交互循环走 `spawn_blocking` + crossterm 事件读取：handle_slash_command 跑在
/// tokio async 上下文里，直接阻塞读键会卡死 worker；而 Windows 控制台的
/// `read_line` 拿不到方向键（被控制台行编辑吞掉），故必须临时切 raw 模式。
async fn resume_session_picker(session: &mut ReplSession) -> std::io::Result<()> {
    let store = match SessionStore::default_path() {
        Ok(s) => s,
        Err(e) => {
            println!("[错误] 无法初始化会话存储: {}", e);
            return Ok(());
        }
    };
    let mut list = match store.list().await {
        Ok(l) => l,
        Err(e) => {
            println!("[错误] 读取会话列表失败: {}", e);
            return Ok(());
        }
    };
    // 0 条消息的会话是空壳（旧版 TUI/CLI 启动期预落盘留下的），不可恢复；
    // 「继续」类续跑片段不是任务起点。两者都不出现在 /resume 选择器里。
    list.retain(|m| {
        m.message_count > 0
            && !sinocode_core::session_store::is_continuation_session_title(
                m.title.as_deref().unwrap_or(""),
            )
    });
    if list.is_empty() {
        println!("📭 暂无可恢复的历史会话。用 /save 保存当前会话后可再 /resume。");
        return Ok(());
    }
    list.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
    // 选择器按项目分组绘制，分组会把同一项目的会话聚到一起（A1,B1,A2 → A1,A2,B1）。
    // 编号、高亮与回车载入都按 list 下标取值，所以必须先按同一顺序展平，
    // 否则会话交错时回车会载入列表里另一条会话。
    let list: Vec<_> = sinocode_core::session_store::group_sessions_by_project(&list)
        .into_iter()
        .flat_map(|group| group.sessions)
        .collect();

    let list_for_thread = list.clone();
    let joined =
        tokio::task::spawn_blocking(move || pick_session_interactively(&list_for_thread)).await;
    let selected = match joined {
        Ok(result) => result?,
        Err(e) => return Err(std::io::Error::other(format!("选择器线程异常退出: {e}"))),
    };

    if let Some(id) = selected {
        match store.load_with_continuations(&id).await {
            Ok(data) => {
                resume_session_into(session, id, data).await;
            }
            Err(e) => {
                println!("恢复会话失败 (ID: {}): {}", id, e);
                println!("使用 /sessions 查看可用会话");
            }
        }
    } else {
        println!("已取消 /resume。");
    }
    Ok(())
}

/// 选择器的同步交互循环（在 `spawn_blocking` 线程里跑，终端临时切 raw 模式）
///
/// 返回 `Some(session_id)` = 用户选中；`None` = 用户取消（Esc/Ctrl+C/q 或读键失败）。
/// raw 模式用 RAII guard 恢复，提前 return / panic unwind 都不会把终端留在 raw。
fn pick_session_interactively(
    list: &[sinocode_core::session_store::SessionMetadata],
) -> std::io::Result<Option<String>> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::terminal::{Clear, ClearType};
    use crossterm::{cursor, execute, queue};

    /// raw 模式守卫：任何路径退出都恢复终端（含 panic 前的 unwind）
    struct RawModeGuard;
    impl Drop for RawModeGuard {
        fn drop(&mut self) {
            let _ = crossterm::terminal::disable_raw_mode();
            let _ = crossterm::execute!(std::io::stdout(), cursor::Show);
        }
    }

    let total = list.len();
    let max_rows = 18usize; // 选择器最多展示 18 条
    let rows = total.min(max_rows);
    let mut cursor: usize = 0; // 默认第 0 条 = 最近会话
    let mut num: u32 = 0;
    let mut scroll: usize = 0;
    let mut drawn = false;
    let mut last_block_lines = 0usize;

    crossterm::terminal::enable_raw_mode()?;
    let _guard = RawModeGuard;
    let mut out = std::io::stdout();
    use std::io::Write as _;
    let _ = execute!(out, cursor::Hide);

    let outcome = loop {
        // 可见窗口跟随光标，保证选中项总在窗口内
        if cursor >= scroll + rows {
            scroll = cursor - rows + 1;
        }
        if cursor < scroll {
            scroll = cursor;
        }
        // 重绘：回到上一帧块首行并清空（块高 rows + 4：标题/分隔/列表/分隔/提示）
        if drawn {
            queue!(
                out,
                cursor::MoveToColumn(0),
                cursor::MoveUp(last_block_lines as u16),
                Clear(ClearType::FromCursorDown)
            )?;
        }
        last_block_lines = draw_session_picker(&mut out, list, cursor, scroll, rows)?;
        drawn = true;

        match event::read()? {
            Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    num = 0;
                    cursor = cursor.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    num = 0;
                    if cursor + 1 < total {
                        cursor += 1;
                    }
                }
                KeyCode::PageUp | KeyCode::Char('u') => {
                    num = 0;
                    cursor = cursor.saturating_sub(5).min(total.saturating_sub(1));
                }
                KeyCode::PageDown | KeyCode::Char('d') => {
                    num = 0;
                    cursor = (cursor + 5).min(total.saturating_sub(1));
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    num = 0;
                    cursor = 0;
                }
                KeyCode::End | KeyCode::Char('G') => {
                    num = 0;
                    cursor = total.saturating_sub(1);
                }
                KeyCode::Char(c @ ('0'..='9')) => {
                    // 累积数字（1 起）即跳选；封顶防溢出，数字越界时不动光标
                    let d = c as u8 - b'0';
                    num = num.saturating_mul(10).saturating_add(d as u32).min(9999);
                    if num >= 1 && (num as usize) <= total {
                        cursor = num as usize - 1;
                    }
                }
                KeyCode::Backspace => num /= 10,
                KeyCode::Enter => {
                    // 回车：优先用已输入的数字，否则用当前光标（默认第 0 = 最近）
                    let idx = if num >= 1 && (num as usize) <= total {
                        num as usize - 1
                    } else {
                        cursor
                    };
                    break Some(list[idx].id.clone());
                }
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => break None,
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break None,
                _ => {}
            },
            // Resize/Paste/Mouse 等：下一轮重绘即可
            _ => {}
        }
    };

    // 收尾：清掉选择器块，把光标留在块首行，后续 println 接在对话流里
    queue!(
        out,
        cursor::MoveToColumn(0),
        cursor::MoveUp(last_block_lines as u16),
        Clear(ClearType::FromCursorDown)
    )?;
    out.flush()?;
    Ok(outcome)
}

/// 选择器单帧绘制：标题 + 分隔线 + 列表窗口 + 提示，选中行反显
///
/// 调用前光标须位于块首行行首；返回本帧实际绘制的行数，
/// 外层用它把光标移回块首行重绘或清屏。
fn draw_session_picker(
    out: &mut impl std::io::Write,
    list: &[sinocode_core::session_store::SessionMetadata],
    cursor: usize,
    scroll: usize,
    rows: usize,
) -> std::io::Result<usize> {
    use crossterm::queue;
    use crossterm::style::{Attribute, SetAttribute};

    let mut lines = 0usize;
    write!(out, "📂 恢复会话（{} 个）：\r\n", list.len())?;
    lines += 1;
    write!(out, "{}\r\n", "─".repeat(72))?;
    lines += 1;

    // `cursor` / `scroll` / `rows` 都以「会话」为单位；分组标题只影响绘制行数，
    // 不能计入会话索引（旧实现把标题算进 rendered，导致第二条之后的编号/高亮错位）。
    let mut session_idx = 0usize;
    for group in sinocode_core::session_store::group_sessions_by_project(list) {
        let group_start = session_idx;
        let group_end = group_start + group.sessions.len();
        let visible_start = group_start.max(scroll);
        let visible_end = group_end.min(scroll.saturating_add(rows));
        if visible_start < visible_end {
            let folder = group
                .label
                .rsplit(['/', '\\'])
                .find(|seg| !seg.is_empty())
                .unwrap_or(&group.label)
                .to_string();
            write!(out, "📁 {}\r\n", folder)?;
            lines += 1;
            for (offset, m) in group.sessions.iter().enumerate() {
                let i = group_start + offset;
                if i < scroll || i >= scroll.saturating_add(rows) {
                    continue;
                }
                let title = m.title.as_deref().unwrap_or("(无标题)");
                let time = m.updated_at.format("%m-%d %H:%M");
                let marker = if i == cursor { "▸ " } else { "  " };
                let idx = format!("{:>3}", i + 1);
                // 去掉会话 ID 列后，标题多显示 3 个字（34 → 37 字符）。
                let title_clip = truncate_str(title, 37);
                if i == cursor {
                    queue!(out, SetAttribute(Attribute::Reverse))?;
                }
                write!(
                    out,
                    "{marker}{idx}  {}  [{:>3} 条]  {}\r\n",
                    time, m.message_count, title_clip
                )?;
                if i == cursor {
                    queue!(out, SetAttribute(Attribute::Reset))?;
                }
                lines += 1;
            }
        }
        session_idx = group_end;
    }
    write!(out, "{}\r\n", "─".repeat(72))?;
    lines += 1;
    write!(
        out,
        " ↑↓/PgUp/PgDn:移动 · 数字:跳选 · 回车:载入 · Esc:取消\r\n"
    )?;
    lines += 1;
    out.flush()?;
    Ok(lines)
}

// ─────────────────────────────────────────────────────────────────────────────
// 辅助函数：退出前暂停，防止双击 exe 时窗口闪退
// ─────────────────────────────────────────────────────────────────────────────

/// 触发 Pre/PostCompact 钩子（与 GUI 空闲态 `/compact` 同一口径）。
///
/// `gate=true`（PreCompact）：`proceed=false` 视为拒绝并返回原因，调用方必须
/// 干净终止压缩。`gate=false`（PostCompact）：只记日志，不回滚已完成压缩
/// （Observer 语义）。
async fn run_compact_hook(
    plugin_runtime: &std::sync::Arc<tokio::sync::RwLock<sinocode_plugins::PluginRuntime>>,
    event: sinocode_plugins::hooks::HookEvent,
    session_id: &str,
    gate: bool,
) -> Result<(), String> {
    let hook_manager = plugin_runtime.read().await.hook_manager().clone();
    let ctx = sinocode_plugins::hooks::HookContext::new(event.clone())
        .with_session_id(session_id.to_string());
    let results = {
        let hm = hook_manager.read().await;
        hm.execute_hooks(event, &ctx).await
    };
    // Gate 判定看 `proceed`，不看理由文本：SDK 扩展可能构造 proceed=false 且无 reason。
    if !sinocode_plugins::hooks::results_should_proceed(&results) {
        let reason =
            sinocode_plugins::hooks::results_denial_reason(&results).unwrap_or("Hook 拒绝");
        if gate {
            return Err(reason.to_string());
        }
        tracing::warn!(
            "PostCompact hook 报告问题 (session={}): {}",
            session_id,
            reason
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ambient_objective, draw_session_picker};
    use sinocode_core::session_store::SessionMetadata;
    use sinocode_core::SessionStatus;

    /// 回归：`/ambient start <目标>` 的子命令不能被当成目标的一部分，
    /// 否则泵每轮注入的提示词都是「目标：start ...」。
    #[test]
    fn ambient_objective_strips_the_subcommand() {
        assert_eq!(ambient_objective("start 等待构建", "start"), "等待构建");
        assert_eq!(ambient_objective("s 盯日志", "s"), "盯日志");
        assert_eq!(ambient_objective("start", "start"), "继续当前任务");
        assert_eq!(ambient_objective("start   ", "start"), "继续当前任务");
    }

    /// 回归：分组标题不是会话，不能占用 `cursor` 的会话索引。
    #[test]
    fn draw_session_picker_numbers_sessions_across_project_groups() {
        let now = chrono::Utc::now();
        let meta =
            |id: &str, root: &str, updated_at: chrono::DateTime<chrono::Utc>| SessionMetadata {
                id: id.to_string(),
                title: Some(id.to_string()),
                created_at: now,
                updated_at,
                status: SessionStatus::Completed,
                message_count: 1,
                model: "test-model".to_string(),
                parent_session_id: None,
                project_root: Some(root.to_string()),
            };
        let list = vec![
            meta("a", "C:/proj-a", now),
            meta("b", "C:/proj-a", now - chrono::Duration::seconds(1)),
            meta("c", "C:/proj-b", now - chrono::Duration::seconds(2)),
        ];

        let mut out = Vec::new();
        let lines = draw_session_picker(&mut out, &list, 2, 0, 10).expect("绘制选择器失败");
        let text = String::from_utf8(out).expect("选择器输出应为 UTF-8");

        // 第三条第 3 号，且只有 c 被反显标记；旧实现会把它画成第 4 号。
        assert!(text.contains("▸   3  "), "第三条应被高亮且编号为 3: {text}");
        assert!(text.contains("条]  c"), "第三条标题应正常显示: {text}");
        assert!(!text.contains("▸   4  "), "第三条不应被编号为 4: {text}");
        // 标题 1 + 分隔 1 + 两个分组标题 2 + 三条会话 3 + 分隔 1 + 提示 1
        assert_eq!(lines, 9, "绘制行数应包含分组标题，供外层正确上移清屏");
    }

    /// `/resume` 列表第一列不再显示会话 ID（文件名太长），标题多出的宽度应给会话名。
    #[test]
    fn draw_session_picker_hides_session_id_column() {
        let now = chrono::Utc::now();
        let list = vec![SessionMetadata {
            id: "abcdef1234567890".to_string(),
            title: Some("识别得出的会话标题".to_string()),
            created_at: now,
            updated_at: now,
            status: SessionStatus::Completed,
            message_count: 3,
            model: "test-model".to_string(),
            parent_session_id: None,
            project_root: Some("C:/proj".to_string()),
        }];
        let mut out = Vec::new();
        draw_session_picker(&mut out, &list, 0, 0, 10).expect("绘制选择器失败");
        let text = String::from_utf8(out).expect("选择器输出应为 UTF-8");
        assert!(!text.contains("abcdef12"), "不应显示会话 ID: {text}");
        assert!(
            text.contains("识别得出的会话标题"),
            "应显示会话标题: {text}"
        );
    }

    /// 回归（bug-audit-2026-12-20 B）：`SlashCommand::parse` 对任意 `/xxx` 恒返回
    /// Some(Custom)，所以自定义命令必须在 `Custom` 分支里内联分发。
    ///
    /// 旧实现把自定义命令执行体放在 `else if let Some(custom_cmd)` 里，但该分支
    /// 永远不可达（parse 已先返回 Custom），导致所有自定义命令静默失效。
    #[test]
    fn custom_command_dispatched_inside_custom_branch() {
        // needle 用拼接构造：include_str! 读整个文件，若整串字面出现在测试里会自指
        // （断言「不存在」时假失败、断言「存在」时假通过）。
        fn has(src: &str, parts: &[&str]) -> bool {
            src.contains(&parts.concat())
        }
        let src = include_str!("mod.rs");

        // Custom 分支必须存在，且分支内直接查自定义命令。
        assert!(
            has(src, &["if let SlashCommand::Custom(_) = &", "slash_cmd"]),
            "必须在 Custom 分支内处理自定义命令"
        );
        assert!(
            has(src, &[".custom_", "commands"]) && has(src, &[".find(|c| c.name == ", "cmd_name)"]),
            "Custom 分支必须内联查找自定义命令"
        );
        // 旧不可达分支不得复活。
        assert!(
            !has(src, &["} else if let Some(", "custom_cmd) ="]),
            "不可达的 else if 自定义命令分支必须删除"
        );
    }
}
