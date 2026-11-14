// =============================================================================
// SinoCode Core - Agent Loop: MCP 与工具定义
// =============================================================================

use super::*;

impl AgentLoop {
    /// 汇总所有 MCP 客户端的工具表变更代次。
    ///
    /// `try_lock` 同步且非阻塞：轮次边界不应因某个客户端正在执行工具而卡住
    /// 主循环；本轮拿不到锁的客户端，其变化会在下一轮被计入。
    fn observed_mcp_generation(clients: &[sinocode_tools::mcp::SharedMcpClient]) -> u64 {
        clients
            .iter()
            .filter_map(|c| c.try_lock().ok().map(|guard| guard.tool_list_generation()))
            .fold(0u64, u64::wrapping_add)
    }

    /// 轮次边界检查 MCP 工具表变更通知，变化时重建工具表与 Tier1 目录段。
    ///
    /// 不在通知到达的瞬间刷新：stdio 的通知是在「等待某请求响应」的读循环里
    /// 顺带解析的，此刻重入 `tools/list` 会与当前请求争抢 stdout；HTTP SSE
    /// 同理仍在事件流中。延后到轮次边界是唯一不会破坏在途请求的位置。
    ///
    /// 代价：stdio 没有常驻 reader，服务器在完全空闲时推送的通知要等下一次
    /// 请求才会被读到。健康 watchdog 与用户手动 `/mcp refresh` 仍是兜底路径，
    /// 本机制不宣称「实时」。
    pub(super) async fn poll_mcp_tool_changes(&mut self) {
        let arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = match &self.mcp_clients {
            Some(clients) => match clients.try_lock() {
                Ok(guard) => guard.iter().cloned().collect(),
                Err(_) => return,
            },
            None => return,
        };

        let observed = Self::observed_mcp_generation(&arcs);
        if observed == self.mcp_tool_generation {
            return;
        }
        tracing::info!(
            "MCP 工具表变更通知：代次 {} -> {}，重新拉取 tools/list",
            self.mcp_tool_generation,
            observed
        );
        self.mcp_tool_generation = observed;
        self.refresh_mcp_tools().await;
    }

    /// 设置 MCP 客户端列表
    ///
    /// 设置后，Agent Loop 可以调用 MCP 服务器提供的工具。
    /// 同时将 MCP 工具定义添加到可用工具列表中，并注册到 ToolRegistry。
    pub async fn set_mcp_clients(&mut self, clients: Vec<McpClient>) {
        let client_count = clients.len();
        // 将每个 McpClient 包装为 Arc<Mutex<McpClient>>，支持细粒度并发
        let wrapped: Vec<sinocode_tools::mcp::SharedMcpClient> = clients
            .into_iter()
            .map(|c| Arc::new(tokio::sync::Mutex::new(c)))
            .collect();
        let mcp_clients: sinocode_tools::mcp::SharedMcpClients =
            Arc::new(tokio::sync::Mutex::new(wrapped));
        self.mcp_clients = Some(mcp_clients.clone());
        info!("Agent Loop 已设置 {} 个 MCP 客户端", client_count);

        // 将 MCP 客户端设置到 ToolExecutor 中
        // set_mcp_clients 使用 Arc<RwLock<Option<...>>> 内部可变性，无需 Arc::get_mut
        self.executor.as_ref().set_mcp_clients(mcp_clients);

        // 将 MCP 工具添加到工具列表和注册表
        self.refresh_mcp_tools().await;

        // 启动后台健康监控 watchdog
        self.start_mcp_health_watchdogs().await;
    }

    /// 设置共享的 MCP 客户端列表
    ///
    /// 与 `set_mcp_clients` 不同，此方法接受已包装在 `Arc<Mutex<>>` 中的共享客户端列表，
    /// 允许多个所有者（如 AppState 和 AgentLoop）共享同一组 MCP 客户端。
    /// 设置后，Agent Loop 可以调用 MCP 服务器提供的工具。
    pub async fn set_mcp_clients_shared(&mut self, clients: sinocode_tools::mcp::SharedMcpClients) {
        let client_count = clients.lock().await.len();
        self.mcp_clients = Some(clients.clone());
        info!("Agent Loop 已设置 {} 个 MCP 客户端（共享）", client_count);

        // 将 MCP 客户端设置到 ToolExecutor 中
        // set_mcp_clients 使用 Arc<RwLock<Option<...>>> 内部可变性，无需 Arc::get_mut
        self.executor.as_ref().set_mcp_clients(clients);

        // 将 MCP 工具添加到工具列表和注册表
        self.refresh_mcp_tools().await;

        // 启动后台健康监控 watchdog
        self.start_mcp_health_watchdogs().await;
    }

    /// 为所有 MCP 客户端启动后台健康监控 watchdog
    ///
    /// 先 abort 旧的 watchdog 任务，再为当前每个 MCP 客户端创建新的 watchdog。
    /// watchdog 定期执行 `health_check()`，自动重连已死亡的 stdio 服务器，
    /// 失败后标记 `healthy = false`，executor 可据此跳过不可用服务器。
    pub(super) async fn start_mcp_health_watchdogs(&mut self) {
        // abort 旧的 watchdog 任务
        for handle in self.mcp_watchdog_handles.drain(..) {
            handle.abort();
        }

        let Some(ref clients) = self.mcp_clients else {
            return;
        };

        // 为每个客户端创建独立 watchdog（短暂锁住 Vec 仅用于克隆 Arc）
        let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
            let guard = clients.lock().await;
            guard.iter().map(Arc::clone).collect()
        };

        for client_arc in client_arcs {
            let handle = sinocode_tools::mcp::spawn_mcp_health_watchdog(
                client_arc,
                std::time::Duration::from_secs(60),
                self.cancellation_token.clone(),
            );
            self.mcp_watchdog_handles.push(handle);
        }

        let count = self.mcp_watchdog_handles.len();
        if count > 0 {
            info!("已启动 {} 个 MCP 健康 watchdog（间隔 60s）", count);
        }
    }

    /// 获取当前可用的工具定义列表
    ///
    /// **核心机制**：首次推理后将工具列表冻结为 `locked_tools` 快照，
    /// 后续 turn 一律返回此快照，避免 MCP 工具异步注册或 watchdog 重连
    /// 导致工具列表变化，进而破坏 provider 的 prompt cache 前缀。
    ///
    /// **MCP 后台注册 race 处理**：MCP 服务器在后台异步连接，首轮快照
    /// 可能不含 `mcp__*` 工具。此方法允许恰好一次重建以拾取后到的
    /// MCP 工具（接受一次 prompt-cache miss），之后 latch 为 true，
    /// 防止"波浪式连接"的 MCP 服务器反复 thrash 缓存。
    ///
    /// 清空快照的时机：rewind、undo_rewind、会话切换、显式 mcp 管理工具调用。
    pub async fn tool_definitions(&mut self) -> std::sync::Arc<Vec<ToolDefinition>> {
        // 拾取经技能懒连接注册的按需 MCP 工具：加入 self.tools 并解锁快照，
        // 使本轮/下一轮推理的工具清单包含它们（接受一次有意识的 cache miss）。
        if let Some(hub) = self.on_demand_hub.as_ref() {
            let pending = hub.take_pending_defs().await;
            if !pending.is_empty() {
                for (server_name, mcp_tools) in pending {
                    let prefix = format!(
                        "mcp__{}__",
                        sinocode_tools::types::sanitize_tool_name(&server_name)
                    );
                    self.tools.retain(|t| !t.function.name.starts_with(&prefix));
                    for mcp_tool in mcp_tools {
                        let prefixed_name = sinocode_tools::types::sanitize_tool_name(&format!(
                            "mcp__{}__{}",
                            server_name, mcp_tool.name
                        ));
                        let prefixed_tool = sinocode_tools::mcp::McpTool {
                            name: prefixed_name,
                            description: mcp_tool.description,
                            input_schema: mcp_tool.input_schema,
                        };
                        self.tools.push(mcp_tool_to_definition(&prefixed_tool));
                    }
                }
                self.deduplicate_tools_in_place();
                self.locked_tools = None;
                self.cache_tracker.reset();
                info!("按需 MCP 工具已加入模型工具清单，快照已重建");
            }
        }

        // 若已锁定快照
        if let Some(ref locked) = self.locked_tools {
            // 一次性 guard 已 latch：直接返回快照，不再扫描 registry
            if self.mcp_late_register_resolved {
                return std::sync::Arc::clone(locked);
            }
            // 检测 registry 中是否有快照里没有的 mcp__ 工具
            if self.registry_has_new_mcp_tools(locked).await {
                info!(
                    "MCP 工具在首轮锁定后注册 — 重建一次以暴露它们。\
                     这是一次有意识的 prompt-cache miss（#206 修复）"
                );
                // latch 一次性 guard，清空快照准备重建
                // 注意：不调用 unlock_tools()，因为它会重新 arm guard
                self.mcp_late_register_resolved = true;
                self.locked_tools = None;
                // 工具列表变化导致 prompt cache 必然失效，重置追踪器
                self.cache_tracker.reset();
                // fallthrough 到下方的重建逻辑
            } else {
                // 无新 MCP 工具（可能还在连接中），下次 turn 再检查
                return std::sync::Arc::clone(locked);
            }
        }

        // 构建当前工具列表并锁定快照
        let tools = std::sync::Arc::new(self.deduplicate_tools(self.tools.clone()));
        let original_count = self.tools.len();
        let dedup_count = original_count - tools.len();
        if dedup_count > 0 {
            warn!(
                "工具列表发现 {} 个重复名称，已自动去重（原始 {} 个，去重后 {} 个）",
                dedup_count,
                original_count,
                tools.len()
            );
        }
        info!("锁定工具列表（{} 个工具）以保持 cache 稳定性", tools.len());
        self.locked_tools = Some(std::sync::Arc::clone(&tools));
        tools
    }

    /// 对工具列表按 (名称, 描述, 参数) 三级排序并去重
    ///
    /// 防止 MCP 工具注册或刷新过程中出现重复名称导致 API 报错 `Tool names must be unique`。
    ///
    /// **排序归一化（对齐 Reasonix `normalizeToolSchemas`）**：底层工具注册表用
    /// `HashMap` 存储，迭代顺序不确定。若直接按注册顺序导出，跨进程/跨会话的
    /// 工具列表字节序列可能不同，破坏 provider 自动前缀缓存的跨会话命中。
    /// 这里按「名称 → 描述 → 参数 JSON」三级排序后再去重（同名保留排序后第一个），
    /// 保证工具 schema 字节序列完全确定 —— 与系统提示词一同构成字节级稳定的
    /// 缓存前缀。三级排序额外覆盖"同一工具的描述/参数因注册顺序不同而字节
    /// 不同"的场景（Reasonix 原文：sort by Name, then Description, then Parameters）。
    ///
    /// **深度归一化（对齐 Reasonix `CanonicalizeSchema`）**：排序前先对每个工具的
    /// 参数 schema 做递归归一化 —— 空/null → `{"type":"object","properties":{}}`、
    /// 注入缺失的 `type`/`properties`、`required` 数组排序、剔除 OpenAPI 非法形式。
    /// 修复 MCP 服务器输出 `parameters: null` / OpenAPI 风格 `required: true` 等
    /// 非规范 schema 导致的严格 provider HTTP 400，并进一步稳定参数 JSON 字节。
    pub(super) fn deduplicate_tools(&self, mut tools: Vec<ToolDefinition>) -> Vec<ToolDefinition> {
        for tool in &mut tools {
            tool.function.parameters = crate::schema_canon::canonicalize_schema(std::mem::take(
                &mut tool.function.parameters,
            ));
        }
        tools.sort_by(Self::tool_schema_cmp);
        let mut seen = HashSet::new();
        tools.retain(|tool| seen.insert(tool.function.name.clone()));
        tools
    }

    /// 对 self.tools 原地按 (名称, 描述, 参数) 三级排序并去重
    ///
    /// 排序保证与 `deduplicate_tools` 一致（确定性工具 schema 前缀），
    /// 去重保留排序后第一个工具。排序前同样先做参数 schema 深度归一化。
    pub(super) fn deduplicate_tools_in_place(&mut self) {
        for tool in &mut self.tools {
            tool.function.parameters = crate::schema_canon::canonicalize_schema(std::mem::take(
                &mut tool.function.parameters,
            ));
        }
        self.tools.sort_by(Self::tool_schema_cmp);
        let mut seen = HashSet::new();
        self.tools
            .retain(|tool| seen.insert(tool.function.name.clone()));
    }

    /// 工具 schema 三级比较键（对齐 Reasonix `normalizeToolSchemas`）
    ///
    /// 比较顺序：名称 → 描述 → 参数 JSON（确定性序列化）。返回 `(name, description, params)`，
    /// 可直接作为排序键；参数 JSON 序列化一次而非每次比较重新生成。
    pub(super) fn tool_schema_cmp(a: &ToolDefinition, b: &ToolDefinition) -> std::cmp::Ordering {
        a.function
            .name
            .cmp(&b.function.name)
            .then_with(|| a.function.description.cmp(&b.function.description))
            .then_with(|| {
                let a_params = serde_json::to_string(&a.function.parameters).unwrap_or_default();
                let b_params = serde_json::to_string(&b.function.parameters).unwrap_or_default();
                a_params.cmp(&b_params)
            })
    }

    /// 检测 registry 中是否有 locked 快照里没有的 mcp__ 工具
    ///
    /// 仅检测 MCP 工具
    /// （其他工具的异步变化不触发重建）。
    pub(super) async fn registry_has_new_mcp_tools(&self, locked: &[ToolDefinition]) -> bool {
        let registry_names: HashSet<String> = self
            .executor
            .registry()
            .all()
            .iter()
            .map(|t| t.name.clone())
            .collect();

        registry_names.iter().any(|name| {
            name.starts_with("mcp__") && !locked.iter().any(|t| t.function.name == *name)
        })
    }

    /// 解锁工具快照，下次推理时重建
    ///
    /// 清空 locked_tools 并重新 arm
    /// mcp_late_register_resolved guard，以便显式 reload 后能再次检查。
    pub fn unlock_tools(&mut self) {
        if self.locked_tools.is_some() {
            info!("工具列表已解锁 — 下次请求将拾取当前工具");
            self.locked_tools = None;
            // 工具列表变化导致 prompt cache 必然失效，重置追踪器
            self.cache_tracker.reset();
        }
        // 重新 arm 一次性 guard，允许下次快照检查 MCP 后台注册
        self.mcp_late_register_resolved = false;
    }

    /// 当工具执行可能改变了 registry 时解锁（如 mcp connect/disconnect/reload）
    ///
    /// 仅当 LLM 调用名为 `mcp`
    /// 的管理工具时才触发解锁。
    pub fn unlock_tools_if_needed(&mut self, tool_name: &str) {
        if tool_name == "mcp" {
            self.unlock_tools();
        }
    }

    /// 组装 Tier1 的工具提示词段（指南 + 延迟工具索引 + MCP 服务器按需清单）
    ///
    /// v1.0.477：抽成共用函数 —— AgentLoop 构造期与 `refresh_mcp_tools` 之后
    /// 各调一次，保证 Tier1 里的延迟索引/MCP 服务器清单能随后续注册更新
    /// （延迟池与 MCP 目录在构造期可能还没被 register_memory_tools /
    /// refresh_mcp_tools 填充）。三段字节均与「展开/装载状态」无关，
    /// 不破坏前缀缓存。
    pub(super) fn compose_tools_prompt_section(
        executor: &sinocode_tools::executor::ToolExecutor,
    ) -> String {
        let mut tools_section = executor.registry().system_prompt_section();
        let deferred_section = executor.registry().deferred_tools_section();
        if !deferred_section.is_empty() {
            if !tools_section.is_empty() {
                tools_section.push_str("\n\n");
            }
            tools_section.push_str(&deferred_section);
        }
        // v1.0.477（方案 A）：MCP 服务器按需清单 —— 只列服务器名 + search_tools 用法。
        // MCP 工具 schema 不进每轮上下文（此前两个 MCP 让打招呼输入从 5028 涨到
        // 13136 token），模型经 search_tools 检索展开后才见工具 schema。
        // 本段字节与展开状态无关（只列服务器名），不破坏前缀缓存。
        let mcp_section = executor.registry().mcp_servers_section();
        if !mcp_section.is_empty() {
            if !tools_section.is_empty() {
                tools_section.push_str("\n\n");
            }
            tools_section.push_str(&mcp_section);
        }
        tools_section
    }

    /// MCP/延迟目录变化后重建 Tier1 工具段（服务器清单、延迟索引可能已变）
    ///
    /// 仅在内容真正变化时写回（写回会改变 Tier1 → 下一轮一次前缀 miss，
    /// 这是有意识的：目录行增减本来就必须反映到提示词里）。
    /// 目录不变时零开销，且不触碰缓存基线。
    pub(super) fn refresh_tools_prompt_section(&mut self) {
        let section = Self::compose_tools_prompt_section(self.executor.as_ref());
        let current = self.context.builder().tools_prompt_section().to_string();
        if section == current {
            return;
        }
        self.context.builder_mut().set_tools_prompt_section(section);
        self.cache_tracker.reset();
        debug!("Tier1 工具段已随 MCP/延迟目录更新（下一轮一次前缀 miss）");
    }

    /// v1.0.440：同步「延迟工具装载」带来的工具清单变化
    ///
    /// 延迟工具（script / web_search / web_fetch / 会话历史 / 子代理 / 截断恢复）
    /// 平时停在 registry 的延迟池里，不进模型可见清单；模型首次按名字调用时
    /// executor 当场把它装载进 registry 并立即执行。此时 **registry 变了，但
    /// `self.tools` 没变** —— 若不处理，下一轮模型仍然看不到该工具的 schema，
    /// 每次想用都得"盲调"。
    ///
    /// 本方法比对 `deferred_generation`：
    /// - 未变：直接返回（零开销，常规路径）
    /// - 已变：把 registry 中新增的可见工具补进 `self.tools`，重新排序去重，
    ///   然后 `unlock_tools()` 使下一轮重建快照并重置 cache_tracker。
    ///
    /// 缓存影响：装载必然改变 tools 前缀，这一轮的 prompt cache 一定会 miss
    /// —— 这是**有意识且只发生一次**的代价，与 MCP 工具晚注册同款处理。
    /// 装载完成后清单重新 latch 住，后续轮次恢复稳定命中。
    pub fn sync_deferred_tools(&mut self) {
        let gen = self.executor.registry().deferred_generation();
        if gen == self.last_deferred_generation {
            return;
        }
        self.last_deferred_generation = gen;

        // 把 registry 中已可见、但 self.tools 里还没有的工具补进来。
        // visible_to_llm() 不含延迟池，所以这里只会补到"已装载"的那些。
        let registry_tools = self.executor.registry().visible_to_llm();
        let mut added: Vec<String> = Vec::new();
        for tool in registry_tools {
            if !self.tools.iter().any(|t| t.function.name == tool.name) {
                self.tools.push(crate::convert::tool_to_definition(&tool));
                added.push(tool.name);
            }
        }
        if added.is_empty() {
            return;
        }

        // 排序归一化：保证工具 schema 字节序列确定（跨会话缓存命中的前提）
        self.deduplicate_tools_in_place();
        // 工具清单变了 → 解锁快照 + 重置 cache_tracker
        self.unlock_tools();
        info!(
            "延迟工具已装载并进入模型清单: {:?}（本次 prompt cache 将 miss 一次，之后恢复稳定）",
            added
        );
    }

    /// 检测"幽灵 MCP 服务器"：注册表中有其 `mcp__{server}__{tool}` 工具，
    /// 但当前没有任何客户端连接的服务器（服务器未配置/连接失败/已移除且
    /// 磁盘缓存残留）。这类工具暴露给模型后调用必失败（如
    /// `mcp__Tavily_Search__tavily_search`），这里把它们找出来以便清理。
    ///
    /// # 参数
    /// - `registry_names`: 注册表全部工具名
    /// - `active_servers`: 当前实际连接的 MCP 服务器名（sanitized 形式）
    ///
    /// # 返回
    /// 需要清理的服务器名列表（内部 `builtin_` 服务器始终存在，排除在外）
    pub(super) fn detect_ghost_mcp_servers(
        registry_names: &[String],
        active_servers: &HashSet<String>,
    ) -> Vec<String> {
        let mut ghost_servers: Vec<String> = Vec::new();
        for name in registry_names {
            if !name.starts_with("mcp__") {
                continue;
            }
            // mcp__{server}__{tool}（服务器名可能含连字符/下划线，按前两段切分）
            let rest = &name[5..];
            let server = match rest.find("__") {
                Some(idx) => &rest[..idx],
                None => continue,
            };
            if server.starts_with("builtin_") {
                continue;
            }
            if !active_servers.contains(server) && !ghost_servers.iter().any(|s| s == server) {
                ghost_servers.push(server.to_string());
            }
        }
        ghost_servers
    }

    /// 刷新 MCP 工具到工具定义列表和注册表
    ///
    /// 从所有 MCP 客户端获取工具列表，并添加到 self.tools 中，
    /// 同时注册到 ToolRegistry 中，使 ToolExecutor 也能发现和执行 MCP 工具。
    /// 在调用前会先移除之前添加的 MCP 工具，避免重复。
    pub async fn refresh_mcp_tools(&mut self) {
        // 移除之前的 MCP 工具（通过检查是否在 registry 中来区分）
        // v1.0.363：用 visible_to_llm() 过滤掉废弃工具，确保 refresh 也不会把它们放回 self.tools
        let registry_tool_names: HashSet<String> = self
            .executor
            .registry()
            .visible_to_llm()
            .into_iter()
            .map(|t| t.name)
            .collect();

        // 只保留 registry 中对 LLM 可见的工具（移除废弃工具和旧 MCP 工具定义）
        self.tools
            .retain(|t| registry_tool_names.contains(&t.function.name));

        // R2.4-FIX：记录当前实际连接的 MCP 服务器（sanitized 形式）。
        // 用于末尾清理"幽灵 MCP 工具"——服务器未配置/未连接/已移除时，
        // 其 mcp__ 工具仍残留在 registry 与 self.tools 中，模型看到但调用
        // 必然"未找到"（实测：mcp__Tavily_Search__tavily_search）。
        let mut active_mcp_servers: HashSet<String> = HashSet::new();

        // 从 MCP 客户端获取工具，同时注册到 ToolRegistry
        if let Some(ref mcp_clients) = self.mcp_clients {
            // 加载磁盘缓存，用于服务器不可用时的回退
            let mut schema_cache = sinocode_tools::McpSchemaCache::load();
            let mut cache_dirty = false;

            // 短暂持锁：clone 所有 client 的 Arc 副本后立即释放全局锁
            let client_arcs: Vec<sinocode_tools::mcp::SharedMcpClient> = {
                let clients = mcp_clients.lock().await;
                clients.iter().cloned().collect()
            };
            // 全局锁已释放，逐个 lock 调用 list_tools（不阻塞其他 MCP 操作）
            for client_arc in client_arcs {
                // R15-DEEP-039: 合并两次锁为一次，消除 TOCTOU 竞态。
                // 原实现先加锁读取 server_name、释放锁、再加锁执行后续操作，
                // 两次加锁间其他线程可能 stop()/mark_unhealthy() 改变状态，
                // 导致 server_name 与实际状态不一致。
                // server_name() 是 O(1) 内存读取，无需拆分锁。
                let mut client = client_arc.lock().await;
                let server_name = client.server_name().to_string();
                active_mcp_servers.insert(sinocode_tools::types::sanitize_tool_name(&server_name));

                // 快速跳过不健康服务器（watchdog 已标记），避免 30s 超时等待
                if !client.is_healthy() {
                    warn!(
                        "MCP 服务器 '{}' 标记为不健康，跳过工具列表刷新（等待 watchdog 重连）",
                        server_name
                    );
                    // v1.0.343：不健康/失败的服务器不再回退磁盘缓存暴露工具给模型——
                    // 旧实现会把缓存中的工具注册进 self.tools，模型看到后调用必然报
                    // 「MCP 工具未注册」幽灵失败（实测：mcp__Tavily_Search__tavily_search，
                    // 服务器配置存在但缺 API key 始终连不上，残留缓存反复诱导模型尝试）。
                    // 缓存仅保留在磁盘，供恢复后快速重建定义使用。
                    continue;
                }

                let list_result =
                    tokio::time::timeout(std::time::Duration::from_secs(30), client.list_tools())
                        .await;
                // 锁在此处释放（client 离开作用域）
                match list_result {
                    Ok(Ok(mcp_tools)) => {
                        // 将 MCP 工具注册到 ToolRegistry（使用 mcp__ 前缀格式）
                        // ToolRegistry 使用 RwLock 实现内部可变性，无需 Arc::get_mut
                        // 先移除该服务器之前注册的 MCP 工具
                        self.executor.registry().unregister_mcp_tools(&server_name);

                        // 从 self.tools 中移除该服务器旧的工具定义，避免重复导致 API 报错
                        self.tools.retain(|t| {
                            let prefix = format!(
                                "mcp__{}__",
                                sinocode_tools::types::sanitize_tool_name(&server_name)
                            );
                            !t.function.name.starts_with(&prefix)
                        });

                        // 批量注册新的 MCP 工具
                        // v1.0.477（方案 A）：按需注册 —— 工具进服务器目录，schema 不进
                        // 每轮上下文；模型经 search_tools 展开（或本会话已展开、保持可见）。
                        // 已展开的工具经 deferred_generation 变化由 sync_deferred_tools
                        // 补进 self.tools；未展开的不进 self.tools。
                        self.executor
                            .registry()
                            .register_mcp_tools_deferred(mcp_tools.clone(), &server_name);

                        debug!(
                            "从 MCP 服务器 '{}' 获取到 {} 个工具（按需目录，search_tools 展开后可见）",
                            server_name,
                            mcp_tools.len()
                        );

                        // 更新磁盘缓存
                        schema_cache.set(&server_name, mcp_tools);
                        cache_dirty = true;
                    }
                    Ok(Err(e)) => {
                        warn!("从 MCP 服务器 '{}' 获取工具失败: {}", server_name, e);
                        // v1.0.343：获取失败不再回退磁盘缓存暴露工具给模型（同上不健康
                        // 分支）——服务器在 mcp_clients 中存在但 list_tools 失败时，模型调用
                        // 仍会走实时客户端；残留缓存只会制造"模型看到的工具调用必失败"的
                        // 幽灵条目。缓存保留在磁盘，恢复后自动重新暴露。
                        if schema_cache.get(&server_name).is_some() {
                            info!(
                                "MCP 服务器 '{}' 获取失败且无实时工具，已停用其磁盘缓存（服务器恢复后重新生效）",
                                server_name
                            );
                            schema_cache.remove(&server_name);
                            cache_dirty = true;
                        }
                    }
                    Err(_) => {
                        warn!("从 MCP 服务器 '{}' 获取工具超时（30秒），跳过", server_name);
                        // v1.0.343：同上，超时不再回退磁盘缓存暴露工具
                        if schema_cache.get(&server_name).is_some() {
                            info!(
                                "MCP 服务器 '{}' 获取超时且无实时工具，已停用其磁盘缓存（服务器恢复后重新生效）",
                                server_name
                            );
                            schema_cache.remove(&server_name);
                            cache_dirty = true;
                        }
                    }
                }
            }

            // 用户按需 MCP（LazyUserMcpHub 受管、当前空闲未连接）：
            // 应用启动时不拉起进程，工具定义从磁盘 schema 缓存暴露给模型；
            // 模型实际调用 mcp__{server}__{tool} 时由执行器冷启动服务器。
            // 已活跃的服务器已由上方实时循环注册，按 active_mcp_servers 去重跳过。
            if let Some(lazy_hub) = self.executor.lazy_user_mcp_hub() {
                let lazy_snapshot = lazy_hub.cached_tools_snapshot(&schema_cache).await;
                for (raw_name, sanitized_name, cached_tools) in lazy_snapshot {
                    if active_mcp_servers.contains(&sanitized_name) || cached_tools.is_empty() {
                        continue;
                    }
                    self.executor.registry().unregister_mcp_tools(&raw_name);
                    let prefix = format!("mcp__{}__", sanitized_name);
                    self.tools.retain(|t| !t.function.name.starts_with(&prefix));
                    // v1.0.477（方案 A）：按需 MCP 空闲时工具进服务器目录（不占每轮
                    // token），模型经 search_tools 展开后可见；实际调用 mcp__ 工具时
                    // 仍由执行器冷启动服务器（catalog 回退保证 get() 能查到定义）。
                    self.executor
                        .registry()
                        .register_mcp_tools_deferred(cached_tools.clone(), &raw_name);
                    active_mcp_servers.insert(sanitized_name);
                    debug!(
                        "按需 MCP 服务器 '{}' 空闲中，已登记 {} 个工具到按需目录（search_tools 展开后可见，首次调用冷启动）",
                        raw_name,
                        cached_tools.len()
                    );
                }
            }

            // 若缓存有变更，保存到磁盘
            if cache_dirty {
                schema_cache.save();
            }
        }

        // R2.4-FIX：清理"幽灵 MCP 工具"——注册在 registry / self.tools 中但当前
        // 没有任何客户端连接的 mcp__ 工具（服务器未配置、连接失败或已移除，且
        // 磁盘缓存残留）。这类工具会暴露给模型但调用必然报"未找到"
        // （实测：mcp__Tavily_Search__tavily_search），既浪费 token 又诱导模型
        // 反复尝试。这里按 mcp__{server}__{tool} 解析服务器名，只清理
        // 不在 active_mcp_servers 集合中的外部 MCP 服务器（内置 builtin_ 服务器
        // 由 ToolRegistry 静态注册、始终存在，不在此列）。
        let registry_names: Vec<String> = self.executor.registry().names();
        let ghost_servers = Self::detect_ghost_mcp_servers(&registry_names, &active_mcp_servers);
        for server in ghost_servers {
            warn!(
                "清理幽灵 MCP 服务器 '{}' 的工具（无客户端连接，从模型工具清单移除）",
                server
            );
            self.executor.registry().unregister_mcp_tools(&server);
            let prefix = format!("mcp__{}__", server);
            self.tools.retain(|t| !t.function.name.starts_with(&prefix));
        }

        // v1.0.477：幽灵清理还要覆盖「按需目录」里的工具 —— 目录条目虽不进
        // 模型每轮上下文，但 Tier1 的 <mcp_servers> 清单行会引导模型 search_tools
        // 去检索/展开一个幽灵服务器（调用必失败）。按目录工具名解析服务器名，
        // 不在 active_mcp_servers 的条目一并清掉。
        let catalog_names = self.executor.registry().mcp_catalog_tool_names();
        let catalog_ghosts = Self::detect_ghost_mcp_servers(&catalog_names, &active_mcp_servers);
        for server in catalog_ghosts {
            warn!(
                "清理幽灵 MCP 服务器 '{}' 的按需目录条目（无客户端连接）",
                server
            );
            self.executor.registry().unregister_mcp_tools(&server);
        }

        // 最终去重：确保 self.tools 中没有重复的工具名称
        let before = self.tools.len();
        self.deduplicate_tools_in_place();
        let after = self.tools.len();
        if after < before {
            warn!(
                "refresh_mcp_tools 最终去重移除了 {} 个重复工具（{} → {}）",
                before - after,
                before,
                after
            );
        }

        // MCP 工具列表变化后解锁快照
        // 让下次推理重建工具列表（这通常发生在初始化阶段或显式 reload）
        if self.locked_tools.is_some() {
            debug!("refresh_mcp_tools 后解锁工具快照（工具列表已变化）");
            self.locked_tools = None;
            // 工具列表变化 = 前缀中的 tools 段字节已变，下一次推理必然是前缀
            // divergence。此时必须重置基线，否则 CacheTracker 会把「工具刷新」
            // 误报成「模型侧前缀被改写」，掩盖真正的失效原因。
            // 与 unlock_tools（:5591 附近）的处理保持一致。
            self.cache_tracker.reset();
            // 注意：不重置 mcp_late_register_resolved，因为 refresh_mcp_tools
            // 是显式调用（如 set_mcp_clients），不属于"后台异步注册 race"
        }

        // v1.0.477：已展开的 MCP 服务器刷新后工具重新进活跃表，这里同步进
        // self.tools（否则模型清单里丢了已见 schema 的工具）；未展开的不进。
        self.sync_deferred_tools();

        // v1.0.477：MCP 服务器清单/延迟索引可能已随本次刷新变化，重建 Tier1 工具段
        self.refresh_tools_prompt_section();
    }
}

#[cfg(test)]
mod wiring_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn mcp_client(name: &str) -> sinocode_tools::mcp::SharedMcpClient {
        Arc::new(tokio::sync::Mutex::new(
            sinocode_tools::mcp::McpClient::new(sinocode_tools::mcp::McpServerConfig {
                name: name.to_string(),
                command: "npx".to_string(),
                args: vec![],
                env: HashMap::new(),
                auto_connect: false,
            }),
        ))
    }

    #[test]
    fn observed_generation_sums_changes_and_skips_busy_client() {
        let a = mcp_client("a");
        let b = mcp_client("b");
        let busy = mcp_client("busy");

        for c in [&a, &b, &busy] {
            c.try_lock().unwrap().mark_tool_list_changed();
        }

        // 正被工具调用占用的客户端本轮跳过，不阻塞主循环；其变化下一轮补上。
        let guard = busy.try_lock().unwrap();
        let clients = vec![a, b, busy.clone()];
        assert_eq!(
            AgentLoop::observed_mcp_generation(&clients),
            2,
            "忙客户端不应被计入本轮代次"
        );
        drop(guard);
        assert_eq!(
            AgentLoop::observed_mcp_generation(&clients),
            3,
            "解锁后变化必须被计入，否则刷新永远不会发生"
        );
    }

    #[test]
    fn observed_generation_without_clients_is_zero() {
        assert_eq!(AgentLoop::observed_mcp_generation(&[]), 0);
    }
}
