// =============================================================================
// SinoCode Tools - 工具调用分区器
// =============================================================================
// 对标 partitionToolCalls
// 将工具调用分为并发安全组和串行组：
// - 并发安全组：只读工具（read_file, search_files 等），可并行执行
// - 串行组：写入工具（write_file, edit_file 等），需独占执行
// =============================================================================

use crate::registry::ToolRegistry;
use std::collections::HashSet;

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
/// 对标 partitionToolCalls 逻辑。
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
pub fn partition_tool_names(tool_names: &[&str], registry: &ToolRegistry) -> ToolPartition {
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

/// 推断工具调用间的依赖关系，基于数据依赖构建 DAG 并分层
///
/// 依赖规则：
/// 1. write_file/edit_file/apply_patch 依赖于之前的 read_file（同一文件）
/// 2. edit_file 依赖于之前的 write_file（同一文件）
/// 3. 同一目标的写操作按顺序执行
/// 4. run_command 是**执行屏障**：命令可能通过重定向/格式化器创建或改写任意文件
///    （如 `python ... > out.txt`、`cargo fmt`），与文件目标字符串永远对不上。
///    因此 run_command 依赖其之前的全部工具，且其后的全部工具依赖最近的
///    run_command——防止 `run_command > a.txt` 与 `read_file(a.txt)` 同批时
///    read_file 在并发组抢先运行报「文件不存在」，或 `cargo fmt` 与 edit_file 踩踏。
///
/// 返回分层结果，每层内的工具可并发执行，层间需顺序执行。
pub fn infer_dependencies(tool_calls: &[(String, serde_json::Value)]) -> Vec<Vec<usize>> {
    let n = tool_calls.len();
    let mut layers: Vec<Vec<usize>> = Vec::new();
    let mut executed: Vec<bool> = vec![false; n];

    // 构建依赖图
    let mut deps: Vec<HashSet<usize>> = vec![HashSet::new(); n];
    let mut last_command_idx: Option<usize> = None;

    for i in 0..n {
        let (name_i, args_i) = &tool_calls[i];
        let target_i = get_tool_target(name_i, args_i);
        let is_cmd_i = name_i == "run_command";

        if is_cmd_i {
            // 命令屏障：等前面所有已声明的工具完成（含不同文件的写与读）
            deps[i].extend(
                (0..i)
                    .filter(|&j| tool_calls[j].0 != "run_command")
                    .collect::<HashSet<_>>(),
            );
        } else if let Some(cmd_idx) = last_command_idx {
            // 屏障之后的调用必须等屏障命令执行完毕（命令在串行组，放同层也会被并发组抢先）
            deps[i].insert(cmd_idx);
        }

        for (j, (name_j, args_j)) in tool_calls.iter().enumerate().take(i) {
            let target_j = get_tool_target(name_j, args_j);

            // 如果两个工具操作同一目标，且至少一个是写操作
            if let (Some(t1), Some(t2)) = (&target_i, &target_j) {
                if t1 == t2 {
                    let i_is_write = is_write_tool(name_i);
                    let j_is_write = is_write_tool(name_j);
                    if i_is_write || j_is_write {
                        deps[i].insert(j);
                    }
                }
            }

            // edit_file 依赖于同文件的 read_file
            if name_i == "edit_file" && name_j == "read_file" {
                if let (Some(t1), Some(t2)) = (&target_i, &target_j) {
                    if t1 == t2 {
                        deps[i].insert(j);
                    }
                }
            }
        }

        if is_cmd_i {
            last_command_idx = Some(i);
        }
    }

    // 拓扑排序，分层
    while executed.iter().any(|&e| !e) {
        let mut layer = Vec::new();
        for (i, &executed_flag) in executed.iter().enumerate() {
            if !executed_flag && deps[i].iter().all(|&d| executed[d]) {
                layer.push(i);
            }
        }
        if layer.is_empty() {
            // 循环依赖，强制加入未执行的
            for (i, &executed_flag) in executed.iter().enumerate() {
                if !executed_flag {
                    layer.push(i);
                }
            }
        }
        for &i in &layer {
            executed[i] = true;
        }
        layers.push(layer);
    }

    layers
}

/// 从工具参数中提取操作目标（文件路径或命令）
fn get_tool_target(name: &str, args: &serde_json::Value) -> Option<String> {
    match name {
        // v1.0.405：随工具精简收窄——delete_file/file_index 不再注册（旧名经
        // resolve_tool_name 改写到 run_command/search_files），分支永不匹配。
        // v1.0.655：write_file 收编进 edit_file，保留 write_file 匹配历史会话事件。
        "read_file" | "edit_file" | "write_file" => args
            .get("file_path")
            .or_else(|| args.get("path"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        "run_command" => {
            // 命令中引用的文件路径（简化处理）
            args.get("command")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        }
        "search_files" => args
            .get("directory")
            .or_else(|| args.get("path"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        _ => None,
    }
}

/// 判断工具是否为写操作
///
/// v1.0.405：随工具精简收窄——delete_file/move_file/create_directory/编辑族旧名
/// 均已下线（旧名经 resolve_tool_name 改写到 run_command/edit_file），
/// v1.0.655 write_file 收编进 edit_file。保留 write_file 匹配历史会话事件。
fn is_write_tool(name: &str) -> bool {
    matches!(name, "edit_file" | "write_file")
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
        let registry = ToolRegistry::new();
        registry
            .register(
                Tool::new(
                    "read_file",
                    "读取文件",
                    ToolCategory::FileSystem,
                    RiskLevel::Low,
                )
                .with_parallelizable(true),
            )
            .unwrap();
        registry
            .register(
                Tool::new(
                    "write_file",
                    "写入文件",
                    ToolCategory::FileSystem,
                    RiskLevel::Medium,
                )
                .with_parallelizable(false),
            )
            .unwrap();
        registry
            .register(
                Tool::new(
                    "search_files",
                    "搜索文件",
                    ToolCategory::FileSystem,
                    RiskLevel::Low,
                )
                .with_parallelizable(true),
            )
            .unwrap();

        let partition =
            partition_tool_names(&["read_file", "write_file", "search_files"], &registry);

        assert_eq!(partition.concurrent, vec!["read_file", "search_files"]);
        assert_eq!(partition.serial, vec!["write_file"]);
    }

    #[test]
    fn test_partition_all_concurrent() {
        let registry = ToolRegistry::new();
        registry
            .register(
                Tool::new(
                    "read_file",
                    "读取文件",
                    ToolCategory::FileSystem,
                    RiskLevel::Low,
                )
                .with_parallelizable(true),
            )
            .unwrap();

        let partition = partition_tool_names(&["read_file"], &registry);
        assert_eq!(partition.concurrent, vec!["read_file"]);
        assert!(partition.serial.is_empty());
    }

    #[test]
    fn test_partition_all_serial() {
        let registry = ToolRegistry::new();
        registry
            .register(
                Tool::new(
                    "write_file",
                    "写入文件",
                    ToolCategory::FileSystem,
                    RiskLevel::Medium,
                )
                .with_parallelizable(false),
            )
            .unwrap();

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

    // ── infer_dependencies 测试 ──

    #[test]
    fn test_infer_dependencies_write_after_read() {
        let tool_calls = vec![
            (
                "read_file".to_string(),
                serde_json::json!({"file_path": "test.txt"}),
            ),
            (
                "edit_file".to_string(),
                serde_json::json!({"file_path": "test.txt", "old_str": "a", "new_str": "b"}),
            ),
        ];
        let layers = infer_dependencies(&tool_calls);
        assert_eq!(layers.len(), 2); // 分两层
        assert_eq!(layers[0], vec![0]); // 第一层是 read_file
        assert_eq!(layers[1], vec![1]); // 第二层是 edit_file
    }

    #[test]
    fn test_infer_dependencies_independent_files() {
        let tool_calls = vec![
            (
                "read_file".to_string(),
                serde_json::json!({"file_path": "a.txt"}),
            ),
            (
                "read_file".to_string(),
                serde_json::json!({"file_path": "b.txt"}),
            ),
        ];
        let layers = infer_dependencies(&tool_calls);
        assert_eq!(layers.len(), 1); // 同一层
        assert_eq!(layers[0].len(), 2);
    }

    #[test]
    fn test_infer_dependencies_run_command_is_barrier_for_reads() {
        let tool_calls = vec![
            (
                "run_command".to_string(),
                serde_json::json!({"command": "python gen.py > w1_detail.txt"}),
            ),
            (
                "read_file".to_string(),
                serde_json::json!({"file_path": "w1_detail.txt"}),
            ),
        ];
        let layers = infer_dependencies(&tool_calls);
        assert_eq!(
            layers.len(),
            2,
            "read_file 必须排到 run_command 生成文件之后"
        );
        assert_eq!(layers[0], vec![0]);
        assert_eq!(layers[1], vec![1]);
    }

    #[test]
    fn test_infer_dependencies_run_command_waits_for_edits() {
        let tool_calls = vec![
            (
                "edit_file".to_string(),
                serde_json::json!({"file_path": "a.rs", "old_str": "a", "new_str": "b"}),
            ),
            (
                "edit_file".to_string(),
                serde_json::json!({"file_path": "a.rs", "old_str": "c", "new_str": "d"}),
            ),
            (
                "run_command".to_string(),
                serde_json::json!({"command": "cargo fmt --all && cargo test"}),
            ),
        ];
        let layers = infer_dependencies(&tool_calls);
        assert_eq!(
            layers,
            vec![vec![0], vec![1], vec![2]],
            "cargo fmt 等命令不得插到同文件串行编辑之间并发执行"
        );
    }
}
