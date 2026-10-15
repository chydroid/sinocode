// =============================================================================
// SinoCode Core - Compose Mode（specs-driven 开发工作流）
// =============================================================================
// 借鉴 MiMo-Code 的 Compose Mode 设计：
// 1. 以规格说明（spec）驱动开发，而非自由对话
// 2. 工作流阶段：spec → plan → execute → review → verify → merge
// 3. 每个阶段有明确的输入/输出产物和验证条件
// 4. 内置 skill 编排：planning / execution / code review / TDD / debugging / verification
//
// 与已有 Pipeline 模块互补：
// - Pipeline 是通用的阶段化执行管线
// - ComposeMode 是面向 specs-driven 开发的具体工作流实现
// =============================================================================

use crate::error::{CoreError, CoreResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

/// Compose 工作流阶段
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComposePhase {
    /// 规格定义阶段：编写需求规格
    Spec,
    /// 计划阶段：将 spec 拆解为任务
    Plan,
    /// 执行阶段：实现任务
    Execute,
    /// 代码审查阶段：审查实现
    Review,
    /// 验证阶段：测试和验证
    Verify,
    /// 合并阶段：合并到主分支
    Merge,
}

impl ComposePhase {
    /// 转为字符串
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Plan => "plan",
            Self::Execute => "execute",
            Self::Review => "review",
            Self::Verify => "verify",
            Self::Merge => "merge",
        }
    }

    /// 从字符串解析
    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "spec" => Some(Self::Spec),
            "plan" => Some(Self::Plan),
            "execute" => Some(Self::Execute),
            "review" => Some(Self::Review),
            "verify" => Some(Self::Verify),
            "merge" => Some(Self::Merge),
            _ => None,
        }
    }

    /// 获取下一个阶段
    pub fn next(&self) -> Option<Self> {
        match self {
            Self::Spec => Some(Self::Plan),
            Self::Plan => Some(Self::Execute),
            Self::Execute => Some(Self::Review),
            Self::Review => Some(Self::Verify),
            Self::Verify => Some(Self::Merge),
            Self::Merge => None,
        }
    }

    /// 获取所有阶段（按顺序）
    pub fn all() -> &'static [Self] {
        &[
            Self::Spec,
            Self::Plan,
            Self::Execute,
            Self::Review,
            Self::Verify,
            Self::Merge,
        ]
    }

    /// 人类可读的中文名称
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Spec => "规格定义",
            Self::Plan => "计划",
            Self::Execute => "执行",
            Self::Review => "代码审查",
            Self::Verify => "验证",
            Self::Merge => "合并",
        }
    }
}

/// 规格文件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spec {
    /// 规格标题
    pub title: String,
    /// 规格描述（Markdown）
    pub description: String,
    /// 验收条件
    pub acceptance_criteria: Vec<String>,
    /// 约束条件
    pub constraints: Vec<String>,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 更新时间
    pub updated_at: DateTime<Utc>,
}

impl Spec {
    /// 创建新规格
    pub fn new(title: impl Into<String>, description: impl Into<String>) -> Self {
        let now = Utc::now();
        Self {
            title: title.into(),
            description: description.into(),
            acceptance_criteria: Vec::new(),
            constraints: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// 添加验收条件
    pub fn with_acceptance_criteria(mut self, criteria: Vec<String>) -> Self {
        self.acceptance_criteria = criteria;
        self.updated_at = Utc::now();
        self
    }

    /// 添加约束条件
    pub fn with_constraints(mut self, constraints: Vec<String>) -> Self {
        self.constraints = constraints;
        self.updated_at = Utc::now();
        self
    }

    /// 转为 Markdown
    pub fn to_markdown(&self) -> String {
        let mut md = format!("# {}\n\n", self.title);
        md.push_str(&format!(
            "**创建**: {} | **更新**: {}\n\n",
            self.created_at.format("%Y-%m-%d %H:%M"),
            self.updated_at.format("%Y-%m-%d %H:%M")
        ));
        md.push_str("## 描述\n\n");
        md.push_str(&self.description);
        md.push_str("\n\n");

        if !self.acceptance_criteria.is_empty() {
            md.push_str("## 验收条件\n\n");
            for c in &self.acceptance_criteria {
                md.push_str(&format!("- [ ] {}\n", c));
            }
            md.push('\n');
        }

        if !self.constraints.is_empty() {
            md.push_str("## 约束条件\n\n");
            for c in &self.constraints {
                md.push_str(&format!("- {}\n", c));
            }
        }

        md
    }

    /// 从 Markdown 解析
    pub fn from_markdown(md: &str) -> CoreResult<Self> {
        let mut title = String::new();
        let mut description = String::new();
        let mut acceptance_criteria = Vec::new();
        let mut constraints = Vec::new();
        let mut current_section: Option<String> = None;

        for line in md.lines() {
            let trimmed = line.trim();

            if let Some(stripped) = trimmed.strip_prefix("# ") {
                title = stripped.to_string();
                continue;
            }

            if let Some(stripped) = trimmed.strip_prefix("## ") {
                current_section = Some(stripped.trim().to_string());
                continue;
            }

            if let Some(ref section) = current_section {
                match section.as_str() {
                    "描述" => {
                        if !trimmed.is_empty() || !description.is_empty() {
                            if !description.is_empty() {
                                description.push('\n');
                            }
                            description.push_str(trimmed);
                        }
                    }
                    "验收条件" => {
                        // 匹配 "- [ ] xxx" 或 "- [x] xxx" 或 "- xxx"
                        let item = trimmed
                            .strip_prefix("- [ ] ")
                            .or_else(|| trimmed.strip_prefix("- [x] "))
                            .or_else(|| trimmed.strip_prefix("- "));
                        if let Some(item) = item {
                            acceptance_criteria.push(item.to_string());
                        }
                    }
                    "约束条件" => {
                        if let Some(item) = trimmed.strip_prefix("- ") {
                            constraints.push(item.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }

        if title.is_empty() {
            return Err(CoreError::Internal(
                "规格文件缺少标题（# 标题）".to_string(),
            ));
        }

        let now = Utc::now();
        Ok(Self {
            title,
            description: description.trim().to_string(),
            acceptance_criteria,
            constraints,
            created_at: now,
            updated_at: now,
        })
    }
}

/// Compose 任务（Plan 阶段产出）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComposeTask {
    /// 任务 ID（如 T1, T2）
    pub id: String,
    /// 任务标题
    pub title: String,
    /// 任务描述
    pub description: String,
    /// 关联的文件
    pub related_files: Vec<String>,
    /// 是否完成
    pub completed: bool,
}

impl ComposeTask {
    /// 创建新任务
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            description: description.into(),
            related_files: Vec::new(),
            completed: false,
        }
    }

    /// 添加关联文件
    pub fn with_files(mut self, files: Vec<String>) -> Self {
        self.related_files = files;
        self
    }
}

/// 阶段产物
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhaseArtifact {
    /// 阶段
    pub phase: ComposePhase,
    /// 产物内容（Markdown）
    pub content: String,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 是否已验证
    pub verified: bool,
}

impl PhaseArtifact {
    pub fn new(phase: ComposePhase, content: impl Into<String>) -> Self {
        Self {
            phase,
            content: content.into(),
            created_at: Utc::now(),
            verified: false,
        }
    }
}

/// Compose 工作流
///
/// 管理 specs-driven 开发的完整工作流。
pub struct ComposeWorkflow {
    /// 工作流根目录（通常是 .sinocode/compose/）
    root_dir: PathBuf,
    /// 当前阶段
    current_phase: ComposePhase,
    /// 规格文件
    spec: Option<Spec>,
    /// 任务列表
    tasks: Vec<ComposeTask>,
    /// 阶段产物
    artifacts: HashMap<ComposePhase, PhaseArtifact>,
    /// 工作流是否已完成
    completed: bool,
}

impl ComposeWorkflow {
    /// 创建新的 Compose 工作流
    pub fn new(root_dir: &Path) -> CoreResult<Self> {
        std::fs::create_dir_all(root_dir).map_err(CoreError::IoError)?;
        Ok(Self {
            root_dir: root_dir.to_path_buf(),
            current_phase: ComposePhase::Spec,
            spec: None,
            tasks: Vec::new(),
            artifacts: HashMap::new(),
            completed: false,
        })
    }

    /// 从已有目录加载工作流
    pub fn load(root_dir: &Path) -> CoreResult<Self> {
        let mut workflow = Self::new(root_dir)?;

        // 加载 spec
        let spec_path = root_dir.join("spec.md");
        if spec_path.exists() {
            let md = std::fs::read_to_string(&spec_path).map_err(CoreError::IoError)?;
            match Spec::from_markdown(&md) {
                Ok(spec) => workflow.spec = Some(spec),
                Err(e) => warn!("加载 spec.md 失败: {}", e),
            }
        }

        // 加载 tasks
        let tasks_path = root_dir.join("tasks.md");
        if tasks_path.exists() {
            let md = std::fs::read_to_string(&tasks_path).map_err(CoreError::IoError)?;
            workflow.tasks = Self::parse_tasks(&md);
        }

        // 加载阶段产物（plan.md, review.md, verify.md 等）
        for phase in ComposePhase::all() {
            if *phase == ComposePhase::Spec {
                continue; // spec 已单独加载
            }
            let path = root_dir.join(format!("{}.md", phase.as_str()));
            if path.exists() {
                let content = std::fs::read_to_string(&path).map_err(CoreError::IoError)?;
                workflow
                    .artifacts
                    .insert(*phase, PhaseArtifact::new(*phase, content));
            }
        }

        // 推断当前阶段
        workflow.current_phase = Self::infer_current_phase(&workflow);

        // 检查是否已完成
        if workflow.artifacts.contains_key(&ComposePhase::Merge) {
            workflow.completed = true;
        }

        info!(
            "加载 Compose 工作流: 当前阶段 = {:?}",
            workflow.current_phase
        );
        Ok(workflow)
    }

    /// 设置规格
    pub fn set_spec(&mut self, spec: Spec) -> CoreResult<()> {
        let md = spec.to_markdown();
        std::fs::write(self.root_dir.join("spec.md"), &md).map_err(CoreError::IoError)?;
        info!("设置规格: {}", spec.title);
        self.spec = Some(spec);
        Ok(())
    }

    /// 获取规格
    pub fn spec(&self) -> Option<&Spec> {
        self.spec.as_ref()
    }

    /// 设置任务列表（Plan 阶段产出）
    pub fn set_tasks(&mut self, tasks: Vec<ComposeTask>) -> CoreResult<()> {
        let md = Self::format_tasks(&tasks);
        std::fs::write(self.root_dir.join("tasks.md"), &md).map_err(CoreError::IoError)?;
        info!("设置任务列表: {} 个任务", tasks.len());
        self.tasks = tasks;
        self.save_artifact(ComposePhase::Plan, md)?;
        Ok(())
    }

    /// 获取任务列表
    pub fn tasks(&self) -> &[ComposeTask] {
        &self.tasks
    }

    /// 标记任务完成
    pub fn complete_task(&mut self, task_id: &str) -> CoreResult<bool> {
        let mut found = false;
        for task in &mut self.tasks {
            if task.id == task_id {
                task.completed = true;
                found = true;
                break;
            }
        }
        if found {
            let md = Self::format_tasks(&self.tasks);
            std::fs::write(self.root_dir.join("tasks.md"), &md).map_err(CoreError::IoError)?;
            // 更新 Plan 产物
            if let Some(artifact) = self.artifacts.get_mut(&ComposePhase::Plan) {
                artifact.content = md;
                artifact.created_at = Utc::now();
            }
        }
        Ok(found)
    }

    /// 检查所有任务是否完成
    pub fn all_tasks_completed(&self) -> bool {
        !self.tasks.is_empty() && self.tasks.iter().all(|t| t.completed)
    }

    /// 保存阶段产物
    pub fn save_artifact(
        &mut self,
        phase: ComposePhase,
        content: impl Into<String>,
    ) -> CoreResult<()> {
        let content = content.into();
        let path = self.root_dir.join(format!("{}.md", phase.as_str()));
        std::fs::write(&path, &content).map_err(CoreError::IoError)?;
        debug!("保存阶段产物 {:?} 到 {:?}", phase, path);
        self.artifacts
            .insert(phase, PhaseArtifact::new(phase, content));
        Ok(())
    }

    /// 获取阶段产物
    pub fn get_artifact(&self, phase: ComposePhase) -> Option<&PhaseArtifact> {
        self.artifacts.get(&phase)
    }

    /// 推进到下一阶段
    pub fn advance(&mut self) -> CoreResult<Option<ComposePhase>> {
        if self.completed {
            return Ok(None);
        }

        // 验证当前阶段是否已完成
        if let Some(err) = self.validate_current_phase() {
            return Err(CoreError::Internal(err));
        }

        if let Some(next) = self.current_phase.next() {
            self.current_phase = next;
            info!("Compose 工作流推进到: {:?}", next);
            if next == ComposePhase::Merge {
                self.completed = true;
            }
            Ok(Some(next))
        } else {
            self.completed = true;
            Ok(None)
        }
    }

    /// 验证当前阶段是否可以推进
    fn validate_current_phase(&self) -> Option<String> {
        match self.current_phase {
            ComposePhase::Spec => {
                if self.spec.is_none() {
                    return Some("规格阶段未完成：尚未设置 spec".to_string());
                }
            }
            ComposePhase::Plan => {
                if self.tasks.is_empty() {
                    return Some("计划阶段未完成：尚未定义任务".to_string());
                }
            }
            ComposePhase::Execute => {
                if !self.all_tasks_completed() {
                    let pending: Vec<_> = self.tasks.iter().filter(|t| !t.completed).collect();
                    return Some(format!(
                        "执行阶段未完成：还有 {} 个任务未完成 ({})",
                        pending.len(),
                        pending
                            .iter()
                            .map(|t| t.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
            ComposePhase::Review => {
                if !self.artifacts.contains_key(&ComposePhase::Review) {
                    return Some("审查阶段未完成：尚未生成审查报告".to_string());
                }
            }
            ComposePhase::Verify => {
                if !self.artifacts.contains_key(&ComposePhase::Verify) {
                    return Some("验证阶段未完成：尚未生成验证报告".to_string());
                }
            }
            ComposePhase::Merge => {}
        }
        None
    }

    /// 获取当前阶段
    pub fn current_phase(&self) -> ComposePhase {
        self.current_phase
    }

    /// 是否已完成
    pub fn is_completed(&self) -> bool {
        self.completed
    }

    /// 获取工作流进度摘要
    pub fn progress_summary(&self) -> String {
        let total_tasks = self.tasks.len();
        let completed_tasks = self.tasks.iter().filter(|t| t.completed).count();
        let phases_done = self.artifacts.len();
        let total_phases = ComposePhase::all().len();

        format!(
            "阶段: {}/{} ({:?}) | 任务: {}/{} | {}",
            phases_done,
            total_phases,
            self.current_phase,
            completed_tasks,
            total_tasks,
            if self.completed {
                "已完成"
            } else {
                "进行中"
            }
        )
    }

    /// 获取工作流根目录
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// 推断当前阶段
    ///
    /// 逻辑：如果某阶段的产物已存在，说明该阶段已完成，当前阶段应是下一个。
    fn infer_current_phase(workflow: &Self) -> ComposePhase {
        // Merge 产物存在 → 整个工作流完成
        if workflow.artifacts.contains_key(&ComposePhase::Merge) {
            return ComposePhase::Merge;
        }
        // Verify 产物存在 → 下一步是 Merge
        if workflow.artifacts.contains_key(&ComposePhase::Verify) {
            return ComposePhase::Merge;
        }
        // Review 产物存在 → 下一步是 Verify
        if workflow.artifacts.contains_key(&ComposePhase::Review) {
            return ComposePhase::Verify;
        }
        // 有任务列表
        if !workflow.tasks.is_empty() {
            if workflow.all_tasks_completed() {
                // 所有任务完成 → 下一步是 Review
                return ComposePhase::Review;
            }
            // 有未完成任务 → 当前是 Execute
            return ComposePhase::Execute;
        }
        // 有规格但没有任务 → 下一步是 Plan
        if workflow.spec.is_some() {
            return ComposePhase::Plan;
        }
        // 什么都没有 → 从 Spec 开始
        ComposePhase::Spec
    }

    /// 格式化任务列表为 Markdown
    fn format_tasks(tasks: &[ComposeTask]) -> String {
        let mut md = "# 任务列表\n\n".to_string();
        for task in tasks {
            let checkbox = if task.completed { "[x]" } else { "[ ]" };
            md.push_str(&format!("## {} {} {}\n\n", task.id, checkbox, task.title));
            md.push_str(&task.description);
            md.push_str("\n\n");
            if !task.related_files.is_empty() {
                md.push_str("**关联文件**: ");
                md.push_str(&task.related_files.join(", "));
                md.push_str("\n\n");
            }
        }
        md
    }

    /// 从 Markdown 解析任务列表
    fn parse_tasks(md: &str) -> Vec<ComposeTask> {
        let mut tasks = Vec::new();
        let mut current_id = String::new();
        let mut current_title = String::new();
        let mut current_desc = Vec::new();
        let mut current_files = Vec::new();
        let mut current_completed = false;
        let mut in_task = false;

        for line in md.lines() {
            let trimmed = line.trim();

            if let Some(stripped) = trimmed.strip_prefix("## ") {
                // 保存前一个任务
                if in_task {
                    tasks.push(ComposeTask {
                        id: current_id.clone(),
                        title: current_title.clone(),
                        description: current_desc.join("\n").trim().to_string(),
                        related_files: current_files.clone(),
                        completed: current_completed,
                    });
                }

                // 解析新任务: "T1 [x] 标题" 或 "T1 [ ] 标题" 或 "T1 标题"
                current_id.clear();
                current_title.clear();
                current_completed = false;

                let mut rest = stripped;
                // 提取 ID（第一个空格前的部分）
                if let Some(space_pos) = rest.find(' ') {
                    current_id = rest[..space_pos].to_string();
                    rest = rest[space_pos..].trim_start();
                } else {
                    current_id = rest.to_string();
                    rest = "";
                }

                // R2.3b: 解析 checkbox "[x]"/"[X]" 为已完成，"[ ]" 为未完成
                if rest.starts_with('[') {
                    if let Some(close) = rest.find(']') {
                        let checkbox = &rest[..=close];
                        if checkbox == "[x]" || checkbox == "[X]" {
                            current_completed = true;
                        }
                        rest = rest[close + 1..].trim_start();
                    }
                }

                current_title = rest.to_string();
                current_desc.clear();
                current_files.clear();
                in_task = true;
            } else if in_task {
                if trimmed.starts_with("**关联文件**:") {
                    let files_str = trimmed.trim_start_matches("**关联文件**:");
                    current_files = files_str
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                } else if !trimmed.is_empty() {
                    current_desc.push(trimmed.to_string());
                }
            }
        }

        // 保存最后一个任务
        if in_task {
            tasks.push(ComposeTask {
                id: current_id,
                title: current_title,
                description: current_desc.join("\n").trim().to_string(),
                related_files: current_files,
                completed: current_completed,
            });
        }

        tasks
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn create_test_workflow() -> (TempDir, ComposeWorkflow) {
        let temp_dir = TempDir::new().unwrap();
        let workflow = ComposeWorkflow::new(temp_dir.path()).unwrap();
        (temp_dir, workflow)
    }

    #[test]
    fn test_phase_order() {
        let phases = ComposePhase::all();
        assert_eq!(phases.len(), 6);
        assert_eq!(phases[0], ComposePhase::Spec);
        assert_eq!(phases[5], ComposePhase::Merge);
    }

    #[test]
    fn test_phase_next() {
        assert_eq!(ComposePhase::Spec.next(), Some(ComposePhase::Plan));
        assert_eq!(ComposePhase::Plan.next(), Some(ComposePhase::Execute));
        assert_eq!(ComposePhase::Execute.next(), Some(ComposePhase::Review));
        assert_eq!(ComposePhase::Review.next(), Some(ComposePhase::Verify));
        assert_eq!(ComposePhase::Verify.next(), Some(ComposePhase::Merge));
        assert_eq!(ComposePhase::Merge.next(), None);
    }

    #[test]
    fn test_phase_from_str() {
        for phase in ComposePhase::all() {
            let s = phase.as_str();
            let back = ComposePhase::parse_str(s).unwrap();
            assert_eq!(*phase, back);
        }
        assert!(ComposePhase::parse_str("invalid").is_none());
    }

    #[test]
    fn test_phase_display_name() {
        assert_eq!(ComposePhase::Spec.display_name(), "规格定义");
        assert_eq!(ComposePhase::Merge.display_name(), "合并");
    }

    #[test]
    fn test_spec_creation() {
        let spec = Spec::new("登录功能", "实现用户登录功能")
            .with_acceptance_criteria(vec![
                "用户可以输入用户名和密码".to_string(),
                "登录成功后跳转到首页".to_string(),
            ])
            .with_constraints(vec![
                "使用 JWT 认证".to_string(),
                "密码需要加密存储".to_string(),
            ]);

        assert_eq!(spec.title, "登录功能");
        assert_eq!(spec.acceptance_criteria.len(), 2);
        assert_eq!(spec.constraints.len(), 2);
    }

    #[test]
    fn test_spec_markdown_roundtrip() {
        let spec = Spec::new("测试规格", "这是一个测试规格\n\n包含多行描述")
            .with_acceptance_criteria(vec!["条件1".to_string(), "条件2".to_string()])
            .with_constraints(vec!["约束1".to_string()]);

        let md = spec.to_markdown();
        let parsed = Spec::from_markdown(&md).unwrap();

        assert_eq!(parsed.title, "测试规格");
        assert!(parsed.description.contains("这是一个测试规格"));
        assert_eq!(parsed.acceptance_criteria.len(), 2);
        assert_eq!(parsed.constraints.len(), 1);
    }

    #[test]
    fn test_spec_from_markdown_no_title() {
        let md = "## 描述\n\n没有顶层标题";
        let result = Spec::from_markdown(md);
        assert!(result.is_err());
    }

    #[test]
    fn test_compose_task() {
        let task = ComposeTask::new("T1", "实现登录", "创建登录页面")
            .with_files(vec!["src/login.rs".to_string()]);
        assert_eq!(task.id, "T1");
        assert_eq!(task.title, "实现登录");
        assert!(!task.completed);
        assert_eq!(task.related_files, vec!["src/login.rs"]);
    }

    #[test]
    fn test_workflow_new() {
        let (tmp, workflow) = create_test_workflow();
        assert_eq!(workflow.current_phase(), ComposePhase::Spec);
        assert!(!workflow.is_completed());
        assert!(workflow.spec().is_none());
        assert!(!tmp.path().join("spec.md").exists());
    }

    #[test]
    fn test_workflow_set_spec() {
        let (_tmp, mut workflow) = create_test_workflow();
        let spec = Spec::new("测试", "描述");
        workflow.set_spec(spec).unwrap();
        assert!(workflow.spec().is_some());
        assert_eq!(workflow.spec().unwrap().title, "测试");
    }

    #[test]
    fn test_workflow_set_tasks() {
        let (_tmp, mut workflow) = create_test_workflow();
        let tasks = vec![
            ComposeTask::new("T1", "任务1", "描述1"),
            ComposeTask::new("T2", "任务2", "描述2"),
        ];
        workflow.set_tasks(tasks).unwrap();
        assert_eq!(workflow.tasks().len(), 2);
    }

    #[test]
    fn test_workflow_complete_task() {
        let (_tmp, mut workflow) = create_test_workflow();
        let tasks = vec![
            ComposeTask::new("T1", "任务1", "描述1"),
            ComposeTask::new("T2", "任务2", "描述2"),
        ];
        workflow.set_tasks(tasks).unwrap();

        let found = workflow.complete_task("T1").unwrap();
        assert!(found);
        assert!(workflow.tasks()[0].completed);
        assert!(!workflow.tasks()[1].completed);

        let found = workflow.complete_task("NONEXISTENT").unwrap();
        assert!(!found);
    }

    #[test]
    fn test_workflow_all_tasks_completed() {
        let (_tmp, mut workflow) = create_test_workflow();

        // 无任务时返回 false
        assert!(!workflow.all_tasks_completed());

        let tasks = vec![
            ComposeTask::new("T1", "任务1", "描述1"),
            ComposeTask::new("T2", "任务2", "描述2"),
        ];
        workflow.set_tasks(tasks).unwrap();
        assert!(!workflow.all_tasks_completed());

        workflow.complete_task("T1").unwrap();
        assert!(!workflow.all_tasks_completed());

        workflow.complete_task("T2").unwrap();
        assert!(workflow.all_tasks_completed());
    }

    #[test]
    fn test_workflow_save_artifact() {
        let (_tmp, mut workflow) = create_test_workflow();
        workflow
            .save_artifact(ComposePhase::Review, "审查报告内容")
            .unwrap();
        let artifact = workflow.get_artifact(ComposePhase::Review);
        assert!(artifact.is_some());
        assert_eq!(artifact.unwrap().content, "审查报告内容");
    }

    #[test]
    fn test_workflow_advance_from_spec() {
        let (_tmp, mut workflow) = create_test_workflow();

        // 没有规格，应失败
        let result = workflow.advance();
        assert!(result.is_err());

        // 设置规格后可以推进
        workflow.set_spec(Spec::new("测试", "描述")).unwrap();
        let next = workflow.advance().unwrap();
        assert_eq!(next, Some(ComposePhase::Plan));
    }

    #[test]
    fn test_workflow_advance_from_plan() {
        let (_tmp, mut workflow) = create_test_workflow();
        workflow.set_spec(Spec::new("测试", "描述")).unwrap();
        workflow.advance().unwrap(); // Spec → Plan

        // 没有任务，应失败
        let result = workflow.advance();
        assert!(result.is_err());

        // 设置任务后可以推进
        workflow
            .set_tasks(vec![ComposeTask::new("T1", "任务", "描述")])
            .unwrap();
        let next = workflow.advance().unwrap();
        assert_eq!(next, Some(ComposePhase::Execute));
    }

    #[test]
    fn test_workflow_advance_from_execute() {
        let (_tmp, mut workflow) = create_test_workflow();
        workflow.set_spec(Spec::new("测试", "描述")).unwrap();
        workflow
            .set_tasks(vec![ComposeTask::new("T1", "任务", "描述")])
            .unwrap();
        workflow.advance().unwrap(); // Spec → Plan
        workflow.advance().unwrap(); // Plan → Execute

        // 任务未完成，应失败
        let result = workflow.advance();
        assert!(result.is_err());

        // 完成任务后可以推进
        workflow.complete_task("T1").unwrap();
        let next = workflow.advance().unwrap();
        assert_eq!(next, Some(ComposePhase::Review));
    }

    #[test]
    fn test_workflow_advance_from_review() {
        let (_tmp, mut workflow) = create_test_workflow();
        workflow.set_spec(Spec::new("测试", "描述")).unwrap();
        workflow
            .set_tasks(vec![ComposeTask::new("T1", "任务", "描述")])
            .unwrap();
        workflow.advance().unwrap(); // → Plan
        workflow.advance().unwrap(); // → Execute
        workflow.complete_task("T1").unwrap();
        workflow.advance().unwrap(); // → Review

        // 没有审查报告，应失败
        let result = workflow.advance();
        assert!(result.is_err());

        workflow
            .save_artifact(ComposePhase::Review, "审查通过")
            .unwrap();
        let next = workflow.advance().unwrap();
        assert_eq!(next, Some(ComposePhase::Verify));
    }

    #[test]
    fn test_workflow_advance_from_verify() {
        let (_tmp, mut workflow) = create_test_workflow();
        workflow.set_spec(Spec::new("测试", "描述")).unwrap();
        workflow
            .set_tasks(vec![ComposeTask::new("T1", "任务", "描述")])
            .unwrap();
        workflow.advance().unwrap(); // → Plan
        workflow.advance().unwrap(); // → Execute
        workflow.complete_task("T1").unwrap();
        workflow.advance().unwrap(); // → Review
        workflow.save_artifact(ComposePhase::Review, "ok").unwrap();
        workflow.advance().unwrap(); // → Verify

        let result = workflow.advance();
        assert!(result.is_err());

        workflow
            .save_artifact(ComposePhase::Verify, "验证通过")
            .unwrap();
        let next = workflow.advance().unwrap();
        assert_eq!(next, Some(ComposePhase::Merge));
        assert!(workflow.is_completed());
    }

    #[test]
    fn test_workflow_advance_after_completed() {
        let (_tmp, mut workflow) = create_test_workflow();
        workflow.set_spec(Spec::new("测试", "描述")).unwrap();
        workflow
            .set_tasks(vec![ComposeTask::new("T1", "任务", "描述")])
            .unwrap();
        workflow.advance().unwrap(); // → Plan
        workflow.advance().unwrap(); // → Execute
        workflow.complete_task("T1").unwrap();
        workflow.advance().unwrap(); // → Review
        workflow.save_artifact(ComposePhase::Review, "ok").unwrap();
        workflow.advance().unwrap(); // → Verify
        workflow.save_artifact(ComposePhase::Verify, "ok").unwrap();
        workflow.advance().unwrap(); // → Merge (completed)

        let next = workflow.advance().unwrap();
        assert_eq!(next, None);
    }

    #[test]
    fn test_workflow_progress_summary() {
        let (_tmp, mut workflow) = create_test_workflow();
        let summary = workflow.progress_summary();
        assert!(summary.contains("Spec"));
        assert!(summary.contains("进行中"));

        workflow.set_spec(Spec::new("测试", "描述")).unwrap();
        workflow
            .set_tasks(vec![ComposeTask::new("T1", "任务", "描述")])
            .unwrap();
        let summary = workflow.progress_summary();
        assert!(summary.contains("1/1") || summary.contains("0/1"));
    }

    #[test]
    fn test_workflow_load() {
        let (tmp, mut workflow) = create_test_workflow();
        workflow.set_spec(Spec::new("加载测试", "描述")).unwrap();
        workflow
            .set_tasks(vec![
                ComposeTask::new("T1", "任务1", "描述1"),
                ComposeTask::new("T2", "任务2", "描述2"),
            ])
            .unwrap();
        drop(workflow);

        // 重新加载
        let loaded = ComposeWorkflow::load(tmp.path()).unwrap();
        assert!(loaded.spec().is_some());
        assert_eq!(loaded.spec().unwrap().title, "加载测试");
        assert_eq!(loaded.tasks().len(), 2);
    }

    #[test]
    fn test_workflow_load_infers_phase() {
        let (tmp, mut workflow) = create_test_workflow();
        workflow.set_spec(Spec::new("测试", "描述")).unwrap();
        workflow
            .set_tasks(vec![ComposeTask::new("T1", "任务", "描述")])
            .unwrap();
        workflow.complete_task("T1").unwrap();
        workflow
            .save_artifact(ComposePhase::Review, "审查报告")
            .unwrap();
        drop(workflow);

        let loaded = ComposeWorkflow::load(tmp.path()).unwrap();
        // 应推断为 Verify 阶段（Review 产物存在，Verify 不存在）
        assert_eq!(loaded.current_phase(), ComposePhase::Verify);
    }

    #[test]
    fn test_format_and_parse_tasks() {
        let tasks = vec![
            ComposeTask::new("T1", "任务1", "描述1").with_files(vec!["a.rs".to_string()]),
            ComposeTask::new("T2", "任务2", "描述2"),
        ];
        let md = ComposeWorkflow::format_tasks(&tasks);
        let parsed = ComposeWorkflow::parse_tasks(&md);

        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "T1");
        assert_eq!(parsed[0].title, "任务1");
        assert_eq!(parsed[1].id, "T2");
        assert_eq!(parsed[1].title, "任务2");
    }

    #[test]
    fn test_root_dir() {
        let (tmp, workflow) = create_test_workflow();
        assert_eq!(workflow.root_dir(), tmp.path());
    }
}
