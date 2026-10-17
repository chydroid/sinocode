// =============================================================================
// Tauri Commands - MCP 服务器管理
// =============================================================================

use std::collections::HashMap;
use std::sync::Arc;

use sinocode_tools::mcp::{McpClient, McpServerConfig};

use crate::commands::plugins::reconcile_plugin_mcp;
use crate::commands::util::get_project_root;
use crate::dto::*;
use crate::AppState;

/// 获取 MCP 服务器状态
///
/// 对所有已注册的 MCP 客户端执行健康检查，通过 `list_tools` 验证连接是否可用，
/// 并返回每个服务器的名称、连接状态、工具数量、传输类型和响应延迟。
#[tauri::command]
pub(crate) async fn get_mcp_server_status(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<Vec<McpServerStatus>, String> {
    // 短暂持锁：clone 所有 client 的 Arc 副本后立即释放全局锁
    let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
        let clients = state.mcp_clients.lock().await;
        clients.iter().cloned().collect()
    };
    // 全局锁已释放，逐个 lock 调用 list_tools（不阻塞其他 MCP 操作）

    // 按需 MCP 状态快照：active=true 表示子进程运行中（必然也在 client 列表里）
    let lazy_statuses = state.lazy_mcp.statuses().await;
    let mut reported_lazy = std::collections::HashSet::new();

    let mut statuses = Vec::new();
    for client_arc in client_arcs {
        let mut client = client_arc.lock().await;
        let transport = client.transport_type().to_string();
        let name = client.server_name().to_string();
        let healthy = client.is_healthy();
        // 该实时连接是否属于用户按需 MCP（插件 MCP 为 false）
        let on_demand = lazy_statuses
            .iter()
            .any(|s| s.sanitized_name == sinocode_tools::types::sanitize_tool_name(&name));
        if on_demand {
            reported_lazy.insert(sinocode_tools::types::sanitize_tool_name(&name));
        }

        // 不健康服务器跳过 list_tools 调用，避免 30s 超时
        if !healthy {
            statuses.push(McpServerStatus {
                name,
                connected: false,
                tool_count: 0,
                transport,
                latency_ms: None,
                healthy: false,
                on_demand,
            });
            continue;
        }

        let start = std::time::Instant::now();
        // 添加 15 秒超时，避免 MCP 服务器无响应时无限阻塞
        match tokio::time::timeout(std::time::Duration::from_secs(15), client.list_tools()).await {
            Ok(Ok(tools)) => {
                let latency_ms = start.elapsed().as_millis() as u64;
                statuses.push(McpServerStatus {
                    name,
                    connected: true,
                    tool_count: tools.len(),
                    transport,
                    latency_ms: Some(latency_ms),
                    healthy: true,
                    on_demand,
                });
            }
            Ok(Err(e)) => {
                tracing::warn!("MCP 服务器 '{}' 健康检查失败: {}", name, e);
                client.mark_unhealthy();
                statuses.push(McpServerStatus {
                    name,
                    connected: false,
                    tool_count: 0,
                    transport,
                    latency_ms: None,
                    healthy: false,
                    on_demand,
                });
            }
            Err(_) => {
                tracing::warn!("MCP 服务器 '{}' list_tools 超时（15s）", name);
                client.mark_unhealthy();
                statuses.push(McpServerStatus {
                    name,
                    connected: false,
                    tool_count: 0,
                    transport,
                    latency_ms: None,
                    healthy: false,
                    on_demand,
                });
            }
        }
    }

    // 按需但当前空闲（未冷启动）的已启用服务器：显示「按需·空闲」，
    // 工具数取磁盘 schema 缓存（无缓存则 0，首轮对话后出现）。
    let schema_cache = sinocode_tools::mcp::McpSchemaCache::load();
    for lazy in &lazy_statuses {
        if lazy.active || reported_lazy.contains(&lazy.sanitized_name) {
            continue;
        }
        let tool_count = schema_cache.get(&lazy.name).map(|t| t.len()).unwrap_or(0);
        statuses.push(McpServerStatus {
            name: lazy.name.clone(),
            connected: false,
            tool_count,
            transport: "stdio".to_string(),
            latency_ms: None,
            healthy: true,
            on_demand: true,
        });
    }

    statuses.sort_by(|a, b| a.name.cmp(&b.name));

    // 内置 MCP 服务器已随 v1.0.405 精简整体下线（builtin_mcp.rs 已删除），
    // MCP 能力统一通过外部 MCP server 提供，状态见上方外部 MCP 检查。

    Ok(statuses)
}

/// 获取 MCP 配置文件路径
pub(crate) fn mcp_config_path() -> Result<std::path::PathBuf, String> {
    let config_dir = dirs::config_dir()
        .ok_or_else(|| "无法获取配置目录".to_string())?
        .join("sinocode");
    std::fs::create_dir_all(&config_dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
    Ok(config_dir.join("mcp_servers.json"))
}

/// 保存 MCP 服务器配置列表
pub(crate) async fn save_mcp_configs(configs: &[McpServerConfig]) -> Result<(), String> {
    let path = mcp_config_path()?;
    let json =
        serde_json::to_string_pretty(configs).map_err(|e| format!("序列化 MCP 配置失败: {}", e))?;
    // 使用原子写入避免文件损坏
    let tmp_path = path.with_extension("json.tmp");
    tokio::fs::write(&tmp_path, &json)
        .await
        .map_err(|e| format!("写入 MCP 配置失败: {}", e))?;
    tokio::fs::rename(&tmp_path, &path)
        .await
        .map_err(|e| format!("重命名 MCP 配置失败: {}", e))?;
    Ok(())
}

/// 加载 MCP 服务器配置列表
pub(crate) async fn load_mcp_configs() -> Vec<McpServerConfig> {
    let path = match mcp_config_path() {
        Ok(p) => p,
        Err(_) => return Vec::new(),
    };
    if !path.exists() {
        return Vec::new();
    }
    match tokio::fs::read_to_string(&path).await {
        Ok(json) => serde_json::from_str(&json).unwrap_or_else(|e| {
            tracing::warn!("解析 MCP 配置失败: {}", e);
            Vec::new()
        }),
        Err(e) => {
            tracing::warn!("读取 MCP 配置失败: {}", e);
            Vec::new()
        }
    }
}

/// 添加或更新 MCP 服务器配置（持久化）
pub(crate) async fn add_mcp_config(config: McpServerConfig) -> Result<(), String> {
    let mut configs = load_mcp_configs().await;
    // 替换同名的旧配置
    configs.retain(|c| c.name != config.name);
    configs.push(config);
    save_mcp_configs(&configs).await
}

/// 删除 MCP 服务器配置（持久化）
pub(crate) async fn remove_mcp_config(name: &str) -> Result<(), String> {
    let mut configs = load_mcp_configs().await;
    configs.retain(|c| c.name != name);
    save_mcp_configs(&configs).await
}

/// 获取所有持久化的 MCP 服务器配置（含环境变量）
#[tauri::command]
pub(crate) async fn get_mcp_configs() -> Result<Vec<sinocode_tools::mcp::McpServerConfig>, String> {
    Ok(load_mcp_configs().await)
}

/// 停止 MCP 客户端前抓取启动诊断（v1.0.461）。
///
/// 必须在 `client.stop()` 之前调用（stop 会杀掉子进程、丢失 stderr）。
/// 返回追加到错误消息后的文本：有诊断时带两个前导换行，无诊断时为空串。
pub(crate) async fn mcp_failure_extra(client: &mut McpClient) -> String {
    let hint = client.start_failure_hint().await;
    if hint.trim().is_empty() {
        String::new()
    } else {
        format!("\n\n{hint}")
    }
}

/// 安装 MCP Skill（带 dry-run 验证）
///
/// 启动 MCP 服务器并调用 list_tools 验证连接是否正常。
/// 验证通过后，将工具注册到工具注册表并将客户端添加到 MCP 客户端列表。
/// 验证失败则返回错误，不保留客户端。
#[tauri::command]
pub(crate) async fn install_mcp_skill(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    command: String,
    args: Vec<String>,
    env: HashMap<String, String>,
) -> Result<serde_json::Value, String> {
    // 0. 安全校验：command 必须是纯可执行文件路径，不含 shell 元字符
    // Windows 上额外允许反斜杠（路径分隔符），如 C:\Users\foo\npx.cmd
    if !command.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || c == '.'
            || c == '_'
            || c == '-'
            || c == '/'
            || (cfg!(target_os = "windows") && c == '\\')
    }) {
        return Err(format!(
            "MCP 命令 '{}' 包含非法字符（仅允许字母、数字、._-/{}），参数应通过 args 数组传递",
            command,
            if cfg!(target_os = "windows") {
                "、\\"
            } else {
                ""
            }
        ));
    }
    if sinocode_tools::executor::is_dangerous_command(&command) {
        return Err(format!("MCP 命令 '{}' 被识别为危险命令", command));
    }

    // 0.5 解析命令路径，提供友好的未找到提示
    let resolved_command = resolve_command_path(&command).await.map_err(|_| {
        let node_msg = if command.contains("npx") || command.contains("node") {
            "\n   - 安装 Node.js：https://nodejs.org/ （npx 随 Node.js 自动安装）"
        } else if command.contains("python") || command.contains("uvx") {
            "\n   - 安装 Python：https://www.python.org/downloads/"
        } else {
            ""
        };
        format!(
            "命令 '{command}' 未找到（program not found）。\
             {node_msg}\n\n\
             💡 解决办法：\n\
             1. 在终端中执行 `where {command}`（Windows）或 `which {command}`（macOS/Linux）确认命令是否安装\n\
             2. 如果终端中可执行，但 SinoCode 中找不到，请使用完整路径代替：\n\
             {}\n\
             3. 添加后重启 SinoCode 即可生效",
            if cfg!(target_os = "windows") {
                format!("   示例：`C:\\Program Files\\nodejs\\npx.cmd` 或 `C:\\Users\\{}\\AppData\\Roaming\\npm\\npx.cmd`",
                    std::env::var("USERNAME").as_deref().unwrap_or("用户名"))
            } else {
                "   示例：`/usr/local/bin/npx` 或 `$(which npx)`".to_string()
            }
        )
    })?;

    // 2. 创建 MCP 客户端配置（使用解析后的完整路径）
    let mut env = env;
    // R2.4-ENH：对 Tavily MCP 自动注入国内镜像 Base URL（api.tavily.cn），规避
    // api.tavily.com 在国内网络下经常超时/失败的问题。只要用户未显式设置
    // TAVILY_BASE_URL，安装 tavily-mcp/@tavily/mcp 时自动带上国内镜像，保证
    // 国内用户开箱即用。用户若想用官方域名，可自行把 TAVILY_BASE_URL 覆盖为
    // https://api.tavily.com。
    let lower_name = name.to_lowercase();
    let lower_args = format!("{:?}", args).to_lowercase();
    let is_tavily = lower_name.contains("tavily")
        || lower_args.contains("tavily-mcp")
        || lower_args.contains("@tavily/mcp");
    if is_tavily && !env.keys().any(|k| k.to_lowercase() == "tavily_base_url") {
        env.insert(
            "TAVILY_BASE_URL".to_string(),
            "https://api.tavily.cn".to_string(),
        );
        tracing::info!(
            "MCP 服务器 '{}' 为 Tavily，已自动注入国内镜像 TAVILY_BASE_URL=https://api.tavily.cn（可用官方域名则置空或覆盖）",
            name
        );
    }

    let config = McpServerConfig {
        name: name.clone(),
        command: resolved_command,
        args,
        env,
        auto_connect: true,
    };

    // 2. 创建并启动客户端（带 30 秒超时）
    let mut client = McpClient::new(config.clone());
    client.set_server_name(name.clone());

    let start_timeout = std::time::Duration::from_secs(30);
    match tokio::time::timeout(start_timeout, client.start()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            // stop 前取子进程/stderr 诊断（包名 404、命令未安装、Key 缺失等真实原因）
            let extra = mcp_failure_extra(&mut client).await;
            let _ = client.stop().await;
            return Err(format!("MCP 服务器 '{name}' 启动失败: {e}{extra}"));
        }
        Err(_) => {
            let extra = mcp_failure_extra(&mut client).await;
            let _ = client.stop().await;
            return Err(format!(
                "MCP 服务器 '{name}' 启动超时（30 秒内未完成握手）{extra}"
            ));
        }
    }

    // 3. 验证：调用 list_tools（带 15 秒超时）
    let list_timeout = std::time::Duration::from_secs(15);
    let tools = match tokio::time::timeout(list_timeout, client.list_tools()).await {
        Ok(Ok(tools)) => tools,
        Ok(Err(e)) => {
            let extra = mcp_failure_extra(&mut client).await;
            let _ = client.stop().await;
            return Err(format!("MCP 服务器 '{name}' list_tools 失败: {e}{extra}"));
        }
        Err(_) => {
            let extra = mcp_failure_extra(&mut client).await;
            let _ = client.stop().await;
            return Err(format!(
                "MCP 服务器 '{name}' list_tools 超时（15 秒）{extra}"
            ));
        }
    };

    let tool_count = tools.len();

    // 4. 写入磁盘 schema 缓存（按需模式：模型从缓存看到工具，首次调用冷启动）
    {
        let mut cache = sinocode_tools::mcp::McpSchemaCache::load();
        cache.set(&name, tools);
        cache.save();
    }

    // 5. 验证完成立即停止子进程——非常驻连接（空闲/未使用零进程）
    let _ = client.stop().await;

    // 5.5 持久化 MCP 服务器配置
    if let Err(e) = add_mcp_config(config).await {
        tracing::warn!("保存 MCP 配置失败: {}", e);
    }

    // 5.6 同步按需中枢：新服务器进入空闲受管态
    let all = load_mcp_configs().await;
    state
        .lazy_mcp
        .set_configs(all, state.executor.registry(), &state.mcp_clients)
        .await;

    tracing::info!(
        "MCP 服务器 '{}' 安装成功（按需模式，{} 个工具，验证后已停止）",
        name,
        tool_count
    );

    Ok(serde_json::json!({
        "success": true,
        "server_name": name,
        "tool_count": tool_count,
        "message": format!("MCP 服务器 '{}' 安装成功（按需模式，{} 个工具，调用时启动）", name, tool_count),
    }))
}

/// 解析命令路径：在 PATH 中查找可执行文件的完整路径
///
/// 如果命令已经是绝对路径，直接检查是否存在。
/// 否则使用 `where.exe`（Windows）或 `which`（Unix）搜索 PATH。
pub(crate) async fn resolve_command_path(command: &str) -> Result<String, String> {
    // 如果是绝对路径，直接检查文件是否存在
    let path = std::path::Path::new(command);
    if path.is_absolute() {
        if path.exists() {
            return Ok(command.to_string());
        }
        return Err(format!("路径不存在: {}", command));
    }

    // 检查命令是否包含路径分隔符（如 "./npx"、"bin/npx"）
    if command.contains('/') || (cfg!(target_os = "windows") && command.contains('\\')) {
        let path = std::path::Path::new(command);
        if path.exists() {
            return Ok(path
                .canonicalize()
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy()
                .to_string());
        }
        return Err(format!("路径不存在: {}", command));
    }

    // 使用系统工具搜索 PATH
    #[cfg(target_os = "windows")]
    {
        let mut cmd = tokio::process::Command::new("where.exe");
        cmd.arg(command);
        // R14-FIX-031: Windows 上添加 CREATE_NO_WINDOW 避免弹出CLI窗口
        #[allow(unused_imports)]
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
        let output = cmd
            .output()
            .await
            .map_err(|e| format!("无法执行 where.exe: {}", e))?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            // where.exe 返回多个结果，优先选择 .cmd/.bat/.exe
            // 避免选中无扩展名的 Unix shell 脚本（Windows 上无法直接执行）
            let mut fallback = None;
            for line in stdout.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let lower = line.to_lowercase();
                if lower.ends_with(".cmd") || lower.ends_with(".bat") || lower.ends_with(".exe") {
                    // 确保文件真的存在（where.exe 有时返回非实际文件）
                    if std::path::Path::new(line).exists() {
                        return Ok(line.to_string());
                    }
                }
                if fallback.is_none() {
                    fallback = Some(line.to_string());
                }
            }
            if let Some(path) = fallback {
                return Ok(path);
            }
        }
        // where.exe 没找到，再尝试常见 npm 安装路径
        let home =
            std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\Default".to_string());
        let npm_paths = vec![
            format!("{}\\AppData\\Roaming\\npm\\{}.cmd", home, command),
            format!("{}\\AppData\\Roaming\\npm\\{}.exe", home, command),
            format!("C:\\Program Files\\nodejs\\{}.cmd", command),
            format!("C:\\Program Files\\nodejs\\{}.exe", command),
            format!("C:\\Program Files\\nodejs\\{}.cmd", command),
        ];
        for p in &npm_paths {
            if std::path::Path::new(p).exists() {
                return Ok(p.clone());
            }
        }
        // 尝试 PATHEXT 扩展名
        let pathext =
            std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        for ext in pathext.split(';') {
            let p = format!("{}{}", command, ext.to_lowercase());
            if std::path::Path::new(&p).exists() {
                return Ok(p);
            }
        }
        Err("未在 PATH 中找到命令".to_string())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let output = tokio::process::Command::new("which")
            .arg(command)
            .output()
            .await
            .map_err(|e| format!("无法执行 which: {}", e))?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let first_line = stdout.lines().next().unwrap_or("").trim();
            if !first_line.is_empty() {
                return Ok(first_line.to_string());
            }
        }
        Err("未在 PATH 中找到命令".to_string())
    }
}

/// 重新加载 MCP 服务器
///
/// 停止当前所有 MCP 客户端，清空客户端列表，并取消注册相关工具。
/// 当前版本仅支持动态安装的 MCP 服务器；持久化配置将在后续版本支持。
#[tauri::command]
pub(crate) async fn reload_mcp_servers(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<serde_json::Value, String> {
    // 短暂持锁：drain 所有 client 的 Arc 副本后立即释放全局锁
    let (count, client_arcs) = {
        let mut clients = state.mcp_clients.lock().await;
        let count = clients.len();
        let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = clients.drain(..).collect();
        (count, client_arcs)
    };
    // 全局锁已释放，逐个 lock 获取名称并调用 stop（不阻塞其他 MCP 操作）

    let mut server_names: Vec<String> = Vec::with_capacity(count);
    for client_arc in &client_arcs {
        let client = client_arc.lock().await;
        server_names.push(client.server_name().to_string());
    }

    for client_arc in client_arcs {
        let mut client = client_arc.lock().await;
        if let Err(e) = client.stop().await {
            tracing::warn!("停止 MCP 客户端失败: {}", e);
        }
    }

    // 取消注册所有 MCP 工具
    {
        let registry = state.executor.registry();
        for name in server_names {
            registry.unregister_mcp_tools(&name);
        }
    }

    // 按需 MCP 条目可能正持有被 drain 的客户端：全部重置回空闲态后，
    // 依据持久化配置重建受管表（不拉起进程，等待冷启动）。
    state
        .lazy_mcp
        .deactivate_all(state.executor.registry(), &state.mcp_clients)
        .await;
    let configs = load_mcp_configs().await;
    state
        .lazy_mcp
        .set_configs(configs, state.executor.registry(), &state.mcp_clients)
        .await;

    tracing::info!("已重新加载 MCP 服务器，清理了 {} 个旧客户端", count);

    // 全量清空后重新调和插件包声明的非按需 MCP 连接（用户配置不在本命令管辖内）
    let project_root = get_project_root(&state).await;
    reconcile_plugin_mcp(&state, &project_root).await;

    Ok(serde_json::json!({
        "success": true,
        "reloaded": count,
        "message": format!("已重新加载 MCP 服务器（清理 {} 个旧客户端）", count),
    }))
}

/// 卸载 MCP 服务器
///
/// 按名称查找并停止 MCP 客户端，从客户端列表中移除，并取消注册其工具。
#[tauri::command]
pub(crate) async fn uninstall_mcp_server(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
) -> Result<serde_json::Value, String> {
    // 先 clone 所有 client Arc 副本并释放全局锁，避免持全局锁等待 per-client 锁
    let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
        let clients = state.mcp_clients.lock().await;
        clients.iter().cloned().collect()
    };
    // 全局锁已释放，在锁外逐个 .lock().await 匹配 server_name（不阻塞其他 MCP 操作）

    let mut found_arc: Option<sinocode_tools::mcp::SharedMcpClient> = None;
    for client_arc in &client_arcs {
        let guard = client_arc.lock().await;
        if guard.server_name() == name {
            found_arc = Some(client_arc.clone());
            break;
        }
    }

    if let Some(client_arc) = found_arc {
        // 从全局列表中移除该 client（通过 Arc 指针比较）
        {
            let mut clients = state.mcp_clients.lock().await;
            clients.retain(|c| !std::sync::Arc::ptr_eq(c, &client_arc));
        }
        // 全局锁已释放，单独 lock 调用 stop（不阻塞其他 MCP 操作）
        let mut client = client_arc.lock().await;
        if let Err(e) = client.stop().await {
            tracing::warn!("停止 MCP 客户端 '{}' 失败: {}", name, e);
        }
        let registry = state.executor.registry();
        registry.unregister_mcp_tools(&name);
        // 从持久化配置中删除
        if let Err(e) = remove_mcp_config(&name).await {
            tracing::warn!("删除 MCP 配置失败: {}", e);
        }
        // 同步按需中枢（删除项若处于空闲/活跃态则一并清理）
        let all = load_mcp_configs().await;
        state
            .lazy_mcp
            .set_configs(all, state.executor.registry(), &state.mcp_clients)
            .await;
        tracing::info!("已卸载 MCP 服务器: {}", name);
        Ok(serde_json::json!({
            "success": true,
            "message": format!("已卸载 MCP 服务器 '{}'", name),
        }))
    } else {
        // 没有存活客户端：可能处于按需空闲态。若持久化配置仍在则删除并同步中枢。
        let still_exists = load_mcp_configs().await.iter().any(|c| c.name == name);
        if still_exists {
            if let Err(e) = remove_mcp_config(&name).await {
                tracing::warn!("删除 MCP 配置失败: {}", e);
            }
            let all = load_mcp_configs().await;
            state
                .lazy_mcp
                .set_configs(all, state.executor.registry(), &state.mcp_clients)
                .await;
            tracing::info!("已卸载（按需空闲态）MCP 服务器: {}", name);
            Ok(serde_json::json!({
                "success": true,
                "message": format!("已卸载 MCP 服务器 '{}'", name),
            }))
        } else {
            Err(format!("未找到 MCP 服务器 '{}'", name))
        }
    }
}

/// 启用/停用已持久化的 MCP 服务器（保留配置，按需模式）
///
/// - 启用：一次性拉起做 start + list_tools 连通性验证并预热磁盘 schema 缓存，
///   随后**立即停止**——不常驻连接；模型首次调用其 mcp__ 工具时冷启动，
///   空闲超时自动停用。auto_connect=true 持久化。
/// - 停用：若正在运行（冷启动活跃期）立即停止并注销，从按需中枢移除，
///   持久化 auto_connect=false，工具不再进入模型清单。
///
/// 启用时若启动/握手失败，返回错误且不翻转持久化标志（保持停用态，避免
/// 写入一个「标记启用但永远连不上」的配置）。
#[tauri::command]
pub(crate) async fn set_mcp_enabled(
    state: tauri::State<'_, Arc<AppState>>,
    name: String,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    let mut configs = load_mcp_configs().await;
    let idx = configs
        .iter()
        .position(|c| c.name == name)
        .ok_or_else(|| format!("未找到已持久化的 MCP 服务器 '{}'", name))?;

    if enabled {
        // 已在按需中枢（可能正运行也可能空闲）：仅持久化标志，不重复验证。
        let already_enabled = {
            let key = sinocode_tools::types::sanitize_tool_name(&name);
            state.lazy_mcp.contains(&key).await
        };

        if !already_enabled {
            // 一次性连通性验证 + schema 预热，验证完立即停止（非常驻）。
            let config = configs[idx].clone();
            let mut client = McpClient::new(config.clone());
            client.set_server_name(name.clone());
            match tokio::time::timeout(std::time::Duration::from_secs(30), client.start()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let extra = mcp_failure_extra(&mut client).await;
                    let _ = client.stop().await;
                    return Err(format!("MCP 服务器 '{name}' 启动失败: {e}{extra}"));
                }
                Err(_) => {
                    let extra = mcp_failure_extra(&mut client).await;
                    let _ = client.stop().await;
                    return Err(format!(
                        "MCP 服务器 '{name}' 启动超时（30 秒内未完成握手）{extra}"
                    ));
                }
            }
            let tools =
                match tokio::time::timeout(std::time::Duration::from_secs(30), client.list_tools())
                    .await
                {
                    Ok(Ok(tools)) => tools,
                    Ok(Err(e)) => {
                        let extra = mcp_failure_extra(&mut client).await;
                        let _ = client.stop().await;
                        return Err(format!("MCP 服务器 '{name}' list_tools 失败: {e}{extra}"));
                    }
                    Err(_) => {
                        let extra = mcp_failure_extra(&mut client).await;
                        let _ = client.stop().await;
                        return Err(format!(
                            "MCP 服务器 '{name}' list_tools 超时（30 秒）{extra}"
                        ));
                    }
                };
            let tool_count = tools.len();
            let mut cache = sinocode_tools::mcp::McpSchemaCache::load();
            cache.set(&name, tools);
            cache.save();
            // 预热完成立即停止：按需模式不保持连接
            let _ = client.stop().await;
            tracing::info!(
                "MCP 服务器 '{}' 启用验证成功（{} 个工具），已预热缓存并停止（等待首次调用冷启动）",
                name,
                tool_count
            );
        }

        configs[idx].auto_connect = true;
        save_mcp_configs(&configs).await?;
        let all = load_mcp_configs().await;
        state
            .lazy_mcp
            .set_configs(all, state.executor.registry(), &state.mcp_clients)
            .await;
        Ok(serde_json::json!({
            "success": true,
            "message": format!("MCP 服务器 '{}' 已启用（按需模式：调用时启动，空闲自动停用）", name),
        }))
    } else {
        // 经按需中枢统一停用：若冷启动处于运行态则停止子进程并注销工具
        state
            .lazy_mcp
            .deactivate(&name, state.executor.registry(), &state.mcp_clients)
            .await;

        configs[idx].auto_connect = false;
        save_mcp_configs(&configs).await?;
        let all = load_mcp_configs().await;
        state
            .lazy_mcp
            .set_configs(all, state.executor.registry(), &state.mcp_clients)
            .await;
        tracing::info!(
            "MCP 服务器 '{}' 已停用（配置保留，工具不再进入提示词）",
            name
        );
        Ok(serde_json::json!({
            "success": true,
            "message": format!("MCP 服务器 '{}' 已停用（配置保留）", name),
        }))
    }
}
