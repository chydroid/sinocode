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
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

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
}

impl ToolRegistry {
    /// 创建空的工具注册表
    pub fn new() -> Self {
        Self {
            tools: RwLock::new(HashMap::new()),
            deferred: RwLock::new(HashMap::new()),
            deferred_generation: AtomicU64::new(0),
            late_arrivals: RwLock::new(Vec::new()),
            activated_deferred: RwLock::new(Vec::new()),
            category_index: RwLock::new(HashMap::new()),
            mcp_catalog: RwLock::new(BTreeMap::new()),
            mcp_expanded: RwLock::new(Vec::new()),
        }
    }

    /// 登记会话中途上线的工具名（已登记则保持原位置不动）
    fn mark_late_arrival(&self, name: &str) {
        let mut late = self.late_arrivals.write().unwrap_or_else(|e| e.into_inner());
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
        if self.deferred.read().unwrap_or_else(|e| e.into_inner()).contains_key(&tool.name)
            || self.contains(&tool.name)
        {
            return Err(ToolError::NameConflict(format!(
                "工具 '{}' 已经注册",
                tool.name
            )));
        }
        let name = tool.name.clone();
        self.deferred
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.clone(), tool);
        tracing::debug!("注册延迟工具: {}", name);
        Ok(())
    }

    /// 装载延迟工具：从延迟池移入活跃工具表
    ///
    /// 返回装载后的工具定义（重复装载返回 `None`，表示已在活跃表中）。
    /// 装载成功后 `deferred_generation` +1，agent 侧据此同步工具清单。
    pub fn take_deferred(&self, name: &str) -> Option<Tool> {
        // 已在活跃表 → 无需装载
        if self.contains(name) {
            return None;
        }
        let tool = {
            let mut deferred = self.deferred.write().unwrap_or_else(|e| e.into_inner());
            deferred.remove(name)?
        };
        let name = tool.name.clone();
        let category = tool.category.clone();

        // 移入活跃表（不再带 deferred 标记）
        let mut activated = tool;
        activated.deferred = false;
        self.tools
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.clone(), activated.clone());
        self.category_index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry(category)
            .or_default()
            .push(name.clone());

        self.deferred_generation.fetch_add(1, Ordering::SeqCst);
        // v1.0.454：登记为「中途上线」，visible_to_llm 会把它追加在尾部，
        // 不扰动既有工具的相对顺序（保前缀缓存）。
        self.mark_late_arrival(&name);
        // v1.0.454：登记进「已装载延迟工具」名单，Tier1 索引段保留该行（字节稳定）。
        self.mark_activated_deferred(&name);
        tracing::info!("延迟工具 '{}' 已装载，进入模型工具清单", name);
        Some(activated)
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
    pub fn deferred_tools_section(&self) -> String {
        let rows = self.deferred_catalog();
        if rows.is_empty() {
            return String::new();
        }
        let lines: Vec<String> = rows
            .iter()
            .map(|(name, hint)| format!("- {}: {}", name, hint))
            .collect();
        format!(
            "<deferred_tools>\n\
             以下工具默认不加载完整说明以节省上下文；需要时**直接按名字调用**即可，\
             首次调用会自动装载并立即执行，之后照常可用：\n{}\n</deferred_tools>",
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
    pub fn register(&self, tool: Tool) -> ToolResult<()> {
        // v1.0.440：延迟工具不进活跃表，停入延迟池（schema 不占每轮输入 token）
        if tool.deferred {
            return self.register_deferred(tool);
        }
        let mut tools = self.tools.write().unwrap_or_else(|e| e.into_inner());
        if tools.contains_key(&tool.name) {
            return Err(ToolError::NameConflict(format!(
                "工具 '{}' 已经注册",
                tool.name
            )));
        }

        let name = tool.name.clone();
        let category = tool.category.clone();

        tools.insert(name.clone(), tool);
        drop(tools); // 释放写锁，避免同时持有两把写锁

        self.category_index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry(category)
            .or_default()
            .push(name.clone());

        tracing::debug!("注册工具: {}", name);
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
        let late_set: std::collections::HashSet<&str> =
            late.iter().map(|s| s.as_str()).collect();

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
    pub fn system_prompt_section(&self) -> String {
        let mut tools = self.all();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        let mut entries: Vec<String> = Vec::new();

        for tool in &tools {
            let snippet = tool.system_prompt_snippet.as_ref();
            let guidelines = &tool.usage_guidelines;
            if snippet.is_none() && guidelines.is_empty() {
                continue;
            }
            let mut entry = String::new();
            if let Some(s) = snippet {
                entry.push_str(&format!("**{}**: {}\n", tool.name, s));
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
        .with_parallelizable(true) // MCP 工具默认可并发
    }

    /// 登记「服务器已展开」（去重，按登记顺序）
    ///
    /// eager 注册（用户/模型实际用到该服务器）即视为展开；
    /// [`Self::expand_mcp_server`] 展开成功时同样登记。
    /// 展开态整个会话内保持 —— refresh 重新注册时直接进活跃表，
    /// 不会因刷新而把已见 schema 的工具又藏回目录。
    fn mark_mcp_expanded(&self, server_key: &str) {
        let mut expanded = self
            .mcp_expanded
            .write()
            .unwrap_or_else(|e| e.into_inner());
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

    /// 把一组工具放进活跃表（重复名跳过），并登记「中途上线」尾部追加
    ///
    /// 返回本次真正进入可见清单的工具。`deferred_generation` 变化时 +1，
    /// agent 侧 `sync_deferred_tools` 据此把新工具补进模型清单。
    fn activate_mcp_tools(&self, tools: Vec<Tool>) -> Vec<Tool> {
        let mut activated = Vec::new();
        for tool in tools {
            let name = tool.name.clone();
            if self.contains(&name) {
                continue;
            }
            let category = tool.category.clone();
            self.tools
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name.clone(), tool.clone());
            self.category_index
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(category)
                .or_default()
                .push(name.clone());
            // v1.0.454：MCP 工具（含懒连接上线）视为「中途上线」，追加在可见清单尾部。
            self.mark_late_arrival(&name);
            activated.push(tool);
        }
        if !activated.is_empty() {
            self.deferred_generation.fetch_add(1, Ordering::SeqCst);
        }
        activated
    }

    /// 把 MCP 工具登记进按需目录（目录是完整索引，含已展开服务器）
    fn catalog_merge(&self, key: &str, raw_name: &str, tool: Tool) {
        let mut catalog = self
            .mcp_catalog
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let entry = catalog.entry(key.to_string()).or_insert_with(|| McpServerEntry {
            raw_name: raw_name.to_string(),
            tools: Vec::new(),
        });
        if !entry.tools.iter().any(|t| t.name == tool.name) {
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

        // 忽略名称冲突（MCP 工具可能重复注册）
        if self.contains(&registered.name) {
            tracing::debug!("MCP 工具 '{}' 已注册，跳过重复注册", registered.name);
            self.mark_mcp_expanded(&key);
            return;
        }

        let name = registered.name.clone();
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
            "<mcp_servers>\n已启用的 MCP 服务器：{}。\n\
             这些服务器的工具默认不加载完整说明（节省上下文）；需要其能力时\
             先调用 search_tools 检索或按服务器名展开，之后即可直接调用该服务器的工具。\n\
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
            "检索并展开 MCP 服务器工具。MCP 工具默认不加载 schema 以节省上下文；\
             需要联网搜索、浏览器操作等外部能力时，先用本工具按关键词检索（或直接指定 \
             server）展开对应服务器的工具，之后即可直接调用。",
            ToolCategory::System,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "能力关键词（如 web search / browser / fetch）；留空则列出全部 MCP 服务器与工具"},
                "server": {"type": "string", "description": "直接展开指定服务器（填服务器名，跳过检索）"}
            },
            "required": []
        }))
        .with_system_prompt_snippet("检索并按需展开 MCP 服务器工具（需要联网/浏览器等外部能力时先用它）")
        .with_usage_guidelines([
            "展开后的工具 schema 在下一轮自动加载；本轮先看返回的工具名与用途，下一轮直接按名调用",
            "同一服务器展开一次即可（会话内保持），无需重复展开",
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

        for name in to_remove {
            let category = {
                let mut tools = self.tools.write().unwrap_or_else(|e| e.into_inner());
                if let Some(tool) = tools.remove(&name) {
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
    }

    /// 检查工具是否可并发执行
    ///
    /// 对标 Claude Code 的 isConcurrencySafe 标记。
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
                "读取文件内容。默认只读一页（2000 行 / 256KB），\
                 若文件更长会在结果末尾给出 next_offset 续读位置。\
                 只想看文件某几处时先用 search_files 定位行号再取范围，更省。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径（必填）"},
                    "offset": {"type": "integer", "description": "起始行号（0-based）"},
                    "limit": {"type": "integer", "description": "读取行数（不给则按默认一页 2000 行）"},
                    "with_hashes": {"type": "boolean", "description": "是否输出每行内容哈希"}
                },
                "required": []
            }))
            .with_system_prompt_snippet("读取文件内容；改文件前必须先读")
            .with_usage_guidelines([
                "结果末尾若出现 [PAGING next_offset=N ...] 说明文件还没读完，用 offset=N 继续读",
                "需要把整份大文件都读进来时，改用 script 的 tools.read_all(path, max_pages)：\
                 脚本层自动翻页并只交摘要给模型，比逐页读省得多",
                "大文件里查特定内容时，先用 search_files 的 content 参数定位行号，再按行范围读",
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
                "仅当结果出现截断提示（[工具输出已被截断]/[完整结果已暂存...]/[重复工具结果已省略...]）时用，常规结果勿推测性调用",
                "页码超范围会返回提示，减小 page 或核对 tool_call_id"
            ])
            .with_deferred(),
        )?;

        self.register(
            Tool::new(
                "write_file",
                "创建或覆盖写入整个文件。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径（必填）"},
                    "content": {"type": "string", "description": "完整文件内容"},
                    "then_run": {"type": "object", "description": "写入成功后立即执行的命令（可选）", "properties": {"command": {"type": "string", "description": "命令"}, "timeout_ms": {"type": "integer", "description": "超时毫秒"}}}
                },
                "required": ["content"]
            }))
            .with_usage_guidelines([
                "覆盖前先 read_file 确认现有内容，防止误删"
            ]),
        )?;

        self.register(
            Tool::new(
                "edit_file",
                "编辑文件（查找替换，仅改匹配段落）。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径（必填）"},
                    "old_str": {"type": "string", "description": "旧内容（必填，逐字精确匹配，含缩进空白与换行；在文件中必须唯一）"},
                    "new_str": {"type": "string", "description": "新内容（必填）。省略本参数即调用失败；要删除这段内容请显式传空字符串 “”，不要留空不写"},
                    "start_line": {"type": "integer", "description": "1-based 行号，多匹配时缩小范围"},
                    "replace_all": {"type": "boolean", "description": "替换所有匹配（默认 false）"},
                    "then_run": {"type": "object", "description": "替换成功后立即执行的命令（可选）", "properties": {"command": {"type": "string", "description": "命令"}, "timeout_ms": {"type": "integer", "description": "超时毫秒"}}}
                },
                // required 置空：缺失参数时由 executor 给出清晰错误（带正确形态示例，
                // 比 provider 的 schema 校验回执更能让模型一次改对）。
                // v1.0.480：但描述里必须写清「必填」——实测事故里模型只传
                // file_path + old_str 就发 edit_file，因为原描述把 new_str 写成
                // 「新内容」这种看不出必需与否的中性说法，而 executor 硬要它。
                // 描述与真实约束不一致，正是「调用工具前必须先准备好必要参数」这条
                // 铁律反复失守的成因之一：提示词里的规则被 schema 里的相反信号抵消了。
                "required": []
            }))
            // v1.0.414 S5：对标 Pi edit 指南（精确/最小唯一/对原文件匹配）
            .with_usage_guidelines([
                "old_str 必须与文件内容逐字一致（缩进、空白、换行都算），匹配失败先重新 read_file 核对，不要猜空白",
                "old_str 在保证文件内唯一的前提下尽量短，只含要改的最小片段加少量上下文，禁止把大段未改区域包进来",
                "一次只替换一处；同一片段有多处匹配时必须用 start_line 限定或 replace_all，不要依赖命中第一个；多个不相邻改动分多次调用，每次 old_str 都要独立唯一",
                "file_path / old_str / new_str 三个参数一次给齐，缺任一个本次调用即失败；删除内容请显式传 new_str 为空串，不要用「省略 new_str」表达删除"
            ]),
        )?;

        // 删除/移动/复制不设专用工具：run_command（rm/mv/cp、Remove-Item/Move-Item/Copy-Item）覆盖

        self.register(
            Tool::new(
                "search_files",
                "双模式搜索：pattern 做 glob 文件名匹配；content 做 ripgrep 内容搜索。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "【检索目标】glob 文件名模式，如 **/*.rs、*.toml；裸 *.rs 匹配任意层级"},
                    "path": {"type": "string", "description": "搜索根目录（默认工作目录）"},
                    "content": {"type": "string", "description": "【检索目标】ripgrep 正则；提供后切换为内容搜索"},
                    "grep": {"type": "string", "description": "content 的别名（兼容）"},
                    "file_pattern": {"type": "string", "description": "【仅过滤器】限定搜索范围的文件 glob，仅在已给出 content 时有意义；别名 include/glob。注意它**不能替代** pattern/content 作为检索目标"},
                    "case_insensitive": {"type": "boolean", "description": "内容搜索忽略大小写（-i）", "default": false}
                }
            }))
            .with_system_prompt_snippet("glob 找文件 / ripgrep 搜内容（内置 ripgrep，自动忽略 .git/node_modules/target 等并尊重 .gitignore）；不知道改哪个文件时先定位")
            .with_usage_guidelines([
                "结果过多时加 path 限定目录、或用 file_pattern 限定文件类型，避免全仓库扫描",
                "内容模式正则非法时会自动按字面量重试，无需自行转义"
            ]),
        )?;

        // ── 命令执行工具 ──
        self.register(
            Tool::new(
                "run_command",
                "执行 shell 命令（git、cargo、npm、pytest 等），支持后台与超时转后台；文件/目录删除、移动、复制也用本工具（rm/mv/cp 或 Remove/Move/Copy-Item），文件内容编辑用 write_file/edit_file。OS 与 shell 以「环境信息」段为准。",
                ToolCategory::Command,
                RiskLevel::High,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "命令"},
                    "cwd": {"type": "string", "description": "工作目录"},
                    "timeout_ms": {"type": "integer", "description": "前台执行时限（毫秒）。注意：这是「等多久后转后台」而非「等多久就杀掉」——到点后命令会被转入后台继续运行、进程不被终止，系统每 60 秒自动检查一次进度直到结束。长时间任务（编译/装依赖/跑测试）建议省略本参数用默认值，或显式设大（如 600000 = 10 分钟）。"},
                    "run_in_background": {"type": "boolean", "description": "后台运行，返回进程 ID", "default": false},
                    "timeout_to_background": {"type": "boolean", "description": "超时后自动转后台", "default": false}
                },
                "required": ["command"]
            }))
            .with_parallelizable(false) // 可能有副作用，需串行
            .with_timeout(300)
            .with_usage_guidelines([
                "删除/移动前先 search_files 确认路径无歧义；批量或递归操作（删目录）必须用 shell 语法，不要逐文件循环调用"
            ]),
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
                "管理任务列表，追踪多步骤任务进度。参数为 todos 数组，每个元素是一条任务：content / status / priority。",
                ToolCategory::ProjectManagement,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 无副作用，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "description": "任务条目数组（必填）。每条任务的字段写在这里的元素对象里，不要提到最外层。",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string", "description": "任务描述（推荐）"},
                                "description": {"type": "string", "description": "任务描述（content 的别名，模型常混用）"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "completed"], "description": "状态"},
                                "priority": {"type": "string", "enum": ["high", "medium", "low"], "description": "优先级"}
                            }
                        }
                    },
                    "merge": {"type": "boolean", "description": "合并到现有列表（默认 false=全量替换）"}
                },
                "required": ["todos"]
            }))
            // v1.0.457：把 canonical 形态写进指南。
            // 根因实测：工具清单里绝大多数工具都是扁平的（{file_path} / {command}），
            // 模型会把这套写法外推到 todo_write，直接输出 {"content": ..., "status": ...}
            // （历史会话 690 次调用中 16 次如此，全部以 `todos is a required property` 失败）。
            // 执行器侧已能自动归一兜底，这里补示例是为了**从源头降低复发率**。
            .with_usage_guidelines([
                "必须写成 {\"todos\": [{\"content\": \"描述\", \"status\": \"pending\", \"priority\": \"high\"}]}：content/status/priority 是数组【元素】的字段",
                "常见错误：把 content/status 直接写在最外层（缺 todos 包裹）；如需整批替换用 merge:false，追加或改单项用 merge:true",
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
                    "recursive": {"type": "boolean", "description": "递归子目录（默认 false）。递归时自动剪枝 node_modules/target/.git 等依赖/构建目录，超 1500 项截断并提示——了解项目整体结构直接 recursive=true，无需逐层展开", "default": false}
                },
                "required": []
            }))
            .with_system_prompt_snippet("列出目录文件/子目录；recursive=true 一次拿到项目结构骨架（自动忽略依赖/构建目录）")
            .with_usage_guidelines([
                "了解项目整体结构用 recursive=true；定位具体文件优先用 search_files"
            ]),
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
        // 子代理工具：无条件注册为延迟工具（CLI 与 GUI 都已接线）。
        self.register_subagent_tools()?;
        // 持久化记忆工具：无条件注册为延迟工具（真正执行在 agent 层拦截分派）。
        self.register_memory_tools()?;

        tracing::info!(
            "已注册 {} 个内置工具（其中 {} 个为延迟工具，不占每轮上下文）",
            self.count(),
            self.deferred_catalog().len()
        );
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

    /// 注册并行子代理工具（v1.0.440 改为延迟工具，无条件注册）
    ///
    /// run_subagents_parallel 的真正执行在 agent 层的 SubagentManager
    /// （agent.rs 拦截后分派），tools crate 内仅有"子代理管理器未初始化"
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
                 "并行派发多个独立子代理并汇总结果。单批最多 4 个、超出分批；只读探索用 explore，边查边改用 general，规划用 plan。",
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
                                "agent_type": {"type": "string", "enum": ["explore", "general", "plan"], "description": "explore=只读搜索，general=可读写（默认），plan=规划", "default": "general"}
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
                "并行派发多个独立子代理；参数 tasks=[{prompt, description, agent_type=explore/general/plan}]",
            )
            .with_usage_guidelines([
                "任务互不重叠、按区域切分，写操作各管不同文件；第一批跑完再派下一批"
            ])
            .with_deferred(),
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
    /// 两者的真正执行在 agent 层（agent.rs 拦截后经 `persistent_memory` 句柄分派），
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
                "需要回忆跨会话的项目知识、用户偏好或历史决策时调用；当前文件内容请用 read_file / search_files",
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
                "仅在用户明确要求记住，或用户陈述了稳定的约定/偏好/重要决策时调用",
                "一次一条、一事一条；不要保存临时状态、搜索结果或一次性任务过程",
                "不要保存密钥、密码、令牌等敏感凭据"
            ])
            .with_deferred(),
        )?;

        tracing::debug!("记忆工具（memory_search / memory_save）已在延迟池就位");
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
mod tests {
    use super::*;

    /// 取注册表中对 LLM 可见的工具名（排序后），便于与人肉清单比对。
    fn visible_names(registry: &ToolRegistry) -> Vec<String> {
        let mut names: Vec<String> = registry
            .visible_to_llm()
            .iter()
            .map(|t| t.name.clone())
            .collect();
        names.sort();
        names
    }

    /// 取延迟池中的工具名（排序后）。
    fn deferred_names_sorted(registry: &ToolRegistry) -> Vec<String> {
        let mut names: Vec<String> = registry
            .deferred_catalog()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        names.sort();
        names
    }

    /// 取注册表中对 LLM 可见的工具名（**保持返回顺序**，不排序）。
    /// v1.0.454：用于断言「缓存友好序」——顺序本身就是被测行为。
    fn names_in_order(registry: &ToolRegistry) -> Vec<String> {
        registry
            .visible_to_llm()
            .iter()
            .map(|t| t.name.clone())
            .collect()
    }

    /// 构造一个最小测试工具。
    fn simple_tool(name: &str, deferred: bool) -> Tool {
        let tool = Tool::new(
            name,
            "测试工具",
            ToolCategory::Custom("test".to_string()),
            RiskLevel::Low,
        );
        if deferred {
            tool.with_deferred()
        } else {
            tool
        }
    }

    /// v1.0.454：Tier1「延迟工具索引」段在整个会话期间字节恒定。
    ///
    /// 此前工具装载后离开延迟池 → 索引少一行 → Tier1（请求最前端）字节变化 →
    /// 全部前缀缓存作废。现约定已装载工具保留在索引里（append-only）。
    #[test]
    fn deferred_catalog_is_byte_stable_across_activation() {
        let registry = ToolRegistry::new();
        registry.register(simple_tool("mike", true)).unwrap();
        registry.register(simple_tool("zeta", true)).unwrap();
        let before = registry.deferred_tools_section();

        assert!(registry.take_deferred("mike").is_some());
        let after_one = registry.deferred_tools_section();
        assert_eq!(
            before, after_one,
            "装载一个延迟工具后，Tier1 索引段字节必须不变（否则前缀缓存从最前端失效）"
        );

        assert!(registry.take_deferred("zeta").is_some());
        let after_two = registry.deferred_tools_section();
        assert_eq!(before, after_two);

        // 装载后目录仍包含两个工具（含已装载的）
        let catalog: Vec<String> = registry
            .deferred_catalog()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(catalog, vec!["mike", "zeta"]);
    }

    /// v1.0.454：`visible_to_llm` 必须返回「缓存友好序」。
    ///
    /// 背景：`tools` 数组序列化后位于请求前部，OpenAI 协议的自动前缀缓存按
    /// 最长公共前缀匹配。此前底层 HashMap 裸迭代：会话中途装载延迟工具可能
    /// 触发 rehash，整个数组重排 → 从工具段起全部历史缓存作废。
    /// 现约定：基础工具按名排序；中途上线工具（延迟装载/MCP）按上线顺序追加尾部。
    /// 断言「mike 字母序在 alpha 与 zeta 之间，但装载后必须排在 zeta 之后」——
    /// 这正是保前缀缓存的本质：既有工具相对位置永不变。
    #[test]
    fn visible_to_llm_orders_base_sorted_and_late_appended() {
        let registry = ToolRegistry::new();
        registry.register(simple_tool("zeta", false)).unwrap();
        registry.register(simple_tool("alpha", false)).unwrap();

        // 基础工具按名排序（与注册顺序无关）
        assert_eq!(names_in_order(&registry), vec!["alpha", "zeta"]);

        // 延迟工具 "mike"：字母序居中，但装载后必须追加在尾部而非按名插入
        registry.register(simple_tool("mike", true)).unwrap();
        assert!(registry.take_deferred("mike").is_some());
        assert_eq!(
            names_in_order(&registry),
            vec!["alpha", "zeta", "mike"],
            "延迟工具必须追加在尾部，不得按字母序插进基础工具中间"
        );

        // 第二个延迟工具按装载顺序追加（bravo < mike，但仍排在 mike 之后）
        registry.register(simple_tool("bravo", true)).unwrap();
        assert!(registry.take_deferred("bravo").is_some());
        assert_eq!(
            names_in_order(&registry),
            vec!["alpha", "zeta", "mike", "bravo"]
        );

        // 重复装载返回 None，顺序不变
        assert!(registry.take_deferred("mike").is_none());
        assert_eq!(
            names_in_order(&registry),
            vec!["alpha", "zeta", "mike", "bravo"]
        );
    }

    /// v1.0.454：注销后重新注册的工具回到基础组（按名排序）；
    /// 登记表不留陈旧名（注销清理生效）。
    #[test]
    fn unregister_cleans_late_arrival_and_reregister_sorts_back() {
        let registry = ToolRegistry::new();
        registry.register(simple_tool("alpha", false)).unwrap();
        registry.register(simple_tool("mike", true)).unwrap();
        assert!(registry.take_deferred("mike").is_some());
        assert_eq!(names_in_order(&registry), vec!["alpha", "mike"]);

        // 注销（登记清理）→ 以非延迟方式重新注册 → 回到基础组按名排序
        registry.unregister("mike").unwrap();
        registry.register(simple_tool("mike", false)).unwrap();
        assert_eq!(names_in_order(&registry), vec!["alpha", "mike"]);
    }

    /// v1.0.454：MCP 工具（含懒连接上线）按注册顺序追加在尾部。
    #[test]
    fn mcp_tools_append_in_registration_order() {
        let registry = ToolRegistry::new();
        registry.register(simple_tool("alpha", false)).unwrap();

        let mk = |n: &str| crate::mcp::McpTool {
            name: n.to_string(),
            description: "MCP 测试工具".to_string(),
            input_schema: serde_json::json!({"type": "object"}),
        };
        // 注册顺序 ztool → atool（字母序相反），期望保持注册顺序追加在尾部
        registry.register_mcp_tool(mk("ztool"), "srv".to_string());
        registry.register_mcp_tool(mk("atool"), "srv".to_string());

        assert_eq!(
            names_in_order(&registry),
            vec!["alpha", "mcp__srv__ztool", "mcp__srv__atool"],
            "MCP 工具必须按注册顺序追加在尾部"
        );

        // 重复注册跳过，顺序不变
        registry.register_mcp_tool(mk("ztool"), "srv".to_string());
        assert_eq!(
            names_in_order(&registry),
            vec!["alpha", "mcp__srv__ztool", "mcp__srv__atool"]
        );

        // 注销服务器 → 登记清理 → 工具消失
        registry.unregister_mcp_tools("srv");
        assert_eq!(names_in_order(&registry), vec!["alpha"]);
    }

    // ── v1.0.477（方案 A）：MCP 工具按需加载 ──

    #[test]
    fn mcp_tools_deferred_hidden_until_expand() {
        let registry = ToolRegistry::new();
        registry.register(simple_tool("alpha", false)).unwrap();

        let mk = |n: &str| crate::mcp::McpTool {
            name: n.to_string(),
            description: "联网搜索工具".to_string(),
            input_schema: serde_json::json!({"type": "object"}),
        };
        registry.register_mcp_tools_deferred(vec![mk("tavily_search"), mk("tavily_extract")], "Tavily Search");

        // 默认：MCP 工具不进模型可见清单（schema 不占每轮 token），
        // 但 search_tools 检索元工具就位
        assert_eq!(
            names_in_order(&registry),
            vec!["alpha", "search_tools"],
            "按需 MCP 工具不应出现在可见清单，仅 search_tools 就位"
        );
        // 目录可见（检索用）
        assert_eq!(registry.mcp_catalog_tool_names().len(), 2);
        // get() 回退目录：盲调不判"不存在"
        assert!(registry.get("mcp__Tavily_Search__tavily_search").is_some());
        assert!(!registry.is_mcp_expanded("Tavily Search"));

        // 展开：工具进入可见清单（append-only 尾部追加，search_tools 位置不变）
        let activated = registry.expand_mcp_server("Tavily Search").expect("应能展开");
        assert_eq!(activated.len(), 2);
        assert_eq!(
            names_in_order(&registry),
            vec!["alpha", "search_tools", "mcp__Tavily_Search__tavily_search", "mcp__Tavily_Search__tavily_extract"],
            "展开后工具按注册顺序追加在尾部（保前缀缓存）"
        );
        assert!(registry.is_mcp_expanded("Tavily Search"));

        // 重复展开为 no-op（会话内保持，不产生重复）
        let again = registry.expand_mcp_server("Tavily Search").expect("已展开");
        assert!(again.is_empty(), "重复展开必须是 no-op");
        assert_eq!(names_in_order(&registry).len(), 4);
    }

    #[test]
    fn mcp_servers_section_stable_across_expansion() {
        let registry = ToolRegistry::new();
        let mk = |n: &str| crate::mcp::McpTool {
            name: n.to_string(),
            description: "工具".to_string(),
            input_schema: serde_json::json!({"type": "object"}),
        };
        registry.register_mcp_tools_deferred(vec![mk("a")], "Tavily Search");
        registry.register_mcp_tools_deferred(vec![mk("b")], "Playwright");

        let before = registry.mcp_servers_section();
        assert!(before.contains("Tavily Search"));
        assert!(before.contains("Playwright"));

        registry.expand_mcp_server("Tavily Search");
        assert_eq!(
            before,
            registry.mcp_servers_section(),
            "展开状态变化不得改变 Tier1 服务器清单段字节（否则前缀缓存从最前端失效）"
        );

        // 刷新（重注册）后展开态保持：工具仍在可见清单
        registry.register_mcp_tools_deferred(vec![mk("a")], "Tavily Search");
        assert!(
            registry.contains("mcp__Tavily_Search__a"),
            "已展开服务器刷新后工具应保持可见（会话内展开态保持）"
        );
    }

    #[test]
    fn unregister_mcp_tools_clears_catalog() {
        let registry = ToolRegistry::new();
        let mk = |n: &str| crate::mcp::McpTool {
            name: n.to_string(),
            description: "工具".to_string(),
            input_schema: serde_json::json!({"type": "object"}),
        };
        registry.register_mcp_tools_deferred(vec![mk("a"), mk("b")], "Ghost");
        assert!(!registry.mcp_catalog_tool_names().is_empty());

        registry.unregister_mcp_tools("Ghost");
        assert!(registry.mcp_catalog_tool_names().is_empty(), "注销后目录条目应清理");
        assert!(registry.get("mcp__Ghost__a").is_none());
        assert!(registry.mcp_servers_section().is_empty());
    }

    #[test]
    fn get_falls_back_to_mcp_catalog() {
        let registry = ToolRegistry::new();
        let mk = |n: &str| crate::mcp::McpTool {
            name: n.to_string(),
            description: "工具".to_string(),
            input_schema: serde_json::json!({"type": "object"}),
        };
        registry.register_mcp_tools_deferred(vec![mk("deep")], "Srv");
        // 未展开也查得到定义（盲调自动展开的前提）
        let t = registry.get("mcp__Srv__deep").expect("get() 应回退到按需目录");
        assert_eq!(t.name, "mcp__Srv__deep");
    }

    /// v1.0.440：模型可见的**核心工具清单**护栏（每轮都占输入 token 的那一份）。
    ///
    /// 背景：工具数量历史上从 14 → 99 → 13 → 17 → 14，**每次变动都没有显式确认**，
    /// 用户察觉时已经「莫名多出好几个」。99 个那会儿模型挑工具本身就是负担；
    /// 反过来，v1.0.405 精简时又把 `delete_file`/`move_file` 一并砍掉，
    /// 至今没有替代 —— 属于「无声的能力缺口」。
    ///
    /// v1.0.439：移除 check_command / list_background_commands /
    /// kill_background_command —— 后台命令启动回执已给出 OS PID 与日志路径，
    /// 「查状态 / 终止」用 taskkill、ps、read_file 即可，不必占三个工具位。
    ///
    /// v1.0.440：把 7 个低频工具移入延迟池（见
    /// [`deferred_tool_inventory_is_frozen`]）。核心集从 14 降到 7，
    /// 每轮输入从约 9300 token 降到约 6000 —— 工具定义与指南原本占了七成。
    ///
    /// 目的不是禁止增删，而是禁止**悄悄**增删：任何人改动数量都会让测试变红，
    /// 逼他打开这个文件想清楚「为什么」，再同步更新清单与 CHANGELOG。
    #[test]
    fn core_builtin_tool_inventory_is_frozen() {
        let registry = ToolRegistry::new();
        registry.register_builtin_tools().expect("注册内置工具失败");

        let names = visible_names(&registry);
        let expected = vec![
            "edit_file",
            "list_directory",
            "read_file",
            "run_command",
            "search_files",
            "todo_write",
            "write_file",
        ];

        assert_eq!(
            names, expected,
            "核心内置工具清单发生变化（当前 {} 个，期望 {} 个）。\n\
             若为有意增删：同步更新本清单并在 CHANGELOG 写明理由。\n\
             若无意：查 register_builtin_tools 是否有工具被误注册/误删除，\n\
             或某个工具被误加上 .with_deferred()。\n\
             当前实际: {:?}",
            names.len(),
            expected.len(),
            names
        );
    }

    /// v1.0.440：延迟工具清单护栏。
    ///
    /// 这些工具注册在延迟池：不进模型可见清单，schema 不占每轮输入 token，
    /// 系统提示词里只留一行「名字 + 用途」索引；模型按名字调用时自动装载。
    ///
    /// 判定标准（新增工具时应照此自查）：
    /// - 高频必用（read/write/edit/search/list/run/todo）→ 核心集
    /// - 低频但必要（script 批量处理、联网、历史会话、子代理、截断恢复）→ 延迟池
    /// - OS 命令能方便替代（rm/mv/cp/git）→ 根本不做工具
    #[test]
    fn deferred_tool_inventory_is_frozen() {
        let registry = ToolRegistry::new();
        registry.register_builtin_tools().expect("注册内置工具失败");

        let names = deferred_names_sorted(&registry);
        let expected = vec![
            "list_sessions",
            "memory_save",
            "memory_search",
            "read_session_history",
            "read_tool_result",
            "run_subagents_parallel",
            "script",
            "web_fetch",
            "web_search",
        ];

        assert_eq!(
            names, expected,
            "延迟工具清单发生变化（当前 {} 个，期望 {} 个）。\n\
             增删延迟工具会直接改变每轮输入 token，务必同步更新本清单与 CHANGELOG。\n\
             当前实际: {:?}",
            names.len(),
            expected.len(),
            names
        );
    }

    /// v1.0.440：延迟工具必须能被装载，装载后进入模型可见清单且不再延迟。
    ///
    /// 这是整套延迟机制的契约测试：只进不出（装载不回来）的池子等于
    /// 把工具永久藏起来，模型调用会一直拿到「工具不存在」。
    #[test]
    fn deferred_tool_loads_into_active_set() {
        let registry = ToolRegistry::new();
        registry.register_builtin_tools().expect("注册内置工具失败");

        // 装载前：不可见、在延迟池
        assert!(registry.is_deferred("script"));
        assert!(!registry.contains("script"));
        assert!(!visible_names(&registry).contains(&"script".to_string()));
        let gen0 = registry.deferred_generation();

        // 装载
        let loaded = registry.take_deferred("script").expect("script 应在延迟池");
        assert!(!loaded.deferred, "装载后应清掉 deferred 标记");
        assert!(registry.contains("script"));
        assert!(!registry.is_deferred("script"));
        assert!(visible_names(&registry).contains(&"script".to_string()));
        assert_eq!(
            registry.deferred_generation(),
            gen0 + 1,
            "装载必须推进 deferred_generation，否则 agent 侧无法察觉工具清单变化"
        );

        // 重复装载是幂等的（返回 None，不再推进代数）
        assert!(registry.take_deferred("script").is_none());
        assert_eq!(registry.deferred_generation(), gen0 + 1);
    }

    /// v1.0.448：记忆工具必须是「延迟 + 串行」。
    ///
    /// 串行（`parallelizable(false)`）是硬约束：这两个工具的真正执行在 agent 层
    /// 拦截分派（agent.rs 的 `memory_search` / `memory_save` 分支），而并发组
    /// 直接调 executor —— executor 内没有它们的分派实现。一旦被标成
    /// `parallelizable(true)`，模型在并发组里调用会拿到「工具不存在」。
    #[test]
    fn memory_tools_are_deferred_and_serial() {
        let registry = ToolRegistry::new();
        registry.register_builtin_tools().expect("注册内置工具失败");

        for name in ["memory_search", "memory_save"] {
            assert!(
                registry.is_deferred(name),
                "{} 应为延迟工具（不占每轮上下文）",
                name
            );
            let tool = registry.take_deferred(name).expect("应在延迟池");
            assert!(
                !tool.parallelizable,
                "{} 必须 parallelizable(false)：并发组绕过 agent 拦截分派，会导致调用失败",
                name
            );
        }
    }

    /// v1.0.440：Tier1 工具指南段必须字节级确定（缓存命中前提）。
    ///
    /// 旧实现直接遍历 `HashMap`，同一份工具集在不同进程里拼出的 Tier1
    /// 字节序不同 —— Tier1 是前缀缓存最前面那块，它一变后面全失效。
    /// 这里用「两个独立注册表产出完全相同字符串」来钉死这个性质。
    #[test]
    fn system_prompt_section_is_byte_stable() {
        let a = ToolRegistry::new();
        a.register_builtin_tools().unwrap();
        let b = ToolRegistry::new();
        b.register_builtin_tools().unwrap();

        assert_eq!(
            a.system_prompt_section(),
            b.system_prompt_section(),
            "两次构建的 Tier1 工具指南段必须完全一致（否则跨会话前缀缓存必失效）"
        );
    }

    /// v1.0.440：延迟工具索引段同样必须字节级确定。
    #[test]
    fn deferred_tools_section_is_byte_stable_and_compact() {
        let a = ToolRegistry::new();
        a.register_builtin_tools().unwrap();
        let b = ToolRegistry::new();
        b.register_builtin_tools().unwrap();
        assert_eq!(a.deferred_tools_section(), b.deferred_tools_section());

        let section = a.deferred_tools_section();
        assert!(section.starts_with("<deferred_tools>"));
        // 索引只需给出名字 + 一句话，不得把完整 schema/指南塞进来
        for name in [
            "script",
            "web_search",
            "web_fetch",
            "run_subagents_parallel",
            "list_sessions",
            "read_session_history",
            "read_tool_result",
        ] {
            assert!(
                section.contains(&format!("- {}:", name)),
                "延迟索引缺少 {} 的条目",
                name
            );
        }
        // 索引只留"什么时候用"，不得把 script 的完整 rhai API 清单搬进来
        // （那只比完整 schema 短一点，等于白做延迟加载）
        for api in [
            "tools.grep_lines",
            "tools.read_all",
            "tools.page_next",
            "store.set",
            "max_output_tokens",
        ] {
            assert!(
                !section.contains(api),
                "延迟索引里不应出现 script 的完整 API 说明（出现 {}，等于没省）",
                api
            );
        }
    }

    /// v1.0.440：会话/子代理工具在**所有**入口都在延迟池里就位（不再只属于 GUI）。
    #[test]
    fn session_and_subagent_tools_available_everywhere() {
        let registry = ToolRegistry::new();
        registry.register_builtin_tools().expect("注册内置工具失败");
        for name in [
            "list_sessions",
            "read_session_history",
            "run_subagents_parallel",
        ] {
            assert!(
                registry.is_deferred(name),
                "{} 应在延迟池就位（CLI 与 GUI 一视同仁），当前不在",
                name
            );
        }
        // 且再次调用旧的两个入口方法不会报错（兼容既有调用方）
        registry.register_session_tools().unwrap();
        registry.register_subagent_tools().unwrap();
    }

    #[test]
    fn test_infer_mcp_tool_risk_heuristic() {
        // Tavily 网络检索 → 低风险
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("Tavily_Search", "tavily_research"),
            RiskLevel::Low
        );
        // Playwright 浏览器导航/交互 → 中风险
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("Playwright", "browser_navigate"),
            RiskLevel::Medium
        );
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("Playwright", "browser_click"),
            RiskLevel::Medium
        );
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("Playwright", "get_visible_text"),
            RiskLevel::Medium
        );
        // 内置记忆 / SQLite → 低风险
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("builtin_memory", "remember"),
            RiskLevel::Low
        );
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("builtin_sqlite", "query"),
            RiskLevel::Low
        );
        // 内置 GitHub：读操作为低，写操作为中
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("builtin_github", "list_issues"),
            RiskLevel::Low
        );
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("builtin_github", "search_code"),
            RiskLevel::Low
        );
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("builtin_github", "create_issue"),
            RiskLevel::Medium
        );
        // 未知第三方服务器 → 保持高风险兜底
        assert_eq!(
            ToolRegistry::infer_mcp_tool_risk("unknown_third_party", "do_anything"),
            RiskLevel::High
        );
    }

    #[test]
    fn test_register_and_get() {
        let registry = ToolRegistry::new();
        let tool = Tool::new(
            "test_tool",
            "测试工具",
            ToolCategory::FileSystem,
            RiskLevel::Low,
        );

        registry.register(tool.clone()).unwrap();
        assert!(registry.contains("test_tool"));
        assert_eq!(registry.count(), 1);

        let retrieved = registry.get("test_tool").unwrap();
        assert_eq!(retrieved.name, "test_tool");
    }

    #[test]
    fn test_register_duplicate() {
        let registry = ToolRegistry::new();
        let tool = Tool::new("dup", "test", ToolCategory::FileSystem, RiskLevel::Low);

        registry.register(tool.clone()).unwrap();
        let result = registry.register(tool);
        assert!(result.is_err());
    }

    #[test]
    fn test_by_category() {
        let registry = ToolRegistry::new();
        registry
            .register(Tool::new(
                "file_tool",
                "file",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            ))
            .unwrap();
        registry
            .register(Tool::new(
                "git_tool",
                "git",
                ToolCategory::Git,
                RiskLevel::Low,
            ))
            .unwrap();

        let file_tools = registry.by_category(&ToolCategory::FileSystem);
        assert_eq!(file_tools.len(), 1);
        assert_eq!(file_tools[0].name, "file_tool");
    }

    #[test]
    fn test_by_risk_level() {
        let registry = ToolRegistry::new();
        registry
            .register(Tool::new(
                "low",
                "l",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            ))
            .unwrap();
        registry
            .register(Tool::new(
                "high",
                "h",
                ToolCategory::Command,
                RiskLevel::High,
            ))
            .unwrap();

        // 只获取低风险工具
        let low_risk = registry.by_risk_level(&RiskLevel::Low);
        assert_eq!(low_risk.len(), 1);
        assert_eq!(low_risk[0].name, "low");

        // 获取低+中+高风险工具
        let up_to_high = registry.by_risk_level(&RiskLevel::High);
        assert_eq!(up_to_high.len(), 2);
    }

    #[test]
    fn test_builtin_tools() {
        let registry = ToolRegistry::default();
        assert!(registry.count() > 0);
        assert!(registry.contains("read_file"));
        assert!(registry.contains("run_command"));
        // v1.0.440：web_search 是延迟工具，在延迟池而非活跃表。
        // 用 get()（会回退查延迟池）校验"工具确实存在"，而不是 contains()。
        assert!(registry.is_deferred("web_search"));
        assert!(registry.get("web_search").is_some());
    }

    #[test]
    fn test_list_available_tools_registered() {
        // v1.0.388：list_available_tools 是 executor 特殊处理的"元工具"，
        // 不进入模型可见注册表（避免模型把发现工具当成普通能力反复调用），
        // 但 ToolExecutor::execute 始终能响应这个名字。
        let registry = ToolRegistry::default();
        assert!(!registry.contains("list_available_tools"));
    }

    #[test]
    fn test_list_mcp_servers_registered() {
        // v1.0.388：list_mcp_servers 同为 executor 特殊处理的元工具，不进注册表。
        let registry = ToolRegistry::default();
        assert!(!registry.contains("list_mcp_servers"));
    }
}
