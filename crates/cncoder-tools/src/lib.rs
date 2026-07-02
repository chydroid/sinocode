// =============================================================================
// CnCoder Tools - 工具系统库入口
// =============================================================================
// 工具系统是 Agent 与外部世界交互的桥梁，负责：
// 1. 工具注册与发现
// 2. 工具执行引擎
// 3. 内置核心工具集
// 4. MCP 客户端（Phase 1+）
// =============================================================================

pub mod error;
pub mod executor;
pub mod gitignore;
pub mod html_utils;
pub mod hashline;
pub mod mcp;
pub mod mcp_server;
pub mod partition;
pub mod patch;
pub mod process_tree;
pub mod registry;
pub mod repo_map;
pub mod tool_search;
pub mod types;
pub mod uri_resolver;
pub mod worktree;

// 重新导出核心类型
pub use error::ToolError;
pub use executor::ToolExecutor;
pub use mcp::{
    McpClient, McpHttpClient, McpServerConfig, McpTool, McpTransportConfig, PromptArgument,
    PromptInfo, PromptMessage, PromptMessageContent, PromptResult, ResourceContent, ResourceInfo,
};
pub use mcp_server::{McpServer, McpServerRunConfig};
pub use partition::{ToolPartition, infer_dependencies, partition_tool_names};
pub use registry::ToolRegistry;
pub use tool_search::{SearchableTool, ToolSearchIndex};
pub use types::*;
pub use patch::{PatchOperation, PatchResult, apply_patch_operation, parse_unified_diff, execute_apply_patch};
pub use repo_map::{RepoMap, RepoMapStats, Symbol, SymbolKind, FileSymbols, Language, detect_language};
pub use worktree::{Worktree, WorktreeManager};