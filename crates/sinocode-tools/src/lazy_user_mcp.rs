// =============================================================================
// SinoCode Tools - 用户 MCP 按需连接中枢（应用级）
// =============================================================================
// 用户在「设置 → MCP」中配置并启用的 stdio MCP 服务器，启用后并不在应用启动
// 时拉起进程：工具 schema 通过磁盘缓存（McpSchemaCache）直接暴露给模型，
// 模型首次调用 `mcp__{server}__{tool}` 时才冷启动对应服务器；
// 服务器空闲超过 idle_timeout（默认 300 秒）后由回收任务自动停止并注销工具，
// 下次调用再次冷启动。与插件 OnDemandMcpHub（技能触发、会话级）互补：
// 本 Hub 的触发源是工具调用本身，生命周期跟随应用而非会话。
// =============================================================================

use crate::mcp::{
    McpClient, McpSchemaCache, McpServerConfig, McpTool, SharedMcpClient, SharedMcpClients,
};
use crate::registry::ToolRegistry;
use crate::types::sanitize_tool_name;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};

/// 单个按需服务器的运行状态
enum LazyState {
    /// 未连接（子进程不存在）
    Idle,
    /// 已冷启动，持有存活客户端（同时也在宿主共享 clients 列表中）
    Active { client: SharedMcpClient },
}

/// 单个用户 MCP 服务器的按需条目
struct LazyEntry {
    /// 服务器原始名（缓存以原始名为 key，如 "Tavily Search"）
    raw_name: String,
    /// 启动配置
    config: McpServerConfig,
    /// 状态锁：串行化冷启动/回收，防止并发首次调用重复 initialize
    state: Mutex<LazyState>,
    /// 最近一次工具调用时间（回收判定依据）
    last_used: Mutex<Option<Instant>>,
}

impl LazyEntry {
    fn new(config: McpServerConfig) -> Arc<Self> {
        Arc::new(Self {
            raw_name: config.name.clone(),
            config,
            state: Mutex::new(LazyState::Idle),
            last_used: Mutex::new(None),
        })
    }
}

/// 按需服务器的对外状态（设置面板/诊断用）
#[derive(Debug, Clone)]
pub struct LazyMcpStatus {
    /// 服务器原始名
    pub name: String,
    /// 规范化名（mcp__ 前缀中使用的名字）
    pub sanitized_name: String,
    /// 当前是否已冷启动（true=运行中，false=空闲停用）
    pub active: bool,
}

/// 用户 MCP 按需连接中枢
pub struct LazyUserMcpHub {
    /// key = 规范化服务器名（与 mcp__{name}__ 前缀一致）
    entries: RwLock<HashMap<String, Arc<LazyEntry>>>,
    /// 空闲多久后自动停用
    idle_timeout: Duration,
}

impl LazyUserMcpHub {
    /// 创建中枢。
    ///
    /// `idle_timeout` 建议 60s..=3600s；传 0 表示禁用自动回收（仅手动停用）。
    pub fn new(idle_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            entries: RwLock::new(HashMap::new()),
            idle_timeout,
        })
    }

    /// 空闲超时
    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }

    /// 以「已启用（auto_connect=true）」配置集合全量替换条目表。
    ///
    /// - 新增项：进入空闲态，不拉起进程（等待首次工具调用冷启动）；
    /// - 保留项：沿用现有连接与计时（配置变更以规范化名匹配）；
    /// - 消失项（停用/删除/改名）：若正运行则停止子进程并注销工具。
    pub async fn set_configs(
        &self,
        enabled_configs: Vec<McpServerConfig>,
        registry: &ToolRegistry,
        clients: &SharedMcpClients,
    ) {
        let removed: Vec<Arc<LazyEntry>> = {
            let mut entries = self.entries.write().await;
            let wanted: HashMap<String, McpServerConfig> = enabled_configs
                .into_iter()
                .filter(|c| c.auto_connect)
                .map(|c| (sanitize_tool_name(&c.name), c))
                .collect();

            // 消失项摘除
            let old_keys: Vec<String> = entries.keys().cloned().collect();
            let mut removed = Vec::new();
            for key in old_keys {
                if !wanted.contains_key(&key) {
                    if let Some(entry) = entries.remove(&key) {
                        removed.push(entry);
                    }
                }
            }
            // 新增项插入（已存在的保留状态，不覆盖）
            for (key, config) in wanted {
                entries.entry(key).or_insert_with(|| LazyEntry::new(config));
            }
            removed
        };

        for entry in removed {
            self.stop_entry(&entry, registry, clients).await;
        }
    }

    /// 规范化服务器名是否为受管的按需服务器（启用态）
    pub async fn contains(&self, sanitized_name: &str) -> bool {
        self.entries.read().await.contains_key(sanitized_name)
    }

    /// 当前全部按需服务器状态快照（设置面板用）
    pub async fn statuses(&self) -> Vec<LazyMcpStatus> {
        let entries = self.entries.read().await;
        let mut out = Vec::with_capacity(entries.len());
        for (key, entry) in entries.iter() {
            let active = matches!(*entry.state.lock().await, LazyState::Active { .. });
            out.push(LazyMcpStatus {
                name: entry.raw_name.clone(),
                sanitized_name: key.clone(),
                active,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// 为 AgentLoop 构建工具清单提供快照：
    /// 返回 (原始名, 规范化名, 缓存工具定义)；无磁盘缓存的服务器不返回
    /// （冷启动预热成功后下一轮对话生效）。
    pub async fn cached_tools_snapshot(
        &self,
        cache: &McpSchemaCache,
    ) -> Vec<(String, String, Vec<McpTool>)> {
        let entries = self.entries.read().await;
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries.values() {
            if let Some(tools) = cache.get(&entry.raw_name) {
                if !tools.is_empty() {
                    out.push((
                        entry.raw_name.clone(),
                        sanitize_tool_name(&entry.raw_name),
                        tools,
                    ));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// 确保按需服务器处于运行态（模型首次调用 mcp__ 工具时由执行器调用）。
    ///
    /// 成功后客户端已：① start + list_tools 握手；② 工具注册进 registry；
    /// ③ 推入宿主共享 clients 列表（后续调用走标准分发路径）；
    /// ④ 工具 schema 刷入磁盘缓存。冷启动失败返回 Err（不 latch，允许重试）。
    pub async fn ensure_active(
        &self,
        sanitized_name: &str,
        registry: &ToolRegistry,
        clients: &SharedMcpClients,
    ) -> Result<(), String> {
        let entry = {
            let entries = self.entries.read().await;
            entries
                .get(sanitized_name)
                .cloned()
                .ok_or_else(|| format!("非按需 MCP 服务器: {}", sanitized_name))?
        };

        // 状态锁串行化：并发首次调用只有一个执行冷启动
        let mut state = entry.state.lock().await;
        if let LazyState::Active { .. } = &*state {
            *entry.last_used.lock().await = Some(Instant::now());
            debug!("按需 MCP '{}' 已运行，刷新最近使用时间", entry.raw_name);
            return Ok(());
        }

        info!("按需 MCP '{}' 冷启动中…", entry.raw_name);
        let mut client = McpClient::new(entry.config.clone());
        client.set_server_name(entry.raw_name.clone());

        match tokio::time::timeout(Duration::from_secs(30), client.start()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                // stop 前取子进程/stderr 诊断（包名 404、命令未安装等真实原因）
                let hint = client.start_failure_hint().await;
                let _ = client.stop().await;
                return Err(sanitize_err(&if hint.trim().is_empty() {
                    e.to_string()
                } else {
                    format!("{e}\n{hint}")
                }));
            }
            Err(_) => {
                let hint = client.start_failure_hint().await;
                let _ = client.stop().await;
                return Err(sanitize_err(&if hint.trim().is_empty() {
                    "启动超时（30 秒内未完成握手）".to_string()
                } else {
                    format!("启动超时（30 秒内未完成握手）\n{hint}")
                }));
            }
        }

        let tools = match tokio::time::timeout(Duration::from_secs(30), client.list_tools()).await {
            Ok(Ok(t)) => t,
            Ok(Err(e)) => {
                let hint = client.start_failure_hint().await;
                let _ = client.stop().await;
                return Err(sanitize_err(&if hint.trim().is_empty() {
                    e.to_string()
                } else {
                    format!("{e}\n{hint}")
                }));
            }
            Err(_) => {
                let hint = client.start_failure_hint().await;
                let _ = client.stop().await;
                return Err(sanitize_err(&if hint.trim().is_empty() {
                    "获取工具列表超时（30 秒）".to_string()
                } else {
                    format!("获取工具列表超时（30 秒）\n{hint}")
                }));
            }
        };
        let tool_count = tools.len();

        // 刷新磁盘 schema 缓存（best-effort，失败不影响本次调用）
        // B-6 修复：冷启动成功后必须按当前配置指纹写入——`set()` 不带指纹，
        // 下次 `get_with_fingerprint` 校验必然 miss，缓存形同虚设、每次冷启动重写盘。
        let fingerprint = McpSchemaCache::fingerprint_config(
            &entry.config.command,
            &entry.config.args,
            &entry.config.env,
        );
        let mut cache = McpSchemaCache::load();
        cache.set_with_fingerprint(&entry.raw_name, tools.clone(), fingerprint);
        cache.save();

        // 注册工具（先清旧的，避免 schema 变更后残留）
        registry.unregister_mcp_tools(&entry.raw_name);
        registry.register_mcp_tools(tools, &entry.raw_name);

        let client_arc: SharedMcpClient = Arc::new(Mutex::new(client));
        clients.lock().await.push(client_arc.clone());
        *state = LazyState::Active { client: client_arc };
        *entry.last_used.lock().await = Some(Instant::now());

        info!(
            "按需 MCP '{}' 已冷启动（{} 个工具），空闲 {:?} 后自动停用",
            entry.raw_name, tool_count, self.idle_timeout
        );
        Ok(())
    }

    /// 刷新最近使用时间（每次 mcp__ 工具调用前后由执行器触发）
    pub async fn touch(&self, sanitized_name: &str) {
        if let Some(entry) = self.entries.read().await.get(sanitized_name) {
            *entry.last_used.lock().await = Some(Instant::now());
        }
    }

    /// 停止并注销一个条目（无论当前是否运行）。返回是否曾处于运行态。
    async fn stop_entry(
        &self,
        entry: &Arc<LazyEntry>,
        registry: &ToolRegistry,
        clients: &SharedMcpClients,
    ) -> bool {
        let mut state = entry.state.lock().await;
        let was_active = matches!(*state, LazyState::Active { .. });
        if let LazyState::Active { client } = std::mem::replace(&mut *state, LazyState::Idle) {
            drop(state);
            // 先从共享列表摘除（杜绝新调用方拿到），再 stop
            {
                let mut guard = clients.lock().await;
                guard.retain(|c| !std::sync::Arc::ptr_eq(c, &client));
            }
            let mut client_guard = client.lock().await;
            if let Err(e) = tokio::time::timeout(Duration::from_secs(5), client_guard.stop()).await
            {
                warn!("停止按需 MCP '{}' 超时: {}", entry.raw_name, e);
            }
        }
        registry.unregister_mcp_tools(&entry.raw_name);
        *entry.last_used.lock().await = None;
        if was_active {
            info!("按需 MCP '{}' 已停用", entry.raw_name);
        }
        was_active
    }

    /// 按原始/规范化名手动停用（用户点「停用」时调用）
    pub async fn deactivate(
        &self,
        name: &str,
        registry: &ToolRegistry,
        clients: &SharedMcpClients,
    ) -> bool {
        let key = sanitize_tool_name(name);
        let entry = match self.entries.read().await.get(&key).cloned() {
            Some(e) => e,
            None => return false,
        };
        self.stop_entry(&entry, registry, clients).await
    }

    /// 应用退出：停用全部，避免 npx/node 子进程残留
    pub async fn deactivate_all(&self, registry: &ToolRegistry, clients: &SharedMcpClients) {
        let snapshot: Vec<Arc<LazyEntry>> = self.entries.read().await.values().cloned().collect();
        let mut stopped = 0usize;
        for entry in snapshot {
            if self.stop_entry(&entry, registry, clients).await {
                stopped += 1;
            }
        }
        if stopped > 0 {
            info!("应用退出，已停用 {} 个按需 MCP", stopped);
        }
    }

    /// 回收任务主循环：每 20s 扫描，空闲超时（或进程已死亡）则自动停用。
    ///
    /// 调用方负责用"正确的 runtime"派发本 future：
    /// - CLI / 普通 tokio 上下文：用 [`Self::spawn_reaper`]（内部 tokio::spawn）；
    /// - Tauri setup 同步闭包：**没有 Tokio reactor guard**，必须用
    ///   `tauri::async_runtime::spawn(async move { hub.reap_loop(..).await })`，
    ///   否则 `tokio::spawn` 会因 "there is no reactor running" 直接 panic
    ///   （实测表现为 GUI 打开即闪退）。
    pub async fn reap_loop(
        self: Arc<Self>,
        registry: Arc<ToolRegistry>,
        clients: SharedMcpClients,
    ) {
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            self.reap_once(&registry, &clients).await;
        }
    }

    /// 在 Tokio runtime 内启动后台回收任务（CLI / 测试用）。
    ///
    /// Tauri setup 中请改用 [`Self::reap_loop`] + tauri::async_runtime::spawn。
    pub fn spawn_reaper(self: &Arc<Self>, registry: Arc<ToolRegistry>, clients: SharedMcpClients) {
        let hub = self.clone();
        tokio::spawn(hub.reap_loop(registry, clients));
    }

    /// 单次回收扫描（独立函数便于测试）
    async fn reap_once(&self, registry: &ToolRegistry, clients: &SharedMcpClients) {
        if self.idle_timeout.is_zero() {
            return;
        }
        let snapshot: Vec<Arc<LazyEntry>> = self.entries.read().await.values().cloned().collect();
        for entry in snapshot {
            let mut state = entry.state.lock().await;
            let client_arc = match &*state {
                LazyState::Idle => continue,
                LazyState::Active { client } => client.clone(),
            };

            // 进程已死亡：直接回收（健康重启交给下次调用的冷启动路径）
            let dead = {
                let mut client = client_arc.lock().await;
                !client.is_alive()
            };
            let expired = entry
                .last_used
                .lock()
                .await
                .map(|t| t.elapsed() >= self.idle_timeout)
                .unwrap_or(false);

            if !dead && !expired {
                continue;
            }

            *state = LazyState::Idle;
            drop(state);

            {
                let mut guard = clients.lock().await;
                guard.retain(|c| !std::sync::Arc::ptr_eq(c, &client_arc));
            }
            {
                let mut client = client_arc.lock().await;
                let _ = tokio::time::timeout(Duration::from_secs(5), client.stop()).await;
            }
            registry.unregister_mcp_tools(&entry.raw_name);
            *entry.last_used.lock().await = None;
            if dead {
                warn!(
                    "按需 MCP '{}' 进程已死亡，回收连接（下次调用自动冷启动）",
                    entry.raw_name
                );
            } else {
                info!(
                    "按需 MCP '{}' 空闲超过 {:?}，已自动停用",
                    entry.raw_name, self.idle_timeout
                );
            }
        }
    }
}

/// 从错误文本中剥离 Bearer/密钥（与 on_demand_mcp 保持一致）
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
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg(name: &str, auto_connect: bool) -> McpServerConfig {
        McpServerConfig {
            name: name.to_string(),
            command: "nonexistent-mcp-binary-xyz".to_string(),
            args: vec![],
            env: HashMap::new(),
            auto_connect,
        }
    }

    fn registry_clients() -> (Arc<ToolRegistry>, SharedMcpClients) {
        (
            Arc::new(ToolRegistry::new()),
            Arc::new(Mutex::new(Vec::new())),
        )
    }

    #[tokio::test]
    async fn set_configs_filters_disabled_and_keys_sanitized() {
        let hub = LazyUserMcpHub::new(Duration::from_secs(300));
        let (registry, clients) = registry_clients();

        hub.set_configs(
            vec![
                cfg("Tavily Search", true),
                cfg("Playwright", false), // 停用 → 不入表
            ],
            &registry,
            &clients,
        )
        .await;

        assert!(hub.contains("Tavily_Search").await);
        assert!(!hub.contains("Playwright").await);

        let statuses = hub.statuses().await;
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].name, "Tavily Search");
        assert!(!statuses[0].active);
        assert_eq!(statuses[0].sanitized_name, "Tavily_Search");
    }

    #[tokio::test]
    async fn removed_entries_are_deactivated() {
        let hub = LazyUserMcpHub::new(Duration::from_secs(300));
        let (registry, clients) = registry_clients();
        hub.set_configs(
            vec![cfg("Tavily Search", true), cfg("Playwright", true)],
            &registry,
            &clients,
        )
        .await;
        // 全量替换，只保留 Tavily
        hub.set_configs(vec![cfg("Tavily Search", true)], &registry, &clients)
            .await;
        assert!(hub.contains("Tavily_Search").await);
        assert!(!hub.contains("Playwright").await);
        let statuses = hub.statuses().await;
        assert_eq!(statuses.len(), 1);
    }

    #[tokio::test]
    async fn ensure_active_unknown_server_errors() {
        let hub = LazyUserMcpHub::new(Duration::from_secs(300));
        let (registry, clients) = registry_clients();
        let err = hub
            .ensure_active("Not_Configured", &registry, &clients)
            .await
            .unwrap_err();
        assert!(err.contains("非按需"));
    }

    #[tokio::test]
    async fn ensure_active_bad_command_stays_idle_and_retriable() {
        let hub = LazyUserMcpHub::new(Duration::from_secs(300));
        let (registry, clients) = registry_clients();
        hub.set_configs(vec![cfg("Broken", true)], &registry, &clients)
            .await;

        // 冷启动失败（二进制不存在），状态应回到/保持 Idle
        let first = hub.ensure_active("Broken", &registry, &clients).await;
        assert!(first.is_err(), "不存在的命令必须冷启动失败");
        let statuses = hub.statuses().await;
        assert!(!statuses[0].active);

        // 未 latch：再次调用仍然尝试（返回 Err 而不是"已停用"短路）
        let second = hub.ensure_active("Broken", &registry, &clients).await;
        assert!(second.is_err());
        assert!(clients.lock().await.is_empty());
    }

    #[tokio::test]
    async fn cached_tools_snapshot_uses_disk_cache_only() {
        let hub = LazyUserMcpHub::new(Duration::from_secs(300));
        let (registry, clients) = registry_clients();
        hub.set_configs(vec![cfg("Tavily Search", true)], &registry, &clients)
            .await;

        // 空缓存 → 无快照
        let empty = McpSchemaCache::default();
        assert!(hub.cached_tools_snapshot(&empty).await.is_empty());

        // 含缓存 → 暴露 (raw, sanitized, tools)
        let mut cache = McpSchemaCache::default();
        cache.set(
            "Tavily Search",
            vec![McpTool {
                name: "tavily_search".to_string(),
                description: "web".to_string(),
                input_schema: serde_json::json!({"type":"object"}),
            }],
        );
        let snap = hub.cached_tools_snapshot(&cache).await;
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].0, "Tavily Search");
        assert_eq!(snap[0].1, "Tavily_Search");
        assert_eq!(snap[0].2[0].name, "tavily_search");
    }

    #[tokio::test]
    async fn touch_and_deactivate_unknown_are_safe() {
        let hub = LazyUserMcpHub::new(Duration::from_secs(300));
        let (registry, clients) = registry_clients();
        hub.touch("Nobody").await; // 不 panic
        assert!(!hub.deactivate("Nobody", &registry, &clients).await);
    }

    // B-6 回归：冷启动路径写缓存必须带配置指纹，否则 `get_with_fingerprint`
    // 校验必 miss（`set()` 写出的 config_fingerprint=None 与任何期望指纹都不等）。
    #[test]
    fn cache_fingerprint_write_read_consistency() {
        let tools = vec![McpTool {
            name: "tavily_search".to_string(),
            description: "web".to_string(),
            input_schema: serde_json::json!({}),
        }];
        let fp = McpSchemaCache::fingerprint_config("cmd", &["a".to_string()], &HashMap::new());

        let mut cache = McpSchemaCache::default();
        // 旧路径：不带指纹写入 → 带指纹读取必然 miss
        cache.set("Srv", tools.clone());
        assert!(
            cache.get_with_fingerprint("Srv", fp).is_none(),
            "set() 不带指纹，get_with_fingerprint 必须 miss"
        );

        // 修复路径：按指纹写入 → 同指纹命中、异指纹 miss
        let mut cache = McpSchemaCache::default();
        assert!(
            cache.set_with_fingerprint("Srv", tools.clone(), fp),
            "首次写入必须实际生效"
        );
        assert!(cache.get_with_fingerprint("Srv", fp).is_some());
        let fp2 = McpSchemaCache::fingerprint_config(
            "cmd",
            &["a".to_string(), "b".to_string()],
            &HashMap::new(),
        );
        assert!(fp != fp2, "配置变化必须产生不同指纹");
        assert!(cache.get_with_fingerprint("Srv", fp2).is_none());
    }
}
