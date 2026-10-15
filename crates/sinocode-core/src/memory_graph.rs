// =============================================================================
// SinoCode Core - 图记忆系统 (Memory Graph)
// =============================================================================
// 借鉴 jcode-memory 的图结构记忆设计，实现基于图的记忆管理系统。
//
// 核心能力：
// 1. 记忆节点（MemoryNode）：带权重、类型和时间戳的记忆条目
// 2. 记忆边（MemoryEdge）：节点间的关系（相关、依赖、矛盾、引用等）
// 3. 图遍历：BFS/DFS 检索相关记忆链
// 4. 语义搜索：基于关键词和嵌入向量的混合检索
// 5. 记忆衰减：基于时间和使用频率的重要性衰减
// 6. 自动摘要：图聚类生成记忆摘要
//
// 与现有记忆系统的关系：
//   - memory.rs（SINOCODE.md）：项目级长期记忆，Markdown 格式
//   - persistent_memory.rs（SQLite FTS5）：结构化持久化记忆
//   - 本模块：图结构记忆，支持关系推理和上下文传播
//
// 设计原则：
//   - 节点和边存储在内存中（HashMap），定期持久化到 SQLite
//   - 支持增量更新，避免全量重建
//   - 与 ContextRebuilder 集成，在图压缩后重建上下文
// =============================================================================

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, info};

// =============================================================================
// 核心类型
// =============================================================================

/// 记忆节点唯一标识
pub type NodeId = String;

/// 记忆边唯一标识
pub type EdgeId = String;

/// 记忆节点类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryNodeType {
    /// 事实性知识（如"项目使用 Rust 编写"）
    Fact,
    /// 决策记录（如"选择 tokio 作为异步运行时"）
    Decision,
    /// 偏好设置（如"用户偏好 4 空格缩进"）
    Preference,
    /// 经验教训（如"上次使用 XXX 方案失败，因为 YYY"）
    Lesson,
    /// 架构知识（如"项目采用分层架构"）
    Architecture,
    /// 任务上下文（如"正在实现用户认证模块"）
    TaskContext,
    /// 文件关联（如"auth.rs 包含认证逻辑"）
    FileAssociation,
    /// 通用备注
    Note,
}

impl MemoryNodeType {
    /// 默认重要性权重（0.0-1.0）
    pub fn default_importance(&self) -> f64 {
        match self {
            Self::Fact => 0.5,
            Self::Decision => 0.8,
            Self::Preference => 0.7,
            Self::Lesson => 0.9,
            Self::Architecture => 0.85,
            Self::TaskContext => 0.6,
            Self::FileAssociation => 0.4,
            Self::Note => 0.3,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Decision => "decision",
            Self::Preference => "preference",
            Self::Lesson => "lesson",
            Self::Architecture => "architecture",
            Self::TaskContext => "task_context",
            Self::FileAssociation => "file_association",
            Self::Note => "note",
        }
    }
}

/// 记忆边类型（关系类型）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryEdgeType {
    /// 相关
    RelatedTo,
    /// 依赖于
    DependsOn,
    /// 被依赖
    DependedBy,
    /// 矛盾
    Contradicts,
    /// 引用
    References,
    /// 被引用
    ReferencedBy,
    /// 泛化（子类）
    Generalizes,
    /// 特化（父类）
    Specializes,
    /// 相似
    SimilarTo,
    /// 先后顺序
    Before,
    After,
}

impl MemoryEdgeType {
    /// 是否为双向关系（反向边可自动推导）
    pub fn is_bidirectional(&self) -> bool {
        matches!(self, Self::RelatedTo | Self::SimilarTo | Self::Contradicts)
    }

    /// 获取反向关系类型
    pub fn reverse(&self) -> Option<Self> {
        match self {
            Self::DependsOn => Some(Self::DependedBy),
            Self::DependedBy => Some(Self::DependsOn),
            Self::References => Some(Self::ReferencedBy),
            Self::ReferencedBy => Some(Self::References),
            Self::Generalizes => Some(Self::Specializes),
            Self::Specializes => Some(Self::Generalizes),
            Self::Before => Some(Self::After),
            Self::After => Some(Self::Before),
            Self::RelatedTo => Some(Self::RelatedTo),
            // R13-MG-001 修复：SimilarTo 声明为双向（is_bidirectional 包含），
            // 但原 `_ => None` 不为其生成反向边，与 RelatedTo/Contradicts 契约不一致。
            Self::SimilarTo => Some(Self::SimilarTo),
            Self::Contradicts => Some(Self::Contradicts),
        }
    }
}

/// 记忆节点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryNode {
    /// 唯一标识
    pub id: NodeId,
    /// 节点类型
    pub node_type: MemoryNodeType,
    /// 标题（简短描述）
    pub title: String,
    /// 内容
    pub content: String,
    /// 重要性（0.0-1.0，越高越重要）
    pub importance: f64,
    /// 创建时间戳（Unix 秒）
    pub created_at: u64,
    /// 最后访问时间戳（Unix 秒）
    pub last_accessed_at: u64,
    /// 访问次数
    pub access_count: u64,
    /// 来源标签（如 "user", "agent", "extracted"）
    pub source: String,
    /// 自定义标签
    pub tags: Vec<String>,
    /// 嵌入向量（可选，用于语义搜索）
    #[serde(skip)]
    pub embedding: Option<Vec<f32>>,
}

impl MemoryNode {
    /// 创建新的记忆节点
    pub fn new(node_type: MemoryNodeType, title: String, content: String, source: String) -> Self {
        let now = current_unix_secs();
        let importance = node_type.default_importance();
        Self {
            id: generate_node_id(),
            node_type,
            title,
            content,
            importance,
            created_at: now,
            last_accessed_at: now,
            access_count: 0,
            source,
            tags: Vec::new(),
            embedding: None,
        }
    }

    /// 记录访问（更新最后访问时间和访问计数）
    pub fn record_access(&mut self) {
        self.last_accessed_at = current_unix_secs();
        self.access_count = self.access_count.saturating_add(1);
    }

    /// 计算当前有效重要性（考虑时间衰减）
    ///
    /// 衰减公式：effective = importance * decay_factor
    /// decay_factor = 0.5^(days_since_access / half_life_days)
    pub fn effective_importance(&self, half_life_days: f64) -> f64 {
        let now = current_unix_secs();
        let seconds_since_access = now.saturating_sub(self.last_accessed_at) as f64;
        let days_since_access = seconds_since_access / 86400.0;
        let decay = 0.5_f64.powf(days_since_access / half_life_days.max(1.0));
        (self.importance * decay).clamp(0.0, 1.0)
    }
}

/// 记忆边（关系）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEdge {
    /// 唯一标识
    pub id: EdgeId,
    /// 源节点
    pub source_id: NodeId,
    /// 目标节点
    pub target_id: NodeId,
    /// 边类型
    pub edge_type: MemoryEdgeType,
    /// 关系权重（0.0-1.0，越高越强）
    pub weight: f64,
    /// 创建时间戳
    pub created_at: u64,
    /// 证据/原因（为什么创建这条边）
    pub evidence: Option<String>,
}

impl MemoryEdge {
    pub fn new(
        source_id: NodeId,
        target_id: NodeId,
        edge_type: MemoryEdgeType,
        weight: f64,
        evidence: Option<String>,
    ) -> Self {
        Self {
            id: generate_edge_id(),
            source_id,
            target_id,
            edge_type,
            weight,
            created_at: current_unix_secs(),
            evidence,
        }
    }
}

/// 图遍历上下文（用于检索相关记忆）
#[derive(Debug, Clone)]
pub struct GraphTraversalContext {
    /// 最大遍历深度
    pub max_depth: usize,
    /// 最大返回节点数
    pub max_nodes: usize,
    /// 边类型过滤（只遍历这些类型的边）
    pub edge_filter: Option<HashSet<MemoryEdgeType>>,
    /// 节点类型过滤（只返回这些类型的节点）
    pub node_filter: Option<HashSet<MemoryNodeType>>,
    /// 最小重要性阈值（低于此值的节点不返回）
    pub min_importance: f64,
}

impl Default for GraphTraversalContext {
    fn default() -> Self {
        Self {
            max_depth: 3,
            max_nodes: 50,
            edge_filter: None,
            node_filter: None,
            min_importance: 0.1,
        }
    }
}

/// 图检索结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphRetrievalResult {
    /// 检索到的节点
    pub nodes: Vec<MemoryNode>,
    /// 节点间的边
    pub edges: Vec<MemoryEdge>,
    /// 总相关性分数
    pub total_score: f64,
    /// 检索深度
    pub depth_reached: usize,
}

// =============================================================================
// 图记忆存储
// =============================================================================

/// 图记忆存储
///
/// 内存中的图结构存储，支持节点和边的增删改查、图遍历、语义搜索。
pub struct MemoryGraph {
    /// 节点表（id -> node）
    nodes: HashMap<NodeId, MemoryNode>,
    /// 边表（id -> edge）
    edges: HashMap<EdgeId, MemoryEdge>,
    /// 邻接表（source_id -> [edge_id]）
    adjacency: HashMap<NodeId, Vec<EdgeId>>,
    /// 反向邻接表（target_id -> [edge_id]）
    reverse_adjacency: HashMap<NodeId, Vec<EdgeId>>,
    /// 节点数上限（超过后触发 LRU 淘汰）
    max_nodes: usize,
    /// 边数上限
    max_edges: usize,
}

impl MemoryGraph {
    /// 创建新的图记忆存储
    pub fn new(max_nodes: usize, max_edges: usize) -> Self {
        Self {
            nodes: HashMap::new(),
            edges: HashMap::new(),
            adjacency: HashMap::new(),
            reverse_adjacency: HashMap::new(),
            max_nodes,
            max_edges,
        }
    }

    /// 节点数量
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 边数量
    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    // ── 节点操作 ──

    /// 添加节点
    pub fn add_node(&mut self, node: MemoryNode) -> NodeId {
        let id = node.id.clone();
        if self.nodes.len() >= self.max_nodes {
            self.evict_lru_node();
        }
        self.nodes.insert(id.clone(), node);
        id
    }

    /// 获取节点
    pub fn get_node(&self, id: &str) -> Option<&MemoryNode> {
        self.nodes.get(id)
    }

    /// 获取可变节点引用
    pub fn get_node_mut(&mut self, id: &str) -> Option<&mut MemoryNode> {
        self.nodes.get_mut(id)
    }

    /// 移除节点及其所有关联边
    pub fn remove_node(&mut self, id: &str) -> Option<MemoryNode> {
        // 移除关联边
        let edge_ids: Vec<EdgeId> = self
            .adjacency
            .get(id)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .chain(self.reverse_adjacency.get(id).cloned().unwrap_or_default())
            .collect();
        for edge_id in &edge_ids {
            // R13-MG-001 修复：原 `self.edges.remove(edge_id)` 只从 edges 表删除，
            // 对端节点的 adjacency/reverse_adjacency 仍保留该失效 edge_id，
            // 反复 add/evict/remove 会让邻接表无限累积悬空 id（内存泄漏 + 遍历开销渐增）。
            // 逐条 remove_edge 会同步清理源端 adjacency 与目标端 reverse_adjacency。
            self.remove_edge(edge_id);
        }
        self.adjacency.remove(id);
        self.reverse_adjacency.remove(id);
        self.nodes.remove(id)
    }

    /// 更新节点
    pub fn update_node(&mut self, id: &str, updater: impl FnOnce(&mut MemoryNode)) -> bool {
        if let Some(node) = self.nodes.get_mut(id) {
            updater(node);
            true
        } else {
            false
        }
    }

    /// 记录节点访问
    pub fn touch_node(&mut self, id: &str) {
        if let Some(node) = self.nodes.get_mut(id) {
            node.record_access();
        }
    }

    // ── 边操作 ──

    /// 添加边（自动添加反向边用于双向关系）
    pub fn add_edge(&mut self, edge: MemoryEdge) -> EdgeId {
        let id = edge.id.clone();
        let source = edge.source_id.clone();
        let target = edge.target_id.clone();

        if self.edges.len() >= self.max_edges {
            self.evict_lru_edge();
        }

        self.edges.insert(id.clone(), edge.clone());
        self.adjacency
            .entry(source.clone())
            .or_default()
            .push(id.clone());
        self.reverse_adjacency
            .entry(target.clone())
            .or_default()
            .push(id.clone());

        // 双向关系：自动添加反向边
        if let Some(reverse_type) = edge.edge_type.reverse() {
            let reverse_edge = MemoryEdge::new(
                target,
                source,
                reverse_type,
                edge.weight,
                edge.evidence.clone(),
            );
            self.edges
                .insert(reverse_edge.id.clone(), reverse_edge.clone());
            self.adjacency
                .entry(reverse_edge.source_id.clone())
                .or_default()
                .push(reverse_edge.id.clone());
            self.reverse_adjacency
                .entry(reverse_edge.target_id.clone())
                .or_default()
                .push(reverse_edge.id.clone());
        }

        id
    }

    /// 获取节点的所有出边
    pub fn outgoing_edges(&self, node_id: &str) -> Vec<&MemoryEdge> {
        self.adjacency
            .get(node_id)
            .map(|ids| ids.iter().filter_map(|id| self.edges.get(id)).collect())
            .unwrap_or_default()
    }

    /// 获取节点的所有入边
    pub fn incoming_edges(&self, node_id: &str) -> Vec<&MemoryEdge> {
        self.reverse_adjacency
            .get(node_id)
            .map(|ids| ids.iter().filter_map(|id| self.edges.get(id)).collect())
            .unwrap_or_default()
    }

    /// 获取节点的所有邻居（出边 + 入边）
    pub fn neighbors(&self, node_id: &str) -> Vec<&MemoryNode> {
        let mut result = Vec::new();
        let mut seen = HashSet::new();

        for edge in self.outgoing_edges(node_id) {
            if seen.insert(&edge.target_id) {
                if let Some(node) = self.nodes.get(&edge.target_id) {
                    result.push(node);
                }
            }
        }
        for edge in self.incoming_edges(node_id) {
            if seen.insert(&edge.source_id) {
                if let Some(node) = self.nodes.get(&edge.source_id) {
                    result.push(node);
                }
            }
        }
        result
    }

    /// 移除边
    pub fn remove_edge(&mut self, edge_id: &str) -> Option<MemoryEdge> {
        if let Some(edge) = self.edges.remove(edge_id) {
            if let Some(ids) = self.adjacency.get_mut(&edge.source_id) {
                ids.retain(|id| id != edge_id);
            }
            if let Some(ids) = self.reverse_adjacency.get_mut(&edge.target_id) {
                ids.retain(|id| id != edge_id);
            }
            Some(edge)
        } else {
            None
        }
    }

    // ── 图遍历 ──

    /// BFS 遍历：从起始节点出发，按广度优先搜索相关节点
    pub fn bfs_traverse(
        &self,
        start_ids: &[NodeId],
        ctx: &GraphTraversalContext,
    ) -> GraphRetrievalResult {
        let mut visited: HashSet<NodeId> = HashSet::new();
        let mut result_nodes: Vec<MemoryNode> = Vec::new();
        let mut result_edges: Vec<MemoryEdge> = Vec::new();
        let mut queue: VecDeque<(NodeId, usize)> = VecDeque::new();
        let mut max_depth_reached = 0usize;

        for id in start_ids {
            if self.nodes.contains_key(id) {
                queue.push_back((id.clone(), 0));
                visited.insert(id.clone());
            }
        }

        while let Some((current_id, depth)) = queue.pop_front() {
            if depth > ctx.max_depth || result_nodes.len() >= ctx.max_nodes {
                break;
            }

            if let Some(node) = self.nodes.get(&current_id) {
                // 过滤节点类型和重要性
                let passes_filter = ctx
                    .node_filter
                    .as_ref()
                    .is_none_or(|f| f.contains(&node.node_type));
                let important_enough = node.effective_importance(30.0) >= ctx.min_importance;

                if passes_filter && important_enough {
                    result_nodes.push(node.clone());
                }
                max_depth_reached = max_depth_reached.max(depth);
            }

            // 收集出边
            for edge in self.outgoing_edges(&current_id) {
                let passes_edge_filter = ctx
                    .edge_filter
                    .as_ref()
                    .is_none_or(|f| f.contains(&edge.edge_type));
                if passes_edge_filter && !visited.contains(&edge.target_id) {
                    visited.insert(edge.target_id.clone());
                    queue.push_back((edge.target_id.clone(), depth + 1));
                    result_edges.push(edge.clone());
                }
            }
        }

        let total_score = if result_nodes.is_empty() {
            0.0
        } else {
            result_nodes
                .iter()
                .map(|n| n.effective_importance(30.0))
                .sum::<f64>()
                / result_nodes.len() as f64
        };

        GraphRetrievalResult {
            nodes: result_nodes,
            edges: result_edges,
            total_score,
            depth_reached: max_depth_reached,
        }
    }

    /// 关键词搜索：在所有节点中搜索匹配关键词的节点
    pub fn keyword_search(&self, query: &str, max_results: usize) -> Vec<&MemoryNode> {
        let query_lower = query.to_lowercase();
        let keywords: Vec<&str> = query_lower.split_whitespace().collect();

        if keywords.is_empty() {
            return Vec::new();
        }

        let mut scored: Vec<(&MemoryNode, usize)> = self
            .nodes
            .values()
            .map(|node| {
                let title_lower = node.title.to_lowercase();
                let content_lower = node.content.to_lowercase();
                let mut score = 0usize;

                for kw in &keywords {
                    score += title_lower.matches(kw).count() * 3; // 标题匹配权重 3x
                    score += content_lower.matches(kw).count(); // 内容匹配权重 1x
                }

                // 标签匹配加分
                for tag in &node.tags {
                    for kw in &keywords {
                        if tag.to_lowercase().contains(kw) {
                            score += 2;
                        }
                    }
                }

                (node, score)
            })
            .filter(|(_, score)| *score > 0)
            .collect();

        // 按分数降序排序
        scored.sort_by_key(|b| std::cmp::Reverse(b.1));
        scored.truncate(max_results);

        scored.into_iter().map(|(node, _)| node).collect()
    }

    /// 上下文检索：从起始节点出发，通过 BFS 遍历 + 关键词筛选，返回相关记忆
    pub fn retrieve_context(
        &self,
        query: &str,
        start_ids: &[NodeId],
        max_nodes: usize,
    ) -> GraphRetrievalResult {
        // 先关键词搜索
        let keyword_results = self.keyword_search(query, 20);
        let keyword_ids: Vec<NodeId> = keyword_results.iter().map(|n| n.id.clone()).collect();

        // 合并起始节点和关键词搜索结果
        let mut all_start_ids: Vec<NodeId> = start_ids.to_vec();
        for id in keyword_ids {
            if !all_start_ids.contains(&id) {
                all_start_ids.push(id);
            }
        }

        let ctx = GraphTraversalContext {
            max_depth: 2,
            max_nodes,
            edge_filter: None,
            node_filter: None,
            min_importance: 0.1,
        };

        self.bfs_traverse(&all_start_ids, &ctx)
    }

    /// 生成图记忆摘要（用于注入到系统提示词）
    pub fn generate_summary(&self, query: &str, max_tokens: usize) -> String {
        let results = self.keyword_search(query, 10);
        if results.is_empty() {
            return String::new();
        }

        let mut parts = vec!["[图记忆]".to_string()];
        for node in results.iter().take(5) {
            let neighbors = self.neighbors(&node.id);
            let neighbor_names: Vec<&str> =
                neighbors.iter().take(3).map(|n| n.title.as_str()).collect();

            let line = if neighbor_names.is_empty() {
                format!(
                    "- [{}] {}: {}",
                    node.node_type.as_str(),
                    node.title,
                    node.content
                )
            } else {
                format!(
                    "- [{}] {}: {} (相关: {})",
                    node.node_type.as_str(),
                    node.title,
                    node.content,
                    neighbor_names.join(", ")
                )
            };

            // 粗略估算 token 数（4 字符 ≈ 1 token）
            let estimated_tokens = line.len() / 4;
            let current_tokens: usize = parts.iter().map(|p| p.len() / 4).sum();
            if current_tokens + estimated_tokens > max_tokens {
                break;
            }
            parts.push(line);
        }

        parts.join("\n")
    }

    // ── 辅助方法 ──

    /// 创建两个节点间的关系
    pub fn relate(
        &mut self,
        source_id: &str,
        target_id: &str,
        edge_type: MemoryEdgeType,
        weight: f64,
        evidence: Option<String>,
    ) -> Option<EdgeId> {
        if !self.nodes.contains_key(source_id) || !self.nodes.contains_key(target_id) {
            return None;
        }
        let edge = MemoryEdge::new(
            source_id.to_string(),
            target_id.to_string(),
            edge_type,
            weight,
            evidence,
        );
        Some(self.add_edge(edge))
    }

    /// 从记忆条目批量创建节点
    pub fn from_memory_entries(
        &mut self,
        entries: &[crate::persistent_memory::MemoryEntry],
    ) -> Vec<NodeId> {
        let mut ids = Vec::new();
        for entry in entries {
            let node_type = match entry.category {
                crate::persistent_memory::MemoryCategory::Decision => MemoryNodeType::Decision,
                crate::persistent_memory::MemoryCategory::Project => MemoryNodeType::Fact,
                crate::persistent_memory::MemoryCategory::Note => MemoryNodeType::Note,
                crate::persistent_memory::MemoryCategory::TaskProgress => {
                    MemoryNodeType::TaskContext
                }
                crate::persistent_memory::MemoryCategory::Checkpoint => MemoryNodeType::TaskContext,
            };
            let node = MemoryNode {
                id: format!("pm_{}", entry.id),
                node_type,
                title: entry.title.clone(),
                content: entry.content.clone(),
                importance: node_type.default_importance(),
                created_at: entry.created_at.timestamp() as u64,
                last_accessed_at: entry.updated_at.timestamp() as u64,
                access_count: entry.reference_count as u64,
                source: "persistent_memory".to_string(),
                tags: entry.tags.clone(),
                embedding: None,
            };
            ids.push(self.add_node(node));
        }
        ids
    }

    /// LRU 淘汰：移除最久未访问的节点
    fn evict_lru_node(&mut self) {
        let mut oldest_id: Option<NodeId> = None;
        let mut oldest_time = u64::MAX;

        for (id, node) in &self.nodes {
            if node.last_accessed_at < oldest_time {
                oldest_time = node.last_accessed_at;
                oldest_id = Some(id.clone());
            }
        }

        if let Some(id) = oldest_id {
            debug!("LRU 淘汰节点: {}", id);
            self.remove_node(&id);
        }
    }

    /// LRU 淘汰：移除最旧的边
    fn evict_lru_edge(&mut self) {
        let mut oldest_id: Option<EdgeId> = None;
        let mut oldest_time = u64::MAX;

        for (id, edge) in &self.edges {
            if edge.created_at < oldest_time {
                oldest_time = edge.created_at;
                oldest_id = Some(id.clone());
            }
        }

        if let Some(id) = oldest_id {
            self.remove_edge(&id);
        }
    }

    /// 清空所有节点和边
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.edges.clear();
        self.adjacency.clear();
        self.reverse_adjacency.clear();
    }

    /// 自动从对话消息中提取记忆（P1-2: Auto Memory Extraction）
    ///
    /// 借鉴 jcode 和 Claude Code 的记忆提取机制，在对话压缩时自动从消息中
    /// 提取关键信息并创建记忆节点。使用启发式规则识别：
    /// - 决策记录（"我决定", "选择", "采用" 等关键词）
    /// - 偏好设置（"偏好", "习惯", "喜欢" 等关键词）
    /// - 经验教训（"失败", "错误", "教训", "问题" 等关键词）
    /// - 架构知识（"架构", "设计", "模块" 等关键词）
    pub fn extract_from_messages(
        &mut self,
        messages: &[sinocode_models::types::ChatMessage],
    ) -> usize {
        let mut extracted = 0usize;

        for msg in messages {
            let content = msg.content.as_text();
            if content.len() < 20 || content.len() > 2000 {
                continue;
            }

            // 检测决策记录
            if let Some(title) = extract_decision(&content) {
                let node = MemoryNode::new(
                    MemoryNodeType::Decision,
                    title,
                    content.chars().take(300).collect(),
                    "auto_extracted".to_string(),
                );
                self.add_node(node);
                extracted += 1;
                continue;
            }

            // 检测偏好设置
            if let Some(title) = extract_preference(&content) {
                let node = MemoryNode::new(
                    MemoryNodeType::Preference,
                    title,
                    content.chars().take(300).collect(),
                    "auto_extracted".to_string(),
                );
                self.add_node(node);
                extracted += 1;
                continue;
            }

            // 检测经验教训
            if let Some(title) = extract_lesson(&content) {
                let node = MemoryNode::new(
                    MemoryNodeType::Lesson,
                    title,
                    content.chars().take(300).collect(),
                    "auto_extracted".to_string(),
                );
                self.add_node(node);
                extracted += 1;
                continue;
            }

            // 检测架构知识
            if let Some(title) = extract_architecture(&content) {
                let node = MemoryNode::new(
                    MemoryNodeType::Architecture,
                    title,
                    content.chars().take(300).collect(),
                    "auto_extracted".to_string(),
                );
                self.add_node(node);
                extracted += 1;
            }
        }

        if extracted > 0 {
            info!("自动记忆提取: 从消息中提取了 {} 条记忆", extracted);
        }
        extracted
    }
}

// =============================================================================
// 辅助函数
// =============================================================================

/// 获取当前 Unix 时间戳（秒）
fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// 生成节点 ID
fn generate_node_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let timestamp = current_unix_secs();
    format!("node_{}_{:016x}", timestamp, id)
}

/// 生成边 ID
fn generate_edge_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let timestamp = current_unix_secs();
    format!("edge_{}_{:016x}", timestamp, id)
}

// ── 自动记忆提取辅助函数 ──

/// 从文本中检测决策记录
fn extract_decision(text: &str) -> Option<String> {
    let decision_patterns = [
        "决定",
        "选择",
        "采用",
        "使用",
        "确定",
        "选定",
        "最终方案",
        "决策",
        "敲定",
        "定为",
        "decided",
        "chose",
        "selected",
        "picked",
    ];
    for pattern in &decision_patterns {
        if let Some(pos) = text.find(pattern) {
            let start = pos.saturating_sub(20);
            let end = (pos + pattern.len() + 50).min(text.len());
            let snippet: String = text.chars().skip(start).take(end - start).collect();
            return Some(format!("决策: {}", snippet.trim()));
        }
    }
    None
}

/// 从文本中检测偏好设置
fn extract_preference(text: &str) -> Option<String> {
    let preference_patterns = [
        "偏好",
        "习惯",
        "喜欢",
        "倾向于",
        "更愿意",
        "prefer",
        "preference",
        "like to",
        "tend to",
    ];
    for pattern in &preference_patterns {
        if let Some(pos) = text.find(pattern) {
            let start = pos.saturating_sub(15);
            let end = (pos + pattern.len() + 40).min(text.len());
            let snippet: String = text.chars().skip(start).take(end - start).collect();
            return Some(format!("偏好: {}", snippet.trim()));
        }
    }
    None
}

/// 从文本中检测经验教训
fn extract_lesson(text: &str) -> Option<String> {
    let lesson_patterns = [
        "失败",
        "错误",
        "教训",
        "问题",
        "踩坑",
        "不要",
        "避免",
        "注意",
        "小心",
        "不建议",
        "failed",
        "error",
        "mistake",
        "lesson",
        "avoid",
        "bug",
        "issue",
        "warning",
        "careful",
    ];
    for pattern in &lesson_patterns {
        if let Some(pos) = text.find(pattern) {
            let start = pos.saturating_sub(20);
            let end = (pos + pattern.len() + 50).min(text.len());
            let snippet: String = text.chars().skip(start).take(end - start).collect();
            return Some(format!("教训: {}", snippet.trim()));
        }
    }
    None
}

/// 从文本中检测架构知识
fn extract_architecture(text: &str) -> Option<String> {
    let architecture_patterns = [
        "架构",
        "设计",
        "模块",
        "分层",
        "组件",
        "接口",
        "API",
        "依赖",
        "服务",
        "微服务",
        "architecture",
        "design",
        "module",
        "component",
        "interface",
        "service",
        "layer",
        "dependency",
    ];
    for pattern in &architecture_patterns {
        if let Some(pos) = text.find(pattern) {
            let start = pos.saturating_sub(20);
            let end = (pos + pattern.len() + 50).min(text.len());
            let snippet: String = text.chars().skip(start).take(end - start).collect();
            return Some(format!("架构: {}", snippet.trim()));
        }
    }
    None
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_node(title: &str, content: &str, node_type: MemoryNodeType) -> MemoryNode {
        MemoryNode::new(
            node_type,
            title.to_string(),
            content.to_string(),
            "test".to_string(),
        )
    }

    #[test]
    fn test_add_and_get_node() {
        let mut graph = MemoryGraph::new(100, 500);
        let node = create_test_node("测试", "内容", MemoryNodeType::Fact);
        let id = graph.add_node(node);
        assert!(graph.get_node(&id).is_some());
        assert_eq!(graph.node_count(), 1);
    }

    #[test]
    fn test_add_edge() {
        let mut graph = MemoryGraph::new(100, 500);
        let n1 = graph.add_node(create_test_node("A", "节点A", MemoryNodeType::Fact));
        let n2 = graph.add_node(create_test_node("B", "节点B", MemoryNodeType::Decision));

        let edge = MemoryEdge::new(
            n1.clone(),
            n2.clone(),
            MemoryEdgeType::RelatedTo,
            0.8,
            Some("测试关系".to_string()),
        );
        let edge_id = graph.add_edge(edge);

        assert!(graph.edges.contains_key(&edge_id));
        assert_eq!(graph.outgoing_edges(&n1).len(), 1);
        // 双向关系应该自动添加反向边
        assert!(!graph.incoming_edges(&n1).is_empty());
    }

    #[test]
    fn test_remove_node_cleans_edges() {
        let mut graph = MemoryGraph::new(100, 500);
        let n1 = graph.add_node(create_test_node("A", "A", MemoryNodeType::Fact));
        let n2 = graph.add_node(create_test_node("B", "B", MemoryNodeType::Fact));

        graph.relate(&n1, &n2, MemoryEdgeType::RelatedTo, 0.5, None);
        assert!(graph.edge_count() > 0);

        graph.remove_node(&n1);
        assert_eq!(graph.node_count(), 1);
        // 边应该被清理
        assert!(graph.outgoing_edges(&n2).is_empty());
    }

    #[test]
    fn test_keyword_search() {
        let mut graph = MemoryGraph::new(100, 500);
        graph.add_node(create_test_node(
            "Rust 编程",
            "使用 Rust 语言开发",
            MemoryNodeType::Fact,
        ));
        graph.add_node(create_test_node(
            "Python 脚本",
            "Python 自动化脚本",
            MemoryNodeType::Note,
        ));
        graph.add_node(create_test_node(
            "Rust 异步",
            "tokio 异步运行时",
            MemoryNodeType::Decision,
        ));

        let results = graph.keyword_search("Rust", 10);
        assert_eq!(results.len(), 2);
        assert!(results.iter().any(|n| n.title.contains("Rust")));
    }

    #[test]
    fn test_bfs_traverse() {
        let mut graph = MemoryGraph::new(100, 500);
        let n1 = graph.add_node(create_test_node("根", "根节点", MemoryNodeType::Fact));
        let n2 = graph.add_node(create_test_node("子1", "子节点1", MemoryNodeType::Decision));
        let n3 = graph.add_node(create_test_node(
            "子2",
            "子节点2",
            MemoryNodeType::Architecture,
        ));

        graph.relate(&n1, &n2, MemoryEdgeType::RelatedTo, 0.8, None);
        graph.relate(&n2, &n3, MemoryEdgeType::DependsOn, 0.6, None);

        let ctx = GraphTraversalContext::default();
        let result = graph.bfs_traverse(std::slice::from_ref(&n1), &ctx);

        assert!(result.nodes.len() >= 2);
        assert!(result.depth_reached >= 1);
    }

    #[test]
    fn test_effective_importance_decay() {
        let mut node = create_test_node("测试", "内容", MemoryNodeType::Fact);
        node.importance = 1.0;

        // 刚创建，重要性应该接近 1.0
        let imp = node.effective_importance(30.0);
        assert!(imp > 0.9);

        // 模拟 60 天前访问
        node.last_accessed_at = current_unix_secs().saturating_sub(60 * 86400);
        let imp_decayed = node.effective_importance(30.0);
        assert!(
            imp_decayed < 0.5,
            "60天后应衰减到 0.25 左右, 实际: {}",
            imp_decayed
        );
    }

    #[test]
    fn test_lru_eviction() {
        let mut graph = MemoryGraph::new(3, 500);
        graph.add_node(create_test_node("A", "A", MemoryNodeType::Fact));
        graph.add_node(create_test_node("B", "B", MemoryNodeType::Fact));
        graph.add_node(create_test_node("C", "C", MemoryNodeType::Fact));
        assert_eq!(graph.node_count(), 3);

        // 添加第4个节点应该触发 LRU 淘汰
        graph.add_node(create_test_node("D", "D", MemoryNodeType::Fact));
        assert_eq!(graph.node_count(), 3);
    }

    #[test]
    fn test_generate_summary() {
        let mut graph = MemoryGraph::new(100, 500);
        let n1 = graph.add_node(create_test_node(
            "架构决策",
            "采用分层架构",
            MemoryNodeType::Decision,
        ));
        let n2 = graph.add_node(create_test_node(
            "数据库选择",
            "使用 PostgreSQL",
            MemoryNodeType::Decision,
        ));
        graph.relate(&n1, &n2, MemoryEdgeType::RelatedTo, 0.7, None);

        let summary = graph.generate_summary("架构", 500);
        assert!(summary.contains("[图记忆]"));
        assert!(summary.contains("架构决策"));
    }

    #[test]
    fn test_retrieve_context() {
        let mut graph = MemoryGraph::new(100, 500);
        let n1 = graph.add_node(create_test_node(
            "Rust 项目",
            "使用 Rust 开发",
            MemoryNodeType::Fact,
        ));
        let n2 = graph.add_node(create_test_node(
            "tokio 运行时",
            "异步运行时选择",
            MemoryNodeType::Decision,
        ));
        let _n3 = graph.add_node(create_test_node(
            "无关节点",
            "Python 脚本",
            MemoryNodeType::Note,
        ));

        graph.relate(&n1, &n2, MemoryEdgeType::DependsOn, 0.8, None);

        let result = graph.retrieve_context("Rust", std::slice::from_ref(&n1), 10);
        assert!(result.nodes.iter().any(|n| n.title.contains("Rust")));
        assert!(result.nodes.iter().any(|n| n.title.contains("tokio")));
        // 无关节点（与检索主题无关联）不应被召回
        assert!(!result.nodes.iter().any(|n| n.title.contains("无关节点")));
    }

    #[test]
    fn test_neighbors() {
        let mut graph = MemoryGraph::new(100, 500);
        let n1 = graph.add_node(create_test_node("中心", "中心节点", MemoryNodeType::Fact));
        let n2 = graph.add_node(create_test_node("邻居1", "邻居1", MemoryNodeType::Fact));
        let n3 = graph.add_node(create_test_node("邻居2", "邻居2", MemoryNodeType::Fact));

        graph.relate(&n1, &n2, MemoryEdgeType::RelatedTo, 0.5, None);
        graph.relate(&n1, &n3, MemoryEdgeType::RelatedTo, 0.5, None);

        let neighbors = graph.neighbors(&n1);
        assert_eq!(neighbors.len(), 2);
    }
}
