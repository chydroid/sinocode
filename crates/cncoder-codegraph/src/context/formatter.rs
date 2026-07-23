//! 上下文格式化器
//!
//! 对应 codegraph 的 src/context/formatter.ts
//!
//! 将 [`TaskContext`] 格式化为 Markdown 或 JSON，供 Claude 等下游消费者使用。

use std::collections::BTreeMap;

use crate::types::{Edge, EdgeKind, Node, Subgraph, TaskContext};

/// 判断文件路径是否看起来像自动生成的源文件（.pb.go / mocks / protobuf scaffolding）
///
/// 移植自 codegraph 的 `isGeneratedFile`。生成文件在上下文中排在最后，
/// 避免把 protobuf 脚手架放在手工实现前面。
fn is_generated_file(file_path: &str) -> bool {
    let p = file_path.to_lowercase();
    p.ends_with(".pb.go")
        || p.ends_with(".pulsar.go")
        || p.ends_with("_generated.go")
        || p.ends_with(".gen.ts")
        || p.ends_with(".gen.js")
        || p.contains("/mocks/")
        || p.contains("\\mocks\\")
        || p.ends_with(".pb.ts")
        || p.ends_with(".pb.js")
}

/// 截断字符串到指定字节长度（带省略号）
//
// R13-F10: 按字节安全截断（回退到 is_char_boundary），避免 CJK 文本
// 用 chars().take() 按字符截取导致实际字节数达 max_len * 3。
fn truncate(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        return s.to_string();
    }
    if max_len < 3 {
        // 极小限制时按字符截取，避免在多字节字符中间切断
        return s.chars().take(max_len).collect();
    }
    let mut end = max_len.saturating_sub(3);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

/// 将 TaskContext 格式化为紧凑的 Markdown 文档
///
/// 输出结构：
/// 1. 头部（查询）
/// 2. 入口点（按生成文件排在后面的顺序）
/// 3. 相关符号（按文件分组，最多 10 个）
/// 4. 代码块（仅入口点，非生成文件优先）
pub fn format_context_as_markdown(context: &TaskContext) -> String {
    let mut lines: Vec<String> = Vec::new();

    // 头部
    lines.push("## Code Context\n".to_string());
    lines.push(format!("**Query:** {}\n", context.query));

    // 入口点（生成文件排在后面）
    let mut ordered_entries: Vec<&Node> = context.entry_points.iter().collect();
    ordered_entries.sort_by_key(|n| if is_generated_file(&n.file_path) { 1 } else { 0 });

    if !ordered_entries.is_empty() {
        lines.push("### Entry Points\n".to_string());
        for node in &ordered_entries {
            let location = if node.start_line > 0 {
                format!(":{}", node.start_line)
            } else {
                String::new()
            };
            lines.push(format!(
                "- **{}** ({}) - {}{}",
                node.name,
                node.kind.as_str(),
                node.file_path,
                location
            ));
            if let Some(sig) = &node.signature {
                lines.push(format!("  `{}`", sig));
            }
        }
        lines.push(String::new());
    }

    // 相关符号：去除入口点，去除生成文件，最多 10 个
    let entry_ids: std::collections::HashSet<&str> =
        context.entry_points.iter().map(|n| n.id.as_str()).collect();

    let other_symbols: Vec<&Node> = context
        .subgraph
        .nodes
        .values()
        .filter(|n| !entry_ids.contains(n.id.as_str()))
        .filter(|n| !is_generated_file(&n.file_path))
        .take(10)
        .collect();

    if !other_symbols.is_empty() {
        lines.push("### Related Symbols\n".to_string());
        // 按文件分组
        let mut by_file: BTreeMap<&str, Vec<&Node>> = BTreeMap::new();
        for node in &other_symbols {
            by_file.entry(node.file_path.as_str()).or_default().push(*node);
        }
        for (file, nodes) in by_file {
            let list: Vec<String> = nodes
                .iter()
                .map(|n| format!("{}:{}", n.name, n.start_line))
                .collect();
            lines.push(format!("- {}: {}", file, list.join(", ")));
        }
        lines.push(String::new());
    }

    // 代码块
    if !context.code_blocks.is_empty() {
        let mut ordered_blocks = context.code_blocks.clone();
        ordered_blocks.sort_by_key(|b| if is_generated_file(&b.file_path) { 1 } else { 0 });
        lines.push("### Code\n".to_string());
        for block in &ordered_blocks {
            let node_name = block
                .node
                .as_ref()
                .map(|n| n.name.clone())
                .unwrap_or_else(|| "Unknown".to_string());
            lines.push(format!(
                "#### {} ({}:{})\n",
                node_name, block.file_path, block.start_line
            ));
            lines.push(format!("```{}", block.language));
            lines.push(block.content.clone());
            lines.push("```\n".to_string());
        }
    }

    // 调用路径段（从子图的 calls 边派生）
    let call_paths = build_call_paths_section(&context.subgraph);
    if !call_paths.is_empty() {
        lines.push(call_paths);
    }

    lines.join("\n")
}

/// 从子图的 `calls` 边中提取短调用链（≥3 个节点）
///
/// 在内存中从 calls 边构建邻接表，DFS 搜索长度 3..=6 的链。
/// 仅保留连接两个及以上根节点的链（避免跑题）。
fn build_call_paths_section(subgraph: &Subgraph) -> String {
    use std::collections::HashMap;

    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &subgraph.edges {
        if e.kind != EdgeKind::Calls {
            continue;
        }
        if !subgraph.nodes.contains_key(&e.source) || !subgraph.nodes.contains_key(&e.target) {
            continue;
        }
        adj.entry(e.source.as_str()).or_default().push(e.target.as_str());
    }
    if adj.is_empty() {
        return String::new();
    }

    const MAX_HOPS: usize = 6;
    let mut chains: Vec<Vec<String>> = Vec::new();
    let mut budget: i64 = 2000;

    // 根节点优先作为起点
    let starts: Vec<&str> = if !subgraph.roots.is_empty() {
        subgraph
            .roots
            .iter()
            .filter(|r| adj.contains_key(r.as_str()))
            .map(|s| s.as_str())
            .take(5)
            .collect()
    } else {
        adj.keys().copied().take(5).collect()
    };

    fn dfs(
        adj: &HashMap<&str, Vec<&str>>,
        id: &str,
        path: &mut Vec<String>,
        seen: &mut std::collections::HashSet<String>,
        chains: &mut Vec<Vec<String>>,
        budget: &mut i64,
    ) {
        if *budget <= 0 {
            return;
        }
        *budget -= 1;
        let next: Vec<&str> = adj
            .get(id)
            .map(|v| v.iter().copied().filter(|t| !seen.contains(*t)).collect())
            .unwrap_or_default();
        if next.is_empty() || path.len() >= MAX_HOPS {
            if path.len() >= 3 {
                chains.push(path.clone());
            }
            return;
        }
        for t in next {
            seen.insert(t.to_string());
            path.push(t.to_string());
            dfs(adj, t, path, seen, chains, budget);
            path.pop();
            seen.remove(t);
        }
    }

    for s in starts {
        let mut path = vec![s.to_string()];
        let mut seen = std::collections::HashSet::new();
        seen.insert(s.to_string());
        dfs(&adj, s, &mut path, &mut seen, &mut chains, &mut budget);
    }

    if chains.is_empty() {
        return String::new();
    }

    // 根节点集合
    let root_set: std::collections::HashSet<&str> =
        subgraph.roots.iter().map(|s| s.as_str()).collect();

    // 仅保留连接 ≥2 个根节点的链
    let filtered: Vec<&Vec<String>> = chains
        .iter()
        .filter(|c| {
            let roots_in_chain = c.iter().filter(|n| root_set.contains(n.as_str())).count();
            roots_in_chain >= 2
        })
        .take(5)
        .collect();

    if filtered.is_empty() {
        return String::new();
    }

    let mut lines = Vec::new();
    lines.push("### Call Paths\n".to_string());
    for chain in filtered {
        let names: Vec<String> = chain
            .iter()
            .map(|id| {
                subgraph
                    .nodes
                    .get(id)
                    .map(|n| n.name.clone())
                    .unwrap_or_else(|| "unknown".to_string())
            })
            .collect();
        lines.push(format!("- {}", names.join(" → ")));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// 将 TaskContext 格式化为 JSON
pub fn format_context_as_json(context: &TaskContext) -> String {
    let serializable = serde_json::json!({
        "query": context.query,
        "summary": context.summary,
        "entryPoints": context.entry_points.iter().map(serialize_node).collect::<Vec<_>>(),
        "nodes": context.subgraph.nodes.values().map(serialize_node).collect::<Vec<_>>(),
        "edges": context.subgraph.edges.iter().map(serialize_edge).collect::<Vec<_>>(),
        "codeBlocks": context.code_blocks.iter().map(|b| serde_json::json!({
            "filePath": b.file_path,
            "startLine": b.start_line,
            "endLine": b.end_line,
            "language": b.language,
            "content": b.content,
            "nodeName": b.node.as_ref().map(|n| n.name.clone()),
            "nodeKind": b.node.as_ref().map(|n| n.kind.as_str()),
        })).collect::<Vec<_>>(),
        "relatedFiles": context.related_files,
        "stats": serde_json::json!({
            "nodeCount": context.stats.node_count,
            "edgeCount": context.stats.edge_count,
            "fileCount": context.stats.file_count,
            "codeBlockCount": context.stats.code_block_count,
            "totalCodeSize": context.stats.total_code_size,
        }),
    });
    serde_json::to_string_pretty(&serializable).unwrap_or_else(|_| "{}".to_string())
}

/// 将子图格式化为 ASCII 树
pub fn format_subgraph_tree(subgraph: &Subgraph, entry_points: &[Node]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut printed: std::collections::HashSet<String> = std::collections::HashSet::new();

    // 构建出边邻接表
    let mut outgoing: std::collections::HashMap<&str, Vec<&Edge>> = std::collections::HashMap::new();
    for e in &subgraph.edges {
        outgoing.entry(e.source.as_str()).or_default().push(e);
    }

    for entry in entry_points {
        format_node_tree(entry, subgraph, &outgoing, &mut printed, &mut lines, 0, "");
        lines.push(String::new());
    }

    // 未达节点
    let remaining: Vec<&Node> = subgraph
        .nodes
        .values()
        .filter(|n| !printed.contains(&n.id))
        .collect();

    if !remaining.is_empty() && remaining.len() <= 10 {
        lines.push("Other relevant symbols:".to_string());
        for node in remaining {
            let location = if node.start_line > 0 {
                format!(":{}", node.start_line)
            } else {
                String::new()
            };
            lines.push(format!(
                "  {}: {} ({}){}",
                node.kind.as_str(),
                node.name,
                node.file_path,
                location
            ));
        }
    } else if remaining.len() > 10 {
        lines.push(format!("... and {} more related symbols", remaining.len()));
    }

    lines.join("\n").trim().to_string()
}

fn format_node_tree(
    node: &Node,
    subgraph: &Subgraph,
    outgoing: &std::collections::HashMap<&str, Vec<&Edge>>,
    printed: &mut std::collections::HashSet<String>,
    lines: &mut Vec<String>,
    depth: usize,
    prefix: &str,
) {
    if printed.contains(&node.id) {
        return;
    }
    printed.insert(node.id.clone());

    let location = if node.start_line > 0 {
        format!(":{}", node.start_line)
    } else {
        String::new()
    };
    let signature = node
        .signature
        .as_ref()
        .map(|s| format!(" - {}", truncate(s, 50)))
        .unwrap_or_default();
    lines.push(format!(
        "{}{}: {} ({}){}{}",
        prefix,
        node.kind.as_str(),
        node.name,
        node.file_path,
        location,
        signature
    ));

    let edges = outgoing.get(node.id.as_str()).cloned().unwrap_or_default();
    let significant: Vec<&Edge> = edges
        .iter()
        .copied()
        .filter(|e| matches!(e.kind, EdgeKind::Calls | EdgeKind::Extends | EdgeKind::Implements | EdgeKind::Imports | EdgeKind::References))
        .collect();

    // 按 kind 分组
    let mut by_kind: BTreeMap<&str, Vec<&Edge>> = BTreeMap::new();
    for e in &significant {
        by_kind.entry(e.kind.as_str()).or_default().push(*e);
    }

    let new_prefix = format!("{}  ", prefix);
    for (kind, kind_edges) in by_kind {
        if kind_edges.len() > 3 {
            let names: Vec<String> = kind_edges
                .iter()
                .take(3)
                .map(|e| {
                    subgraph
                        .nodes
                        .get(&e.target)
                        .map(|n| n.name.clone())
                        .unwrap_or_else(|| "unknown".to_string())
                })
                .collect();
            lines.push(format!(
                "{}├── {}: {} and {} more",
                new_prefix,
                kind,
                names.join(", "),
                kind_edges.len() - 3
            ));
        } else {
            for (i, edge) in kind_edges.iter().enumerate() {
                let target_name = subgraph
                    .nodes
                    .get(&edge.target)
                    .map(|n| n.name.clone())
                    .unwrap_or_else(|| "unknown".to_string());
                let connector = if i == kind_edges.len() - 1 {
                    "└──"
                } else {
                    "├──"
                };
                lines.push(format!("{}{} {} → {}", new_prefix, connector, kind, target_name));
            }
        }
    }

    // 递归直接连接的节点（限深度 1）
    if depth < 1 {
        for edge in significant.iter().take(3) {
            if let Some(target) = subgraph.nodes.get(&edge.target) {
                if !printed.contains(&target.id) {
                    format_node_tree(target, subgraph, outgoing, printed, lines, depth + 1, &new_prefix);
                }
            }
        }
    }
}

fn serialize_node(node: &Node) -> serde_json::Value {
    serde_json::json!({
        "id": node.id,
        "kind": node.kind.as_str(),
        "name": node.name,
        "qualifiedName": node.qualified_name,
        "filePath": node.file_path,
        "language": node.language.as_str(),
        "startLine": node.start_line,
        "endLine": node.end_line,
        "signature": node.signature,
        "docstring": node.docstring,
        "visibility": node.visibility.map(|v| v.as_str()),
        "isExported": node.is_exported,
        "isAsync": node.is_async,
        "isStatic": node.is_static,
    })
}

fn serialize_edge(edge: &Edge) -> serde_json::Value {
    serde_json::json!({
        "source": edge.source,
        "target": edge.target,
        "kind": edge.kind.as_str(),
        "line": edge.line,
        "column": edge.column,
    })
}
