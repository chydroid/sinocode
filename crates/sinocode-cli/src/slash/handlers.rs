use super::*;

/// /permissions 斜杠命令处理
///
/// 用法：
/// - `/permissions` 或 `/permissions list`：显示所有规则
/// - `/permissions add allow <rule>`：添加允许规则
/// - `/permissions add deny <rule>`：添加拒绝规则
/// - `/permissions add ask <rule>`：添加询问规则
/// - `/permissions remove allow <rule>`：移除匹配的允许规则
/// - `/permissions clear allow`：清空允许列表
pub(crate) async fn handle_permissions_slash(args: &str, session: &mut ReplSession) {
    let parts: Vec<&str> = args.splitn(3, ' ').collect();
    let sub = parts.first().copied().unwrap_or("list");

    match sub {
        // R-FIX-2026-10-12（CLI 补齐）：权限模式运行时切换（与 GUI 安全页对齐）。
        // strict=全部确认 / recommended=高风险确认(默认) / relaxed=仅 Dangerous 确认 /
        // full=全自动。executor 侧经句柄即时生效，AgentLoop 审批阈值经重建生效。
        "mode" => {
            let target = parts.get(1).copied().unwrap_or("").trim().to_string();
            if target.is_empty() {
                let current = session
                    .executor
                    .permission_mode_handle()
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                println!("当前权限模式: {}", current);
                println!("用法: /permissions mode <strict|recommended|relaxed|full>");
                println!("  strict      全部工具调用需确认");
                println!("  recommended 高风险才确认（默认）");
                println!("  relaxed     仅 Dangerous 级确认");
                println!("  full        全自动放行（谨慎）");
            } else if matches!(
                target.as_str(),
                "strict" | "recommended" | "relaxed" | "full"
            ) {
                *session
                    .executor
                    .permission_mode_handle()
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = target.clone();
                session.agent_cfg.permission_mode = target.clone();
                // 同步 core 校验器认知的合法模式集合（agent/）
                session.rebuild_agent_loop();
                println!("权限模式已切换为: {}", target);
                // 落盘 ~/.sinocode/config.toml：GUI 设置页与 TUI `/permissions mode`
                // 共用同一份文件，三端互通。此前 REPL 只改会话不落盘，GUI/TUI 看
                // 不到这里的切换。写盘失败仅提示本会话生效（不回滚内存放行）。
                match crate::runtime::persist_permission_mode_to_user_config(&target) {
                    Ok(()) => println!(
                        "  已写入 ~/.sinocode/config.toml（GUI 设置页与 TUI 共用，重启后仍有效）"
                    ),
                    Err(e) => println!("  [警告] 写盘失败（本会话仍已生效，重启后回旧值）: {e}"),
                }
            } else {
                println!(
                    "[错误] 无效权限模式: {}（可选 strict/recommended/relaxed/full）",
                    target
                );
            }
        }
        "list" | "" => {
            let rules = session
                .permission_rules
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            println!("📋 权限规则（持久化于 ~/.sinocode/permissions.json）");
            println!();
            print_permission_list("✅ Allow（自动通过）", &rules.allow);
            print_permission_list("⛔ Deny（自动拒绝）", &rules.deny);
            print_permission_list("❓ Ask（需要确认）", &rules.ask);
            if rules.allow.is_empty() && rules.deny.is_empty() && rules.ask.is_empty() {
                println!("  （无规则，全部使用默认行为）");
            }
        }
        "add" => {
            let list_name = match parts.get(1).copied() {
                Some(n) if n == "allow" || n == "deny" || n == "ask" => n,
                _ => {
                    println!("[错误] 用法: /permissions add <allow|deny|ask> <rule>");
                    println!("示例: /permissions add allow Bash(git push:*)");
                    return;
                }
            };
            let rule = parts.get(2).copied().unwrap_or("").trim();
            if rule.is_empty() {
                println!("[错误] 规则不能为空");
                println!("示例: /permissions add {} Bash(git status)", list_name);
                return;
            }
            {
                let mut rules = session
                    .permission_rules
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let target = match list_name {
                    "allow" => &mut rules.allow,
                    "deny" => &mut rules.deny,
                    _ => &mut rules.ask,
                };
                if target.iter().any(|r| r == rule) {
                    println!("ℹ️  规则已存在于 {} 列表: {}", list_name, rule);
                    return;
                }
                target.push(rule.to_string());
            }
            let rules = session
                .permission_rules
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Err(e) = save_permission_rules(&rules) {
                println!("[错误] 保存权限规则失败: {}", e);
            } else {
                println!("✓ 已添加 {} 规则: {}", list_name, rule);
                println!("  （立即生效）");
            }
        }
        "remove" => {
            let list_name = match parts.get(1).copied() {
                Some(n) if n == "allow" || n == "deny" || n == "ask" => n,
                _ => {
                    println!("[错误] 用法: /permissions remove <allow|deny|ask> <rule>");
                    return;
                }
            };
            let rule = parts.get(2).copied().unwrap_or("").trim();
            if rule.is_empty() {
                println!("[错误] 规则不能为空");
                return;
            }
            let removed = {
                let mut rules = session
                    .permission_rules
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let target = match list_name {
                    "allow" => &mut rules.allow,
                    "deny" => &mut rules.deny,
                    _ => &mut rules.ask,
                };
                let before = target.len();
                target.retain(|r| r != rule);
                before - target.len()
            };
            if removed > 0 {
                let rules = session
                    .permission_rules
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Err(e) = save_permission_rules(&rules) {
                    println!("[错误] 保存权限规则失败: {}", e);
                } else {
                    println!("✓ 已从 {} 列表移除 {} 条规则: {}", list_name, removed, rule);
                }
            } else {
                println!("ℹ️  未在 {} 列表中找到规则: {}", list_name, rule);
            }
        }
        "clear" => {
            let list_name = match parts.get(1).copied() {
                Some(n) if n == "allow" || n == "deny" || n == "ask" => n,
                None => {
                    // 清空全部
                    let mut rules = session
                        .permission_rules
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    rules.allow.clear();
                    rules.deny.clear();
                    rules.ask.clear();
                    drop(rules);
                    let rules = session
                        .permission_rules
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Err(e) = save_permission_rules(&rules) {
                        println!("[错误] 保存权限规则失败: {}", e);
                    } else {
                        println!("✓ 已清空所有权限规则");
                    }
                    return;
                }
                _ => {
                    println!("[错误] 用法: /permissions clear <allow|deny|ask>");
                    return;
                }
            };
            {
                let mut rules = session
                    .permission_rules
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let target = match list_name {
                    "allow" => &mut rules.allow,
                    "deny" => &mut rules.deny,
                    _ => &mut rules.ask,
                };
                target.clear();
            }
            let rules = session
                .permission_rules
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Err(e) = save_permission_rules(&rules) {
                println!("[错误] 保存权限规则失败: {}", e);
            } else {
                println!("✓ 已清空 {} 列表", list_name);
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: list, add, remove, clear");
        }
    }
}

/// 打印权限规则列表
pub(crate) fn print_permission_list(title: &str, rules: &[String]) {
    println!("{}", title);
    if rules.is_empty() {
        println!("  （空）");
    } else {
        for (i, r) in rules.iter().enumerate() {
            println!("  {}. {}", i + 1, r);
        }
    }
}

/// /memory 斜杠命令处理
///
/// 用法：
/// - `/memory` 或 `/memory show`：显示已加载的记忆文件路径及大小
/// - `/memory open`：用 $EDITOR（回退 notepad/vi）打开项目根记忆文件
/// - `/memory path`：仅打印记忆文件路径
pub(crate) async fn handle_memory_slash(args: &str, session: &mut ReplSession) {
    let sub = args.trim();
    match sub {
        "" | "show" => {
            println!("📝 记忆文件（SinoCode 兼容 CLAUDE.md / SINOCODE.md / AGENTS.md）");
            println!();
            // 全局记忆文件
            let global_candidates: Vec<(String, PathBuf)> = match dirs::home_dir() {
                Some(h) => vec![
                    (
                        "~/.sinocode/SINOCODE.md".to_string(),
                        h.join(".sinocode").join("SINOCODE.md"),
                    ),
                    (
                        "~/.claude/CLAUDE.md".to_string(),
                        h.join(".claude").join("CLAUDE.md"),
                    ),
                ],
                None => vec![],
            };
            println!("🌐 全局级（所有项目共享）:");
            for (label, path) in &global_candidates {
                print_memory_entry(label, path);
            }
            // 项目级记忆文件
            println!();
            println!("📂 项目级（团队共享，提交到 Git）:");
            let project_candidates = ["SINOCODE.md", "AGENTS.md", "CLAUDE.md"];
            for name in &project_candidates {
                let path = session.project_dir.join(name);
                let label = format!("./{}", name);
                print_memory_entry(&label, &path);
            }
            // 本地级
            println!();
            println!("🔒 本地级（个人覆盖，不提交 Git）:");
            let local_candidates = ["SINOCODE.local.md", "AGENTS.local.md", "CLAUDE.local.md"];
            for name in &local_candidates {
                let path = session.project_dir.join(name);
                let label = format!("./{}", name);
                print_memory_entry(&label, &path);
            }
        }
        "path" => {
            let project_memory = session.project_dir.join("SINOCODE.md");
            let global_memory = dirs::home_dir()
                .map(|h| h.join(".sinocode").join("SINOCODE.md"))
                .unwrap_or_else(|| PathBuf::from("~/.sinocode/SINOCODE.md"));
            println!("全局: {}", global_memory.display());
            println!("项目: {}", project_memory.display());
        }
        "open" => {
            // 优先打开项目级 SINOCODE.md，不存在则打开全局
            let project_memory = session.project_dir.join("SINOCODE.md");
            let target = if project_memory.exists() {
                project_memory
            } else if let Some(h) = dirs::home_dir() {
                let g = h.join(".sinocode").join("SINOCODE.md");
                if g.exists() {
                    g
                } else {
                    // 都不存在，创建项目级空文件
                    if let Err(e) = std::fs::write(&project_memory, "# SinoCode 项目记忆\n\n") {
                        println!("[错误] 创建记忆文件失败: {}", e);
                        return;
                    }
                    project_memory
                }
            } else {
                println!("[错误] 无法确定记忆文件路径");
                return;
            };
            println!("打开: {}", target.display());
            let editor = std::env::var("EDITOR")
                .or_else(|_| std::env::var("VISUAL"))
                .unwrap_or_else(|_| {
                    if cfg!(windows) {
                        "notepad".to_string()
                    } else {
                        "vi".to_string()
                    }
                });
            // R12-F9: 改用 tokio::process::Command 避免阻塞 tokio runtime worker 线程
            let mut cmd = tokio::process::Command::new(&editor);
            cmd.arg(&target);
            #[cfg(target_os = "windows")]
            {
                cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
            }
            match cmd.status().await {
                Ok(status) if status.success() => {
                    println!("✓ 编辑器已关闭，记忆文件已更新");
                }
                Ok(status) => {
                    println!("[警告] 编辑器退出码: {:?}", status.code());
                }
                Err(e) => {
                    println!("[错误] 启动编辑器 '{}' 失败: {}", editor, e);
                    println!("  手动编辑: {}", target.display());
                }
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: show, open, path");
        }
    }
}

/// 打印记忆文件条目（路径 + 大小/状态）
pub(crate) fn print_memory_entry(label: &str, path: &Path) {
    if path.exists() {
        match std::fs::metadata(path) {
            Ok(meta) => {
                let size_kb = meta.len() as f64 / 1024.0;
                println!(
                    "  ✓ {:<30} {:>8.1} KB  ({})",
                    label,
                    size_kb,
                    path.display()
                );
            }
            Err(_) => {
                println!("  ✓ {:<30}          {}", label, path.display());
            }
        }
    } else {
        println!("  ✗ {:<30}          （未创建）", label);
    }
}

/// /hooks 斜杠命令处理
///
/// 用法：
/// - `/hooks` 或 `/hooks list`：按事件分组显示所有已配置 hooks
/// - `/hooks event <EventName>`：只显示指定事件的 hooks
pub(crate) async fn handle_hooks_slash(args: &str, session: &mut ReplSession) {
    let parts: Vec<&str> = args.splitn(2, ' ').collect();
    let sub = parts.first().copied().unwrap_or("list");

    // 从项目根加载 hooks 配置（.sinocode/settings.json 和 .claude/settings.json）
    let mut hook_manager = sinocode_plugins::hooks::HookManager::new();
    hook_manager.set_project_root(session.project_dir.clone());
    let settings_candidates = [
        session.project_dir.join(".sinocode").join("settings.json"),
        session.project_dir.join(".claude").join("settings.json"),
    ];
    for path in &settings_candidates {
        if path.exists() {
            // R10-DEEP-024: 不再吞噬 hook 加载错误，输出警告便于用户排查配置问题
            if let Err(e) = hook_manager.load_from_settings(path).await {
                eprintln!("警告: 从 {} 加载 Hook 配置失败: {}", path.display(), e);
            }
        }
    }
    let all_hooks = hook_manager.list_hooks().to_vec();

    match sub {
        "list" | "" => {
            println!("🪝 Hooks 配置（从 .sinocode/settings.json 和 .claude/settings.json 加载）");
            println!();
            if all_hooks.is_empty() {
                println!("  （无已配置 hooks）");
                println!();
                println!("配置示例（.sinocode/settings.json）:");
                println!(
                    r#"  {{"hooks": {{"PreToolUse": [{{"type": "command", "command": "echo hook triggered"}}]}}}}"#
                );
                return;
            }
            // 按事件分组
            use sinocode_plugins::hooks::HookEvent;
            let events = [
                HookEvent::PreToolUse,
                HookEvent::PostToolUse,
                HookEvent::UserPromptSubmit,
                HookEvent::Stop,
                HookEvent::SessionStart,
                HookEvent::SessionStop,
                HookEvent::Notification,
                HookEvent::SubagentStart,
                HookEvent::SubagentStop,
                HookEvent::TaskCompleted,
                HookEvent::PreCompact,
                HookEvent::PreCheckpoint,
                HookEvent::PostRewind,
            ];
            for event in &events {
                let event_hooks: Vec<&sinocode_plugins::hooks::Hook> =
                    all_hooks.iter().filter(|h| &h.event == event).collect();
                if event_hooks.is_empty() {
                    continue;
                }
                println!("📌 {:?}（{} 个）:", event, event_hooks.len());
                for (i, hook) in event_hooks.iter().enumerate() {
                    let type_label = match &hook.hook_type {
                        sinocode_plugins::hooks::HookType::Command => "Command",
                        sinocode_plugins::hooks::HookType::Prompt => "Prompt",
                        sinocode_plugins::hooks::HookType::Agent => "Agent",
                    };
                    let detail = match &hook.hook_type {
                        sinocode_plugins::hooks::HookType::Command => {
                            hook.command.as_deref().unwrap_or("(no command)")
                        }
                        _ => hook.prompt.as_deref().unwrap_or("(no prompt)"),
                    };
                    let matcher = hook.matcher.as_deref().unwrap_or("*");
                    println!(
                        "  {}. [{}] matcher={} | {}",
                        i + 1,
                        type_label,
                        matcher,
                        detail
                    );
                }
                println!();
            }
            println!("共 {} 个 hooks", all_hooks.len());
        }
        "event" => {
            let event_name = parts.get(1).copied().unwrap_or("");
            if event_name.is_empty() {
                println!("[错误] 用法: /hooks event <EventName>");
                println!("支持的事件: PreToolUse, PostToolUse, UserPromptSubmit, Stop,");
                println!("  SessionStart, SessionStop, Notification, SubagentStart,");
                println!("  SubagentStop, TaskCompleted, PreCompact, PreCheckpoint, PostRewind");
                return;
            }
            // 用 serde 反序列化事件名
            let event_value = serde_json::Value::String(event_name.to_string());
            let event_key: sinocode_plugins::hooks::HookEvent =
                match serde_json::from_value(event_value) {
                    Ok(e) => e,
                    Err(_) => {
                        println!("[错误] 未知事件: {}", event_name);
                        return;
                    }
                };
            let event_hooks: Vec<&sinocode_plugins::hooks::Hook> =
                all_hooks.iter().filter(|h| h.event == event_key).collect();
            if event_hooks.is_empty() {
                println!("ℹ️  事件 {} 无已配置 hooks", event_name);
            } else {
                println!(
                    "🪝 事件 {} 的 hooks（{} 个）:",
                    event_name,
                    event_hooks.len()
                );
                for (i, hook) in event_hooks.iter().enumerate() {
                    let type_label = match &hook.hook_type {
                        sinocode_plugins::hooks::HookType::Command => "Command",
                        sinocode_plugins::hooks::HookType::Prompt => "Prompt",
                        sinocode_plugins::hooks::HookType::Agent => "Agent",
                    };
                    let detail = match &hook.hook_type {
                        sinocode_plugins::hooks::HookType::Command => {
                            hook.command.as_deref().unwrap_or("(no command)")
                        }
                        _ => hook.prompt.as_deref().unwrap_or("(no prompt)"),
                    };
                    let matcher = hook.matcher.as_deref().unwrap_or("*");
                    println!(
                        "  {}. [{}] matcher={} | {}",
                        i + 1,
                        type_label,
                        matcher,
                        detail
                    );
                }
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: list, event");
        }
    }
}

/// /mcp 斜杠命令处理
///
/// 用法：
/// - `/mcp` 或 `/mcp list`：列出已加载 MCP 服务器及状态
/// - `/mcp add <name> <command> [args...]`：添加 MCP 服务器到 .mcp.json
/// - `/mcp remove <name>`：从 .mcp.json 移除 MCP 服务器
pub(crate) async fn handle_mcp_slash(args: &str, session: &mut ReplSession) {
    let parts: Vec<&str> = args.splitn(2, ' ').collect();
    let sub = parts.first().copied().unwrap_or("list");

    match sub {
        "list" | "" => {
            let mcp_clients = {
                let handle = session.executor.mcp_clients_handle();
                let guard = handle.read().unwrap_or_else(|e| e.into_inner());
                guard.clone()
            };
            println!("🔌 MCP 服务器（配置文件：.mcp.json / .sinocode/mcp.json）");
            println!();
            match mcp_clients {
                Some(clients) => {
                    // 短暂持锁：clone 所有 client 的 Arc 副本后立即释放全局锁
                    let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
                        let guard = clients.lock().await;
                        if guard.is_empty() {
                            println!("  （无已加载 MCP 服务器）");
                            println!();
                            println!("添加: /mcp add <name> <command> [args...]");
                            return;
                        }
                        guard.iter().cloned().collect::<Vec<_>>()
                    };
                    let total = client_arcs.len();
                    for (i, client_arc) in client_arcs.iter().enumerate() {
                        let mut client = client_arc.lock().await;
                        let name = client.server_name().to_string();
                        let transport = client.transport_type();
                        // B4: 添加 30s timeout，避免无响应 MCP 服务器无限阻塞
                        let (status, tool_count) = match tokio::time::timeout(
                            std::time::Duration::from_secs(30),
                            client.list_tools(),
                        )
                        .await
                        {
                            Ok(Ok(tools)) => ("✓ 已连接".to_string(), tools.len()),
                            Ok(Err(e)) => (format!("✗ 错误: {}", e), 0),
                            Err(_) => ("✗ 超时（30s）".to_string(), 0),
                        };
                        println!(
                            "  {}. {} [{}] {} ({} 个工具)",
                            i + 1,
                            name,
                            transport,
                            status,
                            tool_count
                        );
                    }
                    println!();
                    println!("共 {} 个 MCP 服务器", total);
                }
                None => {
                    println!("  （MCP 未初始化）");
                }
            }
        }
        "add" => {
            let rest = parts.get(1).copied().unwrap_or("");
            let add_parts: Vec<&str> = rest.splitn(3, ' ').collect();
            let name = match add_parts.first().copied() {
                Some(n) if !n.is_empty() => n,
                _ => {
                    println!("[错误] 用法: /mcp add <name> <command> [args...]");
                    println!("示例: /mcp add github npx -- -y @modelcontextprotocol/server-github");
                    return;
                }
            };
            let command = match add_parts.get(1).copied() {
                Some(c) if !c.is_empty() => c,
                _ => {
                    println!("[错误] 必须指定启动命令");
                    println!(
                        "示例: /mcp add {} npx -- -y @modelcontextprotocol/server-github",
                        name
                    );
                    return;
                }
            };
            let extra_args = add_parts.get(2).copied().unwrap_or("");
            // 解析完整参数列表（command + extra_args 按空格分割）
            let mut full_args: Vec<String> = vec![command.to_string()];
            if !extra_args.is_empty() {
                // 支持 "--" 分隔符后的参数原样传递
                let cleaned = extra_args.strip_prefix("-- ").unwrap_or(extra_args);
                full_args.extend(cleaned.split_whitespace().map(String::from));
            }

            // 写入 .mcp.json
            let mcp_path = session.project_dir.join(".mcp.json");
            let mut config: serde_json::Value = match std::fs::read_to_string(&mcp_path) {
                Ok(content) => {
                    match serde_json::from_str(&content) {
                        Ok(v) => v,
                        Err(e) => {
                            // 解析失败不静默重置：备份损坏的文件并警告用户
                            // R13-DEEP-004: 不再丢弃备份写入错误并误导用户"已备份"。
                            let backup_path = mcp_path.with_extension("json.bak");
                            match std::fs::write(&backup_path, &content) {
                                Ok(()) => {
                                    println!("[警告] .mcp.json 解析失败: {}", e);
                                    println!("  已将原文件备份至: {}", backup_path.display());
                                    println!(
                                        "  将以空配置重新开始，原有 MCP 配置已保留在备份文件中"
                                    );
                                }
                                Err(backup_err) => {
                                    println!("[警告] .mcp.json 解析失败: {}", e);
                                    println!("  ⚠ 备份失败: {}，原文件内容可能丢失", backup_err);
                                    println!("  将以空配置重新开始");
                                }
                            }
                            serde_json::json!({})
                        }
                    }
                }
                Err(_) => serde_json::json!({}),
            };
            let servers = config
                .as_object_mut()
                .map(|o| {
                    o.entry("mcpServers")
                        .or_insert_with(|| serde_json::json!({}));
                    o.get_mut("mcpServers")
                        .expect("mcpServers 键应已由 or_insert_with 确保存在")
                })
                .and_then(|v| v.as_object_mut());
            match servers {
                Some(servers) => {
                    servers.insert(
                        name.to_string(),
                        serde_json::json!({
                            "command": full_args[0],
                            "args": full_args.get(1..).map(|s| s.to_vec()).unwrap_or_default(),
                        }),
                    );
                    let content =
                        serde_json::to_string_pretty(&config).unwrap_or_else(|_| "{}".to_string());
                    if let Err(e) = std::fs::write(&mcp_path, content) {
                        println!("[错误] 写入 .mcp.json 失败: {}", e);
                        return;
                    }
                    println!("✓ 已添加 MCP 服务器: {} → {}", name, mcp_path.display());
                    println!(
                        "  配置: command={}, args={:?}",
                        full_args[0],
                        full_args.get(1..).unwrap_or(&[])
                    );
                    println!();
                    println!("⚠️  新 MCP 服务器将在下次启动 SinoCode 时加载");
                }
                None => {
                    println!("[错误] .mcp.json 格式异常，无法写入");
                }
            }
        }
        "remove" => {
            let name = parts.get(1).copied().unwrap_or("").trim();
            if name.is_empty() {
                println!("[错误] 用法: /mcp remove <name>");
                return;
            }
            let mcp_path = session.project_dir.join(".mcp.json");
            let config: serde_json::Value = match std::fs::read_to_string(&mcp_path) {
                Ok(content) => serde_json::from_str(&content).unwrap_or(serde_json::json!({})),
                Err(_) => {
                    println!("ℹ️  .mcp.json 不存在，无可移除的 MCP 服务器");
                    return;
                }
            };
            let mut config = config;
            let removed = {
                let servers = config
                    .as_object_mut()
                    .and_then(|o| o.get_mut("mcpServers"))
                    .and_then(|v| v.as_object_mut());
                match servers {
                    Some(servers) => servers.remove(name).is_some(),
                    None => false,
                }
            };
            if removed {
                let content =
                    serde_json::to_string_pretty(&config).unwrap_or_else(|_| "{}".to_string());
                if let Err(e) = std::fs::write(&mcp_path, content) {
                    println!("[错误] 写入 .mcp.json 失败: {}", e);
                    return;
                }
                println!("✓ 已从 .mcp.json 移除 MCP 服务器: {}", name);
                println!("⚠️  变更将在下次启动 SinoCode 时生效");
            } else {
                println!("ℹ️  未在 .mcp.json 中找到 MCP 服务器: {}", name);
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: list, add, remove");
        }
    }
}
