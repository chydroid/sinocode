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
        self.all()
            .into_iter()
            .filter(|t| !t.hidden_from_llm)
            .collect()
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
            .map(|names| names.iter().filter_map(|n| tools.get(n).cloned()).collect())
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
        self.tools
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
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
        let registered_name =
            crate::types::sanitize_tool_name(&format!("mcp__{}__{}", server_name, tool.name));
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
    /// 注册 CnCoder 的核心内置工具，包括文件操作、命令执行、
    /// 代码分析、Git 操作、网络搜索等。
    pub fn register_builtin_tools(&self) -> ToolResult<()> {
        // ── 文件系统工具 ──
        self.register(
            Tool::new(
                "read_file",
                "读取文件内容。大文件（>200 行）用 offset/limit 分段读。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径"},
                    "offset": {"type": "integer", "description": "起始行号（0-based）"},
                    "limit": {"type": "integer", "description": "读取行数"},
                    "with_hashes": {"type": "boolean", "description": "是否输出每行内容哈希"}
                },
                "required": []
            }))
            .with_system_prompt_snippet("读取文件内容；改文件前必须先读")
            .with_usage_guidelines([
                "大文件分段读；status=COMPLETE 表示全文已读完，勿重复整文件读取",
            ]),
        )?;

        // B1：本地保留工具结果的恢复读取（对齐 Reasonix `session_tool_result`）
        // 工具输出因过长被截断时，完整内容仍保存在本地；模型调用本工具
        // 按 tool_call_id 分页读取，避免重新调用原始工具获取完整输出。
        // v1.0.405 专项：注册补齐——此前仅有执行实现而无注册，截断提示引导模型
        // 调用的工具在工具清单里不存在（"提示可用但工具缺席"缺陷），现注册。
        self.register(
            Tool::new(
                "read_tool_result",
                "分页读取本地保留的工具完整结果。当某条工具输出被截断或压缩时，\
                 其完整内容仍保留在本地；按 tool_call_id（来自截断提示或工具消息）\
                 分页读取，无需重新执行原始工具。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "tool_call_id": {"type": "string", "description": "工具调用的 ID（截断提示 / [完整结果已暂存...] 提示中给出）"},
                    "page": {"type": "integer", "description": "页码（0-based，默认 0）", "default": 0},
                    "page_size": {"type": "integer", "description": "每页字符数（默认 4000，范围 200-20000）", "default": 4000}
                },
                "required": ["tool_call_id"]
            }))
            .with_system_prompt_snippet("工具输出被截断/压缩时，按 tool_call_id 分页恢复读取完整结果")
            .with_usage_guidelines([
                "仅当工具结果出现截断提示（[工具输出已被截断]/[完整结果已暂存...]/[重复工具结果已省略...]）时使用；常规结果勿推测性调用",
                "页码超出范围会返回提示，换更小 page 或确认 tool_call_id 是否正确"
            ]),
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
                    "file_path": {"type": "string", "description": "文件绝对路径"},
                    "content": {"type": "string", "description": "文件内容"},
                    "then_run": {"type": "object", "description": "[可选] 写入成功后立即执行的命令", "properties": {"command": {"type": "string", "description": "要执行的命令"}, "timeout_ms": {"type": "integer", "description": "超时毫秒（可选）"}}}
                },
                "required": ["content"]
            }))
            .with_system_prompt_snippet("创建或覆盖整个文件")
            .with_usage_guidelines([
                "覆盖前先 read_file 确认现有内容，防止误删"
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
                    "file_path": {"type": "string", "description": "文件绝对路径"},
                    "old_str": {"type": "string", "description": "要替换的旧内容（逐字精确匹配）"},
                    "new_str": {"type": "string", "description": "替换后的新内容"},
                    "start_line": {"type": "integer", "description": "1-based 行号，多匹配时缩小范围"},
                    "replace_all": {"type": "boolean", "description": "替换所有匹配（默认 false）"},
                    "then_run": {"type": "object", "description": "[可选] 替换成功后立即执行的命令", "properties": {"command": {"type": "string", "description": "要执行的命令"}, "timeout_ms": {"type": "integer", "description": "超时毫秒（可选）"}}}
                },
                // required 置空：缺失参数时由 executor 给出清晰错误
                "required": []
            }))
            .with_system_prompt_snippet("精准替换文件中某段内容；old_str 必须与文件逐字一致")
            .with_usage_guidelines([
                "old_str 含缩进空白逐字匹配，一次只替换一处；多匹配用 start_line 或 replace_all；多个改动分多次调用"
            ]),
        )?;

        // ── 文件删除/移动工具（v1.0.405 精简下线）──
        // [DEPRECATED] 2026-09-29：delete_file / move_file 不再随默认工具集注册
        // （默认注册集 13 个；GUI 按需再 +3：会话工具 2 + 子代理工具 1；
        // CLI 交互/批量入口按需 +1：子代理工具）。
        // 功能由 run_command 覆盖且更强：
        // - 删除：rm / Remove-Item（含递归删目录、glob、批量，专用 delete_file 仅能删单文件）
        // - 移动/重命名：mv / Move-Item（自动建父目录可组合 mkdir）
        // 安全面不降级：run_command 本就经同一权限引擎（白名单、危险命令检测、审批）；
        // 模型习惯旧名（Delete/rm/remove_file/rename/move）由 types::resolve_tool_name
        // 统一改写到 run_command。v1.0.405 同时删除了 execute_delete_file /
        // execute_move_file 执行实现、inner dispatch 分支，以及 UndoAction 的
        // DeleteFile/MoveFile/CopyFile/CreateDirectory 变体与对应 capture/undo/redo 臂
        // （与约 60 个未注册死工具的执行体同批清理，无保留兜底）。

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
                    "pattern": {"type": "string", "description": "[文件名] glob 如 **/*.rs"},
                    "path": {"type": "string", "description": "搜索根目录"},
                    "content": {"type": "string", "description": "[内容] ripgrep 正则"},
                    "case_insensitive": {"type": "boolean", "description": "内容搜索忽略大小写", "default": false}
                }
            }))
            .with_system_prompt_snippet("glob 找文件 / ripgrep 搜内容；不知道改哪个文件时先定位")
            .with_usage_guidelines([
                "结果过多时加 path 限定目录，避免全仓库扫描"
            ]),
        )?;

        // ── 命令执行工具 ──
        self.register(
            Tool::new(
                "run_command",
                "执行 shell 命令，支持后台执行。用于外部程序（git、cargo、npm、pytest 等）；文件/目录的删除、移动、复制也用本工具（删除: rm/Remove-Item，移动: mv/Move-Item，复制: cp/Copy-Item）；文件内容编辑用 write_file/edit_file；OS 与 shell 以「环境信息」段为准。",
                ToolCategory::Command,
                RiskLevel::High,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "要执行的命令"},
                    "cwd": {"type": "string", "description": "工作目录"},
                    "timeout_ms": {"type": "integer", "description": "超时时间（毫秒）"},
                    "run_in_background": {"type": "boolean", "description": "后台运行，返回进程 ID", "default": false},
                    "timeout_to_background": {"type": "boolean", "description": "超时后自动转后台", "default": false}
                },
                "required": ["command"]
            }))
            .with_parallelizable(false) // 可能有副作用，需串行
            .with_timeout(300)
            .with_system_prompt_snippet("执行外部 shell 命令；文件删除/移动/复制（rm/mv/cp、Remove-Item/Move-Item/Copy-Item）也走本工具")
            .with_usage_guidelines([
                "删除/移动前先 search_files 确认路径无歧义；批量或递归操作（删目录）必须用 shell 语法，不要逐文件循环调用"
            ]),
        )?;

        // ── 代码执行工具（Python / JavaScript）──

        // ── 后台命令管理工具 ──
        // v1.0.405 修复（断链）：run_command 的 schema 暴露 run_in_background /
        // timeout_to_background，后台启动与超时转后台的成功提示均引导模型
        // 「使用 check_command 工具查询状态」，但三工具此前只有 execute() 的处理分支、
        // 从未注册——execute() 的 registry 门禁（未注册即 ToolNotFound 提前返回）
        // 在这些分支之前，模型照做必然失败（与 read_tool_result 同类的
        // 「提示可用但工具缺席」缺陷；v1.0.388 三工具被有意移出注册表、改由
        // agent 内部看护器自动轮询/清理，但模型侧提示与 execute() 死分支未同步）。
        // 现补注册，执行分支见 executor.rs execute()「6.6. 后台命令管理工具」。
        self.register(
            Tool::new(
                "check_command",
                "查询后台命令的运行状态与输出（进程 ID 来自 run_command 后台启动或超时转后台的返回提示）。",
                ToolCategory::Command,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "后台进程 ID（run_command 返回）"}
                },
                "required": ["id"]
            }))
            .with_system_prompt_snippet("查询后台命令状态/输出：对 run_command 返回的后台进程按 id 轮询")
            .with_usage_guidelines([
                "仅在 run_command 以 run_in_background 启动或超时转后台后使用；进程结束后输出仍可读取一次"
            ]),
        )?;

        self.register(
            Tool::new(
                "list_background_commands",
                "列出当前所有后台命令的运行状态（进程 ID、命令、运行时长或退出码）。",
                ToolCategory::Command,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {}
            })),
        )?;

        self.register(
            Tool::new(
                "kill_background_command",
                "终止指定的后台命令进程（仅作用于本会话 run_command 启动的后台进程）。",
                ToolCategory::Command,
                RiskLevel::Medium,
            )
            .with_parallelizable(false) // 有副作用，需串行
            .with_timeout(30)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "description": "要终止的后台进程 ID"}
                },
                "required": ["id"]
            }))
            .with_system_prompt_snippet("主动终止本会话启动的后台命令（进程 ID 来自 run_command 返回）"),
        )?;

        // ── Git 工具 ──
        // [DEPRECATED] 2026-09 渐进式废弃：
        // - search_content → 用 search_files 的 content 参数（search_files 同时做 glob 找文件 + ripgrep 搜内容）
        // - git_status / git_diff → 用 run_command: "git status" / "git diff" 更灵活
        // - copy_file → 用 run_command: Windows 用 Copy-Item，Linux/macOS 用 cp
        // 上述废弃工具的执行实现 / dispatch / undo 臂均已删除，旧名经 resolve_tool_name 改写。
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
            })),
        )?;

        // ── 网页读取 ──
        // v1.0.405：从「静默降级为 web_search」恢复为独立工具。执行实现
        // （SSRF 防护 + DNS 预解析固定 + 10MB 响应上限 + 取消支持）一直存活。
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
                    "url": {"type": "string", "description": "目标网页 URL（仅 http/https）"},
                    "format": {"type": "string", "enum": ["markdown", "text", "raw"], "description": "输出格式（默认 markdown；raw 返回未处理原文）", "default": "markdown"},
                    "max_length": {"type": "integer", "description": "返回内容最大字符数", "default": 50000}
                },
                "required": ["url"]
            }))
            .with_usage_guidelines([
                "先用 web_search 找到来源链接，再用 web_fetch 抓取原文",
                "页面过大时调小 max_length，或改用 text 格式"
            ]),
        )?;

        // ── 本地模型探测工具 ──

        // ── 项目管理工具 ──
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
                        "description": "任务列表",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string", "description": "任务描述"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "completed"], "description": "任务状态"},
                                "priority": {"type": "string", "enum": ["high", "medium", "low"], "description": "优先级"}
                            },
                            "required": ["content"]
                        }
                    },
                    "merge": {"type": "boolean", "description": "合并到现有列表（默认 false=全量替换）"}
                },
                "required": ["todos"]
            })),
        )?;

        // ── 会话记忆工具 ──
        // （list_sessions / read_session_history 已改按需注册，见文件末
        // register_session_tools；以下为其余历史分区标记）

        // ── 文件系统工具（新增） ──
        self.register(
            Tool::new(
                "list_directory",
                "列出目录内容。path 省略时默认项目根目录。大项目慎用 recursive（结果庞大）。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parallelizable(true) // 只读，可并发
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "目录路径（可省略，默认项目根目录）"},
                    "recursive": {"type": "boolean", "description": "递归子目录（默认 false，大项目慎用）", "default": false}
                },
                "required": []
            }))
            .with_system_prompt_snippet("列出目录文件/子目录；了解项目结构的入口")
            .with_usage_guidelines([
                "先列顶层再逐层深入；定位文件优先用 search_files"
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
        // 如需该能力（复杂度/坏味道统计），用 search_files 的 content 参数组合或
        // 后续实现 handler 后再单独注册。注册即应可用，不发布空工具。

        // ── 项目结构分析工具 ──

        // v1.0.388：CodeGraph 工具注册已随 CodeGraph 整体下线删除。

        // ── 测试生成工具 ──

        // ── API 文档生成工具 ──

        // ── Git 扩展工具 ──

        // ── 代码片段管理工具 ──

        // ── 内置 MCP 工具 ──
        // 内置 MCP（Memory、GitHub、SQLite）已整体下线，builtin_mcp.rs 已删除；
        // 需要的 MCP 能力统一通过外部 MCP server（mcp_clients）提供。

        // ── 回补：功能空洞修复 ──
        // （此前 copy_file / git_* / search_content 等回补注册已在 v1.0.388 /
        // v1.0.405 随工具精简移除：执行实现、dispatch 与 undo 臂均已删除，
        // 旧名经 types::resolve_tool_name 改写到 run_command / search_files。）

        // ── 并行子代理工具（v1.0.405 起按需注册，见 register_subagent_tools）──
        // run_subagents_parallel 的执行依赖 AgentLoop 层注入的 SubagentManager
        // （tools crate 内仅有"子代理管理器未初始化"的失败存根）。当前仅 GUI
        // 入口在 provider 已配置时创建并注入 SubagentManager；CLI/server/headless
        // 从未接线，随默认集注册必然导致模型"调用即必败"。故不随默认工具集
        // 注册（"注册即应可用，不发布空工具"），改由已接线入口调用
        // register_subagent_tools()。

        // ── 会话历史工具（v1.0.405 起按需注册，见 register_session_tools）──
        // list_sessions / read_session_history 依赖 ToolContext.session_history_searcher：
        // CLI/server/headless 入口注入 None（调用必败），仅 GUI 入口注入
        // SessionStoreSearcher。故不再随默认工具集注册（"注册即应可用，不发布
        // 空工具"，对齐 R2.4-CLEANUP），改由 GUI 入口调用 register_session_tools()。

        tracing::info!("已注册 {} 个内置工具", self.count());
        Ok(())
    }

    /// 按需注册会话历史工具（v1.0.405 精简）
    ///
    /// list_sessions / read_session_history 依赖 ToolContext 注入的
    /// SessionHistorySearcher（session_history_searcher）。仅当入口实际接线时
    /// 才应调用本方法（当前为 GUI 入口）；未接线入口（CLI/server/headless）
    /// 调用这两个工具必然返回「会话历史搜索器未初始化」，故不注册。
    ///
    /// 对已存在的同名工具跳过（与 register_custom_tools 的重复语义一致），
    /// 重复调用安全。
    pub fn register_session_tools(&self) -> ToolResult<()> {
        fn register_or_skip(
            registry: &ToolRegistry,
            tool: Tool,
        ) -> ToolResult<()> {
            if registry.contains(&tool.name) {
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
            })),
        )?;

        register_or_skip(
            self,
            Tool::new(
                "read_session_history",
                "读取历史会话消息，支持角色过滤、范围与分页；不指定 session_id 时自动读最新活跃会话。",
                ToolCategory::System,
                RiskLevel::Low,
            )
            .with_parallelizable(true)
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "session_id": {"type": "string", "description": "会话 ID（来自 list_sessions），不填则读最新"},
                    "scope": {"type": "string", "enum": ["messages","events","all"], "description": "messages=工作视图（可能已压缩）；events=压缩前原文；all=优先 events（默认）", "default": "all"},
                    "role_filter": {"type": "string", "enum": ["user","assistant","tool","system"], "description": "只看某一角色"},
                    "from_offset": {"type": "integer", "description": "起始条目（0-based）", "default": 0},
                    "count": {"type": "integer", "description": "读取条数（默认 30，最大 100）", "default": 30},
                    "max_fallback_sessions": {"type": "integer", "description": "不指定 session_id 时，为找到含可读消息的最近会话最多回溯几个会话（默认 3）", "default": 3}
                }
            }))
        )?;

        tracing::info!("已注册 2 个会话历史工具（list_sessions / read_session_history）");
        Ok(())
    }

    /// 按需注册并行子代理工具（v1.0.405 精简）
    ///
    /// run_subagents_parallel 的真正执行在 agent 层的 SubagentManager
    /// （agent.rs 拦截后分派），tools crate 内仅有"子代理管理器未初始化"
    /// 的失败存根。仅当入口确实创建并注入了 SubagentManager 时才应调用
    /// 本方法（当前为 GUI 入口，且要求已配置默认 provider）；CLI/server/
    /// headless 未接线，注册即必败，故不随默认集注册。
    ///
    /// 对已存在的同名工具跳过，重复调用安全。
    pub fn register_subagent_tools(&self) -> ToolResult<()> {
        if self.contains("run_subagents_parallel") {
            tracing::debug!("子代理工具 'run_subagents_parallel' 已注册，跳过");
            return Ok(());
        }
        self.register(
            Tool::new(
                "run_subagents_parallel",
                 "并行派发多个独立子代理并汇总结果。默认 3 个，单批上限 4，超出分批；每个子代理预算=模型上下文窗口 80%、最多 100 轮。",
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
                         "description": "子任务数组（默认 3 个，最多 4 个，超出分批）",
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
            .with_system_prompt_snippet("并行派发独立子代理（默认 3、上限 4，超出分批）")
            .with_usage_guidelines([
                "任务必须独立、按区域切分，写操作各管不同文件；第一批跑完再派下一批"
            ]),
        )?;
        tracing::info!("已注册子代理工具 run_subagents_parallel");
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
        assert!(registry.contains("web_search"));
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
