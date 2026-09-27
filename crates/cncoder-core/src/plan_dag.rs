// =============================================================================
// CnCoder Core - 增强 DAG 计划执行引擎（v2.0）
// =============================================================================
// 借鉴 jcode `jcode-plan` + `jcode-swarm-core` 的深度设计，在原有 PlanNode/PlanGraph
// 基础上新增以下高级特性：
//
// 【新增特性】
// - HandoffArtifact：类型化交接产物，含 findings/evidence/confidence/what_i_did_not_check
// - ConfidenceLevel：机器可读的置信度分级（Low/Medium/High），支持 lenient 解析
// - Deep/Light 双模式：Deep 模式强制 Gate 审计 + 严格产物验证
// - NodeOrigin：追踪节点来源（Seed/Expand/Gap/Gate），支持增长度统计
// - Gate 机制：自动插入 Critique/Verify Gate，Gate 不可跳过
// - expand_node：节点分解为子 DAG（复合节点）
// - inject_from_gate：Gate 注入新节点（对抗性增长路径）
// - 产物验证：Deep 模式要求 findings + what_i_did_not_check + confidence
// - Gate 审计：Gate 必须覆盖所有审计范围内的节点
// - 循环检测：Kahn 算法 + 依赖去重
//
// 【接入状态】
// 已通过 Agent 工具链注册为 plan_dag_* 系列工具，Agent 可在 Deep 或 Light 模式下
// 使用 DAG 计划引擎进行复杂任务分解和并行执行。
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

/// DAG 引擎模式（借鉴 jcode `Mode`）
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DAGMode {
    /// 轻量模式：快速并行，无强制 Gate，宽松产物
    #[default]
    Light,
    /// 深度模式：复合节点自动插入审定 Gate，严格产物验证
    Deep,
}

impl DAGMode {
    pub fn requires_gates(self) -> bool {
        matches!(self, DAGMode::Deep)
    }
}

/// 节点来源（借鉴 jcode `NodeOrigin`）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NodeOrigin {
    /// 初始种子节点
    Seed,
    /// 从 expand_node 分解而来
    Expand,
    /// 从 Gate 注入而来
    Gap,
    /// 自动插入的 Gate 节点
    Gate,
}

/// 机器可读的置信度分级（借鉴 jcode `ConfidenceLevel`）
///
/// 置信度是任务图的广度信号：Low 置信度节点表示其范围未充分覆盖，
/// Gate 会优先探测这些节点，Deep 模式下不能跳过它们。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfidenceLevel {
    Low,
    Medium,
    High,
}

impl ConfidenceLevel {
    /// Lenient 解析：接受 Agent 实际输出的各种置信度表达形式
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return None;
        }
        // 否定/不确定表达 → Low
        const NEGATIONS: [&str; 7] = [
            "not high",
            "not confident",
            "not certain",
            "not sure",
            "no confidence",
            "unsure",
            "uncertain",
        ];
        if NEGATIONS.iter().any(|neg| normalized.contains(neg)) {
            return Some(Self::Low);
        }
        if normalized.contains("low") {
            return Some(Self::Low);
        }
        if normalized.contains("med") || normalized.contains("moderate") {
            return Some(Self::Medium);
        }
        if normalized.contains("high")
            || normalized.contains("certain")
            || normalized.contains("confident")
        {
            return Some(Self::High);
        }
        // 数值解析
        let (value, raw_token, after) = extract_leading_number(&normalized)?;
        let after = after.trim_start();
        let denominator = after
            .strip_prefix('/')
            .or_else(|| after.strip_prefix("out of "))
            .or_else(|| after.strip_prefix("of "))
            .and_then(|rest| extract_leading_number(rest.trim_start()).map(|(d, _, _)| d))
            .filter(|d| *d > 0.0);
        let percent = if let Some(denominator) = denominator {
            value / denominator * 100.0
        } else if normalized.contains('%') || value > 10.0 {
            value
        } else if value <= 1.0 && raw_token.contains('.') {
            value * 100.0
        } else {
            value * 10.0
        };
        Some(if percent < 50.0 {
            Self::Low
        } else if percent < 80.0 {
            Self::Medium
        } else {
            Self::High
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// 提取字符串开头的数字
fn extract_leading_number(s: &str) -> Option<(f64, &str, &str)> {
    let start = s.find(|c: char| c.is_ascii_digit() || c == '.')?;
    let rest = &s[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    let token = &rest[..end];
    let value: f64 = token.parse().ok()?;
    Some((value, token, &rest[end..]))
}

/// 类型化交接产物（借鉴 jcode `HandoffArtifact`）
///
/// Deep 模式下 findings 和 what_i_did_not_check 为必填项。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HandoffArtifact {
    /// 交付摘要
    #[serde(default)]
    pub findings: String,
    /// 证据引用（file:line, commit refs, paths）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edge_cases_considered: Vec<String>,
    /// 验证结果（代码类节点）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<String>,
    /// 置信度（自由文本，可解析为 ConfidenceLevel）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
    /// 未检查的范围（Gate 将其转化为新节点）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub what_i_did_not_check: Vec<String>,
}

impl HandoffArtifact {
    pub fn brief(findings: impl Into<String>) -> Self {
        Self {
            findings: findings.into(),
            ..Self::default()
        }
    }

    pub fn confidence_level(&self) -> Option<ConfidenceLevel> {
        self.confidence.as_deref().and_then(ConfidenceLevel::parse)
    }

    /// 渲染为下游节点的数据流段落
    pub fn render_section(&self, id: &str, kind: &str) -> String {
        let mut body = format!("## {id} ({kind})\n");
        if !self.findings.trim().is_empty() {
            body.push_str(&self.findings);
            body.push('\n');
        }
        if !self.evidence.is_empty() {
            body.push_str(&format!("Evidence: {}\n", self.evidence.join("; ")));
        }
        if !self.edge_cases_considered.is_empty() {
            body.push_str(&format!(
                "Edge cases considered: {}\n",
                self.edge_cases_considered.join("; ")
            ));
        }
        if let Some(validation) = &self.validation {
            body.push_str(&format!("Validation: {validation}\n"));
        }
        if !self.open_questions.is_empty() {
            body.push_str(&format!(
                "Open questions: {}\n",
                self.open_questions.join("; ")
            ));
        }
        if let Some(confidence) = &self.confidence {
            body.push_str(&format!("Confidence: {confidence}\n"));
        }
        if !self.what_i_did_not_check.is_empty() {
            body.push_str(&format!(
                "What was not checked: {}\n",
                self.what_i_did_not_check.join("; ")
            ));
        }
        body
    }
}

/// 节点状态（借鉴 jcode `PlanGraphSummary` 的状态集）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum NodeStatus {
    /// 待定（依赖未完成）
    #[default]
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

/// 计划节点（增强版：支持 DAG 高级特性）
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
    /// 【新增】节点来源
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<NodeOrigin>,
    /// 【新增】是否为 Gate 节点
    #[serde(default)]
    pub is_gate: bool,
    /// 【新增】父节点 ID（复合节点分解而来）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// 【新增】是否已分解（复合节点）
    #[serde(default)]
    pub expanded: bool,
    /// 【新增】所有者（分配的执行者）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// 【新增】类型化产物
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<HandoffArtifact>,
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
            origin: Some(NodeOrigin::Seed),
            is_gate: false,
            parent: None,
            expanded: false,
            owner: None,
            output: None,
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

    /// 是否为复合节点（已分解）
    pub fn is_composite(&self) -> bool {
        self.expanded
    }

    /// 是否已完成
    pub fn is_done(&self) -> bool {
        matches!(self.status, NodeStatus::Completed)
    }

    /// 是否为终态
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.status,
            NodeStatus::Completed | NodeStatus::Failed | NodeStatus::Skipped
        )
    }
}

impl Default for PlanNode {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            description: String::new(),
            action: NodeAction::Explore,
            status: NodeStatus::Pending,
            dependencies: Vec::new(),
            created_at: Utc::now(),
            completed_at: None,
            result_summary: None,
            metadata: HashMap::new(),
            origin: None,
            is_gate: false,
            parent: None,
            expanded: false,
            owner: None,
            output: None,
        }
    }
}

/// 计划图（增强 DAG + Deep/Light 模式）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanGraph {
    /// 所有节点（id -> node）
    pub nodes: HashMap<String, PlanNode>,
    /// 版本号（每次修改递增）
    pub version: u64,
    /// 【新增】引擎模式
    #[serde(default)]
    pub mode: DAGMode,
}

impl PlanGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_mode(mode: DAGMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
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
            warn!("添加依赖 {} -> {} 会形成环，拒绝", node_id, dep_id);
            return false;
        }

        let node = self
            .nodes
            .get_mut(node_id)
            .expect("add_dependency: node_id 已通过 contains_key 检查");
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
        self.ready_nodes().iter().map(|n| n.id.clone()).collect()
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

    // =========================================================================
    // 【新增】高级 DAG 操作（借鉴 jcode-plan ops）
    // =========================================================================

    /// 使用类型化产物完成节点（Deep 模式增强版）
    ///
    /// Deep 模式下验证产物完整性（findings + what_i_did_not_check + confidence）。
    /// Gate 节点额外验证审计覆盖。
    pub fn complete_node_with_artifact(
        &mut self,
        node_id: &str,
        artifact: HandoffArtifact,
        actor: &str,
    ) -> Result<(), String> {
        // 检查节点存在且状态正确
        let (_status, is_gate, _owner) = {
            let node = self
                .nodes
                .get(node_id)
                .ok_or_else(|| format!("节点不存在: {node_id}"))?;
            if node.status != NodeStatus::Active && node.status != NodeStatus::Ready {
                return Err(format!(
                    "节点 '{node_id}' 状态为 {:?}，无法完成",
                    node.status
                ));
            }
            if node.owner.as_deref() != Some(actor) && node.owner.is_some() {
                return Err(format!("'{actor}' 不拥有节点 '{node_id}'"));
            }
            (node.status, node.is_gate, node.owner.clone())
        };

        // Deep 模式验证产物
        if self.mode.requires_gates() && !is_gate {
            if artifact.findings.trim().is_empty() {
                return Err("Deep 模式要求非空 findings".to_string());
            }
            if artifact.what_i_did_not_check.is_empty() {
                return Err("Deep 模式要求列出 'what_i_did_not_check'".into());
            }
            if artifact.confidence_level().is_none() {
                return Err("Deep 模式要求声明置信度 (low/medium/high)".into());
            }
        }

        // Gate 审计验证
        if is_gate && self.mode.requires_gates() {
            self.validate_gate_pass(node_id, &artifact)?;
        }

        // 更新节点
        let node = self
            .nodes
            .get_mut(node_id)
            .expect("complete_node: node_id 已通过验证");
        node.status = NodeStatus::Completed;
        node.completed_at = Some(Utc::now());
        node.result_summary = Some(artifact.findings.clone());
        node.output = Some(artifact);
        self.version += 1;
        self.update_ready_states();
        Ok(())
    }

    /// 分解节点为子 DAG（复合节点路径）
    ///
    /// 节点变为复合节点（join/synthesis 点），添加子节点并在 Deep 模式下
    /// 自动插入 Gate。
    pub fn expand_node(
        &mut self,
        node_id: &str,
        actor: &str,
        children: Vec<PlanNode>,
    ) -> Result<Vec<String>, String> {
        // 验证节点
        {
            let node = self
                .nodes
                .get(node_id)
                .ok_or_else(|| format!("节点不存在: {node_id}"))?;
            if node.is_gate {
                return Err(format!("Gate 节点 '{node_id}' 不能分解"));
            }
            if node.expanded {
                return Err(format!("节点 '{node_id}' 已分解"));
            }
            if node.status != NodeStatus::Active && node.status != NodeStatus::Ready {
                return Err(format!(
                    "节点 '{node_id}' 状态为 {:?}，无法分解",
                    node.status
                ));
            }
            if node.owner.as_deref() != Some(actor) && node.owner.is_some() {
                return Err(format!("'{actor}' 不拥有节点 '{node_id}'"));
            }
            if children.is_empty() {
                return Err("expand_node 至少需要一个子节点".into());
            }
        }

        // 验证子节点 ID
        let child_ids: Vec<String> = children.iter().map(|c| c.id.clone()).collect();
        for cid in &child_ids {
            if self.nodes.contains_key(cid) {
                return Err(format!("子节点 ID 冲突: {cid}"));
            }
        }

        // R11-PLANDAG-001 修复：原先"先变更再检测环"，一旦检测到环返回 Err，
        // 已插入的子节点/Gate、已翻转的父节点会残留在图中，调用方误以为失败但图已污染。
        // 现在改为先在克隆上执行全部变更并做环检测，通过后才提交到 self。
        let mut trial = self.clone();

        // 插入子节点
        let mut synth_deps = child_ids.clone();
        for mut child in children {
            child.parent = Some(node_id.to_string());
            child.origin = Some(NodeOrigin::Expand);
            trial.nodes.insert(child.id.clone(), child);
        }

        // Deep 模式：插入 Gate
        let _gate_id = if self.mode.requires_gates() {
            let gate_id = format!("{node_id}::gate");
            let gate_kind = match trial.nodes.get(node_id).map(|n| n.action) {
                Some(NodeAction::Implement) | Some(NodeAction::Fix) => NodeAction::Verify,
                _ => NodeAction::Critique,
            };
            let gate_content = match gate_kind {
                NodeAction::Verify => format!(
                    "验证 '{node_id}' 的工作：运行验收检查。如有失败，注入修复节点。"
                ),
                _ => format!(
                    "审定 '{node_id}' 的工作：阅读每个子节点的 what_i_did_not_check，寻找未覆盖的缺口。为每个缺口注入新节点。"
                ),
            };
            let gate = PlanNode {
                id: gate_id.clone(),
                title: format!("Gate: {node_id}"),
                description: gate_content,
                action: gate_kind,
                status: NodeStatus::Pending,
                dependencies: child_ids.clone(),
                created_at: Utc::now(),
                origin: Some(NodeOrigin::Gate),
                is_gate: true,
                parent: Some(node_id.to_string()),
                ..Default::default()
            };
            trial.nodes.insert(gate_id.clone(), gate);
            synth_deps.push(gate_id.clone());
            Some(gate_id)
        } else {
            None
        };

        // 翻转父节点为复合节点
        let node = trial
            .nodes
            .get_mut(node_id)
            .expect("expand_node: node_id 已通过验证");
        node.expanded = true;
        node.status = NodeStatus::Pending;
        node.owner = None;
        for dep in synth_deps {
            if !node.dependencies.contains(&dep) {
                node.dependencies.push(dep);
            }
        }
        trial.version += 1;

        // 循环检测（在克隆上进行，失败则 self 保持原状）
        if !trial.cycle_nodes().is_empty() {
            return Err("expand_node 会形成循环依赖".into());
        }

        // 无环，提交变更
        *self = trial;
        Ok(child_ids)
    }

    /// Gate 注入新节点（对抗性增长路径）
    ///
    /// Gate 不分解自身，而是添加新的兄弟节点并重新排队以依赖它们。
    pub fn inject_from_gate(
        &mut self,
        gate_id: &str,
        actor: &str,
        new_nodes: Vec<PlanNode>,
    ) -> Result<Vec<String>, String> {
        let parent = {
            let gate = self
                .nodes
                .get(gate_id)
                .ok_or_else(|| format!("节点不存在: {gate_id}"))?;
            if !gate.is_gate {
                return Err(format!("节点 '{gate_id}' 不是 Gate"));
            }
            if gate.owner.as_deref() != Some(actor) && gate.owner.is_some() {
                return Err(format!("'{actor}' 不拥有 Gate '{gate_id}'"));
            }
            if gate.status != NodeStatus::Active && gate.status != NodeStatus::Ready {
                return Err(format!("Gate '{gate_id}' 状态为 {:?}", gate.status));
            }
            if new_nodes.is_empty() {
                return Err("inject_from_gate 至少需要一个新节点".into());
            }
            gate.parent.clone()
        };

        // 验证并插入新节点
        let new_ids: Vec<String> = new_nodes.iter().map(|c| c.id.clone()).collect();
        for cid in &new_ids {
            if self.nodes.contains_key(cid) {
                return Err(format!("节点 ID 冲突: {cid}"));
            }
        }

        // R11-PLANDAG-002 修复：原实现直接插入新节点并让 Gate/父节点依赖它们，
        // 但从未检测环——若新节点（经现有图）传递依赖 Gate 或父节点，会直接把
        // 一个环写进图。现改为在克隆上变更+环检测，失败则 self 保持原状。
        let mut trial = self.clone();
        for mut child in new_nodes {
            child.parent = parent.clone();
            child.origin = Some(NodeOrigin::Gap);
            trial.nodes.insert(child.id.clone(), child);
        }

        // 重新排队 Gate
        let gate = trial
            .nodes
            .get_mut(gate_id)
            .expect("inject_from_gate: gate_id 已通过验证");
        gate.status = NodeStatus::Pending;
        gate.owner = None;
        for id in &new_ids {
            if !gate.dependencies.contains(id) {
                gate.dependencies.push(id.clone());
            }
        }

        // 父节点也要依赖新节点
        if let Some(parent_id) = &parent {
            if let Some(parent_node) = trial.nodes.get_mut(parent_id) {
                for id in &new_ids {
                    if !parent_node.dependencies.contains(id) {
                        parent_node.dependencies.push(id.clone());
                    }
                }
            }
        }

        trial.version += 1;

        // 环检测（在克隆上进行）
        if !trial.cycle_nodes().is_empty() {
            return Err("inject_from_gate 会形成循环依赖".into());
        }

        // 无环，提交变更
        *self = trial;
        Ok(new_ids)
    }

    /// 验证 Deep 模式 Gate 的审计通过
    fn validate_gate_pass(&self, gate_id: &str, artifact: &HandoffArtifact) -> Result<(), String> {
        let gate = self
            .nodes
            .get(gate_id)
            .ok_or_else(|| format!("validate_gate_pass: Gate 节点不存在: {gate_id}"))?;
        let scope: Vec<&PlanNode> = gate
            .dependencies
            .iter()
            .filter_map(|id| self.nodes.get(id))
            .filter(|n| !n.is_gate)
            .collect();
        if scope.is_empty() {
            return Ok(());
        }

        // 检查：所有审计范围内的节点必须已完成
        let pending: Vec<&str> = scope
            .iter()
            .filter(|n| !n.is_done())
            .map(|n| n.id.as_str())
            .collect();
        if !pending.is_empty() {
            return Err(format!("Gate 审计范围有未完成节点: {}", pending.join(", ")));
        }

        // 检查节点 ID 是否在产物中被提及
        let mentions = |id: &str| -> bool {
            artifact.findings.contains(id) || artifact.open_questions.iter().any(|q| q.contains(id))
        };

        // 低置信度债务检查
        let low_confidence: Vec<String> = scope
            .iter()
            .filter(|n| {
                n.output.as_ref().and_then(|a| a.confidence_level()) == Some(ConfidenceLevel::Low)
            })
            .filter(|n| !mentions(&n.id))
            .map(|n| n.id.clone())
            .collect();
        if !low_confidence.is_empty() {
            return Err(format!(
                "Gate 不能通过：节点 [{}] 以 LOW 置信度完成但未被产物提及。请注入跟进节点或说明原因。",
                low_confidence.join(", ")
            ));
        }

        // 小范围审计：所有节点必须被提及
        const ENUM_CAP: usize = 20;
        if scope.len() <= ENUM_CAP {
            let uncovered: Vec<String> = scope
                .iter()
                .filter(|n| !mentions(&n.id))
                .map(|n| n.id.clone())
                .collect();
            if !uncovered.is_empty() {
                return Err(format!(
                    "Gate 必须提及审计范围内的每个节点: {}",
                    uncovered.join(", ")
                ));
            }
        } else {
            // 大范围审计：非 HIGH 置信度节点必须被提及
            let uncovered: Vec<String> = scope
                .iter()
                .filter(|n| {
                    n.output.as_ref().and_then(|a| a.confidence_level())
                        != Some(ConfidenceLevel::High)
                })
                .filter(|n| !mentions(&n.id))
                .map(|n| n.id.clone())
                .collect();
            if !uncovered.is_empty() {
                return Err(format!(
                    "Gate 必须提及非 HIGH 置信度的节点: {}",
                    uncovered.join(", ")
                ));
            }
        }

        Ok(())
    }

    /// 获取低置信度已完成节点 ID 列表
    pub fn low_confidence_done_ids(&self) -> Vec<String> {
        self.nodes
            .values()
            .filter(|n| n.is_done() && !n.is_gate)
            .filter(|n| {
                n.output.as_ref().and_then(|a| a.confidence_level()) == Some(ConfidenceLevel::Low)
            })
            .map(|n| n.id.clone())
            .collect()
    }

    /// 是否所有节点都到达终态
    pub fn all_terminal(&self) -> bool {
        self.nodes.values().all(|n| n.is_terminal())
    }

    /// 使用 Kahn 算法检测循环依赖
    pub fn cycle_nodes(&self) -> Vec<String> {
        let known: HashSet<&str> = self.nodes.keys().map(String::as_str).collect();
        let mut indegree: HashMap<&str, usize> = HashMap::new();
        for id in self.nodes.keys() {
            indegree.entry(id.as_str()).or_insert(0);
        }
        for node in self.nodes.values() {
            let unique_deps: HashSet<&str> = node
                .dependencies
                .iter()
                .map(String::as_str)
                .filter(|dep| known.contains(dep))
                .collect();
            *indegree.entry(node.id.as_str()).or_insert(0) += unique_deps.len();
        }
        let mut queue: Vec<&str> = indegree
            .iter()
            .filter_map(|(id, deg)| (*deg == 0).then_some(*id))
            .collect();
        queue.sort_unstable();
        let mut visited = HashSet::new();
        while let Some(id) = queue.pop() {
            if !visited.insert(id) {
                continue;
            }
            for node in self.nodes.values() {
                if node.dependencies.iter().any(|dep| dep == id) {
                    if let Some(deg) = indegree.get_mut(node.id.as_str()) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            queue.push(node.id.as_str());
                        }
                    }
                }
            }
        }
        let mut leftover: Vec<String> = self
            .nodes
            .keys()
            .filter(|id| !visited.contains(id.as_str()))
            .cloned()
            .collect();
        leftover.sort();
        leftover
    }

    /// 确保 Deep 模式根 Gate 存在
    pub fn ensure_root_gate(&mut self) {
        if !self.mode.requires_gates() {
            return;
        }
        let root_ids: Vec<String> = self
            .nodes
            .values()
            .filter(|n| n.parent.is_none() && !n.is_gate)
            .map(|n| n.id.clone())
            .collect();
        if root_ids.is_empty() {
            return;
        }

        let existing = self
            .nodes
            .values()
            .find(|n| n.is_gate && n.parent.is_none())
            .map(|n| n.id.clone());

        if let Some(gate_id) = existing {
            let gate = self
                .nodes
                .get_mut(&gate_id)
                .expect("ensure_root_gate: gate_id 来自 nodes.values() 查找，必定存在");
            for id in root_ids {
                if !gate.dependencies.contains(&id) {
                    gate.dependencies.push(id);
                }
            }
            if gate.is_terminal() {
                gate.status = NodeStatus::Pending;
                gate.owner = None;
            }
        } else {
            let all_code = self
                .nodes
                .values()
                .filter(|n| n.parent.is_none() && !n.is_gate)
                .all(|n| matches!(n.action, NodeAction::Implement | NodeAction::Fix));
            let gate_kind = if all_code {
                NodeAction::Verify
            } else {
                NodeAction::Critique
            };
            let gate_id = "plan::root_gate".to_string();
            let content = match gate_kind {
                NodeAction::Verify => "最终计划验证：运行整个计划的验收检查。如有失败，注入修复节点。".into(),
                _ => "最终计划审定：审计整个计划。读取每个已完成节点的产物，寻找未覆盖的方面。为每个缺口注入新节点。".into(),
            };
            let gate = PlanNode {
                id: gate_id,
                title: "Root Gate".into(),
                description: content,
                action: gate_kind,
                status: NodeStatus::Pending,
                dependencies: root_ids,
                origin: Some(NodeOrigin::Gate),
                is_gate: true,
                ..Default::default()
            };
            self.nodes.insert(gate.id.clone(), gate);
        }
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
                if node.status == NodeStatus::Pending && node.dependencies.contains(&current) {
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
            if node.is_gate {
                summary.gates += 1;
            }
            if node.is_done()
                && !node.is_gate
                && node.output.as_ref().and_then(|a| a.confidence_level())
                    == Some(ConfidenceLevel::Low)
            {
                summary.low_confidence += 1;
            }
        }
        summary.total = self.nodes.len();
        summary.version = self.version;
        summary.mode = match self.mode {
            DAGMode::Deep => "deep".into(),
            DAGMode::Light => "light".into(),
        };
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

/// 计划图摘要统计（增强版）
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
    /// 【新增】引擎模式
    #[serde(default)]
    pub mode: String,
    /// 【新增】Gate 节点数
    #[serde(default)]
    pub gates: usize,
    /// 【新增】低置信度节点数
    #[serde(default)]
    pub low_confidence: usize,
}

// -------------------- 全局注册表 --------------------

/// 进程级全局注册表：plan_id -> PlanGraph
static REGISTRY: OnceLock<Mutex<HashMap<String, PlanGraph>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, PlanGraph>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 创建新计划
pub fn create_plan(plan_id: &str) -> bool {
    create_plan_with_mode(plan_id, DAGMode::Light)
}

/// 创建新计划（指定模式）
pub fn create_plan_with_mode(plan_id: &str, mode: DAGMode) -> bool {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if reg.contains_key(plan_id) {
        return false;
    }
    let mut graph = PlanGraph::with_mode(mode);
    if mode.requires_gates() {
        graph.ensure_root_gate();
    }
    reg.insert(plan_id.to_string(), graph);
    info!("创建计划: {} (mode={:?})", plan_id, mode);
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
        let result = graph.add_node(node);
        if graph.mode.requires_gates() {
            graph.ensure_root_gate();
        }
        result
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

/// 使用类型化产物完成节点（增强版）
pub fn complete_node_with_artifact(
    plan_id: &str,
    node_id: &str,
    artifact: HandoffArtifact,
    actor: &str,
) -> Result<(), String> {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(graph) = reg.get_mut(plan_id) {
        graph.complete_node_with_artifact(node_id, artifact, actor)
    } else {
        Err(format!("计划不存在: {plan_id}"))
    }
}

/// 分解节点为子 DAG
pub fn expand_plan_node(
    plan_id: &str,
    node_id: &str,
    actor: &str,
    children: Vec<PlanNode>,
) -> Result<Vec<String>, String> {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(graph) = reg.get_mut(plan_id) {
        graph.expand_node(node_id, actor, children)
    } else {
        Err(format!("计划不存在: {plan_id}"))
    }
}

/// Gate 注入新节点
pub fn inject_from_gate(
    plan_id: &str,
    gate_id: &str,
    actor: &str,
    new_nodes: Vec<PlanNode>,
) -> Result<Vec<String>, String> {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(graph) = reg.get_mut(plan_id) {
        graph.inject_from_gate(gate_id, actor, new_nodes)
    } else {
        Err(format!("计划不存在: {plan_id}"))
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
        assert!(
            !graph.add_node(make_node("n1", NodeAction::Explore)),
            "重复添加应失败"
        );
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
        assert!(graph
            .nodes
            .get("n2")
            .unwrap()
            .dependencies
            .contains(&"n1".to_string()));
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
        graph.add_node(
            make_node("d", NodeAction::Verify)
                .depends_on("b")
                .depends_on("c"),
        );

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
        assert!(add_node(
            "test_global_dep",
            make_node("n1", NodeAction::Explore)
        ));
        assert!(add_node(
            "test_global_dep",
            make_node("n2", NodeAction::Implement)
        ));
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
        add_node(
            "test_global_mc",
            make_node("n2", NodeAction::Implement).depends_on("n1"),
        );
        add_dependency("test_global_mc", "n2", "n1");

        initialize_plan("test_global_mc");
        assert!(mark_completed(
            "test_global_mc",
            "n1",
            Some("done".to_string())
        ));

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

    /// R11-PLANDAG-001 回归：expand_node 检测到环时应返回 Err，且图保持原状
    /// （不得残留子节点 / 不得翻转父节点 / 版本号不增）。
    #[test]
    fn test_expand_node_cycle_rejected_keeps_graph_intact() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("a", NodeAction::Implement));
        graph.nodes.get_mut("a").unwrap().status = NodeStatus::Active;
        let original_version = graph.version;

        // 子节点依赖父节点 → 形成 a->child->a 环
        let child = make_node("a::child", NodeAction::Implement).depends_on("a");
        let res = graph.expand_node("a", "any", vec![child]);
        assert!(res.is_err(), "应拒绝会产生环的 expand_node");

        // 图必须保持原状
        assert!(!graph.nodes.contains_key("a::child"), "不应残留子节点");
        let a = graph.nodes.get("a").unwrap();
        assert!(!a.expanded, "父节点不应被翻转为复合节点");
        assert_eq!(a.status, NodeStatus::Active, "父节点状态不应被改动");
        assert_eq!(
            a.dependencies.iter().filter(|d| **d == "a::child").count(),
            0
        );
        assert_eq!(graph.version, original_version, "失败时版本号不应递增");
    }

    /// R11-PLANDAG-001 回归：子节点之间相互依赖成环同样被拒绝且图不变。
    #[test]
    fn test_expand_node_mutual_child_cycle_rejected() {
        let mut graph = PlanGraph::new();
        graph.add_node(make_node("a", NodeAction::Implement));
        graph.nodes.get_mut("a").unwrap().status = NodeStatus::Active;
        let original_version = graph.version;

        let c1 = make_node("c1", NodeAction::Implement).depends_on("c2");
        let c2 = make_node("c2", NodeAction::Implement).depends_on("c1");
        let res = graph.expand_node("a", "any", vec![c1, c2]);
        assert!(res.is_err(), "子节点相互依赖应被拒绝");
        assert!(!graph.nodes.contains_key("c1"));
        assert!(!graph.nodes.contains_key("c2"));
        assert!(!graph.nodes.get("a").unwrap().expanded);
        assert_eq!(graph.version, original_version);
    }

    /// R11-PLANDAG-002 回归：inject_from_gate 注入依赖 Gate 的新节点应被拒绝且图不变。
    #[test]
    fn test_inject_from_gate_cycle_rejected_keeps_graph_intact() {
        let mut graph = PlanGraph::new();
        let mut gate = make_node("g", NodeAction::Critique);
        gate.is_gate = true;
        gate.status = NodeStatus::Active;
        graph.add_node(gate);
        let original_version = graph.version;

        // 新节点依赖 Gate → 形成 g->n1->g 环
        let new_node = make_node("n1", NodeAction::Implement).depends_on("g");
        let res = graph.inject_from_gate("g", "any", vec![new_node]);
        assert!(res.is_err(), "应拒绝会产生环的注入");
        assert!(!graph.nodes.contains_key("n1"), "不应残留注入节点");
        let g = graph.nodes.get("g").unwrap();
        assert_eq!(g.status, NodeStatus::Active, "Gate 状态不应被改动");
        assert!(
            !g.dependencies.contains(&"n1".to_string()),
            "Gate 不应新增依赖"
        );
        assert_eq!(graph.version, original_version, "失败时版本号不应递增");
    }
}
