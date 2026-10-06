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
                    "file_path": {"type": "string", "description": "文件绝对路径"},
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
                    "tool_call_id": {"type": "string", "description": "工具调用 ID（截断提示中给出）"},
                    "page": {"type": "integer", "description": "页码（0-based，默认 0）", "default": 0},
                    "page_size": {"type": "integer", "description": "每页字符数（默认 4000，范围 200-20000）", "default": 4000}
                },
                "required": ["tool_call_id"]
            }))
            .with_usage_guidelines([
                "仅当结果出现截断提示（[工具输出已被截断]/[完整结果已暂存...]/[重复工具结果已省略...]）时用，常规结果勿推测性调用",
                "页码超范围会返回提示，减小 page 或核对 tool_call_id"
            ]),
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
                    "file_path": {"type": "string", "description": "文件绝对路径"},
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
                    "file_path": {"type": "string", "description": "文件绝对路径"},
                    "old_str": {"type": "string", "description": "旧内容（逐字精确匹配，含缩进空白与换行；在文件中必须唯一）"},
                    "new_str": {"type": "string", "description": "新内容"},
                    "start_line": {"type": "integer", "description": "1-based 行号，多匹配时缩小范围"},
                    "replace_all": {"type": "boolean", "description": "替换所有匹配（默认 false）"},
                    "then_run": {"type": "object", "description": "替换成功后立即执行的命令（可选）", "properties": {"command": {"type": "string", "description": "命令"}, "timeout_ms": {"type": "integer", "description": "超时毫秒"}}}
                },
                // required 置空：缺失参数时由 executor 给出清晰错误
                "required": []
            }))
            // v1.0.414 S5：对标 Pi edit 指南（精确/最小唯一/对原文件匹配）
            .with_usage_guidelines([
                "old_str 必须与文件内容逐字一致（缩进、空白、换行都算），匹配失败先重新 read_file 核对，不要猜空白",
                "old_str 在保证文件内唯一的前提下尽量短，只含要改的最小片段加少量上下文，禁止把大段未改区域包进来",
                "一次只替换一处；同一片段有多处匹配时必须用 start_line 限定或 replace_all，不要依赖命中第一个；多个不相邻改动分多次调用，每次 old_str 都要独立唯一"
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
                    "pattern": {"type": "string", "description": "glob 文件名模式，如 **/*.rs、*.toml；裸 *.rs 匹配任意层级"},
                    "path": {"type": "string", "description": "搜索根目录（默认工作目录）"},
                    "content": {"type": "string", "description": "ripgrep 正则；提供后切换为内容搜索"},
                    "grep": {"type": "string", "description": "content 的别名（兼容）"},
                    "file_pattern": {"type": "string", "description": "内容模式限定文件 glob，如 **/*.rs；别名 include/glob"},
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
                    "timeout_ms": {"type": "integer", "description": "超时毫秒"},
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

        // ── 后台命令管理工具 ──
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
            .with_usage_guidelines([
                "先用 web_search 找到来源链接，再用 web_fetch 抓取原文",
                "页面过大时调小 max_length，或改用 text 格式"
            ]),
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
            })),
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
                    "recursive": {"type": "boolean", "description": "递归子目录（默认 false，大项目慎用）", "default": false}
                },
                "required": []
            }))
            .with_system_prompt_snippet("列出目录文件/子目录；了解项目结构的入口")
            .with_usage_guidelines([
                "先列顶层再逐层深入；定位文件优先用 search_files"
            ]),
        )?;

        // 会话工具（list_sessions / read_session_history）与子代理工具
        // （run_subagents_parallel）按需注册：依赖仅 GUI 入口注入的回调/管理器，
        // CLI/server 未接线，注册即必败。见 register_session_tools /
        // register_subagent_tools。

        // ── script 工具（R13-P3）──
        //
        // 受限脚本执行器：让模型在沙箱内批量调用工具并过滤输出，
        // 只把摘要交给模型（移植自 pi codemode 的核心思想）。
        // 定义见 script::host::build_tool。
        //
        // 必须注册在**本函数内**：只有这里是无条件执行的路径
        // （register_subagent_tools 依赖 GUI 注入，CLI/server 不会调用）。
        self.register(crate::script::host::build_tool())?;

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
        fn register_or_skip(registry: &ToolRegistry, tool: Tool) -> ToolResult<()> {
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
            .with_usage_guidelines([
                "任务互不重叠、按区域切分，写操作各管不同文件；第一批跑完再派下一批"
            ]),
        )?;
        tracing::info!("已注册子代理工具 run_subagents_parallel");

        // 注：script 工具**不在此处**注册 —— 本函数依赖 GUI 注入的子代理管理器，
        // CLI/server 不会调用它。script 属无条件内置工具，
        // 注册点在 register_builtin_tools（见该函数末尾）。

        Ok(())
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
        // 且 `cncoder_tools tools` 只显示 13 个工具却无人察觉。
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

    /// v1.0.439：内置工具清单护栏（核心集，无条件注册）。
    ///
    /// 背景：工具数量历史上从 14 → 99 → 13 → 17，**每次变动都没有显式确认**，
    /// 用户察觉时已经「莫名多出好几个」。99 个那会儿模型挑工具本身就是负担；
    /// 反过来，v1.0.405 精简时又把 `delete_file`/`move_file` 一并砍掉，
    /// 至今没有替代 —— 属于「无声的能力缺口」。
    ///
    /// 内置工具分三层，这里钉死的是最外层（所有入口都会有）：
    ///   核心集 11 个（本测试）
    ///   + 会话集 2 个（register_session_tools，仅 GUI）
    ///   + 子代理 1 个（register_subagent_tools，仅 GUI 且已注入管理器）
    ///   = GUI 全开 14 个，CLI/headless 11 个。
    ///
    /// v1.0.439：移除 check_command / list_background_commands /
    /// kill_background_command —— 后台命令启动回执已给出 OS PID 与日志路径，
    /// 「查状态 / 终止」用 taskkill、ps、read_file 即可，不必占三个工具位。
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
            "read_tool_result",
            "run_command",
            "script",
            "search_files",
            "todo_write",
            "web_fetch",
            "web_search",
            "write_file",
        ];

        assert_eq!(
            names, expected,
            "核心内置工具清单发生变化（当前 {} 个，期望 {} 个）。\n\
             若为有意增删：同步更新本清单并在 CHANGELOG 写明理由。\n\
             若无意：查 register_builtin_tools 是否有工具被误注册/误删除。\n\
             当前实际: {:?}",
            names.len(),
            expected.len(),
            names
        );
    }

    /// v1.0.439：GUI 全开时的完整清单（核心 11 + 会话 2 + 子代理 1 = 14）。
    ///
    /// 这层单独钉死，是因为「按需注册」的工具最容易悄悄变化 ——
    /// 改 GUI 接线时顺手多注册一个，CLI 侧完全无感。
    #[test]
    fn gui_full_tool_inventory_is_frozen() {
        let registry = ToolRegistry::new();
        registry.register_builtin_tools().expect("注册内置工具失败");
        registry
            .register_session_tools()
            .expect("注册会话工具失败");
        registry
            .register_subagent_tools()
            .expect("注册子代理工具失败");

        let names = visible_names(&registry);
        let expected = vec![
            "edit_file",
            "list_directory",
            "list_sessions",
            "read_file",
            "read_session_history",
            "read_tool_result",
            "run_command",
            "run_subagents_parallel",
            "script",
            "search_files",
            "todo_write",
            "web_fetch",
            "web_search",
            "write_file",
        ];

        assert_eq!(
            names, expected,
            "GUI 全开清单发生变化（当前 {} 个，期望 {} 个）。\n\
             注意按需注册层（register_session_tools / register_subagent_tools）\n\
             的增删在 CLI 侧不会暴露，务必同步更新本清单与 CHANGELOG。\n\
             当前实际: {:?}",
            names.len(),
            expected.len(),
            names
        );
    }

    /// v1.0.439：会话工具不得进核心集。
    ///
    /// list_sessions / read_session_history 依赖 GUI 注入的
    /// SessionHistorySearcher，CLI 未接线时调用必然报「搜索器未初始化」。
    /// 若有人图省事把它们挪进 register_builtin_tools，CLI 上就会多出两个
    /// 注定失败的工具 —— 模型会去调，然后拿到错误。这里显式拦住。
    #[test]
    fn session_tools_stay_out_of_core_set() {
        let registry = ToolRegistry::new();
        registry.register_builtin_tools().expect("注册内置工具失败");
        let names = visible_names(&registry);
        assert!(
            !names.contains(&"list_sessions".to_string()),
            "list_sessions 必须按需注册，不能进核心集（CLI 未接线，注册即必败）"
        );
        assert!(
            !names.contains(&"read_session_history".to_string()),
            "read_session_history 必须按需注册，不能进核心集（CLI 未接线，注册即必败）"
        );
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
