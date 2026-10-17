// =============================================================================
// SinoCode CLI - 斜杠命令处理
// =============================================================================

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
            } else if matches!(target.as_str(), "strict" | "recommended" | "relaxed" | "full") {
                *session
                    .executor
                    .permission_mode_handle()
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = target.clone();
                session.agent_cfg.permission_mode = target.clone();
                // 同步 core 校验器认知的合法模式集合（agent.rs 2295-2298）
                session.rebuild_agent_loop();
                println!("权限模式已切换为: {}", target);
            } else {
                println!("[错误] 无效权限模式: {}（可选 strict/recommended/relaxed/full）", target);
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

/// 重新加载 PluginRuntime 并刷新 AgentLoop 的 Skills 元数据
///
/// 在 REPL 内安装/卸载/启用/禁用插件后调用，使变更立即生效而无需重启。
pub(crate) async fn reload_plugin_runtime(session: &mut ReplSession) -> anyhow::Result<()> {
    let project_root = session.project_dir.clone();
    let new_runtime = PluginRuntime::new(project_root)
        .await
        .map_err(|e| anyhow::anyhow!("重新加载插件运行时失败: {}", e))?;
    {
        let mut guard = session.plugin_runtime.write().await;
        *guard = new_runtime;
    }
    // 重新注入 Skills 元数据到 AgentLoop（含「怎么用」的加载说明，见上）
    if let Some(ref mut agent) = session.agent_loop {
        if let Ok(runtime) = session.plugin_runtime.try_read() {
            if !runtime.list_skill_metadata().is_empty() {
                agent.set_skills_metadata(runtime.skill_metadata_summary());
            } else {
                agent.set_skills_metadata(String::new());
            }
        }
    }
    Ok(())
}

/// 处理 REPL 内 `/plugin` 斜杠命令
///
/// 支持的子命令（对标 Claude Code REPL `/plugin` 语法）：
/// - `/plugin` 或 `/plugin list` — 列出已安装插件/技能
/// - `/plugin install <name> [--git|--path] [--scope user|project]`
/// - `/plugin uninstall <name>`
/// - `/plugin search <query>`
/// - `/plugin marketplace add <name> <source>` / `list` / `remove <name>` / `update [name]`
/// - `/plugin enable <name>` / `/plugin disable <name>`
/// - `/plugin update [name]`
pub(crate) async fn handle_plugin_slash(args: &str, session: &mut ReplSession) {
    let client = MarketplaceClient::new();
    let project_root = session.project_dir.clone();
    let project_root_str = project_root.to_string_lossy().to_string();

    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.is_empty() {
        // 无参数：列出已安装
        let _ = handle_plugin_list(&project_root);
        println!("\n提示: 使用 /plugin install <name> 安装，/plugin search <q> 搜索市场");
        return;
    }

    let sub = tokens[0];
    let rest: Vec<&str> = tokens[1..].to_vec();

    match sub {
        "list" | "ls" => {
            let _ = handle_plugin_list(&project_root);
        }
        "install" | "add" => {
            if rest.is_empty() {
                println!("用法: /plugin install <name> [--git|--path] [--scope user|project]");
                println!("示例: /plugin install my-skill@anthropic-official");
                println!("      /plugin install https://github.com/owner/repo --git");
                println!("      /plugin install ./local/skill --path");
                return;
            }
            let mut git = false;
            let mut path = false;
            let mut scope = "user".to_string();
            let mut name_parts: Vec<&str> = Vec::new();
            let mut iter = rest.into_iter();
            while let Some(t) = iter.next() {
                match t {
                    "--git" => git = true,
                    "--path" => path = true,
                    "--scope" => {
                        if let Some(s) = iter.next() {
                            scope = s.to_string();
                        }
                    }
                    _ => name_parts.push(t),
                }
            }
            if name_parts.is_empty() {
                println!("[错误] 缺少插件名称");
                return;
            }
            let name = name_parts.join(" ");
            match handle_plugin_install(&client, &name, git, path, &scope, &project_root).await {
                Ok(entry) => {
                    println!("✓ 已安装: {} → {}", entry.name, entry.path.display());
                    // 热加载
                    if let Err(e) = reload_plugin_runtime(session).await {
                        println!("⚠ 热加载失败（需重启生效）: {}", e);
                    } else {
                        println!("✓ 已热加载，新插件立即可用");
                    }
                }
                Err(e) => println!("[错误] 安装失败: {}", e),
            }
        }
        "uninstall" | "remove" | "rm" => {
            if rest.is_empty() {
                println!("用法: /plugin uninstall <name>");
                return;
            }
            let name = rest[0];
            // 默认 user 作用域，失败再尝试 project
            if let Err(e) = handle_plugin_uninstall(name, "user", &project_root) {
                if let Err(e2) = handle_plugin_uninstall(name, "project", &project_root) {
                    println!("[错误] 卸载失败: user 作用域 {}；project 作用域 {}", e, e2);
                    return;
                }
            }
            if let Err(e) = reload_plugin_runtime(session).await {
                println!("⚠ 热加载失败（需重启生效）: {}", e);
            } else {
                println!("✓ 已热加载");
            }
        }
        "search" => {
            if rest.is_empty() {
                println!("用法: /plugin search <query>");
                return;
            }
            let query = rest.join(" ");
            if let Err(e) = handle_plugin_search(&client, &query).await {
                println!("[错误] 搜索失败: {}", e);
            }
        }
        "marketplace" => {
            if rest.is_empty() {
                println!("用法: /plugin marketplace <add|list|remove|update> [args]");
                return;
            }
            let mkt_sub = rest[0];
            let mkt_action = match mkt_sub {
                "add" => {
                    if rest.len() < 3 {
                        println!("用法: /plugin marketplace add <name> <source>");
                        return;
                    }
                    MarketplaceAction::Add {
                        name: rest[1].to_string(),
                        source: rest[2].to_string(),
                    }
                }
                "list" | "ls" => MarketplaceAction::List,
                "remove" | "rm" => {
                    if rest.len() < 2 {
                        println!("用法: /plugin marketplace remove <name>");
                        return;
                    }
                    MarketplaceAction::Remove {
                        name: rest[1].to_string(),
                    }
                }
                "update" => {
                    let name = rest.get(1).map(|s| s.to_string());
                    MarketplaceAction::Update { name }
                }
                _ => {
                    println!(
                        "未知 marketplace 子命令: {}（支持 add/list/remove/update）",
                        mkt_sub
                    );
                    return;
                }
            };
            if let Err(e) = handle_plugin_marketplace(&client, mkt_action).await {
                println!("[错误] 市场操作失败: {}", e);
            }
        }
        "enable" | "disable" => {
            if rest.is_empty() {
                println!("用法: /plugin {} <name>", sub);
                return;
            }
            let name = rest[0].to_string();
            let enable = sub == "enable";
            match handle_plugin_toggle(&name, enable).await {
                Ok(msg) => {
                    println!("{}", msg);
                    if let Err(e) = reload_plugin_runtime(session).await {
                        println!("⚠ 热加载失败（需重启生效）: {}", e);
                    }
                }
                Err(e) => println!("[错误] {}", e),
            }
        }
        "update" => {
            let name = rest.first().map(|s| s.to_string());
            if let Err(e) = handle_plugin_update(&client, name, &project_root).await {
                println!("[错误] 更新失败: {}", e);
            }
        }
        "info" => {
            if rest.is_empty() {
                println!("用法: /plugin info <name>");
                return;
            }
            let name = rest[0];
            // 尝试在已安装目录中查找并显示信息
            println!("插件 {} 的信息:", name);
            for scope in &["user", "project"] {
                for kind_dir in &["skills", "plugins"] {
                    let base = if *scope == "user" {
                        dirs::home_dir().map(|h| h.join(".sinocode"))
                    } else {
                        Some(project_root.join(".sinocode"))
                    };
                    if let Some(base) = base {
                        let dir = base.join(kind_dir).join(name);
                        if dir.exists() {
                            println!(
                                "  作用域: {}，类型: {}，路径: {}",
                                scope,
                                kind_dir,
                                dir.display()
                            );
                            if kind_dir == &"plugins" {
                                // R10-DEEP-024: load_from_dir 返回 PluginResult<Option<_>>
                                match sinocode_plugins::PluginManifest::load_from_dir(&dir) {
                                    Ok(Some(manifest)) => {
                                        println!("  名称: {} v{}", manifest.name, manifest.version);
                                        println!("  描述: {}", manifest.description);
                                        if let Some(a) = manifest.author {
                                            println!("  作者: {}", a);
                                        }
                                    }
                                    Ok(None) => {
                                        // 文件不存在，非错误，跳过
                                    }
                                    Err(e) => {
                                        eprintln!("  警告: 读取插件清单失败: {}", e);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        "help" => {
            println!("/plugin 子命令:");
            println!("  list                    列出已安装插件/技能");
            println!("  install <name> [--git|--path] [--scope X]  安装");
            println!("  uninstall <name>        卸载");
            println!("  search <query>          搜索市场");
            println!("  marketplace add/list/remove/update  市场管理");
            println!("  enable <name>           启用插件");
            println!("  disable <name>          禁用插件");
            println!("  update [name]           更新插件");
            println!("  info <name>             显示插件信息");
        }
        _ => {
            println!(
                "未知 /plugin 子命令: {}（使用 /plugin help 查看可用命令）",
                sub
            );
        }
    }
    let _ = project_root_str; // 保留以备未来扩展
}

/// 保存当前会话到 JSON 文件
pub(crate) async fn handle_save_session(session: &ReplSession) {
    match SessionStore::default_path() {
        Ok(_store) => {
            // 使用当前消息的第一条用户消息作为标题
            let title = session
                .messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| truncate_str(&m.content.as_text(), 50));
            let session_id = sinocode_core::generate_session_id(None);
            let now = chrono::Utc::now();
            let data = sinocode_core::session_store::SessionData {
                id: session_id.clone(),
                title,
                created_at: now,
                updated_at: now,
                status: sinocode_core::session::SessionStatus::WaitingForUser,
                config: sinocode_core::session::SessionConfig::default(),
                messages: session.messages.clone(),
                snapshots: Vec::new(),
                snapshot_index: 0,
                events: None,
                parent_session_id: None,
                agent_loop_state: None,
                model: None,
                interrupt_reason: None,
                context_snapshot: None,

                iteration_count: 0,

                tool_call_decisions: std::collections::HashMap::new(),
                rewind_undo_snapshot: None,
                project_root: None,
            };
            match serde_json::to_string_pretty(&data) {
                Ok(json) => {
                    // 直接写入文件
                    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
                    let dir = home.join(".sinocode").join("sessions");
                    let _ = std::fs::create_dir_all(&dir);
                    let path = dir.join(format!("{}.json", session_id));
                    match std::fs::write(&path, json) {
                        Ok(_) => println!("✅ 会话已保存 (ID: {})", session_id),
                        Err(e) => println!("[错误] 保存会话失败: {}", e),
                    }
                }
                Err(e) => println!("[错误] 序列化会话失败: {}", e),
            }
        }
        Err(e) => println!("[错误] 无法初始化会话存储: {}", e),
    }
}

/// 导出当前会话为 Markdown 或 JSON
pub(crate) async fn handle_export_session(session: &ReplSession, args: &str) {
    // 支持 /export --json [file] 和 /export [file]（默认 Markdown）
    let (use_json, filename) = if let Some(rest) = args.strip_prefix("--json") {
        let rest = rest.trim();
        let fname = if rest.is_empty() {
            format!(
                "sinocode_session_{}.json",
                chrono::Utc::now().format("%Y%m%d_%H%M%S")
            )
        } else {
            rest.to_string()
        };
        (true, fname)
    } else {
        let fname = if args.is_empty() {
            format!(
                "sinocode_session_{}.md",
                chrono::Utc::now().format("%Y%m%d_%H%M%S")
            )
        } else {
            args.to_string()
        };
        (false, fname)
    };

    // 构造 SessionData 以复用 SessionStore 的导出方法
    let session_id = session
        .session_id
        .clone()
        .unwrap_or_else(|| sinocode_core::generate_session_id(None));
    let now = chrono::Utc::now();
    let data = sinocode_core::session_store::SessionData {
        id: session_id,
        title: session
            .messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| truncate_str(&m.content.as_text(), 50)),
        created_at: now,
        updated_at: now,
        status: sinocode_core::session::SessionStatus::WaitingForUser,
        config: sinocode_core::session::SessionConfig::default(),
        messages: session.messages.clone(),
        snapshots: Vec::new(),
        snapshot_index: 0,
        events: None,
        parent_session_id: None,
        agent_loop_state: None,
        model: Some(session.current_model.clone()),
        interrupt_reason: None,
        context_snapshot: None,

        iteration_count: 0,

        tool_call_decisions: std::collections::HashMap::new(),
        rewind_undo_snapshot: None,
        project_root: None,
    };

    if use_json {
        match SessionStore::export_json(&data) {
            Ok(json) => match std::fs::write(&filename, &json) {
                Ok(_) => println!("[完成] 已导出 JSON 到 {}", filename),
                Err(e) => println!("[错误] 写入文件失败: {}", e),
            },
            Err(e) => println!("[错误] JSON 导出失败: {}", e),
        }
    } else {
        let md = SessionStore::export_markdown(&data);
        match std::fs::write(&filename, &md) {
            Ok(_) => println!("[完成] 已导出 Markdown 到 {}", filename),
            Err(e) => println!("[错误] 导出失败: {}", e),
        }
    }
}

/// 处理斜杠命令，返回 true 表示继续 REPL，false 表示退出
pub(crate) async fn handle_slash_command(cmd: &str, session: &mut ReplSession) -> bool {
    let parts: Vec<&str> = cmd.splitn(2, ' ').collect();
    let command = parts[0];
    let args = parts.get(1).copied().unwrap_or("");

    // 统一复用核心 SlashCommand 解析，确保 CLI 与 GUI 命令源一致
    if let Some((slash_cmd, slash_args)) = SlashCommand::parse(cmd) {
        match slash_cmd {
            SlashCommand::Clear => {
                session.messages.clear();
                session.total_prompt_tokens = 0;
                session.total_completion_tokens = 0;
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
            _ => {}
        }
    }

    match command {
        "/plugin" => {
            handle_plugin_slash(args, session).await;
        }
        "/permissions" => {
            handle_permissions_slash(args, session).await;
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
                println!("  /resume [last|id] 会话内恢复历史会话");
                println!("  /ambient          后台自主循环模式");
                println!("  /recap            生成会话回顾摘要");
                println!("  /think            切换扩展思考模式");
                println!("  /think <level>    设置思考级别 (low/medium/high/xhigh)");
                println!("  /fast             快速模式（更快、更便宜）");
                println!("  /normal           标准模式（默认）");
                println!("  /high             高级模式（更强、更全面）");
                println!("  /ultra            超级模式（动态工作流、并行子代理）");
                println!("  /review [files]   代码审查（安全性/性能/可维护性/风格）");
                println!("  /simplify <files> 代码简化分析");
                println!("  /init             生成 SINOCODE.md 项目指令初稿");
                println!("  /status           显示当前状态");
                println!("  /rewind [n|last]  回滚到指定检查点（默认回滚上一个）");
                println!("  /undo             撤销最近一次写操作（细粒度）");
                println!("  /redo             重做最近一次被撤销的操作");
                println!("  /checkpoints      列出所有检查点");
                println!("  /sessions         列出所有已保存的会话");
                println!("  /preview <id>     预览指定会话（不加载完整历史）");
                println!("  /schedule <cron> <cmd>   添加定时任务（cron 表达式）");
                println!("  /loop <interval> <cmd>   添加循环任务");
                println!("  /tasks            列出所有定时任务");
                println!("  /style <style>    设置输出风格 (default/explanatory/learning/自定义)");
                println!("  /batch t1 | t2    并行执行多个任务（在独立 worktree 中）");
                println!("  /context          显示上下文使用情况");
                println!("  /cost [--all]     显示 Token 用量与成本（--all 跨会话汇总）");
                println!("  /tools-audit      审计工具 Token 成本");
                println!("  /agents           列出自定义 Agent");
                println!("  /agent <name> [args]   调用自定义 Agent");
                println!("  /plugin [list|install|uninstall|search|marketplace|enable|disable|update|info]  插件/技能管理");
                println!(
                    "  /permissions [list|mode|add|remove|clear]  权限规则与权限模式管理"
                );
                println!("  /memory [show|open|path]  记忆文件管理");
                println!("  /hooks [list|event <EventName>]  Hooks 配置查看");
                println!("  /mcp [list|add|remove]  MCP 服务器管理");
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
                        println!("  用法: /schedule <cron表达式> <命令>");
                        println!("  示例: /schedule '0 9 * * 1-5' /review");
                        println!("  说明: 添加按 cron 表达式定时执行的命令。");
                    }
                    "loop" => {
                        println!("📖 /loop - 添加循环任务");
                        println!("  用法: /loop <间隔> <命令>");
                        println!("  示例: /loop 5m /review");
                        println!("         /loop 1h /status");
                        println!("  间隔: s(秒) m(分) h(时) d(天)");
                        println!("  说明: 添加按固定间隔循环执行的命令。");
                    }
                    "tasks" => {
                        println!("📖 /tasks - 列出所有定时任务");
                        println!("  用法: /tasks");
                        println!("  说明: 显示所有已配置的定时任务和循环任务。");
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
                        println!("  用法: /export [--json] [file]");
                        println!("  示例: /export");
                        println!("         /export --json session.json");
                        println!("  说明: 导出当前会话为 Markdown 或 JSON 格式。");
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
                        }
                    }
                }
            }
            println!();
        }
        "/exit" | "/quit" | "/q" => {
            println!("再见！");
            return false;
        }
        "/model" => {
            if args.is_empty() {
                println!("当前模型: {}", session.current_model);
                println!("用法: /model <模型名称>");
                println!("示例: /model deepseek-v4-flash, /model minimax-m2.5, /model qwen3.7-max");
                println!("使用 /models 查看所有可用模型");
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
            let running = session.agent_running.load(std::sync::atomic::Ordering::Relaxed);
            if running {
                println!("Agent 正在运行，请等待任务完成或按 Ctrl+C 中断后再压缩");
            } else if session.messages.len() <= 6 {
                println!(
                    "对话历史较短 ({} 条消息)，无需压缩",
                    session.messages.len()
                );
            } else {
                let provider = session
                    .router
                    .resolve_agent_provider_name()
                    .and_then(|n| session.router.get_provider(&n));
                match provider {
                    Some(p) => {
                        println!("正在用模型摘要压缩上下文（会调用一次 LLM）...");
                        let before_count = session.messages.len();
                        let mut msgs = std::mem::take(&mut session.messages);
                        match sinocode_core::context::ContextManager::compact_conversation_direct(
                            &mut msgs,
                            p.as_ref(),
                            "",
                        )
                        .await
                        {
                            Ok(_) => {
                                session.messages = msgs;
                                if let Some(ref mut al) = session.agent_loop {
                                    al.set_messages(session.messages.clone());
                                }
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
                            }
                        }
                    }
                    None => {
                        println!("未配置模型提供商，降级为本地裁剪压缩");
                        session.compact_context();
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
                    // 默认配置：每 300 秒（5 分钟）循环一次，最多 10 次
                    let objective = if args.is_empty() {
                        "继续当前任务".to_string()
                    } else {
                        args.to_string()
                    };
                    let session_id = session
                        .session_id
                        .clone()
                        .unwrap_or_else(|| "ambient_default".to_string());
                    let config = AmbientConfig {
                        session_id: format!("{}_ambient", session_id),
                        objective,
                        schedule: AmbientSchedule::Fixed { interval_secs: 300 },
                        safety: AmbientSafetyLimits::default(),
                        started_at: chrono::Utc::now(),
                        tags: vec!["interactive".to_string()],
                    };
                    if start_ambient(config) {
                        println!("✅ Ambient 模式已启动（5 分钟/次，最多 10 轮）");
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
                println!("用法: /resume last 或 /resume <会话ID>（/sessions 可列出全部）");
            } else {
                match SessionStore::default_path() {
                    Ok(store) => {
                        let session_id = if target == "last" {
                            let last_file = dirs::config_dir()
                                .map(|d| d.join("sinocode").join("last_session"))
                                .unwrap_or_else(|| std::path::PathBuf::from(".sinocode/last_session"));
                            match std::fs::read_to_string(&last_file) {
                                Ok(id) if !id.trim().is_empty() => id.trim().to_string(),
                                _ => {
                                    println!("[警告] 未找到最近会话记录");
                                    String::new()
                                }
                            }
                        } else {
                            target.to_string()
                        };
                        if !session_id.is_empty() {
                            match store.load(&session_id).await {
                                Ok(data) => {
                                    session.messages = data.messages;
                                    session.session_id = Some(session_id.clone());
                                    sinocode_core::process_title::set_client_session_title(&session_id);
                                    // 重建引擎并回灌历史（复用 rebuild 的子代理重注入/审批通道重连）
                                    session.rebuild_agent_loop();
                                    if let Some(ref mut al) = session.agent_loop {
                                        al.set_messages(session.messages.clone());
                                    }
                                    match &data.title {
                                        Some(t) => println!(
                                            "📂 已恢复会话: {} (ID: {}, {} 条消息)",
                                            t,
                                            session_id,
                                            session.messages.len()
                                        ),
                                        None => println!(
                                            "📂 已恢复会话 (ID: {}, {} 条消息)",
                                            session_id,
                                            session.messages.len()
                                        ),
                                    }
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
                                    let preview_id = if meta.id.len() > 8 {
                                        &meta.id[..8]
                                    } else {
                                        &meta.id
                                    };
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
                            Ok(sessions) if sessions.is_empty() => {
                                println!("📭 暂无已保存的会话");
                            }
                            Ok(sessions) => {
                                println!("📂 已保存的会话 (共 {} 个):", sessions.len());
                                println!("{}", "─".repeat(80));
                                for (i, meta) in sessions.iter().enumerate() {
                                    let title = meta.title.as_deref().unwrap_or("(未命名)");
                                    let time = meta.updated_at.format("%Y-%m-%d %H:%M");
                                    let preview_id = if meta.id.len() > 8 {
                                        &meta.id[..8]
                                    } else {
                                        &meta.id
                                    };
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
                                println!("💡 使用 /sessions search <关键词> 搜索会话");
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
                                match store.load(&id).await {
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
            // 显示上下文使用情况
            let total_tokens = session.total_prompt_tokens + session.total_completion_tokens;
            println!("┌─ 上下文使用情况 ─────────────────────┐");
            println!("│ 对话消息数: {:<24} │", session.messages.len());
            println!("│ 累计输入 Token: {:<22} │", session.total_prompt_tokens);
            println!(
                "│ 累计输出 Token: {:<22} │",
                session.total_completion_tokens
            );
            println!("│ 总 Token: {:<27} │", total_tokens);
            println!("│ 当前模型: {:<25} │", session.current_model);
            println!(
                "│ Plan Mode: {:<25} │",
                if session.plan_mode { "是" } else { "否" }
            );
            println!("│ 工具数量: {:<26} │", session.tools.len());
            println!("└──────────────────────────────────────┘");
            if total_tokens > 100_000 {
                println!("💡 提示: 上下文较大，建议使用 /compact 压缩");
            }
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

                // 简单的成本估算（基于常见模型定价）
                let (input_rate, output_rate) = match session.current_model.to_lowercase().as_str()
                {
                    m if m.contains("gpt-4o") => (2.5, 10.0), // $/M tokens
                    m if m.contains("gpt-4") => (30.0, 60.0),
                    m if m.contains("claude-sonnet") => (3.0, 15.0),
                    m if m.contains("claude-opus") => (15.0, 75.0),
                    m if m.contains("claude-haiku") => (0.25, 1.25),
                    m if m.contains("deepseek") => (0.14, 0.28),
                    m if m.contains("qwen") => (0.5, 1.5),
                    _ => (3.0, 15.0), // 默认按 Sonnet 价格
                };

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
            let project_root =
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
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
            let project_root =
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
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
                println!("用法: /schedule <cron表达式> <命令>");
                println!("示例: /schedule \"0 9 * * 1-5\" /review");
                println!("      /schedule \"*/5 * * * *\" /review");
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
                        println!("用法: /schedule <cron表达式> <命令>");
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
                    .add_cron_task(command.clone(), &expression, command, None)
                {
                    Ok(id) => println!("已添加定时任务 (ID: {}, cron: {})", id, expression),
                    Err(e) => println!("添加定时任务失败: {}", e),
                }
            }
        }
        "/loop" => {
            // 格式: /loop 5m /review
            let rest = args.trim();
            if rest.is_empty() {
                println!("用法: /loop <间隔> <命令>");
                println!("示例: /loop 5m /review");
                println!("      /loop 1h /status");
                println!("间隔单位: s(秒) m(分) h(时) d(天)");
            } else {
                let parts: Vec<&str> = rest.splitn(2, ' ').collect();
                if parts.len() < 2 {
                    println!("用法: /loop <间隔> <命令>");
                    println!("示例: /loop 5m /review");
                    return true;
                }
                let interval = parts[0];
                let command = parts[1].to_string();
                match session
                    .scheduler
                    .add_interval_task(command.clone(), interval, command, None)
                {
                    Ok(id) => println!("已添加循环任务 (ID: {}, 间隔: {})", id, interval),
                    Err(e) => println!("添加循环任务失败: {}", e),
                }
            }
        }
        "/tasks" => {
            let tasks = session.scheduler.list_tasks();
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
                    println!("  下次执行: {}", task.next_run.as_deref().unwrap_or("N/A"));
                }
                println!("{}", "─".repeat(80));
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
                // Custom 表示未内置识别的命令（含用户配置的自定义命令）；将其留给
                // 下方的自定义命令逻辑判断，不能被当作"未知命令"误杀，也不能误触发
                // 通用 build_prompt 渲染（那样会绕过自定义命令自己的渲染模板）。
                let is_custom = matches!(&slash_cmd, SlashCommand::Custom(_));
                if !is_custom {
                    match &slash_cmd {
                        // 这组命令 CLI 有专门实现（在其它 match 分支处理），无需走到这里
                        SlashCommand::Review
                        | SlashCommand::Test
                        | SlashCommand::Compact
                        | SlashCommand::Cost
                        | SlashCommand::Progress
                        | SlashCommand::Clear
                        | SlashCommand::Save
                        | SlashCommand::Rewind
                        | SlashCommand::Undo
                        | SlashCommand::Redo => {
                            println!("未知命令: {}。输入 /help 查看可用命令", command);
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
            } else if let Some(custom_cmd) = session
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

                // 应用命令配置
                if let Some(model) = &custom_cmd.model {
                    println!("[命令] 使用模型: {}", model);
                    session.current_model = model.clone();
                    session.router.set_user_override(Some(model.clone()));
                }
                if let Some(allowed) = &custom_cmd.allowed_tools {
                    if !allowed.is_empty() {
                        println!("[命令] 限制工具: {}", allowed.join(", "));
                        session.tools = session
                            .tools
                            .iter()
                            .filter(|t| allowed.iter().any(|a| a == &t.function.name || a == "All"))
                            .cloned()
                            .collect::<Vec<_>>();
                    }
                }

                let result = session.process_user_message(&rendered).await;

                // 恢复状态
                session.current_model = saved_model;
                session.tools = saved_tools;
                session.router.set_user_override(saved_override);

                if let Err(e) = result {
                    println!("[错误] 执行自定义命令失败: {}", e);
                }
            } else {
                println!("未知命令: {}。输入 /help 查看可用命令", command);
            }
        }
    }

    true
}

// ─────────────────────────────────────────────────────────────────────────────
// 辅助函数：退出前暂停，防止双击 exe 时窗口闪退
// ─────────────────────────────────────────────────────────────────────────────

