// =============================================================================
// CnCoder Tools - 工具注册表
// =============================================================================
// 工具注册表负责管理所有已注册的工具，提供：
// 1. 工具注册与注销
// 2. 工具按名称/分类查询
// 3. 工具列表导出（用于 Prompt 构建）
// =============================================================================

use crate::error::{ToolError, ToolResult};
use crate::types::{RiskLevel, Tool, ToolCategory};
use std::collections::HashMap;

/// 工具注册表
///
/// 维护所有可用工具的注册信息。
/// 工具按名称索引，支持按分类和风险等级筛选。
pub struct ToolRegistry {
    /// 工具映射表（名称 → 工具定义）
    tools: HashMap<String, Tool>,

    /// 分类索引（分类 → 工具名称列表）
    category_index: HashMap<ToolCategory, Vec<String>>,
}

impl ToolRegistry {
    /// 创建空的工具注册表
    pub fn new() -> Self {
        Self {
            tools: HashMap::new(),
            category_index: HashMap::new(),
        }
    }

    /// 注册工具
    ///
    /// # 参数
    /// - `tool`: 工具定义
    ///
    /// # 错误
    /// - `ToolError::NameConflict`: 工具名称已存在
    pub fn register(&mut self, tool: Tool) -> ToolResult<()> {
        if self.tools.contains_key(&tool.name) {
            return Err(ToolError::NameConflict(format!(
                "工具 '{}' 已经注册",
                tool.name
            )));
        }

        let name = tool.name.clone();
        let category = tool.category.clone();

        self.tools.insert(name.clone(), tool);
        self.category_index
            .entry(category)
            .or_default()
            .push(name.clone());

        tracing::debug!("注册工具: {}", name);
        Ok(())
    }

    /// 注销工具
    pub fn unregister(&mut self, name: &str) -> ToolResult<Tool> {
        let tool = self
            .tools
            .remove(name)
            .ok_or_else(|| ToolError::ToolNotFound(name.to_string()))?;

        // 从分类索引中移除
        if let Some(names) = self.category_index.get_mut(&tool.category) {
            names.retain(|n| n != name);
        }

        tracing::debug!("注销工具: {}", name);
        Ok(tool)
    }

    /// 获取工具定义
    pub fn get(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name)
    }

    /// 检查工具是否已注册
    pub fn contains(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// 获取所有工具
    pub fn all(&self) -> Vec<&Tool> {
        self.tools.values().collect()
    }

    /// 按分类获取工具
    pub fn by_category(&self, category: &ToolCategory) -> Vec<&Tool> {
        self.category_index
            .get(category)
            .map(|names| names.iter().filter_map(|n| self.tools.get(n)).collect())
            .unwrap_or_default()
    }

    /// 按风险等级筛选工具
    pub fn by_risk_level(&self, max_risk: &RiskLevel) -> Vec<&Tool> {
        self.tools
            .values()
            .filter(|t| &t.risk_level <= max_risk)
            .collect()
    }

    /// 获取工具数量
    pub fn count(&self) -> usize {
        self.tools.len()
    }

    /// 获取所有工具名称
    pub fn names(&self) -> Vec<&str> {
        self.tools.keys().map(|s| s.as_str()).collect()
    }

    /// 获取所有分类
    pub fn categories(&self) -> Vec<&ToolCategory> {
        self.category_index.keys().collect()
    }

    /// 清空注册表
    pub fn clear(&mut self) {
        self.tools.clear();
        self.category_index.clear();
    }

    /// 注册内置工具集
    ///
    /// 注册 CnCoder 的核心内置工具，包括文件操作、命令执行、
    /// 代码分析、Git 操作、网络搜索等。
    pub fn register_builtin_tools(&mut self) -> ToolResult<()> {
        // ── 文件系统工具 ──
        self.register(
            Tool::new(
                "read_file",
                "读取文件内容。当需要查看文件内容时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径"},
                    "offset": {"type": "integer", "description": "起始行号"},
                    "limit": {"type": "integer", "description": "读取行数"}
                },
                "required": ["file_path"]
            })),
        )?;

        self.register(
            Tool::new(
                "write_file",
                "写入文件内容。当需要创建或覆盖文件时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径"},
                    "content": {"type": "string", "description": "文件内容"}
                },
                "required": ["file_path", "content"]
            })),
        )?;

        self.register(
            Tool::new(
                "edit_file",
                "编辑文件（查找替换）。当需要修改文件中的特定内容时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "文件绝对路径"},
                    "old_str": {"type": "string", "description": "要替换的旧内容"},
                    "new_str": {"type": "string", "description": "替换后的新内容"}
                },
                "required": ["file_path", "old_str", "new_str"]
            })),
        )?;

        self.register(
            Tool::new(
                "delete_file",
                "删除文件。谨慎使用！",
                ToolCategory::FileSystem,
                RiskLevel::Dangerous,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "要删除的文件绝对路径"}
                },
                "required": ["file_path"]
            })),
        )?;

        self.register(
            Tool::new(
                "apply_patch",
                "结构化 Patch 工具，支持 replace/insert/delete/create 四种操作，比简单字符串替换更精确安全。当需要精确修改文件内容时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "operations": {
                        "type": "array",
                        "description": "要执行的 Patch 操作列表",
                        "items": {
                            "type": "object",
                            "properties": {
                                "type": {"type": "string", "enum": ["replace", "insert", "delete", "create"], "description": "操作类型"},
                                "file_path": {"type": "string", "description": "文件路径（相对于项目根目录）"},
                                "old_content": {"type": "string", "description": "要替换的旧内容（replace 操作需要）"},
                                "new_content": {"type": "string", "description": "替换后的新内容（replace 操作需要）"},
                                "after": {"type": "string", "description": "插入位置前的内容（insert 操作需要）"},
                                "content": {"type": "string", "description": "要插入或删除的内容"}
                            },
                            "required": ["type", "file_path"]
                        }
                    }
                },
                "required": ["operations"]
            })),
        )?;

        self.register(
            Tool::new(
                "search_files",
                "按 glob 模式搜索文件。当需要查找匹配特定模式的文件时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "glob 模式，如 **/*.rs"},
                    "path": {"type": "string", "description": "搜索根目录"}
                },
                "required": ["pattern"]
            })),
        )?;

        self.register(
            Tool::new(
                "search_content",
                "搜索文件内容（类似 grep）。当需要在文件中查找特定文本或正则表达式时使用。",
                ToolCategory::FileSystem,
                RiskLevel::Low,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "搜索模式（支持正则表达式）"},
                    "path": {"type": "string", "description": "搜索路径（文件或目录）"},
                    "glob": {"type": "string", "description": "文件过滤 glob"}
                },
                "required": ["pattern"]
            })),
        )?;

        // ── 命令执行工具 ──
        self.register(
            Tool::new(
                "run_command",
                "执行 shell 命令。当需要运行终端命令时使用。",
                ToolCategory::Command,
                RiskLevel::High,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "要执行的命令"},
                    "cwd": {"type": "string", "description": "工作目录"},
                    "timeout_ms": {"type": "integer", "description": "超时时间（毫秒）"}
                },
                "required": ["command"]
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
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "staged": {"type": "boolean", "description": "是否只查看已暂存的变更"}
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
            .with_parameters(serde_json::json!({"type": "object", "properties": {}})),
        )?;

        // ── 网络工具 ──
        self.register(
            Tool::new(
                "web_search",
                "搜索互联网内容。当需要获取最新信息时使用。",
                ToolCategory::Network,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "搜索查询"},
                    "num": {"type": "integer", "description": "结果数量", "default": 5}
                },
                "required": ["query"]
            })),
        )?;

        self.register(
            Tool::new(
                "web_fetch",
                "获取网页内容。当需要读取特定 URL 的内容时使用。",
                ToolCategory::Network,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "网页 URL"}
                },
                "required": ["url"]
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
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "todos": {"type": "array", "description": "任务列表"},
                    "merge": {"type": "boolean", "description": "是否合并到现有列表"}
                },
                "required": ["todos", "merge"]
            })),
        )?;

        // ── 用户交互工具 ──
        self.register(
            Tool::new(
                "ask_user",
                "向用户提问。当需要用户决策或澄清时使用。",
                ToolCategory::UserInteraction,
                RiskLevel::Low,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "要问的问题"},
                    "options": {"type": "array", "description": "可选选项"}
                },
                "required": ["question"]
            })),
        )?;

        // ── 子代理工具 ──
        self.register(
            Tool::new(
                "task",
                "启动子代理执行任务。当需要将复杂任务委派给专门的子代理时使用。",
                ToolCategory::ProjectManagement,
                RiskLevel::Medium,
            )
            .with_parameters(serde_json::json!({
                "type": "object",
                "properties": {
                    "description": {"type": "string", "description": "任务的简短描述"},
                    "agent_type": {"type": "string", "description": "子代理类型: explore/plan/general", "enum": ["explore", "plan", "general"]},
                    "prompt": {"type": "string", "description": "子代理的详细指令"}
                },
                "required": ["description", "prompt"]
            }))
            .with_parallelizable(false),
        )?;

        tracing::info!("已注册 {} 个内置工具", self.count());
        Ok(())
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        let mut registry = Self::new();
        // 注册内置工具（忽略错误，因为初始化时不会有冲突）
        let _ = registry.register_builtin_tools();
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
    fn test_register_and_get() {
        let mut registry = ToolRegistry::new();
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
        let mut registry = ToolRegistry::new();
        let tool = Tool::new("dup", "test", ToolCategory::FileSystem, RiskLevel::Low);

        registry.register(tool.clone()).unwrap();
        let result = registry.register(tool);
        assert!(result.is_err());
    }

    #[test]
    fn test_by_category() {
        let mut registry = ToolRegistry::new();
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
        let mut registry = ToolRegistry::new();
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
}