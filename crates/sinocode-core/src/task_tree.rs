// =============================================================================
// SinoCode Core - Tree-shaped Task Tracking（树形任务跟踪）
// =============================================================================
// 借鉴 MiMo-Code 的树形任务系统：
// 1. 任务有层级 ID：T1, T1.1, T1.2, T2, T2.1, T2.1.1, ...
// 2. 父子关系：父任务包含子任务
// 3. 完成传播：子任务全部完成时父任务自动标记为可完成
// 4. 树形序列化：Markdown 缩进表示层级
//
// 与平面 TodoWrite 互补：本模块提供结构化的树形任务管理
// =============================================================================

use std::path::Path;

use crate::error::CoreResult;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::info;

/// 任务状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// 待处理
    Pending,
    /// 进行中
    InProgress,
    /// 已完成
    Completed,
    /// 已取消
    Cancelled,
}

impl TaskStatus {
    /// 是否已完成（Completed 或 Cancelled）
    pub fn is_done(&self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }

    /// 转为字符串
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }

    /// 从字符串解析
    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// 显示图标
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Pending => "○",
            Self::InProgress => "◐",
            Self::Completed => "●",
            Self::Cancelled => "✕",
        }
    }
}

/// 任务优先级
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskPriority {
    Low,
    #[default]
    Medium,
    High,
    Critical,
}

impl TaskPriority {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

/// 树形任务节点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNode {
    /// 任务 ID（如 "T1", "T1.1", "T1.1.1"）
    pub id: String,
    /// 任务标题
    pub title: String,
    /// 任务描述
    pub description: String,
    /// 任务状态
    pub status: TaskStatus,
    /// 优先级
    pub priority: TaskPriority,
    /// 子任务
    pub children: Vec<TaskNode>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 更新时间
    pub updated_at: DateTime<Utc>,
}

impl TaskNode {
    /// 创建新的根任务
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            id: id.into(),
            title: title.into(),
            description: String::new(),
            status: TaskStatus::Pending,
            priority: TaskPriority::default(),
            children: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// 设置描述
    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    /// 设置优先级
    pub fn with_priority(mut self, priority: TaskPriority) -> Self {
        self.priority = priority;
        self
    }

    /// 设置状态
    pub fn with_status(mut self, status: TaskStatus) -> Self {
        self.status = status;
        self.updated_at = Utc::now();
        self
    }

    /// 添加子任务
    pub fn add_child(&mut self, child: TaskNode) {
        self.children.push(child);
        self.updated_at = Utc::now();
    }

    /// 是否为叶子节点（无子任务）
    pub fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    /// 深度（叶子节点深度为 0）
    pub fn depth(&self) -> usize {
        if self.children.is_empty() {
            0
        } else {
            1 + self.children.iter().map(|c| c.depth()).max().unwrap_or(0)
        }
    }

    /// 总任务数（包含自身和所有后代）
    pub fn total_count(&self) -> usize {
        1 + self.children.iter().map(|c| c.total_count()).sum::<usize>()
    }

    /// 已完成的任务数
    pub fn completed_count(&self) -> usize {
        let self_count = if self.status.is_done() { 1 } else { 0 };
        self_count
            + self
                .children
                .iter()
                .map(|c| c.completed_count())
                .sum::<usize>()
    }

    /// 完成率（0.0 - 1.0）
    pub fn completion_rate(&self) -> f64 {
        let total = self.total_count();
        if total == 0 {
            return 0.0;
        }
        self.completed_count() as f64 / total as f64
    }

    /// 是否所有子任务都已完成
    pub fn all_children_done(&self) -> bool {
        !self.children.is_empty() && self.children.iter().all(|c| c.status.is_done())
    }

    /// 查找任务（按 ID）
    pub fn find(&self, id: &str) -> Option<&TaskNode> {
        if self.id == id {
            return Some(self);
        }
        for child in &self.children {
            if let Some(found) = child.find(id) {
                return Some(found);
            }
        }
        None
    }

    /// 查找任务（可变引用）
    pub fn find_mut(&mut self, id: &str) -> Option<&mut TaskNode> {
        if self.id == id {
            return Some(self);
        }
        for child in &mut self.children {
            if let Some(found) = child.find_mut(id) {
                return Some(found);
            }
        }
        None
    }

    /// 遍历所有任务（深度优先）
    pub fn traverse<F: FnMut(&TaskNode, usize)>(&self, mut f: F) {
        fn traverse_inner<F: FnMut(&TaskNode, usize)>(node: &TaskNode, depth: usize, f: &mut F) {
            f(node, depth);
            for child in &node.children {
                traverse_inner(child, depth + 1, f);
            }
        }
        traverse_inner(self, 0, &mut f);
    }

    /// 生成下一个子任务 ID
    ///
    /// 如果当前任务是 "T1" 且有 2 个子任务，下一个子任务 ID 为 "T1.3"
    pub fn next_child_id(&self) -> String {
        format!("{}.{}", self.id, self.children.len() + 1)
    }

    /// 获取 ID 的层级深度
    pub fn id_depth(&self) -> usize {
        self.id.split('.').count()
    }
}

/// 任务树
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskTree {
    /// 根任务列表
    pub roots: Vec<TaskNode>,
}

impl TaskTree {
    /// 创建空任务树
    pub fn new() -> Self {
        Self { roots: Vec::new() }
    }

    /// 添加根任务
    pub fn add_root(&mut self, task: TaskNode) {
        self.roots.push(task);
    }

    /// 添加根任务（便捷方法，自动生成 ID）
    pub fn add_root_task(&mut self, title: impl Into<String>) -> &mut TaskNode {
        let id = format!("T{}", self.roots.len() + 1);
        let task = TaskNode::new(id, title);
        self.roots.push(task);
        self.roots.last_mut().unwrap()
    }

    /// 添加子任务
    pub fn add_subtask(
        &mut self,
        parent_id: &str,
        title: impl Into<String>,
    ) -> Option<&mut TaskNode> {
        for root in &mut self.roots {
            if let Some(parent) = root.find_mut(parent_id) {
                let child_id = parent.next_child_id();
                let child = TaskNode::new(child_id, title);
                parent.add_child(child);
                return parent.children.last_mut();
            }
        }
        None
    }

    /// 更新任务状态
    pub fn set_status(&mut self, task_id: &str, status: TaskStatus) -> bool {
        for root in &mut self.roots {
            if let Some(task) = root.find_mut(task_id) {
                task.status = status;
                task.updated_at = Utc::now();
                // 如果标记为完成，且所有子任务未完成，自动完成所有子任务
                if status == TaskStatus::Completed {
                    // R13-TASK-001 修复：原只遍历 task.children 一层，
                    // 孙级及以下后代保持 Pending，父完成而后代未完成。
                    // 改为递归完成整棵子树。
                    Self::complete_subtree(task);
                }
                return true;
            }
        }
        false
    }

    /// 查找任务
    pub fn find(&self, id: &str) -> Option<&TaskNode> {
        for root in &self.roots {
            if let Some(found) = root.find(id) {
                return Some(found);
            }
        }
        None
    }

    /// 查找任务（可变引用）
    pub fn find_mut(&mut self, id: &str) -> Option<&mut TaskNode> {
        for root in &mut self.roots {
            if let Some(found) = root.find_mut(id) {
                return Some(found);
            }
        }
        None
    }

    /// 总任务数
    pub fn total_count(&self) -> usize {
        self.roots.iter().map(|r| r.total_count()).sum()
    }

    /// 已完成任务数
    pub fn completed_count(&self) -> usize {
        self.roots.iter().map(|r| r.completed_count()).sum()
    }

    /// 完成率
    pub fn completion_rate(&self) -> f64 {
        let total = self.total_count();
        if total == 0 {
            return 0.0;
        }
        self.completed_count() as f64 / total as f64
    }

    /// 检查是否可以完成父任务（所有子任务已完成）
    pub fn can_complete_parent(&self, task_id: &str) -> bool {
        if let Some(task) = self.find(task_id) {
            return task.all_children_done();
        }
        false
    }

    /// 自动传播完成状态：如果所有子任务完成，自动完成父任务
    pub fn propagate_completion(&mut self) -> usize {
        let mut completed = 0;
        for root in &mut self.roots {
            completed += Self::propagate_completion_recursive(root);
        }
        if completed > 0 {
            info!("自动完成 {} 个父任务", completed);
        }
        completed
    }

    /// 递归传播完成状态
    fn propagate_completion_recursive(node: &mut TaskNode) -> usize {
        let mut count = 0;
        for child in &mut node.children {
            count += Self::propagate_completion_recursive(child);
        }
        // 如果有子任务且全部完成，且自身未完成，自动完成
        if !node.children.is_empty()
            && node.all_children_done()
            && node.status == TaskStatus::Pending
        {
            node.status = TaskStatus::Completed;
            node.updated_at = Utc::now();
            count += 1;
        }
        count
    }

    /// 递归将整棵子树标记为完成（含所有层级的后代）。
    ///
    /// R13-TASK-001 修复：set_status 将父任务置为 Completed 时原只完成直接子任务，
    /// 孙级及以下后代仍是 Pending，形成"父完成、后代未完成"的不一致树。
    fn complete_subtree(node: &mut TaskNode) {
        for child in &mut node.children {
            if !child.status.is_done() {
                child.status = TaskStatus::Completed;
                child.updated_at = Utc::now();
            }
            Self::complete_subtree(child);
        }
    }

    /// 转为 Markdown（缩进表示层级）
    pub fn to_markdown(&self) -> String {
        let mut md = String::from("# 任务树\n\n");
        for root in &self.roots {
            Self::node_to_markdown(&mut md, root, 0);
        }
        md
    }

    /// 递归生成 Markdown
    fn node_to_markdown(md: &mut String, node: &TaskNode, depth: usize) {
        let indent = "  ".repeat(depth);
        let checkbox = match node.status {
            TaskStatus::Pending => "[ ]",
            TaskStatus::InProgress => "[~]",
            TaskStatus::Completed => "[x]",
            TaskStatus::Cancelled => "[-]",
        };
        md.push_str(&format!(
            "{}- {} **{}** {}\n",
            indent, checkbox, node.id, node.title
        ));
        if !node.description.is_empty() {
            md.push_str(&format!("{}  {}\n", indent, node.description));
        }
        for child in &node.children {
            Self::node_to_markdown(md, child, depth + 1);
        }
    }

    /// 从 Markdown 解析
    pub fn from_markdown(md: &str) -> CoreResult<Self> {
        let mut tree = Self::new();
        let mut stack: Vec<(usize, TaskNode)> = Vec::new();

        for line in md.lines() {
            let trimmed = line.trim_end();

            // 跳过空行和标题
            if trimmed.is_empty() || trimmed.starts_with("# ") {
                continue;
            }

            // 解析缩进
            let indent: usize = trimmed.len() - trimmed.trim_start().len();
            let depth = indent / 2; // 每级 2 个空格
            let content = trimmed.trim_start();

            // 解析任务行: "- [ ] **T1** 标题" 或 "- [x] **T1.1** 标题"
            if let Some(rest) = content.strip_prefix("- ") {
                let (status, rest) = Self::parse_checkbox(rest);
                let (id, title) = Self::parse_id_and_title(rest);

                let node = TaskNode {
                    id,
                    title,
                    description: String::new(),
                    status,
                    priority: TaskPriority::default(),
                    children: Vec::new(),
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                };

                // 根据深度插入到正确的位置
                // 弹出栈中深度 >= 当前的节点
                while !stack.is_empty() && stack.last().map(|(d, _)| *d >= depth).unwrap_or(false) {
                    let (_, completed_node) = stack.pop().unwrap();
                    if stack.is_empty() {
                        // 根节点
                        tree.roots.push(completed_node);
                    } else {
                        // 添加为父节点的子节点
                        let parent = stack.last_mut().unwrap();
                        parent.1.children.push(completed_node);
                    }
                }

                stack.push((depth, node));
            } else if !content.is_empty() && !stack.is_empty() {
                // 描述行（缩进的非任务行）
                if let Some(last) = stack.last_mut() {
                    if last.1.description.is_empty() {
                        last.1.description = content.trim().to_string();
                    } else {
                        last.1.description.push('\n');
                        last.1.description.push_str(content.trim());
                    }
                }
            }
        }

        // 处理栈中剩余的节点
        while let Some((_, node)) = stack.pop() {
            match stack.last_mut() {
                Some(parent) => parent.1.children.push(node),
                None => tree.roots.push(node),
            }
        }

        Ok(tree)
    }

    /// 解析 checkbox
    fn parse_checkbox(s: &str) -> (TaskStatus, &str) {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix("[x]") {
            (TaskStatus::Completed, rest.trim_start())
        } else if let Some(rest) = s.strip_prefix("[ ]") {
            (TaskStatus::Pending, rest.trim_start())
        } else if let Some(rest) = s.strip_prefix("[~]") {
            (TaskStatus::InProgress, rest.trim_start())
        } else if let Some(rest) = s.strip_prefix("[-]") {
            (TaskStatus::Cancelled, rest.trim_start())
        } else {
            (TaskStatus::Pending, s)
        }
    }

    /// 解析 ID 和标题
    fn parse_id_and_title(s: &str) -> (String, String) {
        let s = s.trim();
        // 格式: **T1** 标题
        if let Some(rest) = s.strip_prefix("**") {
            if let Some(end) = rest.find("**") {
                let id = rest[..end].to_string();
                let title = rest[end + 2..].trim().to_string();
                return (id, title);
            }
        }
        // 没有粗体 ID，尝试从开头解析
        (String::new(), s.to_string())
    }

    /// 获取进度摘要
    pub fn progress_summary(&self) -> String {
        format!(
            "任务: {}/{} ({:.0}%)",
            self.completed_count(),
            self.total_count(),
            self.completion_rate() * 100.0
        )
    }

    /// 获取所有任务（扁平列表）
    pub fn flatten(&self) -> Vec<(&TaskNode, usize)> {
        fn collect<'a>(node: &'a TaskNode, depth: usize, out: &mut Vec<(&'a TaskNode, usize)>) {
            out.push((node, depth));
            for child in &node.children {
                collect(child, depth + 1, out);
            }
        }
        let mut result = Vec::new();
        for root in &self.roots {
            collect(root, 0, &mut result);
        }
        result
    }

    /// 保存任务树到磁盘（`.sinocode/task_tree.md`）
    ///
    /// 异步版本，使用 `tokio::fs`。复用 `to_markdown()` 序列化。
    /// 目录不存在时自动创建。
    pub async fn save_to_disk(&self, project_root: &Path) -> CoreResult<()> {
        let dir = project_root.join(".sinocode");
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join("task_tree.md");
        let md = self.to_markdown();
        tokio::fs::write(&path, md).await?;
        info!("任务树已保存到 {:?}", path);
        Ok(())
    }

    /// 从磁盘加载任务树（`.sinocode/task_tree.md`）
    ///
    /// 异步版本。文件不存在时返回空树（不视为错误）。
    pub async fn load_from_disk(project_root: &Path) -> CoreResult<Self> {
        let path = project_root.join(".sinocode").join("task_tree.md");
        if !path.exists() {
            return Ok(Self::new());
        }
        let md = tokio::fs::read_to_string(&path).await?;
        Self::from_markdown(&md)
    }

    /// 保存任务树到磁盘（同步版本，用于测试）
    pub fn save_to_disk_sync(&self, project_root: &Path) -> CoreResult<()> {
        let dir = project_root.join(".sinocode");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("task_tree.md");
        let md = self.to_markdown();
        std::fs::write(&path, md)?;
        Ok(())
    }

    /// 从磁盘加载任务树（同步版本，用于测试）
    pub fn load_from_disk_sync(project_root: &Path) -> CoreResult<Self> {
        let path = project_root.join(".sinocode").join("task_tree.md");
        if !path.exists() {
            return Ok(Self::new());
        }
        let md = std::fs::read_to_string(&path)?;
        Self::from_markdown(&md)
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_task_status_is_done() {
        assert!(TaskStatus::Completed.is_done());
        assert!(TaskStatus::Cancelled.is_done());
        assert!(!TaskStatus::Pending.is_done());
        assert!(!TaskStatus::InProgress.is_done());
    }

    #[test]
    fn test_task_status_roundtrip() {
        for status in [
            TaskStatus::Pending,
            TaskStatus::InProgress,
            TaskStatus::Completed,
            TaskStatus::Cancelled,
        ] {
            let s = status.as_str();
            let back = TaskStatus::parse_str(s).unwrap();
            assert_eq!(status, back);
        }
    }

    #[test]
    fn test_task_node_new() {
        let node = TaskNode::new("T1", "测试任务");
        assert_eq!(node.id, "T1");
        assert_eq!(node.title, "测试任务");
        assert_eq!(node.status, TaskStatus::Pending);
        assert!(node.is_leaf());
    }

    #[test]
    fn test_task_node_with_description() {
        let node = TaskNode::new("T1", "标题").with_description("描述内容");
        assert_eq!(node.description, "描述内容");
    }

    #[test]
    fn test_task_node_add_child() {
        let mut parent = TaskNode::new("T1", "父任务");
        let child = TaskNode::new("T1.1", "子任务");
        parent.add_child(child);
        assert!(!parent.is_leaf());
        assert_eq!(parent.children.len(), 1);
    }

    #[test]
    fn test_task_node_depth() {
        let mut root = TaskNode::new("T1", "root");
        let mut child = TaskNode::new("T1.1", "child");
        let grandchild = TaskNode::new("T1.1.1", "grandchild");
        child.add_child(grandchild);
        root.add_child(child.clone());
        assert_eq!(root.depth(), 2);
        assert_eq!(child.depth(), 1);
    }

    #[test]
    fn test_task_node_total_count() {
        let mut root = TaskNode::new("T1", "root");
        let child1 = TaskNode::new("T1.1", "child1");
        let child2 = TaskNode::new("T1.2", "child2");
        root.add_child(child1);
        root.add_child(child2);
        assert_eq!(root.total_count(), 3);
    }

    #[test]
    fn test_task_node_completed_count() {
        let mut root = TaskNode::new("T1", "root").with_status(TaskStatus::Completed);
        let child1 = TaskNode::new("T1.1", "child1").with_status(TaskStatus::Completed);
        let child2 = TaskNode::new("T1.2", "child2").with_status(TaskStatus::Pending);
        root.add_child(child1);
        root.add_child(child2);
        assert_eq!(root.completed_count(), 2);
        assert!((root.completion_rate() - (2.0 / 3.0)).abs() < 0.01);
    }

    #[test]
    fn test_task_node_all_children_done() {
        let mut root = TaskNode::new("T1", "root");
        let child1 = TaskNode::new("T1.1", "child1").with_status(TaskStatus::Completed);
        let child2 = TaskNode::new("T1.2", "child2").with_status(TaskStatus::Completed);
        root.add_child(child1);
        root.add_child(child2);
        assert!(root.all_children_done());

        root.children[0].status = TaskStatus::Pending;
        assert!(!root.all_children_done());
    }

    #[test]
    fn test_task_node_find() {
        let mut root = TaskNode::new("T1", "root");
        let mut child = TaskNode::new("T1.1", "child");
        let grandchild = TaskNode::new("T1.1.1", "grandchild");
        child.add_child(grandchild);
        root.add_child(child);

        assert!(root.find("T1").is_some());
        assert!(root.find("T1.1").is_some());
        assert!(root.find("T1.1.1").is_some());
        assert!(root.find("T1.2").is_none());
    }

    #[test]
    fn test_task_node_find_mut() {
        let mut root = TaskNode::new("T1", "root");
        let child = TaskNode::new("T1.1", "child");
        root.add_child(child);

        let found = root.find_mut("T1.1");
        assert!(found.is_some());
        found.unwrap().title = "修改后的标题".to_string();
        assert_eq!(root.children[0].title, "修改后的标题");
    }

    #[test]
    fn test_next_child_id() {
        let mut root = TaskNode::new("T1", "root");
        assert_eq!(root.next_child_id(), "T1.1");
        root.add_child(TaskNode::new("T1.1", "child1"));
        assert_eq!(root.next_child_id(), "T1.2");
        root.add_child(TaskNode::new("T1.2", "child2"));
        assert_eq!(root.next_child_id(), "T1.3");
    }

    #[test]
    fn test_id_depth() {
        assert_eq!(TaskNode::new("T1", "t").id_depth(), 1);
        assert_eq!(TaskNode::new("T1.1", "t").id_depth(), 2);
        assert_eq!(TaskNode::new("T1.1.1", "t").id_depth(), 3);
    }

    #[test]
    fn test_task_tree_add_root() {
        let mut tree = TaskTree::new();
        tree.add_root(TaskNode::new("T1", "root1"));
        tree.add_root(TaskNode::new("T2", "root2"));
        assert_eq!(tree.roots.len(), 2);
    }

    #[test]
    fn test_task_tree_add_root_task() {
        let mut tree = TaskTree::new();
        let task = tree.add_root_task("第一个任务");
        assert_eq!(task.id, "T1");
        let task = tree.add_root_task("第二个任务");
        assert_eq!(task.id, "T2");
    }

    #[test]
    fn test_task_tree_add_subtask() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务");
        let sub = tree.add_subtask("T1", "子任务");
        assert!(sub.is_some());
        assert_eq!(sub.unwrap().id, "T1.1");

        let sub2 = tree.add_subtask("T1", "第二个子任务");
        assert_eq!(sub2.unwrap().id, "T1.2");

        let sub3 = tree.add_subtask("T1.1", "孙任务");
        assert!(sub3.is_some());
        assert_eq!(sub3.unwrap().id, "T1.1.1");

        // 不存在的父任务
        let none = tree.add_subtask("NONEXISTENT", "任务");
        assert!(none.is_none());
    }

    #[test]
    fn test_task_tree_set_status() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务");
        tree.add_subtask("T1", "子任务1");
        tree.add_subtask("T1", "子任务2");

        assert!(tree.set_status("T1.1", TaskStatus::Completed));
        assert_eq!(tree.find("T1.1").unwrap().status, TaskStatus::Completed);

        // 完成父任务应自动完成所有子任务
        tree.set_status("T1", TaskStatus::Completed);
        assert_eq!(tree.find("T1.2").unwrap().status, TaskStatus::Completed);

        // 不存在的任务
        assert!(!tree.set_status("NONEXISTENT", TaskStatus::Completed));
    }

    #[test]
    fn test_task_tree_find() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务");
        tree.add_subtask("T1", "子任务");

        assert!(tree.find("T1").is_some());
        assert!(tree.find("T1.1").is_some());
        assert!(tree.find("T2").is_none());
    }

    #[test]
    fn test_task_tree_counts() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务1");
        tree.add_root_task("根任务2");
        tree.add_subtask("T1", "子任务1");
        tree.add_subtask("T1", "子任务2");
        tree.add_subtask("T2", "子任务3");

        assert_eq!(tree.total_count(), 5);
        tree.set_status("T1.1", TaskStatus::Completed);
        assert_eq!(tree.completed_count(), 1);
    }

    #[test]
    fn test_task_tree_completion_rate() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务1");
        tree.add_subtask("T1", "子任务1");
        tree.add_subtask("T1", "子任务2");

        assert!((tree.completion_rate() - 0.0).abs() < 0.01);
        tree.set_status("T1", TaskStatus::Completed);
        assert!((tree.completion_rate() - 1.0).abs() < 0.01);
    }

    #[test]
    fn test_can_complete_parent() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务");
        tree.add_subtask("T1", "子任务1");
        tree.add_subtask("T1", "子任务2");

        assert!(!tree.can_complete_parent("T1"));
        tree.set_status("T1.1", TaskStatus::Completed);
        assert!(!tree.can_complete_parent("T1"));
        tree.set_status("T1.2", TaskStatus::Completed);
        assert!(tree.can_complete_parent("T1"));
    }

    #[test]
    fn test_propagate_completion() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务");
        tree.add_subtask("T1", "子任务1");
        tree.add_subtask("T1", "子任务2");

        tree.set_status("T1.1", TaskStatus::Completed);
        tree.set_status("T1.2", TaskStatus::Completed);

        let count = tree.propagate_completion();
        assert_eq!(count, 1);
        assert_eq!(tree.find("T1").unwrap().status, TaskStatus::Completed);
    }

    #[test]
    fn test_propagate_completion_nested() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务");
        tree.add_subtask("T1", "子任务1");
        tree.add_subtask("T1.1", "孙任务1");
        tree.add_subtask("T1.1", "孙任务2");

        tree.set_status("T1.1.1", TaskStatus::Completed);
        tree.set_status("T1.1.2", TaskStatus::Completed);

        let count = tree.propagate_completion();
        // T1.1 应自动完成，然后 T1 也应自动完成
        assert_eq!(count, 2);
        assert_eq!(tree.find("T1.1").unwrap().status, TaskStatus::Completed);
        assert_eq!(tree.find("T1").unwrap().status, TaskStatus::Completed);
    }

    #[test]
    fn test_markdown_roundtrip() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务");
        tree.add_subtask("T1", "子任务1");
        tree.add_subtask("T1", "子任务2");
        tree.add_subtask("T1.1", "孙任务");
        tree.set_status("T1.1", TaskStatus::Completed);

        let md = tree.to_markdown();
        let parsed = TaskTree::from_markdown(&md).unwrap();

        assert_eq!(parsed.total_count(), tree.total_count());
        assert!(parsed.find("T1").is_some());
        assert!(parsed.find("T1.1").is_some());
        assert!(parsed.find("T1.2").is_some());
        assert!(parsed.find("T1.1.1").is_some());
        assert_eq!(parsed.find("T1.1").unwrap().status, TaskStatus::Completed);
    }

    #[test]
    fn test_progress_summary() {
        let mut tree = TaskTree::new();
        tree.add_root_task("任务1");
        tree.add_subtask("T1", "子任务1");
        tree.set_status("T1.1", TaskStatus::Completed);

        let summary = tree.progress_summary();
        assert!(summary.contains("1/2"));
        assert!(summary.contains("50%"));
    }

    #[test]
    fn test_flatten() {
        let mut tree = TaskTree::new();
        tree.add_root_task("根任务1");
        tree.add_subtask("T1", "子任务1");
        tree.add_subtask("T1", "子任务2");
        tree.add_root_task("根任务2");

        let flat = tree.flatten();
        assert_eq!(flat.len(), 4);
        assert_eq!(flat[0].0.id, "T1");
        assert_eq!(flat[0].1, 0); // depth 0
        assert_eq!(flat[1].0.id, "T1.1");
        assert_eq!(flat[1].1, 1); // depth 1
    }

    #[test]
    fn test_traverse() {
        let mut root = TaskNode::new("T1", "root");
        root.add_child(TaskNode::new("T1.1", "child1"));
        root.add_child(TaskNode::new("T1.2", "child2"));

        let mut visited = Vec::new();
        root.traverse(|node, depth| {
            visited.push((node.id.clone(), depth));
        });

        assert_eq!(visited.len(), 3);
        assert_eq!(visited[0], ("T1".to_string(), 0));
        assert_eq!(visited[1], ("T1.1".to_string(), 1));
        assert_eq!(visited[2], ("T1.2".to_string(), 1));
    }

    #[test]
    fn test_empty_tree() {
        let tree = TaskTree::new();
        assert_eq!(tree.total_count(), 0);
        assert_eq!(tree.completed_count(), 0);
        assert_eq!(tree.completion_rate(), 0.0);
        let md = tree.to_markdown();
        assert!(md.contains("# 任务树"));
    }

    #[test]
    fn test_priority_ordering() {
        assert!(TaskPriority::Critical > TaskPriority::High);
        assert!(TaskPriority::High > TaskPriority::Medium);
        assert!(TaskPriority::Medium > TaskPriority::Low);
    }

    #[test]
    fn test_save_load_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let mut tree = TaskTree::new();
        tree.add_root_task("实现功能 A");
        tree.add_subtask("T1", "编写代码");
        tree.add_subtask("T1", "编写测试");
        tree.add_subtask("T1.1", "解析输入");
        tree.set_status("T1.1", TaskStatus::Completed);
        tree.set_status("T1.1.1", TaskStatus::Completed);

        tree.save_to_disk_sync(root).unwrap();
        let loaded = TaskTree::load_from_disk_sync(root).unwrap();

        assert_eq!(loaded.total_count(), tree.total_count());
        assert_eq!(loaded.completed_count(), tree.completed_count());
        assert_eq!(loaded.completion_rate(), tree.completion_rate());
        assert!(loaded.find("T1").is_some());
        assert!(loaded.find("T1.1").is_some());
        assert!(loaded.find("T1.1.1").is_some());
        assert_eq!(loaded.find("T1.1").unwrap().status, TaskStatus::Completed);
    }

    #[test]
    fn test_load_missing_file_returns_empty_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let loaded = TaskTree::load_from_disk_sync(root).unwrap();
        assert_eq!(loaded.total_count(), 0);
        assert_eq!(loaded.roots.len(), 0);
    }

    #[test]
    fn test_save_creates_sinocode_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // 确保 .sinocode 目录不存在
        assert!(!root.join(".sinocode").exists());

        let mut tree = TaskTree::new();
        tree.add_root_task("测试任务");
        tree.save_to_disk_sync(root).unwrap();

        // 验证目录和文件都已创建
        assert!(root.join(".sinocode").exists());
        assert!(root.join(".sinocode").join("task_tree.md").exists());

        // 验证内容
        let content = std::fs::read_to_string(root.join(".sinocode").join("task_tree.md")).unwrap();
        assert!(content.contains("# 任务树"));
        assert!(content.contains("T1"));
        assert!(content.contains("测试任务"));
    }
}
