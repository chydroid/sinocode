// =============================================================================
// Tauri Commands - 插件管理 / 插件辅助函数
// =============================================================================

use std::sync::Arc;

use sinocode_plugins::compat::PluginCompatLayer;
use sinocode_plugins::runtime::PluginRuntime;

use crate::commands::mcp::load_mcp_configs;
use crate::commands::util::get_project_root;
use crate::dto::*;
use crate::AppState;

// =============================================================================
// 插件管理辅助函数
// =============================================================================

/// 插件配置目录
pub(crate) fn plugin_configs_dir(project_root: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(project_root)
        .join(".sinocode")
        .join("plugin_configs")
}

/// 插件配置文件路径
pub(crate) fn plugin_config_path(project_root: &str, name: &str) -> std::path::PathBuf {
    let safe_name = name.replace(['/', '\\'], "_");
    plugin_configs_dir(project_root).join(format!("{safe_name}.json"))
}

/// 重新加载插件运行时，重建 PluginRuntime。
///
/// R-v1.0.385 致命修复：`project_root` 必须由调用方显式传入，不能在本函数内
/// `get_project_root(&*state).await` 去读 `state.config`——本函数会在
/// `set_config("project_root")` 持有 `state.config` **写锁期间**被调用
/// （见 set_config 的 project_root 分支），tokio::RwLock 不可重入，
/// 同任务持写再读会永久自锁：表现为打开任何项目都卡死，随后 list_files
/// 等待配置读锁被无限阻塞，资源管理器永远显示"空目录"。
///
/// v1.0.635：补齐 AGENTS.md §5 的热重载契约（此前只换运行时实例）：
/// 1. 旧运行时先收 `SessionStop`（给扩展清理机会）；
/// 2. 重建并替换运行时；
/// 3. 新运行时重新接线 SDK 扩展工具，并清掉旧运行时残留的 `ext_*` 工具
///    （被删除/禁用扩展的工具不会出现在新声明表里，不清理会指向旧 handler）；
/// 4. 补注册宿主扩展声明的自定义工具；
/// 5. 新运行时收 `SessionStart`，`source` 带热重载标记。
///
/// `AgentLoop` 的 hook_manager 注入不在本函数：GUI 每次 `send_message`
/// 都从当前 `plugin_runtime` 重新注入（见 `chat.rs` 的构造段），因此重建后
/// 的下一次推理天然拿到新 manager，无长驻 Agent 需要改注入。
pub(crate) async fn reload_plugin_runtime(
    state: &AppState,
    project_root: &str,
) -> Result<(), String> {
    let project_root = std::path::PathBuf::from(project_root);
    let trusted = sinocode_core::is_workspace_trusted(&project_root);
    let session_id = state.current_session_id.read().await.clone();

    // 1) 旧运行时：先给扩展一次清理机会
    {
        let old = state.plugin_runtime.read().await;
        let _ = old
            .execute_hooks(
                sinocode_plugins::hooks::HookEvent::SessionStop,
                &reload_lifecycle_context(
                    sinocode_plugins::hooks::HookEvent::SessionStop,
                    session_id.as_deref(),
                ),
            )
            .await;
    }

    // 2) 重建运行时并替换
    let new_runtime = PluginRuntime::new(project_root.clone(), trusted)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("插件运行时重新加载失败，使用空实例: {}", e);
            PluginRuntime::empty(project_root.clone())
        });
    *state.plugin_runtime.write().await = new_runtime;

    // 3) 重新接线扩展工具 + 4) 宿主扩展自定义工具 + 5) SessionStart
    {
        let runtime = state.plugin_runtime.read().await;
        rewire_runtime_tools(&runtime, state.executor.registry());
        let _ = runtime
            .execute_hooks(
                sinocode_plugins::hooks::HookEvent::SessionStart,
                &reload_lifecycle_context(
                    sinocode_plugins::hooks::HookEvent::SessionStart,
                    session_id.as_deref(),
                ),
            )
            .await;
    }

    // 插件内容变更后调和其声明的 MCP 服务器（非按需连接 / 按需表更新）
    reconcile_plugin_mcp(state, &project_root.to_string_lossy()).await;
    Ok(())
}

/// 热重载生命周期上下文。
///
/// SDK 扩展分发把 `SessionStart` 的 `user_input` 当作 `source` 参数
/// （`Extension::session_start`），因此这里用热重载标记字符串区分本次启动
/// 来自热重载而非普通启动；`SessionStop` 收到的是 `session_id`（与 CLI
/// `/reload` 的参考实现一致）。
fn reload_lifecycle_context(
    event: sinocode_plugins::hooks::HookEvent,
    session_id: Option<&str>,
) -> sinocode_plugins::hooks::HookContext {
    let mut ctx = sinocode_plugins::hooks::HookContext::new(event).with_user_input("reason=reload");
    if let Some(sid) = session_id {
        ctx = ctx.with_session_id(sid.to_string());
    }
    ctx
}

/// 清理旧运行时残留的 SDK 扩展工具，返回被移除的工具名。
///
/// `ExtensionRegistry::register_tools_into` 只对**新运行时仍然声明**的工具名
/// 做「先注销再注册」；被删除/禁用扩展声明的 `ext_*` 工具不在新声明表里，
/// 不主动清理就会继续对模型可见，且 handler 指向旧扩展实例。
///
/// 只按 `ext_` 前缀（SDK 扩展工具的宿主命名空间，见 `sdk.rs` 的
/// `format!("ext_{}_{}", ...)`）筛选：builtin、MCP（`mcp__`）、媒体工具与
/// 宿主扩展自定义工具都不在此命名空间内，不会被误删。
fn prune_stale_extension_tools(
    registry: &sinocode_tools::registry::ToolRegistry,
    registered: &[String],
) -> Vec<String> {
    let mut candidates = registry.names();
    // 延迟池里的扩展工具不在活跃表，单独收集（已装载的延迟工具会同时出现在
    // 两处，靠排序去重收口）。
    candidates.extend(registry.deferred_catalog().into_iter().map(|(n, _)| n));
    candidates.sort();
    candidates.dedup();

    let keep: std::collections::HashSet<&str> = registered.iter().map(String::as_str).collect();
    let mut removed = Vec::new();
    for name in candidates {
        if name.starts_with("ext_")
            && !keep.contains(name.as_str())
            && registry.unregister_handler_tool(&name)
        {
            removed.push(name);
        }
    }
    removed
}

/// 把新运行时声明的工具重新接线到宿主工具表。
///
/// 三步顺序有依赖：先注册新运行时声明的 SDK 扩展工具（拿到本次真实注册成功的
/// 名单），再按该名单清理旧运行时残留，最后补注册宿主扩展的自定义工具
/// （`register_custom_tools` 对已存在的名字是幂等跳过）。
fn rewire_runtime_tools(
    runtime: &PluginRuntime,
    registry: &sinocode_tools::registry::ToolRegistry,
) {
    let wiring = runtime.register_sdk_extension_tools(registry);
    if !wiring.failures.is_empty() {
        tracing::warn!(
            "插件热重载：{} 个扩展工具注册失败: {:?}",
            wiring.failures.len(),
            wiring.failures
        );
    }
    let pruned = prune_stale_extension_tools(registry, &wiring.registered);
    if !pruned.is_empty() {
        tracing::info!(
            "插件热重载：清理 {} 个残留扩展工具: {:?}",
            pruned.len(),
            pruned
        );
    }
    let extension_tools = runtime.extension_tools();
    if !extension_tools.is_empty() {
        if let Err(e) = registry.register_custom_tools(&extension_tools) {
            tracing::warn!("插件热重载后注册宿主扩展自定义工具失败: {}", e);
        }
    }
}

/// 调和已安装插件包声明的 MCP 服务器：
/// - 非按需：自动连接新增、断开移除（用户 MCP Tab 同名配置优先）；
/// - 按需：更新会话 Hub 的懒连接表，并注销从表中消失的已激活服务器。
///
/// 失败只 warn 不阻断（插件 MCP 永远不应阻塞宿主主流程）。
pub(crate) async fn reconcile_plugin_mcp(state: &AppState, project_root: &str) {
    let user_names: std::collections::HashSet<String> = load_mcp_configs()
        .await
        .iter()
        .map(|c| c.name.clone())
        .collect();

    let new_table = sinocode_core::on_demand_mcp::reconcile_plugin_transports(
        std::path::Path::new(project_root),
        &user_names,
        state.executor.registry(),
        &state.mcp_clients,
    )
    .await;

    let old_names: std::collections::HashSet<String> = state
        .on_demand_table
        .read()
        .await
        .values()
        .flatten()
        .map(|(n, _)| n.clone())
        .collect();
    let new_names: std::collections::HashSet<String> = new_table
        .values()
        .flatten()
        .map(|(n, _)| n.clone())
        .collect();
    let removed: Vec<String> = old_names.difference(&new_names).cloned().collect();

    if let Some((_, hub)) = state.on_demand_session.read().await.as_ref() {
        for name in &removed {
            hub.deactivate_server(name, state.executor.registry()).await;
        }
        hub.set_table(new_table.clone()).await;
    }
    *state.on_demand_table.write().await = new_table;
}

/// 查找插件目录
pub(crate) async fn find_plugin_dir(project_root: &str, name: &str) -> Option<std::path::PathBuf> {
    // 防止路径遍历攻击：拒绝包含路径分隔符或 ".." 的名称
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        tracing::warn!("拒绝查找包含路径分隔符或 '..' 的插件名: {}", name);
        return None;
    }
    let search_name = name.strip_prefix('/').unwrap_or(name);

    // 先搜索项目级目录
    for base in [".sinocode", ".claude"] {
        let base_dir = std::path::PathBuf::from(project_root).join(base);
        if !base_dir.exists() {
            continue;
        }
        let plugins_dir = base_dir.join("plugins");
        if plugins_dir.join(search_name).is_dir() {
            return Some(plugins_dir.join(search_name));
        }
        // 也搜索 Skills/Commands/Subagents 目录
        for sub in ["skills", "commands", "subagents"] {
            let candidate = base_dir.join(sub).join(search_name);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }

    // 再搜索用户级目录（~/.sinocode/{plugins,skills}/ 和 ~/.claude/{plugins,skills}/）
    if let Some(home) = dirs::home_dir() {
        for base in [".sinocode", ".claude"] {
            for sub in ["plugins", "skills"] {
                let candidate = home.join(base).join(sub).join(search_name);
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

// =============================================================================
// 工作区信任
// =============================================================================

/// 查询当前工作区信任状态：`trusted` / `untrusted` / `unconfirmed`
#[tauri::command]
pub(crate) async fn get_workspace_trust(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let root = get_project_root(&state).await;
    Ok(
        sinocode_core::workspace_trust_status(std::path::Path::new(&root))
            .as_str()
            .to_string(),
    )
}

/// 信任当前工作区，并热重载插件运行时使项目资源立即生效。
///
/// 项目级 `config.toml` 属于启动期配置，需下次启动才应用。
#[tauri::command]
pub(crate) async fn trust_current_workspace(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    trust_current_workspace_impl(&state).await
}

/// `trust_current_workspace` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn trust_current_workspace_impl(state: &Arc<AppState>) -> Result<(), String> {
    let root = get_project_root(state).await;
    if !sinocode_core::trust_workspace(std::path::Path::new(&root), Some("GUI 用户确认")) {
        return Err("信任记录写入失败".to_string());
    }
    reload_plugin_runtime(state, &root).await
}

/// 撤销当前工作区信任，并重载插件运行时立即卸载项目资源
#[tauri::command]
pub(crate) async fn untrust_current_workspace(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    untrust_current_workspace_impl(&state).await
}

/// `untrust_current_workspace` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn untrust_current_workspace_impl(state: &Arc<AppState>) -> Result<(), String> {
    let root = get_project_root(state).await;
    if !sinocode_core::untrust_workspace(std::path::Path::new(&root)) {
        return Err("信任记录写入失败".to_string());
    }
    reload_plugin_runtime(state, &root).await
}

// =============================================================================
// Tauri Commands - 插件
// =============================================================================

/// 列出插件
#[tauri::command]
pub(crate) async fn list_plugins(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<PluginInfo>, String> {
    let disabled = sinocode_plugins::compat::load_disabled_plugins().await;
    let disabled_set: std::collections::HashSet<String> = disabled.into_iter().collect();

    let runtime = state.plugin_runtime.read().await;
    let plugins_info: Vec<PluginInfo> = runtime
        .list_commands()
        .iter()
        .map(|(name, desc)| {
            let plugin_name = format!("/{}", name);
            let enabled = !disabled_set.contains(&plugin_name);
            PluginInfo {
                name: plugin_name,
                description: desc.to_string(),
                enabled,
                category: "command".to_string(),
                source: "local".to_string(),
                version: "1.0.0".to_string(),
                source_detail: None,
                can_rollback: false,
            }
        })
        .chain(runtime.list_subagents().iter().map(|(name, desc)| {
            let enabled = !disabled_set.contains(*name);
            PluginInfo {
                name: name.to_string(),
                description: desc.to_string(),
                enabled,
                category: "subagent".to_string(),
                source: "local".to_string(),
                version: "1.0.0".to_string(),
                source_detail: None,
                can_rollback: false,
            }
        }))
        .chain(runtime.list_skill_metadata().into_iter().map(|skill| {
            let plugin_name = skill.name.clone();
            let enabled = !disabled_set.contains(&plugin_name);
            PluginInfo {
                name: plugin_name,
                description: skill.description.clone(),
                enabled,
                category: "skill".to_string(),
                source: "local".to_string(),
                version: "1.0.0".to_string(),
                source_detail: None,
                can_rollback: false,
            }
        }))
        .collect();

    Ok(plugins_info)
}

/// R-FIX-2026-10-21：列出已安装插件包（包级条目，供 GUI 面板按包折叠）
///
/// 返回 1 条/已安装包的元数据（name/description/version），category 固定为
/// `"package"`，隐藏包内部的技能/Hook/命令/子代理组件（那些仍由
/// [`list_plugins`] 平铺，供输入框 @技能 补全等场景使用）。
///
/// 来源与回滚能力来自安装记录（`plugins.lock.json`，user + project 两份合并，
/// 与 CLI `plugin list` 同一份数据）：`source_detail` 是人类可读的来源行
/// （git/market + 提交短号），`can_rollback` 表示记录里有上一版提交。
/// 无记录的历史安装两项分别为 None/false——不编造来源。
#[tauri::command]
pub(crate) async fn list_installed_packages(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<PluginInfo>, String> {
    list_installed_packages_impl(&state).await
}

/// `list_installed_packages` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn list_installed_packages_impl(
    state: &Arc<AppState>,
) -> Result<Vec<PluginInfo>, String> {
    let runtime = state.plugin_runtime.read().await;
    let project_root = runtime.project_root().to_path_buf();

    let compat = PluginCompatLayer::new(project_root.clone());
    let briefs = compat
        .list_installed_package_briefs()
        .await
        .map_err(|e| format!("读取已安装插件包清单失败: {e}"))?;

    let disabled = sinocode_plugins::compat::load_disabled_plugins().await;
    let disabled_set: std::collections::HashSet<String> = disabled.into_iter().collect();

    let user_lock = sinocode_plugins::InstallLock::load("user", None)
        .await
        .unwrap_or_default();
    let project_lock = sinocode_plugins::InstallLock::load("project", Some(&project_root))
        .await
        .unwrap_or_default();

    let plugins_info: Vec<PluginInfo> = briefs
        .into_iter()
        .map(|b| {
            let enabled = !disabled_set.contains(&b.name);
            let record = project_lock
                .find_by_name(&b.name)
                .or_else(|| user_lock.find_by_name(&b.name));
            let (source_detail, can_rollback) = match record {
                Some(rec) => (origin_line(rec), rec.previous_commit.is_some()),
                None => (None, false),
            };
            PluginInfo {
                name: b.name,
                description: b.description,
                enabled,
                category: "package".to_string(),
                source: "local".to_string(),
                version: b.version,
                source_detail,
                can_rollback,
            }
        })
        .collect();

    Ok(plugins_info)
}

/// 安装记录 → 人类可读的一行来源（与 CLI `plugin list` 的 print_origin 同语义）
fn origin_line(rec: &sinocode_plugins::InstallRecord) -> Option<String> {
    let sha = rec
        .commit
        .as_deref()
        .map(|c| c[..c.len().min(7)].to_string());
    use sinocode_plugins::InstallOrigin as O;
    Some(match &rec.origin {
        O::Git {
            url, entry_path, ..
        } => {
            let path = if entry_path.is_empty() {
                String::new()
            } else {
                format!(":{entry_path}")
            };
            match sha {
                Some(s) => format!("git {url}{path} @ {s}"),
                None => format!("git {url}{path}"),
            }
        }
        O::Marketplace { source, .. } => match sha {
            Some(s) => format!("market {source} @ {s}"),
            None => format!("market {source}"),
        },
        O::Local { path, .. } => format!("local {}", path.display()),
    })
}

/// 回滚插件包到上一版提交（安装记录的 `previous_commit`）
///
/// 作用域自动探测：先查 project 锁再查 user 锁，按**找到记录**的那个回滚——
/// 前端只有包名，不该替用户猜作用域。无记录或无上一版时返回错误文案
/// （按钮只在 `can_rollback` 时亮，这里是兜底）。
#[tauri::command]
pub(crate) async fn rollback_plugin(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<String, String> {
    let root = get_project_root(&state).await;
    let project_root = std::path::PathBuf::from(&root);

    let mut scope = None;
    for s in ["project", "user"] {
        if let Ok(lock) = sinocode_plugins::InstallLock::load(s, Some(&project_root)).await {
            if lock.find_by_name(&name).is_some() {
                scope = Some(s.to_string());
                break;
            }
        }
    }
    let scope = scope.ok_or_else(|| format!("未找到 {name} 的安装记录，无法回滚"))?;

    let client = sinocode_plugins::marketplace::MarketplaceClient::new();
    let entry = client
        .rollback_install(&name, &scope, Some(&project_root))
        .await
        .map_err(|e| format!("{}", e))?;
    reload_plugin_runtime(&state, &root).await?;
    Ok(format!(
        "已回滚 {}（{scope}）→ 提交 {}",
        entry.name,
        entry.commit.as_deref().unwrap_or("?")
    ))
}

/// 列出已安装技能（R-FIX-2026-10-12：供输入框 @技能 引用补全）
///
/// 返回插件运行时加载的全部技能元数据（用户级/项目级 skills/ 与已安装插件包内
/// skills/），按名称排序（`list_skill_metadata` 已排序，保证提示确定性）。
#[tauri::command]
pub(crate) async fn list_installed_skills(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<SkillBrief>, String> {
    list_installed_skills_impl(&state).await
}

/// `list_installed_skills` 的内部实现（供非 Tauri 命令上下文调用，如 slash 命令）。
pub(crate) async fn list_installed_skills_impl(
    state: &Arc<AppState>,
) -> Result<Vec<SkillBrief>, String> {
    let runtime = state.plugin_runtime.read().await;
    Ok(runtime
        .list_skill_metadata()
        .into_iter()
        .map(|s| SkillBrief {
            name: s.name.clone(),
            description: s.description.clone(),
        })
        .collect())
}

/// 搜索 Skills（带 5 分钟缓存）
///
/// 搜索策略：名称匹配 > 触发词匹配 > 标签匹配 > 描述关键词匹配。
/// 结果按匹配优先级排序，缓存 5 分钟。
#[tauri::command]
pub(crate) async fn search_skills(
    state: tauri::State<'_, Arc<AppState>>,
    query: String,
) -> Result<Vec<SkillSearchResult>, String> {
    let query_lower = query.to_lowercase();
    if query_lower.is_empty() {
        return Ok(Vec::new());
    }

    // 1. 检查缓存（TTL 5 分钟）
    {
        let cache = state.skill_search_cache.read().await;
        if let Some((timestamp, results)) = cache.get(&query_lower) {
            if timestamp.elapsed() < std::time::Duration::from_secs(300) {
                return Ok(results.clone());
            }
        }
    }

    // 2. 搜索 Skills
    let runtime = state.plugin_runtime.read().await;
    let metadata_list = runtime.list_skill_metadata();

    let mut results: Vec<SkillSearchResult> = Vec::new();
    let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();

    // 名称匹配（最高优先级）
    for meta in &metadata_list {
        if meta.name.to_lowercase().contains(&query_lower) && seen_names.insert(meta.name.clone()) {
            results.push(SkillSearchResult {
                name: meta.name.clone(),
                description: meta.description.clone(),
                tags: meta.tags.clone(),
                triggers: meta.triggers.clone(),
                match_type: "name".to_string(),
            });
        }
    }

    // 触发词匹配
    for meta in &metadata_list {
        if meta
            .triggers
            .iter()
            .any(|t| t.to_lowercase().contains(&query_lower))
            && seen_names.insert(meta.name.clone())
        {
            results.push(SkillSearchResult {
                name: meta.name.clone(),
                description: meta.description.clone(),
                tags: meta.tags.clone(),
                triggers: meta.triggers.clone(),
                match_type: "trigger".to_string(),
            });
        }
    }

    // 标签匹配
    for meta in &metadata_list {
        if meta
            .tags
            .iter()
            .any(|t| t.to_lowercase().contains(&query_lower))
            && seen_names.insert(meta.name.clone())
        {
            results.push(SkillSearchResult {
                name: meta.name.clone(),
                description: meta.description.clone(),
                tags: meta.tags.clone(),
                triggers: meta.triggers.clone(),
                match_type: "tag".to_string(),
            });
        }
    }

    // 描述关键词匹配
    for meta in &metadata_list {
        let desc_lower = meta.description.to_lowercase();
        if query_lower
            .split_whitespace()
            .all(|kw| desc_lower.contains(kw))
            && seen_names.insert(meta.name.clone())
        {
            results.push(SkillSearchResult {
                name: meta.name.clone(),
                description: meta.description.clone(),
                tags: meta.tags.clone(),
                triggers: meta.triggers.clone(),
                match_type: "description".to_string(),
            });
        }
    }

    // 3. 写入缓存（R8.3f: 添加容量限制，超过 256 条时淘汰最旧条目）
    {
        let mut cache = state.skill_search_cache.write().await;
        // 惰性淘汰：先移除已过期条目
        let now = std::time::Instant::now();
        cache.retain(|_, (ts, _)| now.duration_since(*ts).as_secs() < 300);
        // 容量限制：超过 256 条时淘汰最旧的条目
        if cache.len() >= 256 {
            let mut entries: Vec<_> = cache.iter().map(|(k, (ts, _))| (k.clone(), *ts)).collect();
            entries.sort_by_key(|(_, ts)| *ts);
            let to_remove = entries.len().saturating_sub(255);
            for (k, _) in entries.into_iter().take(to_remove) {
                cache.remove(&k);
            }
        }
        cache.insert(query_lower, (now, results.clone()));
    }

    Ok(results)
}

/// 切换插件启用状态
///
/// 将插件名称加入或移出 `~/.sinocode/disabled_plugins.json` 的 disabled 列表，
/// 并重新加载插件运行时使变更生效。与 CLI 的 enable/disable 共享同一持久化。
#[tauri::command]
pub(crate) async fn toggle_plugin(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    enabled: bool,
) -> Result<(), String> {
    let mut disabled = sinocode_plugins::compat::load_disabled_plugins().await;

    if enabled {
        disabled.retain(|n| n != &name);
    } else if !disabled.contains(&name) {
        disabled.push(name.clone());
    }

    sinocode_plugins::compat::save_disabled_plugins(&disabled)
        .await
        .map_err(|e| format!("保存禁用状态失败: {e}"))?;
    let reload_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &reload_root).await?;
    tracing::info!("插件 {} 已 {}", name, if enabled { "启用" } else { "禁用" });
    Ok(())
}

/// 安装插件/技能
///
/// 支持三种安装方式：
/// 1. 本地目录路径：直接复制到 `.sinocode/skills/<name>/`
/// 2. Git URL（https:// 或 git@）：git clone 后复制 SKILL.md 所在目录
/// 3. 市场引用（<skill>@<marketplace>）：从市场拉取并安装
#[tauri::command]
pub(crate) async fn install_plugin(
    state: tauri::State<'_, Arc<AppState>>,
    source: String,
    scope: Option<String>,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let scope = scope.unwrap_or_else(|| "user".to_string());
    let source_trimmed = source.trim();
    let project_path = std::path::Path::new(&project_root);

    let entry = if source_trimmed.starts_with("https://") || source_trimmed.starts_with("git@") {
        // Git URL 安装
        let client = sinocode_plugins::MarketplaceClient::new();
        if !sinocode_plugins::MarketplaceClient::check_git_available() {
            return Err("系统未安装 git，无法从 Git URL 安装".to_string());
        }
        client
            .install_from_git(source_trimmed, &scope, Some(project_path))
            .await
            .map_err(|e| format!("{}", e))?
    } else if source_trimmed.contains('@') && !source_trimmed.contains(std::path::MAIN_SEPARATOR) {
        // 市场安装：<skill>@<marketplace>
        let client = sinocode_plugins::MarketplaceClient::new();
        let (skill_name, marketplace_name) = parse_market_ref(source_trimmed);
        let config = sinocode_plugins::MarketplaceConfig::load().await;
        let source = config
            .find(&marketplace_name)
            .cloned()
            .ok_or_else(|| format!("未找到市场源: {}", marketplace_name))?;
        let manifest = client
            .fetch_manifest(&source)
            .await
            .map_err(|e| format!("拉取市场清单失败: {}", e))?;
        let skill_entry = manifest
            .skills
            .iter()
            .find(|s| s.name == skill_name)
            .ok_or_else(|| format!("市场中未找到技能: {}", skill_name))?
            .clone();
        // 带依赖解析：plugin.json 声明的子依赖从同一市场递归补装（缺失/失败告警不阻断）
        client
            .install_skill_with_dependencies(&source, &skill_entry, &scope, Some(project_path))
            .await
            .map_err(|e| format!("{}", e))?
    } else {
        // 本地路径安装
        let src = std::path::PathBuf::from(source_trimmed);
        if !src.exists() || !src.is_dir() {
            return Err(format!("插件源目录不存在: {}", src.display()));
        }
        let client = sinocode_plugins::MarketplaceClient::new();
        client
            .install_from_path(&src, &scope, Some(project_path))
            .await
            .map_err(|e| format!("{}", e))?
    };

    let reload_root = get_project_root(&state).await;
    reload_plugin_runtime(&state, &reload_root).await?;
    match entry.kind {
        sinocode_plugins::InstalledKind::Plugin => {
            tracing::info!("插件包 {} 安装完成 → {}", entry.name, entry.path.display());
        }
        sinocode_plugins::InstalledKind::Skill => {
            tracing::info!("技能 {} 安装完成 → {}", entry.name, entry.path.display());
        }
    }
    Ok(entry.name)
}

/// 解析 <skill>@<marketplace> 格式的引用
///
/// 返回 (skill_name, marketplace_name)
/// 如果没有 @，则默认使用 "anthropic-official" 市场
/// R16-DEEP-029: 默认市场从 sinocode-official（指向不存在的仓库）改为 anthropic-official
pub(crate) fn parse_market_ref(input: &str) -> (String, String) {
    if let Some(idx) = input.find('@') {
        let skill = input[..idx].to_string();
        let marketplace = input[idx + 1..].to_string();
        (skill, marketplace)
    } else {
        (input.to_string(), "anthropic-official".to_string())
    }
}

/// 卸载插件
///
/// 从 `.sinocode/` 或 `.claude/` 目录中删除匹配的插件目录，
/// 并重新加载插件运行时。
#[tauri::command]
pub(crate) async fn uninstall_plugin(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<(), String> {
    let project_root = get_project_root(&state).await;
    let Some(plugin_dir) = find_plugin_dir(&project_root, &name).await else {
        return Err(format!("未找到插件: {name}"));
    };

    tokio::fs::remove_dir_all(&plugin_dir)
        .await
        .map_err(|e| format!("删除插件目录失败: {e}"))?;
    purge_install_records(&name, &project_root).await;
    reload_plugin_runtime(&state, &project_root).await?;

    tracing::info!("插件 {} 已卸载", name);
    Ok(())
}

/// 清掉指向已删除目录的安装记录
///
/// 只删落盘目录已不存在的同名条目：`.claude/` 与 `.sinocode/` 可能各有一份，
/// 删掉一份时另一份的记录仍然有效，不能连坐。
async fn purge_install_records(name: &str, project_root: &str) {
    let project_path = std::path::Path::new(project_root);
    for (scope, root) in [("user", None), ("project", Some(project_path))] {
        let mut lock = match sinocode_plugins::InstallLock::load(scope, root).await {
            Ok(lock) => lock,
            Err(e) => {
                tracing::warn!("读取 {scope} 安装记录失败: {e}");
                continue;
            }
        };
        if lock.remove_dangling(name) == 0 {
            continue;
        }
        if let Err(e) = lock.save(scope, root).await {
            tracing::warn!("清理 {scope} 安装记录失败: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_plugins::hooks::HookEvent;
    use sinocode_plugins::sdk::Extension;
    use sinocode_tools::error::ToolResult;
    use sinocode_tools::registry::{ToolHandler, ToolHandlerRegistration, ToolRegistry};
    use sinocode_tools::types::{RiskLevel, Tool, ToolCategory, ToolContext, ToolExecutionResult};

    struct EchoHandler;

    #[async_trait::async_trait]
    impl ToolHandler for EchoHandler {
        async fn execute(
            &self,
            tool_name: &str,
            _args: &serde_json::Value,
            _context: &ToolContext,
        ) -> ToolResult<ToolExecutionResult> {
            Ok(ToolExecutionResult::success(tool_name, "ok"))
        }
    }

    /// 声明一个工具的最小扩展（id / 裸工具名）
    struct OneToolExt {
        id: &'static str,
        raw_name: &'static str,
    }

    #[async_trait::async_trait]
    impl Extension for OneToolExt {
        fn id(&self) -> &str {
            self.id
        }

        fn tools(&self) -> Vec<ToolHandlerRegistration> {
            vec![ToolHandlerRegistration {
                tool: Tool::new(
                    self.raw_name,
                    "测试扩展工具",
                    ToolCategory::Custom("ext".to_string()),
                    RiskLevel::Low,
                ),
                handler: Arc::new(EchoHandler),
            }]
        }
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("sinocode-gui-reload-{tag}-{}", std::process::id()))
    }

    /// 热重载后扩展工具必须重新接线；被移除扩展的 `ext_*` 工具必须被清理，
    /// 且不得误伤非 `ext_` 前缀的工具。
    #[tokio::test]
    async fn rewire_runtime_tools_replaces_and_prunes_extension_tools() {
        let registry = ToolRegistry::new();

        // 非扩展命名空间的工具，必须全程保留
        registry
            .register(Tool::new(
                "mcp__demo__ping",
                "MCP 工具",
                ToolCategory::Network,
                RiskLevel::Low,
            ))
            .unwrap();

        // 第一次接线：扩展 alpha 声明一个工具
        let first = PluginRuntime::empty(temp_root("first"));
        let alpha = Arc::new(OneToolExt {
            id: "alpha",
            raw_name: "ping",
        });
        assert!(
            first.hook_manager().read().await.register_extension(alpha),
            "扩展应注册成功"
        );
        rewire_runtime_tools(&first, &registry);
        assert!(
            registry.contains("ext_alpha_ping"),
            "首次接线后扩展工具应在活跃表中"
        );
        assert!(registry.handler_for("ext_alpha_ping").is_some());
        assert_eq!(registry.handler_tool_count(), 1);

        // 第二次接线：新运行时不再包含 alpha
        let second = PluginRuntime::empty(temp_root("second"));
        rewire_runtime_tools(&second, &registry);
        assert!(
            !registry.contains("ext_alpha_ping"),
            "被移除扩展的 ext_* 工具必须被清理，否则指向旧 handler"
        );
        assert!(registry.handler_for("ext_alpha_ping").is_none());
        assert_eq!(registry.handler_tool_count(), 0);
        assert!(
            registry.contains("mcp__demo__ping"),
            "非 ext_ 前缀工具不得被清理"
        );
    }

    /// 热重载生命周期上下文：SessionStart 带热重载标记（SDK 会把它当 source），
    /// SessionStop 带 session_id，两者都携带正确的事件类型。
    #[test]
    fn reload_lifecycle_context_marks_reload_and_session() {
        let start = reload_lifecycle_context(HookEvent::SessionStart, Some("sess-1"));
        assert_eq!(start.event, HookEvent::SessionStart);
        assert_eq!(start.user_input.as_deref(), Some("reason=reload"));
        assert_eq!(start.session_id.as_deref(), Some("sess-1"));

        let stop = reload_lifecycle_context(HookEvent::SessionStop, None);
        assert_eq!(stop.event, HookEvent::SessionStop);
        assert_eq!(stop.session_id, None);
    }
}
