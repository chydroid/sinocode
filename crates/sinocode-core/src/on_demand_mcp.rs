// =============================================================================
// SinoCode Core - 插件 MCP 按需连接中枢（会话级）
// =============================================================================
// 插件在 mcp/servers.json 中声明 "x-sinocode-on-demand": true 后，其 MCP 工具
// 不会在宿主启动时连接/注册（零工具 schema、零连接）；仅当该插件包内的技能
// 被实际加载（模型 read_file skill://... 成功）时，才懒连接对应服务器。
//
// Hub 为会话级共享对象：同一会话的多次 AgentLoop 运行共享连接（只 initialize
// 一次）；会话切换/结束时由宿主调用 deactivate_all 注销工具并断开。
// =============================================================================

use sinocode_plugins::compat::PluginCompatLayer;
use sinocode_plugins::skill_package_of;
use sinocode_tools::mcp::{
    McpClient, McpTool, McpTransportConfig, SharedMcpClient, SharedMcpClients,
};
use sinocode_tools::ToolRegistry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};

/// 单次技能加载触发的激活结果（供调用方向工具结果追加中性提示）
#[derive(Debug, Default, Clone)]
pub struct ActivationReport {
    /// 本次新连接成功的 (服务器名, 工具数)
    pub connected: Vec<(String, usize)>,
    /// 连接失败的服务器名（错误信息不回传给模型，避免泄露 URL/密钥细节）
    pub failed: Vec<String>,
    /// 技能命中的插件包名
    pub package: Option<String>,
}

/// 按需 MCP 连接中枢
pub struct OnDemandMcpHub {
    /// 包名 → 该包声明的 (服务器名, 传输配置)
    table: RwLock<HashMap<String, Vec<(String, McpTransportConfig)>>>,
    /// 本会话已成功连接的服务器名（同会话只连一次）
    activated: Mutex<HashSet<String>>,
    /// 连接的所有权持有者（stop 时使用）
    clients: Mutex<Vec<SharedMcpClient>>,
    /// 已注册、等待 AgentLoop 拾取进 self.tools 的 (服务器名, 工具)
    pending_defs: Mutex<Vec<(String, Vec<McpTool>)>>,
    /// 串行化激活过程，防止并发加载同一技能导致重复 initialize
    connect_lock: Mutex<()>,
}

impl OnDemandMcpHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            table: RwLock::new(HashMap::new()),
            activated: Mutex::new(HashSet::new()),
            clients: Mutex::new(Vec::new()),
            pending_defs: Mutex::new(Vec::new()),
            connect_lock: Mutex::new(()),
        })
    }

    /// 更新按需服务器表（插件安装/启停/卸载后由宿主调和调用）。
    ///
    /// 已激活的连接不会因表更新而中断；表中消失的服务器由宿主显式
    /// 调用 deactivate_server 清理。
    pub async fn set_table(&self, table: HashMap<String, Vec<(String, McpTransportConfig)>>) {
        *self.table.write().await = table;
    }

    /// 技能加载成功后的懒连接入口。
    ///
    /// - 技能路径不属于任何插件包 / 包未声明按需服务器 / 已连接：返回空报告。
    /// - 连接失败不返回 Err：按规格降级，调用方向工具结果追加中性提示即可。
    pub async fn note_skill_loaded(
        &self,
        skill_path: &str,
        registry: &ToolRegistry,
    ) -> ActivationReport {
        let mut report = ActivationReport::default();
        let Some(package) = skill_package_of(Path::new(skill_path)) else {
            return report;
        };
        report.package = Some(package.clone());

        let targets: Vec<(String, McpTransportConfig)> = {
            let table = self.table.read().await;
            match table.get(&package) {
                Some(t) => t.clone(),
                None => return report,
            }
        };

        let _guard = self.connect_lock.lock().await;
        for (server_name, transport) in targets {
            {
                let activated = self.activated.lock().await;
                if activated.contains(&server_name) {
                    debug!("按需 MCP 服务器 {} 本会话已连接，跳过", server_name);
                    continue;
                }
            }
            match self
                .connect_and_register(&server_name, &transport, registry)
                .await
            {
                Ok(tools) => {
                    self.activated.lock().await.insert(server_name.clone());
                    report.connected.push((server_name, tools));
                }
                Err(e) => {
                    // 错误仅写日志，不把 URL/密钥细节回灌给模型
                    warn!("按需 MCP 服务器 {} 连接失败: {}", server_name, e);
                    report.failed.push(server_name);
                }
            }
        }
        report
    }

    async fn connect_and_register(
        &self,
        server_name: &str,
        transport: &McpTransportConfig,
        registry: &ToolRegistry,
    ) -> Result<usize, String> {
        // 插件目录中的地址由用户在设置中显式填写/安装，视为可信目标
        // （本机自建 OpenViking 默认即 127.0.0.1:1933）。
        let mut client = McpClient::from_transport_config_trusted(transport)
            .map_err(|e| format!("创建客户端失败: {}", sanitize_err(&e.to_string())))?;
        client.set_server_name(server_name.to_string());

        match tokio::time::timeout(Duration::from_secs(30), client.start()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(sanitize_err(&e.to_string())),
            Err(_) => return Err("连接超时（30s）".to_string()),
        }

        let tools = match tokio::time::timeout(Duration::from_secs(30), client.list_tools()).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                let _ = client.stop().await;
                return Err(sanitize_err(&e.to_string()));
            }
            Err(_) => {
                let _ = client.stop().await;
                return Err("获取工具列表超时（30s）".to_string());
            }
        };
        let count = tools.len();

        registry.register_mcp_tools(tools.clone(), server_name);
        self.pending_defs
            .lock()
            .await
            .push((server_name.to_string(), tools));
        self.clients
            .lock()
            .await
            .push(Arc::new(tokio::sync::Mutex::new(client)));

        info!(
            "按需 MCP 服务器 {} 已懒连接（{} 个工具）",
            server_name, count
        );
        Ok(count)
    }

    /// AgentLoop 取出待加入模型工具清单的定义（取出即清空）
    pub async fn take_pending_defs(&self) -> Vec<(String, Vec<McpTool>)> {
        std::mem::take(&mut *self.pending_defs.lock().await)
    }

    /// 注销并断开指定服务器（插件卸载/禁用调和时用）
    pub async fn deactivate_server(&self, server_name: &str, registry: &ToolRegistry) {
        registry.unregister_mcp_tools(server_name);
        let mut clients = self.clients.lock().await;
        let mut remaining = Vec::with_capacity(clients.len());
        for client_arc in clients.drain(..) {
            let name = {
                let client = client_arc.lock().await;
                client.server_name().to_string()
            };
            if name == server_name {
                let mut client = client_arc.lock().await;
                if let Err(e) = client.stop().await {
                    warn!("停止按需 MCP 服务器 {} 失败: {}", server_name, e);
                }
            } else {
                remaining.push(client_arc);
            }
        }
        *clients = remaining;
        self.activated.lock().await.remove(server_name);
        let mut pending = self.pending_defs.lock().await;
        pending.retain(|(name, _)| name != server_name);
    }

    /// 会话结束/切换：注销并断开全部按需连接
    pub async fn deactivate_all(&self, registry: &ToolRegistry) {
        let server_names: Vec<String> = {
            let clients = self.clients.lock().await;
            let mut names = Vec::with_capacity(clients.len());
            for client_arc in clients.iter() {
                let client = client_arc.lock().await;
                names.push(client.server_name().to_string());
            }
            names
        };
        for name in &server_names {
            registry.unregister_mcp_tools(name);
        }
        let clients = std::mem::take(&mut *self.clients.lock().await);
        for client_arc in clients {
            let mut client = client_arc.lock().await;
            if let Err(e) = client.stop().await {
                warn!("停止按需 MCP 客户端失败: {}", e);
            }
        }
        self.activated.lock().await.clear();
        self.pending_defs.lock().await.clear();
        if !server_names.is_empty() {
            info!(
                "会话结束，已注销 {} 个按需 MCP 连接: {:?}",
                server_names.len(),
                server_names
            );
        }
    }

    /// 当前已激活服务器数（测试/诊断用）
    pub async fn active_count(&self) -> usize {
        self.activated.lock().await.len()
    }

    /// 当前已激活服务器名快照（测试用）
    pub async fn active_names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.activated.lock().await.iter().cloned().collect();
        v.sort();
        v
    }
}

/// 从错误文本中剥离可能出现的 Bearer 头/密钥
fn sanitize_err(msg: &str) -> String {
    let mut out = msg.to_string();
    if let Some(idx) = out.to_lowercase().find("bearer ") {
        let tail = &out[idx + 7..];
        let end = tail
            .find(|c: char| c == '"' || c == '\'' || c == ',' || c == '}' || c.is_whitespace())
            .unwrap_or(tail.len());
        out.replace_range(idx + 7..idx + 7 + end, "***");
    }
    out
}

// =============================================================================
// 宿主级调和（GUI / CLI / server 共用）
// =============================================================================

/// 扫描已安装（且未禁用）插件包的 MCP 声明，区分按需/非按需。
///
/// - 返回值 1：非按需声明的「期望连接」服务器（用户同名配置优先，已剔除）；
/// - 返回值 2：按需表（包名 → 服务器），同样剔除用户同名项。
///
/// 损坏的单个声明只 warn 跳过，不影响其他插件。
pub async fn scan_plugin_transports(
    project_root: &Path,
    user_names: &HashSet<String>,
) -> (
    HashMap<String, McpTransportConfig>,
    HashMap<String, Vec<(String, McpTransportConfig)>>,
) {
    let layer = PluginCompatLayer::new(PathBuf::from(project_root));
    let decls = match layer.load_plugin_mcp_declarations().await {
        Ok(d) => d,
        Err(e) => {
            warn!("扫描插件 MCP 声明失败: {}", e);
            return (HashMap::new(), HashMap::new());
        }
    };

    let mut desired: HashMap<String, McpTransportConfig> = HashMap::new();
    let mut on_demand: HashMap<String, Vec<(String, McpTransportConfig)>> = HashMap::new();

    for decl in decls {
        let servers = decl.servers.into_iter().filter(|(name, _)| {
            if user_names.contains(name) {
                debug!("插件 MCP 服务器 {} 与用户配置同名，用户配置优先", name);
                false
            } else {
                true
            }
        });
        if decl.on_demand {
            let list: Vec<(String, McpTransportConfig)> = servers.collect();
            if !list.is_empty() {
                on_demand.insert(decl.pkg, list);
            }
        } else {
            for (name, transport) in servers {
                desired.entry(name).or_insert(transport);
            }
        }
    }
    (desired, on_demand)
}

/// 连接一个可信（插件包内置声明）MCP 传输并注册工具。
async fn connect_plugin_client(
    name: &str,
    transport: &McpTransportConfig,
    registry: &ToolRegistry,
    clients: &SharedMcpClients,
) -> Result<usize, String> {
    let mut client = McpClient::from_transport_config_trusted(transport)
        .map_err(|e| format!("创建 MCP 客户端失败: {}", e))?;
    client.set_server_name(name.to_string());
    match tokio::time::timeout(Duration::from_secs(30), client.start()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(format!("启动失败: {}", e)),
        Err(_) => return Err("启动超时（30s）".to_string()),
    }
    let tools = match tokio::time::timeout(Duration::from_secs(30), client.list_tools()).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => {
            let _ = client.stop().await;
            return Err(format!("获取工具列表失败: {}", e));
        }
        Err(_) => {
            let _ = client.stop().await;
            return Err("获取工具列表超时（30s）".to_string());
        }
    };
    let count = tools.len();
    registry.register_mcp_tools(tools, name);
    clients.lock().await.push(Arc::new(Mutex::new(client)));
    Ok(count)
}

/// 当前共享客户端列表中的服务器名快照
async fn connected_names(clients: &SharedMcpClients) -> HashSet<String> {
    let arcs: Vec<SharedMcpClient> = clients.lock().await.iter().cloned().collect();
    let mut names = HashSet::new();
    for arc in arcs {
        names.insert(arc.lock().await.server_name().to_string());
    }
    names
}

/// 停止并移除指定名称的客户端，注销其工具
async fn remove_plugin_client(name: &str, registry: &ToolRegistry, clients: &SharedMcpClients) {
    // 快路径：try_lock 定位（避免阻塞在正在执行的长工具调用上）
    let fast_target: Option<SharedMcpClient> = {
        let guard = clients.lock().await;
        guard
            .iter()
            .find(|c| {
                c.try_lock()
                    .map(|c| c.server_name() == name)
                    .unwrap_or(false)
            })
            .cloned()
    };
    // 慢路径兜底：目标客户端可能正忙于工具调用（try_lock 失败），
    // 逐个 await 锁定比对，确保被卸载插件的连接不会残留在共享列表里。
    let target = if let Some(arc) = fast_target {
        Some(arc)
    } else {
        let snapshot: Vec<SharedMcpClient> = clients.lock().await.iter().cloned().collect();
        let mut found = None;
        for arc in snapshot {
            if arc.lock().await.server_name() == name {
                found = Some(arc);
                break;
            }
        }
        found
    };
    if let Some(arc) = target {
        // 先从共享列表摘除（杜绝新调用方拿到），再等待在途工具结束并 stop
        {
            let mut guard = clients.lock().await;
            guard.retain(|c| !Arc::ptr_eq(c, &arc));
        }
        let mut client = arc.lock().await;
        if let Err(e) = client.stop().await {
            warn!("停止插件 MCP 服务器 {} 失败: {}", name, e);
        }
    }
    registry.unregister_mcp_tools(name);
}

/// 调和插件包声明的 MCP 服务器（GUI/CLI/server 共用入口）：
///
/// - 非按需：自动连接新增项；断开已卸载/禁用/被用户同名覆盖的连接；
/// - 按需：仅返回表，由宿主写入会话 [`OnDemandMcpHub`]。
///
/// 用户在 MCP 配置中显式声明的同名服务器永远优先：既不自动连接，
/// 也不会被本函数断开。连接失败只 warn 不阻断。
pub async fn reconcile_plugin_transports(
    project_root: &Path,
    user_names: &HashSet<String>,
    registry: &ToolRegistry,
    clients: &SharedMcpClients,
) -> HashMap<String, Vec<(String, McpTransportConfig)>> {
    let (desired, on_demand) = scan_plugin_transports(project_root, user_names).await;
    reconcile_desired(desired, on_demand, user_names, registry, clients).await
}

/// 调和的纯数据驱动内核（输入扫描结果，便于单测四状态迁移）
pub(crate) async fn reconcile_desired(
    desired: HashMap<String, McpTransportConfig>,
    on_demand: HashMap<String, Vec<(String, McpTransportConfig)>>,
    user_names: &HashSet<String>,
    registry: &ToolRegistry,
    clients: &SharedMcpClients,
) -> HashMap<String, Vec<(String, McpTransportConfig)>> {
    let current = connected_names(clients).await;

    for (name, transport) in &desired {
        if current.contains(name) {
            continue;
        }
        match connect_plugin_client(name, transport, registry, clients).await {
            Ok(n) => info!("插件 MCP 服务器 {} 已自动连接（{} 个工具）", name, n),
            Err(e) => warn!("插件 MCP 服务器 {} 自动连接失败: {}", name, e),
        }
    }

    for name in &current {
        if desired.contains_key(name) || user_names.contains(name) {
            continue;
        }
        info!("插件 MCP 服务器 {} 已不再声明，断开并注销", name);
        remove_plugin_client(name, registry, clients).await;
    }

    on_demand
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 最小 streamable-HTTP MCP mock：纯 JSON 响应，统计 initialize 次数。
    fn spawn_mock_mcp() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = format!("http://{}/mcp", listener.local_addr().unwrap());
        let init_count = Arc::new(AtomicUsize::new(0));
        let count = init_count.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                // 每条连接串行处理若干请求
                loop {
                    let mut header_buf = Vec::new();
                    let mut byte = [0u8; 1];
                    let mut header_end = None;
                    while header_end.is_none() {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            break;
                        }
                        header_buf.push(byte[0]);
                        if header_buf.len() >= 4
                            && &header_buf[header_buf.len() - 4..] == b"\r\n\r\n"
                        {
                            header_end = Some(header_buf.len());
                        }
                        if header_buf.len() > 64 * 1024 {
                            break;
                        }
                    }
                    if header_end.is_none() {
                        break;
                    }
                    let headers = String::from_utf8_lossy(&header_buf).to_string();
                    let content_length: usize = headers
                        .lines()
                        .find_map(|line| {
                            let line = line.trim();
                            line.to_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    let mut body = vec![0u8; content_length];
                    if !body.is_empty() && stream.read_exact(&mut body).is_err() {
                        break;
                    }
                    let req: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let id = req.get("id").cloned().unwrap_or(serde_json::Value::Null);

                    let (status, payload) = if id.is_null() {
                        // 通知（notifications/initialized）→ 202 空体
                        ("202 Accepted", String::new())
                    } else if method == "initialize" {
                        count.fetch_add(1, Ordering::SeqCst);
                        (
                            "200 OK",
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2024-11-05",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "mock-ov", "version": "1.0" }
                                }
                            })
                            .to_string(),
                        )
                    } else if method == "tools/list" {
                        (
                            "200 OK",
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "tools": [
                                        {
                                            "name": "search",
                                            "description": "mock search",
                                            "inputSchema": {"type":"object","properties":{}}
                                        }
                                    ]
                                }
                            })
                            .to_string(),
                        )
                    } else {
                        (
                            "200 OK",
                            serde_json::json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string(),
                        )
                    };
                    let response = format!(
                        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                        status,
                        payload.len(),
                        payload
                    );
                    if stream.write_all(response.as_bytes()).is_err() {
                        break;
                    }
                }
            }
        });
        (addr, init_count)
    }

    fn http_transport(url: &str, key: Option<&str>) -> McpTransportConfig {
        let mut headers = HashMap::new();
        if let Some(k) = key {
            headers.insert("Authorization".to_string(), format!("Bearer {}", k));
        }
        McpTransportConfig::Http {
            url: url.to_string(),
            headers,
        }
    }

    #[tokio::test]
    async fn activate_skill_connects_once_and_registers() {
        let (url, init_count) = spawn_mock_mcp();
        let hub = OnDemandMcpHub::new();
        let registry = ToolRegistry::new();
        let mut table = HashMap::new();
        table.insert(
            "openviking".to_string(),
            vec![("openviking".to_string(), http_transport(&url, None))],
        );
        hub.set_table(table).await;

        let skill = if cfg!(windows) {
            r"C:\Users\u\.sinocode\plugins\openviking\skills\openviking-memory\SKILL.md"
        } else {
            "/home/u/.sinocode/plugins/openviking/skills/openviking-memory/SKILL.md"
        };

        // 第一次加载技能：真实连接 + initialize 恰好一次
        let report = hub.note_skill_loaded(skill, &registry).await;
        assert_eq!(report.package.as_deref(), Some("openviking"));
        assert_eq!(report.connected.len(), 1);
        assert!(report.failed.is_empty());
        assert_eq!(hub.active_count().await, 1);
        assert_eq!(init_count.load(Ordering::SeqCst), 1);

        // 工具已注册进 registry
        let names = registry.names();
        assert!(
            names.iter().any(|n| n.contains("search")),
            "registry: {:?}",
            names
        );

        // 定义待拾取
        let pending = hub.take_pending_defs().await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1.len(), 1);
        assert!(hub.take_pending_defs().await.is_empty());

        // 同会话再次加载同一技能：不再 initialize
        let report2 = hub.note_skill_loaded(skill, &registry).await;
        assert!(report2.connected.is_empty());
        assert_eq!(init_count.load(Ordering::SeqCst), 1);

        // 非插件技能：无动作
        let global = if cfg!(windows) {
            r"C:\Users\u\.sinocode\skills\global\SKILL.md"
        } else {
            "/home/u/.sinocode/skills/global/SKILL.md"
        };
        let report3 = hub.note_skill_loaded(global, &registry).await;
        assert!(report3.package.is_none());
        assert_eq!(init_count.load(Ordering::SeqCst), 1);

        // 会话结束：注销工具
        hub.deactivate_all(&registry).await;
        assert_eq!(hub.active_count().await, 0);
        let names = registry.names();
        assert!(!names.iter().any(|n| n.contains("search")));
    }

    #[tokio::test]
    async fn unreachable_server_degrades_without_blocking() {
        // 保留端口后立刻关闭 → 连接必然失败
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/mcp",
            listener.local_addr().unwrap().port()
        );
        drop(listener);

        let hub = OnDemandMcpHub::new();
        let registry = ToolRegistry::new();
        let mut table = HashMap::new();
        table.insert(
            "openviking".to_string(),
            vec![(
                "openviking".to_string(),
                http_transport(&url, Some("secret-key")),
            )],
        );
        hub.set_table(table).await;

        let report = hub
            .note_skill_loaded(
                "/home/u/.sinocode/plugins/openviking/skills/ov/SKILL.md",
                &registry,
            )
            .await;
        // 失败被报告但不抛出、不激活
        assert_eq!(report.failed, vec!["openviking".to_string()]);
        assert_eq!(hub.active_count().await, 0);
        assert!(!report
            .connected
            .iter()
            .any(|(n, _)| n.contains("secret-key")));

        // 后续技能加载允许重试（失败不 latch）
        let _ = hub
            .note_skill_loaded(
                "/home/u/.sinocode/plugins/openviking/skills/ov/SKILL.md",
                &registry,
            )
            .await;
        assert_eq!(hub.active_count().await, 0);

        // 清理不 panic
        hub.deactivate_all(&registry).await;
    }

    #[test]
    fn sanitize_strips_bearer() {
        let s = sanitize_err("boom Authorization: Bearer abc123\", x");
        assert!(!s.contains("abc123"));
        assert!(s.contains("***"));
    }

    #[tokio::test]
    async fn reconcile_four_state_transitions_and_user_priority() {
        let (url, init_count) = spawn_mock_mcp();
        let registry = ToolRegistry::new();
        let clients: SharedMcpClients = Arc::new(Mutex::new(Vec::new()));
        let no_users: HashSet<String> = HashSet::new();

        // ① 新增：期望集出现 p1 → 建立连接、注册工具；按需表原样透传
        let mut desired = HashMap::new();
        desired.insert("p1".to_string(), http_transport(&url, None));
        let mut on_demand = HashMap::new();
        on_demand.insert(
            "ov".to_string(),
            vec![("ov".to_string(), http_transport(&url, None))],
        );
        let table =
            reconcile_desired(desired.clone(), on_demand, &no_users, &registry, &clients).await;
        assert_eq!(table.len(), 1);
        assert_eq!(init_count.load(Ordering::SeqCst), 1);
        let names = connected_names(&clients).await;
        assert!(names.contains("p1"));
        assert!(registry.names().iter().any(|n| n.contains("search")));

        // ② 保持：期望集不变再次调和 → 不产生第二次 initialize
        let _ = reconcile_desired(
            desired.clone(),
            HashMap::new(),
            &no_users,
            &registry,
            &clients,
        )
        .await;
        assert_eq!(init_count.load(Ordering::SeqCst), 1);

        // ③ 用户同名优先：手工放入"用户配置"连接 user-p1（同一 mock），
        //    随后插件期望集清空：p1 作为已消失项断开，用户连接不得被动
        let mut user_client =
            McpClient::from_transport_config_trusted(&http_transport(&url, None)).unwrap();
        user_client.set_server_name("user-p1".to_string());
        user_client.start().await.unwrap();
        clients.lock().await.push(Arc::new(Mutex::new(user_client)));

        let mut user_names = HashSet::new();
        user_names.insert("user-p1".to_string());
        let _ = reconcile_desired(
            HashMap::new(),
            HashMap::new(),
            &user_names,
            &registry,
            &clients,
        )
        .await;
        let names = connected_names(&clients).await;
        assert!(
            !names.contains("p1"),
            "声明消失的插件连接应断开: {:?}",
            names
        );
        assert!(
            names.contains("user-p1"),
            "用户同名连接不得被调和断开: {:?}",
            names
        );
        // p1 的工具已注销（registry 中无任何残留 MCP 工具）
        assert!(
            !registry.names().iter().any(|n| n.contains("search")),
            "残留工具: {:?}",
            registry.names()
        );

        // 清理
        for arc in clients.lock().await.iter() {
            let _ = arc.lock().await.stop().await;
        }
    }
}
