//! 图查询管理器
//!
//! 对应 codegraph 的 src/graph/queries.ts
//!
//! 在 GraphTraverser 之上提供高层查询：节点上下文、文件依赖、循环依赖检测、
//! 死代码检测、模块结构、节点指标等。

use std::collections::{HashMap, HashSet};

use crate::db::queries::QueryBuilder;
use crate::error::{CodeGraphError, CodeGraphResult};
use crate::graph::traversal::GraphTraverser;
use crate::types::{
    Context, EdgeKind, Node, NodeEdgePair, NodeKind, NodeMetrics, Subgraph,
};

/// 图查询管理器
///
/// 对应 codegraph 的 `GraphQueryManager` 类。组合 `QueryBuilder` 与 `GraphTraverser`，
/// 提供面向上层应用的高层查询接口。
pub struct GraphQueryManager<'a> {
    queries: &'a QueryBuilder<'a>,
    traverser: GraphTraverser<'a>,
}

impl<'a> GraphQueryManager<'a> {
    /// 创建新的图查询管理器
    pub fn new(queries: &'a QueryBuilder<'a>) -> Self {
        let traverser = GraphTraverser::new(queries);
        Self {
            queries,
            traverser,
        }
    }

    /// 获取底层遍历器
    pub fn traverser(&self) -> &GraphTraverser<'a> {
        &self.traverser
    }

    /// 获取节点的完整上下文
    ///
    /// 返回焦点节点及其祖先、子节点、入边/出边引用、类型信息、文件导入。
    pub fn get_context(&self, node_id: &str) -> CodeGraphResult<Context> {
        let focal = self
            .queries
            .get_node_by_id(node_id)?
            .ok_or_else(|| CodeGraphError::NodeNotFound(node_id.to_string()))?;

        let ancestors = self.traverser.get_ancestors(node_id)?;
        let children = self.traverser.get_children(node_id)?;

        // 入边引用（排除 contains，已在 ancestors 中）
        let incoming_edges = self.queries.get_incoming_edges(node_id, None)?;
        let incoming_source_ids: Vec<String> =
            incoming_edges.iter().map(|e| e.source.clone()).collect();
        let incoming_nodes = self.queries.get_nodes_by_ids(&incoming_source_ids)?;
        let mut incoming_refs = Vec::new();
        for edge in incoming_edges {
            if edge.kind == EdgeKind::Contains {
                continue;
            }
            if let Some(node) = incoming_nodes.get(&edge.source).cloned() {
                incoming_refs.push(NodeEdgePair { node, edge });
            }
        }

        // 出边引用（排除 contains，已在 children 中）
        let outgoing_edges = self.queries.get_outgoing_edges(node_id, None)?;
        let outgoing_target_ids: Vec<String> =
            outgoing_edges.iter().map(|e| e.target.clone()).collect();
        let outgoing_nodes = self.queries.get_nodes_by_ids(&outgoing_target_ids)?;
        let mut outgoing_refs = Vec::new();
        for edge in outgoing_edges {
            if edge.kind == EdgeKind::Contains {
                continue;
            }
            if let Some(node) = outgoing_nodes.get(&edge.target).cloned() {
                outgoing_refs.push(NodeEdgePair { node, edge });
            }
        }

        // 类型信息（type_of, returns 出边）
        let mut types: Vec<Node> = Vec::new();
        let mut seen_type_ids: HashSet<String> = HashSet::new();
        for kind in [EdgeKind::TypeOf, EdgeKind::Returns] {
            let type_edges = self.queries.get_outgoing_edges(node_id, Some(&[kind]))?;
            for edge in type_edges {
                if !seen_type_ids.contains(&edge.target) {
                    if let Some(type_node) = self.queries.get_node_by_id(&edge.target)? {
                        seen_type_ids.insert(type_node.id.clone());
                        types.push(type_node);
                    }
                }
            }
        }

        // 文件级导入
        let mut imports: Vec<Node> = Vec::new();
        if let Some(file_node) = ancestors.iter().find(|a| a.kind == NodeKind::File) {
            let import_edges =
                self.queries
                    .get_outgoing_edges(&file_node.id, Some(&[EdgeKind::Imports]))?;
            for edge in import_edges {
                if let Some(import_node) = self.queries.get_node_by_id(&edge.target)? {
                    imports.push(import_node);
                }
            }
        }

        Ok(Context {
            focal,
            ancestors,
            children,
            incoming_refs,
            outgoing_refs,
            types,
            imports,
        })
    }

    /// 获取文件的依赖文件列表
    pub fn get_file_dependencies(&self, file_path: &str) -> CodeGraphResult<Vec<String>> {
        self.queries.get_dependency_file_paths(file_path)
    }

    /// 获取依赖了指定文件的文件列表
    pub fn get_file_dependents(&self, file_path: &str) -> CodeGraphResult<Vec<String>> {
        self.queries.get_dependent_file_paths(file_path)
    }

    /// 获取文件导出的所有符号
    pub fn get_exported_symbols(&self, file_path: &str) -> CodeGraphResult<Vec<Node>> {
        let nodes = self.queries.get_nodes_by_file(file_path)?;
        Ok(nodes.into_iter().filter(|n| n.is_exported).collect())
    }

    /// 按限定名模式查找节点（支持 `*` 和 `?` 通配符）
    pub fn find_by_qualified_name(&self, pattern: &str) -> CodeGraphResult<Vec<Node>> {
        let regex = glob_to_regex(pattern);
        let kinds = [
            NodeKind::Class,
            NodeKind::Function,
            NodeKind::Method,
            NodeKind::Interface,
            NodeKind::TypeAlias,
            NodeKind::Variable,
            NodeKind::Constant,
        ];
        let mut result = Vec::new();
        for kind in kinds {
            let nodes = self.queries.get_nodes_by_kind(kind)?;
            for node in nodes {
                if regex.is_match(&node.qualified_name) {
                    result.push(node);
                }
            }
        }
        Ok(result)
    }

    /// 获取模块/目录结构（目录 → 文件列表）
    pub fn get_module_structure(&self) -> CodeGraphResult<HashMap<String, Vec<String>>> {
        let files = self.queries.get_all_files()?;
        let mut structure: HashMap<String, Vec<String>> = HashMap::new();
        for file in files {
            let parts: Vec<&str> = file.path.split('/').collect();
            let dir = if parts.len() > 1 {
                parts[..parts.len() - 1].join("/")
            } else {
                ".".to_string()
            };
            structure.entry(dir).or_default().push(file.path);
        }
        Ok(structure)
    }

    /// 检测循环依赖（文件级）
    ///
    /// 使用 DFS + 递归栈检测文件依赖图中的环。返回每个环的文件路径序列。
    pub fn find_circular_dependencies(&self) -> CodeGraphResult<Vec<Vec<String>>> {
        let files = self.queries.get_all_files()?;
        let mut cycles: Vec<Vec<String>> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut recursion_stack: HashSet<String> = HashSet::new();

        for file in &files {
            if !visited.contains(&file.path) {
                self.dfs_find_cycles(
                    &file.path,
                    &[],
                    &mut visited,
                    &mut recursion_stack,
                    &mut cycles,
                )?;
            }
        }

        Ok(cycles)
    }

    fn dfs_find_cycles(
        &self,
        file_path: &str,
        path: &[String],
        visited: &mut HashSet<String>,
        recursion_stack: &mut HashSet<String>,
        cycles: &mut Vec<Vec<String>>,
    ) -> CodeGraphResult<()> {
        if recursion_stack.contains(file_path) {
            // 找到环：从 path 中找到环的起点
            if let Some(cycle_start) = path.iter().position(|p| p == file_path) {
                cycles.push(path[cycle_start..].to_vec());
            }
            return Ok(());
        }
        if visited.contains(file_path) {
            return Ok(());
        }
        visited.insert(file_path.to_string());
        recursion_stack.insert(file_path.to_string());

        let deps = self.queries.get_dependency_file_paths(file_path)?;
        let mut new_path = path.to_vec();
        new_path.push(file_path.to_string());
        for dep in deps {
            self.dfs_find_cycles(&dep, &new_path, visited, recursion_stack, cycles)?;
        }

        recursion_stack.remove(file_path);
        Ok(())
    }

    /// 获取节点的复杂度指标
    pub fn get_node_metrics(&self, node_id: &str) -> CodeGraphResult<NodeMetrics> {
        let incoming = self.queries.get_incoming_edges(node_id, None)?;
        let outgoing = self.queries.get_outgoing_edges(node_id, None)?;

        let call_count = outgoing.iter().filter(|e| e.kind == EdgeKind::Calls).count();
        let caller_count = incoming.iter().filter(|e| e.kind == EdgeKind::Calls).count();
        let child_count = outgoing
            .iter()
            .filter(|e| e.kind == EdgeKind::Contains)
            .count();
        let ancestors = self.traverser.get_ancestors(node_id)?;

        Ok(NodeMetrics {
            incoming_edge_count: incoming.len(),
            outgoing_edge_count: outgoing.len(),
            call_count,
            caller_count,
            child_count,
            depth: ancestors.len(),
        })
    }

    /// 查找死代码（无入边引用的节点）
    ///
    /// 默认检查 function/method/class。跳过已导出符号（可能被外部使用）。
    pub fn find_dead_code(&self, kinds: &[NodeKind]) -> CodeGraphResult<Vec<Node>> {
        let target_kinds = if kinds.is_empty() {
            &[NodeKind::Function, NodeKind::Method, NodeKind::Class][..]
        } else {
            kinds
        };
        let mut dead_code = Vec::new();

        for kind in target_kinds {
            let nodes = self.queries.get_nodes_by_kind(*kind)?;
            for node in nodes {
                if node.is_exported {
                    continue;
                }
                let incoming = self.queries.get_incoming_edges(&node.id, None)?;
                let has_refs = incoming.iter().any(|e| e.kind != EdgeKind::Contains);
                if !has_refs {
                    dead_code.push(node);
                }
            }
        }

        Ok(dead_code)
    }

    /// 获取过滤后的子图
    ///
    /// 遍历所有节点，保留满足 `filter` 的节点。`include_edges=true` 时
    /// 同时保留匹配节点之间的边。
    pub fn get_filtered_subgraph<F>(
        &self,
        filter: F,
        include_edges: bool,
    ) -> CodeGraphResult<Subgraph>
    where
        F: Fn(&Node) -> bool,
    {
        let kinds = [
            NodeKind::File,
            NodeKind::Module,
            NodeKind::Class,
            NodeKind::Struct,
            NodeKind::Interface,
            NodeKind::Trait,
            NodeKind::Function,
            NodeKind::Method,
            NodeKind::Variable,
            NodeKind::Constant,
            NodeKind::Enum,
            NodeKind::TypeAlias,
        ];

        let mut nodes: HashMap<String, Node> = HashMap::new();
        for kind in kinds {
            let kind_nodes = self.queries.get_nodes_by_kind(kind)?;
            for node in kind_nodes {
                if filter(&node) {
                    nodes.insert(node.id.clone(), node);
                }
            }
        }

        let mut edges = Vec::new();
        if include_edges {
            let node_ids: Vec<String> = nodes.keys().cloned().collect();
            for node_id in &node_ids {
                let outgoing = self.queries.get_outgoing_edges(node_id, None)?;
                for edge in outgoing {
                    if nodes.contains_key(&edge.target) {
                        edges.push(edge);
                    }
                }
            }
        }

        Ok(Subgraph {
            nodes,
            edges,
            roots: Vec::new(),
        })
    }
}

/// 将 glob 模式（`*`/`?`）转换为正则表达式
fn glob_to_regex(pattern: &str) -> regex::Regex {
    let mut out = String::with_capacity(pattern.len() * 2);
    out.push('^');
    for ch in pattern.chars() {
        match ch {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            // 转义正则元字符（R13-F8: 补齐 `.` 转义，避免点号被当通配符）
            c if "+^$.{}()|[]\\".contains(c) => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push('$');
    regex::Regex::new(&out).unwrap_or_else(|_| regex::Regex::new("^$").unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::queries::QueryBuilder;
    use crate::db::DatabaseConnection;
    use crate::types::*;
    use tempfile::TempDir;

    fn setup_db_with_graph() -> (TempDir, DatabaseConnection) {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        let db = DatabaseConnection::initialize(&db_path).unwrap();
        let q = QueryBuilder::new(db.connection());

        // 两个文件的节点
        // file_a.rs: fn foo() 调用 file_b.rs 的 bar()
        // file_b.rs: fn bar()
        let file_a = Node {
            id: "fa".into(),
            kind: NodeKind::File,
            name: "file_a.rs".into(),
            qualified_name: "file_a.rs".into(),
            file_path: "src/file_a.rs".into(),
            ..Default::default()
        };
        q.insert_node(&file_a).unwrap();
        q.upsert_file(&FileEntry {
            path: "src/file_a.rs".into(),
            content_hash: "hash_a".into(),
            language: Language::Rust,
            size: 100,
            modified_at: 0,
            indexed_at: 0,
            node_count: 1,
            errors: Vec::new(),
        })
        .unwrap();

        let file_b = Node {
            id: "fb".into(),
            kind: NodeKind::File,
            name: "file_b.rs".into(),
            qualified_name: "file_b.rs".into(),
            file_path: "src/file_b.rs".into(),
            ..Default::default()
        };
        q.insert_node(&file_b).unwrap();
        q.upsert_file(&FileEntry {
            path: "src/file_b.rs".into(),
            content_hash: "hash_b".into(),
            language: Language::Rust,
            size: 100,
            modified_at: 0,
            indexed_at: 0,
            node_count: 1,
            errors: Vec::new(),
        })
        .unwrap();

        let foo = Node {
            id: "n_foo".into(),
            kind: NodeKind::Function,
            name: "foo".into(),
            qualified_name: "foo".into(),
            file_path: "src/file_a.rs".into(),
            is_exported: true,
            ..Default::default()
        };
        q.insert_node(&foo).unwrap();
        q.insert_edge(&Edge {
            source: "fa".into(),
            target: "n_foo".into(),
            kind: EdgeKind::Contains,
            ..Default::default()
        })
        .unwrap();

        let bar = Node {
            id: "n_bar".into(),
            kind: NodeKind::Function,
            name: "bar".into(),
            qualified_name: "bar".into(),
            file_path: "src/file_b.rs".into(),
            is_exported: true,
            ..Default::default()
        };
        q.insert_node(&bar).unwrap();
        q.insert_edge(&Edge {
            source: "fb".into(),
            target: "n_bar".into(),
            kind: EdgeKind::Contains,
            ..Default::default()
        })
        .unwrap();

        // foo 调用 bar（跨文件）
        q.insert_edge(&Edge {
            source: "n_foo".into(),
            target: "n_bar".into(),
            kind: EdgeKind::Calls,
            line: Some(5),
            ..Default::default()
        })
        .unwrap();

        (tmp, db)
    }

    #[test]
    fn test_get_context() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        let ctx = m.get_context("n_bar").unwrap();
        assert_eq!(ctx.focal.name, "bar");
        // 祖先：file_b
        assert_eq!(ctx.ancestors.len(), 1);
        assert_eq!(ctx.ancestors[0].kind, NodeKind::File);
        // 入边引用：foo 的 calls 边
        assert!(!ctx.incoming_refs.is_empty());
        assert!(ctx
            .incoming_refs
            .iter()
            .any(|p| p.node.name == "foo"));
    }

    #[test]
    fn test_get_file_dependencies() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        // file_a 依赖 file_b
        let deps = m.get_file_dependencies("src/file_a.rs").unwrap();
        assert!(deps.contains(&"src/file_b.rs".to_string()), "deps: {:?}", deps);

        // file_b 不依赖 file_a
        let deps_b = m.get_file_dependencies("src/file_b.rs").unwrap();
        assert!(!deps_b.contains(&"src/file_a.rs".to_string()));
    }

    #[test]
    fn test_get_file_dependents() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        // file_a 依赖 file_b → file_b 的依赖方包含 file_a
        let dependents = m.get_file_dependents("src/file_b.rs").unwrap();
        assert!(
            dependents.contains(&"src/file_a.rs".to_string()),
            "dependents: {:?}",
            dependents
        );
    }

    #[test]
    fn test_get_exported_symbols() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        let exported = m.get_exported_symbols("src/file_a.rs").unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].name, "foo");
    }

    #[test]
    fn test_find_by_qualified_name() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        // 精确匹配
        let exact = m.find_by_qualified_name("bar").unwrap();
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].name, "bar");

        // 通配符
        let wildcard = m.find_by_qualified_name("*").unwrap();
        assert!(wildcard.len() >= 2, "Should match >=2 nodes: {:?}", wildcard);
    }

    #[test]
    fn test_get_module_structure() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        let structure = m.get_module_structure().unwrap();
        assert!(structure.contains_key("src"), "structure: {:?}", structure);
        let src_files = structure.get("src").unwrap();
        assert!(src_files.contains(&"src/file_a.rs".to_string()));
        assert!(src_files.contains(&"src/file_b.rs".to_string()));
    }

    #[test]
    fn test_get_node_metrics() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        let metrics = m.get_node_metrics("n_foo").unwrap();
        assert_eq!(metrics.outgoing_edge_count, 1, "foo calls bar");
        assert_eq!(metrics.call_count, 1);
        assert_eq!(metrics.depth, 1, "foo's ancestor is file_a");
    }

    #[test]
    fn test_find_dead_code() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        // foo 和 bar 都已导出，不应被标记为死代码
        let dead = m.find_dead_code(&[]).unwrap();
        assert!(
            dead.iter().all(|n| n.name != "foo" && n.name != "bar"),
            "Exported symbols should not be dead code: {:?}",
            dead
        );
    }

    #[test]
    fn test_get_filtered_subgraph() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let m = GraphQueryManager::new(&q);

        // 过滤出所有函数节点
        let sub = m
            .get_filtered_subgraph(|n| n.kind == NodeKind::Function, true)
            .unwrap();
        assert!(sub.nodes.len() >= 2, "Should have >=2 functions: {:?}", sub.nodes);
        // 应有 foo→bar 的 calls 边
        assert!(sub.edges.iter().any(|e| e.kind == EdgeKind::Calls));
    }

    #[test]
    fn test_glob_to_regex() {
        let r = glob_to_regex("foo*");
        assert!(r.is_match("foobar"));
        assert!(r.is_match("foo"));
        assert!(!r.is_match("barfoo"));

        let r2 = glob_to_regex("?");
        assert!(r2.is_match("a"));
        assert!(!r2.is_match("ab"));
    }
}
