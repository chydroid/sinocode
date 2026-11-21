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
/// - `/permissions paths`：显示路径白名单（`[p]` 授权落的那份）
/// - `/permissions paths remove <模式>`：撤销路径白名单条目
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
        // §9.30：路径白名单（<项目>/.sinocode/path_allowlist.json）的查看与撤销
        // 入口。`[p]` 授权与 /add-dir 写的是这一份，此前只有授权没有撤销——
        // 对齐 Pi `/trust` 的「选择即撤销」语义；REPL 与 TUI 共用本处理器。
        "paths" => {
            match parts.get(1).copied().map(str::trim) {
                None | Some("") | Some("list") => {
                    let list = session.executor.context().path_allowlist_snapshot();
                    println!("📂 路径白名单（持久化于 <项目>/.sinocode/path_allowlist.json）");
                    if list.is_empty() {
                        println!("  （空——所有路径都走常规审批）");
                    }
                    for pat in &list {
                        println!("  - {pat}");
                    }
                    println!("撤销: /permissions paths remove <模式>");
                }
                Some("remove") => {
                    let pattern = parts
                        .get(2..)
                        .map(|s| s.join(" "))
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    if pattern.is_empty() {
                        println!("[错误] 用法: /permissions paths remove <模式>");
                        println!("模式可用 /permissions paths 查看（按归一化形态匹配，盘符大小写不敏感）");
                        return;
                    }
                    let removed = session.executor.context().unallow_path(&pattern);
                    if removed {
                        // 就地快照落盘：内存里已移除，写盘失败不回滚（与 [p] 授权
                        // 的降级语义同源——只是下次启动会看到旧条目回来）
                        let ctx = session.executor.context();
                        let snapshot = ctx.path_allowlist_snapshot();
                        let root = std::path::PathBuf::from(&ctx.working_dir);
                        match sinocode_core::path_allowlist::save(&root, &snapshot) {
                            Ok(()) => println!("✓ 已撤销路径白名单: {pattern}"),
                            Err(e) => {
                                println!("✓ 已撤销（本会话生效），但落盘失败: {e}")
                            }
                        }
                    } else {
                        println!("ℹ️  白名单中没有该模式: {pattern}");
                    }
                }
                Some(other) => {
                    println!("[错误] 未知子命令: {other}（可选 list / remove）");
                }
            }
        }
        "tool" => {
            // /permissions tool                        列出 per-tool 策略
            // /permissions tool <名> <auto|confirm|deny>
            // /permissions tool <名> clear             恢复默认
            let name = parts.get(1).copied().unwrap_or("").trim();
            let policy = parts.get(2).copied().unwrap_or("").trim();
            if name.is_empty() {
                let map = &session.agent_cfg.tool_permissions;
                println!("per-tool 工具策略（{} 项显式配置）：", map.len());
                let mut names: Vec<_> = map.keys().collect();
                names.sort();
                for n in names {
                    println!("  {n}: {:?}", map[n]);
                }
                if map.is_empty() {
                    println!("  （无显式配置——需要审批的工具按 confirm 处理，其余 auto）");
                }
                println!("设置: /permissions tool <工具名> <auto|confirm|deny>；clear 恢复默认");
                return;
            }
            if policy.is_empty() || policy.eq_ignore_ascii_case("clear") {
                let existed = session.agent_cfg.tool_permissions.remove(name).is_some();
                if existed {
                    println!("✓ 已清除 {name} 的显式策略（恢复默认口径）");
                } else {
                    println!("ℹ️ {name} 本就没有显式策略");
                    return;
                }
            } else {
                let parsed = match policy.to_ascii_lowercase().as_str() {
                    "auto" => sinocode_tools::types::PermissionPolicy::Auto,
                    "confirm" => sinocode_tools::types::PermissionPolicy::Confirm,
                    "deny" => sinocode_tools::types::PermissionPolicy::Deny,
                    other => {
                        println!(
                            "[错误] 无效策略: {other}（可选 auto/confirm/deny，或 clear 恢复默认）"
                        );
                        return;
                    }
                };
                session
                    .agent_cfg
                    .tool_permissions
                    .insert(name.to_string(), parsed);
                println!("✓ 已设置 {name} 的工具策略: {parsed:?}");
            }
            // 热生效：AgentLoop 以 agent_cfg 为基底重建（与 /permissions mode 同路）
            session.rebuild_agent_loop();
            match crate::runtime::persist_config_edit_to_user_config(|c| {
                c.agent.tool_permissions = session.agent_cfg.tool_permissions.clone();
            }) {
                Ok(()) => {
                    println!("  已写入 ~/.sinocode/config.toml（GUI 设置页共用，重启后仍有效）")
                }
                Err(e) => println!("  [警告] 写盘失败（本会话仍已生效，重启后回旧值）: {e}"),
            }
        }
        "whitelist" => {
            // /permissions whitelist                     查看生效白名单
            // /permissions whitelist add|remove <命令>    增删（支持 * 通配）
            // /permissions whitelist clear                清空 = 不限制
            let wsub = parts.get(1).copied().unwrap_or("list");
            let rest = parts.get(2).copied().unwrap_or("").trim();
            let handle = session.executor.allowed_commands_override_handle();
            // 生效清单：热更白名单优先，未设置时回退执行器静态配置
            let static_allowed = session
                .executor
                .context()
                .allowed_commands
                .clone()
                .unwrap_or_default();
            let mut list = {
                let current = match handle.read() {
                    Ok(g) => g.clone(),
                    Err(e) => e.into_inner().clone(),
                };
                current.unwrap_or(static_allowed)
            };
            match wsub {
                "list" | "" => {
                    if list.is_empty() {
                        println!("命令白名单：未启用（所有命令不受白名单限制）");
                        println!("启用: /permissions whitelist add <命令>（支持 * 通配）");
                    } else {
                        println!("命令白名单（{} 项）：", list.len());
                        for c in &list {
                            println!("  {c}");
                        }
                    }
                }
                "add" | "remove" => {
                    if rest.is_empty() {
                        println!("用法: /permissions whitelist {wsub} <命令>（支持 * 通配）");
                        return;
                    }
                    let was_empty = list.is_empty();
                    if wsub == "add" {
                        if list.iter().any(|c| c == rest) {
                            println!("ℹ️ 白名单已存在: {rest}");
                            return;
                        }
                        list.push(rest.to_string());
                        println!("✓ 已加入命令白名单: {rest}");
                        if was_empty {
                            println!("⚠ 白名单已启用：此后仅清单内命令直接执行，其余命令将走审批/拒绝。用 /permissions whitelist clear 回到不限制。");
                        }
                    } else {
                        let before = list.len();
                        list.retain(|c| c != rest);
                        if list.len() < before {
                            println!("✓ 已从白名单移除: {rest}");
                        } else {
                            println!("ℹ️ 白名单中没有: {rest}");
                            return;
                        }
                    }
                    // 热通道 + 落盘
                    let effective = if list.is_empty() {
                        None
                    } else {
                        Some(list.clone())
                    };
                    *handle.write().unwrap_or_else(|e| e.into_inner()) = effective;
                    match crate::runtime::persist_config_edit_to_user_config(|c| {
                        c.general.allowed_commands = list.clone();
                    }) {
                        Ok(()) => {
                            println!("  已写入 ~/.sinocode/config.toml 并热同步执行器，立即生效")
                        }
                        Err(e) => {
                            println!("  [警告] 写盘失败（本会话仍已生效，重启后回旧值）: {e}")
                        }
                    }
                }
                "clear" => {
                    list.clear();
                    *handle.write().unwrap_or_else(|e| e.into_inner()) = None;
                    match crate::runtime::persist_config_edit_to_user_config(|c| {
                        c.general.allowed_commands = Vec::new();
                    }) {
                        Ok(()) => println!("✓ 已清空命令白名单（不限制）；已热同步执行器并写盘"),
                        Err(e) => println!("✓ 已清空（本会话生效）；写盘失败: {e}"),
                    }
                }
                other => {
                    println!("[错误] 未知子命令: whitelist {other}。可用: list, add, remove, clear")
                }
            }
        }
        _ => {
            println!("[错误] 未知子命令: {}", sub);
            println!("可用子命令: list, mode, add, remove, clear, tool, whitelist");
        }
    }
}

/// `/sandbox` 斜杠命令：查看/热切换沙箱严格模式与网络访问（v1.0.537）
///
/// 与 GUI 安全页、TUI `/sandbox` 共用同一份 config.sandbox：修改后**就地重建**
/// 共享守卫（AgentLoop 审批门立即用上新配置）并落盘 config.toml。
pub(crate) async fn handle_sandbox_slash(args: &str, session: &mut ReplSession) {
    let parts: Vec<&str> = args.split_whitespace().collect();
    match parts.as_slice() {
        [] | ["status"] => {
            let (strict, network) = sandbox_current(session).await;
            println!("沙箱设置：");
            println!("  严格模式 (strict): {}", if strict { "开" } else { "关" });
            println!(
                "  网络访问 (network): {}",
                if network { "开" } else { "关" }
            );
            println!();
            println!("切换: /sandbox strict on|off　/sandbox network on|off");
            println!("严格模式 = 白名单外命令需审批、越界路径硬拒；网络关 = web 工具硬拒。");
        }
        [field, value] => {
            let is_strict = match field.to_ascii_lowercase().as_str() {
                "strict" => true,
                "network" => false,
                other => {
                    println!("[错误] 未知字段: {other}（可选 strict/network）");
                    return;
                }
            };
            let value = match value.to_ascii_lowercase().as_str() {
                "on" | "开" => true,
                "off" | "关" => false,
                other => {
                    println!("[错误] 无效值: {other}（on/off）");
                    return;
                }
            };
            if let Err(e) = crate::runtime::persist_config_edit_to_user_config(|c| {
                if is_strict {
                    c.sandbox.strict_mode = value;
                } else {
                    c.sandbox.network_enabled = value;
                }
            }) {
                println!("✓ 已切换（本会话生效），但写盘失败: {e}");
            }
            // 就地重建守卫内容（AgentLoop 审批门持同一 Arc，立即用上新配置）
            let config = sinocode_core::config::SinoCodeConfig::load();
            let label = format!(
                "{}={}",
                if is_strict {
                    "严格模式"
                } else {
                    "网络访问"
                },
                if value { "开" } else { "关" }
            );
            match &session.sandbox_guard {
                Some(guard) => {
                    let dir = session.project_dir.to_string_lossy().to_string();
                    crate::runtime::apply_sandbox_settings_in_place(guard, &config, &dir).await;
                    println!(
                        "✓ 沙箱 {label}（守卫已热重建，立即生效；config.toml 已写入，GUI 安全页共用）"
                    );
                }
                None => {
                    println!("✓ 沙箱 {label}（守卫未装配，重启后生效）");
                }
            }
        }
        other => {
            println!("用法: /sandbox [strict|network] [on|off]（当前参数: {other:?}）");
        }
    }
}

/// 读取当前生效的沙箱开关（守卫内容优先，未装配时读磁盘配置）
///
/// 守卫是 `tokio::sync::RwLock`：本命令跑在 async 上下文里，`blocking_read()`
/// 会 panic（"Cannot block the current thread from within a runtime"），
/// 所以用 `.await` 取读锁。
async fn sandbox_current(session: &ReplSession) -> (bool, bool) {
    match &session.sandbox_guard {
        Some(guard) => {
            let g = guard.read().await;
            (g.config().strict_mode, g.config().network_enabled)
        }
        None => {
            let c = sinocode_core::config::SinoCodeConfig::load();
            (c.sandbox.strict_mode, c.sandbox.network_enabled)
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
            // 按字节读取再解码：GBK 的 `.mcp.json` 若被 read_to_string 读失败，
            // 下面会把它当成「空配置」写回，用户已有的 MCP 服务器被静默清空。
            let mut config: serde_json::Value =
                match crate::repl::setup::read_config_text(&mcp_path) {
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
                                        println!(
                                            "  ⚠ 备份失败: {}，原文件内容可能丢失",
                                            backup_err
                                        );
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
            let config: serde_json::Value = match crate::repl::setup::read_config_text(&mcp_path) {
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

/// `/model` 交互式选择的输入解析（纯函数，便于单测）
///
/// - 空输入 → `None`（取消）；
/// - 纯数字 → 列表第 N 项的模型名（越界 → `None`）；
/// - 其它 → 原样作为模型名交给 `switch_model`（其内部处理未知名确认）。
pub(crate) fn parse_model_choice(input: &str, flat: &[(String, String)]) -> Option<String> {
    let t = input.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(n) = t.parse::<usize>() {
        return if n >= 1 && n <= flat.len() {
            Some(flat[n - 1].1.clone())
        } else {
            None
        };
    }
    Some(t.to_string())
}

#[cfg(test)]
mod model_choice_tests {
    use super::parse_model_choice;

    fn flat() -> Vec<(String, String)> {
        vec![
            ("zhipu".to_string(), "glm-5.3".to_string()),
            ("zhipu".to_string(), "glm-5.3-flash".to_string()),
            ("deepseek".to_string(), "deepseek-v4".to_string()),
        ]
    }

    #[test]
    fn parse_model_choice_number_name_and_cancel() {
        let f = flat();
        assert_eq!(
            parse_model_choice("2", &f).as_deref(),
            Some("glm-5.3-flash")
        );
        assert_eq!(parse_model_choice("3", &f).as_deref(), Some("deepseek-v4"));
        assert_eq!(parse_model_choice("0", &f), None, "越界编号取消");
        assert_eq!(parse_model_choice("9", &f), None, "越界编号取消");
        assert_eq!(parse_model_choice("", &f), None, "空输入取消");
        assert_eq!(
            parse_model_choice("  deepseek-v4 ", &f).as_deref(),
            Some("deepseek-v4"),
            "模型名原样交给 switch_model"
        );
        assert_eq!(
            parse_model_choice("custom-model", &f).as_deref(),
            Some("custom-model"),
            "自定义名交给 switch_model 做确认"
        );
    }
}

#[cfg(test)]
mod mcp_config_encoding_tests {
    /// `/mcp add` / `/mcp remove` 读取 `.mcp.json` 必须能处理 GBK。
    ///
    /// 旧实现用 `fs::read_to_string`：GBK 文件读取失败，`/mcp add` 会把整份
    /// 配置当成空配置重写，用户原有的 MCP 服务器被静默清空。
    #[test]
    fn mcp_config_reads_gbk_json_so_add_keeps_existing_servers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".mcp.json");
        let mut bytes = br#"{"mcpServers":{"existing":{"command":"node","note":""#.to_vec();
        bytes.extend_from_slice(&[0xD6, 0xD0, 0xCE, 0xC4]); // “中文” 的 GBK 字节
        bytes.extend_from_slice(br#""}}}"#);
        std::fs::write(&path, &bytes).unwrap();

        // 缺陷前提：这份文件用 `read_to_string` 必定读失败。
        assert!(
            std::fs::read_to_string(&path).is_err(),
            "样本必须是 GBK，否则测不到缺陷"
        );

        let text = crate::repl::setup::read_config_text(&path).unwrap();
        let config: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(config["mcpServers"]["existing"]["command"], "node");
        assert_eq!(
            config["mcpServers"]["existing"]["note"], "中文",
            "GBK 中的中文备注不能被丢成乱码或空串"
        );
    }
}
