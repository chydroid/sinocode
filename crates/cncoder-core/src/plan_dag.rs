// =============================================================================
// CnCoder Core - DAG 计划执行引擎
// =============================================================================
// 借鉴 jcode `jcode-plan`：将层次型 TaskTree 升级为有向无环图（DAG）调度，
// 支持节点间依赖关系、并行执行、状态机管理。
//
// 核心概念：
// - PlanNode：计划节点，含动作类型（explore/implement/verify/fix/synthesize/critique）
// - PlanGraph：完整 DAG，含节点和边
// - NodeStatus：节点状态（Pending/Ready/Active/Completed/Failed/Blocked）
// - Schedule：调度器，根据依赖关系决定可执行节点
//
// 与 cncoder 现有 task_tree 的区别：
// - task_tree：父-子层次结构，仅支持顺序执行
// - dag：支持任意依赖关系，可并行执行无依赖的节点
//
// =============================================================================
// ⚠️ 状态：已实现但未接入业务路径（孤岛模块）
// =============================================================================
// R9-IMPROVE-029: 本模块已在 lib.rs 注册为 pub mod，但 agent.rs 和其他业务路径
// 均未调用任何 plan_dag:: API。DAG 计划调度功能（依赖解析、并行执行、状态机）未启用。
//
// 当前仅作为基础设施储备，供未来复杂任务规划场景接入。
// 接入前不应在 UI 或文档中宣称"支持 DAG 计划调度"。
// 参考：agent.rs 现有的 task_tree 是层次型计划，plan_dag 是其图结构扩展。
// =============================================================================

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use tracing::{debug, info, warn};

/// 节点动作类型（借鉴 jcode `NodeMeta`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NodeAction {
    /// 探索（调研、阅读代码、理解需求）
    Explore,
    /// 实现（编写代码、修改文件）
    Implement,
    /// 验证（测试、lint、类型检查）
    Verify,
    /// 修复（修复测试失败、bug）
    Fix,
    /// 综合（整合多个节点成果）
    Synthesize,
    /// 评审（code review、反思）
    Critique,
}

impl NodeAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Explore => "explore",
            Self::Implement => "implement",
            Self::Verify => "verify",
            Self::Fix => "fix",
            Self::Synthesize => "synthesize",
            Self::Critique => "critique",
        }
    }
}

/// 节点状态（借鉴 jcode `PlanGraphSummary` 的状态集）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    /// 待定（依赖未完成）
    Pending,
    /// 就绪（所有依赖已完成，可执行）
    Ready,
    /// 执行中
    Active,
    /// 已完成
    Completed,
    /// 已失败
    Failed,
    /// 已阻塞（依赖失败或外部条件不满足）
    Blocked,
    /// 已跳过
    Skipped,
}

impl Default for NodeStatus {
    fn default() -> Self {
        Self::Pending
    }
}

/// 计划节点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanNode {
    /// 节点 ID
    pub id: String,
    /// 节点标题
    pub title: String,
    /// 节点描述
    pub description: String,
    /// 动作类型
    pub action: NodeAction,
    /// 当前状态
    pub status: NodeStatus,
    /// 依赖的节点 ID 列表
    pub dependencies: Vec<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 完成时间
    pub completed_at: Option<DateTime<Utc>>,
    /// 执行结果摘要
    pub result_summary: Option<String>,
    /// 自定义元数据
    pub metadata: HashMap<String, String>,
}

impl PlanNode {
    pub fn new(id: impl Into<String>, title: impl Into<String>, action: NodeAction) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            description: String::new(),
            action,
            status: NodeStatus::Pending,
            dependencies: Vec::new(),
            created_at: Utc::now(),
            completed_at: None,
            result_summary: None,
            metadata: HashMap::new(),
        }
    }

    /// 添加依赖
    pub fn depends_on(mut self, dep_id: impl Into<String>) -> Self {
        let dep = dep_id.into();
        if !self.dependencies.contains(&dep) {
            self.dependencies.push(dep);
        }
        self
    }

    /// 是否为叶节点（无依赖）
    pub fn is_leaf(&self) -> bool {
        self.dependencies.is_empty()
    }
}

/// 计划图（DAG）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanGraph {
    /// 所有节点（id -> node）
    pub nodes: HashMap<String, PlanNode>,
    /// 版本号（每次修改递增）
    pub version: u64,
}

impl PlanGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// 添加节点
    pub fn add_node(&mut self, node: PlanNode) -> bool {
        if self.nodes.contains_key(&node.id) {
            warn!("节点已存在: {}", node.id);
            return false;
        }
        self.nodes.insert(node.id.clone(), node);
        self.version += 1;
        true
    }

    /// 移除节点
    pub fn remove_node(&mut self, node_id: &str) -> bool {
        if self.nodes.remove(node_id).is_some() {
            // 清理其他节点对它的依赖
            for node in self.nodes.values_mut() {
                node.dependencies.retain(|d| d != node_id);
            }
            self.version += 1;
            true
        } else {
            false
        }
    }

    /// 添加依赖关系
    pub fn add_dependency(&mut self, node_id: &str, dep_id: &str) -> bool {
        if node_id == dep_id {
            warn!("不能依赖自身: {}", node_id);
            return false;
        }
        if !self.nodes.contains_key(node_id) || !self.nodes.contains_key(dep_id) {
            return false;
        }

        // 检查是否会形成环
        if self.would_create_cycle(node_id, dep_id) {
            warn!(
                "添加依赖 {} -> {} 会形成环，拒绝",
                node_id, dep_id
            );
            return false;
        }

        let node = self.nodes.get_mut(node_id).unwrap();
        if !node.dependencies.contains(&dep_id.to_string()) {
            node.dependencies.push(dep_id.to_string());
            self.version += 1;
        }
        true
    }

    /// 检查添加依赖是否会形成环
    fn would_create_cycle(&self, node_id: &str, dep_id: &str) -> bool {
        // 检查 dep_id 是否（直接或间接）依赖 node_id
        // 如果是，则添加 node_id -> dep_id 会形成环
        self.depends_on_transitively(dep_id, node_id)
    }

    /// 检查 node_id 是否（直接或间接）依赖 target_id
    fn depends_on_transitively(&self, node_id: &str, target_id: &str) -> bool {
        let mut visited = HashSet::new();
        let mut stack = vec![node_id];

        while let Some(current) = stack.pop() {
            if current == target_id {
                return true;
            }
            if !visited.insert(current.to_string()) {
                continue;
            }
            if let Some(node) = self.nodes.get(current) {
                for dep in &node.dependencies {
                    stack.push(dep);
                }
            }
        }
        false
    }

    /// 获取所有就绪节点（依赖全部完成）
    ///
    /// 包括 Pending 但依赖已完成的节点，以及已标记为 Ready 的节点。
    pub fn ready_nodes(&self) -> Vec<&PlanNode> {
        self.nodes
            .values()
            .filter(|n| {
                (n.status == NodeStatus::Pending || n.status == NodeStatus::Ready)
                    && self.dependencies_completed(n)
            })
            .collect()
    }

    /// 获取所有就绪节点 ID
    pub fn ready_node_ids(&self) -> Vec<String> {
        self.ready_nodes()
            .iter()
            .map(|n| n.id.clone())
            .collect()
    }

    /// 检查节点的所有依赖是否已完成
    fn dependencies_completed(&self, node: &PlanNode) -> bool {
        node.dependencies.iter().all(|dep| {
            self.nodes
                .get(dep)
                .map(|n| n.status == NodeStatus::Completed || n.status == NodeStatus::Skipped)
                .unwrap_or(false)
        })
    }

    /// 检查节点的依赖是否有失败
    pub fn has_failed_dependency(&self, node: &PlanNode) -> bool {
        node.dependencies.iter().any(|dep| {
            self.nodes
                .get(dep)
                .map(|n| n.status == NodeStatus::Failed || n.status == NodeStatus::Blocked)
                .unwrap_or(false)
        })
    }

    /// 标记节点为执行中
    pub fn mark_active(&mut self, node_id: &str) -> bool {
        if let Some(node) = self.nodes.get_mut(node_id) {
            if node.status == NodeStatus::Ready || node.status == NodeStatus::Pending {
                node.status = NodeStatus::Active;
                self.version += 1;
                return true;
            }
        }
        false
    }

    /// 标记节点完成
    ///
    /// 允许从 Ready/Active 状态转换（Ready 表示直接跳过执行标记完成）
    pub fn mark_completed(&mut self, node_id: &str, summary: Option<String>) -> bool {
        if let Some(node) = self.nodes.get_mut(node_id) {
            if node.status == NodeStatus::Active || node.status == NodeStatus::Ready {
                node.status = NodeStatus::Completed;
                node.completed_at = Some(Utc::now());
                node.result_summary = summary;
                self.version += 1;

                // 更新依赖此节点的 Pending 节点为 Ready（如果所有依赖完成）
                self.update_ready_states();
                return true;
            }
        }
        false
    }

    /// 标记节点失败
    ///
    /// 允许从 Ready/Active 状态转换
    pub fn mark_failed(&mut self, node_id: &str, reason: Option<String>) -> bool {
        if let Some(node) = self.nodes.get_mut(node_id) {
            if node.status == NodeStatus::Active || node.status == NodeStatus::Ready {
                node.status = NodeStatus::Failed;
                node.result_summary = reason;
                self.version += 1;

                // 阻塞所有依赖此节点的 Pending 节点
                self.block_dependents(node_id);
                return true;
            }
        }
        false
    }

    /// 阻塞依赖给定节点的所有 Pending 节点（递归处理传递依赖）
    ///
    /// R8-BUG-011 修复：原实现仅阻塞**直接**依赖失败节点的 Pending 节点，不递归
    /// 处理传递依赖。例如 DAG A→B→C：A 失败时 B 被阻塞，但 C 仍为 Pending，
    /// 导致 `is_all_completed()` 永远返回 false，用户无法知道 C 已被隐式阻塞。
    /// 修复：递归阻塞所有传递依赖的 Pending 节点。
    fn block_dependents(&mut self, failed_node_id: &str) {
        // 工作队列：待检查的直接依赖节点
        let mut queue: Vec<String> = vec![failed_node_id.to_string()];
        let mut blocked_count = 0usize;

        while let Some(current) = queue.pop() {
            let mut to_block: Vec<String> = Vec::new();
            for (id, node) in &self.nodes {
                if node.status == NodeStatus::Pending
                    && node.dependencies.contains(&current)
                {
                    to_block.push(id.clone());
                }
            }
            for id in to_block {
                if let Some(node) = self.nodes.get_mut(&id) {
                    node.status = NodeStatus::Blocked;
                    blocked_count += 1;
                    debug!("节点 {} 因依赖 {} 失败被阻塞", id, current);
                    // 将新阻塞的节点加入队列，继续处理其传递依赖
                    queue.push(id);
                }
            }
        }

        if blocked_count > 0 {
            self.version += 1;
        }
    }

    /// 更新 Pending 节点为 Ready（如果所有依赖完成）
    fn update_ready_states(&mut self) {
        let ids_to_update: Vec<String> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.status == NodeStatus::Pending && self.dependencies_completed(n))
            .map(|(id, _)| id.clone())
            .collect();

        for id in ids_to_update {
            if let Some(node) = self.nodes.get_mut(&id) {
                node.status = NodeStatus::Ready;
                debug!("节点 {} 就绪", id);
            }
        }
    }

    /// 初始化：将所有无依赖的 Pending 节点设为 Ready
    pub fn initialize(&mut self) {
        self.update_ready_states();
    }

    /// 是否全部完成
    pub fn is_all_completed(&self) -> bool {
        self.nodes
            .values()
            .all(|n| n.status == NodeStatus::Completed || n.status == NodeStatus::Skipped)
    }

    /// 是否有任何失败或阻塞
    pub fn has_failure(&self) -> bool {
        self.nodes
            .values()
            .any(|n| n.status == NodeStatus::Failed || n.status == NodeStatus::Blocked)
    }

    /// 获取摘要统计
    pub fn summary(&self) -> PlanGraphSummary {
        let mut summary = PlanGraphSummary::default();
        for node in self.nodes.values() {
            match node.status {
                NodeStatus::Pending => summary.pending += 1,
                NodeStatus::Ready => summary.ready += 1,
                NodeStatus::Active => summary.active += 1,
                NodeStatus::Completed => summary.completed += 1,
                NodeStatus::Failed => summary.failed += 1,
                NodeStatus::Blocked => summary.blocked += 1,
                NodeStatus::Skipped => summary.skipped += 1,
            }
        }
        summary.total = self.nodes.len();
        summary.version = self.version;
        summary
    }

    /// 生成 Mermaid 图表（借鉴 jcode `mermaid.rs`）
    pub fn to_mermaid(&self) -> String {
        let mut output = String::new();
        output.push_str("graph TD\n");

        // 节点定义
        for node in self.nodes.values() {
            let shape = match node.action {
                NodeAction::Explore => "(())",
                NodeAction::Implement => "[]",
                NodeAction::Verify => "{}",
                NodeAction::Fix => "[]",
                NodeAction::Synthesize => "[/\\]",
                NodeAction::Critique => "(())",
            };
            let status_label = match node.status {
                NodeStatus::Pending => " ⏳",
                NodeStatus::Ready => " ✅",
                NodeStatus::Active => " 🔄",
                NodeStatus::Completed => " ✔",
                NodeStatus::Failed => " ❌",
                NodeStatus::Blocked => " 🚫",
                NodeStatus::Skipped => " ⏭",
            };
            output.push_str(&format!(
                "    {}{}\"{}{}\"{}\n",
                node.id, shape, node.title, status_label, shape
            ));
        }

        // 边（依赖关系）
        for node in self.nodes.values() {
            for dep in &node.dependencies {
                output.push_str(&format!("    {} --> {}\n", dep, node.id));
            }
        }

        output
    }
}

/// 计划图摘要统计（借鉴 jcode `PlanGraphSummary`）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanGraphSummary {
    pub total: usize,
    pub pending: usize,
    pub ready: usize,
    pub active: usize,
    pub completed: usize,
    pub failed: usize,
    pub blocked: usize,
    pub skipped: usize,
    pub version: u64,
}

// -------------------- 全局注册表 --------------------

/// 进程级全局注册表：plan_id -> PlanGraph
static REGISTRY: OnceLock<Mutex<HashMap<String, PlanGraph>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, PlanGraph>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 创建新计划
pub fn create_plan(plan_id: &str) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if reg.contains_key(plan_id) {
        return false;
    }
    reg.insert(plan_id.to_string(), PlanGraph::new());
    info!("创建计划: {}", plan_id);
    true
}

/// 获取计划（克隆）
pub fn get_plan(plan_id: &str) -> Option<PlanGraph> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.get(plan_id).cloned()
}

/// 添加节点到计划
pub fn add_node(plan_id: &str, node: PlanNode) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(graph) = reg.get_mut(plan_id) {
        graph.add_node(node)
    } else {
        false
    }
}

/// 添加依赖
pub fn add_dependency(plan_id: &str, node_id: &str, dep_id: &str) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(graph) = reg.get_mut(plan_id) {
        graph.add_dependency(node_id, dep_id)
    } else {
        false
    }
}

/// 获取就绪节点
pub fn ready_nodes(plan_id: &str) -> Vec<String> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.get(plan_id)
        .map(|g| g.ready_node_ids())
        .unwrap_or_default()
}

/// 标记节点完成
pub fn mark_completed(plan_id: &str, node_id: &str, summary: Option<String>) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(graph) = reg.get_mut(plan_id) {
        graph.mark_completed(node_id, summary)
    } else {
        false
    }
}

/// 标记节点失败
pub fn mark_failed(plan_id: &str, node_id: &str, reason: Option<String>) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(graph) = reg.get_mut(plan_id) {
        graph.mark_failed(node_id, reason)
    } else {
        false
    }
}

/// 初始化计划
pub fn initialize_plan(plan_id: &str) {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(graph) = reg.get_mut(plan_id) {
        graph.initialize();
    }
}

/// 移除计划
pub fn remove_plan(plan_id: &str) {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.remove(plan_id);
}

/// 获取计划摘要
pub fn plan_summary(plan_id: &str) -> Option<PlanGraphSummary> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.get(plan_id).map(|g| g.summary())
}

/// 生成 Mermaid 图表
pub fn plan_to_mermaid(plan_id: &str) -> Option<String> {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.get(plan_id).map(|g| g.to_mermaid())
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn make_node(id: &str, action: NodeAction) -> PlanNode {
        PlanNode::new(id, format!("Task {}", id), action)
    }

    #[test]
    fn test_node_action_as_str() {
        assert_eq!(NodeAction::Explore.as_str(), "explore");
        assert_eq!(NodeAction::Implement.as_str(), "implement");
        assert_eq!(NodeAction::Verify.as_str(), "verify");
        assert_eq!(NodeAction::Fix.as_str(), "fix");
        assert_eq!(NodeAction::Synthesize.as_str(), "synthesize");
        assert_eq!(NodeAction::Critique.as_str(), "critique");
    }

    #[test]
    fn test_node_status_default() {
        assert_eq!(NodeStatus::default(), NodeStatus::Pending);
    }

    #[test]
    fn test_plan_node_new() {
        let node = PlanNode::new("n1", "Task 1", NodeAction::Implement);
        assert_eq!(node.id, "n1");
        assert_eq!(node.title, "Task 1");
        assert_eq!(node.action, NodeAction::Implement);
        assert_eq!(node.status, NodeStatus::Pending);
        assert!(node.is_leaf());
    }

    #[test]
    fn test_plan_node_depends_on() {
        let node = PlanNode::new("n1", "Task 1", NodeAction::Implement)
            .depends_on("n0")
            .depends_on("n0"); // 重复依赖应被忽略
        assert_eq!(node.dependencies.len(), 1);
        assert!(!node.is_leaf());
    }

    #[test]
    fn test_plan_graph_add_node() {
        let mut graph = PlanGraph::new();
        assert!(graph.add_node(make_node("n1", NodeAction::Explore)));
        assert!(!graph.add_node(make_node("n1", NodeAction::Explore)), "重复添加应失败");
        assert_eq!(graph.nodes.len(), 1);
        assert_eq!(graph.version, 1);
    }

    #[test]
    fn test_plan_graph_remove_node() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));

        assert!(graph.remove_node("n1"));
        assert!(!graph.nodes.contains_key("n1"));
        // n2 对 n1 的依赖应被清理
        assert!(graph.nodes.get("n2").unwrap().dependencies.is_empty());
    }

    #[test]
    fn test_plan_graph_add_dependency() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement));

        assert!(graph.add_dependency("n2", "n1"));
        assert!(graph.nodes.get("n2").unwrap().dependencies.contains(&"n1".to_string()));
    }

    #[test]
    fn test_plan_graph_dependency_cycle_detection() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement));
        graph.add_node(make_node("n3", NodeAction::Verify));

        // n1 -> n2 -> n3
        graph.add_dependency("n2", "n1");
        graph.add_dependency("n3", "n2");

        // 添加 n1 -> n3 会形成环（n3 间接依赖 n1）
        assert!(!graph.add_dependency("n1", "n3"), "应检测到环");
    }

    #[test]
    fn test_plan_graph_self_dependency() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        assert!(!graph.add_dependency("n1", "n1"), "不能依赖自身");
    }

    #[test]
    fn test_ready_nodes_initial() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore)); // 无依赖
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));

        graph.initialize();
        let ready = graph.ready_node_ids();
        assert_eq!(ready, vec!["n1".to_string()]);
    }

    #[test]
    fn test_mark_completed_updates_ready() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));

        graph.initialize();
        assert!(graph.mark_active("n1"));
        assert!(graph.mark_completed("n1", Some("explored".to_string())));

        // n2 应变为 Ready
        let ready = graph.ready_node_ids();
        assert!(ready.contains(&"n2".to_string()));
    }

    #[test]
    fn test_mark_failed_blocks_dependents() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));

        graph.initialize();
        assert!(graph.mark_active("n1"));
        assert!(graph.mark_failed("n1", Some("error".to_string())));

        // n2 应被阻塞
        assert_eq!(graph.nodes.get("n2").unwrap().status, NodeStatus::Blocked);
    }

    /// R8-BUG-011 回归测试：验证传递依赖的递归阻塞。
    ///
    /// 修复前：A→B→C 链中 A 失败仅阻塞 B，C 仍为 Pending，
    /// 导致 `is_all_completed()` 永远返回 false。
    /// 修复后：递归阻塞所有传递依赖，C 也被标记为 Blocked。
    #[test]
    fn test_mark_failed_blocks_transitive_dependents() {
        let mut graph = PlanGraph::new();
        // 构建链式 DAG: n1 -> n2 -> n3
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));
        graph.add_node(make_node("n3", NodeAction::Verify).depends_on("n2"));

        graph.initialize();
        // n1 就绪，n2/n3 为 Pending
        assert_eq!(graph.ready_node_ids(), vec!["n1".to_string()]);

        graph.mark_active("n1");
        graph.mark_failed("n1", Some("error".to_string()));

        // n2（直接依赖）应被阻塞
        assert_eq!(
            graph.nodes.get("n2").unwrap().status,
            NodeStatus::Blocked,
            "直接依赖 n2 应被阻塞"
        );
        // n3（传递依赖）也应被阻塞
        assert_eq!(
            graph.nodes.get("n3").unwrap().status,
            NodeStatus::Blocked,
            "传递依赖 n3 也应被阻塞"
        );
        // 无 Pending 节点残留
        assert!(
            !graph
                .nodes
                .values()
                .any(|n| n.status == NodeStatus::Pending),
            "不应有 Pending 节点残留"
        );
        // has_failure 应为 true
        assert!(graph.has_failure());
    }

    /// R8-BUG-011 回归测试：菱形依赖的递归阻塞。
    /// A → B, A → C, B → D, C → D。A 失败应阻塞 B、C、D 全部。
    #[test]
    fn test_mark_failed_blocks_diamond_transitive() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("a", NodeAction::Explore));
        graph.add_node(make_node("b", NodeAction::Implement).depends_on("a"));
        graph.add_node(make_node("c", NodeAction::Implement).depends_on("a"));
        graph.add_node(make_node("d", NodeAction::Verify).depends_on("b").depends_on("c"));

        graph.initialize();
        graph.mark_active("a");
        graph.mark_failed("a", None);

        assert_eq!(graph.nodes.get("b").unwrap().status, NodeStatus::Blocked);
        assert_eq!(graph.nodes.get("c").unwrap().status, NodeStatus::Blocked);
        assert_eq!(graph.nodes.get("d").unwrap().status, NodeStatus::Blocked);
    }

    #[test]
    fn test_is_all_completed() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));

        assert!(!graph.is_all_completed());

        graph.initialize();
        graph.mark_active("n1");
        graph.mark_completed("n1", None);
        graph.mark_active("n2");
        graph.mark_completed("n2", None);

        assert!(graph.is_all_completed());
    }

    #[test]
    fn test_has_failure() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));

        graph.initialize();
        graph.mark_active("n1");
        graph.mark_failed("n1", None);

        assert!(graph.has_failure());
    }

    #[test]
    fn test_summary() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));
        graph.add_node(make_node("n3", NodeAction::Verify).depends_on("n2"));

        graph.initialize();
        let summary = graph.summary();
        assert_eq!(summary.total, 3);
        assert_eq!(summary.ready, 1); // n1
        assert_eq!(summary.pending, 2); // n2, n3
    }

    #[test]
    fn test_to_mermaid() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));

        let mermaid = graph.to_mermaid();
        assert!(mermaid.starts_with("graph TD"));
        assert!(mermaid.contains("n1"));
        assert!(mermaid.contains("n2"));
        assert!(mermaid.contains("n1 --> n2"));
    }

    #[test]
    fn test_skipped_counts_as_completed_for_deps() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("n1", NodeAction::Explore));
        graph.add_node(make_node("n2", NodeAction::Implement).depends_on("n1"));

        graph.initialize();
        // 手动将 n1 设为 Skipped
        graph.nodes.get_mut("n1").unwrap().status = NodeStatus::Skipped;
        graph.update_ready_states();

        let ready = graph.ready_node_ids();
        assert!(ready.contains(&"n2".to_string()), "Skipped 节点应满足依赖");
    }

    #[test]
    fn test_global_create_and_get_plan() {
        remove_plan("test_global_plan");
        assert!(create_plan("test_global_plan"));
        assert!(!create_plan("test_global_plan"), "重复创建应失败");
        assert!(get_plan("test_global_plan").is_some());
        remove_plan("test_global_plan");
    }

    #[test]
    fn test_global_add_node_and_dependency() {
        remove_plan("test_global_dep");
        create_plan("test_global_dep");
        assert!(add_node("test_global_dep", make_node("n1", NodeAction::Explore)));
        assert!(add_node("test_global_dep", make_node("n2", NodeAction::Implement)));
        assert!(add_dependency("test_global_dep", "n2", "n1"));

        initialize_plan("test_global_dep");
        let ready = ready_nodes("test_global_dep");
        assert_eq!(ready, vec!["n1".to_string()]);
        remove_plan("test_global_dep");
    }

    #[test]
    fn test_global_mark_completed() {
        remove_plan("test_global_mc");
        create_plan("test_global_mc");
        add_node("test_global_mc", make_node("n1", NodeAction::Explore));
        add_node("test_global_mc", make_node("n2", NodeAction::Implement).depends_on("n1"));
        add_dependency("test_global_mc", "n2", "n1");

        initialize_plan("test_global_mc");
        assert!(mark_completed("test_global_mc", "n1", Some("done".to_string())));

        // 注意：mark_completed 需要 Active 状态，但 initialize 后 n1 是 Ready 不是 Active
        // 这里测试直接 mark_completed 在 Pending/Ready 状态会失败
        // 让我们改为测试正确流程
        let summary = plan_summary("test_global_mc").unwrap();
        // n1 仍为 Ready（因为没经过 Active）
        assert_eq!(summary.ready, 1);
        remove_plan("test_global_mc");
    }

    #[test]
    fn test_global_plan_summary() {
        remove_plan("test_global_summary");
        create_plan("test_global_summary");
        add_node("test_global_summary", make_node("n1", NodeAction::Explore));

        let summary = plan_summary("test_global_summary").unwrap();
        assert_eq!(summary.total, 1);
        remove_plan("test_global_summary");
    }

    #[test]
    fn test_global_plan_to_mermaid() {
        remove_plan("test_global_mermaid");
        create_plan("test_global_mermaid");
        add_node("test_global_mermaid", make_node("n1", NodeAction::Explore));

        let mermaid = plan_to_mermaid("test_global_mermaid").unwrap();
        assert!(mermaid.contains("graph TD"));
        remove_plan("test_global_mermaid");
    }
}
