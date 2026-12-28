// =============================================================================
// SinoCode Tools - 工具注册表
// =============================================================================
// 工具注册表负责管理所有已注册的工具，提供：
// 1. 工具注册与注销
// 2. 工具按名称/分类查询
// 3. 工具列表导出（用于 Prompt 构建）
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::mcp::McpTool;
use crate::types::{CustomToolConfig, RiskLevel, Tool, ToolCategory, ToolUsageStat};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

mod handler;

pub use handler::{ToolHandler, ToolHandlerRegistration};

/// MCP 服务器按需工具目录条目（v1.0.477 方案 A）
///
/// 一个 MCP 服务器的全部工具定义停靠在这里，**不进模型可见清单**；
/// 模型经 `search_tools` 检索、按服务器展开后才进入活跃表。
#[derive(Debug, Clone)]
pub struct McpServerEntry {
    /// 原始服务器名（展示/执行路由用；注册名前缀是其 sanitized 形式）
    pub raw_name: String,
    /// 该服务器的工具（注册名已带 `mcp__{server}__` 前缀）
    pub tools: Vec<Tool>,
}

/// 工具注册表
///
/// 维护所有可用工具的注册信息。
/// 工具按名称索引，支持按分类和风险等级筛选。
///
/// 使用 `RwLock` 实现内部可变性，所有方法均接受 `&self`，
/// 从而允许通过 `Arc<ToolRegistry>` 共享并动态注册/注销工具。
pub struct ToolRegistry {
    /// 工具映射表（名称 → 工具定义）
    ///
    /// 只含「活跃工具」：这些工具会出现在给模型的 ToolDefinition 列表里，
    /// 其 schema 每轮都占输入 token。
    tools: RwLock<HashMap<String, Tool>>,

    /// 延迟工具池（名称 → 工具定义）
    ///
    /// v1.0.440：低频能力的停靠区。池内工具**不进模型可见清单**，
    /// 因此其 schema 不占每轮输入 token；模型按名字调用时由 executor
    /// 用 [`Self::take_deferred`] 当场装载进 `tools` 并立即执行。
    deferred: RwLock<HashMap<String, Tool>>,

    /// 延迟工具装载代数计数器
    ///
    /// 每次有延迟工具被装载就 +1。agent 侧每轮比对本计数器，
    /// 变化即知工具清单已变，需要同步 `self.tools` 并解锁快照
    /// （接受一次有意识的 prompt-cache miss）。
    deferred_generation: AtomicU64,

    /// 活跃工具表（`all()`，即 MCP `tools/list` 的结果）的变更代次。
    ///
    /// 与 `deferred_generation` 语义不同：后者只表示「延迟工具被装载」，
    /// 本计数器表示**对外可见的工具列表内容变了**，MCP server 据此下发
    /// `notifications/tools/list_changed`。只改延迟池、只改按需目录的操作
    /// 不递增（它们不改变 `tools/list` 的结果），避免虚假通知。
    tools_generation: AtomicU64,

    /// 会话中途上线的工具名（按上线顺序，去重）
    ///
    /// v1.0.454（输入缓存优化）：延迟工具装载、MCP 工具（含懒连接）注册时登记。
    /// [`Self::visible_to_llm`] 把这些工具**追加在数组尾部**，基础工具按名排序，
    /// 保证既有工具的相对位置在工具集增长时永不变——对按最长公共前缀匹配的
    /// 自动前缀缓存（DeepSeek 等 OpenAI 协议），新工具上线只 miss 其自身 schema，
    /// 而不是从插入点起把工具 schema 尾部 + 全部历史消息重算一遍。
    late_arrivals: RwLock<Vec<String>>,

    /// 已装载的延迟工具名（按装载顺序，去重）
    ///
    /// v1.0.454（输入缓存优化）：[`Self::deferred_catalog`] 生成 Tier1「延迟工具索引」
    /// 时，把已装载的工具**保留在索引里**（append-only）。若装载后从索引摘除该行，
    /// Tier1 前缀字节变化——而 Tier1 位于请求最前端，从那里起全部缓存作废，
    /// 是最贵的失效点。工具装载后本就有完整 schema 进 `tools` 数组，
    /// 索引里多留一行「名字+用途」是无害冗余，换来前缀字节稳定。
    activated_deferred: RwLock<Vec<String>>,

    /// 分类索引（分类 → 工具名称列表）
    category_index: RwLock<HashMap<ToolCategory, Vec<String>>>,

    /// MCP 服务器按需工具目录（sanitized 服务器名 → 条目），v1.0.477 方案 A
    ///
    /// MCP 工具注册时全部停靠在此目录，**不进活跃表/延迟池**，
    /// 其 schema 不占每轮输入 token。模型经 `search_tools` 检索命中后
    /// 调 [`Self::expand_mcp_server`] 按服务器整体展开进活跃表。
    /// 用 `BTreeMap` 保证目录行（Tier1 服务器清单）字节序确定。
    mcp_catalog: RwLock<BTreeMap<String, McpServerEntry>>,

    /// 已展开的 MCP 服务器（sanitized 名，按展开顺序，去重）
    ///
    /// 展开后整个会话内保持（工具留在活跃表）。重复展开为 no-op，
    /// 既省重复开销，也保证 append-only 不扰动既有工具相对顺序。
    mcp_expanded: RwLock<Vec<String>>,

    /// 进程内扩展工具的执行体槽（§7.8 M1，handler.rs）
    ///
    /// 键与活跃工具表同名：定义在 `tools`（进模型清单、走权限门禁），
    /// 执行体在此。executor 在 Custom 子进程分支之前查槽，命中即进程内调用。
    handlers: RwLock<HashMap<String, Arc<dyn ToolHandler>>>,
}

/// 内置工具冻结盘点：核心集（每轮携带 schema，进模型可见 tools 数组）。
///
/// **唯一事实源**：本 crate 的 `core_builtin_tool_inventory_is_frozen`
/// （`registry/tests.rs`）断言注册表与它逐名一致；`sinocode-core` 的
/// `tools_test.rs` 也从它派生清单/数量断言。两侧都不再硬编码数字 ——
/// v1.0.647 曾因两处各自维护的「7 / 32」漂移，把 CI 的 Linux 与 Windows
/// Test job 同时打红。
///
/// 增删工具只改这里并同步 CHANGELOG；测试会给出精确 diff。
/// 顺序按工具名升序（与 `visible_to_llm` 的缓存友好序一致）。
pub const CORE_BUILTIN_TOOLS: &[&str] = &[
    "edit_file",
    "read_file",
    "run_command",
    "run_subagents_parallel",
    "search_files",
    "todo_write",
];

/// 内置工具冻结盘点：延迟池（不进模型可见清单，按名调用时自动装载）。
///
/// 与 [`CORE_BUILTIN_TOOLS`] 同为唯一事实源，两侧测试同源派生。
/// 增删会直接改变每轮输入 token（`<deferred_tools>` 索引），
/// 变更须同步 CHANGELOG 并复核 token 护栏。顺序按工具名升序。
pub const DEFERRED_BUILTIN_TOOLS: &[&str] = &[
    "ask_user",
    "create_goal",
    "enter_worktree",
    "exit_plan_mode",
    "exit_worktree",
    "get_goal",
    "interrupt_agent",
    "job_kill",
    "job_list",
    "job_output",
    "list_agents",
    "list_directory",
    "list_mcp_resource_templates",
    "list_mcp_resources",
    "list_sessions",
    "lsp",
    "memory_save",
    "memory_search",
    "read_attachment",
    "read_mcp_resource",
    "read_session_history",
    "read_tool_result",
    "script",
    "send_message",
    "terminal_close",
    "terminal_list",
    "terminal_open",
    "terminal_read",
    "terminal_send",
    "terminal_signal",
    "update_goal",
    "wait_agent",
    "web_fetch",
    "web_search",
    "worktree_list",
];

impl ToolRegistry {
    /// 创建空的工具注册表
    pub fn new() -> Self {
        Self {
            tools: RwLock::new(HashMap::new()),
            deferred: RwLock::new(HashMap::new()),
            deferred_generation: AtomicU64::new(0),
            tools_generation: AtomicU64::new(0),
            late_arrivals: RwLock::new(Vec::new()),
            activated_deferred: RwLock::new(Vec::new()),
            category_index: RwLock::new(HashMap::new()),
            mcp_catalog: RwLock::new(BTreeMap::new()),
            mcp_expanded: RwLock::new(Vec::new()),
            handlers: RwLock::new(HashMap::new()),
        }
    }

    /// 活跃工具表当前代次。
    ///
    /// 消费者（MCP server）记下自己上次下发通知时的代次，只要当前值更大，
    /// 就说明 `tools/list` 的结果与客户端缓存不一致，需要发
    /// `notifications/tools/list_changed`。用代次而非列表指纹，是为了让
    /// 「重复注册同一工具后内容没变」这类 no-op 不触发虚假通知。
    pub fn tool_list_generation(&self) -> u64 {
        self.tools_generation.load(Ordering::SeqCst)
    }

    /// 标记活跃工具表已变更。所有会改变 `all()` 结果的写路径都必须调用。
    fn bump_tool_list_generation(&self) {
        self.tools_generation.fetch_add(1, Ordering::SeqCst);
    }

    /// 登记会话中途上线的工具名（已登记则保持原位置不动）
    fn mark_late_arrival(&self, name: &str) {
        let mut late = self
            .late_arrivals
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if !late.iter().any(|n| n == name) {
            late.push(name.to_string());
        }
    }

    /// 从「中途上线」登记中移除（注销工具时清理，避免陈旧名残留）
    fn unmark_late_arrival(&self, name: &str) {
        self.late_arrivals
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|n| n != name);
    }

    /// 登记已装载的延迟工具（去重）
    fn mark_activated_deferred(&self, name: &str) {
        let mut act = self
            .activated_deferred
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if !act.iter().any(|n| n == name) {
            act.push(name.to_string());
        }
    }

    // -------------------------------------------------------------------------
    // 延迟工具（v1.0.440）
    // -------------------------------------------------------------------------

    /// 注册延迟工具
    ///
    /// 延迟工具停在独立池里，不进模型可见清单 —— 目的就是让它的 schema
    /// 不要每轮都占输入 token。`register()` 遇到 `deferred: true` 的工具
    /// 会自动路由到这里，两者等价。
    pub fn register_deferred(&self, mut tool: Tool) -> ToolResult<()> {
        tool.deferred = true;
        let name = tool.name.clone();
        // 单锁窗口：延迟池查重 + 活跃表查重 + 插入全部在 deferred 写锁内完成。
        // 旧实现先读 deferred、再调 `contains()`（另取 tools 读锁），两锁之间的
        // 无锁窗口里并发注册同名工具可双双通过检查、后写者静默覆盖前者。
        {
            let mut deferred = self.deferred.write().unwrap_or_else(|e| e.into_inner());
            let in_active = self
                .tools
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&name);
            if deferred.contains_key(&name) || in_active {
                return Err(ToolError::NameConflict(format!("工具 '{}' 已经注册", name)));
            }
            deferred.insert(name.clone(), tool);
        }
        tracing::debug!("注册延迟工具: {}", name);
        Ok(())
    }

    /// 装载延迟工具：从延迟池移入活跃工具表
    ///
    /// 返回装载后的工具定义（重复装载返回 `None`，表示已在活跃表中）。
    /// 装载成功后 `deferred_generation` +1，agent 侧据此同步工具清单。
    pub fn take_deferred(&self, name: &str) -> Option<Tool> {
        // 单锁窗口：活跃表查重 + 延迟池摘除 + 移入活跃表 + 分类索引登记一次性
        // 完成。旧实现「先 contains()、再 remove、再 insert」之间留有窗口：与
        // 并发 `register()` 交错时新工具会被延迟版覆盖、分类索引也会重复登记。
        let mut tool = {
            let mut deferred = self.deferred.write().unwrap_or_else(|e| e.into_inner());
            let mut tools = self.tools.write().unwrap_or_else(|e| e.into_inner());
            if tools.contains_key(name) {
                return None;
            }
            let mut tool = deferred.remove(name)?;
            tool.deferred = false;
            tools.insert(tool.name.clone(), tool.clone());
            self.category_index
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(tool.category.clone())
                .or_default()
                .push(tool.name.clone());
            tool
        };
        let name = tool.name.clone();
        tool.deferred = false;

        self.deferred_generation.fetch_add(1, Ordering::SeqCst);
        self.bump_tool_list_generation();
        // v1.0.454：登记为「中途上线」，visible_to_llm 会把它追加在尾部，
        // 不扰动既有工具的相对顺序（保前缀缓存）。
        self.mark_late_arrival(&name);
        // v1.0.454：登记进「已装载延迟工具」名单，Tier1 索引段保留该行（字节稳定）。
        self.mark_activated_deferred(&name);
        tracing::info!("延迟工具 '{}' 已装载，进入模型工具清单", name);
        Some(tool)
    }

    /// 工具当前是否停在延迟池里
    pub fn is_deferred(&self, name: &str) -> bool {
        self.deferred
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(name)
    }

    /// 延迟工具装载代数（agent 侧用于判断工具清单是否变化）
    pub fn deferred_generation(&self) -> u64 {
        self.deferred_generation.load(Ordering::SeqCst)
    }

    /// 延迟工具索引（名称 → 一句话用途），按名称排序，字节序列确定
    ///
    /// 供系统提示词 Tier1 生成「可扩展工具」清单：给模型的只是名字和用途，
    /// 不含 schema；需要时直接按名字调用即可（首次调用会自动装载）。
    ///
    /// v1.0.454（输入缓存优化）：**已装载的延迟工具保留在索引里**。
    /// 此前装载后工具离开延迟池 → 索引少一行 → Tier1 前缀字节变化 →
    /// 从请求最前端起全部缓存作废。装载后工具本就有完整 schema 进
    /// `tools` 数组，索引里保留「名字+用途」是无害冗余，换取前缀字节稳定
    /// （整个会话期间本段 append-only，字节恒定）。
    pub fn deferred_catalog(&self) -> Vec<(String, String)> {
        let deferred = self.deferred.read().unwrap_or_else(|e| e.into_inner());
        let activated = self
            .activated_deferred
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());

        let hint_of = |t: &Tool| {
            t.system_prompt_snippet
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| first_sentence(&t.description))
        };

        let mut rows: Vec<(String, String)> = deferred
            .values()
            .map(|t| (t.name.clone(), hint_of(t)))
            .collect();
        // 已装载的工具：从活跃表取回（Tool 对象不变 → hint 字节不变），保留在索引里
        for name in activated.iter() {
            if let Some(t) = tools.get(name) {
                rows.push((t.name.clone(), hint_of(t)));
            }
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    /// 生成「可扩展（延迟）工具」索引段，注入 Tier1
    ///
    /// 无延迟工具时返回空字符串。
    ///
    /// v1.0.492（token 精简）：索引保留「名字 + 极短用途」而非完整一句话描述。
    /// 用途文案在首个中文停顿符（，（；:）处截断并限长，只留足以判断"何时该用"
    /// 的词组；完整指南仍在工具装载那一刻随结果一次性告知模型，故能力不减弱。
    pub fn deferred_tools_section(&self) -> String {
        let rows = self.deferred_catalog();
        if rows.is_empty() {
            return String::new();
        }
        let lines: Vec<String> = rows
            .iter()
            .map(|(name, hint)| format!("- {}: {}", name, short_hint(hint)))
            .collect();
        format!(
            "<deferred_tools>\n\
             以下工具默认不带完整说明（省上下文）；需要时直接按名字调用即可，\
             不要先去找说明或 schema——首次调用宿主自动装载并立即执行，\
             缺参数时错误会列出确切字段名，照报错改参再调：\n{}\n</deferred_tools>",
            lines.join("\n")
        )
    }

    /// 注册工具
    ///
    /// # 参数
    /// - `tool`: 工具定义
    ///
    /// # 错误
    /// - `ToolError::NameConflict`: 工具名称已存在
    ///
    /// # 并发安全
    /// 工具表与分类索引在**同一把写锁**内完成插入 + push，避免
    /// 「tools 检查 → drop → category_index push」窗口里并发注册同名工具
    /// 双双通过 `contains_key` 检查的竞态（两次写锁间存在无锁窗口）。
    pub fn register(&self, tool: Tool) -> ToolResult<()> {
        // v1.0.440：延迟工具不进活跃表，停入延迟池（schema 不占每轮输入 token）
        if tool.deferred {
            return self.register_deferred(tool);
        }
        let name = tool.name.clone();
        let category = tool.category.clone();

        // 单锁窗口：检查 + 插入工具表 + push 分类索引全部在 tools 写锁内完成，
        // category_index 用嵌套读锁（RwLock 读锁不阻塞其他读，且 push 是
        // 内存 O(1) 操作，不跨 await，不会让写锁持有时间膨胀）。
        {
            let mut tools = self.tools.write().unwrap_or_else(|e| e.into_inner());
            if tools.contains_key(&name) {
                return Err(ToolError::NameConflict(format!("工具 '{}' 已经注册", name)));
            }
            tools.insert(name.clone(), tool);
            self.category_index
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(category)
                .or_default()
                .push(name.clone());
        }
        self.bump_tool_list_generation();
        tracing::debug!("注册工具: {}", name);
        Ok(())
    }

    /// 注册扩展工具（定义 + 执行体成对，§7.8 M1，handler.rs）
    ///
    /// 名字冲突语义与 [`Self::register`] 一致（同名报 `NameConflict`，不覆盖——
    /// 扩展工具撞 builtin 名是装配错误，静默覆盖会把 builtin 顶掉）。
    /// 定义注册失败时 handler 不入槽：两者要么都进、要么都不进。
    pub fn register_handler_tool(&self, registration: ToolHandlerRegistration) -> ToolResult<()> {
        let name = registration.tool.name.clone();
        self.register(registration.tool)?;
        self.handlers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name, registration.handler);
        Ok(())
    }

    /// 注销工具
    pub fn unregister(&self, name: &str) -> ToolResult<Tool> {
        // 延迟池里也找一遍，注销对两种注册方式一视同仁。
        // 延迟工具没进分类索引，无需清理索引，直接返回即可。
        if let Some(tool) = self
            .deferred
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(name)
        {
            // 延迟池不进 `all()`，工具表对外结果不变，只递增 deferred 代次。
            self.deferred_generation.fetch_add(1, Ordering::SeqCst);
            tracing::debug!("注销延迟工具: {}", name);
            return Ok(tool);
        }

        let tool = {
            let mut tools = self.tools.write().unwrap_or_else(|e| e.into_inner());
            tools
                .remove(name)
                .ok_or_else(|| ToolError::ToolNotFound(name.to_string()))?
        };
        self.bump_tool_list_generation();

        // 从分类索引中移除
        if let Some(names) = self
            .category_index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&tool.category)
        {
            names.retain(|n| n != name);
        }

        // v1.0.454：同步清理「中途上线」登记
        self.unmark_late_arrival(name);
        // 已装载延迟工具名单同步清理（重新注册非延迟版时不残留）
        self.activated_deferred
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|n| n != name);

        tracing::debug!("注销工具: {}", name);
        Ok(tool)
    }

    /// 获取工具定义
    ///
    /// 返回工具的克隆（因为内部使用 `RwLock`，引用无法跨锁返回）。
    ///
    /// v1.0.440：查不到时**回退到延迟池**。延迟工具是真实存在的内置工具，
    /// 只是暂不进模型可见清单；让 `get()` 也能看见它们，agent 层的权限策略
    /// 查询、工具名校验等既有逻辑就不必逐一改造成"两处都查"，也不会因为
    /// 查不到而把延迟工具误判成"未注册/需确认/不存在"。
    ///
    /// v1.0.477：再回退到 **MCP 按需目录**。目录里的 MCP 工具是真实存在的，
    /// 只是 schema 未加载；让 `get()` 看见它们，模型盲调（如从系统提示词的
    /// 服务器清单推断工具名、或上个会话记住的工具名）不会被 InvalidTool 拦下，
    /// executor 的 MCP 分发会自动展开该服务器并执行。
    ///
    /// 注意：本方法只影响"能不能查到定义"，不影响"是否暴露给模型" ——
    /// 后者由 [`Self::all`] / [`Self::visible_to_llm`] 决定，它们只看活跃表。
    pub fn get(&self, name: &str) -> Option<Tool> {
        if let Some(tool) = self
            .tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
        {
            return Some(tool.clone());
        }
        if let Some(tool) = self
            .deferred
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
        {
            return Some(tool.clone());
        }
        self.mcp_catalog
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .flat_map(|e| e.tools.iter())
            .find(|t| t.name == name)
            .cloned()
    }

    /// 检查工具是否已注册
    pub fn contains(&self, name: &str) -> bool {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(name)
    }

    /// 获取所有工具
    ///
    /// 返回所有工具的克隆列表（包括 hidden_from_llm 的，给 executor/MCP 内部用）。
    pub fn all(&self) -> Vec<Tool> {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// 返回对 LLM 可见的工具列表（过滤掉 hidden_from_llm 的）。
    /// agent 初始化 / refresh_mcp_tools 构建 ToolDefinition 列表时用这个，
    /// 确保废弃工具（search_content、git_status 等）不会暴露给模型。
    ///
    /// v1.0.454（输入缓存优化）：返回顺序改为**缓存友好序**——
    /// - 启动期注册的基础工具：按工具名排序（字节序确定，跨会话可复用前缀缓存）；
    /// - 会话中途上线的工具（延迟装载 / MCP 懒连接）：按上线顺序**追加在尾部**。
    ///
    /// 【为什么重要】`tools` 数组序列化后位于请求前部，DeepSeek 等 OpenAI 协议的
    /// 自动前缀缓存按最长公共前缀匹配。此前底层是 `HashMap` 裸迭代：
    /// ① 顺序跨进程不确定；② 会话中途装载一个延迟工具可能触发 rehash，
    /// **整个数组重排** → 从工具段起全部历史消息缓存作废（10 万+ token 级 miss）。
    /// 排序 + 尾部追加后，既有工具相对位置永不变，新工具上线只 miss 其自身 schema。
    pub fn visible_to_llm(&self) -> Vec<Tool> {
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
        let late = self.late_arrivals.read().unwrap_or_else(|e| e.into_inner());
        let late_set: std::collections::HashSet<&str> = late.iter().map(|s| s.as_str()).collect();

        // 基础工具（启动期注册）：按名排序，顺序确定
        let mut base: Vec<&Tool> = tools
            .values()
            .filter(|t| !t.hidden_from_llm && !late_set.contains(t.name.as_str()))
            .collect();
        base.sort_by(|a, b| a.name.cmp(&b.name));

        let mut out: Vec<Tool> = base.into_iter().cloned().collect();
        // 中途上线的工具：按上线顺序追加在尾部（缺失/隐藏的名字静默跳过）
        for name in late.iter() {
            if let Some(t) = tools.get(name) {
                if !t.hidden_from_llm {
                    out.push(t.clone());
                }
            }
        }
        out
    }

    /// 生成所有已注册工具的系统提示词贡献段（Pi 式 promptSnippet + promptGuidelines）
    ///
    /// 格式：XML 标签化，注入 Tier1 静态前缀，会话期间不变
    /// 仅对有 system_prompt_snippet 或 usage_guidelines 的工具生成条目
    /// 无贡献时返回空字符串
    ///
    /// v1.0.440（缓存修复）：**按工具名排序后再拼接**。
    /// 原先直接遍历 `self.all()` —— 底层是 `HashMap`，迭代顺序不确定，
    /// 同一份工具集在不同进程/不同会话里会拼出**字节序不同的 Tier1**。
    /// Tier1 是 provider 前缀缓存最前面的那一块，它一变，后面 system/tools/
    /// 历史三段缓存整体失效（DeepSeek 等自动前缀缓存按最长公共前缀匹配）。
    /// 排序后同一版本的 SinoCode 在任何机器上产出的 Tier1 字节完全一致。
    ///
    /// 延迟工具不在此段输出（否则其指南就又回到每轮上下文里了）；
    /// 它们的指南在**装载那一刻**由 executor 随工具结果一次性告知模型。
    ///
    /// v1.0.639（输入缓存）：「已装载」的延迟工具同样排除。`take_deferred`
    /// 会把它移入活跃表，若不排除，其完整指南会突然新增进本段 → Tier1
    /// （请求最前端）字节变化 → 前缀缓存整段作废。`deferred_catalog` 已
    /// 保证索引段字节稳定；指南在装载那刻已随结果一次性告知模型，故这里
    /// 排除不削弱能力。
    pub fn system_prompt_section(&self) -> String {
        let activated = self
            .activated_deferred
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut tools = self.all();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        let mut entries: Vec<String> = Vec::new();

        for tool in &tools {
            // 已装载的延迟工具：指南不进 Tier1（见上方 v1.0.639 说明）
            if activated.iter().any(|n| n == &tool.name) {
                continue;
            }
            let snippet = tool.system_prompt_snippet.as_ref();
            let guidelines = &tool.usage_guidelines;
            if snippet.is_none() && guidelines.is_empty() {
                continue;
            }
            let mut entry = String::new();
            if let Some(s) = snippet {
                entry.push_str(&format!("**{}**: {}\n", tool.name, s));
            } else if !guidelines.is_empty() {
                // 只有 guidelines、没有 snippet 的工具（run_command / todo_write 等）
                // 也必须带工具名头。否则这些 bullet 会挂在**上一个工具**名下——
                // 实测 `run_command` 的「删除/移动前先 search_files」被读成了
                // read_file 的指南，`todo_write` 的参数契约则完全无归属。
                entry.push_str(&format!("**{}**:\n", tool.name));
            }
            for g in guidelines {
                entry.push_str(&format!("  - {}\n", g));
            }
            entries.push(entry);
        }

        if entries.is_empty() {
            return String::new();
        }

        format!(
            "<tool_usage_guidelines>\n{}\n</tool_usage_guidelines>",
            entries.join("\n")
        )
    }

    /// 按分类获取工具
    ///
    /// 返回匹配分类的工具克隆列表。
    /// 同时覆盖活跃表与延迟池（延迟工具虽然不进模型清单，但**已注册**，
    /// 按分类查询时应能被找到——`sinocode tools` 这类管理命令需要它）。
    pub fn by_category(&self, category: &ToolCategory) -> Vec<Tool> {
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
        let deferred = self.deferred.read().unwrap_or_else(|e| e.into_inner());
        tools
            .values()
            .chain(deferred.values())
            .filter(|t| &t.category == category)
            .cloned()
            .collect()
    }

    /// 按风险等级筛选工具
    ///
    /// 返回风险等级不超过 `max_risk` 的工具克隆列表。
    pub fn by_risk_level(&self, max_risk: &RiskLevel) -> Vec<Tool> {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|t| &t.risk_level <= max_risk)
            .cloned()
            .collect()
    }

    /// 获取工具数量
    pub fn count(&self) -> usize {
        self.tools.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 获取所有工具名称
    ///
    /// 返回所有工具名称的 owned `String` 列表。
    pub fn names(&self) -> Vec<String> {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// 获取所有分类
    ///
    /// 返回所有分类的 owned 列表。
    pub fn categories(&self) -> Vec<ToolCategory> {
        self.category_index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// 清空注册表（含延迟池）
    pub fn clear(&self) {
        self.tools
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.deferred
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.deferred_generation.fetch_add(1, Ordering::SeqCst);
        self.bump_tool_list_generation();
        self.category_index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.mcp_catalog
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.mcp_expanded
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// 构造 MCP 工具的注册定义（eager / 按需两路共用，保证两路字节一致）
    fn build_mcp_tool(tool: &McpTool, server_name: &str) -> Tool {
        let registered_name =
            crate::types::sanitize_tool_name(&format!("mcp__{}__{}", server_name, tool.name));
        let risk = Self::infer_mcp_tool_risk(server_name, &tool.name);
        Tool::new(
            &registered_name,
            tool.description.clone(),
            ToolCategory::Mcp,
            // 安全：MCP 工具来自外部进程，副作用未知，
            // 不再一律标记为 High——按服务器/工具名推断实际风险；
            // 仅对识别不出的未知第三方服务器保留 High 兜底（始终强制审批）。
            // 已被用户显式信任的 MCP 工具由 trusted_tools 机制单独放行。
            risk,
        )
        .with_parameters(tool.input_schema.clone())
        .with_mcp_remote_name(tool.name.clone())
        .with_parallelizable(true) // MCP 工具默认可并发
    }

    /// 登记「服务器已展开」（去重，按登记顺序）
    ///
    /// eager 注册（用户/模型实际用到该服务器）即视为展开；
    /// [`Self::expand_mcp_server`] 展开成功时同样登记。
    /// 展开态整个会话内保持 —— refresh 重新注册时直接进活跃表，
    /// 不会因刷新而把已见 schema 的工具又藏回目录。
    fn mark_mcp_expanded(&self, server_key: &str) {
        let mut expanded = self.mcp_expanded.write().unwrap_or_else(|e| e.into_inner());
        if !expanded.iter().any(|s| s == server_key) {
            expanded.push(server_key.to_string());
        }
    }

    /// 服务器是否已展开（server_name 原始名/sanitized 名均可）
    pub fn is_mcp_expanded(&self, server_name: &str) -> bool {
        let key = crate::types::sanitize_tool_name(server_name);
        self.mcp_expanded
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|s| s == &key)
    }

    /// 生成 8 位 hash 后缀（与 Pi 一致）：DefaultHasher 对注册名 + 远端原始工具名取 8 hex。
    /// 远端名必须参与哈希，否则清洗后同名的两个工具会撞到同一个后缀、后者覆盖前者。
    fn mcp_name_hash(registered_name: &str, remote_name: &str) -> String {
        let mut hasher = DefaultHasher::new();
        remote_name.hash(&mut hasher);
        registered_name.hash(&mut hasher);
        let h = hasher.finish();
        format!("{:08x}", h as u32)
    }

    /// 把一组工具放进活跃表（同一工具重复注册跳过），并登记「中途上线」尾部追加
    ///
    /// 返回本次真正进入可见清单的工具。`deferred_generation` 变化时 +1，
    /// agent 侧 `sync_deferred_tools` 据此把新工具补进模型清单。
    fn activate_mcp_tools(&self, tools: Vec<Tool>) -> Vec<Tool> {
        let mut activated = Vec::new();
        for tool in tools {
            let name = tool.name.clone();
            let category = tool.category.clone();

            // 身份 = 注册名 + 远端工具名。注册名相同且远端名相同 = 同一工具重复
            // 注册（刷新 / 重连 / 健康检查重启），跳过即可 —— 加后缀会造出模型
            // 可见但调用必失败的幽灵副本，还白占一份 schema 的输入 token。
            let registered_name = if self.contains(&name) {
                if self.mcp_remote_name_of(&name) == tool.mcp_remote_name {
                    continue;
                }
                // §9-6：真冲突（清洗后同名但远端是两个不同工具）才加 8 位 hash
                // 后缀。后缀取远端名参与哈希，两个冲突工具才不会撞到同一个后缀。
                let remote = tool.mcp_remote_name.as_deref().unwrap_or(&name);
                let disambiguated = format!("{}__{}", name, Self::mcp_name_hash(&name, remote));
                if self.contains(&disambiguated)
                    && self.mcp_remote_name_of(&disambiguated) == tool.mcp_remote_name
                {
                    continue;
                }
                tracing::warn!(
                    "MCP 工具 '{}' 重名（远端 '{}'），已加 hash 后缀 '{}' 注册",
                    name,
                    remote,
                    disambiguated
                );
                disambiguated
            } else {
                name
            };

            let mut registered = tool;
            registered.name = registered_name.clone();
            self.tools
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(registered_name.clone(), registered.clone());
            self.category_index
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(category)
                .or_default()
                .push(registered_name.clone());
            // v1.0.454：MCP 工具（含懒连接上线）视为「中途上线」，追加在可见清单尾部。
            self.mark_late_arrival(&registered_name);
            activated.push(registered);
        }
        if !activated.is_empty() {
            self.deferred_generation.fetch_add(1, Ordering::SeqCst);
            self.bump_tool_list_generation();
        }
        activated
    }

    /// 取已注册工具登记的 MCP 远端原始名（非 MCP 工具为 None）
    fn mcp_remote_name_of(&self, name: &str) -> Option<String> {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .and_then(|t| t.mcp_remote_name.clone())
    }

    /// 把 MCP 工具登记进按需目录（目录是完整索引，含已展开服务器）
    fn catalog_merge(&self, key: &str, raw_name: &str, tool: Tool) {
        let mut catalog = self.mcp_catalog.write().unwrap_or_else(|e| e.into_inner());
        let entry = catalog
            .entry(key.to_string())
            .or_insert_with(|| McpServerEntry {
                raw_name: raw_name.to_string(),
                tools: Vec::new(),
            });
        if !entry
            .tools
            .iter()
            .any(|t| t.name == tool.name && t.mcp_remote_name == tool.mcp_remote_name)
        {
            entry.tools.push(tool);
        }
    }

    /// 注册单个 MCP 工具
    ///
    /// 将 MCP 服务器提供的工具注册到工具注册表中，
    /// 工具名称格式为 `mcp__{server_name}__{tool_name}`，
    /// 以便与内置工具区分，并在执行时路由到正确的 MCP 服务器。
    ///
    /// v1.0.477（方案 A）：本方法为 **eager 注册** —— 工具立即进活跃表并对模型可见，
    /// 同时登记为「已展开」。用于模型/用户实际用到该服务器的场景（按需冷启动、
    /// 技能安装的 MCP）。会话启动/刷新时的批量注册改走
    /// [`Self::register_mcp_tools_deferred`]（只进目录，不占每轮 token）。
    pub fn register_mcp_tool(&self, tool: McpTool, server_name: String) {
        let registered = Self::build_mcp_tool(&tool, &server_name);
        let key = crate::types::sanitize_tool_name(&server_name);
        let name = registered.name.clone();

        // 重复注册与真冲突都由 activate_mcp_tools 按「注册名 + 远端名」统一判定，
        // 这里不再提前跳过 —— 提前跳过会把真冲突也一并吞掉。
        self.catalog_merge(&key, &server_name, registered.clone());
        self.activate_mcp_tools(vec![registered]);
        // eager 注册 = 该服务器在用 → 展开态登记（refresh 后保持可见）
        self.mark_mcp_expanded(&key);

        tracing::debug!("注册 MCP 工具: {} (来自服务器: {})", name, server_name);
    }

    /// 批量注册 MCP 工具
    ///
    /// 将一个 MCP 服务器提供的所有工具注册到工具注册表中。
    pub fn register_mcp_tools(&self, tools: Vec<McpTool>, server_name: &str) {
        for tool in tools {
            self.register_mcp_tool(tool, server_name.to_string());
        }
    }

    /// 按需注册 MCP 工具（v1.0.477 方案 A）：只进服务器目录，不进模型可见清单。
    ///
    /// 与 [`Self::register_mcp_tools`]（eager，立即可见）相对：会话启动 / MCP 刷新时的
    /// 批量注册走本方法。目录里的工具 **schema 不占每轮输入 token**，模型默认只见
    /// `search_tools` 检索工具 + 系统提示词一行服务器清单（[`Self::mcp_servers_section`]）。
    /// 检索命中后 [`Self::expand_mcp_server`] 按服务器整体展开进活跃表（append-only
    /// 尾部追加，不扰动既有工具相对顺序，保 prompt cache 前缀）。
    ///
    /// 已展开过的服务器重复注册（refresh 场景）直接进活跃表 —— 展开态会话内保持。
    pub fn register_mcp_tools_deferred(&self, tools: Vec<McpTool>, server_name: &str) {
        let key = crate::types::sanitize_tool_name(server_name);
        let registered: Vec<Tool> = tools
            .iter()
            .map(|t| Self::build_mcp_tool(t, server_name))
            .collect();
        let count = registered.len();

        // 目录整条替换（refresh 语义：新列表为权威）
        self.mcp_catalog
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                key.clone(),
                McpServerEntry {
                    raw_name: server_name.to_string(),
                    tools: registered.clone(),
                },
            );

        // search_tools 检索工具就位（首个 MCP 服务器进目录时创建一次，
        // 无 MCP 服务器时不存在 —— 不给基线会话增加任何负担）
        if let Err(e) = self.ensure_search_tools_registered() {
            tracing::warn!("注册 search_tools 失败: {}", e);
        }

        // 已展开的服务器：本次刷新后工具照旧可见（会话内保持展开）
        if self.is_mcp_expanded(&key) {
            self.activate_mcp_tools(registered);
        }

        tracing::debug!(
            "MCP 服务器 '{}' 的 {} 个工具进入按需目录（schema 不占每轮 token）",
            server_name,
            count
        );
    }

    /// 按需展开一个 MCP 服务器：目录里的工具整体进活跃表（append-only 尾部追加）。
    ///
    /// 返回 `None` 表示目录中无此服务器；`Some(vec)` 为本次新进入可见清单的工具
    /// （已展开过的服务器返回 `Some(empty)`，为 no-op —— 展开态会话内保持）。
    pub fn expand_mcp_server(&self, server_name: &str) -> Option<Vec<Tool>> {
        let key = crate::types::sanitize_tool_name(server_name);
        let entry = {
            let catalog = self.mcp_catalog.read().unwrap_or_else(|e| e.into_inner());
            catalog.get(&key).cloned()
        }?;
        if self.is_mcp_expanded(&key) {
            return Some(Vec::new());
        }
        let raw = entry.raw_name.clone();
        let total = entry.tools.len();
        let activated = self.activate_mcp_tools(entry.tools);
        self.mark_mcp_expanded(&key);
        tracing::info!(
            "MCP 服务器 '{}' 已按需展开（{} 个工具进入模型清单，共 {} 个）",
            raw,
            activated.len(),
            total
        );
        Some(activated)
    }

    /// 按需目录快照（按 sanitized 服务器名序，字节序确定），供 search_tools 检索用
    pub fn mcp_catalog_snapshot(&self) -> Vec<McpServerEntry> {
        self.mcp_catalog
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// 按需目录中全部 MCP 工具名（含未展开的），供检索/纠错建议/清单用
    pub fn mcp_catalog_tool_names(&self) -> Vec<String> {
        let catalog = self.mcp_catalog.read().unwrap_or_else(|e| e.into_inner());
        let mut names: Vec<String> = Vec::new();
        for entry in catalog.values() {
            for t in &entry.tools {
                names.push(t.name.clone());
            }
        }
        names
    }

    /// MCP 服务器清单段（注入 Tier1）：一行服务器名 + 按需展开用法。
    ///
    /// 只列服务器名（不含工具 schema），行序由 BTreeMap 键序保证；
    /// **展开状态变化不影响本段字节** —— 前缀缓存不因展开而失效。
    /// 无 MCP 服务器时返回空串（基线会话零额外开销）。
    pub fn mcp_servers_section(&self) -> String {
        let catalog = self.mcp_catalog.read().unwrap_or_else(|e| e.into_inner());
        if catalog.is_empty() {
            return String::new();
        }
        let names: Vec<String> = catalog.values().map(|e| e.raw_name.clone()).collect();
        format!(
            "<mcp_servers>\n已启用 MCP 服务器：{}。其工具默认不带完整说明；\
             需要时先 search_tools 检索或按服务器名展开，之后可直接调用。\n\
             </mcp_servers>",
            names.join("、")
        )
    }

    /// 确保 `search_tools` 检索元工具在活跃表中（首个 MCP 服务器进目录时创建一次）
    fn ensure_search_tools_registered(&self) -> ToolResult<()> {
        if self.contains("search_tools") || self.is_deferred("search_tools") {
            return Ok(());
        }
        let tool = Tool::new(
            "search_tools",
            "检索并展开 MCP 服务器工具。MCP 工具默认不加载 schema；需要联网搜索、\
             浏览器等外部能力时，先按关键词检索（或指定 server）展开，之后直接调用。",
            ToolCategory::System,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "能力关键词（web search / browser / fetch）；留空列出全部服务器与工具"},
                "server": {"type": "string", "description": "直接展开指定服务器（填服务器名，跳过检索）"}
            },
            "required": []
        }))
        .with_system_prompt_snippet("检索并按需展开 MCP 服务器工具（需要联网/浏览器等外部能力时先用它）")
        .with_usage_guidelines([
            "schema 下一轮自动加载；本轮先看返回的名字与用途，下一轮按名调用",
            "同一服务器展开一次即可，会话内保持",
        ]);
        self.register(tool)?;
        // v1.0.454 缓存序约定：中途上线的工具追加在可见清单尾部
        self.mark_late_arrival("search_tools");
        self.deferred_generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// 为 MCP 工具推断风险等级。
    ///
    /// 不再把所有外部 MCP 工具一律标为高风险，而是按服务器/工具名与其
    /// 实际行为副作用分级：只读/纯检索降为低风险，浏览器自动化等交互型
    /// 工具为中风险，仅对识别不出的未知第三方服务器保留高风险兜底。
    fn infer_mcp_tool_risk(server_name: &str, tool_name: &str) -> RiskLevel {
        let server = server_name.to_lowercase();
        let tool = tool_name.to_lowercase();

        // 内置记忆：纯键值记忆存取，无破坏性副作用 → 低
        if server == "builtin_memory" {
            return RiskLevel::Low;
        }
        // 内置 SQLite：只读查询与 Schema 检查（描述标明只读）→ 低
        if server == "builtin_sqlite" {
            return RiskLevel::Low;
        }
        // 内置 GitHub：读操作为低，写操作（创建/变更）为中
        if server == "builtin_github" {
            if tool.starts_with("list")
                || tool.starts_with("get")
                || tool.starts_with("search")
                || tool.contains("read")
                || tool.contains("view")
            {
                return RiskLevel::Low;
            }
            return RiskLevel::Medium; // create_issue 等外部写副作用
        }
        // Tavily 网络检索：只读搜索/调研 → 低
        if server.contains("tavily") {
            return RiskLevel::Low;
        }
        // Playwright 浏览器自动化：导航/交互对本地无破坏性，不读写本地文件 → 中
        if server.contains("playwright") {
            if tool.starts_with("browser_") {
                return RiskLevel::Medium;
            }
            // 其余（HTTP 请求 / evaluate JS / 上传文件等）也为中风险
            return RiskLevel::Medium;
        }
        // 兜底：未知第三方 MCP 服务器副作用未知 → 保持高风险，强制用户审批
        RiskLevel::High
    }

    /// 移除指定 MCP 服务器的所有工具
    ///
    /// 根据 `mcp__{server_name}__` 前缀匹配并移除对应的工具。
    /// v1.0.477：同步清理按需目录条目（服务器停用/幽灵清理时不留残余）。
    /// 注意：**保留展开态标记** —— refresh 场景是「注销旧列表 → 重注册新列表」，
    /// 若这里清掉标记，会话中已展开的服务器会在每次刷新后被藏回目录、
    /// 破坏「展开后会话内保持」。真正移除的服务器目录已空，残留标记无害
    /// （`mcp_servers_section` 只列目录里的服务器，`expand_mcp_server` 对
    /// 目录外服务器返回 `None`）。
    pub fn unregister_mcp_tools(&self, server_name: &str) {
        let prefix = format!("mcp__{}__", crate::types::sanitize_tool_name(server_name));
        // 目录条目清理
        let key = crate::types::sanitize_tool_name(server_name);
        self.mcp_catalog
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        let to_remove: Vec<String> = {
            let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
            tools
                .keys()
                .filter(|name| name.starts_with(&prefix))
                .cloned()
                .collect()
        };

        let mut removed = 0usize;
        for name in to_remove {
            let category = {
                let mut tools = self.tools.write().unwrap_or_else(|e| e.into_inner());
                if let Some(tool) = tools.remove(&name) {
                    removed += 1;
                    tracing::debug!("注销 MCP 工具: {}", name);
                    Some(tool.category)
                } else {
                    None
                }
            };
            if let Some(category) = category {
                if let Some(names) = self
                    .category_index
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&category)
                {
                    names.retain(|n| n != &name);
                }
            }
            // v1.0.454：同步清理「中途上线」登记，避免陈旧名残留
            self.unmark_late_arrival(&name);
        }
        if removed > 0 {
            self.bump_tool_list_generation();
        }
    }

    /// 检查工具是否可并发执行
    ///
    /// 对标 isConcurrencySafe 标记。
    /// 可并发的工具（如只读操作）可以与其他工具并行执行，
    /// 不可并发的工具（如写入操作）需要串行独占执行。
    pub fn is_parallelizable(&self, tool_name: &str) -> bool {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(tool_name)
            .map(|t| t.parallelizable)
            .unwrap_or(false)
    }

    /// 记录工具使用（线程安全，无需可变引用）
    ///
    /// 递增工具的使用计数并更新最后使用时间。
    pub fn record_usage(&self, tool_name: &str) {
        if let Some(tool) = self
            .tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(tool_name)
        {
            tool.usage_count.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut last_used) = tool.last_used.lock() {
                *last_used = Some(SystemTime::now());
            }
        }
    }

    /// 获取所有工具的使用统计
    ///
    /// 返回按使用次数降序排列的统计列表。
    pub fn get_usage_stats(&self) -> Vec<ToolUsageStat> {
        let mut stats: Vec<ToolUsageStat> = self
            .tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|tool| {
                let usage_count = tool.usage_count.load(Ordering::Relaxed);
                let last_used = tool.last_used.lock().ok().and_then(|guard| {
                    guard
                        .as_ref()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                });
                ToolUsageStat {
                    name: tool.name.clone(),
                    usage_count,
                    last_used,
                }
            })
            .collect();
        stats.sort_by_key(|b| std::cmp::Reverse(b.usage_count));
        stats
    }

    /// 从配置注册自定义工具
    ///
    /// 遍历自定义工具配置列表，为每个配置创建 Tool 并注册到注册表中。
    /// 自定义工具使用 `ToolCategory::Custom` 分类，并存储命令和参数模板
    /// 以便执行器调用。
    pub fn register_custom_tools(&self, configs: &[CustomToolConfig]) -> ToolResult<()> {
        for config in configs {
            let risk_level = match config.risk_level.as_str() {
                "low" => RiskLevel::Low,
                "medium" => RiskLevel::Medium,
                "high" => RiskLevel::High,
                "dangerous" => RiskLevel::Dangerous,
                _ => RiskLevel::Medium,
            };

            let mut tool = Tool::new(
                &config.name,
                &config.description,
                ToolCategory::Custom("custom".to_string()),
                risk_level,
            )
            .with_parallelizable(config.parallelizable)
            .with_timeout(config.timeout_secs)
            .with_custom_command(&config.command)
            .with_custom_args(config.args.clone());

            if let Some(params) = &config.parameters {
                tool = tool.with_parameters(params.clone());
            }

            // 忽略名称冲突（自定义工具可能重复注册）
            if self.contains(&tool.name) {
                tracing::debug!("自定义工具 '{}' 已注册，跳过重复注册", tool.name);
                continue;
            }

            self.register(tool)?;
            tracing::info!("注册自定义工具: {}", config.name);
        }
        Ok(())
    }

    /// 注册内置工具集
    ///
    /// 注册 SinoCode 的核心内置工具，包括文件操作、命令执行、
    /// 代码分析、Git 操作、网络搜索等。
    pub fn register_builtin_tools(&self) -> ToolResult<()> {
        // ── 文件系统工具 ──
        self.register(
            Tool::new(
                "read_file",
                "读文件（一页 2000 行/256KB，未读完给 next_offset）；图片直接以多模态返回。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "绝对路径（必填）"},
                    "offset": {"type": "integer", "description": "起始行（0-based）"},
                    "limit": {"type": "integer", "description": "行数（默认 2000）"},
                    "with_hashes": {"type": "boolean", "description": "输出每行哈希"}
                },
                "required": []
            }))
            .with_system_prompt_snippet("读取文件内容；改文件前必须先读")
            .with_usage_guidelines([
                "见 [PAGING next_offset=N] 用 offset=N 续读",
                "大文件改用 script 的 tools.read_all(path, max_pages)：自动翻页只回摘要",
                "查特定内容先用 search_files 的 content 定位行号再按范围读",
                "看图片直接 read_file，不要用 script 读字节",
            ]),
        )?;

        // B1：本地保留工具结果的恢复读取（对齐 Reasonix `session_tool_result`）
        // v1.0.405 专项：注册补齐——此前仅有执行实现而无注册，截断提示引导模型
        // 调用的工具在工具清单里不存在（"提示可用但工具缺席"缺陷），现注册。
        // v1.0.440：改延迟工具 —— 只在结果真被截断时才用得到，却要每轮带 319+130
        // token 的 schema。截断提示里已写明工具名，模型照名调用即自动装载。
        self.register(
            Tool::new(
                "read_tool_result",
                "按 tool_call_id 分页读取本地保留的工具完整结果（输出被截断/压缩时用），无需重跑原工具。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "tool_call_id": {"type": "string", "description": "标识符：工具调用 ID，或子代理结论的 UUID（截断/压缩提示中给出）"},
                    "id": {"type": "string", "description": "tool_call_id 的等价别名（子代理结论提示写作 id=\"...\"，二者可互换）"},
                    "page": {"type": "integer", "description": "页码（0-based，默认 0）", "default": 0},
                    "page_size": {"type": "integer", "description": "每页字符数（默认 4000，范围 200-20000）", "default": 4000}
                },
                // 不硬性要求 tool_call_id：可由等价别名 id 提供（见上）。
                // 二者至少给其一，缺失时由 execute_read_tool_result 返回可读错误。
                "required": []
            }))
            .with_system_prompt_snippet("工具输出被截断/子代理结论被压缩时，按 tool_call_id（或别名 id）分页取回完整结果")
            .with_usage_guidelines([
                "仅当结果出现截断/省略提示时用，常规结果勿推测性调用",
                "页码超范围会返回提示，减小 page 或核对 tool_call_id"
            ])
            .with_deferred(),
        )?;

        // v1.0.655：write_file 收编进 edit_file（统一写文件工具）。
        // 原 write_file 的全文覆盖/新建语义保留为 edit_file 的 content 参数形态；
        // write_file 作为别名经 resolve_tool_name 改写到 edit_file，历史会话回放、
        // permissions.json、插件 matcher 里的 write_file 条目继续生效。
        // session_202612111714464680002 的占位循环修复：写文件是审计/修复工作流
        // 的刚需路径，必须常驻核心集（edit_file 本身即在核心集，合并后语义不变）。

        self.register(
            Tool::new(
                "edit_file",
                "写文件：新建、全文覆盖、或查找替换（局部编辑）。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径；file_path/path/file 任一即可"},
                    "path": {"type": "string", "description": "file_path 的别名"},
                    "file": {"type": "string", "description": "file_path 的别名"},
                    "content": {"type": "string", "description": "【新建/全文覆盖】完整文件内容（与 old_str/new_str/edits 互斥）"},
                    "edits": {
                        "type": "array",
                        "description": "【批量查找替换】与 old_str/new_str 二选一：多条对原文件匹配、唯一不重叠，全部校验通过后原子写入；同文件多处不相邻改动优先用本参数",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_str": {"type": "string", "description": "旧内容（逐字，唯一）"},
                                "new_str": {"type": "string", "description": "新内容（删除传空串 \"\"）"},
                                "start_line": {"type": "integer", "description": "1-based 行号（多匹配时缩范围）"},
                                "replace_all": {"type": "boolean", "description": "替换所有匹配（默认 false）"}
                            },
                            "required": ["old_str", "new_str"]
                        }
                    },
                    "old_str": {"type": "string", "description": "【查找替换】单编辑旧内容（与 edits 二选一；逐字唯一）"},
                    "new_str": {"type": "string", "description": "【查找替换】单编辑新内容（与 edits 二选一；删除传空串 \"\"）"},
                    "start_line": {"type": "integer", "description": "1-based 行号（多匹配时缩范围）"},
                    "replace_all": {"type": "boolean", "description": "替换所有匹配（默认 false）"},
                    "then_run": {"type": "object", "description": "写后立即执行的命令（可选）", "properties": {"command": {"type": "string", "description": "命令"}, "timeout_ms": {"type": "integer", "description": "超时毫秒"}}}
                },
                // required 只锁 file_path：content 与 old_str/new_str/edits 是三种
                // 互斥形态，由 anyOf 做「三者至少给其一」的软校验，执行器侧再做
                // 完整校验并给教学报错（冲突/缺参各给正确形态示例）。
                // anyOf 在部分 provider 网关支持不稳时退化为「只强制 file_path」，
                // 不引入新的失败路径——执行器教学报错兜底。
                "required": ["file_path"],
                "anyOf": [
                    {"required": ["content"]},
                    {"required": ["old_str", "new_str"]},
                    {"required": ["edits"]}
                ]
            }))
            .with_usage_guidelines([
                "新建/全文覆盖用 content（完整文件内容）；局部修改用 old_str + new_str 或 edits[]，二者与 content 互斥",
                "多处不相邻改动用一次 edits[]，勿发多次；每条对**原文件**匹配、唯一且不重叠，相邻/重叠合并成一条",
                "old_str 逐字一致（缩进/空白/换行），唯一前提下尽量短；失配先重读文件，勿猜空白",
                "单编辑用 old_str + new_str，批量只填 edits[]，两形态不混用",
                "匹配依次尝试精确/LF-CRLF/NFKC 模糊/空白容忍/字符级近似（结果标注 [近似匹配]），命中后用 diff 确认",
                "0 匹配时提示给出「可直接使用的 old_str」代码块：逐字复制，勿凭记忆重写",
                "删除内容传 new_str 空串，不要省略",
                "全文覆盖前先 read_file 确认现有内容，防止误删"
            ]),
        )?;

        // 删除/移动/复制不设专用工具：run_command（rm/mv/cp、Remove-Item/Move-Item/Copy-Item）覆盖

        self.register(
            Tool::new(
                "search_files",
                "双模式搜索：pattern glob 匹配文件名；content ripgrep 搜内容。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "【检索目标】glob 文件名模式，如 **/*.rs、*.toml（裸 *.rs 亦匹配任意层级）"},
                    "path": {"type": "string", "description": "搜索根目录（默认工作目录）"},
                    "content": {"type": "string", "description": "【检索目标】ripgrep 正则；提供后切为内容搜索"},
                    "grep": {"type": "string", "description": "content 别名（兼容）"},
                    "file_pattern": {"type": "string", "description": "【仅过滤器】限定文件 glob（别名 include/glob），仅 content 时有意义，不能替代 pattern/content"},
                    "case_insensitive": {"type": "boolean", "description": "内容搜索忽略大小写（-i）", "default": false}
                }
            }))
            .with_system_prompt_snippet("glob 找文件 / ripgrep 搜内容（自动忽略 .git/node_modules/target，尊重 .gitignore）；不确定改哪个文件时先用")
            .with_usage_guidelines([
                "结果过多用 path / file_pattern 缩小范围，避免全仓库扫描",
                "正则非法会自动按字面量重试，无需自行转义"
            ]),
        )?;

        // ── 命令执行工具 ──
        self.register(
            Tool::new(
                "run_command",
                "执行 shell 命令（git/cargo/npm/pytest 等），支持后台与超时转后台；文件/目录删除移动复制也用本工具，内容编辑用 edit_file。OS/shell 以「环境信息」段为准。",
                ToolCategory::Command,
                RiskLevel::High,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "命令"},
                    "cwd": {"type": "string", "description": "工作目录"},
                    "timeout_ms": {"type": "integer", "description": "前台时限（毫秒），上限 28800000（8 小时）；到点命令转后台继续运行不终止，每 60s 自动查进度。长任务（编译/装依赖/测试/科学计算）直接省略即默认 8 小时，不要传小值"},
                    "run_in_background": {"type": "boolean", "description": "后台运行，返回进程 ID", "default": false},
                    "timeout_to_background": {"type": "boolean", "description": "超时后自动转后台", "default": false},
                    "verify": {"type": "string", "description": "可选只读回读命令；主命令成功后执行，与 expect 比对"},
                    "expect": {"type": "string", "description": "verify 输出应含的子串；不匹配判失败"}
                },
                "required": ["command"]
            }))
            .with_parallelizable(false) // 可能有副作用，需串行
            .with_timeout(300)
            .with_usage_guidelines([
                "删除/移动前先 search_files 确认路径；批量/递归用 shell 语法，勿逐文件循环调用",
                "命令由「环境信息」的 Shell 直接执行（Windows 默认 Git Bash，可在设置切 PowerShell）：勿再嵌套一层同壳调用（外层会展开 $变量）；字面 $ 用单引号",
                "后台命令别把输出管道给 tail/head（进程退出前日志为空，读它只会空转）；要看进度用 job_output，省略管道",
                "同一 target 下不要并发跑两个 cargo 编译/测试：抢 build lock 会互相阻塞（实测两轮都卡在 Blocking waiting for file lock）",
            ])
            .with_output_schema(serde_json::json!({
                "type": "object",
                "properties": {
                    "exit_code": {"type": ["integer", "null"], "description": "进程退出码；转入后台时为 null"},
                    "wall_time_ms": {"type": "integer", "description": "前台等待耗时（毫秒）"},
                    "truncated": {"type": "boolean", "description": "返回给模型的输出是否被截断"},
                    "full_output_path": {"type": ["string", "null"], "description": "完整输出落盘路径；truncated 为 true 时可用 read_file 分页取回"},
                    "background": {"type": "boolean", "description": "是否已转入后台继续执行"}
                },
                "required": ["exit_code", "wall_time_ms", "truncated", "background"]
            })),
        )?;

        // ── 网络工具（v1.0.440：延迟加载）──
        // 绝大多数会话完全不联网，却要每轮带上 180 / 311 token 的 schema。
        // 改为延迟：模型需要联网时按名字调用，自动装载后照常使用。
        self.register(
            Tool::new(
                "web_search",
                "搜索互联网内容。国内自动优先 Bing，失败降级 DuckDuckGo。",
                ToolCategory::Network,
                RiskLevel::Medium,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "搜索查询"},
                    "num": {"type": "integer", "description": "结果数量", "default": 5}
                },
                "required": []
            }))
            .with_system_prompt_snippet("搜索互联网（需要查最新资料/文档时用）")
            .with_deferred(),
        )?;

        self.register(
            Tool::new(
                "web_fetch",
                "抓取指定 URL 的网页正文（HTML 自动转 Markdown）。与 web_search 配合：先搜索定位，再抓取页面。",
                ToolCategory::Network,
                RiskLevel::Medium,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "目标 URL（仅 http/https）"},
                    "format": {"type": "string", "enum": ["markdown", "text", "raw"], "description": "默认 markdown；raw 返回未处理原文", "default": "markdown"},
                    "max_length": {"type": "integer", "description": "返回最大字符数", "default": 50000}
                },
                "required": ["url"]
            }))
            .with_system_prompt_snippet("抓取指定 URL 的网页正文（配合 web_search 用）")
            .with_usage_guidelines([
                "先用 web_search 找到来源链接，再用 web_fetch 抓取原文",
                "页面过大时调小 max_length，或改用 text 格式"
            ])
            .with_deferred(),
        )?;

        self.register(
            Tool::new(
                "todo_write",
                "管理任务列表，追踪多步骤任务进度。",
                ToolCategory::ProjectManagement,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 无副作用，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "description": "任务数组（必填）；每条任务字段写在元素对象里，不要提到最外层",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string", "description": "任务描述（推荐）"},
                                "description": {"type": "string", "description": "content 别名"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "completed"], "description": "状态"},
                                "priority": {"type": "string", "enum": ["high", "medium", "low"], "description": "优先级"},
                                "verify": {"type": "string", "description": "可选验证命令；标 completed 时检查历史是否有其成功结果"},
                                "expect": {"type": "string", "description": "verify 输出应含的子串（可选）"}
                            }
                        }
                    },
                    "merge": {"type": "boolean", "description": "合并到现有列表（默认 false=全量替换）"}
                },
                "required": ["todos"]
            }))
            // 保留 canonical 形态示例：实测模型易把字段写到最外层致 `todos is required` 失败。
            .with_usage_guidelines([
                "必须写成 {\"todos\": [{\"content\": \"描述\", \"status\": \"pending\", \"priority\": \"high\"}]}：字段在数组【元素】内",
                "常见错误：content/status 写在最外层；整批替换 merge:false，追加/改单项 merge:true（content 与已有条目一致，改写请用 merge:false 提交完整清单）",
            ]),
        )?;

        self.register(
            Tool::new(
                "list_directory",
                "列出目录内容；path 省略时默认项目根目录。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "目录路径（可省略，默认项目根目录）"},
                    "recursive": {"type": "boolean", "description": "递归子目录（默认 false）。递归时自动剪枝 node_modules/target/.git 等并超 1500 项截断——了解项目结构直接 recursive=true，无需逐层展开", "default": false}
                },
                "required": []
            }))
            .with_system_prompt_snippet("列出目录文件/子目录；recursive=true 一次拿到项目结构骨架（自动忽略依赖/构建目录）")
            .with_usage_guidelines([
                "了解项目整体结构用 recursive=true；定位具体文件优先用 search_files"
            ])
            // v1.0.492：移入延迟池——基础探索优先用 search_files/read_file 定位，
            // list_directory 低频；其 schema 不再每轮携带，名字仍在延迟索引中，
            // 模型需要时按名调用即自动装载，功能不变。
            .with_deferred(),
        )?;

        // v1.0.440：以下全部为「延迟工具」—— 低频、但一旦需要就不可或缺。
        // 它们注册进延迟池，不进模型可见清单，schema 不占每轮输入 token。
        //
        // 之所以现在能无条件注册（不再分「核心 / 仅 GUI」两套路径），
        // 正是因为延迟池不占上下文：即使某个入口没接线（如 CLI 未注入
        // session_history_searcher），最坏情况也只是**调用时**报错，
        // 而不是平白让模型每轮多背几百 token 的必败工具 schema。

        // ── script 工具（R13-P3）──
        //
        // 受限脚本执行器：让模型在沙箱内批量调用工具并过滤输出，
        // 只把摘要交给模型（移植自 pi codemode 的核心思想）。
        // 定义见 script::host::build_tool。
        //
        // 它是全部工具里最占地方的一个（schema 1079 + 指南 434 ≈ 1513 token），
        // 却只在「批量调用 / 过滤大输出」时才用得上 —— 延迟加载的首选对象。
        self.register(crate::script::host::build_tool().with_deferred())?;

        // 会话历史工具：无条件注册为延迟工具（此前仅 GUI 注册，CLI 完全没有）。
        // 见 register_session_tools —— 该方法保留仅为兼容既有调用方。
        self.register_session_tools()?;
        // LSP 代码导航：只读四操作（定义/引用/实现/悬浮），延迟池；
        // 默认配置关闭，未配置语言服务器时调用返回 LSP_UNAVAILABLE。
        self.register_lsp_tool()?;
        // 子代理工具：无条件注册为延迟工具（CLI 与 GUI 都已接线）。
        self.register_subagent_tools()?;
        // 子代理控制工具：真正执行在 AgentLoop 层（SubagentManager 只在 core）。
        self.register_subagent_control_tools()?;
        // 目标工具：执行在 AgentLoop 层，复用 root_goal + GoalCondition。
        self.register_goal_tools()?;
        // 持久化记忆工具：无条件注册为延迟工具（真正执行在 agent 层拦截分派）。
        self.register_memory_tools()?;
        // 后台作业控制：复用执行器已有的后台进程表，延迟池。
        self.register_job_tools()?;
        // 附件取回：图片卸载的唯一恢复入口，延迟池。
        self.register_attachment_tools()?;
        // MCP 资源：客户端已有 resources/list|read，但此前没有模型可见工具；
        // 对标 DSH 的 list_mcp_resources / read_mcp_resource，进延迟池不占每轮 token。
        self.register_mcp_resource_tools()?;
        // ask_user 的 schema 广告：真正执行在 AgentLoop 元工具层（有用户输入通道
        // 时才会拦截）；这里只让模型看到参数，含 timed 模式的 timeout_secs。
        self.register_ask_user_tool()?;
        // 计划模式：呈交计划并请求批准（延迟池；仅计划模式提示会引导调用）。
        self.register_exit_plan_mode_tool()?;
        // 定时任务改为按需 Skill（skills/scheduled-tasks/SKILL.md）：不再注册 5 个
        // schedule_* 工具，避免常驻 `<deferred_tools>` 索引和 schema 装载成本。
        // 创建任务的自然语言由 Skill 指导模型使用 GUI 面板 / TUI / REPL 原生命令。
        // worktree：把当前会话移入隔离工作树（复用 /batch 的目录约定），延迟池。
        self.register_worktree_tools()?;
        // 持久终端：会话级 PTY，命令间保持 cwd/env，延迟池。
        self.register_terminal_tools()?;

        tracing::info!(
            "已注册 {} 个内置工具（其中 {} 个为延迟工具，不占每轮上下文）",
            self.count(),
            self.deferred_catalog().len()
        );
        Ok(())
    }

    /// 注册 MCP 资源工具（对标 DSH `list_mcp_resources` / `read_mcp_resource`）
    ///
    /// 客户端层的 `list_resources` / `read_resource` 早已存在，但此前没有任何
    /// 模型可见工具能触达它们（零调用）。这里只登记元数据；真正的执行复用
    /// 执行器的 `mcp_clients`，与 `search_tools` / `list_mcp_servers` 同构。
    /// 两者都是只读能力，进延迟池，不增加 Tier1 前缀字节。
    pub fn register_mcp_resource_tools(&self) -> ToolResult<()> {
        if self.contains("list_mcp_resources")
            || self.is_deferred("list_mcp_resources")
            || self.contains("list_mcp_resource_templates")
            || self.is_deferred("list_mcp_resource_templates")
        {
            return Ok(());
        }
        self.register(
            Tool::new(
                "list_mcp_resources",
                "列出已连接 MCP 服务器暴露的资源（uri / 名称 / MIME 类型），支持 cursor 分页。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string", "description": "可选：只看指定 MCP 服务器的资源"},
                    "cursor": {"type": "string", "description": "可选：上一页返回的 nextCursor，需配合 server 使用"}
                },
                "required": []
            }))
            .with_system_prompt_snippet("列出 MCP 资源（需要读取服务器提供的文档/数据时）")
            .with_usage_guidelines([
                "先用本工具拿到资源 uri，再用 read_mcp_resource 读取内容",
                "结果带 nextCursor 时，原样传回 cursor 并带上同一 server 即可取下一页",
                "未连接 MCP 服务器时返回空列表",
            ])
            .with_deferred(),
        )?;

        self.register(
            Tool::new(
                "list_mcp_resource_templates",
                "列出已连接 MCP 服务器暴露的资源 URI 模板（uriTemplate），支持 cursor 分页。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string", "description": "可选：只看指定 MCP 服务器的资源模板"},
                    "cursor": {"type": "string", "description": "可选：上一页返回的 nextCursor，需配合 server 使用"}
                },
                "required": []
            }))
            .with_system_prompt_snippet("列出 MCP 资源 URI 模板（资源按参数化 uri 提供时）")
            .with_usage_guidelines([
                "模板是 RFC 6570 形式的 uriTemplate，按模板填参数得到 uri 再用 read_mcp_resource 读取",
                "结果带 nextCursor 时，原样传回 cursor 并带上同一 server 即可取下一页",
            ])
            .with_deferred(),
        )?;

        self.register(
            Tool::new(
                "read_mcp_resource",
                "按 uri 读取 MCP 资源内容（文本或 base64 blob）。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "uri": {"type": "string", "description": "资源 uri，来自 list_mcp_resources"},
                    "server": {"type": "string", "description": "可选：指定 MCP 服务器（多服务器有同名 uri 时）"}
                },
                "required": ["uri"]
            }))
            .with_system_prompt_snippet("读取 MCP 资源内容（uri 来自 list_mcp_resources）")
            .with_deferred(),
        )?;
        Ok(())
    }

    /// 注册 `ask_user` 的 schema 广告（对标 DSH `ask_user_question`）。
    ///
    /// 执行仍在 AgentLoop 元工具层：`impl_step` 在检测到本工具且存在用户输入
    /// 通道时直接拦截；注册表条目只负责让模型在 `<deferred_tools>` 里看到
    /// `question` / `options` / `timeout_secs`，不产生第二次执行。
    pub fn register_ask_user_tool(&self) -> ToolResult<()> {
        if self.contains("ask_user") || self.is_deferred("ask_user") {
            return Ok(());
        }
        self.register(
            Tool::new(
                "ask_user",
                "向用户提问并等待回答；带 timeout_secs 时超时返回 pending 结果并继续。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "要问用户的问题"},
                    "options": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "可选：候选答案"
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "description": "可选：等待秒数；超时后返回 pending 结果，问题仍可稍后回答"
                    }
                },
                "required": ["question"]
            }))
            .with_system_prompt_snippet("向用户提问（需要用户决策时；可设 timeout_secs 限时）")
            .with_deferred(),
        )
    }

    /// 注册 `exit_plan_mode` 的 schema 广告（对标 DSH plan-mode 的 `exit_plan_mode`）。
    ///
    /// 执行在 AgentLoop 元工具层：`step_decide` 的计划模式分支拦截本调用，
    /// 经用户确认通道征询「批准执行 / 继续规划」，批准才退出计划模式并把计划
    /// 正文交回模型正常循环执行。注册表条目只负责让模型知道该工具与参数。
    pub fn register_exit_plan_mode_tool(&self) -> ToolResult<()> {
        if self.contains("exit_plan_mode") || self.is_deferred("exit_plan_mode") {
            return Ok(());
        }
        self.register(
            Tool::new(
                "exit_plan_mode",
                "计划模式下呈交计划并请求用户批准；批准后退出计划模式开始执行。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "plan": {
                        "type": "string",
                        "description": "计划正文（markdown）：要改的文件、每处怎么改、如何验证、风险与回滚"
                    }
                },
                "required": ["plan"]
            }))
            .with_system_prompt_snippet("计划模式下呈交计划并请求批准（调研完成后再调用）")
            .with_deferred(),
        )
    }

    /// 注册定时任务工具（对标 DSH schedule_create/edit/list/view）。
    ///
    /// 执行在 AgentLoop 层，写入宿主共享的 `TaskScheduler`；注册表只负责
    /// schema 广告。全部进延迟池，不占每轮 token。
    pub fn register_schedule_tools(&self) -> ToolResult<()> {
        let tools = [
            (
                "schedule_create",
                "登记一个定时任务（cron / interval / delay_secs 三选一）。",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "任务名称"},
                        "command": {"type": "string", "description": "到点执行的提示词或斜杠命令"},
                        "cron": {"type": "string", "description": "简化 cron：分 时 日 月 周"},
                        "interval": {"type": "string", "description": "固定间隔，如 5m / 1h"},
                        "delay_secs": {"type": "integer", "description": "一次性延迟秒数"}
                    },
                    "required": ["name", "command"]
                }),
                "登记定时任务（仅 REPL 有执行端）",
            ),
            (
                "schedule_list",
                "列出当前已登记的定时任务。",
                serde_json::json!({"type": "object", "properties": {}, "required": []}),
                "列出定时任务",
            ),
            (
                "schedule_view",
                "按 id 查看一个定时任务的详情。",
                serde_json::json!({
                    "type": "object",
                    "properties": {"id": {"type": "string", "description": "任务 ID"}},
                    "required": ["id"]
                }),
                "查看定时任务详情",
            ),
            (
                "schedule_edit",
                "修改定时任务名称/命令/启用状态（调度表达式不可变）。",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "description": "任务 ID"},
                        "name": {"type": "string"},
                        "command": {"type": "string"},
                        "enabled": {"type": "boolean"}
                    },
                    "required": ["id"]
                }),
                "修改定时任务",
            ),
            (
                "schedule_cancel",
                "按 id 取消定时任务。",
                serde_json::json!({
                    "type": "object",
                    "properties": {"id": {"type": "string", "description": "任务 ID"}},
                    "required": ["id"]
                }),
                "取消定时任务",
            ),
        ];
        for (name, description, parameters, hint) in tools {
            if self.contains(name) || self.is_deferred(name) {
                continue;
            }
            self.register(
                Tool::new(name, description, ToolCategory::System, RiskLevel::Low)
                    .with_parallelizable(false)
                    .with_parameters(parameters)
                    .with_system_prompt_snippet(hint)
                    .with_deferred(),
            )?;
        }
        Ok(())
    }

    /// 注册 worktree 工具（对标 DSH enter_worktree / exit_worktree）。
    ///
    /// 执行在 AgentLoop 层：换根同时切 project_root 与 executor 工作目录。
    /// 注册表只负责 schema 广告，三个工具都进延迟池。
    pub fn register_worktree_tools(&self) -> ToolResult<()> {
        let tools = [
            (
                "enter_worktree",
                "把当前会话移入独立的 git worktree（从 HEAD 创建），后续工具在该目录执行。",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "工作树名称（字母数字与 - _ . +）"}
                    },
                    "required": ["name"]
                }),
                "进入隔离工作树（改动保留）",
            ),
            (
                "exit_worktree",
                "退出当前工作树，返回原项目目录（工作树内容不删除）。",
                serde_json::json!({"type": "object", "properties": {}, "required": []}),
                "退出隔离工作树并返回原目录",
            ),
            (
                "worktree_list",
                "列出当前仓库的 git worktree，并标出会话所在工作树。",
                serde_json::json!({"type": "object", "properties": {}, "required": []}),
                "列出 git worktree",
            ),
        ];
        for (name, description, parameters, hint) in tools {
            if self.contains(name) || self.is_deferred(name) {
                continue;
            }
            self.register(
                Tool::new(name, description, ToolCategory::System, RiskLevel::Medium)
                    .with_parallelizable(false)
                    .with_parameters(parameters)
                    .with_system_prompt_snippet(hint)
                    .with_deferred(),
            )?;
        }
        Ok(())
    }

    /// 注册持久终端工具（对标 DSH terminal_open/send/read/close/list/signal）。
    ///
    /// 真实执行在 ToolExecutor 的 PTY 会话表；沙箱由 core 的 hooks_sandbox
    /// 把 open/send 映射为 CommandExecute 后统一裁决。
    pub fn register_terminal_tools(&self) -> ToolResult<()> {
        let tools = [
            (
                "terminal_open",
                "打开一个持久 shell 会话（cwd/env 跨命令保持），返回会话 id。",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "可选：会话显示名"},
                        "shell": {"type": "string", "description": "可选：shell 路径，缺省系统默认"},
                        "rows": {"type": "integer", "description": "终端行数，默认 24"},
                        "cols": {"type": "integer", "description": "终端列数，默认 80"}
                    },
                    "required": []
                }),
                "打开持久终端会话",
            ),
            (
                "terminal_send",
                "向持久终端写入一段输入（可含换行），返回这段时间的新输出。",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "description": "会话 id"},
                        "input": {"type": "string", "description": "写入 stdin 的文本"},
                        "wait_ms": {"type": "integer", "description": "等待输出的毫秒数，默认 800"},
                        "include_in_context": {"type": "boolean", "description": "默认 true。设为 false 时输出仍写入终端缓冲（可用 terminal_read 读取），但返回给模型的只是极简回执——对标用户侧 !!@ 的「不喂给模型」语义"}
                    },
                    "required": ["id", "input"]
                }),
                "向持久终端发送输入",
            ),
            (
                "terminal_read",
                "读取持久终端自上次 send/read 以来的增量输出。",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "description": "会话 id"},
                        "limit_bytes": {"type": "integer", "description": "最多读取字节数，默认 8000"}
                    },
                    "required": ["id"]
                }),
                "读取持久终端输出",
            ),
            (
                "terminal_close",
                "关闭持久终端并回收 shell 进程。",
                serde_json::json!({
                    "type": "object",
                    "properties": {"id": {"type": "string"}},
                    "required": ["id"]
                }),
                "关闭持久终端",
            ),
            (
                "terminal_list",
                "列出当前会话的持久终端。",
                serde_json::json!({"type": "object", "properties": {}, "required": []}),
                "列出持久终端会话",
            ),
            (
                "terminal_signal",
                "向持久终端前台进程发送 Ctrl-C。",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "signal": {"type": "string", "description": "interrupt / ctrl-c"}
                    },
                    "required": ["id"]
                }),
                "向持久终端发送中断信号",
            ),
        ];
        for (name, description, parameters, hint) in tools {
            if self.contains(name) || self.is_deferred(name) {
                continue;
            }
            self.register(
                Tool::new(name, description, ToolCategory::System, RiskLevel::Medium)
                    .with_parallelizable(false)
                    .with_parameters(parameters)
                    .with_system_prompt_snippet(hint)
                    .with_deferred(),
            )?;
        }
        Ok(())
    }

    /// 注册会话历史工具（v1.0.440 改为延迟工具，无条件注册）
    ///
    /// 历史沿革：v1.0.405 曾把这两个工具做成「按需注册 —— 只有 GUI 能注册」，
    /// 理由是它们依赖 ToolContext 注入的 SessionHistorySearcher，未接线的入口
    /// （CLI/server/headless）"注册即必败"。这个理由在**工具每轮都占上下文**
    /// 的前提下成立，但代价是 CLI 用户永远没有会话历史工具。
    ///
    /// v1.0.440：既然改成了延迟工具（不占上下文），"注册即必败"的顾虑就不存在
    /// 了 —— 未接线入口最坏只是**调用时**报错，不影响其它任何东西。
    /// 于是这里可以无条件注册，CLI 与 GUI 一视同仁（CLI 的 searcher 也已接线）。
    ///
    /// 对已存在的同名工具跳过（活跃表或延迟池任一命中即跳过），重复调用安全。
    pub fn register_session_tools(&self) -> ToolResult<()> {
        fn register_or_skip(registry: &ToolRegistry, tool: Tool) -> ToolResult<()> {
            if registry.contains(&tool.name) || registry.is_deferred(&tool.name) {
                tracing::debug!("会话工具 '{}' 已注册，跳过", tool.name);
                return Ok(());
            }
            registry.register(tool)
        }
        // ── 会话历史持久化搜索 ──
        register_or_skip(
            self,
            Tool::new(
                "list_sessions",
                "列出最近历史会话（id、标题、时间、消息条数），先定位会话 ID 再读历史。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "description": "最多返回条数（默认 10）", "default": 10}
                }
            }))
            .with_system_prompt_snippet("列出历史会话（要回看以前某次对话时用）")
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "read_session_history",
                "读取历史会话消息，支持角色过滤与分页；不指定 session_id 时读最新活跃会话。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "session_id": {"type": "string", "description": "会话 ID（来自 list_sessions），不填读最新"},
                    "scope": {"type": "string", "enum": ["messages","events","all"], "description": "messages=工作视图（可能已压缩）；events=原文；all=优先 events（默认）", "default": "all"},
                    "role_filter": {"type": "string", "enum": ["user","assistant","tool","system"], "description": "只看某角色"},
                    "from_offset": {"type": "integer", "description": "起始条目（0-based）", "default": 0},
                    "count": {"type": "integer", "description": "条数（默认 30，最大 100）", "default": 30},
                    "max_fallback_sessions": {"type": "integer", "description": "不指定 session_id 时最多回溯几个会话（默认 3）", "default": 3}
                }
            }))
            .with_system_prompt_snippet("读取某个历史会话的消息（配合 list_sessions 用）")
            .with_deferred(),
        )?;

        tracing::debug!("会话历史工具（list_sessions / read_session_history）已在延迟池就位");
        Ok(())
    }

    /// 注册 LSP 代码导航工具（延迟池）。
    ///
    /// 只读四操作：goToDefinition / findReferences / goToImplementation / hover。
    /// 需要 `[lsp]` 配置段（`ToolContext::lsp`）；未启用或语言服务器未配置时
    /// 调用返回 `LSP_UNAVAILABLE`，不影响其他工具。
    pub fn register_lsp_tool(&self) -> ToolResult<()> {
        if self.contains("lsp") || self.is_deferred("lsp") {
            return Ok(());
        }
        self.register(
            Tool::new(
                "lsp",
                "LSP 代码导航（只读）：跳转定义/查引用/查实现/悬停类型；需配置语言服务器。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "operation": {
                        "type": "string",
                        "enum": ["goToDefinition", "findReferences", "goToImplementation", "hover"],
                        "description": "操作：goToDefinition / findReferences / goToImplementation / hover"
                    },
                    "file_path": {"type": "string", "description": "文件绝对路径（必填）"},
                    "line": {"type": "integer", "description": "行号（1-based）"},
                    "column": {"type": "integer", "description": "列号（1-based，默认 1）", "default": 1},
                    "language": {"type": "string", "description": "语言标识（可选，用于选择语言服务器；缺省按扩展名推断）"}
                },
                "required": ["operation", "file_path", "line"]
            }))
            .with_system_prompt_snippet("LSP 代码导航：operation（goToDefinition/findReferences/goToImplementation/hover）+ file_path + line（1-based）")
            .with_usage_guidelines([
                "查符号定义/引用/实现/悬停类型时用；先 read_file 或 search_files 定位行号再调用",
                "需要用户在 config.toml 配置 [lsp] enabled = true 与 [[lsp.servers]]；未配置会返回 LSP_UNAVAILABLE"
            ])
            .with_deferred(),
        )?;
        tracing::debug!("LSP 工具（lsp）已在延迟池就位");
        Ok(())
    }

    /// 注册并行子代理工具（v1.0.440 改为延迟工具，无条件注册）
    ///
    /// run_subagents_parallel 的真正执行在 agent 层的 SubagentManager
    /// （agent/ 拦截后分派），tools crate 内仅有"子代理管理器未初始化"
    /// 的失败存根。
    ///
    /// ⚠️ 更正一处长期错误注释：旧注释称"CLI/server/headless 未接线"，
    /// 实际 `sinocode-cli/src/main.rs` 的 `create_subagent_manager()` 一直在
    /// 调用本方法，CLI 用户从来都有这个工具；真正没接线的是 server/headless。
    /// v1.0.440 起无条件注册为延迟工具，不再分入口。
    ///
    /// 对已存在的同名工具跳过，重复调用安全。
    pub fn register_subagent_tools(&self) -> ToolResult<()> {
        if self.contains("run_subagents_parallel") || self.is_deferred("run_subagents_parallel") {
            tracing::debug!("子代理工具 'run_subagents_parallel' 已注册，跳过");
            return Ok(());
        }
        self.register(
            Tool::new(
                "run_subagents_parallel",
                "并行派发独立子代理并汇总结果；只读探索用 explore，读写用 general，规划用 plan。",
                ToolCategory::System,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(600)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "tasks": {
                         "type": "array",
                         "description": "子任务数组（单批最多 4 个，超出分批）",
                        "items": {
                            "type": "object",
                            "properties": {
                                "prompt": {"type": "string", "description": "具体任务指令"},
                                "description": {"type": "string", "description": "任务简短描述"},
                                "agent_type": {"type": "string", "enum": ["explore", "general", "plan"], "description": "explore=只读搜索，general=可读写（默认），plan=规划", "default": "general"},
                                "depends_on": {
                                    "type": "array",
                                    "items": {"type": "integer"},
                                    "description": "依赖的同批任务序号（1-based，前置失败则跳过）；不填=立即并行"
                                }
                            },
                            "required": ["prompt"]
                        }
                    }
                },
                "required": ["tasks"]
            }))
            // v1.0.449：延迟索引里补上必填参数形状。此前只给「何时用」，模型看不到
            // schema，首次调用常写成顶层 prompt（漏包 tasks）而失败。
            .with_system_prompt_snippet(
                "并行派发独立子代理；tasks=[{prompt, description, agent_type=explore/general/plan, depends_on=[序号]}]，depends_on 用同批 1-based 序号",
            )
            .with_usage_guidelines([
                "任务按区域切分、互不重叠，写操作各管不同文件；一批跑完再派下一批",
                "有先后顺序用 depends_on 声明（如 2 依赖 1），不要塞进同一个 prompt",
            ])
            // v1.0.449 曾移入延迟池；v1.0.647 提回核心集：session_202612111714464680002
            // 实证——系统提示词 SUBAGENT_PARALLEL_SECTION 教模型「一次性派发」，但
            // 工具本体停在延迟池、不进模型可见 tools 数组，模型连续 15+ 轮在
            // reasoning 里计划派发、实际只发出 echo 占位。提示词与工具暴露必须
            // 同表，否则「教模型调用不存在的工具」。
        )?;
        tracing::info!("已注册子代理工具 run_subagents_parallel");

        // 注：script 工具**不在此处**注册 —— 本函数依赖 GUI 注入的子代理管理器，
        // CLI/server 不会调用它。script 属无条件内置工具，
        // 注册点在 register_builtin_tools（见该函数末尾）。

        Ok(())
    }

    /// 注册持久化记忆工具（v1.0.448 新增）
    ///
    /// `memory_search` / `memory_save` 让模型能**主动**检索与写入跨会话长期记忆，
    /// 与既有的「每轮按用户消息 FTS5 自动注入」「任务结束自动沉淀」互补 ——
    /// 此前模型在对话中完全无法读写持久化记忆。
    ///
    /// 两者的真正执行在 agent 层（agent/ 拦截后经 `persistent_memory` 句柄分派），
    /// tools crate 内不持有记忆存储，故这里只登记元数据。行为对齐
    /// [`Self::register_session_tools`]：注册为**延迟工具**，靠 `system_prompt_snippet`
    /// 进入延迟工具索引，避免每轮占用输入 token。
    ///
    /// 两者均标记 `parallelizable(false)`，确保恒在串行组、经 agent 层拦截分派
    /// （并发组直接调 executor，而 executor 内没有这两个工具的分派实现）。
    ///
    /// 对已存在的同名工具跳过，重复调用安全。
    pub fn register_memory_tools(&self) -> ToolResult<()> {
        fn register_or_skip(registry: &ToolRegistry, tool: Tool) -> ToolResult<()> {
            if registry.contains(&tool.name) || registry.is_deferred(&tool.name) {
                tracing::debug!("记忆工具 '{}' 已注册，跳过", tool.name);
                return Ok(());
            }
            registry.register(tool)
        }

        register_or_skip(
            self,
            Tool::new(
                "memory_search",
                "检索跨会话持久化记忆（项目约定、关键决策、用户偏好、踩坑笔记），按关键词全文命中。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "检索关键词（中英文均可）"},
                    "limit": {"type": "integer", "description": "最多返回条数（默认 10，最大 50）", "default": 10}
                },
                "required": ["query"]
            }))
            .with_system_prompt_snippet("检索长期记忆（回忆以前的项目约定/决策/笔记时用）")
            .with_usage_guidelines([
                "回忆跨会话知识/用户偏好/历史决策时用；当前文件内容用 read_file / search_files",
                "无命中是正常结果，不要反复换词重试"
            ])
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "memory_save",
                "保存一条跨会话长期记忆（项目约定、关键决策、用户偏好、踩坑经验），后续会话可检索。",
                ToolCategory::System,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "content": {"type": "string", "description": "记忆正文（自包含、可独立理解）"},
                    "title": {"type": "string", "description": "简短标题（不填则取正文首行）"},
                    "category": {"type": "string", "enum": ["project","decision","note"], "description": "project=项目知识/约定，decision=关键决策，note=一般笔记（默认 note）", "default": "note"},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "标签（便于后续过滤）"}
                },
                "required": ["content"]
            }))
            .with_system_prompt_snippet("保存长期记忆（用户给出值得跨会话记住的约定/决策/偏好时用）")
            .with_usage_guidelines([
                "仅在用户要求记住，或给出稳定的约定/偏好/重要决策时调用",
                "一次一条；不存临时状态、搜索结果或一次性任务过程",
                "不存密钥/密码/令牌等敏感凭据"
            ])
            .with_deferred(),
        )?;

        tracing::debug!("记忆工具（memory_search / memory_save）已在延迟池就位");
        Ok(())
    }

    /// 注册后台作业控制工具（job_list / job_output / job_kill）
    ///
    /// 后端能力早已存在（`ToolExecutor::{list_background_processes,
    /// check_background_process, kill_background_process}`），但此前只能靠
    /// 回执里的 PID + 日志路径手工 `read_file` + `taskkill`。这三个工具把
    /// 已有能力结构化成模型可调用的动作，对齐 DSH 的同名工具。
    ///
    /// 全部进延迟池：后台作业是低频场景，schema 不该占每轮输入 token。
    /// 对已存在的同名工具跳过，重复调用安全。
    pub fn register_job_tools(&self) -> ToolResult<()> {
        fn register_or_skip(registry: &ToolRegistry, tool: Tool) -> ToolResult<()> {
            if registry.contains(&tool.name) || registry.is_deferred(&tool.name) {
                tracing::debug!("作业工具 '{}' 已注册，跳过", tool.name);
                return Ok(());
            }
            registry.register(tool)
        }

        register_or_skip(
            self,
            Tool::new(
                "job_list",
                "列出当前会话启动的后台作业（id、OS pid、命令、运行状态、退出码）。",
                ToolCategory::Command,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {},
                "required": []
            }))
            .with_system_prompt_snippet("列出后台作业（run_in_background 启动的命令去哪了）")
            .with_usage_guidelines([
                "先 job_list 拿 id，再 job_output / job_kill；不要用 tasklist 猜",
                "作业表只覆盖当前会话 executor，跨会话进程查不到",
            ])
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "job_output",
                "读取后台作业的 stdout/stderr 与退出码，支持按字节分页。",
                ToolCategory::Command,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "作业 id（来自 job_list）"},
                    "offset": {"type": "integer", "description": "起始字节偏移（默认 0）", "default": 0},
                    "max_bytes": {"type": "integer", "description": "stdout/stderr 各自最多返回的字节数（默认 65536，最大 1MB）", "default": 65536}
                },
                "required": ["id"]
            }))
            .with_system_prompt_snippet("读后台作业输出（不用自己拼日志路径）")
            .with_usage_guidelines([
                "输出很长时用返回的 next_offset 继续读",
                "running=true 时读到的是当前已捕获的前缀，不是最终结果"
            ])
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "job_kill",
                "终止后台作业及其整个进程树（Windows 用 Job Object，Unix 杀进程组）。",
                ToolCategory::Command,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "作业 id（来自 job_list）"}
                },
                "required": ["id"]
            }))
            .with_system_prompt_snippet("终止后台作业（含子进程，避免留下孤儿进程）")
            .with_usage_guidelines([
                "只终止本会话 job_list 里存在的作业；系统进程用 run_command 明确处理",
                "作业已结束时返回退出码，不会报错",
            ])
            .with_deferred(),
        )?;

        tracing::debug!("作业工具（job_list / job_output / job_kill）已在延迟池就位");
        Ok(())
    }

    /// 注册附件取回工具（read_attachment）
    ///
    /// 图片卸载把原图写进内容寻址仓库，占位符带 `attachment_id`；本工具是
    /// 唯一读取入口，避免「卸载后无法恢复」的断链。延迟池：低频且 schema 很小。
    pub fn register_attachment_tools(&self) -> ToolResult<()> {
        if self.contains("read_attachment") || self.is_deferred("read_attachment") {
            tracing::debug!("附件工具 'read_attachment' 已注册，跳过");
            return Ok(());
        }

        self.register(
            Tool::new(
                "read_attachment",
                "按 attachment_id 取回被图片卸载移出上下文的原图（以多模态内容返回）。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "attachment_id": {"type": "string", "description": "64 位十六进制附件 id（来自卸载占位符）"}
                },
                "required": ["attachment_id"]
            }))
            .with_system_prompt_snippet("按 id 取回被移出上下文的图片")
            .with_usage_guidelines([
                "只在占位符提示图片已移出且当前确实需要查看原图时调用",
                "id 必须来自占位符；不要自行拼接或猜测",
            ])
            .with_deferred(),
        )?;

        tracing::debug!("附件工具（read_attachment）已在延迟池就位");
        Ok(())
    }

    /// 注册子代理控制工具（list_agents / send_message / wait_agent / interrupt_agent）
    ///
    /// 真正执行在 AgentLoop 层（`agent/subagent_control.rs`），因为
    /// `SubagentManager` 只存在于 core；这里只登记元数据，与 `memory_*` 同构。
    /// 全部延迟 + 串行：低频，且会读写活跃表/取消令牌。
    pub fn register_subagent_control_tools(&self) -> ToolResult<()> {
        fn register_or_skip(registry: &ToolRegistry, tool: Tool) -> ToolResult<()> {
            if registry.contains(&tool.name) || registry.is_deferred(&tool.name) {
                tracing::debug!("子代理控制工具 '{}' 已注册，跳过", tool.name);
                return Ok(());
            }
            registry.register(tool)
        }

        register_or_skip(
            self,
            Tool::new(
                "list_agents",
                "列出当前运行中的子代理（id、名称、状态、嵌套深度）。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {},
                "required": []
            }))
            .with_system_prompt_snippet("列出运行中的子代理（要追问/等待/中断某个子代理时先取 id）")
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "send_message",
                "给运行中的内联子代理发一条补充消息（下一轮推理前生效）。",
                ToolCategory::System,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "子代理 id（来自 list_agents）"},
                    "message": {"type": "string", "description": "补充指令或纠正"}
                },
                "required": ["id", "message"]
            }))
            .with_system_prompt_snippet(
                "给运行中的子代理补充指令：必填 id（来自 list_agents）、message（Fork 进程模式不支持）",
            )
            .with_usage_guidelines([
                "只在子代理跑偏/需要补约束时用；不要用它替代正常的并行派发",
                "消息在下一轮推理前生效，不打断当前推理",
            ])
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "wait_agent",
                "等待指定子代理结束（从活跃表消失）或超时。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "子代理 id（来自 list_agents）"},
                    "timeout_secs": {"type": "integer", "description": "最长等待秒数（默认 60，范围 1-600）", "default": 60}
                },
                "required": ["id"]
            }))
            .with_system_prompt_snippet(
                "等待子代理结束：必填 id（子代理 id，来自 list_agents），可选 timeout_secs 整数秒（默认60最多600）；\
                 run_subagents_parallel 的批次请直接结束本轮等自动回填，不要用本工具轮询",
            )
            .with_usage_guidelines([
                "必须传 id（来自 list_agents），不传会被参数闸门整批拦下",
                "timeout_secs 必须是整数（不是字符串），默认 60、上限 600",
                "run_subagents_parallel 派发的批次用 read_tool_result / 结束本轮等待自动回填，不要用本工具轮询",
            ])
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "interrupt_agent",
                "中断指定子代理（触发取消令牌，停止其后续推理）。",
                ToolCategory::System,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "子代理 id（来自 list_agents）"}
                },
                "required": ["id"]
            }))
            .with_system_prompt_snippet(
                "中断子代理（跑偏/重复/不再需要时用）：必填 id（来自 list_agents）",
            )
            .with_usage_guidelines([
                "只在确实要放弃该子代理时用；仅想纠偏优先 send_message",
                "中断后该子代理的产出可能不完整，不要把它当成功结果",
            ])
            .with_deferred(),
        )?;

        tracing::debug!("子代理控制工具（list_agents / send_message / wait_agent / interrupt_agent）已在延迟池就位");
        Ok(())
    }

    /// 注册目标工具（create_goal / get_goal / update_goal）
    ///
    /// 执行在 AgentLoop 层（`agent/goal_tools.rs`），复用 `root_goal` 与
    /// `GoalCondition`；与 CLI 的 `/goal set|clear|status` 操作同一份状态。
    /// 延迟池 + 串行：低频，且会改 Goal Gate 的判定依据。
    pub fn register_goal_tools(&self) -> ToolResult<()> {
        fn register_or_skip(registry: &ToolRegistry, tool: Tool) -> ToolResult<()> {
            if registry.contains(&tool.name) || registry.is_deferred(&tool.name) {
                tracing::debug!("目标工具 '{}' 已注册，跳过", tool.name);
                return Ok(());
            }
            registry.register(tool)
        }

        register_or_skip(
            self,
            Tool::new(
                "get_goal",
                "读取当前会话的根目标、成功条件与生命周期状态（goal_id/revision/相位/续轮数）。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {},
                "required": []
            }))
            .with_system_prompt_snippet("读取当前目标（任务跑偏时对照目标）")
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "create_goal",
                "为当前会话创建目标与成功条件（已存在目标时拒绝，需用 update_goal）。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "description": {"type": "string", "description": "目标描述（一句话说清要达成什么）"},
                    "criteria": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "可选：成功条件列表，Goal Gate 收尾时逐条对照"
                    }
                },
                "required": ["description"]
            }))
            .with_system_prompt_snippet(
                "用户直接请求是长程多步目标时主动创建会话目标与成功条件（无须用户说出「目标」，任何语言均可推断；单轮小任务不用）",
            )
            .with_usage_guidelines([
                "用户的直接请求本身是长程多步目标时，开工前主动调用创建目标；不要求用户明确说「目标」，任何语言的请求都可以推断目标意图",
                "单轮就能完成的小任务不要创建目标；已有目标时改用 update_goal，不要重复创建",
                "不要用目标工具替代 todo_write；todo 是步骤，goal 是验收标准",
                "criteria 写成可逐条核对的验收条件，Goal Gate 收尾时逐条对照；目标真正达成才算完成"
            ])
            .with_deferred(),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "update_goal",
                "更新目标：action=edit 改描述/条件，pause/resume 暂停/恢复，complete/blocked 声明终态；clear=true 清除。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["edit", "pause", "resume", "complete", "blocked"],
                        "description": "生命周期动作（缺省 edit）。edit/resume 仅用户直接驱动的顶层轮可用；complete/blocked/pause 在自动续轮内也可用",
                        "default": "edit"
                    },
                    "description": {"type": "string", "description": "新的目标描述（省略则保留原描述）"},
                    "criteria": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "新的成功条件（省略则保留原条件）"
                    },
                    "blocked_reason": {"type": "string", "description": "action=blocked 必填：无法推进的具体原因"},
                    "goal_id": {"type": "string", "description": "可选 CAS：目标 id（来自 get_goal），不匹配即拒绝"},
                    "revision": {"type": "integer", "description": "可选 CAS：目标版本（来自 get_goal），不匹配说明目标已被更新，需先 get_goal"},
                    "clear": {"type": "boolean", "description": "true = 清除目标（与 /goal clear 同义）", "default": false}
                },
                "required": []
            }))
            .with_system_prompt_snippet("更新/清除会话目标（用户改变验收标准时用）")
            .with_usage_guidelines([
                "目标真正达成并验证后用 action=complete 标记完成，再输出最终总结",
                "确认无法推进时用 action=blocked 并写明 blocked_reason；自动续轮内至少推进 3 轮才允许",
                "携带 goal_id/revision 可防陈旧覆盖：不匹配时先 get_goal 取最新值再重试",
                "目标处于持久暂停时不要自行 resume；等待用户指示",
                "自动续轮内需要用户决策时用 action=pause 让出控制权，说明在等待什么"
            ])
            .with_deferred(),
        )?;

        tracing::debug!("目标工具（create_goal / get_goal / update_goal）已在延迟池就位");
        Ok(())
    }
}

/// 取描述文本的第一句（按中英文句号/换行切），用于延迟工具索引
///
/// 延迟工具若没有显式写 `system_prompt_snippet`，就用描述首句当索引文案，
/// 避免把整段描述塞进每轮上下文（那就失去延迟加载的意义了）。
fn first_sentence(text: &str) -> String {
    // 注意：`find` 返回字节下标，一定落在字符边界上，切片安全；
    // 但回退值 `text.len().min(40)` 未必是边界，故统一走 chars() 取前 40 字。
    let cut = text.find(['。', '\n', '.', '；']);
    let s = match cut {
        Some(i) => text[..i].trim().to_string(),
        None => text.chars().take(40).collect::<String>(),
    };
    if s.is_empty() {
        text.chars().take(40).collect()
    } else {
        s
    }
}

/// 延迟工具索引里用途文案的字数上限。
///
/// 取值依据（2026-11-19 实测）：13 个 snippet 中最长的是 `run_subagents_parallel`
/// 的 115 字（含 `tasks=[{...}]` 参数形状），次长 79 字。取 128 = 2 的幂且留 13 字
/// 余量，足以完整保留当前全部文案；不取 120 是因为那只对当前数据刚好够、无余量。
pub(super) const MAX_HINT_CHARS: usize = 128;

/// 把延迟工具索引里的用途文案压到「足以判断何时该用 / 怎么调」的形态。
///
/// v1.0.588（2026-11-19 12:32 GUI 会话实证）重写：旧实现「在首个中文停顿符处截断
/// 再限长 18 字」是双重截断，13 个 snippet 全部丢失信息。被砍掉的恰是作者写的
/// 「何时用」限定（`读取文件内容；改文件前必须先读` 只剩「读取文件内容」），以及
/// 参数形状（`run_subagents_parallel` 的 `tasks=[{...}]` 整个消失）。模型在思考流里
/// 明确写「tool list doesn't give me the schema ... Risky」，于是在派发子代理前
/// 空转 40+ 轮、反复触发「第 1 次」进度检查提示。
///
/// 成本对比：全部 snippet 全文约 575 字符，18 字口径 146 字符，差约 430 token/轮，
/// 相对本会话 20k–120k 的 prompt 占比小于 2.5%，且 Tier1 前缀命中缓存后是 cache_read；
/// 截断导致的事故代价却是几十轮空转加强制模型切换，量级完全不对等。
///
/// 新规则用两条约束确保有用信息不被截断：
///
/// 1. 短于 [`MAX_HINT_CHARS`] 的文案整句完整保留，不再按标点截断；
/// 2. 仅当确实超长时才截断，且必须在完整边界（标点或空白）处收尾，绝不切半个
///    参数形状或半个语义单元；全无边界才在字符上限处硬切（兜底，现有数据不会触发）。
///
/// 文案仍是静态字节，不随展开状态变化，不破坏前缀缓存。
fn short_hint(hint: &str) -> String {
    let hint = hint.trim();
    if hint.chars().count() <= MAX_HINT_CHARS {
        return hint.to_string();
    }
    // 超长：在不超过上限的前缀里找最后一个完整边界（标点或空白）收尾。
    let boundary = [
        '（', '）', '，', '；', '、', ':', '：', ' ', '\t', '\n', ']', '}',
    ];
    let prefix: String = hint.chars().take(MAX_HINT_CHARS).collect();
    let cut = prefix
        .char_indices()
        .rev()
        .find(|(_, c)| boundary.contains(c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or_else(|| {
            // 兜底：取不超过上限的最后一个 char 边界（UTF-8 安全）
            prefix
                .char_indices()
                .last()
                .map(|(i, c)| i + c.len_utf8())
                .unwrap_or(0)
        });
    prefix[..cut].trim_end().to_string()
}

impl Default for ToolRegistry {
    fn default() -> Self {
        let registry = Self::new();
        // 注册内置工具。
        //
        // R13-DEP-004：此处**不可**只 warn 后继续。
        // 原因：`register_builtin_tools` 用 `?` 串联，任一工具注册失败即**提前返回**，
        // 其后所有工具（含 script）全部静默缺失；而唯一的信号只是一条 warn 日志。
        // 本项目曾因此让 `script` 工具「代码已写、测试全绿、实际从未注册」，
        // 且 `sinocode_tools tools` 只显示 13 个工具却无人察觉。
        //
        // 故这里改为 error!：注册表不完整是**编程错误**，必须显式可见。
        if let Err(e) = registry.register_builtin_tools() {
            tracing::error!(
                "内置工具注册失败（已注册 {} 个，其余工具全部不可用）: {}",
                registry.count(),
                e
            );
        }
        registry
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests;
