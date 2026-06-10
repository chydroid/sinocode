// =============================================================================
// CnCoder Tools - 工具调用分区器
// =============================================================================
// 对标 Claude Code 的 partitionToolCalls
// 将工具调用分为并发安全组和串行组：
// - 并发安全组：只读工具（read_file, search_files 等），可并行执行
// - 串行组：写入工具（write_file, edit_file 等），需独占执行
// =============================================================================

use crate::registry::ToolRegistry;

/// 工具调用分区结果
///
/// 将工具调用按并发安全性分为两组：
/// - `concurrent`: 可并发执行的工具名称列表
/// - `serial`: 需要串行执行的工具名称列表
#[derive(Debug, Clone)]
pub struct ToolPartition {
    /// 可并发执行的工具名称列表
    pub concurrent: Vec<String>,
    /// 需要串行执行的工具名称列表
    pub serial: Vec<String>,
}

/// 将工具名称分为并发组和串行组
///
/// 对标 Claude Code 的 partitionToolCalls 逻辑。
/// 根据工具注册表中的 `parallelizable` 标记，将工具名称分为：
/// - 并发安全组：可与其他工具并行执行（如只读操作）
/// - 串行组：需要独占执行（如写入操作、命令执行）
///
/// # 参数
/// - `tool_names`: 工具名称列表
/// - `registry`: 工具注册表，用于查询 parallelizable 标记
///
/// # 返回
/// 分区结果，包含并发组和串行组
pub fn partition_tool_names(
    tool_names: &[&str],
    registry: &ToolRegistry,
) -> ToolPartition {
    let mut concurrent = Vec::new();
    let mut serial = Vec::new();

    for name in tool_names {
        if registry.is_parallelizable(name) {
            concurrent.push(name.to_string());
        } else {
            serial.push(name.to_string());
        }
    }

    ToolPartition { concurrent, serial }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{RiskLevel, Tool, ToolCategory};

    #[test]
    fn test_partition_concurrent_and_serial() {
        let mut registry = ToolRegistry::new();
        registry.register(
            Tool::new("read_file", "读取文件", ToolCategory::FileSystem, RiskLevel::Low)
                .with_parallelizable(true),
        ).unwrap();
        registry.register(
            Tool::new("write_file", "写入文件", ToolCategory::FileSystem, RiskLevel::Medium)
                .with_parallelizable(false),
        ).unwrap();
        registry.register(
            Tool::new("search_files", "搜索文件", ToolCategory::FileSystem, RiskLevel::Low)
                .with_parallelizable(true),
        ).unwrap();

        let partition = partition_tool_names(
            &["read_file", "write_file", "search_files"],
            &registry,
        );

        assert_eq!(partition.concurrent, vec!["read_file", "search_files"]);
        assert_eq!(partition.serial, vec!["write_file"]);
    }

    #[test]
    fn test_partition_all_concurrent() {
        let mut registry = ToolRegistry::new();
        registry.register(
            Tool::new("read_file", "读取文件", ToolCategory::FileSystem, RiskLevel::Low)
                .with_parallelizable(true),
        ).unwrap();

        let partition = partition_tool_names(&["read_file"], &registry);
        assert_eq!(partition.concurrent, vec!["read_file"]);
        assert!(partition.serial.is_empty());
    }

    #[test]
    fn test_partition_all_serial() {
        let mut registry = ToolRegistry::new();
        registry.register(
            Tool::new("write_file", "写入文件", ToolCategory::FileSystem, RiskLevel::Medium)
                .with_parallelizable(false),
        ).unwrap();

        let partition = partition_tool_names(&["write_file"], &registry);
        assert!(partition.concurrent.is_empty());
        assert_eq!(partition.serial, vec!["write_file"]);
    }

    #[test]
    fn test_partition_unknown_tool_defaults_to_serial() {
        let registry = ToolRegistry::new(); // 空注册表

        let partition = partition_tool_names(&["unknown_tool"], &registry);
        // 未知工具默认不可并发（安全策略）
        assert!(partition.concurrent.is_empty());
        assert_eq!(partition.serial, vec!["unknown_tool"]);
    }

    #[test]
    fn test_partition_empty() {
        let registry = ToolRegistry::new();
        let partition = partition_tool_names(&[], &registry);
        assert!(partition.concurrent.is_empty());
        assert!(partition.serial.is_empty());
    }
}
