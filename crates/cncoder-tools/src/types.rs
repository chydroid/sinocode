// =============================================================================
// CnCoder Tools - 通用类型定义
// =============================================================================
// 定义工具系统的核心数据类型：
// - Tool: 工具定义（名称、描述、参数 Schema）
// - ToolResult: 工具执行结果
// - ToolCategory: 工具分类
// - RiskLevel: 操作风险等级
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

// =============================================================================
// 检查点回调 trait
// =============================================================================

/// 检查点回调 trait
///
/// 定义工具执行器在写操作前创建检查点的接口。
/// 由 cncoder-core 的 CheckpointManager 实现，
/// 通过依赖倒置避免 cncoder-tools 对 cncoder-core 的循环依赖。
#[async_trait::async_trait]
pub trait CheckpointCallback: Send + Sync {
    /// 在写操作前创建检查点
    ///
    /// # 参数
    /// - `description`: 检查点描述
    /// - `affected_files`: 受影响的文件路径列表
    async fn create_checkpoint_before_write(
        &self,
        description: &str,
        affected_files: Vec<String>,
    );
}

// =============================================================================
// 工具定义
// =============================================================================

/// 工具定义
///
/// 每个工具都有一个唯一的名称、描述和参数 Schema。
/// 工具名称建议使用前缀分层命名，如 `file_read`、`git_commit`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    /// 工具名称（唯一标识，建议使用前缀分层命名）
    pub name: String,

    /// 工具描述（精简为"何时使用"，而非"是什么"）
    pub description: String,

    /// 参数定义（JSON Schema 格式）
    pub parameters: serde_json::Value,

    /// 工具分类
    pub category: ToolCategory,

    /// 操作风险等级
    pub risk_level: RiskLevel,

    /// 是否支持并行执行
    pub parallelizable: bool,

    /// 是否需要用户确认
    pub requires_approval: bool,

    /// 工具版本
    pub version: String,
}

impl Tool {
    /// 创建新的工具定义
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        category: ToolCategory,
        risk_level: RiskLevel,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters: serde_json::json!({}),
            category,
            risk_level,
            parallelizable: true,
            requires_approval: matches!(risk_level, RiskLevel::High | RiskLevel::Dangerous),
            version: "1.0.0".to_string(),
        }
    }

    /// 设置参数 Schema
    pub fn with_parameters(mut self, params: serde_json::Value) -> Self {
        self.parameters = params;
        self
    }

    /// 设置是否可并行
    pub fn with_parallelizable(mut self, parallelizable: bool) -> Self {
        self.parallelizable = parallelizable;
        self
    }

    /// 设置是否需要审批
    pub fn with_approval(mut self, requires_approval: bool) -> Self {
        self.requires_approval = requires_approval;
        self
    }
}

// =============================================================================
// 工具分类
// =============================================================================

/// 工具分类
///
/// 用于组织和筛选工具，帮助模型更好地理解工具用途。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolCategory {
    /// 文件系统操作
    FileSystem,
    /// 命令执行
    Command,
    /// 代码分析（LSP）
    CodeAnalysis,
    /// Git 版本控制
    Git,
    /// 网络操作
    Network,
    /// 项目管理
    ProjectManagement,
    /// 用户交互
    UserInteraction,
    /// 系统信息
    System,
    /// MCP 外部工具
    Mcp,
    /// 自定义分类
    Custom(String),
}

// =============================================================================
// 风险等级
// =============================================================================

/// 操作风险等级
///
/// 决定操作的审批策略：
/// - Low: 只读操作，自动通过
/// - Medium: 修改文件，首次确认后后续自动
/// - High: 系统级操作，每次确认
/// - Dangerous: 破坏性操作，强制阻断
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskLevel {
    /// 低风险：只读操作（如读取文件、搜索代码）
    Low,
    /// 中风险：修改文件（如编辑文件、git commit）
    Medium,
    /// 高风险：系统级操作（如执行 shell 命令、网络请求）
    High,
    /// 危险：破坏性操作（如 rm -rf、修改系统配置）
    Dangerous,
}

// =============================================================================
// 工具执行结果
// =============================================================================

/// 工具执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolExecutionResult {
    /// 是否成功
    pub success: bool,

    /// 工具名称
    pub tool_name: String,

    /// 结果内容（成功时）
    pub content: Option<String>,

    /// 错误信息（失败时）
    pub error: Option<String>,

    /// 执行耗时（毫秒）
    pub duration_ms: u64,

    /// 额外元数据
    pub metadata: HashMap<String, String>,
}

impl ToolExecutionResult {
    /// 创建成功结果
    pub fn success(tool_name: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            success: true,
            tool_name: tool_name.into(),
            content: Some(content.into()),
            error: None,
            duration_ms: 0,
            metadata: HashMap::new(),
        }
    }

    /// 创建失败结果
    pub fn failure(tool_name: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            success: false,
            tool_name: tool_name.into(),
            content: None,
            error: Some(error.into()),
            duration_ms: 0,
            metadata: HashMap::new(),
        }
    }

    /// 设置执行耗时
    pub fn with_duration(mut self, ms: u64) -> Self {
        self.duration_ms = ms;
        self
    }
}

// =============================================================================
// 工具调用上下文
// =============================================================================

/// 工具调用上下文
///
/// 包含工具执行时的环境信息，如工作目录、沙箱配置等。
#[derive(Clone)]
pub struct ToolContext {
    /// 工作目录
    pub working_dir: String,

    /// 是否为 Plan Mode（只读）
    pub plan_mode: bool,

    /// 是否跳过审批
    pub skip_approval: bool,

    /// 超时时间（毫秒）
    pub timeout_ms: u64,

    /// 最大文件读取大小（字节），0 表示不限制
    pub max_file_read_size: usize,

    /// 命令执行超时（秒），0 表示使用 timeout_ms
    pub command_timeout_secs: u64,

    /// OS 级沙箱配置（可选）
    pub os_sandbox_config: Option<cncoder_sandbox::OsSandboxConfig>,

    /// 检查点回调（可选，用于在写操作前自动创建检查点）
    pub checkpoint_callback: Option<Arc<dyn CheckpointCallback>>,

    /// 流式输出回调（可选，用于命令执行时实时输出）
    /// 参数: (stream_type, line)，stream_type 为 "stdout" 或 "stderr"
    #[allow(clippy::type_complexity)]
    pub output_callback: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
}

impl Default for ToolContext {
    fn default() -> Self {
        Self {
            working_dir: ".".to_string(),
            plan_mode: false,
            skip_approval: false,
            timeout_ms: 30_000,
            max_file_read_size: 10 * 1024 * 1024, // 10MB
            command_timeout_secs: 120,
            os_sandbox_config: None,
            checkpoint_callback: None,
            output_callback: None,
        }
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tool_creation() {
        let tool = Tool::new(
            "file_read",
            "读取文件内容",
            ToolCategory::FileSystem,
            RiskLevel::Low,
        )
        .with_parameters(serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "文件路径"}
            },
            "required": ["path"]
        }));

        assert_eq!(tool.name, "file_read");
        assert_eq!(tool.category, ToolCategory::FileSystem);
        assert_eq!(tool.risk_level, RiskLevel::Low);
        assert!(!tool.requires_approval);
    }

    #[test]
    fn test_risk_level_dangerous_requires_approval() {
        let tool = Tool::new(
            "file_delete",
            "删除文件",
            ToolCategory::FileSystem,
            RiskLevel::Dangerous,
        );
        assert!(tool.requires_approval);
    }

    #[test]
    fn test_execution_result_success() {
        let result = ToolExecutionResult::success("file_read", "文件内容");
        assert!(result.success);
        assert_eq!(result.content, Some("文件内容".to_string()));
        assert!(result.error.is_none());
    }

    #[test]
    fn test_execution_result_failure() {
        let result = ToolExecutionResult::failure("file_read", "文件不存在");
        assert!(!result.success);
        assert!(result.error.is_some());
    }
}