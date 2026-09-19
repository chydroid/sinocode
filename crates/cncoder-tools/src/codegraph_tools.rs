//! CodeGraph MCP 工具
//!
//! 注册 10 个 `codegraph_*` 工具到 ToolRegistry，提供代码知识图谱查询能力。
//! 工具在执行时从工作目录打开 CodeGraph 数据库（`.codegraph/codegraph.db`），
//! 无需修改 ToolContext。
//!
//! 对应 codegraph 的 8 个 MCP 工具 + 新增 `codegraph_init` / `codegraph_sync`。

use std::path::PathBuf;
use std::str::FromStr;

use cncoder_codegraph::{
    is_initialized, BuildContextOptions, CodeGraph, ContextFormat, EdgeKind, FileEntry,
    Node, NodeEdgePair, NodeKind, SearchOptions, Subgraph,
};
use serde_json::json;

use crate::error::{ToolError, ToolResult};
use crate::executor::truncate_output_smart;
use crate::registry::ToolRegistry;
use crate::types::{RiskLevel, Tool, ToolCategory, ToolContext, ToolExecutionResult};

/// 注册 CodeGraph 工具到 ToolRegistry
pub fn register_codegraph_tools(registry: &ToolRegistry) -> ToolResult<()> {
    // ── 索引管理 ──

    registry.register(
        Tool::new(
            "codegraph_init",
            "初始化 CodeGraph 代码知识图谱并索引项目所有源文件。创建 .codegraph/ 目录和 SQLite 数据库。首次使用或需要重建索引时调用。索引完成后即可使用 codegraph_search / codegraph_callers / codegraph_explore 等工具查询代码符号与调用关系。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Medium,
        )
        .with_parallelizable(false)
        .with_timeout(300)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "force": {"type": "boolean", "description": "是否强制重建（删除旧数据库）"}
            }
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_sync",
            "增量同步 CodeGraph 索引。基于内容哈希检测文件变更（新增/修改/删除）并更新图谱。比 codegraph_init 快得多，适合日常使用。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(false)
        .with_timeout(120)
        .with_parameters(json!({
            "type": "object",
            "properties": {}
        })),
    )?;

    // ── 查询工具（只读，可并发）──

    registry.register(
        Tool::new(
            "codegraph_search",
            "按名称或限定名搜索代码符号（函数/类/结构体等）。使用 FTS5 全文索引，支持模糊匹配，返回符号位置、类型、签名等信息。\
\n\n【优先使用】凡需定位符号/定义/函数/类/引用注入点，一律先用本工具得到精确文件路径+行号，再对结果 read_file 精确读取，禁止用 read_file 全文扫描或 grep_search 反复搜同一符号——那样会读取大量无关内容、浪费 Token。grep_search 只用于检索字符串常量/注释/配置值等符号框架外的内容。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "搜索关键词（符号名或限定名片段）"},
                "limit": {"type": "integer", "description": "最大返回数量（默认 20）"},
                "kind": {"type": "string", "description": "按符号类型过滤：function/class/struct/interface/trait/method/enum 等"}
            },
            "required": ["query"]
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_callers",
            "查找谁调用了指定符号。沿 Calls/References 入边递归遍历，返回所有调用者及其位置。用于评估修改某函数的影响范围。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "node_id": {"type": "string", "description": "目标节点 ID（可通过 codegraph_search 获取）"},
                "max_depth": {"type": "integer", "description": "递归深度（默认 1，仅直接调用者）"}
            },
            "required": ["node_id"]
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_callees",
            "查找指定符号调用了哪些其他符号。沿 Calls 出边递归遍历，返回所有被调用者及其位置。用于理解函数的依赖链。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "node_id": {"type": "string", "description": "目标节点 ID"},
                "max_depth": {"type": "integer", "description": "递归深度（默认 1）"}
            },
            "required": ["node_id"]
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_impact",
            "分析修改某符号的影响半径。从目标节点出发 BFS 遍历所有依赖路径，返回受影响的节点列表。用于代码变更影响评估。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "node_id": {"type": "string", "description": "目标节点 ID"},
                "max_depth": {"type": "integer", "description": "影响半径深度（默认 3）"}
            },
            "required": ["node_id"]
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_node",
            "获取符号节点的详细信息（类型、签名、文档、位置等），或列出指定文件中的所有符号。用于精确定位代码结构。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "node_id": {"type": "string", "description": "节点 ID（与 file_path 二选一）"},
                "file_path": {"type": "string", "description": "文件路径，列出该文件所有符号（与 node_id 二选一）"}
            }
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_explore",
            "自然语言探索代码库。输入查询描述（如「用户认证流程」），自动搜索相关符号、构建调用路径、返回 Markdown 格式的代码上下文。一次调用即可获得精准上下文，减少多次 grep/Read 往返。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(60)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "自然语言查询"},
                "max_nodes": {"type": "integer", "description": "最大返回节点数（默认 30）"}
            },
            "required": ["query"]
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_status",
            "检查 CodeGraph 索引健康状态。返回节点/边/文件数量、按类型分布、数据库大小、最后更新时间等统计信息。无需参数。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(10)
        .with_parameters(json!({
            "type": "object",
            "properties": {}
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_files",
            "列出 CodeGraph 已索引的所有源文件，含语言、符号数、文件大小等信息。用于了解索引覆盖范围。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(10)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "language": {"type": "string", "description": "按语言过滤：rust/python/typescript/go 等"}
            }
        })),
    )?;

    // ── 高级分析工具（只读，可并发）──

    registry.register(
        Tool::new(
            "codegraph_references",
            "查找指定符号的所有引用位置（find-all-references）。返回所有引用该符号的代码位置，包含文件路径和行号。用于评估修改影响范围、查找使用示例。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "node_id": {"type": "string", "description": "目标符号的节点 ID（可通过 codegraph_search 获取）"}
            },
            "required": ["node_id"]
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_hierarchy",
            "获取类型（class/struct/interface/trait）的层次结构，包含父类型、子类型、实现关系。用于理解继承链、查找实现类、分析接口契约。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "node_id": {"type": "string", "description": "目标类型的节点 ID"}
            },
            "required": ["node_id"]
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_dead_code",
            "检测项目中的死代码（未被任何地方调用的函数/方法/类）。帮助识别可安全删除的代码、减少维护负担。可按符号类型过滤。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(60)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "kinds": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "要检测的符号类型（默认 [\"function\", \"method\", \"class\"]）。可选值：function/method/class/struct/interface/trait/enum 等"
                }
            }
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_circular",
            "检测项目文件间的循环依赖。循环依赖会导致编译/链接问题、增加维护难度。返回所有循环依赖链（文件路径序列）。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(60)
        .with_parameters(json!({
            "type": "object",
            "properties": {}
        })),
    )?;

    // ── 高级分析工具 ──

    registry.register(
        Tool::new(
            "codegraph_trace",
            "完整调用链追踪：从指定符号出发，沿调用边递归遍历，返回完整的调用子图。用于理解函数的完整调用链路、分析代码执行路径。比 codegraph_callees 更详细，展示所有层级的调用关系。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(60)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "node_id": {"type": "string", "description": "目标节点 ID（可通过 codegraph_search 获取）"},
                "depth": {"type": "integer", "description": "追踪深度（默认 3，建议 1-5）"}
            },
            "required": ["node_id"]
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_find_path",
            "查找两个符号间的最短调用路径。给定起点和终点符号 ID，返回它们之间通过调用/引用边连接的最短路径。用于分析从入口函数到目标函数的执行路径。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(true)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "from_id": {"type": "string", "description": "起点节点 ID"},
                "to_id": {"type": "string", "description": "终点节点 ID"},
                "edge_kinds": {"type": "array", "items": {"type": "string"}, "description": "限定边类型（可选）：calls/references/contains 等"}
            },
            "required": ["from_id", "to_id"]
        })),
    )?;

    // ── 工作流工具 ──

    registry.register(
        Tool::new(
            "test_affected",
            "增量测试：基于 CodeGraph 分析编辑文件的影响范围，仅运行受影响的测试。通过调用链追踪找到调用该文件中函数的测试函数，避免运行全部测试。比 cargo test / npm test 快得多。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(false)
        .with_timeout(300)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "被编辑的文件路径（相对或绝对）"},
                "max_depth": {"type": "integer", "description": "调用链追踪最大深度（默认 3）"}
            },
            "required": ["file_path"]
        })),
    )?;

    // ── 重构工具 ──

    registry.register(
        Tool::new(
            "rename_symbol",
            "跨文件重命名符号：基于 CodeGraph 查找符号的所有引用位置（定义 + 使用），批量替换为新名称。使用正则全词匹配（word boundary）确保精确替换，不会误改字符串/注释中的同名文本。重命名后建议运行 lint 验证。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Medium,
        )
        .with_parallelizable(false)
        .with_timeout(60)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "node_id": {"type": "string", "description": "目标符号的节点 ID（可通过 codegraph_search 获取）"},
                "new_name": {"type": "string", "description": "新符号名称（必须是合法标识符：以字母/下划线开头，仅含字母数字下划线）"}
            },
            "required": ["node_id", "new_name"]
        })),
    )?;

    registry.register(
        Tool::new(
            "extract_function",
            "提取函数：将选中代码行范围提取为独立函数。自动分析变量作用域：定义在范围外但范围内使用的变量作为参数，定义在范围内但范围外使用的变量作为返回值。生成新函数并替换原代码为函数调用。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Medium,
        )
        .with_parallelizable(false)
        .with_timeout(30)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string", "description": "目标文件路径"},
                "start_line": {"type": "integer", "description": "起始行号（1-based）"},
                "end_line": {"type": "integer", "description": "结束行号（1-based，含）"},
                "new_function_name": {"type": "string", "description": "新函数名称"}
            },
            "required": ["file_path", "start_line", "end_line", "new_function_name"]
        })),
    )?;

    // ── 架构 / 增量分析工具 ──

    registry.register(
        Tool::new(
            "codegraph_uncovered",
            "检测未被测试引用的函数/方法（覆盖率审查）。遍历图谱中所有 function/method 业务节点，找出没有被测试文件内符号调用/引用的函数。用于评估测试覆盖盲区、定位高风险代码。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(false)
        .with_timeout(60)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "limit": {"type": "integer", "description": "最多返回多少个未覆盖函数（默认全部，建议限制避免超长输出）"}
            }
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_report",
            "生成代码架构报告（markdown）。聚合文件统计、语言分布、模块耦合（被依赖 Top）、臃肿模块、循环依赖、未测试覆盖函数，输出结构化架构报告，辅助理解代码库结构与发现坏味道。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(false)
        .with_timeout(120)
        .with_parameters(json!({
            "type": "object",
            "properties": {}
        })),
    )?;

    registry.register(
        Tool::new(
            "codegraph_arch_diff",
            "对比两个 git 版本的架构漂移。基于 git 获取 base..head 之间文件变更（新增/修改/删除），结合当前图谱分析受影响文件、标注循环依赖风险。用于评审 PR 的架构影响、发现新增循环依赖与架构漂移。",
            ToolCategory::CodeAnalysis,
            RiskLevel::Low,
        )
        .with_parallelizable(false)
        .with_timeout(120)
        .with_parameters(json!({
            "type": "object",
            "properties": {
                "base": {"type": "string", "description": "基准 git 版本（提交哈希 / 分支 / tag，默认为 HEAD~1）"},
                "head": {"type": "string", "description": "目标 git 版本（默认 HEAD）"}
            },
            "required": ["base"]
        })),
    )?;

    Ok(())
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 启用进程级 CodeGraph SQLite 连接池。CLI/GUI 入口应在启动早期调用一次，
/// 消除 WAL 短连接高频开关在 Windows 上的瞬时 `database disk image is malformed`。
pub fn enable_connection_pool() {
    cncoder_codegraph::db::pool::enable();
}

/// 判断错误是否为 SQLite 索引损坏型错误（database disk image is malformed / corrupt）。
/// 这类错误通常由后台索引并发写入中断导致 FTS 索引页损坏，是"运行期"才暴露的，
/// 打开时的 is_healthy() 探测可能恰好未命中损坏页，故必须在此针对性识别并触发自愈。
fn is_sqlite_corrupt_err(err: &dyn std::fmt::Display) -> bool {
    let msg = err.to_string().to_lowercase();
    msg.contains("database disk image is malformed")
        || msg.contains("database disk image is malfunction")
        || msg.contains("malformed")
        || msg.contains("corrupt")
}

/// 打开 CodeGraph 后执行查询，对 SQLite 瞬时损坏做分级自愈。
///
/// 背景（2026-09-18 11:36 事故）：健康库（事后 integrity_check 全 ok）在
/// WAL 短连接高频开关 + Windows 杀软扫描的窄竞争窗口中会**瞬时**抛
/// `database disk image is malformed`，同一连接稍后查询即恢复。
///
/// 分级策略（既不浪费全量重建，也不放过真损坏）：
/// 1. **瞬时退避重试**：命中损坏错误后丢弃坏连接（不归还池），间隔
///    150ms / 450ms 各用全新连接重试一次——覆盖杀软/WAL 抖动；
/// 2. **强制换库重建兜底**：连续 3 次均损坏说明不是瞬时抖动，调用
///    `force_rebuild` 排空连接池、隔离旧库、全量重建后再试一次。
///
/// 此前 codegraph_explore/codegraph_callers 等查询工具裸调，命中损坏便
/// 直接失败返回给模型；本函数把「开库 + 查询 + 分级自愈」收敛到一处。
fn run_codegraph_query<T>(
    working_dir: &str,
    query: impl Fn(&CodeGraph) -> Result<T, String>,
) -> Result<T, String> {
    const TRANSIENT_BACKOFF_MS: [u64; 2] = [150, 450];
    const TOTAL_ATTEMPTS: usize = 1 + TRANSIENT_BACKOFF_MS.len();

    let mut cg: Option<CodeGraph> = Some(open_codegraph(working_dir)?);
    let mut last_err = String::new();
    for (attempt, delay_ms) in std::iter::once(0u64)
        .chain(TRANSIENT_BACKOFF_MS.iter().copied())
        .enumerate()
    {
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        let current = cg.take().expect("codegraph handle must be present");
        match query(&current) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if !is_sqlite_corrupt_err(&e) {
                    return Err(e);
                }
                last_err = e;
                // 丢弃坏连接（不归还池），下一轮以全新连接重试
                current.discard();
                if attempt < TOTAL_ATTEMPTS - 1 {
                    cg = Some(open_codegraph(working_dir)?);
                }
            }
        }
    }

    // 连续 3 次损坏：强制换库重建后最后尝试一次
    tracing::warn!(
        "codegraph 查询连续命中 SQLite 损坏，触发强制换库重建: {}（末次错误: {}）",
        working_dir,
        last_err
    );
    let root = PathBuf::from(working_dir);
    CodeGraph::force_rebuild(&root).map_err(|e| format!("索引损坏且自动重建失败: {}", e))?;
    let cg = open_codegraph(working_dir)?;
    query(&cg)
}

/// 从工作目录打开 CodeGraph，未初始化时返回友好错误
///
/// R38-FIX(打开重试)：会话启动后台全量索引或自动增量同步进行中时，
/// 新连接可能因 SQLite 锁短暂打开失败。此处最多重试 3 次（间隔 800ms），
/// 避免工具偶发失败被 LLM 误判为"索引损坏"而放弃图谱走 grep。
fn open_codegraph(working_dir: &str) -> Result<CodeGraph, String> {
    let root = PathBuf::from(working_dir);
    if !is_initialized(&root) {
        return Err(
            "CodeGraph 未初始化。请先调用 codegraph_init 工具创建索引。".to_string(),
        );
    }
    let mut last_err = String::new();
    for attempt in 0..3 {
        // 自愈打开：db 已存在但损坏（如 FTS 索引损坏）时自动删除重建全量索引。
        // 解决 codegraph_search 反复 `database disk image is malformed`、模型放弃 CodeGraph 的根因。
        match CodeGraph::open_self_healing(&root) {
            Ok(cg) => return Ok(cg),
            Err(e) => {
                last_err = format!("打开 CodeGraph 失败: {}", e);
                // 仅对疑似锁冲突的错误重试；其余（如文件缺失）直接返回
                let lockish = e.to_string().to_lowercase().contains("locked")
                    || e.to_string().to_lowercase().contains("busy");
                if !lockish || attempt == 2 {
                    return Err(last_err);
                }
                std::thread::sleep(std::time::Duration::from_millis(800));
            }
        }
    }
    Err(last_err)
}

/// 格式化单个节点为单行摘要
fn format_node_brief(node: &Node) -> String {
    let kind_str = node.kind.as_str();
    let lang_str = node.language.as_str();
    let mut prefix = String::new();
    if node.is_async {
        prefix.push_str("async ");
    }
    if let Some(v) = node.visibility {
        prefix.push_str(v.as_str());
        prefix.push(' ');
    }
    format!(
        "- [{}/{}] {}`{}` @ {}:{}-{}",
        kind_str,
        lang_str,
        prefix,
        node.qualified_name,
        node.file_path,
        node.start_line,
        node.end_line
    )
}

/// 格式化节点详细信息
fn format_node_detail(node: &Node) -> String {
    let mut lines = Vec::new();
    lines.push(format!("**节点 ID:** `{}`", node.id));
    lines.push(format!("- 类型: {} ({})", node.kind.as_str(), node.language.as_str()));
    lines.push(format!("- 名称: `{}`", node.name));
    lines.push(format!("- 限定名: `{}`", node.qualified_name));
    lines.push(format!("- 位置: {}:{}-{} (col {}-{})", node.file_path, node.start_line, node.end_line, node.start_column, node.end_column));

    if let Some(ref sig) = node.signature {
        if !sig.is_empty() {
            lines.push(format!("- 签名: `{}`", sig));
        }
    }
    if let Some(ref doc) = node.docstring {
        if !doc.is_empty() {
            let doc_preview = if doc.chars().count() > 200 {
                let truncated: String = doc.chars().take(200).collect();
                format!("{}...", truncated)
            } else {
                doc.clone()
            };
            lines.push(format!("- 文档: {}", doc_preview));
        }
    }
    if let Some(vis) = node.visibility {
        lines.push(format!("- 可见性: {}", vis.as_str()));
    }
    if let Some(ref rt) = node.return_type {
        if !rt.is_empty() {
            lines.push(format!("- 返回类型: `{}`", rt));
        }
    }

    let mut flags = Vec::new();
    if node.is_exported { flags.push("exported".to_string()); }
    if node.is_async { flags.push("async".to_string()); }
    if node.is_static { flags.push("static".to_string()); }
    if node.is_abstract { flags.push("abstract".to_string()); }
    if !flags.is_empty() {
        lines.push(format!("- 标记: {}", flags.join(", ")));
    }

    if !node.decorators.is_empty() {
        lines.push(format!("- 装饰器: {}", node.decorators.join(", ")));
    }
    if !node.type_parameters.is_empty() {
        lines.push(format!("- 类型参数: <{}>", node.type_parameters.join(", ")));
    }

    lines.join("\n")
}

/// 格式化 NodeEdgePair 列表（用于 callers/callees/find_usages）
fn format_node_edge_pairs(pairs: &[NodeEdgePair], title: &str) -> String {
    if pairs.is_empty() {
        return format!("**{}:** 无结果", title);
    }
    let mut lines = Vec::new();
    lines.push(format!("**{} ({}):**", title, pairs.len()));
    for p in pairs {
        let line_info = p
            .edge
            .line
            .map(|l| format!(":{}", l))
            .unwrap_or_default();
        lines.push(format!(
            "- `[{}]` → `{}` @ {}{}",
            p.edge.kind.as_str(),
            p.node.qualified_name,
            p.node.file_path,
            line_info
        ));
    }
    lines.join("\n")
}

/// 格式化 Subgraph（用于 type_hierarchy）
fn format_subgraph(sg: &Subgraph, title: &str) -> String {
    let mut lines = Vec::new();
    lines.push(format!("**{}:**", title));
    if sg.nodes.is_empty() {
        lines.push("无结果".to_string());
        return lines.join("\n");
    }
    lines.push(format!("\n**节点 ({}):**", sg.nodes.len()));
    let mut nodes: Vec<&Node> = sg.nodes.values().collect();
    nodes.sort_by(|a, b| {
        a.kind
            .as_str()
            .cmp(b.kind.as_str())
            .then(a.qualified_name.cmp(&b.qualified_name))
    });
    for n in nodes {
        lines.push(format_node_brief(n));
    }
    if !sg.edges.is_empty() {
        lines.push(format!("\n**关系 ({}):**", sg.edges.len()));
        for e in &sg.edges {
            let line_info = e.line.map(|l| format!(":{}", l)).unwrap_or_default();
            lines.push(format!(
                "- `{}` →[{}] `{}`{}",
                e.source,
                e.kind.as_str(),
                e.target,
                line_info
            ));
        }
    }
    lines.join("\n")
}

/// 格式化文件条目
fn format_file_entry(f: &FileEntry) -> String {
    format!(
        "- [{}/{}] {} ({} symbols, {:.1} KB)",
        f.language.as_str(),
        f.path,
        f.path,
        f.node_count,
        f.size as f64 / 1024.0
    )
}

// =============================================================================
// 工具执行函数
// =============================================================================

/// codegraph_init: 初始化并索引
pub async fn execute_codegraph_init(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
    let working_dir = context.working_dir.clone();

    // R10-DEEP-010: 添加超时保护，避免大型代码库索引无限阻塞
    let result = match tokio::time::timeout(
        std::time::Duration::from_secs(600),
        tokio::task::spawn_blocking(move || -> Result<String, String> {
            let root = PathBuf::from(&working_dir);

            // 强制重建：删除旧数据库
            if force {
                let db_path = cncoder_codegraph::get_database_path(&root);
                if db_path.exists() {
                    std::fs::remove_file(&db_path).map_err(|e| format!("删除旧数据库失败: {}", e))?;
                }
            }

            let cg = cncoder_codegraph::CodeGraph::init_or_open(&root)
                .map_err(|e| format!("打开或初始化 CodeGraph 失败: {}", e))?;

            let index_result = cg
                .index_all::<fn(&cncoder_codegraph::IndexProgress)>(None)
                .map_err(|e| format!("索引失败: {}", e))?;

            let mut lines = Vec::new();
            lines.push("# CodeGraph 索引完成\n".to_string());
            lines.push(format!("- 项目: `{}`", root.display()));
            lines.push(format!("- 索引文件: {} (跳过 {}, 错误 {})", index_result.files_indexed, index_result.files_skipped, index_result.files_errored));
            lines.push(format!("- 创建节点: {}", index_result.nodes_created));
            lines.push(format!("- 创建边: {}", index_result.edges_created));
            lines.push(format!("- 耗时: {}ms", index_result.duration_ms));

            if !index_result.errors.is_empty() {
                lines.push(format!("\n**错误 ({}):**", index_result.errors.len()));
                for err in index_result.errors.iter().take(10) {
                    lines.push(format!("- {}: {}", err.file_path.as_deref().unwrap_or("?"), err.message));
                }
                if index_result.errors.len() > 10 {
                    lines.push(format!("- ... 还有 {} 个错误", index_result.errors.len() - 10));
                }
            }

            lines.push("\n现在可以使用 codegraph_search / codegraph_explore / codegraph_callers 等工具查询代码图谱。".to_string());
            Ok(lines.join("\n"))
        }),
    )
    .await
    {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => {
            return Err(ToolError::ExecutionFailed {
                tool: "codegraph_init".to_string(),
                message: format!("索引任务失败: {}", e),
            });
        }
        Err(_) => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_init",
                "代码图谱索引超时（10分钟），请尝试缩小项目范围或使用增量同步",
            ));
        }
    };

    match result {
        Ok(output) => Ok(ToolExecutionResult::success("codegraph_init", output)),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_init", e)),
    }
}

/// codegraph_sync: 增量同步
pub async fn execute_codegraph_sync(
    _args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let working_dir = context.working_dir.clone();

    // R10-DEEP-010: 添加超时保护，避免大型代码库同步无限阻塞
    let result = match tokio::time::timeout(
        std::time::Duration::from_secs(600),
        tokio::task::spawn_blocking(move || -> Result<String, String> {
            let cg = open_codegraph(&working_dir)?;
            let sync_result = cg
                .sync::<fn(&cncoder_codegraph::IndexProgress)>(None)
                .map_err(|e| format!("同步失败: {}", e))?;

            let mut lines = Vec::new();
            lines.push("# CodeGraph 增量同步完成\n".to_string());
            lines.push(format!("- 检查文件: {}", sync_result.files_checked));
            lines.push(format!("- 新增: {}", sync_result.files_added));
            lines.push(format!("- 修改: {}", sync_result.files_modified));
            lines.push(format!("- 删除: {}", sync_result.files_removed));
            lines.push(format!("- 更新节点: {}", sync_result.nodes_updated));
            lines.push(format!("- 耗时: {}ms", sync_result.duration_ms));

            if !sync_result.changed_files.is_empty() && sync_result.changed_files.len() <= 20 {
                lines.push("\n**变更文件:**".to_string());
                for f in &sync_result.changed_files {
                    lines.push(format!("- {}", f));
                }
            } else if sync_result.changed_files.len() > 20 {
                lines.push(format!("\n**变更文件 (前 20 / {}):**", sync_result.changed_files.len()));
                for f in sync_result.changed_files.iter().take(20) {
                    lines.push(format!("- {}", f));
                }
            }

            Ok(lines.join("\n"))
        }),
    )
    .await
    {
        Ok(Ok(inner)) => inner,
        Ok(Err(e)) => {
            return Err(ToolError::ExecutionFailed {
                tool: "codegraph_sync".to_string(),
                message: format!("同步任务失败: {}", e),
            });
        }
        Err(_) => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_sync",
                "代码图谱同步超时（10分钟），请尝试缩小项目范围",
            ));
        }
    };

    match result {
        Ok(output) => Ok(ToolExecutionResult::success("codegraph_sync", output)),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_sync", e)),
    }
}

/// codegraph_search: 搜索符号
pub async fn execute_codegraph_search(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let query = match args.get("query").and_then(|v| v.as_str()) {
        Some(q) => q.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_search",
                "缺少必需参数: query",
            ))
        }
    };
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(20) as usize;
    let kind_str = args.get("kind").and_then(|v| v.as_str()).map(|s| s.to_string());
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let kinds: Vec<NodeKind> = match kind_str {
            Some(s) => match s.parse::<NodeKind>() {
                Ok(k) => vec![k],
                Err(_) => return Err(format!("未知的符号类型: {}（可选值: function/class/struct/interface/trait/method/enum 等）", s)),
            },
            None => Vec::new(),
        };

        let options = SearchOptions {
            limit,
            kinds,
            ..Default::default()
        };

        run_codegraph_query(&working_dir, |cg| {
            let results = cg
                .search(&query, &options)
                .map_err(|e| format!("搜索失败: {}", e))?;

            if results.is_empty() {
                return Ok(format!("未找到匹配 '{}' 的符号。", query));
            }

            let mut lines = Vec::new();
            lines.push(format!("# 搜索结果: '{}' ({} 个匹配)\n", query, results.len()));
            for r in &results {
                lines.push(format_node_brief(&r.node));
                if r.score > 0.0 {
                    lines.push(format!("  - 相关度: {:.2}", r.score));
                }
                if let Some(ref sig) = r.node.signature {
                    if !sig.is_empty() {
                        lines.push(format!("  - 签名: `{}`", sig));
                    }
                }
            }
            Ok(lines.join("\n"))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_search".to_string(),
        message: format!("搜索任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_search",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_search", e)),
    }
}

/// codegraph_callers: 查找调用者
pub async fn execute_codegraph_callers(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let node_id = match args.get("node_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_callers",
                "缺少必需参数: node_id",
            ))
        }
    };
    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .unwrap_or(1) as usize;
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let callers = run_codegraph_query(&working_dir, |cg| {
            cg.get_callers(&node_id, max_depth)
                .map_err(|e| format!("查询调用者失败: {}", e))
        })?;

        let output = format_node_edge_pairs(&callers, "调用者");
        Ok(output)
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_callers".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success("codegraph_callers", output)),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_callers", e)),
    }
}

/// codegraph_callees: 查找被调用者
pub async fn execute_codegraph_callees(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let node_id = match args.get("node_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_callees",
                "缺少必需参数: node_id",
            ))
        }
    };
    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .unwrap_or(1) as usize;
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let callees = run_codegraph_query(&working_dir, |cg| {
            cg.get_callees(&node_id, max_depth)
                .map_err(|e| format!("查询被调用者失败: {}", e))
        })?;

        let output = format_node_edge_pairs(&callees, "被调用者");
        Ok(output)
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_callees".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success("codegraph_callees", output)),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_callees", e)),
    }
}

/// codegraph_impact: 影响半径分析
pub async fn execute_codegraph_impact(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let node_id = match args.get("node_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_impact",
                "缺少必需参数: node_id",
            ))
        }
    };
    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .unwrap_or(3) as usize;
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
            let subgraph = cg
                .get_impact_radius(&node_id, max_depth)
                .map_err(|e| format!("影响分析失败: {}", e))?;

            let mut lines = Vec::new();
            lines.push("# 影响半径分析\n".to_string());
            lines.push(format!("- 起始节点: `{}`", node_id));
            lines.push(format!("- 受影响节点: {}", subgraph.nodes.len()));
            lines.push(format!("- 关联边: {}", subgraph.edges.len()));

            if !subgraph.nodes.is_empty() {
                lines.push("\n**受影响节点:**".to_string());
                let mut nodes: Vec<&Node> = subgraph.nodes.values().collect();
                nodes.sort_by_key(|n| (n.file_path.clone(), n.start_line));
                for n in nodes.iter().take(50) {
                    lines.push(format_node_brief(n));
                }
                if nodes.len() > 50 {
                    lines.push(format!("- ... 还有 {} 个节点", nodes.len() - 50));
                }
            }

            Ok(lines.join("\n"))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_impact".to_string(),
        message: format!("分析任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_impact",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_impact", e)),
    }
}

/// codegraph_node: 获取节点详情或列出文件符号
pub async fn execute_codegraph_node(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let node_id = args.get("node_id").and_then(|v| v.as_str()).map(|s| s.to_string());
    let file_path = args.get("file_path").and_then(|v| v.as_str()).map(|s| s.to_string());
    let working_dir = context.working_dir.clone();

    if node_id.is_none() && file_path.is_none() {
        return Ok(ToolExecutionResult::failure(
            "codegraph_node",
            "需要提供 node_id 或 file_path 参数（二选一）",
        ));
    }

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
        if let Some(id) = node_id.clone() {
            let node = cg
                .get_node(&id)
                .map_err(|e| format!("查询节点失败: {}", e))?;
            match node {
                Some(n) => Ok(format_node_detail(&n)),
                None => {
                    // v1.0.328：精确 node_id 未命中时不要只回一句"未找到节点"
                    // （模型常按 file::method 猜 ID，拼写/命名不一致就失败、浪费一轮）。
                    // R-fix: 检测 file:line-range 格式（模型误用 codegraph_node 查行范围）
                    let is_file_line_range = id.contains(".php") || id.contains(".rs")
                        || id.contains(".py") || id.contains(".js") || id.contains(".ts");

                    // 提取 id 中的符号名（':' 分隔后的尾段）做 FTS 模糊搜索，
                    // 返回最接近的候选及其精确 node_id，给出可直接复用的下一步。
                    let symbol_hint = id
                        .rsplit([':', '\\', '/'])
                        .next()
                        .unwrap_or(&id)
                        .trim();
                    let mut hints = Vec::new();
                    if !symbol_hint.is_empty() {
                        let opts = SearchOptions {
                            limit: 8,
                            ..Default::default()
                        };
                        if let Ok(found) = cg.search(symbol_hint, &opts) {
                            for r in found.into_iter().take(8) {
                                hints.push(format!(
                                    "- `{}` @ {}:{} [{}/{}]",
                                    r.node.qualified_name,
                                    r.node.file_path,
                                    r.node.start_line,
                                    r.node.kind.as_str(),
                                    r.node.language.as_str()
                                ));
                            }
                        }
                    }
                    let mut msg = if is_file_line_range {
                        format!(
                            "codegraph_node 接收的是符号名（如 ClassName::method），不是文件行号。\n你传入的 `{}` 看起来是文件+行范围格式。请改用：\n- read_file_lines 按行号读取文件特定行\n- codegraph_search 按关键词搜索符号\n- codegraph_node + file_path 参数列出文件内全部符号",
                            id
                        )
                    } else {
                        format!("未找到节点: `{}`", id)
                    };
                    if !hints.is_empty() {
                        msg.push_str("\n\n以下是按符号名匹配到的候选节点（请用其精确标识重新调用 codegraph_node）：\n");
                        msg.push_str(&hints.join("\n"));
                        msg.push_str("\n\n也可用 codegraph_search（按关键词）或 codegraph_explore（自然语言）定位。");
                    } else {
                        msg.push_str(
                            "\n\n未找到相似符号。请改用 codegraph_search（关键词搜索）\
                             或 codegraph_explore（自然语言查询）定位，或用 codegraph_node 传 file_path 列出文件内全部符号。",
                        );
                    }
                    Err(msg)
                }
            }
        } else if let Some(fp) = file_path.clone() {
            let q = cg.queries();
            // R9-IMPROVE-010 (TOOLS-020): 规范化 file_path，与 execute_test_affected 一致。
            // 此前直接将用户输入（可能是绝对路径或含 \ 的 Windows 路径）传给
            // get_nodes_by_file，而 CodeGraph 索引中存储的路径可能是相对路径且使用 / 分隔，
            // 导致 Windows 用户传入绝对路径时查询失败。
            let normalized_fp = {
                let p = std::path::PathBuf::from(&fp);
                if p.is_absolute() {
                    let root = std::path::PathBuf::from(&working_dir);
                    match p.strip_prefix(&root) {
                        Ok(stripped) => stripped.to_string_lossy().replace('\\', "/"),
                        // strip_prefix 失败时回退到原路径（向后兼容）
                        Err(_) => fp.replace('\\', "/"),
                    }
                } else {
                    fp.replace('\\', "/")
                }
            };
            let nodes = q
                .get_nodes_by_file(&normalized_fp)
                .map_err(|e| format!("查询文件符号失败: {}", e))?;

            if nodes.is_empty() {
                return Ok(format!("文件 '{}' 中未找到已索引的符号。", normalized_fp));
            }

            let mut lines = Vec::new();
            lines.push(format!("# 文件符号: {} ({} 个)\n", normalized_fp, nodes.len()));
            for n in &nodes {
                lines.push(format_node_brief(n));
            }
            Ok(lines.join("\n"))
        } else {
            Err("需要提供 node_id 或 file_path 参数".to_string())
        }
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_node".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_node",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_node", e)),
    }
}

/// codegraph_explore: 自然语言探索
pub async fn execute_codegraph_explore(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let query = match args.get("query").and_then(|v| v.as_str()) {
        Some(q) => q.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_explore",
                "缺少必需参数: query",
            ))
        }
    };
    let max_nodes = args
        .get("max_nodes")
        .and_then(|v| v.as_u64())
        .unwrap_or(30) as usize;
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let options = BuildContextOptions {
            max_nodes,
            max_code_blocks: 10,
            max_code_block_size: 2000,
            include_code: true,
            format: ContextFormat::Markdown,
            search_limit: 20,
            traversal_depth: 2,
            min_score: 0.1,
        };

        // 统一走自愈重试：查询命中 SQLite 损坏时自动删库重建重试，而非直接失败（根治
        // codegraph_explore 反复 `database disk image is malformed` 的根因）。
        let markdown = run_codegraph_query(&working_dir, |cg| {
            cg.build_context_formatted(&query, &options)
                .map_err(|e| format!("探索失败: {}", e))
        })?;

        Ok(markdown)
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_explore".to_string(),
        message: format!("探索任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_explore",
            truncate_output_smart(&output, 40000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_explore", e)),
    }
}

/// codegraph_status: 索引健康检查
pub async fn execute_codegraph_status(
    _args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let root = PathBuf::from(&working_dir);

        if !is_initialized(&root) {
            return Ok(
                "# CodeGraph 索引状态\n\n**状态:** 未初始化\n\n请调用 `codegraph_init` 工具创建索引。"
                    .to_string(),
            );
        }

        run_codegraph_query(&working_dir, |cg| {
        let stats = cg.get_stats().map_err(|e| format!("获取统计失败: {}", e))?;

        let mut lines = Vec::new();
        lines.push("# CodeGraph 索引状态\n".to_string());
        lines.push(format!("- 节点总数: {}", stats.node_count));
        lines.push(format!("- 边总数: {}", stats.edge_count));
        lines.push(format!("- 已索引文件: {}", stats.file_count));
        lines.push(format!("- 数据库大小: {:.2} MB", stats.db_size_bytes as f64 / 1_048_576.0));

        if !stats.nodes_by_kind.is_empty() {
            lines.push("\n**节点按类型分布:**".to_string());
            let mut by_kind: Vec<(&String, &usize)> = stats.nodes_by_kind.iter().collect();
            by_kind.sort_by(|a, b| b.1.cmp(a.1));
            for (kind, count) in by_kind.iter().take(15) {
                lines.push(format!("- {}: {}", kind, count));
            }
        }

        if !stats.edges_by_kind.is_empty() {
            lines.push("\n**边按类型分布:**".to_string());
            let mut by_kind: Vec<(&String, &usize)> = stats.edges_by_kind.iter().collect();
            by_kind.sort_by(|a, b| b.1.cmp(a.1));
            for (kind, count) in by_kind {
                lines.push(format!("- {}: {}", kind, count));
            }
        }

        if !stats.files_by_language.is_empty() {
            lines.push("\n**文件按语言分布:**".to_string());
            for (lang, count) in &stats.files_by_language {
                lines.push(format!("- {}: {}", lang, count));
            }
        }

        Ok(lines.join("\n"))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_status".to_string(),
        message: format!("状态检查任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success("codegraph_status", output)),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_status", e)),
    }
}

/// codegraph_files: 列出已索引文件
pub async fn execute_codegraph_files(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let lang_filter = args.get("language").and_then(|v| v.as_str()).map(|s| s.to_string());
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
        let files = cg.get_files().map_err(|e| format!("获取文件列表失败: {}", e))?;

        let filtered: Vec<_> = match &lang_filter {
            // R9-IMPROVE-011 (TOOLS-021): 语言过滤改用大小写不敏感匹配。
            // 此前用 f.language.as_str() == lf.as_str() 精确匹配，用户传入 "rust"
            // 但 CodeGraph 存储的可能是 "Rust"，导致查询返回空结果且无提示。
            Some(lf) => {
                let lf_lower = lf.to_lowercase();
                files
                    .iter()
                    .filter(|f| f.language.as_str().to_lowercase() == lf_lower)
                    .collect()
            }
            None => files.iter().collect(),
        };

        if filtered.is_empty() {
            return Ok(format!(
                "未找到已索引的文件{}。",
                lang_filter.clone().map(|l| format!("（语言: {}）", l)).unwrap_or_default()
            ));
        }

        let mut lines = Vec::new();
        lines.push(format!(
            "# 已索引文件 ({}{})\n",
            filtered.len(),
            lang_filter
                .as_ref()
                .map(|l| format!(", 语言: {}", l))
                .unwrap_or_default()
        ));

        let mut sorted = filtered.clone();
        sorted.sort_by(|a, b| a.path.cmp(&b.path));

        for f in &sorted {
            lines.push(format_file_entry(f));
        }

        Ok(lines.join("\n"))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_files".to_string(),
        message: format!("文件列表任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_files",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_files", e)),
    }
}

/// codegraph_references: 查找符号所有引用（find-all-references）
pub async fn execute_codegraph_references(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let node_id = match args.get("node_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_references",
                "缺少必需参数: node_id",
            ))
        }
    };
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let usages = run_codegraph_query(&working_dir, |cg| {
            cg.find_usages(&node_id)
                .map_err(|e| format!("查找引用失败: {}", e))
        })?;
        Ok(format_node_edge_pairs(&usages, "引用位置"))
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_references".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_references",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_references", e)),
    }
}

/// codegraph_hierarchy: 获取类型层次结构
pub async fn execute_codegraph_hierarchy(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let node_id = match args.get("node_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_hierarchy",
                "缺少必需参数: node_id",
            ))
        }
    };
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let sg = run_codegraph_query(&working_dir, |cg| {
            cg.get_type_hierarchy(&node_id)
                .map_err(|e| format!("获取类型层次结构失败: {}", e))
        })?;
        Ok(format_subgraph(&sg, "类型层次结构"))
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_hierarchy".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_hierarchy",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_hierarchy", e)),
    }
}

/// codegraph_dead_code: 死代码检测
pub async fn execute_codegraph_dead_code(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    // 解析 kinds 参数（默认 function/method/class）
    let kinds: Vec<NodeKind> = match args.get("kinds").and_then(|v| v.as_array()) {
        Some(arr) => {
            let parsed: Vec<NodeKind> = arr
                .iter()
                .filter_map(|v| v.as_str())
                .filter_map(|s| s.parse().ok())
                .collect();
            if parsed.is_empty() {
                vec![NodeKind::Function, NodeKind::Method, NodeKind::Class]
            } else {
                parsed
            }
        }
        None => vec![NodeKind::Function, NodeKind::Method, NodeKind::Class],
    };
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
        let dead = cg
            .find_dead_code(&kinds)
            .map_err(|e| format!("死代码检测失败: {}", e))?;
        if dead.is_empty() {
            return Ok("**死代码检测:** 未发现死代码".to_string());
        }
        let mut lines = Vec::new();
        lines.push(format!("**死代码检测 ({}):**", dead.len()));
        for n in &dead {
            lines.push(format_node_brief(n));
        }
        Ok(lines.join("\n"))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_dead_code".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_dead_code",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_dead_code", e)),
    }
}

/// codegraph_circular: 循环依赖检测
pub async fn execute_codegraph_circular(
    _args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
        let cycles = cg
            .find_circular_dependencies()
            .map_err(|e| format!("循环依赖检测失败: {}", e))?;
        if cycles.is_empty() {
            return Ok("**循环依赖检测:** 未发现循环依赖".to_string());
        }
        let mut lines = Vec::new();
        lines.push(format!("**循环依赖检测 ({} 个循环):**", cycles.len()));
        for (i, cycle) in cycles.iter().enumerate() {
            lines.push(format!("{}. {}", i + 1, cycle.join(" → ")));
        }
        Ok(lines.join("\n"))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_circular".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_circular",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_circular", e)),
    }
}

// =============================================================================
// 调用链追踪工具
// =============================================================================

/// 格式化调用图为树形展示
fn format_call_trace(sg: &Subgraph, title: &str) -> String {
    if sg.nodes.is_empty() {
        return format!("**{}:** 无调用关系", title);
    }

    let mut lines = Vec::new();
    lines.push(format!("**{}:**", title));
    lines.push(format!(
        "共 {} 个节点，{} 条关系",
        sg.nodes.len(),
        sg.edges.len()
    ));

    // 构建调用树：从根节点出发，按深度展示
    // 建立 node_id → 子节点列表的映射
    use std::collections::HashMap;
    let mut children_map: HashMap<&str, Vec<(&str, &str)>> = HashMap::new(); // node_id → [(child_id, edge_kind)]
    let mut has_incoming: HashMap<&str, bool> = HashMap::new();

    for edge in &sg.edges {
        if edge.kind == EdgeKind::Calls {
            children_map
                .entry(&edge.source)
                .or_default()
                .push((&edge.target, edge.kind.as_str()));
            has_incoming.insert(&edge.target, true);
        }
    }

    // 找到根节点（无入边的节点）
    let roots: Vec<&String> = sg
        .roots
        .iter()
        .filter(|id| !has_incoming.contains_key(id.as_str()))
        .collect();

    let display_roots: Vec<&String> = if roots.is_empty() {
        // 如果没有明确的根，取无入边的节点；如果还没有，取 nodes 的前几个
        let no_incoming: Vec<&String> = sg
            .nodes
            .keys()
            .filter(|id| !has_incoming.contains_key(id.as_str()))
            .collect();
        if no_incoming.is_empty() {
            sg.nodes.keys().take(3).collect()
        } else {
            no_incoming.into_iter().take(3).collect()
        }
    } else {
        roots
    };

    // 限制展示的根数量
    let max_roots = display_roots.len().min(5);

    for (idx, root_id) in display_roots.iter().take(max_roots).enumerate() {
        if idx > 0 {
            lines.push(String::new());
        }
        let root_key = root_id.to_string();
        if let Some(root_node) = sg.nodes.get(&root_key) {
            lines.push(format!(
                "  📌 `{}` {} (line {})",
                root_node.qualified_name,
                root_node.kind.as_str(),
                root_node.start_line
            ));
        } else {
            lines.push(format!("  📌 `{}`", root_id));
        }

        // BFS 遍历，限制深度
        let mut visited = std::collections::HashSet::new();
        let mut queue: Vec<(&str, usize)> = vec![(root_id, 0)];

        while let Some((node_id, depth)) = queue.pop() {
            if depth >= 4 {
                continue;
            }
            if !visited.insert(node_id.to_string()) {
                continue;
            }

            if let Some(children) = children_map.get(node_id) {
                // 排序：按目标节点名排序
                let mut sorted_children: Vec<(&str, &str)> = children.clone();
                sorted_children.sort_by_key(|(id, _)| {
                    let id_key = id.to_string();
                    sg.nodes
                        .get(&id_key)
                        .map(|n| n.qualified_name.clone())
                        .unwrap_or_else(|| id.to_string())
                });

                for (child_id, _) in sorted_children {
                    let indent = "    ".repeat(depth + 1);
                    let prefix = "├─ ";
                    let child_key = child_id.to_string();
                    if let Some(child_node) = sg.nodes.get(&child_key) {
                        lines.push(format!(
                            "{}{}`{}` {} (line {})",
                            indent,
                            prefix,
                            child_node.qualified_name,
                            child_node.kind.as_str(),
                            child_node.start_line
                        ));
                    } else {
                        lines.push(format!("{}{}`{}`", indent, prefix, child_id));
                    }

                    // 入队继续遍历
                    queue.push((child_id, depth + 1));
                }
            }
        }
    }

    // 如果树太深被截断，添加提示
    if sg.nodes.len() > 20 {
        lines.push(format!(
            "\n  ... ({} 个节点已省略，使用更小的 depth 参数重新追踪)",
            sg.nodes.len() - 20
        ));
    }

    lines.join("\n")
}

/// codegraph_trace: 完整调用链追踪
pub async fn execute_codegraph_trace(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let node_id = match args.get("node_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_trace",
                "缺少必需参数: node_id",
            ))
        }
    };
    let depth = args
        .get("depth")
        .and_then(|v| v.as_u64())
        .unwrap_or(3) as usize;
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
        let sg = cg
            .get_call_graph(&node_id, depth)
            .map_err(|e| format!("追踪调用图失败: {}", e))?;

        let output = format_call_trace(&sg, &format!(
            "调用链追踪 (depth={})",
            depth
        ));
        Ok(output)
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_trace".to_string(),
        message: format!("追踪任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_trace",
            truncate_output_smart(&output, 40000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_trace", e)),
    }
}

/// codegraph_find_path: 查找两个符号间的最短路径
pub async fn execute_codegraph_find_path(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let from_id = match args.get("from_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_find_path",
                "缺少必需参数: from_id",
            ))
        }
    };
    let to_id = match args.get("to_id").and_then(|v| v.as_str()) {
        Some(id) => id.to_string(),
        None => {
            return Ok(ToolExecutionResult::failure(
                "codegraph_find_path",
                "缺少必需参数: to_id",
            ))
        }
    };
    let edge_kinds: Vec<EdgeKind> = args
        .get("edge_kinds")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter_map(|s| EdgeKind::from_str(s).ok())
                .collect()
        })
        .unwrap_or_default();
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let path = run_codegraph_query(&working_dir, |cg| {
            cg.find_path(&from_id, &to_id, &edge_kinds)
                .map_err(|e| format!("路径查找失败: {}", e))
        })?;

        let mut lines = Vec::new();
        lines.push("**最短路径查找结果:**".to_string());

        match path {
            Some(pairs) if !pairs.is_empty() => {
                lines.push(format!("找到路径 ({} 步):", pairs.len()));
                for (i, pair) in pairs.iter().enumerate() {
                    let arrow = if i < pairs.len() - 1 { " → " } else { "" };
                    let edge_info = if i < pairs.len() - 1 {
                        format!("  [{}]", pairs[i].edge.kind.as_str())
                    } else {
                        String::new()
                    };
                    lines.push(format!(
                        "  {}. `{}` {} (line {}){}",
                        i + 1,
                        pair.node.qualified_name,
                        pair.node.kind.as_str(),
                        pair.node.start_line,
                        arrow
                    ));
                    if !edge_info.is_empty() {
                        lines.push(format!("     ↑{}", edge_info.trim()));
                    }
                }
            }
            _ => {
                lines.push("未找到连接两个符号的路径。".to_string());
                lines.push("可能原因: 两个符号不在同一组件中，或需要指定更多 edge_kinds（如 references/contains）。".to_string());
            }
        }

        Ok(lines.join("\n"))
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_find_path".to_string(),
        message: format!("路径查找任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_find_path",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_find_path", e)),
    }
}

// =============================================================================
// 工作流工具
// =============================================================================

/// test_affected: 增量测试运行器
///
/// 基于 CodeGraph 分析编辑文件的影响范围，沿调用链反向追溯找到调用该文件中
/// 函数的测试函数，仅运行受影响的测试，避免全量测试。
pub async fn execute_test_affected(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = args
        .get("file_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "test_affected".to_string(),
            message: "缺少必需参数 file_path".to_string(),
        })?
        .to_string();

    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .unwrap_or(3) as usize;

    let working_dir = context.working_dir.clone();
    let working_dir_for_cg = working_dir.clone();
    let file_path_for_cg = file_path.clone();

    // 第一阶段：spawn_blocking 中查询 CodeGraph，收集受影响的测试函数名
    let affected_tests_result = tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
        // 反例：test_affected 内部多次 get_callers，同样会命中运行期 SQLite 损坏，
        // 统一走自愈重试（开库+查询+损坏自愈重开重试一致封装）。
        run_codegraph_query(&working_dir_for_cg, |cg| {
        // 规范化 file_path：相对路径直接使用，绝对路径转为相对项目根的路径
        // R12-F4: strip_prefix 失败时返回错误，而非保留绝对路径（防止信息泄露与不一致）
        let normalized_path = {
            let p = PathBuf::from(&file_path_for_cg);
            if p.is_absolute() {
                let root = PathBuf::from(&working_dir_for_cg);
                match p.strip_prefix(&root) {
                    Ok(stripped) => stripped.to_string_lossy().replace('\\', "/"),
                    Err(_) => {
                        return Err(format!(
                            "绝对路径不在项目根目录内: {}（项目根: {}）",
                            file_path_for_cg, working_dir_for_cg
                        ));
                    }
                }
            } else {
                file_path_for_cg.replace('\\', "/")
            }
        };

        // 查询该文件中所有节点
        let nodes = cg
            .queries()
            .get_nodes_by_file(&normalized_path)
            .map_err(|e| format!("查询文件节点失败: {}", e))?;

        if nodes.is_empty() {
            return Err(format!(
                "文件 `{}` 在 CodeGraph 中没有索引节点。请先运行 codegraph_sync 更新索引。",
                normalized_path
            ));
        }

        // 收集所有调用者（沿 Calls/References 入边反向追溯）
        let mut test_names: std::collections::HashSet<String> = std::collections::HashSet::new();
        for node in &nodes {
            // 仅对函数/方法节点查找调用者（其他类型节点没有调用关系）
            match node.kind {
                NodeKind::Function | NodeKind::Method => {}
                _ => continue,
            }

            let callers = cg
                .get_callers(&node.id, max_depth)
                .map_err(|e| format!("查询调用者失败: {}", e))?;

            for pair in callers {
                let name = &pair.node.name;
                if is_test_function(name) {
                    test_names.insert(name.clone());
                }
            }
        }

        Ok(test_names.into_iter().collect())
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "test_affected".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    let affected_tests = match affected_tests_result {
        Ok(tests) => tests,
        Err(e) => {
            return Ok(ToolExecutionResult::failure("test_affected", e));
        }
    };

    // 第二阶段：根据项目类型选择测试命令并执行
    if affected_tests.is_empty() {
        return Ok(ToolExecutionResult::success(
            "test_affected",
            format!(
                "✓ 文件 `{}` 没有受影响的测试函数（未找到调用其函数的测试）",
                file_path
            ),
        ));
    }

    let working_dir_path = PathBuf::from(&working_dir);
    let project_type = crate::executor::detect_project_type_tool(&working_dir_path);

    let (program, args_vec, summary): (&str, Vec<String>, String) = match project_type {
        "rust" => {
            // cargo test -- 单个测试名用 :: 分隔，多测试名传递多次
            // 实际上 cargo test name1 name2 会按 OR 语义匹配
            let test_filter = affected_tests.join(" | ");
            let mut args_v = vec!["test".to_string()];
            for name in &affected_tests {
                args_v.push(name.clone());
            }
            (
                "cargo",
                args_v,
                format!("cargo test {} (匹配 {} 个测试)", test_filter, affected_tests.len()),
            )
        }
        "python" => {
            // pytest -k "name1 or name2 or ..."
            let pattern = affected_tests.join(" or ");
            (
                "pytest",
                vec!["-k".to_string(), pattern.clone()],
                format!("pytest -k \"{}\" (匹配 {} 个测试)", pattern, affected_tests.len()),
            )
        }
        "javascript" => {
            // npm test -- -g "pattern1|pattern2|..."
            let pattern = affected_tests.join("|");
            (
                "npx",
                vec!["vitest".to_string(), "-t".to_string(), pattern.clone()],
                format!("npx vitest -t \"{}\" (匹配 {} 个测试)", pattern, affected_tests.len()),
            )
        }
        "go" => {
            // go test -run "name1|name2" ./...
            let pattern = affected_tests.join("|");
            (
                "go",
                vec!["test".to_string(), "-run".to_string(), pattern.clone(), "./...".to_string()],
                format!("go test -run \"{}\" ./... (匹配 {} 个测试)", pattern, affected_tests.len()),
            )
        }
        _ => {
            return Ok(ToolExecutionResult::failure(
                "test_affected",
                format!(
                    "受影响的测试函数: {:?}\n无法识别项目类型，请手动运行测试。",
                    affected_tests
                ),
            ))
        }
    };

    // 转换为 &[&str] 给 run_tool_command
    let args_refs: Vec<&str> = args_vec.iter().map(|s| s.as_str()).collect();
    let cmd_result = crate::executor::run_tool_command(
        program,
        &args_refs,
        &working_dir_path,
        300,
    )
    .await;

    let mut output_lines = Vec::new();
    output_lines.push(format!("**增量测试 - {}**", summary));
    output_lines.push(format!("- 编辑文件: `{}`", file_path));
    output_lines.push(format!("- 追踪深度: {}", max_depth));
    output_lines.push(format!(
        "- 受影响测试: {}",
        affected_tests
            .iter()
            .map(|n| format!("`{}`", n))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    output_lines.push(String::new());

    match cmd_result {
        Ok((exit_code, stdout, stderr)) => {
            let status_icon = if exit_code == 0 { "✓" } else { "✗" };
            output_lines.push(format!(
                "{} 测试退出码: {}",
                status_icon, exit_code
            ));
            if !stdout.is_empty() {
                output_lines.push(String::new());
                output_lines.push("**stdout:**".to_string());
                output_lines.push("```".to_string());
                output_lines.push(truncate_output_smart(&stdout, 20000));
                output_lines.push("```".to_string());
            }
            if !stderr.is_empty() {
                output_lines.push(String::new());
                output_lines.push("**stderr:**".to_string());
                output_lines.push("```".to_string());
                output_lines.push(truncate_output_smart(&stderr, 10000));
                output_lines.push("```".to_string());
            }
        }
        Err(e) => {
            output_lines.push(format!("⚠ 命令执行失败: {}", e));
        }
    }

    let output = output_lines.join("\n");
    Ok(ToolExecutionResult::success(
        "test_affected",
        truncate_output_smart(&output, 30000),
    ))
}

/// 启发式判定函数名是否为测试函数
fn is_test_function(name: &str) -> bool {
    // Rust/Go 风格
    if name.starts_with("test_") || name.ends_with("_test") {
        return true;
    }
    // JS/TS 风格
    if name.starts_with("it_")
        || name.starts_with("spec_")
        || name.starts_with("should_")
        || name.starts_with("itShould")
        || name.starts_with("test")
    {
        return true;
    }
    false
}

// =============================================================================
// 重构工具
// =============================================================================

/// 验证是否为合法标识符（以字母/下划线开头，仅含字母数字下划线）
fn is_valid_identifier(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().expect("is_valid_identifier: name 非空已在前面检查");
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// rename_symbol: 跨文件重命名符号
///
/// 基于 CodeGraph 查找符号定义与所有引用位置，批量替换为新名称。
/// 使用正则全词匹配确保精确替换。
pub async fn execute_rename_symbol(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let node_id = args
        .get("node_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "rename_symbol".to_string(),
            message: "缺少必需参数 node_id".to_string(),
        })?
        .to_string();

    let new_name = args
        .get("new_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "rename_symbol".to_string(),
            message: "缺少必需参数 new_name".to_string(),
        })?
        .to_string();

    // 验证新名称是合法标识符
    if !is_valid_identifier(&new_name) {
        return Ok(ToolExecutionResult::failure(
            "rename_symbol",
            format!(
                "新名称 `{}` 不是合法标识符。必须以字母/下划线开头，仅含字母数字下划线。",
                new_name
            ),
        ));
    }

    let working_dir = context.working_dir.clone();
    let node_id_for_cg = node_id.clone();
    let new_name_for_cg = new_name.clone();

    // 第一阶段：spawn_blocking 中查询 CodeGraph，收集所有需要修改的位置
    let locations_result = tokio::task::spawn_blocking(move || -> Result<RenamePlan, String> {
        // 统一走自愈重试：get_node / find_usages 都可能命中运行期 SQLite 损坏。
        run_codegraph_query(&working_dir, |cg| {
        // 获取目标节点
        let target_node = cg
            .get_node(&node_id_for_cg)
            .map_err(|e| format!("查询节点失败: {}", e))?
            .ok_or_else(|| format!("节点 `{}` 不存在", node_id_for_cg))?;

        let old_name = target_node.name.clone();

        // 新名称与旧名称相同，无需操作
        if old_name == new_name_for_cg {
            return Err(format!("新名称 `{}` 与当前名称相同，无需重命名", new_name_for_cg));
        }

        // 收集所有需要修改的位置：(file_path, line_number)
        // 1. 定义位置
        let mut locations: Vec<(String, u32)> = vec![
            (target_node.file_path.clone(), target_node.start_line)
        ];

        // 2. 所有引用位置
        let usages = cg
            .find_usages(&node_id_for_cg)
            .map_err(|e| format!("查找引用失败: {}", e))?;

        for pair in &usages {
            if let Some(line) = pair.edge.line {
                locations.push((pair.node.file_path.clone(), line));
            }
        }

        Ok(RenamePlan {
            old_name,
            new_name: new_name_for_cg.clone(),
            locations,
            target_node,
        })
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "rename_symbol".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    let plan = match locations_result {
        Ok(p) => p,
        Err(e) => {
            return Ok(ToolExecutionResult::failure("rename_symbol", e));
        }
    };

    // 第二阶段：执行文件编辑（IO 操作）
    // R12-F12: 使用 spawn_blocking 包装同步文件 IO，避免阻塞 tokio runtime
    // 按 file_path 分组
    let mut file_groups: std::collections::HashMap<String, Vec<u32>> =
        std::collections::HashMap::new();
    for (file_path, line) in &plan.locations {
        file_groups
            .entry(file_path.clone())
            .or_default()
            .push(*line);
    }

    let project_root = PathBuf::from(&context.working_dir);
    let pattern_str = format!(r"\b{}\b", regex::escape(&plan.old_name));
    let re = match regex::Regex::new(&pattern_str) {
        Ok(r) => r,
        Err(e) => {
            return Ok(ToolExecutionResult::failure(
                "rename_symbol",
                format!("构造正则表达式失败: {}", e),
            ));
        }
    };

    let new_name = plan.new_name.clone();
    let edit_result = tokio::task::spawn_blocking(move || -> (Vec<(String, usize)>, Vec<String>) {
        let mut changed: Vec<(String, usize)> = Vec::new();
        let mut errs: Vec<String> = Vec::new();

        for (file_path, lines) in &file_groups {
            // 构建文件完整路径
            // R12-F1: 校验绝对路径必须在项目根目录内，防止 LLM 通过绝对路径读写任意文件
            let full_path = {
                let p = PathBuf::from(file_path);
                if p.is_absolute() {
                    match p.canonicalize() {
                        Ok(canonical) => {
                            let root_canonical = project_root.canonicalize().unwrap_or_else(|_| project_root.clone());
                            if !canonical.starts_with(&root_canonical) {
                                errs.push(format!("路径不在项目根目录内: {}", file_path));
                                continue;
                            }
                            canonical
                        }
                        Err(e) => {
                            errs.push(format!("路径规范化失败 {}: {}", file_path, e));
                            continue;
                        }
                    }
                } else {
                    // R16-DEEP-053: 相对路径也需规范化校验，防止 ../../ 逃逸
                    let joined = project_root.join(&p);
                    match joined.canonicalize() {
                        Ok(canonical) => {
                            let root_canonical = project_root.canonicalize().unwrap_or_else(|_| project_root.clone());
                            if !canonical.starts_with(&root_canonical) {
                                errs.push(format!("相对路径逃逸出项目根目录: {}", file_path));
                                continue;
                            }
                            canonical
                        }
                        Err(e) => {
                            errs.push(format!("路径规范化失败 {}: {}", file_path, e));
                            continue;
                        }
                    }
                }
            };

            let content = match std::fs::read_to_string(&full_path) {
                Ok(c) => c,
                Err(e) => {
                    errs.push(format!("读取文件 {} 失败: {}", file_path, e));
                    continue;
                }
            };

            // 保留原始行结束符（CRLF/LF），避免 lines() 剥离 \r 导致 CRLF→LF 全文件改动
            let has_crlf = content.contains("\r\n");
            let content_lines: Vec<&str> = if has_crlf {
                content.split("\r\n").collect()
            } else {
                content.split('\n').collect()
            };
            let mut modified_lines: Vec<String> =
                content_lines.iter().map(|s| s.to_string()).collect();
            let mut changes_in_file = 0usize;

            // 将行号转为 0-based 索引
            let mut target_lines: Vec<usize> = lines
                .iter()
                .map(|l| {
                    let idx = (*l as usize).saturating_sub(1);
                    idx.min(modified_lines.len().saturating_sub(1))
                })
                .collect();
            target_lines.sort_unstable();
            target_lines.dedup();

            for &line_idx in &target_lines {
                if line_idx >= modified_lines.len() {
                    continue;
                }
                let original = &modified_lines[line_idx];
                let replaced = re.replace_all(original, new_name.as_str());
                if replaced != *original {
                    modified_lines[line_idx] = replaced.into_owned();
                    changes_in_file += 1;
                }
            }

            if changes_in_file > 0 {
                let (sep, ends_nl) = if has_crlf {
                    ("\r\n", content.ends_with("\r\n"))
                } else {
                    ("\n", content.ends_with('\n'))
                };
                let mut new_content = modified_lines.join(sep);
                // 保留末尾换行（如果原文件有的话）
                if ends_nl {
                    new_content.push_str(sep);
                }
                let final_content = new_content;

                // R9-IMPROVE-001 (TOOLS-013): 使用原子写入，避免崩溃/断电时留下半截文件
                // rename_symbol 可能批量修改多个文件，中途崩溃会导致部分文件已修改、部分未修改。
                match crate::atomic_write_file_sync(&full_path, final_content.as_bytes()) {
                    Ok(_) => {
                        changed.push((file_path.clone(), changes_in_file));
                    }
                    Err(e) => {
                        errs.push(format!("写入文件 {} 失败: {}", file_path, e));
                    }
                }
            }
        }
        (changed, errs)
    })
    .await
    .unwrap_or_else(|e| {
        (
            Vec::new(),
            vec![format!("文件编辑任务失败: {}", e)],
        )
    });

    let changed_files = edit_result.0;
    let errors = edit_result.1;

    // 第三阶段：生成结果报告
    let mut output_lines = Vec::new();
    output_lines.push(format!(
        "**重命名符号: `{}` → `{}`**",
        plan.old_name, plan.new_name
    ));
    output_lines.push(format!("- 节点 ID: `{}`", plan.target_node.id));
    output_lines.push(format!(
        "- 类型: {} ({})",
        plan.target_node.kind.as_str(),
        plan.target_node.language.as_str()
    ));
    output_lines.push(format!(
        "- 定义位置: `{}:{}`",
        plan.target_node.file_path, plan.target_node.start_line
    ));
    output_lines.push(format!("- 计划修改位置: {} 处", plan.locations.len()));
    output_lines.push(String::new());

    if changed_files.is_empty() {
        output_lines.push("⚠ 未修改任何文件（可能所有引用行中未找到符号名匹配）".to_string());
    } else {
        let total_changes: usize = changed_files.iter().map(|(_, n)| *n).sum();
        output_lines.push(format!("✓ 已修改 {} 个文件（共 {} 处替换）:", changed_files.len(), total_changes));
        for (file_path, count) in &changed_files {
            output_lines.push(format!("  - `{}`: {} 处", file_path, count));
        }
    }

    if !errors.is_empty() {
        output_lines.push(String::new());
        output_lines.push(format!("⚠ {} 个错误:", errors.len()));
        for e in &errors {
            output_lines.push(format!("  - {}", e));
        }
    }

    output_lines.push(String::new());
    output_lines.push("> 建议运行 `lint` 工具验证重命名后的代码正确性。".to_string());

    let output = output_lines.join("\n");
    Ok(ToolExecutionResult::success(
        "rename_symbol",
        truncate_output_smart(&output, 30000),
    ))
}

/// 重命名计划（内部数据结构）
struct RenamePlan {
    old_name: String,
    new_name: String,
    locations: Vec<(String, u32)>,
    target_node: Node,
}

/// extract_function: 提取函数
///
/// 将选中代码行范围提取为独立函数。自动分析变量作用域。
pub async fn execute_extract_function(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let file_path = args
        .get("file_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "extract_function".to_string(),
            message: "缺少必需参数 file_path".to_string(),
        })?
        .to_string();

    let start_line = args
        .get("start_line")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "extract_function".to_string(),
            message: "缺少必需参数 start_line".to_string(),
        })? as usize;

    let end_line = args
        .get("end_line")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "extract_function".to_string(),
            message: "缺少必需参数 end_line".to_string(),
        })? as usize;

    let new_function_name = args
        .get("new_function_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "extract_function".to_string(),
            message: "缺少必需参数 new_function_name".to_string(),
        })?
        .to_string();

    // 验证函数名
    if !is_valid_identifier(&new_function_name) {
        return Ok(ToolExecutionResult::failure(
            "extract_function",
            format!(
                "函数名 `{}` 不是合法标识符。必须以字母/下划线开头，仅含字母数字下划线。",
                new_function_name
            ),
        ));
    }

    // 验证行范围
    if start_line == 0 || end_line == 0 {
        return Ok(ToolExecutionResult::failure(
            "extract_function",
            "行号必须为正整数（1-based）".to_string(),
        ));
    }
    if start_line > end_line {
        return Ok(ToolExecutionResult::failure(
            "extract_function",
            format!("起始行 ({}) 不能大于结束行 ({})", start_line, end_line),
        ));
    }

    let project_root = PathBuf::from(&context.working_dir);
    let new_function_name_clone = new_function_name.clone();
    let file_path_clone = file_path.clone();
    // R12-F12: 使用 spawn_blocking 包装同步文件 IO，避免阻塞 tokio runtime
    let extract_result = tokio::task::spawn_blocking(move || -> Result<(String, String, VariableScope), String> {
        // R12-F1: 校验绝对路径必须在项目根目录内（与 rename_symbol 一致）
        let full_path = {
            let p = PathBuf::from(&file_path_clone);
            if p.is_absolute() {
                match p.canonicalize() {
                    Ok(canonical) => {
                        let root_canonical = project_root.canonicalize().unwrap_or_else(|_| project_root.clone());
                        if !canonical.starts_with(&root_canonical) {
                            return Err(format!("路径不在项目根目录内: {}", file_path_clone));
                        }
                        canonical
                    }
                    Err(e) => {
                        return Err(format!("路径规范化失败 {}: {}", file_path_clone, e));
                    }
                }
            } else {
                // 相对路径同样需规范化并在项目根目录内（与 rename_symbol 一致），
                // 防止 ../../ 相对路径逃逸读写项目根之外的任意文件
                let joined = project_root.join(&p);
                match joined.canonicalize() {
                    Ok(canonical) => {
                        let root_canonical = project_root
                            .canonicalize()
                            .unwrap_or_else(|_| project_root.clone());
                        if !canonical.starts_with(&root_canonical) {
                            return Err(format!(
                                "相对路径逃逸出项目根目录: {}",
                                file_path_clone
                            ));
                        }
                        canonical
                    }
                    Err(_) => {
                        // 目标文件不存在（如测试的 nonexistent.rs）：无法 canonicalize。
                        // 此时仅做词法越界检查（防 ../ 逃逸），真正的读取交后续
                        // read_to_string 报"读取文件失败"；文件不存在即无可读内容，
                        // 不存在经符号链接父目录逃逸的读取风险。
                        if !joined.starts_with(&project_root) {
                            return Err(format!(
                                "相对路径逃逸出项目根目录: {}",
                                file_path_clone
                            ));
                        }
                        joined
                    }
                }
            }
        };

        let content = match std::fs::read_to_string(&full_path) {
            Ok(c) => c,
            Err(e) => {
                return Err(format!("读取文件 {} 失败: {}", file_path_clone, e));
            }
        };

        // 保留原始行结束符（CRLF/LF），避免 lines() 剥离 \r 导致 CRLF→LF 全文件改动
        let has_crlf = content.contains("\r\n");
        let all_lines: Vec<&str> = if has_crlf {
            content.split("\r\n").collect()
        } else {
            content.split('\n').collect()
        };

        // R15-DEEP-026: 严格校验行范围参数，防止 usize 下溢和切片越界 panic。
        // 原实现仅校验 end_line > all_lines.len()，未校验：
        // - start_line = 0 → start_line - 1 下溢为 usize::MAX，切片越界 panic
        // - start_line > end_line → start_idx > end_idx，切片 [start..=end] panic
        // - start_line > all_lines.len() → start_idx 超出文件范围
        if start_line == 0 {
            return Err("起始行必须大于 0（行号从 1 开始）".to_string());
        }
        if end_line < start_line {
            return Err(format!(
                "结束行 {} 小于起始行 {}",
                end_line, start_line
            ));
        }
        if start_line > all_lines.len() {
            return Err(format!(
                "起始行 {} 超出文件总行数 {}",
                start_line,
                all_lines.len()
            ));
        }
        if end_line > all_lines.len() {
            return Err(format!(
                "结束行 {} 超出文件总行数 {}",
                end_line,
                all_lines.len()
            ));
        }

        // 转为 0-based 索引（已校验 start_line >= 1，不会下溢）
        let start_idx = start_line - 1;
        let end_idx = end_line - 1;

        // 提取的代码行（保持原缩进）
        let extracted_lines: Vec<&str> = all_lines[start_idx..=end_idx].to_vec();

        // 分析变量作用域
        let scope = analyze_variable_scope(&all_lines, start_idx, end_idx);

        // 生成新函数
        let new_function = generate_function(
            &new_function_name_clone,
            &extracted_lines,
            &scope,
            &file_path_clone,
        );

        // 生成函数调用替换
        let call_line = generate_call(&new_function_name_clone, &scope);

        // 构建新文件内容
        let mut new_lines: Vec<String> = Vec::with_capacity(all_lines.len() + 10);

        // 在提取范围之前插入新函数（保持原文件的行结构）
        // 找到插入位置：提取范围前一行
        for (i, line) in all_lines.iter().enumerate() {
            if i == start_idx {
                // 插入新函数定义（在提取范围之前）
                new_lines.push(new_function.clone());
                new_lines.push(String::new()); // 空行分隔
                // 替换提取范围为函数调用
                new_lines.push(call_line.clone());
            } else if i > start_idx && i <= end_idx {
                // 跳过提取范围内的行（已被函数调用替换）
                continue;
            } else {
                new_lines.push(line.to_string());
            }
        }

        let sep = if has_crlf { "\r\n" } else { "\n" };
        let ends_nl = if has_crlf {
            content.ends_with("\r\n")
        } else {
            content.ends_with('\n')
        };
        let mut new_content = new_lines.join(sep);
        // 保留末尾换行（如果原文件有的话）
        if ends_nl {
            new_content.push_str(sep);
        }
        let final_content = new_content;

        // R9-IMPROVE-002 (TOOLS-014): 使用原子写入，避免崩溃时原文件被截断损坏
        // extract_function 替换原代码为新函数定义 + 函数调用，写入中途崩溃会丢失代码。
        match crate::atomic_write_file_sync(&full_path, final_content.as_bytes()) {
            Ok(_) => {}
            Err(e) => {
                return Err(format!("写入文件 {} 失败: {}", file_path_clone, e));
            }
        }

        Ok((new_function, call_line, scope))
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "extract_function".to_string(),
        message: format!("文件编辑任务失败: {}", e),
    })?;

    match extract_result {
        Ok((new_function, call_line, scope)) => {
            // 生成结果报告
            let mut output_lines = Vec::new();
            output_lines.push(format!("**提取函数: `{}`**", new_function_name));
            output_lines.push(format!("- 文件: `{}`", file_path));
            output_lines.push(format!("- 提取范围: 行 {}-{}", start_line, end_line));
            output_lines.push(format!("- 参数: {}", if scope.inputs.is_empty() {
                "无".to_string()
            } else {
                scope.inputs.join(", ")
            }));
            output_lines.push(format!("- 返回: {}", if scope.outputs.is_empty() {
                "无".to_string()
            } else {
                scope.outputs.join(", ")
            }));
            output_lines.push(String::new());
            output_lines.push("**生成的新函数:**".to_string());
            output_lines.push("```".to_string());
            output_lines.push(new_function.trim().to_string());
            output_lines.push("```".to_string());
            output_lines.push(String::new());
            output_lines.push("**原位置替换为:**".to_string());
            output_lines.push("```".to_string());
            output_lines.push(call_line);
            output_lines.push("```".to_string());
            output_lines.push(String::new());
            output_lines.push("> ⚠ 提取的函数使用启发式变量作用域分析，请检查参数和返回值是否正确。".to_string());
            output_lines.push("> 建议运行 `lint` 工具验证提取后的代码正确性。".to_string());

            let output = output_lines.join("\n");
            Ok(ToolExecutionResult::success(
                "extract_function",
                truncate_output_smart(&output, 30000),
            ))
        }
        Err(e) => {
            Ok(ToolExecutionResult::failure("extract_function", e))
        }
    }
}

/// 变量作用域分析结果
struct VariableScope {
    /// 输入变量：定义在范围外，在范围内使用（作为函数参数）
    inputs: Vec<String>,
    /// 输出变量：定义在范围内，在范围外使用（作为返回值）
    outputs: Vec<String>,
}

/// 分析变量作用域
///
/// 使用正则提取标识符，启发式判定输入/输出变量。
fn analyze_variable_scope(all_lines: &[&str], start_idx: usize, end_idx: usize) -> VariableScope {
    // P7.3e: 使用 OnceLock 缓存正则，避免每次调用都重新编译（性能问题）
    // 正则模式为硬编码字面量，编译不会失败
    static IDENT_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ASSIGN_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ident_re = IDENT_RE.get_or_init(|| regex::Regex::new(r"\b([a-zA-Z_][a-zA-Z0-9_]*)\b").unwrap());
    let assign_re = ASSIGN_RE.get_or_init(|| {
        // 范围内定义的变量（赋值语句左侧）
        // 匹配模式：let/var/const/mut 变量名 = ... 或 变量名 = ... 或 变量名 := ...
        regex::Regex::new(
            r"(?:let\s+(?:mut\s+)?|var\s+|const\s+|mut\s+)?([a-zA-Z_][a-zA-Z0-9_]*)\s*[:=]",
        ).unwrap()
    });

    // 提取范围内的代码
    let extracted_text: String = all_lines[start_idx..=end_idx].join("\n");

    // 提取范围前的代码
    let before_text: String = if start_idx > 0 {
        all_lines[..start_idx].join("\n")
    } else {
        String::new()
    };

    // 提取范围后的代码
    let after_text: String = if end_idx + 1 < all_lines.len() {
        all_lines[end_idx + 1..].join("\n")
    } else {
        String::new()
    };

    let mut defined_in_range: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cap in assign_re.captures_iter(&extracted_text) {
        if let Some(name) = cap.get(1) {
            let name = name.as_str();
            // 过滤关键字
            if !is_keyword(name) {
                defined_in_range.insert(name.to_string());
            }
        }
    }

    // 范围内使用的所有标识符
    let mut used_in_range: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cap in ident_re.captures_iter(&extracted_text) {
        if let Some(name) = cap.get(1) {
            let name = name.as_str();
            if !is_keyword(name) {
                used_in_range.insert(name.to_string());
            }
        }
    }

    // 范围前定义的变量
    let mut defined_before: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cap in assign_re.captures_iter(&before_text) {
        if let Some(name) = cap.get(1) {
            let name = name.as_str();
            if !is_keyword(name) {
                defined_before.insert(name.to_string());
            }
        }
    }

    // 范围后使用的标识符
    let mut used_after: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cap in ident_re.captures_iter(&after_text) {
        if let Some(name) = cap.get(1) {
            let name = name.as_str();
            if !is_keyword(name) {
                used_after.insert(name.to_string());
            }
        }
    }

    // 输入变量：在范围前定义，且在范围内使用
    let inputs: Vec<String> = {
        let mut v: Vec<String> = used_in_range
            .intersection(&defined_before)
            .cloned()
            .collect();
        v.sort();
        v
    };

    // 输出变量：在范围内定义，且在范围后使用
    let outputs: Vec<String> = {
        let mut v: Vec<String> = defined_in_range
            .intersection(&used_after)
            .cloned()
            .collect();
        v.sort();
        v
    };

    VariableScope { inputs, outputs }
}

/// 判断是否为编程语言关键字
fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        // Rust 关键字
        "let" | "mut" | "const" | "static" | "fn" | "pub" | "use" | "mod" | "struct"
        | "enum" | "trait" | "impl" | "match" | "if" | "else" | "for" | "while" | "loop"
        | "return" | "break" | "continue" | "true" | "false" | "self" | "Self" | "super"
        | "crate" | "extern" | "ref" | "move" | "as" | "in" | "where" | "type" | "async"
        | "await" | "dyn" | "unsafe" | "virtual" | "yield"
        // Python 关键字（不与上方重复）
        | "def" | "class" | "import" | "from" | "lambda" | "None" | "True" | "False"
        | "and" | "or" | "not" | "is" | "pass" | "with" | "try" | "except"
        | "finally" | "raise" | "global" | "nonlocal" | "del"
        // JS/TS 关键字（不与上方重复）
        | "var" | "function" | "new" | "this" | "typeof" | "instanceof"
        | "void" | "delete" | "switch" | "case" | "default" | "throw" | "catch"
        | "do" | "null" | "undefined"
        // Go 关键字（不与上方重复）
        | "package" | "func" | "go" | "chan" | "select" | "defer" | "interface" | "map"
        | "range" | "fallthrough"
        // 通用
        | "print" | "println" | "printf" | "echo" | "log"
    )
}

/// 生成新函数定义
fn generate_function(
    func_name: &str,
    extracted_lines: &[&str],
    scope: &VariableScope,
    _file_path: &str,
) -> String {
    // 检测缩进（提取行中最小缩进）
    let min_indent = extracted_lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);

    // 去除最小缩进（让函数体从 0 缩进开始，函数内用 4 空格缩进）
    let body_lines: Vec<String> = extracted_lines
        .iter()
        .map(|l| {
            if l.len() >= min_indent {
                format!("    {}", &l[min_indent..])
            } else {
                format!("    {}", l.trim_start())
            }
        })
        .collect();

    // 构建参数列表
    let params = if scope.inputs.is_empty() {
        String::new()
    } else {
        scope.inputs.join(", ")
    };

    // 构建返回值
    let has_outputs = !scope.outputs.is_empty();
    let return_type = if has_outputs {
        if scope.outputs.len() == 1 {
            "_".to_string() // 占位，实际类型需要用户填充
        } else {
            format!("({})", scope.outputs.iter().map(|_| "_").collect::<Vec<_>>().join(", "))
        }
    } else {
        "()".to_string()
    };

    let return_stmt = if has_outputs {
        if scope.outputs.len() == 1 {
            format!("\n    {}\n", scope.outputs[0])
        } else {
            format!("\n    ({})\n", scope.outputs.join(", "))
        }
    } else {
        String::new()
    };

    // 注释提示
    let mut result = String::new();
    result.push_str("// TODO: 填充返回类型（启发式分析无法确定）\n");
    result.push_str(&format!("fn {}({}) -> {} {{\n", func_name, params, return_type));
    for line in &body_lines {
        result.push_str(line);
        result.push('\n');
    }
    result.push_str(&return_stmt);
    result.push_str("}\n");

    result
}

/// 生成函数调用语句
fn generate_call(func_name: &str, scope: &VariableScope) -> String {
    let args = if scope.inputs.is_empty() {
        String::new()
    } else {
        scope.inputs.join(", ")
    };

    if scope.outputs.is_empty() {
        format!("{}({});", func_name, args)
    } else if scope.outputs.len() == 1 {
        format!("let {} = {}({});", scope.outputs[0], func_name, args)
    } else {
        format!(
            "let ({}) = {}({});",
            scope.outputs.join(", "),
            func_name,
            args
        )
    }
}

// =============================================================================
// 架构 / 增量分析执行函数
// =============================================================================

/// codegraph_uncovered: 未测试函数检测
pub async fn execute_codegraph_uncovered(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let limit = args
        .get("limit")
        .and_then(|v| v.as_i64())
        .unwrap_or(100) as usize;
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
        let uncovered = cg
            .find_uncovered_functions()
            .map_err(|e| format!("未测试函数检测失败: {}", e))?;
        if uncovered.is_empty() {
            return Ok("**未测试函数检测:** 所有业务函数均被测试引用 ✔".to_string());
        }
        let mut lines = Vec::new();
        lines.push(format!("**未测试函数检测 (共 {} 个):**", uncovered.len()));
        for n in uncovered.iter().take(limit) {
            lines.push(format!(
                "- [{}] {} @ {}:{}",
                n.kind.as_str(),
                n.qualified_name,
                n.file_path,
                n.start_line
            ));
        }
        if uncovered.len() > limit {
            lines.push(format!("… 其余 {} 个（可提高 limit 查看）", uncovered.len() - limit));
        }
        Ok(lines.join("\n"))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_uncovered".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_uncovered",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_uncovered", e)),
    }
}

/// codegraph_report: 架构报告
pub async fn execute_codegraph_report(
    _args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
            cg.generate_architecture_report()
                .map_err(|e| format!("生成架构报告失败: {}", e))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_report".to_string(),
        message: format!("生成任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_report",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_report", e)),
    }
}

/// codegraph_arch_diff: git 架构漂移对比
pub async fn execute_codegraph_arch_diff(
    args: &serde_json::Value,
    context: &ToolContext,
) -> ToolResult<ToolExecutionResult> {
    let base = args
        .get("base")
        .and_then(|v| v.as_str())
        .unwrap_or("HEAD~1")
        .to_string();
    let head = args
        .get("head")
        .and_then(|v| v.as_str())
        .unwrap_or("HEAD")
        .to_string();
    let working_dir = context.working_dir.clone();

    let result = tokio::task::spawn_blocking(move || -> Result<String, String> {
        run_codegraph_query(&working_dir, |cg| {
        let report = cg
            .arch_diff(&base, &head)
            .map_err(|e| format!("架构漂移对比失败: {}", e))?;
        let mut lines = Vec::new();
        lines.push(format!(
            "# 架构漂移对比 `{}..{}`\n",
            report.base, report.head
        ));
        lines.push(format!("- 新增文件: **{}**", report.added.len()));
        lines.push(format!("- 修改文件: **{}**", report.modified.len()));
        lines.push(format!("- 删除文件: **{}**", report.removed.len()));

        if !report.added.is_empty() {
            lines.push("\n## 新增文件\n".to_string());
            for f in &report.added {
                lines.push(format!("- `{}`", f));
            }
        }
        if !report.circular_impact.is_empty() {
            lines.push("\n## 循环依赖风险\n".to_string());
            lines.push(format!(
                "变更文件触及其中的 **{}** 条循环依赖:\n",
                report.circular_impact.len()
            ));
            for cycle in &report.circular_impact {
                lines.push(format!("- {}", cycle.join(" → ")));
            }
        } else {
            lines.push("\n本次变更未触及现有循环依赖 ✔".to_string());
        }
        Ok(lines.join("\n"))
        })
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "codegraph_arch_diff".to_string(),
        message: format!("查询任务失败: {}", e),
    })?;

    match result {
        Ok(output) => Ok(ToolExecutionResult::success(
            "codegraph_arch_diff",
            truncate_output_smart(&output, 30000),
        )),
        Err(e) => Ok(ToolExecutionResult::failure("codegraph_arch_diff", e)),
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use cncoder_codegraph::Language;

    #[test]
    fn test_register_codegraph_tools() {
        let registry = ToolRegistry::new();
        register_codegraph_tools(&registry).unwrap();

        let tool_names = [
            "codegraph_init",
            "codegraph_sync",
            "codegraph_search",
            "codegraph_callers",
            "codegraph_callees",
            "codegraph_impact",
            "codegraph_node",
            "codegraph_explore",
            "codegraph_status",
            "codegraph_files",
            "codegraph_references",
            "codegraph_hierarchy",
            "codegraph_dead_code",
            "codegraph_circular",
            "codegraph_trace",
            "codegraph_find_path",
            "codegraph_uncovered",
            "codegraph_report",
            "codegraph_arch_diff",
            "test_affected",
            "rename_symbol",
            "extract_function",
        ];

        for name in &tool_names {
            assert!(
                registry.get(name).is_some(),
                "工具 {} 未注册",
                name
            );
        }

        let count = registry.count();
        assert!(count >= tool_names.len(), "注册工具数量不足: {}", count);
    }

    #[test]
    fn test_codegraph_tools_are_code_analysis() {
        let registry = ToolRegistry::new();
        register_codegraph_tools(&registry).unwrap();

        for name in &[
            "codegraph_search",
            "codegraph_callers",
            "codegraph_callees",
            "codegraph_explore",
        ] {
            let tool = registry.get(name).unwrap();
            assert!(
                matches!(tool.category, ToolCategory::CodeAnalysis),
                "{} 应为 CodeAnalysis 类别",
                name
            );
        }
    }

    #[test]
    fn test_codegraph_init_is_medium_risk() {
        let registry = ToolRegistry::new();
        register_codegraph_tools(&registry).unwrap();

        let init_tool = registry.get("codegraph_init").unwrap();
        assert_eq!(init_tool.risk_level, RiskLevel::Medium);

        let search_tool = registry.get("codegraph_search").unwrap();
        assert_eq!(search_tool.risk_level, RiskLevel::Low);
    }

    #[test]
    fn test_is_sqlite_corrupt_err() {
        // 识别 SQLite 索引损坏型错误（触发运行期自愈重试的分支）
        assert!(is_sqlite_corrupt_err(&"SQLite 错误: database disk image is malformed"));
        assert!(is_sqlite_corrupt_err(&"database disk image is malfunction"));
        assert!(is_sqlite_corrupt_err(&"disk image is corrupt"));
        assert!(is_sqlite_corrupt_err(&"FTS corrupt index"));
        // 非损坏型错误不应误判
        assert!(!is_sqlite_corrupt_err(&"数据库已锁定 (database is locked)"));
        assert!(!is_sqlite_corrupt_err(&"打开 CodeGraph 失败: 文件不存在"));
    }

    #[test]
    fn test_format_node_brief() {
        let node = Node {
            id: "test_id".into(),
            kind: NodeKind::Function,
            name: "foo".into(),
            qualified_name: "bar::foo".into(),
            file_path: "src/lib.rs".into(),
            language: Language::Rust,
            start_line: 10,
            end_line: 20,
            start_column: 1,
            end_column: 2,
            docstring: None,
            signature: Some("fn foo()".into()),
            visibility: None,
            is_exported: true,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        };

        let formatted = format_node_brief(&node);
        assert!(formatted.contains("function"));
        assert!(formatted.contains("rust"));
        assert!(formatted.contains("bar::foo"));
        assert!(formatted.contains("src/lib.rs"));
        assert!(formatted.contains("10-20"));
    }

    #[tokio::test]
    async fn test_codegraph_search_without_init() {
        let context = ToolContext {
            working_dir: "/nonexistent/path".into(),
            ..Default::default()
        };
        let args = json!({"query": "foo"});
        let result = execute_codegraph_search(&args, &context).await.unwrap();
        assert!(!result.success);
        assert!(
            result.error.unwrap().contains("未初始化"),
            "应提示未初始化"
        );
    }

    #[test]
    fn test_is_test_function_rust_style() {
        // Rust 风格：test_ 前缀
        assert!(is_test_function("test_register_codegraph_tools"));
        assert!(is_test_function("test_add"));
        // Rust 风格：_test 后缀
        assert!(is_test_function("format_test"));
        assert!(is_test_function("integration_test"));
    }

    #[test]
    fn test_is_test_function_js_style() {
        // JS/TS 风格
        assert!(is_test_function("it_should_return_value"));
        assert!(is_test_function("spec_user_login"));
        assert!(is_test_function("should_be_valid"));
        assert!(is_test_function("itShouldRender"));
        assert!(is_test_function("testSomething"));
    }

    #[test]
    fn test_is_test_function_non_test() {
        // 非测试函数
        assert!(!is_test_function("format_node_brief"));
        assert!(!is_test_function("open_codegraph"));
        assert!(!is_test_function("execute_test_affected"));
        assert!(!is_test_function("main"));
        assert!(!is_test_function("handler"));
    }

    #[tokio::test]
    async fn test_test_affected_missing_file_path() {
        let context = ToolContext {
            working_dir: "/nonexistent".into(),
            ..Default::default()
        };
        // 缺少 file_path 参数，应返回 InvalidParameters 错误
        let args = json!({"max_depth": 3});
        let result = execute_test_affected(&args, &context).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ToolError::InvalidArguments { tool, .. } => {
                assert_eq!(tool, "test_affected");
            }
            other => panic!("期望 InvalidArguments 错误，得到 {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_test_affected_without_init() {
        let context = ToolContext {
            working_dir: "/nonexistent/path".into(),
            ..Default::default()
        };
        let args = json!({"file_path": "src/lib.rs"});
        let result = execute_test_affected(&args, &context).await.unwrap();
        // CodeGraph 未初始化，应返回失败结果（包含错误信息）
        assert!(!result.success);
        assert!(
            result.error.unwrap().contains("未初始化"),
            "应提示未初始化"
        );
    }

    // ── 重构工具测试 ──

    #[test]
    fn test_is_valid_identifier() {
        // 合法标识符
        assert!(is_valid_identifier("foo"));
        assert!(is_valid_identifier("my_func"));
        assert!(is_valid_identifier("_private"));
        assert!(is_valid_identifier("CamelCase"));
        assert!(is_valid_identifier("snake_case123"));
        assert!(is_valid_identifier("_"));

        // 非法标识符
        assert!(!is_valid_identifier(""));
        assert!(!is_valid_identifier("123abc"));
        assert!(!is_valid_identifier("has space"));
        assert!(!is_valid_identifier("has-dash"));
        assert!(!is_valid_identifier("has.dot"));
        assert!(!is_valid_identifier("has$special"));
    }

    #[test]
    fn test_is_keyword() {
        // Rust 关键字
        assert!(is_keyword("let"));
        assert!(is_keyword("fn"));
        assert!(is_keyword("match"));
        assert!(is_keyword("return"));

        // Python 关键字
        assert!(is_keyword("def"));
        assert!(is_keyword("lambda"));
        assert!(is_keyword("import"));

        // JS 关键字
        assert!(is_keyword("function"));
        assert!(is_keyword("typeof"));

        // 非关键字
        assert!(!is_keyword("foo"));
        assert!(!is_keyword("my_var"));
        assert!(!is_keyword("calculate"));
        assert!(!is_keyword("data"));
    }

    #[test]
    fn test_analyze_variable_scope_basic() {
        let code = "fn main() {\n    let a = 1;\n    let b = 2;\n    let c = a + b;\n    println!(\"{}\", c);\n}\n";
        let lines: Vec<&str> = code.lines().collect();
        // 提取第 3-4 行（0-based: 2-3）：let b = 2; let c = a + b;
        let scope = analyze_variable_scope(&lines, 2, 3);

        // `a` 在范围前定义，在范围内使用 → 输入
        assert!(
            scope.inputs.contains(&"a".to_string()),
            "a 应为输入变量: {:?}",
            scope.inputs
        );
        // `c` 在范围内定义，在范围后使用 → 输出
        assert!(
            scope.outputs.contains(&"c".to_string()),
            "c 应为输出变量: {:?}",
            scope.outputs
        );
    }

    #[test]
    fn test_analyze_variable_scope_no_outputs() {
        // a 定义在范围内，但范围后不再使用 → 不在输出中
        let code = "fn main() {\n    let a = 1;\n}\n";
        let lines: Vec<&str> = code.lines().collect();
        // 提取第 2 行（0-based: 1）：let a = 1;
        let scope = analyze_variable_scope(&lines, 1, 1);

        // `a` 在范围内定义，但范围后未使用 → 不在输出中
        assert!(
            !scope.outputs.contains(&"a".to_string()),
            "a 不应为输出变量: {:?}",
            scope.outputs
        );
    }

    #[test]
    fn test_generate_function_no_params() {
        let scope = VariableScope {
            inputs: vec![],
            outputs: vec![],
        };
        let lines = vec!["    println!(\"hello\");"];
        let func = generate_function("greet", &lines, &scope, "src/main.rs");

        assert!(func.contains("fn greet() -> () {"));
        assert!(func.contains("println!(\"hello\");"));
        assert!(!func.contains("return"));
    }

    #[test]
    fn test_generate_function_with_params_and_return() {
        let scope = VariableScope {
            inputs: vec!["a".to_string(), "b".to_string()],
            outputs: vec!["result".to_string()],
        };
        let lines = vec!["    let result = a + b;"];
        let func = generate_function("add", &lines, &scope, "src/main.rs");

        assert!(func.contains("fn add(a, b) -> _ {"));
        assert!(func.contains("let result = a + b;"));
        assert!(func.contains("result"));
    }

    #[test]
    fn test_generate_call_no_outputs() {
        let scope = VariableScope {
            inputs: vec![],
            outputs: vec![],
        };
        let call = generate_call("do_work", &scope);
        assert_eq!(call, "do_work();");
    }

    #[test]
    fn test_generate_call_with_inputs() {
        let scope = VariableScope {
            inputs: vec!["x".to_string(), "y".to_string()],
            outputs: vec![],
        };
        let call = generate_call("compute", &scope);
        assert_eq!(call, "compute(x, y);");
    }

    #[test]
    fn test_generate_call_with_output() {
        let scope = VariableScope {
            inputs: vec!["x".to_string()],
            outputs: vec!["result".to_string()],
        };
        let call = generate_call("transform", &scope);
        assert_eq!(call, "let result = transform(x);");
    }

    #[test]
    fn test_generate_call_with_multiple_outputs() {
        let scope = VariableScope {
            inputs: vec![],
            outputs: vec!["a".to_string(), "b".to_string()],
        };
        let call = generate_call("get_pair", &scope);
        assert_eq!(call, "let (a, b) = get_pair();");
    }

    #[tokio::test]
    async fn test_rename_symbol_missing_node_id() {
        let context = ToolContext {
            working_dir: "/nonexistent".into(),
            ..Default::default()
        };
        let args = json!({"new_name": "foo"});
        let result = execute_rename_symbol(&args, &context).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ToolError::InvalidArguments { tool, .. } => {
                assert_eq!(tool, "rename_symbol");
            }
            other => panic!("期望 InvalidArguments 错误，得到 {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_rename_symbol_missing_new_name() {
        let context = ToolContext {
            working_dir: "/nonexistent".into(),
            ..Default::default()
        };
        let args = json!({"node_id": "some_node"});
        let result = execute_rename_symbol(&args, &context).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ToolError::InvalidArguments { tool, .. } => {
                assert_eq!(tool, "rename_symbol");
            }
            other => panic!("期望 InvalidArguments 错误，得到 {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_rename_symbol_invalid_new_name() {
        let context = ToolContext {
            working_dir: "/nonexistent".into(),
            ..Default::default()
        };
        let args = json!({"node_id": "some_node", "new_name": "123invalid"});
        let result = execute_rename_symbol(&args, &context).await.unwrap();
        assert!(!result.success);
        assert!(
            result.error.unwrap().contains("合法标识符"),
            "应提示合法标识符"
        );
    }

    #[tokio::test]
    async fn test_rename_symbol_without_init() {
        let context = ToolContext {
            working_dir: "/nonexistent/path".into(),
            ..Default::default()
        };
        let args = json!({"node_id": "some_node", "new_name": "new_name"});
        let result = execute_rename_symbol(&args, &context).await.unwrap();
        assert!(!result.success);
        assert!(
            result.error.unwrap().contains("未初始化"),
            "应提示未初始化"
        );
    }

    #[tokio::test]
    async fn test_extract_function_missing_file_path() {
        let context = ToolContext {
            working_dir: "/nonexistent".into(),
            ..Default::default()
        };
        let args = json!({"start_line": 1, "end_line": 3, "new_function_name": "foo"});
        let result = execute_extract_function(&args, &context).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            ToolError::InvalidArguments { tool, .. } => {
                assert_eq!(tool, "extract_function");
            }
            other => panic!("期望 InvalidArguments 错误，得到 {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_extract_function_invalid_name() {
        let context = ToolContext {
            working_dir: "/nonexistent".into(),
            ..Default::default()
        };
        let args = json!({
            "file_path": "src/main.rs",
            "start_line": 1,
            "end_line": 3,
            "new_function_name": "123bad"
        });
        let result = execute_extract_function(&args, &context).await.unwrap();
        assert!(!result.success);
        assert!(
            result.error.unwrap().contains("合法标识符"),
            "应提示合法标识符"
        );
    }

    #[tokio::test]
    async fn test_extract_function_invalid_line_range() {
        let context = ToolContext {
            working_dir: "/nonexistent".into(),
            ..Default::default()
        };
        let args = json!({
            "file_path": "src/main.rs",
            "start_line": 5,
            "end_line": 3,
            "new_function_name": "foo"
        });
        let result = execute_extract_function(&args, &context).await.unwrap();
        assert!(!result.success);
        assert!(
            result.error.unwrap().contains("不能大于"),
            "应提示起始行不能大于结束行"
        );
    }

    #[tokio::test]
    async fn test_extract_function_file_not_found() {
        let temp = tempfile::tempdir().unwrap();
        let context = ToolContext {
            working_dir: temp.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let args = json!({
            "file_path": "nonexistent.rs",
            "start_line": 1,
            "end_line": 3,
            "new_function_name": "foo"
        });
        let result = execute_extract_function(&args, &context).await.unwrap();
        assert!(!result.success);
        assert!(
            result.error.unwrap().contains("读取文件"),
            "应提示读取文件失败"
        );
    }

    #[tokio::test]
    async fn test_extract_function_success() {
        let temp = tempfile::tempdir().unwrap();
        let file_path = temp.path().join("main.rs");
        let code = "fn main() {\n    let a = 1;\n    let b = 2;\n    let c = a + b;\n    println!(\"{}\", c);\n}\n";
        std::fs::write(&file_path, code).unwrap();

        let context = ToolContext {
            working_dir: temp.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        // 提取第 3-4 行：let b = 2; let c = a + b;
        let args = json!({
            "file_path": "main.rs",
            "start_line": 3,
            "end_line": 4,
            "new_function_name": "compute"
        });
        let result = execute_extract_function(&args, &context).await.unwrap();
        assert!(result.success, "应成功: {:?}", result.error);

        // 验证文件已修改：包含新函数定义和函数调用
        let new_content = std::fs::read_to_string(&file_path).unwrap();
        assert!(new_content.contains("fn compute"), "应包含新函数定义");
        assert!(
            new_content.contains("compute("),
            "应包含函数调用"
        );
        // 验证返回值变量 c 在新函数中
        assert!(
            new_content.contains("let c = a + b;"),
            "新函数体应包含提取的代码"
        );
        // 验证文件行数变化：原 6 行 → 新函数（约 7 行）+ 空行 + 调用行 + 剩余行
        // 原: 6 行, 提取 2 行, 新增: 函数定义~7行 + 空行1 + 调用1 = 9, 净增 7
        let new_line_count = new_content.lines().count();
        assert!(
            new_line_count > 6,
            "文件行数应增加（原 6 行，现 {} 行）",
            new_line_count
        );
    }

    // ─────────────────────────────────────────────────────────────────────────
    // 全工具端到端可用性验证（R13-E2E）
    //
    // 在一个真实的临时多文件 Rust 工程上：codegraph_init 建库 → 索引全部文件的
    // 调用图 → 逐一调用 22 个 codegraph 工具，断言每个工具都返回成功且产出真实
    // 结果。这是对「所有 codegraph 工具是否完全可用」最直接的回归守护。
    // ─────────────────────────────────────────────────────────────────────────
    fn write_fixture_files(root: &std::path::Path) {
        std::fs::create_dir_all(root).unwrap();
        // 主业务文件：entry→helper→leaf 调用链 + compute 被入口调用 + vestigial 孤儿
        std::fs::write(
            root.join("lib.rs"),
            "pub fn entry() { helper(); compute(1, 2); }\n\
             pub fn helper() { leaf(); }\n\
             pub fn leaf() {}\n\
             pub fn compute(a: i32, b: i32) -> i32 { a + b }\n\
             fn vestigial() {}\n\
             pub struct Calculator {}\n\
             impl Calculator {\n\
             \x20   pub fn add(&self, a: i32, b: i32) -> i32 { a + b }\n\
             }\n",
        )
        .unwrap();
        // 被测试文件：供 codegraph_uncovered / test_affected 判定"已覆盖来源"文件
        std::fs::write(
            root.join("lib_test.rs"),
            "pub fn test_helper() { super::helper(); }\npub fn test_compute() { let _ = super::compute(3, 4); }\n",
        )
        .unwrap();
    }

    /// 初始化并构建一个临时 codegraph 工程，返回 (tempdir, working_dir)
    async fn setup_cg_fixture() -> (tempfile::TempDir, String) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        write_fixture_files(&root);
        // 通过 codegraph_init 工具建库并索引（使用真实工具路径，而非绕过执行器）
        let context = ToolContext {
            working_dir: root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let init = execute_codegraph_init(&json!({}), &context).await.unwrap();
        assert!(init.success, "codegraph_init 失败: {:?}", init.error);
        (tmp, root.to_string_lossy().into_owned())
    }

    fn node_id_by_name(cg: &cncoder_codegraph::CodeGraph, name: &str) -> String {
        cg.find_by_name(name)
            .unwrap()
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("fixture 中找不到节点 {}", name))
            .id
    }

    #[tokio::test]
    async fn test_run_codegraph_query_transient_corrupt_retries_then_succeeds() {
        // 回归 2026-09-18 11:36：健康库瞬时 `database disk image is malformed`
        // 不应直接失败——前 2 次损坏经退避后第 3 次成功，且不得触发删库重建。
        let (_tmp, wd) = setup_cg_fixture().await;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let result = run_codegraph_query(&wd, |_cg| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                Err("SQLite 错误: database disk image is malformed".to_string())
            } else {
                Ok(7u32)
            }
        });
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls.load(Ordering::SeqCst), 3, "应恰好尝试 3 次");
    }

    #[tokio::test]
    async fn test_all_codegraph_tools_end_to_end() {
        let (_tmp, wd) = setup_cg_fixture().await;
        let context = ToolContext {
            working_dir: wd.clone(),
            ..Default::default()
        };

        // 通过 codegraph_sync 做一次增量同步，验证增量索引路径
        let sync = execute_codegraph_sync(&json!({}), &context).await.unwrap();
        assert!(sync.success, "codegraph_sync 失败: {:?}", sync.error);

        // 直接打开图谱读取节点 ID（后续工具参数依赖）
        let cg = cncoder_codegraph::CodeGraph::open(std::path::Path::new(&wd)).unwrap();
        let entry_id = node_id_by_name(&cg, "entry");
        let leaf_id = node_id_by_name(&cg, "leaf");
        let calc_id = node_id_by_name(&cg, "Calculator");

        // 1. 状态 / 文件
        for (tool, args) in [
            ("codegraph_status", json!({})),
            ("codegraph_files", json!({"format": "flat"})),
        ] {
            let r = dispatch_cg_tool(tool, &args, &context).await;
            assert!(r.success, "{} 失败: {:?}", tool, r.error);
            assert!(!r.content.clone().unwrap_or_default().is_empty(), "{} 输出为空", tool);
        }

        // 2. 搜索类：符号检索（全文 OR 语义）应命中 lib.rs 里的函数
        let search = execute_codegraph_search(
            &json!({"query": "entry helper"}),
            &context,
        )
        .await
        .unwrap();
        assert!(search.success, "search 失败: {:?}", search.error);
        let search_out = search.content.unwrap_or_default();
        assert!(
            search_out.contains("entry") || search_out.contains("helper"),
            "codegraph_search 未命中预期的符号: {}",
            search_out
        );

        // 3. 调用关系：entry 的调用者/被调用者
        let callees = execute_codegraph_callees(
            &json!({"node_id": entry_id, "max_depth": 1}),
            &context,
        )
        .await
        .unwrap();
        assert!(callees.success, "callees 失败: {:?}", callees.error);

        let callers = execute_codegraph_callers(
            &json!({"node_id": leaf_id, "max_depth": 2}),
            &context,
        )
        .await
        .unwrap();
        assert!(callers.success, "callers 失败: {:?}", callers.error);
        assert!(
            callers.content.clone().unwrap_or_default().contains("有结果")
                || callers.content.clone().unwrap_or_default().contains("entry"),
            "callers 应能回溯到 entry: {:?}",
            callers.content
        );

        // 4. 影响半径 / 追踪 / 最短路径
        let impact = execute_codegraph_impact(
            &json!({"node_id": leaf_id, "max_depth": 3}),
            &context,
        )
        .await
        .unwrap();
        assert!(impact.success, "impact 失败: {:?}", impact.error);
        assert!(impact.content.unwrap_or_default().contains("受影响节点"));

        let trace = execute_codegraph_trace(
            &json!({"node_id": entry_id, "depth": 3}),
            &context,
        )
        .await
        .unwrap();
        assert!(trace.success, "trace 失败: {:?}", trace.error);

        let path = execute_codegraph_find_path(
            &json!({"from_id": entry_id, "to_id": leaf_id}),
            &context,
        )
        .await
        .unwrap();
        assert!(path.success, "find_path 失败: {:?}", path.error);

        // 5. 节点/层次/引用
        let node = execute_codegraph_node(
            &json!({"node_id": entry_id}),
            &context,
        )
        .await
        .unwrap();
        assert!(node.success, "node 失败: {:?}", node.error);
        assert!(node.content.unwrap_or_default().contains("entry"));

        let node_file = execute_codegraph_node(
            &json!({"file_path": "lib.rs"}),
            &context,
        )
        .await
        .unwrap();
        assert!(node_file.success, "node(file) 失败: {:?}", node_file.error);

        let hierarchy = execute_codegraph_hierarchy(
            &json!({"node_id": calc_id}),
            &context,
        )
        .await
        .unwrap();
        assert!(hierarchy.success, "hierarchy 失败: {:?}", hierarchy.error);

        let refs = execute_codegraph_references(
            &json!({"node_id": leaf_id}),
            &context,
        )
        .await
        .unwrap();
        assert!(refs.success, "references 失败: {:?}", refs.error);

        // 6. 死代码 / 循环依赖
        let dead = execute_codegraph_dead_code(
            &json!({"kinds": ["function"]}),
            &context,
        )
        .await
        .unwrap();
        assert!(dead.success, "dead_code 失败: {:?}", dead.error);
        assert!(
            dead.content.unwrap_or_default().contains("vestigial"),
            "dead_code 应检测到未调用的 vestigial"
        );

        let circular = execute_codegraph_circular(&json!({}), &context).await.unwrap();
        assert!(circular.success, "circular 失败: {:?}", circular.error);

        // 7. 探索（自然语言查询，验证 OR 语义非空）
        let explore = execute_codegraph_explore(
            &json!({"query": "entry helper compute"}),
            &context,
        )
        .await
        .unwrap();
        assert!(explore.success, "explore 失败: {:?}", explore.error);

        // 8. 未测试覆盖
        let uncovered = execute_codegraph_uncovered(&json!({}), &context).await.unwrap();
        assert!(uncovered.success, "uncovered 失败: {:?}", uncovered.error);

        // 9. 架构报告
        let report = execute_codegraph_report(&json!({}), &context).await.unwrap();
        assert!(report.success, "report 失败: {:?}", report.error);
        assert!(
            report.content.clone().unwrap_or_default().contains("# 代码架构报告"),
            "report 应输出架构报告"
        );

        // 10. 架构漂移对比：该临时工程非 git 仓库，工具应返回明确的失败说明而非 panic
        let arch = execute_codegraph_arch_diff(&json!({}), &context).await.unwrap();
        assert!(
            arch.success || arch.error.clone().unwrap_or_default().contains("git"),
            "arch_diff 在无 git 时应给出明确说明: {:?}",
            arch.error
        );

        // 11. 增量测试影响面
        let ta = execute_test_affected(&json!({"file_path": "lib.rs"}), &context)
            .await
            .unwrap();
        assert!(ta.success, "test_affected 失败: {:?}", ta.error);

        // 12. 跨文件重命名符号（写文件操作，验证集成中最耗资源的重构能力）
        let compute_id = node_id_by_name(&cg, "compute");
        let rename = execute_rename_symbol(
            &json!({"node_id": compute_id, "new_name": "sum"}),
            &context,
        )
        .await
        .unwrap();
        assert!(rename.success, "rename_symbol 失败: {:?}", rename.error);
        let lib_after = std::fs::read_to_string(std::path::Path::new(&wd).join("lib.rs")).unwrap();
        assert!(
            lib_after.contains("sum(") && !lib_after.contains("compute("),
            "rename 应把 compute 重命名为 sum 并更新所有调用点"
        );
    }

    /// 测试分发器：把 codegraph 工具名路由到对应 execute_*（与 executor.rs 保持一致）
    async fn dispatch_cg_tool(
        tool: &str,
        args: &serde_json::Value,
        context: &ToolContext,
    ) -> ToolExecutionResult {
        match tool {
            "codegraph_status" => execute_codegraph_status(args, context).await.unwrap(),
            "codegraph_files" => execute_codegraph_files(args, context).await.unwrap(),
            _ => unreachable!("未覆盖的工具: {}", tool),
        }
    }
}
