use super::*;
use sinocode_plugins::hooks::{HookContext, HookEvent};

/// 重新加载 PluginRuntime 并刷新 AgentLoop 的 Skills 元数据
///
/// 在 REPL 内安装/卸载/启用/禁用插件、切换工作区信任或执行 `/reload` 后调用，
/// 使变更立即生效而无需重启。对标 Pi `/reload` 的生命周期：
///
/// ```text
/// 旧运行时 SessionStop(reason=reload)   → 扩展清理进程内状态
/// 重建 PluginRuntime
/// 重新注册 ext_<id>_ 工具 + 换 HookManager 句柄
/// 新运行时 SessionStart(reason=reload) → 扩展重建进程内状态
/// ```
///
/// `reason=reload` 经 `HookContext::user_input` 传递（`session_start` 的 typed
/// 参数就是这个字段），扩展据此与 startup/resume/new 区分。
pub(crate) async fn reload_plugin_runtime(session: &mut ReplSession) -> anyhow::Result<()> {
    let project_root = session.project_dir.clone();
    let trusted = sinocode_core::is_workspace_trusted(&project_root);

    let lifecycle_ctx = |event: HookEvent| {
        let mut ctx = HookContext::new(event).with_user_input("reason=reload");
        if let Some(sid) = session.session_id.as_deref() {
            ctx = ctx.with_session_id(sid.to_string());
        }
        ctx
    };

    // 1) 旧运行时：先给扩展一次清理机会（Pi `session_shutdown`）
    {
        let old = session.plugin_runtime.read().await;
        let _ = old
            .execute_hooks(
                HookEvent::SessionStop,
                &lifecycle_ctx(HookEvent::SessionStop),
            )
            .await;
    }

    // 2) 重建运行时
    let new_runtime = PluginRuntime::new(project_root, trusted)
        .await
        .map_err(|e| anyhow::anyhow!("重新加载插件运行时失败: {}", e))?;
    {
        let mut guard = session.plugin_runtime.write().await;
        *guard = new_runtime;
    }

    {
        let runtime = session.plugin_runtime.read().await;

        // 3) reload 会换掉 ExtensionRegistry：registry 中的 ext_<id>_ handler
        //    仍指向旧扩展，必须重新接线，否则新装/启用的扩展工具不可调用。
        //    这也是接线契约 `extension-sdk-tools` 在热重载后的延续。
        let wiring = runtime.register_sdk_extension_tools(session.executor.registry());
        for (id, name, reason) in &wiring.failures {
            eprintln!("热重载：扩展 '{id}' 工具 '{name}' 注册失败: {reason}");
        }

        if let Some(ref mut agent) = session.agent_loop {
            // Skills 元数据（含「怎么用」的加载说明）
            if !runtime.list_skill_metadata().is_empty() {
                agent.set_skills_metadata(runtime.skill_metadata_summary());
            } else {
                agent.set_skills_metadata(String::new());
            }
            // 4) AgentLoop 持有的是独立的 HookManager 句柄；不换句柄的话
            //    reload 之后所有 hook 仍跑在旧配置上（与工具同理）。
            agent.set_hook_manager(runtime.hook_manager().clone());
        }

        // 5) 新运行时：允许扩展重建进程内状态（Pi `session_start(reason=reload)`）
        let _ = runtime
            .execute_hooks(
                HookEvent::SessionStart,
                &lifecycle_ctx(HookEvent::SessionStart),
            )
            .await;
    }
    Ok(())
}

/// 处理 REPL 内 `/plugin` 斜杠命令
///
/// 支持的子命令（对标 Claude Code REPL `/plugin` 语法）：
/// - `/plugin` 或 `/plugin list` — 列出已安装插件/技能
/// - `/plugin install <name> [--git|--path] [--all] [--commit <sha>] [--scope user|project]`
/// - `/plugin uninstall <name>`
/// - `/plugin search <query>`
/// - `/plugin marketplace add <name> <source>` / `list` / `remove <name>` / `update [name]`
/// - `/plugin enable <name>` / `/plugin disable <name>`
/// - `/plugin update [name]`
/// - `/plugin rollback <name>` — 回滚到安装记录里的上一版提交
pub(crate) async fn handle_plugin_slash(args: &str, session: &mut ReplSession) {
    let client = MarketplaceClient::new();
    let project_root = session.project_dir.clone();
    let project_root_str = project_root.to_string_lossy().to_string();

    let tokens: Vec<&str> = args.split_whitespace().collect();
    if tokens.is_empty() {
        // 无参数：列出已安装
        let _ = handle_plugin_list(&project_root).await;
        println!("\n提示: 使用 /plugin install <name> 安装，/plugin search <q> 搜索市场");
        return;
    }

    let sub = tokens[0];
    let rest: Vec<&str> = tokens[1..].to_vec();

    match sub {
        "list" | "ls" => {
            let _ = handle_plugin_list(&project_root).await;
        }
        "install" | "add" => {
            if rest.is_empty() {
                println!(
                    "用法: /plugin install <name> [--git|--path] [--all] [--commit <sha>] [--scope user|project]"
                );
                println!("示例: /plugin install my-skill@anthropic-official");
                println!("      /plugin install https://github.com/owner/repo --git");
                println!("      /plugin install https://github.com/owner/skill-repo --git --all  (集合仓库安装全部技能)");
                println!("      /plugin install https://github.com/owner/repo/tree/main/some-skill --git  (指定子路径)");
                println!("      /plugin install https://github.com/owner/repo --git --commit 1a2b3c4  (复现某一版提交)");
                println!("      /plugin install ./local/skill --path");
                return;
            }
            let mut git = false;
            let mut path = false;
            let mut all = false;
            let mut commit: Option<String> = None;
            let mut scope = "user".to_string();
            let mut name_parts: Vec<&str> = Vec::new();
            let mut iter = rest.into_iter();
            while let Some(t) = iter.next() {
                match t {
                    "--git" => git = true,
                    "--path" => path = true,
                    "--all" => all = true,
                    "--commit" => {
                        if let Some(s) = iter.next() {
                            commit = Some(s.to_string());
                        }
                    }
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
            if all && !git {
                println!("[错误] --all 仅对 --git 有效");
                return;
            }
            if commit.is_some() && (!git || all) {
                println!("[错误] --commit 只能与 --git 单条目安装一起使用");
                return;
            }
            let name = name_parts.join(" ");
            match handle_plugin_install(
                &client,
                &name,
                git,
                path,
                all,
                commit.as_deref(),
                &scope,
                &project_root,
            )
            .await
            {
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
            if let Err(e) = handle_plugin_uninstall(&client, name, "user", &project_root).await {
                if let Err(e2) =
                    handle_plugin_uninstall(&client, name, "project", &project_root).await
                {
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
        "rollback" => {
            if rest.is_empty() {
                println!("用法: /plugin rollback <name>");
                return;
            }
            let name = rest[0];
            // 与 uninstall 一致：先试 user，再试 project
            let result = match handle_plugin_rollback(&client, name, "user", &project_root).await {
                Ok(()) => Ok(()),
                Err(user_err) => {
                    match handle_plugin_rollback(&client, name, "project", &project_root).await {
                        Ok(()) => Ok(()),
                        Err(_) => Err(user_err),
                    }
                }
            };
            match result {
                Ok(()) => {
                    if let Err(e) = reload_plugin_runtime(session).await {
                        println!("⚠ 热加载失败（需重启生效）: {}", e);
                    } else {
                        println!("✓ 已热加载");
                    }
                }
                Err(e) => println!("[错误] 回滚失败: {}", e),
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
            println!("  install <name> [--git|--path] [--all] [--commit <sha>] [--scope X]  安装");
            println!("  uninstall <name>        卸载");
            println!("  search <query>          搜索市场");
            println!("  marketplace add/list/remove/update  市场管理");
            println!("  enable <name>           启用插件");
            println!("  disable <name>          禁用插件");
            println!("  update [name]           更新插件");
            println!("  rollback <name>         回滚到上一版提交");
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
