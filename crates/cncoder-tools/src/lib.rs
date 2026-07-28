//! # CnCoder Tools - 工具系统库入口
//!
//! 工具系统是 Agent 与外部世界交互的桥梁，负责：
//! 1. 工具注册与发现
//! 2. 工具执行引擎
//! 3. 内置核心工具集
//! 4. MCP 客户端（Phase 1+）

pub mod api_doc;
pub mod batch;
pub mod dep_analyzer;
pub mod error;
pub mod executor;
pub mod fuzzy;
pub mod gitignore;
pub mod html_utils;
pub mod hashline;
pub mod mcp;
pub mod mcp_server;
pub mod partition;
pub mod patch;
pub mod pdf;
pub mod process_tree;
pub mod proj_struct;
pub mod registry;
pub mod repo_map;
pub mod code_metrics;
pub mod codegraph_tools;
pub mod snippet_manager;
pub mod test_gen;
pub mod tool_search;
pub mod types;
pub mod uri_resolver;
pub mod worktree;

// 重新导出核心类型
pub use error::ToolError;
pub use executor::{ToolExecutor, fetch_url_for_context};
pub use mcp::{
    CachedMcpSchema, McpClient, McpHttpClient, McpSchemaCache, McpServerConfig, McpTool,
    McpTransportConfig, PromptArgument, PromptInfo, PromptMessage, PromptMessageContent,
    PromptResult, ResourceContent, ResourceInfo,
};
pub use mcp_server::{McpServer, McpServerRunConfig};
pub use partition::{ToolPartition, infer_dependencies, partition_tool_names};
pub use registry::ToolRegistry;
pub use tool_search::{SearchableTool, ToolSearchIndex};
pub use types::*;
pub use patch::{PatchOperation, PatchResult, apply_patch_operation, parse_unified_diff, execute_apply_patch};
pub use repo_map::{RepoMap, RepoMapStats, Symbol, SymbolKind, FileSymbols, Language, detect_language};
pub use worktree::{Worktree, WorktreeManager};
pub use snippet_manager::{
    CodeSnippet, SnippetCollection, SnippetManager, SnippetManagerConfig, SnippetSearchQuery,
    SortOrder,
};

// =============================================================================
// 原子文件写入
// =============================================================================
// Bug High 修复：所有文件编辑工具（write_file/edit_file/patch/hash_edit 等）
// 必须使用原子写入模式，避免进程崩溃/磁盘满/断电时留下半截文件。
//
// 实现策略（POSIX 原子 rename）：
//   1. 写入同目录临时文件（命名 .{原名}.tmp.{random}）
//   2. sync_all 确保数据落盘
//   3. rename 到目标路径（POSIX 原子；Windows MoveFileEx 带 REPLACE_EXISTING 近似原子）
//   4. 失败时清理临时文件
//
// 重要：sync_all + rename 必须在 spawn_blocking 中执行，
// 因为 tokio::fs::File 的 Drop 是 async 的，可能导致 Windows 上 rename 时
// 文件句柄未关闭，触发"拒绝访问 (os error 5)"错误。
// =============================================================================

use std::path::Path;

/// 原子写入文件（async 版本）
///
/// 使用 temp file + rename 模式，保证写入要么完全成功要么完全失败，
/// 不会因崩溃/磁盘满留下半截文件。
///
/// # 参数
/// - `path`: 目标文件路径
/// - `content`: 文件内容
///
/// # 错误
/// 任何 IO 错误都会返回 Err，临时文件会被清理。
pub async fn atomic_write_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let path = path.to_path_buf();
    let content = content.to_vec();

    // 在 spawn_blocking 中执行同步 IO，确保文件句柄在 rename 前完全关闭
    tokio::task::spawn_blocking(move || atomic_write_file_sync(&path, &content))
        .await
        .map_err(|e| std::io::Error::other(format!("spawn_blocking 失败: {}", e)))?
}

/// 原子写入文件（sync 版本，用于 spawn_blocking 场景或同步代码路径）
///
/// 使用 tempfile crate 的 NamedTempFile + persist，它在 Windows 上
/// 正确处理 MoveFileEx + MOVEFILE_REPLACE_EXISTING，避免 "拒绝访问" 错误。
pub fn atomic_write_file_sync(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use tempfile::NamedTempFile;

    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "无效路径: 无父目录"))?;

    std::fs::create_dir_all(parent)?;

    // 在同目录创建临时文件（避免跨设备 rename 失败）
    let mut tmp = NamedTempFile::new_in(parent)?;
    {
        use std::io::Write;
        tmp.write_all(content)?;
        tmp.as_file().sync_all()?;
    }
    // persist 会原子地 rename 到目标路径（Windows 上使用 MoveFileEx + REPLACE_EXISTING）
    tmp.persist(path).map_err(|e| {
        std::io::Error::other(format!("原子写入 persist 失败: {}", e))
    })?;
    Ok(())
}

#[cfg(test)]
mod atomic_write_tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_atomic_write_file_creates_new_file() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.txt");
        atomic_write_file(&path, b"hello world").await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello world");
    }

    #[tokio::test]
    async fn test_atomic_write_file_overwrites_existing() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test.txt");
        std::fs::write(&path, b"old content").unwrap();

        atomic_write_file(&path, b"new content").await.unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"new content");
    }

    #[tokio::test]
    async fn test_atomic_write_file_creates_parent_dirs() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sub").join("dir").join("test.txt");

        atomic_write_file(&path, b"nested").await.unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"nested");
    }

    #[tokio::test]
    async fn test_atomic_write_file_sync_basic() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sync_test.txt");

        atomic_write_file_sync(&path, b"sync content").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"sync content");
    }

    #[tokio::test]
    async fn test_atomic_write_file_no_tmp_residue() {
        // 验证写入成功后临时文件被清理
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("clean.txt");

        atomic_write_file(&path, b"clean").await.unwrap();

        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1, "应只保留目标文件，无临时文件残留");
    }
}