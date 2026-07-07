//! 图遍历算法
//!
//! 对应 codegraph 的 src/graph/traversal.ts
//!
//! 提供 BFS/DFS、callers/callees、影响半径、最短路径等图遍历能力。
//! 所有方法借用 `QueryBuilder`，由 `CodeGraph` 门面在调用时创建临时实例。

use std::collections::{HashMap, HashSet, VecDeque};

use crate::db::queries::QueryBuilder;
use crate::error::CodeGraphResult;
use crate::types::{
    Edge, EdgeKind, Node, NodeEdgePair, NodeKind, Subgraph, TraversalDirection, TraversalOptions,
};

/// 边的唯一标识（用于去重，对应 codegraph 的 edgeKey）
fn edge_key(e: &Edge) -> String {
    format!(
        "{}|{}|{}|{}|{}",
        e.source,
        e.target,
        e.kind.as_str(),
        e.line.map(|l| l.to_string()).unwrap_or_else(|| "-1".into()),
        e.column.map(|c| c.to_string()).unwrap_or_else(|| "-1".into()),
    )
}

/// 边优先级：contains(0) < calls(1) < 其他(2)
fn edge_priority(e: &Edge) -> u8 {
    match e.kind {
        EdgeKind::Contains => 0,
        EdgeKind::Calls => 1,
        _ => 2,
    }
}

/// 图遍历器
///
/// 对应 codegraph 的 `GraphTraverser` 类。持有 `QueryBuilder` 引用，
/// 提供多种图遍历算法。所有方法返回 `CodeGraphResult` 以统一错误处理。
pub struct GraphTraverser<'a> {
    queries: &'a QueryBuilder<'a>,
}

impl<'a> GraphTraverser<'a> {
    /// 创建新的图遍历器
    pub fn new(queries: &'a QueryBuilder<'a>) -> Self {
        Self { queries }
    }

    /// 获取底层查询构建器
    pub fn queries(&self) -> &QueryBuilder<'a> {
        self.queries
    }

    /// 广度优先遍历
    ///
    /// 从 `start_id` 出发，按 BFS 顺序遍历图。使用 `enqueued` 集合保证每个节点
    /// 只入队一次（避免重复边丢失），`seen_edges` 集合去重边。
    /// 结构边（contains/calls）优先于引用边，以便先发现内部结构。
    pub fn traverse_bfs(
        &self,
        start_id: &str,
        options: TraversalOptions,
    ) -> CodeGraphResult<Subgraph> {
        let start_node = match self.queries.get_node_by_id(start_id)? {
            Some(n) => n,
            None => {
                return Ok(Subgraph::default());
            }
        };

        let mut nodes: HashMap<String, Node> = HashMap::new();
        let mut edges: Vec<Edge> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut enqueued: HashSet<String> = HashSet::new();
        enqueued.insert(start_node.id.clone());
        let mut seen_edges: HashSet<String> = HashSet::new();

        if options.include_start {
            nodes.insert(start_node.id.clone(), start_node.clone());
        }

        // 队列项：(节点, 入边, 深度)
        let mut queue: VecDeque<(Node, Option<Edge>, usize)> = VecDeque::new();
        queue.push_back((start_node.clone(), None, 0));

        while let Some((node, _in_edge, depth)) = queue.pop_front() {
            if nodes.len() >= options.limit {
                break;
            }
            if visited.contains(&node.id) {
                continue;
            }
            visited.insert(node.id.clone());

            if depth >= options.max_depth {
                continue;
            }

            let mut adjacent =
                self.get_adjacent_edges(&node.id, options.direction, &options.edge_kinds)?;
            adjacent.sort_by_key(edge_priority);

            // 批量获取未访问/未入队的邻居
            let want_ids: Vec<String> = adjacent
                .iter()
                .map(|e| {
                    if e.source == node.id {
                        e.target.clone()
                    } else {
                        e.source.clone()
                    }
                })
                .filter(|id| !visited.contains(id) && !enqueued.contains(id))
                .collect();
            let neighbor_nodes = if want_ids.is_empty() {
                HashMap::new()
            } else {
                self.queries.get_nodes_by_ids(&want_ids)?
            };

            for adj_edge in adjacent {
                let next_id = if adj_edge.source == node.id {
                    &adj_edge.target
                } else {
                    &adj_edge.source
                };
                let next_node = neighbor_nodes
                    .get(next_id)
                    .or_else(|| nodes.get(next_id))
                    .cloned();
                let Some(next_node) = next_node else {
                    continue;
                };

                if !options.node_kinds.is_empty()
                    && !options.node_kinds.contains(&next_node.kind)
                {
                    continue;
                }

                if !visited.contains(next_id) && !enqueued.contains(next_id) {
                    if nodes.len() >= options.limit {
                        continue;
                    }
                    enqueued.insert(next_id.clone());
                    nodes.insert(next_node.id.clone(), next_node.clone());
                    queue.push_back((next_node.clone(), Some(adj_edge.clone()), depth + 1));
                }

                let ek = edge_key(&adj_edge);
                if !seen_edges.contains(&ek) {
                    seen_edges.insert(ek);
                    edges.push(adj_edge);
                }
            }
        }

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![start_id.to_string()],
        })
    }

    /// 深度优先遍历
    pub fn traverse_dfs(
        &self,
        start_id: &str,
        options: TraversalOptions,
    ) -> CodeGraphResult<Subgraph> {
        let start_node = match self.queries.get_node_by_id(start_id)? {
            Some(n) => n,
            None => return Ok(Subgraph::default()),
        };

        let mut nodes: HashMap<String, Node> = HashMap::new();
        let mut edges: Vec<Edge> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();

        if options.include_start {
            nodes.insert(start_node.id.clone(), start_node.clone());
        }

        self.dfs_recursive(
            &start_node,
            0,
            &options,
            &mut nodes,
            &mut edges,
            &mut visited,
        )?;

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![start_id.to_string()],
        })
    }

    fn dfs_recursive(
        &self,
        node: &Node,
        depth: usize,
        opts: &TraversalOptions,
        nodes: &mut HashMap<String, Node>,
        edges: &mut Vec<Edge>,
        visited: &mut HashSet<String>,
    ) -> CodeGraphResult<()> {
        if visited.contains(&node.id) || nodes.len() >= opts.limit || depth >= opts.max_depth {
            return Ok(());
        }
        visited.insert(node.id.clone());

        let adjacent =
            self.get_adjacent_edges(&node.id, opts.direction, &opts.edge_kinds)?;

        let want_ids: Vec<String> = adjacent
            .iter()
            .map(|e| {
                if e.source == node.id {
                    e.target.clone()
                } else {
                    e.source.clone()
                }
            })
            .filter(|id| !visited.contains(id))
            .collect();
        let neighbor_nodes = if want_ids.is_empty() {
            HashMap::new()
        } else {
            self.queries.get_nodes_by_ids(&want_ids)?
        };

        for edge in adjacent {
            if nodes.len() >= opts.limit {
                break;
            }
            let next_id = if edge.source == node.id {
                &edge.target
            } else {
                &edge.source
            };
            if visited.contains(next_id) {
                continue;
            }
            let Some(next_node) = neighbor_nodes.get(next_id).cloned() else {
                continue;
            };
            if !opts.node_kinds.is_empty() && !opts.node_kinds.contains(&next_node.kind) {
                continue;
            }

            nodes.insert(next_node.id.clone(), next_node.clone());
            edges.push(edge);

            self.dfs_recursive(&next_node, depth + 1, opts, nodes, edges, visited)?;
        }
        Ok(())
    }

    /// 按方向获取邻接边
    fn get_adjacent_edges(
        &self,
        node_id: &str,
        direction: TraversalDirection,
        edge_kinds: &[EdgeKind],
    ) -> CodeGraphResult<Vec<Edge>> {
        let kinds = if edge_kinds.is_empty() {
            None
        } else {
            Some(edge_kinds)
        };
        match direction {
            TraversalDirection::Outgoing => {
                self.queries.get_outgoing_edges(node_id, kinds)
            }
            TraversalDirection::Incoming => {
                self.queries.get_incoming_edges(node_id, kinds)
            }
            TraversalDirection::Both => {
                let mut all = self.queries.get_outgoing_edges(node_id, kinds)?;
                all.extend(self.queries.get_incoming_edges(node_id, kinds)?);
                Ok(all)
            }
        }
    }

    /// 查找所有调用 `node_id` 的节点（callers）
    ///
    /// 沿入边 `calls`/`references`/`imports`/`instantiates` 递归向上查找。
    /// `instantiates` 计为调用：`new Foo()` 是构造函数的调用方。
    pub fn get_callers(
        &self,
        node_id: &str,
        max_depth: usize,
    ) -> CodeGraphResult<Vec<NodeEdgePair>> {
        let mut result = Vec::new();
        let mut visited = HashSet::new();
        let kinds = [
            EdgeKind::Calls,
            EdgeKind::References,
            EdgeKind::Imports,
            EdgeKind::Instantiates,
        ];
        self.callers_recursive(node_id, max_depth, 0, &mut result, &mut visited, &kinds)?;
        Ok(result)
    }

    fn callers_recursive(
        &self,
        node_id: &str,
        max_depth: usize,
        current_depth: usize,
        result: &mut Vec<NodeEdgePair>,
        visited: &mut HashSet<String>,
        kinds: &[EdgeKind],
    ) -> CodeGraphResult<()> {
        // 先标记 visited 再检查深度，避免深度边界处重复入队
        if visited.contains(node_id) {
            return Ok(());
        }
        visited.insert(node_id.to_string());
        if current_depth >= max_depth {
            return Ok(());
        }

        let incoming = self.queries.get_incoming_edges(node_id, Some(kinds))?;
        if incoming.is_empty() {
            return Ok(());
        }
        let source_ids: Vec<String> = incoming.iter().map(|e| e.source.clone()).collect();
        let caller_nodes = self.queries.get_nodes_by_ids(&source_ids)?;

        for edge in incoming {
            if let Some(caller) = caller_nodes.get(&edge.source).cloned() {
                if !visited.contains(&caller.id) {
                    result.push(NodeEdgePair {
                        node: caller.clone(),
                        edge: edge.clone(),
                    });
                    self.callers_recursive(
                        &caller.id,
                        max_depth,
                        current_depth + 1,
                        result,
                        visited,
                        kinds,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// 查找 `node_id` 调用的所有节点（callees）
    ///
    /// 沿出边 `calls`/`references`/`imports`/`instantiates` 递归向下查找。
    /// 与 `get_callers` 对称。
    pub fn get_callees(
        &self,
        node_id: &str,
        max_depth: usize,
    ) -> CodeGraphResult<Vec<NodeEdgePair>> {
        let mut result = Vec::new();
        let mut visited = HashSet::new();
        let kinds = [
            EdgeKind::Calls,
            EdgeKind::References,
            EdgeKind::Imports,
            EdgeKind::Instantiates,
        ];
        self.callees_recursive(node_id, max_depth, 0, &mut result, &mut visited, &kinds)?;
        Ok(result)
    }

    fn callees_recursive(
        &self,
        node_id: &str,
        max_depth: usize,
        current_depth: usize,
        result: &mut Vec<NodeEdgePair>,
        visited: &mut HashSet<String>,
        kinds: &[EdgeKind],
    ) -> CodeGraphResult<()> {
        if visited.contains(node_id) {
            return Ok(());
        }
        visited.insert(node_id.to_string());
        if current_depth >= max_depth {
            return Ok(());
        }

        let outgoing = self.queries.get_outgoing_edges(node_id, Some(kinds))?;
        if outgoing.is_empty() {
            return Ok(());
        }
        let target_ids: Vec<String> = outgoing.iter().map(|e| e.target.clone()).collect();
        let callee_nodes = self.queries.get_nodes_by_ids(&target_ids)?;

        for edge in outgoing {
            if let Some(callee) = callee_nodes.get(&edge.target).cloned() {
                if !visited.contains(&callee.id) {
                    result.push(NodeEdgePair {
                        node: callee.clone(),
                        edge: edge.clone(),
                    });
                    self.callees_recursive(
                        &callee.id,
                        max_depth,
                        current_depth + 1,
                        result,
                        visited,
                        kinds,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// 获取调用图（callers + callees）
    pub fn get_call_graph(&self, node_id: &str, depth: usize) -> CodeGraphResult<Subgraph> {
        let focal = match self.queries.get_node_by_id(node_id)? {
            Some(n) => n,
            None => return Ok(Subgraph::default()),
        };

        let mut nodes = HashMap::new();
        let mut edges = Vec::new();
        nodes.insert(focal.id.clone(), focal);

        for pair in self.get_callers(node_id, depth)? {
            nodes.insert(pair.node.id.clone(), pair.node);
            edges.push(pair.edge);
        }
        for pair in self.get_callees(node_id, depth)? {
            nodes.insert(pair.node.id.clone(), pair.node);
            edges.push(pair.edge);
        }

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![node_id.to_string()],
        })
    }

    /// 获取类型层级（extends/implements 的祖先与后代）
    pub fn get_type_hierarchy(&self, node_id: &str) -> CodeGraphResult<Subgraph> {
        let focal = match self.queries.get_node_by_id(node_id)? {
            Some(n) => n,
            None => return Ok(Subgraph::default()),
        };

        let mut nodes = HashMap::new();
        let mut edges = Vec::new();
        let mut visited = HashSet::new();
        nodes.insert(focal.id.clone(), focal);

        let kinds = [EdgeKind::Extends, EdgeKind::Implements];
        self.type_ancestors(node_id, &mut nodes, &mut edges, &mut visited, &kinds)?;
        self.type_descendants(node_id, &mut nodes, &mut edges, &mut visited, &kinds)?;

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![node_id.to_string()],
        })
    }

    fn type_ancestors(
        &self,
        node_id: &str,
        nodes: &mut HashMap<String, Node>,
        edges: &mut Vec<Edge>,
        visited: &mut HashSet<String>,
        kinds: &[EdgeKind],
    ) -> CodeGraphResult<()> {
        if visited.contains(node_id) {
            return Ok(());
        }
        visited.insert(node_id.to_string());

        let outgoing = self.queries.get_outgoing_edges(node_id, Some(kinds))?;
        if outgoing.is_empty() {
            return Ok(());
        }
        let target_ids: Vec<String> = outgoing.iter().map(|e| e.target.clone()).collect();
        let parents = self.queries.get_nodes_by_ids(&target_ids)?;

        for edge in outgoing {
            if let Some(parent) = parents.get(&edge.target).cloned() {
                if !nodes.contains_key(&parent.id) {
                    nodes.insert(parent.id.clone(), parent.clone());
                    edges.push(edge);
                    self.type_ancestors(&parent.id, nodes, edges, visited, kinds)?;
                }
            }
        }
        Ok(())
    }

    fn type_descendants(
        &self,
        node_id: &str,
        nodes: &mut HashMap<String, Node>,
        edges: &mut Vec<Edge>,
        visited: &mut HashSet<String>,
        kinds: &[EdgeKind],
    ) -> CodeGraphResult<()> {
        if visited.contains(node_id) {
            return Ok(());
        }
        visited.insert(node_id.to_string());

        let incoming = self.queries.get_incoming_edges(node_id, Some(kinds))?;
        if incoming.is_empty() {
            return Ok(());
        }
        let source_ids: Vec<String> = incoming.iter().map(|e| e.source.clone()).collect();
        let children = self.queries.get_nodes_by_ids(&source_ids)?;

        for edge in incoming {
            if let Some(child) = children.get(&edge.source).cloned() {
                if !nodes.contains_key(&child.id) {
                    nodes.insert(child.id.clone(), child.clone());
                    edges.push(edge);
                    self.type_descendants(&child.id, nodes, edges, visited, kinds)?;
                }
            }
        }
        Ok(())
    }

    /// 查找符号的所有使用（所有入边的源节点）
    pub fn find_usages(&self, node_id: &str) -> CodeGraphResult<Vec<NodeEdgePair>> {
        let incoming = self.queries.get_incoming_edges(node_id, None)?;
        if incoming.is_empty() {
            return Ok(Vec::new());
        }
        let source_ids: Vec<String> = incoming.iter().map(|e| e.source.clone()).collect();
        let sources = self.queries.get_nodes_by_ids(&source_ids)?;
        let mut result = Vec::new();
        for edge in incoming {
            if let Some(node) = sources.get(&edge.source).cloned() {
                result.push(NodeEdgePair { node, edge });
            }
        }
        Ok(result)
    }

    /// 计算节点的影响半径（blast radius）
    ///
    /// 返回所有可能受 `node_id` 变更影响的节点。沿入边向上查找依赖方，
    /// 排除 `contains` 入边（容器不"依赖"其成员）。
    /// 对容器节点（class/struct/trait 等），先下钻子节点再向上查找。
    pub fn get_impact_radius(&self, node_id: &str, max_depth: usize) -> CodeGraphResult<Subgraph> {
        let focal = match self.queries.get_node_by_id(node_id)? {
            Some(n) => n,
            None => return Ok(Subgraph::default()),
        };

        let mut nodes = HashMap::new();
        let mut edges = Vec::new();
        let mut visited = HashSet::new();
        nodes.insert(focal.id.clone(), focal);

        self.impact_recursive(node_id, max_depth, 0, &mut nodes, &mut edges, &mut visited)?;

        Ok(Subgraph {
            nodes,
            edges,
            roots: vec![node_id.to_string()],
        })
    }

    fn impact_recursive(
        &self,
        node_id: &str,
        max_depth: usize,
        current_depth: usize,
        nodes: &mut HashMap<String, Node>,
        edges: &mut Vec<Edge>,
        visited: &mut HashSet<String>,
    ) -> CodeGraphResult<()> {
        if visited.contains(node_id) {
            return Ok(());
        }
        visited.insert(node_id.to_string());
        if current_depth >= max_depth {
            return Ok(());
        }

        // 容器节点先下钻子节点（同一深度，子节点属于同一符号）
        if let Some(focal) = self.queries.get_node_by_id(node_id)? {
            if is_container_kind(focal.kind) {
                let contains_edges = self
                    .queries
                    .get_outgoing_edges(node_id, Some(&[EdgeKind::Contains]))?;
                if !contains_edges.is_empty() {
                    let child_ids: Vec<String> =
                        contains_edges.iter().map(|e| e.target.clone()).collect();
                    let children = self.queries.get_nodes_by_ids(&child_ids)?;
                    for edge in contains_edges {
                        if let Some(child) = children.get(&edge.target).cloned() {
                            if !visited.contains(&child.id) {
                                nodes.insert(child.id.clone(), child.clone());
                                edges.push(edge);
                                self.impact_recursive(
                                    &child.id,
                                    max_depth,
                                    current_depth,
                                    nodes,
                                    edges,
                                    visited,
                                )?;
                            }
                        }
                    }
                }
            }
        }

        // 获取所有入边（依赖方），排除 contains
        let incoming = self.queries.get_incoming_edges(node_id, None)?;
        let filtered: Vec<Edge> = incoming.into_iter().filter(|e| e.kind != EdgeKind::Contains).collect();
        if filtered.is_empty() {
            return Ok(());
        }
        let source_ids: Vec<String> = filtered.iter().map(|e| e.source.clone()).collect();
        let sources = self.queries.get_nodes_by_ids(&source_ids)?;

        for edge in filtered {
            let Some(source_node) = sources.get(&edge.source).cloned() else {
                continue;
            };
            // 记录依赖边（即使目标已在 nodes 中，边也要记录）
            edges.push(edge.clone());
            if !visited.contains(&source_node.id) {
                nodes.insert(source_node.id.clone(), source_node.clone());
                self.impact_recursive(
                    &source_node.id,
                    max_depth,
                    current_depth + 1,
                    nodes,
                    edges,
                    visited,
                )?;
            }
        }
        Ok(())
    }

    /// 查找两节点间的最短路径（BFS）
    ///
    /// 返回路径上的节点序列与连接边。起点边为 `None`。
    pub fn find_path(
        &self,
        from_id: &str,
        to_id: &str,
        edge_kinds: &[EdgeKind],
    ) -> CodeGraphResult<Option<Vec<NodeEdgePair>>> {
        let from_node = match self.queries.get_node_by_id(from_id)? {
            Some(n) => n,
            None => return Ok(None),
        };
        let _to_node = match self.queries.get_node_by_id(to_id)? {
            Some(n) => n,
            None => return Ok(None),
        };

        let kinds = if edge_kinds.is_empty() {
            None
        } else {
            Some(edge_kinds)
        };

        let mut visited: HashSet<String> = HashSet::new();
        // 队列项：(当前节点 id, 路径)]
        let mut queue: VecDeque<(String, Vec<NodeEdgePair>)> = VecDeque::new();
        queue.push_back((
            from_id.to_string(),
            vec![NodeEdgePair {
                node: from_node.clone(),
                edge: Edge::default(),
            }],
        ));

        while let Some((node_id, path)) = queue.pop_front() {
            if node_id == to_id {
                return Ok(Some(path));
            }
            if visited.contains(&node_id) {
                continue;
            }
            visited.insert(node_id.clone());

            let outgoing = self.queries.get_outgoing_edges(&node_id, kinds)?;
            if outgoing.is_empty() {
                continue;
            }
            let want_ids: Vec<String> = outgoing
                .iter()
                .map(|e| e.target.clone())
                .filter(|id| !visited.contains(id))
                .collect();
            let next_nodes = if want_ids.is_empty() {
                HashMap::new()
            } else {
                self.queries.get_nodes_by_ids(&want_ids)?
            };

            for edge in outgoing {
                if !visited.contains(&edge.target) {
                    if let Some(next_node) = next_nodes.get(&edge.target).cloned() {
                        let mut new_path = path.clone();
                        new_path.push(NodeEdgePair {
                            node: next_node,
                            edge: edge.clone(),
                        });
                        queue.push_back((edge.target.clone(), new_path));
                    }
                }
            }
        }

        Ok(None)
    }

    /// 获取包含层级祖先（沿 contains 入边向上）
    pub fn get_ancestors(&self, node_id: &str) -> CodeGraphResult<Vec<Node>> {
        let mut ancestors = Vec::new();
        let mut visited = HashSet::new();
        let mut current_id = node_id.to_string();

        loop {
            if visited.contains(&current_id) {
                break;
            }
            visited.insert(current_id.clone());

            let containing = self
                .queries
                .get_incoming_edges(&current_id, Some(&[EdgeKind::Contains]))?;
            let Some(first_edge) = containing.into_iter().next() else {
                break;
            };
            let Some(parent) = self.queries.get_node_by_id(&first_edge.source)? else {
                break;
            };
            ancestors.push(parent.clone());
            current_id = parent.id;
        }

        Ok(ancestors)
    }

    /// 获取直接子节点（沿 contains 出边）
    pub fn get_children(&self, node_id: &str) -> CodeGraphResult<Vec<Node>> {
        let contains_edges = self
            .queries
            .get_outgoing_edges(node_id, Some(&[EdgeKind::Contains]))?;
        if contains_edges.is_empty() {
            return Ok(Vec::new());
        }
        let child_ids: Vec<String> = contains_edges.iter().map(|e| e.target.clone()).collect();
        let child_nodes = self.queries.get_nodes_by_ids(&child_ids)?;
        let mut children = Vec::new();
        for edge in contains_edges {
            if let Some(child) = child_nodes.get(&edge.target).cloned() {
                children.push(child);
            }
        }
        Ok(children)
    }
}

/// 判断节点类型是否为容器（class/interface/struct/trait/protocol/module/enum）
fn is_container_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class
            | NodeKind::Interface
            | NodeKind::Struct
            | NodeKind::Trait
            | NodeKind::Protocol
            | NodeKind::Module
            | NodeKind::Enum
    )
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

        // file 节点
        let file = Node {
            id: "f1".into(),
            kind: NodeKind::File,
            name: "test.rs".into(),
            qualified_name: "test.rs".into(),
            file_path: "test.rs".into(),
            ..Default::default()
        };
        q.insert_node(&file).unwrap();

        // 函数 add
        let add = Node {
            id: "n_add".into(),
            kind: NodeKind::Function,
            name: "add".into(),
            qualified_name: "add".into(),
            file_path: "test.rs".into(),
            ..Default::default()
        };
        q.insert_node(&add).unwrap();
        q.insert_edge(&Edge {
            source: "f1".into(),
            target: "n_add".into(),
            kind: EdgeKind::Contains,
            ..Default::default()
        })
        .unwrap();

        // 函数 main 调用 add
        let main = Node {
            id: "n_main".into(),
            kind: NodeKind::Function,
            name: "main".into(),
            qualified_name: "main".into(),
            file_path: "test.rs".into(),
            ..Default::default()
        };
        q.insert_node(&main).unwrap();
        q.insert_edge(&Edge {
            source: "f1".into(),
            target: "n_main".into(),
            kind: EdgeKind::Contains,
            ..Default::default()
        })
        .unwrap();
        q.insert_edge(&Edge {
            source: "n_main".into(),
            target: "n_add".into(),
            kind: EdgeKind::Calls,
            line: Some(5),
            ..Default::default()
        })
        .unwrap();

        // helper 调用 main
        let helper = Node {
            id: "n_helper".into(),
            kind: NodeKind::Function,
            name: "helper".into(),
            qualified_name: "helper".into(),
            file_path: "test.rs".into(),
            ..Default::default()
        };
        q.insert_node(&helper).unwrap();
        q.insert_edge(&Edge {
            source: "f1".into(),
            target: "n_helper".into(),
            kind: EdgeKind::Contains,
            ..Default::default()
        })
        .unwrap();
        q.insert_edge(&Edge {
            source: "n_helper".into(),
            target: "n_main".into(),
            kind: EdgeKind::Calls,
            line: Some(10),
            ..Default::default()
        })
        .unwrap();

        (tmp, db)
    }

    #[test]
    fn test_get_callers() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        // add 的调用者：main
        let callers = t.get_callers("n_add", 1).unwrap();
        assert_eq!(callers.len(), 1, "add should have 1 caller: {:?}", callers);
        assert_eq!(callers[0].node.name, "main");

        // add 的调用者（深度 2）：main → helper
        let callers2 = t.get_callers("n_add", 2).unwrap();
        let names: Vec<&str> = callers2.iter().map(|p| p.node.name.as_str()).collect();
        assert!(names.contains(&"main"));
        assert!(names.contains(&"helper"));
    }

    #[test]
    fn test_get_callees() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        // main 的被调用者：add
        let callees = t.get_callees("n_main", 1).unwrap();
        assert_eq!(callees.len(), 1, "main should have 1 callee: {:?}", callees);
        assert_eq!(callees[0].node.name, "add");

        // helper 的被调用者（深度 2）：main → add
        let callees2 = t.get_callees("n_helper", 2).unwrap();
        let names: Vec<&str> = callees2.iter().map(|p| p.node.name.as_str()).collect();
        assert!(names.contains(&"main"));
        assert!(names.contains(&"add"));
    }

    #[test]
    fn test_callers_callees_inverse() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        // main 的 callees 包含 add
        let callees = t.get_callees("n_main", 1).unwrap();
        assert!(callees.iter().any(|p| p.node.id == "n_add"));

        // add 的 callers 包含 main
        let callers = t.get_callers("n_add", 1).unwrap();
        assert!(callers.iter().any(|p| p.node.id == "n_main"));
    }

    #[test]
    fn test_find_path() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        // helper → add 的路径：helper → main → add
        let path = t.find_path("n_helper", "n_add", &[]).unwrap();
        assert!(path.is_some(), "Should find a path");
        let path = path.unwrap();
        assert_eq!(path.len(), 3, "Path should have 3 nodes: {:?}", path);
        assert_eq!(path[0].node.name, "helper");
        assert_eq!(path[1].node.name, "main");
        assert_eq!(path[2].node.name, "add");
    }

    #[test]
    fn test_get_impact_radius() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        // 修改 add 的影响：main（直接调用者）和 helper（间接调用者）
        let impact = t.get_impact_radius("n_add", 3).unwrap();
        assert!(impact.nodes.contains_key("n_add"), "Should contain focal");
        assert!(impact.nodes.contains_key("n_main"), "Should contain main");
        assert!(impact.nodes.contains_key("n_helper"), "Should contain helper");
    }

    #[test]
    fn test_get_ancestors_children() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        // add 的祖先是 file 节点
        let ancestors = t.get_ancestors("n_add").unwrap();
        assert_eq!(ancestors.len(), 1);
        assert_eq!(ancestors[0].kind, NodeKind::File);

        // file 的子节点：add, main, helper
        let children = t.get_children("f1").unwrap();
        assert_eq!(children.len(), 3, "File should have 3 children: {:?}", children);
    }

    #[test]
    fn test_traverse_bfs() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        let opts = TraversalOptions {
            max_depth: 2,
            direction: TraversalDirection::Outgoing,
            ..Default::default()
        };
        let sub = t.traverse_bfs("n_helper", opts).unwrap();
        // helper → main → add
        assert!(sub.nodes.contains_key("n_helper"));
        assert!(sub.nodes.contains_key("n_main"));
        assert!(sub.nodes.contains_key("n_add"));
    }

    #[test]
    fn test_find_usages() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        // add 的使用：main 的 calls 边 + file 的 contains 边
        let usages = t.find_usages("n_add").unwrap();
        assert!(usages.len() >= 2, "add should have >=2 usages: {:?}", usages);
    }

    #[test]
    fn test_get_call_graph() {
        let (_tmp, db) = setup_db_with_graph();
        let q = QueryBuilder::new(db.connection());
        let t = GraphTraverser::new(&q);

        let sub = t.get_call_graph("n_main", 1).unwrap();
        assert!(sub.nodes.contains_key("n_main"));
        assert!(sub.nodes.contains_key("n_add")); // callee
        assert!(sub.nodes.contains_key("n_helper")); // caller
    }
}
