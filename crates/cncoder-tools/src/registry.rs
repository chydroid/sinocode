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
    pub fn visible_to_llm(&self) -> Vec<Tool> {
        self.all().into_iter().filter(|t| !t.hidden_from_llm).collect()
    }

    /// 生成所有已注册工具的系统提示词贡献段（Pi 式 promptSnippet + promptGuidelines）
    ///
    /// 格式：XML 标签化，注入 Tier1 静态前缀，会话期间不变
    /// 仅对有 system_prompt_snippet 或 usage_guidelines 的工具生成条目
    /// 无贡献时返回空字符串
    pub fn system_prompt_section(&self) -> String {
        let tools = self.all();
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
            }))
            .with_system_prompt_snippet("读取文件内容；读之前必须知道文件内容")
            .with_usage_guidelines([
                "大文件（>200 行）必须用 start_line/end_line 分段读取，避免一次性读全量",
                "start_line 与 offset 二选一，end_line 必须 ≥ start_line"
            ]),
        )?;

        // B1：本地保留工具结果的恢复读取（对齐 Reasonix `session_tool_result`）
        // 工具输出因过长被截断时，完整内容仍保存在本地；模型调用本工具
        // 按 tool_call_id 分页读取，避免重新调用原始工具获取完整输出。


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
                    "content": {"type": "string", "description": "文件内容"},
                    "then_run": {"type": "object", "description": "[可选] write 成功后立即执行的命令（Then-Run 原子化：把 write+bash 两轮合并成一轮，省一个模型 round-trip）", "properties": {"command": {"type": "string", "description": "要执行的命令（如 cargo check, npm install, pip install -e .）"}, "timeout_ms": {"type": "integer", "description": "超时时间毫秒（可选）"}}}
                },
                "required": ["content"]
            }))
            .with_system_prompt_snippet("创建或覆盖整个文件；不需要保留旧内容时用")
            .with_usage_guidelines([
                "覆盖写入前必须先 read_file 确认现有内容，防止误删",
                "大文件分多次写入优于单次超长 content"
            ]),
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
                    "replace_all": {"type": "boolean", "description": "是否替换所有匹配（默认 false，多匹配时需配合 start_line 或设为 true）"},
                    "then_run": {"type": "object", "description": "[可选] edit 成功后立即执行的命令（Then-Run 原子化：把 edit+bash 两轮合并成一轮，省一个模型 round-trip）", "properties": {"command": {"type": "string", "description": "要执行的命令（如 cargo test, npm run build, python -m pytest）"}, "timeout_ms": {"type": "integer", "description": "超时时间毫秒（可选）"}}}
                },
                // required 置空：executor 通过 get_old_str_arg/get_new_str_arg 同时接受
                // old_str/new_str 与别名 old_string/new_string。若在此强制 old_str/new_str，
                // 模型使用别名 old_string/new_string 时会在参数校验层被立即拒绝（dur=0），
                // 导致 edit 从未到达 executor。缺失参数时由 executor 给出 "缺少必需参数 old_str (或 old_string)" 的清晰错误。
                "required": []
            }))
            .with_system_prompt_snippet("精准替换文件中某段内容；old_str 必须精确匹配文件中的原始内容")
            .with_usage_guidelines([
                "old_str 必须精确匹配文件中的原始内容（包含前后空白/制表），一次只替换一处",
                "多匹配时用 start_line 或 replace_all=true 消除歧义；多个独立改动分多次调用"
            ]),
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
            }))
            .with_system_prompt_snippet("删除文件；不可逆操作，确认路径正确再调用")
            .with_usage_guidelines([
                "删除前先用 search_files 确认路径无歧义",
                "优先 git rm（保留 Git 历史）而非物理删除"
            ]),
        )?;

        self.register(
            Tool::new(
                "apply_patch",
                "[已废弃，请用 edit_file 多次调用或 run_command 写临时脚本] 结构化 Patch 工具，支持 replace/insert/delete/create 四种操作。executor 保留 dispatch 兼容但不对 LLM 暴露。",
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
                    },
                    "then_run": {"type": "object", "description": "[可选] patch 成功后立即执行的命令（Then-Run 原子化：把 apply_patch+bash 两轮合并成一轮）", "properties": {"command": {"type": "string", "description": "要执行的命令"}, "timeout_ms": {"type": "integer", "description": "超时时间毫秒（可选）"}}}
                },
                "required": ["operations"]
            }))
            .with_system_prompt_snippet("结构化 patch：支持 replace/insert/delete/create，比 edit_file 更安全的多步改动")
            .with_usage_guidelines([
                "单个文件多个独立改动优先用 apply_patch（一次提交比多次 edit_file 更安全）",
                "operations 数组里的 old_content 匹配原始文件，不是前一个 operation 的结果"
            ])
            .with_hidden_from_llm(),
        )?;















        self.register(
            Tool::new(
                "search_files",
                "双模式搜索：pattern → glob 文件名匹配；content/grep → ripgrep 内容搜索。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "[文件名] glob 匹配如 **/*.rs"},
                    "query": {"type": "string", "description": "[文件名] glob（别名）"},
                    "path": {"type": "string", "description": "搜索根目录"},
                    "content": {"type": "string", "description": "[内容搜索] 正则搜文件内部（ripgrep 优先）"},
                    "grep": {"type": "string", "description": "[内容搜索] 同 content"},
                    "case_insensitive": {"type": "boolean", "description": "内容搜索忽略大小写", "default": false}
                }
            }))
            .with_system_prompt_snippet("glob 找文件 / ripgrep 搜内容；不知道改哪个文件时先用这个定位")
            .with_usage_guidelines([
                "文件名搜索用 pattern（glob **/*.rs），内容搜索用 content（正则）",
                "结果过多时加 path 限定目录，避免全仓库扫描"
            ]),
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
            .with_timeout(300)
            .with_system_prompt_snippet("执行外部 shell 命令；仅当专用工具无法完成时才用")
            .with_usage_guidelines([
                "移动→move_file、复制→copy_file、删除→delete_file、改文件→edit_file 等专用工具优先",
                "多行脚本先 write_file 写临时文件再执行；Windows 用 pwsh 语法"
            ]),
        )?;

        // ── 代码执行工具（Python / JavaScript）──




        // ── 后台命令管理工具 ──






        // ── Git 工具 ──
        // [DEPRECATED] 2026-09 渐进式废弃：
        // - search_content → 用 search_files 的 content 参数（search_files 同时做 glob 找文件 + ripgrep 搜内容）
        // - git_status / git_diff → 用 run_command: "git status" / "git diff" 更灵活
        // - copy_file → 用 run_command: Windows 用 Copy-Item，Linux/macOS 用 cp
        // executor 保留 dispatch 逻辑，外部 MCP 调用仍可用
        self.register(
            Tool::new(
                "git_diff",
                "[已废弃，请用 run_command 'git diff'] 查看 Git 差异。当需要查看代码变更时使用。",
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
            }))
            .with_hidden_from_llm(),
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



        // ── 本地模型探测工具 ──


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


        // ── 直接读取会话历史（比关键词搜索更可靠的回忆方式） ──


        // ── 列出最近活跃的会话 ──


        // ── 用户交互工具 ──


        // ── 子代理工具（v1.0.316 增强：详细说明 + 并行版本） ──


        // ── 并行子代理工具（v1.0.316 新增：真正的并行执行） ──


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
            }))
            .with_system_prompt_snippet("列出目录文件/子目录；了解项目结构的入口")
            .with_usage_guidelines([
                "大项目慎用 recursive=true（输出过长被截断反而看不清），建议先顶层 list 再逐层深入",
                "配合 search_files 定位文件比盲目递归更高效"
            ]),
        )?;











        // ── Git 工具（新增） ──
























        // ── 代码诊断工具（对标 OpenCode LSP diagnostics） ──


        // ── Docker 容器执行（对标 Codex CLI 沙箱执行） ──


        // ── 代码分析工具（新增） ──






        // ── 仓库符号地图（借鉴 Aider repo map） ──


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


        // ── 安装与环境路径工具（1.0.228） ──
        // environment_paths：权威路径文档，安装类任务必须先调用，禁止臆造路径。


        // install_skill：从本地目录或 Git 仓库安装 skill。


        // install_plugin：从本地目录或 Git 仓库安装 plugin。


        // install_mcp：把 MCP server 配置追加写入 GUI 读取的 mcp_servers.json。






        // ── 文件索引工具 ──


        // ── 文件内搜索工具（RAG 分片检索）──


        // ── 文件监听工具 ──


        // ── 文件监听工具（专用持续监听） ──


        // ── 剪贴板工具 ──




        // ── 图像读取工具（多模态支持）──




        // ── 代码审查工具（优先级 P0-P3 裁决）──


        // ── 工具发现工具 ──




        // ── Skill 加载工具 ──


        // ── 辅助工具 ──









        // ── 质量检查工具 ──







        // ── 依赖分析工具 ──


        // ── 网络工具：通用 HTTP 请求 ──


        // ── 文件系统工具：Jupyter Notebook 编辑 ──


        // ── 文件系统工具：压缩包创建/解压 ──


        // ── 文件系统工具：符号链接创建 ──


        // ── 文件系统工具：文件权限查询/修改（chmod） ──


        // ── 代码健康检查工具 ──
        // R2.4-CLEANUP：check_code_health 曾经的注册是"有描述无实现"的空存根——
        // 注册进模型工具清单却无对应执行 handler，导致模型调用即返回
        // "尚未实现执行逻辑"。已移除该注册，避免模型反复调用必失败的 stub。
        // 如需该能力（复杂度/坏味道统计），用 grep_search/search_content 组合或
        // 后续实现 handler 后再单独注册。注册即应可用，不发布空工具。

        // ── 项目结构分析工具 ──


        // ── CodeGraph 工具 ──
        // crate::codegraph_tools::register_codegraph_tools(self)?;

        // ── 测试生成工具 ──


        // ── API 文档生成工具 ──


        // ── Git 扩展工具 ──










        // ── 代码片段管理工具 ──


        // ── 内置 MCP 工具 ──
        // 注册内置 MCP 服务器工具（Memory、GitHub、SQLite）
        // 这些工具以 mcp__builtin_{server}__{tool} 格式注册，
        // 执行时由 execute_mcp_tool 方法路由到内置处理器。
        // let builtin_servers = crate::builtin_mcp::get_builtin_tools();
        // for loop removed (external MCP)



        // ── 回补：功能空洞修复 ──
        // [DEPRECATED] 2026-09 渐进式废弃：
        // - search_content → 用 search_files 的 content 参数（search_files 同时做 glob 找文件 + ripgrep 搜内容）
        // - git_status / git_diff → 用 run_command: "git status" / "git diff" 更灵活
        // - copy_file → 用 run_command: Windows 用 Copy-Item，Linux/macOS 用 cp
        // executor 保留 dispatch 逻辑，外部 MCP 调用仍可用
        self.register(
            Tool::new(
                "search_content",
                "[已废弃，请用 search_files 的 content 参数] 按 ripgrep 正则搜索文件内容。查函数定义、变量名、错误消息在哪些文件里出现时用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "正则表达式（ripgrep 语法）"},
                    "path": {"type": "string", "description": "搜索根目录（可省略）"},
                    "case_insensitive": {"type": "boolean", "description": "忽略大小写", "default": false},
                    "max_results": {"type": "integer", "description": "最大返回行数", "default": 100}
                },
                "required": ["pattern"]
             }))
            .with_hidden_from_llm()
         )?;

        // grep_search：executor 有 dispatch + 完整实现（ripgrep 优先），但之前漏了 registry 注册。
        // 模型从 agent.rs system prompt 学到 grep_search 名字就调用，主循环查 registry 找不到直接报
        // "工具不存在"（连 executor 都没走到）。补上注册让它成为正式工具。
        // 与 search_content 功能重叠（都是 ripgrep），但 grep_search 是模型历史习惯名字，保留兼容。
        self.register(
            Tool::new(
                "grep_search",
                "[ripgrep] 按正则表达式搜索文件内容（已废弃别名：请用 search_files 的 content 参数）。查函数定义、变量名、错误消息在哪些文件里出现时用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "正则表达式（ripgrep 语法）"},
                    "path": {"type": "string", "description": "搜索根目录（可省略）"},
                    "glob": {"type": "string", "description": "文件过滤 glob（如 **/*.rs）"},
                    "case_insensitive": {"type": "boolean", "description": "忽略大小写", "default": false},
                    "max_results": {"type": "integer", "description": "最大返回行数", "default": 100}
                },
                "required": ["pattern"]
            }))
        )?;

        self.register(
            Tool::new(
                "move_file",
                "移动或重命名文件/目录。自动处理父目录创建。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parallelizable(false)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string", "description": "源路径"},
                    "target": {"type": "string", "description": "目标路径"}
                },
                "required": ["source", "target"]
            }))
        )?;

        // [DEPRECATED] 2026-09 渐进式废弃：
        // - search_content → 用 search_files 的 content 参数（search_files 同时做 glob 找文件 + ripgrep 搜内容）
        // - git_status / git_diff → 用 run_command: "git status" / "git diff" 更灵活
        // - copy_file → 用 run_command: Windows 用 Copy-Item，Linux/macOS 用 cp
        // executor 保留 dispatch 逻辑，外部 MCP 调用仍可用
        self.register(
            Tool::new(
                "copy_file",
                "[已废弃，请用 run_command: Windows Copy-Item / macOS/Linux cp] 复制文件或目录。自动处理父目录创建。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "source": {"type": "string", "description": "源路径"},
                    "target": {"type": "string", "description": "目标路径"}
                },
                "required": ["source", "target"]
            }))
            .with_hidden_from_llm()
        )?;

        // [DEPRECATED] 2026-09 渐进式废弃：
        // - search_content → 用 search_files 的 content 参数（search_files 同时做 glob 找文件 + ripgrep 搜内容）
        // - git_status / git_diff → 用 run_command: "git status" / "git diff" 更灵活
        // - copy_file → 用 run_command: Windows 用 Copy-Item，Linux/macOS 用 cp
        // executor 保留 dispatch 逻辑，外部 MCP 调用仍可用
        self.register(
            Tool::new(
                "git_status",
                "[已废弃，请用 run_command 'git status'] 查看 Git 工作区状态（modified/staged/untracked）。",
                ToolCategory::Git,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "short": {"type": "boolean", "description": "简短格式", "default": true}
                }
            }))
            .with_hidden_from_llm()
        )?;


        // ── 子代理并行执行 ──
        self.register(
            Tool::new(
                "run_subagents_parallel",
                 "并行派发多个子代理同时执行独立任务，汇总结果。适合宽泛任务（大规模代码库探索、多模块同步重构），可显著缩短迭代时间。\n\
                  ⚠️ 并发上限 2 个（MAX_CONCURRENT_AGENTS=2），多任务请分批：第一批跑完再派下一批。\n\
                  ⚠️ 前提：当前会话需已注入 SubagentManager（GUI/CLI 启动时自动完成）。未注入则降级为失败提示。",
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
                         "description": "子任务数组（最多 2 个，分批执行：第一批 ≤ 2 个跑完再派下一批）",
                        "items": {
                            "type": "object",
                            "properties": {
                                "prompt": {"type": "string", "description": "子代理要完成的具体任务指令"},
                                "description": {"type": "string", "description": "任务简短描述（用于结果汇总时识别）"},
                                "agent_type": {"type": "string", "enum": ["explore", "general", "plan", "critic"], "description": "子代理类型（explore=只读搜索/分析，general=可读写执行，plan=规划，critic=审查）", "default": "general"}
                            },
                            "required": ["prompt"]
                        }
                    }
                },
                "required": ["tasks"]
            }))
            .with_system_prompt_snippet("并行派发多个子代理同时执行独立任务（⚠️ 并发上限 2，分批派）")
            .with_usage_guidelines([
                "并发上限 2 个：tasks 数组最多 2 项，超过请分批派——第一批跑完再派下一批",
                "每个子代理的任务必须独立，不要有状态依赖"
            ]),
        )?;

        // ── 会话历史持久化搜索 ──
        self.register(
            Tool::new(
                "search_session_history",
                "在持久化的会话历史中搜索关键词，找回被上下文压缩/摘要化的早期决策、错误修复、代码讨论。当当前会话的消息被截断丢失时特别有用。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "搜索关键词（支持空格分隔多词 AND）"},
                    "session_id": {"type": "string", "description": "限定搜索某个会话（可省略，默认所有历史会话）"},
                    "limit": {"type": "integer", "description": "最多返回条数", "default": 20}
                },
                "required": ["query"]
            }))
        )?;


        // ── 会话历史读取（配合 search_session_history 使用） ──
        self.register(
            Tool::new(
                "list_sessions",
                "列出最近的历史会话及其基本信息（session_id、标题、时间、消息条数）。用于在 search_session_history 之前先浏览会话列表定位会话 ID。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "description": "最多返回条数", "default": 20},
                    "offset": {"type": "integer", "description": "分页偏移", "default": 0}
                }
            }))
        )?;

        self.register(
            Tool::new(
                "read_session_history",
                "读取指定历史会话的完整消息（支持分页）。配合 list_sessions 获取 session_id，或 search_session_history 的返回结果中的 session_id。返回内容可能包含已被摘要压缩的早期决策。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "session_id": {"type": "string", "description": "要读取的会话 ID（来自 list_sessions 或 search_session_history 结果）"},
                    "page": {"type": "integer", "description": "从第几页开始（每页 20 条）", "default": 0},
                    "page_size": {"type": "integer", "description": "每页条数", "default": 20}
                },
                "required": ["session_id"]
            }))
        )?;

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
