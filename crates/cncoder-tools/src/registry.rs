// =============================================================================
// CnCoder Tools - 工具注册表
// =============================================================================
// 工具注册表负责管理所有已注册的工具，提供：
// 1. 工具注册与注销
// 2. 工具按名称/分类查询
// 3. 工具列表导出（用于 Prompt 构建）
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::mcp::McpTool;
use crate::types::{CustomToolConfig, RiskLevel, Tool, ToolCategory, ToolUsageStat};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// 工具注册表
///
/// 维护所有可用工具的注册信息。
/// 工具按名称索引，支持按分类和风险等级筛选。
///
/// 使用 `RwLock` 实现内部可变性，所有方法均接受 `&self`，
/// 从而允许通过 `Arc<ToolRegistry>` 共享并动态注册/注销工具。
pub struct ToolRegistry {
    /// 工具映射表（名称 → 工具定义）
    tools: RwLock<HashMap<String, Tool>>,

    /// 分类索引（分类 → 工具名称列表）
    category_index: RwLock<HashMap<ToolCategory, Vec<String>>>,
}

impl ToolRegistry {
    /// 创建空的工具注册表
    pub fn new() -> Self {
        Self {
            tools: RwLock::new(HashMap::new()),
            category_index: RwLock::new(HashMap::new()),
        }
    }

    /// 注册工具
    ///
    /// # 参数
    /// - `tool`: 工具定义
    ///
    /// # 错误
    /// - `ToolError::NameConflict`: 工具名称已存在
    pub fn register(&self, tool: Tool) -> ToolResult<()> {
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

        tracing::debug!("注销工具: {}", name);
        Ok(tool)
    }

    /// 获取工具定义
    ///
    /// 返回工具的克隆（因为内部使用 `RwLock`，引用无法跨锁返回）。
    pub fn get(&self, name: &str) -> Option<Tool> {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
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
    /// 返回所有工具的克隆列表。
    pub fn all(&self) -> Vec<Tool> {
        self.tools
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// 按分类获取工具
    ///
    /// 返回匹配分类的工具克隆列表。
    pub fn by_category(&self, category: &ToolCategory) -> Vec<Tool> {
        let tools = self.tools.read().unwrap_or_else(|e| e.into_inner());
        self.category_index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(category)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|n| tools.get(n).cloned())
                    .collect()
            })
            .unwrap_or_default()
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

    /// 清空注册表
    pub fn clear(&self) {
        self.tools.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.category_index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// 注册单个 MCP 工具
    ///
    /// 将 MCP 服务器提供的工具注册到工具注册表中，
    /// 工具名称格式为 `mcp__{server_name}__{tool_name}`，
    /// 以便与内置工具区分，并在执行时路由到正确的 MCP 服务器。
    pub fn register_mcp_tool(&self, tool: McpTool, server_name: String) {
        let registered_name = crate::types::sanitize_tool_name(&format!("mcp__{}__{}", server_name, tool.name));
        let risk = Self::infer_mcp_tool_risk(&server_name, &tool.name);
        let registered = Tool::new(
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
        .with_parallelizable(true); // MCP 工具默认可并发

        let mut tools = self.tools.write().unwrap_or_else(|e| e.into_inner());

        // 忽略名称冲突（MCP 工具可能重复注册）
        if tools.contains_key(&registered_name) {
            tracing::debug!("MCP 工具 '{}' 已注册，跳过重复注册", registered_name);
            return;
        }

        let name = registered.name.clone();
        let category = registered.category.clone();

        tools.insert(name.clone(), registered);
        drop(tools); // 释放写锁，避免同时持有两把写锁

        self.category_index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry(category)
            .or_default()
            .push(name.clone());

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
    pub fn unregister_mcp_tools(&self, server_name: &str) {
        let prefix = format!("mcp__{}__", crate::types::sanitize_tool_name(server_name));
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
                let last_used = tool
                    .last_used
                    .lock()
                    .ok()
                    .and_then(|guard| {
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
    /// 注册 CnCoder 的核心内置工具，包括文件操作、命令执行、
    /// 代码分析、Git 操作、网络搜索等。
    pub fn register_builtin_tools(&self) -> ToolResult<()> {
        // ── 文件系统工具 ──
        self.register(
            Tool::new(
                "read_file",
                "读取文件内容。当需要查看文件内容时使用。设置 with_hashes=true 可获取每行的内容哈希，配合 hash_edit 工具实现低 token 精准编辑。行范围参数规则：start_line 与 offset 二选一，二者不可混用；一旦用 start_line/end_line（或 offset/limit）指定了行范围，结束行必须大于起始行（end_line ≥ start_line），offset+limit 必须构成正的读取范围，否则调用会失败。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径（必需）。示例: E:/path/to/file.php"}, "path": {"type": "string", "description": "文件绝对路径（必需）。示例: E:/path/to/file.php"},
                    "offset": {"type": "integer", "description": "起始行号（0-based，与 start_line 二选一）"},
                    "limit": {"type": "integer", "description": "读取行数"},
                    "start_line": {"type": "integer", "description": "起始行号（1-based，与 offset 二选一）"},
                    "end_line": {"type": "integer", "description": "结束行号（1-based，必须大于等于 start_line，与 start_line 搭配使用）"},
                    "with_hashes": {"type": "boolean", "description": "是否在每行添加内容哈希注释（用于 hash_edit 工具）"}
                },
                "required": []
            })),
        )?;

        // B1：本地保留工具结果的恢复读取（对齐 Reasonix `session_tool_result`）
        // 工具输出因过长被截断时，完整内容仍保存在本地；模型调用本工具
        // 按 tool_call_id 分页读取，避免重新调用原始工具获取完整输出。
        self.register(
            Tool::new(
                "read_tool_result",
                "读取本地保留的完整工具结果。当工具返回内容被截断（结果末尾出现[完整结果已暂存于本地，可用 read_tool_result 工具读取]提示）时，用本工具按 tool_call_id 分页读取被省略的完整内容。参数 tool_call_id 必须取自工具结果提示中的 ID。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(15)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "tool_call_id": {"type": "string", "description": "工具结果提示中的 tool_call_id（必需）"},
                    "page": {"type": "integer", "description": "页号（0-based，默认 0）"},
                    "page_size": {"type": "integer", "description": "每页字符数（200-20000，默认 4000）"}
                },
                "required": ["tool_call_id"]
            })),
        )?;

        self.register(
            Tool::new(
                "write_file",
                "写入文件内容。当需要创建或覆盖文件时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径"}, "path": {"type": "string", "description": "文件绝对路径"},
                    "content": {"type": "string", "description": "文件内容"}
                },
                "required": ["content"]
            })),
        )?;

        self.register(
            Tool::new(
                "edit_file",
                "编辑文件（查找替换）。当需要修改文件中的特定内容时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径"}, "path": {"type": "string", "description": "文件绝对路径"},
                    "old_str": {"type": "string", "description": "要替换的旧内容"},
                    "old_string": {"type": "string", "description": "要替换的旧内容（别名: old_str）"},
                    "new_str": {"type": "string", "description": "替换后的新内容"},
                    "new_string": {"type": "string", "description": "替换后的新内容（别名: new_str）"},
                    "start_line": {"type": "integer", "description": "1-based 行号，用于多匹配时缩小搜索范围"},
                    "replace_all": {"type": "boolean", "description": "是否替换所有匹配（默认 false，多匹配时需配合 start_line 或设为 true）"}
                },
                // required 置空：executor 通过 get_old_str_arg/get_new_str_arg 同时接受
                // old_str/new_str 与别名 old_string/new_string。若在此强制 old_str/new_str，
                // 模型使用别名 old_string/new_string 时会在参数校验层被立即拒绝（dur=0），
                // 导致 edit 从未到达 executor。缺失参数时由 executor 给出 "缺少必需参数 old_str (或 old_string)" 的清晰错误。
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "delete_file",
                "删除文件。谨慎使用！",
                ToolCategory::FileSystem,
                RiskLevel::Dangerous,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "要删除的文件绝对路径"}, "path": {"type": "string", "description": "要删除的文件绝对路径"}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "apply_patch",
                "结构化 Patch 工具，支持 replace/insert/delete/create 四种操作，比简单字符串替换更精确安全。当需要精确修改文件内容时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "operations": {
                        "type": "array",
                        "description": "要执行的 Patch 操作列表",
                        "items": {
                            "type": "object",
                            "properties": {
                                "type": {"type": "string", "enum": ["replace","insert","delete","create"], "description": "操作类型（可省略；工具会从字段组合自动推断 replace/insert）"},
                                "file_path": {"type": "string", "description": "文件路径（相对于项目根目录）"}, "path": {"type": "string", "description": "文件路径（相对于项目根目录）"},
                                "old_content": {"type": "string", "description": "要替换的旧内容（replace 操作需要）"},
                                "new_content": {"type": "string", "description": "替换后的新内容（replace 操作需要）"},
                                "after": {"type": "string", "description": "插入位置前的内容（insert 操作需要）"},
                                "content": {"type": "string", "description": "要插入或删除的内容"}
                            }
                        }
                    }
                },
                "required": ["operations"]
            })),
        )?;

        self.register(
            Tool::new(
                "hash_edit",
                "内容哈希编辑工具（Hashline）。通过行内容哈希精准定位行，实现低 token 编辑。先用 read_file(with_hashes=true) 读取带哈希的内容，再用本工具通过哈希引用进行编辑。支持 hash_replace/hash_delete/hash_insert_after/hash_insert_before/hash_replace_range 五种操作。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "edits": {
                        "type": "array",
                        "description": "要执行的哈希编辑操作列表",
                        "items": {
                            "type": "object",
                            "properties": {
                                "type": {"type": "string", "enum": ["hash_replace", "hash_delete", "hash_insert_after", "hash_insert_before", "hash_replace_range"], "description": "操作类型"},
                                "file_path": {"type": "string", "description": "文件路径（相对于项目根目录）"}, "path": {"type": "string", "description": "文件路径（相对于项目根目录）"},
                                "hash": {"type": "string", "description": "目标行哈希（12 字符 hex）"},
                                "start_hash": {"type": "string", "description": "起始行哈希（hash_replace_range 需要）"},
                                "end_hash": {"type": "string", "description": "结束行哈希（hash_replace_range 需要）"},
                                "new_content": {"type": "string", "description": "替换后的新内容（hash_replace/hash_replace_range 需要）"},
                                "content": {"type": "string", "description": "要插入的内容（hash_insert_after/hash_insert_before 需要）"},
                                "anchor_hash": {"type": "string", "description": "可选：相邻行哈希，用于哈希冲突时消歧"},
                                "anchor_position": {"type": "string", "enum": ["before", "after"], "description": "锚点位置：before=锚点在目标行之前，after=锚点在目标行之后"}
                            },
                            "required": ["type"]
                        }
                    }
                },
                "required": ["edits"]
            })),
        )?;

        self.register(
            Tool::new(
                "insert_at_line",
                "在指定行号前插入内容",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "文件路径"},
                    "line": {"type": "integer", "description": "插入位置行号（1-based，在该行之前插入）"},
                    "content": {"type": "string", "description": "要插入的内容"}
                },
                "required": ["file", "line", "content"]
            })),
        )?;

        self.register(
            Tool::new(
                "replace_lines",
                "替换指定行范围的内容",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "文件路径"},
                    "start_line": {"type": "integer", "description": "起始行号（1-based，包含）"},
                    "end_line": {"type": "integer", "description": "结束行号（1-based，包含）"},
                    "content": {"type": "string", "description": "替换内容"}
                },
                "required": ["file", "start_line", "end_line", "content"]
            })),
        )?;

        self.register(
            Tool::new(
                "undo_edit",
                "撤销最近一次文件编辑操作（从撤销栈恢复）",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 撤销涉及写操作，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            })),
        )?;

        self.register(
            Tool::new(
                "multi_edit",
                "对单个文件执行多次查找替换操作（原子性：全部成功或全部失败）。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "要编辑的文件路径（优先使用；若未传则尝试从 edits[0].file_path 推断）"},
                    "file_path": {"type": "string", "description": "要编辑的文件路径（别名: file）"},
                    "edits": {
                        "type": "array",
                        "description": "编辑操作列表，按顺序依次应用",
                        "items": {
                            "type": "object",
                            "properties": {
                                "file_path": {"type": "string", "description": "文件路径（可选：若外层 file 未传，executor 会尝试从此字段推断；别名 file/path 同样接受）"},
                                "file": {"type": "string", "description": "文件路径（别名: file_path）"},
                                "path": {"type": "string", "description": "文件路径（别名: file_path）"},
                                "old_text": {"type": "string", "description": "要查找的文本"},
                                "old_str": {"type": "string", "description": "要查找的文本（别名: old_text）"},
                                "old_string": {"type": "string", "description": "要查找的文本（别名: old_text）"},
                                "new_text": {"type": "string", "description": "替换为的文本"},
                                "new_str": {"type": "string", "description": "替换为的文本（别名: new_text）"},
                                "new_string": {"type": "string", "description": "替换为的文本（别名: new_text）"},
                                "occurrence": {"type": "integer", "description": "替换第几次出现（1-based），不指定则替换第一处"}
                            },
                            // required 置空：executor 接受 old_text/old_str/old_string 与
                            // new_text/new_str/new_string 别名；缺失参数时由 executor 给出清晰错误。
                            "required": []
                        }
                    }
                },
                // required 仅保留 edits；file 改为可选——executor 先取外层 file/file_path，
                // 缺失则从 edits[0].file_path 推断。模型经常把 multi_edit 当作 multi_file_edit
                // 用，在 edits 每项里放 file_path 而忘了外层 file，强制 required 会在 schema 校验层
                // 直接 dur=0 拒绝调用。
                "required": ["edits"]
            })),
        )?;

        self.register(
            Tool::new(
                "multi_file_edit",
                "对多个文件执行原子查找替换（全部成功才提交，任一失败自动回滚）。当需要同时修改多个相互依赖的文件（如重命名被多处引用的函数、跨文件重构）时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 多文件写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "description": {"type": "string", "description": "事务描述（如 '重命名 UserService 并更新调用方'）"},
                    "edits": {
                        "type": "array",
                        "description": "多文件编辑操作列表，每个元素针对一个文件的一次替换",
                        "items": {
                            "type": "object",
                            "properties": {
                                "file_path": {"type": "string", "description": "文件绝对路径（别名 path/file 同样接受）"}, "path": {"type": "string", "description": "文件绝对路径（别名: file_path）"}, "file": {"type": "string", "description": "文件绝对路径（别名: file_path）"},
                                "old_str":  {"type": "string", "description": "要替换的旧内容（在所属文件内必须唯一匹配）"},
                                "old_string":  {"type": "string", "description": "要替换的旧内容（别名: old_str）"},
                                "new_str":  {"type": "string", "description": "替换后的新内容"},
                                "new_string":  {"type": "string", "description": "替换后的新内容（别名: new_str）"}
                            },
                            // required 置空：executor 接受 old_str/old_string 与 new_str/new_string 别名；
                            // 缺失参数时由 executor 给出清晰错误，避免参数校验层因别名被拒（dur=0）。
                            "required": []
                        }
                    }
                },
                // description 改为可选：缺失时 executor 自动生成默认描述，
                // 避免因模型不传 description 导致 schema 校验拒绝（dur=0）。
                "required": ["edits"]
            })),
        )?;

        self.register(
            Tool::new(
                "syntax_aware_edit",
                "语法感知编辑（重命名符号、添加导入等）",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "文件路径"},
                    "language": {"type": "string", "description": "编程语言（自动检测如果未指定）"},
                    "action": {"type": "string", "enum": ["rename_symbol", "add_import", "remove_unused"], "description": "操作类型"},
                    "target": {"type": "string", "description": "要操作的符号名（rename_symbol 时必需）"},
                    "new_name": {"type": "string", "description": "新名称（rename_symbol 时必需）"},
                    "import_statement": {"type": "string", "description": "导入语句（add_import 时必需）"}
                },
                "required": ["file", "action"]
            })),
        )?;

        self.register(
            Tool::new(
                "search_files",
                "按 glob 模式搜索文件。当需要查找匹配特定模式的文件时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "glob 模式，如 **/*.rs"},
                    "query": {"type": "string", "description": "glob 模式（别名: pattern）"},
                    "search": {"type": "string", "description": "glob 模式（别名: pattern）"},
                    "path": {"type": "string", "description": "搜索根目录"}, "file_path": {"type": "string", "description": "搜索根目录"}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "search_content",
                "搜索文件内容（类似 grep）。当需要在文件中查找特定文本或正则表达式时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "搜索模式（支持正则表达式）"},
                    "query": {"type": "string", "description": "搜索模式（别名: pattern）"},
                    "search": {"type": "string", "description": "搜索模式（别名: pattern）"},
                    "path": {"type": "string", "description": "搜索路径（文件或目录）"}, "file_path": {"type": "string", "description": "搜索路径（文件或目录）"},
                    "glob": {"type": "string", "description": "文件过滤 glob"}
                },
                "required": []
            })),
        )?;

        // ── 命令执行工具 ──
        self.register(
            Tool::new(
                "run_command",
                "执行 shell 命令。当需要运行终端命令时使用。支持后台执行。\n\
                 ⚠️ 环境：具体操作系统与 Shell 类型以系统提示词中的「环境信息」段为准（安装/启动时已确定）。\n\
                 Windows 使用 PowerShell 7（pwsh，已默认配置；极少数未安装时才回退旧版 5.1），\n\
                 语法示例：Get-ChildItem、Move-Item、Copy-Item、Remove-Item；\n\
                 Linux/macOS 用 POSIX 语法（ls、mv、cp、rm）。禁止使用与本机环境不兼容的命令\n\
                 （如 Windows 下跑 bash 的 ls/mv，会报'不是内部或外部命令'）。\n\
                 📜 多行/复杂脚本不要内联：执行多行 PHP/Node/Python 等代码时，\n\
                 不要用 `php -r '多行'`、`node -e '多行'` 这类内联形式（引号/变量转义极易出错），\n\
                 应先用 write_file 写入临时脚本文件（如 ./.cncoder_tmp_check.php），再执行 `php 文件路径`，\n\
                 完成后删除临时文件；Python/JavaScript 代码片段可直接用 run_python/run_javascript（内部已走临时文件）。\n\
                 🎯 工具优先：移动文件/重命名→请用 move_file；复制→copy_file；删除→delete_file；创建/写入→write_file；\n\
                 修改现有文件→edit_file；批量改名→rename_symbol。这些专用工具比手写 shell 更可靠、输出更精简。\n\
                 仅在确需执行外部程序（git、dart、flutter、pytest 等）时才使用本工具。",
                ToolCategory::Command,
                RiskLevel::High,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "要执行的命令"},
                    "cwd": {"type": "string", "description": "工作目录"},
                    "timeout_ms": {"type": "integer", "description": "超时时间（毫秒）"},
                    "run_in_background": {"type": "boolean", "description": "是否在后台运行（不阻塞，返回进程 ID）", "default": false},
                    "timeout_to_background": {"type": "boolean", "description": "超时后自动转为后台执行（不终止进程，返回后台进程 ID）", "default": false}
                },
                "required": ["command"]
            }))
            .with_parallelizable(false) // 可能有副作用，需串行
            .with_timeout(300),
        )?;

        // ── 代码执行工具（Python / JavaScript）──
        self.register(
            Tool::new(
                "run_python",
                "执行 Python 代码并返回输出。用于运行 Python 代码片段（提供 code 参数）。\n\
                 ⚠️ 注意：执行 shell 命令（如 git、pytest、cd、pip 安装等）请使用 run_command 并传 command 参数，\n\
                 不要往本工具传 shell 命令。若确有需要，本工具也可接受 command 参数并自动转给 run_command 处理。",
                ToolCategory::Command,
                RiskLevel::High,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "code": {"type": "string", "description": "要执行的 Python 代码（与 command 二选一）"},
                    "command": {"type": "string", "description": "要执行的 shell 命令（兼容回退：若误传命令给本工具，将自动转交 run_command 执行）"},
                    "timeout": {"type": "integer", "description": "超时秒数（默认 30，最大 120）", "default": 30}
                },
                "required": []
            }))
            .with_parallelizable(false) // 可能有副作用，需串行
            .with_timeout(60),
        )?;

        self.register(
            Tool::new(
                "run_javascript",
                "执行 JavaScript 代码并返回输出。当需要运行 JavaScript 代码片段时使用。",
                ToolCategory::Command,
                RiskLevel::High,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "code": {"type": "string", "description": "要执行的 JavaScript 代码"},
                    "timeout": {"type": "integer", "description": "超时秒数（默认 30，最大 120）", "default": 30}
                },
                "required": ["code"]
            }))
            .with_parallelizable(false) // 可能有副作用，需串行
            .with_timeout(60),
        )?;

        // ── 后台命令管理工具 ──
        self.register(
            Tool::new(
                "check_command",
                "检查后台命令的执行状态和输出。当需要查看后台运行的命令结果时使用。",
                ToolCategory::Command,
                RiskLevel::Low,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "后台进程 ID"}
                },
                "required": ["id"]
            }))
            .with_parallelizable(true),
        )?;

        self.register(
            Tool::new(
                "list_background_commands",
                "列出所有后台运行的命令及其状态。",
                ToolCategory::Command,
                RiskLevel::Low,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {}
            }))
            .with_parallelizable(true),
        )?;

        self.register(
            Tool::new(
                "kill_background_command",
                "终止指定的后台命令。",
                ToolCategory::Command,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "要终止的后台进程 ID"}
                },
                "required": ["id"]
            }))
            .with_parallelizable(false),
        )?;

        // ── Git 工具 ──
        self.register(
            Tool::new(
                "git_diff",
                "查看 Git 差异。当需要查看代码变更时使用。",
                ToolCategory::Git,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "staged": {"type": "boolean", "description": "是否只查看已暂存的变更（默认 false）"},
                    "args": {"type": "string", "description": "额外传递给 'git diff' 的参数（如 '--stat'、'HEAD~1'、'src/'）"},
                    "intent": {"type": "string", "description": "操作意图说明（不影响执行，仅用于 LLM 自我提示）"}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "git_status",
                "查看 Git 仓库状态。",
                ToolCategory::Git,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({"type": "object", "properties": {}})),
        )?;

        // ── 网络工具 ──
        self.register(
            Tool::new(
                "web_search",
                "搜索互联网内容。当需要获取最新信息时使用。国内网络自动优先使用 Bing 国内版，失败时自动降级到 DuckDuckGo。",
                ToolCategory::Network,
                RiskLevel::Medium,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "搜索查询"},
                    "pattern": {"type": "string", "description": "搜索查询（别名: query）"},
                    "search": {"type": "string", "description": "搜索查询（别名: query）"},
                    "num": {"type": "integer", "description": "结果数量", "default": 5}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "web_fetch",
                "获取网页内容并转为 Markdown/纯文本。当需要读取特定 URL 的内容时使用。",
                ToolCategory::Network,
                RiskLevel::Medium,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "网页 URL"},
                    "format": {
                        "type": "string",
                        "enum": ["markdown", "text", "raw"],
                        "description": "输出格式：markdown=转 Markdown（默认，适合 LLM 消费）；text=去标签纯文本；raw=原始响应体",
                        "default": "markdown"
                    },
                    "max_length": {
                        "type": "integer",
                        "description": "返回内容最大字符数（默认 50000）",
                        "default": 50000
                    }
                },
                "required": ["url"]
            })),
        )?;

        // ── 本地模型探测工具 ──
        self.register(
            Tool::new(
                "list_ollama_models",
                "列出本地 Ollama 服务已安装的模型及能力（视觉/工具调用支持）。仅访问 localhost。",
                ToolCategory::Network,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(10)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "base_url": {
                        "type": "string",
                        "description": "Ollama 根地址（默认 http://localhost:11434，不含 /v1）",
                        "default": "http://localhost:11434"
                    }
                },
                "required": []
            })),
        )?;

        // ── 项目管理工具 ──
        self.register(
            Tool::new(
                "todo_write",
                "管理任务列表。当需要追踪多步骤任务进度时使用。",
                ToolCategory::ProjectManagement,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 无副作用，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "description": "任务列表。每个元素是一个对象",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string", "description": "任务描述（推荐）"},
                                "description": {"type": "string", "description": "任务描述（content 的别名）"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "completed"], "description": "任务状态"},
                                "priority": {"type": "string", "enum": ["high", "medium", "low"], "description": "优先级"}
                            },
                            "required": ["content"]
                        }
                    },
                    "merge": {"type": "boolean", "description": "是否合并到现有列表（默认 false，即全量替换）"}
                },
                "required": ["todos"]
            })),
        )?;

        // ── 会话记忆工具 ──
        // 让模型在上下文压缩后仍能主动检索持久化会话历史，找回被压缩/摘要化的早期消息
        self.register(
            Tool::new(
                "search_session_history",
                "从持久化的会话历史中搜索关键词。当你感觉上下文压缩后忘记了之前讨论过的内容（如用户最初给的需求列表、之前做过的决定、代码片段的来源），用本工具搜索。query 写你想找的关键词，用空格分隔多关键词（AND 匹配）。返回带角色和消息序号的匹配片段，支持你定位到完整原始内容。",
                ToolCategory::ProjectManagement,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "搜索关键词，大小写不敏感。空格分隔多关键词时 AND 匹配（同时出现）。"
                    },
                    "max_results": {
                        "type": "integer",
                        "description": "最多返回多少条匹配（默认 10，最大 50）。",
                        "default": 10
                    },
                    "role": {
                        "type": "string",
                        "enum": ["user", "assistant", "tool"],
                        "description": "可选，按角色过滤搜索范围。"
                    }
                },
                "required": ["query"]
            })),
        )?;

        // ── 直接读取会话历史（比关键词搜索更可靠的回忆方式） ──
        self.register(
            Tool::new(
                "read_session_history",
                "按时间顺序直接读取会话历史的完整消息，不要用关键词搜索猜内容——当你忘记用户最初的完整任务清单、或者需要回忆之前的对话上下文时，用本工具从头到尾浏览。优先用 events 账本（保留压缩前原文），比 messages 数组更完整。返回格式化的消息列表，每条带序号、角色和完整文本。\n\
                 【智能 fallback】如果你不指定 session_id，工具会从最新活跃会话开始读；若最新会话没有可展示消息（比如被 role_filter 全过滤了、或是刚创建的空会话），会自动读次新的、再次新的，最多尝试 max_fallback_sessions+1 个后停止。找到即返回，不会一次性读全部。这让你不需要先调 list_sessions 再反复试 session_id。",
                ToolCategory::ProjectManagement,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "可选，指定要读取的会话 ID。不填则从最新活跃会话开始读，若为空自动 fallback 到次新的（最多 max_fallback_sessions 次）。"
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["messages", "events", "all"],
                        "description": "数据源：events=压缩前原始内容（推荐，最完整）；messages=当前工作视图（压缩后可能是摘要）；all=events 优先，无 events 时 fallback messages（默认）。",
                        "default": "all"
                    },
                    "from_offset": {
                        "type": "integer",
                        "description": "从第几条开始读（0-based，默认 0 即从头开始）。配合 count 可以分段读取。",
                        "default": 0
                    },
                    "count": {
                        "type": "integer",
                        "description": "读取多少条消息（默认 30，最大 100）。如果消息很长可以设小一点分段读。",
                        "default": 30
                    },
                    "role_filter": {
                        "type": "string",
                        "enum": ["user", "assistant", "tool"],
                        "description": "可选，只读取指定角色的消息。比如只想看用户原始指令就设 role_filter=user。"
                    },
                    "max_fallback_sessions": {
                        "type": "integer",
                        "description": "可选（默认 3）。当不指定 session_id 时，从最新开始读，若返回空则自动读次新的，最多额外尝试多少个后停止。设为 0 表示只读最新一个。",
                        "default": 3
                    }
                }
            })),
        )?;

        // ── 列出最近活跃的会话 ──
        self.register(
            Tool::new(
                "list_sessions",
                "列出最近活跃的会话 ID、标题、更新时间和消息数。当你需要读取特定历史会话但不确定 session_id 时，先用本工具列出可用会话，再把目标会话的 ID 传给 read_session_history。",
                ToolCategory::ProjectManagement,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "description": "最多列出多少个会话（默认 10，最大 30）。",
                        "default": 10
                    }
                }
            })),
        )?;

        // ── 用户交互工具 ──
        self.register(
            Tool::new(
                "ask_user",
                "向用户提问，等待用户回答后继续。可通过 ask_kind 选择交互方式：select=选项单选（默认，需提供 options）、confirm=确认/取消、input=单行文本输入、editor=多行编辑。需要用户做明确决策时用 select/confirm；需要用户提供自由文本或代码时用 input/editor。",
                ToolCategory::UserInteraction,
                RiskLevel::Low,
            )
            .with_parallelizable(false) // 需要用户交互，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "要问的问题（简洁明了）"},
                    "ask_kind": {
                        "type": "string",
                        "enum": ["select", "confirm", "input", "editor"],
                        "description": "提问方式：select=选项单选（默认），confirm=确认按钮，input=单行文本输入，editor=多行文本编辑"
                    },
                    "options": {
                        "type": "array",
                        "description": "选项列表（仅 ask_kind=select 时需要），每项是供用户选择的具体选项。最后一项建议为\"其它\"让用户自行输入",
                        "items": {"type": "string"}
                    },
                    "placeholder": {
                        "type": "string",
                        "description": "输入框占位提示（ask_kind=input/editor 时使用）"
                    },
                    "submission_schema": {
                        "type": "object",
                        "description": "结构化回填 schema（可选）。声明用户应填写/选择的字段名与含义，如 {\"field\":\"目标文件路径\",\"field2\":\"实现方案\"}；用户提交后以前后端返回的字段化对象回填。纯文本类提问可省略。"
                    }
                },
                "required": ["question"]
            })),
        )?;

        // ── 子代理工具（v1.0.316 增强：详细说明 + 并行版本） ──
        self.register(
            Tool::new(
                "task",
                "启动一个子代理（独立 Agent Loop）执行子任务。适用场景：① 单一的复杂子任务（如'帮我实现用户认证模块'）② 探索/理解某个模块（explore 类型，只读）③ 制定/优化计划（plan 类型，只读）。\n\
                 三种子代理类型区别：\n\
                 - explore：只读权限，最大 10 轮，可用 read_file/read_file_lines/list_directory/grep_search/search_files/search_content 与 codegraph 图谱等全套只读工具。适合区域探索、结构分析、只读排查。\n\
                 - plan：只读权限，最大 15 轮，适合制定方案、评估可行性、输出计划清单。\n\
                 - general：完整读写权限（除不能再调用 task 防递归），最大 20 轮。适合实际执行文件修改、运行命令等需要写操作的任务。\n\
                 返回子代理的执行结果文本（成功/失败 + 错误信息）。\n\
                 ⚠️ 需要覆盖多个区域/模块（如'全面检查本项目'）时，禁止逐个区域串行调用本工具——改用 run_subagents_parallel 一次并行派出 3 个子代理（上限 4）。",
                ToolCategory::ProjectManagement,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "description": {"type": "string", "description": "任务的简短名称（用于日志和追踪，如'修复 CSRF 漏洞'）"},
                    "agent_type": {"type": "string", "description": "子代理类型：explore=只读探索代码 / plan=只读制定计划 / general=完整读写执行（默认 general）", "enum": ["explore", "plan", "general"]},
                    "prompt": {"type": "string", "description": "子代理的详细指令。用完整自然语言描述你想要它做什么、产出什么结果。子代理会启动独立 Agent Loop，自己做工具调用直到产出最终答案"}
                },
                "required": ["description", "prompt"]
            }))
            .with_parallelizable(true), // 改 true：让主代理一轮内可同时派发多个 task，executor 层并行分发
        )?;

        // ── 并行子代理工具（v1.0.316 新增：真正的并行执行） ──
        self.register(
            Tool::new(
                "run_subagents_parallel",
                "同时启动**多个**子代理并行执行互不重叠的子任务（上限 4 个，建议 3 个），主代理等全部完成后汇总结果。\n\
                 ⚠️ 动手前先自问：这个任务能不能切成几块互不重叠的工作？能切就用本工具，**不要自己一个文件一个文件地顺序读**。\n\
                 必须优先使用本工具的场景：\n\
                 - **宽泛任务可切分**：'全面细致地检查/审查本项目并修 bug'、'排查所有模块的 XX 问题'、'先完整理解项目再动手'、'大范围重构'、'给全项目补测试' → 按目录/模块/关注点切成 3 个（最多 4 个）互不重叠区域并行做\n\
                 - 用户给了 2+ 项独立 bug 要修（不同文件/模块）\n\
                 - 批量重构/替换（不同文件但同类型操作）\n\
                 - 多个独立功能同时开发\n\
                 - 代码库不同区域的同时探索（agent_type=explore，具备全套只读工具）\n\
                 \n\
                 切分原则：按**区域**切而非按步骤切；每个子代理负责互不重叠的文件/模块，prompt 中要求它返回结论清单（发现的问题 + 文件:行 + 证据 + 是否已修复）；子代理之间不互相协调，汇总/补漏由主代理负责。\n\
                 \n\
                 返回一个合并的结果文本，包含每个子代理的任务名称、成功/失败状态、输出摘要。",
                ToolCategory::ProjectManagement,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "description": "要并行执行的子任务数组（建议 3 个，上限 4 个）。每个任务含 description、agent_type、prompt 三个字段，含义同 task 工具。给每个子代理的任务量不宜过大（目标 15 分钟内可完成），超出应拆分为更小的互不重叠子任务。",
                        "items": {
                            "type": "object",
                            "properties": {
                                "description": {"type": "string", "description": "子任务简短名称"},
                                "agent_type": {"type": "string", "description": "explore/plan/general（默认 general）", "enum": ["explore", "plan", "general"]},
                                "prompt": {"type": "string", "description": "子任务的完整指令"}
                            },
                            "required": ["description", "prompt"]
                        }
                    }
                },
                "required": ["tasks"]
            }))
            .with_parallelizable(false), // 并行工具本身需串行调用（一次派发一批子代理）
        )?;

        // ── 文件系统工具（新增） ──
        self.register(
            Tool::new(
                "list_directory",
                "列出目录内容。当需要查看目录下的文件和子目录时使用。\n\
                 path 可省略：不传时默认列出当前项目根目录。\n\
                 ⚠️ 建议：默认不要开启 recursive（会递归到每个子目录，大项目结果很庞大占用大量上下文）。\n\
                 需要定位特定类型文件时，优先用 search_files / grep_search 按关键词定向搜索，输出更精简。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "目录路径（可省略，默认项目根目录）"}, "file_path": {"type": "string", "description": "目录路径（path 的别名）"},
                    "recursive": {"type": "boolean", "description": "是否递归列出子目录（默认 false；大项目谨慎开启）", "default": false}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "create_directory",
                "创建目录（含父目录）。当需要创建新目录时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "要创建的目录路径"}, "file_path": {"type": "string", "description": "要创建的目录路径"}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "move_file",
                "移动或重命名文件。当需要移动文件到新位置或重命名时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string", "description": "源文件路径"},
                    "src": {"type": "string", "description": "源文件路径（别名: source）"},
                    "destination": {"type": "string", "description": "目标文件路径"},
                    "dst": {"type": "string", "description": "目标文件路径（别名: destination）"}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "copy_file",
                "复制文件。当需要将文件复制到新位置时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 写入，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string", "description": "源文件路径"},
                    "src": {"type": "string", "description": "源文件路径（别名: source）"},
                    "destination": {"type": "string", "description": "目标文件路径"},
                    "dst": {"type": "string", "description": "目标文件路径（别名: destination）"}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "get_file_info",
                "获取文件元信息（大小、修改时间、是否目录等）。当需要了解文件属性时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件路径"}, "file_path": {"type": "string", "description": "文件路径"}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "read_file_lines",
                "读取文件指定行范围。当需要精确读取文件某几行内容时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件路径（推荐参数名）。示例: E:/path/to/file.php"},
                    "file_path": {"type": "string", "description": "文件路径（path 的别名，等价使用）。示例: E:/path/to/file.php"},
                    "start_line": {"type": "integer", "description": "起始行号（从 1 开始，含）。规范参数名。别名: start"},
                    "end_line": {"type": "integer", "description": "结束行号（1-based，含）。规范参数名。别名: end"},
                    "start": {"type": "integer", "description": "起始行号（start_line 的别名，从 1 开始）"},
                    "end": {"type": "integer", "description": "结束行号（end_line 的别名，1-based 含）"},
                    "offset": {"type": "integer", "description": "起始行（0-based，read_file 风格别名，等价于 start_line = offset + 1）"},
                    "limit": {"type": "integer", "description": "读取行数（read_file 风格别名，与 offset 配合：end_line = offset + limit）"}
                },
                "required": []
            })),
        )?;

        // ── Git 工具（新增） ──
        self.register(
            Tool::new(
                "git_log",
                "查看 Git 提交日志。当需要查看提交历史时使用。",
                ToolCategory::Git,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "count": {"type": "integer", "description": "显示的提交数量", "default": 10},
                    "path": {"type": "string", "description": "限制到指定路径的提交"}, "file_path": {"type": "string", "description": "限制到指定路径的提交"}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "git_show",
                "查看 Git 提交内容。当需要查看某个提交的详细变更时使用。",
                ToolCategory::Git,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "revision": {"type": "string", "description": "提交哈希或引用"}
                },
                "required": ["revision"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_branch",
                "列出、创建或删除 Git 分支。当需要管理分支时使用。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 可能修改，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "create", "delete"], "description": "操作类型: list/create/delete"},
                    "name": {"type": "string", "description": "分支名称（create/delete 时必需）"}
                },
                "required": ["action"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_add",
                "暂存文件到 Git 索引。当需要将文件变更加入暂存区时使用。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 修改仓库状态，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "files": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "要暂存的文件列表（相对路径）"
                    }
                },
                "required": ["files"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_commit",
                "提交暂存的更改到 Git 仓库。当需要创建新提交时使用。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 修改仓库状态，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "message": {"type": "string", "description": "提交信息"},
                    "files": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "可选：在提交前额外暂存的文件列表（为空则仅提交已暂存的内容）"
                    }
                },
                "required": ["message"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_blame",
                "查看文件的 Git blame 信息。当需要查看每行代码的最后修改者和提交时使用。",
                ToolCategory::Git,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "文件路径（相对路径）"},
                    "start_line": {"type": "integer", "description": "起始行号（可选，从 1 开始）"},
                    "end_line": {"type": "integer", "description": "结束行号（可选）"}
                },
                "required": ["file"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_push",
                "推送本地分支到远程仓库。当需要发布本地提交到远程时使用。强制推送（force=true）会覆盖远程历史，请谨慎使用。",
                ToolCategory::Git,
                RiskLevel::High,
            )
            .with_parallelizable(false) // 写入远程，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "remote": {"type": "string", "description": "远程名称，默认 origin", "default": "origin"},
                    "branch": {"type": "string", "description": "要推送的分支名（默认当前分支）"},
                    "force": {"type": "boolean", "description": "是否强制推送，默认 false", "default": false}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "create_pull_request",
                "使用 GitHub CLI (gh) 创建 Pull Request。当需要发起代码评审时使用。需先安装 gh CLI 并完成认证。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "PR 标题（必填）"},
                    "body": {"type": "string", "description": "PR 描述"},
                    "base": {"type": "string", "description": "目标分支（默认仓库默认分支）"},
                    "head": {"type": "string", "description": "源分支（默认当前分支）"},
                    "draft": {"type": "boolean", "description": "是否创建草稿 PR，默认 false", "default": false}
                },
                "required": ["title"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_stash",
                "暂存或恢复工作区更改。支持 list/push/pop/apply/drop 操作。当需要临时保存工作区进度时使用。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 改动工作区，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "push", "pop", "apply", "drop"], "description": "stash 操作，默认 list", "default": "list"},
                    "message": {"type": "string", "description": "stash push 时的描述信息"}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "git_checkout",
                "切换分支或创建新分支。当需要切换工作分支时使用。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 改动工作区，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "branch": {"type": "string", "description": "目标分支名称（必填）"},
                    "create": {"type": "boolean", "description": "是否创建新分支（-b），默认 false", "default": false}
                },
                "required": ["branch"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_merge",
                "合并指定分支到当前分支。当需要整合其他分支的更改时使用。合并冲突时返回失败并附冲突信息。",
                ToolCategory::Git,
                RiskLevel::High,
            )
            .with_parallelizable(false) // 改动工作区/历史，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "branch": {"type": "string", "description": "要合并的分支名称（必填）"},
                    "no_ff": {"type": "boolean", "description": "是否禁用 fast-forward（--no-ff），默认 false", "default": false}
                },
                "required": ["branch"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_rebase",
                "将当前分支变基到指定分支。当需要线性化提交历史时使用。冲突时返回失败，可用 abort 中止或解决冲突后用 continue_ 继续。",
                ToolCategory::Git,
                RiskLevel::High,
            )
            .with_parallelizable(false) // 改动工作区/历史，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "branch": {"type": "string", "description": "目标基底分支名称（abort/continue_ 模式可省略）"},
                    "abort": {"type": "boolean", "description": "中止正在进行的 rebase，默认 false", "default": false},
                    "continue_": {"type": "boolean", "description": "继续冲突解决后的 rebase，默认 false", "default": false}
                }
            })),
        )?;

        // ── 代码诊断工具（对标 OpenCode LSP diagnostics） ──
        self.register(
            Tool::new(
                "check_code",
                "轻量级代码诊断：运行项目原生 checker（cargo check / tsc --noEmit / ruff check / go vet）做类型检查和静态分析。比 lint 工具快，适合编辑后即时反馈。fix=true 时尝试自动修复（仅 ruff/eslint 支持）。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读诊断，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "指定单文件检查（仅 JS/TS/Python 支持）"},
                    "fix": {"type": "boolean", "description": "是否自动修复（仅 ruff/eslint 支持），默认 false", "default": false}
                }
            })),
        )?;

        // ── Docker 容器执行（对标 Codex CLI 沙箱执行） ──
        self.register(
            Tool::new(
                "docker_run",
                "在 Docker 容器中执行命令（隔离环境）。将当前工作目录挂载到 /workspace，在指定镜像中运行命令。适合在干净环境测试、运行特定语言工具链、或隔离执行不可信代码。注意：调用前必须先确认 Docker 可用（先 run_command 执行 `docker version` 检查），若 Docker 不可用请改用 run_command 直接执行本地命令。",
                ToolCategory::System,
                RiskLevel::High,
            )
            .with_parallelizable(false) // 容器执行，需串行
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "image": {"type": "string", "description": "Docker 镜像名（如 python:3.12、node:20、rust:latest）"},
                    "command": {"type": "string", "description": "容器内执行的 shell 命令"},
                    "working_dir": {"type": "string", "description": "容器工作目录，默认 /workspace", "default": "/workspace"},
                    "mount": {"type": "boolean", "description": "是否挂载当前工作目录到 /workspace，默认 true", "default": true},
                    "remove": {"type": "boolean", "description": "执行后是否删除容器，默认 true", "default": true},
                    "env": {"type": "object", "description": "环境变量键值对"},
                    "timeout": {"type": "integer", "description": "超时秒数，默认 120", "default": 120}
                },
                "required": ["image", "command"]
            })),
        )?;

        // ── 代码分析工具（新增） ──
        self.register(
            Tool::new(
                "grep_search",
                "正则搜索文件内容。当需要使用正则表达式搜索代码时使用。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "正则表达式搜索模式"},
                    "query": {"type": "string", "description": "正则表达式搜索模式（别名: pattern）"},
                    "search": {"type": "string", "description": "正则表达式搜索模式（别名: pattern）"},
                    "path": {"type": "string", "description": "搜索路径（文件或目录）"}, "file_path": {"type": "string", "description": "搜索路径（文件或目录）"},
                    "file_pattern": {"type": "string", "description": "文件过滤 glob 模式（别名: include/glob）"},
                    "case_insensitive": {"type": "boolean", "description": "是否忽略大小写", "default": false}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "symbol_search",
                "搜索代码符号（函数/类/结构体定义）。当需要查找代码中的定义位置时使用。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "symbol": {"type": "string", "description": "要搜索的符号名称"},
                    "path": {"type": "string", "description": "搜索路径（文件或目录）"}, "file_path": {"type": "string", "description": "搜索路径（文件或目录）"}
                },
                "required": ["symbol"]
            })),
        )?;

        self.register(
            Tool::new(
                "count_lines",
                "统计代码行数。当需要了解代码规模时使用。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "文件或目录路径"}, "file_path": {"type": "string", "description": "文件或目录路径"},
                    "file_pattern": {"type": "string", "description": "文件过滤 glob 模式"}
                },
                "required": []
            })),
        )?;

        // ── 仓库符号地图（借鉴 Aider repo map） ──
        self.register(
            Tool::new(
                "repo_map",
                "生成项目仓库的符号地图概览。扫描源文件提取函数/结构体/类等符号定义，构建引用关系图，按引用频次排序输出紧凑的符号树。用于快速了解项目结构和定位关键模块。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "项目根目录路径（默认为当前工作目录）"}, "file_path": {"type": "string", "description": "项目根目录路径（默认为当前工作目录）"},
                    "max_tokens": {"type": "integer", "description": "输出最大 token 预算（约 4 字符 ≈ 1 token），默认 2000", "default": 2000}
                }
            })),
        )?;

        // ── 多文件原子编辑事务 ──
        // R2.4-CLEANUP：begin/commit/rollback/list_edit_transaction 这四个工具曾在
        // 模型工具清单中注册，但其执行 handler 全部依赖 `context.edit_transaction_callback`，
        // 而该回调在 CLI/GUI/server 所有入口统一为 None（从未真正接线），导致模型
        // 调用任何一个必然返回「编辑事务回调未配置」。与已移除的 check_code_health
        // 属同类缺陷——注册即必败的空存根。故一并移除注册，避免模型进入
        // begin→commit/rollback 的必失败流程。
        // 多文件原子编辑由 multi_edit 承担：其内部已实现优雅降级
        // （edit_transaction_callback 为 None 时退化为非事务模式，仍保证原子性）。
        // 若后续在入口真正实现 EditTransactionCallback，再单独恢复上述工具注册。

        // ── 系统工具（新增） ──
        self.register(
            Tool::new(
                "env_info",
                "获取环境信息（操作系统、shell、PATH 等）。当需要了解运行环境时使用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {}
            })),
        )?;

        // ── 安装与环境路径工具（1.0.228） ──
        // environment_paths：权威路径文档，安装类任务必须先调用，禁止臆造路径。
        self.register(
            Tool::new(
                "environment_paths",
                "返回 CnCoder 全部权威运行时路径文档（配置/skills/plugins/agents/MCP等）。凡是涉及安装 skill、plugin、MCP，或需要读写 CnCoder 配置/目录的任务，必须先调用本工具确认真实路径，禁止臆造路径。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {}
            })),
        )?;

        // install_skill：从本地目录或 Git 仓库安装 skill。
        self.register(
            Tool::new(
                "install_skill",
                "安装 skill。source 为本地目录路径或 Git 仓库 URL；scope 为 global（默认，装到 ~/.cncoder/skills，对所有项目生效）或 project（装到 {当前项目}/.cncoder/skills）。若目录含 skills/*/SKILL.md 会自动定位到具体 skill。请先调用 environment_paths 确认真实路径。",
                ToolCategory::System,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "required": ["source"],
                "properties": {
                    "source": {"type": "string", "description": "skill 源：本地目录路径或 Git 仓库 URL"},
                    "scope": {"type": "string", "description": "global(默认) 或 project", "enum": ["global", "project"]}
                }
            })),
        )?;

        // install_plugin：从本地目录或 Git 仓库安装 plugin。
        self.register(
            Tool::new(
                "install_plugin",
                "安装 plugin。source 为本地目录路径或 Git 仓库 URL（含 SKILL.md / README.md / rules / hooks / commands / agents / mcp 任一组件即可识别为 plugin）；scope 为 global（默认，装到 ~/.cncoder/plugins）或 project（装到 {当前项目}/.cncoder/plugins）。请先调用 environment_paths 确认真实路径。",
                ToolCategory::System,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "required": ["source"],
                "properties": {
                    "source": {"type": "string", "description": "plugin 源：本地目录路径或 Git 仓库 URL"},
                    "scope": {"type": "string", "description": "global(默认) 或 project", "enum": ["global", "project"]}
                }
            })),
        )?;

        // install_mcp：把 MCP server 配置追加写入 GUI 读取的 mcp_servers.json。
        self.register(
            Tool::new(
                "install_mcp",
                "添加一个 MCP server 配置到 GUI 读取的 mcp_servers.json（原子写入，同名不覆盖）。安装完成后需重启 GUI 或重连生效；运行中连接可用 list_mcp_servers 查看。请先调用 environment_paths 确认 mcp_servers.json 的真实路径。",
                ToolCategory::System,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "required": ["name", "command"],
                "properties": {
                    "name": {"type": "string", "description": "MCP server 名称（唯一标识，同名不覆盖）"},
                    "command": {"type": "string", "description": "启动命令，如 node / python / npx"},
                    "args": {"type": "array", "items": {"type": "string"}, "description": "命令行参数数组"},
                    "env": {"type": "object", "additionalProperties": {"type": "string"}, "description": "环境变量（可选）"}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "list_processes",
                "列出运行中的进程。当需要查看系统进程时使用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "filter": {"type": "string", "description": "进程名过滤关键字"}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "disk_usage",
                "查看磁盘使用情况。当需要了解磁盘空间时使用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "要查看的路径"}, "file_path": {"type": "string", "description": "要查看的路径"}
                }
            })),
        )?;

        // ── 文件索引工具 ──
        self.register(
            Tool::new(
                "file_index",
                "获取文件索引概览：返回文件大小、行数、函数/类型定义列表。适合在读取大文件前先查看结构。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(15)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件路径"}, "path": {"type": "string", "description": "文件路径"}
                },
                "required": []
            })),
        )?;

        // ── 文件内搜索工具（RAG 分片检索）──
        self.register(
            Tool::new(
                "search_in_file",
                "在指定文件中搜索关键词并返回相关代码片段（带上下文）。这是 RAG 分片检索的核心工具，适用于大文件的按需检索。对于超过 5000 行的大文件，建议先用 file_index 查看结构，再用本工具按关键词检索相关片段。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "要搜索的文件路径"}, "path": {"type": "string", "description": "要搜索的文件路径"},
                    "query": {"type": "string", "description": "要搜索的关键词"},
                    "pattern": {"type": "string", "description": "要搜索的关键词（别名: query）"},
                    "search": {"type": "string", "description": "要搜索的关键词（别名: query）"},
                    "context_lines": {"type": "integer", "description": "每个匹配周围的上下文行数（默认 3）"},
                    "max_results": {"type": "integer", "description": "最大返回结果数（默认 10）"}
                },
                "required": []
            })),
        )?;

        // ── 文件监听工具 ──
        self.register(
            Tool::new(
                "file_watch",
                "检查文件状态或启动短暂监听。仅传 path 时返回文件大小、修改时间、类型等单次快照；同时传 duration_secs 时在指定时长内收集文件变更事件并返回事件列表。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(10)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "要检查或监听的文件/目录路径"}, "file_path": {"type": "string", "description": "要检查或监听的文件/目录路径"},
                    "duration_secs": {"type": "integer", "description": "监听时长（秒），提供时进入持续监听模式，默认 30，最大 300", "default": 30, "minimum": 1, "maximum": 300}
                },
                "required": []
            })),
        )?;

        // ── 文件监听工具（专用持续监听） ──
        self.register(
            Tool::new(
                "watch_files",
                "监听文件系统变更事件，返回指定时长内的所有变更。当需要在一段时间内捕获文件创建/修改/删除/重命名事件时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(35)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "要监听的文件或目录路径"}, "file_path": {"type": "string", "description": "要监听的文件或目录路径"},
                    "duration_secs": {"type": "integer", "description": "监听时长（秒），默认 30，最大 300", "default": 30, "minimum": 1, "maximum": 300},
                    "recursive": {"type": "boolean", "description": "是否递归监听子目录，默认 true", "default": true}
                },
                "required": []
            })),
        )?;

        // ── 剪贴板工具 ──
        self.register(
            Tool::new(
                "clipboard_read",
                "读取系统剪贴板内容。当需要获取用户复制到剪贴板的文本时使用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(5),
        )?;

        self.register(
            Tool::new(
                "clipboard_write",
                "写入内容到系统剪贴板。当需要将文本复制到剪贴板供用户粘贴时使用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(5)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "要写入剪贴板的文本内容"}
                },
                "required": ["text"]
            })),
        )?;

        // ── 图像读取工具（多模态支持）──
        self.register(
            Tool::new(
                "read_image",
                "读取图像文件并返回 Base64 编码数据，用于多模态分析。当需要让模型分析图像内容时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "图像文件路径"}, "path": {"type": "string", "description": "图像文件路径"}
                },
                "required": []
            })),
        )?;

        self.register(
            Tool::new(
                "read_pdf",
                "读取 PDF 文件内容，提取文本。支持指定页码范围。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "PDF 文件绝对路径"}, "path": {"type": "string", "description": "PDF 文件绝对路径"},
                    "start_page": {"type": "integer", "description": "起始页码（1-based，可选，默认为第 1 页）"},
                    "end_page": {"type": "integer", "description": "结束页码（1-based，可选，默认为最后一页）"}
                },
                "required": []
            })),
        )?;

        // ── 代码审查工具（优先级 P0-P3 裁决）──
        self.register(
            Tool::new(
                "code_review",
                "优先级代码审查工具。读取指定文件并返回带审查指南的内容，按 P0(严重)/P1(高)/P2(中)/P3(低) 四级分类输出发现。P0 阻断操作，P1 需确认。当需要审查代码变更质量时使用。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "files": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "要审查的文件路径列表"
                    },
                    "focus": {"type": "string", "description": "审查重点（如 security/performance/logic/style/all）", "default": "all"}
                },
                "required": ["files"]
            })),
        )?;

        // ── 工具发现工具 ──
        self.register(
            Tool::new(
                "list_available_tools",
                "列出所有可用的工具及其描述。当需要了解当前有哪些工具可调用、或查找特定类别的工具时使用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "category": {
                        "type": "string",
                        "description": "按类别筛选工具（可选值: FileSystem/Command/CodeAnalysis/Git/Network/ProjectManagement/UserInteraction/System/Mcp）"
                    },
                    "include_mcp": {
                        "type": "boolean",
                        "description": "是否包含 MCP 工具（默认 true）",
                        "default": true
                    }
                }
            })),
        )?;

        self.register(
            Tool::new(
                "list_mcp_servers",
                "列出已连接的 MCP 服务器及其工具。当需要查看当前有哪些 MCP 服务器在线、各提供了哪些工具时使用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {}
            })),
        )?;

        // ── Skill 加载工具 ──
        self.register(
            Tool::new(
                "load_skill",
                "按需加载 Skill 的完整内容（SKILL.md 正文、支持文件列表、脚本列表）。当需要查看某个 Skill 的详细工作流定义时使用。先查看系统提示中的「已启用 Skills」列表了解可用 Skill 名称。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "skill_name": {
                        "type": "string",
                        "description": "要加载的 Skill 名称（参见系统提示中的已启用 Skills 列表）"
                    }
                },
                "required": ["skill_name"]
            })),
        )?;

        // ── 辅助工具 ──

        self.register(
            Tool::new(
                "note",
                "快速记录笔记到项目目录的 .cncoder/notes.md 文件。当需要记录开发笔记、TODO、灵感或临时信息时使用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "description": "笔记内容"
                    },
                    "category": {
                        "type": "string",
                        "description": "笔记分类（可选，如 TODO/IDEA/BUG 等）"
                    }
                },
                "required": ["content"]
            })),
        )?;

        self.register(
            Tool::new(
                "output_style",
                "读取或设置 Agent 的输出风格。设置后影响后续回复的格式和详细程度。支持的风格：default（默认）、explanatory（详细解释）、learning（教学引导）、concise（简洁）。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["get", "set"],
                        "description": "操作类型：get 读取当前风格，set 设置新风格"
                    },
                    "style": {
                        "type": "string",
                        "description": "设置操作时的风格名称（action=set 时必填）"
                    }
                },
                "required": ["action"]
            })),
        )?;

        self.register(
            Tool::new(
                "release_notes",
                "查看项目 CHANGELOG.md 中的发布说明。无参数时返回最新版本的变更条目，指定 version 参数时返回对应版本的条目。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "version": {
                        "type": "string",
                        "description": "要查看的版本号（可选，如 0.1.14-alpha）。不指定时返回最新版本。"
                    }
                }
            })),
        )?;

        self.register(
            Tool::new(
                "version",
                "查看当前 CnCoder 的版本号。无需参数。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {}
            })),
        )?;

        // ── 质量检查工具 ──

        self.register(
            Tool::new(
                "lint",
                "对项目运行 linter 检查代码质量和风格问题。自动检测项目类型：Rust(cargo clippy -D warnings)、Python(ruff check)、JS/TS(eslint)、Go(go vet)。返回检查结果和错误详情。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(false)
            .with_timeout(120)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "可选：仅检查指定文件（目前按项目整体检查）"}, "path": {"type": "string", "description": "可选：仅检查指定文件（目前按项目整体检查）"}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "format_code",
                "对项目运行代码格式化工具。自动检测项目类型：Rust(cargo fmt)、Python(ruff format)、JS/TS(prettier --write)、Go(gofmt -w)。直接修改文件，谨慎使用。（此工具仅格式化代码；与磁盘格式化命令无关，命令名取 format_code 以明确区分）",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {}
            })),
        )?;

        self.register(
            Tool::new(
                "check_dependencies",
                "检查项目依赖的过期和漏洞情况。自动检测项目类型：Rust(cargo outdated + cargo audit)、Node(npm outdated + npm audit)、Python(pip list --outdated + pip-audit)。返回过期依赖列表和已知漏洞。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(false)
            .with_timeout(120)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {}
            })),
        )?;

        // ── 依赖分析工具 ──
        self.register(
            Tool::new(
                "analyze_dependencies",
                "分析项目依赖文件，解析依赖版本、检测过时依赖和安全漏洞，生成依赖报告。支持 Rust(Cargo.toml)、Node.js(package.json)、Python(requirements.txt)、Go(go.mod) 四种项目的依赖文件解析。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读分析，可并发
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "project_path": {"type": "string", "description": "项目根目录路径（默认为当前工作目录）"},
                    "check_updates": {"type": "boolean", "description": "是否检查依赖更新，默认 true", "default": true},
                    "check_security": {"type": "boolean", "description": "是否检查安全漏洞，默认 true", "default": true},
                    "ignore_dev_deps": {"type": "boolean", "description": "是否忽略开发依赖，默认 false", "default": false},
                    "generate_markdown": {"type": "boolean", "description": "是否生成 Markdown 报告，默认 true", "default": true}
                }
            })),
        )?;

        // ── 网络工具：通用 HTTP 请求 ──
        self.register(
            Tool::new(
                "http_request",
                "发送通用 HTTP 请求，用于 API 测试和集成。支持 GET/POST/PUT/DELETE/PATCH/HEAD 方法、自定义请求头、请求体、超时和重定向策略。内置 SSRF 防护（阻止访问内网地址）。",
                ToolCategory::Network,
                RiskLevel::Medium,
            )
            .with_parallelizable(true)
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "请求 URL（仅支持 http/https）"},
                    "method": {"type": "string", "enum": ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD"], "description": "HTTP 方法，默认 GET"},
                    "headers": {"type": "object", "description": "请求头键值对，值必须为字符串"},
                    "body": {"type": "string", "description": "请求体内容"},
                    "timeout_secs": {"type": "integer", "description": "超时秒数，默认 30"},
                    "follow_redirects": {"type": "boolean", "description": "是否跟随重定向，默认 true"}
                },
                "required": ["url"]
            })),
        )?;

        // ── 文件系统工具：Jupyter Notebook 编辑 ──
        self.register(
            Tool::new(
                "notebook_edit",
                "编辑 Jupyter Notebook (.ipynb) 文件。支持替换单元格内容、在指定位置前后插入新单元格。自动维护 nbformat JSON 结构。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(10)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "notebook_path": {"type": "string", "description": ".ipynb 文件绝对路径"},
                    "cell_index": {"type": "integer", "description": "目标单元格索引（0-based）"},
                    "cell_type": {"type": "string", "enum": ["code", "markdown", "raw"], "description": "单元格类型"},
                    "source": {"type": "string", "description": "单元格新内容"},
                    "edit_mode": {"type": "string", "enum": ["replace", "insert_after", "insert_before"], "description": "编辑模式，默认 replace"}
                },
                "required": ["notebook_path", "cell_index", "source"]
            })),
        )?;

        // ── 文件系统工具：压缩包创建/解压 ──
        self.register(
            Tool::new(
                "archive",
                "创建或解压压缩包。支持 zip / tar / tar_gz 格式。create 模式递归压缩目录或文件，extract 模式解压到目标目录。路径安全校验防止目录穿越。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(120)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["create", "extract"], "description": "操作类型：create=创建压缩包，extract=解压"},
                    "path": {"type": "string", "description": "create 时为输出压缩包路径，extract 时为输入压缩包路径"}, "file_path": {"type": "string", "description": "create 时为输出压缩包路径，extract 时为输入压缩包路径"},
                    "format": {"type": "string", "enum": ["zip", "tar", "tar_gz"], "description": "压缩格式"},
                    "source": {"type": "string", "description": "create 时被压缩的目录或文件路径（相对工作目录）"},
                    "dest": {"type": "string", "description": "extract 时解压目标目录路径（相对工作目录）"}
                },
                "required": ["action", "format"]
            })),
        )?;

        // ── 文件系统工具：符号链接创建 ──
        self.register(
            Tool::new(
                "symlink",
                "创建符号链接（软链接）。跨平台支持：Unix 使用 symlink，Windows 使用 symlink_file/symlink_dir（需开发者模式或管理员权限）。支持 overwrite 选项覆盖已存在的链接。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(10)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "link_path": {"type": "string", "description": "符号链接路径（相对工作目录）"},
                    "target_path": {"type": "string", "description": "链接指向的真实路径"},
                    "overwrite": {"type": "boolean", "description": "是否覆盖已存在的链接，默认 false"}
                },
                "required": ["link_path", "target_path"]
            })),
        )?;

        // ── 文件系统工具：文件权限查询/修改（chmod） ──
        self.register(
            Tool::new(
                "file_permissions",
                "查询或修改文件权限（chmod）。get 返回当前权限（Unix 返回八进制模式与符号表示，Windows 返回只读属性）；set 设置权限（Unix 使用八进制模式如 755，Windows 仅支持切换只读属性）。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(10)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["get", "set"], "description": "操作类型：get=查询权限，set=设置权限"},
                    "path": {"type": "string", "description": "文件路径（相对工作目录）"}, "file_path": {"type": "string", "description": "文件路径（相对工作目录）"},
                    "mode": {"type": "string", "description": "set 时必填，Unix 八进制权限字符串如 755、644"}
                },
                "required": ["action"]
            })),
        )?;

        // ── 代码健康检查工具 ──
        // R2.4-CLEANUP：check_code_health 曾经的注册是"有描述无实现"的空存根——
        // 注册进模型工具清单却无对应执行 handler，导致模型调用即返回
        // "尚未实现执行逻辑"。已移除该注册，避免模型反复调用必失败的 stub。
        // 如需该能力（复杂度/坏味道统计），用 grep_search/search_content 组合或
        // 后续实现 handler 后再单独注册。注册即应可用，不发布空工具。

        // ── 项目结构分析工具 ──
        self.register(
            Tool::new(
                "analyze_project_structure",
                "分析项目文件结构，生成目录树，统计文件类型分布，检测大型文件和空目录，提供项目组织改进建议。支持深度限制、隐藏文件过滤、忽略模式配置，输出 Markdown 格式分析报告。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读分析，可并发
            .with_timeout(120)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "project_path": {"type": "string", "description": "项目根目录路径（默认为当前工作目录）"},
                    "max_depth": {"type": "integer", "description": "最大遍历深度，0 表示不限制，默认 10"},
                    "show_hidden": {"type": "boolean", "description": "是否显示隐藏文件（以 . 开头），默认 false", "default": false},
                    "ignore_patterns": {"type": "array", "items": {"type": "string"}, "description": "额外忽略模式列表（默认已忽略 node_modules/target/.git 等）"},
                    "large_file_threshold": {"type": "integer", "description": "大型文件阈值（字节），默认 1MB（1048576）", "default": 1048576},
                    "generate_markdown": {"type": "boolean", "description": "是否生成 Markdown 报告，默认 true", "default": true},
                    "generate_tree_text": {"type": "boolean", "description": "是否生成 ASCII 目录树，默认 true", "default": true}
                }
            })),
        )?;

        // ── CodeGraph 工具 ──
        crate::codegraph_tools::register_codegraph_tools(self)?;

        // ── 测试生成工具 ──
        self.register(
            Tool::new(
                "test_gen",
                "自动生成测试代码。分析源文件中的函数/方法签名，生成对应语言的单元测试骨架。支持 Rust、Python、JavaScript/TypeScript、Go、Java 等语言。支持增量模式（只生成缺失的测试）。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读分析，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "要生成测试的源文件路径"}, "path": {"type": "string", "description": "要生成测试的源文件路径"},
                    "language": {"type": "string", "description": "语言（auto=自动检测，rust/python/javascript/typescript/go/java）", "default": "auto"},
                    "framework": {"type": "string", "description": "测试框架（auto=自动选择）", "default": "auto"},
                    "include_edge_cases": {"type": "boolean", "description": "是否包含边界条件测试", "default": true},
                    "incremental": {"type": "boolean", "description": "是否增量模式（只生成缺失的测试）", "default": false},
                    "output_file": {"type": "string", "description": "输出文件路径（默认自动生成）"}
                },
                "required": []
            })),
        )?;

        // ── API 文档生成工具 ──
        self.register(
            Tool::new(
                "generate_api_doc",
                "从代码中提取函数、结构体、接口等定义，生成 Markdown 格式的 API 文档。支持 Rust、Python、JavaScript/TypeScript、Go 等语言。可自动检测语言，支持递归扫描目录。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读分析，可并发
            .with_timeout(60)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "要生成文档的文件或目录路径"}, "file_path": {"type": "string", "description": "要生成文档的文件或目录路径"},
                    "language": {"type": "string", "description": "语言（auto=自动检测，rust/python/javascript/typescript/go）", "default": "auto"},
                    "include_private": {"type": "boolean", "description": "是否包含私有 API", "default": false},
                    "recursive": {"type": "boolean", "description": "是否递归扫描子目录", "default": true},
                    "generate_toc": {"type": "boolean", "description": "是否生成目录", "default": true},
                    "include_docstrings": {"type": "boolean", "description": "是否包含文档注释", "default": true}
                },
                "required": []
            })),
        )?;

        // ── Git 扩展工具 ──
        self.register(
            Tool::new(
                "git_pull",
                "从远程仓库拉取并合并更改（git pull）。支持指定远程和分支，支持 rebase 模式。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(120)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "remote": {"type": "string", "description": "远程仓库名称，默认 origin", "default": "origin"},
                    "branch": {"type": "string", "description": "分支名称，默认当前分支"},
                    "rebase": {"type": "boolean", "description": "是否使用 rebase 模式（--rebase），默认 false", "default": false}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "git_fetch",
                "从远程仓库获取更新（git fetch）。不合并，只下载远程对象和引用。",
                ToolCategory::Git,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(120)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "remote": {"type": "string", "description": "远程仓库名称，默认 origin", "default": "origin"},
                    "prune": {"type": "boolean", "description": "是否清理已删除的远程分支（--prune），默认 false", "default": false}
                }
            })),
        )?;

        self.register(
            Tool::new(
                "git_remote",
                "管理 Git 远程仓库。支持列出、添加、删除、重命名远程仓库。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "add", "remove", "rename", "get_url", "set_url"], "description": "操作类型"},
                    "name": {"type": "string", "description": "远程仓库名称（add/remove/rename 时必需）"},
                    "url": {"type": "string", "description": "远程仓库 URL（add/set_url 时必需）"},
                    "new_name": {"type": "string", "description": "新名称（rename 时必需）"}
                },
                "required": ["action"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_tag",
                "管理 Git 标签。支持列出、创建、删除标签，支持轻量标签和附注标签。",
                ToolCategory::Git,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "create", "delete", "push"], "description": "操作类型"},
                    "name": {"type": "string", "description": "标签名称（create/delete 时必需）"},
                    "message": {"type": "string", "description": "附注标签消息（create 时，为空则创建轻量标签）"},
                    "commit": {"type": "string", "description": "指定提交（create 时，默认 HEAD）"}
                },
                "required": ["action"]
            })),
        )?;

        self.register(
            Tool::new(
                "git_reset",
                "重置当前 HEAD 到指定状态。支持 soft/mixed/hard 三种模式。hard 模式会丢弃工作区更改，请谨慎使用！",
                ToolCategory::Git,
                RiskLevel::Dangerous,
            )
            .with_parallelizable(false)
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "commit": {"type": "string", "description": "目标提交（哈希、分支名或 HEAD~N），默认 HEAD", "default": "HEAD"},
                    "mode": {"type": "string", "enum": ["soft", "mixed", "hard"], "description": "重置模式：soft=保留暂存区和工作区，mixed=保留工作区，hard=丢弃所有更改", "default": "mixed"},
                    "file": {"type": "string", "description": "指定文件路径（仅取消暂存，不改变提交）"}
                },
                "required": []
            })),
        )?;

        // ── 代码片段管理工具 ──
        self.register(
            Tool::new(
                "manage_snippets",
                "管理代码片段。支持添加、列出、搜索、删除代码片段，按标签分类，全文搜索。可从源文件自动提取函数/类作为片段，支持导入导出 JSON 文件。",
                ToolCategory::CodeAnalysis,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读操作可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["add", "list", "search", "delete", "extract", "import", "export", "popular", "prompt", "tags", "languages"],
                        "description": "操作类型：add=添加片段, list=列出片段, search=搜索片段, delete=删除片段, extract=从文件提取片段, import=从JSON导入, export=导出到JSON, popular=获取最常用片段, prompt=生成AI上下文提示词, tags=列出所有标签, languages=列出所有语言"
                    },
                    "id": {"type": "string", "description": "片段 ID（delete 操作时必需）"},
                    "title": {"type": "string", "description": "片段标题（add 操作时必需）"},
                    "description": {"type": "string", "description": "片段描述（add 操作时可选）"},
                    "code": {"type": "string", "description": "代码内容（add 操作时必需）"},
                    "language": {"type": "string", "description": "编程语言（add/list/search 操作时可选）"},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "标签列表（add/list/search 操作时可选）"},
                    "source_file": {"type": "string", "description": "来源文件路径（add 操作时可选）"},
                    "keyword": {"type": "string", "description": "搜索关键词（search 操作时可选）"},
                    "sort_order": {"type": "string", "enum": ["title", "created_at", "updated_at", "usage_count", "language"], "description": "排序方式（search/list 操作时可选）", "default": "updated_at"},
                    "limit": {"type": "integer", "description": "返回结果数量上限（search/list/popular 操作时可选）"},
                    "path": {"type": "string", "description": "文件路径（extract/import/export 操作时必需）"}, "file_path": {"type": "string", "description": "文件路径（extract/import/export 操作时必需）"},
                    "context": {"type": "string", "description": "AI 上下文描述（prompt 操作时可选）"}
                },
                "required": ["action"]
            })),
        )?;

        // ── 内置 MCP 工具 ──
        // 注册内置 MCP 服务器工具（Memory、GitHub、SQLite）
        // 这些工具以 mcp__builtin_{server}__{tool} 格式注册，
        // 执行时由 execute_mcp_tool 方法路由到内置处理器。
        let builtin_servers = crate::builtin_mcp::get_builtin_tools();
        for (server_name, tools) in builtin_servers {
            for tool in tools {
                self.register_mcp_tool(tool, server_name.clone());
            }
        }

        tracing::info!("已注册 {} 个内置工具", self.count());
        Ok(())
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        let registry = Self::new();
        // 注册内置工具（初始化时不应有冲突，但记录错误以防万一）
        if let Err(e) = registry.register_builtin_tools() {
            tracing::warn!("内置工具注册失败: {}", e);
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
            .register(Tool::new("low", "l", ToolCategory::FileSystem, RiskLevel::Low))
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
        assert!(registry.contains("web_search"));
    }

    #[test]
    fn test_list_available_tools_registered() {
        let registry = ToolRegistry::default();
        assert!(
            registry.contains("list_available_tools"),
            "list_available_tools 工具应已注册"
        );
        let tool = registry.get("list_available_tools").unwrap();
        assert_eq!(tool.category, ToolCategory::System);
        assert_eq!(tool.risk_level, RiskLevel::Low);
        assert!(tool.parallelizable, "list_available_tools 应可并行执行");
        // 验证参数 schema 包含 category 和 include_mcp
        let props = tool
            .parameters
            .get("properties")
            .and_then(|p| p.as_object())
            .expect("参数 schema 应有 properties");
        assert!(props.contains_key("category"), "应包含 category 参数");
        assert!(props.contains_key("include_mcp"), "应包含 include_mcp 参数");
    }

    #[test]
    fn test_list_mcp_servers_registered() {
        let registry = ToolRegistry::default();
        assert!(
            registry.contains("list_mcp_servers"),
            "list_mcp_servers 工具应已注册"
        );
        let tool = registry.get("list_mcp_servers").unwrap();
        assert_eq!(tool.category, ToolCategory::System);
        assert_eq!(tool.risk_level, RiskLevel::Low);
        assert!(tool.parallelizable, "list_mcp_servers 应可并行执行");
    }
}